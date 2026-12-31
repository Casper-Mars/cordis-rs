//! P1-06 / T3 的循环夹具（方案 v1.3 §9.4）：**mock LLM 适配器**、**固定时钟**与**装好全链的装配夹具**。
//!
//! - [`FixedClock`]：`ToolClock` 的固定值实现（`now_ms` 恒为给定值；测试自己推它），驱动里的
//!   `chunk.time` 与 `RequestFinishPayload.start_time / end_time` 都读它 —— **不读系统时钟**；
//! - [`MockAdapter`]：`LlmAdapter` 的测试实现，按**脚本队列**逐次响应（`StreamChunk` 列表或一次失败），
//!   并记下收到的每一份 `GenerateRequest`（断言「模型看到了什么」用）；**零网络**；
//! - [`LoopHarness`]：装 `session-data` / `session-store` / `session-projection` / `llm` / `tools` /
//!   `system-prompt` / `agent-registry` / `agent-loop` 八个插件，注册 mock 适配器，开会话、造 Agent；
//! - [`chunk`] 子模块：三条脚本构造（纯文本 / 带一个 tool-call / 空响应）与断言用的文本读取。
//!
//! **执行器端口**：`loop_harness()` **不注** `AGENT_SPAWNER`（唤醒位成 idle latch，`when_idle()` 兜底
//! inline 驱动，I15）；`loop_harness_with_spawner()` 注队列式 [ManualSpawner]（要断言「发起即跑」时用）。

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use cordis_core::{Context, Fiber};
use dsh_core::agent::{
    Agent, AgentCancelCause, AgentOptions, AgentRegistry, AgentRegistryPlugin, AgentSpawner,
    CreateAgentOptions, LiveOptions, AGENTS, AGENT_SPAWNER,
};
use dsh_core::agent_loop::{AgentLoop, AgentLoopPlugin, AGENT_LOOP, AGENT_LOOP_CLOCK};
use dsh_core::llm::assistant_stream::AssistantStreamRecord;
use dsh_core::llm::chunk::ContentBlockType;
use dsh_core::llm::{
    ChunkSink, FinishReason, GenerateRequest, LlmAdapter, LlmError, LlmFailure, LlmFailureCode,
    LlmServicePlugin, ProviderInfo, ReasoningEffortInfo, ReasoningInfo, ResolvedModelInfo,
    StreamChunk, LLM,
};
use dsh_core::session::{
    CoreEvent, EventPayload, SessionEvent, SessionHeader, SessionHeaderMeta, SessionSeq,
};
use dsh_core::session_projection::{SessionProjectionPlugin, SESSION_PROJECTIONS};
use dsh_core::session_store::{Session, SESSIONS};
use dsh_core::system_prompt::service::{SystemPromptPlugin, SYSTEM_PROMPT};
use dsh_core::tools::clock::ToolClock;
use dsh_core::tools::definition::ToolDefinition;
use dsh_core::tools::service::{ToolsPlugin, TOOLS};
use dsh_core::values::{ContentBlock, Message, TextBlock, ToolCallBlock, ToolCallId};
use serde_json::{json, Value as JsonValue};

use super::runtime::{block_on, setup_store_in, user_message, StoreHarness};
use super::TIME;

/// 测试用的 provider 路由名。
pub const MOCK_PROVIDER: &str = "mock";
/// 测试用的 model id（路由 A）。
pub const MOCK_MODEL_A: &str = "mock-a";
/// 测试用的 model id（路由 B：模型切换通知用例用）。
pub const MOCK_MODEL_B: &str = "mock-b";

// ---- 固定时钟 ----

/// 固定时钟（`ToolClock` 的实现）：`now_ms` 读一个 `Cell`；测试自己推进它。
#[derive(Debug)]
pub struct FixedClock {
    now: Cell<u64>,
}

impl FixedClock {
    /// 从给定毫秒起（缺省用 [`TIME`]）。
    #[must_use]
    pub fn new(start: u64) -> Rc<FixedClock> {
        Rc::new(FixedClock {
            now: Cell::new(start),
        })
    }

    /// 设为某个值。
    pub fn set(&self, ms: u64) {
        self.now.set(ms);
    }

    /// 推进若干毫秒。
    pub fn advance(&self, delta: u64) {
        self.now.set(self.now.get() + delta);
    }
}

impl ToolClock for FixedClock {
    fn now_ms(&self) -> u64 {
        self.now.get()
    }
}

// ---- mock LLM 适配器 ----

/// 一条脚本响应：一串 chunk，或一次派发失败。
pub enum Script {
    /// 会成功推完的 chunk 序列（最后一条通常是 `finish`）。
    Chunks(Vec<StreamChunk>),
    /// 派发前就失败（模拟适配器 / 闸门拒绝）。
    Fail(LlmError),
}

/// mock LLM 适配器：按脚本队列逐次响应，并记下每份请求。
///
/// 重试策略缺省 `None`（`provider_retry_policy` 回 `None` ⇒ `llm` 服务用默认的 `normal` 策略）；
/// 要 `always` 之类的策略用 [`MockAdapter::set_retry_policy`]（P1-06 / T4 的 `always` 委托用例要它）。
pub struct MockAdapter {
    provider: String,
    scripts: RefCell<VecDeque<Script>>,
    requests: RefCell<Vec<GenerateRequest>>,
    retry_policy: RefCell<Option<dsh_core::llm::ResolvedRetryPolicy>>,
}

impl std::fmt::Debug for MockAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MockAdapter")
            .field("provider", &self.provider)
            .field("pending_scripts", &self.scripts.borrow().len())
            .field("requests", &self.requests.borrow().len())
            .finish()
    }
}

impl MockAdapter {
    /// 造一个空脚本队列的适配器（provider 路由名给 `mock`）。
    #[must_use]
    pub fn new() -> Rc<MockAdapter> {
        Rc::new(MockAdapter {
            provider: MOCK_PROVIDER.to_string(),
            scripts: RefCell::new(VecDeque::new()),
            requests: RefCell::new(Vec::new()),
            retry_policy: RefCell::new(None),
        })
    }

    /// 排一条 chunk 脚本。
    pub fn script(&self, chunks: Vec<StreamChunk>) {
        self.scripts.borrow_mut().push_back(Script::Chunks(chunks));
    }

    /// 排一条「纯文本响应」。
    pub fn script_text(&self, text: &str) {
        self.script(chunk::text_response(text));
    }

    /// 排一条「带一个 tool-call 的响应」。
    pub fn script_tool_call(&self, call_id: &str, name: &str, arguments: &str) {
        self.script(chunk::tool_call_response(call_id, name, arguments));
    }

    /// 排一条派发前失败。
    pub fn script_failure(&self, code: LlmFailureCode, message: &str) {
        self.scripts
            .borrow_mut()
            .push_back(Script::Fail(LlmError::new(LlmFailure::new(message, code))));
    }

    /// 收到的请求（按调用序）。
    #[must_use]
    pub fn requests(&self) -> Vec<GenerateRequest> {
        self.requests.borrow().clone()
    }

    /// 收到的请求数。
    #[must_use]
    pub fn call_count(&self) -> usize {
        self.requests.borrow().len()
    }

    /// 还没消耗的脚本数。
    #[must_use]
    pub fn pending_scripts(&self) -> usize {
        self.scripts.borrow().len()
    }

    /// 定这个适配器的重试策略（`provider_retry_policy` 的回值；`None` = 走服务的默认 `normal` 策略）。
    ///
    /// **必须在 `ctx.llm.register_adapter` 之前调**：策略在注册那一刻被解析进路由，之后改没用。
    pub fn set_retry_policy(&self, policy: Option<dsh_core::llm::ResolvedRetryPolicy>) {
        *self.retry_policy.borrow_mut() = policy;
    }
}

impl LlmAdapter for MockAdapter {
    fn provider_info(&self, provider: &str) -> ProviderInfo {
        ProviderInfo::minimal(provider)
    }

    fn provider_retry_policy(&self, _provider: &str) -> Option<dsh_core::llm::ResolvedRetryPolicy> {
        self.retry_policy.borrow().clone()
    }

    fn resolve_model(&self, provider: &str, model: &str) -> Result<ResolvedModelInfo, LlmError> {
        let mut info = ResolvedModelInfo::minimal(provider, model);
        info.context_window = Some(128_000);
        info.system_prompt_update = Some("in-history".to_string());
        info.reasoning = Some(ReasoningInfo {
            efforts: vec![
                ReasoningEffortInfo {
                    id: "low".to_string(),
                    name: "Low".to_string(),
                    description: None,
                },
                ReasoningEffortInfo {
                    id: "high".to_string(),
                    name: "High".to_string(),
                    description: None,
                },
            ],
            default_effort: None,
        });
        Ok(info)
    }

    fn stream(&self, request: &GenerateRequest, sink: &mut dyn ChunkSink) -> Result<(), LlmError> {
        self.requests.borrow_mut().push(request.clone());
        let Some(script) = self.scripts.borrow_mut().pop_front() else {
            return Err(LlmError::new(LlmFailure::new(
                "the mock adapter has no scripted response left",
                LlmFailureCode::UnknownModel,
            )));
        };
        match script {
            Script::Chunks(chunks) => {
                for chunk in chunks {
                    sink.chunk(chunk)?;
                }
                Ok(())
            }
            Script::Fail(err) => Err(err),
        }
    }
}

/// 脚本构造与文本读取。
pub mod chunk {
    use super::*;

    /// 纯文本响应：`block-start` → `text-delta` → `block-end` → `finish`。
    #[must_use]
    pub fn text_response(text: &str) -> Vec<StreamChunk> {
        vec![
            StreamChunk::BlockStart {
                index: 0,
                block_type: ContentBlockType::Text,
            },
            StreamChunk::TextDelta {
                index: 0,
                text: text.to_string(),
            },
            StreamChunk::BlockEnd {
                index: 0,
                block: ContentBlock::Text(TextBlock {
                    text: text.to_string(),
                    extra: Default::default(),
                }),
            },
            StreamChunk::Finish {
                reason: FinishReason::Stop,
                replay_state: None,
                request_id: None,
                trace_id: None,
            },
        ]
    }

    /// 带一个 tool-call 的响应（`finish = tool-calls`）。
    ///
    /// # Panics
    ///
    /// `call_id` 空串（夹具用法错误）。
    #[must_use]
    pub fn tool_call_response(call_id: &str, name: &str, arguments: &str) -> Vec<StreamChunk> {
        let id = ToolCallId::new(call_id).expect("tool call id");
        vec![
            StreamChunk::BlockStart {
                index: 0,
                block_type: ContentBlockType::ToolCall,
            },
            StreamChunk::ToolCallDelta {
                index: 0,
                id: id.clone(),
                name: Some(name.to_string()),
                arguments_delta: arguments.to_string(),
            },
            StreamChunk::BlockEnd {
                index: 0,
                block: ContentBlock::ToolCall(ToolCallBlock {
                    id,
                    name: name.to_string(),
                    arguments: arguments.to_string(),
                    extra: Default::default(),
                }),
            },
            StreamChunk::Finish {
                reason: FinishReason::ToolCalls,
                replay_state: None,
                request_id: None,
                trace_id: None,
            },
        ]
    }

    /// 一条消息的文本块拼接（断言用）。
    #[must_use]
    pub fn message_text(message: &Message) -> String {
        message
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text(text) => Some(text.text.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("")
    }

    /// 一次流记录里的文本拼起来（`AssistantStreamRecord` 的 text runs）。
    #[must_use]
    pub fn stream_text(records: &[AssistantStreamRecord]) -> String {
        records
            .iter()
            .filter_map(|record| match record {
                AssistantStreamRecord::TextChunks { texts, .. } => Some(texts.join("")),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("")
    }
}

// ---- 装配夹具 ----

/// 装好全链的循环夹具：八个插件 + mock 适配器 + 固定时钟 + 可选执行器端口。
pub struct LoopHarness {
    /// 根上下文。
    pub root: Context,
    /// store 骨架（`ctx.sessionData` / `ctx.sessions`）。
    pub store: StoreHarness,
    /// `ctx.agents`。
    pub registry: Rc<AgentRegistry>,
    /// `agent_loop` 服务。
    pub loop_service: Rc<AgentLoop>,
    /// mock 适配器（脚本队列 + 请求记录）。
    pub mock: Rc<MockAdapter>,
    /// 固定时钟（驱动的时间戳来源；接在 `AGENT_LOOP_CLOCK` 上）。
    pub clock: Rc<FixedClock>,
    /// 队列式手控 spawner（`None` = 端口缺席，`when_idle()` 兜底 inline 驱动）。
    pub spawner: Option<Rc<super::agent_spawner::ManualSpawner>>,
    /// 插件 fiber（保活）。
    pub _fibers: Vec<Fiber>,
}

/// 起一份夹具（**不注** `AGENT_SPAWNER`：驱动走 `when_idle()` 的 inline 兜底）。
#[must_use]
pub fn loop_harness() -> LoopHarness {
    loop_harness_full(json!({}), false, None)
}

/// 起一份夹具并注队列式手控 spawner（要断言「发起即跑」时用）。
#[must_use]
pub fn loop_harness_with_spawner() -> LoopHarness {
    loop_harness_full(json!({}), true, None)
}

/// 起一份夹具，并把 mock 适配器的**重试策略**换成给定那一份（`None` = 服务的默认 `normal` 策略）。
///
/// 策略在 `register_adapter` 那一刻就被解析进路由（`llm/service.rs` 的 `provider_retry_policy`）
/// ⇒ 只能在这里给，**注册之后改适配器没用**（`always` 策略的用例要它）。
#[must_use]
pub fn loop_harness_with_retry_policy(
    policy: Option<dsh_core::llm::ResolvedRetryPolicy>,
) -> LoopHarness {
    loop_harness_full(json!({}), false, policy)
}

/// 起一份夹具：`system-prompt` 的配置按 `prompt_config`（缺省 `{}` = 内建 identity 段生效）。
#[must_use]
pub fn loop_harness_with(prompt_config: JsonValue, with_spawner: bool) -> LoopHarness {
    loop_harness_full(prompt_config, with_spawner, None)
}

fn loop_harness_full(
    prompt_config: JsonValue,
    with_spawner: bool,
    retry_policy: Option<dsh_core::llm::ResolvedRetryPolicy>,
) -> LoopHarness {
    let store = setup_store_in(&Context::root());
    let root = store.root.clone();
    let mut fibers = Vec::new();
    let projection_fiber = root
        .plugin(SessionProjectionPlugin, JsonValue::Null)
        .expect("load session-projection");
    block_on(projection_fiber.await_settled()).expect("session-projection active");
    fibers.push(projection_fiber);
    let llm_fiber = root
        .plugin(LlmServicePlugin, JsonValue::Null)
        .expect("load llm");
    block_on(llm_fiber.await_settled()).expect("llm active");
    fibers.push(llm_fiber);
    let tools_fiber = root
        .plugin(ToolsPlugin, JsonValue::Null)
        .expect("load tools");
    block_on(tools_fiber.await_settled()).expect("tools active");
    fibers.push(tools_fiber);
    let native_fiber = root
        .plugin(
            dsh_core::tool_registry_native::NativeToolRegistryPlugin,
            JsonValue::Null,
        )
        .expect("load native-tool-registry");
    block_on(native_fiber.await_settled()).expect("native-tool-registry active");
    fibers.push(native_fiber);
    let prompt_fiber = root
        .plugin(SystemPromptPlugin, prompt_config)
        .expect("load system-prompt");
    block_on(prompt_fiber.await_settled()).expect("system-prompt active");
    fibers.push(prompt_fiber);
    let registry_fiber = root
        .plugin(AgentRegistryPlugin, JsonValue::Null)
        .expect("load agent-registry");
    block_on(registry_fiber.await_settled()).expect("agent-registry active");
    fibers.push(registry_fiber);
    // 固定时钟接到插件的**现读**端口上（结构评审 major 4）：`chunk.time` 与
    // `RequestFinishPayload.start_time / end_time` 都读它，不读系统时钟。
    let clock = FixedClock::new(TIME);
    {
        let port: Rc<dyn ToolClock> = Rc::clone(&clock) as Rc<dyn ToolClock>;
        root.provide(AGENT_LOOP_CLOCK, Rc::new(port))
            .expect("provide the loop clock");
    }
    let spawner = if with_spawner {
        let spawner = super::agent_spawner::ManualSpawner::new();
        let port: Rc<dyn AgentSpawner> = Rc::clone(&spawner) as Rc<dyn AgentSpawner>;
        root.provide(AGENT_SPAWNER, Rc::new(port))
            .expect("provide the agent spawner");
        Some(spawner)
    } else {
        None
    };
    let loop_fiber = root
        .plugin(AgentLoopPlugin, JsonValue::Null)
        .expect("load agent-loop");
    block_on(loop_fiber.await_settled()).expect("agent-loop active");
    fibers.push(loop_fiber);
    let registry = root.get(&AGENTS).expect("agents service");
    let loop_service = root.get(&AGENT_LOOP).expect("agent_loop service");
    let llm = root.get(&LLM).expect("llm service");
    let mock = MockAdapter::new();
    mock.set_retry_policy(retry_policy);
    llm.register_adapter(
        vec![MOCK_PROVIDER.to_string()],
        Rc::clone(&mock) as Rc<dyn LlmAdapter>,
    )
    .expect("register the mock adapter");
    LoopHarness {
        root,
        store,
        registry,
        loop_service,
        mock,
        clock,
        spawner,
        _fibers: fibers,
    }
}

impl LoopHarness {
    /// 注册一个工具（`ctx.tools.register`）。
    pub fn register_tool(&self, definition: ToolDefinition) {
        let _ = self.register_tool_disposer(definition);
    }

    /// 注册一个工具并交回摘除句柄（工具增删用例用：`disposer.dispose()` 即摘）。
    #[must_use]
    pub fn register_tool_disposer(&self, definition: ToolDefinition) -> cordis_core::Disposer {
        let tools = self.root.get(&TOOLS).expect("tools service");
        tools
            .register(&self.root, Rc::new(definition))
            .expect("register the tool")
    }

    /// 往提示词注册一条**固定文本**的 runtime context（缺省值见 `PromptContext` 的构造）。
    #[must_use]
    pub fn add_context(&self, name: &str, text: &str) -> cordis_core::Disposer {
        let prompt = prompt_service(&self.root);
        prompt
            .context(
                &self.root,
                dsh_core::system_prompt::values::PromptContext::new(name, 1.0, text)
                    .interpolate(false),
            )
            .expect("register the runtime context")
    }

    /// 往提示词注册一条**活文本**的 runtime context（测试改 `value` 就换文本）。
    #[must_use]
    pub fn add_dynamic_context(
        &self,
        name: &str,
        value: Rc<RefCell<String>>,
    ) -> cordis_core::Disposer {
        let prompt = prompt_service(&self.root);
        let text = dsh_core::system_prompt::values::SectionText::Dynamic(Rc::new(
            move |_context: &dsh_core::system_prompt::context::AssembleContext| {
                value.borrow().clone()
            },
        ));
        prompt
            .context(
                &self.root,
                dsh_core::system_prompt::values::PromptContext::new(name, 1.0, text)
                    .interpolate(false),
            )
            .expect("register the runtime context")
    }

    /// 往提示词注册一个段（`system/message` 的贡献）。
    #[must_use]
    pub fn add_section(&self, name: &str, order: f64, text: &str) -> cordis_core::Disposer {
        let prompt = prompt_service(&self.root);
        prompt
            .section(
                &self.root,
                dsh_core::system_prompt::values::PromptSection::new(name, order, text),
            )
            .expect("register the prompt section")
    }

    /// 造一个 Agent（`ctx.agents.create`）：缺省路由 = mock / `mock-a`。
    pub fn create_agent(&self, id: &str) -> Agent {
        self.create_agent_with(id, MOCK_MODEL_A, None)
    }

    /// 造一个 Agent（指定 model 与 reasoning effort）。
    pub fn create_agent_with(&self, id: &str, model: &str, effort: Option<&str>) -> Agent {
        block_on(self.registry.create(CreateAgentOptions {
            id: Some(dsh_core::session::SessionId::new(id).expect("agent id")),
            meta: Some(SessionHeaderMeta::default()),
            start: dsh_core::agent::AgentStartOptions {
                agent_options: Some(LiveOptions::constant(AgentOptions {
                    provider: Some(MOCK_PROVIDER.to_string()),
                    model: Some(model.to_string()),
                    reasoning_effort: effort.map(str::to_owned),
                    max_tokens: None,
                })),
                ..Default::default()
            },
            ..Default::default()
        }))
        .expect("create the agent")
        .into_agent()
    }

    /// 一次 `followup` + 收敛（缺省 inline 驱动；有 spawner 时把队列抽干）。
    pub fn run_turn(&self, agent: &Agent, message: Message) {
        agent.followup(message);
        self.drive(agent);
    }

    /// 把驱动跑到收敛：有 spawner 就抽干队列，再 `when_idle()`。
    pub fn drive(&self, agent: &Agent) {
        if let Some(spawner) = &self.spawner {
            let _ = spawner.drain();
        }
        block_on(agent.when_idle());
    }

    /// 收一个 user message（文本进文本块）。
    pub fn message(&self, id: &str, text: &str) -> Message {
        user_message(id, text)
    }

    /// 这个 Agent 的会话事件名序列（`type`）。
    pub fn event_names(&self, agent: &Agent) -> Vec<String> {
        agent
            .session()
            .own_events()
            .iter()
            .map(|event| event.type_name().to_string())
            .collect()
    }

    /// 事件名序列，去掉给定名字（`agent/inbox/spliced` 这类记账事件不参与语义序断言）。
    pub fn event_names_without(&self, agent: &Agent, skip: &[&str]) -> Vec<String> {
        self.event_names(agent)
            .into_iter()
            .filter(|name| !skip.contains(&name.as_str()))
            .collect()
    }

    /// 这个 Agent 的会话日志（`Rc<SessionEvent>`）。
    pub fn events(&self, agent: &Agent) -> Vec<Rc<SessionEvent>> {
        agent.session().own_events()
    }

    /// 某一类事件的全部 `data`（JSON）。
    pub fn data_of(&self, agent: &Agent, type_name: &str) -> Vec<JsonValue> {
        self.events(agent)
            .iter()
            .filter(|event| event.type_name() == type_name)
            .map(|event| event.data_json())
            .collect()
    }

    /// 这个 Agent 的 `turn/end.reason` 列表（按日志序）。
    pub fn turn_end_reasons(&self, agent: &Agent) -> Vec<JsonValue> {
        self.data_of(agent, "turn/end")
            .iter()
            .map(|data| data.get("reason").cloned().unwrap_or(JsonValue::Null))
            .collect()
    }

    /// 会话里某类事件的第一条 seq。
    pub fn first_seq_of(&self, agent: &Agent, type_name: &str) -> Option<SessionSeq> {
        self.events(agent)
            .iter()
            .find(|event| event.type_name() == type_name)
            .map(|event| event.seq)
    }
}

/// `core` 事件名（断言帮手的中间层：把 `CoreEvent` 的类型名取出来）。
#[must_use]
pub fn core_name(payload: &EventPayload) -> String {
    match payload {
        EventPayload::Core(CoreEvent::TurnStart(_)) => "turn/start".to_string(),
        EventPayload::Core(_) | EventPayload::Opaque { .. } => payload.type_name().to_string(),
    }
}

/// 一条事件的 `user/message` 文本（不是 user/message 或不是核心载荷 ⇒ `None`）。
#[must_use]
pub fn user_text(event: &SessionEvent) -> Option<String> {
    match &event.payload {
        EventPayload::Core(CoreEvent::UserMessage(message)) => Some(chunk::message_text(message)),
        _ => None,
    }
}

/// 一次会话的 `derive_messages()` 的消息（`Rc<Message>` 拷平）。
#[must_use]
pub fn derived(session: &Session) -> Vec<Message> {
    session
        .derive_messages()
        .expect("derive messages")
        .iter()
        .map(|message| (**message).clone())
        .collect()
}

/// `user/message` 的文本列表（按日志序）。
#[must_use]
pub fn user_texts(events: &[Rc<SessionEvent>]) -> Vec<String> {
    events.iter().filter_map(|event| user_text(event)).collect()
}

/// 一条 `turn/end` 的 `reason.kind`。
#[must_use]
pub fn reason_kind(reason: &JsonValue) -> String {
    reason
        .get("kind")
        .and_then(JsonValue::as_str)
        .unwrap_or("<none>")
        .to_string()
}

/// 一份 `AgentOptions` 的快捷构造（mock 路由）。
#[must_use]
pub fn mock_options(model: &str) -> AgentOptions {
    AgentOptions {
        provider: Some(MOCK_PROVIDER.to_string()),
        model: Some(model.to_string()),
        reasoning_effort: None,
        max_tokens: None,
    }
}

/// 一个占位 message（给 `cancel` 之类的断言用）。
#[must_use]
pub fn cancel_cause_user() -> AgentCancelCause {
    AgentCancelCause::User
}

/// 提示词服务的入口（测试里直接注册段 / 变量用）。
#[must_use]
pub fn prompt_service(root: &Context) -> Rc<dsh_core::system_prompt::service::SystemPrompt> {
    root.get(&SYSTEM_PROMPT).expect("systemPrompt service")
}

/// 投影注册表（断言四个投影在册）。
#[must_use]
pub fn projections(root: &Context) -> Rc<dsh_core::session_projection::SessionProjectionRegistry> {
    let projections = root
        .get(&SESSION_PROJECTIONS)
        .expect("sessionProjections service");
    Rc::clone(&*projections)
}

/// 会话服务（测试里开会话 / 断言用）。
#[must_use]
pub fn sessions(root: &Context) -> Rc<dsh_core::session_store::SessionsService> {
    root.get(&SESSIONS).expect("sessions service")
}

/// 会话头（`SessionHeader`）的快捷构造（不要它时写 `SessionHeaderMeta::default()`）。
#[must_use]
pub fn header_meta() -> SessionHeaderMeta {
    SessionHeaderMeta::default()
}

/// 一条 `SessionHeader` 的快捷读取（留作断言入口）。
#[must_use]
pub fn header_of(session: &Session) -> &SessionHeader {
    session.header()
}

/// `SessionSeq` 转 `u64`。
#[must_use]
pub fn seq_value(seq: SessionSeq) -> u64 {
    seq.get()
}
