//! zstd 档（方案 §5.7 / §4.3 D-P1-02-03）：独立 zstd 帧串的结构扫描（纯字节）、帧编解码
//! （每帧独立可解码 + 内容校验和）、撕裂帧的 flush 点恢复，以及把明文喂给 T2 的同一套行扫描器。
//!
//! 基线 deepseek-harness `e018ed8` 的 `session-persistence-jsonl/src/zstd.ts`
//! （`scanZstdFrames` / `compressZstdFrame` / `decompressZstdFrame` / `decompressZstdPrefix`）
//! 与 `src/index.ts` 的 `readZstdPrefix` / `assertZstdHeaderFrame`。
//!
//! 三块分工：
//! - **结构扫描**（[`scan_zstd_frames`]）自己写，**纯字节操作**：magic (`0xFD2FB528` 小端) → 帧头描述符
//!   （保留位必须 0；ContentSizeFlag / SingleSegment / ChecksumFlag / DictionaryID 各取值）→ 块头
//!   （3 字节：last / type / size；type 3 保留 → 拒；RLE 块负载 1 字节）→ 校验和（4 字节，若标志位）。
//!   EOF 断在帧中 → 该帧起点记 [`ZstdFrameScan::torn_start`]，前面的帧照用；结构非法 → [`ZstdFrameDefect`]。
//! - **编解码**用 `zstd` crate（依赖面只加这一个，见 `scripts/check-deps.sh`）：每帧独立可解码、带内容校验和
//!   （`ZSTD_c_checksumFlag = 1`）；帧的 content size 写不写都行（解码方不依赖它）。
//! - **行扫描不重写**：完整帧与撕裂帧恢复出的明文一起喂 [`scan_plain_log`]（seq 连续、撕裂尾、中段损坏、
//!   继承切点、关系账本只有一份规则）。**完整帧**拼起来的明文必须以记录边界结束（TS 的
//!   `assertCompleteFramesEndOnRecord`：记录可以跨帧，但完整帧的末尾不能留半个记录 → 判损坏）。
//!
//! 帧扫描的错误是 `session.log_corrupt`（消息带路径 + 出错的字节偏移，§6.6 的「路径 + 规则 + 期望值」）；
//! 行扫描的码原样传播（与不压缩档同一套拒）。
//!
//! 解压**有内存上限**（[`MAX_FRAME_PLAINTEXT_BYTES`] = 64 MiB / 帧）：这是加固项、不是对齐缺口
//! （上游 `zstdDecompress` 不看输出大小）。超限的完整帧判 `session.log_corrupt`（消息带路径 +
//! 帧偏移 + 上限值）；撕裂帧同样受限，但只丢那一段恢复出来的明文，前面的完整帧照读。

use std::fmt;
use std::io::Write;
use std::path::Path;

use zstd::zstd_safe;

use crate::error::{DshError, ErrorCode};
use crate::session::{SessionEvent, SessionHeader};

use super::scan::scan_plain_log;

/// zstd 帧魔数（`0xFD2FB528`，小端落盘成 `28 B5 2F FD`）。
pub const ZSTD_MAGIC: u32 = 0xFD2F_B528;

/// 每帧明文上限（64 MiB，P1-02 加固项）：一帧解出来的明文字节数超过它就拒帧。
///
/// **不是对齐缺口**：上游 `e018ed8` 的 `zstdDecompress` 没有输出上限（不传 `maxOutputLength`），
/// 一个捏造的小帧能把解码方的内存吃光。我们给自己的解码器加一道闸：
///
/// - **完整帧**超限 → `session.log_corrupt`（消息带路径 + 帧偏移 + 本上限值）；
/// - **撕裂帧**（[`decompress_prefix`]）同样受限，超限只丢那一段恢复出来的明文 —— 前面的完整帧
///   各自独立解码，不因此判坏。
pub const MAX_FRAME_PLAINTEXT_BYTES: usize = 64 * 1024 * 1024;

/// 一个结构完整的 zstd 帧在字节串里的区间（`start` 含、`end` 不含）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZstdFrameRange {
    /// 帧起点（含）。
    pub start: usize,
    /// 帧终点（不含）。
    pub end: usize,
}

/// 帧串的结构扫描结果（[`scan_zstd_frames`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZstdFrameScan {
    /// 结构完整的帧（文件顺序）。
    pub frames: Vec<ZstdFrameRange>,
    /// EOF 断在帧中时，该帧的起点（撕裂帧的边界；没有撕裂帧是 `None`）。
    pub torn_start: Option<usize>,
}

/// 帧结构缺陷（扫描只看结构、不解内容；这些一律是 `session.log_corrupt`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZstdFrameDefect {
    /// 帧起点的 4 字节不是 zstd 魔数。
    InvalidMagic {
        /// 出错帧的起点偏移。
        offset: usize,
    },
    /// 帧头描述符的保留位（`0x18`）非 0。
    ReservedFrameHeaderBit {
        /// 描述符字节的偏移。
        offset: usize,
    },
    /// 块类型 3（保留）。
    ReservedBlockType {
        /// 块头的偏移。
        offset: usize,
    },
}

impl fmt::Display for ZstdFrameDefect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMagic { offset } => write!(
                f,
                "corrupt Zstandard session log: invalid frame magic at byte {offset}"
            ),
            Self::ReservedFrameHeaderBit { offset } => write!(
                f,
                "corrupt Zstandard session log: reserved frame-header bit at byte {offset}"
            ),
            Self::ReservedBlockType { offset } => write!(
                f,
                "corrupt Zstandard session log: reserved block type at byte {offset}"
            ),
        }
    }
}

impl std::error::Error for ZstdFrameDefect {}

/// 一次 zstd 档读回的结果（§5.7）：完整帧的明文与撕裂帧恢复出的完整记录。
#[derive(Debug, Clone)]
pub struct ZstdLogScan {
    /// header 帧解出的会话头。
    pub header: SessionHeader,
    /// 连续解码出来的事件前缀（`seq` 从 0 起连续）；**含**从撕裂帧恢复出的完整记录。
    pub events: Vec<SessionEvent>,
    /// 完整帧占的字节数（无撕裂帧时 = 文件长度）；写前截断的偏移就是它。
    pub committed_bytes: u64,
    /// 撕裂帧的起点（写路径先 `truncate` 到这里再重写恢复出的记录）；没有撕裂帧是 `None`。
    pub truncate_to: Option<u64>,
    /// 从撕裂帧的 flush 点恢复出的完整事件（`events` 的后缀；写路径截断后要重新写它们）。
    pub recovered_tail: Vec<SessionEvent>,
    /// 继承切点 = 最后一个 `data.inherited == true` 的 `session/end-seed` 的 `seq`（无标记 = 0）。
    pub inherited_event_count: u64,
}

fn log_corrupt(path: &Path, detail: impl AsRef<str>) -> DshError {
    DshError::new(
        ErrorCode::LogCorrupt,
        format!(r#"session log "{}": {}"#, path.display(), detail.as_ref()),
    )
}

fn decode_failure(operation: &str, cause: impl fmt::Display) -> DshError {
    DshError::new(
        ErrorCode::PersistenceIo,
        format!("session persistence io \"{operation}\": zstd frame {operation} failed: {cause}"),
    )
}

/// 帧串的结构扫描（TS 的 `scanZstdFrames`）：不解内容，只走帧结构。
///
/// 顺序：magic → 帧头描述符（保留位 0x18 == 0）→ 帧头剩余字节（Window_Descriptor / Dictionary_ID /
/// Frame_Content_Size，按标志位定长度）→ 块头（3 字节：last / type / size；type 3 保留 → 拒；RLE 块负载
/// 1 字节）→ 校验和（4 字节，若 ChecksumFlag）。EOF 落在任何一处 → 该帧起点记 `torn_start` 并停止扫描
/// （前面的帧照用）；结构非法 → [`ZstdFrameDefect`]。
///
/// # Errors
///
/// 三条结构缺陷：magic 错、帧头描述符保留位非 0、保留块类型 3。
pub fn scan_zstd_frames(bytes: &[u8]) -> Result<ZstdFrameScan, ZstdFrameDefect> {
    let mut frames: Vec<ZstdFrameRange> = Vec::new();
    let mut offset = 0usize;
    while offset < bytes.len() {
        let start = offset;
        if bytes.len() - offset < 4 {
            return Ok(ZstdFrameScan {
                frames,
                torn_start: Some(start),
            });
        }
        let magic = u32::from_le_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]);
        if magic != ZSTD_MAGIC {
            return Err(ZstdFrameDefect::InvalidMagic { offset });
        }
        offset += 4;
        if offset == bytes.len() {
            return Ok(ZstdFrameScan {
                frames,
                torn_start: Some(start),
            });
        }
        let descriptor = bytes[offset];
        offset += 1;
        if descriptor & 0x18 != 0 {
            return Err(ZstdFrameDefect::ReservedFrameHeaderBit { offset: offset - 1 });
        }
        let content_size_flag = descriptor >> 6;
        let single_segment = descriptor & 0x20 != 0;
        let checksum = descriptor & 0x04 != 0;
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
        let remaining_header_bytes =
            usize::from(!single_segment) + dictionary_bytes + content_size_bytes;
        if bytes.len() - offset < remaining_header_bytes {
            return Ok(ZstdFrameScan {
                frames,
                torn_start: Some(start),
            });
        }
        offset += remaining_header_bytes;

        loop {
            if bytes.len() - offset < 3 {
                return Ok(ZstdFrameScan {
                    frames,
                    torn_start: Some(start),
                });
            }
            let block_header = u32::from(bytes[offset])
                | (u32::from(bytes[offset + 1]) << 8)
                | (u32::from(bytes[offset + 2]) << 16);
            offset += 3;
            let last_block = block_header & 0x1 != 0;
            let block_type = (block_header >> 1) & 0x3;
            let block_size = block_header >> 3;
            if block_type == 0x3 {
                return Err(ZstdFrameDefect::ReservedBlockType { offset: offset - 3 });
            }
            // RLE 块的负载恒为 1 字节（块头里的 size 是解出后的重复长度，不是占用字节数）。
            let payload_bytes = if block_type == 0x1 {
                1
            } else {
                block_size as usize
            };
            if bytes.len() - offset < payload_bytes {
                return Ok(ZstdFrameScan {
                    frames,
                    torn_start: Some(start),
                });
            }
            offset += payload_bytes;
            if last_block {
                break;
            }
        }

        if checksum {
            if bytes.len() - offset < 4 {
                return Ok(ZstdFrameScan {
                    frames,
                    torn_start: Some(start),
                });
            }
            offset += 4;
        }
        frames.push(ZstdFrameRange { start, end: offset });
    }
    Ok(ZstdFrameScan {
        frames,
        torn_start: None,
    })
}

/// 压缩一个独立可解码、带内容校验和的 zstd 帧（TS 的 `compressZstdFrame`）。
///
/// 一个 header 行或一批事件行一个帧（`ZSTD_c_checksumFlag = 1`；帧的 content size 写不写都行）。
/// 写路径（T5）按帧追加，每帧写完 fsync；失败回滚到写入前的长度。
///
/// # Errors
///
/// `session.persistence_io`：编码器建不起来 / 编码失败（实际只在内存分配失败一档发生）。
pub fn compress_frame(plaintext: &[u8]) -> Result<Vec<u8>, DshError> {
    let mut encoder = zstd::stream::Encoder::new(Vec::new(), zstd::DEFAULT_COMPRESSION_LEVEL)
        .map_err(|err| decode_failure("encode", err))?;
    encoder
        .include_checksum(true)
        .map_err(|err| decode_failure("encode", err))?;
    encoder
        .write_all(plaintext)
        .map_err(|err| decode_failure("encode", err))?;
    encoder
        .finish()
        .map_err(|err| decode_failure("encode", err))
}

/// 解一个**结构完整**的帧（校验和由 zstd 库校；content size 不可依赖）。
///
/// # Errors
///
/// `session.log_corrupt`：帧内容解不出来（含校验和不符）/ 帧没走完 / 帧后有剩余字节。
pub fn decompress_frame(frame: &[u8], path: &Path) -> Result<Vec<u8>, DshError> {
    decode_one_frame(frame)
        .map_err(|detail| log_corrupt(path, format!("Zstandard frame does not decode: {detail}")))
}

/// 解一个完整帧的解码细节（不带路径；调用点按 §6.6 包成 `session.log_corrupt` 并带路径 / 帧偏移）。
fn decode_one_frame(frame: &[u8]) -> Result<Vec<u8>, String> {
    let (plaintext, complete, consumed) = stream_decompress(frame)?;
    if !complete {
        return Err("the frame ends before it was decoded".to_string());
    }
    if consumed < frame.len() {
        return Err(format!(
            "the frame carries {} trailing byte(s) after its end",
            frame.len() - consumed
        ));
    }
    Ok(plaintext)
}

/// 撕裂帧的明文恢复（TS 的 `decompressZstdPrefix`，`ZSTD_e_flush` 同义）：把可用字节尽量解成明文，
/// 不等帧结束、不等校验和。
///
/// 只给**已知不完整的帧**用（调用方先由 [`scan_zstd_frames`] 定下 `torn_start`）。解码器报错时
/// 整段丢弃（与 TS 的 `catch` → 空明文同口径）：前面的完整帧仍然可读。
///
/// 明文超过 [`MAX_FRAME_PLAINTEXT_BYTES`] 时同样整段丢弃（返回空明文）：撕裂帧这一段不可信，
/// 但**前面的完整帧不因此判坏** —— 它们各自独立解码，结果不受这里影响。
pub fn decompress_prefix(bytes: &[u8]) -> Vec<u8> {
    match stream_decompress(bytes) {
        Ok((plaintext, _, _)) => plaintext,
        Err(_) => Vec::new(),
    }
}

/// 流式解一段 zstd 输入：返回（已解出的明文，帧是否走完，吃掉的输入字节）。
///
/// 输入耗尽而帧没走完（撕裂帧）不算错 —— 这正是「解到 flush 点为止」那一档；解码器自己报错
/// （校验和不符 / 帧结构非法 / 无进展）才是 `Err`。
///
/// 明文累加到 [`MAX_FRAME_PLAINTEXT_BYTES`] 就停手：超限是 `Err`（调用点按 `session.log_corrupt`
/// 包上路径 + 帧偏移），上限之外的字节不会被加进 `Vec`。
fn stream_decompress(input: &[u8]) -> Result<(Vec<u8>, bool, usize), String> {
    let mut dctx = zstd_safe::DCtx::create();
    let mut in_buffer = zstd_safe::InBuffer::around(input);
    let mut plaintext: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let mut out_buffer = zstd_safe::OutBuffer::around(&mut chunk[..]);
        let before = in_buffer.pos;
        let hint = dctx
            .decompress_stream(&mut out_buffer, &mut in_buffer)
            .map_err(|code| format!("zstd decoder error: {}", zstd_safe::get_error_name(code)))?;
        let produced = out_buffer.pos();
        if plaintext.len() + produced > MAX_FRAME_PLAINTEXT_BYTES {
            return Err(format!(
                "frame plaintext exceeds the {MAX_FRAME_PLAINTEXT_BYTES}-byte (64 MiB) per-frame limit"
            ));
        }
        plaintext.extend_from_slice(&chunk[..produced]);
        if hint == 0 {
            return Ok((plaintext, true, in_buffer.pos));
        }
        if in_buffer.pos == input.len() && produced == 0 {
            return Ok((plaintext, false, in_buffer.pos));
        }
        if in_buffer.pos == before && produced == 0 {
            return Err("zstd decoder made no progress on the frame".to_string());
        }
    }
}

/// 第一帧必须**正好是一行 header**（TS 的 `assertZstdHeaderFrame`）。
///
/// 全 crate 只有这一份正文：读回（[`read_zstd_log`]）与 `stat` / `list` 的 header 行读回
///（`surface::header_line`）都调它（T4 转来的 minor：两份正文会漂）。
///
/// # Errors
///
/// `session.log_corrupt`：第一帧的明文不是「一行、以换行结束、没有第二个换行」。
pub(crate) fn assert_header_frame(plaintext: &[u8], path: &Path) -> Result<(), DshError> {
    let exactly_one_line = !plaintext.is_empty()
        && plaintext.last() == Some(&b'\n')
        && !plaintext[..plaintext.len() - 1].contains(&b'\n');
    if !exactly_one_line {
        return Err(log_corrupt(
            path,
            "corrupt Zstandard session log: first frame is not exactly one header line",
        ));
    }
    Ok(())
}

/// 读回一份 zstd 档（TS 的 `readZstdPrefix`）：完整帧逐帧解码 → 明文喂 T2 的行扫描器 →
/// 撕裂帧恢复出的完整记录追加进同一份明文再扫一遍边界。
///
/// 边界规则（TS 的 `assertCompleteFramesEndOnRecord`）：**完整帧的明文（按帧序拼起来）必须全是已提交的
/// 完整记录** —— 完整帧的明文不以换行结束、或里面有解不出来的行 → `session.log_corrupt`（「complete frame
/// contains a torn JSONL record」），不会静默把半个记录算进前缀。记录本身可以跨两个完整帧（拼接后是一条整
/// 行），TS 的增量扫描器就是跨帧留片段、最后核一次边界。撕裂帧里已 flush 的完整记录是**真实已发出的事件**：
/// 它们进 `events`，同时记在 [`ZstdLogScan::recovered_tail`]，写路径截到 `torn_start` 后重新落盘。
///
/// # Errors
///
/// `session.log_corrupt`（帧结构 / 校验和 / 第一帧不是一行 header / 完整帧里有半条记录），以及
/// [`scan_plain_log`] 的同一套码（`session.format_unsupported`、`session.log_corrupt`、
/// `session.event_envelope`、`session.seq_gap`、`session.inherited_cut`、关系账本）。
pub fn read_zstd_log(bytes: &[u8], path: &Path) -> Result<ZstdLogScan, DshError> {
    let scan = scan_zstd_frames(bytes).map_err(|defect| log_corrupt(path, defect.to_string()))?;
    if scan.frames.is_empty() {
        return Err(log_corrupt(
            path,
            "empty or header-less Zstandard session log",
        ));
    }
    let mut complete_plaintext: Vec<u8> = Vec::new();
    for (index, frame) in scan.frames.iter().enumerate() {
        let decoded = decode_one_frame(&bytes[frame.start..frame.end]).map_err(|detail| {
            log_corrupt(
                path,
                format!(
                    "corrupt Zstandard session log: frame at byte {} does not decode: {detail}",
                    frame.start
                ),
            )
        })?;
        if index == 0 {
            assert_header_frame(&decoded, path)?;
        }
        complete_plaintext.extend_from_slice(&decoded);
    }
    let committed_bytes = scan.frames.last().map_or(0, |frame| frame.end as u64);
    let complete_len = complete_plaintext.len();
    let complete_ends_on_record = complete_plaintext.last() == Some(&b'\n');
    let mut plaintext = complete_plaintext;
    if let Some(torn_start) = scan.torn_start {
        let recovered = decompress_prefix(&bytes[torn_start..]);
        plaintext.extend_from_slice(&recovered);
    }
    let plain = scan_plain_log(&plaintext, path)?;
    if !complete_ends_on_record || plain.committed_bytes < complete_len as u64 {
        return Err(log_corrupt(
            path,
            "corrupt Zstandard session log: complete frame contains a torn JSONL record",
        ));
    }
    // 完整帧里的事件条数取自扫描器的行末偏移（不拿换行数 − 1 推：完整帧的明文可能被截在
    // 记录中间时那会更早报错，但坏行 / 残片会让换行数与会话事件数对不上）。
    let complete_events = plain
        .event_ends
        .iter()
        .take_while(|end| **end <= complete_len as u64)
        .count();
    let recovered_tail = plain.events[complete_events.min(plain.events.len())..].to_vec();
    Ok(ZstdLogScan {
        header: plain.header,
        events: plain.events,
        committed_bytes,
        truncate_to: scan.torn_start.map(|start| start as u64),
        recovered_tail,
        inherited_event_count: plain.inherited_event_count,
    })
}
