//! 宿主（§7.3 的 `WasmHost`）：一个 `Engine` + 一份配置 + 一份实例账本。
//!
//! 一个宿主一份 `Engine`（`Component` 可跨实例复用）；每个插件实例一份 `Store` / `Linker`
//! （[`crate::build_store`] / [`crate::build_linker`]）。注册表（`wasm` 服务的观察面）也挂在这里，
//! 由 [`WasmHost::registry`] 取 `Rc` 共享句柄。
//!
//! **auto_tick**：配置位落库（[`WasmConfig::auto_tick`]），自动推进 epoch 的线程随适配器（T4）
//! 接上；本卡用 [`WasmHost::advance_epoch`] 手动推进（测试与确定性宿主的口径，§5.2）。

use std::rc::Rc;

use cordis_core::CordisError;
use cordis_loader::fs::FileStore;
use cordis_loader::resolve::PluginFactory;
use wasmtime::component::Component;
use wasmtime::Engine;

use crate::config::WasmConfig;
use crate::contract::Contract;
use crate::engine::build_engine;
use crate::factory::WasmPluginFactory;
use crate::host_plugin::WasmHostPlugin;
use crate::limits::WasmLimits;
use crate::manifest::Manifest;
use crate::registry::WasmRegistry;
use crate::resolver::WasmResolver;

/// 宿主（§7.3）：一份 `Engine` + 一份 [`WasmConfig`] + 一份实例账本 [`WasmRegistry`]。
///
/// 用 [`WasmHost::new`]（配置非法即 panic）或 [`WasmHost::try_new`]（回 `config.invalid`）构造；
/// 持有 `Rc<WasmHost>`，解析器 / 工厂 / `wasm` 服务插件都共享它。
#[derive(Debug)]
pub struct WasmHost {
    engine: Engine,
    config: WasmConfig,
    limits: WasmLimits,
    registry: WasmRegistry,
}

impl WasmHost {
    /// 按配置建宿主（§7.3 的签名）。配置非法时 panic；要可恢复的错用 [`WasmHost::try_new`]。
    pub fn new(config: WasmConfig) -> Rc<Self> {
        Self::try_new(config)
            .unwrap_or_else(|error| panic!("WasmHost::new rejected the config: {error}"))
    }

    /// 按配置建宿主，配置非法回 `config.invalid`（[`WasmConfig::validate`] + `Engine::new`）。
    pub fn try_new(config: WasmConfig) -> Result<Rc<Self>, CordisError> {
        config.validate()?;
        let limits = config.limits;
        let engine = build_engine(&limits)?;
        Ok(Rc::new(Self {
            engine,
            config,
            limits,
            registry: WasmRegistry::new(),
        }))
    }

    /// 共享的 `Engine`（一个宿主一份）。
    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    /// 宿主配置（限额 / auto_tick / label / dynamic_services）。
    pub fn config(&self) -> &WasmConfig {
        &self.config
    }

    /// 宿主限额（[`WasmConfig::limits`] 的抄本）。
    pub fn limits(&self) -> &WasmLimits {
        &self.limits
    }

    /// 实例账本的 `Rc` 共享句柄（观察面；`wasm` 服务提供的就是它）。
    pub fn registry(&self) -> WasmRegistry {
        self.registry.clone()
    }

    /// 手动推进 epoch（确定性宿主 / 测试的口径，§5.2）：`auto_tick = None` 时靠这个把墙钟预算推到期。
    ///
    /// 顺带当一个**可运行点**（§8.5 第 4 步）：把延后的 `fiber.restart()`（故障发生在「现在驱动会停住」
    /// 的入口时挂起来的那些）推一次 —— 只在确认本线程上没有 fiber 转移在飞时动手。
    pub fn advance_epoch(&self) {
        self.engine.increment_epoch();
        crate::adapter::pump_pending_restarts();
    }

    /// 建解析器（§7.3）：吃注入的 [`FileStore`] 与宿主契约 [`Contract`]。
    ///
    /// 返回的 [`WasmResolver`] 实现 `cordis_loader::resolve::PluginResolver`：先问内层原生解析器
    /// （[`WasmResolver::with_inner`] 挂），找不到且 name 是路径时走 Wasm 插件路径。
    pub fn resolver(
        self: &Rc<Self>,
        store: Rc<dyn FileStore>,
        contract: Rc<Contract>,
    ) -> Rc<WasmResolver> {
        Rc::new(WasmResolver::new(Rc::clone(self), store, contract))
    }

    /// 用现成的清单 + 组件 + 契约建一个工厂（§7.3）；不读字节，产物指纹为空（`None`）。
    ///
    /// 走完整加载流程（读清单 / 读字节 / 编译 / 加载前校验 / 算产物指纹）的入口是
    /// `WasmResolver::resolve`。
    pub fn factory(
        self: &Rc<Self>,
        manifest: Manifest,
        component: Component,
        contract: Rc<Contract>,
    ) -> Rc<dyn PluginFactory> {
        Rc::new(WasmPluginFactory::new(
            Rc::clone(self),
            manifest,
            component,
            contract,
            None,
        ))
    }

    /// `wasm` 服务插件（§7.3 / §10.3）：装上后提供 `wasm` 服务（[`crate::WASM_SERVICE`]），观察面就是
    /// [`WasmHost::registry`]。
    pub fn host_plugin(self: &Rc<Self>) -> WasmHostPlugin {
        WasmHostPlugin::new(Rc::clone(self))
    }
}
