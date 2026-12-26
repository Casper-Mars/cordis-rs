//! 拒绝面：P1-02 的 8 个新码的错误构造函数（方案 §6.6 的「消息必须含」逐条落在这里）。
//!
//! 后端（T2 起的 `session_persistence_jsonl`）与会话数据层只调这里的构造函数，不各自拼文案：
//! 码稳定、文案可变，但**每条消息都要回答三个问题**（§6.6 的规则）：路径或 id、行号或 seq / 规则、期望值。
//! 用例按码 + 消息片段断言。

use std::fmt;
use std::path::Path;

use crate::cancel::{CancelReason, CancelToken};
use crate::error::{DshError, ErrorCode};
use crate::session::SessionId;

/// `session.persistence_not_found`：`open` / `stat` 找不到会话（目录 / 文件不存在）。
///
/// 消息含 **id + 根目录 + 「本后端只认规范世代文件名」**（§6.6）。
pub fn persistence_not_found(id: &SessionId, root: &Path) -> DshError {
    DshError::new(
        ErrorCode::PersistenceNotFound,
        format!(
            "session \"{id}\" not found under root \"{}\": expected a canonical generation file (session.jsonl, session.vN.jsonl, session.v4.jsonl or session.v4.jsonl.zstd); this backend only recognises canonical generation file names",
            root.display()
        ),
    )
}

/// `session.persistence_owned`（进程内那一支）：同进程已有写句柄。
///
/// 消息含 **id + 谁的锁（进程内写句柄）**（§6.6）。
pub fn persistence_owned_in_process(id: &SessionId) -> DshError {
    DshError::new(
        ErrorCode::PersistenceOwned,
        format!(
            "session \"{id}\" already has a writer: an in-process write handle owns it (expected at most one write handle per session id)"
        ),
    )
}

/// `session.persistence_owned`（跨进程那一支）：`session.lock` 的独占锁被占。
///
/// 消息含 **id + 谁的锁（`session.lock` 的路径）**（§6.6）。
pub fn persistence_owned_by_lock(id: &SessionId, lock_path: &Path) -> DshError {
    DshError::new(
        ErrorCode::PersistenceOwned,
        format!(
            "session \"{id}\" already has a writer: the write lease \"session.lock\" at \"{}\" is held by another writer (expected an unlocked lease)",
            lock_path.display()
        ),
    )
}

/// `session.persistence_closed`：已关闭的句柄上做任何操作（`close` 自身幂等、不报错）。
///
/// 消息含 **id + 操作名**（§6.6）。
pub fn persistence_closed(id: &SessionId, operation: &str) -> DshError {
    DshError::new(
        ErrorCode::PersistenceClosed,
        format!(
            "session \"{id}\" handle is closed: {operation} is not allowed after close (expected an open handle; close itself is idempotent)"
        ),
    )
}

/// `session.persistence_io`：读写 / 建目录 / fsync / 截断 / link / 删失败。
///
/// 消息含 **操作名 + 路径 + 原错**（§6.6）；`cause` 传底层错误的 `Display`（IO 错误直接传）。
pub fn persistence_io(operation: &str, path: &Path, cause: impl fmt::Display) -> DshError {
    DshError::new(
        ErrorCode::PersistenceIo,
        format!(
            "session persistence io \"{operation}\" failed at \"{}\": {cause}",
            path.display()
        ),
    )
}

/// `session.format_unsupported`：世代 > 当前、两种后缀都叫当前世代、`version` ≠ 4、迁移段拒、已退休形状。
///
/// 消息含 **路径 + 版本或编码 + 方向（升级 / 无迁移路径 / 哪一段迁移拒）**（§6.6）；
/// `version_or_encoding` 与 `direction` 由调用点给准确的那一句。
pub fn format_unsupported(path: &Path, version_or_encoding: &str, direction: &str) -> DshError {
    DshError::new(
        ErrorCode::FormatUnsupported,
        format!(
            "session file \"{}\" uses an unsupported format: {version_or_encoding}; {direction}",
            path.display()
        ),
    )
}

/// `session.cancelled`：取消令牌已触发（调用点知道操作名与会话 id 时用它）。
///
/// 消息含 **操作名 + id + reason**（§6.6），reason 另外进 `context`（§6.1）。
pub fn cancelled(operation: &str, id: &SessionId, reason: &CancelReason) -> DshError {
    DshError::new(
        ErrorCode::Cancelled,
        format!(
            "session \"{id}\" {operation} was not started: the cancel token was already triggered (reason: {reason}); no storage access was made"
        ),
    )
    .with_context(DshError::new(
        ErrorCode::Cancelled,
        format!("cancel reason: {reason}"),
    ))
}

/// 取消边界检查（§6.1）：`None` / 未触发 → `Ok`；已触发 → `session.cancelled`（含操作名 + id + reason）。
///
/// 所有 I/O 面在**开始前**过这一条：已取消 → 一次存储访问都不发生（D-P1-02-07）。
///
/// # Errors
///
/// `session.cancelled`：令牌已触发。
pub fn check_cancel(
    cancel: Option<&CancelToken>,
    operation: &str,
    id: &SessionId,
) -> Result<(), DshError> {
    match cancel.and_then(CancelToken::reason) {
        None => Ok(()),
        Some(reason) => Err(cancelled(operation, id, &reason)),
    }
}

/// `session.migration_source_changed`：迁移期间源文件身份变了，或 v3→v4 的父会话子集合变了。
///
/// 消息含 **id + 源路径 + 哪个子会话 / 哪种变化**（§6.6）；`change` 传准确的那一句。
pub fn migration_source_changed(id: &SessionId, source_path: &Path, change: &str) -> DshError {
    DshError::new(
        ErrorCode::MigrationSourceChanged,
        format!(
            "session \"{id}\" migration aborted: source \"{}\" changed during migration ({change}); nothing was published",
            source_path.display()
        ),
    )
}

/// `session.migration_conflict`：发布时目标世代已存在（另一个进程先发布）。
///
/// 消息含 **id + 目标路径**（§6.6）。
pub fn migration_conflict(id: &SessionId, target_path: &Path) -> DshError {
    DshError::new(
        ErrorCode::MigrationConflict,
        format!(
            "session \"{id}\" migration cannot publish: target generation \"{}\" already exists (another writer published it first)",
            target_path.display()
        ),
    )
}
