//! 检查点接线（方案 §6.10 / D-P1-05-10；账本 P105-B30；需求 §3 契约 3 的 `tools/execute` 接线点）。
//!
//! [`ToolsCheckpointPlugin`] 注册一个 `tools/execute` **包裹层**（注册序在最后：终端就是跑体，包裹层
//! 越靠后越贴近体 ⇒ 别的包裹层看到的结果已经过检查点）：顶层调用（有会话、无父执行）在体落地**前**
//! 驱动 P1-02 的 [`before_tool_dispatch`]（= 取消检查 → `ctx.sessions.flush` → 取消复查，fail-closed）。
//!
//! | 条件 | 行为 |
//! |---|---|
//! | 无会话（`exec.session` 为 `None`）或嵌套（`parent` 有值） | 直接 `next()`（上游 `exec.agent === undefined \|\| exec.parent !== undefined`） |
//! | `before_tool_dispatch` 回 `Ok(())` | `next()`（体落地） |
//! | 回 `Err(session.cancelled)` | `ABORTED_BEFORE_DISPATCH` 结果（上游同一处的 `abortedBeforeDispatchResult`）—— **体零调用** |
//! | 回其它 `Err` | 失败结果：消息 = `DshError` 的文案，`info = {name: "SessionError", code: <dsh 码名>}` —— **体零调用**（fail-closed） |
//!
//! `before_tool_dispatch` 回的是 `LocalBoxFuture`，而 `tools/execute` 的包裹层是 async；这个 future 里
//! 只有取消检查与 `ctx.sessions.flush`（阻塞 I/O 的排空与 fsync，不依赖 waker 唤醒的异步等待），所以
//! 本模块用与 `llm_checkpoint` 同写法的**私有**同步驱动（`Waker::noop` + 轮询预算）。驱动失败（轮询预算
//! 耗尽）⇒ 失败结果（`ToolFault::Invariant` 的消息），**不落 panic**：本函数挂在公开路径上。
//!
//! **不挂在 `tools` 服务上**（D-P1-05-10）：检查点是跨单元接线（P1-02），没装 P1-02 的插件时不能把所有
//! 工具调用都 fail-closed 拒掉 —— 所以它是独立插件，装不装由装配方决定；没装 `sessionCheckpointPolicy`
//! 时 `before_tool_dispatch` 自己就 fail-closed（那是 P1-02 的口径，本插件不替它兜）。

use std::future::Future;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::{Context, CordisError, LocalBoxFuture, Plugin};
use serde_json::Value;

use crate::error::{DshError, ErrorCode};
use crate::session_checkpoint_policy::before_tool_dispatch;
use crate::tools::execution::ToolExecution;
use crate::tools::hooks::{ExecuteHook, ExecuteNext};
use crate::tools::result::{aborted_before_dispatch_result, error_result, SESSION_ERROR_NAME};
use crate::tools::service::TOOLS;
use crate::tools::{ToolErrorInfo, ToolFailure, ToolFault, ToolOutcome};

/// 轮询预算（与 `llm_checkpoint` 的驱动同口径）：有限次 poll 内检查点必然落定，耗尽即失败结果。
const POLL_BUDGET: usize = 200_000;

/// `tools/execute` 包裹层：顶层调用在体落地前跑一次 [`before_tool_dispatch`]。
struct CheckpointWrapper {
    ctx: Context,
}

impl ExecuteHook for CheckpointWrapper {
    fn on_execute(
        &self,
        exec: &ToolExecution,
        next: ExecuteNext,
    ) -> LocalBoxFuture<'static, Result<ToolOutcome, ToolFault>> {
        // 无会话或嵌套 ⇒ 不检查、直接放行（上游同形；检查点只管顶层调用）。
        let Some(session) = exec.session.clone() else {
            return next.call();
        };
        // 嵌套（`parent` 有值）不检查：**本期 `parent` 恒 `None`**（管线 `ToolExecution::from_call` 只写
        // `None`；嵌套的 `execute_call` 在上层就被挡成 `TOOL_CONTEXT_UNAVAILABLE`）⇒ 这个分支只有源码断言守，
        // 接上它归**批次 2 的 PTC**（方案 §6.12 / 账本 §10 例外 E9）。
        if exec.parent.is_some() {
            return next.call();
        }
        let ctx = self.ctx.clone();
        let cancel = exec.cancel.clone();
        Box::pin(async move {
            match drive(before_tool_dispatch(&ctx, &session, Some(&cancel))) {
                Ok(Ok(())) => next.call().await,
                Ok(Err(err)) => Ok(checkpoint_failure(&err)),
                Err(fault) => Ok(error_result(ToolFailure::new(fault.to_string()))),
            }
        })
    }
}

/// 检查点的成败 → 该调用的结果：`session.cancelled` ⇒ `ABORTED_BEFORE_DISPATCH`（取消压过一切）；
/// 其余 `DshError` ⇒ fail-closed 的失败结果（`SessionError` + dsh 码名，消息取 `DshError` 的文案）。
fn checkpoint_failure(err: &DshError) -> ToolOutcome {
    if err.code() == ErrorCode::Cancelled {
        return aborted_before_dispatch_result(Vec::new());
    }
    error_result(ToolFailure::with_info(
        err.to_string(),
        ToolErrorInfo::new(SESSION_ERROR_NAME, err.code().as_str()),
    ))
}

/// 同步驱动一个 `LocalBoxFuture`：本模块私有的 noop-waker 轮询（照 `tests/support/runtime.rs` 的写法，
/// 与 `llm_checkpoint::drive` 同口径）。轮询预算耗尽 ⇒ `Err(ToolFault::Invariant)`（消息写明预算耗尽），
/// **不落 panic** —— 本函数在公开路径上。
///
/// **前提**：`before_tool_dispatch` 的 future 里只有取消检查与 `ctx.sessions.flush`（阻塞 I/O 的排空与
/// fsync，不依赖 waker 唤醒的异步等待），因此有限次 poll 内必然落定。不外传、不叫执行器。
fn drive<F: Future>(future: F) -> Result<F::Output, ToolFault> {
    let waker = Waker::noop();
    let mut task = TaskContext::from_waker(waker);
    let mut future = pin!(future);
    for _ in 0..POLL_BUDGET {
        if let Poll::Ready(value) = future.as_mut().poll(&mut task) {
            return Ok(value);
        }
    }
    Err(ToolFault::Invariant {
        message: format!(
            "the tool-dispatch checkpoint future did not settle within {POLL_BUDGET} polls: poll budget exhausted"
        ),
    })
}

/// `tools-checkpoint` 插件：往 `ctx.tools` 挂一个 `tools/execute` 包裹层（走 `ctx.effect`，卸载即摘）。
///
/// 要求 `tools` 服务已挂（先装 `ToolsPlugin`）；需要检查点生效时还要装 P1-02 的
/// `session-checkpoint-policy` 插件（否则 `before_tool_dispatch` 自己 fail-closed）。
#[derive(Debug, Clone, Copy, Default)]
pub struct ToolsCheckpointPlugin;

impl Plugin for ToolsCheckpointPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        "tools-checkpoint"
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let tools = ctx.get(&TOOLS).ok_or_else(|| {
                CordisError::new(
                    cordis_core::ErrorCode::PluginInvalid,
                    "tools-checkpoint requires the \"tools\" service: load the tools plugin before the tools-checkpoint plugin",
                )
            })?;
            let wrapper = Rc::new(CheckpointWrapper { ctx: ctx.clone() });
            // `on_execute` 自己走 `ctx.effect`（注册时的 ctx 就是这个 fiber）：卸载即摘，disposer 不必留着。
            let _ = tools.on_execute(&ctx, wrapper).map_err(|fault| {
                CordisError::new(
                    cordis_core::ErrorCode::PluginInvalid,
                    format!(
                        "tools-checkpoint could not register its tools/execute wrapper: {fault}"
                    ),
                )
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
    use crate::tools::ToolFault;

    /// 永不落定的 future（模拟轮询预算耗尽）。
    struct NeverReady;

    impl Future for NeverReady {
        type Output = ();

        fn poll(self: Pin<&mut Self>, _task: &mut TaskContext<'_>) -> Poll<()> {
            Poll::Pending
        }
    }

    /// 轮询预算耗尽 ⇒ 失败（`ToolFault::Invariant`，消息写明预算耗尽），不从公开路径落 panic 穿出。
    #[test]
    fn drive_reports_poll_budget_exhaustion_instead_of_panicking() {
        let fault =
            drive(NeverReady).expect_err("a future that never settles exhausts the poll budget");
        assert!(
            matches!(fault, ToolFault::Invariant { .. }),
            "poll budget exhaustion is an Invariant fault, got {fault:?}"
        );
        assert!(
            fault.to_string().contains("poll budget exhausted"),
            "the message names the exhausted poll budget: {fault}"
        );
    }
}
