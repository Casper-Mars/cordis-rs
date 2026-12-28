//! SSE 分帧器（P1-03 方案 §6.3 / §7.2；上游 `sse.ts` 的机制替换）。
//!
//! 按字节缓冲、按行切：以 `:` 开头是注释（记一次活动，不发事件）；`event:` 行记事件名；
//! `data:` 行用换行拼接成一条；空行是一次分派。UTF-8 在字节层切分（多字节字符被切断时缓冲到整行
//! 再解码），流开头的 BOM 吞掉（与上游的 `TextDecoderStream` 同义）。终止时**未以空行结束的尾不
//! 刷出**（上游 `does not flush an unterminated terminal event`）。
//!
//! 分派时做三件事（逐字照上游）：JSON 解码（坏 JSON ⇒ `MALFORMED_RESPONSE`）、类型校验
//! （`data` 不是对象 / `type` 不是字符串 / `event:` 名与 `data.type` 不一致 ⇒ `MALFORMED_RESPONSE`）、
//! in-band `type == "error"` ⇒ 走失败分类（`provider_error(event, undefined)`，无状态码）。

use serde_json::Value as JsonValue;

use crate::llm::{LlmError, LlmFailure, LlmFailureCode};

use super::errors::provider_error;
use super::replay::object;

fn malformed(message: impl Into<String>) -> LlmError {
    LlmError::new(LlmFailure::new(message, LlmFailureCode::MalformedResponse))
}

/// SSE 分帧器：喂字节、拿事件（一次可拿 0..n 条）。
///
/// `activity()` 是活动计数（一条分派的事件 + 一条心跳注释各记一次）：空闲看门狗与用例的
/// 「注释与 ping 都算传输活动」断言都看它。
#[derive(Debug, Default)]
pub struct SseFramer {
    pending: Vec<u8>,
    event: Option<String>,
    data: String,
    has_data: bool,
    activity: u64,
    bom_checked: bool,
}

impl SseFramer {
    /// 造一个空的分帧器。
    pub fn new() -> Self {
        SseFramer::default()
    }

    /// 传输活动计数（分派的事件 + 心跳注释）。
    pub fn activity(&self) -> u64 {
        self.activity
    }
    /// 喂一段字节，返回这一段凑齐的事件（已解码 + 已校验的 JSON 对象，按到达顺序）。
    ///
    /// # Errors
    ///
    /// - `MALFORMED_RESPONSE`：坏 JSON / 不是对象 / `type` 不是字符串 / `event:` 名不符 /
    ///   行不是合法 UTF-8；
    /// - in-band `error` 事件的失败（由 `provider_error` 分类：`AUTH` / `RATE_LIMIT` /
    ///   `SERVER` 等）。
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<JsonValue>, LlmError> {
        self.pending.extend_from_slice(bytes);
        self.strip_bom();
        let mut events = Vec::new();
        while let Some(position) = self.pending.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=position).collect();
            let line = &line[..line.len() - 1];
            self.line(line.to_vec(), &mut events)?;
        }
        Ok(events)
    }

    fn strip_bom(&mut self) {
        const BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];
        if self.bom_checked {
            return;
        }
        if self.pending.starts_with(&BOM) {
            self.pending.drain(..3);
            self.bom_checked = true;
        } else if self.pending.len() >= 3 || !BOM.starts_with(&self.pending) {
            self.bom_checked = true;
        }
    }

    fn line(&mut self, raw: Vec<u8>, events: &mut Vec<JsonValue>) -> Result<(), LlmError> {
        let decoded = String::from_utf8(raw)
            .map_err(|_| malformed("DeepSeek Messages SSE line is not valid UTF-8"))?;
        let line = decoded.strip_suffix('\r').unwrap_or(&decoded);
        if line.is_empty() {
            return self.dispatch(events);
        }
        if line.starts_with(':') {
            // 注释 / 心跳：刷新活动预算，不发事件。
            self.activity += 1;
            return Ok(());
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        match field {
            "event" => {
                self.event = if value.is_empty() {
                    None
                } else {
                    Some(value.to_string())
                };
            }
            "data" => {
                if self.has_data {
                    self.data.push('\n');
                }
                self.data.push_str(value);
                self.has_data = true;
            }
            // 其它字段（id / retry / 未知）：本协议用不到，忽略。
            _ => {}
        }
        Ok(())
    }
    fn dispatch(&mut self, events: &mut Vec<JsonValue>) -> Result<(), LlmError> {
        let event_name = self.event.take();
        let data = std::mem::take(&mut self.data);
        let has_data = std::mem::replace(&mut self.has_data, false);
        if !has_data {
            // 没有 data 的帧不派发（心跳空行不产事件，与 WHATWG 的 SSE 分派规则一致）。
            return Ok(());
        }
        self.activity += 1;
        let raw: JsonValue = serde_json::from_str(&data)
            .map_err(|_| malformed("DeepSeek Messages SSE contains invalid JSON"))?;
        let fields = object(&raw, LlmFailureCode::MalformedResponse)?;
        let event_type = match fields.get("type").and_then(JsonValue::as_str) {
            Some(event_type) => event_type,
            None => return Err(malformed("DeepSeek Messages SSE event type mismatch")),
        };
        if let Some(name) = event_name.as_deref() {
            if name != event_type {
                return Err(malformed("DeepSeek Messages SSE event type mismatch"));
            }
        }
        if event_type == "error" {
            // in-band error：没有状态码（分类靠 error.type / error.code / message）。
            return Err(provider_error(&raw, None, &[]));
        }
        events.push(raw);
        Ok(())
    }
}

/// 一次性把一段文本分帧（整块喂进去；用例与回放资产用）。
///
/// # Errors
///
/// 与 [`SseFramer::push`] 同一组。
pub fn frames(text: &str) -> Result<Vec<JsonValue>, LlmError> {
    SseFramer::new().push(text.as_bytes())
}
