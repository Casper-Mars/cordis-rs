//! replay 信封（P1-03 方案 §5.4 / §6.3；上游 `replay.ts`）：`deepseek-messages` v1 + 按块对齐的元数据。
//!
//! 持久 harness 块自己拥有全部响应文本；信封里只留「原生 thinking 的签名」这类**逐块对齐**的元数据。
//! 规则：
//!
//! - 信封形状 `{ response: { kind: "deepseek-messages", version: 1, model }, blocks: [{ type, signature? }] }`，
//!   块顺序 = 发出的块顺序；
//! - 读回时逐项校验（`kind` / `version` / `model` 与 `source.model` 一致 / `blocks` 长度等于
//!   `content` 长度 / 每项类型与对应块一致 / `signature` 只在 reasoning 上）：**不可用就降级** ——
//!   调一次降级回调、返回「无 replay」，历史照发；
//! - 跨模型签名不移植：`response.model != model` 时**不报错**、返回「无 replay」；
//! - 不出现 `signature` 的 reasoning 块照样有 replay 条目（`{ type: "reasoning" }`）。

use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::llm::chunk::ReplayEnvelope;
use crate::llm::{LlmError, LlmFailure, LlmFailureCode};
use crate::values::Message;

/// 信封里的 `response.kind`。
pub const REPLAY_KIND: &str = "deepseek-messages";

/// 信封里的 `response.version`。
pub const REPLAY_VERSION: u64 = 1;

/// 一个按块对齐的 replay 条目（上游 `ReplayBlock`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayBlock {
    /// 块类型（`text` / `reasoning` / `tool-call`，与对应 harness 块的 `type` 逐字相同）。
    pub block_type: String,
    /// 原生签名（只在 reasoning 上合法；来源给了才出现）。
    pub signature: Option<String>,
}

impl ReplayBlock {
    /// 造一个不带签名的条目。
    pub fn new(block_type: impl Into<String>) -> Self {
        ReplayBlock {
            block_type: block_type.into(),
            signature: None,
        }
    }

    /// 落盘 JSON 形状（`signature` 为空就不出现）。
    pub fn to_json(&self) -> JsonValue {
        let mut object = JsonMap::new();
        object.insert("type".into(), JsonValue::String(self.block_type.clone()));
        if let Some(signature) = &self.signature {
            object.insert("signature".into(), JsonValue::String(signature.clone()));
        }
        JsonValue::Object(object)
    }
}
fn malformed(message: impl Into<String>, code: LlmFailureCode) -> LlmError {
    LlmError::new(LlmFailure::new(message, code))
}

/// 读一个 JSON 对象（上游 `object`）：不是对象就按 `code` 拒（缺省 `MALFORMED_RESPONSE`）。
///
/// 供协议层与持久数据的读回共用（provider 的 JSON 与历史里的 replay 都从这里过一遍）。
///
/// # Errors
///
/// `code`：值不是 JSON 对象（消息 `DeepSeek Messages expected a JSON object`）。
pub fn object(
    value: &JsonValue,
    code: LlmFailureCode,
) -> Result<&JsonMap<String, JsonValue>, LlmError> {
    match value.as_object() {
        Some(object) => Ok(object),
        None => Err(malformed("DeepSeek Messages expected a JSON object", code)),
    }
}

/// 造一份 replay 信封（上游 `replayState`）：不复制助手文本，只带版本与被请求的模型身份。
///
/// `model` 是**请求**的模型 id（不是响应报回来的那个）。
pub fn replay_state(model: &str, blocks: &[ReplayBlock]) -> ReplayEnvelope {
    let mut response = JsonMap::new();
    response.insert("kind".into(), JsonValue::String(REPLAY_KIND.to_string()));
    response.insert("version".into(), JsonValue::from(REPLAY_VERSION));
    response.insert("model".into(), JsonValue::String(model.to_string()));
    ReplayEnvelope {
        response: JsonValue::Object(response),
        blocks: Some(blocks.iter().map(ReplayBlock::to_json).collect()),
    }
}

fn replay_fail(detail: impl AsRef<str>) -> LlmError {
    malformed(
        format!("DeepSeek Messages replay: {}", detail.as_ref()),
        LlmFailureCode::InvalidReplayState,
    )
}
/// 校验历史消息上的 replay 信封（上游 `validateReplay`）。
///
/// 返回 `Ok(Some(blocks))` = 可用且属于当前模型；`Ok(None)` = 没有信封，或信封属于**别的模型**
/// （跨模型丢弃、不报错）；`Err` = 不可用（`INVALID_REPLAY_STATE`，由 `read_replay` 降级）。
fn validate_replay(message: &Message, model: &str) -> Result<Option<Vec<ReplayBlock>>, LlmError> {
    if message.source.kind() != "model" {
        return Ok(None);
    }
    let Some(replay) = message.source.get("replayState") else {
        return Ok(None);
    };
    let envelope = object(replay, LlmFailureCode::InvalidReplayState)?;
    let response = match envelope.get("response") {
        Some(value) => object(value, LlmFailureCode::InvalidReplayState)?,
        None => return Err(replay_fail("unsupported kind or version")),
    };
    let kind = response.get("kind").and_then(JsonValue::as_str);
    let version = response.get("version").and_then(JsonValue::as_u64);
    if kind != Some(REPLAY_KIND) || version != Some(REPLAY_VERSION) {
        return Err(replay_fail("unsupported kind or version"));
    }
    let response_model = response.get("model").and_then(JsonValue::as_str);
    if response_model != message.source.model() {
        return Err(replay_fail("model does not match assistant source model"));
    }
    let blocks = match envelope.get("blocks").and_then(JsonValue::as_array) {
        Some(blocks) if blocks.len() == message.content.len() => blocks,
        _ => return Err(replay_fail("block count mismatch")),
    };
    let mut parsed = Vec::with_capacity(blocks.len());
    for (index, value) in blocks.iter().enumerate() {
        let block = object(value, LlmFailureCode::InvalidReplayState)?;
        let block_type = block.get("type").and_then(JsonValue::as_str);
        let expected = message
            .content
            .get(index)
            .map(|content| content.block_type());
        let known = matches!(block_type, Some("text" | "reasoning" | "tool-call"));
        if block_type != expected || !known {
            return Err(replay_fail("block type mismatch"));
        }
        let signature = block.get("signature");
        if let Some(signature) = signature {
            if block_type != Some("reasoning") || !signature.is_string() {
                return Err(replay_fail("invalid signature"));
            }
        }
        parsed.push(ReplayBlock {
            block_type: block_type.unwrap_or_default().to_string(),
            signature: match signature {
                Some(value) => value.as_str().map(str::to_owned),
                None => None,
            },
        });
    }
    // 跨模型：信封属于别的模型（但写信封时与 source.model 一致）⇒ 丢弃、不报错。
    Ok(if response_model == Some(model) {
        Some(parsed)
    } else {
        None
    })
}

/// 读回历史消息的 replay 元数据（上游 `readReplay`）。
///
/// 可用且属于 `model` ⇒ `Some(blocks)`；没有信封 / 属于别的模型 ⇒ `None`（**不报错、不调回调**）；
/// 信封不可用 ⇒ 调一次 `on_degrade`（只带原因，不带消息内容与签名）并回 `None`（历史照发）。
pub fn read_replay(
    message: &Message,
    model: &str,
    on_degrade: &mut dyn FnMut(&str),
) -> Option<Vec<ReplayBlock>> {
    match validate_replay(message, model) {
        Ok(blocks) => blocks,
        Err(err) => {
            on_degrade(err.message());
            None
        }
    }
}
