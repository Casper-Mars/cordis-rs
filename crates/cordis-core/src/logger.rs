//! 日志门面（API-8）与 exporter 面（API-25）：四级日志、宿主 sink、多路 exporter 与级别过滤。
//!
//! M1 的公开面（[`Logger`] 的四级方法、[`LogRecord`]、[`LogSink`]）字段与签名**不动**；
//! M3 加的是 exporter 面：[`Message`] / [`LogBody`] / [`ExporterLevels`] / [`Exporter`] 与
//! [`LoggerService`]（注册即 effect、四级判阈值、1000 条环形历史）。设计落点：方案 §6.2 / §8.2、
//! API-25、D-M3-03 / D-M3-04 / D-M3-16。
//!
//! 发送路径（一条，写死）：造 [`Message`] → 宿主 sink 的 [`LogRecord`] 投影（M1 那一路，
//! 条数与过滤口径不变）→ **全局阈值门**（[`LoggerService::set_level`]，缺省 `info`；由
//! `RuntimeConfig.log_level` 落下来）→ 每个 exporter 的四级判（出口按名 → 出口默认 → 按名级别 →
//! 全局，缺省 `info`）→ 环 buffer
//! （[`LoggerService::history`]，只按 overflow 裁剪）。
//! 全局阈值是门：低于它的记录连 exporter 与环 buffer 都不会到，exporter 级只能更严或更宽地
//! 收它自己那一份（D-M3-04）。

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::context::Context;
use crate::effect::Disposer;
use crate::error::{CordisError, ErrorCode};
use crate::kernel::KernelState;

/// 环形历史的容量（K13-B6）：[`LoggerService::capacity`] 恒为它。
pub const HISTORY_CAPACITY: usize = 1000;

/// 正文按行折断的默认宽度（K13-B4 的 `maxLength` 缺省值 10240）。
pub const DEFAULT_MAX_LENGTH: usize = 10240;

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
///
/// M1 契约：字段与 [`LogSink`] 的签名都不改（D-M3-03：exporter 面与它并存，不替换）。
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

/// 日志正文（K13-B4 / K13-B7）：普通文本，或首参错误的结构化形状。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogBody {
    /// 普通文本（[`Logger::info`] 等四级方法的正文）。
    Text(String),
    /// 首参错误（[`Logger::error_with`]）：`causes` 沿 [`std::error::Error::source`] 链逐层
    /// （由近到远；没有 cause 时为空）。
    Error {
        /// 顶层错误的文本（`Display`）。
        message: String,
        /// cause 链的逐层文本（`source()` 反复取，顺序由近到远）。
        causes: Vec<String>,
    },
}

/// 一条日志消息（API-25；设计 §6.2 的字段）。
///
/// 与 M1 的 [`LogRecord`] 并存（D-M3-03）：[`LogRecord`] 是交给宿主 sink 的投影，
/// [`Message`] 是 exporter 面与环 buffer 的数据形状。投影是固定的：
/// `ts_millis` / `level` / `name` / `content` → `message` / `fiber_uid` / `error_code`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    /// 进程内单调序号（从 1 开始，只增；环 buffer 的裁剪依据）。
    pub seq: u64,
    /// 记录时间（Unix 毫秒，UTC）。
    pub ts_millis: u64,
    /// 门面名（`ctx.logger(name)` 的 name / `ctx.logger_auto()` 的名字）。
    pub name: Rc<str>,
    /// 级别。
    pub level: LogLevel,
    /// 正文。
    pub body: LogBody,
    /// 正文的渲染文本（按行、按 [`DEFAULT_MAX_LENGTH`] 折断后的形状；超长行的残留进续行）。
    ///
    /// 这是内核折过的上限：渲染器（如 logger-console 的 `ConsoleConfig::max_length`）只能在这
    /// 之上再折小（有效折宽 = `min(DEFAULT_MAX_LENGTH, 渲染器自己的 max_length)`），配更大的值
    /// 不会把已被内核折行的地方拼回去。
    pub content: String,
    /// 归属 fiber 的身份（没有则空）。
    pub fiber_uid: Option<u64>,
    /// 相关的错误码（失败路径带它）。
    pub error_code: Option<ErrorCode>,
}

/// 一个 exporter 的级别阈值（K13-B3）：`exporter.levels[name]` → `levels.default`。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExporterLevels {
    /// 该 exporter 的默认阈值（`None` = 不设，继续往下一级判）。
    pub default: Option<LogLevel>,
    /// 按门面名覆盖的阈值（`exporter.levels[name]`）。
    pub named: BTreeMap<String, LogLevel>,
}

impl ExporterLevels {
    /// 空阈值表（不设任何阈值，全部往下一级判）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 设该 exporter 的默认阈值（链式写法）。
    #[must_use]
    pub fn default_level(mut self, level: LogLevel) -> Self {
        self.default = Some(level);
        self
    }

    /// 设一个按门面名的阈值（链式写法）。
    #[must_use]
    pub fn named_level(mut self, name: impl Into<String>, level: LogLevel) -> Self {
        self.named.insert(name.into(), level);
        self
    }
}

/// 日志出口（API-25；K13）：一条记录按阈值判过之后交给它。
///
/// 注册走 [`LoggerService::exporter`]（effect，随 fiber 释放，K13-B5）。
/// `export` 里 panic 会被内核兜住：只丢它自己这一份，不影响其它出口与业务调用。
pub trait Exporter {
    /// 该出口的级别阈值（缺省空表：按全局阈值收）。
    fn levels(&self) -> ExporterLevels {
        ExporterLevels::default()
    }

    /// 收一条日志。实现不应 panic（即使 panic 也只丢这一条）。
    fn export(&self, message: &Message);
}

/// 日志服务（API-25）：exporter 表、全局阈值、按名级别与 1000 条环形历史。
///
/// 一个内核一份（由 [`crate::Context::logger_service`] 取到）；[`Logger`] 的发送路径从它扇出。
pub struct LoggerService {
    /// 全局阈值（发送路径的门；缺省 `info`，由 `RuntimeConfig.log_level` 落下来）。
    level: Cell<LogLevel>,
    /// 按门面名覆盖的级别（K13-B3 的 `logger.level`，D-M3-16）。
    named_levels: RefCell<BTreeMap<String, LogLevel>>,
    /// 已注册的 exporter（id + 实例）：id 用于 effect 清理时按条摘掉。
    exporters: RefCell<Vec<(u64, Rc<dyn Exporter>)>>,
    /// 下一个 exporter 的编号。
    next_exporter_id: Cell<u64>,
    /// 环形历史（只按 overflow 裁剪，最旧先丢；不进 disposal 记录）。
    history: RefCell<VecDeque<Message>>,
    /// 下一个消息序号（从 1 开始）。
    next_seq: Cell<u64>,
}

impl std::fmt::Debug for LoggerService {
    /// 只打计数与阈值：exporter 实例与历史正文不展开。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoggerService")
            .field("level", &self.level.get())
            .field("named_levels", &self.named_levels.borrow())
            .field("exporters", &self.exporters.borrow().len())
            .field("history", &self.history.borrow().len())
            .field("next_seq", &self.next_seq.get())
            .finish()
    }
}

impl LoggerService {
    /// 造一份空的服务（一个内核一份；缺省全局阈值 `info`）。
    pub(crate) fn new() -> Self {
        Self {
            level: Cell::new(LogLevel::Info),
            named_levels: RefCell::new(BTreeMap::new()),
            exporters: RefCell::new(Vec::new()),
            next_exporter_id: Cell::new(1),
            history: RefCell::new(VecDeque::new()),
            next_seq: Cell::new(1),
        }
    }

    /// 注册一个 exporter（K13-B5）：**effect 注册**，归调用方 `ctx` 的 fiber 所有。
    ///
    /// 返回的 [`Disposer`] 可以手动摘；fiber 卸载即摘表（[`exporters_count`](Self::exporters_count)
    /// 减一），此后这条 exporter 一条也收不到。卸载期注册按既有口径上抛
    /// `lifecycle.inactive_effect`。
    ///
    /// # Errors
    ///
    /// - `lifecycle.inactive_effect`：调用方 fiber 正在卸载或已 dispose（注册门拒绝）。
    /// - `plugin.panicked`：注册用的 effect 初始化 panic（已回滚）。
    pub fn exporter(
        self: &Rc<Self>,
        ctx: &Context,
        exporter: Rc<dyn Exporter>,
    ) -> Result<Disposer, CordisError> {
        let service = self.clone();
        ctx.effect("logger.exporter", move |_scope| {
            // 编号在 setup 里分配（注册门通过之后才占号，与 service.rs 的 provide 同口径）。
            let id = service.next_exporter_id.get();
            service.next_exporter_id.set(id + 1);
            service.exporters.borrow_mut().push((id, exporter));
            let owner = service.clone();
            Ok(Disposer::from_fn(move || {
                owner
                    .exporters
                    .borrow_mut()
                    .retain(|(registered, _)| *registered != id);
            }))
        })
    }

    /// 当前注册着的 exporter 个数（AC-05 的计数）。
    pub fn exporters_count(&self) -> usize {
        self.exporters.borrow().len()
    }

    /// 设全局阈值（发送路径的门；缺省 `info`）。
    pub fn set_level(&self, level: LogLevel) {
        self.level.set(level);
    }

    /// 当前全局阈值。
    pub fn level(&self) -> LogLevel {
        self.level.get()
    }

    /// 设一个按门面名的级别（K13-B3 的 `logger.level`，D-M3-16）：按门面名覆盖全局阈值。
    pub fn set_named_level(&self, name: &str, level: LogLevel) {
        self.named_levels
            .borrow_mut()
            .insert(name.to_string(), level);
    }

    /// 读一个按门面名的级别（没设过为 `None`）。
    pub fn named_level(&self, name: &str) -> Option<LogLevel> {
        self.named_levels.borrow().get(name).copied()
    }

    /// 最近 `limit` 条历史（按发生顺序，最旧在前）；容量见 [`capacity`](Self::capacity)。
    ///
    /// 只按 overflow 裁剪（最旧先丢）：发 1005 条后拿回的是最后 1000 条，`seq` 连续。
    /// 进历史的是过了全局阈值门的记录；`seq` 在这道门之后才分配，所以被门拦掉的记录不占号。
    pub fn history(&self, limit: usize) -> Vec<Message> {
        let history = self.history.borrow();
        let skip = history.len().saturating_sub(limit);
        history.iter().skip(skip).cloned().collect()
    }

    /// 环形历史的容量（恒为 [`HISTORY_CAPACITY`] = 1000）。
    pub fn capacity(&self) -> usize {
        HISTORY_CAPACITY
    }

    /// 下一个消息序号（从 1 开始）。
    pub(crate) fn next_seq(&self) -> u64 {
        let seq = self.next_seq.get();
        self.next_seq.set(seq + 1);
        seq
    }

    /// 这份 exporter 表的一份快照（先克隆 Rc 再挨个调，不持着借用到用户代码里）。
    pub(crate) fn exporters_snapshot(&self) -> Vec<Rc<dyn Exporter>> {
        self.exporters
            .borrow()
            .iter()
            .map(|(_, exporter)| exporter.clone())
            .collect()
    }

    /// 一个 exporter 对某个门面名的生效阈值（K13-B3；四级判，最窄的在前）：
    ///
    /// `exporter.levels.named[name]` → `exporter.levels.default` → `logger.level`
    /// （[`set_named_level`](Self::set_named_level)）→ 全局阈值（[`set_level`](Self::set_level)，缺省
    /// `info`）。
    pub(crate) fn threshold_for(&self, name: &str, levels: &ExporterLevels) -> LogLevel {
        levels
            .named
            .get(name)
            .copied()
            .or(levels.default)
            .or_else(|| self.named_level(name))
            .unwrap_or_else(|| self.level())
    }

    /// 进环 buffer：满了丢最旧（只按 overflow 裁剪，K13-B6）。
    pub(crate) fn push_history(&self, message: Message) {
        let mut history = self.history.borrow_mut();
        // 只按 overflow 裁剪：满一条丢最旧一条（用 if，不是 while：容量是常量，且防御性写法
        // 不会在容量为 0 时死循环）。
        if history.len() >= HISTORY_CAPACITY {
            history.pop_front();
        }
        history.push_back(message);
    }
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
        self.emit_body(level, LogBody::Text(message.into()), None);
    }

    /// 按指定级别记一条「首参错误」（K13-B4 / K13-B7）：正文结构化成 [`LogBody::Error`]，
    /// `causes` 沿 [`std::error::Error::source`] 链逐层展开（由近到远）。
    ///
    /// 传入的是 [`CordisError`] 时同时把它的错误码记进 `error_code`。
    ///
    /// ```
    /// use cordis_core::Context;
    ///
    /// let root = Context::root();
    /// let io = std::io::Error::new(std::io::ErrorKind::Other, "disk full");
    /// root.logger("demo").error_with(&io);
    /// let last = root.logger_service().history(1);
    /// assert_eq!(last[0].content, "disk full");
    /// ```
    pub fn error_with(&self, error: &(dyn std::error::Error + 'static)) {
        let causes = source_chain(error);
        let error_code = error.downcast_ref::<CordisError>().map(|err| err.code);
        self.emit_body(
            LogLevel::Error,
            LogBody::Error {
                message: error.to_string(),
                causes,
            },
            error_code,
        );
    }

    /// 内核失败路径用：带错误码的日志。
    pub(crate) fn log_error_code(
        &self,
        level: LogLevel,
        code: ErrorCode,
        message: impl Into<String>,
    ) {
        self.emit_body(level, LogBody::Text(message.into()), Some(code));
    }

    fn emit_body(&self, level: LogLevel, body: LogBody, error_code: Option<ErrorCode>) {
        let service = self.kernel.logger_service();
        let ts_millis = timestamp_millis();
        let content = break_lines(&body_text(&body), DEFAULT_MAX_LENGTH);
        // 1) 宿主 sink（M1 路径）：固定投影成 LogRecord；sink 失败只丢这一条（设计 §5.1）。
        //
        // 口径依据方案 §6.2 的「M1 的兼容形状」：宿主 sink 收到的记录条数与今天相同（全局阈值
        // 仍是同一处判，即 Runtime 装的 `threshold_sink`）——M1/M2 的 loader debug 断言依赖
        // 「直接装 sink 时不过滤」。所以宿主 sink 这一路留在全局阈值门之前，门只作用于 exporter
        // 扇出与环 buffer（方案 §8.2 第 2 步已按同一顺序补正，见方案 §0 勘误 3；依据仍是 §6.2 的
        // 「M1 的兼容形状」）。
        let sink = self.kernel.log_sink.borrow().clone();
        if let Some(sink) = &sink {
            let record = LogRecord {
                ts_millis,
                level,
                name: self.name.to_string(),
                message: content.clone(),
                fiber_uid: self.fiber_uid,
                error_code,
            };
            let _ = catch_unwind(AssertUnwindSafe(|| sink.log(&record)));
        }
        // 全局阈值门（D-M3-04）：在 exporter 扇出与环 buffer 之前判——低于它的记录连 exporter
        // 都收不到，也不进历史、不占 `seq`（序号只给过了门的记录，历史里的 `seq` 因此连续）。
        if level > service.level() {
            return;
        }
        let message = Message {
            seq: service.next_seq(),
            ts_millis,
            name: self.name.clone(),
            level,
            body,
            content,
            fiber_uid: self.fiber_uid,
            error_code,
        };
        // 2) 每个 exporter：四级判（出口按名 → 出口默认 → 按名级别 → 全局）→ export（panic 兜住；
        // 一个崩了不影响其它出口）。
        for exporter in service.exporters_snapshot() {
            let levels = exporter.levels();
            let threshold = service.threshold_for(&self.name, &levels);
            if message.level > threshold {
                continue;
            }
            let outcome = catch_unwind(AssertUnwindSafe(|| exporter.export(&message)));
            if outcome.is_err() {
                // 兜底告警只写宿主 sink，不走 exporter 扇出（回到扇出会递归）。
                if let Some(sink) = &sink {
                    let warn = LogRecord {
                        ts_millis,
                        level: LogLevel::Warn,
                        name: "logger".to_string(),
                        message: "an exporter panicked; one message was dropped".to_string(),
                        fiber_uid: None,
                        error_code: None,
                    };
                    let _ = catch_unwind(AssertUnwindSafe(|| sink.log(&warn)));
                }
            }
        }
        // 3) 环 buffer：只按 overflow 裁剪（K13-B6）。
        service.push_history(message);
    }
}

/// 当前时间（Unix 毫秒，UTC）。
fn timestamp_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}

/// 正文的渲染文本（K13-B4）：文本原样；错误正文 = 顶层消息 + 每层 cause 一行
/// （`  caused by: <cause>`）。
fn body_text(body: &LogBody) -> String {
    match body {
        LogBody::Text(text) => text.clone(),
        LogBody::Error { message, causes } => {
            let mut out = message.clone();
            for cause in causes {
                out.push_str("\n  caused by: ");
                out.push_str(cause);
            }
            out
        }
    }
}

/// 按行折断（K13-B4 / O1-B4 的**唯一一份实现**）：保留行结构，每行按 `max_length` 个字符切成
/// 多行（残留进续行），再以 `\n` 接回去。`max_length == 0` 表示不折断。
///
/// 两处共用：内核造 [`Message::content`] 时按 [`DEFAULT_MAX_LENGTH`] 折；logger-console 渲染时
/// 按 `ConsoleConfig::max_length` 再折（见 [`Message::content`] 的说明）。
///
/// ```
/// assert_eq!(cordis_core::break_lines("abcdefgh", 5), "abcde\nfgh");
/// assert_eq!(cordis_core::break_lines("a\nb", 0), "a\nb");
/// ```
pub fn break_lines(text: &str, max_length: usize) -> String {
    if max_length == 0 {
        return text.to_string();
    }
    let mut out: Vec<String> = Vec::new();
    for line in text.split('\n') {
        let chars: Vec<char> = line.chars().collect();
        if chars.len() <= max_length {
            out.push(line.to_string());
            continue;
        }
        for chunk in chars.chunks(max_length) {
            out.push(chunk.iter().collect());
        }
    }
    out.join("\n")
}

/// 沿 [`std::error::Error::source`] 链逐层取 cause 文本（由近到远）。
fn source_chain(error: &(dyn std::error::Error + 'static)) -> Vec<String> {
    let mut causes = Vec::new();
    let mut current = error.source();
    while let Some(cause) = current {
        causes.push(cause.to_string());
        current = cause.source();
    }
    causes
}

/// 把 fiber 名转成门面名（K13-B1 的 `hyphenate` 规则）：小写 + 连字符。
///
/// 规则：大写的词边界插 `-`（`MyWidget` → `my-widget`、`HTTPServer` → `http-server`），
/// 非字母数字的字符折叠成一个 `-`，首尾不留 `-`。
pub(crate) fn hyphenate(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut out = String::new();
    for (index, &ch) in chars.iter().enumerate() {
        if ch.is_ascii_uppercase() {
            let prev = index.checked_sub(1).map(|i| chars[i]);
            let next = chars.get(index + 1).copied();
            let word_start = match prev {
                None => false,
                Some(prev) if prev.is_ascii_lowercase() || prev.is_ascii_digit() => true,
                Some(prev) if prev.is_ascii_uppercase() => {
                    next.is_some_and(|next| next.is_ascii_lowercase())
                }
                Some(_) => false,
            };
            if word_start && !out.is_empty() && !out.ends_with('-') {
                out.push('-');
            }
            out.push(ch.to_ascii_lowercase());
        } else if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}
