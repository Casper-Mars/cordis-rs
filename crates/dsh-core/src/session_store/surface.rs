//! 增量表面折叠（附录 C.2 的 `SurfaceManager`，§5.5 / §7.4）。
//!
//! 与 T1 的纯函数 [`crate::session::fold_surface`] 同一套规则（等价判据：
//! `p101_b16_derived_cache_equivalence`），但分「计划 → 提交」两步：
//!
//! - `validate_next` / `prepare_batch` 只在隔离副本 / 只读状态上跑计划，失败不改已提交状态；
//! - 日志 push 之后再 `sync` / `commit_batch` 才把计划落地（append / replace / 投影 + 两代计数）；
//! - 每一次读（`nodes` / `surface_view` / `derive_event_message` …）前先查「缓存过它的投影定义还在不在」
//!   （卸载后拒读，码 `session.projection_removed`），并把日志里尚未折叠的事件补折进来。
//!
//! 增量折叠的投影窗口 = 「已提交日志 + 当前候选前缀（含本事件）」，与 T1 的 `fold_surface` 对同一条事件
//! 看到的窗口逐项一致（这是增量 == 从头重放的前提）。

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt;
use std::rc::Rc;

use serde_json::Value as JsonValue;

use crate::error::{DshError, ErrorCode};
use crate::session::event::{CoreEvent, EventPayload, SessionEvent, SurfaceOp};
use crate::session::surface::{
    derive_event_message as project_event_message, MessageUpdates, ProjectionContext,
    SessionMessageProjection,
};
use crate::session::types::{SessionLogOffset, SessionSeq};
use crate::session::validation::{
    assert_developer_header, assert_source_event_references, validate_event_local,
    validate_lossless_json,
};
use crate::session::vocabulary::{
    is_known_event_type, is_plugin_record_type, requires_message_projection,
};
use crate::session_store::projection::ProjectionRegistry;
use crate::values::Message;

/// 表面上的一个系统消息节点（`system_nodes`）：空内容的 system 节点也在节点表里、但不出消息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemSurfaceNode {
    /// 节点的事件 `seq`。
    pub seq: SessionSeq,
    /// 该节点的消息内容是否为空（空内容不出模型消息）。
    pub is_empty: bool,
}

/// 表面视图（§6.3 `Session::surface()`）：节点、系统节点、两代计数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceView {
    /// 当前表面节点（模型可见顺序）。
    pub nodes: Vec<SessionSeq>,
    /// 表面上的 `system/message` 节点（含空内容的）。
    pub system_nodes: Vec<SystemSurfaceNode>,
    /// 折叠里做过的位置替换次数（单调不减）。
    pub replace_generation: u64,
    /// 既有内容变更次数（替换 + 插件投影；派生缓存按它失效，单调不减）。
    pub content_generation: u64,
}

#[derive(Clone, Default)]
struct SurfaceState {
    nodes: Vec<SessionSeq>,
    replace_generation: u64,
    content_generation: u64,
    projected_messages: BTreeMap<SessionSeq, Rc<Message>>,
    used_projections: Vec<Rc<dyn SessionMessageProjection>>,
}

impl fmt::Debug for SurfaceState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SurfaceState")
            .field("nodes", &self.nodes)
            .field("replace_generation", &self.replace_generation)
            .field("content_generation", &self.content_generation)
            .field("projected_messages", &self.projected_messages.len())
            .field("used_projections", &self.used_projections.len())
            .finish()
    }
}

#[derive(Clone)]
enum Plan {
    Append {
        seq: SessionSeq,
    },
    Replace {
        seq: SessionSeq,
        start_idx: usize,
        end_idx: usize,
    },
    Project {
        projection: Rc<dyn SessionMessageProjection>,
        messages: BTreeMap<SessionSeq, Rc<Message>>,
    },
}

#[derive(Clone)]
struct PendingPlan {
    event_seq: SessionSeq,
    plan: Option<Plan>,
}

struct SurfaceInner {
    state: SurfaceState,
    last_processed: Option<SessionSeq>,
    pending: Option<PendingPlan>,
}

impl fmt::Debug for SurfaceInner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SurfaceInner")
            .field("state", &self.state)
            .field("last_processed", &self.last_processed)
            .finish()
    }
}

/// 一批候选事件通过隔离折叠后得到的提交句柄（`prepare_batch` 的产物）。
pub(crate) struct PreparedBatch {
    plans: Vec<Option<Plan>>,
    /// 批里最后一条事件的 `seq`；空批为 `None`（空批不改已提交状态）。
    last_seq: Option<SessionSeq>,
}

impl fmt::Debug for PreparedBatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedBatch")
            .field("plans", &self.plans.len())
            .field("last_seq", &self.last_seq)
            .finish()
    }
}

fn seq_list(seqs: &[SessionSeq]) -> String {
    let items: Vec<String> = seqs.iter().map(|seq| seq.get().to_string()).collect();
    format!("[{}]", items.join(", "))
}

fn rule_error(
    code: ErrorCode,
    type_name: &str,
    seq: SessionSeq,
    detail: impl AsRef<str>,
) -> DshError {
    DshError::new(
        code,
        format!(
            "event \"{type_name}\" at seq {}: {}",
            seq.get(),
            detail.as_ref()
        ),
    )
}

fn read_event<'a>(
    log: &'a [Rc<SessionEvent>],
    candidates: &'a [Rc<SessionEvent>],
    seq: SessionSeq,
) -> Option<&'a Rc<SessionEvent>> {
    let raw = usize::try_from(seq.get()).ok()?;
    if raw < log.len() {
        return log.get(raw).filter(|event| event.seq == seq);
    }
    candidates
        .get(raw.checked_sub(log.len())?)
        .filter(|event| event.seq == seq)
}

fn data_without_message_content(event: &SessionEvent) -> JsonValue {
    let mut data = event.data_json();
    if let Some(object) = data.as_object_mut() {
        if let Some(message) = object.get_mut("message").and_then(JsonValue::as_object_mut) {
            message.insert("content".into(), JsonValue::Null);
        }
    }
    data
}

fn assert_tool_result_rewrite(
    event: &SessionEvent,
    shadowed: &[SessionSeq],
    log: &[Rc<SessionEvent>],
    candidates: &[Rc<SessionEvent>],
) -> Result<(), DshError> {
    if event.type_name() != "tool/result" {
        return Ok(());
    }
    let seq = event.seq;
    if shadowed.len() != 1 {
        return Err(rule_error(
            ErrorCode::ToolResultRewrite,
            "tool/result",
            seq,
            format!(
                "tool/result surface replacement must rewrite exactly one current node (shadowed {} nodes: {})",
                shadowed.len(),
                seq_list(shadowed)
            ),
        ));
    }
    let target = shadowed[0];
    let Some(original) = read_event(log, candidates, target) else {
        return Err(rule_error(
            ErrorCode::ToolResultRewrite,
            "tool/result",
            seq,
            format!(
                "tool/result surface replacement must target a current tool/result (shadowed node seq {target} is not in the log)"
            ),
        ));
    };
    if original.type_name() != "tool/result" {
        return Err(rule_error(
            ErrorCode::ToolResultRewrite,
            "tool/result",
            seq,
            format!(
                "tool/result surface replacement must target a current tool/result (shadowed node seq {target} is \"{}\" at seq {})",
                original.type_name(),
                original.seq
            ),
        ));
    }
    if data_without_message_content(original) != data_without_message_content(event) {
        return Err(rule_error(
            ErrorCode::ToolResultRewrite,
            "tool/result",
            seq,
            format!(
                "tool/result surface replacement may change only content (shadowed node seq {target}, other payload fields differ)"
            ),
        ));
    }
    Ok(())
}

fn assert_system_head_rewrite(
    event: &SessionEvent,
    nodes: &[SessionSeq],
    start_idx: usize,
    shadowed: &[SessionSeq],
    log: &[Rc<SessionEvent>],
    candidates: &[Rc<SessionEvent>],
) -> Result<(), DshError> {
    if start_idx != 0 {
        return Ok(());
    }
    let Some(head_seq) = nodes.first().copied() else {
        return Ok(());
    };
    let head = read_event(log, candidates, head_seq);
    if head.map(|event| event.type_name()) != Some("system/message") {
        return Ok(());
    }
    if event.type_name() != "system/message" || shadowed.len() != 1 {
        return Err(DshError::new(
            ErrorCode::SurfaceHead,
            format!(
                "event \"{}\" at seq {}: surface replace: node 0 (seq {head_seq}) holds the system prompt and may be rewritten only by a system/message over exactly that node (replacement is \"{}\" over {} nodes {})",
                event.type_name(),
                event.seq.get(),
                event.type_name(),
                shadowed.len(),
                seq_list(shadowed)
            ),
        ));
    }
    Ok(())
}

/// 计划一条事件（不改状态）：校验条内规则 / developer header / 投影三态 / replace 三条守卫，算出折叠计划。
#[allow(clippy::too_many_arguments)]
fn plan_event(
    state: &SurfaceState,
    event: &Rc<SessionEvent>,
    expected_seq: SessionSeq,
    log: &[Rc<SessionEvent>],
    candidates: &[Rc<SessionEvent>],
    index: usize,
    projections: &ProjectionRegistry,
) -> Result<Option<Plan>, DshError> {
    let type_name = event.type_name();
    if event.seq != expected_seq {
        return Err(DshError::new(
            ErrorCode::SeqGap,
            format!(
                "event \"{type_name}\" at index {} has seq {} (expected {}); session log must be contiguous from 0",
                expected_seq.get(),
                event.seq.get(),
                expected_seq.get()
            ),
        ));
    }
    if !is_known_event_type(type_name) && !event.ignorable {
        let hint = if is_plugin_record_type(type_name) {
            "plugin records must carry \"ignorable\": true"
        } else {
            "missing \"ignorable\": a reader refuses unknown required events"
        };
        return Err(DshError::new(
            ErrorCode::UnknownEventType,
            format!(
                "event \"{type_name}\" at seq {}: unknown event type; {hint}",
                event.seq.get()
            ),
        ));
    }
    validate_lossless_json(&event.data_json(), type_name, event.seq.get())?;
    validate_event_local(event)?;
    if type_name == "developer/message" {
        let mut earlier: Vec<SessionEvent> = Vec::with_capacity(log.len() + index);
        earlier.extend(log.iter().map(|event| (**event).clone()));
        earlier.extend(candidates[..index].iter().map(|event| (**event).clone()));
        assert_developer_header(event, &earlier)?;
    }
    if let Some(projection) = projections.find(type_name) {
        let window: Vec<SessionEvent> = log
            .iter()
            .chain(candidates[..=index].iter())
            .map(|event| (**event).clone())
            .collect();
        let updates: MessageUpdates = {
            let context = ProjectionContext {
                nodes: &state.nodes,
                events: &window,
                base_seq: SessionLogOffset::new(0),
                messages: &state.projected_messages,
            };
            projection.project(event, &context)?
        };
        return Ok(Some(Plan::Project {
            projection,
            messages: updates.into_updates(),
        }));
    }
    if requires_message_projection(type_name) {
        return Err(rule_error(
            ErrorCode::ProjectionMissing,
            type_name,
            event.seq,
            "requires a message projection; load its owning plugin or supply its projection definition",
        ));
    }
    let Some(surface) = &event.surface else {
        return Ok(None);
    };
    match surface.op {
        SurfaceOp::Append => Ok(Some(Plan::Append { seq: event.seq })),
        SurfaceOp::Replace { start, end } => {
            let Some(start_idx) = state.nodes.iter().position(|node| *node == start) else {
                return Err(rule_error(
                    ErrorCode::SurfaceReplace,
                    type_name,
                    event.seq,
                    format!(
                        "surface replace: start seq {start} not found in surface (surface nodes {})",
                        seq_list(&state.nodes)
                    ),
                ));
            };
            let Some(end_idx) = state.nodes.iter().position(|node| *node == end) else {
                return Err(rule_error(
                    ErrorCode::SurfaceReplace,
                    type_name,
                    event.seq,
                    format!(
                        "surface replace: end seq {end} not found in surface (surface nodes {})",
                        seq_list(&state.nodes)
                    ),
                ));
            };
            if start_idx > end_idx {
                return Err(rule_error(
                    ErrorCode::SurfaceReplace,
                    type_name,
                    event.seq,
                    format!(
                        "surface replace: start seq {start} (index {start_idx}) is after end seq {end} (index {end_idx})"
                    ),
                ));
            }
            let shadowed: Vec<SessionSeq> = state.nodes[start_idx..=end_idx].to_vec();
            assert_source_event_references(event, &shadowed)?;
            assert_tool_result_rewrite(event, &shadowed, log, candidates)?;
            assert_system_head_rewrite(event, &state.nodes, start_idx, &shadowed, log, candidates)?;
            Ok(Some(Plan::Replace {
                seq: event.seq,
                start_idx,
                end_idx,
            }))
        }
    }
}

fn apply_plan(state: &mut SurfaceState, plan: Plan) {
    match plan {
        Plan::Append { seq } => state.nodes.push(seq),
        Plan::Replace {
            seq,
            start_idx,
            end_idx,
        } => {
            state.nodes.splice(start_idx..=end_idx, [seq]);
            state.replace_generation += 1;
            state.content_generation += 1;
        }
        Plan::Project {
            projection,
            messages,
        } => {
            for (seq, message) in messages {
                state.projected_messages.insert(seq, message);
            }
            if !state
                .used_projections
                .iter()
                .any(|used| Rc::ptr_eq(used, &projection))
            {
                state.used_projections.push(projection);
            }
            state.content_generation += 1;
        }
    }
}

/// 增量表面管理器（§5.5 / §7.4）。
pub(crate) struct SurfaceManager {
    inner: RefCell<SurfaceInner>,
    projections: Rc<ProjectionRegistry>,
}

impl fmt::Debug for SurfaceManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SurfaceManager")
            .field("inner", &self.inner.borrow())
            .finish()
    }
}

impl SurfaceManager {
    pub(crate) fn new(projections: Rc<ProjectionRegistry>) -> Self {
        Self {
            inner: RefCell::new(SurfaceInner {
                state: SurfaceState::default(),
                last_processed: None,
                pending: None,
            }),
            projections,
        }
    }

    /// 缓存过它、但它已经被卸载 / 换掉的投影定义 → 拒读（`session.projection_removed`）。
    fn assert_projections(&self) -> Result<(), DshError> {
        let required: Vec<Rc<dyn SessionMessageProjection>> = {
            let inner = self.inner.borrow();
            let mut required = inner.state.used_projections.clone();
            if let Some(PendingPlan {
                plan: Some(Plan::Project { projection, .. }),
                ..
            }) = &inner.pending
            {
                if !required.iter().any(|used| Rc::ptr_eq(used, projection)) {
                    required.push(projection.clone());
                }
            }
            required
        };
        for projection in required {
            if !self.projections.contains(&projection) {
                return Err(DshError::new(
                    ErrorCode::ProjectionRemoved,
                    format!(
                        "session message projection \"{}\" was removed or replaced; restore the session with its owning plugin",
                        projection.type_name()
                    ),
                ));
            }
        }
        Ok(())
    }

    /// 把日志里尚未折叠的事件补折进来（`pending` 里已校验的计划优先落地）。
    pub(crate) fn sync(&self, log: &[Rc<SessionEvent>]) -> Result<(), DshError> {
        loop {
            let next_raw = {
                let inner = self.inner.borrow();
                match inner.last_processed {
                    Some(seq) => seq.get() + 1,
                    None => 0,
                }
            };
            if usize::try_from(next_raw).map_or(true, |next| next >= log.len()) {
                return Ok(());
            }
            let event = log[next_raw as usize].clone();
            let pending = {
                let inner = self.inner.borrow();
                inner
                    .pending
                    .as_ref()
                    .filter(|pending| pending.event_seq.get() == next_raw)
                    .map(|pending| pending.plan.clone())
            };
            let plan = match pending {
                Some(plan) => plan,
                None => {
                    let prefix = &log[..next_raw as usize];
                    let single = std::slice::from_ref(&event);
                    let inner = self.inner.borrow();
                    plan_event(
                        &inner.state,
                        &event,
                        SessionSeq::new(next_raw),
                        prefix,
                        single,
                        0,
                        &self.projections,
                    )?
                }
            };
            let mut inner = self.inner.borrow_mut();
            if let Some(plan) = plan {
                apply_plan(&mut inner.state, plan);
            }
            inner.last_processed = Some(SessionSeq::new(next_raw));
            inner.pending = None;
        }
    }

    /// 校验下一条候选并记住它的计划（不改已提交状态）。
    pub(crate) fn validate_next(
        &self,
        log: &[Rc<SessionEvent>],
        event: &Rc<SessionEvent>,
    ) -> Result<(), DshError> {
        self.assert_projections()?;
        self.sync(log)?;
        let expected = SessionSeq::new(log.len() as u64);
        let plan = {
            let inner = self.inner.borrow();
            let single = std::slice::from_ref(event);
            plan_event(
                &inner.state,
                event,
                expected,
                log,
                single,
                0,
                &self.projections,
            )?
        };
        self.inner.borrow_mut().pending = Some(PendingPlan {
            event_seq: expected,
            plan,
        });
        Ok(())
    }

    /// 在隔离副本上校验一整批候选（失败则整批拒绝、已提交状态不变）。
    pub(crate) fn prepare_batch(
        &self,
        log: &[Rc<SessionEvent>],
        events: &[Rc<SessionEvent>],
    ) -> Result<PreparedBatch, DshError> {
        self.assert_projections()?;
        self.sync(log)?;
        let mut working = {
            let mut inner = self.inner.borrow_mut();
            inner.pending = None;
            inner.state.clone()
        };
        let start = log.len() as u64;
        let mut plans = Vec::with_capacity(events.len());
        for (index, event) in events.iter().enumerate() {
            let expected = SessionSeq::new(start + index as u64);
            let plan = plan_event(
                &working,
                event,
                expected,
                log,
                events,
                index,
                &self.projections,
            )?;
            if let Some(plan) = &plan {
                apply_plan(&mut working, plan.clone());
            }
            plans.push(plan);
        }
        // 空批不产生事件序号（不靠调用方提前挡下溢）。
        let last_seq = events
            .len()
            .checked_sub(1)
            .map(|offset| SessionSeq::new(start + offset as u64));
        Ok(PreparedBatch { plans, last_seq })
    }

    /// 把一批已校验的计划落地（日志已 push 之后调用）。
    pub(crate) fn commit_batch(&self, prepared: PreparedBatch) {
        let mut inner = self.inner.borrow_mut();
        for plan in prepared.plans.into_iter().flatten() {
            apply_plan(&mut inner.state, plan);
        }
        if let Some(last_seq) = prepared.last_seq {
            inner.last_processed = Some(last_seq);
        }
        inner.pending = None;
    }

    /// 当前表面节点（模型可见顺序）。
    pub(crate) fn nodes(&self, log: &[Rc<SessionEvent>]) -> Result<Vec<SessionSeq>, DshError> {
        self.assert_projections()?;
        self.sync(log)?;
        Ok(self.inner.borrow().state.nodes.clone())
    }

    /// `content_generation`（派生缓存按它失效）。
    pub(crate) fn content_generation(&self, log: &[Rc<SessionEvent>]) -> Result<u64, DshError> {
        self.assert_projections()?;
        self.sync(log)?;
        Ok(self.inner.borrow().state.content_generation)
    }

    /// 表面视图（§6.3）。
    pub(crate) fn surface_view(&self, log: &[Rc<SessionEvent>]) -> Result<SurfaceView, DshError> {
        self.assert_projections()?;
        self.sync(log)?;
        let inner = self.inner.borrow();
        let nodes = inner.state.nodes.clone();
        let mut system_nodes = Vec::new();
        for seq in &nodes {
            let index = usize::try_from(seq.get()).unwrap_or(usize::MAX);
            let event = log.get(index).filter(|event| event.seq == *seq);
            if let Some(event) = event {
                if let EventPayload::Core(CoreEvent::SystemMessage(payload)) = &event.payload {
                    system_nodes.push(SystemSurfaceNode {
                        seq: *seq,
                        is_empty: payload.message.content.is_empty(),
                    });
                }
            }
        }
        Ok(SurfaceView {
            nodes,
            system_nodes,
            replace_generation: inner.state.replace_generation,
            content_generation: inner.state.content_generation,
        })
    }

    /// 单事件派生（附录 C.1）：带上已提交的插件投影结果。
    pub(crate) fn derive_event_message(
        &self,
        log: &[Rc<SessionEvent>],
        event: &SessionEvent,
    ) -> Result<Option<Rc<Message>>, DshError> {
        self.assert_projections()?;
        self.sync(log)?;
        let inner = self.inner.borrow();
        Ok(project_event_message(
            event,
            inner.state.projected_messages.get(&event.seq),
        ))
    }
}
