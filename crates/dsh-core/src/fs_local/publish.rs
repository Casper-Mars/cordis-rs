//! 原子发布、版本令牌与 diff basis（P1-07 / T2；方案 v1.0 §4.4 ⑥ / §6.4 / §7.2 / D-P1-07-11 / D-P1-07-12 /
//! §8 I12；账本 P107-B18 / B19 / B20 / B24 / B27 的断言面）。
//!
//! | 函数 | 规则 |
//! |---|---|
//! | [`version_of`] | **本 crate 唯一一份**版本令牌：`dev:ino:size:mtime_ns:ctime_ns`（Unix `MetadataExt`；I12） |
//! | [`publish`] | 同目录 staging（目录 `0700` + 临时文件 `0600` `O_EXCL`）→ 写 → `sync_all` → `set_permissions(旧 mode & 0o777)` → `rename`（`createIfAbsent` 走 `hard_link`）；提交后 staging 清理失败**不改判**（B18），失败先清 staging 再归码、**提交前**清理失败拼进主错消息（§11：主错消息 + `and temp cleanup failed (<err>)`，码保持主错的码） |
//! | [`basis`] | `before` 的有界 LF 归一 basis：`diffBasisMaxBytes` **独占**上界；取不到（开不了 / 非普通 / 到界 / 变大 / 二进制 / 非法 UTF-8）⇒ `Ok(None)`，**不让可选 basis 弄失败已提交的变更**；取消照传 |
//! | [`write_failure`] | 写路径的归码（B27）：`EACCES` / `EPERM` ⇒ `FS_PERMISSION_DENIED`，其它 errno ⇒ `FS_IO_ERROR`（消息 `cannot write "<display>": …`）；`FS_*` 原样透传 |
//!
//! ## staging 名的对账（与上游的一处实现差异）
//!
//! 上游 staging 目录名是 `.<basename>.<pid>.<uuid>.tmpdir`。本仓 `fs_local` 被 `scripts/check-deps.sh`
//! 第 6 条只放行 `std::fs`（**进程 API 与网络 API 仍禁**），拿不到 pid ⇒ 第三段换成进程内原子计数器
//! （配一个自实现的 xorshift 混洗，不引 rand；同进程内唯一即可 —— D-P1-07-11 的「同进程内唯一」）。
//! 名字形状 `.<basename>.<counter>.<xorshift>.tmpdir`、临时文件名 `<basename>.tmp` 不变；两个写入者不会
//! 落到同一个 staging 目录这一条**不变**。
//!
//! ## 边界
//!
//! 不 `use` 任何服务模块（I2 / I3）；只 `use` `crate::fs` / `crate::cancel` / `std::fs` 与 `std::io`。
//! `win32` 的 DACL 保留 / 替换钩子不落（E11）。

use std::fs as stdfs;
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::cancel::CancelToken;
use crate::fs::{FsErrorCode, FsFault, FsVersion};

use super::check_aborted;
use super::read::{decode_text, normalize_lf};

/// `EACCES`（POSIX：读 / 写权限被拒）。
const EACCES: i32 = 13;
/// `EPERM`（POSIX：操作不被允许）。
const EPERM: i32 = 1;
/// `EEXIST`（POSIX：目标已存在）。
const EEXIST: i32 = 17;

/// 进程内 staging 计数器（staging 目录名的第三段；同进程唯一）。
static STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 版本令牌（**本 crate 唯一一份**，I12）：`dev:ino:size:mtime_ns:ctime_ns`（§4.4 ⑥；Unix `MetadataExt`）。
///
/// `mtime_ns` / `ctime_ns` 是**整纳秒**（秒 × 1e9 + 纳秒分量），与上游 BigIntStats 的 `mtimeNs` / `ctimeNs`
/// 同形；`stat` / `lstat` / 写后取版本 / 守卫比较都吃这一份。
pub fn version_of(metadata: &Metadata) -> FsVersion {
    let mtime_ns = metadata.mtime() as i128 * 1_000_000_000 + metadata.mtime_nsec() as i128;
    let ctime_ns = metadata.ctime() as i128 * 1_000_000_000 + metadata.ctime_nsec() as i128;
    FsVersion::new(format!(
        "{}:{}:{}:{}:{}",
        metadata.dev(),
        metadata.ino(),
        metadata.size(),
        mtime_ns,
        ctime_ns
    ))
}

/// 一次发布的内容（文本按 UTF-8 写、字节原样写 —— 上游 `handle.writeFile(content)` 的两形）。
#[derive(Debug, Clone, Copy)]
pub enum PublishContent<'a> {
    /// 文本：按 UTF-8 编码写（`write_text` / `edit_text` / `patch_text` / `move_file`）。
    Text(&'a str),
    /// 原始字节：原样写，不解码、不归一（`write_bytes`）。
    Bytes(&'a [u8]),
}

/// 一次发布的选项（上游 `publish` 的 `options`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PublishOptions {
    /// `true` = `createIfAbsent` 守卫：发布走 `hard_link`（撞已有不替换），否则走 `rename`。
    pub create_if_absent: bool,
    /// 发布前是否读取消令牌（`move_file` 过了提交点后传 `false`：发布与删源都不再回退）。
    pub cancellable: bool,
}

/// 写路径的归码（§7.2 第 5 步 / B27）：`EACCES` / `EPERM` ⇒ `FS_PERMISSION_DENIED`，其它 errno ⇒
/// `FS_IO_ERROR`（消息 `cannot write "<display>": permission denied` / `cannot write "<display>": <原错>`）。
///
/// 与 `fs::from_errno` 的区别是有意的（上游 `writeFailure` 同形）：写路径的 `ENOENT` / `ENOTDIR` 归
/// `FS_IO_ERROR`，不归 `FS_NOT_FOUND`。
pub fn write_failure(display: &str, error: &io::Error) -> FsFault {
    match error.raw_os_error() {
        Some(EACCES) | Some(EPERM) => FsFault::new(
            FsErrorCode::FsPermissionDenied,
            format!("cannot write \"{display}\": permission denied"),
        ),
        _ => FsFault::new(
            FsErrorCode::FsIoError,
            format!("cannot write \"{display}\": {error}"),
        ),
    }
}

/// 原子发布一份内容到 `path`（§7.2 第 4 步；上游 `publish`）。
///
/// 步骤：同目录 staging 目录（`0700`）→ 临时文件（`0600`、`O_EXCL`）→ 写内容 → `sync_all` →
/// `set_permissions(mode)`（有旧文件时传 `Some(旧 mode & 0o777)`）→ 关句柄 → 提交前取消检查 →
/// `hard_link`（`create_if_absent`）或 `rename` → 清 staging（**提交后清理失败不改判**）。
///
/// 任何一步失败 ⇒ 先清 staging 再返回该失败（`write_failure` 归码；`create_if_absent` 撞已有 /
/// 目标非普通文件走 `guarded_create_failure` 的三档归码）；**提交前**清 staging 也失败时，把清理失败
/// 拼进主错消息（§11：主错消息 + ` and temp cleanup failed (<清理错>)`，码保持主错误的码）——
/// 只有**提交之后**的清理失败才降级为「不改判」。
///
/// # Errors
///
/// `FS_PERMISSION_DENIED` / `FS_IO_ERROR` / `FS_NOT_OBSERVED` / `FS_NOT_REGULAR_FILE` / `FS_ABORTED`。
pub fn publish(
    path: &Path,
    display: &str,
    content: PublishContent<'_>,
    mode: Option<u32>,
    options: &PublishOptions,
    cancel: Option<&CancelToken>,
) -> Result<(), FsFault> {
    publish_with(
        path,
        display,
        content,
        mode,
        options,
        cancel,
        &remove_staging_dir,
    )
}

/// 一次发布的实现（[`publish`] 与「提交前清理失败合并」的单元测试共用）：`remove_staging` 是可注入的
/// staging 清理口 —— 生产走 [`remove_staging_dir`]（`fs::remove_dir_all`），单元测试在这里注入失败以
/// 覆盖「提交前双故障合并」分支。
fn publish_with(
    path: &Path,
    display: &str,
    content: PublishContent<'_>,
    mode: Option<u32>,
    options: &PublishOptions,
    cancel: Option<&CancelToken>,
    remove_staging: &dyn Fn(&Path) -> io::Result<()>,
) -> Result<(), FsFault> {
    check_publish(options, cancel)?;
    let directory = path.parent().unwrap_or_else(|| Path::new("/"));
    stdfs::create_dir_all(directory).map_err(|error| write_failure(display, &error))?;
    check_publish(options, cancel)?;
    let base = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let staging_dir: PathBuf = directory.join(format!(
        ".{base}.{}.{}.tmpdir",
        STAGING_COUNTER.fetch_add(1, Ordering::Relaxed),
        staging_nonce()
    ));
    let temp_path: PathBuf = staging_dir.join(format!("{base}.tmp"));
    let mut staging_created = false;
    let attempt = (|| -> Result<(), FsFault> {
        let mut builder = stdfs::DirBuilder::new();
        builder.mode(0o700);
        builder
            .create(&staging_dir)
            .map_err(|error| write_failure(display, &error))?;
        staging_created = true;
        stdfs::set_permissions(&staging_dir, stdfs::Permissions::from_mode(0o700))
            .map_err(|error| write_failure(display, &error))?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp_path)
            .map_err(|error| write_failure(display, &error))?;
        stdfs::set_permissions(&temp_path, stdfs::Permissions::from_mode(0o600))
            .map_err(|error| write_failure(display, &error))?;
        match content {
            PublishContent::Text(text) => file.write_all(text.as_bytes()),
            PublishContent::Bytes(bytes) => file.write_all(bytes),
        }
        .map_err(|error| write_failure(display, &error))?;
        file.sync_all()
            .map_err(|error| write_failure(display, &error))?;
        if let Some(mode) = mode {
            stdfs::set_permissions(&temp_path, stdfs::Permissions::from_mode(mode))
                .map_err(|error| write_failure(display, &error))?;
        }
        drop(file);
        check_publish(options, cancel)?;
        if options.create_if_absent {
            if let Err(error) = stdfs::hard_link(&temp_path, path) {
                return Err(guarded_create_failure(&error, path, display));
            }
        } else {
            stdfs::rename(&temp_path, path).map_err(|error| write_failure(display, &error))?;
        }
        Ok(())
    })();
    if let Err(primary) = attempt {
        if staging_created {
            if let Err(cleanup) = remove_staging(&staging_dir) {
                // 提交前的清理失败是主错误的一部分（§11：主错消息带两个错，残留的 0700 staging 可见）。
                return Err(with_cleanup_failure(primary, &cleanup));
            }
        }
        return Err(primary);
    }
    // 目标已提交：staging 清理失败不改判（B18）。
    let _ = remove_staging(&staging_dir);
    Ok(())
}

/// 提交前双故障的合并失败（方案 §11；上游 `write failed (…) and temp cleanup failed (…)` 的同形口径）：
/// 码保持主错误的码，消息 = 主错消息 + `and temp cleanup failed (<清理错>)`。
fn with_cleanup_failure(primary: FsFault, cleanup: &io::Error) -> FsFault {
    FsFault::new(
        primary.code,
        format!("{} and temp cleanup failed ({cleanup})", primary.message),
    )
}

/// 生产用的 staging 清理口（[`publish`] 传它）：`fs::remove_dir_all`。
fn remove_staging_dir(staging_dir: &Path) -> io::Result<()> {
    stdfs::remove_dir_all(staging_dir)
}

/// 发布路径的取消检查：`cancellable` 为假时一次都不读令牌（提交点之后不回退）。
fn check_publish(options: &PublishOptions, cancel: Option<&CancelToken>) -> Result<(), FsFault> {
    if options.cancellable {
        check_aborted("write", cancel)
    } else {
        Ok(())
    }
}

/// staging 目录名的随机段（自实现的 xorshift64，不引 rand）：与进程内计数器一起保证同进程内唯一。
fn staging_nonce() -> u64 {
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0x9E37_79B9_7F4A_7C15);
    let mut value = seed
        ^ (STAGING_COUNTER
            .load(Ordering::Relaxed)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15));
    value ^= value << 13;
    value ^= value >> 7;
    value ^= value << 17;
    value
}

/// `create_if_absent` 的 `hard_link` 失败归码（上游 `guardedCreateFailure`）：看目标条目判撞已有 /
/// 非普通文件，其余归 `FS_IO_ERROR`。
fn guarded_create_failure(error: &io::Error, path: &Path, display: &str) -> FsFault {
    let existing = match stdfs::symlink_metadata(path) {
        Ok(meta) => Some(meta),
        Err(metadata_error) if super::read::is_absent(&metadata_error) => None,
        Err(metadata_error) => {
            return FsFault::new(
                FsErrorCode::FsIoError,
                format!("cannot write \"{display}\": {metadata_error}"),
            )
        }
    };
    if let Some(meta) = &existing {
        if !meta.is_file() {
            return FsFault::new(
                FsErrorCode::FsNotRegularFile,
                format!("cannot write \"{display}\": not a regular file"),
            );
        }
    }
    if existing.is_some() || error.raw_os_error() == Some(EEXIST) {
        return FsFault::new(
            FsErrorCode::FsNotObserved,
            format!("cannot overwrite existing \"{display}\" without reading it first"),
        );
    }
    FsFault::new(
        FsErrorCode::FsIoError,
        format!("cannot write \"{display}\": {error}"),
    )
}

/// `before` 的有界 LF 归一 basis（§6.4 / B20；上游 `basis`）：`max_bytes` 是**独占**上界（`size >= max` ⇒ 无）。
///
/// 取不到就回 `Ok(None)`（开不了 / 非普通 / 到上界 / 读时变大 / 含 NUL / 非法 UTF-8 / 描述符阶段 errno），
/// **可选 basis 永不弄失败一次已提交的变更**；取消照传（`read aborted`）。
///
/// # Errors
///
/// `FS_ABORTED`（取消令牌已触发）；其余错误都被吞成 `Ok(None)`。
pub fn basis(
    path: &Path,
    max_bytes: u64,
    cancel: Option<&CancelToken>,
) -> Result<Option<String>, FsFault> {
    check_aborted("read", cancel)?;
    let file = match File::open(path) {
        Ok(file) => file,
        Err(_) => return Ok(None),
    };
    check_aborted("read", cancel)?;
    let info = match file.metadata() {
        Ok(info) => info,
        Err(_) => return Ok(None),
    };
    check_aborted("read", cancel)?;
    if !info.is_file() || info.size() >= max_bytes {
        return Ok(None);
    }
    let opened_size = info.size();
    let mut buffer: Vec<u8> = vec![0u8; opened_size as usize + 1];
    let mut total = 0usize;
    while total < buffer.len() {
        check_aborted("read", cancel)?;
        let want = (buffer.len() - total).min(64 * 1024);
        let count = match (&file).read(&mut buffer[total..total + want]) {
            Ok(count) => count,
            Err(_) => return Ok(None),
        };
        if count == 0 {
            break;
        }
        total += count;
    }
    check_aborted("read", cancel)?;
    if total as u64 != opened_size {
        return Ok(None);
    }
    let display = path.to_string_lossy().into_owned();
    match decode_text(&buffer[..total], "edit", &display) {
        Ok(text) => Ok(Some(normalize_lf(&text))),
        Err(_not_text) => Ok(None),
    }
}
#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    /// 单元计数器（临时根名唯一；不碰进程 API —— `fs_local` 的白名单只放行 `std::fs`）。
    static UNIT_COUNTER: AtomicU64 = AtomicU64::new(0);

    /// **提交前**的 staging 清理失败要拼进主错消息（§11：提交前是主错误、消息带两个错，残留的 0700
    /// staging 不该悄悄消失）；**提交后**的清理失败降级为「不改判」（B18）。
    ///
    /// 清理口是可注入的（[`publish_with`] 的 `remove_staging`）：集成用例在 root 下没法让
    /// `remove_dir_all` 稳定失败，这里用恒失败的清理口把合并分支跑到。
    #[test]
    fn pre_commit_cleanup_failure_merges_and_post_commit_cleanup_failure_is_ignored() {
        let root = std::env::temp_dir().join(format!(
            "dsh-core-publish-cleanup-{}-{}",
            UNIT_COUNTER.fetch_add(1, Ordering::Relaxed),
            staging_nonce()
        ));
        stdfs::create_dir_all(&root).expect("a temp root");
        let stale_staging = |dir: &Path| -> bool {
            stdfs::read_dir(dir)
                .expect("list the temp root")
                .any(|entry| {
                    entry
                        .expect("an entry")
                        .file_name()
                        .to_string_lossy()
                        .ends_with(".tmpdir")
                })
        };

        // ① 提交前失败 + 清理失败：主错（createIfAbsent 撞已有 ⇒ FS_NOT_OBSERVED）+ 合并的清理错。
        let taken = root.join("taken.txt");
        stdfs::write(&taken, b"old").expect("write the existing target");
        let calls = Cell::new(0usize);
        let failing_cleanup = |_staging: &Path| -> io::Result<()> {
            calls.set(calls.get() + 1);
            Err(io::Error::other("injected cleanup failure"))
        };
        let fault = publish_with(
            &taken,
            "taken.txt",
            PublishContent::Text("new"),
            None,
            &PublishOptions {
                create_if_absent: true,
                cancellable: true,
            },
            None,
            &failing_cleanup,
        )
        .expect_err("createIfAbsent on an existing target fails");
        assert_eq!(calls.get(), 1, "the cleanup port ran once");
        assert_eq!(
            fault.code,
            FsErrorCode::FsNotObserved,
            "the merged fault keeps the primary code: {fault}"
        );
        assert!(
            fault
                .message
                .starts_with("cannot overwrite existing \"taken.txt\" without reading it first"),
            "{}",
            fault.message
        );
        assert!(
            fault
                .message
                .ends_with("and temp cleanup failed (injected cleanup failure)"),
            "the cleanup failure is visible in the primary message: {}",
            fault.message
        );
        assert_eq!(
            stdfs::read(&taken).expect("read the target"),
            b"old",
            "the existing target is untouched"
        );
        assert!(
            stale_staging(&root),
            "the leftover staging directory stays visible (the injected cleaner did not remove it)"
        );

        // ② 提交成功 + 清理失败：目标已提交，清理失败不改判（B18 口径），仍回 Ok。
        let fresh = root.join("fresh.txt");
        let calls = Cell::new(0usize);
        let failing_cleanup = |_staging: &Path| -> io::Result<()> {
            calls.set(calls.get() + 1);
            Err(io::Error::other("injected cleanup failure"))
        };
        publish_with(
            &fresh,
            "fresh.txt",
            PublishContent::Text("made"),
            None,
            &PublishOptions {
                create_if_absent: true,
                cancellable: true,
            },
            None,
            &failing_cleanup,
        )
        .expect("a committed publication ignores the staging cleanup failure");
        assert_eq!(calls.get(), 1, "the cleanup port ran once");
        assert_eq!(
            stdfs::read(&fresh).expect("read the fresh target"),
            b"made",
            "the target is published"
        );

        // 注入的清理口没真清：残留的 staging 由测试自己收掉。
        let _ = stdfs::remove_dir_all(&root);
    }
}
