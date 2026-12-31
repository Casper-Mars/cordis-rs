//! 驱动层的硬化面（方案 v1.3 §6.6 / §4.6 末两行 / §6.14 的「建议做」三项）。
//!
//! | 硬化动作 | 出处 | 为什么归这里 |
//! |---|---|---|
//! | 注册四个投影（`turnBoundary` v2 / `inbox` v3 / `modelSelection` v3 / `llmRetry` v1） | §4.6 末两行 | 定义在各自模块（`agent::projection` / `agent_loop::inbox` / `agent::model_selection` / `llm_retry`），**注册**只在 loop 插件在册期间有 |
//! | 挂工厂（[AgentRegistry::set_factory]） | §6.6 / §6.14 | 换 driver = 换工厂；卸载序（先停活句柄、等收敛、再摘工厂）由注册表做 |
//! | 注册 `{{provider}}` / `{{model}}` 两个变量 | §6.6 / §4.6 | 提示词里这两个占位由本单元插值（来源 = 装配时捕获的 `ModelSelection` 扩展） |
//! | 建 [AgentLoop] 服务（`agent_loop`） | §6.6 | 配置（`maxParallelToolCalls` 活取值）+ 注入面 + 时钟 + 执行器端口 |
//!
//! **teardown**：四个投影句柄 / 变量 / 工厂都是 `ctx.effect`（挂在插件 fiber 上）——卸载时自动摘；
//! 工厂的 disposer 自己会**先停全部活句柄、逐个等收敛、再摘工厂槽**（§6.2 / §6.14，注册表里实现）。
//!
//! **`agents` 字段**：本期**只告警不使用**（上游已弃用；给了非空 / 真值就记一条 warn）。
//!
//! **内置重试监听者不在本模块**（§6.6 的初始化清单里那一条归 T4：`plan_retry` 的决策 + `llm/retry`
//! 与 `llm/retry-started` 的落盘 + `RetryWait` 注入端口都在 T4）。本模块只注册 `llmRetry` 投影（键 v1），
//! 驱动已支持 `agent/request-finish` 回 `Retry` 的重来路径（B19 的「重试不重装配」按它判）。
//!
//! **时钟**：注入的 [ToolClock]（缺省 [SystemToolClock]）；`chunk.time` 与
//! `RequestFinishPayload.start_time / end_time` 都读它，**不读系统时钟**（§11）。

use std::cell::Cell;
use std::rc::Rc;

use cordis_core::{Context, CordisError, Inject, LocalBoxFuture, Logger, Plugin};
use serde_json::Value as JsonValue;

use crate::agent::events::{Next, PreStepPayload};
use crate::agent::model_selection::{
    model_selection_projection, model_switch_notice, selection_of_header, ReadModelSelectionState,
};
use crate::agent::projection::turn_boundary_projection;
use crate::agent::values::ModelSelectionProjectionState;
use crate::agent::values::{AgentSpawner, ModelSelection, PreStepDecision, AGENT_SPAWNER};
use crate::agent::{AgentRegistry, AGENTS};
use crate::agent_loop::driver::ReactLoopFactory;
use crate::agent_loop::inbox::{inbox_projection, ReadInboxState};
use crate::agent_loop::values::InboxState;
use crate::llm::service::{LlmRuntime, LLM};
use crate::llm_retry::state::{apply_llm_retry_event, RetryState};
use crate::llm_retry::{LLM_RETRY_PROJECTION_KEY, LLM_RETRY_STATE_VERSION};
use crate::session::{SessionEvent, SessionHeader, SessionId, SessionLogOffset};
use crate::session_data::{SessionDataService, SESSION_DATA};
use crate::session_projection::{ProjectionDefinition, ProjectionHandle, SESSION_PROJECTIONS};
use crate::session_store::{Session, SessionsService, SESSIONS};
use crate::system_prompt::context::AssembleContext;
use crate::system_prompt::service::{SystemPrompt, SYSTEM_PROMPT};
use crate::tools::clock::{SystemToolClock, ToolClock};
use crate::tools::service::{ToolsService, TOOLS};

/// 服务键：`agent_loop`（§6.6）。
pub const AGENT_LOOP: cordis_core::ServiceKey<AgentLoop> =
    cordis_core::ServiceKey::new("agent_loop");
/// 插件名（`agent-loop`）。
pub const AGENT_LOOP_PLUGIN_NAME: &str = "agent-loop";
/// `maxParallelToolCalls` 的缺省值（正整数；§6.6）。
pub const DEFAULT_MAX_PARALLEL_TOOL_CALLS: u32 = 10;
/// `{{provider}}` 变量名。
pub const PROVIDER_VARIABLE: &str = "provider";
/// `{{model}}` 变量名。
pub const MODEL_VARIABLE: &str = "model";

/// 驱动层要用的一组服务（建 `ReactLoopFactory` 与驱动体时一起交出去）。
pub struct LoopServices {
    /// `ctx.agents`（注册表 + 事件链）。
    pub registry: Rc<AgentRegistry>,
    /// `ctx.sessions`。
    pub sessions: Rc<SessionsService>,
    /// `ctx.llm`。
    pub llm: Rc<LlmRuntime>,
    /// `ctx.tools`。
    pub tools: Rc<ToolsService>,
    /// `ctx.systemPrompt`。
    pub system_prompt: Rc<SystemPrompt>,
    /// `ctx.sessionData`（`create` / `open` 取数据）。
    pub data: Rc<SessionDataService>,
    /// 执行器端口（`None` = 端口缺席 ⇒ 退化成 `when_idle()` 的 inline 驱动，I15）。
    pub spawner: Option<Rc<dyn AgentSpawner>>,
    /// 注入的时钟（`chunk.time` 与请求时间戳）。
    pub clock: Rc<dyn ToolClock>,
    /// `maxParallelToolCalls` 的**活取值**（跟着下一批生效）。
    pub max_parallel_tool_calls: Rc<dyn Fn() -> u32>,
    /// 四个投影的句柄（工厂要拿它们造 `inbox` / `modelSelection` 的读端口）。
    pub projections: Rc<LoopProjections>,
    /// 日志门面（warn：端口缺席 / 落盘失败等）。
    pub logger: Logger,
}

impl std::fmt::Debug for LoopServices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoopServices")
            .field("has_spawner", &self.spawner.is_some())
            .field("max_parallel_tool_calls", &(self.max_parallel_tool_calls)())
            .finish_non_exhaustive()
    }
}

/// `agent_loop` 服务（§6.6）：配置活取值 + 注入面 + 四个投影的读手。
///
/// 它**不是** driver 本身：驱动是 [crate::agent_loop::driver::ReactLoopAgent]（每个 Agent 一份）。
/// 本服务是「插件在册期间」的那份公共资源：服务引用、投影句柄（会话冷读用）、活配置、时钟。
pub struct AgentLoop {
    services: Rc<LoopServices>,
    ctx: Context,
}

impl std::fmt::Debug for AgentLoop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentLoop")
            .field(
                "max_parallel_tool_calls",
                &(self.services.max_parallel_tool_calls)(),
            )
            .field("has_spawner", &self.services.spawner.is_some())
            .finish_non_exhaustive()
    }
}

/// 四个投影句柄（键与版本见 §5.3；`llmRetry` 的定义归 P1-03、注册归这里）。
pub struct LoopProjections {
    inbox: ProjectionHandle<InboxState>,
    model_selection: ProjectionHandle<ModelSelectionProjectionState>,
    /// `llmRetry` 键 v1：注册归本模块，定义与转移归 P1-03（读取归 T4，本卡只保证它在册）。
    #[allow(dead_code)]
    llm_retry: ProjectionHandle<RetryState>,
}

impl std::fmt::Debug for LoopProjections {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoopProjections")
            .field("inbox", &self.inbox.key())
            .field("model_selection", &self.model_selection.key())
            .field("llm_retry", &self.llm_retry.key())
            .finish()
    }
}

impl LoopProjections {
    /// `inbox` 投影的读端口（按会话读状态；命令面与驱动共用）。
    #[must_use]
    pub fn inbox_reader(self: &Rc<Self>, session: &Rc<Session>) -> ReadInboxState {
        let projections = Rc::clone(self);
        let session = Rc::clone(session);
        Rc::new(move || {
            let view = session.readonly_view();
            projections
                .inbox
                .state_of(view.as_ref())
                .map(|state| (*state).clone())
        })
    }

    /// `modelSelection` 投影的读端口（`AgentModel` 的 `pending → lastUsed` 从它读）。
    #[must_use]
    pub fn model_selection_reader(
        self: &Rc<Self>,
        session: &Rc<Session>,
    ) -> ReadModelSelectionState {
        let projections = Rc::clone(self);
        let session = Rc::clone(session);
        Rc::new(move || {
            let view = session.readonly_view();
            projections
                .model_selection
                .state_of(view.as_ref())
                .map(|state| (*state).clone())
        })
    }
}

impl AgentLoop {
    /// 一组服务（建驱动 / 工厂用）。
    #[must_use]
    pub fn services(&self) -> Rc<LoopServices> {
        Rc::clone(&self.services)
    }

    /// 当前的 `maxParallelToolCalls`（活取值）。
    #[must_use]
    pub fn max_parallel_tool_calls(&self) -> u32 {
        (self.services.max_parallel_tool_calls)()
    }

    /// `inbox` 投影的读端口（按会话读状态；命令面与驱动共用）。
    #[must_use]
    pub fn inbox_reader(&self, session: &Rc<Session>) -> ReadInboxState {
        self.services.projections.inbox_reader(session)
    }

    /// `modelSelection` 投影的读端口（`AgentModel` 的 `pending → lastUsed` 从它读）。
    #[must_use]
    pub fn model_selection_reader(&self, session: &Rc<Session>) -> ReadModelSelectionState {
        self.services.projections.model_selection_reader(session)
    }

    /// 会话结束时清掉提示词侧的保留表（D-P1-06-18 / P1-04 的 `forget_session`）。
    pub fn forget_session(&self, id: &SessionId) {
        self.services.system_prompt.forget_session(id);
    }

    /// 根上下文（`ctx`）。
    #[must_use]
    pub fn ctx(&self) -> &Context {
        &self.ctx
    }
}

/// `llmRetry` 投影定义（键 `llmRetry` / 版本 1；转移是 P1-03 的 `apply_llm_retry_event`）。
///
/// 本单元只**注册**它（§6.9 / §4.6）：`plan_retry` 的决策、`llm/retry` 与 `llm/retry-started` 的落盘
/// 与可取消等待都归 T4。
#[must_use]
pub fn llm_retry_projection() -> ProjectionDefinition<RetryState> {
    ProjectionDefinition::new(
        LLM_RETRY_PROJECTION_KEY,
        |_header: &SessionHeader, _offset: SessionLogOffset| RetryState::new(),
        |state: &RetryState, event: &SessionEvent| Ok(apply_llm_retry_event(state.clone(), event)),
    )
    .with_state_version(LLM_RETRY_STATE_VERSION)
}

/// `agent-loop` 插件（§6.6）：注册四个投影 → 挂工厂 → 注册两个变量 → provide `agent_loop`。
///
/// 注入面：`agents` / `sessions` / `llm` / `tools` / `systemPrompt` / `sessionProjections` /
/// `sessionData`；`agentSpawner` 是**可选**端口（缺席 ⇒ 退化 inline 驱动，I15，记一条 warn）。
#[derive(Debug, Clone, Copy, Default)]
pub struct AgentLoopPlugin;

impl Plugin for AgentLoopPlugin {
    type Config = JsonValue;

    fn name(&self) -> &str {
        AGENT_LOOP_PLUGIN_NAME
    }

    fn inject(&self) -> Inject {
        Inject::of(&[
            "agents",
            "sessions",
            "llm",
            "tools",
            "systemPrompt",
            "sessionProjections",
            "sessionData",
        ])
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        config: JsonValue,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let logger = ctx.logger(AGENT_LOOP_PLUGIN_NAME);
            let max_parallel = AgentLoopConfig::max_parallel_tool_calls(&config, &logger)?;
            let registry = ctx.get(&AGENTS).ok_or_else(|| missing("agents"))?;
            let sessions = ctx.get(&SESSIONS).ok_or_else(|| missing("sessions"))?;
            let llm = ctx.get(&LLM).ok_or_else(|| missing("llm"))?;
            let tools = ctx.get(&TOOLS).ok_or_else(|| missing("tools"))?;
            let system_prompt = ctx
                .get(&SYSTEM_PROMPT)
                .ok_or_else(|| missing("systemPrompt"))?;
            let projections = ctx
                .get(&SESSION_PROJECTIONS)
                .ok_or_else(|| missing("sessionProjections"))?;
            let data = ctx
                .get(&SESSION_DATA)
                .ok_or_else(|| missing("sessionData"))?;
            let spawner: Option<Rc<dyn AgentSpawner>> = ctx
                .get(&AGENT_SPAWNER)
                .map(|port| Rc::clone(&*port) as Rc<dyn AgentSpawner>);
            if spawner.is_none() {
                logger.warn(
                    "agent-loop: no agent spawner is registered (AGENT_SPAWNER); drivers degrade to the inline when_idle() path".to_string(),
                );
            }
            // ① 四个投影（注册挂在本插件 fiber 上，卸载即摘）。
            let turn_boundary = projections
                .register(&ctx, turn_boundary_projection())
                .map_err(|err| invalid(format!("cannot register turnBoundary: {err}")))?;
            let inbox = projections
                .register(&ctx, inbox_projection())
                .map_err(|err| invalid(format!("cannot register inbox: {err}")))?;
            let model_selection = projections
                .register(&ctx, model_selection_projection())
                .map_err(|err| invalid(format!("cannot register modelSelection: {err}")))?;
            let llm_retry = projections
                .register(&ctx, llm_retry_projection())
                .map_err(|err| invalid(format!("cannot register llmRetry: {err}")))?;
            registry.set_turn_boundary_handle(turn_boundary);
            // ② 服务（驱动与工厂共用同一组服务引用）。
            let projections = Rc::new(LoopProjections {
                inbox,
                model_selection,
                llm_retry,
            });
            let services = Rc::new(LoopServices {
                registry: Rc::clone(&registry),
                sessions: Rc::clone(&sessions),
                llm: Rc::clone(&llm),
                tools: Rc::clone(&tools),
                system_prompt: Rc::clone(&system_prompt),
                data: Rc::clone(&data),
                spawner,
                clock: Rc::new(SystemToolClock::new()),
                max_parallel_tool_calls: max_parallel,
                projections,
                logger: logger.clone(),
            });
            // ③ 挂工厂（唯一注册；重复即拒；卸载序由注册表的 disposer 做）。
            registry
                .set_factory(&ctx, Rc::new(ReactLoopFactory::new(Rc::clone(&services))))
                .map_err(|err| invalid(format!("cannot register the agent factory: {err}")))?;
            // ④ 两个变量（`{{provider}}` / `{{model}}`；来源 = 装配时捕获的 `ModelSelection` 扩展）。
            system_prompt
                .variable(
                    &ctx,
                    PROVIDER_VARIABLE,
                    variable_reader(|selection| selection.provider().to_string()),
                )
                .map_err(|fault| {
                    invalid(format!("cannot register the provider variable: {fault}"))
                })?;
            system_prompt
                .variable(
                    &ctx,
                    MODEL_VARIABLE,
                    variable_reader(|selection| selection.model().to_string()),
                )
                .map_err(|fault| invalid(format!("cannot register the model variable: {fault}")))?;
            // ④b 内建的模型切换通知监听者（§6.5 / 账本 P106-B22）：路由与上一请求头不同才插一条通知，
            // 而且插在 `next()` 回来的那批消息**之前**（链尾的 runtime-context 快照因此在它后面）。
            Rc::clone(registry.events())
                .on_pre_step(&ctx, model_switch_listener)
                .map_err(|err| {
                    invalid(format!("cannot register the model switch listener: {err}"))
                })?;
            // ⑤ provide 服务（投影 / 变量 / 工厂都已就位）。
            ctx.provide(
                AGENT_LOOP,
                Rc::new(AgentLoop {
                    services: Rc::clone(&services),
                    ctx: ctx.clone(),
                }),
            )?;
            Ok(())
        })
    }
}

/// 内建的 `agent/pre-step` 监听者（上游 `installModelSelection` 的切换通知那半）：这一步的选择与
/// 上一份请求头的**路由**（provider + model）不同才插一条 `model_switch_notice`，插在 `next()` 回来
/// 的那批消息之前。只换推理档位（effort-only）不写（账本 P106-B22）。
fn model_switch_listener(
    payload: &PreStepPayload,
    next: Next<PreStepDecision>,
) -> LocalBoxFuture<'static, PreStepDecision> {
    let previous = payload
        .agent
        .session()
        .request_header()
        .ok()
        .flatten()
        .and_then(|header| selection_of_header(&header).ok());
    let selection = payload.model_selection.clone();
    Box::pin(async move {
        let decision = next.call().await;
        let Some(previous) = previous else {
            return decision;
        };
        if previous.same_route(&selection) {
            return decision;
        }
        let Ok(notice) = model_switch_notice(&previous, &selection) else {
            return decision;
        };
        match decision {
            PreStepDecision::Reject => PreStepDecision::Reject,
            PreStepDecision::Enter {
                messages,
                starts_request_series,
            } => {
                let mut prefixed = Vec::with_capacity(messages.len() + 1);
                prefixed.push(notice);
                prefixed.extend(messages);
                PreStepDecision::Enter {
                    messages: prefixed,
                    starts_request_series,
                }
            }
        }
    })
}

/// `{{provider}}` / `{{model}}` 的取值：从装配上下文里捕获的 `ModelSelection` 扩展读（`None` = 没捕获）。
/// 变量取值口的类型别名（`variable_reader` 的回值；避免 clippy 的 `type_complexity`）。
type VariableReader = Rc<dyn Fn(&AssembleContext) -> Option<String>>;

fn variable_reader(pick: fn(&ModelSelection) -> String) -> VariableReader {
    Rc::new(move |context: &AssembleContext| {
        context
            .extension::<ModelSelection>()
            .map(|selection| pick(&selection))
    })
}

/// 插件配置（§6.6）：`maxParallelToolCalls`（活取值，正整数，缺省 10）；`agents` 只告警。
struct AgentLoopConfig;

impl AgentLoopConfig {
    /// 读 `maxParallelToolCalls` 的活取值口；`agents` 给了非空 / 真值就记一条 warn（不使用）。
    fn max_parallel_tool_calls(
        config: &JsonValue,
        logger: &Logger,
    ) -> Result<Rc<dyn Fn() -> u32>, CordisError> {
        let max = match config.get("maxParallelToolCalls") {
            None | Some(JsonValue::Null) => DEFAULT_MAX_PARALLEL_TOOL_CALLS,
            Some(JsonValue::Number(number)) => match number.as_u64() {
                Some(value) if value > 0 && value <= u64::from(u32::MAX) => value as u32,
                _ => {
                    return Err(invalid(format!(
                        "\"maxParallelToolCalls\" must be a positive integer, got {number}"
                    )))
                }
            },
            Some(other) => {
                return Err(invalid(format!(
                    "\"maxParallelToolCalls\" must be a positive integer, got {other}"
                )))
            }
        };
        if let Some(agents) = config.get("agents") {
            let truthy = !(agents.is_null() || agents.as_bool() == Some(false));
            let empty = agents.as_array().is_some_and(Vec::is_empty);
            if truthy && !empty {
                logger.warn(
                    "agent-loop: the \"agents\" config field is deprecated and ignored".to_string(),
                );
            }
        }
        let cell = Rc::new(Cell::new(max));
        Ok(Rc::new(move || cell.get()))
    }
}

fn missing(service: &str) -> CordisError {
    invalid(format!("the \"{service}\" service is not mounted"))
}

fn invalid(detail: impl std::fmt::Display) -> CordisError {
    CordisError::new(
        cordis_core::ErrorCode::PluginInvalid,
        format!("{AGENT_LOOP_PLUGIN_NAME}: {detail}"),
    )
}
