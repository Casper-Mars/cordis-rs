//! 内核状态与执行器接缝：`LocalSpawner` trait、一次性信号（带 waker 注册）。
//!
//! 内核状态是 `Rc` / `RefCell`（`!Send`，设计 §5.2 第 2 条）。**内核不带执行器**：
//! 它只声明 `LocalSpawner` 这一个单方法 trait，任务由宿主／测试注入的执行器来驱动
//! （`cordis-runtime` 卡接上 tokio current_thread + LocalSet；测试用实现同一 trait 的最小驱动）。
//!
//! 等待原语能被真实执行器唤醒：`Signal` 在 `wait` 时登记 waker，`fire` 时逐个唤醒
//! （M3）。没有执行器注入时，转移任务被「停放」在 fiber 上，由等待点自己 poll（不注册公共驱动入口）。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::task::{Context as TaskContext, Poll, Waker};

use futures_util::future::LocalBoxFuture;

use crate::error::{CordisError, ErrorCode};
use crate::fiber::PluginRuntime;
use crate::logger::{LogLevel, LogSink, Logger};

/// 内核自己的插件运行记录键：类型身份 + 名字（K7）。
pub(crate) type PluginKey = (std::any::TypeId, Rc<str>);

/// 把一段 `!Send` 任务提交到内核逻辑环上的最小抽象（API-10 的内核侧形态）。
///
/// 内核只用这个 trait 提交任务（fiber 的转移、异步 effect 的 setup）；任务本身 `!Send`，
/// 实现方必须是单线程的。返回 `Err` 表示环已关闭或拒绝（内核不 panic，只回错误码）。
///
/// M1 不提供实现：`cordis-runtime` 会用 tokio current_thread + LocalSet 实现它；
/// 测试用实现同一 trait 的最小驱动（`tests/support`）。
pub trait LocalSpawner {
    /// 提交一个 `!Send` 任务。返回 `Err` 表示环已关闭或拒绝（内核不 panic，只回错误码）。
    ///
    /// # Errors
    ///
    /// 环已关闭或拒绝接收任务时返回错误；错误码由实现方给（内核只把它记一条日志并向调用方上抛）。
    fn spawn_local(&self, task: LocalBoxFuture<'static, ()>) -> Result<(), CordisError>;
}

/// `KernelState::spawn` 的结果：任务被谁接手了。
pub(crate) enum SpawnOutcome {
    /// 交给执行器了。
    Spawned,
    /// 没有执行器：任务退回调用方（由等待点自己 poll，见 `FiberCell::settled`）。
    Parked(LocalBoxFuture<'static, ()>),
    /// 执行器拒绝了：错误已经记过日志。
    Rejected(CordisError),
}

/// 停放任务的标签：一条被停放的任务属于谁。
///
/// 目前只有 fiber 的转移走停放表；异步 effect 的 setup 停在它自己的节点上（`EffectNode::setup_driver`），
/// 同样只持 `Weak`，不构成强环。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ParkTag {
    /// 某个 fiber 的转移（用 fiber 的 `ctx_id` 做稳定身份：`uid` 在 dispose 后会清空）。
    Transition(u64),
}

/// `Parked::poll` 的结果。
pub(crate) enum ParkPoll {
    /// 还没跑完，仍然停着。
    Pending,
    /// 跑完了，条目已移除。
    Done,
    /// 没有这个标签的停放项（已经跑完或被取消）。
    Absent,
}

/// 停放表：没有执行器（或等待点驱动）时，转移 / 异步 setup 的 future 停在这里。
///
/// **所有者是 Context 树**（`ContextNode.parked`），内核只持 `Weak<Parked>`。
/// 这条所有权方向是刻意的：停放着的 future 会持有它驱动的 fiber（以及 apply 拿到的
/// `Context`），如果停放表挂在 fiber 或内核下面，就成了 `cell → 停放表 → future → cell`
/// 的强引用环，句柄丢光也不释放；挂在 Context 树下则只有 `cell → kernel → Weak<Parked>`，
/// 环断掉了（见 PR §0.5 / M1）。
pub(crate) struct Parked {
    entries: RefCell<Vec<(ParkTag, LocalBoxFuture<'static, ()>)>>,
}

impl Parked {
    pub(crate) fn new() -> Rc<Self> {
        Rc::new(Self {
            entries: RefCell::new(Vec::new()),
        })
    }

    /// 停放一条任务（同一 tag 只应停一条；重复停放会替换掉旧的）。
    pub(crate) fn park(&self, tag: ParkTag, task: LocalBoxFuture<'static, ()>) {
        let mut entries = self.entries.borrow_mut();
        if let Some(slot) = entries.iter_mut().find(|(item, _)| *item == tag) {
            slot.1 = task;
            return;
        }
        entries.push((tag, task));
    }

    /// 推进一条停放的任务：取出来 poll 一次，`Pending` 就放回去。
    pub(crate) fn poll(&self, tag: &ParkTag, cx: &mut TaskContext<'_>) -> ParkPoll {
        let Some(index) = self
            .entries
            .borrow()
            .iter()
            .position(|(item, _)| item == tag)
        else {
            return ParkPoll::Absent;
        };
        // 取出来再 poll：被 poll 的 future 可能重入同一个停放表（不能持有借用）。
        let task = self.entries.borrow_mut().swap_remove(index);
        let mut task = task.1;
        match task.as_mut().poll(cx) {
            Poll::Ready(()) => ParkPoll::Done,
            Poll::Pending => {
                self.entries.borrow_mut().push((*tag, task));
                ParkPoll::Pending
            }
        }
    }
}

/// 取（必要时补一张）停放表。
///
/// 正常路径下停放表由 Context 树持有；只有「所有 Context 都已丢弃、还留着 fiber 句柄」这种
/// 退化情形才会补一张新的，并登记回内核，让等待点仍然能找到它。
pub(crate) fn parked_for(kernel: &Rc<KernelState>) -> Rc<Parked> {
    if let Some(parked) = kernel.parked() {
        return parked;
    }
    let parked = Parked::new();
    kernel.register_parked(&parked);
    parked
}

/// 内核共享状态（root 唯一，`Rc`）。
pub(crate) struct KernelState {
    pub(crate) next_ctx_id: Cell<u64>,
    pub(crate) next_label: Cell<u64>,
    pub(crate) next_fiber_uid: Cell<u64>,
    pub(crate) next_effect_generation: Cell<u64>,
    pub(crate) next_effect_seq: Cell<u64>,
    /// 执行器（`None` = 没注入：fiber 的转移靠等待点推进）。
    pub(crate) spawner: Option<Rc<dyn LocalSpawner>>,
    /// 停放表（**弱引用**：强引用在 Context 树上，见 `Parked` 的说明）。
    parked: RefCell<Weak<Parked>>,
    pub(crate) log_sink: RefCell<Option<Rc<dyn LogSink>>>,
    pub(crate) runtimes: RefCell<HashMap<PluginKey, Rc<PluginRuntime>>>,
}

impl KernelState {
    pub(crate) fn new(spawner: Option<Rc<dyn LocalSpawner>>, parked: Weak<Parked>) -> Rc<Self> {
        Rc::new(Self {
            next_ctx_id: Cell::new(1),
            next_label: Cell::new(1),
            next_fiber_uid: Cell::new(1),
            next_effect_generation: Cell::new(1),
            next_effect_seq: Cell::new(1),
            spawner,
            parked: RefCell::new(parked),
            log_sink: RefCell::new(None),
            runtimes: RefCell::new(HashMap::new()),
        })
    }

    /// 停放表（所有 Context 都丢了之后是 `None`；`parked_for` 会补一张新的并登记回来）。
    pub(crate) fn parked(&self) -> Option<Rc<Parked>> {
        self.parked.borrow().upgrade()
    }

    fn register_parked(&self, parked: &Rc<Parked>) {
        *self.parked.borrow_mut() = Rc::downgrade(parked);
    }

    /// 停放一条任务；没有停放表时返回 `false`（调用方按「这一轮无法驱动」收口）。
    pub(crate) fn park(&self, tag: ParkTag, task: LocalBoxFuture<'static, ()>) -> bool {
        match self.parked() {
            Some(parked) => {
                parked.park(tag, task);
                true
            }
            None => false,
        }
    }

    /// 推进一条停放的任务。
    pub(crate) fn poll_parked(&self, tag: &ParkTag, cx: &mut TaskContext<'_>) -> ParkPoll {
        match self.parked() {
            Some(parked) => parked.poll(tag, cx),
            None => ParkPoll::Absent,
        }
    }

    /// 起一个**只持 `Weak`** 的驱动任务交给执行器：它只是把 poll 转发给停放表，
    /// 不持任何强引用，所以执行器队列不会把 fiber 钉住（M1）。
    ///
    /// 返回是否真的交给了执行器：没交出去（没执行器 / 执行器拒绝）时，等待点
    /// （`FiberCell::settled`）接手推进停放表里的那一份。
    pub(crate) fn spawn_parked_driver(self: &Rc<Self>, tag: ParkTag) -> bool {
        let Some(parked) = self.parked() else {
            return false;
        };
        let weak = Rc::downgrade(&parked);
        let task: LocalBoxFuture<'static, ()> = Box::pin(std::future::poll_fn(move |cx| {
            let Some(parked) = weak.upgrade() else {
                return Poll::Ready(());
            };
            match parked.poll(&tag, cx) {
                ParkPoll::Pending => Poll::Pending,
                ParkPoll::Done | ParkPoll::Absent => Poll::Ready(()),
            }
        }));
        // 没有执行器（`Parked`）或执行器拒绝：任务不需要了，等待点会推进停放表里的那一份。
        matches!(self.spawn(task), SpawnOutcome::Spawned)
    }

    /// 内核自己的日志门面（不带 fiber 身份）。
    pub(crate) fn logger(self: &Rc<Self>, name: &str) -> Logger {
        Logger::new(Rc::from(name), None, self.clone())
    }

    /// 提交任务：没有执行器就退回调用方，执行器拒绝就记日志并回 `Rejected`。
    pub(crate) fn spawn(self: &Rc<Self>, task: LocalBoxFuture<'static, ()>) -> SpawnOutcome {
        match &self.spawner {
            None => SpawnOutcome::Parked(task),
            Some(spawner) => match spawner.spawn_local(task) {
                Ok(()) => SpawnOutcome::Spawned,
                Err(error) => {
                    self.logger("cordis.kernel").log_error_code(
                        LogLevel::Error,
                        error.code,
                        format!(
                            "spawner rejected a task: {message}",
                            message = error.message
                        ),
                    );
                    SpawnOutcome::Rejected(error)
                }
            },
        }
    }

    pub(crate) fn next_ctx_id(&self) -> u64 {
        let id = self.next_ctx_id.get();
        self.next_ctx_id.set(id + 1);
        id
    }

    pub(crate) fn next_label(&self) -> crate::context::Label {
        let id = self.next_label.get();
        self.next_label.set(id + 1);
        crate::context::Label::from_raw(id)
    }

    pub(crate) fn next_fiber_uid(&self) -> u64 {
        let uid = self.next_fiber_uid.get();
        self.next_fiber_uid.set(uid + 1);
        uid
    }

    /// effect 注册序（effect id 的 `seq` 一半）。
    pub(crate) fn next_effect_seq(&self) -> u64 {
        let seq = self.next_effect_seq.get();
        self.next_effect_seq.set(seq + 1);
        seq
    }

    /// 新开一代 effect（fiber 每次激活一代，effect id 的 `generation` 一半）。
    pub(crate) fn next_effect_generation(&self) -> u64 {
        let generation = self.next_effect_generation.get();
        self.next_effect_generation.set(generation + 1);
        generation
    }

    /// 依赖查找的接缝（K3）：M1 的服务表在下一张卡，这里恒返回 `None`。
    ///
    /// 返回值是依赖实现在依赖 epoch 里的身份（impl uid）。有依赖而查不到实现时，
    /// fiber 的 epoch 保持 `Inactive`，停在 `Pending`。
    pub(crate) fn find_dependency(&self, _name: &str) -> Option<u64> {
        None
    }

    /// 按插件身份复用运行记录（K7）：同一插件多个 fiber 共用名字与 Config。
    pub(crate) fn intern_runtime(&self, key: PluginKey, name: Rc<str>) -> Rc<PluginRuntime> {
        if let Some(existing) = self.runtimes.borrow().get(&key) {
            return existing.clone();
        }
        let runtime = Rc::new(PluginRuntime::new(name));
        self.runtimes.borrow_mut().insert(key, runtime.clone());
        runtime
    }
}

/// 一次性信号：`fire` 一次，`wait` 可以多等（join）。
///
/// **waker 注册**：`wait` 的 poll 在没就绪时登记当前 waker，`fire` 时把它们逐个唤醒——
/// 真实执行器（LocalSet 等）因此能把这个等待任务重新排上，不依赖外部轮询。
pub(crate) struct Signal<T> {
    inner: RefCell<SignalInner<T>>,
}

struct SignalInner<T> {
    value: Option<T>,
    wakers: Vec<Waker>,
}

impl<T: Clone> Signal<T> {
    pub(crate) fn new() -> Rc<Self> {
        Rc::new(Self {
            inner: RefCell::new(SignalInner {
                value: None,
                wakers: Vec::new(),
            }),
        })
    }

    pub(crate) fn fire(&self, value: T) {
        let wakers = {
            let mut inner = self.inner.borrow_mut();
            if inner.value.is_some() {
                return;
            }
            inner.value = Some(value);
            std::mem::take(&mut inner.wakers)
        };
        // 唤醒在借用之外做：waker 实现可能重入内核。
        for waker in wakers {
            waker.wake();
        }
    }

    pub(crate) fn is_fired(&self) -> bool {
        self.inner.borrow().value.is_some()
    }

    /// 等信号；已就绪时立即返回。
    pub(crate) fn wait(self: &Rc<Self>) -> SignalWait<T> {
        SignalWait {
            signal: self.clone(),
        }
    }

    /// 就绪则给出值，否则登记 waker 并返回 `Pending`。
    pub(crate) fn poll_ready(&self, cx: &mut TaskContext<'_>) -> Poll<T> {
        let mut inner = self.inner.borrow_mut();
        if let Some(value) = &inner.value {
            return Poll::Ready(value.clone());
        }
        if !inner.wakers.iter().any(|waker| waker.will_wake(cx.waker())) {
            inner.wakers.push(cx.waker().clone());
        }
        Poll::Pending
    }
}

/// `Signal::wait` 的等待句柄。
pub(crate) struct SignalWait<T> {
    signal: Rc<Signal<T>>,
}

impl<T: Clone> Future for SignalWait<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<T> {
        self.signal.poll_ready(cx)
    }
}

/// 从 `catch_unwind` 的载荷里取一句人话（`&str` / `String`，其它类型给个占位）。
///
/// 收口 panic 时把它写进错误 `message` 与日志，别只留固定话术（R5）。
pub(crate) fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&'static str>() {
        return (*text).to_string();
    }
    if let Some(text) = payload.downcast_ref::<String>() {
        return text.clone();
    }
    "non-string panic payload".to_string()
}

/// 在任务边界收口 panic：把 unwind 变成「这一次 poll 就结束」，并让调用方收尾。
///
/// 用在任务（spawn 出去的那段）的轮询点：一次 unwind 不能穿过执行器打到等待方，
/// 也不能把内核状态留在半成品（§5.1「任务内 panic 在 fiber 边界被捕获」）。
///
/// `on_panic` 收到 panic 载荷里的一句话（`panic_message`），调用方把它记进日志。
pub(crate) async fn guard_unit<F: Future<Output = ()>>(fut: F, on_panic: impl FnOnce(String)) {
    let mut fut = Box::pin(fut);
    let mut on_panic = Some(on_panic);
    std::future::poll_fn(move |cx: &mut TaskContext<'_>| {
        // 为什么 `AssertUnwindSafe` 可靠（R5）：这里只 poll 被包的那段任务一次；
        // 一旦 unwind 就把它整个丢掉、永不再 poll，而调用方的 `on_panic` 会把 fiber 记成
        // `Failed` 并清掉 inertia，所以外部看不到半写的状态。
        match catch_unwind(AssertUnwindSafe(|| fut.as_mut().poll(cx))) {
            Ok(Poll::Pending) => Poll::Pending,
            Ok(Poll::Ready(())) => Poll::Ready(()),
            Err(payload) => {
                if let Some(hook) = on_panic.take() {
                    hook(panic_message(&*payload));
                }
                Poll::Ready(())
            }
        }
    })
    .await
}

/// 在结果未来上收口 panic：返回 `Err(plugin.panicked)`，让上层走失败路径
/// （apply、异步 effect 的 setup 都用它）。
pub(crate) async fn guard_result<T, F>(fut: F) -> Result<T, CordisError>
where
    F: Future<Output = Result<T, CordisError>>,
{
    let mut fut = Box::pin(fut);
    std::future::poll_fn(move |cx: &mut TaskContext<'_>| {
        // 为什么 `AssertUnwindSafe` 可靠（R5）：被包的未来在 panic 之后立刻被整个丢掉，
        // 调用方（apply / 异步 setup / 过渡任务）拿到的是 `Err(plugin.panicked)` 并走失败收尾，
        // 不会在 unwind 之后继续使用这个未来。
        match catch_unwind(AssertUnwindSafe(|| fut.as_mut().poll(cx))) {
            Ok(Poll::Pending) => Poll::Pending,
            Ok(Poll::Ready(result)) => Poll::Ready(result),
            Err(payload) => Poll::Ready(Err(CordisError::new(
                ErrorCode::PluginPanicked,
                format!(
                    "plugin task panicked: {message}",
                    message = panic_message(&*payload)
                ),
            ))),
        }
    })
    .await
}
