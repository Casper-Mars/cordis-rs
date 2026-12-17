//! S-STATE-01–06：Fiber 六态与转移（K4、K3）。
//! 判据来源：docs/tech/m1-kernel-design-v1.1.md §10.1 的 S-STATE 组，按顺序编号。

mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use cordis_core::{
    Context, CordisError, Disposer, ErrorCode, FiberState, Inject,
};
use serde_json::{json, Value};
use support::{block_on, spin_until, Gate, Spin, TestPlugin};

/// S-STATE-01 · K4：六态转移矩阵（Pending / Loading / Active / Failed / Unloading / Disposed）。
#[test]
fn s_state_01_six_state_transition_matrix() {
    let root = Context::root();

    // Pending：声明的依赖查不到实现（M1 的服务表在下一张卡）
    let pending = root
        .plugin(
            TestPlugin::with_inject(
                "needs-service",
                Inject::of(&["svc"]),
                |_ctx| Box::pin(async { Ok(()) }),
            ),
            Value::Null,
        )
        .unwrap();
    assert!(block_on(pending.await_settled()).is_ok());
    assert_eq!(pending.state(), FiberState::Pending, "缺依赖停在 Pending");

    // Loading：apply 期间
    let seen = Rc::new(RefCell::new(Vec::<FiberState>::new()));
    let seen_in = seen.clone();
    let fiber = root
        .plugin(
            TestPlugin::new("phases", move |ctx| {
                let seen = seen_in.clone();
                let state = ctx.fiber().state();
                Box::pin(async move {
                    seen.borrow_mut().push(state);
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();
    assert!(block_on(fiber.await_settled()).is_ok());
    assert_eq!(
        seen.borrow().as_slice(),
        &[FiberState::Loading],
        "apply 期间的状态是 Loading"
    );
    assert_eq!(fiber.state(), FiberState::Active, "apply 成功 → Active");

    // Unloading：清理期间的状态
    let unloading = Rc::new(Cell::new(false));
    let unloading_in = unloading.clone();
    let cleanable = root
        .plugin(
            TestPlugin::new("cleanable", move |ctx| {
                let unloading = unloading_in.clone();
                Box::pin(async move {
                    let fiber = ctx.fiber();
                    ctx.effect("probe", move |_scope| {
                        let unloading = unloading.clone();
                        let fiber = fiber.clone();
                        Ok(Disposer::from_fn(move || {
                            unloading.set(fiber.state() == FiberState::Unloading);
                        }))
                    })?;
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();
    assert!(block_on(cleanable.await_settled()).is_ok());
    assert_eq!(cleanable.state(), FiberState::Active);
    block_on(cleanable.dispose());
    assert!(unloading.get(), "清理期间的状态是 Unloading");
    assert_eq!(cleanable.state(), FiberState::Disposed, "dispose 之后是 Disposed");

    // Failed：apply 返回 Err
    let failed = root
        .plugin(
            TestPlugin::new("boom", |_ctx| {
                Box::pin(async { Err(CordisError::new(ErrorCode::Internal, "boom")) })
            }),
            Value::Null,
        )
        .unwrap();
    assert!(block_on(failed.await_settled()).is_err());
    assert_eq!(failed.state(), FiberState::Failed, "apply 失败 → Failed");
    assert!(failed.error().is_some());

    // Unloading → Pending：撤掉依赖后回到 Pending（这里用 dispose 之外的门：重新算 epoch）
    // Disposed：dispose 之后 uid 为 None，状态判定的第一条命中
    let throwaway = root
        .plugin(
            TestPlugin::new("throwaway", |_ctx| Box::pin(async { Ok(()) })),
            Value::Null,
        )
        .unwrap();
    assert!(block_on(throwaway.await_settled()).is_ok());
    assert_eq!(throwaway.state(), FiberState::Active);
    block_on(throwaway.dispose());
    assert_eq!(throwaway.uid(), None);
    assert_eq!(throwaway.state(), FiberState::Disposed);
}

/// S-STATE-02 · K4：被取代的激活要清理，但不覆盖新目标。
#[test]
fn s_state_02_superseded_activation_does_not_overwrite_new_target() {
    let root = Context::root();
    let gate = Gate::new();
    let gate_in = gate.clone();
    // 每次激活记录「开跑时看到的 config_revision 快照」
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
                    seen.borrow_mut()
                        .push(snapshot.as_ref().map(|v| v["v"].as_u64().unwrap_or(0)).unwrap_or(0));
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

    // 让第一次激活起来并停在 Loading（apply 卡在闸上）
    let mut settle = Spin::new(fiber.await_settled());
    spin_until(&mut settle, || fiber.state() == FiberState::Loading);
    assert_eq!(seen_config.borrow().as_slice(), &[0], "第一次激活先用原配置");

    // 更新：换配置 → epoch 变 → 正在跑的那次激活被取代
    let mut update = Spin::new(fiber.update(json!({ "v": 2 })));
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
    let root = Context::root();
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
                        Err(CordisError::new(ErrorCode::Internal, "first activation fails"))
                    } else {
                        Ok(())
                    }
                })
            }),
            Value::Null,
        )
        .unwrap();

    let outcome = block_on(fiber.await_settled());
    assert!(outcome.is_err(), "await_settled 重抛启动错误");
    assert_eq!(fiber.state(), FiberState::Failed);
    assert_eq!(calls.get(), 1);

    // restart() 不清 error：Failed 的 fiber 不会重试
    let outcome = block_on(fiber.restart());
    assert!(outcome.is_err(), "restart 不清 error，仍然重抛");
    assert_eq!(fiber.state(), FiberState::Failed);
    assert_eq!(calls.get(), 1, "Failed 之后 restart 不重跑 apply");
    assert!(fiber.revision() >= 1, "revision 仍然递增");

    // update() 是唯一清 error 的入口
    let outcome = block_on(fiber.update(json!({ "v": 1 })));
    assert!(outcome.is_ok());
    assert_eq!(fiber.state(), FiberState::Active);
    assert_eq!(fiber.error(), None);
    assert_eq!(calls.get(), 2, "update 清 error 后重算 epoch 并重新激活");
}

/// S-STATE-04 · K4：restart 与 dispose 的语义（revision、清理、拒绝）。
#[test]
fn s_state_04_restart_and_dispose_semantics() {
    let root = Context::root();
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

    assert!(block_on(fiber.await_settled()).is_ok());
    assert_eq!(applies.get(), 1);
    assert_eq!(fiber.revision(), 0);
    assert_eq!(fiber.effects().len(), 1, "激活后有一条顶层 effect");

    // restart：revision+1 → 卸载上一代 → 重新激活
    assert!(block_on(fiber.restart()).is_ok());
    assert_eq!(fiber.revision(), 1);
    assert_eq!(applies.get(), 2);
    assert_eq!(cleaned.get(), 1, "restart 清掉上一代的 effect");
    assert_eq!(fiber.state(), FiberState::Active);

    // dispose：uid 清空；返回时清理已经完成
    block_on(fiber.dispose());
    assert_eq!(fiber.uid(), None);
    assert_eq!(fiber.state(), FiberState::Disposed);
    assert_eq!(cleaned.get(), 2, "dispose 等清理完成才返回");
    assert!(fiber.effects().is_empty(), "卸载后顶层 effect 清空");

    // dispose 之后：restart / update / effect 全部拒绝
    let error = block_on(fiber.restart()).unwrap_err();
    assert_eq!(error.code, ErrorCode::LifecycleInactiveContext);
    let error = block_on(fiber.update(json!({}))).unwrap_err();
    assert_eq!(error.code, ErrorCode::LifecycleInactiveContext);
    let error = fiber.ctx().effect("late", |_scope| Ok(Disposer::noop())).unwrap_err();
    assert_eq!(error.code, ErrorCode::LifecycleInactiveEffect);
}

/// S-STATE-05 · K4：根 fiber 的 dispose() 等于 restart()。
#[test]
fn s_state_05_root_fiber_dispose_equals_restart() {
    let root = Context::root();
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
    assert!(block_on(child.await_settled()).is_ok());

    // 根 fiber 的 dispose 不是「置 Disposed」，而是 restart：revision 递增、根继续 Active
    block_on(root_fiber.dispose());
    assert_eq!(root_fiber.state(), FiberState::Active, "根 fiber 不会被 dispose 掉");
    assert_eq!(root_fiber.uid(), Some(0));
    assert_eq!(root_fiber.revision(), 1, "dispose 等价于 restart");
    assert_eq!(cleaned.get(), 1, "restart 卸载根 fiber 名下的 effect（子 fiber）");

    // 再来一次 restart：效果相同
    assert!(block_on(root_fiber.restart()).is_ok());
    assert_eq!(root_fiber.revision(), 2);
    assert_eq!(root_fiber.state(), FiberState::Active);
    assert_eq!(child.state(), FiberState::Disposed, "子 fiber 已随父的卸载被 dispose");
    assert!(root_fiber.effects().is_empty());
}

/// S-STATE-06 · K4：await_settled 把启动错误重抛，成功后返回 Ok。
#[test]
fn s_state_06_await_settled_rethrows_startup_error() {
    let root = Context::root();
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

    let error = block_on(fiber.await_settled()).unwrap_err();
    assert_eq!(error.code, ErrorCode::PluginInvalid);
    assert_eq!(error.message, "bad plugin");
    assert_eq!(error.details, vec!["phase: apply".to_string()]);
    assert_eq!(fiber.error().map(|item| item.code), Some(ErrorCode::PluginInvalid));

    // error 不清（只有 update() 清）：再 await 一次还是同一条
    let again = block_on(fiber.await_settled()).unwrap_err();
    assert_eq!(again, error);

    let fine = root
        .plugin(
            TestPlugin::new("fine", |_ctx| Box::pin(async { Ok(()) })),
            Value::Null,
        )
        .unwrap();
    assert!(block_on(fine.await_settled()).is_ok());
    assert_eq!(fine.state(), FiberState::Active);
}
