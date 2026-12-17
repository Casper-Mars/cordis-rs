//! T-LIFE-01–06、T-LIFE-10：Effect 归属、清理顺序、注册门与重入。
//! 判据来源：docs/test-baseline.md §1 的用例表（每条保留行为描述），
//! 设计 docs/tech/m1-kernel-design-v1.1.md §6.5 / §8.3。

mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use cordis_core::{
    Context, CordisError, Disposer, ErrorCode, FiberState, Inject,
};
use serde_json::Value;
use support::{block_on, pending_once, poll_once, Gate, Spin, TestPlugin};

/// T-LIFE-01 · effect 对重入 owner restart 可见，并等待 setup 与 cleanup 全部完成。
#[test]
fn t_life_01_effect_is_visible_to_reentrant_owner_restart_and_awaited() {
    let root = Context::root();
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
                    });
                    log.borrow_mut().push("apply");
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();

    assert!(block_on(fiber.await_settled()).is_ok());
    assert_eq!(fiber.state(), FiberState::Active, "apply 已经完成");

    // 重入 owner restart：卸载要 join 正在跑的 setup 与它收集到的 cleanup
    assert!(block_on(fiber.restart()).is_ok());
    assert_eq!(fiber.state(), FiberState::Active);

    let log = log.borrow().clone();
    let apply = log.iter().position(|item| *item == "apply").expect("apply 跑过");
    let setup = log.iter().position(|item| *item == "setup").expect("setup 跑完");
    let cleanup = log
        .iter()
        .position(|item| *item == "cleanup")
        .expect("cleanup 跑完");
    assert!(apply < setup, "setup 在 apply 之后: {log:?}");
    assert!(setup < cleanup, "cleanup 在 setup 之后（restart 等到了两者）: {log:?}");
}

/// T-LIFE-02 · 同步 setup 抛出时回滚已收集 cleanup 与 owner-list 条目。
#[test]
fn t_life_02_sync_setup_error_rolls_back_collected_cleanups_and_owner_list() {
    let root = Context::root();
    let log = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let log_in = log.clone();
    let errored = Rc::new(Cell::new(false));
    let errored_in = errored.clone();

    let fiber = root
        .plugin(
            TestPlugin::new("failing-setup", move |ctx| {
                let log = log_in.clone();
                let errored = errored_in.clone();
                Box::pin(async move {
                    let outcome = ctx.effect("outer", |scope| {
                        let log1 = log.clone();
                        scope.effect("inner-1", move |_scope| {
                            Ok(Disposer::from_fn(move || log1.borrow_mut().push("c1")))
                        })?;
                        let log2 = log.clone();
                        scope.effect("inner-2", move |_scope| {
                            Ok(Disposer::from_fn(move || log2.borrow_mut().push("c2")))
                        })?;
                        Err(CordisError::new(ErrorCode::Internal, "setup boom"))
                    });
                    errored.set(outcome.is_err());
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();

    assert!(block_on(fiber.await_settled()).is_ok());
    assert!(errored.get(), "setup 失败把错误上抛给调用方");
    assert_eq!(
        log.borrow().as_slice(),
        &["c2", "c1"],
        "已收集的清理按逆序回滚"
    );
    assert!(
        fiber.effects().is_empty(),
        "setup 失败的 effect 从 owner-list 里撤掉: {:?}",
        fiber.effects()
    );
    assert_eq!(fiber.state(), FiberState::Active, "effect 失败不改 fiber 状态");
}

/// T-LIFE-03 · 同步 setup 失败后，重入 owner restart 等待异步 rollback。
#[test]
fn t_life_03_reentrant_restart_waits_for_async_rollback() {
    let root = Context::root();
    // 每一轮激活各有一道闸：只有第一轮那道会被测试打开
    let gates: Rc<RefCell<Vec<Gate>>> = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let gates_in = gates.clone();
    let log_in = log.clone();

    let fiber = root
        .plugin(
            TestPlugin::new("async-rollback", move |ctx| {
                let gates = gates_in.clone();
                let log = log_in.clone();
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
                    assert!(outcome.is_err());
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();

    root.drive_pending();
    assert_eq!(fiber.state(), FiberState::Active);
    assert!(log.borrow().is_empty(), "异步回滚卡在闸上");

    // 重入 owner restart：卸载必须等这条还没跑完的回滚
    let mut restart = Spin::new(fiber.restart());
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
    let root = Context::root();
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
        matches!(poll_once(&mut future), std::task::Poll::Ready(())),
        "同步清理就地完成"
    );
    assert_eq!(runs.get(), 1);

    // public disposer 单次执行：再调两次都 join 同一次，不重跑
    let mut second = Box::pin(disposer.dispose());
    assert!(matches!(poll_once(&mut second), std::task::Poll::Ready(())));
    let mut third = Box::pin(disposer.dispose());
    assert!(matches!(poll_once(&mut third), std::task::Poll::Ready(())));
    assert_eq!(runs.get(), 1, "disposer 只跑一次");
    assert!(disposer.is_disposed());
}

/// T-LIFE-05 · unloading 期间拒绝新 effect 注册。
#[test]
fn t_life_05_registration_rejected_while_unloading() {
    let root = Context::root();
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

    assert!(block_on(fiber.await_settled()).is_ok());
    block_on(fiber.dispose());
    assert_eq!(
        *outcome.borrow(),
        Some(ErrorCode::LifecycleInactiveEffect),
        "卸载期注册 effect 报 lifecycle.inactive_effect"
    );

    // dispose 之后同样拒绝
    let error = fiber
        .ctx()
        .effect("after", |_scope| Ok(Disposer::noop()))
        .expect_err("已 dispose 的 fiber 不能再注册 effect");
    assert_eq!(error.code, ErrorCode::LifecycleInactiveEffect);
}

/// T-LIFE-06 · 子 fiber PENDING / LOADING 期间 effect 注册仍合法。
#[test]
fn t_life_06_registration_allowed_while_pending_or_loading() {
    let root = Context::root();

    // PENDING：依赖查不到实现的子 fiber
    let pending = root
        .plugin(
            TestPlugin::with_inject(
                "pending-child",
                Inject::of(&["svc"]),
                |_ctx| Box::pin(async { Ok(()) }),
            ),
            Value::Null,
        )
        .unwrap();
    root.drive_pending();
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
    let loading = root
        .plugin(
            TestPlugin::new("loading-child", move |ctx| {
                let registered = registered_in.clone();
                Box::pin(async move {
                    let state_while_applying = ctx.fiber().state();
                    assert_eq!(state_while_applying, FiberState::Loading);
                    let outcome = ctx.effect("during-loading", |_scope| Ok(Disposer::noop()));
                    registered.set(outcome.is_ok());
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();
    assert!(block_on(loading.await_settled()).is_ok());
    assert!(registered.get(), "Loading 期间注册合法");
    assert_eq!(loading.state(), FiberState::Active);
    assert_eq!(loading.effects().len(), 1);
}

/// T-LIFE-10 · LOADING 父 fiber join 在 unload 快照前启动的子清理。
#[test]
fn t_life_10_loading_parent_joins_child_cleanup_started_before_snapshot() {
    let root = Context::root();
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
                    let _ = child.dispose();
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();

    root.drive_pending();
    assert_eq!(fiber.state(), FiberState::Active);
    assert!(log.borrow().is_empty(), "子清理卡在闸上，还没跑完");

    // 卸载：必须 join 这条在 unload 快照前就已经启动的子清理
    let mut dispose = Spin::new(fiber.dispose());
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
