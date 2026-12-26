//! P1-02 / T2 · P102-B6：继承切点（方案 §5.4 / §8）：`isSeeded` 与 `session/end-seed{inherited:true}` 互为充要。
//!
//! 切点 = 日志里**最后一个** `data.inherited == true` 的 `session/end-seed` 的 `seq`；不一致 → `session.inherited_cut`。

mod support;

use std::path::Path;

use dsh_core::error::ErrorCode;
use dsh_core::session_persistence_jsonl::scan::scan_plain_log;
use serde_json::{json, Value};
use support::expect_error;
use support::p102::{fixed_header, log_bytes};

fn path() -> &'static Path {
    Path::new("/var/lib/dsh/sessions/--dsh-workspace--/s-seeded/session.v4.jsonl")
}

fn user(seq: u64, id: &str) -> Value {
    support::user_event(seq, id, "hello")
}

fn marker(seq: u64) -> Value {
    json!({
        "type": "session/end-seed",
        "seq": seq,
        "time": 1_766_534_400_000u64 + seq,
        "data": { "inherited": true },
    })
}

fn plain_end_seed(seq: u64) -> Value {
    json!({
        "type": "session/end-seed",
        "seq": seq,
        "time": 1_766_534_400_000u64 + seq,
        "data": {},
    })
}

/// 正例：seeded 日志有继承标记 → 切点 = 标记的 `seq`；unseeded 无标记 → 切点 0。
fn the_inherited_cut_is_the_last_tagged_end_seed() {
    let seeded = fixed_header("s-seeded", Some("/dsh/workspace"), true);
    let bytes = log_bytes(&seeded, &[user(0, "m-0"), marker(1), user(2, "m-1")]);
    let scan = scan_plain_log(&bytes, path()).expect("a seeded log with a marker reads back");
    assert_eq!(scan.inherited_event_count, 1, "cut = the marker seq");
    assert_eq!(scan.events.len(), 3);
    assert_eq!(scan.truncate_to, None);

    let plain = fixed_header("s-seeded", Some("/dsh/workspace"), false);
    let bytes = log_bytes(&plain, &[user(0, "m-0"), plain_end_seed(1)]);
    let scan = scan_plain_log(&bytes, path()).expect("an unseeded log with an untagged end-seed");
    assert_eq!(scan.inherited_event_count, 0);

    let bytes = log_bytes(&plain, &[user(0, "m-0")]);
    let scan = scan_plain_log(&bytes, path()).expect("a plain log");
    assert_eq!(scan.inherited_event_count, 0);
}

/// 两个标记取最后一个：切点跟着最后的 `inherited: true` 走（中间夹着未标记的 end-seed 也不算）。
fn the_cut_takes_the_last_marker_not_the_first() {
    let seeded = fixed_header("s-seeded", Some("/dsh/workspace"), true);
    let bytes = log_bytes(
        &seeded,
        &[
            user(0, "m-0"),
            marker(1),
            user(2, "m-1"),
            marker(3),
            plain_end_seed(4),
        ],
    );
    let scan = scan_plain_log(&bytes, path()).expect("two markers");
    assert_eq!(
        scan.inherited_event_count, 3,
        "the last tagged end-seed wins"
    );
}

/// 负例一：seeded 头没有继承标记 → `session.inherited_cut`（不是 `log_corrupt`）。
fn a_seeded_header_without_a_marker_is_refused() {
    let seeded = fixed_header("s-seeded", Some("/dsh/workspace"), true);
    let bytes = log_bytes(&seeded, &[user(0, "m-0"), plain_end_seed(1)]);
    let err = scan_plain_log(&bytes, path()).expect_err("seeded without a marker");
    expect_error(
        &err,
        ErrorCode::InheritedCut,
        &[
            "seeded session lacks an inherited end-seed marker",
            "isSeeded true",
            "cut 0",
            "log length 2",
        ],
    );
}

/// 负例二：unseeded 头里出现继承标记 → `session.inherited_cut`。
fn an_unseeded_header_with_a_marker_is_refused() {
    let plain = fixed_header("s-seeded", Some("/dsh/workspace"), false);
    let bytes = log_bytes(&plain, &[user(0, "m-0"), marker(1)]);
    let err = scan_plain_log(&bytes, path()).expect_err("unseeded with a marker");
    expect_error(
        &err,
        ErrorCode::InheritedCut,
        &[
            "unseeded session contains an inherited end-seed marker",
            "seq 1",
            "isSeeded false",
        ],
    );
}

/// 撕裂尾之后只剩标记的情况：切点照算（切点来自留下来的前缀，不来自被丢掉的尾）。
fn a_torn_tail_never_moves_the_cut() {
    let seeded = fixed_header("s-seeded", Some("/dsh/workspace"), true);
    let mut bytes = log_bytes(&seeded, &[user(0, "m-0"), marker(1)]);
    let prefix_len = bytes.len();
    bytes.extend_from_slice(
        b"{\"type\":\"session/end-seed\",\"seq\":2,\"time\":1,\"data\":{\"inheri",
    );
    let scan = scan_plain_log(&bytes, path()).expect("a torn tagged marker does not move the cut");
    assert_eq!(scan.inherited_event_count, 1);
    assert_eq!(scan.truncate_to, Some(prefix_len as u64));
}

/// P102-B6 的具名用例（docs/parity-p1.md §9 的 P102 组编号）：逐条跑本文件的分项断言
/// （分项函数留着，红了能直接点名是哪一段）。
#[test]
fn p102_b6_inherited_cut() {
    the_inherited_cut_is_the_last_tagged_end_seed();
    the_cut_takes_the_last_marker_not_the_first();
    a_seeded_header_without_a_marker_is_refused();
    an_unseeded_header_with_a_marker_is_refused();
    a_torn_tail_never_moves_the_cut();
}
