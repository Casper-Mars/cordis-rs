//! `Session`（§6.3 / §7.1–§7.4）：事件征日志上的会话门面。
//!
//! - `append`（单条）与 `append_batch`（批）：**整批校验通过才入日志**；顺序是
//!   「store 归属检查 → 快照 → 校验（写入边界闸 + 条内规则 + 语义规则 + 表面计划）→ 提交（日志 / 数据 /
//!   表面落地 / 状态推进）→ 派发 `session/event`（失败隔离）」；被拒的 append 不改任何状态（§7.8 / AC2-A3）；
//! - 派生：`derive_messages` 按表面节点顺序派生，带增量缓存（`content_generation` 变了就重算，§7.3）；
//! - 读面：`request_header` / `request_context` / `tool_history` 读状态表（首个 `request/header` 之前是 `None`）；
//!   [`Session::request_series`] 按附录 C.4 切系列；
//! - 生命周期：`Session` 本身不决定进场；归属状态由 `SessionsService` 的 `prepare` / `enter` / `announce`
//!   与 detach 句柄管理（独立构造的会话可直接 append，没有任何监听）。
//!
//! **实现注记**：`Session` 自己是 `Rc` 句柄（[Clone] 共享同一份日志），监听回调因此收到 `&Session`。
//! 状态推进在 `session/event` 监听**之前**完成（§6.3 的推进次序契约），所以监听里读
//! `request_header()` / `tool_history()` 拿到的是含本次事件的状态。

use std::cell::RefCell;
use std::fmt;
use std::rc::{Rc, Weak};

use cordis_core::{LocalBoxFuture, Logger};

use crate::error::{DshError, ErrorCode};
use crate::session::{
    is_inherited_seed_marker, snapshot_session_header, validate_inherited_cut_for_mode,
    ConstructionMode, CoreEvent, EventInput, EventPayload, SessionEndSeedEvent, SessionEvent,
    SessionHeader, SessionId, SessionLogOffset, SessionSeq, UnixMillis,
};
use crate::session_data::{read_state, ReadonlySessionData, SessionData};
use crate::session_store::dispatch::EventListener;
use crate::session_store::lifecycle::{Announcement, StoreEntry};
use crate::session_store::projection::ProjectionRegistry;
use crate::session_store::request_header::{
    request_series, RequestContextState, RequestHeaderState, RequestSeries,
    REQUEST_CONTEXT_STATE_KEY, REQUEST_HEADER_STATE_KEY,
};
use crate::session_store::surface::{PreparedBatch, SurfaceManager, SurfaceView};
use crate::session_store::tool_history::{
    snapshot_tool_history, ToolHistory, ToolHistoryFold, TOOL_HISTORY_STATE_KEY,
};
use crate::values::Message;

fn now_unix_millis() -> UnixMillis {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0);
    UnixMillis::new(millis.min(crate::session::MAX_SAFE_INTEGER))
}

/// 会话在 store 里的归属状态（独立 / 已 prepare 未 enter / 已 enter / 已 detach）。
pub(crate) enum Attachment {
    /// 独立会话（没经 `sessions.prepare`）：可以直接 append，没有任何监听。
    Independent,
    /// store 拥有但还没 `enter`：append 拒（`session.not_live`）。
    Prepared,
    /// 已在 store 里（`entry` 的公告状态决定能不能 append）。
    Entered(Weak<StoreEntry>),
    /// 已离开 store（`append` 拒，`session.not_live`）。
    Detached,
}

impl fmt::Debug for Attachment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Attachment::Independent => f.write_str("Independent"),
            Attachment::Prepared => f.write_str("Prepared"),
            Attachment::Entered(_) => f.write_str("Entered"),
            Attachment::Detached => f.write_str("Detached"),
        }
    }
}

#[derive(Default)]
struct DerivedCache {
    messages: Vec<Rc<Message>>,
    nodes_projected: usize,
    generation: u64,
}

impl fmt::Debug for DerivedCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DerivedCache")
            .field("messages", &self.messages.len())
            .field("nodes_projected", &self.nodes_projected)
            .field("generation", &self.generation)
            .finish()
    }
}

struct SessionInner {
    data: Rc<dyn SessionData>,
    log: RefCell<Vec<Rc<SessionEvent>>>,
    surface: SurfaceManager,
    header: SessionHeader,
    inherited_event_count: SessionLogOffset,
    first_live_seq: SessionLogOffset,
    first_lifecycle_seq: SessionLogOffset,
    attachment: RefCell<Attachment>,
    derived: RefCell<DerivedCache>,
    batch_publication: RefCell<Option<Rc<SessionEvent>>>,
    logger: Option<Logger>,
}

impl fmt::Debug for SessionInner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("id", &self.header.id)
            .field("seq", &self.log.borrow().len())
            .field("attachment", &self.attachment.borrow())
            .finish()
    }
}

/// 一条事件征日志上的会话（§6.3）：`Rc` 句柄（克隆共享同一份日志），用 `sessions.prepare` 造
/// 或经 [`Session::from_data`] 独立构造。
#[derive(Clone)]
pub struct Session {
    inner: Rc<SessionInner>,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.inner.fmt(f)
    }
}

fn end_seed_input(inherited: bool) -> EventInput {
    EventInput {
        payload: EventPayload::Core(CoreEvent::SessionEndSeed(SessionEndSeedEvent {
            inherited: inherited.then_some(true),
            extra: Default::default(),
        })),
        surface: None,
    }
}

impl Session {
    /// 独立构造一个会话（不经 store、没有任何监听；`append` 直接可用）：回放表面、按 `mode` 补
    /// `session/end-seed` 标记。零个内置投影定义。
    ///
    /// # Errors
    ///
    /// `session.header_invalid`（header 字段规则）、`session.inherited_cut`（继承切点不合）、
    /// `session.log_corrupt`（日志回放失败：`seq_gap` / 表面守卫 / 投影缺失 / 未知必需事件都包成它，
    /// `context` 带原错 —— 按 §12 补记 2）。
    pub fn from_data(
        data: Rc<dyn SessionData>,
        mode: ConstructionMode,
    ) -> Result<Rc<Session>, DshError> {
        Self::from_data_with(data, mode, ProjectionRegistry::new(), None)
    }

    pub(crate) fn from_data_with(
        data: Rc<dyn SessionData>,
        mode: ConstructionMode,
        projections: Rc<ProjectionRegistry>,
        logger: Option<Logger>,
    ) -> Result<Rc<Session>, DshError> {
        let id = data.header().id.clone();
        let header = snapshot_session_header(&id, data.header())?;
        let len = data.seq().get();
        let mut events: Vec<Rc<SessionEvent>> = Vec::with_capacity(len as usize);
        for raw in 0..len {
            let Some(event) = data.event_at(SessionSeq::new(raw)) else {
                return Err(DshError::new(
                    ErrorCode::LogCorrupt,
                    format!("session \"{id}\" log is missing seq {raw} (log length {len})"),
                ));
            };
            events.push(event);
        }
        let values: Vec<SessionEvent> = events.iter().map(|event| (**event).clone()).collect();
        let inherited = validate_inherited_cut_for_mode(
            &header,
            true,
            Some(data.inherited_event_count()),
            &values,
            mode,
        )?;
        let surface = SurfaceManager::new(projections.clone());
        let mut log: Vec<Rc<SessionEvent>> = Vec::with_capacity(events.len());
        for (index, event) in events.into_iter().enumerate() {
            surface.validate_next(&log, &event).map_err(|original| {
                let message = format!(
                    "session \"{id}\" log cannot be replayed at index {index} ({original})"
                );
                DshError::new(ErrorCode::LogCorrupt, message).with_context(original)
            })?;
            log.push(event);
        }
        let first_live_seq = SessionLogOffset::new(log.len() as u64);
        let first_lifecycle_seq = if mode == ConstructionMode::Create && header.is_seeded {
            inherited
        } else {
            first_live_seq
        };
        let inner = Rc::new(SessionInner {
            data,
            log: RefCell::new(log),
            surface,
            header,
            inherited_event_count: inherited,
            first_live_seq,
            first_lifecycle_seq,
            attachment: RefCell::new(Attachment::Independent),
            derived: RefCell::new(DerivedCache::default()),
            batch_publication: RefCell::new(None),
            logger,
        });
        let session = Rc::new(Session {
            inner: Rc::clone(&inner),
        });
        let needs_marker = {
            let log = inner.log.borrow();
            inner.header.is_seeded
                && !log
                    .get(usize::try_from(inherited.get()).unwrap_or(usize::MAX))
                    .is_some_and(|event| is_inherited_seed_marker(event))
        };
        let last_is_end_seed = {
            let log = inner.log.borrow();
            log.last()
                .is_some_and(|event| event.type_name() == "session/end-seed")
        };
        let unseeded_with_events = !inner.header.is_seeded && !inner.data.is_empty();
        if mode == ConstructionMode::Create && needs_marker {
            session.append(end_seed_input(true))?;
        } else if (mode == ConstructionMode::Restore || unseeded_with_events) && !last_is_end_seed {
            session.append(end_seed_input(false))?;
        }
        Ok(session)
    }

    pub(crate) fn set_attachment(&self, attachment: Attachment) {
        *self.inner.attachment.borrow_mut() = attachment;
    }

    pub(crate) fn mark_detached(&self) {
        *self.inner.attachment.borrow_mut() = Attachment::Detached;
    }

    pub(crate) fn from_store(
        data: Rc<dyn SessionData>,
        mode: ConstructionMode,
        projections: Rc<ProjectionRegistry>,
        logger: Option<Logger>,
    ) -> Result<Rc<Session>, DshError> {
        Self::from_data_with(data, mode, projections, logger)
    }

    /// 会话身份（= header 的 id）。
    pub fn id(&self) -> &SessionId {
        &self.inner.header.id
    }

    /// 不可变的会话头。
    pub fn header(&self) -> &SessionHeader {
        &self.inner.header
    }

    /// 当前日志长度（= 下一条事件的 `seq`）。
    pub fn seq(&self) -> SessionLogOffset {
        SessionLogOffset::new(self.inner.log.borrow().len() as u64)
    }

    /// 构造时定下的 live 起点（回放完既有日志之后的长度）。
    pub fn first_live_seq(&self) -> SessionLogOffset {
        self.inner.first_live_seq
    }

    /// 构造时定下的生命周期起点（create + 继承时等于继承切点，否则等于 `first_live_seq`）。
    pub fn first_lifecycle_seq(&self) -> SessionLogOffset {
        self.inner.first_lifecycle_seq
    }

    /// 从分叉父会话继承的前缀长度。
    pub fn inherited_event_count(&self) -> SessionLogOffset {
        self.inner.inherited_event_count
    }

    /// 追加一条事件（§7.1）：校验 → 表面计划 → 入日志 → 表面落地 → 状态推进 → 派发 `session/event`。
    ///
    /// # Errors
    ///
    /// store 生命周期码（`session.not_live` / `session.not_announced` / `session.reentrant_append`）、
    /// 写入边界闸（`session.unknown_event_type` / `session.not_json`）、各条校验码与表面守卫码。
    pub fn append(&self, input: EventInput) -> Result<Rc<SessionEvent>, DshError> {
        let entry = self.publication_entry()?;
        let event_seq = SessionSeq::new(self.inner.log.borrow().len() as u64);
        let event = Rc::new(input.into_event(event_seq, now_unix_millis()));
        {
            let log = self.inner.log.borrow();
            self.inner.surface.validate_next(&log, &event)?;
        }
        self.commit_events(vec![event.clone()], None, entry)?;
        Ok(event)
    }

    /// 批追加（§7.2）：整批校验通过才入日志；观察者按顺序看到整批（每条都能看到批后的 `seq` 与表面）。
    ///
    /// 空批直接回空；任一候选失败 → 整批不落地（日志 / 表面 / 状态三者不变）。
    ///
    /// # Errors
    ///
    /// 同 [`Session::append`]。
    pub fn append_batch(&self, inputs: Vec<EventInput>) -> Result<Vec<Rc<SessionEvent>>, DshError> {
        let entry = self.publication_entry()?;
        if inputs.is_empty() {
            return Ok(Vec::new());
        }
        let start = self.inner.log.borrow().len() as u64;
        let time = now_unix_millis();
        let events: Vec<Rc<SessionEvent>> = inputs
            .into_iter()
            .enumerate()
            .map(|(index, input)| {
                Rc::new(input.into_event(SessionSeq::new(start + index as u64), time))
            })
            .collect();
        let prepared = {
            let log = self.inner.log.borrow();
            self.inner.surface.prepare_batch(&log, &events)?
        };
        self.commit_events(events.clone(), Some(prepared), entry)?;
        Ok(events)
    }

    fn publication_entry(&self) -> Result<Option<Rc<StoreEntry>>, DshError> {
        let id = self.id();
        match &*self.inner.attachment.borrow() {
            Attachment::Independent => Ok(None),
            Attachment::Prepared | Attachment::Detached => Err(DshError::new(
                ErrorCode::NotLive,
                format!("session \"{id}\" is not live in this store: append requires an entered, announced session"),
            )),
            Attachment::Entered(weak) => {
                let Some(entry) = weak.upgrade() else {
                    return Err(DshError::new(
                        ErrorCode::NotLive,
                        format!("session \"{id}\" is not live in this store: append requires an entered, announced session"),
                    ));
                };
                if entry.announcement.get() != Announcement::Complete {
                    return Err(DshError::new(
                        ErrorCode::NotAnnounced,
                        format!("session \"{id}\" cannot append before session/created completes"),
                    ));
                }
                if entry.appending.get() {
                    let publishing = entry
                        .publishing_seq
                        .get()
                        .map_or_else(|| "?".to_string(), |seq| seq.to_string());
                    return Err(DshError::new(
                        ErrorCode::ReentrantAppend,
                        format!(
                            "session \"{id}\" cannot append at seq {} while seq {publishing} is being published",
                            self.seq().get()
                        ),
                    ));
                }
                Ok(Some(entry))
            }
        }
    }

    fn warn(&self, message: String) {
        if let Some(logger) = &self.inner.logger {
            logger.warn(message);
        }
    }

    fn commit_events(
        &self,
        events: Vec<Rc<SessionEvent>>,
        batch: Option<PreparedBatch>,
        entry: Option<Rc<StoreEntry>>,
    ) -> Result<(), DshError> {
        if events.is_empty() {
            return Ok(());
        }
        let service = entry.as_ref().and_then(|entry| entry.service.upgrade());
        // 监听快照在入日志前取（回调在入日志后跑，§7.1 第 7 步）。
        let mut publications: Vec<(Rc<SessionEvent>, Vec<EventListener>)> = Vec::new();
        if let (Some(entry), Some(inner)) = (&entry, &service) {
            for event in &events {
                publications.push((
                    event.clone(),
                    inner.dispatch.event.snapshot(entry.scope.as_ref()),
                ));
            }
            entry.appending.set(true);
            entry.publishing_seq.set(Some(events[0].seq));
        }
        let outcome = (|| -> Result<(), DshError> {
            {
                let mut log = self.inner.log.borrow_mut();
                log.extend(events.iter().cloned());
            }
            if let Err(err) = self.inner.data.append(&events) {
                let mut log = self.inner.log.borrow_mut();
                let new_len = log.len().saturating_sub(events.len());
                log.truncate(new_len);
                return Err(err);
            }
            if let Some(prepared) = batch {
                self.inner.surface.commit_batch(prepared);
            } else {
                let log = self.inner.log.borrow();
                self.inner.surface.sync(&log)?;
            }
            for event in &events {
                for failure in self.inner.data.advance_states(event) {
                    self.warn(format!(
                        "session \"{}\" state \"{}\" stopped at seq {}: {}",
                        self.id(),
                        failure.key,
                        failure
                            .seq
                            .map_or_else(|| "none".to_string(), |seq| seq.to_string()),
                        failure.error
                    ));
                }
            }
            if let (Some(entry), Some(inner)) = (&entry, &service) {
                for (event, callbacks) in publications {
                    entry.publishing_seq.set(Some(event.seq));
                    if events.len() > 1 {
                        self.inner.batch_publication.replace(Some(event.clone()));
                    }
                    for callback in callbacks {
                        // §6.5「监听失败隔离」：`session/event` 的监听失败只记 warn（`Err` 与 panic 都
                        // 收口在这里），不影响这次 append 的结果与已提交的日志。
                        let outcome =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                callback(self, &event)
                            }));
                        match outcome {
                            Ok(Ok(())) => {}
                            Ok(Err(err)) => inner.warn(&format!(
                                "session \"{}\": session/event listener threw: {err}",
                                entry.id
                            )),
                            Err(_) => inner.warn(&format!(
                                "session \"{}\": session/event listener panicked",
                                entry.id
                            )),
                        }
                    }
                }
            }
            Ok(())
        })();
        self.inner.batch_publication.replace(None);
        if let Some(entry) = &entry {
            entry.appending.set(false);
            entry.publishing_seq.set(None);
            if entry.detach_requested.get() && entry.announcement.get() != Announcement::Dispatching
            {
                match entry.service.upgrade() {
                    Some(inner) => inner.detach_if_ready(entry),
                    None => {
                        entry.session.mark_detached();
                    }
                }
            }
        }
        outcome
    }

    /// 随机读一条已落事件。
    pub fn event_at(&self, seq: SessionSeq) -> Option<Rc<SessionEvent>> {
        let index = usize::try_from(seq.get()).ok()?;
        let log = self.inner.log.borrow();
        log.get(index).filter(|event| event.seq == seq).cloned()
    }

    /// 半开区间的日志快照（`to` 省略 = 到末尾）；调用开始时就定下区间。
    pub fn read_events(
        &self,
        from: Option<SessionLogOffset>,
        to: Option<SessionLogOffset>,
    ) -> LocalBoxFuture<'static, Result<Vec<Rc<SessionEvent>>, DshError>> {
        let events: Vec<Rc<SessionEvent>> = {
            let log = self.inner.log.borrow();
            let len = log.len();
            let start = from
                .map_or(0, |offset| {
                    usize::try_from(offset.get()).unwrap_or(usize::MAX)
                })
                .min(len);
            let end = to
                .map_or(len, |offset| {
                    usize::try_from(offset.get()).unwrap_or(usize::MAX)
                })
                .min(len)
                .max(start);
            log[start..end].to_vec()
        };
        Box::pin(async move { Ok(events) })
    }

    /// 继承切点之后的自有事件（新数组）。
    pub fn own_events(&self) -> Vec<Rc<SessionEvent>> {
        let log = self.inner.log.borrow();
        let start = usize::try_from(self.inner.inherited_event_count.get())
            .unwrap_or(usize::MAX)
            .min(log.len());
        log[start..].to_vec()
    }

    /// 一个 `seq` 是不是本会话自有的事件（`inherited <= seq < seq()`）。
    pub fn is_own_seq(&self, seq: SessionSeq) -> bool {
        seq.get() >= self.inner.inherited_event_count.get() && seq.get() < self.seq().get()
    }

    /// 本数据的只读视图（每次给同一个对象；看得到后续 append）。
    pub fn readonly_view(&self) -> Rc<dyn ReadonlySessionData> {
        self.inner.data.readonly_view()
    }

    /// 表面视图（§6.3）：节点、系统节点、两代计数。
    ///
    /// # Errors
    ///
    /// `session.projection_removed`：缓存过的投影定义已被卸载。
    pub fn surface(&self) -> Result<SurfaceView, DshError> {
        let log = self.inner.log.borrow();
        self.inner.surface.surface_view(&log)
    }

    /// 按表面节点顺序派生消息（附录 C.1；空内容的 system / developer / assistant 不出消息），
    /// 带增量缓存（`content_generation` 变则重算，§7.3）。
    ///
    /// # Errors
    ///
    /// `session.projection_removed`（缓存过它的派生读拒读）、`session.log_corrupt`（节点指向不在日志里的事件）。
    pub fn derive_messages(&self) -> Result<Vec<Rc<Message>>, DshError> {
        let log = self.inner.log.borrow();
        let nodes = self.inner.surface.nodes(&log)?;
        let generation = self.inner.surface.content_generation(&log)?;
        let mut cache = self.inner.derived.borrow_mut();
        if cache.generation != generation {
            cache.messages.clear();
            cache.nodes_projected = 0;
            cache.generation = generation;
        }
        let start = cache.nodes_projected.min(nodes.len());
        for seq in &nodes[start..] {
            let index = usize::try_from(seq.get()).unwrap_or(usize::MAX);
            let Some(event) = log.get(index).filter(|event| event.seq == *seq) else {
                return Err(DshError::new(
                    ErrorCode::LogCorrupt,
                    format!(
                        "surface node seq {seq} does not resolve to an event in the log (log length {})",
                        log.len()
                    ),
                ));
            };
            if let Some(message) = self.inner.surface.derive_event_message(&log, event)? {
                cache.messages.push(message);
            }
        }
        cache.nodes_projected = nodes.len();
        Ok(cache.messages.clone())
    }

    /// 单事件的投影（附录 C.1，含已注册插件投影的影响）。
    ///
    /// # Errors
    ///
    /// `session.projection_removed`：缓存过它的投影定义已被卸载。
    pub fn derive_event_message(
        &self,
        event: &SessionEvent,
    ) -> Result<Option<Rc<Message>>, DshError> {
        let log = self.inner.log.borrow();
        self.inner.surface.derive_event_message(&log, event)
    }

    /// 最新 `request/header` 的规范化快照（首个之前是 `None`）；读 `requestHeader` 状态。
    ///
    /// # Errors
    ///
    /// `session.state_type_mismatch` 或该状态键的 `apply` 抛出的错误。
    pub fn request_header(&self) -> Result<Option<Rc<crate::values::EpochHeader>>, DshError> {
        let view = self.inner.data.readonly_view();
        let Some(entry) = read_state::<RequestHeaderState>(&*view, REQUEST_HEADER_STATE_KEY)?
        else {
            return Ok(None);
        };
        if let Some(err) = entry.error {
            return Err(err);
        }
        Ok(entry.value.as_ref().clone())
    }

    /// 最新 `request/context` 的数据拷贝（首个之前是 `None`）；读 `requestContext` 状态。
    ///
    /// # Errors
    ///
    /// `session.state_type_mismatch` 或该状态键的 `apply` 抛出的错误。
    pub fn request_context(
        &self,
    ) -> Result<Option<Rc<crate::session::RequestContextEvent>>, DshError> {
        let view = self.inner.data.readonly_view();
        let Some(entry) = read_state::<RequestContextState>(&*view, REQUEST_CONTEXT_STATE_KEY)?
        else {
            return Ok(None);
        };
        if let Some(err) = entry.error {
            return Err(err);
        }
        Ok(entry.value.as_ref().clone())
    }

    /// 工具历史快照（附录 C.5）；读 `toolHistory` 状态。
    ///
    /// # Errors
    ///
    /// `session.state_unregistered`（`toolHistory` 状态没注册）、该状态键的 `apply` 抛出的错误、
    /// `session.log_corrupt`（池下标越界）。
    pub fn tool_history(&self) -> Result<ToolHistory, DshError> {
        let view = self.inner.data.readonly_view();
        let Some(entry) = read_state::<Rc<ToolHistoryFold>>(&*view, TOOL_HISTORY_STATE_KEY)? else {
            return Err(DshError::new(
                ErrorCode::StateUnregistered,
                format!(
                    "session \"{}\" has no registered \"{TOOL_HISTORY_STATE_KEY}\" state",
                    self.id()
                ),
            ));
        };
        if let Some(err) = entry.error {
            return Err(err);
        }
        snapshot_tool_history(entry.value.as_ref())
    }

    /// 请求序列边界（附录 C.4）：按日志切出每个系列 `{ start_seq, header(规范化), reason }`。
    pub fn request_series(&self) -> Vec<RequestSeries> {
        let log = self.inner.log.borrow();
        request_series(&log)
    }

    /// 批 append 派发期间当前正在派发的那条事件（`None` = 不在批量派发里）。
    pub fn current_batch_publication(&self) -> Option<Rc<SessionEvent>> {
        self.inner.batch_publication.borrow().clone()
    }

    pub(crate) fn attached_entry(&self) -> Option<Rc<StoreEntry>> {
        match &*self.inner.attachment.borrow() {
            Attachment::Entered(weak) => weak.upgrade(),
            _ => None,
        }
    }

    pub(crate) fn is_already_attached(&self) -> bool {
        matches!(*self.inner.attachment.borrow(), Attachment::Entered(_))
    }
}
