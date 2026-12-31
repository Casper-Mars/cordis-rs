//! runtime-context 快照（方案 v1.3 §6.7 第 5 步链尾 + §7.2 + §8 的 I12、D-P1-06-15、账本 P106-B27）。
//!
//! **它是什么**：一次装配（P1-04 的 `systemPrompt.assemble`）的 runtime context 贡献渲染成**一条
//! `user/message`** —— 模型可见的那份快照（`source.kind = "runtime-context"`）。它与系统提示里的
//! 段是两件事：段进 `system/message`，runtime context 进 `user/message`（链尾默认的那条）。
//!
//! | 函数 | 作用 |
//! |---|---|
//! | [`sections_of`] | 从装配成品渲染出快照分段（`render_context_sections` 的薄封装，`PromptFault` → `DshError`） |
//! | [`snapshot_text`] | 分段 → 快照正文（闭合标签包起来；空 ⇒ 清空文案） |
//! | [`snapshot_message`] | 分段 → 那条 `user/message`（`source.sections` 记贡献） |
//! | [`previous_snapshot`] | 从日志里找**最后一条** runtime-context 节点（写入判据与就地替换用） |
//! | [`sections_changed`] | I12 的判据：按 `source.sections` 的 **names + 文本**比较（不比整条文案） |
//!
//! **I12（没有实际变化就不写）**：比对的是**贡献**（`source.sections` 的段名与文本），不是渲染出来的
//! 整条消息；所以「同样的 context 重渲染一次」不会重复写。
//!
//! **D-P1-06-15（闭合标签转义）**：context 文本里出现闭合标签（大小写 / 尾空白变体）时，写进快照前
//! 先转义成 `&lt;/runtime-context>`，使快照的标签边界不被贡献文本打断。这只是排版约定、不是安全边界。
//!
//! **与上游的差（照实写，不静默）**：上游 `agent-loop/src/runtime-context.ts`（93 行）不在本仓库里
//! （`e018ed8` 未 vendored），本模块的三段文案（标签包裹 / 快照头 / 清空文案）按 P1-04 已有的
//! `render::CONTEXT_SNAPSHOT_HEADER` + `join_context_sections` 拼出来，`source.sections` 的记录形状
//! 是 `[{name, text}]`（本模块自己读写，判据只比这两个字段）。账本 P106-B27 的判法正是「文本前缀 +
//! 写入计数」，不受文案细节影响；真样本比对留 P1-14。

use std::cell::Cell;

use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::{DshError, ErrorCode};
use crate::session::{CoreEvent, EventPayload, SessionEvent, SessionSeq};
use crate::session_store::Session;
use crate::system_prompt::render::{render_context_sections, ContextSnapshotSection};
use crate::system_prompt::values::PromptAssembly;
use crate::values::{
    ContentBlock, Message, MessageId, MessageRole, MessageSource, TextBlock, UserMessage,
};

/// runtime-context 快照消息的来源 `kind`（`source.kind`）。
pub const RUNTIME_CONTEXT_SOURCE_KIND: &str = "runtime-context";
/// 快照正文的包裹标签（`<runtime-context>…</runtime-context>`）。
pub const RUNTIME_CONTEXT_TAG: &str = "runtime-context";
/// 清空文案：上一份快照有贡献、这一份没有贡献时写它（「清空」也是一次变化，I12 只免掉无变化）。
pub const RUNTIME_CONTEXT_CLEARED_TEXT: &str =
    "No runtime context is active. This snapshot supersedes earlier runtime-context snapshots.";
/// `source.sections` 的字段名（`[{ "name": …, "text": … }]`）。
pub const RUNTIME_CONTEXT_SECTIONS_KEY: &str = "sections";

thread_local! {
    /// 快照消息的 id 序号（同一条会话里每次写入一个新 id；线程本地，与 `model_switch_notice` 同款）。
    static NEXT_SNAPSHOT_ID: Cell<u64> = const { Cell::new(1) };
}

/// 从一次装配渲染出快照分段（`render_context_sections` 的薄封装）。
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

/// 把贡献文本里的闭合标签转义掉（D-P1-06-15）：大小写与尾空白变体都算。
///
/// 例：`</runtime-context>` / `</Runtime-Context >` 都变成 `&lt;/runtime-context>`。
#[must_use]
pub fn escape_closing_tag(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let lower = rest.to_ascii_lowercase();
        let Some(index) = lower.find("</runtime-context") else {
            out.push_str(rest);
            return out;
        };
        out.push_str(&rest[..index]);
        let tail = &rest[index + "</runtime-context".len()..];
        let trimmed = tail.trim_start();
        match trimmed.strip_prefix('>') {
            Some(after) => {
                out.push_str("&lt;/runtime-context>");
                rest = after;
            }
            None => {
                let boundary = index + "</runtime-context".len();
                out.push_str(&rest[index..boundary]);
                rest = &rest[boundary..];
            }
        }
    }
}

/// 分段 → 快照正文：`<runtime-context>` + 快照头 + 两个换行 + 转义后的贡献（段间两个换行）+ 闭合标签。
///
/// 没有贡献 ⇒ 清空文案（[`RUNTIME_CONTEXT_CLEARED_TEXT`]，同样用标签包起来）—— 调用方按
/// [`sections_changed`] 决定要不要写它。
#[must_use]
pub fn snapshot_text(sections: &[ContextSnapshotSection]) -> String {
    let body = sections
        .iter()
        .map(|section| escape_closing_tag(&section.text))
        .collect::<Vec<_>>()
        .join("\n\n");
    let inner = if body.is_empty() {
        RUNTIME_CONTEXT_CLEARED_TEXT.to_string()
    } else {
        format!(
            "{}\n\n{body}",
            crate::system_prompt::render::CONTEXT_SNAPSHOT_HEADER
        )
    };
    format!("<{RUNTIME_CONTEXT_TAG}>\n{inner}\n</{RUNTIME_CONTEXT_TAG}>")
}

/// 一条快照消息的 `source.sections`（`[{ "name": …, "text": … }]`，按贡献序）。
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

/// 分段 → 那条 `user/message`：`role = user`、内容是一个文本块（[`snapshot_text`]）、
/// `source = { kind: "runtime-context", sections: [...] }`、`id = "runtime-context-<n>"`。
///
/// # Errors
///
/// `session.message_shape`：来源 `kind` 为空（此路不可达）。
pub fn snapshot_message(sections: &[ContextSnapshotSection]) -> Result<UserMessage, DshError> {
    let mut fields = JsonMap::new();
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
            text: snapshot_text(sections),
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

/// 从一条快照消息读回它的贡献（不是快照 / 没有 `sections` ⇒ `None`）。
#[must_use]
pub fn sections_of_message(message: &Message) -> Option<Vec<ContextSnapshotSection>> {
    if !is_snapshot(message) {
        return None;
    }
    let raw = message.source.get(RUNTIME_CONTEXT_SECTIONS_KEY)?;
    let entries = raw.as_array()?;
    let mut sections = Vec::with_capacity(entries.len());
    for entry in entries {
        let name = entry.get("name").and_then(JsonValue::as_str)?;
        let text = entry.get("text").and_then(JsonValue::as_str)?;
        sections.push(ContextSnapshotSection {
            name: name.to_string(),
            text: text.to_string(),
        });
    }
    Some(sections)
}

/// 一条已落日志的事件如果是快照 `user/message`，回它的贡献（非快照 / 非 user/message ⇒ `None`）。
#[must_use]
pub fn sections_of_event(event: &SessionEvent) -> Option<Vec<ContextSnapshotSection>> {
    let EventPayload::Core(CoreEvent::UserMessage(message)) = &event.payload else {
        return None;
    };
    sections_of_message(message)
}

/// 会话里**最后一条** runtime-context 节点（表面节点序里最后命中那条）：`(node seq, 它的贡献)`。
///
/// 写入路径据此决定 append 还是就地替换（§6.7 第 9 步）；读取失败 ⇒ `None`（当作没有上一份）。
#[must_use]
pub fn previous_snapshot(session: &Session) -> Option<(SessionSeq, Vec<ContextSnapshotSection>)> {
    let surface = session.surface().ok()?;
    let mut found = None;
    for seq in surface.nodes {
        let Some(event) = session.event_at(seq) else {
            continue;
        };
        if let Some(sections) = sections_of_event(&event) {
            found = Some((seq, sections));
        }
    }
    found
}

/// I12 的判据：两份贡献是否**实质变化**（段名 + 文本逐项比较；顺序敏感）。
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
