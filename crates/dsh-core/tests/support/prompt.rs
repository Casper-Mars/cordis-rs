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

// ---- T3 追加：装配 / 投影 / 配置的夹具（`prompt_harness()`，方案 §9.1；只追加夹具，不新建 support 文件）----

use cordis_core::Fiber;
use dsh_core::session::{CoreEvent, EventInput, EventPayload, SurfaceIntent, SystemMessageEvent};
use dsh_core::session_projection::{SessionProjectionPlugin, SESSION_PROJECTIONS};
use dsh_core::session_store::{Entered, Session};
use dsh_core::system_prompt::admission::{
    assemble_system_admission, SystemAdmission, SystemPromptSource,
};
use dsh_core::system_prompt::projection::SYSTEM_SECTIONS_KEY;
use dsh_core::system_prompt::service::{SystemPromptPlugin, SYSTEM_PROMPT};
use dsh_core::system_prompt::values::SystemUpdate;
use dsh_core::values::{JsonObject, Message, MessageId, MessageRole, MessageSource};
use serde_json::{json, Value};

use super::runtime::{append_and_check, block_on, setup_store_in, StoreHarness};

/// 装好 `session-data` + `session-store` + `session-projection` + `system-prompt` 的装配夹具（方案 §9.1）。
pub struct PromptHarness {
    /// 根上下文。
    pub root: Context,
    /// `ctx.systemPrompt` 服务（插件 provide 的那一份）。
    pub prompt: Rc<SystemPrompt>,
    /// store 骨架（`ctx.sessionData` / `ctx.sessions`）。
    pub store: StoreHarness,
    /// `session-projection` 插件 fiber。
    pub projection_fiber: Fiber,
    /// `system-prompt` 插件 fiber。
    pub prompt_fiber: Fiber,
}

/// 起一份装配夹具：`prompt_harness_with(json!({}))`。
pub fn prompt_harness() -> PromptHarness {
    prompt_harness_with(json!({}))
}

/// 起一份装配夹具：session-data + session-store → session-projection → system-prompt（配置按 `config`）。
///
/// 插件加载失败会 panic（初始非法 `toolOrder` 的用例要自己装插件断言失败，不走这里）。
pub fn prompt_harness_with(config: Value) -> PromptHarness {
    let store = setup_store_in(&Context::root());
    let root = store.root.clone();
    let projection_fiber = root
        .plugin(SessionProjectionPlugin, Value::Null)
        .expect("load session-projection plugin");
    block_on(projection_fiber.await_settled()).expect("session-projection plugin active");
    let prompt_fiber = root
        .plugin(SystemPromptPlugin, config)
        .expect("load system-prompt plugin");
    block_on(prompt_fiber.await_settled()).expect("system-prompt plugin active");
    let prompt = root.get(&SYSTEM_PROMPT).expect("systemPrompt service");
    PromptHarness {
        root,
        prompt,
        store,
        projection_fiber,
        prompt_fiber,
    }
}

impl PromptHarness {
    /// 开一个会话（`create → prepare → enter → announce`）。
    pub fn open_session(&self, id: &str) -> (Rc<Session>, Entered) {
        self.store.open_session(id)
    }

    /// 调一次服务面的 `assemble`（方案 §6.5 的 10 步）。
    pub fn assemble(&self, context: &AssembleContext) -> Result<PromptAssembly, PromptFault> {
        self.prompt.assemble(context)
    }

    /// 读一个会话的 `systemSections` 投影状态（经注册表读，证明投影确实注册并能 fold）。
    pub fn admission_state(&self, session: &Session) -> SectionAdmissions {
        let projections = self
            .root
            .get(&SESSION_PROJECTIONS)
            .expect("sessionProjections service");
        let view = session.readonly_view();
        let value = projections
            .read::<SectionAdmissions>(&*view, SYSTEM_SECTIONS_KEY)
            .expect("read systemSections")
            .expect("systemSections must be registered by the system-prompt plugin");
        (*value.value).clone()
    }

    /// 把一份装配的 `rendered` 界按准入纯函数算成写，再按 `append_and_check` 落到日志。
    ///
    /// **T5 落地前的测试侧替代**（T3 只做呈现面，`SystemPrompt::system_updates` 归 T5）：只用 T1 的纯
    /// 函数 + 会话 append，A1–A5 每条都跑；**T5 落地 `system_updates` 后删除本方法或改成直接调服务方法**
    /// —— 同一条口径只在 §6.9 第三层的服务方法里保留一份，别让测试侧副本与服务实现各自漂。
    ///
    /// 返回写出去的 `SystemUpdate`（顺序即写序）。
    pub fn commit(&self, assembly: &PromptAssembly) -> Vec<SystemUpdate> {
        let session = assembly
            .session
            .clone()
            .expect("commit needs an assembly with a session");
        let state = self.admission_state(&session);
        let updates = system_updates_from(&session, &state, &assembly.rendered);
        for update in &updates {
            let payload = EventPayload::Core(CoreEvent::SystemMessage(SystemMessageEvent {
                turn: 0,
                step: 0,
                message: update.message.clone(),
                extra: Default::default(),
            }));
            let input = EventInput::new(payload, Some(update.intent.clone()))
                .expect("a system/message surface input");
            append_and_check(&session, input, &[]);
        }
        updates
    }
}

/// §6.9 第三层的**测试侧**映射：`SystemAdmission` → `Vec<SystemUpdate>`（空 head 预留 + rebuild 清尾）。
///
/// **T5 落地 `SystemPrompt::system_updates` 后删除本函数（改为调服务方法）**：这是 T3 的呈现面用例
/// （B25 / B27）在写入方法落地前落盘用的替身，别让两处口径各自漂（Leader 已把这条写进 T5 工单）。
pub fn system_updates_from(
    session: &Session,
    state: &SectionAdmissions,
    rendered: &[RenderedSection],
) -> Vec<SystemUpdate> {
    match assemble_system_admission(state, rendered) {
        SystemAdmission::Append { messages } => {
            let writes = if messages.is_empty()
                && session.surface().expect("surface view").nodes.is_empty()
            {
                vec![empty_system_message()]
            } else {
                messages
            };
            writes
                .into_iter()
                .map(|message| SystemUpdate {
                    message,
                    intent: SurfaceIntent::append(),
                })
                .collect()
        }
        SystemAdmission::Rebuild { message } => {
            let view = session.surface().expect("surface view");
            let mut updates = Vec::new();
            for (index, node) in view.system_nodes.iter().enumerate() {
                if index == 0 || node.is_empty {
                    continue;
                }
                updates.push(SystemUpdate {
                    message: empty_system_message(),
                    intent: SurfaceIntent::replace(node.seq, node.seq, vec![node.seq]),
                });
            }
            let intent = match view.system_nodes.first() {
                Some(head) => SurfaceIntent::replace(head.seq, head.seq, vec![head.seq]),
                None => SurfaceIntent::append(),
            };
            updates.push(SystemUpdate { message, intent });
            updates
        }
    }
}

/// 空内容的 `system-prompt` system 消息（空 head 预留 / 清尾写用；`sections: []`）。
pub fn empty_system_message() -> Message {
    let source = SystemPromptSource {
        sections: Some(Vec::new()),
        reset: false,
        complete: false,
    };
    let source =
        MessageSource::new("system-prompt", source.to_fields()).expect("system-prompt source");
    Message {
        id: MessageId::new("system-empty-head").expect("message id"),
        role: MessageRole::System,
        content: Vec::new(),
        source,
        tool_call_id: None,
        is_error: None,
        extra: JsonObject::new(),
    }
}

// ---- T4 追加：带工具注册表的装配夹具（`prompt_harness_with_tools()`；只追加夹具，不新建 support 文件）----

use dsh_core::tool_registry_native::NativeToolRegistryPlugin;
use dsh_core::tools::definition::{ToolDefinition, ToolGuidance};
use dsh_core::tools::service::{ToolsPlugin, ToolsService, TOOLS};

/// 装好 `session-data` + `session-store` → `session-projection` → `tools` → `native-tool-registry`
/// → `system-prompt` 的装配夹具（`tools` 必须在 `system-prompt` 之前装：内置 tool provider 只在
/// `TOOLS` 可解析时注册，方案 §4.4 ③ / §6.6）。
pub struct PromptToolsHarness {
    /// 装配夹具（`root` / `prompt` / `store` / 两个 fiber）。
    pub prompt: PromptHarness,
    /// `ctx.tools` 服务。
    pub tools: Rc<ToolsService>,
    /// `tools` 插件 fiber。
    pub tools_fiber: Fiber,
    /// `native-tool-registry` 插件 fiber（`allow` 省略 = 全给）。
    pub native_fiber: Fiber,
}

/// 起一份带工具注册表的装配夹具（默认配置）。
pub fn prompt_harness_with_tools() -> PromptToolsHarness {
    prompt_harness_with_tools_and_config(json!({}))
}

/// 起一份带工具注册表的装配夹具（`system-prompt` 配置按 `config`）。
pub fn prompt_harness_with_tools_and_config(config: Value) -> PromptToolsHarness {
    let store = setup_store_in(&Context::root());
    let root = store.root.clone();
    let projection_fiber = root
        .plugin(SessionProjectionPlugin, Value::Null)
        .expect("load session-projection plugin");
    block_on(projection_fiber.await_settled()).expect("session-projection plugin active");
    let tools_fiber = root
        .plugin(ToolsPlugin, Value::Null)
        .expect("load tools plugin");
    block_on(tools_fiber.await_settled()).expect("tools plugin active");
    let tools = root.get(&TOOLS).expect("tools service");
    let native_fiber = root
        .plugin(NativeToolRegistryPlugin, Value::Null)
        .expect("load native-tool-registry plugin");
    block_on(native_fiber.await_settled()).expect("native tool registry plugin active");
    let prompt_fiber = root
        .plugin(SystemPromptPlugin, config)
        .expect("load system-prompt plugin");
    block_on(prompt_fiber.await_settled()).expect("system-prompt plugin active");
    let prompt = root.get(&SYSTEM_PROMPT).expect("systemPrompt service");
    PromptToolsHarness {
        prompt: PromptHarness {
            root,
            prompt,
            store,
            projection_fiber,
            prompt_fiber,
        },
        tools,
        tools_fiber,
        native_fiber,
    }
}

/// 工具指引夹具：段名（`None` = 缺省 `tool:<name>`）/ 段名表键名 / 文本 / 退役通知（`None` 走默认文案）。
pub fn tool_guidance(
    section: Option<&str>,
    order: &str,
    text: &str,
    retirement: Option<&str>,
) -> ToolGuidance {
    ToolGuidance {
        section: section.map(str::to_owned),
        order: order.to_string(),
        text: text.to_string(),
        retirement: retirement.map(str::to_owned),
    }
}

/// 带 `guidance` 的工具定义（成功夹具 + 指引）。
pub fn guided_tool(name: &str, guidance: ToolGuidance) -> ToolDefinition {
    super::tools::success_tool(name).guidance(guidance)
}
