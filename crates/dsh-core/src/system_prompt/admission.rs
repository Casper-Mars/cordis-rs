//! 系统准入的纯决策面（方案 §6.9 第一 / 二层 / §5.4；账本 P104-B4 / B5 / B6 / B20–B24）。
//!
//! - [`assert_distinct_sections`]：装配出来的段名非空且唯一；
//! - [`assemble_system_admission`]：把「已提交状态 + 本次渲染面」判成 ['SystemAdmission']（§6.9 第一层的
//!   判定表：`needs_rebuild` ⇒ rebuild；`complete` 变了 ⇒ replace；否则算 `updates`，空 ⇒ 空 append，
//!   `complete` ⇒ replace，其余 ⇒ delta）；第二层的三条消息构造（`delta_message` /
//!   `replace_system_prompt` / `rebuild_system_prompt`）都在这里；
//! - 文案单点定义：[`SECTION_RETIRED_DEFAULT`] / [`SECTION_REPLACED_DEFAULT`] 两条默认通知、
//!   [`supersession_notice`] 三条 supersession 文案、默认 retirement 常量（§5.6 末段）；
//! - [`SystemPromptSource`]：`system/message.source` 三个键（`sections` / `reset` / `complete`）的读写，
//!   **读侧宽容**（未知键忽略）、畸形记录 ⇒ `session.log_corrupt`；
//! - `Message` 由内容 + 来源派生 id（`system-{:016x}`，FNV-1a 64，D-P1-04-13 / E10）——纯值构造，不碰会话。
//!
//! 本文件是纯算法：值进值出，不收 `Context`、不碰内部可变状态、不查服务（`system_updates` 的第三层
//! 映射 —— 读表面 / 写 `SystemUpdate` —— 归 T5 的服务方法）。

use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::DshError;
use crate::system_prompt::fault::PromptFault;
use crate::system_prompt::values::{
    corrupt, CommittedSection, RenderedSection, SectionAdmissions, SectionState,
};
use crate::values::{ContentBlock, Message, MessageId, MessageRole, MessageSource, TextBlock};

/// `system/message.source.kind`（本模块的来源类；投影的 `systemSections` 只认它）。
pub const SYSTEM_PROMPT_SOURCE_KIND: &str = "system-prompt";

/// `source.sections` 的键名（camelCase / 小写，与 TS 逐字一致）。
pub const SECTIONS_KEY: &str = "sections";
/// `source.reset` 的键名（**只在 true 时写**）。
pub const RESET_KEY: &str = "reset";
/// `source.complete` 的键名（**只在 true 时写**）。
pub const COMPLETE_KEY: &str = "complete";

/// 默认 retirement / 文本变空时的默认 replacement 模板（`{name}` 是段名）。
pub const SECTION_RETIRED_DEFAULT: &str = "The earlier instructions from {name} no longer apply.";
/// 文本变非空时的默认 replacement 模板（`{name}` 是段名）。
pub const SECTION_REPLACED_DEFAULT: &str =
    "The following replaces the earlier instructions from {name}.";
/// supersession（1）：没有非空指令。
pub const SUPERSESSION_NONE: &str =
    "From this point onward, none of the earlier system-prompt sections apply.";
/// supersession（2）：`complete` 段。
pub const SUPERSESSION_COMPLETE: &str = "From this point onward, the following complete system prompt replaces all earlier system-prompt sections.";
/// supersession（3）：普通整份替换。
pub const SUPERSESSION_SECTIONS: &str = "From this point onward, the following system-prompt sections replace all earlier system-prompt sections.";

/// 默认 retirement 通知（`The earlier instructions from {name} no longer apply.`）。
pub fn section_retired_notice(name: &str) -> String {
    fill_name(SECTION_RETIRED_DEFAULT, name)
}

/// 默认 replacement 通知（文本变非空：`The following replaces the earlier instructions from {name}.`）。
pub fn section_replaced_notice(name: &str) -> String {
    fill_name(SECTION_REPLACED_DEFAULT, name)
}

/// 把默认文案模板里的 `{name}` 换成段名。
fn fill_name(template: &str, name: &str) -> String {
    template.replace("{name}", name)
}

/// 三条 supersession 文案之一（§6.9 第二层）：没有非空指令 ⇒ `none`；`complete` ⇒ `complete`；否则整份替换。
pub fn supersession_notice(complete: bool, has_instructions: bool) -> &'static str {
    if !has_instructions {
        SUPERSESSION_NONE
    } else if complete {
        SUPERSESSION_COMPLETE
    } else {
        SUPERSESSION_SECTIONS
    }
}

/// 把已提交状态带到本次渲染面的一次操作（上游 `SystemAdmission`）。
#[derive(Debug, Clone, PartialEq)]
pub enum SystemAdmission {
    /// 追加若干条系统消息（空数组 = 什么都不写；head 预留由调用方按表面空否决定）。
    Append {
        /// 要追加的消息（顺序即写序）。
        messages: Vec<Message>,
    },
    /// 整份重建：一条 head（清尾 + 写 head 的顺序由调用方做）。
    Rebuild {
        /// 新的 head。
        message: Message,
    },
}

/// 把一条消息的可写面凑成 `(content, sections)` 的两半（§6.9 第二层）。
#[derive(Debug, Default)]
struct MessageParts {
    content: Vec<ContentBlock>,
    sections: Vec<SectionState>,
}

/// 追加一个文本块（**trim** 过；下标即块在 `content` 里的位置）。
fn append_text(target: &mut MessageParts, text: &str) -> usize {
    let index = target.content.len();
    target.content.push(ContentBlock::Text(TextBlock {
        text: text.trim().to_string(),
        extra: JsonMap::new(),
    }));
    index
}

/// 追加一个生效段：**通知块在前**（若给且非空）、文本块在后（`contentIndex` 恒指向它，空文本也指）。
fn append_section(target: &mut MessageParts, section: &CommittedSection, notice: Option<&str>) {
    let notice_index = match notice {
        Some(notice) if !notice.is_empty() => vec![append_text(target, notice)],
        _ => Vec::new(),
    };
    let content_index = append_text(target, &section.text);
    target.sections.push(SectionState::Active {
        name: section.name.clone(),
        order: section.order,
        content_index,
        notice_index,
    });
}

/// 追加一条退役记录：只加通知块（`noticeIndex`），没有 `contentIndex`。
fn append_retirement(target: &mut MessageParts, section: &RenderedSection) {
    if let RenderedSection::Retired { name, notice, .. } = section {
        let index = append_text(target, notice);
        target.sections.push(SectionState::Retired {
            name: name.clone(),
            notice_index: vec![index],
        });
    }
}

/// 装配出来的贡献必须能归属到唯一一个有名字的来源：名字非空且不重复。
pub fn assert_distinct_sections(sections: &[RenderedSection]) -> Result<(), PromptFault> {
    let mut names: Vec<&str> = Vec::with_capacity(sections.len());
    for section in sections {
        let name = section.name();
        if name.is_empty() {
            return Err(PromptFault::EmptySectionName);
        }
        if names.contains(&name) {
            return Err(PromptFault::DuplicateSection {
                name: name.to_string(),
            });
        }
        names.push(name);
    }
    Ok(())
}

/// 已提交状态 ↔ 本次渲染面的判定（§6.9 第一层的判定表）。
///
/// 顺序照上游：`needs_rebuild` ⇒ rebuild；`complete` 变了 ⇒ replace；否则算 `updates`，为空 ⇒ 空 append，
/// `complete` ⇒ replace，其余 ⇒ delta。`eligible` = 去掉「`retired` 且这个名字不在已提交状态里」的段
/// （**没提交过的退役不写**）。`retry` 那一行在 `system_updates`（服务方法）里判，不在这里。
pub fn assemble_system_admission(
    state: &SectionAdmissions,
    sections: &[RenderedSection],
) -> SystemAdmission {
    let previous: Vec<&CommittedSection> = state.sections.iter().collect();
    let committed_of = |name: &str| -> Option<&CommittedSection> {
        previous
            .iter()
            .copied()
            .find(|section| section.name == name)
    };
    let eligible: Vec<&RenderedSection> = sections
        .iter()
        .filter(|section| {
            !matches!(section, RenderedSection::Retired { .. })
                || committed_of(section.name()).is_some()
        })
        .collect();
    let complete = sections.iter().any(RenderedSection::complete);
    if state.needs_rebuild {
        return SystemAdmission::Rebuild {
            message: rebuild_system_prompt(&previous, &eligible, complete),
        };
    }
    if complete != state.complete {
        return SystemAdmission::Append {
            messages: vec![replace_system_prompt(state, sections, &eligible)],
        };
    }
    let mut updates: Vec<&RenderedSection> = Vec::new();
    for section in &eligible {
        let committed = committed_of(section.name());
        match section {
            RenderedSection::Retired { .. } => updates.push(section),
            RenderedSection::Active { text, order, .. } => match committed {
                None => {
                    if complete || !text.is_empty() {
                        updates.push(section);
                    }
                }
                Some(committed) => {
                    if committed.text != *text || committed.order != *order {
                        updates.push(section);
                    }
                }
            },
        }
    }
    if updates.is_empty() {
        return SystemAdmission::Append {
            messages: Vec::new(),
        };
    }
    if complete {
        return SystemAdmission::Append {
            messages: vec![replace_system_prompt(state, sections, &updates)],
        };
    }
    let mut parts = MessageParts::default();
    for section in &updates {
        match section {
            RenderedSection::Retired { .. } => append_retirement(&mut parts, section),
            RenderedSection::Active {
                name,
                order,
                text,
                replacement,
                ..
            } => {
                let committed = committed_of(name);
                let committed_section = CommittedSection {
                    name: name.clone(),
                    order: *order,
                    text: text.clone(),
                };
                if committed.is_none() || committed.is_some_and(|entry| entry.text == *text) {
                    // 新段与只改 order 的更新都不带 replacement 通知。
                    append_section(&mut parts, &committed_section, None);
                    continue;
                }
                let notice = match replacement {
                    Some(notice) => notice.clone(),
                    None => {
                        if text.is_empty() {
                            section_retired_notice(name)
                        } else {
                            section_replaced_notice(name)
                        }
                    }
                };
                append_section(&mut parts, &committed_section, Some(&notice));
            }
        }
    }
    SystemAdmission::Append {
        messages: vec![system_prompt_message(
            parts.content,
            parts.sections,
            false,
            false,
        )],
    }
}

/// 整份替换（`reset: true`）：已提交里有段时**先**加一条未归属的 supersession 块（三条文案之一），
/// 再按 `contributions` 写各段（`complete` 或非空文本才加）。
fn replace_system_prompt(
    state: &SectionAdmissions,
    presentation: &[RenderedSection],
    contributions: &[&RenderedSection],
) -> Message {
    let mut parts = MessageParts::default();
    let complete = presentation.iter().any(RenderedSection::complete);
    if !state.sections.is_empty() {
        let has_instructions = presentation.iter().any(
            |section| matches!(section, RenderedSection::Active { text, .. } if !text.is_empty()),
        );
        append_text(&mut parts, supersession_notice(complete, has_instructions));
    }
    for section in contributions {
        match section {
            RenderedSection::Retired { .. } => append_retirement(&mut parts, section),
            RenderedSection::Active {
                name, order, text, ..
            } => {
                if complete || !text.is_empty() {
                    let committed = CommittedSection {
                        name: name.clone(),
                        order: *order,
                        text: text.clone(),
                    };
                    append_section(&mut parts, &committed, None);
                }
            }
        }
    }
    system_prompt_message(parts.content, parts.sections, true, complete)
}

/// 整份重建（`reset: true`）：**只**写有效指令（已提交里有的名字即使这次文本空也写），**不带任何通知**。
fn rebuild_system_prompt(
    previous: &[&CommittedSection],
    eligible: &[&RenderedSection],
    complete: bool,
) -> Message {
    let mut parts = MessageParts::default();
    for section in eligible {
        let RenderedSection::Active {
            name, order, text, ..
        } = section
        else {
            continue;
        };
        let committed = previous.iter().any(|entry| entry.name == *name);
        if complete || !text.is_empty() || committed {
            let section = CommittedSection {
                name: name.clone(),
                order: *order,
                text: text.clone(),
            };
            append_section(&mut parts, &section, None);
        }
    }
    system_prompt_message(parts.content, parts.sections, true, complete)
}

/// 一条 `system-prompt` 来源的 system 消息（纯值构造；`id` 由内容 + 来源派生）。
fn system_prompt_message(
    content: Vec<ContentBlock>,
    sections: Vec<SectionState>,
    reset: bool,
    complete: bool,
) -> Message {
    let source = SystemPromptSource {
        sections: Some(sections),
        reset,
        complete,
    };
    let fields = source.to_fields();
    let source = MessageSource::new(SYSTEM_PROMPT_SOURCE_KIND, fields)
        .expect("the system-prompt source kind is never empty");
    let id = MessageId::new(format!("system-{:016x}", fingerprint(&content, &source)))
        .expect("a derived system message id is never empty");
    Message {
        id,
        role: MessageRole::System,
        content,
        source,
        tool_call_id: None,
        is_error: None,
        extra: JsonMap::new(),
    }
}

/// 一条空内容的 `system-prompt` system 消息（空 head 预留与 rebuild 清尾用；方案 §6.9 第三层）。
///
/// `content: []`、`source = { kind: "system-prompt", sections: [] }`（`reset` / `complete` 都不写）；
/// `id` 与本模块其余消息同一条派生规则（内容 + 来源的 FNV-1a 64 ⇒ `system-{:016x}`，D-P1-04-13 / E10）。
pub fn empty_system_message() -> Message {
    system_prompt_message(Vec::new(), Vec::new(), false, false)
}

/// `system/message.source` 的三个键（方案 §5.4）：`sections` / `reset` / `complete`。
///
/// 写：`sections` 恒写数组（空 head 预留 / 重建 / reset 都写 `sections: []`）；`reset` / `complete` **只在
/// true 时写**。读：`sections` 缺失 ⇒ `None`（legacy：投影置 `needsRebuild`）；未知键忽略。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SystemPromptSource {
    /// `sections`：记录数组（`None` = 缺这个键的旧消息）。
    pub sections: Option<Vec<SectionState>>,
    /// `reset`（缺省 false）。
    pub reset: bool,
    /// `complete`（缺省 false）。
    pub complete: bool,
}

impl SystemPromptSource {
    /// 造一份来源（`sections` 给数组；写侧恒给 `Some`）。
    pub fn new(sections: Vec<SectionState>, reset: bool, complete: bool) -> Self {
        SystemPromptSource {
            sections: Some(sections),
            reset,
            complete,
        }
    }

    /// 落成 `MessageSource` 的字段对象。
    pub fn to_fields(&self) -> JsonMap<String, JsonValue> {
        let mut fields = JsonMap::new();
        if let Some(sections) = &self.sections {
            fields.insert(
                SECTIONS_KEY.into(),
                JsonValue::Array(sections.iter().map(SectionState::to_json).collect()),
            );
        }
        if self.reset {
            fields.insert(RESET_KEY.into(), JsonValue::Bool(true));
        }
        if self.complete {
            fields.insert(COMPLETE_KEY.into(), JsonValue::Bool(true));
        }
        fields
    }

    /// 从一条消息读来源：`Ok(None)` = `kind` 不是 `system-prompt`；畸形记录 ⇒ `LogCorrupt`。
    pub fn from_message(message: &Message) -> Result<Option<Self>, DshError> {
        if message.source.kind() != SYSTEM_PROMPT_SOURCE_KIND {
            return Ok(None);
        }
        let fields = message.source.fields();
        let sections = match fields.get(SECTIONS_KEY) {
            None => None,
            Some(value) => {
                let Some(items) = value.as_array() else {
                    return Err(corrupt("source \"sections\" must be an array"));
                };
                let mut records = Vec::with_capacity(items.len());
                for item in items {
                    records.push(SectionState::from_json(item)?);
                }
                Some(records)
            }
        };
        Ok(Some(SystemPromptSource {
            sections,
            reset: optional_bool(fields, RESET_KEY)?,
            complete: optional_bool(fields, COMPLETE_KEY)?,
        }))
    }
}

fn optional_bool(fields: &JsonMap<String, JsonValue>, key: &str) -> Result<bool, DshError> {
    match fields.get(key) {
        None => Ok(false),
        Some(JsonValue::Bool(value)) => Ok(*value),
        Some(_) => Err(corrupt(format!("source \"{key}\" must be a boolean"))),
    }
}

/// 内容 + 来源的 FNV-1a 64 指纹（与 `llm/assembler.rs` 的 `fingerprint` 同一口径：每块与来源各按
/// 「长度（u64 LE）+ UTF-8 字节」进哈希）。
fn fingerprint(content: &[ContentBlock], source: &MessageSource) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    let mut feed_segment = |segment: &str| {
        let bytes = segment.as_bytes();
        feed(&(bytes.len() as u64).to_le_bytes());
        feed(bytes);
    };
    for block in content {
        feed_segment(&block.to_json().to_string());
    }
    feed_segment(&source.to_json().to_string());
    hash
}
