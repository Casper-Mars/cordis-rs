//! 失败归一（P1-03 方案 §5.3 / §6.3；上游 `transport.ts` —— 文件名改成 `errors` 是为了不与
//! `llm::transport` 这个端口重名，D-P1-03-25）。
//!
//! 只做三件事：把 HTTP 状态码 / in-band error 归成中立的 `LlmFailure`（[`provider_error`]）、读
//! `Retry-After`（[`retry_after_ms`]）、读响应身份（[`response_identity`]）。
//!
//! 判定顺序逐条照上游：401 / 403 或 `authentication_error` / `permission_error` ⇒ `AUTH`；额度文案或
//! 402 ⇒ `QUOTA`；429 或 `rate_limit_error` ⇒ `RATE_LIMIT`；上下文文案 ⇒ `CONTEXT_WINDOW_EXCEEDED`；
//! 400 / 413 或 `invalid_request_error` ⇒ `INVALID_REQUEST`；5xx 或 `api_error` / `overloaded_error` ⇒
//! `SERVER`；无状态码 ⇒ `SERVER`；其余 ⇒ `HTTP_<n>`。
//!
//! **缺的字段不发明**：只有来源真的给了才写 `status` / `providerRetryAfterMs` / `requestId` / `traceId`。

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value as JsonValue;

use crate::llm::classify::{is_context_window_exceeded, is_quota_exceeded};
use crate::llm::{LlmError, LlmFailure, LlmFailureCode};

/// 携带 request id 的响应头（按查找顺序；官方 API 用 `x-ds-request-id`，网关可能用别的名字）。
pub const REQUEST_ID_HEADERS: [&str; 4] = [
    "x-ds-request-id",
    "request-id",
    "x-request-id",
    "x-deepseek-request-id",
];

/// 携带 trace id 的响应头（官方端点在请求到达 API 之前就分配）。
pub const TRACE_ID_HEADER: &str = "x-ds-trace-id";

/// 一次 HTTP 响应的请求 / 追踪身份（两个**独立**取、空值跳过）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResponseIdentity {
    /// request id（非空才出现）。
    pub request_id: Option<String>,
    /// trace id（非空才出现）。
    pub trace_id: Option<String>,
}

/// 取一个响应头（名字大小写不敏感；同名多条取第一条；值为空串等同于没有）。
pub fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
        .filter(|value| !value.is_empty())
}

impl ResponseIdentity {
    /// 空身份（响应没给任何标识）。
    pub fn empty() -> Self {
        ResponseIdentity::default()
    }

    /// 从响应头读（[`response_identity`]）。
    pub fn from_headers(headers: &[(String, String)]) -> Self {
        response_identity(headers)
    }

    /// 两个字段都没有。
    pub fn is_empty(&self) -> bool {
        self.request_id.is_none() && self.trace_id.is_none()
    }

    /// 把身份并进一份失败事实：**只补缺的字段**（失败自己带的 id 优先），返回「是否真的补了」。
    pub fn merge_into(&self, failure: &mut LlmFailure) -> bool {
        let mut merged = false;
        if failure.request_id.is_none() {
            if let Some(request_id) = &self.request_id {
                failure.request_id = Some(request_id.clone());
                merged = true;
            }
        }
        if failure.trace_id.is_none() {
            if let Some(trace_id) = &self.trace_id {
                failure.trace_id = Some(trace_id.clone());
                merged = true;
            }
        }
        merged
    }
}

/// 读一次响应的请求 / 追踪身份（上游 `responseIdentity`）：request id 按
/// `x-ds-request-id` → `request-id` → `x-request-id` → `x-deepseek-request-id` 取第一个非空的，
/// trace id 取 `x-ds-trace-id`；空值跳过、**不互相顶替**。
pub fn response_identity(headers: &[(String, String)]) -> ResponseIdentity {
    let request_id = REQUEST_ID_HEADERS
        .iter()
        .find_map(|name| header(headers, name))
        .map(str::to_owned);
    let trace_id = header(headers, TRACE_ID_HEADER).map(str::to_owned);
    ResponseIdentity {
        request_id,
        trace_id,
    }
}
/// 秒数形态的 `Retry-After`（`^\d+(\.\d+)?$`，与上游同一条正则语义）。
fn numeric_retry_after(raw: &str) -> Option<f64> {
    let mut parts = raw.split('.');
    let whole = parts.next()?;
    let fraction = parts.next();
    if parts.next().is_some() {
        return None;
    }
    if whole.is_empty() || !whole.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    if let Some(fraction) = fraction {
        if fraction.is_empty() || !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
    }
    raw.parse::<f64>().ok()
}

/// 从 `YYYY` / 月 / 日算到 1970-01-01 的天数（civil-from-days 的逆运算）。
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let shifted_month = month + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn month_index(name: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    MONTHS
        .iter()
        .position(|month| month.eq_ignore_ascii_case(name))
        .map(|index| index as i64 + 1)
}

/// 解析 IMF-fixdate（HTTP-date 的标准形态，`Wed, 21 Oct 2015 07:28:00 GMT`）成 Unix 秒。
///
/// 只认这一种形态（上游的 `Date.parse` 还认别的；生成方按 RFC 7231 都发 IMF-fixdate）。解析不出来回
/// `None`（调用方当作「没给 `Retry-After`」）。
fn parse_http_date(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    // 去掉前导的 `Day,`（有就剥，没有也认）。
    let rest = match trimmed.split_once(',') {
        Some((_, rest)) => rest.trim(),
        None => trimmed,
    };
    let mut parts = rest.split_whitespace();
    let day: i64 = parts.next()?.parse().ok()?;
    let month = month_index(parts.next()?)?;
    let year: i64 = parts.next()?.parse().ok()?;
    let clock = parts.next()?;
    let zone = parts.next()?;
    if !zone.eq_ignore_ascii_case("GMT") && !zone.eq_ignore_ascii_case("UTC") {
        return None;
    }
    let mut clock_parts = clock.split(':');
    let hour: i64 = clock_parts.next()?.parse().ok()?;
    let minute: i64 = clock_parts.next()?.parse().ok()?;
    let second: i64 = clock_parts.next()?.parse().ok()?;
    if clock_parts.next().is_some()
        || !(0..24).contains(&hour)
        || !(0..60).contains(&minute)
        || !(0..60).contains(&second)
        || !(1..=31).contains(&day)
    {
        return None;
    }
    Some(days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second)
}

fn now_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

/// 提供方要求的等待（毫秒；上游 `retryAfterMs`）。
///
/// 认两种：秒数（`2` ⇒ 2000）与 HTTP-date（IMF-fixdate，减当前时间）。**非法 / 过去的时间 ⇒ `None`**
/// —— 于是 `providerRetryAfterMs` 不会出现（缺的字段不发明）。
pub fn retry_after_ms(headers: &[(String, String)]) -> Option<f64> {
    let raw = header(headers, "retry-after")?;
    let delay = match numeric_retry_after(raw) {
        Some(seconds) => seconds * 1000.0,
        None => {
            let target = parse_http_date(raw)?;
            (target - now_seconds()) as f64 * 1000.0
        }
    };
    if delay.is_finite() && delay > 0.0 {
        Some(delay)
    } else {
        None
    }
}
/// 把一个 provider 失败分类成中立的失败事实（上游 `providerError`）。
///
/// - `raw`：解码后的响应体（非 HTTP 错误时是 in-band error 事件；`null` 也认）；
/// - `status`：HTTP 状态码（错误发生在流开始之前才有；in-band error 是 `None`）；
/// - `headers`：响应头（`Retry-After` 与 request / trace id 从这里读）。
///
/// 只读 `error.type` / `error.code` / `error.message` 三个字段，不信其它响应字段；消息缺省是
/// `DeepSeek Messages request failed (<status> | stream error)`。
pub fn provider_error(
    raw: &JsonValue,
    status: Option<u16>,
    headers: &[(String, String)],
) -> LlmError {
    let error = raw
        .as_object()
        .and_then(|envelope| envelope.get("error"))
        .and_then(JsonValue::as_object);
    let message = error
        .and_then(|error| error.get("message"))
        .and_then(JsonValue::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| match status {
            Some(status) => format!("DeepSeek Messages request failed ({status})"),
            None => "DeepSeek Messages request failed (stream error)".to_string(),
        });
    let error_type = error
        .and_then(|error| error.get("type"))
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    let error_code = error
        .and_then(|error| error.get("code"))
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    let detail = format!("{error_type} {error_code} {message}");
    let code = if matches!(status, Some(401) | Some(403))
        || matches!(error_type, "authentication_error" | "permission_error")
    {
        LlmFailureCode::Auth
    } else if is_quota_exceeded(&detail) || status == Some(402) {
        LlmFailureCode::Quota
    } else if status == Some(429) || error_type == "rate_limit_error" {
        LlmFailureCode::RateLimit
    } else if is_context_window_exceeded(&detail) {
        LlmFailureCode::ContextWindowExceeded
    } else if matches!(status, Some(400) | Some(413)) || error_type == "invalid_request_error" {
        LlmFailureCode::InvalidRequest
    } else if status.is_some_and(|status| status >= 500)
        || matches!(error_type, "api_error" | "overloaded_error")
    {
        LlmFailureCode::Server
    } else {
        match status {
            Some(status) => LlmFailureCode::HttpStatus(status),
            None => LlmFailureCode::Server,
        }
    };
    let mut failure = LlmFailure::new(message, code);
    if let Some(status) = status {
        failure = failure.with_status(status);
    }
    if let Some(delay) = retry_after_ms(headers) {
        failure = failure.with_provider_retry_after_ms(delay);
    }
    response_identity(headers).merge_into(&mut failure);
    LlmError::new(failure)
}
