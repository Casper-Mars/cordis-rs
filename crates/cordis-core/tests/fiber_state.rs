//! S-STATE-01–06：Fiber 六态与转移（K4、K3）。
//! 判据来源：docs/tech/m1-kernel-design-v1.1.md §10.1 的 S-STATE 组，按顺序编号。
//!
//! | 用例 | 钉的东西 |
//! | --- | --- |
//! | `s_state_01_six_state_transition_matrix` | 六态转移矩阵（可达转移逐条断言） |
//! | `s_state_02_superseded_activation_does_not_overwrite_new_target` | 被取代的激活不覆盖新目标 |
//! | `s_state_03_failed_recovers_only_through_update` | Failed 只能 update() 恢复 |
//! | `s_state_04_restart_and_dispose_semantics` | restart / dispose 语义与 dispose 之后的拒绝 |
//! | `s_state_05_root_fiber_dispose_equals_restart` | 根 fiber 的 dispose == restart |
//! | `s_state_06_await_settled_rethrows_startup_error` | await_settled 重抛启动错误 |
//! | `dispose_reports_disposed_before_the_transition_task_runs` | dispose 清 uid 后、转移没跑完时 state() 就给 Disposed |

mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use cordis_core::{Context, CordisError, Disposer, ErrorCode, FiberState, Inject};
use serde_json::{json, Value};
use support::{spin_until, TestDriver, TestPlugin};

/// 带探针 effect 的测试插件：apply 里记录状态、清理里也记录状态。
fn probe_plugin(
    seen: Rc<RefCell<Vec<&'static str>>>,
    name: &'static str,
) -> TestPlugin<
    impl Fn(Context) -> cordis_core::LocalBoxFuture<'static, Result<(), CordisError>> + 'static,
> {
    let apply_seen = seen.clone();
    let cleanup_seen = seen.clone();
    TestPlugin::new(name, move |ctx| {
        let apply_seen = apply_seen.clone();
        let cleanup_seen = cleanup_seen.clone();
        let state = ctx.fiber().state();
        Box::pin(async move {
            apply_seen.borrow_mut().push(match state {
                FiberState::Loading => "apply:Loading",
                FiberState::Pending => "apply:Pending",
                _ => "apply:other",
            });
            let fiber = ctx.fiber();
            ctx.effect("probe", move |_scope| {
                Ok(Disposer::from_fn(move || {
                    let during = fiber.state();
                    cleanup_seen.borrow_mut().push(match during {
                        FiberState::Unloading => "cleanup:Unloading",
                        _ => "cleanup:other",
                    });
                }))
            })?;
            Ok(())
        })
    })
}

/// S-STATE-01 · K4：六态转移矩阵（卡 1 走得到的转移逐条断言）。
///
/// 卡 1 没有服务表，所以「依赖就绪」这条路径走不到：`Pending → Loading`（以及反向的
/// `Unloading → Pending`）要等下一张卡的服务注册表。这里断言的是其余的转移。
#[test]
fn s_state_01_six_state_transition_matrix() {
    let driver = TestDriver::new();
    let root = driver.context();

    // ① 停在 Pending：声明的依赖查不到实现
    let pending = root
        .plugin(
            TestPlugin::with_inject("needs-service", Inject::of(&["svc"]), |_ctx| {
                Box::pin(async { Ok(()) })
            }),
            Value::Null,
        )
        .unwrap();
    driver.run_until_stalled();
    assert_eq!(pending.state(), FiberState::Pending, "缺依赖 → Pending");

    // ② Pending → Loading → Active
    let seen = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let fiber = root
        .plugin(
            probe_plugin(seen.clone(), "matrix"),
            json!({ "tag": "activation" }),
        )
        .unwrap();
    assert_eq!(
        fiber.state(),
        FiberState::Loading,
        "转移排好、还没被驱动：已经是 Loading（激活进行中）"
    );
    assert!(
        fiber.config_effective().is_none(),
        "还没激活过就没有有效配置"
    );
    assert!(driver.block_on(fiber.await_settled()).is_ok());
    assert_eq!(fiber.state(), FiberState::Active, "apply 成功 → Active");
    assert_eq!(
        seen.borrow().as_slice(),
        &["apply:Loading"],
        "apply 期间是 Loading"
    );
    assert_eq!(
        fiber.config_effective(),
        Some(json!({ "tag": "activation" })),
        "激活时也写 config_effective（§6.4，m5）"
    );

    // ③ Active → Unloading → Active（restart）：清理期间是 Unloading
    assert!(driver.block_on(fiber.restart()).is_ok());
    assert_eq!(fiber.state(), FiberState::Active, "restart 之后回到 Active");
    assert_eq!(
        seen.borrow().as_slice(),
        &["apply:Loading", "cleanup:Unloading", "apply:Loading"],
        "restart 走 Active → Unloading → Active"
    );

    // ④ Active → Unloading → Disposed（dispose）
    seen.borrow_mut().clear();
    driver.block_on(fiber.dispose());
    assert_eq!(
        fiber.state(),
        FiberState::Disposed,
        "dispose 之后是 Disposed"
    );
    assert_eq!(seen.borrow().as_slice(), &["cleanup:Unloading"]);

    // ⑤ Loading → Failed，然后 Failed → Loading → Active（只有 update 能恢复）
    let calls = Rc::new(Cell::new(0u32));
    let calls_in = calls.clone();
    // 观察到的状态带出来断言（R15：apply 里的 assert 会被 panic 收口吃掉）。
    let observed = Rc::new(RefCell::new(Vec::<FiberState>::new()));
    let observed_in = observed.clone();
    let failing = root
        .plugin(
            TestPlugin::new("fails-once", move |ctx| {
                let calls = calls_in.clone();
                let observed = observed_in.clone();
                let state = ctx.fiber().state();
                Box::pin(async move {
                    observed.borrow_mut().push(state);
                    let n = calls.get() + 1;
                    calls.set(n);
                    if n == 1 {
                        Err(CordisError::new(
                            ErrorCode::Internal,
                            "first activation fails",
                        ))
                    } else {
                        Ok(())
                    }
                })
            }),
            Value::Null,
        )
        .unwrap();
    assert!(driver.block_on(failing.await_settled()).is_err());
    assert_eq!(
        observed.borrow().as_slice(),
        &[FiberState::Loading],
        "apply 期间是 Loading"
    );
    assert_eq!(failing.state(), FiberState::Failed, "apply 失败 → Failed");
    assert!(driver.block_on(failing.update(json!({ "v": 1 }))).is_ok());
    assert_eq!(
        failing.state(),
        FiberState::Active,
        "update 清 error 后重新激活"
    );
    assert_eq!(calls.get(), 2);
}

/// S-STATE-02 · K4：被取代的激活要清理，但不覆盖新目标。
#[test]
fn s_state_02_superseded_activation_does_not_overwrite_new_target() {
    let driver = TestDriver::new();
    let root = driver.context();
    let gate = support::Gate::new();
    let gate_in = gate.clone();
    // 每次激活记录「开跑时看到的 config_revision」
    let seen_config = Rc::new(RefCell::new(Vec::<u64>::new()));
    let seen_in = seen_config.clone();

    let fiber = root
        .plugin(
            TestPlugin::new("gated", move |ctx| {
                let gate = gate_in.clone();
                let seen = seen_in.clone();
                let fiber = ctx.fiber();
                let first = fiber.config_revision() == 0;
                let snapshot = fiber.config_effective();
                Box::pin(async move {
                    seen.borrow_mut().push(
                        snapshot
                            .as_ref()
                            .map(|value| value["v"].as_u64().unwrap_or(0))
                            .unwrap_or(0),
                    );
                    if first {
                        // 第一次激活卡在闸上，等着被 update 取代
                        gate.wait().await;
                    }
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();

    // 让第一次激活起来并停在 Loading（apply 卡在闸上）：等它真的进了 apply
    let mut settle = driver.spin(fiber.await_settled());
    spin_until(&mut settle, || !seen_config.borrow().is_empty());
    assert_eq!(
        fiber.state(),
        FiberState::Loading,
        "apply 卡在闸上时是 Loading"
    );
    assert_eq!(
        seen_config.borrow().as_slice(),
        &[0],
        "第一次激活先用原配置"
    );

    // 更新：换配置 → 配置轮次变 → 正在跑的那次激活被取代（m2：epoch 不含 config_revision）
    let mut update = driver.spin(fiber.update(json!({ "v": 2 })));
    update.step();
    assert_eq!(fiber.config_revision(), 1);
    assert_eq!(
        fiber.config_effective(),
        Some(json!({ "v": 2 })),
        "更新先写缓存：被取代的激活不能拿旧配置盖掉它"
    );

    gate.open();
    assert!(update.run().is_ok());
    assert!(settle.run().is_ok());

    assert_eq!(fiber.state(), FiberState::Active, "新目标照常就绪");
    assert_eq!(fiber.error(), None, "被取代的激活不写 error");
    assert_eq!(
        seen_config.borrow().as_slice(),
        &[0, 2],
        "被取代的激活不覆盖新目标：新一次激活用的是最新配置"
    );
    assert_eq!(fiber.config_raw(), json!({ "v": 2 }));
}

/// S-STATE-03 · K3、K4：Failed 只能靠 update() 恢复（restart 不清 error）。
#[test]
fn s_state_03_failed_recovers_only_through_update() {
    let driver = TestDriver::new();
    let root = driver.context();
    let calls = Rc::new(Cell::new(0u32));
    let calls_in = calls.clone();
    let fiber = root
        .plugin(
            TestPlugin::new("fails-once", move |_ctx| {
                let calls = calls_in.clone();
                Box::pin(async move {
                    let n = calls.get() + 1;
                    calls.set(n);
                    if n == 1 {
                        Err(CordisError::new(
                            ErrorCode::Internal,
                            "first activation fails",
                        ))
                    } else {
                        Ok(())
                    }
                })
            }),
            Value::Null,
        )
        .unwrap();

    let outcome = driver.block_on(fiber.await_settled());
    assert!(outcome.is_err(), "await_settled 重抛启动错误");
    assert_eq!(fiber.state(), FiberState::Failed);
    assert_eq!(calls.get(), 1);

    // restart() 不清 error：Failed 的 fiber 不会重试。
    // 而且 restart 途中状态也要是 Failed（返工 4 minor）：§6.4 的转移表里
    // Failed → Loading 只有「update() 清 error 后重算」一条。
    let mut restarting = Box::pin(fiber.restart());
    let (waker, _) = support::flag_waker();
    assert!(
        support::poll_once(&mut restarting, &waker).is_pending(),
        "restart 还没有收敛"
    );
    assert_eq!(
        fiber.state(),
        FiberState::Failed,
        "Failed 的 fiber 在 restart 途中仍报 Failed"
    );
    let outcome = driver.block_on(restarting);
    assert!(outcome.is_err(), "restart 不清 error，仍然重抛");
    assert_eq!(fiber.state(), FiberState::Failed);
    assert_eq!(calls.get(), 1, "Failed 之后 restart 不重跑 apply");
    assert_eq!(
        fiber.revision(),
        1,
        "restart 只递增一次（不会因为 Failed 反复重算）"
    );
    let before = fiber.revision();
    let _ = driver.block_on(fiber.restart());
    assert_eq!(fiber.revision(), before + 1, "每次 restart 恰好 +1");

    // update() 是唯一清 error 的入口：清完必须真的重新走一次激活（m2：epoch 没变也要重挂）
    let outcome = driver.block_on(fiber.update(json!({ "v": 1 })));
    assert!(outcome.is_ok());
    assert_eq!(fiber.state(), FiberState::Active);
    assert_eq!(fiber.error(), None);
    assert_eq!(fiber.config_revision(), 1);
    assert_eq!(calls.get(), 2, "update 清 error 后重算并重新激活");
}

/// S-STATE-04 · K4：restart 与 dispose 的语义（revision、清理、拒绝）。
#[test]
fn s_state_04_restart_and_dispose_semantics() {
    let driver = TestDriver::new();
    let root = driver.context();
    let applies = Rc::new(Cell::new(0u32));
    let cleaned = Rc::new(Cell::new(0u32));
    let applies_in = applies.clone();
    let cleaned_in = cleaned.clone();

    let fiber = root
        .plugin(
            TestPlugin::new("restartable", move |ctx| {
                let applies = applies_in.clone();
                let cleaned = cleaned_in.clone();
                Box::pin(async move {
                    applies.set(applies.get() + 1);
                    ctx.effect("probe", move |_scope| {
                        let cleaned = cleaned.clone();
                        Ok(Disposer::from_fn(move || cleaned.set(cleaned.get() + 1)))
                    })?;
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();

    assert!(driver.block_on(fiber.await_settled()).is_ok());
    assert_eq!(applies.get(), 1);
    assert_eq!(fiber.revision(), 0);
    assert_eq!(fiber.effects().len(), 1, "激活后有一条顶层 effect");

    // restart：revision+1 → 卸载上一代 → 重新激活
    assert!(driver.block_on(fiber.restart()).is_ok());
    assert_eq!(fiber.revision(), 1);
    assert_eq!(applies.get(), 2);
    assert_eq!(cleaned.get(), 1, "restart 清掉上一代的 effect");
    assert_eq!(fiber.state(), FiberState::Active);

    // dispose：uid 清空；返回时清理已经完成
    driver.block_on(fiber.dispose());
    assert_eq!(fiber.uid(), None);
    assert_eq!(fiber.state(), FiberState::Disposed);
    assert_eq!(cleaned.get(), 2, "dispose 等清理完成才返回");
    assert!(fiber.effects().is_empty(), "卸载后顶层 effect 清空");

    // dispose 之后：restart / update / effect 全部拒绝
    let error = driver.block_on(fiber.restart()).unwrap_err();
    assert_eq!(error.code, ErrorCode::LifecycleInactiveContext);
    let error = driver.block_on(fiber.update(json!({}))).unwrap_err();
    assert_eq!(error.code, ErrorCode::LifecycleInactiveContext);
    let error = fiber
        .ctx()
        .effect("late", |_scope| Ok(Disposer::noop()))
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::LifecycleInactiveEffect);
}

/// 返工 3（minor）：dispose 把 `uid` 置 `None` 之后、转移任务还没跑完时，`state()` 要按 §6.4 的
/// 判定顺序第一条给出 `Disposed` —— 不能被一个过期的 `Pending`（`transient` 的初值）盖住。
///
/// 做法：poll 一次 `dispose()` 但不推进执行器——此刻 uid 已经清了，转移任务还在队列里。
#[test]
fn dispose_reports_disposed_before_the_transition_task_runs() {
    let driver = TestDriver::new();
    let root = driver.context();
    let fiber = root
        .plugin(
            TestPlugin::new("dispose-window", |ctx| {
                Box::pin(async move {
                    ctx.effect("slow", |_scope| {
                        Ok(Disposer::from_future(async {
                            support::pending_once().await;
                        }))
                    })?;
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();
    assert!(driver.block_on(fiber.await_settled()).is_ok());
    assert_eq!(fiber.state(), FiberState::Active);

    let (waker, _) = support::flag_waker();
    let mut disposing = Box::pin(fiber.dispose());
    assert!(
        support::poll_once(&mut disposing, &waker).is_pending(),
        "清理还没跑完 → dispose 是 Pending"
    );
    // 不推进执行器：转移任务还在队列里，但 uid 已经清了
    assert_eq!(fiber.uid(), None);
    assert_eq!(
        fiber.state(),
        FiberState::Disposed,
        "uid 已清 → 判定顺序第一条给 Disposed（不是过期的 Pending）"
    );

    // 推完：卸载期间是 Unloading，收尾之后回到 Disposed
    driver.run_until_stalled();
    assert_eq!(fiber.state(), FiberState::Disposed);
    driver.block_on(disposing);
    assert_eq!(fiber.state(), FiberState::Disposed);
    assert!(fiber.effects().is_empty());
}

/// S-STATE-05 · K4：根 fiber 的 dispose() 等于 restart()。
#[test]
fn s_state_05_root_fiber_dispose_equals_restart() {
    let driver = TestDriver::new();
    let root = driver.context();
    let root_fiber = root.fiber();
    assert_eq!(root_fiber.uid(), Some(0), "根 fiber uid = 0");
    assert_eq!(root_fiber.state(), FiberState::Active);
    assert_eq!(root_fiber.revision(), 0);

    // 根 fiber 下挂一个插件，它有可观察的清理
    let cleaned = Rc::new(Cell::new(0u32));
    let cleaned_in = cleaned.clone();
    let child = root
        .plugin(
            TestPlugin::new("child", move |ctx| {
                let cleaned = cleaned_in.clone();
                Box::pin(async move {
                    ctx.effect("child-probe", move |_scope| {
                        let cleaned = cleaned.clone();
                        Ok(Disposer::from_fn(move || cleaned.set(cleaned.get() + 1)))
                    })?;
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();
    assert!(driver.block_on(child.await_settled()).is_ok());

    // 根 fiber 的 dispose 不是「置 Disposed」，而是 restart：revision 递增、根继续 Active
    driver.block_on(root_fiber.dispose());
    assert_eq!(
        root_fiber.state(),
        FiberState::Active,
        "根 fiber 不会被 dispose 掉"
    );
    assert_eq!(root_fiber.uid(), Some(0));
    assert_eq!(root_fiber.revision(), 1, "dispose 等价于 restart");
    assert_eq!(
        cleaned.get(),
        1,
        "restart 卸载根 fiber 名下的 effect（子 fiber）"
    );

    // 再来一次 restart：效果相同
    assert!(driver.block_on(root_fiber.restart()).is_ok());
    assert_eq!(root_fiber.revision(), 2);
    assert_eq!(root_fiber.state(), FiberState::Active);
    assert_eq!(
        child.state(),
        FiberState::Disposed,
        "子 fiber 已随父的卸载被 dispose"
    );
    assert!(root_fiber.effects().is_empty());
}

/// S-STATE-06 · K4：await_settled 把启动错误重抛，成功后返回 Ok。
#[test]
fn s_state_06_await_settled_rethrows_startup_error() {
    let driver = TestDriver::new();
    let root = driver.context();
    let fiber = root
        .plugin(
            TestPlugin::new("bad", |_ctx| {
                Box::pin(async {
                    Err(CordisError::new(ErrorCode::PluginInvalid, "bad plugin")
                        .with_detail("phase: apply"))
                })
            }),
            Value::Null,
        )
        .unwrap();

    let error = driver.block_on(fiber.await_settled()).unwrap_err();
    assert_eq!(error.code, ErrorCode::PluginInvalid);
    assert_eq!(error.message, "bad plugin");
    assert_eq!(error.details, vec!["phase: apply".to_string()]);
    assert_eq!(
        fiber.error().map(|item| item.code),
        Some(ErrorCode::PluginInvalid)
    );

    // error 不清（只有 update() 清）：再 await 一次还是同一条
    let again = driver.block_on(fiber.await_settled()).unwrap_err();
    assert_eq!(again, error);

    let fine = root
        .plugin(
            TestPlugin::new("fine", |_ctx| Box::pin(async { Ok(()) })),
            Value::Null,
        )
        .unwrap();
    assert!(driver.block_on(fine.await_settled()).is_ok());
    assert_eq!(fine.state(), FiberState::Active);
}
