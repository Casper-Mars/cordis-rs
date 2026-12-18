//! Effect 与 Disposer（API-4；K5、K6）。
//!
//! 三条判定口径（设计 §6.5）：
//! 1. **先入表后跑 setup**：节点在跑 setup 之前就进了归属列表，重入的卸载能 join 正在跑的
//!    setup 与已收集的清理（T-LIFE-01、T-LIFE-10）。
//! 2. **只跑一次**：`Disposer` 的状态是 `Live → Running → Done`，第二次调用返回同一次的结果（join）。
//! 3. **注册门**：`uid` 非空且 state 不是 `Unloading`（T-LIFE-05）；`Pending` / `Loading` 期间合法（T-LIFE-06）。
//!
//! 清理次序（设计没有定义「子 effect 与 own disposer 谁先」，本卡定下并钉住，见 PR §4 / m4）：
//! 同一个 effect 内**逆注册序**——先按逆序清子 effect，最后跑自己的 disposer。
//!
//! panic 收口（§5.1、§7.3，M2）：setup 用 `guard` 收口成「setup 失败」，清理由 `catch_unwind` 兜住
//! 并记一条 `plugin.panicked` 日志；任何一次 unwind 都不穿到等待方，也不把状态留在半成品。

use std::cell::RefCell;
use std::future::Future;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::task::{Context as TaskContext, Poll};

use futures_util::future::LocalBoxFuture;
use futures_util::task::noop_waker;

use crate::context::Context;
use crate::error::{CordisError, ErrorCode};
use crate::fiber::FiberCell;
use crate::kernel::{guard_result, KernelState, Signal, SpawnOutcome};
use crate::logger::{LogLevel, Logger};

/// 清理句柄：`ctx.effect` / `ctx.effect_async` / `EffectScope` 的产物。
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
    /// panic 收口时的日志钩子（内核归属的清理都带；用户自己造的 Disposer 可以不带）。
    panic_hook: RefCell<Option<PanicHook>>,
    /// 内核归属的 effect 节点：`is_disposed` 要连它的清理状态一起看
    /// （owner fiber 卸载也会跑这条清理，没人再调这个 Disposer）。
    effect: RefCell<Option<Weak<EffectNode>>>,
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
        Self::build(Cleanup::Sync(Box::new(cleanup)))
    }

    /// 异步清理句柄：`dispose()` 返回的 future 把它跑完。
    pub fn from_future(cleanup: impl Future<Output = ()> + 'static) -> Self {
        Self::build(Cleanup::Future(Box::pin(cleanup)))
    }

    /// 空清理（占位用）。
    pub fn noop() -> Self {
        Self::from_fn(|| {})
    }

    fn build(cleanup: Cleanup) -> Self {
        Self {
            inner: Rc::new(DisposerInner {
                state: RefCell::new(DisposerState::Live),
                cleanup: RefCell::new(Some(cleanup)),
                running: RefCell::new(None),
                panic_hook: RefCell::new(None),
                effect: RefCell::new(None),
            }),
        }
    }

    /// 挂一个 panic 收口时的日志钩子（内核归属的清理用；只装第一个）。
    pub(crate) fn with_panic_hook(self, hook: PanicHook) -> Self {
        let mut slot = self.inner.panic_hook.borrow_mut();
        if slot.is_none() {
            *slot = Some(hook);
        }
        drop(slot);
        self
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

    /// 是否已经触发或完成清理（不区分是谁触发的）。
    ///
    /// 内核归属的 effect 还要看节点自身的清理状态：owner fiber 卸载（或别的等待点）把这条清理
    /// 跑完并摘表之后，即使没人再调这个 Disposer，它也报 `true`。
    pub fn is_disposed(&self) -> bool {
        if !matches!(&*self.inner.state.borrow(), DisposerState::Live) {
            return true;
        }
        match self
            .inner
            .effect
            .borrow()
            .as_ref()
            .and_then(|weak| weak.upgrade())
        {
            Some(node) => node.cleanup_started(),
            None => false,
        }
    }

    /// 这个 Disposer 背后的 effect 节点（用户自己造的 Disposer 没有）。
    fn effect_node(&self) -> Option<Rc<EffectNode>> {
        self.inner.effect.borrow().as_ref().and_then(Weak::upgrade)
    }

    /// effect 节点的清理句柄：dispose 这个 Disposer 等于清掉该 effect 的整棵子树。
    pub(crate) fn for_effect(node: &Rc<EffectNode>, hook: PanicHook) -> Self {
        let handle =
            Self::from_future(EffectCleanupWait { node: node.clone() }).with_panic_hook(hook);
        *handle.inner.effect.borrow_mut() = Some(Rc::downgrade(node));
        handle
    }
}

impl DisposerInner {
    /// 清理状态的名字（Debug 用）。
    fn state_name(&self) -> &'static str {
        match &*self.state.borrow() {
            DisposerState::Live => "live",
            DisposerState::Running(_) => "running",
            DisposerState::Done => "done",
        }
    }
}

impl std::fmt::Debug for Disposer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Disposer")
            .field("state", &self.inner.state_name())
            .finish()
    }
}

impl DisposerInner {
    fn log_panic(&self, payload: &str) {
        let hook = self.panic_hook.borrow().clone();
        if let Some(hook) = hook {
            hook(payload);
        }
    }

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
                // 为什么 `AssertUnwindSafe` 可靠（R5）：清理闭包只在这一次调用里被 consume，
                // unwind 之后它已经没了；下面照样 `finish()` 把状态收成 Done 并发信号，
                // 等待方看到的是「清理结束」，不会读到半写的 Disposer 状态。
                if let Err(payload) = catch_unwind(AssertUnwindSafe(run)) {
                    self.log_panic(&crate::kernel::panic_message(&*payload));
                }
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

/// `Disposer::dispose` 返回的等待句柄。
///
/// `#[must_use]`：`d.dispose();`（不 await、不 drop）会静默丢掉这次等待（R3）——
/// `impl Future` 有 trait 级 must_use，具体结构体没有，所以这里显式标上。
#[must_use = "dispose() 返回的等待句柄要 await 或显式 drop，否则这次等待会被静默丢掉"]
pub struct DisposerFuture {
    inner: Rc<DisposerInner>,
}

impl std::fmt::Debug for DisposerFuture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DisposerFuture")
            .field("state", &self.inner.state_name())
            .finish()
    }
}

impl Future for DisposerFuture {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<()> {
        if self.inner.start() {
            return Poll::Ready(());
        }
        // 取出来再 poll：清理 future 内部可能重入同一个 Disposer（不能持有借用）。
        let mut running = self.inner.running.borrow_mut().take();
        let polled = running
            .as_mut()
            .map(|fut| catch_unwind(AssertUnwindSafe(|| fut.as_mut().poll(cx))));
        match polled {
            // 没有 future 可 poll：另一个等待方正拿着它。挂到这次清理的信号上，别丢唤醒。
            None => {
                let wait = {
                    let state = self.inner.state.borrow();
                    match &*state {
                        DisposerState::Running(sig) => Some(sig.clone()),
                        _ => None,
                    }
                };
                match wait {
                    Some(sig) => sig.poll_ready(cx).map(|_| ()),
                    None => Poll::Pending,
                }
            }
            Some(Ok(Poll::Ready(()))) => {
                self.inner.finish();
                Poll::Ready(())
            }
            Some(Ok(Poll::Pending)) => {
                *self.inner.running.borrow_mut() = running;
                Poll::Pending
            }
            Some(Err(payload)) => {
                // 异步清理 panic：收口 + 记日志，状态照常收尾（M2 ②）。
                // 为什么 `AssertUnwindSafe` 可靠（R5）：被 poll 的清理 future 一旦 unwind 就被丢掉
                // （`running` 不再放回），紧接着 `finish()` 把状态收成 Done 并唤醒等待方。
                self.inner
                    .log_panic(&crate::kernel::panic_message(&*payload));
                self.inner.finish();
                Poll::Ready(())
            }
        }
    }
}

/// panic 收口时的日志钩子：参数是 panic 载荷里取出来的一句话（`panic_message`）。
pub(crate) type PanicHook = Rc<dyn Fn(&str)>;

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
    /// 归属 fiber（清理完成后从它的 effect 列表里摘掉自己；也用来记日志）。
    owner: Weak<FiberCell>,
    /// 父 effect（`None` = fiber 顶层）；诊断树用它表达父子关系（m3）。
    parent: Option<EffectId>,
    pub(crate) setup: RefCell<SetupState>,
    pub(crate) setup_signal: Rc<Signal<()>>,
    pub(crate) children: RefCell<Vec<Rc<EffectNode>>>,
    pub(crate) own: RefCell<Option<Disposer>>,
    pub(crate) cleanup: RefCell<EffectCleanupState>,
    cleanup_future: RefCell<Option<LocalBoxFuture<'static, ()>>>,
    /// 没有执行器时，异步 setup 的 future 停放在这里，由等待点（`EffectCleanupWait`）推进。
    ///
    /// 这样就不会出现「节点已入表、setup 永不开始、清理永久等 setup 屏障」的挂死（返工 3 major）。
    setup_driver: RefCell<Option<LocalBoxFuture<'static, ()>>>,
}

impl EffectNode {
    fn new(
        label: &str,
        cell: &Rc<FiberCell>,
        generation: u64,
        parent: Option<EffectId>,
    ) -> Rc<Self> {
        let id = EffectId {
            generation,
            seq: cell.kernel.next_effect_seq(),
        };
        Rc::new(Self {
            id,
            label: Rc::from(label),
            owner: Rc::downgrade(cell),
            parent,
            setup: RefCell::new(SetupState::Pending),
            setup_signal: Signal::new(),
            children: RefCell::new(Vec::new()),
            own: RefCell::new(None),
            cleanup: RefCell::new(EffectCleanupState::Live),
            cleanup_future: RefCell::new(None),
            setup_driver: RefCell::new(None),
        })
    }

    /// 推进停放的 setup future（没有执行器时由等待点来做）。
    fn drive_parked_setup(&self, cx: &mut TaskContext<'_>) {
        let mut parked = self.setup_driver.borrow_mut().take();
        if let Some(task) = parked.as_mut() {
            if task.as_mut().poll(cx).is_pending() {
                *self.setup_driver.borrow_mut() = parked;
            }
        }
    }

    fn finish_setup(&self, state: SetupState) {
        *self.setup.borrow_mut() = state;
        self.setup_signal.fire(());
    }

    /// 清理是否已经跑完（回滚登记去重时用）。
    pub(crate) fn cleanup_is_done(&self) -> bool {
        matches!(&*self.cleanup.borrow(), EffectCleanupState::Done(_))
    }

    /// 清理是否已经被触发（正在跑或已完成）——`Disposer::is_disposed` 用。
    pub(crate) fn cleanup_started(&self) -> bool {
        !matches!(&*self.cleanup.borrow(), EffectCleanupState::Live)
    }

    /// 记一条 `plugin.panicked` 日志（panic 收口用）。
    /// 记一条 `plugin.panicked` 日志（带上 panic 载荷里的人话）。
    fn log_panic(&self, what: &str, payload: &str) {
        if let Some(cell) = self.owner.upgrade() {
            Logger::new(Rc::from("cordis.effect"), cell.uid(), cell.kernel.clone()).log_error_code(
                LogLevel::Error,
                ErrorCode::PluginPanicked,
                format!(
                    "{what} of effect {label} panicked: {payload}",
                    label = self.label
                ),
            );
        }
    }
}

/// 显式嵌套作用域（D-M1-05）：`ctx.effect` / `ctx.effect_async` 的 init 拿到的句柄。
///
/// 在这里注册的子 effect 归父 effect 拥有：父 effect 清理时子清理逆序串行（§6.5）。
pub struct EffectScope {
    node: Rc<EffectNode>,
    ctx: Context,
}

impl std::fmt::Debug for EffectScope {
    /// 只打这个作用域的 label：不顺着父 effect 链把整棵 effect 树打出来。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EffectScope")
            .field("label", &self.node.label)
            .finish()
    }
}

impl EffectScope {
    /// 本作用域的 label。
    pub fn label(&self) -> &str {
        &self.node.label
    }

    /// 在本 effect 下注册一个同步子 effect。失败时逆序回滚已收集的清理并上抛错误（T-LIFE-02）。
    ///
    /// # Errors
    ///
    /// - `lifecycle.inactive_effect`：注册门关闭（fiber 正在卸载或已 dispose）。
    /// - `plugin.panicked`：`init` 里 panic（已回滚）。
    /// - 其余错误原样上抛 `init` 返回的错误。
    pub fn effect<F>(&self, label: &str, init: F) -> Result<Disposer, CordisError>
    where
        F: FnOnce(&EffectScope) -> Result<Disposer, CordisError>,
    {
        register_effect_sync(&self.ctx, Some(self.node.clone()), label, init)
    }

    /// 在本 effect 下注册一个异步子 effect（注册先于 setup）。
    ///
    /// # Errors
    ///
    /// - `lifecycle.inactive_effect`：注册门关闭（fiber 正在卸载或已 dispose；M1：拒绝必须可观察）。
    /// - 执行器拒绝接收 setup 任务时原样上抛它的错误（节点已收敛成 setup 失败）。
    pub fn effect_async<F>(&self, label: &str, init: F) -> Result<Disposer, CordisError>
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
    parent: Option<EffectId>,
    children: Vec<EffectSnapshot>,
}

impl EffectSnapshot {
    /// effect 身份（§6.5 的 `(generation, seq)`）。
    pub fn id(&self) -> EffectId {
        self.id
    }

    /// 父 effect 的身份；顶层条目为 `None`（m3：§6.5 的 `parent` 字段）。
    pub fn parent(&self) -> Option<EffectId> {
        self.parent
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

pub(crate) fn snapshot(node: &Rc<EffectNode>, parent: Option<EffectId>) -> EffectSnapshot {
    let own_id = node.id;
    let children = node
        .children
        .borrow()
        .iter()
        .map(|child| snapshot(child, Some(own_id)))
        .collect();
    EffectSnapshot {
        id: node.id,
        label: node.label.clone(),
        parent: parent.or(node.parent),
        children,
    }
}

/// 等一个 effect 节点的清理完成；需要时先触发它。panic 在这里收口（M2 ②）。
pub(crate) struct EffectCleanupWait {
    pub(crate) node: Rc<EffectNode>,
}

impl Future for EffectCleanupWait {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<()> {
        let node = &self.node;
        // 没有执行器时，异步 setup 停放在节点上：由等待点推进它，否则清理会永久等 setup 屏障。
        node.drive_parked_setup(cx);
        let sig = trigger_effect_cleanup(node);
        if sig.is_fired() {
            return Poll::Ready(());
        }
        // 取出来再 poll：清理过程里可能重入同一个节点。
        let mut fut = node.cleanup_future.borrow_mut().take();
        let polled = fut
            .as_mut()
            .map(|inner| catch_unwind(AssertUnwindSafe(|| inner.as_mut().poll(cx))));
        match polled {
            // 没有 future 可 poll：另一个等待方正拿着它。挂到这次清理的信号上，别丢唤醒。
            None => {
                let wait = {
                    let state = node.cleanup.borrow();
                    match &*state {
                        EffectCleanupState::Running(sig) => Some(sig.clone()),
                        _ => None,
                    }
                };
                match wait {
                    Some(sig) => sig.poll_ready(cx).map(|_| ()),
                    None => Poll::Pending,
                }
            }
            Some(Ok(Poll::Ready(()))) => {
                finish_effect_cleanup(node);
                Poll::Ready(())
            }
            Some(Ok(Poll::Pending)) => {
                *node.cleanup_future.borrow_mut() = fut;
                Poll::Pending
            }
            Some(Err(payload)) => {
                // 清理里的 unwind：记日志 + 收口，不穿透等待方，其它清理照常进行（K6 失败隔离）。
                // 为什么 `AssertUnwindSafe` 可靠（R5）：这个 future 随后就被丢掉，`finish_effect_cleanup`
                // 把节点状态收成 Done 并唤醒等待方，没人再 poll 它。
                node.log_panic("cleanup", &crate::kernel::panic_message(&*payload));
                finish_effect_cleanup(node);
                Poll::Ready(())
            }
        }
    }
}

/// 触发一个 effect 节点的清理（幂等），返回它的完成信号。
pub(crate) fn trigger_effect_cleanup(node: &Rc<EffectNode>) -> Rc<Signal<()>> {
    let sig = {
        let mut state = node.cleanup.borrow_mut();
        match &*state {
            // 已经触发过（在跑 / 已完成）：join 同一次清理。
            EffectCleanupState::Done(sig) | EffectCleanupState::Running(sig) => return sig.clone(),
            EffectCleanupState::Live => {}
        }
        let sig = Signal::new();
        *state = EffectCleanupState::Running(sig.clone());
        sig
    };
    // 清理顺序：等 setup 屏障 → 子清理逆序串行 → 自己的 disposer（§6.5 + PR §4 的 m4 口径）。
    //
    // **只持 `Weak<EffectNode>`**：这个 future 就存在节点自己身上（`node.cleanup_future`），
    // 如果它持强 `Rc<EffectNode>`，清理停在 Pending 时就是 `node → future → node` 的自环（N3）。
    // 每一段要做的事都先把信号 / 子节点 / own disposer 取出来再 await，不把节点带过 await 点。
    let node_weak = Rc::downgrade(node);
    let future: LocalBoxFuture<'static, ()> = Box::pin(async move {
        // 1) 等 setup 屏障：只把信号克隆出来等。
        let setup_signal = match node_weak.upgrade() {
            Some(node) => node.setup_signal.clone(),
            None => return,
        };
        setup_signal.wait().await;
        drop(setup_signal);
        // 2) 逆序清子 effect（子节点不回指父节点，也不指 fiber：`owner` 是 `Weak`）。
        let children: Vec<Rc<EffectNode>> = match node_weak.upgrade() {
            Some(node) => std::mem::take(&mut *node.children.borrow_mut()),
            None => return,
        };
        for child in children.into_iter().rev() {
            EffectCleanupWait { node: child }.await;
        }
        // 3) 自己的 disposer（`Disposer` 对节点只有 `Weak`，panic 钩子对内核也是 `Weak`）。
        let own = match node_weak.upgrade() {
            Some(node) => node.own.borrow_mut().take(),
            None => return,
        };
        if let Some(disposer) = own {
            disposer.dispose().await;
        }
    });
    *node.cleanup_future.borrow_mut() = Some(future);
    sig
}

/// 就地推进一次清理 future（同步清理会在这里跑完）；没跑完就把 future 放回去。
fn poll_effect_cleanup_once(node: &Rc<EffectNode>) {
    let mut fut = node.cleanup_future.borrow_mut().take();
    if let Some(inner) = fut.as_mut() {
        let waker = noop_waker();
        let mut cx = TaskContext::from_waker(&waker);
        // 为什么 `AssertUnwindSafe` 可靠（R5）：这里的 poll 只是把「同步清理」就地跑完，
        // 一旦 unwind 就丢弃这个 future 并把节点收成 Done，不会在 unwind 之后再用它。
        match catch_unwind(AssertUnwindSafe(|| inner.as_mut().poll(&mut cx))) {
            Ok(Poll::Ready(())) => {
                finish_effect_cleanup(node);
                return;
            }
            Ok(Poll::Pending) => {}
            Err(payload) => {
                node.log_panic("cleanup", &crate::kernel::panic_message(&*payload));
                finish_effect_cleanup(node);
                return;
            }
        }
    }
    *node.cleanup_future.borrow_mut() = fut;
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

/// 清理 panic 时的日志钩子（绑定 fiber 与 effect label）。
/// 清理 panic 时的日志钩子。
///
/// **只持 `Weak`**：钩子挂在 `Disposer` 上、`Disposer` 挂在 effect 节点上，如果钩子持强
/// `Rc<KernelState>`，就凑成 `node → own → disposer → hook → kernel → spawner → 队列 → node`
/// 的强环（M1）。升级拿不到就说明内核已经没人持有，这时也没有 sink 可写，直接跳过。
fn panic_hook(cell: &Rc<FiberCell>, label: &str) -> PanicHook {
    let kernel = Rc::downgrade(&cell.kernel);
    let owner = Rc::downgrade(cell);
    let label: Rc<str> = Rc::from(label);
    Rc::new(move |payload: &str| {
        let Some(kernel) = kernel.upgrade() else {
            return;
        };
        let uid = owner.upgrade().and_then(|cell| cell.uid());
        Logger::new(Rc::from("cordis.effect"), uid, kernel).log_error_code(
            LogLevel::Error,
            ErrorCode::PluginPanicked,
            format!("cleanup of effect {label} panicked: {payload}"),
        );
    })
}

/// 同步 effect 注册（`ctx.effect` / `EffectScope::effect`）。
///
/// `owner` 为 `None` 时挂在 fiber 顶层；为 `Some` 时挂在父 effect 下。
///
/// 失败（含 setup 内 panic，B1）时**就地**完成逆序回滚再返回错误（m7）；回滚里有异步清理时，
/// 剩下的交给 owner 的卸载 join（T-LIFE-03）。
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
    let parent_id = owner.as_ref().map(|node| node.id);
    let node = EffectNode::new(label, &cell, cell.effect_generation(), parent_id);
    attach_effect(ctx, owner, node.clone());

    let scope = EffectScope {
        node: node.clone(),
        ctx: ctx.clone(),
    };
    // B1：setup 内的 panic 也要收敛成「setup 失败」，不能让节点停在 setup=Pending
    //（否则 run_unload 会永久 join 在 setup 屏障上）。
    // 为什么 `AssertUnwindSafe` 可靠（R5）：`init` 是 `FnOnce`，这一次调用里就 consume 掉了；
    // unwind 之后我们立刻把节点收敛成 setup 失败并摘表回滚，不会再碰 `scope` 或节点半写状态。
    let outcome = catch_unwind(AssertUnwindSafe(|| init(&scope))).unwrap_or_else(|payload| {
        Err(CordisError::new(
            ErrorCode::PluginPanicked,
            format!(
                "effect {label} setup panicked: {}",
                crate::kernel::panic_message(&*payload)
            ),
        ))
    });

    match outcome {
        Ok(own) => {
            let hook = panic_hook(&cell, label);
            let own = own.with_panic_hook(hook.clone());
            *node.own.borrow_mut() = Some(own);
            node.finish_setup(SetupState::Done);
            Ok(Disposer::for_effect(&node, hook))
        }
        Err(error) => {
            node.finish_setup(SetupState::Failed);
            // 回滚：从归属列表移除条目 + 逆序清已收集的清理（T-LIFE-02）。
            detach_effect(ctx, &node);
            rollback_effect(&node, &cell);
            Err(error)
        }
    }
}

/// 异步 effect 注册（`ctx.effect_async`）：注册先于 setup（T-LIFE-01、T-LIFE-10）。
///
/// 注册门失败返回 `lifecycle.inactive_effect`，调用方能够观察到被拒（M1）；
/// 因此返回类型与 §7.1 的示意（`-> Disposer`）不同，见 PR §4。
pub(crate) fn register_effect_async<F>(
    ctx: &Context,
    owner: Option<Rc<EffectNode>>,
    label: &str,
    init: F,
) -> Result<Disposer, CordisError>
where
    F: Future<Output = Result<Disposer, CordisError>> + 'static,
{
    let cell = ctx.fiber_cell();
    cell.assert_can_register_effect()?;
    let parent_id = owner.as_ref().map(|node| node.id);
    let node = EffectNode::new(label, &cell, cell.effect_generation(), parent_id);
    attach_effect(ctx, owner, node.clone());

    let hook = panic_hook(&cell, label);
    // 停放 / 排队的 setup 任务**只持 Weak**：节点保住任务、任务不能再保住节点（M1）。
    let setup_node = Rc::downgrade(&node);
    let setup_cell = Rc::downgrade(&cell);
    let setup_task: LocalBoxFuture<'static, ()> = Box::pin({
        let hook = hook.clone();
        async move {
            // 异步 setup 的 panic 也收口成「setup 失败」（M2 ②），不穿透任务队列。
            let outcome = guard_result(init).await;
            // setup 跑完之后再升级：fiber 已经没人持有时，这次 setup 没有落点，直接结束。
            let (Some(node), Some(cell)) = (setup_node.upgrade(), setup_cell.upgrade()) else {
                return;
            };
            match outcome {
                Ok(own) => {
                    let own = own.with_panic_hook(hook);
                    *node.own.borrow_mut() = Some(own);
                    node.finish_setup(SetupState::Done);
                }
                Err(error) => {
                    node.finish_setup(SetupState::Failed);
                    // setup 是未来且失败 → 回滚 + logger.error，不改 fiber 状态（§6.5）。
                    Logger::new(Rc::from("cordis.effect"), cell.uid(), cell.kernel.clone())
                        .log_error_code(
                            LogLevel::Error,
                            error.code,
                            format!(
                                "effect {label} setup failed: {message}",
                                label = node.label,
                                message = error.message
                            ),
                        );
                    detach_effect_from_cell(&cell, &node);
                    rollback_effect(&node, &cell);
                }
            }
        }
    });
    // 三处 spawn 结果统一口径：交出 / 停在节点由等待点推进 / 拒绝则收敛成 setup 失败。
    match hand_off(&cell.kernel, &node, setup_task) {
        Ok(()) => {}
        Err(error) => {
            node.finish_setup(SetupState::Failed);
            detach_effect_from_cell(&cell, &node);
            rollback_effect(&node, &cell);
            return Err(error);
        }
    }
    Ok(Disposer::for_effect(&node, hook))
}

/// 回滚一个 setup 失败的节点：就地跑同步清理，剩下的（异步清理）交给 owner 的卸载 join。
fn rollback_effect(node: &Rc<EffectNode>, cell: &Rc<FiberCell>) {
    let sig = trigger_effect_cleanup(node);
    poll_effect_cleanup_once(node);
    if sig.is_fired() {
        return;
    }
    // 还有异步清理没跑完：让 owner 的卸载 join 它（T-LIFE-03），并给执行器一个驱动机会。
    cell.add_pending_cleanup(node.clone());
    drive_with_executor(&cell.kernel, node);
}

/// 把一段驱动任务交给执行器（统一口径）：
/// - `Spawned`：执行器会驱动它；
/// - `Parked`：没有执行器 → 停在节点上，由等待点（`EffectCleanupWait`）推进；
/// - `Rejected`：执行器拒绝 → 回 `Err`，调用方按「setup 失败 + 摘表 + 回滚」收敛。
///
/// 三种结果都有落点，不存在「任务被默默丢掉、节点却还在表里」的分支。
fn hand_off(
    kernel: &Rc<KernelState>,
    node: &Rc<EffectNode>,
    task: LocalBoxFuture<'static, ()>,
) -> Result<(), CordisError> {
    match kernel.spawn(task) {
        SpawnOutcome::Spawned => Ok(()),
        SpawnOutcome::Parked(task) => {
            *node.setup_driver.borrow_mut() = Some(task);
            Ok(())
        }
        SpawnOutcome::Rejected(error) => Err(error),
    }
}

/// 给执行器一个驱动这次清理的机会（没有执行器时不排任务：清理 future 就在节点上，
/// 由等待点或 owner 的卸载 join 推进——与 setup 的「停放」是同一条口径）。
fn drive_with_executor(kernel: &Rc<KernelState>, node: &Rc<EffectNode>) {
    match kernel.spawn(Box::pin(EffectCleanupWait { node: node.clone() })) {
        // 交给执行器，或没有执行器（等待点 / owner 的卸载会推进）——两种都不用这里再做什么。
        SpawnOutcome::Spawned | SpawnOutcome::Parked(_) => {}
        SpawnOutcome::Rejected(error) => {
            kernel.logger("cordis.effect").log_error_code(
                LogLevel::Error,
                error.code,
                format!(
                    "spawner rejected the cleanup driver of effect {label}",
                    label = node.label
                ),
            );
        }
    }
}

/// 把节点挂进归属列表（fiber 顶层或父 effect 的子列表）。
fn attach_effect(ctx: &Context, owner: Option<Rc<EffectNode>>, node: Rc<EffectNode>) {
    match owner {
        Some(parent) => parent.children.borrow_mut().push(node),
        None => ctx.fiber_cell().effects.borrow_mut().push(node),
    }
}

/// 回滚一个刚注册、还没被依赖的顶层 effect（§internal/plugin§ 发布失败时用）。
///
/// 只从归属列表摘掉，**不跑它的清理**：调用方（§create_plugin_fiber§ 的回滚）自己已经收了尾，
/// 再跑一次清理等于让被回滚的那个 disposer 第二次生效。
pub(crate) fn rollback_registered_effect(ctx: &Context, disposer: &Disposer) {
    let Some(node) = disposer.effect_node() else {
        return;
    };
    detach_effect_from_cell(&ctx.fiber_cell(), &node);
}

fn detach_effect(ctx: &Context, node: &Rc<EffectNode>) {
    detach_effect_from_cell(&ctx.fiber_cell(), node);
}

/// 从 fiber 顶层列表与父 effect 的子列表里都摘掉（两处都查，避免记错归属）。
///
/// 代价：每次摘表都走一遍整棵 effect 树（各层 `retain` + 逐层 clone `Rc`），n 个顶层 effect
/// 顺序清理是 O(n²) 次扫描。当前规模（单 fiber 数个 effect）无感，所以先不按 `node.parent`
/// 定位所属层；等 effect 数量上规模再改成按父指针定位（R9）。
fn detach_effect_from_cell(cell: &Rc<FiberCell>, node: &Rc<EffectNode>) {
    cell.effects
        .borrow_mut()
        .retain(|item| !Rc::ptr_eq(item, node));
    let mut stack: Vec<Rc<EffectNode>> = cell.effects.borrow().clone();
    while let Some(current) = stack.pop() {
        current
            .children
            .borrow_mut()
            .retain(|item| !Rc::ptr_eq(item, node));
        let next: Vec<Rc<EffectNode>> = current.children.borrow().clone();
        stack.extend(next);
    }
}
