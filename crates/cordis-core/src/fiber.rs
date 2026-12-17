//! Fiber 六态与转移（API-6；K3、K4、K7）。
//!
//! **状态判定顺序不能换**（§6.4）：1) `uid` 为 `None` → `Disposed`；2) `error` 有值 → `Failed`；
//! 3) `epoch` 非 `Inactive` → `Active`；4) 否则 → `Pending`。转移中态（`Loading` /
//! `Unloading`）由转移代码显式设置，不由上式推导（并优先于推导值）。

use std::any::Any;
use std::cell::{Cell as StdCell, RefCell};
use std::future::Future;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::{Rc, Weak};
use std::task::{Context as TaskContext, Poll};

use futures_util::future::{join_all, LocalBoxFuture};
use serde_json::Value;

use crate::context::{Context, ContextNode, InterceptOverlay, ScopeOverlay};
use crate::effect::{
    snapshot, EffectCleanupWait, Disposer, EffectNode, EffectSnapshot,
};
use crate::config::Config;
use crate::error::{inactive_context, inactive_effect, CordisError, ErrorCode};
use crate::inject::Inject;
use crate::kernel::{KernelState, PluginKey, Signal};
use crate::logger::{LogLevel, Logger};

/// Fiber 的六态（K4 / §6.4）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FiberState {
    /// 依赖未就绪，等收敛。
    Pending,
    /// 正在激活（apply 在跑）。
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
pub(crate) type ConfigBuilder =
    Rc<dyn Fn(&Value) -> Result<Rc<dyn Any>, CordisError>>;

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

}

/// 依赖收敛的判定值（K3）：`Inactive` 或 `Active{revision, config_revision, 依赖的 impl uid}`。
///
/// `config_revision` 并入 epoch 同一性：`update()` 换配置必须驱动新一轮（被取代的激活见 §6.4）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Epoch {
    Inactive,
    Active {
        revision: u64,
        config_revision: u64,
        deps: Vec<u64>,
    },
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
    pending_cleanups: RefCell<Vec<Rc<Signal<()>>>>,
    inject: RefCell<Inject>,
    apply: Option<ApplyFn>,
    builder: Option<ConfigBuilder>,
    config: RefCell<Option<Rc<dyn Any>>>,
    config_raw: RefCell<Value>,
    config_effective: RefCell<Option<Value>>,
    runtime: Option<Rc<PluginRuntime>>,
    revision: StdCell<u64>,
    config_revision: StdCell<u64>,
    epoch: RefCell<Epoch>,
    applied_epoch: RefCell<Epoch>,
    state: StdCell<FiberState>,
    error: RefCell<Option<CordisError>>,
    inertia: RefCell<Option<Rc<Signal<()>>>>,
    retrigger: StdCell<bool>,
    /// 当前这一代 effect 的代际（每次激活 +1）。
    effect_generation: StdCell<u64>,
}

impl FiberCell {
    /// 新建一个插件 fiber（内部）。
    pub(crate) fn new_plugin(
        uid: u64,
        ctx_id: u64,
        name: Rc<str>,
        parent: &Context,
        kernel: Rc<KernelState>,
        inject: Inject,
        apply: ApplyFn,
        builder: ConfigBuilder,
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
            inject: RefCell::new(inject),
            apply: Some(apply),
            builder: Some(builder),
            config: RefCell::new(Some(config)),
            config_raw: RefCell::new(Value::Null),
            config_effective: RefCell::new(None),
            runtime: Some(runtime),
            revision: StdCell::new(0),
            config_revision: StdCell::new(0),
            epoch: RefCell::new(Epoch::Inactive),
            applied_epoch: RefCell::new(Epoch::Inactive),
            state: StdCell::new(FiberState::Pending),
            error: RefCell::new(None),
            inertia: RefCell::new(None),
            retrigger: StdCell::new(false),
            effect_generation: StdCell::new(0),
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

    pub(crate) fn add_pending_cleanup(&self, sig: Rc<Signal<()>>) {
        let mut pending = self.pending_cleanups.borrow_mut();
        pending.retain(|item| !item.is_fired());
        pending.push(sig);
    }

    /// 六态判定（顺序不能换，§6.4）。
    pub(crate) fn state(&self) -> FiberState {
        let cached = self.state.get();
        if matches!(cached, FiberState::Loading | FiberState::Unloading) {
            return cached;
        }
        self.derived_state()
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

    fn sync_state(&self) {
        self.state.set(self.derived_state());
    }

    fn has_cleanup_work(&self) -> bool {
        !self.effects.borrow().is_empty() || !self.pending_cleanups.borrow().is_empty()
    }

    fn compute_epoch(&self) -> Epoch {
        let inject = self.inject.borrow();
        let mut deps = Vec::new();
        for name in inject.names() {
            // M1 的服务表在下一张卡：查不到实现就停在 Inactive（Pending）。
            match self.kernel.find_dependency(name) {
                Some(impl_uid) => deps.push(impl_uid),
                None => return Epoch::Inactive,
            }
        }
        Epoch::Active {
            revision: self.revision.get(),
            config_revision: self.config_revision.get(),
            deps,
        }
    }

    /// 重算 epoch；变了才驱动转移（K4：只在 epoch 变化时驱动）。
    pub(crate) fn refresh(self: &Rc<Self>) {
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
    }

    /// 起（或续上）一条转移任务：`inertia` 串行化，同一时刻只有一条在跑（K4）。
    pub(crate) fn schedule(self: &Rc<Self>) {
        if self.inertia.borrow().is_some() {
            self.retrigger.set(true);
            return;
        }
        let sig = Signal::new();
        *self.inertia.borrow_mut() = Some(sig.clone());
        let cell = self.clone();
        let spawner = self.kernel.spawner.clone();
        let _ = spawner.spawn_local(Box::pin(async move {
            cell.clone().drive_transitions().await;
            let _ = cell.inertia.borrow_mut().take();
            sig.fire(());
            if cell.retrigger.replace(false) {
                cell.schedule();
            }
        }));
    }

    /// 等当前 inertia 链结束（`await()` / `await_settled()`）。
    ///
    /// 每次被 poll 都先把内置队列跑到停滞：等待点不注册唤醒，靠外部复 poll 推进。
    pub(crate) async fn settled(self: &Rc<Self>) {
        std::future::poll_fn(|_cx| {
            self.kernel.drive();
            if self.inertia.borrow().is_some() {
                Poll::Pending
            } else {
                Poll::Ready(())
            }
        })
        .await
    }

    /// 转移循环：把 fiber 收敛到当前 epoch 对应的状态。
    async fn drive_transitions(self: Rc<Self>) {
        loop {
            // dispose 路径：uid 已清 → 清理 effect 后置 Disposed（§8.3）
            if self.uid.get().is_none() && !self.is_root {
                if self.has_cleanup_work() {
                    self.run_unload().await;
                }
                *self.applied_epoch.borrow_mut() = Epoch::Inactive;
                break;
            }
            let epoch = self.epoch.borrow().clone();
            // Failed 不自动重试：只有 update() 清 error 后重算（K3 边界）。
            // restart() 不清 error，所以这里把 epoch 记成已处理，避免变成重试。
            if self.error.borrow().is_some() {
                *self.applied_epoch.borrow_mut() = epoch;
                break;
            }
            if epoch == *self.applied_epoch.borrow() {
                break;
            }
            if !epoch.is_active() {
                if self.has_cleanup_work() {
                    self.run_unload().await;
                }
                *self.applied_epoch.borrow_mut() = Epoch::Inactive;
                continue;
            }
            // 需要（重新）激活：先清掉上一代的 effect。
            if self.has_cleanup_work() {
                self.run_unload().await;
            }
            let snapshot = epoch;
            self.run_load(snapshot).await;
        }
        self.sync_state();
    }

    /// 加载：`Loading` → apply →（`Active` / `Failed` / 被取代的 `Unloading`）。
    async fn run_load(self: &Rc<Self>, snapshot: Epoch) {
        self.state.set(FiberState::Loading);
        // 本轮激活的代际：本轮注册的 effect 都带这个 generation（§6.5）。
        self.effect_generation
            .set(self.kernel.next_effect_generation());
        let Some(apply) = self.apply.clone() else {
            // 没有插件体（根 fiber）：直接就绪。
            if *self.epoch.borrow() == snapshot {
                *self.applied_epoch.borrow_mut() = snapshot;
            }
            return;
        };
        let config = self
            .config
            .borrow()
            .clone()
            .unwrap_or_else(|| Rc::new(Value::Null) as Rc<dyn Any>);
        let ctx = Fiber { cell: self.clone() }.ctx();
        let outcome = guarded(apply(ctx, config)).await;

        if *self.epoch.borrow() != snapshot {
            // 被取代的激活：清理被取代的这一代，但不覆盖新目标（§6.4 Loading → Unloading）。
            self.state.set(FiberState::Unloading);
            self.run_unload().await;
            *self.applied_epoch.borrow_mut() = Epoch::Inactive;
            return;
        }
        match outcome {
            Ok(()) => {
                *self.applied_epoch.borrow_mut() = snapshot;
            }
            Err(error) => {
                // 失败回滚：清本轮 effect，记 error，不自动重试（§8.4 异常路径表）。
                self.state.set(FiberState::Unloading);
                self.run_unload().await;
                fiber_logger(self).log_error_code(
                    LogLevel::Error,
                    error.code,
                    format!("plugin {} failed: {}", self.name, error.message),
                );
                *self.error.borrow_mut() = Some(error);
                *self.applied_epoch.borrow_mut() = snapshot;
            }
        }
    }

    /// 卸载：顶层 effect 并发（各自内部逆序串行），并 join 快照前启动的子清理（§8.3）。
    async fn run_unload(self: &Rc<Self>) {
        self.state.set(FiberState::Unloading);
        let effects: Vec<Rc<EffectNode>> = std::mem::take(&mut *self.effects.borrow_mut());
        let mut waits: Vec<LocalBoxFuture<'static, ()>> = Vec::new();
        for node in effects.into_iter().rev() {
            // 用 EffectCleanupWait 而不是只等信号：清理 future 要有人 poll。
            waits.push(Box::pin(EffectCleanupWait { node }));
        }
        // 在 unload 快照前启动的子清理（T-LIFE-03、T-LIFE-10）。
        let pending: Vec<Rc<Signal<()>>> = std::mem::take(&mut *self.pending_cleanups.borrow_mut());
        for sig in pending {
            waits.push(Box::pin(async move {
                sig.wait().await;
            }));
        }
        while !waits.is_empty() {
            join_all(std::mem::take(&mut waits)).await;
            // 清理期间新起的清理（回滚等）也要 join 到收敛。
            let more = std::mem::take(&mut *self.pending_cleanups.borrow_mut());
            for sig in more {
                waits.push(Box::pin(async move {
                    sig.wait().await;
                }));
            }
        }
        self.sync_state();
    }

    /// 根 fiber（uid 0、无插件体、epoch 直接就绪；K4）。
    pub(crate) fn new_root(
        kernel: Rc<KernelState>,
        parent_node: Weak<ContextNode>,
        ctx_id: u64,
    ) -> Rc<Self> {
        let ready = Epoch::Active {
            revision: 0,
            config_revision: 0,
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
            inject: RefCell::new(Inject::none()),
            apply: None,
            builder: None,
            config: RefCell::new(None),
            config_raw: RefCell::new(Value::Null),
            config_effective: RefCell::new(None),
            runtime: None,
            revision: StdCell::new(0),
            config_revision: StdCell::new(0),
            epoch: RefCell::new(ready.clone()),
            applied_epoch: RefCell::new(ready),
            state: StdCell::new(FiberState::Active),
            error: RefCell::new(None),
            inertia: RefCell::new(None),
            retrigger: StdCell::new(false),
            effect_generation: StdCell::new(0),
        })
    }
}

fn fiber_logger(cell: &Rc<FiberCell>) -> Logger {
    Logger::new(Rc::from("cordis.fiber"), cell.uid(), cell.kernel.clone())
}

/// apply 的 panic 在 fiber 边界被捕获，转 `Failed` + `plugin.panicked`（§6.4）。
async fn guarded(
    mut fut: LocalBoxFuture<'static, Result<(), CordisError>>,
) -> Result<(), CordisError> {
    std::future::poll_fn(move |cx: &mut TaskContext<'_>| {
        match catch_unwind(AssertUnwindSafe(|| fut.as_mut().poll(cx))) {
            Ok(Poll::Pending) => Poll::Pending,
            Ok(Poll::Ready(result)) => Poll::Ready(result),
            Err(_) => Poll::Ready(Err(CordisError::new(
                ErrorCode::PluginPanicked,
                "plugin apply panicked",
            ))),
        }
    })
    .await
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
    /// 形态说明：§7.1 的示意签名写 `Option<&CordisError>`，但状态在 `RefCell` 里、借用跨不过
    /// 回调重入（与 D-M1-01 同一个原因），所以返回克隆值。
    pub fn error(&self) -> Option<CordisError> {
        self.cell.error.borrow().clone()
    }

    /// fiber 身份；dispose 后为 `None`（状态判定的第一条）。
    pub fn uid(&self) -> Option<u64> {
        self.cell.uid()
    }

    /// fiber 名字（取自最近的有名祖先；根为 `root`）。
    pub fn name(&self) -> &str {
        &self.cell.name
    }

    /// 激活轮次（`restart()` 递增，进 epoch）。
    pub fn revision(&self) -> u64 {
        self.cell.revision.get()
    }

    /// 配置更新轮次（`update()` 递增）。
    pub fn config_revision(&self) -> u64 {
        self.cell.config_revision.get()
    }

    /// 原始配置文本（M1 只有写入点：`update()` 写；`ctx.plugin` 的原文由 M2 的 loader 提供）。
    pub fn config_raw(&self) -> Value {
        self.cell.config_raw.borrow().clone()
    }

    /// 最近一次更新实际用的配置（`update()` 的写入点）。
    pub fn config_effective(&self) -> Option<Value> {
        self.cell.config_effective.borrow().clone()
    }

    /// effect 诊断树（顶层条目，对应 dsh 的 `getEffects()`）。
    pub fn effects(&self) -> Vec<EffectSnapshot> {
        self.cell
            .effects
            .borrow()
            .iter()
            .map(|node| snapshot(node))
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
    pub fn await_settled(&self) -> impl Future<Output = Result<(), CordisError>> + 'static {
        let cell = self.cell.clone();
        async move {
            cell.settled().await;
            cell.error.borrow().clone().map_or(Ok(()), Err)
        }
    }

    /// 重算一轮：`revision + 1` → 重算 epoch → 等收敛。`restart()` 不清 error（K3 边界）。
    pub fn restart(&self) -> impl Future<Output = Result<(), CordisError>> + 'static {
        let cell = self.cell.clone();
        async move {
            if cell.uid.get().is_none() {
                return Err(inactive_context("restart"));
            }
            cell.revision.set(cell.revision.get() + 1);
            cell.refresh();
            cell.settled().await;
            cell.error.borrow().clone().map_or(Ok(()), Err)
        }
    }

    /// 换配置：校验 → 写 `config_raw` / `config_effective` → 清 error → 重算 epoch → 等收敛。
    ///
    /// `update()` 是唯一清 error 的入口（K4 边界），所以它也把 `Failed` 的 fiber 救回来。
    pub fn update(&self, config: Value) -> impl Future<Output = Result<(), CordisError>> + 'static {
        let cell = self.cell.clone();
        async move {
            if cell.uid.get().is_none() {
                return Err(inactive_context("update"));
            }
            let typed = match &cell.builder {
                Some(builder) => builder(&config)?,
                None => {
                    return Err(CordisError::new(
                        ErrorCode::PluginInvalid,
                        "fiber has no plugin configuration",
                    ))
                }
            };
            *cell.config.borrow_mut() = Some(typed);
            *cell.config_raw.borrow_mut() = config.clone();
            *cell.config_effective.borrow_mut() = Some(config);
            cell.config_revision.set(cell.config_revision.get() + 1);
            *cell.error.borrow_mut() = None;
            cell.refresh();
            cell.settled().await;
            cell.error.borrow().clone().map_or(Ok(()), Err)
        }
    }

    /// 卸载并置 `Disposed`；返回时该 fiber 的所有 effect 已完成清理（§10.2 的卸载收敛判据）。
    ///
    /// 根 fiber 的 `dispose()` 等于 `restart()`（K4）。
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
            *cell.epoch.borrow_mut() = Epoch::Inactive;
            if let Some(runtime) = &cell.runtime {
                runtime.detach(&cell);
            }
            cell.schedule();
            cell.settled().await;
        }
    }
}

/// 造一个插件 fiber：校验调用方 → 复用运行记录 → 建子上下文 → 挂到父 fiber 的 effect → 起转移。
pub(crate) fn create_plugin_fiber(
    parent: &Context,
    name: Rc<str>,
    inject: Inject,
    apply: ApplyFn,
    builder: ConfigBuilder,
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
        kernel,
        inject,
        apply,
        builder,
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
    parent.effect(&label, |_scope| Ok(owned))?;
    runtime.attach(&cell);
    cell.refresh();
    Ok(child)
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
    let apply: ApplyFn = Rc::new(move |ctx: Context, raw: Rc<dyn Any>| {
        match raw.downcast::<P::Config>() {
            Ok(typed) => apply_plugin.clone().apply(ctx, (*typed).clone()),
            Err(_) => Box::pin(async {
                Err(CordisError::new(
                    ErrorCode::PluginInvalid,
                    "plugin config type mismatch",
                ))
            }) as LocalBoxFuture<'static, Result<(), CordisError>>,
        }
    });
    let builder: ConfigBuilder = Rc::new(move |raw: &Value| {
        let typed = P::Config::validate(raw).map_err(CordisError::from)?;
        Ok(Rc::new(typed) as Rc<dyn Any>)
    });
    let key: PluginKey = (std::any::TypeId::of::<P>(), name.clone());
    create_plugin_fiber(
        parent,
        name,
        inject,
        apply,
        builder,
        Rc::new(config),
        key,
    )
}
