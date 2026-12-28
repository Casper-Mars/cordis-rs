//! 失败事实与码表（P1-03 方案 §5.3）：`LlmFailure` / `LlmFailureCode` / `LlmError`。
//!
//! 模型侧是**第二个错误族**（D-P1-03-06）：码向上游大写词（`RATE_LIMIT` / `HTTP_429`），
//! 不动 `error.rs` 的 37 条 `session.*` 码表。本文件**只放值与码表**：文案判定在
//! [`super::classify`]。
//!
//! 构造不做运行期 panic 的字段校验：可选字段只在合法时写入（`status` 100–599、
//! `providerRetryAfterMs` 正数、`requestId` / `traceId` 非空），写不进去就不出现——`failure` 里
//! 不会有非法值，缺的字段也不发明。

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// 24 个内置失败码（大写词，稳定机器码；顺序 = 方案 §5.3 的表）。
pub const BUILTIN_FAILURE_CODES: [&str; 24] = [
    "ABORTED",
    "AUTH",
    "CONTENT_REFUSED",
    "CONTEXT_WINDOW_EXCEEDED",
    "EMPTY_RESPONSE",
    "INVALID_CONFIG",
    "INVALID_CREDENTIAL",
    "INVALID_PREPARED_CALL",
    "INVALID_REQUEST",
    "INVALID_REPLAY_STATE",
    "INVALID_TOOL_ARGUMENTS",
    "MALFORMED_RESPONSE",
    "MISSING_CREDENTIAL",
    "NO_ADAPTER",
    "QUOTA",
    "RATE_LIMIT",
    "SERVER",
    "STREAM_CLOSED",
    "TIMEOUT",
    "TRANSPORT",
    "UNKNOWN_MODEL",
    "UNSUPPORTED_CONTENT",
    "UNSUPPORTED_REASONING_EFFORT",
    "DUPLICATE_ADAPTER",
];

/// 标了 `retryChoice` 的 9 个码（重试策略 `retryableCodes` 的选项；成为选项不等于默认重试）。
pub const RETRY_CHOICE_CODES: [&str; 9] = [
    "EMPTY_RESPONSE",
    "INVALID_TOOL_ARGUMENTS",
    "MALFORMED_RESPONSE",
    "QUOTA",
    "RATE_LIMIT",
    "SERVER",
    "STREAM_CLOSED",
    "TIMEOUT",
    "TRANSPORT",
];

/// 策略的缺省可重试集合（6 个）。
pub const DEFAULT_RETRYABLE_CODES: [&str; 6] = [
    "EMPTY_RESPONSE",
    "INVALID_TOOL_ARGUMENTS",
    "RATE_LIMIT",
    "SERVER",
    "TIMEOUT",
    "TRANSPORT",
];

/// 失败码：24 个内置 + `HTTP_<n>` + `Custom`（日志里读到的任意串，原样透传）。
///
/// serde 上是字符串：已知码写大写词，`HTTP_<n>` 写合成串，其余原样往返。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LlmFailureCode {
    /// `ABORTED`：调用方取消。
    Aborted,
    /// `AUTH`：认证 / 授权被拒。
    Auth,
    /// `CONTENT_REFUSED`：内容被拒。
    ContentRefused,
    /// `CONTEXT_WINDOW_EXCEEDED`：上下文超限。
    ContextWindowExceeded,
    /// `EMPTY_RESPONSE`：流正常结束但一个块都没有。
    EmptyResponse,
    /// `INVALID_CONFIG`：配置不合法。
    InvalidConfig,
    /// `INVALID_CREDENTIAL`：凭据存在但不可用。
    InvalidCredential,
    /// `INVALID_PREPARED_CALL`：prepared call 二次分派或分派前配置变了。
    InvalidPreparedCall,
    /// `INVALID_REQUEST`：请求被拒（配对规则等）。
    InvalidRequest,
    /// `INVALID_REPLAY_STATE`：replay 信封不可用。
    InvalidReplayState,
    /// `INVALID_TOOL_ARGUMENTS`：闭合的工具调用参数不是一个 JSON 对象。
    InvalidToolArguments,
    /// `MALFORMED_RESPONSE`：响应格式不对 / 事件序违规 / 未知块 / 未知记录。
    MalformedResponse,
    /// `MISSING_CREDENTIAL`：路由没有可用凭据。
    MissingCredential,
    /// `NO_ADAPTER`：没有适配器注册这个 provider 路由。
    NoAdapter,
    /// `QUOTA`：额度耗尽。
    Quota,
    /// `RATE_LIMIT`：触发限流。
    RateLimit,
    /// `SERVER`：服务端错误。
    Server,
    /// `STREAM_CLOSED`：流在读满之前断了。
    StreamClosed,
    /// `TIMEOUT`：空闲看门狗到点。
    Timeout,
    /// `TRANSPORT`：连接 / 读 / TLS 失败。
    Transport,
    /// `UNKNOWN_MODEL`：目录里没有这个模型。
    UnknownModel,
    /// `UNSUPPORTED_CONTENT`：请求里出现本期不支持的块或位置不对。
    UnsupportedContent,
    /// `UNSUPPORTED_REASONING_EFFORT`：推理档位与模型能力冲突。
    UnsupportedReasoningEffort,
    /// `DUPLICATE_ADAPTER`：同一 provider 路由被两个适配器注册。
    DuplicateAdapter,
    /// `HTTP_<n>`：状态码不落在任何分类里的失败。
    HttpStatus(u16),
    /// 日志里读到的别的码（上游允许任意串；原样透传）。
    Custom(String),
}

impl LlmFailureCode {
    /// 全部 24 个内置码（按方案 §5.3 表的顺序）。
    pub fn all_builtin() -> Vec<LlmFailureCode> {
        BUILTIN_FAILURE_CODES
            .iter()
            .map(|code| LlmFailureCode::parse(code))
            .collect()
    }

    /// 从字符串解析：内置 24 码、`HTTP_<n>`（纯数字）、其余 `Custom` 原样透传。
    pub fn parse(raw: &str) -> LlmFailureCode {
        match raw {
            "ABORTED" => LlmFailureCode::Aborted,
            "AUTH" => LlmFailureCode::Auth,
            "CONTENT_REFUSED" => LlmFailureCode::ContentRefused,
            "CONTEXT_WINDOW_EXCEEDED" => LlmFailureCode::ContextWindowExceeded,
            "EMPTY_RESPONSE" => LlmFailureCode::EmptyResponse,
            "INVALID_CONFIG" => LlmFailureCode::InvalidConfig,
            "INVALID_CREDENTIAL" => LlmFailureCode::InvalidCredential,
            "INVALID_PREPARED_CALL" => LlmFailureCode::InvalidPreparedCall,
            "INVALID_REQUEST" => LlmFailureCode::InvalidRequest,
            "INVALID_REPLAY_STATE" => LlmFailureCode::InvalidReplayState,
            "INVALID_TOOL_ARGUMENTS" => LlmFailureCode::InvalidToolArguments,
            "MALFORMED_RESPONSE" => LlmFailureCode::MalformedResponse,
            "MISSING_CREDENTIAL" => LlmFailureCode::MissingCredential,
            "NO_ADAPTER" => LlmFailureCode::NoAdapter,
            "QUOTA" => LlmFailureCode::Quota,
            "RATE_LIMIT" => LlmFailureCode::RateLimit,
            "SERVER" => LlmFailureCode::Server,
            "STREAM_CLOSED" => LlmFailureCode::StreamClosed,
            "TIMEOUT" => LlmFailureCode::Timeout,
            "TRANSPORT" => LlmFailureCode::Transport,
            "UNKNOWN_MODEL" => LlmFailureCode::UnknownModel,
            "UNSUPPORTED_CONTENT" => LlmFailureCode::UnsupportedContent,
            "UNSUPPORTED_REASONING_EFFORT" => LlmFailureCode::UnsupportedReasoningEffort,
            "DUPLICATE_ADAPTER" => LlmFailureCode::DuplicateAdapter,
            // `HTTP_<n>` 的合成照上游 `HTTP_${number}`：**解析不校验 100–599**（这一侧是「读回 /
            // 透传」——日志里读到的码要原样往返，不把外来码改写成 `Custom`）；`with_status` 是
            // 构造侧，只收 100–599。
            other => match other.strip_prefix("HTTP_") {
                Some(digits)
                    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) =>
                {
                    match digits.parse::<u16>() {
                        Ok(status) => LlmFailureCode::HttpStatus(status),
                        Err(_) => LlmFailureCode::Custom(other.to_string()),
                    }
                }
                _ => LlmFailureCode::Custom(other.to_string()),
            },
        }
    }

    /// 字符串形状（内置码大写词，`HTTP_<n>` 合成，其余原样）。
    pub fn as_str(&self) -> String {
        match self {
            LlmFailureCode::Aborted => "ABORTED".to_string(),
            LlmFailureCode::Auth => "AUTH".to_string(),
            LlmFailureCode::ContentRefused => "CONTENT_REFUSED".to_string(),
            LlmFailureCode::ContextWindowExceeded => "CONTEXT_WINDOW_EXCEEDED".to_string(),
            LlmFailureCode::EmptyResponse => "EMPTY_RESPONSE".to_string(),
            LlmFailureCode::InvalidConfig => "INVALID_CONFIG".to_string(),
            LlmFailureCode::InvalidCredential => "INVALID_CREDENTIAL".to_string(),
            LlmFailureCode::InvalidPreparedCall => "INVALID_PREPARED_CALL".to_string(),
            LlmFailureCode::InvalidRequest => "INVALID_REQUEST".to_string(),
            LlmFailureCode::InvalidReplayState => "INVALID_REPLAY_STATE".to_string(),
            LlmFailureCode::InvalidToolArguments => "INVALID_TOOL_ARGUMENTS".to_string(),
            LlmFailureCode::MalformedResponse => "MALFORMED_RESPONSE".to_string(),
            LlmFailureCode::MissingCredential => "MISSING_CREDENTIAL".to_string(),
            LlmFailureCode::NoAdapter => "NO_ADAPTER".to_string(),
            LlmFailureCode::Quota => "QUOTA".to_string(),
            LlmFailureCode::RateLimit => "RATE_LIMIT".to_string(),
            LlmFailureCode::Server => "SERVER".to_string(),
            LlmFailureCode::StreamClosed => "STREAM_CLOSED".to_string(),
            LlmFailureCode::Timeout => "TIMEOUT".to_string(),
            LlmFailureCode::Transport => "TRANSPORT".to_string(),
            LlmFailureCode::UnknownModel => "UNKNOWN_MODEL".to_string(),
            LlmFailureCode::UnsupportedContent => "UNSUPPORTED_CONTENT".to_string(),
            LlmFailureCode::UnsupportedReasoningEffort => {
                "UNSUPPORTED_REASONING_EFFORT".to_string()
            }
            LlmFailureCode::DuplicateAdapter => "DUPLICATE_ADAPTER".to_string(),
            LlmFailureCode::HttpStatus(status) => format!("HTTP_{status}"),
            LlmFailureCode::Custom(raw) => raw.clone(),
        }
    }

    /// 是否标了 `retryChoice`（9 个内置码之一）。
    pub fn retry_choice(&self) -> bool {
        matches!(
            self,
            LlmFailureCode::EmptyResponse
                | LlmFailureCode::InvalidToolArguments
                | LlmFailureCode::MalformedResponse
                | LlmFailureCode::Quota
                | LlmFailureCode::RateLimit
                | LlmFailureCode::Server
                | LlmFailureCode::StreamClosed
                | LlmFailureCode::Timeout
                | LlmFailureCode::Transport
        )
    }
}

impl fmt::Display for LlmFailureCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.as_str())
    }
}

impl From<&str> for LlmFailureCode {
    fn from(raw: &str) -> Self {
        LlmFailureCode::parse(raw)
    }
}

impl From<String> for LlmFailureCode {
    fn from(raw: String) -> Self {
        LlmFailureCode::parse(&raw)
    }
}

impl Serialize for LlmFailureCode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.as_str())
    }
}

impl<'de> Deserialize<'de> for LlmFailureCode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Ok(LlmFailureCode::parse(&raw))
    }
}

/// 可序列化的失败事实（§5.3）：`message` + `code` + 可选事实字段。
///
/// 缺的字段不发明：只有来源真的给了才写 `status` / `providerRetryAfterMs` / `requestId` /
/// `traceId`。用 `with_*` 挂钩子时非法值（越界状态码、非正延迟、空 id）会被忽略而不是写进去。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LlmFailure {
    /// 人读的失败摘要（非空）。
    pub message: String,
    /// 稳定的机器路由码。
    pub code: LlmFailureCode,
    /// HTTP 状态码（100–599 才写）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// 提供方要求的延迟（毫秒；正数才写）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_retry_after_ms: Option<u64>,
    /// 提供方给的 request id（非空才写）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// 提供方给的 trace id（非空才写）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
}

impl LlmFailure {
    /// 用消息与码造一份失败事实（可选字段全空）。
    pub fn new(message: impl Into<String>, code: impl Into<LlmFailureCode>) -> Self {
        LlmFailure {
            message: message.into(),
            code: code.into(),
            status: None,
            provider_retry_after_ms: None,
            request_id: None,
            trace_id: None,
        }
    }

    /// 挂 HTTP 状态码：只有 100–599 才写（越界忽略，不静默截断）。
    #[must_use]
    pub fn with_status(mut self, status: u16) -> Self {
        if (100..=599).contains(&status) {
            self.status = Some(status);
        }
        self
    }

    /// 挂提供方要求的延迟（毫秒）：只有正有限数才写（向上取整成整毫秒；0 / 负数 / NaN 忽略）。
    #[must_use]
    pub fn with_provider_retry_after_ms(mut self, ms: f64) -> Self {
        if ms.is_finite() && ms > 0.0 {
            let rounded = ms.ceil();
            if let Some(value) = (rounded >= 1.0).then(|| rounded.min(u64::MAX as f64) as u64) {
                self.provider_retry_after_ms = Some(value);
            }
        }
        self
    }

    /// 挂 request id：空串忽略。
    #[must_use]
    pub fn with_request_id(mut self, id: impl Into<String>) -> Self {
        let id = id.into();
        if !id.is_empty() {
            self.request_id = Some(id);
        }
        self
    }

    /// 挂 trace id：空串忽略。
    #[must_use]
    pub fn with_trace_id(mut self, id: impl Into<String>) -> Self {
        let id = id.into();
        if !id.is_empty() {
            self.trace_id = Some(id);
        }
        self
    }
}

/// 模型侧的失败错误：`failure`（可序列化事实）+ 可选 `cause`（原错转写）。
#[derive(Debug, Clone, PartialEq)]
pub struct LlmError {
    /// 失败事实（码 + 消息 + 来源给的字段）。
    pub failure: LlmFailure,
    /// 可选原始原因（转写后的字符串）。
    pub cause: Option<String>,
}

impl LlmError {
    /// 用失败事实造一个错误。
    pub fn new(failure: LlmFailure) -> Self {
        LlmError {
            failure,
            cause: None,
        }
    }

    /// 用码与消息造一个错误（最小捷径）。
    pub fn with_code(code: impl Into<LlmFailureCode>, message: impl Into<String>) -> Self {
        LlmError::new(LlmFailure::new(message, code))
    }

    /// 挂上原始原因。
    #[must_use]
    pub fn with_cause(mut self, cause: impl Into<String>) -> Self {
        self.cause = Some(cause.into());
        self
    }

    /// 失败事实。
    pub fn failure(&self) -> &LlmFailure {
        &self.failure
    }

    /// 失败码。
    pub fn code(&self) -> &LlmFailureCode {
        &self.failure.code
    }

    /// 失败消息。
    pub fn message(&self) -> &str {
        &self.failure.message
    }

    /// 可选原因。
    pub fn cause(&self) -> Option<&str> {
        self.cause.as_deref()
    }

    /// 取出失败事实。
    pub fn into_failure(self) -> LlmFailure {
        self.failure
    }
}

impl From<LlmFailure> for LlmError {
    fn from(failure: LlmFailure) -> Self {
        LlmError::new(failure)
    }
}

impl fmt::Display for LlmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.failure.code, self.failure.message)?;
        if let Some(cause) = &self.cause {
            write!(f, " (caused by: {cause})")?;
        }
        Ok(())
    }
}

impl std::error::Error for LlmError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        None
    }
}
