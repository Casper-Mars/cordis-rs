//! 流式词汇（P1-03 方案 §5.1）：7 种 chunk、finish reason 与 replay 信封。
//!
//! 只认 chunk 的 wire 形状，不认任何服务商协议：标签（`block-start` / `text-delta` / …）与字段名
//! 逐字对齐上游 `types.ts` 的 `StreamChunk` / `FinishReasonMap`。未知 chunk `type` 与未知 finish
//! `kind` 在词汇层拒（`MALFORMED_RESPONSE`）。

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value as JsonValue;

use super::failure::{LlmError, LlmFailure, LlmFailureCode};
use crate::values::{ContentBlock, TokenUsage};

/// 内容块的 `type` 标签词表（`block-start` 的 `blockType`）。
///
/// 7 个已知块 + 未知标签透传（`Other`）：未知块类型在装配层按「未被 `block-end` 闭合就报错」处理，
/// 词汇层不替它判死。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ContentBlockType {
    /// `text`。
    Text,
    /// `reasoning`。
    Reasoning,
    /// `image`。
    Image,
    /// `file`。
    File,
    /// `tool-call`。
    ToolCall,
    /// `tool-addition`。
    ToolAddition,
    /// `tool-removal`。
    ToolRemoval,
    /// 未知块标签（原样保留）。
    Other(String),
}

impl ContentBlockType {
    /// 标签字符串（已知块取 kebab-case 名，未知块取原值）。
    pub fn as_str(&self) -> &str {
        match self {
            ContentBlockType::Text => "text",
            ContentBlockType::Reasoning => "reasoning",
            ContentBlockType::Image => "image",
            ContentBlockType::File => "file",
            ContentBlockType::ToolCall => "tool-call",
            ContentBlockType::ToolAddition => "tool-addition",
            ContentBlockType::ToolRemoval => "tool-removal",
            ContentBlockType::Other(raw) => raw,
        }
    }
}

impl From<&str> for ContentBlockType {
    fn from(raw: &str) -> Self {
        match raw {
            "text" => ContentBlockType::Text,
            "reasoning" => ContentBlockType::Reasoning,
            "image" => ContentBlockType::Image,
            "file" => ContentBlockType::File,
            "tool-call" => ContentBlockType::ToolCall,
            "tool-addition" => ContentBlockType::ToolAddition,
            "tool-removal" => ContentBlockType::ToolRemoval,
            other => ContentBlockType::Other(other.to_string()),
        }
    }
}

impl From<String> for ContentBlockType {
    fn from(raw: String) -> Self {
        ContentBlockType::from(raw.as_str())
    }
}

impl fmt::Display for ContentBlockType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for ContentBlockType {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ContentBlockType {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Ok(ContentBlockType::from(raw))
    }
}

/// replay 信封（§5.1）：`response` 与可选的 `blocks`（逐块对齐的适配器私有元数据）。
///
/// 两半对 harness 都不透明；唯一共享契约是「`blocks` 与发出的块逐块对齐，块数不符就整封丢弃」。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayEnvelope {
    /// 响应级适配器私有元数据（原样 JSON）。
    pub response: JsonValue,
    /// 逐块对齐的适配器私有元数据（块数不符时整封丢弃）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocks: Option<Vec<JsonValue>>,
}

/// 模型响应为什么停止（§5.1；`kind` 判别，kebab-case 标签）。
///
/// 可扩展联合在 wire 上是开放的，Rust 侧照「未知值一律拒」：未知 `kind` 反序列化失败
/// （由消费方映射成 `MALFORMED_RESPONSE`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum FinishReason {
    /// `stop`：正常结束。
    Stop,
    /// `tool-calls`：模型请求了工具调用。
    ToolCalls,
    /// `max-tokens`：输出被长度上限截断（可选带 `maxTokens`）。
    MaxTokens {
        /// 触发截断的 `maxTokens`（来源给了才出现）。
        #[serde(rename = "maxTokens", default, skip_serializing_if = "Option::is_none")]
        max_tokens: Option<u64>,
    },
    /// `aborted`：调用方取消（带失败事实）。
    Aborted {
        /// 取消的失败事实。
        failure: LlmFailure,
    },
    /// `error`：失败（带失败事实）。
    Error {
        /// 失败的失败事实。
        failure: LlmFailure,
    },
}

impl FinishReason {
    /// `kind` 标签字符串。
    pub fn kind_str(&self) -> &'static str {
        match self {
            FinishReason::Stop => "stop",
            FinishReason::ToolCalls => "tool-calls",
            FinishReason::MaxTokens { .. } => "max-tokens",
            FinishReason::Aborted { .. } => "aborted",
            FinishReason::Error { .. } => "error",
        }
    }

    /// 从 JSON 解码（未知 `kind` ⇒ `MALFORMED_RESPONSE`）。
    pub fn from_json(value: &JsonValue) -> Result<Self, LlmError> {
        serde_json::from_value(value.clone()).map_err(|err| {
            LlmError::new(LlmFailure::new(
                format!("finish reason is not a valid finish reason: {err}"),
                LlmFailureCode::MalformedResponse,
            ))
        })
    }

    /// 落盘 JSON 形状。
    pub fn to_json(&self) -> JsonValue {
        serde_json::to_value(self).unwrap_or(JsonValue::Null)
    }
}

/// 适配器吐出的原始流式词汇（7 个成员；`type` 判别，kebab-case 标签）。
///
/// 字段名与上游 `StreamChunk` 逐字对齐（`blockType` / `argumentsDelta` / `replayState` /
/// `requestId` / `traceId`）。块按 `index` 关联；`usage` 在 `finish` 之前；`finish` 是终态。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum StreamChunk {
    /// `block-start`：一个内容块开始（按 `index` 关联后续 delta）。
    #[serde(rename = "block-start")]
    BlockStart {
        /// 块序号（首次出现的顺序）。
        index: u32,
        /// 块类型标签。
        #[serde(rename = "blockType")]
        block_type: ContentBlockType,
    },
    /// `text-delta`：文本增量。
    #[serde(rename = "text-delta")]
    TextDelta {
        /// 块序号。
        index: u32,
        /// 增量文本。
        text: String,
    },
    /// `reasoning-delta`：推理增量。
    #[serde(rename = "reasoning-delta")]
    ReasoningDelta {
        /// 块序号。
        index: u32,
        /// 增量文本。
        text: String,
    },
    /// `tool-call-delta`：工具调用参数增量。
    #[serde(rename = "tool-call-delta")]
    ToolCallDelta {
        /// 块序号。
        index: u32,
        /// provider 给的调用 id。
        id: crate::values::ToolCallId,
        /// 工具名（第一次出现时带）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// 参数 JSON 的原始增量文本。
        #[serde(rename = "argumentsDelta")]
        arguments_delta: String,
    },
    /// `block-end`：一个内容块闭合，带已装配的块。
    #[serde(rename = "block-end")]
    BlockEnd {
        /// 块序号。
        index: u32,
        /// 闭合的内容块。
        block: ContentBlock,
    },
    /// `usage`：一次计量的 token 计数（在 `finish` 之前）。
    #[serde(rename = "usage")]
    Usage {
        /// token 计数。
        usage: TokenUsage,
    },
    /// `finish`：终态（任何一条成功或失败的流恰好一次）。
    #[serde(rename = "finish")]
    Finish {
        /// 停止原因。
        reason: FinishReason,
        /// replay 信封（成功响应才带）。
        #[serde(
            rename = "replayState",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        replay_state: Option<ReplayEnvelope>,
        /// provider 给的 request id（来源给了才出现）。
        #[serde(rename = "requestId", default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        /// provider 给的 trace id（来源给了才出现）。
        #[serde(rename = "traceId", default, skip_serializing_if = "Option::is_none")]
        trace_id: Option<String>,
    },
}

impl StreamChunk {
    /// 是否是终态 `finish`。
    pub fn is_finish(&self) -> bool {
        matches!(self, StreamChunk::Finish { .. })
    }

    /// 从 JSON 解码（未知 `type` ⇒ `MALFORMED_RESPONSE`）。
    pub fn from_json(value: &JsonValue) -> Result<Self, LlmError> {
        serde_json::from_value(value.clone()).map_err(|err| {
            LlmError::new(LlmFailure::new(
                format!("stream chunk is not a valid stream chunk: {err}"),
                LlmFailureCode::MalformedResponse,
            ))
        })
    }

    /// 落盘 JSON 形状。
    pub fn to_json(&self) -> JsonValue {
        serde_json::to_value(self).unwrap_or(JsonValue::Null)
    }
}
