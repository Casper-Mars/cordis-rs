//! DeepSeek 适配器（P1-03 方案 §6.3；上游 `adapter.ts` 的机制替换）。
//!
//! 一次 `stream`  = 一次 HTTP 请求（**重试不在这里**，D-P1-03-06 / §8 第 4 条：调用方看到的
//! `Transport::post` 次数恒为 1，决策只由 `llm_retry::plan_retry` 产生）：
//!
//! 1. `admit` 准入 → `resolve_auth` 拿凭据（`None` ⇒ `missing_credential`）→ `serialize` 出请求体；
//! 2. 发 `POST <root>/messages`（头：`content-type` / `accept` / `anthropic-version` /
//!    `user-agent` / tool 变更时 `anthropic-beta` + provider 给的凭据头；**不发** `x-deepseek-harness-*`、
//!    **不读** `DSH_USER_AGENT_SUFFIX`，D-P1-03-20）；
//! 3. 非 2xx ⇒ `provider_error` 分类（带响应身份）；2xx ⇒ 读循环喂分帧器、分帧器喂翻译状态机、chunk 进 `sink`；
//! 4. 失败统一归一（[`normalize_stream_failure`]）：空闲到点 ⇒ `TIMEOUT`（消息点名 `MESSAGES_IDLE`）、
//!    取消 ⇒ `ABORTED`、其它失败原样上抛但**把响应身份并进 `failure`**（已有的不覆盖）。
//!
//! 本模块**不含凭据实现**（T5 的 `llm_deepseek_api_key`）：它只依赖 [`DeepSeekProvider`] 这个抽象。

use std::fmt;
use std::io::{self, Read};
use std::rc::Rc;
use std::time::Duration;

use serde_json::Value as JsonValue;

use crate::llm::transport::{
    post_checked, read_body, redacted_headers, ReadLoopConfig, Transport, TransportRequest,
    TransportResponse, IDLE_WATCHDOG_LABEL,
};
use crate::llm::{
    ChunkSink, GenerateRequest, LlmAdapter, LlmError, LlmFailureCode, ProviderInfo,
    ResolvedModelInfo, ResolvedRetryPolicy,
};

use super::catalog::catalog_model_info;
use super::config::{DeepSeekConnection, DEFAULT_PROVIDER_NAME};
use super::errors::{provider_error, response_identity, ResponseIdentity};
use super::messages_api::messages_url;
use super::serialize::{request_betas, serialize};
use super::sse::SseFramer;
use super::translate::Translator;
use super::wire::WireRequest;

/// 固定的 `User-Agent` 形态（D-P1-03-20）：不读环境变量、不发 harness 私有头。
pub const USER_AGENT: &str = concat!(
    "dsh-rs/",
    env!("CARGO_PKG_VERSION"),
    " (+https://github.com/Casper-Mars/cordis-rs)"
);

/// 请求头 `anthropic-version` 的值（Messages 协议版本）。
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// 非 2xx 错误体的读取上限：错误体只用来分类与拼 `cause`，不参与任何语义，超出按 EOF 截断。
pub const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

/// 只交付前 `limit` 字节、其余当 EOF 的读器（错误体的长度上限用；读循环照常按时间片走）。
struct CappedBody<'a> {
    inner: &'a mut dyn Read,
    remaining: usize,
}

impl<'a> CappedBody<'a> {
    fn new(inner: &'a mut dyn Read, limit: usize) -> Self {
        CappedBody {
            inner,
            remaining: limit,
        }
    }
}

impl Read for CappedBody<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.remaining == 0 || buf.is_empty() {
            return Ok(0);
        }
        let cap = buf.len().min(self.remaining);
        let read = self.inner.read(&mut buf[..cap])?;
        self.remaining -= read;
        Ok(read)
    }
}

/// 一次请求的凭据面：provider 解析出来的请求头（本期只有凭据头；收回 / 失败映射归 T5 之后的面）。
///
/// `Debug` 是手写的，且**复用** `llm::transport::redacted_headers` 那一条规则（不在本模块再抄一份词表）：
/// 值像凭据的头一律打成 `<redacted>`，凭据不会经 `{:?}` / 断言失败输出漏出去（方案 §8 第 9 条）。
#[derive(Clone, Default, PartialEq, Eq)]
pub struct RequestAuth {
    headers: Vec<(String, String)>,
}

impl fmt::Debug for RequestAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&redacted_headers(&self.headers), f)
    }
}

impl RequestAuth {
    /// 用一组头造一份凭据面（例如 `x-api-key`）。
    pub fn new(headers: Vec<(String, String)>) -> Self {
        RequestAuth { headers }
    }

    /// 追加一个头。
    #[must_use]
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// 要并进模型请求的头（原样，不改写、不丢弃）。
    pub fn headers(&self) -> &[(String, String)] {
        &self.headers
    }
}

/// 一条 `replay` 信封被丢弃的诊断（不带消息内容与签名）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayDegrade {
    /// provider 路由键。
    pub provider: String,
    /// 模型 id。
    pub model: String,
    /// 丢弃原因（例如 `DeepSeek Messages replay: invalid signature`）。
    pub reason: String,
}

/// 适配器的依赖袋（上游 `DeepSeekAdapterOptions` 的 Rust 形状）。
///
/// 凭据、连接代与诊断都从这里问：适配器自己不认识环境变量、不认识凭据服务。
pub trait DeepSeekProvider {
    /// 当前已校验的连接事实（每次操作重读一次：配置变了下一次请求就生效）。
    fn connection(&self) -> DeepSeekConnection;

    /// 为 `endpoint` 解析凭据头；`Ok(None)` = 这条路由没有可用凭据（适配器转而报
    /// [`DeepSeekProvider::missing_credential`]）。**不重读**端点，用传入的连接快照。
    ///
    /// # Errors
    ///
    /// provider 自己的失败（例如凭据值不可用）。
    fn resolve_auth(
        &self,
        connection: &DeepSeekConnection,
        endpoint: &str,
    ) -> Result<Option<RequestAuth>, LlmError>;

    /// `provider_info` 的展示名（缺省 `DeepSeek`；凭据插件可以覆盖成自己的品牌名）。
    fn provider_name(&self) -> String {
        DEFAULT_PROVIDER_NAME.to_string()
    }

    /// 没有可用凭据时的失败（缺省 `MISSING_CREDENTIAL`；凭据插件可换文案，但**不许带 key 的值**）。
    fn missing_credential(&self, _connection: &DeepSeekConnection, provider: &str) -> LlmError {
        LlmError::with_code(
            LlmFailureCode::MissingCredential,
            format!("llm-deepseek: no credential for provider route {provider:?}"),
        )
    }

    /// 在**任何网络 I/O 之前**拒绝一个模型；缺省全部放行。
    ///
    /// # Errors
    ///
    /// provider 自己的拒绝（例如目录里没有这个模型）。
    fn admit(&self, _connection: &DeepSeekConnection, _model: &str) -> Result<(), LlmError> {
        Ok(())
    }

    /// 一条历史 replay 信封被丢弃时的诊断（只带原因）。
    fn on_replay_degrade(&self, _detail: &ReplayDegrade) {}
}
/// DeepSeek Messages 适配器：一个 `Transport` + 一个 `DeepSeekProvider`（两个依赖都是抽象）。
pub struct DeepSeekAdapter {
    transport: Rc<dyn Transport>,
    provider: Rc<dyn DeepSeekProvider>,
}

impl fmt::Debug for DeepSeekAdapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeepSeekAdapter")
            .field("transport", &"<dyn Transport>")
            .field("provider", &"<dyn DeepSeekProvider>")
            .finish()
    }
}

impl DeepSeekAdapter {
    /// 用传输实现与依赖袋造一个适配器（适配器实例不可变：配置从 `provider.connection()` 每次重读）。
    pub fn new(transport: Rc<dyn Transport>, provider: Rc<dyn DeepSeekProvider>) -> Self {
        DeepSeekAdapter {
            transport,
            provider,
        }
    }

    /// 传输实现（用例断言调用次数用）。
    pub fn transport(&self) -> &Rc<dyn Transport> {
        &self.transport
    }

    /// 依赖袋。
    pub fn provider(&self) -> &Rc<dyn DeepSeekProvider> {
        &self.provider
    }

    /// 拼一次请求的头（顺序固定，便于断言）：协议头 → `anthropic-beta`（有 tool 变更才带）→ 凭据头。
    fn request_headers(body: &WireRequest, auth: &RequestAuth) -> Vec<(String, String)> {
        let mut headers = vec![
            ("content-type".to_string(), "application/json".to_string()),
            ("accept".to_string(), "text/event-stream".to_string()),
            (
                "anthropic-version".to_string(),
                ANTHROPIC_VERSION.to_string(),
            ),
            ("user-agent".to_string(), USER_AGENT.to_string()),
        ];
        let betas = request_betas(body);
        if !betas.is_empty() {
            headers.push(("anthropic-beta".to_string(), betas.join(",")));
        }
        headers.extend(auth.headers().iter().cloned());
        headers
    }

    /// 一次模型请求（一次 HTTP；重试不在这里）。
    fn generate(
        &self,
        request: &GenerateRequest,
        connection: &DeepSeekConnection,
        sink: &mut dyn ChunkSink,
    ) -> Result<(), LlmError> {
        let auth = match self
            .provider
            .resolve_auth(connection, connection.base_url.as_str())?
        {
            Some(auth) => auth,
            None => {
                return Err(self
                    .provider
                    .missing_credential(connection, &request.provider))
            }
        };
        let mut degrade = |reason: &str| {
            self.provider.on_replay_degrade(&ReplayDegrade {
                provider: request.provider.clone(),
                model: request.model.clone(),
                reason: reason.to_string(),
            });
        };
        let body = serialize(request, connection, &mut degrade)?;
        let body_text = serde_json::to_string(&body.to_json()).map_err(|err| {
            LlmError::with_code(
                LlmFailureCode::InvalidRequest,
                format!("llm-deepseek: cannot serialize the request body: {err}"),
            )
        })?;
        // 一份时间配置：建连预算用传输的缺省（10 s），空闲预算用连接的 streamIdleTimeoutMs。
        // 两者的大小关系由 resolve_options 守住（空闲预算小于建连预算直接 INVALID_CONFIG），
        // 所以「慢建连被报成空闲超时」这种看不出因果的组合进不来。
        let mut transport_request =
            TransportRequest::new(messages_url(&connection.base_url), body_text)
                .with_allow_insecure_http(connection.allow_insecure_http)
                .with_idle_timeout(Duration::from_millis(connection.stream_idle_timeout_ms));
        transport_request.headers = Self::request_headers(&body, &auth);
        transport_request.cancel = request.cancel.clone();

        let mut identity = ResponseIdentity::empty();
        let outcome = self.stream_response(request, &transport_request, sink, &mut identity);
        outcome.map_err(|error| normalize_stream_failure(error, &identity))
    }

    /// 发请求并把响应推进 `sink`（拿到响应头就把身份记进 `identity`，失败归一要用它）。
    fn stream_response(
        &self,
        request: &GenerateRequest,
        transport_request: &TransportRequest,
        sink: &mut dyn ChunkSink,
        identity: &mut ResponseIdentity,
    ) -> Result<(), LlmError> {
        let mut response = post_checked(self.transport.as_ref(), transport_request)?;
        *identity = response_identity(&response.headers);
        let config = ReadLoopConfig::from_request(transport_request);
        if !(200..300).contains(&response.status) {
            return Err(self.error_response(request, &mut response, config));
        }
        let mut framer = SseFramer::new();
        let mut translator = Translator::new(&request.model, identity.clone());
        let result = {
            let mut on_bytes = |bytes: &[u8]| -> Result<(), LlmError> {
                for event in framer.push(bytes)? {
                    translator.push(&event, sink)?;
                }
                Ok(())
            };
            read_body(
                &mut *response.body,
                request.cancel.as_ref(),
                config,
                &mut on_bytes,
            )
        };
        result?;
        translator.check_closed()
    }

    /// 非 2xx：把**错误体也按读循环读出来**（同一套时间片 / 取消 / 空闲预算，另加长度上限），再按状态码
    /// 与正文分类。
    ///
    /// 为什么不能直接 `read_to_string`：真实传输与脚本化传输的正文读器在片界回 `WouldBlock`，
    /// 一次直读会被判成读失败，于是 `provider_error` 只剩状态码 —— `QUOTA` /
    /// `CONTEXT_WINDOW_EXCEEDED` 的文案判定、`message` 与 `cause` 全丢，等错误体期间也观察不到取消。
    ///
    /// 读错误体本身失败时的口径：取消 / 空闲到点 ⇒ 原错上抛（上层归一成 `ABORTED` / `TIMEOUT`，
    /// 状态码不是失败原因）；其它读失败 ⇒ 状态码的分类照旧成立，读失败的原因**并进 `cause`**（不吞）。
    fn error_response(
        &self,
        request: &GenerateRequest,
        response: &mut TransportResponse,
        config: ReadLoopConfig,
    ) -> LlmError {
        let mut bytes: Vec<u8> = Vec::new();
        let read_result = {
            let mut collect = |chunk: &[u8]| -> Result<(), LlmError> {
                bytes.extend_from_slice(chunk);
                Ok(())
            };
            let mut capped = CappedBody::new(&mut *response.body, MAX_ERROR_BODY_BYTES);
            read_body(&mut capped, request.cancel.as_ref(), config, &mut collect)
        };
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let raw = serde_json::from_str::<JsonValue>(&text).unwrap_or(JsonValue::Null);
        let failure = provider_error(&raw, Some(response.status), &response.headers);
        match read_result {
            Ok(()) => failure.with_cause(text),
            Err(err)
                if matches!(
                    err.code(),
                    LlmFailureCode::Aborted | LlmFailureCode::Timeout
                ) =>
            {
                err
            }
            Err(err) => failure.with_cause(format!("{text} (error body read failed: {err})")),
        }
    }
}

impl LlmAdapter for DeepSeekAdapter {
    fn provider_info(&self, provider: &str) -> ProviderInfo {
        ProviderInfo {
            id: provider.to_string(),
            name: self.provider.provider_name(),
        }
    }

    fn provider_retry_policy(&self, _provider: &str) -> Option<ResolvedRetryPolicy> {
        Some(self.provider.connection().retry_policy)
    }

    fn resolve_model(&self, provider: &str, model: &str) -> Result<ResolvedModelInfo, LlmError> {
        Ok(catalog_model_info(
            &self.provider.connection(),
            provider,
            model,
        ))
    }

    fn stream(&self, request: &GenerateRequest, sink: &mut dyn ChunkSink) -> Result<(), LlmError> {
        let connection = self.provider.connection();
        self.provider.admit(&connection, &request.model)?;
        self.generate(request, &connection, sink)
    }
}

/// 把 `generate` 边界上的失败归一成最终形状（上游 `adapter.ts#generate` 的 `catch`）。
///
/// - `TIMEOUT`：消息换成 `DeepSeek Messages stream idle timeout`，并**点名** `MESSAGES_IDLE`；
/// - `ABORTED`：消息换成 `DeepSeek Messages request aborted`；
/// - 其它失败：原样，只**补**响应身份（失败自己带的 id 优先，已有的不覆盖）；
/// - 什么都没改就原样返回（保住原来的 `cause`）。
///
/// 非 `LlmError` 的错误（Rust 侧跨不过这个边界：读循环与传输已经把 I/O 失败归成 `TRANSPORT` /
/// `TIMEOUT`）在 TS 里落 `TRANSPORT`（`DeepSeek Messages transport failed`）；这里同义地由
/// `post_checked` / `read_body` 的归一承担。
#[must_use]
pub fn normalize_stream_failure(error: LlmError, identity: &ResponseIdentity) -> LlmError {
    let original = error.failure.clone();
    let mut failure = original.clone();
    let rewritten = match failure.code {
        LlmFailureCode::Timeout => {
            failure.message =
                format!("DeepSeek Messages stream idle timeout (watchdog: {IDLE_WATCHDOG_LABEL})");
            true
        }
        LlmFailureCode::Aborted => {
            failure.message = "DeepSeek Messages request aborted".to_string();
            true
        }
        _ => false,
    };
    let merged = identity.merge_into(&mut failure);
    if rewritten || merged {
        LlmError::new(failure).with_cause(error.to_string())
    } else {
        error
    }
}
