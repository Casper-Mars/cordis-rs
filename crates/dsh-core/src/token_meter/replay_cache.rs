//! 可重建的位置价格缓存（P1-03 方案 §6.6 / §7.6；账本 P103-B36）：每会话一份，随时可丢弃重算。
//!
//! 对应上游 `token-meter/src/index.ts` 的 `ReplayState` / `_sync` / `_foldEvent`：
//!
//! - 缓存只装**可重建**的东西：已消费到的事件位置、表面节点价、当前 header、锚点（`anchorNodes` +
//!   `anchorHeader`），外加未注册投影时的本地 `pendingMeasurement`（与投影同一个纯转移）；
//! - [`ReplayCache::sync`] 把缓存追到日志尾部：逐事件先看 `tokenMeasurement` 投影给出的 `invalidSeq`，
//!   在该位置**重算并报原错**（先按原来的 assistant 校验次序把表面计划跑一遍，再提交任何价格）；
//! - 投影状态与本地折叠对不上（`headerSeq` / `anchor.headerSeq` 与缓存里的 header 引用不一致）⇒
//!   **丢弃缓存、从头再算**（上游同），所以缓存不承载任何恢复事实。本期投影不落检查点（P1-02 不
//!   持久化投影状态），这条守卫在正常路径上不触发；保留它是因为方案写明、且检查点恢复一上来就要它；
//! - **锚点记录的不变量**（`fold_event` 与 `measurement_projection::advance_measurement` 的隐蔽耦合）：
//!   缓存里的 `anchor_nodes` / `anchor_header` 只在 `assistant/message` 那一臂记，判据是**该事件的计量
//!   转移被接受**（`stepStart` 对得上）：`catch_up` 在 `invalidSeq == event.seq` 时先把 `advance_measurement`
//!   跑一遍（失败就抛原错）才进 `fold_event`，所以被拒的 `assistant/message` 既不改表面节点、也不记锚点；
//!   被接受的则两边一起记。也就是说「缓存记了锚点」⇔「投影的 `anchor` 来自这条 `assistant/message`」，
//!   两边记的 `header_seq` 同源（`request/header` 换 header 时一起换），`sync` 的一致性检查才判得出对不上；
//! - 会话身份用 `Weak<Session>` + 指针相等判（上游的 `WeakMap<Session, …>`）。会话释放后条目自然失效：
//!   每次 `store_state` 先 `retain` 掉 `Weak` 已升不回来的条目（不同地址再取时不会留下孤儿）；
//!   绝不读时钟 / 随机 / 环境：结果只是日志前缀与 `request_header` 的函数。

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::rc::{Rc, Weak};

use crate::error::{DshError, ErrorCode};
use crate::session::{CoreEvent, EventPayload, SessionEvent, SessionLogOffset, SessionSeq};
use crate::session_projection::ProjectionHandle;
use crate::session_store::Session;
use crate::token_meter::measurement_projection::{
    advance_measurement, apply_measurement_event, MeasurementState,
};
use crate::token_meter::surface_fold::{
    commit_surface_tokens, plan_surface_tokens, MeterSurfaceNode,
};
use crate::values::EpochHeader;

/// 缓存里存的一个 header 引用：规范化快照 + 它的 `request/header` seq。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct HeaderSnapshot {
    /// 定义它的那条 `request/header` 的 seq。
    pub seq: SessionSeq,
    /// 规范化请求头（附录 C.3）。
    pub value: EpochHeader,
}

/// 一个会话的可重建价格缓存（不落盘、不进投影检查点）。
#[derive(Debug, Clone)]
pub(crate) struct ReplayState {
    /// 已经折进缓存的事件数（= 下一条要读的 seq）。
    pub consumed_events: SessionLogOffset,
    /// 已折出来的表面节点（模型可见顺序）。
    pub surface: Vec<MeterSurfaceNode>,
    /// 最新 `request/header` 的规范化快照。
    pub header: Option<HeaderSnapshot>,
    /// 记 `assistant/message` 锚点当时的 header 快照。
    pub anchor_header: Option<HeaderSnapshot>,
    /// 记 `assistant/message` 锚点当时的表面节点（不含锚点消息自己）。
    pub anchor_nodes: Vec<MeterSurfaceNode>,
    /// 没走投影时的本地计量状态（有投影时以投影为准）。
    pub pending_measurement: MeasurementState,
}

impl ReplayState {
    fn empty() -> Self {
        Self {
            consumed_events: SessionLogOffset::new(0),
            surface: Vec::new(),
            header: None,
            anchor_header: None,
            anchor_nodes: Vec::new(),
            pending_measurement: MeasurementState::default(),
        }
    }
}

/// 从缓存里解出一个 header 引用（上游的 `_cachedHeader`）：`seq` 是 `None` ⇒ 没有；等于当前 header 的
/// seq ⇒ 当前值；否则退到锚点的 header 值。
pub(crate) fn cached_header(state: &ReplayState, seq: Option<SessionSeq>) -> Option<EpochHeader> {
    let seq = seq?;
    if let Some(header) = &state.header {
        if header.seq == seq {
            return Some(header.value.clone());
        }
    }
    state
        .anchor_header
        .as_ref()
        .map(|header| header.value.clone())
}

/// 折一条事件进价格缓存（上游的 `_foldEvent`）：换 header、折表面节点、记锚点的表面快照。
///
/// 次序照上游：`assistant/message` 先记锚点（表面还没落地那条消息），再提交表面计划。
/// 上游 `_foldEvent` 里的 `image/offload` 一臂（把已卸载的图片标到节点上）本期不做：那条只影响
/// 路由定价（节点只带一个启发式价，见模块头）。
fn fold_event(state: &mut ReplayState, event: &SessionEvent) -> Result<(), DshError> {
    if let EventPayload::Core(CoreEvent::RequestHeader(payload)) = &event.payload {
        state.header = Some(HeaderSnapshot {
            seq: event.seq,
            value: payload.header.canonical(),
        });
    }
    let plan = if event.is_surface_type() {
        Some(plan_surface_tokens(&state.surface, event)?)
    } else {
        None
    };
    if matches!(
        &event.payload,
        EventPayload::Core(CoreEvent::AssistantMessage(_))
    ) {
        state.anchor_nodes = state.surface.clone();
        state.anchor_header = state.header.clone();
    }
    if let Some(plan) = plan {
        commit_surface_tokens(&mut state.surface, plan);
    }
    Ok(())
}

/// 一次 `sync` 的产物：价格缓存（读数用）与计量状态（基线选择用）。
#[derive(Debug, Clone)]
pub(crate) struct SyncOutcome {
    /// 追到日志尾部之后的价格缓存。
    pub prices: ReplayState,
    /// 同一位置上的计量状态（投影给的，或本地折叠的）。
    pub measurement: MeasurementState,
}

/// 每会话一份的可重建价格缓存表（`WeakMap<Session, ReplayState>` 的 Rust 落法）。
#[derive(Default)]
pub(crate) struct ReplayCache {
    states: RefCell<HashMap<usize, (Weak<Session>, ReplayState)>>,
}

impl fmt::Debug for ReplayCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReplayCache")
            .field("sessions", &self.states.borrow().len())
            .finish()
    }
}

impl ReplayCache {
    /// 一张空表（还没有任何会话的缓存）。
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn session_key(session: &Rc<Session>) -> usize {
        Rc::as_ptr(session) as usize
    }

    fn take_state(&self, session: &Rc<Session>) -> ReplayState {
        let key = Self::session_key(session);
        let entry = self.states.borrow_mut().remove(&key);
        match entry {
            Some((weak, state))
                if weak
                    .upgrade()
                    .is_some_and(|held| Rc::ptr_eq(&held, session)) =>
            {
                state
            }
            _ => ReplayState::empty(),
        }
    }

    fn store_state(&self, session: &Rc<Session>, state: ReplayState) {
        let mut states = self.states.borrow_mut();
        // 会话已经释放的条目顺手清掉（`Weak` 升不回来就留不住身份，残留只在两次写入之间短暂存在）。
        states.retain(|_, (weak, _)| weak.strong_count() > 0);
        states.insert(Self::session_key(session), (Rc::downgrade(session), state));
    }

    /// 把缓存追到会话日志的尾部（上游的 `_sync`）。
    ///
    /// 投影状态与本地折叠的 header 引用对不上时丢弃缓存、从第 0 条起用本地折叠重算一遍（不再看投影）。
    ///
    /// # Errors
    ///
    /// `session.log_corrupt`：投影记下的首个失败位置处重算出来的**原错**（边界不合 / 流装不出块），或
    /// 表面计划算不出来；以及读日志 / 投影状态本身的 `session.*` 错。
    pub(crate) fn sync(
        &self,
        session: &Rc<Session>,
        handle: &ProjectionHandle<MeasurementState>,
    ) -> Result<SyncOutcome, DshError> {
        let mut state = self.take_state(session);
        let mut use_projection = true;
        loop {
            let (next_state, measurement, mismatch) =
                self.catch_up(session, handle, state, use_projection)?;
            state = next_state;
            if mismatch {
                // 检查点引用必须对得上原日志：丢弃可重建缓存、用同一套算法从头再算。
                state = ReplayState::empty();
                use_projection = false;
                continue;
            }
            let outcome = SyncOutcome {
                prices: state.clone(),
                measurement,
            };
            self.store_state(session, state);
            return Ok(outcome);
        }
    }

    fn catch_up(
        &self,
        session: &Rc<Session>,
        handle: &ProjectionHandle<MeasurementState>,
        mut state: ReplayState,
        use_projection: bool,
    ) -> Result<(ReplayState, MeasurementState, bool), DshError> {
        let projected: Option<Rc<MeasurementState>> = if use_projection {
            let data = session.readonly_view();
            Some(handle.state_of(&*data)?)
        } else {
            None
        };
        while state.consumed_events < session.seq() {
            let seq = SessionSeq::new(state.consumed_events.get());
            let Some(event) = session.event_at(seq) else {
                return Err(DshError::new(
                    ErrorCode::LogCorrupt,
                    format!(
                        "token meter: session \"{}\" is missing seq {} (log length {})",
                        session.id(),
                        seq,
                        session.seq()
                    ),
                ));
            };
            let next = match &projected {
                Some(_) => None,
                None => Some(apply_measurement_event(&state.pending_measurement, &event)),
            };
            let current: &MeasurementState = match (&next, &projected) {
                (Some(next), _) => next,
                (None, Some(projected)) => projected,
                (None, None) => &state.pending_measurement,
            };
            if current.invalid_seq == Some(event.seq) {
                // 先按原来的 assistant 校验次序把表面计划跑一遍，再提交任何价格。
                if matches!(
                    &event.payload,
                    EventPayload::Core(CoreEvent::AssistantMessage(_))
                ) {
                    let _ = plan_surface_tokens(&state.surface, &event)?;
                }
                let _ = advance_measurement(current, &event)?;
            }
            fold_event(&mut state, &event)?;
            if let Some(next) = next {
                state.pending_measurement = next;
            }
            state.consumed_events = SessionLogOffset::new(seq.get() + 1);
        }
        let measurement = match &projected {
            Some(projected) => (**projected).clone(),
            None => state.pending_measurement.clone(),
        };
        if let Some(projected) = &projected {
            let header_matches =
                projected.header_seq == state.header.as_ref().map(|header| header.seq);
            let anchor_matches = projected.anchor.as_ref().is_none_or(|anchor| {
                anchor.header_seq == state.anchor_header.as_ref().map(|header| header.seq)
            });
            if !header_matches || !anchor_matches {
                return Ok((state, measurement, true));
            }
        }
        Ok((state, measurement, false))
    }
}
