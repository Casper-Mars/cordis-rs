//! # cordis-core
//!
//! Cordis V4 内核（M1）：Context 作用域树、服务注册表与依赖收敛（`provide` / `get` /
//! `service`、隔离作用域、`ServiceKey<T>`）、Fiber 六态与转移、Effect / Disposer、inject 解析、
//! `Plugin` trait 与插件身份、`Config` trait、事件总线与 `internal/*` 事件、`CordisError` /
//! `ErrorCode`、`LocalSpawner` trait、`Logger` 门面。
//!
//! ## 定位与边界
//!
//! - **单线程逻辑内核**：所有状态是 `Rc` / `RefCell`（`!Send`，设计 §5.2 第 2 条）。需要并行
//!   就开多个 Runtime，不把内核改成共享并发。
//! - **不依赖执行器**：只有 `LocalSpawner` 一个单方法 trait（任务由注入的执行器驱动，
//!   `Context::root_with_spawner` 是注入点）；不依赖 tokio，也不依赖任何异步运行时 /
//!   HTTP / 文件 / 进程（设计 §5.2 第 1 条）。等待原语挂在带 waker 注册的 `Signal` 上，
//!   能被真实执行器唤醒。
//! - **不认 agent 概念、不认宿主能力**：内核只有 Cordis 的那几类对象（§5.2 第 3 条）。
//! - **本 crate 暂不做**：Runtime / 执行器 / RuntimeHandle（`cordis-runtime`）、hello plugin、
//!   `internal/get` 与 `internal/set` 的接入（M2 loader 才接：M1 的 `get` / `provide` 走服务表）。
//!
//! ## 语义来源
//!
//! 设计 `docs/tech/m1-kernel-design-v1.1.md` §6.2 / §6.4 / §6.5 / §6.6 / §7.1 / §7.2 / §7.3 /
//! §7.4；parity 的 K1–K9、K12、K13（门面部分）、K16；行为用例 `docs/test-baseline.md` §1；
//! 契约 `docs/embedding-contract.md` §2.1 / §2.2。
//!
//! ## 例子：事件与派发（API-5）
//!
//! 事件是类型化描述符，监听是三种形态之一的 hook；派发要显式给 `EventScope`（没有 thisArg）。
//!
//! ```
//! use cordis_core::{Context, Event, EventScope, Hook, Next};
//!
//! #[derive(Clone, Debug, PartialEq)]
//! struct Ping {
//!     n: i32,
//! }
//!
//! let root = Context::root();
//! let ping: Event<Ping> = Event::new("demo/ping");
//!
//! // plain：给 emit / parallel
//! root.on(ping, Hook::plain(|payload: &Ping| {
//!     assert_eq!(payload.n, 1);
//!     Ok(())
//! })).expect("注册监听");
//! root.emit(&ping, Ping { n: 1 }, EventScope::Unfiltered).expect("同步派发");
//!
//! // waterfall：监听包住 next，不调 next 即否决
//! let pipe: Event<Ping> = Event::new("demo/pipe");
//! root.on(pipe, Hook::waterfall::<i32, _>(|_payload: &Ping, next: Next<i32>| Ok(next.call()? + 1)))
//!     .expect("注册 waterfall 监听");
//! let out = root
//!     .waterfall(&pipe, Ping { n: 0 }, EventScope::Unfiltered, || 41)
//!     .expect("waterfall 派发");
//! assert_eq!(out, 42);
//!
//! // 监听归 fiber：dispose 之后总线里不留它（`Context::event_hook_count` 是判据）
//! assert_eq!(root.event_hook_count_of(0), 2);
//! ```
//!
//! ## 例子：作用域树与日志门面（API-1、API-8）
//!
//! ```
//! use cordis_core::Context;
//!
//! let root = Context::root();
//! let scoped = root.isolate("metrics".into(), None);
//!
//! // isolate 只造子节点，父上下文永不被改写（K1）
//! assert!(scoped.scope_label("metrics").is_some());
//! assert!(root.scope_label("metrics").is_none());
//!
//! // 日志门面：四级 + 单个 sink（M1）
//! root.logger("demo").info("hello");
//! ```
//!
//! ## 例子：插件与 effect（API-3、API-4、API-6）
//!
//! 插件的激活是异步的：`ctx.plugin` 返回 `Fiber` 句柄并排好转移，等待点
//! （`await_settled` / `restart` / `update` / `dispose`）会在每次被 poll 时把内核的任务队列
//! 跑到停滞。因此最小的单线程驱动就是「反复 poll 一个未来」，不需要真实调度器：
//!
//! ```
//! use cordis_core::{
//!     Config, Context, CordisError, Disposer, FiberState, Inject, LocalBoxFuture, Plugin,
//! };
//! use serde_json::Value;
//! use std::rc::Rc;
//! use std::sync::Arc;
//! use std::task::{Context as TaskContext, Poll, Wake, Waker};
//!
//! struct Greeter;
//!
//! impl Plugin for Greeter {
//!     type Config = Value;
//!     fn name(&self) -> &str { "greeter" }
//!     fn inject(&self) -> Inject { Inject::none() }
//!     fn apply(self: Rc<Self>, ctx: Context, _config: Value) -> LocalBoxFuture<'static, Result<(), CordisError>> {
//!         Box::pin(async move {
//!             ctx.effect("greet", |_scope| Ok(Disposer::noop()))?;
//!             Ok(())
//!         })
//!     }
//! }
//!
//! fn block_on<F: std::future::Future>(fut: F) -> F::Output {
//!     struct Noop;
//!     impl Wake for Noop { fn wake(self: Arc<Self>) {} }
//!     let waker: Waker = Arc::new(Noop).into();
//!     let mut cx = TaskContext::from_waker(&waker);
//!     let mut fut = Box::pin(fut);
//!     // 上限 + panic：语义一变要报错，而不是把 doctest 挂死。
//!     for _ in 0..10_000 {
//!         if let Poll::Ready(value) = fut.as_mut().poll(&mut cx) { return value; }
//!     }
//!     panic!("block_on: 未来在 10000 次轮询内没有完成");
//! }
//!
//! let root = Context::root();
//! let fiber = root.plugin(Greeter, Value::Null).unwrap();
//! assert!(block_on(fiber.await_settled()).is_ok());
//! assert_eq!(fiber.state(), FiberState::Active);
//! assert_eq!(fiber.effects().len(), 1);
//! ```

#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rustdoc::broken_intra_doc_links)]
// 内核里没有 unsafe：加了之后任何 unsafe 都编不过（设计 §5.2：状态是 Rc / RefCell，不碰裸指针）。
#![forbid(unsafe_code)]

mod config;
mod context;
mod effect;
mod error;
mod event;
mod fiber;
mod inject;
mod kernel;
mod logger;
mod plugin;
pub mod schema;
mod service;

pub mod internal;

pub use config::{Config, ConfigOps};
pub use context::{Context, ContextKey, InterceptValue, Label, ScopeCell, ServiceName};
/// `#[derive(Config)]` 的 re-export：`use cordis_core::Config;` 同时拿到 trait 与派生宏。
pub use cordis_core_macros::Config;
pub use effect::{Disposer, DisposerFuture, EffectId, EffectScope, EffectSnapshot};
pub use error::{ConfigError, CordisError, ErrorCode};
pub use event::{EmitError, Event, EventScope, Hook, HookForm, HookOptions, Next};
pub use fiber::{Fiber, FiberState};
pub use inject::Inject;
pub use kernel::LocalSpawner;
pub use logger::{
    break_lines, Exporter, ExporterLevels, LogBody, LogLevel, LogRecord, LogSink, Logger,
    LoggerService, Message, DEFAULT_MAX_LENGTH, HISTORY_CAPACITY,
};
pub use plugin::Plugin;
pub use schema::{ConfigPath, Issue, Schema, ValidationError};
pub use service::{CheckContext, ServiceKey};

/// `!Send` 的未来类型别名（插件 `apply` 的返回类型）：只要 trait，不带执行器。
pub use futures_util::future::LocalBoxFuture;
