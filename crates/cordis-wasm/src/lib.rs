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
//! | 契约版本常量（§6.5） | [`CONTRACT_VERSION`]（`0.1.0`，与 `cordis:plugin@0.1.0` 同升） |
//!
//! WIT 契约包 `cordis:plugin@0.1.0` 落在 `crates/cordis-wasm/wit/cordis-plugin.wit`（§7.1 的形状：
//! 五个接口 `logs` / `timers` / `effects` / `events-in` / `event-types` 给插件、三个接口
//! `lifecycle` / `callbacks` / `on-events` 给宿主）。
//!
//! ## 没落的（后续卡）
//!
//! - **还没有 `Plugin` 适配器**（`WasmPlugin`）：[`WasmResolver`] 能给出工厂，但
//!   `PluginFactory::spawn` 显式返回 `internal` 错误（适配器是 T4 的垂直切片）；
//! - 不做四阶段、不做服务 / 事件桥、不做热换、不接内核；不授 WASI、不引第二个后端；
//! - `WasmConfig.auto_tick` 只是配置位（自动推进 epoch 的线程随适配器接上）；
//! - 服务接口绑定表（§6.4 可选的第二张表）在 T5。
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
//! `wasm.limit_memory` / `wasm.limit_fuel` / `wasm.limit_time` / `wasm.trap`（[`classify`]）。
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
mod engine;
mod event;
mod factory;
mod fault;
mod host;
mod host_plugin;
mod limits;
mod manifest;
mod registry;
mod resolver;
mod timer;
mod validate;

pub use adapter::WasmPlugin;
pub use artifact::artifact_fingerprint;
pub use capability::{
    host_interface, is_host_interface, Capability, HostInterface, CONTRACT_PACKAGE,
    CONTRACT_VERSION, HOST_INTERFACES, ON_EVENTS_INTERFACE,
};
pub use config::{WasmConfig, DEFAULT_LABEL};
pub use contract::{Contract, ContractBuilder};
pub use engine::{
    build_engine, build_linker, build_store, engine_config, reset_budgets, HostLimits, HostState,
    INSTANCES, MEMORIES, TABLES, TABLE_ELEMENTS,
};
pub use event::HostEvent;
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
pub use resolver::WasmResolver;
pub use timer::TimerPort;
pub use validate::validate;

/// `wasmtime` 的编译产物 `Component`（[`WasmPluginFactory::component`] 与 [`WasmHost::factory`] 的入参）。
pub use wasmtime::component::Component;
/// `wasmtime` 的组件模型 `Linker`（[`build_linker`] 的返回）。
pub use wasmtime::component::Linker;
/// `wasmtime` 的 `Engine`（AC1 的引擎本体）：宿主经 [`WasmHost::engine`] 拿它，[`build_store`] 也吃它。
pub use wasmtime::Engine;
/// `wasmtime` 的每实例 `Store`（[`build_store`] 的返回）。
pub use wasmtime::Store;
/// `wasmtime` 的陷阱码（[`classify`] 的入参：`Trap::OutOfFuel` / `Trap::Interrupt` / …）。
pub use wasmtime::Trap;
