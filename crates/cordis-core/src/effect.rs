//! Effect 与 Disposer（API-4；K5、K6）。
//!
//! 三条判定口径（设计 §6.5）：
//! 1. **先入表后跑 setup**：节点在跑 setup 之前就进了归属列表，重入的卸载能 join 正在跑的
//!    setup 与已收集的清理（T-LIFE-01、T-LIFE-10）。
//! 2. **只跑一次**：`Disposer` 的状态是 `Live → Running → Done`，第二次调用返回同一次的结果（join）。
//! 3. **注册门**：`uid` 非空且 state 不是 `Unloading`（T-LIFE-05）；`Pending` / `Loading` 期间合法（T-LIFE-06）。

use std::cell::RefCell;
use std::future::Future;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::task::{Context as TaskContext, Poll};

use futures_util::future::LocalBoxFuture;

use crate::context::Context;
use crate::error::CordisError;
use crate::fiber::FiberCell;
use crate::kernel::Signal;
use crate::logger::{LogLevel, Logger};

/// 依赖不满足时的等待：`ctx.effect` 的清理句柄。
///
/// 幂等：只跑一次，第二次调用 join 同一次的结果（T-LIFE-04）。同步清理在 `dispose()` 里就地
/// 跑完（「普通 teardown 同步」），异步清理由 `dispose()` 返回的 future 驱动。
#[derive(Clone)]
pub struct Disposer {
    inner: Rc<DisposerInner>,
}

struct DisposerInner {
    state: RefCell<DisposerState>,
    cleanup: RefCell<Option<Cleanup>>,
    running: RefCell<Option<LocalBoxFuture<'static, ()>>>,
}

enum DisposerState {
    Live,
    Running(Rc<Signal<()>>),
    Done,
}

enum Cleanup {
    Sync(Box<dyn FnOnce()>),
    Future(LocalBoxFuture<'static, ()>),
}

impl Disposer {
    /// 同步清理句柄：`dispose()` 里就地执行。
    pub fn from_fn(cleanup: impl FnOnce() + 'static) -> Self {
        Self {
            inner: Rc::new(DisposerInner {
                state: RefCell::new(DisposerState::Live),
                cleanup: RefCell::new(Some(Cleanup::Sync(Box::new(cleanup)))),
                running: RefCell::new(None),
            }),
        }
    }

    /// 异步清理句柄：`dispose()` 返回的 future 把它跑完。
    pub fn from_future(cleanup: impl Future<Output = ()> + 'static) -> Self {
        Self {
            inner: Rc::new(DisposerInner {
                state: RefCell::new(DisposerState::Live),
                cleanup: RefCell::new(Some(Cleanup::Future(Box::pin(cleanup)))),
                running: RefCell::new(None),
            }),
        }
    }

    /// 空清理（占位或「注册门失败」时返回）。
    pub fn noop() -> Self {
        Self::from_fn(|| {})
    }

    /// 触发清理并等它完成。幂等：重复调用 join 同一次的结果。
    ///
    /// 调用本身就把清理启动：同步清理由此就地跑完（「普通 teardown 同步」），异步清理存下来由
    /// 返回的 future 驱动。
    pub fn dispose(&self) -> DisposerFuture {
        self.inner.start();
        DisposerFuture {
            inner: self.inner.clone(),
        }
    }

    /// 是否已经触发或完成清理。
    pub fn is_disposed(&self) -> bool {
        !matches!(&*self.inner.state.borrow(), DisposerState::Live)
    }

    /// effect 节点的清理句柄：dispose 这个 Disposer 等于清掉该 effect 的整棵子树。
    pub(crate) fn for_effect(node: Rc<EffectNode>) -> Self {
        Self::from_future(EffectCleanupWait { node })
    }
}

impl std::fmt::Debug for Disposer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = match &*self.inner.state.borrow() {
            DisposerState::Live => "live",
            DisposerState::Running(_) => "running",
            DisposerState::Done => "done",
        };
        f.debug_struct("Disposer").field("state", &state).finish()
    }
}

/// `Disposer::dispose` 返回的等待句柄。
pub struct DisposerFuture {
    inner: Rc<DisposerInner>,
}

impl Future for DisposerFuture {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<()> {
        if self.inner.start() {
            return Poll::Ready(());
        }
        // 取出来再 poll：清理 future 内部可能重入同一个 Disposer（不能持有借用）。
        let mut running = self.inner.running.borrow_mut().take();
        if let Some(fut) = running.as_mut() {
            match fut.as_mut().poll(cx) {
                Poll::Ready(()) => {
                    self.inner.finish();
                    return Poll::Ready(());
                }
                Poll::Pending => {
                    *self.inner.running.borrow_mut() = running;
                    return Poll::Pending;
                }
            }
        }
        Poll::Pending
    }
}

impl DisposerInner {
    /// 触发清理；返回是否已经完成（同步清理会在这里跑完）。
    fn start(&self) -> bool {
        {
            let mut state = self.state.borrow_mut();
            match &*state {
                DisposerState::Done => return true,
                DisposerState::Running(_) => return false,
                DisposerState::Live => {}
            }
            *state = DisposerState::Running(Signal::new());
        }
        let cleanup = self.cleanup.borrow_mut().take();
        match cleanup {
            None => {
                self.finish();
                true
            }
            Some(Cleanup::Sync(run)) => {
                // 清理 panic 不穿透内核（K6 / 失败隔离）。
                let _ = catch_unwind(AssertUnwindSafe(run));
                self.finish();
                true
            }
            Some(Cleanup::Future(fut)) => {
                *self.running.borrow_mut() = Some(fut);
                false
            }
        }
    }

    fn finish(&self) {
        let sig = {
            let mut state = self.state.borrow_mut();
            match &*state {
                DisposerState::Running(sig) => sig.clone(),
                DisposerState::Done => return,
                DisposerState::Live => {
                    *state = DisposerState::Done;
                    return;
                }
            }
        };
        *self.state.borrow_mut() = DisposerState::Done;
        sig.fire(());
    }
}

/// effect setup 的状态（§6.5 的 setup 屏障）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SetupState {
    Pending,
    Done,
    Failed,
}

/// 一个 effect 的清理状态：单次触发 + 可 join。
pub(crate) enum EffectCleanupState {
    Live,
    Running(Rc<Signal<()>>),
    Done(Rc<Signal<()>>),
}

/// effect 节点（内部）。一个节点 = setup 屏障 + 子清理 + 自己的 disposer。
pub(crate) struct EffectNode {
    pub(crate) id: EffectId,
    pub(crate) label: Rc<str>,
    /// 归属 fiber（清理完成后从它的 effect 列表里摘掉自己）。
    owner: Weak<FiberCell>,
    pub(crate) setup: RefCell<SetupState>,
    pub(crate) setup_signal: Rc<Signal<()>>,
    pub(crate) children: RefCell<Vec<Rc<EffectNode>>>,
    pub(crate) own: RefCell<Option<Disposer>>,
    pub(crate) cleanup: RefCell<EffectCleanupState>,
    cleanup_future: RefCell<Option<LocalBoxFuture<'static, ()>>>,
}

impl EffectNode {
    fn new(label: &str, cell: &Rc<FiberCell>, generation: u64) -> Rc<Self> {
        let id = EffectId {
            generation,
            seq: cell.kernel.next_effect_seq(),
        };
        Rc::new(Self {
            id,
            label: Rc::from(label),
            owner: Rc::downgrade(cell),
            setup: RefCell::new(SetupState::Pending),
            setup_signal: Signal::new(),
            children: RefCell::new(Vec::new()),
            own: RefCell::new(None),
            cleanup: RefCell::new(EffectCleanupState::Live),
            cleanup_future: RefCell::new(None),
        })
    }

    fn finish_setup(&self, state: SetupState) {
        *self.setup.borrow_mut() = state;
        self.setup_signal.fire(());
    }
}

/// 显式嵌套作用域（D-M1-05）：`ctx.effect` / `ctx.effect_async` 的 init 拿到的句柄。
///
/// 在这里注册的子 effect 归父 effect 拥有：父 effect 清理时子清理逆序串行（§6.5）。
pub struct EffectScope {
    node: Rc<EffectNode>,
    ctx: Context,
}

impl EffectScope {
    /// 本作用域的 label。
    pub fn label(&self) -> &str {
        &self.node.label
    }

    /// 在本 effect 下注册一个同步子 effect。失败时逆序回滚已收集的清理并上抛错误（T-LIFE-02）。
    pub fn effect<F>(&self, label: &str, init: F) -> Result<Disposer, CordisError>
    where
        F: FnOnce(&EffectScope) -> Result<Disposer, CordisError>,
    {
        register_effect_sync(&self.ctx, Some(self.node.clone()), label, init)
    }

    /// 在本 effect 下注册一个异步子 effect（注册先于 setup）。
    pub fn effect_async<F>(&self, label: &str, init: F) -> Disposer
    where
        F: Future<Output = Result<Disposer, CordisError>> + 'static,
    {
        register_effect_async(&self.ctx, Some(self.node.clone()), label, init)
    }
}

/// effect 的身份（§6.5）：`generation` 是 fiber 本轮激活的代际，`seq` 是注册序。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EffectId {
    generation: u64,
    seq: u64,
}

impl EffectId {
    /// 代际：fiber 每次激活 +1。
    pub fn generation(self) -> u64 {
        self.generation
    }

    /// 注册序：同一代内递增。
    pub fn seq(self) -> u64 {
        self.seq
    }
}

/// effect 诊断树的节点（对应 dsh 的 `getEffects()`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectSnapshot {
    id: EffectId,
    label: Rc<str>,
    children: Vec<EffectSnapshot>,
}

impl EffectSnapshot {
    /// effect 身份（§6.5 的 `(generation, seq)`）。
    pub fn id(&self) -> EffectId {
        self.id
    }

    /// effect 的 label。
    pub fn label(&self) -> &str {
        &self.label
    }

    /// 子 effect 的条目（注册序）。
    pub fn children(&self) -> &[EffectSnapshot] {
        &self.children
    }
}

pub(crate) fn snapshot(node: &Rc<EffectNode>) -> EffectSnapshot {
    let children = node
        .children
        .borrow()
        .iter()
        .map(|child| snapshot(child))
        .collect();
    EffectSnapshot {
        id: node.id,
        label: node.label.clone(),
        children,
    }
}

/// 等一个 effect 节点的清理完成；需要时先触发它。
pub(crate) struct EffectCleanupWait {
    pub(crate) node: Rc<EffectNode>,
}

impl Future for EffectCleanupWait {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<()> {
        let node = &self.node;
        let sig = trigger_effect_cleanup(node);
        if sig.is_fired() {
            return Poll::Ready(());
        }
        // 取出来再 poll：清理过程里可能重入同一个节点。
        let mut fut = node.cleanup_future.borrow_mut().take();
        if let Some(inner) = fut.as_mut() {
            match inner.as_mut().poll(cx) {
                Poll::Ready(()) => {
                    finish_effect_cleanup(node);
                    return Poll::Ready(());
                }
                Poll::Pending => {
                    *node.cleanup_future.borrow_mut() = fut;
                    return Poll::Pending;
                }
            }
        }
        Poll::Pending
    }
}

/// 触发一个 effect 节点的清理（幂等），返回它的完成信号。
pub(crate) fn trigger_effect_cleanup(node: &Rc<EffectNode>) -> Rc<Signal<()>> {
    {
        let mut state = node.cleanup.borrow_mut();
        match &*state {
            EffectCleanupState::Done(sig) => return sig.clone(),
            EffectCleanupState::Running(sig) => return sig.clone(),
            EffectCleanupState::Live => {}
        }
        *state = EffectCleanupState::Running(Signal::new());
    }
    let sig = match &*node.cleanup.borrow() {
        EffectCleanupState::Running(sig) => sig.clone(),
        _ => unreachable!("cleanup state 刚被设为 Running"),
    };
    // 清理顺序：等 setup 屏障 → 子清理逆序串行 → 自己的 disposer（§6.5）。
    let node_for_future = node.clone();
    let future: LocalBoxFuture<'static, ()> = Box::pin(async move {
        let node = node_for_future;
        node.setup_signal.wait().await;
        let children: Vec<Rc<EffectNode>> = std::mem::take(&mut *node.children.borrow_mut());
        for child in children.into_iter().rev() {
            EffectCleanupWait { node: child }.await;
        }
        let own = node.own.borrow_mut().take();
        if let Some(disposer) = own {
            disposer.dispose().await;
        }
    });
    *node.cleanup_future.borrow_mut() = Some(future);
    sig
}

fn finish_effect_cleanup(node: &Rc<EffectNode>) {
    let sig = {
        let mut state = node.cleanup.borrow_mut();
        let sig = match &*state {
            EffectCleanupState::Running(sig) => sig.clone(),
            _ => return,
        };
        *state = EffectCleanupState::Done(sig.clone());
        sig
    };
    // 清理完成 → 从归属列表摘掉自己（诊断树与 dsh 的 owner-list 一致）。
    if let Some(cell) = node.owner.upgrade() {
        detach_effect_from_cell(&cell, node);
    }
    sig.fire(());
}

/// 同步 effect 注册（`ctx.effect` / `EffectScope::effect`）。
///
/// `owner` 为 `None` 时挂在 fiber 顶层；为 `Some` 时挂在父 effect 下。
pub(crate) fn register_effect_sync<F>(
    ctx: &Context,
    owner: Option<Rc<EffectNode>>,
    label: &str,
    init: F,
) -> Result<Disposer, CordisError>
where
    F: FnOnce(&EffectScope) -> Result<Disposer, CordisError>,
{
    let cell = ctx.fiber_cell();
    cell.assert_can_register_effect()?;
    let node = EffectNode::new(label, &cell, cell.effect_generation());
    attach_effect(ctx, owner, node.clone());

    let scope = EffectScope {
        node: node.clone(),
        ctx: ctx.clone(),
    };
    match init(&scope) {
        Ok(own) => {
            *node.own.borrow_mut() = Some(own);
            node.finish_setup(SetupState::Done);
            Ok(Disposer::for_effect(node))
        }
        Err(error) => {
            node.finish_setup(SetupState::Failed);
            // 回滚：从归属列表移除条目 + 逆序清已收集的清理（T-LIFE-02）。
            detach_effect(ctx, &node);
            let sig = trigger_effect_cleanup(&node);
            cell.add_pending_cleanup(sig);
            // 回滚要有人驱动；spawn 失败也不改「上抛 setup 错误」这个结果。
            let _ = cell.kernel.spawner.spawn_local(Box::pin(EffectCleanupWait {
                node: node.clone(),
            }));
            Err(error)
        }
    }
}

/// 异步 effect 注册（`ctx.effect_async`）：注册先于 setup（T-LIFE-01、T-LIFE-10）。
///
/// 签名与 §7.1 一致（返回 `Disposer`，不返回 `Result`）：注册门失败时记一条 error 日志并
/// 返回空 disposer，不改 fiber 状态。
pub(crate) fn register_effect_async<F>(
    ctx: &Context,
    owner: Option<Rc<EffectNode>>,
    label: &str,
    init: F,
) -> Disposer
where
    F: Future<Output = Result<Disposer, CordisError>> + 'static,
{
    let cell = ctx.fiber_cell();
    if let Err(error) = cell.assert_can_register_effect() {
        fiber_logger(&cell).log_error_code(LogLevel::Error, error.code, error.message.clone());
        return Disposer::noop();
    }
    let node = EffectNode::new(label, &cell, cell.effect_generation());
    attach_effect(ctx, owner, node.clone());

    let setup_node = node.clone();
    let setup_cell = cell.clone();
    let setup_kernel = cell.kernel.clone();
    let setup_label: Rc<str> = node.label.clone();
    let task = async move {
        match init.await {
            Ok(own) => {
                *setup_node.own.borrow_mut() = Some(own);
                setup_node.finish_setup(SetupState::Done);
            }
            Err(error) => {
                setup_node.finish_setup(SetupState::Failed);
                // setup 是未来且失败 → 回滚 + logger.error，不改 fiber 状态（§6.5）。
                fiber_logger(&setup_cell).log_error_code(
                    LogLevel::Error,
                    error.code,
                    format!("effect {setup_label} setup failed: {}", error.message),
                );
                detach_effect_from_cell(&setup_cell, &setup_node);
                let sig = trigger_effect_cleanup(&setup_node);
                setup_cell.add_pending_cleanup(sig);
                let _ = setup_kernel.spawner.spawn_local(Box::pin(EffectCleanupWait {
                    node: setup_node.clone(),
                }));
            }
        }
    };
    if let Err(error) = cell.kernel.spawner.spawn_local(Box::pin(task)) {
        fiber_logger(&cell).log_error_code(LogLevel::Error, error.code, error.message.clone());
    }
    Disposer::for_effect(node)
}

fn fiber_logger(cell: &Rc<crate::fiber::FiberCell>) -> Logger {
    Logger::new(Rc::from("cordis.fiber"), cell.uid(), cell.kernel.clone())
}

/// 把节点挂进归属列表（fiber 顶层或父 effect 的子列表）。
fn attach_effect(ctx: &Context, owner: Option<Rc<EffectNode>>, node: Rc<EffectNode>) {
    match owner {
        Some(parent) => parent.children.borrow_mut().push(node),
        None => ctx.fiber_cell().effects.borrow_mut().push(node),
    }
}

fn detach_effect(ctx: &Context, node: &Rc<EffectNode>) {
    detach_effect_from_cell(&ctx.fiber_cell(), node);
}

/// 从 fiber 顶层列表与父 effect 的子列表里都摘掉（两处都查，避免记错归属）。
fn detach_effect_from_cell(cell: &Rc<crate::fiber::FiberCell>, node: &Rc<EffectNode>) {
    cell.effects
        .borrow_mut()
        .retain(|item| !Rc::ptr_eq(item, node));
    // 父 effect 的子列表：只有嵌套注册会命中。
    let mut stack: Vec<Rc<EffectNode>> = cell.effects.borrow().clone();
    while let Some(current) = stack.pop() {
        current
            .children
            .borrow_mut()
            .retain(|item| !Rc::ptr_eq(item, node));
        let next: Vec<Rc<EffectNode>> = current.children.borrow().clone();
        stack.extend(next);
    }
    // 节点自己的父关系不需要外键：detach 时按指针在两处列表里找。
    let _ = node;
}
