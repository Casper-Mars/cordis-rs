//! P1-05 / T4 的超时 + 批结算 + 检查点接线账本用例（方案 §9.1 / 附录 A：P105-B22 / B23 / B28 / B30）。
//!
//! 四个用例名逐字是账本的用例列（T6 登记账本时按名比对）：
//! `p105_b22_timeout_result` / `p105_b23_cancel_before_timeout` / `p105_b28_batch_settlement` /
//! `p105_b30_checkpoint_before_dispatch`。
//!
//! 断言只写码（`ToolErrorCode::as_str()` / `DshError::code()`）+ 文案片段 + 写死的期望序列（方案 §9.5）；
//! 时钟一律手控（`ManualToolClock`）：用例不依赖真实流逝、不 sleep（§9.4）。

mod support;

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

use cordis_core::LocalBoxFuture;
use dsh_core::cancel::{CancelReason, CancelToken};
use dsh_core::error::{DshError, ErrorCode};
use dsh_core::scope::ScopeKey;
use dsh_core::session::{CoreEvent, EventPayload, SessionEvent, SessionSeq, SurfaceOp};
use dsh_core::session_checkpoint_policy::{
    CheckpointPolicy, CheckpointPolicyPlugin, SESSION_CHECKPOINT_POLICY,
};
use dsh_core::session_store::on_session_flush;
use dsh_core::tools::approval::ApprovalPort;
use dsh_core::tools::clock::ToolClock;
use dsh_core::tools::execution::{
    PostToolDecision, PreToolDecision, StepDeclarations, ToolCallContext, ToolExecution,
    ToolGuardDenial,
};
use dsh_core::tools::hooks::{HookChain, PostNext, PostToolHook};
use dsh_core::tools::pipeline::{ScheduledTool, ToolExecutionPipeline, ToolExecutionSource};
use dsh_core::tools::result::{ABORT_ERROR_NAME, TIMEOUT_ERROR_NAME};
use dsh_core::tools::{
    define_tool, BatchLog, ToolBatchInput, ToolBody, ToolDefinition, ToolErrorCode, ToolErrorInfo,
    ToolFailure, ToolFault, ToolOutcome, ToolRunContext, ToolsCheckpointPlugin,
};
use dsh_core::values::{JsonObject, MessageRole, ToolCallBlock, ToolCallId};
use serde_json::{json, Value as JsonValue};
use support::runtime::{block_on, user_message};
use support::tools::{
    assert_failure, boom_tool, call_context, call_log, content_texts, echo_output, echo_parameters,
    expect_success, log_entries, log_event, pre_hook, run_call, scripted_tool, tools_harness,
    CallLog, ManualToolClock, ScriptedBody, ToolsHarness,
};

/// 读一个 `src/tools/*.rs` 的源码（源码断言用）。
fn tools_source(file: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src/tools")
        .join(file);
    fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {path:?}: {err}"))
}

/// 注入手动时钟的端口装饰器：六个方法里**只有** `clock()` 换手动时钟，其余原样转发给 `tools` 服务。
///
/// 服务这一侧的缺省时钟是 `SystemToolClock`（真实流逝）；超时用例要「把时钟推进到死亡线」而**不睡**
/// （§9.4），所以在端口上换一个手控时钟 —— 这不改服务、也不改管线（管线只认 `ToolExecutionSource`）。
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

/// 用手控时钟的管线跑一次调用（三段逐个驱动；同 T3 的 `p105_b24_unknown_tool` 路径 3 的写法）。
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

/// 在 `tools/post-execute` 里把时钟推进 `delay_ms` 的夹具（测「`complete` 第 5 步再看一眼死亡线」）。
struct AdvancingPostHook {
    clock: ManualToolClock,
    delay_ms: u64,
}

impl PostToolHook for AdvancingPostHook {
    fn on_post_execute(
        &self,
        _exec: &ToolExecution,
        _outcome: &ToolOutcome,
        next: PostNext,
    ) -> LocalBoxFuture<'static, Result<PostToolDecision, ToolFault>> {
        self.clock.advance(self.delay_ms);
        next.call()
    }
}

/// 批夹具体：回显参数里的 `text`（`{ "echo": <text> }`），并把 `ctx:<text>` 记进本次调用的上下文；
/// `conclude` 时同时调 `conclude_turn`（批的 `concluded` 断言用）。
struct BatchBody {
    log: CallLog,
    conclude: bool,
}

impl ToolBody for BatchBody {
    fn call(
        &self,
        args: Rc<JsonValue>,
        run: ToolRunContext,
    ) -> LocalBoxFuture<'static, Result<JsonValue, ToolFailure>> {
        let text = args
            .get("text")
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_string();
        log_event(&self.log, format!("body:{text}"));
        run.defer_context(user_message(&format!("ctx-{text}"), &format!("ctx:{text}")));
        if self.conclude {
            run.conclude_turn();
        }
        Box::pin(async move { Ok(json!({ "echo": text })) })
    }
}

/// 一条调用块（`arguments` 是模型给的原始 JSON 文本，不解析）。
fn call_block(id: &str, name: &str, arguments: &str) -> ToolCallBlock {
    ToolCallBlock {
        id: ToolCallId::new(id).expect("call id"),
        name: name.to_string(),
        arguments: arguments.to_string(),
        extra: JsonObject::new(),
    }
}

// ---- P105-B22：超时到点 ⇒ TOOL_TIMEOUT；未到点 ⇒ 成功原样；无预算 ⇒ 无死亡线 ----

/// P105-B22：手动时钟推进到死亡线 ⇒ `TOOL_TIMEOUT` + 文案含 `timed out after 250ms`；未到点 ⇒ 成功原样；
/// 预算为 `None` ⇒ 无死亡线；体回失败且已到点 ⇒ 仍 `TOOL_TIMEOUT`。外加源码断言：工具定义上的预算
/// 只有一处读点（`clock.rs` 的 `deadline_for`，D-P1-05-23）。
#[test]
fn p105_b22_timeout_result() {
    // 0) 源码断言（D-P1-05-23）：预算只被 `deadline_for` 读一次 —— 管线的其它文件正文里连字段名都不出现
    //    （只问 `expired()` / `timeout_ms()`）；`definition.rs` 是字段的家与 `project_tool_schema` 的剔除。
    for file in [
        "pipeline.rs",
        "service.rs",
        "batch.rs",
        "checkpoint.rs",
        "execution.rs",
        "hooks.rs",
        "layers.rs",
        "registry.rs",
        "json_schema.rs",
        "approval.rs",
    ] {
        // 只许出现「问死亡线还剩多少预算」的存取器 ~deadline.timeout_ms()~；定义上的字段名一次都不许出现。
        let source = tools_source(file).replace("deadline.timeout_ms()", "");
        assert!(
            !source.contains("timeout_ms"),
            "src/tools/{file} must not read the tool budget field: deadline_for is the single read point (D-P1-05-23)"
        );
    }
    assert!(
        tools_source("clock.rs").contains("definition.timeout_ms"),
        "clock.rs holds the single budget read (deadline_for)"
    );

    // 1) 推进到死亡线（250ms）⇒ TOOL_TIMEOUT + 文案含 `timed out after 250ms`；体看到的是同一条死亡线。
    let h = tools_harness();
    let manual = ManualToolClock::new();
    let seen: Rc<RefCell<Option<(u64, u64)>>> = Rc::new(RefCell::new(None));
    let body = ScriptedBody::new({
        let manual = manual.clone();
        let seen = seen.clone();
        move |run| {
            let deadline = run.deadline().expect("the body sees its deadline");
            *seen.borrow_mut() = Some((deadline.remaining_ms(), deadline.timeout_ms()));
            manual.advance(250);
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
        call_context("call-1", "echo", json!({"text": "x"}), &CancelToken::new()),
    );
    assert_failure(
        &outcome,
        "tool call timed out after 250ms",
        Some((TIMEOUT_ERROR_NAME, ToolErrorCode::ToolTimeout.as_str())),
    );
    assert_eq!(outcome.value(), None, "a timed-out result has no value");
    assert_eq!(
        *seen.borrow(),
        Some((250, 250)),
        "the body sees the deadline: remaining == budget before it advances"
    );

    // 2) 未到点（推进 249ms）⇒ 成功原样（值 + render 出来的内容块都不变）。
    let h = tools_harness();
    let manual = ManualToolClock::new();
    let body = ScriptedBody::new({
        let manual = manual.clone();
        move |_run| manual.advance(249)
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

    // 3) 预算为 None ⇒ 无死亡线：体推多远都仍然成功（`run.deadline()` 是 None）。
    let h = tools_harness();
    let manual = ManualToolClock::new();
    let deadline_seen = Rc::new(Cell::new(true));
    let body = ScriptedBody::new({
        let manual = manual.clone();
        let deadline_seen = deadline_seen.clone();
        move |run| {
            deadline_seen.set(run.deadline().is_some());
            manual.advance(1_000_000);
        }
    });
    let _tool = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    let outcome = run_with_clock(
        &h,
        &manual,
        call_context("call-1", "echo", json!({"text": "x"}), &CancelToken::new()),
    );
    assert!(
        !outcome.is_error(),
        "no budget means no deadline: {outcome:?}"
    );
    assert!(
        !deadline_seen.get(),
        "a tool without a budget gets no deadline at all"
    );

    // 4) 体回失败且已到点 ⇒ **仍** TOOL_TIMEOUT（死亡线覆盖体返回的任何东西）。
    let h = tools_harness();
    let manual = ManualToolClock::new();
    let body = ScriptedBody::returning(
        {
            let manual = manual.clone();
            move |_run| manual.advance(250)
        },
        || {
            Err(ToolFailure::with_info(
                "boom",
                ToolErrorInfo::new("ToolBoomError", "E_TOOL_BOOM"),
            ))
        },
    );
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

    // 5) 预算 0ms 的边界：到点时刻 = 现在 + 0 ⇒ **第一次 3e 就判超时**（体不推时钟也一样；体看到的剩余是 0、
    //    且一进体就已经 `expired()`）。口径：`deadline_for` 的 `at_ms = now + budget`、`expired()` 是
    //    `now_ms() >= at_ms`，所以 0 预算是「立刻到点」而不是「无预算」（无预算是 `None`）。
    let h = tools_harness();
    let manual = ManualToolClock::new();
    let seen: Rc<RefCell<Option<(u64, u64, bool)>>> = Rc::new(RefCell::new(None));
    let body = ScriptedBody::new({
        let seen = seen.clone();
        move |run| {
            let deadline = run
                .deadline()
                .expect("a 0ms budget still yields a deadline");
            *seen.borrow_mut() = Some((
                deadline.timeout_ms(),
                deadline.remaining_ms(),
                deadline.expired(),
            ));
        }
    });
    let body_calls = body.calls();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body).timeout_ms(0)))
        .expect("register echo");
    let outcome = run_with_clock(
        &h,
        &manual,
        call_context("call-1", "echo", json!({"text": "x"}), &CancelToken::new()),
    );
    assert_eq!(
        body_calls.get(),
        1,
        "a 0ms budget does not skip the body: the pipeline still calls it once (§6.6, v1.7)"
    );
    assert_eq!(
        *seen.borrow(),
        Some((0, 0, true)),
        "a 0ms budget is a deadline that is already expired, not a missing one"
    );
    assert_failure(
        &outcome,
        "tool call timed out after 0ms",
        Some((TIMEOUT_ERROR_NAME, ToolErrorCode::ToolTimeout.as_str())),
    );
}

// ---- P105-B23：取消先于超时 ----

/// P105-B23：取消 + 到点同时成立 ⇒ 取消码（**不是** `TOOL_TIMEOUT`）；只到点 ⇒ `TOOL_TIMEOUT`；
/// 只取消 ⇒ 取消码；派发前取消 ⇒ `ABORTED_BEFORE_DISPATCH`（体零调用）；体已抛的失败不被取消改写。
#[test]
fn p105_b23_cancel_before_timeout() {
    // 1) 取消 + 到点同时成立（体回成功）⇒ ABORTED（取消先于死亡线，D-P1-05-03）。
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

    // 2) 只到点（没取消）⇒ TOOL_TIMEOUT。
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

    // 3) 只取消（没到点）⇒ ABORTED。
    let h = tools_harness();
    let manual = ManualToolClock::new();
    let cancel = CancelToken::new();
    let body = ScriptedBody::new({
        let cancel = cancel.clone();
        move |_run| cancel.cancel(CancelReason::Caller)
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

    // 4) 派发前取消（时钟早就过了任何死亡线也没用）⇒ ABORTED_BEFORE_DISPATCH + 体零调用：0d 先判取消。
    let h = tools_harness();
    let manual = ManualToolClock::new();
    let cancel = CancelToken::new();
    cancel.cancel(CancelReason::Disposed);
    let body = ScriptedBody::new(|_run| {});
    let body_calls = body.calls();
    let _tool = h
        .tools
        .register(
            &h.root,
            Rc::new(scripted_tool("echo", body).timeout_ms(250)),
        )
        .expect("register echo");
    manual.advance(500);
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
    assert_eq!(
        body_calls.get(),
        0,
        "the body never runs on a cancelled call"
    );

    // 5) 体抛的失败 + 取消 + 到点 ⇒ 体给的失败**原样**：取消已触发就**完全不问** `expired()`（不是比较时间戳），
    //    成功才改判取消码、失败原样保留（v1.7 §6.5 3e / §7.4）。体里先把时钟推过死亡线（`expired()` 为真）
    //    再触发取消 ⇒ 结果仍是体抛的那条失败（不是 `TOOL_TIMEOUT`）。
    let h = tools_harness();
    let manual = ManualToolClock::new();
    let cancel = CancelToken::new();
    let expired_at_3e = Rc::new(RefCell::new(None));
    let body = ScriptedBody::returning(
        {
            let manual = manual.clone();
            let cancel = cancel.clone();
            let expired_at_3e = expired_at_3e.clone();
            move |run| {
                manual.advance(500);
                cancel.cancel(CancelReason::Caller);
                // 3e 判定那一刻死亡线确实已经过点（取消已触发 ⇒ 它不被看）。
                *expired_at_3e.borrow_mut() =
                    Some(run.deadline().is_some_and(|deadline| deadline.expired()));
            }
        },
        || {
            Err(ToolFailure::with_info(
                "boom",
                ToolErrorInfo::new("ToolBoomError", "E_TOOL_BOOM"),
            ))
        },
    );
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
    assert_eq!(
        *expired_at_3e.borrow(),
        Some(true),
        "the deadline WAS expired at 3e: cancel still refuses to look at it"
    );
    assert_failure(&outcome, "boom", Some(("ToolBoomError", "E_TOOL_BOOM")));
}

/// 第二个判定点（`complete` 第 5 步）：`post-execute` 花掉的时间算在预算里 —— 体在预算内落定、钩子把时钟
/// 推过死亡线 ⇒ 结果仍被换成 `TOOL_TIMEOUT`（§6.6 / §7.4）。
#[test]
fn p105_timeout_rechecked_after_post_execute() {
    let h = tools_harness();
    let manual = ManualToolClock::new();
    let body = ScriptedBody::new(|_run| {});
    let _tool = h
        .tools
        .register(
            &h.root,
            Rc::new(scripted_tool("echo", body).timeout_ms(250)),
        )
        .expect("register echo");
    let _post = h
        .tools
        .on_post_execute(
            &h.root,
            Rc::new(AdvancingPostHook {
                clock: manual.clone(),
                delay_ms: 250,
            }),
        )
        .expect("post hook");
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
}

// ---- P105-B28：批结算（输入序 / 中止补结果 / 上下文聚合 / concluded）+ 落日志 ----

/// P105-B28：3 条调用 ⇒ `results` 3 条且**输入序**一致；中途取消 ⇒ 未开始的补 `ABORTED_BEFORE_DISPATCH`；
/// `additional_contexts` 按序聚合；`concluded` 由任一成功结果决定；`log` 给了就写 `tool/call` 与
/// `tool/result`（**日志条数 = 2 × 调用数**、表面意图 `append`、`sourceEventSeqs` 指那条 `tool/call`）；
/// `log` 给了而会话为 `None` ⇒ `ToolFault::Invariant`。
#[test]
fn p105_b28_batch_settlement() {
    // 0) 源码断言（v1.7，D-P1-05-30 / §4.2 规则 ⑤）：批**只认端口**，不 `use` 服务（服务 → 批 单向）；
    //    端口是 `CallExecutor`（`execute_call(&self, ctx, call) -> LocalBoxFuture<'static, ToolOutcome>`）。
    let batch_source = tools_source("batch.rs");
    for forbidden in ["tools::service", "service::", "TOOLS"] {
        assert!(
            !batch_source.contains(forbidden),
            "src/tools/batch.rs must not depend on the service module ({forbidden})"
        );
    }
    assert!(
        batch_source.contains("pub trait CallExecutor"),
        "batch.rs declares the CallExecutor port (the only thing it knows about its caller)"
    );
    assert!(
        tools_source("service.rs").contains("impl CallExecutor for"),
        "the service implements the batch port (service -> batch, one way)"
    );

    // 1) 3 条调用 ⇒ results 3 条、输入序、上下文聚合、concluded。
    let h = tools_harness();
    let log = call_log();
    let _echo = h
        .tools
        .register(
            &h.root,
            Rc::new(define_tool(
                "echo",
                "batch echo fixture",
                echo_parameters(),
                echo_output(),
                Rc::new(BatchBody {
                    log: log.clone(),
                    conclude: false,
                }),
            )),
        )
        .expect("register echo");
    let _last = h
        .tools
        .register(
            &h.root,
            Rc::new(define_tool(
                "last",
                "batch last fixture",
                echo_parameters(),
                echo_output(),
                Rc::new(BatchBody {
                    log: log.clone(),
                    conclude: true,
                }),
            )),
        )
        .expect("register last");
    let batch = ToolBatchInput {
        calls: vec![
            call_block("call-1", "echo", "{\"text\":\"a\"}"),
            call_block("call-2", "last", "{\"text\":\"b\"}"),
            call_block("call-3", "echo", "{\"text\":\"c\"}"),
        ],
        scope: None,
        session: None,
        cancel: CancelToken::new(),
        step: None,
        log: None,
    };
    let result = block_on(h.tools.execute_batch(&h.root, batch)).expect("the batch settles");
    assert_eq!(result.results.len(), 3, "one result per call");
    assert_eq!(
        result
            .results
            .iter()
            .map(|entry| entry.call_id.as_str().to_string())
            .collect::<Vec<_>>(),
        vec!["call-1", "call-2", "call-3"],
        "results keep the input order"
    );
    for (entry, expected) in result.results.iter().zip(["a", "b", "c"]) {
        let success = expect_success(&entry.outcome);
        assert_eq!(success.value, json!({"echo": expected}));
    }
    assert_eq!(
        log_entries(&log),
        vec!["body:a", "body:b", "body:c"],
        "bodies run in input order (no parallelism)"
    );
    let contexts: Vec<String> = result
        .additional_contexts
        .iter()
        .map(|message| content_texts(&message.content).join(""))
        .collect();
    assert_eq!(
        contexts,
        vec!["ctx:a", "ctx:b", "ctx:c"],
        "additional contexts are aggregated in result order"
    );
    assert!(
        result.concluded,
        "any successful result carrying concludes_turn concludes the batch"
    );

    // 2) 中途取消 ⇒ 已开始的照常落定、未开始的补 ABORTED_BEFORE_DISPATCH（体零调用），批量照常返回。
    let h = tools_harness();
    let cancel = CancelToken::new();
    let body = ScriptedBody::new({
        let cancel = cancel.clone();
        move |_run| cancel.cancel(CancelReason::Caller)
    });
    let body_calls = body.calls();
    let _echo = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    let batch = ToolBatchInput {
        calls: vec![
            call_block("call-1", "echo", "{\"text\":\"a\"}"),
            call_block("call-2", "echo", "{\"text\":\"b\"}"),
            call_block("call-3", "echo", "{\"text\":\"c\"}"),
        ],
        scope: None,
        session: None,
        cancel: cancel.clone(),
        step: None,
        log: None,
    };
    let result = block_on(h.tools.execute_batch(&h.root, batch)).expect("the batch settles");
    assert_eq!(
        result.results.len(),
        3,
        "the aborted batch still settles every call"
    );
    assert_failure(
        &result.results[0].outcome,
        "tool call aborted",
        Some((ABORT_ERROR_NAME, ToolErrorCode::Aborted.as_str())),
    );
    for entry in &result.results[1..] {
        assert_failure(
            &entry.outcome,
            "tool call aborted before dispatch",
            Some((
                ABORT_ERROR_NAME,
                ToolErrorCode::AbortedBeforeDispatch.as_str(),
            )),
        );
    }
    assert_eq!(
        body_calls.get(),
        1,
        "only the started call reaches its body; the skipped ones are never dispatched"
    );
    assert!(
        !result.concluded,
        "no successful result concludes the aborted batch"
    );

    // 3) log 给了 ⇒ 每条调用一条 tool/call（开始）+ 一条 tool/result（结算），共 2 × 调用数。
    let h = tools_harness();
    let quiet = call_log();
    let _echo = h
        .tools
        .register(
            &h.root,
            Rc::new(define_tool(
                "echo",
                "batch echo fixture",
                echo_parameters(),
                echo_output(),
                Rc::new(BatchBody {
                    log: quiet.clone(),
                    conclude: false,
                }),
            )),
        )
        .expect("register echo");
    let _boom = h
        .tools
        .register(&h.root, Rc::new(boom_tool("boom")))
        .expect("register boom");
    let (session, _entered) = h.store.open_session("b28-session");
    let before = session.own_events().len();
    let batch = ToolBatchInput {
        calls: vec![
            call_block("call-1", "echo", "{\"text\":\"a\"}"),
            call_block("call-2", "boom", "{}"),
            call_block("call-3", "nope", "{}"),
        ],
        scope: None,
        session: Some(session.clone()),
        cancel: CancelToken::new(),
        step: None,
        log: Some(BatchLog { turn: 3, step: 5 }),
    };
    let result = block_on(h.tools.execute_batch(&h.root, batch)).expect("the batch settles");
    assert_eq!(result.results.len(), 3);
    let events = session.own_events();
    let appended = &events[before..];
    assert_eq!(
        appended.len(),
        6,
        "two log events per call (tool/call + tool/result)"
    );
    assert_eq!(
        appended
            .iter()
            .map(|event| event.type_name().to_string())
            .collect::<Vec<_>>(),
        vec![
            "tool/call",
            "tool/result",
            "tool/call",
            "tool/result",
            "tool/call",
            "tool/result",
        ]
    );
    // 每条 tool/call：仅日志（没有表面意图）、载荷是模型给的原文、callId 与调用序一致。
    let mut call_seqs: Vec<SessionSeq> = Vec::new();
    for (index, event) in [&appended[0], &appended[2], &appended[4]]
        .iter()
        .enumerate()
    {
        assert!(
            event.surface.is_none(),
            "tool/call is a log-only event (no surface intent)"
        );
        let EventPayload::Core(CoreEvent::ToolCall(call)) = &event.payload else {
            panic!("expected a tool/call payload, got {:?}", event.payload);
        };
        assert_eq!(call.turn, 3);
        assert_eq!(call.step, 5);
        assert_eq!(
            call.call_id.as_str(),
            format!("call-{}", index + 1).as_str()
        );
        assert_eq!(
            call.arguments,
            ["{\"text\":\"a\"}", "{}", "{}"][index],
            "the raw model arguments are logged verbatim (never parsed)"
        );
        call_seqs.push(event.seq);
    }
    assert_eq!(
        appended[0].seq,
        SessionSeq::new(before as u64),
        "the batch appends to the tail of the log"
    );
    // 每条 tool/result：表面意图 append、sourceEventSeqs 指它那条 tool/call、消息形状照 P1-01 的校验器。
    let result_events: Vec<&Rc<SessionEvent>> = vec![&appended[1], &appended[3], &appended[5]];
    for (index, event) in result_events.iter().enumerate() {
        let surface = event
            .surface
            .as_ref()
            .expect("tool/result is one of the five surface event types");
        assert_eq!(surface.op, SurfaceOp::Append);
        assert_eq!(
            surface.source_event_seqs,
            vec![call_seqs[index]],
            "sourceEventSeqs points at that call's tool/call"
        );
        let EventPayload::Core(CoreEvent::ToolResult(tool_result)) = &event.payload else {
            panic!("expected a tool/result payload, got {:?}", event.payload);
        };
        assert_eq!(tool_result.turn, 3);
        assert_eq!(tool_result.step, 5);
        assert_eq!(tool_result.message.role, MessageRole::Tool);
        let call_id = format!("call-{}", index + 1);
        assert_eq!(
            tool_result
                .message
                .tool_call_id
                .as_ref()
                .map(ToolCallId::as_str),
            Some(call_id.as_str())
        );
        assert_eq!(
            tool_result.message.source.get("callId"),
            Some(&json!(call_id)),
            "message.source.callId equals toolCallId (P1-01's shape validator)"
        );
    }
    // 成功那条：isError = false、没有 error；content 是 render 出来的两块。
    let EventPayload::Core(CoreEvent::ToolResult(ok)) = &appended[1].payload else {
        panic!("expected a tool/result payload");
    };
    assert_eq!(ok.message.is_error, Some(false));
    assert_eq!(ok.error, None);
    assert_eq!(content_texts(&ok.message.content), vec!["echo: ", "a"]);
    // 体抛的失败：isError = true + error{name, code}（info 逐字段映进日志）。
    let EventPayload::Core(CoreEvent::ToolResult(boom)) = &appended[3].payload else {
        panic!("expected a tool/result payload");
    };
    assert_eq!(boom.message.is_error, Some(true));
    let error = boom
        .error
        .as_ref()
        .expect("a failing result logs its error info");
    assert_eq!(error.name, "ToolBoomError");
    assert_eq!(error.code, "E_TOOL_BOOM");
    assert_eq!(content_texts(&boom.message.content), vec!["Error: boom"]);
    // 未知工具：ToolNotFoundError + UNKNOWN_TOOL（§5.5 的 name / code 配对，两处都非空）。
    let EventPayload::Core(CoreEvent::ToolResult(missing)) = &appended[5].payload else {
        panic!("expected a tool/result payload");
    };
    assert_eq!(missing.message.is_error, Some(true));
    let error = missing
        .error
        .as_ref()
        .expect("an unknown tool logs its error info");
    assert_eq!(error.name, "ToolNotFoundError");
    assert_eq!(error.code, "UNKNOWN_TOOL");
    assert_eq!(
        content_texts(&missing.message.content),
        vec!["Error: unknown tool \"nope\""]
    );

    // 3b) 落日志 + 中途取消：未开始的调用**也落日志**（工具/结果各一条），结果仍是 ABORTED_BEFORE_DISPATCH
    //     —— 上游 settlement.skip 走的就是 commit(aborted, start)；日志条数恒为 2 × 调用数。
    let h = tools_harness();
    let cancel = CancelToken::new();
    let body = ScriptedBody::new({
        let cancel = cancel.clone();
        move |_run| cancel.cancel(CancelReason::Caller)
    });
    let _echo = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    let (session, _entered) = h.store.open_session("b28-aborted-session");
    let before = session.own_events().len();
    let batch = ToolBatchInput {
        calls: vec![
            call_block("call-1", "echo", "{\"text\":\"a\"}"),
            call_block("call-2", "echo", "{\"text\":\"b\"}"),
        ],
        scope: None,
        session: Some(session.clone()),
        cancel: cancel.clone(),
        step: None,
        log: Some(BatchLog { turn: 2, step: 1 }),
    };
    let result = block_on(h.tools.execute_batch(&h.root, batch)).expect("the batch settles");
    assert_eq!(result.results.len(), 2);
    let events = session.own_events();
    let appended = &events[before..];
    assert_eq!(
        appended.len(),
        4,
        "the skipped call is logged too: still two events per call"
    );
    assert_eq!(
        appended
            .iter()
            .map(|event| event.type_name().to_string())
            .collect::<Vec<_>>(),
        vec!["tool/call", "tool/result", "tool/call", "tool/result"]
    );
    // 第二条（被跳过的）那条 tool/result 也是一条带 AbortError 的失败结果，sourceEventSeqs 照样指它的 tool/call。
    let EventPayload::Core(CoreEvent::ToolResult(skipped)) = &appended[3].payload else {
        panic!("expected a tool/result payload");
    };
    assert_eq!(skipped.message.is_error, Some(true));
    let error = skipped
        .error
        .as_ref()
        .expect("a skipped call logs its abort error info");
    assert_eq!(error.name, "AbortError");
    assert_eq!(error.code, ToolErrorCode::AbortedBeforeDispatch.as_str());
    assert_eq!(
        content_texts(&skipped.message.content),
        vec!["Error: tool call aborted before dispatch"]
    );
    assert_eq!(
        appended[3]
            .surface
            .as_ref()
            .expect("tool/result is a surface event")
            .source_event_seqs,
        vec![appended[2].seq],
        "the skipped call's tool/result still cites its own tool/call"
    );

    // 3c) **没有活根走批**（D-P1-05-31 / v1.7）：装了 `tools` 服务**但没装根**（没有 `native` 插件）⇒
    //      批**不抛**：返回 N 条结果、每条都是 `TOOL_REGISTRY_UNAVAILABLE` 的失败结果（与不变式 I1
    //      「每调用恰一条结果」一致）；而 `get` / `get_all` 那两个**直接查询**仍回 `Err(ToolFault::RegistryUnavailable)`。
    let base = support::tools::tools_base();
    assert!(
        matches!(
            base.tools.get("echo", None),
            Err(ToolFault::RegistryUnavailable)
        ),
        "a direct get() still returns Err(RegistryUnavailable) without a live root"
    );
    assert!(
        matches!(
            base.tools.get_all(None),
            Err(ToolFault::RegistryUnavailable)
        ),
        "a direct get_all() still returns Err(RegistryUnavailable) without a live root"
    );
    let body = ScriptedBody::new(|_run| {});
    let body_calls = body.calls();
    let _echo = base
        .tools
        .register(&base.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo (no root needed)");
    let batch = ToolBatchInput {
        calls: vec![
            call_block("call-1", "echo", "{\"text\":\"a\"}"),
            call_block("call-2", "echo", "{\"text\":\"b\"}"),
        ],
        scope: None,
        session: None,
        cancel: CancelToken::new(),
        step: None,
        log: None,
    };
    let result = block_on(base.tools.execute_batch(&base.root, batch))
        .expect("the batch never throws a registry error: one failure result per call");
    assert_eq!(
        result.results.len(),
        2,
        "one result per call even without a live root"
    );
    assert_eq!(
        result
            .results
            .iter()
            .map(|entry| entry.call_id.as_str().to_string())
            .collect::<Vec<_>>(),
        vec!["call-1", "call-2"]
    );
    for entry in &result.results {
        assert_failure(
            &entry.outcome,
            dsh_core::tools::pipeline::REGISTRY_UNAVAILABLE_MESSAGE,
            Some((
                "ToolRegistryUnavailableError",
                ToolErrorCode::ToolRegistryUnavailable.as_str(),
            )),
        );
    }
    assert_eq!(
        body_calls.get(),
        0,
        "no live root means no dispatch: the body never runs"
    );

    // 4b) **落日志失败**是第二种批级 Err（v1.7，D-P1-05-32）：`tool/call` 已经落了、调用跑完之后
    //     `tool/result` 的 append 失败（会话在这次调用里被摘掉 ⇒ `session.not_live`）⇒ 批回
    //     `Err(ToolFault::Invariant)`（消息保留 `session.*` 码名）。**半截状态**：日志里留着一条孤立的
    //     `tool/call`（没有对应的 `tool/result`），而那次调用的结果不返回（上游带 `partial`，本单元不带 ——
    //     账本 §10 例外 E13，归 T6 写）。
    let h = tools_harness();
    let body = ScriptedBody::new(|_run| {});
    let _echo = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    let (session, entered) = h.store.open_session("b28-log-failure");
    let before = session.own_events().len();
    let _detaching = h
        .tools
        .on_pre_execute(
            &h.root,
            pre_hook(move |_exec, _next| {
                // 调用已经开始（tool/call 已入日志），在策略这一步把会话摘掉 ⇒ 结算时的 tool/result 落不下去。
                entered.detach();
                Box::pin(async { Ok(PreToolDecision::Allow) })
            }),
        )
        .expect("detaching hook");
    let batch = ToolBatchInput {
        calls: vec![call_block("call-1", "echo", "{\"text\":\"a\"}")],
        scope: None,
        session: Some(session.clone()),
        cancel: CancelToken::new(),
        step: None,
        log: Some(BatchLog { turn: 1, step: 1 }),
    };
    let fault = block_on(h.tools.execute_batch(&h.root, batch))
        .expect_err("a log append failure is a batch-level invariant fault");
    assert!(
        matches!(fault, ToolFault::Invariant { .. }),
        "log append failure => ToolFault::Invariant, got {fault:?}"
    );
    assert!(
        fault.to_string().contains(ErrorCode::NotLive.as_str()),
        "the message keeps the session.* code name: {fault}"
    );
    let appended = &session.own_events()[before..];
    assert_eq!(
        appended.len(),
        1,
        "half state: one orphan tool/call is left in the log (no tool/result)"
    );
    assert_eq!(appended[0].type_name(), "tool/call");

    // 4) log 给了而会话为 None ⇒ 内部错（ToolFault::Invariant），一条调用都不跑。
    let h = tools_harness();
    let body = ScriptedBody::new(|_run| {});
    let body_calls = body.calls();
    let _echo = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    let batch = ToolBatchInput {
        calls: vec![call_block("call-1", "echo", "{\"text\":\"a\"}")],
        scope: None,
        session: None,
        cancel: CancelToken::new(),
        step: None,
        log: Some(BatchLog { turn: 1, step: 1 }),
    };
    let fault = block_on(h.tools.execute_batch(&h.root, batch))
        .expect_err("a batch log without a session is an invariant fault");
    assert!(
        matches!(fault, ToolFault::Invariant { .. }),
        "log without a session => ToolFault::Invariant, got {fault:?}"
    );
    assert_eq!(
        fault.to_string(),
        dsh_core::tools::LOG_REQUIRES_SESSION_MESSAGE,
        "the message names the missing session"
    );
    assert_eq!(
        body_calls.get(),
        0,
        "the fault settles before any call runs"
    );
}

// ---- P105-B30：检查点接线（顶层调用在体落地前 flush；fail-closed；取消改判；无会话放行）----

/// 装 P1-02 的 `sessionCheckpointPolicy` 插件（检查点策略）并回它的诊断服务。
fn mount_checkpoint_policy(h: &ToolsHarness) -> Rc<CheckpointPolicy> {
    let fiber = h
        .root
        .plugin(CheckpointPolicyPlugin, JsonValue::Null)
        .expect("mount session-checkpoint-policy");
    block_on(fiber.await_settled()).expect("session-checkpoint-policy active");
    h.root
        .get(&SESSION_CHECKPOINT_POLICY)
        .expect("sessionCheckpointPolicy service")
}

/// 装 `tools-checkpoint` 插件（注册那个 `tools/execute` 包裹层）。
fn mount_tools_checkpoint(h: &ToolsHarness) {
    let fiber = h
        .root
        .plugin(ToolsCheckpointPlugin, JsonValue::Null)
        .expect("mount tools-checkpoint");
    block_on(fiber.await_settled()).expect("tools-checkpoint active");
}

/// P105-B30：flush 成功 ⇒ 体跑；`sessions` 服务缺席 ⇒ 体**零调用** + `SessionError` +
/// `session.data_unavailable`；flush 失败 ⇒ 体零调用 + `SessionError` + `session.persistence_io`；
/// flush 期间取消 ⇒ `ABORTED_BEFORE_DISPATCH` + 体零调用；无会话 ⇒ 不检查（直接放行）。
#[test]
fn p105_b30_checkpoint_before_dispatch() {
    // 0) 源码断言：嵌套（`parent` 有值）放行的分支这一期不可达（管线的 `parent` 恒 None），但守卫必须在。
    let source = tools_source("checkpoint.rs");
    assert!(
        source.contains("exec.parent.is_some()"),
        "checkpoint.rs keeps the nested-execution bypass (unreachable in this unit, guarded by source)"
    );
    assert!(
        source.contains("before_tool_dispatch"),
        "checkpoint.rs drives P1-02's before_tool_dispatch"
    );
    assert!(
        source.contains("poll budget exhausted"),
        "the private sync driver reports an exhausted poll budget instead of panicking"
    );
    assert!(
        !source.contains("panic!"),
        "no panic on the public path of tools/checkpoint"
    );

    // 1) 顶层调用 + flush 成功 ⇒ 体跑；无会话 ⇒ 不检查（policy 的 calls 不涨）。
    let h = tools_harness();
    let policy = mount_checkpoint_policy(&h);
    let body = ScriptedBody::new(|_run| {});
    let body_calls = body.calls();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    mount_tools_checkpoint(&h);
    let (session, _entered) = h.store.open_session("b30-session");
    let mut call = call_context("call-1", "echo", json!({"text": "x"}), &CancelToken::new());
    call.session = Some(session.clone());
    let outcome = run_call(&h.tools, &h.root, call);
    assert!(
        !outcome.is_error(),
        "a successful flush lets the body land: {outcome:?}"
    );
    assert_eq!(body_calls.get(), 1, "the body ran once");
    assert_eq!(
        policy.diagnostics().calls,
        1,
        "before_tool_dispatch ran exactly once for the top-level call"
    );
    assert_eq!(policy.diagnostics().failures, 0);
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-2", "echo", json!({"text": "y"}), &CancelToken::new()),
    );
    assert!(
        !outcome.is_error(),
        "a call without a session is not gated: {outcome:?}"
    );
    assert_eq!(body_calls.get(), 2);
    assert_eq!(
        policy.diagnostics().calls,
        1,
        "no session => no checkpoint at all (the wrapper calls next() directly)"
    );

    // 2) sessions 服务缺席 ⇒ 体零调用 + SessionError + session.data_unavailable（fail-closed）。
    let h = tools_harness();
    let policy = mount_checkpoint_policy(&h);
    let body = ScriptedBody::new(|_run| {});
    let body_calls = body.calls();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    mount_tools_checkpoint(&h);
    let (session, _entered) = h.store.open_session("b30-no-sessions");
    block_on(h.store.sessions_fiber.dispose());
    let mut call = call_context("call-1", "echo", json!({"text": "x"}), &CancelToken::new());
    call.session = Some(session);
    let outcome = run_call(&h.tools, &h.root, call);
    let failure = outcome
        .failure()
        .expect("a failed checkpoint settles as a failure");
    assert_eq!(
        failure.info.as_ref().map(|info| info.name.as_str()),
        Some("SessionError"),
        "the checkpoint failure is a SessionError"
    );
    assert_eq!(
        failure.info.as_ref().map(|info| info.code.as_str()),
        Some(ErrorCode::DataUnavailable.as_str()),
        "the code stays in the dsh session.* table (session.data_unavailable)"
    );
    assert!(
        failure.message.contains("session.data_unavailable"),
        "the message keeps the code name: {}",
        failure.message
    );
    assert_eq!(body_calls.get(), 0, "fail-closed: the body never runs");
    assert_eq!(policy.diagnostics().calls, 1);
    assert_eq!(policy.diagnostics().failures, 1);

    // 3) flush 失败 ⇒ 体零调用 + SessionError + session.persistence_io（真 I/O 失败的替身：一个失败的 flush 监听）。
    let h = tools_harness();
    let policy = mount_checkpoint_policy(&h);
    let body = ScriptedBody::new(|_run| {});
    let body_calls = body.calls();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    mount_tools_checkpoint(&h);
    let (session, _entered) = h.store.open_session("b30-flush-failure");
    let _failing = on_session_flush(&h.root, |_session| {
        Box::pin(async {
            Err(DshError::new(
                ErrorCode::PersistenceIo,
                "the flush listener failed to persist",
            ))
        })
    })
    .expect("mount a failing session/flush listener");
    let mut call = call_context("call-1", "echo", json!({"text": "x"}), &CancelToken::new());
    call.session = Some(session);
    let outcome = run_call(&h.tools, &h.root, call);
    let failure = outcome
        .failure()
        .expect("a failed flush settles as a failure");
    assert_eq!(
        failure.info.as_ref().map(|info| info.name.as_str()),
        Some("SessionError")
    );
    assert_eq!(
        failure.info.as_ref().map(|info| info.code.as_str()),
        Some(ErrorCode::PersistenceIo.as_str()),
        "the flush error's own code is carried through (session.persistence_io)"
    );
    assert!(
        failure.message.contains("session.persistence_io"),
        "the message keeps the code name: {}",
        failure.message
    );
    assert_eq!(body_calls.get(), 0, "fail-closed: the body never runs");
    assert_eq!(policy.diagnostics().failures, 1);

    // 4) **flush 期间**取消（真造：一个在 flush 回调里触发调用方令牌的 session/flush 监听）⇒
    //    ABORTED_BEFORE_DISPATCH + 体零调用（取消压过一切）。走的是 `checkpoint_once` 的 **flush 之后复查**
    //    那条分支（入口的 check_cancel 此时还是干净的：令牌是在 flush 里才触发的）。
    let h = tools_harness();
    let policy = mount_checkpoint_policy(&h);
    let body = ScriptedBody::new(|_run| {});
    let body_calls = body.calls();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    mount_tools_checkpoint(&h);
    let (session, _entered) = h.store.open_session("b30-cancel-during-flush");
    let cancel = CancelToken::new();
    let _cancelling = on_session_flush(&h.root, {
        let cancel = cancel.clone();
        move |_session| {
            // 令牌在 flush 回调里被触发（调用方在等落盘的那一刻撤了）—— 入口那次检查还是干净的。
            cancel.cancel(CancelReason::Caller);
            Box::pin(async { Ok(()) })
        }
    })
    .expect("mount a cancelling session/flush listener");
    assert!(
        !cancel.is_cancelled(),
        "the token is still clean when the call enters the pipeline"
    );
    let mut call = call_context("call-1", "echo", json!({"text": "x"}), &cancel);
    call.session = Some(session);
    let outcome = run_call(&h.tools, &h.root, call);
    assert_failure(
        &outcome,
        "tool call aborted before dispatch",
        Some((
            ABORT_ERROR_NAME,
            ToolErrorCode::AbortedBeforeDispatch.as_str(),
        )),
    );
    assert_eq!(
        body_calls.get(),
        0,
        "the body never runs on a cancelled checkpoint"
    );
    assert_eq!(
        policy.diagnostics().failures,
        1,
        "the policy counted the cancelled checkpoint as a failure (P1-02's own accounting)"
    );

    // 5) 插件要求 tools 服务（先装 ToolsPlugin 再装 tools-checkpoint）。
    let root = cordis_core::Context::root();
    let err = match root.plugin(ToolsCheckpointPlugin, JsonValue::Null) {
        Err(err) => err.to_string(),
        Ok(fiber) => block_on(fiber.await_settled())
            .expect_err("tools-checkpoint requires the tools service")
            .to_string(),
    };
    assert!(
        err.contains("tools"),
        "the load failure names the missing service: {err}"
    );
}
