//! 检查点策略（P1-02 方案 §6.5 / §7.5 / D-P1-02-11 / §11）：三个边界入口（模型请求 / 顶层工具 / pre-step）
//! = `ctx.sessions.flush(session)` + fail-closed + 计数。
//!
//! 对应上游 `@deepseek-ai/dsh-session-checkpoint-policy`：三个入口都是「先把已提交事件变持久，再放边界体
//! 开始」——
//!
//! - [`before_model_request`]：模型请求前（TS 的 `llm/stream` 接线点）；
//! - [`before_tool_dispatch`]：顶层工具落地前（TS 的 `tools/execute` 接线点）；
//! - [`before_step`]：每步开始前（TS 的 `agent/pre-step` 接线点）。
//!
//! **三处接线点本身不在本模块**（D-P1-02-11：那三个 hook 现在还不存在）：接线归 P1-03 / P1-05 / P1-06 落地时
//! 注册，它们只调用这三个入口。入口的形状与 TS 同形：
//!
//! 1. 取消检查（已取消 → 一次存储访问都不发生，`session.cancelled`）；
//! 2. `ctx.sessions.flush(session)`（排空 + fsync，见 [`crate::session_store::SessionsService::flush`]）；
//! 3. 取消复查（flush 期间被取消 → 仍然不放行）；
//! 4. **fail-closed**：上面任何一步失败都回 `Err`（flush 的原错原样上抛）——调用方**不得**进边界体
//!    （模型请求 / 工具体 / 下一步）；只有 `Ok(())` 才放行；
//! 5. 计数（§11）：次数 / 失败 / 最后错误，见 [`CheckpointDiagnostics`]。
//!
//! 计数挂在 `ctx.sessionCheckpointPolicy` 服务上（[`SESSION_CHECKPOINT_POLICY`]，由
//! [`CheckpointPolicyPlugin`] 提供）：三个自由函数按 `ctx` 取服务再委派；**服务没挂 → 拒**
//! （没法记计数也没法保证 flush，按 fail-closed 处理）。

use std::cell::{Cell, RefCell};
use std::fmt;
use std::rc::Rc;

use cordis_core::{Context, CordisError, LocalBoxFuture, Plugin, ServiceKey};
use serde_json::Value;

use crate::cancel::CancelToken;
use crate::error::{DshError, ErrorCode};
use crate::session_persistence::check_cancel;
use crate::session_store::{Session, SESSIONS};

/// 服务键：`sessionCheckpointPolicy`（P1-02 / T7 定形）。
pub const SESSION_CHECKPOINT_POLICY: ServiceKey<CheckpointPolicy> =
    ServiceKey::new("sessionCheckpointPolicy");

/// 检查点计数（§11）：次数 / 失败 / 最后错误。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckpointDiagnostics {
    /// 三个入口的调用总次数（含失败与取消）。
    pub calls: usize,
    /// 入口回 `Err` 的次数（含取消：这一次没能把已提交事件变持久）。
    pub failures: usize,
    /// 最后一次失败的错（原样保存；没有失败时 `None`）。
    pub last_error: Option<DshError>,
}

/// 检查点策略（`ctx.sessionCheckpointPolicy`）：三个边界入口 + 计数（§6.5 / §11）。
///
/// 三个入口行为一致（`ctx.sessions.flush` → 取消复查 → 计数）；分成三个名字是为了让调用方（P1-03 /
/// P1-05 / P1-06 的三处接线点）在调用点自证是哪个边界，也方便以后按边界分流。
#[derive(Default)]
pub struct CheckpointPolicy {
    calls: Rc<Cell<usize>>,
    failures: Rc<Cell<usize>>,
    last_error: Rc<RefCell<Option<DshError>>>,
}

impl fmt::Debug for CheckpointPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CheckpointPolicy")
            .field("calls", &self.calls.get())
            .field("failures", &self.failures.get())
            .finish()
    }
}

impl CheckpointPolicy {
    /// 造一份策略（计数从 0 起）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 计数快照（§11）。
    pub fn diagnostics(&self) -> CheckpointDiagnostics {
        CheckpointDiagnostics {
            calls: self.calls.get(),
            failures: self.failures.get(),
            last_error: self.last_error.borrow().clone(),
        }
    }

    /// 模型请求前的检查点：`ctx.sessions.flush` 成功才放行（下游适配器在 `Ok` 之后才开始请求）。
    pub fn before_model_request(
        &self,
        ctx: &Context,
        session: &Rc<Session>,
        cancel: Option<&CancelToken>,
    ) -> LocalBoxFuture<'static, Result<(), DshError>> {
        self.checkpoint(ctx, session, cancel)
    }

    /// 顶层工具落地前的检查点：`ctx.sessions.flush` 成功才放行（工具体在 `Ok` 之后才落地）。
    pub fn before_tool_dispatch(
        &self,
        ctx: &Context,
        session: &Rc<Session>,
        cancel: Option<&CancelToken>,
    ) -> LocalBoxFuture<'static, Result<(), DshError>> {
        self.checkpoint(ctx, session, cancel)
    }

    /// 每步开始前的检查点：`ctx.sessions.flush` 成功才放行。
    pub fn before_step(
        &self,
        ctx: &Context,
        session: &Rc<Session>,
        cancel: Option<&CancelToken>,
    ) -> LocalBoxFuture<'static, Result<(), DshError>> {
        self.checkpoint(ctx, session, cancel)
    }

    fn checkpoint(
        &self,
        ctx: &Context,
        session: &Rc<Session>,
        cancel: Option<&CancelToken>,
    ) -> LocalBoxFuture<'static, Result<(), DshError>> {
        let calls = Rc::clone(&self.calls);
        let failures = Rc::clone(&self.failures);
        let last_error = Rc::clone(&self.last_error);
        let ctx = ctx.clone();
        let session = Rc::clone(session);
        let cancel = cancel.cloned();
        Box::pin(async move {
            calls.set(calls.get() + 1);
            let outcome = checkpoint_once(&ctx, &session, cancel.as_ref()).await;
            if let Err(err) = &outcome {
                failures.set(failures.get() + 1);
                *last_error.borrow_mut() = Some(err.clone());
            }
            outcome
        })
    }
}

/// 一次检查点：取消检查 → `ctx.sessions.flush(session)` → 取消复查。任何一步失败都上抛（fail-closed）。
async fn checkpoint_once(
    ctx: &Context,
    session: &Rc<Session>,
    cancel: Option<&CancelToken>,
) -> Result<(), DshError> {
    let id = session.id().clone();
    // 已取消 → 一次存储访问都不发生（§6.1）。
    check_cancel(cancel, "checkpoint", &id)?;
    let Some(sessions) = ctx.get(&SESSIONS) else {
        return Err(DshError::new(
            ErrorCode::DataUnavailable,
            format!(
                "session \"{id}\" checkpoint is not available: the \"sessions\" service is not mounted; refusing to start the boundary (fail-closed)"
            ),
        ));
    };
    // flush：排空已提交事件 + fsync；失败原样上抛 —— 边界体不得开始。
    sessions.flush(session).await?;
    // flush 期间被取消 → 同样不放行。
    check_cancel(cancel, "checkpoint", &id)
}

/// 取 `ctx` 上的检查点策略；没挂就回 fail-closed 的错（没法记计数，也没法保证 flush）。
fn policy_for(ctx: &Context, session: &Rc<Session>) -> Result<Rc<CheckpointPolicy>, DshError> {
    ctx.get(&SESSION_CHECKPOINT_POLICY).ok_or_else(|| {
        let id = session.id();
        DshError::new(
            ErrorCode::DataUnavailable,
            format!(
                "session \"{id}\" checkpoint is not available: the \"sessionCheckpointPolicy\" service is not mounted (load the session-checkpoint-policy plugin); refusing to start the boundary (fail-closed)"
            ),
        )
    })
}

/// 边界入口：模型请求前（`llm/stream` 的接线由 P1-03 落地时注册）。
///
/// 取 `ctx` 上的 `sessionCheckpointPolicy` 服务再委派给
/// [`CheckpointPolicy::before_model_request`]；服务没挂 → 拒（fail-closed）。
pub fn before_model_request(
    ctx: &Context,
    session: &Rc<Session>,
    cancel: Option<&CancelToken>,
) -> LocalBoxFuture<'static, Result<(), DshError>> {
    match policy_for(ctx, session) {
        Ok(policy) => policy.before_model_request(ctx, session, cancel),
        Err(err) => Box::pin(async move { Err(err) }),
    }
}

/// 边界入口：顶层工具落地前（`tools/execute` 的接线由 P1-05 落地时注册）。
///
/// 取 `ctx` 上的 `sessionCheckpointPolicy` 服务再委派给
/// [`CheckpointPolicy::before_tool_dispatch`]；服务没挂 → 拒（fail-closed）。
pub fn before_tool_dispatch(
    ctx: &Context,
    session: &Rc<Session>,
    cancel: Option<&CancelToken>,
) -> LocalBoxFuture<'static, Result<(), DshError>> {
    match policy_for(ctx, session) {
        Ok(policy) => policy.before_tool_dispatch(ctx, session, cancel),
        Err(err) => Box::pin(async move { Err(err) }),
    }
}

/// 边界入口：每步开始前（`agent/pre-step` 的接线由 P1-06 落地时注册）。
///
/// 取 `ctx` 上的 `sessionCheckpointPolicy` 服务再委派给 [`CheckpointPolicy::before_step`]；
/// 服务没挂 → 拒（fail-closed）。
pub fn before_step(
    ctx: &Context,
    session: &Rc<Session>,
    cancel: Option<&CancelToken>,
) -> LocalBoxFuture<'static, Result<(), DshError>> {
    match policy_for(ctx, session) {
        Ok(policy) => policy.before_step(ctx, session, cancel),
        Err(err) => Box::pin(async move { Err(err) }),
    }
}

/// `session-checkpoint-policy` 插件：提供 `ctx.sessionCheckpointPolicy`（三个边界入口 + 计数）。
///
/// 三处接线点（`llm/stream` / `tools/execute` / `agent/pre-step`）的注册归 P1-03 / P1-05 / P1-06
/// （D-P1-02-11：现在去造那三个 hook 会替下游定契约）。
#[derive(Debug, Clone, Copy, Default)]
pub struct CheckpointPolicyPlugin;

impl Plugin for CheckpointPolicyPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        "session-checkpoint-policy"
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            ctx.provide(SESSION_CHECKPOINT_POLICY, Rc::new(CheckpointPolicy::new()))?;
            Ok(())
        })
    }
}
