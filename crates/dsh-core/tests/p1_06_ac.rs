//! P1-06 的 AC 契约用例（方案 v1.6 §2 的 AC 覆盖表 / §9.2 / §9.5；T3 落 AC1 / AC2 / AC5，
//! T4 落 AC3，**T5 落 AC4**）。
//!
//! | 用例 | AC | 判据 |
//! |---|---|---|
//! | [`p1_06_ac1_turn_step_inbox`] | AC1（turn / step / inbox 生命周期） | 两条排队消息 ⇒ 两个 turn、各一个 step；inbox 投影冷读为空；`turn/end{completed}` 两条 |
//! | [`p1_06_ac2_pre_step`] | AC2（pre-step 语义：钩子位与顺序） | 监听者自记 `(session.seq(), 最后一条事件名)`：`agent/pre-step` 在 `step/start` **之前**、`claim` **之后**；`next()` 的回值里带着 runtime-context 那条快照 |
//! | [`p1_06_ac3_retry_cancel_failure`] | AC3（重试 / 取消 / 失败补 tool result 三面） | retry：两轮请求、不重装配、`llm/retry` → `llm/retry-started`；cancel：`cancel({user})` ⇒ 两条取消 splice + `turn/end{aborted, cause.kind=user}`，`keep_inbox` 保留队列（无 splice）；failure：每个未应答调用恰一条 `TOOL_OUTCOME_UNKNOWN` / `TOOL_NOT_STARTED`，`step/end` 照写、`turn/end{error}` 保留原失败 |
//! | [`p1_06_ac4_inbox_multi_turn`] | AC4（inbox：排队 / 打断 / 多轮） | 一个 turn 期间 `steer` 的消息落在 `next-step`、由下一步认领（同 turn 的第二个 step）；turn 结束后的 `next-turn` 第二条消息开第二个 turn；队列 / 认领按 T2 的投影读（`next_turn` / `next_step` / `claim.pending`） |
//! | [`p1_06_ac5_mock_llm_full_turn`] | AC5（mock LLM + 假工具跑通一次完整 turn） | 事件名序列恰为约定的那串；**零网络**（mock 适配器只吃脚本） |

mod support;

use std::cell::RefCell;
use std::rc::Rc;

use dsh_core::agent::events::AgentStreamPayload;
use dsh_core::agent::{
    agents_same, Agent, AgentCancelCause, AgentStartOptions, InboxTarget, LiveOptions,
};
use dsh_core::agent_loop::{runtime_context, InboxState, RetryWait};
use dsh_core::llm::LlmFailureCode;
use dsh_core::session::SessionId;
use dsh_core::session_store::on_session_created;
use serde_json::Value as JsonValue;
use support::loop_kit::{
    chunk, loop_harness, loop_harness_with_spawner, reason_kind, MOCK_MODEL_A,
};
use support::manual_retry_wait::ManualRetryWait;
use support::runtime::{block_on, user_message};
use support::tools::{scripted_tool, ScriptedBody};

/// AC1：turn / step / inbox 生命周期 —— 两条排队消息跑出两个 turn（各一个 step），
/// inbox 的队列与认领在收敛后都空，两个 `turn/end` 都是 `completed`。
#[test]
fn p1_06_ac1_turn_step_inbox() {
    let harness = loop_harness();
    // ---- E-7 的**生产序**两段（账本的契约面用例照旧在 `p106_registry.rs`；这里判真工厂 / 真 turn）----
    // B5：真 turn 的起止恰两条 `agent/status`；B7：真工厂的创建序。监听者自己记 `(seq, 事件名)`。
    let statuses: Rc<RefCell<Vec<(u64, String)>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let statuses = Rc::clone(&statuses);
        harness
            .registry
            .events()
            .on_status(&harness.root, move |event| {
                statuses.borrow_mut().push((
                    event.agent.session().seq().get(),
                    event.status.as_str().to_string(),
                ));
            })
            .expect("register the agent/status listener");
    }
    let trace: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let session_listener = {
        let trace = Rc::clone(&trace);
        on_session_created(&harness.root, move |session| {
            trace
                .borrow_mut()
                .push(format!("session/created:{}", session.id()));
            Ok(())
        })
        .expect("register the session/created listener")
    };
    let created_live: Rc<RefCell<Vec<(String, bool)>>> = Rc::new(RefCell::new(Vec::new()));
    let created_listener = {
        let trace = Rc::clone(&trace);
        let probe = Rc::clone(&created_live);
        let registry = Rc::clone(&harness.registry);
        harness
            .registry
            .events()
            .on_created(&harness.root, move |event| {
                let id = event.agent.id().as_str().to_string();
                trace.borrow_mut().push(format!("agent/created:{id}"));
                probe
                    .borrow_mut()
                    .push((id, registry.get(&event.agent.id()).is_some()));
                Box::pin(async move { Ok(()) })
            })
            .expect("register the agent/created listener")
    };
    let agent = harness.create_agent("ac1-agent");
    // B7 生产序：真工厂先说 `session/created`、再说 `agent/created`，且 agent/created 那一刻条目已在册；
    // 创建本身不发 `agent/status`。
    assert_eq!(
        trace.borrow().clone(),
        vec![
            "session/created:ac1-agent".to_string(),
            "agent/created:ac1-agent".to_string(),
        ],
        "the real factory announces session/created before agent/created"
    );
    assert_eq!(
        created_live.borrow().clone(),
        vec![("ac1-agent".to_string(), true)],
        "agent/created sees a live registry entry"
    );
    assert!(
        statuses.borrow().is_empty(),
        "creating an agent emits no agent/status, got {:?}",
        statuses.borrow()
    );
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
    // B5 生产序：`agent/status` **只在空闲 ⇄ running 的变换上发**（上游 `setPhase`）—— 这两条消息在
    // 活动起来之前就排好队，所以**一次活动**就把两个 turn 都走完：恰好一对 `running` / `idle`，不多发。
    // （单独一个 turn 的「起止恰两条」在本用例末尾另判。）
    let recorded = statuses.borrow().clone();
    assert_eq!(
        recorded
            .iter()
            .map(|(_, status)| status.as_str())
            .collect::<Vec<_>>(),
        vec!["running", "idle"],
        "one activity publishes exactly one running/idle pair, got {recorded:?}"
    );
    let seqs_of = |name: &str| -> Vec<u64> {
        harness
            .events(&agent)
            .iter()
            .filter(|event| event.type_name() == name)
            .map(|event| event.seq.get())
            .collect()
    };
    let turn_starts = seqs_of("turn/start");
    let turn_ends = seqs_of("turn/end");
    assert!(
        recorded[0].0 <= turn_starts[0],
        "the running status is published before the first turn/start, got {recorded:?}"
    );
    assert!(
        recorded[1].0 > turn_ends[1],
        "the idle status is published after the last turn/end, got {recorded:?}"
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
    // B5：**单独一个 turn**（队列空时 followup ⇒ 一次活动只带一个 turn）起止**恰两条** `agent/status`。
    statuses.borrow_mut().clear();
    harness.mock.script_text("one more answer");
    harness.run_turn(&agent, user_message("ac1-u3", "one isolated turn"));
    assert_eq!(
        statuses
            .borrow()
            .iter()
            .map(|(_, status)| status.as_str())
            .collect::<Vec<_>>(),
        vec!["running", "idle"],
        "one turn driven on its own publishes exactly two agent/status events, got {:?}",
        statuses.borrow()
    );
    support::runtime::block_on(session_listener.dispose());
    support::runtime::block_on(created_listener.dispose());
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

/// AC3：重试 / 取消 / 失败补 tool result —— 三条面各一段（§6.9 / §6.10 / §6.11；T4）。
///
/// 四种取消 cause × `keep_inbox` 真假的十二条在 `p106_b12_cancel_semantics`（替身活动）；这里判**真 driver**
/// 的两条（`keep_inbox` 假 / 真），cause 用 `{user}`。
#[test]
fn p1_06_ac3_retry_cancel_failure() {
    // ---- 一：重试面 —— `agent/request-finish` 回 `Retry` ⇒ `assistant/attempt` + `llm/retry` +
    //      `llm/retry-started` + 重发，**不重装配**（pre-step 计数不增、不开第二个 step）----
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
        let agent = harness.create_agent("ac3-retry");
        harness
            .mock
            .script_failure(LlmFailureCode::RateLimit, "the provider is rate limited");
        harness.mock.script_text("answered after one retry");
        harness.run_turn(&agent, user_message("ac3-u1", "hello"));
        assert_eq!(
            harness.mock.call_count(),
            2,
            "the retry resends the request (two model calls)"
        );
        assert_eq!(
            *pre_steps.borrow(),
            1,
            "the retry does not re-run agent/pre-step (不重装配)"
        );
        assert_eq!(
            harness.data_of(&agent, "step/start").len(),
            1,
            "still one step"
        );
        assert_eq!(harness.data_of(&agent, "assistant/attempt").len(), 1);
        assert_eq!(harness.data_of(&agent, "assistant/message").len(), 1);
        assert_eq!(harness.data_of(&agent, "llm/retry").len(), 1);
        assert_eq!(harness.data_of(&agent, "llm/retry-started").len(), 1);
        assert_eq!(
            wait.waits(),
            vec![500],
            "the scheduled delay went through the injected RetryWait port"
        );
        // `llm/retry` 夹在 `assistant/attempt` 与 `assistant/message` 之间（§6.9 的第 2.5 步）。
        let names = harness.event_names_without(&agent, &["agent/inbox/spliced"]);
        let position = |name: &str| {
            names
                .iter()
                .position(|entry| entry == name)
                .unwrap_or_else(|| panic!("{name} is missing from {names:?}"))
        };
        assert!(
            position("assistant/attempt") < position("llm/retry")
                && position("llm/retry") < position("llm/retry-started")
                && position("llm/retry-started") < position("assistant/message"),
            "assistant/attempt → llm/retry → llm/retry-started → the resent attempt, got {names:?}"
        );
        assert_eq!(
            reason_kind(&harness.turn_end_reasons(&agent)[0]),
            "completed",
            "the retried turn completes"
        );
    }
    // ---- 二之一：取消面 `keep_inbox = false` —— 清两个队列（两条取消 splice）+ 取消令牌 ⇒
    //      `turn/end{aborted, cause.kind=user}`；被取消的等待**不写** `llm/retry-started` ----
    {
        let harness = loop_harness_with_spawner();
        let wait = ManualRetryWait::new();
        wait.hold(true);
        let port: Rc<dyn RetryWait> = Rc::clone(&wait) as Rc<dyn RetryWait>;
        harness.loop_service.set_retry_wait(port);
        let spawner = Rc::clone(
            harness
                .spawner
                .as_ref()
                .expect("loop_harness_with_spawner provides a manual spawner"),
        );
        let agent = harness.create_agent("ac3-cancel");
        harness
            .mock
            .script_failure(LlmFailureCode::RateLimit, "the provider is rate limited");
        agent.followup(user_message("ac3-c-u1", "hello"));
        assert!(
            !spawner.poll_front(),
            "the driver suspends on the retry wait"
        );
        assert!(wait.hanging(), "the retry wait is hanging");
        assert_eq!(wait.waits().len(), 1, "one retry was scheduled");
        // 挂起期间往两个队列各排一条（`cancel(keep_inbox=false)` 要把它们清掉）。
        agent.inject(user_message("ac3-c-q1", "next step"));
        agent.send(
            user_message("ac3-c-q2", "next turn"),
            InboxTarget::NextTurn,
            false,
        );
        let before = harness.events(&agent).len();
        agent.cancel(AgentCancelCause::User, false);
        agent.cancel(AgentCancelCause::User, false); // 幂等：第二次不再落 splice
        let splices: Vec<JsonValue> = harness
            .events(&agent)
            .into_iter()
            .skip(before)
            .filter(|event| event.type_name() == "agent/inbox/spliced")
            .map(|event| event.data_json())
            .collect();
        assert_eq!(
            splices.len(),
            2,
            "cancel(keep_inbox=false) clears both queues ⇒ exactly two cancel splices, got {splices:?}"
        );
        assert_eq!(splices[0]["target"], serde_json::json!("next-step"));
        assert_eq!(splices[1]["target"], serde_json::json!("next-turn"));
        for splice in &splices {
            assert_eq!(
                splice["outcome"],
                serde_json::json!("canceled"),
                "a cleared queue leaves a canceled splice"
            );
        }
        assert!(spawner.drain(), "the cancelled activity settles");
        block_on(agent.when_idle());
        assert!(
            agent.inbox().next_step().is_empty() && agent.inbox().next_turn().is_empty(),
            "both queues are cleared"
        );
        let reasons = harness.turn_end_reasons(&agent);
        assert_eq!(reasons.len(), 1, "one turn, one turn/end (I4)");
        assert_eq!(reason_kind(&reasons[0]), "aborted", "turn/end.reason.kind");
        assert_eq!(
            reasons[0]
                .get("reason")
                .and_then(|cause| cause.get("kind"))
                .and_then(JsonValue::as_str),
            Some("user"),
            "turn/end.reason.reason.kind = user"
        );
        assert_eq!(
            reasons[0]
                .get("reason")
                .and_then(|cause| cause.as_object())
                .map(|cause| cause.len()),
            Some(1),
            "only the AgentCancelCause fields are copied (no runtime objects)"
        );
        assert_eq!(
            harness.data_of(&agent, "llm/retry").len(),
            1,
            "llm/retry was written before the wait"
        );
        assert!(
            harness.data_of(&agent, "llm/retry-started").is_empty(),
            "a cancelled wait writes no llm/retry-started"
        );
        assert_eq!(
            harness.data_of(&agent, "step/end").len(),
            1,
            "step/end is still written (I5)"
        );
        assert!(
            harness.data_of(&agent, "assistant/message").is_empty(),
            "no assistant/message for the discarded attempt"
        );
    }
    // ---- 二之二：取消面 `keep_inbox = true` —— 不清队列（无取消 splice）、活动照旧取消；
    //      保留的队列在收敛后仍由下一个活动接上（已取消活动不接新工作） ----
    {
        let harness = loop_harness_with_spawner();
        let wait = ManualRetryWait::new();
        wait.hold(true);
        let port: Rc<dyn RetryWait> = Rc::clone(&wait) as Rc<dyn RetryWait>;
        harness.loop_service.set_retry_wait(port);
        let spawner = Rc::clone(
            harness
                .spawner
                .as_ref()
                .expect("loop_harness_with_spawner provides a manual spawner"),
        );
        let agent = harness.create_agent("ac3-cancel-keep");
        harness
            .mock
            .script_failure(LlmFailureCode::RateLimit, "the provider is rate limited");
        agent.followup(user_message("ac3-k-u1", "hello"));
        assert!(
            !spawner.poll_front(),
            "the driver suspends on the retry wait"
        );
        agent.inject(user_message("ac3-k-q1", "kept"));
        let before = harness.events(&agent).len();
        agent.cancel(AgentCancelCause::User, true);
        let splices = harness
            .events(&agent)
            .into_iter()
            .skip(before)
            .filter(|event| event.type_name() == "agent/inbox/spliced")
            .count();
        assert_eq!(
            splices, 0,
            "cancel(keep_inbox=true) leaves the queues alone ⇒ no splice"
        );
        assert_eq!(
            agent
                .inbox()
                .next_step()
                .iter()
                .map(|message| message.id.as_str().to_string())
                .collect::<Vec<_>>(),
            vec!["ac3-k-q1".to_string()],
            "the kept message is still queued"
        );
        // 活动收敛（已取消的那一 turn 收 aborted），保留的队列没被已取消的活动吃掉。
        assert!(spawner.drain(), "the cancelled activity settles");
        block_on(agent.when_idle());
        assert_eq!(
            agent
                .inbox()
                .next_step()
                .iter()
                .map(|message| message.id.as_str().to_string())
                .collect::<Vec<_>>(),
            vec!["ac3-k-q1".to_string()],
            "the aborted activity does not touch the kept queue"
        );
        // 收敛之后再来一次唤醒：保留的那条由**下一个**活动接上。
        harness
            .mock
            .script_text("the kept message runs in the next turn");
        agent.wake();
        assert!(spawner.drain(), "the fresh activity settles");
        block_on(agent.when_idle());
        let reasons = harness.turn_end_reasons(&agent);
        let kinds: Vec<String> = reasons.iter().map(reason_kind).collect();
        assert_eq!(
            kinds,
            vec!["aborted".to_string(), "completed".to_string()],
            "the cancelled turn aborts, then the kept message runs a fresh turn, got {kinds:?}"
        );
        assert!(
            agent.inbox().next_step().is_empty(),
            "the kept message was consumed"
        );
        assert_eq!(
            reasons[0]
                .get("reason")
                .and_then(|cause| cause.get("kind"))
                .and_then(JsonValue::as_str),
            Some("user")
        );
        assert_eq!(
            harness.mock.call_count(),
            2,
            "the second request is the fresh turn"
        );
        assert!(
            harness.data_of(&agent, "llm/retry-started").is_empty(),
            "the cancelled wait never writes llm/retry-started"
        );
    }
    // ---- 三：失败面 —— step 抛错 ⇒ 每个未应答调用恰一条 `TOOL_OUTCOME_UNKNOWN`，
    //      `step/end` 照写、`turn/end{error}` 保留原失败 ----
    {
        let harness = loop_harness();
        harness.register_tool(scripted_tool("ac3_echo", ScriptedBody::new(|_run| {})));
        let data = block_on(harness.store.data_service.create(
            &SessionId::new("ac3-failure").expect("session id"),
            Some(dsh_core::session::SessionHeaderMeta::default()),
        ))
        .expect("create the session data");
        let faulty = support::faulty_data::FaultySessionData::new(data);
        let handle = block_on(harness.registry.create_from_data(
            faulty.handle(),
            AgentStartOptions {
                agent_options: Some(LiveOptions::constant(support::loop_kit::mock_options(
                    MOCK_MODEL_A,
                ))),
                ..AgentStartOptions::default()
            },
        ))
        .expect("create the agent over the faulty session data");
        let agent = Rc::clone(handle.agent());
        harness
            .mock
            .script_tool_call("ac3-call-1", "ac3_echo", "{}");
        // 批写 `tool/result` 时注入失败 ⇒ 这一步失败，`ac3-call-1` 成了未应答调用。
        faulty.fail_next_append_of("tool/result");
        harness.run_turn(&agent, user_message("ac3-u2", "run the tool"));
        assert_eq!(faulty.injected(), 1, "exactly one append was injected");
        let results = harness.data_of(&agent, "tool/result");
        assert_eq!(
            results.len(),
            1,
            "exactly one result for the single unanswered call, got {results:?}"
        );
        assert_eq!(
            results[0]["error"]["code"].as_str(),
            Some("TOOL_OUTCOME_UNKNOWN"),
            "the recovered result names the recovery code, got {}",
            results[0]
        );
        assert_eq!(results[0]["message"]["isError"], JsonValue::Bool(true));
        assert_eq!(
            results[0]["message"]["source"]["callId"].as_str(),
            Some("ac3-call-1")
        );
        let names = harness.event_names_without(&agent, &["agent/inbox/spliced"]);
        let tail: Vec<&String> = names.iter().rev().take(3).collect();
        assert_eq!(
            tail,
            vec![
                &"turn/end".to_string(),
                &"step/end".to_string(),
                &"tool/result".to_string(),
            ],
            "the recovered result lands before step/end, which lands before turn/end, got {names:?}"
        );
        let reasons = harness.turn_end_reasons(&agent);
        assert_eq!(reasons.len(), 1, "one turn, one turn/end (I4)");
        assert_eq!(reason_kind(&reasons[0]), "error");
        let message = reasons[0]
            .get("error")
            .and_then(|error| error.get("message"))
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        assert!(
            message.starts_with("tool batch failed:"),
            "turn/end keeps the original failure, got {message}"
        );
        assert!(
            harness.data_of(&agent, "assistant/message").len() == 1,
            "the assistant/message that advertised the call is in the log"
        );
    }
}

/// AC4：inbox —— 排队、打断、多轮（§6.4 / §7.3 / §7.6；T5）。
///
/// 一个 turn 期间 `steer` 进来的消息落在 `next-step`，由**下一步**认领（同一个 turn 的第二个 step）；
/// 同时排进 `next-turn` 的第二条消息等 turn 结束后**开第二个 turn**。队列 / 认领按 T2 的投影读
/// （`queues.next_turn` / `queues.next_step` / `claim.pending`），每次 `agent/pre-step` 那一刻快照一份。
#[test]
fn p1_06_ac4_inbox_multi_turn() {
    /// 一次 `agent/pre-step` 那一刻的 inbox 快照（投影冷读，不缓存）。
    #[derive(Debug)]
    struct Seen {
        next_turn: Vec<String>,
        next_step: Vec<String>,
        claim_pending: Vec<String>,
        claimed: Vec<String>,
    }
    let harness = loop_harness();
    let projections = support::loop_kit::projections(&harness.root);
    let agent = harness.create_agent("ac4-agent");
    let seen: Rc<RefCell<Vec<Seen>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let seen = Rc::clone(&seen);
        let projections = Rc::clone(&projections);
        harness
            .registry
            .events()
            .on_pre_step(&harness.root, move |payload, next| {
                let session = payload.agent.session();
                let view = session.readonly_view();
                let state = projections
                    .read::<InboxState>(&*view, dsh_core::agent_loop::INBOX_PROJECTION_KEY)
                    .expect("read the inbox projection")
                    .expect("the inbox projection is registered by the agent-loop plugin");
                let ids = |messages: &[dsh_core::values::UserMessage]| -> Vec<String> {
                    messages
                        .iter()
                        .map(|message| message.id.as_str().to_string())
                        .collect()
                };
                let first = seen.borrow().is_empty();
                let snapshot = Seen {
                    next_turn: ids(&state.value.queues.next_turn),
                    next_step: ids(&state.value.queues.next_step),
                    claim_pending: ids(&state.value.claim.pending),
                    claimed: payload
                        .messages
                        .iter()
                        .map(|message| message.id.as_str().to_string())
                        .collect(),
                };
                seen.borrow_mut().push(snapshot);
                if first {
                    // 这一步挂在 turn 1 / step 1 的 claim 之后、`step/start` 之前：此刻 `steer` 一条
                    // （→ next-step，由下一步认领）并往 next-turn 排一条（唤醒位关：不另起活动）。
                    payload.agent.steer(user_message("ac4-steer", "steer me"));
                    payload.agent.send(
                        user_message("ac4-second-turn", "second turn"),
                        InboxTarget::NextTurn,
                        false,
                    );
                }
                Box::pin(async move { next.call().await })
            })
            .expect("register the inbox-watching pre-step listener");
    }
    harness.mock.script_text("first answer");
    harness.mock.script_text("steered answer");
    harness.mock.script_text("second turn answer");
    // 排队：第一条 followup 进 next-turn；还没开 turn，两个队列就这点东西。
    agent.followup(user_message("ac4-first", "first"));
    assert_eq!(
        agent
            .inbox()
            .next_turn()
            .iter()
            .map(|message| message.id.as_str().to_string())
            .collect::<Vec<_>>(),
        vec!["ac4-first".to_string()],
        "the followup waits in next-turn before any turn starts"
    );
    assert!(
        agent.inbox().next_step().is_empty(),
        "nothing is queued for the next step before the turn starts"
    );
    harness.drive(&agent);
    // ---- 每次 pre-step 那一刻的队列 / 认领（T2 的投影口径）----
    let seen = seen.borrow();
    assert_eq!(
        seen.len(),
        3,
        "three steps: turn 1 step 1, the steered step 2, then turn 2 step 1"
    );
    // step 1（turn 1）：turn 边界从 next-turn 认领一条，claim.pending 装着它直到 step/start 清空。
    assert_eq!(seen[0].claimed, vec!["ac4-first".to_string()]);
    assert_eq!(
        seen[0].claim_pending,
        vec!["ac4-first".to_string()],
        "the claim holder carries the claimed message before step/start"
    );
    assert!(
        seen[0].next_turn.is_empty() && seen[0].next_step.is_empty(),
        "both queues were drained by the turn-boundary claim"
    );
    // step 2（同一 turn）：steer 进来的那条由**这一步**认领（next-step 已空、claim.pending 是它）；
    // next-turn 里那条安安静静等到 turn 结束。
    assert_eq!(
        seen[1].claimed,
        vec!["ac4-steer".to_string()],
        "the steered message is claimed by the next step"
    );
    assert_eq!(seen[1].claim_pending, vec!["ac4-steer".to_string()]);
    assert!(
        seen[1].next_step.is_empty(),
        "the steered message left next-step when this step claimed it"
    );
    assert_eq!(
        seen[1].next_turn,
        vec!["ac4-second-turn".to_string()],
        "the next-turn message keeps waiting during turn 1"
    );
    // step 3（turn 2 step 1）：turn 结束后 next-turn 里的第二条被认领，开第二个 turn。
    assert_eq!(
        seen[2].claimed,
        vec!["ac4-second-turn".to_string()],
        "the next-turn message opens the second turn"
    );
    assert_eq!(seen[2].claim_pending, vec!["ac4-second-turn".to_string()]);
    assert!(
        seen[2].next_turn.is_empty() && seen[2].next_step.is_empty(),
        "nothing is left in either queue when turn 2 claims"
    );
    drop(seen);
    // ---- 步 / 轮的结构：steer 加的是同一个 turn 的第二步；第二条消息开的是新 turn ----
    let steps = harness.data_of(&agent, "step/start");
    assert_eq!(
        steps
            .iter()
            .map(|data| (
                data.get("turn").and_then(JsonValue::as_u64).unwrap_or(0),
                data.get("step").and_then(JsonValue::as_u64).unwrap_or(0),
            ))
            .collect::<Vec<_>>(),
        vec![(1u64, 1u64), (1u64, 2u64), (2u64, 1u64)],
        "turn 1 has two steps (the steered message), turn 2 has one"
    );
    assert_eq!(harness.data_of(&agent, "turn/start").len(), 2, "two turns");
    assert_eq!(
        harness.data_of(&agent, "step/end").len(),
        3,
        "every step/start has its step/end (I5)"
    );
    let reasons = harness.turn_end_reasons(&agent);
    assert_eq!(reasons.len(), 2, "one turn/end per turn (I4)");
    for reason in &reasons {
        assert_eq!(reason_kind(reason), "completed", "got {reason}");
    }
    // ---- 两条用户消息落在各自的步 / 轮里 ----
    let events = harness.events(&agent);
    let seq_of_name = |name: &str| -> Vec<u64> {
        events
            .iter()
            .filter(|event| event.type_name() == name)
            .map(|event| event.seq.get())
            .collect()
    };
    let seq_of_user = |text: &str| -> u64 {
        events
            .iter()
            .filter_map(|event| support::loop_kit::user_text(event).map(|t| (t, event.seq.get())))
            .find(|(t, _)| t == text)
            .map(|(_, seq)| seq)
            .unwrap_or_else(|| panic!("missing the user/message \"{text}\""))
    };
    let step_starts = seq_of_name("step/start");
    let step_ends = seq_of_name("step/end");
    let turn_ends = seq_of_name("turn/end");
    let steer_seq = seq_of_user("steer me");
    assert!(
        step_starts[1] < steer_seq && steer_seq < step_ends[1],
        "the steered user/message belongs to the second step of turn 1 (got seq {steer_seq}, step 2 spans {}..{})",
        step_starts[1],
        step_ends[1]
    );
    let second_seq = seq_of_user("second turn");
    assert!(
        turn_ends[0] < second_seq && step_starts[2] < second_seq && second_seq < step_ends[2],
        "the second message is written in turn 2 (after turn 1's turn/end), got seq {second_seq}"
    );
    // ---- 收敛后两队列与两个 claim 都空（冷读投影）----
    let session = agent.session();
    let view = session.readonly_view();
    let state = projections
        .read::<InboxState>(&*view, dsh_core::agent_loop::INBOX_PROJECTION_KEY)
        .expect("read the inbox projection")
        .expect("the inbox projection is registered by the agent-loop plugin");
    assert!(
        state.value.queues.next_turn.is_empty() && state.value.queues.next_step.is_empty(),
        "both queues are drained after both turns"
    );
    assert!(
        state.value.claim.pending.is_empty() && state.value.claim.interrupted.is_empty(),
        "no claim is left pending (step/start cleared it)"
    );
    assert_eq!(
        harness.mock.call_count(),
        3,
        "three model calls: turn 1 step 1, the steered step, turn 2 step 1"
    );
}

/// AC5：mock LLM（第一次带一个 tool-call、第二次纯文本）+ 假工具跑完一个完整 turn，事件名序列
/// 恰为约定那串，**零网络**。
#[test]
fn p1_06_ac5_mock_llm_full_turn() {
    let harness = loop_harness();
    // E-7 生产序（B9）：活动归属 —— 事件链载荷里的 `agent` 与这次活动持有的句柄是**同一份**
    // （按身份比 `agents_same`）。监听者把载荷里的句柄记下来。
    let activity: Rc<RefCell<Vec<Agent>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let activity = Rc::clone(&activity);
        harness
            .registry
            .events()
            .on_status(&harness.root, move |event| {
                activity.borrow_mut().push(Rc::clone(&event.agent));
            })
            .expect("register the agent/status listener");
    }
    let stream_agents: Rc<RefCell<Vec<Agent>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let stream_agents = Rc::clone(&stream_agents);
        harness
            .registry
            .events()
            .on_assistant_stream(&harness.root, move |payload: &AgentStreamPayload| {
                stream_agents.borrow_mut().push(Rc::clone(&payload.agent));
            })
            .expect("register the assistant-stream listener");
    }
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
    // B9 生产序：真活动的归属 —— 载荷里的 `agent` 与活动持有的那份句柄是同一个（`agents_same`）。
    let recorded = activity.borrow().clone();
    assert_eq!(
        recorded.len(),
        2,
        "one running/idle pair for the single turn, got {}",
        recorded.len()
    );
    for seen in &recorded {
        assert!(
            agents_same(seen, &agent),
            "the agent/status payload carries the same handle the turn runs for"
        );
    }
    let streamed = stream_agents.borrow().clone();
    assert!(
        !streamed.is_empty(),
        "the turn streamed at least one attempt"
    );
    for seen in &streamed {
        assert!(
            agents_same(seen, &agent),
            "the assistant-stream payload carries the same handle the turn runs for"
        );
    }
}
