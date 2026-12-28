//! 传输端口与读循环（P1-03 方案 §5.6 / §6.7 / §7.4）：一次 POST 的入参 / 出参原型 + 阻塞流式读的时间语义。
//!
//! 这一层只有**端口与机制**，不含任何具体传输实现（网络与 TLS 在独立 crate `dsh-transport-ureq`：
//! ADR v1.1 / D22「端口在策略层、实现在基础设施层」）：
//!
//! - **端口**：[`Transport`] 一个方法 `post`；入参 [`TransportRequest`]，出参 [`TransportResponse`]
//!   （正文是 `Box<dyn Read>`，调用方按字节读，不在这里分帧）；失败是带种类的 [`TransportError`]；
//! - **两个等待阶段、两套预算**（方案 §5.6 / §6.7 的时间语义；§5.6 的字段表在实现时补了
//!   `allow_insecure_http` 与 `idle_timeout` 两个字段 —— 前者是 D-P1-03-19 的端点开关，后者是这里要的
//!   响应头等待预算，见下）：
//!   - **等响应头（含建连与首字节）**：`post` 的阻塞受 [`TransportRequest::idle_timeout`] 约束
//!     （缺省 300 s）——**不是**受一个 `read_slice` 约束：响应头慢过一个时间片但没超空闲预算时必须继续
//!     等，到预算才回 [`TransportErrorKind::IdleTimeout`]（消息点名 [`IDLE_WATCHDOG_LABEL`]）；实现可以
//!     自己起一条工作线程 / 通道把「等头」和「读体」分开（ureq 2.12 的 `timeout_read` 与整体 deadline
//!     都盖住整个响应，做不到「头按空闲预算、体按片」）；
//!   - **读正文**（[`read_body`]）：每次读最多等一个 `read_slice`（返回 `WouldBlock` / `TimedOut` 就把
//!     一片累进空闲预算，到达 `idle_timeout` 回 `TIMEOUT`、消息点名 `MESSAGES_IDLE`）；读到字节把预算
//!     清零（心跳注释也是字节，同样算活动）；
//!   - **取消在两个阶段都被观察到，响应延迟上界都是一个 `read_slice`**（方案 §7.4 的数字不放宽）：
//!     等响应头期间由传输实现按 `read_slice` 分片等、每片超时**先查 `request.cancel`**（已取消 ⇒
//!     `TransportErrorKind::Cancelled`，[`post_checked`] 归成 `ABORTED`）；正文读循环在每个读边界查
//!     `CancelToken`（已取消 ⇒ `ABORTED`）；两处都是**取消优先于空闲**；`post` 的取消检查点在
//!     [`TransportRequest::cancel`] 上（`post` 的签名不变）；`cancel` 是 `Option`：不传就只有空闲预算在管；
//! - **端点安全**：[`post_checked`] 是调用方该走的入口 —— 缺省拒绝明文 `http://`（回 `INVALID_CONFIG`，
//!   一次传输都不调），显式放行（[`TransportRequest::allow_insecure_http`]）才发；传输失败按种类归一成
//!   [`LlmError`] 的码；零片长 / 零预算的时间配置也在这里早拒。
//!
//! ## 端口契约
//!
//! 任何 [`Transport`] 实现都必须满足下面五条（同一组断言在脚本化实现与真实现上各跑一遍，
//! 判据在方案 §4.6 的 LSP 那一行）：
//!
//! 1. `post` 的等待（建连 + 响应头 + 首字节）受 `idle_timeout` 约束、**不受单个读时间片约束**：
//!    响应头慢过一个时间片但没超空闲预算时必须继续等、不能报错；到预算回 `IdleTimeout` 类错误；
//!    等头期间**每个 `read_slice` 查一次 `request.cancel`**（已取消 ⇒ `Cancelled`，延迟上界 = 一个
//!    `read_slice`，与正文阶段一致）；收到响应头把空闲累计清零；
//! 2. 正文读到末尾回 `Ok(0)`（EOF）；`Ok(0)` 不是「这一片没数据」；
//! 3. 正文每读最多等一个 `read_slice`，到期回 `io::ErrorKind::WouldBlock` 或 `io::ErrorKind::TimedOut`
//!    （别的 `io::Error` 一律按读失败算），且时间片到期**不丢字节、连接仍可继续读**；
//! 4. 非 2xx 状态是 `Ok(TransportResponse)`（带 `status`，由调用方按状态码分类），不是 `Err`；
//!    不跟随重定向（`3xx` 原样作为状态返回）；
//! 5. 建连 / 读 / TLS 失败是 [`TransportError`]，`kind` 必须给出种类。

use std::fmt;
use std::io::{self, Read};
use std::time::Duration;

use crate::cancel::CancelToken;
use crate::llm::failure::{LlmError, LlmFailureCode};

/// 缺省连接超时（一次建连：DNS + TCP + TLS）。
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// 缺省单次读时间片（正文每次读最多等这么久；也是等响应头的分片步长 —— 也就是取消检查的节奏；
/// 取消的响应延迟上界 = 一个时间片；可配）。
pub const DEFAULT_READ_SLICE: Duration = Duration::from_secs(1);

/// 缺省空闲预算（等响应头与读正文都用它：没有活动累计到这么多就判 `TIMEOUT`）。
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// 空闲看门狗的标签：进 `TIMEOUT` 消息（与上游 `idleWatchdog` 点名的那一个一致）。
pub const IDLE_WATCHDOG_LABEL: &str = "MESSAGES_IDLE";

/// 一次 POST 的请求形状（方案 §5.6；实现时补了 `allow_insecure_http` 与 `idle_timeout` 两个字段）。
///
/// `Debug` 是手写的：头名含 `key` / `token` / `secret` / `authorization` / `cookie` 的值一律打成
/// `<redacted>`，凭据不会经 `{:?}` / 断言失败输出漏出去。
#[derive(Clone)]
pub struct TransportRequest {
    /// 目标 URL（`http://` 或 `https://`）。
    pub url: String,
    /// 请求头：名字与值按原样发出，不改写、不丢弃（`Debug` 里凭据类头名脱敏）。
    pub headers: Vec<(String, String)>,
    /// 请求体（调用方已序列化好的文本）。
    pub body: String,
    /// 建连超时（一次请求的建连阶段）。
    ///
    /// 与 [`TransportRequest::idle_timeout`] 是**两个超时、各管一段**：建连受本字段约束，等响应头
    /// （含首字节）受 `idle_timeout` 约束；两段同时生效时**实际取小者**。`idle_timeout` 不要设得小于
    /// `connect_timeout`，否则建连慢会被报成空闲超时（`TIMEOUT` + `MESSAGES_IDLE`）而不是 `TRANSPORT`。
    pub connect_timeout: Duration,
    /// 单次读时间片：正文每次读最多等这么久；也是等响应头的**分片步长**（每片到点查一次取消 —— 也就是
    /// 取消检查的节奏）。等响应头的**上界**不看它，看 `idle_timeout`。读循环按同样的片长累进空闲预算；
    /// 取消的响应延迟上界也是它（等头 / 读正文都一样）。
    pub read_slice: Duration,
    /// 空闲预算（缺省 300 s）：等响应头的等待与正文的空闲累计都以它为上限。
    ///
    /// 与 `connect_timeout` 各管一段、实际生效取小者；**不要设得小于 `connect_timeout`**，否则建连慢
    /// 会被报成空闲超时（`TIMEOUT` + `MESSAGES_IDLE`）而不是 `TRANSPORT`。
    pub idle_timeout: Duration,
    /// 取消原语（P1-02 的 `CancelToken` 句柄；`clone` 出来共享同一个取消槽）。
    ///
    /// `post` 等响应头期间与读正文期间都查它：等头阶段已取消 ⇒ `TransportErrorKind::Cancelled`
    /// （[`post_checked`] 归成 `ABORTED`），正文阶段已取消 ⇒ `ABORTED`；取消的响应延迟上界 = 一个
    /// `read_slice`。`None` = 不传取消，只有空闲预算在管。
    pub cancel: Option<CancelToken>,
    /// 是否放行明文 `http://`（缺省 `false`：凭据头不落明文链路）。
    pub allow_insecure_http: bool,
}

impl TransportRequest {
    /// 用 URL 与请求体造一份请求（缺省连接超时 10 s、单次读时间片 1 s、空闲预算 300 s、不放行明文）。
    pub fn new(url: impl Into<String>, body: impl Into<String>) -> Self {
        TransportRequest {
            url: url.into(),
            headers: Vec::new(),
            body: body.into(),
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            read_slice: DEFAULT_READ_SLICE,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
            cancel: None,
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

    /// 换一个单次读时间片（可配的小值实测用；零片长在 [`post_checked`] / [`read_body`] 里早拒）。
    #[must_use]
    pub fn with_read_slice(mut self, slice: Duration) -> Self {
        self.read_slice = slice;
        self
    }

    /// 换一个空闲预算（可配的小值实测用；它同时约束「等响应头」与读循环的空闲累计）。
    #[must_use]
    pub fn with_idle_timeout(mut self, idle_timeout: Duration) -> Self {
        self.idle_timeout = idle_timeout;
        self
    }

    /// 挂一个取消令牌（等头与读正文两个阶段都查它；`clone` 出来的令牌共享同一个取消槽）。
    #[must_use]
    pub fn with_cancel(mut self, cancel: CancelToken) -> Self {
        self.cancel = Some(cancel);
        self
    }
}

/// 头名像凭据的那几条（`key` / `token` / `secret` / `authorization` / `cookie`）：`Debug` 里把值打成 `<redacted>`。
///
/// 脱敏规则全仓只有这一份：`TransportRequest` 的 `Debug` 与协议适配层的凭据面
/// （`RequestAuth`）都从这里取，别处不要再抄第二份词表 —— [`redacted_headers`] 是它对外给的视图。
pub fn header_is_sensitive(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    ["key", "token", "secret", "authorization", "cookie"]
        .iter()
        .any(|needle| lower.contains(needle))
}

/// `headers` 的脱敏 `Debug` 视图：`format!("{:?}", redacted_headers(&headers))` 拿到的串里凭据值恒为
/// `<redacted>`，非凭据头原样显示。协议适配层的凭据面直接复用这一个视图，不另写规则。
pub fn redacted_headers(headers: &[(String, String)]) -> RedactedHeaders<'_> {
    RedactedHeaders(headers)
}

/// 脱敏后的头列表视图（`Debug` 打 `<redacted>`；只读视图，不改原列表）。
pub struct RedactedHeaders<'a>(&'a [(String, String)]);

impl fmt::Debug for RedactedHeaders<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut list = f.debug_list();
        for (name, value) in self.0 {
            if header_is_sensitive(name) {
                list.entry(&(name.as_str(), "<redacted>"));
            } else {
                list.entry(&(name.as_str(), value.as_str()));
            }
        }
        list.finish()
    }
}

impl fmt::Debug for TransportRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TransportRequest")
            .field("url", &self.url)
            .field("headers", &redacted_headers(&self.headers))
            .field("body", &self.body)
            .field("connect_timeout", &self.connect_timeout)
            .field("read_slice", &self.read_slice)
            .field("idle_timeout", &self.idle_timeout)
            .field(
                "cancel",
                &self.cancel.as_ref().map(CancelToken::is_cancelled),
            )
            .field("allow_insecure_http", &self.allow_insecure_http)
            .finish()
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
    /// 空闲到点（等响应头超了空闲预算，或读正文的片长累计到了空闲预算）。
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
    /// 阻塞时间：建连 + 等响应头（含首字节）受 `request.idle_timeout` 约束，**不受 `read_slice` 约束**；
    /// 等头期间每个 `request.read_slice`（分片步长）查一次 `request.cancel`（已取消 ⇒ `Cancelled`）；
    /// 返回后正文读器的每次 `read` 最多等一个 `request.read_slice`（到期回 `WouldBlock` / `TimedOut`）。
    ///
    /// 零片长在 `post` 层没有配置类可报（[`TransportErrorKind`] 没有配置类），实现报 `Read` 类并点名
    /// `read_slice`；正常调用路径上 [`post_checked`] 与 [`read_body`] 在之前已早拒成 `INVALID_CONFIG`
    /// （一次传输都不调）。
    ///
    /// # Errors
    ///
    /// [`TransportError`]：建连 / 读 / TLS / 空闲 / 取消失败（必须带 [`TransportErrorKind`]）。
    fn post(&self, request: &TransportRequest) -> Result<TransportResponse, TransportError>;
}

/// 读循环的时间配置：单次读时间片 + 空闲预算（方案 §6.7）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadLoopConfig {
    /// 单次读时间片：读返回 `WouldBlock` / `TimedOut` 时按它累进空闲预算（必须非零）。
    pub read_slice: Duration,
    /// 空闲预算：没有活动累计到它就回 `TIMEOUT`。
    pub idle_timeout: Duration,
}

impl ReadLoopConfig {
    /// 从请求取读循环的时间配置（`read_slice` 与 `idle_timeout` 与传给传输的是同一对旋钮，不各配一次）。
    pub fn from_request(request: &TransportRequest) -> Self {
        ReadLoopConfig {
            read_slice: request.read_slice,
            idle_timeout: request.idle_timeout,
        }
    }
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
/// 预算清零的粒度是**字节活动**（读到任何字节、包括心跳注释的字节就清零）：本函数不解析事件；方案
/// §6.7 / §7.4 的「每得到一个事件刷新」是事件级语义，由分帧层（T4 的分帧器）在 `on_bytes` 回调里另做
/// （把「凑齐一个事件 / 收到一条注释」当活动），这里不越俎代庖。
///
/// 零片长的配置早拒（`INVALID_CONFIG`）：片长是空闲预算的累进步长，为 0 会让预算永远不前进。
///
/// # Errors
///
/// - `INVALID_CONFIG`：`config.read_slice` 为零；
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
    // 配置错优先于取消：零片长是调用方的配置错（空闲预算永远不前进），早拒排在取消检查之前，
    // 连已取消的读也不放行 —— 不然后面的「取消优先于空闲」会让零片长配置静默通过。
    if config.read_slice.is_zero() {
        return Err(LlmError::with_code(
            LlmFailureCode::InvalidConfig,
            "read loop config has a zero read slice: the idle budget could never advance",
        ));
    }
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

/// 端点安全的唯一入口：入口先查一次取消（已取消 ⇒ 直接 `ABORTED`，**一次传输都不调**，也就不把
/// 已经取消的请求发到网络上），再按 [`TransportRequest::allow_insecure_http`] 判 URL 的协议，然后调
/// [`Transport::post`]，把传输失败按种类归一成 [`LlmError`] 的码。
///
/// 缺省 `http://` 一律拒（`INVALID_CONFIG`，**一次传输都不调**：凭据头不能落明文链路）；显式放行后
/// 同 URL 照发。非 `http` / `https` 的协议同样 `INVALID_CONFIG`；零片长（`read_slice == 0`）同样早拒
/// （一次传输都不调：片长是读循环累进空闲预算的步长）。
///
/// 错误归一（方案 §5.6 / §6.3 的失败码）：`Cancelled` ⇒ `ABORTED`（含**等响应头期间**被取消 ——
/// 传输层的片界检查，上界 = 一个 `read_slice`）；`IdleTimeout` ⇒ `TIMEOUT`（消息点名
/// [`IDLE_WATCHDOG_LABEL`]）；`Connect` / `Read` / `Tls` ⇒ `TRANSPORT`；原错误的字符串进 `cause`。
///
/// # Errors
///
/// - `ABORTED`：入口查到的已取消（不调传输）或传输层报 `Cancelled`；
/// - `INVALID_CONFIG`：明文被拒 / 协议不认识 / `read_slice` 为零；
/// - `TIMEOUT` / `TRANSPORT`：传输失败按种类归一。
pub fn post_checked(
    transport: &dyn Transport,
    request: &TransportRequest,
) -> Result<TransportResponse, LlmError> {
    // 入口先查一次取消：已取消就回 ABORTED、不调 transport（不把已取消的请求真发到网络上 —— 否则
    // post 会先起工作线程连上网络、等第一个片界才查到取消）。传输层等头循环的片界检查保留原样，
    // 作为「等头中途被取消」的检查点（直调 Transport::post 时由它兜住）。
    if request
        .cancel
        .as_ref()
        .is_some_and(CancelToken::is_cancelled)
    {
        return Err(aborted_error());
    }
    if request.read_slice.is_zero() {
        return Err(LlmError::with_code(
            LlmFailureCode::InvalidConfig,
            "read_slice must be non-zero: a zero time slice can never spend the idle budget",
        ));
    }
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
