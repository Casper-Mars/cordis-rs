//! S-REENTRANT-01–02：卸载期拒绝注册与重入清理（K6）。
//! 判据来源：docs/tech/m1-kernel-design-v1.1.md §10.1 的 S-REENTRANT 组，按顺序编号。

mod support;

use std::cell::RefCell;
use std::rc::Rc;

use cordis_core::{Context, Disposer, ErrorCode, FiberState};
use serde_json::Value;
use support::{block_on, Gate, Spin, TestPlugin};

/// S-REENTRANT-01 · K6：disposer 里再注册 effect 必然失败（注册门已经是 Unloading）。
#[test]
fn s_reentrant_01_registering_an_effect_from_a_disposer_is_rejected() {
    let root = Context::root();
    let codes = Rc::new(RefCell::new(Vec::<ErrorCode>::new()));
    let codes_in = codes.clone();

    let fiber = root
        .plugin(
            TestPlugin::new("reject-inside-disposer", move |ctx| {
                let codes = codes_in.clone();
                Box::pin(async move {
                    let nested_ctx = ctx.clone();
                    let outer_ctx = ctx.clone();
                    let nested_codes = codes.clone();
                    let outer_codes = codes.clone();
                    ctx.effect("outer", move |scope| {
                        scope.effect("inner", move |_scope| {
                            Ok(Disposer::from_fn(move || {
                                // 清理里再注册：门已经关了
                                let nested = nested_ctx.effect("nested", |_scope| Ok(Disposer::noop()));
                                nested_codes
                                    .borrow_mut()
                                    .push(nested.expect_err("清理里注册必须被拒绝").code);
                                // effect_async 的签名与 §7.1 一致（返回 Disposer 而不是 Result）：
                                // 门拒时它是空 disposer，错误走 logger（见 Context::effect_async 文档）。
                                let nested_async = nested_ctx
                                    .effect_async("nested-async", async { Ok(Disposer::noop()) });
                                assert!(!nested_async.is_disposed());
                            }))
                        })?;
                        Ok(Disposer::from_fn(move || {
                            let outer = outer_ctx.effect("outer-nested", |_scope| Ok(Disposer::noop()));
                            outer_codes
                                .borrow_mut()
                                .push(outer.expect_err("清理里注册必须被拒绝").code);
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

    let codes = codes.borrow().clone();
    assert_eq!(
        codes,
        vec![
            ErrorCode::LifecycleInactiveEffect,
            ErrorCode::LifecycleInactiveEffect
        ],
        "嵌套与顶层 effect 的 disposer 里注册都被拒绝: {codes:?}"
    );
    assert_eq!(fiber.state(), FiberState::Disposed);
    assert!(fiber.effects().is_empty(), "清理完成后 effect 列表为空");
}

/// S-REENTRANT-02 · K6：重入卸载 join 正在跑的 setup（setup 收集到的清理也要跑掉）。
#[test]
fn s_reentrant_02_reentrant_unload_joins_running_setup() {
    let root = Context::root();
    let gate = Gate::new();
    let log = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let gate_in = gate.clone();
    let log_in = log.clone();

    let fiber = root
        .plugin(
            TestPlugin::new("setup-in-flight", move |ctx| {
                let gate = gate_in.clone();
                let log = log_in.clone();
                Box::pin(async move {
                    let setup_log = log.clone();
                    ctx.effect_async("slow-setup", async move {
                        // setup 卡在闸上；卸载必须先 join 它，再跑它收集到的清理
                        gate.wait().await;
                        setup_log.borrow_mut().push("setup");
                        let cleanup_log = setup_log.clone();
                        Ok(Disposer::from_fn(move || {
                            cleanup_log.borrow_mut().push("cleanup");
                        }))
                    });
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();

    root.drive_pending();
    assert_eq!(fiber.state(), FiberState::Active);
    assert!(log.borrow().is_empty(), "setup 卡在闸上");

    // 重入卸载：先 join setup，再跑 setup 产出的清理
    let mut dispose = Spin::new(fiber.dispose());
    dispose.step();
    assert!(log.borrow().is_empty(), "setup 没跑完，清理不能先跑");

    gate.open();
    dispose.run();
    assert_eq!(
        log.borrow().as_slice(),
        &["setup", "cleanup"],
        "卸载 join 了在跑的 setup，并跑了它收集到的清理"
    );
    assert_eq!(fiber.state(), FiberState::Disposed);
}
