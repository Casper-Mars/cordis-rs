//! `ctx.systemPrompt` 服务的注册面（方案 §4.1 / §6.2 / §6.3；账本 P104-B1 / B7 / B8 / B13 / B19）。
//!
//! 本卡（T2）只落**注册表面**：五个注册入口（[`SystemPrompt::section`] / [`SystemPrompt::context`] /
//! [`SystemPrompt::suppress_runtime_context`] / [`SystemPrompt::tools`] / [`SystemPrompt::variable`]）、
//! 两个监听入口（[`SystemPrompt::on_assemble`] / [`SystemPrompt::on_change`]）、精确幂等 disposer、
//! 失败不留痕、空层 prune、[`SYSTEM_PROMPT`] 键、[`PLUGIN_NAME`] 与 [`SystemPrompt::diagnostics`]。
//! 数据在 [`PromptLayers`] / [`RetainedSources`] /
//! [`PromptHookChain`] 三块里，判定规则（有限 order / 重名 / 变量名 / 同名遮蔽 / 抑制判据）在
//! [`crate::system_prompt::layers`]；本文件只做三件事 —— `scope_of(ctx)` 取调用方作用域、把注册委托给
//! 那几块、用 `ctx.effect` 管生命周期（卸载即摘）。
//!
//! **Rust 侧签名与方案 §6.3 的差别（照实说）**：方案 §6.3 的签名是从上游 `Service`（per-context
//! proxy）抄的形；Rust 侧没有这个 proxy，所以五个注册入口与两个监听入口各多一个 `ctx: &Context`
//! 参数 —— 作用域（`scope_of(ctx)`）与 effect 归属（`ctx.effect`，卸载即摘）都从调用方 ctx 取
//! （P1-05 的 `tools/service.rs` 同一条先例）；`diagnostics` / `forget_session` 不带 ctx。
//!
//! **跨卡接缝**：装配（`assemble`）/ 刷新（`refresh_context`）/ 写入（`system_updates`）/ 配置
//! （`SystemPromptConfig` / `update_config`）/ 三个内建段 / `SystemPromptPlugin` 由 T3 在同一文件追加；
//! 本卡**不预埋**配置字段、内建段、装配相关字段。[`SYSTEM_PROMPT`] 与 [`PLUGIN_NAME`] 在本卡定形；
//! 构造入口 [`SystemPrompt::new`] 是本卡的最小形（无配置、无内建段）—— T3 加配置时在同一 impl 追加
//! 带配置的入口并委托它，不改本方法。
//!
//! **监听者失败（E9）**：`system-prompt/change` 的监听者 panic 被兜成一条 warn、贡献**不回滚**
//! （见 [`crate::system_prompt::hooks::PromptHookChain::change`]）。

use std::cell::{Cell, RefCell};
use std::fmt;
use std::rc::Rc;

use cordis_core::{Context, CordisError, Disposer, ServiceKey};

use crate::scope::scope_of;
use crate::session::SessionId;
use crate::system_prompt::fault::PromptFault;
use crate::system_prompt::hooks::{AssembleListener, ChangeListener, PromptHookChain};
use crate::system_prompt::layers::{PromptLayers, RetainedSources, ToolProvider, VariableProvider};
use crate::system_prompt::values::{PromptContext, PromptSection};

/// 服务键：`systemPrompt`（方案 §6.3；标量名 `systemPrompt`）。
pub const SYSTEM_PROMPT: ServiceKey<SystemPrompt> = ServiceKey::new("systemPrompt");

/// 插件名（`Plugin::name` 的唯一来源；插件本体的 `apply` 归 T3）。
pub const PLUGIN_NAME: &str = "system-prompt";

/// 服务诊断快照（方案 §11 的字段表）。
///
/// 本卡（T2）落全部字段并填注册面能报的那几项：五类注册合计（`sections` / `contexts` /
/// `suppressors` / `tool_providers` / `variables`）、`scoped_layers`（释放后回 0）、
/// `assemble_listeners` / `change_listeners`、`session_tables`。装配 / 写入 / 配置的计数
/// （`assemblies` / `refreshes` / `writes` / `rebuilds` / `retirements` /
/// `tool_order_warnings` / `config_updates`）本卡恒 0，T3 起累加。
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
    /// `system_updates` 产出的写条数（T3 起累加）。
    pub writes: u64,
    /// 走了 rebuild 的次数（T3 起累加）。
    pub rebuilds: u64,
    /// 写出的退役条数（T3 起累加）。
    pub retirements: u64,
    /// 保留表的会话张数（`forget_session` 后会掉）。
    pub session_tables: usize,
    /// 「`toolOrder` 更新被忽略」的告警次数（T3 起累加）。
    pub tool_order_warnings: u64,
    /// `update_config` 成功次数（T3 起累加）。
    pub config_updates: u64,
}

/// `ctx.systemPrompt` 服务（方案 §6.3 的门面；本卡只落注册面与诊断）。
///
/// 方法表（本卡 8 个入口 + 2 个查询）：
///
/// | 方法 | 作用 |
/// |---|---|
/// | `section` / `context` / `suppress_runtime_context` / `tools` / `variable` | 往调用方作用域层注册贡献（`ctx.effect`，卸载即摘，回精确幂等 disposer） |
/// | `on_assemble` / `on_change` | 挂两个事件的监听者（`ctx.effect`） |
/// | `forget_session` | 清掉一个会话的保留表条目（给 P1-06 在会话结束 / 删除时调） |
/// | `diagnostics` | 计数快照 |
pub struct SystemPrompt {
    layers: Rc<RefCell<PromptLayers>>,
    retained: Rc<RefCell<RetainedSources>>,
    hooks: Rc<PromptHookChain>,
    next_id: Rc<Cell<u64>>,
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
    /// T3 的插件会把配置 / 投影 / 内建段接在这个构造之后（同一 impl 追加带配置的入口）。
    pub fn new(ctx: &Context) -> Rc<Self> {
        Rc::new(Self {
            layers: Rc::new(RefCell::new(PromptLayers::new())),
            retained: Rc::new(RefCell::new(RetainedSources::new())),
            hooks: Rc::new(PromptHookChain::new(ctx.logger("system-prompt"))),
            next_id: Rc::new(Cell::new(1)),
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
            assemblies: 0,
            refreshes: 0,
            writes: 0,
            rebuilds: 0,
            retirements: 0,
            session_tables: self.retained.borrow().len(),
            tool_order_warnings: 0,
            config_updates: 0,
        }
    }
}

/// `ctx.effect` 的注册门拒绝（fiber 正在卸载）⇒ [PromptFault::Invariant]，消息**点名调用面**（方案 §5.6）。
fn effect_fault(call: &str, err: CordisError) -> PromptFault {
    PromptFault::invariant(format!("{call} registration failed: {err}"))
}
