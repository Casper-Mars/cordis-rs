//! 值类型（方案 §5.6）：日志与请求封装要用的消息 / 内容块 / 来源 / 工具声明 / 用量 /
//! 调用配置 / 请求头 / 流记录。P1-03 的 `llm` 模块 re-export 本模块（D-P1-01-03）。
//!
//! - 未知字段一律保留（`extra`）：session v4 的 JSON 往返无损（§5.9）；
//! - `AssistantStreamRecord` 的强类型定义在 `llm::assistant_stream`，这里 re-export 它（D-P1-03-05）；
//! - `CallConfig` 的比较只比 6 个字段（D-P1-01-12），未识别字段不参与比较；
//! - [`MessageId`] / [`ToolCallId`] 在这里定形（`session::types` re-export 它们）。

use std::fmt;

use serde::de::Error as DeError;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::{DshError, ErrorCode};

/// 无损 JSON 对象（未知字段保留用）。
pub type JsonObject = JsonMap<String, JsonValue>;

/// 流记录（compact record）的强类型：唯一一份定义在 `llm::assistant_stream`，这里是 re-export
/// （D-P1-03-05；带未知记录透传臂，日志不改一个字）。
pub use crate::llm::assistant_stream::AssistantStreamRecord;

macro_rules! message_id_newtype {
    ($(#[$meta:meta])* $name:ident, $what:literal) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(String);

        impl $name {
            /// 构造并校验：空串拒（`session.message_shape`）。
            pub fn new(value: impl Into<String>) -> Result<Self, DshError> {
                let value = value.into();
                if value.is_empty() {
                    return Err(DshError::new(
                        ErrorCode::MessageShape,
                        format!(concat!($what, " must not be empty")),
                    ));
                }
                Ok(Self(value))
            }

            /// 字符串视图。
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let raw = String::deserialize(deserializer)?;
                Self::new(raw).map_err(D::Error::custom)
            }
        }
    };
}

message_id_newtype!(
    /// 消息身份（§5.1：非空字符串；空串拒）。
    MessageId,
    "message id"
);

message_id_newtype!(
    /// 工具调用配对键（§5.1：非空字符串；空串拒）。
    ToolCallId,
    "tool call id"
);

/// 消息的 role（五种）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum MessageRole {
    /// `system`。
    System,
    /// `developer`。
    Developer,
    /// `user`。
    User,
    /// `assistant`。
    Assistant,
    /// `tool`。
    Tool,
}

impl MessageRole {
    /// 落盘字符串。
    pub const fn as_str(self) -> &'static str {
        match self {
            MessageRole::System => "system",
            MessageRole::Developer => "developer",
            MessageRole::User => "user",
            MessageRole::Assistant => "assistant",
            MessageRole::Tool => "tool",
        }
    }
}

impl fmt::Display for MessageRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `text` 内容块。
#[derive(Debug, Clone, PartialEq)]
pub struct TextBlock {
    /// 文本。
    pub text: String,
    /// 未知字段（原样保留）。
    pub extra: JsonObject,
}

/// `reasoning` 内容块。
#[derive(Debug, Clone, PartialEq)]
pub struct ReasoningBlock {
    /// 推理文本。
    pub text: String,
    /// 未知字段（原样保留）。
    pub extra: JsonObject,
}

/// `image` 内容块。
#[derive(Debug, Clone, PartialEq)]
pub struct ImageBlock {
    /// 附件引用（形状归 attachment 服务；本单元原样保留）。
    pub attachment: JsonValue,
    /// 是否已卸载为占位文本（只允许 `true`；本单元不判）。
    pub offloaded: Option<bool>,
    /// 未知字段（原样保留）。
    pub extra: JsonObject,
}

/// `file` 内容块。
#[derive(Debug, Clone, PartialEq)]
pub struct FileBlock {
    /// 附件引用（本单元原样保留）。
    pub attachment: JsonValue,
    /// 未知字段（原样保留）。
    pub extra: JsonObject,
}

/// `tool-call` 内容块：模型请求的一次工具调用。
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCallBlock {
    /// provider 给调用 id。
    pub id: ToolCallId,
    /// 工具名。
    pub name: String,
    /// 模型产出的原始 JSON 文本（不解析）。
    pub arguments: String,
    /// 未知字段（原样保留）。
    pub extra: JsonObject,
}

/// `tool-addition` 内容块：激活被引用请求头里声明的一个工具。
#[derive(Debug, Clone, PartialEq)]
pub struct ToolAdditionBlock {
    /// 被引用请求头里恰好一个工具的名字。
    pub tool_name: String,
    /// 未知字段（原样保留）。
    pub extra: JsonObject,
}

/// `tool-removal` 内容块：动态移除一个工具。
#[derive(Debug, Clone, PartialEq)]
pub struct ToolRemovalBlock {
    /// 工具名。
    pub tool_name: String,
    /// 未知字段（原样保留）。
    pub extra: JsonObject,
}

/// 内容块（§5.6）：7 个已知块 + 未知块透传（`other`，不参与语义校验）。
#[derive(Debug, Clone, PartialEq)]
pub enum ContentBlock {
    /// `text` 块。
    Text(TextBlock),
    /// `reasoning` 块。
    Reasoning(ReasoningBlock),
    /// `image` 块。
    Image(ImageBlock),
    /// `file` 块。
    File(FileBlock),
    /// `tool-call` 块。
    ToolCall(ToolCallBlock),
    /// `tool-addition` 块（developer 消息用）。
    ToolAddition(ToolAdditionBlock),
    /// `tool-removal` 块（developer 消息用）。
    ToolRemoval(ToolRemovalBlock),
    /// 未知块：原样保留，不参与语义校验。
    Other(JsonValue),
}

/// 拷贝对象里除 `consumed` 之外的字段（未知字段原样保留用）。
pub(crate) fn object_without(object: &JsonMap<String, JsonValue>, consumed: &[&str]) -> JsonObject {
    object
        .iter()
        .filter(|(key, _)| !consumed.contains(&key.as_str()))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

impl ContentBlock {
    /// 块的 `type` 标签（未知块取 JSON 里的 `type`，缺省为空串）。
    pub fn block_type(&self) -> &str {
        match self {
            ContentBlock::Text(_) => "text",
            ContentBlock::Reasoning(_) => "reasoning",
            ContentBlock::Image(_) => "image",
            ContentBlock::File(_) => "file",
            ContentBlock::ToolCall(_) => "tool-call",
            ContentBlock::ToolAddition(_) => "tool-addition",
            ContentBlock::ToolRemoval(_) => "tool-removal",
            ContentBlock::Other(value) => {
                value.get("type").and_then(JsonValue::as_str).unwrap_or("")
            }
        }
    }

    /// 落盘 JSON 形状。
    pub fn to_json(&self) -> JsonValue {
        let mut object = JsonMap::new();
        match self {
            ContentBlock::Text(block) => {
                object.insert("type".into(), JsonValue::String("text".into()));
                object.insert("text".into(), JsonValue::String(block.text.clone()));
                extend(&mut object, &block.extra);
            }
            ContentBlock::Reasoning(block) => {
                object.insert("type".into(), JsonValue::String("reasoning".into()));
                object.insert("text".into(), JsonValue::String(block.text.clone()));
                extend(&mut object, &block.extra);
            }
            ContentBlock::Image(block) => {
                object.insert("type".into(), JsonValue::String("image".into()));
                object.insert("attachment".into(), block.attachment.clone());
                if let Some(offloaded) = block.offloaded {
                    object.insert("offloaded".into(), JsonValue::Bool(offloaded));
                }
                extend(&mut object, &block.extra);
            }
            ContentBlock::File(block) => {
                object.insert("type".into(), JsonValue::String("file".into()));
                object.insert("attachment".into(), block.attachment.clone());
                extend(&mut object, &block.extra);
            }
            ContentBlock::ToolCall(block) => {
                object.insert("type".into(), JsonValue::String("tool-call".into()));
                object.insert("id".into(), JsonValue::String(block.id.to_string()));
                object.insert("name".into(), JsonValue::String(block.name.clone()));
                object.insert(
                    "arguments".into(),
                    JsonValue::String(block.arguments.clone()),
                );
                extend(&mut object, &block.extra);
            }
            ContentBlock::ToolAddition(block) => {
                object.insert("type".into(), JsonValue::String("tool-addition".into()));
                object.insert(
                    "toolName".into(),
                    JsonValue::String(block.tool_name.clone()),
                );
                extend(&mut object, &block.extra);
            }
            ContentBlock::ToolRemoval(block) => {
                object.insert("type".into(), JsonValue::String("tool-removal".into()));
                object.insert(
                    "toolName".into(),
                    JsonValue::String(block.tool_name.clone()),
                );
                extend(&mut object, &block.extra);
            }
            ContentBlock::Other(value) => return value.clone(),
        }
        JsonValue::Object(object)
    }

    /// 从 JSON 构造：已知块按 `type` 解析（形状不合的已知块退回 `Other` 原样保留），未知块进 `Other`。
    pub fn from_json(value: &JsonValue) -> Self {
        let Some(object) = value.as_object() else {
            return ContentBlock::Other(value.clone());
        };
        let text = || {
            object
                .get("text")
                .and_then(JsonValue::as_str)
                .map(str::to_owned)
        };
        match object.get("type").and_then(JsonValue::as_str) {
            Some("text") => match text() {
                Some(text) => ContentBlock::Text(TextBlock {
                    text,
                    extra: object_without(object, &["type", "text"]),
                }),
                None => ContentBlock::Other(value.clone()),
            },
            Some("reasoning") => match text() {
                Some(text) => ContentBlock::Reasoning(ReasoningBlock {
                    text,
                    extra: object_without(object, &["type", "text"]),
                }),
                None => ContentBlock::Other(value.clone()),
            },
            Some("image") => match object.get("attachment") {
                Some(attachment) => ContentBlock::Image(ImageBlock {
                    attachment: attachment.clone(),
                    offloaded: object.get("offloaded").and_then(JsonValue::as_bool),
                    extra: object_without(object, &["type", "attachment", "offloaded"]),
                }),
                None => ContentBlock::Other(value.clone()),
            },
            Some("file") => match object.get("attachment") {
                Some(attachment) => ContentBlock::File(FileBlock {
                    attachment: attachment.clone(),
                    extra: object_without(object, &["type", "attachment"]),
                }),
                None => ContentBlock::Other(value.clone()),
            },
            Some("tool-call") => {
                let id = object
                    .get("id")
                    .and_then(JsonValue::as_str)
                    .and_then(|raw| ToolCallId::new(raw).ok());
                let name = object
                    .get("name")
                    .and_then(JsonValue::as_str)
                    .map(str::to_owned);
                let arguments = object
                    .get("arguments")
                    .and_then(JsonValue::as_str)
                    .map(str::to_owned);
                match (id, name, arguments) {
                    (Some(id), Some(name), Some(arguments)) => {
                        ContentBlock::ToolCall(ToolCallBlock {
                            id,
                            name,
                            arguments,
                            extra: object_without(object, &["type", "id", "name", "arguments"]),
                        })
                    }
                    _ => ContentBlock::Other(value.clone()),
                }
            }
            Some("tool-addition") => match object.get("toolName").and_then(JsonValue::as_str) {
                Some(tool_name) => ContentBlock::ToolAddition(ToolAdditionBlock {
                    tool_name: tool_name.to_owned(),
                    extra: object_without(object, &["type", "toolName"]),
                }),
                None => ContentBlock::Other(value.clone()),
            },
            Some("tool-removal") => match object.get("toolName").and_then(JsonValue::as_str) {
                Some(tool_name) => ContentBlock::ToolRemoval(ToolRemovalBlock {
                    tool_name: tool_name.to_owned(),
                    extra: object_without(object, &["type", "toolName"]),
                }),
                None => ContentBlock::Other(value.clone()),
            },
            _ => ContentBlock::Other(value.clone()),
        }
    }
}

impl Serialize for ContentBlock {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_json().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ContentBlock {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = JsonValue::deserialize(deserializer)?;
        Ok(ContentBlock::from_json(&value))
    }
}

/// 把 `extra` 里的未知字段并进对象（已存在的已知键不覆盖：`extra` 只装未知字段）。
fn extend(object: &mut JsonMap<String, JsonValue>, extra: &JsonObject) {
    for (key, value) in extra {
        object.entry(key.clone()).or_insert_with(|| value.clone());
    }
}

/// 消息来源（`source`）：`kind` + 其余字段。
///
/// `kind` 是开放式字符串（merge-extensible）：`system-prompt` / `model` / `tool` 是本单元**用到**的三类，
/// `user` 与 `developer` 只要求 `kind` 是非空字符串（core 不限定 kind，§5.6）；其余字段原样保留。
#[derive(Debug, Clone, PartialEq)]
pub struct MessageSource {
    kind: String,
    fields: JsonObject,
}

impl MessageSource {
    /// 由 `kind` 与其余字段构造（`kind` 必须非空）。
    pub fn new(kind: impl Into<String>, fields: JsonObject) -> Result<Self, DshError> {
        let kind = kind.into();
        if kind.is_empty() {
            return Err(DshError::new(
                ErrorCode::MessageShape,
                "message source kind must be a non-empty string",
            ));
        }
        Ok(MessageSource { kind, fields })
    }

    /// 只有 `kind` 的最小来源（`{"kind": "user"}`）。
    pub fn of_kind(kind: impl Into<String>) -> Result<Self, DshError> {
        Self::new(kind, JsonObject::new())
    }

    /// `kind` 字符串。
    pub fn kind(&self) -> &str {
        &self.kind
    }

    /// `kind` 之外的字段（原样保留）。
    pub fn fields(&self) -> &JsonObject {
        &self.fields
    }

    /// 读一个 `kind` 之外的字段。
    pub fn get(&self, key: &str) -> Option<&JsonValue> {
        self.fields.get(key)
    }

    /// `provider`（`model` 来源用；必须是字符串）。
    pub fn provider(&self) -> Option<&str> {
        self.fields.get("provider").and_then(JsonValue::as_str)
    }

    /// `model`（`model` 来源用；必须是字符串）。
    pub fn model(&self) -> Option<&str> {
        self.fields.get("model").and_then(JsonValue::as_str)
    }

    /// `callId`（`tool` 来源用；必须是字符串）。
    pub fn call_id(&self) -> Option<&str> {
        self.fields.get("callId").and_then(JsonValue::as_str)
    }

    /// 落盘 JSON 形状（`kind` 在首位，其余字段按名字序）。
    pub fn to_json(&self) -> JsonValue {
        let mut object = JsonMap::new();
        object.insert("kind".into(), JsonValue::String(self.kind.clone()));
        extend(&mut object, &self.fields);
        JsonValue::Object(object)
    }

    /// 从 JSON 构造（必须是有非空字符串 `kind` 的对象）。
    pub fn from_json(value: &JsonValue) -> Result<Self, DshError> {
        let Some(object) = value.as_object() else {
            return Err(DshError::new(
                ErrorCode::MessageShape,
                format!("message source must be a JSON object, got {value}"),
            ));
        };
        let Some(kind) = object.get("kind").and_then(JsonValue::as_str) else {
            return Err(DshError::new(
                ErrorCode::MessageShape,
                format!("message source must have a string \"kind\", got {value}"),
            ));
        };
        Self::new(kind, object_without(object, &["kind"]))
    }
}

impl Serialize for MessageSource {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_json().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for MessageSource {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = JsonValue::deserialize(deserializer)?;
        Self::from_json(&value).map_err(D::Error::custom)
    }
}

/// 消息（§5.6）：`{ id, role, content, source } + toolCallId? + isError?`。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    /// 消息身份。
    pub id: MessageId,
    /// role（与事件类型一一对应；由校验器判）。
    pub role: MessageRole,
    /// 内容块（顺序即模型看到的顺序）。
    pub content: Vec<ContentBlock>,
    /// 来源。
    pub source: MessageSource,
    /// 工具结果消息回答的调用 id（`role = tool` 必有；必须等于 `source.callId`）。
    #[serde(
        rename = "toolCallId",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub tool_call_id: Option<ToolCallId>,
    /// 工具调用是否失败（`role = tool` 可选）。
    #[serde(rename = "isError", default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    /// 未知字段（原样保留）。
    #[serde(flatten)]
    pub extra: JsonObject,
}

impl Message {
    /// 内容块是否为空（空内容的 system / developer / assistant 节点不出模型消息）。
    pub fn content_is_empty(&self) -> bool {
        self.content.is_empty()
    }
}

/// `UserMessage`：形状即 [`Message`]（`role = user` 由校验器按事件类型判）。
pub type UserMessage = Message;
/// `DeveloperMessage`：形状即 [`Message`]（`role` 固定为 `developer`，`content` 常用 `tool-addition` / `tool-removal` 块）。
pub type DeveloperMessage = Message;
/// `SystemMessage`：形状即 [`Message`]（`role = system`，`source.kind = system-prompt`）。
pub type SystemMessage = Message;
/// `AssistantMessage`：形状即 [`Message`]（`role = assistant`，`source.kind = model` + provider / model）。
pub type AssistantMessage = Message;
/// `ToolResultMessage`：形状即 [`Message`]（`role = tool`，带 `toolCallId` 与 `isError?`）。
pub type ToolResultMessage = Message;

/// 工具声明（§5.6 / `ToolSchema`）。
///
/// `description` / `parameters` 在类型上可缺：**引用它的 developer tool-addition 处**才判完整性
/// （§6.7 `session.developer_header`，与 TS 的校验点一致：`assertDeveloperHeader` 才看这两项）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolSchema {
    /// `deferLoading`：只允许 `true`（由 developer 引用处判）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defer_loading: Option<bool>,
    /// 工具名（引用时按名字匹配定义）。
    pub name: String,
    /// 描述（引用时必须是非空字符串）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// JSON Schema 对象（引用时必须是对象）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameters: Option<JsonValue>,
    /// 未知字段（原样保留）。
    #[serde(flatten)]
    pub extra: JsonObject,
}

/// 一次模型调用的 token 计数（`TokenUsage`；计数互不重叠）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    /// 未命中缓存的输入 token。
    pub input_tokens: u64,
    /// 输出 token。
    pub output_tokens: u64,
    /// 整次调用合计（拿不到就不写）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
    /// 缓存读 token。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    /// 缓存写 token。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u64>,
    /// 推理 token。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
    /// 未知字段（原样保留）。
    #[serde(flatten)]
    pub extra: JsonObject,
}

/// 调用的路由与采样配置（`CallConfig`）：比较只比 6 个字段（D-P1-01-12），未知字段原样保留。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallConfig {
    /// provider 路由键。
    pub provider: String,
    /// provider 侧模型 id。
    pub model: String,
    /// 推理档位。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// 温度（数值原样保留：整数与浮点不互相规范化）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<JsonValue>,
    /// 输出上限（数值原样保留）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<JsonValue>,
    /// 停止序列（逐元素比较）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<Vec<String>>,
    /// 未知字段（原样保留、不参与比较）。
    #[serde(flatten)]
    pub extra: JsonObject,
}

impl CallConfig {
    /// `callConfigEquals`：provider / model / reasoningEffort / temperature / maxTokens 逐一相等，
    /// `stop` 逐元素相等（两边都有或都没有）；未知字段不参与比较。
    pub fn equals(&self, other: &CallConfig) -> bool {
        self.provider == other.provider
            && self.model == other.model
            && self.reasoning_effort == other.reasoning_effort
            && self.temperature == other.temperature
            && self.max_tokens == other.max_tokens
            && self.stop == other.stop
    }
}

/// 适配器补齐的默认值标记（`LlmCallConfigAdapterDefaults`）：只允许 `reasoningEffort` / `maxTokens` 两个键且值为 `true`。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AdapterDefaults {
    /// `reasoningEffort` 由适配器补齐。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<bool>,
    /// `maxTokens` 由适配器补齐。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<bool>,
    /// 未知字段（原样保留；校验器会拒）。
    #[serde(flatten)]
    pub extra: JsonObject,
}

impl AdapterDefaults {
    /// 是否一个标记都没有（空对象 = 非规范，`request/header` 要求整字段省略）。
    pub fn is_empty(&self) -> bool {
        self.reasoning_effort.is_none() && self.max_tokens.is_none() && self.extra.is_empty()
    }

    /// 是否有 `true` 标记。
    pub fn any_true(&self) -> bool {
        self.reasoning_effort == Some(true) || self.max_tokens == Some(true)
    }
}

/// 请求头（`EpochHeader`）：`{ config, adapterDefaults?, tools? }`；`system` 字段禁止出现（校验器拒）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EpochHeader {
    /// 调用配置。
    pub config: CallConfig,
    /// 适配器补齐的默认值标记（空对象必须整字段省略）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_defaults: Option<AdapterDefaults>,
    /// 组装好的工具声明（无工具请求整字段省略；空数组非规范）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<ToolSchema>>,
    /// 未知字段（原样保留）。
    #[serde(flatten)]
    pub extra: JsonObject,
}

impl EpochHeader {
    /// 规范化快照（附录 C.3）：`adapterDefaults` 只保留为 `true` 的字段；`tools` 为空整字段省略；
    /// 只留 `{ config, adapterDefaults?, tools? }`（header 级的未知字段不进快照）。
    pub fn canonical(&self) -> EpochHeader {
        let mut adapter = AdapterDefaults::default();
        if let Some(defaults) = &self.adapter_defaults {
            if defaults.reasoning_effort == Some(true) {
                adapter.reasoning_effort = Some(true);
            }
            if defaults.max_tokens == Some(true) {
                adapter.max_tokens = Some(true);
            }
        }
        let adapter_defaults = if adapter.is_empty() {
            None
        } else {
            Some(adapter)
        };
        let tools = self
            .tools
            .as_ref()
            .filter(|tools| !tools.is_empty())
            .cloned();
        EpochHeader {
            config: self.config.clone(),
            adapter_defaults,
            tools,
            extra: JsonObject::new(),
        }
    }

    /// `header_equals`（附录 C.3）：`config` 按 `call_config_equals`；`adapterDefaults` 的两个标记逐项相等；
    /// `tools` 逐项按 JSON 文本相等且顺序敏感。
    pub fn equals(&self, other: &EpochHeader) -> bool {
        if !self.config.equals(&other.config) {
            return false;
        }
        let marker = |defaults: &Option<AdapterDefaults>,
                      pick: fn(&AdapterDefaults) -> Option<bool>| {
            defaults.as_ref().and_then(pick) == Some(true)
        };
        if marker(&self.adapter_defaults, |d| d.reasoning_effort)
            != marker(&other.adapter_defaults, |d| d.reasoning_effort)
            || marker(&self.adapter_defaults, |d| d.max_tokens)
                != marker(&other.adapter_defaults, |d| d.max_tokens)
        {
            return false;
        }
        let left = self.tools.as_deref().unwrap_or(&[]);
        let right = other.tools.as_deref().unwrap_or(&[]);
        left.len() == right.len()
            && left
                .iter()
                .zip(right)
                .all(|(a, b)| tool_to_json(a) == tool_to_json(b))
    }
}

fn tool_to_json(tool: &ToolSchema) -> JsonValue {
    serde_json::to_value(tool).unwrap_or(JsonValue::Null)
}
