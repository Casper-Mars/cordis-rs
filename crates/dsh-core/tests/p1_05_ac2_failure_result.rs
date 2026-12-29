//! P1-05 / T3 · AC2 的失败补结果契约用例（方案 §2 的 P1-05-AC2 行 / §5.4 / §7.2；`p1_05_ac2_failure_always_settles`）。
//!
//! AC2 的判据（逐条对应 T3 卡的可判定条目）：
//!
//! 1. 六类失败各一条：体抛 `ToolFailure` / 体返回不合 output schema / 被策略 `deny` / 未知工具 /
//!    取消 /（超时归 T4 的 `p105_b22_timeout_result`）；
//! 2. 每条都落成**一条**结果（`isError = true` + `Error: <message>` 文本块 +
//!    `error{name, code, reason?}` —— 即 `failure.info` 的 name / code 必在），且**失败结果没有 `value`**；
//! 3. `tools/result` 观察者抛错 ⇒ 结果不变 + 一条 warn（结果照样结算成一条）；
//! 4. 不走批量接口时也守 I1：每次 `execute_call` 恰回一条 `ToolOutcome`（批的
//!    `results.len() == calls.len()` 归 T4 的 `p105_b28_batch_settlement`）。

mod support;

use std::rc::Rc;

use cordis_core::LogLevel;
use dsh_core::cancel::{CancelReason, CancelToken};
use dsh_core::tools::result::{APPROVAL_ERROR_NAME, TOOL_NOT_FOUND_ERROR_NAME};
use dsh_core::tools::{ToolErrorCode, ToolErrorInfo, ToolOutcome};
use serde_json::json;
use support::tools::{
    assert_failure, boom_tool, call_context, call_log, content_texts, invalid_output_tool,
    run_call, success_tool, tools_harness, ObserverHook, PreHook, PreScript,
};

/// 一条失败结果的形状断言（`isError` + `Error: <message>` 文本块 + `error{name, code}` + 没有 value）。
/// `error.reason` 是可选字段：给了就断言、没给就断言整字段省略（`info = None` 或 `reason = None`）。
fn assert_settled_failure(outcome: &ToolOutcome, message: &str, info: Option<(&str, &str)>) {
    assert_failure(outcome, message, info);
    if let Some(failure) = outcome.failure() {
        if let Some(info) = &failure.info {
            assert!(!info.name.is_empty(), "error.name is never empty");
            assert!(!info.code.is_empty(), "error.code is never empty");
            assert_eq!(
                info.reason, None,
                "no optional reason is attached by the pipeline"
            );
        }
    }
}

/// P1-05-AC2：失败一定落成一条结果（不抛 `Err`、不 panic），形状是 `Error: <message>` + `isError` +
/// `error{name, code}` 且没有 `value`；观察者抛错不影响结果、另有 warn。
#[test]
fn p1_05_ac2_failure_always_settles() {
    let mut results: Vec<ToolOutcome> = Vec::new();
    let mut calls = 0usize;

    // 1) 体抛 ToolFailure（带 info）：message / info 逐字段相等。
    let h = tools_harness();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(boom_tool("boom")))
        .expect("register boom");
    calls += 1;
    results.push(run_call(
        &h.tools,
        &h.root,
        call_context(
            "call-body",
            "boom",
            json!({"text": "x"}),
            &CancelToken::new(),
        ),
    ));
    assert_settled_failure(
        results.last().expect("body failure"),
        "boom",
        Some(("ToolBoomError", "E_TOOL_BOOM")),
    );

    // 2) 体返回不合 output schema 的值。
    let h = tools_harness();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(invalid_output_tool("inv")))
        .expect("register inv");
    calls += 1;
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
    assert!(outcome.is_error(), "an invalid output settles as a failure");
    assert_eq!(outcome.value(), None, "a failed result has no value");
    let failure = outcome.failure().expect("invalid output failure");
    assert_eq!(
        failure.info.as_ref().map(|info| info.name.as_str()),
        Some("ToolOutputError")
    );
    assert_eq!(
        failure.info.as_ref().map(|info| info.code.as_str()),
        Some(ToolErrorCode::InvalidToolOutput.as_str())
    );
    assert!(
        failure
            .message
            .starts_with("tool \"inv\" returned invalid output: "),
        "message: {}",
        failure.message
    );
    assert_eq!(
        content_texts(outcome.content()),
        vec![format!("Error: {}", failure.message)],
        "the failure content is exactly one `Error: <message>` text block"
    );
    results.push(outcome);

    // 3) 被策略 deny（info 省略）。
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
    calls += 1;
    results.push(run_call(
        &h.tools,
        &h.root,
        call_context(
            "call-deny",
            "echo",
            json!({"text": "x"}),
            &CancelToken::new(),
        ),
    ));
    assert_settled_failure(
        results.last().expect("policy denial"),
        "denied by policy",
        None,
    );

    // 4) 未知工具。
    let h = tools_harness();
    calls += 1;
    results.push(run_call(
        &h.tools,
        &h.root,
        call_context("call-unknown", "missing", json!({}), &CancelToken::new()),
    ));
    assert_settled_failure(
        results.last().expect("unknown tool"),
        "unknown tool \"missing\"",
        Some((
            TOOL_NOT_FOUND_ERROR_NAME,
            ToolErrorCode::UnknownTool.as_str(),
        )),
    );

    // 5) 取消（派发前）：ABORTED_BEFORE_DISPATCH。
    let h = tools_harness();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");
    let cancel = CancelToken::new();
    cancel.cancel(CancelReason::Caller);
    calls += 1;
    results.push(run_call(
        &h.tools,
        &h.root,
        call_context("call-cancel", "echo", json!({"text": "x"}), &cancel),
    ));
    assert_settled_failure(
        results.last().expect("cancellation"),
        "tool call aborted before dispatch",
        Some(("AbortError", ToolErrorCode::AbortedBeforeDispatch.as_str())),
    );

    // 6) 超时（TOOL_TIMEOUT）归 T4：`p105_timeout_batch.rs` 的 `p105_b22_timeout_result`。

    // I1：每个调用恰一条结果（calls == results.len()）。
    assert_eq!(
        results.len(),
        calls,
        "every call settles with exactly one result (I1)"
    );
    // 所有失败结果都没有 value；每条失败的 content 首块都以 `Error: ` 起。
    for outcome in &results {
        assert!(outcome.is_error(), "expected a failure: {outcome:?}");
        assert_eq!(outcome.value(), None, "a failed result has no value");
        let texts = content_texts(outcome.content());
        assert_eq!(texts.len(), 1, "a pipeline-made failure is one text block");
        assert!(texts[0].starts_with("Error: "), "text: {}", texts[0]);
    }

    // 审批拒的码也走同一条形状（`ApprovalError` + 三个码之一）—— 顺带钉住码名常量。
    assert_eq!(APPROVAL_ERROR_NAME, "ApprovalError");
    assert_eq!(TOOL_NOT_FOUND_ERROR_NAME, "ToolNotFoundError");
    let approval_named = ToolErrorInfo::new(
        APPROVAL_ERROR_NAME,
        ToolErrorCode::ApprovalUnavailable.as_str(),
    );
    assert_eq!(approval_named.name, "ApprovalError");
    assert_eq!(approval_named.code, "APPROVAL_UNAVAILABLE");

    // 7) tools/result 观察者抛错 ⇒ 结果不变 + 一条 warn。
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
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context(
            "call-observed",
            "echo",
            json!({"text": "x"}),
            &CancelToken::new(),
        ),
    );
    assert!(
        !outcome.is_error(),
        "an observer failure never changes the settled result: {outcome:?}"
    );
    assert_eq!(
        support::tools::expect_success(&outcome).value,
        json!({"echo": "x"})
    );
    let history = h.root.logger_service().history(usize::MAX);
    let warns: Vec<_> = history
        .iter()
        .filter(|message| {
            message.level == LogLevel::Warn
                && message.name.as_ref() == "tools"
                && message.content.contains("tools/result observer failed")
        })
        .collect();
    assert_eq!(
        warns.len(),
        1,
        "exactly one warn records the observer failure"
    );
    assert!(
        warns[0].content.contains("observer exploded"),
        "warn content: {}",
        warns[0].content
    );
}
