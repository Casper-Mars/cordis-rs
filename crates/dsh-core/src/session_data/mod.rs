//! 会话数据层（方案 §5.8 / §6.4 / §6.7；对应 TS `@deepseek-ai/dsh-session-data`）。
//!
//! - [`mod@data`]：只读 / 可写视图 trait、内存 provider（`ctx.sessionData`）、状态表的公开面；
//! - [`mod@array`]：内存数组实现（`ArraySessionData` + 只读转发视图）；
//! - [`mod@state`]：状态表（定义注册按 key 计代、每数据每键单元格、转移失败停在原位）。
//!
//! 服务键 [`SESSION_DATA`] 由 [`SessionDataPlugin`] 用 `ctx.provide` 提供（§6.1）；插件卸载后
//! 服务从服务表消失（`ctx.service("sessionData")` 读不到）并把所有活代冻结。
//!
//! **本单元没有自己的持久化后端实现**：没装后端时 `open` 一律拒（`session.data_unavailable`，
//! 消息点名 P1-02），内存数据的 `fork` 也一律拒（分叉种子在持久化数据层）；装后端走
//! [`SessionDataService::with_persistence`]（P1-02 / T1 的加性改造），`create` / `open` 的取消与选项走
//! [`SessionDataCreateOptions`] / [`SessionDataOpenOptions`]。

pub mod array;
pub mod data;
pub mod state;

use std::rc::Rc;

use cordis_core::{Context, CordisError, Disposer, LocalBoxFuture, Plugin};
use serde_json::Value;

pub use array::ArraySessionData;
pub use data::{
    read_state, MemorySessionDataService, OpenMode, ReadonlySessionData, SessionData,
    SessionDataCreateOptions, SessionDataOpenOptions, SessionDataService, SESSION_DATA,
};
pub use state::{
    SessionStateDefinition, StateEntry, StateFailure, StateHandle, StateMeta, StateSnapshot,
};

/// `sessionData` 插件：提供内存 provider 的 `ctx.sessionData` 服务（§6.1 / §6.4）。
///
/// 插件卸载时服务从服务表消失、所有活代冻结（`create` / `open` 在任何存储访问之前拒）。
#[derive(Debug, Clone, Copy, Default)]
pub struct SessionDataPlugin;

impl Plugin for SessionDataPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        "session-data"
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let service = SessionDataService::new();
            let expire = service.clone();
            ctx.effect("sessionData.lifetime", move |_scope| {
                Ok(Disposer::from_fn(move || expire.expire()))
            })?;
            ctx.provide(SESSION_DATA, Rc::new(service))?;
            Ok(())
        })
    }
}
