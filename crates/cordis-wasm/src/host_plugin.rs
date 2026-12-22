//! `wasm` 服务插件（§7.3 / §10.3）：提供一个叫 `wasm` 的服务，观察面是实例账本快照。
//!
//! 观察面（§10.3）：服务名 `wasm`，由 [`WasmHostPlugin`] 提供；查到的类型是 [`WasmRegistry`]，
//! 方法 `snapshot` / `find` / `count` 见 §6.2 / §10.3。不记时间戳、没有 Prometheus 指标
//! （这是库，不是服务）；宿主要指标自己写 exporter。

use std::rc::Rc;

use cordis_core::{Context, CordisError, LocalBoxFuture, Plugin, ServiceKey};
use serde_json::Value;

use crate::host::WasmHost;
use crate::registry::WasmRegistry;

/// `wasm` 服务名（观察面；§10.3）：`ctx.service("wasm")` 查到的就是 [`WasmRegistry`]。
pub const WASM_SERVICE: &str = "wasm";

/// `wasm` 服务插件的名字（进 fiber 名）。
pub const PLUGIN_NAME: &str = "wasm";

/// `wasm` 服务插件（§7.3 的 `WasmHostPlugin`）：`apply` 里把实例账本作为 `wasm` 服务提供出去。
///
/// 用 [`WasmHost::host_plugin`] 构造；装上后 `wasm` 服务随 fiber 生命周期退役（`provide` 自己就是
/// 一条 effect）。
#[derive(Debug)]
pub struct WasmHostPlugin {
    host: Rc<WasmHost>,
}

impl WasmHostPlugin {
    /// 构造（[`WasmHost::host_plugin`] 的落点）。
    pub(crate) fn new(host: Rc<WasmHost>) -> Self {
        Self { host }
    }

    /// 它挂着的宿主。
    pub fn host(&self) -> &Rc<WasmHost> {
        &self.host
    }

    /// 它将要提供的账本（与 [`WasmHost::registry`] 是同一份）。
    pub fn registry(&self) -> WasmRegistry {
        self.host.registry()
    }
}

impl Plugin for WasmHostPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            // `provide` 自己就是一条 effect：随本 fiber 卸载 / dispose 退役（§10.3）。
            ctx.provide(
                ServiceKey::<WasmRegistry>::new(WASM_SERVICE),
                Rc::new(self.host.registry()),
            )?;
            Ok(())
        })
    }
}
