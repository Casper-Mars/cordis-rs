//! P1-02 / T3 · P102-B9：zstd 档读回与两档互斥（方案 §5.7 / §6.3 / §5.12 第 3 步）。
//!
//! 读回：完整帧逐帧解码 → 明文喂 T2 的同一套行扫描器（seq 连续 / 撕裂尾 / 中段损坏 / 继承切点 / 关系账本
//! 只有一份规则）→ 结果与不压缩档逐条相等。每个帧独立可解码、带内容校验和（`ZSTD_c_checksumFlag = 1`）。
//! 另加：压缩档缺省 = `Zstd`；同一会话目录里另一个编码有**任一**规范世代 → `format_unsupported`（点名那个
//! 文件）；「两种后缀都叫当前世代」是这一步的特例（R2 起与上游 `resolveGenerationInDirectory` 同口径）。

mod support;

use std::path::Path;

use dsh_core::error::ErrorCode;
use dsh_core::session::SessionId;
use dsh_core::session_persistence_jsonl::generation::classify_generation;
use dsh_core::session_persistence_jsonl::layout::{
    current_log_path, generation_log_filename, JsonlCompression, DEFAULT_COMPRESSION,
};
use dsh_core::session_persistence_jsonl::scan::scan_plain_log;
use dsh_core::session_persistence_jsonl::zstd::{
    compress_frame, decompress_frame, read_zstd_log, scan_zstd_frames,
};
use serde_json::{json, Value};
use support::expect_error;
use support::p102::{
    event_lines, event_lines_from, fixed_header, header_line, log_bytes, zstd_log,
};

fn path() -> &'static Path {
    Path::new("/var/lib/dsh/sessions/--dsh-workspace--/s-zstd/session.v4.jsonl.zstd")
}

fn events() -> Vec<Value> {
    vec![
        json!({ "type": "turn/start", "seq": 0, "time": 1_766_534_400_000u64, "data": { "turn": 1 } }),
        json!({ "type": "step/start", "seq": 1, "time": 1_766_534_400_001u64, "data": { "turn": 1, "step": 1 } }),
        json!({ "type": "assistant/message", "seq": 2, "time": 1_766_534_400_002u64,
            "data": support::assistant_data(1, 1, "a-1", "done"), "surfaceOp": "append" }),
    ]
}

fn custom_row(value: &Value) -> String {
    format!("{value}\n")
}

/// 一份 zstd 档读回来与不压缩档**逐条相等**：header / 事件 / 继承切点一样；没有撕裂帧时
/// `truncate_to = None`、`recovered_tail` 为空、`committed_bytes` = 文件长度。
fn a_zstd_log_round_trips_like_the_plain_scan() {
    let header = fixed_header("s-zstd", Some("/dsh/workspace"), false);
    let rows = events();

    let plain_bytes = log_bytes(&header, &rows);
    let plain = scan_plain_log(&plain_bytes, path()).expect("the plain log reads back");

    let bytes = zstd_log(
        &header,
        &[
            event_lines_from(&rows[..2], 0),
            event_lines_from(&rows[2..], 2),
        ],
    );
    let scan = read_zstd_log(&bytes, path()).expect("the zstd log reads back");

    assert_eq!(
        scan.header, plain.header,
        "the header frame decodes to the same header"
    );
    assert_eq!(scan.events.len(), plain.events.len());
    for (index, (got, want)) in scan.events.iter().zip(plain.events.iter()).enumerate() {
        assert_eq!(
            got.to_json(),
            want.to_json(),
            "event {index} differs between the zstd and the plain scan"
        );
        assert_eq!(got.seq.get(), index as u64, "seq stays contiguous from 0");
    }
    assert_eq!(scan.inherited_event_count, plain.inherited_event_count);
    assert_eq!(scan.inherited_event_count, 0);
    assert_eq!(
        scan.truncate_to, None,
        "a clean zstd log has nothing to truncate"
    );
    assert!(scan.recovered_tail.is_empty());
    assert_eq!(
        scan.committed_bytes,
        bytes.len() as u64,
        "committed bytes cover every complete frame"
    );

    // 单帧事件帧（一批一个帧）与多帧拼接读出来的结果相同。
    let one_frame = zstd_log(&header, &[event_lines(&rows)]);
    let scan = read_zstd_log(&one_frame, path()).expect("one batch in one frame");
    assert_eq!(scan.events.len(), 3);
    assert_eq!(scan.committed_bytes, one_frame.len() as u64);
}

/// 每个帧独立可解码（单独拿一个帧就能解出它那一批明文），且带内容校验和（描述符的 ChecksumFlag 位）。
fn each_frame_decodes_on_its_own_and_carries_a_checksum() {
    let header = fixed_header("s-zstd", Some("/dsh/workspace"), false);
    let header_line = header_line(&header);
    let batch = event_lines(&events());
    let header_frame = compress_frame(header_line.as_bytes()).expect("a header frame");
    let event_frame = compress_frame(batch.as_bytes()).expect("an event frame");

    // 独立可解码：只给这一个帧，解出来的就是它那一批明文。
    assert_eq!(
        decompress_frame(&header_frame, path()).expect("the header frame decodes alone"),
        header_line.as_bytes()
    );
    assert_eq!(
        decompress_frame(&event_frame, path()).expect("the event frame decodes alone"),
        batch.as_bytes()
    );

    // 内容校验和：描述符 bit 2（`ZSTD_c_checksumFlag = 1`）在两个帧上都开着。
    assert_eq!(
        header_frame[4] & 0x04,
        0x04,
        "the header frame carries a content checksum"
    );
    assert_eq!(
        event_frame[4] & 0x04,
        0x04,
        "the event frame carries a content checksum"
    );

    // 每个帧都是独立的 zstd 帧（一个帧串里数出 2 个结构完整的帧）。
    let mut bytes = header_frame.clone();
    bytes.extend_from_slice(&event_frame);
    let scan = scan_zstd_frames(&bytes).expect("two independent frames back to back");
    assert_eq!(scan.frames.len(), 2);
    assert_eq!(scan.frames[0].end, header_frame.len());

    // 事件帧不依赖 header 帧的解码状态：把事件帧放到最前面单解也照样读得出（独立性不是顺序给的）。
    assert_eq!(
        decompress_frame(&event_frame, path()).expect("still decodes alone"),
        batch.as_bytes()
    );
}

/// 压缩档缺省 = `Zstd`（§6.3）：配置缺省写 `.jsonl.zstd`，不压缩档要显式选。
fn compression_defaults_to_zstd() {
    assert_eq!(
        JsonlCompression::default(),
        JsonlCompression::Zstd,
        "the default JSONL encoding is zstd (TS DEFAULT_COMPRESSION)"
    );
    assert_eq!(DEFAULT_COMPRESSION, JsonlCompression::Zstd);
    assert_eq!(JsonlCompression::default().log_suffix(), ".jsonl.zstd");
    assert_eq!(JsonlCompression::None.log_suffix(), ".jsonl");
    assert_eq!(
        JsonlCompression::default().other(),
        JsonlCompression::None,
        "the opposite encoding of the default is the plain one"
    );
    assert_eq!(
        generation_log_filename(4, JsonlCompression::default()),
        "session.v4.jsonl.zstd"
    );
    let id = SessionId::new("s-zstd").expect("session id");
    let path = current_log_path(
        Path::new("/var/lib/dsh/sessions"),
        Some("/dsh/workspace"),
        &id,
        JsonlCompression::default(),
    )
    .expect("current log path");
    assert_eq!(
        path,
        Path::new("/var/lib/dsh/sessions/--dsh-workspace--/s-zstd/session.v4.jsonl.zstd")
    );
    assert_eq!(
        path,
        current_log_path(
            Path::new("/var/lib/dsh/sessions"),
            Some("/dsh/workspace"),
            &id,
            JsonlCompression::Zstd,
        )
        .expect("explicit zstd path")
    );
}

/// 同一会话目录里两种后缀都叫当前世代 → `session.format_unsupported`，消息点名「另一个编码」那个文件
/// （§5.12 第 1 步的特例）。
///
/// 这一条走的是**真目录**：把两个文件落盘、列出目录项、再交给世代分类（与实现里的调用顺序一致）。
fn both_suffixes_naming_the_current_generation_are_refused() {
    let dir = std::env::temp_dir().join(format!(
        "dsh-core-p102-b9-both-suffixes-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("the temp session directory");
    let plain = dir.join("session.v4.jsonl");
    let zstd = dir.join("session.v4.jsonl.zstd");
    std::fs::write(&plain, b"").expect("write the plain generation");
    std::fs::write(&zstd, b"").expect("write the zstd generation");

    let entries: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
        .expect("list the session directory")
        .map(|entry| entry.expect("a directory entry").path())
        .collect();
    // 配置不压缩档：另一个编码（zstd）的 v4 就是被点名的那个文件。
    let err = classify_generation(&dir, &entries, JsonlCompression::None)
        .expect_err("two current artifacts are refused");
    expect_error(
        &err,
        ErrorCode::FormatUnsupported,
        &[
            "other physical encoding",
            "only one physical encoding",
            "session.v4.jsonl.zstd",
        ],
    );
    assert!(err.message().contains(&zstd.display().to_string()));
    assert!(
        !err.message().contains(&format!("{}\"", plain.display())),
        "the refusal names the opposite artifact, not the configured one"
    );
    // 配置 zstd：被点名的是不压缩档那个（同一个判定，只换配置）。
    let err = classify_generation(&dir, &entries, JsonlCompression::Zstd)
        .expect_err("two current artifacts are refused");
    expect_error(
        &err,
        ErrorCode::FormatUnsupported,
        &[
            "other physical encoding",
            "only one physical encoding",
            "session.v4.jsonl",
        ],
    );
    assert!(err.message().contains(&plain.display().to_string()));

    // 拿掉那个「另一个编码」的文件之后同一个目录就是可读的。
    std::fs::remove_file(&zstd).expect("drop the zstd generation");
    let entries: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
        .expect("list the session directory")
        .map(|entry| entry.expect("a directory entry").path())
        .collect();
    let selected = classify_generation(&dir, &entries, JsonlCompression::None)
        .expect("one suffix is fine")
        .expect("a generation");
    assert_eq!(selected.compression, JsonlCompression::None);
    std::fs::remove_dir_all(&dir).expect("clean up the temp session directory");
}

/// 行扫描的规则只有一份：同一批坏日志，zstd 档与不压缩档给同一个码。
///
/// 三条：`seq` 跳号（`seq_gap`）、seeded 头缺继承标记（`inherited_cut`）、未知事件类型没有
/// `ignorable`（`unknown_event_type`）。坏行之后有 `turn/end` 时才报它自己的码（中段损坏）；
/// 没有 `turn/end` 的坏行在是否压缩两档里都不是「静默截断」的同一件事（不压缩档截到坏行前；
/// zstd 档因为坏行落在**完整帧**里 → `log_corrupt`，见 p102_b8）。
fn the_shared_reader_rules_apply_through_the_frames() {
    // 1) seq 跳号：seq 0 之后直接 seq 2（缺 seq 1），后面还有一个能解析的 `turn/end` → 报 `seq_gap`。
    let header = fixed_header("s-zstd", Some("/dsh/workspace"), false);
    let gap = format!(
        "{}{}{}",
        custom_row(
            &json!({ "type": "turn/start", "seq": 0, "time": 1_766_534_400_000u64, "data": { "turn": 1 } })
        ),
        custom_row(
            &json!({ "type": "step/start", "seq": 2, "time": 1_766_534_400_001u64, "data": { "turn": 1, "step": 1 } })
        ),
        custom_row(
            &json!({ "type": "turn/end", "seq": 1, "time": 1_766_534_400_002u64,
            "data": { "turn": 1, "reason": { "kind": "completed" } } })
        ),
    );
    let bytes = zstd_log(&header, std::slice::from_ref(&gap));
    let err = read_zstd_log(&bytes, path()).expect_err("a seq gap refuses through the frames");
    expect_error(
        &err,
        ErrorCode::SeqGap,
        &["has seq 2", "expected 1", "contiguous from 0"],
    );
    // 同一份坏日志按不压缩档扫描给同一个码（规则确实只有一份）。
    let mut plain = header_line(&header).into_bytes();
    plain.extend_from_slice(gap.as_bytes());
    let plain_err = scan_plain_log(&plain, path()).expect_err("the plain scan refuses too");
    assert_eq!(err.code(), plain_err.code());
    assert!(plain_err.message().contains("has seq 2"));

    // 2) 继承切点：seeded 头没有 `session/end-seed{inherited:true}`。
    let seeded = fixed_header("s-zstd", Some("/dsh/workspace"), true);
    let bytes = zstd_log(
        &seeded,
        &[event_lines(&[support::user_event(0, "m-0", "hello")])],
    );
    let err = read_zstd_log(&bytes, path()).expect_err("a seeded log without a marker");
    expect_error(
        &err,
        ErrorCode::InheritedCut,
        &[
            "seeded session lacks an inherited end-seed marker",
            "isSeeded true",
        ],
    );

    // 3) 未知事件类型且没有 `ignorable`（后面跟一个能解析的 `turn/end` → 报它自己的码）。
    let unknown = format!(
        "{}{}",
        custom_row(&json!({
            "type": "plugin:demo/unknown",
            "seq": 0,
            "time": 1_766_534_400_000u64,
            "data": {},
        })),
        custom_row(
            &json!({ "type": "turn/end", "seq": 1, "time": 1_766_534_400_001u64,
            "data": { "turn": 1, "reason": { "kind": "completed" } } })
        ),
    );
    let bytes = zstd_log(&header, &[unknown]);
    let err =
        read_zstd_log(&bytes, path()).expect_err("an unknown type refuses through the frames");
    assert_eq!(err.code(), ErrorCode::UnknownEventType);
    assert!(
        err.message().contains("plugin:demo/unknown"),
        "the message names the unknown type: {}",
        err.message()
    );

    // 正例：同一批规则在 zstd 下放行的地方也一样 —— `ignorable: true` 的未知类型读得回。
    let bytes = zstd_log(
        &header,
        &[custom_row(&json!({
            "type": "plugin:demo/unknown",
            "seq": 0,
            "time": 1_766_534_400_000u64,
            "data": {},
            "ignorable": true,
        }))],
    );
    let scan = read_zstd_log(&bytes, path()).expect("an ignorable unknown type is kept");
    assert_eq!(scan.events.len(), 1);
    assert_eq!(scan.events[0].type_name(), "plugin:demo/unknown");

    // seeded 头 + 继承标记：切点等于标记的 seq（与不压缩档同一口径）。
    let seeded_events = [
        support::user_event(0, "m-0", "hello"),
        json!({ "type": "session/end-seed", "seq": 1, "time": 1_766_534_400_001u64, "data": { "inherited": true } }),
        support::user_event(2, "m-1", "again"),
    ];
    let seeded_log = zstd_log(&seeded, &[event_lines(&seeded_events)]);
    let scan = read_zstd_log(&seeded_log, path()).expect("a seeded zstd log with a marker");
    assert_eq!(scan.inherited_event_count, 1);
    assert_eq!(scan.events.len(), 3);
    let plain_scan = scan_plain_log(&log_bytes(&seeded, &seeded_events), path())
        .expect("the same log as plain bytes");
    assert_eq!(scan.inherited_event_count, plain_scan.inherited_event_count);
    assert_eq!(scan.events.len(), plain_scan.events.len());
}

/// 解压上限（`MAX_FRAME_PLAINTEXT_BYTES` = 64 MiB / 帧，P1-02 的加固项）：超限的**完整帧** →
/// `session.log_corrupt`（消息带路径 + 帧偏移 + 上限值）；**撕裂帧**同样受限，但只丢那一段恢复出来的
/// 明文 —— 前面的完整帧照读，不因超限判坏。
fn a_frame_over_the_per_frame_plaintext_limit_is_refused() {
    use dsh_core::session_persistence_jsonl::zstd::{decompress_prefix, MAX_FRAME_PLAINTEXT_BYTES};

    let header = fixed_header("s-zstd", Some("/dsh/workspace"), false);
    let header_frame = compress_frame(header_line(&header).as_bytes()).expect("a header frame");
    let event_frame =
        compress_frame(event_lines(&events()[..1]).as_bytes()).expect("an event frame");

    // 上限是「超过才拒」：恰好 64 MiB 的一帧照常解出来（正例不空转）。
    let exact = vec![b'x'; MAX_FRAME_PLAINTEXT_BYTES];
    let exact_frame = compress_frame(&exact).expect("a frame at the limit");
    assert!(
        exact_frame.len() < 64 * 1024,
        "the fixture is a real decompression bomb: {} bytes of frame, {} bytes of plaintext",
        exact_frame.len(),
        MAX_FRAME_PLAINTEXT_BYTES
    );
    assert_eq!(
        decompress_frame(&exact_frame, path()).expect("a frame exactly at the limit still decodes"),
        exact,
        "the limit only refuses frames that exceed it"
    );
    drop(exact);

    // 超上限 1 字节的完整帧 → 拒帧：`session.log_corrupt`，消息带路径 + 帧偏移 + 上限值。
    let over = vec![b'x'; MAX_FRAME_PLAINTEXT_BYTES + 1];
    let over_frame = compress_frame(&over).expect("a frame over the limit");
    drop(over);
    let err = decompress_frame(&over_frame, path()).expect_err("an over-limit frame is refused");
    expect_error(
        &err,
        ErrorCode::LogCorrupt,
        &[
            "does not decode",
            &format!("{MAX_FRAME_PLAINTEXT_BYTES}-byte (64 MiB) per-frame limit"),
        ],
    );
    let mut bytes = header_frame.clone();
    bytes.extend_from_slice(&event_frame);
    bytes.extend_from_slice(&over_frame);
    let err = read_zstd_log(&bytes, path()).expect_err("the read path refuses an over-limit frame");
    expect_error(
        &err,
        ErrorCode::LogCorrupt,
        &[
            "session.v4.jsonl.zstd",
            &format!(
                "frame at byte {} does not decode",
                header_frame.len() + event_frame.len()
            ),
            &format!("{MAX_FRAME_PLAINTEXT_BYTES}"),
            "per-frame limit",
        ],
    );

    // 撕裂帧：解出的前缀超限 → 那一段整段丢弃（`decompress_prefix` 回空），但**前面的完整帧不判坏**。
    let bomb = vec![b'x'; MAX_FRAME_PLAINTEXT_BYTES * 2];
    let bomb_frame = compress_frame(&bomb).expect("a bigger decompression bomb");
    drop(bomb);
    let torn_at = bomb_frame.len() * 7 / 10;
    let torn = &bomb_frame[..torn_at];
    assert!(
        decompress_prefix(torn).is_empty(),
        "a torn frame whose prefix decodes past the limit is dropped whole"
    );
    let mut bytes = header_frame.clone();
    bytes.extend_from_slice(&event_frame);
    bytes.extend_from_slice(torn);
    let scan = read_zstd_log(&bytes, path())
        .expect("the complete frames before the torn one still read back");
    assert_eq!(
        scan.events.len(),
        1,
        "the event in the complete frame before the torn one survives"
    );
    assert_eq!(
        scan.truncate_to,
        Some((header_frame.len() + event_frame.len()) as u64),
        "the write path truncates at the torn frame, not at the header"
    );
    assert!(
        scan.recovered_tail.is_empty(),
        "nothing was recovered from a dropped prefix"
    );
}

/// P102-B9 的具名用例（docs/parity-p1.md §9 的 P102 组编号）：逐条跑本文件的分项断言
/// （分项函数留着，红了能直接点名是哪一段）。
#[test]
fn p102_b9_zstd_roundtrip() {
    a_zstd_log_round_trips_like_the_plain_scan();
    each_frame_decodes_on_its_own_and_carries_a_checksum();
    compression_defaults_to_zstd();
    both_suffixes_naming_the_current_generation_are_refused();
    the_shared_reader_rules_apply_through_the_frames();
    a_frame_over_the_per_frame_plaintext_limit_is_refused();
}
