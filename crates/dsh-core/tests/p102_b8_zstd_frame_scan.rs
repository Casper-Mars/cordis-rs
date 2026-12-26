//! P1-02 / T3 · P102-B8：zstd 帧结构扫描（方案 §5.7 / §4.3 D-P1-02-03）。
//!
//! 结构扫描是**纯字节**的：magic `0xFD2FB528`（小端）→ 帧头描述符（保留位必须 0）→ 块头（last / type /
//! size；type 3 保留 → 拒）→ 校验和（4 字节，若标志位）。EOF 断在帧中 → 该帧起点记 `torn_start`。
//! 四条负例各一条：magic 错 / 描述符保留位非 0 / 保留块类型 3 / 内容校验和错（最后一条只有解码器能判）。
//! 另加两条读回边界：第一帧必须正好是一行 header；完整帧的明文必须以记录边界结束。
//! 一律带一条 RLE 块（type 1）的确定帧：块头里的 size 是解出后的长度、负载恒 1 字节（类型 1 的分支
//! 不能只靠 zstd 编码器碰巧不产出 RLE 块来「没测到」）。

mod support;

use std::path::Path;

use dsh_core::error::ErrorCode;
use dsh_core::session_persistence_jsonl::zstd::{
    decompress_frame, read_zstd_log, scan_zstd_frames, ZstdFrameDefect, ZstdFrameRange,
};
use serde_json::json;
use support::expect_error;
use support::p102::{
    event_lines, event_lines_from, fixed_header, header_line, zstd_frame, zstd_log,
};

fn path() -> &'static Path {
    Path::new("/var/lib/dsh/sessions/--dsh-workspace--/s-zstd/session.v4.jsonl.zstd")
}

fn events() -> Vec<serde_json::Value> {
    vec![
        json!({ "type": "turn/start", "seq": 0, "time": 1_766_534_400_000u64, "data": { "turn": 1 } }),
        json!({ "type": "step/start", "seq": 1, "time": 1_766_534_400_001u64, "data": { "turn": 1, "step": 1 } }),
        json!({ "type": "assistant/message", "seq": 2, "time": 1_766_534_400_002u64,
            "data": support::assistant_data(1, 1, "a-1", "done"), "surfaceOp": "append" }),
    ]
}

/// 帧头之后第一个块头的起点（帧头长度按 §5.7 的规则从描述符算；用例只用来定位要改坏的块头）。
fn first_block_offset(frame: &[u8]) -> usize {
    let descriptor = frame[4];
    let content_size_flag = descriptor >> 6;
    let single_segment = descriptor & 0x20 != 0;
    let dictionary_flag = descriptor & 0x03;
    let dictionary_bytes = if dictionary_flag == 3 {
        4
    } else {
        usize::from(dictionary_flag)
    };
    let content_size_bytes = if content_size_flag == 0 {
        if single_segment {
            1
        } else {
            0
        }
    } else {
        1usize << content_size_flag
    };
    5 + usize::from(!single_segment) + dictionary_bytes + content_size_bytes
}

/// 把块头的 24 位里的块类型（bit 1–2）改成 3（保留）。
fn reserve_block_type(frame: &[u8], at: usize) -> Vec<u8> {
    let mut bytes = frame.to_vec();
    let header =
        u32::from(bytes[at]) | (u32::from(bytes[at + 1]) << 8) | (u32::from(bytes[at + 2]) << 16);
    let reserved = (header & !0x6) | 0x6;
    bytes[at] = (reserved & 0xFF) as u8;
    bytes[at + 1] = ((reserved >> 8) & 0xFF) as u8;
    bytes[at + 2] = ((reserved >> 16) & 0xFF) as u8;
    bytes
}

/// 正例：帧串被按结构切成区间，起点 / 终点与每个帧的字节范围逐个相等；没有撕裂帧时 `torn_start` 为 `None`。
fn frame_ranges_follow_the_frame_structure() {
    let header = fixed_header("s-zstd", Some("/dsh/workspace"), false);
    let header_frame = zstd_frame(header_line(&header).as_bytes());
    let batch = event_lines(&events());
    let event_frame = zstd_frame(batch.as_bytes());
    let mut bytes = header_frame.clone();
    bytes.extend_from_slice(&event_frame);

    let scan = scan_zstd_frames(&bytes).expect("a structurally valid frame string");
    assert_eq!(scan.torn_start, None, "no frame is interrupted");
    assert_eq!(
        scan.frames,
        vec![
            ZstdFrameRange {
                start: 0,
                end: header_frame.len(),
            },
            ZstdFrameRange {
                start: header_frame.len(),
                end: bytes.len(),
            },
        ],
        "frame ranges are contiguous and cover the file"
    );

    // 三个帧（两批事件）：区间照样逐个被找到。
    let frames = zstd_log(
        &header,
        &[
            event_lines(&events()[..2]),
            event_lines_from(&events()[2..], 2),
        ],
    );
    let scan = scan_zstd_frames(&frames).expect("three frames");
    assert_eq!(scan.frames.len(), 3, "header frame + one frame per batch");
    assert_eq!(scan.frames[0].start, 0);
    assert_eq!(scan.frames[2].end, frames.len());
    for pair in scan.frames.windows(2) {
        assert_eq!(pair[0].end, pair[1].start, "frames are back to back");
    }

    // 空文件：没有帧也没有撕裂帧（读回路径另判「没有 header 帧」）。
    let empty = scan_zstd_frames(b"").expect("an empty byte string has no defect");
    assert_eq!(empty.frames.len(), 0);
    assert_eq!(empty.torn_start, None);
}

/// EOF 断在帧中：该帧起点记 `torn_start`，前面的帧照用（不判损坏）。
fn eof_inside_a_frame_names_its_torn_start() {
    let header = fixed_header("s-zstd", Some("/dsh/workspace"), false);
    let header_frame = zstd_frame(header_line(&header).as_bytes());
    let event_frame = zstd_frame(event_lines(&events()).as_bytes());
    let block_at = first_block_offset(&event_frame);

    // 从「只有 3 个魔数字节」到「只剩最后一个校验和字节缺失」：全部是 torn，不是损坏。
    let cuts = [
        1usize,
        3,
        4,
        5,
        block_at - 1,
        block_at,
        block_at + 1,
        block_at + 2,
        event_frame.len() - 1,
    ];
    for cut in cuts {
        let mut bytes = header_frame.clone();
        bytes.extend_from_slice(&event_frame[..cut]);
        let scan = scan_zstd_frames(&bytes).unwrap_or_else(|defect| {
            panic!("a truncated frame is torn, not a defect (cut {cut}): {defect}")
        });
        assert_eq!(
            scan.frames,
            vec![ZstdFrameRange {
                start: 0,
                end: header_frame.len(),
            }],
            "the complete header frame is kept (cut {cut})"
        );
        assert_eq!(
            scan.torn_start,
            Some(header_frame.len()),
            "the torn frame starts right after the last complete frame (cut {cut})"
        );
    }

    // 断在 header 帧自己里面：一帧都不剩，torn_start = 0。
    for cut in [1usize, 3, 4, 5, header_frame.len() - 1] {
        let scan =
            scan_zstd_frames(&header_frame[..cut]).expect("a torn header frame is not a defect");
        assert!(
            scan.frames.is_empty(),
            "no complete frame before the tear (cut {cut})"
        );
        assert_eq!(scan.torn_start, Some(0), "cut {cut}");
    }

    // 完整字节 = 没有撕裂帧。
    let mut bytes = header_frame.clone();
    bytes.extend_from_slice(&event_frame);
    let scan = scan_zstd_frames(&bytes).expect("complete frame string");
    assert_eq!(scan.frames.len(), 2);
    assert_eq!(scan.torn_start, None);
}

/// 负例一：magic 错（第一个帧 / 第二个帧 / 尾部垃圾各一条）→ `invalid frame magic at byte N`。
fn an_invalid_magic_is_refused() {
    let header = fixed_header("s-zstd", Some("/dsh/workspace"), false);
    let header_frame = zstd_frame(header_line(&header).as_bytes());
    let event_frame = zstd_frame(event_lines(&events()).as_bytes());

    let mut bytes = header_frame.clone();
    bytes.extend_from_slice(&event_frame);
    bytes[0] ^= 0xFF;
    let defect = scan_zstd_frames(&bytes).expect_err("a wrong magic is a defect");
    assert_eq!(defect, ZstdFrameDefect::InvalidMagic { offset: 0 });
    assert_eq!(
        defect.to_string(),
        "corrupt Zstandard session log: invalid frame magic at byte 0"
    );

    // 第二个帧的 magic 坏了：第一帧照收，第二个起点报错（偏移是那个帧的起点）。
    let mut bytes = header_frame.clone();
    bytes.extend_from_slice(&event_frame);
    bytes[header_frame.len() + 1] ^= 0x01;
    let defect = scan_zstd_frames(&bytes).expect_err("the second frame's magic is wrong");
    assert_eq!(
        defect,
        ZstdFrameDefect::InvalidMagic {
            offset: header_frame.len()
        }
    );

    // 完整帧之后 >= 4 字节的垃圾：不是 torn（EOF 断帧）而是 magic 错。
    let mut bytes = header_frame.clone();
    bytes.extend_from_slice(b"JUNK");
    let defect = scan_zstd_frames(&bytes).expect_err("garbage after a complete frame");
    assert_eq!(
        defect,
        ZstdFrameDefect::InvalidMagic {
            offset: header_frame.len()
        }
    );

    // 读回路径把缺陷包成 `session.log_corrupt`（消息带路径 + 字节偏移）。
    let mut bytes = header_frame.clone();
    bytes.extend_from_slice(&event_frame);
    bytes[0] ^= 0xFF;
    let err = read_zstd_log(&bytes, path()).expect_err("a wrong magic refuses the read");
    expect_error(
        &err,
        ErrorCode::LogCorrupt,
        &[
            "session.v4.jsonl.zstd",
            "corrupt Zstandard session log: invalid frame magic at byte 0",
        ],
    );
}

/// 负例二：帧头描述符的保留位（`0x18`）非 0 → `reserved frame-header bit at byte N`。
fn a_reserved_frame_header_bit_is_refused() {
    let header = fixed_header("s-zstd", Some("/dsh/workspace"), false);
    let header_frame = zstd_frame(header_line(&header).as_bytes());
    let event_frame = zstd_frame(event_lines(&events()).as_bytes());

    for bit in [0x08u8, 0x10u8] {
        let mut broken = event_frame.clone();
        broken[4] |= bit;
        let mut bytes = header_frame.clone();
        bytes.extend_from_slice(&broken);
        let defect = scan_zstd_frames(&bytes).expect_err("a reserved descriptor bit is a defect");
        assert_eq!(
            defect,
            ZstdFrameDefect::ReservedFrameHeaderBit {
                offset: header_frame.len() + 4
            },
            "the descriptor byte of the second frame"
        );
        assert_eq!(
            defect.to_string(),
            format!(
                "corrupt Zstandard session log: reserved frame-header bit at byte {}",
                header_frame.len() + 4
            )
        );
    }

    // 真帧的描述符不带保留位（正例不空转）。
    assert_eq!(
        scan_zstd_frames(&header_frame).expect("valid").frames.len(),
        1
    );
}

/// 负例三：保留块类型（type 3）→ `reserved block type at byte N`。
fn a_reserved_block_type_is_refused() {
    let header = fixed_header("s-zstd", Some("/dsh/workspace"), false);
    let header_frame = zstd_frame(header_line(&header).as_bytes());
    let event_frame = zstd_frame(event_lines(&events()).as_bytes());
    let block_at = first_block_offset(&event_frame);
    let broken = reserve_block_type(&event_frame, block_at);

    let mut bytes = header_frame.clone();
    bytes.extend_from_slice(&broken);
    let defect = scan_zstd_frames(&bytes).expect_err("block type 3 is reserved");
    assert_eq!(
        defect,
        ZstdFrameDefect::ReservedBlockType {
            offset: header_frame.len() + block_at
        },
        "the block header's own byte offset"
    );
    assert_eq!(
        defect.to_string(),
        format!(
            "corrupt Zstandard session log: reserved block type at byte {}",
            header_frame.len() + block_at
        )
    );
}

/// 负例四：内容校验和错 —— 结构扫描看不出来（它不看内容），解码器必须拒。
fn a_checksum_mismatch_is_refused_by_the_decoder() {
    let header = fixed_header("s-zstd", Some("/dsh/workspace"), false);
    let header_frame = zstd_frame(header_line(&header).as_bytes());
    let event_frame = zstd_frame(event_lines(&events()).as_bytes());

    // 末 4 字节是内容校验和（ZSTD_c_checksumFlag = 1）：翻一位。
    let mut broken = event_frame.clone();
    let last = broken.len() - 1;
    broken[last] ^= 0x01;

    // 结构扫描照收（它只走帧头 / 块头 / 校验和长度，不解内容）。
    let mut bytes = header_frame.clone();
    bytes.extend_from_slice(&broken);
    let scan = scan_zstd_frames(&bytes).expect("a bad checksum is structurally intact");
    assert_eq!(scan.frames.len(), 2, "the corrupted frame is still a frame");

    // 解码器拒：单帧解码与整份读回都报 `session.log_corrupt`。
    let err = decompress_frame(&broken, path()).expect_err("a bad checksum does not decode");
    expect_error(
        &err,
        ErrorCode::LogCorrupt,
        &["does not decode", "checksum"],
    );
    let err = read_zstd_log(&bytes, path()).expect_err("the read path refuses a bad checksum");
    expect_error(
        &err,
        ErrorCode::LogCorrupt,
        &[
            "session.v4.jsonl.zstd",
            &format!("frame at byte {} does not decode", header_frame.len()),
            "checksum",
        ],
    );

    // 未改坏的帧照样解得出（正例不空转）。
    assert_eq!(
        decompress_frame(&event_frame, path()).expect("the untouched frame decodes"),
        event_lines(&events()).into_bytes()
    );
}

/// 第一帧必须正好是一行 header（TS 的 `assertZstdHeaderFrame`）：两行 / 没有换行 / 没有完整帧都拒。
fn the_first_frame_must_be_exactly_one_header_line() {
    let header = fixed_header("s-zstd", Some("/dsh/workspace"), false);
    let line = header_line(&header);

    // (a) 第一帧里除了 header 行还有一条事件行。
    let mut two_lines = line.clone();
    two_lines.push_str(&event_lines(&events()[..1]));
    let err = read_zstd_log(&zstd_frame(two_lines.as_bytes()), path())
        .expect_err("the first frame must hold only the header line");
    expect_error(
        &err,
        ErrorCode::LogCorrupt,
        &["first frame is not exactly one header line"],
    );

    // (b) 第一帧的明文没有以换行结束。
    let trimmed = line.trim_end_matches('\n').to_string();
    let err = read_zstd_log(&zstd_frame(trimmed.as_bytes()), path()).expect_err("no newline");
    expect_error(
        &err,
        ErrorCode::LogCorrupt,
        &["first frame is not exactly one header line"],
    );

    // (c) 没有完整帧（整份文件只断在帧里）：空 / 无 header。
    let frame = zstd_frame(line.as_bytes());
    let err = read_zstd_log(&frame[..frame.len() - 1], path()).expect_err("a torn first frame");
    expect_error(
        &err,
        ErrorCode::LogCorrupt,
        &["empty or header-less Zstandard session log"],
    );
    let err = read_zstd_log(b"", path()).expect_err("an empty file");
    expect_error(
        &err,
        ErrorCode::LogCorrupt,
        &["empty or header-less Zstandard session log"],
    );

    // 正例：只一行 header 的第一帧读得回（只有 header、没有事件）。
    let scan = read_zstd_log(&zstd_frame(line.as_bytes()), path()).expect("header-only log");
    assert!(scan.events.is_empty());
    assert_eq!(scan.header.id.as_str(), "s-zstd");
}

/// 完整帧的明文必须以记录边界结束（TS 的 `assertCompleteFramesEndOnRecord`）：半个记录判损坏。
fn complete_frames_must_end_on_a_record_boundary() {
    let header = fixed_header("s-zstd", Some("/dsh/workspace"), false);
    let line = header_line(&header);
    let rows = event_lines(&events());
    let split = rows.find('\n').expect("at least one event row") - 5;

    // (a) 一条事件行被劈到两个**完整**帧里：记录跨帧照样拼得回来（完整帧拼起来的明文仍然落在
    //     记录边界上 —— TS 的 `SessionLogScanner` 就是跨帧留片段、最后核一次边界）。
    let mut bytes = zstd_frame(line.as_bytes());
    bytes.extend_from_slice(&zstd_frame(&rows.as_bytes()[..split]));
    bytes.extend_from_slice(&zstd_frame(&rows.as_bytes()[split..]));
    let scan = read_zstd_log(&bytes, path()).expect("a record may straddle two complete frames");
    assert_eq!(scan.events.len(), 3);
    assert_eq!(scan.truncate_to, None);

    // (b) 完整帧的明文**在记录中间就结束了**（最后一个帧没有以换行收尾）：半个记录 → 判损坏。
    let mut bytes = zstd_frame(line.as_bytes());
    bytes.extend_from_slice(&zstd_frame(b"{not json}\n"));
    let err = read_zstd_log(&bytes, path()).expect_err("an unparsable row inside a complete frame");
    expect_error(
        &err,
        ErrorCode::LogCorrupt,
        &["complete frame contains a torn JSONL record"],
    );

    // (b') 最后一个完整帧停在半条记录上（没有换行）→ 同样是完整帧没落在记录边界上。
    let mut bytes = zstd_frame(line.as_bytes());
    bytes.extend_from_slice(&zstd_frame(&rows.as_bytes()[..split]));
    let err = read_zstd_log(&bytes, path()).expect_err("complete frames end mid-record");
    expect_error(
        &err,
        ErrorCode::LogCorrupt,
        &["complete frame contains a torn JSONL record"],
    );

    // (c) 坏行之后还有能解析的 `turn/end`：这不是半条记录，而是中段损坏（照 T2 的同一套规则拒）。
    let mut body = String::from("{not json}\n");
    let turn_end = [
        json!({ "type": "turn/end", "seq": 1, "time": 1_766_534_400_001u64,
        "data": { "turn": 1, "reason": { "kind": "completed" } } }),
    ];
    body.push_str(&event_lines_from(&turn_end, 1));
    let mut bytes = zstd_frame(line.as_bytes());
    bytes.extend_from_slice(&zstd_frame(body.as_bytes()));
    let err = read_zstd_log(&bytes, path()).expect_err("mid-log corruption is refused");
    expect_error(
        &err,
        ErrorCode::LogCorrupt,
        &["unparsable committed event at line 2"],
    );

    // (d) 正例：同一批事件按整行分批（每帧都以换行结束）就正常读回。
    let good = zstd_log(
        &header,
        &[
            event_lines(&events()[..2]),
            event_lines_from(&events()[2..], 2),
        ],
    );
    let scan = read_zstd_log(&good, path()).expect("records never straddle frames");
    assert_eq!(scan.events.len(), 3);
    assert_eq!(scan.truncate_to, None);
    assert_eq!(scan.committed_bytes, good.len() as u64);
}

/// RLE 块（块类型 1）的确定用例：块头里的 size 是**解出后的长度**、负载恒 1 字节 —— 手写一个只有 RLE 块的
/// 帧（不经过 crate 的编码器，编码器可能根本不产出 RLE 块），结构扫描与解码都必须走得通。
///
/// 帧字节：magic(4) + 描述符 0x00（无校验和 / 非 single-segment / 无 FCS 标志）+ 窗口描述符 1 字节 +
/// 块头 3 字节（last=1 · type=1 · size=3）+ 负载 1 字节 = 10 字节。块负载是字节 0x41 重复 3 次（"AAA"）。
fn rle_blocks_are_walked_deterministically() {
    let block_header: u32 = 1 | (1 << 1) | (3 << 3);
    let mut frame = vec![0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x00];
    frame.push((block_header & 0xFF) as u8);
    frame.push(((block_header >> 8) & 0xFF) as u8);
    frame.push(((block_header >> 16) & 0xFF) as u8);
    frame.push(b'A');
    assert_eq!(
        frame.len(),
        10,
        "magic + descriptor + window + block header + one RLE payload byte"
    );

    let scan = scan_zstd_frames(&frame).expect("an RLE block frame is structurally valid");
    assert_eq!(
        scan.frames,
        vec![ZstdFrameRange { start: 0, end: 10 }],
        "the RLE payload costs exactly one byte (not the block's decoded size)"
    );
    assert_eq!(scan.torn_start, None);

    // 解出来是「size 个重复字节」，不是 1 个字节。
    assert_eq!(
        decompress_frame(&frame, path()).expect("an RLE block decodes"),
        b"AAA".to_vec(),
        "block size 3 with an RLE payload of one byte decodes to three copies"
    );

    // 截掉那一个负载字节（只剩 9 字节）→ 撕裂帧，不是结构缺陷。
    let scan = scan_zstd_frames(&frame[..9]).expect("a torn RLE frame is torn, not a defect");
    assert!(scan.frames.is_empty());
    assert_eq!(scan.torn_start, Some(0));

    // 两个 RLE 帧背靠背：各自 10 字节，区间连续。
    let mut two = frame.clone();
    two.extend_from_slice(&frame);
    let scan = scan_zstd_frames(&two).expect("two RLE frames");
    assert_eq!(
        scan.frames,
        vec![
            ZstdFrameRange { start: 0, end: 10 },
            ZstdFrameRange { start: 10, end: 20 },
        ]
    );
}

/// P102-B8 的具名用例（docs/parity-p1.md §9 的 P102 组编号）：逐条跑本文件的分项断言
/// （分项函数留着，红了能直接点名是哪一段）。
#[test]
fn p102_b8_zstd_frame_scan() {
    frame_ranges_follow_the_frame_structure();
    rle_blocks_are_walked_deterministically();
    eof_inside_a_frame_names_its_torn_start();
    an_invalid_magic_is_refused();
    a_reserved_frame_header_bit_is_refused();
    a_reserved_block_type_is_refused();
    a_checksum_mismatch_is_refused_by_the_decoder();
    the_first_frame_must_be_exactly_one_header_line();
    complete_frames_must_end_on_a_record_boundary();
}
