//! P1-02 / T2 · P102-B5：中段损坏的两个方向（方案 §5.6 / §8 I3）：坏行之后有 `turn/end` → 拒；没有 → 截断。

mod support;

use std::path::Path;

use dsh_core::error::ErrorCode;
use dsh_core::session_persistence_jsonl::scan::scan_plain_log;
use serde_json::{json, Value};
use support::expect_error;
use support::p102::{fixed_header, header_line};

fn path() -> &'static Path {
    Path::new("/var/lib/dsh/sessions/--dsh-workspace--/s-mid/session.v4.jsonl")
}

fn row(value: &Value, index: usize) -> String {
    let mut line = value.to_string();
    line.push('\n');
    let _ = index;
    line
}

fn turn_start() -> Value {
    json!({ "type": "turn/start", "seq": 0, "time": 1_766_534_400_000u64, "data": { "turn": 1 } })
}

/// 方向一：坏行之后还能解析出 `turn/end` → `session.log_corrupt`（中段损坏不许静默丢）。
fn corruption_before_a_turn_end_is_refused() {
    let header = fixed_header("s-mid", Some("/dsh/workspace"), false);
    let mut bytes = header_line(&header).into_bytes();
    bytes.extend_from_slice(row(&turn_start(), 0).as_bytes());
    bytes.extend_from_slice(b"{\"type\":\"step/start\",\"seq\":1,\"time\":\n"); // 坏行：不合法 JSON
    bytes.extend_from_slice(
        row(
            &json!({ "type": "turn/end", "seq": 1, "time": 1_766_534_400_001u64,
                "data": { "turn": 1, "reason": { "kind": "completed" } } }),
            2,
        )
        .as_bytes(),
    );
    let err =
        scan_plain_log(&bytes, path()).expect_err("a bad row before a turn/end is corruption");
    expect_error(
        &err,
        ErrorCode::LogCorrupt,
        &["unparsable committed event at line 3"],
    );
}

/// 方向一（另一种坏行）：合法 JSON 但条内不合法（缺 `data`），后面有 `turn/end` → 拒。
fn a_structurally_bad_row_before_a_turn_end_is_refused() {
    let header = fixed_header("s-mid", Some("/dsh/workspace"), false);
    let mut bytes = header_line(&header).into_bytes();
    bytes.extend_from_slice(row(&turn_start(), 0).as_bytes());
    bytes.extend_from_slice(b"{\"type\":\"step/start\",\"seq\":1,\"time\":1766534400001}\n");
    bytes.extend_from_slice(
        row(
            &json!({ "type": "turn/end", "seq": 1, "time": 1_766_534_400_002u64,
                "data": { "turn": 1, "reason": { "kind": "completed" } } }),
            2,
        )
        .as_bytes(),
    );
    let err = scan_plain_log(&bytes, path()).expect_err("a bad row is not silently dropped");
    // 坏行的码是它自己的码（信封缺 `data`），不是「一切正常」。
    assert_eq!(err.code(), ErrorCode::EventEnvelope);
    expect_error(&err, ErrorCode::EventEnvelope, &["missing \"data\""]);
}

/// 方向二：坏行之后没有 `turn/end` → 截断到坏行之前（前缀照用，不报错）。
fn corruption_without_a_turn_end_truncates_the_prefix() {
    let header = fixed_header("s-mid", Some("/dsh/workspace"), false);
    let mut bytes = header_line(&header).into_bytes();
    let prefix_len_before_bad = bytes.len();
    bytes.extend_from_slice(row(&turn_start(), 0).as_bytes());
    let prefix_len = bytes.len();
    bytes.extend_from_slice(b"{\"type\":\"step/start\",\"seq\":1,\"time\":\n"); // 坏行
    bytes.extend_from_slice(
        row(
            &json!({ "type": "step/start", "seq": 1, "time": 1_766_534_400_001u64,
                "data": { "turn": 1, "step": 1 } }),
            2,
        )
        .as_bytes(),
    );
    let scan =
        scan_plain_log(&bytes, path()).expect("a tail bad row truncates instead of refusing");
    assert_eq!(
        scan.events.len(),
        1,
        "only the contiguous prefix before the bad row"
    );
    assert_eq!(scan.events[0].type_name(), "turn/start");
    assert_eq!(scan.committed_bytes, prefix_len as u64);
    assert_eq!(scan.truncate_to, Some(prefix_len as u64));
    assert!(prefix_len > prefix_len_before_bad);
}

/// 方向二（另一种坏行）：坏行是 `seq` 不连续（合法 JSON），后面没有 `turn/end` → 截断，不报 `seq_gap`。
fn a_seq_gap_in_the_tail_truncates_instead_of_reporting() {
    let header = fixed_header("s-mid", Some("/dsh/workspace"), false);
    let mut bytes = header_line(&header).into_bytes();
    bytes.extend_from_slice(row(&turn_start(), 0).as_bytes());
    let prefix_len = bytes.len();
    bytes.extend_from_slice(
        row(
            &json!({ "type": "step/start", "seq": 5, "time": 1_766_534_400_001u64,
                "data": { "turn": 1, "step": 1 } }),
            1,
        )
        .as_bytes(),
    );
    let scan = scan_plain_log(&bytes, path()).expect("a tail seq gap truncates");
    assert_eq!(scan.events.len(), 1);
    assert_eq!(scan.truncate_to, Some(prefix_len as u64));
}

/// P102-B5 的具名用例（docs/parity-p1.md §9 的 P102 组编号）：逐条跑本文件的分项断言
/// （分项函数留着，红了能直接点名是哪一段）。
#[test]
fn p102_b5_mid_log_corruption() {
    corruption_before_a_turn_end_is_refused();
    a_structurally_bad_row_before_a_turn_end_is_refused();
    corruption_without_a_turn_end_truncates_the_prefix();
    a_seq_gap_in_the_tail_truncates_instead_of_reporting();
}
