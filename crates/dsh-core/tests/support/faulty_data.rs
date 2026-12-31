//! 债-1：**可注入写失败的 `SessionData` 包装**（测试侧，不进产品代码）。
//!
//! 包一份已有的 [`SessionData`]，把**指定的那一次 `append`** 改成 `Err`（只失败一次，之后照常写）——
//! 用来断言 `merge_step_end` 的两条路（`step/end` 写不下来时 outcome 怎么并）：
//!
//! - 成功路写不下 ⇒ 这一步转成失败（`step/end could not be recorded after the step settled`）；
//! - 失败路写不下 ⇒ **原失败优先**，只多记一条 warn（`the original failure stands`）。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use cordis_core::LocalBoxFuture;
use dsh_core::error::{DshError, ErrorCode};
use dsh_core::session::{SessionEvent, SessionHeader, SessionId, SessionLogOffset, SessionSeq};
use dsh_core::session_data::state::{RawStateEntry, StateFailure, StateSnapshot};
use dsh_core::session_data::{ReadonlySessionData, SessionData};

/// 可注入写失败的会话数据：把「下一次（或下 N 次）含指定事件类型的 `append`」改成 `Err`。
///
/// `fail_next_append_of` 只失败一次（债-1 的既有用法：批写失败 ⇒ 补结果照常写）；要**连着失败两次**
/// （批写 `tool/result` 失败、补结果那次 `tool/result` 也失败 —— 聚合错误的用例）用
/// `fail_appends_of(type, 2)`。
pub struct FaultySessionData {
    inner: Rc<dyn SessionData>,
    /// 要失败的那一类事件名 + 还剩几次（`None` = 不注入）。
    fail_on: RefCell<Option<(String, usize)>>,
    /// 已经注入过几次。
    injected: Cell<usize>,
}

impl std::fmt::Debug for FaultySessionData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FaultySessionData")
            .field("fail_on", &self.fail_on.borrow())
            .field("injected", &self.injected.get())
            .finish()
    }
}

impl FaultySessionData {
    /// 包一份会话数据（默认不注入；注入过之后就退回内层的行为）。
    #[must_use]
    pub fn new(inner: Rc<dyn SessionData>) -> Rc<Self> {
        Rc::new(FaultySessionData {
            inner,
            fail_on: RefCell::new(None),
            injected: Cell::new(0),
        })
    }

    /// 让**下一次**含 `type_name` 事件的 `append` 回 `Err`（只失败一次）。
    pub fn fail_next_append_of(&self, type_name: &str) {
        self.fail_appends_of(type_name, 1);
    }

    /// 让接下来 `times` 次含 `type_name` 事件的 `append` 都回 `Err`（用完自动停）。
    pub fn fail_appends_of(&self, type_name: &str, times: usize) {
        *self.fail_on.borrow_mut() = if times == 0 {
            None
        } else {
            Some((type_name.to_string(), times))
        };
    }

    /// 已经注入过几次失败。
    #[must_use]
    pub fn injected(&self) -> usize {
        self.injected.get()
    }

    /// 当成 `Rc<dyn SessionData>` 交出去（`ctx.agents.create_from_data` 要它）。
    #[must_use]
    pub fn handle(self: &Rc<Self>) -> Rc<dyn SessionData> {
        Rc::clone(self) as Rc<dyn SessionData>
    }
}

impl ReadonlySessionData for FaultySessionData {
    fn header(&self) -> &SessionHeader {
        self.inner.header()
    }

    fn inherited_event_count(&self) -> SessionLogOffset {
        self.inner.inherited_event_count()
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
        self.inner.read_events(from, to)
    }

    fn get_state(&self, key: &str) -> Option<RawStateEntry> {
        self.inner.get_state(key)
    }

    fn get_states(&self, keys: Option<&[&str]>) -> StateSnapshot {
        self.inner.get_states(keys)
    }

    fn view_id(&self) -> u64 {
        self.inner.view_id()
    }

    fn fork(
        &self,
        child_id: &SessionId,
        at: SessionSeq,
    ) -> LocalBoxFuture<'static, Result<Rc<dyn SessionData>, DshError>> {
        self.inner.fork(child_id, at)
    }
}

impl SessionData for FaultySessionData {
    /// 命中注入的事件类型 ⇒ 这一次回 `Err`（注入只生效一次），其余照常写内层。
    fn append(&self, events: &[Rc<SessionEvent>]) -> Result<(), DshError> {
        let hit = {
            let mut fail_on = self.fail_on.borrow_mut();
            match fail_on.as_mut() {
                Some((name, remaining))
                    if events.iter().any(|event| event.payload.type_name() == name) =>
                {
                    *remaining -= 1;
                    if *remaining == 0 {
                        *fail_on = None;
                    }
                    true
                }
                _ => false,
            }
        };
        if hit {
            self.injected.set(self.injected.get() + 1);
            return Err(DshError::new(
                ErrorCode::DataUnavailable,
                "injected append failure (a faulty session data for tests)",
            ));
        }
        self.inner.append(events)
    }

    fn flush(&self) -> LocalBoxFuture<'static, Result<(), DshError>> {
        self.inner.flush()
    }

    fn close(&self) -> LocalBoxFuture<'static, Result<(), DshError>> {
        self.inner.close()
    }

    fn readonly_view(&self) -> Rc<dyn ReadonlySessionData> {
        self.inner.readonly_view()
    }

    fn advance_states(&self, event: &Rc<SessionEvent>) -> Vec<StateFailure> {
        self.inner.advance_states(event)
    }
}
