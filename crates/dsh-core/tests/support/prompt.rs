//! P1-04 的测试夹具骨架（方案 §9.1）：`tests/support/prompt.rs`。
//!
//! T1 只交**纯值 / 纯算法**的夹具（不装任何插件）：`system-prompt` 的服务面要到 T2 / T3 才存在，
//! 装载封装（`prompt_harness()` / `assemble` / `commit`）在服务落地时由 T2 / T3 在**同一文件**追加，
//! 不新建 support 文件（方案 §5 集成点 6）。

use std::rc::Rc;

use dsh_core::system_prompt::order::{PromptContextOrder, PromptSectionOrder};
use dsh_core::system_prompt::values::{
    AssembledContext, AssembledSection, CommittedSection, PromptAssembly, PromptContext,
    PromptSection, PromptVariables, RenderedSection, SectionAdmissions,
};
use dsh_core::values::ToolSchema;

/// 段注册值（`interpolate: true`、`complete: false`、无 replacement / retirement）。
pub fn section(name: &str, order: f64, text: &str) -> PromptSection {
    PromptSection::new(name, order, text)
}

/// 段注册值，位置取自段名表。
pub fn ordered_section(order: PromptSectionOrder, name: &str, text: &str) -> PromptSection {
    PromptSection::new(name, order.order(), text)
}

/// 运行上下文注册值，位置取自 context 名表。
pub fn prompt_context(order: PromptContextOrder, name: &str, text: &str) -> PromptContext {
    PromptContext::new(name, order.order(), text)
}

/// 装配后的段（文本未插值、未 trim）。
pub fn assembled(name: &str, order: f64, text: &str) -> AssembledSection {
    AssembledSection {
        name: name.to_string(),
        order,
        text: text.to_string(),
        interpolate: true,
        complete: false,
        replacement: None,
        retire: false,
    }
}

/// 装配后的 context（文本未插值）。
pub fn assembled_context(name: &str, text: &str) -> AssembledContext {
    AssembledContext {
        name: name.to_string(),
        text: text.to_string(),
        interpolate: true,
    }
}

/// 变量表：`None` = 已注册但本次无值（上游 `undefined`）；列序即插入序。
pub fn variables(pairs: &[(&str, Option<&str>)]) -> PromptVariables {
    let mut table = PromptVariables::new();
    for (name, value) in pairs {
        table.insert(*name, value.map(str::to_owned));
    }
    table
}

/// 没有会话的装配成品：`rendered` 空、`tools` 空、`session: None`（纯渲染面用）。
pub fn assembly(
    sections: Vec<AssembledSection>,
    contexts: Vec<AssembledContext>,
    variables: PromptVariables,
) -> PromptAssembly {
    PromptAssembly {
        sections,
        contexts,
        variables,
        tools: Vec::new(),
        session: None,
        rendered: Rc::from(Vec::<RenderedSection>::new()),
    }
}

/// 渲染面的生效段（无 replacement、非 complete）。
pub fn rendered_active(name: &str, order: f64, text: &str) -> RenderedSection {
    RenderedSection::Active {
        name: name.to_string(),
        order,
        text: text.to_string(),
        replacement: None,
        complete: false,
    }
}

/// 渲染面的退役通知（非 complete）。
pub fn rendered_retired(name: &str, order: f64, notice: &str) -> RenderedSection {
    RenderedSection::Retired {
        name: name.to_string(),
        order,
        notice: notice.to_string(),
        complete: false,
    }
}

/// 已提交的一份有效指令。
pub fn committed(name: &str, order: f64, text: &str) -> CommittedSection {
    CommittedSection {
        name: name.to_string(),
        order,
        text: text.to_string(),
    }
}

/// 投影状态：已提交的段 + 两个标志。
pub fn admissions(
    sections: Vec<CommittedSection>,
    complete: bool,
    needs_rebuild: bool,
) -> SectionAdmissions {
    SectionAdmissions {
        sections,
        complete,
        needs_rebuild,
    }
}

/// 工具声明的最小形（`parameters` 是空对象 schema）。
pub fn tool_schema(name: &str, description: &str) -> ToolSchema {
    ToolSchema {
        defer_loading: None,
        name: name.to_string(),
        description: Some(description.to_string()),
        parameters: Some(serde_json::json!({ "type": "object", "properties": {} })),
        extra: Default::default(),
    }
}
