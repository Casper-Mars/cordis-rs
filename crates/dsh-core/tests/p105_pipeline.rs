//! P1-05 / T3 的管线账本用例（方案 §9.1 / 附录 A：P105-B6 / B11–B17 / B19–B21 / B24–B27）。
//!
//! 15 个用例名逐字是账本的用例列（T6 登记账本时按名比对）：
//! `p105_b6_execution_shape` / `p105_b11_scoped_listener_admission` / `p105_b12_pre_execute_waterfall` /
//! `p105_b13_guards_monotonic` / `p105_b14_ask_resolution` / `p105_b15_execute_wrapper_signal` /
//! `p105_b16_post_execute_decision` / `p105_b17_result_observers` / `p105_b19_failure_result_shape` /
//! `p105_b20_cancellation_result_shape` / `p105_b21_cancel_beats_denial_and_success` /
//! `p105_b24_unknown_tool` / `p105_b25_step_declarations` / `p105_b26_deferred_contexts` /
//! `p105_b27_conclude_turn`。
//!
//! 断言只写码（`ToolErrorCode::as_str()`）+ 文案片段 + 写死的期望序列（方案 §9.5）。
//! 超时（`TOOL_TIMEOUT`）归 T4（`p105_timeout_batch.rs` 的 `p105_b22_timeout_result`），本文件不写。
//!
//! **T4 补齐的两条断言**（同一条管线接线上 T3 漏掉的两个分支；不进账本用例列）：0a 的非无损 JSON 参数
//! 闸门（`p105_argument_gate_non_lossless`）与 `PreToolDecision::Cancel` 分支（`p105_pre_execute_cancel_decision`）。

mod support;

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

use cordis_core::LogLevel;
use dsh_core::cancel::{CancelReason, CancelToken};
use dsh_core::scope::{create_scope, CreateScopeOptions, ScopeKey};
use dsh_core::tools::approval::{ApprovalOutcome, ApprovalRequest};
use dsh_core::tools::clock::{deadline_for, SystemToolClock, ToolClock};
use dsh_core::tools::pipeline::{ScheduledTool, ToolExecutionPipeline, ToolExecutionSource};
use dsh_core::tools::result::{
    ABORT_ERROR_NAME, APPROVAL_ERROR_NAME, REGISTRY_UNAVAILABLE_ERROR_NAME, TIMEOUT_ERROR_NAME,
    TOOL_NOT_FOUND_ERROR_NAME,
};
use dsh_core::tools::{
    ToolErrorCode, ToolErrorInfo, ToolExecution, ToolFailure, ToolOutcome, HOOK_RESULT,
};
use dsh_core::values::ToolCallId;
use serde_json::json;
use support::runtime::{block_on, user_message};
use support::tools::{
    assert_failure, call_context, call_log, content_texts, execute_hook, expect_success,
    log_entries, log_event, logging_guard, mount_approval, pre_hook, run_call, scripted_tool,
    short_circuit_execute, step_declarations, success_outcome, success_tool, tools_harness,
    with_scope, ObserverHook, PostHook, PostScript, PreHook, PreScript, ScriptedApproval,
    ScriptedBody,
};

/// 读一个 `src/tools/*.rs` 的源码（源码断言用）。
fn tools_source(file: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src/tools")
        .join(file);
    fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {path:?}: {err}"))
}

/// 带 scope + session 的 ask 调用夹具：挂一个回给定四态的审批端口，回（结果、序列表、收到的请求）。
fn ask_case(
    outcome: ApprovalOutcome,
    cancel_in_request: bool,
) -> (
    ToolOutcome,
    support::tools::CallLog,
    Rc<RefCell<Vec<ApprovalRequest>>>,
) {
    let h = tools_harness();
    let log = call_log();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");
    let _ask = h
        .tools
        .on_pre_execute(
            &h.root,
            Rc::new(PreHook::new(
                "ask",
                log.clone(),
                PreScript::Ask {
                    reason: Some("b14 reason".to_string()),
                    display_reason: Some("approve?".to_string()),
                },
            )),
        )
        .expect("ask hook");
    let cancel = CancelToken::new();
    let approval = if cancel_in_request {
        Rc::new(ScriptedApproval::cancelling(
            outcome,
            log.clone(),
            cancel.clone(),
        ))
    } else {
        Rc::new(ScriptedApproval::new(outcome, log.clone()))
    };
    let requests = approval.requests();
    let _mount = mount_approval(&h.root, approval.clone());
    let key = ScopeKey::new();
    let _scope = create_scope(&h.root, key.clone(), &CreateScopeOptions::default()).expect("scope");
    let (session, _entered) = h.store.open_session("b14-session");
    let mut call = call_context("call-ask", "echo", json!({"text": "x"}), &cancel);
    call.scope = Some(key);
    call.session = Some(session);
    let outcome = run_call(&h.tools, &h.root, call);
    (outcome, log, requests)
}

// ---- 重入（方案 §6.14）：execute 钩子里再调 execute_call（嵌套）本期不支持 ----

/// 方案 §6.14：`tools/execute` 的钩子里再调 `execute_call`（嵌套）本期不支持 —— 那次嵌套调用**不跑体**、
/// 落成 `TOOL_CONTEXT_UNAVAILABLE` 的失败结果（与「体缺上下文」同码，不新造码），外层调用照常落定。
#[test]
fn p105_nested_execution_unsupported() {
    let h = tools_harness();
    let log = call_log();
    let nested_outcomes: Rc<RefCell<Vec<ToolOutcome>>> = Rc::new(RefCell::new(Vec::new()));
    let body = ScriptedBody::new({
        let log = log.clone();
        move |_run| log_event(&log, "body")
    });
    let body_calls = body.calls();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    let service = h.tools.clone();
    let root = h.root.clone();
    let recorded = nested_outcomes.clone();
    let wrapper_log = log.clone();
    let _wrapper = h
        .tools
        .on_execute(
            &h.root,
            execute_hook(move |_exec, next| {
                let service = service.clone();
                let root = root.clone();
                let recorded = recorded.clone();
                let log = wrapper_log.clone();
                Box::pin(async move {
                    log_event(&log, "exec:nested");
                    let nested = service
                        .execute_call(
                            &root,
                            call_context(
                                "call-nested",
                                "echo",
                                json!({"text": "inner"}),
                                &CancelToken::new(),
                            ),
                        )
                        .await;
                    recorded.borrow_mut().push(nested);
                    next.call().await
                })
            }),
        )
        .expect("execute wrapper");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context(
            "call-outer",
            "echo",
            json!({"text": "x"}),
            &CancelToken::new(),
        ),
    );
    assert!(
        !outcome.is_error(),
        "the outer call still settles normally: {outcome:?}"
    );
    let nested = nested_outcomes.borrow().clone();
    assert_eq!(nested.len(), 1, "the nested call settles with one result");
    let failure = nested[0]
        .failure()
        .expect("the nested call fails without running a body");
    assert_eq!(
        failure.message,
        "nested tool execution is not supported in this unit; PTC lands in batch 2"
    );
    assert_eq!(
        failure.info.as_ref().map(|info| info.name.as_str()),
        Some("ToolContextUnavailableError")
    );
    assert_eq!(
        failure.info.as_ref().map(|info| info.code.as_str()),
        Some(ToolErrorCode::ToolContextUnavailable.as_str())
    );
    assert_eq!(nested[0].value(), None);
    assert_eq!(
        body_calls.get(),
        1,
        "the nested call never runs the body; only the outer call does"
    );
    assert_eq!(
        log_entries(&log),
        vec!["exec:nested", "body"],
        "the nested call fails before any policy or body of its own"
    );
    assert_eq!(
        h.tools.diagnostics().executions,
        1,
        "only the outer call is counted (the nested call settles before running)"
    );
}

// ---- P105-B6：执行上下文（callId / rootCallId / name / 参数 / 作用域 / 定义 / 令牌）----

/// P105-B6：`root_call_id` 缺省 = `call_id`（给了就用）；`definition` 是**策略开始前**捕获的那一份；
/// 令牌每次调用自增（两次调用不相等）。
#[test]
fn p105_b6_execution_shape() {
    let h = tools_harness();
    let log = call_log();
    let hook = Rc::new(PreHook::new("b6", log.clone(), PreScript::Next));
    let _hook = h
        .tools
        .on_pre_execute(&h.root, hook.clone())
        .expect("on_pre_execute");
    let definition = Rc::new(success_tool("echo"));
    let _registered = h
        .tools
        .register(&h.root, definition.clone())
        .expect("register echo");

    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-1", "echo", json!({"text": "hi"}), &CancelToken::new()),
    );
    assert!(!outcome.is_error(), "the call succeeds: {outcome:?}");
    let seen = hook.seen();
    let seen = seen.borrow();
    let first = &seen[0];
    assert_eq!(first.call_id.as_str(), "call-1");
    assert_eq!(
        first.root_call_id, first.call_id,
        "root_call_id defaults to call_id"
    );
    assert_eq!(first.name, "echo");
    assert_eq!(first.arguments, json!({"text": "hi"}));
    assert_eq!(first.scope, None);
    assert!(first.session.is_none(), "session defaults to None");
    assert_eq!(first.parent, None);
    assert!(
        first
            .definition
            .as_ref()
            .is_some_and(|captured| Rc::ptr_eq(captured, &definition)),
        "definition is the one captured before policy begins"
    );
    let first_token = first.token;
    drop(seen);

    // 调用二：`root_call_id` 给了就用；令牌每次调用自增。
    let mut call = call_context("call-2", "echo", json!({"text": "yo"}), &CancelToken::new());
    call.root_call_id = Some(ToolCallId::new("root-9").expect("root id"));
    let outcome = run_call(&h.tools, &h.root, call);
    assert!(!outcome.is_error(), "the second call succeeds: {outcome:?}");
    let seen = hook.seen();
    let seen = seen.borrow();
    let second = &seen[1];
    assert_eq!(second.root_call_id.as_str(), "root-9");
    assert_ne!(second.token, first_token, "each call mints a fresh token");
    assert!(
        second.token.value() > first_token.value(),
        "the execution token increments per call"
    );
    assert_eq!(second.call_id.as_str(), "call-2");
}

// ---- P105-B11：作用域内监听只收本作用域的调用 ----

/// P105-B11：挂在 `a` 的 `pre-execute` 钩子只收 `a` 的调用（钩子自己记调用次数）；挂在 `a` 的
/// `tools/result` 观察者同理；上级作用域 `p` 的钩子收到下级（`a` / `b`）的调用；同层近者在前。
#[test]
fn p105_b11_scoped_listener_admission() {
    let h = tools_harness();
    let log = call_log();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");

    let p_key = ScopeKey::new();
    let p_scope =
        create_scope(&h.root, p_key.clone(), &CreateScopeOptions::default()).expect("p scope");
    let a_key = ScopeKey::new();
    let a_scope = create_scope(
        &h.root,
        a_key.clone(),
        &CreateScopeOptions {
            parent: Some(p_key.clone()),
        },
    )
    .expect("a scope");
    let b_key = ScopeKey::new();
    let b_scope = create_scope(
        &h.root,
        b_key.clone(),
        &CreateScopeOptions {
            parent: Some(p_key.clone()),
        },
    )
    .expect("b scope");

    let scoped = Rc::new(PreHook::new("a", log.clone(), PreScript::Next));
    let _a_hook = h
        .tools
        .on_pre_execute(a_scope.ctx(), scoped.clone())
        .expect("a pre hook");
    let parent = Rc::new(PreHook::new("p", log.clone(), PreScript::Next));
    let _p_hook = h
        .tools
        .on_pre_execute(p_scope.ctx(), parent.clone())
        .expect("p pre hook");
    let observer = Rc::new(ObserverHook::new("a", log.clone()));
    let _a_observer = h
        .tools
        .on_result(a_scope.ctx(), observer.clone())
        .expect("a observer");

    let call_a = with_scope(
        call_context("call-a", "echo", json!({"text": "a"}), &CancelToken::new()),
        &a_key,
    );
    let outcome_a = run_call(&h.tools, a_scope.ctx(), call_a);
    assert!(
        !outcome_a.is_error(),
        "scope a call succeeds: {outcome_a:?}"
    );
    assert_eq!(
        scoped.calls().get(),
        1,
        "a's scoped pre hook receives a's call"
    );
    assert_eq!(
        parent.calls().get(),
        1,
        "the parent scope's hook receives its child's call"
    );
    assert_eq!(
        observer.outcomes().borrow().as_slice(),
        std::slice::from_ref(&outcome_a),
        "a's result observer receives a's call"
    );
    assert_eq!(
        log_entries(&log),
        vec!["pre:a", "pre:p", "pre:p:after", "pre:a:after", "result:a",],
        "the call's own scope runs first, then the parent chain, then the result observers"
    );

    let call_b = with_scope(
        call_context("call-b", "echo", json!({"text": "b"}), &CancelToken::new()),
        &b_key,
    );
    let outcome_b = run_call(&h.tools, b_scope.ctx(), call_b);
    assert!(
        !outcome_b.is_error(),
        "scope b call succeeds: {outcome_b:?}"
    );
    assert_eq!(
        scoped.calls().get(),
        1,
        "a's scoped pre hook does not receive b's call"
    );
    assert_eq!(
        parent.calls().get(),
        2,
        "the parent scope's hook receives both children's calls"
    );
    assert_eq!(
        observer.outcomes().borrow().len(),
        1,
        "a's result observer does not receive b's call"
    );
    assert_eq!(
        log_entries(&log),
        vec![
            "pre:a",
            "pre:p",
            "pre:p:after",
            "pre:a:after",
            "result:a",
            "pre:p",
            "pre:p:after",
        ],
        "only the parent scope's hook runs for b"
    );
}

// ---- P105-B12：tools/pre-execute 四态决策（allow / deny / cancel / ask），next() = 放行 ----

/// P105-B12：三个钩子的期望序列；第三个不调 `next` 回 `Deny` ⇒ 后面的钩子与体都没跑；
/// `next` 两次 ⇒ `Invariant` 的失败结果；`deny` 带 / 不带 `info` 两种结果形状。
#[test]
fn p105_b12_pre_execute_waterfall() {
    // 三个 pre 钩子的期望序列写死（注册序 → 逆序回卷 → 体）。
    let h = tools_harness();
    let log = call_log();
    let body = ScriptedBody::new({
        let log = log.clone();
        move |_run| log_event(&log, "body")
    });
    let _tool = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    for label in ["pre-1", "pre-2", "pre-3"] {
        let _hook = h
            .tools
            .on_pre_execute(
                &h.root,
                Rc::new(PreHook::new(label, log.clone(), PreScript::Next)),
            )
            .expect("pre hook");
    }
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-1", "echo", json!({"text": "x"}), &CancelToken::new()),
    );
    assert!(
        !outcome.is_error(),
        "all three pre hooks allow: {outcome:?}"
    );
    assert_eq!(
        log_entries(&log),
        vec![
            "pre:pre-1",
            "pre:pre-2",
            "pre:pre-3",
            "pre:pre-3:after",
            "pre:pre-2:after",
            "pre:pre-1:after",
            "body",
        ],
        "the three pre hooks run in registration order and unwind in reverse before the body"
    );

    // 第三个不调 next 回 Deny ⇒ 后面的钩子与体都没跑（post-execute 仍跑）。
    let h = tools_harness();
    let log = call_log();
    let body = ScriptedBody::new({
        let log = log.clone();
        move |_run| log_event(&log, "body")
    });
    let body_calls = body.calls();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    for label in ["pre-1", "pre-2"] {
        let _hook = h
            .tools
            .on_pre_execute(
                &h.root,
                Rc::new(PreHook::new(label, log.clone(), PreScript::Next)),
            )
            .expect("pre hook");
    }
    let _deny = h
        .tools
        .on_pre_execute(
            &h.root,
            Rc::new(PreHook::new(
                "pre-3",
                log.clone(),
                PreScript::Deny {
                    reason: "not allowed".to_string(),
                    info: None,
                },
            )),
        )
        .expect("denying hook");
    let _after = h
        .tools
        .on_pre_execute(
            &h.root,
            Rc::new(PreHook::new("pre-4", log.clone(), PreScript::Next)),
        )
        .expect("hook after the denial");
    let _post = h
        .tools
        .on_post_execute(
            &h.root,
            Rc::new(PostHook::new("post", log.clone(), PostScript::Next)),
        )
        .expect("post hook");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-2", "echo", json!({"text": "x"}), &CancelToken::new()),
    );
    assert_eq!(
        body_calls.get(),
        0,
        "the body does not run after a pre-execute deny"
    );
    assert_eq!(
        log_entries(&log),
        vec![
            "pre:pre-1",
            "pre:pre-2",
            "pre:pre-3",
            "pre:pre-2:after",
            "pre:pre-1:after",
            "post:post",
        ],
        "hooks after the denying one and the body never run; post-execute still runs"
    );
    assert_failure(&outcome, "not allowed", None);

    // `deny` 带 info 的形状：`info` 逐字段进失败结果。
    let h = tools_harness();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");
    let _deny = h
        .tools
        .on_pre_execute(
            &h.root,
            Rc::new(PreHook::new(
                "deny",
                call_log(),
                PreScript::Deny {
                    reason: "needs a different tool".to_string(),
                    info: Some(ToolErrorInfo::new("PolicyError", "E_POLICY")),
                },
            )),
        )
        .expect("denying hook");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-3", "echo", json!({"text": "x"}), &CancelToken::new()),
    );
    assert_failure(
        &outcome,
        "needs a different tool",
        Some(("PolicyError", "E_POLICY")),
    );

    // `next` 调两次 ⇒ 链回内部错并落成该调用的失败结果（体零调用）。
    let h = tools_harness();
    let log = call_log();
    let body = ScriptedBody::new({
        let log = log.clone();
        move |_run| log_event(&log, "body")
    });
    let body_calls = body.calls();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    let _first = h
        .tools
        .on_pre_execute(
            &h.root,
            Rc::new(PreHook::new("outer", log.clone(), PreScript::Next)),
        )
        .expect("outer hook");
    let _twice = h
        .tools
        .on_pre_execute(
            &h.root,
            Rc::new(PreHook::new("twice", log.clone(), PreScript::NextTwice)),
        )
        .expect("next-twice hook");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-4", "echo", json!({"text": "x"}), &CancelToken::new()),
    );
    assert_eq!(
        body_calls.get(),
        0,
        "the body never runs when next is called twice"
    );
    let failure = outcome.failure().expect("an invariant failure");
    assert!(
        failure.message.contains("next was called more than once"),
        "message: {}",
        failure.message
    );
    assert!(
        failure.message.starts_with("tools/pre-execute "),
        "the message names the event: {}",
        failure.message
    );
    assert_eq!(failure.info, None);
    assert_eq!(
        content_texts(outcome.content()),
        vec![format!("Error: {}", failure.message)]
    );
}

// ---- P105-B13：守卫在策略与审批之后、单调拒绝 ----

/// P105-B13：守卫在 pre-execute 与审批**之后**被调（记录顺序）；策略已 `deny` 时守卫不被调；
/// 多个守卫取**第一个**拒绝；守卫拒绝的 `info` 可省 / 可给两种形状。
#[test]
fn p105_b13_guards_monotonic() {
    // 顺序：pre-execute（回 Ask）→ 审批（放行）→ 守卫（第一个拒绝，后面的不再求值）。
    let h = tools_harness();
    let log = call_log();
    let _ask = h
        .tools
        .on_pre_execute(
            &h.root,
            Rc::new(PreHook::new(
                "pre",
                log.clone(),
                PreScript::Ask {
                    reason: Some("why".to_string()),
                    display_reason: None,
                },
            )),
        )
        .expect("ask hook");
    let approval = Rc::new(ScriptedApproval::new(
        ApprovalOutcome::AllowedOnce,
        log.clone(),
    ));
    let _mount = mount_approval(&h.root, approval.clone());
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");
    let _g1 = h
        .tools
        .guard(
            &h.root,
            logging_guard(
                "g1",
                log.clone(),
                Some(dsh_core::tools::ToolGuardDenial {
                    reason: "first denial".to_string(),
                    info: None,
                }),
            ),
        )
        .expect("g1");
    let _g2 = h
        .tools
        .guard(
            &h.root,
            logging_guard(
                "g2",
                log.clone(),
                Some(dsh_core::tools::ToolGuardDenial {
                    reason: "second denial".to_string(),
                    info: Some(ToolErrorInfo::new("GuardError", "E_GUARD")),
                }),
            ),
        )
        .expect("g2");
    let key = ScopeKey::new();
    let _scope = create_scope(&h.root, key.clone(), &CreateScopeOptions::default()).expect("scope");
    let (session, _entered) = h.store.open_session("b13-session");
    let mut call = call_context("call-1", "echo", json!({"text": "x"}), &CancelToken::new());
    call.scope = Some(key);
    call.session = Some(session);
    let outcome = run_call(&h.tools, &h.root, call);
    assert_eq!(
        log_entries(&log),
        vec!["pre:pre", "approval", "guard:g1"],
        "guards run after pre-execute and approval; the first denial stops the rest"
    );
    assert_failure(&outcome, "first denial", None);

    // 策略已 deny ⇒ 守卫不被调；体零调用。
    let h = tools_harness();
    let log = call_log();
    let _deny = h
        .tools
        .on_pre_execute(
            &h.root,
            Rc::new(PreHook::new(
                "deny",
                log.clone(),
                PreScript::Deny {
                    reason: "policy says no".to_string(),
                    info: None,
                },
            )),
        )
        .expect("deny hook");
    let _g = h
        .tools
        .guard(&h.root, logging_guard("g", log.clone(), None))
        .expect("guard");
    let body = ScriptedBody::new({
        let log = log.clone();
        move |_run| log_event(&log, "body")
    });
    let body_calls = body.calls();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-2", "echo", json!({"text": "x"}), &CancelToken::new()),
    );
    assert!(
        outcome.is_error(),
        "a policy deny fails the call: {outcome:?}"
    );
    assert_eq!(
        log_entries(&log),
        vec!["pre:deny"],
        "no guard is evaluated after a policy deny"
    );
    assert_eq!(body_calls.get(), 0, "the body never runs after a deny");
    assert_failure(&outcome, "policy says no", None);

    // 守卫回 `{reason, info}` 的形状：`info` 逐字段进失败结果；多个守卫里只有拒绝的那个被调。
    let h = tools_harness();
    let log = call_log();
    let body = ScriptedBody::new({
        let log = log.clone();
        move |_run| log_event(&log, "body")
    });
    let body_calls = body.calls();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    let _allow = h
        .tools
        .guard(&h.root, logging_guard("allow", log.clone(), None))
        .expect("allowing guard");
    let _deny = h
        .tools
        .guard(
            &h.root,
            logging_guard(
                "deny",
                log.clone(),
                Some(dsh_core::tools::ToolGuardDenial {
                    reason: "guarded".to_string(),
                    info: Some(ToolErrorInfo::new("GuardError", "E_GUARD")),
                }),
            ),
        )
        .expect("denying guard");
    let _later = h
        .tools
        .guard(
            &h.root,
            logging_guard(
                "later",
                log.clone(),
                Some(dsh_core::tools::ToolGuardDenial {
                    reason: "never reached".to_string(),
                    info: None,
                }),
            ),
        )
        .expect("later guard");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-3", "echo", json!({"text": "x"}), &CancelToken::new()),
    );
    assert_failure(&outcome, "guarded", Some(("GuardError", "E_GUARD")));
    assert_eq!(body_calls.get(), 0);
    assert_eq!(
        log_entries(&log),
        vec!["guard:allow", "guard:deny"],
        "guards are evaluated in registration order until the first denial"
    );
}

// ---- P105-B14：ask → 审批四态；缺审批服务 / 缺作用域 / 缺会话 ⇒ APPROVAL_UNAVAILABLE ----

/// P105-B14：没挂服务 ⇒ `APPROVAL_UNAVAILABLE` + 消息片段；挂一个夹具端口，`AllowedOnce` /
/// `Rejected` / `Cancelled` / `Unavailable` 四条结果各断言码；`Cancelled` + 调用方也取消 ⇒
/// `ABORTED_BEFORE_DISPATCH`。
#[test]
fn p105_b14_ask_resolution() {
    // 没挂审批服务。
    let h = tools_harness();
    let log = call_log();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");
    let _ask = h
        .tools
        .on_pre_execute(
            &h.root,
            Rc::new(PreHook::new(
                "ask",
                log.clone(),
                PreScript::Ask {
                    reason: None,
                    display_reason: None,
                },
            )),
        )
        .expect("ask hook");
    let key = ScopeKey::new();
    let _scope = create_scope(&h.root, key.clone(), &CreateScopeOptions::default()).expect("scope");
    let (session, _entered) = h.store.open_session("b14-unmounted");
    let mut call = call_context(
        "call-unmounted",
        "echo",
        json!({"text": "x"}),
        &CancelToken::new(),
    );
    call.scope = Some(key.clone());
    call.session = Some(session.clone());
    let outcome = run_call(&h.tools, &h.root, call);
    assert_failure(
        &outcome,
        "tool \"echo\" requires approval (not yet supported)",
        Some((
            APPROVAL_ERROR_NAME,
            ToolErrorCode::ApprovalUnavailable.as_str(),
        )),
    );
    assert_eq!(
        log_entries(&log),
        vec!["pre:ask"],
        "without an approval port no approval is consulted and no body runs"
    );

    // 挂了服务但调用没有作用域 / 没有会话 ⇒ 同一条缺省拒绝，端口不被问。
    let h = tools_harness();
    let log = call_log();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");
    let _ask = h
        .tools
        .on_pre_execute(
            &h.root,
            Rc::new(PreHook::new(
                "ask",
                log.clone(),
                PreScript::Ask {
                    reason: None,
                    display_reason: None,
                },
            )),
        )
        .expect("ask hook");
    let approval = Rc::new(ScriptedApproval::new(
        ApprovalOutcome::AllowedOnce,
        log.clone(),
    ));
    let requests = approval.requests();
    let _mount = mount_approval(&h.root, approval.clone());
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context(
            "call-unscoped",
            "echo",
            json!({"text": "x"}),
            &CancelToken::new(),
        ),
    );
    assert_failure(
        &outcome,
        "tool \"echo\" requires approval (not yet supported)",
        Some((
            APPROVAL_ERROR_NAME,
            ToolErrorCode::ApprovalUnavailable.as_str(),
        )),
    );
    assert!(
        requests.borrow().is_empty(),
        "the approval port is not consulted when the call has no scope or session"
    );

    // AllowedOnce ⇒ 放行，端口收到完整的请求。
    let (outcome, log, requests) = ask_case(ApprovalOutcome::AllowedOnce, false);
    assert!(!outcome.is_error(), "allowed-once proceeds: {outcome:?}");
    assert_eq!(log_entries(&log), vec!["pre:ask", "approval"]);
    let recorded = requests.borrow();
    assert_eq!(recorded.len(), 1, "the approval port is asked exactly once");
    assert_eq!(recorded[0].tool_name, "echo");
    assert_eq!(recorded[0].call_id.as_str(), "call-ask");
    assert_eq!(recorded[0].reason.as_deref(), Some("b14 reason"));
    assert_eq!(recorded[0].display_reason.as_deref(), Some("approve?"));
    assert!(
        recorded[0].scope.is_some(),
        "the request carries the call's scope"
    );
    assert!(
        recorded[0].session.is_some(),
        "the request carries the call's session"
    );
    drop(recorded);

    // Rejected ⇒ APPROVAL_REJECTED。
    let (outcome, _log, _requests) = ask_case(ApprovalOutcome::Rejected, false);
    assert_failure(
        &outcome,
        "the user rejected tool \"echo\"",
        Some((
            APPROVAL_ERROR_NAME,
            ToolErrorCode::ApprovalRejected.as_str(),
        )),
    );

    // Cancelled（调用方没取消）⇒ APPROVAL_CANCELLED。
    let (outcome, _log, _requests) = ask_case(ApprovalOutcome::Cancelled, false);
    assert_failure(
        &outcome,
        "approval for tool \"echo\" was cancelled",
        Some((
            APPROVAL_ERROR_NAME,
            ToolErrorCode::ApprovalCancelled.as_str(),
        )),
    );

    // Unavailable ⇒ APPROVAL_UNAVAILABLE。
    let (outcome, _log, _requests) = ask_case(ApprovalOutcome::Unavailable, false);
    assert_failure(
        &outcome,
        "tool \"echo\" requires approval, but no approval channel is available",
        Some((
            APPROVAL_ERROR_NAME,
            ToolErrorCode::ApprovalUnavailable.as_str(),
        )),
    );

    // Cancelled + 调用方也取消 ⇒ ABORTED_BEFORE_DISPATCH（不是 APPROVAL_CANCELLED）。
    let (outcome, _log, _requests) = ask_case(ApprovalOutcome::Cancelled, true);
    assert_failure(
        &outcome,
        "tool call aborted before dispatch",
        Some(("AbortError", ToolErrorCode::AbortedBeforeDispatch.as_str())),
    );
}

// ---- P105-B15：tools/execute 包裹层（只能换 signal / 不能摘掉调用方取消 / 身份不可变）----

/// P105-B15：包裹层不调 `next` 直接回结果 ⇒ 体零调用；包裹层与体看到同一份身份（token / call_id /
/// name / arguments）；调用方取消后包裹层回成功 ⇒ 结果仍是 `ABORTED`；**更紧的死亡线生效**
/// （`ExecuteNext::with_deadline` ⇒ 体从 `run.deadline()` 看到换过的那一条、管线 3e 按它判超时；
/// 包裹层改不松 —— 定义上的预算仍在，两条取更早到点的那一条）；源码断言：包裹层拿不到可改的取消令牌
/// （`tools/hooks.rs` 不 import `cancel` 模块、钩子拿 `&ToolExecution` 只读视图、换的入口只有 deadline 一个）。
///
/// **§6.4 的五条（v1.7，D-P1-05-29）逐条落在本用例**：
/// ① 只能更紧：5) 预算 1000ms + 包裹层 0ms ⇒ 生效的是 0ms；5c) 预算 0ms + 包裹层 5000ms ⇒ 生效的仍是 0ms
///    （给松了不报错、也不放宽）；5d) 工具没预算时用包裹层给的那条。
/// ② 体看到生效那条：5)/5c)/5d) 里体读 `run.deadline()`（`timeout_ms()` / `remaining_ms()` / `expired()`）。
/// ③ 判定与文案都用生效那条：5) 的 `TOOL_TIMEOUT` 文案是 `timed out after 0ms`（不是定义上的 1000ms）；
///    `complete` 第 5 步同一条（`p105_timeout_rechecked_after_post_execute` 证时间预算；生效预算同源于 3c）。
/// ④ 包裹层不读 `timeout_ms`：源码断言在 `p105_b22_timeout_result`（`src/tools/*.rs` 里除 `clock.rs` /
///    `definition.rs` 外没有那个字段名，只允许 `deadline.timeout_ms()` 存取器）。
/// ⑤ 令牌不可换：1) 的源码断言（`hooks.rs` 不 import `cancel`、next 上只有 `call` 与 `with_deadline`）+ 4) 的
///    「包裹层回成功也仍 ABORTED」。
#[test]
fn p105_b15_execute_wrapper_signal() {
    // 1) 源码断言：包裹层拿不到可改的取消令牌。
    let hooks_source = tools_source("hooks.rs");
    assert!(
        !hooks_source.contains("use crate::cancel"),
        "tools/hooks.rs never imports the cancel module (no way to swap or mint a token)"
    );
    assert!(
        !hooks_source.contains("&mut ToolExecution"),
        "wrappers see the execution through a shared reference only"
    );
    assert!(
        hooks_source.contains("exec: &ToolExecution,"),
        "ExecuteHook::on_execute takes the execution read-only"
    );
    // 包裹层拿不到可改的取消令牌：`next` 句柄上的能力只有「走下一环」与「换死亡线」两个。
    assert!(
        hooks_source.contains("pub fn with_deadline"),
        "ExecuteNext::with_deadline is the one narrow entry (T4 rework)"
    );
    assert!(
        !hooks_source.contains("fn with_cancel") && !hooks_source.contains("fn set_cancel"),
        "the next handle has no API to swap the cancel token"
    );
    let execution_source = tools_source("execution.rs");
    for setter in [
        "fn set_cancel",
        "fn replace_cancel",
        "fn with_cancel",
        "cancel: &mut",
    ] {
        assert!(
            !execution_source.contains(setter),
            "execution.rs has no API to replace the cancel token ({setter})"
        );
    }
    assert!(
        execution_source.contains("pub fn cancel(&self) -> &CancelToken"),
        "the run context exposes the caller token read-only"
    );

    // 2) 包裹层不调 next 直接回结果 ⇒ 体零调用；包裹层的结果按捕获的定义归一。
    let h = tools_harness();
    let log = call_log();
    let body = ScriptedBody::new({
        let log = log.clone();
        move |_run| log_event(&log, "body")
    });
    let body_calls = body.calls();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    let _wrapper = h
        .tools
        .on_execute(
            &h.root,
            short_circuit_execute(
                "short",
                log.clone(),
                success_outcome(
                    json!({"echo": "short"}),
                    vec![support::tools::text_block("short")],
                ),
            ),
        )
        .expect("execute wrapper");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context(
            "call-short",
            "echo",
            json!({"text": "x"}),
            &CancelToken::new(),
        ),
    );
    assert_eq!(
        body_calls.get(),
        0,
        "a wrapper that does not call next short-circuits the body"
    );
    assert_eq!(log_entries(&log), vec!["exec:short"]);
    let success = expect_success(&outcome);
    assert_eq!(success.value, json!({"echo": "short"}));
    assert_eq!(
        content_texts(&success.content),
        vec!["echo: ", "short"],
        "a wrapper-authored success is normalized through the captured output contract"
    );

    // 3) 身份不可变：包裹层与体看到同一份身份。
    let h = tools_harness();
    let log = call_log();
    let seen_wrapper: Rc<RefCell<Vec<ToolExecution>>> = Rc::new(RefCell::new(Vec::new()));
    let seen_body: Rc<RefCell<Vec<ToolExecution>>> = Rc::new(RefCell::new(Vec::new()));
    let wrapper_seen = seen_wrapper.clone();
    let wrapper_log = log.clone();
    let _wrapper = h
        .tools
        .on_execute(
            &h.root,
            execute_hook(move |exec, next| {
                wrapper_seen.borrow_mut().push(exec.clone());
                log_event(&wrapper_log, "exec:identity");
                next.call()
            }),
        )
        .expect("execute wrapper");
    let body_seen = seen_body.clone();
    let body = ScriptedBody::new(move |run| {
        body_seen.borrow_mut().push(run.execution().clone());
    });
    let _tool = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context(
            "call-identity",
            "echo",
            json!({"text": "x"}),
            &CancelToken::new(),
        ),
    );
    assert!(
        !outcome.is_error(),
        "the wrapped call succeeds: {outcome:?}"
    );
    assert_eq!(log_entries(&log), vec!["exec:identity"]);
    let wrapper_exec = seen_wrapper.borrow()[0].clone();
    let body_exec = seen_body.borrow()[0].clone();
    assert_eq!(
        wrapper_exec.token, body_exec.token,
        "the token is immutable"
    );
    assert_eq!(wrapper_exec.call_id, body_exec.call_id);
    assert_eq!(wrapper_exec.root_call_id, body_exec.root_call_id);
    assert_eq!(wrapper_exec.name, body_exec.name);
    assert_eq!(wrapper_exec.arguments, body_exec.arguments);

    // 4) 调用方取消永不被摘掉：包裹层调过 next 再回成功（此时调用方取消）⇒ 结果仍是 ABORTED。
    let h = tools_harness();
    let cancel = CancelToken::new();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");
    let cancel_for_wrapper = cancel.clone();
    let _wrapper = h
        .tools
        .on_execute(
            &h.root,
            execute_hook(move |_exec, next| {
                let cancel = cancel_for_wrapper.clone();
                Box::pin(async move {
                    let _ = next.call().await?;
                    cancel.cancel(CancelReason::Caller);
                    Ok(success_outcome(
                        json!({"echo": "wrapper"}),
                        vec![support::tools::text_block("wrapper")],
                    ))
                })
            }),
        )
        .expect("execute wrapper");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-cancel", "echo", json!({"text": "x"}), &cancel),
    );
    assert_failure(
        &outcome,
        "tool call aborted",
        Some(("AbortError", ToolErrorCode::Aborted.as_str())),
    );

    // 5) 包裹层把死亡线收紧（原预算 1000ms ⇒ 包裹层设成 0ms）⇒ 管线 3e 按换过的那一条判超时，
    //    体从 `run.deadline()` 看到的就是换过的值（剩余 0、已到点），不是原预算。
    let h = tools_harness();
    let clock: Rc<dyn ToolClock> = Rc::new(SystemToolClock::new());
    // 包裹层自己造一条死亡线：预算 0ms ⇒ 到点时刻 = 现在（expired() 立刻为真）。
    let tight = deadline_for(&success_tool("echo").timeout_ms(0), &clock)
        .expect("a 0ms budget yields a deadline");
    let seen: Rc<RefCell<Option<(u64, u64, bool)>>> = Rc::new(RefCell::new(None));
    let body = ScriptedBody::new({
        let seen = seen.clone();
        move |run| {
            let deadline = run
                .deadline()
                .expect("the body sees the wrapper's deadline");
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
        .register(
            &h.root,
            Rc::new(scripted_tool("echo", body).timeout_ms(1000)),
        )
        .expect("register echo");
    let _tightening = h
        .tools
        .on_execute(
            &h.root,
            execute_hook(move |_exec, next| {
                let deadline = tight.clone();
                next.with_deadline(deadline).call()
            }),
        )
        .expect("tightening wrapper");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context(
            "call-tight",
            "echo",
            json!({"text": "x"}),
            &CancelToken::new(),
        ),
    );
    assert_eq!(
        body_calls.get(),
        1,
        "the body still runs under the tighter deadline"
    );
    assert_eq!(
        *seen.borrow(),
        Some((0, 0, true)),
        "the body sees the wrapper's deadline (0ms budget, nothing left, already expired)"
    );
    assert_failure(
        &outcome,
        "tool call timed out after 0ms",
        Some((TIMEOUT_ERROR_NAME, ToolErrorCode::ToolTimeout.as_str())),
    );

    // 5b) 对照组：同一个 1000ms 预算的工具不包包裹层 ⇒ 照常成功（收紧是包裹层带来的，不是预算本身）。
    let h = tools_harness();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo").timeout_ms(1000)))
        .expect("register echo");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context(
            "call-plain",
            "echo",
            json!({"text": "x"}),
            &CancelToken::new(),
        ),
    );
    assert!(
        !outcome.is_error(),
        "a 1000ms budget is not expired on its own: {outcome:?}"
    );

    // 5c) 包裹层**改不松**：预算 0ms 的工具、包裹层设一条 5000ms 的死亡线 ⇒ 有效死亡线仍是定义上那条
    //     （两条取更早到点的那一条，上游 fuseToolSignals 的「任一触发即中止」）⇒ 仍落 TOOL_TIMEOUT，
    //     体看到的也是 0ms 那条。
    let h = tools_harness();
    let clock: Rc<dyn ToolClock> = Rc::new(SystemToolClock::new());
    let loose = deadline_for(&success_tool("echo").timeout_ms(5000), &clock)
        .expect("a 5000ms budget yields a deadline");
    let seen: Rc<RefCell<Option<u64>>> = Rc::new(RefCell::new(None));
    let body = ScriptedBody::new({
        let seen = seen.clone();
        move |run| {
            let deadline = run.deadline().expect("the body sees a deadline");
            *seen.borrow_mut() = Some(deadline.timeout_ms());
        }
    });
    let _tool = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body).timeout_ms(0)))
        .expect("register echo");
    let _loosening = h
        .tools
        .on_execute(
            &h.root,
            execute_hook(move |_exec, next| {
                let deadline = loose.clone();
                next.with_deadline(deadline).call()
            }),
        )
        .expect("loosening wrapper");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context(
            "call-loose",
            "echo",
            json!({"text": "x"}),
            &CancelToken::new(),
        ),
    );
    assert_eq!(
        *seen.borrow(),
        Some(0),
        "a wrapper cannot loosen the definition's own budget: the tighter 0ms deadline stays"
    );
    assert_failure(
        &outcome,
        "tool call timed out after 0ms",
        Some((TIMEOUT_ERROR_NAME, ToolErrorCode::ToolTimeout.as_str())),
    );

    // 5d) §6.4 第 1 条的后半句：工具**没有预算**（timeout_ms: None）时，包裹层给的那条就是生效那条
    //     （不是「无预算就不判」）—— 体看到它、3e 按它判 TOOL_TIMEOUT。
    let h = tools_harness();
    let clock: Rc<dyn ToolClock> = Rc::new(SystemToolClock::new());
    let tight = deadline_for(&success_tool("echo").timeout_ms(0), &clock)
        .expect("a 0ms budget yields a deadline");
    let seen: Rc<RefCell<Option<(u64, bool)>>> = Rc::new(RefCell::new(None));
    let body = ScriptedBody::new({
        let seen = seen.clone();
        move |run| {
            let deadline = run
                .deadline()
                .expect("the wrapper's deadline applies to a tool without a budget");
            *seen.borrow_mut() = Some((deadline.timeout_ms(), deadline.expired()));
        }
    });
    let _tool = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    let _tightening = h
        .tools
        .on_execute(
            &h.root,
            execute_hook(move |_exec, next| {
                let deadline = tight.clone();
                next.with_deadline(deadline).call()
            }),
        )
        .expect("tightening wrapper");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context(
            "call-no-budget",
            "echo",
            json!({"text": "x"}),
            &CancelToken::new(),
        ),
    );
    assert_eq!(
        *seen.borrow(),
        Some((0, true)),
        "without a definition budget the wrapper's deadline is the effective one"
    );
    assert_failure(
        &outcome,
        "tool call timed out after 0ms",
        Some((TIMEOUT_ERROR_NAME, ToolErrorCode::ToolTimeout.as_str())),
    );
}

// ---- P105-B16：tools/post-execute（接受 / 换 content / 换 value / block；不能同时换；失败不许换 value）----

/// P105-B16：四种决策各一条；同给 `content` 与 `value` ⇒ `InvalidPostDecision`；对失败结果换
/// `value` ⇒ 同上；`block` 的 `feedback` 即 `content`、`message` 取文本拼接（空则那句默认文案）。
#[test]
fn p105_b16_post_execute_decision() {
    // Accept{}：结果原样。
    let h = tools_harness();
    let log = call_log();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");
    let _post = h
        .tools
        .on_post_execute(
            &h.root,
            Rc::new(PostHook::new(
                "accept",
                log.clone(),
                PostScript::Accept {
                    content: None,
                    value: None,
                    additional_contexts: Vec::new(),
                },
            )),
        )
        .expect("post hook");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-1", "echo", json!({"text": "hi"}), &CancelToken::new()),
    );
    assert_eq!(log_entries(&log), vec!["post:accept"]);
    let success = expect_success(&outcome);
    assert_eq!(success.value, json!({"echo": "hi"}));
    assert_eq!(content_texts(&success.content), vec!["echo: ", "hi"]);

    // Accept{content}：换 content，value 不动。
    let h = tools_harness();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");
    let _post = h
        .tools
        .on_post_execute(
            &h.root,
            Rc::new(PostHook::new(
                "content",
                call_log(),
                PostScript::Accept {
                    content: Some(vec![support::tools::text_block("replaced")]),
                    value: None,
                    additional_contexts: Vec::new(),
                },
            )),
        )
        .expect("post hook");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-2", "echo", json!({"text": "hi"}), &CancelToken::new()),
    );
    let success = expect_success(&outcome);
    assert_eq!(content_texts(&success.content), vec!["replaced"]);
    assert_eq!(
        success.value,
        json!({"echo": "hi"}),
        "value stays unchanged"
    );

    // Accept{value}：换 value（按捕获的定义重走 validate + render）。
    let h = tools_harness();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");
    let _post = h
        .tools
        .on_post_execute(
            &h.root,
            Rc::new(PostHook::new(
                "value",
                call_log(),
                PostScript::Accept {
                    content: None,
                    value: Some(json!({"echo": "new"})),
                    additional_contexts: Vec::new(),
                },
            )),
        )
        .expect("post hook");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-3", "echo", json!({"text": "hi"}), &CancelToken::new()),
    );
    let success = expect_success(&outcome);
    assert_eq!(success.value, json!({"echo": "new"}));
    assert_eq!(
        content_texts(&success.content),
        vec!["echo: ", "new"],
        "a replaced value is re-rendered through the captured output contract"
    );

    // 同给 content 与 value ⇒ InvalidPostDecision 的失败结果。
    let h = tools_harness();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");
    let _post = h
        .tools
        .on_post_execute(
            &h.root,
            Rc::new(PostHook::new(
                "both",
                call_log(),
                PostScript::Accept {
                    content: Some(vec![support::tools::text_block("replaced")]),
                    value: Some(json!({"echo": "new"})),
                    additional_contexts: Vec::new(),
                },
            )),
        )
        .expect("post hook");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-4", "echo", json!({"text": "hi"}), &CancelToken::new()),
    );
    assert_failure(
        &outcome,
        "tools/post-execute accept decision cannot replace both value and content",
        None,
    );

    // 换 value 不合 output schema ⇒ INVALID_TOOL_OUTPUT。
    let h = tools_harness();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");
    let _post = h
        .tools
        .on_post_execute(
            &h.root,
            Rc::new(PostHook::new(
                "bad-value",
                call_log(),
                PostScript::Accept {
                    content: None,
                    value: Some(json!({"echo": 1})),
                    additional_contexts: Vec::new(),
                },
            )),
        )
        .expect("post hook");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-5", "echo", json!({"text": "hi"}), &CancelToken::new()),
    );
    let failure = outcome.failure().expect("invalid replaced value");
    assert_eq!(
        failure.info.as_ref().map(|info| info.code.as_str()),
        Some(ToolErrorCode::InvalidToolOutput.as_str())
    );
    assert_eq!(
        failure.info.as_ref().map(|info| info.name.as_str()),
        Some("ToolOutputError")
    );
    assert!(
        failure.message.contains("returned invalid output"),
        "message: {}",
        failure.message
    );

    // 对失败结果换 value ⇒ InvalidPostDecision 的失败结果。
    let h = tools_harness();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(support::tools::boom_tool("boom")))
        .expect("register boom");
    let _post = h
        .tools
        .on_post_execute(
            &h.root,
            Rc::new(PostHook::new(
                "failed-value",
                call_log(),
                PostScript::Accept {
                    content: None,
                    value: Some(json!({"echo": "new"})),
                    additional_contexts: Vec::new(),
                },
            )),
        )
        .expect("post hook");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-6", "boom", json!({"text": "hi"}), &CancelToken::new()),
    );
    assert_failure(
        &outcome,
        "tools/post-execute cannot replace the value of a failed result",
        None,
    );

    // Block：feedback 即 content、message 取文本拼接、info 可省。
    let h = tools_harness();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");
    let _post = h
        .tools
        .on_post_execute(
            &h.root,
            Rc::new(PostHook::new(
                "block",
                call_log(),
                PostScript::Block {
                    feedback: vec![
                        support::tools::text_block("fix it"),
                        support::tools::text_block("please"),
                    ],
                    info: Some(ToolErrorInfo::new("SpillCut", "E_SPILL")),
                    additional_contexts: vec![user_message("ctx-block", "block context")],
                },
            )),
        )
        .expect("post hook");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-7", "echo", json!({"text": "hi"}), &CancelToken::new()),
    );
    let failure = outcome.failure().expect("blocked");
    assert_eq!(failure.message, "fix it\nplease");
    assert_eq!(
        failure.info,
        Some(ToolErrorInfo::new("SpillCut", "E_SPILL"))
    );
    assert_eq!(content_texts(outcome.content()), vec!["fix it", "please"]);
    assert_eq!(
        outcome.additional_contexts(),
        &[user_message("ctx-block", "block context")]
    );
    assert_eq!(outcome.value(), None, "a blocked result has no value");

    // Block 的空 feedback：message 是那句默认文案、content 为空。
    let h = tools_harness();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");
    let _post = h
        .tools
        .on_post_execute(
            &h.root,
            Rc::new(PostHook::new(
                "empty-block",
                call_log(),
                PostScript::Block {
                    feedback: Vec::new(),
                    info: None,
                    additional_contexts: Vec::new(),
                },
            )),
        )
        .expect("post hook");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-8", "echo", json!({"text": "hi"}), &CancelToken::new()),
    );
    let failure = outcome.failure().expect("blocked");
    assert_eq!(
        failure.message,
        "tool result blocked by post-execute policy"
    );
    assert!(
        outcome.content().is_empty(),
        "the feedback becomes the content as-is"
    );
}

// ---- P105-B17：tools/result 观察者（结果冻结、观察者失败被隔离、按作用域收）----

/// P105-B17：观察者拿到的结果与返回值相等（逐字段）；观察者抛错 ⇒ 结果不变 + 记一条 warn
/// （`diagnostics().executions` 照常增长）；观察者收到的是本作用域的调用；卸载后 hooks 归零（I10）。
#[test]
fn p105_b17_result_observers() {
    // 观察者拿到的结果 = 返回值；卸载后 hooks 归零。
    let h = tools_harness();
    let log = call_log();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");
    let observer = Rc::new(ObserverHook::new("obs", log.clone()));
    let observer_disposer = h
        .tools
        .on_result(&h.root, observer.clone())
        .expect("on_result");
    assert_eq!(
        h.tools.diagnostics().hooks[HOOK_RESULT],
        1,
        "the observer is counted under tools/result"
    );
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-1", "echo", json!({"text": "hi"}), &CancelToken::new()),
    );
    assert_eq!(log_entries(&log), vec!["result:obs"]);
    {
        let seen = observer.outcomes();
        let seen = seen.borrow();
        assert_eq!(seen.len(), 1, "the observer is notified once per call");
        assert_eq!(
            seen[0], outcome,
            "the observer receives exactly the returned result"
        );
    }
    assert_eq!(observer.execs().borrow()[0].name, "echo");
    block_on(observer_disposer.dispose());
    assert_eq!(
        h.tools.diagnostics().hooks[HOOK_RESULT],
        0,
        "I10: a disposed observer is gone from diagnostics"
    );

    // 观察者收到的是本作用域的调用。
    let h = tools_harness();
    let log = call_log();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");
    let a_key = ScopeKey::new();
    let a_scope =
        create_scope(&h.root, a_key.clone(), &CreateScopeOptions::default()).expect("a scope");
    let b_key = ScopeKey::new();
    let b_scope =
        create_scope(&h.root, b_key.clone(), &CreateScopeOptions::default()).expect("b scope");
    let scoped = Rc::new(ObserverHook::new("a", log.clone()));
    let _scoped = h
        .tools
        .on_result(a_scope.ctx(), scoped.clone())
        .expect("scoped observer");
    let call_a = with_scope(
        call_context("call-a", "echo", json!({"text": "a"}), &CancelToken::new()),
        &a_key,
    );
    let call_b = with_scope(
        call_context("call-b", "echo", json!({"text": "b"}), &CancelToken::new()),
        &b_key,
    );
    let outcome_a = run_call(&h.tools, &h.root, call_a);
    let _outcome_b = run_call(&h.tools, &h.root, call_b);
    let seen = scoped.outcomes();
    let seen = seen.borrow();
    assert_eq!(seen.len(), 1, "a's observer receives only a's call");
    assert_eq!(seen[0], outcome_a);
    drop(seen);
    assert_eq!(log_entries(&log), vec!["result:a"]);
    drop(b_scope);

    // 观察者抛错 ⇒ 结果不变 + 一条 warn；diagnostics().executions 照常增长。
    let h = tools_harness();
    let log = call_log();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");
    let _panicker = h
        .tools
        .on_result(
            &h.root,
            Rc::new(ObserverHook::panicking("boom", log.clone())),
        )
        .expect("panicking observer");
    let before = h.tools.diagnostics();
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context(
            "call-panic",
            "echo",
            json!({"text": "hi"}),
            &CancelToken::new(),
        ),
    );
    assert!(
        !outcome.is_error(),
        "the observer failure does not change the result: {outcome:?}"
    );
    let after = h.tools.diagnostics();
    assert_eq!(
        after.executions,
        before.executions + 1,
        "the call is still counted"
    );
    assert_eq!(
        after.failures, before.failures,
        "the observer failure is not a call failure"
    );
    let history = h.root.logger_service().history(usize::MAX);
    let warn = history
        .iter()
        .find(|message| {
            message.level == LogLevel::Warn
                && message.name.as_ref() == "tools"
                && message.content.contains("tools/result observer failed")
        })
        .expect("a warn records the observer failure");
    assert!(
        warn.content.contains(
            "tool \"echo\" (call-panic): tools/result observer failed: result observer exploded"
        ),
        "warn content: {}",
        warn.content
    );
    assert_eq!(log_entries(&log), vec!["result:boom"]);
}

// ---- P105-B19：失败结果形状（Error: <message> + isError + error{name, code}；失败没有 value）----

/// P105-B19：六类失败（体抛 / 输出违约 / 策略拒 / 未知工具 / 取消 / 超时）各一条 —— 超时归 T4
/// （`p105_b22_timeout_result`），本卡断言前五类；`content` 首块以 `Error: ` 起；失败没有 `value`；
/// `error.rs` 的 `ErrorCode::ALL.len() == 37` 与工具侧 14 码（第三个错误族）各一条断言。
#[test]
fn p105_b19_failure_result_shape() {
    // 1) 体抛 ToolFailure（带 info）：message / info 逐字段相等。
    let h = tools_harness();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(support::tools::boom_tool("boom")))
        .expect("register boom");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context(
            "call-body",
            "boom",
            json!({"text": "x"}),
            &CancelToken::new(),
        ),
    );
    assert_failure(&outcome, "boom", Some(("ToolBoomError", "E_TOOL_BOOM")));

    // 2) 输出违约（体返回不合 output schema 的值）。
    let h = tools_harness();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(support::tools::invalid_output_tool("inv")))
        .expect("register inv");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context(
            "call-output",
            "inv",
            json!({"text": "x"}),
            &CancelToken::new(),
        ),
    );
    assert!(outcome.is_error());
    assert_eq!(outcome.value(), None, "a failed result has no value");
    let failure = outcome.failure().expect("invalid output failure");
    assert_eq!(
        failure.info.as_ref().map(|info| info.code.as_str()),
        Some(ToolErrorCode::InvalidToolOutput.as_str())
    );
    assert_eq!(
        failure.info.as_ref().map(|info| info.name.as_str()),
        Some("ToolOutputError")
    );
    assert!(
        failure
            .message
            .starts_with("tool \"inv\" returned invalid output: "),
        "message: {}",
        failure.message
    );
    let texts = content_texts(outcome.content());
    assert_eq!(texts, vec![format!("Error: {}", failure.message)]);
    assert!(texts[0].starts_with("Error: "));

    // 3) 策略 deny（info 省略）。
    let h = tools_harness();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");
    let _deny = h
        .tools
        .on_pre_execute(
            &h.root,
            Rc::new(PreHook::new(
                "deny",
                call_log(),
                PreScript::Deny {
                    reason: "denied by policy".to_string(),
                    info: None,
                },
            )),
        )
        .expect("deny hook");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context(
            "call-deny",
            "echo",
            json!({"text": "x"}),
            &CancelToken::new(),
        ),
    );
    assert_failure(&outcome, "denied by policy", None);

    // 4) 未知工具。
    let h = tools_harness();
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-unknown", "missing", json!({}), &CancelToken::new()),
    );
    assert_failure(
        &outcome,
        "unknown tool \"missing\"",
        Some((TOOL_NOT_FOUND_ERROR_NAME, "UNKNOWN_TOOL")),
    );

    // 5) 取消（派发前）。
    let h = tools_harness();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");
    let cancel = CancelToken::new();
    cancel.cancel(CancelReason::Caller);
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-cancel", "echo", json!({"text": "x"}), &cancel),
    );
    assert_failure(
        &outcome,
        "tool call aborted before dispatch",
        Some(("AbortError", "ABORTED_BEFORE_DISPATCH")),
    );

    // 6) 超时（TOOL_TIMEOUT）归 T4：p105_timeout_batch.rs 的 `p105_b22_timeout_result`。

    // I7：工具侧的码是第三个错误族 —— `error.rs` 的 37 条码表一行不改。
    assert_eq!(dsh_core::error::ErrorCode::ALL.len(), 37);
    assert_eq!(ToolErrorCode::ALL.len(), 14);
    // 注册表不可用也有自己的 name + code（`TOOL_REGISTRY_UNAVAILABLE`，§6.13）。
    let registry_unavailable = dsh_core::tools::pipeline::registry_unavailable_result();
    let failure = registry_unavailable
        .failure()
        .expect("registry unavailable failure");
    assert_eq!(
        failure.info.as_ref().map(|info| info.name.as_str()),
        Some(REGISTRY_UNAVAILABLE_ERROR_NAME)
    );
    assert_eq!(
        failure.info.as_ref().map(|info| info.code.as_str()),
        Some(ToolErrorCode::ToolRegistryUnavailable.as_str())
    );
    assert!(
        failure.message.contains("the tool registry is unavailable"),
        "message: {}",
        failure.message
    );
}

// ---- P105-B20：取消结果两形状（ABORTED / ABORTED_BEFORE_DISPATCH，按体是否被调选）----

/// P105-B20：派发前取消 ⇒ `ABORTED_BEFORE_DISPATCH`（`Error: tool call aborted before dispatch`）
/// + 体零调用；体内取消且体回成功 ⇒ `ABORTED`（`Error: tool call aborted`）；两个结果都带 `AbortError`。
#[test]
fn p105_b20_cancellation_result_shape() {
    // 派发前取消：体零调用。
    let h = tools_harness();
    let body = ScriptedBody::new(|_run| {});
    let body_calls = body.calls();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    let cancel = CancelToken::new();
    cancel.cancel(CancelReason::Caller);
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-before", "echo", json!({"text": "x"}), &cancel),
    );
    assert_failure(
        &outcome,
        "tool call aborted before dispatch",
        Some(("AbortError", ToolErrorCode::AbortedBeforeDispatch.as_str())),
    );
    assert_eq!(
        body_calls.get(),
        0,
        "the body is not invoked when the call is cancelled before dispatch"
    );

    // 体内取消且体回成功：ABORTED（体跑过一次）。
    let h = tools_harness();
    let body = ScriptedBody::new(|run| run.cancel().cancel(CancelReason::Caller));
    let body_calls = body.calls();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context(
            "call-inside",
            "echo",
            json!({"text": "x"}),
            &CancelToken::new(),
        ),
    );
    assert_failure(
        &outcome,
        "tool call aborted",
        Some(("AbortError", ToolErrorCode::Aborted.as_str())),
    );
    assert_eq!(
        body_calls.get(),
        1,
        "the body ran once; cancellation replaces its success"
    );
}

// ---- P105-B21：取消优先于拒绝与成功；工具自己的失败保留 ----

/// P105-B21：策略 `deny` 后调用方取消 ⇒ 结果仍是 `deny` 的那条（先判 `deny`）；`deny` 之前取消 ⇒
/// `ABORTED_BEFORE_DISPATCH`；体回成功且调用方取消 ⇒ `ABORTED`；体抛 `ToolFailure` 且调用方取消 ⇒
/// 失败**原样**（不被改写）。
#[test]
fn p105_b21_cancel_beats_denial_and_success() {
    // 策略 deny 之后调用方取消 ⇒ 仍是 deny 的那条。
    let h = tools_harness();
    let cancel = CancelToken::new();
    let cancel_for_hook = cancel.clone();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");
    let _deny = h
        .tools
        .on_pre_execute(
            &h.root,
            pre_hook(move |_exec, _next| {
                let cancel = cancel_for_hook.clone();
                Box::pin(async move {
                    cancel.cancel(CancelReason::Caller);
                    Ok(dsh_core::tools::PreToolDecision::Deny {
                        reason: "denied by policy".to_string(),
                        info: None,
                    })
                })
            }),
        )
        .expect("deny hook");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context(
            "call-deny-then-cancel",
            "echo",
            json!({"text": "x"}),
            &cancel,
        ),
    );
    assert_failure(&outcome, "denied by policy", None);

    // deny 之前取消 ⇒ ABORTED_BEFORE_DISPATCH（策略链根本不开跑）。
    let h = tools_harness();
    let cancel = CancelToken::new();
    cancel.cancel(CancelReason::Caller);
    let deny_hook = Rc::new(PreHook::new(
        "deny",
        call_log(),
        PreScript::Deny {
            reason: "denied by policy".to_string(),
            info: None,
        },
    ));
    let _deny = h
        .tools
        .on_pre_execute(&h.root, deny_hook.clone())
        .expect("deny hook");
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-cancel-first", "echo", json!({"text": "x"}), &cancel),
    );
    assert_failure(
        &outcome,
        "tool call aborted before dispatch",
        Some(("AbortError", ToolErrorCode::AbortedBeforeDispatch.as_str())),
    );
    assert_eq!(
        deny_hook.calls().get(),
        0,
        "the pre-execute chain does not run when the caller already cancelled"
    );

    // 体回成功且调用方取消 ⇒ ABORTED。
    let h = tools_harness();
    let body = ScriptedBody::new(|run| run.cancel().cancel(CancelReason::Caller));
    let _tool = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context(
            "call-body-success",
            "echo",
            json!({"text": "x"}),
            &CancelToken::new(),
        ),
    );
    assert_failure(
        &outcome,
        "tool call aborted",
        Some(("AbortError", ToolErrorCode::Aborted.as_str())),
    );

    // 体抛 ToolFailure 且调用方取消 ⇒ 失败原样保留（不被改写成取消）。
    let h = tools_harness();
    let body = ScriptedBody::returning(
        |run| run.cancel().cancel(CancelReason::Caller),
        || {
            Err(ToolFailure::with_info(
                "boom",
                ToolErrorInfo::new("ToolBoomError", "E_TOOL_BOOM"),
            ))
        },
    );
    let _tool = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context(
            "call-body-failure",
            "echo",
            json!({"text": "x"}),
            &CancelToken::new(),
        ),
    );
    assert_failure(&outcome, "boom", Some(("ToolBoomError", "E_TOOL_BOOM")));
}

// ---- P105-B24：未知工具三条路径（不可见 / 步没声明 / 派发时被撤）----

/// P105-B24：三条路径各一条；消息 `unknown tool "<name>"`；`info = {name: "ToolNotFoundError",
/// code: "UNKNOWN_TOOL"}`；策略仍跑（从 0b 到 3a 的路径上 `pre-execute` 钩子被调过）；
/// `post-execute` 仍跑。
#[test]
fn p105_b24_unknown_tool() {
    // 路径 1：不可见（没有这个可见定义）。
    let h = tools_harness();
    let log = call_log();
    let pre = Rc::new(PreHook::new("pre", log.clone(), PreScript::Next));
    let _pre = h
        .tools
        .on_pre_execute(&h.root, pre.clone())
        .expect("pre hook");
    let _post = h
        .tools
        .on_post_execute(
            &h.root,
            Rc::new(PostHook::new("post", log.clone(), PostScript::Next)),
        )
        .expect("post hook");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-1", "missing", json!({}), &CancelToken::new()),
    );
    assert_failure(
        &outcome,
        "unknown tool \"missing\"",
        Some((
            TOOL_NOT_FOUND_ERROR_NAME,
            ToolErrorCode::UnknownTool.as_str(),
        )),
    );
    assert_eq!(
        pre.calls().get(),
        1,
        "policy still runs when the name resolves to no definition"
    );
    assert_eq!(
        log_entries(&log),
        vec!["pre:pre", "pre:pre:after", "post:post"],
        "dispatch fails as UNKNOWN_TOOL after policy; post-execute still runs"
    );

    // 路径 2：步没声明（step 给了声明集合，但没声明它）。
    let h = tools_harness();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");
    let step = step_declarations(vec![Rc::new(success_tool("other"))]);
    let mut call = call_context("call-2", "echo", json!({"text": "x"}), &CancelToken::new());
    call.step = Some(step);
    let outcome = run_call(&h.tools, &h.root, call);
    assert_failure(
        &outcome,
        "unknown tool \"echo\"",
        Some((
            TOOL_NOT_FOUND_ERROR_NAME,
            ToolErrorCode::UnknownTool.as_str(),
        )),
    );

    // 路径 3：派发时被撤（prepare 捕获了定义，dispatch 3a 重查不到）—— 走管线三阶段逐步调。
    let h = tools_harness();
    let log = call_log();
    let _post = h
        .tools
        .on_post_execute(
            &h.root,
            Rc::new(PostHook::new("post", log.clone(), PostScript::Next)),
        )
        .expect("post hook");
    let registration = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");
    let source: Rc<dyn ToolExecutionSource> = h.tools.clone();
    let pipeline = ToolExecutionPipeline::new(source);
    let prepared = block_on(pipeline.prepare(call_context(
        "call-3",
        "echo",
        json!({"text": "x"}),
        &CancelToken::new(),
    )));
    let exec = prepared.run_context().clone();
    assert!(
        matches!(prepared, ScheduledTool::Dispatch(_)),
        "prepare dispatches while the definition is still visible"
    );
    block_on(registration.dispose());
    let dispatched = match prepared {
        ScheduledTool::Dispatch(run) => block_on(pipeline.dispatch(run)),
        other => other,
    };
    let outcome = block_on(pipeline.complete(exec, dispatched));
    assert_failure(
        &outcome,
        "unknown tool \"echo\"",
        Some((
            TOOL_NOT_FOUND_ERROR_NAME,
            ToolErrorCode::UnknownTool.as_str(),
        )),
    );
    assert_eq!(
        log_entries(&log),
        vec!["post:post"],
        "post-execute still runs for a definition withdrawn at dispatch 3a"
    );
}

// ---- P105-B25：步声明钉住（只执行声明的那一份定义）----

/// P105-B25：声明里有它 ⇒ 跑；声明里没有 ⇒ `UNKNOWN_TOOL`；声明里是另一份同名定义 ⇒
/// `UNKNOWN_TOOL`（按定义身份钉住）；声明为 `None` ⇒ 用当前可见的那份。
#[test]
fn p105_b25_step_declarations() {
    // 声明里有它（同一份定义）⇒ 跑。
    let h = tools_harness();
    let definition = Rc::new(success_tool("echo"));
    let _tool = h
        .tools
        .register(&h.root, definition.clone())
        .expect("register echo");
    let step = step_declarations(vec![definition.clone()]);
    let mut call = call_context("call-1", "echo", json!({"text": "x"}), &CancelToken::new());
    call.step = Some(step);
    let outcome = run_call(&h.tools, &h.root, call);
    assert!(
        !outcome.is_error(),
        "a declared definition runs: {outcome:?}"
    );
    assert_eq!(expect_success(&outcome).value, json!({"echo": "x"}));

    // 声明里是另一份同名定义 ⇒ UNKNOWN_TOOL。
    let h = tools_harness();
    let registered = Rc::new(success_tool("echo"));
    let _tool = h
        .tools
        .register(&h.root, registered.clone())
        .expect("register echo");
    let other_definition = Rc::new(success_tool("echo"));
    let step = step_declarations(vec![other_definition]);
    let mut call = call_context("call-2", "echo", json!({"text": "x"}), &CancelToken::new());
    call.step = Some(step);
    let outcome = run_call(&h.tools, &h.root, call);
    assert_failure(
        &outcome,
        "unknown tool \"echo\"",
        Some((
            TOOL_NOT_FOUND_ERROR_NAME,
            ToolErrorCode::UnknownTool.as_str(),
        )),
    );

    // 声明里没有它 ⇒ UNKNOWN_TOOL。
    let h = tools_harness();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");
    let step = step_declarations(vec![Rc::new(success_tool("other"))]);
    let mut call = call_context("call-3", "echo", json!({"text": "x"}), &CancelToken::new());
    call.step = Some(step);
    let outcome = run_call(&h.tools, &h.root, call);
    assert_failure(
        &outcome,
        "unknown tool \"echo\"",
        Some((
            TOOL_NOT_FOUND_ERROR_NAME,
            ToolErrorCode::UnknownTool.as_str(),
        )),
    );

    // 声明为 None ⇒ 用当前可见的那份。
    let h = tools_harness();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-4", "echo", json!({"text": "x"}), &CancelToken::new()),
    );
    assert!(
        !outcome.is_error(),
        "no step declarations uses the visible definition: {outcome:?}"
    );
    assert_eq!(expect_success(&outcome).value, json!({"echo": "x"}));
}

// ---- P105-B26：延迟上下文（deferContext 进结果；被 block 时丢掉体的上下文）----

/// P105-B26：体延迟两条 ⇒ 结果 `additional_contexts` 按序两条；`post-execute` 的 `block` ⇒ 只留
/// block 自己的上下文；`accept` 追加在体的后面。
#[test]
fn p105_b26_deferred_contexts() {
    // 体延迟两条 ⇒ 按序两条。
    let h = tools_harness();
    let body = ScriptedBody::new(|run| {
        run.defer_context(user_message("ctx-1", "first"));
        run.defer_context(user_message("ctx-2", "second"));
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
    assert!(!outcome.is_error(), "the call succeeds: {outcome:?}");
    assert_eq!(
        outcome.additional_contexts(),
        &[
            user_message("ctx-1", "first"),
            user_message("ctx-2", "second"),
        ],
        "deferred contexts land on the result in order"
    );

    // accept 追加在体的后面。
    let h = tools_harness();
    let body = ScriptedBody::new(|run| run.defer_context(user_message("ctx-body", "body")));
    let _tool = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    let _post = h
        .tools
        .on_post_execute(
            &h.root,
            Rc::new(PostHook::new(
                "accept",
                call_log(),
                PostScript::Accept {
                    content: None,
                    value: None,
                    additional_contexts: vec![user_message("ctx-decision", "post")],
                },
            )),
        )
        .expect("post hook");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-2", "echo", json!({"text": "x"}), &CancelToken::new()),
    );
    assert_eq!(
        outcome.additional_contexts(),
        &[
            user_message("ctx-body", "body"),
            user_message("ctx-decision", "post"),
        ],
        "an accepted decision's contexts are appended after the body's"
    );

    // 被 block 时丢掉体的上下文：只留 block 自己的。
    let h = tools_harness();
    let body = ScriptedBody::new(|run| run.defer_context(user_message("ctx-body", "body")));
    let _tool = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    let _post = h
        .tools
        .on_post_execute(
            &h.root,
            Rc::new(PostHook::new(
                "block",
                call_log(),
                PostScript::Block {
                    feedback: vec![support::tools::text_block("blocked")],
                    info: None,
                    additional_contexts: vec![user_message("ctx-block", "block")],
                },
            )),
        )
        .expect("post hook");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-3", "echo", json!({"text": "x"}), &CancelToken::new()),
    );
    assert!(outcome.is_error(), "a block fails the call: {outcome:?}");
    assert_eq!(
        outcome.additional_contexts(),
        &[user_message("ctx-block", "block")],
        "a block discards the body's deferred contexts"
    );
}

// ---- P105-B27：concludeTurn 只挂在成功结果上 ----

/// P105-B27：体调了 ⇒ 成功结果带 `true`；没调 ⇒ 不带；体调了但结果是失败 ⇒ 失败结果里没有这个字段
/// （类型上不可达：`ToolFailureOutcome` 上没有 `concludes_turn`）。
#[test]
fn p105_b27_conclude_turn() {
    // 体调了 ⇒ true。
    let h = tools_harness();
    let body = ScriptedBody::new(|run| run.conclude_turn());
    let _tool = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-1", "echo", json!({"text": "x"}), &CancelToken::new()),
    );
    assert!(
        expect_success(&outcome).concludes_turn,
        "a body that calls conclude_turn marks its success"
    );

    // 没调 ⇒ false。
    let h = tools_harness();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-2", "echo", json!({"text": "x"}), &CancelToken::new()),
    );
    assert!(!expect_success(&outcome).concludes_turn);

    // 体调了但结果是失败 ⇒ 失败结果里没有这个字段（类型上不可达）。
    let h = tools_harness();
    let body = ScriptedBody::returning(|run| run.conclude_turn(), || Err(ToolFailure::new("boom")));
    let _tool = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-3", "echo", json!({"text": "x"}), &CancelToken::new()),
    );
    assert_failure(&outcome, "boom", None);
    // 源码断言：失败结果形状（`ToolFailureOutcome`）里没有 `concludes_turn` 字段。
    let result_source = tools_source("result.rs");
    let start = result_source
        .find("pub struct ToolFailureOutcome")
        .expect("ToolFailureOutcome declaration");
    let end = result_source
        .find("pub enum ToolOutcome")
        .expect("ToolOutcome declaration");
    assert!(
        !result_source[start..end].contains("concludes_turn"),
        "the failure shape has no concludes_turn field"
    );
    // `ToolSuccess` 上这个字段是 `bool`（成功结果恒有这一位，缺省 false）。
    let success_section = {
        let start = result_source
            .find("pub struct ToolSuccess")
            .expect("ToolSuccess declaration");
        let end = result_source
            .find("pub struct ToolFailureOutcome")
            .expect("ToolFailureOutcome declaration");
        &result_source[start..end]
    };
    assert!(
        success_section.contains("pub concludes_turn: bool"),
        "the success shape carries the concludes_turn flag"
    );
}

// ---- T4 补齐的两条断言（同一次管线接线上的两个分支，T3 没覆盖）----

/// 0a 的非无损 JSON 参数闸门（方案 §6.5 的 0a / §7.2 的首行 / P105-B29 的管线那半）：
/// 参数不是无损 JSON（Rust 侧可观测的只有 `-0.0`）⇒ **终局**失败结果、**不跑策略**（`pre-execute` 与
/// `post-execute` 都没跑）、体零调用。
#[test]
fn p105_argument_gate_non_lossless() {
    let h = tools_harness();
    let log = call_log();
    let hook = Rc::new(PreHook::new("gate", log.clone(), PreScript::Next));
    let _hook = h
        .tools
        .on_pre_execute(&h.root, hook.clone())
        .expect("pre hook");
    let _post = h
        .tools
        .on_post_execute(
            &h.root,
            Rc::new(PostHook::new("post", log.clone(), PostScript::Next)),
        )
        .expect("post hook");
    let body = ScriptedBody::new({
        let log = log.clone();
        move |_run| log_event(&log, "body")
    });
    let body_calls = body.calls();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    let outcome = run_call(
        &h.tools,
        &h.root,
        // `-0.0` 是 Rust 侧唯一可观测的非无损 JSON 值（serde_json 的 Value 装不下 NaN / 无穷）。
        call_context("call-1", "echo", json!(-0.0), &CancelToken::new()),
    );
    assert_failure(
        &outcome,
        "tool execution arguments must be losslessly JSON-serializable",
        None,
    );
    assert_eq!(
        hook.calls().get(),
        0,
        "the pre-execute waterfall never runs for non-lossless arguments"
    );
    assert_eq!(
        log_entries(&log),
        Vec::<String>::new(),
        "no policy, no post-execute, no body: the call is terminal at step 0a"
    );
    assert_eq!(body_calls.get(), 0, "the body never runs");

    // 同一份工具用无损参数照常跑（对照：闸门只拦非无损 JSON）。
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context("call-2", "echo", json!({"text": "x"}), &CancelToken::new()),
    );
    assert!(
        !outcome.is_error(),
        "a lossless argument payload still runs: {outcome:?}"
    );
    assert_eq!(
        log_entries(&log),
        vec!["pre:gate", "pre:gate:after", "body", "post:post"],
        "the same hooks run once the arguments are lossless"
    );
}

/// `PreToolDecision::Cancel`（方案 §6.5 的第 1 步 / §4.4 ②）：钩子回 `Cancel` 不碰调用方令牌，
/// 结算成 `ABORTED_BEFORE_DISPATCH`；`post-execute` **仍跑**，体零调用。
#[test]
fn p105_pre_execute_cancel_decision() {
    let h = tools_harness();
    let log = call_log();
    let body = ScriptedBody::new({
        let log = log.clone();
        move |_run| log_event(&log, "body")
    });
    let body_calls = body.calls();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    let _hook = h
        .tools
        .on_pre_execute(
            &h.root,
            Rc::new(PreHook::new("cancel", log.clone(), PreScript::Cancel)),
        )
        .expect("cancel hook");
    let _post = h
        .tools
        .on_post_execute(
            &h.root,
            Rc::new(PostHook::new("post", log.clone(), PostScript::Next)),
        )
        .expect("post hook");
    let cancel = CancelToken::new();
    let outcome = run_call(
        &h.tools,
        &h.root,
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
        "the body never runs on a policy cancel"
    );
    assert_eq!(
        log_entries(&log),
        vec!["pre:cancel", "post:post"],
        "a policy cancel is a PostResult: post-execute still runs"
    );
    assert!(
        !cancel.is_cancelled(),
        "PreToolDecision::Cancel never touches the caller's token"
    );
    assert_eq!(
        h.tools.diagnostics().cancellations,
        1,
        "the call is counted as a cancellation"
    );
}
