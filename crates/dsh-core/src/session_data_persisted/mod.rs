//! 持久 SessionData（P1-02 方案 §6.4 / §7.3 / §4.1）：对应 TS `@deepseek-ai/dsh-session-data-persisted`。
//!
//! - [`data`]：[`PersistedSessionData`]（句柄绑定、未落盘后缀的 `flush` / `close`、只读快照）；
//! - [`closers`]：崩溃修复 closer（`interrupted_turn_closers` / `open_turn_closers`，照 TS `repair.ts`）；
//! - [`plugin`]：[`PersistedSessionDataPlugin`]（`sessionPersistence` 在场时提供带后端的 `ctx.sessionData`）。
//!
//! **打开路径（§7.3）**：
//! - `open(Read)`：`persistence.open(id, Read)` → `handle.read(0, None, cancel)` → `handle.close()` →
//!   只读数据（**不写**：closer 只留在内存里）；
//! - `open(Write)`：`persistence.open(id, Write)` → 读回 → 合成 closer（有就 `handle.append(closers)`）→
//!   可写数据（句柄绑在里面，`stored_count` = 已落盘条数）；
//! - 任一步失败都先 `handle.close()` 再上抛原错；**等写句柄期间被取消 → 迟到的写句柄也要关掉**
//!   （不泄漏写所有权，AC9）；
//! - `create`：`persistence.create(header, options)` → 读回合法前缀（新会话是空的）→ 可写数据。

pub mod closers;
pub mod data;
pub mod plugin;

use std::rc::Rc;

use crate::cancel::CancelToken;
use crate::error::DshError;
use crate::session::{SessionEvent, SessionId, SessionLogOffset};
use crate::session_data::state::StateTable;
use crate::session_data::SessionData;
use crate::session_persistence::errors::{self, check_cancel};
use crate::session_persistence::{
    SessionAccess, SessionHandle, SessionPersistence, SessionPersistenceOpenOptions,
};

pub use closers::{
    interrupted_turn_closers, open_turn_closers, OpenTurnCloseCause, ToolCallRecovery,
    TOOL_NOT_STARTED, TOOL_OUTCOME_UNKNOWN,
};
pub use data::PersistedSessionData;
pub use plugin::PersistedSessionDataPlugin;

/// 取消令牌已触发时那一条 `session.cancelled`（操作名 + id + reason 都在消息与 context 里）。
fn cancelled(operation: &str, id: &SessionId, cancel: Option<&CancelToken>) -> Option<DshError> {
    let reason = cancel?.reason()?;
    Some(errors::cancelled(operation, id, &reason))
}

/// `create` 之后：句柄是权威来源（header / 继承计数 / 合法前缀都从它来），绑成可写持久数据。
///
/// 句柄还没落过任何事件（`stored_count = 0`）：种子 / 继承标记 / closer 这些进表之前的事件由数据层的
/// `flush` 送进句柄，进表之后的 live 事件由后端的 `session/event` 监听送。
///
/// # Errors
///
/// 句柄读回失败（原错上抛；先把句柄关掉）。
pub(crate) async fn bind_created(
    handle: Rc<dyn SessionHandle>,
    cancel: Option<&CancelToken>,
    table: Rc<StateTable>,
) -> Result<Rc<dyn SessionData>, DshError> {
    let events = match handle.read(SessionLogOffset::new(0), None, cancel).await {
        Ok(events) => events,
        Err(error) => {
            let _ = handle.close().await;
            return Err(error);
        }
    };
    let data = PersistedSessionData::writable(
        handle.header().clone(),
        handle.inherited_event_count(),
        events,
        table,
        handle,
        0,
    );
    Ok(Rc::new(data) as Rc<dyn SessionData>)
}

/// `open(Read)`：读回 + 关句柄 → 只读数据（closer 只留在内存里：**读打开不写**，§7.3）。
///
/// # Errors
///
/// `session.cancelled`（开始前已取消 / 读回期间被取消）、后端上抛的码；失败前先把句柄关掉。
pub(crate) async fn open_read(
    persistence: &Rc<dyn SessionPersistence>,
    id: &SessionId,
    cancel: Option<&CancelToken>,
) -> Result<Rc<dyn SessionData>, DshError> {
    check_cancel(cancel, "open", id)?;
    let handle = persistence
        .open(
            id,
            SessionAccess::Read,
            SessionPersistenceOpenOptions {
                cancel: cancel.cloned(),
            },
        )
        .await?;
    let events = match handle.read(SessionLogOffset::new(0), None, cancel).await {
        Ok(events) => events,
        Err(error) => {
            let _ = handle.close().await;
            return Err(error);
        }
    };
    if let Some(error) = cancelled("open", id, cancel) {
        let _ = handle.close().await;
        return Err(error);
    }
    handle.close().await?;
    let stored_len = events.len() as u64;
    let values: Vec<SessionEvent> = events.iter().map(|event| (**event).clone()).collect();
    let closers = interrupted_turn_closers(&values)?;
    let mut all = events;
    all.extend(closers.into_iter().map(Rc::new));
    let data = PersistedSessionData::readonly(
        handle.header().clone(),
        handle.inherited_event_count(),
        all,
        SessionLogOffset::new(stored_len),
    );
    Ok(Rc::new(data) as Rc<dyn SessionData>)
}

/// `open(Write)`：取句柄 → 读回 → 合成 closer 并落盘（有才写）→ 可写持久数据。
///
/// 取消（AC9）：开始前已取消 → 不碰存储；**等写句柄期间被取消 → 迟到的写句柄被关掉**（不泄漏写所有权）。
///
/// # Errors
///
/// `session.cancelled`、后端上抛的码、closer 落盘失败；失败前先把句柄关掉。
pub(crate) async fn open_write(
    persistence: &Rc<dyn SessionPersistence>,
    id: &SessionId,
    cancel: Option<&CancelToken>,
    table: Rc<StateTable>,
) -> Result<Rc<dyn SessionData>, DshError> {
    check_cancel(cancel, "open", id)?;
    let handle = persistence
        .open(
            id,
            SessionAccess::Write,
            SessionPersistenceOpenOptions {
                cancel: cancel.cloned(),
            },
        )
        .await?;
    if let Some(error) = cancelled("open", id, cancel) {
        // 等写句柄期间被取消：句柄迟到地到达，也必须关掉。
        let _ = handle.close().await;
        return Err(error);
    }
    match repair_write(&handle, id, cancel, table).await {
        Ok(data) => Ok(data),
        Err(error) => {
            let _ = handle.close().await;
            Err(error)
        }
    }
}

/// `open(Write)` 拿到句柄之后的那一段：读回 → closer → 落盘 → 绑成可写数据。
async fn repair_write(
    handle: &Rc<dyn SessionHandle>,
    id: &SessionId,
    cancel: Option<&CancelToken>,
    table: Rc<StateTable>,
) -> Result<Rc<dyn SessionData>, DshError> {
    let read = handle.read(SessionLogOffset::new(0), None, cancel).await?;
    if let Some(error) = cancelled("open", id, cancel) {
        return Err(error);
    }
    let values: Vec<SessionEvent> = read.iter().map(|event| (**event).clone()).collect();
    let closers = interrupted_turn_closers(&values)?;
    let mut events = read;
    if !closers.is_empty() {
        let closers: Vec<Rc<SessionEvent>> = closers.into_iter().map(Rc::new).collect();
        // 先把 closer 写进日志（崩溃修复的「写」半边，§7.3：closer 在 Session 进表之前就落盘）。
        handle.append(closers.clone(), cancel).await?;
        events.extend(closers);
    }
    let stored_count = events.len() as u64;
    let data = PersistedSessionData::writable(
        handle.header().clone(),
        handle.inherited_event_count(),
        events,
        table,
        Rc::clone(handle),
        stored_count,
    );
    Ok(Rc::new(data) as Rc<dyn SessionData>)
}
