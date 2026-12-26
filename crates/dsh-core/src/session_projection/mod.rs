//! 投影接缝（P1-02 方案 §6.5 / §4.1 / D-P1-02-10）：`ctx.sessionProjections` 服务端注册表。
//!
//! - **服务端全做**：注册（按 key，挂 effect）/ 一致快照读 / meta / 卸载后读拒；
//! - **零内置定义**：本模块不注册任何投影键；
//! - **客户端面不做**（评审已定）：`wire` / `summary` 只在注册时接受并保形（诊断里能看见），读面不消费；
//! - 服务键 [`SESSION_PROJECTIONS`] = `sessionProjections`，由插件 [`SessionProjectionPlugin`] 提供；
//!   P1-03 / P1-05 / P1-06 注册自己的投影定义，不另造注册表。
//!
//! 诊断面见 [`ProjectionDiagnostics`]（§11）：每键注册元数据 + 活注册数 / 卸载数 / 读次数 / 读拒次数。
//! 判据：卸载 fiber 后活注册数回到 0。

pub mod registry;

use std::rc::Rc;

use cordis_core::{Context, CordisError, Disposer, LocalBoxFuture, Plugin, ServiceKey};
use serde_json::Value;

use crate::session_data::SESSION_DATA;

pub use registry::{
    ProjectionDefinition, ProjectionDiagnostics, ProjectionHandle, ProjectionRegistration,
    ProjectionSnapshot, ProjectionValue, SessionProjectionRegistry,
};

/// 服务键：`sessionProjections`（方案 §6.5 / §4.1）。
pub const SESSION_PROJECTIONS: ServiceKey<Rc<SessionProjectionRegistry>> =
    ServiceKey::new("sessionProjections");

/// `session-projection` 插件：提供 `ctx.sessionProjections`（零内置定义）。
///
/// 装载顺序：先 `SessionDataPlugin`（或 `PersistedSessionDataPlugin`，两者都提供 `sessionData`），
/// 再本插件。卸载时把整张表标成「已卸载」并释放所有活注册（之后读一律拒 `session.projection_removed`）。
#[derive(Debug, Clone, Copy, Default)]
pub struct SessionProjectionPlugin;

impl Plugin for SessionProjectionPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        "session-projection"
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let data = ctx.get(&SESSION_DATA).ok_or_else(|| {
                CordisError::new(
                    cordis_core::ErrorCode::PluginInvalid,
                    "session-projection requires the \"sessionData\" service: load the session-data plugin before the session-projection plugin",
                )
            })?;
            let registry = Rc::new(SessionProjectionRegistry::new((*data).clone()));
            let unlinking = Rc::clone(&registry);
            ctx.effect("session-projections.lifetime", move |_scope| {
                Ok(Disposer::from_fn(move || unlinking.unload()))
            })?;
            ctx.provide(SESSION_PROJECTIONS, Rc::new(registry))?;
            Ok(())
        })
    }
}
