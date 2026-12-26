//! 请求的值形状（P1-03 方案 §6.2）：`GenerateRequest` / `RequestMessage`。
//!
//! 一次模型请求的完整输入：路由（provider / model）、对话消息、系统提示、工具、采样控制、
//! 会话身份（给请求前闸门用）、调用用途与取消令牌。纯值，不查服务、不认识提供方。

use std::fmt;

use serde_json::Value as JsonValue;

use crate::cancel::CancelToken;
use crate::session::SessionId;
use crate::values::{CallConfig, ContentBlock, Message, ToolSchema};

/// 一条请求消息：要么是一份完整消息，要么是一次性的用户输入（无日志身份 / 来源）。
#[derive(Debug, Clone, PartialEq)]
pub enum RequestMessage {
    /// 一份日志里的消息（原样进请求）。
    Message(Message),
    /// 只用于这一次请求的用户输入（内容块列表）。
    UserInput {
        /// 用户输入的内容块。
        content: Vec<ContentBlock>,
    },
}

/// 一次模型请求的完整输入（`stream` 的入参）。
#[derive(Clone)]
pub struct GenerateRequest {
    /// provider 路由键（选适配器用）。
    pub provider: String,
    /// 模型 id。
    pub model: String,
    /// 对话消息（按提供方看到的顺序）。
    pub messages: Vec<RequestMessage>,
    /// 系统提示文本（一次性调用方用；适配器映射到自己的系统槽）。
    pub system: Option<String>,
    /// 工具声明。
    pub tools: Option<Vec<ToolSchema>>,
    /// 推理档位。
    pub reasoning_effort: Option<String>,
    /// 温度。
    pub temperature: Option<f64>,
    /// 输出上限。
    pub max_tokens: Option<u64>,
    /// 停止序列。
    pub stop: Option<Vec<String>>,
    /// 会话身份（请求前闸门据此取会话并做检查点；没有会话就放行）。
    pub session_id: Option<SessionId>,
    /// 调用用途（辅助调用的中立分类；普通对话请求留空）。
    pub purpose: Option<String>,
    /// 调用方取消令牌。
    pub cancel: Option<CancelToken>,
}

impl GenerateRequest {
    /// 用路由与模型造一份空请求（其余字段全空，调用方按需填）。
    pub fn new(provider: impl Into<String>, model: impl Into<String>) -> Self {
        GenerateRequest {
            provider: provider.into(),
            model: model.into(),
            messages: Vec::new(),
            system: None,
            tools: None,
            reasoning_effort: None,
            temperature: None,
            max_tokens: None,
            stop: None,
            session_id: None,
            purpose: None,
            cancel: None,
        }
    }

    /// 请求上的 6 个调用配置字段（`CallConfig::equals` 的比对面；未知字段恒空）。
    pub fn call_config(&self) -> CallConfig {
        CallConfig {
            provider: self.provider.clone(),
            model: self.model.clone(),
            reasoning_effort: self.reasoning_effort.clone(),
            temperature: self.temperature.map(JsonValue::from),
            max_tokens: self.max_tokens.map(JsonValue::from),
            stop: self.stop.clone(),
            extra: Default::default(),
        }
    }
}

impl fmt::Debug for GenerateRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GenerateRequest")
            .field("provider", &self.provider)
            .field("model", &self.model)
            .field("messages", &self.messages.len())
            .field("system", &self.system)
            .field("tools", &self.tools.as_ref().map(Vec::len))
            .field("reasoning_effort", &self.reasoning_effort)
            .field("temperature", &self.temperature)
            .field("max_tokens", &self.max_tokens)
            .field("stop", &self.stop)
            .field("session_id", &self.session_id)
            .field("purpose", &self.purpose)
            .field(
                "cancel",
                &self
                    .cancel
                    .as_ref()
                    .map(|token| token.is_cancelled())
                    .unwrap_or(false),
            )
            .finish()
    }
}
