//! 插件工厂（§7.3 的 `WasmPluginFactory`）：`resolve` 期就该知道的事（清单 / 编译好的组件 / 契约 /
//! 产物指纹）钉在工厂里，等 `spawn` 时交给适配器。
//!
//! **本卡还没有 `Plugin` 适配器**（装不进内核，T4 的活）：[`PluginFactory::spawn`] 明确返回
//! `internal` 错误说明「适配器在 T4 接上」，不静默成功、不 panic。

use std::fmt;
use std::rc::Rc;

use cordis_core::{Context, CordisError, ErrorCode, Fiber};
use cordis_loader::resolve::PluginFactory;
use serde_json::Value;
use wasmtime::component::Component;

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
    /// **本卡没有 `Plugin` 适配器**：`spawn` 返回 `internal` 错误并说明原因（不装进内核）。
    ///
    /// 适配器（`WasmPlugin`：四阶段 / 桥接 / 故障）由 T4 接上；那之前任何 `spawn` 都不该被当成
    /// 装上了插件——所以这里是**显式失败**，不是 `Ok` 一个空 fiber。
    fn spawn(&self, _ctx: &Context, _config: Value) -> Result<Fiber, CordisError> {
        Err(CordisError::new(
            ErrorCode::Internal,
            format!(
                "plugin `{}`: the Wasm Plugin adapter is not wired in this milestone (cordis-wasm T3 exposes the factory only; T4 wires WasmPlugin)",
                self.manifest.name
            ),
        ))
    }
}
