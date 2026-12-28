//! P1-03 / T1 的契约用例（账本 P103-B1–B8 + 闸门 / 服务面）：
//! 流式词汇、finish reason、TokenUsage、失败事实、失败码表、中立面源码断言、prepared call 一次性、
//! 失败归一、请求前闸门（fail-closed）、适配器注册面与重试策略解析。

// 测试夹具实现 `ChunkSink` / `LlmAdapter`（端口回 `Result<_, LlmError>`）；`LlmError` 的大小由方案
// §5.3 的失败事实形状决定，例外就近关在本测试目标。
#![allow(clippy::result_large_err)]

mod support;

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

use cordis_core::{Context, Event, Fiber, Hook};
use dsh_core::cancel::{CancelReason, CancelToken};
use dsh_core::llm::{
    classify_detail, extract_text_content, BackoffConfig, ChunkSink, FinishReason, GenerateRequest,
    LlmAdapter, LlmError, LlmFailure, LlmFailureCode, LlmRuntime, LlmServicePlugin, ProviderInfo,
    ResolvedModelInfo, ResolvedRetryPolicy, RetryPolicyConfig, StreamChunk, StreamGate, TokenUsage,
    BUILTIN_FAILURE_CODES, DEFAULT_RETRYABLE_CODES, LLM, RETRY_CHOICE_CODES,
};
use dsh_core::llm_checkpoint::LlmCheckpointPlugin;
use dsh_core::session::SessionId;
use dsh_core::session_checkpoint_policy::{CheckpointPolicyPlugin, SESSION_CHECKPOINT_POLICY};
use dsh_core::values::{CallConfig, ContentBlock, TextBlock};
use serde_json::{json, Value};
use support::runtime::{block_on, setup_store};

// ---- 测试夹具 ----

fn finish_stop() -> StreamChunk {
    StreamChunk::Finish {
        reason: FinishReason::Stop,
        replay_state: None,
        request_id: None,
        trace_id: None,
    }
}

#[derive(Default)]
struct RecordingSink {
    chunks: Vec<StreamChunk>,
}

impl ChunkSink for RecordingSink {
    fn chunk(&mut self, chunk: StreamChunk) -> Result<(), LlmError> {
        self.chunks.push(chunk);
        Ok(())
    }
}

impl RecordingSink {
    fn finish_count(&self) -> usize {
        self.chunks.iter().filter(|chunk| chunk.is_finish()).count()
    }
}

#[derive(Clone)]
enum Behavior {
    FinishStop,
    NoFinish,
    Fail(LlmFailure),
    EmitThenFail(LlmFailure),
    FinishThenFail(LlmFailure),
}

struct TestAdapter {
    calls: Rc<Cell<usize>>,
    behavior: Behavior,
}

impl TestAdapter {
    fn new(calls: &Rc<Cell<usize>>, behavior: Behavior) -> Self {
        TestAdapter {
            calls: Rc::clone(calls),
            behavior,
        }
    }
}

impl LlmAdapter for TestAdapter {
    fn stream(&self, _request: &GenerateRequest, sink: &mut dyn ChunkSink) -> Result<(), LlmError> {
        self.calls.set(self.calls.get() + 1);
        match &self.behavior {
            Behavior::FinishStop => {
                sink.chunk(finish_stop())?;
                Ok(())
            }
            Behavior::NoFinish => Ok(()),
            Behavior::Fail(failure) => Err(LlmError::new(failure.clone())),
            Behavior::EmitThenFail(failure) => {
                sink.chunk(StreamChunk::TextDelta {
                    index: 0,
                    text: "partial".to_string(),
                })?;
                Err(LlmError::new(failure.clone()))
            }
            Behavior::FinishThenFail(failure) => {
                sink.chunk(finish_stop())?;
                Err(LlmError::new(failure.clone()))
            }
        }
    }
}

/// 覆盖 `resolve_model` 与 `provider_retry_policy` 两个可选钩子的适配器。
struct RichAdapter {
    calls: Rc<Cell<usize>>,
    model: ResolvedModelInfo,
    retry_policy: Option<ResolvedRetryPolicy>,
    reported_name: Option<String>,
}

impl LlmAdapter for RichAdapter {
    fn provider_info(&self, provider: &str) -> ProviderInfo {
        ProviderInfo {
            id: provider.to_string(),
            name: self
                .reported_name
                .clone()
                .unwrap_or_else(|| "rich provider".to_string()),
        }
    }

    fn provider_retry_policy(&self, _provider: &str) -> Option<ResolvedRetryPolicy> {
        self.retry_policy.clone()
    }

    fn resolve_model(&self, _provider: &str, _model: &str) -> Result<ResolvedModelInfo, LlmError> {
        Ok(self.model.clone())
    }

    fn stream(&self, _request: &GenerateRequest, sink: &mut dyn ChunkSink) -> Result<(), LlmError> {
        self.calls.set(self.calls.get() + 1);
        sink.chunk(finish_stop())?;
        Ok(())
    }
}

struct LlmHarness {
    root: Context,
    llm: Rc<LlmRuntime>,
    /// 持有 llm 插件的 fiber 句柄（活到测试结束；不显式卸载）。
    _fiber: Fiber,
}

fn llm_harness() -> LlmHarness {
    let root = Context::root();
    let fiber = root
        .plugin(LlmServicePlugin, Value::Null)
        .expect("mount llm plugin");
    block_on(fiber.await_settled()).expect("llm plugin active");
    let llm = root.get(&LLM).expect("llm service");
    LlmHarness {
        root,
        llm,
        _fiber: fiber,
    }
}

fn register(harness: &LlmHarness, provider: &str, adapter: Rc<dyn LlmAdapter>) {
    harness
        .llm
        .register_adapter(vec![provider.to_string()], adapter)
        .expect("register adapter");
}

fn request(provider: &str, model: &str) -> GenerateRequest {
    GenerateRequest::new(provider, model)
}

// ---- P103-B1：7 种 chunk 的 wire 形状 ----

/// P103-B1：7 种流式 chunk 的 `type` 标签与字段名逐字等于上游；未知 `type` 在词汇层拒。
#[test]
fn p103_b1_stream_chunk_wire_shape() {
    let block_start = StreamChunk::BlockStart {
        index: 0,
        block_type: dsh_core::llm::ContentBlockType::Text,
    };
    assert_eq!(
        serde_json::to_value(&block_start).unwrap(),
        json!({"type": "block-start", "index": 0, "blockType": "text"})
    );
    assert_eq!(
        StreamChunk::TextDelta {
            index: 0,
            text: "hi".to_string(),
        }
        .to_json(),
        json!({"type": "text-delta", "index": 0, "text": "hi"})
    );
    assert_eq!(
        StreamChunk::ReasoningDelta {
            index: 1,
            text: "why".to_string(),
        }
        .to_json(),
        json!({"type": "reasoning-delta", "index": 1, "text": "why"})
    );
    let tool_delta = StreamChunk::ToolCallDelta {
        index: 2,
        id: dsh_core::values::ToolCallId::new("c1").expect("tool call id"),
        name: Some("read".to_string()),
        arguments_delta: "{".to_string(),
    };
    assert_eq!(
        serde_json::to_value(&tool_delta).unwrap(),
        json!({
            "type": "tool-call-delta",
            "index": 2,
            "id": "c1",
            "name": "read",
            "argumentsDelta": "{"
        })
    );
    // `name` 可选：不给就不出现这个键。
    let tool_delta_without_name = StreamChunk::ToolCallDelta {
        index: 2,
        id: dsh_core::values::ToolCallId::new("c1").expect("tool call id"),
        name: None,
        arguments_delta: "}".to_string(),
    };
    assert_eq!(
        serde_json::to_value(&tool_delta_without_name).unwrap(),
        json!({"type": "tool-call-delta", "index": 2, "id": "c1", "argumentsDelta": "}"})
    );
    let block_end = StreamChunk::BlockEnd {
        index: 0,
        block: ContentBlock::Text(TextBlock {
            text: "hi".to_string(),
            extra: Default::default(),
        }),
    };
    assert_eq!(
        serde_json::to_value(&block_end).unwrap(),
        json!({"type": "block-end", "index": 0, "block": {"type": "text", "text": "hi"}})
    );
    let usage = StreamChunk::Usage {
        usage: TokenUsage {
            input_tokens: 3,
            output_tokens: 4,
            total_tokens: None,
            cache_read_tokens: None,
            cache_write_tokens: None,
            reasoning_tokens: None,
            extra: Default::default(),
        },
    };
    assert_eq!(
        serde_json::to_value(&usage).unwrap(),
        json!({"type": "usage", "usage": {"inputTokens": 3, "outputTokens": 4}})
    );
    let finish = StreamChunk::Finish {
        reason: FinishReason::Stop,
        replay_state: None,
        request_id: Some("r1".to_string()),
        trace_id: Some("t1".to_string()),
    };
    assert_eq!(
        serde_json::to_value(&finish).unwrap(),
        json!({
            "type": "finish",
            "reason": {"kind": "stop"},
            "requestId": "r1",
            "traceId": "t1"
        })
    );

    // 每个变体都能从自己的 wire 形状读回（逐键往返）。
    for chunk in [
        block_start,
        StreamChunk::TextDelta {
            index: 0,
            text: "hi".to_string(),
        },
        StreamChunk::ReasoningDelta {
            index: 1,
            text: "why".to_string(),
        },
        tool_delta,
        block_end,
        usage,
        finish,
    ] {
        let value = chunk.to_json();
        assert_eq!(
            StreamChunk::from_json(&value).expect("chunk decodes"),
            chunk,
            "round trip through JSON: {value}"
        );
    }

    // 未知 `type` 在词汇层拒（MALFORMED_RESPONSE）。
    let err = StreamChunk::from_json(&json!({"type": "audio-delta", "index": 0}))
        .expect_err("unknown chunk type is rejected");
    assert_eq!(err.code(), &LlmFailureCode::MalformedResponse);

    // 未知块标签在 blockType 上原样保留（装配层才判它）。
    let unknown_type = dsh_core::llm::ContentBlockType::from("hologram");
    assert_eq!(unknown_type.as_str(), "hologram");
    assert_eq!(
        serde_json::to_value(StreamChunk::BlockStart {
            index: 0,
            block_type: unknown_type,
        })
        .unwrap(),
        json!({"type": "block-start", "index": 0, "blockType": "hologram"})
    );
}

// ---- P103-B2：finish reason 词汇 ----

/// P103-B2：finish reason 5 个成员（`max-tokens` 可选带 `maxTokens`，`aborted` / `error` 必带 `failure`）；
/// 未知 `kind` 拒。
#[test]
fn p103_b2_finish_reason_vocabulary() {
    assert_eq!(FinishReason::Stop.to_json(), json!({"kind": "stop"}));
    assert_eq!(
        FinishReason::ToolCalls.to_json(),
        json!({"kind": "tool-calls"})
    );
    assert_eq!(
        FinishReason::MaxTokens { max_tokens: None }.to_json(),
        json!({"kind": "max-tokens"})
    );
    assert_eq!(
        FinishReason::MaxTokens {
            max_tokens: Some(16)
        }
        .to_json(),
        json!({"kind": "max-tokens", "maxTokens": 16})
    );
    let aborted_failure = LlmFailure::new("cancelled by caller", "ABORTED");
    let aborted = FinishReason::Aborted {
        failure: aborted_failure.clone(),
    };
    assert_eq!(
        aborted.to_json(),
        json!({"kind": "aborted", "failure": {"message": "cancelled by caller", "code": "ABORTED"}})
    );
    let error_failure = LlmFailure::new("rate limited", "RATE_LIMIT").with_status(429);
    let error = FinishReason::Error {
        failure: error_failure.clone(),
    };
    assert_eq!(
        error.to_json(),
        json!({
            "kind": "error",
            "failure": {"message": "rate limited", "code": "RATE_LIMIT", "status": 429}
        })
    );

    // 正例全部能读回（未知 kind 之外的往返）。
    for reason in [
        FinishReason::Stop,
        FinishReason::ToolCalls,
        FinishReason::MaxTokens { max_tokens: None },
        FinishReason::MaxTokens {
            max_tokens: Some(16),
        },
        aborted,
        error,
    ] {
        let value = reason.to_json();
        assert_eq!(
            FinishReason::from_json(&value).expect("finish reason decodes"),
            reason,
            "round trip: {value}"
        );
    }
    assert_eq!(FinishReason::Stop.kind_str(), "stop");
    assert_eq!(FinishReason::ToolCalls.kind_str(), "tool-calls");
    assert_eq!(
        FinishReason::MaxTokens { max_tokens: None }.kind_str(),
        "max-tokens"
    );
    assert_eq!(
        FinishReason::Aborted {
            failure: aborted_failure.clone()
        }
        .kind_str(),
        "aborted"
    );
    assert_eq!(
        FinishReason::Error {
            failure: error_failure
        }
        .kind_str(),
        "error"
    );

    // 未知 kind 在词汇层拒（MALFORMED_RESPONSE）。
    let err = FinishReason::from_json(&json!({"kind": "context-limit"}))
        .expect_err("unknown finish kind is rejected");
    assert_eq!(err.code(), &LlmFailureCode::MalformedResponse);
    // 错的形状（aborted 缺 failure）也拒。
    let err = FinishReason::from_json(&json!({"kind": "aborted"}))
        .expect_err("aborted without a failure is rejected");
    assert_eq!(err.code(), &LlmFailureCode::MalformedResponse);
}

// ---- P103-B3：TokenUsage 的计数互不相交 ----

/// P103-B3：复用 `values::TokenUsage`；缓存输入另算；`totalTokens` 只在给定时出现；未知字段保留。
#[test]
fn p103_b3_token_usage_disjoint() {
    // llm re-export 与 values 是同一个类型（只有一份）。
    assert_eq!(
        std::any::TypeId::of::<dsh_core::llm::TokenUsage>(),
        std::any::TypeId::of::<dsh_core::values::TokenUsage>()
    );
    let bare = TokenUsage {
        input_tokens: 10,
        output_tokens: 5,
        total_tokens: None,
        cache_read_tokens: None,
        cache_write_tokens: None,
        reasoning_tokens: None,
        extra: Default::default(),
    };
    let value = serde_json::to_value(&bare).unwrap();
    assert_eq!(value, json!({"inputTokens": 10, "outputTokens": 5}));
    assert!(
        value.get("totalTokens").is_none(),
        "totalTokens is omitted unless it was given"
    );
    assert!(value.get("cacheReadTokens").is_none());
    assert!(value.get("cacheWriteTokens").is_none());
    assert!(value.get("reasoningTokens").is_none());

    let full = TokenUsage {
        input_tokens: 10,
        output_tokens: 5,
        total_tokens: Some(54),
        cache_read_tokens: Some(30),
        cache_write_tokens: Some(7),
        reasoning_tokens: Some(2),
        extra: Default::default(),
    };
    let value = serde_json::to_value(&full).unwrap();
    assert_eq!(
        value,
        json!({
            "inputTokens": 10,
            "outputTokens": 5,
            "totalTokens": 54,
            "cacheReadTokens": 30,
            "cacheWriteTokens": 7,
            "reasoningTokens": 2
        })
    );
    // 缓存读 / 写另算：不改 inputTokens 本身（互不相交）。
    assert_eq!(value["inputTokens"], json!(10));
    let round = serde_json::from_value::<TokenUsage>(value).expect("round trip");
    assert_eq!(round, full);

    // 未知字段原样保留。
    let with_extra = json!({
        "inputTokens": 1,
        "outputTokens": 2,
        "totalTokens": 3,
        "futureField": {"a": 1}
    });
    let decoded: TokenUsage = serde_json::from_value(with_extra.clone()).expect("decode");
    assert_eq!(decoded.total_tokens, Some(3));
    assert_eq!(decoded.extra.get("futureField"), Some(&json!({"a": 1})));
    assert_eq!(serde_json::to_value(&decoded).unwrap(), with_extra);
}

// ---- P103-B4：LlmFailure 的事实字段 ----

/// P103-B4：`LlmFailure` 的事实字段（`message` / `code` / 可选 4 个），**缺的不发明**、非法值不写。
#[test]
fn p103_b4_failure_facts() {
    let full = LlmFailure::new("rate limited", "RATE_LIMIT")
        .with_status(429)
        .with_provider_retry_after_ms(2000.0)
        .with_request_id("r1")
        .with_trace_id("t1");
    assert_eq!(
        serde_json::to_value(&full).unwrap(),
        json!({
            "message": "rate limited",
            "code": "RATE_LIMIT",
            "status": 429,
            "providerRetryAfterMs": 2000,
            "requestId": "r1",
            "traceId": "t1"
        })
    );
    let decoded: LlmFailure =
        serde_json::from_value(serde_json::to_value(&full).unwrap()).expect("round trip");
    assert_eq!(decoded, full);

    // 只有 trace id 的 401：不回填 request id、不发明延迟。
    let only_trace = LlmFailure::new("unauthorized", "AUTH")
        .with_status(401)
        .with_trace_id("t1");
    let value = serde_json::to_value(&only_trace).unwrap();
    assert_eq!(
        value,
        json!({"message": "unauthorized", "code": "AUTH", "status": 401, "traceId": "t1"})
    );
    assert!(value.get("requestId").is_none());
    assert!(value.get("providerRetryAfterMs").is_none());

    // 越界 / 非正 / 空串都不写（不静默截断、不写空值）。
    let invalid = LlmFailure::new("bad values", "SERVER")
        .with_status(99)
        .with_status(600)
        .with_provider_retry_after_ms(0.0)
        .with_provider_retry_after_ms(-5.0)
        .with_provider_retry_after_ms(f64::NAN)
        .with_provider_retry_after_ms(f64::INFINITY)
        .with_request_id("")
        .with_trace_id("");
    assert_eq!(invalid.status, None);
    assert_eq!(invalid.provider_retry_after_ms, None);
    assert_eq!(invalid.request_id, None);
    assert_eq!(invalid.trace_id, None);
    assert_eq!(
        serde_json::to_value(&invalid).unwrap(),
        json!({"message": "bad values", "code": "SERVER"})
    );

    // 边界内的状态码与正整数延迟会写；非正延迟向上取整成至少 1 ms。
    let ok = LlmFailure::new("ok", "SERVER")
        .with_status(500)
        .with_status(599)
        .with_provider_retry_after_ms(0.2);
    assert_eq!(ok.status, Some(599));
    assert_eq!(ok.provider_retry_after_ms, Some(1));

    // 日志里读到的未知字段被忽略（失败事实不需要认识未来字段）。
    let foreign: LlmFailure = serde_json::from_value(json!({
        "message": "m",
        "code": "HTTP_404",
        "status": 404,
        "offloadImages": 3
    }))
    .expect("decode");
    assert_eq!(foreign.code, LlmFailureCode::HttpStatus(404));
    assert_eq!(foreign.status, Some(404));

    // LlmError：码 / 消息 / cause / Display。
    let error = LlmError::new(full.clone()).with_cause("transport: reset");
    assert_eq!(error.code(), &LlmFailureCode::RateLimit);
    assert_eq!(error.message(), "rate limited");
    assert_eq!(error.cause(), Some("transport: reset"));
    assert!(error.to_string().contains("RATE_LIMIT"));
    assert!(error.to_string().contains("transport: reset"));
}

// ---- P103-B5：失败码表 + retryChoice + 缺省可重试集合 ----

/// P103-B5：24 个内置码的 `as_str` 逐项；9 个 `retry_choice`；`HTTP_404` 合成；`Custom` 透传。
#[test]
fn p103_b5_failure_code_table() {
    assert_eq!(BUILTIN_FAILURE_CODES.len(), 24);
    let expected = [
        "ABORTED",
        "AUTH",
        "CONTENT_REFUSED",
        "CONTEXT_WINDOW_EXCEEDED",
        "EMPTY_RESPONSE",
        "INVALID_CONFIG",
        "INVALID_CREDENTIAL",
        "INVALID_PREPARED_CALL",
        "INVALID_REQUEST",
        "INVALID_REPLAY_STATE",
        "INVALID_TOOL_ARGUMENTS",
        "MALFORMED_RESPONSE",
        "MISSING_CREDENTIAL",
        "NO_ADAPTER",
        "QUOTA",
        "RATE_LIMIT",
        "SERVER",
        "STREAM_CLOSED",
        "TIMEOUT",
        "TRANSPORT",
        "UNKNOWN_MODEL",
        "UNSUPPORTED_CONTENT",
        "UNSUPPORTED_REASONING_EFFORT",
        "DUPLICATE_ADAPTER",
    ];
    assert_eq!(BUILTIN_FAILURE_CODES, expected);
    let builtin = LlmFailureCode::all_builtin();
    assert_eq!(builtin.len(), 24);
    for (code, raw) in builtin.iter().zip(expected.iter()) {
        assert_eq!(code.as_str(), *raw, "as_str for a builtin code");
        assert_eq!(LlmFailureCode::parse(raw), *code, "parse({raw})");
        assert_eq!(LlmFailureCode::from(*raw), *code, "From<&str>({raw})");
        assert_eq!(code.to_string(), *raw);
    }
    // 内置码的 JSON 形状就是那个大写词。
    let value = serde_json::to_value(&builtin[0]).unwrap();
    assert_eq!(value, json!("ABORTED"));
    assert_eq!(
        serde_json::from_value::<LlmFailureCode>(json!("RATE_LIMIT")).unwrap(),
        LlmFailureCode::RateLimit
    );

    // retryChoice 九个，逐项（只有这九个为 true）。
    assert_eq!(RETRY_CHOICE_CODES.len(), 9);
    let choices: Vec<String> = builtin
        .iter()
        .filter(|code| code.retry_choice())
        .map(|code| code.as_str())
        .collect();
    assert_eq!(choices, RETRY_CHOICE_CODES.to_vec());
    assert_eq!(
        RETRY_CHOICE_CODES,
        [
            "EMPTY_RESPONSE",
            "INVALID_TOOL_ARGUMENTS",
            "MALFORMED_RESPONSE",
            "QUOTA",
            "RATE_LIMIT",
            "SERVER",
            "STREAM_CLOSED",
            "TIMEOUT",
            "TRANSPORT"
        ]
    );
    // 缺省可重试集合六个（是 retryChoice 的子集）。
    assert_eq!(DEFAULT_RETRYABLE_CODES.len(), 6);
    assert_eq!(
        DEFAULT_RETRYABLE_CODES,
        [
            "EMPTY_RESPONSE",
            "INVALID_TOOL_ARGUMENTS",
            "RATE_LIMIT",
            "SERVER",
            "TIMEOUT",
            "TRANSPORT"
        ]
    );
    for code in DEFAULT_RETRYABLE_CODES {
        assert!(
            RETRY_CHOICE_CODES.contains(&code),
            "default retryable code {code} is a retry choice"
        );
    }

    // HTTP_<n> 合成。
    let not_found = LlmFailureCode::parse("HTTP_404");
    assert_eq!(not_found, LlmFailureCode::HttpStatus(404));
    assert_eq!(not_found.as_str(), "HTTP_404");
    assert!(!not_found.retry_choice());
    assert_eq!(serde_json::to_value(&not_found).unwrap(), json!("HTTP_404"));
    assert_eq!(
        serde_json::from_value::<LlmFailureCode>(json!("HTTP_404")).unwrap(),
        LlmFailureCode::HttpStatus(404)
    );

    // Custom 透传（不是 HTTP_<数字> 的任意串）。
    let custom = LlmFailureCode::parse("MY_PROVIDER_CODE");
    assert_eq!(
        custom,
        LlmFailureCode::Custom("MY_PROVIDER_CODE".to_string())
    );
    assert_eq!(custom.as_str(), "MY_PROVIDER_CODE");
    assert!(!custom.retry_choice());
    assert_eq!(
        serde_json::from_value::<LlmFailureCode>(json!("MY_PROVIDER_CODE")).unwrap(),
        custom
    );
    assert_eq!(
        LlmFailureCode::parse("HTTP_abc"),
        LlmFailureCode::Custom("HTTP_abc".to_string())
    );
    assert_eq!(
        LlmFailureCode::parse("rate_limit"),
        LlmFailureCode::Custom("rate_limit".to_string()),
        "only the exact uppercase builtin words are builtin"
    );
}

// ---- P103-B6：中立面不带服务商、不带会话（源码断言） ----

/// `sse` 这一项禁词的匹配方式：按**词 / 标识符边界**判（`_` / `-` / 空白 / 标点都算边界，字母相邻
/// 不算），边界切出来的 token **以 `sse` 开头**即命中（小写化后判，所以 `SseParser` 也命中）。
///
/// 只这一项换匹配方式（Leader 2026-12-27 授权；其余 14 个禁词仍按子串判）：方案 §0 / §6.1 钉死的
/// `llm::assembler` / `BlockAssembler` / `assemble_assistant_stream` 里 `sse` 只是字母相邻
/// （`a-sse-mble`），不是协议词；这一项的本意是拦「Server-Sent Events 协议名词」，所以裸 `sse`、
/// `sseparser` / `SseParser`（camelCase，给 T3 / T4 的中立面守卫用）、`parse_sse`（下划线边界）与
/// 协议写法 `text/event-stream` 仍要命中，`assembler` / `opensse` 不算命中。
fn contains_sse_word(lower: &str) -> bool {
    if lower.contains("event-stream") {
        return true;
    }
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|token| token.starts_with("sse"))
}

/// P103-B6（dsh-core 侧）：`crates/dsh-core/src/llm/` 的源码里没有服务商字样、没有协议名词、
/// 不 `use` 任何会话运行时模块，也不 `use` `llm_checkpoint`（闸门的适配器在那边）。
#[test]
fn p103_b6_llm_stays_provider_neutral() {
    let dir: PathBuf = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/llm");
    assert!(dir.is_dir(), "the llm module directory exists: {dir:?}");
    let mut sources = Vec::new();
    let mut entries: Vec<PathBuf> = fs::read_dir(&dir)
        .expect("read the llm module directory")
        .map(|entry| entry.expect("dir entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
        .collect();
    entries.sort();
    assert!(
        entries.len() >= 11,
        "the llm module has its own files (mod + chunk/failure/classify/retry_policy/request/sink/model_info/adapter/service/content): {}",
        entries.len()
    );
    for path in &entries {
        sources.push((
            path.file_name().unwrap().to_string_lossy().to_string(),
            fs::read_to_string(path).expect("read a source file"),
        ));
    }
    assert!(
        sources.iter().any(|(name, _)| name == "mod.rs"),
        "mod.rs is present"
    );

    // 服务商名与协议名词：小写化后一个都不许出现（引用只认中立词汇）。
    let banned = [
        "deepseek",
        "openai",
        "anthropic",
        "gemini",
        "moonshot",
        "qwen",
        "ollama",
        "azure",
        "echo",
        "partial_json",
        "message_start",
        "content_block",
        "tool_use",
        "thinking",
        "sse",
    ];
    // `sse` 一项的匹配语义自证（只有这一项走词 / 标识符边界判，其余 14 词仍子串判）。
    assert!(contains_sse_word("sse"), "裸 sse 仍命中");
    assert!(
        contains_sse_word("sseparser"),
        "以 sse 开头的 token（SseParser 小写化后）仍命中"
    );
    assert!(contains_sse_word("parse_sse"), "下划线边界仍命中");
    assert!(contains_sse_word("text/event-stream"), "协议写法仍命中");
    assert!(contains_sse_word("sse-4"), "连字符边界仍命中");
    assert!(
        !contains_sse_word("opensse"),
        "字母相邻不算命中（opensse 不是协议词）"
    );
    assert!(
        !contains_sse_word("assembler"),
        "assembler 只是字母相邻，不算命中"
    );
    assert!(
        !contains_sse_word("blockassembler"),
        "BlockAssembler 只是字母相邻，不算命中"
    );
    assert!(
        !contains_sse_word("assemble_assistant_stream"),
        "assemble_assistant_stream 只是字母相邻，不算命中"
    );
    for (name, source) in &sources {
        let lower = source.to_lowercase();
        for word in banned {
            // `sse` 走词 / 标识符边界、token 以 `sse` 开头即命中（`assembler` / `opensse` 不算命中）；
            // 其余 14 个禁词仍子串判。
            let hits = if word == "sse" {
                contains_sse_word(&lower)
            } else {
                lower.contains(word)
            };
            assert!(
                !hits,
                "llm/{name} must not contain the provider/protocol word \"{word}\" (sse 项按词 / 标识符边界判，assembler 不算命中)"
            );
        }
    }

    // 不 use 任何会话运行时模块、不 use llm_checkpoint（闸门适配器在 llm_checkpoint）。
    let forbidden_imports = [
        "use crate::llm_checkpoint",
        "use crate::session_checkpoint_policy",
        "use crate::session_store",
        "use crate::session_data",
        "use crate::session_data_persisted",
        "use crate::session_persistence",
        "use crate::session_persistence_jsonl",
        "use crate::session_projection",
    ];
    for (name, source) in &sources {
        for line in source.lines() {
            let trimmed = line.trim();
            for forbidden in forbidden_imports {
                assert!(
                    !trimmed.contains(forbidden),
                    "llm/{name} must not import a session runtime module or llm_checkpoint: {trimmed}"
                );
            }
            // 唯一的 session 引用是纯值类型 `SessionId`（GenerateRequest::session_id 的字段类型，契约 §6.2）；
            // 会话运行时（检查点策略 / 会话服务）一个都不 import。
            if trimmed.contains("crate::session") {
                assert_eq!(
                    trimmed, "use crate::session::SessionId;",
                    "llm/{name} may only reference the pure value type SessionId from the session module"
                );
            }
        }
    }

    // `no 服务商名` 也包括不出现任何 provider 路由名（llm 自己不知道谁注册过）。
    let runtime_sources: String = sources
        .iter()
        .filter(|(name, _)| name != "mod.rs")
        .map(|(_, source)| source.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !runtime_sources.contains("deepseek-official"),
        "llm must not hard-code any provider route"
    );
}

// ---- P103-B7：prepared call 只许分派一次 ----

/// P103-B7：二次分派 ⇒ `INVALID_PREPARED_CALL`；分派前配置变了（6 个字段之一）⇒ 同码；
/// 改未知字段不触发；两个拒绝都不消耗那一次分派。
#[test]
fn p103_b7_prepared_call_once() {
    let harness = llm_harness();
    let calls = Rc::new(Cell::new(0usize));
    let model = ResolvedModelInfo {
        provider: "demo".to_string(),
        id: "m-1".to_string(),
        name: "Demo One".to_string(),
        context_window: Some(128_000),
        default_max_tokens: None,
        reasoning: Some(dsh_core::llm::ReasoningInfo {
            efforts: vec![
                dsh_core::llm::ReasoningEffortInfo {
                    id: "low".to_string(),
                    name: "Low".to_string(),
                    description: None,
                },
                dsh_core::llm::ReasoningEffortInfo {
                    id: "high".to_string(),
                    name: "High".to_string(),
                    description: None,
                },
            ],
            default_effort: None,
        }),
        system_prompt_update: None,
        tool_update: None,
    };
    let adapter = RichAdapter {
        calls: Rc::clone(&calls),
        model: model.clone(),
        retry_policy: None,
        reported_name: None,
    };
    register(&harness, "demo", Rc::new(adapter));

    let mut config = CallConfig {
        provider: "demo".to_string(),
        model: "m-1".to_string(),
        reasoning_effort: Some("low".to_string()),
        temperature: Some(json!(0.5)),
        max_tokens: Some(json!(64)),
        stop: Some(vec!["STOP".to_string()]),
        extra: Default::default(),
    };
    // 未知字段不参与比较（D-P1-01-12）：放进 config 也不会让分派被拒。
    config
        .extra
        .insert("futureField".to_string(), json!({"x": 1}));
    let prepared = harness
        .llm
        .prepare_call("demo", "m-1", &config)
        .expect("prepare call");
    assert_eq!(prepared.config().provider, "demo");
    assert_eq!(prepared.config().model, "m-1");
    assert_eq!(prepared.config().reasoning_effort.as_deref(), Some("low"));
    assert_eq!(prepared.model(), &model);
    // 缺省重试策略随注册捕获：normal / 5 次 / 6 个缺省码 / 500 / 10000 / 0.1。
    assert_eq!(prepared.retry_policy().mode_str(), "normal");
    assert_eq!(prepared.retry_policy().max_retries(), Some(5));
    assert!(prepared.adapter_defaults().is_empty());

    let matching = {
        let mut request = request("demo", "m-1");
        request.reasoning_effort = Some("low".to_string());
        request.temperature = Some(0.5);
        request.max_tokens = Some(64);
        request.stop = Some(vec!["STOP".to_string()]);
        request
    };
    // 六个字段各改一个：全部 ⇒ INVALID_PREPARED_CALL（且都不消耗那一次分派）。
    let mut wrong_provider = matching.clone();
    wrong_provider.provider = "other".to_string();
    let mut wrong_model = matching.clone();
    wrong_model.model = "m-2".to_string();
    let mut wrong_reasoning = matching.clone();
    wrong_reasoning.reasoning_effort = Some("high".to_string());
    let mut wrong_temperature = matching.clone();
    wrong_temperature.temperature = Some(0.7);
    let mut wrong_max_tokens = matching.clone();
    wrong_max_tokens.max_tokens = Some(32);
    let mut wrong_stop = matching.clone();
    wrong_stop.stop = Some(vec!["OTHER".to_string()]);
    for (label, wrong) in [
        ("provider", &wrong_provider),
        ("model", &wrong_model),
        ("reasoningEffort", &wrong_reasoning),
        ("temperature", &wrong_temperature),
        ("maxTokens", &wrong_max_tokens),
        ("stop", &wrong_stop),
    ] {
        let mut sink = RecordingSink::default();
        let err = prepared
            .stream(wrong, &mut sink)
            .expect_err("changed config is rejected");
        assert_eq!(
            err.code(),
            &LlmFailureCode::InvalidPreparedCall,
            "changing {label} before dispatch rejects with INVALID_PREPARED_CALL"
        );
        assert!(
            err.message()
                .contains("config changed before adapter dispatch"),
            "message names the reason: {}",
            err.message()
        );
        assert!(sink.chunks.is_empty(), "a rejected call emits no chunks");
        assert_eq!(calls.get(), 0, "a rejected call never reaches the adapter");
    }

    // 第一次（也是唯一一次）真分派成功。
    let mut sink = RecordingSink::default();
    prepared
        .stream(&matching, &mut sink)
        .expect("the matching call dispatches");
    assert_eq!(calls.get(), 1);
    assert_eq!(sink.finish_count(), 1);

    // 二次分派 ⇒ INVALID_PREPARED_CALL，适配器不再被调。
    let mut sink = RecordingSink::default();
    let err = prepared
        .stream(&matching, &mut sink)
        .expect_err("a prepared call can only be dispatched once");
    assert_eq!(err.code(), &LlmFailureCode::InvalidPreparedCall);
    assert!(
        err.message()
            .contains("a prepared call can only be dispatched once"),
        "message names the reason: {}",
        err.message()
    );
    assert_eq!(
        calls.get(),
        1,
        "the second dispatch never reaches the adapter"
    );
    assert!(sink.chunks.is_empty());

    // 未知字段不触发：带 extra 的 config 与只给 6 个字段的请求相等。
    let calls2 = Rc::new(Cell::new(0usize));
    register_second(
        &harness,
        "demo2",
        Rc::new(RichAdapter {
            calls: Rc::clone(&calls2),
            model: ResolvedModelInfo::minimal("demo2", "m-1"),
            retry_policy: None,
            reported_name: None,
        }),
    );
    let mut config2 = CallConfig {
        provider: "demo2".to_string(),
        model: "m-1".to_string(),
        reasoning_effort: None,
        temperature: None,
        max_tokens: None,
        stop: None,
        extra: Default::default(),
    };
    config2
        .extra
        .insert("unknownKey".to_string(), json!("ignored"));
    let prepared2 = harness
        .llm
        .prepare_call("demo2", "m-1", &config2)
        .expect("prepare call with an unknown config field");
    let mut sink = RecordingSink::default();
    prepared2
        .stream(&request("demo2", "m-1"), &mut sink)
        .expect("unknown config fields do not trigger INVALID_PREPARED_CALL");
    assert_eq!(calls2.get(), 1);
}

fn register_second(harness: &LlmHarness, provider: &str, adapter: Rc<dyn LlmAdapter>) {
    harness
        .llm
        .register_adapter(vec![provider.to_string()], adapter)
        .expect("register adapter");
}

// ---- P103-B8：运行把适配器失败归一成终态 finish ----

/// P103-B8：适配器抛错 ⇒ sink 的终态 `finish` 恰好一次（`ABORTED` ⇒ aborted，其余 ⇒ error，
/// 失败事实原样带）且 `finish` 之后无 chunk；成功路径同样恰好一次；成功但没发 finish 时补 stop。
#[test]
fn p103_b8_runtime_normalizes_failure() {
    let harness = llm_harness();
    let calls = Rc::new(Cell::new(0usize));

    // 1. 适配器回 Err（RATE_LIMIT）⇒ 终态 error finish，失败事实原样带，恰好一次，之后无 chunk。
    let failure = LlmFailure::new("rate limited", "RATE_LIMIT")
        .with_status(429)
        .with_provider_retry_after_ms(2000.0)
        .with_request_id("r1");
    register(
        &harness,
        "fail",
        Rc::new(TestAdapter::new(
            &calls,
            Behavior::EmitThenFail(failure.clone()),
        )),
    );
    let mut sink = RecordingSink::default();
    harness
        .llm
        .stream(&request("fail", "m-1"), &mut sink)
        .expect("an adapter failure is normalized into a finish chunk, not returned as Err");
    assert_eq!(calls.get(), 1);
    assert_eq!(sink.finish_count(), 1, "exactly one terminal finish");
    assert_eq!(
        sink.chunks.first(),
        Some(&StreamChunk::TextDelta {
            index: 0,
            text: "partial".to_string()
        }),
        "chunks emitted before the failure stay"
    );
    let last = sink.chunks.last().expect("the finish chunk is present");
    assert!(last.is_finish(), "the last chunk is the terminal finish");
    match last {
        StreamChunk::Finish { reason, .. } => {
            assert_eq!(
                reason,
                &FinishReason::Error {
                    failure: failure.clone()
                },
                "the failure facts are carried verbatim"
            );
        }
        other => panic!("unexpected last chunk: {other:?}"),
    }
    assert_eq!(
        sink.chunks.iter().position(StreamChunk::is_finish),
        Some(sink.chunks.len() - 1),
        "nothing follows the finish chunk"
    );

    // 2. ABORTED ⇒ reason = aborted（失败事实原样带）。
    let aborted_failure = LlmFailure::new("cancelled by caller", "ABORTED");
    register(
        &harness,
        "abort",
        Rc::new(TestAdapter::new(
            &calls,
            Behavior::Fail(aborted_failure.clone()),
        )),
    );
    let mut sink = RecordingSink::default();
    harness
        .llm
        .stream(&request("abort", "m-1"), &mut sink)
        .expect("abort is normalized");
    assert_eq!(sink.finish_count(), 1);
    assert_eq!(
        sink.chunks.last(),
        Some(&StreamChunk::Finish {
            reason: FinishReason::Aborted {
                failure: aborted_failure.clone()
            },
            replay_state: None,
            request_id: None,
            trace_id: None,
        })
    );

    // 3. 成功但一次 finish 都没发 ⇒ 补一个 stop（防御性），恰好一次。
    register(
        &harness,
        "silent",
        Rc::new(TestAdapter::new(&calls, Behavior::NoFinish)),
    );
    let mut sink = RecordingSink::default();
    harness
        .llm
        .stream(&request("silent", "m-1"), &mut sink)
        .expect("success without a finish is completed defensively");
    assert_eq!(sink.finish_count(), 1);
    assert_eq!(
        sink.chunks.last(),
        Some(&StreamChunk::Finish {
            reason: FinishReason::Stop,
            replay_state: None,
            request_id: None,
            trace_id: None,
        })
    );

    // 4. 成功且自己发了 finish ⇒ 不补第二个（成功路径恰好一次）。
    register(
        &harness,
        "ok",
        Rc::new(TestAdapter::new(&calls, Behavior::FinishStop)),
    );
    let mut sink = RecordingSink::default();
    harness
        .llm
        .stream(&request("ok", "m-1"), &mut sink)
        .expect("a successful stream completes");
    assert_eq!(sink.finish_count(), 1);
    assert_eq!(sink.chunks.len(), 1);

    // 5. 适配器自己已发过终态 finish 又回 Err ⇒ 不再补第二个。
    register(
        &harness,
        "finish-then-fail",
        Rc::new(TestAdapter::new(
            &calls,
            Behavior::FinishThenFail(LlmFailure::new("late failure", "SERVER")),
        )),
    );
    let mut sink = RecordingSink::default();
    harness
        .llm
        .stream(&request("finish-then-fail", "m-1"), &mut sink)
        .expect("an already-terminated stream is not terminated twice");
    assert_eq!(sink.finish_count(), 1, "the adapter's own finish wins");
    assert_eq!(sink.chunks, vec![finish_stop()]);
}

// ---- 服务面：注册表、闸门（fail-closed）、适配器契约 ----

/// 服务面：没注册的路由 ⇒ `NO_ADAPTER`（消息点名 provider、零 chunk、零适配器调用）；注册表
/// 的重复 / 非法项拒绝；`llm/adapters-updated` 在注册与摘路由时各发一次；`provider_info` /
/// `provider_retry_policy` / `resolve_model` / `prepare_call` 读同一张表。
#[test]
fn p1_03_ac1_missing_adapter_and_registry_faces() {
    let harness = llm_harness();
    let calls = Rc::new(Cell::new(0usize));

    // 没注册：stream / resolve_model / prepare_call 都是 NO_ADAPTER，消息点名 provider。
    let mut sink = RecordingSink::default();
    let err = harness
        .llm
        .stream(&request("ghost", "m-1"), &mut sink)
        .expect_err("no adapter registered");
    assert_eq!(err.code(), &LlmFailureCode::NoAdapter);
    assert!(
        err.message().contains("ghost"),
        "message names the provider"
    );
    assert!(
        sink.chunks.is_empty(),
        "no chunks are emitted before dispatch"
    );
    let err = harness
        .llm
        .resolve_model("ghost", "m-1")
        .expect_err("no adapter registered");
    assert_eq!(err.code(), &LlmFailureCode::NoAdapter);
    let err = harness
        .llm
        .prepare_call(
            "ghost",
            "m-1",
            &CallConfig {
                provider: "ghost".to_string(),
                model: "m-1".to_string(),
                reasoning_effort: None,
                temperature: None,
                max_tokens: None,
                stop: None,
                extra: Default::default(),
            },
        )
        .expect_err("no adapter registered");
    assert_eq!(err.code(), &LlmFailureCode::NoAdapter);
    assert_eq!(harness.llm.provider_info("ghost"), None);
    assert_eq!(harness.llm.provider_retry_policy("ghost"), None);

    // 事件：llm/adapters-updated（无载荷）在注册 / 摘路由时各发一次。
    let updated = Rc::new(Cell::new(0usize));
    let counter = Rc::clone(&updated);
    let event: Event<()> = Event::new("llm/adapters-updated");
    harness
        .root
        .on(
            event,
            Hook::plain(move |_: &()| {
                counter.set(counter.get() + 1);
                Ok(())
            }),
        )
        .expect("listen llm/adapters-updated");

    // 注册一个适配器（一条注册占两个路由）。
    let adapter = Rc::new(RichAdapter {
        calls: Rc::clone(&calls),
        model: ResolvedModelInfo::minimal("demo", "m-1"),
        retry_policy: None,
        reported_name: Some("Demo Provider".to_string()),
    });
    let registration = harness
        .llm
        .register_adapter(vec!["demo".to_string(), "demo-alt".to_string()], adapter)
        .expect("register two routes");
    assert_eq!(
        registration.providers(),
        ["demo".to_string(), "demo-alt".to_string()].as_slice()
    );
    assert!(registration.is_active());
    assert_eq!(updated.get(), 1, "registration emits llm/adapters-updated");
    assert_eq!(
        harness.llm.provider_info("demo"),
        Some(ProviderInfo {
            id: "demo".to_string(),
            name: "Demo Provider".to_string()
        })
    );
    // 缺省重试策略：适配器没给 ⇒ 缺省 normal。
    let policy = harness
        .llm
        .provider_retry_policy("demo")
        .expect("registered route has a resolved policy");
    assert_eq!(policy.mode_str(), "normal");
    assert_eq!(policy.max_retries(), Some(5));
    assert_eq!(
        harness.llm.resolve_model("demo", "m-1").expect("resolve"),
        ResolvedModelInfo::minimal("demo", "m-1")
    );
    let mut sink = RecordingSink::default();
    harness
        .llm
        .stream(&request("demo-alt", "m-1"), &mut sink)
        .expect("the second route of the same registration works");
    assert_eq!(calls.get(), 1);
    assert_eq!(sink.finish_count(), 1);

    // 同一 provider 再注册 ⇒ DUPLICATE_ADAPTER（不改表、不发事件）。
    let second = Rc::new(TestAdapter::new(&calls, Behavior::FinishStop));
    let err = harness
        .llm
        .register_adapter(vec!["demo".to_string()], second)
        .expect_err("duplicate route is rejected");
    assert_eq!(err.code(), &LlmFailureCode::DuplicateAdapter);
    assert!(err.message().contains("demo"));
    assert_eq!(updated.get(), 1, "a rejected registration emits nothing");

    // 空集合 / 空路由名 / 集合内重复 / 元数据不合的 id ⇒ INVALID_CONFIG。
    let fresh: Rc<dyn LlmAdapter> = Rc::new(TestAdapter::new(&calls, Behavior::FinishStop));
    assert_eq!(
        harness
            .llm
            .register_adapter(Vec::new(), Rc::clone(&fresh))
            .expect_err("empty provider set")
            .code(),
        &LlmFailureCode::InvalidConfig
    );
    assert_eq!(
        harness
            .llm
            .register_adapter(vec![String::new()], Rc::clone(&fresh))
            .expect_err("empty provider name")
            .code(),
        &LlmFailureCode::InvalidConfig
    );
    assert_eq!(
        harness
            .llm
            .register_adapter(
                vec!["same".to_string(), "same".to_string()],
                Rc::clone(&fresh)
            )
            .expect_err("duplicate inside the set")
            .code(),
        &LlmFailureCode::DuplicateAdapter
    );
    struct BadInfo;
    impl LlmAdapter for BadInfo {
        fn provider_info(&self, _provider: &str) -> ProviderInfo {
            ProviderInfo {
                id: "someone-else".to_string(),
                name: "Bad".to_string(),
            }
        }
        fn stream(
            &self,
            _request: &GenerateRequest,
            _sink: &mut dyn ChunkSink,
        ) -> Result<(), LlmError> {
            Ok(())
        }
    }
    let err = harness
        .llm
        .register_adapter(vec!["bad".to_string()], Rc::new(BadInfo))
        .expect_err("metadata must preserve the route id");
    assert_eq!(err.code(), &LlmFailureCode::InvalidConfig);
    assert_eq!(updated.get(), 1, "rejected registrations emit nothing");

    // 摘路由：句柄 dispose 幂等，路由消失，发一次 llm/adapters-updated。
    registration.dispose();
    assert!(!registration.is_active());
    assert_eq!(harness.llm.provider_info("demo"), None);
    assert_eq!(harness.llm.provider_info("demo-alt"), None);
    assert_eq!(updated.get(), 2, "disposal emits llm/adapters-updated");
    registration.dispose();
    assert_eq!(updated.get(), 2, "dispose is idempotent");
    let err = harness
        .llm
        .stream(&request("demo", "m-1"), &mut RecordingSink::default())
        .expect_err("the route is gone after disposal");
    assert_eq!(err.code(), &LlmFailureCode::NoAdapter);

    // 摘掉的 route 可以再注册（不做 replace，但释放后可复用）。
    let _again = harness
        .llm
        .register_adapter(
            vec!["demo".to_string()],
            Rc::new(TestAdapter::new(&calls, Behavior::FinishStop)),
        )
        .expect("re-register after disposal");
    assert_eq!(updated.get(), 3);
}

struct DenyingGate {
    seen: Rc<Cell<usize>>,
    error: LlmError,
}

impl StreamGate for DenyingGate {
    fn before_request(&self, _request: &GenerateRequest) -> Result<(), LlmError> {
        self.seen.set(self.seen.get() + 1);
        Err(self.error.clone())
    }
}

struct AllowingGate {
    seen: Rc<Cell<usize>>,
}

impl StreamGate for AllowingGate {
    fn before_request(&self, _request: &GenerateRequest) -> Result<(), LlmError> {
        self.seen.set(self.seen.get() + 1);
        Ok(())
    }
}

/// 请求前闸门（Port 契约）：只判放行 / 拒绝、必须 fail-closed——拒时适配器一次都没被调、
/// 零 chunk、错误原样上抛；多个闸门按注册顺序跑且首个拒绝就停；摘除后不再拦。
#[test]
fn p1_03_ac1_stream_gate_port_contract() {
    let harness = llm_harness();
    let calls = Rc::new(Cell::new(0usize));
    register(
        &harness,
        "demo",
        Rc::new(TestAdapter::new(&calls, Behavior::FinishStop)),
    );

    // 端口形状：allow 回 Ok(())，deny 回 Err（只判放行 / 拒绝）。
    let allow_seen = Rc::new(Cell::new(0usize));
    let allow: Rc<dyn StreamGate> = Rc::new(AllowingGate {
        seen: Rc::clone(&allow_seen),
    });
    assert!(allow.before_request(&request("demo", "m-1")).is_ok());
    let gate_error = LlmError::new(LlmFailure::new("gate says no", "CONTENT_REFUSED"));
    let deny_seen = Rc::new(Cell::new(0usize));
    let deny: Rc<dyn StreamGate> = Rc::new(DenyingGate {
        seen: Rc::clone(&deny_seen),
        error: gate_error.clone(),
    });
    let rejected = deny
        .before_request(&request("demo", "m-1"))
        .expect_err("a deny gate returns Err");
    assert_eq!(rejected, gate_error);

    // fail-closed：闸门拒 ⇒ 适配器一次都没被调、零 chunk、错误原样回。
    let registration = harness.llm.on_stream_preflight(Rc::clone(&deny));
    let mut sink = RecordingSink::default();
    let err = harness
        .llm
        .stream(&request("demo", "m-1"), &mut sink)
        .expect_err("a rejected preflight refuses the call");
    assert_eq!(err, gate_error, "the gate's error is propagated verbatim");
    assert_eq!(err.code(), &LlmFailureCode::ContentRefused);
    assert_eq!(calls.get(), 0, "the adapter is never called on a rejection");
    assert!(sink.chunks.is_empty(), "a rejected call emits no chunks");
    assert_eq!(deny_seen.get(), 2, "the gate is consulted once per stream");
    registration.dispose();

    // 放行：闸门跑过，适配器被调，finish 恰好一次。
    let allow_registration = harness.llm.on_stream_preflight(Rc::new(AllowingGate {
        seen: Rc::clone(&allow_seen),
    }));
    let mut sink = RecordingSink::default();
    harness
        .llm
        .stream(&request("demo", "m-1"), &mut sink)
        .expect("an allowing gate lets the call through");
    assert_eq!(calls.get(), 1);
    assert_eq!(sink.finish_count(), 1);
    allow_registration.dispose();

    // 顺序：按注册顺序跑；首个拒绝就停（后面的不跑）。
    #[derive(Default)]
    struct Trace {
        order: RefCell<Vec<&'static str>>,
    }
    struct OrderedGate {
        name: &'static str,
        deny: bool,
        trace: Rc<Trace>,
    }
    impl StreamGate for OrderedGate {
        fn before_request(&self, _request: &GenerateRequest) -> Result<(), LlmError> {
            self.trace.order.borrow_mut().push(self.name);
            if self.deny {
                Err(LlmError::new(LlmFailure::new(
                    format!("{} denies", self.name),
                    "CONTENT_REFUSED",
                )))
            } else {
                Ok(())
            }
        }
    }
    let trace = Rc::new(Trace::default());
    let g1 = harness.llm.on_stream_preflight(Rc::new(OrderedGate {
        name: "first",
        deny: false,
        trace: Rc::clone(&trace),
    }));
    let g2 = harness.llm.on_stream_preflight(Rc::new(OrderedGate {
        name: "second",
        deny: true,
        trace: Rc::clone(&trace),
    }));
    let g3 = harness.llm.on_stream_preflight(Rc::new(OrderedGate {
        name: "third",
        deny: false,
        trace: Rc::clone(&trace),
    }));
    let mut sink = RecordingSink::default();
    let err = harness
        .llm
        .stream(&request("demo", "m-1"), &mut sink)
        .expect_err("the second gate denies");
    assert!(err.message().contains("second denies"));
    assert_eq!(*trace.order.borrow(), vec!["first", "second"]);
    assert_eq!(
        calls.get(),
        1,
        "still zero new adapter calls after the denial"
    );
    assert!(sink.chunks.is_empty());

    // 摘掉拒绝的那条：闸门链恢复放行（first → third）。
    g2.dispose();
    let mut sink = RecordingSink::default();
    harness
        .llm
        .stream(&request("demo", "m-1"), &mut sink)
        .expect("removing the denying gate lets the call through");
    assert_eq!(
        *trace.order.borrow(),
        vec!["first", "second", "first", "third"]
    );
    assert_eq!(calls.get(), 2);
    g1.dispose();
    g3.dispose();
}

/// 请求前闸门的适配器（`llm_checkpoint`）：有会话 ⇒ 跑 P1-02 的 `before_model_request`（fail-closed）；
/// 没会话 / 找不到会话 ⇒ 放行；取消 ⇒ `session.cancelled` 原样上抛、适配器零调用；没挂
/// `sessionCheckpointPolicy` ⇒ 仍 fail-closed；卸载插件即摘闸门。
#[test]
fn p1_03_ac1_checkpoint_gate_fail_closed() {
    let calls = Rc::new(Cell::new(0usize));

    // ---- 装好：sessionData + sessions + checkpoint policy + llm + llm-checkpoint ----
    let harness = setup_store();
    let policy_fiber = harness
        .root
        .plugin(CheckpointPolicyPlugin, Value::Null)
        .expect("mount checkpoint policy");
    block_on(policy_fiber.await_settled()).expect("checkpoint policy active");
    let llm_fiber = harness
        .root
        .plugin(LlmServicePlugin, Value::Null)
        .expect("mount llm");
    block_on(llm_fiber.await_settled()).expect("llm active");
    let checkpoint_fiber = harness
        .root
        .plugin(LlmCheckpointPlugin, Value::Null)
        .expect("mount llm-checkpoint");
    block_on(checkpoint_fiber.await_settled()).expect("llm-checkpoint active");
    let llm = harness.root.get(&LLM).expect("llm service");
    let policy = harness
        .root
        .get(&SESSION_CHECKPOINT_POLICY)
        .expect("sessionCheckpointPolicy service");
    llm.register_adapter(
        vec!["demo".to_string()],
        Rc::new(TestAdapter::new(&calls, Behavior::FinishStop)),
    )
    .expect("register adapter");
    let (session, _entered) = harness.open_session("s-p1-03-gate");

    // 1. 有会话、无取消：闸门放行（before_model_request 跑一次，flush 成功）。
    let mut request_with_session = request("demo", "m-1");
    request_with_session.session_id = Some(session.id().clone());
    let mut sink = RecordingSink::default();
    llm.stream(&request_with_session, &mut sink)
        .expect("the checkpoint gate passes a live session");
    assert_eq!(calls.get(), 1);
    assert_eq!(sink.finish_count(), 1);
    assert_eq!(
        policy.diagnostics().calls,
        1,
        "before_model_request ran once for a session-bound request"
    );
    assert_eq!(policy.diagnostics().failures, 0);

    // 2. 已取消的令牌：before_model_request 拒（session.cancelled）⇒ 原样上抛、适配器零调用。
    let token = CancelToken::new();
    token.cancel(CancelReason::Caller);
    let mut cancelled = request_with_session.clone();
    cancelled.cancel = Some(token);
    let mut sink = RecordingSink::default();
    let err = llm
        .stream(&cancelled, &mut sink)
        .expect_err("a cancelled request is refused by the checkpoint gate");
    assert_eq!(
        err.code(),
        &LlmFailureCode::Custom("session.cancelled".to_string()),
        "the dsh code name is preserved, not rewritten into a model code"
    );
    assert!(
        err.message().contains("session.cancelled"),
        "the message keeps the dsh code name: {}",
        err.message()
    );
    assert!(
        err.cause()
            .is_some_and(|cause| cause.contains("session.cancelled")),
        "the original dsh error is carried in cause: {:?}",
        err.cause()
    );
    assert_eq!(
        calls.get(),
        1,
        "the adapter is never called after a gate refusal"
    );
    assert!(sink.chunks.is_empty());
    assert_eq!(policy.diagnostics().calls, 2);
    assert_eq!(policy.diagnostics().failures, 1);

    // 3. 没有会话身份 ⇒ 放行（闸门不碰检查点）。
    let mut sink = RecordingSink::default();
    llm.stream(&request("demo", "m-1"), &mut sink)
        .expect("a sessionless request passes the gate");
    assert_eq!(calls.get(), 2);
    assert_eq!(
        policy.diagnostics().calls,
        2,
        "a sessionless request does not touch the checkpoint policy"
    );

    // 4. 会话身份找不到会话 ⇒ 放行（上游同：没会话就放行）。
    let mut unknown_session = request("demo", "m-1");
    unknown_session.session_id = Some(SessionId::new("s-not-live").expect("session id"));
    let mut sink = RecordingSink::default();
    llm.stream(&unknown_session, &mut sink)
        .expect("an unknown session id passes the gate");
    assert_eq!(calls.get(), 3);
    assert_eq!(policy.diagnostics().calls, 2);

    // 卸载 llm-checkpoint 插件 ⇒ 闸门摘掉：已取消的请求也放行（适配器被调）。
    block_on(checkpoint_fiber.dispose());
    let mut sink = RecordingSink::default();
    llm.stream(&cancelled, &mut sink)
        .expect("after unloading llm-checkpoint the gate is gone");
    assert_eq!(calls.get(), 4);
    assert_eq!(sink.finish_count(), 1);

    // ---- 没挂 sessionCheckpointPolicy：before_model_request 自己 fail-closed ----
    let harness2 = setup_store();
    let llm_fiber2 = harness2
        .root
        .plugin(LlmServicePlugin, Value::Null)
        .expect("mount llm");
    block_on(llm_fiber2.await_settled()).expect("llm active");
    let checkpoint_fiber2 = harness2
        .root
        .plugin(LlmCheckpointPlugin, Value::Null)
        .expect("mount llm-checkpoint");
    block_on(checkpoint_fiber2.await_settled()).expect("llm-checkpoint active");
    let llm2 = harness2.root.get(&LLM).expect("llm service");
    let calls2 = Rc::new(Cell::new(0usize));
    llm2.register_adapter(
        vec!["demo".to_string()],
        Rc::new(TestAdapter::new(&calls2, Behavior::FinishStop)),
    )
    .expect("register adapter");
    let (session2, _entered2) = harness2.open_session("s-p1-03-gate-2");
    let mut bound = request("demo", "m-1");
    bound.session_id = Some(session2.id().clone());
    let mut sink = RecordingSink::default();
    let err = llm2
        .stream(&bound, &mut sink)
        .expect_err("without the policy service the gate fails closed");
    assert_eq!(
        err.code(),
        &LlmFailureCode::Custom("session.data_unavailable".to_string())
    );
    assert!(
        err.message().contains("session.data_unavailable"),
        "the message keeps the dsh code name: {}",
        err.message()
    );
    assert_eq!(
        calls2.get(),
        0,
        "the adapter is never called when the policy is missing"
    );
    assert!(sink.chunks.is_empty());
    block_on(checkpoint_fiber2.dispose());
    block_on(llm_fiber2.dispose());

    // ---- 带 session_id 但 `ctx.sessions` 服务没挂 ⇒ 拒绝（fail-closed，不静默放行） ----
    let bare_root = Context::root();
    let llm_fiber3 = bare_root
        .plugin(LlmServicePlugin, Value::Null)
        .expect("mount llm");
    block_on(llm_fiber3.await_settled()).expect("llm active");
    let checkpoint_fiber3 = bare_root
        .plugin(LlmCheckpointPlugin, Value::Null)
        .expect("mount llm-checkpoint");
    block_on(checkpoint_fiber3.await_settled()).expect("llm-checkpoint active");
    let llm3 = bare_root.get(&LLM).expect("llm service");
    let calls3 = Rc::new(Cell::new(0usize));
    llm3.register_adapter(
        vec!["demo".to_string()],
        Rc::new(TestAdapter::new(&calls3, Behavior::FinishStop)),
    )
    .expect("register adapter");
    let mut orphan = request("demo", "m-1");
    orphan.session_id = Some(SessionId::new("s-no-sessions-service").expect("session id"));
    let mut sink = RecordingSink::default();
    let err = llm3
        .stream(&orphan, &mut sink)
        .expect_err("a session-bound request is refused when the sessions service is missing");
    assert_eq!(
        err.code(),
        &LlmFailureCode::Custom("session.data_unavailable".to_string()),
        "the gate fails closed with the dsh code name when sessions is not mounted"
    );
    assert!(
        err.message().contains("session.data_unavailable"),
        "the message keeps the dsh code name: {}",
        err.message()
    );
    assert!(
        err.message().contains("sessions"),
        "the message names the missing sessions service: {}",
        err.message()
    );
    assert_eq!(
        calls3.get(),
        0,
        "the adapter is never called when the sessions service is missing"
    );
    assert!(sink.chunks.is_empty());
    // 没有会话身份：不受影响（放行）。
    let mut sink = RecordingSink::default();
    llm3.stream(&request("demo", "m-1"), &mut sink)
        .expect("a sessionless request still passes without the sessions service");
    assert_eq!(calls3.get(), 1);
    assert_eq!(sink.finish_count(), 1);
    block_on(checkpoint_fiber3.dispose());
    block_on(llm_fiber3.dispose());
    block_on(llm_fiber.dispose());
    block_on(policy_fiber.dispose());
}

/// 重试策略解析（§5.4）：缺省值、两种模式、非法面（未知键 / 交叉字段 / 空码 / 重复码 / 越界）。
#[test]
fn p1_03_ac1_retry_policy_resolution() {
    use dsh_core::llm::resolve_retry_policy;

    // 缺省：normal / 5 次 / 6 个缺省码 / 500 / 10000 / 0.1。
    let default = resolve_retry_policy(None).expect("the default policy resolves");
    assert_eq!(default.mode_str(), "normal");
    assert_eq!(default.max_retries(), Some(5));
    assert_eq!(
        default.retryable_codes().expect("normal has codes"),
        DEFAULT_RETRYABLE_CODES.map(str::to_string).as_slice()
    );
    assert_eq!(default.backoff().initial_delay_ms, 500.0);
    assert_eq!(default.backoff().max_delay_ms, 10_000.0);
    assert_eq!(default.backoff().jitter_ratio, 0.1);
    assert!(default.is_retryable(&LlmFailureCode::RateLimit));
    assert!(!default.is_retryable(&LlmFailureCode::Auth));

    // 缺 `mode` 取缺省 `normal`（方案 §5.4）：`{"maxRetries": 3}` 能解析成 normal。
    let no_mode = RetryPolicyConfig::from_json(&json!({"maxRetries": 3}))
        .expect("a config without mode defaults to normal");
    let no_mode_resolved = resolve_retry_policy(Some(&no_mode)).expect("resolve");
    assert_eq!(no_mode_resolved.mode_str(), "normal");
    assert_eq!(no_mode_resolved.max_retries(), Some(3));
    assert_eq!(
        no_mode_resolved.retryable_codes().expect("codes"),
        DEFAULT_RETRYABLE_CODES.map(str::to_string).as_slice()
    );
    assert_eq!(no_mode_resolved.backoff().initial_delay_ms, 500.0);

    // always 模式：无界、每个码都可重试。
    let always_config = RetryPolicyConfig::from_json(&json!({"mode": "always"}))
        .expect("always policy config parses");
    let always = resolve_retry_policy(Some(&always_config)).expect("always resolves");
    assert_eq!(always.mode_str(), "always");
    assert_eq!(always.max_retries(), None);
    assert_eq!(always.retryable_codes(), None);
    assert!(always.is_retryable(&LlmFailureCode::Auth));
    assert_eq!(always.backoff().initial_delay_ms, 500.0);

    // normal 带配置：缺省补齐 + 用配的值。
    let configured = RetryPolicyConfig::from_json(&json!({
        "mode": "normal",
        "maxRetries": 2,
        "retryableCodes": ["RATE_LIMIT", "TIMEOUT"],
        "backoff": {"initialDelayMs": 10, "maxDelayMs": 20, "jitterRatio": 0}
    }))
    .expect("configured policy parses");
    let resolved = resolve_retry_policy(Some(&configured)).expect("configured resolves");
    assert_eq!(resolved.max_retries(), Some(2));
    assert_eq!(
        resolved.retryable_codes().expect("codes"),
        ["RATE_LIMIT".to_string(), "TIMEOUT".to_string()].as_slice()
    );
    assert_eq!(resolved.backoff().initial_delay_ms, 10.0);
    assert_eq!(resolved.backoff().max_delay_ms, 20.0);
    assert_eq!(resolved.backoff().jitter_ratio, 0.0);
    // policyKey：normal 六元组，码排序（配置顺序与排序后的不同 ⇒ 键只认排序后的）。
    // 整数值的退避写成整数字面量（`10` / `20` / `0`，与上游 `JSON.stringify` 的写法一致：
    // 跨语言的键串相等；`10.0` 与 `10` 会把同一条策略拆成两个键）。
    let unsorted = RetryPolicyConfig::from_json(&json!({
        "mode": "normal",
        "maxRetries": 2,
        "retryableCodes": ["TIMEOUT", "RATE_LIMIT"],
        "backoff": {"initialDelayMs": 10, "maxDelayMs": 20, "jitterRatio": 0}
    }))
    .expect("parse");
    let unsorted_resolved = resolve_retry_policy(Some(&unsorted)).expect("resolve");
    assert_eq!(resolved.policy_key(), unsorted_resolved.policy_key());
    assert_eq!(
        resolved.policy_key(),
        json!(["normal", 2, ["RATE_LIMIT", "TIMEOUT"], 10, 20, 0]).to_string()
    );
    assert_eq!(
        always.policy_key(),
        json!(["always", 500, 10000, 0.1]).to_string()
    );

    // 拒绝面（码恒 INVALID_CONFIG）。
    let bad_json = [
        json!({"mode": "normal", "surprise": 1}),
        json!({"mode": 3}),
        json!({"mode": "sometimes"}),
        json!({"mode": "normal", "maxRetries": -1}),
        json!({"mode": "normal", "maxRetries": 1.5}),
        json!({"mode": "normal", "retryableCodes": []}),
        json!({"mode": "normal", "retryableCodes": ["RATE_LIMIT", "RATE_LIMIT"]}),
        json!({"mode": "normal", "retryableCodes": [""]}),
        json!({"mode": "normal", "backoff": {"initialDelayMs": 0}}),
        json!({"mode": "normal", "backoff": {"maxDelayMs": -1}}),
        json!({"mode": "normal", "backoff": {"jitterRatio": 1.5}}),
        json!({"mode": "normal", "backoff": {"unknownKey": 1}}),
        json!({"mode": "normal", "backoff": {"initialDelayMs": 100, "maxDelayMs": 10}}),
        json!({"mode": "always", "backoff": {"initialDelayMs": 100, "maxDelayMs": 10}}),
    ];
    for value in bad_json {
        match RetryPolicyConfig::from_json(&value) {
            Ok(config) => {
                let err = match resolve_retry_policy(Some(&config)) {
                    Ok(_) => panic!("expected INVALID_CONFIG for {value}"),
                    Err(err) => err,
                };
                assert_eq!(err.code(), &LlmFailureCode::InvalidConfig, "for {value}");
            }
            Err(err) => assert_eq!(err.code(), &LlmFailureCode::InvalidConfig, "for {value}"),
        }
    }
    // 交叉字段也可以从类型化配置直给（不只 JSON）。
    let crossing = RetryPolicyConfig::Normal {
        max_retries: None,
        retryable_codes: None,
        backoff: Some(BackoffConfig {
            initial_delay_ms: Some(2_000.0),
            max_delay_ms: Some(1_000.0),
            jitter_ratio: None,
        }),
    };
    let err = resolve_retry_policy(Some(&crossing)).expect_err("initial > max is rejected");
    assert_eq!(err.code(), &LlmFailureCode::InvalidConfig);
    assert!(err.message().contains("initialDelayMs"));
    // always 模式下残留的 normal 字段被忽略（上游同口径），未知键仍拒。
    let lingering = RetryPolicyConfig::from_json(&json!({
        "mode": "always",
        "maxRetries": 3,
        "retryableCodes": ["RATE_LIMIT"]
    }))
    .expect("always ignores normal-only fields");
    assert_eq!(
        resolve_retry_policy(Some(&lingering))
            .expect("resolve")
            .mode_str(),
        "always"
    );
    assert!(
        RetryPolicyConfig::from_json(&json!({"mode": "always", "unknown": true})).is_err(),
        "unknown keys are rejected in always mode too"
    );
}

/// 失败文案的词法分类（§5.3）：上游 4 条文案各断言一次，外加不误判的负例。
#[test]
fn p1_03_ac1_classify_detail() {
    assert_eq!(
        classify_detail("maximum context length exceeded"),
        Some(LlmFailureCode::ContextWindowExceeded)
    );
    assert_eq!(
        classify_detail("This model's maximum context length is 8192 tokens"),
        Some(LlmFailureCode::ContextWindowExceeded)
    );
    assert_eq!(
        classify_detail("prompt is too long for this model"),
        Some(LlmFailureCode::ContextWindowExceeded)
    );
    assert_eq!(
        classify_detail("insufficient balance"),
        Some(LlmFailureCode::Quota)
    );
    assert_eq!(
        classify_detail("You exceeded your current quota, please check your plan"),
        Some(LlmFailureCode::Quota)
    );
    assert_eq!(
        classify_detail("out of credits"),
        Some(LlmFailureCode::Quota)
    );
    assert_eq!(classify_detail("rate limit reached for requests"), None);
    assert_eq!(classify_detail("connection reset by peer"), None);
    // 不带 context 的 exceed 不误判；只提 context 也不误判。
    assert_eq!(
        classify_detail("the request exceeded the retry budget"),
        None
    );
    assert_eq!(
        classify_detail("context was compacted before the retry"),
        None
    );
    // 显式分开判的两条。
    assert!(dsh_core::llm::is_context_window_exceeded(
        "input is too large for this context window"
    ));
    assert!(dsh_core::llm::is_quota_exceeded("usage limit exceeded"));
    assert!(!dsh_core::llm::is_quota_exceeded("rate limit exceeded"));
}

/// 唯一的文本读取器（`content::extract_text_content`）：只读 `text` 块、按顺序拼、
/// separator / trim 两个开关与空输入。
#[test]
fn p1_03_ac1_extract_text_content() {
    let text = |value: &str| {
        ContentBlock::Text(TextBlock {
            text: value.to_string(),
            extra: Default::default(),
        })
    };
    let blocks = vec![
        text("alpha"),
        ContentBlock::Reasoning(dsh_core::values::ReasoningBlock {
            text: "not plain text".to_string(),
            extra: Default::default(),
        }),
        text(" beta "),
    ];
    assert_eq!(extract_text_content(&blocks, "", false), "alpha beta ");
    assert_eq!(extract_text_content(&blocks, "\n\n", true), "alpha\n\nbeta");
    assert_eq!(extract_text_content(&[], "", false), "");
    let blank = vec![text("  ")];
    assert_eq!(extract_text_content(&blank, "\n\n", true), "");
    assert_eq!(extract_text_content(&blank, "\n\n", false), "  ");
}
