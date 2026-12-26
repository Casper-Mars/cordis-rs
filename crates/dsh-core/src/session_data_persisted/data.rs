//! 持久 SessionData（方案 §6.4）：对应 TS `@deepseek-ai/dsh-session-data-persisted` 的 `ReadonlyPersistedSessionData` /
//! `PersistedSessionData`。
//!
//! 三件事叠在 [`ArraySessionData`] 上：
//! 1. **句柄绑定**：`create` / `open(Write)` 拿到的写句柄由这里持有，`close` 释放它；
//! 2. **未落盘后缀**：`flush` 把 `stored_count` 之后的事件交给句柄（种子 / 继承标记 / 恢复 closer 这些在
//!    Session 进表之前就进了内存日志的事件），幂等；`close` 先 flush 再关句柄；
//! 3. **只读快照**：`open(Read)` 的数据没有句柄（`flush` / `close` 空操作），`persisted_event_count` 记着
//!    读回来的条数（不含内存里合成的 closer）；
//! 4. **fork**：`fork(child_id, at)` 造子日志（父前缀 + 继承标记 + forked closers）→ 先表面回放（P1-01 的
//!    Restore 口径；与 `create_with_options` 共用 `fork::validate_fork_log`；失败不碰存储）→ 父的未落盘后缀
//!    flush → 经绑定的 `sessionData.create` 带 `parentSource` 建子会话（TS 的 `buildForkCreation` +
//!    `this.service.create`）。
//!
//! **fork 边界不合法的码复用**（登记为到 T8 / CTO 的差异项）：TS 是 `SessionForkError INVALID_BOUNDARY`，
//! Rust 码表由 T1 定形、本卡不动 `error.rs`，所以边界不合法（不存在的边界 / 不在存储里的边界 /
//! 不连续的 seq）落 `session.inherited_cut`；调用方按码分流时，`inherited_cut` 同时表示「继承切点 /
//! 计数不一致」与「fork 边界不合法」—— 消息里带 `fork child "...": fork boundary is invalid` 与
//! `last seq` / `last stored seq` 区分。
//!
//! live 事件（进表之后 append 的）不经过这里送盘：由后端的 `session/event` 监听经同一个句柄写
//! （§7.2）。两边可能都送同一批（`flush` 按 `stored_count` 送、监听按事件送），句柄的 `append` 对已落盘的
//! 前缀幂等跳过（见 `session_persistence_jsonl::backend`）。

use std::cell::Cell;
use std::fmt;
use std::rc::Rc;

use cordis_core::LocalBoxFuture;
use serde_json::json;

use crate::error::{DshError, ErrorCode};
use crate::session::{
    build_session_header, SessionEvent, SessionHeader, SessionHeaderMeta, SessionId,
    SessionLogOffset, SessionSeq,
};
use crate::session_data::array::ArraySessionData;
use crate::session_data::state::{RawStateEntry, StateFailure, StateSnapshot, StateTable};
use crate::session_data::{
    ReadonlySessionData, SessionData, SessionDataCreateOptions, SessionDataService,
};
use crate::session_data_persisted::closers::{open_turn_closers, OpenTurnCloseCause};
use crate::session_data_persisted::fork::validate_fork_log;
use crate::session_persistence::{ParentSource, SessionHandle};

struct PersistedInner {
    /// 造这份数据的服务（`fork` 经它 `create` 子会话，TS 的 `this.service`）。
    service: SessionDataService,
    data: ArraySessionData,
    handle: Option<Rc<dyn SessionHandle>>,
    /// 句柄已经落过多少条（`flush` 从这里之后取后缀）。
    stored_count: Cell<u64>,
    /// 读打开时从存储读回的条数（不含内存里合成的 closer）；可写数据是 `None`。
    persisted_event_count: Option<SessionLogOffset>,
    /// `close` 只做一次（幂等）。
    closed: Cell<bool>,
}

impl fmt::Debug for PersistedInner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PersistedSessionData")
            .field("id", &self.data.header().id)
            .field("events", &self.data.seq().get())
            .field("handle", &self.handle.is_some())
            .field("stored_count", &self.stored_count.get())
            .field("closed", &self.closed.get())
            .finish()
    }
}

impl PersistedInner {
    /// 把 `stored_count` 之后的未落盘后缀交给句柄，再一次 fsync（§6.4）。
    async fn flush_now(&self) -> Result<(), DshError> {
        let Some(handle) = &self.handle else {
            return Ok(());
        };
        let start = self.stored_count.get();
        let suffix = self
            .data
            .read_events(Some(SessionLogOffset::new(start)), None)
            .await?;
        if !suffix.is_empty() {
            handle.append(suffix.clone(), None).await?;
            self.stored_count.set(start + suffix.len() as u64);
        }
        handle.flush(None).await
    }

    /// 先 flush 再关句柄（幂等；没有句柄 = 空操作）。
    async fn close_now(&self) -> Result<(), DshError> {
        let Some(handle) = &self.handle else {
            return Ok(());
        };
        if self.closed.get() {
            return Ok(());
        }
        self.closed.set(true);
        // 句柄已经被别人关掉（`session/disposed` 的收尾先跑了）：那次 close 已经排空过，
        // 这次 flush 的 `persistence_closed` 不算失败（close 仍幂等）。
        let flushed = match self.flush_now().await {
            Err(error) if error.code() == ErrorCode::PersistenceClosed => Ok(()),
            other => other,
        };
        let closed = handle.close().await;
        // 排空失败是首要原因；句柄照样关掉（不能泄漏写所有权）。
        match (flushed, closed) {
            (Err(error), _) => Err(error),
            (Ok(()), Err(error)) => Err(error),
            (Ok(()), Ok(())) => Ok(()),
        }
    }
}

/// 持久会话数据（§6.4）：`create` / `open(Write)` 的可写数据绑着一个写句柄；`open(Read)` 的是只读快照。
pub struct PersistedSessionData {
    inner: Rc<PersistedInner>,
}

impl fmt::Debug for PersistedSessionData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.inner.fmt(f)
    }
}

/// fork 边界不合法（TS `SessionForkError` 的 `INVALID_BOUNDARY`）：码表里没有专门的码，落在
/// `session.inherited_cut`（切点 / 边界同一条规则域），消息带父 / 子 id 与边界值。
fn fork_boundary_error(child_id: &SessionId, source_id: &SessionId, detail: &str) -> DshError {
    DshError::new(
        ErrorCode::InheritedCut,
        format!("session \"{source_id}\": fork child \"{child_id}\" boundary is invalid: {detail}"),
    )
}

impl PersistedSessionData {
    /// 可写数据：挂服务的状态表 + 写句柄（`stored_count` = 句柄已经落过的条数）。
    pub(crate) fn writable(
        service: SessionDataService,
        header: SessionHeader,
        inherited_event_count: SessionLogOffset,
        events: Vec<Rc<SessionEvent>>,
        table: Rc<StateTable>,
        handle: Rc<dyn SessionHandle>,
        stored_count: u64,
    ) -> Self {
        Self {
            inner: Rc::new(PersistedInner {
                service,
                data: ArraySessionData::new(header, inherited_event_count, events, table),
                handle: Some(handle),
                stored_count: Cell::new(stored_count),
                persisted_event_count: None,
                closed: Cell::new(false),
            }),
        }
    }

    /// 只读快照（`open(Read)`）：没有句柄、不挂状态表；`persisted_event_count` = 读回来的条数。
    pub(crate) fn readonly(
        service: SessionDataService,
        header: SessionHeader,
        inherited_event_count: SessionLogOffset,
        events: Vec<Rc<SessionEvent>>,
        persisted_event_count: SessionLogOffset,
    ) -> Self {
        Self {
            inner: Rc::new(PersistedInner {
                service,
                data: ArraySessionData::readonly(header, inherited_event_count, events),
                handle: None,
                stored_count: Cell::new(persisted_event_count.get()),
                persisted_event_count: Some(persisted_event_count),
                closed: Cell::new(false),
            }),
        }
    }

    /// fork（§7.6 / TS `PersistedSessionData.fork` + `buildForkCreation`）：在 `at` 切点造子会话。
    ///
    /// 顺序与 TS 一致：边界校验（不存在的边界 / 不在存储里的边界 / 不连续的 seq）→ 子日志
    /// （父前缀 + `session/end-seed{inherited:true}`（切点 = `at + 1`）+ forked closers）→
    /// **先表面回放**（P1-01 的 Restore 口径：不过就不碰存储，一个字节都不写）→ 父的未落盘后缀 flush →
    /// 经 `sessionData.create` 带 `parentSource` 建子会话（后端读父前缀、写子日志）。
    async fn fork_child(
        inner: Rc<PersistedInner>,
        child_id: &SessionId,
        at: SessionSeq,
    ) -> Result<Rc<dyn SessionData>, DshError> {
        let source_id = inner.data.header().id.clone();
        let events = inner.data.read_events(None, None).await?;
        let log_len = events.len() as u64;
        if at.get() >= log_len {
            let last = events
                .last()
                .map_or_else(|| "none".to_string(), |event| event.seq.get().to_string());
            return Err(fork_boundary_error(
                child_id,
                &source_id,
                &format!(
                    "fork boundary {} does not exist in session \"{source_id}\" (last seq: {last})",
                    at.get()
                ),
            ));
        }
        if let Some(stored) = inner.persisted_event_count {
            if at.get() >= stored.get() {
                let last = if stored.get() == 0 {
                    "none".to_string()
                } else {
                    (stored.get() - 1).to_string()
                };
                return Err(fork_boundary_error(
                    child_id,
                    &source_id,
                    &format!(
                        "fork boundary {} is not stored in session \"{source_id}\" (last stored seq: {last})",
                        at.get()
                    ),
                ));
            }
        }
        let values: Vec<SessionEvent> = events.iter().map(|event| (**event).clone()).collect();
        let boundary = at.get() as usize;
        if values[boundary].seq.get() != at.get() {
            return Err(fork_boundary_error(
                child_id,
                &source_id,
                &format!(
                    "fork boundary {} does not match a contiguous event seq in session \"{source_id}\"",
                    at.get()
                ),
            ));
        }
        let end_seq = at.get() + 1;
        let mut seed: Vec<SessionEvent> = values[..=boundary].to_vec();
        seed.push(SessionEvent::from_json(
            &json!({
                "type": "session/end-seed",
                "seq": end_seq,
                "time": values[boundary].time.get(),
                "data": { "inherited": true },
            }),
            end_seq as usize,
        )?);
        seed.extend(open_turn_closers(&seed, OpenTurnCloseCause::Forked)?);
        let meta = SessionHeaderMeta {
            cwd: inner.data.header().cwd.clone(),
            is_seeded: true,
            ..SessionHeaderMeta::default()
        };
        let parent_source = ParentSource {
            session_id: source_id.clone(),
            end_seq: SessionLogOffset::new(end_seq),
            continuation: seed[end_seq as usize..]
                .iter()
                .cloned()
                .map(Rc::new)
                .collect(),
        };
        // 先表面回放：与 `create_with_options(parent_source)` 共用同一份正文（TS 的 checkSessionLog →
        // appendInheritedSeedMarker → validateSessionLog）；失败就上抛 —— 父的 flush 与存储一个字节都不碰。
        let candidate_header = build_session_header(child_id, &meta)?;
        let prepared = validate_fork_log(
            &candidate_header,
            Some(SessionLogOffset::new(end_seq)),
            &parent_source,
            &values[..=boundary],
        )?;
        // 父的已接受事件先落盘（父有活跃写句柄时后端还会再排空一次）。
        inner.flush_now().await?;
        inner
            .service
            .create_with_options(
                child_id,
                Some(meta),
                SessionDataCreateOptions {
                    cancel: None,
                    inherited_event_count: Some(prepared.inherited),
                    parent_source: Some(ParentSource {
                        session_id: source_id,
                        end_seq: prepared.end_seq,
                        continuation: prepared.continuation,
                    }),
                },
            )
            .await
    }

    /// 从存储读回的条数（不含内存里合成的 closer）；可写数据是 `None`。
    pub fn persisted_event_count(&self) -> Option<SessionLogOffset> {
        self.inner.persisted_event_count
    }

    /// 句柄已经落过多少条事件（诊断 / 断言用）。
    pub fn stored_count(&self) -> u64 {
        self.inner.stored_count.get()
    }
}

impl ReadonlySessionData for PersistedSessionData {
    fn header(&self) -> &SessionHeader {
        self.inner.data.header()
    }

    fn inherited_event_count(&self) -> SessionLogOffset {
        self.inner.data.inherited_event_count()
    }

    fn seq(&self) -> SessionLogOffset {
        self.inner.data.seq()
    }

    fn event_at(&self, seq: SessionSeq) -> Option<Rc<SessionEvent>> {
        self.inner.data.event_at(seq)
    }

    fn read_events(
        &self,
        from: Option<SessionLogOffset>,
        to: Option<SessionLogOffset>,
    ) -> LocalBoxFuture<'static, Result<Vec<Rc<SessionEvent>>, DshError>> {
        self.inner.data.read_events(from, to)
    }

    fn get_state(&self, key: &str) -> Option<RawStateEntry> {
        self.inner.data.get_state(key)
    }

    fn get_states(&self, keys: Option<&[&str]>) -> StateSnapshot {
        self.inner.data.get_states(keys)
    }

    fn view_id(&self) -> u64 {
        self.inner.data.view_id()
    }

    fn fork(
        &self,
        child_id: &SessionId,
        at: SessionSeq,
    ) -> LocalBoxFuture<'static, Result<Rc<dyn SessionData>, DshError>> {
        let inner = Rc::clone(&self.inner);
        let child_id = child_id.clone();
        Box::pin(async move { Self::fork_child(inner, &child_id, at).await })
    }
}

impl SessionData for PersistedSessionData {
    fn append(&self, events: &[Rc<SessionEvent>]) -> Result<(), DshError> {
        self.inner.data.append(events)
    }

    fn flush(&self) -> LocalBoxFuture<'static, Result<(), DshError>> {
        let inner = Rc::clone(&self.inner);
        Box::pin(async move { inner.flush_now().await })
    }

    fn close(&self) -> LocalBoxFuture<'static, Result<(), DshError>> {
        let inner = Rc::clone(&self.inner);
        Box::pin(async move { inner.close_now().await })
    }

    fn readonly_view(&self) -> Rc<dyn ReadonlySessionData> {
        self.inner.data.readonly_view()
    }

    fn advance_states(&self, event: &Rc<SessionEvent>) -> Vec<StateFailure> {
        self.inner.data.advance_states(event)
    }
}
