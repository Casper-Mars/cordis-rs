//! 错误面 `PromptFault`（方案 §4.4 ⑦ / §5.6；账本 §10 例外 E11）。
//!
//! - **模块内枚举 + `#[non_exhaustive]`**，不进 `session.*` 码表（P1-03 的 `LlmError` / P1-05 的
//!   `ToolFault` 先例）；投影读失败用 [`PromptFault::Session`] 保留原码；
//! - **文案是上游逐字**（只把异常类型名换掉，消息体不动）：每条一个 `pub` 文案函数，
//!   [`fmt::Display`] 直接调它——用例断言函数与常量，不手抄字符串；
//! - 归属标签用 [`PromptOwner`] / [`PromptKind`]（`context.rs` 的值标签，插值四类报错用）。
//!
//! 本文件是值层：不 `use` 服务 / 注册表面 / `Context`；唯一外部依赖是 [`DshError`] 与值标签。

use std::fmt;

use crate::error::DshError;
use crate::system_prompt::context::{PromptKind, PromptOwner};
use crate::system_prompt::order::compare_names;

/// 变量名正则的文案形（上游 `String(VARIABLE_NAME)`）。
pub const VARIABLE_NAME_PATTERN: &str = "/^[a-z][a-z0-9_]*$/";

/// 空段名（[crate::system_prompt::admission::assert_distinct_sections]）。
pub const EMPTY_SECTION_NAME_MESSAGE: &str = "assembled prompt section name must be nonempty";

/// 把变量名包成插值引用形：`model` → `{{model}}`。
pub fn variable_reference(name: &str) -> String {
    format!("{{{{{name}}}}}")
}

/// 把名字列成 `"a", "b"`（上游 `JSON.stringify(name)` 的逗号列表形）。
fn quoted_list(names: &[String]) -> String {
    names
        .iter()
        .map(|name| format!("\"{name}\""))
        .collect::<Vec<_>>()
        .join(", ")
}

/// `prompt {kind} "{name}" order must be a finite number`。
pub fn non_finite_order_message(kind: PromptKind, name: &str) -> String {
    format!("prompt {kind} \"{name}\" order must be a finite number")
}

/// `retirement for prompt section "{name}" requires nonempty literal text`。
pub fn empty_retirement_message(name: &str) -> String {
    format!("retirement for prompt section \"{name}\" requires nonempty literal text")
}

/// `invalid prompt variable name "{name}" (must match /^[a-z][a-z0-9_]*$/)`。
pub fn invalid_variable_name_message(name: &str) -> String {
    format!("invalid prompt variable name \"{name}\" (must match {VARIABLE_NAME_PATTERN})")
}

/// 重名 context：全局层带「per-agent override」提示，作用域层说 `in this scope`。
pub fn duplicate_context_message(name: &str, scoped: bool) -> String {
    if scoped {
        format!("prompt context \"{name}\" is already registered in this scope")
    } else {
        format!(
            "prompt context \"{name}\" is already registered (for a per-agent override, register through that agent's `agent.ctx` instead)"
        )
    }
}

/// 重名 variable：与 [`duplicate_context_message`] 同句式，词改 `prompt variable`。
pub fn duplicate_variable_message(name: &str, scoped: bool) -> String {
    if scoped {
        format!("prompt variable \"{name}\" is already registered in this scope")
    } else {
        format!(
            "prompt variable \"{name}\" is already registered (for a per-agent value, register through that agent's `agent.ctx` instead)"
        )
    }
}

/// `multiple complete prompt sections are active: "a", "b"`。
pub fn multiple_complete_message(names: &[String]) -> String {
    format!(
        "multiple complete prompt sections are active: {}",
        quoted_list(names)
    )
}

/// `tool provider returned reserved tool name "{name}" (reserved for toolOrder's rest entry)`。
pub fn reserved_tool_name_message(name: &str) -> String {
    format!(
        "tool provider returned reserved tool name \"{name}\" (reserved for toolOrder's rest entry)"
    )
}

/// `toolOrder lists "{name}" more than once`。
pub fn tool_order_duplicate_message(name: &str) -> String {
    format!("toolOrder lists \"{name}\" more than once")
}

/// `toolOrder must contain the "{rest}" rest entry (where unlisted tools are inserted)`。
pub fn tool_order_missing_rest_message(rest: &str) -> String {
    format!("toolOrder must contain the \"{rest}\" rest entry (where unlisted tools are inserted)")
}

/// `toolOrder lists unregistered tool{s} "a", "b"; known tools: {a, b}`（`known` 空则 `(none)`）。
///
/// `known` 按 **UTF-16 码元序**排序后输出（上游 `[...knownNames].sort()` 的 JS 默认序）。
pub fn tool_order_unknown_message(names: &[String], known: &[String]) -> String {
    let plural = if names.len() > 1 { "s" } else { "" };
    let mut sorted_known: Vec<String> = known.to_vec();
    sorted_known.sort_by(|a, b| compare_names(a, b));
    let known_text = if sorted_known.is_empty() {
        "(none)".to_string()
    } else {
        sorted_known.join(", ")
    };
    format!(
        "toolOrder lists unregistered tool{plural} {}; known tools: {known_text}",
        quoted_list(names)
    )
}

/// `duplicate assembled prompt section "{name}"`。
pub fn duplicate_section_message(name: &str) -> String {
    format!("duplicate assembled prompt section \"{name}\"")
}

/// `malformed prompt variable reference at "{at}…" in {kind} "{name}" (references are complete simple {{name}} groups)`。
pub fn malformed_variable_group_message(owner: &PromptOwner, at: &str) -> String {
    format!(
        "malformed prompt variable reference at \"{at}…\" in {} \"{}\" (references are complete simple {} groups)",
        owner.kind(),
        owner.name(),
        variable_reference("name")
    )
}

/// `malformed prompt variable reference "{{name}}" in {kind} "{owner}" (variable names match /^[a-z][a-z0-9_]*$/)`。
pub fn invalid_variable_reference_message(owner: &PromptOwner, name: &str) -> String {
    format!(
        "malformed prompt variable reference \"{}\" in {} \"{}\" (variable names match {VARIABLE_NAME_PATTERN})",
        variable_reference(name),
        owner.kind(),
        owner.name()
    )
}

/// `unknown prompt variable "{{name}}" in {kind} "{owner}"; registered variables: {a, b}`（空则 `(none)`）。
///
/// `registered` 按**插入序**（首次注册序，D-P1-04-16）原样输出。
pub fn unknown_variable_message(owner: &PromptOwner, name: &str, registered: &[String]) -> String {
    let registered_text = if registered.is_empty() {
        "(none)".to_string()
    } else {
        registered.join(", ")
    };
    format!(
        "unknown prompt variable \"{}\" in {} \"{}\"; registered variables: {registered_text}",
        variable_reference(name),
        owner.kind(),
        owner.name()
    )
}

/// `prompt variable "{{name}}" has no value for this assembly ({kind} "{owner}")`。
pub fn variable_without_value_message(owner: &PromptOwner, name: &str) -> String {
    format!(
        "prompt variable \"{}\" has no value for this assembly ({} \"{}\")",
        variable_reference(name),
        owner.kind(),
        owner.name()
    )
}

/// `guidance for tool "{tool}" names unknown prompt section order "{name}"`。
pub fn unknown_section_order_message(tool: &str, name: &str) -> String {
    format!("guidance for tool \"{tool}\" names unknown prompt section order \"{name}\"")
}

/// 装配期的失败面（方案 §5.6 的 19 个变体；`#[non_exhaustive]`，不进 `session.*` 码表）。
///
/// `Display` 逐条调上面的文案函数（上游逐字）；`std::error::Error` 已实现，
/// [`PromptFault::Session`] 把内层 [`DshError`] 的码表原样带着走。
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum PromptFault {
    /// 段的 / context 的 `order` 不是有限数（`section()` / `context()` 注册时）。
    NonFiniteOrder {
        /// 种类（`section` / `context`）。
        kind: PromptKind,
        /// 贡献的名字。
        name: String,
    },
    /// `retirement` 给了但 trim 后为空（`section()` 注册时）。
    EmptyRetirement {
        /// 段名。
        name: String,
    },
    /// 变量名不合 `/^[a-z][a-z0-9_]*$/`（`variable()` 注册时）。
    InvalidVariableName {
        /// 变量名。
        name: String,
    },
    /// 同层重名 context（`context()` 注册时）。
    DuplicateContext {
        /// context 名。
        name: String,
        /// 是否来自作用域层（`true` = `in this scope` 那句）。
        scoped: bool,
    },
    /// 同层重名 variable（`variable()` 注册时）。
    DuplicateVariable {
        /// 变量名。
        name: String,
        /// 是否来自作用域层。
        scoped: bool,
    },
    /// 多个 `complete` 段同时生效（装配第 7 步）。
    MultipleComplete {
        /// 生效的 `complete` 段名（按排序后的顺序）。
        names: Vec<String>,
    },
    /// 工具 provider 返回了保留名 `<unlisted-tools>`（装配收集工具时）。
    ReservedToolName {
        /// 工具名（恒为 `<unlisted-tools>`）。
        name: String,
    },
    /// `toolOrder` 里同一个名字出现多次（`validate_tool_order`）。
    ToolOrderDuplicate {
        /// 重复的名字。
        name: String,
    },
    /// `toolOrder` 缺 rest 项（`validate_tool_order`）。
    ToolOrderMissingRest {
        /// rest 项的名字（`<unlisted-tools>`）。
        rest: String,
    },
    /// `toolOrder` 列了未注册的工具名（`order_tools`）。
    ToolOrderUnknown {
        /// 未注册的名字（`toolOrder` 的列序）。
        names: Vec<String>,
        /// 已知工具名（消息里按码元名序排序输出）。
        known: Vec<String>,
    },
    /// 装配出来的段名为空（`assert_distinct_sections`）。
    EmptySectionName,
    /// 装配出来的段名重复（`assert_distinct_sections`）。
    DuplicateSection {
        /// 重复的段名。
        name: String,
    },
    /// `{{` 之后还有 `}}`，但这一段不成组（`interpolate`）。
    MalformedVariableGroup {
        /// 归属（种类 + 名字）。
        owner: PromptOwner,
        /// 出错位置起的 16 个 UTF-16 码元（上游 `text.slice(open, open + 16)`）。
        at: String,
    },
    /// 成组但变量名不合正则（含 `{{}}` / `{{ model }}`，`interpolate`）。
    InvalidVariableReference {
        /// 归属。
        owner: PromptOwner,
        /// 引用里的名字（原样，不 trim）。
        name: String,
    },
    /// 引用了没注册的变量（`interpolate`）。
    UnknownVariable {
        /// 归属。
        owner: PromptOwner,
        /// 变量名。
        name: String,
        /// 已注册变量名（插入序）。
        registered: Vec<String>,
    },
    /// 变量注册了但本次没有值（`None`）（`interpolate`）。
    VariableWithoutValue {
        /// 归属。
        owner: PromptOwner,
        /// 变量名。
        name: String,
    },
    /// `guidance` 的 `order` 名字不在段名表里（Rust 新增：上游靠类型防死）。
    UnknownSectionOrder {
        /// 工具名。
        tool: String,
        /// `guidance.order` 里的名字。
        name: String,
    },
    /// 内部不变式（`next` 被调两次、卸载期注册等）。
    Invariant {
        /// 判定的消息。
        message: String,
    },
    /// 内层 `DshError`（投影读失败 / 表面读取失败），**保留原码**。
    Session(DshError),
}

impl PromptFault {
    /// 构造 `NonFiniteOrder`（消息 = [`non_finite_order_message`]）。
    pub fn non_finite_order(kind: PromptKind, name: &str) -> Self {
        PromptFault::NonFiniteOrder {
            kind,
            name: name.to_string(),
        }
    }

    /// 构造 `EmptyRetirement`。
    pub fn empty_retirement(name: &str) -> Self {
        PromptFault::EmptyRetirement {
            name: name.to_string(),
        }
    }

    /// 构造 `InvalidVariableName`。
    pub fn invalid_variable_name(name: &str) -> Self {
        PromptFault::InvalidVariableName {
            name: name.to_string(),
        }
    }

    /// 构造 `Invariant`。
    pub fn invariant(message: impl Into<String>) -> Self {
        PromptFault::Invariant {
            message: message.into(),
        }
    }
}

impl fmt::Display for PromptFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PromptFault::NonFiniteOrder { kind, name } => {
                f.write_str(&non_finite_order_message(*kind, name))
            }
            PromptFault::EmptyRetirement { name } => f.write_str(&empty_retirement_message(name)),
            PromptFault::InvalidVariableName { name } => {
                f.write_str(&invalid_variable_name_message(name))
            }
            PromptFault::DuplicateContext { name, scoped } => {
                f.write_str(&duplicate_context_message(name, *scoped))
            }
            PromptFault::DuplicateVariable { name, scoped } => {
                f.write_str(&duplicate_variable_message(name, *scoped))
            }
            PromptFault::MultipleComplete { names } => {
                f.write_str(&multiple_complete_message(names))
            }
            PromptFault::ReservedToolName { name } => {
                f.write_str(&reserved_tool_name_message(name))
            }
            PromptFault::ToolOrderDuplicate { name } => {
                f.write_str(&tool_order_duplicate_message(name))
            }
            PromptFault::ToolOrderMissingRest { rest } => {
                f.write_str(&tool_order_missing_rest_message(rest))
            }
            PromptFault::ToolOrderUnknown { names, known } => {
                f.write_str(&tool_order_unknown_message(names, known))
            }
            PromptFault::EmptySectionName => f.write_str(EMPTY_SECTION_NAME_MESSAGE),
            PromptFault::DuplicateSection { name } => f.write_str(&duplicate_section_message(name)),
            PromptFault::MalformedVariableGroup { owner, at } => {
                f.write_str(&malformed_variable_group_message(owner, at))
            }
            PromptFault::InvalidVariableReference { owner, name } => {
                f.write_str(&invalid_variable_reference_message(owner, name))
            }
            PromptFault::UnknownVariable {
                owner,
                name,
                registered,
            } => f.write_str(&unknown_variable_message(owner, name, registered)),
            PromptFault::VariableWithoutValue { owner, name } => {
                f.write_str(&variable_without_value_message(owner, name))
            }
            PromptFault::UnknownSectionOrder { tool, name } => {
                f.write_str(&unknown_section_order_message(tool, name))
            }
            PromptFault::Invariant { message } => f.write_str(message),
            PromptFault::Session(error) => fmt::Display::fmt(error, f),
        }
    }
}

impl std::error::Error for PromptFault {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            PromptFault::Session(error) => Some(error),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 19 个变体**穷举**：没有通配臂——新增变体不更新这里就编不过（`#[non_exhaustive]` 只约束
    /// 外部 crate，本模块内的 match 仍然要求穷举）。
    #[test]
    fn prompt_fault_has_19_variants_and_each_displays() {
        let session = DshError::new(crate::error::ErrorCode::LogCorrupt, "inner");
        let faults = vec![
            PromptFault::NonFiniteOrder {
                kind: PromptKind::Section,
                name: "bad".to_string(),
            },
            PromptFault::EmptyRetirement {
                name: "s".to_string(),
            },
            PromptFault::InvalidVariableName {
                name: "Not Valid".to_string(),
            },
            PromptFault::DuplicateContext {
                name: "c".to_string(),
                scoped: false,
            },
            PromptFault::DuplicateVariable {
                name: "v".to_string(),
                scoped: true,
            },
            PromptFault::MultipleComplete {
                names: vec!["a".to_string(), "b".to_string()],
            },
            PromptFault::ReservedToolName {
                name: "<unlisted-tools>".to_string(),
            },
            PromptFault::ToolOrderDuplicate {
                name: "bash".to_string(),
            },
            PromptFault::ToolOrderMissingRest {
                rest: "<unlisted-tools>".to_string(),
            },
            PromptFault::ToolOrderUnknown {
                names: vec!["ghost".to_string()],
                known: vec![],
            },
            PromptFault::EmptySectionName,
            PromptFault::DuplicateSection {
                name: "d".to_string(),
            },
            PromptFault::MalformedVariableGroup {
                owner: PromptOwner::section("s"),
                at: "{{".to_string(),
            },
            PromptFault::InvalidVariableReference {
                owner: PromptOwner::section("s"),
                name: " model ".to_string(),
            },
            PromptFault::UnknownVariable {
                owner: PromptOwner::section("s"),
                name: "x".to_string(),
                registered: vec![],
            },
            PromptFault::VariableWithoutValue {
                owner: PromptOwner::section("s"),
                name: "cwd".to_string(),
            },
            PromptFault::UnknownSectionOrder {
                tool: "t".to_string(),
                name: "NOPE".to_string(),
            },
            PromptFault::Invariant {
                message: "boom".to_string(),
            },
            PromptFault::Session(session),
        ];
        assert_eq!(faults.len(), 19, "PromptFault has exactly 19 variants");
        let mut labels: Vec<&'static str> = Vec::new();
        for fault in &faults {
            // 穷举 match（无通配臂）：漏一个变体这一行就编不过。
            let label = match fault {
                PromptFault::NonFiniteOrder { .. } => "NonFiniteOrder",
                PromptFault::EmptyRetirement { .. } => "EmptyRetirement",
                PromptFault::InvalidVariableName { .. } => "InvalidVariableName",
                PromptFault::DuplicateContext { .. } => "DuplicateContext",
                PromptFault::DuplicateVariable { .. } => "DuplicateVariable",
                PromptFault::MultipleComplete { .. } => "MultipleComplete",
                PromptFault::ReservedToolName { .. } => "ReservedToolName",
                PromptFault::ToolOrderDuplicate { .. } => "ToolOrderDuplicate",
                PromptFault::ToolOrderMissingRest { .. } => "ToolOrderMissingRest",
                PromptFault::ToolOrderUnknown { .. } => "ToolOrderUnknown",
                PromptFault::EmptySectionName => "EmptySectionName",
                PromptFault::DuplicateSection { .. } => "DuplicateSection",
                PromptFault::MalformedVariableGroup { .. } => "MalformedVariableGroup",
                PromptFault::InvalidVariableReference { .. } => "InvalidVariableReference",
                PromptFault::UnknownVariable { .. } => "UnknownVariable",
                PromptFault::VariableWithoutValue { .. } => "VariableWithoutValue",
                PromptFault::UnknownSectionOrder { .. } => "UnknownSectionOrder",
                PromptFault::Invariant { .. } => "Invariant",
                PromptFault::Session(_) => "Session",
            };
            labels.push(label);
            assert!(!fault.to_string().is_empty());
        }
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), 19, "every variant appears once: {labels:?}");
    }
}
