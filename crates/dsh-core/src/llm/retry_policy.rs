//! 重试策略的配置与解析（P1-03 方案 §5.4）：`RetryPolicyConfig` / `ResolvedRetryPolicy`。
//!
//! 两种模式（`normal` / `always`），字段与缺省值逐项对上游 `retry-policy.ts`：
//! 缺省 `normal`、5 次、6 个缺省可重试码、500 / 10000 / 0.1。`resolve_retry_policy` 校验
//! 交叉字段与范围，返回冻结的值；`ResolvedRetryPolicy` 是捕获在注册里的不变值（prepared call 也带上它）。

use std::collections::BTreeSet;

use serde_json::{json, Value as JsonValue};

use super::failure::{LlmError, LlmFailure, LlmFailureCode, DEFAULT_RETRYABLE_CODES};

/// 缺省 `maxRetries`（`normal` 模式）。
pub const DEFAULT_MAX_RETRIES: u64 = 5;
/// 缺省 `backoff.initialDelayMs`（毫秒）。
pub const DEFAULT_INITIAL_DELAY_MS: f64 = 500.0;
/// 缺省 `backoff.maxDelayMs`（毫秒）。
pub const DEFAULT_MAX_DELAY_MS: f64 = 10_000.0;
/// 缺省 `backoff.jitterRatio`。
pub const DEFAULT_JITTER_RATIO: f64 = 0.1;
/// 延迟上限（毫秒；与上游定时器上限同值）。
pub const MAX_TIMER_DELAY_MS: f64 = 2_147_483_647.0;

fn policy_error(detail: impl AsRef<str>) -> LlmError {
    LlmError::new(LlmFailure::new(
        format!("retry policy: {}", detail.as_ref()),
        LlmFailureCode::InvalidConfig,
    ))
}

/// 退避配置（两模式共用）：三个字段都可缺（缺省走上面的常数）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BackoffConfig {
    /// 初始本地退避延迟（毫秒）。
    pub initial_delay_ms: Option<f64>,
    /// 本地调度或接受提供方延迟的上界（毫秒）。
    pub max_delay_ms: Option<f64>,
    /// 对称抖动比例（0–1）。
    pub jitter_ratio: Option<f64>,
}

/// 提供方配置的重试策略（两种模式）。
#[derive(Debug, Clone, PartialEq)]
pub enum RetryPolicyConfig {
    /// `normal`：只重试配置的瞬时码，次数有界。
    Normal {
        /// 首次请求之后最多重试几次（缺省 5）。
        max_retries: Option<u64>,
        /// 可重试的稳定失败码（缺省 6 个）。
        retryable_codes: Option<Vec<String>>,
        /// 退避配置。
        backoff: Option<BackoffConfig>,
    },
    /// `always`：每个模型请求失败都重试（无界）。
    Always {
        /// 退避配置。
        backoff: Option<BackoffConfig>,
    },
}

fn parse_backoff(value: &JsonValue) -> Result<BackoffConfig, LlmError> {
    let Some(object) = value.as_object() else {
        return Err(policy_error("backoff must be an object"));
    };
    for key in object.keys() {
        if !matches!(
            key.as_str(),
            "initialDelayMs" | "maxDelayMs" | "jitterRatio"
        ) {
            return Err(policy_error(format!("backoff: unknown key \"{key}\"")));
        }
    }
    let number = |key: &str| -> Result<Option<f64>, LlmError> {
        match object.get(key) {
            None => Ok(None),
            Some(value) => value
                .as_f64()
                .map(Some)
                .ok_or_else(|| policy_error(format!("backoff.{key} must be a number"))),
        }
    };
    Ok(BackoffConfig {
        initial_delay_ms: number("initialDelayMs")?,
        max_delay_ms: number("maxDelayMs")?,
        jitter_ratio: number("jitterRatio")?,
    })
}

impl RetryPolicyConfig {
    /// 空配置的 `normal`（全部走缺省）。
    pub fn normal() -> Self {
        RetryPolicyConfig::Normal {
            max_retries: None,
            retryable_codes: None,
            backoff: None,
        }
    }

    /// 空配置的 `always`（退避走缺省）。
    pub fn always() -> Self {
        RetryPolicyConfig::Always { backoff: None }
    }

    /// 从 JSON 解析（拒绝未知键；缺 `mode` 取缺省 `normal`；`always` 模式保留但忽略
    /// `maxRetries` / `retryableCodes`，与上游「切模式后配置残留的旧字段被忽略」同口径）。
    pub fn from_json(value: &JsonValue) -> Result<Self, LlmError> {
        let Some(object) = value.as_object() else {
            return Err(policy_error("retry policy must be a JSON object"));
        };
        for key in object.keys() {
            if !matches!(
                key.as_str(),
                "mode" | "maxRetries" | "retryableCodes" | "backoff"
            ) {
                return Err(policy_error(format!("unknown key \"{key}\"")));
            }
        }
        // 缺 `mode` ⇒ 缺省 `normal`（方案 §5.4 的缺省）；给了但不是字符串、或不是那两个值 ⇒ 拒。
        let mode = match object.get("mode") {
            None => "normal",
            Some(JsonValue::String(mode)) => mode.as_str(),
            Some(_) => return Err(policy_error("mode must be \"normal\" or \"always\"")),
        };
        let backoff = match object.get("backoff") {
            None => None,
            Some(value) => Some(parse_backoff(value)?),
        };
        match mode {
            "normal" => {
                let max_retries = match object.get("maxRetries") {
                    None => None,
                    Some(value) => Some(parse_safe_integer(value, "maxRetries")?),
                };
                let retryable_codes = match object.get("retryableCodes") {
                    None => None,
                    Some(value) => {
                        let Some(items) = value.as_array() else {
                            return Err(policy_error("retryableCodes must be an array"));
                        };
                        let mut codes = Vec::with_capacity(items.len());
                        for item in items {
                            match item.as_str() {
                                Some(code) => codes.push(code.to_string()),
                                None => {
                                    return Err(policy_error(
                                        "retryableCodes must contain only non-empty strings",
                                    ))
                                }
                            }
                        }
                        Some(codes)
                    }
                };
                Ok(RetryPolicyConfig::Normal {
                    max_retries,
                    retryable_codes,
                    backoff,
                })
            }
            "always" => Ok(RetryPolicyConfig::Always { backoff }),
            _ => Err(policy_error("mode must be \"normal\" or \"always\"")),
        }
    }
}

/// 安全整数字段（非负、不超过 2^53−1）。
fn parse_safe_integer(value: &JsonValue, field: &str) -> Result<u64, LlmError> {
    const MAX_SAFE_INTEGER: u64 = 9_007_199_254_740_991;
    match value.as_u64() {
        Some(number) if number <= MAX_SAFE_INTEGER => Ok(number),
        _ => Err(policy_error(format!(
            "{field} must be a non-negative safe integer"
        ))),
    }
}

/// 与上游 `resolveRetryPolicy` 同形的选项（缺省 `normal`）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResolvedRetryBackoff {
    /// 初始本地退避延迟（毫秒）。
    pub initial_delay_ms: f64,
    /// 延迟上界（毫秒）。
    pub max_delay_ms: f64,
    /// 对称抖动比例。
    pub jitter_ratio: f64,
}

/// 解析并冻结的重试策略（捕获在注册里；prepared call 也带上它）。
#[derive(Debug, Clone, PartialEq)]
pub enum ResolvedRetryPolicy {
    /// 有界的瞬时码重试。
    Normal {
        /// 最大重试次数（首次请求之后）。
        max_retries: u64,
        /// 可重试的稳定失败码（保持配置顺序）。
        retryable_codes: Vec<String>,
        /// 退避。
        backoff: ResolvedRetryBackoff,
    },
    /// 无界重试（每个失败都重试）。
    Always {
        /// 退避。
        backoff: ResolvedRetryBackoff,
    },
}

impl ResolvedRetryPolicy {
    /// 模式名（`"normal"` / `"always"`）。
    pub fn mode_str(&self) -> &'static str {
        match self {
            ResolvedRetryPolicy::Normal { .. } => "normal",
            ResolvedRetryPolicy::Always { .. } => "always",
        }
    }

    /// 退避配置。
    pub fn backoff(&self) -> &ResolvedRetryBackoff {
        match self {
            ResolvedRetryPolicy::Normal { backoff, .. }
            | ResolvedRetryPolicy::Always { backoff } => backoff,
        }
    }

    /// `maxRetries`（只有 `normal` 有）。
    pub fn max_retries(&self) -> Option<u64> {
        match self {
            ResolvedRetryPolicy::Normal { max_retries, .. } => Some(*max_retries),
            ResolvedRetryPolicy::Always { .. } => None,
        }
    }

    /// 可重试码清单（只有 `normal` 有）。
    pub fn retryable_codes(&self) -> Option<&[String]> {
        match self {
            ResolvedRetryPolicy::Normal {
                retryable_codes, ..
            } => Some(retryable_codes),
            ResolvedRetryPolicy::Always { .. } => None,
        }
    }

    /// 某个码在这条策略下是否可重试：`normal` 看清单，`always` 一律可重试。
    pub fn is_retryable(&self, code: &LlmFailureCode) -> bool {
        match self {
            ResolvedRetryPolicy::Normal {
                retryable_codes, ..
            } => retryable_codes
                .iter()
                .any(|listed| listed == &code.as_str()),
            ResolvedRetryPolicy::Always { .. } => true,
        }
    }

    /// 策略键（规范化 JSON：`normal` 为
    /// `[mode, maxRetries, 排序后的 retryableCodes, initialDelayMs, maxDelayMs, jitterRatio]`，
    /// `always` 为四元组）——跨语言比对与重试状态账的键。
    ///
    /// 整数值的退避字段写成**整数字面量**（`500` / `10000` / `0`），与上游 `JSON.stringify` 的
    /// 写法一致（`500.0` 与 `500` 会把同一条策略拆成两个键，跨语言续跑就取不到 `previous`）；
    /// 小数沿用 `serde_json` 的普通写法（`0.1`）。（数字写法由模块内的 `policy_key_number` 归一。）
    pub fn policy_key(&self) -> String {
        let value = match self {
            ResolvedRetryPolicy::Normal {
                max_retries,
                retryable_codes,
                backoff,
            } => {
                let mut codes = retryable_codes.clone();
                codes.sort();
                json!([
                    "normal",
                    max_retries,
                    codes,
                    policy_key_number(backoff.initial_delay_ms),
                    policy_key_number(backoff.max_delay_ms),
                    policy_key_number(backoff.jitter_ratio)
                ])
            }
            ResolvedRetryPolicy::Always { backoff } => {
                json!([
                    "always",
                    policy_key_number(backoff.initial_delay_ms),
                    policy_key_number(backoff.max_delay_ms),
                    policy_key_number(backoff.jitter_ratio)
                ])
            }
        };
        value.to_string()
    }
}

/// 策略键里的数字写法：有限且整数值的 `f64` 写成整数字面量（`500` / `10000` / `0`），与上游
/// `JSON.stringify` 的写法一致（跨语言的键串相等）；其余沿用 `serde_json` 的写法（`0.1`）；
/// 非有限值写成 `null`（与旧行为同，`resolve_retry_policy` 不会产出非有限值）。
fn policy_key_number(value: f64) -> JsonValue {
    if value.is_finite() && value.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&value)
    {
        JsonValue::from(value as u64)
    } else {
        json!(value)
    }
}

fn resolve_backoff(config: Option<&BackoffConfig>) -> Result<ResolvedRetryBackoff, LlmError> {
    let initial = config
        .and_then(|backoff| backoff.initial_delay_ms)
        .unwrap_or(DEFAULT_INITIAL_DELAY_MS);
    let max = config
        .and_then(|backoff| backoff.max_delay_ms)
        .unwrap_or(DEFAULT_MAX_DELAY_MS);
    let jitter = config
        .and_then(|backoff| backoff.jitter_ratio)
        .unwrap_or(DEFAULT_JITTER_RATIO);
    if !initial.is_finite() || initial <= 0.0 || initial > MAX_TIMER_DELAY_MS {
        return Err(policy_error(format!(
            "backoff.initialDelayMs must be a positive finite number no greater than {MAX_TIMER_DELAY_MS}"
        )));
    }
    if !max.is_finite() || max <= 0.0 || max > MAX_TIMER_DELAY_MS {
        return Err(policy_error(format!(
            "backoff.maxDelayMs must be a positive finite number no greater than {MAX_TIMER_DELAY_MS}"
        )));
    }
    if initial > max {
        return Err(policy_error(
            "backoff.initialDelayMs must be less than or equal to maxDelayMs",
        ));
    }
    if !jitter.is_finite() || !(0.0..=1.0).contains(&jitter) {
        return Err(policy_error("backoff.jitterRatio must be between 0 and 1"));
    }
    Ok(ResolvedRetryBackoff {
        initial_delay_ms: initial,
        max_delay_ms: max,
        jitter_ratio: jitter,
    })
}

/// 校验、补缺省并冻结一条重试策略；`None` = 缺省 `normal`。
///
/// 拒绝面（码恒 `INVALID_CONFIG`，消息带字段名）：`maxRetries` 非安全整数 / 为负、
/// `retryableCodes` 空 / 含空串 / 有重复、退避字段越界或非有限、`initialDelayMs > maxDelayMs`。
pub fn resolve_retry_policy(
    config: Option<&RetryPolicyConfig>,
) -> Result<ResolvedRetryPolicy, LlmError> {
    let Some(config) = config else {
        return Ok(ResolvedRetryPolicy::Normal {
            max_retries: DEFAULT_MAX_RETRIES,
            retryable_codes: DEFAULT_RETRYABLE_CODES
                .iter()
                .map(|code| code.to_string())
                .collect(),
            backoff: resolve_backoff(None)?,
        });
    };
    match config {
        RetryPolicyConfig::Normal {
            max_retries,
            retryable_codes,
            backoff,
        } => {
            let max_retries = max_retries.unwrap_or(DEFAULT_MAX_RETRIES);
            let retryable_codes = retryable_codes.clone().unwrap_or_else(|| {
                DEFAULT_RETRYABLE_CODES
                    .iter()
                    .map(|code| code.to_string())
                    .collect()
            });
            if retryable_codes.is_empty() {
                return Err(policy_error("retryableCodes must not be empty"));
            }
            if retryable_codes.iter().any(|code| code.is_empty()) {
                return Err(policy_error(
                    "retryableCodes must contain only non-empty strings",
                ));
            }
            let mut seen = BTreeSet::new();
            for code in &retryable_codes {
                if !seen.insert(code.clone()) {
                    return Err(policy_error("retryableCodes must not contain duplicates"));
                }
            }
            Ok(ResolvedRetryPolicy::Normal {
                max_retries,
                retryable_codes,
                backoff: resolve_backoff(backoff.as_ref())?,
            })
        }
        RetryPolicyConfig::Always { backoff } => Ok(ResolvedRetryPolicy::Always {
            backoff: resolve_backoff(backoff.as_ref())?,
        }),
    }
}
