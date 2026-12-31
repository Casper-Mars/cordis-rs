//! `agent` 的值层（方案 §4.1 / §5.4 / §5.5 / §6.1 / §6.3 / §6.5）。
//!
//! **纯数据与端口值，不 `use` 任何服务**（方案 §4.1 末段 / §4.2 规则 1）：这里没有 `ctx.agents`、
//! 没有 `Session` 服务、没有投影注册表、没有 `tools` / `system_prompt`；`LiveOptions` 是唯一的
//! 「活取值」端口。用例 `p106_b1_registry_create_get_list` 里的源码断言看住这条（`values.rs` 不出现
//! `crate::session_store` / `crate::session_data` / `crate::session_projection` / `crate::tools` /
//! `crate::system_prompt` / `crate::llm::service`（也不引驱动层模块）。
//!
//! | 值 | 出处 | 要点 |
//! |---|---|---|
//! | [`AgentOptions`] / [`LiveOptions`] | §5.4 | `AgentOptions` 是**纯数据快照**；活取值由 `LiveOptions` 给（D-P1-06-11） |
//! | [`ModelSelection`] | §5.2 / §5.4 | `provider` / `model` 非空；`reasoning_effort` 缺省就**不出现**（不写 `null`） |
//! | [`AgentStatus`] | §5.4 | 两个值：`idle` / `running`（dispose 不是第三个） |
//! | [`PreStepDecision`] | §5.4 / §6.3 | `reject` / `enter{messages, startsRequestSeries?}` |
//! | [`RequestFinishAction`] / [`RetryRequest`] / [`RequestFinishPayload`] | §5.4 / §6.9 | `None` = 不重试，也是瀑布链尾的默认 |
//! | [`AssistantStreamFrame`] | §5.4 / §6.3 | start / chunk / end 三帧；`revision` 单调、`index` 每次尝试从 0 稠密 |
//! | [`AgentCancelCause`] | §5.4 / §6.10 | 落 `turn/end.reason` 时**只抄这几个字段**（不带运行期字段） |
//! | [`TurnBoundaryProjection`] / [`ModelSelectionProjection`] / [`ModelSelectionProjectionState`] | §5.3 | 两个投影的值形态；**定义**在 [`crate::agent::projection`] / [`crate::agent::model_selection`] |
//! | [`AgentFailure`] | §5.5 | `agent/error` 与 `turn/end.reason{kind:"error"}` 共用的失败事实 |
//! | [`SessionStartSource`] | §5.4 / §7.1 | 四个值保留；本单元只产 `startup` / `resume`（E8） |
//! | [`InboxTarget`] / [`AgentInbox`] | §6.4 | inbox 的两个队列名与**契约面**的 inbox 命令面（驱动层的 `LoopInbox` 实现它，T2） |
//! | [`AgentSpawner`] / [`AGENT_SPAWNER`] | §5.4 / §6.13 | 执行器端口（宿主的接缝）+ 服务键；`spawn_local` 的形状照内核 `LocalSpawner` |
//! | [`AgentMaintenance`] | §6.1 | `AgentFace::run_maintenance` 的对象安全任务形态（见该类型的文档） |
//!
//! **错误码面**（§5.5）：本单元**不新增 `ErrorCode`**（`error.rs` 的 37 条一行不改）。
//! 构造错误的映射（写在这里免得反推）：
//!
//! | 情形 | 码 | 文本 |
//! |---|---|---|
//! | 没有工厂就 create / resume | `session.data_unavailable` | `no agent factory registered (load an agent-loop plugin)` |
//! | `create` 给了 history 输入 | `session.header_invalid` | `ctx.agents.create() starts an empty Session. ...` + 标识串 `AGENT_INVALID_OPTIONS` |
//! | `agent` id 冲突 | `session.store_duplicate_id` | `agent "<id>" is already registered` |
//! | `AgentOptions` / `ModelSelection` 形状不合法 | `session.header_invalid` / `session.message_shape` | 见各构造点 |

use std::fmt;
use std::rc::Rc;

use cordis_core::{LocalBoxFuture, ServiceKey};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::cancel::CancelToken;
use crate::error::{DshError, ErrorCode};
use crate::llm::chunk::{FinishReason, StreamChunk};
use crate::llm::retry_policy::ResolvedRetryPolicy;
use crate::session::{LlmFailure, SessionId, SessionSeq, TurnEndCancelCause};
use crate::values::{CallConfig, MessageId, TokenUsage, UserMessage};

/// `create` 起了带历史输入的会话时的标识串（§5.5 / 上游 `AGENT_INVALID_OPTIONS`）。
pub const AGENT_INVALID_OPTIONS: &str = "AGENT_INVALID_OPTIONS";

/// 没有注册工厂就 create / resume 的文本（§5.5，逐字同上游）。
pub const NO_AGENT_FACTORY_MESSAGE: &str =
    "no agent factory registered (load an agent-loop plugin)";

/// Agent 的路由与输出控制（§5.4）：**纯数据快照**，不带任何「活」的语义。
///
/// 活取值面是 [`LiveOptions`]：每次装配、每次 `model.current()` 各读一次快照并校验
/// （D-P1-06-11：快照与活取值分开，避免「创建期校验」与「活取值」互相打架）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentOptions {
    /// provider 路由（必须有一个在册适配器才能调用）。
    pub provider: Option<String>,
    /// provider 侧的模型 id。
    pub model: Option<String>,
    /// 适配器拥有的推理档位。
    pub reasoning_effort: Option<String>,
    /// 每次调用允许的最大输出 token（必须正整数）。
    pub max_tokens: Option<u32>,
}

impl AgentOptions {
    /// 校验一次快照（§5.4 / D-P1-06-11）：`max_tokens` 必须正整数（上游 `assertAgentOptions`）。
    ///
    /// # Errors
    ///
    /// `session.header_invalid`：`max_tokens == 0`（消息带 agent id 与字段名）。
    pub fn validate(&self, agent: &SessionId) -> Result<(), DshError> {
        if self.max_tokens == Some(0) {
            return Err(DshError::new(
                ErrorCode::HeaderInvalid,
                format!(
                    "agent \"{agent}\" has invalid agent options: \"max_tokens\" must be a positive integer (got 0)"
                ),
            ));
        }
        Ok(())
    }
}

/// 创建入参的**活取值面**（§5.4）：每次读都调一次闭包，拿到当前快照。
///
/// 关闭后才读得到的值不会被缓存 —— 调用方（装配 / `model.current()`）自己决定何时读。
#[derive(Clone)]
pub struct LiveOptions(Rc<dyn Fn() -> AgentOptions>);

impl LiveOptions {
    /// 用活取值闭包构造。
    pub fn new(read: impl Fn() -> AgentOptions + 'static) -> Self {
        LiveOptions(Rc::new(read))
    }

    /// 一份不变快照（静态配置的便捷入口）。
    pub fn constant(options: AgentOptions) -> Self {
        LiveOptions(Rc::new(move || options.clone()))
    }

    /// 读一次当前快照（不校验）。
    pub fn read(&self) -> AgentOptions {
        (self.0)()
    }

    /// 读一次当前快照并校验（§5.4：每次装配、每次 `model.current()` 各读一次并校验）。
    ///
    /// # Errors
    ///
    /// 见 [`AgentOptions::validate`]。
    pub fn validated(&self, agent: &SessionId) -> Result<AgentOptions, DshError> {
        let options = self.read();
        options.validate(agent)?;
        Ok(options)
    }
}

impl fmt::Debug for LiveOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LiveOptions").finish_non_exhaustive()
    }
}

/// 一份完整的模型选择（§5.2 / §5.4）：`provider` 与 `model` 必须非空；
/// `reasoning_effort` 缺省 = 走适配器默认（**不继承上一次**，落盘也不写 `null`）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ModelSelection {
    provider: String,
    model: String,
    reasoning_effort: Option<String>,
}

impl ModelSelection {
    /// 构造一份选择（`reasoning_effort` 给 `None` 就整字段不出现）。
    ///
    /// # Errors
    ///
    /// `session.message_shape`：`provider` / `model` 是空串。
    pub fn new(
        provider: impl Into<String>,
        model: impl Into<String>,
        reasoning_effort: Option<String>,
    ) -> Result<Self, DshError> {
        let provider = provider.into();
        let model = model.into();
        if provider.is_empty() {
            return Err(DshError::new(
                ErrorCode::MessageShape,
                "model selection \"provider\" must be a non-empty string",
            ));
        }
        if model.is_empty() {
            return Err(DshError::new(
                ErrorCode::MessageShape,
                "model selection \"model\" must be a non-empty string",
            ));
        }
        if reasoning_effort.as_deref() == Some("") {
            return Err(DshError::new(
                ErrorCode::MessageShape,
                "model selection \"reasoningEffort\" must be a non-empty string when present",
            ));
        }
        Ok(ModelSelection {
            provider,
            model,
            reasoning_effort,
        })
    }

    /// provider 路由。
    pub fn provider(&self) -> &str {
        &self.provider
    }

    /// provider 侧模型 id。
    pub fn model(&self) -> &str {
        &self.model
    }

    /// 显式推理档位（缺省 = 走适配器默认）。
    pub fn reasoning_effort(&self) -> Option<&str> {
        self.reasoning_effort.as_deref()
    }

    /// 只比路由（provider + model），不比推理档位（上游 `sameRoute`）。
    pub fn same_route(&self, other: &ModelSelection) -> bool {
        self.provider == other.provider && self.model == other.model
    }

    /// 完整相等（缺省 effort 是它自己那个值，上游 `sameModelSelection`）。
    pub fn same_selection(left: Option<&ModelSelection>, right: Option<&ModelSelection>) -> bool {
        match (left, right) {
            (None, None) => true,
            (Some(a), Some(b)) => a == b,
            _ => false,
        }
    }

    /// 落盘形状（`model/selection` 的载荷）：`{provider, model, reasoningEffort?}`。
    pub fn to_json(&self) -> JsonValue {
        let mut object = JsonMap::new();
        object.insert("provider".into(), JsonValue::String(self.provider.clone()));
        object.insert("model".into(), JsonValue::String(self.model.clone()));
        if let Some(effort) = &self.reasoning_effort {
            object.insert("reasoningEffort".into(), JsonValue::String(effort.clone()));
        }
        JsonValue::Object(object)
    }

    /// 从落盘形状读回（`provider` / `model` 必填非空，`reasoningEffort` 可缺省）。
    ///
    /// # Errors
    ///
    /// `session.message_shape`：不是对象 / 缺字段 / 空串 / 有别的键。
    pub fn from_json(value: &JsonValue) -> Result<Self, DshError> {
        let Some(object) = value.as_object() else {
            return Err(DshError::new(
                ErrorCode::MessageShape,
                format!("model selection must be a JSON object, got {value}"),
            ));
        };
        for key in object.keys() {
            if !matches!(key.as_str(), "provider" | "model" | "reasoningEffort") {
                return Err(DshError::new(
                    ErrorCode::MessageShape,
                    format!("model selection has an unexpected field \"{key}\""),
                ));
            }
        }
        let field = |name: &str| -> Result<String, DshError> {
            object
                .get(name)
                .and_then(JsonValue::as_str)
                .map(str::to_owned)
                .ok_or_else(|| {
                    DshError::new(
                        ErrorCode::MessageShape,
                        format!("model selection must have a string \"{name}\", got {value}"),
                    )
                })
        };
        let provider = field("provider")?;
        let model = field("model")?;
        let reasoning_effort = match object.get("reasoningEffort") {
            None => None,
            Some(JsonValue::String(text)) => Some(text.clone()),
            Some(other) => {
                return Err(DshError::new(
                    ErrorCode::MessageShape,
                    format!(
                        "model selection \"reasoningEffort\" must be a string when present, got {other}"
                    ),
                ));
            }
        };
        ModelSelection::new(provider, model, reasoning_effort)
    }
}

/// 一次创建 / 恢复的来源（§5.4 / §7.1）。**四个值都保留**，但本单元只产 `startup` / `resume`
/// （`clear` / `compact` 的发射方属批次 2，账本 §10 例外 E8）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SessionStartSource {
    /// 新起一个会话。
    Startup,
    /// 复开一个已存会话。
    Resume,
    /// 会话清理（本单元不产，E8）。
    Clear,
    /// 会话压缩（本单元不产，E8）。
    Compact,
}

impl SessionStartSource {
    /// 落盘 / 断言用的稳定字符串。
    pub const fn as_str(self) -> &'static str {
        match self {
            SessionStartSource::Startup => "startup",
            SessionStartSource::Resume => "resume",
            SessionStartSource::Clear => "clear",
            SessionStartSource::Compact => "compact",
        }
    }
}

impl fmt::Display for SessionStartSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Agent 的生命周期状态（§5.4）：只有两个；**dispose 不是第三个**。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AgentStatus {
    /// 没有活动在跑。
    Idle,
    /// 唤醒输入已开始可取消的 pre-step 处理，直到驱动器排空 / 收尾 / 检查点。
    Running,
}

impl AgentStatus {
    /// 落盘 / 断言用的稳定字符串。
    pub const fn as_str(self) -> &'static str {
        match self {
            AgentStatus::Idle => "idle",
            AgentStatus::Running => "running",
        }
    }
}

impl fmt::Display for AgentStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `agent/pre-step` 的返回值（§5.4 / §6.3）：否决还是带着这批消息进入这一步。
#[derive(Debug, Clone, PartialEq)]
pub enum PreStepDecision {
    /// 否决这一步（`turn/end{blocked}`）。
    Reject,
    /// 进入这一步；`messages` 是这一步准入的消息（链尾默认 = 认领到的那批）。
    Enter {
        /// 这一步进入模型可见面的消息。
        messages: Vec<crate::values::UserMessage>,
        /// 在本步准入消息之前先开一段新的模型消息系列（只有显式 `true` 才写）。
        starts_request_series: bool,
    },
}

impl PreStepDecision {
    /// 进入这一步（`starts_request_series` 缺省 / `false`）。
    pub fn enter(messages: Vec<crate::values::UserMessage>) -> Self {
        PreStepDecision::Enter {
            messages,
            starts_request_series: false,
        }
    }

    /// 进入这一步并开一段新的请求系列（`startsRequestSeries: true`）。
    pub fn enter_series(messages: Vec<crate::values::UserMessage>) -> Self {
        PreStepDecision::Enter {
            messages,
            starts_request_series: true,
        }
    }

    /// 这批消息（`Reject` 回空）。
    pub fn messages(&self) -> &[crate::values::UserMessage] {
        match self {
            PreStepDecision::Reject => &[],
            PreStepDecision::Enter { messages, .. } => messages,
        }
    }

    /// 是否否决。
    pub fn is_reject(&self) -> bool {
        matches!(self, PreStepDecision::Reject)
    }
}

/// 重发之前要跑的回调（§6.9 的第 3 步）：**拿取消令牌**，取消后不跑、跑起来也能被打断，
/// 失败则这一 turn 失败。
pub type RetryResend =
    Box<dyn FnOnce(CancelToken) -> LocalBoxFuture<'static, Result<(), DshError>>>;

/// 一次尝试结束后「重发」的请求（§5.4）：`before_resend` 是可选的那一步（例如压缩写入）。
pub struct RetryRequest {
    /// 重发前要跑的回调（`None` = 直接重发）。
    pub before_resend: Option<RetryResend>,
}

impl RetryRequest {
    /// 直接重发（不带 `before_resend`）。
    pub fn plain() -> Self {
        RetryRequest {
            before_resend: None,
        }
    }
}

impl fmt::Debug for RetryRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RetryRequest")
            .field("before_resend", &self.before_resend.is_some())
            .finish()
    }
}

/// `agent/request-finish` 的返回值（§5.4 / §6.9）：`None` = 不重试（也是瀑布链尾的默认）。
pub type RequestFinishAction = Option<RetryRequest>;

/// 一次已结束的模型请求尝试（§5.4 / §6.9）：`agent/request-finish` 监听者收到的载荷。
pub struct RequestFinishPayload {
    /// 发出这次请求的 Agent。
    ///
    /// **谁写它**：融合派发器 [`crate::agent::events::agent_events`] 的
    /// `waterfall_request_finish` 在派发前**强制覆盖**这个字段（`payload.agent = 派发器代表的那一个`）
    /// —— 载荷里的 `agent` 与派发用的作用域键不可能分叉（§6.3 / 上游 `dispatch.ts` 的同一条约束）。
    /// 所以调用方给的值**不会被采用**：调用方可以填自己手上那个句柄（同一身份时无差），也可以填任意
    /// 占位句柄 —— 都被覆盖；这条覆盖语义写在 [`crate::agent::events::AgentEvents::waterfall_request_finish`]。
    pub agent: crate::agent::face::Agent,
    /// 包含这次请求的轮次号。
    pub turn: u64,
    /// 包含这次尝试的步号。
    pub step: u64,
    /// 这次尝试在 `agent/assistant-stream` 帧里的 id（`<sessionId>:<n>`，D-P1-06-13）。
    pub attempt_id: String,
    /// 循环发请求时用的调用配置（与 `request/header` 落盘的一致）。
    pub config: CallConfig,
    /// 结束原因；`error` / `aborted` 带适配器边界归一过的失败事实。
    pub reason: FinishReason,
    /// 适配器报的用量（没报就是 `None`）。
    pub usage: Option<TokenUsage>,
    /// 循环把请求交给 `llm` 服务的时刻（注入时钟毫秒）。
    pub start_time: u64,
    /// 循环读完响应流的时刻（注入时钟毫秒；必须不早于 `start_time`）。
    pub end_time: u64,
    /// 服务这次请求的适配器注册上的重试策略。
    pub retry_policy: Option<Rc<ResolvedRetryPolicy>>,
    /// 这个 turn 的取消令牌（`RequestFinishPayload.cancel`）。
    pub cancel: CancelToken,
}

impl fmt::Debug for RequestFinishPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RequestFinishPayload")
            .field("agent", &self.agent.id())
            .field("turn", &self.turn)
            .field("step", &self.step)
            .field("attempt_id", &self.attempt_id)
            .field("config", &self.config)
            .field("reason", &self.reason)
            .field("usage", &self.usage)
            .field("start_time", &self.start_time)
            .field("end_time", &self.end_time)
            .field("has_retry_policy", &self.retry_policy.is_some())
            .field("cancel", &self.cancel)
            .finish()
    }
}

/// `agent/assistant-stream` 的帧（§5.4 / §6.3）：start / chunk / end 三帧。
///
/// `revision` 在一个 Agent 生命期里单调（替换时从 1 重新开始）；`index` 每次尝试从 0 稠密。
// chunk 变体原样带一份 `StreamChunk`（与落盘的嵌入式流同形，不包 Box：帧的形状就是载荷的形状）；
// 大小差是有意的，与 `session::event::EventPayload` 同一处例外。
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum AssistantStreamFrame {
    /// `start`：一次尝试开始。
    Start {
        /// 尝试 id（`<sessionId>:<n>`）。
        attempt_id: String,
        /// 版本号（整生命期单调）。
        revision: u64,
        /// 轮次号。
        turn: u64,
        /// 步号。
        step: u64,
    },
    /// `chunk`：一块增量。
    Chunk {
        /// 尝试 id。
        attempt_id: String,
        /// 版本号。
        revision: u64,
        /// 这次尝试里的稠密零基序号。
        index: u32,
        /// 块时刻（注入时钟毫秒）。
        time: u64,
        /// 适配器吐出的原始块。
        chunk: StreamChunk,
    },
    /// `end`：一次尝试结束（已落盘 or 被丢弃）。
    End {
        /// 尝试 id。
        attempt_id: String,
        /// 版本号。
        revision: u64,
        /// 这次尝试发过的 chunk 帧数。
        index: u32,
        /// 结算方式。
        outcome: StreamEndOutcome,
    },
}

/// `assistant-stream` 的终帧结算方式（§5.4 / §6.3）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEndOutcome {
    /// 已落盘（`assistant/message` 或 `assistant/attempt`），且在通知之前提交。
    Committed {
        /// 落盘的事件类型名。
        event_type: String,
        /// 落盘那条事件的 seq。
        seq: SessionSeq,
    },
    /// 没有落盘、被丢弃。
    Abandoned,
}

/// 取消原因（§5.4 / §6.10）：落 `turn/end.reason.cause` 时**只抄这几个字段**
/// （上游专门拷贝，不带 `stack` 之类运行期字段）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentCancelCause {
    /// 调用方（用户）取消。
    User,
    /// 父 agent 取消。
    Parent,
    /// 所有者拆解。
    Disposed,
    /// 钩子取消（`reason` 抄进 `turn/end`）。
    Hook {
        /// 钩子给的理由文本。
        reason: String,
    },
}

impl AgentCancelCause {
    /// 种类字符串。
    pub fn kind(&self) -> &'static str {
        match self {
            AgentCancelCause::User => "user",
            AgentCancelCause::Parent => "parent",
            AgentCancelCause::Disposed => "disposed",
            AgentCancelCause::Hook { .. } => "hook",
        }
    }

    /// 落盘形状（`{kind, reason?}`）。
    pub fn to_json(&self) -> JsonValue {
        let mut object = JsonMap::new();
        object.insert("kind".into(), JsonValue::String(self.kind().to_string()));
        if let AgentCancelCause::Hook { reason } = self {
            object.insert("reason".into(), JsonValue::String(reason.clone()));
        }
        JsonValue::Object(object)
    }

    /// 落 `turn/end.reason.cause` 时的形态（`TurnEndCancelCause`，P1-01 的既有值）。
    ///
    /// # Errors
    ///
    /// `session.event_envelope`：种类为空（`kind()` 恒非空，此路不可达）。
    pub fn to_turn_end_cause(&self) -> Result<TurnEndCancelCause, DshError> {
        TurnEndCancelCause::from_json(&self.to_json())
    }
}

/// 一次失败的失败事实（§5.5）：`LlmFailure` 原样，或 `{code:"UNKNOWN", message:<错误链文本>}`。
///
/// `agent/error` 与 `turn/end.reason{kind:"error"}` 共用这一份形态（`code = "UNKNOWN"` 的
/// 未知失败走 [`AgentFailure::unknown`]）。
#[derive(Debug, Clone, PartialEq)]
pub enum AgentFailure {
    /// `LlmFailure` 原样（P1-01 的强类型形态）。
    Llm(LlmFailure),
    /// 不带 `LlmFailure` 的失败：`code = "UNKNOWN"` + 错误链文本。
    Unknown {
        /// 错误链文本。
        message: String,
    },
}

impl AgentFailure {
    /// 未知失败（`code = "UNKNOWN"`）。
    pub fn unknown(message: impl Into<String>) -> Self {
        AgentFailure::Unknown {
            message: message.into(),
        }
    }

    /// 机读码（`LlmFailure` 用它自己的码；未知失败恒 `UNKNOWN`）。
    pub fn code(&self) -> &str {
        match self {
            AgentFailure::Llm(failure) => &failure.code,
            AgentFailure::Unknown { .. } => "UNKNOWN",
        }
    }

    /// 人类可读说明。
    pub fn message(&self) -> &str {
        match self {
            AgentFailure::Llm(failure) => &failure.message,
            AgentFailure::Unknown { message } => message,
        }
    }

    /// 落盘形状（`turn/end.reason.error` 的形态）。
    pub fn to_json(&self) -> JsonValue {
        match self {
            AgentFailure::Llm(failure) => serde_json::to_value(failure).unwrap_or(JsonValue::Null),
            AgentFailure::Unknown { message } => {
                let mut object = JsonMap::new();
                object.insert("code".into(), JsonValue::String("UNKNOWN".into()));
                object.insert("message".into(), JsonValue::String(message.clone()));
                JsonValue::Object(object)
            }
        }
    }
}

/// 一轮回合里已记录的回合 / 步边界（§5.3 的 `turnBoundary` v2 投影状态）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnBoundaryProjection {
    /// 开着的那个 turn 的 `turn/start` seq（回合之间是 `None`）。
    pub open_turn_start_seq: Option<SessionSeq>,
    /// 最近一条 `step/start` 的 seq（第一个边界之前是 `None`）。
    pub last_step_start_seq: Option<SessionSeq>,
    /// 最近一次步边界（`step/start` 或 `step/end`）与它的 seq。
    pub last_step_boundary: Option<StepBoundary>,
    /// 最近一条 `turn/start` 的轮次号（第一轮之前是 0）。
    pub last_turn: u64,
}

impl TurnBoundaryProjection {
    /// 初始状态（§5.3）：四个字段的家底。
    pub fn initial() -> Self {
        TurnBoundaryProjection {
            open_turn_start_seq: None,
            last_step_start_seq: None,
            last_step_boundary: None,
            last_turn: 0,
        }
    }
}

/// 最近一次步边界的种类与 seq（§5.3）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StepBoundary {
    /// 边界种类。
    pub kind: StepBoundaryKind,
    /// 边界那条事件的 seq。
    pub seq: SessionSeq,
}

/// 步边界的种类（`step/start` / `step/end`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepBoundaryKind {
    /// `step/start`。
    Start,
    /// `step/end`。
    End,
}

impl StepBoundaryKind {
    /// 稳定字符串（`start` / `end`）。
    pub const fn as_str(self) -> &'static str {
        match self {
            StepBoundaryKind::Start => "start",
            StepBoundaryKind::End => "end",
        }
    }
}

/// `modelSelection` 投影的状态（§5.3 v3）：最近一次请求头用掉的选择 + 还没被用掉的待定选择。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelSelectionProjectionState {
    /// 最近一次记录的模型请求用掉的选择。
    pub last_used: Option<ModelSelection>,
    /// 之后记录、还没被匹配请求用掉的选择。
    pub pending: Option<ModelSelection>,
}

/// `modelSelection` 投影的对外视图（§5.3）：`{lastUsed, next}`，`next = pending ?? lastUsed`。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelSelectionProjection {
    /// 最近一次记录的模型请求用掉的选择。
    pub last_used: Option<ModelSelection>,
    /// 下一个模型步要用的选择。
    pub next: Option<ModelSelection>,
}

impl ModelSelectionProjectionState {
    /// 对外视图（`next = pending ?? lastUsed`，I8）。
    pub fn view(&self) -> ModelSelectionProjection {
        ModelSelectionProjection {
            last_used: self.last_used.clone(),
            next: self.pending.clone().or_else(|| self.last_used.clone()),
        }
    }
}

// ---- 契约面的 inbox 值（§6.4）：两个队列名 + 命令面端口 ----

/// inbox 的两个队列（§5.1 / §6.4）：`next-turn` 在下一个 turn 的边界被认领，`next-step` 在下一步被认领。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InboxTarget {
    /// `next-turn`：排队到下一个 turn。
    NextTurn,
    /// `next-step`：排队到下一个 step（steer / inject）。
    NextStep,
}

impl InboxTarget {
    /// 落盘 / 断言用的稳定字符串（`next-turn` / `next-step`）。
    pub const fn as_str(self) -> &'static str {
        match self {
            InboxTarget::NextTurn => "next-turn",
            InboxTarget::NextStep => "next-step",
        }
    }
}

impl fmt::Display for InboxTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 契约面的 inbox 命令面（§6.4）：`AgentFace::inbox()` 交出来的就是它。
///
/// 实现是驱动层的 `LoopInbox`（T2）；`agent` 不 `use` 驱动层模块（§4.2 规则 1），
/// 所以命令面由**契约层**定形、驱动层实现 —— 与 `AgentFace` 同一条依赖倒置。
///
/// 返回值语义（§6.4，写死）：`splice` 回**被删除的那批消息**（按序）；`append` / `prepend` /
/// `replace` / `remove` 回「**是否真的发生了变更**」（`false` = 无可做、**不落日志**、不发通知）；
/// `claim(target, turn)` 的 `target` 是「这一批要清的队列」（先清 `next-step` 全部，`target == next-turn`
/// 时再取一条），`turn` 是「是否处于 turn 边界」（认领事件里带的那个 turn 号）。
pub trait AgentInbox {
    /// `next-turn` 队列的当前内容（读投影，不缓存）。
    fn next_turn(&self) -> Vec<UserMessage>;
    /// `next-step` 队列的当前内容（读投影，不缓存）。
    fn next_step(&self) -> Vec<UserMessage>;
    /// 两个队列里还有没有活。
    fn has_pending(&self) -> bool;
    /// 追加到 `next-turn` 尾（`false` = 没发生变更）。
    fn append(&self, message: UserMessage) -> bool;
    /// 插到 `next-turn` 头（`false` = 没发生变更）。
    fn prepend(&self, message: UserMessage) -> bool;
    /// 按 id 替换 `next-turn` 里的一条（`false` = 找不到 / 没发生变更）。
    fn replace(&self, id: &MessageId, message: UserMessage) -> bool;
    /// 按 id 删掉 `next-turn` 里的一条（丢弃；`false` = 找不到）。
    fn remove(&self, id: &MessageId) -> bool;
    /// 在 `target` 队列上做一次 splice，回被删除的那批消息（按序）。
    fn splice(
        &self,
        target: InboxTarget,
        start: i64,
        delete_count: u32,
        inserted: Vec<UserMessage>,
    ) -> Vec<UserMessage>;
    /// 清空两个队列（先 `next-step` 再 `next-turn`）。
    fn clear(&self);
    /// 认领：先清 `next-step` 全部，`target == next-turn` 时再取一条（`turn` 是 turn 边界上的轮次号）。
    fn claim(&self, target: InboxTarget, turn: u64) -> Vec<UserMessage>;
    /// 归还认领：turn 在 `step/start` 之前结束 ⇒ 把 claim 还回 `next-turn` 头。
    fn return_claims(&self);
    /// 恢复上次中断留下的 claim（`resume` 时在 `agent/created` 之前）。
    fn restore_interrupted(&self);
}

// ---- 契约面的执行器端口（§5.4 / §6.13）----

/// 宿主的执行器接缝（§6.13，对标 JS 的事件循环）：`wake_driver()` 把 driver 任务交给它。
///
/// 形状照内核的 `LocalSpawner::spawn_local`（`LocalBoxFuture<'static, ()>` 进、`Result` 出），但
/// **由产品层自己定义** —— `cordis-core` 的那个只给内核的 fiber 转移用，对插件不公开。
///
/// **端口是可选项**（§6.14）：`AgentFace` 的 15 个方法一个都不提它；没有端口时驱动退化到
/// `when_idle()` 的 inline 驱动（I15：唤醒位永不到丢）。宿主的实现只包一层：
/// `RuntimeHandle::spawn_local`（P1-14）；测试夹具用队列式手控 spawner。
pub trait AgentSpawner {
    /// 提交一条本地任务：**接受即返回 `Ok(())`**（任务由执行器 poll，不在这里跑）。
    ///
    /// # Errors
    ///
    /// `DshError`：执行器拒绝提交（已关闭 / 队列满等）—— 调用方据此把唤醒位记成 latch。
    fn spawn_local(&self, task: LocalBoxFuture<'static, ()>) -> Result<(), DshError>;
}

/// 服务键：`agentSpawner`（§5.4 / §6.13）。
///
/// **服务键的 Rust 签名与方案 §5.4 的一行差**（与 `tools::approval::APPROVAL` 同一处限制）：
/// `ServiceKey<T>` 只收 `Sized` 的 `T`（内核 `PhantomData<fn() -> T>` + `Rc<T>` 的 downcast 都要求
/// `Sized`），所以键的类型是 `ServiceKey<Rc<dyn AgentSpawner>>` 而不是 `ServiceKey<AgentSpawner>`；
/// 提供方写：
///
/// ```text
/// let port: Rc<dyn AgentSpawner> = Rc::new(HostSpawner(handle));
/// ctx.provide(AGENT_SPAWNER, Rc::new(port))?; // 键按值传（ServiceKey 是 Copy），值要**再包一层** Rc
/// let port: Rc<Rc<dyn AgentSpawner>> = ctx.get(&AGENT_SPAWNER).expect("agentSpawner"); // 消费方读
/// let spawner: &dyn AgentSpawner = port.as_ref();
/// ```
///
/// 与 §6.13 的宿主示例（`ctx.provide(AGENT_SPAWNER, Rc::new(HostSpawner(handle)))`）的差异就这两处：
/// 键是 `Copy` 按值传（不是 `&AGENT_SPAWNER`），值是 `Rc<Rc<dyn AgentSpawner>>`（里层那个 `Rc` 才是
/// 端口对象；同形先例见 `tests/support/tools.rs` 的 `mount_approval`）。`AgentSpawner::spawn_local` 的
/// 签名本身与 §5.4 逐字一致。
pub const AGENT_SPAWNER: ServiceKey<Rc<dyn AgentSpawner>> = ServiceKey::new("agentSpawner");

/// `AgentFace::run_maintenance` 的任务形态（§6.1）：带取消令牌、回一个 future。
///
/// 方案 §6.1 写的是泛型 `run_maintenance<T>(task: impl FnOnce(CancelToken) -> LocalBoxFuture<T>)`，
/// 但**泛型方法没有对象安全**，而契约面必须能以 `Rc<dyn AgentFace>` 存在（§6.1 / §6.14）。
/// 所以任务在契约面上类型擦成回 `Result<(), DshError>`：任务的**错误原样保留**，`T` 由调用方自己
/// 包进闭包捕获（要取回值就在闭包里写进一个 `Rc<RefCell<Option<T>>>` 再读）。维护期语义（只能从
/// 真空闲起、status 仍报 idle、唤醒位延后重放）归驱动（§6.13 / §7.5）。
pub type AgentMaintenance =
    Box<dyn FnOnce(CancelToken) -> LocalBoxFuture<'static, Result<(), DshError>>>;
