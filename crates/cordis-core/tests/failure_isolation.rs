//! S-FAIL-01、S-FAIL-04：失败隔离与可观察（K7、K13 门面部分）。
//! 判据来源：docs/tech/m1-kernel-design-v1.1.md §10.1 的 S-FAIL 组，按顺序编号。
//! S-FAIL-02（internal/status 事件）与 S-FAIL-03（T-LIFE-09 的通知隔离）不在本卡。

mod support;

use std::cell::Cell;
use std::rc::Rc;

use cordis_core::{Context, CordisError, Disposer, ErrorCode, FiberState, LogLevel};
use serde_json::Value;
use support::{block_on, RecordingSink, TestPlugin};

/// S-FAIL-01 · K7、K13：单插件失败不影响其它 fiber，失败可观察（logger 记 error）。
#[test]
fn s_fail_01_single_plugin_failure_does_not_affect_other_fibers() {
    let root = Context::root();
    let sink = RecordingSink::new();
    root.install_log_sink(Rc::new(sink.clone()));

    let cleaned = Rc::new(Cell::new(0u32));
    let cleaned_in = cleaned.clone();
    let healthy = root
        .plugin(
            TestPlugin::new("healthy", move |ctx| {
                let cleaned = cleaned_in.clone();
                Box::pin(async move {
                    ctx.effect("healthy-probe", move |_scope| {
                        let cleaned = cleaned.clone();
                        Ok(Disposer::from_fn(move || cleaned.set(cleaned.get() + 1)))
                    })?;
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();

    let broken = root
        .plugin(
            TestPlugin::new("broken", |_ctx| {
                Box::pin(async {
                    Err(CordisError::new(ErrorCode::PluginInvalid, "broken plugin"))
                })
            }),
            Value::Null,
        )
        .unwrap();

    assert!(block_on(healthy.await_settled()).is_ok());
    assert!(block_on(broken.await_settled()).is_err());

    assert_eq!(healthy.state(), FiberState::Active, "健康插件照常 Active");
    assert_eq!(healthy.effects().len(), 1, "健康插件的 effect 完好");
    assert_eq!(broken.state(), FiberState::Failed);
    assert_eq!(
        broken.error().map(|error| error.code),
        Some(ErrorCode::PluginInvalid)
    );
    assert_eq!(
        root.fiber().state(),
        FiberState::Active,
        "根 fiber 不受影响"
    );

    // 失败可观察：logger 记了一条带错误码的 error（internal/status 在下一张卡）
    let records = sink.records();
    let failure = records
        .iter()
        .find(|record| record.level == LogLevel::Error && record.error_code.is_some())
        .expect("失败路径要记 logger.error");
    assert_eq!(failure.error_code, Some(ErrorCode::PluginInvalid));
    assert!(
        failure.message.contains("broken"),
        "日志带上插件名: {}",
        failure.message
    );
    assert_eq!(
        failure.fiber_uid,
        broken.uid(),
        "日志带上 fiber 身份"
    );

    // 健康插件的清理照常进行
    block_on(healthy.dispose());
    assert_eq!(cleaned.get(), 1);
    assert_eq!(healthy.state(), FiberState::Disposed);
}

/// S-FAIL-04 · K7：apply 里 panic 在 fiber 边界被捕获，转 Failed，内核继续工作。
#[test]
fn s_fail_04_apply_panic_becomes_failed_and_kernel_keeps_working() {
    let root = Context::root();
    let sink = RecordingSink::new();
    root.install_log_sink(Rc::new(sink.clone()));

    let panicking = root
        .plugin(
            TestPlugin::new("panics", |_ctx| {
                Box::pin(async {
                    panic!("boom inside apply");
                })
            }),
            Value::Null,
        )
        .unwrap();

    let error = block_on(panicking.await_settled()).expect_err("panic 要变成错误");
    assert_eq!(error.code, ErrorCode::PluginPanicked);
    assert_eq!(panicking.state(), FiberState::Failed);
    assert_eq!(
        panicking.error().map(|item| item.code),
        Some(ErrorCode::PluginPanicked)
    );

    // panic 不穿透内核线程：后面的插件照常激活
    let healthy = root
        .plugin(
            TestPlugin::new("after-panic", |_ctx| Box::pin(async { Ok(()) })),
            Value::Null,
        )
        .unwrap();
    assert!(block_on(healthy.await_settled()).is_ok());
    assert_eq!(healthy.state(), FiberState::Active);
    assert_eq!(root.fiber().state(), FiberState::Active);
    assert!(
        sink.count(LogLevel::Error) >= 1,
        "panic 也要被记录：{:?}",
        sink.records()
    );
}
