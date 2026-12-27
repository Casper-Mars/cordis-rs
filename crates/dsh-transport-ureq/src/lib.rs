//! `dsh-transport-ureq`：`llm::transport::Transport` 端口的 ureq 实现（ADR v1.1 / D22）。
//!
//! 端口在 `dsh-core`（`dsh_core::llm::transport`），实现是这个独立 crate —— 整个仓库第二处碰网络与 TLS
//! 的地方（第一处是 `rscordis` 的索引抓取）。实现只用 ureq 的公开 API：
//!
//! - `timeout_connect` = 请求的建连超时；**socket 上不设读超时**、也不设整体 `.timeout()`（ureq 2.12 的
//!   `timeout_read` 在建连后立刻作用在 socket 上，会把「等响应头」也按一个时间片掐掉；整体 deadline
//!   会把长流一刀切掉，方案 F9）；
//! - `redirects(0)`：不跟随重定向（`3xx` 原样作为状态返回）；
//! - `https_only(true)`：缺省拒绝明文链路；请求显式放行（`allow_insecure_http`）时用
//!   `https_only(false)` 的第二个 agent；
//! - 非 2xx 状态作为 `Ok(TransportResponse)` 返回（带 `status`），由调用方按状态码分类；
//! - 失败一律带 `TransportErrorKind`（建连 / 读 / TLS / 空闲）。
//!
//! ## 两个等待阶段怎么分开（ADR §6 退出条件 ① 的「请求跑在线程里」形态）
//!
//! `post` 起一条**工作线程**发请求并读正文，消费者与它之间两条通道：
//!
//! 1. **等响应头（含建连与首字节）**：`post` 在头通道上 `recv_timeout(request.idle_timeout)` ——
//!    上限是**空闲预算**（缺省 300 s），**不是**一个 `read_slice`：响应头慢过一个时间片但没超预算，
//!    继续等；到预算回 `IdleTimeout`（消息点名 `MESSAGES_IDLE`）。工作线程这一侧 socket 上没有读超时，
//!    所以头不会再被一个时间片掐断；
//! 2. **读正文**：`TransportResponse.body` 是一个通道读器，每次 `read` 在正文通道上
//!    `recv_timeout(request.read_slice)`：到期回 `WouldBlock`，由 `dsh-core` 的读循环累进空闲预算；
//!    取消时消费者丢弃这个读器（正文通道接收端没了），工作线程下一次 `send` 失败后自行收尾。
//!
//! 代价（ADR §6 ① 写过的）：一条 I/O 线程 + 一次线程间交接；取消在「等响应头」阶段观察不到（端口没有
//! 取消令牌，等头受 `idle_timeout` 约束），正文阶段的取消延迟上界仍 ≈ 一个时间片。
//!
//! 端口契约（时间片 = `WouldBlock` / `TimedOut`、`Ok(0)` = EOF、错误带种类、非 2xx 也是响应、等头
//! 受空闲预算约束）由 `dsh_core::llm::transport` 的模块文档定形；同一组断言在 `tests/loopback.rs` 里对
//! 真实现跑一遍（与 `dsh-core` 对脚本化实现跑的是同一份断言文件）。

#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rustdoc::broken_intra_doc_links)]
#![forbid(unsafe_code)]

use std::io::{self, Read};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::Duration;

use dsh_core::llm::transport::{
    Transport, TransportError, TransportErrorKind, TransportRequest, TransportResponse,
    IDLE_WATCHDOG_LABEL,
};

/// ureq 实现的传输（无状态：每次 `post` 起一条工作线程发请求 + 读正文，消费者侧按请求的空闲预算与
/// 时间片等）。
#[derive(Debug, Default, Clone, Copy)]
pub struct UreqTransport;

impl UreqTransport {
    /// 造一个 ureq 传输。
    pub fn new() -> Self {
        UreqTransport
    }
}

/// 工作线程交出来的响应头（状态 + 头）；正文随后经通道按块送出来。
struct ResponseHead {
    status: u16,
    headers: Vec<(String, String)>,
}

/// 工作线程 → 消费者：正文的一块字节，或读失败。
enum BodyMessage {
    /// 一块正文字节（非空）。
    Bytes(Vec<u8>),
    /// 读失败（别的时间片到期由消费者侧的通道等待表达，不在这里）。
    Error(io::Error),
}

impl Transport for UreqTransport {
    fn post(&self, request: &TransportRequest) -> Result<TransportResponse, TransportError> {
        let (head_tx, head_rx) = mpsc::sync_channel::<Result<ResponseHead, TransportError>>(1);
        let (body_tx, body_rx) = mpsc::sync_channel::<BodyMessage>(2);
        let worker = Worker {
            url: request.url.clone(),
            headers: request.headers.clone(),
            body: request.body.clone(),
            connect_timeout: request.connect_timeout,
            allow_insecure_http: request.allow_insecure_http,
        };
        thread::spawn(move || worker.run(head_tx, body_tx));

        let head = match head_rx.recv_timeout(request.idle_timeout) {
            Ok(Ok(head)) => head,
            Ok(Err(error)) => return Err(error),
            Err(RecvTimeoutError::Timeout) => {
                // 响应头没在空闲预算内回来：丢下 head 接收端，工作线程的 send 会失败并自行收尾。
                return Err(TransportError::new(
                    TransportErrorKind::IdleTimeout,
                    format!(
                        "no response headers within {} ms (watchdog: {IDLE_WATCHDOG_LABEL})",
                        request.idle_timeout.as_millis()
                    ),
                ));
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err(TransportError::new(
                    TransportErrorKind::Read,
                    "transport worker ended before the response headers arrived",
                ));
            }
        };
        Ok(TransportResponse {
            status: head.status,
            headers: head.headers,
            body: Box::new(ChannelReader::new(body_rx, request.read_slice)),
        })
    }
}

/// 工作线程的活：发请求（建连 + 等响应头，socket 上不设读超时），把头交出去，再按块把正文送出来。
struct Worker {
    url: String,
    headers: Vec<(String, String)>,
    body: String,
    connect_timeout: Duration,
    allow_insecure_http: bool,
}

impl Worker {
    fn run(
        self,
        head_tx: SyncSender<Result<ResponseHead, TransportError>>,
        body_tx: SyncSender<BodyMessage>,
    ) {
        let response = match self.send() {
            Ok(response) => response,
            Err(error) => {
                let _ = head_tx.send(Err(error));
                return;
            }
        };
        let head = ResponseHead {
            status: response.status(),
            headers: collect_headers(&response),
        };
        if head_tx.send(Ok(head)).is_err() {
            return;
        }
        let mut reader = response.into_reader();
        let mut buffer = [0u8; 8192];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => {
                    if body_tx
                        .send(BodyMessage::Bytes(buffer[..n].to_vec()))
                        .is_err()
                    {
                        break;
                    }
                }
                Err(error) => {
                    let _ = body_tx.send(BodyMessage::Error(error));
                    break;
                }
            }
        }
    }

    fn send(&self) -> Result<ureq::Response, TransportError> {
        // 不设 `.timeout_read()`（那会把「等响应头」也按一个时间片掐掉）、也不设 `.timeout()`
        // （那会把整条流一刀切掉）：socket 上不留读超时，时间语义全由消费者侧的通道等待表达。
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(self.connect_timeout)
            .redirects(0)
            .https_only(!self.allow_insecure_http)
            .build();
        let mut pending = agent.post(&self.url);
        for (name, value) in &self.headers {
            pending = pending.set(name, value);
        }
        match pending.send_string(&self.body) {
            Ok(response) => Ok(response),
            // 非 2xx 是合法响应（带状态码），不是传输失败（端口契约第 4 条）。
            Err(ureq::Error::Status(_, response)) => Ok(response),
            Err(ureq::Error::Transport(transport)) => Err(map_transport(&transport)),
        }
    }
}

fn collect_headers(response: &ureq::Response) -> Vec<(String, String)> {
    let mut headers = Vec::new();
    for name in response.headers_names() {
        if let Some(value) = response.header(&name) {
            headers.push((name, value.to_string()));
        }
    }
    headers
}

/// 正文读器：在正文通道上按 `read_slice` 等下一块；到期回 `WouldBlock`（读循环据此累进空闲预算）。
///
/// 取消由消费者丢下这个读器表达：正文通道接收端一没，工作线程下一次 `send` 失败就收尾（若它正阻塞在
/// socket 读上，等那次读返回再收尾 —— 这正是 ADR §6 ① 那一档的代价）。
struct ChannelReader {
    rx: Receiver<BodyMessage>,
    read_slice: Duration,
    pending: Vec<u8>,
    finished: bool,
}

impl ChannelReader {
    fn new(rx: Receiver<BodyMessage>, read_slice: Duration) -> Self {
        ChannelReader {
            rx,
            read_slice,
            pending: Vec::new(),
            finished: false,
        }
    }
}

impl Read for ChannelReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if !self.pending.is_empty() {
            let take = self.pending.len().min(buf.len());
            buf[..take].copy_from_slice(&self.pending[..take]);
            self.pending.drain(..take);
            return Ok(take);
        }
        if self.finished {
            return Ok(0);
        }
        match self.rx.recv_timeout(self.read_slice) {
            Ok(BodyMessage::Bytes(bytes)) => {
                let take = bytes.len().min(buf.len());
                buf[..take].copy_from_slice(&bytes[..take]);
                if take < bytes.len() {
                    self.pending = bytes[take..].to_vec();
                }
                Ok(take)
            }
            Ok(BodyMessage::Error(error)) => {
                self.finished = true;
                Err(io::Error::new(error.kind(), error.to_string()))
            }
            Err(RecvTimeoutError::Timeout) => Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "read slice elapsed while waiting for the next body block",
            )),
            Err(RecvTimeoutError::Disconnected) => {
                self.finished = true;
                Ok(0)
            }
        }
    }
}

/// 把 ureq 的传输错误归到端口的种类（种类必须给出，端口契约第 5 条）。
fn map_transport(transport: &ureq::Transport) -> TransportError {
    let io_kind = std::error::Error::source(transport)
        .and_then(|source| source.downcast_ref::<io::Error>())
        .map(io::Error::kind);
    let kind = classify_error(transport.kind(), transport.message(), io_kind);
    let message = match transport.message() {
        Some(message) => message.to_string(),
        None => transport.to_string(),
    };
    TransportError::new(kind, message)
}

/// ureq 的 `ErrorKind`（+ 消息 + 下层 io kind）→ 端口的 `TransportErrorKind`。
///
/// `ErrorKind::Io` 的细分：
///
/// - 下层 io 是 `TimedOut` / `WouldBlock` 算空闲类（ureq 在 socket 读超时上才会出现；本实现 socket 上
///   不设读超时，所以这一档只对「设了 socket 读超时的调用方」成立，仍按端口契约归类）；
/// - 握手失败是 TLS 类 —— **ureq 2.12 的 `rtls.rs:106` 把握手 / 配置失败包成 `ErrorKind::Io` + 消息
///   `"tls connection creation failed"`**（没有独立的 TLS kind），所以只能按消息辨认；
/// - 其余按读失败。
fn classify_error(
    kind: ureq::ErrorKind,
    message: Option<&str>,
    io_kind: Option<io::ErrorKind>,
) -> TransportErrorKind {
    match kind {
        ureq::ErrorKind::Io => {
            if let Some(io_kind) = io_kind {
                if matches!(io_kind, io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) {
                    return TransportErrorKind::IdleTimeout;
                }
            }
            if message.is_some_and(|message| message.to_ascii_lowercase().contains("tls")) {
                return TransportErrorKind::Tls;
            }
            TransportErrorKind::Read
        }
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 归类表：建连 / TLS / 空闲 / 读失败各一档（真 TLS 握手触发不了，走同一条 `classify_error` 断言）。
    #[test]
    fn classify_error_maps_ureq_kinds_to_port_kinds() {
        // 建连类
        assert_eq!(
            classify_error(
                ureq::ErrorKind::ConnectionFailed,
                Some("Connect error"),
                None
            ),
            TransportErrorKind::Connect
        );
        assert_eq!(
            classify_error(ureq::ErrorKind::Dns, None, None),
            TransportErrorKind::Connect
        );
        assert_eq!(
            classify_error(ureq::ErrorKind::TooManyRedirects, None, None),
            TransportErrorKind::Connect
        );
        // TLS 类：ureq 2.12 的 rtls.rs:106 把握手失败包成 ErrorKind::Io + 这句消息
        assert_eq!(
            classify_error(
                ureq::ErrorKind::Io,
                Some("tls connection creation failed"),
                None
            ),
            TransportErrorKind::Tls
        );
        assert_eq!(
            classify_error(
                ureq::ErrorKind::InsecureRequestHttpsOnly,
                Some("can't perform non https request with https_only set"),
                None
            ),
            TransportErrorKind::Tls
        );
        // 空闲类：Io + TimedOut / WouldBlock
        assert_eq!(
            classify_error(ureq::ErrorKind::Io, None, Some(io::ErrorKind::TimedOut)),
            TransportErrorKind::IdleTimeout
        );
        assert_eq!(
            classify_error(ureq::ErrorKind::Io, None, Some(io::ErrorKind::WouldBlock)),
            TransportErrorKind::IdleTimeout
        );
        // 读失败类
        assert_eq!(
            classify_error(
                ureq::ErrorKind::Io,
                None,
                Some(io::ErrorKind::ConnectionReset)
            ),
            TransportErrorKind::Read
        );
        assert_eq!(
            classify_error(ureq::ErrorKind::BadStatus, Some("bad status line"), None),
            TransportErrorKind::Read
        );
        assert_eq!(
            classify_error(ureq::ErrorKind::BadHeader, None, None),
            TransportErrorKind::Read
        );
    }
}
