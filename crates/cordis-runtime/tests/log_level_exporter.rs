//! 回归用例（D-1 / D-2，契约 API-25、方案 §6.2、parity K13-B3）：`RuntimeConfig.log_level`
//! 必须真的落到 `LoggerService` 的全局阈值门（exporter 扇出与环 buffer 的门），且装 sink 不重置
//! 宿主调过的 `set_level`。
//!
//! 背景：这条接线在第 2 轮回修时被误删（注释还在、`set_level` 没有调用方），
//! `cargo test --workspace` 当时没有任何用例覆盖它；这份用例就是补上的回归保护。

use std::cell::RefCell;
use std::rc::Rc;

use cordis_core::{Exporter, LogLevel, LogRecord, LogSink, Message};
use cordis_runtime::{Runtime, RuntimeConfig};

/// 记下 exporter 收到的级别序列。
#[derive(Clone, Default)]
struct Collect(Rc<RefCell<Vec<LogLevel>>>);

impl Collect {
    fn levels(&self) -> Vec<LogLevel> {
        self.0.borrow().clone()
    }
}

impl Exporter for Collect {
    fn export(&self, message: &Message) {
        self.0.borrow_mut().push(message.level);
    }
}

/// 什么都不做的 sink（只为验 `install_log_sink` 不重置阈值）。
struct NullSink;

impl LogSink for NullSink {
    fn log(&self, _record: &LogRecord) {}
}

/// 用一档 `RuntimeConfig` 起 Runtime，装一个 exporter，四级各打一条，返回
/// (exporter 收到的级别序列, 历史环里的级别序列)。
fn observe(config: RuntimeConfig) -> (Vec<LogLevel>, Vec<LogLevel>) {
    let runtime = Runtime::builder(config).build().expect("建 Runtime");
    let root = runtime.root_context();
    let collect = Collect::default();
    let exporter: Rc<dyn Exporter> = Rc::new(collect.clone());
    root.logger_service()
        .exporter(&root, exporter)
        .expect("注册出口");

    let logger = root.logger("demo");
    logger.error("e");
    logger.warn("w");
    logger.info("i");
    logger.debug("d");

    let exported = collect.levels();
    let history = root
        .logger_service()
        .history(usize::MAX)
        .into_iter()
        .map(|message| message.level)
        .collect();
    (exported, history)
}

/// D-1 / D-2：`RuntimeConfig.log_level` → `LoggerService::set_level`（全局阈值门）。
#[test]
fn runtime_config_log_level_reaches_the_exporter_and_history() {
    // 缺省 info：debug 被全局阈值门吞掉，exporter 与历史环都拿不到。
    let (exported, history) = observe(RuntimeConfig::default());
    assert_eq!(
        exported,
        vec![LogLevel::Error, LogLevel::Warn, LogLevel::Info],
        "缺省 log_level=info：debug 在门处被吞，exporter 收不到"
    );
    assert_eq!(
        history, exported,
        "历史环收的是过了同一道门的记录（与 exporter 同一条序列）"
    );

    // debug：四级全过门。
    let (exported, history) = observe(RuntimeConfig {
        log_level: LogLevel::Debug,
    });
    assert_eq!(
        exported,
        vec![
            LogLevel::Error,
            LogLevel::Warn,
            LogLevel::Info,
            LogLevel::Debug
        ],
        "log_level=debug：四级全到 exporter"
    );
    assert_eq!(history.len(), 4, "log_level=debug：四级全进历史环");

    // error：只有 error 过门（info 连历史环也进不去）。
    let (exported, history) = observe(RuntimeConfig {
        log_level: LogLevel::Error,
    });
    assert_eq!(
        exported,
        vec![LogLevel::Error],
        "log_level=error：只有 error 到 exporter"
    );
    assert_eq!(
        history,
        vec![LogLevel::Error],
        "全局阈值门在环 buffer 之前：info 也不进历史"
    );

    // 链式 API 同样生效。
    let (exported, _) = observe(RuntimeConfig::new().with_log_level(LogLevel::Warn));
    assert_eq!(
        exported,
        vec![LogLevel::Error, LogLevel::Warn],
        "with_log_level 落到全局阈值门"
    );
    assert_eq!(exported, vec![LogLevel::Error, LogLevel::Warn]);
}

/// m5 的回归保护：`install_log_sink` 不再重置宿主调过的 `set_level`。
#[test]
fn install_log_sink_does_not_reset_a_host_level_override() {
    let runtime = Runtime::builder(RuntimeConfig::default())
        .build()
        .expect("建 Runtime");
    let root = runtime.root_context();
    let collect = Collect::default();
    let exporter: Rc<dyn Exporter> = Rc::new(collect.clone());
    root.logger_service()
        .exporter(&root, exporter)
        .expect("注册出口");

    // 宿主把全局阈值门放宽到 debug，然后才装 sink。
    root.logger_service().set_level(LogLevel::Debug);
    runtime.install_log_sink(Rc::new(NullSink));

    root.logger("demo").debug("d");
    assert_eq!(
        collect.levels(),
        vec![LogLevel::Debug],
        "装 sink 不重置宿主调过的 LoggerService::set_level"
    );
}
