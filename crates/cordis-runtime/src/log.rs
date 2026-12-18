//! Logger sink 接线（API-8 的运行时侧、API-11 的 `log_level`）。
//!
//! core 的 `Logger` 门面只管造记录并交给已装的 sink（D-M1-08：M1 只有一个 sink，门面自己不按
//! 级别过滤）。阈值是宿主配置 `RuntimeConfig.log_level`，所以过滤放在 Runtime 装进去的那层
//! sink 上：门面 → 阈值 → 宿主 sink。级别的顺序是 `error` < `warn` < `info` < `debug`，
//! 阈值表示「这条及更重要的都收」。

use std::rc::Rc;

use cordis_core::{LogLevel, LogRecord, LogSink};

/// 按阈值过滤的 sink 包装（`crate::threshold_sink` 的产物）。
///
/// 不实现 `Debug`：内部是宿主的 `dyn LogSink`，没有可打的东西，而且它是私有类型（不上公开面）。
struct ThresholdSink {
    threshold: LogLevel,
    inner: Rc<dyn LogSink>,
}

impl LogSink for ThresholdSink {
    fn log(&self, record: &LogRecord) {
        // `LogLevel` 的序：Error < Warn < Info < Debug（推导的 `Ord`）；`<=` 即「阈值及更重要的」。
        if record.level <= self.threshold {
            self.inner.log(record);
        }
    }
}

/// 用阈值包一层宿主 sink：低于阈值的记录不会到达 `sink`。
///
/// Runtime 用它把 `RuntimeConfig.log_level` 接在 `Context::install_log_sink` 那一层上
/// （宿主直接用 `Context::install_log_sink` 装 sink 时没有阈值，这是 core 的 M1 口径）。
///
/// ```
/// use std::cell::RefCell;
/// use std::rc::Rc;
///
/// use cordis_core::{LogLevel, LogRecord, LogSink};
/// use cordis_runtime::threshold_sink;
///
/// struct Collect(RefCell<Vec<LogLevel>>);
/// impl LogSink for Collect {
///     fn log(&self, record: &LogRecord) {
///         self.0.borrow_mut().push(record.level);
///     }
/// }
///
/// let collect = Rc::new(Collect(RefCell::new(Vec::new())));
/// let sink = threshold_sink(LogLevel::Warn, collect.clone());
/// let record = |level| LogRecord {
///     ts_millis: 0,
///     level,
///     name: "demo".to_string(),
///     message: "hi".to_string(),
///     fiber_uid: None,
///     error_code: None,
/// };
/// sink.log(&record(LogLevel::Debug));
/// sink.log(&record(LogLevel::Info));
/// sink.log(&record(LogLevel::Warn));
/// assert_eq!(*collect.0.borrow(), vec![LogLevel::Warn]);
/// ```
pub fn threshold_sink(threshold: LogLevel, sink: Rc<dyn LogSink>) -> Rc<dyn LogSink> {
    Rc::new(ThresholdSink {
        threshold,
        inner: sink,
    })
}
