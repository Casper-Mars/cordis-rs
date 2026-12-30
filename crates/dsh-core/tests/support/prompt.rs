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

// ---- T2 追加：注册面 / 作用域 / 监听者夹具（p104_sections 用；方案 §9.1 的 prompt_harness() 留 T3）----

use std::cell::Cell;

use cordis_core::Context;
use dsh_core::scope::{create_scope, CreateScopeOptions, Scope, ScopeKey};
use dsh_core::system_prompt::context::AssembleContext;
use dsh_core::system_prompt::fault::PromptFault;
use dsh_core::system_prompt::hooks::{AssembleListener, AssembleNext, ChangeListener};
use dsh_core::system_prompt::service::SystemPrompt;
use dsh_core::system_prompt::values::{PromptPresentation, SectionText};

/// `system-prompt` 注册面的骨架：根 ctx + 服务（本卡不装插件 —— 插件归 T3）。
pub struct PromptSurface {
    /// 根上下文（全局注册 + 起作用域用）。
    pub root: Context,
    /// `ctx.systemPrompt` 服务（`SystemPrompt::new` 的最小构造）。
    pub prompt: Rc<SystemPrompt>,
}

/// 起一个最小注册面（`Context::root()` + `SystemPrompt::new`）。
pub fn prompt_surface() -> PromptSurface {
    let root = Context::root();
    let prompt = SystemPrompt::new(&root);
    PromptSurface { root, prompt }
}

/// 铸一个作用域（`parent` 给了就把父链绑上；注册用 `scope.ctx()`）。
pub fn mint_scope(ctx: &Context, parent: Option<&ScopeKey>) -> Scope {
    let key = ScopeKey::new();
    let options = CreateScopeOptions {
        parent: parent.cloned(),
    };
    create_scope(ctx, key, &options).expect("scope")
}

/// 带调用计数的动态段：每次求值把计数 +1 并回固定文本。
pub fn counting_section(
    name: &str,
    order: f64,
    calls: Rc<Cell<usize>>,
    text: &str,
) -> PromptSection {
    let text = text.to_string();
    PromptSection::new(
        name,
        order,
        SectionText::Dynamic(Rc::new(move |_context: &AssembleContext| {
            calls.set(calls.get() + 1);
            text.clone()
        })),
    )
}

/// `system-prompt/assemble` 监听闭包的签名（别名，避免 `clippy::type_complexity`）。
type AssembleFn = dyn Fn(
    PromptPresentation,
    &AssembleContext,
    AssembleNext,
) -> Result<PromptPresentation, PromptFault>;

/// 闭包形态的 `system-prompt/assemble` 监听夹具。
pub struct FnAssembleListener {
    on: Box<AssembleFn>,
}

impl FnAssembleListener {
    /// 用一段闭包造监听者。
    pub fn new<F>(on: F) -> Self
    where
        F: Fn(
                PromptPresentation,
                &AssembleContext,
                AssembleNext,
            ) -> Result<PromptPresentation, PromptFault>
            + 'static,
    {
        Self { on: Box::new(on) }
    }
}

impl AssembleListener for FnAssembleListener {
    fn on_assemble(
        &self,
        presentation: PromptPresentation,
        context: &AssembleContext,
        next: AssembleNext,
    ) -> Result<PromptPresentation, PromptFault> {
        (self.on)(presentation, context, next)
    }
}

/// 闭包形态的 `system-prompt/change` 监听夹具。
pub struct FnChangeListener {
    on: Box<dyn Fn()>,
}

impl FnChangeListener {
    /// 用一段闭包造监听者。
    pub fn new<F: Fn() + 'static>(on: F) -> Self {
        Self { on: Box::new(on) }
    }
}

impl ChangeListener for FnChangeListener {
    fn on_change(&self) {
        (self.on)();
    }
}

/// `system-prompt/change` 的计数监听夹具（每次通知 +1）。
#[derive(Debug, Default)]
pub struct CountingPromptChangeListener {
    count: Rc<Cell<usize>>,
}

impl CountingPromptChangeListener {
    /// 新的一份计数监听（从 0 起）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 当前计数。
    pub fn count(&self) -> usize {
        self.count.get()
    }
}

impl ChangeListener for CountingPromptChangeListener {
    fn on_change(&self) {
        self.count.set(self.count.get() + 1);
    }
}

/// 一个最小呈现面：段 = 给出的 `(名字, 位置, 文本)`，context / 变量空（`hooks::assemble` 的输入夹具）。
pub fn prompt_presentation(sections: &[(&str, f64, &str)]) -> PromptPresentation {
    PromptPresentation {
        sections: sections
            .iter()
            .map(|(name, order, text)| assembled(name, *order, text))
            .collect(),
        contexts: Vec::new(),
        variables: PromptVariables::new(),
    }
}

/// 呈现面的段名序列（断言用）。
pub fn presentation_names(presentation: &PromptPresentation) -> Vec<String> {
    presentation
        .sections
        .iter()
        .map(|section| section.name.clone())
        .collect()
}
