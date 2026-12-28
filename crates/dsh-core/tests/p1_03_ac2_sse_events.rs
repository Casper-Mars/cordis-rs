//! P1-03 / T4 的 SSE 分帧 / 翻译 / replay / 失败归一路径（账本 P103-B18–B24 + B27 + B28）。
//!
//! 逐组对应上游 `packages/llm/llm-deepseek/tests/stream.spec.ts` 的 11 组用例（含 15 条事件序违规与
//! 4 条工具参数负例）、`serialize.spec.ts` 的 replay 降级表，以及 `transport.spec` 那三张表
//! （状态码 15 格 / 身份 5 条 / `Retry-After` 3 条）。序列化与拒绝面在 `tests/p103_request_wire.rs`。

mod support;

use dsh_core::llm::assembler::BlockAssembler;
use dsh_core::llm::{LlmError, LlmFailureCode, StreamChunk};
use dsh_core::llm_deepseek::sse::{frames, SseFramer};
use dsh_core::llm_deepseek::translate::translate;
use dsh_core::llm_deepseek::{
    provider_error, read_replay, replay_state, response_identity, retry_after_ms, DeepSeekAdapter,
    ReplayBlock, ResponseIdentity,
};
use serde_json::{json, Value};
use support::deepseek::*;

/// 空身份（大多数翻译用例不带响应头）。
fn no_identity() -> ResponseIdentity {
    ResponseIdentity::empty()
}

/// 翻译一串事件：回（chunk 列表, 结果）。
fn run(events: &[Value]) -> (Vec<StreamChunk>, Result<(), LlmError>) {
    let mut sink = VecSink::default();
    let result = translate(events, MODEL, &no_identity(), &mut sink);
    (sink.chunks, result)
}

/// 翻译一串事件并要求成功，回 chunk 列表。
fn chunks_of(events: &[Value]) -> Vec<StreamChunk> {
    let (chunks, result) = run(events);
    result.unwrap_or_else(|err| panic!("expected a successful translation, got: {err}"));
    chunks
}

/// 翻译一串事件并要求被拒，回错误。
fn reject(events: &[Value]) -> LlmError {
    match run(events) {
        (_, Ok(())) => panic!("expected a rejection, got chunks: {:?}", chunks_of(events)),
        (_, Err(err)) => err,
    }
}

/// 把所有 chunk 推给装配器，回装配结果（块 / replay / usage / finish）。
fn assemble(chunks: &[StreamChunk]) -> (Vec<dsh_core::values::ContentBlock>, Value, Value) {
    let mut assembler = BlockAssembler::new();
    for chunk in chunks {
        assembler.push(chunk.clone());
    }
    let blocks = assembler.blocks().expect("assembled blocks");
    let replay =
        serde_json::to_value(assembler.replay_state().expect("replay state")).expect("replay json");
    let usage = serde_json::to_value(assembler.usage()).expect("usage json");
    (blocks, replay, usage)
}

/// 一个 text 块事件 / delta / stop 的两件套（上游 `textEvents[1..4]`）。
fn text_block_events(index: u64) -> Vec<Value> {
    vec![
        json!({ "type": "content_block_start", "index": index, "content_block": { "type": "text", "text": "" } }),
        json!({ "type": "content_block_delta", "index": index, "delta": { "type": "text_delta", "text": "Hello 世界" } }),
        json!({ "type": "content_block_stop", "index": index }),
    ]
}

#[test]
fn p103_b18_sse_framing() {
    // ---- 逐字节喂与整块喂结果相等；注释心跳与 ping 都算活动；BOM 与 CRLF 都认 ----
    let mut events = vec![json!({ "type": "ping" })];
    events.extend(text_events());
    let payload = format!(
        "\u{feff}: heartbeat\r\n\r\n{}",
        sse_text(&events).replace('\n', "\r\n")
    );
    let mut framer = SseFramer::new();
    let mut streamed: Vec<Value> = Vec::new();
    for byte in payload.as_bytes() {
        streamed.extend(framer.push(std::slice::from_ref(byte)).expect("frame"));
    }
    assert_eq!(streamed, frames(&payload).expect("whole frames"));
    assert_eq!(streamed, events, "事件逐条相等（ping 与 text 事件都在）");
    assert_eq!(
        framer.activity(),
        (text_events().len() + 2) as u64,
        "心跳注释 1 次 + ping 1 次 + text 事件 6 次"
    );
    // 多字节字符被字节切分也能拼回原文。
    let delta = streamed
        .iter()
        .find(|event| event.get("delta").is_some())
        .expect("text delta event");
    assert_eq!(delta["delta"]["text"], "Hello 世界");

    // ---- 注释不产出事件但刷新活动 ----
    let mut heartbeat = SseFramer::new();
    let produced = heartbeat
        .push(b": keep-alive\n\n: again\n\n")
        .expect("comments");
    assert!(produced.is_empty(), "注释不产事件");
    assert_eq!(heartbeat.activity(), 2, "两条注释各记一次活动");

    // ---- 未以空行结束的尾不刷出 ----
    let trimmed = sse_text(&text_events());
    let trimmed = trimmed.trim_end();
    let framed = frames(trimmed).expect("frames of the unterminated tail");
    assert_eq!(
        framed.len(),
        text_events().len() - 1,
        "末事件没有空行 ⇒ 不派发"
    );
    assert_eq!(
        reject(&framed).code(),
        &LlmFailureCode::StreamClosed,
        "缺 message_stop ⇒ STREAM_CLOSED"
    );

    // ---- 多行 data 用换行拼接成一条 ----
    let multiline = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":\ndata: {\"usage\":{\"input_tokens\":12,\"output_tokens\":1}}}\n\n";
    let parsed = frames(multiline).expect("multi-line data");
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0]["type"], "message_start");
    assert_eq!(parsed[0]["message"]["usage"]["input_tokens"], 12);
}

#[test]
fn p103_b19_sse_malformed() {
    // ---- 4 类畸形（坏 JSON / 非对象 / 事件名与 data.type 不符 / 没有 type） ----
    for text in [
        "data: not-json\n\n",
        "data: []\n\n",
        "event: ping\ndata: {\"type\":\"other\"}\n\n",
        "data: {}\n\n",
    ] {
        let error =
            frames(text).expect_err(&format!("expected a malformed SSE rejection: {text:?}"));
        assert_eq!(
            error.code(),
            &LlmFailureCode::MalformedResponse,
            "input {text:?}"
        );
    }
    // 坏 JSON 与类型不符的消息点名原因。
    let error = frames("data: not-json\n\n").unwrap_err();
    assert!(
        error.message().contains("invalid JSON"),
        "{}",
        error.message()
    );
    let error = frames("event: ping\ndata: {\"type\":\"other\"}\n\n").unwrap_err();
    assert!(
        error.message().contains("event type mismatch"),
        "{}",
        error.message()
    );
    let error = frames("data: []\n\n").unwrap_err();
    assert!(
        error.message().contains("expected a JSON object"),
        "{}",
        error.message()
    );

    // ---- in-band error 走失败分类（无状态码）：overloaded_error ⇒ SERVER ----
    let error = frames(&sse_text(&[json!({
        "type": "error",
        "error": { "type": "overloaded_error", "message": "busy" }
    })]))
    .unwrap_err();
    assert_eq!(error.code(), &LlmFailureCode::Server);
    assert_eq!(error.message(), "busy");
    // in-band 的认证失败同样分类（没有状态码也能认出 AUTH）。
    let error = frames(&sse_text(&[json!({
        "type": "error",
        "error": { "type": "authentication_error", "message": "no key" }
    })]))
    .unwrap_err();
    assert_eq!(error.code(), &LlmFailureCode::Auth);

    // ---- 合法但未知的事件类型留给翻译层忽略（分帧层不拒） ----
    let parsed =
        frames("data: {\"type\":\"future_event\"}\n\n").expect("unknown type passes framing");
    assert_eq!(parsed, vec![json!({ "type": "future_event" })]);
}
#[test]
fn p103_b20_translate_blocks() {
    // ---- 起始块里已经带着文本：不靠 delta，直接发一条 text-delta ----
    let initial_text = vec![
        start_event(),
        json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "text", "text": "initial" } }),
        json!({ "type": "content_block_stop", "index": 0 }),
    ];
    let mut initial_events = initial_text;
    initial_events.extend(end_events("end_turn"));
    let chunks = chunks_of(&initial_events);
    assert!(
        chunks.contains(&StreamChunk::TextDelta {
            index: 0,
            text: "initial".to_string(),
        }),
        "起始文本非空 ⇒ 直接一条 text-delta: {chunks:?}"
    );

    // ---- 先见块 + 原始 tool JSON + 累计 usage 都在 finish 之前（上游 stream.spec 第二组） ----
    let mut events = vec![json!({
        "type": "message_start",
        "message": {
            "id": "msg_1", "model": MODEL,
            "usage": { "input_tokens": 12, "output_tokens": 1, "cache_read_input_tokens": 30, "cache_creation_input_tokens": 7 }
        }
    })];
    events.push(json!({ "type": "content_block_start", "index": 4, "content_block": { "type": "thinking", "thinking": "first", "signature": "" } }));
    events.push(json!({ "type": "content_block_delta", "index": 4, "delta": { "type": "thinking_delta", "thinking": " thought" } }));
    events.push(json!({ "type": "content_block_delta", "index": 4, "delta": { "type": "signature_delta", "signature": "sig" } }));
    events.push(json!({ "type": "content_block_delta", "index": 4, "delta": { "type": "signature_delta", "signature": "nature" } }));
    events.push(json!({ "type": "content_block_stop", "index": 4 }));
    events.push(json!({ "type": "content_block_start", "index": 9, "content_block": { "type": "tool_use", "id": "call_1", "name": "read", "input": {} } }));
    events.push(json!({ "type": "content_block_delta", "index": 9, "delta": { "type": "input_json_delta", "partial_json": "{\"path\":" } }));
    events.push(json!({ "type": "content_block_delta", "index": 9, "delta": { "type": "input_json_delta", "partial_json": " \"a\"}" } }));
    events.push(json!({ "type": "content_block_stop", "index": 9 }));
    events.push(json!({ "type": "message_delta", "delta": {}, "usage": { "output_tokens": 3 } }));
    events.extend(end_events("tool_use"));

    let chunks = chunks_of(&events);
    let (blocks, replay, _usage) = assemble(&chunks);
    assert_eq!(
        serde_json::to_value(&blocks).expect("blocks json"),
        json!([
            { "type": "reasoning", "text": "first thought" },
            { "type": "tool-call", "id": "call_1", "name": "read", "arguments": "{\"path\": \"a\"}" },
        ]),
        "块按首见序号装配；tool 参数是分片拼出来的原文"
    );
    // usage 在 finish 之前（倒数第二个 chunk）。
    let usage_chunk = &chunks[chunks.len() - 2];
    assert_eq!(
        serde_json::to_value(usage_chunk).expect("usage chunk json"),
        json!({
            "type": "usage",
            "usage": {
                "inputTokens": 12, "outputTokens": 5,
                "cacheReadTokens": 30, "cacheWriteTokens": 7, "totalTokens": 54
            }
        })
    );
    // finish 带 replayState（signature 只进 replay，不发 chunk）。
    let finish_chunk = chunks.last().expect("finish chunk");
    let finish_json = serde_json::to_value(finish_chunk).expect("finish json");
    assert_eq!(finish_json["type"], "finish");
    assert_eq!(finish_json["reason"], json!({ "kind": "tool-calls" }));
    assert_eq!(
        finish_json["replayState"]["blocks"],
        json!([{ "type": "reasoning", "signature": "signature" }, { "type": "tool-call" }]),
        "两段 signature_delta 拼成 'signature'，只进 replay"
    );
    assert_eq!(
        finish_json["replayState"]["response"],
        json!({ "kind": "deepseek-messages", "version": 1, "model": MODEL })
    );
    // block-start 的 index 是首见序号（[0, 1]，不是线上 index 4 / 9）。
    let starts: Vec<u32> = chunks
        .iter()
        .filter_map(|chunk| match chunk {
            StreamChunk::BlockStart { index, .. } => Some(*index),
            _ => None,
        })
        .collect();
    assert_eq!(starts, vec![0, 1]);
    // signature_delta 不发 chunk：没有任何 chunk 的文本是 sig / nature。
    let leaked: Vec<&StreamChunk> = chunks
        .iter()
        .filter(|chunk| {
            let text = serde_json::to_string(chunk).unwrap_or_default();
            text.contains("\"sig\"") || text.contains("\"nature\"")
        })
        .collect();
    assert!(
        leaked.is_empty(),
        "signature 不该出现在 chunk 里: {leaked:?}"
    );
    // tool 块先发一条带 name 的空 argumentsDelta。
    let first_tool_delta = chunks
        .iter()
        .find_map(|chunk| match chunk {
            StreamChunk::ToolCallDelta {
                name,
                arguments_delta,
                ..
            } if name.is_some() => Some((name.clone(), arguments_delta.clone())),
            _ => None,
        })
        .expect("initial tool delta");
    assert_eq!(
        first_tool_delta,
        (Some("read".to_string()), String::new()),
        "tool 块先发带 name 的空 delta"
    );
    // replay 块数与发出的块对齐。
    assert_eq!(replay["blocks"].as_array().map(Vec::len), Some(2));

    // ---- 起始块自带 tool input、后面没有 JSON delta 时按原 input 落 arguments ----
    for input in [json!({}), json!({ "key": "initial" })] {
        let mut events = vec![
            start_event(),
            json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "tool_use", "id": "a", "name": "read", "input": input.clone() } }),
            json!({ "type": "content_block_stop", "index": 0 }),
        ];
        events.extend(end_events("tool_use"));
        let chunks = chunks_of(&events);
        let (blocks, _, _) = assemble(&chunks);
        assert_eq!(
            serde_json::to_value(&blocks[0]).expect("block json"),
            json!({ "type": "tool-call", "id": "a", "name": "read", "arguments": input.to_string() }),
            "input {input} 落 arguments（字面量按 serde_json 键序出：多键 input 与上游插入序可能不同，已登记偏差）"
        );
    }

    // ---- 只有签名的 thinking 保留；max-tokens 截断的 tool 连同它的 replay 条目一起被裁 ----
    let mut events = vec![
        start_event(),
        json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "thinking", "thinking": "" } }),
        json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "signature_delta", "signature": "opaque" } }),
        json!({ "type": "content_block_stop", "index": 0 }),
        json!({ "type": "content_block_start", "index": 1, "content_block": { "type": "tool_use", "id": "a", "name": "read", "input": {} } }),
        json!({ "type": "content_block_delta", "index": 1, "delta": { "type": "input_json_delta", "partial_json": "{" } }),
        json!({ "type": "content_block_stop", "index": 1 }),
    ];
    events.extend(end_events("max_tokens"));
    let chunks = chunks_of(&events);
    let (blocks, replay, _usage) = assemble(&chunks);
    assert_eq!(
        serde_json::to_value(&blocks).expect("blocks json"),
        json!([{ "type": "reasoning", "text": "" }]),
        "max-tokens 裁掉 tool-call 块"
    );
    assert_eq!(
        replay["blocks"],
        json!([{ "type": "reasoning", "signature": "opaque" }]),
        "replay 条目与块同步裁剪"
    );

    // ---- index 走 JS 安全整数语义：整值浮点（0.0）也认（上游 Number.isSafeInteger 同） ----
    let mut float_index = vec![
        start_event(),
        json!({ "type": "content_block_start", "index": 0.0, "content_block": { "type": "text", "text": "" } }),
        json!({ "type": "content_block_delta", "index": 0.0, "delta": { "type": "text_delta", "text": "float" } }),
        json!({ "type": "content_block_stop", "index": 0.0 }),
    ];
    float_index.extend(end_events("end_turn"));
    let chunks = chunks_of(&float_index);
    let (blocks, _, _) = assemble(&chunks);
    assert_eq!(
        serde_json::to_value(&blocks).expect("blocks json"),
        json!([{ "type": "text", "text": "float" }]),
        "index 0.0 按安全整数 0 处理"
    );
}

#[test]
fn p103_b21_translate_usage() {
    // ---- 两条字段覆盖各一条 + totalTokens = 四桶之和 ----
    let mut events = vec![json!({
        "type": "message_start",
        "message": {
            "id": "msg_1", "model": MODEL,
            "usage": { "input_tokens": 12, "output_tokens": 1, "cache_read_input_tokens": 30, "cache_creation_input_tokens": 7 }
        }
    })];
    events.extend(text_block_events(0).into_iter().collect::<Vec<_>>());
    events.push(json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" }, "usage": { "output_tokens": 5 } }));
    events.push(json!({ "type": "message_stop" }));
    let chunks = chunks_of(&events);
    let usage = chunks
        .iter()
        .find_map(|chunk| match chunk {
            StreamChunk::Usage { usage } => Some(usage.clone()),
            _ => None,
        })
        .expect("usage chunk");
    assert_eq!(
        usage.input_tokens, 12,
        "message_delta 只给 output_tokens 时不覆盖输入"
    );
    assert_eq!(
        usage.output_tokens, 5,
        "message_delta 按字段覆盖 output_tokens"
    );
    assert_eq!(usage.cache_read_tokens, Some(30));
    assert_eq!(usage.cache_write_tokens, Some(7));
    // 12 + 5 + 30 + 7 = 54（与上游同一条用例的数）。
    assert_eq!(usage.total_tokens, Some(54));

    // message_delta 给 input_tokens 时覆盖 message_start 的值。
    let mut events = vec![start_event()];
    events.extend(text_block_events(0));
    events.push(json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" }, "usage": { "input_tokens": 20, "output_tokens": 5 } }));
    events.push(json!({ "type": "message_stop" }));
    let chunks = chunks_of(&events);
    let usage = chunks
        .iter()
        .find_map(|chunk| match chunk {
            StreamChunk::Usage { usage } => Some(usage.clone()),
            _ => None,
        })
        .expect("usage chunk");
    assert_eq!(
        usage.input_tokens, 20,
        "message_delta 的 input_tokens 覆盖前面的值"
    );
    assert_eq!(usage.total_tokens, Some(25));

    // ---- 负数 / 非整数 / 非数字 ⇒ MALFORMED_RESPONSE（消息点名那个字段） ----
    for (usage, field) in [
        (json!({ "input_tokens": -1 }), "input_tokens"),
        (json!({ "input_tokens": 1.5 }), "input_tokens"),
        (json!({ "output_tokens": "5" }), "output_tokens"),
        (
            json!({ "cache_read_input_tokens": -3 }),
            "cache_read_input_tokens",
        ),
    ] {
        let events = vec![
            start_event(),
            json!({ "type": "message_delta", "delta": {}, "usage": usage.clone() }),
        ];
        let error = reject(&events);
        assert_eq!(error.code(), &LlmFailureCode::MalformedResponse);
        assert!(
            error.message().contains(&format!("invalid {field}")),
            "usage {usage} ⇒ 消息要点名 {field}: {}",
            error.message()
        );
    }
    // message_start 里的 usage 同样校验。
    let error = reject(&[json!({
        "type": "message_start",
        "message": { "id": "msg_1", "usage": { "input_tokens": -1 } }
    })]);
    assert_eq!(error.code(), &LlmFailureCode::MalformedResponse);
    assert!(error.message().contains("invalid input_tokens"));

    // ---- 整值浮点的 usage（12.0 / 5.0）按安全整数收（上游 Number.isSafeInteger 同），非整数仍拒 ----
    let mut float_usage = vec![json!({
        "type": "message_start",
        "message": { "id": "msg_1", "model": MODEL, "usage": { "input_tokens": 12.0, "output_tokens": 1.0 } }
    })];
    float_usage.extend(text_block_events(0));
    float_usage.push(json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" }, "usage": { "output_tokens": 5.0 } }));
    float_usage.push(json!({ "type": "message_stop" }));
    let chunks = chunks_of(&float_usage);
    let usage = chunks
        .iter()
        .find_map(|chunk| match chunk {
            StreamChunk::Usage { usage } => Some(usage.clone()),
            _ => None,
        })
        .expect("usage chunk");
    assert_eq!(usage.input_tokens, 12, "12.0 按安全整数 12 收");
    assert_eq!(usage.output_tokens, 5, "5.0 按安全整数 5 收");
    assert_eq!(usage.total_tokens, Some(17));
}

#[test]
fn p103_b22_translate_settlement() {
    // ---- 4 条 stop reason 映射（外加前向兼容的未知事件被忽略） ----
    for (raw, expected) in [
        ("end_turn", json!({ "kind": "stop" })),
        ("stop_sequence", json!({ "kind": "stop" })),
        ("tool_use", json!({ "kind": "tool-calls" })),
        ("max_tokens", json!({ "kind": "max-tokens" })),
    ] {
        let mut events = vec![start_event(), json!({ "type": "future_event" })];
        events.extend(text_block_events(0));
        events.extend(end_events(raw));
        let chunks = chunks_of(&events);
        let finish = chunks.last().expect("finish chunk");
        let finish_json = serde_json::to_value(finish).expect("finish json");
        assert_eq!(finish_json["reason"], expected, "stop_reason {raw}");
        assert_eq!(finish_json["type"], "finish");
    }

    // ---- refusal：先报 usage 再失败，消息带 provider 的解释 ----
    let mut events = vec![
        start_event(),
        json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "text", "text": "" } }),
        json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": "Hello 世界" } }),
        json!({ "type": "content_block_stop", "index": 0 }),
    ];
    events.extend(end_events("refusal"));
    let (chunks, result) = run(&events);
    let error = result.expect_err("refusal must fail");
    assert_eq!(error.code(), &LlmFailureCode::ContentRefused);
    assert_eq!(
        serde_json::to_value(chunks.last().expect("last chunk")).expect("last chunk json"),
        json!({ "type": "usage", "usage": { "inputTokens": 12, "outputTokens": 5, "totalTokens": 17 } }),
        "被拒之前消耗的 token 先报 usage"
    );
    assert!(
        !chunks.iter().any(|chunk| chunk.is_finish()),
        "refusal 不发 finish"
    );
    let blocked = json!({
        "type": "message_delta",
        "delta": { "stop_reason": "refusal", "stop_details": { "type": "refusal", "explanation": "blocked: messages.1.content.0" } }
    });
    let error = reject(&[start_event(), blocked, json!({ "type": "message_stop" })]);
    assert_eq!(error.code(), &LlmFailureCode::ContentRefused);
    assert!(
        error.message().contains("blocked: messages.1.content.0"),
        "解释要进消息：{}",
        error.message()
    );

    // ---- 零块且 stop ⇒ EMPTY_RESPONSE ----
    let mut events = vec![start_event()];
    events.extend(end_events("end_turn"));
    let error = reject(&events);
    assert_eq!(error.code(), &LlmFailureCode::EmptyResponse);
    assert_eq!(error.message(), "DeepSeek Messages returned no content");

    // ---- 流在 message_stop 之前结束 ⇒ STREAM_CLOSED ----
    let mut events = text_events();
    events.pop();
    let error = reject(&events);
    assert_eq!(error.code(), &LlmFailureCode::StreamClosed);

    // ---- 不认识的响应块 ⇒ UNSUPPORTED_CONTENT ----
    let error = reject(&[
        start_event(),
        json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "redacted_thinking", "data": "x" } }),
    ]);
    assert_eq!(error.code(), &LlmFailureCode::UnsupportedContent);
    assert!(error
        .message()
        .contains("does not support response block redacted_thinking"));

    // ---- 15 条事件序违规 / 字段畸形（上游 stream.spec 的 each 表逐条） ----
    let start = || start_event();
    let text_start = || json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "text", "text": "" } });
    let text_stop = || json!({ "type": "content_block_stop", "index": 0 });
    let ordering: Vec<(&str, Vec<Value>)> = vec![
        ("重复 message_start", vec![start(), start()]),
        ("事件先于 message_start", vec![text_start()]),
        (
            "负的块 index",
            vec![
                start(),
                json!({ "type": "content_block_start", "index": -1, "content_block": { "type": "text", "text": "" } }),
            ],
        ),
        ("重复的块 index", vec![start(), text_start(), text_start()]),
        ("没有打开的块就 stop", vec![start(), text_stop()]),
        (
            "块闭合两次",
            vec![start(), text_start(), text_stop(), text_stop()],
        ),
        (
            "字段类型不对（text 是数字）",
            vec![
                start(),
                json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "text", "text": 2 } }),
            ],
        ),
        (
            "delta 类型与块类型不符",
            vec![
                start(),
                text_start(),
                json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "thinking_delta", "thinking": "bad" } }),
            ],
        ),
        (
            "未知 stop reason",
            vec![
                start(),
                json!({ "type": "message_delta", "delta": { "stop_reason": "mystery" } }),
            ],
        ),
        (
            "没有结算就 message_stop",
            vec![start(), json!({ "type": "message_stop" })],
        ),
        (
            "有未闭合的块",
            vec![
                start(),
                text_start(),
                json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" } }),
                json!({ "type": "message_stop" }),
            ],
        ),
        (
            "usage 负数",
            vec![
                start(),
                json!({ "type": "message_delta", "delta": {}, "usage": { "input_tokens": -1 } }),
            ],
        ),
        (
            "结算之后又开块",
            vec![
                start(),
                json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" } }),
                text_start(),
            ],
        ),
        (
            "tool 调用身份为空",
            vec![
                start(),
                json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "tool_use", "id": "", "name": "read", "input": {} } }),
            ],
        ),
        (
            "tool input 不是对象",
            vec![
                start(),
                json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "tool_use", "id": "x", "name": "read", "input": [] } }),
            ],
        ),
    ];
    assert_eq!(ordering.len(), 15, "上游 each 表共 15 行");
    for (label, events) in ordering {
        let error = reject(&events);
        assert_eq!(
            error.code(),
            &LlmFailureCode::MalformedResponse,
            "{label} 应归 MALFORMED_RESPONSE"
        );
    }
    // 两条更细的点名（与上游同句意）。
    assert!(reject(&[start(), start()])
        .message()
        .contains("duplicate message_start"));
    assert!(reject(&[text_start()])
        .message()
        .contains("event precedes message_start"));
    assert!(reject(&[start(), json!({ "type": "content_block_start", "index": -1, "content_block": { "type": "text", "text": "" } })])
        .message()
        .contains("invalid block index"));
    assert!(reject(&[
        start(),
        json!({ "type": "message_delta", "delta": { "stop_reason": "mystery" } })
    ])
    .message()
    .contains("unsupported stop reason mystery"));
    assert!(reject(&[start(), json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "tool_use", "id": "", "name": "read", "input": {} } })])
        .message()
        .contains("empty tool identity"));
}

#[test]
fn p103_b23_invalid_tool_arguments() {
    // ---- 上游 4 条：截断的 JSON / 单个花括号 / 数组 / null，逐条比消息（带工具名与收到的原文） ----
    for (partial_json, problem) in [
        ("{\"tasks\": [{\"id\": \"probe\"", "JSON"),
        ("{", "JSON"),
        ("[]", "Tool arguments must be a JSON object"),
        ("null", "Tool arguments must be a JSON object"),
    ] {
        let mut events = vec![
            start_event(),
            json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "tool_use", "id": "a", "name": "read", "input": {} } }),
            json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "input_json_delta", "partial_json": partial_json } }),
            json!({ "type": "content_block_stop", "index": 0 }),
        ];
        events.extend(end_events("tool_use"));
        let (chunks, result) = run(&events);
        let error = result.expect_err("closed tool arguments must be validated");
        assert_eq!(
            error.code(),
            &LlmFailureCode::InvalidToolArguments,
            "partial_json {partial_json:?}"
        );
        let message = error.message();
        assert!(
            message.starts_with("Tool call \"read\": "),
            "消息带工具名：{message}"
        );
        assert!(
            message.contains(problem),
            "partial_json {partial_json:?} 的消息要含 {problem:?}：{message}"
        );
        assert!(
            message.ends_with(&format!("\n\nReceived arguments:\n{partial_json}")),
            "消息带收到的原文：{message}"
        );
        // 不修模型输出：block-end 里的参数就是原文（分片拼出来）。
        let arguments = chunks.iter().find_map(|chunk| match chunk {
            StreamChunk::BlockEnd {
                block: dsh_core::values::ContentBlock::ToolCall(call),
                ..
            } => Some(call.arguments.clone()),
            _ => None,
        });
        assert_eq!(arguments.as_deref(), Some(partial_json), "参数保持原文");
    }

    // ---- max-tokens 截断下同一份输入不校验（残留的 tool 块会被装配器裁掉） ----
    for partial_json in ["{\"tasks\": [{\"id\": \"probe\"", "{", "[]", "null"] {
        let mut events = vec![
            start_event(),
            json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "tool_use", "id": "a", "name": "read", "input": {} } }),
            json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "input_json_delta", "partial_json": partial_json } }),
            json!({ "type": "content_block_stop", "index": 0 }),
        ];
        events.extend(end_events("max_tokens"));
        let chunks = chunks_of(&events);
        let (blocks, replay, _usage) = assemble(&chunks);
        assert!(
            blocks.is_empty(),
            "max-tokens 下 tool 块被裁掉：{partial_json:?} ⇒ {:?}",
            serde_json::to_value(&blocks)
        );
        assert_eq!(replay["blocks"], json!([]), "replay 条目同步裁剪");
    }
}
#[test]
fn p103_b24_replay_state() {
    // ---- 信封形状：deepseek-messages v1 + 按块对齐的元数据 ----
    let envelope = replay_state(
        MODEL,
        &[
            ReplayBlock::new("text"),
            ReplayBlock {
                block_type: "reasoning".to_string(),
                signature: Some("sig".to_string()),
            },
            ReplayBlock::new("tool-call"),
        ],
    );
    assert_eq!(
        serde_json::to_value(&envelope).expect("envelope json"),
        json!({
            "response": { "kind": "deepseek-messages", "version": 1, "model": MODEL },
            "blocks": [
                { "type": "text" },
                { "type": "reasoning", "signature": "sig" },
                { "type": "tool-call" },
            ],
        })
    );

    // ---- 11 条不可用的信封：每条都降级（回调恰好一次）并回「无 replay」 ----
    let unusable = vec![
        json!(null),
        json!([]),
        json!({ "response": null, "blocks": [] }),
        json!({ "response": { "kind": "other", "version": 1 }, "blocks": [] }),
        json!({ "response": { "kind": "deepseek-messages", "version": 2 }, "blocks": [] }),
        json!({ "response": { "kind": "deepseek-messages", "version": 1, "model": "wrong" }, "blocks": [] }),
        json!({ "response": { "kind": "deepseek-messages", "version": 1, "model": MODEL }, "blocks": [] }),
        json!({ "response": { "kind": "deepseek-messages", "version": 1, "model": MODEL }, "blocks": null }),
        json!({ "response": { "kind": "deepseek-messages", "version": 1, "model": MODEL }, "blocks": [null] }),
        json!({ "response": { "kind": "deepseek-messages", "version": 1, "model": MODEL }, "blocks": [{ "type": "tool-call" }] }),
        json!({ "response": { "kind": "deepseek-messages", "version": 1, "model": MODEL }, "blocks": [{ "type": "reasoning", "signature": 3 }] }),
    ];
    assert_eq!(unusable.len(), 11, "上游 serialize.spec 的降级表共 11 行");
    for state in unusable {
        let message = assistant_with_replay(vec![reasoning("think")], Some(state.clone()));
        let mut degrades: Vec<String> = Vec::new();
        let replay = read_replay(&message, MODEL, &mut |reason| {
            degrades.push(reason.to_string())
        });
        assert!(replay.is_none(), "不可用的信封要降级：{state}");
        assert_eq!(degrades.len(), 1, "降级回调恰好一次：{state}");
        assert!(
            degrades[0].starts_with("DeepSeek Messages "),
            "降级原因要点名协议层：{state} ⇒ {}",
            degrades[0]
        );
    }

    // ---- 跨模型丢弃不报错、不调回调；同模型可用 ----
    let message = assistant_with_replay(
        vec![reasoning("think")],
        Some(replay_json(MODEL, &[("reasoning", Some("sig"))])),
    );
    let mut degrades: Vec<String> = Vec::new();
    assert!(
        read_replay(&message, "different-model", &mut |reason| degrades
            .push(reason.to_string()))
        .is_none()
    );
    assert!(degrades.is_empty(), "跨模型不报错：{degrades:?}");
    assert_eq!(
        read_replay(&message, MODEL, &mut |reason| degrades
            .push(reason.to_string())),
        Some(vec![ReplayBlock {
            block_type: "reasoning".to_string(),
            signature: Some("sig".to_string()),
        }])
    );
    assert!(degrades.is_empty());

    // ---- signature 只在 reasoning 上合法 ----
    let message = assistant_with_replay(
        vec![text("answer")],
        Some(replay_json(MODEL, &[("text", Some("x"))])),
    );
    let mut degrades: Vec<String> = Vec::new();
    assert!(read_replay(&message, MODEL, &mut |reason| degrades
        .push(reason.to_string()))
    .is_none());
    assert_eq!(
        degrades,
        vec!["DeepSeek Messages replay: invalid signature".to_string()]
    );

    // ---- 块数不符：降级原因点名 block count mismatch ----
    let message = assistant_with_replay(
        vec![reasoning("a"), reasoning("b")],
        Some(replay_json(MODEL, &[("reasoning", None)])),
    );
    let mut degrades: Vec<String> = Vec::new();
    assert!(read_replay(&message, MODEL, &mut |reason| degrades
        .push(reason.to_string()))
    .is_none());
    assert_eq!(
        degrades,
        vec!["DeepSeek Messages replay: block count mismatch".to_string()]
    );

    // ---- 不是 model 来源的消息（user）没有信封：静悄悄回「无 replay」 ----
    let mut degrades: Vec<String> = Vec::new();
    assert!(read_replay(&user("hello"), MODEL, &mut |reason| degrades
        .push(reason.to_string()))
    .is_none());
    assert!(degrades.is_empty());
}

/// 一组响应头（名字与值）。
fn headers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

#[test]
fn p103_b27_provider_error_classification() {
    use dsh_core::llm::LlmFailure;

    // ---- 状态码 / 错误类型 15 格（上游 stream.spec 的表 + 只带 code 的那条） ----
    let cells: Vec<(Option<u16>, Value, LlmFailureCode)> = vec![
        (Some(401), json!({}), LlmFailureCode::Auth),
        (Some(403), json!({}), LlmFailureCode::Auth),
        (Some(402), json!({}), LlmFailureCode::Quota),
        (Some(429), json!({}), LlmFailureCode::RateLimit),
        (Some(400), json!({}), LlmFailureCode::InvalidRequest),
        (Some(413), json!({}), LlmFailureCode::InvalidRequest),
        (Some(503), json!({}), LlmFailureCode::Server),
        (Some(404), json!({}), LlmFailureCode::HttpStatus(404)),
        (
            None,
            json!({ "type": "authentication_error" }),
            LlmFailureCode::Auth,
        ),
        (
            None,
            json!({ "type": "rate_limit_error" }),
            LlmFailureCode::RateLimit,
        ),
        (
            None,
            json!({ "type": "invalid_request_error" }),
            LlmFailureCode::InvalidRequest,
        ),
        (None, json!({}), LlmFailureCode::Server),
        (
            Some(400),
            json!({ "message": "maximum context length exceeded" }),
            LlmFailureCode::ContextWindowExceeded,
        ),
        (
            Some(400),
            json!({ "message": "insufficient balance" }),
            LlmFailureCode::Quota,
        ),
        (
            Some(400),
            json!({ "code": "insufficient_balance" }),
            LlmFailureCode::Quota,
        ),
    ];
    for (status, error, code) in cells {
        let failure = provider_error(&json!({ "error": error }), status, &[]);
        assert_eq!(failure.code(), &code, "status {status:?} / error {error}");
    }
    // 几条补充：permission_error / api_error / overloaded_error / 5xx。
    for (status, error, code) in [
        (
            Some(401),
            json!({ "type": "permission_error" }),
            LlmFailureCode::Auth,
        ),
        (None, json!({ "type": "api_error" }), LlmFailureCode::Server),
        (
            None,
            json!({ "type": "overloaded_error" }),
            LlmFailureCode::Server,
        ),
        (Some(500), json!({}), LlmFailureCode::Server),
    ] {
        assert_eq!(
            provider_error(&json!({ "error": error }), status, &[]).code(),
            &code,
            "status {status:?} / error {error}"
        );
    }
    // 消息缺省句式：没有 error.message 时点名状态码（in-band 时是 stream error）。
    assert_eq!(
        provider_error(&json!({}), Some(404), &[]).message(),
        "DeepSeek Messages request failed (404)"
    );
    assert_eq!(
        provider_error(&Value::Null, None, &[]).message(),
        "DeepSeek Messages request failed (stream error)"
    );

    // ---- Retry-After 三条：数字 / HTTP-date / 非法 ----
    let error = provider_error(
        &Value::Null,
        Some(429),
        &headers(&[("retry-after", "2"), ("request-id", "r1")]),
    );
    assert_eq!(error.failure().request_id.as_deref(), Some("r1"));
    assert_eq!(error.failure().provider_retry_after_ms, Some(2000));
    assert_eq!(
        retry_after_ms(&headers(&[("retry-after", "2")])),
        Some(2000.0)
    );
    // HTTP-date：未来时间 ⇒ 正数；过去时间与非法值 ⇒ 不出值。
    let future = provider_error(
        &json!({}),
        Some(503),
        &headers(&[
            ("retry-after", "Fri, 01 Jan 2100 00:00:00 GMT"),
            ("x-request-id", "r2"),
        ]),
    );
    assert!(
        future
            .failure()
            .provider_retry_after_ms
            .is_some_and(|delay| delay > 0),
        "HTTP-date 要出正值: {:?}",
        future.failure()
    );
    assert_eq!(future.failure().request_id.as_deref(), Some("r2"));
    assert_eq!(
        retry_after_ms(&headers(&[(
            "retry-after",
            "Wed, 21 Oct 2015 07:28:00 GMT"
        )])),
        None,
        "过去的 HTTP-date 不出值"
    );
    let invalid = provider_error(
        &json!({}),
        Some(500),
        &headers(&[("retry-after", "invalid"), ("x-deepseek-request-id", "r3")]),
    );
    assert_eq!(invalid.failure().request_id.as_deref(), Some("r3"));
    assert_eq!(invalid.failure().provider_retry_after_ms, None);
    assert_eq!(
        retry_after_ms(&headers(&[("retry-after", "invalid")])),
        None
    );
    assert_eq!(retry_after_ms(&[]), None);

    // ---- 响应身份 5 条：两个独立取、官方头优先、空值跳过 ----
    assert_eq!(
        response_identity(&headers(&[
            ("x-request-id", "gateway"),
            ("x-ds-request-id", "request"),
            ("x-ds-trace-id", "trace"),
        ])),
        ResponseIdentity {
            request_id: Some("request".to_string()),
            trace_id: Some("trace".to_string()),
        }
    );
    assert_eq!(
        response_identity(&headers(&[("x-ds-trace-id", "trace")])),
        ResponseIdentity {
            request_id: None,
            trace_id: Some("trace".to_string()),
        }
    );
    assert_eq!(
        response_identity(&headers(&[
            ("x-ds-request-id", ""),
            ("x-request-id", "gateway"),
            ("x-ds-trace-id", ""),
        ])),
        ResponseIdentity {
            request_id: Some("gateway".to_string()),
            trace_id: None,
        }
    );
    assert_eq!(
        response_identity(&headers(&[("content-type", "text/event-stream")])),
        ResponseIdentity::empty()
    );
    assert_eq!(response_identity(&[]), ResponseIdentity::empty());

    // ---- 只带 trace id 的 401：不回填 request id ----
    let error = provider_error(
        &json!({ "error": { "message": "no key" } }),
        Some(401),
        &headers(&[("x-ds-trace-id", "trace")]),
    );
    assert_eq!(
        error.failure(),
        &LlmFailure::new("no key", LlmFailureCode::Auth)
            .with_status(401)
            .with_trace_id("trace")
    );
}
#[test]
fn p103_b28_stream_failures() {
    use std::rc::Rc;

    use dsh_core::cancel::{CancelReason, CancelToken};
    use dsh_core::llm::transport::TransportErrorKind;
    use dsh_core::llm::LlmAdapter;
    use dsh_core::llm::RequestMessage;
    use dsh_core::llm_deepseek::{resolve_options, DeepSeekOptions, USER_AGENT};
    use support::transport::{ScriptedReply, ScriptedStep, ScriptedTransport};

    let hello = || request(vec![RequestMessage::Message(user("hello"))]);

    // ---- 1 空闲到点 ⇒ TIMEOUT（点名 MESSAGES_IDLE）+ 响应身份 ----
    // 空闲预算取传输的建连预算（10 s，见 `llm::transport::DEFAULT_CONNECT_TIMEOUT`）：配置期不许比它小
    // （否则慢建连会被报成空闲超时）。片长是传输的缺省 1 s，于是 11 片就超预算。
    let idle_connection = resolve_options(&DeepSeekOptions {
        stream_idle_timeout_ms: Some(10_000),
        ..DeepSeekOptions::default()
    })
    .expect("idle connection");
    let transport = Rc::new(ScriptedTransport::new(vec![ScriptedReply::with_steps(
        200,
        (0..11).map(|_| ScriptedStep::Slice).collect::<Vec<_>>(),
    )
    .with_header("x-ds-trace-id", "trace")]));
    let adapter = DeepSeekAdapter::new(
        transport.clone(),
        Rc::new(TestProvider::new(idle_connection)),
    );
    let mut sink = VecSink::default();
    let error = adapter
        .stream(&hello(), &mut sink)
        .expect_err("idle budget exhausted");
    assert_eq!(error.code(), &LlmFailureCode::Timeout);
    assert!(
        error.message().contains("MESSAGES_IDLE"),
        "{}",
        error.message()
    );
    assert!(
        error
            .message()
            .contains("DeepSeek Messages stream idle timeout"),
        "{}",
        error.message()
    );
    assert_eq!(error.failure().trace_id.as_deref(), Some("trace"));
    assert!(sink.chunks.is_empty(), "空闲超时前没有块产出");
    assert_eq!(transport.call_count(), 1);

    // ---- 2 取消 ⇒ ABORTED（入口就观察到，一次传输都不调） ----
    let transport = Rc::new(ScriptedTransport::new(Vec::new()));
    let adapter = DeepSeekAdapter::new(transport.clone(), Rc::new(TestProvider::new(connection())));
    let cancel = CancelToken::new();
    cancel.cancel(CancelReason::Caller);
    let mut cancelled = hello();
    cancelled.cancel = Some(cancel);
    let mut sink = VecSink::default();
    let error = adapter
        .stream(&cancelled, &mut sink)
        .expect_err("cancelled request");
    assert_eq!(error.code(), &LlmFailureCode::Aborted);
    assert_eq!(error.message(), "DeepSeek Messages request aborted");
    assert_eq!(transport.call_count(), 0, "取消在入口就被观察到");

    // ---- 3 坏响应 ⇒ MALFORMED_RESPONSE，身份从响应头并进 failure ----
    let transport = Rc::new(ScriptedTransport::new(vec![ScriptedReply::response(
        200,
        b"data: not-json\n\n".to_vec(),
    )
    .with_header("x-ds-trace-id", "trace")]));
    let adapter = DeepSeekAdapter::new(transport.clone(), Rc::new(TestProvider::new(connection())));
    let mut sink = VecSink::default();
    let error = adapter
        .stream(&hello(), &mut sink)
        .expect_err("malformed sse");
    assert_eq!(error.code(), &LlmFailureCode::MalformedResponse);
    assert_eq!(error.failure().trace_id.as_deref(), Some("trace"));
    assert_eq!(transport.call_count(), 1);

    // ---- 4 带身份的 429 ⇒ RATE_LIMIT，身份不重复写；适配器只发一次请求 ----
    let transport = Rc::new(ScriptedTransport::new(vec![ScriptedReply::response(
        429,
        br#"{"error":{"type":"rate_limit_error","message":"slow down"}}"#.to_vec(),
    )
    .with_header("x-ds-request-id", "request")
    .with_header("x-request-id", "gateway")
    .with_header("x-ds-trace-id", "trace")]));
    let adapter = DeepSeekAdapter::new(transport.clone(), Rc::new(TestProvider::new(connection())));
    let mut sink = VecSink::default();
    let error = adapter
        .stream(&hello(), &mut sink)
        .expect_err("rate limited");
    assert_eq!(error.code(), &LlmFailureCode::RateLimit);
    assert_eq!(error.failure().status, Some(429));
    assert_eq!(
        error.failure().request_id.as_deref(),
        Some("request"),
        "官方 request id 头优先，身份只写一次"
    );
    assert_eq!(error.failure().trace_id.as_deref(), Some("trace"));
    assert_eq!(error.message(), "slow down");
    assert_eq!(
        transport.call_count(),
        1,
        "重试不在适配器里：一个 429 只产生一次 HTTP 请求"
    );
    // 发出去的那一次请求：URL、头、以及「不发 harness 私有头」。
    let sent = transport.requests();
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].url, "https://api.deepseek.com/anthropic/v1/messages",
        "端点根补 /v1 + /messages"
    );
    let header_value = |name: &str| -> Option<String> {
        sent[0]
            .headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.clone())
    };
    assert_eq!(
        header_value("content-type").as_deref(),
        Some("application/json")
    );
    assert_eq!(header_value("accept").as_deref(), Some("text/event-stream"));
    assert_eq!(
        header_value("anthropic-version").as_deref(),
        Some("2023-06-01")
    );
    assert_eq!(header_value("x-api-key").as_deref(), Some("test-key"));
    assert!(
        header_value("anthropic-beta").is_none(),
        "没有 tool 变更就不带 beta"
    );
    assert_eq!(header_value("user-agent").as_deref(), Some(USER_AGENT));
    assert_eq!(
        USER_AGENT,
        concat!(
            "dsh-rs/",
            env!("CARGO_PKG_VERSION"),
            " (+https://github.com/Casper-Mars/cordis-rs)"
        ),
        "User-Agent 固定形（不读 DSH_USER_AGENT_SUFFIX）"
    );
    assert!(
        sent[0]
            .headers
            .iter()
            .all(|(name, _)| !name.to_ascii_lowercase().starts_with("x-deepseek-harness-")),
        "不发 x-deepseek-harness-* 私有头"
    );
    // 请求体：model + stream + messages（序列化后的形状）。
    let body: Value = serde_json::from_str(&sent[0].body).expect("request body json");
    assert_eq!(body["model"], MODEL);
    assert_eq!(body["stream"], true);
    assert_eq!(
        body["messages"],
        json!([{ "role": "user", "content": [{ "type": "text", "text": "hello" }] }])
    );

    // ---- 5 传输失败（非 LlmError 的那条路）⇒ TRANSPORT ----
    let transport = Rc::new(ScriptedTransport::new(vec![ScriptedReply::failure(
        TransportErrorKind::Connect,
        "connection refused",
    )]));
    let adapter = DeepSeekAdapter::new(transport.clone(), Rc::new(TestProvider::new(connection())));
    let mut sink = VecSink::default();
    let error = adapter
        .stream(&hello(), &mut sink)
        .expect_err("transport failure");
    assert_eq!(error.code(), &LlmFailureCode::Transport);
    assert_eq!(error.message(), "transport failed");
    assert!(
        error
            .cause()
            .is_some_and(|cause| cause.contains("connection refused")),
        "原错要进 cause: {:?}",
        error.cause()
    );
    assert_eq!(transport.call_count(), 1);

    // ---- 无凭据 ⇒ MISSING_CREDENTIAL，一次传输都不调 ----
    let transport = Rc::new(ScriptedTransport::new(Vec::new()));
    let adapter = DeepSeekAdapter::new(
        transport.clone(),
        Rc::new(TestProvider::without_credential(connection())),
    );
    let mut sink = VecSink::default();
    let error = adapter
        .stream(&hello(), &mut sink)
        .expect_err("missing credential");
    assert_eq!(error.code(), &LlmFailureCode::MissingCredential);
    assert_eq!(transport.call_count(), 0);

    // 凭据不进 Debug 输出（方案 §8 第 9 条口径；T5 的 key 也从这里过）。
    // 脱敏规则只有一份：`llm::transport::redacted_headers` —— 两侧同一组头名脱敏、非敏感头都保留。
    let pairs = vec![
        ("x-api-key".to_string(), "sk-secret".to_string()),
        ("authorization".to_string(), "Bearer sk-token".to_string()),
        ("x-trace-label".to_string(), "visible".to_string()),
    ];
    let auth = dsh_core::llm_deepseek::RequestAuth::new(pairs.clone());
    let printed = format!("{auth:?}");
    assert!(
        !printed.contains("sk-secret"),
        "凭据值不许出现在 Debug 里：{printed}"
    );
    assert!(
        !printed.contains("sk-token"),
        "token 值也不许出现：{printed}"
    );
    assert!(printed.contains("visible"), "非凭据头照常显示：{printed}");
    let mut request =
        dsh_core::llm::transport::TransportRequest::new("https://example.com/v1/messages", "{}");
    request.headers = pairs;
    let request_printed = format!("{request:?}");
    for needle in ["sk-secret", "sk-token"] {
        assert!(
            !request_printed.contains(needle),
            "TransportRequest 的 Debug 同样脱敏：{request_printed}"
        );
    }
    assert!(
        request_printed.contains("visible") && printed.contains("visible"),
        "两侧都保留非敏感头：{request_printed} / {printed}"
    );
}

#[test]
fn p103_b28_error_body_read_through_loop() {
    use std::rc::Rc;

    use dsh_core::cancel::{CancelReason, CancelToken};
    use dsh_core::llm::transport::TransportErrorKind;
    use dsh_core::llm::{LlmAdapter, RequestMessage};
    use dsh_core::llm_deepseek::MAX_ERROR_BODY_BYTES;
    use support::transport::{ScriptedReply, ScriptedStep, ScriptedTransport};
    let _ = TransportErrorKind::Connect;

    let run = |reply: ScriptedReply, cancel: Option<CancelToken>| -> (LlmError, usize) {
        let transport = Rc::new(ScriptedTransport::new(vec![reply]));
        let adapter =
            DeepSeekAdapter::new(transport.clone(), Rc::new(TestProvider::new(connection())));
        let mut request_body = request(vec![RequestMessage::Message(user("hello"))]);
        request_body.cancel = cancel;
        let mut sink = VecSink::default();
        let error = adapter
            .stream(&request_body, &mut sink)
            .expect_err("a non-2xx response must fail");
        (error, transport.call_count())
    };

    // ---- 非 2xx 的正文被时间片切开：仍读得到 ⇒ 按文案分到 QUOTA，message 与 cause 都在 ----
    let quota = br#"{"error":{"type":"invalid_request_error","message":"insufficient balance"}}"#;
    let split = 20;
    let (error, calls) = run(
        ScriptedReply::with_steps(
            400,
            vec![
                ScriptedStep::Bytes(quota[..split].to_vec()),
                ScriptedStep::Slice,
                ScriptedStep::Bytes(quota[split..].to_vec()),
                ScriptedStep::Slice,
            ],
        ),
        None,
    );
    assert_eq!(calls, 1);
    assert_eq!(error.code(), &LlmFailureCode::Quota, "{}", error.message());
    assert_eq!(error.failure().status, Some(400));
    assert_eq!(
        error.message(),
        "insufficient balance",
        "message 正文要保留"
    );
    assert!(
        error
            .cause()
            .is_some_and(|cause| cause.contains("insufficient balance")),
        "正文进 cause: {:?}",
        error.cause()
    );

    // ---- 分片的 5xx 普通 message 同理（不靠状态码硬编码的消息） ----
    let busy = br#"{"error":{"message":"busy now"}}"#;
    let (error, _) = run(
        ScriptedReply::with_steps(
            503,
            vec![
                ScriptedStep::Bytes(busy[..5].to_vec()),
                ScriptedStep::Slice,
                ScriptedStep::Bytes(busy[5..].to_vec()),
            ],
        ),
        None,
    );
    assert_eq!(error.code(), &LlmFailureCode::Server);
    assert_eq!(error.message(), "busy now");

    // ---- 读错误体本身失败：状态码分类照旧，读失败的原因并进 cause（不吞） ----
    let (error, _) = run(
        ScriptedReply::with_steps(
            429,
            vec![ScriptedStep::ReadError {
                kind: std::io::ErrorKind::ConnectionReset,
                message: "reset by peer".to_string(),
            }],
        ),
        None,
    );
    assert_eq!(error.code(), &LlmFailureCode::RateLimit);
    assert_eq!(error.failure().status, Some(429));
    let cause = error.cause().unwrap_or_default();
    assert!(
        cause.contains("error body read failed"),
        "读失败要进 cause：{cause}"
    );
    assert!(cause.contains("reset by peer"), "{cause}");

    // ---- 等错误体期间被取消：取消优先（原错上抛 ABORTED），不是状态码分类 ----
    let cancel = CancelToken::new();
    let (error, _) = run(
        ScriptedReply::with_steps(
            429,
            vec![ScriptedStep::CancelThenSlice {
                token: cancel.clone(),
                reason: CancelReason::Caller,
                delay: std::time::Duration::ZERO,
            }],
        ),
        Some(cancel),
    );
    assert_eq!(error.code(), &LlmFailureCode::Aborted);
    assert_eq!(error.message(), "DeepSeek Messages request aborted");

    // ---- 上限：超长错误体只读前 MAX_ERROR_BODY_BYTES（不把整段塞进 cause） ----
    let (error, _) = run(
        ScriptedReply::response(500, vec![b'x'; MAX_ERROR_BODY_BYTES * 2]),
        None,
    );
    assert_eq!(error.code(), &LlmFailureCode::Server);
    assert_eq!(
        error.cause().map(str::len),
        Some(MAX_ERROR_BODY_BYTES),
        "错误体按上限截断"
    );
}
