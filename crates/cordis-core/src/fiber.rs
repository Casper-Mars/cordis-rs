//! Fiber 六态与转移（API-6；K3、K4、K7）。
//!
//! **状态判定顺序不能换**（§6.4）：1) `uid` 为 `None` → `Disposed`；2) `error` 有值 → `Failed`；
//! 3) `epoch` 非 `Inactive` → `Active`；4) 否则 → `Pending`。转移中态（`Loading` /
//! `Unloading`）由转移代码显式设置，不由上式推导（并优先于推导值）。
//!
//! **epoch 与 config_revision 分开**（§6.4）：`epoch = Active{revision, 依赖的 impl uid}` 是「依赖是否
//! 就绪且未变」的判定值；`config_revision` 只表示配置被更新过（`update()` 递增），用于
//! 「被取代的更新不覆盖缓存」与「配置变了要重挂」。两者任一变化都要重新激活。
//!
//! **配置两段式**（K10；设计 §6.2 / §8.1；API-19）：
//!
//! - `config_raw` 是原始输入：`update()` 落它（`internal/commit` 也是落原始值）；`ctx.plugin`
//!   直接给的类型化配置在还没有 raw 输入时作为初始配置直通（M1 形态；loader 用 raw 装插件）。
//! - 解析推迟到**激活**（inject 就绪后；此刻 `internal/config` 可读依赖）或**活跃 fiber 的
//!   `update` 候选解析**；未激活 fiber 上的 `update` 只落 raw + `config_revision`，不解析、不报错。
//! - `resolve_config` 是纯函数：走 `internal/config` waterfall → 解析 → `ResolvedConfig`，
//!   不发布、不换 raw、不提交 volatile 引用、不动任何可观察字段。
//! - 有效值（`config_effective`）的**发布点只有两个**：激活成功、`update` 成功且走「重挂」分支
//!   （`Retain` 分支不写，M1 语义保留）；候选解析失败不污染旧有效值。
//! - 解析 / 导出 / 引用枚举都经 `ConfigOps`（`spawn_plugin` 时由 `P::Config` 构造，D-M2-13）。

use std::any::Any;
use std::cell::{Cell as StdCell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::task::{Context as TaskContext, Poll};

use futures_util::future::{join_all, LocalBoxFuture};
use serde_json::Value;

use crate::config::ConfigOps;
use crate::context::{Context, ContextNode, Label, ScopeNode, ServiceName};
use crate::effect::{
    rollback_registered_effect, snapshot, Disposer, EffectCleanupWait, EffectNode, EffectSnapshot,
};
use crate::error::{inactive_context, inactive_effect, CordisError, ErrorCode};
use crate::event::{dispatch_emit, dispatch_waterfall, DispatchScope};
use crate::inject::Inject;
use crate::internal::{
    self, CommitEvent, ConfigEvent, PluginEvent, PluginPhase, StatusEvent, UpdateDecision,
    UpdateEvent,
};
use crate::kernel::{guard_result, guard_unit, KernelState, PluginKey, Signal};
use crate::logger::{LogLevel, Logger};
use crate::schema::{ConfigPath, ResolveOptions, ResolvedConfig, ValidationError, VolatileHandle};
use crate::service::Impl;

/// Fiber 的六态（K4 / §6.4）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FiberState {
    /// 依赖未就绪，等收敛。
    Pending,
    /// 正在激活：从「激活转移排好」到「apply 收尾」都算——既包括 apply 正在跑，
    /// 也包括已排队、还没被执行器（或等待点）驱动的那一段（没有执行器且从不 await 的 fiber
    /// 会一直停在这一态）。
    Loading,
    /// 已激活。
    Active,
    /// 激活失败（只有 `update()` 能清错误并恢复）。
    Failed,
    /// 正在卸载（清理中，注册门关闭）。
    Unloading,
    /// 已 dispose（`uid` 为 `None`，之后 restart / update / effect 全部拒绝）。
    Disposed,
}

/// 插件体：类型擦除后的 apply。
pub(crate) type ApplyFn =
    Rc<dyn Fn(Context, Rc<dyn Any>) -> LocalBoxFuture<'static, Result<(), CordisError>>>;

/// 插件运行记录（K7）：按插件身份复用，多个 fiber 共用名字与 Config。
pub(crate) struct PluginRuntime {
    name: Rc<str>,
    fibers: RefCell<Vec<Weak<FiberCell>>>,
}

impl PluginRuntime {
    pub(crate) fn new(name: Rc<str>) -> Self {
        Self {
            name,
            fibers: RefCell::new(Vec::new()),
        }
    }

    /// 插件名（同一插件的多个 fiber 共用同一个 `Rc<str>`）。
    pub(crate) fn name(&self) -> Rc<str> {
        self.name.clone()
    }

    pub(crate) fn attach(&self, cell: &Rc<FiberCell>) {
        self.fibers.borrow_mut().push(Rc::downgrade(cell));
    }

    pub(crate) fn detach(&self, cell: &Rc<FiberCell>) {
        self.fibers
            .borrow_mut()
            .retain(|weak| !matches!(weak.upgrade(), Some(item) if Rc::ptr_eq(&item, cell)));
    }

    /// 这条运行记录下的 fiber（弱引用）：服务通知要按运行记录遍历全部 fiber（K2 的 notify）。
    pub(crate) fn fiber_cells(&self) -> Vec<Weak<FiberCell>> {
        self.fibers.borrow().clone()
    }
}

/// 依赖收敛的判定值（K3 / §6.4）：`Inactive` 或 `Active{revision, 依赖的 impl uid}`。
///
/// 不含 `config_revision`：配置更新是另一条判定（见模块注释与 `needs_load`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Epoch {
    Inactive,
    Active { revision: u64, deps: Vec<u64> },
}

impl Epoch {
    pub(crate) fn is_active(&self) -> bool {
        matches!(self, Epoch::Active { .. })
    }
}

/// 候选解析的错误（`internal/config` hook 报错 vs 配置值校验失败）。
///
/// 两处调用方的错误形状不同：`Fiber::resolve_config` 的契约（API-19）只给 `ValidationError`
/// （要保留 issues / 路径）；`update` 与激活收口要 `CordisError`（保留 hook 的稳定码，校验
/// 失败转 `config.invalid`）。统一由 `FiberCell::resolve_candidate` 产出，这里各给一个映射。
enum CandidateError {
    /// `internal/config` waterfall 的 hook 报错（保留原 `CordisError` 的码与消息）。
    Hook(CordisError),
    /// 配置值校验 / 解析失败（带路径的 `ValidationError`；转 `CordisError` 即 `config.invalid`）。
    Validation(ValidationError),
}

impl CandidateError {
    /// 变成 `update` / 激活收口用的 `CordisError`。
    fn into_cordis(self) -> CordisError {
        match self {
            CandidateError::Hook(error) => error,
            CandidateError::Validation(error) => CordisError::from(error),
        }
    }

    /// 变成 `resolve_config` 的 `ValidationError`（hook 错误折叠成一条 issue，码与消息进正文）。
    fn into_validation(self) -> ValidationError {
        match self {
            CandidateError::Hook(error) => ValidationError::new(error.to_string()),
            CandidateError::Validation(error) => error,
        }
    }
}

/// Fiber 的内部状态（`Rc<RefCell>`，`!Send`）。
pub(crate) struct FiberCell {
    uid: StdCell<Option<u64>>,
    ctx_id: u64,
    is_root: bool,
    name: Rc<str>,
    parent_node: Weak<ContextNode>,
    /// 本 fiber 的只读作用域解析链（父链上的不可变覆盖 + 覆盖板；不含任何 fiber 引用）。
    scope_node: Rc<ScopeNode>,
    pub(crate) kernel: Rc<KernelState>,
    /// 顶层 effect（注册序），清理完成或回滚后移除（§6.5）。
    pub(crate) effects: RefCell<Vec<Rc<EffectNode>>>,
    /// 在 unload 快照前启动的清理（回滚 / 被取代的激活）：卸载要 join 它们。
    pending_cleanups: RefCell<Vec<Rc<EffectNode>>>,
    /// 本 fiber 提供的服务实现（§6.3）：provide 时登记，它的 disposer 走完才摘掉。
    ///
    /// 只持 `Rc<Impl>` 而不成环：`Impl` 对提供方只持 `Weak<FiberCell>`（见 `service` 模块）。
    provisions: RefCell<Vec<Rc<Impl>>>,
    /// 本轮激活占用的依赖（§6.4）：激活开始时写，卸载收尾放；`None` = 还没激活过。
    ///
    /// 提供方据此知道「还有谁在用它」（`Impl::dependents`）：退役与卸载都要等它们清完（K6）。
    committed: RefCell<Option<HashMap<ServiceName, Rc<Impl>>>>,
    inject: RefCell<Inject>,
    apply: Option<ApplyFn>,
    /// 配置适配器（D-M2-13）：类型擦除的 schema 驱动操作；根 fiber 没有。
    ops: Option<Rc<ConfigOps>>,
    /// `ctx.plugin(plugin, config)` 直接给的类型化配置（M1 形态）。
    ///
    /// 还没有 raw 输入时激活用它、不解析；一旦有 raw（`update` 落了原始值）就清掉，此后
    /// 每次激活都按 raw 解析（K10 的惰性；`update` 只换 raw）。
    initial_config: RefCell<Option<Rc<dyn Any>>>,
    /// 原始配置输入（不求值不校验）：`update` 写；`ctx.plugin` 直接给的类型化配置没有 raw，保持
    /// `Value::Null`（loader 才拿得到 entry 的 options.config）。
    config_raw: RefCell<Value>,
    /// 最近一次发布的有效配置（激活成功 / `update` 走重挂分支时才写；`Retain` 分支不写）。
    ///
    /// `config_effective()` 直接从它读——发布点只有这两个，所以不另存一份。
    resolved: RefCell<Option<ResolvedConfig>>,
    runtime: Option<Rc<PluginRuntime>>,
    revision: StdCell<u64>,
    config_revision: StdCell<u64>,
    epoch: RefCell<Epoch>,
    applied_epoch: RefCell<Epoch>,
    /// 当前 Active 状态对应的配置轮次（`config_revision`）；与 `applied_epoch` 一起判「要不要重挂」。
    applied_config_revision: StdCell<u64>,
    /// 转移中态（`Loading` / `Unloading`）；`None` 时由派生式给出状态。
    transient: StdCell<Option<FiberState>>,
    error: RefCell<Option<CordisError>>,
    /// 当前在跑的那一轮转移（等待方挂在它的信号上）。
    inertia: RefCell<Option<Rc<Signal<()>>>>,
    /// 这一轮转移由等待点推进（没有执行器接手驱动）。有执行器时等待点不抢 poll：
    /// 否则 apply 里新排的 setup 任务只落在执行器队列里，等待方一收敛就返回、没人再驱动它。
    inertia_inline: StdCell<bool>,
    /// 这一轮已经被某个等待点认领（在驱动）——防止两个等待点各起一轮。
    claimed: StdCell<bool>,
    retrigger: StdCell<bool>,
    /// 当前这一代 effect 的代际（每次激活 +1）。
    effect_generation: StdCell<u64>,
    /// 上一次发出去的 `internal/status` 状态（§10.2 的旧状态）；`None` = 还没发过。
    ///
    /// 用它而不是「每次现推」：派生式会把「epoch 已就绪但还没 apply」推成 `Active`（D-M1-18），
    /// 那不是一个真被观察到的状态。
    last_status: StdCell<Option<FiberState>>,
}

impl FiberCell {
    /// 新建一个插件 fiber（内部）。
    // 理由：这是 fiber 的内部构造器，参数就是「擦除后的插件部件」逐项（uid / ctx / 名字 /
    // 父上下文 / 内核 / inject / apply / ConfigOps / 初始类型化配置 / runtime）；收成
    // `PluginParts` 结构体会让 `create_plugin_fiber` 多一层没有语义的搬运。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_plugin(
        uid: u64,
        ctx_id: u64,
        name: Rc<str>,
        parent: &Context,
        kernel: Rc<KernelState>,
        inject: Inject,
        apply: ApplyFn,
        ops: Rc<ConfigOps>,
        config: Rc<dyn Any>,
        runtime: Rc<PluginRuntime>,
    ) -> Rc<Self> {
        Rc::new(Self {
            uid: StdCell::new(Some(uid)),
            ctx_id,
            is_root: false,
            name,
            parent_node: Rc::downgrade(&parent.node),
            scope_node: ScopeNode::child_of(&parent.node.scope, None, None),
            kernel,
            effects: RefCell::new(Vec::new()),
            pending_cleanups: RefCell::new(Vec::new()),
            provisions: RefCell::new(Vec::new()),
            committed: RefCell::new(None),
            inject: RefCell::new(inject),
            apply: Some(apply),
            ops: Some(ops),
            initial_config: RefCell::new(Some(config)),
            config_raw: RefCell::new(Value::Null),
            resolved: RefCell::new(None),
            runtime: Some(runtime),
            revision: StdCell::new(0),
            config_revision: StdCell::new(0),
            epoch: RefCell::new(Epoch::Inactive),
            applied_epoch: RefCell::new(Epoch::Inactive),
            applied_config_revision: StdCell::new(0),
            // 转移中态只由 run_load / run_unload 设置；`None` 时状态由 §6.4 的判定顺序推导
            // （含「uid 已清 → Disposed」这一条，不能被一个过期的 Pending 盖住）。
            transient: StdCell::new(None),
            error: RefCell::new(None),
            inertia: RefCell::new(None),
            inertia_inline: StdCell::new(false),
            claimed: StdCell::new(false),
            retrigger: StdCell::new(false),
            effect_generation: StdCell::new(0),
            last_status: StdCell::new(Some(FiberState::Pending)),
        })
    }

    /// 根 fiber（uid 0、无插件体、epoch 直接就绪；K4）。
    pub(crate) fn new_root(
        kernel: Rc<KernelState>,
        parent_node: Weak<ContextNode>,
        ctx_id: u64,
        scope_node: Rc<ScopeNode>,
    ) -> Rc<Self> {
        let ready = Epoch::Active {
            revision: 0,
            deps: Vec::new(),
        };
        Rc::new(Self {
            uid: StdCell::new(Some(0)),
            ctx_id,
            is_root: true,
            name: Rc::from("root"),
            parent_node,
            scope_node,
            kernel,
            effects: RefCell::new(Vec::new()),
            pending_cleanups: RefCell::new(Vec::new()),
            provisions: RefCell::new(Vec::new()),
            committed: RefCell::new(None),
            inject: RefCell::new(Inject::none()),
            apply: None,
            ops: None,
            initial_config: RefCell::new(None),
            config_raw: RefCell::new(Value::Null),
            resolved: RefCell::new(None),
            runtime: None,
            revision: StdCell::new(0),
            config_revision: StdCell::new(0),
            epoch: RefCell::new(ready.clone()),
            applied_epoch: RefCell::new(ready),
            applied_config_revision: StdCell::new(0),
            transient: StdCell::new(None),
            error: RefCell::new(None),
            inertia: RefCell::new(None),
            inertia_inline: StdCell::new(false),
            claimed: StdCell::new(false),
            retrigger: StdCell::new(false),
            effect_generation: StdCell::new(0),
            last_status: StdCell::new(Some(FiberState::Active)),
        })
    }

    /// 当前这一代 effect 的代际（§6.5 的 generation）。
    pub(crate) fn effect_generation(&self) -> u64 {
        self.effect_generation.get()
    }

    pub(crate) fn uid(&self) -> Option<u64> {
        self.uid.get()
    }

    /// 这条 fiber 的插件身份是否还在内核的运行记录里（K7：`runtimes` 按插件身份复用）。
    ///
    /// 根 fiber 没有插件体（`runtime = None`）→ `true`（根 fiber 不会被当作「插件被删」）。
    /// M2 没有删除插件身份的入口（hmr / 动态后端删除在 M3），所以今天恒为 `true`；loader 的
    /// 「自 dispose 判定」第 4 支（设计 §8.9）拿它区分「插件被删」与「用户手动 dispose」。
    pub(crate) fn plugin_registered(&self) -> bool {
        let Some(runtime) = &self.runtime else {
            return true;
        };
        self.kernel
            .runtimes
            .borrow()
            .values()
            .any(|registered| Rc::ptr_eq(registered, runtime))
    }

    /// 注册门（T-LIFE-05）：`uid` 非空且 state 不是 `Unloading`。
    pub(crate) fn assert_can_register_effect(&self) -> Result<(), CordisError> {
        if self.uid.get().is_none() {
            return Err(inactive_effect("fiber is disposed"));
        }
        if self.state() == FiberState::Unloading {
            return Err(inactive_effect("fiber is unloading"));
        }
        Ok(())
    }

    /// 挂子 fiber 的门（K7 边界）：已 dispose 的 fiber 上不能装插件。
    pub(crate) fn assert_can_attach_plugin(&self) -> Result<(), CordisError> {
        if self.uid.get().is_none() {
            return Err(inactive_context("plugin"));
        }
        Ok(())
    }

    /// 登记一条在快照之前就启动的清理，卸载要 join 它（T-LIFE-03、T-LIFE-10）。
    pub(crate) fn add_pending_cleanup(&self, node: Rc<EffectNode>) {
        let mut pending = self.pending_cleanups.borrow_mut();
        pending.retain(|item| !item.cleanup_is_done());
        pending.push(node);
    }

    /// 六态判定（顺序不能换，§6.4）。
    pub(crate) fn state(&self) -> FiberState {
        self.transient.get().unwrap_or_else(|| self.derived_state())
    }

    fn derived_state(&self) -> FiberState {
        if self.uid.get().is_none() {
            return FiberState::Disposed;
        }
        if self.error.borrow().is_some() {
            return FiberState::Failed;
        }
        if self.epoch.borrow().is_active() {
            return FiberState::Active;
        }
        FiberState::Pending
    }

    /// 置一个转移中态并发一条 `internal/status`（转移中态本身就是被观察到的状态）。
    ///
    /// **已 dispose 的 fiber（`uid` 为 `None`）只走清理流程：瞬态照置，但不再发
    /// `internal/status`。**
    ///
    /// - 瞬态**照置**：清理期间 `state()` 要读 `Unloading`——S-STATE-01 步骤④
    ///   （`tests/fiber_state.rs` 的 `cleanup:Unloading`）就是这个口径。
    /// - **不再上报**：`Disposed` 是终态（§6.4 判定顺序第一条「`uid` 为 None → `Disposed`」），
    ///   终态之后再报一条 `Loading` / `Unloading` 就是「终态复活」。这条路径真实存在：apply 在飞
    ///   时 fiber 被 dispose，`run_load` 的「被取代的激活」分支与 `run_unload` 都会走到这里，
    ///   于是序列会变成 `(Loading,Disposed) → (Disposed,Unloading) → (Unloading,Disposed)`。
    fn set_transient(self: &Rc<Self>, state: FiberState) {
        self.transient.set(Some(state));
        if self.uid.get().is_none() {
            // 终态之后不再报新状态（瞬态照置，见文档）。
            return;
        }
        self.notify_status(state);
    }

    /// 清掉转移中态。**这里不报事件**：清掉之后去哪一态得由调用点按真实转移说清楚——
    /// 派生式推不出来（见 `notify_status` 的文档）。
    fn clear_transient(self: &Rc<Self>) {
        self.transient.set(None);
    }

    /// 状态观测点（§10.2）：把 fiber 刚**真实到达**的状态报成一条 `internal/status`（带旧状态）。
    ///
    /// 新状态由调用点显式给，**不取派生的 `state()`**：派生式在转移的半途会推出没发生过的
    /// 状态——「epoch 已就绪但还没 apply」「apply 失败但 error 还没写」都会推成 `Active`（D-M1-18），
    /// 那会糊出幻影的 `Active ↔ 非 Active` 翻转（§6.4 的失败隔离口径要求这个翻转可信）。
    /// 只由这几处调用：置转移中态（`set_transient`）、写完 error 的失败点、`clear_transient`
    /// 之后由调用点补报收口状态、以及 `dispose` / 回滚（`Disposed`）。
    ///
    /// 观察者失败只记日志——状态已经改了，通知失败不能把纤维卡在半成品（§8.4 的失败隔离口径）。
    fn notify_status(self: &Rc<Self>, new_state: FiberState) {
        // 兜底不变量：**传进来的状态必须就是此刻 `state()` 报的状态**。调用点要是忘了先把
        // 转移中态清掉（或早于 error / uid 的写入），这里就会炸出来，而不是发一条「新状态与
        // fiber.state() 对不上」的事件、再被下面的去重把真正的那条抹掉。
        //
        // 口径：debug 构建才检查（`debug_assert`）。它是给开发/测试的内网——转移任务里的 panic
        // 会被 fiber 的 panic 边界收口成 `plugin.panicked` + 一条 error 日志（D-M1-16），所以
        // 那种情况下表现为那两条日志；`update` / `dispose` / 回滚里的 panic 则直接打给调用方。
        // 真正守语义的还是逐条的 status 序列用例（tests/internal_events.rs 里那三条）。
        debug_assert_eq!(
            self.state(),
            new_state,
            "notify_status 传的状态与此刻 fiber.state() 不一致：调用点要先清转移中态 / 先写 error"
        );
        let previous = self.last_status.get();
        if previous == Some(new_state) {
            return;
        }
        self.last_status.set(Some(new_state));
        let Some(previous) = previous else {
            // 还没有基线（构造时已设，走不到这里）：只记基线，不报事件。
            return;
        };
        let payload = StatusEvent::new(Fiber { cell: self.clone() }, previous);
        if let Err(error) = dispatch_emit(
            &self.kernel,
            &internal::status(),
            payload,
            &DispatchScope::Unfiltered,
        ) {
            fiber_logger(self).log_error_code(
                LogLevel::Warn,
                ErrorCode::Internal,
                format!(
                    "internal/status observers failed: {error}",
                    error = CordisError::from(error)
                ),
            );
        }
        // 只有「Active ↔ 非 Active」的翻转才 notify 自己提供的服务（K4 边界）：依赖方据此重算
        // epoch 并卸载；本 fiber 的卸载再等它们清完才清自己的 effect（K6 / §6.3）。
        if (previous == FiberState::Active) != (new_state == FiberState::Active) {
            for impl_ in self.provision_impls() {
                self.kernel.notify_service(impl_.name(), impl_.isolate());
            }
        }
    }

    fn has_cleanup_work(&self) -> bool {
        !self.effects.borrow().is_empty() || !self.pending_cleanups.borrow().is_empty()
    }

    /// 依赖 epoch（K3）：`revision` + 每个依赖当前解析到的 impl uid；任一缺失即 `Inactive`。
    fn compute_epoch(self: &Rc<Self>) -> Epoch {
        // 先把名字克隆出来再循环：`dependency → check_ok` 会调用户的可用性谓词，**不能**在
        // `inject` 借用里跑对外回调（设计 §11.3 D-1；谓词重入 `Fiber::add_inject` 会 RefCell panic）。
        let names: Vec<ServiceName> = self.inject.borrow().names().map(Rc::from).collect();
        let mut deps = Vec::new();
        for name in &names {
            // 查不到实现（没提供 / 提供方不是 Active / 可用性谓词为 false）就停在 Inactive（Pending）。
            match self.dependency(name) {
                Some(impl_) => deps.push(impl_.uid()),
                None => return Epoch::Inactive,
            }
        }
        Epoch::Active {
            revision: self.revision.get(),
            deps,
        }
    }

    /// 本 fiber 上下文上某个服务名解析到的标签（与 `Context::label_for` 共用一份实现）。
    pub(crate) fn label_for(&self, name: &str) -> Option<Label> {
        crate::context::resolve_label(&self.scope_node, &self.kernel.services, name)
    }

    /// 本 fiber 是否声明了这个依赖（服务通知的过滤条件之一，K2）。
    pub(crate) fn injects(&self, name: &str) -> bool {
        self.inject.borrow().contains(name)
    }

    /// 一个依赖当前解析到的实现（K3 的 `_checkImpl`）：严格查询 + 可用性谓词。
    ///
    /// 谓词拿到 [`crate::CheckContext`]：**依赖方自己的上下文** + 它在这个依赖上声明的 intercept
    /// 配置（`Inject::with_intercept`；M2 的 loader 拦截靠它区分「要不要等」）。
    fn dependency(self: &Rc<Self>, name: &str) -> Option<Rc<Impl>> {
        let label = self.label_for(name)?;
        let impl_ = self.kernel.services.store_get(label)?;
        if impl_.provider_state() != Some(FiberState::Active) {
            return None;
        }
        // 借用先收起来再调用户的谓词：谓词重入 `add_inject` 会 RefCell panic（同 compute_epoch 的注释）。
        let intercept = self.inject.borrow().intercept(name);
        let dependent = Fiber { cell: self.clone() }.ctx();
        let check = crate::CheckContext::new(intercept.as_ref(), &dependent);
        if !impl_.check_ok(&self.kernel, check) {
            return None;
        }
        Some(impl_)
    }

    /// 本轮激活占用的依赖（§6.4）：写 `committed`，并把本 fiber 登记成它们的依赖方（K3 的
    /// `_reload`）。提供方的退役与卸载都靠这份名单等依赖方清完。
    fn commit_dependencies(self: &Rc<Self>) {
        let names: Vec<ServiceName> = self.inject.borrow().names().map(Rc::from).collect();
        let mut committed = HashMap::new();
        for name in names {
            let Some(impl_) = self.dependency(&name) else {
                continue;
            };
            impl_.add_dependent(self);
            committed.insert(name, impl_);
        }
        *self.committed.borrow_mut() = Some(committed);
    }

    /// 卸载收尾：从依赖的 `dependents` 里摘掉自己（K6 的 `_unload` 末段）。
    fn release_committed(self: &Rc<Self>) {
        let Some(committed) = self.committed.borrow_mut().take() else {
            return;
        };
        for impl_ in committed.values() {
            impl_.remove_dependent(self);
        }
    }

    /// 本轮激活 `committed` 的那个实现（**只在这个标签上退**：隔离不回退，K2）。
    pub(crate) fn committed_impl(&self, name: &str, label: Label) -> Option<Rc<Impl>> {
        let committed = self.committed.borrow();
        let impl_ = committed.as_ref()?.get(name)?;
        if impl_.isolate() != label {
            return None;
        }
        Some(impl_.clone())
    }

    /// 本 fiber 提供的一个实现登记上（provide 时）。
    pub(crate) fn add_provision(&self, impl_: Rc<Impl>) {
        self.provisions.borrow_mut().push(impl_);
    }

    /// 本 fiber 提供的一个实现摘掉（provide 的 disposer 走完时）。
    pub(crate) fn remove_provision(&self, impl_: &Rc<Impl>) {
        self.provisions
            .borrow_mut()
            .retain(|item| !Rc::ptr_eq(item, impl_));
    }

    /// 本 fiber 提供的实现快照（状态翻转与卸载等待用；借用先收起来）。
    fn provision_impls(&self) -> Vec<Rc<Impl>> {
        self.provisions.borrow().clone()
    }

    /// 本 fiber 提供出去的那些实现当前还挂着的依赖方（卸载等待用；借用先收起来）。
    fn provision_dependents(&self) -> Vec<Rc<FiberCell>> {
        self.provisions
            .borrow()
            .iter()
            .flat_map(|impl_| impl_.dependents_snapshot())
            .collect()
    }

    /// fiber 名字。
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// 重算 epoch；变了才驱动转移（K4：只在 epoch 变化时驱动）。返回是否排了转移。
    pub(crate) fn refresh(self: &Rc<Self>) -> bool {
        let new_epoch = self.compute_epoch();
        let changed = {
            let mut epoch = self.epoch.borrow_mut();
            if *epoch == new_epoch {
                false
            } else {
                *epoch = new_epoch;
                true
            }
        };
        if changed {
            self.schedule();
        }
        changed
    }

    /// 起（或续上）一条转移任务：`inertia` 串行化，同一时刻只有一条在跑（K4）。
    ///
    /// 这一轮的 future **不存进任何长期对象**：有执行器就交给执行器队列（任务归它所有），
    /// 没有执行器就只留下 `inertia` 信号，由等待点在 `settled()` 里自己起一轮来跑
    /// （future 归等待方所有）。所以既没有「fiber → 任务 → fiber」的强环，也不依赖 Context 的寿命。
    pub(crate) fn schedule(self: &Rc<Self>) {
        if self.inertia.borrow().is_some() {
            self.retrigger.set(true);
            return;
        }
        let sig = Signal::new();
        *self.inertia.borrow_mut() = Some(sig.clone());
        self.note_loading();
        // 这一轮转移的 future **不存进任何长期对象**：有执行器就交给执行器队列（任务归它所有），
        // 没有执行器就由等待点在 `settled()` 里自己起一轮（归等待方所有）。见 D-M1-15 的所有权模型。
        // 有执行器就把它**直接交出去**（driver 本身就是被 spawn 的 future，不包 async 块）：
        // 任务在**首 poll 之前**被丢掉时（执行器还没跑到它就被关了 / 「接收即丢」型 spawner）
        // 也走 `InertiaDriver::drop` 的收口；poll 过之后被丢走同一条收口；
        // 没有执行器就只留给等待点（不造 driver）。
        if let Some(spawner) = self.kernel.spawner() {
            // 先记「这一轮交给执行器」：执行器若马上把任务丢掉（首 poll 之前 / 中途），
            // Drop 里的 abort_inertia → schedule_inline 会把它改回 true，这里不能覆盖回去。
            self.inertia_inline.set(false);
            let driver = InertiaDriver::new(Rc::downgrade(self), sig.clone());
            // 这里只会「交出去」或「被拒绝」两种情况：执行器是从上面那份 `Rc` 直接用的，
            // 不存在「检查之后执行器又没了」的第三种。
            if let Err(error) = self.kernel.spawn_on(&spawner, Box::pin(driver)) {
                // 执行器拒绝：任务在 `spawn_local` 里就被丢掉 → Drop 已经收口（清 inertia +
                // 重排 inline 的一轮）。这里把拒绝的错误记上，重排的那一轮会按 Failed 收敛
                // （`next_step` 的 FailedCleanup 分支）。
                fiber_logger(self).log_error_code(
                    LogLevel::Error,
                    error.code,
                    error.message.clone(),
                );
                if self.error.borrow().is_none() {
                    *self.error.borrow_mut() = Some(error);
                }
                // error 一写就不该被旧的 transient 盖住（§6.4 判定顺序第 2 条：error 有值 → Failed）：
                // abort 那一步刚把 `Loading` 写回来，这里必须清掉，否则 state() 会从 Failed 变
                // Loading（`Fiber::dispose` 里同一个理由）。
                self.clear_transient();
                // 此刻 state() 是真实落点：error 已写 → Failed；fiber 已经在同一轮里被 dispose
                // （uid 清空）→ Disposed。不写死 Failed，免得把已 dispose 的 fiber 报成 Failed。
                let settled = self.state();
                self.notify_status(settled);
            }
        } else {
            // 没有执行器：这一轮在等待点来驱动之前不需要存在 future。
            self.inertia_inline.set(true);
            self.claimed.set(false);
        }
    }

    /// 失败收口后给残留的清理再排一轮（`drive_transitions` 的 Failed 分支会把它们挂完）。
    fn retrigger_for_cleanup(self: &Rc<Self>) {
        if self.has_cleanup_work() {
            self.retrigger.set(true);
        }
    }

    /// 等待方被中途丢掉时（`InertiaDriver` 的 Drop）：这一轮没人驱动了。
    ///
    /// 清掉 inertia（别的等待方不会永久 Pending）、发信号、记一条 warn，**并再排一轮**——
    /// 下一个等待点会重新驱动；apply 被丢弃后，新一轮会先 `run_unload` 清掉半注册的 effect 再重来。
    pub(crate) fn abort_inertia(self: &Rc<Self>, sig: Rc<Signal<()>>) {
        fiber_logger(self).log_error_code(
            LogLevel::Warn,
            ErrorCode::Internal,
            "fiber transition dropped before the round finished: its driver (waiter or executor queue) was dropped; re-scheduled",
        );
        let _ = self.inertia.borrow_mut().take();
        self.claimed.set(false);
        sig.fire(());
        // 这里就直接登记下一轮（不尝试再塞给执行器：驱动都被丢了，塞过去只会再被丢掉，做成
        // `Drop → schedule → 任务被丢 → Drop` 的自递归）；也不要再置 `retrigger`，
        // 那会让下一轮完成时再排一轮空转移。
        self.schedule_inline();
    }

    /// 只登记一轮给等待点（不尝试交给执行器）：丢弃驱动之后的收口用。
    fn schedule_inline(self: &Rc<Self>) {
        *self.inertia.borrow_mut() = Some(Signal::new());
        self.inertia_inline.set(true);
        self.claimed.set(false);
        self.note_loading();
    }

    /// 这一轮是激活就把转移中态置 `Loading`（两个「不设」见 `schedule` 的注释）。
    fn note_loading(self: &Rc<Self>) {
        if self.uid.get().is_some() && self.error.borrow().is_none() {
            let epoch = self.epoch.borrow().clone();
            if self.needs_load(&epoch) {
                self.set_transient(FiberState::Loading);
            }
        }
    }

    fn finish_inertia(self: &Rc<Self>, sig: Rc<Signal<()>>) {
        let _ = self.inertia.borrow_mut().take();
        self.claimed.set(false);
        // 转移任务若被 panic 收口（没走完 drive_transitions 的收尾），转移中态也要清掉。
        self.clear_transient();
        // 这一轮收口了：此刻的 state() 就是真实落点（转移中态已清，error / uid 都写好过）。
        let settled = self.state();
        self.notify_status(settled);
        sig.fire(());
        if self.retrigger.replace(false) {
            self.schedule();
        }
    }

    /// 等当前 inertia 链结束（`await()` / `await_settled()`）。
    ///
    /// 挂在 inertia 信号上（注册 waker，由真实执行器唤醒）。没有执行器接手时，**等待点就是
    /// 唯一的驱动点**：每一轮由它认领（`claimed`）并自己起一份转移 future 来 poll；
    /// 这个 future 归等待方所有（不落进 fiber / 内核），所以不构成强环。
    pub(crate) async fn settled(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        let mut driver: Option<InertiaDriver> = None;
        std::future::poll_fn(move |cx: &mut TaskContext<'_>| loop {
            // 1) 认领这一轮（只允许一个等待点驱动）
            if driver.is_none() {
                if let Some(cell) = weak.upgrade() {
                    let claimable = cell.inertia_inline.get()
                        && !cell.claimed.get()
                        && cell.inertia.borrow().is_some();
                    if claimable {
                        if let Some(sig) = cell.inertia.borrow().clone() {
                            cell.claimed.set(true);
                            driver = Some(InertiaDriver::new(weak.clone(), sig));
                        }
                    }
                }
            }
            // 2) 推进自己手里的那一轮
            if let Some(current) = driver.as_mut() {
                match Pin::new(current).poll(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(()) => driver = None,
                }
                // 这一轮跑完了：**回到 ① 复检**——它可能刚刚又排了新一轮（retrigger /
                // 失败收口的再排），那一轮没有别的驱动者，必须由这里接着认领并驱动。
                // 以前这里落到 ③ 去等新一轮的信号，而那一轮没人 fire（`claimed == false`、
                // 没有执行器）→ 等待方永久 Pending。
                continue;
            }
            // 3) 手里没有可驱动的轮次：等 inertia 的信号（别的驱动者在跑，或还没到认领条件）
            let current = match weak.upgrade() {
                Some(cell) => cell.inertia.borrow().clone(),
                None => None,
            };
            match current {
                None => return Poll::Ready(()),
                Some(sig) => {
                    if sig.poll_ready(cx).is_pending() {
                        return Poll::Pending;
                    }
                    // 信号被点亮（别的驱动者跑完了这一轮）：回到 ① 复检。
                }
            }
        })
        .await
    }

    /// 是否要（重新）激活：epoch 变了，或配置轮次变了（§6.4）。
    fn needs_load(&self, epoch: &Epoch) -> bool {
        epoch != &*self.applied_epoch.borrow()
            || (epoch.is_active()
                && self.config_revision.get() != self.applied_config_revision.get())
    }

    fn accept_activation(&self, epoch: &Epoch, config_revision: u64) {
        *self.applied_epoch.borrow_mut() = epoch.clone();
        self.applied_config_revision.set(config_revision);
    }

    /// 候选解析（K10 的「候选 → 解析」两步）：`internal/config` waterfall → 解析 / 校验。
    ///
    /// `update`、激活（`prepare_config`）与 `Fiber::resolve_config` 三处共用这一份实现与错误
    /// 映射（[`CandidateError`] 把 hook 报错与配置值校验失败分开，调用方各自摊成 API 要求的
    /// 形态）。返回 `(候选原文（waterfall 后、解析前）, ResolvedConfig)`：`update` 的
    /// `internal/update` payload 用前者；`resolve_config` 与激活只用后者。**纯**：不写任何
    /// fiber 字段、不发布、不提交 volatile 引用。
    ///
    /// 只在有插件体的 fiber 上调用（`ops` 在 `spawn_plugin` 时构造）；根 fiber 会得到一条
    /// `internal` 错误（不会 panic）。
    fn resolve_candidate(
        self: &Rc<Self>,
        raw: &Value,
    ) -> Result<(Value, ResolvedConfig), CandidateError> {
        let Some(ops) = self.ops.clone() else {
            return Err(CandidateError::Hook(CordisError::new(
                ErrorCode::Internal,
                "fiber has no plugin configuration to resolve",
            )));
        };
        let fiber = Fiber { cell: self.clone() };
        let candidate = fiber.config_candidate(raw).map_err(CandidateError::Hook)?;
        let resolved = ops
            .resolve_resolved(&candidate, &ResolveOptions::default())
            .map_err(CandidateError::Validation)?;
        Ok((candidate, resolved))
    }

    /// 激活时取这一轮要交给 `apply` 的配置（K10 的惰性解析落点）。
    ///
    /// - 有 raw 输入（`update` 落过）：走 `internal/config` waterfall → 解析 / 校验（此刻 inject
    ///   就绪，hook 可读依赖）→ `ResolvedConfig`；失败给 `Failed`（旧有效值不动）。
    /// - 没有 raw（`ctx.plugin` 直接给的类型化配置）：M1 形态，直通、不解析；导出 / 指纹 / 引用
    ///   在 apply 成功后补（见 `run_load`）。
    ///
    /// 只由 `run_load` 在 `apply` 不是 `None` 时调用（根 fiber 走 `Prepared::Root`，不到这里）。
    fn prepare_config(self: &Rc<Self>) -> PreparedConfig {
        if let Some(initial) = self.initial_config.borrow().clone() {
            return PreparedConfig::Typed(initial);
        }
        let raw = self.config_raw.borrow().clone();
        match self.resolve_candidate(&raw) {
            Ok((_, resolved)) => PreparedConfig::Resolved(resolved),
            Err(error) => PreparedConfig::Failed(error.into_cordis()),
        }
    }

    /// 转移循环：把 fiber 收敛到当前 epoch + 配置轮次对应的状态。
    ///
    /// 全程只持 `Weak<FiberCell>`：每一步在短作用域里 upgrade 出来做完同步判断就丢掉，
    /// **不把强引用带过 await**——否则这一轮转移的 future 就持有它驱动的 fiber。
    /// （`apply` 拿到的 `Context` 会强持 fiber，那是「激活还活着」的正常状态；它由等待方或
    /// 执行器队列持有，见 D-M1-15 的所有权模型。）
    async fn drive_transitions(weak: Weak<FiberCell>) {
        loop {
            let Some(cell) = weak.upgrade() else {
                return;
            };
            let step = cell.next_step();
            // 强引用在块末释放（`cell` 只活到这一行结束）。
            drop(cell);
            match step {
                Step::Settled => break,
                Step::Dispose => {
                    // dispose 路径：清掉本轮的 effect 后置 Disposed（§8.3）。
                    run_unload(&weak).await;
                    if let Some(cell) = weak.upgrade() {
                        *cell.applied_epoch.borrow_mut() = Epoch::Inactive;
                    }
                    break;
                }
                Step::FailedCleanup {
                    epoch,
                    config_revision,
                } => {
                    // Failed 不自动重试：只有 update() 清 error 后重算（K3 边界）。
                    // 失败路径也可能留下待清理的 effect（转移被 panic 收口）：先挂完再收敛。
                    run_unload(&weak).await;
                    let Some(cell) = weak.upgrade() else {
                        return;
                    };
                    *cell.applied_epoch.borrow_mut() = epoch;
                    cell.applied_config_revision.set(config_revision);
                    break;
                }
                Step::Deactivate => {
                    run_unload(&weak).await;
                    let Some(cell) = weak.upgrade() else {
                        return;
                    };
                    *cell.applied_epoch.borrow_mut() = Epoch::Inactive;
                }
                Step::Activate {
                    epoch,
                    config_revision,
                } => {
                    // 需要（重新）激活：先清掉上一代的 effect。
                    run_unload(&weak).await;
                    Self::run_load(&weak, epoch, config_revision).await;
                }
            }
        }
        if let Some(cell) = weak.upgrade() {
            cell.clear_transient();
            // 这一轮收敛了：此刻的 state() 是真实落点（Disposed / Failed / Active / Pending）。
            let settled = cell.state();
            cell.notify_status(settled);
        }
    }

    /// 激活失败收口（apply 报错 / 配置解析失败共用；§8.4、D-M1-16、K10）。
    ///
    /// 先清本轮 effect（`Unloading`），再记 error + 报 `Failed`。**写 error 之前要再查一次代际**：
    /// `run_unload` 会 await（清理 / 依赖方收敛），期间 `dispose()`（清 uid）、`update`（推进
    /// `config_revision`）或依赖变化（epoch 变）都可能取代这一轮；被取代时不写 error、不报
    /// `Failed`（终态之后不再上报，D-M1-29），只把 `applied_epoch` 置 `Inactive` 并返回，
    /// 让转移循环按新目标继续。
    async fn fail_activation(
        weak: &Weak<FiberCell>,
        snapshot_epoch: Epoch,
        snapshot_config_revision: u64,
        error: CordisError,
    ) {
        let Some(cell) = weak.upgrade() else {
            return;
        };
        cell.set_transient(FiberState::Unloading);
        let name = cell.name.clone();
        drop(cell);
        run_unload(weak).await;
        let Some(cell) = weak.upgrade() else {
            return;
        };
        if *cell.epoch.borrow() != snapshot_epoch
            || cell.config_revision.get() != snapshot_config_revision
        {
            // 这一轮已被取代（dispose / update / 依赖变化）：清理已经做了，不写 error、不报 Failed；
            // 与 apply 分支的被取代收口同形——`applied_epoch = Inactive`，循环按新目标重算。
            *cell.applied_epoch.borrow_mut() = Epoch::Inactive;
            return;
        }
        fiber_logger(&cell).log_error_code(
            LogLevel::Error,
            error.code,
            format!("plugin {name} failed: {message}", message = error.message),
        );
        *cell.error.borrow_mut() = Some(error);
        cell.accept_activation(&snapshot_epoch, snapshot_config_revision);
        // 失败可观察（§8.4 的异常路径表）：状态真的到了 Failed 才发 internal/status。
        //
        // **先清转移中态**：`run_unload` 在没有清理工作时早退（不走到它自己的
        // `clear_transient`），这里不补一刀的话 `transient` 还停在 `Unloading`——
        // 事件里的新状态是 Failed、观察者读 `state()` 却是 Unloading（自转），而且
        // `last_status` 已被推到 Failed，收口处那次报 Failed 会被去重吃掉，最终
        // Failed 一条事件都发不出去。
        cell.clear_transient();
        cell.notify_status(FiberState::Failed);
    }

    /// 加载：`Loading` →（解析配置）→ apply →（`Active` / `Failed` / 被取代的 `Unloading`）。
    async fn run_load(
        weak: &Weak<FiberCell>,
        snapshot_epoch: Epoch,
        snapshot_config_revision: u64,
    ) {
        // 先把这一轮要用的东西取出来，然后放掉强引用（`ctx` 里的强引用是 apply 自己拿着的）。
        let prepared = {
            let Some(cell) = weak.upgrade() else {
                return;
            };
            cell.set_transient(FiberState::Loading);
            // 本轮激活的代际：本轮注册的 effect 都带这个 generation（§6.5）。
            cell.effect_generation
                .set(cell.kernel.next_effect_generation());
            // 本轮占用的依赖（K3 的 `_reload`）：写 committed 并登记成它们的依赖方。
            cell.commit_dependencies();
            match cell.apply.clone() {
                None => {
                    // 没有插件体（根 fiber）：直接就绪。
                    if *cell.epoch.borrow() == snapshot_epoch
                        && cell.config_revision.get() == snapshot_config_revision
                    {
                        cell.accept_activation(&snapshot_epoch, snapshot_config_revision);
                    }
                    Prepared::Root
                }
                Some(apply) => match cell.prepare_config() {
                    PreparedConfig::Typed(typed) => {
                        let ctx = Fiber { cell: cell.clone() }.ctx();
                        Prepared::Applied {
                            apply,
                            config: typed,
                            resolved: None,
                            ctx,
                        }
                    }
                    PreparedConfig::Resolved(resolved) => {
                        let config = resolved.typed_any();
                        let ctx = Fiber { cell: cell.clone() }.ctx();
                        Prepared::Applied {
                            apply,
                            config,
                            resolved: Some(resolved),
                            ctx,
                        }
                    }
                    PreparedConfig::Failed(error) => Prepared::ConfigFailed(error),
                },
            }
        };
        let (apply, config, resolved, ctx) = match prepared {
            Prepared::Root => return,
            Prepared::ConfigFailed(error) => {
                // 配置解析失败（K10）：走与 apply 失败同一条收口（`fail_activation`）——写 error 前
                // 会再查一次代际，被 dispose / 新 update / 依赖变化取代时不写 error、不报 Failed；
                // **旧有效值不动**（`resolved` 不写），不自动重试。
                Self::fail_activation(weak, snapshot_epoch, snapshot_config_revision, error).await;
                return;
            }
            Prepared::Applied {
                apply,
                config,
                resolved,
                ctx,
            } => (apply, config, resolved, ctx),
        };
        // 激活期间：apply 拿到的 `Context` 持有它自己的 fiber（在飞行的工作，不是停放任务）。
        let outcome = guard_result(apply(ctx, config.clone())).await;

        let Some(cell) = weak.upgrade() else {
            return;
        };
        if *cell.epoch.borrow() != snapshot_epoch
            || cell.config_revision.get() != snapshot_config_revision
        {
            // 被取代的激活：清理被取代的这一代，但不覆盖新目标（§6.4 Loading → Unloading）。
            cell.set_transient(FiberState::Unloading);
            drop(cell);
            run_unload(weak).await;
            if let Some(cell) = weak.upgrade() {
                *cell.applied_epoch.borrow_mut() = Epoch::Inactive;
            }
            return;
        }
        match outcome {
            Ok(()) => {
                cell.accept_activation(&snapshot_epoch, snapshot_config_revision);
                // 发布点 1（激活成功）：写有效配置（`config_effective` 从 `resolved` 读）。
                //
                // 类型化配置直通这一路没有解析：导出 / 普通值指纹 / volatile 引用在收尾这里补
                // （`to_raw` 的 panic 落在转移任务里，收口与 apply 失败同一条）。
                let resolved = match resolved {
                    Some(resolved) => Some(resolved),
                    None => cell.ops.clone().map(|ops| ops.resolved_from_typed(config)),
                };
                if let Some(resolved) = resolved {
                    *cell.resolved.borrow_mut() = Some(resolved);
                }
            }
            Err(error) => {
                // 失败回滚：清本轮 effect，记 error，不自动重试（§8.4 异常路径表）。
                // 与配置解析失败共用 `fail_activation`（含清理挂起期间的代际复检）。
                drop(cell);
                Self::fail_activation(weak, snapshot_epoch, snapshot_config_revision, error).await;
            }
        }
    }

    /// 这一轮转移要做什么（同步读状态，不带强引用出去）。
    fn next_step(&self) -> Step {
        if self.uid.get().is_none() && !self.is_root {
            return Step::Dispose;
        }
        let epoch = self.epoch.borrow().clone();
        let config_revision = self.config_revision.get();
        // Failed：清残留后把 epoch 与配置轮次记成已处理，避免变成自动重试。
        if self.error.borrow().is_some() {
            return Step::FailedCleanup {
                epoch,
                config_revision,
            };
        }
        if !self.needs_load(&epoch) {
            return Step::Settled;
        }
        if !epoch.is_active() {
            return Step::Deactivate;
        }
        Step::Activate {
            epoch,
            config_revision,
        }
    }
}

/// 一轮转移的下一步（`FiberCell::next_step` 的产物）。
enum Step {
    /// 已收敛，什么都不用做。
    Settled,
    /// 已 dispose：清完残留就收尾。
    Dispose,
    /// Failed：清完残留把这两项记成已处理，然后收尾。
    FailedCleanup { epoch: Epoch, config_revision: u64 },
    /// epoch 不可用：清残留、记 Inactive，再循环。
    Deactivate,
    /// 需要（重新）激活。
    Activate { epoch: Epoch, config_revision: u64 },
}

/// 激活时配置的来源与结果（`FiberCell::prepare_config` 的产物；K10 的惰性解析）。
enum PreparedConfig {
    /// `ctx.plugin` 直接给的类型化配置（还没有 raw 输入）：不解析，直接交给 `apply`。
    Typed(Rc<dyn Any>),
    /// 按 raw 解析出来的配置（`internal/config` waterfall → 解析 / 校验）。
    Resolved(ResolvedConfig),
    /// 配置解析失败（waterfall 报错或校验不过）：激活失败，旧有效值不动。
    Failed(CordisError),
}

/// `run_load` 准备好的这一轮要做什么。
enum Prepared {
    /// 根 fiber（没有插件体）：直接就绪。
    Root,
    /// 解析配置失败：直接走失败收口。
    ConfigFailed(CordisError),
    /// 有插件体：拿解析好的配置去 `apply`。
    Applied {
        apply: ApplyFn,
        /// 交给 `apply` 的类型化配置（类型擦除）。
        config: Rc<dyn Any>,
        /// raw 解析出来的结果（`None` = 类型化配置直通，收尾时再导出 / 算指纹 / 枚举引用）。
        resolved: Option<ResolvedConfig>,
        ctx: Context,
    },
}

/// 卸载：顶层 effect 并发（各自内部逆序串行），并 join 快照前启动的子清理（§8.3）。
///
/// 同样只持 `Weak`：清理 future 自己持 effect 节点，节点对 fiber 只有 `Weak`（`owner`）。
async fn run_unload(weak: &Weak<FiberCell>) {
    // 先等自己提供出去的服务的依赖方清完（K6）：依赖方 teardown 期间仍能读服务，所以自己的
    // effect 只能在这之后清。依赖方的卸载已经排上了——本 fiber 的状态翻出 `Active` 时
    // `notify_status` 会 notify 自己提供的服务。
    wait_for_provision_dependents(weak).await;
    // 再把要清的东西取出来，强引用在块末丢掉。
    let mut waits: Vec<LocalBoxFuture<'static, ()>> = {
        let Some(cell) = weak.upgrade() else {
            return;
        };
        if !cell.has_cleanup_work() {
            // 没有 effect 要清：也把 committed 放掉，否则提供方的退役会一直等这个 fiber。
            cell.release_committed();
            return;
        }
        cell.set_transient(FiberState::Unloading);
        let effects: Vec<Rc<EffectNode>> = std::mem::take(&mut *cell.effects.borrow_mut());
        let pending: Vec<Rc<EffectNode>> = std::mem::take(&mut *cell.pending_cleanups.borrow_mut());
        effects
            .into_iter()
            .rev()
            // 用 EffectCleanupWait 而不是只等信号：清理 future 要有人 poll。
            .chain(pending)
            .map(|node| Box::pin(EffectCleanupWait { node }) as LocalBoxFuture<'static, ()>)
            .collect()
    };
    while !waits.is_empty() {
        join_all(std::mem::take(&mut waits)).await;
        // 清理期间新起的清理（回滚等）也要 join 到收敛。
        let Some(cell) = weak.upgrade() else {
            return;
        };
        let more: Vec<Rc<EffectNode>> = std::mem::take(&mut *cell.pending_cleanups.borrow_mut());
        drop(cell);
        for node in more {
            waits.push(Box::pin(EffectCleanupWait { node }));
        }
    }
    if let Some(cell) = weak.upgrade() {
        // 只清不报：卸载收口之后去哪一态由调用点说（失败路径要等 error 写完才是 Failed，
        // 否则这里会推出一个幻影的 Active）。
        cell.clear_transient();
        // 卸载收尾：放掉本轮占用的依赖（K6）——提供方的退役与卸载都在等这一下。
        cell.release_committed();
    }
}

/// 等本 fiber 的 provisions 的依赖方清完（K6 / §6.3）。
///
/// 走共享的 `service::settle_dependents`：**没有执行器时等待方就是依赖方卸载的驱动点**。
/// 本 fiber 已经没人持有就立刻返回。只取内核句柄，不把 `Rc<FiberCell>` 带过 await。
async fn wait_for_provision_dependents(weak: &Weak<FiberCell>) {
    let Some(kernel) = weak.upgrade().map(|cell| cell.kernel.clone()) else {
        return;
    };
    let provision = weak.clone();
    crate::service::settle_dependents(&kernel, "fiber unload", move || match provision.upgrade() {
        Some(cell) => cell.provision_dependents(),
        None => Vec::new(),
    })
    .await;
}

/// 一轮转移的 future。
///
/// 它只持 `Weak<FiberCell>`——`apply` 起来之后才会经它拿到的 `Context` 强持 fiber（那是「激活
/// 还活着」的正常状态）。**它归驱动它的人所有**：有执行器时是执行器队列里的任务，没有执行器时是
/// 等待点（`FiberCell::settled` 起的 `InertiaDriver`）。没有任何长期对象存它，所以不成环。
fn inertia_task(weak: Weak<FiberCell>, sig: Rc<Signal<()>>) -> LocalBoxFuture<'static, ()> {
    Box::pin({
        let drive_weak = weak.clone();
        let panic_weak = weak.clone();
        let finish_weak = weak;
        async move {
            guard_unit(
                async move { FiberCell::drive_transitions(drive_weak).await },
                move |payload| {
                    // 转移里的一次 unwind：记日志 + 记成 fiber 失败 + 回滚本轮 effect（D-M1-16）。
                    let Some(cell) = panic_weak.upgrade() else {
                        return;
                    };
                    let error = CordisError::new(
                        ErrorCode::PluginPanicked,
                        format!("fiber transition panicked: {payload}"),
                    );
                    fiber_logger(&cell).log_error_code(
                        LogLevel::Error,
                        error.code,
                        error.message.clone(),
                    );
                    if cell.error.borrow().is_none() {
                        *cell.error.borrow_mut() = Some(error);
                    }
                    // 再排一轮转移：`drive_transitions` 的 Failed 分支会先把残留清理挂完。
                    cell.retrigger_for_cleanup();
                    // 同样先清转移中态再报：panic 可能发生在 `Loading` / `Unloading` 里，
                    // 不清就会报出「新状态与 state() 对不上」的一条事件。报的状态取清完瞬态后
                    // 的真实落点（error 已写 → Failed；fiber 已经 dispose → Disposed）。
                    cell.clear_transient();
                    let settled = cell.state();
                    cell.notify_status(settled);
                },
            )
            .await;
            // 收尾：fiber 还在就交给它（清 inertia、发信号、必要时再排一轮）；
            // 已经被丢光就只点亮信号——此时没有等待方，也没有状态要收。
            match finish_weak.upgrade() {
                Some(cell) => cell.finish_inertia(sig),
                None => sig.fire(()),
            }
        }
    })
}

/// 一轮转移的驱动句柄：**等待点手里的一份**（没有执行器时）与**交给执行器的那份**是同一个类型。
///
/// 两支的 `Drop` 收口必须对称（D-M1-17 的驱动不变量）：谁驱动这一轮谁负责「被丢掉时收口」——
/// 等待方被 drop、执行器（连同队列里的任务）被 drop，都走 `FiberCell::abort_inertia`：
/// 清 `inertia`、发信号唤醒别的等待方、记一条 warn，然后重新排一轮（那一轮在没执行器时由
/// 下一个等待点认领并驱动）。
struct InertiaDriver {
    fut: LocalBoxFuture<'static, ()>,
    weak: Weak<FiberCell>,
    sig: Rc<Signal<()>>,
    done: bool,
}

impl InertiaDriver {
    fn new(weak: Weak<FiberCell>, sig: Rc<Signal<()>>) -> Self {
        Self {
            fut: inertia_task(weak.clone(), sig.clone()),
            weak,
            sig,
            done: false,
        }
    }
}

impl Future for InertiaDriver {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<()> {
        match self.fut.as_mut().poll(cx) {
            Poll::Ready(()) => {
                self.done = true;
                Poll::Ready(())
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for InertiaDriver {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        match self.weak.upgrade() {
            Some(cell) => cell.abort_inertia(self.sig.clone()),
            None => self.sig.fire(()),
        }
    }
}

fn fiber_logger(cell: &Rc<FiberCell>) -> Logger {
    Logger::new(Rc::from("cordis.fiber"), cell.uid(), cell.kernel.clone())
}

/// 插件 fiber 的句柄（`Clone`；内部 `Rc`，不是值对象）。
#[derive(Clone)]
pub struct Fiber {
    pub(crate) cell: Rc<FiberCell>,
}

impl std::fmt::Debug for Fiber {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fiber")
            .field("name", &self.name())
            .field("uid", &self.uid())
            .field("state", &self.state())
            .field("revision", &self.revision())
            .finish()
    }
}

impl Fiber {
    /// 当前六态（§6.4 的判定顺序）。
    pub fn state(&self) -> FiberState {
        self.cell.state()
    }

    /// 激活失败的原因；只有 `update()` 清（K4 边界）。
    ///
    /// 形态说明：§7.1 的示意签名写 `Option<&CordisError>`，但状态在 `RefCell` 里、
    /// 借用跨不过回调重入（与 D-M1-01 同一个原因），所以返回克隆值。
    pub fn error(&self) -> Option<CordisError> {
        self.cell.error.borrow().clone()
    }

    /// fiber 身份；dispose 后为 `None`（状态判定的第一条）。
    pub fn uid(&self) -> Option<u64> {
        self.cell.uid()
    }

    /// fiber 名字：M1 里就是插件名（`ctx.inject` 的匿名插件是 `anonymous`），根 fiber 是 `root`。
    ///
    /// K4 的「取自最近的有名祖先」在 M1 落不了地：§6.2 的 Context 没有 name 字段，
    /// 这一项连同 `internal/plugin` 的命名规则一起留给后续里程碑。
    pub fn name(&self) -> &str {
        &self.cell.name
    }

    /// 依赖声明（K3 的诊断面；internal/plugin 的监听者读它）。
    pub fn inject(&self) -> Inject {
        self.cell.inject.borrow().clone()
    }

    /// 追加一个依赖（`internal/plugin` 监听者的接缝，T-LIFE-07）：注册期追加的依赖进本轮解析。
    ///
    /// 激活之后追加要等下一次依赖重算（服务变化触发的 notify）才生效：那时新依赖还没有实现
    /// 就在 epoch 重算时停在 `Pending`，有实现则重挂整个 fiber。
    pub fn add_inject(&self, name: &str) {
        self.cell.inject.borrow_mut().push(name);
    }

    /// 追加一个带 intercept 配置的依赖（`internal/plugin` 监听者的接缝；M2 的 loader 拦截）：
    /// 名字不在依赖表里时一并加进去，配置记在这条依赖上供提供方的 check 读
    /// （`Inject::with_intercept` 的同一份语义；entry 的 `inject: { loader: { await: true } }` 走这里）。
    pub fn add_inject_intercept(&self, name: &str, value: crate::InterceptValue) {
        self.cell.inject.borrow_mut().set_intercept(name, value);
    }

    /// 两个句柄是不是同一条 fiber（`Rc` 指针相等；`Clone` 出来的句柄相等，不同 fiber 不等）。
    ///
    /// loader 的「自 dispose 判定」第 3 条（设计 §8.9）靠它区分「entry 的根 fiber」与「entry 的
    /// 子插件 fiber」：entry 记着自己那条根 fiber 的句柄（`Entry::fiber`），子插件 fiber 不是它。
    pub fn same_fiber(&self, other: &Fiber) -> bool {
        Rc::ptr_eq(&self.cell, &other.cell)
    }

    /// 这条 fiber 的插件身份是否还在内核的运行记录里（K7）。
    ///
    /// `false` 表示插件身份已经被删掉（上游是 `!ctx.registry.has(fiber.runtime.callback)`：
    /// hmr / 动态后端删除走「先删插件身份、再 dispose fiber」，用户手动 `dispose` 是相反的
    /// 顺序）。loader 的「自 dispose 判定」第 4 支（设计 §8.9）用它在 teardown 视图里跳过
    /// 「插件被删」引起的 dispose——那种 dispose 不是用户手动停用，不该把 entry 写成 disabled。
    ///
    /// M2 没有删除插件身份的入口（hmr / 动态后端删除在 M3），所以今天对任何 fiber 都返回
    /// `true`（根 fiber 也是：它没有插件体）。
    pub fn plugin_registered(&self) -> bool {
        self.cell.plugin_registered()
    }

    /// 激活轮次（`restart()` 递增，进 epoch）。
    pub fn revision(&self) -> u64 {
        self.cell.revision.get()
    }

    /// 配置更新轮次（`update()` 递增；不进 epoch，见模块注释）。
    pub fn config_revision(&self) -> u64 {
        self.cell.config_revision.get()
    }

    /// 原始配置文本（API-19）：不求值不校验的原始输入，保留到下次激活。
    ///
    /// 写入点：`update()` 落它（`internal/commit` 也落原始值）；`ctx.plugin(plugin, config)`
    /// 直接给的**类型化**配置没有 raw 输入（Loader 才拿得到 entry 的 `options.config`），
    /// 在 `update` 之前这里保持 `Value::Null`。
    pub fn config_raw(&self) -> Value {
        self.cell.config_raw.borrow().clone()
    }

    /// 最近一次激活实际用的配置（API-19）：**有效值的可序列化形状**（`to_raw()` 导出，
    /// volatile 字段是当时快照的内容值）。
    ///
    /// 发布点只有两个：激活成功、`update` 成功且走「重挂」分支；**保留实例的更新（`Retain`）不写它**
    /// （M1 语义保留；这是对 dsh K10 的有意分歧：上游 `fiber.ts` 的 publish 在 veto / 保留实例
    /// 分支也发布 `_effectiveConfig`，见设计 §7.1.1 与 `tests/events.rs` 的 `s_evt_06`）。
    /// 还没发布过（未激活 / 激活失败且从未成功过）是 `None`。候选解析失败不污染它。
    pub fn config_effective(&self) -> Option<Value> {
        self.cell
            .resolved
            .borrow()
            .as_ref()
            .map(|resolved| resolved.effective_raw().clone())
    }

    /// 配置适配器（D-M2-13）：类型擦除的 schema 驱动操作接缝（`spawn_plugin` 时由 `P::Config`
    /// 构造）。根 fiber 没有插件体 → `None`。
    pub fn config_ops(&self) -> Option<Rc<ConfigOps>> {
        self.cell.ops.clone()
    }

    /// 运行中配置的普通值指纹（`ResolvedConfig::ordinary`：volatile 路径是固定哨兵）。
    ///
    /// 发布点只有两个（激活成功 / `update` 走重挂分支），所以还没发布过时是 `None`。
    /// loader 的 volatile 提交用它与候选的 `ResolvedConfig::ordinary` 比「普通有效值是否变了」
    /// （设计 §8.2 第 4 步）：普通值没变才走提交，变了退回普通重挂路径。
    pub fn config_ordinary(&self) -> Option<Value> {
        self.cell
            .resolved
            .borrow()
            .as_ref()
            .map(|resolved| resolved.ordinary().clone())
    }

    /// 运行中配置的 volatile 引用（`ResolvedConfig::refs`：`(路径, 类型擦除句柄)`）。
    ///
    /// 还没发布过时是空列表。loader 的 volatile 提交按路径找这枚旧引用、用候选的新值
    /// `VolatileHandle::assign` 换掉快照（设计 §8.2 第 4 步；监听者先读到新值再收事件）。
    pub fn config_refs(&self) -> Vec<(ConfigPath, VolatileHandle)> {
        self.cell
            .resolved
            .borrow()
            .as_ref()
            .map(|resolved| resolved.refs().to_vec())
            .unwrap_or_default()
    }

    /// 只落原始配置（+ `config_revision`）：不校验、不解析、不改有效值 / `error`、不发任何事件。
    ///
    /// 上游 `Fiber.rawConfig` 的 setter：loader 的 volatile-only 更新路径用它把新 raw 留下来等
    /// 下次激活（设计 §8.2 第 4 步），此刻运行中的有效配置与引用都不动。`ctx.plugin` 直接给的
    /// 初始类型化配置就此退场（此后激活按 raw 解析，与 `Fiber::update` 写 raw 时同一口径）。
    pub fn set_config_raw(&self, raw: Value) {
        *self.cell.config_raw.borrow_mut() = raw;
        self.cell.initial_config.borrow_mut().take();
        self.cell
            .config_revision
            .set(self.cell.config_revision.get() + 1);
    }

    /// 重算依赖 epoch（对齐 dsh 的 `_checkImpl` + `_refresh`）：按当前作用域 / 服务表重新解析
    /// 本 fiber 的每个依赖，epoch 变了就排一轮转移（依赖变化 → 卸载 / 重载）。返回 epoch 是否变了。
    ///
    /// 作用域表（isolate / intercept）换过之后由 `loader/patch-context` 的默认终端调用（P10：
    /// 先刷依赖再 `update(config, no_save)`，于是新的 provider 参与重解析；设计 §8.2 第 6 步）。
    pub fn refresh_dependencies(&self) -> bool {
        self.cell.refresh()
    }

    /// 候选解析（API-19）：走 `internal/config` waterfall → 解析 → 返回 `ResolvedConfig`。
    ///
    /// **纯函数**：不发布结果、不换 raw、不提交 volatile 引用、不动 `state` / `error` /
    /// `config_revision` 等任何可观察字段；连续调用两次结果相同。loader 的 volatile 提交与
    /// diff 都建立在它上面（T-VOL-06、T-LV-12）。
    ///
    /// # Errors
    ///
    /// - 配置不合法：`Config::validate` / schema 拒绝时返回 `ValidationError`（带路径的 issues）。
    /// - `internal/config` 的 hook 报错：折叠成一条 `ValidationError`（API-19 只给这一个错误
    ///   形态；hook 错误的 `code` 与消息进消息正文）。
    /// - 根 fiber（没有配置类型）：返回一条 `ValidationError`（消息带 `internal:` 码）。
    ///
    /// 与 `update` / 激活共用 `FiberCell::resolve_candidate` 这一份「候选 → 解析」实现。
    pub fn resolve_config(&self, candidate: &Value) -> Result<ResolvedConfig, ValidationError> {
        let (_, resolved) = self
            .cell
            .resolve_candidate(candidate)
            .map_err(CandidateError::into_validation)?;
        Ok(resolved)
    }

    /// 走 `internal/config` waterfall（K10）：返回解析前的候选原文。失败把 hook 的错误上抛。
    fn config_candidate(&self, raw: &Value) -> Result<Value, CordisError> {
        let fallback = raw.clone();
        dispatch_waterfall(
            &self.cell.kernel,
            &internal::config(),
            ConfigEvent::new(self.clone(), raw.clone()),
            &DispatchScope::Unfiltered,
            move || fallback,
        )
    }

    /// effect 诊断树（顶层条目，对应 dsh 的 `getEffects()`）。
    pub fn effects(&self) -> Vec<EffectSnapshot> {
        self.cell
            .effects
            .borrow()
            .iter()
            .map(|node| snapshot(node, None))
            .collect()
    }

    /// 本 fiber 自己的上下文（`parent.extend` + 绑定 fiber，§6.4）。
    pub fn ctx(&self) -> Context {
        Context::from_parts(
            self.cell.ctx_id,
            self.cell.parent_node.upgrade(),
            self.cell.clone(),
            self.cell.scope_node.clone(),
            self.cell.kernel.clone(),
        )
    }

    /// 等当前 inertia 链结束，并把启动错误重抛（§6.4；改名以避开关键字）。
    ///
    /// # Errors
    ///
    /// 这一轮激活失败时返回 fiber 记录的 `error`（`plugin.*` / `config.invalid` /
    /// `lifecycle.*`，见 §7.3）；成功收敛返回 `Ok(())`。
    ///
    /// # Cancel safety
    ///
    /// 丢弃（drop）这个 future 的语义，其余三个公开 future（`restart` / `update` / `dispose`）
    /// 都在这条口径上（它们各自只补一句差异，见各自的小节）。
    ///
    /// - **没有执行器**：等待点就是这一轮的驱动者，丢弃它 = 中止在飞的那一轮（在飞行的 `apply` 被丢掉）
    ///   并立刻重排一轮。下一个等待点会**先 `run_unload` 清掉半注册的 effect，再 `apply` 一次**——
    ///   所以无执行器时 `apply` 可能重跑一次（`calls` 从 1 变 2，半注册的 effect 计数为 1）。
    /// - **有执行器**：这一轮在执行器队列里，丢弃等待方**不影响它**，`apply` 不重跑。
    /// - 丢弃等待方时会记一条 `warn` 并重排一轮（`abort_inertia`）；
    ///   用例：`tests/liveness.rs::a_waiter_after_an_aborted_round_is_woken_and_converges`（无执行器）、
    ///   `tests/liveness.rs::dropping_a_waiter_with_an_executor_does_not_replay_apply`（有执行器）。
    pub fn await_settled(&self) -> impl Future<Output = Result<(), CordisError>> + 'static {
        let cell = self.cell.clone();
        async move {
            cell.settled().await;
            cell.error.borrow().clone().map_or(Ok(()), Err)
        }
    }

    /// 重算一轮：`revision + 1` → 重算 epoch → 等收敛。`restart()` 不清 error（K3 边界）。
    ///
    /// # Cancel safety
    ///
    /// 同 [`Fiber::await_settled`] 的「Cancel safety」小节（丢弃即中止在飞一轮并重排，
    /// 无执行器时 `apply` 可能重跑一次）；追加一条差异：`revision` 已经 +1 的那部分
    /// **不回滚**。
    ///
    /// # Errors
    ///
    /// - `lifecycle.inactive_context`：fiber 已 dispose。
    /// - 收敛后仍有 `error` 时原样重抛（`restart()` 不清 error，所以 `Failed` 的 fiber
    ///   会继续返回同一条错误，要 `update()` 才能恢复）。
    pub fn restart(&self) -> impl Future<Output = Result<(), CordisError>> + 'static {
        let cell = self.cell.clone();
        async move {
            if cell.uid.get().is_none() {
                return Err(inactive_context("restart"));
            }
            cell.revision.set(cell.revision.get() + 1);
            let _ = cell.refresh();
            cell.settled().await;
            cell.error.borrow().clone().map_or(Ok(()), Err)
        }
    }

    /// 换配置（K10 两段式）：**未激活的 fiber 上只落 raw + `config_revision`**（不解析、不报错，
    /// 解析推迟到激活）；**已挂上依赖的 fiber 上**先解析候选（`internal/config` waterfall → 校验），
    /// 再 `internal/commit` 落原始值、走 `internal/update` waterfall，按结果落字段。
    ///
    /// 两条路都派发 `internal/commit`（落原始输入）：观察者报错就让整次更新失败、**一个字段都不写**
    /// （对 loader 卡的回写监听有实际影响：pending fiber 上也会收到 commit）。未激活那一路**不走**
    /// `internal/update` waterfall（没有实例可保留；与上游 `fiber.ts` 的 `update` 一致）。
    ///
    /// `update()` 是唯一清 error 的入口（K4 边界），所以它也把 `Failed` 的 fiber 救回来：
    /// 清 error 之后配置轮次变了，驱动会真的重新走一次激活。
    ///
    /// 有效值（`config_effective`）的发布：`update` 成功且走「重挂」分支时写；`Retain` 分支
    /// （`internal/update` 跳过 `next`）**不写**（M1 语义保留：不重挂、不清 error、不推进轮次）。
    ///
    /// # Cancel safety
    ///
    /// 同 [`Fiber::await_settled`] 的「Cancel safety」小节；追加一条差异：配置已经写进去的
    /// 那部分**不回滚**（`config_raw` / `config_effective` / `error` 保持写入后的状态）。
    ///
    /// 失败时的字段口径：`internal/config` / `internal/commit` / `internal/update` 三条链上
    /// 任一观察者报错、或候选校验不过，都让这次更新整体失败，**一个字段都不写**
    /// （`config_raw` / `config_effective` / `config_revision` / `error` 全保持原值，连续失败也不漂）。
    ///
    /// # Errors
    ///
    /// - `lifecycle.inactive_context`：fiber 已 dispose。
    /// - `config.invalid`：候选被拒绝（只在已挂上依赖的 fiber 上解析；此时不改任何状态）。
    /// - `internal`：根 fiber 没有插件体、也就没有可校验的配置；或 `internal/commit` 的观察者报错
    ///   （聚合后的 `internal` 码，`details` 每条是 `<code>: <message>`）与 `internal/update` 的
    ///   hook 报错（保留 hook 自己的码）。
    /// - 重新激活失败时返回该次激活的错误。
    pub fn update(&self, config: Value) -> impl Future<Output = Result<(), CordisError>> + 'static {
        self.update_with(config, false)
    }

    /// 同 [`Fiber::update`]，但**不派发 `internal/commit`**（上游 `update(config, noSave = true)`）。
    ///
    /// loader 的 `loader/patch-context` 默认终端用它重挂 entry 的 fiber：真正要落盘的回写由
    /// 「谁发起的更新」负责（entry 侧的 `Entry::update` 已经改了 options，或者插件自己调的是
    /// 带 commit 的 `update`），重挂这一步不该再触发一次回写（设计 §8.2 第 6 步；
    /// `internal/commit` 的监听者是 loader 侧的 L12 回写）。
    ///
    /// 其余语义（候选解析、`internal/update` waterfall、字段口径与失败路径、发布点）与
    /// [`Fiber::update`] 完全一致。
    ///
    /// # Errors
    ///
    /// 同 [`Fiber::update`]；唯一的差别是 `internal/commit` 的观察者不会有机会报错。
    pub fn update_no_save(
        &self,
        config: Value,
    ) -> impl Future<Output = Result<(), CordisError>> + 'static {
        self.update_with(config, true)
    }

    fn update_with(
        &self,
        config: Value,
        no_save: bool,
    ) -> impl Future<Output = Result<(), CordisError>> + 'static {
        let cell = self.cell.clone();
        async move {
            if cell.uid.get().is_none() {
                return Err(inactive_context("update"));
            }
            if cell.ops.is_none() {
                // 根 fiber 没有插件体，也就没有可校验的配置（不用 plugin.invalid，
                // 那是「插件形态非法」，与这里语义不符）。
                return Err(CordisError::new(
                    ErrorCode::Internal,
                    "fiber has no plugin configuration to update",
                ));
            };
            let fiber = Fiber { cell: cell.clone() };
            // 「已挂上依赖」判定：epoch 不是 Active（缺依赖 / 依赖已失）的 fiber 不解析，只落 raw。
            let loaded = cell.epoch.borrow().is_active();
            // 1) 解析候选（只在已挂上依赖时）：`internal/config` waterfall → 校验 / 解析，与激活 /
            //    `resolve_config` 共用 `resolve_candidate`。
            //    这一步是纯的：校验不过 / hook 报错就返回，一个字段都不改（K10 的「候选失败不污染」）。
            //    未激活的 fiber 推迟到激活时再解析（D-M2-12 的惰性）。
            let resolved = if loaded {
                Some(
                    cell.resolve_candidate(&config)
                        .map_err(CandidateError::into_cordis)?,
                )
            } else {
                None
            };
            // 2) internal/commit：落**原始值**（原始输入，不是 waterfall 的输出；K10 的 raw 保留）。
            //    观察者失败就中止更新——此刻还一个字段都没写，所以中止之后状态确实不变。
            //    `no_save` 那一趟（`update_no_save`）跳过这一步：重挂不该再触发回写。
            if !no_save {
                if let Err(error) = dispatch_emit(
                    &cell.kernel,
                    &internal::commit(),
                    CommitEvent::new(fiber.clone(), config.clone()),
                    &DispatchScope::Unfiltered,
                ) {
                    return Err(CordisError::from(error));
                }
            }
            if let Some((candidate, resolved)) = resolved {
                // 3) internal/update waterfall：这条 fiber 自己的 hook 链（K9），不调 next 即保留实例。
                //    **写入都在它之后**：hook 返回 Err 就整条链上抛，一个字段都不改（不会留
                //    「config_raw 是新值、config_effective 还是旧值」那种半截状态）。
                let decision = dispatch_waterfall(
                    &cell.kernel,
                    &internal::update(),
                    UpdateEvent::new(fiber, candidate),
                    &DispatchScope::Filtered {
                        ctx: Fiber { cell: cell.clone() }.ctx(),
                    },
                    || UpdateDecision::Apply,
                )?;
                // 4) 落字段：commit 已过，原始值总归要落（K10 的「commit 落原始值」）。
                //    原始值一落，`ctx.plugin` 给的初始类型化配置就退场（此后激活按 raw 解析）。
                *cell.config_raw.borrow_mut() = config;
                cell.initial_config.borrow_mut().take();
                if decision == UpdateDecision::Retain {
                    // 保留实例：不重挂、不清 error、不推进配置轮次、不写 effective（还是上次激活值）。
                    return Ok(());
                }
                // 发布点 2（update 成功且走「重挂」分支）：写有效配置，再清 error、推进轮次、重挂。
                *cell.resolved.borrow_mut() = Some(resolved);
                cell.config_revision.set(cell.config_revision.get() + 1);
                *cell.error.borrow_mut() = None;
                // 配置轮次变了就要重挂，而 epoch 可能没变：只有 refresh 没排转移时才补排一次，
                // 免得每次 update 都多起一条空转移。
                if !cell.refresh() {
                    cell.schedule();
                }
                // 状态观测点放在这里：清 error 之后要去哪一态由 refresh / schedule → note_loading
                // 决定（Failed → Loading），所以不在这里抢报一个还没到的状态——此刻的 state() 已是
                // 真实落点（要么是 note_loading 置的 Loading，要么是派生出来的 Pending）。
                let settled = cell.state();
                cell.notify_status(settled);
                cell.settled().await;
                cell.error.borrow().clone().map_or(Ok(()), Err)
            } else {
                // 未激活（依赖未就绪）：只落 raw + `config_revision`，不解析、不报错（D-M2-12）。
                // 不排转移：没有激活可做（依赖就绪时 `refresh` 会按新 raw 解析）。
                *cell.config_raw.borrow_mut() = config;
                cell.initial_config.borrow_mut().take();
                cell.config_revision.set(cell.config_revision.get() + 1);
                *cell.error.borrow_mut() = None;
                // 清 error 之后状态可能从 Failed 回到 Pending：按真实落点报一条。
                let settled = cell.state();
                cell.notify_status(settled);
                cell.error.borrow().clone().map_or(Ok(()), Err)
            }
        }
    }

    /// 卸载并置 `Disposed`；返回时该 fiber 的所有 effect 已完成清理（§10.2 的卸载收敛判据）。
    ///
    /// 根 fiber 的 `dispose()` 等于 `restart()`（K4）。
    ///
    /// # Cancel safety
    ///
    /// 同 [`Fiber::await_settled`] 的「Cancel safety」小节；追加一条差异：
    /// `uid` 一清就已经是 `Disposed`（不可逆），但**卸载还要靠驱动**——
    /// 丢弃 future 不等于「卸载已完成」，要等一次新的 `dispose()` / `await_settled()`。
    pub fn dispose(&self) -> impl Future<Output = ()> + 'static {
        let cell = self.cell.clone();
        async move {
            if cell.is_root {
                let _ = Fiber { cell: cell.clone() }.restart().await;
                return;
            }
            if cell.uid.get().is_none() {
                cell.settled().await;
                return;
            }
            cell.uid.set(None);
            // uid 一清，状态就该按 §6.4 判定顺序第一条给出 `Disposed`：之前排好但没跑的那一轮
            // 留下的 `Loading` 不能盖住它。
            cell.clear_transient();
            // 次序照 §8.3 第 1 步：uid 清空 → 发 internal/plugin（disposed 视图）→ 摘运行记录 →
            // epoch 变 Inactive → 发 internal/status（Disposed）。teardown 通知的失败被隔离
            // （T-LIFE-09）：单个观察者失败不影响所有者清理与其它观察者。
            //
            // **有意如此**：teardown 通知发在 `runtime.detach` 之前，所以观察者此刻还能在运行
            // 记录里看到自己这条 fiber（同名插件此时再装一条会与「即将被摘掉的这条」短暂共存）。
            // 这是 §8.3 第 1 步的次序（先通知、再摘记录），M1 没有消费者依赖它。
            let raw = cell.config_raw.borrow().clone();
            let teardown = dispatch_emit(
                &cell.kernel,
                &internal::plugin(),
                PluginEvent::new(Fiber { cell: cell.clone() }, PluginPhase::Disposed, raw),
                &DispatchScope::Unfiltered,
            );
            if let Err(error) = teardown {
                fiber_logger(&cell).log_error_code(
                    LogLevel::Warn,
                    ErrorCode::Internal,
                    format!(
                        "internal/plugin teardown observers failed: {error}",
                        error = CordisError::from(error)
                    ),
                );
            }
            if let Some(runtime) = &cell.runtime {
                runtime.detach(&cell);
            }
            *cell.epoch.borrow_mut() = Epoch::Inactive;
            // 状态收口：观察者读到的 fiber 已经是最终的 Disposed 视图。
            cell.notify_status(FiberState::Disposed);
            cell.schedule();
            cell.settled().await;
        }
    }
}

/// 造一个插件 fiber：校验调用方 → 复用运行记录 → 建子上下文 → 挂到父 fiber 的 effect → 起转移。
// 理由同 `new_plugin`：入参就是「创建一条插件 fiber 需要的东西」逐项，没有可合并的
// 重复语义。
#[allow(clippy::too_many_arguments)]
pub(crate) fn create_plugin_fiber(
    parent: &Context,
    name: Rc<str>,
    inject: Inject,
    apply: ApplyFn,
    ops: Rc<ConfigOps>,
    config: Rc<dyn Any>,
    key: PluginKey,
) -> Result<Fiber, CordisError> {
    let parent_cell = parent.fiber_cell();
    parent_cell.assert_can_attach_plugin()?;
    let kernel = parent_cell.kernel.clone();
    let runtime = kernel.intern_runtime(key, name);
    // 同一插件的多个 fiber 共用同一条运行记录与名字（K7）。
    let name = runtime.name();
    let uid = kernel.next_fiber_uid();
    let ctx_id = kernel.next_ctx_id();
    let cell = FiberCell::new_plugin(
        uid,
        ctx_id,
        name.clone(),
        parent,
        kernel.clone(),
        inject,
        apply,
        ops,
        config,
        runtime.clone(),
    );
    let child = Fiber { cell: cell.clone() };
    // 子 fiber 的 disposer 由父 fiber 的 effect 拥有（K4）。
    let owned = {
        let handle = child.clone();
        Disposer::from_future(async move {
            handle.dispose().await;
        })
    };
    let label = format!("plugin:{name}");
    let ownership = parent.effect(&label, |_scope| Ok(owned))?;
    runtime.attach(&cell);
    // 发布 internal/plugin（§8.1 第 2 步）：此时子 fiber 仍是 PENDING 视图；监听者可以改它的
    // 依赖（T-LIFE-07）。发布同步失败 → 回滚父子的所有权与运行记录后把错误上抛（T-LIFE-08）。
    // 先把原文取出来：§borrow()§ 的临时量活到整条语句结束，别让它在派发期间还占着。
    let raw = cell.config_raw.borrow().clone();
    let published = dispatch_emit(
        &kernel,
        &internal::plugin(),
        PluginEvent::new(child.clone(), PluginPhase::Pending, raw),
        &DispatchScope::Unfiltered,
    );
    if let Err(error) = published {
        rollback_unpublished(parent, &ownership, &cell);
        return Err(CordisError::from(error));
    }
    // 发布期间父 fiber 被 dispose / 进入卸载（T-LIFE-11）：创建中止，已登记的父子所有权与
    // 运行记录一起回滚，子 fiber 立刻收敛成 Disposed（不留未发布的半成品）。
    if let Err(error) = parent_cell
        .assert_can_attach_plugin()
        .and_then(|()| parent_cell.assert_can_register_effect())
    {
        rollback_unpublished(parent, &ownership, &cell);
        return Err(error);
    }
    cell.refresh();
    Ok(child)
}

/// 回滚一个还没发布完的子 fiber（`internal/plugin` 发布失败、或父在发布期间被 dispose）。
///
/// 三件事一起收：父子所有权那条 effect 摘表、运行记录摘掉、子 fiber 立刻置 `Disposed`
/// （它还没激活过，没有 effect 要清，摘完就是静默的）。
pub(crate) fn rollback_unpublished(parent: &Context, ownership: &Disposer, cell: &Rc<FiberCell>) {
    rollback_registered_effect(parent, ownership);
    cell.uid.set(None);
    *cell.epoch.borrow_mut() = Epoch::Inactive;
    if let Some(runtime) = &cell.runtime {
        runtime.detach(cell);
    }
    cell.clear_transient();
    cell.notify_status(FiberState::Disposed);
}

/// 插件体装载（API-3）：把 `Plugin` 擦除成运行记录 + fiber。
pub(crate) fn spawn_plugin<P: crate::plugin::Plugin>(
    parent: &Context,
    plugin: P,
    config: P::Config,
) -> Result<Fiber, CordisError> {
    let name: Rc<str> = Rc::from(plugin.name());
    let inject = plugin.inject();
    let plugin = Rc::new(plugin);
    let apply_plugin = plugin.clone();
    let apply: ApplyFn =
        Rc::new(
            move |ctx: Context, raw: Rc<dyn Any>| match raw.downcast::<P::Config>() {
                Ok(typed) => apply_plugin.clone().apply(ctx, (*typed).clone()),
                Err(_) => Box::pin(async {
                    Err(CordisError::new(
                        ErrorCode::PluginInvalid,
                        "plugin config type mismatch",
                    ))
                }) as LocalBoxFuture<'static, Result<(), CordisError>>,
            },
        );
    // 类型擦除接缝（D-M2-13）：五个 schema 驱动操作由 `P::Config` 构造一次，fiber 只经它做
    // 解析 / 导出 / 回写形状 / volatile 引用枚举（替掉 M1 的 `ConfigBuilder` / `ConfigExporter`）。
    let ops = ConfigOps::new::<P::Config>();
    let key: PluginKey = (std::any::TypeId::of::<P>(), name.clone());
    create_plugin_fiber(parent, name, inject, apply, ops, Rc::new(config), key)
}
