//! Logger sink 接线与阈值（API-8 的运行时侧、API-11 的 `log_level`），以及 S-FAIL-02（失败可
//! 观察：logger + internal/status）。
//!
//! 判据来源：`docs/tech/m1-kernel-design-v1.1.md` §9.2（配置项）、§9.3（启动顺序第 3 步）、
//! §10.1 的 S-FAIL 组、§10.2（日志字段与观察面）。

mod support;

use std::cell::RefCell;
use std::rc::Rc;

use cordis_core::internal::{self, StatusEvent};
use cordis_core::{CordisError, ErrorCode, FiberState, Hook, LogLevel, Logger};
use cordis_runtime::{threshold_sink, Runtime, RuntimeConfig};
use serde_json::Value;
use support::{RecordingSink, TestPlugin};

/// 用一个阈值的 Runtime 把四级各记一条，回收到 sink 的级别序列。
fn levels_reaching_sink(config: RuntimeConfig) -> Vec<LogLevel> {
    let runtime = Runtime::builder(config).build().expect("建 Runtime");
    let root = runtime.root_context();
    let sink = RecordingSink::new();
    runtime.install_log_sink(Rc::new(sink.clone()));

    let logger: Logger = root.logger("demo");
    logger.error("e");
    logger.warn("w");
    logger.info("i");
    logger.debug("d");

    sink.records()
        .into_iter()
        .map(|record| record.level)
        .collect()
}

/// API-11 · §9.2：阈值取 `RuntimeConfig.log_level`——default 是 `info`（吞掉 `debug`）。
#[test]
fn default_log_level_is_info_and_drops_debug() {
    assert_eq!(RuntimeConfig::default().log_level, LogLevel::Info);
    assert_eq!(
        levels_reaching_sink(RuntimeConfig::default()),
        vec![LogLevel::Error, LogLevel::Warn, LogLevel::Info],
        "默认阈值是 info：debug 被吞掉"
    );
}

/// API-11 · §9.2：阈值越严，进 sink 的级别越少；`debug` 则全收。
#[test]
fn log_level_threshold_filters_what_reaches_the_sink() {
    assert_eq!(
        levels_reaching_sink(RuntimeConfig {
            log_level: LogLevel::Debug
        }),
        vec![
            LogLevel::Error,
            LogLevel::Warn,
            LogLevel::Info,
            LogLevel::Debug
        ],
        "阈值 debug：四级全收"
    );
    assert_eq!(
        levels_reaching_sink(RuntimeConfig {
            log_level: LogLevel::Warn
        }),
        vec![LogLevel::Error, LogLevel::Warn],
        "阈值 warn：info / debug 被吞掉"
    );
    assert_eq!(
        levels_reaching_sink(RuntimeConfig {
            log_level: LogLevel::Error
        }),
        vec![LogLevel::Error],
        "阈值 error：只剩 error"
    );
    assert_eq!(
        levels_reaching_sink(RuntimeConfig::new().with_log_level(LogLevel::Warn)),
        vec![LogLevel::Error, LogLevel::Warn],
        "链式换阈值同样生效"
    );
}

/// §9.3 第 3 步：门面 → sink 的记录字段原样送到（名字 / 级别 / 消息 / fiber 身份）。
#[test]
fn log_records_reach_the_host_sink_with_their_fields() {
    let runtime = Runtime::builder(RuntimeConfig::default())
        .build()
        .expect("建 Runtime");
    let root = runtime.root_context();
    let sink = RecordingSink::new();
    runtime.install_log_sink(Rc::new(sink.clone()));

    let fiber = root
        .plugin(
            TestPlugin::new("greeter", |_ctx| Box::pin(async { Ok(()) })),
            Value::Null,
        )
        .expect("装插件");
    runtime
        .handle()
        .block_on(fiber.await_settled())
        .expect("驱动")
        .expect("插件激活");
    fiber.ctx().logger("greeter").info("hello from the plugin");

    let record = sink
        .records()
        .into_iter()
        .find(|record| record.message == "hello from the plugin")
        .expect("宿主 sink 收到这条记录");
    assert_eq!(record.level, LogLevel::Info);
    assert_eq!(record.name, "greeter", "门面名");
    assert_eq!(record.fiber_uid, fiber.uid(), "归属 fiber 的身份");
    assert!(record.error_code.is_none(), "普通日志不带错误码");
}

/// API-11：`threshold_sink` 是公开的接线工具——宿主绕过 Runtime 直接装 sink 时也能套阈值。
#[test]
fn threshold_sink_can_be_installed_directly_on_a_context() {
    let runtime = Runtime::builder(RuntimeConfig::default())
        .build()
        .expect("建 Runtime");
    let root = runtime.root_context();
    let sink = RecordingSink::new();
    root.install_log_sink(threshold_sink(LogLevel::Error, Rc::new(sink.clone())));

    let logger = root.logger("demo");
    logger.info("dropped");
    logger.error("kept");
    assert_eq!(sink.messages(), vec!["kept".to_string()]);
}

/// S-FAIL-02 · K7、K13：失败可观察——logger 记一条带错误码的 error，`internal/status` 报出到达的
/// `Failed`（带旧状态）。
#[test]
fn s_fail_02_failure_is_observable_through_logger_and_internal_status() {
    let runtime = Runtime::builder(RuntimeConfig::default())
        .build()
        .expect("建 Runtime");
    let handle = runtime.handle();
    let root = runtime.root_context();
    let sink = RecordingSink::new();
    runtime.install_log_sink(Rc::new(sink.clone()));

    // 监听 internal/status：记下 (fiber uid, 旧状态, 事件发生时的新状态)。
    // 理由：这三列就是 internal/status 的观察面，拆成结构体只会把断言写得更绕。
    #[allow(clippy::type_complexity)]
    let statuses: Rc<RefCell<Vec<(Option<u64>, FiberState, FiberState)>>> =
        Rc::new(RefCell::new(Vec::new()));
    let statuses_in = statuses.clone();
    root.on(
        internal::status(),
        Hook::plain(move |event: &StatusEvent| {
            statuses_in.borrow_mut().push((
                event.fiber().uid(),
                event.old_state(),
                event.fiber().state(),
            ));
            Ok(())
        }),
    )
    .expect("订阅 internal/status");

    let broken = root
        .plugin(
            TestPlugin::new("broken", |_ctx| {
                Box::pin(async {
                    Err(CordisError::new(
                        ErrorCode::ConfigInvalid,
                        "this plugin always fails",
                    ))
                })
            }),
            Value::Null,
        )
        .expect("装插件");

    // 1) 失败能被等到（错误码原样上抛），fiber 落在 Failed
    let error = handle
        .block_on(broken.await_settled())
        .expect("驱动")
        .expect_err("失败要能被等到");
    assert_eq!(error.code, ErrorCode::ConfigInvalid);
    assert_eq!(broken.state(), FiberState::Failed);

    // 2) logger：一条带错误码的 error 记录，带门面名与 fiber 身份
    let failure = sink
        .records()
        .into_iter()
        .find(|record| record.error_code == Some(ErrorCode::ConfigInvalid))
        .expect("失败路径记了一条带错误码的日志");
    assert_eq!(failure.level, LogLevel::Error);
    assert_eq!(failure.name, "cordis.fiber");
    assert_eq!(failure.fiber_uid, broken.uid(), "日志带上 fiber 身份");
    assert!(
        failure.message.contains("broken"),
        "日志消息里有插件名：{}",
        failure.message
    );

    // 3) internal/status：这条 fiber 真的到了 Failed，事件带旧状态
    let arrived = statuses
        .borrow()
        .iter()
        .copied()
        .find(|(uid, _, new)| *uid == broken.uid() && *new == FiberState::Failed)
        .expect("internal/status 报出 Failed");
    assert_eq!(
        arrived.1,
        FiberState::Unloading,
        "旧状态是转移中态的 Unloading：apply 失败后先清本轮的 effect，再写 error 并报 Failed"
    );

    // 一个观察者失败也不影响失败本身被记录（此处只验上面的观察者收到了）
    assert!(
        sink.count_code(ErrorCode::ConfigInvalid) >= 1,
        "sink 里的记录：{:?}",
        sink.messages()
    );
}
