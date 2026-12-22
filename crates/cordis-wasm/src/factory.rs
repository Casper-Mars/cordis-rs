//! 插件工厂（§7.3 的 `WasmPluginFactory`）：`resolve` 期就该知道的事（清单 / 编译好的组件 / 契约 /
//! 产物指纹）钉在工厂里，等 `spawn` 时交给适配器。
//!
//! **本卡还没有 `Plugin` 适配器**（装不进内核，T4 的活）：[`PluginFactory::spawn`] 明确返回
//! `internal` 错误说明「适配器在 T4 接上」，不静默成功、不 panic。

use std::fmt;
use std::rc::Rc;

use cordis_core::{Context, CordisError, Fiber};
use cordis_loader::resolve::PluginFactory;
use serde_json::Value;
use wasmtime::component::Component;

use crate::adapter::WasmPlugin;
use crate::contract::Contract;
use crate::host::WasmHost;
use crate::manifest::Manifest;

/// Wasm 插件工厂（§7.3）：一次 `resolve` 的产物。
///
/// 钉着：这次读到的清单、编译好的组件、宿主契约与 `WasmHost`（共享 `Engine` 与注册表）。
/// 产物指纹由 `WasmResolver` 从组件字节算；经 [`WasmHost::factory`] 直接构造时没有字节面，
/// [`WasmPluginFactory::artifact`] 回 `None`。
pub struct WasmPluginFactory {
    host: Rc<WasmHost>,
    manifest: Manifest,
    component: Component,
    contract: Rc<Contract>,
    artifact: Option<String>,
}

impl WasmPluginFactory {
    /// 构造（`WasmResolver` 带产物指纹；[`WasmHost::factory`] 不带）。
    pub(crate) fn new(
        host: Rc<WasmHost>,
        manifest: Manifest,
        component: Component,
        contract: Rc<Contract>,
        artifact: Option<String>,
    ) -> Self {
        Self {
            host,
            manifest,
            component,
            contract,
            artifact,
        }
    }

    /// 这次 `resolve` 读到的清单。
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// 编译好的组件（`Component: Clone`，跨实例复用）。
    pub fn component(&self) -> &Component {
        &self.component
    }

    /// 这条工厂钉着的宿主契约。
    pub fn contract(&self) -> &Rc<Contract> {
        &self.contract
    }

    /// 建这条工厂的宿主（共享 `Engine` 与实例账本）。
    pub fn host(&self) -> &Rc<WasmHost> {
        &self.host
    }

    /// 产物指纹（组件字节的 [`crate::artifact_fingerprint`]）；没有字节面时 `None`。
    pub fn artifact(&self) -> Option<&str> {
        self.artifact.as_deref()
    }
}

impl fmt::Debug for WasmPluginFactory {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WasmPluginFactory")
            .field("manifest", &self.manifest)
            .field("artifact", &self.artifact)
            .field("contract_refs", &Rc::strong_count(&self.contract))
            .finish()
    }
}

impl PluginFactory for WasmPluginFactory {
    /// 装一个 Wasm 插件实例（§8.1 第 4 步）：`ctx.plugin(WasmPlugin, config)`。
    ///
    /// **实例化的全部活都在 `WasmPlugin::apply` 里**（建 `Store` / 实例化 / 四阶段 / 记端点
    /// effect），所以这里只是把适配器交给内核：解析期与激活期的错分得开——失败落到 fiber
    /// `Failed`（`fiber.error()` 可读），而不是让 `spawn` 自己报错。
    fn spawn(&self, ctx: &Context, config: Value) -> Result<Fiber, CordisError> {
        let plugin = WasmPlugin::new(
            Rc::clone(&self.host),
            self.manifest.clone(),
            self.component.clone(),
            Rc::clone(&self.contract),
            self.artifact.clone(),
        );
        ctx.plugin(plugin, config)
    }
}
