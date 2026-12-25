//! AC3：14 个核心 payload 的 wire 往返无损（camelCase 键 + 未知字段保留）。

mod support;

use dsh_core::session::EventPayload;
use serde_json::{json, Value};
use support::*;

/// 14 个核心事件各一份「接近真实」的 wire 形状（含未知字段），返回 (事件 JSON, 它的下标)。
fn core_wire_samples() -> Vec<(&'static str, Value, usize)> {
    let mut samples: Vec<(&'static str, Value, usize)> = Vec::new();

    samples.push((
        "turn/start",
        envelope("turn/start", 0, json!({ "turn": 3, "note": "kept" })),
        0,
    ));
    samples.push((
        "turn/end",
        envelope(
            "turn/end",
            0,
            json!({
                "turn": 3,
                "reason": {
                    "kind": "error",
                    "error": {
                        "message": "provider exploded",
                        "code": "E_PROVIDER",
                        "status": 503,
                        "providerRetryAfterMs": 1500,
                        "requestId": "req-1",
                        "traceId": "trace-1",
                        "offloadImages": 2,
                        "extraFailure": "kept"
                    },
                    "extraReason": true
                }
            }),
        ),
        0,
    ));
    samples.push((
        "step/start",
        envelope("step/start", 0, json!({ "turn": 3, "step": 2 })),
        0,
    ));
    samples.push((
        "step/end",
        envelope("step/end", 0, json!({ "turn": 3, "step": 2 })),
        0,
    ));
    samples.push((
        "user/message",
        append_event(
            "user/message",
            0,
            json!({
                "id": "u1",
                "role": "user",
                "content": [
                    { "type": "text", "text": "hi", "cache": true },
                    { "type": "audio", "src": "x.wav", "durationMs": 5 }
                ],
                "source": { "kind": "user", "note": "kept" },
                "meta": { "k": 1 }
            }),
        ),
        0,
    ));
    samples.push((
        "developer/message",
        append_event(
            "developer/message",
            1,
            json!({
                "turn": 0,
                "step": 0,
                "message": {
                    "id": "d1",
                    "role": "developer",
                    "content": [{ "type": "tool-addition", "toolName": "t1", "extraField": true }],
                    "source": { "kind": "tool-registry", "agent": "a" }
                },
                "headerSeq": 0,
                "note": "kept"
            }),
        ),
        1,
    ));
    samples.push((
        "system/message",
        append_event(
            "system/message",
            0,
            json!({
                "turn": 0,
                "step": 0,
                "message": {
                    "id": "s1",
                    "role": "system",
                    "content": [
                        { "type": "text", "text": "sys", "cache": true },
                        { "type": "text", "text": "notice" }
                    ],
                    "source": {
                        "kind": "system-prompt",
                        "complete": true,
                        "sections": [
                            { "name": "core", "state": "active", "order": 0, "contentIndex": 0, "noticeIndex": [1] }
                        ]
                    }
                }
            }),
        ),
        0,
    ));
    samples.push((
        "assistant/message",
        append_event(
            "assistant/message",
            0,
            json!({
                "turn": 0,
                "step": 1,
                "message": {
                    "id": "a1",
                    "role": "assistant",
                    "content": [
                        { "type": "reasoning", "text": "think" },
                        { "type": "text", "text": "answer" },
                        { "type": "tool-call", "id": "c1", "name": "read_file", "arguments": "{}" }
                    ],
                    "source": { "kind": "model", "provider": "p", "model": "m", "replayState": { "r": 1 } }
                },
                "stream": [{ "type": "block-start", "index": 0, "blockType": "text" }],
                "usage": {
                    "inputTokens": 10,
                    "outputTokens": 5,
                    "totalTokens": 15,
                    "cacheReadTokens": 2,
                    "cacheWriteTokens": 0,
                    "reasoningTokens": 1,
                    "speed": "fast"
                },
                "interrupted": true,
                "extraTop": "kept"
            }),
        ),
        0,
    ));
    samples.push((
        "assistant/attempt",
        envelope(
            "assistant/attempt",
            0,
            json!({
                "turn": 0,
                "step": 1,
                "stream": [{ "type": "usage", "usage": { "inputTokens": 1, "outputTokens": 2 } }]
            }),
        ),
        0,
    ));
    samples.push((
        "tool/call",
        envelope(
            "tool/call",
            0,
            json!({
                "turn": 0,
                "step": 1,
                "callId": "c1",
                "name": "read_file",
                "arguments": "{\"path\":\"a\"}",
                "extraField": 1
            }),
        ),
        0,
    ));
    samples.push((
        "tool/result",
        append_event(
            "tool/result",
            0,
            json!({
                "turn": 0,
                "step": 1,
                "message": {
                    "id": "t1",
                    "role": "tool",
                    "content": [{ "type": "text", "text": "ok" }],
                    "source": { "kind": "tool", "callId": "c1" },
                    "toolCallId": "c1",
                    "isError": true
                },
                "error": { "name": "ToolFailed", "code": "E_TOOL", "reason": "nope", "extra": 1 },
                "meta": { "card": "diff" },
                "unknown": true
            }),
        ),
        0,
    ));
    samples.push((
        "request/header",
        envelope(
            "request/header",
            0,
            json!({
                "header": {
                    "config": {
                        "provider": "p",
                        "model": "m",
                        "reasoningEffort": "high",
                        "temperature": 0.2,
                        "maxTokens": 1024,
                        "stop": ["END"],
                        "extraCfg": "kept"
                    },
                    "adapterDefaults": { "reasoningEffort": true, "maxTokens": true },
                    "tools": [
                        {
                            "name": "t1",
                            "description": "d",
                            "parameters": { "type": "object" },
                            "deferLoading": true,
                            "cacheControl": "ephemeral"
                        }
                    ],
                    "headerExtra": "kept"
                },
                "reason": "change",
                "startsSeries": true,
                "dataExtra": 1
            }),
        ),
        0,
    ));
    samples.push((
        "request/context",
        envelope(
            "request/context",
            0,
            json!({
                "provider": "p",
                "model": "m",
                "contextWindow": 128000,
                "systemPromptUpdate": "in-history",
                "extraField": { "a": 1 }
            }),
        ),
        0,
    ));
    samples.push((
        "session/end-seed",
        envelope(
            "session/end-seed",
            0,
            json!({ "inherited": true, "note": "cut" }),
        ),
        0,
    ));

    samples
}

fn assert_wire_roundtrip() {
    let samples = core_wire_samples();
    let names: Vec<&str> = samples.iter().map(|(name, _, _)| *name).collect();
    assert_eq!(names.len(), 14, "14 个核心 payload 各一份样本");
    let expected_names = [
        "turn/start",
        "turn/end",
        "step/start",
        "step/end",
        "user/message",
        "developer/message",
        "system/message",
        "assistant/message",
        "assistant/attempt",
        "tool/call",
        "tool/result",
        "request/header",
        "request/context",
        "session/end-seed",
    ];
    for name in expected_names {
        assert!(names.contains(&name), "样本里缺核心类型 {name}");
    }
    for (name, value, index) in samples {
        let event = parse(&value, index);
        assert_eq!(event.type_name(), name, "{name} 的名字由变体决定");
        assert!(
            matches!(event.payload, EventPayload::Core(_)),
            "{name} 必须落成强类型核心载荷"
        );
        let wire = event.to_json();
        assert_eq!(wire, value, "{name} 的 wire 往返必须无损（含未知字段保留）");
        // 再解一次，确认稳定性（两次往返相等）。
        let again = parse(&wire, index);
        assert_eq!(again, event, "{name} 二次解析必须一致");
    }
}

/// P101-B11：14 个核心 payload 的 wire 往返无损。
#[test]
fn p101_b11_core_payload_roundtrip() {
    assert_wire_roundtrip();
}

/// AC3：14 个核心 payload 经 serde_json 往返无损（含未知字段保留）。
#[test]
fn p1_01_ac3_core_payload_wire_roundtrip() {
    assert_wire_roundtrip();

    // 未知字段确实落在结构化载荷里（不是被丢掉后再补回来的）。
    let samples = core_wire_samples();
    let header_value = &samples
        .iter()
        .find(|(name, _, _)| *name == "request/header")
        .expect("sample exists")
        .1;
    let header_event = parse(header_value, 0);
    let EventPayload::Core(dsh_core::session::CoreEvent::RequestHeader(payload)) =
        &header_event.payload
    else {
        panic!("request/header must parse into its core payload");
    };
    assert_eq!(
        payload.header.config.extra.get("extraCfg"),
        Some(&json!("kept"))
    );
    assert_eq!(
        payload.header.extra.get("headerExtra"),
        Some(&json!("kept"))
    );
    assert_eq!(
        payload.header.tools.as_ref().unwrap()[0]
            .extra
            .get("cacheControl"),
        Some(&json!("ephemeral"))
    );
    assert_eq!(payload.header.config.temperature, Some(json!(0.2)));
    assert_eq!(payload.header.config.max_tokens, Some(json!(1024)));

    // 消息里的未知内容块原样保留（`other` 块透传）。
    let user_value = &samples
        .iter()
        .find(|(name, _, _)| *name == "user/message")
        .expect("sample exists")
        .1;
    let user_event = parse(user_value, 0);
    let EventPayload::Core(dsh_core::session::CoreEvent::UserMessage(message)) =
        &user_event.payload
    else {
        panic!("user/message must parse into its core payload");
    };
    assert_eq!(message.id.as_str(), "u1");
    assert_eq!(message.extra.get("meta"), Some(&json!({ "k": 1 })));
    assert!(matches!(
        message.content.get(1),
        Some(dsh_core::values::ContentBlock::Other(value)) if value == &json!({ "type": "audio", "src": "x.wav", "durationMs": 5 })
    ));

    // 非核心的已知类型按不透明载荷原样往返（词表里的 50 个 + retired 4 个走这条）。
    let opaque = envelope(
        "todo/write",
        0,
        json!({ "items": [{ "id": "t1", "status": "open" }], "unknown": [1, 2, null] }),
    );
    let event = parse(&opaque, 0);
    assert!(matches!(event.payload, EventPayload::Opaque { .. }));
    assert_eq!(event.to_json(), opaque);
}
