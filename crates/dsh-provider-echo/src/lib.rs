//! `dsh-provider-echo`：P1-03 扩展点验收的样例 provider（第三方自建 provider 的样例）。
//!
//! **不是产品面**：`publish = false`，不进最小 profile、不进发布产物；依赖面由 `scripts/check-deps.sh`
//! 第 19 条断言。它只依赖 `dsh-core` 与 `cordis-core` 的 `pub` 面（+ `serde_json`），自己实现一个
//! 官方不存在的 `echo` 协议，证明「加一个服务商 = 新模块实现 `LlmAdapter` + 一条路由注册」这个
//! 扩展点从 crate 外面就能接（`dsh-core` 一行不改）。
//!
//! 样例里的四件东西：
//!
//! - [`EchoAdapter`]：`LlmAdapter` 的实现——只写 `stream`（必选），另外**覆盖** `resolve_model` 与
//!   `provider_retry_policy` 两个可选钩子（`provider_info` 沿用缺省）；
//! - [`ScriptedTransport`]：`dsh_core::llm::transport::Transport` **端口**的样例实现（脚本化的一行交换，
//!   按脚本回状态 / 响应头 / 正文读器）；适配器的 `stream` 经 `post_checked` + `read_body` 调它，与官方
//!   `llm_deepseek` 适配器同形（端口在 `dsh-core`，样例只实现它）；
//! - [`EchoPlugin`]：`cordis_core::Plugin`，把路由 `echo` 注册进 `ctx.llm`（挂 `ctx.effect`，卸载摘路由）；
//! - [`EchoWireRequest`]：`echo` 协议的请求形状（官方不存在的那个协议）。
//!
//! 协议（一行交换）：请求 = `model` + 最后一条用户消息的文本（JSON 请求体，POST 到 `echo` 端点）；响应 =
//! 传输回的一段文本，适配器把它作为一条 text 块推成 chunk 流（`block-start` → `text-delta` →
//! `block-end` → `usage` → `finish`），`finish` 带一份 `replayState`（`response` 是这次交换的 JSON，
//! `blocks` 不填）。

#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rustdoc::broken_intra_doc_links)]
#![forbid(unsafe_code)]
// 样例实现的是 `dsh_core::llm` 的公开端口（`LlmAdapter` / `Transport` / `ChunkSink`），它们的
// `Result<_, LlmError>` 形状由方案 §5.3 / §6.2 定死（`LlmError` 不包 `Box` 改形）；例外就近关在本 crate。
#![allow(clippy::result_large_err)]

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fmt;
use std::io::Cursor;
use std::rc::Rc;

use cordis_core::{Context, CordisError, Disposer, LocalBoxFuture, Plugin};
use dsh_core::llm::{
    extract_text_content, post_checked, read_body, resolve_retry_policy, ChunkSink, ContentBlock,
    ContentBlockType, FinishReason, GenerateRequest, LlmAdapter, LlmError, LlmFailureCode,
    LlmRuntime, ReadLoopConfig, ReasoningEffortInfo, ReasoningInfo, ReplayEnvelope, RequestMessage,
    ResolvedModelInfo, ResolvedRetryPolicy, RetryPolicyConfig, StreamChunk, TokenUsage, Transport,
    TransportError, TransportErrorKind, TransportRequest, TransportResponse,
};
use serde_json::{json, Value};

/// 样例协议的请求形状（官方不存在的 `echo` 协议：一行交换）。
///
/// 请求体的 JSON 键就是这两个字段（`model` / `text`，无别的键）；编码在 `EchoAdapter::stream`
/// 一处完成（`TransportRequest::body` 是 JSON 文本），本类型不另外派生序列化。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EchoWireRequest {
    /// 模型 id（原样转写进请求）。
    pub model: String,
    /// 最后一条用户消息的文本（没有用户消息就是空串）。
    pub text: String,
}

/// `echo` 协议的端点 URL（本样例的传输是脚本化的、不联网：它只是 `TransportRequest` 的 `url` 字段；
/// `post_checked` 只认 `http` / `https`，缺省拒绝明文，所以这里用 `https`）。
const ECHO_ENDPOINT: &str = "https://echo.invalid/v1/echo";

/// `echo` 协议声明自己版本的请求头（名字与值都按原样发给传输）。
const ECHO_PROTOCOL_HEADER: (&str, &str) = ("x-echo-protocol", "echo-v1");

/// `ScriptedTransport` 的一条预置响应：状态 / 响应头 / 正文文本（传输把它包成 `Box<dyn Read>`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptedReply {
    /// HTTP 状态码（`ScriptedReply::ok` 给 200；别的值照原样返回，由适配器按状态码分类）。
    pub status: u16,
    /// 响应头（名字与值按原样保留）。
    pub headers: Vec<(String, String)>,
    /// 响应正文（UTF-8 文本；传输包成 `Box<dyn Read>` 交给 `read_body`）。
    pub body: String,
}

impl ScriptedReply {
    /// 一条 200 的成功响应（`content-type: text/plain`——echo 成功正文是纯文本；适配器不读
    /// `content-type`，只把 `read_body` 读到的字节当回复）。
    pub fn ok(body: impl Into<String>) -> Self {
        ScriptedReply {
            status: 200,
            headers: vec![("content-type".to_string(), "text/plain".to_string())],
            body: body.into(),
        }
    }
}

/// 脚本化传输：`dsh_core::llm::transport::Transport` 端口的样例实现——按顺序吐出预置的响应（或失败），
/// 并记下调用次数与收到的 `TransportRequest`。
#[derive(Debug)]
pub struct ScriptedTransport {
    responses: RefCell<VecDeque<Result<ScriptedReply, TransportError>>>,
    requests: RefCell<Vec<TransportRequest>>,
    calls: Cell<usize>,
}

impl ScriptedTransport {
    /// 用一串预置响应造一个脚本化传输（按顺序消费）。
    pub fn new(responses: Vec<Result<ScriptedReply, TransportError>>) -> Self {
        ScriptedTransport {
            responses: RefCell::new(responses.into()),
            requests: RefCell::new(Vec::new()),
            calls: Cell::new(0),
        }
    }

    /// 已经发生了多少次交换（断言传输确实被调到 / 没被调）。
    pub fn calls(&self) -> usize {
        self.calls.get()
    }

    /// 收到的请求（按到达顺序，`TransportRequest` 原样留档：url / headers / body）。
    pub fn requests(&self) -> Vec<TransportRequest> {
        self.requests.borrow().clone()
    }

    /// 再追加一条预置响应。
    pub fn push(&self, response: Result<ScriptedReply, TransportError>) {
        self.responses.borrow_mut().push_back(response);
    }
}

impl Transport for ScriptedTransport {
    fn post(&self, request: &TransportRequest) -> Result<TransportResponse, TransportError> {
        self.calls.set(self.calls.get() + 1);
        self.requests.borrow_mut().push(request.clone());
        match self.responses.borrow_mut().pop_front() {
            Some(Ok(reply)) => Ok(TransportResponse {
                status: reply.status,
                headers: reply.headers,
                body: Box::new(Cursor::new(reply.body.into_bytes())),
            }),
            Some(Err(error)) => Err(error),
            None => Err(TransportError::new(
                TransportErrorKind::Read,
                "echo script exhausted",
            )),
        }
    }
}

/// `echo` 协议的适配器：只写 `stream`，覆盖 `resolve_model` 与 `provider_retry_policy`。
pub struct EchoAdapter {
    transport: Rc<dyn Transport>,
}

impl EchoAdapter {
    /// 用一个 `Transport` 端口的实现造适配器（路由注册由 [`EchoPlugin`] 做）。
    pub fn new(transport: Rc<dyn Transport>) -> Self {
        EchoAdapter { transport }
    }

    /// 模型目录：本样例只认识两个模型 id（其它 id 也照常能跑，目录不校验请求路由）。
    fn catalog_entry(provider: &str, model: &str) -> ResolvedModelInfo {
        let (name, context_window, default_max_tokens) = match model {
            "echo-large" => ("Echo Large", 8_192, 64),
            "echo-small" => ("Echo Small", 4_096, 32),
            other => (other, 8_192, 64),
        };
        ResolvedModelInfo {
            provider: provider.to_string(),
            id: model.to_string(),
            name: name.to_string(),
            context_window: Some(context_window),
            default_max_tokens: Some(default_max_tokens),
            reasoning: Some(ReasoningInfo {
                efforts: vec![
                    ReasoningEffortInfo {
                        id: "low".to_string(),
                        name: "Low".to_string(),
                        description: Some("one echo pass".to_string()),
                    },
                    ReasoningEffortInfo {
                        id: "high".to_string(),
                        name: "High".to_string(),
                        description: Some("two echo passes".to_string()),
                    },
                ],
                default_effort: Some("low".to_string()),
            }),
            system_prompt_update: None,
            tool_update: None,
        }
    }

    /// 最后一条用户消息的文本（没有用户消息就是空串）——`echo` 协议的请求体就这一行。
    fn last_user_text(request: &GenerateRequest) -> String {
        for message in request.messages.iter().rev() {
            match message {
                RequestMessage::Message(message) => {
                    if message.role == dsh_core::values::MessageRole::User {
                        return extract_text_content(&message.content, "\n\n", true);
                    }
                }
                RequestMessage::UserInput { content } => {
                    return extract_text_content(content, "\n\n", true);
                }
            }
        }
        String::new()
    }
}

impl fmt::Debug for EchoAdapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EchoAdapter").finish_non_exhaustive()
    }
}

impl LlmAdapter for EchoAdapter {
    /// 覆盖 `provider_retry_policy`：本样例路由的策略是 `normal`、2 次、两个码。
    fn provider_retry_policy(&self, _provider: &str) -> Option<ResolvedRetryPolicy> {
        Some(
            resolve_retry_policy(Some(&RetryPolicyConfig::Normal {
                max_retries: Some(2),
                retryable_codes: Some(vec!["RATE_LIMIT".to_string(), "TRANSPORT".to_string()]),
                backoff: None,
            }))
            .expect("the echo retry policy is a fixed valid invariant: normal / 2 retries / RATE_LIMIT + TRANSPORT"),
        )
    }

    /// 覆盖 `resolve_model`：两个样例模型 + 推理档位 + 缺省输出上限。
    fn resolve_model(&self, provider: &str, model: &str) -> Result<ResolvedModelInfo, LlmError> {
        Ok(Self::catalog_entry(provider, model))
    }

    /// 唯一必选的 `stream`：一次 `echo` 交换 → 一段文本的 chunk 流。
    ///
    /// 走 `dsh_core::llm::transport` 端口的标准形状：`TransportRequest::new(url, body).with_header(..)`
    /// → `post_checked`（端点安全 + 传输失败归一）→ `read_body`（时间片 / 取消 / 空闲预算）把正文读成字节。
    ///
    /// 状态码：只看 2xx 为成功（与端口「非 2xx 由调用方按状态码分类」同一口径；echo 协议不定义别的成功码），
    /// 非 2xx 归 `TRANSPORT`。**样例有意不读 / 不排空错误体**（echo 协议没有错误体分类）；接真实传输时用
    /// `read_body` 把错误体读出来（另加长度上限）再按状态码分类，见 `llm_deepseek/adapter.rs` 的
    /// `error_response`。
    ///
    /// 正文：样例把整段正文当回复、**不设长度上限**（`bytes` 随读随涨）；接真实传输前要加上限（同 `read_body`
    /// 的 `CappedBody` 做法）。
    ///
    /// 契约（与所有适配器相同）：`usage` 在 `finish` 之前、`finish` 恰好一次、`finish` 之后不
    /// 再发 chunk。传输失败回 `Err`（运行把它归一成终态 `error` finish）。
    fn stream(&self, request: &GenerateRequest, sink: &mut dyn ChunkSink) -> Result<(), LlmError> {
        let wire = EchoWireRequest {
            model: request.model.clone(),
            text: Self::last_user_text(request),
        };
        let body = json!({"model": wire.model, "text": wire.text}).to_string();
        let mut transport_request = TransportRequest::new(ECHO_ENDPOINT, body)
            .with_header("content-type", "application/json")
            .with_header(ECHO_PROTOCOL_HEADER.0, ECHO_PROTOCOL_HEADER.1);
        if let Some(cancel) = &request.cancel {
            transport_request = transport_request.with_cancel(cancel.clone());
        }

        let mut response = post_checked(self.transport.as_ref(), &transport_request)?;
        // 非 2xx 由调用方按状态码分类（端口契约）；echo 只以 2xx 为成功，错误体有意不读（不排空）。
        if !(200..300).contains(&response.status) {
            return Err(LlmError::with_code(
                LlmFailureCode::Transport,
                format!("echo endpoint returned status {}", response.status),
            ));
        }
        let config = ReadLoopConfig::from_request(&transport_request);
        // 样例不设长度上限（整段正文当回复）；接真实传输前按 `CappedBody` 的做法加上限。
        let mut bytes: Vec<u8> = Vec::new();
        {
            let mut collect = |chunk: &[u8]| -> Result<(), LlmError> {
                bytes.extend_from_slice(chunk);
                Ok(())
            };
            read_body(
                &mut *response.body,
                request.cancel.as_ref(),
                config,
                &mut collect,
            )?;
        }
        let response = String::from_utf8_lossy(&bytes).into_owned();
        let text = ContentBlock::Text(dsh_core::values::TextBlock {
            text: response.clone(),
            extra: Default::default(),
        });
        sink.chunk(StreamChunk::BlockStart {
            index: 0,
            block_type: ContentBlockType::Text,
        })?;
        sink.chunk(StreamChunk::TextDelta {
            index: 0,
            text: response.clone(),
        })?;
        sink.chunk(StreamChunk::BlockEnd {
            index: 0,
            block: text,
        })?;
        let input_tokens = (wire.text.chars().count() as u64).div_ceil(4).max(1);
        let output_tokens = (response.chars().count() as u64).div_ceil(4).max(1);
        sink.chunk(StreamChunk::Usage {
            usage: TokenUsage {
                input_tokens,
                output_tokens,
                total_tokens: Some(input_tokens + output_tokens),
                cache_read_tokens: None,
                cache_write_tokens: None,
                reasoning_tokens: None,
                extra: Default::default(),
            },
        })?;
        sink.chunk(StreamChunk::Finish {
            reason: FinishReason::Stop,
            replay_state: Some(ReplayEnvelope {
                response: json!({"echo": {"model": wire.model, "text": wire.text, "reply": response}}),
                blocks: None,
            }),
            request_id: Some("echo-request-1".to_string()),
            trace_id: Some("echo-trace-1".to_string()),
        })?;
        Ok(())
    }
}

/// `echo` provider 插件：把路由 `echo` 注册进 `ctx.llm`（挂 `ctx.effect`，卸载摘路由）。
///
/// 装载顺序：先 `LlmServicePlugin`（提供 `llm` 服务），再本插件。
pub struct EchoPlugin {
    transport: Rc<dyn Transport>,
}

impl EchoPlugin {
    /// 用一个传输实现造插件（传输的实例由组合根持有，测试也能拿同一份看调用次数）。
    pub fn new(transport: Rc<dyn Transport>) -> Self {
        EchoPlugin { transport }
    }
}

impl fmt::Debug for EchoPlugin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EchoPlugin").finish_non_exhaustive()
    }
}

impl Plugin for EchoPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        "dsh-provider-echo"
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let llm: Rc<LlmRuntime> = ctx.get(&dsh_core::llm::LLM).ok_or_else(|| {
                CordisError::new(
                    cordis_core::ErrorCode::PluginInvalid,
                    "dsh-provider-echo requires the \"llm\" service: load the llm plugin before the echo provider plugin",
                )
            })?;
            let adapter = Rc::new(EchoAdapter::new(Rc::clone(&self.transport)));
            let registration = llm
                .register_adapter(vec!["echo".to_string()], adapter)
                .map_err(|err| {
                    CordisError::new(
                        cordis_core::ErrorCode::PluginInvalid,
                        format!("dsh-provider-echo cannot register the \"echo\" route: {err}"),
                    )
                })?;
            ctx.effect("dsh-provider-echo.adapter", move |_scope| {
                Ok(Disposer::from_fn(move || registration.dispose()))
            })?;
            Ok(())
        })
    }
}
