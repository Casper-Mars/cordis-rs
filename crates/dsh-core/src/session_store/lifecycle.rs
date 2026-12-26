//! `ctx.sessions`（§6.2）与生命周期（§7.5 / §7.6）：`get` / `list` / `prepare` / `enter` / `announce` /
//! `flush` / `register_message_projection` / `message_projections` / `diagnostics`。
//!
//! **生命周期顺序**（与 TS 一致，别反着用）：
//! `create data → prepare → enter（得 detach 句柄）→ 把 detach 句柄交给 ctx.effect → announce`。
//! 先进入 detach 再 announce，是为了「`session/created` 回错时能回滚，不泄漏」。
//!
//! - `prepare` 与 `enter` **各查一次重复 id**（中间可能隔着任意工作）；`enter` 的 detach 句柄是单次能力，
//!   且只认它自己那条 entry（不会删掉同 id 的新会话）；
//! - `announce` 同步否决：任一监听回错 → 公告置 `Failed`、detach 时补发 `session/disposed`；
//! - `flush`：等所有监听结算，返回「是否有监听参与」；本单元没有持久化监听，所以返回 `false`；
//! - 作用域：会话的作用域取创建本服务的 `Context` 的 `scope_of`（监听注册时的作用域取自注册 `ctx`），
//!   准入谓词 [`crate::scope::scope_admits`]（§6.5 真值表）。

use std::cell::{Cell, RefCell};
use std::fmt;
use std::rc::{Rc, Weak};

use cordis_core::{Context, CordisError, Disposer, LocalBoxFuture, Logger, Plugin, ServiceKey};
use serde_json::Value;

use crate::error::{DshError, ErrorCode};
use crate::scope::{scope_of, ScopeKey};
use crate::session::{ConstructionMode, SessionId, SessionMessageProjection, SessionSeq};
use crate::session_data::{SessionData, SESSION_DATA};
use crate::session_store::dispatch::{join_all_local, DispatchTables};
use crate::session_store::projection::ProjectionRegistry;
use crate::session_store::request_header::{
    request_context_state_definition, request_header_state_definition,
};
use crate::session_store::session::{Attachment, Session};
use crate::session_store::tool_history::tool_history_state_definition;

/// 服务键：`sessions`（§6.1）。`SessionsService` 是它的提供方（session-store 模块的插件）。
pub const SESSIONS: ServiceKey<SessionsService> = ServiceKey::new("sessions");

/// `session/created` 的公告状态（与 TS 的 `announcement` 四个值一一对应）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Announcement {
    /// 已进入 store，还没 announce。
    Pending,
    /// 正在派发 `session/created`（可否决）。
    Dispatching,
    /// 公告完成：允许 append。
    Complete,
    /// 公告被否决（回滚路径：detach 时仍发 paired disposal）。
    Failed,
}

/// 一条 store 记录：精确到某一次 `enter`（同 id 换一条 entry 后，旧 detach 句柄不再生效）。
pub(crate) struct StoreEntry {
    pub(crate) id: SessionId,
    pub(crate) session: Rc<Session>,
    pub(crate) service: Weak<SessionsInner>,
    pub(crate) scope: Option<ScopeKey>,
    pub(crate) announcement: Cell<Announcement>,
    pub(crate) appending: Cell<bool>,
    pub(crate) publishing_seq: Cell<Option<SessionSeq>>,
    pub(crate) detach_requested: Cell<bool>,
}

impl fmt::Debug for StoreEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoreEntry")
            .field("id", &self.id)
            .field("announcement", &self.announcement.get())
            .field("appending", &self.appending.get())
            .finish()
    }
}

/// 服务内部（会话表按创建顺序、监听表、投影注册表、服务自己的 `Context`）。
pub(crate) struct SessionsInner {
    ctx: Context,
    logger: Logger,
    scope: Option<ScopeKey>,
    store: RefCell<Vec<Rc<StoreEntry>>>,
    pub(crate) dispatch: DispatchTables,
    projections: Rc<ProjectionRegistry>,
}

impl fmt::Debug for SessionsInner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionsInner")
            .field("live_sessions", &self.store.borrow().len())
            .field("dispatch", &self.dispatch)
            .field("projections", &self.projections)
            .finish()
    }
}

impl SessionsInner {
    fn new(ctx: &Context) -> Self {
        Self {
            logger: ctx.logger("session-store"),
            scope: scope_of(ctx),
            ctx: ctx.clone(),
            store: RefCell::new(Vec::new()),
            dispatch: DispatchTables::default(),
            projections: ProjectionRegistry::new(),
        }
    }

    pub(crate) fn warn(&self, message: &str) {
        self.logger.warn(message);
    }

    fn live_entry_for(&self, session: &Rc<Session>) -> Result<Rc<StoreEntry>, DshError> {
        let not_live = || {
            DshError::new(
                ErrorCode::NotLive,
                format!(
                    "session \"{}\" is not live in this store (not entered, or already detached)",
                    session.id()
                ),
            )
        };
        let Some(entry) = session.attached_entry() else {
            return Err(not_live());
        };
        let present = self
            .store
            .borrow()
            .iter()
            .any(|candidate| Rc::ptr_eq(candidate, &entry));
        if !present {
            return Err(not_live());
        }
        Ok(entry)
    }

    /// 摘掉一条 entry：从表里删、把会话标成已 detach；公告过的（含创建回滚）发一次 `session/disposed`。
    pub(crate) fn detach_now(&self, entry: &Rc<StoreEntry>) {
        entry.detach_requested.set(false);
        let present = {
            let mut store = self.store.borrow_mut();
            match store
                .iter()
                .position(|candidate| Rc::ptr_eq(candidate, entry))
            {
                Some(position) => {
                    store.remove(position);
                    true
                }
                None => false,
            }
        };
        if !present {
            return;
        }
        entry.session.mark_detached();
        if entry.announcement.get() != Announcement::Pending {
            self.emit_disposed(entry);
        }
    }

    /// 派发过程中请求的 detach 延后到这里：公告不在派发中、append 也不在发布中才真摘。
    pub(crate) fn detach_if_ready(&self, entry: &Rc<StoreEntry>) {
        if !entry.detach_requested.get() {
            return;
        }
        if entry.appending.get() || entry.announcement.get() == Announcement::Dispatching {
            return;
        }
        self.detach_now(entry);
    }

    fn emit_disposed(&self, entry: &Rc<StoreEntry>) {
        let callbacks = self.dispatch.disposed.snapshot(entry.scope.as_ref());
        for callback in callbacks {
            // §6.5「监听失败隔离」：`session/disposed` 的监听失败只记 warn（返回 `Err` 与 panic 都
            // 收口在这一处），不能让一个坏监听拦住 detach / paired disposal。
            let outcome =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback(&entry.session)));
            match outcome {
                Ok(Ok(())) => {}
                Ok(Err(err)) => self.warn(&format!(
                    "session \"{}\": session/disposed listener threw: {err}",
                    entry.id
                )),
                Err(_) => self.warn(&format!(
                    "session \"{}\": session/disposed listener panicked",
                    entry.id
                )),
            }
        }
    }
}

/// `enter` 的产物：单次能力的 detach 句柄（第二次调用不起作用，也不会删掉同 id 的新会话）。
pub struct Entered {
    entry: Rc<StoreEntry>,
    detached: Cell<bool>,
}

impl fmt::Debug for Entered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Entered")
            .field("id", &self.entry.id)
            .field("detached", &self.detached.get())
            .finish()
    }
}

impl Entered {
    /// 会话 id（句柄属于哪条 store 记录）。
    pub fn id(&self) -> &SessionId {
        &self.entry.id
    }

    /// 是否已经请求 / 完成 detach。
    pub fn is_detached(&self) -> bool {
        self.detached.get()
    }

    /// 把会话从 store 摘掉（幂等）。派发 / 发布过程中调用会延后到那一轮结束；公告过（含创建回滚）的会话
    /// 摘掉时发一次 `session/disposed`。
    pub fn detach(&self) {
        if self.detached.replace(true) {
            return;
        }
        let entry = &self.entry;
        match entry.service.upgrade() {
            None => entry.session.mark_detached(),
            Some(inner) => {
                if entry.appending.get() || entry.announcement.get() == Announcement::Dispatching {
                    entry.detach_requested.set(true);
                } else {
                    inner.detach_now(entry);
                }
            }
        }
    }
}

/// `SessionsService::diagnostics()` 的自曝计数（§10.4）：四个 `session/*` 事件不进内核 hook 计数，
/// 监听泄漏靠它判（卸载一个注册了监听的 fiber 之后，四个计数必须回到装载前的值）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionsDiagnostics {
    /// 活会话数（在表里的会话）。
    pub live_sessions: usize,
    /// 活会话的日志总事件数。
    pub log_events: usize,
    /// `session/created` 监听数。
    pub created_listeners: usize,
    /// `session/disposed` 监听数。
    pub disposed_listeners: usize,
    /// `session/event` 监听数。
    pub event_listeners: usize,
    /// `session/flush` 监听数。
    pub flush_listeners: usize,
    /// 每个活会话的表面节点数与派生条数。
    pub sessions: Vec<SessionDiagnostics>,
}

/// 一个活会话的诊断行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionDiagnostics {
    /// 会话 id。
    pub id: SessionId,
    /// 表面节点数（读失败时记 0）。
    pub surface_nodes: usize,
    /// 派生消息条数（读失败时记 0）。
    pub derived_messages: usize,
}

/// `ctx.sessions`（§6.2）：内存会话表、生命周期与投影注册。
#[derive(Clone)]
pub struct SessionsService {
    inner: Rc<SessionsInner>,
}

impl fmt::Debug for SessionsService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionsService")
            .field("inner", &self.inner)
            .finish()
    }
}

impl SessionsService {
    /// 造服务（表空、监听空；作用域取 `ctx` 的 `scope_of`）。
    pub fn new(ctx: &Context) -> Self {
        Self {
            inner: Rc::new(SessionsInner::new(ctx)),
        }
    }

    pub(crate) fn inner(&self) -> &Rc<SessionsInner> {
        &self.inner
    }

    /// 活着的会话（已 detach / 未 enter 的查不到）。
    pub fn get(&self, id: &SessionId) -> Option<Rc<Session>> {
        self.inner
            .store
            .borrow()
            .iter()
            .find(|entry| entry.id == *id)
            .map(|entry| entry.session.clone())
    }

    /// 创建顺序的活会话（新数组；改它不影响服务）。
    pub fn list(&self) -> Vec<Rc<Session>> {
        self.inner
            .store
            .borrow()
            .iter()
            .map(|entry| entry.session.clone())
            .collect()
    }

    /// 从数据造一个**未被 enter 的**会话（回放表面、按 `mode` 补 `session/end-seed`）；id 已存在即拒。
    ///
    /// # Errors
    ///
    /// `session.store_duplicate_id`（store 里已有同 id）、`session.header_invalid`（header 字段规则）、
    /// `session.inherited_cut`（继承切点不合）、`session.log_corrupt`（日志回放失败 —— 含 `seq_gap` /
    /// 表面守卫 / 投影缺失 / 未知必需事件，`context` 带原错，按 §12 补记 2）。
    pub fn prepare(
        &self,
        data: Rc<dyn SessionData>,
        mode: ConstructionMode,
    ) -> Result<Rc<Session>, DshError> {
        let id = data.header().id.clone();
        if self.inner.store.borrow().iter().any(|entry| entry.id == id) {
            return Err(DshError::new(
                ErrorCode::StoreDuplicateId,
                format!("session \"{id}\" already exists in this store"),
            ));
        }
        let session = Session::from_store(
            data,
            mode,
            self.inner.projections.clone(),
            Some(self.inner.logger.clone()),
        )?;
        session.set_attachment(Attachment::Prepared);
        Ok(session)
    }

    /// 装 append 发布钩子并进表；返回 detach 句柄；此刻会话仍然只读（`announce` 之后才允许 append）。
    ///
    /// `enter` 在任意未发布的 `prepare` 之后做权威的重复 id 检查。
    ///
    /// # Errors
    ///
    /// `session.store_duplicate_id`（store 里已有同 id）、`session.already_attached`（这条会话已经挂在别的 entry 上）。
    pub fn enter(&self, session: Rc<Session>) -> Result<Entered, DshError> {
        let id = session.id().clone();
        if self.inner.store.borrow().iter().any(|entry| entry.id == id) {
            return Err(DshError::new(
                ErrorCode::StoreDuplicateId,
                format!("session \"{id}\" already exists in this store"),
            ));
        }
        if session.is_already_attached() {
            return Err(DshError::new(
                ErrorCode::AlreadyAttached,
                format!("session \"{id}\" is already attached to a store"),
            ));
        }
        let entry = Rc::new(StoreEntry {
            id,
            session: session.clone(),
            service: Rc::downgrade(&self.inner),
            scope: self.inner.scope.clone(),
            announcement: Cell::new(Announcement::Pending),
            appending: Cell::new(false),
            publishing_seq: Cell::new(None),
            detach_requested: Cell::new(false),
        });
        self.inner.store.borrow_mut().push(entry.clone());
        session.set_attachment(Attachment::Entered(Rc::downgrade(&entry)));
        Ok(Entered {
            entry,
            detached: Cell::new(false),
        })
    }

    /// 发一次 `session/created`（**同步、可否决**）：任一监听回错即上抛（调用方回滚并 paired disposal）；
    /// 成功后会话才允许 append。
    ///
    /// # Errors
    ///
    /// `session.not_live`（不在 store 里）、`session.already_announced`（已公告过）、监听原错。
    pub fn announce(&self, session: &Rc<Session>) -> Result<(), DshError> {
        let entry = self.inner.live_entry_for(session)?;
        if entry.announcement.get() != Announcement::Pending {
            return Err(DshError::new(
                ErrorCode::AlreadyAnnounced,
                format!("session \"{}\" was already announced", entry.id),
            ));
        }
        let callbacks = self.inner.dispatch.created.snapshot(entry.scope.as_ref());
        entry.announcement.set(Announcement::Dispatching);
        let mut outcome = Ok(());
        for callback in callbacks {
            if let Err(err) = callback(session) {
                outcome = Err(err);
                break;
            }
        }
        match &outcome {
            Ok(()) => entry.announcement.set(Announcement::Complete),
            Err(_) => entry.announcement.set(Announcement::Failed),
        }
        if entry.detach_requested.get() {
            self.inner.detach_if_ready(&entry);
        }
        outcome
    }

    /// 派发一次 `session/flush`，等所有监听都结算；返回「是否有监听参与」；任一失败→首个错误上抛。
    ///
    /// 本单元没有任何持久化监听，所以返回 `false`（无监听是正确行为，不是错误，AC5 的断言之一）。
    ///
    /// # Errors
    ///
    /// `session.not_live`（不在 store 里）、监听原错（首个）。
    pub fn flush(&self, session: &Rc<Session>) -> LocalBoxFuture<'static, Result<bool, DshError>> {
        match self.inner.live_entry_for(session) {
            Err(err) => Box::pin(async move { Err(err) }),
            Ok(entry) => {
                let callbacks = self.inner.dispatch.flush.snapshot(entry.scope.as_ref());
                let participation = callbacks.len();
                let inner = self.inner.clone();
                let session = session.clone();
                let id = entry.id.clone();
                Box::pin(async move {
                    let futures: Vec<LocalBoxFuture<'static, Result<(), DshError>>> = callbacks
                        .into_iter()
                        .map(|callback| callback(&session))
                        .collect();
                    let results = join_all_local(futures).await;
                    let mut first_error: Option<DshError> = None;
                    for (index, result) in results.into_iter().enumerate() {
                        if let Err(err) = result {
                            inner.warn(&format!(
                                "session \"{id}\": session/flush listener #{index} failed: {err}"
                            ));
                            if first_error.is_none() {
                                first_error = Some(err);
                            }
                        }
                    }
                    match first_error {
                        Some(err) => Err(err),
                        None => Ok(participation > 0),
                    }
                })
            }
        }
    }

    /// 注册一个事件类型的消息投影；同类型重复注册即拒；disposer 走 `ctx.effect` 归属（卸载自动摘）。
    ///
    /// # Errors
    ///
    /// `session.projection_duplicate`（同类型已注册）、`session.data_unavailable`（服务上下文不可用）。
    pub fn register_message_projection(
        &self,
        projection: Rc<dyn SessionMessageProjection>,
    ) -> Result<Disposer, DshError> {
        let type_name = projection.type_name().to_string();
        if self
            .inner
            .projections
            .snapshot()
            .iter()
            .any(|existing| existing.type_name() == type_name)
        {
            return Err(DshError::new(
                ErrorCode::ProjectionDuplicate,
                format!("session message projection \"{type_name}\" is already registered"),
            ));
        }
        let registry = self.inner.projections.clone();
        let callback = projection.clone();
        let disposer = self
            .inner
            .ctx
            .effect("sessions.registerMessageProjection", move |_scope| {
                registry.push(callback.clone());
                let cleanup_registry = registry.clone();
                let cleanup_projection = callback.clone();
                Ok(Disposer::from_fn(move || {
                    cleanup_registry.remove(&cleanup_projection);
                }))
            })
            .map_err(|err| {
                DshError::new(
                    ErrorCode::DataUnavailable,
                    format!(
                        "session message projection \"{type_name}\" cannot be registered: {err}"
                    ),
                )
            })?;
        Ok(disposer)
    }

    /// 消息投影定义的借用快照（按注册顺序）。
    pub fn message_projections(&self) -> Vec<Rc<dyn SessionMessageProjection>> {
        self.inner.projections.snapshot()
    }

    /// 自曝计数（§10.4）。
    pub fn diagnostics(&self) -> SessionsDiagnostics {
        let entries: Vec<Rc<StoreEntry>> = self.inner.store.borrow().clone();
        let mut sessions = Vec::with_capacity(entries.len());
        let mut log_events = 0usize;
        for entry in &entries {
            let session = &entry.session;
            log_events += session.seq().get() as usize;
            let surface_nodes = session
                .surface()
                .map(|view| view.nodes.len())
                .unwrap_or_default();
            let derived_messages = session
                .derive_messages()
                .map(|messages| messages.len())
                .unwrap_or_default();
            sessions.push(SessionDiagnostics {
                id: entry.id.clone(),
                surface_nodes,
                derived_messages,
            });
        }
        SessionsDiagnostics {
            live_sessions: entries.len(),
            log_events,
            created_listeners: self.inner.dispatch.created.len(),
            disposed_listeners: self.inner.dispatch.disposed.len(),
            event_listeners: self.inner.dispatch.event.len(),
            flush_listeners: self.inner.dispatch.flush.len(),
            sessions,
        }
    }
}

fn to_cordis(err: DshError) -> CordisError {
    CordisError::new(cordis_core::ErrorCode::Internal, err.to_string())
}

/// `sessions` 插件：提供 `ctx.sessions`（§6.1），并在 `sessionData` 上注册三个状态定义
/// （`requestHeader` / `requestContext` / `toolHistory`，§5.7）。
///
/// 装载顺序：先 `SessionDataPlugin`（提供 `sessionData`），再本插件。卸载时服务从服务表消失、
/// 三个状态定义随之释放（该代冻结）。
#[derive(Debug, Clone, Copy, Default)]
pub struct SessionsPlugin;

impl Plugin for SessionsPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        "session-store"
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let data = ctx.get(&SESSION_DATA).ok_or_else(|| {
                CordisError::new(
                    cordis_core::ErrorCode::Internal,
                    "session-store requires the \"sessionData\" service: load the session-data plugin before the session-store plugin",
                )
            })?;
            // 三个状态定义的注册与它们的清理句柄在同一条 effect 的 init 里取：`ctx.effect` 被拒
            // （fiber 正在卸载 / 已 dispose）时 init 根本不跑，不会出现「句柄拿到手、清理挂不上」
            // 导致该代永不冻结的泄漏。init 是 FnOnce，`ctx` 不会被清理闭包强持。
            ctx.effect("session-store.state-definitions", move |_scope| {
                // U5（P1-01 返工项）：三个注册里只要有一个失败，前面已经拿到的句柄必须在同一个 init 里
                // 释放掉 —— 否则那条 generation 的 refs 永远停在 1（既不被推进也不冻结），下一次同键
                // 不同 stateVersion 的注册还会被它判成冲突。逐级接住失败、逆序释放已得句柄再上抛。
                let header = data
                    .register_state(request_header_state_definition())
                    .map_err(to_cordis)?;
                let context = match data.register_state(request_context_state_definition()) {
                    Ok(handle) => handle,
                    Err(err) => {
                        header.dispose();
                        return Err(to_cordis(err));
                    }
                };
                let tool = match data.register_state(tool_history_state_definition()) {
                    Ok(handle) => handle,
                    Err(err) => {
                        header.dispose();
                        context.dispose();
                        return Err(to_cordis(err));
                    }
                };
                Ok(Disposer::from_fn(move || {
                    header.dispose();
                    context.dispose();
                    tool.dispose();
                }))
            })?;
            let service = Rc::new(SessionsService::new(&ctx));
            ctx.provide(SESSIONS, service)?;
            Ok(())
        })
    }
}
