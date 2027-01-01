//! `fs` 接缝的错误面（P1-07 / T1；方案 v1.0 §5.2；账本 P107-B1 / B2 的断言面）。
//!
//! - [`FsErrorCode`]：**16 个**码，顺序与取值逐字同上游 `FS_ERROR_CODES`（闭集，不变式 I13）。
//!   `FS_NOT_FOUND` / `FS_NOT_DIRECTORY` / `FS_NOT_TEXT` / `FS_NOT_REGULAR_FILE` / `FS_TOO_LARGE` /
//!   `FS_PERMISSION_DENIED` / `FS_SANDBOX_DENIED` / `FS_IO_ERROR` / `FS_STALE_VERSION` /
//!   `FS_NOT_OBSERVED` / `FS_AMBIGUOUS_EDIT` / `FS_EDIT_NOT_FOUND` / `FS_ABORTED` /
//!   `FS_PATCH_MISMATCH` / `FS_SAME_TARGET` / `FS_ALREADY_EXISTS`。
//! - [`FsFault`]：接缝的扁平错误面 `{ code, message }`（`Display` + `std::error::Error`）。
//! - [`from_errno`]：宿主 errno → 码 + 消息的归类（上游 `fsErrorFromErrno`，逐字同消息形状）。
//!
//! **不碰 `error.rs` 的 37 条 `session.*` 码表**（例外 E17）：文件系统的码与 `session.*` 是两套闭集，
//! 谁也不进谁。本文件不读盘、不读时钟、不 `use` 任何服务模块（不变式 I2）。
//!
//! ## errno 归类（上游 `packages/fs/fs/src/errno.ts`，逐字）
//!
//! | 输入 | 码 | 消息 |
//! |---|---|---|
//! | `ENOENT` / `ENOTDIR` | `FS_NOT_FOUND` | `cannot <verb> "<display>": not found` |
//! | `EACCES` / `EPERM` | `FS_PERMISSION_DENIED` | `cannot <verb> "<display>": permission denied` |
//! | `EISDIR` | `FS_NOT_REGULAR_FILE` | `cannot <verb> "<display>": not a regular file` |
//! | 其它 errno | `FS_IO_ERROR` | `cannot <verb> "<display>": <原错消息>` |
//! | 没有 errno 的 `io::Error` | `FS_IO_ERROR` | 同上（原错消息） |
//!
//! 上表里的 `<verb>` ∈ {read, stat, list, resolve, write, edit, delete, move}：调用点按自己那一段的动作取词。
//! 归类**只认** `io::Error::raw_os_error()`（= 上游「`error.code` 是字符串 errno」的对应物）；
//! 没有 errno 的 `io::Error`（例如 `io::Error::new(ErrorKind::NotFound, …)`）在 Rust 里不带 errno，
//! 走「其它」那一档 —— 两者都不给出更窄的码（差异见下段：上游原样返回、本仓落 `FS_IO_ERROR` + 消息前缀）；要让归类生效就带上 errno。
//!
//! **与上游的一处对账**：上游 `errno.ts` 对没有字符串 `code` 的值**原样返回**（不包成 `FsError`）；
//! 本仓 `from_errno` 的入参是 `&io::Error`、返回必然是 `FsFault`，装不下「原样返回」 ⇒ 只认
//! `raw_os_error()`，其余落 `FS_IO_ERROR` + 消息前缀 + 原错消息（已在本文件声明、已在
//! `p107_b2_errno_classification` 断言；T7 落账本 / wiki 时按这一句写）。

use std::fmt;
use std::io;

/// 宿主 errno 数值（POSIX；这几个值在 Linux 与 macOS 上相同）。
const EPERM: i32 = 1;
/// `ENOENT`：没有那个文件或目录。
const ENOENT: i32 = 2;
/// `EACCES`：权限不足。
const EACCES: i32 = 13;
/// `ENOTDIR`：路径上有非目录段。
const ENOTDIR: i32 = 20;
/// `EISDIR`：末段是目录、要求的却是文件。
const EISDIR: i32 = 21;

/// 文件系统的**闭集 16 码**（上游 `FS_ERROR_CODES` 逐字；不进 `error.rs` 的 37 条码表，E17）。
///
/// **有产者**的码（P1）：除 `FS_ALREADY_EXISTS` 外，其余 15 个码在 P1 都有产者 ——
/// `FS_PATCH_MISMATCH`（`fs_patch` / `patch_text` / `move_file`）与 `FS_SAME_TARGET`
/// （`move_file` 同靶）随 v1.1 的追加范围落地。`FS_ALREADY_EXISTS` **仍无产者**（上游由
/// `tool-str-replace-editor` 产出，不在本单元；方案 E1）—— 保留常量是因为码表是闭集。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FsErrorCode {
    /// `FS_NOT_FOUND`：目标不存在（`ENOENT` / `ENOTDIR` / 空路径）。
    FsNotFound,
    /// `FS_NOT_DIRECTORY`：要求目录时给的不是目录（`list_dir` 的非目录）。
    FsNotDirectory,
    /// `FS_NOT_TEXT`：要求的文本读 / 写撞上二进制或非法 UTF-8。
    FsNotText,
    /// `FS_NOT_REGULAR_FILE`：要求普通文件时撞上目录 / 特殊文件（`EISDIR` 也归这里）。
    FsNotRegularFile,
    /// `FS_TOO_LARGE`：超过上界（`read_bytes` 的 `max_bytes`）。
    FsTooLarge,
    /// `FS_PERMISSION_DENIED`：宿主拒绝（`EACCES` / `EPERM`）。
    FsPermissionDenied,
    /// `FS_SANDBOX_DENIED`：围栏拒绝（`fs_sandbox` 产出，消息含 `under <mode> mode`）。
    FsSandboxDenied,
    /// `FS_IO_ERROR`：其它 IO 失败 / 后端不支持的操作（默认实现的拒绝也用它）。
    FsIoError,
    /// `FS_STALE_VERSION`：版本守卫失败（版本不符 / 目标已不存在）。
    FsStaleVersion,
    /// `FS_NOT_OBSERVED`：`CreateIfAbsent` 撞已有目标（没先读就覆盖）。
    FsNotObserved,
    /// `FS_AMBIGUOUS_EDIT`：`old_string` 多处命中且没给 `replace_all`。
    FsAmbiguousEdit,
    /// `FS_EDIT_NOT_FOUND`：`old_string` 为空或 0 处命中。
    FsEditNotFound,
    /// `FS_ABORTED`：取消令牌已触发（消息 `<verb> aborted`）。
    FsAborted,
    /// `FS_PATCH_MISMATCH`：补丁块匹配失败（`patch_text` / `move_file` 的 hunks）。
    FsPatchMismatch,
    /// `FS_SAME_TARGET`：移动的源与目标是同一个目标（同靶）。
    FsSameTarget,
    /// `FS_ALREADY_EXISTS`：P1 **无产者**（保留常量，码表是闭集）。
    FsAlreadyExists,
}

impl FsErrorCode {
    /// 闭集十六码（顺序 = 上游 `FS_ERROR_CODES` 的顺序）。
    pub const ALL: [FsErrorCode; 16] = [
        FsErrorCode::FsNotFound,
        FsErrorCode::FsNotDirectory,
        FsErrorCode::FsNotText,
        FsErrorCode::FsNotRegularFile,
        FsErrorCode::FsTooLarge,
        FsErrorCode::FsPermissionDenied,
        FsErrorCode::FsSandboxDenied,
        FsErrorCode::FsIoError,
        FsErrorCode::FsStaleVersion,
        FsErrorCode::FsNotObserved,
        FsErrorCode::FsAmbiguousEdit,
        FsErrorCode::FsEditNotFound,
        FsErrorCode::FsAborted,
        FsErrorCode::FsPatchMismatch,
        FsErrorCode::FsSameTarget,
        FsErrorCode::FsAlreadyExists,
    ];

    /// 线上码串（大写词，与上游逐字）。
    pub const fn as_str(&self) -> &'static str {
        match self {
            FsErrorCode::FsNotFound => "FS_NOT_FOUND",
            FsErrorCode::FsNotDirectory => "FS_NOT_DIRECTORY",
            FsErrorCode::FsNotText => "FS_NOT_TEXT",
            FsErrorCode::FsNotRegularFile => "FS_NOT_REGULAR_FILE",
            FsErrorCode::FsTooLarge => "FS_TOO_LARGE",
            FsErrorCode::FsPermissionDenied => "FS_PERMISSION_DENIED",
            FsErrorCode::FsSandboxDenied => "FS_SANDBOX_DENIED",
            FsErrorCode::FsIoError => "FS_IO_ERROR",
            FsErrorCode::FsStaleVersion => "FS_STALE_VERSION",
            FsErrorCode::FsNotObserved => "FS_NOT_OBSERVED",
            FsErrorCode::FsAmbiguousEdit => "FS_AMBIGUOUS_EDIT",
            FsErrorCode::FsEditNotFound => "FS_EDIT_NOT_FOUND",
            FsErrorCode::FsAborted => "FS_ABORTED",
            FsErrorCode::FsPatchMismatch => "FS_PATCH_MISMATCH",
            FsErrorCode::FsSameTarget => "FS_SAME_TARGET",
            FsErrorCode::FsAlreadyExists => "FS_ALREADY_EXISTS",
        }
    }
}

impl fmt::Display for FsErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 文件系统接缝的扁平错误面（方案 §4.4 ①：`{ code, message }`）：`FileSystem` 的 21 个方法都回它。
///
/// `Display` 的形状是 `<CODE>: <message>`（与 `SandboxFault` 同形）；`message` 里是给人 / 模型看的
/// 诊断（§5.2 的消息表逐字）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsFault {
    /// 失败类别。
    pub code: FsErrorCode,
    /// 给人与模型看的消息。
    pub message: String,
}

impl FsFault {
    /// 用码与消息造一个失败面。
    pub fn new(code: FsErrorCode, message: impl Into<String>) -> Self {
        FsFault {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for FsFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for FsFault {}

/// 把宿主 `io::Error` 归类成 [`FsFault`]（上游 `fsErrorFromErrno`，消息形状逐字）。
///
/// `verb` 是消息里的动作词（`read` / `stat` / `list` / `resolve` / `write` / `edit` / `delete` /
/// `move`），`display_path` 是调用方拼写。归类表与「只认 errno」的口径见模块文档。
pub fn from_errno(verb: &str, display_path: &str, error: &io::Error) -> FsFault {
    let failure = format!("cannot {verb} \"{display_path}\"");
    let (code, message) = match error.raw_os_error() {
        Some(ENOENT) | Some(ENOTDIR) => (FsErrorCode::FsNotFound, format!("{failure}: not found")),
        Some(EACCES) | Some(EPERM) => (
            FsErrorCode::FsPermissionDenied,
            format!("{failure}: permission denied"),
        ),
        Some(EISDIR) => (
            FsErrorCode::FsNotRegularFile,
            format!("{failure}: not a regular file"),
        ),
        _ => (FsErrorCode::FsIoError, format!("{failure}: {error}")),
    };
    FsFault { code, message }
}
