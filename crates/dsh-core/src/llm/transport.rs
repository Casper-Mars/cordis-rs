//! 传输端口与读循环（P1-03 方案 §5.6 / §6.7 / §7.4）：一次 POST 的入参 / 出参原型 + 阻塞流式读的时间语义。
//!
//! 这一层只有**端口与机制**，不含任何具体传输实现（网络与 TLS 在独立 crate `dsh-transport-ureq`：
//! ADR v1.1 / D22「端口在策略层、实现在基础设施层」）：
//!
//! - **端口**：[`Transport`] 一个方法 `post`；入参 [`TransportRequest`]，出参 [`TransportResponse`]
//!   （正文是 `Box<dyn Read>`，调用方按字节读，不在这里分帧）；失败是带种类的 [`TransportError`]；
//! - **读循环**：[`read_body`] 把「等待响应」表达成**读时间片 + 累计空闲预算**（不设整体超时：整体超时
//!   会把长流一刀切掉）；每次读返回 `WouldBlock` / `TimedOut` 就把一片累进空闲预算，到达预算回
//!   `TIMEOUT`（消息点名 [`IDLE_WATCHDOG_LABEL`]）；读到的字节把预算清零（心跳注释也是字节，同样算
//!   活动）；取消在每个读边界检查，已取消回 `ABORTED`，且**取消优先于空闲**；
//! - **端点安全**：[`post_checked`] 是调用方该走的入口 —— 缺省拒绝明文 `http://`（回 `INVALID_CONFIG`，
//!   一次传输都不调），显式放行（[`TransportRequest::allow_insecure_http`]）才发；传输失败按种类归一成
//!   [`LlmError`] 的码。
//!
//! ## 端口契约
//!
//! 任何 [`Transport`] 实现都必须满足下面四条（同一组断言在脚本化实现与真实现上各跑一遍，
//! 判据在方案 §4.6 的 LSP 那一行）：
//!
//! 1. 正文读到末尾回 `Ok(0)`（EOF）；`Ok(0)` 不是「这一片没数据」；
//! 2. 单次读时间片到期回 `io::ErrorKind::WouldBlock` 或 `io::ErrorKind::TimedOut`（别的 `io::Error`
//!    一律按读失败算），且时间片到期**不丢字节、连接仍可继续读**；
//! 3. 非 2xx 状态是 `Ok(TransportResponse)`（带 `status`，由调用方按状态码分类），不是 `Err`；
//!    不跟随重定向（`3xx` 原样作为状态返回）；
//! 4. 建连 / 读 / TLS 失败是 [`TransportError`]，`kind` 必须给出种类。

use std::fmt;
use std::io::{self, Read};
use std::time::Duration;

use crate::cancel::CancelToken;
use crate::llm::failure::{LlmError, LlmFailureCode};

/// 缺省连接超时（一次建连：DNS + TCP + TLS）。
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// 缺省单次读时间片（取消的响应延迟上界 = 一个时间片；可配）。
pub const DEFAULT_READ_SLICE: Duration = Duration::from_secs(1);

/// 缺省空闲预算（没有活动累计到这么多就判 `TIMEOUT`）。
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// 空闲看门狗的标签：进 `TIMEOUT` 消息（与上游 `idleWatchdog` 点名的那一个一致）。
pub const IDLE_WATCHDOG_LABEL: &str = "MESSAGES_IDLE";

/// 一次 POST 的请求形状（方案 §5.6）。
#[derive(Debug, Clone)]
pub struct TransportRequest {
    /// 目标 URL（`http://` 或 `https://`）。
    pub url: String,
    /// 请求头：名字与值按原样发出，不改写、不丢弃。
    pub headers: Vec<(String, String)>,
    /// 请求体（调用方已序列化好的文本）。
    pub body: String,
    /// 建连超时（一次请求的建连阶段）。
    pub connect_timeout: Duration,
    /// 单次读时间片：实现用它设读超时；读循环按同样的片长累进空闲预算。
    pub read_slice: Duration,
    /// 是否放行明文 `http://`（缺省 `false`：凭据头不落明文链路）。
    pub allow_insecure_http: bool,
}

impl TransportRequest {
    /// 用 URL 与请求体造一份请求（缺省连接超时 10 s、单次读时间片 1 s、不放行明文）。
    pub fn new(url: impl Into<String>, body: impl Into<String>) -> Self {
        TransportRequest {
            url: url.into(),
            headers: Vec::new(),
            body: body.into(),
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            read_slice: DEFAULT_READ_SLICE,
            allow_insecure_http: false,
        }
    }

    /// 追加一个请求头（名字与值原样保留）。
    #[must_use]
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// 显式放行 / 拒绝明文 `http://`。
    #[must_use]
    pub fn with_allow_insecure_http(mut self, allow: bool) -> Self {
        self.allow_insecure_http = allow;
        self
    }

    /// 换一个单次读时间片（可配的小值实测用）。
    #[must_use]
    pub fn with_read_slice(mut self, slice: Duration) -> Self {
        self.read_slice = slice;
        self
    }
}

/// 一次 POST 的响应形状（方案 §5.6）：状态 + 响应头 + 正文读器。
///
/// 非 2xx 也是这个形状（`status` 原样带上，不折成错误）；正文是字节流，调用方按
/// [`read_body`] 的时间语义读。
pub struct TransportResponse {
    /// HTTP 状态码（2xx / 3xx / 4xx / 5xx 都原样在这里）。
    pub status: u16,
    /// 响应头（名字小写）。
    pub headers: Vec<(String, String)>,
    /// 响应正文（字节流）。
    pub body: Box<dyn Read>,
}

impl fmt::Debug for TransportResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TransportResponse")
            .field("status", &self.status)
            .field("headers", &self.headers)
            .field("body", &"<reader>")
            .finish()
    }
}

impl TransportResponse {
    /// 取一个响应头（名字大小写不敏感；同名多条时取第一条）。
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// 传输失败的种类（方案 §5.6 的 `TransportErrorKind`）：任何失败都必须给出种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransportErrorKind {
    /// 建连失败（DNS / 拒绝连接 / 地址不合法 / 重定向过多）。
    Connect,
    /// 读失败（响应解析 / 连接中断 / 非时间片到期的 I/O 错误）。
    Read,
    /// TLS 失败（握手 / 证书 / 明文链路被拒）。
    Tls,
    /// 调用方取消。
    Cancelled,
    /// 空闲到点（读时间片累计到达空闲预算）。
    IdleTimeout,
}

impl TransportErrorKind {
    /// 稳定短名（进消息与断言）。
    pub const fn as_str(self) -> &'static str {
        match self {
            TransportErrorKind::Connect => "connect",
            TransportErrorKind::Read => "read",
            TransportErrorKind::Tls => "tls",
            TransportErrorKind::Cancelled => "cancelled",
            TransportErrorKind::IdleTimeout => "idle-timeout",
        }
    }
}

impl fmt::Display for TransportErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 传输失败：种类 + 人读的消息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportError {
    kind: TransportErrorKind,
    message: String,
}

impl TransportError {
    /// 用种类与消息造一个传输失败。
    pub fn new(kind: TransportErrorKind, message: impl Into<String>) -> Self {
        TransportError {
            kind,
            message: message.into(),
        }
    }

    /// 失败的种类。
    pub fn kind(&self) -> TransportErrorKind {
        self.kind
    }

    /// 人读的消息。
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} transport error: {}", self.kind, self.message)
    }
}

impl std::error::Error for TransportError {}

/// 一次 POST 的传输接缝（单方法端口；任何实现都跑同一组端口契约，见模块文档）。
pub trait Transport {
    /// 发出请求并返回响应（状态 + 头 + 正文读器）。
    ///
    /// # Errors
    ///
    /// [`TransportError`]：建连 / 读 / TLS 失败（必须带 [`TransportErrorKind`]）。
    fn post(&self, request: &TransportRequest) -> Result<TransportResponse, TransportError>;
}

/// 读循环的时间配置：单次读时间片 + 空闲预算（方案 §6.7）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadLoopConfig {
    /// 单次读时间片：读返回 `WouldBlock` / `TimedOut` 时按它累进空闲预算。
    pub read_slice: Duration,
    /// 空闲预算：没有活动累计到它就回 `TIMEOUT`。
    pub idle_timeout: Duration,
}

impl Default for ReadLoopConfig {
    fn default() -> Self {
        ReadLoopConfig {
            read_slice: DEFAULT_READ_SLICE,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
        }
    }
}

/// 按时间片把响应正文读到 EOF，把每次读到的字节立刻交给 `on_bytes`（不攒批）。
///
/// 语义（方案 §6.7 / §7.4）：
///
/// - 每次读之前查取消（取消优先）：已取消 ⇒ `ABORTED`；
/// - 读返回 `WouldBlock` / `TimedOut`：把 `config.read_slice` 累进空闲预算，再查一次取消，预算到点
///   ⇒ `TIMEOUT`（消息点名 [`IDLE_WATCHDOG_LABEL`]）；
/// - 读到字节（`n > 0`）：空闲预算清零（心跳注释也是字节，同样算活动），字节交给 `on_bytes`；
/// - `Ok(0)`：正文结束，`Ok(())`；
/// - 其它 `io::Error`：`TRANSPORT`（读失败，不是时间片到期）。
///
/// # Errors
///
/// - `ABORTED`：调用方取消；
/// - `TIMEOUT`：空闲预算到点（消息点名 `MESSAGES_IDLE`）；
/// - `TRANSPORT`：读失败；
/// - `on_bytes` 自己回的错误（分帧 / 翻译失败）原样上抛。
pub fn read_body<F>(
    body: &mut dyn Read,
    cancel: Option<&CancelToken>,
    config: ReadLoopConfig,
    on_bytes: &mut F,
) -> Result<(), LlmError>
where
    F: FnMut(&[u8]) -> Result<(), LlmError>,
{
    let mut buffer = [0u8; 8192];
    let mut idle = Duration::ZERO;
    loop {
        if is_cancelled(cancel) {
            return Err(aborted_error());
        }
        match body.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                idle = Duration::ZERO;
                on_bytes(&buffer[..n])?;
            }
            Err(err) if is_slice_end(&err) => {
                idle += config.read_slice;
                if is_cancelled(cancel) {
                    return Err(aborted_error());
                }
                if idle >= config.idle_timeout {
                    return Err(idle_timeout_error(idle));
                }
            }
            Err(err) => {
                return Err(LlmError::with_code(
                    LlmFailureCode::Transport,
                    format!("transport read failed: {err}"),
                ));
            }
        }
    }
}

fn is_cancelled(cancel: Option<&CancelToken>) -> bool {
    cancel.is_some_and(CancelToken::is_cancelled)
}

fn is_slice_end(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

fn aborted_error() -> LlmError {
    LlmError::with_code(LlmFailureCode::Aborted, "request aborted")
}

fn idle_timeout_error(idle: Duration) -> LlmError {
    LlmError::with_code(
        LlmFailureCode::Timeout,
        format!(
            "stream idle timeout: no activity for {} ms (watchdog: {IDLE_WATCHDOG_LABEL})",
            idle.as_millis()
        ),
    )
}

/// 端点安全的唯一入口：先按 [`TransportRequest::allow_insecure_http`] 判 URL 的协议，再调
/// [`Transport::post`]，把传输失败按种类归一成 [`LlmError`] 的码。
///
/// 缺省 `http://` 一律拒（`INVALID_CONFIG`，**一次传输都不调**：凭据头不能落明文链路）；显式放行后
/// 同 URL 照发。非 `http` / `https` 的协议同样 `INVALID_CONFIG`。
///
/// 错误归一（方案 §5.6 / §6.3 的失败码）：`Cancelled` ⇒ `ABORTED`；`IdleTimeout` ⇒ `TIMEOUT`
/// （消息点名 [`IDLE_WATCHDOG_LABEL`]）；`Connect` / `Read` / `Tls` ⇒ `TRANSPORT`；原错误的
/// 字符串进 `cause`。
///
/// # Errors
///
/// - `INVALID_CONFIG`：明文被拒 / 协议不认识；
/// - `ABORTED` / `TIMEOUT` / `TRANSPORT`：传输失败按种类归一。
pub fn post_checked(
    transport: &dyn Transport,
    request: &TransportRequest,
) -> Result<TransportResponse, LlmError> {
    let scheme = url_scheme(&request.url);
    let encrypted = match scheme {
        Some(scheme) if scheme.eq_ignore_ascii_case("https") => true,
        Some(scheme) if scheme.eq_ignore_ascii_case("http") => false,
        _ => {
            return Err(LlmError::with_code(
                LlmFailureCode::InvalidConfig,
                format!(
                    "unsupported endpoint scheme in {:?}: only http and https are understood",
                    request.url
                ),
            ));
        }
    };
    if !encrypted && !request.allow_insecure_http {
        return Err(LlmError::with_code(
            LlmFailureCode::InvalidConfig,
            format!(
                "refused to send over a plaintext endpoint {:?}: allow_insecure_http is false by default",
                request.url
            ),
        ));
    }
    match transport.post(request) {
        Ok(response) => Ok(response),
        Err(err) => Err(normalize_transport_error(&err)),
    }
}

/// 取 URL 的协议段（`scheme://...` 里的 `scheme`）；没有 `://` 或协议段不合法就是 `None`。
fn url_scheme(url: &str) -> Option<&str> {
    let (scheme, _) = url.split_once("://")?;
    if scheme.is_empty() {
        return None;
    }
    let valid = scheme
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
    if !valid {
        return None;
    }
    Some(scheme)
}

fn normalize_transport_error(error: &TransportError) -> LlmError {
    let cause = error.to_string();
    match error.kind() {
        TransportErrorKind::Cancelled => {
            LlmError::with_code(LlmFailureCode::Aborted, "request aborted").with_cause(cause)
        }
        TransportErrorKind::IdleTimeout => LlmError::with_code(
            LlmFailureCode::Timeout,
            format!("stream idle timeout (watchdog: {IDLE_WATCHDOG_LABEL})"),
        )
        .with_cause(cause),
        TransportErrorKind::Connect | TransportErrorKind::Read | TransportErrorKind::Tls => {
            LlmError::with_code(LlmFailureCode::Transport, "transport failed").with_cause(cause)
        }
    }
}
