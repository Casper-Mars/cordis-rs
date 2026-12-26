//! 路径布局（方案 §5.1 / D-P1-02）：`projectKey(cwd)`、`encodeSegment(id)`、251 截断、`_no-cwd`
//! 与两种后缀（`.jsonl` / `.jsonl.zstd`）。基线 deepseek-harness `e018ed8` 的
//! `session-persistence-jsonl/src/format.ts`（`encodeSegment` / `projectKey` / `projectDir` /
//! `sessionDir` / `generationLogFilename` / `parseGenerationLogFilename`）与
//! `session-format/src/filename.ts`（`sessionFormatLogFilename` / `parseSessionFormatLogFilename`）。
//!
//! 转义**按 UTF-16 码元**做（与 JS 的 `charCodeAt` 同口径）：非 BMP 字符（emoji）被拆成两个代理码元、
//! 各写一个 `~XXXX`，所以跨语言的路径逐字相同。转义后整段是纯 ASCII，因此 251 截断按字节与按
//! UTF-16 码元是同一个切点（TS 的 `slice(0, 251)`）。

use std::path::{Path, PathBuf};

use crate::error::{DshError, ErrorCode};
use crate::session::{SessionId, SESSION_FORMAT_VERSION};

/// `projectKey` 里 slug 的长度上限（`--` 包裹之前，§5.1）。
pub const MAX_PROJECT_KEY_LEN: usize = 251;

/// `header.cwd` 缺省时的项目目录名（§5.1）。
pub const NO_CWD_PROJECT_DIR: &str = "_no-cwd";

/// 物理编码（§6.3 `JsonlCompression`）：`.jsonl` 与 `.jsonl.zstd`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JsonlCompression {
    /// 不压缩档。
    None,
    /// zstd 档（TS 的默认档；帧结构与编解码见 [`super::zstd`]）。
    Zstd,
}

/// 缺省的物理编码（TS 的 `DEFAULT_COMPRESSION`）：**Zstd**（§6.3；配置成 `None` 时只写 `.jsonl`，
/// 读 / `stat` / `list` 也按它选世代 —— 目录里有另一编码的任一规范世代就拒，§5.8）。
pub const DEFAULT_COMPRESSION: JsonlCompression = JsonlCompression::Zstd;

impl Default for JsonlCompression {
    /// 缺省 = [`JsonlCompression::Zstd`]（与 TS 的 `DEFAULT_COMPRESSION` 同口径）。
    fn default() -> Self {
        DEFAULT_COMPRESSION
    }
}

impl JsonlCompression {
    /// 文件名的后缀（TS 的 `logSuffix`）：`.jsonl` / `.jsonl.zstd`。
    pub const fn log_suffix(self) -> &'static str {
        match self {
            Self::None => ".jsonl",
            Self::Zstd => ".jsonl.zstd",
        }
    }

    /// 世代文件名里额外的压缩后缀（TS 的 `compressionSuffix`）：`""` / `".zstd"`。
    pub const fn compression_suffix(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Zstd => ".zstd",
        }
    }

    /// 另一种物理编码（TS 的 `oppositeCompression`；「另一编码有任一规范世代即拒」那条拒绝面用它）。
    pub const fn other(self) -> Self {
        match self {
            Self::None => Self::Zstd,
            Self::Zstd => Self::None,
        }
    }
}

fn layout_error(message: impl Into<String>) -> DshError {
    DshError::new(ErrorCode::HeaderInvalid, message)
}

/// 一个码元的 `~XXXX` 转义（大写十六进制、至少 4 位）。
fn escape_unit(unit: u16) -> String {
    format!("~{unit:04X}")
}

/// `encodeSegment`：把一个会话 id 编成一段安全的路径名（§5.1）。
///
/// `.` → `~002E`、`..` → `~002E~002E`；安全字符（`[A-Za-z0-9._-]`，`~` 除外）原样；
/// 其余按 UTF-16 码元 `~XXXX`。空串是错（`session.header_invalid`）。
pub fn encode_segment_raw(raw: &str) -> Result<String, DshError> {
    if raw.is_empty() {
        return Err(layout_error(
            "cannot encode an empty path segment: a session id must not be empty",
        ));
    }
    if raw == "." {
        return Ok("~002E".to_string());
    }
    if raw == ".." {
        return Ok("~002E~002E".to_string());
    }
    let mut out = String::with_capacity(raw.len());
    for unit in raw.encode_utf16() {
        let ch = char::from_u32(u32::from(unit)).filter(|ch| ch.is_ascii());
        match ch {
            Some(ch)
                if ch != '~' && (ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-')) =>
            {
                out.push(ch);
            }
            _ => out.push_str(&escape_unit(unit)),
        }
    }
    Ok(out)
}

/// `encodeSegment` 的 `SessionId` 入口（`SessionId::new` 已保证非空，所以编码不会失败；
/// 失败即不可达，按 fail-loud 写 `expect`，不静默给出一条错路径）。
pub fn encode_segment(id: &SessionId) -> String {
    encode_segment_raw(id.as_str()).expect("a SessionId is never empty, so it always encodes")
}

/// `projectKey`：把 cwd 变成可读的项目目录名（`--` 括起来的 slug，§5.1）。
///
/// `/`、`\\`、`:` 的连续段压成一个 `-`；`[A-Za-z0-9._-]`（`~` 除外）原样；其余按 UTF-16 码元
/// `~XXXX`；去开头 `-`；空则 `root`；截到 251。空 cwd 是错。
pub fn project_key(cwd: &str) -> Result<String, DshError> {
    if cwd.is_empty() {
        return Err(layout_error(
            "cannot encode an empty project path: header.cwd must be an absolute path (or absent for _no-cwd)",
        ));
    }
    let mut readable = String::with_capacity(cwd.len());
    let mut separator_run = false;
    for unit in cwd.encode_utf16() {
        let ch = char::from_u32(u32::from(unit)).filter(|ch| ch.is_ascii());
        match ch {
            Some('/' | '\\' | ':') => {
                if !separator_run {
                    readable.push('-');
                }
                separator_run = true;
            }
            Some(ch)
                if ch != '~' && (ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-')) =>
            {
                readable.push(ch);
                separator_run = false;
            }
            _ => {
                readable.push_str(&escape_unit(unit));
                separator_run = false;
            }
        }
    }
    let trimmed = readable.trim_start_matches('-');
    let slug = if trimmed.is_empty() { "root" } else { trimmed };
    let truncated: String = slug.chars().take(MAX_PROJECT_KEY_LEN).collect();
    Ok(format!("--{truncated}--"))
}

/// `projectDir`：根下的项目目录（`cwd` 缺省 → `_no-cwd`，§5.1）。
pub fn project_dir(root: &Path, cwd: Option<&str>) -> Result<PathBuf, DshError> {
    match cwd {
        None => Ok(root.join(NO_CWD_PROJECT_DIR)),
        Some(cwd) => Ok(root.join(project_key(cwd)?)),
    }
}

/// `sessionDir`：一个会话自己的目录（`<root>/<projectKey>/<encodeSegment(id)>`）。
pub fn session_dir(root: &Path, cwd: Option<&str>, id: &SessionId) -> Result<PathBuf, DshError> {
    Ok(project_dir(root, cwd)?.join(encode_segment(id)))
}

/// 一个世代的规范文件名（`session.jsonl` = v0；`session.vN.jsonl`；压缩档再带 `.zstd`）。
pub fn generation_log_filename(version: u32, compression: JsonlCompression) -> String {
    let base = if version == 0 {
        "session.jsonl".to_string()
    } else {
        format!("session.v{version}.jsonl")
    };
    format!("{base}{}", compression.compression_suffix())
}

/// 解析规范世代文件名（`parseGenerationLogFilename`）：非规范名（临时文件、大写、前导零、`.v0`、
/// 另一种后缀）一律 `None`。
pub fn parse_generation_log_filename(name: &str, compression: JsonlCompression) -> Option<u32> {
    let suffix = compression.compression_suffix();
    let base = if suffix.is_empty() {
        name
    } else {
        name.strip_suffix(suffix)?
    };
    parse_raw_log_filename(base)
}

/// 解析不带压缩后缀的规范名（`parseSessionFormatLogFilename`）：`session.jsonl` → 0，
/// `session.vN.jsonl` → N（N 非零、无前导零）。
fn parse_raw_log_filename(name: &str) -> Option<u32> {
    let stem = name.strip_suffix(".jsonl")?;
    if stem == "session" {
        return Some(0);
    }
    let digits = stem.strip_prefix("session.v")?;
    if digits.is_empty() || digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u32>().ok().filter(|version| *version >= 1)
}

/// 一个世代的落盘路径（`<root>/<projectKey(cwd)>/<encodeSegment(id)>/session[.vN].jsonl[.zstd]`）。
pub fn generation_log_path(
    root: &Path,
    cwd: Option<&str>,
    id: &SessionId,
    version: u32,
    compression: JsonlCompression,
) -> Result<PathBuf, DshError> {
    Ok(session_dir(root, cwd, id)?.join(generation_log_filename(version, compression)))
}

/// 当前世代的落盘路径（`generation_log_path(..., SESSION_FORMAT_VERSION, ...)`）。
pub fn current_log_path(
    root: &Path,
    cwd: Option<&str>,
    id: &SessionId,
    compression: JsonlCompression,
) -> Result<PathBuf, DshError> {
    generation_log_path(root, cwd, id, SESSION_FORMAT_VERSION, compression)
}
