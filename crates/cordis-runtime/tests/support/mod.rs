//! cordis-runtime 集成测试用的小工具（不进库）。
//!
//! 只放多个测试文件都要用的东西：记录日志的 sink、由闭包拼出的测试插件、一个「让出若干次」的
//! 未来——`block_on` 只有在被包的未来还没就绪时才顺带驱动本地任务（tokio `LocalSet::run_until`
//! 先 poll 被包的未来，Ready 就直接返回），所以要断言「投到环上的活跑过了」，就得让出一次。

#![allow(dead_code)]

use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll};

use cordis_core::{
    Context, CordisError, ErrorCode, LocalBoxFuture, LogLevel, LogRecord, LogSink, Plugin,
};
use serde_json::Value;

/// 记录日志的 sink（失败可观察的断言面）。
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

    /// 某个级别的记录数。
    pub fn count_level(&self, level: LogLevel) -> usize {
        self.records
            .borrow()
            .iter()
            .filter(|record| record.level == level)
            .count()
    }

    /// 带某个错误码的记录数。
    pub fn count_code(&self, code: ErrorCode) -> usize {
        self.records
            .borrow()
            .iter()
            .filter(|record| record.error_code == Some(code))
            .count()
    }

    /// 全部消息（按记录顺序）。
    pub fn messages(&self) -> Vec<String> {
        self.records
            .borrow()
            .iter()
            .map(|record| record.message.clone())
            .collect()
    }
}

impl LogSink for RecordingSink {
    fn log(&self, record: &LogRecord) {
        self.records.borrow_mut().push(record.clone());
    }
}

/// 由闭包拼出的测试插件（`name` + 一个 `apply` 体）。
pub struct TestPlugin<F> {
    name: &'static str,
    apply: F,
}

impl<F> TestPlugin<F>
where
    F: Fn(Context) -> LocalBoxFuture<'static, Result<(), CordisError>> + 'static,
{
    /// 造一个无依赖的测试插件。
    pub fn new(name: &'static str, apply: F) -> Self {
        Self { name, apply }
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

    fn inject(&self) -> cordis_core::Inject {
        cordis_core::Inject::none()
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        (self.apply)(ctx)
    }
}

/// 让出 `remaining` 次的未来：每次 poll 返回 `Pending` 并立刻唤醒自己。
pub struct YieldN {
    remaining: usize,
}

impl Future for YieldN {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<()> {
        if self.remaining == 0 {
            return Poll::Ready(());
        }
        self.remaining -= 1;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

/// 让出 `n` 次的未来（`n = 1` 就是「驱动这一轮环」的最小让出）。
pub fn yield_n(n: usize) -> YieldN {
    YieldN { remaining: n }
}
