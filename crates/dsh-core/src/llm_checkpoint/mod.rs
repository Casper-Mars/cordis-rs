//! 请求前同步闸门的适配器（P1-03 方案 §6.2 / D-P1-03-23 / U-P1-03-01）。
//!
//! `llm` 是 Provider 中立面，不认识会话侧；把 P1-02 的检查点策略（`before_model_request`）接到
//! `ctx.llm` 的闸门链上是本模块的事：[ `CheckpointGate` ] 实现 `llm::StreamGate`，
//! [ `LlmCheckpointPlugin` ] 把它挂进 `ctx.llm` 的闸门链（挂 `ctx.effect`；卸载即摘）。
//!
//! 闸门语义（fail-closed）：没有会话身份 ⇒ 放行；有会话身份但找不到会话 ⇒ 放行（与上游「没会话就
//! 放行」同形）；有会话身份但 `sessions` 服务没挂 ⇒ **拒绝**（fail-closed，码沿用 dsh 的
//! `session.data_unavailable`——与 P1-02 的 `before_model_request` 在 sessions 缺席时同一口径，
//! 不静默放行）；找到会话 ⇒ 同步驱动 `session_checkpoint_policy::before_model_request`，`Ok(())`
//! 才放行，`Err` 映射成 `LlmError`（码沿用 dsh 的码名，如 `session.cancelled`，消息里保留码名、
//! 原错进 `cause`）原样上抛——适配器一次都不被调。
//!
//! 那个 future 的同步驱动是本模块的**私有**函数（照 `crates/dsh-core/tests/support/runtime.rs` 的
//! noop-waker 轮询写法；不外传、不改 `stream` 的同步签名、不叫执行器）——`cordis-core` 没有导出
//! 等价的同步驱动入口（只 re-export `LocalBoxFuture`）。

// `StreamGate::before_request` 回 `Result<(), LlmError>`（方案 §6.2 的端口形状）；`LlmError` 的大小
// 由方案 §5.3 的失败事实形状决定（不包 `Box` 改形），例外就近关在本模块。
#![allow(clippy::result_large_err)]

use std::fmt;
use std::future::Future;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::{Context, CordisError, Disposer, LocalBoxFuture, Plugin};
use serde_json::Value;

use crate::error::{DshError, ErrorCode};
use crate::llm::{GenerateRequest, LlmError, LlmFailure, LlmFailureCode, StreamGate, LLM};
use crate::session::SessionId;
use crate::session_checkpoint_policy::before_model_request;
use crate::session_store::SESSIONS;

/// 检查点闸门：实现 `llm::StreamGate`，调 P1-02 的 `before_model_request`（fail-closed）。
#[derive(Clone)]
pub struct CheckpointGate {
    ctx: Context,
}

impl CheckpointGate {
    /// 用给定上下文造一条闸门（挂到 `ctx.llm` 的链上时由插件调）。
    pub fn new(ctx: Context) -> Self {
        CheckpointGate { ctx }
    }
}

impl fmt::Debug for CheckpointGate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CheckpointGate").finish_non_exhaustive()
    }
}

impl StreamGate for CheckpointGate {
    fn before_request(&self, request: &GenerateRequest) -> Result<(), LlmError> {
        let Some(session_id) = &request.session_id else {
            return Ok(());
        };
        let Some(sessions) = self.ctx.get(&SESSIONS) else {
            // 带会话身份却拿不到 sessions 服务：不放行（fail-closed；与 P1-02 的
            // `before_model_request` 在 sessions 缺席时回 `session.data_unavailable` 同一口径）。
            return Err(missing_sessions_error(session_id));
        };
        let Some(session) = sessions.get(session_id) else {
            return Ok(());
        };
        let future = before_model_request(&self.ctx, &session, request.cancel.as_ref());
        match drive(future) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(err)) => Err(map_checkpoint_failure(err)),
            Err(err) => Err(err),
        }
    }
}

/// `ctx.sessions` 服务没挂时带会话身份的拒绝：码沿用 dsh 的 `session.data_unavailable`，
/// 消息里保留码名并点名缺席的服务（fail-closed，不静默放行）。
fn missing_sessions_error(session_id: &SessionId) -> LlmError {
    let code_name = ErrorCode::DataUnavailable.as_str().to_string();
    let message = format!(
        "{code_name}: session \"{session_id}\" checkpoint is not available: the \"sessions\" service is not mounted; refusing to start the model request (fail-closed)"
    );
    LlmError::new(LlmFailure::new(message, LlmFailureCode::Custom(code_name)))
}

/// `DshError` → `LlmError`：不改成模型码（码沿用 dsh 的码名），消息里保留码名，原错进 `cause`。
fn map_checkpoint_failure(err: DshError) -> LlmError {
    let code_name = err.code().as_str().to_string();
    let text = err.to_string();
    LlmError::new(LlmFailure::new(
        text.clone(),
        LlmFailureCode::Custom(code_name),
    ))
    .with_cause(text)
}

/// 同步驱动一个 `LocalBoxFuture`：本模块私有的 noop-waker 轮询（与 `tests/support/runtime.rs` 同写法）。
///
/// **前提**：`before_model_request` 的 future 里只有取消检查与 `ctx.sessions.flush`（阻塞 I/O 的
/// 排空与 fsync，不依赖 waker 唤醒的异步等待），因此有限次 poll 内必然落定。poll 预算（`POLL_BUDGET`
/// 次）耗尽回 `Err`（`INVALID_CONFIG`，消息写明 poll 预算耗尽）——**不 panic**：本函数挂在
/// `LlmRuntime::stream` 的公开路径上。不外传、不叫执行器。
fn drive<F: Future>(future: F) -> Result<F::Output, LlmError> {
    const POLL_BUDGET: usize = 200_000;
    let waker = Waker::noop();
    let mut task = TaskContext::from_waker(waker);
    let mut future = pin!(future);
    for _ in 0..POLL_BUDGET {
        if let Poll::Ready(value) = future.as_mut().poll(&mut task) {
            return Ok(value);
        }
    }
    Err(LlmError::new(LlmFailure::new(
        format!(
            "the model-request checkpoint future did not settle within {POLL_BUDGET} polls: poll budget exhausted"
        ),
        LlmFailureCode::InvalidConfig,
    )))
}

/// `llm-checkpoint` 插件：把 [`CheckpointGate`] 挂到 `ctx.llm` 的闸门链上（挂 `ctx.effect`；卸载即摘）。
///
/// 装载顺序：先 `LlmServicePlugin`（提供 `llm` 服务），再本插件；没挂 `sessionCheckpointPolicy` 时
/// `before_model_request` 自己就 fail-closed（那是 P1-02 的口径，本插件不替它兜）。
#[derive(Debug, Clone, Copy, Default)]
pub struct LlmCheckpointPlugin;

impl Plugin for LlmCheckpointPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        "llm-checkpoint"
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let llm = ctx.get(&LLM).ok_or_else(|| {
                CordisError::new(
                    cordis_core::ErrorCode::PluginInvalid,
                    "llm-checkpoint requires the \"llm\" service: load the llm plugin before the llm-checkpoint plugin",
                )
            })?;
            let gate_ctx = ctx.clone();
            ctx.effect("llm-checkpoint.gate", move |_scope| {
                let registration =
                    llm.on_stream_preflight(Rc::new(CheckpointGate::new(gate_ctx.clone())));
                Ok(Disposer::from_fn(move || registration.dispose()))
            })?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::Pin;
    use std::task::{Context as TaskContext, Poll};

    use super::drive;
    use crate::llm::LlmFailureCode;

    /// 永不落定的 future（模拟 poll 预算耗尽）。
    struct NeverReady;

    impl Future for NeverReady {
        type Output = ();

        fn poll(self: Pin<&mut Self>, _task: &mut TaskContext<'_>) -> Poll<()> {
            Poll::Pending
        }
    }

    /// poll 预算耗尽回 `Err`（`INVALID_CONFIG`，消息写明 poll 预算耗尽），不从公开路径 panic 穿出。
    #[test]
    fn drive_reports_poll_budget_exhaustion_instead_of_panicking() {
        let err =
            drive(NeverReady).expect_err("a future that never settles exhausts the poll budget");
        assert_eq!(err.code(), &LlmFailureCode::InvalidConfig);
        assert!(
            err.message().contains("poll budget exhausted"),
            "the message names the exhausted poll budget: {}",
            err.message()
        );
    }
}
