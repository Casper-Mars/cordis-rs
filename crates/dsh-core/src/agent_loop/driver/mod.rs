//! 默认驱动（`ReactLoopAgent`）与它的工厂（**上游口径** `e018ed8:packages/core/agent-loop/src/agent.ts`；
//! 方案 v1.3 §6.7 / §6.8 / §6.13 / §7.1 / §7.2 / §7.4 / §7.5；账本 P106-B18–B23、B25、B27–B29、B31）。
//!
//! ## 结构（方案 §4.7：超 600 行按职责拆；结构评审 major 8）
//!
//! | 文件 | 职责 |
//! |---|---|
//! | `driver/mod.rs`（本文件） | 工厂（§7.1 创建序）· `AgentFace` 的 15 个方法 · `DriverCore` · `kick` 的 **turn 循环**（`driver_loop` / `run_turn`）· 通用事件落盘小工具 |
//! | `driver/pre_step.rs` | **准入**（§6.7 的第 1–6 步）：claim → model.current → StepDeclarations → assemble → 链尾 `project(sections)` → `agent/pre-step`（T4 按债-2 的软阈值从 `mod.rs` 拆出） |
//! | `driver/step.rs` | **一步**（§6.7 的 7–11 步）：尝试循环（`prepare_request` → 系统/用户批量 → 推流 → `agent/request-finish` → 重试骨架）· `assistant/message` / 取消结算 · 工具批 |
//! | `driver/request.rs` | **请求**（§6.8）：`seed`（controls ∪ selection）· `agent/request` 校验 · `prepare_call` · `request/header` 四路径 · `developer/message` · `request/context` · 冻结 `GenerateRequest` |
//!
//! ```text
//! kick: while turn() {}
//!   turn(): turn/start → 循环 step:
//!     pre_step(): claim → model.current → StepDeclarations → assemble → 链尾 project(sections)
//!                 → agent/pre-step(waterfall) → reject ⇒ turn/end{blocked}（不接下一个 turn）
//!                 turn 已结算且 messages 空 ⇒ 关 turn（上游 `break`）；首步 messages 空 ⇒ completed（零模型调用）
//!     step(): step/start → 尝试循环:
//!                 prepare_request（seed → agent/request → prepare_call）
//!                 → refresh_context → project(sections) → system_updates → 用户批量（快照一律 append）
//!                 → request/header（initial/resume/change/series）+ developer/message + request/context
//!                 → 冻结请求 → 推流（逐帧 revision）→ 失败先落 assistant/attempt → agent/request-finish
//!                      ├─ Retry ⇒（未结算则）assistant/attempt → before_resend → 回到 prepare_request
//!                      └─ 默认 ⇒ 失败抛出；否则 assistant/message → max-tokens / 工具批 / completed
//!     step/end（恒写；写不下来就并入 failure，不留孤立 step/start）→ turn-stopping → 重读 next-step
//!   turn/end{completed | max-tokens | error | aborted | blocked}
//! ```
//!
//! ## 与上游对齐的三处（结构评审让位口径，Leader 已裁）
//!
//! 1. **runtime-context 快照一律 `append`**（上游 `agent.ts:445-464`），不按方案 §6.7 第 9 步的「就地替换」
//!    —— 方案那处回写记 **E-17**；快照文案与 `source.form` 见 [`crate::agent_loop::runtime_context`]；
//! 2. **`developer/message` 只在有基线请求头且本次写了请求头时落**（上游 `agent.ts:696` 的闸）：
//!    新会话第一轮**不再**多一条把全部工具列为 `tool-addition` 的 developer 消息；`headerSeq` 只认本次
//!    写入的 seq；`source.kind = "tool-registry"`；
//! 3. **认领的归还只在失败 / 取消路径**（上游 `returnClaims` 只在 `turn()` 的 `catch` 里）：
//!    `blocked` 与「首步空批次」两条路**不**归还认领（与 §7.6 的字面有差，回写同样记 errata）。
//!
//! ## T4 落在哪（T3 留的三处锚点已收口）
//!
//! - **重试**：`llm/retry` / `llm/retry-started` 的落盘、`plan_retry` 决策、[`crate::agent_loop::retry::RetryWait`]
//!   端口、内置监听者 `retry_listener` 都在 [`crate::agent_loop::retry`]（登记在
//!   [`crate::agent_loop::listeners`]，端口挂在 [`crate::agent_loop::AgentLoop::set_retry_wait`]）；
//!   本目录只按 `Retry{before_resend}` 重来（[§6.9 的第 1、3、4、5 步]）；
//! - **失败补 tool result**（§6.11）：`run_turn` 在 `run_step` 回来之后、写 `step/end` 之前调
//!   [`crate::agent_loop::recovery::recover_step_tool_results`]（回放起点 = 本 step 的 `step/start`）；
//! - **分派前失败不重试**（T4 裁定）：它们不进 `agent/request-finish`（`driver/step.rs` 的 `started` 门）。
//!
//! ## 两处已知的跨单元缺口（照实写，不静默）
//!
//! - `maxParallelToolCalls`：P1-05 的 `ToolBatchInput` 没有这个字段（批在本期顺序执行），装配期的值
//!   读出来了但**传不下去** —— 等批加参数（跨单元）再接，见 [`crate::agent_loop::hardening`]；
//! - 工具批 `Err` 时拿不到 `additional_contexts`（上游 `ToolBatchExecutionError.partial` 有），
//!   P1-05 的批不带 partial ⇒ 这条路的上下文会丢；锚点在 `driver/step.rs` 的批结算处。
//!
//! ## 时间
//!
//! `chunk.time` 与 `RequestFinishPayload.start_time / end_time` 读**注入的时钟**
//! （`LoopServices::clock`，缺省 `SystemToolClock`；宿主可用 `AGENT_LOOP_CLOCK` 现读覆盖），不读系统时钟。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use cordis_core::{Context, LocalBoxFuture};
use serde_json::{Map as JsonObject, Value as JsonValue};

use crate::agent::events::{agent_events, AgentEvents, PreStepPayload, PreStepTerminal};
use crate::agent::face::{Agent, AgentFace};
use crate::agent::model_selection::AgentModel;
use crate::agent::registry::{AgentFactory, AgentHandle, AgentRegistry, AgentStartRequest};
use crate::agent::values::{
    AgentCancelCause, AgentFailure, AgentInbox, AgentMaintenance, AgentOptions, AgentStatus,
    AssistantStreamFrame, InboxTarget, LiveOptions, ModelSelection, PreStepDecision,
    SessionStartSource,
};
use crate::agent_loop::hardening::LoopServices;
use crate::agent_loop::inbox::LoopInbox;
use crate::agent_loop::recovery;
use crate::agent_loop::runtime_context;
use crate::agent_loop::values::aborted_turn_end_reason;
use crate::agent_loop::wake::{DriverLoop, LoopControl, LoopControlConfig};
use crate::cancel::CancelToken;
use crate::error::{DshError, ErrorCode};
use crate::llm::chunk::FinishReason;
use crate::llm::failure::LlmFailure;
use crate::scope::{scope_of, ScopeKey};
use crate::session::{
    AssistantMessageEvent, CoreEvent, EventInput, EventPayload, SessionEvent, SessionLogOffset,
    SessionSeq, StepEndEvent, StepStartEvent, SurfaceIntent, SystemMessageEvent, TurnEndEvent,
    TurnEndReason, TurnStartEvent,
};
use crate::session_data::OpenMode;
use crate::session_store::Session;
use crate::system_prompt::context::AssembleContext;
use crate::system_prompt::values::PromptAssembly;
use crate::tools::execution::StepDeclarations;
use crate::values::{
    ContentBlock, Message, MessageId, MessageRole, MessageSource, TokenUsage, UserMessage,
};

mod agent;
mod pre_step;
mod request;
mod step;

pub use agent::{ReactLoopAgent, ReactLoopFactory};
use pre_step::{pre_step, PreStep};
use step::{run_step, StepOutcome};

// ---- 驱动器与它的核心 ----

/// 驱动器与 `kick` 闭包共享的那份核心（**不含** `Agent` 的强引用环：句柄放在 `agent` 格子里，
/// 拆解时清空）。
struct DriverCore {
    session: Rc<Session>,
    ctx: Context,
    scope: Option<ScopeKey>,
    options: LiveOptions,
    model: AgentModel,
    inbox: Rc<LoopInbox>,
    registry: Rc<AgentRegistry>,
    services: Rc<LoopServices>,
    /// 融合事件派发器的句柄（造出 `Agent` 之后填；拆解时清空 —— 断掉 `core → agent → core` 的环）。
    agent: RefCell<Option<Agent>>,
    /// 尝试序数（`attempt id` 的 `<n>`；整生命期单调）。
    attempt_ordinal: Cell<u64>,
    /// 帧的 `revision`（上游 `assistantStreamRevision`：**每帧**一个，整生命期严格递增）。
    revision: Cell<u64>,
    /// 本生命期写过 `request/header` 没有（上游 `requestHeaderLogged`）。
    header_written: Cell<bool>,
    /// 上次请求时的表面内容代数（上游 `requestSurfaceGeneration`：变了就开新系列）。
    surface_generation: Cell<u64>,
}

impl DriverCore {
    /// 这个 Agent 的融合派发器（没绑句柄 ⇒ `None`；拆解后也拿不到）。
    fn events(&self) -> Option<AgentEvents> {
        let agent = self.agent.borrow();
        agent
            .as_ref()
            .map(|agent| agent_events(self.registry.events(), agent))
    }

    /// 下一个尝试 id（`<sessionId>:<n>`）。
    fn next_attempt(&self) -> String {
        let ordinal = self.attempt_ordinal.get() + 1;
        self.attempt_ordinal.set(ordinal);
        crate::agent_loop::assistant_stream::attempt_id(self.session.id().as_str(), ordinal)
    }

    /// 下一个帧的 `revision`（上游 `nextRevision`：每发一帧要一次）。
    fn next_revision(&self) -> u64 {
        let next = self.revision.get() + 1;
        self.revision.set(next);
        next
    }

    /// 发一帧 `agent/assistant-stream`（emit 模式；没绑句柄 ⇒ 不发）。
    fn emit_frame(&self, frame: AssistantStreamFrame) {
        if let Some(events) = self.events() {
            events.emit_assistant_stream(frame);
        }
    }

    /// 发一条 `agent/error`（上抛前的 live 失败播报，§11）。
    fn emit_error(&self, turn: u64, step: u64, failure: AgentFailure) {
        if let Some(events) = self.events() {
            events.emit_error(turn, step, failure);
        }
    }
}

// ---- kick：turn 循环 ----

/// 一步结算出来的 turn 级原因（上游 `StepEndReason`）：`completed` / `max-tokens`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StepEndReason {
    Completed,
    MaxTokens,
}

/// 一个 turn 的结算面（`turn/end.reason` 的五种取值，§4.4 第 8 条）。
enum TurnOutcome {
    /// `completed` / `max-tokens`（`max_tokens` 粘性：后续 completed 不降级）；之后按队列接下一个 turn。
    Completed {
        /// 这个 turn 里有没有哪一步以 `max-tokens` 结束。
        max_tokens: bool,
    },
    /// `agent/pre-step` 否决（`turn/end{blocked}`）：**不接**下一个 turn（上游 `return false`）。
    Blocked,
    /// 首步空批次（`turn/end{completed}`，零模型调用）：**不接**下一个 turn（上游 `return false`）。
    Stalled,
    /// 步内失败（`turn/end{error{error}}`）。
    Error(AgentFailure),
    /// 取消（`turn/end{aborted, reason}`）。
    Aborted(AgentCancelCause),
}

/// 驱动体（[`DriverLoop`]）：有活就接着跑下一个 turn（换令牌只在 `begin_next_turn`）。
fn driver_loop(core: Rc<DriverCore>) -> DriverLoop {
    Rc::new(move |control: &Rc<LoopControl>| {
        let core = Rc::clone(&core);
        let control = Rc::clone(control);
        Box::pin(async move {
            loop {
                // 每个 turn 开头重读令牌（`DriverLoop` 契约 1）：令牌已触发 ⇒ 不开 turn、不认领队列。
                let Some(token) = control.activity_token() else {
                    return;
                };
                if token.is_cancelled() {
                    return;
                }
                let turn = control.current_turn() + 1;
                if append_turn_start(&core, turn).is_err() {
                    return;
                }
                control.note_turn(turn);
                let outcome = run_turn(&core, &control, turn, token).await;
                let reason = turn_end_reason(&outcome);
                if append_turn_end(&core, turn, reason).is_err() {
                    return;
                }
                match outcome {
                    TurnOutcome::Completed { .. } => {
                        // 队列还有活 ⇒ 接下一个 turn（唯一换令牌处）；没有 ⇒ 收敛。
                        if !control.begin_next_turn() {
                            return;
                        }
                    }
                    // 否决 / 空转 / 失败 / 取消都停在原地（上游 `return false` / `throw`）。
                    TurnOutcome::Blocked
                    | TurnOutcome::Stalled
                    | TurnOutcome::Error(_)
                    | TurnOutcome::Aborted(_) => return,
                }
            }
        })
    })
}

/// `turn/end.reason` 的取值（§4.4 第 8 条）。
fn turn_end_reason(outcome: &TurnOutcome) -> TurnEndReason {
    match outcome {
        TurnOutcome::Completed { max_tokens: true } => {
            TurnEndReason::new("max-tokens", JsonObject::new())
                .unwrap_or_else(|_| TurnEndReason::completed())
        }
        TurnOutcome::Completed { max_tokens: false } | TurnOutcome::Stalled => {
            TurnEndReason::completed()
        }
        TurnOutcome::Blocked => TurnEndReason::new("blocked", JsonObject::new())
            .unwrap_or_else(|_| TurnEndReason::completed()),
        TurnOutcome::Error(failure) => {
            let mut fields = JsonObject::new();
            fields.insert("error".to_string(), failure.to_json());
            TurnEndReason::new("error", fields).unwrap_or_else(|_| TurnEndReason::completed())
        }
        TurnOutcome::Aborted(cause) => aborted_turn_end_reason(cause),
    }
}

/// 取消的 `turn/end.reason`（只抄 `AgentCancelCause` 的字段；找不到 cause 就按 `user` 收场）。
fn abort(control: &Rc<LoopControl>) -> TurnOutcome {
    TurnOutcome::Aborted(
        control
            .activity_cancel_cause()
            .unwrap_or(AgentCancelCause::User),
    )
}

/// 一次 turn：循环 step 直到结算（上游 `turn()` 的同形）。
async fn run_turn(
    core: &Rc<DriverCore>,
    control: &Rc<LoopControl>,
    turn: u64,
    token: CancelToken,
) -> TurnOutcome {
    let mut step = 0u64;
    let mut target = InboxTarget::NextTurn;
    let mut turn_ends: Option<StepEndReason> = None;
    loop {
        if token.is_cancelled() {
            core.inbox.return_claims();
            return abort(control);
        }
        let step_number = step + 1;
        // ---- pre_step（§6.7 的第 1–6 步）----
        let prepared = match pre_step(core, turn, step_number, target, &token).await {
            Ok(prepared) => prepared,
            Err(failure) => {
                core.inbox.return_claims();
                if token.is_cancelled() {
                    return abort(control);
                }
                core.emit_error(turn, step_number, failure.clone());
                return TurnOutcome::Error(failure);
            }
        };
        let (messages, starts_request_series, assembly, assemble_ctx, selection, declarations) =
            match prepared {
                PreStep::Reject => return TurnOutcome::Blocked,
                PreStep::Enter(enter) => enter.into_parts(),
            };
        // 上游 `if (turnEnds && decision.messages.length === 0) break`：turn 已结算又没新消息 ⇒ 直接关。
        if turn_ends.is_some() && messages.is_empty() {
            break;
        }
        // 上游 `if (phase.step === 0 && decision.messages.length === 0) { turnEnds = completed; return false }`。
        if step == 0 && messages.is_empty() {
            return TurnOutcome::Stalled;
        }
        // ---- step（§6.7 的 7–11 步）；`step/start` 与 `step/end` 在这里写 ----
        // `step/start` 的 seq 留着：失败 / 取消时补 tool/result 的回放起点（§6.11 第 2 步）。
        let step_start = match append_step_start(core, turn, step_number) {
            Ok(event) => event.seq,
            Err(err) => {
                core.inbox.return_claims();
                let failure = AgentFailure::unknown(error_text(&err));
                core.emit_error(turn, step_number, failure.clone());
                return TurnOutcome::Error(failure);
            }
        };
        step = step_number;
        control.note_step(step);
        let plan = StepPlan {
            turn,
            step,
            token: token.clone(),
            messages,
            starts_request_series,
            declarations,
            selection,
            assembly,
            assemble_ctx,
        };
        let outcome = run_step(core, &plan).await;
        // §6.11 / §7.4 的 finally：失败 / 取消的这一步先补 tool/result（每个未应答调用恰一条），**再**写
        // `step/end`；原失败原样保留（补结果失败 ⇒ 聚合错误，原失败仍是主因）。
        let outcome = recover_pending_tool_calls(outcome, core, step_start).await;
        // `step/end` 恒写（I5 / §4.4 第 9 条）：写不下来就并进 outcome（原失败优先，不吞掉 —— major 7）。
        let outcome = merge_step_end(outcome, append_step_end(core, turn, step), core);
        match outcome {
            StepOutcome::Finished {
                tool_calls,
                concluded,
                max_tokens,
            } => {
                let step_end = if max_tokens {
                    Some(StepEndReason::MaxTokens)
                } else if tool_calls && !concluded {
                    None
                } else {
                    Some(StepEndReason::Completed)
                };
                // 上游：`max-tokens` 粘性（`if (turnEnds === null || turnEnds.kind !== 'max-tokens') turnEnds = stepEnd`）。
                if turn_ends != Some(StepEndReason::MaxTokens) {
                    turn_ends = step_end;
                }
                if turn_ends.is_some() && core.inbox.next_step().is_empty() {
                    if let Some(events) = core.events() {
                        if let Err(err) = events.serial_turn_stopping(turn, token.clone()).await {
                            core.inbox.return_claims();
                            let failure = AgentFailure::unknown(error_text(&err));
                            core.emit_error(turn, step, failure.clone());
                            return TurnOutcome::Error(failure);
                        }
                    }
                }
                if turn_ends.is_some() && core.inbox.next_step().is_empty() {
                    break;
                }
                target = InboxTarget::NextStep;
            }
            StepOutcome::Aborted => {
                core.inbox.return_claims();
                return abort(control);
            }
            StepOutcome::Failed(failure) => {
                core.inbox.return_claims();
                if token.is_cancelled() {
                    return abort(control);
                }
                core.emit_error(turn, step, failure.clone());
                return TurnOutcome::Error(failure);
            }
        }
    }
    TurnOutcome::Completed {
        max_tokens: turn_ends == Some(StepEndReason::MaxTokens),
    }
}

/// §6.11：失败或取消的这一步，在 `step/end` **之前**补上每个未应答调用的一条错误 `tool/result`。
///
/// - `Finished` 不补（批已经把每条结果写完了，D-P1-06-17）；
/// - 取消压过的调用由 P1-05 的批补 `ABORTED_BEFORE_DISPATCH` ⇒ 回放后没有待答项，这里一条都不写
///   （照样调 `recover_step_tool_results`，它按日志回放是幂等的）；
/// - 补结果失败 ⇒ 失败路**聚合错误**（原失败仍是主因，码与文本都在前），取消路只记一条 warn
///   （`turn/end` 仍是 `aborted{cause}`）。
async fn recover_pending_tool_calls(
    outcome: StepOutcome,
    core: &Rc<DriverCore>,
    step_start: SessionSeq,
) -> StepOutcome {
    if matches!(outcome, StepOutcome::Finished { .. }) {
        return outcome;
    }
    let from = SessionLogOffset::new(step_start.get());
    match recovery::recover_step_tool_results(&core.session, from).await {
        Ok(_) => outcome,
        Err(err) => {
            core.services.logger.warn(format!(
                "agent \"{}\": could not patch the unanswered tool results of a failed step: {err}",
                core.session.id()
            ));
            match outcome {
                StepOutcome::Failed(failure) => {
                    StepOutcome::Failed(recovery::aggregate_failure(failure, &err))
                }
                other => other,
            }
        }
    }
}

/// `step/end` 的落盘结果并进 outcome（major 7）：原失败优先，只记一条 warn；成功路写不下来 ⇒ 转成失败。
fn merge_step_end(
    outcome: StepOutcome,
    step_end: Result<Rc<SessionEvent>, DshError>,
    core: &Rc<DriverCore>,
) -> StepOutcome {
    match (outcome, step_end) {
        (outcome, Ok(_)) => outcome,
        (StepOutcome::Failed(failure), Err(err)) => {
            core.services.logger.warn(format!(
                "agent \"{}\": step/end could not be recorded after a failed step (the original failure stands): {}",
                core.session.id(),
                error_text(&err)
            ));
            StepOutcome::Failed(failure)
        }
        (_, Err(err)) => StepOutcome::Failed(AgentFailure::unknown(format!(
            "step/end could not be recorded after the step settled: {}",
            error_text(&err)
        ))),
    }
}

/// 一次 step 的输入（准入阶段的产物；`pre_step` / `step` / `request` 三处共用）。
struct StepPlan {
    turn: u64,
    step: u64,
    token: CancelToken,
    messages: Vec<UserMessage>,
    starts_request_series: bool,
    declarations: Rc<StepDeclarations>,
    selection: ModelSelection,
    assembly: PromptAssembly,
    assemble_ctx: AssembleContext,
}

// ---- 通用事件落盘小工具（step.rs 也用）----

/// 追加一条事件（表面意图由调用方给：表面类型必有、非表面类型必无）。
fn append_event(
    core: &Rc<DriverCore>,
    payload: EventPayload,
    surface: Option<SurfaceIntent>,
) -> Result<Rc<SessionEvent>, DshError> {
    core.session.append(EventInput::new(payload, surface)?)
}

/// 追加一条 `user/message`（**一律 `append`**：上游的 runtime-context 快照也是 append，E-17）。
fn append_user_message(
    core: &Rc<DriverCore>,
    message: &UserMessage,
) -> Result<Rc<SessionEvent>, DshError> {
    append_event(
        core,
        EventPayload::Core(CoreEvent::UserMessage(message.clone())),
        Some(SurfaceIntent::append()),
    )
}

/// `turn/start`。
fn append_turn_start(core: &Rc<DriverCore>, turn: u64) -> Result<Rc<SessionEvent>, DshError> {
    append_event(
        core,
        EventPayload::Core(CoreEvent::TurnStart(TurnStartEvent {
            turn,
            extra: JsonObject::new(),
        })),
        None,
    )
}

/// `turn/end`（活动的终态，恒写一条，I4）。
fn append_turn_end(
    core: &Rc<DriverCore>,
    turn: u64,
    reason: TurnEndReason,
) -> Result<Rc<SessionEvent>, DshError> {
    append_event(
        core,
        EventPayload::Core(CoreEvent::TurnEnd(TurnEndEvent {
            turn,
            reason,
            extra: JsonObject::new(),
        })),
        None,
    )
}

/// `step/start`。
fn append_step_start(
    core: &Rc<DriverCore>,
    turn: u64,
    step: u64,
) -> Result<Rc<SessionEvent>, DshError> {
    append_event(
        core,
        EventPayload::Core(CoreEvent::StepStart(StepStartEvent {
            turn,
            step,
            extra: JsonObject::new(),
        })),
        None,
    )
}

/// `step/end`（I5：`step/start` 之后必有对应的一条）。
fn append_step_end(
    core: &Rc<DriverCore>,
    turn: u64,
    step: u64,
) -> Result<Rc<SessionEvent>, DshError> {
    append_event(
        core,
        EventPayload::Core(CoreEvent::StepEnd(StepEndEvent {
            turn,
            step,
            extra: JsonObject::new(),
        })),
        None,
    )
}

/// 一条 `system_updates` 的写（带它自己给的表面意图）。
fn append_system_message(
    core: &Rc<DriverCore>,
    turn: u64,
    step: u64,
    update: &crate::system_prompt::values::SystemUpdate,
) -> Result<Rc<SessionEvent>, DshError> {
    append_event(
        core,
        EventPayload::Core(CoreEvent::SystemMessage(SystemMessageEvent {
            turn,
            step,
            message: update.message.clone(),
            extra: JsonObject::new(),
        })),
        Some(update.intent.clone()),
    )
}

/// 一条 `assistant/message`（`interrupted` 只在取消交付前缀时写 `true`）。
fn append_assistant_message(
    core: &Rc<DriverCore>,
    turn: u64,
    step: u64,
    message: Message,
    stream: Vec<crate::llm::assistant_stream::AssistantStreamRecord>,
    usage: Option<TokenUsage>,
    interrupted: Option<bool>,
) -> Result<SessionSeq, DshError> {
    let event = append_event(
        core,
        EventPayload::Core(CoreEvent::AssistantMessage(AssistantMessageEvent {
            turn,
            step,
            message,
            stream,
            usage,
            interrupted,
            extra: JsonObject::new(),
        })),
        Some(SurfaceIntent::append()),
    )?;
    Ok(event.seq)
}

/// 一份失败事实 → `agent` 侧的失败形态（`LlmFailure` 原样映射，§5.5）。
fn llm_failure(failure: &LlmFailure) -> AgentFailure {
    AgentFailure::Llm(crate::session::LlmFailure {
        message: failure.message.clone(),
        code: failure.code.clone().as_str(),
        status: failure.status.map(u64::from),
        provider_retry_after_ms: failure.provider_retry_after_ms,
        request_id: failure.request_id.clone(),
        trace_id: failure.trace_id.clone(),
        offload_images: None,
        extra: JsonObject::new(),
    })
}

/// 错误链文本（`UNKNOWN` 失败的 message：`DshError` 的消息 + 逐层 context）。
fn error_text(err: &DshError) -> String {
    let mut text = err.message().to_string();
    let mut cause = err.context();
    while let Some(inner) = cause {
        text.push_str(": ");
        text.push_str(inner.message());
        cause = inner.context();
    }
    text
}

/// 组装一条 `source.kind = "model"` 的 assistant 消息（取消交付前缀时用）。
fn model_sourced_message(
    id: String,
    content: Vec<ContentBlock>,
    provider: &str,
    model: &str,
    replay_state: Option<crate::llm::chunk::ReplayEnvelope>,
) -> Result<Message, DshError> {
    let mut fields = JsonObject::new();
    fields.insert(
        "provider".to_string(),
        JsonValue::String(provider.to_string()),
    );
    fields.insert("model".to_string(), JsonValue::String(model.to_string()));
    if let Some(replay_state) = replay_state {
        fields.insert(
            "replayState".to_string(),
            serde_json::to_value(replay_state).unwrap_or(JsonValue::Null),
        );
    }
    Ok(Message {
        id: MessageId::new(id)?,
        role: MessageRole::Assistant,
        content,
        source: MessageSource::new("model", fields)?,
        tool_call_id: None,
        is_error: None,
        extra: JsonObject::new(),
    })
}
