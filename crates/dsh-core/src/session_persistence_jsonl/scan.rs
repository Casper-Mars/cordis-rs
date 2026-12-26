//! 不压缩档的扫描（方案 §5.6 / §5.4）：物理合法前缀、撕裂尾、中段损坏、继承切点、`committed_bytes`。
//!
//! 基线：`session-persistence-jsonl/src/format.ts` 的 `scanLog` / `SessionLogScanner`
//! （header 行 + 逐完整行；末尾没有换行的残片 = 撕裂尾 → 丢弃；坏行之后若还有能解析的 `turn/end`
//! → 拒（中段损坏），否则截断到坏行前）与 `session-format-v1-to-v2/src/codec.ts` 的继承切点口径。
//!
//! 扫描完成的顺序（§5.6 / §5.10）：事件解码 → **传播检查**（撕裂尾 / 中段损坏）→ 继承切点 →
//! 关系账本（`session_persistence_jsonl::relationships`）。
//!
//! 消息里的 `at line N` 是**文件行号**（header 是第 1 行；上游 TS 报的是事件行序号 = 行号 - 1）。
//! **已定（2026-12-26 收尾拍板 §3）：保留文件行号**，与 TS 的事件行序号差 1 —— 读者按编辑器 /
//! `sed -n Np` 直接定位；口径登记在 `docs/parity-p1.md` §10（断言口径是「码 + 消息片段」，行号属文案）。

use std::path::Path;

use serde_json::Value as JsonValue;

use crate::error::{DshError, ErrorCode};
use crate::session::{is_inherited_seed_marker, SessionEvent, SessionHeader};

use super::relationships::assert_released_v4_relationships;
use super::row::{decode_event_value, decode_header_row};

/// 一次不压缩档读回的物理合法前缀（§5.6）。
#[derive(Debug, Clone)]
pub struct PlainLogScan {
    /// header 行解出的会话头。
    pub header: SessionHeader,
    /// 连续解码出来的事件前缀（`seq` 从 0 起连续）。
    pub events: Vec<SessionEvent>,
    /// 每条已提交事件行（含自己的换行）结束处的字节偏移，与 `events` 一一对应、严格递增。
    ///
    /// zstd 档要用它数「完整帧里到底有几条事件」（不能拿换行数 − 1 推：帧里的明文可能是
    /// 撕裂尾的半行、或含解码失败的坏行，换行数会多算）。
    pub event_ends: Vec<u64>,
    /// header 行长度 + 成功且连续的事件行字节数（各含自己的换行）。
    pub committed_bytes: u64,
    /// 撕裂尾：文件比 `committed_bytes` 大时要截到的偏移；没有撕裂尾是 `None`。
    pub truncate_to: Option<u64>,
    /// 继承切点 = 最后一个 `data.inherited == true` 的 `session/end-seed` 的 `seq`（无标记 = 0）。
    pub inherited_event_count: u64,
}

fn log_corrupt(path: &Path, detail: impl AsRef<str>) -> DshError {
    DshError::new(
        ErrorCode::LogCorrupt,
        format!(r#"session log "{}": {}"#, path.display(), detail.as_ref()),
    )
}

fn inherited_cut_error(detail: impl AsRef<str>) -> DshError {
    DshError::new(
        ErrorCode::InheritedCut,
        format!("session inherited cut: {}", detail.as_ref()),
    )
}

/// 扫描一份不压缩档的整份字节（§5.6）：header 行（第一个换行之前）+ 逐完整行。
///
/// 撕裂尾（末尾没有换行的残片，含半个 header、半个 UTF-8 序列）不进事件前缀；坏行之后若还有能解析的
/// `turn/end` → `session.log_corrupt`（中段损坏不静默丢），否则截断到坏行前。
///
/// # Errors
///
/// `session.format_unsupported`（header 的 `version` ≠ 4）、`session.log_corrupt`（header 行不完整 / 不合法、
/// 中段损坏）、`session.event_envelope` / `session.seq_gap` 等逐行解码的码、`session.inherited_cut`、
/// 关系账本的码。
pub fn scan_plain_log(bytes: &[u8], path: &Path) -> Result<PlainLogScan, DshError> {
    let Some(header_end) = bytes.iter().position(|byte| *byte == b'\n') else {
        return Err(log_corrupt(
            path,
            "empty or header-less session log: the header row is not newline-terminated (a torn header leaves no committed record)",
        ));
    };
    let header_text = std::str::from_utf8(&bytes[..header_end]).map_err(|_| {
        log_corrupt(
            path,
            "header row is not valid UTF-8 (a torn header leaves no committed record)",
        )
    })?;
    let header = decode_header_row(header_text, path)?;
    let mut cursor = header_end + 1;
    let mut committed = cursor as u64;
    let mut events: Vec<SessionEvent> = Vec::new();
    let mut event_ends: Vec<u64> = Vec::new();
    let mut issue: Option<DshError> = None;
    let mut line = 1usize;
    while cursor < bytes.len() {
        let Some(offset) = bytes[cursor..].iter().position(|byte| *byte == b'\n') else {
            break;
        };
        let row_end = cursor + offset;
        let next_cursor = row_end + 1;
        line += 1;
        let row_bytes = &bytes[cursor..row_end];
        cursor = next_cursor;
        let parsed = match std::str::from_utf8(row_bytes) {
            Ok(text) => serde_json::from_str::<JsonValue>(text).map_err(|err| {
                log_corrupt(
                    path,
                    format!("unparsable committed event at line {line}: {err}"),
                )
            }),
            Err(_) => Err(log_corrupt(
                path,
                format!("unparsable committed event at line {line}: the row is not valid UTF-8"),
            )),
        };
        let parsed = match parsed {
            Ok(value) => value,
            Err(err) => {
                if issue.is_none() {
                    issue = Some(err);
                }
                continue;
            }
        };
        let is_turn_end = parsed.get("type").and_then(JsonValue::as_str) == Some("turn/end");
        match decode_event_value(&parsed, events.len()) {
            Ok(event) => {
                if issue.is_some() {
                    if is_turn_end {
                        return Err(issue.take().expect("a recorded issue"));
                    }
                    continue;
                }
                events.push(event);
                event_ends.push(next_cursor as u64);
                committed = next_cursor as u64;
            }
            Err(err) => {
                if err.code() == ErrorCode::FormatUnsupported {
                    return Err(err);
                }
                if issue.is_none() {
                    issue = Some(err);
                }
                if is_turn_end {
                    return Err(issue.take().expect("a recorded issue"));
                }
            }
        }
    }
    let file_len = bytes.len() as u64;
    let truncate_to = (committed < file_len).then_some(committed);
    let inherited_event_count = inherited_cut(&header, &events, path)?;
    assert_released_v4_relationships(&events, path)?;
    Ok(PlainLogScan {
        header,
        events,
        event_ends,
        committed_bytes: committed,
        truncate_to,
        inherited_event_count,
    })
}

/// 继承切点（§5.4）：`isSeeded` 与「日志里最后一个 `data.inherited == true` 的 `session/end-seed`」
/// 互为充要；否则 `session.inherited_cut`。
fn inherited_cut(
    header: &SessionHeader,
    events: &[SessionEvent],
    path: &Path,
) -> Result<u64, DshError> {
    let mut last_marker: Option<u64> = None;
    for (index, event) in events.iter().enumerate() {
        if is_inherited_seed_marker(event) {
            last_marker = Some(index as u64);
        }
    }
    let log_len = events.len();
    let id = &header.id;
    match (header.is_seeded, last_marker) {
        (true, None) => Err(inherited_cut_error(format!(
            r#"session "{id}" in "{}": seeded session lacks an inherited end-seed marker (expected the last session/end-seed with inherited:true; isSeeded true, cut 0, log length {log_len})"#,
            path.display()
        ))),
        (false, Some(seq)) => Err(inherited_cut_error(format!(
            r#"session "{id}" in "{}": unseeded session contains an inherited end-seed marker (seq {seq}; expected none for isSeeded false, cut 0, log length {log_len})"#,
            path.display()
        ))),
        (true, Some(seq)) => Ok(seq),
        (false, None) => Ok(0),
    }
}
