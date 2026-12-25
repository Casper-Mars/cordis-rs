//! 工具历史折叠（附录 C.5 / `toolHistory` 状态定义，§5.7）。
//!
//! 逐字段照 TS 的 `ToolHistoryState`：定义池按 JSON 文本去重得到下标；每遇到 `request/header` 记一条
//! header 链（工具列表存池下标）；**声明序列基线**在「首个 header / `reason = series` / `startsSeries` /
//! 同名工具被重新声明成不同定义」四者之一发生时重置；`developer/message` 的 `tool-addition` /
//! `tool-removal` 块按 `headerSeq` 指向的 header 解析定义。
//!
//! 快照时若**活跃声明**（最新 header 的工具名）与**可用名单**（基线 + 更新记录重构出的名字）对不上，
//! 退回「只有活跃声明、没有更新记录」的形态（兼容没有写更新的旧日志）。

use std::collections::BTreeMap;
use std::rc::Rc;

use crate::error::{DshError, ErrorCode};
use crate::session::event::{CoreEvent, EventPayload, RequestHeaderReason};
use crate::session::{MessageId, SessionEvent, SessionHeader, SessionLogOffset, SessionSeq};
use crate::session_data::SessionStateDefinition;
use crate::values::{ContentBlock, ToolSchema};

/// `toolHistory` 状态键（`Session::tool_history()` 读它）。
pub const TOOL_HISTORY_STATE_KEY: &str = "toolHistory";

/// 一次工具新增记录（`developer/message`）：消息 id + 它解析出的定义。
#[derive(Debug, Clone, PartialEq)]
pub struct ToolHistoryUpdate {
    /// 写这条更新的 developer 消息 id。
    pub message_id: MessageId,
    /// 这条消息新增（或重新声明）的定义。
    pub additions: Vec<ToolSchema>,
}

/// 请求投影要的工具历史快照（§5.7）：本系列的基线声明 + 历史更新记录。
#[derive(Debug, Clone, PartialEq)]
pub struct ToolHistory {
    /// 当前系列的基线声明。
    pub tools: Vec<ToolSchema>,
    /// 系列内 `developer/message` 记录的新增（按日志顺序）。
    pub updates: Vec<ToolHistoryUpdate>,
}

/// header 链的一个节点：seq + 本次声明在池里的下标（新到旧链在新节点的 `prev` 上）。
#[derive(Debug, Clone)]
struct HeaderLink {
    seq: SessionSeq,
    tools: Vec<usize>,
    prev: Option<Rc<HeaderLink>>,
}

/// 一条已记录的 `developer/message` 更新（存池下标）。
#[derive(Debug, Clone)]
struct StoredUpdate {
    message_id: MessageId,
    additions: Vec<usize>,
}

/// `toolHistory` 的状态（不可变折叠结果；`apply` 写新副本，不碰旧状态）。
///
/// 状态值用 `Rc<ToolHistoryFold>` 共享：事件不改变它时 `apply` 原样返回同一个 `Rc`。
#[derive(Debug, Clone, Default)]
pub struct ToolHistoryFold {
    pool: Vec<ToolSchema>,
    headers: Option<Rc<HeaderLink>>,
    declared: BTreeMap<String, usize>,
    active: Vec<usize>,
    available: Vec<String>,
    baseline_seq: Option<SessionSeq>,
    history_tools: Vec<usize>,
    history_updates: Vec<StoredUpdate>,
}

/// `toolHistory` 状态的值类型（`Rc` 共享，未变化的事件原样返回）。
pub type ToolHistoryState = Rc<ToolHistoryFold>;

/// 定义去重的键（JSON 文本）。`ToolSchema` 只含字符串 / 数值 / bool / `JsonValue`，序列化不会失败；
/// 万一失败（上游改了类型）也不静默成 `""`（那会把不同定义判成同一个），而是 `session.log_corrupt`。
fn tool_text(tool: &ToolSchema) -> Result<String, DshError> {
    serde_json::to_string(tool).map_err(|err| {
        DshError::new(
            ErrorCode::LogCorrupt,
            format!("tool history state: tool definition cannot be serialized ({err})"),
        )
    })
}

fn header_at(head: &Option<Rc<HeaderLink>>, seq: SessionSeq) -> Option<Rc<HeaderLink>> {
    let mut cursor = head.clone();
    while let Some(node) = cursor {
        if node.seq == seq {
            return Some(node);
        }
        if node.seq < seq {
            return None;
        }
        cursor = node.prev.clone();
    }
    None
}

fn declarations_of(tools: &[ToolSchema], ids: &[usize]) -> BTreeMap<String, usize> {
    let mut declared = BTreeMap::new();
    for (tool, id) in tools.iter().zip(ids) {
        declared.insert(tool.name.clone(), *id);
    }
    declared
}

fn definition_at(pool: &[ToolSchema], id: usize) -> Result<&ToolSchema, DshError> {
    pool.get(id).ok_or_else(|| {
        DshError::new(
            ErrorCode::LogCorrupt,
            format!("tool history state: no definition at pool index {id}"),
        )
    })
}

fn lookup_tools(pool: &[ToolSchema], ids: &[usize]) -> Result<Vec<ToolSchema>, DshError> {
    ids.iter()
        .map(|id| definition_at(pool, *id).cloned())
        .collect()
}

/// `toolHistory` 状态定义（§5.7）：`init` 空折叠；`apply` 见 [`advance_tool_history`]。
pub fn tool_history_state_definition() -> SessionStateDefinition<ToolHistoryState> {
    SessionStateDefinition::new(
        TOOL_HISTORY_STATE_KEY,
        |_header: &SessionHeader, _inherited: SessionLogOffset| Rc::new(ToolHistoryFold::default()),
        |state: &ToolHistoryState, event: &SessionEvent| advance_tool_history(state, event),
    )
}

/// 推进 `toolHistory` 折叠一步（附录 C.5）：只读 `request/header` 与 `developer/message`，
/// 其它事件原样返回同一个 `Rc`。
///
/// # Errors
///
/// `session.developer_header`：`developer/message` 的 `tool-addition` 在它引用的 header 里找不到定义
/// （写入边界已由 `assert_developer_header` 拦过；这里是状态机自身的兜底）。
pub fn advance_tool_history(
    state: &ToolHistoryState,
    event: &SessionEvent,
) -> Result<ToolHistoryState, DshError> {
    match &event.payload {
        EventPayload::Core(CoreEvent::RequestHeader(payload)) => {
            let tools: Vec<ToolSchema> = payload.header.tools.clone().unwrap_or_default();
            let mut next = (**state).clone();
            let old_texts: Vec<String> = next
                .pool
                .iter()
                .map(tool_text)
                .collect::<Result<Vec<_>, DshError>>()?;
            let mut texts: Vec<String> = old_texts.clone();
            let mut ids = Vec::with_capacity(tools.len());
            let mut new_texts = Vec::with_capacity(tools.len());
            for tool in &tools {
                let text = tool_text(tool)?;
                let id = match texts.iter().position(|existing| *existing == text) {
                    Some(position) => position,
                    None => {
                        let position = texts.len();
                        next.pool.push(tool.clone());
                        texts.push(text.clone());
                        position
                    }
                };
                ids.push(id);
                new_texts.push(text);
            }
            next.headers = Some(Rc::new(HeaderLink {
                seq: event.seq,
                tools: ids.clone(),
                prev: next.headers.clone(),
            }));
            let redeclared = tools.iter().enumerate().any(|(position, tool)| {
                next.declared
                    .get(&tool.name)
                    .is_some_and(|before| old_texts.get(*before) != Some(&new_texts[position]))
            });
            let reset = next.baseline_seq.is_none()
                || payload.reason == RequestHeaderReason::Series
                || payload.starts_series == Some(true)
                || redeclared;
            if reset {
                next.baseline_seq = Some(event.seq);
                next.declared = declarations_of(&tools, &ids);
                next.history_tools = ids.clone();
                next.history_updates.clear();
                let mut available: Vec<String> = Vec::new();
                for tool in &tools {
                    if !available.contains(&tool.name) {
                        available.push(tool.name.clone());
                    }
                }
                next.available = available;
            }
            next.active = ids;
            Ok(Rc::new(next))
        }
        EventPayload::Core(CoreEvent::DeveloperMessage(payload)) => {
            let declared_by = payload
                .header_seq
                .and_then(|seq| header_at(&state.headers, seq));
            let mut additions = Vec::new();
            for block in &payload.message.content {
                let ContentBlock::ToolAddition(block) = block else {
                    continue;
                };
                let id = declared_by.as_ref().and_then(|header| {
                    header.tools.iter().copied().find(|id| {
                        definition_at(&state.pool, *id)
                            .is_ok_and(|tool| tool.name == block.tool_name)
                    })
                });
                let Some(id) = id else {
                    let header_text = payload
                        .header_seq
                        .map_or_else(|| "none".to_string(), |seq| seq.to_string());
                    return Err(DshError::new(
                        ErrorCode::DeveloperHeader,
                        format!(
                            "tool history: missing definition for \"{}\" (developer/message at seq {}, headerSeq {header_text})",
                            block.tool_name, event.seq
                        ),
                    ));
                };
                additions.push(id);
            }
            let mut next = (**state).clone();
            if !additions.is_empty() {
                for id in &additions {
                    let name = definition_at(&next.pool, *id)?.name.clone();
                    next.declared.insert(name, *id);
                }
            }
            for block in &payload.message.content {
                match block {
                    ContentBlock::ToolAddition(block) => {
                        if !next.available.contains(&block.tool_name) {
                            next.available.push(block.tool_name.clone());
                        }
                    }
                    ContentBlock::ToolRemoval(block) => {
                        next.available.retain(|name| *name != block.tool_name);
                    }
                    _ => {}
                }
            }
            next.history_updates.push(StoredUpdate {
                message_id: payload.message.id.clone(),
                additions,
            });
            Ok(Rc::new(next))
        }
        _ => Ok(Rc::clone(state)),
    }
}

/// 读 `toolHistory` 的投影快照（附录 C.5）：活跃声明名与可用名单对不上时退回「只有活跃声明、没有更新记录」。
///
/// # Errors
///
/// `session.log_corrupt`：池下标越界（状态机不变式被破坏，不该发生）。
pub fn snapshot_tool_history(state: &ToolHistoryFold) -> Result<ToolHistory, DshError> {
    let active_names: Vec<&str> = state
        .active
        .iter()
        .map(|id| definition_at(&state.pool, *id).map(|tool| tool.name.as_str()))
        .collect::<Result<_, _>>()?;
    let mismatch = active_names.len() != state.available.len()
        || active_names
            .iter()
            .any(|name| !state.available.iter().any(|available| available == name));
    if mismatch {
        return Ok(ToolHistory {
            tools: lookup_tools(&state.pool, &state.active)?,
            updates: Vec::new(),
        });
    }
    let tools = lookup_tools(&state.pool, &state.history_tools)?;
    let mut updates = Vec::with_capacity(state.history_updates.len());
    for update in &state.history_updates {
        updates.push(ToolHistoryUpdate {
            message_id: update.message_id.clone(),
            additions: lookup_tools(&state.pool, &update.additions)?,
        });
    }
    Ok(ToolHistory { tools, updates })
}
