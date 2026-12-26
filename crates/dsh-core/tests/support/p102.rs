//! P1-02 / T2 的落盘字节辅助：header 行 + 事件行的行字节（用例只造字节，不走 store）。

use dsh_core::session::{
    build_session_header, SessionEvent, SessionHeader, SessionHeaderMeta, SessionId, UnixMillis,
};
use dsh_core::session_persistence_jsonl::row;
use dsh_core::session_persistence_jsonl::zstd::compress_frame;
use serde_json::Value;

use super::TIME;

/// 固定 `createdAt` 的会话头（`cwd` / `isSeeded` 由用例给）。
pub fn fixed_header(id: &str, cwd: Option<&str>, seeded: bool) -> SessionHeader {
    build_session_header(
        &SessionId::new(id).expect("session id"),
        &SessionHeaderMeta {
            cwd: cwd.map(str::to_string),
            is_seeded: seeded,
            created_at: Some(UnixMillis::new(TIME)),
            ..SessionHeaderMeta::default()
        },
    )
    .expect("header")
}

/// header 行的一整行字节（含换行）。
pub fn header_line(header: &SessionHeader) -> String {
    row::encode_header_row_line(header).expect("header line")
}

/// 一串事件信封（`seq` 按数组下标连续）的行字节（各行含换行）。
pub fn event_lines(events: &[Value]) -> String {
    event_lines_from(events, 0)
}

/// 同 [`event_lines`]，但这一段事件的 `seq` 从 `start` 起（把一份日志切成几批写进几个帧时用）。
pub fn event_lines_from(events: &[Value], start: usize) -> String {
    let mut out = String::new();
    for (offset, value) in events.iter().enumerate() {
        let index = start + offset;
        let event = SessionEvent::from_json(value, index)
            .unwrap_or_else(|err| panic!("event {index} must be valid: {err}"));
        out.push_str(&row::encode_event_row_line(&event));
    }
    out
}

/// 一整份不压缩档日志：header 行 + 事件行。
pub fn log_bytes(header: &SessionHeader, events: &[Value]) -> Vec<u8> {
    let mut out = header_line(header).into_bytes();
    out.extend_from_slice(event_lines(events).as_bytes());
    out
}

/// 一个 zstd 帧：一批明文（一行 header 或若干事件行）压成的独立可解码帧（带内容校验和）。
pub fn zstd_frame(plaintext: &[u8]) -> Vec<u8> {
    compress_frame(plaintext).expect("a zstd frame encodes")
}

/// 一整份 zstd 档日志：header 帧 + 每批事件一个帧（写路径一次 append 一个帧的同形字节）。
pub fn zstd_log(header: &SessionHeader, batches: &[String]) -> Vec<u8> {
    let mut out = zstd_frame(header_line(header).as_bytes());
    for batch in batches {
        out.extend_from_slice(&zstd_frame(batch.as_bytes()));
    }
    out
}
