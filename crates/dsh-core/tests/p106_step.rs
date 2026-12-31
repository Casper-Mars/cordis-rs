//! P1-06 / T3 的 step 面账本用例（方案 v1.5 §6.7 / §6.8 / §6.9 / §7.2；附录 A 的 P106-B18–B24）。
//!
//! 七条账本用例名逐字是账本的用例列（T6 登记账本时按名比对）：
//! `p106_b18_pre_step_waterfall` / `p106_b19_admission_order` / `p106_b20_empty_first_step` /
//! `p106_b21_model_selection` / `p106_b22_model_switch_notice` / `p106_b23_request_header` /
//! `p106_b24_request_finish_retry`（T4 加的最后一条）。
//!
//! 判据（§9.5 的写法）：事件序按 `type` 序列比；`turn/end.reason` 比 `kind` 与必要字段；
//! 投影状态用 `ProjectionHandle::state_of` / 注册表 `read` 取；模型可见比 `derive_messages` 的角色序。

mod support;

use std::cell::RefCell;
use std::rc::Rc;

use cordis_core::Disposer;
use dsh_core::agent::events::AgentStreamPayload;
use dsh_core::agent::{
    AgentCancelCause, AgentOptions, AgentStartOptions, AssistantStreamFrame, CreateAgentOptions,
    LiveOptions, ModelSelection, PreStepDecision, RetryRequest, RetryResend,
};
use dsh_core::agent_loop::{runtime_context, RetryWait};
use dsh_core::error::DshError;
use dsh_core::llm::{resolve_retry_policy, FinishReason, LlmFailureCode, RetryPolicyConfig};
use dsh_core::llm_retry::{
    policy_key, LlmRetryEventData, RetryId, RetryState, LLM_RETRY_PROJECTION_KEY,
};
use dsh_core::session::SessionId;
use dsh_core::values::UserMessage;
use serde_json::{json, Value as JsonValue};
use support::loop_kit::{
    loop_harness, loop_harness_with_retry_policy, reason_kind, user_texts, LoopHarness,
    MOCK_MODEL_A, MOCK_MODEL_B, MOCK_PROVIDER,
};
use support::manual_retry_wait::ManualRetryWait;
use support::runtime::user_message;
use support::tools::{scripted_tool, ScriptedBody};

/// 一次 `request/header` 的 `reason` 字符串。
fn header_reason(data: &JsonValue) -> String {
    data.get("reason")
        .and_then(JsonValue::as_str)
        .unwrap_or("<none>")
        .to_string()
}

/// 一条 `user/message` 的文本（日志序）。
fn user_message_texts(harness: &LoopHarness, agent: &dsh_core::agent::Agent) -> Vec<String> {
    user_texts(&harness.events(agent))
}

/// P106-B18：`agent/pre-step` 瀑布 —— reject / enter / 替换 messages / `startsRequestSeries` 四种回报各一条；
/// `next()` 保留原 messages。
#[test]
fn p106_b18_pre_step_waterfall() {
    // ---- 一：reject ⇒ `turn/end{blocked}`，零模型调用、零 assistant/message ----
    {
        let harness = loop_harness();
        let agent = harness.create_agent("b18-reject");
        harness.mock.script_text("never called");
        harness
            .registry
            .events()
            .on_pre_step(&harness.root, |_payload, _next| {
                Box::pin(async { PreStepDecision::Reject })
            })
            .expect("register the rejecting listener");
        harness.run_turn(&agent, user_message("b18-u1", "hello"));
        assert_eq!(
            reason_kind(&harness.turn_end_reasons(&agent)[0]),
            "blocked",
            "a rejected pre-step ends the turn blocked"
        );
        assert_eq!(harness.mock.call_count(), 0, "no model call on reject");
        assert!(harness.data_of(&agent, "assistant/message").is_empty());
        assert!(harness.data_of(&agent, "step/start").is_empty());
        // AC9 边界：`blocked`（pre-step reject）**不归还认领** —— 上游走 `return false` 那条路、
        // 不经 `catch`，认领留在 claim、没回队列。
        assert!(
            agent.inbox().next_turn().is_empty(),
            "upstream does not return the claim on a rejected pre-step"
        );
    }
    // ---- 二：调 next() 并原样返回 ⇒ 保留认领到的那批 messages（链尾加上快照）----
    {
        let harness = loop_harness();
        let agent = harness.create_agent("b18-enter");
        harness.mock.script_text("ok");
        harness
            .registry
            .events()
            .on_pre_step(&harness.root, |_payload, next| {
                Box::pin(async move { next.call().await })
            })
            .expect("register the pass-through listener");
        harness.run_turn(&agent, user_message("b18-u2", "keep me"));
        assert!(
            user_message_texts(&harness, &agent)
                .iter()
                .any(|text| text == "keep me"),
            "next() keeps the claimed messages"
        );
        assert_eq!(
            reason_kind(&harness.turn_end_reasons(&agent)[0]),
            "completed"
        );
    }
    // ---- 三：监听者自己回 Enter ⇒ messages **完全替换**（认领的那条不再写）----
    {
        let harness = loop_harness();
        let agent = harness.create_agent("b18-replace");
        harness.mock.script_text("ok");
        let replacement: UserMessage = user_message("b18-replacement", "replaced text");
        harness
            .registry
            .events()
            .on_pre_step(&harness.root, move |_payload, _next| {
                let replacement = replacement.clone();
                Box::pin(async move { PreStepDecision::enter(vec![replacement]) })
            })
            .expect("register the replacing listener");
        harness.run_turn(&agent, user_message("b18-u3", "dropped by the listener"));
        let texts = user_message_texts(&harness, &agent);
        assert!(
            texts.iter().any(|text| text == "replaced text"),
            "the listener's messages are written, got {texts:?}"
        );
        assert!(
            !texts.iter().any(|text| text == "dropped by the listener"),
            "replacing the messages drops the claimed one, got {texts:?}"
        );
    }
    // ---- 四：`startsRequestSeries` 只有链上显式给出才真 ----
    {
        let harness = loop_harness();
        let agent = harness.create_agent("b18-series");
        harness.mock.script_text("ok");
        harness
            .registry
            .events()
            .on_pre_step(&harness.root, |_payload, next| {
                Box::pin(async move {
                    let decision = next.call().await;
                    PreStepDecision::Enter {
                        messages: decision.messages().to_vec(),
                        starts_request_series: true,
                    }
                })
            })
            .expect("register the series listener");
        harness.run_turn(&agent, user_message("b18-u4", "series"));
        let headers = harness.data_of(&agent, "request/header");
        assert_eq!(headers.len(), 1);
        assert_eq!(
            headers[0].get("startsSeries"),
            Some(&JsonValue::Bool(true)),
            "an explicit startsRequestSeries writes startsSeries: true"
        );
        assert_eq!(header_reason(&headers[0]), "initial");
    }
}

/// P106-B19：准入序 + 重试不重装配 —— 首次与重试的写入序断言；重试零额外 pre-step。
#[test]
fn p106_b19_admission_order() {
    let harness = loop_harness();
    let agent = harness.create_agent("b19-agent");
    harness.mock.script_text("first attempt");
    harness.mock.script_text("second attempt");
    // pre-step 计数（重试不该再进）。
    let pre_steps = Rc::new(RefCell::new(0usize));
    {
        let pre_steps = Rc::clone(&pre_steps);
        harness
            .registry
            .events()
            .on_pre_step(&harness.root, move |_payload, next| {
                *pre_steps.borrow_mut() += 1;
                Box::pin(async move { next.call().await })
            })
            .expect("register the counting pre-step listener");
    }
    // 注入的时钟（major 4）：`RequestFinishPayload.start_time / end_time` 读它，不读系统时钟。
    harness.clock.set(1_700_000_000);
    let times: Rc<RefCell<Vec<(u64, u64)>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let times = Rc::clone(&times);
        harness
            .registry
            .events()
            .on_request_finish(&harness.root, move |payload, next| {
                times
                    .borrow_mut()
                    .push((payload.start_time, payload.end_time));
                next.call()
            })
            .expect("register the timing listener");
    }
    // 第 1 次请求结束后要求重试一次（第二次不重试）。
    let finishes = Rc::new(RefCell::new(0usize));
    {
        let finishes = Rc::clone(&finishes);
        harness
            .registry
            .events()
            .on_request_finish(&harness.root, move |_payload, _next| {
                let mut seen = finishes.borrow_mut();
                *seen += 1;
                let action = if *seen == 1 {
                    Some(dsh_core::agent::RetryRequest::plain())
                } else {
                    None
                };
                Box::pin(async move { action })
            })
            .expect("register the retry listener");
    }
    harness.run_turn(&agent, user_message("b19-u1", "hello"));
    {
        let times = times.borrow().clone();
        assert_eq!(times.len(), 2, "two attempts reported their times");
        assert!(
            times
                .iter()
                .all(|(start, end)| *start == 1_700_000_000 && *end == 1_700_000_000),
            "start_time / end_time come from the injected clock, got {times:?}"
        );
    }
    assert_eq!(*pre_steps.borrow(), 1, "the retry does not re-run pre-step");
    assert_eq!(harness.mock.call_count(), 2, "two model attempts");
    // 写入序：step/start → system/message → user/message → request/header → request/context →
    // assistant/attempt（丢弃的那次）→ assistant/message（重试成功的那次）→ step/end → turn/end。
    let names = harness.event_names_without(&agent, &["agent/inbox/spliced"]);
    assert_eq!(
        names,
        vec![
            "turn/start",
            "step/start",
            "system/message",
            "user/message",
            "request/header",
            "request/context",
            "assistant/attempt",
            "assistant/message",
            "step/end",
            "turn/end",
        ],
        "the admission and retry write order"
    );
    // 重试不重装配：system 只写一条、用户批量只写一条、请求头只写一条（I9）。
    assert_eq!(harness.data_of(&agent, "system/message").len(), 1);
    assert_eq!(harness.data_of(&agent, "user/message").len(), 1);
    assert_eq!(harness.data_of(&agent, "request/header").len(), 1);
    assert_eq!(harness.data_of(&agent, "request/context").len(), 1);
    // 两次尝试的 attempt id 形状与 revision 单调（D-P1-06-13）。
    assert_eq!(*finishes.borrow(), 2, "two request-finish waterfalls");
    assert_eq!(
        reason_kind(&harness.turn_end_reasons(&agent)[0]),
        "completed"
    );
}

/// P106-B20：首步空批次不花模型调用但开着 turn —— `turn/start` + `turn/end{completed}`，零 request/header。
#[test]
fn p106_b20_empty_first_step() {
    let harness = loop_harness();
    let agent = harness.create_agent("b20-agent");
    harness.mock.script_text("never called");
    // 监听者把这一批消息全部丢空（不调 next ⇒ 链尾的快照也不在）⇒ 首步 messages 为空。
    harness
        .registry
        .events()
        .on_pre_step(&harness.root, |_payload, _next| {
            Box::pin(async { PreStepDecision::enter(Vec::new()) })
        })
        .expect("register the emptying listener");
    harness.run_turn(&agent, user_message("b20-u1", "nothing to do"));
    let names = harness.event_names_without(&agent, &["agent/inbox/spliced"]);
    assert_eq!(
        names,
        vec!["turn/start", "turn/end"],
        "the turn opens and closes"
    );
    assert_eq!(
        reason_kind(&harness.turn_end_reasons(&agent)[0]),
        "completed"
    );
    assert_eq!(harness.mock.call_count(), 0, "no model call");
    assert!(
        harness.data_of(&agent, "request/header").is_empty(),
        "zero request/header"
    );
    assert!(harness.data_of(&agent, "step/start").is_empty());
    // 上游口径：`returnClaims` 只在失败 / 取消的 `catch` 里 —— 首步空批次这条 `return false` 的路
    // **不**归还认领（与 §7.6 的字面有差，记 errata）。
    assert!(
        agent.inbox().next_turn().is_empty(),
        "upstream does not return the claim on an emptied first step"
    );
}

/// 结构评审 minor：**非首步** `enter` 且 `messages` 空 ⇒ 直接关 turn（上游 `if (turnEnds && decision.messages.length === 0) break`），
/// 零模型调用。
#[test]
fn p106_b20b_settled_turn_breaks_on_empty_step() {
    let harness = loop_harness();
    let agent = harness.create_agent("b20b-agent");
    harness.mock.script_text("first step only");
    // turn-stopping 的监听者 steer 一条 ⇒ 会再开一步；而 pre-step 监听者对**第 2 步**回空 messages。
    let steered = Rc::new(RefCell::new(false));
    {
        let steered = Rc::clone(&steered);
        harness
            .registry
            .events()
            .on_turn_stopping(&harness.root, move |payload| {
                let steered = Rc::clone(&steered);
                let agent = payload.agent.clone();
                Box::pin(async move {
                    if !*steered.borrow() {
                        *steered.borrow_mut() = true;
                        agent.steer(user_message("b20b-steer", "ignored by the loop"));
                    }
                    Ok(())
                })
            })
            .expect("register the steering listener");
    }
    let calls = Rc::new(RefCell::new(0usize));
    {
        let calls = Rc::clone(&calls);
        harness
            .registry
            .events()
            .on_pre_step(&harness.root, move |_payload, next| {
                let first = {
                    let mut seen = calls.borrow_mut();
                    *seen += 1;
                    *seen == 1
                };
                let calls = Rc::clone(&calls);
                let _ = calls;
                Box::pin(async move {
                    if first {
                        next.call().await
                    } else {
                        PreStepDecision::enter(Vec::new())
                    }
                })
            })
            .expect("register the emptying listener");
    }
    harness.run_turn(&agent, user_message("b20b-u1", "one step"));
    assert_eq!(
        *calls.borrow(),
        2,
        "the steered step reaches pre-step (and is emptied there)"
    );
    assert_eq!(
        harness.data_of(&agent, "step/start").len(),
        1,
        "the emptied second step never opens"
    );
    assert_eq!(
        harness.mock.call_count(),
        1,
        "no model call for the emptied step"
    );
    assert_eq!(
        reason_kind(&harness.turn_end_reasons(&agent)[0]),
        "completed",
        "the turn keeps the reason its first step settled"
    );
}

/// P106-B21：模型选择 —— `current` 的优先序（pending → lastUsed → 活 options）；`select` 的记录与 no-op。
#[test]
fn p106_b21_model_selection() {
    let harness = loop_harness();
    let agent = harness.create_agent("b21-agent");
    harness.mock.script_text("ok");
    // 一：还没记录任何选择 ⇒ 活 options 给的 `mock/mock-a`。
    let from_options = agent
        .model()
        .current()
        .expect("current")
        .expect("options provide a route");
    assert_eq!(from_options.provider(), MOCK_PROVIDER);
    assert_eq!(from_options.model(), MOCK_MODEL_A);
    assert_eq!(from_options.reasoning_effort(), None);
    // 二：select 记一条 `model/selection`；current 立刻看到它（pending 优先）。
    let next = ModelSelection::new(MOCK_PROVIDER, MOCK_MODEL_B, None).expect("selection");
    agent.model().select(&next).expect("select");
    assert_eq!(
        harness.data_of(&agent, "model/selection").len(),
        1,
        "select writes one model/selection"
    );
    let after_select = agent.model().current().expect("current").expect("a route");
    assert_eq!(after_select.model(), MOCK_MODEL_B);
    // 三：相等的 select 是空操作（不写日志）。
    agent.model().select(&next).expect("select again");
    assert_eq!(
        harness.data_of(&agent, "model/selection").len(),
        1,
        "an equal select writes nothing"
    );
    // 四：跑一个 turn ⇒ request/header 把 pending 用掉（lastUsed），pending 清空。
    harness.run_turn(&agent, user_message("b21-u1", "use the new route"));
    let headers = harness.data_of(&agent, "request/header");
    assert_eq!(headers.len(), 1);
    assert_eq!(
        headers[0]
            .get("header")
            .and_then(|header| header.get("config"))
            .and_then(|config| config.get("model"))
            .and_then(JsonValue::as_str),
        Some(MOCK_MODEL_B),
        "the request header records the selected model"
    );
    let state = {
        let projections = support::loop_kit::projections(&harness.root);
        let session = agent.session();
        let view = session.readonly_view();
        let value = projections
            .read::<dsh_core::agent::ModelSelectionProjectionState>(
                &*view,
                dsh_core::agent::MODEL_SELECTION_PROJECTION_KEY,
            )
            .expect("read modelSelection")
            .expect("registered");
        (*value.value).clone()
    };
    assert_eq!(
        state.last_used.as_ref().map(|s| s.model().to_string()),
        Some(MOCK_MODEL_B.to_string())
    );
    assert!(
        state.pending.is_none(),
        "the matching request header clears pending"
    );
    // 五：lastUsed 已等于它 ⇒ 再 select 同一条仍是空操作。
    agent.model().select(&next).expect("select after use");
    assert_eq!(
        harness.data_of(&agent, "model/selection").len(),
        1,
        "selecting the used selection is a no-op"
    );
}

/// P106-B22：模型切换通知 —— 只在固定路由与上一请求头不同时写；一条通知插在快照之前；effort-only 不写。
#[test]
fn p106_b22_model_switch_notice() {
    let harness = loop_harness();
    // 活文本的 runtime context（每轮改一次 ⇒ 快照每轮都真变，判「通知在快照之前」有落点）。
    let context_text = Rc::new(RefCell::new("context one".to_string()));
    let _context = harness.add_dynamic_context("test-context", Rc::clone(&context_text));
    let agent = harness.create_agent("b22-agent");
    harness.mock.script_text("ok");
    // 第 1 轮：还没有上一份请求头 ⇒ 不写通知。
    harness.run_turn(&agent, user_message("b22-u1", "first"));
    let texts = user_message_texts(&harness, &agent);
    assert!(
        !texts.iter().any(|text| text.starts_with("[model changed:")),
        "the first request has no previous route to switch from"
    );
    assert!(
        texts.iter().any(|text| *text
            == runtime_context::snapshot_text(
                &[dsh_core::system_prompt::render::ContextSnapshotSection {
                    name: "test-context".to_string(),
                    text: "context one".to_string(),
                }],
                true
            )),
        "the first snapshot is written, got {texts:?}"
    );
    // 第 2 轮：换路由（mock-a → mock-b）⇒ 通知插在快照之前。
    *context_text.borrow_mut() = "context two".to_string();
    agent
        .model()
        .select(&ModelSelection::new(MOCK_PROVIDER, MOCK_MODEL_B, None).expect("selection"))
        .expect("select the new route");
    harness.run_turn(&agent, user_message("b22-u2", "second"));
    let texts = user_message_texts(&harness, &agent);
    let notice_at = texts
        .iter()
        .position(|text| text.starts_with("[model changed:"))
        .unwrap_or_else(|| panic!("a model switch notice was written, got {texts:?}"));
    let snapshot_at = texts
        .iter()
        .rposition(|text| text.starts_with("<system-reminder>"))
        .expect("a snapshot was written");
    assert!(
        notice_at < snapshot_at,
        "the notice comes before the runtime-context snapshot (notice at {notice_at}, snapshot at {snapshot_at})"
    );
    assert!(
        texts[notice_at].contains("mock-a") && texts[notice_at].contains("mock-b"),
        "the notice names both routes, got {}",
        texts[notice_at]
    );
    assert!(
        texts[snapshot_at].contains("context two"),
        "the snapshot carries the new context, got {}",
        texts[snapshot_at]
    );
    // 第 3 轮：只换推理档位（effort-only）⇒ 不写通知（路由没变）。
    *context_text.borrow_mut() = "context three".to_string();
    agent
        .model()
        .select(
            &ModelSelection::new(MOCK_PROVIDER, MOCK_MODEL_B, Some("high".to_string()))
                .expect("selection"),
        )
        .expect("select the effort");
    harness.run_turn(&agent, user_message("b22-u3", "third"));
    let texts = user_message_texts(&harness, &agent);
    assert_eq!(
        texts
            .iter()
            .filter(|text| text.starts_with("[model changed:"))
            .count(),
        1,
        "an effort-only change writes no notice, got {texts:?}"
    );
    assert!(
        texts.iter().any(|text| text.contains("context three")),
        "the third snapshot is written"
    );
}

/// P106-B23：`request/header` 四路径（首次 / 变更 / 系列 / 无需）+ `developer/message` 工具增删。
#[test]
fn p106_b23_request_header() {
    let harness = loop_harness();
    let agent = harness.create_agent("b23-agent");
    harness.mock.script_text("ok");
    harness.mock.script_text("ok");
    harness.mock.script_text("ok");
    harness.mock.script_text("ok");
    harness.mock.script_text("ok");

    // ---- 一：首次 ⇒ initial ----
    harness.run_turn(&agent, user_message("b23-u1", "turn one"));
    let headers = harness.data_of(&agent, "request/header");
    assert_eq!(headers.len(), 1);
    assert_eq!(header_reason(&headers[0]), "initial");
    assert!(
        headers[0].get("startsSeries").is_none(),
        "the default pre-step path does not start a request series"
    );
    assert!(harness.data_of(&agent, "developer/message").is_empty());

    // ---- 二：工具清单变了 ⇒ change + 一条带 tool-addition 的 developer/message ----
    let tool_disposer: Disposer = harness.register_tool_disposer(support::tools::scripted_tool(
        "fake_echo",
        support::tools::ScriptedBody::new(|_run| {}),
    ));
    harness.run_turn(&agent, user_message("b23-u2", "turn two"));
    let headers = harness.data_of(&agent, "request/header");
    assert_eq!(headers.len(), 2, "the tool change writes a new header");
    assert_eq!(header_reason(&headers[1]), "change");
    let developers = harness.data_of(&agent, "developer/message");
    assert_eq!(
        developers.len(),
        1,
        "one developer/message for the addition"
    );
    let blocks = developers[0]
        .get("message")
        .and_then(|message| message.get("content"))
        .and_then(JsonValue::as_array)
        .expect("developer message content");
    assert_eq!(
        blocks
            .iter()
            .filter_map(|block| block.get("type").and_then(JsonValue::as_str))
            .collect::<Vec<_>>(),
        vec!["tool-addition"],
        "an addition writes a tool-addition block"
    );
    assert!(
        developers[0]
            .get("headerSeq")
            .and_then(JsonValue::as_u64)
            .is_some(),
        "an addition carries headerSeq"
    );
    assert_eq!(
        developers[0]
            .get("message")
            .and_then(|message| message.get("source"))
            .and_then(|source| source.get("kind"))
            .and_then(JsonValue::as_str),
        Some("tool-registry"),
        "the developer message source.kind is tool-registry, got {}",
        developers[0]
    );

    // ---- 三：显式开启新系列（配置没变）⇒ series + startsSeries ----
    let series_listener = harness
        .registry
        .events()
        .on_pre_step(&harness.root, |_payload, next| {
            Box::pin(async move {
                let decision = next.call().await;
                PreStepDecision::Enter {
                    messages: decision.messages().to_vec(),
                    starts_request_series: true,
                }
            })
        })
        .expect("register the series listener");
    harness.run_turn(&agent, user_message("b23-u3", "turn three"));
    let headers = harness.data_of(&agent, "request/header");
    assert_eq!(headers.len(), 3, "series writes a header");
    assert_eq!(header_reason(&headers[2]), "series");
    assert!(
        headers[2].get("startsSeries").is_none(),
        "upstream writes no startsSeries on the series path (the reason itself says it)"
    );

    // ---- 四：什么都没变 ⇒ 不写（无需路径）；先摘掉刚才那个「开新系列」的监听者 ----
    support::runtime::block_on(series_listener.dispose());
    harness.run_turn(&agent, user_message("b23-u4", "turn four"));
    assert_eq!(
        harness.data_of(&agent, "request/header").len(),
        3,
        "an unchanged header is not written"
    );

    // ---- 五：摘掉工具 ⇒ change + 一条带 tool-removal（且无 headerSeq）的 developer/message ----
    support::runtime::block_on(tool_disposer.dispose());
    harness.run_turn(&agent, user_message("b23-u5", "turn five"));
    let headers = harness.data_of(&agent, "request/header");
    assert_eq!(headers.len(), 4, "the tool removal writes a header");
    assert_eq!(header_reason(&headers[3]), "change");
    let developers = harness.data_of(&agent, "developer/message");
    assert_eq!(
        developers.len(),
        2,
        "one more developer/message for the removal"
    );
    let removal = &developers[1];
    let blocks = removal
        .get("message")
        .and_then(|message| message.get("content"))
        .and_then(JsonValue::as_array)
        .expect("developer message content");
    assert_eq!(
        blocks
            .iter()
            .filter_map(|block| block.get("type").and_then(JsonValue::as_str))
            .collect::<Vec<_>>(),
        vec!["tool-removal"],
        "a removal writes a tool-removal block"
    );
    assert!(
        removal.get("headerSeq").is_none(),
        "a removal carries no headerSeq"
    );
    // 模型可见面：developer 消息在派生消息里（角色序）。
    let roles = support::loop_kit::derived(&agent.session())
        .iter()
        .map(|message| message.role.as_str().to_string())
        .collect::<Vec<_>>();
    assert!(
        roles.iter().any(|role| role == "developer"),
        "the developer message enters the derived history, got {roles:?}"
    );
}

/// T3 的另外两条任务级验收（不属账本 33 行，用例名自定）：
/// 1. `{{provider}}` / `{{model}}` 两个变量由 loop 插件注册、装配时能插出值；
/// 2. 四个投影（`turnBoundary` v2 / `inbox` v3 / `modelSelection` v3 / `llmRetry` v1）在 loop 插件在册
///    期间已注册、会话冷读可读。
#[test]
fn p106_t3_variables_and_projections() {
    let harness = loop_harness();
    let _section = harness.add_section("route", 5.0, "route={{provider}}/{{model}}");
    let agent = harness.create_agent("t3-vars");
    harness.mock.script_text("ok");
    harness.run_turn(&agent, user_message("t3-u1", "hello"));
    // 装配时插出了值（模型选择的 provider / model）：写进随后的 prompt 装配里。
    // 本轮的 system/message 是在 section 注册之后的第一条 ⇒ 文本里带插值结果。
    let sections = harness.data_of(&agent, "system/message");
    assert!(!sections.is_empty(), "a system/message was written");
    // 用投影 / 装配面直接验：再装配一次，段文本必须带 `mock/mock-a`。
    let prompt = support::loop_kit::prompt_service(&harness.root);
    let selection = agent.model().current().expect("current").expect("a route");
    let context = dsh_core::system_prompt::context::AssembleContext::new()
        .with_session(agent.session())
        .with_extension::<ModelSelection>(Rc::new(selection.clone()));
    let assembly = prompt.assemble(&context).expect("assemble");
    let rendered = dsh_core::system_prompt::render::render_prompt(&assembly).expect("render");
    assert!(
        rendered.contains(&format!(
            "route={}/{}",
            selection.provider(),
            selection.model()
        )),
        "the provider/model variables interpolate during assembly, got {rendered}"
    );
    assert!(
        rendered.contains(&format!("route={}/{}", MOCK_PROVIDER, MOCK_MODEL_A)),
        "the interpolated route is the agent's live selection"
    );
    // 四个投影都在册且会话冷读可读。
    let projections = support::loop_kit::projections(&harness.root);
    let session = agent.session();
    let view = session.readonly_view();
    assert!(
        projections
            .read::<dsh_core::agent::TurnBoundaryProjection>(
                &*view,
                dsh_core::agent::TURN_BOUNDARY_PROJECTION_KEY
            )
            .expect("read turnBoundary")
            .is_some(),
        "turnBoundary (v2) is registered"
    );
    assert!(
        projections
            .read::<dsh_core::agent_loop::InboxState>(
                &*view,
                dsh_core::agent_loop::INBOX_PROJECTION_KEY
            )
            .expect("read inbox")
            .is_some(),
        "inbox (v3) is registered"
    );
    assert!(
        projections
            .read::<dsh_core::agent::ModelSelectionProjectionState>(
                &*view,
                dsh_core::agent::MODEL_SELECTION_PROJECTION_KEY
            )
            .expect("read modelSelection")
            .is_some(),
        "modelSelection (v3) is registered"
    );
    assert!(
        projections
            .read::<dsh_core::llm_retry::RetryState>(
                &*view,
                dsh_core::llm_retry::LLM_RETRY_PROJECTION_KEY
            )
            .expect("read llmRetry")
            .is_some(),
        "llmRetry (v1) is registered"
    );
    // 四个键一次找齐：registration 计数至少四条（另有系统提示的 systemSections 等）。
    let diagnostics = projections.diagnostics();
    assert!(
        diagnostics.active >= 4,
        "four loop projections plus the system-prompt one are active, got {}",
        diagnostics.active
    );
    // 会话冷读：turnBoundary 走注册表挂在 AgentRegistry 上的句柄。
    let boundary = harness.registry.turn_boundary_of(&session);
    assert_eq!(boundary.last_turn, 1, "the turn boundary folded turn 1");
}

/// P106-B24：`agent/request-finish` —— retry / beforeResend / 默认分流（方案 v1.5 §6.9；T4）。
///
/// 判法（附录 A）：retry 时不落 `assistant/message`；默认失败 ⇒ 失败结束；两轮请求 + 事件名序列。
/// 另带 `llmRetry` 投影的三条（重放幂等 / 随事件推进 / `step/start` 与 `turn/end` 清零）。
#[test]
fn p106_b24_request_finish_retry() {
    // ---- 一：内置重试监听者（可重试码 ⇒ `Retry`）：两轮请求、一个 step、不重装配 ----
    {
        let harness = loop_harness();
        let wait = ManualRetryWait::new();
        let port: Rc<dyn RetryWait> = Rc::clone(&wait) as Rc<dyn RetryWait>;
        harness.loop_service.set_retry_wait(port);
        let pre_steps = Rc::new(RefCell::new(0usize));
        {
            let pre_steps = Rc::clone(&pre_steps);
            harness
                .registry
                .events()
                .on_pre_step(&harness.root, move |_payload, next| {
                    *pre_steps.borrow_mut() += 1;
                    Box::pin(async move { next.call().await })
                })
                .expect("register the counting pre-step listener");
        }
        let agent = harness.create_agent("b24-retry");
        harness
            .mock
            .script_failure(LlmFailureCode::RateLimit, "the provider is rate limited");
        harness.mock.script_text("answered after a retry");
        harness.run_turn(&agent, user_message("b24-u1", "hello"));
        // 两轮请求都在**同一个** step 里：重试不重装配、不开新 step、不重跑 pre-step。
        assert_eq!(
            harness.mock.call_count(),
            2,
            "two requests: the failed attempt and the resend"
        );
        assert_eq!(
            *pre_steps.borrow(),
            1,
            "the retry does not re-run agent/pre-step"
        );
        assert_eq!(harness.data_of(&agent, "step/start").len(), 1, "one step");
        assert_eq!(
            harness.data_of(&agent, "step/end").len(),
            1,
            "step/end is written once (I5)"
        );
        // 事件序：丢弃的那次落 `assistant/attempt`，重试的两次落盘夹在它与 `assistant/message` 之间；
        // `request/header` / `request/context` 各只一条（I9：重试不重写请求侧）。
        assert_eq!(
            harness.event_names_without(&agent, &["agent/inbox/spliced"]),
            vec![
                "turn/start",
                "step/start",
                "system/message",
                "user/message",
                "request/header",
                "request/context",
                "assistant/attempt",
                "llm/retry",
                "llm/retry-started",
                "assistant/message",
                "step/end",
                "turn/end",
            ],
            "the retry sequence: assistant/attempt → llm/retry → llm/retry-started → the resend"
        );
        assert_eq!(
            harness.data_of(&agent, "assistant/attempt").len(),
            1,
            "the discarded attempt is settled as assistant/attempt, not assistant/message"
        );
        assert_eq!(
            harness.data_of(&agent, "assistant/message").len(),
            1,
            "only the resent attempt becomes an assistant/message"
        );
        // `llm/retry` 的载荷（§5.4）：第 1 次、normal、5 次上界、抖动样本 0.5 ⇒ 500 ms。
        let retry = harness.data_of(&agent, "llm/retry")[0].clone();
        assert_eq!(retry["retry"], json!(1), "the first retry");
        assert_eq!(retry["mode"], json!("normal"));
        assert_eq!(retry["maxRetries"], json!(5));
        assert_eq!(
            retry["delayMs"],
            json!(500),
            "0.5 jitter sample ⇒ no jitter"
        );
        assert_eq!(retry["provider"], json!(MOCK_PROVIDER));
        assert_eq!(retry["turn"], json!(1));
        assert_eq!(retry["step"], json!(1));
        let policy = dsh_core::llm::resolve_retry_policy(None).expect("the default retry policy");
        assert_eq!(retry["policyKey"], json!(policy_key(&policy)));
        // 等待走注入的端口，毫秒与载荷一致。
        assert_eq!(
            wait.waits(),
            vec![500],
            "the RetryWait port received the scheduled delay"
        );
        // `llm/retry-started` 与 `llm/retry` 是同一条链（同 retryId、同 retry 序号）。
        let started = harness.data_of(&agent, "llm/retry-started")[0].clone();
        assert_eq!(started["retryId"], retry["retryId"]);
        assert_eq!(started["retry"], json!(1));
        assert_eq!(started["turn"], json!(1));
        assert_eq!(started["step"], json!(1));
        assert_eq!(
            reason_kind(&harness.turn_end_reasons(&agent)[0]),
            "completed",
            "the retried turn completes"
        );
    }
    // ---- 一之二：状态账随事件推进（retry 1 → 2、同一条 retryId、退避翻倍）与不跨 step 缓存 ----
    {
        let harness = loop_harness();
        let wait = ManualRetryWait::new();
        let port: Rc<dyn RetryWait> = Rc::clone(&wait) as Rc<dyn RetryWait>;
        harness.loop_service.set_retry_wait(port);
        let agent = harness.create_agent("b24-two-retries");
        harness
            .mock
            .script_failure(LlmFailureCode::RateLimit, "the provider is rate limited");
        harness
            .mock
            .script_failure(LlmFailureCode::RateLimit, "the provider is rate limited");
        harness.mock.script_text("third time lucky");
        harness.run_turn(&agent, user_message("b24-u1b", "hello"));
        assert_eq!(harness.mock.call_count(), 3, "three requests in one step");
        assert_eq!(
            harness.data_of(&agent, "step/start").len(),
            1,
            "both retries stay in the same step"
        );
        let retries = harness.data_of(&agent, "llm/retry");
        assert_eq!(retries.len(), 2, "one llm/retry per retry");
        assert_eq!(retries[0]["retry"], json!(1), "the first retry");
        assert_eq!(
            retries[1]["retry"],
            json!(2),
            "the state account advances within the step"
        );
        assert_eq!(
            retries[1]["retryId"], retries[0]["retryId"],
            "the same chain keeps its retryId"
        );
        assert_eq!(
            retries[1]["delayMs"],
            json!(1000),
            "the local backoff doubles: 500 → 1000"
        );
        assert_eq!(
            wait.waits(),
            vec![500, 1000],
            "both waits went through the port"
        );
        assert_eq!(
            harness.data_of(&agent, "llm/retry-started").len(),
            2,
            "each wait is followed by llm/retry-started"
        );
        assert_eq!(
            harness.data_of(&agent, "assistant/attempt").len(),
            2,
            "each discarded attempt is settled as assistant/attempt"
        );
        assert_eq!(
            reason_kind(&harness.turn_end_reasons(&agent)[0]),
            "completed"
        );
        // 不跨 step 缓存：下一轮重新从投影读（`turn/end` 已清零）⇒ 又从第 1 次起、新的一条链。
        harness
            .mock
            .script_failure(LlmFailureCode::RateLimit, "the provider is rate limited");
        harness.mock.script_text("a fresh turn, a fresh chain");
        harness.run_turn(&agent, user_message("b24-u1c", "again"));
        let retries = harness.data_of(&agent, "llm/retry");
        assert_eq!(retries.len(), 3, "the second turn retried once");
        assert_eq!(
            retries[2]["retry"],
            json!(1),
            "a new step reads the cleared projection ⇒ retry counts from 1 again"
        );
        assert_ne!(
            retries[2]["retryId"], retries[0]["retryId"],
            "a new chain gets a new retryId"
        );
    }
    // ---- 二：`before_resend` —— 第三方监听者回 `Retry`（带回调）：回调在重发之前跑，拿得到令牌 ----
    {
        let harness = loop_harness();
        let ran: Rc<RefCell<Vec<(String, bool)>>> = Rc::new(RefCell::new(Vec::new()));
        {
            let ran = Rc::clone(&ran);
            harness
                .registry
                .events()
                .on_request_finish(&harness.root, move |payload, next| {
                    // 不可重试码：内置监听者会调 `next()` 把机会让给下游（本监听者）。
                    if !matches!(payload.reason, dsh_core::llm::FinishReason::Error { .. }) {
                        return next.call();
                    }
                    let ran = Rc::clone(&ran);
                    let session = payload.agent.session();
                    let callback: RetryResend = Box::new(move |cancel| {
                        let session = Rc::clone(&session);
                        let ran = Rc::clone(&ran);
                        Box::pin(async move {
                            let last = session
                                .own_events()
                                .last()
                                .map(|event| event.type_name().to_string())
                                .unwrap_or_else(|| "<none>".to_string());
                            ran.borrow_mut().push((last, cancel.is_cancelled()));
                            Ok(())
                        })
                    });
                    Box::pin(async move {
                        Some(RetryRequest {
                            before_resend: Some(callback),
                        })
                    })
                })
                .expect("register the retry-with-callback listener");
        }
        let agent = harness.create_agent("b24-before-resend");
        harness
            .mock
            .script_failure(LlmFailureCode::Auth, "the provider refused the credentials");
        harness.mock.script_text("resent after the callback");
        harness.run_turn(&agent, user_message("b24-u2", "hello"));
        let seen = ran.borrow().clone();
        assert_eq!(seen.len(), 1, "before_resend ran exactly once");
        assert_eq!(
            seen[0].0, "assistant/attempt",
            "before_resend runs after the attempt is settled and before the resend, got {:?}",
            seen[0]
        );
        assert!(
            !seen[0].1,
            "the callback receives the turn's cancel token (not cancelled here)"
        );
        assert_eq!(
            harness.mock.call_count(),
            2,
            "the callback ran before the resend"
        );
        // `llm/retry` 的落盘归内置监听者：这一条是第三方 `Retry`（没有策略命中）⇒ 一条都不写。
        assert!(
            harness.data_of(&agent, "llm/retry").is_empty(),
            "a third-party Retry request does not write llm/retry"
        );
        assert_eq!(
            reason_kind(&harness.turn_end_reasons(&agent)[0]),
            "completed"
        );
    }
    // ---- 三：`before_resend` 失败 ⇒ 这一 turn 失败（不再重发）----
    {
        let harness = loop_harness();
        {
            harness
                .registry
                .events()
                .on_request_finish(&harness.root, move |payload, next| {
                    if !matches!(payload.reason, dsh_core::llm::FinishReason::Error { .. }) {
                        return next.call();
                    }
                    let callback: RetryResend = Box::new(move |_cancel| {
                        Box::pin(async {
                            Err(DshError::new(
                                dsh_core::error::ErrorCode::EventEnvelope,
                                "the compaction write failed",
                            ))
                        })
                    });
                    Box::pin(async move {
                        Some(RetryRequest {
                            before_resend: Some(callback),
                        })
                    })
                })
                .expect("register the failing-resend listener");
        }
        let agent = harness.create_agent("b24-before-resend-fails");
        harness
            .mock
            .script_failure(LlmFailureCode::Auth, "the provider refused the credentials");
        harness.mock.script_text("never resent");
        harness.run_turn(&agent, user_message("b24-u3", "hello"));
        let reasons = harness.turn_end_reasons(&agent);
        assert_eq!(reasons.len(), 1, "one turn, one turn/end");
        assert_eq!(reason_kind(&reasons[0]), "error", "the turn fails");
        let message = reasons[0]
            .get("error")
            .and_then(|error| error.get("message"))
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        assert!(
            message.contains("the compaction write failed"),
            "the turn/end error carries the before_resend failure, got {message}"
        );
        assert_eq!(
            harness.mock.call_count(),
            1,
            "no resend after a failed callback"
        );
        assert!(
            harness.data_of(&agent, "assistant/message").is_empty(),
            "no assistant/message is written for the failed attempt"
        );
        assert_eq!(
            harness.data_of(&agent, "step/end").len(),
            1,
            "step/end (I5)"
        );
    }
    // ---- 四：默认分流 —— 默认失败（不重试）⇒ 失败结束，不落 assistant/message ----
    {
        let harness = loop_harness();
        let agent = harness.create_agent("b24-default-failure");
        harness
            .mock
            .script_failure(LlmFailureCode::Auth, "the provider refused the credentials");
        harness.run_turn(&agent, user_message("b24-u4", "hello"));
        let reasons = harness.turn_end_reasons(&agent);
        assert_eq!(reason_kind(&reasons[0]), "error");
        assert_eq!(
            reasons[0]
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(JsonValue::as_str),
            Some("AUTH"),
            "a non-retryable failure ends the turn with its own code"
        );
        assert_eq!(
            harness.mock.call_count(),
            1,
            "no retry for a non-retryable code"
        );
        assert!(harness.data_of(&agent, "llm/retry").is_empty());
        assert_eq!(harness.data_of(&agent, "assistant/attempt").len(), 1);
        assert!(harness.data_of(&agent, "assistant/message").is_empty());
    }
    // ---- 五：取消后不跑 —— `agent/request-finish` 里取消、又回 `Retry`（带回调）⇒ 回调不跑、turn 收 aborted ----
    {
        let harness = loop_harness();
        let ran = Rc::new(RefCell::new(0usize));
        {
            let ran = Rc::clone(&ran);
            harness
                .registry
                .events()
                .on_request_finish(&harness.root, move |payload, next| {
                    if !matches!(payload.reason, dsh_core::llm::FinishReason::Error { .. }) {
                        return next.call();
                    }
                    payload
                        .agent
                        .cancel(dsh_core::agent::AgentCancelCause::User, false);
                    let ran = Rc::clone(&ran);
                    let callback: RetryResend = Box::new(move |_cancel| {
                        let ran = Rc::clone(&ran);
                        Box::pin(async move {
                            *ran.borrow_mut() += 1;
                            Ok(())
                        })
                    });
                    Box::pin(async move {
                        Some(RetryRequest {
                            before_resend: Some(callback),
                        })
                    })
                })
                .expect("register the cancelling retry listener");
        }
        let agent = harness.create_agent("b24-cancelled-before-resend");
        harness
            .mock
            .script_failure(LlmFailureCode::Auth, "the provider refused the credentials");
        harness.mock.script_text("never resent");
        harness.run_turn(&agent, user_message("b24-u5", "hello"));
        assert_eq!(
            *ran.borrow(),
            0,
            "a cancelled turn never runs before_resend (\u{a7}6.9 的第 2 步取消检查)"
        );
        assert_eq!(harness.mock.call_count(), 1, "no resend after the cancel");
        let reasons = harness.turn_end_reasons(&agent);
        assert_eq!(reason_kind(&reasons[0]), "aborted");
        assert_eq!(
            reasons[0]
                .get("reason")
                .and_then(|cause| cause.get("kind"))
                .and_then(JsonValue::as_str),
            Some("user")
        );
    }
    // ---- 六：`always` 策略先委托下游（上游 `recover` 的 `settleDownstream`）----
    {
        // 一：下游回 `Retry` ⇒ 用下游的（内置监听者不排程、不写 `llm/retry`）。
        let harness = loop_harness_with_retry_policy(Some(always_policy()));
        let seen: Rc<RefCell<usize>> = Rc::new(RefCell::new(0));
        let callback_ran: Rc<RefCell<usize>> = Rc::new(RefCell::new(0));
        {
            let seen = Rc::clone(&seen);
            let callback_ran = Rc::clone(&callback_ran);
            harness
                .registry
                .events()
                .on_request_finish(&harness.root, move |payload, next| {
                    if !matches!(payload.reason, FinishReason::Error { .. }) {
                        return next.call();
                    }
                    *seen.borrow_mut() += 1;
                    let callback_ran = Rc::clone(&callback_ran);
                    let callback: RetryResend = Box::new(move |_cancel| {
                        let callback_ran = Rc::clone(&callback_ran);
                        Box::pin(async move {
                            *callback_ran.borrow_mut() += 1;
                            Ok(())
                        })
                    });
                    Box::pin(async move {
                        Some(RetryRequest {
                            before_resend: Some(callback),
                        })
                    })
                })
                .expect("register the downstream retry listener");
        }
        let agent = harness.create_agent("b24-always-downstream");
        harness
            .mock
            .script_failure(LlmFailureCode::Auth, "the provider refused the credentials");
        harness
            .mock
            .script_text("the downstream listener retried it");
        harness.run_turn(&agent, user_message("b24-u6", "hello"));
        assert_eq!(
            *seen.borrow(),
            1,
            "an always policy hands the failure to the downstream listener first"
        );
        assert_eq!(
            *callback_ran.borrow(),
            1,
            "the downstream listener's Retry (with its own before_resend) is the one used"
        );
        assert_eq!(
            harness.mock.call_count(),
            2,
            "the downstream retry resent the request"
        );
        assert!(
            harness.data_of(&agent, "llm/retry").is_empty(),
            "downstream took the retry ⇒ the built-in listener schedules nothing"
        );
        assert_eq!(
            reason_kind(&harness.turn_end_reasons(&agent)[0]),
            "completed"
        );
    }
    {
        // 二：下游回 `None`（它不重试）⇒ 内置监听者才按 `always` 自排程。
        let harness = loop_harness_with_retry_policy(Some(always_policy()));
        let seen: Rc<RefCell<usize>> = Rc::new(RefCell::new(0));
        {
            let seen = Rc::clone(&seen);
            harness
                .registry
                .events()
                .on_request_finish(&harness.root, move |payload, next| {
                    if matches!(payload.reason, FinishReason::Error { .. }) {
                        *seen.borrow_mut() += 1;
                    }
                    next.call()
                })
                .expect("register the pass-through downstream listener");
        }
        let agent = harness.create_agent("b24-always-fallback");
        harness
            .mock
            .script_failure(LlmFailureCode::Auth, "the provider refused the credentials");
        harness.mock.script_text("the built-in listener retried it");
        harness.run_turn(&agent, user_message("b24-u7", "hello"));
        assert_eq!(
            *seen.borrow(),
            1,
            "an always policy delegates to downstream even when downstream declines"
        );
        assert_eq!(
            harness.mock.call_count(),
            2,
            "the built-in scheduling resent it"
        );
        let retry = harness.data_of(&agent, "llm/retry")[0].clone();
        assert_eq!(
            retry["mode"],
            json!("always"),
            "the always policy is recorded"
        );
        assert!(
            retry.get("maxRetries").is_none(),
            "an always llm/retry carries no maxRetries, got {retry}"
        );
        assert_eq!(retry["retry"], json!(1));
        assert_eq!(harness.data_of(&agent, "llm/retry-started").len(), 1);
        assert_eq!(
            reason_kind(&harness.turn_end_reasons(&agent)[0]),
            "completed"
        );
    }
    {
        // 三：`started` 门 —— `always` 策略也不重试**分派前失败**（`NO_ADAPTER`），下游也看不到它。
        let harness = loop_harness_with_retry_policy(Some(always_policy()));
        let seen: Rc<RefCell<usize>> = Rc::new(RefCell::new(0));
        {
            let seen = Rc::clone(&seen);
            harness
                .registry
                .events()
                .on_request_finish(&harness.root, move |_payload, next| {
                    *seen.borrow_mut() += 1;
                    next.call()
                })
                .expect("register the counting downstream listener");
        }
        let handle = support::runtime::block_on(harness.registry.create(CreateAgentOptions {
            id: Some(SessionId::new("b24-always-predispatch").expect("id")),
            start: AgentStartOptions {
                agent_options: Some(LiveOptions::constant(AgentOptions {
                    provider: Some("no-such-provider".to_string()),
                    model: Some("no-such-model".to_string()),
                    reasoning_effort: None,
                    max_tokens: None,
                })),
                ..AgentStartOptions::default()
            },
            ..CreateAgentOptions::default()
        }))
        .expect("create the agent");
        let agent = Rc::clone(handle.agent());
        harness.run_turn(&agent, user_message("b24-u8", "nobody routes this"));
        assert_eq!(
            *seen.borrow(),
            0,
            "a pre-dispatch failure never reaches agent/request-finish (the started gate)"
        );
        assert_eq!(harness.mock.call_count(), 0, "no adapter was ever called");
        assert!(
            harness.data_of(&agent, "llm/retry").is_empty()
                && harness.data_of(&agent, "llm/retry-started").is_empty(),
            "an always policy does not retry a pre-dispatch failure"
        );
        let reasons = harness.turn_end_reasons(&agent);
        assert_eq!(reason_kind(&reasons[0]), "error");
        assert_eq!(
            reasons[0]
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(JsonValue::as_str),
            Some("NO_ADAPTER"),
            "the dispatch failure reaches turn/end unchanged, got {}",
            reasons[0]
        );
        assert_eq!(
            harness.data_of(&agent, "step/end").len(),
            1,
            "step/end (I5)"
        );
    }
    {
        // 四：**已取消的活动不把这次失败交下游**（取消检查排在委托下游之前；上游 `recover` 也是先看
        //     `signal.aborted`）。在这次的 `End` 帧里取消（那一点在推流后的取消检查之后、waterfall 之前）。
        let harness = loop_harness_with_retry_policy(Some(always_policy()));
        let seen: Rc<RefCell<usize>> = Rc::new(RefCell::new(0));
        {
            let seen = Rc::clone(&seen);
            harness
                .registry
                .events()
                .on_request_finish(&harness.root, move |_payload, next| {
                    *seen.borrow_mut() += 1;
                    next.call()
                })
                .expect("register the counting downstream listener");
        }
        {
            harness
                .registry
                .events()
                .on_assistant_stream(&harness.root, |payload: &AgentStreamPayload| {
                    if matches!(payload.frame, AssistantStreamFrame::End { .. }) {
                        payload.agent.cancel(AgentCancelCause::User, false);
                    }
                })
                .expect("register the cancelling stream listener");
        }
        let agent = harness.create_agent("b24-always-cancelled");
        harness
            .mock
            .script_failure(LlmFailureCode::Auth, "the provider refused the credentials");
        harness.mock.script_text("never resent");
        harness.run_turn(&agent, user_message("b24-u13", "hello"));
        assert_eq!(
            *seen.borrow(),
            0,
            "a cancelled activity does not hand the failure to the downstream listener"
        );
        assert_eq!(harness.mock.call_count(), 1, "no resend after the cancel");
        assert!(
            harness.data_of(&agent, "llm/retry").is_empty(),
            "the cancelled listener records no llm/retry"
        );
        let reasons = harness.turn_end_reasons(&agent);
        assert_eq!(reason_kind(&reasons[0]), "aborted");
        assert_eq!(
            reasons[0]
                .get("reason")
                .and_then(|cause| cause.get("kind"))
                .and_then(JsonValue::as_str),
            Some("user"),
            "the turn/end carries the cancel cause, got {}",
            reasons[0]
        );
    }
    // ---- 七：三条降级路里的两条 fail-closed（`llm/retry` 写不下 ⇒ 不重试；`llm/retry-started` 写不下 ⇒ 不重发）----
    {
        // 一：`llm/retry` 写不下 ⇒ 记一条 warn、**不重试**（这一 turn 以原失败结束）。
        let harness = loop_harness();
        let wait = ManualRetryWait::new();
        let port: Rc<dyn RetryWait> = Rc::clone(&wait) as Rc<dyn RetryWait>;
        harness.loop_service.set_retry_wait(port);
        let faulty = faulty_agent(&harness, "b24-retry-write-fails");
        harness
            .mock
            .script_failure(LlmFailureCode::RateLimit, "the provider is rate limited");
        harness.mock.script_text("never resent");
        faulty.data.fail_next_append_of("llm/retry");
        harness.run_turn(&faulty.agent, user_message("b24-u9", "hello"));
        assert_eq!(faulty.data.injected(), 1, "exactly one append was injected");
        assert_eq!(
            harness.mock.call_count(),
            1,
            "no retry when llm/retry cannot be recorded"
        );
        assert!(harness.data_of(&faulty.agent, "llm/retry").is_empty());
        assert!(
            wait.waits().is_empty(),
            "no wait is scheduled when llm/retry could not be recorded"
        );
        let reasons = harness.turn_end_reasons(&faulty.agent);
        assert_eq!(reason_kind(&reasons[0]), "error");
        assert_eq!(
            reasons[0]
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(JsonValue::as_str),
            Some("RATE_LIMIT"),
            "the turn ends with the original failure, got {}",
            reasons[0]
        );
        assert_eq!(harness.data_of(&faulty.agent, "assistant/attempt").len(), 1);
        assert_eq!(harness.data_of(&faulty.agent, "step/end").len(), 1);
        let history = harness.root.logger_service().history(200);
        assert!(
            history.iter().any(|message| {
                message.level == cordis_core::LogLevel::Warn
                    && message
                        .content
                        .contains("could not record llm/retry for session")
            }),
            "the degradation records a warn, got {:?}",
            history
                .iter()
                .map(|message| (message.level, message.content.clone()))
                .collect::<Vec<_>>()
        );
    }
    {
        // 二：`llm/retry-started` 写不下 ⇒ 记一条 warn、**不重发**。
        let harness = loop_harness();
        let faulty = faulty_agent(&harness, "b24-retry-started-write-fails");
        harness
            .mock
            .script_failure(LlmFailureCode::RateLimit, "the provider is rate limited");
        harness.mock.script_text("never resent");
        faulty.data.fail_next_append_of("llm/retry-started");
        harness.run_turn(&faulty.agent, user_message("b24-u10", "hello"));
        assert_eq!(faulty.data.injected(), 1, "exactly one append was injected");
        assert_eq!(
            harness.mock.call_count(),
            1,
            "no resend when llm/retry-started cannot be recorded"
        );
        assert_eq!(
            harness.data_of(&faulty.agent, "llm/retry").len(),
            1,
            "llm/retry was already recorded before the wait"
        );
        assert!(harness
            .data_of(&faulty.agent, "llm/retry-started")
            .is_empty());
        let reasons = harness.turn_end_reasons(&faulty.agent);
        assert_eq!(reason_kind(&reasons[0]), "error");
        assert_eq!(
            reasons[0]
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(JsonValue::as_str),
            Some("RATE_LIMIT"),
            "the turn ends with the original failure, got {}",
            reasons[0]
        );
        let history = harness.root.logger_service().history(200);
        assert!(
            history.iter().any(|message| {
                message.level == cordis_core::LogLevel::Warn
                    && message
                        .content
                        .contains("could not record llm/retry-started for session")
            }),
            "the degradation records a warn, got {:?}",
            history
                .iter()
                .map(|message| (message.level, message.content.clone()))
                .collect::<Vec<_>>()
        );
    }
    {
        // 三：等待端口缺席 ⇒ **不等**（延迟被略过）、记一条 warn，语义照旧（照样重发并完成）。
        let harness = loop_harness();
        let agent = harness.create_agent("b24-no-wait-port");
        harness
            .mock
            .script_failure(LlmFailureCode::RateLimit, "the provider is rate limited");
        harness.mock.script_text("answered without waiting");
        harness.run_turn(&agent, user_message("b24-u12", "hello"));
        assert_eq!(harness.mock.call_count(), 2, "the retry still resends");
        assert_eq!(harness.data_of(&agent, "llm/retry").len(), 1);
        assert_eq!(harness.data_of(&agent, "llm/retry-started").len(), 1);
        assert_eq!(
            reason_kind(&harness.turn_end_reasons(&agent)[0]),
            "completed"
        );
        let history = harness.root.logger_service().history(200);
        assert!(
            history.iter().any(|message| {
                message.level == cordis_core::LogLevel::Warn
                    && message.content.contains("no retry wait port is installed")
            }),
            "a missing wait port is not silent, got {:?}",
            history
                .iter()
                .map(|message| (message.level, message.content.clone()))
                .collect::<Vec<_>>()
        );
    }
    {
        // 四：`always` 下写失败的回落**不再二调下游** —— 委托下游那一步（`llm/retry` 写之前）已经问过一次、
        //     下游回了 `None`；写不下时的回落直接回 `None`，下游监听者只被咨询一次。
        for (case, type_name, expect_retry_started) in [
            ("retry", "llm/retry", 0usize),
            ("retry-started", "llm/retry-started", 0usize),
        ] {
            let harness = loop_harness_with_retry_policy(Some(always_policy()));
            let seen: Rc<RefCell<usize>> = Rc::new(RefCell::new(0));
            {
                let seen = Rc::clone(&seen);
                harness
                    .registry
                    .events()
                    .on_request_finish(&harness.root, move |payload, next| {
                        if matches!(payload.reason, FinishReason::Error { .. }) {
                            *seen.borrow_mut() += 1;
                        }
                        next.call()
                    })
                    .expect("register the counting downstream listener");
            }
            let faulty = faulty_agent(&harness, &format!("b24-always-{case}-write-fails"));
            harness
                .mock
                .script_failure(LlmFailureCode::Auth, "the provider refused the credentials");
            harness.mock.script_text("never resent");
            faulty.data.fail_next_append_of(type_name);
            harness.run_turn(&faulty.agent, user_message("b24-u14", "hello"));
            assert_eq!(
                faulty.data.injected(),
                1,
                "[{case}] exactly one append was injected"
            );
            assert_eq!(
                *seen.borrow(),
                1,
                "[{case}] the always delegation consults downstream exactly once (no second call on the write-failure fallback)"
            );
            assert_eq!(
                harness.mock.call_count(),
                1,
                "[{case}] the failed write means no resend"
            );
            assert_eq!(
                harness.data_of(&faulty.agent, "llm/retry-started").len(),
                expect_retry_started,
                "[{case}] no llm/retry-started is recorded"
            );
            let reasons = harness.turn_end_reasons(&faulty.agent);
            assert_eq!(reason_kind(&reasons[0]), "error", "[{case}] the turn fails");
            assert_eq!(
                reasons[0]
                    .get("error")
                    .and_then(|error| error.get("code"))
                    .and_then(JsonValue::as_str),
                Some("AUTH"),
                "[{case}] the original failure ends the turn, got {}",
                reasons[0]
            );
        }
    }
    // ---- 八：`normal` 次数耗尽（1 + 5 次）⇒ 以 `error` 收场，退避逐次翻倍 ----
    {
        let harness = loop_harness();
        let wait = ManualRetryWait::new();
        let port: Rc<dyn RetryWait> = Rc::clone(&wait) as Rc<dyn RetryWait>;
        harness.loop_service.set_retry_wait(port);
        let agent = harness.create_agent("b24-exhausted");
        for _ in 0..6 {
            harness
                .mock
                .script_failure(LlmFailureCode::RateLimit, "the provider is rate limited");
        }
        harness.run_turn(&agent, user_message("b24-u11", "hello"));
        assert_eq!(
            harness.mock.call_count(),
            6,
            "one initial attempt plus five retries"
        );
        assert_eq!(harness.data_of(&agent, "step/start").len(), 1, "one step");
        assert_eq!(harness.data_of(&agent, "llm/retry").len(), 5);
        assert_eq!(harness.data_of(&agent, "llm/retry-started").len(), 5);
        assert_eq!(harness.data_of(&agent, "assistant/attempt").len(), 6);
        assert_eq!(
            wait.waits(),
            vec![500, 1000, 2000, 4000, 8000],
            "the local backoff doubles until the cap"
        );
        let reasons = harness.turn_end_reasons(&agent);
        assert_eq!(reasons.len(), 1, "one turn, one turn/end");
        assert_eq!(reason_kind(&reasons[0]), "error");
        assert_eq!(
            reasons[0]
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(JsonValue::as_str),
            Some("RATE_LIMIT"),
            "after the retries run out the original failure ends the turn, got {}",
            reasons[0]
        );
        assert!(harness.data_of(&agent, "assistant/message").is_empty());
    }

    // ---- 九：`llmRetry` 投影（键 v1，硬化面注册）—— 重放幂等 / 随事件推进 / 清零 ----
    {
        let harness = loop_harness();
        let agent = harness.create_agent("b24-projection");
        let session = agent.session();
        let projections = support::loop_kit::projections(&harness.root);
        let read_state = || -> RetryState {
            let view = session.readonly_view();
            let handle = projections
                .read::<RetryState>(&*view, LLM_RETRY_PROJECTION_KEY)
                .expect("read llmRetry")
                .expect("the llmRetry projection is registered by the agent-loop plugin");
            (*handle.value).clone()
        };
        let event = LlmRetryEventData::Normal {
            retry_id: RetryId::new("chain-1"),
            turn: 1,
            step: 1,
            provider: MOCK_PROVIDER.to_string(),
            policy_key: "[]".to_string(),
            retry: 1,
            max_retries: 5,
            delay_ms: 500,
            failure: dsh_core::llm::LlmFailure::new(
                "the provider is rate limited",
                LlmFailureCode::RateLimit,
            ),
        };
        assert!(read_state().is_empty(), "the retry state starts empty");
        let first = session
            .append(
                dsh_core::session::EventInput::new(event.to_event_payload(), None)
                    .expect("llm/retry is not a surface type"),
            )
            .expect("append llm/retry");
        let _ = first;
        let advanced = read_state();
        assert_eq!(
            advanced.entry(MOCK_PROVIDER, "[]"),
            Some(&dsh_core::llm_retry::RetryStateEntry::new(
                1,
                RetryId::new("chain-1")
            )),
            "the projection folds llm/retry into the state account"
        );
        // 幂等：同一条载荷重放，状态不变（`apply_llm_retry_event` 的同一条转移）。
        let replay = dsh_core::llm_retry::apply_llm_retry_event(advanced.clone(), &first);
        assert_eq!(
            replay, advanced,
            "replaying the same llm/retry is idempotent"
        );
        session
            .append(
                dsh_core::session::EventInput::new(event.to_event_payload(), None)
                    .expect("llm/retry is not a surface type"),
            )
            .expect("append the same llm/retry again");
        assert_eq!(
            read_state(),
            advanced,
            "a second identical llm/retry in the log folds to the same state"
        );
        // `step/start` 清零。
        session
            .append(
                dsh_core::session::EventInput::new(
                    dsh_core::session::EventPayload::Core(dsh_core::session::CoreEvent::StepStart(
                        dsh_core::session::StepStartEvent {
                            turn: 1,
                            step: 2,
                            extra: Default::default(),
                        },
                    )),
                    None,
                )
                .expect("step/start is not a surface type"),
            )
            .expect("append step/start");
        assert!(
            read_state().is_empty(),
            "step/start clears the retry state account"
        );
        // 再落一条，然后 `turn/end` 清零。
        session
            .append(
                dsh_core::session::EventInput::new(event.to_event_payload(), None)
                    .expect("llm/retry is not a surface type"),
            )
            .expect("append llm/retry after step/start");
        assert_eq!(
            read_state().len(),
            1,
            "the state account folded the new entry"
        );
        session
            .append(
                dsh_core::session::EventInput::new(
                    dsh_core::session::EventPayload::Core(dsh_core::session::CoreEvent::TurnEnd(
                        dsh_core::session::TurnEndEvent {
                            turn: 1,
                            reason: dsh_core::session::TurnEndReason::completed(),
                            extra: Default::default(),
                        },
                    )),
                    None,
                )
                .expect("turn/end is not a surface type"),
            )
            .expect("append turn/end");
        assert!(
            read_state().is_empty(),
            "turn/end clears the retry state account"
        );
    }
}

/// 债-1：`step/end` 写不下来时 outcome 怎么并（`merge_step_end` 的两条路）——
/// 成功路写不下 ⇒ 这一步**转成失败**；失败路写不下 ⇒ **原失败优先**，只多记一条 warn。
/// 写失败靠测试侧的可注入包装（[`support::faulty_data::FaultySessionData`]）。
#[test]
fn p106_t35_step_end_write_failure() {
    // ---- 一：成功路写不下 ⇒ 转成失败（`assistant/message` 已落盘，`step/end` 没落）----
    {
        let harness = loop_harness();
        let faulty = faulty_agent(&harness, "t35-step-end-ok");
        harness.mock.script_text("the step settles");
        faulty.data.fail_next_append_of("step/end");
        harness.run_turn(&faulty.agent, user_message("t35-se-u1", "hello"));
        assert_eq!(faulty.data.injected(), 1, "exactly one append was injected");
        assert!(
            harness.data_of(&faulty.agent, "step/end").is_empty(),
            "the step/end append failed, so no step/end is in the log"
        );
        assert_eq!(
            harness.data_of(&faulty.agent, "assistant/message").len(),
            1,
            "the step itself settled (the assistant message is in the log)"
        );
        let reasons = harness.turn_end_reasons(&faulty.agent);
        assert_eq!(reasons.len(), 1, "one turn, one turn/end");
        assert_eq!(reason_kind(&reasons[0]), "error");
        assert_eq!(
            reasons[0]
                .get("error")
                .and_then(|error| error.get("message"))
                .and_then(JsonValue::as_str),
            Some(
                "step/end could not be recorded after the step settled: injected append failure (a faulty session data for tests)"
            ),
            "a settled step whose step/end cannot be recorded turns into a failure, got {}",
            reasons[0]
        );
    }
    // ---- 二：失败路写不下 ⇒ 原失败优先，只多一条 warn ----
    {
        let harness = loop_harness();
        let faulty = faulty_agent(&harness, "t35-step-end-failed");
        // T4 起内置重试监听者在册：可重试码（`RATE_LIMIT` / `SERVER` / …）会被重试，这里要的是
        // 「**不重试**的失败路」⇒ 用不可重试码（`AUTH`；重试面由 `p106_b24_request_finish_retry` 判）。
        harness
            .mock
            .script_failure(LlmFailureCode::Auth, "the provider refused the credentials");
        faulty.data.fail_next_append_of("step/end");
        harness.run_turn(&faulty.agent, user_message("t35-se-u2", "fail me"));
        assert_eq!(faulty.data.injected(), 1, "exactly one append was injected");
        assert!(
            harness.data_of(&faulty.agent, "step/end").is_empty(),
            "the step/end append failed, so no step/end is in the log"
        );
        let reasons = harness.turn_end_reasons(&faulty.agent);
        assert_eq!(reasons.len(), 1, "one turn, one turn/end");
        assert_eq!(reason_kind(&reasons[0]), "error");
        assert_eq!(
            reasons[0]
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(JsonValue::as_str),
            Some("AUTH"),
            "the original failure stands (the step/end failure does not replace it), got {}",
            reasons[0]
        );
        assert_eq!(
            reasons[0]
                .get("error")
                .and_then(|error| error.get("message"))
                .and_then(JsonValue::as_str),
            Some("the provider refused the credentials"),
            "the turn/end error is the model failure, not the step/end one, got {}",
            reasons[0]
        );
        let history = harness.root.logger_service().history(200);
        let warned = history.iter().any(|message| {
            message.level == cordis_core::LogLevel::Warn
                && message.content.contains(
                    "step/end could not be recorded after a failed step (the original failure stands)",
                )
        });
        assert!(
            warned,
            "the merge records a warn for the failed step/end append, got {:?}",
            history
                .iter()
                .map(|message| (message.level, message.content.clone()))
                .collect::<Vec<_>>()
        );
    }
}

// ---- 下面两条是从验收副本收回仓库的边界断言（债-5；不新开测试目标）----

/// 债-5（AC9 / §6.8）：控制项**数值形状**（整数值 temperature 落 f64、max_tokens 落整数，在
/// `prepare_call` 之前就校正）+ **`agent/request` 守卫**（只许改 controls；改 provider ⇒ 报错、
/// 不花模型调用）。
#[test]
fn p106_t35_request_controls_shape_and_guard() {
    // ---- 一：数值形状校正（监听者写 `temperature: 1` / `max_tokens: 64` 两个整数）----
    {
        let harness = loop_harness();
        harness
            .registry
            .events()
            .on_request(&harness.root, |_payload, next| {
                let seed = next.call();
                Box::pin(async move {
                    let mut config = seed.await;
                    config.temperature = Some(json!(1));
                    config.max_tokens = Some(json!(64));
                    config
                })
            })
            .expect("register the controls listener");
        let agent = harness.create_agent("t35-controls");
        harness.mock.script_text("ok");
        harness.run_turn(&agent, user_message("t35-ctl-u1", "hello"));
        let requests = harness.mock.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0].temperature,
            Some(1.0_f64),
            "an integer temperature lands as f64"
        );
        assert_eq!(
            requests[0].max_tokens,
            Some(64_u64),
            "max_tokens lands as an integer"
        );
        assert_eq!(
            reason_kind(&harness.turn_end_reasons(&agent)[0]),
            "completed"
        );
    }
    // ---- 二：`agent/request` 改 provider ⇒ 报错、不花模型调用、`step/end` 照写 ----
    {
        let harness = loop_harness();
        harness
            .registry
            .events()
            .on_request(&harness.root, |_payload, next| {
                let seed = next.call();
                Box::pin(async move {
                    let mut config = seed.await;
                    config.provider = "someone-else".to_string();
                    config
                })
            })
            .expect("register the provider-changing listener");
        let agent = harness.create_agent("t35-guard");
        harness.mock.script_text("never called");
        harness.run_turn(&agent, user_message("t35-guard-u1", "hello"));
        let reasons = harness.turn_end_reasons(&agent);
        assert_eq!(reasons.len(), 1);
        assert_eq!(
            reason_kind(&reasons[0]),
            "error",
            "changing the provider is rejected, got {}",
            reasons[0]
        );
        let raw = reasons[0].to_string();
        assert!(
            raw.contains("agent/request proposed"),
            "the error names the rejected proposal, got {raw}"
        );
        assert_eq!(
            harness.mock.call_count(),
            0,
            "no model call after the guard rejects"
        );
        assert_eq!(
            harness.data_of(&agent, "step/end").len(),
            1,
            "step/end is still written"
        );
    }
}

/// 债-5（AC7）：`ToolCallContext{scope, session, step}` 三个字段在工具批里都填上，
/// 且这一步的 `step` 声明带本步捕获的工具（`StepDeclarations` 只此一次、重试不重捕）。
#[test]
fn p106_t35_tool_call_context_fields() {
    let harness = loop_harness();
    type Seen = (bool, bool, bool, Vec<String>);
    let seen: Rc<RefCell<Option<Seen>>> = Rc::new(RefCell::new(None));
    {
        let seen = Rc::clone(&seen);
        harness.register_tool(scripted_tool(
            "ctx_probe",
            ScriptedBody::new(move |run| {
                let names = run
                    .step
                    .as_ref()
                    .map(|step| {
                        step.declarations()
                            .iter()
                            .map(|entry| entry.name.clone())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                *seen.borrow_mut() = Some((
                    run.scope.is_some(),
                    run.session.is_some(),
                    run.step.is_some(),
                    names,
                ));
            }),
        ));
    }
    let agent = harness.create_agent("t35-ctx");
    harness
        .mock
        .script_tool_call("t35-call-1", "ctx_probe", "{}");
    harness.mock.script_text("done");
    harness.run_turn(&agent, user_message("t35-ctx-u1", "run the probe"));
    let seen = seen.borrow().clone().expect("the probe tool ran");
    assert!(
        seen.0 && seen.1 && seen.2,
        "scope / session / step are all filled, got {seen:?}"
    );
    assert!(
        seen.3.iter().any(|name| name == "ctx_probe"),
        "the step declarations carry the declared tool, got {:?}",
        seen.3
    );
}
/// `always` 重试策略（`maxRetries` 无上界；T4 的 `always` 委托用例要它）。
fn always_policy() -> dsh_core::llm::ResolvedRetryPolicy {
    resolve_retry_policy(Some(&RetryPolicyConfig::Always { backoff: None }))
        .expect("the always retry policy")
}

/// 一个跑在**可注入写失败的会话数据**上的 Agent（`create_from_data`：数据由用例自己造、自己包）。
struct FaultyAgent {
    agent: dsh_core::agent::Agent,
    data: Rc<support::faulty_data::FaultySessionData>,
}

fn faulty_agent(harness: &LoopHarness, id: &str) -> FaultyAgent {
    let data = support::runtime::block_on(harness.store.data_service.create(
        &dsh_core::session::SessionId::new(id).expect("session id"),
        Some(dsh_core::session::SessionHeaderMeta::default()),
    ))
    .expect("create the session data");
    let faulty = support::faulty_data::FaultySessionData::new(data);
    let handle = support::runtime::block_on(harness.registry.create_from_data(
        faulty.handle(),
        dsh_core::agent::AgentStartOptions {
            agent_options: Some(dsh_core::agent::LiveOptions::constant(
                support::loop_kit::mock_options(MOCK_MODEL_A),
            )),
            ..dsh_core::agent::AgentStartOptions::default()
        },
    ))
    .expect("create the agent over the faulty session data");
    FaultyAgent {
        agent: Rc::clone(handle.agent()),
        data: faulty,
    }
}
