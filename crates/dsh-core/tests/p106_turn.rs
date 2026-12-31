//! P1-06 / T3 的 turn 面账本用例（方案 v1.3 §4.4 第 8/9/10 条 / §6.7 / §7.3 / §8 的 I5·I12；附录 A 的
//! P106-B25、B27、B28、B29、B31）。
//!
//! 五条账本用例名逐字是账本的用例列（T6 登记账本时按名比对）：
//! `p106_b25_turn_end_reasons` / `p106_b27_runtime_context` / `p106_b28_tool_batch_wiring` /
//! `p106_b29_assistant_stream_frames` / `p106_b31_turn_stopping`。

mod support;

use std::cell::RefCell;
use std::rc::Rc;

use dsh_core::agent::events::AgentStreamPayload;
use dsh_core::agent::{AgentCancelCause, AssistantStreamFrame, PreStepDecision, StreamEndOutcome};
use dsh_core::agent_loop::{runtime_context, InboxState, INBOX_PROJECTION_KEY};
use dsh_core::llm::{FinishReason, LlmFailure, LlmFailureCode, StreamChunk};
use dsh_core::system_prompt::render::ContextSnapshotSection;
use dsh_core::values::MessageSource;
use serde_json::Value as JsonValue;
use support::loop_kit::{chunk, loop_harness, reason_kind, user_texts, MOCK_MODEL_A};
use support::runtime::user_message;
use support::tools::{scripted_tool, ScriptedBody};

/// `user/message` 的文本（日志序）。
fn user_message_texts(
    harness: &support::loop_kit::LoopHarness,
    agent: &dsh_core::agent::Agent,
) -> Vec<String> {
    user_texts(&harness.events(agent))
}

/// runtime-context 快照的 `user/message`（日志序，按 `source.kind` 认）。
fn snapshot_texts(
    harness: &support::loop_kit::LoopHarness,
    agent: &dsh_core::agent::Agent,
) -> Vec<String> {
    harness
        .events(agent)
        .iter()
        .filter_map(|event| {
            let dsh_core::session::EventPayload::Core(dsh_core::session::CoreEvent::UserMessage(
                message,
            )) = &event.payload
            else {
                return None;
            };
            runtime_context::is_snapshot(message).then(|| chunk::message_text(message))
        })
        .collect()
}

/// 表面上 runtime-context 节点的个数（就地替换后应该只有一个）。
fn snapshot_nodes(agent: &dsh_core::agent::Agent) -> Vec<dsh_core::session::SessionSeq> {
    agent
        .session()
        .surface()
        .expect("surface")
        .nodes
        .into_iter()
        .filter(|seq| {
            agent
                .session()
                .event_at(*seq)
                .is_some_and(|event| runtime_context::sections_of_event(&event).is_some())
        })
        .collect()
}

/// P106-B25：`turn/end` 取值 —— completed / max-tokens（粘性）/ error / aborted / blocked 五种各一条。
#[test]
fn p106_b25_turn_end_reasons() {
    // ---- 一：completed ----
    {
        let harness = loop_harness();
        let agent = harness.create_agent("b25-completed");
        harness.mock.script_text("done");
        harness.run_turn(&agent, user_message("b25-u1", "hello"));
        let reasons = harness.turn_end_reasons(&agent);
        assert_eq!(reasons.len(), 1);
        assert_eq!(reason_kind(&reasons[0]), "completed");
    }
    // ---- 二：max-tokens（粘性：后续 completed 不降级）----
    {
        let harness = loop_harness();
        let agent = harness.create_agent("b25-max-tokens");
        // 第一步以 max-tokens 收尾；turn-stopping 的监听者 steer 进第二步（completed），
        // 但 turn/end 仍是 `max-tokens`（粘性，§4.4 第 8 条）。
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
                            agent.steer(user_message("b25-steer", "compute again"));
                        }
                        Ok(())
                    })
                })
                .expect("register the steering turn-stopping listener");
        }
        harness.mock.script(vec![
            StreamChunk::BlockStart {
                index: 0,
                block_type: dsh_core::llm::ContentBlockType::Text,
            },
            StreamChunk::TextDelta {
                index: 0,
                text: "truncated".to_string(),
            },
            StreamChunk::Finish {
                reason: FinishReason::MaxTokens { max_tokens: None },
                replay_state: None,
                request_id: None,
                trace_id: None,
            },
        ]);
        harness.mock.script_text("second step finishes normally");
        harness.run_turn(&agent, user_message("b25-u2", "go long"));
        let reasons = harness.turn_end_reasons(&agent);
        assert_eq!(reasons.len(), 1, "one turn, one turn/end");
        assert_eq!(
            reason_kind(&reasons[0]),
            "max-tokens",
            "a max-tokens finish ends the turn with max-tokens, sticky over the later completed step"
        );
        let steps = harness.data_of(&agent, "step/start");
        assert_eq!(
            steps.len(),
            2,
            "the steered turn ran a second step before closing"
        );
    }
    // ---- 三：error（带 LlmFailure 的码）----
    {
        let harness = loop_harness();
        let agent = harness.create_agent("b25-error");
        harness
            .mock
            .script_failure(LlmFailureCode::RateLimit, "the provider is rate limited");
        harness.run_turn(&agent, user_message("b25-u4", "fail me"));
        let reasons = harness.turn_end_reasons(&agent);
        assert_eq!(reasons.len(), 1);
        assert_eq!(reason_kind(&reasons[0]), "error");
        assert_eq!(
            reasons[0]
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(JsonValue::as_str),
            Some("RATE_LIMIT"),
            "the turn/end error carries the LlmFailure code, got {}",
            reasons[0]
        );
        assert_eq!(
            harness.data_of(&agent, "step/end").len(),
            1,
            "step/end is still written (I5)"
        );
    }
    // ---- 四：aborted（`cancel({user})` 在准入阶段落下）----
    {
        let harness = loop_harness();
        let agent = harness.create_agent("b25-aborted");
        harness.mock.script_text("never streamed");
        harness
            .registry
            .events()
            .on_pre_step(&harness.root, |payload, next| {
                let agent = payload.agent.clone();
                Box::pin(async move {
                    agent.cancel(AgentCancelCause::User, false);
                    next.call().await
                })
            })
            .expect("register the cancelling listener");
        harness.run_turn(&agent, user_message("b25-u5", "cancelled"));
        let reasons = harness.turn_end_reasons(&agent);
        assert_eq!(reasons.len(), 1);
        assert_eq!(reason_kind(&reasons[0]), "aborted");
        assert_eq!(
            reasons[0]
                .get("reason")
                .and_then(|cause| cause.get("kind"))
                .and_then(JsonValue::as_str),
            Some("user"),
            "an aborted turn/end carries the cancel cause, got {}",
            reasons[0]
        );
        assert_eq!(harness.mock.call_count(), 0, "no model call after cancel");
        assert_eq!(
            harness.data_of(&agent, "step/end").len(),
            1,
            "step/end is still written after the cancel (I5)"
        );
    }
    // ---- 四之二：取消落在 7、8 之间（`agent/request` 里取消）⇒ system 与 user 两边都不写，step/end 照写 ----
    {
        let harness = loop_harness();
        let agent = harness.create_agent("b25-aborted-mid-step");
        harness.mock.script_text("never streamed");
        harness
            .registry
            .events()
            .on_request(&harness.root, |payload, next| {
                let agent = payload.agent.clone();
                let seed = next.call();
                Box::pin(async move {
                    agent.cancel(AgentCancelCause::User, false);
                    seed.await
                })
            })
            .expect("register the cancelling request listener");
        harness.run_turn(&agent, user_message("b25-u5b", "cancelled mid step"));
        let names = harness.event_names_without(&agent, &["agent/inbox/spliced"]);
        assert_eq!(
            names,
            vec!["turn/start", "step/start", "step/end", "turn/end"],
            "a cancel between agent/request and system_updates writes neither system nor user messages"
        );
        assert_eq!(harness.mock.call_count(), 0, "no model call");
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
    // ---- 五：blocked ----
    {
        let harness = loop_harness();
        let agent = harness.create_agent("b25-blocked");
        harness.mock.script_text("never streamed");
        harness
            .registry
            .events()
            .on_pre_step(&harness.root, |_payload, _next| {
                Box::pin(async { PreStepDecision::Reject })
            })
            .expect("register the rejecting listener");
        harness.run_turn(&agent, user_message("b25-u6", "blocked"));
        let reasons = harness.turn_end_reasons(&agent);
        assert_eq!(reasons.len(), 1);
        assert_eq!(reason_kind(&reasons[0]), "blocked");
    }
}

/// P106-B27：runtime-context 快照 —— 首快照 / 无变化不写 / 清空文案 / 闭合标签转义。
#[test]
fn p106_b27_runtime_context() {
    let harness = loop_harness();
    let value = Rc::new(RefCell::new("first context".to_string()));
    let _context = harness.add_dynamic_context("dyn-context", Rc::clone(&value));
    let agent = harness.create_agent("b27-agent");
    harness.mock.script_text("ok");
    harness.mock.script_text("ok");
    harness.mock.script_text("ok");
    harness.mock.script_text("ok");

    // ---- 一：首快照（文本前缀 + 一条）----
    harness.run_turn(&agent, user_message("b27-u1", "turn one"));
    let snapshots = snapshot_texts(&harness, &agent);
    assert_eq!(snapshots.len(), 1, "turn one writes exactly one snapshot");
    assert!(
        snapshots[0].starts_with("<runtime-context>"),
        "the snapshot is wrapped in its tag, got {}",
        snapshots[0]
    );
    assert!(
        snapshots[0].contains("first context"),
        "the snapshot carries the context text, got {}",
        snapshots[0]
    );

    // ---- 二：没有实际变化 ⇒ 不写（I12）----
    harness.run_turn(&agent, user_message("b27-u2", "turn two"));
    assert_eq!(
        snapshot_texts(&harness, &agent).len(),
        1,
        "an unchanged snapshot is not written again"
    );

    // ---- 三：变化了 ⇒ 就地替换（表面只有一个快照节点）----
    *value.borrow_mut() = "second context".to_string();
    harness.run_turn(&agent, user_message("b27-u3", "turn three"));
    let snapshots = snapshot_texts(&harness, &agent);
    assert_eq!(snapshots.len(), 2, "a changed snapshot is written");
    assert!(snapshots[1].contains("second context"));
    assert_eq!(
        snapshot_nodes(&agent).len(),
        1,
        "the previous snapshot node is replaced in place"
    );

    // ---- 四：清空文案 ----
    *value.borrow_mut() = String::new();
    harness.run_turn(&agent, user_message("b27-u4", "turn four"));
    let snapshots = snapshot_texts(&harness, &agent);
    assert_eq!(
        snapshots.len(),
        3,
        "the cleared notice is a change of its own"
    );
    assert!(
        snapshots[2].contains(runtime_context::RUNTIME_CONTEXT_CLEARED_TEXT),
        "an empty contribution writes the cleared notice, got {}",
        snapshots[2]
    );
    assert_eq!(
        snapshot_nodes(&agent).len(),
        1,
        "the cleared notice replaces the previous snapshot"
    );
    // 再一轮仍然空 ⇒ 不再写（清空文案本身也是「无变化」）。
    harness.run_turn(&agent, user_message("b27-u5", "turn five"));
    assert_eq!(
        snapshot_texts(&harness, &agent).len(),
        3,
        "repeating the cleared notice writes nothing"
    );

    // ---- 五：闭合标签转义（大小写 / 尾空白变体）----
    assert_eq!(
        runtime_context::escape_closing_tag("a</runtime-context>b"),
        "a&lt;/runtime-context>b"
    );
    assert_eq!(
        runtime_context::escape_closing_tag("a</Runtime-Context >b"),
        "a&lt;/runtime-context>b"
    );
    let escaped = runtime_context::snapshot_text(&[ContextSnapshotSection {
        name: "dyn-context".to_string(),
        text: "before </runtime-context> after".to_string(),
    }]);
    assert!(
        escaped.contains("&lt;/runtime-context>"),
        "the closing tag inside a contribution is escaped, got {escaped}"
    );
    assert_eq!(
        escaped.matches("</runtime-context>").count(),
        1,
        "only the wrapper's own closing tag remains, got {escaped}"
    );
}

/// P106-B28：工具批接线 —— `additional_contexts` 进 next-step；`concluded` 结束 turn。
#[test]
fn p106_b28_tool_batch_wiring() {
    // ---- 一：additional_contexts 进 next-step（下一步认领并写进日志）----
    {
        let harness = loop_harness();
        harness.register_tool(scripted_tool(
            "defer_tool",
            ScriptedBody::new(|run| {
                run.defer_context(user_message("b28-deferred", "deferred note"));
            }),
        ));
        let agent = harness.create_agent("b28-defer");
        harness
            .mock
            .script_tool_call("b28-call-1", "defer_tool", "{}");
        harness.mock.script_text("done after the deferred context");
        harness.run_turn(&agent, user_message("b28-u1", "run it"));
        let texts = user_message_texts(&harness, &agent);
        assert!(
            texts.iter().any(|text| text == "deferred note"),
            "the deferred context is claimed by the next step and written, got {texts:?}"
        );
        assert_eq!(
            harness.data_of(&agent, "step/start").len(),
            2,
            "one step for the tool call, one for the continuation"
        );
        // 队列在收敛后是空的（next-step 被下一步认领掉）。
        let projections = support::loop_kit::projections(&harness.root);
        let session = agent.session();
        let view = session.readonly_view();
        let state = projections
            .read::<InboxState>(&*view, INBOX_PROJECTION_KEY)
            .expect("read inbox")
            .expect("registered");
        assert!(
            state.value.queues.next_step.is_empty(),
            "the deferred context left next-step"
        );
        assert_eq!(
            reason_kind(&harness.turn_end_reasons(&agent)[0]),
            "completed"
        );
        // 两次模型调用：第一次请求里没有 deferred 消息，第二次有。
        let requests = harness.mock.requests();
        assert_eq!(requests.len(), 2);
        let has_deferred = |request: &dsh_core::llm::GenerateRequest| {
            request.messages.iter().any(|message| match message {
                dsh_core::llm::RequestMessage::Message(message) => {
                    chunk::message_text(message) == "deferred note"
                }
                _ => false,
            })
        };
        assert!(
            !has_deferred(&requests[0]) && has_deferred(&requests[1]),
            "the deferred context only reaches the second request"
        );
    }
    // ---- 二：concluded 结束 turn（不再有下一步）----
    {
        let harness = loop_harness();
        harness.register_tool(scripted_tool(
            "conclude_tool",
            ScriptedBody::new(|run| run.conclude_turn()),
        ));
        let agent = harness.create_agent("b28-conclude");
        harness
            .mock
            .script_tool_call("b28-call-2", "conclude_tool", "{}");
        harness.run_turn(&agent, user_message("b28-u2", "finish it"));
        assert_eq!(
            harness.mock.call_count(),
            1,
            "a concluded batch ends the turn without another model call"
        );
        assert_eq!(
            harness.data_of(&agent, "step/start").len(),
            1,
            "no continuation step after concluded"
        );
        assert_eq!(
            reason_kind(&harness.turn_end_reasons(&agent)[0]),
            "completed"
        );
        assert_eq!(harness.data_of(&agent, "tool/result").len(), 1);
    }
}

/// P106-B29：assistant-stream 帧 —— start / chunk（索引稠密）/ end（committed 或 abandoned）。
#[test]
fn p106_b29_assistant_stream_frames() {
    let harness = loop_harness();
    let frames: Rc<RefCell<Vec<AssistantStreamFrame>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let frames = Rc::clone(&frames);
        harness
            .registry
            .events()
            .on_assistant_stream(&harness.root, move |payload: &AgentStreamPayload| {
                frames.borrow_mut().push(payload.frame.clone());
            })
            .expect("register the stream listener");
    }
    let agent = harness.create_agent("b29-agent");
    // 一次尝试：4 个 chunk（block-start / text-delta / block-end / finish）。
    harness.mock.script(chunk::text_response("hello stream"));
    harness.run_turn(&agent, user_message("b29-u1", "stream it"));
    let captured = frames.borrow().clone();
    assert_eq!(
        captured.len(),
        6,
        "start + 4 chunks + end, got {captured:?}"
    );
    match &captured[0] {
        AssistantStreamFrame::Start {
            attempt_id,
            revision,
            turn,
            step,
        } => {
            assert_eq!(
                attempt_id, "b29-agent:1",
                "attempt ids have the <sessionId>:<n> shape"
            );
            assert_eq!(*revision, 1, "revision starts at 1");
            assert_eq!(*turn, 1);
            assert_eq!(*step, 1);
        }
        other => panic!("the first frame is Start, got {other:?}"),
    }
    let indices: Vec<u32> = captured[1..5]
        .iter()
        .map(|frame| match frame {
            AssistantStreamFrame::Chunk { index, .. } => *index,
            other => panic!("expected a Chunk frame, got {other:?}"),
        })
        .collect();
    assert_eq!(indices, vec![0, 1, 2, 3], "chunk indices are dense from 0");
    match &captured[5] {
        AssistantStreamFrame::End {
            attempt_id,
            revision,
            index,
            outcome,
        } => {
            assert_eq!(attempt_id, "b29-agent:1");
            assert_eq!(*revision, 1);
            assert_eq!(*index, 4, "end.index equals the number of chunk frames");
            match outcome {
                StreamEndOutcome::Committed { event_type, seq } => {
                    assert_eq!(event_type, "assistant/message");
                    assert_eq!(
                        *seq,
                        harness
                            .first_seq_of(&agent, "assistant/message")
                            .expect("an assistant/message exists"),
                        "the end frame points at the committed event"
                    );
                }
                other => panic!("a successful attempt commits, got {other:?}"),
            }
        }
        other => panic!("the last frame is End, got {other:?}"),
    }
    // 第二次尝试的 revision 继续单调（不是从头开始）。
    harness.mock.script(chunk::text_response("second"));
    harness.run_turn(&agent, user_message("b29-u2", "stream again"));
    let captured = frames.borrow().clone();
    match &captured[6] {
        AssistantStreamFrame::Start {
            attempt_id,
            revision,
            ..
        } => {
            assert_eq!(attempt_id, "b29-agent:2");
            assert_eq!(*revision, 2, "revision is monotonic across attempts");
        }
        other => panic!("expected the second attempt's Start frame, got {other:?}"),
    }

    // ---- abandoned：失败的那次尝试不提交 ----
    let failing = loop_harness();
    let failing_frames: Rc<RefCell<Vec<AssistantStreamFrame>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let frames = Rc::clone(&failing_frames);
        failing
            .registry
            .events()
            .on_assistant_stream(&failing.root, move |payload: &AgentStreamPayload| {
                frames.borrow_mut().push(payload.frame.clone());
            })
            .expect("register the stream listener");
    }
    let agent = failing.create_agent("b29-abandoned");
    failing.mock.script(vec![
        StreamChunk::BlockStart {
            index: 0,
            block_type: dsh_core::llm::ContentBlockType::Text,
        },
        StreamChunk::TextDelta {
            index: 0,
            text: "half".to_string(),
        },
        StreamChunk::Finish {
            reason: FinishReason::Error {
                failure: LlmFailure::new("stream broke", LlmFailureCode::StreamClosed),
            },
            replay_state: None,
            request_id: None,
            trace_id: None,
        },
    ]);
    failing.run_turn(&agent, user_message("b29-u3", "fail"));
    let captured = failing_frames.borrow().clone();
    let last = captured.last().expect("frames were emitted");
    match last {
        AssistantStreamFrame::End { index, outcome, .. } => {
            assert_eq!(*index, 3, "three chunk frames were emitted");
            assert_eq!(
                *outcome,
                StreamEndOutcome::Abandoned,
                "a failed attempt abandons"
            );
        }
        other => panic!("expected an End frame, got {other:?}"),
    }
    assert_eq!(
        reason_kind(&failing.turn_end_reasons(&agent)[0]),
        "error",
        "the turn ends with the stream failure"
    );
    let _ = (MOCK_MODEL_A, MessageSource::of_kind("user"));
}

/// P106-B31：`agent/turn-stopping` —— 没活才跑；监听者 steer 后重读。
#[test]
fn p106_b31_turn_stopping() {
    // ---- 一：没有活 ⇒ 跑一次 turn-stopping，然后关 turn ----
    {
        let harness = loop_harness();
        let calls = Rc::new(RefCell::new(0usize));
        {
            let calls = Rc::clone(&calls);
            harness
                .registry
                .events()
                .on_turn_stopping(&harness.root, move |_payload| {
                    *calls.borrow_mut() += 1;
                    Box::pin(async { Ok(()) })
                })
                .expect("register the counting listener");
        }
        let agent = harness.create_agent("b31-idle");
        harness.mock.script_text("done");
        harness.run_turn(&agent, user_message("b31-u1", "one step"));
        assert_eq!(
            *calls.borrow(),
            1,
            "turn-stopping runs once at the boundary"
        );
        assert_eq!(harness.data_of(&agent, "step/start").len(), 1);
        assert_eq!(
            reason_kind(&harness.turn_end_reasons(&agent)[0]),
            "completed"
        );
    }
    // ---- 二：监听者 steer ⇒ 重读 next-step，多一步、同一个 turn ----
    {
        let harness = loop_harness();
        let calls = Rc::new(RefCell::new(0usize));
        {
            let calls = Rc::clone(&calls);
            harness
                .registry
                .events()
                .on_turn_stopping(&harness.root, move |payload| {
                    let calls = Rc::clone(&calls);
                    let agent = payload.agent.clone();
                    Box::pin(async move {
                        let mut seen = calls.borrow_mut();
                        *seen += 1;
                        let first = *seen == 1;
                        drop(seen);
                        if first {
                            agent.steer(user_message("b31-steer", "one more thing"));
                        }
                        Ok(())
                    })
                })
                .expect("register the steering listener");
        }
        let agent = harness.create_agent("b31-steer");
        harness.mock.script_text("first");
        harness.mock.script_text("second");
        harness.run_turn(&agent, user_message("b31-u2", "start"));
        assert_eq!(
            *calls.borrow(),
            2,
            "turn-stopping runs at each settlement boundary: once before the steered step, once before closing"
        );
        let steps = harness.data_of(&agent, "step/start");
        assert_eq!(steps.len(), 2, "the steered message opens a second step");
        assert_eq!(
            steps
                .iter()
                .map(|data| (
                    data.get("turn").and_then(JsonValue::as_u64).unwrap_or(0),
                    data.get("step").and_then(JsonValue::as_u64).unwrap_or(0),
                ))
                .collect::<Vec<_>>(),
            vec![(1u64, 1u64), (1u64, 2u64)],
            "both steps belong to the same turn"
        );
        let texts = user_message_texts(&harness, &agent);
        assert!(
            texts.iter().any(|text| text == "one more thing"),
            "the steered message is claimed by the second step, got {texts:?}"
        );
        let reasons = harness.turn_end_reasons(&agent);
        assert_eq!(reasons.len(), 1, "one turn, one turn/end");
        assert_eq!(reason_kind(&reasons[0]), "completed");
    }
}
