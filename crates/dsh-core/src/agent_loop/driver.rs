//! 默认驱动（`ReactLoopAgent`）与它的工厂（方案 v1.3 §6.7 / §6.8 / §6.13 / §7.1 / §7.2 / §7.4 / §7.5；
//! 账本 P106-B18–B23、B25、B27–B29、B31）。
//!
//! **它是什么**：`AgentFace`（15 方法）的默认实现 + `AgentFactory` 的默认实现。方法面全部委派到
//! 产品侧已有件（[LoopControl] 管唤醒 / 取消 / 等待 / 维护；[LoopInbox] 管队列；[AgentModel] 管选择），
//! 本文件只写「一次 turn 里的写入序」：
//!
//! ```text
//! kick: while turn() {}
//!   turn(): turn/start → 循环 step:
//!     pre_step(): claim → model.current → StepDeclarations → assemble → agent/pre-step(waterfall)
//!                 （链尾默认 = enter(claimed + runtime-context 快照)）→ reject ⇒ turn/end{blocked}
//!                 enter 且 messages 空且首个 step ⇒ turn/end{completed}（不花模型调用）
//!     step(): step/start → agent/request → prepare_call → system_updates → 用户批量 →
//!             request/header（四路径）+ developer/message（工具增删）+ request/context →
//!             推流（assistant-stream 帧）→ agent/request-finish
//!                  ├─ Retry ⇒ assistant/attempt → before_resend → 回到推流（不重装配）
//!                  └─ 默认 ⇒ assistant/message（或失败）→ 有 tool-call 走批 → step/end
//!     turn-stopping(serial) → 重读 next-step
//!   turn/end{completed | max-tokens | error | aborted | blocked}
//! ```
//!
//! **写死的关键边界**（§6.7，逐条落地）：取消落在 7、8 之间 ⇒ system 与 user 两边都不写；
//! `agent/pre-step` 改 messages 就**完全替换**；`starts_request_series` 只有链上显式给才真；
//! 重试不重跑 4 / 5 / 8 的装配（只跑 `refresh_context` 与 `system_updates(true)`）；`step/end` 恒写；
//! `agent/request` 只许改 controls（改了 provider / model / effort 就报错）。
//!
//! **不归本卡的**（T4）：`llm/retry` 与 `llm/retry-started` 的落盘、`RetryWait` 注入端口、
//! 失败补 tool result（§6.11）、取消面的完整分支。本文件只保留 `Retry` 的重来骨架（B19 的
//! 「重试不重装配」按它判）+ 取消判点 + `turn/end.reason` 的取值。
//!
//! **两处与上游字面的差（照实写）**：
//!
//! 1. `PreparedCall` 是**一次性**的（`INVALID_PREPARED_CALL`：分派第二次就拒），所以重试的第二、
//!    三次尝试改走 `llm.stream`（同一份 config、同一路由；配置没变，语义等价），第一次走
//!    `prepared.stream`；
//! 2. `turn/end{blocked}` 之后**不接下一个 turn**（认领已还回 `next-turn`，若接着起会让同一批消息
//!    反复被否决）；`turn/end{error}` / `{aborted}` 同样停驱动，`{completed}` / `{max-tokens}` 在
//!    队列还有活时接下一个 turn（`begin_next_turn`，唯一换令牌处）。
//!
//! **时间**：`chunk.time` 与 `RequestFinishPayload.start_time / end_time` 读注入的时钟
//! （[LoopServices::clock]），不读系统时钟（§11）。

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use cordis_core::{Context, LocalBoxFuture};
use serde_json::{Map as JsonObject, Value as JsonValue};

use crate::agent::events::{
    agent_events, AgentEvents, PreStepPayload, PreStepTerminal, RequestPayload, RequestTerminal,
};
use crate::agent::face::{Agent, AgentFace};
use crate::agent::model_selection::AgentModel;
use crate::agent::registry::{AgentFactory, AgentHandle, AgentRegistry, AgentStartRequest};
use crate::agent::values::{
    AgentCancelCause, AgentFailure, AgentInbox, AgentMaintenance, AgentOptions, AgentStatus,
    AssistantStreamFrame, InboxTarget, LiveOptions, ModelSelection, PreStepDecision,
    RequestFinishAction, RequestFinishPayload, RetryRequest, SessionStartSource, StreamEndOutcome,
};
use crate::agent_loop::assistant_stream::{
    assistant_attempt_input, attempt_id, AttemptSettlement, AttemptSink, FrameEmitter,
};
use crate::agent_loop::hardening::LoopServices;
use crate::agent_loop::inbox::LoopInbox;
use crate::agent_loop::runtime_context;
use crate::agent_loop::values::aborted_turn_end_reason;
use crate::agent_loop::wake::{DriverLoop, LoopControl, LoopControlConfig};
use crate::cancel::CancelToken;
use crate::error::{DshError, ErrorCode};
use crate::llm::chunk::FinishReason;
use crate::llm::failure::LlmFailure;
use crate::llm::request::{GenerateRequest, RequestMessage};
use crate::scope::{scope_of, ScopeKey};
use crate::session::{
    AssistantMessageEvent, CoreEvent, DeveloperMessageEvent, EventInput, EventPayload,
    RequestContextEvent, RequestHeaderEvent, RequestHeaderReason, SessionEvent, SessionSeq,
    StepEndEvent, StepStartEvent, SurfaceIntent, SystemMessageEvent, TurnEndEvent, TurnEndReason,
    TurnStartEvent,
};
use crate::session_data::OpenMode;
use crate::session_store::Session;
use crate::system_prompt::context::AssembleContext;
use crate::system_prompt::values::PromptAssembly;
use crate::tools::batch::{BatchLog, ToolBatchInput};
use crate::tools::definition::project_tool_schema;
use crate::tools::execution::StepDeclarations;
use crate::values::{
    AdapterDefaults, CallConfig, ContentBlock, EpochHeader, Message, MessageId, MessageRole,
    MessageSource, TokenUsage, ToolAdditionBlock, ToolCallBlock, ToolRemovalBlock, ToolSchema,
    UserMessage,
};

// ---- 工厂（§7.1 的创建序）----

/// 默认驱动的创建工厂（`AgentFactory` 的实现；§6.14 的「换 driver = 换工厂」）。
pub struct ReactLoopFactory {
    services: Rc<LoopServices>,
}

impl std::fmt::Debug for ReactLoopFactory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReactLoopFactory")
            .field("has_spawner", &self.services.spawner.is_some())
            .finish_non_exhaustive()
    }
}

impl ReactLoopFactory {
    /// 用一组服务造工厂（服务从 `ctx` 取，由硬化插件建好）。
    #[must_use]
    pub fn new(services: Rc<LoopServices>) -> Self {
        ReactLoopFactory { services }
    }
}

impl AgentFactory for ReactLoopFactory {
    fn start(
        &self,
        owner_ctx: Context,
        request: AgentStartRequest,
    ) -> LocalBoxFuture<'static, Result<AgentHandle, DshError>> {
        let services = Rc::clone(&self.services);
        Box::pin(async move {
            let (session_id, meta, start, given_data, source, mode) = match request {
                AgentStartRequest::Create {
                    session_id,
                    meta,
                    start,
                } => (
                    session_id,
                    meta,
                    start,
                    None,
                    SessionStartSource::Startup,
                    crate::session::ConstructionMode::Create,
                ),
                AgentStartRequest::Data { data, start } => (
                    data.header().id.clone(),
                    None,
                    start,
                    Some(data),
                    SessionStartSource::Startup,
                    crate::session::ConstructionMode::Create,
                ),
                AgentStartRequest::Resume { session_id, start } => (
                    session_id,
                    None,
                    start,
                    None,
                    SessionStartSource::Resume,
                    crate::session::ConstructionMode::Restore,
                ),
            };
            // ① 取数据：create ⇒ sessionData.create；resume ⇒ open(write)；data ⇒ 调用方给的。
            let data = match given_data {
                Some(data) => data,
                None => match source {
                    SessionStartSource::Resume => {
                        services.data.open(&session_id, OpenMode::Write).await?
                    }
                    _ => services.data.create(&session_id, meta).await?,
                },
            };
            let keep_data = Rc::clone(&data);
            // ② 备会话。
            let session = services.sessions.prepare(Rc::clone(&data), mode)?;
            // ③ 作用域子 Context + 驱动器（未公告）。
            let scope_key = ScopeKey::new();
            let scope = crate::scope::create_scope(
                &owner_ctx,
                scope_key,
                &crate::scope::CreateScopeOptions::default(),
            )
            .map_err(|err| {
                DshError::new(
                    ErrorCode::DataUnavailable,
                    format!("agent \"{session_id}\": cannot create the agent scope: {err}"),
                )
            })?;
            let agent_ctx = scope.ctx().clone();
            let options = start
                .agent_options
                .clone()
                .unwrap_or_else(|| LiveOptions::constant(AgentOptions::default()));
            let inbox = LoopInbox::new(
                services.projections.inbox_reader(&session),
                Rc::clone(&session),
                Rc::clone(services.registry.events()),
            );
            let model = AgentModel::new(
                services.projections.model_selection_reader(&session),
                Rc::clone(&session),
                options.clone(),
            );
            let core = Rc::new(DriverCore {
                session: Rc::clone(&session),
                ctx: agent_ctx.clone(),
                scope: scope_of(&agent_ctx),
                options: options.clone(),
                model: model.clone(),
                inbox: Rc::clone(&inbox),
                registry: Rc::clone(&services.registry),
                services: Rc::clone(&services),
                agent: RefCell::new(None),
                attempt_ordinal: Cell::new(0),
                header_written: Cell::new(false),
            });
            let control = LoopControl::new(LoopControlConfig {
                agent_id: session.id().clone(),
                registry: Rc::clone(&services.registry),
                inbox: Rc::clone(&inbox),
                spawner: services.spawner.clone(),
                kick: driver_loop(Rc::clone(&core)),
                last_turn: services.registry.turn_boundary_of(&session).last_turn,
                logger: services.logger.clone(),
            });
            let agent: Agent = Rc::new(ReactLoopAgent {
                control: Rc::clone(&control),
                ctx: agent_ctx.clone(),
                options: options.clone(),
                model,
                inbox: Rc::clone(&inbox),
                session: Rc::clone(&session),
                registry: Rc::clone(&services.registry),
            });
            // 造出 Agent 之后的两处必需接线：inbox 的通知 + 事件派发器的句柄。
            inbox.attach_agent(&agent);
            *core.agent.borrow_mut() = Some(Rc::clone(&agent));
            // ④ 进 SessionStore → 公告 session/created → 恢复中断 claim（在 agent/created 之前）。
            let entered = services.sessions.enter(Rc::clone(&session))?;
            if let Err(err) = services.sessions.announce(&session) {
                entered.detach();
                let _ = keep_data.close().await;
                return Err(err);
            }
            inbox.restore_interrupted();
            // ⑤ setup → 可选 commit（任何一步失败都回滚：逆序拆解 + 原错上抛 + 队列不跑）。
            let setup_outcome = match &start.setup {
                Some(setup) => setup(&agent_ctx, &agent).await,
                None => Ok(None),
            };
            let commit_outcome = match setup_outcome {
                Ok(commit) => match commit {
                    Some(commit) => commit.commit(),
                    None => Ok(()),
                },
                Err(err) => Err(err),
            };
            if let Err(err) = commit_outcome {
                rollback(&control, &detach_none(), &entered).await;
                let _ = keep_data.close().await;
                return Err(err);
            }
            // ⑥ 进 AgentRegistry → serial agent/created（source = startup | resume）。
            let detach = services.registry.enter(Rc::clone(&agent))?;
            if let Err(err) = services
                .registry
                .announce(&agent, source, start.cancel.clone())
                .await
            {
                detach.detach();
                entered.detach();
                let _ = keep_data.close().await;
                return Err(err);
            }
            // ⑦ 放行队列（ready）；返回句柄。队列的唤醒由 followup / steer / wake 触发，不在创建期跑。
            let teardown = {
                let control = Rc::clone(&control);
                let core = Rc::clone(&core);
                let services = Rc::clone(&services);
                let id = session.id().clone();
                move || -> LocalBoxFuture<'static, Result<(), DshError>> {
                    Box::pin(async move {
                        // 已就绪那支的拆解序（`agent_loop` 模块分工表）：关起驱动的门 + cancel(disposed)，
                        // 等在跑活动收敛，再摘会话 / 释放作用域、断掉 agent 的强引用环。
                        control.end_lifetime();
                        control.when_idle().await;
                        *core.agent.borrow_mut() = None;
                        detach.detach();
                        entered.detach();
                        services.system_prompt.forget_session(&id);
                        keep_data.close().await
                    })
                }
            };
            let handle = AgentHandle::new(Rc::clone(&agent), teardown);
            services.registry.track_handle(&handle);
            Ok(handle)
        })
    }
}

/// 建不出 `DetachFn` 时的空位（setup 失败的回滚路径用：这时还没进 AgentRegistry）。
fn detach_none() -> Option<crate::agent::DetachFn> {
    None
}

/// setup / commit 失败的回滚（逆序：已公告的会话摘掉；未就绪那支的取消是 `cancel(disposed, keep=true)`）。
async fn rollback(
    control: &Rc<LoopControl>,
    _detach: &Option<crate::agent::DetachFn>,
    entered: &crate::session_store::Entered,
) {
    control.cancel(AgentCancelCause::Disposed, true);
    control.when_idle().await;
    entered.detach();
}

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
    /// 尝试序数（`attempt id` 的 `<n>` 与流的 `revision` 共用；整生命期单调）。
    attempt_ordinal: Cell<u64>,
    /// 本生命期写过 `request/header` 没有（`resume` 路径判 `resume` 用）。
    header_written: Cell<bool>,
}

impl DriverCore {
    /// 这个 Agent 的融合派发器（没绑句柄 ⇒ `None`；拆解后也拿不到）。
    fn events(&self) -> Option<AgentEvents> {
        let agent = self.agent.borrow();
        agent
            .as_ref()
            .map(|agent| agent_events(self.registry.events(), agent))
    }

    /// 下一个尝试 id 与它的 revision（整生命期单调）。
    fn next_attempt(&self) -> (String, u64) {
        let ordinal = self.attempt_ordinal.get() + 1;
        self.attempt_ordinal.set(ordinal);
        (attempt_id(self.session.id().as_str(), ordinal), ordinal)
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

/// 默认驱动的 Agent（`AgentFace` 的 15 个方法：方法面全部委派到产品侧件，本文件只写 turn / step）。
pub struct ReactLoopAgent {
    control: Rc<LoopControl>,
    ctx: Context,
    options: LiveOptions,
    model: AgentModel,
    inbox: Rc<LoopInbox>,
    session: Rc<Session>,
    registry: Rc<AgentRegistry>,
}

impl std::fmt::Debug for ReactLoopAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReactLoopAgent")
            .field("id", &self.session.id())
            .field("control", &self.control)
            .finish_non_exhaustive()
    }
}

impl AgentFace for ReactLoopAgent {
    fn id(&self) -> crate::session::SessionId {
        self.session.id().clone()
    }

    fn session(&self) -> Rc<Session> {
        Rc::clone(&self.session)
    }

    fn options(&self) -> AgentOptions {
        self.options.read()
    }

    fn model(&self) -> AgentModel {
        self.model.clone()
    }

    fn inbox(&self) -> Rc<dyn AgentInbox> {
        Rc::clone(&self.inbox) as Rc<dyn AgentInbox>
    }

    fn status(&self) -> AgentStatus {
        self.registry.status_of(self.session.id())
    }

    fn ctx(&self) -> &Context {
        &self.ctx
    }

    fn followup(&self, message: UserMessage) {
        self.control.followup(message);
    }

    fn steer(&self, message: UserMessage) {
        self.control.steer(message);
    }

    fn inject(&self, message: UserMessage) {
        self.control.inject(message);
    }

    fn send(&self, message: UserMessage, target: InboxTarget, wakeup: bool) {
        self.control.send(message, target, wakeup);
    }

    fn wake(&self) {
        self.control.wake();
    }

    fn cancel(&self, cause: AgentCancelCause, keep_inbox: bool) {
        self.control.cancel(cause, keep_inbox);
    }

    fn when_idle(&self) -> LocalBoxFuture<'static, ()> {
        self.control.when_idle()
    }

    fn run_maintenance(
        &self,
        task: AgentMaintenance,
    ) -> LocalBoxFuture<'static, Result<(), DshError>> {
        self.control.run_maintenance(task)
    }
}

// ---- kick：turn / step 主循环 ----

/// 一个 turn 的结算面（`turn/end.reason` 的五种取值，§4.4 第 8 条）。
enum TurnOutcome {
    /// `completed` / `max-tokens`（`max_tokens` 粘性：后续 completed 不降级）。
    Completed {
        /// 这个 turn 里有没有哪一步以 `max-tokens` 结束。
        max_tokens: bool,
    },
    /// `agent/pre-step` 否决（`turn/end{blocked}`）。
    Blocked,
    /// `turn/end{completed}` 但**这一步没干活**（首步空批次）：认领已还回队列，**不接下一个 turn**
    /// —— 否则同一批消息会被反复认领、反复空转（不变量 I15 的「不丢活」由下一次唤醒接上）。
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
                    // 否决 / 空转 / 失败 / 取消都停在原地：认领已还回队列（有活时下一次唤醒再跑）。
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

/// 一次 turn：循环 step 直到结算（`completed` / `max-tokens` / `blocked` / `error` / `aborted`）。
async fn run_turn(
    core: &Rc<DriverCore>,
    control: &Rc<LoopControl>,
    turn: u64,
    token: CancelToken,
) -> TurnOutcome {
    let mut step = 0u64;
    let mut first_step = true;
    let mut max_tokens = false;
    loop {
        step += 1;
        // ---- 1..5：准入（§6.7 的第 1–5 步）----
        let target = if first_step {
            InboxTarget::NextTurn
        } else {
            InboxTarget::NextStep
        };
        let claimed = core.inbox.claim(target, turn);
        if token.is_cancelled() {
            core.inbox.return_claims();
            return abort(control);
        }
        // 2. selection = model.current()（没有 ⇒ 抛 `has no provider/model`）。
        let selection = match core.model.current() {
            Ok(Some(selection)) => selection,
            Ok(None) => {
                core.inbox.return_claims();
                let failure = AgentFailure::unknown(format!(
                    "agent \"{}\" has no provider/model: agent options, model/selection and any recorded request header are all empty",
                    core.session.id()
                ));
                core.emit_error(turn, step, failure.clone());
                return TurnOutcome::Error(failure);
            }
            Err(err) => {
                core.inbox.return_claims();
                let failure = AgentFailure::unknown(error_text(&err));
                core.emit_error(turn, step, failure.clone());
                return TurnOutcome::Error(failure);
            }
        };
        // 3. 逐步声明：只捕获一次（重试不重捕）。
        let declarations = match core.services.tools.get_all(core.scope.as_ref()) {
            Ok(entries) => Rc::new(StepDeclarations::new(entries)),
            Err(fault) => {
                core.inbox.return_claims();
                let failure =
                    AgentFailure::unknown(format!("cannot read the tool registry: {fault}"));
                core.emit_error(turn, step, failure.clone());
                return TurnOutcome::Error(failure);
            }
        };
        // 4. 装配（AssembleContext 只有 session / scope / cancel + 两个扩展）。
        let assemble_ctx = assemble_context(core, &token, &selection, &declarations);
        let assembly = match core.services.system_prompt.assemble(&assemble_ctx) {
            Ok(assembly) => assembly,
            Err(fault) => {
                core.inbox.return_claims();
                let failure =
                    AgentFailure::unknown(format!("system prompt assembly failed: {fault}"));
                core.emit_error(turn, step, failure.clone());
                return TurnOutcome::Error(failure);
            }
        };
        // 5. `agent/pre-step` 瀑布；链尾默认 = enter(claimed + runtime-context 快照)。
        let snapshot = match runtime_context::sections_of(&assembly) {
            Ok(sections) => match runtime_context::snapshot_message(&sections) {
                Ok(message) => message,
                Err(err) => {
                    core.inbox.return_claims();
                    let failure = AgentFailure::unknown(error_text(&err));
                    core.emit_error(turn, step, failure.clone());
                    return TurnOutcome::Error(failure);
                }
            },
            Err(err) => {
                core.inbox.return_claims();
                let failure = AgentFailure::unknown(error_text(&err));
                core.emit_error(turn, step, failure.clone());
                return TurnOutcome::Error(failure);
            }
        };
        let decision = {
            let Some(events) = core.events() else {
                return TurnOutcome::Error(AgentFailure::unknown("the agent handle is not bound"));
            };
            let terminal = default_pre_step_terminal(snapshot);
            events
                .waterfall_pre_step(
                    claimed,
                    turn,
                    step,
                    token.clone(),
                    selection.clone(),
                    terminal,
                )
                .await
        };
        // 6. 否决 ⇒ blocked；进入且 messages 空且首个 step ⇒ completed（不花模型调用）。
        let (messages, starts_request_series) = match decision {
            PreStepDecision::Reject => {
                core.inbox.return_claims();
                return TurnOutcome::Blocked;
            }
            PreStepDecision::Enter {
                messages,
                starts_request_series,
            } => (messages, starts_request_series),
        };
        if first_step && messages.is_empty() {
            // `enter` 且 messages 空且首个 step ⇒ `turn/end{completed}`，不花模型调用（B20）。
            core.inbox.return_claims();
            return TurnOutcome::Stalled;
        }
        first_step = false;
        // 7 起：step/start（之后任何失败 / 取消都在 finally 里补一条 step/end）。
        if let Err(err) = append_step_start(core, turn, step) {
            core.inbox.return_claims();
            let failure = AgentFailure::unknown(error_text(&err));
            core.emit_error(turn, step, failure.clone());
            return TurnOutcome::Error(failure);
        }
        control.note_step(step);
        let plan = StepPlan {
            turn,
            step,
            token: token.clone(),
            messages,
            starts_request_series,
            declarations: Rc::clone(&declarations),
            selection,
            assembly,
            assemble_ctx,
        };
        let outcome = run_step(core, &plan).await;
        // `step/end` 恒写（I5）：失败与取消也不例外。
        let _ = append_step_end(core, turn, step);
        match outcome {
            StepOutcome::Finished {
                tool_calls,
                concluded,
                max_tokens: step_max_tokens,
            } => {
                if step_max_tokens {
                    max_tokens = true;
                }
                if concluded {
                    return TurnOutcome::Completed { max_tokens };
                }
                if tool_calls {
                    // 工具结果已在日志里：下一步接着问模型（不再走 turn-stopping）。
                    continue;
                }
                // 本轮已结算：只有在 `next-step` 空的时候才问 `agent/turn-stopping`（D-P1-06-16）。
                if core.inbox.next_step().is_empty() {
                    if let Some(events) = core.events() {
                        if let Err(err) = events.serial_turn_stopping(turn, token.clone()).await {
                            core.inbox.return_claims();
                            let failure = AgentFailure::unknown(error_text(&err));
                            core.emit_error(turn, step, failure.clone());
                            return TurnOutcome::Error(failure);
                        }
                    }
                }
                if core.inbox.next_step().is_empty() {
                    return TurnOutcome::Completed { max_tokens };
                }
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
}

/// 取消的 `turn/end.reason`（只抄 `AgentCancelCause` 的字段；找不到 cause 就按 `user` 收场）。
fn abort(control: &Rc<LoopControl>) -> TurnOutcome {
    TurnOutcome::Aborted(
        control
            .activity_cancel_cause()
            .unwrap_or(AgentCancelCause::User),
    )
}

/// 一次 step 的输入（准入阶段的产物）。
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

/// 一步的结算面。
enum StepOutcome {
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

// ---- 一步（§6.7 的 7–11 步 + §6.8 的请求构造 + §6.9 的重来骨架）----

/// 跑一步：`agent/request` → `prepare_call` → `system_updates` → 用户批量 → 请求头 → 推流 →
/// `agent/request-finish` → `assistant/message` → 工具批。**`step/start` 与 `step/end` 由调用方写。**
async fn run_step(core: &Rc<DriverCore>, plan: &StepPlan) -> StepOutcome {
    let services = Rc::clone(&core.services);
    let token = plan.token.clone();
    let Some(events) = core.events() else {
        return StepOutcome::Failed(AgentFailure::unknown("the agent handle is not bound"));
    };
    // 7. seed = 已记录的 controls ∪ 这一步的选择；`agent/request` 只许改 controls。
    let seed = match seed_config(core, &plan.selection) {
        Ok(seed) => seed,
        Err(err) => return StepOutcome::Failed(AgentFailure::unknown(error_text(&err))),
    };
    let requested = {
        let seed_for_terminal = seed.clone();
        let terminal: RequestTerminal = Rc::new(move |_payload: &RequestPayload| {
            let config = seed_for_terminal.clone();
            Box::pin(async move { config })
        });
        events
            .waterfall_request(plan.turn, plan.step, token.clone(), terminal)
            .await
    };
    if requested.provider != seed.provider
        || requested.model != seed.model
        || requested.reasoning_effort != seed.reasoning_effort
    {
        return StepOutcome::Failed(AgentFailure::unknown(format!(
            "agent/request may only change call controls (provider/model/reasoningEffort changed from {}/{}/{:?} to {}/{}/{:?})",
            seed.provider, seed.model, seed.reasoning_effort, requested.provider, requested.model, requested.reasoning_effort
        )));
    }
    // `prepare_call`：`NO_ADAPTER` 允许（config = seed，中间件可能接手）。
    let (prepared, config, adapter_defaults, retry_policy) =
        match services
            .llm
            .prepare_call(&requested.provider, &requested.model, &requested)
        {
            Ok(prepared) => {
                let config = prepared.config().clone();
                let defaults = prepared.adapter_defaults().clone();
                let policy = Rc::new(prepared.retry_policy().clone());
                (Some(prepared), config, defaults, Some(policy))
            }
            Err(err) if err.code().as_str() == "NO_ADAPTER" => {
                (None, requested.clone(), AdapterDefaults::default(), None)
            }
            Err(err) => return StepOutcome::Failed(llm_failure(&err.failure)),
        };
    let mut attempt_no = 0u64;
    loop {
        attempt_no += 1;
        if token.is_cancelled() {
            return StepOutcome::Aborted;
        }
        // 8. `system_updates(retry = !first_attempt)` 的每条 ⇒ 写 `system/message`（带它给的 intent）。
        let assembly_now = if attempt_no == 1 {
            plan.assembly.clone()
        } else {
            services
                .system_prompt
                .refresh_context(&plan.assembly, &plan.assemble_ctx)
        };
        let updates = match services
            .system_prompt
            .system_updates(&assembly_now, attempt_no > 1)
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
        if attempt_no == 1 {
            // 9. 用户批量（首尝试写 decision.messages；`runtime-context` 源的就地替换成新一轮快照）。
            if let Err(err) = write_user_batch(core, &plan.messages) {
                return StepOutcome::Failed(AgentFailure::unknown(error_text(&err)));
            }
            // 10. `request/header`（四路径）+ `developer/message`（工具增删）+ `request/context`。
            if let Err(err) = write_request_events(core, plan, &config, &adapter_defaults) {
                return StepOutcome::Failed(AgentFailure::unknown(error_text(&err)));
            }
        }
        if token.is_cancelled() {
            return StepOutcome::Aborted;
        }
        // 冻结请求：`header.config + derive_messages() + tool_history() + sessionId + cancel`。
        let request = match build_request(core, &config, &plan.declarations, &token) {
            Ok(request) => request,
            Err(err) => return StepOutcome::Failed(AgentFailure::unknown(error_text(&err))),
        };
        // 11. 推流（一次尝试）：start 帧 → chunk 帧 → 结算。
        let (id, revision) = core.next_attempt();
        let emit: FrameEmitter = {
            let core = Rc::clone(core);
            Rc::new(move |frame| core.emit_frame(frame))
        };
        let mut sink = AttemptSink::new(id.clone(), revision, Rc::clone(&services.clock), emit);
        sink.emit_start(plan.turn, plan.step);
        let start_time = (services.clock).now_ms();
        let dispatched = if attempt_no == 1 {
            match &prepared {
                // `PreparedCall` 是一次性的：第一次走它，重试走 `llm.stream`（同一份 config）。
                Some(prepared) => prepared.stream(&request, &mut sink),
                None => services.llm.stream(&request, &mut sink),
            }
        } else {
            services.llm.stream(&request, &mut sink)
        };
        let end_time = (services.clock).now_ms().max(start_time);
        // 取消压过推流：已出的正文落一条 `assistant/message{interrupted}`，一段都没出落 `assistant/attempt`。
        if token.is_cancelled() {
            match settle_interrupted(core, plan, &sink, &config) {
                Ok(outcome) => sink.emit_end(outcome),
                Err(err) => {
                    sink.emit_end(StreamEndOutcome::Abandoned);
                    return StepOutcome::Failed(AgentFailure::unknown(error_text(&err)));
                }
            }
            return StepOutcome::Aborted;
        }
        let (finish, failure, usage) = match dispatched {
            Ok(()) => match sink.failure() {
                Some(failure) => (
                    FinishReason::Error {
                        failure: failure.clone(),
                    },
                    Some(failure),
                    sink.usage(),
                ),
                None => (sink.finish(), None, sink.usage()),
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
        // `agent/request-finish` 瀑布（链尾默认 `None` = 不重试）。
        let action = {
            let agent = core.agent.borrow().clone();
            match agent {
                Some(agent) => {
                    let payload = RequestFinishPayload {
                        agent,
                        turn: plan.turn,
                        step: plan.step,
                        attempt_id: id.clone(),
                        config: config.clone(),
                        reason: finish.clone(),
                        usage: usage.clone(),
                        start_time,
                        end_time,
                        retry_policy: retry_policy.clone(),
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
            // §6.9 第 1 步：还没结算就补 `assistant/attempt`（把丢弃的那次落下来）。
            let records = sink.compact_records();
            match assistant_attempt_input(plan.turn, plan.step, records)
                .and_then(|input| core.session.append(input))
            {
                Ok(event) => {
                    let settlement = AttemptSettlement::Committed {
                        event_type: "assistant/attempt".to_string(),
                        seq: event.seq,
                    };
                    sink.emit_end(settlement.outcome());
                }
                Err(err) => {
                    sink.emit_end(StreamEndOutcome::Abandoned);
                    return StepOutcome::Failed(AgentFailure::unknown(error_text(&err)));
                }
            }
            // 第 2 步：取消检查。
            if token.is_cancelled() {
                return StepOutcome::Aborted;
            }
            // 第 3 步：`before_resend`（带取消令牌；失败则这一 turn 失败）。
            if let Some(before_resend) = before_resend {
                if let Err(err) = before_resend(token.clone()).await {
                    return StepOutcome::Failed(AgentFailure::unknown(error_text(&err)));
                }
            }
            // 第 4 步：取消检查。
            if token.is_cancelled() {
                return StepOutcome::Aborted;
            }
            // 第 5 步：回到推流（不重装配、不重跑 pre-step、不重准入）。
            continue;
        }
        // 默认路：失败（error / aborted）⇒ 这一 turn 以该失败结束。
        if let Some(failure) = failure {
            sink.emit_end(StreamEndOutcome::Abandoned);
            if matches!(finish, FinishReason::Aborted { .. }) {
                return StepOutcome::Aborted;
            }
            return StepOutcome::Failed(llm_failure(&failure));
        }
        // 其余 ⇒ 记 `assistant/message`。
        let message = match sink.message(&config.provider, &config.model) {
            Ok(message) => message,
            Err(err) => {
                sink.emit_end(StreamEndOutcome::Abandoned);
                return StepOutcome::Failed(llm_failure(&err.failure));
            }
        };
        let records = sink.compact_records();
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
                sink.emit_end(settlement.outcome());
            }
            Err(err) => {
                sink.emit_end(StreamEndOutcome::Abandoned);
                return StepOutcome::Failed(AgentFailure::unknown(error_text(&err)));
            }
        }
        let max_tokens = matches!(finish, FinishReason::MaxTokens { .. });
        let tool_calls: Vec<ToolCallBlock> = message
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
                max_tokens,
            };
        }
        // 工具批（批自己落 `tool/call` 与 `tool/result`；本单元不重复补，D-P1-06-17）。
        // `maxParallelToolCalls` 是活取值：每批读一次（P1-05 的批本期顺序执行，参数只做传递）。
        let _max_parallel = (services.max_parallel_tool_calls)();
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
                    max_tokens,
                };
            }
            Err(fault) => {
                return StepOutcome::Failed(AgentFailure::unknown(format!(
                    "tool batch failed: {fault}"
                )))
            }
        }
    }
}

// ---- 构造与落盘辅助 ----

/// 一次装配的上下文：会话 / 作用域 / 取消 + 两个扩展（`ModelSelection` 与 `StepDeclarations`）。
fn assemble_context(
    core: &Rc<DriverCore>,
    token: &CancelToken,
    selection: &ModelSelection,
    declarations: &Rc<StepDeclarations>,
) -> AssembleContext {
    let mut context = AssembleContext::new().with_session(Rc::clone(&core.session));
    if let Some(scope) = &core.scope {
        context = context.with_scope(scope.clone());
    }
    context
        .with_cancel(token.clone())
        .with_extension::<ModelSelection>(Rc::new(selection.clone()))
        .with_extension::<StepDeclarations>(Rc::clone(declarations))
}

/// `agent/pre-step` 的链尾默认：`enter(claimed + runtime-context 快照)`（§6.7 第 5 步）。
fn default_pre_step_terminal(snapshot: UserMessage) -> PreStepTerminal {
    Rc::new(move |payload: &PreStepPayload| {
        let mut messages = payload.messages.clone();
        messages.push(snapshot.clone());
        Box::pin(async move { PreStepDecision::enter(messages) })
    })
}

/// 追加一条事件（表面意图由调用方给：表面类型必有、非表面类型必无）。
fn append_event(
    core: &Rc<DriverCore>,
    payload: EventPayload,
    surface: Option<SurfaceIntent>,
) -> Result<Rc<SessionEvent>, DshError> {
    core.session.append(EventInput::new(payload, surface)?)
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

/// 用户批量（§6.7 第 9 步）：首尝试才写；`runtime-context` 源的**就地替换**成新一轮快照（I12 无变化不写）。
fn write_user_batch(core: &Rc<DriverCore>, messages: &[UserMessage]) -> Result<(), DshError> {
    for message in messages {
        if runtime_context::is_snapshot(message) {
            write_snapshot(core, message)?;
        } else {
            append_event(
                core,
                EventPayload::Core(CoreEvent::UserMessage(message.clone())),
                Some(SurfaceIntent::append()),
            )?;
        }
    }
    Ok(())
}

/// 一条 runtime-context 快照的写：没有上一份 ⇒ `append`；上一份有变化 ⇒ 就地替换（`replace`）；
/// 没有实际变化 ⇒ 不写（I12）。
fn write_snapshot(core: &Rc<DriverCore>, message: &UserMessage) -> Result<(), DshError> {
    let next = runtime_context::sections_of_message(message).unwrap_or_default();
    match runtime_context::previous_snapshot(&core.session) {
        None => {
            if next.is_empty() {
                return Ok(());
            }
            append_event(
                core,
                EventPayload::Core(CoreEvent::UserMessage(message.clone())),
                Some(SurfaceIntent::append()),
            )?;
            Ok(())
        }
        Some((seq, previous)) => {
            if !runtime_context::sections_changed(&previous, &next) {
                return Ok(());
            }
            let intent = SurfaceIntent::replace(seq, seq, vec![seq]);
            append_event(
                core,
                EventPayload::Core(CoreEvent::UserMessage(message.clone())),
                Some(intent),
            )?;
            Ok(())
        }
    }
}

/// 一份 `CallConfig` 的 seed（§6.8）：已记录的 controls（从 `session.request_header()` 读，不是投影）
/// ∪ 这一步的选择；去掉适配器默认过的 `reasoningEffort` / `maxTokens`，其余控制项保留。
fn seed_config(core: &Rc<DriverCore>, selection: &ModelSelection) -> Result<CallConfig, DshError> {
    let options = core.options.read();
    let mut config = CallConfig {
        provider: selection.provider().to_string(),
        model: selection.model().to_string(),
        reasoning_effort: selection.reasoning_effort().map(str::to_owned),
        temperature: None,
        max_tokens: None,
        stop: None,
        extra: JsonObject::new(),
    };
    if let Some(previous) = core.session.request_header()? {
        let defaults = previous.adapter_defaults.clone().unwrap_or_default();
        config.temperature = previous.config.temperature.clone();
        config.stop = previous.config.stop.clone();
        if defaults.reasoning_effort != Some(true) {
            config.reasoning_effort = selection
                .reasoning_effort()
                .map(str::to_owned)
                .or_else(|| previous.config.reasoning_effort.clone());
        }
        if defaults.max_tokens != Some(true) {
            config.max_tokens = previous.config.max_tokens.clone();
        }
    }
    if config.max_tokens.is_none() {
        if let Some(max_tokens) = options.max_tokens {
            config.max_tokens = Some(JsonValue::from(u64::from(max_tokens)));
        }
    }
    Ok(config)
}

/// 逐步声明的模型可见投影（`StepDeclarations.declarations()`；非空才带）。
fn tool_schemas(declarations: &StepDeclarations) -> Vec<ToolSchema> {
    declarations
        .declarations()
        .iter()
        .map(|definition| project_tool_schema(definition))
        .collect()
}

/// 日志里最后一条 `request/header` 的 seq（`developer/message.headerSeq` 的回退来源）。
fn last_header_seq(core: &Rc<DriverCore>) -> Option<SessionSeq> {
    core.session
        .own_events()
        .iter()
        .rev()
        .find(|event| event.type_name() == "request/header")
        .map(|event| event.seq)
}

/// `request/header`（四路径）+ `developer/message`（工具增删）+ `request/context`（四项之一变了才写）。
fn write_request_events(
    core: &Rc<DriverCore>,
    plan: &StepPlan,
    config: &CallConfig,
    adapter_defaults: &AdapterDefaults,
) -> Result<(), DshError> {
    let schemas = tool_schemas(&plan.declarations);
    let previous = core.session.request_header()?;
    let header = EpochHeader {
        config: config.clone(),
        adapter_defaults: Some(adapter_defaults.clone()).filter(|defaults| !defaults.is_empty()),
        tools: (!schemas.is_empty()).then(|| schemas.clone()),
        extra: JsonObject::new(),
    }
    .canonical();
    let changed = previous
        .as_ref()
        .is_some_and(|previous| !header.equals(previous));
    let reason = match &previous {
        None => Some(RequestHeaderReason::Initial),
        Some(_) if !core.header_written.get() => Some(RequestHeaderReason::Resume),
        Some(_) if changed => Some(RequestHeaderReason::Change),
        Some(_) if plan.starts_request_series => Some(RequestHeaderReason::Series),
        Some(_) => None,
    };
    let mut written = None;
    if let Some(reason) = reason {
        let event = append_event(
            core,
            EventPayload::Core(CoreEvent::RequestHeader(RequestHeaderEvent {
                header,
                reason,
                starts_series: plan.starts_request_series.then_some(true),
                extra: JsonObject::new(),
            })),
            None,
        )?;
        written = Some(event.seq);
        core.header_written.set(true);
    }
    // `developer/message`：工具增删各一条（`headerSeq` 只在有新增时出现，指向更早的请求头）。
    let previous_names: Vec<String> = previous
        .as_ref()
        .and_then(|header| header.tools.as_ref())
        .map(|tools| tools.iter().map(|tool| tool.name.clone()).collect())
        .unwrap_or_default();
    let next_names: Vec<String> = schemas.iter().map(|schema| schema.name.clone()).collect();
    let added: Vec<String> = next_names
        .iter()
        .filter(|name| !previous_names.contains(name))
        .cloned()
        .collect();
    let removed: Vec<String> = previous_names
        .iter()
        .filter(|name| !next_names.contains(name))
        .cloned()
        .collect();
    if !added.is_empty() || !removed.is_empty() {
        let mut blocks = Vec::new();
        for name in &added {
            blocks.push(ContentBlock::ToolAddition(ToolAdditionBlock {
                tool_name: name.clone(),
                extra: JsonObject::new(),
            }));
        }
        for name in &removed {
            blocks.push(ContentBlock::ToolRemoval(ToolRemovalBlock {
                tool_name: name.clone(),
                extra: JsonObject::new(),
            }));
        }
        let header_seq =
            if added.is_empty() {
                None
            } else {
                match written.or_else(|| last_header_seq(core)) {
                    Some(seq) => Some(seq),
                    None => return Err(DshError::new(
                        ErrorCode::DeveloperHeader,
                        "developer/message with tool additions requires an earlier request/header",
                    )),
                }
            };
        let message = Message {
            id: MessageId::new(format!("developer-tools-{}-{}", plan.turn, plan.step))?,
            role: MessageRole::Developer,
            content: blocks,
            source: MessageSource::of_kind("developer-tools")?,
            tool_call_id: None,
            is_error: None,
            extra: JsonObject::new(),
        };
        append_event(
            core,
            EventPayload::Core(CoreEvent::DeveloperMessage(DeveloperMessageEvent {
                turn: plan.turn,
                step: plan.step,
                message,
                header_seq,
                extra: JsonObject::new(),
            })),
            Some(SurfaceIntent::append()),
        )?;
    }
    // `request/context`：只在 provider / model / contextWindow / systemPromptUpdate 变了时写。
    let resolved = core
        .services
        .llm
        .resolve_model(&config.provider, &config.model)
        .ok();
    let payload = RequestContextEvent {
        provider: config.provider.clone(),
        model: config.model.clone(),
        context_window: resolved
            .as_ref()
            .and_then(|info| info.context_window)
            .map(JsonValue::from),
        system_prompt_update: resolved
            .as_ref()
            .and_then(|info| info.system_prompt_update.clone()),
        extra: JsonObject::new(),
    };
    let unchanged = core.session.request_context()?.is_some_and(|previous| {
        previous.provider == payload.provider
            && previous.model == payload.model
            && previous.context_window == payload.context_window
            && previous.system_prompt_update == payload.system_prompt_update
    });
    if !unchanged {
        append_event(
            core,
            EventPayload::Core(CoreEvent::RequestContext(payload)),
            None,
        )?;
    }
    Ok(())
}

/// 冻结请求（§6.8 末行）：`header.config + derive_messages() + tool_history() + sessionId + cancel`。
fn build_request(
    core: &Rc<DriverCore>,
    config: &CallConfig,
    declarations: &StepDeclarations,
    cancel: &CancelToken,
) -> Result<GenerateRequest, DshError> {
    let derived = core.session.derive_messages()?;
    let mut request = GenerateRequest::new(config.provider.clone(), config.model.clone());
    request.messages = derived
        .iter()
        .map(|message| RequestMessage::Message((**message).clone()))
        .collect();
    let schemas = tool_schemas(declarations);
    request.tools = (!schemas.is_empty()).then_some(schemas);
    request.reasoning_effort = config.reasoning_effort.clone();
    request.temperature = config.temperature.as_ref().and_then(JsonValue::as_f64);
    request.max_tokens = config.max_tokens.as_ref().and_then(JsonValue::as_u64);
    request.stop = config.stop.clone();
    request.session_id = Some(core.session.id().clone());
    request.cancel = Some(cancel.clone());
    Ok(request)
}

/// 取消压过推流时的结算（§7.3）：已出的正文落 `assistant/message{interrupted}`，一段都没出落
/// `assistant/attempt`。
fn settle_interrupted(
    core: &Rc<DriverCore>,
    plan: &StepPlan,
    sink: &AttemptSink,
    config: &CallConfig,
) -> Result<crate::agent::values::StreamEndOutcome, DshError> {
    let records = sink.compact_records();
    let blocks = sink.interrupted_blocks();
    let usage = sink.usage();
    if blocks.is_empty() {
        let event = core
            .session
            .append(assistant_attempt_input(plan.turn, plan.step, records)?)?;
        let settlement = AttemptSettlement::Committed {
            event_type: "assistant/attempt".to_string(),
            seq: event.seq,
        };
        return Ok(settlement.outcome());
    }
    let mut fields = JsonObject::new();
    fields.insert(
        "provider".to_string(),
        JsonValue::String(config.provider.clone()),
    );
    fields.insert("model".to_string(), JsonValue::String(config.model.clone()));
    let message = Message {
        id: MessageId::new(format!("assistant-interrupted-{}", sink.revision()))?,
        role: MessageRole::Assistant,
        content: blocks,
        source: MessageSource::new("model", fields)?,
        tool_call_id: None,
        is_error: None,
        extra: JsonObject::new(),
    };
    let seq = append_assistant_message(
        core,
        plan.turn,
        plan.step,
        message,
        records,
        usage,
        Some(true),
    )?;
    let settlement = AttemptSettlement::Committed {
        event_type: "assistant/message".to_string(),
        seq,
    };
    Ok(settlement.outcome())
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
