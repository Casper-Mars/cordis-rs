//! P1-03 / T3 传输端口与读循环的用例（账本 P103-B38 / B39）：
//!
//! - `p103_b38_transport_read_loop`：时间片 / 空闲预算 / 取消 / 心跳刷新 / 读失败 + 同一组端口契约断言
//!   （脚本化实现；真实现的同一组断言在 `crates/dsh-transport-ureq/tests/loopback.rs`，同一份断言文件）；
//! - `p103_b39_secure_endpoint`：`http://` 缺省拒（`INVALID_CONFIG` 且传输零调用）、显式放行才发。

// 读循环的 `Result<(), LlmError>` 形状由方案 §5.3 钉死（`LlmError` 不包 `Box` 改形）；例外就近关在本测试 crate（与 `dsh_core::llm` 同一口径）。
#![allow(clippy::result_large_err)]

mod support;

use std::io;
use std::time::{Duration, Instant};

use dsh_core::cancel::{CancelReason, CancelToken};
use dsh_core::llm::transport::{
    post_checked, read_body, ReadLoopConfig, Transport, TransportErrorKind, TransportRequest,
};
use dsh_core::llm::{LlmError, LlmFailureCode};
use support::transport::{ScriptedBody, ScriptedReply, ScriptedStep, ScriptedTransport};
use support::transport_contract::assert_transport_port_contract;

fn slice_config(read_slice_ms: u64, idle_timeout_ms: u64) -> ReadLoopConfig {
    ReadLoopConfig {
        read_slice: Duration::from_millis(read_slice_ms),
        idle_timeout: Duration::from_millis(idle_timeout_ms),
    }
}

/// 用例里的极简事件分帧器：按空行（`\n\n`）把读循环交来的字节切成事件（读循环只交字节，不分帧）。
struct EventFramer {
    buffer: Vec<u8>,
    events: Vec<String>,
}

impl EventFramer {
    fn new() -> Self {
        EventFramer {
            buffer: Vec::new(),
            events: Vec::new(),
        }
    }

    fn feed(&mut self, bytes: &[u8]) -> Result<(), LlmError> {
        self.buffer.extend_from_slice(bytes);
        while let Some(position) = self.buffer.windows(2).position(|window| window == b"\n\n") {
            let event = String::from_utf8(self.buffer[..position].to_vec()).expect("utf-8 event");
            self.buffer.drain(..position + 2);
            self.events.push(event);
        }
        Ok(())
    }

    fn events(&self) -> Vec<String> {
        self.events.clone()
    }

    fn pending_bytes(&self) -> usize {
        self.buffer.len()
    }
}

/// P103-B38：流的超时与取消语义（时间片 + 累计空闲预算；心跳与事件都算活动；取消优先于空闲）。
#[test]
fn p103_b38_transport_read_loop() {
    let event_a = b"event: a\ndata: one\n\n".to_vec();
    let event_b = b"event: b\ndata: two\n\n".to_vec();
    let heartbeat = b": keepalive\n\n".to_vec();

    // (1) 时间片到点但未超预算 ⇒ 继续读完后续事件（事件完整、字节不丢）。
    let config = slice_config(10, 100);
    let mut body = ScriptedBody::new(vec![
        ScriptedStep::Bytes(event_a.clone()),
        ScriptedStep::Slice,
        ScriptedStep::Slice,
        ScriptedStep::Bytes(event_b.clone()),
        ScriptedStep::Slice,
    ]);
    let mut framer = EventFramer::new();
    read_body(&mut body, None, config, &mut |bytes| framer.feed(bytes))
        .expect("a time slice below the idle budget must continue reading");
    let events = framer.events();
    assert_eq!(events.len(), 2, "both events are delivered after the slice");
    assert_eq!(events[0], "event: a\ndata: one");
    assert_eq!(events[1], "event: b\ndata: two");
    assert_eq!(framer.pending_bytes(), 0, "no trailing half event is left");

    // (2) 空闲预算到点 ⇒ TIMEOUT 且消息点名 MESSAGES_IDLE（停顿前的那个事件已经交出去）。
    let config = slice_config(10, 30);
    let mut body = ScriptedBody::new(vec![
        ScriptedStep::Bytes(event_a.clone()),
        ScriptedStep::Slice,
        ScriptedStep::Slice,
        ScriptedStep::Slice,
        ScriptedStep::Slice,
    ]);
    let mut framer = EventFramer::new();
    let err = read_body(&mut body, None, config, &mut |bytes| framer.feed(bytes))
        .expect_err("the idle budget is reached");
    assert_eq!(err.code(), &LlmFailureCode::Timeout);
    assert!(
        err.message().contains("MESSAGES_IDLE"),
        "the idle timeout names the watchdog: {:?}",
        err.message()
    );
    assert_eq!(
        framer.events().len(),
        1,
        "the event before the stall was delivered"
    );
    assert_eq!(
        err.failure().status,
        None,
        "an idle timeout invents no status"
    );

    // (3) 取消在片内被触发 ⇒ 下一个片界被观察成 ABORTED；延迟上界 = 一个时间片（20 ms 实测）。
    let config = slice_config(20, 5_000);
    let token = CancelToken::new();
    let mut body = ScriptedBody::new(vec![ScriptedStep::CancelThenSlice {
        token: token.clone(),
        reason: CancelReason::Caller,
        delay: Duration::from_millis(20),
    }]);
    let mut framer = EventFramer::new();
    let started = Instant::now();
    let err = read_body(&mut body, Some(&token), config, &mut |bytes| {
        framer.feed(bytes)
    })
    .expect_err("a cancel inside the slice is observed at the slice boundary");
    let cancel_latency = started.elapsed();
    assert_eq!(err.code(), &LlmFailureCode::Aborted);
    assert_eq!(err.message(), "request aborted");
    assert!(
        cancel_latency >= Duration::from_millis(20),
        "the cancel is observed at the end of the slice: {cancel_latency:?}"
    );
    assert!(
        cancel_latency <= Duration::from_millis(20) + Duration::from_millis(500),
        "cancellation latency upper bound = one read slice: {cancel_latency:?}"
    );
    println!("p103_b38 cancel latency: read slice 20 ms, observed after {cancel_latency:?}");

    // (4) 已取消的令牌在第一次读之前就被观察到（取消优先；一个字节都不收）。
    let config = slice_config(10, 10);
    let token = CancelToken::new();
    token.cancel(CancelReason::Caller);
    let mut body = ScriptedBody::new(vec![ScriptedStep::Bytes(event_a.clone())]);
    let mut framer = EventFramer::new();
    let err = read_body(&mut body, Some(&token), config, &mut |bytes| {
        framer.feed(bytes)
    })
    .expect_err("a pre-cancelled token aborts before the first read");
    assert_eq!(err.code(), &LlmFailureCode::Aborted);
    assert_eq!(framer.events().len(), 0);
    assert_eq!(framer.pending_bytes(), 0);

    // (5) 心跳（注释字节）刷新空闲预算：预算 3 片、两片一次心跳，事件照样读完。
    let config = slice_config(10, 30);
    let mut body = ScriptedBody::new(vec![
        ScriptedStep::Bytes(heartbeat.clone()),
        ScriptedStep::Slice,
        ScriptedStep::Slice,
        ScriptedStep::Bytes(heartbeat.clone()),
        ScriptedStep::Slice,
        ScriptedStep::Slice,
        ScriptedStep::Bytes(event_a.clone()),
        ScriptedStep::Slice,
        ScriptedStep::Slice,
        ScriptedStep::Bytes(event_b.clone()),
    ]);
    let mut framer = EventFramer::new();
    read_body(&mut body, None, config, &mut |bytes| framer.feed(bytes))
        .expect("heartbeats refresh the idle budget");
    let data_events: Vec<String> = framer
        .events()
        .into_iter()
        .filter(|event| !event.starts_with(':'))
        .collect();
    assert_eq!(
        data_events.len(),
        2,
        "both data events arrive after the heartbeats refreshed the budget"
    );
    assert_eq!(data_events[0], "event: a\ndata: one");
    assert_eq!(data_events[1], "event: b\ndata: two");

    // (6) 读失败（不是时间片到期）⇒ TRANSPORT；不拿时间片 / 空闲来糊。
    let config = slice_config(10, 10_000);
    let mut body = ScriptedBody::new(vec![ScriptedStep::ReadError {
        kind: io::ErrorKind::ConnectionReset,
        message: "connection reset by peer".to_string(),
    }]);
    let mut framer = EventFramer::new();
    let err = read_body(&mut body, None, config, &mut |bytes| framer.feed(bytes))
        .expect_err("a read failure is TRANSPORT");
    assert_eq!(err.code(), &LlmFailureCode::Transport);
    assert!(
        err.message().contains("transport read failed"),
        "the read failure keeps its reason: {:?}",
        err.message()
    );

    // (7) 端口契约：同一组断言在脚本化实现上跑一遍（真实现见 dsh-transport-ureq 的 loopback 用例）。
    let transport = ScriptedTransport::new(vec![
        ScriptedReply::with_steps(
            200,
            vec![
                ScriptedStep::Bytes(b"event: a\ndata: 1\n\n".to_vec()),
                ScriptedStep::Slice,
                ScriptedStep::Bytes(b"event: b\ndata: 2\n\n".to_vec()),
            ],
        ),
        ScriptedReply::response(429, b"{\"error\":\"rate limited\"}")
            .with_header("retry-after", "1"),
        ScriptedReply::failure(TransportErrorKind::Connect, "scripted connect refused"),
    ]);
    let stream_request = TransportRequest::new("https://transport.invalid/v1/messages", "{}");
    let status_request = TransportRequest::new("https://transport.invalid/v1/messages", "{}");
    let unreachable_request = TransportRequest::new("https://transport.invalid/v1/messages", "{}");
    assert_transport_port_contract(
        &transport,
        &stream_request,
        b"event: a\ndata: 1\n\nevent: b\ndata: 2\n\n",
        1,
        &status_request,
        429,
        &unreachable_request,
    );
    assert_eq!(
        transport.call_count(),
        3,
        "the contract posts exactly three requests"
    );

    // (8) 传输失败按种类归一成失败码（post_checked 的出口）：取消 / 空闲 / 其余三类。
    let cases = [
        (TransportErrorKind::Cancelled, LlmFailureCode::Aborted, None),
        (
            TransportErrorKind::IdleTimeout,
            LlmFailureCode::Timeout,
            Some("MESSAGES_IDLE"),
        ),
        (TransportErrorKind::Connect, LlmFailureCode::Transport, None),
        (TransportErrorKind::Read, LlmFailureCode::Transport, None),
        (TransportErrorKind::Tls, LlmFailureCode::Transport, None),
    ];
    for (kind, expected_code, fragment) in cases {
        let transport = ScriptedTransport::new(vec![ScriptedReply::failure(
            kind,
            "scripted transport failure",
        )]);
        let request = TransportRequest::new("https://transport.invalid/v1/messages", "{}");
        let err =
            post_checked(&transport, &request).expect_err("a transport failure is an LlmError");
        assert_eq!(
            err.code(),
            &expected_code,
            "transport error {kind:?} maps to the failure code"
        );
        if let Some(fragment) = fragment {
            assert!(
                err.message().contains(fragment),
                "the {kind:?} message names {fragment}: {:?}",
                err.message()
            );
        }
        assert!(
            err.cause()
                .is_some_and(|cause| cause.contains("scripted transport failure")),
            "the transport error string goes into the cause: {:?}",
            err.cause()
        );
        assert_eq!(transport.call_count(), 1);
    }

    // (9) 等响应头阶段被取消：post_checked 在入口先查一次取消 ⇒ 直接 ABORTED（request aborted），
    // **传输零调用**（不把已取消的请求真发到网络上）；传输层的片界取消检查（回 Cancelled 类）仍守端口
    // 契约 —— 直调 ScriptedTransport::post 也回 Cancelled，真实现的同一个路径见 dsh-transport-ureq 的
    // loopback_header_wait_cancel（约一个时间片内回 Cancelled）。
    let cancelled = CancelToken::new();
    cancelled.cancel(CancelReason::Caller);
    let transport = ScriptedTransport::new(vec![ScriptedReply::response(200, b"unused")]);
    let request = TransportRequest::new("https://transport.invalid/v1/messages", "{}")
        .with_cancel(cancelled.clone());
    let err = post_checked(&transport, &request)
        .expect_err("a pre-cancelled token aborts before any transport call");
    assert_eq!(err.code(), &LlmFailureCode::Aborted);
    assert_eq!(err.message(), "request aborted");
    assert_eq!(
        transport.call_count(),
        0,
        "post_checked never calls the transport for a cancelled token (nothing goes on the wire)"
    );
    let err = transport
        .post(&request)
        .expect_err("the transport itself honours request.cancel (port contract item 1)");
    assert_eq!(err.kind(), TransportErrorKind::Cancelled);
    assert_eq!(transport.call_count(), 1);
    assert!(
        transport.requests()[0].cancel.is_some(),
        "the request carries the cancel token to the transport"
    );
}

/// P103-B38（配置守卫）：读循环的时间配置与传输的请求是同一对旋钮（`from_request`）；零片长早拒
/// （`read_body` 与 `post_checked` 都回 `INVALID_CONFIG`，后者一次传输都不调）—— 片长是空闲预算的
/// 累进步长，为零会让预算永不前进（曾经会死循环）。
#[test]
fn p103_b38_read_loop_config() {
    let request = TransportRequest::new("https://transport.invalid/v1/messages", "{}")
        .with_read_slice(Duration::from_millis(25))
        .with_idle_timeout(Duration::from_millis(250));
    let config = ReadLoopConfig::from_request(&request);
    assert_eq!(config.read_slice, Duration::from_millis(25));
    assert_eq!(config.idle_timeout, Duration::from_millis(250));
    assert_eq!(config.read_slice, request.read_slice);
    assert_eq!(config.idle_timeout, request.idle_timeout);

    // 零片长：读循环早拒（INVALID_CONFIG），一个事件都不交。
    let zero = ReadLoopConfig {
        read_slice: Duration::ZERO,
        idle_timeout: Duration::from_secs(5),
    };
    let mut body = ScriptedBody::new(vec![ScriptedStep::Bytes(b"event: a\ndata: 1\n\n".to_vec())]);
    let mut framer = EventFramer::new();
    let err = read_body(&mut body, None, zero, &mut |bytes| framer.feed(bytes))
        .expect_err("a zero read slice is a config error, not an endless loop");
    assert_eq!(err.code(), &LlmFailureCode::InvalidConfig);
    assert_eq!(framer.events().len(), 0);

    // 零片长：post_checked 在调传输之前就拒（传输零调用），零预算（idle_timeout == 0）不拒但会立刻
    // 用尽预算（读循环第一片就 TIMEOUT）—— 它不是死循环，不需要配置守卫。
    let transport = ScriptedTransport::new(Vec::new());
    let request = TransportRequest::new("https://transport.invalid/v1/messages", "{}")
        .with_read_slice(Duration::ZERO);
    let err = post_checked(&transport, &request)
        .expect_err("a zero read slice is refused before the transport");
    assert_eq!(err.code(), &LlmFailureCode::InvalidConfig);
    assert!(
        err.message().contains("read_slice"),
        "the refusal names read_slice: {:?}",
        err.message()
    );
    assert_eq!(
        transport.call_count(),
        0,
        "the transport is never called for a zero read slice"
    );
}

/// P103-B39：端点安全 —— 缺省 `http://` 拒（`INVALID_CONFIG` 且传输零调用），显式放行才发；凭据头
/// 不进 `Debug`（`{:?}` 与断言失败输出都不带 `x-api-key` / `authorization` / `cookie` 的值）。
#[test]
fn p103_b39_secure_endpoint() {
    // 缺省 http:// ⇒ INVALID_CONFIG 且传输零调用。
    let transport = ScriptedTransport::new(Vec::new());
    let request = TransportRequest::new("http://127.0.0.1:8080/v1/messages", "{}");
    let err = post_checked(&transport, &request).expect_err("plaintext is refused by default");
    assert_eq!(err.code(), &LlmFailureCode::InvalidConfig);
    assert!(
        err.message().contains("allow_insecure_http"),
        "the refusal names the switch: {:?}",
        err.message()
    );
    assert_eq!(
        transport.call_count(),
        0,
        "the transport is never called when plaintext is refused"
    );

    // 显式放行后同 URL 能发（回环用例用它）。
    let transport = ScriptedTransport::new(vec![ScriptedReply::response(200, b"ok")]);
    let request = TransportRequest::new("http://127.0.0.1:8080/v1/messages", "{}")
        .with_allow_insecure_http(true);
    let response = post_checked(&transport, &request).expect("explicit allow sends over plaintext");
    assert_eq!(response.status, 200);
    assert_eq!(transport.call_count(), 1);
    assert!(
        transport.requests()[0].allow_insecure_http,
        "the request carries the explicit allow to the transport"
    );

    // https:// 缺省放行。
    let transport = ScriptedTransport::new(vec![ScriptedReply::response(200, b"ok")]);
    let request = TransportRequest::new("https://api.invalid/v1/messages", "{}");
    assert!(!request.allow_insecure_http, "https needs no allow switch");
    let response = post_checked(&transport, &request).expect("https is allowed by default");
    assert_eq!(response.status, 200);
    assert_eq!(transport.call_count(), 1);

    // 不认识的协议 / 没有协议 ⇒ INVALID_CONFIG 且零调用。
    for url in [
        "ftp://127.0.0.1/v1/messages",
        "127.0.0.1:8080/v1/messages",
        "://missing-scheme",
    ] {
        let transport = ScriptedTransport::new(Vec::new());
        let request = TransportRequest::new(url, "{}");
        let err =
            post_checked(&transport, &request).expect_err("an unknown scheme is a config error");
        assert_eq!(err.code(), &LlmFailureCode::InvalidConfig, "url {url}");
        assert_eq!(transport.call_count(), 0, "url {url}");
    }

    // 协议大小写不敏感：HTTP:// 同样是明文（缺省拒、不调传输）。
    let transport = ScriptedTransport::new(Vec::new());
    let request = TransportRequest::new("HTTP://127.0.0.1:8080/v1/messages", "{}");
    let err = post_checked(&transport, &request).expect_err("uppercase HTTP is still plaintext");
    assert_eq!(err.code(), &LlmFailureCode::InvalidConfig);
    assert_eq!(transport.call_count(), 0);

    // 凭据不露：含 x-api-key / authorization / cookie 的请求，`{:?}` 不带头值（断言失败输出也安全）；
    // 头名与非凭据头值照常可见。
    let request = TransportRequest::new("https://api.invalid/v1/messages", "{}")
        .with_header("content-type", "application/json")
        .with_header("x-api-key", "sk-xxx-secret")
        .with_header("authorization", "Bearer sk-yyy-secret")
        .with_header("cookie", "session=sk-zzz-secret");
    let rendered = format!("{request:?}");
    assert!(
        !rendered.contains("sk-xxx-secret"),
        "the x-api-key value must not appear in Debug: {rendered}"
    );
    assert!(
        !rendered.contains("sk-yyy-secret"),
        "the authorization value must not appear in Debug: {rendered}"
    );
    assert!(
        !rendered.contains("sk-zzz-secret"),
        "the cookie value must not appear in Debug: {rendered}"
    );
    assert!(
        rendered.contains("<redacted>"),
        "sensitive header values are redacted: {rendered}"
    );
    assert!(
        rendered.contains("x-api-key"),
        "the header name stays visible: {rendered}"
    );
    assert!(
        rendered.contains("application/json"),
        "non-sensitive header values stay visible: {rendered}"
    );
}
