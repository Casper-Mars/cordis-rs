//! P1-02-AC2（S6 的前半）：TS 写 → Rust 读（不压缩 / zstd 两档 + 审批样本）→ Rust 追加 2 条 →
//! 写出与仓内期望输出**逐字节相等**（TS 判官读通过，见 ts-verdict.json）。
//!
//! 读回走 T2 / T3 的扫描器（不压缩档 `scan_plain_log`、zstd 档 `read_zstd_log`）：逐条 `to_json` 与源行
//! 解析值相等、事件数 = 行数 − 1、seq 连续。追加走 T5 的写面（`open(Write)` + `append` + `flush`）。

mod support;

use dsh_core::session::SessionEvent;
use dsh_core::session_persistence_jsonl::layout::JsonlCompression;
use dsh_core::session_persistence_jsonl::scan::scan_plain_log;
use dsh_core::session_persistence_jsonl::zstd::{read_zstd_log, scan_zstd_frames};
use serde_json::Value;
use support::exchange::{
    append_to_sample, appended_events, fixture_bytes, fixtures_dir, freeze_or_read,
};

/// 一份不压缩档文本里的事件行（header 之后）解析成 JSON 值。
fn event_rows(bytes: &[u8]) -> Vec<Value> {
    let text = std::str::from_utf8(bytes).expect("a plain sample is UTF-8");
    let mut lines = text.lines();
    lines.next().expect("a header line");
    lines
        .map(|line| serde_json::from_str::<Value>(line).expect("every row is JSON"))
        .collect()
}

/// 逐条事件与源行解析值相等、seq 连续（不压缩 / zstd 两档同一套断言）。
fn assert_events_match_rows(events: &[SessionEvent], rows: &[Value]) {
    assert_eq!(events.len(), rows.len(), "one event per source row");
    for (index, (event, row)) in events.iter().zip(rows).enumerate() {
        assert_eq!(event.seq.get(), index as u64, "seq stays contiguous from 0");
        assert_eq!(
            &event.to_json(),
            row,
            "event {index} must equal its source row"
        );
    }
}

#[test]
fn p1_02_ac2_ts_write_rust_read_append() {
    // ---- 1) 不压缩档样本（S1：上游 pin 的真实 v4 文件） ----
    let plain = fixture_bytes("ts-v4-plain/session.v4.jsonl");
    let plain_path = fixtures_dir().join("ts-v4-plain/session.v4.jsonl");
    let plain_scan = scan_plain_log(&plain, &plain_path).expect("the TS plain sample reads back");
    assert_eq!(plain_scan.header.id.as_str(), "preview-showcase");
    assert_eq!(plain_scan.events.len(), 211, "212 lines minus the header");
    assert_eq!(
        plain_scan.committed_bytes,
        plain.len() as u64,
        "a clean log commits every byte"
    );
    assert!(plain_scan.truncate_to.is_none(), "no torn tail");
    assert_eq!(plain_scan.inherited_event_count, 0, "not a seeded log");
    let plain_rows = event_rows(&plain);
    assert_eq!(plain_rows.len(), plain_scan.events.len());
    assert_events_match_rows(&plain_scan.events, &plain_rows);

    // ---- 2) zstd 档样本（S2：同一批事件，TS 用 pin 的 codec + node:zlib zstd 编） ----
    let zstd = fixture_bytes("ts-v4-zstd/session.v4.jsonl.zstd");
    let zstd_path = fixtures_dir().join("ts-v4-zstd/session.v4.jsonl.zstd");
    let frames = scan_zstd_frames(&zstd).expect("the zstd sample is a clean frame sequence");
    assert_eq!(
        frames.frames.len(),
        212,
        "one header frame + one frame per event"
    );
    assert!(frames.torn_start.is_none(), "no torn frame");
    let zstd_scan = read_zstd_log(&zstd, &zstd_path).expect("the TS zstd sample reads back");
    assert_eq!(
        zstd_scan.header, plain_scan.header,
        "same header, both encodings"
    );
    assert_eq!(
        zstd_scan.committed_bytes,
        zstd.len() as u64,
        "every complete frame is committed"
    );
    assert!(zstd_scan.truncate_to.is_none());
    assert!(zstd_scan.recovered_tail.is_empty());
    assert_eq!(zstd_scan.events.len(), plain_scan.events.len());
    for (index, (zstd_event, plain_event)) in
        zstd_scan.events.iter().zip(&plain_scan.events).enumerate()
    {
        assert_eq!(
            zstd_event.to_json(),
            plain_event.to_json(),
            "event {index} decodes to the same JSON in both encodings"
        );
    }

    // ---- 3) 审批样本（S3：全合成，codec 编） ----
    let approval = fixture_bytes("ts-approval/session.v4.jsonl");
    let approval_path = fixtures_dir().join("ts-approval/session.v4.jsonl");
    let approval_scan =
        scan_plain_log(&approval, &approval_path).expect("the TS approval sample reads back");
    assert_eq!(approval_scan.header.id.as_str(), "ts-approval");
    assert_eq!(approval_scan.events.len(), 11);
    let types: Vec<&str> = approval_scan
        .events
        .iter()
        .map(SessionEvent::type_name)
        .collect();
    for required in [
        "approval/asked",
        "approval/decided",
        "tool/call",
        "tool/result",
        "request/header",
    ] {
        assert!(
            types.contains(&required),
            "the approval sample covers {required}: {types:?}"
        );
    }
    assert_events_match_rows(&approval_scan.events, &event_rows(&approval));

    // ---- 4) Rust 读并追加 2 条 → 写出与仓内期望输出逐字节相等 ----
    // 追加后 213 条：TS 的 211 条原样在前缀，Rust 写面只往后接。
    let appended = appended_events();
    let produced_plain =
        append_to_sample("plain", &plain, JsonlCompression::None, &plain_scan.header);
    assert!(
        produced_plain.starts_with(&plain),
        "the Rust write path keeps the TS bytes as the prefix"
    );
    let expected_plain = freeze_or_read("rust-v4-plain/session.v4.jsonl", &produced_plain);
    assert_eq!(
        produced_plain, expected_plain,
        "the plain append must equal the frozen expected output byte for byte"
    );
    let expected_plain_path = fixtures_dir().join("rust-v4-plain/session.v4.jsonl");
    let appended_plain = scan_plain_log(&produced_plain, &expected_plain_path)
        .expect("the appended plain log reads back");
    assert_eq!(appended_plain.events.len(), 213);
    assert_eq!(appended_plain.events[211].type_name(), "turn/start");
    assert_eq!(appended_plain.events[212].type_name(), "user/message");
    for offset in 0..2 {
        assert_eq!(
            appended_plain.events[211 + offset].to_json(),
            appended[offset],
            "appended event {offset} round-trips verbatim"
        );
    }

    let produced_zstd = append_to_sample("zstd", &zstd, JsonlCompression::Zstd, &plain_scan.header);
    assert!(
        produced_zstd.starts_with(&zstd),
        "the zstd write path appends a frame without touching the TS frames"
    );
    let expected_zstd = freeze_or_read("rust-v4-zstd/session.v4.jsonl.zstd", &produced_zstd);
    assert_eq!(
        produced_zstd, expected_zstd,
        "the zstd append must equal the frozen expected output byte for byte"
    );
    let appended_frames = scan_zstd_frames(&produced_zstd).expect("frames after the append");
    assert_eq!(
        appended_frames.frames.len(),
        213,
        "212 TS frames + one batch frame"
    );
    let expected_zstd_path = fixtures_dir().join("rust-v4-zstd/session.v4.jsonl.zstd");
    let appended_zstd = read_zstd_log(&produced_zstd, &expected_zstd_path)
        .expect("the appended zstd log reads back");
    assert_eq!(appended_zstd.events.len(), 213);
    for (index, (zstd_event, plain_event)) in appended_zstd
        .events
        .iter()
        .zip(&appended_plain.events)
        .enumerate()
    {
        assert_eq!(
            zstd_event.to_json(),
            plain_event.to_json(),
            "event {index} after the append decodes the same in both encodings"
        );
    }
}
