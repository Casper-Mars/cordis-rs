//! **一步**的执行（**上游口径** `agent.ts` 的 `step()`；方案 v1.3 §6.7 的 7–11 步 / §6.9 的重来骨架）。
//!
//! 一次调用跑完这一步的全部尝试（上游的 `while (true)` 尝试循环）：
//!
//! ```text
//! 每尝试一次:
//!   prepare_request（seed → agent/request → prepare_call；每次重绑一个 PreparedCall）
//!   → refresh_context + project(sections)（重试只在快照真变时才写）
//!   → system_updates(retry = !首尝试) → 用户批量（首尝试；快照一律 append）→ 快照补写
//!   → request/header 四路径 + developer/message + request/context → 冻结请求
//!   → 推流（start / chunk / end 帧，逐帧 revision）
//!   → 失败终态先落 assistant/attempt → agent/request-finish
//!       ├─ Retry ⇒（未结算则）assistant/attempt → before_resend → 回到 prepare_request
//!       └─ 默认 ⇒ 失败抛出；否则 assistant/message → max-tokens / 工具批 / completed
//! ```
//!
//! **取消**（上游每处 `throwIfAborted`）：`agent/request` 之后、system_updates 写之前（取消落在 7、8 之间
//! ⇒ system 与 user **两边都不写**）、用户批量之后、`build_request` 之后、推流之后各一次。
//!
//! **T4 落地的三处**（T3 留下的锚点 1 / 2 / 3 已收口）：
//! 1. 失败补 tool result（§6.11）在 `step/end` **之前**：由 `run_turn` 在 `run_step` 回来之后、写
//!    `step/end` 之前统一补（`crate::agent_loop::recovery`）；本文件只负责把失败 / 取消的 outcome
//!    带出去，**不自己补**；
//! 2. **分派前失败不重试**（T4 裁定）：分派前失败是 `prepared_call.stream` / `llm.stream` 回 `Err` 的
//!    那条路，**三类来源**：`llm.stream` 的 `NO_ADAPTER`、`llm.stream` 的请求前闸门拒绝、
//!    `prepared_call.stream` 的两处 `INVALID_PREPARED_CALL`（`llm/adapter.rs:163-174`）。它们
//!    **不进 `agent/request-finish`**（`started` 门），照旧不发 `Start` / `End` 帧、不落空的
//!    `assistant/attempt`（与上游一致：上游是直接抛）；
//! 3. 工具批 `Err` 时 `additional_contexts` 拿不到（上游 `ToolBatchExecutionError.partial` 有，P1-05 的批
//!    不带 partial）⇒ 这条路会把上下文丢掉（跨单元缺口，已知）。批已经落过的 `tool/call` 由第 1 条的
//!    补结果出口收口。
//!
//! **重试的 2.5 步不在这里**：`llm/retry` 的落盘、`RetryWait` 的等待、`llm/retry-started` 都在内置监听者
//! `crate::agent_loop::retry::retry_listener` 里（`RetryRequest` 带不回决策，见该模块 doc）；
//! 本文件只按 `Retry{before_resend}` 重来（§6.9 的第 1、3、4、5 步）。

use super::request::{build_request, prepare_request, write_request_envelope};
use super::*;
use crate::agent::values::{
    RequestFinishAction, RequestFinishPayload, RetryRequest, StreamEndOutcome,
};
use crate::agent_loop::assistant_stream::{
    assistant_attempt_input, AttemptSettlement, AttemptSink, FrameEmitter, RevisionAllocator,
};
use crate::tools::batch::{BatchLog, ToolBatchInput};
use crate::values::CallConfig;

/// 一步的结算面。
pub(super) enum StepOutcome {
    /// 正常结算（`assistant/message` 已落盘、工具批已跑完）。
    Finished {
        /// 这一步有没有模型请求的工具调用（有 ⇒ 下一个 step 继续问模型）。
        tool_calls: bool,
        /// 工具批有没有 `concludes_turn`（有 ⇒ 结束 turn）。
        concluded: bool,
        /// 这一步的终态是不是 `max-tokens`。
        max_tokens: bool,
    },
    /// 取消（写 `step/end` 之后 `turn/end{aborted}`）。
    Aborted,
    /// 失败（`turn/end{error}`）。
    Failed(AgentFailure),
}

/// 跑一步（上游 `step()`）。
pub(super) async fn run_step(core: &Rc<DriverCore>, plan: &StepPlan) -> StepOutcome {
    let services = Rc::clone(&core.services);
    let token = plan.token.clone();
    let Some(events) = core.events() else {
        return StepOutcome::Failed(AgentFailure::unknown("the agent handle is not bound"));
    };
    let mut first_attempt = true;
    loop {
        // ---- prepareRequest（每尝试一次）----
        let prepared = match prepare_request(core, plan).await {
            Ok(prepared) => prepared,
            Err(failure) => return StepOutcome::Failed(failure),
        };
        if token.is_cancelled() {
            return StepOutcome::Aborted;
        }
        // ---- refreshContext + project（每尝试一次）----
        let assembly_now = if first_attempt {
            plan.assembly.clone()
        } else {
            services
                .system_prompt
                .refresh_context(&plan.assembly, &plan.assemble_ctx)
        };
        let sections = match runtime_context::sections_of(&assembly_now) {
            Ok(sections) => sections,
            Err(err) => return StepOutcome::Failed(AgentFailure::unknown(error_text(&err))),
        };
        let context = match runtime_context::project(&core.session, &sections) {
            Ok(context) => context,
            Err(err) => return StepOutcome::Failed(AgentFailure::unknown(error_text(&err))),
        };
        if token.is_cancelled() {
            return StepOutcome::Aborted;
        }
        // ---- 8. system_updates(retry = !first_attempt) ----
        let updates = match services
            .system_prompt
            .system_updates(&assembly_now, !first_attempt)
        {
            Ok(updates) => updates,
            Err(fault) => {
                return StepOutcome::Failed(AgentFailure::unknown(format!(
                    "system_updates failed: {fault}"
                )))
            }
        };
        // 取消落在 7、8 之间 ⇒ system 与 user 两边都不写（§6.7 的关键边界）。
        if token.is_cancelled() {
            return StepOutcome::Aborted;
        }
        for update in &updates {
            if let Err(err) = append_system_message(core, plan.turn, plan.step, update) {
                return StepOutcome::Failed(AgentFailure::unknown(error_text(&err)));
            }
        }
        // ---- 9. 用户批量（首尝试）----
        // 上游：`runtime-context` 源的占位消息**换成**这一步现算的快照（一律 append，E-17），认领到的
        // 其它消息原样追加；监听者改写过 messages 时快照仍然补写（`if (context && !contextAdmitted)`）。
        let mut context_admitted = false;
        if first_attempt {
            for message in &plan.messages {
                if runtime_context::is_snapshot(message) {
                    if let Some(context) = &context {
                        if !context_admitted {
                            if let Err(err) = append_user_message(core, context) {
                                return StepOutcome::Failed(AgentFailure::unknown(error_text(
                                    &err,
                                )));
                            }
                            context_admitted = true;
                        }
                    }
                } else if let Err(err) = append_user_message(core, message) {
                    return StepOutcome::Failed(AgentFailure::unknown(error_text(&err)));
                }
            }
        }
        if let Some(context) = &context {
            if !context_admitted {
                if let Err(err) = append_user_message(core, context) {
                    return StepOutcome::Failed(AgentFailure::unknown(error_text(&err)));
                }
            }
        }
        let starts_series = first_attempt && plan.starts_request_series;
        first_attempt = false;
        if token.is_cancelled() {
            return StepOutcome::Aborted;
        }
        // ---- 10. 请求侧落盘 + 冻结请求 ----
        if let Err(err) = write_request_envelope(
            core,
            plan,
            &prepared.config,
            &prepared.adapter_defaults,
            starts_series,
        ) {
            return StepOutcome::Failed(AgentFailure::unknown(error_text(&err)));
        }
        if token.is_cancelled() {
            return StepOutcome::Aborted;
        }
        let request = match build_request(core, plan, &prepared.config) {
            Ok(request) => request,
            Err(err) => return StepOutcome::Failed(AgentFailure::unknown(error_text(&err))),
        };
        // ---- 11. 推流（一次尝试）----
        let attempt_id = core.next_attempt();
        let revision: RevisionAllocator = {
            let core = Rc::clone(core);
            Rc::new(move || core.next_revision())
        };
        let emit: FrameEmitter = {
            let core = Rc::clone(core);
            Rc::new(move |frame| core.emit_frame(frame))
        };
        let clock = (services.clock)();
        // `(turn, step)` 随 sink 一起给定（`Start` 帧的 turn / step 漏不了），但**先不发 `Start` 帧**：
        // 上游拿到 stream 之后才 `live.start()`。
        let mut live = AttemptSink::new(
            attempt_id.clone(),
            plan.turn,
            plan.step,
            revision,
            clock,
            emit,
        );
        let start_time = (services.clock)().now_ms();
        // 每次尝试都拿这一步新绑的 `PreparedCall`（它只能分派一次）；`NO_ADAPTER` ⇒ 交给 `llm.stream`。
        let dispatched = match &prepared.prepared {
            Some(prepared_call) => prepared_call.stream(&request, &mut live),
            None => services.llm.stream(&request, &mut live),
        };
        let end_time = (services.clock)().now_ms().max(start_time);
        // **拿到 stream 才算这次尝试开始了**（上游 `agent.ts:481` `live.start()`，`if (!started || live.ended)
        // throw`）。分派前失败有**三类**来源（模块 doc 锚点 2 的同一份清单，别只按 `llm.stream` 一条看）：
        //   ① `llm.stream` 的 `NO_ADAPTER`（provider 没路由）；
        //   ② `llm.stream` 的请求前闸门拒绝（`run_preflight`）；
        //   ③ `prepared_call.stream` 的两处 `INVALID_PREPARED_CALL`（`llm/adapter.rs:163-174`：已分派过 /
        //      请求的调用配置与捕获的 `CallConfig` 不等）。
        // 它们都**不发 `Start` / `End` 帧、也不落空的 `assistant/attempt`**（下面三处 `started` 门），
        // 失败直接进 `agent/request-finish` 的失败路。已经推过 chunk 的那次当然算开始过 —— 它必须被
        // 结算，不留孤立的 `Start`。（适配器**自己在流里**失败不算这一类：`llm.stream` 把它归一成终态
        // `Finish{Error}` 并回 `Ok`，那次尝试已经拿到流、照旧落 `assistant/attempt`。）
        let started = dispatched.is_ok() || live.started();
        if started {
            // 幂等：第一块 chunk 已经替它发过时什么都不做。
            live.emit_start();
        }
        // 取消压过推流：已出的正文落 `assistant/message{interrupted}`，一段都没出落 `assistant/attempt`。
        // 分派前就取消（这次尝试没开始过）⇒ 没有可结算的尝试。
        if token.is_cancelled() {
            if !started {
                return StepOutcome::Aborted;
            }
            return match settle_interrupted(&mut live, core, plan, &prepared.config) {
                Ok(()) => StepOutcome::Aborted,
                Err(err) => {
                    live.emit_end(StreamEndOutcome::Abandoned);
                    StepOutcome::Failed(AgentFailure::unknown(error_text(&err)))
                }
            };
        }
        let (finish, failure, usage) = match dispatched {
            Ok(()) => match live.failure() {
                Some(failure) => (
                    FinishReason::Error {
                        failure: failure.clone(),
                    },
                    Some(failure),
                    live.usage(),
                ),
                None => (live.finish(), None, live.usage()),
            },
            Err(err) => {
                let failure = err.failure().clone();
                (
                    FinishReason::Error {
                        failure: failure.clone(),
                    },
                    Some(failure),
                    None,
                )
            }
        };
        // 失败终态先落 `assistant/attempt`（上游 agent.ts:490-495：error / aborted 一律先落再进
        // `agent/request-finish`）。分派前失败没开始过 ⇒ 不落（`started` 门）。
        if started && failure.is_some() {
            if let Err(err) = settle_assistant_attempt(&mut live, core, plan) {
                live.emit_end(StreamEndOutcome::Abandoned);
                return StepOutcome::Failed(AgentFailure::unknown(error_text(&err)));
            }
        }
        // ---- agent/request-finish（链尾默认 None = 不重试）----
        // **T4 裁定（锚点 2）**：分派前失败（三类来源：`llm.stream` 的 `NO_ADAPTER` / 请求前闸门拒绝、
        // `prepared_call.stream` 的两处 `INVALID_PREPARED_CALL`）**不进这条 waterfall、也不重试**
        // （上游直接抛；它们是配置性失败，`always` 策略下会无限重试）。所以重试监听者见到的失败
        // 全是「已经拿到流」的那一种，不需要再判 `AttemptSink::started`。
        let action = if !started {
            None
        } else {
            let agent = core.agent.borrow().clone();
            match agent {
                Some(agent) => {
                    let payload = RequestFinishPayload {
                        agent,
                        turn: plan.turn,
                        step: plan.step,
                        attempt_id: attempt_id.clone(),
                        config: prepared.config.clone(),
                        reason: finish.clone(),
                        usage: usage.clone(),
                        start_time,
                        end_time,
                        retry_policy: prepared.retry_policy.clone(),
                        cancel: token.clone(),
                    };
                    let terminal: crate::agent::events::RequestFinishTerminal =
                        Rc::new(|_payload: &RequestFinishPayload| {
                            Box::pin(async { None as RequestFinishAction })
                        });
                    events.waterfall_request_finish(payload, terminal).await
                }
                None => None,
            }
        };
        if let Some(RetryRequest { before_resend }) = action {
            // 还没结算的那次补 `assistant/attempt`（失败的那次已在上面落过）；分派前失败（没开始过、
            // 也没有帧）不补 —— 上游 `if (!started || live.ended) throw` 那条路在这里是「什么都不落」。
            if started && !live.ended() {
                if let Err(err) = settle_assistant_attempt(&mut live, core, plan) {
                    live.emit_end(StreamEndOutcome::Abandoned);
                    return StepOutcome::Failed(AgentFailure::unknown(error_text(&err)));
                }
            }
            if token.is_cancelled() {
                return StepOutcome::Aborted;
            }
            if let Some(before_resend) = before_resend {
                if let Err(err) = before_resend(token.clone()).await {
                    // 上游的 `catch`：还没结终帧的就 `abandon`（这次已经结过 `assistant/attempt` 的不会；
                    // 没开始过的那次一条帧都没发，也就没有可 abandon 的）。
                    if started && !live.ended() {
                        live.emit_end(StreamEndOutcome::Abandoned);
                    }
                    return StepOutcome::Failed(AgentFailure::unknown(error_text(&err)));
                }
            }
            if token.is_cancelled() {
                return StepOutcome::Aborted;
            }
            // 回到尝试循环（不重跑 pre-step、不重准入；请求侧会重新 prepare 与落盘，但 header 没变就不写）。
            continue;
        }
        // ---- 默认路：失败 / 取消 / 成功 ----
        if let Some(failure) = failure {
            // 失败补 tool result（§6.11）落在 `step/end` **之前**：由 `run_turn` 在 `run_step` 回来之后、
            // 写 `step/end` 之前统一补（`crate::agent_loop::recovery`，失败与取消两条路都补）。
            if matches!(finish, FinishReason::Aborted { .. }) {
                return StepOutcome::Aborted;
            }
            return StepOutcome::Failed(llm_failure(&failure));
        }
        let message = match live.message(&request.provider, &request.model) {
            Ok(message) => message,
            Err(err) => {
                live.emit_end(StreamEndOutcome::Abandoned);
                return StepOutcome::Failed(llm_failure(&err.failure));
            }
        };
        let records = live.compact_records();
        match append_assistant_message(
            core,
            plan.turn,
            plan.step,
            message.clone(),
            records,
            usage.clone(),
            None,
        ) {
            Ok(seq) => {
                let settlement = AttemptSettlement::Committed {
                    event_type: "assistant/message".to_string(),
                    seq,
                };
                live.emit_end(settlement.outcome());
            }
            Err(err) => {
                live.emit_end(StreamEndOutcome::Abandoned);
                return StepOutcome::Failed(AgentFailure::unknown(error_text(&err)));
            }
        }
        if matches!(finish, FinishReason::MaxTokens { .. }) {
            return StepOutcome::Finished {
                tool_calls: false,
                concluded: false,
                max_tokens: true,
            };
        }
        let tool_calls: Vec<crate::values::ToolCallBlock> = message
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::ToolCall(call) => Some(call.clone()),
                _ => None,
            })
            .collect();
        if tool_calls.is_empty() {
            return StepOutcome::Finished {
                tool_calls: false,
                concluded: false,
                max_tokens: false,
            };
        }
        // ---- 工具批（批自己落 tool/call 与 tool/result；本单元不重复补，D-P1-06-17）----
        // 缺口：`maxParallelToolCalls`（P1-05 的批没有这个参数）与「批 Err 时补 half 的
        // additional_contexts」（上游 `ToolBatchExecutionError.partial`）都不在本期批的接口里，
        // 见模块 doc 的 T4 锚点 3。
        let input = ToolBatchInput {
            calls: tool_calls,
            scope: core.scope.clone(),
            session: Some(Rc::clone(&core.session)),
            cancel: token.clone(),
            step: Some(Rc::clone(&plan.declarations)),
            log: Some(BatchLog {
                turn: plan.turn,
                step: plan.step,
            }),
        };
        match services.tools.execute_batch(&core.ctx, input).await {
            Ok(result) => {
                for context_message in result.additional_contexts {
                    core.inbox
                        .splice(InboxTarget::NextStep, i64::MAX, 0, vec![context_message]);
                }
                return StepOutcome::Finished {
                    tool_calls: true,
                    concluded: result.concluded,
                    max_tokens: false,
                };
            }
            // 批级 Err 时上游会先补 `error.partial.additionalContexts` 再抛原错；本期批不带 partial
            // （跨单元缺口，见模块 doc 锚点 3）。批已经落过的 `tool/call` 由 `run_turn` 的补结果出口
            // 按 `TOOL_OUTCOME_UNKNOWN` / `TOOL_NOT_STARTED` 收口（§6.11）。
            Err(fault) => {
                return StepOutcome::Failed(AgentFailure::unknown(format!(
                    "tool batch failed: {fault}"
                )))
            }
        }
    }
}

/// 把丢弃 / 失败的那次落成 `assistant/attempt` 并结算 `End` 帧（上游 `live.settle('assistant/attempt', …)`）。
fn settle_assistant_attempt(
    live: &mut AttemptSink,
    core: &Rc<DriverCore>,
    plan: &StepPlan,
) -> Result<(), DshError> {
    let input = assistant_attempt_input(plan.turn, plan.step, live.compact_records())?;
    let event = core.session.append(input)?;
    let settlement = AttemptSettlement::Committed {
        event_type: "assistant/attempt".to_string(),
        seq: event.seq,
    };
    live.emit_end(settlement.outcome());
    Ok(())
}

/// 取消压过推流时的结算（上游 `agent.ts:518-548`）：已出的正文落 `assistant/message{interrupted}`，
/// 一段都没出落 `assistant/attempt`。
fn settle_interrupted(
    live: &mut AttemptSink,
    core: &Rc<DriverCore>,
    plan: &StepPlan,
    config: &CallConfig,
) -> Result<(), DshError> {
    let blocks = live.interrupted_blocks();
    if blocks.is_empty() {
        return settle_assistant_attempt(live, core, plan);
    }
    let replay_state = live.replay_state().ok().flatten();
    let message = model_sourced_message(
        format!("assistant-interrupted-{}", live.frames_sent()),
        blocks,
        &config.provider,
        &config.model,
        replay_state,
    )?;
    let seq = append_assistant_message(
        core,
        plan.turn,
        plan.step,
        message,
        live.compact_records(),
        live.usage(),
        Some(true),
    )?;
    let settlement = AttemptSettlement::Committed {
        event_type: "assistant/message".to_string(),
        seq,
    };
    live.emit_end(settlement.outcome());
    Ok(())
}
