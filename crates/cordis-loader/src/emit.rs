//! 两条写回路径共用的 serializer 骨架（设计 §6.7 / §8.7、D-M2-19、行为断言 S-YML-04）。
//!
//! 两条写回路径（parity L8 的边界）**只差一个 alias 开关**：
//!
//! | 路径 | 入口 | alias 策略 |
//! | --- | --- | --- |
//! | `stringify_entries` | [`stringify_entries`] | [`AliasPolicy::Expand`]：共享节点写全，不输出 `&anchor` / `*alias` |
//! | `Include::dump` 的序列化面 | [`dump_include`] | [`AliasPolicy::Preserve`]：共享节点首次 `&anchor`、之后 `*alias` |
//!
//! 两条都走同一个 [`stringify()`]，差别只有 [`AliasPolicy`] 一个参数（D-M2-19）——不各写一份，
//! 否则写回形状会漂移。
//!
//! **格式口径**（设计 §6.7 的表格）：字符串单引号（键也是）、`lineWidth` 默认 80
//! （[`StringifyOptions::with_line_width`] 可覆盖，`-1` 关闭折叠）。写出去的东西要能原样读回来，
//! 所以：
//!
//! - 字符串一律单引号（单引号写成两个单引号）——**不依赖「这个字符串能不能当 plain 写」的推断**，
//!   读回一定是 `Str`（`'123'` 不会变成 `Int`、`'yes'` 不会变成布尔）；与 dsh 的 js-yaml
//!   `singleQuote: true`（只在必要时才加引号）有格式差异，语义一致（parity L8 的处置是「可改形态」）。
//! - 含控制字符（换行 / 制表符等）的字符串走双引号加转义：单引号标量表达不了换行。
//! - 折叠只在「单个空格、前后都不是空格」处断行（换行会被 YAML 折回一个空格），所以折完再读
//!   回来的字符串不变。
//! - 浮点用能往返的最短形态（`1.0` 不会写成 `1`，否则读回会变成 `Int`）；`.inf` / `.nan` 按
//!   YAML 1.2 core 的字法写。
//!
//! **为什么自建 emitter 而不用 YAML crate 的**（设计 §9.1 判据 ④）：`yaml-rust2` 的
//! `YamlEmitter` 与 `saphyr` 都不输出 anchor / alias，`saphyr` 也没有行宽；而 alias 开关要靠
//! [`ConfigValue::identity`] 的 `Rc` 身份，第三方 emitter 的值模型装不下共享节点。
//!
//! **不做 `!!js` 的输出**（D9）：写回时不可能出现表达式节点，这里也没有产出它的路径。

use std::collections::HashMap;
use std::fmt::Write as _;

use crate::value::{ConfigObject, ConfigValue};

/// 默认行宽（设计 §6.7 的表格：`lineWidth = 80`）。
pub const DEFAULT_LINE_WIDTH: i32 = 80;

/// alias 策略：两条写回路径**唯一**的差别（D-M2-19）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AliasPolicy {
    /// **不输出 alias**：同一 `Rc` 节点第二次出现时把结构写全（`stringify_entries` 的选择，
    /// 对应 dsh 的 `aliasDuplicateObjects: false`）。
    Expand,
    /// **保留共享**：同一 `Rc` 节点第一次出现带 `&anchor`，之后写 `*alias`（`Include::dump` 的选择）。
    Preserve,
}

/// 序列化选项（两条写回路径共用；没有 alias 字段——策略是 [`stringify()`] 的参数）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StringifyOptions {
    line_width: i32,
}

impl Default for StringifyOptions {
    fn default() -> Self {
        Self {
            line_width: DEFAULT_LINE_WIDTH,
        }
    }
}

impl StringifyOptions {
    /// 默认选项：行宽 80。
    pub fn new() -> Self {
        Self::default()
    }

    /// 覆盖行宽：`-1` 关闭折叠（设计 §6.7 的表格）。
    pub fn with_line_width(mut self, line_width: i32) -> Self {
        self.line_width = line_width;
        self
    }

    /// 当前行宽；`<= 0` 表示不折叠。
    pub fn line_width(&self) -> i32 {
        self.line_width
    }
}

/// 唯一的 serializer 骨架：**`policy` 是两条写回路径唯一的差别**（D-M2-19）。
///
/// 输出总是以换行结尾；空数组写 `[]`、空对象写 `{}`，嵌套结构按块写。
///
/// ```
/// use cordis_loader::emit::{stringify, AliasPolicy, StringifyOptions};
/// use cordis_loader::value::{ConfigObject, ConfigValue};
/// use std::rc::Rc;
///
/// let shared = ConfigValue::object(ConfigObject::from_iter([(
///     Rc::from("value"),
///     ConfigValue::Int(1),
/// )]));
/// let rows = ConfigValue::array(vec![shared.clone(), shared]);
/// let options = StringifyOptions::default();
/// let rows_text = stringify(&rows, &options, AliasPolicy::Expand);
/// assert!(!rows_text.contains('&'));
/// let dump_text = stringify(&rows, &options, AliasPolicy::Preserve);
/// assert!(dump_text.contains("&ref1"));
/// assert!(dump_text.contains("*ref1"));
/// ```
pub fn stringify(value: &ConfigValue, options: &StringifyOptions, policy: AliasPolicy) -> String {
    let mut emitter = Emitter::new(*options, policy);
    emitter.emit(value);
    emitter.out
}

/// `stringify_entries`：entry 列表 / patch 片段的写回——**不输出 alias**（共享节点写全）。
///
/// 与 [`dump_include`] 走同一个 [`stringify()`]，只差 alias 策略（D-M2-19）。
///
/// ```
/// use cordis_loader::emit::{stringify_entries, StringifyOptions};
/// use cordis_loader::value::{ConfigObject, ConfigValue};
/// use std::rc::Rc;
///
/// let shared = ConfigValue::object(ConfigObject::from_iter([(
///     Rc::from("value"),
///     ConfigValue::Int(1),
/// )]));
/// let rows = ConfigValue::array(vec![shared.clone(), shared]);
/// let text = stringify_entries(&rows, &StringifyOptions::default());
/// assert_eq!(text, "- 'value': 1\n- 'value': 1\n");
/// ```
pub fn stringify_entries(value: &ConfigValue, options: &StringifyOptions) -> String {
    stringify(value, options, AliasPolicy::Expand)
}

/// `Include::dump` 的序列化面：**保留共享**（同一 `Rc` 节点第二次出现写 `*alias`）。
///
/// 与 [`stringify_entries`] 走同一个 [`stringify()`]，只差 alias 策略（D-M2-19）。
///
/// ```
/// use cordis_loader::emit::{dump_include, StringifyOptions};
/// use cordis_loader::value::{ConfigObject, ConfigValue};
/// use std::rc::Rc;
///
/// let shared = ConfigValue::object(ConfigObject::from_iter([(
///     Rc::from("value"),
///     ConfigValue::Int(1),
/// )]));
/// let rows = ConfigValue::array(vec![shared.clone(), shared]);
/// let text = dump_include(&rows, &StringifyOptions::default());
/// assert_eq!(text, "- &ref1\n  'value': 1\n- *ref1\n");
/// ```
pub fn dump_include(value: &ConfigValue, options: &StringifyOptions) -> String {
    stringify(value, options, AliasPolicy::Preserve)
}

/// 写回用的 emitter：一棵 `ConfigValue` 走一遍。
#[derive(Debug)]
struct Emitter {
    options: StringifyOptions,
    policy: AliasPolicy,
    out: String,
    /// Preserve 模式下：identity → 整棵树里出现几次（至少 2 次才需要 anchor）。
    counts: HashMap<usize, usize>,
    /// 已经写过 `&anchor` 的节点：identity → 名字。
    anchors: HashMap<usize, String>,
    next_anchor: usize,
}

impl Emitter {
    fn new(options: StringifyOptions, policy: AliasPolicy) -> Self {
        Self {
            options,
            policy,
            out: String::new(),
            counts: HashMap::new(),
            anchors: HashMap::new(),
            next_anchor: 0,
        }
    }

    fn emit(&mut self, value: &ConfigValue) {
        if self.policy == AliasPolicy::Preserve {
            count_shares(value, &mut self.counts);
        }
        match value {
            ConfigValue::Array(items) if !items.is_empty() => self.write_sequence(items, 0, false),
            ConfigValue::Object(object) if !object.is_empty() => {
                self.write_mapping(object, 0, false)
            }
            ConfigValue::Array(_) => self.out.push_str("[]\n"),
            ConfigValue::Object(_) => self.out.push_str("{}\n"),
            scalar => {
                let column = self.column();
                self.write_scalar(scalar, 0, column);
                self.out.push('\n');
            }
        }
    }

    /// 当前行的列数（按字符算，只为折行用）。
    fn column(&self) -> usize {
        match self.out.rfind('\n') {
            Some(index) => self.out[index + 1..].chars().count(),
            None => self.out.chars().count(),
        }
    }

    fn push_indent(&mut self, indent: usize) {
        for _ in 0..indent {
            self.out.push(' ');
        }
    }

    /// 这个名字已经被登记过 ⇒ 这里是「第二次及以后出现」，该写 `*alias`。
    fn alias_name(&self, value: &ConfigValue) -> Option<String> {
        if self.policy != AliasPolicy::Preserve {
            return None;
        }
        let id = value.identity()?;
        self.anchors.get(&id).cloned()
    }

    /// 这个节点会被共享（整棵树里出现至少 2 次）⇒ 分配一个 anchor 名字。
    fn anchor_name(&mut self, value: &ConfigValue) -> Option<String> {
        if self.policy != AliasPolicy::Preserve {
            return None;
        }
        let id = value.identity()?;
        if self.counts.get(&id).copied().unwrap_or(0) < 2 {
            return None;
        }
        let name = format!("ref{}", self.next_anchor + 1);
        self.next_anchor += 1;
        self.anchors.insert(id, name.clone());
        Some(name)
    }

    /// 前缀（`key:` / `- `）已经写好：接着写值。
    ///
    /// - `separator`：行内值前面要不要补一个空格（`key:` 要，`- ` 不要——它已经带空格）；
    /// - `inline_block`：非空集合能不能就着这一行开始（序列项可以，`key:` 之后不行）。
    ///
    /// 返回 `true` 表示值已经写完（块写自带换行），`false` 表示这一行还等着补换行。
    fn write_value(
        &mut self,
        value: &ConfigValue,
        child_indent: usize,
        inline_block: bool,
        separator: bool,
    ) -> bool {
        // ① 第二次及以后出现的共享节点：写 `*alias`（结构不再写一遍）。
        if let Some(name) = self.alias_name(value) {
            if separator {
                self.out.push(' ');
            }
            self.out.push('*');
            self.out.push_str(&name);
            return false;
        }
        // ② 首次出现且会被共享：先写 `&anchor`。
        let anchor = self.anchor_name(value);
        if is_block(value) {
            if let Some(name) = &anchor {
                if separator {
                    self.out.push(' ');
                }
                self.out.push('&');
                self.out.push_str(name);
                self.out.push('\n');
                self.write_block(value, child_indent, false);
            } else if inline_block {
                self.write_block(value, child_indent, true);
            } else {
                self.out.push('\n');
                self.write_block(value, child_indent, false);
            }
            return true;
        }
        if separator {
            self.out.push(' ');
        }
        if let Some(name) = &anchor {
            self.out.push('&');
            self.out.push_str(name);
            self.out.push(' ');
        }
        let column = self.column();
        self.write_scalar(value, child_indent, column);
        false
    }

    fn write_block(&mut self, value: &ConfigValue, indent: usize, inline_first: bool) {
        match value {
            ConfigValue::Array(items) if !items.is_empty() => {
                self.write_sequence(items, indent, inline_first)
            }
            ConfigValue::Object(object) if !object.is_empty() => {
                self.write_mapping(object, indent, inline_first)
            }
            // 走到这里说明调用方判过 is_block；兜底写行内形态，不 panic。
            scalar => {
                if !inline_first {
                    self.push_indent(indent);
                }
                let column = self.column();
                self.write_scalar(scalar, indent, column);
                self.out.push('\n');
            }
        }
    }

    /// 块映射：每行一个 `'key': value`。
    fn write_mapping(&mut self, object: &ConfigObject, indent: usize, inline_first: bool) {
        for (index, (key, value)) in object.iter().enumerate() {
            if !(inline_first && index == 0) {
                self.push_indent(indent);
            }
            self.write_key(key);
            self.out.push(':');
            if !self.write_value(value, indent + 2, false, true) {
                self.out.push('\n');
            }
        }
    }

    /// 块序列：每行一个 `- item`。
    fn write_sequence(&mut self, items: &[ConfigValue], indent: usize, inline_first: bool) {
        for (index, item) in items.iter().enumerate() {
            if !(inline_first && index == 0) {
                self.push_indent(indent);
            }
            self.out.push_str("- ");
            if !self.write_value(item, indent + 2, true, false) {
                self.out.push('\n');
            }
        }
    }

    fn write_key(&mut self, key: &str) {
        if key.chars().any(char::is_control) {
            self.write_double_quoted(key);
            return;
        }
        self.out.push('\'');
        for ch in key.chars() {
            if ch == '\'' {
                self.out.push_str("\'\'");
            } else {
                self.out.push(ch);
            }
        }
        self.out.push('\'');
    }

    fn write_scalar(&mut self, value: &ConfigValue, indent: usize, column: usize) {
        match value {
            ConfigValue::Null => self.out.push_str("null"),
            ConfigValue::Bool(true) => self.out.push_str("true"),
            ConfigValue::Bool(false) => self.out.push_str("false"),
            ConfigValue::Int(number) => {
                let _ = write!(self.out, "{number}");
            }
            ConfigValue::Float(number) => self.write_float(*number),
            ConfigValue::Str(text) => self.write_string(text, indent, column),
            ConfigValue::Array(_) => self.out.push_str("[]"),
            ConfigValue::Object(_) => self.out.push_str("{}"),
        }
    }

    fn write_float(&mut self, number: f64) {
        if number.is_nan() {
            self.out.push_str(".nan");
        } else if number == f64::INFINITY {
            self.out.push_str(".inf");
        } else if number == f64::NEG_INFINITY {
            self.out.push_str("-.inf");
        } else {
            // Debug 是能往返的最短形态，且整数值带 .0（1.0 写成 1 的话读回会变成 Int）。
            let _ = write!(self.out, "{number:?}");
        }
    }

    fn write_string(&mut self, text: &str, indent: usize, column: usize) {
        if text.chars().any(char::is_control) {
            // 单引号标量表达不了换行 / 制表符；这一档走双引号加转义。
            self.write_double_quoted(text);
            return;
        }
        self.write_single_quoted(text, indent, column);
    }

    fn write_double_quoted(&mut self, text: &str) {
        self.out.push('"');
        for ch in text.chars() {
            match ch {
                '"' => self.out.push_str("\\\""),
                '\\' => self.out.push_str("\\\\"),
                '\n' => self.out.push_str("\\n"),
                '\r' => self.out.push_str("\\r"),
                '\t' => self.out.push_str("\\t"),
                other if other.is_control() => {
                    let _ = write!(self.out, "\\u{:04x}", other as u32);
                }
                other => self.out.push(other),
            }
        }
        self.out.push('"');
    }

    /// 单引号字符串，超出行宽就在空格处折行（行宽 `<= 0` 不折）。
    ///
    /// 折掉的那个空格由换行表示（YAML 把单引号标量里的换行折回一个空格），所以读回来不变。
    fn write_single_quoted(&mut self, text: &str, indent: usize, column: usize) {
        self.out.push('\'');
        let mut column = column + 1;
        let chars: Vec<char> = text.chars().collect();
        let width = self.options.line_width;
        let mut index = 0;
        while index < chars.len() {
            let ch = chars[index];
            if ch == '\'' {
                self.out.push_str("\'\'");
                column += 2;
                index += 1;
                continue;
            }
            // 可折的空格：单个空格，前后都不是空格，且后面还有内容。
            let foldable = ch == ' '
                && index > 0
                && chars[index - 1] != ' '
                && chars.get(index + 1).is_some_and(|next| *next != ' ');
            if foldable && width > 0 {
                let next_word: usize = chars[index + 1..]
                    .iter()
                    .take_while(|next| **next != ' ')
                    .map(|next| if *next == '\'' { 2 } else { 1 })
                    .sum();
                if column + 1 + next_word > width as usize {
                    self.out.push('\n');
                    self.push_indent(indent);
                    column = indent;
                    // 这一步吃掉那个空格：折行本身会折回一个空格。
                    index += 1;
                    continue;
                }
            }
            self.out.push(ch);
            column += 1;
            index += 1;
        }
        self.out.push('\'');
    }
}

/// 非空集合：按块写。
fn is_block(value: &ConfigValue) -> bool {
    match value {
        ConfigValue::Array(items) => !items.is_empty(),
        ConfigValue::Object(object) => !object.is_empty(),
        _ => false,
    }
}

/// 数每个节点在整棵树里出现几次（数到 2 就够；已经数过的节点不再往子树里走）。
fn count_shares(value: &ConfigValue, counts: &mut HashMap<usize, usize>) {
    if let Some(id) = value.identity() {
        let count = counts.entry(id).or_insert(0);
        *count += 1;
        if *count > 1 {
            return;
        }
    }
    match value {
        ConfigValue::Array(items) => {
            for item in items.iter() {
                count_shares(item, counts);
            }
        }
        ConfigValue::Object(object) => {
            for (_, item) in object.iter() {
                count_shares(item, counts);
            }
        }
        _ => {}
    }
}
