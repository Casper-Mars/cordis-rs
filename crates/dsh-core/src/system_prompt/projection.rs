//! `systemSections` 投影的 fold（方案 §4.4 ⑩ / §5.5 / 附录 A P104-B25；账本 §10 例外 E11）。
//!
//! 两条事件决定投影状态：
//!
//! - `compaction/summary`（opaque 载荷，只认事件类型名）⇒ `needs_rebuild` 置位（已 true 就不变）；
//! - `system/message` ⇒ 取 `message.source` 的三个键（§5.4）：
//!   - 没有 `sections` 字段（早期版本 / 迁移 / 导入写的整份提示或占位）⇒ `{sections: [], complete: false,
//!     needs_rebuild: true}`；
//!   - `!reset && sections 为空` ⇒ **原样返回**（空 head 的预留消息就落这一支）；
//!   - 否则按 `reset` 决定是否清空、按记录合并（`retired` 删名、`active` 用 `contentIndex` 取文本块）、
//!     `complete = source.complete == true`、`needs_rebuild = if reset { false } else { 原值 }`；
//! - 其余事件 ⇒ 原样返回。
//!
//! 畸形记录（`sections` 不是数组 / 下标越界 / 该位置不是文本块）⇒ `session.log_corrupt`（P1-01 既有码，
//! 不新增）。压缩的**产生**不在本单元（批次 2）；本 fold 只认事件类型名。
//!
//! 本文件只读事件与消息（纯 fold）：不 `use` 服务，不收 `Context`、不碰内部可变状态。

use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::{DshError, ErrorCode};
use crate::session::{CoreEvent, EventPayload, SessionEvent, SessionHeader, SessionLogOffset};
use crate::session_projection::ProjectionDefinition;
use crate::system_prompt::admission::{COMPLETE_KEY, RESET_KEY, SECTIONS_KEY};
use crate::system_prompt::values::{CommittedSection, SectionAdmissions, SectionState};
use crate::values::{ContentBlock, Message};

/// 投影键：`systemSections`（方案 §5.5）。
pub const SYSTEM_SECTIONS_KEY: &str = "systemSections";

/// 投影的持久化形态版本（`with_state_version(4)`，方案 §5.5）。
pub const SYSTEM_SECTIONS_STATE_VERSION: u64 = 4;

/// 触发「待重建」的压缩摘要事件名（`session/vocabulary.rs` 既有名字；只认类型名）。
pub const COMPACTION_SUMMARY_EVENT: &str = "compaction/summary";

/// `system/message` 事件名（本模块按 `event.type_name()` 判，词表里不加常量，D-P1-04-17）。
pub const SYSTEM_MESSAGE_EVENT: &str = "system/message";

/// 折叠一条事件（纯函数；方案 §4.4 ⑩）。
///
/// # Errors
///
/// `session.log_corrupt`（`systemSections: …`）：`sections` 不是数组 / 记录畸形 / `contentIndex`
/// 越界 / 该位置不是文本块 / `reset` `complete` 不是布尔。
pub fn apply(
    state: &SectionAdmissions,
    event: &SessionEvent,
) -> Result<SectionAdmissions, DshError> {
    if event.type_name() == COMPACTION_SUMMARY_EVENT {
        return Ok(if state.needs_rebuild {
            state.clone()
        } else {
            SectionAdmissions {
                needs_rebuild: true,
                ..state.clone()
            }
        });
    }
    if event.type_name() != SYSTEM_MESSAGE_EVENT {
        return Ok(state.clone());
    }
    let message = match &event.payload {
        EventPayload::Core(CoreEvent::SystemMessage(payload)) => &payload.message,
        _ => return Ok(state.clone()),
    };
    let fields = message.source.fields();
    let Some(sections_value) = fields.get(SECTIONS_KEY) else {
        // 早期的整份提示 / 占位：没有 `sections` ⇒ 整份重建。
        return Ok(SectionAdmissions {
            sections: Vec::new(),
            complete: false,
            needs_rebuild: true,
        });
    };
    let Some(items) = sections_value.as_array() else {
        return Err(corrupt("source \"sections\" must be an array"));
    };
    let mut records = Vec::with_capacity(items.len());
    for item in items {
        records.push(SectionState::from_json(item)?);
    }
    let reset = optional_bool(fields, RESET_KEY)?;
    let complete = optional_bool(fields, COMPLETE_KEY)?;
    if !reset && records.is_empty() {
        // 空 head 的预留消息：不动状态。
        return Ok(state.clone());
    }
    let mut sections: Vec<CommittedSection> = if reset {
        Vec::new()
    } else {
        state.sections.clone()
    };
    for record in &records {
        match record {
            SectionState::Retired { name, .. } => sections.retain(|section| section.name != *name),
            SectionState::Active {
                name,
                order,
                content_index,
                ..
            } => {
                let text = text_at(message, *content_index)?;
                let committed = CommittedSection {
                    name: name.clone(),
                    order: *order,
                    text,
                };
                match sections.iter_mut().find(|section| section.name == *name) {
                    Some(slot) => *slot = committed,
                    None => sections.push(committed),
                }
            }
        }
    }
    Ok(SectionAdmissions {
        sections,
        complete,
        // 只有结束重建的那条 reset 才清掉「待重建」。
        needs_rebuild: if reset { false } else { state.needs_rebuild },
    })
}

/// `systemSections` 的投影定义：键 + `stateVersion: 4` + 空状态 + 本文件的 fold（方案 §5.5）。
pub fn section_admissions_definition() -> ProjectionDefinition<SectionAdmissions> {
    ProjectionDefinition::new(
        SYSTEM_SECTIONS_KEY,
        |_header: &SessionHeader, _inherited: SessionLogOffset| SectionAdmissions::default(),
        |state: &SectionAdmissions, event: &SessionEvent| apply(state, event),
    )
    .with_state_version(SYSTEM_SECTIONS_STATE_VERSION)
}

/// 取 `contentIndex` 指向的文本块（越界 / 不是文本块 ⇒ `session.log_corrupt`）。
fn text_at(message: &Message, index: usize) -> Result<String, DshError> {
    match message.content.get(index) {
        Some(ContentBlock::Text(block)) => Ok(block.text.clone()),
        Some(_) => Err(corrupt(format!(
            "content index {index} is not a text block"
        ))),
        None => Err(corrupt(format!("content index {index} is out of range"))),
    }
}

/// `source.reset` / `source.complete`：缺失 = false；非布尔 ⇒ `session.log_corrupt`。
fn optional_bool(fields: &JsonMap<String, JsonValue>, key: &str) -> Result<bool, DshError> {
    match fields.get(key) {
        None => Ok(false),
        Some(JsonValue::Bool(value)) => Ok(*value),
        Some(_) => Err(corrupt(format!("source \"{key}\" must be a boolean"))),
    }
}

/// 畸形记录（`session.log_corrupt`，P1-01 既有码，不新增）。
fn corrupt(message: impl std::fmt::Display) -> DshError {
    DshError::new(ErrorCode::LogCorrupt, format!("systemSections: {message}"))
}
