//! JSONL 持久化插件（§6.3）：`sessionPersistence` 的提供方 + live 路由三监听 + 卸载收尾。
//!
//! 装载形状（§6.3 / §7.1）：握着一个 `JsonlSessionPersistence`（缺省 `std::fs` store；可注入替身）：
//! 1. `apply`：挂日志门面 → `provide(SESSION_PERSISTENCE)` → 注册三个监听：
//!    `session/event`（逐事件 append、不 fsync）、`session/flush`（排空 + fsync）、
//!    `session/disposed`（排空 + close）；
//! 2. 卸载：**先摘监听、再关句柄**（同一 fiber 的 effect 逆序清理：收尾 effect 先注册、监听后注册）。
//!
//! 前置：三个监听要 `sessions` 服务（`session-store` 插件装好之后才能注册），所以本插件在
//! `session-store` 之后装 —— `apply` 里 `on_session_*` 拿不到服务会回 `plugin.invalid`（不静默少挂监听）。
//! 只读面（`create` / `open` / `stat` / `list` / `reserve_deletion`）不依赖 `sessions`。

use std::fmt;
use std::rc::Rc;

use cordis_core::{Context, CordisError, Disposer, LocalBoxFuture, Logger, Plugin};
use serde_json::Value;

use crate::session_persistence::{SessionPersistence, SESSION_PERSISTENCE};
use crate::session_store::{on_session_disposed, on_session_event, on_session_flush};

use super::backend::{JsonlConfig, JsonlSessionPersistence};
use super::JsonlFileStore;

/// 插件名（进插件身份、fiber 名与日志门面名）。
pub const JSONL_PERSISTENCE_PLUGIN_NAME: &str = "session-persistence-jsonl";

/// JSONL 持久化插件（§6.3）：`provide(SESSION_PERSISTENCE)` + 注册三个 live 监听 + 卸载时先摘监听再关句柄。
///
/// 配置（`JsonlConfig`）在构造时给（`JsonlSessionPersistencePlugin::new`）：`root` + `compression`；
/// 要注入 `JsonlFileStore` 用 [`JsonlSessionPersistencePlugin::with_store`]。`Plugin::Config` 留作
/// `Value`（不使用），与其它 dsh 插件同一个形态。
#[derive(Clone)]
pub struct JsonlSessionPersistencePlugin {
    backend: Rc<JsonlSessionPersistence>,
}

impl fmt::Debug for JsonlSessionPersistencePlugin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JsonlSessionPersistencePlugin")
            .field("backend", &self.backend)
            .finish()
    }
}

impl JsonlSessionPersistencePlugin {
    /// 用缺省的 `std::fs` store 造插件（`StdJsonlFileStore`）。
    pub fn new(config: JsonlConfig) -> Self {
        Self {
            backend: Rc::new(JsonlSessionPersistence::new(config)),
        }
    }

    /// 注入一个 `JsonlFileStore`（测试替身 / 别的落盘实现；与 `JsonlSessionPersistence::with_store` 同义）。
    pub fn with_store(config: JsonlConfig, store: Rc<dyn JsonlFileStore>) -> Self {
        Self {
            backend: Rc::new(JsonlSessionPersistence::with_store(config, store)),
        }
    }

    /// 这个插件握着的后端（用例 / 同进程的其它提供方要用同一个实例时取它）。
    pub fn backend(&self) -> Rc<JsonlSessionPersistence> {
        Rc::clone(&self.backend)
    }
}

impl Plugin for JsonlSessionPersistencePlugin {
    type Config = Value;

    fn name(&self) -> &str {
        JSONL_PERSISTENCE_PLUGIN_NAME
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let logger = ctx.logger(JSONL_PERSISTENCE_PLUGIN_NAME);
            let backend = Rc::clone(&self.backend);
            backend.attach_logger(logger.clone());
            let persist = Rc::clone(&backend) as Rc<dyn SessionPersistence>;
            ctx.provide(SESSION_PERSISTENCE, Rc::new(persist))?;
            install_live_routing(&ctx, &backend, &logger)?;
            Ok(())
        })
    }
}

/// 注册三个 live 监听 + 关句柄的收尾（同一个 fiber：逆序清理 → 监听先摘、句柄后关，§6.3）。
fn install_live_routing(
    ctx: &Context,
    backend: &Rc<JsonlSessionPersistence>,
    logger: &Logger,
) -> Result<(), CordisError> {
    if ctx.get(&crate::session_store::SESSIONS).is_none() {
        return Err(CordisError::new(
            cordis_core::ErrorCode::PluginInvalid,
            "session-persistence-jsonl requires the \"sessions\" service: load the session-store plugin before the session-persistence-jsonl plugin",
        ));
    }
    // 收尾 effect 先注册（逆序清理时它最后跑：那时监听已经摘掉，不会再有新事件进来）。
    let closing = Rc::clone(backend);
    let close_logger = logger.clone();
    ctx.effect("session-persistence-jsonl.teardown", move |_scope| {
        Ok(Disposer::from_fn(move || {
            if let Err(error) = closing.close_all_handles() {
                close_logger.warn(format!(
                    "session-persistence-jsonl: closing open handles on unload failed: {error}"
                ));
            }
        }))
    })?;
    // session/event：逐事件 append（不 fsync）；写失败由句柄记闩并 warn 一次（监听本身不报错）。
    let routing = Rc::clone(backend);
    on_session_event(ctx, move |session, event| {
        routing.route_live_event(session.id(), event);
        Ok(())
    })?;
    // session/flush：排空 + fsync；失败原样上抛（ctx.sessions.flush 把它交给调用方）。
    let flushing = Rc::clone(backend);
    on_session_flush(ctx, move |session| {
        let backend = Rc::clone(&flushing);
        let id = session.id().clone();
        Box::pin(async move { backend.flush_session(&id) })
    })?;
    // session/disposed：排空 + close；失败只记 warn（§11：收尾失败 warn + 路径 + 原错）。
    let disposing = Rc::clone(backend);
    let dispose_logger = logger.clone();
    on_session_disposed(ctx, move |session| {
        if let Err(error) = disposing.close_session(session.id()) {
            dispose_logger.warn(format!(
                "session-persistence-jsonl: final drain for session \"{}\" failed: {error}",
                session.id()
            ));
        }
        Ok(())
    })?;
    Ok(())
}
