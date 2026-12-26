//! JSONL 持久化后端（P1-02 方案 §6.3 / §5.1 / §4.3 D-P1-02-02）：对应 TS `@deepseek-ai/dsh-session-persistence-jsonl`。
//!
//! [`JsonlFileStore`] 是**文件访问的注入接缝**（T1 定形）：读 / 写 / 追加 / fsync / 截断 / mkdir / 列目录 /
//! is_dir / stat / hard_link / rename / 递归删除 / 文件锁 / 身份一律经它走，[`StdJsonlFileStore`] 是唯一的
//! `std::fs` 实现（D-P1-02-02；fs 白名单见 `scripts/check-deps.sh` 的代码面 grep —— 本目录只放行
//! `std::fs`；process / net 仍禁）。
//!
//! 落点逐卡加（拆解计划 §5 第 9 条：后来的卡只能**加方法**或改**默认实现**，不动已定形的签名）：
//!
//! | 卡 | 文件 | 内容 |
//! |---|---|---|
//! | T1 | 本文件 | 接缝形状（`JsonlFileStore` / `LockGuard` / `FileIdentity`） |
//! | T2 | [`row`] / [`scan`] / [`seq_ranges`] / [`layout`] / [`generation`] / [`relationships`] | 行型、扫描、继承切点、路径布局、世代拒绝序、关系账本 |
//! | T3 | [`zstd`] | zstd 帧扫描 / 编解码 / 撕裂帧恢复 |
//! | T4 | [`store`] / [`lease`] / [`deletion`] / [`surface`] / [`backend`] | 跨进程写租约、删除预约、会话面（`stat` / `list` / `pending`）、`JsonlConfig` + 后端本体 |
//! | T5 | [`mod@write`] / [`plugin`] / [`backend`] | 写入面（惰性落盘 / 首次物化取锁 / 追加两档 / 失败回滚 / fsync / 失败闩 / 撕裂尾修复）、live 路由三监听与卸载收尾（插件） |
//! | T6 | [`backend`] / [`relationships`] | fork（`parentSource`：父前缀 + continuation、先等父写句柄落盘、父前缀不足的拒）、fork-result 形状校验 |
//!
//! 本模块的边界（§5.9 / §6.2 / §7.8）：**不在**投影 / 检查点（T7）、**不在**迁移链
//! （另立卡 —— 历史世代照拒，`session.format_unsupported`）。fork 的**表面回放**不在这里（数据层
//! `session_data_persisted` 先用 P1-01 的 Restore 口径回放，再叫后端落字节）。

use std::any::Any;
use std::fmt;
use std::path::{Path, PathBuf};

use crate::error::DshError;
use crate::session::UnixMillis;

/// T4 的落点：`StdJsonlFileStore`（唯一 `std::fs` 实现）、写租约、删除预约、会话面与后端本体。
pub mod backend;
pub mod deletion;
pub mod lease;
pub mod store;
pub mod surface;

/// T5 的落点：写入面（编码 / 物化 / 追加 / 回滚）与 live 路由插件（三监听 + 卸载收尾）。
pub mod plugin;
pub mod write;

/// T2 起的落点：不改本模块已定形的接缝形状，只在自己的文件里加读回面（§5.1 / §5.6 / §5.8 / §5.10）。
pub mod generation;
pub mod layout;
pub mod relationships;
pub mod row;
pub mod scan;
pub mod seq_ranges;
pub mod zstd;

pub use backend::{JsonlConfig, JsonlSessionHandle, JsonlSessionPersistence};
pub use layout::{JsonlCompression, DEFAULT_COMPRESSION};
pub use lease::{SessionWriteLease, LEASE_FILENAME};
pub use plugin::JsonlSessionPersistencePlugin;
pub use store::StdJsonlFileStore;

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
/// **丢不得**：`#[must_use]` 是给写所有权加的一道编译期提醒 —— 丢掉凭证等于**立刻放锁**
/// （Drop 即解锁），另一个写方随即能抢走 `session.lock`，所以 `let _ = store.open_lock(..)`
/// 或忽略返回值会让 rustc 报 `unused_must_use`。凭证要活到写完为止
/// （`SessionWriteLease` 就是这么持有它的）。
///
/// 凭证只包住 store 自己的锁句柄（`StdJsonlFileStore` 放 `std::fs::File`，测试替身放占位）；
/// 取锁 / 放锁的实现与锁文件「从不删除」的口径归 T4 的 store 实现。锁文件本身不由凭证删除。
#[must_use = "dropping a LockGuard releases the write lease immediately (Drop unlocks); keep it alive while you write"]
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
    /// 是不是目录（**走 store**：`Path::is_dir` 会绕开注入接缝直接问文件系统）。加性方法（T4）：
    /// 根下的项目目录与项目目录下的会话目录要按目录筛，散落的文件跳过。
    fn is_dir(&self, path: &Path) -> Result<bool, DshError>;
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
