//! P103-B6 · 适配器契约（样例 crate 外面）：只依赖 `dsh-core` / `cordis-core` 的 `pub` 面，
//! 自己实现官方不存在的 `echo` 协议 + `dsh_core::llm::transport::Transport` 端口的样例实现 +
//! 注册路由的 `Plugin`。
//!
//! 判据（B6 的「外部 crate 里」那半）：
//! 1. 只写 `stream` 的适配器能注册并跑通一条流（另外三个钩子走缺省）；
//! 2. 覆盖 `resolve_model` 与 `provider_retry_policy` 都生效；
//! 3. 样例传输实现的是 `dsh-core` 的 `Transport` 端口（经 `post_checked` + `read_body` 接上），
//!    被调到 / 没被调、收到的 `TransportRequest`（url / headers / body）都可断言；
//! 4. 插件注册的路由在卸载时摘掉。

// 夹具实现 `ChunkSink` / `LlmAdapter`（端口回 `Result<_, LlmError>`）；`LlmError` 的大小由方案 §5.3
// 的失败事实形状决定，例外就近关在本测试目标。
#![allow(clippy::result_large_err)]

use std::future::Future;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::Context;
use dsh_core::cancel::{CancelReason, CancelToken};
use dsh_core::llm::{
    ChunkSink, ContentBlock, ContentBlockType, FinishReason, GenerateRequest, LlmAdapter, LlmError,
    LlmFailureCode, LlmRuntime, LlmServicePlugin, ProviderInfo, ReplayEnvelope, RequestMessage,
    ResolvedModelInfo, StreamChunk, TokenUsage, TransportError, TransportErrorKind,
    DEFAULT_RETRYABLE_CODES, LLM,
};
use dsh_core::values::{CallConfig, TextBlock};
use dsh_provider_echo::{EchoAdapter, EchoPlugin, ScriptedReply, ScriptedTransport};
use serde_json::{json, Value};

/// 最小同步驱动（与仓内测试同一写法：noop-waker 轮询）。
fn block_on<F: Future>(future: F) -> F::Output {
    let waker = Waker::noop();
    let mut task = TaskContext::from_waker(waker);
    let mut future = pin!(future);
    for _ in 0..200_000 {
        if let Poll::Ready(value) = future.as_mut().poll(&mut task) {
            return value;
        }
    }
    panic!("future did not settle within 200000 polls");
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

fn user_input(text: &str) -> RequestMessage {
    RequestMessage::UserInput {
        content: vec![ContentBlock::Text(TextBlock {
            text: text.to_string(),
            extra: Default::default(),
        })],
    }
}

/// 只写 `stream` 的最小适配器：另外三个钩子全走 `LlmAdapter` 的缺省。
struct MinimalAdapter;

impl LlmAdapter for MinimalAdapter {
    fn stream(&self, _request: &GenerateRequest, sink: &mut dyn ChunkSink) -> Result<(), LlmError> {
        sink.chunk(StreamChunk::Finish {
            reason: FinishReason::Stop,
            replay_state: None,
            request_id: None,
            trace_id: None,
        })
    }
}

/// P103-B6：适配器契约从 crate 外面成立（样例 `echo` provider 全链路 + 只写 `stream` 的最小适配器）。
#[test]
fn p103_b6_adapter_contract() {
    let root = Context::root();
    let llm_fiber = root
        .plugin(LlmServicePlugin, Value::Null)
        .expect("mount llm plugin");
    block_on(llm_fiber.await_settled()).expect("llm plugin active");

    // 脚本化传输（`Transport` 端口）：两次成功（prepare 那条 + 普通 stream 那条）+ 一次传输失败
    // （归一那条）+ 一次非 2xx（状态码那条）。
    let transport = Rc::new(ScriptedTransport::new(vec![
        Ok(ScriptedReply::ok("pong")),
        Ok(ScriptedReply::ok("pong-2")),
        Err(TransportError::new(
            TransportErrorKind::Read,
            "echo link reset",
        )),
        Ok(ScriptedReply {
            status: 503,
            headers: vec![("content-type".to_string(), "text/plain".to_string())],
            body: "overloaded".to_string(),
        }),
    ]));
    let echo_fiber = root
        .plugin(EchoPlugin::new(transport.clone()), Value::Null)
        .expect("mount the echo provider plugin");
    block_on(echo_fiber.await_settled()).expect("echo provider plugin active");
    let llm: Rc<LlmRuntime> = root.get(&LLM).expect("llm service");

    // ---- 注册面：插件注册了路由 echo；provider_info 用适配器的缺省 ----
    assert_eq!(
        llm.provider_info("echo"),
        Some(ProviderInfo {
            id: "echo".to_string(),
            name: "echo".to_string()
        }),
        "the plugin registered the echo route and the adapter keeps provider_info's default"
    );

    // ---- 覆盖 `provider_retry_policy`：自定义策略生效（normal / 2 次 / 两个码） ----
    let policy = llm
        .provider_retry_policy("echo")
        .expect("the echo route has a resolved retry policy");
    assert_eq!(policy.mode_str(), "normal");
    assert_eq!(policy.max_retries(), Some(2));
    assert_eq!(
        policy.retryable_codes().expect("normal has codes"),
        ["RATE_LIMIT".to_string(), "TRANSPORT".to_string()].as_slice()
    );
    assert_eq!(policy.backoff().initial_delay_ms, 500.0);

    // ---- 覆盖 `resolve_model`：样例模型的能力字段生效 ----
    let model = llm
        .resolve_model("echo", "echo-large")
        .expect("the echo adapter resolves its model");
    assert_eq!(model.provider, "echo");
    assert_eq!(model.id, "echo-large");
    assert_eq!(model.name, "Echo Large");
    assert_eq!(model.context_window, Some(8_192));
    assert_eq!(model.default_max_tokens, Some(64));
    let reasoning = model
        .reasoning
        .as_ref()
        .expect("reasoning efforts are declared");
    let effort_ids: Vec<&str> = reasoning.efforts.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(effort_ids, ["low", "high"]);
    assert_eq!(reasoning.default_effort.as_deref(), Some("low"));

    // ---- prepared call：缺省由 resolve_model 补出来（adapterDefaults 标上） ----
    let config = CallConfig {
        provider: "echo".to_string(),
        model: "echo-large".to_string(),
        reasoning_effort: None,
        temperature: None,
        max_tokens: None,
        stop: None,
        extra: Default::default(),
    };
    let prepared = llm
        .prepare_call("echo", "echo-large", &config)
        .expect("prepare the echo call");
    assert_eq!(
        prepared.config().reasoning_effort.as_deref(),
        Some("low"),
        "the adapter's default reasoning effort is materialized"
    );
    assert_eq!(
        prepared.config().max_tokens,
        Some(json!(64)),
        "the adapter's default max tokens is materialized"
    );
    assert_eq!(
        prepared.adapter_defaults().reasoning_effort,
        Some(true),
        "adapterDefaults marks the reasoning effort as adapter-supplied"
    );
    assert_eq!(
        prepared.adapter_defaults().max_tokens,
        Some(true),
        "adapterDefaults marks max tokens as adapter-supplied"
    );
    assert_eq!(prepared.retry_policy(), &policy);
    assert_eq!(prepared.model(), &model);

    let mut request = GenerateRequest::new("echo", "echo-large");
    request.reasoning_effort = Some("low".to_string());
    request.max_tokens = Some(64);
    request.messages = vec![user_input("ping")];
    let mut sink = RecordingSink::default();
    prepared
        .stream(&request, &mut sink)
        .expect("the prepared echo call dispatches");
    assert_eq!(
        transport.calls(),
        1,
        "the Transport port implementation is used by the adapter"
    );
    let requests = transport.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].url, "https://echo.invalid/v1/echo",
        "the echo adapter posts to its own endpoint through the Transport port"
    );
    assert_eq!(
        requests[0].headers,
        vec![
            ("content-type".to_string(), "application/json".to_string()),
            ("x-echo-protocol".to_string(), "echo-v1".to_string()),
        ],
        "the echo protocol headers reach the Transport port unchanged"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&requests[0].body).expect("the echo wire body is JSON"),
        json!({"model": "echo-large", "text": "ping"}),
        "the echo wire request carries the model and the last user text"
    );
    assert_eq!(
        sink.chunks,
        vec![
            StreamChunk::BlockStart {
                index: 0,
                block_type: ContentBlockType::Text
            },
            StreamChunk::TextDelta {
                index: 0,
                text: "pong".to_string()
            },
            StreamChunk::BlockEnd {
                index: 0,
                block: ContentBlock::Text(TextBlock {
                    text: "pong".to_string(),
                    extra: Default::default()
                })
            },
            StreamChunk::Usage {
                usage: TokenUsage {
                    input_tokens: 1,
                    output_tokens: 1,
                    total_tokens: Some(2),
                    cache_read_tokens: None,
                    cache_write_tokens: None,
                    reasoning_tokens: None,
                    extra: Default::default()
                }
            },
            StreamChunk::Finish {
                reason: FinishReason::Stop,
                replay_state: Some(ReplayEnvelope {
                    response: json!({
                        "echo": {"model": "echo-large", "text": "ping", "reply": "pong"}
                    }),
                    blocks: None
                }),
                request_id: Some("echo-request-1".to_string()),
                trace_id: Some("echo-trace-1".to_string())
            }
        ],
        "one echo exchange becomes block-start / text-delta / block-end / usage / finish"
    );
    assert_eq!(sink.finish_count(), 1);
    assert!(sink.chunks.last().is_some_and(StreamChunk::is_finish));

    // ---- 不支持的推理档位 ⇒ UNSUPPORTED_REASONING_EFFORT（resolve_model 的能力真在挡） ----
    let bad = CallConfig {
        provider: "echo".to_string(),
        model: "echo-large".to_string(),
        reasoning_effort: Some("turbo".to_string()),
        temperature: None,
        max_tokens: None,
        stop: None,
        extra: Default::default(),
    };
    let err = llm
        .prepare_call("echo", "echo-large", &bad)
        .expect_err("an unsupported reasoning effort is rejected");
    assert_eq!(err.code(), &LlmFailureCode::UnsupportedReasoningEffort);

    // ---- 统一调用面（不经 prepared）：同一适配器的 `stream` 直接跑通 ----
    let mut second = GenerateRequest::new("echo", "echo-small");
    second.messages = vec![user_input("hi")];
    let mut sink = RecordingSink::default();
    llm.stream(&second, &mut sink)
        .expect("the unified stream call runs the echo adapter");
    assert_eq!(transport.calls(), 2);
    assert_eq!(
        serde_json::from_str::<Value>(&transport.requests()[1].body)
            .expect("the echo wire body is JSON"),
        json!({"model": "echo-small", "text": "hi"}),
        "the second request carries the second model and user text"
    );
    assert_eq!(
        transport.requests()[1].headers,
        requests[0].headers,
        "every echo request carries the same protocol headers"
    );
    assert_eq!(sink.finish_count(), 1);

    // ---- 传输失败：适配器回 Err，运行归一成终态 error finish（失败事实原样带） ----
    let mut sink = RecordingSink::default();
    llm.stream(&second, &mut sink)
        .expect("a transport failure is normalized into a terminal finish");
    assert_eq!(transport.calls(), 3);
    assert_eq!(sink.finish_count(), 1);
    match sink.chunks.last() {
        Some(StreamChunk::Finish { reason, .. }) => match reason {
            FinishReason::Error { failure } => {
                assert_eq!(failure.code, LlmFailureCode::Transport);
                assert_eq!(
                    failure.message, "transport failed",
                    "post_checked normalizes the port error into a TRANSPORT failure"
                );
            }
            other => panic!("expected an error finish, got {other:?}"),
        },
        other => panic!("expected the last chunk to be a finish, got {other:?}"),
    }
    // 端口错误的原文经 post_checked 进 cause（适配器层看得到，运行归一成终态时只留失败事实）。
    let probe = Rc::new(ScriptedTransport::new(vec![Err(TransportError::new(
        TransportErrorKind::Read,
        "echo link reset",
    ))]));
    let adapter = EchoAdapter::new(probe.clone());
    let mut probe_sink = RecordingSink::default();
    let err = adapter
        .stream(&second, &mut probe_sink)
        .expect_err("the port error surfaces as the adapter's LlmError");
    assert_eq!(probe.calls(), 1);
    assert_eq!(err.code(), &LlmFailureCode::Transport);
    assert_eq!(err.message(), "transport failed");
    assert!(
        err.cause()
            .is_some_and(|cause| cause.contains("echo link reset")),
        "the port error's message is carried in cause, got {:?}",
        err.cause()
    );

    // ---- 非 2xx 响应：脚本回 503，适配器按 TRANSPORT 失败归一成终态 error finish ----
    let mut sink = RecordingSink::default();
    llm.stream(&second, &mut sink)
        .expect("a non-2xx reply is normalized into a terminal finish");
    assert_eq!(transport.calls(), 4);
    assert_eq!(sink.finish_count(), 1);
    match sink.chunks.last() {
        Some(StreamChunk::Finish { reason, .. }) => match reason {
            FinishReason::Error { failure } => {
                assert_eq!(failure.code, LlmFailureCode::Transport);
                assert_eq!(failure.message, "echo endpoint returned status 503");
            }
            other => panic!("expected an error finish, got {other:?}"),
        },
        other => panic!("expected the last chunk to be a finish, got {other:?}"),
    }

    // ---- 取消传播：`request.cancel` 挂到 `TransportRequest` 上；已取消 ⇒ ABORTED 且一次传输都不调 ----
    let cancel = CancelToken::new();
    let live_probe = Rc::new(ScriptedTransport::new(vec![Ok(ScriptedReply::ok("pong"))]));
    let live_adapter = EchoAdapter::new(live_probe.clone());
    let mut cancellable = GenerateRequest::new("echo", "echo-large");
    cancellable.cancel = Some(cancel.clone());
    let mut sink = RecordingSink::default();
    live_adapter
        .stream(&cancellable, &mut sink)
        .expect("an uncancelled request runs the echo exchange");
    assert_eq!(live_probe.calls(), 1);
    assert!(
        live_probe.requests()[0].cancel.is_some(),
        "the request's cancel token is wired onto the TransportRequest"
    );

    cancel.cancel(CancelReason::Caller);
    let cancelled_probe = Rc::new(ScriptedTransport::new(vec![Ok(ScriptedReply::ok("pong"))]));
    let cancelled_adapter = EchoAdapter::new(cancelled_probe.clone());
    let mut sink = RecordingSink::default();
    let err = cancelled_adapter
        .stream(&cancellable, &mut sink)
        .expect_err("a cancelled request is aborted before the transport is called");
    assert_eq!(err.code(), &LlmFailureCode::Aborted);
    assert_eq!(
        cancelled_probe.calls(),
        0,
        "post_checked aborts a cancelled request without touching the transport"
    );

    // ---- 只写 `stream` 的最小适配器：三个可选钩子全走缺省，照样能注册并跑通 ----
    llm.register_adapter(vec!["minimal".to_string()], Rc::new(MinimalAdapter))
        .expect("a stream-only adapter registers");
    assert_eq!(
        llm.provider_info("minimal"),
        Some(ProviderInfo {
            id: "minimal".to_string(),
            name: "minimal".to_string()
        }),
        "provider_info's default is {{id: provider, name: provider}}"
    );
    let default_policy = llm
        .provider_retry_policy("minimal")
        .expect("the default retry policy is resolved for a registered route");
    assert_eq!(default_policy.mode_str(), "normal");
    assert_eq!(default_policy.max_retries(), Some(5));
    assert_eq!(
        default_policy.retryable_codes().expect("normal has codes"),
        DEFAULT_RETRYABLE_CODES.map(str::to_string).as_slice()
    );
    assert_eq!(
        llm.resolve_model("minimal", "any-model").expect("resolve"),
        ResolvedModelInfo::minimal("minimal", "any-model"),
        "resolve_model's default returns only {{provider, id, name}} and invents no capability"
    );
    let mut sink = RecordingSink::default();
    llm.stream(&GenerateRequest::new("minimal", "any-model"), &mut sink)
        .expect("a stream-only adapter runs a stream");
    assert_eq!(sink.finish_count(), 1);
    assert_eq!(sink.chunks.len(), 1);

    // ---- 卸载样例插件：路由摘掉（注册句柄挂在插件的 ctx.effect 上） ----
    block_on(echo_fiber.dispose());
    assert_eq!(llm.provider_info("echo"), None);
    let err = llm
        .resolve_model("echo", "echo-large")
        .expect_err("the echo route is gone after unloading its plugin");
    assert_eq!(err.code(), &LlmFailureCode::NoAdapter);
    // 别的路由不受影响。
    assert!(llm.provider_info("minimal").is_some());
    block_on(llm_fiber.dispose());
}
