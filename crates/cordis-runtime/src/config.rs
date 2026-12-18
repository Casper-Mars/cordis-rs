//! 宿主配置（API-11；设计 §9.2）。M1 只有 `log_level` 一个字段。

use cordis_core::LogLevel;

/// 宿主交给 Runtime 的配置（API-11）。
///
/// M1 **只有** `log_level` 一个字段：`data_dir` / `workspace_dir` / `plugin_dirs` 的消费者
/// 在 Host Ports 与 loader，随它们后移（D-M1-03）。内核不读环境变量。
///
/// 字段以外的选择都在这份类型上做完（`Default` 给 `info`），宿主改一个字段就够：
///
/// ```
/// use cordis_core::LogLevel;
/// use cordis_runtime::RuntimeConfig;
///
/// assert_eq!(RuntimeConfig::default().log_level, LogLevel::Info);
/// let quiet = RuntimeConfig { log_level: LogLevel::Warn };
/// assert_eq!(quiet.log_level, LogLevel::Warn);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuntimeConfig {
    /// Logger 门面的阈值（默认 `info`：`info` 与更重要的都收，`debug` 被吞掉）。
    ///
    /// 阈值的落点在 Runtime 装 sink 的那一层（见 [`crate::threshold_sink`]）：core 的
    /// `Logger` 门面本身不按级别过滤（D-M1-08），过滤由这里接上。
    pub log_level: LogLevel,
}

impl Default for RuntimeConfig {
    /// 默认配置：`log_level = info`（§9.2 的「默认」一列）。
    fn default() -> Self {
        Self {
            log_level: LogLevel::Info,
        }
    }
}

impl RuntimeConfig {
    /// 默认配置（`log_level = info`）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 换阈值（链式写法；不想改字段字面量时用）。
    #[must_use]
    pub fn with_log_level(mut self, log_level: LogLevel) -> Self {
        self.log_level = log_level;
        self
    }
}
