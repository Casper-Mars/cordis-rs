//! P1-06 的 AC 契约用例（方案 v1.3 §2 的 AC 覆盖表 / §9.2 / §9.5；**T3 只落 AC1 / AC2 / AC5 三条**，
//! AC3 / AC4 归 T4 / T5）。
//!
//! | 用例 | AC | 判据 |
//! |---|---|---|
//! | [`p1_06_ac1_turn_step_inbox`] | AC1（turn / step / inbox 生命周期） | 两条排队消息 ⇒ 两个 turn、各一个 step；inbox 投影冷读为空；`turn/end{completed}` 两条 |
//! | [`p1_06_ac2_pre_step`] | AC2（pre-step 语义：钩子位与顺序） | 监听者自记 `(session.seq(), 最后一条事件名)`：`agent/pre-step` 在 `step/start` **之前**、`claim` **之后**；`next()` 的回值里带着 runtime-context 那条快照 |
//! | [`p1_06_ac5_mock_llm_full_turn`] | AC5（mock LLM + 假工具跑通一次完整 turn） | 事件名序列恰为约定的那串；**零网络**（mock 适配器只吃脚本） |

mod support;

use std::cell::RefCell;
use std::rc::Rc;

use dsh_core::agent_loop::{runtime_context, InboxState};
use serde_json::Value as JsonValue;
use support::loop_kit::{chunk, loop_harness, reason_kind};
use support::runtime::user_message;
use support::tools::{scripted_tool, ScriptedBody};

/// AC1：turn / step / inbox 生命周期 —— 两条排队消息跑出两个 turn（各一个 step），
/// inbox 的队列与认领在收敛后都空，两个 `turn/end` 都是 `completed`。
#[test]
fn p1_06_ac1_turn_step_inbox() {
    let harness = loop_harness();
    let agent = harness.create_agent("ac1-agent");
    harness.mock.script_text("first answer");
    harness.mock.script_text("second answer");
    agent.followup(user_message("ac1-u1", "hello"));
    agent.followup(user_message("ac1-u2", "again"));
    // 排队：两条都在 next-turn 里（还没开 turn）。
    assert_eq!(
        agent.inbox().next_turn().len(),
        2,
        "two followups wait in next-turn"
    );
    harness.drive(&agent);
    // 两个 turn，各一个 step。
    let starts = harness.data_of(&agent, "turn/start");
    assert_eq!(
        starts
            .iter()
            .map(|data| data.get("turn").and_then(JsonValue::as_u64).unwrap_or(0))
            .collect::<Vec<_>>(),
        vec![1u64, 2u64],
        "two turns: turn 1 then turn 2"
    );
    let steps = harness.data_of(&agent, "step/start");
    assert_eq!(steps.len(), 2, "one step per turn");
    assert_eq!(
        steps
            .iter()
            .map(|data| (
                data.get("turn").and_then(JsonValue::as_u64).unwrap_or(0),
                data.get("step").and_then(JsonValue::as_u64).unwrap_or(0),
            ))
            .collect::<Vec<_>>(),
        vec![(1u64, 1u64), (2u64, 1u64)],
        "step 1 of turn 1, then step 1 of turn 2"
    );
    assert_eq!(
        harness.data_of(&agent, "step/end").len(),
        2,
        "every step/start has its step/end (I5)"
    );
    let reasons = harness.turn_end_reasons(&agent);
    assert_eq!(reasons.len(), 2, "one turn/end per turn (I4)");
    for reason in &reasons {
        assert_eq!(reason_kind(reason), "completed", "got {reason}");
    }
    // inbox 投影（冷读，经注册表读键 `inbox` v3）：收敛后两个队列与两个 claim 都空。
    let projections = support::loop_kit::projections(&harness.root);
    let session = agent.session();
    let view = session.readonly_view();
    let state = projections
        .read::<InboxState>(&*view, dsh_core::agent_loop::INBOX_PROJECTION_KEY)
        .expect("read the inbox projection")
        .expect("the inbox projection is registered by the agent-loop plugin");
    assert!(
        state.value.queues.next_turn.is_empty() && state.value.queues.next_step.is_empty(),
        "both queues are drained after the turns"
    );
    assert!(
        state.value.claim.pending.is_empty() && state.value.claim.interrupted.is_empty(),
        "no claim is left pending (step/start cleared it)"
    );
    // 两条 user/message 与两条 assistant/message 都落了盘。
    assert_eq!(harness.data_of(&agent, "user/message").len(), 2);
    assert_eq!(harness.data_of(&agent, "assistant/message").len(), 2);
}

/// AC2：pre-step 语义（钩子位与顺序）—— 监听者自己记 `(session.seq(), 最后一条事件名)`：
/// `agent/pre-step` 发生在 `step/start` **之前**、`claim` **之后**；`next()` 的回值里带着
/// runtime-context 那条快照。
#[test]
fn p1_06_ac2_pre_step() {
    let harness = loop_harness();
    // 注册一条 runtime context ⇒ 链尾的 `project(sections)` 会产出一条快照（AC2 要断言它在 `next()` 的回值里）。
    let _context = harness.add_context("ac2-context", "ac2 runtime context");
    let agent = harness.create_agent("ac2-agent");
    harness.mock.script_text("ok");
    // 监听者自记：进回调那一刻的 (session.seq(), 最后一条事件名) + 认领到的消息 + 队列状态。
    type Seen = (u64, String, usize, bool);
    let seen: Rc<RefCell<Vec<Seen>>> = Rc::new(RefCell::new(Vec::new()));
    let snapshot_seen: Rc<RefCell<bool>> = Rc::new(RefCell::new(false));
    {
        let seen = Rc::clone(&seen);
        let snapshot_seen = Rc::clone(&snapshot_seen);
        harness
            .registry
            .events()
            .on_pre_step(&harness.root, move |payload, next| {
                let session = payload.agent.session();
                let last = session
                    .own_events()
                    .last()
                    .map(|event| event.type_name().to_string())
                    .unwrap_or_else(|| "<none>".to_string());
                let claimed = payload.messages.len();
                let queue_empty = payload.agent.inbox().next_turn().is_empty();
                seen.borrow_mut()
                    .push((session.seq().get(), last, claimed, queue_empty));
                let snapshot_seen = Rc::clone(&snapshot_seen);
                Box::pin(async move {
                    let decision = next.call().await;
                    if decision.messages().iter().any(runtime_context::is_snapshot) {
                        *snapshot_seen.borrow_mut() = true;
                    }
                    decision
                })
            })
            .expect("register the pre-step listener");
    }
    agent.followup(user_message("ac2-u1", "hello"));
    harness.drive(&agent);
    let seen = seen.borrow().clone();
    assert_eq!(seen.len(), 1, "one pre-step for the single step");
    let (seq, last, claimed, queue_empty) = &seen[0];
    assert_eq!(*claimed, 1, "the claim handed one message to pre-step");
    assert!(*queue_empty, "the claim already removed it from next-turn");
    assert_ne!(last, "step/start", "pre-step must not run after step/start");
    let step_start_seq = harness
        .first_seq_of(&agent, "step/start")
        .expect("a step/start exists")
        .get();
    assert!(
        *seq <= step_start_seq,
        "pre-step saw a log of {seq} events, and step/start took seq {step_start_seq} (pre-step runs first)"
    );
    assert_eq!(
        *last, "agent/inbox/spliced",
        "the last logged event before pre-step is the claim's splice (pre-step runs after the claim)"
    );
    assert!(
        *snapshot_seen.borrow(),
        "next() returned the runtime-context snapshot message"
    );
}

/// AC5：mock LLM（第一次带一个 tool-call、第二次纯文本）+ 假工具跑完一个完整 turn，事件名序列
/// 恰为约定那串，**零网络**。
#[test]
fn p1_06_ac5_mock_llm_full_turn() {
    let harness = loop_harness();
    harness.register_tool(scripted_tool("fake_echo", ScriptedBody::new(|_run| {})));
    let agent = harness.create_agent("ac5-agent");
    harness
        .mock
        .script_tool_call("ac5-call-1", "fake_echo", "{}");
    harness.mock.script_text("all done");
    agent.followup(user_message("ac5-u1", "please run the tool"));
    harness.drive(&agent);
    // 队列记账（`agent/inbox/spliced`）不属于 turn 的语义序，其余事件逐项比（§9.5 的判据写法）。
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
            "assistant/message",
            "tool/call",
            "tool/result",
            "step/end",
            "step/start",
            "assistant/message",
            "step/end",
            "turn/end",
        ],
        "the full-turn event name sequence (AC5; 首轮没有基线请求头 ⇒ 不写 developer/message)"
    );
    // 完整日志里除了 `agent/inbox/spliced`（followup 的插入 + 两次 claim 的删除）没有别的事件。
    let full = harness.event_names(&agent);
    assert_eq!(
        full.iter()
            .filter(|name| name.as_str() == "agent/inbox/spliced")
            .count(),
        2,
        "two inbox splices: the followup insert plus the first step's claim"
    );
    assert_eq!(full.len(), names.len() + 2, "no other event sneaked in");
    // 零网络：适配器只吃脚本，收到两次调用；第二次请求里看得到工具结果。
    assert_eq!(harness.mock.call_count(), 2, "two model calls");
    let requests = harness.mock.requests();
    let second = &requests[1];
    assert!(
        second
            .messages
            .iter()
            .any(|message| matches!(message, dsh_core::llm::RequestMessage::Message(m) if m.role == dsh_core::values::MessageRole::Tool)),
        "the second request carries the tool result message"
    );
    assert_eq!(
        reason_kind(&harness.turn_end_reasons(&agent)[0]),
        "completed",
        "the turn ends completed"
    );
    // 模型看到的工具声明就是这一步捕获的那一份。
    assert!(
        requests[0]
            .tools
            .as_ref()
            .is_some_and(|tools| tools.iter().any(|tool| tool.name == "fake_echo")),
        "the first request declares the fake tool"
    );
    // 第二次响应是纯文本 ⇒ 只有一个 tool/call 与一个 tool/result。
    assert_eq!(harness.data_of(&agent, "tool/call").len(), 1);
    assert_eq!(harness.data_of(&agent, "tool/result").len(), 1);
    let assistants = harness.data_of(&agent, "assistant/message");
    assert_eq!(assistants.len(), 2, "two assistant/message events");
    let second_text = chunk::message_text(
        &support::loop_kit::derived(&agent.session())
            .last()
            .cloned()
            .expect("a derived message"),
    );
    assert!(
        second_text.contains("all done"),
        "the derived history ends with the final assistant text, got: {second_text}"
    );
}
