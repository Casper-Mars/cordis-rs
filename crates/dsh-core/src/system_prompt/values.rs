//! 值类型（方案 §4.1 / §5.1）：段与 context 的注册值、装配面、渲染面、`source.sections` 记录、
//! 投影状态与有序变量表。
//!
//! - [`PromptSection`] / [`PromptContext`]：注册输入（`order` 必须有限由注册面判；名字不校验，
//!   空名到准入才报）；
//! - [`ToolProviderResult`]：一次装配里一个工具 provider 的贡献（`known_names` 缺省 = `schemas` 的名字）；
//! - [`AssembledSection`] / [`AssembledContext`] / [`PromptPresentation`]：**未插值**的装配面
//!   （waterfall 的输入 / 输出）；[`PromptAssembly`] 再加 `tools` 与两个捕获面（`session` / `rendered`）；
//! - [`RenderedSection`]：准入的输入（文本已插值 + trim）；
//! - [`SectionState`]：`system/message.source.sections` 的一条记录（**写与读同一个类型**，JSON 键
//!   camelCase 与 TS 逐字一致）；[`CommittedSection`] / [`SectionAdmissions`]：投影里的有效指令与状态；
//! - [`PromptVariables`]：**有序**变量表（`Vec` 顺序 = 首次注册序，重复赋值原位改值，D-P1-04-16）。
//!
//! 本文件是值层：不 `use` 服务 / 注册表面；`Session` 句柄经模块根转一手
//! （`use crate::system_prompt::Session`）。

use std::fmt;
use std::rc::Rc;

use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::{DshError, ErrorCode};
use crate::session::SurfaceIntent;
use crate::system_prompt::context::AssembleContext;
use crate::system_prompt::Session;
use crate::values::{Message, ToolSchema};

/// 段 / context 的文本来源：静态串，或带本次 [`AssembleContext`] 的 provider（每次装配求值一次）。
#[derive(Clone)]
pub enum SectionText {
    /// 静态文本。
    Static(String),
    /// provider：只在这次注册生效时求值（`&AssembleContext` 进，字符串出）。
    Dynamic(Rc<dyn Fn(&AssembleContext) -> String>),
}

impl SectionText {
    /// 求值（`context` 只给 provider 用；静态文本忽略它）。
    pub fn evaluate(&self, context: &AssembleContext) -> String {
        match self {
            SectionText::Static(text) => text.clone(),
            SectionText::Dynamic(provider) => provider(context),
        }
    }
}

impl fmt::Debug for SectionText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SectionText::Static(text) => f.debug_tuple("Static").field(text).finish(),
            SectionText::Dynamic(_) => f.debug_tuple("Dynamic").field(&"<provider>").finish(),
        }
    }
}

impl From<String> for SectionText {
    fn from(text: String) -> Self {
        SectionText::Static(text)
    }
}

impl From<&str> for SectionText {
    fn from(text: &str) -> Self {
        SectionText::Static(text.to_string())
    }
}

/// context 的文本来源（与 [`SectionText`] 同型，方案 §5.1 的 `ContextText`）。
pub type ContextText = SectionText;

/// 一个段注册（上游 `PromptSection`）：名字 / 位置 / 文本 / 是否插值 / 三个通知与独占标志。
///
/// `name` 不校验（上游也不校验，空名到 `assert_distinct_sections` 才报）；`order` 必须有限
/// （NaN / ±inf 由注册面拒成 [`crate::system_prompt::fault::PromptFault::NonFiniteOrder`]）；
/// `retirement` 若给必须 trim 后非空（`EmptyRetirement`）。
#[derive(Debug, Clone)]
pub struct PromptSection {
    /// 逻辑来源名（最近作用域 + 同层最新注册赢）。
    pub name: String,
    /// 数值位置（升序排出；同 order 按码元名序）。
    pub order: f64,
    /// 文本（静态或 provider）。
    pub text: SectionText,
    /// 是否插值 `{{variable}}`（缺省 `true`；`false` 保留字面量）。
    pub interpolate: bool,
    /// 独占整份系统提示（生效的 `complete` 段在排队之后被恢复成唯一段）。
    pub complete: bool,
    /// 文本变更时排在前面的通知（trim 后为空 ⇒ 不带通知）。
    pub replacement: Option<String>,
    /// 没有可见注册再解析这个段时给会话的字面通知（缺省走默认文案）。
    pub retirement: Option<String>,
}

impl PromptSection {
    /// 造一个段（`interpolate: true`、`complete: false`、无 replacement / retirement）。
    pub fn new(name: impl Into<String>, order: f64, text: impl Into<SectionText>) -> Self {
        PromptSection {
            name: name.into(),
            order,
            text: text.into(),
            interpolate: true,
            complete: false,
            replacement: None,
            retirement: None,
        }
    }

    /// 设 `interpolate`（链式）。
    pub fn interpolate(mut self, interpolate: bool) -> Self {
        self.interpolate = interpolate;
        self
    }

    /// 设 `complete`（链式）。
    pub fn complete(mut self, complete: bool) -> Self {
        self.complete = complete;
        self
    }

    /// 设 `replacement`（链式）。
    pub fn replacement(mut self, replacement: impl Into<String>) -> Self {
        self.replacement = Some(replacement.into());
        self
    }

    /// 设 `retirement`（链式）。
    pub fn retirement(mut self, retirement: impl Into<String>) -> Self {
        self.retirement = Some(retirement.into());
        self
    }
}

/// 一个运行上下文注册（上游 `PromptContext`）：同名拒绝（不并存）；`required` 缺省 false。
#[derive(Debug, Clone)]
pub struct PromptContext {
    /// 唯一的 context 名。
    pub name: String,
    /// 数值位置（升序拼接；必须有限）。
    pub order: f64,
    /// 文本（静态或 provider；空文本不贡献）。
    pub text: ContextText,
    /// 是否插值（缺省 `true`）。
    pub interpolate: bool,
    /// 可选运行上下文被抑制时是否保留（缺省 `false`）。
    pub required: bool,
}

impl PromptContext {
    /// 造一个 context（`interpolate: true`、`required: false`）。
    pub fn new(name: impl Into<String>, order: f64, text: impl Into<ContextText>) -> Self {
        PromptContext {
            name: name.into(),
            order,
            text: text.into(),
            interpolate: true,
            required: false,
        }
    }

    /// 设 `interpolate`（链式）。
    pub fn interpolate(mut self, interpolate: bool) -> Self {
        self.interpolate = interpolate;
        self
    }

    /// 设 `required`（链式）。
    pub fn required(mut self, required: bool) -> Self {
        self.required = required;
        self
    }
}

/// 一个工具 provider 在**这一次装配**里的贡献：模型可见声明 + 限制前的名字全集。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolProviderResult {
    /// 本次装配贡献的声明。
    pub schemas: Vec<ToolSchema>,
    /// `toolOrder` 校验用的名字全集（缺省 = `schemas` 的名字）。
    pub known_names: Option<Vec<String>>,
}

/// 一个段装配后的形态（`PromptSection` 的文本已求值，**尚未插值**）。
#[derive(Debug, Clone, PartialEq)]
pub struct AssembledSection {
    /// 段名。
    pub name: String,
    /// 位置。
    pub order: f64,
    /// 已求值的文本（未插值）。
    pub text: String,
    /// 是否插值。
    pub interpolate: bool,
    /// 独占标志。
    pub complete: bool,
    /// 文本变更前的通知（未 trim 的原始值；`RenderedSection` 里才 trim）。
    pub replacement: Option<String>,
    /// 合成的退役记录（文本是退役通知）。
    pub retire: bool,
}

/// 一个 context 装配后的形态（文本已求值，**尚未插值**）。
#[derive(Debug, Clone, PartialEq)]
pub struct AssembledContext {
    /// context 名。
    pub name: String,
    /// 已求值的文本（未插值）。
    pub text: String,
    /// 是否插值。
    pub interpolate: bool,
}

/// 有序变量表（上游 `Record<string, string | undefined>`）：**键位不因重复赋值移动**。
///
/// `None` = 已注册但本次无值（上游 `undefined`）；`registered variables:` 清单与插值报错都按
/// 这张表的顺序（首次注册序，D-P1-04-16）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptVariables {
    entries: Vec<(String, Option<String>)>,
}

impl PromptVariables {
    /// 空表。
    pub fn new() -> Self {
        PromptVariables::default()
    }

    /// 赋值：已存在 ⇒ **原位**改值（键位不动）；不存在 ⇒ 追加到尾部（`None` 也算已注册）。
    pub fn insert(&mut self, name: impl Into<String>, value: Option<String>) {
        let name = name.into();
        match self.entries.iter_mut().find(|(key, _)| *key == name) {
            Some((_, slot)) => *slot = value,
            None => self.entries.push((name, value)),
        }
    }

    /// 查一个名字（`None` = 没注册；`Some(None)` = 注册了但本次无值）。
    pub fn get(&self, name: &str) -> Option<&Option<String>> {
        self.entries
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value)
    }

    /// 是否注册过这个名字。
    pub fn contains_key(&self, name: &str) -> bool {
        self.entries.iter().any(|(key, _)| key == name)
    }

    /// 已注册的名字（插入序；插值报错的 `registered variables:` 清单按它输出）。
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|(key, _)| key.as_str())
    }

    /// 键值对（插入序）。
    pub fn iter(&self) -> impl Iterator<Item = (&str, Option<&str>)> {
        self.entries
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_deref()))
    }

    /// 条目数。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 是否空表。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// waterfall 的输入 / 输出：段 + context + 变量（**工具声明不在里面**——provider 拥有，监听者改不到）。
#[derive(Debug, Clone, PartialEq)]
pub struct PromptPresentation {
    /// 段（未插值）。
    pub sections: Vec<AssembledSection>,
    /// context（未插值）。
    pub contexts: Vec<AssembledContext>,
    /// 变量表（有序）。
    pub variables: PromptVariables,
}

/// 一次装配的成品（方案 §4.4 ①）：呈现面 + 工具声明 + 两个**捕获面**。
///
/// 比较不是闭包、不是字段：`system_updates(assembly, retry)` 是服务方法（提交时读已提交状态）。
/// 没有会话时 `session: None`、`rendered` 为空。
#[derive(Debug, Clone)]
pub struct PromptAssembly {
    /// 段（waterfall 之后、complete 恢复之后的呈现面）。
    pub sections: Vec<AssembledSection>,
    /// context（waterfall 之后、抑制过滤之后的呈现面）。
    pub contexts: Vec<AssembledContext>,
    /// 变量表。
    pub variables: PromptVariables,
    /// 工具声明（provider 拥有，按 `toolOrder` 排好）。
    pub tools: Vec<ToolSchema>,
    /// 会话句柄（`context.session` 的捕获）。
    pub session: Option<Rc<Session>>,
    /// 装配时刻算好的 active / retired 记录（准入的输入；`assert_distinct_sections` 已在装配里跑过）。
    pub rendered: Rc<[RenderedSection]>,
}

/// 准入的输入：一条已插值并 trim 过的段贡献。
#[derive(Debug, Clone, PartialEq)]
pub enum RenderedSection {
    /// 生效段。
    Active {
        /// 段名。
        name: String,
        /// 位置（`total_cmp` 排序用）。
        order: f64,
        /// 文本（已插值 + trim）。
        text: String,
        /// 变更通知（trim 过；`Some("")` = 不带通知）。
        replacement: Option<String>,
        /// 独占标志。
        complete: bool,
    },
    /// 退役通知（没有可见注册再解析这个名字了）。
    Retired {
        /// 段名。
        name: String,
        /// 原定义的位置。
        order: f64,
        /// 退役通知（已 trim）。
        notice: String,
        /// 原定义的独占标志。
        complete: bool,
    },
}

impl RenderedSection {
    /// 段名。
    pub fn name(&self) -> &str {
        match self {
            RenderedSection::Active { name, .. } | RenderedSection::Retired { name, .. } => name,
        }
    }

    /// 位置。
    pub fn order(&self) -> f64 {
        match self {
            RenderedSection::Active { order, .. } | RenderedSection::Retired { order, .. } => {
                *order
            }
        }
    }

    /// 独占标志。
    pub fn complete(&self) -> bool {
        match self {
            RenderedSection::Active { complete, .. }
            | RenderedSection::Retired { complete, .. } => *complete,
        }
    }
}

/// 一条 `system/message` 的写入（`{ message, intent }`）。
#[derive(Debug, Clone, PartialEq)]
pub struct SystemUpdate {
    /// 系统消息。
    pub message: Message,
    /// 表面意图（append / replace）。
    pub intent: SurfaceIntent,
}

/// `system/message.source.sections` 的一条记录（**写与读同一个类型**；JSON 键 camelCase）。
#[derive(Debug, Clone, PartialEq)]
pub enum SectionState {
    /// 生效段：`contentIndex` 指向文本块（空文本也指向那个块），`noticeIndex` 可选。
    Active {
        /// 段名。
        name: String,
        /// 位置。
        order: f64,
        /// 文本块的下标。
        content_index: usize,
        /// 通知块的下标（空 = 没写通知）。
        notice_index: Vec<usize>,
    },
    /// 退役记录：只有 `noticeIndex`。
    Retired {
        /// 段名。
        name: String,
        /// 通知块的下标。
        notice_index: Vec<usize>,
    },
}

impl SectionState {
    /// 段名。
    pub fn name(&self) -> &str {
        match self {
            SectionState::Active { name, .. } | SectionState::Retired { name, .. } => name,
        }
    }

    /// 落成 JSON（`state` = `"active"` / `"retired"`；`noticeIndex` 空则省略）。
    pub fn to_json(&self) -> JsonValue {
        let mut object = JsonMap::new();
        match self {
            SectionState::Active {
                name,
                order,
                content_index,
                notice_index,
            } => {
                object.insert("name".into(), JsonValue::String(name.clone()));
                object.insert("order".into(), json_number(*order));
                object.insert("state".into(), JsonValue::String("active".into()));
                object.insert(
                    "contentIndex".into(),
                    JsonValue::Number((*content_index as u64).into()),
                );
                if !notice_index.is_empty() {
                    object.insert("noticeIndex".into(), json_indices(notice_index));
                }
            }
            SectionState::Retired { name, notice_index } => {
                object.insert("name".into(), JsonValue::String(name.clone()));
                object.insert("state".into(), JsonValue::String("retired".into()));
                if !notice_index.is_empty() {
                    object.insert("noticeIndex".into(), json_indices(notice_index));
                }
            }
        }
        JsonValue::Object(object)
    }

    /// 从 JSON 读回（**宽容**：未知键忽略；已知键形状不对 ⇒ `LogCorrupt`）。
    pub fn from_json(value: &JsonValue) -> Result<Self, DshError> {
        let Some(object) = value.as_object() else {
            return Err(corrupt("section state must be an object"));
        };
        let name = require_string(object, "name")?;
        let state = require_string(object, "state")?;
        match state.as_str() {
            "active" => {
                let order = object
                    .get("order")
                    .and_then(JsonValue::as_f64)
                    .ok_or_else(|| corrupt("active section state needs a numeric \"order\""))?;
                let content_index = require_index(object, "contentIndex")?;
                let notice_index = optional_indices(object, "noticeIndex")?;
                Ok(SectionState::Active {
                    name,
                    order,
                    content_index,
                    notice_index,
                })
            }
            "retired" => {
                let notice_index = optional_indices(object, "noticeIndex")?;
                Ok(SectionState::Retired { name, notice_index })
            }
            other => Err(corrupt(format!(
                "unknown section state \"{other}\" (expected \"active\" or \"retired\")"
            ))),
        }
    }
}

/// 一条已提交的有效指令（投影里的一份）。
#[derive(Debug, Clone, PartialEq)]
pub struct CommittedSection {
    /// 段名。
    pub name: String,
    /// 位置。
    pub order: f64,
    /// 文本（已插值 + trim）。
    pub text: String,
}

/// `systemSections` 投影状态：已提交的有效指令 + 两条事件折出来的标志。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SectionAdmissions {
    /// 已提交的有效指令。
    pub sections: Vec<CommittedSection>,
    /// 最近一条 `system/message` 的 `source.complete`。
    pub complete: bool,
    /// 需要整份重建（遇到 `compaction/summary` 或没有 `sections` 的旧消息）。
    pub needs_rebuild: bool,
}

/// 构造错误（畸形记录 → `session.log_corrupt`，P1-01 既有码，不新增；消息前缀 `systemSections: `）。
///
/// **全模块唯一一份**：本文件的记录读写（[`SectionState::from_json`]）、`admission` 的
/// [`crate::system_prompt::admission::SystemPromptSource::from_message`] 与 `projection` 的
/// [`crate::system_prompt::projection::apply`] 都调这里（别各自再抄一份构造器）。
pub(crate) fn corrupt(message: impl fmt::Display) -> DshError {
    DshError::new(ErrorCode::LogCorrupt, format!("systemSections: {message}"))
}

/// 数值 → JSON 数字（非有限数落成 `null`，与 `serde_json` 对 f64 的处理一致）。
fn json_number(value: f64) -> JsonValue {
    serde_json::Number::from_f64(value)
        .map(JsonValue::Number)
        .unwrap_or(JsonValue::Null)
}

/// 下标列表 → JSON 数组。
fn json_indices(indices: &[usize]) -> JsonValue {
    JsonValue::Array(
        indices
            .iter()
            .map(|index| JsonValue::Number((*index as u64).into()))
            .collect(),
    )
}

fn require_string(object: &JsonMap<String, JsonValue>, key: &str) -> Result<String, DshError> {
    object
        .get(key)
        .and_then(JsonValue::as_str)
        .map(str::to_owned)
        .ok_or_else(|| corrupt(format!("section state needs a string \"{key}\"")))
}

fn require_index(object: &JsonMap<String, JsonValue>, key: &str) -> Result<usize, DshError> {
    object
        .get(key)
        .and_then(JsonValue::as_u64)
        .map(|index| index as usize)
        .ok_or_else(|| corrupt(format!("section state needs a \"{key}\" index")))
}

fn optional_indices(
    object: &JsonMap<String, JsonValue>,
    key: &str,
) -> Result<Vec<usize>, DshError> {
    let Some(value) = object.get(key) else {
        return Ok(Vec::new());
    };
    let Some(items) = value.as_array() else {
        return Err(corrupt(format!("\"{key}\" must be an array of indices")));
    };
    items
        .iter()
        .map(|item| {
            item.as_u64()
                .map(|index| index as usize)
                .ok_or_else(|| corrupt(format!("\"{key}\" must be an array of indices")))
        })
        .collect()
}
