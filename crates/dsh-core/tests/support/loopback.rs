//! `LoopbackServer`（P1-03 / T3）：本机回环服务的**线上字节脚本** —— 请求解析 + 响应序列化
//! （`content-length` 与 `chunked` 两种分帧 + 段间延迟）。
//!
//! **没有 socket**：网络套接字只许出现在 `crates/dsh-transport-ureq/tests/`（门禁第 6 条），
//! 所以这里只产字节。真的 `TcpListener` 层在 `crates/dsh-transport-ureq/tests/loopback.rs`
//! 用一个薄循环驱动这份脚本；dsh-core 的用例也能用它造回环形状的响应字节（不重复造）。T4 / T5 / T8 复用。

#![allow(dead_code)]

use std::time::Duration;

/// 一条收到的请求（按 HTTP/1.1 解析；头名小写）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopbackRequest {
    /// 方法（`POST` 等）。
    pub method: String,
    /// 请求目标（路径 + 查询）。
    pub target: String,
    /// 请求头（名字小写、值去首尾空白）。
    pub headers: Vec<(String, String)>,
    /// 请求体（按 `content-length` 截取）。
    pub body: Vec<u8>,
}

impl LoopbackRequest {
    /// 取一个请求头（名字大小写不敏感）。
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// 把已收到的原始字节按 HTTP/1.1 请求解析；头不齐或 `content-length` 的体不齐就回 `None`
/// （调用方继续读）。
pub fn parse_loopback_request(raw: &[u8]) -> Option<LoopbackRequest> {
    let split = find_bytes(raw, b"\r\n\r\n")?;
    let head = std::str::from_utf8(&raw[..split]).ok()?;
    let mut lines = head.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split(' ');
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let _version = parts.next()?;
    let mut headers = Vec::new();
    let mut content_length = 0usize;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let (name, value) = line.split_once(':')?;
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim().to_string();
        if name == "content-length" {
            content_length = value.parse().ok()?;
        }
        headers.push((name, value));
    }
    let body_start = split + 4;
    if raw.len() < body_start + content_length {
        return None;
    }
    let body = raw[body_start..body_start + content_length].to_vec();
    Some(LoopbackRequest {
        method,
        target,
        headers,
        body,
    })
}

/// 响应体的分帧写法。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopbackFraming {
    /// `content-length`：一个长度头，体直接跟在头后面。
    ContentLength,
    /// `transfer-encoding: chunked`：每段一个 chunk（`<hex>\r\n<data>\r\n`），结尾 `0\r\n\r\n`。
    Chunked,
}

/// 响应体的一段：`delay` 是这一段之前服务端的停顿（模拟两条事件之间的静默）。
#[derive(Debug, Clone)]
pub struct LoopbackChunk {
    /// 这一段的字节。
    pub bytes: Vec<u8>,
    /// 发这一段之前的停顿。
    pub delay: Duration,
}

impl LoopbackChunk {
    /// 立刻发的一段。
    pub fn now(bytes: impl Into<Vec<u8>>) -> Self {
        LoopbackChunk {
            bytes: bytes.into(),
            delay: Duration::ZERO,
        }
    }

    /// 停 `delay` 再发的一段。
    pub fn after(delay: Duration, bytes: impl Into<Vec<u8>>) -> Self {
        LoopbackChunk {
            bytes: bytes.into(),
            delay,
        }
    }
}

/// 一条回环响应（状态 + 头 + 分段的正文 + 分帧写法）。
#[derive(Debug, Clone)]
pub struct LoopbackResponse {
    /// HTTP 状态码。
    pub status: u16,
    /// 响应头（不含 `content-length` / `transfer-encoding` / `connection`，这三样由分帧与这里补）。
    pub headers: Vec<(String, String)>,
    /// 正文的各段（按顺序发；每段之前按 `delay` 停顿）。
    pub chunks: Vec<LoopbackChunk>,
    /// 分帧写法。
    pub framing: LoopbackFraming,
    /// 响应头之前的停顿（模拟服务端慢回头：等响应头的等待超过一个时间片但没超空闲预算）。
    pub head_delay: Duration,
}

impl LoopbackResponse {
    /// `content-length` 的一条响应（整段正文）。
    pub fn with_body(status: u16, body: impl Into<Vec<u8>>) -> Self {
        LoopbackResponse {
            status,
            headers: Vec::new(),
            chunks: vec![LoopbackChunk::now(body)],
            framing: LoopbackFraming::ContentLength,
            head_delay: Duration::ZERO,
        }
    }

    /// `chunked` 的一条响应（每段一个 chunk，可带段间延迟）。
    pub fn chunked(status: u16, chunks: Vec<LoopbackChunk>) -> Self {
        LoopbackResponse {
            status,
            headers: Vec::new(),
            chunks,
            framing: LoopbackFraming::Chunked,
            head_delay: Duration::ZERO,
        }
    }

    /// 加一个响应头。
    #[must_use]
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// 让响应头晚 `delay` 才发（socket 层先睡再写头）。
    #[must_use]
    pub fn with_head_delay(mut self, delay: Duration) -> Self {
        self.head_delay = delay;
        self
    }

    /// 正文总长度（`content-length` 用）。
    pub fn body_len(&self) -> usize {
        self.chunks.iter().map(|chunk| chunk.bytes.len()).sum()
    }

    /// 响应头（状态行 + 各头 + 分帧头 + `connection: close` + 空行）。
    pub fn head_bytes(&self) -> Vec<u8> {
        let mut text = String::new();
        text.push_str(&format!(
            "HTTP/1.1 {} {}\r\n",
            self.status,
            reason_phrase(self.status)
        ));
        for (name, value) in &self.headers {
            text.push_str(&format!("{name}: {value}\r\n"));
        }
        match self.framing {
            LoopbackFraming::ContentLength => {
                text.push_str(&format!("content-length: {}\r\n", self.body_len()));
            }
            LoopbackFraming::Chunked => {
                text.push_str("transfer-encoding: chunked\r\n");
            }
        }
        let has_connection = self
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("connection"));
        if !has_connection {
            text.push_str("connection: close\r\n");
        }
        text.push_str("\r\n");
        text.into_bytes()
    }

    /// 第 `index` 段要发的字节（`chunked` 时带尺寸行与结尾 CRLF；空段不产字节）。
    pub fn chunk_wire(&self, index: usize) -> Vec<u8> {
        let Some(chunk) = self.chunks.get(index) else {
            return Vec::new();
        };
        match self.framing {
            LoopbackFraming::ContentLength => chunk.bytes.clone(),
            LoopbackFraming::Chunked => {
                if chunk.bytes.is_empty() {
                    return Vec::new();
                }
                let mut wire = format!("{:x}\r\n", chunk.bytes.len()).into_bytes();
                wire.extend_from_slice(&chunk.bytes);
                wire.extend_from_slice(b"\r\n");
                wire
            }
        }
    }

    /// 收尾字节（`chunked` 的 `0\r\n\r\n`；`content-length` 没有）。
    pub fn tail_bytes(&self) -> Vec<u8> {
        match self.framing {
            LoopbackFraming::ContentLength => Vec::new(),
            LoopbackFraming::Chunked => b"0\r\n\r\n".to_vec(),
        }
    }

    /// 整条响应的线上字节（不分段发、不等待）。
    pub fn to_wire_bytes(&self) -> Vec<u8> {
        let mut wire = self.head_bytes();
        for index in 0..self.chunks.len() {
            wire.extend_from_slice(&self.chunk_wire(index));
        }
        wire.extend_from_slice(&self.tail_bytes());
        wire
    }
}

/// 回环服务的脚本：按顺序给每次连接（一次请求）一条响应。
///
/// socket 层由调用方驱动（`crates/dsh-transport-ureq/tests/loopback.rs` 的 `TcpListener` 循环）：
/// 每接受一个连接、读完一条请求，就写这条响应的 [`LoopbackResponse::head_bytes`]、逐段写
/// [`LoopbackResponse::chunk_wire`]（段前按 `delay` 停）与 [`LoopbackResponse::tail_bytes`]。
#[derive(Debug, Clone, Default)]
pub struct LoopbackServer {
    responses: Vec<LoopbackResponse>,
}

impl LoopbackServer {
    /// 空脚本。
    pub fn new() -> Self {
        LoopbackServer {
            responses: Vec::new(),
        }
    }

    /// 追加一条响应。
    #[must_use]
    pub fn with_response(mut self, response: LoopbackResponse) -> Self {
        self.responses.push(response);
        self
    }

    /// 追加一条响应（可变引用版）。
    pub fn push(&mut self, response: LoopbackResponse) {
        self.responses.push(response);
    }

    /// 第 `index` 条响应。
    pub fn response(&self, index: usize) -> Option<&LoopbackResponse> {
        self.responses.get(index)
    }

    /// 响应条数（= 脚本里预期的连接数）。
    pub fn len(&self) -> usize {
        self.responses.len()
    }

    /// 是否一条响应都没有。
    pub fn is_empty(&self) -> bool {
        self.responses.is_empty()
    }

    /// 取走全部响应（socket 层按顺序消费）。
    pub fn into_responses(self) -> Vec<LoopbackResponse> {
        self.responses
    }
}

/// 状态码的默认原因短语（只为线上字节完整；不校验未知码）。
pub fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}
