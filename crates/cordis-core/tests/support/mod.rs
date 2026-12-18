//! 测试侧的最小单线程驱动：实现 core 的 `LocalSpawner`（m1-tasks §3：卡 1–3 用实现
//! `LocalSpawner` 的最小驱动来跑，不依赖 `cordis-runtime`）。
//!
//! core 不带执行器、也没有公共的 drive 入口（M3）：这里做两件事——
//! 1. `TestDriver` 收内核提交的任务，把队列 poll 到停滞（任务用不注册唤醒的 waker，
//!    跨任务推进靠整轮复 poll，符合单线程确定性语义）；
//! 2. 等待方（`await_settled` / `dispose` …）挂在 core 的 `Signal` 上，信号触发时唤醒
//!    登记过的 waker——`block_on` 每轮都复 poll，`waits_are_woken_by_the_executor` 另外
//!    单独验「只有被 wake 才复 poll」也能收敛。

// 理由（R13）：驱动是给 7 个测试文件共用的，每个文件只用到其中一部分辅助（`flag_waker` /
// `Gate` / `PendingOnce` / `RecordingSink` …），按使用情况拆文件反而更难维护。
#![allow(dead_code)]

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll, Wake, Waker};

use cordis_core::{
    Context, CordisError, Inject, LocalBoxFuture, LocalSpawner, LogLevel, LogRecord, LogSink,
    Plugin,
};
use serde_json::Value;

struct FlagWake {
    woken: Arc<AtomicBool>,
}

impl Wake for FlagWake {
    fn wake(self: Arc<Self>) {
        self.woken.store(true, Ordering::SeqCst);
    }
}

/// 记录「被 wake 过」的 waker（`block_on` 用它轮询等待方）。
pub fn flag_waker() -> (Waker, Arc<AtomicBool>) {
    let woken = Arc::new(AtomicBool::new(false));
    let waker = Waker::from(Arc::new(FlagWake {
        woken: woken.clone(),
    }));
    (waker, woken)
}

/// poll 一次（不阻塞）。
pub fn poll_once<F: Future + ?Sized>(fut: &mut Pin<Box<F>>, waker: &Waker) -> Poll<F::Output> {
    let mut cx = TaskContext::from_waker(waker);
    fut.as_mut().poll(&mut cx)
}

/// **只在被 waker 唤醒时才复 poll** 的驱动（评审 X1/X2 要的回归网）。
///
/// 与 `block_on` / `spin_until` 不同：那些是**无条件复 poll**，会把
/// 「该 wake 时没 wake / 该认领时不认领」的缺陷掩盖过去（一轮跑完时忘记认领新一轮，
/// 用无条件复 poll 的重试照样能过）。这里是真正的事件驱动：poll 一次；返回 `Pending` 且
/// 这一轮里**没被 wake** 就停手。
///
/// 失败口径与其它驱动一致（`block_on` / `spin_until` / `run_until_stalled` 都是 panic）：
/// 到上限、或没被 wake 就停手时 **panic**；`what` 是调用方给的断言说明，进 panic 消息。
pub fn poll_until_woken<F: Future>(
    fut: &mut Pin<Box<F>>,
    waker: &Waker,
    woken: &Arc<AtomicBool>,
    max_polls: usize,
    what: &str,
) -> F::Output {
    let mut polls = 0;
    loop {
        // 先清标志再 poll：poll 里触发的 wake（包括注册之后立刻 fire 的）都能被看到。
        woken.store(false, Ordering::SeqCst);
        if let Poll::Ready(output) = poll_once(fut, waker) {
            return output;
        }
        polls += 1;
        if polls >= max_polls {
            panic!("{what}: 等待的未来在 {max_polls} 次 poll 内没有完成");
        }
        if !woken.load(Ordering::SeqCst) {
            // 没被 wake：真实执行器不会复 poll，所以这就是「挂住了」。
            panic!("{what}: 等待的未来挂住了（poll {polls} 次之后没有被 wake）");
        }
    }
}

struct DriverInner {
    queue: RefCell<Vec<LocalBoxFuture<'static, ()>>>,
    spawns: Cell<usize>,
}

/// 实现 `LocalSpawner` 的最小单线程驱动。
///
/// 内核只持 `Weak<dyn LocalSpawner>`（否则 `ctx → ContextNode → kernel → spawner → 队列 →
/// 任务 → ctx` 成环），所以驱动自己留着 `spawner: Rc<dyn LocalSpawner>`——它跟驱动同寿命。
#[derive(Clone)]
pub struct TestDriver {
    inner: Rc<DriverInner>,
    spawner: Rc<dyn LocalSpawner>,
}

impl TestDriver {
    /// 造一个驱动。
    pub fn new() -> Self {
        let inner = Rc::new(DriverInner {
            queue: RefCell::new(Vec::new()),
            spawns: Cell::new(0),
        });
        let spawner: Rc<dyn LocalSpawner> = inner.clone();
        Self { inner, spawner }
    }

    /// 用这个驱动的根上下文（`Context::root_with_spawner`）。
    pub fn context(&self) -> Context {
        Context::root_with_spawner(self.spawner.clone())
    }

    /// 内核提交过多少个任务（诊断用）。
    pub fn spawns(&self) -> usize {
        self.inner.spawns.get()
    }

    /// 还有多少任务没跑完。
    pub fn pending_tasks(&self) -> usize {
        self.inner.queue.borrow().len()
    }

    /// 把队列 poll 到停滞：一轮里没有任务完成、没有新任务入队、也没有任务要求被重新 wake 就停。
    ///
    /// 到迭代上限还没停就 panic（与 `block_on` / `spin_until` 一致）：内核若在自旋，
    /// 静默返回会被当成「队列已停滞」，测试会在错误的前提下继续往下跑（评审 R16）。
    pub fn run_until_stalled(&self) {
        let (waker, woken) = flag_waker();
        for _ in 0..100_000 {
            let batch = std::mem::take(&mut *self.inner.queue.borrow_mut());
            if batch.is_empty() {
                return;
            }
            woken.store(false, Ordering::SeqCst);
            let mut pending: Vec<LocalBoxFuture<'static, ()>> = Vec::new();
            let mut progressed = false;
            for mut task in batch {
                match poll_once(&mut task, &waker) {
                    Poll::Ready(()) => progressed = true,
                    Poll::Pending => pending.push(task),
                }
            }
            // 任务在这一轮里 wake 过（例如 `pending_once` 说自己还要复 poll）：也算有进展。
            let woken_any = woken.load(Ordering::SeqCst);
            let newly_spawned = !self.inner.queue.borrow().is_empty();
            let fresh = std::mem::take(&mut *self.inner.queue.borrow_mut());
            pending.extend(fresh);
            *self.inner.queue.borrow_mut() = pending;
            if !progressed && !newly_spawned && !woken_any {
                return;
            }
        }
        panic!("run_until_stalled: 队列在 100000 轮里没有停滞（内核自旋？）");
    }

    /// 驱动队列 + 把等待方 poll 到完成（有迭代上限，卡住时明确失败）。
    pub fn block_on<F: Future>(&self, fut: F) -> F::Output {
        let mut fut = Box::pin(fut);
        let (waker, _) = flag_waker();
        for _ in 0..100_000 {
            if let Poll::Ready(value) = poll_once(&mut fut, &waker) {
                return value;
            }
            self.run_until_stalled();
        }
        panic!("block_on: 未来在 100000 次轮询内没有完成（内核卡住？）");
    }

    /// 包一个可以分步 poll（同时驱动队列）的未来。
    pub fn spin<F: Future>(&self, fut: F) -> Spin<F> {
        Spin {
            fut: Box::pin(fut),
            output: None,
            driver: self.clone(),
        }
    }
}

impl LocalSpawner for DriverInner {
    fn spawn_local(&self, task: LocalBoxFuture<'static, ()>) -> Result<(), CordisError> {
        self.spawns.set(self.spawns.get() + 1);
        self.queue.borrow_mut().push(task);
        Ok(())
    }
}

/// 可以分步 poll 的未来（完成后再 poll 会 panic，这里替它挡住并留住输出）。
pub struct Spin<F: Future> {
    fut: Pin<Box<F>>,
    output: Option<F::Output>,
    driver: TestDriver,
}

impl<F: Future> Spin<F> {
    /// poll 一次等待方，并把驱动队列跑到停滞。
    pub fn step(&mut self) {
        if self.output.is_none() {
            let (waker, _) = flag_waker();
            if let Poll::Ready(value) = poll_once(&mut self.fut, &waker) {
                self.output = Some(value);
            }
        }
        self.driver.run_until_stalled();
    }

    /// 是否已完成。
    pub fn is_done(&self) -> bool {
        self.output.is_some()
    }

    /// 一直 poll 到完成，返回输出。
    pub fn run(mut self) -> F::Output {
        for _ in 0..100_000 {
            if let Some(value) = self.output.take() {
                return value;
            }
            self.step();
        }
        if let Some(value) = self.output.take() {
            return value;
        }
        panic!("Spin::run: 未来在 100000 次轮询内没有完成");
    }
}

/// 边 poll 边等条件成立（用于观察中间态，例如「apply 卡在闸上，状态是 Loading」）。
pub fn spin_until<F: Future>(spin: &mut Spin<F>, mut cond: impl FnMut() -> bool) {
    for _ in 0..100_000 {
        if cond() {
            return;
        }
        if spin.is_done() {
            break;
        }
        spin.step();
    }
    if !cond() {
        panic!("spin_until: 条件在 100000 次轮询内没有成立");
    }
}

/// 第一次 poll 返回 Pending，之后 Ready（造「setup / cleanup 还在跑」的时序）。
pub struct PendingOnce {
    polled: bool,
}

impl Future for PendingOnce {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<()> {
        if self.polled {
            Poll::Ready(())
        } else {
            self.polled = true;
            // 说自己还要被 poll 一次（真实执行器里 Pending 必须配一次 wake，否则会卡住）。
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}

/// 再等一轮才就绪（`pending_once().await`）。
pub fn pending_once() -> PendingOnce {
    PendingOnce { polled: false }
}

/// 由测试开闸的门：闸不开就一直 Pending。
#[derive(Clone)]
pub struct Gate {
    open: Rc<Cell<bool>>,
}

impl Gate {
    /// 构造一个关着的闸。
    pub fn new() -> Self {
        Self {
            open: Rc::new(Cell::new(false)),
        }
    }

    /// 开闸。
    pub fn open(&self) {
        self.open.set(true);
    }

    /// 是否已开。
    pub fn is_open(&self) -> bool {
        self.open.get()
    }

    /// 等闸开。
    pub fn wait(&self) -> GateWait {
        GateWait {
            open: self.open.clone(),
        }
    }
}

/// `Gate::wait` 的等待句柄。
pub struct GateWait {
    open: Rc<Cell<bool>>,
}

impl Future for GateWait {
    type Output = ();

    fn poll(self: Pin<&mut Self>, _cx: &mut TaskContext<'_>) -> Poll<()> {
        if self.open.get() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }
}

/// 记录日志的 sink（S-FAIL / M2 用：失败要能被观察到）。
#[derive(Clone, Default)]
pub struct RecordingSink {
    records: Rc<RefCell<Vec<LogRecord>>>,
}

impl RecordingSink {
    /// 造一个空 sink。
    pub fn new() -> Self {
        Self::default()
    }

    /// 取全部记录。
    pub fn records(&self) -> Vec<LogRecord> {
        self.records.borrow().clone()
    }

    /// 取某个级别的记录数。
    pub fn count(&self, level: LogLevel) -> usize {
        self.records
            .borrow()
            .iter()
            .filter(|r| r.level == level)
            .count()
    }

    /// 取带某个错误码的记录数。
    pub fn count_code(&self, code: cordis_core::ErrorCode) -> usize {
        self.records
            .borrow()
            .iter()
            .filter(|r| r.error_code == Some(code))
            .count()
    }
}

impl LogSink for RecordingSink {
    fn log(&self, record: &LogRecord) {
        self.records.borrow_mut().push(record.clone());
    }
}

/// 由闭包拼出的测试插件（`name` + `inject` + `apply`）。
pub struct TestPlugin<F> {
    name: &'static str,
    inject: Inject,
    apply: F,
}

impl<F> TestPlugin<F>
where
    F: Fn(Context) -> LocalBoxFuture<'static, Result<(), CordisError>> + 'static,
{
    /// 无依赖的测试插件。
    pub fn new(name: &'static str, apply: F) -> Self {
        Self {
            name,
            inject: Inject::none(),
            apply,
        }
    }

    /// 带依赖声明的测试插件。
    pub fn with_inject(name: &'static str, inject: Inject, apply: F) -> Self {
        Self {
            name,
            inject,
            apply,
        }
    }
}

impl<F> Plugin for TestPlugin<F>
where
    F: Fn(Context) -> LocalBoxFuture<'static, Result<(), CordisError>> + 'static,
{
    type Config = Value;

    fn name(&self) -> &str {
        self.name
    }

    fn inject(&self) -> Inject {
        self.inject.clone()
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        (self.apply)(ctx)
    }
}
