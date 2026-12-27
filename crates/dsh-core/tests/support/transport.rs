//! `ScriptedTransport`（P1-03 / T3）：脚本化的 `Transport` 实现，供 dsh-core 的用例注入
//! （读循环 / 端点安全 / 失败归一 / 端口契约），不碰网络。
//!
//! 脚本由一串 [`ScriptedReply`] 组成（一次 `post` 消费一条）；正文读器 [`ScriptedBody`] 按
//! [`ScriptedStep`] 逐步交付字节 / 时间片到点 / 读错误 —— 时间片用 `WouldBlock` / `TimedOut` 表达，
//! 取消可以在片内触发（确定性模型，不用线程）。

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{self, Read};
use std::thread;
use std::time::Duration;

use dsh_core::cancel::{CancelReason, CancelToken};
use dsh_core::llm::transport::{
    Transport, TransportError, TransportErrorKind, TransportRequest, TransportResponse,
};

/// 正文读器的一步。
#[derive(Debug)]
pub enum ScriptedStep {
    /// 交付一段字节（一次 `read` 返回 `Ok(n)`；比缓冲大的会分次交付）。
    Bytes(Vec<u8>),
    /// 时间片到点：立刻回 `WouldBlock`。
    Slice,
    /// 在片内触发取消，睡 `delay` 后回时间片到点：模型「取消在片内被触发、下一个片界被观察到」。
    CancelThenSlice {
        /// 要触发的取消令牌。
        token: CancelToken,
        /// 取消理由。
        reason: CancelReason,
        /// 一片的长度（取消到被观察到的延迟上界）。
        delay: Duration,
    },
    /// 读失败（不是时间片到期）：`io::Error` 的 kind 与消息。
    ReadError {
        /// 错误的 kind。
        kind: io::ErrorKind,
        /// 错误消息。
        message: String,
    },
}

/// 脚本化的正文读器：按步骤交付字节 / 时间片 / 读错误，步骤耗尽即 EOF（`Ok(0)`）。
#[derive(Debug)]
pub struct ScriptedBody {
    steps: VecDeque<ScriptedStep>,
}

impl ScriptedBody {
    /// 用一串步骤造一个正文读器。
    pub fn new(steps: Vec<ScriptedStep>) -> Self {
        ScriptedBody {
            steps: steps.into(),
        }
    }
}

impl Read for ScriptedBody {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            let Some(step) = self.steps.pop_front() else {
                return Ok(0);
            };
            match step {
                ScriptedStep::Bytes(bytes) => {
                    if bytes.is_empty() {
                        continue;
                    }
                    let take = bytes.len().min(buf.len());
                    let rest = bytes[take..].to_vec();
                    if !rest.is_empty() {
                        self.steps.push_front(ScriptedStep::Bytes(rest));
                    }
                    buf[..take].copy_from_slice(&bytes[..take]);
                    return Ok(take);
                }
                ScriptedStep::Slice => {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "scripted read slice ended",
                    ));
                }
                ScriptedStep::CancelThenSlice {
                    token,
                    reason,
                    delay,
                } => {
                    token.cancel(reason);
                    if !delay.is_zero() {
                        thread::sleep(delay);
                    }
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "scripted read slice ended after cancel",
                    ));
                }
                ScriptedStep::ReadError { kind, message } => {
                    return Err(io::Error::new(kind, message));
                }
            }
        }
    }
}

/// 一条脚本化回复：一次响应，或一次带种类的失败。
#[derive(Debug)]
pub enum ScriptedReply {
    /// 一条响应：状态 + 响应头 + 正文步骤。
    Response {
        /// HTTP 状态码。
        status: u16,
        /// 响应头。
        headers: Vec<(String, String)>,
        /// 正文步骤（步骤耗尽即 EOF）。
        steps: Vec<ScriptedStep>,
    },
    /// 一次失败（带种类）。
    Failure {
        /// 失败种类。
        kind: TransportErrorKind,
        /// 失败消息。
        message: String,
    },
}

impl ScriptedReply {
    /// 状态 + 一段正文的响应（正文一次交付完）。
    pub fn response(status: u16, body: impl Into<Vec<u8>>) -> Self {
        ScriptedReply::Response {
            status,
            headers: Vec::new(),
            steps: vec![ScriptedStep::Bytes(body.into())],
        }
    }

    /// 状态 + 正文步骤的响应。
    pub fn with_steps(status: u16, steps: Vec<ScriptedStep>) -> Self {
        ScriptedReply::Response {
            status,
            headers: Vec::new(),
            steps,
        }
    }

    /// 加一个响应头。
    #[must_use]
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        if let ScriptedReply::Response { headers, .. } = &mut self {
            headers.push((name.into(), value.into()));
        }
        self
    }

    /// 一次失败（带种类）。
    pub fn failure(kind: TransportErrorKind, message: impl Into<String>) -> Self {
        ScriptedReply::Failure {
            kind,
            message: message.into(),
        }
    }
}

/// 脚本化的 `Transport`：按顺序回放回复，并记住每次调用的请求（计数 / 断言用）。
///
/// 回复被消费完还在调 `post` 会 panic（脚本耗尽不该静默成功 —— 「传输零调用」的断言靠
/// [`ScriptedTransport::call_count`] 看，不靠脚本耗尽）。
#[derive(Debug)]
pub struct ScriptedTransport {
    replies: RefCell<VecDeque<ScriptedReply>>,
    requests: RefCell<Vec<TransportRequest>>,
}

impl ScriptedTransport {
    /// 用一串回复造一个脚本化传输。
    pub fn new(replies: Vec<ScriptedReply>) -> Self {
        ScriptedTransport {
            replies: RefCell::new(replies.into()),
            requests: RefCell::new(Vec::new()),
        }
    }

    /// `post` 被调用的次数（「传输零调用」的断言用它）。
    pub fn call_count(&self) -> usize {
        self.requests.borrow().len()
    }

    /// 每次调用收到的请求（按顺序的拷贝）。
    pub fn requests(&self) -> Vec<TransportRequest> {
        self.requests.borrow().clone()
    }
}

impl Transport for ScriptedTransport {
    fn post(&self, request: &TransportRequest) -> Result<TransportResponse, TransportError> {
        self.requests.borrow_mut().push(request.clone());
        // 端口契约第 1 条：等响应头期间每个片查一次取消。脚本化实现没有等头（按构造即成立），这里把
        // 「进入等头时令牌已触发」建模成 Cancelled（消费方丢弃回复，不再往下发）。
        if request
            .cancel
            .as_ref()
            .is_some_and(CancelToken::is_cancelled)
        {
            return Err(TransportError::new(
                TransportErrorKind::Cancelled,
                "scripted transport: request aborted while waiting for the response headers",
            ));
        }
        let reply = self
            .replies
            .borrow_mut()
            .pop_front()
            .expect("scripted transport has no reply left");
        match reply {
            ScriptedReply::Response {
                status,
                headers,
                steps,
            } => Ok(TransportResponse {
                status,
                headers,
                body: Box::new(ScriptedBody::new(steps)),
            }),
            ScriptedReply::Failure { kind, message } => Err(TransportError::new(kind, message)),
        }
    }
}
