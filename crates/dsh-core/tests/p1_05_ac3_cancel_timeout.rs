//! P1-05 / AC3 的取消与超时（方案 §2 的 AC3 一行 / §7.3 / §7.4；issue #92 的 AC3）。
//!
//! 两条取消（派发前 ⇒ `ABORTED_BEFORE_DISPATCH`、体内 ⇒ `ABORTED`）+ 两条超时（未到点 ⇒ 成功原样、
//! 到点 ⇒ `TOOL_TIMEOUT` + 文案）+ 串联（取消 + 到点同时成立 ⇒ 取消码）；外加通过服务缺省时钟
//! （`SystemToolClock`）走一遍 `execute_call`：体看到的是管线算好交给它的那条死亡线。
//!
//! 超时的两条用手控时钟（`ManualToolClock`，§9.4：不依赖真实流逝、不 sleep）；取消的原语只有一份
//! （`CancelToken`，B20 / B21 的细目在 `p105_pipeline.rs`，这里只按 AC3 的四个面走一遍）。

mod support;

use std::cell::RefCell;
use std::rc::Rc;

use dsh_core::cancel::{CancelReason, CancelToken};
use dsh_core::scope::ScopeKey;
use dsh_core::tools::approval::ApprovalPort;
use dsh_core::tools::clock::ToolClock;
use dsh_core::tools::execution::{
    StepDeclarations, ToolCallContext, ToolExecution, ToolGuardDenial,
};
use dsh_core::tools::hooks::HookChain;
use dsh_core::tools::pipeline::{ScheduledTool, ToolExecutionPipeline, ToolExecutionSource};
use dsh_core::tools::result::{ABORT_ERROR_NAME, TIMEOUT_ERROR_NAME};
use dsh_core::tools::{ToolDefinition, ToolErrorCode, ToolFailure, ToolFault, ToolOutcome};
use serde_json::json;
use support::runtime::block_on;
use support::tools::{
    assert_failure, call_context, content_texts, expect_success, run_call, scripted_tool,
    tools_harness, ManualToolClock, ScriptedBody, ToolsHarness,
};

/// 注入手动时钟的端口装饰器（与 `p105_timeout_batch.rs` 同写法）：只有 `clock()` 换手控时钟，
/// 其余方法原样转发给 `tools` 服务。
struct ManualClockSource {
    inner: Rc<dyn ToolExecutionSource>,
    clock: Rc<dyn ToolClock>,
}

impl ToolExecutionSource for ManualClockSource {
    fn get(
        &self,
        name: &str,
        scope: Option<&ScopeKey>,
        step: Option<&StepDeclarations>,
    ) -> Result<Option<Rc<ToolDefinition>>, ToolFault> {
        self.inner.get(name, scope, step)
    }

    fn reject(&self, call: &ToolCallContext) -> Option<ToolFailure> {
        self.inner.reject(call)
    }

    fn guards(&self, exec: &ToolExecution) -> Option<ToolGuardDenial> {
        self.inner.guards(exec)
    }

    fn hooks(&self) -> Rc<HookChain> {
        self.inner.hooks()
    }

    fn approval(&self) -> Option<Rc<dyn ApprovalPort>> {
        self.inner.approval()
    }

    fn clock(&self) -> Rc<dyn ToolClock> {
        self.clock.clone()
    }
}

/// 用手控时钟的管线跑一次调用（三段逐个驱动）。
fn run_with_clock(
    h: &ToolsHarness,
    manual: &ManualToolClock,
    call: ToolCallContext,
) -> ToolOutcome {
    let inner: Rc<dyn ToolExecutionSource> = h.tools.clone();
    let pipeline = ToolExecutionPipeline::new(Rc::new(ManualClockSource {
        inner,
        clock: manual.handle(),
    }));
    let prepared = block_on(pipeline.prepare(call));
    let exec = prepared.run_context().clone();
    let dispatched = match prepared {
        ScheduledTool::Dispatch(run) => block_on(pipeline.dispatch(run)),
        other => other,
    };
    block_on(pipeline.complete(exec, dispatched))
}

/// AC3 的取消面（两条）+ 超时面（两条）+ 串联（取消 + 到点 ⇒ 取消码，不是 `TOOL_TIMEOUT`）。
#[test]
fn p1_05_ac3_cancel_and_timeout() {
    // 取消 1：派发前取消 ⇒ ABORTED_BEFORE_DISPATCH，体零调用（`Error: tool call aborted before dispatch`）。
    let h = tools_harness();
    let manual = ManualToolClock::new();
    let cancel = CancelToken::new();
    cancel.cancel(CancelReason::Caller);
    let body = ScriptedBody::new(|_run| {});
    let body_calls = body.calls();
    let _tool = h
        .tools
        .register(
            &h.root,
            Rc::new(scripted_tool("echo", body).timeout_ms(250)),
        )
        .expect("register echo");
    let outcome = run_with_clock(
        &h,
        &manual,
        call_context("call-1", "echo", json!({"text": "x"}), &cancel),
    );
    assert_failure(
        &outcome,
        "tool call aborted before dispatch",
        Some((
            ABORT_ERROR_NAME,
            ToolErrorCode::AbortedBeforeDispatch.as_str(),
        )),
    );
    assert_eq!(body_calls.get(), 0, "the body never runs before dispatch");

    // 取消 2：体内取消（体回成功）⇒ ABORTED（`Error: tool call aborted`），成功结果被改判。
    let h = tools_harness();
    let manual = ManualToolClock::new();
    let cancel = CancelToken::new();
    let body = ScriptedBody::new({
        let cancel = cancel.clone();
        move |_run| cancel.cancel(CancelReason::Caller)
    });
    let body_calls = body.calls();
    let _tool = h
        .tools
        .register(
            &h.root,
            Rc::new(scripted_tool("echo", body).timeout_ms(250)),
        )
        .expect("register echo");
    let outcome = run_with_clock(
        &h,
        &manual,
        call_context("call-1", "echo", json!({"text": "x"}), &cancel),
    );
    assert_failure(
        &outcome,
        "tool call aborted",
        Some((ABORT_ERROR_NAME, ToolErrorCode::Aborted.as_str())),
    );
    assert_eq!(
        body_calls.get(),
        1,
        "the body did run before it was aborted"
    );

    // 超时 1：没到死亡线 ⇒ 成功原样（值与内容块都不变）。
    let h = tools_harness();
    let manual = ManualToolClock::new();
    let body = ScriptedBody::new({
        let manual = manual.clone();
        move |_run| manual.advance(100)
    });
    let _tool = h
        .tools
        .register(
            &h.root,
            Rc::new(scripted_tool("echo", body).timeout_ms(250)),
        )
        .expect("register echo");
    let outcome = run_with_clock(
        &h,
        &manual,
        call_context("call-1", "echo", json!({"text": "x"}), &CancelToken::new()),
    );
    let success = expect_success(&outcome);
    assert_eq!(success.value, json!({"echo": "scripted"}));
    assert_eq!(content_texts(&success.content), vec!["echo: ", "scripted"]);

    // 超时 2：推进到死亡线 ⇒ TOOL_TIMEOUT + 文案含 `timed out after 250ms`。
    let h = tools_harness();
    let manual = ManualToolClock::new();
    let body = ScriptedBody::new({
        let manual = manual.clone();
        move |_run| manual.advance(250)
    });
    let _tool = h
        .tools
        .register(
            &h.root,
            Rc::new(scripted_tool("echo", body).timeout_ms(250)),
        )
        .expect("register echo");
    let outcome = run_with_clock(
        &h,
        &manual,
        call_context("call-1", "echo", json!({"text": "x"}), &CancelToken::new()),
    );
    assert_failure(
        &outcome,
        "tool call timed out after 250ms",
        Some((TIMEOUT_ERROR_NAME, ToolErrorCode::ToolTimeout.as_str())),
    );

    // 串联：取消 + 到点同时成立 ⇒ 取消码（取消先于死亡线），不是 TOOL_TIMEOUT。
    let h = tools_harness();
    let manual = ManualToolClock::new();
    let cancel = CancelToken::new();
    let body = ScriptedBody::new({
        let manual = manual.clone();
        let cancel = cancel.clone();
        move |_run| {
            manual.advance(250);
            cancel.cancel(CancelReason::Caller);
        }
    });
    let _tool = h
        .tools
        .register(
            &h.root,
            Rc::new(scripted_tool("echo", body).timeout_ms(250)),
        )
        .expect("register echo");
    let outcome = run_with_clock(
        &h,
        &manual,
        call_context("call-1", "echo", json!({"text": "x"}), &cancel),
    );
    assert_failure(
        &outcome,
        "tool call aborted",
        Some((ABORT_ERROR_NAME, ToolErrorCode::Aborted.as_str())),
    );
    assert_ne!(
        outcome
            .failure()
            .and_then(|failure| failure.info.as_ref())
            .map(|info| info.code.as_str()),
        Some(ToolErrorCode::ToolTimeout.as_str()),
        "cancel wins over the deadline: the code is never TOOL_TIMEOUT"
    );
}

/// 服务缺省时钟（`SystemToolClock`，T4 给 `ToolExecutionSource::clock()` 补上的那一个）走一遍
/// `execute_call`：带预算的工具拿到管线算好的死亡线（预算 = 定义上的那一个），没预算的工具没有死亡线。
#[test]
fn p1_05_ac3_service_default_clock() {
    let h = tools_harness();
    let seen: Rc<RefCell<Option<(u64, bool)>>> = Rc::new(RefCell::new(None));
    let body = ScriptedBody::new({
        let seen = seen.clone();
        move |run| {
            *seen.borrow_mut() = run
                .deadline()
                .map(|deadline| (deadline.timeout_ms(), deadline.expired()));
        }
    });
    let _tool = h
        .tools
        .register(
            &h.root,
            Rc::new(scripted_tool("echo", body).timeout_ms(60_000)),
        )
        .expect("register echo");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-1", "echo", json!({"text": "x"}), &CancelToken::new()),
    );
    assert!(
        !outcome.is_error(),
        "a 60s budget is nowhere near expiring: {outcome:?}"
    );
    assert_eq!(
        *seen.borrow(),
        Some((60_000, false)),
        "the pipeline handed the body the deadline it computed from the definition"
    );
    assert_eq!(
        h.tools.diagnostics().timeouts,
        0,
        "no timeout was recorded for the call"
    );

    // 没预算的工具：体看不到死亡线（`run.deadline()` 是 None）。
    let h = tools_harness();
    let seen: Rc<RefCell<Option<bool>>> = Rc::new(RefCell::new(None));
    let body = ScriptedBody::new({
        let seen = seen.clone();
        move |run| {
            let has_deadline: bool = run.deadline().is_some();
            *seen.borrow_mut() = Some(has_deadline);
        }
    });
    let _tool = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-1", "echo", json!({"text": "x"}), &CancelToken::new()),
    );
    assert!(!outcome.is_error(), "no budget, no timeout: {outcome:?}");
    assert_eq!(*seen.borrow(), Some(false));
}
