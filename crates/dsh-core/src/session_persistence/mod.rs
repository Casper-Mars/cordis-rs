//! 持久化接缝（P1-02 方案 §6.2 / §4.1 / D-P1-02-01 / D-P1-02-07）：对应 TS `@deepseek-ai/dsh-session-persistence`。
//!
//! - [`SessionPersistence`]：`create` / `open` / `flush` / `stat` / `list` / `capabilities` / `reserve_deletion`
//!   七个面；服务键 [`SESSION_PERSISTENCE`]（`sessionPersistence`）的提供方实现它；
//! - [`handle`]：[`SessionHandle`]（`read` / `append` / `flush` / `close`），`create` / `open` 的产物；
//! - [`options`]：[`SessionPersistenceCreateOptions`] / [`SessionPersistenceOpenOptions`]（都带取消）与
//!   [`ParentSource`]（fork 的父来源）；
//! - [`errors`]：8 个新码的错误构造函数与 [`check_cancel`]（拒绝面的文案只在这里拼）。
//!
//! **本卡只定接口**（§4.1 / §10.1）：实现（JSONL 后端、租约、删除、stat / list 的行为）从 T2 起落在
//! `session_persistence_jsonl`；本模块不造任何具体后端。
//!
//! 契约要点（§6.2 / §6.7）：单线程（仓库不变式 1）、`close` 幂等、`flush` 空载安全、两个读句柄合法、
//! `reserve_deletion` 的 `release` 幂等、`delete` 之后 `release` 是空操作；`capabilities().delete == true`。
//! 取消（§6.1）：所有 IO 面在**开始前**检查令牌，已取消 → 一次存储访问都不发生。

use std::fmt;
use std::path::PathBuf;
use std::rc::Rc;

use cordis_core::{LocalBoxFuture, ServiceKey};

pub mod errors;
pub mod handle;
pub mod options;

use crate::cancel::CancelToken;
use crate::error::DshError;
use crate::session::{SessionHeader, SessionId, SessionLogOffset};

pub use errors::check_cancel;
pub use handle::SessionHandle;
pub use options::{ParentSource, SessionPersistenceCreateOptions, SessionPersistenceOpenOptions};

/// 服务键：`sessionPersistence`（TS 的 `ctx.sessionPersistence`）。
///
/// 提供方是持久化后端（T2 起的 `session_persistence_jsonl` 插件）；`session_data` 经
/// [`crate::session_data::SessionDataService::with_persistence`] 消费它。
pub const SESSION_PERSISTENCE: ServiceKey<Rc<dyn SessionPersistence>> =
    ServiceKey::new("sessionPersistence");

/// 打开既有会话的访问模式（`SessionAccess`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SessionAccess {
    /// 只读：不取得写所有权（同 id 可以同时有多个读句柄）。
    Read,
    /// 可写：独占（同进程已有写句柄 → `session.persistence_owned`；跨进程看 `session.lock`）。
    Write,
}

impl SessionAccess {
    /// 稳定短名（进错误消息 / 断言：`"read"` / `"write"`）。
    pub const fn as_str(self) -> &'static str {
        match self {
            SessionAccess::Read => "read",
            SessionAccess::Write => "write",
        }
    }
}

impl fmt::Display for SessionAccess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 后端能力（§6.2）：本期 `delete` 恒 `true`（D-P1-02 之后的后端都支持删除预约）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionPersistenceCapabilities {
    /// 是否支持 `reserveDeletion` / `delete`。
    pub delete: bool,
}

/// 会话产物的位置（`stat` / `list` 的 `location` 字段；当前后端恒 `kind = "jsonl"`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionLocation {
    /// 后端种类（`"jsonl"`）。
    pub kind: String,
    /// 会话产物路径（当前世代文件或会话目录，由后端定；对调用方不透明）。
    pub path: PathBuf,
}

/// 版本化产物的格式状态（D-P1-02-16：只看 header 与文件名即可判，不读全文）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum FormatStatus {
    /// 当前世代（v4），直接读。
    Current,
    /// 历史世代（< v4）：读打开在内存里迁移、写打开先发布（§5.8）。
    MigrationRequired,
}

impl FormatStatus {
    /// 稳定短名（`"current"` / `"migration-required"`）。
    pub const fn as_str(self) -> &'static str {
        match self {
            FormatStatus::Current => "current",
            FormatStatus::MigrationRequired => "migration-required",
        }
    }
}

/// 不透明修订令牌（D-P1-02-15）：**同一服务实例内可比**即可（`<文件身份>` 或 `<身份>:<历史语料摘要>`）。
///
/// 契约只承诺「可比」：别的服务实例算出来的值不保证与它相等；`Revision` 不进 JSON、不进 wire。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Revision(String);

impl Revision {
    /// 由后端给出的令牌文本造一个（不透明，调用方只比较、不解析）。
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// 令牌文本。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Revision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// 会话的持久化快照（`stat` / `list` 的条目，§6.2）。
#[derive(Debug, Clone, PartialEq)]
pub struct SessionPersistenceSnapshot {
    /// 已校验的会话头。
    pub header: SessionHeader,
    /// 版本化产物的格式状态（没有版本化产物时 `None`）。
    pub format_status: Option<FormatStatus>,
    /// 不透明修订令牌（同一服务实例内可比）。
    pub revision: Revision,
    /// 事件数（便宜时给；只读 header 就能给的后端给 `Some`，否则 `None`）。
    pub event_count: Option<SessionLogOffset>,
    /// 当前世代产物字节数（拿不到给 `None`）。
    pub size_bytes: Option<u64>,
    /// 产物位置（拿不到给 `None`）。
    pub location: Option<SessionLocation>,
}

/// 持久化后端（方案 §6.2）：`sessionPersistence` 服务的接口面。
///
/// 实现从 T2 起（JSONL 后端）；本卡不提供任何实现。对象安全，可放进 `Rc<dyn SessionPersistence>`。
pub trait SessionPersistence {
    /// 造新会话并取得写所有权；同 id 已存在 → `session.store_duplicate_id`；已取消 → 不碰存储。
    fn create(
        &self,
        header: SessionHeader,
        options: SessionPersistenceCreateOptions,
    ) -> LocalBoxFuture<'static, Result<Rc<dyn SessionHandle>, DshError>>;
    /// 打开既有会话；`Read` 不取得写所有权，`Write` 独占；找不到 → `session.persistence_not_found`。
    fn open(
        &self,
        id: &SessionId,
        access: SessionAccess,
        options: SessionPersistenceOpenOptions,
    ) -> LocalBoxFuture<'static, Result<Rc<dyn SessionHandle>, DshError>>;
    /// 服务级屏障：把所有活跃写句柄排空 + fsync；任一失败 → 首个错误上抛（其余照做）。
    fn flush(&self, cancel: Option<&CancelToken>) -> LocalBoxFuture<'static, Result<(), DshError>>;
    /// 查一个会话的快照；找不到回 `Ok(None)`（「不存在」不是错）。
    fn stat(
        &self,
        id: &SessionId,
        cancel: Option<&CancelToken>,
    ) -> LocalBoxFuture<'static, Result<Option<SessionPersistenceSnapshot>, DshError>>;
    /// 列出全部会话快照（顺序由后端定；调用方不得依赖顺序）。
    fn list(
        &self,
        cancel: Option<&CancelToken>,
    ) -> LocalBoxFuture<'static, Result<Vec<SessionPersistenceSnapshot>, DshError>>;
    /// 后端能力（本期 `delete == true`）。
    fn capabilities(&self) -> SessionPersistenceCapabilities;
    /// 预约删除：拿进程内 claim + 文件锁（若会话目录存在）；拿不到 → `session.persistence_owned`。
    fn reserve_deletion(
        &self,
        id: &SessionId,
        cancel: Option<&CancelToken>,
    ) -> LocalBoxFuture<'static, Result<Rc<dyn SessionDeletionReservation>, DshError>>;
}

/// 删除预约（§5.9）：`delete` 把会话目录移走再递归删；`release` 只释放（幂等，`delete` 之后再调是空操作）。
pub trait SessionDeletionReservation {
    /// 删除会话产物；`delete` 之后 `stat` 查不到、`open` 报 `session.persistence_not_found`。
    fn delete(&self) -> LocalBoxFuture<'static, Result<(), DshError>>;
    /// 只释放预约（幂等；`delete` 之后是空操作）。
    fn release(&self) -> LocalBoxFuture<'static, Result<(), DshError>>;
}
