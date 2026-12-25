//! 四个 `session/*` 事件的分派（§6.5 / D-P1-01-02）：dsh-core 自持监听表、作用域准入、
//! 失败隔离与参与计数。
//!
//! - `session/created`：**同步、可否决**（任一监听回错即上抛，调用方回滚并 paired disposal）；
//! - `session/disposed`：公告过的会话离开 store 时发一次（监听失败只记 warn）；
//! - `session/event`：提交后 fire-and-forget（监听失败隔离，不影响这次 append）；
//! - `session/flush`：异步并派发，等所有监听结算，返回「是否有监听参与」，任一失败→首个错误上抛。
//!
//! 订阅入口是四个自由函数 [`on_session_created`] / [`on_session_disposed`] / [`on_session_event`] /
//! [`on_session_flush`]：都在传进来的 `ctx` 上记 effect（fiber 卸载自动摘），注册时的作用域标记
//! 取自 `scope_of(ctx)`。**四个名字不注册到内核事件总线**（否则会有两条路、只有一条有作用域过滤）。
//!
//! 清理闭包只持 `Weak`（不把服务强持回自己的 fiber，D-M1-31）。

use std::cell::{Cell, RefCell};
use std::future::poll_fn;
use std::pin::Pin;
use std::rc::Rc;
use std::task::Poll;

use cordis_core::{Context, CordisError, Disposer, LocalBoxFuture};

use crate::error::DshError;
use crate::scope::{scope_admits, scope_of, ScopeKey};
use crate::session::SessionEvent;
use crate::session_store::lifecycle::{SessionsService, SESSIONS};
use crate::session_store::session::Session;

/// `session/created` 的监听：同步、可否决（回 `Err` 即否决创建）。
pub(crate) type CreatedListener = Rc<dyn Fn(&Session) -> Result<(), DshError>>;

/// `session/disposed` 的监听（失败只记 warn）。
pub(crate) type DisposedListener = Rc<dyn Fn(&Session) -> Result<(), DshError>>;

/// `session/event` 的监听（失败隔离，不影响这次 append）。
pub(crate) type EventListener = Rc<dyn Fn(&Session, &Rc<SessionEvent>) -> Result<(), DshError>>;

/// `session/flush` 的监听：异步，等所有监听结算。
pub(crate) type FlushListener =
    Rc<dyn Fn(&Session) -> LocalBoxFuture<'static, Result<(), DshError>>>;

struct ListenerSlot<F> {
    id: u64,
    scope: Option<ScopeKey>,
    callback: F,
}

/// 一张按插入顺序排的监听表（每条注册带作用域标记与注册 id）。
pub(crate) struct ListenerTable<F> {
    next_id: Cell<u64>,
    entries: RefCell<Vec<ListenerSlot<F>>>,
}

impl<F> Default for ListenerTable<F> {
    fn default() -> Self {
        Self {
            next_id: Cell::new(1),
            entries: RefCell::new(Vec::new()),
        }
    }
}

impl<F: Clone> ListenerTable<F> {
    /// 追加一条监听，返回它的注册 id（卸载时按 id 摘）。
    pub(crate) fn push(&self, scope: Option<ScopeKey>, callback: F) -> u64 {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        self.entries.borrow_mut().push(ListenerSlot {
            id,
            scope,
            callback,
        });
        id
    }

    /// 按 id 摘掉一条监听（幂等）。
    pub(crate) fn remove(&self, id: u64) {
        self.entries.borrow_mut().retain(|slot| slot.id != id);
    }

    /// 按作用域准入取监听快照（`target_scope` 是派发到的会话的作用域）。
    pub(crate) fn snapshot(&self, target_scope: Option<&ScopeKey>) -> Vec<F> {
        self.entries
            .borrow()
            .iter()
            .filter(|slot| scope_admits(slot.scope.as_ref(), target_scope))
            .map(|slot| slot.callback.clone())
            .collect()
    }

    /// 当前监听数（诊断计数）。
    pub(crate) fn len(&self) -> usize {
        self.entries.borrow().len()
    }
}

/// 四个事件的监听表（一张服务一份）。
#[derive(Default)]
pub(crate) struct DispatchTables {
    pub(crate) created: ListenerTable<CreatedListener>,
    pub(crate) disposed: ListenerTable<DisposedListener>,
    pub(crate) event: ListenerTable<EventListener>,
    pub(crate) flush: ListenerTable<FlushListener>,
}

impl std::fmt::Debug for DispatchTables {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DispatchTables")
            .field("created", &self.created.len())
            .field("disposed", &self.disposed.len())
            .field("event", &self.event.len())
            .field("flush", &self.flush.len())
            .finish()
    }
}

fn sessions_service(ctx: &Context, label: &str) -> Result<Rc<SessionsService>, CordisError> {
    ctx.get(&SESSIONS).ok_or_else(|| {
        CordisError::new(
            cordis_core::ErrorCode::Internal,
            format!(
                "{label} listener registration requires the \"sessions\" service (load the session-store plugin first)"
            ),
        )
    })
}

/// 订阅 `session/created`（同步、可否决）。返回的 `Disposer` 也可提前摘（fiber 卸载照旧自动摘）。
///
/// # Errors
///
/// `cordis_core::CordisError`：`lifecycle.inactive_effect`（fiber 正在卸载 / 已 dispose）或
/// `sessions` 服务不可用。
pub fn on_session_created<F>(ctx: &Context, listener: F) -> Result<Disposer, CordisError>
where
    F: Fn(&Session) -> Result<(), DshError> + 'static,
{
    let service = sessions_service(ctx, "session/created")?;
    let scope = scope_of(ctx);
    let callback: CreatedListener = Rc::new(listener);
    // 「入表」与「取清理句柄」是同一步：`ctx.effect` 在 fiber 正在卸载 / 已 dispose 时**在跑 init
    // 之前**就返回 `Err(lifecycle.inactive_effect)`，所以 `push` 放进 init 闭包 —— 失败路径上监听
    // 根本不会进表（不会出现「已进表但永远拿不到清理句柄」的泄漏，§10.4 的计数才能回到装载前）。
    let inner = Rc::clone(service.inner());
    let weak = Rc::downgrade(service.inner());
    ctx.effect("session/created", move |_scope| {
        let id = inner.dispatch.created.push(scope, callback);
        Ok(Disposer::from_fn(move || {
            if let Some(inner) = weak.upgrade() {
                inner.dispatch.created.remove(id);
            }
        }))
    })
}

/// 订阅 `session/disposed`（公告过的会话离开 store 时发一次；监听失败只记 warn）。
///
/// # Errors
///
/// `cordis_core::CordisError`：`lifecycle.inactive_effect` 或 `sessions` 服务不可用。
pub fn on_session_disposed<F>(ctx: &Context, listener: F) -> Result<Disposer, CordisError>
where
    F: Fn(&Session) -> Result<(), DshError> + 'static,
{
    let service = sessions_service(ctx, "session/disposed")?;
    let scope = scope_of(ctx);
    let callback: DisposedListener = Rc::new(listener);
    // 同 `on_session_created`：`push` 在 `ctx.effect` 的 init 闭包里，注册被拒（fiber 卸载 / 已 dispose）
    // 时监听不进表，不留清理不了的孤儿条目。
    let inner = Rc::clone(service.inner());
    let weak = Rc::downgrade(service.inner());
    ctx.effect("session/disposed", move |_scope| {
        let id = inner.dispatch.disposed.push(scope, callback);
        Ok(Disposer::from_fn(move || {
            if let Some(inner) = weak.upgrade() {
                inner.dispatch.disposed.remove(id);
            }
        }))
    })
}

/// 订阅 `session/event`（提交后 fire-and-forget；监听失败隔离）。回调里读到的状态已含本次事件。
///
/// # Errors
///
/// `cordis_core::CordisError`：`lifecycle.inactive_effect` 或 `sessions` 服务不可用。
pub fn on_session_event<F>(ctx: &Context, listener: F) -> Result<Disposer, CordisError>
where
    F: Fn(&Session, &Rc<SessionEvent>) -> Result<(), DshError> + 'static,
{
    let service = sessions_service(ctx, "session/event")?;
    let scope = scope_of(ctx);
    let callback: EventListener = Rc::new(listener);
    // 同 `on_session_created`：`push` 在 `ctx.effect` 的 init 闭包里，注册被拒时监听不进表。
    let inner = Rc::clone(service.inner());
    let weak = Rc::downgrade(service.inner());
    ctx.effect("session/event", move |_scope| {
        let id = inner.dispatch.event.push(scope, callback);
        Ok(Disposer::from_fn(move || {
            if let Some(inner) = weak.upgrade() {
                inner.dispatch.event.remove(id);
            }
        }))
    })
}

/// 订阅 `session/flush`（异步并派发；参与计数与首个错误上抛见 `SessionsService::flush`）。
///
/// # Errors
///
/// `cordis_core::CordisError`：`lifecycle.inactive_effect` 或 `sessions` 服务不可用。
pub fn on_session_flush<F>(ctx: &Context, listener: F) -> Result<Disposer, CordisError>
where
    F: Fn(&Session) -> LocalBoxFuture<'static, Result<(), DshError>> + 'static,
{
    let service = sessions_service(ctx, "session/flush")?;
    let scope = scope_of(ctx);
    let callback: FlushListener = Rc::new(listener);
    // 同 `on_session_created`：`push` 在 `ctx.effect` 的 init 闭包里，注册被拒时监听不进表。
    let inner = Rc::clone(service.inner());
    let weak = Rc::downgrade(service.inner());
    ctx.effect("session/flush", move |_scope| {
        let id = inner.dispatch.flush.push(scope, callback);
        Ok(Disposer::from_fn(move || {
            if let Some(inner) = weak.upgrade() {
                inner.dispatch.flush.remove(id);
            }
        }))
    })
}

/// 并发结算一组 `session/flush` 监听：全部 poll 到结束（不因一个失败就停），按序收结果。
pub(crate) async fn join_all_local(
    futures: Vec<LocalBoxFuture<'static, Result<(), DshError>>>,
) -> Vec<Result<(), DshError>> {
    let mut slots: Vec<Option<LocalBoxFuture<'static, Result<(), DshError>>>> =
        futures.into_iter().map(Some).collect();
    let mut results: Vec<Option<Result<(), DshError>>> = slots.iter().map(|_| None).collect();
    poll_fn(|cx| {
        let mut pending = 0usize;
        for (index, slot) in slots.iter_mut().enumerate() {
            let Some(future) = slot.as_mut() else {
                continue;
            };
            match Pin::as_mut(future).poll(cx) {
                Poll::Ready(result) => {
                    results[index] = Some(result);
                    *slot = None;
                }
                Poll::Pending => pending += 1,
            }
        }
        if pending == 0 {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
    results
        .into_iter()
        .map(|item| item.unwrap_or(Ok(())))
        .collect()
}
