//! P1-02 / T2 的落盘字节辅助：header 行 + 事件行的行字节（用例只造字节，不走 store）。

use dsh_core::session::{
    build_session_header, SessionEvent, SessionHeader, SessionHeaderMeta, SessionId, UnixMillis,
};
use dsh_core::session_persistence_jsonl::row;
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
    let mut out = String::new();
    for (index, value) in events.iter().enumerate() {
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
