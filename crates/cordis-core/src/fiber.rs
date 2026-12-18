//! Fiber 六态与转移（API-6；K3、K4、K7）。
//!
//! **状态判定顺序不能换**（§6.4）：1) `uid` 为 `None` → `Disposed`；2) `error` 有值 → `Failed`；
//! 3) `epoch` 非 `Inactive` → `Active`；4) 否则 → `Pending`。转移中态（`Loading` /
//! `Unloading`）由转移代码显式设置，不由上式推导（并优先于推导值）。
//!
//! **epoch 与 config_revision 分开**（§6.4，m2）：`epoch = Active{revision, 依赖的 impl uid}` 是「依赖是否
//! 就绪且未变」的判定值；`config_revision` 只表示配置被更新过（`update()` 递增），用于
//! 「被取代的更新不覆盖缓存」与「配置变了要重挂」。两者任一变化都要重新激活。

use std::any::Any;
use std::cell::{Cell as StdCell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::task::{Context as TaskContext, Poll};

use futures_util::future::{join_all, LocalBoxFuture};
use serde_json::Value;

use crate::config::Config;
use crate::context::{Context, ContextNode, InterceptOverlay, Label, ScopeOverlay, ServiceName};
use crate::effect::{
    rollback_registered_effect, snapshot, Disposer, EffectCleanupWait, EffectNode, EffectSnapshot,
};
use crate::error::{inactive_context, inactive_effect, CordisError, ErrorCode};
use crate::event::{dispatch_emit, dispatch_waterfall, EventScope};
use crate::inject::Inject;
use crate::internal::{
    self, CommitEvent, ConfigEvent, PluginEvent, PluginPhase, StatusEvent, UpdateDecision,
    UpdateEvent,
};
use crate::kernel::{guard_result, guard_unit, KernelState, PluginKey, Signal};
use crate::logger::{LogLevel, Logger};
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

/// 配置构造：把配置原文校验成类型化配置（类型擦除）。
pub(crate) type ConfigBuilder = Rc<dyn Fn(&Value) -> Result<Rc<dyn Any>, CordisError>>;

/// 配置导出：把类型化配置导回配置原文（写 `Fiber::config_effective`，§6.4）。
pub(crate) type ConfigExporter = Rc<dyn Fn(&Rc<dyn Any>) -> Value>;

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

/// Fiber 的内部状态（`Rc<RefCell>`，`!Send`）。
pub(crate) struct FiberCell {
    uid: StdCell<Option<u64>>,
    ctx_id: u64,
    is_root: bool,
    name: Rc<str>,
    parent_node: Weak<ContextNode>,
    scope: Option<Rc<ScopeOverlay>>,
    intercept: Option<Rc<InterceptOverlay>>,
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
    builder: Option<ConfigBuilder>,
    exporter: Option<ConfigExporter>,
    config: RefCell<Option<Rc<dyn Any>>>,
    config_raw: RefCell<Value>,
    config_effective: RefCell<Option<Value>>,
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
    // 理由（R13）：这是 fiber 的内部构造器，参数就是「擦除后的插件部件」逐项（uid / ctx / 名字 /
    // 父上下文 / 内核 / inject / apply / builder / exporter / config / runtime）；收成
    // `PluginParts` 结构体会让 `create_plugin_fiber` 多一层没有语义的搬运，等下一张卡加
    // 服务依赖时再一起收。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_plugin(
        uid: u64,
        ctx_id: u64,
        name: Rc<str>,
        parent: &Context,
        kernel: Rc<KernelState>,
        inject: Inject,
        apply: ApplyFn,
        builder: ConfigBuilder,
        exporter: ConfigExporter,
        config: Rc<dyn Any>,
        runtime: Rc<PluginRuntime>,
    ) -> Rc<Self> {
        Rc::new(Self {
            uid: StdCell::new(Some(uid)),
            ctx_id,
            is_root: false,
            name,
            parent_node: Rc::downgrade(&parent.node),
            scope: parent.node.scope.clone(),
            intercept: parent.node.intercept.clone(),
            kernel,
            effects: RefCell::new(Vec::new()),
            pending_cleanups: RefCell::new(Vec::new()),
            provisions: RefCell::new(Vec::new()),
            committed: RefCell::new(None),
            inject: RefCell::new(inject),
            apply: Some(apply),
            builder: Some(builder),
            exporter: Some(exporter),
            config: RefCell::new(Some(config)),
            config_raw: RefCell::new(Value::Null),
            config_effective: RefCell::new(None),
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
            scope: None,
            intercept: None,
            kernel,
            effects: RefCell::new(Vec::new()),
            pending_cleanups: RefCell::new(Vec::new()),
            provisions: RefCell::new(Vec::new()),
            committed: RefCell::new(None),
            inject: RefCell::new(Inject::none()),
            apply: None,
            builder: None,
            exporter: None,
            config: RefCell::new(None),
            config_raw: RefCell::new(Value::Null),
            config_effective: RefCell::new(None),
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
    /// - 瞬态**照置**：清理期间 `state()` 要读 `Unloading`——卡 1 的 S-STATE-01 步骤④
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
            &EventScope::Unfiltered,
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
    fn compute_epoch(&self) -> Epoch {
        let inject = self.inject.borrow();
        let mut deps = Vec::new();
        for name in inject.names() {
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

    /// 本 fiber 上下文上某个服务名解析到的标签：覆盖链最近的一层赢，查不到回落根作用域表。
    pub(crate) fn label_for(&self, name: &str) -> Option<Label> {
        self.scope
            .as_ref()
            .and_then(|overlay| overlay.lookup(name))
            .or_else(|| self.kernel.services.root_label(name))
    }

    /// 本 fiber 是否声明了这个依赖（服务通知的过滤条件之一，K2）。
    pub(crate) fn injects(&self, name: &str) -> bool {
        self.inject.borrow().contains(name)
    }

    /// 一个依赖当前解析到的实现（K3 的 `_checkImpl`）：严格查询 + 可用性谓词。
    fn dependency(&self, name: &str) -> Option<Rc<Impl>> {
        let label = self.label_for(name)?;
        let impl_ = self.kernel.services.store_get(label)?;
        if impl_.provider_state() != Some(FiberState::Active) {
            return None;
        }
        if !impl_.check_ok(&self.kernel) {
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
        // 没有执行器就由等待点在 `settled()` 里自己起一轮（归等待方所有）。见 PR §4 的所有权模型。
        // 有执行器就把它**直接交出去**（driver 本身就是被 spawn 的 future，不包 async 块）：
        // 任务在**首 poll 之前**被丢掉时（执行器还没跑到它就被关了 / 「接收即丢」型 spawner）
        // 也走 `InertiaDriver::drop` 的收口（Y1）；poll 过之后被丢走同一条收口（X2）；
        // 没有执行器就只留给等待点（不造 driver）。
        if let Some(spawner) = self.kernel.spawner() {
            // 先记「这一轮交给执行器」：执行器若马上把任务丢掉（首 poll 之前 / 中途），
            // Drop 里的 abort_inertia → schedule_inline 会把它改回 true，这里不能覆盖回去（Y1）。
            self.inertia_inline.set(false);
            let driver = InertiaDriver::new(Rc::downgrade(self), sig.clone());
            // 这里只会「交出去」或「被拒绝」两种情况：执行器是从上面那份 `Rc` 直接用的（Z-c），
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
                // Loading（Z-b；`Fiber::dispose` 里同一个理由）。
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
        // `Drop → schedule → 任务被丢 → Drop` 的自递归）；也不要再置 `retrigger`（X5），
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
                // 没有执行器）→ 等待方永久 Pending（X1）。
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

    /// 是否要（重新）激活：epoch 变了，或配置轮次变了（§6.4，m2）。
    fn needs_load(&self, epoch: &Epoch) -> bool {
        epoch != &*self.applied_epoch.borrow()
            || (epoch.is_active()
                && self.config_revision.get() != self.applied_config_revision.get())
    }

    fn accept_activation(&self, epoch: &Epoch, config_revision: u64) {
        *self.applied_epoch.borrow_mut() = epoch.clone();
        self.applied_config_revision.set(config_revision);
    }

    /// 转移循环：把 fiber 收敛到当前 epoch + 配置轮次对应的状态。
    ///
    /// 全程只持 `Weak<FiberCell>`：每一步在短作用域里 upgrade 出来做完同步判断就丢掉，
    /// **不把强引用带过 await**——否则这一轮转移的 future 就持有它驱动的 fiber（M1 / N1）。
    /// （`apply` 拿到的 `Context` 会强持 fiber，那是「激活还活着」的正常状态；它由等待方或
    /// 执行器队列持有，见 PR §4 的所有权模型。）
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

    /// 加载：`Loading` → apply →（`Active` / `Failed` / 被取代的 `Unloading`）。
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
                    None
                }
                Some(apply) => {
                    let config = cell
                        .config
                        .borrow()
                        .clone()
                        .unwrap_or_else(|| Rc::new(Value::Null) as Rc<dyn Any>);
                    let ctx = Fiber { cell: cell.clone() }.ctx();
                    Some((apply, config, ctx))
                }
            }
        };
        let Some((apply, config, ctx)) = prepared else {
            return;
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
                // config_effective：本次激活实际用的配置（§6.4，m5）。
                if let Some(exporter) = &cell.exporter {
                    *cell.config_effective.borrow_mut() = Some(exporter(&config));
                }
            }
            Err(error) => {
                // 失败回滚：清本轮 effect，记 error，不自动重试（§8.4 异常路径表）。
                cell.set_transient(FiberState::Unloading);
                let name = cell.name.clone();
                drop(cell);
                run_unload(weak).await;
                let Some(cell) = weak.upgrade() else {
                    return;
                };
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
/// 等待方直接 join 依赖方的 `settled()`：**没有执行器时这里就是依赖方卸载的驱动点**。
/// 没有依赖方、或本 fiber 已经没人持有，就立刻返回。
async fn wait_for_provision_dependents(weak: &Weak<FiberCell>) {
    // 轮次上限：每一轮都得有依赖方收敛才算进展。真超限说明有依赖方没被通知到（K2 的通知漏了），
    // 这时**不能**把内核线程挂死在一个永不就绪的 await 上——记一条 warn 之后放行（表里的条目
    // 留着，下一次卸载还能再收）。正常路径每轮都有依赖方卸干净，走不到这里。
    const WAIT_ROUNDS: usize = 1_000;
    let mut rounds = 0usize;
    loop {
        let pending: Vec<Rc<FiberCell>> = match weak.upgrade() {
            None => return,
            Some(cell) => cell
                .provisions
                .borrow()
                .iter()
                .flat_map(|impl_| impl_.dependents_snapshot())
                .collect(),
        };
        if pending.is_empty() {
            return;
        }
        if rounds >= WAIT_ROUNDS {
            if let Some(cell) = weak.upgrade() {
                fiber_logger(&cell).log_error_code(
                    LogLevel::Warn,
                    ErrorCode::Internal,
                    format!(
                        "service dependents did not settle in {WAIT_ROUNDS} rounds; giving up the wait"
                    ),
                );
            }
            return;
        }
        rounds += 1;
        join_all(pending.iter().map(|cell| cell.settled())).await;
    }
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
                    // 转移里的一次 unwind：记日志 + 记成 fiber 失败 + 回滚本轮 effect（PR §4 第 10 条）。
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
/// 两支的 `Drop` 收口必须对称（PR `4.1 的驱动不变量）：谁驱动这一轮谁负责「被丢掉时收口」——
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
    /// 形态说明（m1）：§7.1 的示意签名写 `Option<&CordisError>`，但状态在 `RefCell` 里、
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
    /// 这一项连同 `internal/plugin` 的命名规则一起留给后续卡。
    pub fn name(&self) -> &str {
        &self.cell.name
    }

    /// 依赖声明（K3 的诊断面；internal/plugin 的监听者读它）。
    pub fn inject(&self) -> Inject {
        self.cell.inject.borrow().clone()
    }

    /// 追加一个依赖（`internal/plugin` 监听者的接缝，T-LIFE-07）：注册期追加的依赖进本轮解析。
    ///
    /// 激活之后追加只会影响下一次 epoch 重算（M1 里没有服务表，查不到实现就停在 Pending）。
    pub fn add_inject(&self, name: &str) {
        self.cell.inject.borrow_mut().push(name);
    }

    /// 激活轮次（`restart()` 递增，进 epoch）。
    pub fn revision(&self) -> u64 {
        self.cell.revision.get()
    }

    /// 配置更新轮次（`update()` 递增；不进 epoch，见模块注释）。
    pub fn config_revision(&self) -> u64 {
        self.cell.config_revision.get()
    }

    /// 原始配置文本（M1 只有写入点：`update()` 写；`ctx.plugin` 的原文由 M2 的 loader 提供）。
    pub fn config_raw(&self) -> Value {
        self.cell.config_raw.borrow().clone()
    }

    /// 最近一次激活或保留实例的更新实际用的配置（§6.4）：激活成功时与 `update()` 都写。
    pub fn config_effective(&self) -> Option<Value> {
        self.cell.config_effective.borrow().clone()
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
            self.cell.scope.clone(),
            self.cell.intercept.clone(),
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

    /// 换配置：校验 → 写 `config_raw` / `config_effective` → 清 error → `config_revision + 1` → 等收敛。
    ///
    /// `update()` 是唯一清 error 的入口（K4 边界），所以它也把 `Failed` 的 fiber 救回来：
    /// 清 error 之后配置轮次变了，驱动会真的重新走一次激活（m2）。
    ///
    /// # Cancel safety
    ///
    /// 同 [`Fiber::await_settled`] 的「Cancel safety」小节；追加一条差异：配置已经写进去的
    /// 那部分**不回滚**（`config_raw` / `config_effective` / `error` 保持写入后的状态）。
    ///
    /// 失败时的字段口径：`internal/config` / `internal/commit` / `internal/update` 三条链上
    /// 任一观察者报错都让这次更新整体失败，**一个字段都不写**（`config` / `config_raw` /
    /// `config_effective` / `config_revision` / `error` 全保持原值，连续失败也不漂）。
    ///
    /// # Errors
    ///
    /// - `lifecycle.inactive_context`：fiber 已 dispose。
    /// - `config.invalid`：`Config::validate` 拒绝这份配置（此时不改任何状态）。
    /// - `internal`：根 fiber 没有插件体、也就没有可校验的配置。
    /// - 重新激活失败时返回该次激活的错误。
    pub fn update(&self, config: Value) -> impl Future<Output = Result<(), CordisError>> + 'static {
        let cell = self.cell.clone();
        async move {
            if cell.uid.get().is_none() {
                return Err(inactive_context("update"));
            }
            let Some(builder) = cell.builder.clone() else {
                // 根 fiber 没有插件体，也就没有可校验的配置（m10：不用 plugin.invalid，
                // 那是「插件形态非法」，与这里语义不符）。
                return Err(CordisError::new(
                    ErrorCode::Internal,
                    "fiber has no plugin configuration to update",
                ));
            };
            let fiber = Fiber { cell: cell.clone() };
            // 1) internal/config waterfall：解析并校验候选（K10；M1 的配置解析入口就是 update）。
            let candidate = dispatch_waterfall(
                &cell.kernel,
                &internal::config(),
                ConfigEvent::new(fiber.clone(), config.clone()),
                &EventScope::Unfiltered,
                move || config,
            )?;
            // 2) 校验解析后的候选：不合法就停在这里，一个字段都不改。
            let typed = builder(&candidate)?;
            // 3) internal/commit：落原始值。**这一条**的观察者失败就中止更新——此刻还一个字段
            // 都没写，所以中止之后状态确实不变。
            if let Err(error) = dispatch_emit(
                &cell.kernel,
                &internal::commit(),
                CommitEvent::new(fiber.clone(), candidate.clone()),
                &EventScope::Unfiltered,
            ) {
                return Err(CordisError::from(error));
            }
            // 4) internal/update waterfall：这条 fiber 自己的 hook 链（K9），不调 next 即保留实例。
            // **三次写入都在它之后**：hook 返回 Err 就整条链上抛，一个字段都不改（不会留
            // 「config 是新值、config_effective 还是旧值」那种半截状态）。
            let decision = dispatch_waterfall(
                &cell.kernel,
                &internal::update(),
                UpdateEvent::new(fiber, candidate.clone()),
                &EventScope::Filtered {
                    ctx: Fiber { cell: cell.clone() }.ctx(),
                },
                || UpdateDecision::Apply,
            )?;
            // 5) 落字段：commit 已过，类型化配置与原始值总归要落（K10 的「commit 落原始值」）。
            *cell.config.borrow_mut() = Some(typed);
            *cell.config_raw.borrow_mut() = candidate.clone();
            if decision == UpdateDecision::Retain {
                // 保留实例：不重挂、不清 error、不推进配置轮次、不写 effective（它还是上次激活值）。
                return Ok(());
            }
            *cell.config_effective.borrow_mut() = Some(candidate);
            cell.config_revision.set(cell.config_revision.get() + 1);
            *cell.error.borrow_mut() = None;
            // 配置轮次变了就要重挂，而 epoch 可能没变（m2）：只有 refresh 没排转移时才补排一次，
            // 免得每次 update 都多起一条空转移（返工 3 minor）。
            if !cell.refresh() {
                cell.schedule();
            }
            // 状态观测点放在这里：清 error 之后要去哪一态由 refresh / schedule → note_loading
            // 决定（Failed → Loading），所以不在这里抢报一个还没到的状态——此刻的 state() 已是
            // 真实落点（要么是 note_loading 置的 Loading，要么是派生出来的 Pending）。
            //
            // 前提：这里的 `state()` 靠 `schedule() → note_loading()` 已经置了 `Loading`。
            // M1 没有「配置轮次变了却不重挂」的分支（`needs_load` 对配置轮次恒为真），所以它一定
            // 落到 Loading；将来若有卡改了 `needs_load`，这条观测点会静默退化成报 `Active`——那时
            // 要连同这里一起改（`notify_status` 的 debug_assert 会在测试里立刻戳穿）。
            let settled = cell.state();
            cell.notify_status(settled);
            cell.settled().await;
            cell.error.borrow().clone().map_or(Ok(()), Err)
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
            // 留下的 `Loading` 不能盖住它（N2）。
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
                &EventScope::Unfiltered,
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
// 理由同 `new_plugin`（R13）：入参就是「创建一条插件 fiber 需要的东西」逐项，没有可合并的
// 重复语义。
#[allow(clippy::too_many_arguments)]
pub(crate) fn create_plugin_fiber(
    parent: &Context,
    name: Rc<str>,
    inject: Inject,
    apply: ApplyFn,
    builder: ConfigBuilder,
    exporter: ConfigExporter,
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
        builder,
        exporter,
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
        &EventScope::Unfiltered,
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
    let builder: ConfigBuilder = Rc::new(move |raw: &Value| {
        let typed = P::Config::validate(raw).map_err(CordisError::from)?;
        Ok(Rc::new(typed) as Rc<dyn Any>)
    });
    let exporter: ConfigExporter = Rc::new(|raw: &Rc<dyn Any>| {
        raw.downcast_ref::<P::Config>()
            .map_or(Value::Null, |config| config.to_raw())
    });
    let key: PluginKey = (std::any::TypeId::of::<P>(), name.clone());
    create_plugin_fiber(
        parent,
        name,
        inject,
        apply,
        builder,
        exporter,
        Rc::new(config),
        key,
    )
}
