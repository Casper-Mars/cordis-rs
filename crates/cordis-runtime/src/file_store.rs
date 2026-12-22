//! 默认文件访问实现 [`StdFileStore`]（API-24，设计 §1.3.2 / §6.6）。
//!
//! 这是全仓库**唯一**直接调 `std::fs` 的库位置（不变式 6）：`cordis-loader` 与 `cordis-core` 只经
//! [`FileStore`] 接缝取文件。写整文件是「同目录临时文件 + `rename` + 有限重试」，`expected` 在
//! `rename` 前复核（原子比较并写）；重试与临时文件策略不进口径，只在这里实现。

use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::{self, ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use cordis_loader::fs::{FileError, FileStore, WriteOutcome};

/// `rename` 的最多尝试次数（含第一次）。
const RENAME_ATTEMPTS: u32 = 5;
/// 第 n 次重试前等待 `RENAME_RETRY_STEP * n`（线性退避，总等待很短）。
const RENAME_RETRY_STEP: Duration = Duration::from_millis(5);
/// 临时文件名撞车时的最多尝试次数。
const TEMP_NAME_ATTEMPTS: u32 = 8;

/// 同目录临时文件 + `rename` 的默认 [`FileStore`] 实现。
///
/// 行为口径：
///
/// - `read`：读整个文件为 UTF-8 文本；不存在回 [`FileError::NotFound`]；无权限回
///   [`FileError::PermissionDenied`]；其余（含非 UTF-8 内容）回 [`FileError::Other`]。
/// - `read_bytes`（M4 的加性方法，覆盖 [`FileStore::read_bytes`] 的缺省实现）：读整个文件为**原始
///   字节**（`std::fs::read`），不要求内容合法 UTF-8 —— 组件产物那条路径走它；不存在回
///   [`FileError::NotFound`]、无权限回 [`FileError::PermissionDenied`]、其余回 [`FileError::Other`]
///   （同一份归一 `map_io_error`）。本文件仍是全仓库唯一碰 `std::fs` 的库位置（不变式 6）；
///   `read` / `write` 的语义一个字不改。
/// - `write`：先复核 `expected` → 在同目录写临时文件 → `rename` 前再复核 `expected` → `rename` 覆盖
///   目标。`rename` 失败时目标文件保持原样，临时文件会被清掉（失败不落半截文件）。
/// - `expected = Some(text)`：目标不存在、或内容不等于 `text` 时回 [`WriteOutcome::Stale`]，不写文件。
/// - **优先序**：`Stale` 先于只读判断（[`FileError::PermissionDenied`]）——`expected` 不符时压根不写
///   文件，目标只读与否无关（那是「别人改了文件」的冲突，不是「没权限」）；内容相符（或
///   `expected = None`）之后才轮到只读检查、临时文件与 `rename` 的失败。
/// - 目标文件存在且是**只读**（`Permissions::readonly()`）时，`write` 回
///   [`FileError::PermissionDenied`] 且不替换它——只读是显式契约，不随运行用户（root）而变。
/// - `rename` 的瞬态失败（Windows 的 EACCES / EPERM / EBUSY 等）会有限次重试，之后才归一成
///   [`FileError`]。
#[derive(Debug, Default)]
pub struct StdFileStore;

impl StdFileStore {
    /// 建一个默认文件存储。它不带状态，重复构造等价。
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

impl FileStore for StdFileStore {
    fn read(&self, path: &Path) -> Result<String, FileError> {
        std::fs::read_to_string(path).map_err(map_io_error)
    }

    /// 覆盖缺省实现（缺省 = `read` 的 UTF-8 字节）：真文件按字节读，不强求 UTF-8（M4；D-M4-08）。
    fn read_bytes(&self, path: &Path) -> Result<Vec<u8>, FileError> {
        std::fs::read(path).map_err(map_io_error)
    }

    fn write(
        &self,
        path: &Path,
        content: &str,
        expected: Option<&str>,
    ) -> Result<WriteOutcome, FileError> {
        // expected 复核先于只读判断：Stale 时根本不写文件，目标只读与否无关（冲突是「别人改了
        // 文件」，不是「没权限」）。Stale 的常见情形也不必造临时文件；真正的防线是 rename 前的
        // 复核（见下）。
        if let Some(expected) = expected {
            match current_content(path)? {
                Some(current) if current == expected => {}
                _ => return Ok(WriteOutcome::Stale),
            }
        }

        ensure_writable(path)?;

        let temp = write_temp_file(path, content)?;

        // rename 前复核 expected：临时文件已写好、还没替换目标，这期间的外部改动在这里会被看到，
        // 于是不覆盖别人的改动（TOCTOU 窗口被压到 rename 这一步）。
        if let Some(expected) = expected {
            match current_content(path) {
                Ok(Some(current)) if current == expected => {}
                Ok(_) => {
                    discard_temp_file(&temp);
                    return Ok(WriteOutcome::Stale);
                }
                Err(error) => {
                    discard_temp_file(&temp);
                    return Err(error);
                }
            }
        }

        match rename_with_retry(&temp, path) {
            Ok(()) => Ok(WriteOutcome::Written),
            Err(error) => {
                discard_temp_file(&temp);
                Err(error)
            }
        }
    }
}

/// 目标已存在且只读时拒绝写（只读是显式契约，不随运行用户而变）；其它 metadata 错误照常归一。
fn ensure_writable(path: &Path) -> Result<(), FileError> {
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.permissions().readonly() => Err(FileError::PermissionDenied),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(map_io_error(error)),
    }
}

/// 读目标当前内容：不存在回 `None`（不是错误），其余 IO 失败归一成 [`FileError`]。
fn current_content(path: &Path) -> Result<Option<String>, FileError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(map_io_error(error)),
    }
}

/// 在目标同目录写一个临时文件并返回它的路径（写完并 `sync_all`）。
///
/// 同目录保证 `rename` 不跨文件系统；`create_new` 保证不覆盖已有文件。
fn write_temp_file(target: &Path, content: &str) -> Result<PathBuf, FileError> {
    for _ in 0..TEMP_NAME_ATTEMPTS {
        let temp = temp_path_for(target);
        let mut file = match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(map_io_error(error)),
        };
        let written = file
            .write_all(content.as_bytes())
            .and_then(|()| file.sync_all());
        drop(file);
        if let Err(error) = written {
            discard_temp_file(&temp);
            return Err(map_io_error(error));
        }
        return Ok(temp);
    }
    Err(FileError::Other(
        "could not allocate a unique temporary file name".to_owned(),
    ))
}

/// 目标的同目录临时文件路径：`.<file_name>.<pid>.<seq>.tmp`。
fn temp_path_for(target: &Path) -> PathBuf {
    static NEXT_SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let sequence = NEXT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let file_name = target
        .file_name()
        .map_or_else(|| OsString::from("cordis"), OsString::from);
    let mut temp_name = OsString::from(".");
    temp_name.push(&file_name);
    temp_name.push(format!(".{}.{}.tmp", std::process::id(), sequence));
    match target.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(temp_name),
        _ => PathBuf::from(temp_name),
    }
}

/// 删除临时文件：best-effort（调用方已经在返回错误或 Stale，删除失败不改变结果）。
fn discard_temp_file(temp: &Path) {
    let _ = std::fs::remove_file(temp);
}

/// `rename` 带有限重试：只在瞬态错误上重试，次数用完或非瞬态错误就归一成 [`FileError`]。
fn rename_with_retry(from: &Path, to: &Path) -> Result<(), FileError> {
    let mut attempt: u32 = 1;
    loop {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(error) if attempt < RENAME_ATTEMPTS && is_transient_rename_error(&error) => {
                std::thread::sleep(RENAME_RETRY_STEP * attempt);
                attempt += 1;
            }
            Err(error) => return Err(map_io_error(error)),
        }
    }
}

/// `rename` 的失败算不算「等一下可能就好」：PermissionDenied（Windows 的 EACCES / EPERM）、
/// Interrupted，以及 Windows 的 ERROR_ACCESS_DENIED / SHARING_VIOLATION / LOCK_VIOLATION、
/// Unix 的 EBUSY。
fn is_transient_rename_error(error: &io::Error) -> bool {
    if matches!(
        error.kind(),
        ErrorKind::PermissionDenied | ErrorKind::Interrupted
    ) {
        return true;
    }
    #[cfg(windows)]
    {
        matches!(error.raw_os_error(), Some(5) | Some(32) | Some(33))
    }
    #[cfg(not(windows))]
    {
        error.raw_os_error() == Some(16)
    }
}

/// 底层 IO 错误归一成 [`FileError`] 的三形态（不把 `std::io::Error` 的形态带出去）。
fn map_io_error(error: io::Error) -> FileError {
    match error.kind() {
        ErrorKind::NotFound => FileError::NotFound,
        ErrorKind::PermissionDenied => FileError::PermissionDenied,
        _ => FileError::Other(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_io_errors_to_three_forms() {
        let not_found = io::Error::new(ErrorKind::NotFound, "missing");
        assert_eq!(map_io_error(not_found), FileError::NotFound);

        let denied = io::Error::new(ErrorKind::PermissionDenied, "nope");
        assert_eq!(map_io_error(denied), FileError::PermissionDenied);

        let other = io::Error::new(ErrorKind::InvalidData, "not utf-8");
        match map_io_error(other) {
            FileError::Other(reason) => {
                assert!(reason.contains("not utf-8"), "原因要带出来：{reason}")
            }
            unexpected => panic!("InvalidData 应归一成 Other，实际 {unexpected:?}"),
        }
    }

    #[test]
    fn classifies_transient_rename_errors() {
        assert!(is_transient_rename_error(&io::Error::new(
            ErrorKind::PermissionDenied,
            "locked by another process"
        )));
        assert!(is_transient_rename_error(&io::Error::new(
            ErrorKind::Interrupted,
            "eintr"
        )));
        assert!(!is_transient_rename_error(&io::Error::new(
            ErrorKind::NotFound,
            "missing parent"
        )));
        assert!(!is_transient_rename_error(&io::Error::new(
            ErrorKind::InvalidInput,
            "bad name"
        )));
    }

    #[test]
    fn temp_path_sits_next_to_target_and_is_unique() {
        let target = Path::new("/some/dir/config.yml");
        let first = temp_path_for(target);
        let second = temp_path_for(target);
        assert_eq!(
            first.parent(),
            Some(Path::new("/some/dir")),
            "临时文件在目标同目录"
        );
        assert_ne!(first, second, "连续两次要拿到不同的临时文件名");
        let name = first.file_name().expect("有文件名").to_string_lossy();
        assert!(
            name.starts_with(".config.yml."),
            "临时文件名以目标名开头：{name}"
        );
        assert!(name.ends_with(".tmp"), "临时文件名以 .tmp 结尾：{name}");
    }
}
