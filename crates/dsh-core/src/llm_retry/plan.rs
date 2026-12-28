//! `plan_retry`：按 provider 策略做重试决策（P1-03 方案 §6.5 / §7.3；账本 P103-B30）。
//!
//! 纯函数：不读时钟、不读随机（随机样本与 `RetryId` 都由调用方注入）、不发请求、不 append 事件。
//! 规则逐条照 §6.5 的表（与上游 `llm-retry/src/index.ts` 的 `recover` / `localDelay` 同形）：
//!
//! | 规则 | 内容 |
//! |---|---|
//! | 可不可重试 | `normal` 只看 `retryableCodes`（[`ResolvedRetryPolicy::is_retryable`]）；`always` 都重试 |
//! | 次数 | `normal`：`previous.retry >= maxRetries` ⇒ 不重试；否则 `retry = previous.retry + 1` |
//! | 延迟 | `providerRetryAfterMs` 有效（`> 0`）且不超过 `maxDelayMs` ⇒ 直接用它；超过上界时 `normal` ⇒ 不重试、`always` ⇒ 退回本地退避；没有它 ⇒ 本地退避 |
//! | 本地退避 | `min(min(initial * 2^(retry-1), maxDelay) * jitter, maxDelay)`，`jitter = 1 - r + 2r * random()`；`random()` 是 `[0,1]` 的注入样本，越界 / 非有限样本钳到 `[0,1]`（不把 NaN 写进 `delay_ms`） |
//! | id | `previous.retryId` 有就复用（同一序列，不调 `new_id`），否则调 `new_id` |
//!
//! **不在这里的两件**：取消检查（上游 `signal.aborted`）与 `always` 先委托下游恢复（上游
//! `recover` 里先 `next()` 再兜底）——它们是 P1-06 扩展点的编排，本函数只做策略决策。
//!
//! 取舍（写进回执）：
//! - `delay_ms: u64`（草图形状）：本地退避的浮点结果**向上取整**到整毫秒（与 T1 的
//!   `LlmFailure::with_provider_retry_after_ms` 同口径，宁可多等不到 1 ms 也不少等）；上游记浮点。
//! - `max_retries: Option<u64>`（跟 T1 的 `ResolvedRetryPolicy::max_retries()`；草图写的
//!   `Option<u32>` 会截断，不采纳）；`retry: u32` 保持草图形状，`previous.retry + 1` 用饱和加法。

use crate::llm::{LlmFailure, ResolvedRetryBackoff, ResolvedRetryPolicy};

use super::payload::RetryId;
use super::state::RetryStateEntry;

/// 策略键（规范化 JSON）：照 T1 的 [`ResolvedRetryPolicy::policy_key`]（仓内唯一一份定义）。
///
/// `normal` = `[mode, maxRetries, 排序后的 retryableCodes, initialDelayMs, maxDelayMs, jitterRatio]`
/// （六个元素）；`always` = 四元组 `[mode, initialDelayMs, maxDelayMs, jitterRatio]`。码表只认
/// 排序后的顺序（配置写法不同、键相同）。
pub fn policy_key(policy: &ResolvedRetryPolicy) -> String {
    policy.policy_key()
}

/// `plan_retry` 的决策：重试（带排程）或不重试。
#[derive(Debug, Clone, PartialEq)]
pub enum RetryPlan {
    /// 重试：第几次、这条链的身份、等多久；`normal` 另带 `max_retries`（`always` 是 `None`）。
    Retry {
        /// 第几次重试（从 1 起）。
        retry: u32,
        /// 重试链身份（`previous` 有就复用，否则 `new_id()` 新建）。
        retry_id: RetryId,
        /// 等待毫秒（`llm/retry.delayMs`）。
        delay_ms: u64,
        /// 次数上界（`normal` 带、`always` 不带）。
        max_retries: Option<u64>,
    },
    /// 不重试：把失败交回调用方。
    NoRetry,
}

impl RetryPlan {
    /// 这条决策是不是「重试」。
    pub fn is_retry(&self) -> bool {
        matches!(self, RetryPlan::Retry { .. })
    }
}

/// 按 provider 策略对一次失败做重试决策（纯函数；见模块文档的规则表）。
///
/// `previous` 是状态账里 `(provider, policyKey)` 那条（没有就 `None`）；`random` 给 `[0,1]` 的
/// 样本（只在用本地退避时调一次）；`new_id` 只在 `previous` 没有 `retryId` 时调一次。
pub fn plan_retry(
    policy: &ResolvedRetryPolicy,
    failure: &LlmFailure,
    previous: Option<&RetryStateEntry>,
    random: &mut dyn FnMut() -> f64,
    new_id: &mut dyn FnMut() -> RetryId,
) -> RetryPlan {
    if !policy.is_retryable(&failure.code) {
        return RetryPlan::NoRetry;
    }
    let previous_retry = previous.map(|entry| entry.retry).unwrap_or(0);
    let max_retries = policy.max_retries();
    if let Some(max_retries) = max_retries {
        if u64::from(previous_retry) >= max_retries {
            return RetryPlan::NoRetry;
        }
    }
    let retry = previous_retry.saturating_add(1);
    let backoff = policy.backoff();
    let delay_ms = match failure.provider_retry_after_ms {
        Some(after) if after > 0 => {
            if (after as f64) > backoff.max_delay_ms {
                // 超过上界：normal 不重试，always 退回本地退避（上游同）。
                if max_retries.is_some() {
                    return RetryPlan::NoRetry;
                }
                local_delay_ms(backoff, retry, random)
            } else {
                after
            }
        }
        _ => local_delay_ms(backoff, retry, random),
    };
    let retry_id = match previous {
        Some(entry) => entry.retry_id.clone(),
        None => new_id(),
    };
    RetryPlan::Retry {
        retry,
        retry_id,
        delay_ms,
        max_retries,
    }
}

/// 本地退避：`min(min(initial * 2^(retry-1), maxDelay) * jitter, maxDelay)`，向上取整成整毫秒。
fn local_delay_ms(
    backoff: &ResolvedRetryBackoff,
    retry: u32,
    random: &mut dyn FnMut() -> f64,
) -> u64 {
    // 上游把指数钳到 1024；2^1024 在 f64 是 inf，随后被 maxDelayMs 截住。
    let exponent = retry.saturating_sub(1).min(1024) as i32;
    let exponential = (backoff.initial_delay_ms * 2f64.powi(exponent)).min(backoff.max_delay_ms);
    let jitter = 1.0 - backoff.jitter_ratio + 2.0 * backoff.jitter_ratio * sample(random());
    let delay = (exponential * jitter).min(backoff.max_delay_ms);
    delay.max(0.0).ceil() as u64
}

/// 抖动样本：约定 `[0,1]`；越界钳到边界、非有限按 `0`（不让 NaN 变成 `delay_ms`）。
fn sample(raw: f64) -> f64 {
    if raw.is_finite() {
        raw.clamp(0.0, 1.0)
    } else {
        0.0
    }
}
