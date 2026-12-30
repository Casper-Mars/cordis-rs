//! `ctx.tools` 服务（门面；方案 §6.3 / D-P1-05-21；账本 P105-B13 / B18 / B33）。
//!
//! [`ToolsService`] 是**门面**：数据在 [`ToolLayers`]（作用域层表）/ 根表 / 变更监听三块里，
//! 判定规则（谁能看见、谁该被拒、限制怎么编、根怎么解析）一律在 [`crate::tools::layers`] 与
//! [`crate::tools::registry`]；本文件只做两件事 —— `scope_of(ctx)` 取调用方作用域、把调用委托给
//! 那几块，并用 `ctx.effect` 管生命周期（卸载即摘）。
//!
//! **Rust 侧签名与方案 §6.3 的差别（照实说）**：方案 §6.3 的签名是从上游 `Service`（per-context
//! proxy：`ctx.tools` 自带调用方 ctx）抄的形。Rust 侧没有这个 proxy，所以 `register` / `include` /
//! `restrict` / `guard` / `set_root` / `on_change` 各多一个 `ctx: &Context` 参数 —— 作用域
//! （`scope_of(ctx)`）与 effect 归属（`ctx.effect`，卸载即摘）都从调用方 ctx 取，与方案 §6.3 正文
//! 「作用域取自调用方的 `scope_of(ctx)`」「注册走 `ctx.effect`」一致；`get` / `get_all` /
//! `diagnostics` 不带 ctx（调用方显式给 `Option<&ScopeKey>`）。
//!
//! **两层失败的关系**（方案 §5.5 / §6.3）：注册表 / 可见性面只产 [`CompositionFault`]；服务面统一回
//! [`ToolFault`]，其中 `ToolFault::Composition(f)` 就是「原样带着漏下去的组合失败」；没有活根回
//! `ToolFault::RegistryUnavailable`（码 `TOOL_REGISTRY_UNAVAILABLE`，上游 `ToolRegistryUnavailableError`）。
//!
//! **根**：`set_root` 按作用域（`None` = 无作用域那张）记一条选择；一个作用域只许一个活根（再设 ⇒
//! `ToolFault::Composition(CompositionFault::NotComposable)`）；根被选中时把「每个作用域看得见的注册」
//! 视图 `include` 进根；**卸载的根仍留在表里**（记成 `registry: None`），不落到别的根上去；
//! 没有活根时 `get` / `get_all` 回 `ToolFault::RegistryUnavailable`。本服务**不自动装根** —— 根由
//! `tool_registry_native`（或批次 2 的 PTC）的插件装。
//!
//! **`tools/change`**：注册 / 包含 / 限制 / 选根（含它们的退役）各发一次；监听抛错（panic）**只记一条
//! warn**、贡献仍在（不回滚，D-P1-05-13 / 账本 §10 例外 E8）；守卫不发（上游 guards 层无变更通知）。

use std::cell::{Cell, RefCell};
use std::fmt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::{Rc, Weak};

use cordis_core::{Context, CordisError, Disposer, LocalBoxFuture, Logger, Plugin, ServiceKey};
use serde_json::Value;

use crate::scope::{scope_chain_of, scope_of, ScopeKey};
use crate::tools::approval::{ApprovalPort, APPROVAL};
use crate::tools::batch::{CallExecutor, ToolBatchInput, ToolBatchResult};
use crate::tools::definition::ToolDefinition;
use crate::tools::execution::{
    StepDeclarations, ToolCallContext, ToolExecution, ToolGuardDenial, ToolRestriction,
};
use crate::tools::hooks::{ExecuteHook, HookChain, PostToolHook, PreToolHook, ToolResultObserver};
use crate::tools::layers::{resolve_tool_list, ToolGuard, ToolLayers, ToolNames};
use crate::tools::pipeline::{
    nested_execution_result, registry_unavailable_result, ScheduledTool, ToolExecutionPipeline,
    ToolExecutionSource,
};
use crate::tools::registry::ToolRegistry;
use crate::tools::result::{CompositionFault, ToolErrorCode, ToolFault, ToolOutcome};

/// 服务键：`tools`（P1-05 / T2 定形；标量名 `"tools"`）。
pub const TOOLS: ServiceKey<ToolsService> = ServiceKey::new("tools");

/// `diagnostics().hooks` 的下标：`tools/pre-execute`（T3 填）。
pub const HOOK_PRE_EXECUTE: usize = 0;
/// `diagnostics().hooks` 的下标：`tools/execute`（T3 填）。
pub const HOOK_EXECUTE: usize = 1;
/// `diagnostics().hooks` 的下标：`tools/post-execute`（T3 填）。
pub const HOOK_POST_EXECUTE: usize = 2;
/// `diagnostics().hooks` 的下标：`tools/result`（T3 填）。
pub const HOOK_RESULT: usize = 3;
/// `diagnostics().hooks` 的下标：`tools/change`（T2 起：变更监听的条数）。
pub const HOOK_CHANGE: usize = 4;

/// `tools/change` 的监听者（方案 §6.4 / §11）：贡献变化（注册 / 包含 / 限制 / 选根）时被通知。
///
/// 监听失败（panic）被隔离成一条 warn、**不回滚**那次贡献（D-P1-05-13）；监听里再挂监听只记一条
/// warn、不观察嵌套注册。
pub trait ToolChangeListener {
    /// 一次变化通知（没有载荷；上游 `tools/change` 是空载荷 emit）。
    fn on_change(&self);
}

/// 服务诊断计数（方案 §11 的表；与 `CheckpointDiagnostics` / `SessionsDiagnostics` 同形）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolsDiagnostics {
    /// 当前活着的注册数（含包含来的条目）。
    pub registrations: usize,
    /// 当前活着的包含数。
    pub includes: usize,
    /// 当前活着的限制数。
    pub restrictions: usize,
    /// 当前活着的守卫数。
    pub guards: usize,
    /// 五个事件各有多少钩子 / 监听（下标见 [`HOOK_PRE_EXECUTE`] … [`HOOK_CHANGE`]；卸载后应归零）。
    pub hooks: [usize; 5],
    /// 根表条数（活的 + 卸载后留下的空槽）。
    pub roots: usize,
    /// 走过的调用数（管线 T3 / T4 填）。
    pub executions: u64,
    /// 结果 `is_error` 的调用数（管线 T3 / T4 填）。
    pub failures: u64,
    /// 取消结算的调用数（两个码合计；管线 T3 / T4 填）。
    pub cancellations: u64,
    /// 超时结算的调用数（管线 T4 填）。
    pub timeouts: u64,
    /// 被策略 / 守卫 / 审批拒绝的调用数（管线 T3 填）。
    pub denials: u64,
}

/// 门面持有的共享层表 + 重入闸（`viewing`：读贡献时再读 `ctx.tools` ⇒ 包含成环）。
struct Shared {
    layers: RefCell<ToolLayers>,
    viewing: Cell<bool>,
}

/// `viewing` 的 RAII 守卫：离开作用域时复位（出错 / panic 路径都不留脏状态）。
struct ViewingGuard<'a> {
    flag: &'a Cell<bool>,
}

impl Drop for ViewingGuard<'_> {
    fn drop(&mut self) {
        self.flag.set(false);
    }
}

impl<'a> ViewingGuard<'a> {
    /// 读贡献的重入闸：已在读贡献时再读 ⇒ `Err(Cycle)`；否则占住这一轮（离开作用域自动复位）。
    fn enter(flag: &'a Cell<bool>) -> Result<Self, CompositionFault> {
        (!flag.get()).then_some(()).ok_or(CompositionFault::Cycle)?;
        flag.set(true);
        Ok(Self { flag })
    }
}

impl Shared {
    fn new() -> Self {
        Self {
            layers: RefCell::new(ToolLayers::new()),
            viewing: Cell::new(false),
        }
    }

    /// 一次「读贡献」：重入（读贡献时又读贡献，等价于包含成环）⇒ `Err(Cycle)`。
    fn read<T>(
        &self,
        read: impl FnOnce(&ToolLayers) -> Result<T, CompositionFault>,
    ) -> Result<T, CompositionFault> {
        let guard = ViewingGuard::enter(&self.viewing)?;
        let out = read(&self.layers.borrow());
        drop(guard);
        out
    }
}

/// 根收到的「每个作用域看得见的注册」视图（上游 `ToolsService.registrations` 那个 `ToolSource`）：
/// `get` / `get_all` 读层表的活视图；`register` / `include` 不可用（根不该往视图里写）。
struct RegistrationsView {
    shared: Rc<Shared>,
}

impl ToolRegistry for RegistrationsView {
    fn register(&self, _tool: Rc<ToolDefinition>) -> Result<Disposer, CompositionFault> {
        Err(CompositionFault::NotComposable)
    }

    fn include(&self, _registry: Rc<dyn ToolRegistry>) -> Result<Disposer, CompositionFault> {
        Err(CompositionFault::NotComposable)
    }

    fn get(
        &self,
        name: &str,
        scope: Option<&ScopeKey>,
    ) -> Result<Option<Rc<ToolDefinition>>, CompositionFault> {
        self.shared.read(|layers| layers.registered(name, scope))
    }

    fn get_all(
        &self,
        scope: Option<&ScopeKey>,
    ) -> Result<Vec<Rc<ToolDefinition>>, CompositionFault> {
        self.shared.read(|layers| layers.visible_list(scope))
    }
}

/// 根表里的一条选择（`registry: None` = 根已卸载，槽仍留着 —— 不落到别的根上去）。
struct RootSelection {
    scope: Option<ScopeKey>,
    registry: RefCell<Option<Rc<dyn ToolRegistry>>>,
}

impl fmt::Debug for RootSelection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RootSelection")
            .field("scope", &self.scope)
            .field("loaded", &self.registry.borrow().is_some())
            .finish()
    }
}

struct ChangeState {
    listeners: RefCell<Vec<(u64, Rc<dyn ToolChangeListener>)>>,
    next_id: Cell<u64>,
    emitting: Cell<bool>,
    logger: Logger,
}

/// `tools/change` 的登记与派发（监听失败只记 warn；嵌套注册只记 warn）。
#[derive(Clone)]
struct ChangeEmitter {
    state: Rc<ChangeState>,
}

impl ChangeEmitter {
    fn new(logger: Logger) -> Self {
        Self {
            state: Rc::new(ChangeState {
                listeners: RefCell::new(Vec::new()),
                next_id: Cell::new(1),
                emitting: Cell::new(false),
                logger,
            }),
        }
    }

    fn len(&self) -> usize {
        self.state.listeners.borrow().len()
    }

    fn push(&self, listener: Rc<dyn ToolChangeListener>) -> u64 {
        when(self.state.emitting.get(), || {
            self.state
                .logger
                .warn("tools/change listener registered another listener; nesting is not observed");
        });
        let id = self.state.next_id.get();
        self.state.next_id.set(id + 1);
        self.state.listeners.borrow_mut().push((id, listener));
        id
    }

    fn remove(&self, id: u64) {
        self.state
            .listeners
            .borrow_mut()
            .retain(|(existing, _)| *existing != id);
    }

    /// 发一次 `tools/change`：逐个监听；监听 panic 被兜住、只记一条 warn（贡献不回滚）。
    fn emit(&self) {
        let _ = (!self.state.emitting.get()).then(|| self.emit_once());
    }

    fn emit_once(&self) {
        self.state.emitting.set(true);
        let _guard = EmittingGuard {
            flag: &self.state.emitting,
        };
        let listeners: Vec<(u64, Rc<dyn ToolChangeListener>)> =
            self.state.listeners.borrow().clone();
        for (_, listener) in listeners {
            let outcome = catch_unwind(AssertUnwindSafe(|| listener.on_change()));
            match outcome {
                Ok(()) => {}
                Err(payload) => self.state.logger.warn(format!(
                    "tools/change listener failed: {}; the contribution stays registered",
                    panic_message(payload.as_ref())
                )),
            }
        }
    }
}

/// `emitting` 的 RAII 守卫：离开作用域时复位（派发中途 panic 也不留脏状态，后续通知不会恒被跳过）。
struct EmittingGuard<'a> {
    flag: &'a Cell<bool>,
}

impl Drop for EmittingGuard<'_> {
    fn drop(&mut self) {
        self.flag.set(false);
    }
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "listener panicked".to_string())
}

/// `ToolsService` 的计数（T2 只落字段；管线卡 T3 / T4 往上加数）。
#[derive(Default)]
struct Counters {
    executions: Cell<u64>,
    failures: Cell<u64>,
    cancellations: Cell<u64>,
    timeouts: Cell<u64>,
    denials: Cell<u64>,
}

/// `ctx.tools` 服务（方案 §6.3 的门面）。
///
/// 方法表（Rust 侧签名见模块文档）：
///
/// | 方法 | 作用 |
/// |---|---|
/// | `register` / `include` / `restrict` / `guard` | 往调用方作用域层加贡献（`ctx.effect`，卸载即摘，回精确 disposer） |
/// | `set_root` | 给调用方作用域选根（一个作用域只许一个活根；卸载留空槽） |
/// | `on_change` | 挂一个 `tools/change` 监听（`ctx.effect`） |
/// | `get` / `get_all` | 问选中根的条目（没有活根 ⇒ `RegistryUnavailable`） |
/// | `diagnostics` | 计数快照 |
///
/// 管线卡（T3 / T4）在同一类型上追加 `on_pre_execute` / `on_execute` / `on_post_execute` /
/// `on_result` / `execute_call` / `execute_batch`（同一文件、先后有序）。
pub struct ToolsService {
    shared: Rc<Shared>,
    roots: Rc<RefCell<Vec<Rc<RootSelection>>>>,
    included_roots: Rc<RefCell<Vec<Weak<dyn ToolRegistry>>>>,
    change: ChangeEmitter,
    calling_root: Cell<bool>,
    counters: Rc<Counters>,
    ctx: Context,
    hooks: Rc<HookChain>,
    executing: Rc<Cell<bool>>,
}

impl fmt::Debug for ToolsService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolsService")
            .field("layers", &self.shared.layers.borrow())
            .field("roots", &self.roots.borrow().len())
            .field("change_listeners", &self.change.len())
            .finish()
    }
}

impl ToolsService {
    /// 造一份空服务（没有任何贡献、没有根；`logger` 用于 `tools` 的 warn）。
    pub fn new(ctx: &Context) -> Self {
        Self {
            shared: Rc::new(Shared::new()),
            roots: Rc::new(RefCell::new(Vec::new())),
            included_roots: Rc::new(RefCell::new(Vec::new())),
            change: ChangeEmitter::new(ctx.logger("tools")),
            calling_root: Cell::new(false),
            counters: Rc::new(Counters::default()),
            ctx: ctx.clone(),
            hooks: Rc::new(HookChain::new(ctx.logger("tools"))),
            executing: Rc::new(Cell::new(false)),
        }
    }

    /// 在调用方 ctx 的作用域层注册一个工具（无作用域 ctx ⇒ 全局层）。
    ///
    /// # Errors
    ///
    /// `ToolFault::Composition`：`Duplicate`（本层重名）/ `Ambiguous`（本层包含的注册表已经给了
    /// 同名的另一个定义）；`ToolFault::Invariant`：`ctx.effect` 的注册门拒绝（fiber 正在卸载）。
    pub fn register(&self, ctx: &Context, tool: Rc<ToolDefinition>) -> Result<Disposer, ToolFault> {
        let scope = scope_of(ctx);
        self.shared
            .read(|layers| layers.prepare_register(scope.as_ref(), &tool))?;
        let shared = self.shared.clone();
        let change = self.change.clone();
        let init_scope = scope.clone();
        let init_change = change.clone();
        let disposer = ctx
            .effect("tools.register()", move |_scope| {
                shared
                    .layers
                    .borrow_mut()
                    .add_tool(init_scope.as_ref(), tool.clone());
                let cleanup_layers = shared.clone();
                let cleanup_scope = init_scope;
                let cleanup_name = tool.name.clone();
                let cleanup_change = init_change;
                Ok(Disposer::from_fn(move || {
                    cleanup_layers
                        .layers
                        .borrow_mut()
                        .remove_tool(cleanup_scope.as_ref(), &cleanup_name);
                    cleanup_change.emit();
                }))
            })
            .map_err(effect_fault)?;
        change.emit();
        Ok(disposer)
    }

    /// 把另一个注册表包含进调用方 ctx 的作用域层（每次查询读它的活视图）。
    ///
    /// # Errors
    ///
    /// `ToolFault::Composition`：`Ambiguous`（同名不同定义）/ `Cycle`（源自己成环 / 源读
    /// `ctx.tools`）；`ToolFault::Invariant`：注册门拒绝。
    pub fn include(
        &self,
        ctx: &Context,
        registry: Rc<dyn ToolRegistry>,
    ) -> Result<Disposer, ToolFault> {
        let scope = scope_of(ctx);
        self.shared
            .read(|layers| layers.prepare_include(scope.as_ref(), &registry))?;
        let shared = self.shared.clone();
        let change = self.change.clone();
        let init_scope = scope.clone();
        let init_change = change.clone();
        let disposer = ctx
            .effect("tools.include()", move |_scope| {
                shared
                    .layers
                    .borrow_mut()
                    .add_include(init_scope.as_ref(), registry.clone());
                let cleanup_layers = shared.clone();
                let cleanup_scope = init_scope;
                let cleanup_registry = registry;
                let cleanup_change = init_change;
                Ok(Disposer::from_fn(move || {
                    cleanup_layers
                        .layers
                        .borrow_mut()
                        .remove_include(cleanup_scope.as_ref(), &cleanup_registry);
                    cleanup_change.emit();
                }))
            })
            .map_err(effect_fault)?;
        change.emit();
        Ok(disposer)
    }

    /// 给调用方 ctx 的作用域挂一份限制（`allow` / `deny` 求交；本层注册豁免）。
    ///
    /// # Errors
    ///
    /// `ToolFault::Composition`：`Unscoped`（无作用域 ctx）/ `EmptyFilter`（`allow` 与 `deny` 都
    /// 没给）/ `ReservedName`（点名 `run_code`）/ `UnknownAllowName`（`allow` 点名了不在继承名集合
    /// 里的名字）；`ToolFault::Invariant`：注册门拒绝。
    pub fn restrict(&self, ctx: &Context, filter: ToolRestriction) -> Result<Disposer, ToolFault> {
        let scope = scope_of(ctx);
        let compiled = self
            .shared
            .read(|layers| layers.compile_restriction(scope.as_ref(), &filter))?;
        let shared = self.shared.clone();
        let change = self.change.clone();
        let init_scope = scope.clone();
        let init_compiled = compiled.clone();
        let init_change = change.clone();
        let disposer = ctx
            .effect("tools.restrict()", move |_scope| {
                shared
                    .layers
                    .borrow_mut()
                    .add_restriction(init_scope.as_ref(), init_compiled.clone());
                let cleanup_layers = shared.clone();
                let cleanup_scope = init_scope;
                let cleanup_restriction = init_compiled;
                let cleanup_change = init_change;
                Ok(Disposer::from_fn(move || {
                    cleanup_layers
                        .layers
                        .borrow_mut()
                        .remove_restriction(cleanup_scope.as_ref(), &cleanup_restriction);
                    cleanup_change.emit();
                }))
            })
            .map_err(effect_fault)?;
        change.emit();
        Ok(disposer)
    }

    /// 给调用方 ctx 的作用域挂一个守卫（单调拒绝；位置与求值归管线 T3）。
    ///
    /// # Errors
    ///
    /// `ToolFault::Invariant`：注册门拒绝。
    pub fn guard(&self, ctx: &Context, guard: ToolGuard) -> Result<Disposer, ToolFault> {
        let scope = scope_of(ctx);
        let shared = self.shared.clone();
        let init_scope = scope.clone();
        let init_guard = guard.clone();
        ctx.effect("tools.guard()", move |_scope| {
            shared
                .layers
                .borrow_mut()
                .add_guard(init_scope.as_ref(), init_guard.clone());
            let cleanup_layers = shared.clone();
            let cleanup_scope = init_scope;
            let cleanup_guard = init_guard;
            Ok(Disposer::from_fn(move || {
                cleanup_layers
                    .layers
                    .borrow_mut()
                    .remove_guard(cleanup_scope.as_ref(), &cleanup_guard);
            }))
        })
        .map_err(effect_fault)
    }

    /// 给调用方 ctx 的作用域选一个根注册表（`None` 作用域 = 服务所有无自己根的作用域）。
    ///
    /// 根被选中时把「每个作用域看得见的注册」视图 `include` 进根（同一个根只包含一次），并先用
    /// `resolve_tool_list(root.get_all(scope))` 探一次（根自己冲突 / 成环 / 读 `ctx.tools` ⇒ 拒绝）。
    /// 卸载（disposer / 所在 fiber）只把根标成 `None`，槽留在表里 —— 不落到别的根上去。
    ///
    /// # Errors
    ///
    /// `ToolFault::Composition(NotComposable)`：这个作用域已经有一个活根；`ToolFault::Composition`：
    /// 根的条目与注册冲突 / 成环 / 根读了 `ctx.tools`；`ToolFault::Invariant`：注册门拒绝。
    pub fn set_root(
        &self,
        ctx: &Context,
        registry: Rc<dyn ToolRegistry>,
    ) -> Result<Disposer, ToolFault> {
        let scope = scope_of(ctx);
        self.ensure_root_slot_free(scope.as_ref())?;
        let view: Rc<dyn ToolRegistry> = Rc::new(RegistrationsView {
            shared: self.shared.clone(),
        });
        let candidate = Rc::downgrade(&registry);
        // 先回收已经死掉的记录：收益是这张表只增不减，以及让 `Weak::ptr_eq` 的「两边都活着」前提
        // 成立（表里留着死记录时，`ptr_eq` 对新根的比较不再准确 —— 不是「地址可能被复用」）。
        let created = {
            let mut included = self.included_roots.borrow_mut();
            included.retain(|existing| existing.strong_count() > 0);
            !included.iter().any(|existing| existing.ptr_eq(&candidate))
        };
        let probe = self.call_root(|| -> Result<Option<Disposer>, ToolFault> {
            let inclusion = created
                .then(|| registry.include(view.clone()).map_err(ToolFault::from))
                .transpose()?;
            let outcome = (|| -> Result<(), ToolFault> {
                let listed = registry.get_all(scope.as_ref()).map_err(ToolFault::from)?;
                let _ = resolve_tool_list(&listed).map_err(ToolFault::from)?;
                Ok(())
            })();
            match outcome {
                Ok(()) => Ok(inclusion),
                Err(fault) => {
                    let _ = inclusion.map(|disposer| drop(disposer.dispose()));
                    Err(fault)
                }
            }
        })?;
        let mut undo = probe;
        let record = Rc::new(RootSelection {
            scope: scope.clone(),
            registry: RefCell::new(Some(registry.clone())),
        });
        let roots = self.roots.clone();
        let init_record = record.clone();
        let init_change = self.change.clone();
        let disposer = ctx
            .effect("tools.setRoot()", move |_scope| {
                {
                    let mut table = roots.borrow_mut();
                    match table
                        .iter()
                        .position(|existing| existing.scope == init_record.scope)
                    {
                        Some(index) => table[index] = init_record.clone(),
                        None => table.push(init_record.clone()),
                    }
                }
                let cleanup_record = init_record;
                let cleanup_change = init_change;
                Ok(Disposer::from_fn(move || {
                    *cleanup_record.registry.borrow_mut() = None;
                    cleanup_change.emit();
                }))
            })
            .map_err(|err| {
                let _ = undo.take().map(|disposer| drop(disposer.dispose()));
                effect_fault(err)
            })?;
        when(created, || {
            self.included_roots
                .borrow_mut()
                .push(Rc::downgrade(&registry));
        });
        self.change.emit();
        Ok(disposer)
    }

    /// 挂一个 `tools/change` 监听（`ctx.effect`，卸载即摘）。
    ///
    /// # Errors
    ///
    /// `ToolFault::Invariant`：注册门拒绝。
    pub fn on_change(
        &self,
        ctx: &Context,
        listener: Rc<dyn ToolChangeListener>,
    ) -> Result<Disposer, ToolFault> {
        let change = self.change.clone();
        let init_change = change.clone();
        ctx.effect("tools.onChange()", move |_scope| {
            let id = init_change.push(listener);
            let cleanup = init_change;
            Ok(Disposer::from_fn(move || cleanup.remove(id)))
        })
        .map_err(effect_fault)
    }

    /// 问选中根的一个条目：不可见 ⇒ `Ok(None)`；没有活根 ⇒ `ToolFault::RegistryUnavailable`。
    ///
    /// # Errors
    ///
    /// `ToolFault::RegistryUnavailable`（没有活根 / 根已卸载）；`ToolFault::Composition`（名字歧义 /
    /// 成环 / 根读了 `ctx.tools`）。
    pub fn get(
        &self,
        name: &str,
        scope: Option<&ScopeKey>,
    ) -> Result<Option<Rc<ToolDefinition>>, ToolFault> {
        self.call_root(|| {
            let root = self.select_root(scope)?;
            root.get(name, scope).map_err(ToolFault::from)
        })
    }

    /// 列选中根的条目（一名一个定义；没有活根 ⇒ `ToolFault::RegistryUnavailable`）。
    ///
    /// # Errors
    ///
    /// `ToolFault::RegistryUnavailable`（没有活根 / 根已卸载）；`ToolFault::Composition`（可见名字
    /// 在判定作用域有多个定义 / 成环 / 根读了 `ctx.tools`）。
    pub fn get_all(&self, scope: Option<&ScopeKey>) -> Result<Vec<Rc<ToolDefinition>>, ToolFault> {
        self.call_root(|| {
            let root = self.select_root(scope)?;
            let listed = root.get_all(scope).map_err(ToolFault::from)?;
            resolve_tool_list(&listed).map_err(ToolFault::from)
        })
    }

    /// 作用域的「已知工具名」两集合（P1-04 的 `toolOrder` 判据要 known；P1-04 / T4 的只读加法）。
    ///
    /// 只委托 [`ToolLayers::names`]：`known` = 可限制集合 ∪ 本层自己的名字（被 `restrict` 掉或在
    /// 根里没声明的名字仍在里面）；既有方法 / 返回类型 / 导出不变（账本 §10 例外 E2）。
    ///
    /// # Errors
    ///
    /// `ToolFault::Composition`：读贡献时重入（`Cycle`）。
    pub fn tool_names(&self, scope: Option<&ScopeKey>) -> Result<ToolNames, ToolFault> {
        self.shared
            .read(|layers| layers.names(scope))
            .map_err(ToolFault::Composition)
    }

    /// 计数快照（方案 §11）。
    pub fn diagnostics(&self) -> ToolsDiagnostics {
        let (counts, sources) = {
            let layers = self.shared.layers.borrow();
            (layers.counts(), layers.include_sources())
        };
        let included_entries: usize = sources
            .iter()
            .map(|source| match source.get_all(None) {
                Ok(list) => list.len(),
                Err(_) => 0,
            })
            .sum();
        let mut hooks = [0usize; 5];
        hooks[HOOK_CHANGE] = self.change.len();
        for (index, count) in self.hooks.counts().into_iter().enumerate() {
            hooks[index] = count;
        }
        ToolsDiagnostics {
            registrations: counts.tools + included_entries,
            includes: counts.includes,
            restrictions: counts.restrictions,
            guards: counts.guards,
            hooks,
            roots: self.roots.borrow().len(),
            executions: self.counters.executions.get(),
            failures: self.counters.failures.get(),
            cancellations: self.counters.cancellations.get(),
            timeouts: self.counters.timeouts.get(),
            denials: self.counters.denials.get(),
        }
    }

    /// 一个作用域只许一个活根：有活根 ⇒ `NotComposable`（卸载后留下的空槽不算活根）。
    fn ensure_root_slot_free(&self, scope: Option<&ScopeKey>) -> Result<(), ToolFault> {
        let live = self
            .roots
            .borrow()
            .iter()
            .any(|record| record.scope.as_ref() == scope && record.registry.borrow().is_some());
        reject_when(live, || {
            ToolFault::Composition(CompositionFault::NotComposable)
        })
    }

    /// 解析某作用域选中的根：沿父链找第一条记录（**卸载的空槽也停在那里**，不落到别的根），
    /// 最后是无作用域那张；找不到 / 空槽 ⇒ `RegistryUnavailable`。
    fn select_root(&self, scope: Option<&ScopeKey>) -> Result<Rc<dyn ToolRegistry>, ToolFault> {
        let mut keys: Vec<Option<ScopeKey>> = scope_chain_of(scope).into_iter().map(Some).collect();
        keys.push(None);
        let roots = self.roots.borrow();
        for key in &keys {
            if let Some(record) = roots
                .iter()
                .find(|record| record.scope.as_ref() == key.as_ref())
            {
                return record
                    .registry
                    .borrow()
                    .clone()
                    .ok_or(ToolFault::RegistryUnavailable);
            }
        }
        Err(ToolFault::RegistryUnavailable)
    }

    /// 跑一次「进根」的调用：读贡献时进根（包含成环）或根里再读 `ctx.tools` ⇒ `Cycle`。
    fn call_root<T>(&self, call: impl FnOnce() -> Result<T, ToolFault>) -> Result<T, ToolFault> {
        reject_when(self.shared.viewing.get() || self.calling_root.get(), || {
            ToolFault::Composition(CompositionFault::Cycle)
        })?;
        self.calling_root.set(true);
        let guard = CallingRootGuard {
            flag: &self.calling_root,
        };
        let out = call();
        drop(guard);
        out
    }
}

/// `calling_root` 的 RAII 守卫：离开作用域时复位（根里再读 `ctx.tools` 的路径不留脏状态）。
struct CallingRootGuard<'a> {
    flag: &'a Cell<bool>,
}

impl Drop for CallingRootGuard<'_> {
    fn drop(&mut self) {
        self.flag.set(false);
    }
}

/// 条件成立时跑一段副作用（门面只留守卫与委托，不写 `if` 决策分支）。
fn when(cond: bool, action: impl FnOnce()) {
    let _ = cond.then(action);
}

/// 条件成立时提前回错（守卫，不是判定规则）。
fn reject_when(cond: bool, fault: impl FnOnce() -> ToolFault) -> Result<(), ToolFault> {
    cond.then(fault).map_or(Ok(()), Err)
}

fn effect_fault(err: CordisError) -> ToolFault {
    ToolFault::Invariant {
        message: format!("tool registry effect registration failed: {err}"),
    }
}

/// 管线侧（T3）：四个钩子注册面 + 执行入口 + [`ToolExecutionSource`] 的读手（`impl` 在
/// `tools::pipeline`）。
impl ToolsService {
    /// 挂一个 `tools/pre-execute` 钩子（`ctx.effect`，卸载即摘；作用域取自 `scope_of(ctx)`）。
    ///
    /// # Errors
    ///
    /// `ToolFault::Invariant`：注册门拒绝（fiber 正在卸载）。
    pub fn on_pre_execute(
        &self,
        ctx: &Context,
        hook: Rc<dyn PreToolHook>,
    ) -> Result<Disposer, ToolFault> {
        let scope = scope_of(ctx);
        let hooks = self.hooks.clone();
        ctx.effect("tools.onPreExecute()", move |_scope| {
            let id = hooks.add_pre_execute(scope.as_ref(), hook);
            Ok(Disposer::from_fn(move || hooks.remove_pre_execute(id)))
        })
        .map_err(effect_fault)
    }

    /// 挂一个 `tools/execute` 包裹层（`ctx.effect`，卸载即摘；作用域取自 `scope_of(ctx)`）。
    ///
    /// # Errors
    ///
    /// `ToolFault::Invariant`：注册门拒绝。
    pub fn on_execute(
        &self,
        ctx: &Context,
        hook: Rc<dyn ExecuteHook>,
    ) -> Result<Disposer, ToolFault> {
        let scope = scope_of(ctx);
        let hooks = self.hooks.clone();
        ctx.effect("tools.onExecute()", move |_scope| {
            let id = hooks.add_execute(scope.as_ref(), hook);
            Ok(Disposer::from_fn(move || hooks.remove_execute(id)))
        })
        .map_err(effect_fault)
    }

    /// 挂一个 `tools/post-execute` 钩子（`ctx.effect`，卸载即摘；作用域取自 `scope_of(ctx)`）。
    ///
    /// # Errors
    ///
    /// `ToolFault::Invariant`：注册门拒绝。
    pub fn on_post_execute(
        &self,
        ctx: &Context,
        hook: Rc<dyn PostToolHook>,
    ) -> Result<Disposer, ToolFault> {
        let scope = scope_of(ctx);
        let hooks = self.hooks.clone();
        ctx.effect("tools.onPostExecute()", move |_scope| {
            let id = hooks.add_post_execute(scope.as_ref(), hook);
            Ok(Disposer::from_fn(move || hooks.remove_post_execute(id)))
        })
        .map_err(effect_fault)
    }

    /// 挂一个 `tools/result` 观察者（`ctx.effect`，卸载即摘；作用域取自 `scope_of(ctx)`）。
    ///
    /// # Errors
    ///
    /// `ToolFault::Invariant`：注册门拒绝。
    pub fn on_result(
        &self,
        ctx: &Context,
        observer: Rc<dyn ToolResultObserver>,
    ) -> Result<Disposer, ToolFault> {
        let scope = scope_of(ctx);
        let hooks = self.hooks.clone();
        ctx.effect("tools.onResult()", move |_scope| {
            let id = hooks.add_result(scope.as_ref(), observer);
            Ok(Disposer::from_fn(move || hooks.remove_result(id)))
        })
        .map_err(effect_fault)
    }

    /// 执行一次工具调用：`prepare → dispatch → complete`（顺序，无并行），回该调用**唯一**的结果
    /// （[`ToolOutcome`]；失败落成失败结果，不抛 `Err`）。诊断计数（`diagnostics`）在这里累加。
    ///
    /// 嵌套调用本期不支持（方案 §6.14）：`execute_call` 进行中再调一次 ⇒ 不跑体、直接回
    /// `TOOL_CONTEXT_UNAVAILABLE` 的失败结果。
    pub fn execute_call(
        &self,
        ctx: &Context,
        call: ToolCallContext,
    ) -> LocalBoxFuture<'static, ToolOutcome> {
        drive_call(ctx, self.executing.clone(), self.counters.clone(), call)
    }

    /// 跑一批工具调用：按输入序逐条 `execute_call`（**顺序结算**，无并行 —— 服务上的 `executing` 是
    /// 全局布尔，一次只容许一个体在跑），回该批的 `ToolBatchResult`（方案 §6.9 / 账本 P105-B28）。
    ///
    /// 这个入口只做一行委托（[`crate::tools::batch::execute_batch`]）：批结算与落日志在
    /// `tools::batch`，这里不写判定规则（D-P1-05-21 的门面口径）。
    ///
    /// # Errors
    ///
    /// `ToolFault::Invariant`：`log` 给了而会话为 `None`（「log 需要会话」）、日志追加失败；
    /// 单个调用的问题一律进它的结果，不上抛。
    pub fn execute_batch(
        &self,
        ctx: &Context,
        input: ToolBatchInput,
    ) -> LocalBoxFuture<'static, Result<ToolBatchResult, ToolFault>> {
        // 批只认端口（v1.7，D-P1-05-30）：把「跑一次调用」的能力包成 `CallExecutor` 句柄交给批 ——
        // 批不 `use` 服务（服务 → 批 单向）。句柄只拿 `execute_call` 要用的两把 Rc，所以它是 `'static`
        // 的（批的 future 不能借用服务）。
        crate::tools::batch::execute_batch(ctx, input, Rc::new(self.call_handle()))
    }

    /// 批的端口句柄（`CallExecutor`，D-P1-05-30）：`execute_call` 的「已绑定」版本 —— 只拿
    /// `executing` 互斥闸与诊断计数两把 `Rc`，**不**持 `&self`。
    fn call_handle(&self) -> CallHandle {
        CallHandle {
            executing: self.executing.clone(),
            counters: self.counters.clone(),
        }
    }

    /// `ToolExecutionSource::get` 的读手（`impl` 在 `tools::pipeline`）：根解析 + 步声明钉住
    /// （`step` 给了就必须声明**这一份**定义 —— 同名但另一份对象不算，见 §6.5 0b / P105-B25）。
    pub(crate) fn lookup_definition(
        &self,
        name: &str,
        scope: Option<&ScopeKey>,
        step: Option<&StepDeclarations>,
    ) -> Result<Option<Rc<ToolDefinition>>, ToolFault> {
        let entry = self.get(name, scope)?;
        Ok(match (entry, step) {
            (Some(entry), Some(declarations)) => declarations.declares(&entry).then_some(entry),
            (Some(entry), None) => Some(entry),
            (None, _) => None,
        })
    }

    /// `ToolExecutionSource::guards` 的读手：沿链的守卫（全局层在前 → 沿链从远到近 → 同层注册序）
    /// 逐个求值，**第一个拒绝**生效（§6.5 第 2 步 / P105-B13；单调：只有拒绝一档）。
    pub(crate) fn check_guards(&self, exec: &ToolExecution) -> Option<ToolGuardDenial> {
        let guards = self.shared.layers.borrow().guards_for(exec.scope.as_ref());
        guards.into_iter().find_map(|guard| guard(exec))
    }

    /// `ToolExecutionSource::hooks` 的读手（四个事件的链本体）。
    pub(crate) fn hook_chain(&self) -> Rc<HookChain> {
        self.hooks.clone()
    }

    /// `ToolExecutionSource::approval` 的读手：机会式查 `approval` 服务（没挂 / 卸载 ⇒ `None`）。
    pub(crate) fn approval_port(&self) -> Option<Rc<dyn ApprovalPort>> {
        self.ctx.get(&APPROVAL).map(|port| Rc::clone(&*port))
    }
}

/// `executing` 的 RAII 守卫：离开作用域（含 panic 展开）时复位（嵌套判定不留脏状态）。
struct ExecutingGuard {
    flag: Rc<Cell<bool>>,
}

impl Drop for ExecutingGuard {
    fn drop(&mut self) {
        self.flag.set(false);
    }
}

/// `CallExecutor` 的批句柄（v1.7，D-P1-05-30）：批不 `use` 服务，服务把「跑一次调用」包成端口句柄
/// 交过去（服务 → 批 单向）。只拿 `executing` 互斥闸与诊断计数两把 `Rc`，**不**持 `&self` ⇒
/// 句柄 `'static`（批的 future 不能借用服务）。
struct CallHandle {
    executing: Rc<Cell<bool>>,
    counters: Rc<Counters>,
}

impl CallExecutor for CallHandle {
    fn execute_call(
        &self,
        ctx: &Context,
        call: ToolCallContext,
    ) -> LocalBoxFuture<'static, ToolOutcome> {
        drive_call(ctx, self.executing.clone(), self.counters.clone(), call)
    }
}

/// `execute_call` 的实现（`ToolsService::execute_call` 与它的批句柄共用同一段）。
///
/// 一次调用 = 一道 `executing` 互斥闸（嵌套调用落 `TOOL_CONTEXT_UNAVAILABLE`）+ 管线三阶段；
/// 没有活根（`ctx` 上没有 `tools` 服务 ⇒ 找不到执行源）⇒ 落成 `TOOL_REGISTRY_UNAVAILABLE` 的失败结果，
/// **不抛**（v1.7，D-P1-05-31）。诊断计数在结算时累加。
fn drive_call(
    ctx: &Context,
    executing: Rc<Cell<bool>>,
    counters: Rc<Counters>,
    call: ToolCallContext,
) -> LocalBoxFuture<'static, ToolOutcome> {
    if executing.replace(true) {
        return Box::pin(async { nested_execution_result() });
    }
    let source: Option<Rc<dyn ToolExecutionSource>> = ctx
        .get(&TOOLS)
        .map(|service| service as Rc<dyn ToolExecutionSource>);
    // 守卫在 future 里被持有：就算调用方只造 future 不 poll、或中途丢弃它，离开作用域也会复位。
    let guard = ExecutingGuard { flag: executing };
    Box::pin(async move {
        let _guard = guard;
        let Some(source) = source else {
            return registry_unavailable_result();
        };
        let pipeline = ToolExecutionPipeline::new(source);
        let prepared = pipeline.prepare(call).await;
        let exec = prepared.run_context().clone();
        let token = exec.execution().token;
        let dispatched = match prepared {
            ScheduledTool::Dispatch(run) => pipeline.dispatch(run).await,
            other => other,
        };
        let outcome = pipeline.complete(exec, dispatched).await;
        count_outcome(&counters, &outcome, pipeline.was_denied(token));
        pipeline.forget(token);
        outcome
    })
}

/// 一次调用的诊断计数（§11 的表）：走过的调用、失败、取消（两码合计）、拒绝、超时（码归 T4 填）。
fn count_outcome(counters: &Counters, outcome: &ToolOutcome, denied: bool) {
    counters.executions.set(counters.executions.get() + 1);
    let Some(failure) = outcome.failure() else {
        return;
    };
    counters.failures.set(counters.failures.get() + 1);
    if denied {
        counters.denials.set(counters.denials.get() + 1);
    }
    if let Some(code) = failure.info.as_ref().map(|info| info.code.as_str()) {
        if code == ToolErrorCode::Aborted.as_str()
            || code == ToolErrorCode::AbortedBeforeDispatch.as_str()
        {
            counters.cancellations.set(counters.cancellations.get() + 1);
        }
        if code == ToolErrorCode::ToolTimeout.as_str() {
            counters.timeouts.set(counters.timeouts.get() + 1);
        }
    }
}

/// `tools` 插件：提供 [`TOOLS`] 服务（`ctx.provide` 注册成 effect，卸载即摘）。
///
/// **本插件不装根**：根由 `tool_registry_native`（或批次 2 的 PTC）插件装；只装 `tools` 时调用
/// 回 `TOOL_REGISTRY_UNAVAILABLE`（方案 §6.3）。
#[derive(Debug, Clone, Copy, Default)]
pub struct ToolsPlugin;

impl Plugin for ToolsPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        "tools"
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let service = Rc::new(ToolsService::new(&ctx));
            let _ = ctx.provide(TOOLS, service)?;
            Ok(())
        })
    }
}
