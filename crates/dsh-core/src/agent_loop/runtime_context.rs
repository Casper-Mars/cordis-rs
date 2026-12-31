//! runtime-context 快照（**上游口径** `e018ed8:packages/core/agent-loop/src/runtime-context.ts`；
//! 方案 v1.3 §6.7 第 5 步链尾 / §8 的 I12 / D-P1-06-15 / 账本 P106-B27）。
//!
//! **与上游逐条对齐**（结构评审 major 1；方案 §6.7 第 9 步的「就地替换」按负责人「与上游对齐」的原则让位，
//! 回写方案记 **E-17**）：
//!
//! | 面 | 上游 `runtime-context.ts` | 本模块 |
//! |---|---|---|
//! | 标签 | `<system-reminder>…</system-reminder>` | [`RUNTIME_CONTEXT_TAG`] = `system-reminder` |
//! | 两段 intro | 首次 / 「It replaces earlier versions…」 | [`RUNTIME_CONTEXT_FIRST_INTRO`] / [`RUNTIME_CONTEXT_NEXT_INTRO`] |
//! | 清空文案 | 上游 `CLEARED`（逐字含标签） | [`RUNTIME_CONTEXT_CLEARED_MESSAGE`] |
//! | 转义 | `/(<\/system-reminder\s*>)/gi` 把 `</` 换成 `<\/` | [`escape_closing_tag`] |
//! | source 形状 | `{ kind: "runtime-context", form: "snapshot", sections }` | [`snapshot_message`]（`form` 是上游 `sectionsOf` 的判据） |
//! | 写入方式 | `project(sections)` → 一律 `user/message{surfaceOp:'append'}` | [`project`] → 驱动一律 append（**不再就地替换上一份**） |
//!
//! **`retained`（上游 `RuntimeContextProjection` 的读法）**：从日志**最新往前**扫第一条
//! `user/message{runtime-context}`：
//!
//! - 从没写过 ⇒ [`Retained::Never`]（上游 `undefined`）：此时若贡献为空 ⇒ **不写**；
//! - 写过的都不在表面上 ⇒ [`Retained::None`]（上游 `null`）：仍然会写（「清空」也算变化）；
//! - 在表面上 ⇒ [`Retained::Snapshot`]：贡献逐项相等 ⇒ **不写**（I12）；`form` 不是 `snapshot` 的旧消息
//!   按 `None` 读（上游注释：older messages may omit the structured snapshot contributions）。
//!
//! **段落拼装只有一处正文**：段间两个换行的规则在 `system_prompt::render::join_context_sections`；
//! 本模块调它、再摘掉它带的 `CONTEXT_SNAPSHOT_HEADER`（上游这条 `user/message` 只有 intro + 贡献正文，
//! 没有 P1-04 那段「Current runtime context…」的头）。
//!
//! **与上游的一处差（照实写）**：消息 `id` 用 `runtime-context-<n>`（上游 `createUserMessage` 自己发号）。

use std::cell::Cell;

use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::{DshError, ErrorCode};
use crate::session::{CoreEvent, EventPayload, SessionEvent, SessionSeq};
use crate::session_store::Session;
use crate::system_prompt::render::{
    join_context_sections, render_context_sections, ContextSnapshotSection, CONTEXT_SNAPSHOT_HEADER,
};
use crate::system_prompt::values::PromptAssembly;
use crate::values::{
    ContentBlock, Message, MessageId, MessageRole, MessageSource, TextBlock, UserMessage,
};

/// runtime-context 快照消息的来源 `kind`（上游 `SOURCE`）。
pub const RUNTIME_CONTEXT_SOURCE_KIND: &str = "runtime-context";
/// 来源的 `form`（上游 `sectionsOf` 的判据：只有 `snapshot` 才认 `sections`）。
pub const RUNTIME_CONTEXT_SOURCE_FORM: &str = "snapshot";
/// 快照正文的包裹标签（上游 `<system-reminder>…</system-reminder>`）。
pub const RUNTIME_CONTEXT_TAG: &str = "system-reminder";
/// 首份快照的 intro（上游逐字）。
pub const RUNTIME_CONTEXT_FIRST_INTRO: &str =
    "The following information describes your current session:";
/// 之后每份快照的 intro（上游逐字：「It replaces earlier versions…」）。
pub const RUNTIME_CONTEXT_NEXT_INTRO: &str = "The following information describes your current session. It replaces earlier versions of this context, including any retained in conversation summaries.";
/// 清空文案（上游 `CLEARED`，逐字含标签）。
pub const RUNTIME_CONTEXT_CLEARED_MESSAGE: &str =
    "<system-reminder>\nCurrent runtime context: none. Earlier runtime-context snapshots no longer apply.\n</system-reminder>";
/// `source.sections` 的字段名。
pub const RUNTIME_CONTEXT_SECTIONS_KEY: &str = "sections";
/// `source.form` 的字段名。
pub const RUNTIME_CONTEXT_FORM_KEY: &str = "form";

thread_local! {
    /// 快照消息的 id 序号（同一条会话里每次写入一个新 id；线程本地，与 `model_switch_notice` 同款）。
    static NEXT_SNAPSHOT_ID: Cell<u64> = const { Cell::new(1) };
}

/// 从一次装配渲染出快照分段（P1-04 的 `render_context_sections`）。
///
/// # Errors
///
/// `session.message_shape`：插值失败（`PromptFault` 的文案原样进消息）。
pub fn sections_of(assembly: &PromptAssembly) -> Result<Vec<ContextSnapshotSection>, DshError> {
    render_context_sections(assembly).map_err(|fault| {
        DshError::new(
            ErrorCode::MessageShape,
            format!("runtime context rendering failed: {fault}"),
        )
    })
}

/// 把贡献文本里的闭合标签转义掉（上游：大小写与尾空白变体都算，只把 `</` 变成 `<\/`，其余原样）。
#[must_use]
pub fn escape_closing_tag(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let lower = rest.to_ascii_lowercase();
        let Some(index) = lower.find("</system-reminder") else {
            out.push_str(rest);
            return out;
        };
        out.push_str(&rest[..index]);
        let boundary = index + "</system-reminder".len();
        let tail = &rest[boundary..];
        let trimmed = tail.trim_start();
        match trimmed.strip_prefix('>') {
            Some(after) => {
                let tag_end = rest.len() - after.len();
                out.push_str("<\\");
                out.push_str(&rest[index + 1..tag_end]);
                rest = after;
            }
            None => {
                out.push_str(&rest[index..boundary]);
                rest = &rest[boundary..];
            }
        }
    }
}

/// 贡献正文：段文本逐条转义后**用 P1-04 的拼装规则**连接（去掉它带的快照头）。
fn join_body(sections: &[ContextSnapshotSection]) -> String {
    let escaped: Vec<ContextSnapshotSection> = sections
        .iter()
        .map(|section| ContextSnapshotSection {
            name: section.name.clone(),
            text: escape_closing_tag(&section.text),
        })
        .collect();
    let joined = join_context_sections(&escaped);
    match joined.strip_prefix(CONTEXT_SNAPSHOT_HEADER) {
        Some(rest) => rest.trim_start_matches('\n').to_string(),
        None => joined,
    }
}

/// 分段 → 快照正文（上游 `project` 的文案）：`<system-reminder>\n{intro}\n\n{body}\n</system-reminder>`；
/// 没有贡献 ⇒ [`RUNTIME_CONTEXT_CLEARED_MESSAGE`]（逐字，含标签）。
#[must_use]
pub fn snapshot_text(sections: &[ContextSnapshotSection], first: bool) -> String {
    if sections.is_empty() {
        return RUNTIME_CONTEXT_CLEARED_MESSAGE.to_string();
    }
    let intro = if first {
        RUNTIME_CONTEXT_FIRST_INTRO
    } else {
        RUNTIME_CONTEXT_NEXT_INTRO
    };
    format!(
        "<{RUNTIME_CONTEXT_TAG}>\n{intro}\n\n{}\n</{RUNTIME_CONTEXT_TAG}>",
        join_body(sections)
    )
}

/// 一条快照消息的 `source.sections`（`[{ "name": …, "text": … }]`，按贡献序、**原样**不转义）。
#[must_use]
pub fn sections_json(sections: &[ContextSnapshotSection]) -> JsonValue {
    JsonValue::Array(
        sections
            .iter()
            .map(|section| {
                let mut object = JsonMap::new();
                object.insert("name".to_string(), JsonValue::String(section.name.clone()));
                object.insert("text".to_string(), JsonValue::String(section.text.clone()));
                JsonValue::Object(object)
            })
            .collect(),
    )
}

/// 分段 → 那条 `user/message`（上游 `createUserMessage`）：`role = user`、内容是一个文本块、
/// `source = { kind: "runtime-context", form: "snapshot", sections: [...] }`。
///
/// # Errors
///
/// `session.message_shape`：来源 `kind` 为空（此路不可达）。
pub fn snapshot_message(
    sections: &[ContextSnapshotSection],
    first: bool,
) -> Result<UserMessage, DshError> {
    let mut fields = JsonMap::new();
    fields.insert(
        RUNTIME_CONTEXT_FORM_KEY.to_string(),
        JsonValue::String(RUNTIME_CONTEXT_SOURCE_FORM.to_string()),
    );
    fields.insert(
        RUNTIME_CONTEXT_SECTIONS_KEY.to_string(),
        sections_json(sections),
    );
    let source = MessageSource::new(RUNTIME_CONTEXT_SOURCE_KIND, fields)?;
    let id = NEXT_SNAPSHOT_ID.with(|next| {
        let id = next.get();
        next.set(id + 1);
        format!("{RUNTIME_CONTEXT_SOURCE_KIND}-{id}")
    });
    Ok(Message {
        id: MessageId::new(id)?,
        role: MessageRole::User,
        content: vec![ContentBlock::Text(TextBlock {
            text: snapshot_text(sections, first),
            extra: Default::default(),
        })],
        source,
        tool_call_id: None,
        is_error: None,
        extra: Default::default(),
    })
}

/// 一条消息是不是 runtime-context 快照（按 `source.kind` 判）。
#[must_use]
pub fn is_snapshot(message: &Message) -> bool {
    message.source.kind() == RUNTIME_CONTEXT_SOURCE_KIND
}

/// 落盘严格读回一条快照消息的贡献（对应上游 `sectionsOf`，但**不静默**把坏形状当空）。
///
/// 三种结果：`Ok(None)` = 不是快照 / `form` 不是 `snapshot`（旧消息，上游也读成 `undefined`）；
/// `Ok(Some(sections))` = 读到了；`Err` = `form: "snapshot"` 但 `sections` 形状非法
/// （`session.message_shape`，**不**降级成「清空」）。
///
/// # Errors
///
/// `session.message_shape`：`sections` 不是 `[{name, text}]` 数组。
pub fn sections_of_message(
    message: &Message,
) -> Result<Option<Vec<ContextSnapshotSection>>, DshError> {
    if !is_snapshot(message) {
        return Ok(None);
    }
    let form = message
        .source
        .get(RUNTIME_CONTEXT_FORM_KEY)
        .and_then(JsonValue::as_str);
    if form != Some(RUNTIME_CONTEXT_SOURCE_FORM) {
        return Ok(None);
    }
    let Some(raw) = message.source.get(RUNTIME_CONTEXT_SECTIONS_KEY) else {
        return Err(DshError::new(
            ErrorCode::MessageShape,
            "runtime-context snapshot is missing its \"sections\" contributions",
        ));
    };
    let Some(entries) = raw.as_array() else {
        return Err(DshError::new(
            ErrorCode::MessageShape,
            format!("runtime-context snapshot \"sections\" must be an array, got {raw}"),
        ));
    };
    let mut sections = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let name = entry.get("name").and_then(JsonValue::as_str);
        let text = entry.get("text").and_then(JsonValue::as_str);
        match (name, text) {
            (Some(name), Some(text)) => sections.push(ContextSnapshotSection {
                name: name.to_string(),
                text: text.to_string(),
            }),
            _ => {
                return Err(DshError::new(
                    ErrorCode::MessageShape,
                    format!(
                        "runtime-context snapshot \"sections\"[{index}] must be an object with string \"name\" and \"text\", got {entry}"
                    ),
                ))
            }
        }
    }
    Ok(Some(sections))
}

/// 一条已落日志的事件如果是快照 `user/message`：`Ok(Some(sections))` = 有贡献；
/// `Ok(None)` = 不是快照 / 旧消息没有 `form`；`Err` = 形状非法。
///
/// # Errors
///
/// 见 [`sections_of_message`]。
pub fn sections_of_event(
    event: &SessionEvent,
) -> Result<Option<Vec<ContextSnapshotSection>>, DshError> {
    let EventPayload::Core(CoreEvent::UserMessage(message)) = &event.payload else {
        return Ok(None);
    };
    sections_of_message(message)
}

/// `retained` 的三态（上游 `RuntimeContextProjection.retained`：`undefined` / `null` / 一份）。
#[derive(Debug, Clone, PartialEq)]
pub enum Retained {
    /// 从没写过快照（上游 `undefined`）。
    Never,
    /// 写过，但没一份留在表面上（上游 `null`）。
    None,
    /// 表面上留着的那一份：它的 seq 与贡献（`None` = 旧消息没有 `form: "snapshot"`）。
    Snapshot {
        /// 那条 `user/message` 的 seq。
        seq: SessionSeq,
        /// 它记录的贡献（旧消息 ⇒ `None`）。
        sections: Option<Vec<ContextSnapshotSection>>,
    },
}

/// 读 `retained`：从日志**最新往前**扫，与上游构造函数的扫描同形。
///
/// # Errors
///
/// 快照消息的 `sections` 形状非法（[`sections_of_message`] 的错），或读表面失败。
pub fn retained(session: &Session) -> Result<Retained, DshError> {
    let surface: Vec<SessionSeq> = session.surface()?.nodes;
    let events = session.own_events();
    let mut seen_owned = false;
    for event in events.iter().rev() {
        let EventPayload::Core(CoreEvent::UserMessage(message)) = &event.payload else {
            continue;
        };
        if !is_snapshot(message) {
            continue;
        }
        seen_owned = true;
        if surface.contains(&event.seq) {
            return Ok(Retained::Snapshot {
                seq: event.seq,
                sections: sections_of_message(message)?,
            });
        }
    }
    Ok(if seen_owned {
        Retained::None
    } else {
        Retained::Never
    })
}

/// 上游 `RuntimeContextProjection.project`：给当前贡献，回一条**待写**的快照消息（`None` = 不用写）。
///
/// 判据照上游：`retained === undefined && sections.length === 0` ⇒ 不写；`previous` 与当前贡献深度相等
/// ⇒ 不写（I12）；否则写（空贡献写 [`RUNTIME_CONTEXT_CLEARED_MESSAGE`]，intro 用「首次」还是
/// 「It replaces earlier versions…」由 `retained === undefined` 定）。
///
/// # Errors
///
/// 读 `retained` 或构造消息失败（形状非法 / 来源 `kind` 为空）。
pub fn project(
    session: &Session,
    sections: &[ContextSnapshotSection],
) -> Result<Option<UserMessage>, DshError> {
    let retained = retained(session)?;
    let previous = match &retained {
        Retained::Snapshot {
            sections: Some(previous),
            ..
        } => Some(previous.clone()),
        _ => None,
    };
    let first = matches!(retained, Retained::Never);
    if first && sections.is_empty() {
        return Ok(None);
    }
    if let Some(previous) = &previous {
        if !sections_changed(previous, sections) {
            return Ok(None);
        }
    }
    Ok(Some(snapshot_message(sections, first)?))
}

/// 两份贡献是否**实质变化**（段名 + 文本逐项比较；顺序敏感；上游 `deepEqualJson` 的投影）。
#[must_use]
pub fn sections_changed(
    previous: &[ContextSnapshotSection],
    next: &[ContextSnapshotSection],
) -> bool {
    if previous.len() != next.len() {
        return true;
    }
    previous
        .iter()
        .zip(next)
        .any(|(left, right)| left.name != right.name || left.text != right.text)
}
