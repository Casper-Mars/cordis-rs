//! 按 provider 路由的重试（P1-03 方案 §5.4 / §6.5 / §7.3；账本 P103-B29–B31）。
//!
//! 本模块只放**纯值、纯算法与状态账**：不碰网络、不发请求、不挂 timer、不 append 事件、
//! 不注册投影。三块各一个文件：
//!
//! - [`payload`]：`llm/retry` 与 `llm/retry-started` 的持久载荷形状（`RetryId` 不透明串、
//!   两种 `mode` 的 union、严格读回）；
//! - [`plan`]：`plan_retry` 纯决策（可重试码 / 次数上界 / `providerRetryAfterMs` 优先与上界 /
//!   本地指数退避 + 对称抖动 / `retryId` 序列复用）与 `policyKey` 规范化；
//! - [`state`]：`RetryState` 状态账（按 `(provider, policyKey)` 记 `{ retry, retryId }`）与
//!   `apply_llm_retry_event` 纯转移。
//!
//! **谁驱动**（§6.5 的接缝表）：`plan_retry` 由 **P1-06 的 agent loop** 在「请求失败」的扩展点
//! 调用；append `llm/retry`、可取消等待（`CancelToken` + timer）与 append `llm/retry-started`
//! 都归 P1-06。**重试不在适配器里**：适配器只分类、策略只声明、决策只由 `plan_retry` 产生——
//! 本模块的源码里没有任何 `Transport` / 请求 / timer / 事件 append（用例
//! `p1_03_ac3_retry_not_in_adapter` 按源码断言）。
//!
//! **投影**：投影键 `llmRetry`（[`LLM_RETRY_PROJECTION_KEY`]）、状态版本 `1`
//! （[`LLM_RETRY_STATE_VERSION`]）；本模块**不注册**投影（注册是 P1-06 插件的事，只给纯函数与
//! 形状）。
//!
//! ## 与方案 §6.5 草图的三处口径（写进回执，不是漏项）
//!
//! 1. `RetryPlan.max_retries` 跟 T1 的
//!    [`ResolvedRetryPolicy::max_retries`](crate::llm::ResolvedRetryPolicy::max_retries) 走 `u64`（草图写
//!    `Option<u32>`；配置的 `maxRetries` 允许到 2^53−1，u32 会截断，Rust 侧不截断）；`retry`
//!    仍是 `u32`（草图形状）。
//! 2. `delay_ms` 是 `u64`（草图形状）：本地退避的浮点结果**向上取整**到整毫秒（与 T1 的
//!    `LlmFailure::with_provider_retry_after_ms` 同口径）；上游记的是浮点毫秒，差 < 1 ms
//!    （`delayMs` 取整单记一条 §10 例外 —— 账本第 18 行；`policyKey` 已与 `JSON.stringify` 同形，
//!    不是例外，T9 已登记）。
//! 3. `apply_llm_retry_event` 是 §6.5 的签名（回 `RetryState`，读不懂的载荷原样返回）；另给
//!    [`try_apply_llm_retry_event`] 为严格版（坏载荷回 `session.log_corrupt`，与 P1-02 关系账本
//!    对 `llm/retry` 坏载荷的码同口径，不新增码）。
//!
//! `policyKey` 的规范化只有唯一一份实现：T1 的
//! [`ResolvedRetryPolicy::policy_key`](crate::llm::ResolvedRetryPolicy::policy_key)；本模块的
//! [`policy_key`] 只是转发。**整数值的退避写成整数字面量**（`500` / `10000` / `0`）、小数
//! 沿用 serde_json 写法（`0.1`）——与上游 `JSON.stringify` 的写法一致，跨语言键串相等（这条
//! 归一经 Leader 授权改了 `llm/retry_policy.rs` 的 `policy_key` 这一处）。`delay_ms` 仍是整
//! 毫秒（向上取整，上游记浮点毫秒，差 < 1 ms）：**`delayMs` 取整单独记一条 §10 例外**（账本
//! `docs/parity-p1.md` §10 第 18 行，T9 已登记）；`policyKey` 不是例外。

pub mod payload;
pub mod plan;
pub mod state;

pub use payload::{
    LlmRetryEventData, LlmRetryStartedEventData, RetryId, LLM_RETRY_EVENT_TYPE,
    LLM_RETRY_STARTED_EVENT_TYPE,
};
pub use plan::{plan_retry, policy_key, RetryPlan};
pub use state::{apply_llm_retry_event, try_apply_llm_retry_event, RetryState, RetryStateEntry};

/// 投影键（方案 §5.4 / 上游 `llmRetry` 投影）：`llmRetry`。
pub const LLM_RETRY_PROJECTION_KEY: &str = "llmRetry";
/// 投影状态的持久化形态版本（方案 §5.4）：`1`。
pub const LLM_RETRY_STATE_VERSION: u64 = 1;
