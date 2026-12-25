//! 数组实现（方案 §5.8）：内存里的会话数据与它的只读转发视图。
//!
//! - [`ArraySessionData`]：`header` + 事件数组 + 继承切点 + 状态表；可写实例的 `append` 只接受
//!   下一个连续 `seq` 的已校验事件（否则 `session.seq_gap`）；
//! - 只读实例（[ArraySessionData::readonly]）的 `append` 回 `session.data_readonly`；
//! - `flush` / `close` 是空操作但语义在位（内存实现没有写句柄）；
//! - `fork` 一律拒（码 `session.data_unavailable`，消息点名 fork 与 P1-02）。

use std::cell::{Cell, RefCell};
use std::fmt;
use std::rc::Rc;

use cordis_core::LocalBoxFuture;

use crate::error::{DshError, ErrorCode};
use crate::session::{SessionEvent, SessionHeader, SessionId, SessionLogOffset, SessionSeq};
use crate::session_data::data::{ReadonlySessionData, SessionData};
use crate::session_data::state::{RawStateEntry, StateFailure, StateSnapshot, StateTable};

thread_local! {
    static NEXT_DATA_ID: Cell<u64> = const { Cell::new(1) };
}

fn next_data_id() -> u64 {
    NEXT_DATA_ID.with(|next| {
        let id = next.get();
        next.set(id + 1);
        id
    })
}

struct DataInner {
    id: u64,
    header: SessionHeader,
    inherited_event_count: SessionLogOffset,
    events: RefCell<Vec<Rc<SessionEvent>>>,
    table: Rc<StateTable>,
    writable: bool,
}

impl fmt::Debug for DataInner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ArraySessionData")
            .field("id", &self.header.id)
            .field("events", &self.events.borrow().len())
            .field("inherited_event_count", &self.inherited_event_count)
            .field("writable", &self.writable)
            .finish()
    }
}

impl DataInner {
    fn seq(&self) -> SessionLogOffset {
        SessionLogOffset::new(self.events.borrow().len() as u64)
    }

    fn event_at(&self, seq: SessionSeq) -> Option<Rc<SessionEvent>> {
        let index = usize::try_from(seq.get()).ok()?;
        let events = self.events.borrow();
        events.get(index).filter(|event| event.seq == seq).cloned()
    }

    fn snapshot_range(
        &self,
        from: Option<SessionLogOffset>,
        to: Option<SessionLogOffset>,
    ) -> Vec<Rc<SessionEvent>> {
        let events = self.events.borrow();
        let len = events.len();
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
        events[start..end].to_vec()
    }

    fn fork_error(&self, child_id: &SessionId, at: SessionSeq) -> DshError {
        DshError::new(
            ErrorCode::DataUnavailable,
            format!(
                "session \"{}\" in-memory data does not support fork (child \"{child_id}\", at seq {at}); fork seeds land in P1-02",
                self.header.id
            ),
        )
    }

    fn append_events(&self, events: &[Rc<SessionEvent>]) -> Result<(), DshError> {
        if !self.writable {
            return Err(DshError::new(
                ErrorCode::DataReadonly,
                format!("session \"{}\" data is read-only", self.header.id),
            ));
        }
        let mut log = self.events.borrow_mut();
        let start = log.len();
        for (index, event) in events.iter().enumerate() {
            let expected = start + index;
            let actual = event.seq.get();
            if usize::try_from(actual).ok() != Some(expected) {
                return Err(DshError::new(
                    ErrorCode::SeqGap,
                    format!(
                        "event \"{}\" at index {index} has seq {actual} (expected {expected}); session log must be contiguous from 0",
                        event.type_name()
                    ),
                ));
            }
        }
        log.extend(events.iter().cloned());
        Ok(())
    }
}

fn read_events_future(
    events: Vec<Rc<SessionEvent>>,
) -> LocalBoxFuture<'static, Result<Vec<Rc<SessionEvent>>, DshError>> {
    Box::pin(async move { Ok(events) })
}

fn fork_rejected(
    error: DshError,
) -> LocalBoxFuture<'static, Result<Rc<dyn SessionData>, DshError>> {
    Box::pin(async move { Err(error) })
}

fn ok_future() -> LocalBoxFuture<'static, Result<(), DshError>> {
    Box::pin(async { Ok(()) })
}

/// 数组实现的内存会话数据（§5.8）：可写实例由 `sessionData` 服务造；
/// [ArraySessionData::readonly] 造的是只读实例（`append` 回 `session.data_readonly`）。
pub struct ArraySessionData {
    inner: Rc<DataInner>,
    view: RefCell<Option<Rc<ReadonlyView>>>,
}

impl fmt::Debug for ArraySessionData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.inner.fmt(f)
    }
}

impl ArraySessionData {
    pub(crate) fn new(
        header: SessionHeader,
        inherited_event_count: SessionLogOffset,
        events: Vec<Rc<SessionEvent>>,
        table: Rc<StateTable>,
    ) -> Self {
        Self {
            inner: Rc::new(DataInner {
                id: next_data_id(),
                header,
                inherited_event_count,
                events: RefCell::new(events),
                table,
                writable: true,
            }),
            view: RefCell::new(None),
        }
    }

    /// 造一份**只读**数组数据：`append` 一律回 `session.data_readonly`（内存只读打开路径与用例用）。
    ///
    /// 只读数据不挂任何 `sessionData` 服务的状态表（不参与状态推进）。
    pub fn readonly(
        header: SessionHeader,
        inherited_event_count: SessionLogOffset,
        events: Vec<Rc<SessionEvent>>,
    ) -> Self {
        Self {
            inner: Rc::new(DataInner {
                id: next_data_id(),
                header,
                inherited_event_count,
                events: RefCell::new(events),
                table: StateTable::new(),
                writable: false,
            }),
            view: RefCell::new(None),
        }
    }

    fn readonly_view_cached(&self) -> Rc<dyn ReadonlySessionData> {
        let existing = self.view.borrow().clone();
        let view = existing.unwrap_or_else(|| {
            let view = Rc::new(ReadonlyView {
                inner: self.inner.clone(),
            });
            *self.view.borrow_mut() = Some(view.clone());
            view
        });
        view
    }
}

impl ReadonlySessionData for ArraySessionData {
    fn header(&self) -> &SessionHeader {
        &self.inner.header
    }

    fn inherited_event_count(&self) -> SessionLogOffset {
        self.inner.inherited_event_count
    }

    fn seq(&self) -> SessionLogOffset {
        self.inner.seq()
    }

    fn event_at(&self, seq: SessionSeq) -> Option<Rc<SessionEvent>> {
        self.inner.event_at(seq)
    }

    fn read_events(
        &self,
        from: Option<SessionLogOffset>,
        to: Option<SessionLogOffset>,
    ) -> LocalBoxFuture<'static, Result<Vec<Rc<SessionEvent>>, DshError>> {
        read_events_future(self.inner.snapshot_range(from, to))
    }

    fn get_state(&self, key: &str) -> Option<RawStateEntry> {
        self.inner.table.get_state(self, key)
    }

    fn get_states(&self, keys: Option<&[&str]>) -> StateSnapshot {
        self.inner.table.get_states(self, keys)
    }

    fn view_id(&self) -> u64 {
        self.inner.id
    }

    fn fork(
        &self,
        child_id: &SessionId,
        at: SessionSeq,
    ) -> LocalBoxFuture<'static, Result<Rc<dyn SessionData>, DshError>> {
        fork_rejected(self.inner.fork_error(child_id, at))
    }
}

impl SessionData for ArraySessionData {
    fn append(&self, events: &[Rc<SessionEvent>]) -> Result<(), DshError> {
        self.inner.append_events(events)
    }

    fn flush(&self) -> LocalBoxFuture<'static, Result<(), DshError>> {
        ok_future()
    }

    fn close(&self) -> LocalBoxFuture<'static, Result<(), DshError>> {
        ok_future()
    }

    fn readonly_view(&self) -> Rc<dyn ReadonlySessionData> {
        self.readonly_view_cached()
    }

    fn advance_states(&self, event: &Rc<SessionEvent>) -> Vec<StateFailure> {
        let view = self.readonly_view_cached();
        self.inner.table.advance(&*view, event)
    }
}

/// 可写数据的只读转发视图：每次 `readonly_view()` 给同一个对象，看得到后续 append。
struct ReadonlyView {
    inner: Rc<DataInner>,
}

impl fmt::Debug for ReadonlyView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.inner.fmt(f)
    }
}

impl ReadonlySessionData for ReadonlyView {
    fn header(&self) -> &SessionHeader {
        &self.inner.header
    }

    fn inherited_event_count(&self) -> SessionLogOffset {
        self.inner.inherited_event_count
    }

    fn seq(&self) -> SessionLogOffset {
        self.inner.seq()
    }

    fn event_at(&self, seq: SessionSeq) -> Option<Rc<SessionEvent>> {
        self.inner.event_at(seq)
    }

    fn read_events(
        &self,
        from: Option<SessionLogOffset>,
        to: Option<SessionLogOffset>,
    ) -> LocalBoxFuture<'static, Result<Vec<Rc<SessionEvent>>, DshError>> {
        read_events_future(self.inner.snapshot_range(from, to))
    }

    fn get_state(&self, key: &str) -> Option<RawStateEntry> {
        self.inner.table.get_state(self, key)
    }

    fn get_states(&self, keys: Option<&[&str]>) -> StateSnapshot {
        self.inner.table.get_states(self, keys)
    }

    fn view_id(&self) -> u64 {
        self.inner.id
    }

    fn fork(
        &self,
        child_id: &SessionId,
        at: SessionSeq,
    ) -> LocalBoxFuture<'static, Result<Rc<dyn SessionData>, DshError>> {
        fork_rejected(self.inner.fork_error(child_id, at))
    }
}
