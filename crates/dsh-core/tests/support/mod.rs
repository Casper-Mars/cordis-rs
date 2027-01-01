//! 集成测试公用辅助：信封 / 载荷构造、解析与错误断言。
//! 每个测试文件用 `mod support;` 引入；只用到其中一部分辅助，所以关掉 dead_code。

#![allow(dead_code)]

pub mod agent_session;
pub mod agent_spawner;
pub mod deepseek;
pub mod diy_driver;
pub mod exchange;
pub mod faulty_data;
pub mod fs_stub;
pub mod fs_tmp;
pub mod jsonl;
pub mod loop_kit;
pub mod loopback;
pub mod manual_retry_wait;
pub mod p102;
pub mod persistence;
pub mod prompt;
pub mod runtime;
pub mod t5;
pub mod tools;
pub mod transport;
pub mod transport_contract;

use std::rc::Rc;

use dsh_core::error::{DshError, ErrorCode};
use dsh_core::session::{
    derive_event_message, MessageUpdates, ProjectionContext, SessionEvent,
    SessionMessageProjection, SessionSeq, UnixMillis,
};
use dsh_core::values::{ContentBlock, TextBlock};
use serde_json::{json, Value};

/// 固定的 `time`（2025-12-24T00:00:00Z 的毫秒；用例不依赖当前时间）。
pub const TIME: u64 = 1_766_534_400_000;

/// 信封：`{type, seq, time, data}`（无表面元数据、无 `ignorable`）。
pub fn envelope(type_name: &str, seq: u64, data: Value) -> Value {
    json!({ "type": type_name, "seq": seq, "time": TIME, "data": data })
}

/// 带 `surfaceOp: "append"` 的信封（5 个表面类型用）。
pub fn append_event(type_name: &str, seq: u64, data: Value) -> Value {
    let mut value = envelope(type_name, seq, data);
    value["surfaceOp"] = json!("append");
    value
}

/// 带源引用的 append。
pub fn append_event_with_sources(type_name: &str, seq: u64, data: Value, sources: &[u64]) -> Value {
    let mut value = append_event(type_name, seq, data);
    value["sourceEventSeqs"] = json!(sources);
    value
}

/// 带 `surfaceOp: {op: replace, startSeq, endSeq}` 与源引用的信封。
pub fn replace_event(
    type_name: &str,
    seq: u64,
    data: Value,
    start: u64,
    end: u64,
    sources: &[u64],
) -> Value {
    let mut value = envelope(type_name, seq, data);
    value["surfaceOp"] = json!({ "op": "replace", "startSeq": start, "endSeq": end });
    value["sourceEventSeqs"] = json!(sources);
    value
}

/// 解析一条事件（不合法的用例不该用它）。
pub fn parse(value: &Value, index: usize) -> SessionEvent {
    SessionEvent::from_json(value, index)
        .unwrap_or_else(|err| panic!("expected a valid event at index {index}, got: {err}"))
}

/// 解析一整份日志（下标即 seq）。
pub fn parse_log(values: &[Value]) -> Vec<SessionEvent> {
    values
        .iter()
        .enumerate()
        .map(|(index, value)| parse(value, index))
        .collect()
}

/// 解析一条事件并期望它被拒。
pub fn reject(value: &Value, index: usize) -> DshError {
    match SessionEvent::from_json(value, index) {
        Ok(event) => panic!(
            "expected rejection at index {index}, accepted: {}",
            event.to_json()
        ),
        Err(err) => err,
    }
}

/// 断言错误码 + 消息片段（每个片段都必须出现）。
pub fn expect_error(err: &DshError, code: ErrorCode, fragments: &[&str]) {
    assert_eq!(err.code(), code, "wrong error code for: {err}");
    for fragment in fragments {
        assert!(
            err.message().contains(fragment),
            "error message {:?} must contain {:?}",
            err.message(),
            fragment
        );
    }
}

/// `user/message` 的载荷（`data` 本身就是消息）。
pub fn user_data(id: &str, text: &str) -> Value {
    json!({
        "id": id,
        "role": "user",
        "content": [{ "type": "text", "text": text }],
        "source": { "kind": "user" }
    })
}

/// 一条 `user/message` append 事件。
pub fn user_event(seq: u64, id: &str, text: &str) -> Value {
    append_event("user/message", seq, user_data(id, text))
}

/// `system/message` 的载荷；空文本给空 `content`（节点仍在表面上、不出消息）。
pub fn system_data(turn: u64, step: u64, id: &str, text: &str) -> Value {
    let content = if text.is_empty() {
        json!([])
    } else {
        json!([{ "type": "text", "text": text }])
    };
    json!({
        "turn": turn,
        "step": step,
        "message": {
            "id": id,
            "role": "system",
            "content": content,
            "source": { "kind": "system-prompt" }
        }
    })
}

/// 一条 `system/message` append 事件。
pub fn system_event(seq: u64, id: &str, text: &str) -> Value {
    append_event("system/message", seq, system_data(0, 0, id, text))
}

/// `developer/message` 的载荷。
pub fn developer_data(
    turn: u64,
    step: u64,
    id: &str,
    blocks: Value,
    header_seq: Option<u64>,
) -> Value {
    let mut data = json!({
        "turn": turn,
        "step": step,
        "message": {
            "id": id,
            "role": "developer",
            "content": blocks,
            "source": { "kind": "tool-registry" }
        }
    });
    if let Some(seq) = header_seq {
        data["headerSeq"] = json!(seq);
    }
    data
}

/// `assistant/message` 的载荷（`stream` 恒给空数组；空文本给空 `content`）。
pub fn assistant_data(turn: u64, step: u64, id: &str, text: &str) -> Value {
    let content = if text.is_empty() {
        json!([])
    } else {
        json!([{ "type": "text", "text": text }])
    };
    json!({
        "turn": turn,
        "step": step,
        "message": {
            "id": id,
            "role": "assistant",
            "content": content,
            "source": { "kind": "model", "provider": "p", "model": "m" }
        },
        "stream": []
    })
}

/// 一条 `assistant/message` append 事件。
pub fn assistant_event(seq: u64, id: &str, text: &str) -> Value {
    append_event("assistant/message", seq, assistant_data(0, 1, id, text))
}

/// `tool/result` 的载荷。
pub fn tool_result_data(id: &str, call_id: &str, is_error: bool, text: &str) -> Value {
    let mut message = json!({
        "id": id,
        "role": "tool",
        "content": [{ "type": "text", "text": text }],
        "source": { "kind": "tool", "callId": call_id },
        "toolCallId": call_id
    });
    if is_error {
        message["isError"] = json!(true);
    }
    json!({ "turn": 0, "step": 1, "message": message })
}

/// 一条 `tool/result` append 事件。
pub fn tool_result_event(seq: u64, id: &str, call_id: &str, text: &str) -> Value {
    append_event(
        "tool/result",
        seq,
        tool_result_data(id, call_id, false, text),
    )
}

/// `request/header` 的最小合法载荷（无 tools / 无 adapterDefaults；`reason = initial`）。
pub fn request_header_data(provider: &str, model: &str) -> Value {
    json!({
        "header": { "config": { "provider": provider, "model": model } },
        "reason": "initial"
    })
}

/// `request/context` 的最小合法载荷。
pub fn request_context_data() -> Value {
    json!({ "provider": "p", "model": "m" })
}

/// `image/offload` 的载荷（需要消息投影的事件类型；本单元零个内置定义）。
pub fn image_offload_data(target_seq: u64, text: &str) -> Value {
    json!({ "targetSeq": target_seq, "text": text })
}

/// 便捷断言：事件的下标与 seq 一致。
pub fn assert_seq(event: &SessionEvent, expected: u64) {
    assert_eq!(event.seq, SessionSeq::new(expected));
    assert_eq!(event.time, UnixMillis::new(TIME));
}

/// 测试用的 `image/offload` 投影定义（只给用例用；本单元**零个**内置定义）：
/// 把 `data.targetSeq` 指向的既有节点的文本换成 `data.text`，不改节点成员。
pub struct OffloadProjection;

impl SessionMessageProjection for OffloadProjection {
    fn type_name(&self) -> &str {
        "image/offload"
    }

    fn project(
        &self,
        event: &SessionEvent,
        ctx: &ProjectionContext<'_>,
    ) -> Result<MessageUpdates, DshError> {
        let data = event.data_json();
        let target = SessionSeq::new(data["targetSeq"].as_u64().expect("targetSeq"));
        let text = data["text"].as_str().expect("text").to_string();
        let source = ctx
            .event_at(target)
            .expect("projection context must expose the target node event");
        let mut message = (*derive_event_message(source, ctx.messages.get(&target))
            .expect("target node projects a message"))
        .clone();
        message.content = vec![ContentBlock::Text(TextBlock {
            text,
            extra: Default::default(),
        })];
        let mut updates = MessageUpdates::new();
        updates.insert(target, Rc::new(message));
        Ok(updates)
    }
}
