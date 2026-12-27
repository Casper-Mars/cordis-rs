//! `dsh-transport-ureq`：`llm::transport::Transport` 端口的 ureq 实现（ADR v1.1 / D22）。
//!
//! 端口在 `dsh-core`（`dsh_core::llm::transport`），实现是这个独立 crate —— 整个仓库第二处碰网络与 TLS
//! 的地方（第一处是 `rscordis` 的索引抓取）。实现只用 ureq 的公开 API：
//!
//! - `timeout_connect` = 请求的建连超时；`timeout_read` = 请求的单次读时间片；**不设整体超时**
//!   （`.timeout()` 会盖住整条流，方案 F9）；
//! - `redirects(0)`：不跟随重定向（`3xx` 原样作为状态返回）；
//! - `https_only(true)`：缺省拒绝明文链路；请求显式放行（`allow_insecure_http`）时用
//!   `https_only(false)` 的第二个 agent；
//! - 非 2xx 状态作为 `Ok(TransportResponse)` 返回（带 `status`），由调用方按状态码分类；
//! - 失败一律带 `TransportErrorKind`（建连 / 读 / TLS / 空闲）。
//!
//! 端口契约（时间片 = `WouldBlock` / `TimedOut`、`Ok(0)` = EOF、错误带种类、非 2xx 也是响应）由
//! `dsh_core::llm::transport` 的模块文档定形；同一组断言在 `tests/loopback.rs` 里对真实现跑一遍
//! （与 `dsh-core` 对脚本化实现跑的是同一份断言文件）。

#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rustdoc::broken_intra_doc_links)]
#![forbid(unsafe_code)]

use std::io::Read;

use dsh_core::llm::transport::{
    Transport, TransportError, TransportErrorKind, TransportRequest, TransportResponse,
};

/// ureq 实现的传输（无状态：每次 `post` 按请求的建连超时 / 读时间片 / 明文开关建 agent）。
#[derive(Debug, Default, Clone, Copy)]
pub struct UreqTransport;

impl UreqTransport {
    /// 造一个 ureq 传输。
    pub fn new() -> Self {
        UreqTransport
    }
}

impl Transport for UreqTransport {
    fn post(&self, request: &TransportRequest) -> Result<TransportResponse, TransportError> {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(request.connect_timeout)
            .timeout_read(request.read_slice)
            .redirects(0)
            .https_only(!request.allow_insecure_http)
            .build();
        let mut pending = agent.post(&request.url);
        for (name, value) in &request.headers {
            pending = pending.set(name, value);
        }
        let response = match pending.send_string(&request.body) {
            Ok(response) => response,
            // 非 2xx 是合法响应（带状态码），不是传输失败（端口契约第 3 条）。
            Err(ureq::Error::Status(_, response)) => response,
            Err(ureq::Error::Transport(transport)) => return Err(map_transport(&transport)),
        };
        let status = response.status();
        let headers = response
            .headers_names()
            .into_iter()
            .filter_map(|name| {
                response
                    .header(&name)
                    .map(|value| (name, value.to_string()))
            })
            .collect();
        let body: Box<dyn Read> = Box::new(response.into_reader());
        Ok(TransportResponse {
            status,
            headers,
            body,
        })
    }
}

/// 把 ureq 的传输错误归到端口的三类 + 空闲 / TLS（种类必须给出，端口契约第 4 条）。
fn map_transport(transport: &ureq::Transport) -> TransportError {
    let kind = match transport.kind() {
        ureq::ErrorKind::Io => map_io(transport),
        ureq::ErrorKind::BadStatus | ureq::ErrorKind::BadHeader | ureq::ErrorKind::HTTP => {
            TransportErrorKind::Read
        }
        ureq::ErrorKind::InsecureRequestHttpsOnly => TransportErrorKind::Tls,
        ureq::ErrorKind::InvalidUrl
        | ureq::ErrorKind::UnknownScheme
        | ureq::ErrorKind::Dns
        | ureq::ErrorKind::ConnectionFailed
        | ureq::ErrorKind::TooManyRedirects
        | ureq::ErrorKind::InvalidProxyUrl
        | ureq::ErrorKind::ProxyConnect
        | ureq::ErrorKind::ProxyUnauthorized => TransportErrorKind::Connect,
    };
    let message = match transport.message() {
        Some(message) => message.to_string(),
        None => transport.to_string(),
    };
    TransportError::new(kind, message)
}

/// `ErrorKind::Io` 的细分：读时间片到点（`TimedOut` / `WouldBlock`）是空闲类；握手报错是 TLS 类；
/// 其余按读失败。
fn map_io(transport: &ureq::Transport) -> TransportErrorKind {
    let source = std::error::Error::source(transport);
    if let Some(io_error) = source.and_then(|source| source.downcast_ref::<std::io::Error>()) {
        if matches!(
            io_error.kind(),
            std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
        ) {
            return TransportErrorKind::IdleTimeout;
        }
    }
    if transport
        .message()
        .is_some_and(|message| message.to_ascii_lowercase().contains("tls"))
    {
        return TransportErrorKind::Tls;
    }
    TransportErrorKind::Read
}
