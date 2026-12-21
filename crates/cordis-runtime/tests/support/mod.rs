//! cordis-runtime 集成测试用的小工具（不进库）。
//!
//! 只放多个测试文件都要用的东西：记录日志的 sink、由闭包拼出的测试插件、一个「让出若干次」的
//! 未来（`block_on` 只有在被包的未来还没就绪时才顺带驱动本地任务 —— tokio `LocalSet::run_until`
//! 先 poll 被包的未来，Ready 就直接返回，所以要断言「投到环上的活跑过了」，就得让出一次），
//! 以及装配类用例共用的四个驱动辅助：`drive` / `drive_to_rest` / `entry` / `uid`。
//!
//! ## 与 `tests/e2e.rs` 的关系
//!
//! `tests/e2e.rs`（M2 的既有用例）里有一份**本地**的同名辅助（`drive` 与 `Assembly::{drive_to_rest,
//! entry, uid}`），写法与这里的三个一致、`drive_to_rest` 是单轮版。它是 M2 的既有用例文件，本卡的
//! 改动面不含它，所以**两边不互调、也不改 e2e 的断言**；新写的装配类用例（`tests/m3_smoke.rs`）用
//! 这里这一份，别再抄第三份。轮数差别有实际原因：`e2e` 的配置没有跨行服务依赖（单轮就够），
//! `m3_smoke` 里 ticker 要等兄弟行 `timer` 提供出服务后才激活（给多轮收敛）。
//!
//! ## feature 门槛（`std-fs`）
//!
//! `cordis-loader` 是本 crate 的 **optional** 依赖，由默认 feature `std-fs` 打开。所以依赖 loader 的
//! 三个辅助（`drive_to_rest` / `entry` / `uid`）与它们的 `cordis_loader::*` 引用都带
//! `#[cfg(feature = "std-fs")]`：同样 `mod support` 的 `api_signatures` / `exec` / `logging` 在
//! `--no-default-features` 下照常能编（`drive` 只碰 `RuntimeHandle`，不带门槛）。`tests/file_store.rs`
//! 走的是整文件 `#![cfg(feature = "std-fs")]` 的同口径。
//!
//! `tests/e2e.rs`（M2 的既有用例）随后也补上了整文件 `#![cfg(feature = "std-fs")]`（T7 / PR #40 的
//! 那一批），所以 `cargo test -p cordis-runtime --no-default-features --no-run` 现在整条能编
//! （`tests/watch_driver.rs` 整份按 `std-watch` 门起来，`tests/m3_smoke.rs` 要 `std-fs` + `std-watch`
//! 两个都开才编）；本仓库 `--no-default-features` 的口径门仍是
//! `cargo build -p cordis-runtime --no-default-features`。

#![allow(dead_code)]

use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll};

use cordis_core::{
    Context, CordisError, ErrorCode, LocalBoxFuture, LogLevel, LogRecord, LogSink, Plugin,
};
#[cfg(feature = "std-fs")]
use cordis_loader::entry::Entry;
#[cfg(feature = "std-fs")]
use cordis_loader::loader::Loader;
#[cfg(feature = "std-fs")]
use cordis_loader::tree::EntryTree;
use cordis_runtime::RuntimeHandle;
use serde_json::Value;

/// 把一段时间跑到完成：`RuntimeHandle::block_on` 同时驱动逻辑环（`LocalSet`）。
///
/// 与 `tests/e2e.rs` 里那份本地 `drive` 同写法（e2e 不动，见模块文档）；新用例用这一份。
pub fn drive<F: Future>(handle: &RuntimeHandle, future: F) -> F::Output {
    handle.block_on(future).expect("驱动逻辑环")
}

/// 把整棵树（含嵌套子树）推到稳定态：逐条等 fiber 收敛，再等 loader 的在飞任务清空，重复 `rounds` 轮。
///
/// `rounds > 1` 是给「依赖后到位」的行留的收敛轮次（例如等 `timer` 服务提供之后才激活的子项）——
/// `tests/e2e.rs` 里那份是本地的单轮写法（M2 的配置没有跨行依赖），两边不互调、也不改 e2e 的断言。
///
/// 要求 `std-fs` feature（`Loader` / `EntryTree` 来自 optional 的 `cordis-loader`）。
#[cfg(feature = "std-fs")]
pub fn drive_to_rest(handle: &RuntimeHandle, tree: &EntryTree, loader: &Loader, rounds: usize) {
    for _ in 0..rounds {
        for entry in tree.entries() {
            if let Some(fiber) = entry.fiber() {
                drive(handle, fiber.await_settled()).expect("entry fiber 收敛");
            }
        }
        drive(handle, loader.await_ready());
    }
}

/// 按 id 解析一条 entry（解析不到就 panic，失败信息带 id 与错误）。
///
/// 要求 `std-fs` feature（`Entry` / `EntryTree` 来自 optional 的 `cordis-loader`）。
#[cfg(feature = "std-fs")]
pub fn entry(tree: &EntryTree, id: &str) -> Rc<Entry> {
    tree.resolve(id)
        .unwrap_or_else(|error| panic!("entry {id} 应该能解析：{error}"))
}

/// 某条 entry 的根 fiber 身份（没起来就是 `None`）。
///
/// 要求 `std-fs` feature（同 `entry`）。
#[cfg(feature = "std-fs")]
pub fn uid(tree: &EntryTree, id: &str) -> Option<u64> {
    entry(tree, id).fiber().and_then(|fiber| fiber.uid())
}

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
