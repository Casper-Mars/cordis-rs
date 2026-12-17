//! 测试侧的最小单线程驱动。
//!
//! 卡 1 不提供执行器（`cordis-runtime` 是后面的卡）：这里只做两件事——
//! 用一个 noop waker 把内核的任务队列 poll 到停滞，以及把测试里要等的未来忙轮询跑完。
//! 内核的等待点（`Fiber::await_settled` / `dispose` / `restart`）会在自己的 poll 里
//! 把队列跑到停滞，所以不需要真实的调度器。

#![allow(dead_code)]

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll, Wake, Waker};

use cordis_core::{
    Context, CordisError, Inject, LocalBoxFuture, LogLevel, LogRecord, LogSink, Plugin,
};
use serde_json::Value;

struct NoopWaker;

impl Wake for NoopWaker {
    fn wake(self: Arc<Self>) {}
}

/// noop waker：内核不注册唤醒，靠 `poll_once` 复 poll 推进。
pub fn noop_waker() -> Waker {
    Waker::from(Arc::new(NoopWaker))
}

/// poll 一次（不阻塞）。
pub fn poll_once<F: Future + ?Sized>(fut: &mut Pin<Box<F>>) -> Poll<F::Output> {
    let waker = noop_waker();
    let mut cx = TaskContext::from_waker(&waker);
    fut.as_mut().poll(&mut cx)
}

/// 忙轮询跑完一个未来；超过上限就 panic（内核卡住时测试会明确失败，而不是挂住）。
pub fn block_on<F: Future>(fut: F) -> F::Output {
    let mut fut = Box::pin(fut);
    for _ in 0..100_000 {
        if let Poll::Ready(value) = poll_once(&mut fut) {
            return value;
        }
    }
    panic!("block_on: 未来在 100000 次轮询内没有完成");
}

/// 可以反复 poll 的未来（完成后再 poll 会 panic，这里替它挡住并留住输出）。
pub struct Spin<F: Future> {
    fut: Pin<Box<F>>,
    output: Option<F::Output>,
}

impl<F: Future> Spin<F> {
    /// 包一个未来。
    pub fn new(fut: F) -> Self {
        Self {
            fut: Box::pin(fut),
            output: None,
        }
    }

    /// poll 一次。
    pub fn step(&mut self) {
        if self.output.is_none() {
            if let Poll::Ready(value) = poll_once(&mut self.fut) {
                self.output = Some(value);
            }
        }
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

/// 边 poll 边等条件成立（用于「激活卡在门口、状态是 Loading」这类中间态）。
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

/// 第一次 poll 返回 Pending，之后 Ready（用来造「setup / cleanup 还在跑」的时序）。
pub struct PendingOnce {
    polled: bool,
}

impl Future for PendingOnce {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, _cx: &mut TaskContext<'_>) -> Poll<()> {
        if self.polled {
            Poll::Ready(())
        } else {
            self.polled = true;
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

/// 记录日志的 sink（S-FAIL 用：失败要能被观察到）。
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
        self.records.borrow().iter().filter(|r| r.level == level).count()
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
