//! LLM 契约面（P1-03 / T1）：Provider 中立的值、端口与服务。
//!
//! 这一层不认任何服务商、不认任何协议、也不认会话运行时：
//!
//! - **值**：[`chunk`]（7 种流式 chunk / finish reason / replay 信封）、[`failure`]（`LlmFailure`
//!   与 24 码 + `HTTP_<n>` + `Custom`）、[`retry_policy`]（两种模式 + 解析）、[`request`]
//!   （`GenerateRequest` / `RequestMessage`）、[`model_info`]（`ProviderInfo` / `ResolvedModelInfo`）；
//! - **纯算法**：[`classify`]（失败文案的词法判定）、[`content`]（唯一的文本读取器）；
//! - **装配**：[`assembler`]（`BlockAssembler`：按 `index` 累积、`block-end` 冻结、`max-tokens`
//!   裁剪、中断前缀）、[`assistant_stream`]（compact record 的四类 + `Unknown` 透传臂、累加器 /
//!   展开 / 读取器 / `assemble_assistant_stream`）；
//! - **端口**：[`adapter`]（`LlmAdapter` 接缝 + prepared call）、[`sink`]（`ChunkSink`）、
//!   [`service::StreamGate`]（请求前闸门）、[`transport`]（`Transport` 传输接缝 + 读循环的时间语义 +
//!   端点安全；实现不在本 crate，在独立 crate `dsh-transport-ureq`）；
//! - **服务**：[`service`]（`LlmRuntime` 门面：路由 → 适配器注册表 + 闸门链 + prepared call +
//!   归一化 sink；服务键 [`LLM`] = `llm`，由 [`LlmServicePlugin`] 提供）。
//!
//! 请求前闸门的**具体实现**在 `dsh_core::llm_checkpoint`（不在本模块）：本模块只暴露 `StreamGate`
//! 端口与注册口，于是没有会话的宿主也能用 `llm`。
//!
//! 消费方从本模块拿中立类型：`use dsh_core::llm::{GenerateRequest, StreamChunk, LlmFailure, ...}`；
//! P1-01 的 `values` 值类型在这里重新导出（D-P1-01-03）。

// `LlmError` 的形状由方案 §5.3 / §6.2 钉死（`LlmError { failure: LlmFailure, cause }`，
// `LlmFailure` 是进 `llm/retry` 事件载荷的可序列化事实），公开类型不为了 clippy 的 128 字节阈值去
// 包 `Box` 改形；本模块里每个适配器接缝 / 端口 / 服务的 `Result<_, LlmError>` 都是那个形状的传递后果。
// 例外就近关在 `llm` 模块（含子模块），不在 crate 根上关。
#![allow(clippy::result_large_err)]

pub mod adapter;
pub mod assembler;
pub mod assistant_stream;
pub mod chunk;
pub mod classify;
pub mod content;
pub mod failure;
pub mod model_info;
pub mod request;
pub mod retry_policy;
pub mod service;
pub mod sink;
pub mod transport;

pub use adapter::{AdapterStreamFn, LlmAdapter, PreparedAdapterCall, PreparedCall};
pub use chunk::{ContentBlockType, FinishReason, ReplayEnvelope, StreamChunk};
pub use classify::{classify_detail, is_context_window_exceeded, is_quota_exceeded};
pub use content::extract_text_content;
pub use failure::{
    LlmError, LlmFailure, LlmFailureCode, BUILTIN_FAILURE_CODES, DEFAULT_RETRYABLE_CODES,
    RETRY_CHOICE_CODES,
};
pub use model_info::{ProviderInfo, ReasoningEffortInfo, ReasoningInfo, ResolvedModelInfo};
pub use request::{GenerateRequest, RequestMessage};
pub use retry_policy::{
    resolve_retry_policy, BackoffConfig, ResolvedRetryBackoff, ResolvedRetryPolicy,
    RetryPolicyConfig, DEFAULT_INITIAL_DELAY_MS, DEFAULT_JITTER_RATIO, DEFAULT_MAX_DELAY_MS,
    DEFAULT_MAX_RETRIES, MAX_TIMER_DELAY_MS,
};
pub use service::{
    AdapterRegistration, LlmRuntime, LlmServicePlugin, PreflightRegistration, StreamGate, LLM,
};
pub use sink::ChunkSink;
pub use transport::{
    post_checked, read_body, ReadLoopConfig, Transport, TransportError, TransportErrorKind,
    TransportRequest, TransportResponse, DEFAULT_CONNECT_TIMEOUT, DEFAULT_IDLE_TIMEOUT,
    DEFAULT_READ_SLICE, IDLE_WATCHDOG_LABEL,
};

/// P1-01 的 `values` 值类型经 `llm` 重新导出（D-P1-01-03 / 方案 §4.6 妥协 5）：消费方从这里拿
/// 中立的消息 / 内容块 / 用量 / 调用配置 / 工具声明，不必两处各写一遍。
pub use crate::values::{
    AdapterDefaults, CallConfig, ContentBlock, EpochHeader, Message, MessageId, MessageRole,
    MessageSource, TextBlock, TokenUsage, ToolCallId, ToolSchema,
};
