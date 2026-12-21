//! # cordis-plugin-logger-console
//!
//! logger-console 插件包（M3，API-30）：把一条日志渲染成可读文本，输出走宿主注入的
//! [`LogWriter`]（**不碰 stdout**，不变式 6 的延伸口径）。
//!
//! 公开面：
//!
//! - [`NAME`]：规范名 `logger-console`（数据契约，API-31 的名字表）；
//! - [`LogWriter`]：输出目的地（宿主给：终端 / 文件 / 测试缓冲）；
//! - [`ConsoleConfig`] / [`LabelConfig`] / [`LabelAlign`]：渲染配置（默认值见方案 §9.3）；
//! - [`ConsoleExporter`]：既是 [`Exporter`]（直接用 `ctx.logger_service().exporter(..)` 注册）也是
//!   [`Plugin`]（`ctx.plugin(ConsoleExporter::new(writer), config)`，注册随 entry 生命周期释放）。
//!
//! 渲染是纯函数（O1-B2 / AC-07）：`render(&Message) -> String` / `render_with_previous(&Message,
//! Option<u64>) -> String` 拼「`[E|W|I|D]` 前缀 + 时间（`show_time`）+ 名字标签（`width` /
//! `margin` / `align`）+ 正文」，续行缩进到正文起始列；`show_diff` 在正文前插与上一条的时间差
//! （`+12ms`，上一时间由参数显式传入、由 `export` 记账）；`colors` 为真时前缀与时间用 ANSI
//! 包裹；正文每行按 `min(DEFAULT_MAX_LENGTH, max_length)` 折断（残留进续行；与内核共用
//! `cordis_core::break_lines` 这一份实现）。
//!
//! ## 例子
//!
//! ```
//! use std::cell::RefCell;
//! use std::rc::Rc;
//!
//! use cordis_core::{LogBody, LogLevel, Message};
//! use cordis_plugin_logger_console::{ConsoleExporter, LogWriter};
//!
//! struct Buffer(RefCell<Vec<String>>);
//! impl LogWriter for Buffer {
//!     fn write_line(&self, line: &str) {
//!         self.0.borrow_mut().push(line.to_string());
//!     }
//! }
//!
//! let buffer = Rc::new(Buffer(RefCell::new(Vec::new())));
//! let exporter = ConsoleExporter::new(buffer);
//! let message = Message {
//!     seq: 1,
//!     ts_millis: 3_723_000,
//!     name: Rc::from("demo"),
//!     level: LogLevel::Info,
//!     body: LogBody::Text("hello".into()),
//!     content: "hello".into(),
//!     fiber_uid: None,
//!     error_code: None,
//! };
//! assert_eq!(exporter.render(&message), "[I] 01:02:03 demo hello");
//! ```

#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rustdoc::broken_intra_doc_links)]
#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;

use cordis_core::{
    break_lines, Config, Context, CordisError, Exporter, ExporterLevels, LocalBoxFuture, LogLevel,
    Message, Plugin, ValidationError, DEFAULT_MAX_LENGTH,
};
use serde_json::{json, Map, Value};

/// 规范名（数据契约，API-31 的名字表）：`logger-console`。
pub const NAME: &str = "logger-console";

/// 时间那一段的 ANSI 颜色（亮黑 / 灰），`colors = true` 时用。
const TIME_COLOR: &str = "\u{1b}[90m";
/// 前缀与时间颜色的复位（默认前景色）。
const COLOR_RESET: &str = "\u{1b}[39m";

/// 输出目的地（API-30）：宿主给的一条「写一行」的口子。本包**不碰 stdout / stderr**。
pub trait LogWriter {
    /// 写一行（已经渲染好、不含换行）。实现不应 panic（即使 panic 也只丢这一行）。
    fn write_line(&self, line: &str);
}

/// 名字标签的对齐方式（O1-B2 的 `label.align`）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LabelAlign {
    /// 左对齐（名字在前、补空格在后）。
    #[default]
    Left,
    /// 右对齐（补空格在前；上游的 `padStart`）。
    Right,
}

/// 名字标签的配置（`label{width,margin,align}`）：`width` 对齐宽度、`margin` 尾随空格数。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LabelConfig {
    /// 对齐宽度（字符数；`0` = 不补齐）。
    pub width: usize,
    /// 名字标签之后的额外空格数。
    pub margin: usize,
    /// 对齐方式（默认左对齐）。
    pub align: LabelAlign,
}

impl Default for LabelConfig {
    /// 默认值（方案 §9.3）：`{ width: 0, margin: 0, align: Left }`。
    fn default() -> Self {
        Self {
            width: 0,
            margin: 0,
            align: LabelAlign::Left,
        }
    }
}

/// ConsoleExporter 的配置（O1-B4 / 方案 §9.3）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsoleConfig {
    /// `true` 时前缀与时间用 ANSI 包裹；缺省 `false`（宿主按终端能力打开，不自动探测 tty）。
    pub colors: bool,
    /// 正文每一行的折断宽度（字符数）；缺省 10240。`0` 表示不折断。
    ///
    /// 与内核的关系：`Message::content` 已由内核按 `DEFAULT_MAX_LENGTH`（10240）折断过（K13-B4）；
    /// 渲染时实际折宽**夹到 `min(10240, max_length)`**（宿主手造的更长行也按这个有效折宽折），
    /// 配比 10240 更大的值等价于 10240（不会把已被内核折开的地方拼回去）。
    pub max_length: usize,
    /// 该出口的级别阈值（`ExporterLevels{default, named}`）；缺省空表。
    pub levels: ExporterLevels,
    /// `true` 时在正文前插与上一条的时间差（`+12ms`）；缺省 `false`。
    pub show_diff: bool,
    /// `true` 时渲染时间；缺省 `true`。
    pub show_time: bool,
    /// 名字标签的配置；缺省 `{ width: 0, margin: 0, align: Left }`。
    pub label: LabelConfig,
}

impl Default for ConsoleConfig {
    /// 默认值（方案 §9.3）：`colors=false`、`max_length=10240`、`levels` 空、`show_diff=false`、
    /// `show_time=true`、`label={0,0,Left}`。
    fn default() -> Self {
        Self {
            colors: false,
            max_length: DEFAULT_MAX_LENGTH,
            levels: ExporterLevels::default(),
            show_diff: false,
            show_time: true,
            label: LabelConfig::default(),
        }
    }
}

impl Config for ConsoleConfig {
    /// 从原始配置解析：只认对象形状（`null` 当全文缺省）；未知键与类型不符都报校验错误。
    ///
    /// 键名与方案 §9.3 一致：`colors` / `max_length` / `levels` / `show_diff` / `show_time` /
    /// `label{width,margin,align}`。
    ///
    /// # Errors
    ///
    /// 形状不对、键名未知、字段类型不符、级别名 / 对齐名不认识时返回校验错误。
    fn validate(raw: &Value) -> Result<Self, ValidationError> {
        if raw.is_null() {
            return Ok(Self::default());
        }
        let Value::Object(map) = raw else {
            return Err(ValidationError::new(
                "logger-console config must be an object",
            ));
        };
        let mut config = Self::default();
        for (key, value) in map {
            match key.as_str() {
                "colors" => config.colors = parse_bool(value, "colors")?,
                "max_length" => config.max_length = parse_usize(value, "max_length")?,
                "levels" => config.levels = parse_levels(value)?,
                "show_diff" => config.show_diff = parse_bool(value, "show_diff")?,
                "show_time" => config.show_time = parse_bool(value, "show_time")?,
                "label" => config.label = parse_label(value)?,
                other => {
                    return Err(ValidationError::new(format!(
                        "unknown logger-console config key: {other}"
                    )))
                }
            }
        }
        Ok(config)
    }

    /// 可序列化形状（`Config::to_raw`）：与 `validate` 认的键一一对应。
    fn to_raw(&self) -> Value {
        let named: Map<String, Value> = self
            .levels
            .named
            .iter()
            .map(|(name, level)| (name.clone(), Value::String(level.as_str().to_string())))
            .collect();
        json!({
            "colors": self.colors,
            "max_length": self.max_length,
            "levels": {
                "default": self.levels.default.map(|level| Value::String(level.as_str().to_string())),
                "named": Value::Object(named),
            },
            "show_diff": self.show_diff,
            "show_time": self.show_time,
            "label": {
                "width": self.label.width,
                "margin": self.label.margin,
                "align": match self.label.align {
                    LabelAlign::Left => "left",
                    LabelAlign::Right => "right",
                },
            },
        })
    }
}

/// 字段解析：布尔。
fn parse_bool(value: &Value, key: &str) -> Result<bool, ValidationError> {
    value
        .as_bool()
        .ok_or_else(|| ValidationError::new(format!("{key} must be a boolean")))
}

/// 字段解析：非负整数。
fn parse_usize(value: &Value, key: &str) -> Result<usize, ValidationError> {
    value
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(|| ValidationError::new(format!("{key} must be a non-negative integer")))
}

/// 字段解析：级别字符串（`error` / `warn` / `info` / `debug`）。
fn parse_level(value: &Value) -> Result<LogLevel, ValidationError> {
    match value.as_str() {
        Some("error") => Ok(LogLevel::Error),
        Some("warn") => Ok(LogLevel::Warn),
        Some("info") => Ok(LogLevel::Info),
        Some("debug") => Ok(LogLevel::Debug),
        _ => Err(ValidationError::new(
            "level must be one of: error / warn / info / debug",
        )),
    }
}

/// 字段解析：`levels { default?, named { <name>: <level> } }`。
fn parse_levels(value: &Value) -> Result<ExporterLevels, ValidationError> {
    let Value::Object(map) = value else {
        return Err(ValidationError::new(
            "levels must be an object like { default, named }",
        ));
    };
    let mut levels = ExporterLevels::default();
    for (key, item) in map {
        match key.as_str() {
            "default" => {
                levels.default = if item.is_null() {
                    None
                } else {
                    Some(parse_level(item)?)
                };
            }
            "named" => {
                let Value::Object(named) = item else {
                    return Err(ValidationError::new("levels.named must be an object"));
                };
                for (name, level) in named {
                    levels.named.insert(name.clone(), parse_level(level)?);
                }
            }
            other => return Err(ValidationError::new(format!("unknown levels key: {other}"))),
        }
    }
    Ok(levels)
}

/// 字段解析：`label { width?, margin?, align? }`。
fn parse_label(value: &Value) -> Result<LabelConfig, ValidationError> {
    let Value::Object(map) = value else {
        return Err(ValidationError::new("label must be an object"));
    };
    let mut label = LabelConfig::default();
    for (key, item) in map {
        match key.as_str() {
            "width" => label.width = parse_usize(item, "label.width")?,
            "margin" => label.margin = parse_usize(item, "label.margin")?,
            "align" => {
                label.align = match item.as_str() {
                    Some("left") => LabelAlign::Left,
                    Some("right") => LabelAlign::Right,
                    _ => return Err(ValidationError::new("label.align must be left or right")),
                }
            }
            other => return Err(ValidationError::new(format!("unknown label key: {other}"))),
        }
    }
    Ok(label)
}

/// logger-console 的出口（API-30）：渲染一条消息并写进注入的 [`LogWriter`]。
///
/// 两种用法都支持（O1-B1）：
///
/// 1. 宿主自己 `ctx.logger_service().exporter(&ctx, Rc::new(exporter))`（输出接到自己的口）；
/// 2. `ctx.plugin(ConsoleExporter::new(writer), config)` 装成插件，注册随 entry 生命周期释放
///    （注册走调用方 ctx 的 effect，fiber 卸载即摘表）。
///
/// 装成插件时以 `ctx.plugin(..)` 传进来的配置为准（`with_config` 是直接注册那条路的口子）。
pub struct ConsoleExporter {
    /// 输出目的地（注入）。
    writer: Rc<dyn LogWriter>,
    /// 渲染配置（插件形态在 `apply` 里换成 `ctx.plugin` 的配置）。
    config: RefCell<ConsoleConfig>,
    /// 上一条消息的时间（O1-B3 的 `show_diff`：与上一条的间隔）。
    last_ts: Cell<Option<u64>>,
}

impl std::fmt::Debug for ConsoleExporter {
    /// 只打配置：writer 与上一条时间不展开。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConsoleExporter")
            .field("config", &self.config.borrow())
            .field("last_ts", &self.last_ts.get())
            .finish_non_exhaustive()
    }
}

impl ConsoleExporter {
    /// 用注入的 writer 造一个出口（配置取 [`ConsoleConfig::default`]）。
    pub fn new(writer: Rc<dyn LogWriter>) -> Self {
        Self {
            writer,
            config: RefCell::new(ConsoleConfig::default()),
            last_ts: Cell::new(None),
        }
    }

    /// 换一份配置（链式写法；直接注册那条路用）。
    #[must_use]
    pub fn with_config(self, config: ConsoleConfig) -> Self {
        *self.config.borrow_mut() = config;
        self
    }

    /// 当前配置的一份拷贝。
    pub fn config(&self) -> ConsoleConfig {
        self.config.borrow().clone()
    }

    /// 把一条消息渲染成文本（O1-B2 / AC-07 的判定面）：**纯函数**——只取决于 `(message, config)`，
    /// 不读不写任何可变渲染状态（所以同一条消息连调两次结果相同）；`show_diff` 的上一时间由
    /// [`render_with_previous`](Self::render_with_previous) 显式传入，这里等价于「没有上一条」。
    pub fn render(&self, message: &Message) -> String {
        self.render_with_previous(message, None)
    }

    /// 带「上一条的时间」的渲染（O1-B2 / O1-B3 的判定面）：**纯函数**——只取决于
    /// `(message, config, previous_ts_millis)`，不读不写任何可变渲染状态。
    ///
    /// 版式（逐字符可断言）：
    ///
    /// - 前缀：`[E]` / `[W]` / `[I]` / `[D]`（级别首字母大写）；`colors = true` 时按级别上色；
    /// - 时间：`HH:MM:SS`（UTC，取自 `message.ts_millis`）；`show_time = true` 才渲染；
    ///   `colors = true` 时套 ANSI 颜色；
    /// - 名字标签：`label.width` 对齐（`Left` 补尾空格、`Right` 补前空格）+ `label.margin` 个空格；
    /// - `show_diff = true` 且 `previous_ts_millis` 为 `Some` 时，正文前插 `+<间隔>ms`
    ///   （`message.ts_millis` 与上一时间之差，饱和到 0）；
    /// - 正文：保留行结构，每行按 `min(DEFAULT_MAX_LENGTH, max_length)` 个字符折断（残留进续行；
    ///   有效折宽在实现里就是 `config.max_length.min(DEFAULT_MAX_LENGTH)`——内核产出的 `content`
    ///   已按 10240 折过，宿主手造的更长行也按同一有效折宽折）；第 2 行起缩进到正文起始列
    ///   （空行不缩进）。
    ///
    /// 每段以单个空格相接（名字标签自己的 `margin` 另算）；续行缩进的列数按可见字符算
    /// （ANSI 转义不计宽）。「上一条」的记账（`last_ts` 的读写）只在
    /// [`Exporter::export`] 里做，渲染函数本身不记账。
    pub fn render_with_previous(
        &self,
        message: &Message,
        previous_ts_millis: Option<u64>,
    ) -> String {
        let config = self.config.borrow().clone();
        let gap = if config.show_diff {
            previous_ts_millis.map(|prev| message.ts_millis.saturating_sub(prev))
        } else {
            None
        };

        let mut out = String::new();
        // 可见列宽：ANSI 不占列。
        let mut visible = 0usize;

        let prefix = format!("[{}]", level_letter(message.level));
        if config.colors {
            out.push_str(level_color(message.level));
            out.push_str(&prefix);
            out.push_str(COLOR_RESET);
        } else {
            out.push_str(&prefix);
        }
        visible += prefix.chars().count();
        out.push(' ');
        visible += 1;

        if config.show_time {
            let time = format_time(message.ts_millis);
            if config.colors {
                out.push_str(TIME_COLOR);
                out.push_str(&time);
                out.push_str(COLOR_RESET);
            } else {
                out.push_str(&time);
            }
            visible += time.chars().count();
            out.push(' ');
            visible += 1;
        }

        let label = render_label(message.name.as_ref(), &config.label);
        if !label.is_empty() {
            visible += label.chars().count();
            out.push_str(&label);
            out.push(' ');
            visible += 1;
        }

        if let Some(gap) = gap {
            let diff = format!("+{gap}ms");
            visible += diff.chars().count();
            out.push_str(&diff);
            out.push(' ');
            visible += 1;
        }

        // 正文：保留行结构；每行按 min(DEFAULT_MAX_LENGTH, max_length) 折断（与内核 content 的上限
        // 一致：内核按 10240 折过，宿主手造的更长行也不超过这个有效折宽）；续行（非空）缩进到正文起始列。
        let indent = " ".repeat(visible);
        let fold = config.max_length.min(DEFAULT_MAX_LENGTH);
        let broken = break_lines(&message.content, fold);
        for (index, line) in broken.split('\n').enumerate() {
            if index > 0 {
                out.push('\n');
                if !line.is_empty() {
                    out.push_str(&indent);
                }
            }
            out.push_str(line);
        }
        out
    }
}

impl Exporter for ConsoleExporter {
    /// 阈值 = `config.levels`（缺省空表：按全局阈值 / 按名级别收）。
    fn levels(&self) -> ExporterLevels {
        self.config.borrow().levels.clone()
    }

    /// 渲染并写进 writer：渲染与写行都兜 panic（写不出去是宿主的问题，不能让日志反杀业务）。
    ///
    /// 「上一条的时间」的记账在这里：先读 `last_ts` 交给纯渲染函数（`show_diff` 的间隔），
    /// 渲染成功后把本条时间写回去；渲染本身不碰这份状态。一条消息的多行正文按行分次交给
    /// [`LogWriter::write_line`]（每次一行、不含换行），直接借 `&str`，不额外 clone writer。
    fn export(&self, message: &Message) {
        let previous = self.last_ts.get();
        let rendered = match catch_unwind(AssertUnwindSafe(|| {
            self.render_with_previous(message, previous)
        })) {
            Ok(text) => text,
            Err(_) => return,
        };
        self.last_ts.set(Some(message.ts_millis));
        for line in rendered.split('\n') {
            let _ = catch_unwind(AssertUnwindSafe(|| self.writer.write_line(line)));
        }
    }
}

impl Plugin for ConsoleExporter {
    type Config = ConsoleConfig;

    fn name(&self) -> &str {
        NAME
    }

    /// 装成插件（O1-B1）：配置取 `ctx.plugin` 的那份；注册走本 fiber 的 effect，卸载即摘表。
    ///
    /// # Errors
    ///
    /// - `lifecycle.inactive_effect`：调用方 fiber 正在卸载或已 dispose（注册门拒绝）。
    fn apply(
        self: Rc<Self>,
        ctx: Context,
        config: Self::Config,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            *self.config.borrow_mut() = config;
            let exporter: Rc<dyn Exporter> = self.clone();
            ctx.logger_service().exporter(&ctx, exporter)?;
            Ok(())
        })
    }
}

/// 级别前缀的字母（`E` / `W` / `I` / `D`）。
fn level_letter(level: LogLevel) -> char {
    match level {
        LogLevel::Error => 'E',
        LogLevel::Warn => 'W',
        LogLevel::Info => 'I',
        LogLevel::Debug => 'D',
    }
}

/// 前缀的 ANSI 颜色（`colors = true`）。
fn level_color(level: LogLevel) -> &'static str {
    match level {
        LogLevel::Error => "\u{1b}[31m",
        LogLevel::Warn => "\u{1b}[33m",
        LogLevel::Info => "\u{1b}[32m",
        LogLevel::Debug => "\u{1b}[34m",
    }
}

/// `ts_millis` → UTC 的 `HH:MM:SS`。
fn format_time(ts_millis: u64) -> String {
    let secs = ts_millis / 1000;
    let hours = (secs / 3600) % 24;
    let minutes = (secs / 60) % 60;
    let seconds = secs % 60;
    format!("{hours:02}:{minutes:02}:{seconds:02}")
}

/// 名字标签：对齐到 `width`（`Left` 补尾、`Right` 补前）+ `margin` 个空格。
fn render_label(name: &str, label: &LabelConfig) -> String {
    let pad = label.width.saturating_sub(name.chars().count());
    let mut out = String::new();
    match label.align {
        LabelAlign::Left => {
            out.push_str(name);
            out.push_str(&" ".repeat(pad));
        }
        LabelAlign::Right => {
            out.push_str(&" ".repeat(pad));
            out.push_str(name);
        }
    }
    out.push_str(&" ".repeat(label.margin));
    out
}
