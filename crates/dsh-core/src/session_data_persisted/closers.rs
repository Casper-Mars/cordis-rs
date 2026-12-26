//! 崩溃修复 closer（方案 §7.3）：对应 TS `@deepseek-ai/dsh-session/repair.ts` 的 `openTurnClosers` /
//! `ToolCallRecovery` / `interruptedTurnClosers`。
//!
//! 输入是一份**物理合法前缀**（磁盘上已提交的事件，尾轮可能停在半路）；输出是合成出来的收口事件：
//! 先给每个「模型广告过、但没被 `tool/call` / `tool/result` 收口」的调用补一条错误 `tool/result`
//! （按广告顺序、`interrupted-tool-result-<callId>-<seq>` 的 id、`TOOL_OUTCOME_UNKNOWN` / `TOOL_NOT_STARTED`、
//! 记过 `tool/call` 的带 `sourceEventSeqs: [callSeq]`），再补开着的 `step/end`，最后补
//! `turn/end{reason:{kind:"interrupted"}}`。`seq` 接着日志、`time` 复用最后一条真实事件（不发明未来时间）。
//!
//! 幂等：已经闭合的日志（没有开着的 turn）回空 —— 再开一次不会追加第二条 `turn/end`。
//!
//! 与 TS 的差异（§5.11 的同一套替代）：`OpenTurnCloseCause` 用枚举（`interrupted` / `forked`）取代
//! `{ kind: 'interrupted' }` 对象字面量；合成事件走 `SessionEvent::from_json` 过一次校验（TS 直接对象
//! 字面量，由后续 `checkSessionLog` 判），非法形状在这里就是 `Err` 而不是半个事件。

use serde_json::{json, Value as JsonValue};

use crate::error::DshError;
use crate::session::{SessionEvent, UnixMillis};

/// 恢复码：拿到 `tool/call` 但没有持久化的结果（结果未知）。
pub const TOOL_OUTCOME_UNKNOWN: &str = "TOOL_OUTCOME_UNKNOWN";

/// 恢复码：模型广告了这个调用，但连 `tool/call` 都没记下来（未开始）。
pub const TOOL_NOT_STARTED: &str = "TOOL_NOT_STARTED";

/// `interrupted` 的模型可见文案（已开始 / 未开始）——与关系账本的 TOOL_NOT_STARTED 修补文案逐字一致。
const INTERRUPTED_STARTED_TEXT: &str = "The tool call was interrupted after it was recorded, but no result was durably recorded. Its outcome is unknown. Decide whether to retry from the tool semantics: retry only if the operation is read-only or idempotent; if it may have side effects, first verify external state or ask the user. Do not retry blindly.";
const INTERRUPTED_NOT_STARTED_TEXT: &str = "The tool call was interrupted before the Harness recorded it as started. Retry it if it is still needed.";

/// `forked` 的模型可见文案（已开始 / 未开始）。
const FORKED_STARTED_TEXT: &str = "The history inherited by this branch records this tool call starting but does not include its result. The parent session may have completed it after the fork point. Decide whether to retry from the tool semantics: retry only if the operation is read-only or idempotent; if it may have side effects, first verify external state or ask the user. Do not retry blindly.";
const FORKED_NOT_STARTED_TEXT: &str = "The history inherited by this branch has no record of this tool call starting. The parent session may have executed it after the fork point. Decide whether to retry from the tool semantics: retry only if the operation is read-only or idempotent; if it may have side effects, first verify external state or ask the user. Do not retry blindly.";

/// 为什么要合成收口事件（TS 的 `OpenTurnCloseCause`）：决定 `turn/end` 的 reason、错误 tool/result 的文案与
/// 合成消息 id 的前缀。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenTurnCloseCause {
    /// 崩溃恢复：持久化日志的尾轮停在半路（`turn/end{reason:{kind:"interrupted"}}`）。
    Interrupted,
    /// fork 种子切在父会话开着的 turn 里（`turn/end{reason:{kind:"forked"}}`；归 T6 消费）。
    Forked,
}

impl OpenTurnCloseCause {
    /// 落盘 `turn/end.reason.kind` 与合成消息 id 的前缀（`interrupted` / `forked`）。
    pub const fn kind(self) -> &'static str {
        match self {
            Self::Interrupted => "interrupted",
            Self::Forked => "forked",
        }
    }

    /// 合成错误 tool/result 的模型可见文案（`started` = 记过 `tool/call`）。
    const fn result_text(self, started: bool) -> &'static str {
        match (self, started) {
            (Self::Interrupted, true) => INTERRUPTED_STARTED_TEXT,
            (Self::Interrupted, false) => INTERRUPTED_NOT_STARTED_TEXT,
            (Self::Forked, true) => FORKED_STARTED_TEXT,
            (Self::Forked, false) => FORKED_NOT_STARTED_TEXT,
        }
    }
}

/// 一个还没收口的工具调用（`ToolCallRecovery` 里的待答项）。
#[derive(Debug, Clone)]
struct PendingCall {
    turn: u64,
    step: u64,
    /// `tool/call` 的 seq（记过才有；没有 = TOOL_NOT_STARTED）。
    call_seq: Option<u64>,
}

/// 跟踪一个会话已提交事件里「广告过、还没收口」的工具调用（TS 的 `ToolCallRecovery`）。
#[derive(Debug)]
pub struct ToolCallRecovery {
    cause: OpenTurnCloseCause,
    calls: Vec<(String, PendingCall)>,
    last: Option<(u64, UnixMillis)>,
}

impl ToolCallRecovery {
    /// 造一个跟踪器（`cause` 决定合成结果的文案与 id 前缀）。
    pub fn new(cause: OpenTurnCloseCause) -> Self {
        Self {
            cause,
            calls: Vec::new(),
            last: None,
        }
    }

    /// 消费下一条已提交事件（按日志顺序；关了 step / turn 就丢掉待答项）。
    pub fn observe(&mut self, event: &SessionEvent) {
        self.last = Some((event.seq.get(), event.time));
        let data = event.data_json();
        match event.type_name() {
            "turn/start" | "turn/end" | "step/end" => self.calls.clear(),
            "assistant/message" => {
                let turn = data.get("turn").and_then(JsonValue::as_u64).unwrap_or(0);
                let step = data.get("step").and_then(JsonValue::as_u64).unwrap_or(0);
                let content = data
                    .get("message")
                    .and_then(|message| message.get("content"))
                    .and_then(JsonValue::as_array);
                for block in content.into_iter().flatten() {
                    if block.get("type").and_then(JsonValue::as_str) != Some("tool-call") {
                        continue;
                    }
                    let Some(id) = block.get("id").and_then(JsonValue::as_str) else {
                        continue;
                    };
                    // 同一个 callId 第二次被广告：**原位覆盖**（上游 repair.ts 是 `Map.set` ——
                    // 保留第一次广告的次序、只换掉 turn/step 并清掉旧 `callSeq`，minor m4）。
                    if let Some((_, existing)) = self.calls.iter_mut().find(|(key, _)| key == id) {
                        existing.turn = turn;
                        existing.step = step;
                        existing.call_seq = None;
                    } else {
                        self.calls.push((
                            id.to_string(),
                            PendingCall {
                                turn,
                                step,
                                call_seq: None,
                            },
                        ));
                    }
                }
            }
            "tool/call" => {
                let Some(call_id) = data.get("callId").and_then(JsonValue::as_str) else {
                    return;
                };
                if let Some((_, call)) = self.calls.iter_mut().find(|(id, _)| id == call_id) {
                    call.call_seq = Some(event.seq.get());
                }
            }
            "tool/result" => {
                let Some(call_id) = data
                    .get("message")
                    .and_then(|message| message.get("source"))
                    .and_then(|source| source.get("callId"))
                    .and_then(JsonValue::as_str)
                else {
                    return;
                };
                let is_append = event
                    .surface
                    .as_ref()
                    .is_some_and(|meta| meta.op == crate::session::SurfaceOp::Append);
                let turn = data.get("turn").and_then(JsonValue::as_u64);
                let step = data.get("step").and_then(JsonValue::as_u64);
                if !is_append {
                    return;
                }
                if let Some(position) = self.calls.iter().position(|(id, call)| {
                    id == call_id && turn == Some(call.turn) && step == Some(call.step)
                }) {
                    self.calls.remove(position);
                }
            }
            _ => {}
        }
    }

    /// 按广告顺序造错误 `tool/result`（不改状态；调用方提交这些事件后再 observe 它们）。
    ///
    /// # Errors
    ///
    /// 合成事件过不了 `SessionEvent::from_json` 的信封 / 载荷校验（实际不可达：形状由本函数钉死）。
    pub fn results(&self) -> Result<Vec<SessionEvent>, DshError> {
        let Some((last_seq, time)) = self.last else {
            return Ok(Vec::new());
        };
        let base = last_seq + 1;
        let mut results = Vec::with_capacity(self.calls.len());
        let cause = self.cause;
        for (offset, (call_id, call)) in self.calls.iter().enumerate() {
            let seq = base + offset as u64;
            let started = call.call_seq.is_some();
            let message_id = format!("{}-tool-result-{call_id}-{seq}", cause.kind());
            let error = if started {
                json!({ "name": "ToolOutcomeUnknownError", "code": TOOL_OUTCOME_UNKNOWN })
            } else {
                json!({ "name": "ToolNotStartedError", "code": TOOL_NOT_STARTED })
            };
            let mut value = json!({
                "type": "tool/result",
                "seq": seq,
                "time": time.get(),
                "data": {
                    "turn": call.turn,
                    "step": call.step,
                    "message": {
                        "id": message_id,
                        "role": "tool",
                        "toolCallId": call_id,
                        "isError": true,
                        "source": { "kind": "tool", "callId": call_id },
                        "content": [{ "type": "text", "text": cause.result_text(started) }],
                    },
                    "error": error,
                },
                "surfaceOp": "append",
            });
            if let Some(call_seq) = call.call_seq {
                value["sourceEventSeqs"] = json!([call_seq]);
            }
            results.push(SessionEvent::from_json(&value, seq as usize)?);
        }
        Ok(results)
    }
}

/// 合成收口事件（TS 的 `openTurnClosers`）：未收口的调用各补一条错误结果，然后 `step/end`（若开着）、
/// `turn/end{reason:{kind}}`。日志已经闭合（没有开着的 turn）→ 空。
///
/// # Errors
///
/// 同 [`ToolCallRecovery::results`] 与两条合成生命周期事件的校验（实际不可达）。
pub fn open_turn_closers(
    events: &[SessionEvent],
    cause: OpenTurnCloseCause,
) -> Result<Vec<SessionEvent>, DshError> {
    let mut open_turn: Option<u64> = None;
    let mut open_step: Option<u64> = None;
    let mut recovery = ToolCallRecovery::new(cause);
    for event in events {
        recovery.observe(event);
        let data = event.data_json();
        match event.type_name() {
            "turn/start" => {
                open_turn = data.get("turn").and_then(JsonValue::as_u64);
                open_step = None;
            }
            "turn/end" => {
                open_turn = None;
                open_step = None;
            }
            "step/start" => open_step = data.get("step").and_then(JsonValue::as_u64),
            "step/end" => open_step = None,
            _ => {}
        }
    }
    let Some(last) = events.last() else {
        return Ok(Vec::new());
    };
    let Some(turn) = open_turn else {
        return Ok(Vec::new());
    };
    // 最后一条真实事件给合成事件的 seq 基数与时间（复用它的时间，不发明未来时间）。
    let mut closers = recovery.results()?;
    let mut seq = last.seq.get() + closers.len() as u64 + 1;
    let time = last.time;
    if let Some(step) = open_step {
        let value = json!({
            "type": "step/end",
            "seq": seq,
            "time": time.get(),
            "data": { "turn": turn, "step": step },
        });
        closers.push(SessionEvent::from_json(&value, seq as usize)?);
        seq += 1;
    }
    let value = json!({
        "type": "turn/end",
        "seq": seq,
        "time": time.get(),
        "data": { "turn": turn, "reason": { "kind": cause.kind() } },
    });
    closers.push(SessionEvent::from_json(&value, seq as usize)?);
    Ok(closers)
}

/// 崩溃恢复入口：给一份停在中途的持久日志补 `interrupted` 收口事件。
///
/// # Errors
///
/// 同 [`open_turn_closers`]。
pub fn interrupted_turn_closers(events: &[SessionEvent]) -> Result<Vec<SessionEvent>, DshError> {
    open_turn_closers(events, OpenTurnCloseCause::Interrupted)
}
