//! api-key 凭据 provider + 插件（P1-03 / T5 的实现落点）：环境变量取 key、`x-api-key` 注入、
//! `deepseek-official` 路由注册。
//!
//! 文件按职责分（方案 §6.4 的落点）：
//!
//! | 文件 | 职责 |
//! |---|---|
//! | `source` | 凭据来源端口 [`ApiKeySource`] 与缺省的进程环境实现 [`ProcessEnvSource`] |
//! | `options` | 装配选项 [`ApiKeyOptions`]（变量名 / 连接配置 / 传输实现）与缺省变量名 |
//! | `provider` | [`DeepSeekApiKeyProvider`]（impl `DeepSeekProvider`：取 key、注 `x-api-key`、两个凭据码） |
//! | `plugin` | [`DeepSeekApiKeyPlugin`]（`register_adapter(["deepseek-official"], adapter)` + `ctx.effect`） |
//!
//! 三条边界（与方案 §6.4 / §8 第 9 条一致）：
//!
//! - **key 的值不外泄**：错误消息 / `Debug` / 日志里都不出现它（值只进 `x-api-key` 头）；
//! - **不接凭据服务**：`ApiKeySource` 是接缝，`credentials` / `deepseekAuth` 归 P1-09（批次 2）；
//! - **不做 listing、不做匿名 id 头、不写重试、不写计量**（那几件分别在 `llm_deepseek` / `llm_retry` /
//!   `token_meter`）。
//!
//! 端点安全（D-P1-03-19）在 provider 构造这一步判：`allow_insecure_http` 缺省 `false`，明文 `http://`
//! 的 `base_url` ⇒ `INVALID_CONFIG`，适配器都装不起来、一次传输都不发；显式放行后同 URL 照发（回环用例
//! 走 `crates/dsh-transport-ureq/tests/loopback.rs` 的那条端到端）。

// `LlmError` 的形状由方案 §5.3 钉死（`LlmFailure` + 可选 `cause`），凭据面的每个函数都把它当
// `Result<_, LlmError>` 传；不为了 clippy 的 128 字节阈值去包 `Box` 改形。与 `llm` / `llm_deepseek`
// 同一条例外，就近关在本模块（含子模块），不在 crate 根上关。
#![allow(clippy::result_large_err)]

pub mod options;
pub mod plugin;
pub mod provider;
pub mod source;

pub use options::{ApiKeyOptions, DEFAULT_API_KEY_ENV};
pub use plugin::{DeepSeekApiKeyPlugin, PROVIDER_ROUTE};
pub use provider::{DeepSeekApiKeyProvider, API_KEY_HEADER, PROVIDER_NAME};
pub use source::{ApiKeySource, ProcessEnvSource};
