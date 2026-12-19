//! 错误模型：`CordisError` 与稳定可机读的 `ErrorCode`（设计 §7.3、契约 API-17）。

use std::fmt;

/// 内核侧错误码（设计 §7.3）。`as_str()` 给出稳定可机读的字符串。
///
/// 只有内核侧分类：`lifecycle.*` / `plugin.*` / `config.*` / `internal`。
///
/// **`#[non_exhaustive]`**：码表后续里程碑会扩（服务表、事件、执行器各自要加码），外部不该对它做
/// 穷尽匹配——和 `std::io::ErrorKind` / `syn` 的 AST 类型一样；匹配时留 `_` 分支即可。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ErrorCode {
    /// `lifecycle.inactive_effect`：卸载期或已 dispose 后注册 effect。
    LifecycleInactiveEffect,
    /// `lifecycle.inactive_context`：在已 dispose 的 fiber 上 plugin / update / restart。
    LifecycleInactiveContext,
    /// `lifecycle.service_conflict`：同 label 重复 provide（落点：`Context::provide`）。
    LifecycleServiceConflict,
    /// `lifecycle.event_signature_conflict`：同名字不同参数类型注册。
    LifecycleEventSignatureConflict,
    /// `lifecycle.event_signature_mismatch`：派发时 hook 签名不匹配（跳过 + 告警）。
    LifecycleEventSignatureMismatch,
    /// `lifecycle.wrong_thread`：API-10 的入口在错线程调用。
    LifecycleWrongThread,
    /// `plugin.invalid`：插件形态非法。
    PluginInvalid,
    /// `plugin.panicked`：apply / 清理 panic。
    PluginPanicked,
    /// `config.invalid`：Config 校验失败。
    ConfigInvalid,
    /// `internal`：未分类内部错误。
    Internal,
}

impl ErrorCode {
    /// 稳定可机读的错误码字符串（设计 §7.3 的码表左列）。
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::LifecycleInactiveEffect => "lifecycle.inactive_effect",
            ErrorCode::LifecycleInactiveContext => "lifecycle.inactive_context",
            ErrorCode::LifecycleServiceConflict => "lifecycle.service_conflict",
            ErrorCode::LifecycleEventSignatureConflict => "lifecycle.event_signature_conflict",
            ErrorCode::LifecycleEventSignatureMismatch => "lifecycle.event_signature_mismatch",
            ErrorCode::LifecycleWrongThread => "lifecycle.wrong_thread",
            ErrorCode::PluginInvalid => "plugin.invalid",
            ErrorCode::PluginPanicked => "plugin.panicked",
            ErrorCode::ConfigInvalid => "config.invalid",
            ErrorCode::Internal => "internal",
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 内核统一错误类型（API-17）：`code` 稳定、`message` 给人读、`details` 放补充信息。
///
/// 是纯数据（`Clone`），可以离开内核线程。
///
/// **`#[non_exhaustive]`**：结构体后续里程碑可能加字段（例如阶段 / 所属 fiber 身份），外部用
/// `CordisError::new(..)` / `with_detail(..)` 构造、用 `..` 解构，不要写结构体字面量。
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct CordisError {
    /// 稳定可机读的错误码。
    pub code: ErrorCode,
    /// 人类可读的消息。
    pub message: String,
    /// 额外细节（路径、阶段、来源等）。
    pub details: Vec<String>,
}

impl CordisError {
    /// 用错误码与消息造一个错误。
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            details: Vec::new(),
        }
    }

    /// 追加一条细节。
    #[must_use]
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.details.push(detail.into());
        self
    }
}

impl fmt::Display for CordisError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)?;
        for detail in &self.details {
            write!(f, " ({detail})")?;
        }
        Ok(())
    }
}

impl std::error::Error for CordisError {}

/// 配置校验失败（API-7）。转成 `CordisError` 时得到 `config.invalid`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigError {
    /// 人类可读的校验失败原因。
    pub message: String,
}

impl ConfigError {
    /// 造一个校验失败。
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConfigError {}

impl From<ConfigError> for CordisError {
    fn from(value: ConfigError) -> Self {
        CordisError::new(ErrorCode::ConfigInvalid, value.message)
    }
}

impl From<crate::schema::ValidationError> for CordisError {
    fn from(value: crate::schema::ValidationError) -> Self {
        // 值校验失败统一走 config.invalid（§7.3）；消息是 invalid config: 列表。
        CordisError::new(ErrorCode::ConfigInvalid, value.to_string())
    }
}

/// 内核内部用的小工具：造 `lifecycle.inactive_effect`。
pub(crate) fn inactive_effect(what: &str) -> CordisError {
    CordisError::new(
        ErrorCode::LifecycleInactiveEffect,
        format!("effect registration rejected: {what}"),
    )
}

/// 内核内部用的小工具：造 `lifecycle.inactive_context`。
pub(crate) fn inactive_context(what: &str) -> CordisError {
    CordisError::new(
        ErrorCode::LifecycleInactiveContext,
        format!("fiber is not active: {what}"),
    )
}
