//! 请求构造与请求侧落盘（**上游口径** `agent.ts` 的 `prepareRequest` / `buildRequest`；方案 v1.3 §6.8）。
//!
//! | 函数 | 上游 | 做什么 |
//! |---|---|---|
//! | [`prepare_request`] | `prepareRequest` | `seed`（controls ∪ selection）→ `agent/request`（只许改 controls，改了 provider/model/effort 就报错）→ `prepare_call`（`NO_ADAPTER` 允许，交给中间件） |
//! | [`write_request_envelope`] | `buildRequest` 的前半 | `request/header` 四路径（initial / resume / change / series）→ `developer/message`（**有基线请求头且本次写了头**才落）→ `request/context`（四项之一变了才写） |
//! | [`build_request`] | `buildRequest` 的后半 | `header.config + derive_messages() + tool_history() + sessionId + cancel` |
//!
//! **每尝试一次**（上游把 `prepareRequest` / `buildRequest` 放在尝试循环里）：重试时 header / context
//! 都没变 ⇒ 一条都不多写（`headerEquals` 与四项比较的闸），但 `PreparedCall` 会重绑一次 —— 上游同款，
//! 也正好绕开「`PreparedCall` 只能分派一次」。
//!
//! **数值保真（结构评审 major 6）**：`GenerateRequest` 的 `temperature` 是 `Option<f64>`、`max_tokens` 是
//! `Option<u64>`（P1-03 的既有形状，不改），而 `PreparedCall` 比对的是它捕获的那份 `CallConfig`（`JsonValue`
//! 逐值相等，`values.rs` 的「整数与浮点不互相规范化」）。所以 `agent/request` 之后、`prepare_call` 之前
//! **先做一次规范化**（[`canonical_controls`]）：`temperature` 落成 f64 的那个量、`max_tokens` 落成整数，
//! 于是 `request.call_config()` 与捕获的 config 逐值相等；不合形状的控制项直接报错（不静默丢）。
//! **已知表示差**：JSON 整数温度（`1`）经 `f64` 规范化后在 `request/header` 里落成 `1.0`。

use std::rc::Rc;

use super::*;
use crate::agent::events::{RequestPayload, RequestTerminal};
use crate::llm::adapter::PreparedCall;
use crate::llm::request::{GenerateRequest, RequestMessage};
use crate::llm::retry_policy::ResolvedRetryPolicy;
use crate::session::{
    DeveloperMessageEvent, RequestContextEvent, RequestHeaderEvent, RequestHeaderReason,
};
use crate::tools::definition::project_tool_schema;
use crate::values::{
    AdapterDefaults, CallConfig, ContentBlock, EpochHeader, Message, MessageId, MessageRole,
    MessageSource, ToolAdditionBlock, ToolRemovalBlock, ToolSchema,
};

/// 一次尝试的请求侧产物（上游 `{ config, preparedCall }` 的 Rust 形态）。
pub(super) struct PreparedRequest {
    /// 冻结的调用配置（`prepared.config()` 或 `NO_ADAPTER` 时的 proposed）。
    pub(super) config: CallConfig,
    /// 适配器补齐的默认值标记（`request/header` 的 `adapterDefaults`）。
    pub(super) adapter_defaults: AdapterDefaults,
    /// 绑好的适配器分派（`None` = `NO_ADAPTER`，交给 `llm.stream`）。
    pub(super) prepared: Option<PreparedCall>,
    /// 这次尝试的重试策略（`agent/request-finish` 的 `retry_policy`）。
    pub(super) retry_policy: Option<Rc<ResolvedRetryPolicy>>,
}

/// 上游 `prepareRequest`：seed → `agent/request` → `prepare_call`。
//
// # 例外
//
// `AgentFailure` 是 T1 的值类型（`LlmFailure` 含 168 字节），不为 clippy 的阈值改签名。
#[allow(clippy::result_large_err)]
pub(super) async fn prepare_request(
    core: &Rc<DriverCore>,
    plan: &StepPlan,
) -> Result<PreparedRequest, AgentFailure> {
    let seed = seed_config(core, &plan.selection)
        .map_err(|err| AgentFailure::unknown(error_text(&err)))?;
    let Some(events) = core.events() else {
        return Err(AgentFailure::unknown("the agent handle is not bound"));
    };
    let terminal: RequestTerminal = {
        let seed = seed.clone();
        Rc::new(move |_payload: &RequestPayload| {
            let seed = seed.clone();
            Box::pin(async move { seed })
        })
    };
    let proposed = events
        .waterfall_request(plan.turn, plan.step, plan.token.clone(), terminal)
        .await;
    // `agent/request` 只许改 controls（上游两条报错的文案逐字）。
    if proposed.provider != plan.selection.provider() || proposed.model != plan.selection.model() {
        return Err(AgentFailure::unknown(format!(
            "agent \"{}\": agent/request proposed \"{}/{}\" after step preparation fixed \"{}/{}\"; use agent.model.select() before step preparation",
            core.session.id(),
            proposed.provider,
            proposed.model,
            plan.selection.provider(),
            plan.selection.model()
        )));
    }
    let proposed_effort = proposed.reasoning_effort.clone();
    let fixed_effort = plan.selection.reasoning_effort().map(str::to_owned);
    if proposed_effort != fixed_effort {
        return Err(AgentFailure::unknown(format!(
            "agent \"{}\": agent/request proposed reasoning effort \"{}\" after step preparation fixed \"{}\"; use agent.model.select() before step preparation",
            core.session.id(),
            effort_label(proposed_effort.as_deref()),
            effort_label(fixed_effort.as_deref())
        )));
    }
    // 数值保真（major 6）：先规范化控制项，再冻结进 prepared call。
    let proposed =
        canonical_controls(&proposed).map_err(|err| AgentFailure::unknown(error_text(&err)))?;
    let services = &core.services;
    match services
        .llm
        .prepare_call(&proposed.provider, &proposed.model, &proposed)
    {
        Ok(prepared) => {
            let config = prepared.config().clone();
            let adapter_defaults = prepared.adapter_defaults().clone();
            let retry_policy = Rc::new(prepared.retry_policy().clone());
            Ok(PreparedRequest {
                config,
                adapter_defaults,
                prepared: Some(prepared),
                retry_policy: Some(retry_policy),
            })
        }
        // 中间件可能接手未注册的路由（上游同款：`NO_ADAPTER` 不算失败）。
        Err(err) if err.code().as_str() == "NO_ADAPTER" => Ok(PreparedRequest {
            config: proposed.clone(),
            adapter_defaults: AdapterDefaults::default(),
            prepared: None,
            retry_policy: None,
        }),
        Err(err) => Err(llm_failure(&err.failure)),
    }
}

/// `effort` 在报错文案里的写法（上游 `?? 'adapter default'`）。
fn effort_label(effort: Option<&str>) -> &str {
    effort.unwrap_or("adapter default")
}

/// `seed = { ...controls, ...selection }`（上游 `prepareRequest` 的前两行）。
///
/// controls 只在**本生命期写过请求头**之后才从最近那份 `request/header` 读（读法走
/// [`request_proposal`]：去掉适配器默认过的两个字段）；还没写过 ⇒ 只带 `options.max_tokens`。
fn seed_config(core: &Rc<DriverCore>, selection: &ModelSelection) -> Result<CallConfig, DshError> {
    let mut config = CallConfig {
        provider: selection.provider().to_string(),
        model: selection.model().to_string(),
        reasoning_effort: selection.reasoning_effort().map(str::to_owned),
        temperature: None,
        max_tokens: None,
        stop: None,
        extra: JsonObject::new(),
    };
    if core.header_written.get() {
        if let Some(previous) = core.session.request_header()? {
            let controls = request_proposal(&previous);
            config.temperature = controls.temperature.clone();
            config.max_tokens = controls.max_tokens.clone();
            config.stop = controls.stop.clone();
            config.extra = controls.extra.clone();
        }
    } else if let Some(max_tokens) = core.options.read().max_tokens {
        config.max_tokens = Some(JsonValue::from(u64::from(max_tokens)));
    }
    Ok(config)
}

/// 上游 `requestProposal`：把适配器默认过的 `reasoningEffort` / `maxTokens` 摘掉。
fn request_proposal(header: &EpochHeader) -> CallConfig {
    let mut proposal = header.config.clone();
    if let Some(defaults) = &header.adapter_defaults {
        if defaults.reasoning_effort == Some(true) {
            proposal.reasoning_effort = None;
        }
        if defaults.max_tokens == Some(true) {
            proposal.max_tokens = None;
        }
    }
    proposal
}

/// 控制项规范化（major 6）：`temperature` 落成 `f64` 的那个量、`max_tokens` 落成整数；不合形状即报错。
///
/// # Errors
///
/// `session.message_shape`：`temperature` 不是数 / `max_tokens` 不是非负整数（消息点名字段）。
fn canonical_controls(config: &CallConfig) -> Result<CallConfig, DshError> {
    let mut next = config.clone();
    if let Some(temperature) = &config.temperature {
        let Some(value) = temperature.as_f64() else {
            return Err(DshError::new(
                ErrorCode::MessageShape,
                format!("call config \"temperature\" must be a number, got {temperature}"),
            ));
        };
        next.temperature = Some(JsonValue::from(value));
    }
    if let Some(max_tokens) = &config.max_tokens {
        let Some(value) = max_tokens.as_u64() else {
            return Err(DshError::new(
                ErrorCode::MessageShape,
                format!(
                    "call config \"maxTokens\" must be a non-negative integer, got {max_tokens}"
                ),
            ));
        };
        next.max_tokens = Some(JsonValue::from(value));
    }
    Ok(next)
}

/// 逐步声明的模型可见投影（`StepDeclarations.declarations()`）。
fn tool_schemas(declarations: &StepDeclarations) -> Vec<ToolSchema> {
    declarations
        .declarations()
        .iter()
        .map(|definition| project_tool_schema(definition))
        .collect()
}

/// `request/header` 的四路径（上游 `buildRequest` 的前半）：
/// 首次（`initial` / `resume`）· 变更（`change`）· 系列（`series`，**不写 `startsSeries`**：上游同款）
/// · 无需（一条不写）。
fn write_request_header(
    core: &Rc<DriverCore>,
    baseline: Option<&Rc<EpochHeader>>,
    header: &EpochHeader,
    starts_series: bool,
) -> Result<Option<SessionSeq>, DshError> {
    if !core.header_written.get() {
        // 压缩落在首个 resume pre-step 里也要标新系列（上游注释）。
        let reason = if baseline.is_none() {
            RequestHeaderReason::Initial
        } else {
            RequestHeaderReason::Resume
        };
        let event = append_header(core, header.clone(), reason, starts_series)?;
        core.header_written.set(true);
        return Ok(Some(event.seq));
    }
    if baseline.is_none_or(|baseline| !header.equals(baseline)) {
        let event = append_header(
            core,
            header.clone(),
            RequestHeaderReason::Change,
            starts_series,
        )?;
        return Ok(Some(event.seq));
    }
    if starts_series {
        append_header(core, header.clone(), RequestHeaderReason::Series, false)?;
    }
    Ok(None)
}

/// 写一条 `request/header`（`starts_series` 只在真时写 `startsSeries: true`）。
fn append_header(
    core: &Rc<DriverCore>,
    header: EpochHeader,
    reason: RequestHeaderReason,
    starts_series: bool,
) -> Result<Rc<SessionEvent>, DshError> {
    append_event(
        core,
        EventPayload::Core(CoreEvent::RequestHeader(RequestHeaderEvent {
            header,
            reason,
            starts_series: starts_series.then_some(true),
            extra: JsonObject::new(),
        })),
        None,
    )
}

/// `developer/message`（工具增删）：**只有基准请求头在且有本次写下的 `headerSeq`** 才落（上游的闸）。
///
/// `source.kind = "tool-registry"`（上游）；`headerSeq` 只在有新增时出现、且**只认本次写入的 seq**
/// （不回退日志里的旧请求头）。
fn write_developer_message(
    core: &Rc<DriverCore>,
    plan: &StepPlan,
    baseline: &EpochHeader,
    tools: &[ToolSchema],
    header_seq: SessionSeq,
) -> Result<(), DshError> {
    let previous_tools = baseline.tools.as_deref().unwrap_or(&[]);
    let previous_names: Vec<&str> = previous_tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    let current_names: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
    let additions: Vec<&ToolSchema> = tools
        .iter()
        .filter(|tool| !previous_names.contains(&tool.name.as_str()))
        .collect();
    let removals: Vec<&ToolSchema> = previous_tools
        .iter()
        .filter(|tool| !current_names.contains(&tool.name.as_str()))
        .collect();
    if additions.is_empty() && removals.is_empty() {
        return Ok(());
    }
    let mut blocks = Vec::with_capacity(additions.len() + removals.len());
    for tool in &additions {
        blocks.push(ContentBlock::ToolAddition(ToolAdditionBlock {
            tool_name: tool.name.clone(),
            extra: JsonObject::new(),
        }));
    }
    for tool in &removals {
        blocks.push(ContentBlock::ToolRemoval(ToolRemovalBlock {
            tool_name: tool.name.clone(),
            extra: JsonObject::new(),
        }));
    }
    let message = Message {
        id: MessageId::new(format!("developer-tools-{}-{}", plan.turn, plan.step))?,
        role: MessageRole::Developer,
        content: blocks,
        source: MessageSource::of_kind("tool-registry")?,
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
            header_seq: (!additions.is_empty()).then_some(header_seq),
            extra: JsonObject::new(),
        })),
        Some(SurfaceIntent::append()),
    )?;
    Ok(())
}

/// `request/context`：只在 provider / model / contextWindow / systemPromptUpdate 变了时写（上游同款）。
fn write_request_context(
    core: &Rc<DriverCore>,
    config: &CallConfig,
    resolved: Option<&crate::llm::model_info::ResolvedModelInfo>,
) -> Result<(), DshError> {
    let payload = RequestContextEvent {
        provider: config.provider.clone(),
        model: config.model.clone(),
        context_window: resolved
            .and_then(|info| info.context_window)
            .map(JsonValue::from),
        system_prompt_update: resolved.and_then(|info| info.system_prompt_update.clone()),
        extra: JsonObject::new(),
    };
    let unchanged = core.session.request_context()?.is_some_and(|previous| {
        previous.provider == payload.provider
            && previous.model == payload.model
            && previous.context_window == payload.context_window
            && previous.system_prompt_update == payload.system_prompt_update
    });
    if unchanged {
        return Ok(());
    }
    append_event(
        core,
        EventPayload::Core(CoreEvent::RequestContext(payload)),
        None,
    )?;
    Ok(())
}

/// 请求侧落盘（上游 `buildRequest` 的前半）：header 四路径 → `developer/message` → `request/context`。
///
/// `starts_series` 是「链上显式给了 `startsRequestSeries`」那一位（上游还会再并上一个「表面内容代数
/// 变了」：`requestSurfaceGeneration !== contentGeneration`，两处都并进来）。
pub(super) fn write_request_envelope(
    core: &Rc<DriverCore>,
    plan: &StepPlan,
    config: &CallConfig,
    adapter_defaults: &AdapterDefaults,
    starts_series: bool,
) -> Result<(), DshError> {
    let tools = tool_schemas(&plan.declarations);
    let header = EpochHeader {
        config: config.clone(),
        adapter_defaults: Some(adapter_defaults.clone()).filter(|defaults| !defaults.is_empty()),
        tools: (!tools.is_empty()).then(|| tools.clone()),
        extra: JsonObject::new(),
    }
    .canonical();
    let surface_generation = core.session.surface()?.content_generation;
    let series = starts_series || core.surface_generation.get() != surface_generation;
    // 基线在**写之前**读（开发者消息的闸与四路径的判定都用它）。
    let baseline = core.session.request_header()?;
    let header_seq = write_request_header(core, baseline.as_ref(), &header, series)?;
    // developer/message 的闸：`baseline !== undefined && headerSeq !== undefined`（上游 agent.ts:696）。
    if let (Some(baseline), Some(header_seq)) = (baseline.as_ref(), header_seq) {
        write_developer_message(core, plan, baseline, &tools, header_seq)?;
    }
    core.surface_generation.set(surface_generation);
    let resolved = core
        .services
        .llm
        .resolve_model(&config.provider, &config.model)
        .ok();
    write_request_context(core, config, resolved.as_ref())
}

/// 冻结请求（上游 `buildRequest` 的后半）：`header.config + derive_messages() + tool_history() +
/// sessionId + cancel`。
pub(super) fn build_request(
    core: &Rc<DriverCore>,
    plan: &StepPlan,
    config: &CallConfig,
) -> Result<GenerateRequest, DshError> {
    let derived = core.session.derive_messages()?;
    let mut request = GenerateRequest::new(config.provider.clone(), config.model.clone());
    request.messages = derived
        .iter()
        .map(|message| RequestMessage::Message((**message).clone()))
        .collect();
    let schemas = tool_schemas(&plan.declarations);
    request.tools = (!schemas.is_empty()).then_some(schemas);
    request.reasoning_effort = config.reasoning_effort.clone();
    request.temperature = config.temperature.as_ref().and_then(JsonValue::as_f64);
    request.max_tokens = config.max_tokens.as_ref().and_then(JsonValue::as_u64);
    request.stop = config.stop.clone();
    request.session_id = Some(core.session.id().clone());
    request.cancel = Some(plan.token.clone());
    Ok(request)
}
