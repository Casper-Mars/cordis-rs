//! 请求前同步闸门的适配器（P1-03 方案 §6.2 / D-P1-03-23 / U-P1-03-01）。
//!
//! `llm` 是 Provider 中立面，不认识会话侧；把 P1-02 的检查点策略（`before_model_request`）接到
//! `ctx.llm` 的闸门链上是本模块的事：[ `CheckpointGate` ] 实现 `llm::StreamGate`，
//! [ `LlmCheckpointPlugin` ] 把它挂进 `ctx.llm` 的闸门链（挂 `ctx.effect`；卸载即摘）。
//!
//! 闸门语义（fail-closed）：没有会话身份 ⇒ 放行；有会话身份但找不到会话（或 `sessions` 服务没挂）
//! ⇒ 放行（与上游「没会话就放行」同形）；找到会话 ⇒ 同步驱动
//! `session_checkpoint_policy::before_model_request`，`Ok(())` 才放行，`Err` 映射成 `LlmError`
//! （码沿用 dsh 的码名，如 `session.cancelled`，消息里保留码名、原错进 `cause`）原样上抛——
//! 适配器一次都不被调。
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

use crate::error::DshError;
use crate::llm::{GenerateRequest, LlmError, LlmFailure, LlmFailureCode, StreamGate, LLM};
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
            return Ok(());
        };
        let Some(session) = sessions.get(session_id) else {
            return Ok(());
        };
        let future = before_model_request(&self.ctx, &session, request.cancel.as_ref());
        match drive(future) {
            Ok(()) => Ok(()),
            Err(err) => Err(map_checkpoint_failure(err)),
        }
    }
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
/// 不外传、不叫执行器：`flush` 是阻塞 I/O，future 在有限次 poll 内必然落定；轮询上限挂死即 panic。
fn drive<F: Future>(future: F) -> F::Output {
    let waker = Waker::noop();
    let mut task = TaskContext::from_waker(waker);
    let mut future = pin!(future);
    for _ in 0..200_000 {
        if let Poll::Ready(value) = future.as_mut().poll(&mut task) {
            return value;
        }
    }
    panic!("the model-request checkpoint future did not settle within 200000 polls");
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
