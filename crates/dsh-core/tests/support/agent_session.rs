//! 夹具：造一个带头 `cwd` 的会话 + 投影注册表的最小装配（给 `sandbox_policy` 用例用；**不是测试目标**）。
//!
//! 口径（方案 §9.1）：`sandbox_policy` 的 B54–B62 只要三样东西 ——
//! 1. `ctx.sessionData`（内存 provider）+ `ctx.sessionProjections`（投影注册表，`sandboxMode` 的宿主）；
//! 2. 一个带头 `cwd` 的会话（`Session::from_data` 的独立会话：`append` 直接可用、零监听）；
//! 3. 往同一根上下文里装 `sandbox-policy` / `system-prompt` 插件的口子。
//!
//! **不装 `session-store`**（本模块的用例不需要生命周期与 `session/*` 事件）；需要 `prepare / enter /
//! announce` 的用例走 `support::runtime::setup_store`，不从这份夹具走。

#![allow(dead_code)]

use std::cell::RefCell;
use std::rc::Rc;

use cordis_core::{Context, CordisError, Fiber};
use dsh_core::sandbox_policy::{SandboxPolicyPlugin, SandboxPolicyService, SANDBOX_POLICY};
use dsh_core::session::{ConstructionMode, SessionHeaderMeta, SessionId};
use dsh_core::session_data::{SessionDataPlugin, SessionDataService, SESSION_DATA};
use dsh_core::session_projection::{
    SessionProjectionPlugin, SessionProjectionRegistry, SESSION_PROJECTIONS,
};
use dsh_core::session_store::Session;
use dsh_core::system_prompt::service::SystemPromptPlugin;
use serde_json::{json, Value};

use crate::support::runtime::block_on;

/// `sandbox_policy` 用例的最小装配：`sessionData` + `sessionProjections`，可再装策略 / 提示词插件。
pub struct PolicyHarness {
    /// 根上下文（服务键与 effect 都挂在这里）。
    pub root: Context,
    /// `ctx.sessionData`（造会话数据用）。
    pub data: Rc<SessionDataService>,
    /// `ctx.sessionProjections`（`sandboxMode` 投影注册表）。
    pub projections: Rc<SessionProjectionRegistry>,
    /// 装好的插件 fiber 句柄（测试期间保活；需要卸载时按需 `dispose`）。
    pub fibers: RefCell<Vec<Fiber>>,
}

/// 起一份最小装配：`session-data` → `session-projection`。
pub fn policy_harness() -> PolicyHarness {
    let root = Context::root();
    let data_fiber = root
        .plugin(SessionDataPlugin, Value::Null)
        .expect("load session-data plugin");
    block_on(data_fiber.await_settled()).expect("session-data plugin active");
    let data = root.get(&SESSION_DATA).expect("sessionData service");
    let projection_fiber = root
        .plugin(SessionProjectionPlugin, Value::Null)
        .expect("load session-projection plugin");
    block_on(projection_fiber.await_settled()).expect("session-projection plugin active");
    // `SESSION_PROJECTIONS` 是 `ServiceKey<Rc<SessionProjectionRegistry>>`：`get` 会再包一层 `Rc`。
    let projections = (*root
        .get(&SESSION_PROJECTIONS)
        .expect("sessionProjections service"))
    .clone();
    PolicyHarness {
        root,
        data,
        projections,
        fibers: RefCell::new(vec![data_fiber, projection_fiber]),
    }
}

impl PolicyHarness {
    /// 造一个独立会话（带头 `cwd`；`None` = 头里不写 `cwd`）：`append` 直接可用，零监听、零生命周期。
    pub fn session(&self, id: &str, cwd: Option<&str>) -> Rc<Session> {
        let session_id = SessionId::new(id).expect("session id");
        let meta = SessionHeaderMeta {
            cwd: cwd.map(str::to_owned),
            ..SessionHeaderMeta::default()
        };
        let data =
            block_on(self.data.create(&session_id, Some(meta))).expect("create session data");
        Session::from_data(data, ConstructionMode::Create).expect("session")
    }

    /// 把 `sandbox-policy` 插件装进根上下文（配置 = `config`；失败回原 `CordisError`）。
    pub fn load_policy(&self, config: Value) -> Result<Rc<SandboxPolicyService>, CordisError> {
        let fiber = self.root.plugin(SandboxPolicyPlugin, config)?;
        block_on(fiber.await_settled())?;
        self.fibers.borrow_mut().push(fiber);
        Ok(self
            .root
            .get(&SANDBOX_POLICY)
            .expect("sandboxPolicy service"))
    }

    /// 装 `system-prompt` 插件（`sandbox:policy` 段的宿主；配置取空对象）。
    pub fn load_system_prompt(&self) -> Result<(), CordisError> {
        let fiber = self.root.plugin(SystemPromptPlugin, json!({}))?;
        block_on(fiber.await_settled())?;
        self.fibers.borrow_mut().push(fiber);
        Ok(())
    }

    /// 读出 `sandboxMode` 投影的注册元数据（键 / 版本 / 是否活着）。
    pub fn sandbox_mode_registration(
        &self,
    ) -> Option<dsh_core::session_projection::ProjectionRegistration> {
        self.projections
            .diagnostics()
            .registrations
            .into_iter()
            .find(|registration| registration.key == "sandboxMode")
    }
}
