//! Runtime / RuntimeBuilder / RuntimeHandle（API-9、API-10；设计 §5.3、§9.3）。
//!
//! 一个 Runtime = 一个 tokio `current_thread` 运行时 + 一个 `LocalSet`。内核状态（`Context` /
//! `Fiber` / `EventBus`）是 `Rc` / `RefCell`（`!Send`），所以内核线程就是**建 Runtime 的那个
//! 线程**：宿主在这个线程上建 Runtime、拿 `root_context()` 装插件、用 `handle.block_on(..)` 驱动它。
//!
//! - 需要并行就开多个 Runtime（多 realm），不把内核改成共享并发（§5.3 / D2）。
//! - `RuntimeHandle` 是 `Send` 的纯数据句柄 `(编号, 内核线程 id)`：真正的状态在本线程的登记表里，
//!   跨线程调用 `spawn_local` / `run_on_reactor` / `block_on` 会得到 `lifecycle.wrong_thread`
//!   （不 panic）。跨线程搬活请宿主自己搭消息通道（M1 不提供跨线程 handle）。
//! - 内核只持 `Weak<dyn LocalSpawner>`（D-M1-15）：强引用 `Rc<dyn LocalSpawner>` 由 `Core` 持有，
//!   活到 Runtime 结束；内核那侧的 `Weak` 因此一直能升级。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context as TaskContext, Poll};
use std::thread::{self, ThreadId};
use std::time::Duration;

use cordis_core::{Context, CordisError, ErrorCode, LocalBoxFuture, LocalSpawner, LogSink};
use tokio::runtime::Runtime as TokioRuntime;
use tokio::task::LocalSet;

use crate::config::RuntimeConfig;
use crate::log::threshold_sink;

thread_local! {
    /// 本线程上的 Runtime 登记表：`编号 → Weak<Core>`。
    ///
    /// `RuntimeHandle` 只带 `(编号, 线程 id)` 两个纯数据（这样它才能跨线程被调用、由
    /// `lifecycle.wrong_thread` 而不是 panic 回答错线程），真实状态按编号在这里找。
    /// 存 `Weak`：表本身不延长 Runtime 的寿命，`Runtime` 一被丢掉，句柄就会得到
    /// 「runtime 已经没人持有了」的错误（而不是悄悄复活一个半死的执行器）。
    static REGISTRY: RefCell<HashMap<u64, Weak<Core>>> = RefCell::new(HashMap::new());
}

thread_local! {
    /// 当前线程上**正在被驱动**的执行器（`Core::drive_local` 进入时置上、返回时恢复）。
    ///
    /// 两个默认驱动（API-32）用它把「要在内核线程上跑的活」投回**本 Runtime 的 `LocalSet`**：它们的
    /// 构造入口是 `::new()`（宿主不必持 `RuntimeHandle`），而 `tokio::task::spawn_local` 那个自由函数
    /// 要求调用点已经在 `LocalSet` 上下文里（在外面调会 panic）。这里给的是**不 panic** 的那条路：
    /// 查不到就当成「没有执行器」，由驱动自己回错误（`TimerDriver::schedule` 的 `CordisError` /
    /// `WatchDriver::watch` 的 `WatchError`）。
    ///
    /// **只有一处写它**：`Core::drive_local`。驱动本地任务的两个调用点（`Core::block_on` 与关停那一轮
    /// 的自驱动）都走那一个私有方法 —— 漏包守卫在编译期看不出来、驱动只会静默退化，所以不给第二个入口。
    static DRIVING: RefCell<Option<Rc<LocalSet>>> = const { RefCell::new(None) };
}

/// Runtime 的进程内编号（诊断与登记键；进程内单调递增）。
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// 「正在驱动这个执行器」的上下文守卫：进入时把 `DRIVING` 置成本 Runtime 的 `LocalSet`，离开时
/// 恢复原值（本 Runtime 的 `block_on` 本来也拒绝嵌套，这里是兜底，不丢外层的值）。
///
/// 私有：唯一的使用点是 [`Core::drive_local`]，那里把「包守卫 + `LocalSet::block_on`」合成一个动作。
struct DrivingGuard {
    previous: Option<Rc<LocalSet>>,
}

impl DrivingGuard {
    /// 进入一轮驱动。
    fn enter(local: &Rc<LocalSet>) -> Self {
        let previous = DRIVING.with(|cell| cell.replace(Some(local.clone())));
        Self { previous }
    }
}

impl Drop for DrivingGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();
        DRIVING.with(|cell| *cell.borrow_mut() = previous);
    }
}

/// 当前线程上正在被驱动的执行器（没有就是 `None`：不在任何 `Runtime` 的 `block_on` 里）。
///
/// 同 crate 的两个默认驱动（API-32）用它：`TokioTimerDriver` 在 `set_sink`（插件激活 / 卸载那条
/// 路径，内核线程上）记下它、之后即使 `schedule` 发生在 `block_on` 之外也能把到点任务投回同一个
/// `LocalSet`；`StdWatchDriver` 在 `watch` 里用它起那条把事件交给 sink 的本地任务。
pub(crate) fn driving_local() -> Option<Rc<LocalSet>> {
    DRIVING.with(|cell| cell.borrow().clone())
}

/// 一个 Runtime 的全部状态（`!Send`，只活在内核线程上）。
struct Core {
    /// 进程内编号。
    id: u64,
    /// 内核线程（建 Runtime 的那个线程）：API-10 的三个入口都在这里校验。
    thread: ThreadId,
    /// 宿主配置（API-11）。
    config: RuntimeConfig,
    /// 根上下文（带执行器注入点，D-M1-15）。宿主用 `Runtime::root_context()` 拿到的是它的克隆。
    root: Context,
    /// `!Send` 任务的本地任务集；在 `Rc` 里是因为 `TokioSpawner` 需要它，而注入点在
    /// `Core` 造出来之前（`Context::root_with_spawner`）就要用。
    local: Rc<LocalSet>,
    /// tokio 单线程运行时：提供时间轮与 `block_on` 的入口。
    rt: TokioRuntime,
    /// 执行器是否已经关闭（`shutdown()` 的清理真的跑完之后置位）：此后 `spawn_local` /
    /// `run_on_reactor` 与内核提交的任务都被拒绝（内核收到 `Err` 会把那一轮收敛成 `Failed`）。
    ///
    /// 总超时到点、清理还没跑完时**不置位**（§8.4：纤维停在 `Unloading`，宿主可以继续调
    /// `dispose` / `shutdown` 接着等）。
    closed: Rc<Cell<bool>>,
    /// **内核注入的执行器的强引用**：内核只持 `Weak<dyn LocalSpawner>`（D-M1-15），
    /// 这里这份必须活到 Runtime 结束，否则内核会退回「等待点驱动」。带下划线是因为它只保活。
    _spawner: Rc<dyn LocalSpawner>,
}

impl Drop for Core {
    /// 把自己从线程本地的登记表里摘掉。
    ///
    /// `Core` 的最后一份 `Rc` 一定在它自己的内核线程上释放：`Core` 是 `!Send`，只有内核线程
    /// 能建 `Runtime`、从句柄取到 `Rc<Core>`、或者驱动 `shutdown` 那一轮；`RuntimeHandle` 只是
    /// `(编号, 线程 id)` 的纯数据。所以登记表就在本线程的 thread-local 里，直接摘掉自己——
    /// 不必等下一个 Runtime 的 `build()` 顺手清（没有下一个就永远留着）。
    ///
    /// 用 `try_with`：线程收尾时 thread-local 可能已经被拆掉，那时没什么要清的。
    fn drop(&mut self) {
        let id = self.id;
        let _ = REGISTRY.try_with(|registry| {
            registry.borrow_mut().remove(&id);
        });
    }
}

/// 把内核提交的 `!Send` 任务投到 `LocalSet` 上的 `LocalSpawner` 实现。
struct TokioSpawner {
    local: Rc<LocalSet>,
    closed: Rc<Cell<bool>>,
}

impl LocalSpawner for TokioSpawner {
    fn spawn_local(&self, task: LocalBoxFuture<'static, ()>) -> Result<(), CordisError> {
        submit_checked(&self.local, &self.closed, task)
    }
}

/// 「执行器还收不收任务」+「把任务交给 `LocalSet`」——**唯一一条规则**。
///
/// 两处都用它：内核经注入点提交（`TokioSpawner::spawn_local`）与宿主走 API-10 提交
/// （`RuntimeHandle::spawn_local` / `run_on_reactor`，见 `Core::submit`）。抽在一处是免得将来
/// 改「什么时候拒绝 / 拒绝时回什么码」时只改到一边。
///
/// `LocalSet::spawn_local` 在任务集没被驱动时也能用：任务先排在任务集里，下次被 `block_on`
/// 驱动时开始跑（返回的 JoinHandle 丢掉不会取消任务）。
fn submit_checked(
    local: &Rc<LocalSet>,
    closed: &Rc<Cell<bool>>,
    task: LocalBoxFuture<'static, ()>,
) -> Result<(), CordisError> {
    if closed.get() {
        return Err(CordisError::new(
            ErrorCode::Internal,
            "the runtime is shut down: it no longer accepts local tasks",
        ));
    }
    drop(local.spawn_local(task));
    Ok(())
}

/// 一个单线程 Runtime（API-9）：tokio `current_thread` + `LocalSet`，内核跑在 `Context` 上。
///
/// 建法只有一条路（`Runtime::builder(config).build()`）；建好之后拿 `root_context()` 装宿主插件
/// 与日志 sink，拿 `handle()` 把 `!Send` 的工作投到逻辑环上、驱动它、并优雅关闭。
///
/// 造 `Runtime` 的线程就是**内核线程**：`root_context()` 与它上面的所有 `!Send` 操作都必须在
/// 这个线程上做（`Context` 是 `!Send`，编译器已经挡了一道；`RuntimeHandle` 是 `Send` 的，
/// 错线程由 `lifecycle.wrong_thread` 挡）。
///
/// ```rust
/// use cordis_runtime::{Runtime, RuntimeConfig};
///
/// let runtime = Runtime::builder(RuntimeConfig::default()).build().expect("建 Runtime");
/// let handle = runtime.handle();
/// let root = runtime.root_context();
///
/// // 宿主把 !Send 的工作投到环上，再驱动它
/// handle.spawn_local(async { /* ... */ }).expect("投任务");
/// handle.block_on(async { 1 + 1 }).expect("驱动");
///
/// // 关的时候逆序卸载根 fiber 的 effect，并等清理完成
/// handle.block_on(handle.shutdown()).expect("驱动关闭");
/// drop(root);
/// ```
pub struct Runtime {
    core: Rc<Core>,
}

impl std::fmt::Debug for Runtime {
    /// 只打编号、内核线程与是否已关闭：内核状态树不在这里展开。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runtime")
            .field("id", &self.core.id)
            .field("thread", &self.core.thread)
            .field("log_level", &self.core.config.log_level)
            .field("closed", &self.core.closed.get())
            .finish()
    }
}

impl Runtime {
    /// 造一个 `RuntimeBuilder`（API-9）。
    ///
    /// 配置在 `build()` 时落地；`RuntimeConfig` 是纯数据（`Copy`），宿主可以先配好再交进来。
    pub fn builder(config: RuntimeConfig) -> RuntimeBuilder {
        RuntimeBuilder { config }
    }

    /// 这个 Runtime 的句柄（API-9、API-10）：`spawn_local` / `run_on_reactor` / `block_on` /
    /// `shutdown`。
    ///
    /// 句柄是 `Send + Clone` 的纯数据；真正能干活的线程仍然只有内核线程（错线程回
    /// `lifecycle.wrong_thread`）。
    pub fn handle(&self) -> RuntimeHandle {
        RuntimeHandle {
            id: self.core.id,
            thread: self.core.thread,
        }
    }

    /// 根上下文（API-9；D-M1-02）：宿主拿它用 API-1 / API-3 装插件。
    ///
    /// 根上下文**已经带着执行器**（`Context::root_with_spawner` 的注入点，D-M1-15）：fiber 的
    /// 转移由这个 Runtime 的 `LocalSet` 驱动，不用宿主手动 poll。§9.3 的启动顺序里「1) 建 root
    /// context → 2) 建 Runtime」在这里合成一步——注入点要求建上下文的时候就拿到执行器。
    pub fn root_context(&self) -> Context {
        self.core.root.clone()
    }

    /// 当前配置（诊断用；`RuntimeConfig` 是 `Copy`）。
    pub fn config(&self) -> RuntimeConfig {
        self.core.config
    }

    /// 装 Logger sink（§9.3 的第 3 步）：门面 → `log_level` 阈值 → `sink`。
    ///
    /// 阈值来自 `RuntimeConfig.log_level`（见 `crate::threshold_sink`）；低于阈值的记录不会
    /// 到达 `sink`。再次调用会换掉前一个 sink（M1 只有一个 sink，D-M1-08）。
    ///
    /// 宿主绕过这里直接 `Context::install_log_sink` 也能写进 sink，只是那样没有阈值过滤。
    ///
    /// 日志服务那份全局阈值（exporter 扇出与环 buffer 的门）只在 `RuntimeBuilder::build` 里落到
    /// `LoggerService::set_level` 一次；这里不再重置它，所以宿主调过
    /// `root.logger_service().set_level(..)` 的覆盖不会被装 sink 悄悄改回去（两处阈值各自独立：
    /// sink 那一路由 `threshold_sink` 按 `RuntimeConfig.log_level` 判）。
    pub fn install_log_sink(&self, sink: Rc<dyn LogSink>) {
        self.core
            .root
            .install_log_sink(threshold_sink(self.core.config.log_level, sink));
    }

    /// 关掉这个 Runtime（API-9）：等价于 `self.handle().shutdown()`。
    ///
    /// 卸载顺序、清理等待与超时口径见 `RuntimeHandle::shutdown`。
    pub fn shutdown(&self) -> impl Future<Output = ()> + 'static {
        self.handle().shutdown()
    }

    /// 带总超时的关闭：等价于 `self.handle().shutdown_timeout(timeout)`。
    ///
    /// 口径（含「在哪驱动」的三种情形、以及超时放弃时不关执行器）见
    /// `RuntimeHandle::shutdown_timeout`。
    pub fn shutdown_timeout(&self, timeout: Duration) -> impl Future<Output = ()> + 'static {
        self.handle().shutdown_timeout(timeout)
    }
}

/// `Runtime` 的造法（API-9）：`Runtime::builder(config).build()`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuntimeBuilder {
    config: RuntimeConfig,
}

impl RuntimeBuilder {
    /// 换配置（等价于 `Runtime::builder(config)`，给链式写法留的口子）。
    #[must_use]
    pub fn config(mut self, config: RuntimeConfig) -> Self {
        self.config = config;
        self
    }

    /// 建出 Runtime（API-9）。
    ///
    /// 记录当前线程为内核线程，建一个 tokio `current_thread` 运行时（只开时间轮：不装 I/O 驱动，
    /// 设计 §9.1 的依赖里没有 io）与一个 `LocalSet`，再用 `Context::root_with_spawner` 把执行器
    /// 注入内核。
    ///
    /// # Errors
    ///
    /// - `internal`：tokio 运行时没建起来（操作系统层面的失败，宿主无处可修，只能记录这一条）。
    pub fn build(self) -> Result<Runtime, CordisError> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .map_err(|error| {
                CordisError::new(
                    ErrorCode::Internal,
                    format!("failed to build the tokio current_thread runtime: {error}"),
                )
            })?;
        let local = Rc::new(LocalSet::new());
        let closed = Rc::new(Cell::new(false));
        let spawner: Rc<dyn LocalSpawner> = Rc::new(TokioSpawner {
            local: local.clone(),
            closed: closed.clone(),
        });
        // 内核只持 `Weak`（D-M1-15）：强引用下面放进 `Core::_spawner`，活到 Runtime 结束。
        let root = Context::root_with_spawner(spawner.clone());
        // 全局阈值落到日志服务上（API-25 / K13-B3）——**唯一一处**：exporter 扇出与环 buffer 的门
        // 取 `RuntimeConfig.log_level`（宿主之后调 `set_level` 可覆盖它，装 sink 不会改回来）；
        // 宿主 sink 那一路仍由 `threshold_sink` 判同一条阈值。
        root.logger_service().set_level(self.config.log_level);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let core = Rc::new(Core {
            id,
            thread: thread::current().id(),
            config: self.config,
            root,
            local,
            rt,
            closed,
            _spawner: spawner,
        });
        // 登记一条：条目由 `Core::drop` 自摘（见那里的说明），这里只管放进去。
        REGISTRY.with(|registry| {
            registry.borrow_mut().insert(id, Rc::downgrade(&core));
        });
        Ok(Runtime { core })
    }
}

/// Runtime 的句柄（API-9、API-10）：只带 `(编号, 内核线程 id)` 两个纯数据，所以 `Send + Sync`。
///
/// 内核状态（`Context` / `LocalSet` / tokio 运行时）全在内核线程上，按编号在本线程的登记表里
/// 找。因此：
///
/// - 在**内核线程**上：`spawn_local` / `run_on_reactor` 把活投到逻辑环上，`block_on` 驱动环，
///   `shutdown`（当作未来去 poll）逆序卸载；
/// - 在**别的线程**上：`spawn_local` / `run_on_reactor` / `block_on` 回
///   `lifecycle.wrong_thread`（不 panic，见 §5.3）；跨线程搬活请宿主自己搭消息通道；
/// - `Runtime` 已经被丢掉之后：回 `internal`（句柄不再指向任何执行器）。
///
/// **`shutdown()` 在别的线程上 poll 不会报错、也不会关任何东西**：句柄是 `Send + Copy` 的，
/// 别的线程照样能把它造出来（`!Send` 只挡「把这个未来搬过线程」，不挡「在别的线程上把它造出来」），
/// 而这个入口的输出是 `()`——契约 §7.1 的签名是 `-> impl Future<Output = ()>`，没有可回的错误码。
/// 它在这种情况下的可观察行为是：**第一次 poll 就完成、一条 effect 都不清、内核完全没动、也不打日志**。
/// 要真的关闭，只能在**建 `Runtime` 的那个线程**上驱动：`handle.block_on(handle.shutdown())`
/// （详见 `RuntimeHandle::shutdown` 的说明）。跨线程触发关闭请宿主自己搭消息通道，把调用搬回内核线程。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuntimeHandle {
    id: u64,
    thread: ThreadId,
}

impl RuntimeHandle {
    /// 取本句柄对应的 Runtime 状态；错线程 / Runtime 已经没了在这里收口。
    fn core(&self, entry: &str) -> Result<Rc<Core>, CordisError> {
        if thread::current().id() != self.thread {
            return Err(wrong_thread(entry));
        }
        REGISTRY
            .with(|registry| registry.borrow().get(&self.id).and_then(Weak::upgrade))
            .ok_or_else(|| {
                CordisError::new(
                    ErrorCode::Internal,
                    format!("{entry}: the runtime is gone (its Runtime was dropped)"),
                )
            })
    }

    /// 把一段 `!Send` 的未来投到逻辑环上（API-10）。
    ///
    /// **投出去 ≠ 立刻跑**：任务排在 `LocalSet` 里，下一次 `block_on` 驱动环时才开始被 poll（唤醒
    /// 由执行器管，等待原语不需要宿主再轮询）。执行器已经关掉（`shutdown()` 之后）就回
    /// `internal`，任务被丢掉。
    ///
    /// # Errors
    ///
    /// - `lifecycle.wrong_thread`：不在内核线程上调用。
    /// - `internal`：Runtime 已经被丢掉，或已经关闭。
    pub fn spawn_local<F>(&self, fut: F) -> Result<(), CordisError>
    where
        F: Future<Output = ()> + 'static,
    {
        self.core("spawn_local")?.submit(Box::pin(fut))
    }

    /// 把一个同步闭包投到逻辑环上（API-10）。
    ///
    /// 与 `spawn_local` 同一条队列、同样的「投出去不等于立刻跑」：闭包在下一次环被驱动时、在
    /// 内核线程上跑。
    ///
    /// # Errors
    ///
    /// - `lifecycle.wrong_thread`：不在内核线程上调用。
    /// - `internal`：Runtime 已经被丢掉，或已经关闭。
    pub fn run_on_reactor<F>(&self, f: F) -> Result<(), CordisError>
    where
        F: FnOnce() + 'static,
    {
        self.core("run_on_reactor")?
            .submit(Box::pin(async move { f() }))
    }

    /// 在**当前线程**把一段 `!Send` 的未来跑到完成（API-10）。
    ///
    /// 它同时驱动逻辑环：投在环上的任务（含内核的 fiber 转移）在这段时间里被推进，所以
    /// `handle.block_on(fiber.await_settled())` 这种用法直接可用。
    ///
    /// 环只在被包的未来**还没就绪**时才被 tick（tokio `LocalSet::run_until` 的口径）：要让投在环上
    /// 的活跑一轮，就包一个让出一次的未来（[`yield_now`]）。
    ///
    /// # Errors
    ///
    /// - `lifecycle.wrong_thread`：不在内核线程上调用。
    /// - `internal`：Runtime 已经被丢掉；或者当前线程已经在某个 tokio 运行时上下文里——包括在
    ///   这个 Runtime 自己的 `block_on` 包的任务 / `run_on_reactor` 闭包里、在**另一个** Runtime
    ///   的 `block_on` 里、以及宿主自己的 tokio 运行时里（tokio 的 `block_on` 在异步上下文里会
    ///   panic，这里一律回错误；要驱动请用 `spawn_local`）。
    pub fn block_on<F>(&self, fut: F) -> Result<F::Output, CordisError>
    where
        F: Future,
    {
        self.core("block_on")?.block_on(fut)
    }

    /// 优雅关闭（API-9；§9.3 的关闭顺序）：卸载根 fiber 的 effect（逆序）→ 等清理全部完成 →
    /// 释放执行器。
    ///
    /// - 卸载走根 fiber 的 `dispose()`（K4：根 fiber 的 `dispose()` 等于 `restart()`）：最后注册
    ///   的插件最先被卸载，最先注册的最后被卸载；每个子插件的清理又是它自己 fiber 的逆序；
    /// - 返回时清理已经完成：根 fiber 的 effect 空、子 fiber 是 `Disposed`（§10.2 的卸载收敛
    ///   判据）；
    /// - 之后执行器不再收任务（`spawn_local` / `run_on_reactor` 与内核的提交都回 `Err`）。
    ///
    /// **在哪驱动**（三种情形，可观察差别都在下面）：
    ///
    /// 1. **推荐**：`handle.block_on(handle.shutdown())`（内核线程）。外层的 `block_on` 就在驱动
    ///    这个 Runtime 的 `LocalSet`，清理按内核的转移一路推进，返回时全部清完；
    /// 2. 内核线程上**别处**同步 poll（宿主在自己的执行器里 poll 它，或手动 poll）：这个未来会用
    ///    `LocalSet::block_on` **自己把环推到清理完成**再返回，总超时也在那一轮里生效；
    /// 3. 在**别的线程**上创建 / poll 它：**什么都不做就完成**——一条 effect 都不清、内核没动、也不
    ///    报错。`RuntimeHandle` 是 `Send + Copy`，别的线程确实能把它造出来；契约 §7.1 的签名
    ///    `-> impl Future<Output = ()>` 没有错误通道，所以这里只能靠文档说清。要关闭就得在建
    ///    `Runtime` 的那个线程上驱动；跨线程触发关闭请宿主自己搭消息通道把调用搬回内核线程。
    ///
    /// 还有一种误用**没有**兜底：在与本 Runtime 无关的 tokio 运行时上下文里 poll 它（例如在另一个
    /// Runtime 的 `block_on` 里 await `ha.shutdown()`）。那种上下文里既不能就地 `block_on`（tokio
    /// 会 panic），也没人驱动这个 `LocalSet`，清理不会推进。请按第 1 条用。
    ///
    /// 需要总超时用 `RuntimeHandle::shutdown_timeout`。
    pub fn shutdown(&self) -> impl Future<Output = ()> + 'static {
        Shutdown::new(self.id, self.thread, None)
    }

    /// 带总超时的关闭：最多等 `timeout`，到点还没清完就放弃等待。
    ///
    /// 口径与 `RuntimeHandle::shutdown` 相同（含「在哪驱动」的三种情形），只多一个总时限。
    ///
    /// **超时真的触发了**（时间到、清理还没跑完）：这个未来正常完成，但**不关执行器**——
    /// `spawn_local` / `run_on_reactor` 仍可用，根 fiber 停在 `Unloading`，剩下的清理**可以用同一个
    /// 句柄再调 `shutdown()` / `shutdown_timeout()` 接着等**（§8.4 的异常路径表：停在 `Unloading`，
    /// 宿主可继续调 dispose 等待）。只有「清理全部跑完」那一路才会置关闭位、释放执行器。
    ///
    /// 计时靠 tokio 的时间轮：上面第 1、2 两种驱动情形里都有（第 2 种也在 `LocalSet::block_on`
    /// 那一轮里），所以总超时真的会生效；第 3 种（别的线程）本来就是空操作。
    pub fn shutdown_timeout(&self, timeout: Duration) -> impl Future<Output = ()> + 'static {
        Shutdown::new(self.id, self.thread, Some(timeout))
    }
}

/// `shutdown()` / `shutdown_timeout()` 的未来：**手写**的（不是 async 块），因为要按「谁来驱动环」
/// 分三条路走（见 `RuntimeHandle::shutdown`）。
///
/// - 当前线程有 tokio 运行时上下文：只 poll 清理（外层的 `block_on` 在驱动这个 `LocalSet`；宿主
///   要是把它放进了别的运行时上下文，那就没人驱动这个 `LocalSet`，清理不会推进）；
/// - 内核线程上、当前没有运行时上下文：用 `LocalSet::block_on` 自己把环连同清理推到完成；
/// - 别的线程：什么都不做就完成。
struct Shutdown {
    id: u64,
    thread: ThreadId,
    timeout: Option<Duration>,
    /// 第一次 poll 时备好的一次性关闭轮。
    round: Option<ShutdownRound>,
    done: bool,
}

/// 一次关闭轮：持 `Rc<Core>` 与根 fiber 的清理未来（所以 `Shutdown` 是 `!Send`）。
struct ShutdownRound {
    core: Rc<Core>,
    cleanup: Pin<Box<dyn Future<Output = ()> + 'static>>,
    /// 清理是不是真的跑完了（总超时放弃时为 `false`）。
    completed: Rc<Cell<bool>>,
}

impl Shutdown {
    fn new(id: u64, thread: ThreadId, timeout: Option<Duration>) -> Self {
        Self {
            id,
            thread,
            timeout,
            round: None,
            done: false,
        }
    }

    /// 把这一轮备好：根 fiber 的 `dispose()` + 可选的总时限。Runtime 已经没了就回 `false`。
    fn start(&mut self) -> bool {
        let Some(core) =
            REGISTRY.with(|registry| registry.borrow().get(&self.id).and_then(Weak::upgrade))
        else {
            // Runtime 已经被丢掉：没有东西要关。
            return false;
        };
        // 卸载：根 fiber 的 dispose（== restart）会逆序清掉它自己的 effect（子插件 → 子插件的
        // effect），这个未来在它们全部清完之后才就绪。
        let dispose = core.root.fiber().dispose();
        let completed = Rc::new(Cell::new(false));
        let completed_in = completed.clone();
        let timeout = self.timeout;
        let cleanup: Pin<Box<dyn Future<Output = ()> + 'static>> = Box::pin(async move {
            match timeout {
                None => {
                    dispose.await;
                    completed_in.set(true);
                }
                Some(limit) => {
                    // 时间轮要有运行时上下文：两条会真的 await 清理的路（外层 `block_on` 驱动、
                    // 或下面自己用 `LocalSet::block_on` 驱动）里都有。
                    if tokio::time::timeout(limit, dispose).await.is_ok() {
                        completed_in.set(true);
                    }
                }
            }
        });
        self.round = Some(ShutdownRound {
            core,
            cleanup,
            completed,
        });
        true
    }
}

impl Future for Shutdown {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<()> {
        // `Shutdown` 的字段全是 `Unpin`（`Rc` / `Pin<Box<..>>` / `ThreadId` / `bool`），所以这里
        // 用安全的 `get_mut`，不需要 unsafe 的 pin 投影（crate 根 `forbid(unsafe_code)`）。
        let this = self.get_mut();
        if this.done {
            return Poll::Ready(());
        }
        // 别的线程：`!Send` 挡住的是把这个未来搬过去，挡不住「在别的线程上把它造出来」（句柄是
        // `Send + Copy`）。这里没有错误通道，也不该动 `!Send` 的内核：什么都不做就完成。
        if thread::current().id() != this.thread {
            this.done = true;
            return Poll::Ready(());
        }
        if this.round.is_none() && !this.start() {
            this.done = true;
            return Poll::Ready(());
        }
        let round = this.round.as_mut().expect("上一段刚备好这一轮");
        if tokio::runtime::Handle::try_current().is_ok() {
            // 有 tokio 运行时上下文：不能就地 `block_on`（tokio 会 panic），只能 poll 清理。
            // `handle.block_on(handle.shutdown())` 时外层的驱动会把内核的转移任务跑起来；别处
            // 的上下文（宿主自己的运行时 / 另一个 Runtime 的 `block_on`）没人驱动这个 `LocalSet`。
            if round.cleanup.as_mut().poll(cx).is_pending() {
                return Poll::Pending;
            }
        } else {
            // 内核线程上、当前没有任何运行时在驱动环：自己把环连同清理推到完成（总超时在这一轮
            // 里生效）再返回。
            let ShutdownRound { core, cleanup, .. } = round;
            core.drive_local(cleanup);
        }
        // 清理真的跑完了才释放执行器：总超时放弃的那一路 `completed` 是 `false`，执行器照常收
        // 任务，宿主可以再调 `shutdown()` / `shutdown_timeout()` 接着等（§8.4）。
        if round.completed.get() {
            round.core.closed.set(true);
        }
        this.done = true;
        Poll::Ready(())
    }
}

/// API-10 三个入口的错线程错误（§5.3：回 `lifecycle.wrong_thread`，不 panic）。
fn wrong_thread(entry: &str) -> CordisError {
    CordisError::new(
        ErrorCode::LifecycleWrongThread,
        format!("{entry} must be called on the runtime's kernel thread (the thread that built it)"),
    )
}

impl Core {
    /// 把一个任务交给 `LocalSet`：规则与内核经注入点提交的那条路是同一条（`submit_checked`）。
    fn submit(&self, task: LocalBoxFuture<'static, ()>) -> Result<(), CordisError> {
        submit_checked(&self.local, &self.closed, task)
    }

    /// 在内核线程上把一段未来跑到完成，同时驱动逻辑环。
    fn block_on<F: Future>(&self, fut: F) -> Result<F::Output, CordisError> {
        // 嵌套 `block_on`：tokio 的 `block_on` 在异步上下文里会 panic。判据用 tokio 自己的上下文
        // 判定（`Handle::try_current`）而不是本 Runtime 自己的计数器：后者的守卫只管本 Runtime，
        // 在同一线程上「在 A 的 block_on 里调 B 的 block_on」照样会 panic（§5.3 的「不 panic」与
        // S-EXEC-03 的「两个 Runtime 互不干扰」都要求挡住）；它同时也挡住「宿主在自己的 tokio
        // 运行时里调 block_on」。
        if tokio::runtime::Handle::try_current().is_ok() {
            return Err(CordisError::new(
                ErrorCode::Internal,
                "block_on was called from inside a tokio runtime context (this runtime, another runtime, or the host's own): nested block_on would panic in tokio, submit the work with spawn_local instead",
            ));
        }
        Ok(self.drive_local(fut))
    }

    /// 在**内核线程**上把一段未来跑到完成，同时驱动本地任务集 —— **唯一**一处驱动 `LocalSet` 的地方。
    ///
    /// 两件事合在一起做，所以调用方漏不掉：把 `DrivingGuard` 包上（让两个默认驱动看得见「正在被驱动的
    /// 执行器」，见 `DRIVING`）再 `LocalSet::block_on`。目前两个调用点是 [`Core::block_on`] 与
    /// `Shutdown::poll` 的「内核线程上自己把环连同清理推到完成」那一轮；将来再加驱动路径也走这里，
    /// 别直接调 `LocalSet::block_on`（那样驱动会拿不到执行器、静默退化，编译期看不出来）。
    fn drive_local<F: Future>(&self, fut: F) -> F::Output {
        let _driving = DrivingGuard::enter(&self.local);
        self.local.block_on(&self.rt, fut)
    }
}

/// 让出一次逻辑环（`handle.block_on(yield_now())` 就是「驱动一轮」）。
///
/// 为什么需要它：`block_on` 只有在被包的未来**还没就绪**时才顺带驱动本地任务（tokio
/// `LocalSet::run_until` 先 poll 被包的未来，它立刻 Ready 就直接返回）。所以想让投在环上的活
/// （`spawn_local` / `run_on_reactor` 提交的）跑一轮，被包的未来要让出一次。
///
/// 宿主没有 tokio 依赖时用它代替 tokio 的 `yield_now`：
///
/// ```
/// use std::cell::Cell;
/// use std::rc::Rc;
///
/// use cordis_runtime::{yield_now, Runtime, RuntimeConfig};
///
/// let runtime = Runtime::builder(RuntimeConfig::default()).build().expect("建 Runtime");
/// let handle = runtime.handle();
/// let ran = Rc::new(Cell::new(false));
/// let ran_in = ran.clone();
/// handle.run_on_reactor(move || ran_in.set(true)).expect("投闭包");
/// handle.block_on(yield_now()).expect("驱动一轮");
/// assert!(ran.get());
/// ```
///
/// （它必须在某个 `RuntimeHandle::block_on` 里被 poll：单独放在宿主自己的执行器里 poll 只会空转
/// 一次，那个执行器并不驱动这个 `LocalSet`。）
pub fn yield_now() -> impl Future<Output = ()> + 'static {
    let mut yielded = false;
    std::future::poll_fn(move |cx: &mut TaskContext<'_>| {
        if yielded {
            Poll::Ready(())
        } else {
            yielded = true;
            // 说自己还要被 poll 一次：这一轮 `run_until` 就会 tick 本地队列。
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    })
}
