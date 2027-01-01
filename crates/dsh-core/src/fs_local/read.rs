//! 读路径（P1-07 / T2；方案 v1.0 §6.4 / §7.3 / §7.6 / D-P1-07-08 / D-P1-07-10；账本 P107-B11…B16）。
//!
//! 逐行为照上游 `@deepseek-ai/dsh-util-file-operations`（`probe` / `describe` / `read` / `list` / `bytes` /
//! `text`）与 `@deepseek-ai/dsh-fs-local/fsio`（`readByteWindow` / `streamWholeText`）：
//!
//! | 函数 | 规则（§7.3） |
//! |---|---|
//! | [`stat`] | **跟**符号链（`fs::metadata`）；缺失 ⇒ `Ok(None)`；种类三值（`FsKind`，永不 `Symlink`） |
//! | [`lstat`] | **不跟**末段链（`fs::symlink_metadata`）；能报 `Symlink`；空路径拒（`FS_NOT_FOUND`） |
//! | [`list_dir`] | 名序 = **UTF-8 字节序**（D-P1-07-08 / E8）；只带元数据；无法探元数据的子项（消失 / 悬空链）type `other` 且无 version / size；非目录 `FS_NOT_DIRECTORY`、缺失 `FS_NOT_FOUND` |
//! | [`read_text`] | 前 8192 字节采样查 NUL ⇒ `FS_NOT_TEXT`（`binary file`）；严格 UTF-8（非法 ⇒ `invalid UTF-8 text`）；**剥首个 BOM** |
//! | [`stream_text`] | 跨块 UTF-8 carry（1–3 字节未完成序列）；跨块 NUL 采样**只前 8192 字节**；末块截断字符 ⇒ `FS_NOT_TEXT`；**只首块剥 BOM** |
//! | [`read_bytes`] | `FS_TOO_LARGE` 两档消息（先 stat 尺寸、再多读 1 字节检测增长）；不解码、不判二进制 |
//! | [`read_byte_range`] | 窗口即上界（不整读）；`length == 0` ⇒ 空；越尾 ⇒ 短读 / 空 |
//!
//! 取消检查点（§7.6）：读方法的入口、每 64 KiB 块后、返回前各一次（`stat` / `lstat` 走 `checked` 的
//! 入口 + 返回前）；`list_dir` 每个子项后一次。触发时一律 `FS_ABORTED` + `<verb> aborted`。
//!
//! ## 复用的文本规则（本文件是全模块唯一一份）
//!
//! `decode_text`（NUL 采样 + 严格 UTF-8 + 剥首个 BOM）、`normalize_lf`、`crlf_of`（前 4096 个
//! **UTF-16 码元**采样，D-P1-07-10 / E15）、`restore_line_endings`、`read_for_edit` 与
//! `stat_regular` 也归这里 —— `publish` / `mutate` 只调用，不另写第二份。
//!
//! ## 边界
//!
//! 不 `use` 任何服务模块（I2 / I3）；只 `use` `crate::fs` 的值 / 错误面与 `crate::cancel::CancelToken`，
//! 另加 `std::fs` / `std::io`（本仓 I8 的白名单只放行 `std::fs`：进程与网络 API 仍禁）。

use std::fs as stdfs;
use std::fs::{File, Metadata};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::cancel::CancelToken;
use crate::fs::from_errno;
use crate::fs::{
    FsDirEntry, FsErrorCode, FsFault, FsInfo, FsKind, FsPathInfo, FsPathKind, FsTarget, FsTargetKey,
};

use super::check_aborted;
use super::checked;
use super::publish::version_of;
use super::target::{absolute_display, display_path, resolve_target};

/// 文本读采样 / 二进制判定的前导字节数（上游 `SAMPLE_BYTES`）：`read_text` 与 `stream_text` 共用。
const SAMPLE_BYTES: usize = 8192;

/// 一次块读的大小（上游 64 KiB 的等价物）。
const CHUNK_BYTES: usize = 64 * 1024;

/// `stat`（**跟**符号链，§7.3 / B11）：缺失回 `Ok(None)`。
///
/// 取消检查点：入口与返回前（消息 `stat aborted`）。
///
/// # Errors
///
/// 按 errno 归类（`cannot stat "<key>": …`）、`FS_ABORTED`。
pub fn stat(target: &FsTarget, cancel: Option<&CancelToken>) -> Result<Option<FsInfo>, FsFault> {
    checked("stat", cancel, || {
        let path = Path::new(target.target_key.as_str());
        Ok(probe(path, true)?.map(|meta| info_of(&meta)))
    })
}

/// `lstat`（**不跟**末段符号链，§7.3 / B11）：空路径 ⇒ `FS_NOT_FOUND`（`file_path must be a non-empty string`）。
///
/// 取消检查点：入口与返回前（消息 `stat aborted` —— 与上游 `checked('stat', …)` 同词）。
///
/// # Errors
///
/// `FS_NOT_FOUND`（空路径）、按 errno 归类（`cannot stat "<display>": …`）、`FS_ABORTED`。
pub fn lstat(
    cwd: &str,
    path: &str,
    cancel: Option<&CancelToken>,
) -> Result<Option<FsPathInfo>, FsFault> {
    checked("stat", cancel, || {
        if path.trim().is_empty() {
            return Err(FsFault::new(
                FsErrorCode::FsNotFound,
                "file_path must be a non-empty string",
            ));
        }
        let display = absolute_display(cwd, path);
        Ok(probe(Path::new(&display), false)?.map(|meta| FsPathInfo {
            version: version_of(&meta),
            kind: path_kind_of(&meta),
            size: Some(meta.len()),
        }))
    })
}

/// 列目录（§7.3 / B16）：名序 = **UTF-8 字节序**；只带元数据与已解析目标，不读内容。
///
/// 每个子项：展示拼写 = `display_path(父 display, 名字)`；身份 = 对子项重解析的 realpath（缺失时 =
/// 父身份 + 名字）；元数据 **跟**链（缺失 / 悬空链 ⇒ type `other`、无 version / size）。
///
/// 取消检查点：开列前、每个子项后、返回前（消息 `list aborted`）。
///
/// # Errors
///
/// `FS_NOT_FOUND`（缺失）、`FS_NOT_DIRECTORY`（不是目录）、`FS_ABORTED`、errno 归类。
pub fn list_dir(
    target: &FsTarget,
    cancel: Option<&CancelToken>,
) -> Result<Vec<FsDirEntry>, FsFault> {
    check_aborted("list", cancel)?;
    let path = Path::new(target.target_key.as_str());
    let display = target.display_path.as_str();
    let info = match stdfs::metadata(path) {
        Ok(info) => Some(info),
        Err(error) if is_absent(&error) => None,
        Err(error) => return Err(from_errno("list", display, &error)),
    };
    let Some(info) = info else {
        return Err(FsFault::new(
            FsErrorCode::FsNotFound,
            format!("cannot list \"{display}\": not found"),
        ));
    };
    if !info.is_dir() {
        return Err(FsFault::new(
            FsErrorCode::FsNotDirectory,
            format!("cannot list \"{display}\": not a directory"),
        ));
    }
    let read_dir = stdfs::read_dir(path).map_err(|error| from_errno("list", display, &error))?;
    let mut names: Vec<String> = Vec::new();
    for entry in read_dir {
        let entry = entry.map_err(|error| from_errno("list", display, &error))?;
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    let mut entries: Vec<FsDirEntry> = Vec::with_capacity(names.len());
    for name in names {
        check_aborted("list", cancel)?;
        let child_display = display_path(display, &name);
        let child = resolve_target(target.target_key.as_str(), &name)?;
        let child_key = child.target_key.as_str().to_string();
        let child_info = probe(Path::new(&child_key), true)?;
        let (kind, version, size) = match child_info {
            Some(meta) => {
                let kind = kind_of(&meta);
                let size = if kind == FsKind::File {
                    Some(meta.len())
                } else {
                    None
                };
                (kind, Some(version_of(&meta)), size)
            }
            // 消失 / 悬空链的子项：type other、无 version / size（B16）。
            None => (FsKind::Other, None, None),
        };
        entries.push(FsDirEntry {
            name,
            kind,
            target: FsTarget::new(FsTargetKey::new(child_key), child_display),
            version,
            size,
        });
    }
    check_aborted("list", cancel)?;
    Ok(entries)
}
/// 整读文本（§7.3 / B12）：前 8192 字节采样含 NUL ⇒ `FS_NOT_TEXT`（`binary file`）；非法 UTF-8 ⇒
/// `FS_NOT_TEXT`（`invalid UTF-8 text`）；剥首个 BOM；非普通文件 ⇒ `FS_NOT_REGULAR_FILE`。
///
/// # Errors
///
/// `FS_NOT_REGULAR_FILE` / `FS_NOT_TEXT` / `FS_ABORTED` / errno 归类。
pub fn read_text(target: &FsTarget, cancel: Option<&CancelToken>) -> Result<String, FsFault> {
    let path = Path::new(target.target_key.as_str());
    let display = target.display_path.as_str();
    stat_regular(path, display, cancel)?;
    let bytes = read_file(path, display, "read", cancel)?;
    decode_text(&bytes, "read", display)
}

/// 流式读文本（§7.3 / B13）：返回一个逐块给 `String` 的迭代器；块边界没有语义。
///
/// 每块走与整读相同的 NUL 采样 / UTF-8 规则：跨块保持「已采样字节数」（只采前 8192 字节）、块尾
/// 截在字符中时把这 1–3 个字节带到下一块、末块仍截在字符中 ⇒ `FS_NOT_TEXT`（`invalid UTF-8 text`）；
/// 只有首块会剥 BOM（`offset > tail.len()` 之后不再剥）。**不**伪造一个空的末块（空文件 / 读完即 `None`）。
///
/// # Errors
///
/// 打开前：`FS_NOT_REGULAR_FILE` / `FS_ABORTED` / errno 归类；迭代中：`FS_NOT_TEXT` / `FS_ABORTED` /
/// errno 归类。
pub fn stream_text(
    target: &FsTarget,
    cancel: Option<&CancelToken>,
) -> Result<Box<dyn Iterator<Item = Result<String, FsFault>> + 'static>, FsFault> {
    let path = Path::new(target.target_key.as_str());
    let display = target.display_path.as_str();
    stat_regular(path, display, cancel)?;
    let file = File::open(path).map_err(|error| from_errno("read", display, &error))?;
    Ok(Box::new(StreamText {
        file,
        tail: Vec::new(),
        offset: 0,
        display: display.to_string(),
        cancel: cancel.cloned(),
        done: false,
    }))
}

/// 一个流式文本读的迭代器状态（[`stream_text`] 的产物）。
#[derive(Debug)]
struct StreamText {
    /// 已打开的普通文件。
    file: File,
    /// 上一块末尾截在字符中的 1–3 个字节（carry）。
    tail: Vec<u8>,
    /// 本块之前已从这个流读出的字节数（NUL 采样窗口与 BOM 判定都用它）。
    offset: u64,
    /// 展示拼写（错误消息用）。
    display: String,
    /// 取消令牌（每块后检查）。
    cancel: Option<CancelToken>,
    /// 已到文件尾 / 已出错：之后的 `next` 回 `None`。
    done: bool,
}

impl Iterator for StreamText {
    type Item = Result<String, FsFault>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        if let Some(token) = &self.cancel {
            if token.is_cancelled() {
                self.done = true;
                return Some(Err(FsFault::new(FsErrorCode::FsAborted, "read aborted")));
            }
        }
        let mut chunk = vec![0u8; CHUNK_BYTES];
        let read = (&self.file).read(&mut chunk);
        let count = match read {
            Ok(count) => count,
            Err(error) => {
                self.done = true;
                return Some(Err(from_errno("read", &self.display, &error)));
            }
        };
        if count == 0 {
            // 末块：只有 carry（若有）会被解码；仍截在字符中 ⇒ FS_NOT_TEXT。
            self.done = true;
            return match text_step(&[], &self.tail, self.offset, true, &self.display) {
                Ok(step) if step.text.is_empty() => None,
                Ok(step) => Some(Ok(step.text)),
                Err(fault) => Some(Err(fault)),
            };
        }
        chunk.truncate(count);
        let offset_before = self.offset;
        match text_step(&chunk, &self.tail, offset_before, false, &self.display) {
            Ok(step) => {
                self.tail = step.tail;
                self.offset = offset_before + count as u64;
                Some(Ok(step.text))
            }
            Err(fault) => {
                self.done = true;
                Some(Err(fault))
            }
        }
    }
}

/// 一块的文本解码结果：解出的文本 + 带到下一块的字节（上游 `text` 操作的 `{text, tail}`）。
#[derive(Debug)]
pub(crate) struct TextStep {
    /// 这一块解出的文本（首块已剥 BOM）。
    pub(crate) text: String,
    /// 块尾截在字符中、要带到下一块的 1–3 个字节。
    pub(crate) tail: Vec<u8>,
}

/// 一次流式块解码（上游 `fileOperation` 的 `op: 'text'`）：NUL 只采前 8192 字节、严格 UTF-8、
/// 未完成序列最多带 3 字节到下一块、末块仍不完整 ⇒ `FS_NOT_TEXT`；首块剥 BOM。
pub(crate) fn text_step(
    bytes: &[u8],
    tail: &[u8],
    offset: u64,
    final_step: bool,
    display: &str,
) -> Result<TextStep, FsFault> {
    let remaining_sample = (SAMPLE_BYTES as u64).saturating_sub(offset);
    let sampled = remaining_sample.min(bytes.len() as u64) as usize;
    if bytes[..sampled].contains(&0) {
        return Err(FsFault::new(
            FsErrorCode::FsNotText,
            format!("cannot read \"{display}\": binary file"),
        ));
    }
    let mut joined: Vec<u8> = Vec::with_capacity(tail.len() + bytes.len());
    joined.extend_from_slice(tail);
    joined.extend_from_slice(bytes);
    let max_cut = if final_step { 0 } else { 3.min(joined.len()) };
    for cut in 0..=max_cut {
        let rest = &joined[joined.len() - cut..];
        if cut > 0 && !unfinished_sequence(rest) {
            continue;
        }
        let prefix = &joined[..joined.len() - cut];
        if let Ok(text) = std::str::from_utf8(prefix) {
            // 首块（offset <= tail.len()，即本步之前没有解出过任何字节）才剥 BOM。
            let text = if offset <= tail.len() as u64 {
                text.strip_prefix('\u{FEFF}').unwrap_or(text)
            } else {
                text
            };
            return Ok(TextStep {
                text: text.to_string(),
                tail: rest.to_vec(),
            });
        }
    }
    Err(FsFault::new(
        FsErrorCode::FsNotText,
        format!("cannot read \"{display}\": invalid UTF-8 text"),
    ))
}

/// 首字节起的 UTF-8 序列长度（上游 `sequenceLength`）：`0xC2–0xDF` 两字节、`0xE0–0xEF` 三字节、
/// `0xF0–0xF4` 四字节，其余不开启多字节序列（回 0）。
fn sequence_length(lead: u8) -> usize {
    match lead {
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => 0,
    }
}

/// 这些字节是不是一个合法但尚未完成的 UTF-8 序列的开头（上游 `unfinishedSequence`）：可以带到下一块。
fn unfinished_sequence(bytes: &[u8]) -> bool {
    let Some(&lead) = bytes.first() else {
        return false;
    };
    let expected = sequence_length(lead);
    if expected == 0 || bytes.len() >= expected {
        return false;
    }
    bytes[1..].iter().all(|byte| (byte & 0xC0) == 0x80)
}

/// 读原始字节（§7.3 / B14）：`max_bytes` 是上界；不解码、不判二进制。
///
/// 两档 `FS_TOO_LARGE`：stat 尺寸 > 上界 ⇒ `<size> bytes exceeds the <maxBytes>-byte limit`；
/// 读到 `maxBytes + 1` 字节为止 ⇒ 仍超 ⇒ `content exceeds the <maxBytes>-byte limit`（检测增长）。
///
/// # Errors
///
/// `FS_TOO_LARGE` / `FS_NOT_REGULAR_FILE` / `FS_ABORTED` / errno 归类。
pub fn read_bytes(
    target: &FsTarget,
    max_bytes: u64,
    cancel: Option<&CancelToken>,
) -> Result<Vec<u8>, FsFault> {
    let path = Path::new(target.target_key.as_str());
    let display = target.display_path.as_str();
    let info = stat_regular(path, display, cancel)?;
    if info.len() > max_bytes {
        return Err(FsFault::new(
            FsErrorCode::FsTooLarge,
            format!(
                "cannot read \"{display}\": {} bytes exceeds the {max_bytes}-byte limit",
                info.len()
            ),
        ));
    }
    let file = File::open(path).map_err(|error| from_errno("read", display, &error))?;
    let ceiling = max_bytes.saturating_add(1);
    let mut content: Vec<u8> = Vec::new();
    let mut total: u64 = 0;
    while total <= max_bytes {
        check_aborted("read", cancel)?;
        let want = (ceiling - total).min(CHUNK_BYTES as u64) as usize;
        let mut chunk = vec![0u8; want];
        let count = (&file)
            .read(&mut chunk)
            .map_err(|error| from_errno("read", display, &error))?;
        if count == 0 {
            break;
        }
        content.extend_from_slice(&chunk[..count]);
        total += count as u64;
    }
    check_aborted("read", cancel)?;
    if total > max_bytes {
        return Err(FsFault::new(
            FsErrorCode::FsTooLarge,
            format!("cannot read \"{display}\": content exceeds the {max_bytes}-byte limit"),
        ));
    }
    Ok(content)
}

/// 从 `offset` 读至多 `length` 字节（§7.3 / B15）：窗口即上界（不整读文件）；`length == 0` ⇒ 空；
/// 越尾 ⇒ 短读 / 空。
///
/// # Errors
///
/// `FS_NOT_REGULAR_FILE` / `FS_ABORTED` / errno 归类。
pub fn read_byte_range(
    target: &FsTarget,
    offset: u64,
    length: u64,
    cancel: Option<&CancelToken>,
) -> Result<Vec<u8>, FsFault> {
    let path = Path::new(target.target_key.as_str());
    let display = target.display_path.as_str();
    stat_regular(path, display, cancel)?;
    if length == 0 {
        return Ok(Vec::new());
    }
    let mut file = File::open(path).map_err(|error| from_errno("read", display, &error))?;
    file.seek(SeekFrom::Start(offset))
        .map_err(|error| from_errno("read", display, &error))?;
    let mut window: Vec<u8> = Vec::new();
    let mut remaining = length;
    let mut buffer = vec![0u8; CHUNK_BYTES];
    while remaining > 0 {
        check_aborted("read", cancel)?;
        let want = remaining.min(CHUNK_BYTES as u64) as usize;
        let count = file
            .read(&mut buffer[..want])
            .map_err(|error| from_errno("read", display, &error))?;
        if count == 0 {
            break;
        }
        window.extend_from_slice(&buffer[..count]);
        remaining -= count as u64;
    }
    check_aborted("read", cancel)?;
    Ok(window)
}
// ---- 内部共用：元数据探针与文本规则（publish / mutate 也吃这一份） ----

/// 探元数据（上游 `probe`）：`follow` 真走 `fs::metadata`（跟链）、假走 `fs::symlink_metadata`；
/// 缺失（`ENOENT` / `ENOTDIR`）回 `Ok(None)`，其它失败按 errno 归类（消息用 `path` 自身拼写）。
pub(crate) fn probe(path: &Path, follow: bool) -> Result<Option<Metadata>, FsFault> {
    let result = if follow {
        stdfs::metadata(path)
    } else {
        stdfs::symlink_metadata(path)
    };
    match result {
        Ok(meta) => Ok(Some(meta)),
        Err(error) if is_absent(&error) => Ok(None),
        Err(error) => Err(from_errno("stat", &path.to_string_lossy(), &error)),
    }
}

/// 这个 errno 是不是「不存在」（`ENOENT` / `ENOTDIR`）。
pub(crate) fn is_absent(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(ENOENT) | Some(ENOTDIR))
}

/// 元数据 → `FsInfo`（跟链的三值种类 + 版本 + `Some(size)`）。
fn info_of(meta: &Metadata) -> FsInfo {
    FsInfo {
        version: version_of(meta),
        kind: kind_of(meta),
        size: Some(meta.len()),
    }
}

/// `FsKind`（三值，跟链：永不 `Symlink`）。
fn kind_of(meta: &Metadata) -> FsKind {
    if meta.is_file() {
        FsKind::File
    } else if meta.is_dir() {
        FsKind::Directory
    } else {
        FsKind::Other
    }
}

/// `FsPathKind`（四值，不跟末段链）。
fn path_kind_of(meta: &Metadata) -> FsPathKind {
    if meta.file_type().is_symlink() {
        FsPathKind::Symlink
    } else if meta.is_file() {
        FsPathKind::File
    } else if meta.is_dir() {
        FsPathKind::Directory
    } else {
        FsPathKind::Other
    }
}

/// 查普通文件（上游 `statRegular`）：入口检查取消、`stat` 失败按 `read` 归类、非普通文件 ⇒
/// `FS_NOT_REGULAR_FILE`（`cannot read "<display>": not a regular file`）。
pub(crate) fn stat_regular(
    path: &Path,
    display: &str,
    cancel: Option<&CancelToken>,
) -> Result<Metadata, FsFault> {
    check_aborted("read", cancel)?;
    let info = stdfs::metadata(path).map_err(|error| from_errno("read", display, &error))?;
    if !info.is_file() {
        return Err(FsFault::new(
            FsErrorCode::FsNotRegularFile,
            format!("cannot read \"{display}\": not a regular file"),
        ));
    }
    Ok(info)
}

/// 读整个文件（上游 `readFile`）：读前 / 读后各一次取消检查，失败按 `verb` 归类（`cannot <verb> "<display>": …`）。
pub(crate) fn read_file(
    path: &Path,
    display: &str,
    verb: &str,
    cancel: Option<&CancelToken>,
) -> Result<Vec<u8>, FsFault> {
    check_aborted(verb, cancel)?;
    let result = stdfs::read(path);
    check_aborted(verb, cancel)?;
    result.map_err(|error| from_errno(verb, display, &error))
}

/// 解码一份文本字节（上游 `decode`）：`verb == "read"` 只采样前 8192 字节查 NUL（其它动作查全量），
/// 然后严格 UTF-8 解码并剥首个 BOM。
pub(crate) fn decode_text(bytes: &[u8], verb: &str, display: &str) -> Result<String, FsFault> {
    let inspected = if verb == "read" {
        &bytes[..bytes.len().min(SAMPLE_BYTES)]
    } else {
        bytes
    };
    if inspected.contains(&0) {
        return Err(FsFault::new(
            FsErrorCode::FsNotText,
            format!("cannot {verb} \"{display}\": binary file"),
        ));
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => Ok(text.strip_prefix('\u{FEFF}').unwrap_or(text).to_string()),
        Err(_) => Err(FsFault::new(
            FsErrorCode::FsNotText,
            format!("cannot {verb} \"{display}\": invalid UTF-8 text"),
        )),
    }
}

/// LF 归一（上游 `normalize`）：`\r\n` → `\n`。
pub(crate) fn normalize_lf(text: &str) -> String {
    text.replace("\r\n", "\n")
}

/// 这份原文是不是 CRLF 风格（上游 `crlfOf`）：采样**前 4096 个 UTF-16 码元**（D-P1-07-10 / E15，
/// 非 BMP 字符占 2），CRLF 对数 > 孤立 LF 数 ⇒ 真。
pub(crate) fn crlf_of(raw: &str) -> bool {
    let mut units = 0usize;
    let mut end = 0usize;
    for (index, ch) in raw.char_indices() {
        let width = ch.len_utf16();
        if units + width > 4096 {
            break;
        }
        units += width;
        end = index + ch.len_utf8();
    }
    let sample = &raw[..end];
    let crlf = sample.matches("\r\n").count();
    let lone_lf = sample.matches('\n').count() - crlf;
    crlf > lone_lf
}

/// 按原行尾风格写回（上游 `restore`）：CRLF 风格把 `\n` 换成 `\r\n`（先再归一一次），否则原样。
pub(crate) fn restore_line_endings(content: &str, crlf: bool) -> String {
    if crlf {
        normalize_lf(content).replace('\n', "\r\n")
    } else {
        content.to_string()
    }
}

/// 给字面量编辑 / 补丁 / 移动读源文本（上游 `readForEdit`）：NUL 查全量、剥 BOM、LF 归一，并回行尾风格。
///
/// 返回 `(LF 归一的文本, 是否 CRLF 风格)`。
pub(crate) fn read_for_edit(
    path: &Path,
    display: &str,
    cancel: Option<&CancelToken>,
) -> Result<(String, bool), FsFault> {
    let raw = decode_text(&read_file(path, display, "edit", cancel)?, "edit", display)?;
    Ok((normalize_lf(&raw), crlf_of(&raw)))
}

/// `ENOENT`（POSIX）。
const ENOENT: i32 = 2;
/// `ENOTDIR`（POSIX）。
const ENOTDIR: i32 = 20;
