//! SSE 事件 → 流式词汇的翻译状态机（P1-03 方案 §6.3 的规则表 / §7.2；上游 `translate.ts`）。
//!
//! 输入是**已分帧、已解码**的 Messages 事件（[`super::sse`] 的产出），输出是 7 种 `StreamChunk`：
//! 块按**首见序号**发 `block-start`（不是线上 `index`）；text / reasoning 的起始文本非空就直接补一条
//! delta；tool-call 先发一条带 `name` 的空 `argumentsDelta`，`input_json_delta` 的 `partial_json`
//! 原样累进（**不修**模型输出）。`signature_delta` 只进 replay、不发 chunk。
//!
//! 结算（`message_stop`）：`totalTokens` = 四桶之和；`refusal` ⇒ **先发 usage 再抛** `CONTENT_REFUSED`；
//! 没有 stop reason 或有未闭合块 ⇒ 拒；零块且 `stop` ⇒ `EMPTY_RESPONSE`；不是 `max-tokens` 时逐个闭合的
//! tool-call 校验「参数是一个 JSON 对象」（否则 `INVALID_TOOL_ARGUMENTS`，原文进消息）；发 `usage` 再发
//! `finish`（replayState 与响应身份）。事件流在 `message_stop` 之前结束 ⇒ `STREAM_CLOSED`。

use std::collections::BTreeMap;

use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::llm::chunk::{ContentBlockType, FinishReason, StreamChunk};
use crate::llm::{ChunkSink, LlmError, LlmFailure, LlmFailureCode};
use crate::values::{
    ContentBlock, ReasoningBlock, TextBlock, TokenUsage, ToolCallBlock, ToolCallId,
};

use super::errors::ResponseIdentity;
use super::replay::{object, replay_state, ReplayBlock};

/// JS 的安全整数上界（`index` 与 usage 计数都不许超过它）。
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

fn malformed(detail: impl AsRef<str>) -> LlmError {
    LlmError::new(LlmFailure::new(
        format!("DeepSeek Messages stream: {}", detail.as_ref()),
        LlmFailureCode::MalformedResponse,
    ))
}

/// 从 provider JSON 取一个必填字符串（不是字符串 ⇒ `MALFORMED_RESPONSE`，与上游 `string` 同句）。
fn string_field(fields: &JsonMap<String, JsonValue>, key: &str) -> Result<String, LlmError> {
    match fields.get(key).and_then(JsonValue::as_str) {
        Some(value) => Ok(value.to_string()),
        None => Err(LlmError::new(LlmFailure::new(
            "DeepSeek Messages expected a string field",
            LlmFailureCode::MalformedResponse,
        ))),
    }
}

/// JS 安全整数语义（上游 `Number.isSafeInteger`）：整数与**整值浮点**（`1.0` / `12.0`）都算，非整数、
/// 非有限、超安全上界都不算（`as_i64` 会把 `1.0` 拒掉，所以这里自己判）。
fn safe_integer(value: &JsonValue) -> Option<i64> {
    if let Some(number) = value.as_i64() {
        return (-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER)
            .contains(&number)
            .then_some(number);
    }
    let number = value.as_f64()?;
    if !number.is_finite() || number.fract() != 0.0 || number.abs() > MAX_SAFE_INTEGER as f64 {
        return None;
    }
    Some(number as i64)
}

/// 块的线上 `index`：必须是非负安全整数（否则 `invalid block index`）。
fn index_of(fields: &JsonMap<String, JsonValue>) -> Result<i64, LlmError> {
    match fields.get("index").and_then(safe_integer) {
        Some(index) if index >= 0 => Ok(index),
        _ => Err(malformed("invalid block index")),
    }
}

fn read_usage_field(
    fields: &JsonMap<String, JsonValue>,
    wire: &str,
) -> Result<Option<u64>, LlmError> {
    let Some(value) = fields.get(wire) else {
        return Ok(None);
    };
    match safe_integer(value) {
        Some(number) if number >= 0 => Ok(Some(number as u64)),
        _ => Err(malformed(format!("invalid {wire}"))),
    }
}

/// 按字段覆盖累计 usage（`message_start.message.usage` 与 `message_delta.usage` 都走这里）。
fn update_usage(usage: &mut TokenUsage, raw: &JsonValue) -> Result<(), LlmError> {
    let fields = object(raw, LlmFailureCode::MalformedResponse)?;
    if let Some(value) = read_usage_field(fields, "input_tokens")? {
        usage.input_tokens = value;
    }
    if let Some(value) = read_usage_field(fields, "output_tokens")? {
        usage.output_tokens = value;
    }
    if let Some(value) = read_usage_field(fields, "cache_read_input_tokens")? {
        usage.cache_read_tokens = Some(value);
    }
    if let Some(value) = read_usage_field(fields, "cache_creation_input_tokens")? {
        usage.cache_write_tokens = Some(value);
    }
    Ok(())
}

/// 一个正在翻译的块：已装配的内容 + 逐块对齐的 replay 元数据 + 闭合标记 + 累进的参数 JSON。
#[derive(Debug, Clone)]
struct Block {
    /// 首见序号（发给下游的 `block-start` / delta 的 `index`）。
    index: u32,
    /// 已装配的 harness 块。
    content: ContentBlock,
    /// 该块的 replay 元数据。
    replay: ReplayBlock,
    /// 是否已 `content_block_stop`。
    closed: bool,
    /// 累进的 `partial_json` 文本（闭合时覆盖 `arguments`）。
    json: String,
}

impl Block {
    /// 块的类型标签（text / reasoning / tool-call）。
    fn type_tag(&self) -> ContentBlockType {
        match &self.content {
            ContentBlock::Text(_) => ContentBlockType::Text,
            ContentBlock::Reasoning(_) => ContentBlockType::Reasoning,
            ContentBlock::ToolCall(_) => ContentBlockType::ToolCall,
            _ => unreachable!("translate only builds text, reasoning and tool-call blocks"),
        }
    }
}
fn null() -> JsonValue {
    JsonValue::Null
}

/// 开一个块（上游 `startBlock`）：按 `content_block.type` 建 harness 块与 replay 条目。
fn start_block(fields: &JsonMap<String, JsonValue>, index: u32) -> Result<Block, LlmError> {
    let content_block = fields.get("content_block").unwrap_or(&null()).clone();
    let native = object(&content_block, LlmFailureCode::MalformedResponse)?;
    let mut json = String::new();
    let (content, replay) = match native.get("type").and_then(JsonValue::as_str) {
        Some("text") => (
            ContentBlock::Text(TextBlock {
                text: string_field(native, "text")?,
                extra: JsonMap::new(),
            }),
            ReplayBlock::new("text"),
        ),
        Some("thinking") => {
            let signature = match native.get("signature") {
                None => None,
                Some(_) => Some(string_field(native, "signature")?),
            };
            (
                ContentBlock::Reasoning(ReasoningBlock {
                    text: string_field(native, "thinking")?,
                    extra: JsonMap::new(),
                }),
                ReplayBlock {
                    block_type: "reasoning".to_string(),
                    signature,
                },
            )
        }
        Some("tool_use") => {
            let id = string_field(native, "id")?;
            let name = string_field(native, "name")?;
            // 参数的初值：input 必须是对象（否则 MALFORMED_RESPONSE）；先解析再判空身份（与上游同序）。
            // 字面量按 serde_json 的键序（字母序）出：上游 `JSON.stringify` 保插入序，所以多键 `input`
            // 且整条流没有 `input_json_delta` 时，两边字面量可能不同（已登记偏差；键序不影响 JSON 语义，
            // T8 的 `.sse` 样本避开多键 input）。
            let input = native.get("input").unwrap_or(&null()).clone();
            let input = object(&input, LlmFailureCode::MalformedResponse)?;
            let arguments =
                serde_json::to_string(input).map_err(|_| malformed("unsupported tool input"))?;
            if id.is_empty() || name.is_empty() {
                return Err(malformed("empty tool identity"));
            }
            json.clear();
            (
                ContentBlock::ToolCall(ToolCallBlock {
                    id: ToolCallId::new(id).map_err(|_| malformed("empty tool identity"))?,
                    name,
                    arguments,
                    extra: JsonMap::new(),
                }),
                ReplayBlock::new("tool-call"),
            )
        }
        other => {
            return Err(LlmError::new(LlmFailure::new(
                format!(
                    "DeepSeek Messages does not support response block {}",
                    match other {
                        Some(tag) => tag.to_string(),
                        None => "undefined".to_string(),
                    }
                ),
                LlmFailureCode::UnsupportedContent,
            )))
        }
    };
    Ok(Block {
        index,
        content,
        replay,
        closed: false,
        json,
    })
}

/// 吃一条 `content_block_delta`（上游 `deltaChunk`）：返回要发的 chunk（`signature_delta` 发 `None`）。
fn delta_chunk(block: &mut Block, raw: &JsonValue) -> Result<Option<StreamChunk>, LlmError> {
    let delta = object(raw, LlmFailureCode::MalformedResponse)?;
    let delta_type = delta.get("type").and_then(JsonValue::as_str);
    let index = block.index;
    match (&mut block.content, delta_type) {
        (ContentBlock::Text(text), Some("text_delta")) => {
            let piece = string_field(delta, "text")?;
            text.text.push_str(&piece);
            Ok(Some(StreamChunk::TextDelta { index, text: piece }))
        }
        (ContentBlock::Reasoning(reasoning), Some("thinking_delta")) => {
            let piece = string_field(delta, "thinking")?;
            reasoning.text.push_str(&piece);
            Ok(Some(StreamChunk::ReasoningDelta { index, text: piece }))
        }
        (ContentBlock::Reasoning(_), Some("signature_delta")) => {
            let piece = string_field(delta, "signature")?;
            let signature = block.replay.signature.take().unwrap_or_default();
            block.replay.signature = Some(format!("{signature}{piece}"));
            Ok(None)
        }
        (ContentBlock::ToolCall(call), Some("input_json_delta")) => {
            let piece = string_field(delta, "partial_json")?;
            let id = call.id.clone();
            block.json.push_str(&piece);
            Ok(Some(StreamChunk::ToolCallDelta {
                index,
                id,
                name: None,
                arguments_delta: piece,
            }))
        }
        (content, other) => Err(malformed(format!(
            "unsupported delta {} for {}",
            match other {
                Some(tag) => tag.to_string(),
                None => "undefined".to_string(),
            },
            content.block_type()
        ))),
    }
}

/// 闭合的 tool call 参数必须**是一个 JSON 对象**（上游 `checkToolArguments`）：**不修**模型输出。
fn check_tool_arguments(call: &ToolCallBlock) -> Result<(), LlmError> {
    let problem = match serde_json::from_str::<JsonValue>(&call.arguments) {
        Ok(value) if value.is_object() => return Ok(()),
        Ok(_) => "Tool arguments must be a JSON object".to_string(),
        Err(err) => format!("Tool arguments are not valid JSON: {err}"),
    };
    Err(LlmError::new(LlmFailure::new(
        format!(
            "Tool call {:?}: {problem}

Received arguments:
{}",
            call.name, call.arguments
        ),
        LlmFailureCode::InvalidToolArguments,
    )))
}

/// `refusal` 停下的失败（上游 `refusal`）：保留 provider 的解释（例如被拦的图片）。
fn refusal(details: Option<&JsonValue>) -> LlmError {
    let explanation = details
        .and_then(|details| details.get("explanation"))
        .and_then(JsonValue::as_str)
        .filter(|explanation| !explanation.is_empty());
    let message = match explanation {
        Some(explanation) => {
            format!("DeepSeek refused to answer under its content safety review: {explanation}")
        }
        None => "DeepSeek refused to answer under its content safety review".to_string(),
    };
    LlmError::new(LlmFailure::new(message, LlmFailureCode::ContentRefused))
}

/// `stop_reason` → `FinishReason`（未知值 ⇒ `MALFORMED_RESPONSE`，与上游 `stopReason` 同）。
fn stop_reason(raw: &JsonValue) -> Result<FinishReason, LlmError> {
    match raw.as_str() {
        Some("end_turn") | Some("stop_sequence") => Ok(FinishReason::Stop),
        Some("tool_use") => Ok(FinishReason::ToolCalls),
        Some("max_tokens") => Ok(FinishReason::MaxTokens { max_tokens: None }),
        _ => Err(malformed(format!(
            "unsupported stop reason {}",
            describe(raw)
        ))),
    }
}

fn describe(raw: &JsonValue) -> String {
    raw.as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| raw.to_string())
}
/// 一次流响应的翻译状态机（一个流一个实例）。
#[derive(Debug)]
pub struct Translator {
    model: String,
    identity: ResponseIdentity,
    blocks: Vec<Block>,
    positions: BTreeMap<i64, usize>,
    usage: TokenUsage,
    started: bool,
    reason: Option<FinishReason>,
    refused: Option<LlmError>,
    finished: bool,
}

impl Translator {
    /// 为一个流造翻译器：`model` 是**请求**的模型 id（进 replay 信封），`identity` 是承载这些事件的
    /// HTTP 响应的身份（报在 `finish` 上）。
    pub fn new(model: impl Into<String>, identity: ResponseIdentity) -> Self {
        Translator {
            model: model.into(),
            identity,
            blocks: Vec::new(),
            positions: BTreeMap::new(),
            usage: TokenUsage {
                input_tokens: 0,
                output_tokens: 0,
                total_tokens: None,
                cache_read_tokens: None,
                cache_write_tokens: None,
                reasoning_tokens: None,
                extra: JsonMap::new(),
            },
            started: false,
            reason: None,
            refused: None,
            finished: false,
        }
    }

    /// 当前的累计 usage（`totalTokens` 只在结算时算出）。
    pub fn usage(&self) -> &TokenUsage {
        &self.usage
    }

    /// 是否已经发出终态 `finish`（之后的 chunk 一律不发）。
    pub fn finished(&self) -> bool {
        self.finished
    }

    /// 是否见过 `message_start`。
    pub fn started(&self) -> bool {
        self.started
    }

    /// 吃一条事件，把产出的 chunk 推进 `sink`（`refusal` 时先推 usage 再回 `Err`）。
    ///
    /// 不在这 5 种内容事件里的事件（`message_start` 之外的未知类型，例如 Anthropic 之后追加的
    /// 事件）**忽略** —— 上游允许它；有内容的类型仍然逐条校验。
    ///
    /// # Errors
    ///
    /// `MALFORMED_RESPONSE`（事件序违规 / 字段类型不对 / 未知 stop reason / 未知块类型）、
    /// `UNSUPPORTED_CONTENT`（不认识的响应块）、`EMPTY_RESPONSE`、`INVALID_TOOL_ARGUMENTS`、
    /// `CONTENT_REFUSED`（先发 usage）。
    pub fn push(&mut self, event: &JsonValue, sink: &mut dyn ChunkSink) -> Result<(), LlmError> {
        if self.finished {
            return Ok(());
        }
        let owned = event.clone();
        let fields = object(&owned, LlmFailureCode::MalformedResponse)?;
        let event_type = fields
            .get("type")
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_string();
        if event_type == "message_start" {
            if self.started {
                return Err(malformed("duplicate message_start"));
            }
            let message = fields.get("message").unwrap_or(&null()).clone();
            let message = object(&message, LlmFailureCode::MalformedResponse)?;
            let usage = message.get("usage").unwrap_or(&null()).clone();
            update_usage(&mut self.usage, &usage)?;
            self.started = true;
            return Ok(());
        }
        if !matches!(
            event_type.as_str(),
            "content_block_start"
                | "content_block_delta"
                | "content_block_stop"
                | "message_delta"
                | "message_stop"
        ) {
            return Ok(());
        }
        if !self.started {
            return Err(malformed("event precedes message_start"));
        }
        match event_type.as_str() {
            "content_block_start" => self.start_block(fields, sink),
            "content_block_delta" | "content_block_stop" => self.block_event(fields, sink),
            "message_delta" => self.message_delta(fields),
            _ => self.message_stop(sink),
        }
    }

    fn start_block(
        &mut self,
        fields: &JsonMap<String, JsonValue>,
        sink: &mut dyn ChunkSink,
    ) -> Result<(), LlmError> {
        let wire_index = index_of(fields)?;
        if self.positions.contains_key(&wire_index) || self.reason.is_some() {
            return Err(malformed(
                "block starts after settlement or repeats an index",
            ));
        }
        let first_seen =
            u32::try_from(self.blocks.len()).map_err(|_| malformed("too many blocks"))?;
        let block = start_block(fields, first_seen)?;
        let block_type = block.type_tag();
        let initial_delta = match &block.content {
            ContentBlock::Text(text) if !text.text.is_empty() => Some(StreamChunk::TextDelta {
                index: first_seen,
                text: text.text.clone(),
            }),
            ContentBlock::Reasoning(reasoning) if !reasoning.text.is_empty() => {
                Some(StreamChunk::ReasoningDelta {
                    index: first_seen,
                    text: reasoning.text.clone(),
                })
            }
            ContentBlock::ToolCall(call) => Some(StreamChunk::ToolCallDelta {
                index: first_seen,
                id: call.id.clone(),
                name: Some(call.name.clone()),
                arguments_delta: String::new(),
            }),
            _ => None,
        };
        self.blocks.push(block);
        self.positions.insert(wire_index, self.blocks.len() - 1);
        sink.chunk(StreamChunk::BlockStart {
            index: first_seen,
            block_type,
        })?;
        if let Some(chunk) = initial_delta {
            sink.chunk(chunk)?;
        }
        Ok(())
    }

    fn block_event(
        &mut self,
        fields: &JsonMap<String, JsonValue>,
        sink: &mut dyn ChunkSink,
    ) -> Result<(), LlmError> {
        let wire_index = index_of(fields)?;
        let position = match self.positions.get(&wire_index) {
            Some(position) => *position,
            None => return Err(malformed("delta/stop without an open block")),
        };
        if self.blocks[position].closed {
            return Err(malformed("delta/stop without an open block"));
        }
        let is_delta =
            fields.get("type").and_then(JsonValue::as_str) == Some("content_block_delta");
        if is_delta {
            let raw = fields.get("delta").unwrap_or(&null()).clone();
            let chunk = delta_chunk(&mut self.blocks[position], &raw)?;
            if let Some(chunk) = chunk {
                sink.chunk(chunk)?;
            }
            return Ok(());
        }
        let block = &mut self.blocks[position];
        block.closed = true;
        if matches!(block.content, ContentBlock::ToolCall(_)) && !block.json.is_empty() {
            let arguments = block.json.clone();
            if let ContentBlock::ToolCall(call) = &mut block.content {
                call.arguments = arguments;
            }
        }
        let index = block.index;
        let content = block.content.clone();
        sink.chunk(StreamChunk::BlockEnd {
            index,
            block: content,
        })?;
        Ok(())
    }

    fn message_delta(&mut self, fields: &JsonMap<String, JsonValue>) -> Result<(), LlmError> {
        let raw_delta = fields.get("delta").unwrap_or(&null()).clone();
        let delta = object(&raw_delta, LlmFailureCode::MalformedResponse)?;
        let raw_stop = delta.get("stop_reason").cloned();
        match raw_stop.as_ref().and_then(JsonValue::as_str) {
            Some("refusal") => {
                self.refused = Some(refusal(delta.get("stop_details")));
            }
            _ => {
                if let Some(raw) = raw_stop.as_ref().filter(|raw| !raw.is_null()) {
                    self.reason = Some(stop_reason(raw)?);
                }
            }
        }
        if let Some(usage) = fields.get("usage") {
            let usage = usage.clone();
            update_usage(&mut self.usage, &usage)?;
        }
        Ok(())
    }

    fn message_stop(&mut self, sink: &mut dyn ChunkSink) -> Result<(), LlmError> {
        self.usage.total_tokens = Some(
            self.usage.input_tokens
                + self.usage.output_tokens
                + self.usage.cache_read_tokens.unwrap_or(0)
                + self.usage.cache_write_tokens.unwrap_or(0),
        );
        if let Some(refused) = self.refused.take() {
            // 被拒之前消耗的 token 照计费：先把 usage 报出去，再失败。
            sink.chunk(StreamChunk::Usage {
                usage: self.usage.clone(),
            })?;
            return Err(refused);
        }
        let Some(reason) = self.reason.clone() else {
            return Err(malformed(
                "message_stop without settled blocks and stop reason",
            ));
        };
        if self.blocks.iter().any(|block| !block.closed) {
            return Err(malformed(
                "message_stop without settled blocks and stop reason",
            ));
        }
        if self.blocks.is_empty() && matches!(reason, FinishReason::Stop) {
            return Err(LlmError::new(LlmFailure::new(
                "DeepSeek Messages returned no content",
                LlmFailureCode::EmptyResponse,
            )));
        }
        // 截断的工具 JSON 留在流里，由共享装配器按 max-tokens 裁掉。
        if !matches!(reason, FinishReason::MaxTokens { .. }) {
            for block in &self.blocks {
                if let ContentBlock::ToolCall(call) = &block.content {
                    check_tool_arguments(call)?;
                }
            }
        }
        let replays: Vec<ReplayBlock> = self
            .blocks
            .iter()
            .map(|block| block.replay.clone())
            .collect();
        sink.chunk(StreamChunk::Usage {
            usage: self.usage.clone(),
        })?;
        sink.chunk(StreamChunk::Finish {
            reason,
            replay_state: Some(replay_state(&self.model, &replays)),
            request_id: self.identity.request_id.clone(),
            trace_id: self.identity.trace_id.clone(),
        })?;
        self.finished = true;
        Ok(())
    }

    /// 事件流走完了：没见过 `message_stop` ⇒ `STREAM_CLOSED`（上游同）。
    ///
    /// # Errors
    ///
    /// `STREAM_CLOSED`：流在读满之前就断了。
    pub fn check_closed(&self) -> Result<(), LlmError> {
        if self.finished {
            Ok(())
        } else {
            Err(LlmError::new(LlmFailure::new(
                "DeepSeek Messages stream ended before message_stop",
                LlmFailureCode::StreamClosed,
            )))
        }
    }
}

/// 一次性翻译一串事件（用例与回放资产用；等价于逐条 `push` 再 `check_closed`）。
///
/// # Errors
///
/// 与 [`Translator::push`] / [`Translator::check_closed`] 同一组。
pub fn translate(
    events: &[JsonValue],
    model: &str,
    identity: &ResponseIdentity,
    sink: &mut dyn ChunkSink,
) -> Result<(), LlmError> {
    let mut translator = Translator::new(model, identity.clone());
    for event in events {
        translator.push(event, sink)?;
    }
    translator.check_closed()
}
