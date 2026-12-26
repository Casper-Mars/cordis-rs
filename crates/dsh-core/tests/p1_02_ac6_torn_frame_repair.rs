//! P1-02 · AC6（撕裂帧的恢复）：EOF 断在帧中的那一帧记 `torn_start`，写前截到它再重写恢复出的完整记录
//! （方案 §5.7）。
//!
//! 判据（与 TS 的 `readZstdPrefix` / `decompressZstdPrefix` / `recoveredTail` 同形）：
//! - 完整帧照用；`truncate_to` = 撕裂帧起点（= 最后一个完整帧的结束 = `committed_bytes`）；
//! - 撕裂帧里已经 flush 出来的**完整记录**不丢：它们进 `events`，并记在 `recovered_tail`；
//! - 写路径先 `truncate(torn_start)`，再把 `recovered_tail` 与新追加一起重新落盘 → 整份读得回。

mod support;

use std::path::Path;

use dsh_core::session_persistence_jsonl::scan::scan_plain_log;
use dsh_core::session_persistence_jsonl::zstd::{
    compress_frame, decompress_prefix, read_zstd_log, scan_zstd_frames,
};
use serde_json::{json, Value};
use support::p102::{event_lines_from, fixed_header, header_line, log_bytes};
use support::parse;

fn path() -> &'static Path {
    Path::new("/var/lib/dsh/sessions/--dsh-workspace--/s-torn/session.v4.jsonl.zstd")
}

/// 事件：0 / 1 是小记录；2 是小记录；3 是**超大**记录（一份用户的附件，明文 > 128 KiB → 一帧两个块）；
/// 4 收尾。
fn events() -> Vec<Value> {
    vec![
        json!({ "type": "turn/start", "seq": 0, "time": 1_766_534_400_000u64, "data": { "turn": 1 } }),
        json!({ "type": "step/start", "seq": 1, "time": 1_766_534_400_001u64, "data": { "turn": 1, "step": 1 } }),
        json!({ "type": "plugin:demo/record", "seq": 2, "time": 1_766_534_400_002u64,
            "data": { "note": "small" }, "ignorable": true }),
        json!({ "type": "plugin:demo/record", "seq": 3, "time": 1_766_534_400_003u64,
            "data": { "blob": "x".repeat(200_000) }, "ignorable": true }),
        json!({ "type": "step/end", "seq": 4, "time": 1_766_534_400_004u64, "data": { "turn": 1, "step": 1 } }),
    ]
}

/// 一份带撕裂帧的 zstd 日志：header 帧 + 完整帧（事件 0/1）+ 被截断的帧（事件 2/3 的那一帧少了最后 5 字节）。
struct Torn {
    header: dsh_core::session::SessionHeader,
    rows: Vec<Value>,
    bytes: Vec<u8>,
    torn_start: usize,
    torn_frame: Vec<u8>,
}

fn torn_log() -> Torn {
    let header = fixed_header("s-torn", Some("/dsh/workspace"), false);
    let rows = events();
    let header_frame = compress_frame(header_line(&header).as_bytes()).expect("a header frame");
    let complete_frame =
        compress_frame(event_lines_from(&rows[..2], 0).as_bytes()).expect("a batch frame");
    let long_frame =
        compress_frame(event_lines_from(&rows[2..4], 2).as_bytes()).expect("a long batch frame");
    // 最后 5 字节落在第二块的负载里：第一块完整（可解），第二块不完整 → 这一帧是撕裂帧。
    let torn_frame = long_frame[..long_frame.len() - 5].to_vec();
    let torn_start = header_frame.len() + complete_frame.len();
    let mut bytes = header_frame;
    bytes.extend_from_slice(&complete_frame);
    bytes.extend_from_slice(&torn_frame);
    Torn {
        header,
        rows,
        bytes,
        torn_start,
        torn_frame,
    }
}

/// 撕裂帧的边界就是最后一个完整帧的结束：`torn_start` = `truncate_to` = `committed_bytes`。
fn a_torn_final_frame_names_its_truncate_offset() {
    let torn = torn_log();
    let scan = scan_zstd_frames(&torn.bytes).expect("a torn final frame is not a structure defect");
    assert_eq!(
        scan.frames.len(),
        2,
        "the header frame and the complete batch frame"
    );
    assert_eq!(scan.torn_start, Some(torn.torn_start));
    assert_eq!(
        scan.frames[1].end, torn.torn_start,
        "the torn frame starts where the last complete frame ends"
    );

    let read = read_zstd_log(&torn.bytes, path()).expect("the complete frames still read back");
    assert_eq!(
        read.truncate_to,
        Some(torn.torn_start as u64),
        "write path truncates here"
    );
    assert_eq!(
        read.committed_bytes, torn.torn_start as u64,
        "committed bytes stop at the torn frame"
    );
    assert_eq!(
        read.events.len(),
        3,
        "events 0 / 1 plus the one recovered from the torn frame"
    );
    assert_eq!(read.events[0].seq.get(), 0);
    assert_eq!(read.events[1].seq.get(), 1);
    assert_eq!(read.events[2].seq.get(), 2);
    assert_eq!(read.recovered_tail.len(), 1);

    // 没有撕裂帧时：不截断、没有恢复出的尾。
    let mut clean = torn.bytes.clone();
    clean.truncate(torn.torn_start);
    let read = read_zstd_log(&clean, path()).expect("the complete frames alone read back");
    assert_eq!(read.truncate_to, None);
    assert!(read.recovered_tail.is_empty());
    assert_eq!(read.events.len(), 2);
    assert_eq!(read.committed_bytes, clean.len() as u64);
}

/// 撕裂帧里已 flush 出来的**完整**记录被恢复出来（半条记录照旧丢掉），并且恢复出的就是那一条真事件。
fn complete_records_flushed_before_the_tear_are_recovered() {
    let torn = torn_log();
    let recovered_plaintext = decompress_prefix(&torn.torn_frame);
    let complete_row = event_lines_from(&torn.rows[2..3], 2);
    let huge_row = event_lines_from(&torn.rows[3..4], 3);
    assert!(
        recovered_plaintext.starts_with(complete_row.as_bytes()),
        "the first block's plaintext starts with the complete small record"
    );
    assert!(
        !recovered_plaintext.ends_with(b"\n"),
        "the torn frame stops inside the huge record"
    );
    assert_ne!(
        recovered_plaintext,
        huge_row.as_bytes(),
        "the huge record is not fully flushed"
    );

    let read = read_zstd_log(&torn.bytes, path()).expect("the torn log reads back");
    assert_eq!(
        read.recovered_tail.len(),
        1,
        "one complete record was flushed"
    );
    let recovered = &read.recovered_tail[0];
    assert_eq!(recovered.seq.get(), 2);
    assert_eq!(
        recovered.to_json(),
        parse(&torn.rows[2], 2).to_json(),
        "the recovered record is the real event, decoded by the same reader rules"
    );

    // 撕裂帧一个完整记录都没 flush 出来（截在第一个块中间）：只剩完整帧的事件，边界照样给。
    let narrow =
        compress_frame(event_lines_from(&torn.rows[2..3], 2).as_bytes()).expect("a small frame");
    let cut = narrow.len() / 2;
    let mut bytes = torn.bytes[..torn.torn_start].to_vec();
    bytes.extend_from_slice(&narrow[..cut]);
    let read =
        read_zstd_log(&bytes, path()).expect("a torn frame with nothing flushed still reads");
    assert_eq!(read.events.len(), 2, "only the complete frames' events");
    assert!(
        read.recovered_tail.is_empty(),
        "nothing was flushed out of the tear"
    );
    assert_eq!(read.truncate_to, Some(torn.torn_start as u64));
}

/// 写前的修复：截到 `torn_start`，把恢复出的记录与新事件一起重新落盘 → 整份读得回、seq 连续。
fn truncating_to_the_torn_start_and_rewriting_reads_back_whole() {
    let torn = torn_log();
    let recovered = read_zstd_log(&torn.bytes, path()).expect("the torn log reads back");
    let truncate_to = recovered
        .truncate_to
        .expect("a torn log names its truncate offset");
    assert_eq!(truncate_to as usize, torn.torn_start);

    // 1) 写路径先截到 torn_start（`truncate` 的字节偏移）。
    let mut repaired = torn.bytes.clone();
    repaired.truncate(truncate_to as usize);
    // 2) 恢复出的记录（seq 2）与新事件（seq 3 / 4）一起重新写成一个帧（T5 的追加 / 恢复落盘同形）。
    let rewrite = event_lines_from(&torn.rows[2..5], 2);
    repaired.extend_from_slice(&compress_frame(rewrite.as_bytes()).expect("the rewritten frame"));

    let read = read_zstd_log(&repaired, path()).expect("the repaired log reads back");
    assert_eq!(read.truncate_to, None, "the repaired log has no torn frame");
    assert!(read.recovered_tail.is_empty());
    assert_eq!(read.committed_bytes, repaired.len() as u64);
    assert_eq!(read.events.len(), 5, "all five events survive the repair");
    for (index, event) in read.events.iter().enumerate() {
        assert_eq!(event.seq.get(), index as u64, "seq stays contiguous from 0");
        assert_eq!(
            event.to_json(),
            torn.rows[index],
            "event {index} is the one we wrote"
        );
    }
    assert_eq!(read.inherited_event_count, 0);
    assert_eq!(read.header.id, torn.header.id);
    assert_eq!(read.header.cwd, torn.header.cwd);
    assert_eq!(
        read.header.delegation_depth,
        Some(0),
        "the header row writes delegationDepth 0"
    );

    // 与「一开始就一次写成」的不压缩档日志逐条相等（修复不改变内容）。
    let plain_scan =
        scan_plain_log(&log_bytes(&torn.header, &torn.rows), path()).expect("the plain log");
    for (index, (got, want)) in read.events.iter().zip(plain_scan.events.iter()).enumerate() {
        assert_eq!(
            got.to_json(),
            want.to_json(),
            "event {index} differs from the plain log"
        );
    }
}

/// P1-02-AC6（撕裂帧恢复）的具名用例：逐条跑本文件的分项断言。
#[test]
fn p1_02_ac6_torn_frame_repair() {
    a_torn_final_frame_names_its_truncate_offset();
    complete_records_flushed_before_the_tear_are_recovered();
    truncating_to_the_torn_start_and_rewriting_reads_back_whole();
}
