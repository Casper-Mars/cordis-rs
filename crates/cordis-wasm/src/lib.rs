//! # cordis-wasm
//!
//! Cordis V4 的 Wasm Component 动态插件后端（M4 / T3 的宿主骨架与契约）。
//!
//! ## 本卡落了什么
//!
//! | 面 | 落点 |
//! | --- | --- |
//! | `Engine` / 每实例 `Store` / `Linker`（fuel、epoch、wasm 栈、句柄上限都显式设，不开 async） | [`engine`]（[`build_engine`] / [`engine_config`] / [`build_store`] / [`build_linker`] / [`reset_budgets`] / [`HostState`] / [`HostLimits`]） |
//! | 限额（§6.3）与宿主配置（§7.3） | [`WasmLimits`] / [`WasmConfig`] |
//! | 故障分类（§5.3：limiter 拒绝 → `limit_memory`，trap → `limit_fuel` / `limit_time` / `trap`） | [`classify`] / [`classify_error`] / [`fault_error`] / [`WasmFault`] / [`Denied`] |
//! | 清单解析与字段校验（§6.1） | [`Manifest`]（[`Manifest::parse`]） |
//! | 版本 / 宿主接口 / 能力 / 动态接口（§8.1 第 2 步） | [`validate`] |
//! | 宿主接口表（log / timer / effect / event）与契约（事件表 + `TimerPort`） | [`Capability`] / [`HostInterface`] / [`HOST_INTERFACES`] / [`Contract`] / [`ContractBuilder`] / `bind_event!` / [`TimerPort`] |
//! | 实例账本与 `wasm` 服务（§6.2 / §10.3） | [`WasmRegistry`] / [`InstanceSnapshot`] / [`InstanceId`] / [`InstancePhase`] / [`WasmHostPlugin`] |
//! | 宿主与解析器（§7.3） | [`WasmHost`] / [`WasmResolver`] / [`WasmPluginFactory`] |
//! | 服务接口绑定表与类型化代理（§6.4 / §8.2，T5） | [`ServiceBinding`] / [`GuestCall`] / `bind_service!`；`ContractBuilder::service` |
//! | 动态服务桥（§6.4 / §8.2 第二条路径 / W-15 · W-16 · W-17，T6） | [`WasmService`]（`ctx.provide_named(接口全名, 句柄)`）/ `LinkerInstance::func_new` + `Func::call(&[Val])` 转发 / 激活期结构比对（`wasm.interface_mismatch`） |
//! | 定时器端口与 guest 定时器（§5.6 / W-13，T5） | [`TimerPort`] / [`TimerServicePort`]（用 M3 的 `TimerService`） |
//! | 事件双向桥（§8.3 / W-06–W-09，T7） | [`HostEvent`] / [`HostPayload`] / [`EventPayload`] / `bind_event!`（事件表一行 = 事件名 + 变体分支 + 载荷双向转换）/ [`Contract::event_by_variant`]；`events-in::emit` 与 `on-events::on-event` 的绑定在适配器 |
//! | 契约版本常量（§6.5） | [`CONTRACT_VERSION`]（`0.1.0`，与 `cordis:plugin@0.1.0` 同升） |
//! | 四类失败与限额触发（§8.5 / §8.8 / W-M4-06 / W-M4-07，T8） | 故障位 + `fiber.restart()`（`apply` 一进来先看故障位、返回那条错 → fiber `Failed`）；账本 `calls` / `traps` / `fuel_used` / `memory_bytes` 记真；`live_count` **按「`Store` 还在不在」**算占位（延后失败的实例仍占位，`Store` 丢了才放）；卸载残留 0（service / event hook / timer / effect） |
//! | 热换与回滚（§8.6 / AC-08 / W-M4-08a · b，T9） | `reload` 模块的 [`reload_entry_with_rollback`]（复用 loader 的 `reload_entry` / `reload_entry_with` / `current_factory`，不新造 swap）+ [`ReloadReport`]；`wasm.reload`（根因码 + `restored=`）与 §10.2 的「热换」日志一行 |
//! | 两个实现缺口（T12） | ① `max_instances` 上限判定（§7.6）：`activate` 在 `spawn` / 建 `Store` 之前按 `live_count()` 卡上限，到上限拒成 `wasm.trap`（message 说明宿主实例数上限，不新增码）；② `auto_tick = Some(interval)` 的 epoch ticker 线程（§2.6 / §9.5 第 8 项）：`host.rs` 的 `EpochTicker`，只碰 `Engine`，宿主 drop 即停 |
//!
//! WIT 契约包 `cordis:plugin@0.1.0` 落在 `crates/cordis-wasm/wit/cordis-plugin.wit`（§7.1 的形状：
//! 五个接口 `logs` / `timers` / `effects` / `events-in` / `event-types` 给插件、三个接口
//! `lifecycle` / `callbacks` / `on-events` 给宿主）。
//!
//! ## 没落的（后续卡）
//!
//! - 不授 WASI、不引第二个后端（热换与回滚 T9 已落：见 [`reload_entry_with_rollback`]）；
//! - `WasmConfig.auto_tick = Some(interval)` 的 epoch ticker 线程已接上（T12）：它**只碰 `Engine`**
//!   （`increment_epoch`）、不碰内核 / adapter 的 `!Send` 状态，`None` 时不起线程；它不是延后 restart
//!   的可运行点（仍只在「下一次进 guest / 手动 `advance_epoch`」推）。`max_instances` 上限判定也已落
//!   （T12，超限在 `spawn` 之前拒成 `wasm.trap`）。
//!
//! ## 边界（每条都能查）
//!
//! - **wasmtime 只在本 crate**（依赖边界门 `scripts/check-deps.sh` 的反向断言）：`cordis-core` /
//!   `cordis-loader` / 五个插件包 / `cordis-runtime`（默认 feature）的树里都没有它；
//! - **不碰文件系统 / 进程 / 网络**（不变式 6）：清单与组件字节都走注入的 `FileStore`
//!   （`read` / `read_bytes`），本 crate 里没有任何文件系统 / 进程 / 网络的 std 调用（依赖边界门的
//!   grep 断言会扫 crates/ 下的源码与文档字面量，所以这里不写那几个路径原文）；
//! - **不开 async**（D-M4-03：guest 在内核线程上同步执行）：`wasmtime` 的 `async` /
//!   `component-model-async` feature 没开（`Cargo.toml` 的 `default-features = false` + 显式 feature
//!   表可核；没开那个 feature 时 `Config::async_support` 根本不存在，也就没有忘了关的口子）；
//! - **一宿主一份 Engine、一实例一份 Store**（§5.3）：`Component` 可跨实例复用，`Store` 不共享。
//!
//! ## 错误码
//!
//! `wasm.*` 十四个码在 `cordis-core::ErrorCode`（T2 落库）；本 crate 的触发点：
//! `wasm.manifest` / `wasm.artifact`（加载前读文件 / 编译 / 清单）、`wasm.api_version`、
//! `wasm.interface_missing`、`wasm.capability_denied`、`wasm.interface_unsupported`（[`validate`]）、
//! `wasm.interface_missing` / `wasm.interface_mismatch`（类型化服务 import 的绑定 / 反向 downcast，T5；
//! 动态桥的句柄 downcast 与激活期结构比对，T6）、
//! `wasm.limit_memory` / `wasm.limit_fuel` / `wasm.limit_time` / `wasm.trap`（[`classify`]、T8 的运行期故障）、
//! `wasm.reload`（[`reload_entry_with_rollback`]：热换时新版本激活失败，消息带根因码与 `restored=`）。
//!
//! 失败的「可见」分两处（§10.3）：fiber 的 `fiber.error()`（内核面）与账本 `InstanceSnapshot.error`
//! + `wasm` 日志（后端面）；热换的失败另在 [`ReloadReport::error`] 里（`wasm.reload`）。
//!
//! 故障四类的**落点**（T8）：运行期 trap / 超限 → 故障位 + 账本 `Failed` + `fiber.restart()` → fiber
//! `Failed`（`fiber.error()` 就是那条错，走内核自己的失败路径，不加内核 API、不改内核语义）；
//! 激活期失败照旧由 `apply` 返回错落 `Failed`。口径与边界见 `adapter` 模块文档与
//! `docs/test-baseline.md` §4.16。
//!
//! ## 例子：建宿主、建引擎 / Store / Linker
//!
//! ```
//! use cordis_wasm::{
//!     build_engine, build_linker, build_store, WasmConfig, WasmHost, WasmLimits,
//! };
//!
//! let host = WasmHost::new(WasmConfig::default());
//! assert_eq!(host.limits(), &WasmLimits::default());
//! assert_eq!(host.registry().count(), 0);
//!
//! let limits = WasmLimits::default();
//! let engine = build_engine(&limits).expect("显式配置的 Engine");
//! let store = build_store(&engine, &limits).expect("每实例 Store");
//! let _linker = build_linker(&engine);
//! assert_eq!(store.data().limits, limits);
//! ```

#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rustdoc::broken_intra_doc_links)]
// 本 crate 没有 unsafe：状态是 Rc / RefCell，不碰裸指针。
#![forbid(unsafe_code)]

mod adapter;
mod artifact;
mod capability;
mod config;
mod contract;
mod dynamic;
mod engine;
mod event;
mod factory;
mod fault;
mod host;
mod host_plugin;
mod limits;
mod manifest;
mod registry;
mod reload;
mod resolver;
mod service;
mod timer;
mod validate;

pub use adapter::{WasmPlugin, MAX_EVENT_DRAIN};
pub use artifact::artifact_fingerprint;
pub use capability::{
    host_interface, is_host_interface, Capability, HostInterface, CONTRACT_PACKAGE,
    CONTRACT_VERSION, EVENT_TYPES_INTERFACE, HOST_INTERFACES, ON_EVENTS_INTERFACE,
};
pub use config::{WasmConfig, DEFAULT_LABEL};
pub use contract::{Contract, ContractBuilder};
pub use dynamic::WasmService;
pub use engine::{
    build_engine, build_linker, build_store, engine_config, reset_budgets, HostLimits, HostState,
    INSTANCES, MEMORIES, TABLES, TABLE_ELEMENTS,
};
pub use event::{EventPayload, HostEvent, HostPayload};
pub use factory::WasmPluginFactory;
pub use fault::{classify, classify_error, fault_error, Denied, WasmFault};
pub use host::WasmHost;
pub use host_plugin::{WasmHostPlugin, PLUGIN_NAME, WASM_SERVICE};
pub use limits::{
    WasmLimits, DEFAULT_FUEL, DEFAULT_MAX_HANDLES, DEFAULT_MAX_INSTANCES, DEFAULT_MAX_STACK_BYTES,
    DEFAULT_MEMORY_BYTES, DEFAULT_TICK_MS, DEFAULT_TIME_MS,
};
pub use manifest::{Manifest, MANIFEST_FILE, MANIFEST_FORMAT_VERSION, RUNTIME_WASM_COMPONENT};
pub use registry::{InstanceId, InstancePhase, InstanceSnapshot, WasmRegistry};
pub use reload::{reload_entry_with_rollback, ReloadReport};
pub use resolver::WasmResolver;
#[doc(hidden)]
pub use service::__service_proxy;
pub use service::{GuestCall, ServiceBinding};
pub use timer::{TimerPort, TimerServicePort};
pub use validate::validate;

/// `bind_service!` 展开用的私有再导出（**不是稳定 API**：只给宏生成的代码用，不要手写依赖）。
#[doc(hidden)]
pub mod __private {
    pub use cordis_core::{Context, CordisError, Disposer, ErrorCode, ServiceKey};
    pub use wasmtime::component::Linker;
    pub use wasmtime::{Error, StoreContextMut};
}

/// `wasmtime` 的编译产物 `Component`（[`WasmPluginFactory::component`] 与 [`WasmHost::factory`] 的入参）。
pub use wasmtime::component::Component;
/// `wasmtime` 的组件模型 `Linker`（[`build_linker`] 的返回）。
pub use wasmtime::component::Linker;
/// `wasmtime` 的组件模型值（动态桥的 `Val` 面：[`WasmService::call`] 的参数与返回；T6 起加性导出）。
pub use wasmtime::component::Val;
/// `wasmtime` 的 `Engine`（AC1 的引擎本体）：宿主经 [`WasmHost::engine`] 拿它，[`build_store`] 也吃它。
pub use wasmtime::Engine;
/// `wasmtime` 的每实例 `Store`（[`build_store`] 的返回）。
pub use wasmtime::Store;
/// `wasmtime` 的陷阱码（[`classify`] 的入参：`Trap::OutOfFuel` / `Trap::Interrupt` / …）。
pub use wasmtime::Trap;
