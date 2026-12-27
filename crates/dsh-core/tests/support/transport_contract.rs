//! `Transport` 端口契约断言（P1-03 方案 §4.6 的 LSP 那条 / §5.6）：同一组断言在脚本化实现与真实现上
//! 各跑一遍（`dsh-core` 侧对 `ScriptedTransport` 跑，`dsh-transport-ureq` 侧对真 `ureq` 实现跑）。
//!
//! 只依赖 `dsh_core::llm::transport` 与标准库，所以 `crates/dsh-transport-ureq/tests/` 能用
//! `#[path]` 引入同一份（不重复造，也不引 socket）。

use std::io::{ErrorKind, Read};

use dsh_core::llm::transport::{Transport, TransportErrorKind, TransportRequest};

/// 跑同一组端口契约断言（方案 §5.6 的四条）：
///
/// 1. `stream_request`：正文中途至少碰一次时间片（读回 `WouldBlock` / `TimedOut`，不许是别的 io 错），
///    之后连接仍可继续读、正文完整，末尾是 `Ok(0)`；
/// 2. `status_request`：非 2xx 状态是 `Ok(TransportResponse)`、`status` 原样（不是 `Err`）；
/// 3. `unreachable_request`：建连失败是 `TransportError` 且 `kind` 是 `Connect`。
///
/// 端口契约第 1 条（等响应头受 `idle_timeout` 约束、不受单个时间片约束）不在这个共享函数里：它需要
/// 「服务端慢回头」的能力，脚本化实现没有等头（按构造即成立），真实现由
/// `crates/dsh-transport-ureq/tests/loopback.rs` 的 `loopback_slow_response_headers` 与
/// `loopback_header_wait_idle_timeout_measured` 断言。
///
/// 参数：
/// - `transport`：被测实现；
/// - `stream_request` + `expected_body` + `min_slices`：一条会中途停顿超过一个时间片的请求、它完整的
///   正文、以及预期至少能看到的片界次数；
/// - `status_request` + `expected_status`：一条会回非 2xx 的请求与那个状态码；
/// - `unreachable_request`：一条必然建连失败的请求（端口没人听）。
pub fn assert_transport_port_contract(
    transport: &dyn Transport,
    stream_request: &TransportRequest,
    expected_body: &[u8],
    min_slices: usize,
    status_request: &TransportRequest,
    expected_status: u16,
    unreachable_request: &TransportRequest,
) {
    let mut response = transport
        .post(stream_request)
        .expect("port contract: a successful response must be Ok(TransportResponse)");
    assert_eq!(
        response.status, 200,
        "port contract: status is returned verbatim"
    );
    let mut collected = Vec::new();
    let mut slices = 0usize;
    let mut buffer = [0u8; 1024];
    loop {
        match response.body.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => collected.extend_from_slice(&buffer[..n]),
            Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                slices += 1;
            }
            Err(err) => panic!(
                "port contract: a read time slice must surface as WouldBlock/TimedOut, got {:?}: {err}",
                err.kind()
            ),
        }
    }
    assert_eq!(
        collected, expected_body,
        "port contract: a time slice must not lose bytes (the stream stays readable after it)"
    );
    assert!(
        slices >= min_slices,
        "port contract: expected at least {min_slices} time slice(s), saw {slices}"
    );

    let status_response = transport
        .post(status_request)
        .expect("port contract: a non-2xx status is Ok(TransportResponse) with status, not Err");
    assert_eq!(
        status_response.status, expected_status,
        "port contract: non-2xx status is returned verbatim"
    );

    let error = transport
        .post(unreachable_request)
        .expect_err("port contract: an unreachable endpoint must fail");
    assert_eq!(
        error.kind(),
        TransportErrorKind::Connect,
        "port contract: failures carry a kind (an unreachable endpoint is Connect)"
    );
}
