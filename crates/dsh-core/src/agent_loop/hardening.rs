//! 驱动层的硬化面（方案 v1.3 §6.6 / §4.6 末两行 / §6.14 的「建议做」三项；账本 P106-B21 / B22 的接缝）。
//!
//! | 硬化动作 | 出处 | 为什么归这里 |
//! |---|---|---|
//! | 注册四个投影（`turnBoundary` v2 / `inbox` v3 / `modelSelection` v3 / `llmRetry` v1） | §4.6 末两行 | 定义在各自模块，**注册**只在 loop 插件在册期间有 |
//! | 挂工厂（[AgentRegistry::set_factory]） | §6.6 / §6.14 | 换 driver = 换工厂；卸载序由注册表做 |
//! | 注册 `{{provider}}` / `{{model}}` 两个变量 | §6.6 / §4.6 | 提示词里这两个占位由本单元插值（来源 = 装配时捕获的 `ModelSelection`） |
//! | 建 [AgentLoop] 服务（`agent_loop`） | §6.6 | 注入面 + 两个**现读**端口（时钟 / 执行器）+ 配置 |
//! | 注册内建监听者 | §6.5 / §6.6 | 见 [`crate::agent_loop::listeners`]（① 模型切换通知 + ② 重试决策，两条都在册） |
//! | 重试等待端口（[`crate::agent_loop::retry::RetryWait`]） | §6.9 / D-P1-06-10 | **不新建服务键**（红线）：挂在 [`AgentLoop::set_retry_wait`] 上，缺省 = 不等 |
//!
//! ## 两个可选端口：**现读**，不进 `inject`
//!
//! | 端口 | 服务键 | 缺席时 | 后挂也生效吗 |
//! |---|---|---|---|
//! | 时钟 | [`AGENT_LOOP_CLOCK`]（`agentLoopClock`） | 用 [SystemToolClock] | 是（每次取时间都现读） |
//! | 执行器 | [`AGENT_SPAWNER`]（`agentSpawner`） | 退化到 `when_idle()` 的 inline 驱动（I15） | 是（每次提交 driver 都现读） |
//!
//! **为什么 `agentSpawner` 不写进 `inject`（结构评审 major 5 的那一问）**：内核的 `inject` 是**硬依赖**
//! （`Fiber::compute_epoch`：注入名缺一个就 `Inactive`，插件**根本不会 apply**）。而 §6.14 明确「端口不在
//! 契约里、缺席就退化 inline（I15）」。两者不能同时成立 ⇒ 本插件只把**必需**的七个服务写进 `inject`
//! （`agents` / `sessions` / `llm` / `tools` / `systemPrompt` / `sessionProjections` / `sessionData`），
//! 两个可选端口改成**现读**（`ctx.get`）：宿主什么时候 provide 都生效，缺席也不挡插件 apply。
//! 已回报 Leader（方案 §6.6 的 inject 清单要按这条回写）。
//!
//! ## 内建监听者的位置约定
//!
//! 内建监听者都放 [`crate::agent_loop::listeners`]（一处一个函数 + 一份登记表），由本插件按固定顺序注册：
//! ① 模型切换通知（`model_switch_listener`，T3）；② 重试决策（`retry_listener`：`plan_retry` + `llm/retry` 落盘 +
//! `RetryWait` + `llm/retry-started`，**T4**，紧跟 ① 之后）。
//!
//! ## 重试等待端口为什么不走服务键
//!
//! §6.9 / D-P1-06-10 要一个注入的 `RetryWait` 端口，而本卡的红线是**不新建服务键**（§6.6 的可选端口
//! 只有时钟与执行器两个）。所以端口挂在已有的 `agent_loop` 服务上：
//! `ctx.get(&AGENT_LOOP)?.set_retry_wait(port)`（**现读**：挂晚了也生效；不挂 ⇒ [`crate::agent_loop::retry::ImmediateRetryWait`]
//! 立刻放行并记一条 warn）。端口类型与缺省实现在 [`crate::agent_loop::retry`]。
//!
//! **teardown**：投影句柄 / 变量 / 工厂 / 监听者都是 `ctx.effect`（挂插件 fiber）——卸载自动摘；工厂的
//! disposer 自己会先停全部活句柄、等收敛、再摘工厂槽（§6.2 / §6.14）。
//!
//! **`agents` 字段**：本期**只告警不使用**（上游已弃用；给了非空 / 真值就记一条 warn）。
//!
//! ## 已知缺口（照实写，不假装有活取值）
//!
//! `maxParallelToolCalls` 在装配期读成 [AgentLoop::max_parallel_tool_calls] 的一个**定值**：本期没有运行时
//! 改写入让（配置只在装配时读一次，没有 `update_config` 那类入口），P1-05 的 `ToolBatchInput` 也没有这个
//! 字段（批在本期顺序执行）⇒ 驱动**不传**它、也不假装「活取值」。等批加参数（跨单元改造）再把它接上。

use std::rc::Rc;

use cordis_core::{Context, CordisError, Inject, LocalBoxFuture, Logger, Plugin};
use serde_json::Value as JsonValue;

use crate::agent::model_selection::{model_selection_projection, ReadModelSelectionState};
use crate::agent::projection::turn_boundary_projection;
use crate::agent::values::{AgentSpawner, ModelSelectionProjectionState, AGENT_SPAWNER};
use crate::agent::{AgentRegistry, AGENTS};
use crate::agent_loop::driver::ReactLoopFactory;
use crate::agent_loop::inbox::{inbox_projection, ReadInboxState};
use crate::agent_loop::retry::{ReadRetryState, RetryEngine, RetryStateReader, RetryWait};
use crate::agent_loop::values::InboxState;
use crate::agent_loop::wake::SpawnerResolver;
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
/// 服务键：`agentLoopClock`（**可选**的时钟端口，结构评审 major 4；缺席 = [SystemToolClock]）。
///
/// 值要**再包一层 `Rc`**（与 [`crate::agent::values::AGENT_SPAWNER`] 同形）：
/// `ctx.provide(AGENT_LOOP_CLOCK, Rc::new(port))`，`port: Rc<dyn ToolClock>`。
pub const AGENT_LOOP_CLOCK: cordis_core::ServiceKey<Rc<dyn ToolClock>> =
    cordis_core::ServiceKey::new("agentLoopClock");
/// 插件名（`agent-loop`）。
pub const AGENT_LOOP_PLUGIN_NAME: &str = "agent-loop";
/// `maxParallelToolCalls` 的缺省值（正整数；§6.6）。
pub const DEFAULT_MAX_PARALLEL_TOOL_CALLS: u32 = 10;
/// `{{provider}}` 变量名。
pub const PROVIDER_VARIABLE: &str = "provider";
/// `{{model}}` 变量名。
pub const MODEL_VARIABLE: &str = "model";

/// 现读的时钟端口（每次取时间问它一次；宿主后挂也生效）。
pub type ClockResolver = Rc<dyn Fn() -> Rc<dyn ToolClock>>;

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
    /// 现读的执行器端口（`None` = 端口缺席 ⇒ 退化到 `when_idle()` 的 inline 驱动，I15）。
    pub spawner: SpawnerResolver,
    /// 现读的时钟（`chunk.time` 与请求时间戳；缺省 [SystemToolClock]）。
    pub clock: ClockResolver,
    /// `maxParallelToolCalls` 的**当前值**（本期 P1-05 的批不吃这个参数，见模块 doc 的缺口说明）。
    pub max_parallel_tool_calls: u32,
    /// 四个投影的句柄（工厂要拿它们造 `inbox` / `modelSelection` 的读端口）。
    pub projections: Rc<LoopProjections>,
    /// 日志门面（warn：端口缺席 / 落盘失败等）。
    pub logger: Logger,
}

impl std::fmt::Debug for LoopServices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoopServices")
            .field("has_spawner", &(self.spawner)().is_some())
            .field("max_parallel_tool_calls", &self.max_parallel_tool_calls)
            .finish_non_exhaustive()
    }
}

/// `agent_loop` 服务（§6.6）：注入面 + 两个现读端口 + 四个投影的读手。
///
/// 它**不是** driver 本身：驱动是 [crate::agent_loop::driver::ReactLoopAgent]（每个 Agent 一份）。
pub struct AgentLoop {
    services: Rc<LoopServices>,
    ctx: Context,
    /// 内置重试监听者的引擎（`llmRetry` 读手 + `RetryWait` 端口 + `retryId` 计数；见 `agent_loop::retry`）。
    retry: Rc<RetryEngine>,
}

impl std::fmt::Debug for AgentLoop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentLoop")
            .field(
                "max_parallel_tool_calls",
                &self.services.max_parallel_tool_calls,
            )
            .field("has_spawner", &(self.services.spawner)().is_some())
            .finish_non_exhaustive()
    }
}

/// 四个投影句柄（键与版本见 §5.3；`llmRetry` 的定义归 P1-03、注册归这里）。
pub struct LoopProjections {
    inbox: ProjectionHandle<InboxState>,
    model_selection: ProjectionHandle<ModelSelectionProjectionState>,
    /// `llmRetry` 键 v1：注册归本模块，定义与转移归 P1-03，读端口归 [`Self::llm_retry_reader`]（T4）。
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

    /// `llmRetry` 投影的读端口（重试引擎在**每 step 开头**读一次：`RetryState` 的计次与 `retryId`）。
    ///
    /// 投影自己在 `step/start` / `turn/end` 清零（P1-03 的 `apply_llm_retry_event`），所以这里读到的
    /// 就是「这一步开头」的那份状态；读不出来（投影缺席）由调用方兜底。
    #[must_use]
    pub fn llm_retry_reader(self: &Rc<Self>, session: &Rc<Session>) -> ReadRetryState {
        let projections = Rc::clone(self);
        let session = Rc::clone(session);
        Rc::new(move || {
            let view = session.readonly_view();
            projections
                .llm_retry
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

    /// 当前的 `maxParallelToolCalls`（本期是装配期定的值，没有运行时改写入让；见模块 doc 的缺口）。
    #[must_use]
    pub fn max_parallel_tool_calls(&self) -> u32 {
        self.services.max_parallel_tool_calls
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

    /// 挂上重试等待端口（D-P1-06-10；**不新建服务键** ⇒ 端口挂在 `agent_loop` 服务上）。
    ///
    /// 现读：挂晚了也生效；不挂 ⇒ 缺省实现 [`crate::agent_loop::retry::ImmediateRetryWait`]（不等，
    /// 记一条 warn）。真实等待由宿主（P1-14）注入，测试注入手控实现。
    pub fn set_retry_wait(&self, port: Rc<dyn RetryWait>) {
        self.retry.set_wait_port(port);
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
#[must_use]
pub fn llm_retry_projection() -> ProjectionDefinition<RetryState> {
    ProjectionDefinition::new(
        LLM_RETRY_PROJECTION_KEY,
        |_header: &SessionHeader, _offset: SessionLogOffset| RetryState::new(),
        |state: &RetryState, event: &SessionEvent| Ok(apply_llm_retry_event(state.clone(), event)),
    )
    .with_state_version(LLM_RETRY_STATE_VERSION)
}

/// `agent-loop` 插件（§6.6）：注册四个投影 → 挂工厂 → 注册两个变量 → 注册内建监听者 → provide `agent_loop`。
///
/// 注入面只有**必需**的七个服务（`agents` / `sessions` / `llm` / `tools` / `systemPrompt` /
/// `sessionProjections` / `sessionData`）；两个**可选**端口（[AGENT_LOOP_CLOCK] / [AGENT_SPAWNER]）现读，
/// 不进 `inject`（理由见模块 doc：内核 `inject` 是硬依赖，写进去会让「端口缺席」变成插件永不 apply）。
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
            let max_parallel = parse_max_parallel_tool_calls(&config, &logger)?;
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
            // ② 两个**现读**端口：每次用都问一次上下文（宿主后挂也生效；缺席走缺省实现）。
            let spawner_ctx = ctx.clone();
            let spawner: SpawnerResolver = Rc::new(move || {
                spawner_ctx
                    .get(&AGENT_SPAWNER)
                    .map(|port| Rc::clone(&*port) as Rc<dyn AgentSpawner>)
            });
            if spawner().is_none() {
                logger.warn(
                    "agent-loop: no agent spawner is registered (AGENT_SPAWNER); drivers degrade to the inline when_idle() path until one is provided".to_string(),
                );
            }
            let clock_ctx = ctx.clone();
            let clock: ClockResolver = Rc::new(move || -> Rc<dyn ToolClock> {
                match clock_ctx.get(&AGENT_LOOP_CLOCK) {
                    Some(port) => Rc::clone(&*port) as Rc<dyn ToolClock>,
                    None => Rc::new(SystemToolClock::new()),
                }
            });
            // ③ 服务（驱动与工厂共用同一组服务引用）。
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
                clock,
                max_parallel_tool_calls: max_parallel,
                projections,
                logger: logger.clone(),
            });
            // ④ 挂工厂（唯一注册；重复即拒；卸载序由注册表的 disposer 做）。
            registry
                .set_factory(&ctx, Rc::new(ReactLoopFactory::new(Rc::clone(&services))))
                .map_err(|err| invalid(format!("cannot register the agent factory: {err}")))?;
            // ⑤ 两个变量（`{{provider}}` / `{{model}}`；来源 = 装配时捕获的 `ModelSelection` 扩展）。
            system_prompt
                .variable(
                    &ctx,
                    PROVIDER_VARIABLE,
                    crate::agent_loop::listeners::variable_reader(|selection| {
                        selection.provider().to_string()
                    }),
                )
                .map_err(|fault| {
                    invalid(format!("cannot register the provider variable: {fault}"))
                })?;
            system_prompt
                .variable(
                    &ctx,
                    MODEL_VARIABLE,
                    crate::agent_loop::listeners::variable_reader(|selection| {
                        selection.model().to_string()
                    }),
                )
                .map_err(|fault| invalid(format!("cannot register the model variable: {fault}")))?;
            // ⑥ 内建监听者（顺序见 `listeners` 模块 doc）：① 模型切换通知 → ② 重试决策。
            Rc::clone(registry.events())
                .on_pre_step(&ctx, crate::agent_loop::listeners::model_switch_listener)
                .map_err(|err| {
                    invalid(format!("cannot register the model switch listener: {err}"))
                })?;
            // ② 的重试引擎：`llmRetry` 读手 + `RetryWait` 端口（缺省 `ImmediateRetryWait`，宿主后挂）。
            let reader_projections = Rc::clone(&services.projections);
            let reader: RetryStateReader =
                Rc::new(move |session: &Rc<Session>| reader_projections.llm_retry_reader(session));
            let retry = RetryEngine::new(reader, logger.clone());
            Rc::clone(registry.events())
                .on_request_finish(
                    &ctx,
                    crate::agent_loop::listeners::retry_listener(Rc::clone(&retry)),
                )
                .map_err(|err| invalid(format!("cannot register the retry listener: {err}")))?;
            // ⑦ provide 服务（投影 / 变量 / 工厂 / 监听者都已就位）。
            ctx.provide(
                AGENT_LOOP,
                Rc::new(AgentLoop {
                    services: Rc::clone(&services),
                    ctx: ctx.clone(),
                    retry,
                }),
            )?;
            Ok(())
        })
    }
}

/// 读 `maxParallelToolCalls`（正整数，缺省 10）；`agents` 给了非空 / 真值就记一条 warn（不使用）。
fn parse_max_parallel_tool_calls(config: &JsonValue, logger: &Logger) -> Result<u32, CordisError> {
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
    Ok(max)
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

/// 变量取值口的类型别名（`listeners::variable_reader` 的回值；避免 clippy 的 `type_complexity`）。
pub(crate) type VariableReader = Rc<dyn Fn(&AssembleContext) -> Option<String>>;
