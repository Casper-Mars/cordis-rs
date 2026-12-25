//! 表面折叠（附录 C.2）、单事件派生（附录 C.1）与消息投影缝（§6.6）——全是纯函数，没有状态。
//!
//! - [`fold_surface`]：把一份日志折成表面节点、替换历史、投影结果与两代计数；每条事件先跑条内校验
//!   （等价 append / 载入边界），再跑依赖更早事件的规则（developer 的 `headerSeq`）、投影三态
//!   （注册了 → 调；需要投影但没有 → `session.projection_missing`）与 replace 的三条守卫
//!   （源引用覆盖 / 节点 0 保护 / `tool/result` 只改 content）；
//! - [`derive_event_message`]：单事件 → 模型消息（5 个表面类型的规则 + 投影覆盖 + 空内容不出消息）；
//! - [`SessionMessageProjection`]：消息投影缝（§6.6）；本单元**零个内置定义**（D-P1-01-06），只留规则与缝。

use std::collections::BTreeMap;
use std::rc::Rc;

use serde_json::Value as JsonValue;

use crate::error::{DshError, ErrorCode};
use crate::session::event::{CoreEvent, EventPayload, SessionEvent};
use crate::session::types::{SessionLogOffset, SessionSeq};
use crate::session::validation::{
    assert_developer_header, assert_source_event_references, validate_event_local,
};
use crate::session::vocabulary::requires_message_projection;
use crate::values::Message;

/// 一个投影定义返回的「既有节点的新消息」（键 = 节点的原始事件 seq）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MessageUpdates {
    updates: BTreeMap<SessionSeq, Rc<Message>>,
}

impl MessageUpdates {
    /// 空更新集。
    pub fn new() -> Self {
        Self::default()
    }

    /// 写入一条既有节点的新消息。
    pub fn insert(&mut self, seq: SessionSeq, message: Rc<Message>) {
        self.updates.insert(seq, message);
    }

    /// 只读视图。
    pub fn updates(&self) -> &BTreeMap<SessionSeq, Rc<Message>> {
        &self.updates
    }

    /// 取出更新集。
    pub fn into_updates(self) -> BTreeMap<SessionSeq, Rc<Message>> {
        self.updates
    }
}

/// 投影的只读上下文（§6.6）：当前表面节点、日志窗口、窗口首个事件的绝对 seq、已投影的消息。
#[derive(Debug)]
pub struct ProjectionContext<'a> {
    /// 当前表面节点（模型可见顺序）。
    pub nodes: &'a [SessionSeq],
    /// 日志窗口（不含候选事件之后的事件）。
    pub events: &'a [SessionEvent],
    /// 窗口首个事件的绝对 seq。
    pub base_seq: SessionLogOffset,
    /// 已投影的消息（键 = 节点的原始事件 seq）。
    pub messages: &'a BTreeMap<SessionSeq, Rc<Message>>,
}

impl ProjectionContext<'_> {
    /// 按绝对 seq 读窗口里的事件。
    pub fn event_at(&self, seq: SessionSeq) -> Option<&SessionEvent> {
        let offset = seq.get().checked_sub(self.base_seq.get())?;
        let index = usize::try_from(offset).ok()?;
        self.events.get(index).filter(|event| event.seq == seq)
    }
}

/// 消息投影缝（§6.6）：一个事件类型的纯解释器，只改**既有节点**的派生消息，不改节点成员。
///
/// 本单元**没有**内置定义；批次 2 的 `image/offload` 等按这个 trait 注册（注册面在
/// `session-store` 模块，P1-02 / 批次 2）。
pub trait SessionMessageProjection {
    /// 它解释的事件类型名（与事件的 `type` 比较）。
    fn type_name(&self) -> &str;

    /// 校验并算出「既有节点的新消息」（不改节点成员、不改输入）。
    ///
    /// # Errors
    ///
    /// 决策不能应用到这份历史时回 `DshError`（`session.projection_*` 或定义自己的码）。
    fn project(
        &self,
        event: &SessionEvent,
        ctx: &ProjectionContext<'_>,
    ) -> Result<MessageUpdates, DshError>;
}

/// 一次 replace 操作（§5.5）：它遮蔽了表面上的哪些节点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceFoldReplacement {
    /// 做替换的事件 seq。
    pub seq: SessionSeq,
    /// 声明的被遮蔽区段起点（含）。
    pub start: SessionSeq,
    /// 声明的被遮蔽区段终点（含）。
    pub end: SessionSeq,
    /// 折叠当场算出的实际被遮蔽节点（表面顺序；不信任声明值）。
    pub shadowed_seqs: Vec<SessionSeq>,
}

/// 一份日志的折叠结果（附录 C.2）。
#[derive(Debug, Clone, PartialEq)]
pub struct SurfaceFold {
    /// 当前表面节点（模型可见顺序）。
    pub nodes: Vec<SessionSeq>,
    /// replace 操作历史（事件顺序）。
    pub replacements: Vec<SurfaceFoldReplacement>,
    /// 投影结果（键 = 节点的原始事件 seq）。
    pub projected_messages: BTreeMap<SessionSeq, Rc<Message>>,
    /// 折叠里做过的位置替换次数（单调）。
    pub replace_generation: u64,
    /// 既有内容变更次数：替换 + 插件投影（单调；派生缓存按它失效）。
    pub content_generation: u64,
}

fn fold_error(code: ErrorCode, type_name: &str, seq: u64, detail: impl AsRef<str>) -> DshError {
    DshError::new(
        code,
        format!("event \"{type_name}\" at seq {seq}: {}", detail.as_ref()),
    )
}

fn seq_list(seqs: &[SessionSeq]) -> String {
    let items: Vec<String> = seqs.iter().map(|seq| seq.get().to_string()).collect();
    format!("[{}]", items.join(", "))
}

/// 事件载荷里 `message.content` 置空后的 JSON（`tool/result` 替换只许改 content 的比较用）。
fn data_without_message_content(event: &SessionEvent) -> JsonValue {
    let mut data = event.data_json();
    if let Some(object) = data.as_object_mut() {
        if let Some(message) = object.get_mut("message").and_then(JsonValue::as_object_mut) {
            message.insert("content".into(), JsonValue::Null);
        }
    }
    data
}

/// `tool/result` 替换只许改 `content`（§5.5 / §6.7 `session.tool_result_rewrite`）：
/// 被遮蔽节点必须恰好一个且是 `tool/result`，除 `content` 外的载荷逐字段相等。
fn assert_tool_result_rewrite(
    event: &SessionEvent,
    shadowed: &[SessionSeq],
    log: &[SessionEvent],
) -> Result<(), DshError> {
    if event.type_name() != "tool/result" {
        return Ok(());
    }
    let seq = event.seq.get();
    if shadowed.len() != 1 {
        return Err(fold_error(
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
    let target_seq = shadowed[0];
    let original = usize::try_from(target_seq.get())
        .ok()
        .and_then(|index| log.get(index));
    let Some(original) = original else {
        return Err(fold_error(
            ErrorCode::ToolResultRewrite,
            "tool/result",
            seq,
            format!("tool/result surface replacement must target a current tool/result (shadowed node seq {target_seq} is not in the log)"),
        ));
    };
    if original.type_name() != "tool/result" {
        return Err(fold_error(
            ErrorCode::ToolResultRewrite,
            "tool/result",
            seq,
            format!(
                "tool/result surface replacement must target a current tool/result (shadowed node seq {target_seq} is \"{}\" at seq {})",
                original.type_name(),
                original.seq
            ),
        ));
    }
    if data_without_message_content(original) != data_without_message_content(event) {
        return Err(fold_error(
            ErrorCode::ToolResultRewrite,
            "tool/result",
            seq,
            format!(
                "tool/result surface replacement may change only content (shadowed node seq {target_seq}, other payload fields differ)"
            ),
        ));
    }
    Ok(())
}

/// 节点 0 的系统消息保护（§5.5 / §6.7 `session.surface_head`）：覆盖节点 0 且它是 `system/message` 时，
/// 替换者必须也是 `system/message`、且只覆盖这一个节点。
fn assert_system_head_rewrite(
    event: &SessionEvent,
    nodes: &[SessionSeq],
    start_idx: usize,
    shadowed: &[SessionSeq],
    log: &[SessionEvent],
) -> Result<(), DshError> {
    if start_idx != 0 {
        return Ok(());
    }
    let Some(head_seq) = nodes.first().copied() else {
        return Ok(());
    };
    let head = usize::try_from(head_seq.get())
        .ok()
        .and_then(|index| log.get(index));
    if head.map(SessionEvent::type_name) != Some("system/message") {
        return Ok(());
    }
    if event.type_name() != "system/message" || shadowed.len() != 1 {
        return Err(fold_error(
            ErrorCode::SurfaceHead,
            event.type_name(),
            event.seq.get(),
            format!(
                "surface replace: node 0 (seq {head_seq}) holds the system prompt and may be rewritten only by a system/message over exactly that node (replacement is \"{}\" over {} nodes {})",
                event.type_name(),
                shadowed.len(),
                seq_list(shadowed)
            ),
        ));
    }
    Ok(())
}

/// 把一份事件日志折成表面（附录 C.2）。
///
/// 事件必须 `seq` 连续（从 0 起），每条事件都过条内校验；replace 的范围与三条守卫当场算；
/// 投影定义由调用方给（本单元零个内置定义）。
///
/// # Errors
///
/// `session.seq_gap`（`seq` 不等于下标）、`session.surface_replace` / `session.surface_head` /
/// `session.tool_result_rewrite`（replace 的守卫）、`session.projection_missing`（需要投影的事件类型
/// 没有注册定义），以及每条事件的条内校验错误。
pub fn fold_surface(
    events: &[SessionEvent],
    projections: &[Rc<dyn SessionMessageProjection>],
) -> Result<SurfaceFold, DshError> {
    let mut nodes: Vec<SessionSeq> = Vec::new();
    let mut replacements: Vec<SurfaceFoldReplacement> = Vec::new();
    let mut projected_messages: BTreeMap<SessionSeq, Rc<Message>> = BTreeMap::new();
    let mut replace_generation: u64 = 0;
    let mut content_generation: u64 = 0;

    for (index, event) in events.iter().enumerate() {
        let expected_raw = index as u64;
        if event.seq.get() != expected_raw {
            return Err(DshError::new(
                ErrorCode::SeqGap,
                format!(
                    "event \"{}\" at index {index} has seq {} (expected {index}); session log must be contiguous from 0",
                    event.type_name(),
                    event.seq.get()
                ),
            ));
        }
        validate_event_local(event)?;
        assert_developer_header(event, &events[..index])?;
        if let Some(projection) = projections
            .iter()
            .find(|projection| projection.type_name() == event.type_name())
        {
            let updates = {
                let context = ProjectionContext {
                    nodes: &nodes,
                    events: &events[..=index],
                    base_seq: SessionLogOffset::new(0),
                    messages: &projected_messages,
                };
                projection.project(event, &context)?
            };
            for (seq, message) in updates.into_updates() {
                projected_messages.insert(seq, message);
            }
            content_generation += 1;
            continue;
        }
        if requires_message_projection(event.type_name()) {
            return Err(fold_error(
                ErrorCode::ProjectionMissing,
                event.type_name(),
                event.seq.get(),
                "requires a message projection; load its owning plugin or supply its projection definition",
            ));
        }
        let Some(surface) = &event.surface else {
            continue;
        };
        match surface.op {
            crate::session::event::SurfaceOp::Append => nodes.push(event.seq),
            crate::session::event::SurfaceOp::Replace { start, end } => {
                let stage = |detail: String| {
                    fold_error(
                        ErrorCode::SurfaceReplace,
                        event.type_name(),
                        event.seq.get(),
                        detail,
                    )
                };
                let Some(start_idx) = nodes.iter().position(|node| *node == start) else {
                    return Err(stage(format!(
                        "surface replace: start seq {start} not found in surface (surface nodes {})",
                        seq_list(&nodes)
                    )));
                };
                let Some(end_idx) = nodes.iter().position(|node| *node == end) else {
                    return Err(stage(format!(
                        "surface replace: end seq {end} not found in surface (surface nodes {})",
                        seq_list(&nodes)
                    )));
                };
                if start_idx > end_idx {
                    return Err(stage(format!(
                        "surface replace: start seq {start} (index {start_idx}) is after end seq {end} (index {end_idx})"
                    )));
                }
                let shadowed: Vec<SessionSeq> = nodes[start_idx..=end_idx].to_vec();
                assert_source_event_references(event, &shadowed)?;
                assert_tool_result_rewrite(event, &shadowed, &events[..index])?;
                assert_system_head_rewrite(event, &nodes, start_idx, &shadowed, &events[..index])?;
                nodes.splice(start_idx..=end_idx, [event.seq]);
                replace_generation += 1;
                content_generation += 1;
                replacements.push(SurfaceFoldReplacement {
                    seq: event.seq,
                    start,
                    end,
                    shadowed_seqs: shadowed,
                });
            }
        }
    }

    Ok(SurfaceFold {
        nodes,
        replacements,
        projected_messages,
        replace_generation,
        content_generation,
    })
}

fn non_empty_message(message: &Message) -> Option<Rc<Message>> {
    if message.content.is_empty() {
        None
    } else {
        Some(Rc::new(message.clone()))
    }
}

/// 单事件派生（附录 C.1）：有投影结果就直接返回它；否则按类型：
/// `user/message` → 载荷本身就是消息；`system/message` / `developer/message` / `assistant/message` →
/// 内容为空无消息、否则 `data.message`；`tool/result` → `data.message`；其余（attempt / turn / step /
/// request / 仅日志 / 未知 ignorable）→ 无消息。
pub fn derive_event_message(
    event: &SessionEvent,
    projected: Option<&Rc<Message>>,
) -> Option<Rc<Message>> {
    if let Some(message) = projected {
        return Some(Rc::clone(message));
    }
    match &event.payload {
        EventPayload::Core(CoreEvent::UserMessage(message)) => Some(Rc::new(message.clone())),
        EventPayload::Core(CoreEvent::SystemMessage(payload)) => {
            non_empty_message(&payload.message)
        }
        EventPayload::Core(CoreEvent::DeveloperMessage(payload)) => {
            non_empty_message(&payload.message)
        }
        EventPayload::Core(CoreEvent::AssistantMessage(payload)) => {
            non_empty_message(&payload.message)
        }
        EventPayload::Core(CoreEvent::ToolResult(payload)) => {
            Some(Rc::new(payload.message.clone()))
        }
        _ => None,
    }
}

/// 按表面节点顺序派生消息（附录 C.1：`derive_messages()` = 对每个节点调 [`derive_event_message`]，
/// 丢掉「无消息」）。节点指向的事件必须在这份日志里。
///
/// # Errors
///
/// `session.log_corrupt`：表面节点 seq 指向日志里不存在的事件（拿到错的 `fold` 与 `events` 配对时）。
pub fn derive_messages(
    events: &[SessionEvent],
    fold: &SurfaceFold,
) -> Result<Vec<Rc<Message>>, DshError> {
    let mut messages = Vec::new();
    for seq in &fold.nodes {
        let event = usize::try_from(seq.get())
            .ok()
            .and_then(|index| events.get(index))
            .filter(|event| event.seq == *seq)
            .ok_or_else(|| {
                DshError::new(
                    ErrorCode::LogCorrupt,
                    format!(
                        "surface node seq {seq} does not resolve to an event in the log (log length {})",
                        events.len()
                    ),
                )
            })?;
        if let Some(message) = derive_event_message(event, fold.projected_messages.get(seq)) {
            messages.push(message);
        }
    }
    Ok(messages)
}
