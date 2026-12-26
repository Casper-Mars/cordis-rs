//! 持久 SessionData 插件（§6.4）：`sessionPersistence` 在场时提供带后端的 `ctx.sessionData`。
//!
//! 装载顺序：先装一个提供 `sessionPersistence` 的插件（`JsonlSessionPersistencePlugin`），再装本插件
//! （构造时注入那个 `Rc<dyn SessionPersistence>`），最后装 `session-store`（它要读 `ctx.sessionData` 注册三个
//! 状态定义）。卸下本插件时 `sessionData` 从服务表消失、所有活代冻结（与
//! [`crate::session_data::SessionDataPlugin`] 同一条 lifetime effect）。

use std::fmt;
use std::rc::Rc;

use cordis_core::{Context, CordisError, Disposer, LocalBoxFuture, Plugin};
use serde_json::Value;

use crate::session_data::{SessionDataService, SESSION_DATA};
use crate::session_persistence::SessionPersistence;

/// 插件名（进插件身份、fiber 名）。
pub const PERSISTED_SESSION_DATA_PLUGIN_NAME: &str = "session-data-persisted";

/// 持久 SessionData 插件（§6.4）：提供 `ctx.sessionData` = 装了注入后端的 `SessionDataService`。
///
/// 配置不使用（`Value::Null`）；后端在构造时注入（[`PersistedSessionDataPlugin::new`]）。
#[derive(Clone)]
pub struct PersistedSessionDataPlugin {
    persistence: Rc<dyn SessionPersistence>,
}

impl fmt::Debug for PersistedSessionDataPlugin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PersistedSessionDataPlugin")
            .field("injected_persistence", &true)
            .finish()
    }
}

impl PersistedSessionDataPlugin {
    /// 用注入的后端造插件（通常是 `JsonlSessionPersistencePlugin::backend()`）。
    pub fn new(persistence: Rc<dyn SessionPersistence>) -> Self {
        Self { persistence }
    }
}

impl Plugin for PersistedSessionDataPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        PERSISTED_SESSION_DATA_PLUGIN_NAME
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let service = SessionDataService::new().with_persistence(Rc::clone(&self.persistence));
            let expire = service.clone();
            ctx.effect("sessionData.lifetime", move |_scope| {
                Ok(Disposer::from_fn(move || expire.expire()))
            })?;
            ctx.provide(SESSION_DATA, Rc::new(service))?;
            Ok(())
        })
    }
}
