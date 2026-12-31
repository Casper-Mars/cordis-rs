//! `ctx.systemPrompt` 服务（方案 §4.1 / §6.2 / §6.3 / §6.5 / §6.7 / §6.8；账本 P104-B1 / B7 / B8 / B13 /
//! B17 / B19 / B26 / B27）。
//!
//! 本文件落三件事：
//!
//! 1. **注册表面**（T2）：五个注册入口（[`SystemPrompt::section`] / [`SystemPrompt::context`] /
//!    [`SystemPrompt::suppress_runtime_context`] / [`SystemPrompt::tools`] / [`SystemPrompt::variable`]）、
//!    两个监听入口（[`SystemPrompt::on_assemble`] / [`SystemPrompt::on_change`]）、精确幂等 disposer、
//!    失败不留痕、空层 prune、[`SYSTEM_PROMPT`] 键、[`PLUGIN_NAME`] 与 [`SystemPrompt::diagnostics`]。
//!    数据在 [`PromptLayers`] / [`RetainedSources`] / [`PromptHookChain`] 三块里，判定规则（有限 order /
//!    重名 / 变量名 / 同名遮蔽 / 抑制判据）在 [`crate::system_prompt::layers`]；本文件只做三件事 ——
//!    `scope_of(ctx)` 取调用方作用域、把注册委托给那几块、用 `ctx.effect` 管生命周期（卸载即摘）。
//! 2. **装配与配置**（T3）：[`SystemPrompt::assemble`]（§6.5 的 10 步）/ [`SystemPrompt::refresh_context`]
//!    （§6.7 的六步）/[SystemPromptConfig] 五字段与 [SystemPromptConfig::from_value] /
//!    [`SystemPrompt::config`] / [`SystemPrompt::update_config`] / [`SystemPrompt::new_with_config`] 注册的
//!    三个内建段（`harness:identity` / `deployment:persona-prefix` / `deployment:persona-suffix`）。
//! 3. **插件**（T3）：[SystemPromptPlugin] 的 `apply` 顺序（解析配置 → 建服务 → 注册投影 → 才 `provide`）。
//!
//! **跨卡接缝**：写入（[SystemPrompt::system_updates]，§6.9 第三层）与 `writes` / `rebuilds` /
//! `retirements` 三个计数由 T5 在同一 impl 追加（文末「T5 追加」块）；工具桥（`tools_bridge`：内置
//! tool provider + `guidance` 派生段）归 T4，本文件的 `assemble` 第 6 步只做 provider 收集与
//! `knownNames`。
//!
//! **Rust 侧签名与方案 §6.3 的差别（照实说）**：方案 §6.3 的签名是从上游 `Service`（per-context
//! proxy）抄的形；Rust 侧没有这个 proxy，所以五个注册入口与两个监听入口各多一个 `ctx: &Context`
//! 参数 —— 作用域（`scope_of(ctx)`）与 effect 归属（`ctx.effect`，卸载即摘）都从调用方 ctx 取
//! （P1-05 的 `tools/service.rs` 同一条先例）；`diagnostics` / `forget_session` / `assemble` /
//! `refresh_context` / `update_config` / `config` 不带 ctx（作用域从 `AssembleContext` 取）。
//!
//! **监听者失败（E9）**：`system-prompt/change` 的监听者 panic 被兜成一条 warn、贡献**不回滚**
//! （见 [`crate::system_prompt::hooks::PromptHookChain::change`]）。

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::fmt;
use std::rc::Rc;

use cordis_core::{
    Context, CordisError, Disposer, Inject, LocalBoxFuture, Logger, Plugin, ServiceKey,
};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::{DshError, ErrorCode};
use crate::scope::scope_of;
use crate::session::SessionId;
use crate::session::SurfaceIntent;
use crate::session_projection::{ProjectionHandle, SESSION_PROJECTIONS};
use crate::session_store::SESSIONS;
use crate::system_prompt::admission::{
    assemble_system_admission, assert_distinct_sections, empty_system_message,
    section_retired_notice, SystemAdmission, SystemPromptSource,
};
use crate::system_prompt::context::{AssembleContext, PromptOwner};
use crate::system_prompt::fault::PromptFault;
use crate::system_prompt::hooks::{AssembleListener, ChangeListener, PromptHookChain};
use crate::system_prompt::layers::{
    PromptLayers, RetainedSource, RetainedSources, ToolProvider, VariableProvider,
};
use crate::system_prompt::order::{compare_section_order, PromptSectionOrder};
use crate::system_prompt::projection::section_admissions_definition;
use crate::system_prompt::render::interpolate;
use crate::system_prompt::tool_order::{order_tools, validate_tool_order};
use crate::system_prompt::tools_bridge;
use crate::system_prompt::values::{
    AssembledContext, AssembledSection, PromptAssembly, PromptContext, PromptPresentation,
    PromptSection, PromptVariables, RenderedSection, SectionAdmissions, SectionState, SectionText,
    SystemUpdate, ToolProviderResult,
};
use crate::system_prompt::Session;
use crate::values::{Message, ToolSchema};

/// 服务键：`systemPrompt`（方案 §6.3；标量名 `systemPrompt`）。
pub const SYSTEM_PROMPT: ServiceKey<SystemPrompt> = ServiceKey::new("systemPrompt");

/// 插件名（[`SystemPromptPlugin::name`] 的唯一来源）。
pub const PLUGIN_NAME: &str = "system-prompt";

/// 服务诊断快照（方案 §11 的字段表）。
///
/// 全部字段都填：注册面能报的那几项（五类注册合计 `sections` / `contexts` / `suppressors` /
/// `tool_providers` / `variables`、`scoped_layers`（释放后回 0）、`assemble_listeners` /
/// `change_listeners`、`session_tables`）；装配 / 刷新 / 配置的计数（`assemblies` / `refreshes` /
/// `tool_order_warnings` / `config_updates`）由 T3 起累加；写入计数（`writes` / `rebuilds` /
/// `retirements`）由 T5 的 `system_updates` 起累加，**T3 恒 0**。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemPromptDiagnostics {
    /// 全局 + 各作用域层的段注册合计。
    pub sections: usize,
    /// 全局 + 各作用域层的 context 注册合计。
    pub contexts: usize,
    /// 全局 + 各作用域层的 suppressor 合计。
    pub suppressors: usize,
    /// 全局 + 各作用域层的工具 provider 合计。
    pub tool_providers: usize,
    /// 全局 + 各作用域层的变量注册合计。
    pub variables: usize,
    /// 非空的非全局层数（释放后回 0）。
    pub scoped_layers: usize,
    /// `system-prompt/assemble` 的监听者条数。
    pub assemble_listeners: usize,
    /// `system-prompt/change` 的监听者条数。
    pub change_listeners: usize,
    /// `assemble` 成功次数（T3 起累加）。
    pub assemblies: u64,
    /// `refresh_context` 调用次数（T3 起累加）。
    pub refreshes: u64,
    /// `system_updates` 产出的写条数（T5 起累加；含空 head 与 rebuild 的清尾 / head）。
    pub writes: u64,
    /// 走了 rebuild 的次数（T5 起累加）。
    pub rebuilds: u64,
    /// 写出的退役条数（T5 起累加；只数返回消息 `source.sections` 里的 `retired` 记录）。
    pub retirements: u64,
    /// 保留表的会话张数（`forget_session` 后会掉）。
    pub session_tables: usize,
    /// 「`toolOrder` 更新被忽略」的告警次数（T3 起累加）。
    pub tool_order_warnings: u64,
    /// `update_config` 成功次数（T3 起累加）。
    pub config_updates: u64,
}

/// `ctx.systemPrompt` 服务（方案 §6.3 的门面：注册面 + 装配管线 + 配置 + 诊断）。
///
/// 方法表：
///
/// | 方法 | 作用 |
/// |---|---|
/// | `section` / `context` / `suppress_runtime_context` / `tools` / `variable` | 往调用方作用域层注册贡献（`ctx.effect`，卸载即摘，回精确幂等 disposer） |
/// | `on_assemble` / `on_change` | 挂两个事件的监听者（`ctx.effect`） |
/// | `forget_session` | 清掉一个会话的保留表条目（给 P1-06 在会话结束 / 删除时调） |
/// | `diagnostics` | 计数快照 |
/// | `new` / `new_with_config` | 最小构造（无配置 / 无内建段）与带配置构造（校验 `toolOrder` + 注册三个内建段；插件走这条） |
/// | `attach_admission` | **插件接缝**（`pub(crate)`）：[`SystemPromptPlugin`] 在 `systemSections` 投影注册成功之后才把句柄挂上来 |
/// | `assemble` | 一次装配（§6.5 的 10 步；同步） |
/// | `refresh_context` | 重读已注册 runtime context（§6.7 的六步；不会失败） |
/// | `config` / `update_config` | 当前配置快照 / 运行期局部补丁更新（不重挂载） |
pub struct SystemPrompt {
    layers: Rc<RefCell<PromptLayers>>,
    retained: Rc<RefCell<RetainedSources>>,
    hooks: Rc<PromptHookChain>,
    next_id: Rc<Cell<u64>>,
    /// 调用方根上下文（装配期对照 `SESSIONS` 做保留表的第三处清理；`Context` 是便宜句柄）。
    ctx: Context,
    /// 配置五字段的当前值 + 上次接受的 `toolOrder` + 告警计数（T3 追加；`Rc<RefCell>` 承载可更新配置）。
    settings: Rc<RefCell<PromptSettings>>,
    /// `systemSections` 投影句柄（由 [`SystemPromptPlugin`] 在投影注册成功后挂上）。
    admission: Rc<RefCell<Option<Rc<ProjectionHandle<SectionAdmissions>>>>>,
    /// 装配 / 刷新 / 配置的计数（`diagnostics` 的装配面；写入计数归 T5）。
    counters: Rc<AssemblyCounters>,
    /// `system-prompt` 日志门面（`toolOrder` 更新被忽略的 warn）。
    logger: Logger,
}

impl fmt::Debug for SystemPrompt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SystemPrompt")
            .field("layers", &self.layers.borrow())
            .field("retained", &self.retained.borrow().len())
            .field("hooks", &self.hooks)
            .finish()
    }
}

impl SystemPrompt {
    /// 最小构造入口：空层表、空保留表、空钩子链（`logger` 取 `ctx.logger("system-prompt")`）。
    ///
    /// 最小形**不装**内建段、不挂投影句柄（默认配置、零计数）；带配置与三个内建段的构造是
    /// [`SystemPrompt::new_with_config`]（[`SystemPromptPlugin`] 走那一条）。
    pub fn new(ctx: &Context) -> Rc<Self> {
        Rc::new(Self {
            layers: Rc::new(RefCell::new(PromptLayers::new())),
            retained: Rc::new(RefCell::new(RetainedSources::new())),
            hooks: Rc::new(PromptHookChain::new(ctx.logger("system-prompt"))),
            next_id: Rc::new(Cell::new(1)),
            // T3 追加的字段：最小构造不装配置 / 投影 / 内建段（默认配置、无投影句柄、零计数）。
            ctx: ctx.clone(),
            settings: Rc::new(RefCell::new(PromptSettings::default())),
            admission: Rc::new(RefCell::new(None)),
            counters: Rc::new(AssemblyCounters::default()),
            logger: ctx.logger("system-prompt"),
        })
    }

    fn mint_id(&self) -> u64 {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        id
    }

    /// 注册一个段（无作用域 ctx ⇒ 全局层；作用域 ctx ⇒ 那个作用域的层）。
    ///
    /// 最近作用域赢、同层最新注册赢；释放（dispose）精确删那一条并**揭示**同层前一条；每次注册 /
    /// 释放各发一次 `system-prompt/change`；层空了就 prune。失败不留注册。
    ///
    /// # Errors
    ///
    /// [PromptFault::NonFiniteOrder]（`order` 非有限）/ [PromptFault::EmptyRetirement]（`retirement`
    /// 给但 trim 后为空）/ [PromptFault::Invariant]（`ctx.effect` 的注册门拒绝，消息点名调用面）。
    pub fn section(&self, ctx: &Context, section: PromptSection) -> Result<Disposer, PromptFault> {
        self.layers.borrow().validate_section(&section)?;
        let scope = scope_of(ctx);
        let id = self.mint_id();
        let layers = self.layers.clone();
        let hooks = self.hooks.clone();
        let init_section = section;
        let disposer = ctx
            .effect("systemPrompt.section()", move |_scope| {
                layers
                    .borrow_mut()
                    .add_section(scope.as_ref(), id, init_section.clone());
                let cleanup_layers = layers.clone();
                let cleanup_hooks = hooks.clone();
                let cleanup_scope = scope.clone();
                Ok(Disposer::from_fn(move || {
                    cleanup_layers
                        .borrow_mut()
                        .remove_section(cleanup_scope.as_ref(), id);
                    cleanup_hooks.change();
                }))
            })
            .map_err(|err| effect_fault("systemPrompt.section()", err))?;
        self.hooks.change();
        Ok(disposer)
    }

    /// 注册一个运行上下文（无作用域 ctx ⇒ 全局层；作用域 ctx ⇒ 那个作用域的层）。
    ///
    /// 同层重名拒绝；跨层同名 = 遮蔽（作用域层遮蔽全局层，dispose 后回落全局）。每次注册 / 释放各
    /// 发一次 `system-prompt/change`；层空了就 prune。失败不留注册。
    ///
    /// # Errors
    ///
    /// [PromptFault::NonFiniteOrder]（`order` 非有限）/ [PromptFault::DuplicateContext]（同层重名；
    /// `scoped` 看是不是作用域层）/ [PromptFault::Invariant]（注册门拒绝）。
    pub fn context(&self, ctx: &Context, context: PromptContext) -> Result<Disposer, PromptFault> {
        let scope = scope_of(ctx);
        self.layers
            .borrow()
            .validate_context(scope.as_ref(), &context)?;
        let id = self.mint_id();
        let layers = self.layers.clone();
        let hooks = self.hooks.clone();
        let init_context = context;
        let disposer = ctx
            .effect("systemPrompt.context()", move |_scope| {
                layers
                    .borrow_mut()
                    .add_context(scope.as_ref(), id, init_context.clone());
                let cleanup_layers = layers.clone();
                let cleanup_hooks = hooks.clone();
                let cleanup_scope = scope.clone();
                Ok(Disposer::from_fn(move || {
                    cleanup_layers
                        .borrow_mut()
                        .remove_context(cleanup_scope.as_ref(), id);
                    cleanup_hooks.change();
                }))
            })
            .map_err(|err| effect_fault("systemPrompt.context()", err))?;
        self.hooks.change();
        Ok(disposer)
    }

    /// 在调用方作用域层挂一个 runtime context 抑制条目（匿名；多个可分别释放）。
    ///
    /// 抑制判据 = `!include_runtime_context || 可见链上任意一层有 suppressor`（后者由
    /// [`crate::system_prompt::layers::PromptLayers::suppressed`] 给，前者归 T3 的配置）。
    /// 每次注册 / 释放各发一次 `system-prompt/change`；层空了就 prune。
    ///
    /// # Errors
    ///
    /// [PromptFault::Invariant]（注册门拒绝）。
    pub fn suppress_runtime_context(&self, ctx: &Context) -> Result<Disposer, PromptFault> {
        let scope = scope_of(ctx);
        let id = self.mint_id();
        let layers = self.layers.clone();
        let hooks = self.hooks.clone();
        let disposer = ctx
            .effect("systemPrompt.suppressRuntimeContext()", move |_scope| {
                layers.borrow_mut().add_suppressor(scope.as_ref(), id);
                let cleanup_layers = layers.clone();
                let cleanup_hooks = hooks.clone();
                let cleanup_scope = scope.clone();
                Ok(Disposer::from_fn(move || {
                    cleanup_layers
                        .borrow_mut()
                        .remove_suppressor(cleanup_scope.as_ref(), id);
                    cleanup_hooks.change();
                }))
            })
            .map_err(|err| effect_fault("systemPrompt.suppressRuntimeContext()", err))?;
        self.hooks.change();
        Ok(disposer)
    }

    /// 在调用方作用域层注册一个工具 schema provider（全局与匹配作用域的 provider 都贡献；合并、不遮蔽）。
    ///
    /// 每次注册 / 释放各发一次 `system-prompt/change`；层空了就 prune。失败不留注册。
    ///
    /// # Errors
    ///
    /// [PromptFault::Invariant]（注册门拒绝）。
    pub fn tools(&self, ctx: &Context, provider: ToolProvider) -> Result<Disposer, PromptFault> {
        let scope = scope_of(ctx);
        let id = self.mint_id();
        let layers = self.layers.clone();
        let hooks = self.hooks.clone();
        let disposer = ctx
            .effect("systemPrompt.tools()", move |_scope| {
                layers
                    .borrow_mut()
                    .add_tool_provider(scope.as_ref(), id, provider.clone());
                let cleanup_layers = layers.clone();
                let cleanup_hooks = hooks.clone();
                let cleanup_scope = scope.clone();
                Ok(Disposer::from_fn(move || {
                    cleanup_layers
                        .borrow_mut()
                        .remove_tool_provider(cleanup_scope.as_ref(), id);
                    cleanup_hooks.change();
                }))
            })
            .map_err(|err| effect_fault("systemPrompt.tools()", err))?;
        self.hooks.change();
        Ok(disposer)
    }

    /// 在调用方作用域层注册一个变量（无作用域 ctx ⇒ 全局层；作用域 ctx 遮蔽同名的全局变量）。
    ///
    /// 名字必须合 `/^[a-z][a-z0-9_]*$/`；同层重名拒绝。每次注册 / 释放各发一次
    /// `system-prompt/change`；层空了就 prune。失败不留注册。
    ///
    /// # Errors
    ///
    /// [PromptFault::InvalidVariableName]（名字不合正则）/ [PromptFault::DuplicateVariable]（同层重名；
    /// `scoped` 看是不是作用域层）/ [PromptFault::Invariant]（注册门拒绝）。
    pub fn variable(
        &self,
        ctx: &Context,
        name: &str,
        provider: VariableProvider,
    ) -> Result<Disposer, PromptFault> {
        let scope = scope_of(ctx);
        self.layers
            .borrow()
            .validate_variable(scope.as_ref(), name)?;
        let id = self.mint_id();
        let layers = self.layers.clone();
        let hooks = self.hooks.clone();
        let init_name = name.to_string();
        let disposer = ctx
            .effect("systemPrompt.variable()", move |_scope| {
                layers.borrow_mut().add_variable(
                    scope.as_ref(),
                    id,
                    init_name.clone(),
                    provider.clone(),
                );
                let cleanup_layers = layers.clone();
                let cleanup_hooks = hooks.clone();
                let cleanup_scope = scope.clone();
                Ok(Disposer::from_fn(move || {
                    cleanup_layers
                        .borrow_mut()
                        .remove_variable(cleanup_scope.as_ref(), id);
                    cleanup_hooks.change();
                }))
            })
            .map_err(|err| effect_fault("systemPrompt.variable()", err))?;
        self.hooks.change();
        Ok(disposer)
    }

    /// 挂一个 `system-prompt/assemble` 监听者（`ctx.effect`，卸载即摘；作用域取自 `scope_of(ctx)`）。
    ///
    /// # Errors
    ///
    /// [PromptFault::Invariant]（注册门拒绝）。
    pub fn on_assemble(
        &self,
        ctx: &Context,
        listener: Rc<dyn AssembleListener>,
    ) -> Result<Disposer, PromptFault> {
        let scope = scope_of(ctx);
        let hooks = self.hooks.clone();
        ctx.effect("systemPrompt.onAssemble()", move |_scope| {
            let id = hooks.add_assemble_listener(scope.as_ref(), listener);
            let cleanup = hooks.clone();
            Ok(Disposer::from_fn(move || {
                cleanup.remove_assemble_listener(id);
            }))
        })
        .map_err(|err| effect_fault("systemPrompt.onAssemble()", err))
    }

    /// 挂一个 `system-prompt/change` 监听者（`ctx.effect`，卸载即摘；派发**不过滤**，所以注册时的
    /// 作用域只是记录）。
    ///
    /// # Errors
    ///
    /// [PromptFault::Invariant]（注册门拒绝）。
    pub fn on_change(
        &self,
        ctx: &Context,
        listener: Rc<dyn ChangeListener>,
    ) -> Result<Disposer, PromptFault> {
        let scope = scope_of(ctx);
        let hooks = self.hooks.clone();
        ctx.effect("systemPrompt.onChange()", move |_scope| {
            let id = hooks.add_change_listener(scope.as_ref(), listener);
            let cleanup = hooks.clone();
            Ok(Disposer::from_fn(move || {
                cleanup.remove_change_listener(id);
            }))
        })
        .map_err(|err| effect_fault("systemPrompt.onChange()", err))
    }

    /// 清掉一个会话的保留表条目（给 P1-06 在会话结束 / 删除时调；方案 ⑥ 的第二处清理）。
    pub fn forget_session(&self, id: &SessionId) {
        let _ = self.retained.borrow_mut().forget_session(id);
    }

    /// 计数快照（方案 §11；注册面 + 保留表 + 监听者条数）。
    pub fn diagnostics(&self) -> SystemPromptDiagnostics {
        let (counts, scoped_layers) = {
            let layers = self.layers.borrow();
            (layers.counts(), layers.scoped_layers())
        };
        SystemPromptDiagnostics {
            sections: counts.sections,
            contexts: counts.contexts,
            suppressors: counts.suppressors,
            tool_providers: counts.tool_providers,
            variables: counts.variables,
            scoped_layers,
            assemble_listeners: self.hooks.assemble_listeners(),
            change_listeners: self.hooks.change_listeners(),
            assemblies: self.counters.assemblies.get(),
            refreshes: self.counters.refreshes.get(),
            writes: self.counters.writes.get(),
            rebuilds: self.counters.rebuilds.get(),
            retirements: self.counters.retirements.get(),
            session_tables: self.retained.borrow().len(),
            tool_order_warnings: self.settings.borrow().tool_order_warnings,
            config_updates: self.counters.config_updates.get(),
        }
    }
}

/// `ctx.effect` 的注册门拒绝（fiber 正在卸载）⇒ [PromptFault::Invariant]，消息**点名调用面**（方案 §5.6）。
fn effect_fault(call: &str, err: CordisError) -> PromptFault {
    PromptFault::invariant(format!("{call} registration failed: {err}"))
}

// =====================================================================================
// T3 追加：配置五字段 / 三个内建段 / 装配管线 / 刷新 / 插件（方案 §4.4 ⑧ / §6.3 / §6.5 / §6.7 /
// §6.8 / §11；账本 P104-B9 / B17 / B26 / B27）
// =====================================================================================

/// 段名：内建的身份段（`harness:identity`，位置 `HARNESS_IDENTITY = -1000`）。
pub const HARNESS_IDENTITY_SECTION: &str = "harness:identity";

/// 段名：部署 persona 前缀（`deployment:persona-prefix`，位置 `DEPLOYMENT_PERSONA_PREFIX = 0`）。
pub const PERSONA_PREFIX_SECTION: &str = "deployment:persona-prefix";

/// 段名：部署 persona 后缀（`deployment:persona-suffix`，位置 `DEPLOYMENT_PERSONA_SUFFIX = 10200`）。
pub const PERSONA_SUFFIX_SECTION: &str = "deployment:persona-suffix";

/// 内建身份段的文本（上游逐字；`includeHarnessIdentity` 为 false 时该段文本是空串）。
pub const HARNESS_IDENTITY_TEXT: &str = "You are an AI agent powered by DeepSeek Harness.";

/// `system-prompt` 配置的五字段（方案 §4.4 ⑧ / §6.8；账本 P104-B26）。
///
/// 每次装配读**当前值**（`Rc<RefCell<PromptSettings>>`），更新不重挂载（账本 §10 例外 E7）：
/// `includeHarnessIdentity` / `includeRuntimeContext` / `personaPrefix` / `personaSuffix` 下一次装配
/// （或刷新）生效；`toolOrder` 合法更新下一次装配生效，非法更新只 warn 一次并沿用上次有效顺序。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemPromptConfig {
    /// 是否在部署 persona 之前带上固定的 harness 身份段（默认 `true`）。
    pub include_harness_identity: bool,
    /// 是否把可选 runtime context 快照放进来（默认 `true`；`required` 的 context 仍保留）。
    pub include_runtime_context: bool,
    /// 部署 persona 前缀（默认 `""`；空串时该段渲染成空、不贡献）。
    pub persona_prefix: String,
    /// 部署 persona 后缀（默认 `""`）。
    pub persona_suffix: String,
    /// 配置的工具序（默认 `None` = 无配置顺序；形状非法由
    /// [`SystemPrompt::new_with_config`] 拒成 `plugin.invalid`）。
    pub tool_order: Option<Vec<String>>,
}

impl Default for SystemPromptConfig {
    fn default() -> Self {
        SystemPromptConfig {
            include_harness_identity: true,
            include_runtime_context: true,
            persona_prefix: String::new(),
            persona_suffix: String::new(),
            tool_order: None,
        }
    }
}

impl SystemPromptConfig {
    /// 从插件配置 JSON 读五个字段（**只判字段类型**；`toolOrder` 的形状留给
    /// [`SystemPrompt::new_with_config`] 的 `validate_tool_order`）。
    ///
    /// 缺省字段走默认值；`null` 当作全默认（`ctx.plugin(SystemPromptPlugin, Value::Null)` 等价于空配置）；
    /// `toolOrder: null` 与缺省都是「无配置顺序」。类型不对 ⇒ `plugin.invalid`
    /// （`system-prompt: invalid config: …`）。
    ///
    /// # Errors
    ///
    /// `cordis_core::ErrorCode::PluginInvalid`：配置不是对象 / 字段类型不对。
    pub fn from_value(value: &JsonValue) -> Result<Self, CordisError> {
        patch_config(&SystemPromptConfig::default(), value)
    }
}

/// 在 `base` 上打一个配置补丁（只覆盖 **出现** 的字段；缺省字段保持 `base` 的值）。
///
/// 启动配置用 `base = 默认值`（[SystemPromptConfig::from_value]）；运行期更新用 `base = 当前配置`，所以
/// `update_config({"personaPrefix": …})` 不动别的字段（照上游 volatile 字段逐项更新的口径）；`toolOrder: null`
/// 与缺失不同：`null` 把顺序清成「无配置」。
///
/// **顶层 `null` 的一处不对称**：`patch_config(&默认值, Null)` 返回默认值（所以
/// [SystemPromptConfig::from_value] 把 `null` 当全默认 —— `ctx.plugin(SystemPromptPlugin, Value::Null)`
/// 等价于空配置）；而 [`SystemPrompt::update_config`] 以 `当前配置` 为 `base`，顶层 `null` 是
/// **no-op**（配置不变，但仍计一次 `config_updates`）—— 要清空某字段请在对象里显式给值
/// （`toolOrder: null` / 各字段的默认值）。局部补丁语义对应上游 `live.update(partial)`（全量替换
/// `live.replace` 在 Rust 侧没有对应入口）。
pub(crate) fn patch_config(
    base: &SystemPromptConfig,
    value: &JsonValue,
) -> Result<SystemPromptConfig, CordisError> {
    let object = match value {
        JsonValue::Null => return Ok(base.clone()),
        JsonValue::Object(object) => object,
        _ => return Err(config_error("the config must be an object")),
    };
    let include_harness_identity = bool_field(
        object,
        "includeHarnessIdentity",
        base.include_harness_identity,
    )?;
    let include_runtime_context = bool_field(
        object,
        "includeRuntimeContext",
        base.include_runtime_context,
    )?;
    let persona_prefix = string_field(object, "personaPrefix", base.persona_prefix.clone())?;
    let persona_suffix = string_field(object, "personaSuffix", base.persona_suffix.clone())?;
    let tool_order = match object.get("toolOrder") {
        None => base.tool_order.clone(),
        Some(JsonValue::Null) => None,
        Some(JsonValue::Array(items)) => {
            let mut names = Vec::with_capacity(items.len());
            for item in items {
                let Some(name) = item.as_str() else {
                    return Err(config_error("\"toolOrder\" must be an array of strings"));
                };
                names.push(name.to_string());
            }
            Some(names)
        }
        Some(_) => return Err(config_error("\"toolOrder\" must be an array of strings")),
    };
    Ok(SystemPromptConfig {
        include_harness_identity,
        include_runtime_context,
        persona_prefix,
        persona_suffix,
        tool_order,
    })
}

/// 可更新的配置载体（方案 §4.4 ⑧）：当前配置 + 上次读到的 `toolOrder` 值与上次有效顺序 + 告警计数。
#[derive(Debug, Default)]
struct PromptSettings {
    current: SystemPromptConfig,
    accepted_tool_order: AcceptedToolOrder,
    tool_order_warnings: u64,
}

/// 上次读到的 `toolOrder` 配置值（合法或非法都记）与上次有效顺序（值比较 ⇒ 同一个非法值只告警一次）。
#[derive(Debug, Clone, Default)]
struct AcceptedToolOrder {
    configured: Option<Vec<String>>,
    order: Option<Vec<String>>,
}

/// 装配 / 刷新 / 配置 / 写入的计数（`diagnostics` 的装配面；写入三项由 T5 的 `system_updates` 累加）。
#[derive(Debug, Default)]
struct AssemblyCounters {
    assemblies: Cell<u64>,
    refreshes: Cell<u64>,
    writes: Cell<u64>,
    rebuilds: Cell<u64>,
    retirements: Cell<u64>,
    config_updates: Cell<u64>,
}

/// 第 3 步的待排序段：注册定义（或合成的退役定义）+ 是否退役。
struct PendingSection {
    section: PromptSection,
    retire: bool,
}

impl SystemPrompt {
    /// 带配置的构造入口（T3 追加；**不改** T2 的最小构造 [`SystemPrompt::new`]）：校验 `toolOrder` 形状，
    /// 并在 `ctx` 上注册三个内建段（`harness:identity` / `deployment:persona-prefix` /
    /// `deployment:persona-suffix`，归属调用方 `ctx` 的 fiber ⇒ 卸载一起走）。
    ///
    /// # Errors
    ///
    /// [PromptFault::ToolOrderDuplicate] / [PromptFault::ToolOrderMissingRest]（初始 `toolOrder` 形状错，
    /// 插件把它转成 `plugin.invalid`）；[PromptFault::Invariant]（内建段注册门拒绝）。
    pub fn new_with_config(
        ctx: &Context,
        config: SystemPromptConfig,
    ) -> Result<Rc<Self>, PromptFault> {
        let validated = validate_tool_order(config.tool_order.as_deref())?;
        let settings = Rc::new(RefCell::new(PromptSettings {
            accepted_tool_order: AcceptedToolOrder {
                configured: config.tool_order.clone(),
                order: validated,
            },
            current: config,
            tool_order_warnings: 0,
        }));
        let service = Rc::new(Self {
            layers: Rc::new(RefCell::new(PromptLayers::new())),
            retained: Rc::new(RefCell::new(RetainedSources::new())),
            hooks: Rc::new(PromptHookChain::new(ctx.logger("system-prompt"))),
            next_id: Rc::new(Cell::new(1)),
            ctx: ctx.clone(),
            settings: Rc::clone(&settings),
            admission: Rc::new(RefCell::new(None)),
            counters: Rc::new(AssemblyCounters::default()),
            logger: ctx.logger("system-prompt"),
        });
        // 三个内建段：文本每次装配读配置当前值（关掉 identity ⇒ 文本变空 ⇒ 已提交会话收到退役通知）。
        let identity = Rc::clone(&settings);
        service.section(
            ctx,
            PromptSection::new(
                HARNESS_IDENTITY_SECTION,
                PromptSectionOrder::HarnessIdentity.order(),
                SectionText::Dynamic(Rc::new(move |_context: &AssembleContext| {
                    if identity.borrow().current.include_harness_identity {
                        HARNESS_IDENTITY_TEXT.to_string()
                    } else {
                        String::new()
                    }
                })),
            ),
        )?;
        let prefix = Rc::clone(&settings);
        service.section(
            ctx,
            PromptSection::new(
                PERSONA_PREFIX_SECTION,
                PromptSectionOrder::DeploymentPersonaPrefix.order(),
                SectionText::Dynamic(Rc::new(move |_context: &AssembleContext| {
                    prefix.borrow().current.persona_prefix.clone()
                })),
            ),
        )?;
        let suffix = Rc::clone(&settings);
        service.section(
            ctx,
            PromptSection::new(
                PERSONA_SUFFIX_SECTION,
                PromptSectionOrder::DeploymentPersonaSuffix.order(),
                SectionText::Dynamic(Rc::new(move |_context: &AssembleContext| {
                    suffix.borrow().current.persona_suffix.clone()
                })),
            ),
        )?;
        Ok(service)
    }

    /// 挂上 `systemSections` 投影句柄（**插件接缝**，`pub(crate)`：[`SystemPromptPlugin`] 在投影注册成功
    /// 之后调 —— 投影注册失败就不会走到这里，服务也就不会被 `provide`）。
    ///
    /// 装配带会话时靠它读已提交状态；用 [`SystemPrompt::new`] / [`SystemPrompt::new_with_config`] 直接
    /// 构造而不挂句柄时，**无会话装配照常**，带会话装配回 `PromptFault::Session(session.data_unavailable)`
    /// （见 [`SystemPrompt::assemble`] 的 `# Errors`）。
    pub(crate) fn attach_admission(&self, handle: Rc<ProjectionHandle<SectionAdmissions>>) {
        *self.admission.borrow_mut() = Some(handle);
    }

    /// 当前配置快照（方案 §4.4 ⑧；`config()` 读的是 `update_config` 之后的值，不触碰 fiber）。
    pub fn config(&self) -> SystemPromptConfig {
        self.settings.borrow().current.clone()
    }

    /// 更新配置（运行期，每次装配读当前值；**不重挂载**、不发 `system-prompt/change`，账本 E7）。
    ///
    /// 局部更新：只覆盖 JSON 里**出现**的字段，没给的字段保持当前值（照上游 volatile 字段逐项更新的口径）；
    /// `toolOrder: null` 清成「无配置顺序」。`toolOrder` 不合法**不是**错误：下一次装配只 warn 一次并沿用
    /// 上次有效顺序（`update_config` 仍回 `Ok`）；形状（类型）错 ⇒ `plugin.invalid`（失败不改配置）。
    ///
    /// # Errors
    ///
    /// `cordis_core::ErrorCode::PluginInvalid`：字段类型不对。
    pub fn update_config(&self, value: &JsonValue) -> Result<(), CordisError> {
        let base = self.settings.borrow().current.clone();
        let next = patch_config(&base, value)?;
        self.settings.borrow_mut().current = next;
        let updates = self.counters.config_updates.get();
        self.counters.config_updates.set(updates + 1);
        Ok(())
    }

    /// 当前的 `toolOrder` 有效顺序（方案 §4.4 ⑧）：当前配置值 == 上次读到的值 ⇒ 直接用上次有效顺序；
    /// 否则 `validate_tool_order` 成功就换新、失败就 warn 一次并沿用上次有效顺序，然后记下这次读到的值
    /// （**值比较**，同一个非法值不会被重复告警）。
    fn tool_order(&self) -> Option<Vec<String>> {
        let configured = self.settings.borrow().current.tool_order.clone();
        {
            let settings = self.settings.borrow();
            if settings.accepted_tool_order.configured == configured {
                return settings.accepted_tool_order.order.clone();
            }
        }
        match validate_tool_order(configured.as_deref()) {
            Ok(order) => {
                let mut settings = self.settings.borrow_mut();
                settings.accepted_tool_order = AcceptedToolOrder {
                    configured,
                    order: order.clone(),
                };
                order
            }
            Err(fault) => {
                self.logger.warn(format!(
                    "toolOrder update ignored, the running order stays: {fault}"
                ));
                let mut settings = self.settings.borrow_mut();
                settings.tool_order_warnings += 1;
                let order = settings.accepted_tool_order.order.clone();
                settings.accepted_tool_order = AcceptedToolOrder {
                    configured,
                    order: order.clone(),
                };
                order
            }
        }
    }

    /// 读一次已提交状态（投影 `systemSections`：`state_of` 在 waterfall 之前读；失败保留 `DshError` 原码）。
    ///
    /// 还没挂投影句柄（服务不经 [`SystemPromptPlugin`] 直接构造，或插件 apply 还没走到注册投影那一步）
    /// ⇒ [`PromptFault::Session`] 包 `session.data_unavailable`
    /// （`system-prompt: the "systemSections" projection is not registered; …`）；句柄在、但投影 `apply`
    /// 失败 ⇒ 内层 `DshError` 原码（如 `session.log_corrupt`）原样带着走。
    fn admission_state(&self, session: &Session) -> Result<SectionAdmissions, PromptFault> {
        let handle = self.admission.borrow().clone().ok_or_else(|| {
            PromptFault::Session(DshError::new(
                ErrorCode::DataUnavailable,
                "system-prompt: the \"systemSections\" projection is not registered; assembling with a session requires SystemPromptPlugin",
            ))
        })?;
        let view = session.readonly_view();
        handle
            .state_of(&*view)
            .map(|state| (*state).clone())
            .map_err(PromptFault::Session)
    }

    /// 第 1 步的保留表快照（名字 + 最后观察到的定义；第三个清理点：会话已不在 `sessions` ⇒ 删条目）。
    fn retained_snapshot(&self, session: Option<&Rc<Session>>) -> Vec<(String, RetainedSource)> {
        let Some(session) = session else {
            return Vec::new();
        };
        if let Some(sessions) = self.ctx.get(&SESSIONS) {
            if sessions.get(session.id()).is_none() {
                let _ = self.retained.borrow_mut().forget_session(session.id());
            }
        }
        let retained = self.retained.borrow();
        retained
            .names(session.id())
            .into_iter()
            .filter_map(|name| {
                retained
                    .get(session.id(), &name)
                    .map(|entry| (name, entry.clone()))
            })
            .collect()
    }

    /// 第 3 步：把本次可见的每个名字的有效定义记进保留表（覆盖旧的）。
    fn record_visible_sections(&self, session: &Session, pending: &[PendingSection]) {
        let mut retained = self.retained.borrow_mut();
        for entry in pending {
            let observed_at = retained
                .get(session.id(), &entry.section.name)
                .map_or(1, |existing| existing.observed_at + 1);
            retained.record(
                session.id(),
                entry.section.name.clone(),
                entry.section.clone(),
                observed_at,
            );
        }
    }

    /// 装配（方案 §6.5 的 10 步；同步；**装配期间不持任何 `RefMut`** —— 收集阶段全部做快照）。
    ///
    /// 没有会话时 `rendered` 为空、`session: None`，第 10 步只做「重排 + 恢复 + 过滤」。
    ///
    /// # Errors
    ///
    /// [PromptFault::Session]（第 1 步读已提交状态失败：投影 `apply` 抛错时保留内层 `DshError` 原码；
    /// **投影句柄还没挂**（服务不经 [`SystemPromptPlugin`] 直接构造却带会话装配）⇒ 内层
    /// `session.data_unavailable`，消息点名 `systemSections` —— 这是 Rust 侧新增的失败路径，方案 §6.10
    /// 的 `assemble` 失败表未记，T7 补记）/ [PromptFault::MultipleComplete]（第 7 步）/
    /// [PromptFault::ReservedToolName] / [PromptFault::ToolOrderUnknown]（第 8 步）/
    /// 监听者的 `PromptFault` 与 `Invariant`（第 9 步）/ 插值四类 / [PromptFault::EmptySectionName] /
    /// [PromptFault::DuplicateSection]（第 10 步）。
    pub fn assemble(&self, context: &AssembleContext) -> Result<PromptAssembly, PromptFault> {
        let scope = context.scope();

        // ---- 第 1 步：捕获会话 / 已提交状态（waterfall 之前）/ 保留表 ----
        let session = context.session().cloned();
        let committed = match &session {
            Some(session) => Some(self.admission_state(session)?),
            None => None,
        };
        let retained_entries = self.retained_snapshot(session.as_ref());

        // ---- 第 2 步：收集可见层（全部做快照，之后不持任何 RefMut）----
        let (
            visible_sections,
            visible_contexts,
            variable_bindings,
            tool_providers,
            suppressed_by_layers,
        ) = {
            let layers = self.layers.borrow();
            (
                layers.collect_sections(scope),
                layers.collect_contexts(scope),
                layers.collect_variables(scope),
                layers.collect_tool_providers(scope),
                layers.suppressed(scope),
            )
        };

        // ---- 第 3 步：退役判定（合成 retire 段；没提交过的名字只从保留表删）----
        let mut pending: Vec<PendingSection> = visible_sections
            .into_iter()
            .map(|section| PendingSection {
                section,
                retire: false,
            })
            .collect();
        if let (Some(session), Some(committed)) = (&session, &committed) {
            self.record_visible_sections(session, &pending);
            let admitted: HashSet<&str> = committed
                .sections
                .iter()
                .map(|section| section.name.as_str())
                .collect();
            let visible_names: HashSet<String> = pending
                .iter()
                .map(|entry| entry.section.name.clone())
                .collect();
            for (name, entry) in &retained_entries {
                if visible_names.contains(name.as_str()) {
                    continue;
                }
                if admitted.contains(name.as_str()) {
                    let definition = &entry.definition;
                    let notice = definition
                        .retirement
                        .clone()
                        .unwrap_or_else(|| section_retired_notice(name));
                    pending.push(PendingSection {
                        section: PromptSection {
                            name: name.clone(),
                            order: definition.order,
                            text: SectionText::Static(notice),
                            interpolate: false,
                            complete: false,
                            replacement: None,
                            retirement: None,
                        },
                        retire: true,
                    });
                }
                let _ = self.retained.borrow_mut().remove(session.id(), name);
            }
        }

        // ---- 第 4 步：变量取值（按可见层序；同名后写覆盖值、键位不动）----
        let variables = {
            let mut variables = PromptVariables::new();
            for (name, provider) in &variable_bindings {
                variables.insert(name.clone(), provider(context));
            }
            variables
        };

        // ---- 第 5 步：context 合并（第 2 步已按可见层合并）+ 抑制 + 按 order 升序 ----
        let include_runtime_context = self.settings.borrow().current.include_runtime_context;
        let runtime_context_suppressed = !include_runtime_context || suppressed_by_layers;
        let required_names: HashSet<String> = visible_contexts
            .iter()
            .filter(|entry| entry.required)
            .map(|entry| entry.name.clone())
            .collect();
        let mut context_defs: Vec<PromptContext> = visible_contexts
            .into_iter()
            .filter(|entry| !runtime_context_suppressed || entry.required)
            .collect();
        context_defs.sort_by(|left, right| left.order.total_cmp(&right.order));

        // ---- 第 6 步：工具声明收集（provider 列表已快照）+ knownNames + 派生 `guidance` 段 ----
        let mut collected: Vec<ToolSchema> = Vec::new();
        let mut known_names: HashSet<String> = HashSet::new();
        for provider in &tool_providers {
            let ToolProviderResult {
                schemas,
                known_names: declared,
            } = provider(context);
            let accepted = declared
                .unwrap_or_else(|| schemas.iter().map(|schema| schema.name.clone()).collect());
            known_names.extend(accepted);
            collected.extend(schemas);
        }
        // T4 的桥：从可见工具定义派生 `guidance` 段（显式同名 `section()` 赢；TOOLS 不可解析 ⇒ 空）。
        let explicit_names: HashSet<String> = pending
            .iter()
            .filter(|entry| !entry.retire)
            .map(|entry| entry.section.name.clone())
            .collect();
        let derived = tools_bridge::guidance_sections(&self.ctx, context, &explicit_names)?;
        if !derived.is_empty() {
            // 同名退役条目让位给新的派生段（工具仍可见 ⇒ 不该退役），并把有效定义记进保留表
            // （下一次工具消失时按它的 `retirement` 给通知，账本 E4）。
            let derived_names: HashSet<&str> = derived
                .iter()
                .map(|section| section.name.as_str())
                .collect();
            pending.retain(|entry| {
                !(entry.retire && derived_names.contains(entry.section.name.as_str()))
            });
            if let Some(session) = &session {
                let records: Vec<PendingSection> = derived
                    .iter()
                    .map(|section| PendingSection {
                        section: section.clone(),
                        retire: false,
                    })
                    .collect();
                self.record_visible_sections(session, &records);
            }
            pending.extend(derived.into_iter().map(|section| PendingSection {
                section,
                retire: false,
            }));
        }

        // ---- 第 7 步：段排序（order + 码元名序）+ complete 互斥 + 段文本求值 ----
        pending.sort_by(|left, right| {
            compare_section_order(
                left.section.order,
                &left.section.name,
                right.section.order,
                &right.section.name,
            )
        });
        let complete_names: Vec<String> = pending
            .iter()
            .filter(|entry| entry.section.complete)
            .map(|entry| entry.section.name.clone())
            .collect();
        if complete_names.len() > 1 {
            return Err(PromptFault::MultipleComplete {
                names: complete_names,
            });
        }
        let mut sections: Vec<AssembledSection> = Vec::with_capacity(pending.len());
        let mut complete_section: Option<AssembledSection> = None;
        for entry in pending {
            let definition = entry.section;
            let assembled = AssembledSection {
                name: definition.name.clone(),
                order: definition.order,
                text: definition.text.evaluate(context),
                interpolate: definition.interpolate,
                complete: definition.complete,
                replacement: definition.replacement.clone(),
                retire: entry.retire,
            };
            if assembled.complete {
                complete_section = Some(assembled.clone());
            }
            sections.push(assembled);
        }

        // ---- 第 8 步：`order_tools`（`toolOrder` 判据；形状错在加载期已挡）----
        let configured_order = self.tool_order();
        let tools = order_tools(collected, configured_order.as_deref(), &known_names)?;

        // context 文本求值（照上游：在工具收集与排序之后、waterfall 之前；被抑制的可选 context 不求值）。
        let contexts: Vec<AssembledContext> = context_defs
            .iter()
            .map(|definition| resolve_context(definition, context))
            .collect();

        // ---- 第 9 步：waterfall（同步；改不动 `tools`）----
        let presentation = PromptPresentation {
            sections,
            contexts,
            variables,
        };
        let transformed = self.hooks.assemble(presentation, context)?;

        // ---- 第 10 步：重排 + complete 恢复 + 抑制过滤 + 渲染成 RenderedSection ----
        let mut final_sections = transformed.sections;
        final_sections.sort_by(|left, right| {
            compare_section_order(left.order, &left.name, right.order, &right.name)
        });
        if let Some(complete) = complete_section {
            // waterfall 改不到生效的 complete 段：恢复成唯一段。
            final_sections = vec![complete];
        }
        let mut final_contexts = transformed.contexts;
        if runtime_context_suppressed {
            final_contexts.retain(|entry| required_names.contains(&entry.name));
        }
        let variables = transformed.variables;
        let assembly = match session {
            Some(session) => {
                let rendered: Vec<RenderedSection> = final_sections
                    .iter()
                    .map(|section| render_section(section, &variables))
                    .collect::<Result<_, PromptFault>>()?;
                assert_distinct_sections(&rendered)?;
                PromptAssembly {
                    sections: final_sections,
                    contexts: final_contexts,
                    variables,
                    tools,
                    session: Some(session),
                    rendered: Rc::from(rendered),
                }
            }
            None => PromptAssembly {
                sections: final_sections,
                contexts: final_contexts,
                variables,
                tools,
                session: None,
                rendered: Rc::from(Vec::<RenderedSection>::new()),
            },
        };
        let assemblies = self.counters.assemblies.get();
        self.counters.assemblies.set(assemblies + 1);
        Ok(assembly)
    }

    /// 刷新已接受的装配里的 runtime context（方案 §6.7 的六步；**不会失败**）。
    ///
    /// 重读已注册 context、保留 waterfall 自己加的、按当前抑制丢掉可选 context、把缺的 required 按 order
    /// 相对位置插回；`sections` / `tools` / `variables` / `rendered` / `session` **原样保留**
    /// （不重跑 provider、不重跑 waterfall）。
    pub fn refresh_context(
        &self,
        assembly: &PromptAssembly,
        context: &AssembleContext,
    ) -> PromptAssembly {
        let scope = context.scope();
        let (providers, suppressed_by_layers) = {
            let layers = self.layers.borrow();
            (layers.collect_contexts(scope), layers.suppressed(scope))
        };
        let include_runtime_context = self.settings.borrow().current.include_runtime_context;
        let suppressed = !include_runtime_context || suppressed_by_layers;
        let mut required: Vec<PromptContext> = providers
            .iter()
            .filter(|entry| entry.required)
            .cloned()
            .collect();
        let mut contexts: Vec<AssembledContext> = Vec::new();
        for accepted in &assembly.contexts {
            let provider = providers.iter().find(|entry| entry.name == accepted.name);
            required.retain(|entry| entry.name != accepted.name);
            if suppressed && !provider.is_some_and(|entry| entry.required) {
                continue;
            }
            match provider {
                Some(provider) => contexts.push(resolve_context(provider, context)),
                None => contexts.push(accepted.clone()),
            }
        }
        for provider in required {
            let index = contexts.iter().position(|entry| {
                providers
                    .iter()
                    .find(|registered| registered.name == entry.name)
                    .is_some_and(|registered| registered.order > provider.order)
            });
            let resolved = resolve_context(&provider, context);
            match index {
                Some(index) => contexts.insert(index, resolved),
                None => contexts.push(resolved),
            }
        }
        let refreshes = self.counters.refreshes.get();
        self.counters.refreshes.set(refreshes + 1);
        PromptAssembly {
            contexts,
            ..assembly.clone()
        }
    }
}

// =====================================================================================
// T5 追加：写入口径（`system_updates`，方案 §6.9 第三层 / §7.2–§7.7；账本 P104-B20–B24 / B28）
// =====================================================================================

impl SystemPrompt {
    /// 把一份装配的 `rendered` 映射成要写进日志的 `system/message`（方案 §6.9 第三层；同步）。
    ///
    /// 先读**当前**已提交状态（`state_of`，这是「推迟到提交时读」的全部内容）；`retry && !needs_rebuild`
    /// ⇒ 空（§7.7：重试没有待办就不重复写）；否则把 `assemble_system_admission` 的第一层判定映射成写：
    ///
    /// - `Append { messages }`：每条 `{ message, intent: SurfaceIntent::append() }`。`messages` 为空且
    ///   `surface.nodes` 为空 ⇒ **一条空 head 预留**（`content: []`、`source.sections: []`）；表面已有
    ///   节点（看 `nodes` 全部节点，不是 `system_nodes`）⇒ `[]` 不写；
    /// - `Rebuild { message }`：先给 `system_nodes` 里**除 head 外**的每个**非空**节点写一条「替换成空」
    ///   （`content: []`、`sections: []`），**最后**写 head（没有 head ⇒ `append()`；有 ⇒ 替换 head 那一个
    ///   节点）—— 先清尾再落 head，中断后重做只补剩下的；已空节点不重写。
    ///
    /// 没有会话的装配 ⇒ `[]`（`rendered` 为空，不读状态、不写）。三个计数由本方法累加：
    /// `writes` = 本次返回的写条数（含空 head 与 rebuild 的清尾 / head）；`rebuilds` = 走了 rebuild
    /// 分支的次数；`retirements` = 返回消息里**写出**的退役记录条数（`source.sections` 的 `retired`
    /// 记录；rebuild 不带通知、不计）。
    ///
    /// # Errors
    ///
    /// [PromptFault::Session]：读已提交状态（投影 `apply` 抛错时保留内层 `DshError` 原码；投影句柄没挂 ⇒
    /// 内层 `session.data_unavailable`）或读表面视图（`session.projection_removed`）失败。
    pub fn system_updates(
        &self,
        assembly: &PromptAssembly,
        retry: bool,
    ) -> Result<Vec<SystemUpdate>, PromptFault> {
        let Some(session) = assembly.session.clone() else {
            return Ok(Vec::new());
        };
        let state = self.admission_state(&session)?;
        if retry && !state.needs_rebuild {
            return Ok(Vec::new());
        }
        let updates: Vec<SystemUpdate> = match assemble_system_admission(&state, &assembly.rendered)
        {
            SystemAdmission::Append { messages } => {
                let writes = if messages.is_empty() {
                    let surface = session.surface().map_err(PromptFault::Session)?;
                    if surface.nodes.is_empty() {
                        vec![empty_system_message()]
                    } else {
                        Vec::new()
                    }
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
                let surface = session.surface().map_err(PromptFault::Session)?;
                let mut writes = Vec::new();
                for node in surface.system_nodes.iter().skip(1) {
                    if node.is_empty {
                        continue;
                    }
                    writes.push(SystemUpdate {
                        message: empty_system_message(),
                        intent: SurfaceIntent::replace(node.seq, node.seq, vec![node.seq]),
                    });
                }
                let intent = match surface.system_nodes.first() {
                    Some(head) => SurfaceIntent::replace(head.seq, head.seq, vec![head.seq]),
                    None => SurfaceIntent::append(),
                };
                writes.push(SystemUpdate { message, intent });
                let rebuilds = self.counters.rebuilds.get();
                self.counters.rebuilds.set(rebuilds + 1);
                writes
            }
        };
        let writes = self.counters.writes.get() + updates.len() as u64;
        self.counters.writes.set(writes);
        let retirements: u64 = updates
            .iter()
            .map(|update| count_retirements(&update.message))
            .sum();
        if retirements > 0 {
            let total = self.counters.retirements.get() + retirements;
            self.counters.retirements.set(total);
        }
        Ok(updates)
    }
}

/// 一条消息的 `source.sections` 里写出了多少条 `retired` 记录（只数写出去的；消息由本模块构造，解码恒成功）。
fn count_retirements(message: &Message) -> u64 {
    let Ok(Some(source)) = SystemPromptSource::from_message(message) else {
        return 0;
    };
    source
        .sections
        .unwrap_or_default()
        .iter()
        .filter(|record| matches!(record, SectionState::Retired { .. }))
        .count() as u64
}

/// `system-prompt` 插件（方案 §6.3）：`type Config = Value`；`inject = [sessionProjections]`。
///
/// `apply` 的顺序（写死）：① [SystemPromptConfig::from_value]（形状错 ⇒ `plugin.invalid`）；②
/// [SystemPrompt::new_with_config]（非法初始 `toolOrder` ⇒ `plugin.invalid`，消息带 `PromptFault` 文案）；
/// ③ 注册 `systemSections` 投影（effect 归属本插件 ⇒ 卸载即摘）；④ `ctx.provide(SYSTEM_PROMPT, service)`
/// —— **服务只在投影注册成功之后才 provide**；⑤ 工具桥的内置 provider 归 T4（本卡只留接入点）。
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemPromptPlugin;

impl Plugin for SystemPromptPlugin {
    type Config = JsonValue;

    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn inject(&self) -> Inject {
        Inject::of(&["sessionProjections"])
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        config: JsonValue,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            // ① 解析配置（形状错 ⇒ plugin.invalid）。
            let config = SystemPromptConfig::from_value(&config)?;
            // ② 建服务（非法初始 toolOrder ⇒ plugin.invalid，消息带 PromptFault 文案）。
            let service = SystemPrompt::new_with_config(&ctx, config).map_err(config_error)?;
            // ③ 注册 systemSections 投影（失败 ⇒ 服务不 provide）。
            let projections = ctx.get(&SESSION_PROJECTIONS).ok_or_else(|| {
                CordisError::new(
                    cordis_core::ErrorCode::PluginInvalid,
                    "system-prompt: the \"sessionProjections\" service is not mounted",
                )
            })?;
            let handle = projections
                .register(&ctx, section_admissions_definition())
                .map_err(|err| {
                    CordisError::new(
                        cordis_core::ErrorCode::PluginInvalid,
                        format!(
                            "system-prompt: cannot register the \"systemSections\" projection: {err}"
                        ),
                    )
                })?;
            service.attach_admission(Rc::new(handle));
            // 服务卸载时整表清空保留表（方案 ⑥ 的第一处清理）。
            let retained = Rc::clone(&service.retained);
            ctx.effect("system-prompt.lifetime", move |_scope| {
                Ok(Disposer::from_fn(move || retained.borrow_mut().clear()))
            })?;
            // ④ 投影注册成功之后才 provide。
            let provider = tools_bridge::builtin_provider(&ctx);
            ctx.provide(SYSTEM_PROMPT, Rc::clone(&service))?;
            // ⑤ 内置 tool provider（T4 的桥）：**仅当 `TOOLS` 可解析时**注册；解析不到就什么都不注册
            // （装配出空工具集、不报错，方案 §4.4 ③ / §6.6）。
            if let Some(provider) = provider {
                service.tools(&ctx, provider).map_err(|fault| {
                    CordisError::new(
                        cordis_core::ErrorCode::PluginInvalid,
                        format!(
                            "system-prompt: cannot register the built-in tool provider: {fault}"
                        ),
                    )
                })?;
            }
            Ok(())
        })
    }
}

/// 配置错误（`system-prompt: invalid config: …`，码 `plugin.invalid`；方案 §4.4 ⑧）。
fn config_error(detail: impl fmt::Display) -> CordisError {
    CordisError::new(
        cordis_core::ErrorCode::PluginInvalid,
        format!("system-prompt: invalid config: {detail}"),
    )
}

/// 读一个布尔字段（缺失 ⇒ 默认值；不是布尔 ⇒ `plugin.invalid`）。
fn bool_field(
    object: &JsonMap<String, JsonValue>,
    key: &str,
    default: bool,
) -> Result<bool, CordisError> {
    match object.get(key) {
        None => Ok(default),
        Some(JsonValue::Bool(value)) => Ok(*value),
        Some(_) => Err(config_error(format!("\"{key}\" must be a boolean"))),
    }
}

/// 读一个字符串字段（缺失 ⇒ 默认值；不是字符串 ⇒ `plugin.invalid`）。
fn string_field(
    object: &JsonMap<String, JsonValue>,
    key: &str,
    default: String,
) -> Result<String, CordisError> {
    match object.get(key) {
        None => Ok(default),
        Some(JsonValue::String(value)) => Ok(value.clone()),
        Some(_) => Err(config_error(format!("\"{key}\" must be a string"))),
    }
}

/// 求值一个 context 定义（装配与刷新共用；文本已求值、未插值）。
fn resolve_context(definition: &PromptContext, context: &AssembleContext) -> AssembledContext {
    AssembledContext {
        name: definition.name.clone(),
        text: definition.text.evaluate(context),
        interpolate: definition.interpolate,
    }
}

/// 第 10 步：把一个已求值的段渲染成准入输入（插值 → trim；`replacement` 也 trim）。
fn render_section(
    section: &AssembledSection,
    variables: &PromptVariables,
) -> Result<RenderedSection, PromptFault> {
    let text = if section.interpolate {
        interpolate(
            &section.text,
            variables,
            &PromptOwner::section(&section.name),
        )?
    } else {
        section.text.clone()
    };
    let trimmed = text.trim().to_string();
    if section.retire {
        Ok(RenderedSection::Retired {
            name: section.name.clone(),
            order: section.order,
            notice: trimmed,
            complete: section.complete,
        })
    } else {
        Ok(RenderedSection::Active {
            name: section.name.clone(),
            order: section.order,
            text: trimmed,
            replacement: section
                .replacement
                .as_deref()
                .map(|notice| notice.trim().to_string()),
            complete: section.complete,
        })
    }
}
