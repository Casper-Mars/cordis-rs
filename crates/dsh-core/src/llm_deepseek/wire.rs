//! Messages API 的 wire 形状（P1-03 方案 §6.3；上游 `wire-types.ts` 的协议子集）。
//!
//! 只放「发出去的 JSON 长什么样」：请求体、消息、内容块与工具声明。字段名逐字照上游（snake_case
//! 的 wire 键：`max_tokens` / `input_schema` / `tool_use_id` / `is_error` / `tool_addition` …），
//! 可缺的键在来源没给时不出现（`skip` 语义，与 TS 的 `JSON.stringify` 丢掉 `undefined` 同义）。
//!
//! 不含图片 / 文件 / Files 的 wire 形状：本期不做（D-P1-03-12）。

use serde_json::{Map as JsonMap, Value as JsonValue};

/// 一条 wire 消息的 role（Messages 只认这三种）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireRole {
    /// `user`（`tool` 历史合并进 user 的 `tool_result` 块）。
    User,
    /// `assistant`。
    Assistant,
    /// `system`（developer 的系统更新与 `systemPromptUpdate = in-history` 的更新都落成它）。
    System,
}

impl WireRole {
    /// 落盘字符串。
    pub const fn as_str(self) -> &'static str {
        match self {
            WireRole::User => "user",
            WireRole::Assistant => "assistant",
            WireRole::System => "system",
        }
    }
}

/// 一个 wire 内容块（tools 的 `defer_loading` 与 tool 变更块都在这里）。
///
/// 变体与上游 `WireBlock` 一一对应；`to_json` 手写，键集逐字锁定（`tool_reference` 嵌套是上游原样）。
#[derive(Debug, Clone, PartialEq)]
pub enum WireBlock {
    /// `{"type":"text","text":…}`。
    Text {
        /// 文本（调用方保证非空：空的文本块在上游就不发）。
        text: String,
    },
    /// `{"type":"thinking","thinking":…,"signature"?:…}`。
    Thinking {
        /// 推理文本。
        thinking: String,
        /// 原生 replay 的签名（来源给了才出现；只在 reasoning 块上合法）。
        signature: Option<String>,
    },
    /// `{"type":"tool_use","id":…,"name":…,"input":{…}}`。
    ToolUse {
        /// 调用 id。
        id: String,
        /// 工具名。
        name: String,
        /// 参数对象（不是对象的历史参数一律退成空对象，不修模型输出）。
        input: JsonValue,
    },
    /// `{"type":"tool_result","tool_use_id":…,"content":[…],"is_error"?:…}`。
    ToolResult {
        /// 回答的调用 id。
        tool_use_id: String,
        /// 结果内容（本期只有 text 块）。
        content: Vec<WireBlock>,
        /// 调用是否失败（来源给了才出现）。
        is_error: Option<bool>,
    },
    /// `{"type":"tool_addition","tool":{"type":"tool_reference","name":…}}`。
    ToolAddition {
        /// 被激活的已声明工具的名字。
        name: String,
    },
    /// `{"type":"tool_removal","tool":{"type":"tool_reference","name":…}}`。
    ToolRemoval {
        /// 被移除的已声明工具的名字。
        name: String,
    },
}

impl WireBlock {
    /// 块的 `type` 标签（引用工具声明的那个名字，不用于 wire 之外的地方）。
    pub fn block_type(&self) -> &'static str {
        match self {
            WireBlock::Text { .. } => "text",
            WireBlock::Thinking { .. } => "thinking",
            WireBlock::ToolUse { .. } => "tool_use",
            WireBlock::ToolResult { .. } => "tool_result",
            WireBlock::ToolAddition { .. } => "tool_addition",
            WireBlock::ToolRemoval { .. } => "tool_removal",
        }
    }

    /// 是否是 tool 变更块（决定要不要带 `anthropic-beta` 的 tool-changes 头）。
    pub fn is_tool_change(&self) -> bool {
        matches!(
            self,
            WireBlock::ToolAddition { .. } | WireBlock::ToolRemoval { .. }
        )
    }

    /// 落盘 JSON 形状。
    pub fn to_json(&self) -> JsonValue {
        let mut object = JsonMap::new();
        match self {
            WireBlock::Text { text } => {
                object.insert("type".into(), JsonValue::String("text".into()));
                object.insert("text".into(), JsonValue::String(text.clone()));
            }
            WireBlock::Thinking {
                thinking,
                signature,
            } => {
                object.insert("type".into(), JsonValue::String("thinking".into()));
                object.insert("thinking".into(), JsonValue::String(thinking.clone()));
                if let Some(signature) = signature {
                    object.insert("signature".into(), JsonValue::String(signature.clone()));
                }
            }
            WireBlock::ToolUse { id, name, input } => {
                object.insert("type".into(), JsonValue::String("tool_use".into()));
                object.insert("id".into(), JsonValue::String(id.clone()));
                object.insert("name".into(), JsonValue::String(name.clone()));
                object.insert("input".into(), input.clone());
            }
            WireBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => {
                object.insert("type".into(), JsonValue::String("tool_result".into()));
                object.insert("tool_use_id".into(), JsonValue::String(tool_use_id.clone()));
                object.insert(
                    "content".into(),
                    JsonValue::Array(content.iter().map(WireBlock::to_json).collect()),
                );
                if let Some(is_error) = is_error {
                    object.insert("is_error".into(), JsonValue::Bool(*is_error));
                }
            }
            WireBlock::ToolAddition { name } => {
                object.insert("type".into(), JsonValue::String("tool_addition".into()));
                object.insert("tool".into(), tool_reference(name));
            }
            WireBlock::ToolRemoval { name } => {
                object.insert("type".into(), JsonValue::String("tool_removal".into()));
                object.insert("tool".into(), tool_reference(name));
            }
        }
        JsonValue::Object(object)
    }
}

fn tool_reference(name: &str) -> JsonValue {
    let mut reference = JsonMap::new();
    reference.insert("type".into(), JsonValue::String("tool_reference".into()));
    reference.insert("name".into(), JsonValue::String(name.to_string()));
    JsonValue::Object(reference)
}

/// 一条 wire 消息：`{"role":…,"content":[…]}`。
#[derive(Debug, Clone, PartialEq)]
pub struct WireMessage {
    /// 消息角色。
    pub role: WireRole,
    /// 内容块（顺序即模型看到的顺序）。
    pub content: Vec<WireBlock>,
}

impl WireMessage {
    /// 落盘 JSON 形状。
    pub fn to_json(&self) -> JsonValue {
        let mut object = JsonMap::new();
        object.insert(
            "role".into(),
            JsonValue::String(self.role.as_str().to_string()),
        );
        object.insert(
            "content".into(),
            JsonValue::Array(self.content.iter().map(WireBlock::to_json).collect()),
        );
        JsonValue::Object(object)
    }
}

/// 一条 wire 工具声明：`{name, description?, input_schema?, defer_loading?}`。
#[derive(Debug, Clone, PartialEq)]
pub struct WireTool {
    /// 工具名。
    pub name: String,
    /// 描述（来源没给就不出现）。
    pub description: Option<String>,
    /// JSON Schema（来源没给就不出现）。
    pub input_schema: Option<JsonValue>,
    /// `defer_loading: true`（只允许 `true`；其余不出现）。
    pub defer_loading: Option<bool>,
}

impl WireTool {
    /// 落盘 JSON 形状。
    pub fn to_json(&self) -> JsonValue {
        let mut object = JsonMap::new();
        object.insert("name".into(), JsonValue::String(self.name.clone()));
        if let Some(description) = &self.description {
            object.insert("description".into(), JsonValue::String(description.clone()));
        }
        if let Some(input_schema) = &self.input_schema {
            object.insert("input_schema".into(), input_schema.clone());
        }
        if self.defer_loading == Some(true) {
            object.insert("defer_loading".into(), JsonValue::Bool(true));
        }
        JsonValue::Object(object)
    }
}

/// `thinking` 字段：`{"type":"enabled"|"disabled"}`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WireThinking {
    /// `true` = `disabled`。
    pub disabled: bool,
}

impl WireThinking {
    /// 落盘 JSON 形状。
    pub fn to_json(&self) -> JsonValue {
        let mut object = JsonMap::new();
        object.insert(
            "type".into(),
            JsonValue::String(if self.disabled { "disabled" } else { "enabled" }.into()),
        );
        JsonValue::Object(object)
    }
}

/// `output_config` 字段：`{"effort":"low"|"high"|"max"}`（`off` 时不带这个键）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireOutputConfig {
    /// 推理档位（`low` / `high` / `max`）。
    pub effort: String,
}

impl WireOutputConfig {
    /// 落盘 JSON 形状。
    pub fn to_json(&self) -> JsonValue {
        let mut object = JsonMap::new();
        object.insert("effort".into(), JsonValue::String(self.effort.clone()));
        JsonValue::Object(object)
    }
}

/// Messages 请求体（`serialize` 的产出）。
///
/// 字段集照上游 `WireRequest`：`model` / `stream` / `messages` / `max_tokens` / `thinking` /
/// `output_config?` / `system?` / `temperature?` / `stop_sequences?` / `tools?`。
#[derive(Debug, Clone, PartialEq)]
pub struct WireRequest {
    /// 模型 id。
    pub model: String,
    /// 消息（已合并相邻同 role、已排好 tool_result 顺序）。
    pub messages: Vec<WireMessage>,
    /// 输出上限（请求值 ?? 目录里的该模型值 ?? 连接的缺省）。
    pub max_tokens: u64,
    /// `thinking`（`off` 档位时为 `disabled`）。
    pub thinking: WireThinking,
    /// `output_config`（`off` 档位不带）。
    pub output_config: Option<WireOutputConfig>,
    /// `system`（空串或空集就不带这个键）。
    pub system: Option<String>,
    /// `temperature`（来源给了才带）。
    pub temperature: Option<f64>,
    /// `stop_sequences`（来源给了才带）。
    pub stop_sequences: Option<Vec<String>>,
    /// `tools`（来源给了才带；给了空表就带空数组）。
    pub tools: Option<Vec<WireTool>>,
}

impl WireRequest {
    /// 落盘 JSON 形状（`stream` 恒 `true`）。
    pub fn to_json(&self) -> JsonValue {
        let mut object = JsonMap::new();
        object.insert("model".into(), JsonValue::String(self.model.clone()));
        object.insert("stream".into(), JsonValue::Bool(true));
        object.insert(
            "messages".into(),
            JsonValue::Array(self.messages.iter().map(WireMessage::to_json).collect()),
        );
        object.insert("max_tokens".into(), JsonValue::from(self.max_tokens));
        object.insert("thinking".into(), self.thinking.to_json());
        if let Some(output_config) = &self.output_config {
            object.insert("output_config".into(), output_config.to_json());
        }
        if let Some(system) = &self.system {
            object.insert("system".into(), JsonValue::String(system.clone()));
        }
        if let Some(temperature) = self.temperature {
            object.insert("temperature".into(), JsonValue::from(temperature));
        }
        if let Some(stop_sequences) = &self.stop_sequences {
            object.insert(
                "stop_sequences".into(),
                JsonValue::Array(
                    stop_sequences
                        .iter()
                        .map(|item| JsonValue::String(item.clone()))
                        .collect(),
                ),
            );
        }
        if let Some(tools) = &self.tools {
            object.insert(
                "tools".into(),
                JsonValue::Array(tools.iter().map(WireTool::to_json).collect()),
            );
        }
        JsonValue::Object(object)
    }

    /// 消息里有没有 tool 变更块（决定要不要带 `anthropic-beta` 的 tool-changes 头）。
    pub fn has_tool_changes(&self) -> bool {
        self.messages
            .iter()
            .any(|message| message.content.iter().any(WireBlock::is_tool_change))
    }
}
