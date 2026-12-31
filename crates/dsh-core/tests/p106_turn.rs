//! P1-06 / T3 的 turn 面账本用例（**上游口径** `e018ed8`；方案 v1.5 §4.4 第 8/9/10 条 / §6.7 / §6.11 /
//! §7.3；附录 A 的 P106-B25、B26、B27、B28、B29、B31）。
//!
//! 六条账本用例名逐字是账本的用例列（T6 登记账本时按名比对）：
//! `p106_b25_turn_end_reasons` / `p106_b26_tool_recovery`（T4 加）/ `p106_b27_runtime_context` /
//! `p106_b28_tool_batch_wiring` / `p106_b29_assistant_stream_frames` / `p106_b31_turn_stopping`。

mod support;

use std::cell::RefCell;
use std::rc::Rc;

use dsh_core::agent::events::AgentStreamPayload;
use dsh_core::agent::{
    AgentCancelCause, AgentOptions, AgentStartOptions, AssistantStreamFrame, CreateAgentOptions,
    LiveOptions, PreStepDecision, StreamEndOutcome,
};
use dsh_core::agent_loop::{runtime_context, InboxState, INBOX_PROJECTION_KEY};
use dsh_core::llm::{ContentBlockType, FinishReason, LlmFailureCode, StreamChunk};
use dsh_core::session::SessionId;
use dsh_core::system_prompt::render::ContextSnapshotSection;
use serde_json::Value as JsonValue;
use support::loop_kit::{chunk, loop_harness, reason_kind, user_texts, LoopHarness};
use support::runtime::{block_on, user_message};
use support::tools::{scripted_tool, ScriptedBody};
use support::TIME;

/// `user/message` 的文本（日志序）。
fn user_message_texts(harness: &LoopHarness, agent: &dsh_core::agent::Agent) -> Vec<String> {
    user_texts(&harness.events(agent))
}

/// runtime-context 快照的 `user/message`（日志序，按 `source.kind` 认）。
fn snapshot_texts(harness: &LoopHarness, agent: &dsh_core::agent::Agent) -> Vec<String> {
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

/// 表面上 runtime-context 节点的个数（上游**一律 append**，所以每写一份就多一个节点）。
fn snapshot_nodes(agent: &dsh_core::agent::Agent) -> Vec<dsh_core::session::SessionSeq> {
    agent
        .session()
        .surface()
        .expect("surface")
        .nodes
        .into_iter()
        .filter(|seq| {
            agent.session().event_at(*seq).is_some_and(|event| {
                runtime_context::sections_of_event(&event).is_ok_and(|sections| sections.is_some())
            })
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
    // ---- 三：error（带 LlmFailure 的码；失败先落 assistant/attempt，上游 agent.ts:490-495）----
    // 适配器自己在流里失败（`llm.stream` 把适配器的 Err 归一成终态 `Finish{Error}`，回 `Ok`）⇒
    // 这次尝试**已经拿到流**，落 `assistant/attempt` 再进 `agent/request-finish`。**分派前**失败（真正
    // 一帧不发的那条路：`NO_ADAPTER` / 闸门拒绝）由 `p106_t35_predispatch_failure_keeps_no_frames` 判。
    {
        let harness = loop_harness();
        let agent = harness.create_agent("b25-error");
        // T4 起内置重试监听者在册：可重试码会先被重试（见 `p106_b24_request_finish_retry`），
        // 这一条判的是「默认路 ⇒ 失败结束」⇒ 用不可重试码（`AUTH`）。
        harness
            .mock
            .script_failure(LlmFailureCode::Auth, "the provider refused the credentials");
        harness.run_turn(&agent, user_message("b25-u4", "fail me"));
        let reasons = harness.turn_end_reasons(&agent);
        assert_eq!(reasons.len(), 1);
        assert_eq!(reason_kind(&reasons[0]), "error");
        assert_eq!(
            reasons[0]
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(JsonValue::as_str),
            Some("AUTH"),
            "the turn/end error carries the LlmFailure code, got {}",
            reasons[0]
        );
        assert_eq!(
            harness.data_of(&agent, "step/end").len(),
            1,
            "step/end is still written (I5)"
        );
        assert_eq!(
            harness.data_of(&agent, "assistant/attempt").len(),
            1,
            "a failed attempt is settled as assistant/attempt before agent/request-finish"
        );
        assert!(harness.data_of(&agent, "assistant/message").is_empty());
    }
    // ---- 四：aborted（`cancel({user})` 落在准入阶段）----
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
        // 取消在 `step/start` 之前：这一步根本没开（上游 `throwIfAborted` 在 waterfall 之后）。
        assert!(
            harness.data_of(&agent, "step/start").is_empty(),
            "a cancel during pre-step never opens the step"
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

/// P106-B26：失败补 tool result（方案 v1.5 §6.11 / §7.4）—— 一调用补一条；补后 `step/end`；
/// `turn/end` 仍是原错。**不硬编码合成消息的 id**（判据按「每个未应答调用恰一条结果 + 码名 + 文案前缀」）。
#[test]
fn p106_b26_tool_recovery() {
    // ---- 一：step 抛错（批写 `tool/result` 失败）⇒ 两个未应答调用各补一条，码名分两种 ----
    {
        let harness = loop_harness();
        harness.register_tool(scripted_tool("echo_two", ScriptedBody::new(|_run| {})));
        let faulty = faulty_agent(&harness, "b26-recovery");
        // 一次响应广告两个工具调用（`c1` / `c2`）。
        harness.mock.script(two_tool_call_response());
        // 批写第一条 `tool/result` 时注入失败 ⇒ 批级 `Err` ⇒ 这一步失败（`c1` 记过 `tool/call`，`c2` 没记过）。
        faulty.data.fail_next_append_of("tool/result");
        harness.run_turn(&faulty.agent, user_message("b26-u1", "run both"));
        assert_eq!(faulty.data.injected(), 1, "exactly one append was injected");
        // 一条 `assistant/message` 广告两个调用；只有 `c1` 记过 `tool/call`。
        assert_eq!(harness.data_of(&faulty.agent, "assistant/message").len(), 1);
        let calls = harness.data_of(&faulty.agent, "tool/call");
        assert_eq!(
            calls.len(),
            1,
            "only the first call was recorded as started"
        );
        assert_eq!(
            calls[0].get("callId").and_then(JsonValue::as_str),
            Some("b26-c1")
        );
        // 每个未应答调用**恰一条**结果：`c1` = TOOL_OUTCOME_UNKNOWN（记过 tool/call），
        // `c2` = TOOL_NOT_STARTED（连 tool/call 都没记）。
        let results = harness.data_of(&faulty.agent, "tool/result");
        assert_eq!(
            results.len(),
            2,
            "one result per unanswered call, got {results:?}"
        );
        let recovered: Vec<(String, String)> = results
            .iter()
            .map(|data| {
                let call_id = data["message"]["source"]["callId"]
                    .as_str()
                    .unwrap_or("<none>")
                    .to_string();
                let code = data["error"]["code"].as_str().unwrap_or("<none>").to_string();
                let text = data["message"]["content"][0]["text"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                assert_eq!(
                    data["message"]["isError"],
                    JsonValue::Bool(true),
                    "a patched result is an error result"
                );
                if code == "TOOL_OUTCOME_UNKNOWN" {
                    assert!(
                        text.starts_with(
                            "The tool call was interrupted after it was recorded, but no result was durably recorded."
                        ),
                        "the interrupted-after-record text, got {text}"
                    );
                } else {
                    assert!(
                        text.starts_with(
                            "The tool call was interrupted before the Harness recorded it as started."
                        ),
                        "the interrupted-before-start text, got {text}"
                    );
                }
                (call_id, code)
            })
            .collect();
        assert_eq!(
            recovered,
            vec![
                ("b26-c1".to_string(), "TOOL_OUTCOME_UNKNOWN".to_string()),
                ("b26-c2".to_string(), "TOOL_NOT_STARTED".to_string()),
            ],
            "one result per unanswered call, in advertisement order"
        );
        // 补完再写 `step/end`；`turn/end` 仍是原错（批级失败），不被补结果替换。
        let names = harness.event_names_without(&faulty.agent, &["agent/inbox/spliced"]);
        let tail: Vec<&String> = names.iter().rev().take(4).collect();
        assert_eq!(
            tail,
            vec![
                &"turn/end".to_string(),
                &"step/end".to_string(),
                &"tool/result".to_string(),
                &"tool/result".to_string(),
            ],
            "the patched results land before step/end, which lands before turn/end, got {names:?}"
        );
        let reasons = harness.turn_end_reasons(&faulty.agent);
        assert_eq!(reasons.len(), 1, "one turn, one turn/end (I4)");
        assert_eq!(reason_kind(&reasons[0]), "error");
        let message = reasons[0]
            .get("error")
            .and_then(|error| error.get("message"))
            .and_then(JsonValue::as_str)
            .unwrap_or("");
        assert!(
            message.starts_with("tool batch failed:"),
            "the original failure stands (the patch does not replace it), got {message}"
        );
        // 补出来的结果引用它那条 `tool/call`（`sourceEventSeqs` 用结果自带的那一段）。
        let call_seq = harness
            .events(&faulty.agent)
            .iter()
            .find(|event| event.type_name() == "tool/call")
            .map(|event| event.seq.get())
            .expect("a tool/call");
        let sourced = harness
            .events(&faulty.agent)
            .iter()
            .filter(|event| event.type_name() == "tool/result")
            .filter(|event| {
                event.surface.as_ref().is_some_and(|meta| {
                    meta.source_event_seqs
                        .iter()
                        .any(|seq| seq.get() == call_seq)
                })
            })
            .count();
        assert_eq!(
            sourced, 1,
            "only the call that was recorded as started carries sourceEventSeqs"
        );
    }
    // ---- 二：取消压过的调用由 P1-05 的批补 `ABORTED_BEFORE_DISPATCH`，本单元**不重补** ----
    {
        let harness = loop_harness();
        harness.register_tool(scripted_tool("echo_one", ScriptedBody::new(|_run| {})));
        // 成功回合的 `agent/request-finish` 里取消（不是失败 ⇒ 内置重试监听者让给下游，链尾回 None）。
        harness
            .registry
            .events()
            .on_request_finish(&harness.root, |payload, next| {
                let agent = payload.agent.clone();
                let rest = next.call();
                Box::pin(async move {
                    agent.cancel(AgentCancelCause::User, false);
                    rest.await
                })
            })
            .expect("register the cancelling request-finish listener");
        let agent = harness.create_agent("b26-cancelled");
        harness.mock.script_tool_call("b26-c1", "echo_one", "{}");
        harness.run_turn(&agent, user_message("b26-u2", "cancelled before dispatch"));
        let results = harness.data_of(&agent, "tool/result");
        assert_eq!(
            results.len(),
            1,
            "the batch writes exactly one ABORTED_BEFORE_DISPATCH result and this unit adds none, got {results:?}"
        );
        assert_eq!(
            results[0]["error"]["code"].as_str(),
            Some("ABORTED_BEFORE_DISPATCH"),
            "the abort result comes from the tool batch, got {}",
            results[0]
        );
        assert_eq!(
            harness.data_of(&agent, "step/end").len(),
            1,
            "step/end is still written (I5)"
        );
        let reasons = harness.turn_end_reasons(&agent);
        assert_eq!(reason_kind(&reasons[0]), "aborted");
        assert_eq!(
            reasons[0]
                .get("reason")
                .and_then(|cause| cause.get("kind"))
                .and_then(JsonValue::as_str),
            Some("user"),
            "the cancel cause reaches turn/end"
        );
    }
    // ---- 三：批写失败 + 补结果也写不下 ⇒ **聚合错误**（§6.11 第 4 步：原失败仍是主因）----
    {
        let harness = loop_harness();
        harness.register_tool(scripted_tool("echo_one", ScriptedBody::new(|_run| {})));
        let faulty = faulty_agent(&harness, "b26-aggregate");
        harness.mock.script_tool_call("b26-c1", "echo_one", "{}");
        // 连续两次 `tool/result` 的 append 都注入失败：第一次是批写（制造未应答调用），第二次是补结果。
        faulty.data.fail_appends_of("tool/result", 2);
        harness.run_turn(&faulty.agent, user_message("b26-u3", "run it"));
        assert_eq!(
            faulty.data.injected(),
            2,
            "both the batch result and the patch were injected"
        );
        assert!(
            harness.data_of(&faulty.agent, "tool/result").is_empty(),
            "neither the batch result nor the patch made it into the log"
        );
        assert_eq!(
            harness.data_of(&faulty.agent, "tool/call").len(),
            1,
            "the call was recorded as started before the batch failed"
        );
        assert_eq!(
            harness.data_of(&faulty.agent, "step/end").len(),
            1,
            "step/end is still written (I5)"
        );
        let reasons = harness.turn_end_reasons(&faulty.agent);
        assert_eq!(reasons.len(), 1, "one turn, one turn/end (I4)");
        assert_eq!(reason_kind(&reasons[0]), "error");
        let error = &reasons[0]["error"];
        assert_eq!(
            error.get("code").and_then(JsonValue::as_str),
            Some("UNKNOWN"),
            "the aggregated failure keeps the original failure's code, got {error}"
        );
        let message = error
            .get("message")
            .and_then(JsonValue::as_str)
            .unwrap_or("<none>");
        assert!(
            message.starts_with("tool batch failed:"),
            "the original failure stands first in the aggregated message, got {message}"
        );
        assert!(
            message.contains("(also: cannot patch the unanswered tool results: "),
            "the patch failure is attached as the secondary cause, got {message}"
        );
        assert!(
            message.ends_with("injected append failure (a faulty session data for tests))"),
            "the aggregated message ends with the patch failure, got {message}"
        );
        let history = harness.root.logger_service().history(200);
        assert!(
            history.iter().any(|entry| {
                entry.level == cordis_core::LogLevel::Warn
                    && entry
                        .content
                        .contains("could not patch the unanswered tool results of a failed step")
            }),
            "the patch failure records a warn, got {:?}",
            history
                .iter()
                .map(|entry| (entry.level, entry.content.clone()))
                .collect::<Vec<_>>()
        );
    }
}

/// 一次响应里广告**两个**工具调用（`b26-c1` / `b26-c2`），`finish = tool-calls`。
fn two_tool_call_response() -> Vec<StreamChunk> {
    let mut chunks = Vec::new();
    for (index, call_id) in ["b26-c1", "b26-c2"].into_iter().enumerate() {
        let id = dsh_core::values::ToolCallId::new(call_id).expect("tool call id");
        let index = index as u32;
        chunks.push(StreamChunk::BlockStart {
            index,
            block_type: ContentBlockType::ToolCall,
        });
        chunks.push(StreamChunk::ToolCallDelta {
            index,
            id: id.clone(),
            name: Some("echo_two".to_string()),
            arguments_delta: "{}".to_string(),
        });
        chunks.push(StreamChunk::BlockEnd {
            index,
            block: dsh_core::values::ContentBlock::ToolCall(dsh_core::values::ToolCallBlock {
                id,
                name: "echo_two".to_string(),
                arguments: "{}".to_string(),
                extra: Default::default(),
            }),
        });
    }
    chunks.push(StreamChunk::Finish {
        reason: FinishReason::ToolCalls,
        replay_state: None,
        request_id: None,
        trace_id: None,
    });
    chunks
}

/// 一个跑在**可注入写失败的会话数据**上的 Agent（`create_from_data`；同 `p106_step.rs` 的夹具）。
struct FaultyAgent {
    agent: dsh_core::agent::Agent,
    data: Rc<support::faulty_data::FaultySessionData>,
}

fn faulty_agent(harness: &LoopHarness, id: &str) -> FaultyAgent {
    let data = block_on(harness.store.data_service.create(
        &SessionId::new(id).expect("session id"),
        Some(dsh_core::session::SessionHeaderMeta::default()),
    ))
    .expect("create the session data");
    let faulty = support::faulty_data::FaultySessionData::new(data);
    let handle = block_on(harness.registry.create_from_data(
        faulty.handle(),
        AgentStartOptions {
            agent_options: Some(LiveOptions::constant(support::loop_kit::mock_options(
                support::loop_kit::MOCK_MODEL_A,
            ))),
            ..AgentStartOptions::default()
        },
    ))
    .expect("create the agent over the faulty session data");
    FaultyAgent {
        agent: Rc::clone(handle.agent()),
        data: faulty,
    }
}

/// P106-B27：runtime-context 快照（**上游口径**）—— 首快照 / 无变化不写 / 清空文案 / 闭合标签转义。
#[test]
fn p106_b27_runtime_context() {
    let harness = loop_harness();
    let value = Rc::new(RefCell::new("first context".to_string()));
    let _context = harness.add_dynamic_context("dyn-context", Rc::clone(&value));
    let agent = harness.create_agent("b27-agent");
    for _ in 0..5 {
        harness.mock.script_text("ok");
    }

    // ---- 一：首快照（`<system-reminder>` + 首份 intro + 贡献 + 闭合标签；append 一条）----
    harness.run_turn(&agent, user_message("b27-u1", "turn one"));
    let snapshots = snapshot_texts(&harness, &agent);
    assert_eq!(snapshots.len(), 1, "turn one writes exactly one snapshot");
    assert!(
        snapshots[0].starts_with(&format!(
            "<system-reminder>\n{}\n\n",
            runtime_context::RUNTIME_CONTEXT_FIRST_INTRO
        )),
        "the first snapshot uses the first intro, got {}",
        snapshots[0]
    );
    assert!(snapshots[0].contains("first context"));
    assert!(
        snapshots[0].ends_with("</system-reminder>"),
        "the wrapper closes the snapshot, got {}",
        snapshots[0]
    );
    assert_eq!(snapshot_nodes(&agent).len(), 1);

    // ---- 二：没有实际变化 ⇒ 不写（I12）----
    harness.run_turn(&agent, user_message("b27-u2", "turn two"));
    assert_eq!(
        snapshot_texts(&harness, &agent).len(),
        1,
        "an unchanged snapshot is not written again"
    );

    // ---- 三：变了 ⇒ append 一份新的（上游口径，E-17：不就地替换），intro 换成 supersession 那段 ----
    *value.borrow_mut() = "second context".to_string();
    harness.run_turn(&agent, user_message("b27-u3", "turn three"));
    let snapshots = snapshot_texts(&harness, &agent);
    assert_eq!(snapshots.len(), 2, "a changed snapshot is written");
    assert!(
        snapshots[1].contains(runtime_context::RUNTIME_CONTEXT_NEXT_INTRO),
        "later snapshots say they replace earlier versions, got {}",
        snapshots[1]
    );
    assert!(snapshots[1].contains("second context"));
    assert_eq!(
        snapshot_nodes(&agent).len(),
        2,
        "snapshots are appended (upstream), never replaced in place"
    );

    // ---- 四：清空文案（上游 `CLEARED` 逐字）----
    *value.borrow_mut() = String::new();
    harness.run_turn(&agent, user_message("b27-u4", "turn four"));
    let snapshots = snapshot_texts(&harness, &agent);
    assert_eq!(
        snapshots.len(),
        3,
        "the cleared notice is a change of its own"
    );
    assert_eq!(
        snapshots[2],
        runtime_context::RUNTIME_CONTEXT_CLEARED_MESSAGE,
        "an empty contribution writes the upstream CLEARED message"
    );
    // 再一轮仍然空 ⇒ 不再写（清空文案本身也是「无变化」）。
    harness.run_turn(&agent, user_message("b27-u5", "turn five"));
    assert_eq!(
        snapshot_texts(&harness, &agent).len(),
        3,
        "repeating the cleared notice writes nothing"
    );

    // ---- 五：闭合标签转义（大小写 / 尾空白变体；上游把 `</` 换成 `<\/`）----
    assert_eq!(
        runtime_context::escape_closing_tag("a</system-reminder>b"),
        "a<\\/system-reminder>b"
    );
    assert_eq!(
        runtime_context::escape_closing_tag("a</System-Reminder >b"),
        "a<\\/System-Reminder >b"
    );
    let escaped = runtime_context::snapshot_text(
        &[ContextSnapshotSection {
            name: "dyn-context".to_string(),
            text: "before </system-reminder> after".to_string(),
        }],
        false,
    );
    assert!(
        escaped.contains("<\\/system-reminder>"),
        "the closing tag inside a contribution is escaped, got {escaped}"
    );
    assert_eq!(
        escaped.matches("</system-reminder>").count(),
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

/// P106-B29：assistant-stream 帧 —— start / chunk（索引稠密）/ end（committed 或 abandoned）；
/// `revision` **逐帧**分配（上游 `nextRevision`），整生命期严格递增；`time` 读注入的时钟。
#[test]
fn p106_b29_assistant_stream_frames() {
    let harness = loop_harness();
    harness.clock.set(TIME + 4_242);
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
            assert_eq!(*revision, 1, "the first frame takes revision 1");
            assert_eq!(*turn, 1);
            assert_eq!(*step, 1);
        }
        other => panic!("the first frame is Start, got {other:?}"),
    }
    let chunk_frames: Vec<(u32, u64, u64)> = captured[1..5]
        .iter()
        .map(|frame| match frame {
            AssistantStreamFrame::Chunk {
                index,
                time,
                revision,
                ..
            } => (*index, *time, *revision),
            other => panic!("expected a Chunk frame, got {other:?}"),
        })
        .collect();
    assert_eq!(
        chunk_frames
            .iter()
            .map(|(index, _, _)| *index)
            .collect::<Vec<_>>(),
        vec![0, 1, 2, 3],
        "chunk indices are dense from 0"
    );
    assert!(
        chunk_frames
            .iter()
            .all(|(_, time, _)| *time == TIME + 4_242),
        "chunk times come from the injected clock, got {chunk_frames:?}"
    );
    assert_eq!(
        chunk_frames
            .iter()
            .map(|(_, _, revision)| *revision)
            .collect::<Vec<_>>(),
        vec![2, 3, 4, 5],
        "every chunk frame allocates its own revision (upstream nextRevision)"
    );
    match &captured[5] {
        AssistantStreamFrame::End {
            attempt_id,
            revision,
            index,
            outcome,
        } => {
            assert_eq!(attempt_id, "b29-agent:1");
            assert_eq!(*revision, 6, "the end frame takes the next revision");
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
    // 第二次尝试：attempt id 递增，revision 接着上一帧继续（整生命期严格递增）。
    harness.mock.script(chunk::text_response("second"));
    harness.run_turn(&agent, user_message("b29-u2", "stream again"));
    let captured = frames.borrow().clone();
    assert_eq!(captured.len(), 12);
    match &captured[6] {
        AssistantStreamFrame::Start {
            attempt_id,
            revision,
            ..
        } => {
            assert_eq!(attempt_id, "b29-agent:2");
            assert_eq!(*revision, 7, "revision keeps climbing across attempts");
        }
        other => panic!("expected the second attempt's Start frame, got {other:?}"),
    }
    let revisions: Vec<u64> = captured
        .iter()
        .map(|frame| match frame {
            AssistantStreamFrame::Start { revision, .. }
            | AssistantStreamFrame::Chunk { revision, .. }
            | AssistantStreamFrame::End { revision, .. } => *revision,
        })
        .collect();
    assert!(
        revisions.windows(2).all(|pair| pair[0] < pair[1]),
        "revisions are strictly increasing over the whole lifetime, got {revisions:?}"
    );

    // ---- abandoned：这次尝试没能落盘（未闭合的 image 块 ⇒ `blocks()` 报 MALFORMED_RESPONSE）----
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
            block_type: dsh_core::llm::ContentBlockType::Image,
        },
        StreamChunk::Finish {
            reason: FinishReason::Stop,
            replay_state: None,
            request_id: None,
            trace_id: None,
        },
    ]);
    failing.run_turn(&agent, user_message("b29-u3", "fail"));
    let captured = failing_frames.borrow().clone();
    match captured.last().expect("frames were emitted") {
        AssistantStreamFrame::End { index, outcome, .. } => {
            assert_eq!(*index, 2, "two chunk frames were emitted");
            assert_eq!(
                *outcome,
                StreamEndOutcome::Abandoned,
                "an attempt whose message cannot be assembled abandons its end frame"
            );
        }
        other => panic!("expected an End frame, got {other:?}"),
    }
    let reasons = failing.turn_end_reasons(&agent);
    assert_eq!(reason_kind(&reasons[0]), "error");
    assert_eq!(
        reasons[0]
            .get("error")
            .and_then(|error| error.get("code"))
            .and_then(JsonValue::as_str),
        Some("MALFORMED_RESPONSE"),
        "the failure fact is the assembler's MALFORMED_RESPONSE, got {}",
        reasons[0]
    );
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

/// 债-3（**对齐上游** `agent.ts:481` `live.start()`）：**拿到 stream 才算这次尝试开始了** ——
/// 分派前失败（`prepared_call.stream` / `llm.stream` 回 `Err` 的那条路，**三类来源**：`llm.stream` 的
/// `NO_ADAPTER`、`llm.stream` 的请求前闸门拒绝、`prepared_call.stream` 的两处 `INVALID_PREPARED_CALL`
/// —— `llm/adapter.rs:163-174`）不落 `assistant/attempt`、一个 `assistant-stream` 帧都不发，失败直接进
/// `agent/request-finish` 的失败路；`turn/end{error}` 与 `step/end`（I5）照写。（下面判了 ① 与 ② 两条；
/// ③ 是 `PreparedCall` 复用 / 配置不等那次拒绝，本单元不构造。适配器**自己在流里**失败不算这一类：
/// `llm.stream` 把它归一成终态 `Finish{Error}` 并回 `Ok` —— 那次尝试已经拿到流，落 `assistant/attempt`，
/// 见 B25。）
#[test]
fn p106_t35_predispatch_failure_keeps_no_frames() {
    // ---- 一：`llm.stream` 的 `NO_ADAPTER`（provider 没注册）：`prepare_call` 允许没绑到适配器，分派时才炸 ----
    {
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
        let handle = block_on(harness.registry.create(CreateAgentOptions {
            id: Some(SessionId::new("t35-noadapter").expect("id")),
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
        harness.run_turn(&agent, user_message("t35-u1", "nobody routes this"));
        assert!(
            frames.borrow().is_empty(),
            "a pre-dispatch failure emits no Start / End frames, got {:?}",
            frames.borrow()
        );
        assert!(
            harness.data_of(&agent, "assistant/attempt").is_empty(),
            "a stream that never started writes no assistant/attempt"
        );
        let reasons = harness.turn_end_reasons(&agent);
        assert_eq!(reasons.len(), 1, "one turn, one turn/end");
        assert_eq!(reason_kind(&reasons[0]), "error");
        assert_eq!(
            reasons[0]
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(JsonValue::as_str),
            Some("NO_ADAPTER"),
            "the turn/end error carries the dispatch failure code, got {}",
            reasons[0]
        );
        assert_eq!(
            harness.data_of(&agent, "step/end").len(),
            1,
            "step/end is still written after a pre-dispatch failure (I5)"
        );
        assert!(harness.data_of(&agent, "assistant/message").is_empty());
    }
    // ---- 二：请求前闸门拒绝（`on_stream_preflight`；`llm.stream` 原样回 Err、一个 chunk 都不发）----
    {
        struct DenyingGate;
        impl dsh_core::llm::StreamGate for DenyingGate {
            fn before_request(
                &self,
                _request: &dsh_core::llm::GenerateRequest,
            ) -> Result<(), dsh_core::llm::LlmError> {
                Err(dsh_core::llm::LlmError::new(
                    dsh_core::llm::LlmFailure::new(
                        "the preflight gate refuses this request",
                        LlmFailureCode::RateLimit,
                    ),
                ))
            }
        }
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
        let llm = harness.root.get(&dsh_core::llm::LLM).expect("llm service");
        let _gate = llm.on_stream_preflight(Rc::new(DenyingGate));
        let agent = harness.create_agent("t35-gate-denied");
        harness.mock.script_text("never streamed");
        harness.run_turn(&agent, user_message("t35-u2", "the gate refuses"));
        assert_eq!(
            harness.mock.call_count(),
            0,
            "the gate refuses before the adapter is even called"
        );
        assert!(
            frames.borrow().is_empty(),
            "an adapter that errors before streaming emits no frames, got {:?}",
            frames.borrow()
        );
        assert!(
            harness.data_of(&agent, "assistant/attempt").is_empty(),
            "no assistant/attempt is written for a failed dispatch"
        );
        let reasons = harness.turn_end_reasons(&agent);
        assert_eq!(reason_kind(&reasons[0]), "error");
        assert_eq!(
            reasons[0]
                .get("error")
                .and_then(|error| error.get("code"))
                .and_then(JsonValue::as_str),
            Some("RATE_LIMIT"),
            "the original dispatch failure reaches turn/end, got {}",
            reasons[0]
        );
        assert_eq!(harness.data_of(&agent, "step/end").len(), 1);
    }
}
