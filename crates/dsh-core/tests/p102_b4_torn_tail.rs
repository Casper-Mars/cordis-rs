//! P1-02 / T2 · P102-B4：不压缩档的撕裂尾（方案 §5.6）：撕裂尾不返回、写前截断的偏移。
//!
//! 三种撕裂尾：半行 / 半 header / 半 UTF-8；三种都不得进事件前缀，`truncate_to` = 物理合法前缀的字节数。

mod support;

use std::path::Path;

use dsh_core::error::ErrorCode;
use dsh_core::session_persistence_jsonl::scan::scan_plain_log;
use serde_json::{json, Value};
use support::expect_error;
use support::p102::{fixed_header, log_bytes};

fn path() -> &'static Path {
    Path::new("/var/lib/dsh/sessions/--dsh-workspace--/s-torn/session.v4.jsonl")
}

fn valid_events() -> Vec<Value> {
    vec![
        json!({ "type": "turn/start", "seq": 0, "time": 1_766_534_400_000u64, "data": { "turn": 1 } }),
        json!({ "type": "step/start", "seq": 1, "time": 1_766_534_400_001u64, "data": { "turn": 1, "step": 1 } }),
        json!({ "type": "assistant/message", "seq": 2, "time": 1_766_534_400_002u64,
            "data": support::assistant_data(1, 1, "a-1", "done"), "surfaceOp": "append" }),
    ]
}

/// 撕裂尾（半行 / 半 UTF-8 / 合法 JSON 但没有换行）：都不进事件前缀，截断偏移 = 前缀长度。
fn torn_tails_are_not_returned_and_name_their_truncate_offset() {
    let header = fixed_header("s-torn", Some("/dsh/workspace"), false);
    let clean = log_bytes(&header, &valid_events());
    let clean_scan = scan_plain_log(&clean, path()).expect("the clean log reads back");
    assert_eq!(clean_scan.events.len(), 3);
    assert_eq!(clean_scan.committed_bytes, clean.len() as u64);
    assert_eq!(
        clean_scan.truncate_to, None,
        "a clean log has nothing to truncate"
    );

    // 1) 半行：一条被写到一半的事件行（没有换行）。
    let mut torn_line = clean.clone();
    torn_line.extend_from_slice(b"{\"type\":\"step/end\",\"seq\":3,\"time\":1,\"data\":{\"tur");
    let scan = scan_plain_log(&torn_line, path()).expect("a torn line is dropped, not refused");
    assert_eq!(
        scan.events.len(),
        3,
        "the torn row is not part of the prefix"
    );
    assert_eq!(scan.committed_bytes, clean.len() as u64);
    assert_eq!(scan.truncate_to, Some(clean.len() as u64));

    // 2) 半 UTF-8：末尾是半个汉字（没有换行）。
    let mut torn_utf8 = clean.clone();
    torn_utf8
        .extend_from_slice(b"{\"type\":\"user/message\",\"seq\":3,\"data\":{\"text\":\"\xE4\xB8");
    let scan = scan_plain_log(&torn_utf8, path()).expect("a torn UTF-8 tail is dropped");
    assert_eq!(scan.events.len(), 3);
    assert_eq!(scan.truncate_to, Some(clean.len() as u64));

    // 3) 完整的合法 JSON 但没有换行：仍是一条撕裂记录（没有提交）。
    let mut torn_record = clean.clone();
    torn_record.extend_from_slice(
        br#"{"type":"step/end","seq":3,"time":1766534400003,"data":{"turn":1,"step":1}}"#,
    );
    let scan = scan_plain_log(&torn_record, path()).expect("an unterminated record is a torn tail");
    assert_eq!(scan.events.len(), 3);
    assert_eq!(scan.truncate_to, Some(clean.len() as u64));
}

/// 半 header（没有换行的 header 行）不留可读前缀：`session.log_corrupt`，不是「空会话」。
fn a_torn_header_leaves_no_readable_prefix() {
    let header = fixed_header("s-torn", Some("/dsh/workspace"), false);
    let clean = log_bytes(&header, &valid_events());
    let header_len = support::p102::header_line(&header).len();
    let torn_header = &clean[..header_len - 7];
    let err = scan_plain_log(torn_header, path()).expect_err("a header without a newline refuses");
    expect_error(
        &err,
        ErrorCode::LogCorrupt,
        &["empty or header-less session log", "not newline-terminated"],
    );
    let err = scan_plain_log(b"", path()).expect_err("an empty file refuses");
    expect_error(
        &err,
        ErrorCode::LogCorrupt,
        &["empty or header-less session log"],
    );
    let mut torn_utf8_header = clean[..header_len - 2].to_vec();
    torn_utf8_header.extend_from_slice(&[0xE4, 0xB8]);
    let err = scan_plain_log(&torn_utf8_header, path()).expect_err("a torn UTF-8 header refuses");
    assert_eq!(err.code(), ErrorCode::LogCorrupt);
}

/// 撕裂尾在已经坏行的情况下不改变结论：前缀仍然只到最后一个成功解码的行。
fn torn_tail_after_a_prefix_keeps_the_contiguous_commit_offset() {
    let header = fixed_header("s-torn", Some("/dsh/workspace"), false);
    let events = &valid_events()[..2];
    let prefix = log_bytes(&header, events);
    let mut bytes = prefix.clone();
    bytes.extend_from_slice(b"{\"type\":\"step/end\",\"seq\":2,\"time\":1,\"data\":{\"turn\":1");
    let scan = scan_plain_log(&bytes, path()).expect("prefix + torn tail");
    assert_eq!(scan.events.len(), 2);
    assert_eq!(scan.truncate_to, Some(prefix.len() as u64));
    assert_eq!(scan.committed_bytes, prefix.len() as u64);
}

/// P102-B4 的具名用例（docs/parity-p1.md §9 的 P102 组编号）：逐条跑本文件的分项断言
/// （分项函数留着，红了能直接点名是哪一段）。
#[test]
fn p102_b4_torn_tail() {
    torn_tails_are_not_returned_and_name_their_truncate_offset();
    a_torn_header_leaves_no_readable_prefix();
    torn_tail_after_a_prefix_keeps_the_contiguous_commit_offset();
}
