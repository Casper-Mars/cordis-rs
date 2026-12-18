//! T-LIFE-01–06、T-LIFE-10：Effect 归属、清理顺序、注册门与重入。
//! 判据来源：docs/test-baseline.md §1 的用例表（每条保留行为描述），
//! 设计 docs/tech/m1-kernel-design-v1.1.md §6.5 / §8.3。
//!
//! 另含三条不在 T-LIFE 表里的用例（来源是评审意见，编号留在 PR 描述里）：
//!
//! | 用例 | 钉的东西 |
//! | --- | --- |
//! | `sync_effect_setup_panic_converges_and_rolls_back` | setup 内 panic 收口成 setup 失败并回滚（评审 B1） |
//! | `cleanup_order_runs_child_effects_in_reverse_then_own_disposer` | 清理次序口径：子 effect 逆序 → own disposer（评审 m4） |
//! | `is_disposed_reports_cleanup_done_by_the_owner_fiber` | `is_disposed()` 按「已触发或已完成」语义 |
//! | `no_executor_effect_async_converges_when_awaited` | 没有执行器时异步 effect 的 setup 由等待点推进，不挂死 |

mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use cordis_core::{Context, CordisError, Disposer, ErrorCode, FiberState, Inject};
use serde_json::Value;
use support::{pending_once, poll_once, Gate, TestDriver, TestPlugin};

/// T-LIFE-01 · effect 对重入 owner restart 可见，并等待 setup 与 cleanup 全部完成。
#[test]
fn t_life_01_effect_is_visible_to_reentrant_owner_restart_and_awaited() {
    let driver = TestDriver::new();
    let root = driver.context();
    let log = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let log_in = log.clone();

    let fiber = root
        .plugin(
            TestPlugin::new("slow-effect", move |ctx| {
                let log = log_in.clone();
                Box::pin(async move {
                    // 异步 effect：注册先于 setup（setup 还要再 poll 一轮）
                    let setup_log = log.clone();
                    let _disposer = ctx.effect_async("slow", async move {
                        pending_once().await;
                        setup_log.borrow_mut().push("setup");
                        let cleanup_log = setup_log.clone();
                        Ok(Disposer::from_future(async move {
                            pending_once().await;
                            cleanup_log.borrow_mut().push("cleanup");
                        }))
                    })?;
                    log.borrow_mut().push("apply");
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();

    assert!(driver.block_on(fiber.await_settled()).is_ok());
    assert_eq!(fiber.state(), FiberState::Active, "apply 已经完成");

    // 重入 owner restart：卸载要 join 正在跑的 setup 与它收集到的 cleanup
    assert!(driver.block_on(fiber.restart()).is_ok());
    assert_eq!(fiber.state(), FiberState::Active);

    let log = log.borrow().clone();
    let apply = log
        .iter()
        .position(|item| *item == "apply")
        .expect("apply 跑过");
    let setup = log
        .iter()
        .position(|item| *item == "setup")
        .expect("setup 跑完");
    let cleanup = log
        .iter()
        .position(|item| *item == "cleanup")
        .expect("cleanup 跑完");
    assert!(apply < setup, "setup 在 apply 之后: {log:?}");
    assert!(
        setup < cleanup,
        "cleanup 在 setup 之后（restart 等到了两者）: {log:?}"
    );
}

/// T-LIFE-02 · 同步 setup 抛出时回滚已收集 cleanup 与 owner-list 条目。
///
/// m7：回滚必须是**同步**的——`ctx.effect` 返回之前就完成，断言在返回后立刻检查，
/// 不驱动任何队列、不 push 任务。
#[test]
fn t_life_02_sync_setup_error_rolls_back_collected_cleanups_and_owner_list() {
    let driver = TestDriver::new();
    let root = driver.context();
    let log = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let log_in = log.clone();

    let outcome = root.effect("outer", move |scope| {
        let log1 = log_in.clone();
        scope.effect("inner-1", move |_scope| {
            Ok(Disposer::from_fn(move || log1.borrow_mut().push("c1")))
        })?;
        let log2 = log_in.clone();
        scope.effect("inner-2", move |_scope| {
            Ok(Disposer::from_fn(move || log2.borrow_mut().push("c2")))
        })?;
        Err(CordisError::new(ErrorCode::Internal, "setup boom"))
    });

    let error = outcome.expect_err("setup 失败把错误上抛给调用方");
    assert_eq!(error.code, ErrorCode::Internal);
    assert_eq!(
        log.borrow().as_slice(),
        &["c2", "c1"],
        "已收集的清理按逆序回滚，且在 effect() 返回前就跑完"
    );
    assert!(
        root.fiber().effects().is_empty(),
        "setup 失败的 effect 从 owner-list 里撤掉"
    );
    assert_eq!(
        root.fiber().state(),
        FiberState::Active,
        "effect 失败不改 fiber 状态"
    );
    assert_eq!(driver.pending_tasks(), 0, "同步回滚不应该留下排队任务");
}

/// T-LIFE-03 · 同步 setup 失败后，重入 owner restart 等待异步 rollback。
#[test]
fn t_life_03_reentrant_restart_waits_for_async_rollback() {
    let driver = TestDriver::new();
    let root = driver.context();
    // 每一轮激活各有一道闸：只有第一轮那道会被测试打开
    let gates: Rc<RefCell<Vec<Gate>>> = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let gates_in = gates.clone();
    let log_in = log.clone();

    // 观察值带出来在测试主体断言：apply 里的 assert 会被内核的 panic 收口转成 plugin.panicked
    // （stderr 有 panic、test result 仍然 ok），属假绿（R15）。
    let setup_failed = Rc::new(Cell::new(false));
    let setup_failed_in = setup_failed.clone();
    let fiber = root
        .plugin(
            TestPlugin::new("async-rollback", move |ctx| {
                let gates = gates_in.clone();
                let log = log_in.clone();
                let setup_failed = setup_failed_in.clone();
                Box::pin(async move {
                    let gate = Gate::new();
                    gates.borrow_mut().push(gate.clone());
                    let outcome = ctx.effect("outer", |scope| {
                        let gate = gate.clone();
                        let log = log.clone();
                        // 已收集的清理是异步的：回滚要跨 await
                        scope.effect("inner", move |_scope| {
                            Ok(Disposer::from_future(async move {
                                gate.wait().await;
                                log.borrow_mut().push("rollback");
                            }))
                        })?;
                        Err(CordisError::new(ErrorCode::Internal, "setup boom"))
                    });
                    setup_failed.set(outcome.is_err());
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();

    driver.run_until_stalled();
    assert!(setup_failed.get(), "同步 setup 失败把错误上抛给调用方");
    assert_eq!(fiber.state(), FiberState::Active);
    assert!(log.borrow().is_empty(), "异步回滚卡在闸上");

    // 重入 owner restart：卸载必须等这条还没跑完的回滚
    let mut restart = driver.spin(fiber.restart());
    restart.step();
    assert!(log.borrow().is_empty(), "restart 还在等回滚");

    let first_gate = gates.borrow()[0].clone();
    first_gate.open();
    assert!(restart.run().is_ok());
    assert_eq!(
        log.borrow().as_slice(),
        &["rollback"],
        "restart 返回前，异步回滚已经完成（第二轮的回滚卡在自己的闸上，不在日志里）"
    );
}

/// T-LIFE-04 · 普通 teardown 同步；public disposer 单次执行。
#[test]
fn t_life_04_plain_teardown_is_synchronous_and_public_disposer_runs_once() {
    let driver = TestDriver::new();
    let root = driver.context();
    let runs = Rc::new(Cell::new(0u32));
    let runs_in = runs.clone();

    let disposer = root
        .effect("plain", move |_scope| {
            Ok(Disposer::from_fn(move || runs_in.set(runs_in.get() + 1)))
        })
        .expect("根 fiber 上注册 effect");

    // 普通 teardown：第一次 poll 就 Ready，不需要额外轮询
    let mut future = Box::pin(disposer.dispose());
    assert!(
        matches!(
            poll_once(&mut future, &support::flag_waker().0),
            std::task::Poll::Ready(())
        ),
        "同步清理就地完成"
    );
    assert_eq!(runs.get(), 1);

    // public disposer 单次执行：再调两次都 join 同一次，不重跑
    let mut second = Box::pin(disposer.dispose());
    assert!(matches!(
        poll_once(&mut second, &support::flag_waker().0),
        std::task::Poll::Ready(())
    ));
    let mut third = Box::pin(disposer.dispose());
    assert!(matches!(
        poll_once(&mut third, &support::flag_waker().0),
        std::task::Poll::Ready(())
    ));
    assert_eq!(runs.get(), 1, "disposer 只跑一次");
    assert!(disposer.is_disposed());
    let _ = driver;
}

/// T-LIFE-05 · unloading 期间拒绝新 effect 注册。
#[test]
fn t_life_05_registration_rejected_while_unloading() {
    let driver = TestDriver::new();
    let root = driver.context();
    let outcome = Rc::new(RefCell::new(None::<ErrorCode>));
    let outcome_in = outcome.clone();

    let fiber = root
        .plugin(
            TestPlugin::new("unloading-gate", move |ctx| {
                let outcome = outcome_in.clone();
                Box::pin(async move {
                    let probe_ctx = ctx.clone();
                    ctx.effect("probe", move |_scope| {
                        Ok(Disposer::from_fn(move || {
                            // 卸载期注册：被注册门拒绝
                            let result = probe_ctx.effect("late", |_scope| Ok(Disposer::noop()));
                            *outcome.borrow_mut() = Some(result.expect_err("应被拒绝").code);
                        }))
                    })?;
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();

    assert!(driver.block_on(fiber.await_settled()).is_ok());
    driver.block_on(fiber.dispose());
    assert_eq!(
        *outcome.borrow(),
        Some(ErrorCode::LifecycleInactiveEffect),
        "卸载期注册 effect 报 lifecycle.inactive_effect"
    );

    // dispose 之后同样拒绝：同步入口与异步入口都能看到拒绝（M1）
    let error = fiber
        .ctx()
        .effect("after", |_scope| Ok(Disposer::noop()))
        .expect_err("已 dispose 的 fiber 不能再注册 effect");
    assert_eq!(error.code, ErrorCode::LifecycleInactiveEffect);
    let error = fiber
        .ctx()
        .effect_async("after-async", async { Ok(Disposer::noop()) })
        .expect_err("已 dispose 的 fiber 不能再注册异步 effect");
    assert_eq!(error.code, ErrorCode::LifecycleInactiveEffect);
}

/// T-LIFE-06 · 子 fiber PENDING / LOADING 期间 effect 注册仍合法。
#[test]
fn t_life_06_registration_allowed_while_pending_or_loading() {
    let driver = TestDriver::new();
    let root = driver.context();

    // PENDING：依赖查不到实现的子 fiber
    let pending = root
        .plugin(
            TestPlugin::with_inject("pending-child", Inject::of(&["svc"]), |_ctx| {
                Box::pin(async { Ok(()) })
            }),
            Value::Null,
        )
        .unwrap();
    driver.run_until_stalled();
    assert_eq!(pending.state(), FiberState::Pending);
    let disposer = pending
        .ctx()
        .effect("pre-activation", |_scope| Ok(Disposer::noop()))
        .expect("Pending 期间注册合法");
    assert!(!disposer.is_disposed());
    assert_eq!(pending.effects().len(), 1);

    // LOADING：apply 期间注册
    let registered = Rc::new(Cell::new(false));
    let registered_in = registered.clone();
    // 观察到的状态带出来断言（R15：apply 里的 assert 会被 panic 收口吃掉）。
    let observed = Rc::new(RefCell::new(None));
    let observed_in = observed.clone();
    let loading = root
        .plugin(
            TestPlugin::new("loading-child", move |ctx| {
                let registered = registered_in.clone();
                let observed = observed_in.clone();
                Box::pin(async move {
                    *observed.borrow_mut() = Some(ctx.fiber().state());
                    let outcome = ctx.effect("during-loading", |_scope| Ok(Disposer::noop()));
                    registered.set(outcome.is_ok());
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();
    assert!(driver.block_on(loading.await_settled()).is_ok());
    assert_eq!(
        *observed.borrow(),
        Some(FiberState::Loading),
        "apply 期间是 Loading"
    );
    assert!(registered.get(), "Loading 期间注册合法");
    assert_eq!(loading.state(), FiberState::Active);
    assert_eq!(loading.effects().len(), 1);
}

/// T-LIFE-10 · LOADING 父 fiber join 在 unload 快照前启动的子清理。
#[test]
fn t_life_10_loading_parent_joins_child_cleanup_started_before_snapshot() {
    let driver = TestDriver::new();
    let root = driver.context();
    let gate = Gate::new();
    let log = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let gate_in = gate.clone();
    let log_in = log.clone();

    let fiber = root
        .plugin(
            TestPlugin::new("loading-parent", move |ctx| {
                let gate = gate_in.clone();
                let log = log_in.clone();
                Box::pin(async move {
                    // 父 fiber 此刻是 LOADING：注册子 effect，并先把它的清理启动起来
                    let gate = gate.clone();
                    let log = log.clone();
                    let child = ctx.effect("child", move |_scope| {
                        Ok(Disposer::from_future(async move {
                            gate.wait().await;
                            log.borrow_mut().push("child-cleanup");
                        }))
                    })?;
                    // 先把清理启动起来（不等它）：触发了就够，等待留给父 fiber 的卸载。
                    drop(child.dispose());
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();

    driver.run_until_stalled();
    assert_eq!(fiber.state(), FiberState::Active);
    assert!(log.borrow().is_empty(), "子清理卡在闸上，还没跑完");

    // 卸载：必须 join 这条在 unload 快照前就已经启动的子清理
    let mut dispose = driver.spin(fiber.dispose());
    dispose.step();
    assert!(log.borrow().is_empty(), "卸载还在等子清理");

    gate.open();
    dispose.run();
    assert_eq!(
        log.borrow().as_slice(),
        &["child-cleanup"],
        "父 fiber 的卸载 join 了快照前启动的子清理"
    );
    assert_eq!(fiber.state(), FiberState::Disposed);
}

/// 同步 effect setup 里的 panic 要被收口成「setup 失败」并回滚（评审 B1），
/// 不能留下 setup 永不完成的节点（否则 owner 的卸载会永久 join 在 setup 屏障上）。
#[test]
fn sync_effect_setup_panic_converges_and_rolls_back() {
    let driver = TestDriver::new();
    let root = driver.context();
    let log = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let log_in = log.clone();

    let outcome = root.effect("exploding", move |scope| {
        let log = log_in.clone();
        scope.effect("inner", move |_scope| {
            Ok(Disposer::from_fn(move || {
                log.borrow_mut().push("rolled-back")
            }))
        })?;
        panic!("setup panics");
    });

    let error = outcome.expect_err("setup 里的 panic 要收敛成一个错误");
    assert_eq!(
        error.code,
        ErrorCode::PluginPanicked,
        "panic 归 plugin.panicked"
    );
    assert_eq!(
        log.borrow().as_slice(),
        &["rolled-back"],
        "panic 前收集到的清理要回滚（同步，effect() 返回前完成）"
    );
    assert!(
        root.fiber().effects().is_empty(),
        "panic 的 effect 不留条目"
    );

    // 内核状态没被弄坏：还能继续注册，而且 owner 的卸载不会挂在 setup 屏障上
    let disposer = root
        .effect("after-panic", |_scope| Ok(Disposer::noop()))
        .expect("panic 之后还能注册 effect");
    assert!(!disposer.is_disposed());
    let restarted = driver.block_on(root.fiber().restart());
    assert!(restarted.is_ok(), "owner 的卸载/重启不会被 setup 屏障挂住");
    assert_eq!(root.fiber().state(), FiberState::Active);
}

/// 返工 4（验收 minor）：`Disposer::is_disposed()` 的文档是「是否已经触发或完成清理」——
/// owner fiber 的卸载把这条 effect 清理跑完并摘表之后，即使没人再调这个 Disposer，也要报 `true`。
#[test]
fn is_disposed_reports_cleanup_done_by_the_owner_fiber() {
    let driver = TestDriver::new();
    let root = driver.context();
    let slot: Rc<RefCell<Option<Disposer>>> = Rc::new(RefCell::new(None));
    let slot_in = slot.clone();
    let cleaned = Rc::new(Cell::new(0u32));
    let cleaned_in = cleaned.clone();

    let fiber = root
        .plugin(
            TestPlugin::new("owns-effect", move |ctx| {
                let slot = slot_in.clone();
                let cleaned = cleaned_in.clone();
                Box::pin(async move {
                    let disposer = ctx.effect("probe", move |_scope| {
                        let cleaned = cleaned.clone();
                        Ok(Disposer::from_fn(move || cleaned.set(cleaned.get() + 1)))
                    })?;
                    *slot.borrow_mut() = Some(disposer);
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();
    assert!(driver.block_on(fiber.await_settled()).is_ok());

    let disposer = slot
        .borrow()
        .clone()
        .expect("插件把自己的 effect 的 Disposer 存了下来");
    assert!(!disposer.is_disposed(), "还没清理");

    // owner fiber 卸载：清理由内核跑完，没人再调这个 Disposer
    driver.block_on(fiber.dispose());
    assert_eq!(cleaned.get(), 1, "清理跑过了");
    assert!(
        disposer.is_disposed(),
        "清理已完成即 true（不区分是谁触发的）"
    );

    // 之后再 dispose 它：幂等，不重跑
    driver.block_on(disposer.dispose());
    assert_eq!(cleaned.get(), 1, "不重跑");
}

/// 返工 3（major）：没有执行器（`Context::root()`）时，`effect_async` 的 setup 必须能被等待点
/// 推进并收敛——不能出现「节点已入表、setup 永不开始、清理永久等 setup 屏障」的挂死。
#[test]
fn no_executor_effect_async_converges_when_awaited() {
    /// 没有执行器时的最小驱动：反复 poll 一个未来（内核的等待点会自己推进停放的 setup）。
    fn drive<F: std::future::Future>(fut: F) -> F::Output {
        let mut fut = Box::pin(fut);
        let (waker, _) = support::flag_waker();
        for _ in 0..10_000 {
            if let std::task::Poll::Ready(value) = poll_once(&mut fut, &waker) {
                return value;
            }
        }
        panic!("drive: 未来在 10000 次轮询内没有完成（停放的 setup 没有被推进？）");
    }

    let root = Context::root();
    let log = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let log_in = log.clone();
    let disposer = root
        .effect_async("async-without-executor", async move {
            pending_once().await;
            let log = log_in.clone();
            Ok(Disposer::from_fn(move || log.borrow_mut().push("cleanup")))
        })
        .expect("根 fiber 上注册异步 effect");
    assert!(log.borrow().is_empty(), "没有执行器：setup 还没被驱动");

    // 等这个 Disposer：等待点把停放的 setup 推起来，再跑它产出的清理
    drive(disposer.dispose());
    assert_eq!(
        log.borrow().as_slice(),
        &["cleanup"],
        "等待点把停放的异步 setup 推到收敛"
    );
    assert!(
        root.fiber().effects().is_empty(),
        "清理完成后节点从归属列表摘掉（不是挂着的空节点）"
    );

    // 同一个 fiber 的卸载也不会被 setup 屏障挂住
    let log2 = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let log2_in = log2.clone();
    let fiber = root
        .plugin(
            TestPlugin::new("no-executor", move |ctx| {
                let log = log2_in.clone();
                Box::pin(async move {
                    let _ = ctx.effect_async("slow", async move {
                        pending_once().await;
                        log.borrow_mut().push("setup");
                        let log = log.clone();
                        Ok(Disposer::from_fn(move || log.borrow_mut().push("cleanup")))
                    })?;
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();
    assert!(drive(fiber.await_settled()).is_ok());
    assert_eq!(fiber.state(), FiberState::Active);
    drive(fiber.dispose());
    assert_eq!(fiber.state(), FiberState::Disposed);
    assert_eq!(
        log2.borrow().as_slice(),
        &["setup", "cleanup"],
        "卸载把停放的 setup 推完，并跑了它产出的清理"
    );
}

/// m4（返工）：清理次序的口径——同一个 effect 内逆注册序：先按逆序清子 effect，
/// 最后跑自己的 disposer（设计没定义，本卡定下并在这里钉住，见 PR §4）。
#[test]
fn cleanup_order_runs_child_effects_in_reverse_then_own_disposer() {
    let driver = TestDriver::new();
    let root = driver.context();
    let log = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let log_in = log.clone();

    let disposer = root
        .effect("parent", move |scope| {
            let log1 = log_in.clone();
            scope.effect("child-1", move |_scope| {
                Ok(Disposer::from_fn(move || log1.borrow_mut().push("child-1")))
            })?;
            let log2 = log_in.clone();
            scope.effect("child-2", move |_scope| {
                Ok(Disposer::from_fn(move || log2.borrow_mut().push("child-2")))
            })?;
            let own = log_in.clone();
            Ok(Disposer::from_fn(move || own.borrow_mut().push("own")))
        })
        .expect("注册带两个子 effect 的 effect");

    // m3：诊断树要能表达父子关系（§6.5 的 parent）
    let snapshot = root.fiber().effects();
    assert_eq!(snapshot.len(), 1, "一个顶层 effect");
    let parent = &snapshot[0];
    assert_eq!(parent.label(), "parent");
    assert!(parent.parent().is_none(), "顶层 effect 没有父");
    assert_eq!(parent.children().len(), 2, "两个子 effect");
    assert_eq!(
        parent.children()[0].parent(),
        Some(parent.id()),
        "子 effect 带父指针"
    );
    assert_eq!(parent.children()[1].parent(), Some(parent.id()));

    driver.block_on(disposer.dispose());
    assert_eq!(
        log.borrow().as_slice(),
        &["child-2", "child-1", "own"],
        "子 effect 逆序清理，自己的 disposer 最后"
    );
}
