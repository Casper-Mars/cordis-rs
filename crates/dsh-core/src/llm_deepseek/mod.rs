//! DeepSeek 适配器（P1-03 / T4 的实现落点）：请求序列化、SSE 分帧与翻译、回放信封、失败归一与静态目录。
//!
//! 文件按职责分（方案 §4.2 的落点）：
//!
//! | 文件 | 职责 |
//! |---|---|
//! | `wire` | Messages 的 wire 形状（请求体 / 消息 / 块 / 工具声明） |
//! | `config` | 连接事实与配置解析（`resolve_options`、端点安全 `allow_insecure_http`） |
//! | `catalog` | 两个内置模型与 `resolve_model` 的能力字段 |
//! | `messages_api` | 端点根补 `/v1`、tool 变更的 beta 名 |
//! | `replay` | `deepseek-messages` v1 信封的造与读（降级 / 跨模型丢弃） |
//! | `sse` | 字节级 SSE 分帧（注释心跳 / CRLF / 逐字节 / 未终止的尾不刷出） |
//! | `translate` | 事件 → 7 种 chunk 的状态机（含 refusal / 空响应 / 提前 EOF / 工具参数校验） |
//! | `serialize` | 请求体（相邻合并 / developer 系统更新 / tool 配对 / thinking 与档位） |
//! | `errors` | HTTP 与 in-band 失败归一、`Retry-After`、响应身份 |
//! | `adapter` | [`DeepSeekAdapter`]（impl `LlmAdapter`）与 [`DeepSeekProvider`] 依赖袋 |
//!
//! 两点边界：
//!
//! - **失败归一的文件叫 `errors`**，不叫 `transport`（D-P1-03-25）：一个是对外的端口
//!   （`llm::transport`），一个是协议侧的失败映射，职责不同；
//! - **不含凭据实现**（T5 的 `llm_deepseek_api_key`）与**重试循环**（T6 的 `llm_retry`）：本模块对
//!   一个 429 只发一次请求；凭据只从 `DeepSeekProvider` 这个抽象拿。

// `LlmError` 的形状由方案 §5.3 钉死（`LlmFailure` + 可选 `cause`），协议层的每个函数都把它当
// `Result<_, LlmError>` 传；不为了 clippy 的 128 字节阈值去包 `Box` 改形。与 `llm` 模块同一条例外，
// 就近关在本模块（含子模块），不在 crate 根上关。
#![allow(clippy::result_large_err)]

pub mod adapter;
pub mod catalog;
pub mod config;
pub mod errors;
pub mod messages_api;
pub mod replay;
pub mod serialize;
pub mod sse;
pub mod translate;
pub mod wire;

pub use adapter::{
    normalize_stream_failure, DeepSeekAdapter, DeepSeekProvider, ReplayDegrade, RequestAuth,
    ANTHROPIC_VERSION, MAX_ERROR_BODY_BYTES, USER_AGENT,
};
pub use catalog::{catalog_model_info, default_models, FLASH_MODEL_ID, PRO_MODEL_ID};
pub use config::{
    resolve_options, DeepSeekCatalogModel, DeepSeekConnection, DeepSeekOptions, ReasoningEffort,
    RequestDefaults, ThinkingMode,
};
pub use errors::{provider_error, response_identity, retry_after_ms, ResponseIdentity};
pub use messages_api::{messages_api_root, messages_url, MESSAGES_TOOL_CHANGES_BETA};
pub use replay::{read_replay, replay_state, ReplayBlock};
pub use sse::SseFramer;
pub use translate::Translator;
pub use wire::WireRequest;
