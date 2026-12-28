//! P1-03 / T3 真 ureq 打本机服务的回环用例（`std::net` 只许出现在这里；门禁第 6 条）：
//!
//! **只跑明文 `http://` 回环**（`allow_insecure_http = true` ⇒ `https_only(false)` 的 agent）：本 crate 只认
//! `webpki-roots`（D22 的拍板），本卡也不加证书资产 / 自签 CA 覆盖口，所以自签 TLS 回环跑不通 ——
//! **rustls 流侧未测**：下面所有时间片 / 空闲 / 取消 / 慢响应头实测都是**明文回环**上的数字。
//!
//! - 同一组端口契约断言（与 dsh-core 的脚本化实现共用一份 `support/transport_contract.rs`）；
//! - 请求头 / 请求体原样发出、`redirects(0)`、缺省 `https_only`；
//! - `chunked` 与 `content-length` 两种响应体写法的分帧；
//! - 响应头慢过一个时间片（但没超空闲预算）⇒ 继续等、整条响应完整读完；等头超空闲预算 ⇒ `TIMEOUT`；
//! - U-P1-03-02 **明文回环**实测：时间片读超时之后连接能否继续读（1.5 s 停顿 > 一个时间片）；
//! - 空闲超时与取消响应延迟上界（可配的小值实测，不真等 300 s）。

// 读循环的 `Result<(), LlmError>` 形状由方案 §5.3 钉死（`LlmError` 不包 `Box` 改形）；例外就近关在本测试 crate（与 `dsh_core::llm` 同一口径）。
#![allow(clippy::result_large_err)]

#[path = "../../dsh-core/tests/support/loopback.rs"]
mod loopback;
#[path = "../../dsh-core/tests/support/transport_contract.rs"]
mod transport_contract;

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsh_core::cancel::{CancelReason, CancelToken};
use dsh_core::llm::transport::{
    post_checked, read_body, ReadLoopConfig, Transport, TransportErrorKind, TransportRequest,
};
use dsh_core::llm::{LlmError, LlmFailureCode};
use dsh_transport_ureq::UreqTransport;

use loopback::{
    parse_loopback_request, LoopbackChunk, LoopbackRequest, LoopbackResponse, LoopbackServer,
};
use transport_contract::assert_transport_port_contract;

/// 回环服务的 socket 层：`std::net::TcpListener` 起在本机随机端口，按 `LoopbackServer` 的脚本逐条服务
/// （读一条请求 → 记下来 → 写头 → 逐段写 chunk（段前按 delay 停）→ 写收尾 → 关连接）。
struct LoopbackHarness {
    addr: SocketAddr,
    captured: Arc<Mutex<Vec<LoopbackRequest>>>,
}

impl LoopbackHarness {
    fn start(server: LoopbackServer) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback listener");
        let addr = listener.local_addr().expect("loopback local addr");
        let captured = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&captured);
        let script = server.into_responses();
        thread::spawn(move || {
            for response in script {
                let Ok((mut stream, _peer)) = listener.accept() else {
                    break;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                if let Some(request) = read_loopback_request(&mut stream) {
                    sink.lock().expect("capture lock").push(request);
                }
                if !response.head_delay.is_zero() {
                    thread::sleep(response.head_delay);
                }
                let _ = stream.write_all(&response.head_bytes());
                let _ = stream.flush();
                for index in 0..response.chunks.len() {
                    let delay = response.chunks[index].delay;
                    if !delay.is_zero() {
                        thread::sleep(delay);
                    }
                    let wire = response.chunk_wire(index);
                    if !wire.is_empty() {
                        let _ = stream.write_all(&wire);
                        let _ = stream.flush();
                    }
                }
                let tail = response.tail_bytes();
                if !tail.is_empty() {
                    let _ = stream.write_all(&tail);
                    let _ = stream.flush();
                }
                let _ = stream.shutdown(Shutdown::Write);
            }
        });
        LoopbackHarness { addr, captured }
    }

    /// 本回环只产 `http://`（明文）：没有 TLS 终止（crate 只认 `webpki-roots`、本卡不加证书资产），
    /// 所以这里的时间实测都是明文回环上的数字，**rustls 流侧未测**。
    fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    fn captured(&self) -> Vec<LoopbackRequest> {
        self.captured.lock().expect("capture lock").clone()
    }
}

fn read_loopback_request(stream: &mut TcpStream) -> Option<LoopbackRequest> {
    let mut raw = Vec::new();
    let mut buffer = [0u8; 512];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => return parse_loopback_request(&raw),
            Ok(n) => {
                raw.extend_from_slice(&buffer[..n]);
                if let Some(request) = parse_loopback_request(&raw) {
                    return Some(request);
                }
            }
            Err(_) => return parse_loopback_request(&raw),
        }
    }
}

/// 一个刚释放掉的本机端口（用来造「必然建连失败」的请求）。
fn closed_port_addr() -> SocketAddr {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind probe listener");
    let addr = listener.local_addr().expect("probe addr");
    drop(listener);
    addr
}

fn count_events(bytes: &[u8]) -> usize {
    bytes.windows(2).filter(|window| *window == b"\n\n").count()
}

/// 用端口读循环把正文读到 EOF / 超时 / 取消，返回（结果、收到的全部字节、按空行数出的事件数）。
fn read_to_events(
    body: &mut dyn Read,
    cancel: Option<&CancelToken>,
    config: ReadLoopConfig,
) -> (Result<(), LlmError>, Vec<u8>, usize) {
    let mut collected = Vec::new();
    let mut events = 0usize;
    let result = read_body(body, cancel, config, &mut |bytes| {
        collected.extend_from_slice(bytes);
        events = count_events(&collected);
        Ok(())
    });
    (result, collected, events)
}

/// 端口契约（真 ureq）：与 `dsh-core` 的 `p103_b38_transport_read_loop` 跑同一份断言文件。
/// 正文是 `chunked` 分帧、两条事件之间停 1.5 s（> 一个 250 ms 的时间片）。
#[test]
fn loopback_port_contract() {
    let event_a = b"event: a\ndata: 1\n\n".to_vec();
    let event_b = b"event: b\ndata: 2\n\n".to_vec();
    let expected_body = [event_a.clone(), event_b.clone()].concat();
    let server = LoopbackServer::new()
        .with_response(
            LoopbackResponse::chunked(
                200,
                vec![
                    LoopbackChunk::now(event_a.clone()),
                    LoopbackChunk::after(Duration::from_millis(1_500), event_b.clone()),
                ],
            )
            .with_header("content-type", "text/event-stream"),
        )
        .with_response(LoopbackResponse::with_body(
            429,
            b"{\"error\":\"rate limited\"}",
        ));
    let harness = LoopbackHarness::start(server);
    let transport = UreqTransport::new();
    let slice = Duration::from_millis(250);
    let stream_request = TransportRequest::new(harness.url("/v1/messages"), "{}")
        .with_allow_insecure_http(true)
        .with_read_slice(slice);
    let status_request = TransportRequest::new(harness.url("/v1/messages"), "{}")
        .with_allow_insecure_http(true)
        .with_read_slice(slice);
    let unreachable_request =
        TransportRequest::new(format!("http://{}/v1/messages", closed_port_addr()), "{}")
            .with_allow_insecure_http(true)
            .with_read_slice(slice);
    assert_transport_port_contract(
        &transport,
        &stream_request,
        &expected_body,
        1,
        &status_request,
        429,
        &unreachable_request,
    );
}

/// 请求头（`content-type` / `accept` / `x-api-key` 这类）与请求体原样发出、方法 POST、路径原样；
/// 响应头回读。
#[test]
fn loopback_request_headers_and_body() {
    let server = LoopbackServer::new().with_response(
        LoopbackResponse::with_body(200, b"{\"ok\":true}")
            .with_header("content-type", "application/json"),
    );
    let harness = LoopbackHarness::start(server);
    let transport = UreqTransport::new();
    let body = "{\"model\":\"m\",\"stream\":true}";
    let request = TransportRequest::new(harness.url("/v1/messages"), body)
        .with_allow_insecure_http(true)
        .with_header("content-type", "application/json")
        .with_header("accept", "text/event-stream")
        .with_header("x-api-key", "test-key-123")
        .with_header("anthropic-version", "2023-06-01");
    let response = post_checked(&transport, &request).expect("loopback post succeeds");
    assert_eq!(response.status, 200);
    assert_eq!(response.header("content-type"), Some("application/json"));
    let captured = harness.captured();
    assert_eq!(captured.len(), 1);
    let seen = &captured[0];
    assert_eq!(seen.method, "POST");
    assert_eq!(seen.target, "/v1/messages");
    assert_eq!(seen.header("content-type"), Some("application/json"));
    assert_eq!(seen.header("accept"), Some("text/event-stream"));
    assert_eq!(seen.header("x-api-key"), Some("test-key-123"));
    assert_eq!(seen.header("anthropic-version"), Some("2023-06-01"));
    assert_eq!(seen.body, body.as_bytes().to_vec());
}

/// `redirects(0)`：`302` 原样作为状态返回（是 `Ok`），不跟随 `location`。
#[test]
fn loopback_redirects_are_not_followed() {
    let server = LoopbackServer::new()
        .with_response(LoopbackResponse::with_body(302, b"").with_header("location", "/elsewhere"))
        .with_response(LoopbackResponse::with_body(200, b"should not be reached"));
    let harness = LoopbackHarness::start(server);
    let transport = UreqTransport::new();
    let request =
        TransportRequest::new(harness.url("/v1/messages"), "{}").with_allow_insecure_http(true);
    let response =
        post_checked(&transport, &request).expect("a 3xx is an Ok response, not a failure");
    assert_eq!(response.status, 302);
    assert_eq!(response.header("location"), Some("/elsewhere"));
    assert_eq!(
        harness.captured().len(),
        1,
        "redirects(0) does not follow the location"
    );
}

/// `content-length` 分帧的响应体：按端口读循环读到 EOF，字节与事件数都对得上。
#[test]
fn loopback_content_length_framing() {
    let body = b"event: a\ndata: {\"n\":1}\n\nevent: b\ndata: {\"n\":2}\n\n".to_vec();
    let server =
        LoopbackServer::new().with_response(LoopbackResponse::with_body(200, body.clone()));
    let harness = LoopbackHarness::start(server);
    let transport = UreqTransport::new();
    let request = TransportRequest::new(harness.url("/v1/messages"), "{}")
        .with_allow_insecure_http(true)
        .with_read_slice(Duration::from_millis(200))
        .with_idle_timeout(Duration::from_secs(5));
    let mut response = post_checked(&transport, &request).expect("loopback response");
    assert_eq!(
        response.header("content-length"),
        Some(body.len().to_string().as_str())
    );
    // 读循环的时间配置从请求取（同一对旋钮，不各配一次）。
    let (result, collected, events) = read_to_events(
        &mut *response.body,
        None,
        ReadLoopConfig::from_request(&request),
    );
    result.expect("a content-length body reads to EOF");
    assert_eq!(collected, body);
    assert_eq!(events, 2);
}

/// `chunked` 分帧的响应体：分块边界与事件边界无关（一段事件被切在两个 chunk 里），读循环拼回原样。
#[test]
fn loopback_chunked_framing() {
    let part_a = b"event: a\ndata: 1\n\nevent: ".to_vec();
    let part_b = b"b\ndata: 2\n\n".to_vec();
    let part_c = b"event: c\ndata: 3\n\n".to_vec();
    let expected = [part_a.clone(), part_b.clone(), part_c.clone()].concat();
    let server = LoopbackServer::new().with_response(
        LoopbackResponse::chunked(
            200,
            vec![
                LoopbackChunk::now(part_a),
                LoopbackChunk::now(part_b),
                LoopbackChunk::now(part_c),
            ],
        )
        .with_header("content-type", "text/event-stream"),
    );
    let harness = LoopbackHarness::start(server);
    let transport = UreqTransport::new();
    let request = TransportRequest::new(harness.url("/v1/messages"), "{}")
        .with_allow_insecure_http(true)
        .with_read_slice(Duration::from_millis(200))
        .with_idle_timeout(Duration::from_secs(5));
    let mut response = post_checked(&transport, &request).expect("loopback response");
    let (result, collected, events) = read_to_events(
        &mut *response.body,
        None,
        ReadLoopConfig::from_request(&request),
    );
    result.expect("a chunked body reads to EOF");
    assert_eq!(collected, expected);
    assert_eq!(events, 3, "the chunk boundaries do not disturb the events");
}

/// 响应头慢过**一个时间片**（300 ms > 50 ms 片）但没超空闲预算 ⇒ 继续等（不报错），整条响应仍完整读完。
///
/// 这条守的是「等响应头受空闲预算约束、不受单个时间片约束」：本实现在 socket 上不设读超时，等头在
/// 工作线程里阻塞、消费者在头通道上按 `idle_timeout` 等；若哪天有人把 `timeout_read` 加回 agent
/// （或把等头的上限写成一个时间片），这条会红。
#[test]
fn loopback_slow_response_headers() {
    let slice = Duration::from_millis(50);
    let head_delay = Duration::from_millis(300);
    let body = b"event: a\ndata: 1\n\n".to_vec();
    let server = LoopbackServer::new()
        .with_response(LoopbackResponse::with_body(200, body.clone()).with_head_delay(head_delay));
    let harness = LoopbackHarness::start(server);
    let transport = UreqTransport::new();
    let request = TransportRequest::new(harness.url("/v1/messages"), "{}")
        .with_allow_insecure_http(true)
        .with_read_slice(slice)
        .with_idle_timeout(Duration::from_secs(5));
    let started = Instant::now();
    let mut response = post_checked(&transport, &request)
        .expect("slow response headers within the idle budget must not fail");
    let headers_elapsed = started.elapsed();
    assert_eq!(response.status, 200);
    assert!(
        headers_elapsed >= head_delay,
        "the server really delayed the headers: {headers_elapsed:?}"
    );
    assert!(
        headers_elapsed > slice * 2,
        "the header wait spans more than one read slice: {headers_elapsed:?}"
    );
    let (result, collected, events) = read_to_events(
        &mut *response.body,
        None,
        ReadLoopConfig::from_request(&request),
    );
    result.expect("the body still reads to EOF after the slow headers");
    assert_eq!(collected, body);
    assert_eq!(events, 1);
    println!(
        "loopback_slow_response_headers measured: head delayed 300 ms with a 50 ms read slice -> headers after {headers_elapsed:?}, body complete"
    );
}

/// 等响应头超了空闲预算（150 ms）⇒ `TIMEOUT` + 消息含 `MESSAGES_IDLE`；不等服务端 600 ms 的迟响应，
/// 也不真等 300 s。实测耗时写进输出。
#[test]
fn loopback_header_wait_idle_timeout_measured() {
    let head_delay = Duration::from_millis(600);
    let idle_timeout = Duration::from_millis(150);
    let server = LoopbackServer::new()
        .with_response(LoopbackResponse::with_body(200, b"late").with_head_delay(head_delay));
    let harness = LoopbackHarness::start(server);
    let transport = UreqTransport::new();
    let request = TransportRequest::new(harness.url("/v1/messages"), "{}")
        .with_allow_insecure_http(true)
        .with_read_slice(Duration::from_millis(50))
        .with_idle_timeout(idle_timeout);
    let started = Instant::now();
    let err = post_checked(&transport, &request)
        .expect_err("response headers past the idle budget are a TIMEOUT");
    let elapsed = started.elapsed();
    assert_eq!(err.code(), &LlmFailureCode::Timeout);
    assert!(
        err.message().contains("MESSAGES_IDLE"),
        "the header-wait timeout names the watchdog: {:?}",
        err.message()
    );
    assert!(
        elapsed >= idle_timeout,
        "the idle budget is really spent: {elapsed:?}"
    );
    assert!(
        elapsed < head_delay,
        "the timeout fires before the server's late headers arrive: {elapsed:?}"
    );
    println!(
        "loopback_header_wait_idle_timeout measured: head delayed 600 ms / idle budget 150 ms -> TIMEOUT after {elapsed:?}"
    );
}

/// 等响应头阶段的取消：头延迟 2 s、片 50 ms、空闲预算 5 s。
///
/// - `post_checked` 的**入口检查**：已取消的令牌 ⇒ 直接 `ABORTED`（`request aborted`），**不调传输**、
///   一个网络请求都不发（耗时不到一个时间片；传输零调用由 dsh-core 的 `p103_b38_transport_read_loop`
///   的 (9) 用计数传输断言）；
/// - 传输层自己（`UreqTransport::post` 直调）：按 `read_slice` 分片等头，**第一片到点（片界）就查到
///   取消** ⇒ `TransportErrorKind::Cancelled`（不是 `IdleTimeout` / `Read`），实测耗时 ≈ 一个时间片
///   （见输出），远小于 2 s 头延迟；没有等头检查点的话这条会等满 2 s 再拿 200（同一条路径的未取消版本见
///   `loopback_slow_response_headers`）。
///
/// 模型说明：`CancelToken` 是 `Rc<RefCell<…>>`（单线程原语，不 Send），单线程用例没法在 `post` 阻塞期间
/// 从另一条线程翻它 —— 正文阶段的 `loopback_cancel_latency_measured` 同理（那边由包一层读器在片界触发）。
/// 这里把「取消在等头期间到达」建模成「进入等头时令牌已触发」，由等头循环的片界检查看到。
#[test]
fn loopback_header_wait_cancel() {
    let head_delay = Duration::from_millis(2_000);
    let slice = Duration::from_millis(50);
    let server = LoopbackServer::new()
        .with_response(LoopbackResponse::with_body(200, b"late").with_head_delay(head_delay))
        .with_response(LoopbackResponse::with_body(200, b"late").with_head_delay(head_delay));
    let harness = LoopbackHarness::start(server);
    let transport = UreqTransport::new();

    // post_checked 的入口检查：已取消 ⇒ ABORTED，不调传输（耗时 ~µs，不到一个时间片）。
    let token = CancelToken::new();
    token.cancel(CancelReason::Caller);
    let request = TransportRequest::new(harness.url("/v1/messages"), "{}")
        .with_allow_insecure_http(true)
        .with_read_slice(slice)
        .with_idle_timeout(Duration::from_secs(5))
        .with_cancel(token);
    let started = Instant::now();
    let err = post_checked(&transport, &request)
        .expect_err("a pre-cancelled token aborts before the transport is called");
    let entry_elapsed = started.elapsed();
    assert_eq!(err.code(), &LlmFailureCode::Aborted);
    assert_eq!(err.message(), "request aborted");
    assert!(
        entry_elapsed < slice,
        "post_checked returns before the first slice (no network round trip): {entry_elapsed:?}"
    );

    // 传输层自己的出口：Cancelled 类（不是 IdleTimeout / Read），在第一个片界被观察到（≈ 一个时间片）。
    let token = CancelToken::new();
    token.cancel(CancelReason::Caller);
    let request = TransportRequest::new(harness.url("/v1/messages"), "{}")
        .with_allow_insecure_http(true)
        .with_read_slice(slice)
        .with_idle_timeout(Duration::from_secs(5))
        .with_cancel(token);
    let started = Instant::now();
    let err = transport
        .post(&request)
        .expect_err("the transport reports Cancelled at the first slice boundary");
    let elapsed = started.elapsed();
    assert_eq!(err.kind(), TransportErrorKind::Cancelled);
    assert!(
        elapsed >= slice - Duration::from_millis(5),
        "the cancel is only checked at the first slice boundary: {elapsed:?}"
    );
    assert!(
        elapsed <= slice + Duration::from_millis(500),
        "the cancel is observed within one read slice: {elapsed:?}"
    );
    assert!(
        elapsed < head_delay / 4,
        "far below the 2 s header delay: {elapsed:?}"
    );
    println!(
        "loopback_header_wait_cancel measured: post_checked entry abort after {entry_elapsed:?}; direct post -> Cancelled after {elapsed:?} (head delayed 2 s, 50 ms slice)"
    );
}

/// U-P1-03-02 实测（方案 §6.7 的判法；**明文 `http://` 回环**，rustls 流侧未测 —— 只认
/// `webpki-roots`、本卡不加证书资产，自签 TLS 回环跑不通）：服务端在两条事件之间停 1.5 s（> 一个
/// 时间片），断言后续事件仍然完整、总事件数等于预期；并且真的观察到片界超时（正文在时间片到期后仍可
/// 继续读 —— 不丢字节、不永久坏）。
#[test]
fn loopback_slice_timeout_keeps_stream_alive() {
    let slice = Duration::from_millis(250);
    let stall = Duration::from_millis(1_500);
    let event_a = b"event: a\ndata: 1\n\n".to_vec();
    let event_b = b"event: b\ndata: 2\n\n".to_vec();
    let expected = [event_a.clone(), event_b.clone()].concat();
    let server = LoopbackServer::new().with_response(
        LoopbackResponse::chunked(
            200,
            vec![
                LoopbackChunk::now(event_a.clone()),
                LoopbackChunk::after(stall, event_b.clone()),
            ],
        )
        .with_header("content-type", "text/event-stream"),
    );
    let harness = LoopbackHarness::start(server);
    let transport = UreqTransport::new();
    let request = TransportRequest::new(harness.url("/v1/messages"), "{}")
        .with_allow_insecure_http(true)
        .with_read_slice(slice)
        .with_idle_timeout(Duration::from_secs(5));
    let started = Instant::now();
    let mut response = post_checked(&transport, &request).expect("loopback response");
    let mut slices = 0usize;
    let mut collected = Vec::new();
    let mut buffer = [0u8; 1024];
    loop {
        match response.body.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => collected.extend_from_slice(&buffer[..n]),
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                slices += 1;
            }
            Err(err) => panic!(
                "U-P1-03-02: the stream must stay readable after a time slice, got {:?}: {err}",
                err.kind()
            ),
        }
    }
    let elapsed = started.elapsed();
    assert_eq!(
        collected, expected,
        "both events arrive complete after the 1.5 s stall"
    );
    assert_eq!(
        count_events(&collected),
        2,
        "the total event count equals the scripted script"
    );
    assert!(
        slices >= 1,
        "the 1.5 s stall spans at least one 250 ms slice (saw {slices})"
    );
    assert!(elapsed >= stall, "the stall really happened: {elapsed:?}");
    println!(
        "U-P1-03-02 measured (plaintext loopback; the rustls stream side is NOT tested): 1.5 s stall with a 250 ms read slice -> {slices} slice timeouts, 2/2 events complete, elapsed {elapsed:?}"
    );
}

/// 空闲超时（可配的小值）：服务端停住不回，空闲预算到点 ⇒ `TIMEOUT`（消息点名 `MESSAGES_IDLE`），
/// 不等服务端那 2 s，更不真等 300 s；实测耗时写进输出。
#[test]
fn loopback_idle_timeout_measured() {
    let slice = Duration::from_millis(60);
    let idle_timeout = Duration::from_millis(180);
    let server = LoopbackServer::new().with_response(
        LoopbackResponse::chunked(
            200,
            vec![
                LoopbackChunk::now(b"event: a\ndata: 1\n\n".to_vec()),
                LoopbackChunk::after(
                    Duration::from_millis(2_000),
                    b"event: b\ndata: 2\n\n".to_vec(),
                ),
            ],
        )
        .with_header("content-type", "text/event-stream"),
    );
    let harness = LoopbackHarness::start(server);
    let transport = UreqTransport::new();
    let request = TransportRequest::new(harness.url("/v1/messages"), "{}")
        .with_allow_insecure_http(true)
        .with_read_slice(slice)
        .with_idle_timeout(idle_timeout);
    let mut response = post_checked(&transport, &request).expect("loopback response");
    let started = Instant::now();
    let (result, collected, events) = read_to_events(
        &mut *response.body,
        None,
        ReadLoopConfig::from_request(&request),
    );
    let elapsed = started.elapsed();
    let err = result.expect_err("the idle budget is reached while the server stalls");
    assert_eq!(err.code(), &LlmFailureCode::Timeout);
    assert!(
        err.message().contains("MESSAGES_IDLE"),
        "the idle timeout names the watchdog: {:?}",
        err.message()
    );
    assert_eq!(events, 1, "the event before the stall is delivered");
    assert_eq!(collected, b"event: a\ndata: 1\n\n".to_vec());
    assert!(
        elapsed >= idle_timeout,
        "the idle budget is really spent: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_millis(2_000),
        "the timeout fires before the server's stall ends (no 300 s wait): {elapsed:?}"
    );
    println!(
        "loopback_idle_timeout measured: slice 60 ms / idle budget 180 ms -> TIMEOUT after {elapsed:?}"
    );
}

/// 取消响应延迟上界 = 一个时间片（可配的小值实测）：取消在片内被触发，片界一到读循环就回 `ABORTED`。
#[test]
fn loopback_cancel_latency_measured() {
    let slice = Duration::from_millis(80);
    let server = LoopbackServer::new().with_response(
        LoopbackResponse::chunked(
            200,
            vec![
                LoopbackChunk::now(b"event: a\ndata: 1\n\n".to_vec()),
                LoopbackChunk::after(
                    Duration::from_millis(1_500),
                    b"event: b\ndata: 2\n\n".to_vec(),
                ),
            ],
        )
        .with_header("content-type", "text/event-stream"),
    );
    let harness = LoopbackHarness::start(server);
    let transport = UreqTransport::new();
    let request = TransportRequest::new(harness.url("/v1/messages"), "{}")
        .with_allow_insecure_http(true)
        .with_read_slice(slice)
        .with_idle_timeout(Duration::from_secs(10));
    let mut response = post_checked(&transport, &request).expect("loopback response");
    let token = CancelToken::new();
    let mut reader = CancelOnSlice {
        inner: &mut *response.body,
        token: token.clone(),
        triggered: false,
    };
    let started = Instant::now();
    let (result, _, _) = read_to_events(
        &mut reader,
        Some(&token),
        ReadLoopConfig::from_request(&request),
    );
    let elapsed = started.elapsed();
    let err = result.expect_err("the cancel is observed at the slice boundary");
    assert_eq!(err.code(), &LlmFailureCode::Aborted);
    assert_eq!(err.message(), "request aborted");
    assert!(reader.triggered, "the token was cancelled inside the slice");
    assert!(
        elapsed >= slice,
        "the read waits for one slice before the cancel is observed: {elapsed:?}"
    );
    assert!(
        elapsed <= slice + Duration::from_millis(500),
        "cancellation latency upper bound = one slice: {elapsed:?}"
    );
    println!("loopback_cancel_latency measured: slice 80 ms -> ABORTED after {elapsed:?}");
}

/// 把一个会返回时间片错误的读器包一层：片界一到就触发取消令牌（模型「取消在片内被触发」）。
struct CancelOnSlice<'a> {
    inner: &'a mut dyn Read,
    token: CancelToken,
    triggered: bool,
}

impl Read for CancelOnSlice<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self.inner.read(buf) {
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                if !self.triggered {
                    self.triggered = true;
                    self.token.cancel(CancelReason::Caller);
                }
                Err(err)
            }
            other => other,
        }
    }
}

/// 缺省 `https_only`：`post_checked` 先拒（`INVALID_CONFIG`，一个连接都不发）；传输层自己也是
/// `https_only(true)`（直接调 `post` 回 TLS 类错误，明文不上线）；显式放行后同 URL 能发。
#[test]
fn loopback_https_only_default() {
    let server = LoopbackServer::new().with_response(LoopbackResponse::with_body(200, b"ok"));
    let harness = LoopbackHarness::start(server);
    let transport = UreqTransport::new();

    let request = TransportRequest::new(harness.url("/v1/messages"), "{}");
    let err = post_checked(&transport, &request).expect_err("plaintext is refused by default");
    assert_eq!(err.code(), &LlmFailureCode::InvalidConfig);
    assert!(
        harness.captured().is_empty(),
        "no connection reaches the loopback server when plaintext is refused"
    );

    let err = transport
        .post(&request)
        .expect_err("the ureq agent is https_only by default");
    assert_eq!(
        err.kind(),
        TransportErrorKind::Tls,
        "the https_only refusal is a TLS-kind transport error"
    );
    assert!(
        harness.captured().is_empty(),
        "https_only keeps plaintext off the wire"
    );

    let request =
        TransportRequest::new(harness.url("/v1/messages"), "{}").with_allow_insecure_http(true);
    let response = post_checked(&transport, &request).expect("explicit allow sends over plaintext");
    assert_eq!(response.status, 200);
    assert_eq!(harness.captured().len(), 1);
}

// ---- P1-03 / T5 的回环端到端（只追加，T3 的用例一条不动） ----

use dsh_core::llm::assembler::{BlockAssembler, ModelSource};
use dsh_core::llm::{ChunkSink, ContentBlockType, FinishReason, GenerateRequest, LlmAdapter};
use dsh_core::llm::{RequestMessage, StreamChunk};
use dsh_core::llm_deepseek::{DeepSeekAdapter, DeepSeekOptions};
use dsh_core::llm_deepseek_api_key::{
    ApiKeyOptions, ApiKeySource, DeepSeekApiKeyProvider, API_KEY_HEADER, PROVIDER_ROUTE,
};
use dsh_core::values::{ContentBlock, MessageRole, TextBlock};
use std::rc::Rc;

/// 回环端到端用例的 chunk 收集器（真 `UreqTransport` 的 chunk 面）。
#[derive(Debug, Default)]
struct LoopbackSink {
    chunks: Vec<StreamChunk>,
}

impl ChunkSink for LoopbackSink {
    fn chunk(&mut self, chunk: StreamChunk) -> Result<(), LlmError> {
        self.chunks.push(chunk);
        Ok(())
    }
}

/// 注入的凭据来源（不碰进程环境：key 固定在内存里）。
struct LoopbackKeySource(&'static str);

impl ApiKeySource for LoopbackKeySource {
    fn read(&self, _name: &str) -> Option<String> {
        Some(self.0.to_string())
    }
}

/// P1-03 / T5 的回环端到端（离线、只碰 127.0.0.1）：`DeepSeekApiKeyProvider` + `DeepSeekAdapter` +
/// 真 `UreqTransport` 打本机回环服务（`http://` 明文、`allow_insecure_http = true`）：
/// 请求带 `x-api-key` → 真 SSE（`chunked`，段界落在一个事件中间）→ 翻译出 chunk →
/// `BlockAssembler` 装配出消息；响应事件完整、usage / finish / 块逐项对得上。
#[test]
fn loopback_deepseek_api_key_end_to_end() {
    const KEY: &str = "sk-loopback-t5-api-key";
    const MODEL: &str = "deepseek-flash";

    // 一条完整成功流的 SSE 脚本（message_start → text 块 → message_delta → message_stop）。
    let sse = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"model\":\"deepseek-flash\",\"usage\":{\"input_tokens\":12,\"output_tokens\":1}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello 世界\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":5}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );
    // 分两段发：段界落在一个事件中间，真 ureq 的 chunked 分帧要把状态接起来（事件仍完整）。
    let cut = sse
        .find("event: content_block_stop")
        .expect("the cut point exists");
    let head_part = sse[..cut].to_string();
    let tail_part = sse[cut..].to_string();
    let server = LoopbackServer::new().with_response(
        LoopbackResponse::chunked(
            200,
            vec![LoopbackChunk::now(head_part), LoopbackChunk::now(tail_part)],
        )
        .with_header("content-type", "text/event-stream")
        .with_header("x-ds-request-id", "req-loopback-1"),
    );
    let harness = LoopbackHarness::start(server);

    // 装配：api-key provider（注入的来源）+ 适配器 + 真 ureq 传输；连接指向本机回环（显式放行明文）。
    let transport: Rc<dyn Transport> = Rc::new(UreqTransport::new());
    let options = ApiKeyOptions::new(transport)
        .with_api_key_env("DSH_P103_T5_LOOPBACK_KEY")
        .with_connection(
            DeepSeekOptions::default()
                .with_base_url(harness.url(""))
                .with_allow_insecure_http(true),
        );
    let provider = DeepSeekApiKeyProvider::with_source(
        options,
        Rc::new(LoopbackKeySource(KEY)) as Rc<dyn ApiKeySource>,
    )
    .expect("the loopback connection resolves");
    let adapter = DeepSeekAdapter::new(
        Rc::new(UreqTransport::new()) as Rc<dyn Transport>,
        Rc::new(provider),
    );

    let mut request = GenerateRequest::new(PROVIDER_ROUTE, MODEL);
    request.messages = vec![RequestMessage::UserInput {
        content: vec![ContentBlock::Text(TextBlock {
            text: "hi".to_string(),
            extra: Default::default(),
        })],
    }];
    let mut sink = LoopbackSink::default();
    adapter
        .stream(&request, &mut sink)
        .expect("the loopback stream completes");

    // 请求面：真请求打到本机回环服务，路径与头对得上（凭据只在头里）。
    let captured = harness.captured();
    assert_eq!(
        captured.len(),
        1,
        "exactly one request reached the loopback server"
    );
    let seen = &captured[0];
    assert_eq!(seen.method, "POST");
    assert_eq!(seen.target, "/v1/messages");
    assert_eq!(
        seen.header(API_KEY_HEADER),
        Some(KEY),
        "the request carries x-api-key"
    );
    assert_eq!(seen.header("content-type"), Some("application/json"));
    assert_eq!(seen.header("accept"), Some("text/event-stream"));
    assert_eq!(seen.header("anthropic-version"), Some("2023-06-01"));
    assert!(
        seen.header("user-agent")
            .is_some_and(|agent| agent.starts_with("dsh-rs/")),
        "the fixed user agent goes out: {:?}",
        seen.header("user-agent")
    );
    let body = String::from_utf8(seen.body.clone()).expect("the request body is utf-8 json");
    assert!(body.contains("\"model\":\"deepseek-flash\""), "{body}");
    assert!(body.contains("\"stream\":true"), "{body}");
    assert!(
        body.contains("\"text\":\"hi\""),
        "the user input is serialized: {body}"
    );

    // 响应事件完整：一条 text 流翻译出 block-start / text-delta / block-end / usage / finish。
    assert_eq!(
        sink.chunks.len(),
        5,
        "block-start / text-delta / block-end / usage / finish, got: {:?}",
        sink.chunks
    );
    assert!(matches!(
        &sink.chunks[0],
        StreamChunk::BlockStart {
            index: 0,
            block_type: ContentBlockType::Text,
        }
    ));
    match &sink.chunks[1] {
        StreamChunk::TextDelta { index, text } => {
            assert_eq!(*index, 0);
            assert_eq!(text, "Hello 世界");
        }
        other => panic!("expected a text-delta, got {other:?}"),
    }
    match &sink.chunks[2] {
        StreamChunk::BlockEnd { index, block } => {
            assert_eq!(*index, 0);
            assert_eq!(
                block,
                &ContentBlock::Text(TextBlock {
                    text: "Hello 世界".to_string(),
                    extra: Default::default(),
                })
            );
        }
        other => panic!("expected a block-end, got {other:?}"),
    }
    let usage = match &sink.chunks[3] {
        StreamChunk::Usage { usage } => usage.clone(),
        other => panic!("expected a usage chunk before the finish, got {other:?}"),
    };
    assert_eq!(usage.input_tokens, 12);
    assert_eq!(
        usage.output_tokens, 5,
        "message_delta overwrites the output count"
    );
    assert_eq!(
        usage.total_tokens,
        Some(17),
        "message_stop derives the total from the buckets (12 + 5)"
    );
    match &sink.chunks[4] {
        StreamChunk::Finish {
            reason,
            replay_state,
            request_id,
            trace_id,
        } => {
            assert_eq!(reason, &FinishReason::Stop);
            assert!(
                replay_state.is_some(),
                "a successful finish carries a replay envelope"
            );
            assert_eq!(
                request_id.as_deref(),
                Some("req-loopback-1"),
                "the response identity reaches the finish chunk"
            );
            assert!(
                trace_id.is_none(),
                "no trace id was given, so none is invented"
            );
        }
        other => panic!("expected the terminal finish, got {other:?}"),
    }
    assert_eq!(
        sink.chunks.iter().filter(|chunk| chunk.is_finish()).count(),
        1,
        "finish is emitted exactly once"
    );
    let usage_at = sink
        .chunks
        .iter()
        .position(|chunk| matches!(chunk, StreamChunk::Usage { .. }))
        .expect("a usage chunk");
    let finish_at = sink
        .chunks
        .iter()
        .position(StreamChunk::is_finish)
        .expect("a finish chunk");
    assert!(usage_at < finish_at, "usage precedes finish");

    // 装配：chunk 流 → 块 / usage / finish / assistant 消息。
    let mut assembler = BlockAssembler::new();
    for chunk in &sink.chunks {
        assembler.push(chunk.clone());
    }
    let blocks = assembler.blocks().expect("the text block assembles");
    assert_eq!(
        blocks,
        vec![ContentBlock::Text(TextBlock {
            text: "Hello 世界".to_string(),
            extra: Default::default(),
        })]
    );
    assert_eq!(assembler.finish(), FinishReason::Stop);
    let assembled_usage = assembler
        .usage()
        .expect("the usage chunk reached the assembler");
    assert_eq!(assembled_usage.input_tokens, 12);
    assert_eq!(assembled_usage.output_tokens, 5);
    assert_eq!(assembled_usage.total_tokens, Some(17));
    assert!(
        assembler
            .replay_state()
            .expect("replay state builds")
            .is_some(),
        "the text block's replay envelope survives assembly"
    );
    let message = assembler
        .message(ModelSource::new(PROVIDER_ROUTE, MODEL))
        .expect("the assembler builds the assistant message");
    assert_eq!(message.role, MessageRole::Assistant);
    assert_eq!(message.content, blocks);
    assert_eq!(message.source.kind(), "model");
    assert_eq!(message.source.provider(), Some(PROVIDER_ROUTE));
    assert_eq!(message.source.model(), Some(MODEL));
}
