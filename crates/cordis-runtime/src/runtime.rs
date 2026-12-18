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
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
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

/// Runtime 的进程内编号（诊断与登记键；进程内单调递增）。
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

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
    /// 执行器是否已经关闭（`shutdown()` 之后置位）：此后 `spawn_local` / `run_on_reactor` 与
    /// 内核提交的任务都被拒绝（内核收到 `Err` 会把那一轮收敛成 `Failed`）。
    closed: Rc<Cell<bool>>,
    /// **内核注入的执行器的强引用**：内核只持 `Weak<dyn LocalSpawner>`（D-M1-15），
    /// 这里这份必须活到 Runtime 结束，否则内核会退回「等待点驱动」。带下划线是因为它只保活。
    _spawner: Rc<dyn LocalSpawner>,
    /// `block_on` 的嵌套深度。tokio 的 `block_on` 在异步上下文里会 panic，这里改成回错误。
    in_rt: Cell<usize>,
}

/// 把内核提交的 `!Send` 任务投到 `LocalSet` 上的 `LocalSpawner` 实现。
struct TokioSpawner {
    local: Rc<LocalSet>,
    closed: Rc<Cell<bool>>,
}

impl LocalSpawner for TokioSpawner {
    fn spawn_local(&self, task: LocalBoxFuture<'static, ()>) -> Result<(), CordisError> {
        if self.closed.get() {
            return Err(CordisError::new(
                ErrorCode::Internal,
                "the runtime is shut down: it no longer accepts local tasks",
            ));
        }
        // `LocalSet::spawn_local` 在任务集没被驱动时也能用：任务先排在任务集里，下次被
        // `block_on` 驱动时开始跑（返回的 JoinHandle 丢掉不会取消任务）。
        drop(self.local.spawn_local(task));
        Ok(())
    }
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
/// handle.block_on(handle.shutdown());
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
            in_rt: Cell::new(0),
        });
        REGISTRY.with(|registry| {
            let mut registry = registry.borrow_mut();
            // 顺手清掉已经没人持有的登记（Weak 升级不到 = 那个 Runtime 已经 drop）。
            registry.retain(|_, weak| weak.strong_count() > 0);
            registry.insert(id, Rc::downgrade(&core));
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
/// `shutdown()` 返回的未来是 `!Send`（它持着内核的 `!Send` 状态）：要在内核线程上被驱动，
/// 也就是 `handle.block_on(handle.shutdown())`。跨线程搬活 / 跨线程触发关闭都请宿主自己搭消息
/// 通道（§5.3）。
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
    /// # Errors
    ///
    /// - `lifecycle.wrong_thread`：不在内核线程上调用。
    /// - `internal`：Runtime 已经被丢掉；或者在一个已经跑在环上的任务 / `run_on_reactor` 闭包里
    ///   再调 `block_on`（嵌套 `block_on` 在 tokio 里是 panic，这里回错误；要驱动请用
    ///   `spawn_local`）。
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
    /// 这个未来带 `!Send`（持着内核状态），要在内核线程上被驱动：`handle.block_on(handle.shutdown())`。
    /// 需要总超时用 `RuntimeHandle::shutdown_timeout`。
    pub fn shutdown(&self) -> impl Future<Output = ()> + 'static {
        let id = self.id;
        let thread = self.thread;
        async move { shutdown(id, thread, None).await }
    }

    /// 带总超时的关闭：最多等 `timeout`，到点还没清完就放弃等待并照常释放执行器。
    ///
    /// 口径与 `RuntimeHandle::shutdown` 相同，只多一个总时限：没有清理要跑的路径与它完全一致；
    /// 清理卡住（例如某个清理在等一个永不开的闸）时，超时之后剩下的清理被丢下——宿主给总超时
    /// 就是在「不无限期挂住」与「清理一定跑完」之间选前者（§9.3 的「宿主可以给总超时」）。
    ///
    /// 计时靠 tokio 的时间轮：请在 `handle.block_on(..)` 里驱动它（那时运行时就绪）。宿主在自己的
    /// 执行器里 poll 这个未来时没有时间轮可用，退回「不带超时」的等待（不 panic）。
    pub fn shutdown_timeout(&self, timeout: Duration) -> impl Future<Output = ()> + 'static {
        let id = self.id;
        let thread = self.thread;
        async move { shutdown(id, thread, Some(timeout)).await }
    }
}

/// `shutdown` / `shutdown_timeout` 的实现：两个入口只差一个总时限。
async fn shutdown(id: u64, thread: ThreadId, timeout: Option<Duration>) {
    // 防御性检查：这个未来带 `!Send`，安全 Rust 里到不了别的线程。真被搬到别的线程 poll 时也
    // 不去动 `!Send` 的内核（这里没有可回的错误通道），什么都不做就完成。
    if self::thread::current().id() != thread {
        return;
    }
    let Some(core) = REGISTRY.with(|registry| registry.borrow().get(&id).and_then(Weak::upgrade))
    else {
        return;
    };
    // 卸载：根 fiber 的 dispose（== restart）会逆序清掉它自己的 effect（子插件 → 子插件的
    // effect），这个未来在它们全部清完之后才就绪。
    let dispose = core.root.fiber().dispose();
    match timeout {
        None => dispose.await,
        Some(limit) => {
            // 时间轮需要运行时上下文：在 `block_on` 里驱动时有（`LocalSet::block_on` 内部就是
            // `Runtime::block_on`），宿主在自己的执行器里 poll 时没有——那时退回不带超时的等待。
            if tokio::runtime::Handle::try_current().is_ok() {
                let _ = tokio::time::timeout(limit, dispose).await;
            } else {
                dispose.await;
            }
        }
    }
    // 释放执行器：之后的任务一律被拒（内核拿到 `Err` 会把那一轮收敛成 `Failed`）。
    core.closed.set(true);
}

/// API-10 三个入口的错线程错误（§5.3：回 `lifecycle.wrong_thread`，不 panic）。
fn wrong_thread(entry: &str) -> CordisError {
    CordisError::new(
        ErrorCode::LifecycleWrongThread,
        format!("{entry} must be called on the runtime's kernel thread (the thread that built it)"),
    )
}

impl Core {
    /// 把一个任务交给 `LocalSet`（`RuntimeHandle` 与内核的执行器注入点共用同一条队列语义）。
    fn submit(&self, task: LocalBoxFuture<'static, ()>) -> Result<(), CordisError> {
        if self.closed.get() {
            return Err(CordisError::new(
                ErrorCode::Internal,
                "the runtime is shut down: it no longer accepts local tasks",
            ));
        }
        drop(self.local.spawn_local(task));
        Ok(())
    }

    /// 在内核线程上把一段未来跑到完成，同时驱动逻辑环。
    fn block_on<F: Future>(&self, fut: F) -> Result<F::Output, CordisError> {
        // 嵌套 `block_on`：tokio 的 `Runtime::block_on` 在异步上下文里会 panic，这里回错误
        // （`in_rt` 只在 `block_on` 期间非零，也就是「这个线程正在驱动这个 Runtime」）。
        if self.in_rt.get() > 0 {
            return Err(CordisError::new(
                ErrorCode::Internal,
                "block_on was called from inside the runtime: nested block_on would panic in tokio, submit the work with spawn_local instead",
            ));
        }
        /// 出了 `block_on`（含 panic 展开）就把深度清回去。
        struct Depth<'a>(&'a Cell<usize>);
        impl Drop for Depth<'_> {
            fn drop(&mut self) {
                self.0.set(self.0.get().saturating_sub(1));
            }
        }
        self.in_rt.set(self.in_rt.get() + 1);
        let _depth = Depth(&self.in_rt);
        Ok(self.local.block_on(&self.rt, fut))
    }
}
