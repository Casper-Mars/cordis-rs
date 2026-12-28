//! `llm/retry` 与 `llm/retry-started` 的持久载荷形状（P1-03 方案 §5.4 / §6.5；P103-B31）。
//!
//! 落盘形状逐键照 §5.4（camelCase；事件名是 66 词表里的既有名字）：
//!
//! ```text
//! llm/retry          { retryId, turn, step, provider, mode, policyKey,
//!                      retry, maxRetries?, delayMs, failure: LlmFailure }
//! llm/retry-started  { retryId, turn, step, retry }
//! ```
//!
//! `maxRetries` 只在 `mode = normal` 出现（与上游 `LlmRetryEventData` 的两个 union 分支一致）。
//! 写入侧由值构造（[`LlmRetryEventData::from_plan`] / 直接构造）+ [`LlmRetryEventData::to_json`]，
//! 形状构造出来就不会写岔；读回走 [`LlmRetryEventData::from_json`]（严格：缺字段 / 多字段 /
//! 类型不对 / `mode` 与 `maxRetries` 不配 / 空身份串都拒，码 `session.log_corrupt`——与 P1-02
//! 关系账本对 `llm/retry` 坏载荷的码同口径，不新增码）。
//!
//! `failure` 用的是 T1 的可序列化失败事实 [`crate::llm::LlmFailure`]（camelCase；缺的事实字段
//! 不发明）。

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::{DshError, ErrorCode};
use crate::llm::{LlmFailure, ResolvedRetryPolicy};
use crate::session::{EventPayload, MAX_SAFE_INTEGER};

use super::plan::{policy_key, RetryPlan};

/// `llm/retry` 事件名（方案 §5.4）。
pub const LLM_RETRY_EVENT_TYPE: &str = "llm/retry";
/// `llm/retry-started` 事件名（方案 §5.4）。
pub const LLM_RETRY_STARTED_EVENT_TYPE: &str = "llm/retry-started";

fn payload_error(detail: impl AsRef<str>) -> DshError {
    DshError::new(
        ErrorCode::LogCorrupt,
        format!("llm/retry payload: {}", detail.as_ref()),
    )
}

fn describe(value: Option<&JsonValue>) -> String {
    match value {
        None => "missing".to_string(),
        Some(value) => value.to_string(),
    }
}

/// 一次重试链的身份（不透明串；上游 `RetryId` brand）。
///
/// 构造不做校验（上游 `RetryId` 也不校验）；落盘读回时的非空由载荷的 `from_json` 判。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RetryId(String);

impl RetryId {
    /// 用一个不透明串造身份。
    pub fn new(raw: impl Into<String>) -> Self {
        RetryId(raw.into())
    }

    /// 字符串视图。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RetryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for RetryId {
    fn from(raw: &str) -> Self {
        RetryId::new(raw)
    }
}

impl From<String> for RetryId {
    fn from(raw: String) -> Self {
        RetryId::new(raw)
    }
}

impl Serialize for RetryId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for RetryId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(RetryId(String::deserialize(deserializer)?))
    }
}

fn non_empty_string(value: Option<&JsonValue>, subject: &str) -> Result<String, DshError> {
    match value {
        Some(JsonValue::String(raw)) if !raw.is_empty() => Ok(raw.clone()),
        other => Err(payload_error(format!(
            "\"{subject}\" requires a nonempty string, got {}",
            describe(other)
        ))),
    }
}

fn safe_u64(value: Option<&JsonValue>, subject: &str) -> Result<u64, DshError> {
    match value.and_then(JsonValue::as_u64) {
        Some(raw) if raw <= MAX_SAFE_INTEGER => Ok(raw),
        _ => Err(payload_error(format!(
            "\"{subject}\" must be a non-negative safe integer, got {}",
            describe(value)
        ))),
    }
}

fn retry_count(value: Option<&JsonValue>) -> Result<u32, DshError> {
    let raw = safe_u64(value, "retry")?;
    u32::try_from(raw).map_err(|_| payload_error(format!("\"retry\" must fit in u32, got {raw}")))
}

fn failure_fact(value: Option<&JsonValue>) -> Result<LlmFailure, DshError> {
    let Some(value) = value else {
        return Err(payload_error("\"failure\" is missing"));
    };
    if !value.is_object() {
        return Err(payload_error(format!(
            "\"failure\" must be a JSON object, got {}",
            describe(Some(value))
        )));
    }
    let failure: LlmFailure = serde_json::from_value(value.clone())
        .map_err(|err| payload_error(format!("\"failure\" is malformed: {err}")))?;
    if failure.message.is_empty() {
        return Err(payload_error(
            "\"failure.message\" must be a nonempty string",
        ));
    }
    Ok(failure)
}

fn failure_json(failure: &LlmFailure) -> JsonValue {
    // `LlmFailure` 只含 String / 数字 / Option，序列化不会失败；真失败就当场炸（写出 `null`
    // 正是 `from_json` 会拒的形状，兜底只会把不变量违反藏起来）。
    serde_json::to_value(failure).expect("LlmFailure holds only strings, numbers and options")
}

fn string_json(raw: &str) -> JsonValue {
    JsonValue::String(raw.to_string())
}

/// `llm/retry` 的持久载荷（两种 `mode` 的 union；`normal` 带 `maxRetries`、`always` 不带）。
///
/// `turn` / `step` / `max_retries` / `delay_ms` 的值域是 JSON 的安全整数（≤ 2^53−1）：用
/// [`LlmRetryEventData::from_plan`] 造时超界不构造（`None`）；直接构造枚举变体时由调用方保证
/// （超界写出的载荷自己读不回）。
#[derive(Debug, Clone, PartialEq)]
pub enum LlmRetryEventData {
    /// `normal`：有界重试，带 `maxRetries`。
    Normal {
        /// 重试链身份（同一序列复用同一个）。
        retry_id: RetryId,
        /// 轮次号。
        turn: u64,
        /// 步号。
        step: u64,
        /// provider 路由名。
        provider: String,
        /// 策略键（[`super::policy_key`] 的规范化 JSON）。
        policy_key: String,
        /// 第几次重试（从 1 起）。
        retry: u32,
        /// 首次请求之后最多重试几次。
        max_retries: u64,
        /// 已排程的等待毫秒。
        delay_ms: u64,
        /// 触发这次重试的失败事实。
        failure: LlmFailure,
    },
    /// `always`：无界重试（不带 `maxRetries`）。
    Always {
        /// 重试链身份（同一序列复用同一个）。
        retry_id: RetryId,
        /// 轮次号。
        turn: u64,
        /// 步号。
        step: u64,
        /// provider 路由名。
        provider: String,
        /// 策略键（[`super::policy_key`] 的规范化 JSON）。
        policy_key: String,
        /// 第几次重试（从 1 起）。
        retry: u32,
        /// 已排程的等待毫秒。
        delay_ms: u64,
        /// 触发这次重试的失败事实。
        failure: LlmFailure,
    },
}

impl LlmRetryEventData {
    /// 事件名（`llm/retry`）。
    pub const TYPE_NAME: &'static str = LLM_RETRY_EVENT_TYPE;

    /// 从 [`super::plan_retry`] 的决策造载荷；`NoRetry` 没有载荷（`None`）。
    ///
    /// `mode` 与 `maxRetries` 由 `plan` 带（`normal` ⇒ `Some(maxRetries)`、`always` ⇒ `None`），
    /// `policyKey` 由 `policy` 规范化（[`policy_key`]）。**两者必须是同一条策略的**，两条
    /// 不变量不满足时不构造（回 `None`，不写出读不回来的 / 自相矛盾的载荷）：
    ///
    /// - `plan` 的 `max_retries` 与 `policy.max_retries()` 不等 ⇒ `None`（否则会写出
    ///   「`mode: "always"` + 六元组 `policyKey`」这种自相矛盾的载荷）；
    /// - `turn` / `step` / `delay_ms` 超过 `MAX_SAFE_INTEGER` ⇒ `None`（JSON 边界是安全整数）。
    ///
    /// `plan_retry` 的返回值与传入它的同一条 `policy` 天然满足这两条。
    pub fn from_plan(
        turn: u64,
        step: u64,
        provider: impl Into<String>,
        policy: &ResolvedRetryPolicy,
        failure: &LlmFailure,
        plan: &RetryPlan,
    ) -> Option<Self> {
        let RetryPlan::Retry {
            retry,
            retry_id,
            delay_ms,
            max_retries,
        } = plan
        else {
            return None;
        };
        if *max_retries != policy.max_retries() {
            return None;
        }
        if turn > MAX_SAFE_INTEGER || step > MAX_SAFE_INTEGER || *delay_ms > MAX_SAFE_INTEGER {
            return None;
        }
        let provider = provider.into();
        let policy_key = policy_key(policy);
        Some(match max_retries {
            Some(max_retries) => LlmRetryEventData::Normal {
                retry_id: retry_id.clone(),
                turn,
                step,
                provider,
                policy_key,
                retry: *retry,
                max_retries: *max_retries,
                delay_ms: *delay_ms,
                failure: failure.clone(),
            },
            None => LlmRetryEventData::Always {
                retry_id: retry_id.clone(),
                turn,
                step,
                provider,
                policy_key,
                retry: *retry,
                delay_ms: *delay_ms,
                failure: failure.clone(),
            },
        })
    }

    /// 模式名（`"normal"` / `"always"`）。
    pub fn mode(&self) -> &'static str {
        match self {
            LlmRetryEventData::Normal { .. } => "normal",
            LlmRetryEventData::Always { .. } => "always",
        }
    }

    /// 重试链身份。
    pub fn retry_id(&self) -> &RetryId {
        match self {
            LlmRetryEventData::Normal { retry_id, .. }
            | LlmRetryEventData::Always { retry_id, .. } => retry_id,
        }
    }

    /// 第几次重试。
    pub fn retry(&self) -> u32 {
        match self {
            LlmRetryEventData::Normal { retry, .. } | LlmRetryEventData::Always { retry, .. } => {
                *retry
            }
        }
    }

    /// provider 路由名。
    pub fn provider(&self) -> &str {
        match self {
            LlmRetryEventData::Normal { provider, .. }
            | LlmRetryEventData::Always { provider, .. } => provider,
        }
    }

    /// 策略键。
    pub fn policy_key(&self) -> &str {
        match self {
            LlmRetryEventData::Normal { policy_key, .. }
            | LlmRetryEventData::Always { policy_key, .. } => policy_key,
        }
    }

    /// 落盘 JSON 形状（§5.4 的键；`maxRetries` 只在 `normal` 出现）。
    pub fn to_json(&self) -> JsonValue {
        let mut object = JsonMap::new();
        match self {
            LlmRetryEventData::Normal {
                retry_id,
                turn,
                step,
                provider,
                policy_key,
                retry,
                max_retries,
                delay_ms,
                failure,
            } => {
                object.insert("retryId".into(), string_json(retry_id.as_str()));
                object.insert("turn".into(), JsonValue::from(*turn));
                object.insert("step".into(), JsonValue::from(*step));
                object.insert("provider".into(), string_json(provider));
                object.insert("mode".into(), string_json("normal"));
                object.insert("policyKey".into(), string_json(policy_key));
                object.insert("retry".into(), JsonValue::from(*retry));
                object.insert("maxRetries".into(), JsonValue::from(*max_retries));
                object.insert("delayMs".into(), JsonValue::from(*delay_ms));
                object.insert("failure".into(), failure_json(failure));
            }
            LlmRetryEventData::Always {
                retry_id,
                turn,
                step,
                provider,
                policy_key,
                retry,
                delay_ms,
                failure,
            } => {
                object.insert("retryId".into(), string_json(retry_id.as_str()));
                object.insert("turn".into(), JsonValue::from(*turn));
                object.insert("step".into(), JsonValue::from(*step));
                object.insert("provider".into(), string_json(provider));
                object.insert("mode".into(), string_json("always"));
                object.insert("policyKey".into(), string_json(policy_key));
                object.insert("retry".into(), JsonValue::from(*retry));
                object.insert("delayMs".into(), JsonValue::from(*delay_ms));
                object.insert("failure".into(), failure_json(failure));
            }
        }
        JsonValue::Object(object)
    }

    /// 从 JSON 读回（严格：键集合按 `mode` 精确匹配，类型 / 空串 / `failure` 都判）；拒错码
    /// `session.log_corrupt`，消息点名字段。
    pub fn from_json(value: &JsonValue) -> Result<Self, DshError> {
        let Some(object) = value.as_object() else {
            return Err(payload_error(format!(
                "payload must be a JSON object, got {value}"
            )));
        };
        let mode = match object.get("mode") {
            None => return Err(payload_error("\"mode\" is missing")),
            Some(JsonValue::String(mode)) => mode.as_str(),
            Some(other) => {
                return Err(payload_error(format!(
                    "\"mode\" must be \"normal\" or \"always\", got {other}"
                )));
            }
        };
        let normal = match mode {
            "normal" => true,
            "always" => false,
            other => {
                return Err(payload_error(format!(
                    "\"mode\" must be \"normal\" or \"always\", got \"{other}\""
                )));
            }
        };
        let allowed: &[&str] = if normal {
            &[
                "retryId",
                "turn",
                "step",
                "provider",
                "mode",
                "policyKey",
                "retry",
                "maxRetries",
                "delayMs",
                "failure",
            ]
        } else {
            &[
                "retryId",
                "turn",
                "step",
                "provider",
                "mode",
                "policyKey",
                "retry",
                "delayMs",
                "failure",
            ]
        };
        for key in object.keys() {
            if !allowed.contains(&key.as_str()) {
                return Err(payload_error(format!(
                    "unexpected key \"{key}\" for mode \"{mode}\""
                )));
            }
        }
        let retry_id = RetryId::new(non_empty_string(object.get("retryId"), "retryId")?);
        let turn = safe_u64(object.get("turn"), "turn")?;
        let step = safe_u64(object.get("step"), "step")?;
        let provider = non_empty_string(object.get("provider"), "provider")?;
        let policy_key = non_empty_string(object.get("policyKey"), "policyKey")?;
        let retry = retry_count(object.get("retry"))?;
        let delay_ms = safe_u64(object.get("delayMs"), "delayMs")?;
        let failure = failure_fact(object.get("failure"))?;
        Ok(if normal {
            let max_retries = safe_u64(object.get("maxRetries"), "maxRetries")?;
            LlmRetryEventData::Normal {
                retry_id,
                turn,
                step,
                provider,
                policy_key,
                retry,
                max_retries,
                delay_ms,
                failure,
            }
        } else {
            LlmRetryEventData::Always {
                retry_id,
                turn,
                step,
                provider,
                policy_key,
                retry,
                delay_ms,
                failure,
            }
        })
    }

    /// 事件载荷（`EventPayload::Opaque`，事件名 `llm/retry`；`llm/retry` 不是表面类型）。
    pub fn to_event_payload(&self) -> EventPayload {
        EventPayload::Opaque {
            type_name: LLM_RETRY_EVENT_TYPE.to_string(),
            data: self.to_json(),
        }
    }
}

/// `llm/retry-started` 的持久载荷：等待结束、下一轮请求开始之前落的转换。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LlmRetryStartedEventData {
    /// 重试链身份（与排程那条 `llm/retry` 相同）。
    pub retry_id: RetryId,
    /// 轮次号。
    pub turn: u64,
    /// 步号。
    pub step: u64,
    /// 第几次重试（与排程那条 `llm/retry` 相同）。
    pub retry: u32,
}

impl LlmRetryStartedEventData {
    /// 事件名（`llm/retry-started`）。
    pub const TYPE_NAME: &'static str = LLM_RETRY_STARTED_EVENT_TYPE;

    /// 落盘 JSON 形状（§5.4 的四个键）。
    pub fn to_json(&self) -> JsonValue {
        let mut object = JsonMap::new();
        object.insert("retryId".into(), string_json(self.retry_id.as_str()));
        object.insert("turn".into(), JsonValue::from(self.turn));
        object.insert("step".into(), JsonValue::from(self.step));
        object.insert("retry".into(), JsonValue::from(self.retry));
        JsonValue::Object(object)
    }

    /// 从 JSON 读回（严格：恰好这四个键）；拒错码 `session.log_corrupt`。
    pub fn from_json(value: &JsonValue) -> Result<Self, DshError> {
        let Some(object) = value.as_object() else {
            return Err(payload_error(format!(
                "payload must be a JSON object, got {value}"
            )));
        };
        for key in object.keys() {
            if !matches!(key.as_str(), "retryId" | "turn" | "step" | "retry") {
                return Err(payload_error(format!(
                    "unexpected key \"{key}\" in llm/retry-started"
                )));
            }
        }
        Ok(LlmRetryStartedEventData {
            retry_id: RetryId::new(non_empty_string(object.get("retryId"), "retryId")?),
            turn: safe_u64(object.get("turn"), "turn")?,
            step: safe_u64(object.get("step"), "step")?,
            retry: retry_count(object.get("retry"))?,
        })
    }

    /// 事件载荷（`EventPayload::Opaque`，事件名 `llm/retry-started`）。
    pub fn to_event_payload(&self) -> EventPayload {
        EventPayload::Opaque {
            type_name: LLM_RETRY_STARTED_EVENT_TYPE.to_string(),
            data: self.to_json(),
        }
    }
}
