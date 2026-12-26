//! `StdJsonlFileStore`：[`JsonlFileStore`] 的唯一 `std::fs` 实现（方案 §6.3 /
//! D-P1-02-02）。
//!
//! 本模块是本 crate 里**唯一**碰 `std::fs` 的地方（`scripts/check-deps.sh` 的代码面 grep 只放行
//! `crates/dsh-core/src/session_persistence_jsonl/` 的 `std::fs`；process / net 仍禁 —— 那两个名字在本目录里
//! 连注释都不许出现，grep 是按字面匹配的）。
//! 所有失败都归成 `session.persistence_io`（`operation` + 路径 + 原错，§6.6），「已存在」在
//! `hard_link` 上归成 `session.migration_conflict`、在 `open_lock` 上归成 `session.persistence_owned`
//! （两处的完整文案带 id 的那一份由调用方 — 租约 / 发布 — 用 `session_persistence::errors` 重拼）。
//!
//! 文件锁用 `std::fs::File::try_lock`（独占、非阻塞，Rust 1.89 起稳定；D-P1-02-04：不用 unsafe、
//! 不引锁 crate）：`flock` 语义，进程死由内核释放，锁文件**从不删除**（§5.9）。

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use crate::error::{DshError, ErrorCode};
use crate::session::UnixMillis;
use crate::session_persistence::errors;

use super::{FileIdentity, JsonlFileStore, LockGuard};

/// `JsonlFileStore` 的 `std::fs` 实现（无状态；句柄 / 锁凭证活在自己的返回值里）。
#[derive(Debug, Clone, Copy, Default)]
pub struct StdJsonlFileStore;

impl StdJsonlFileStore {
    /// 造一个 store（无状态，可复用）。
    pub const fn new() -> Self {
        Self
    }
}

/// `std::io::Error` 的 `kind` 是不是「东西不在」（删除 / 列目录的幂等面用它）。
fn is_not_found(error: &std::io::Error) -> bool {
    error.kind() == ErrorKind::NotFound
}

/// 文件的 Unix 毫秒 mtime（拿不到 / 早于 1970 时给 0）。
fn mtime_millis(metadata: &fs::Metadata) -> UnixMillis {
    let millis = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        });
    UnixMillis::new(millis)
}

/// 文件身份（`dev` / `ino` / `size` / `mtime`；§5.8 / D-P1-02-15）。
#[cfg(unix)]
fn identity_of(metadata: &fs::Metadata) -> FileIdentity {
    use std::os::unix::fs::MetadataExt;
    FileIdentity {
        dev: metadata.dev(),
        ino: metadata.ino(),
        size: metadata.len(),
        mtime: mtime_millis(metadata),
    }
}

/// 非 unix 没有 `dev` / `ino`：退到 0（`revision` 仍在同一实例内可比，只是跨文件可能撞）。
#[cfg(not(unix))]
fn identity_of(metadata: &fs::Metadata) -> FileIdentity {
    FileIdentity {
        dev: 0,
        ino: 0,
        size: metadata.len(),
        mtime: mtime_millis(metadata),
    }
}

/// 取独占文件锁失败时的那一条 `session.persistence_owned`（带 `session.lock` 的路径，§6.6）。
///
/// 调用方（[`super::lease`]）知道会话 id，会用 `errors::persistence_owned_by_lock` 重拼成带 id 的
/// 那一条；这里只保证码对、路径在。
fn lock_held(path: &Path) -> DshError {
    DshError::new(
        ErrorCode::PersistenceOwned,
        format!(
            "the write lease at \"{}\" is held by another writer (expected an unlocked lease; the lease file is never removed)",
            path.display()
        ),
    )
}

impl JsonlFileStore for StdJsonlFileStore {
    fn read(&self, path: &Path) -> Result<Vec<u8>, DshError> {
        fs::read(path).map_err(|error| errors::persistence_io("read", path, error))
    }

    fn write_all(&self, path: &Path, bytes: &[u8]) -> Result<(), DshError> {
        fs::write(path, bytes).map_err(|error| errors::persistence_io("write", path, error))
    }

    fn append(&self, path: &Path, bytes: &[u8]) -> Result<(), DshError> {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|error| errors::persistence_io("append", path, error))?;
        file.write_all(bytes)
            .map_err(|error| errors::persistence_io("append", path, error))
    }

    fn truncate(&self, path: &Path, len: u64) -> Result<(), DshError> {
        let file = OpenOptions::new()
            .write(true)
            .open(path)
            .map_err(|error| errors::persistence_io("truncate", path, error))?;
        file.set_len(len)
            .map_err(|error| errors::persistence_io("truncate", path, error))
    }

    fn sync(&self, path: &Path) -> Result<(), DshError> {
        // 文件与目录都走这一个入口（写入面的「目录 fsync」要它：新 link 的目录项在幂之前
        // 不算持久）。目录不能以写模式打开（EISDIR），退回只读打开后再 sync_all。
        let file = match OpenOptions::new().write(true).open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::IsADirectory => OpenOptions::new()
                .read(true)
                .open(path)
                .map_err(|error| errors::persistence_io("fsync", path, error))?,
            Err(error) => return Err(errors::persistence_io("fsync", path, error)),
        };
        file.sync_all()
            .map_err(|error| errors::persistence_io("fsync", path, error))
    }

    fn mkdir_all(&self, path: &Path) -> Result<(), DshError> {
        fs::create_dir_all(path).map_err(|error| errors::persistence_io("mkdir", path, error))
    }

    fn list_dir(&self, path: &Path) -> Result<Vec<PathBuf>, DshError> {
        let entries = match fs::read_dir(path) {
            Ok(entries) => entries,
            Err(error) if is_not_found(&error) => return Ok(Vec::new()),
            Err(error) => return Err(errors::persistence_io("list_dir", path, error)),
        };
        let mut out = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| errors::persistence_io("list_dir", path, error))?;
            out.push(entry.path());
        }
        Ok(out)
    }

    fn is_dir(&self, path: &Path) -> Result<bool, DshError> {
        // 不跟随符号链接（symlink_metadata）：指向会话目录的链接不算一个会话目录
        // （list 不该把链接当会话列出来，删除也不该顺着链接删到别处）。
        match fs::symlink_metadata(path) {
            Ok(metadata) => Ok(metadata.is_dir()),
            Err(error) if is_not_found(&error) => Ok(false),
            Err(error) => Err(errors::persistence_io("stat", path, error)),
        }
    }

    fn size(&self, path: &Path) -> Result<Option<u64>, DshError> {
        match fs::metadata(path) {
            Ok(metadata) => Ok(Some(metadata.len())),
            Err(error) if is_not_found(&error) => Ok(None),
            Err(error) => Err(errors::persistence_io("stat", path, error)),
        }
    }

    fn hard_link(&self, from: &Path, to: &Path) -> Result<(), DshError> {
        match fs::hard_link(from, to) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => Err(DshError::new(
                ErrorCode::MigrationConflict,
                format!(
                    "cannot publish \"{}\" from \"{}\": the target already exists (another writer published it first)",
                    to.display(),
                    from.display()
                ),
            )),
            Err(error) => Err(errors::persistence_io("hard_link", to, error)),
        }
    }

    fn rename(&self, from: &Path, to: &Path) -> Result<(), DshError> {
        fs::rename(from, to).map_err(|error| errors::persistence_io("rename", to, error))
    }

    fn remove_file(&self, path: &Path) -> Result<(), DshError> {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if is_not_found(&error) => Ok(()),
            Err(error) => Err(errors::persistence_io("remove_file", path, error)),
        }
    }

    fn remove_dir_all(&self, path: &Path) -> Result<(), DshError> {
        match fs::remove_dir_all(path) {
            Ok(()) => Ok(()),
            Err(error) if is_not_found(&error) => Ok(()),
            Err(error) => Err(errors::persistence_io("remove_dir_all", path, error)),
        }
    }

    fn open_lock(&self, path: &Path) -> Result<LockGuard, DshError> {
        // 锁文件从不删除；取锁失败（`WouldBlock`）→ `session.persistence_owned`。
        //
        // 三次尝试（照 TS `SessionWriteLease.acquire`）：刚释放锁的一方可能把锁文件换掉了新 inode，
        // 锁住的那个 inode 已不在该路径上 → 关掉重开；稳态一遍就成。
        for _ in 0..3 {
            let file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .open(path)
                .map_err(|error| errors::persistence_io("open_lock", path, error))?;
            match file.try_lock() {
                Ok(()) => {}
                Err(fs::TryLockError::WouldBlock) => return Err(lock_held(path)),
                Err(fs::TryLockError::Error(error)) => {
                    return Err(errors::persistence_io("open_lock", path, error))
                }
            }
            // 锁住之后核对：还在这个路径上的那个文件是不是我锁的这一个（inode 对不上就重来）。
            let held = file
                .metadata()
                .map_err(|error| errors::persistence_io("open_lock", path, error))?;
            let current = match fs::metadata(path) {
                Ok(metadata) => Some(metadata),
                Err(error) if is_not_found(&error) => None,
                Err(error) => return Err(errors::persistence_io("open_lock", path, error)),
            };
            if let Some(current) = current {
                let held = identity_of(&held);
                let current = identity_of(&current);
                if held.dev == current.dev && held.ino == current.ino {
                    return Ok(LockGuard::new(file));
                }
            }
            // 没拿到「路径上那个 inode」的锁：drop 掉 file 即解锁，下一遍再来。
        }
        Err(lock_held(path))
    }

    fn identity(&self, path: &Path) -> Result<Option<FileIdentity>, DshError> {
        match fs::metadata(path) {
            Ok(metadata) => Ok(Some(identity_of(&metadata))),
            Err(error) if is_not_found(&error) => Ok(None),
            Err(error) => Err(errors::persistence_io("identity", path, error)),
        }
    }
}
