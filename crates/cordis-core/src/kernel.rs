//! 内核状态与执行器接缝：`LocalSpawner` trait、一次性信号（带 waker 注册）。
//!
//! 内核状态是 `Rc` / `RefCell`（`!Send`，设计 §5.2 第 2 条）。**内核不带执行器**：
//! 它只声明 `LocalSpawner` 这一个单方法 trait，任务由宿主／测试注入的执行器来驱动
//! （`cordis-runtime` 接上 tokio current_thread + LocalSet；测试用实现同一 trait 的最小驱动）。
//!
//! 等待原语能被真实执行器唤醒：`Signal` 在 `wait` 时登记 waker，`fire` 时逐个唤醒。
//! 内核**不持有**这一轮转移的 future：有执行器时它在执行器队列里，没有执行器时它在
//! 等待方手里（见 D-M1-15 的所有权模型）；内核只在 `spawn` 时把任务交出去。
//!
//! 执行器在内核里只持 `Weak`：`ctx → ContextNode → kernel → spawner → 队列 → 任务 → ctx`
//! 这条链断在 `kernel → spawner` 上。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::task::{Context as TaskContext, Poll, Waker};

use futures_util::future::LocalBoxFuture;

use crate::context::{Label, ServiceName};
use crate::error::{CordisError, ErrorCode};
use crate::event::{dispatch_emit, DispatchScope, EventBus};
use crate::fiber::{FiberCell, PluginRuntime};
use crate::internal;
use crate::internal::ServiceEvent;
use crate::logger::{LogLevel, LogSink, Logger, LoggerService};
use crate::service::ServiceRegistry;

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
    /// 没有执行器（执行器没人持有也算）：任务退回调用方，由等待点自己推进。
    Parked(LocalBoxFuture<'static, ()>),
    /// 执行器拒绝了：错误已经记过日志。
    Rejected(CordisError),
}

/// 内核共享状态（root 唯一，`Rc`）。
pub(crate) struct KernelState {
    pub(crate) next_ctx_id: Cell<u64>,
    pub(crate) next_label: Cell<u64>,
    pub(crate) next_fiber_uid: Cell<u64>,
    pub(crate) next_effect_generation: Cell<u64>,
    pub(crate) next_effect_seq: Cell<u64>,
    /// 执行器（`None` = 没注入：fiber 的转移靠等待点推进）。
    ///
    /// **只持 `Weak`**：强引用归宿主 / 测试驱动所有。这一条是刻意的——`apply` 拿到的
    /// `Context` 持有 `ContextNode`、`ContextNode` 持有内核，如果内核又强持执行器、
    /// 执行器队列里正好排着这条转移任务，就凑成
    /// `ctx → ContextNode → kernel → spawner → 队列 → 任务 → ctx` 的强环。
    /// 内核只持 `Weak` 之后这条链就断在 `kernel → spawner` 上。
    pub(crate) spawner: Option<Weak<dyn LocalSpawner>>,
    pub(crate) log_sink: RefCell<Option<Rc<dyn LogSink>>>,
    /// 日志服务（API-25）：exporter 表、全局阈值、按名级别与环形历史（一个内核一份）。
    pub(crate) log_service: Rc<LoggerService>,
    pub(crate) runtimes: RefCell<HashMap<PluginKey, Rc<PluginRuntime>>>,
    /// 服务注册表（§6.3；API-2）：隔离标签 → 实现 + 根作用域表。
    pub(crate) services: ServiceRegistry,
    /// 事件总线（API-5；K8、K9）：每个内核一份，监听归 fiber（注册成 effect）。
    pub(crate) events: EventBus,
}

impl KernelState {
    pub(crate) fn new(spawner: Option<Weak<dyn LocalSpawner>>) -> Rc<Self> {
        Rc::new(Self {
            next_ctx_id: Cell::new(1),
            next_label: Cell::new(1),
            next_fiber_uid: Cell::new(1),
            next_effect_generation: Cell::new(1),
            next_effect_seq: Cell::new(1),
            spawner,
            log_sink: RefCell::new(None),
            log_service: Rc::new(LoggerService::new()),
            runtimes: RefCell::new(HashMap::new()),
            services: ServiceRegistry::new(),
            events: EventBus::new(),
        })
    }

    /// 内核自己的日志门面（不带 fiber 身份）。
    pub(crate) fn logger(self: &Rc<Self>, name: &str) -> Logger {
        Logger::new(Rc::from(name), None, self.clone())
    }

    /// 本内核的日志服务（API-25）：[`Context::logger_service`](crate::Context::logger_service) 的底。
    pub(crate) fn logger_service(&self) -> Rc<LoggerService> {
        self.log_service.clone()
    }

    /// 取执行器（注入过、而且宿主还持有它）。
    ///
    /// 转移的调度要先用它决定「交给执行器」还是「留给等待点」：没有执行器时不该造出一个
    /// 无人接手的任务（否则它被丢掉时会走 `InertiaDriver` 的 Drop 收口，凭空多记一条 warn）。
    /// 拿到的那份直接交给 `spawn_on`，别让 `spawn` 再 upgrade 一次——两次 upgrade 之间
    /// 没有可重入点，第二份一定与第一份相同。
    pub(crate) fn spawner(&self) -> Option<Rc<dyn LocalSpawner>> {
        self.spawner.as_ref().and_then(Weak::upgrade)
    }

    /// 用给定的执行器提交任务：被拒绝就记日志并回错误（`cordis.kernel` 的 Error 一条）。
    pub(crate) fn spawn_on(
        self: &Rc<Self>,
        spawner: &Rc<dyn LocalSpawner>,
        task: LocalBoxFuture<'static, ()>,
    ) -> Result<(), CordisError> {
        match spawner.spawn_local(task) {
            Ok(()) => Ok(()),
            Err(error) => {
                self.logger("cordis.kernel").log_error_code(
                    LogLevel::Error,
                    error.code,
                    format!(
                        "spawner rejected a task: {message}",
                        message = error.message
                    ),
                );
                Err(error)
            }
        }
    }

    /// 提交任务：没有执行器（或执行器已经没人持有了）就退回调用方，执行器拒绝就记日志并回 `Rejected`。
    ///
    /// `SpawnOutcome::Parked(task)` 意味着「这一轮没有被执行器接手」——调用方自己决定怎么收：
    /// 转移任务由等待点驱动（见 `FiberCell::settled`），异步 setup 停在节点上由等待点推进。
    pub(crate) fn spawn(self: &Rc<Self>, task: LocalBoxFuture<'static, ()>) -> SpawnOutcome {
        match self.spawner() {
            None => {
                // 有注入过执行器但现在 upgrade 不到 = 宿主把 `Rc<dyn LocalSpawner>` 丢了。
                // 内核退回「没有执行器」的路径（调用方自己决定怎么收），但要留一条日志：
                // 否则「装了执行器却没人驱动」会静默变成「等待点驱动」。
                if self.spawner.is_some() {
                    self.logger("cordis.kernel").log_error_code(
                        LogLevel::Warn,
                        ErrorCode::Internal,
                        "the injected spawner is gone (its Rc was dropped); falling back to waiter-driven transitions",
                    );
                }
                SpawnOutcome::Parked(task)
            }
            Some(spawner) => match self.spawn_on(&spawner, task) {
                Ok(()) => SpawnOutcome::Spawned,
                Err(error) => SpawnOutcome::Rejected(error),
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

    /// 服务表变化后的依赖收敛（K2、K3；§8.2 第 2 步）。
    ///
    /// 两件事，同一批：
    /// 1. **逐 fiber 校验依赖 + 重算 epoch**：只挑「`inject` 含这个服务名」且「作用域标签相同」的
    ///    fiber（作用域过滤按服务被钉住的标签比）；
    /// 2. **按作用域发 `internal/service`**：可收到它的 hook 归在「作用域标签相同」的那些 fiber
    ///    名下（外加 `global` 的 hook），所以走 crate 内部的 `DispatchScope::OwnedBy`
    ///    （公开的 `EventScope` 只有 `Unfiltered` / `Filtered` 两形态）。
    ///
    /// 目标先收集齐、借用先收起来再 `refresh`：重算 epoch 会驱动转移、发 `internal/status`，
    /// 监听者可能重入注册表。
    pub(crate) fn notify_service(self: &Rc<Self>, name: &ServiceName, label: Label) {
        let cells: Vec<Rc<FiberCell>> = {
            let runtimes = self.runtimes.borrow();
            runtimes
                .values()
                .flat_map(|runtime| runtime.fiber_cells())
                .filter_map(|weak| weak.upgrade())
                .collect()
        };
        let mut targets: Vec<Rc<FiberCell>> = Vec::new();
        let mut owners: Vec<u64> = Vec::new();
        for cell in cells {
            if cell.label_for(name) != Some(label) {
                continue;
            }
            let Some(uid) = cell.uid() else {
                continue;
            };
            owners.push(uid);
            if cell.injects(name) {
                targets.push(cell);
            }
        }
        // 根 fiber 不进运行记录，但监听挂在根上下文上是常态（uid 0）：它的作用域就是根表。
        if self.services.root_label(name) == Some(label) && !owners.contains(&0) {
            owners.push(0);
        }
        for cell in targets {
            cell.refresh();
        }
        let payload = ServiceEvent::new(name.clone());
        if let Err(error) = dispatch_emit(
            self,
            &internal::service(),
            payload,
            &DispatchScope::OwnedBy { fiber_uids: owners },
        ) {
            // 观察者失败只记日志：服务表已经改了，通知失败不能把收敛卡住（§8.4 的失败隔离）。
            self.logger("cordis.services").log_error_code(
                LogLevel::Warn,
                ErrorCode::Internal,
                format!(
                    "internal/service observers failed: {error}",
                    error = CordisError::from(error)
                ),
            );
        }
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
/// 收口 panic 时把它写进错误 `message` 与日志，别只留固定话术。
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
        // 为什么 `AssertUnwindSafe` 可靠：这里只 poll 被包的那段任务一次；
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
        // 为什么 `AssertUnwindSafe` 可靠：被包的未来在 panic 之后立刻被整个丢掉，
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
