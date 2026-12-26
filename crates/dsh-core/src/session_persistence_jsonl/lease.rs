//! 写租约（方案 §5.9 / AC8）：`<session dir>/session.lock` 的跨进程独占锁 + 同进程写句柄表。
//!
//! 基线 `session-persistence-jsonl/src/lease.ts`（`SessionWriteLease`）：内核级的独占锁，**进程死由
//! 内核释放**；**锁文件从不删除**（删了会让别的持有者在一个新 inode 上「锁住空气」）；**新会话只在
//! 第一次写时取锁**（`create` 不取，写打开即取）。
//!
//! 本模块只管**文件那一半**（跨进程）；**同进程**那一半（同 id 第二个写句柄 → `persistence_owned`）
//! 是 [`super::backend`] 的写句柄表 —— 两者分开，文件锁不替进程内的判据背书。
//!
//! 取锁失败 → `session.persistence_owned`，消息带 **id + `session.lock` 的路径**（§6.6）；store 回上来
//! 的那一条只有路径，这里按 id 重拼。
//!
//! 与 TS 的差异（逐条都是替代，不是行为差异，§5.11）：`tryLockExclusive(fd)` → `File::try_lock`
//! （`flock` 语义、非阻塞）；Win32 信号量那一支没有（`File::try_lock` 自己跨平台）；`SessionWriteLease`
//! 的 `release()` → 持有凭证的 `Drop`（也可显式 `release()`，幂等）。

use std::path::{Path, PathBuf};

use crate::error::{DshError, ErrorCode};
use crate::session::SessionId;
use crate::session_persistence::errors;

use super::{JsonlFileStore, LockGuard};

/// 会话目录里的锁文件名（TS 的 `LEASE_FILENAME`）：**从不删除**。
pub const LEASE_FILENAME: &str = "session.lock";

/// 一份已持有的写锁（凭证活着就锁着，`release` / Drop 即解锁）。
#[derive(Debug)]
pub struct SessionWriteLease {
    path: PathBuf,
    guard: Option<LockGuard>,
}

impl SessionWriteLease {
    /// 取一个会话目录的独占写锁（目录不存在时建出来 —— 与 TS `mkdir(dir, 0o700)` 同口径：
    /// 锁可以先把会话目录造出来）。
    ///
    /// # Errors
    ///
    /// `session.persistence_owned`（另一个进程 / 另一个句柄持着锁；消息带 id + `session.lock` 路径）、
    /// `session.persistence_io`（建目录 / 开文件失败）。
    pub fn acquire(
        store: &dyn JsonlFileStore,
        dir: &Path,
        id: &SessionId,
    ) -> Result<Self, DshError> {
        let path = dir.join(LEASE_FILENAME);
        store.mkdir_all(dir)?;
        let guard = store.open_lock(&path).map_err(|error| {
            if error.code() == ErrorCode::PersistenceOwned {
                errors::persistence_owned_by_lock(id, &path)
            } else {
                error
            }
        })?;
        Ok(Self {
            path,
            guard: Some(guard),
        })
    }

    /// 锁文件的路径（`<session dir>/session.lock`）。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 是否还持着锁（`release` 之后为 `false`）。
    pub fn is_held(&self) -> bool {
        self.guard.is_some()
    }

    /// 放锁（幂等）：drop 掉锁句柄即解锁。**不动锁文件**（§5.9）。
    pub fn release(&mut self) {
        self.guard = None;
    }
}
