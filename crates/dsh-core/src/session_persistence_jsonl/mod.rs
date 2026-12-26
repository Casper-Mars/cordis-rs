//! JSONL 持久化后端（P1-02 方案 §6.3 / §5.1 / §4.3 D-P1-02-02）：对应 TS `@deepseek-ai/dsh-session-persistence-jsonl`。
//!
//! **本卡（T1）只定 [`JsonlFileStore`] 接缝的形状**（trait 与它签名里用到的 [`LockGuard`] /
//! [`FileIdentity`]）：文件访问（读 / 写 / 追加 / fsync / 截断 / mkdir / 列目录 / stat / hard_link /
//! rename / 递归删除 / 文件锁 / 身份）一律经这个注入接缝走，`StdJsonlFileStore` 是唯一 `std::fs` 实现
//! （D-P1-02-02；fs 白名单见 `scripts/check-deps.sh` 的代码面 grep）。
//!
//! 模块内的其它落点（行型与扫描、路径布局、zstd 帧、世代与迁移、租约、删除、stat / list、插件、
//! `JsonlConfig` / `JsonlCompression`）从 T2 起逐卡加，方法实现也在那时补；本卡**不实现任何方法行为**、
//! 不造具体后端（卡边界：后端从 T2 起）。
//!
//! 接缝的加性约定（拆解计划 §5 第 9 条）：后来的卡只能**加方法**或改**默认实现**，不动已定形的签名。

use std::any::Any;
use std::fmt;
use std::path::{Path, PathBuf};

use crate::error::DshError;
use crate::session::UnixMillis;

/// T2 起的落点：不改本模块已定形的接缝形状，只在自己的文件里加读回面（§5.1 / §5.6 / §5.8 / §5.10）。
pub mod generation;
pub mod layout;
pub mod relationships;
pub mod row;
pub mod scan;
pub mod seq_ranges;
pub mod zstd;

pub use layout::{JsonlCompression, DEFAULT_COMPRESSION};

/// 文件身份（`dev` / `ino` / `size` / `mtime`）：`revision` 与「迁移期间源文件身份变了」的判据
/// （§5.8 / D-P1-02-15）。`mtime` 用 Unix 毫秒（与 [`UnixMillis`] 同口径）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileIdentity {
    /// 设备号（`metadata().dev()`）。
    pub dev: u64,
    /// inode 号（`metadata().ino()`）。
    pub ino: u64,
    /// 字节数。
    pub size: u64,
    /// 最后修改时刻（Unix 毫秒）。
    pub mtime: UnixMillis,
}

/// 独占文件锁的持有凭证（§5.9 的 `session.lock`）：锁随凭证存活，**Drop 即释放**。
///
/// 凭证只包住 store 自己的锁句柄（`StdJsonlFileStore` 放 `std::fs::File`，测试替身放占位）；
/// 取锁 / 放锁的实现与锁文件「从不删除」的口径归 T4 的 store 实现。锁文件本身不由凭证删除。
pub struct LockGuard {
    handle: Option<Box<dyn Any>>,
}

impl LockGuard {
    /// 包住 store 的锁句柄（Drop 时句柄被释放 → 解锁；提前释放就 `drop(guard)`）。
    pub fn new<T: 'static>(handle: T) -> Self {
        Self {
            handle: Some(Box::new(handle)),
        }
    }
}

impl fmt::Debug for LockGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LockGuard")
            .field("held", &self.handle.is_some())
            .finish()
    }
}

/// JSONL 后端的**文件访问注入接缝**（方案 §6.3）。
///
/// `StdJsonlFileStore` 是唯一的 `std::fs` 实现（D-P1-02-02）；测试用内存替身（含失败注入）。
/// 所有方法都是同步的（单线程 crate，长循环靠边界检查让出，没有 worker 线程）；失败一律回
/// `session.persistence_io`（构造走 [`crate::session_persistence::errors::persistence_io`]）。
pub trait JsonlFileStore {
    /// 整份读回（文件不存在是 IO 失败，回 `session.persistence_io`；调用方可先用 [`JsonlFileStore::size`] 判存在）。
    fn read(&self, path: &Path) -> Result<Vec<u8>, DshError>;
    /// 覆盖写（首次落盘；父目录须已存在）。
    fn write_all(&self, path: &Path, bytes: &[u8]) -> Result<(), DshError>;
    /// 追加写（一帧 / 一批事件）。
    fn append(&self, path: &Path, bytes: &[u8]) -> Result<(), DshError>;
    /// 截断到 `len` 字节（写前截撕裂尾 / 回滚失败的追加）。
    fn truncate(&self, path: &Path, len: u64) -> Result<(), DshError>;
    /// fsync 一个文件（持久性屏障）。
    fn sync(&self, path: &Path) -> Result<(), DshError>;
    /// 逐级建目录（已存在不报错）。
    fn mkdir_all(&self, path: &Path) -> Result<(), DshError>;
    /// 列目录项（不存在 → 空；顺序不保证）。
    fn list_dir(&self, path: &Path) -> Result<Vec<PathBuf>, DshError>;
    /// 文件大小（不存在 → `Ok(None)`）。
    fn size(&self, path: &Path) -> Result<Option<u64>, DshError>;
    /// 硬链接（发布用，D-P1-02-05）：**已存在即冲突**（回 `session.migration_conflict`），不静默覆盖。
    fn hard_link(&self, from: &Path, to: &Path) -> Result<(), DshError>;
    /// 改名（删除时把目录移到一边；同目录内原子）。
    fn rename(&self, from: &Path, to: &Path) -> Result<(), DshError>;
    /// 删一个文件（不存在不报错）。
    fn remove_file(&self, path: &Path) -> Result<(), DshError>;
    /// 递归删目录（不存在不报错）。
    fn remove_dir_all(&self, path: &Path) -> Result<(), DshError>;
    /// 取独占文件锁（`try_lock`，非阻塞）：拿不到 → `session.persistence_owned`；锁文件从不删除。
    fn open_lock(&self, path: &Path) -> Result<LockGuard, DshError>;
    /// 文件身份（`dev` / `ino` / `size` / `mtime`；文件不存在 → `Ok(None)`）。
    fn identity(&self, path: &Path) -> Result<Option<FileIdentity>, DshError>;
}
