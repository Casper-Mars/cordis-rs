//! P1-02 · AC6（zstd 档的读回半边）：zstd 帧串的整份读回与不压缩档逐条相等（方案 §5.7）。
//!
//! AC6 的两半在 T3：**写** = `compress_frame` 一帧一批（header 行一个帧、事件批次一个帧），
//! **读** = `read_zstd_log` 完整帧逐帧解码 + 明文喂 T2 的同一套行扫描器。撕裂帧的恢复见
//! `p1_02_ac6_torn_frame_repair.rs`；帧结构负例见 `p102_b8_zstd_frame_scan.rs`。

mod support;

use std::path::Path;

use dsh_core::session_persistence_jsonl::scan::scan_plain_log;
use dsh_core::session_persistence_jsonl::zstd::{
    compress_frame, decompress_frame, read_zstd_log, scan_zstd_frames,
};
use serde_json::{json, Value};
use support::p102::{event_lines_from, fixed_header, header_line, log_bytes};

fn path() -> &'static Path {
    Path::new("/var/lib/dsh/sessions/--dsh-workspace--/s-ac6/session.v4.jsonl.zstd")
}

/// 一份 6 条事件的完整 turn（turn/step 开合齐全）：turn/start → step/start → assistant/message →
/// user/message → step/end → turn/end。
fn events() -> Vec<Value> {
    vec![
        json!({ "type": "turn/start", "seq": 0, "time": 1_766_534_400_000u64, "data": { "turn": 1 } }),
        json!({ "type": "step/start", "seq": 1, "time": 1_766_534_400_001u64, "data": { "turn": 1, "step": 1 } }),
        json!({ "type": "assistant/message", "seq": 2, "time": 1_766_534_400_002u64,
            "data": support::assistant_data(1, 1, "a-1", "done"), "surfaceOp": "append" }),
        json!({ "type": "user/message", "seq": 3, "time": 1_766_534_400_003u64,
            "data": support::user_data("m-1", "hello"), "surfaceOp": "append" }),
        json!({ "type": "step/end", "seq": 4, "time": 1_766_534_400_004u64, "data": { "turn": 1, "step": 1 } }),
        json!({ "type": "turn/end", "seq": 5, "time": 1_766_534_400_005u64,
            "data": { "turn": 1, "reason": { "kind": "completed" } } }),
    ]
}

/// 一帧一批地把日志写出来（写路径 T5 的同形字节：header 行一个帧，事件批次各一个帧）。
fn zstd_bytes(
    header: &dsh_core::session::SessionHeader,
    rows: &[Value],
    batches: &[std::ops::Range<usize>],
) -> Vec<u8> {
    let mut out = compress_frame(header_line(header).as_bytes()).expect("a header frame");
    for batch in batches {
        let text = event_lines_from(&rows[batch.clone()], batch.start);
        out.extend_from_slice(&compress_frame(text.as_bytes()).expect("an event frame"));
    }
    out
}

/// AC6 主判据：同一份会话日志，zstd 档读回来与不压缩档**逐条相等**（header / 事件 / 继承切点 /
/// 没有撕裂帧时 `truncate_to = None` / `committed_bytes` = 文件长度）。
fn the_zstd_log_reads_back_identically_to_the_plain_log() {
    let header = fixed_header("s-ac6", Some("/dsh/workspace"), false);
    let rows = events();

    let plain = log_bytes(&header, &rows);
    let plain_scan = scan_plain_log(&plain, path()).expect("the plain log reads back");
    assert_eq!(
        plain_scan.events.len(),
        6,
        "the shared fixture really has six events"
    );

    // 三种分批方式（一批一个帧 / 两批 / 一条一个帧）读出同一份事件。
    let all: std::ops::Range<usize> = 0..6;
    let cases: [&[std::ops::Range<usize>]; 3] = [
        std::slice::from_ref(&all),
        &[0..2, 2..4, 4..6],
        &[0..1, 1..2, 2..3, 3..4, 4..5, 5..6],
    ];
    for batches in cases {
        let bytes = zstd_bytes(&header, &rows, batches);
        let scan = read_zstd_log(&bytes, path()).expect("the zstd log reads back");
        assert_eq!(scan.header, plain_scan.header);
        assert_eq!(scan.events.len(), plain_scan.events.len());
        for (index, (got, want)) in scan.events.iter().zip(plain_scan.events.iter()).enumerate() {
            assert_eq!(
                got.to_json(),
                want.to_json(),
                "event {index} (batches {batches:?})"
            );
        }
        assert_eq!(scan.inherited_event_count, plain_scan.inherited_event_count);
        assert_eq!(
            scan.truncate_to, None,
            "no torn frame (batches {batches:?})"
        );
        assert!(scan.recovered_tail.is_empty());
        assert_eq!(scan.committed_bytes, bytes.len() as u64);
        assert_eq!(
            scan_zstd_frames(&bytes)
                .expect("valid frame structure")
                .frames
                .len(),
            1 + batches.len(),
            "one header frame plus one frame per batch"
        );
    }
}

/// 写出去的每一批都是**独立可解码、带内容校验和**的帧：单独解任一帧就得到它那一批明文。
fn each_written_batch_is_an_independently_decodable_checksummed_frame() {
    let header = fixed_header("s-ac6", Some("/dsh/workspace"), false);
    let rows = events();
    let batches = [0..2, 2..4, 4..6];
    let bytes = zstd_bytes(&header, &rows, &batches);
    let scan = scan_zstd_frames(&bytes).expect("valid frame structure");
    assert_eq!(scan.frames.len(), 4);

    // 第 1 帧 = header 行；其余各自是一批事件行。
    assert_eq!(
        decompress_frame(&bytes[scan.frames[0].start..scan.frames[0].end], path())
            .expect("the header frame decodes alone"),
        header_line(&header).into_bytes()
    );
    for (position, batch) in batches.iter().enumerate() {
        let frame = &bytes[scan.frames[position + 1].start..scan.frames[position + 1].end];
        assert_eq!(
            frame[4] & 0x04,
            0x04,
            "frame {position} carries a content checksum"
        );
        assert_eq!(
            decompress_frame(frame, path()).expect("the batch frame decodes alone"),
            event_lines_from(&rows[batch.clone()], batch.start).into_bytes(),
            "frame {position} holds exactly its batch"
        );
    }
}

/// seeded 会话（`isSeeded` + 继承标记）在 zstd 档里照样算得出切点，与不压缩档同一个数。
fn the_seeded_cut_survives_the_zstd_frames() {
    let seeded = fixed_header("s-ac6", Some("/dsh/workspace"), true);
    let rows = vec![
        support::user_event(0, "m-0", "inherited"),
        json!({ "type": "session/end-seed", "seq": 1, "time": 1_766_534_400_001u64, "data": { "inherited": true } }),
        support::user_event(2, "m-1", "fresh"),
    ];
    let bytes = zstd_bytes(&seeded, &rows, &[0..2, 2..3]);
    let scan = read_zstd_log(&bytes, path()).expect("a seeded zstd log reads back");
    assert_eq!(
        scan.inherited_event_count, 1,
        "cut = the tagged end-seed seq"
    );
    assert_eq!(scan.events.len(), 3);

    let plain_scan =
        scan_plain_log(&log_bytes(&seeded, &rows), path()).expect("the plain seeded log");
    assert_eq!(scan.inherited_event_count, plain_scan.inherited_event_count);
    assert_eq!(scan.header.is_seeded, plain_scan.header.is_seeded);
}

/// P1-02-AC6（zstd 档读回）的具名用例：逐条跑本文件的分项断言。
#[test]
fn p1_02_ac6_zstd_roundtrip() {
    the_zstd_log_reads_back_identically_to_the_plain_log();
    each_written_batch_is_an_independently_decodable_checksummed_frame();
    the_seeded_cut_survives_the_zstd_frames();
}
