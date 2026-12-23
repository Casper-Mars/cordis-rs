//! # cordis-runtime
//!
//! Cordis V4 内核的**单线程执行器**（M1）：`Runtime` / `RuntimeBuilder` /
//! `RuntimeHandle`（API-9、API-10）、`RuntimeConfig`（API-11），以及 Logger 门面到 sink 的接线
//! （含 `log_level` 阈值）。
//!
//! ## 定位与边界
//!
//! - **一个 Runtime = 一个 tokio `current_thread` 运行时 + 一个 `LocalSet`**（§5.3）。内核状态
//!   （`Context` / `Fiber` / `EventBus`）是 `Rc` / `RefCell`（`!Send`），所以内核线程就是建
//!   Runtime 的那个线程；要并行就开多个 Runtime（多 realm，D2）。
//! - **tokio 只在这个 crate 里**（§5.2 第 1 条：`cordis-core` 不依赖 tokio）。内核只认
//!   `cordis-core` 的 `LocalSpawner` 接缝（D-M1-15）：Runtime 用 `Context::root_with_spawner` 把
//!   `LocalSet` 的执行器注入进去，并自己留着那份 `Rc<dyn LocalSpawner>`（内核只持 `Weak`）。
//! - **API-10 的三个入口要求在内核线程上调用**：错线程返回 `lifecycle.wrong_thread`，不 panic
//!   （§5.3）。`RuntimeHandle` 因此是 `Send` 的纯数据句柄（编号 + 内核线程 id）。
//! - **M1 的边界**：不做 `spawn_blocking`、不做多线程内核（D2）、不带 Host Ports / 协议 facade /
//!   session（本阶段边界之外）。
//! - **M2 增补（feature `std-fs`，默认开）**：`StdFileStore`（API-24）是 loader 的 `FileStore`
//!   注入接缝的默认实现 —— 同目录临时文件 + 重命名 + 有限重试 + 原子比较并写，是本仓库**唯一**
//!   直接调 `std::fs` 的库位置（不变式 6）。关掉 `std-fs` 就不依赖 `cordis-loader`，本 crate
//!   只剩 M1 的执行器面。
//! - **M3 增补（API-32）：两个宿主能力的默认实现**，都靠**注入**交给插件（时间源与文件监听不进
//!   内核，不变式 6 / D-M3-05）：
//! - [`TokioTimerDriver`]（始终编）：`cordis_plugin_timer::TimerDriver` 的真时钟实现 —— 单调毫秒 +
//!   tokio `time` 的到点任务（`LocalSet::spawn_local` 投到内核线程上，所以 sink 在内核线程被
//!   调用）；只用已有 feature `rt` / `sync` / `time`，不引 `io`、不起多线程运行时；
//! - [`StdWatchDriver`]（feature `std-watch`，默认开）：`cordis_plugin_hmr::WatchDriver` 的真文件
//!   系统监听实现 —— `notify` 的后台线程产出事件，经一条 `tokio::sync::mpsc` **搬回内核线程**再调
//!   `sink`（`sink` 是 `!Send`，只能在上面调）；忽略规则复用 hmr 的 `matches_ignore_rules`
//!   （唯一一份匹配正文）。关掉 `std-watch` 时这个驱动整块不编、`notify` 也不再是本 crate 的依赖，
//!   宿主自备 `WatchDriver` 即可（方案 §1.3.3 的退路）。`notify` 只出现在本 crate 的依赖树里
//!   （`scripts/check-deps.sh` 有反向断言）。
//! - **M4 增补（feature `wasm`，默认关；D-M4-19）**：打开时再导出 `cordis_wasm` 的宿主面
//!   （`WasmHost` / `WasmResolver` / `WasmConfig` / `WasmLimits` / `WasmHostPlugin` / `WASM_SERVICE`），
//!   供 T4 的示例宿主与适配器接线；关掉时本 crate 的依赖树里没有 `cordis-wasm` / `wasmtime`。
//!
//! ## 启动与关闭（§9.3）
//!
//! 启动：建 Runtime（内部同时建带执行器的 root context，§9.3 的第 1、2 步合成一步）→ 装满
//! sink（`Runtime::install_log_sink`）→ 宿主用 `root_context()` 装自己的插件。
//!
//! 关闭：`handle.block_on(handle.shutdown())` → 根 fiber 的 effect 逆序卸载（子插件 → 各自
//! effect）→ 等清理全部完成 → 释放执行器。宿主可以给总超时（`shutdown_timeout`）。
//! 关闭的未来要在内核线程上驱动：在别的线程上创建 / poll 它什么都不做就完成（见
//! `RuntimeHandle::shutdown` 的说明）。
//!
//! ## 例子：建 Runtime、装插件、驱动、关掉
//!
//! ```
//! use std::cell::Cell;
//! use std::rc::Rc;
//!
//! use cordis_core::{Config, Context, CordisError, Disposer, FiberState, Inject, LocalBoxFuture, Plugin};
//! use cordis_runtime::{Runtime, RuntimeConfig};
//! use serde_json::Value;
//!
//! struct Hello;
//!
//! impl Plugin for Hello {
//!     type Config = Value;
//!     fn name(&self) -> &str { "hello" }
//!     fn inject(&self) -> Inject { Inject::none() }
//!     fn apply(self: Rc<Self>, ctx: Context, _config: Value) -> LocalBoxFuture<'static, Result<(), CordisError>> {
//!         Box::pin(async move {
//!             ctx.effect("greet", |_scope| Ok(Disposer::noop()))?;
//!             Ok(())
//!         })
//!     }
//! }
//!
//! let runtime = Runtime::builder(RuntimeConfig::default()).build().expect("建 Runtime");
//! let handle = runtime.handle();
//! let root = runtime.root_context();
//!
//! // 插件装载是异步的：排好转移之后用 handle.block_on 驱动（它同时驱动逻辑环）
//! let fiber = root.plugin(Hello, Value::Null).expect("装插件");
//! handle.block_on(fiber.await_settled()).expect("驱动").expect("等它激活");
//! assert_eq!(fiber.state(), FiberState::Active);
//!
//! // 宿主自己的 !Send 工作也能投到同一个环上
//! let ran = Rc::new(Cell::new(false));
//! let ran_in = ran.clone();
//! handle.run_on_reactor(move || ran_in.set(true)).expect("投闭包");
//! // 环只在 `block_on` 驱动时跑本地任务：被包的未来让出一次，排队的活就在这一轮里跑完。
//! // `yield_now` 是这个 crate 自带的最小让出（宿主不必自己依赖 tokio）
//! handle.block_on(cordis_runtime::yield_now()).expect("驱动");
//! assert!(ran.get());
//!
//! // 关闭：根 fiber 的 effect 逆序卸载，等清理完成
//! handle.block_on(handle.shutdown()).expect("驱动关闭");
//! assert_eq!(fiber.state(), FiberState::Disposed);
//! ```

#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rustdoc::broken_intra_doc_links)]
// 执行器里同样没有 unsafe：任务与内核状态都是 Rc / RefCell，不碰裸指针。
#![forbid(unsafe_code)]

mod config;
#[cfg(feature = "std-fs")]
mod file_store;
mod log;
mod runtime;
mod timer_driver;
#[cfg(feature = "wasm")]
mod wasm;
#[cfg(feature = "std-watch")]
mod watch_driver;

pub use config::RuntimeConfig;
#[cfg(feature = "std-fs")]
pub use file_store::StdFileStore;
pub use log::threshold_sink;
pub use runtime::{yield_now, Runtime, RuntimeBuilder, RuntimeHandle};
pub use timer_driver::TokioTimerDriver;
#[cfg(feature = "wasm")]
pub use wasm::{WasmConfig, WasmHost, WasmHostPlugin, WasmLimits, WasmResolver, WASM_SERVICE};
#[cfg(feature = "std-watch")]
pub use watch_driver::StdWatchDriver;
