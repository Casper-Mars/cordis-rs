//! P1-03 / T2 的契约用例（账本 P103-B9–B17）：流装配三个纯 API + `AssistantStreamRecord` 强类型。
//!
//! 这些用例不装任何服务、不碰网络、不读时钟：`BlockAssembler` / `expand_assistant_stream` /
//! `assistant_stream` 的读取器都是纯函数，`use` 就能跑。
//!
//! 账本行对应用例名（差集门按 `p103_b<n>_` 前缀认）：
//! B9 `p103_b9_assembler_blocks` / B10 `p103_b10_assembler_max_tokens_prunes_tool_calls` /
//! B11 `p103_b11_interrupted_blocks` / B12 `p103_b12_assistant_stream_record_shape` /
//! B13 `p103_b13_accumulator_packs_runs` / B14 `p103_b14_expand_assistant_stream` /
//! B15 `p103_b15_expand_rejects_malformed` / B16 `p103_b16_stream_readers` /
//! B17 `p103_b17_roundtrip_chunks_through_records`。

use std::any::TypeId;

use dsh_core::llm::assembler::{BlockAssembler, ModelSource};
use dsh_core::llm::assistant_stream::{
    assemble_assistant_stream, assistant_stream_chunks, assistant_stream_first_token_time,
    assistant_stream_has_visible_content, assistant_stream_has_visible_text,
    chunk_has_visible_text, expand_assistant_stream, is_token_delta, is_visible_chunk,
    join_assistant_stream_text, last_assistant_stream_chunk, run_first_token_time,
    run_first_visible_time, AssistantStreamAccumulator, AssistantStreamRecord, RawStreamChunkType,
    TimedStreamChunk,
};
use dsh_core::llm::{
    ContentBlockType, FinishReason, LlmError, LlmFailureCode, ReplayEnvelope, StreamChunk,
};
use dsh_core::session::{CoreEvent, EventPayload, SessionEvent};
use dsh_core::values::{
    AssistantStreamRecord as ValuesAssistantStreamRecord, ContentBlock, MessageRole,
    ReasoningBlock, TextBlock, TokenUsage, ToolCallBlock, ToolCallId,
};
use serde_json::{json, Value};

// ---- 测试夹具 ----

fn text_block(text: &str) -> ContentBlock {
    ContentBlock::Text(TextBlock {
        text: text.to_string(),
        extra: Default::default(),
    })
}

fn reasoning_block(text: &str) -> ContentBlock {
    ContentBlock::Reasoning(ReasoningBlock {
        text: text.to_string(),
        extra: Default::default(),
    })
}

fn tool_call_id(id: &str) -> ToolCallId {
    ToolCallId::new(id).expect("tool call id is non-empty")
}

fn tool_call_block(id: &str, name: &str, arguments: &str) -> ContentBlock {
    ContentBlock::ToolCall(ToolCallBlock {
        id: tool_call_id(id),
        name: name.to_string(),
        arguments: arguments.to_string(),
        extra: Default::default(),
    })
}

fn block_start(index: u32, block_type: ContentBlockType) -> StreamChunk {
    StreamChunk::BlockStart { index, block_type }
}

fn text_delta(index: u32, text: &str) -> StreamChunk {
    StreamChunk::TextDelta {
        index,
        text: text.to_string(),
    }
}

fn reasoning_delta(index: u32, text: &str) -> StreamChunk {
    StreamChunk::ReasoningDelta {
        index,
        text: text.to_string(),
    }
}

fn tool_delta(index: u32, id: &str, name: Option<&str>, arguments_delta: &str) -> StreamChunk {
    StreamChunk::ToolCallDelta {
        index,
        id: tool_call_id(id),
        name: name.map(str::to_string),
        arguments_delta: arguments_delta.to_string(),
    }
}

fn block_end(index: u32, block: ContentBlock) -> StreamChunk {
    StreamChunk::BlockEnd { index, block }
}

fn usage_chunk(input_tokens: u64, output_tokens: u64) -> StreamChunk {
    StreamChunk::Usage {
        usage: TokenUsage {
            input_tokens,
            output_tokens,
            total_tokens: Some(input_tokens + output_tokens),
            cache_read_tokens: None,
            cache_write_tokens: None,
            reasoning_tokens: None,
            extra: Default::default(),
        },
    }
}

fn finish_stop(replay_state: Option<ReplayEnvelope>) -> StreamChunk {
    StreamChunk::Finish {
        reason: FinishReason::Stop,
        replay_state,
        request_id: None,
        trace_id: None,
    }
}

fn finish_max_tokens(replay_state: Option<ReplayEnvelope>) -> StreamChunk {
    StreamChunk::Finish {
        reason: FinishReason::MaxTokens {
            max_tokens: Some(16),
        },
        replay_state,
        request_id: None,
        trace_id: None,
    }
}

fn replay(blocks: Option<Vec<Value>>) -> ReplayEnvelope {
    ReplayEnvelope {
        response: json!({ "responseMeta": 1 }),
        blocks,
    }
}

fn timed(time: u64, chunk: StreamChunk) -> TimedStreamChunk {
    TimedStreamChunk { time, chunk }
}

/// JSON 解成一条记录（解码层宽容，永不失败；形状不合的已知记录落成 `Unknown`）。
fn decode_record(value: Value) -> AssistantStreamRecord {
    serde_json::from_value(value).expect("record decoding never fails")
}

/// 断言 expand 拒掉一条记录，且消息点名 `record.type` 与原因。
fn expect_record_rejection(record: AssistantStreamRecord, type_fragment: &str, reason: &str) {
    let err: LlmError =
        expand_assistant_stream(&[record]).expect_err("malformed record is rejected");
    assert_eq!(err.failure.code, LlmFailureCode::MalformedResponse);
    let message = err.message();
    assert!(
        message.contains(type_fragment),
        "错误消息要点名 record.type（{type_fragment}）：{message}"
    );
    assert!(
        message.contains(reason),
        "错误消息要点名原因（{reason}）：{message}"
    );
}

// ---- P103-B9：装配（按 index 累积 / block-end 冻结且第一次赢 / 迟到 delta 忽略 / 只发 delta 的协议也认） ----

#[test]
fn p103_b9_assembler_blocks() {
    // 首见序：先 index 2 再 index 0，输出顺序是 2、0；没有 block-start 的 delta 也成块。
    let mut assembler = BlockAssembler::new();
    assembler.push(block_start(2, ContentBlockType::Text));
    assembler.push(text_delta(2, "second"));
    assembler.push(text_delta(0, "first"));
    assert_eq!(
        assembler.blocks().expect("blocks assemble"),
        vec![text_block("second"), text_block("first")]
    );
    assert_eq!(assembler.usage(), None, "没收到 usage 之前是 None");
    assert_eq!(
        assembler.finish(),
        FinishReason::Stop,
        "没收到 finish 时是 Stop"
    );
    assert_eq!(assembler.replay_state().expect("replay"), None);

    // 按 index 累积；未闭合的块按累计 delta 组装；block-end 冻结块并第一次赢。
    let mut assembler = BlockAssembler::new();
    assembler.push(block_start(0, ContentBlockType::Text));
    assembler.push(text_delta(0, "hel"));
    assembler.push(text_delta(0, "lo"));
    assert_eq!(
        assembler.blocks().expect("open block"),
        vec![text_block("hello")]
    );
    assembler.push(block_end(0, text_block("hello!")));
    assert_eq!(
        assembler.blocks().expect("closed block"),
        vec![text_block("hello!")],
        "block-end 冻结块"
    );
    assembler.push(text_delta(0, "late"));
    assembler.push(block_end(0, text_block("second close")));
    assert_eq!(
        assembler.blocks().expect("frozen block"),
        vec![text_block("hello!")],
        "block-end 第一次赢；迟到 delta 与重复闭合都不改块"
    );

    // block-start 记的 blockType 被 block-end 给的块覆盖（以闭合的块为准）。
    let mut assembler = BlockAssembler::new();
    assembler.push(block_start(0, ContentBlockType::Text));
    assembler.push(block_end(0, reasoning_block("closed as reasoning")));
    assert_eq!(
        assembler.blocks().expect("closed block"),
        vec![reasoning_block("closed as reasoning")]
    );

    // 未闭合的 reasoning / tool-call 按累计 delta 组装；tool-call 的 id / name 来自 delta。
    let mut assembler = BlockAssembler::new();
    assembler.push(reasoning_delta(1, "why"));
    assembler.push(tool_delta(2, "c1", Some("read"), "{\"a\":"));
    assembler.push(tool_delta(2, "c1", Some("read"), "1}"));
    assert_eq!(
        assembler.blocks().expect("blocks assemble"),
        vec![
            reasoning_block("why"),
            tool_call_block("c1", "read", "{\"a\":1}")
        ]
    );

    // tool-call 的 id 缺省 call-<index>、name 缺省空串（只有 block-start(tool-call)）。
    let mut assembler = BlockAssembler::new();
    assembler.push(block_start(4, ContentBlockType::ToolCall));
    assert_eq!(
        assembler.blocks().expect("default tool call"),
        vec![tool_call_block("call-4", "", "")]
    );

    // 未知块类型被 block-end 闭合：原样交回（ContentBlock::Other）。
    let weird = json!({ "type": "future-block", "payload": 1 });
    let mut assembler = BlockAssembler::new();
    assembler.push(block_start(
        3,
        ContentBlockType::Other("future-block".into()),
    ));
    assembler.push(block_end(3, ContentBlock::from_json(&weird)));
    assert_eq!(
        assembler.blocks().expect("closed unknown block"),
        vec![ContentBlock::from_json(&weird)]
    );

    // 未知块类型没有被 block-end 闭合 ⇒ 装配报错（MALFORMED_RESPONSE，点名块类型）；
    // replay_state 与 blocks 共用同一处装配，同样报错。
    let mut assembler = BlockAssembler::new();
    assembler.push(block_start(0, ContentBlockType::Text));
    assembler.push(text_delta(0, "ok"));
    assembler.push(block_start(
        1,
        ContentBlockType::Other("future-block".into()),
    ));
    assembler.push(text_delta(1, "unknown delta"));
    let err = assembler
        .blocks()
        .expect_err("unclosed unknown block fails the assembly");
    assert_eq!(err.failure.code, LlmFailureCode::MalformedResponse);
    assert!(
        err.message().contains("future-block"),
        "消息点名未知块类型：{}",
        err.message()
    );
    assert!(
        err.message().contains("cannot assemble incomplete block"),
        "消息说明装配失败：{}",
        err.message()
    );
    assert!(
        assembler.replay_state().is_err(),
        "replay_state 与 blocks 共用同一处装配"
    );
    // 中断前缀不吃这个错：未闭合的未知块直接丢（见 B11）。
    assert_eq!(assembler.interrupted_blocks(), vec![text_block("ok")]);

    // usage / finish / replay 信封记账；message(source) 落成 assistant + model 来源。
    let envelope = replay(None);
    let mut assembler = BlockAssembler::new();
    assembler.push(text_delta(0, "hi"));
    assembler.push(usage_chunk(10, 5));
    assembler.push(finish_stop(Some(envelope.clone())));
    assert_eq!(
        assembler
            .usage()
            .map(|usage| (usage.input_tokens, usage.output_tokens)),
        Some((10, 5))
    );
    assert_eq!(assembler.finish(), FinishReason::Stop);
    assert_eq!(
        assembler.replay_state().expect("replay"),
        Some(envelope.clone())
    );
    let message = assembler
        .message(ModelSource::new("p", "m").with_replay_state(envelope.clone()))
        .expect("message assembles");
    assert_eq!(message.role, MessageRole::Assistant);
    assert_eq!(message.content, vec![text_block("hi")]);
    assert_eq!(message.source.kind(), "model");
    assert_eq!(message.source.provider(), Some("p"));
    assert_eq!(message.source.model(), Some("m"));
    assert_eq!(
        message.source.get("replayState"),
        Some(&serde_json::to_value(&envelope).expect("envelope is JSON")),
        "source.replayState 是 ReplayEnvelope 的 JSON 形状（serde_json::to_value）"
    );
    assert!(!message.id.as_str().is_empty());
    let again = assembler
        .message(ModelSource::new("p", "m").with_replay_state(envelope))
        .expect("message assembles again");
    assert_eq!(
        again.id, message.id,
        "message 的 id 由内容与来源派生（纯函数）"
    );

    // 空 provider / model 早拒（落不了账的 model 来源造不出来；INVALID_REQUEST）。
    let err = assembler
        .message(ModelSource::new("", "m"))
        .expect_err("empty provider is rejected");
    assert_eq!(err.failure.code, LlmFailureCode::InvalidRequest);
    let err = assembler
        .message(ModelSource::new("p", ""))
        .expect_err("empty model is rejected");
    assert_eq!(err.failure.code, LlmFailureCode::InvalidRequest);
}

// ---- P103-B10：max-tokens 截断（丢 tool-call 块 + replayState.blocks 同步裁剪） ----

/// 一段「text 块 + tool-call 块 + usage + finish」的流（B9 的装配面够用）。
fn text_and_tool_stream(finish: StreamChunk) -> BlockAssembler {
    let mut assembler = BlockAssembler::new();
    assembler.push(block_start(0, ContentBlockType::Text));
    assembler.push(text_delta(0, "partial answer"));
    assembler.push(block_end(0, text_block("partial answer")));
    assembler.push(block_start(1, ContentBlockType::ToolCall));
    assembler.push(tool_delta(1, "c1", Some("read_file"), "{\"path\":\"a\"}"));
    assembler.push(block_end(
        1,
        tool_call_block("c1", "read_file", "{\"path\":\"a\"}"),
    ));
    assembler.push(usage_chunk(10, 5));
    assembler.push(finish);
    assembler
}

#[test]
fn p103_b10_assembler_max_tokens_prunes_tool_calls() {
    let two_blocks = || Some(vec![json!({ "block": 0 }), json!({ "block": 1 })]);

    // finish = max-tokens：tool-call 块消失，replayState.blocks 的对应条目一起消失。
    let assembler = text_and_tool_stream(finish_max_tokens(Some(replay(two_blocks()))));
    assert_eq!(
        assembler.finish(),
        FinishReason::MaxTokens {
            max_tokens: Some(16)
        }
    );
    assert_eq!(
        assembler.blocks().expect("blocks assemble"),
        vec![text_block("partial answer")],
        "max-tokens 丢 tool-call 块"
    );
    let kept = assembler
        .replay_state()
        .expect("replay assembles")
        .expect("envelope kept");
    assert_eq!(
        kept.response,
        json!({ "responseMeta": 1 }),
        "response 半原样保留"
    );
    assert_eq!(
        kept.blocks,
        Some(vec![json!({ "block": 0 })]),
        "replayState.blocks 与块同步裁剪"
    );
    assert_eq!(assembler.usage().map(|usage| usage.output_tokens), Some(5));

    // finish = stop：tool-call 块保留，replayState.blocks 不裁。
    let assembler = text_and_tool_stream(finish_stop(Some(replay(two_blocks()))));
    assert_eq!(assembler.blocks().expect("blocks assemble").len(), 2);
    let kept = assembler
        .replay_state()
        .expect("replay assembles")
        .expect("envelope kept");
    assert_eq!(kept.blocks, two_blocks());

    // replayState.blocks 条数与已见块数不符：整封丢弃（None），块照常给。
    let assembler =
        text_and_tool_stream(finish_stop(Some(replay(Some(vec![json!({ "block": 0 })])))));
    assert_eq!(
        assembler.blocks().expect("blocks assemble").len(),
        2,
        "块数不符只丢信封，不动块"
    );
    assert_eq!(
        assembler.replay_state().expect("replay assembles"),
        None,
        "块数不符整封丢弃"
    );

    // max-tokens + 条数不符：块照样裁，信封丢。
    let assembler = text_and_tool_stream(finish_max_tokens(Some(replay(Some(vec![
        json!({ "block": 0 }),
    ])))));
    assert_eq!(
        assembler.blocks().expect("blocks assemble"),
        vec![text_block("partial answer")]
    );
    assert_eq!(assembler.replay_state().expect("replay assembles"), None);

    // finish 不带 replayState：None；max-tokens 的块照裁。
    let assembler = text_and_tool_stream(finish_max_tokens(None));
    assert_eq!(assembler.replay_state().expect("replay assembles"), None);
    assert_eq!(
        assembler.blocks().expect("blocks assemble"),
        vec![text_block("partial answer")]
    );

    // 信封没有 blocks 半（response 级元数据）：信封原样保留，不因裁块被丢。
    let no_blocks = ReplayEnvelope {
        response: json!({ "responseMeta": 1 }),
        blocks: None,
    };
    let assembler = text_and_tool_stream(finish_max_tokens(Some(no_blocks.clone())));
    assert_eq!(
        assembler.replay_state().expect("replay assembles"),
        Some(no_blocks)
    );
    assert_eq!(
        assembler.blocks().expect("blocks assemble"),
        vec![text_block("partial answer")]
    );
}

// ---- P103-B11：中断前缀（只留已闭合 / 可闭合的非空白 text / reasoning） ----

#[test]
fn p103_b11_interrupted_blocks() {
    let mut assembler = BlockAssembler::new();
    // index 0：闭合的非空白 text → 留。
    assembler.push(block_start(0, ContentBlockType::Text));
    assembler.push(text_delta(0, "kept text"));
    assembler.push(block_end(0, text_block("kept text")));
    // index 1：闭合的空白 text → 丢。
    assembler.push(block_start(1, ContentBlockType::Text));
    assembler.push(block_end(1, text_block("  \n\t ")));
    // index 2：未闭合（可闭合）的 reasoning → 留。
    assembler.push(reasoning_delta(2, "why"));
    // index 3：未闭合的空白 text → 丢。
    assembler.push(text_delta(3, "   "));
    // index 4：闭合并非空的 tool-call → 丢（中断发生在派发前，留 tool-call 就得编结果）。
    assembler.push(block_start(4, ContentBlockType::ToolCall));
    assembler.push(tool_delta(4, "c1", Some("read"), "{}"));
    assembler.push(block_end(4, tool_call_block("c1", "read", "{}")));
    // index 5：未闭合的未知块 → 丢。
    assembler.push(block_start(
        5,
        ContentBlockType::Other("future-block".into()),
    ));
    // index 6：被 block-end 闭合的未知块 → 丢（不是 text / reasoning）。
    assembler.push(block_start(
        6,
        ContentBlockType::Other("future-block".into()),
    ));
    assembler.push(block_end(
        6,
        ContentBlock::from_json(&json!({ "type": "future-block", "payload": 1 })),
    ));
    // index 7：未闭合的 image（不可闭合的非文本块）→ 丢。
    assembler.push(block_start(7, ContentBlockType::Image));
    // index 8：未闭合的非空白 text（全部由 delta 累积）→ 留。
    assembler.push(text_delta(8, "stream"));

    assert_eq!(
        assembler.interrupted_blocks(),
        vec![
            text_block("kept text"),
            reasoning_block("why"),
            text_block("stream")
        ],
        "顺序按首见序；只留非空白 text / reasoning"
    );
    // interrupted_blocks 不吃未闭合未知块的错（那是 blocks() 的事）。
    assert!(assembler.blocks().is_err(), "全量装配对未闭合未知块报错");
}

// ---- P103-B12：compact record 四类形状 + 未知记录透传臂 + 同一份类型 ----

#[test]
fn p103_b12_assistant_stream_record_shape() {
    // 文本 run：JSON → 强类型 → JSON 逐键相等。
    let text_json = json!({
        "type": "text-chunks", "time0": 100, "index": 1, "dt": [5, 10], "texts": ["a", "b", "c"]
    });
    let record = decode_record(text_json.clone());
    assert_eq!(
        record,
        AssistantStreamRecord::TextChunks {
            time0: 100,
            index: 1,
            dt: vec![5, 10],
            texts: vec!["a".into(), "b".into(), "c".into()],
        }
    );
    assert_eq!(serde_json::to_value(&record).expect("serialize"), text_json);

    // 推理 run。
    let reasoning_json = json!({
        "type": "reasoning-chunks", "time0": 200, "index": 0, "dt": [], "texts": ["why"]
    });
    let record = decode_record(reasoning_json.clone());
    assert_eq!(
        record,
        AssistantStreamRecord::ReasoningChunks {
            time0: 200,
            index: 0,
            dt: Vec::new(),
            texts: vec!["why".into()],
        }
    );
    assert_eq!(
        serde_json::to_value(&record).expect("serialize"),
        reasoning_json
    );

    // 工具调用 run：带 name 与不带 name 两种形状（name 缺省时整键省略）。
    let tool_json = json!({
        "type": "tool-call-chunks", "time0": 300, "index": 2, "dt": [4],
        "id": "c1", "name": "read", "args": ["{", "}"]
    });
    let record = decode_record(tool_json.clone());
    assert_eq!(
        record,
        AssistantStreamRecord::ToolCallChunks {
            time0: 300,
            index: 2,
            dt: vec![4],
            id: tool_call_id("c1"),
            name: Some("read".into()),
            args: vec!["{".into(), "}".into()],
        }
    );
    assert_eq!(serde_json::to_value(&record).expect("serialize"), tool_json);

    let nameless_json = json!({
        "type": "tool-call-chunks", "time0": 301, "index": 2, "dt": [],
        "id": "c2", "args": ["{\"a\":1}"]
    });
    let record = decode_record(nameless_json.clone());
    assert_eq!(
        record,
        AssistantStreamRecord::ToolCallChunks {
            time0: 301,
            index: 2,
            dt: Vec::new(),
            id: tool_call_id("c2"),
            name: None,
            args: vec!["{\"a\":1}".into()],
        }
    );
    assert_eq!(
        serde_json::to_value(&record).expect("serialize"),
        nameless_json
    );
    assert!(
        serde_json::to_value(&record)
            .expect("serialize")
            .get("name")
            .is_none(),
        "name 缺省时整键省略"
    );

    // 裸 chunk 记录。
    let chunk_json = json!({
        "type": "chunk", "time": 400,
        "chunk": { "type": "usage", "usage": { "inputTokens": 1, "outputTokens": 2 } }
    });
    let record = decode_record(chunk_json.clone());
    assert_eq!(
        record,
        AssistantStreamRecord::Chunk {
            time: 400,
            chunk: StreamChunk::Usage {
                usage: TokenUsage {
                    input_tokens: 1,
                    output_tokens: 2,
                    total_tokens: None,
                    cache_read_tokens: None,
                    cache_write_tokens: None,
                    reasoning_tokens: None,
                    extra: Default::default(),
                },
            },
        }
    );
    assert_eq!(
        serde_json::to_value(&record).expect("serialize"),
        chunk_json
    );

    // 未知记录：原样进 Unknown、原样写回。
    let unknown_json = json!({ "type": "future-record", "payload": { "a": [1, 2] }, "time0": 0 });
    let record = decode_record(unknown_json.clone());
    assert_eq!(record, AssistantStreamRecord::Unknown(unknown_json.clone()));
    assert_eq!(
        serde_json::to_value(&record).expect("serialize"),
        unknown_json
    );

    // 解码层宽容：已知类型但形状不合的记录落成 Unknown（原值保留、写回逐键相等），不让整条日志打不开。
    for tolerant in [
        json!({ "type": "text-chunks", "time0": 1, "index": 0, "dt": [], "texts": [] }),
        json!({ "type": "block-start", "index": 0, "blockType": "text" }),
        json!({ "type": "usage", "usage": { "inputTokens": 1, "outputTokens": 2 } }),
        json!({ "type": "chunk", "time": 1, "chunk": { "type": "future-chunk" } }),
    ] {
        let record = decode_record(tolerant.clone());
        assert!(
            matches!(record, AssistantStreamRecord::Unknown(_)),
            "形状不合 / 没认出来的记录要落成 Unknown：{tolerant}"
        );
        assert_eq!(
            serde_json::to_value(&record).expect("serialize"),
            tolerant,
            "Unknown 原样写回"
        );
    }

    // 强类型只有一份：values 里的是同一类型的 re-export（TypeId 相等）。
    assert_eq!(
        TypeId::of::<ValuesAssistantStreamRecord>(),
        TypeId::of::<AssistantStreamRecord>(),
        "values::AssistantStreamRecord 与 llm::assistant_stream::AssistantStreamRecord 必须是同一个类型"
    );

    // 会话载荷的 stream 字段收敛到同一类型：assistant/message 逐条解成强类型，wire 往返逐键相等。
    let event_json = json!({
        "type": "assistant/message",
        "seq": 0,
        "time": 1_766_534_400_000u64,
        "surfaceOp": "append",
        "data": {
            "turn": 0,
            "step": 0,
            "message": {
                "id": "a1",
                "role": "assistant",
                "content": [{ "type": "text", "text": "hi" }],
                "source": { "kind": "model", "provider": "p", "model": "m" }
            },
            "stream": [
                {
                    "type": "chunk",
                    "time": 10,
                    "chunk": { "type": "block-start", "index": 0, "blockType": "text" }
                },
                {
                    "type": "text-chunks",
                    "time0": 11,
                    "index": 0,
                    "dt": [1],
                    "texts": ["h", "i"]
                },
                { "type": "future-record", "payload": 1 }
            ]
        }
    });
    let event = SessionEvent::from_json(&event_json, 0).expect("assistant/message parses");
    assert_eq!(event.to_json(), event_json, "wire 形状一个字节不变");
    let EventPayload::Core(CoreEvent::AssistantMessage(payload)) = &event.payload else {
        panic!("assistant/message must parse into its core payload");
    };
    assert!(matches!(
        payload.stream[0],
        AssistantStreamRecord::Chunk { .. }
    ));
    assert!(matches!(
        payload.stream[1],
        AssistantStreamRecord::TextChunks { .. }
    ));
    assert!(matches!(
        payload.stream[2],
        AssistantStreamRecord::Unknown(_)
    ));

    // assistant/attempt 的 stream 同样是这个强类型。
    let attempt_json = json!({
        "type": "assistant/attempt",
        "seq": 0,
        "time": 1_766_534_400_000u64,
        "data": {
            "turn": 0,
            "step": 0,
            "stream": [{ "type": "reasoning-chunks", "time0": 5, "index": 1, "dt": [], "texts": ["t"] }]
        }
    });
    let event = SessionEvent::from_json(&attempt_json, 0).expect("assistant/attempt parses");
    assert_eq!(event.to_json(), attempt_json);
    let EventPayload::Core(CoreEvent::AssistantAttempt(payload)) = &event.payload else {
        panic!("assistant/attempt must parse into its core payload");
    };
    assert_eq!(
        payload.stream,
        vec![AssistantStreamRecord::ReasoningChunks {
            time0: 5,
            index: 1,
            dt: Vec::new(),
            texts: vec!["t".into()],
        }]
    );
}

// ---- P103-B13：累加器的打包条件 ----

#[test]
fn p103_b13_accumulator_packs_runs() {
    // 正例 1：相邻的 text-delta（同 index、时间差可表示）并成一段 text-chunks；push 回副本。
    let mut accumulator = AssistantStreamAccumulator::new();
    let first = accumulator.push(timed(100, text_delta(0, "he")));
    assert_eq!(
        first,
        timed(100, text_delta(0, "he")),
        "push 回一份脱离累加器的副本"
    );
    accumulator.push(timed(105, text_delta(0, "llo")));
    accumulator.push(timed(115, text_delta(0, "!")));
    let records = accumulator.snapshot();
    assert_eq!(
        records,
        vec![AssistantStreamRecord::TextChunks {
            time0: 100,
            index: 0,
            dt: vec![5, 10],
            texts: vec!["he".into(), "llo".into(), "!".into()],
        }]
    );
    let wire = serde_json::to_value(&records[0]).expect("serialize");
    assert_eq!(
        wire,
        json!({ "type": "text-chunks", "time0": 100, "index": 0, "dt": [5, 10], "texts": ["he", "llo", "!"] }),
        "snapshot 不带 lastTime（只有 TS 的五个键）"
    );

    // 正例 2：reasoning-delta 同样打包；type 不同就开新 run。
    let mut accumulator = AssistantStreamAccumulator::new();
    accumulator.push(timed(1, reasoning_delta(0, "a")));
    accumulator.push(timed(2, reasoning_delta(0, "b")));
    accumulator.push(timed(3, text_delta(0, "c")));
    assert_eq!(
        accumulator.snapshot(),
        vec![
            AssistantStreamRecord::ReasoningChunks {
                time0: 1,
                index: 0,
                dt: vec![1],
                texts: vec!["a".into(), "b".into()],
            },
            AssistantStreamRecord::TextChunks {
                time0: 3,
                index: 0,
                dt: Vec::new(),
                texts: vec!["c".into()],
            },
        ]
    );

    // 正例 3：tool-call-delta 同 index / 同 id / 同 name 才并。
    let mut accumulator = AssistantStreamAccumulator::new();
    accumulator.push(timed(10, tool_delta(1, "c1", Some("read"), "{")));
    accumulator.push(timed(12, tool_delta(1, "c1", Some("read"), "\"a\":1}")));
    assert_eq!(
        accumulator.snapshot(),
        vec![AssistantStreamRecord::ToolCallChunks {
            time0: 10,
            index: 1,
            dt: vec![2],
            id: tool_call_id("c1"),
            name: Some("read".into()),
            args: vec!["{".into(), "\"a\":1}".into()],
        }]
    );

    // 正例 4：name 都没有（None）也能并；snapshot 的 wire 形状不带 name 键。
    let mut accumulator = AssistantStreamAccumulator::new();
    accumulator.push(timed(10, tool_delta(1, "c1", None, "{")));
    accumulator.push(timed(11, tool_delta(1, "c1", None, "}")));
    let records = accumulator.snapshot();
    assert_eq!(
        records,
        vec![AssistantStreamRecord::ToolCallChunks {
            time0: 10,
            index: 1,
            dt: vec![1],
            id: tool_call_id("c1"),
            name: None,
            args: vec!["{".into(), "}".into()],
        }]
    );
    assert_eq!(
        serde_json::to_value(&records[0])
            .expect("serialize")
            .get("name"),
        None
    );

    // 负例 1：换 index → 开新 run。
    let mut accumulator = AssistantStreamAccumulator::new();
    accumulator.push(timed(1, text_delta(0, "a")));
    accumulator.push(timed(2, text_delta(1, "b")));
    assert_eq!(accumulator.snapshot().len(), 2, "换 index 不并");

    // 负例 2：换 id → 开新 run。
    let mut accumulator = AssistantStreamAccumulator::new();
    accumulator.push(timed(1, tool_delta(0, "c1", None, "a")));
    accumulator.push(timed(2, tool_delta(0, "c2", None, "b")));
    assert_eq!(accumulator.snapshot().len(), 2, "换 id 不并");

    // 负例 3：name 出现 / 消失、name 取值不同 → 都不并（有无与取值都算合并键）。
    let mut accumulator = AssistantStreamAccumulator::new();
    accumulator.push(timed(1, tool_delta(0, "c1", Some("read"), "a")));
    accumulator.push(timed(2, tool_delta(0, "c1", None, "b")));
    accumulator.push(timed(3, tool_delta(0, "c1", Some("read"), "c")));
    accumulator.push(timed(4, tool_delta(0, "c1", Some("write"), "d")));
    let records = accumulator.snapshot();
    assert_eq!(records.len(), 4, "name 的有无与取值都算合并键");
    assert_eq!(
        records[2],
        AssistantStreamRecord::ToolCallChunks {
            time0: 3,
            index: 0,
            dt: Vec::new(),
            id: tool_call_id("c1"),
            name: Some("read".into()),
            args: vec!["c".into()],
        }
    );

    // 负例 4：时间差不可表示（时间倒退）→ 开新 run（不是回错，也不并）。
    let mut accumulator = AssistantStreamAccumulator::new();
    accumulator.push(timed(10, text_delta(0, "a")));
    accumulator.push(timed(5, text_delta(0, "b")));
    assert_eq!(
        accumulator.snapshot(),
        vec![
            AssistantStreamRecord::TextChunks {
                time0: 10,
                index: 0,
                dt: Vec::new(),
                texts: vec!["a".into()],
            },
            AssistantStreamRecord::TextChunks {
                time0: 5,
                index: 0,
                dt: Vec::new(),
                texts: vec!["b".into()],
            },
        ]
    );

    // 负例 5：空 name 落成裸 chunk 记录（不进 run）。
    // （空 id 由 `ToolCallId` 的非空不变式保证构造不出来，这里只测空 name 那条路。）
    let mut accumulator = AssistantStreamAccumulator::new();
    accumulator.push(timed(3, tool_delta(2, "c1", Some(""), "{")));
    accumulator.push(timed(4, tool_delta(2, "c1", None, "}")));
    assert_eq!(
        accumulator.snapshot(),
        vec![
            AssistantStreamRecord::Chunk {
                time: 3,
                chunk: tool_delta(2, "c1", Some(""), "{"),
            },
            AssistantStreamRecord::ToolCallChunks {
                time0: 4,
                index: 2,
                dt: Vec::new(),
                id: tool_call_id("c1"),
                name: None,
                args: vec!["}".into()],
            },
        ]
    );

    // 非 delta 的 chunk 都落成裸 chunk 记录；夹在中间会截断合并（上一条不是 run）。
    let mut accumulator = AssistantStreamAccumulator::new();
    accumulator.push(timed(1, text_delta(0, "a")));
    accumulator.push(timed(2, block_start(0, ContentBlockType::Text)));
    accumulator.push(timed(3, text_delta(0, "b")));
    accumulator.push(timed(4, usage_chunk(1, 2)));
    accumulator.push(timed(5, finish_stop(None)));
    let records = accumulator.snapshot();
    assert_eq!(records.len(), 5);
    assert_eq!(
        records[0],
        AssistantStreamRecord::TextChunks {
            time0: 1,
            index: 0,
            dt: Vec::new(),
            texts: vec!["a".into()],
        }
    );
    assert!(matches!(records[1], AssistantStreamRecord::Chunk { .. }));
    assert_eq!(
        records[2],
        AssistantStreamRecord::TextChunks {
            time0: 3,
            index: 0,
            dt: Vec::new(),
            texts: vec!["b".into()],
        }
    );
    assert!(matches!(records[3], AssistantStreamRecord::Chunk { .. }));
    assert!(matches!(records[4], AssistantStreamRecord::Chunk { .. }));
}

// ---- P103-B14：展开（保留 delta 边界 + 重构时间戳） ----

#[test]
fn p103_b14_expand_assistant_stream() {
    let records = vec![
        AssistantStreamRecord::TextChunks {
            time0: 100,
            index: 1,
            dt: vec![5, 10],
            texts: vec!["a".into(), "".into(), "c".into()],
        },
        AssistantStreamRecord::ReasoningChunks {
            time0: 200,
            index: 2,
            dt: vec![7],
            texts: vec!["x".into(), "y".into()],
        },
        AssistantStreamRecord::ToolCallChunks {
            time0: 300,
            index: 3,
            dt: vec![1],
            id: tool_call_id("c1"),
            name: Some("read".into()),
            args: vec!["{".into(), "}".into()],
        },
        AssistantStreamRecord::Chunk {
            time: 400,
            chunk: usage_chunk(4, 5),
        },
        AssistantStreamRecord::ToolCallChunks {
            time0: 500,
            index: 4,
            dt: Vec::new(),
            id: tool_call_id("c2"),
            name: None,
            args: vec!["\"p\"".into()],
        },
    ];
    let chunks = expand_assistant_stream(&records).expect("records expand");
    assert_eq!(
        chunks.len(),
        3 + 2 + 2 + 1 + 1,
        "事件总数等于各 run 成员数之和 + 裸 chunk"
    );
    assert_eq!(chunks[0], timed(100, text_delta(1, "a")));
    assert_eq!(chunks[1], timed(105, text_delta(1, "")), "空成员也保留边界");
    assert_eq!(chunks[2], timed(115, text_delta(1, "c")));
    assert_eq!(chunks[3], timed(200, reasoning_delta(2, "x")));
    assert_eq!(chunks[4], timed(207, reasoning_delta(2, "y")));
    assert_eq!(
        chunks[5],
        timed(300, tool_delta(3, "c1", Some("read"), "{"))
    );
    assert_eq!(
        chunks[6],
        timed(301, tool_delta(3, "c1", Some("read"), "}"))
    );
    assert_eq!(chunks[7], timed(400, usage_chunk(4, 5)), "chunk 记录原样");
    assert_eq!(chunks[8], timed(500, tool_delta(4, "c2", None, "\"p\"")));

    // 时间戳按 time0 + csum(dt) 逐成员重构；贴近安全整数上界也不越界。
    let big = vec![AssistantStreamRecord::TextChunks {
        time0: 9_007_199_254_740_981,
        index: 0,
        dt: vec![5, 5],
        texts: vec!["a".into(), "b".into(), "c".into()],
    }];
    let chunks = expand_assistant_stream(&big).expect("member times stay safe");
    assert_eq!(
        chunks.iter().map(|item| item.time).collect::<Vec<_>>(),
        vec![
            9_007_199_254_740_981,
            9_007_199_254_740_986,
            9_007_199_254_740_991
        ]
    );

    // 空流展开成空。
    assert!(expand_assistant_stream(&[])
        .expect("empty stream")
        .is_empty());
}

// ---- P103-B15：非法 record 逐条拒（每条判到具体原因） ----

#[test]
fn p103_b15_expand_rejects_malformed() {
    // 1. 类型不认（Unknown 记录一条负例）：点名 record.type。
    expect_record_rejection(
        decode_record(json!({ "type": "mystery-record", "time0": 1 })),
        "\"mystery-record\"",
        "unsupported Assistant stream record",
    );
    // type 不是字符串 / 缺 type。
    expect_record_rejection(
        decode_record(json!({ "type": 7 })),
        "7",
        "unsupported Assistant stream record",
    );
    expect_record_rejection(
        decode_record(json!({ "time0": 1 })),
        "undefined",
        "unsupported Assistant stream record",
    );
    // 不是对象。
    expect_record_rejection(
        decode_record(json!("text-chunks")),
        "undefined",
        "must be a JSON object",
    );

    // 2. 键多 / 键少（exactKeys）。
    expect_record_rejection(
        decode_record(json!({
            "type": "text-chunks", "time0": 1, "index": 0, "dt": [], "texts": ["a"], "extra": 1
        })),
        "\"text-chunks\"",
        "must contain exactly type, time0, index, dt, texts",
    );
    expect_record_rejection(
        decode_record(json!({ "type": "text-chunks", "time0": 1, "index": 0, "texts": ["a"] })),
        "\"text-chunks\"",
        "must contain exactly type, time0, index, dt, texts",
    );
    expect_record_rejection(
        decode_record(json!({
            "type": "tool-call-chunks", "time0": 1, "index": 0, "dt": [],
            "id": "c1", "args": ["a"], "extra": 1
        })),
        "\"tool-call-chunks\"",
        "must contain exactly type, time0, index, dt, id, args",
    );
    expect_record_rejection(
        decode_record(
            json!({ "type": "chunk", "time": 1, "chunk": { "type": "bogus" }, "extra": 1 }),
        ),
        "\"chunk\"",
        "must contain exactly type, time, chunk",
    );

    // 3. dt 长度不对。
    expect_record_rejection(
        decode_record(json!({
            "type": "text-chunks", "time0": 1, "index": 0, "dt": [1, 2], "texts": ["a"]
        })),
        "\"text-chunks\"",
        "dt length must be one less than its members",
    );
    expect_record_rejection(
        decode_record(json!({
            "type": "tool-call-chunks", "time0": 1, "index": 0, "dt": [], "id": "c1", "args": ["a", "b"]
        })),
        "\"tool-call-chunks\"",
        "dt length must be one less than its members",
    );

    // 4. 负数 index。
    expect_record_rejection(
        decode_record(json!({
            "type": "text-chunks", "time0": 1, "index": -1, "dt": [], "texts": ["a"]
        })),
        "\"text-chunks\"",
        "index must be a non-negative safe integer",
    );

    // 5. 非安全整数时间：time0 越界 / 成员时间累加越界 / dt 成员越界。
    expect_record_rejection(
        decode_record(json!({
            "type": "text-chunks", "time0": 9_007_199_254_740_992u64, "index": 0, "dt": [], "texts": ["a"]
        })),
        "\"text-chunks\"",
        "time must be a safe integer",
    );
    expect_record_rejection(
        decode_record(json!({
            "type": "text-chunks", "time0": 9_007_199_254_740_990u64, "index": 0, "dt": [5], "texts": ["a", "b"]
        })),
        "\"text-chunks\"",
        "member times must stay safe integers",
    );
    expect_record_rejection(
        decode_record(json!({
            "type": "text-chunks", "time0": 1, "index": 0, "dt": [9_007_199_254_740_992u64], "texts": ["a", "b"]
        })),
        "\"text-chunks\"",
        "dt must contain safe integers",
    );

    // 6. 空成员。
    expect_record_rejection(
        decode_record(
            json!({ "type": "text-chunks", "time0": 1, "index": 0, "dt": [], "texts": [] }),
        ),
        "\"text-chunks\"",
        "texts must be non-empty",
    );
    expect_record_rejection(
        decode_record(json!({
            "type": "reasoning-chunks", "time0": 1, "index": 0, "dt": [], "texts": []
        })),
        "\"reasoning-chunks\"",
        "texts must be non-empty",
    );
    expect_record_rejection(
        decode_record(json!({
            "type": "tool-call-chunks", "time0": 1, "index": 0, "dt": [], "id": "c1", "args": []
        })),
        "\"tool-call-chunks\"",
        "args must be non-empty",
    );

    // 7. 空 id / 空 name。
    expect_record_rejection(
        decode_record(json!({
            "type": "tool-call-chunks", "time0": 1, "index": 0, "dt": [], "id": "", "args": ["a"]
        })),
        "\"tool-call-chunks\"",
        "id must be a non-empty string",
    );
    expect_record_rejection(
        decode_record(json!({
            "type": "tool-call-chunks", "time0": 1, "index": 0, "dt": [],
            "id": "c1", "name": "", "args": ["a"]
        })),
        "\"tool-call-chunks\"",
        "name must be a non-empty string",
    );

    // 8. 成员不是字符串 / 不是数组。
    expect_record_rejection(
        decode_record(json!({
            "type": "text-chunks", "time0": 1, "index": 0, "dt": [], "texts": ["a", 1]
        })),
        "\"text-chunks\"",
        "must be a string array",
    );
    expect_record_rejection(
        decode_record(json!({
            "type": "text-chunks", "time0": 1, "index": 0, "dt": [], "texts": "a"
        })),
        "\"text-chunks\"",
        "must be a string array",
    );

    // 9. 裸 chunk 记录：chunk 不是对象 / 不是合法 chunk / time 不是安全整数。
    expect_record_rejection(
        decode_record(json!({ "type": "chunk", "time": 1, "chunk": 5 })),
        "\"chunk\"",
        "raw chunk must be a lossless JSON object",
    );
    expect_record_rejection(
        decode_record(json!({ "type": "chunk", "time": 1, "chunk": { "type": "future-chunk" } })),
        "\"chunk\"",
        "raw chunk is not a valid stream chunk",
    );
    expect_record_rejection(
        decode_record(json!({
            "type": "chunk", "time": 9_007_199_254_740_992u64,
            "chunk": { "type": "usage", "usage": { "inputTokens": 1, "outputTokens": 2 } }
        })),
        "\"chunk\"",
        "time must be a safe integer",
    );

    // 10. 直接用 Rust 值构造出的非法记录（类型挡不住的那些：dt 长度 / 空成员 / 时间上界 / 空 name）也在
    // expand 处被拒。
    expect_record_rejection(
        AssistantStreamRecord::TextChunks {
            time0: 1,
            index: 0,
            dt: vec![1, 2],
            texts: vec!["a".into()],
        },
        "\"text-chunks\"",
        "dt length must be one less than its members",
    );
    expect_record_rejection(
        AssistantStreamRecord::TextChunks {
            time0: 1,
            index: 0,
            dt: Vec::new(),
            texts: Vec::new(),
        },
        "\"text-chunks\"",
        "texts must be non-empty",
    );
    expect_record_rejection(
        AssistantStreamRecord::TextChunks {
            time0: 9_007_199_254_740_992,
            index: 0,
            dt: Vec::new(),
            texts: vec!["a".into()],
        },
        "\"text-chunks\"",
        "time must be a safe integer",
    );
    expect_record_rejection(
        AssistantStreamRecord::ToolCallChunks {
            time0: 1,
            index: 0,
            dt: Vec::new(),
            id: tool_call_id("c1"),
            name: Some(String::new()),
            args: vec!["a".into()],
        },
        "\"tool-call-chunks\"",
        "name must be a non-empty string",
    );
    expect_record_rejection(
        AssistantStreamRecord::Chunk {
            time: 9_007_199_254_740_992,
            chunk: usage_chunk(1, 2),
        },
        "\"chunk\"",
        "time must be a safe integer",
    );

    // 11. Unknown 记录无条件拒：哪怕原始 JSON 形状合规也拒（方案 §5.2 / §6.1 规则 6 的 `Unknown` → 拒）。
    expect_record_rejection(
        AssistantStreamRecord::Unknown(json!({
            "type": "text-chunks", "time0": 7, "index": 0, "dt": [], "texts": ["wrapped"]
        })),
        "\"text-chunks\"",
        "Unknown records are rejected even when the raw JSON shape is valid",
    );
    // assemble_assistant_stream 对 Unknown 同样无条件拒（消息点名 record.type；形状不合的给具体原因）。
    let mut assembler = BlockAssembler::new();
    let err = assemble_assistant_stream(
        &[AssistantStreamRecord::Unknown(json!({
            "type": "text-chunks", "time0": 7, "index": 0, "dt": [], "texts": ["wrapped"]
        }))],
        &mut assembler,
    )
    .expect_err("Unknown records are rejected when feeding the assembler");
    assert_eq!(err.failure.code, LlmFailureCode::MalformedResponse);
    assert!(
        err.message().contains("\"text-chunks\""),
        "消息点名 record.type：{}",
        err.message()
    );
    let err = assemble_assistant_stream(
        &[AssistantStreamRecord::Unknown(json!({
            "type": "text-chunks", "time0": 1, "index": 0, "dt": [], "texts": []
        }))],
        &mut assembler,
    )
    .expect_err("malformed Unknown records are rejected with their reason");
    assert!(
        err.message().contains("texts must be non-empty"),
        "消息说明具体原因：{}",
        err.message()
    );

    // 12. 整份流里第 2 条坏：消息带下标（点名是哪条）。
    let err = expand_assistant_stream(&[
        decode_record(
            json!({ "type": "text-chunks", "time0": 1, "index": 0, "dt": [], "texts": ["ok"] }),
        ),
        decode_record(
            json!({ "type": "text-chunks", "time0": 1, "index": 0, "dt": [], "texts": [] }),
        ),
    ])
    .expect_err("the second record is malformed");
    assert_eq!(err.failure.code, LlmFailureCode::MalformedResponse);
    assert!(
        err.message().contains("record 1"),
        "消息带下标：{}",
        err.message()
    );
}

// ---- P103-B16：读取器 ----

#[test]
fn p103_b16_stream_readers() {
    // is_token_delta：非空文本 / 推理 / 工具参数增量，或带 name 的工具增量。
    assert!(!is_token_delta(&text_delta(0, "")));
    assert!(is_token_delta(&text_delta(0, "x")));
    assert!(is_token_delta(&reasoning_delta(0, "x")));
    assert!(!is_token_delta(&tool_delta(0, "c1", None, "")));
    assert!(is_token_delta(&tool_delta(0, "c1", None, "{")));
    assert!(
        is_token_delta(&tool_delta(0, "c1", Some("read"), "")),
        "带 name 的工具增量算一个 token"
    );
    assert!(!is_token_delta(&block_start(0, ContentBlockType::Text)));
    assert!(!is_token_delta(&block_end(0, text_block("x"))));
    assert!(!is_token_delta(&usage_chunk(1, 2)));
    assert!(!is_token_delta(&finish_stop(None)));

    // is_visible_chunk：文本 / 推理要非空白；其它块的 start / end 算，工具调用不算。
    assert!(!is_visible_chunk(&text_delta(0, " \n\t")));
    assert!(is_visible_chunk(&text_delta(0, "x")));
    assert!(is_visible_chunk(&reasoning_delta(0, "x")));
    assert!(!is_visible_chunk(&block_start(0, ContentBlockType::Text)));
    assert!(!is_visible_chunk(&block_start(
        0,
        ContentBlockType::Reasoning
    )));
    assert!(!is_visible_chunk(&block_start(
        0,
        ContentBlockType::ToolCall
    )));
    assert!(is_visible_chunk(&block_start(0, ContentBlockType::Image)));
    assert!(is_visible_chunk(&block_start(
        0,
        ContentBlockType::Other("future".into())
    )));
    assert!(!is_visible_chunk(&block_end(0, text_block("  "))));
    assert!(is_visible_chunk(&block_end(0, text_block("x"))));
    assert!(!is_visible_chunk(&block_end(0, reasoning_block("  "))));
    assert!(is_visible_chunk(&block_end(0, reasoning_block("x"))));
    assert!(!is_visible_chunk(&block_end(
        0,
        tool_call_block("c1", "read", "{}")
    )));
    assert!(is_visible_chunk(&block_end(
        0,
        ContentBlock::from_json(&json!({ "type": "image", "attachment": { "id": "img" } }))
    )));
    assert!(!is_visible_chunk(&usage_chunk(1, 2)));
    assert!(!is_visible_chunk(&finish_stop(None)));

    // chunk_has_visible_text：只有 text-delta 与闭合的 text 块。
    assert!(chunk_has_visible_text(&text_delta(0, "x")));
    assert!(!chunk_has_visible_text(&text_delta(0, "   ")));
    assert!(!chunk_has_visible_text(&reasoning_delta(0, "x")));
    assert!(chunk_has_visible_text(&block_end(0, text_block("x"))));
    assert!(!chunk_has_visible_text(&block_end(0, text_block(" "))));
    assert!(!chunk_has_visible_text(&block_end(0, reasoning_block("x"))));
    assert!(!chunk_has_visible_text(&block_start(
        0,
        ContentBlockType::Text
    )));
    assert!(!chunk_has_visible_text(&tool_delta(
        0,
        "c1",
        Some("read"),
        "{}"
    )));

    // run_first_token_time：跳过空成员；带 name 的 tool run 从首成员起算。
    let text_run = AssistantStreamRecord::TextChunks {
        time0: 10,
        index: 0,
        dt: vec![5, 5],
        texts: vec!["".into(), "a".into(), "b".into()],
    };
    assert_eq!(run_first_token_time(&text_run), Some(15));
    let empty_run = AssistantStreamRecord::TextChunks {
        time0: 10,
        index: 0,
        dt: vec![5],
        texts: vec!["".into(), "".into()],
    };
    assert_eq!(run_first_token_time(&empty_run), None);
    let named_tool = AssistantStreamRecord::ToolCallChunks {
        time0: 20,
        index: 1,
        dt: vec![9],
        id: tool_call_id("c1"),
        name: Some("read".into()),
        args: vec!["".into(), "".into()],
    };
    assert_eq!(
        run_first_token_time(&named_tool),
        Some(20),
        "带 name 的 tool run 从第一条成员起算"
    );
    let nameless_tool = AssistantStreamRecord::ToolCallChunks {
        time0: 20,
        index: 1,
        dt: vec![9],
        id: tool_call_id("c1"),
        name: None,
        args: vec!["".into(), "{".into()],
    };
    assert_eq!(run_first_token_time(&nameless_tool), Some(29));
    assert_eq!(
        run_first_token_time(&AssistantStreamRecord::Chunk {
            time: 1,
            chunk: text_delta(0, "x"),
        }),
        None
    );
    assert_eq!(
        run_first_token_time(&AssistantStreamRecord::Unknown(json!({ "type": "x" }))),
        None
    );

    // run_first_visible_time：第一条非空白文本 / 推理；tool run 没有。
    let visible_run = AssistantStreamRecord::TextChunks {
        time0: 10,
        index: 0,
        dt: vec![3, 4],
        texts: vec!["  ".into(), "x".into(), "y".into()],
    };
    assert_eq!(run_first_visible_time(&visible_run), Some(13));
    assert_eq!(run_first_visible_time(&named_tool), None);
    let blank_reasoning = AssistantStreamRecord::ReasoningChunks {
        time0: 1,
        index: 0,
        dt: vec![1],
        texts: vec![" ".into(), "\n".into()],
    };
    assert_eq!(run_first_visible_time(&blank_reasoning), None);

    // assistant_stream_first_token_time：跳过非 token 的记录与空 delta。
    let stream = vec![
        AssistantStreamRecord::Chunk {
            time: 1,
            chunk: block_start(0, ContentBlockType::Text),
        },
        AssistantStreamRecord::Chunk {
            time: 2,
            chunk: text_delta(0, ""),
        },
        AssistantStreamRecord::TextChunks {
            time0: 10,
            index: 0,
            dt: vec![5],
            texts: vec!["".into(), "x".into()],
        },
    ];
    assert_eq!(assistant_stream_first_token_time(&stream), Some(15));
    assert_eq!(
        assistant_stream_first_token_time(&[AssistantStreamRecord::Chunk {
            time: 4,
            chunk: text_delta(0, "x"),
        }]),
        Some(4)
    );
    assert_eq!(
        assistant_stream_first_token_time(&[
            AssistantStreamRecord::Chunk {
                time: 4,
                chunk: usage_chunk(1, 2),
            },
            AssistantStreamRecord::Unknown(json!({ "type": "x" })),
        ]),
        None
    );

    // assistant_stream_has_visible_content / assistant_stream_has_visible_text。
    assert!(!assistant_stream_has_visible_content(&[
        AssistantStreamRecord::Chunk {
            time: 1,
            chunk: usage_chunk(1, 2),
        },
        AssistantStreamRecord::Chunk {
            time: 2,
            chunk: finish_stop(None),
        },
        AssistantStreamRecord::Chunk {
            time: 3,
            chunk: tool_delta(0, "c1", Some("read"), "{}"),
        },
    ]));
    assert!(!assistant_stream_has_visible_content(&[
        AssistantStreamRecord::TextChunks {
            time0: 1,
            index: 0,
            dt: vec![1],
            texts: vec![" ".into(), "\t".into()],
        }
    ]));
    assert!(assistant_stream_has_visible_content(&[
        AssistantStreamRecord::Chunk {
            time: 1,
            chunk: block_end(0, text_block("x")),
        }
    ]));
    assert!(!assistant_stream_has_visible_text(&[
        AssistantStreamRecord::ReasoningChunks {
            time0: 1,
            index: 0,
            dt: Vec::new(),
            texts: vec!["x".into()],
        }
    ]));
    assert!(!assistant_stream_has_visible_text(&[
        AssistantStreamRecord::TextChunks {
            time0: 1,
            index: 0,
            dt: Vec::new(),
            texts: vec!["  ".into()],
        }
    ]));
    assert!(assistant_stream_has_visible_text(&[
        AssistantStreamRecord::TextChunks {
            time0: 1,
            index: 0,
            dt: Vec::new(),
            texts: vec!["x".into()],
        }
    ]));
    assert!(assistant_stream_has_visible_text(&[
        AssistantStreamRecord::Chunk {
            time: 1,
            chunk: text_delta(0, "x"),
        }
    ]));
    assert!(assistant_stream_has_visible_text(&[
        AssistantStreamRecord::Chunk {
            time: 1,
            chunk: block_end(0, text_block("x")),
        }
    ]));

    // last_assistant_stream_chunk 从后往前；assistant_stream_chunks 按流顺序列全部。
    let stream = vec![
        AssistantStreamRecord::Chunk {
            time: 1,
            chunk: block_start(0, ContentBlockType::Text),
        },
        AssistantStreamRecord::TextChunks {
            time0: 2,
            index: 0,
            dt: Vec::new(),
            texts: vec!["x".into()],
        },
        AssistantStreamRecord::Chunk {
            time: 3,
            chunk: usage_chunk(1, 2),
        },
        AssistantStreamRecord::Chunk {
            time: 4,
            chunk: block_start(1, ContentBlockType::Text),
        },
        AssistantStreamRecord::Chunk {
            time: 5,
            chunk: usage_chunk(3, 4),
        },
        AssistantStreamRecord::Chunk {
            time: 6,
            chunk: finish_stop(None),
        },
    ];
    assert_eq!(
        last_assistant_stream_chunk(&stream, RawStreamChunkType::Usage),
        Some(&usage_chunk(3, 4)),
        "从后往前找最后一条 usage"
    );
    assert_eq!(
        last_assistant_stream_chunk(&stream, RawStreamChunkType::BlockStart),
        Some(&block_start(1, ContentBlockType::Text))
    );
    assert_eq!(
        last_assistant_stream_chunk(&stream, RawStreamChunkType::Finish),
        Some(&finish_stop(None))
    );
    assert_eq!(
        last_assistant_stream_chunk(&stream, RawStreamChunkType::BlockEnd),
        None
    );
    assert_eq!(
        assistant_stream_chunks(&stream, RawStreamChunkType::Usage),
        vec![&usage_chunk(1, 2), &usage_chunk(3, 4)]
    );
    assert_eq!(
        assistant_stream_chunks(&stream, RawStreamChunkType::BlockStart).len(),
        2
    );
    assert!(assistant_stream_chunks(&stream, RawStreamChunkType::BlockEnd).is_empty());

    // join_assistant_stream_text：text-chunks 的成员与裸 text-delta 按流顺序拼；推理 / 工具不算。
    let stream = vec![
        AssistantStreamRecord::Chunk {
            time: 1,
            chunk: text_delta(0, "He"),
        },
        AssistantStreamRecord::ReasoningChunks {
            time0: 2,
            index: 1,
            dt: Vec::new(),
            texts: vec!["why".into()],
        },
        AssistantStreamRecord::TextChunks {
            time0: 3,
            index: 0,
            dt: vec![1],
            texts: vec!["ll".into(), "o".into()],
        },
        AssistantStreamRecord::ToolCallChunks {
            time0: 4,
            index: 2,
            dt: Vec::new(),
            id: tool_call_id("c1"),
            name: None,
            args: vec!["{}".into()],
        },
        AssistantStreamRecord::Unknown(json!({ "type": "future" })),
        AssistantStreamRecord::Chunk {
            time: 5,
            chunk: text_delta(0, "!"),
        },
    ];
    assert_eq!(join_assistant_stream_text(&stream), "Hello!");
    assert_eq!(join_assistant_stream_text(&[]), "");
}

// ---- P103-B17：两条往返（chunk 流 → 装配 == compact record → 展开 / 折叠 → 装配） ----

#[test]
fn p103_b17_roundtrip_chunks_through_records() {
    let stream = vec![
        timed(1_000, block_start(0, ContentBlockType::Text)),
        timed(1_005, text_delta(0, "Hel")),
        timed(1_012, text_delta(0, "lo ")),
        timed(1_020, block_end(0, text_block("Hello "))),
        timed(1_030, block_start(1, ContentBlockType::Reasoning)),
        timed(1_035, reasoning_delta(1, "th")),
        timed(1_041, reasoning_delta(1, "ink")),
        timed(1_050, block_end(1, reasoning_block("think"))),
        timed(1_060, block_start(2, ContentBlockType::ToolCall)),
        timed(1_066, tool_delta(2, "c1", Some("read"), "{\"pa")),
        timed(1_075, tool_delta(2, "c1", Some("read"), "th\":\"a\"}")),
        timed(
            1_085,
            block_end(2, tool_call_block("c1", "read", "{\"path\":\"a\"}")),
        ),
        timed(1_090, usage_chunk(10, 5)),
        timed(
            1_100,
            finish_stop(Some(replay(Some(vec![
                json!({ "block": 0 }),
                json!({ "block": 1 }),
                json!({ "block": 2 }),
            ])))),
        ),
    ];

    // 路径 A：chunk 流直接进装配器。
    let mut direct = BlockAssembler::new();
    for item in &stream {
        direct.push(item.chunk.clone());
    }

    // 路径 B：chunk 流 → 累加器 → compact records → 展开 → 装配器。
    let mut accumulator = AssistantStreamAccumulator::new();
    for item in &stream {
        accumulator.push(item.clone());
    }
    let records = accumulator.snapshot();
    let expanded = expand_assistant_stream(&records).expect("records expand");
    assert_eq!(
        expanded, stream,
        "compact records 展开后逐条 chunk 与时间戳都还原"
    );
    let mut via_expand = BlockAssembler::new();
    for item in &expanded {
        via_expand.push(item.chunk.clone());
    }

    // 路径 C：记录直接喂装配器（run 整段一条 delta，不展开成员）。
    let mut via_records = BlockAssembler::new();
    assemble_assistant_stream(&records, &mut via_records).expect("records push into the assembler");

    // 路径 D：records 过一遍 JSON（落盘边界）再展开 / 装配。
    let wire = Value::Array(records.iter().map(AssistantStreamRecord::to_json).collect());
    let decoded: Vec<AssistantStreamRecord> =
        serde_json::from_value(wire.clone()).expect("wire decodes");
    assert_eq!(decoded, records, "compact records 的 wire 往返无损");
    let mut via_wire = BlockAssembler::new();
    for item in &expand_assistant_stream(&decoded).expect("decoded records expand") {
        via_wire.push(item.chunk.clone());
    }

    for (name, other) in [
        ("展开重组", &via_expand),
        ("记录直喂", &via_records),
        ("经 wire 往返", &via_wire),
    ] {
        assert_eq!(
            direct.blocks().expect("blocks assemble"),
            other.blocks().expect("blocks assemble"),
            "{name} 的 blocks 相等"
        );
        assert_eq!(direct.usage(), other.usage(), "{name} 的 usage 相等");
        assert_eq!(direct.finish(), other.finish(), "{name} 的 finish 相等");
        let left = direct
            .replay_state()
            .expect("replay assembles")
            .expect("envelope kept");
        let right = other
            .replay_state()
            .expect("replay assembles")
            .expect("envelope kept");
        assert_eq!(left, right, "{name} 的 replay_state 相等");
        assert_eq!(
            left.blocks, right.blocks,
            "{name} 的 replayState.blocks 相等"
        );
    }

    // 期望值本身也在：3 个块 + usage + stop + 没被裁的 replay 信封。
    assert_eq!(
        direct.blocks().expect("blocks assemble"),
        vec![
            text_block("Hello "),
            reasoning_block("think"),
            tool_call_block("c1", "read", "{\"path\":\"a\"}"),
        ]
    );
    assert_eq!(
        direct.usage(),
        Some(TokenUsage {
            input_tokens: 10,
            output_tokens: 5,
            total_tokens: Some(15),
            cache_read_tokens: None,
            cache_write_tokens: None,
            reasoning_tokens: None,
            extra: Default::default(),
        })
    );
    assert_eq!(direct.finish(), FinishReason::Stop);
    let replay_state = direct
        .replay_state()
        .expect("replay assembles")
        .expect("envelope kept");
    assert_eq!(
        replay_state.blocks,
        Some(vec![
            json!({ "block": 0 }),
            json!({ "block": 1 }),
            json!({ "block": 2 }),
        ])
    );

    // 第二条流：max-tokens 截断在两条路径上也一致（块丢 tool-call，replayState.blocks 同步裁）。
    let truncated = vec![
        timed(2_000, block_start(0, ContentBlockType::Text)),
        timed(2_001, text_delta(0, "cut")),
        timed(2_002, block_end(0, text_block("cut"))),
        timed(2_003, block_start(1, ContentBlockType::ToolCall)),
        timed(2_004, tool_delta(1, "c2", Some("write"), "{}")),
        timed(2_005, block_end(1, tool_call_block("c2", "write", "{}"))),
        timed(2_006, usage_chunk(2, 1)),
        timed(
            2_007,
            finish_max_tokens(Some(replay(Some(vec![
                json!({ "block": 0 }),
                json!({ "block": 1 }),
            ])))),
        ),
    ];
    let mut direct = BlockAssembler::new();
    for item in &truncated {
        direct.push(item.chunk.clone());
    }
    let mut accumulator = AssistantStreamAccumulator::new();
    for item in &truncated {
        accumulator.push(item.clone());
    }
    let records = accumulator.snapshot();
    let mut other = BlockAssembler::new();
    assemble_assistant_stream(&records, &mut other).expect("records push into the assembler");
    assert_eq!(
        direct.blocks().expect("blocks assemble"),
        other.blocks().expect("blocks assemble")
    );
    assert_eq!(
        direct.blocks().expect("blocks assemble"),
        vec![text_block("cut")]
    );
    assert_eq!(
        direct
            .replay_state()
            .expect("replay assembles")
            .expect("envelope kept")
            .blocks,
        Some(vec![json!({ "block": 0 })])
    );
    assert_eq!(
        direct.replay_state().expect("replay assembles"),
        other.replay_state().expect("replay assembles")
    );
    assert_eq!(direct.finish(), other.finish());
    assert_eq!(direct.usage(), other.usage());
}
