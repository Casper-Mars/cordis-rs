//! P1-05 / T3 · AC1 的钩子链契约用例（方案 §2 的 P1-05-AC1 行 / §6.4 / §7.7；`p1_05_ac1_waterfall_order_and_short_circuit`）。
//!
//! AC1 的判据（逐条对应 T3 卡的可判定条目）：
//!
//! 1. 三个 pre 钩子的**期望序列**写死（注册序 → 逆序回卷 → 体）；
//! 2. 第三个不调 `next` 回 `Deny` ⇒ 后面的钩子与体都没跑；
//! 3. `next` 调两次 ⇒ 链回内部错并落成该调用的失败结果；
//! 4. 守卫在 pre-execute 与审批**之后**被调（用记录顺序断言）；
//! 5. 策略已 `deny` 时守卫不被调；
//! 6. 多个守卫取第一个拒绝；
//! 7. post 钩子的 `block` 短路后面的钩子；
//! 8. `tools/result` 观察者只收本作用域的调用（AC4 的钩子侧那一半）。

mod support;

use std::rc::Rc;

use dsh_core::cancel::CancelToken;
use dsh_core::scope::{create_scope, CreateScopeOptions, ScopeKey};
use dsh_core::tools::approval::ApprovalOutcome;
use dsh_core::tools::{ToolErrorInfo, ToolGuardDenial};
use serde_json::json;
use support::tools::{
    assert_failure, call_context, call_log, content_texts, expect_success, log_entries, log_event,
    logging_guard, mount_approval, run_call, scripted_tool, success_tool, tools_harness,
    with_scope, ObserverHook, PostHook, PostScript, PreHook, PreScript, ScriptedApproval,
    ScriptedBody,
};

/// P1-05-AC1：钩子链的注册序 / 短路 / `next` 两次 / 守卫位置 / 多个守卫取第一 / `block` 短路。
#[test]
fn p1_05_ac1_waterfall_order_and_short_circuit() {
    // (1) 三个 pre 钩子的期望序列写死。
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
        call_context(
            "call-order",
            "echo",
            json!({"text": "x"}),
            &CancelToken::new(),
        ),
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

    // (2) 第三个不调 next 回 Deny ⇒ 后面的钩子与体都没跑。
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
                    reason: "denied by the third hook".to_string(),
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
        call_context(
            "call-deny",
            "echo",
            json!({"text": "x"}),
            &CancelToken::new(),
        ),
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
        "the hooks after the denying one and the body never run; post-execute still runs"
    );
    assert_failure(&outcome, "denied by the third hook", None);

    // (3) next 调两次 ⇒ 链回内部错并落成该调用的失败结果。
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
        call_context(
            "call-twice",
            "echo",
            json!({"text": "x"}),
            &CancelToken::new(),
        ),
    );
    assert_eq!(
        body_calls.get(),
        0,
        "the body never runs when next is called twice"
    );
    let failure = outcome
        .failure()
        .expect("an invariant failure lands as the call's result");
    assert!(
        failure.message.contains("next was called more than once"),
        "message: {}",
        failure.message
    );
    assert_eq!(failure.info, None);
    assert_eq!(
        content_texts(outcome.content()),
        vec![format!("Error: {}", failure.message)]
    );

    // (4) 守卫在 pre-execute 与审批之后被调（记录顺序）。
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
    let _guard = h
        .tools
        .guard(&h.root, logging_guard("g", log.clone(), None))
        .expect("guard");
    let body = ScriptedBody::new({
        let log = log.clone();
        move |_run| log_event(&log, "body")
    });
    let _tool = h
        .tools
        .register(&h.root, Rc::new(scripted_tool("echo", body)))
        .expect("register echo");
    let key = ScopeKey::new();
    let _scope = create_scope(&h.root, key.clone(), &CreateScopeOptions::default()).expect("scope");
    let (session, _entered) = h.store.open_session("ac1-session");
    let mut call = call_context(
        "call-order-guard",
        "echo",
        json!({"text": "x"}),
        &CancelToken::new(),
    );
    call.scope = Some(key);
    call.session = Some(session);
    let outcome = run_call(&h.tools, &h.root, call);
    assert!(
        !outcome.is_error(),
        "the guarded call proceeds: {outcome:?}"
    );
    assert_eq!(
        log_entries(&log),
        vec!["pre:pre", "approval", "guard:g", "body"],
        "pre-execute runs first, then the approval gate, then the guards, then the body"
    );

    // (5) 策略已 deny 时守卫不被调。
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
    let _guard = h
        .tools
        .guard(&h.root, logging_guard("g", log.clone(), None))
        .expect("guard");
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context(
            "call-policy-deny",
            "echo",
            json!({"text": "x"}),
            &CancelToken::new(),
        ),
    );
    assert_failure(&outcome, "policy says no", None);
    assert_eq!(
        log_entries(&log),
        vec!["pre:deny"],
        "no guard is evaluated after a policy deny"
    );

    // (6) 多个守卫取第一个拒绝。
    let h = tools_harness();
    let log = call_log();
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
                Some(ToolGuardDenial {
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
                Some(ToolGuardDenial {
                    reason: "second denial".to_string(),
                    info: Some(ToolErrorInfo::new("GuardError", "E_GUARD")),
                }),
            ),
        )
        .expect("g2");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context(
            "call-two-guards",
            "echo",
            json!({"text": "x"}),
            &CancelToken::new(),
        ),
    );
    assert_failure(&outcome, "first denial", None);
    assert_eq!(
        log_entries(&log),
        vec!["guard:g1"],
        "the first denying guard wins; the later guards are not evaluated"
    );

    // (7) post 钩子的 block 短路后面的钩子。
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
                "block",
                log.clone(),
                PostScript::Block {
                    feedback: vec![support::tools::text_block("blocked by policy")],
                    info: None,
                    additional_contexts: Vec::new(),
                },
            )),
        )
        .expect("blocking post hook");
    let _after = h
        .tools
        .on_post_execute(
            &h.root,
            Rc::new(PostHook::new("after", log.clone(), PostScript::Next)),
        )
        .expect("post hook after the block");
    let outcome = run_call(
        &h.tools,
        &h.root,
        call_context(
            "call-block",
            "echo",
            json!({"text": "x"}),
            &CancelToken::new(),
        ),
    );
    assert_eq!(log_entries(&log), vec!["post:block"]);
    assert!(
        outcome.is_error(),
        "a block turns the result into a failure: {outcome:?}"
    );
    let failure = outcome.failure().expect("blocked");
    assert_eq!(failure.message, "blocked by policy");
    assert_eq!(failure.info, None);
    // `block` 的 `feedback` 原样即 `content`（不以 `Error: ` 起，§5.4 的第 1 条第二类）。
    assert_eq!(content_texts(outcome.content()), vec!["blocked by policy"]);
    assert_eq!(
        outcome.value(),
        None,
        "a blocked result carries the feedback as content and has no value"
    );

    // (8) `tools/result` 观察者只收本作用域的调用（AC4 的钩子侧那一半）。
    let h = tools_harness();
    let log = call_log();
    let _tool = h
        .tools
        .register(&h.root, Rc::new(success_tool("echo")))
        .expect("register echo");
    let key = ScopeKey::new();
    let scope = create_scope(&h.root, key.clone(), &CreateScopeOptions::default()).expect("scope");
    let observer = Rc::new(ObserverHook::new("scoped", log.clone()));
    let _observer = h
        .tools
        .on_result(scope.ctx(), observer.clone())
        .expect("scoped observer");
    let observed = run_call(
        &h.tools,
        &h.root,
        with_scope(
            call_context(
                "call-observed",
                "echo",
                json!({"text": "x"}),
                &CancelToken::new(),
            ),
            &key,
        ),
    );
    assert!(
        !observed.is_error(),
        "the observed call succeeds: {observed:?}"
    );
    {
        let seen = observer.outcomes();
        let seen = seen.borrow();
        assert_eq!(
            seen.len(),
            1,
            "the scoped observer receives its own scope's call"
        );
        assert_eq!(seen[0], observed);
    }
    assert_eq!(log_entries(&log), vec!["result:scoped"]);
    assert_eq!(expect_success(&observed).value, json!({"echo": "x"}));
}
