//! 渲染面：严格插值 + 三个渲染函数（方案 §6.1 / §9.4；账本 P104-B14 / B15 / B16）。
//!
//! - [`interpolate`]：扫描 `{{…}}` 组；**孤立 `{{`（后面没有 `}}`）⇒ 字面保留**；成组但名字不合
//!   `/^[a-z][a-z0-9_]*$/` ⇒ [`PromptFault::InvalidVariableReference`]；没注册 ⇒
//!   [`PromptFault::UnknownVariable`]（附已注册清单，插入序，空则 `(none)`）；注册了但 `None` ⇒
//!   [`PromptFault::VariableWithoutValue`]；**替换值不再二次扫描**（值里的 `{{sneaky}}` 保持字面）；
//! - [`render_prompt`]：过滤 `retire` 的段 → 非 `interpolate: false` 的做插值 → **逐段 trim** → 丢空 →
//!   两个换行连接；全空 ⇒ `""`；
//! - [`render_context_sections`]：逐 context（`interpolate: false` 的原样）→ 丢 `text.is_empty()`
//!   （**不 trim**）；[`join_context_sections`]：body 为空 ⇒ `""`，否则快照头 + 两个换行 + body；
//! - [`render_context_snapshot`]：两个函数的合成。
//!
//! 本文件是纯算法：值进值出，不收 `Context`、不碰内部可变状态、不查服务（§4.1 的第三条硬约束）。

use crate::system_prompt::context::PromptOwner;
use crate::system_prompt::fault::PromptFault;
use crate::system_prompt::values::PromptAssembly;

/// 有序变量表（定义在 [`crate::system_prompt::values`]，这里转出——§6.1 的渲染面签名引用它）。
pub use crate::system_prompt::values::PromptVariables;

/// 运行时上下文快照的头（逐字；[`join_context_sections`] 只在 body 非空时写它）。
pub const CONTEXT_SNAPSHOT_HEADER: &str =
    "Current runtime context. This snapshot supersedes earlier runtime-context snapshots.";

/// 一条已渲染的 context 贡献（上游 `ContextSnapshotSection`）：名 + 文本（已插值，未 trim）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextSnapshotSection {
    /// 贡献的 context 名。
    pub name: String,
    /// 渲染后的文本（非空）。
    pub text: String,
}

/// 变量名是否合 `/^[a-z][a-z0-9_]*$/`（上游 `VARIABLE_NAME`；**全模块唯一一份正文**——插值与
/// 注册面（`layers::validate_variable`）都走这里）。
pub(crate) fn is_valid_variable_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_lowercase() => {}
        _ => return false,
    }
    chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
}

/// 在 `text[open..]` 上尝试匹配上游的 `GROUP_AT = /^\{\{([^{}]*)\}\}/`：
/// 成组 ⇒ `Some((名字, 组的总字节长))`，否则 `None`（`{{` 之后就撞上 `{` / `}` / 文本尾）。
fn group_at(text: &str, open: usize) -> Option<(&str, usize)> {
    let bytes = text.as_bytes();
    if bytes.get(open) != Some(&b'{') || bytes.get(open + 1) != Some(&b'{') {
        return None;
    }
    let mut index = open + 2;
    while index < bytes.len() && bytes[index] != b'{' && bytes[index] != b'}' {
        index += 1;
    }
    if bytes.get(index) == Some(&b'}') && bytes.get(index + 1) == Some(&b'}') {
        Some((&text[open + 2..index], index + 2 - open))
    } else {
        None
    }
}

/// 出错位置起最多 16 个 **UTF-16 码元**（上游 `text.slice(open, open + 16)`；不拆代理对）。
fn utf16_slice(text: &str, max_units: usize) -> String {
    let mut units = 0usize;
    let mut out = String::new();
    for ch in text.chars() {
        let len = ch.len_utf16();
        if units + len > max_units {
            break;
        }
        out.push(ch);
        units += len;
    }
    out
}

/// 严格插值一份段 / context 文本（`owner` 只用于报错归属）。
///
/// 扫描 `{{…}}`：孤立 `{{` 字面保留；成组但不合正则 / 未注册 / 无值各报一类；替换值**不再扫描**。
/// 变量名查表走 [`PromptVariables`] 的 hasOwn 语义（`{{constructor}}` 按未知变量，不看原型链）。
pub fn interpolate(
    text: &str,
    variables: &PromptVariables,
    owner: &PromptOwner,
) -> Result<String, PromptFault> {
    let mut result = String::new();
    let mut last = 0usize;
    let mut search = 0usize;
    while let Some(offset) = text[search..].find("{{") {
        let open = search + offset;
        match group_at(text, open) {
            None => {
                // 后面还有 `}}` ⇒ 这一段不成组（报错）；否则是字面散文。
                if text[open + 2..].contains("}}") {
                    return Err(PromptFault::MalformedVariableGroup {
                        owner: owner.clone(),
                        at: utf16_slice(&text[open..], 16),
                    });
                }
                result.push_str(&text[last..open + 2]);
                last = open + 2;
            }
            Some((name, group_len)) => {
                if !is_valid_variable_name(name) {
                    return Err(PromptFault::InvalidVariableReference {
                        owner: owner.clone(),
                        name: name.to_string(),
                    });
                }
                match variables.get(name) {
                    None => {
                        let registered: Vec<String> =
                            variables.names().map(str::to_owned).collect();
                        return Err(PromptFault::UnknownVariable {
                            owner: owner.clone(),
                            name: name.to_string(),
                            registered,
                        });
                    }
                    Some(None) => {
                        return Err(PromptFault::VariableWithoutValue {
                            owner: owner.clone(),
                            name: name.to_string(),
                        });
                    }
                    Some(Some(value)) => {
                        result.push_str(&text[last..open]);
                        result.push_str(value);
                        last = open + group_len;
                    }
                }
            }
        }
        search = last;
    }
    result.push_str(&text[last..]);
    Ok(result)
}

/// 渲染系统提示：过滤 `retire` 的段 → 插值（`interpolate: false` 的原样）→ 逐段 trim → 丢空 → 两个换行连接。
///
/// 全空 ⇒ `""`；段内部空白原样保留。
pub fn render_prompt(assembly: &PromptAssembly) -> Result<String, PromptFault> {
    let mut parts: Vec<String> = Vec::new();
    for section in &assembly.sections {
        if section.retire {
            continue;
        }
        let text = if section.interpolate {
            interpolate(
                &section.text,
                &assembly.variables,
                &PromptOwner::section(&section.name),
            )?
        } else {
            section.text.clone()
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        parts.push(trimmed.to_string());
    }
    Ok(parts.join("\n\n"))
}

/// 渲染 context 快照的分段形态：逐 context 插值（`interpolate: false` 的原样）后**丢空文本**（不 trim）。
///
/// 顺序即 `assembly.contexts` 的顺序（装配已按 order 排好）。
pub fn render_context_sections(
    assembly: &PromptAssembly,
) -> Result<Vec<ContextSnapshotSection>, PromptFault> {
    let mut sections = Vec::new();
    for context in &assembly.contexts {
        let text = if context.interpolate {
            interpolate(
                &context.text,
                &assembly.variables,
                &PromptOwner::context(&context.name),
            )?
        } else {
            context.text.clone()
        };
        if text.is_empty() {
            continue;
        }
        sections.push(ContextSnapshotSection {
            name: context.name.clone(),
            text,
        });
    }
    Ok(sections)
}

/// 把已渲染的 context 分段拼成模型可见的快照文本：body 为空 ⇒ `""`（**不是**只有头），
/// 否则快照头 + 两个换行 + body；段间两个换行。
pub fn join_context_sections(sections: &[ContextSnapshotSection]) -> String {
    let body = sections
        .iter()
        .map(|section| section.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    if body.is_empty() {
        return String::new();
    }
    format!("{CONTEXT_SNAPSHOT_HEADER}\n\n{body}")
}

/// 完整快照 = [`render_context_sections`] + [`join_context_sections`]（没有活跃 context ⇒ `""`）。
pub fn render_context_snapshot(assembly: &PromptAssembly) -> Result<String, PromptFault> {
    let sections = render_context_sections(assembly)?;
    Ok(join_context_sections(&sections))
}
