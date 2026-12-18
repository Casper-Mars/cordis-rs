//! 日志门面（API-8，K13 的 M1 部分）：四级日志 + 单个 sink。
//!
//! exporter 多路注册与级别过滤是 M3（D-M1-08）。M1 只保证「失败能观察」：内核失败路径
//! 记一条 error，sink 失败只丢这一条，不影响内核。

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::ErrorCode;
use crate::kernel::KernelState;

/// 日志级别（四级）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogLevel {
    /// error。
    Error,
    /// warn。
    Warn,
    /// info。
    Info,
    /// debug。
    Debug,
}

impl LogLevel {
    /// 级别的小写名字（`error` / `warn` / `info` / `debug`）。
    pub fn as_str(self) -> &'static str {
        match self {
            LogLevel::Error => "error",
            LogLevel::Warn => "warn",
            LogLevel::Info => "info",
            LogLevel::Debug => "debug",
        }
    }
}

/// 一条日志记录（设计 §10.2 的字段：ts / level / name / message / fiber_uid / error_code）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogRecord {
    /// 记录时间（Unix 毫秒；M1 不带时区格式化）。
    pub ts_millis: u64,
    /// 级别。
    pub level: LogLevel,
    /// 门面名（`ctx.logger(name)` 的 name）。用 `String`：`LogRecord` 是交给 sink 的数据，
    /// 不该让消费方为了读个名字搬 `Rc`。
    pub name: String,
    /// 消息。
    pub message: String,
    /// 归属 fiber 的身份（门面所在 fiber；没有则空）。
    pub fiber_uid: Option<u64>,
    /// 相关的错误码（失败路径日志带它）。
    pub error_code: Option<ErrorCode>,
}

/// 日志 sink：M1 只有一个（D-M1-08）。由宿主安装，内核只往里写。
pub trait LogSink {
    /// 收一条记录。实现不应 panic（即使 panic 也只丢这一条，内核会兜住）。
    fn log(&self, record: &LogRecord);
}

/// 日志门面（API-8）：`ctx.logger(name)` 的产物，四级方法。
#[derive(Clone)]
pub struct Logger {
    name: Rc<str>,
    fiber_uid: Option<u64>,
    kernel: Rc<KernelState>,
}

impl std::fmt::Debug for Logger {
    /// 只打门面名与归属 fiber：内核状态与 sink 不展开。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Logger")
            .field("name", &self.name)
            .field("fiber_uid", &self.fiber_uid)
            .finish()
    }
}

impl Logger {
    pub(crate) fn new(name: Rc<str>, fiber_uid: Option<u64>, kernel: Rc<KernelState>) -> Self {
        Self {
            name,
            fiber_uid,
            kernel,
        }
    }

    /// 门面名。
    pub fn name(&self) -> &str {
        &self.name
    }

    /// 记一条 error。
    pub fn error(&self, message: impl Into<String>) {
        self.log(LogLevel::Error, message);
    }

    /// 记一条 warn。
    pub fn warn(&self, message: impl Into<String>) {
        self.log(LogLevel::Warn, message);
    }

    /// 记一条 info。
    pub fn info(&self, message: impl Into<String>) {
        self.log(LogLevel::Info, message);
    }

    /// 记一条 debug。
    pub fn debug(&self, message: impl Into<String>) {
        self.log(LogLevel::Debug, message);
    }

    /// 按指定级别记一条。
    pub fn log(&self, level: LogLevel, message: impl Into<String>) {
        self.emit(level, message.into(), None);
    }

    /// 内核失败路径用：带错误码的日志。
    pub(crate) fn log_error_code(
        &self,
        level: LogLevel,
        code: ErrorCode,
        message: impl Into<String>,
    ) {
        self.emit(level, message.into(), Some(code));
    }

    fn emit(&self, level: LogLevel, message: String, error_code: Option<ErrorCode>) {
        let record = LogRecord {
            ts_millis: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or_default(),
            level,
            name: self.name.to_string(),
            message,
            fiber_uid: self.fiber_uid,
            error_code,
        };
        // sink 失败只丢这一条，不影响内核（设计 §5.1）。
        let sink = self.kernel.log_sink.borrow().clone();
        if let Some(sink) = sink {
            let _ = catch_unwind(AssertUnwindSafe(|| sink.log(&record)));
        }
    }
}
