//! 模型与提供方元数据（P1-03 方案 §5.1 / §6.2 / §6.3）：`ProviderInfo` / `ResolvedModelInfo` 与能力字段。
//!
//! `resolve_model` 的缺省只回 `{provider, id, name}`（`ResolvedModelInfo::minimal`），不许编出上下文窗口；
//! 能力字段（上下文窗口、缺省输出上限、推理档位、两种「中途更新」模式）由适配器自己按模型填。

use serde::{Deserialize, Serialize};

/// 一个已注册 provider 路由的展示元数据（`{id, name}`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderInfo {
    /// provider 路由键（`GenerateRequest::provider` 用的那个）。
    pub id: String,
    /// 人读的 provider 名字（选择器与诊断用）。
    pub name: String,
}

impl ProviderInfo {
    /// 用路由键造一份最小元数据（id 与 name 同值）。
    pub fn minimal(provider: impl Into<String>) -> Self {
        let provider = provider.into();
        ProviderInfo {
            name: provider.clone(),
            id: provider,
        }
    }
}

/// 一个可选的推理档位的展示元数据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReasoningEffortInfo {
    /// 档位 id（`GenerateRequest::reasoning_effort` 接受的不透明值）。
    pub id: String,
    /// 人读的档位名。
    pub name: String,
    /// 可选的人读说明。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// 一个模型中可选的推理档位（从低到高）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReasoningInfo {
    /// 支持的档位（从低到高）。
    pub efforts: Vec<ReasoningEffortInfo>,
    /// 调用方没给档位时由适配器补的缺省档位（没有就保留提供方自己的缺省）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
}

/// 一个精确 provider / model 路由解析出的模型元数据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedModelInfo {
    /// provider 路由键。
    pub provider: String,
    /// 模型 id。
    pub id: String,
    /// 人读的模型名。
    pub name: String,
    /// 上下文窗口（token；不知道就不填）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// 调用方没给输出上限时由适配器补的缺省值。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_max_tokens: Option<u64>,
    /// 可选的推理档位。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<ReasoningInfo>,
    /// 中途系统提示更新的历史承载模式（没有就只读开头一条系统消息）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt_update: Option<String>,
    /// 中途工具声明更新的历史承载模式（没有就每次声明完整工具表）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_update: Option<String>,
}

impl ResolvedModelInfo {
    /// 最小元数据：只回 `{provider, id, name}`，能力字段全空（缺省 `resolve_model` 用的就是它）。
    pub fn minimal(provider: impl Into<String>, model: impl Into<String>) -> Self {
        let model = model.into();
        ResolvedModelInfo {
            provider: provider.into(),
            name: model.clone(),
            id: model,
            context_window: None,
            default_max_tokens: None,
            reasoning: None,
            system_prompt_update: None,
            tool_update: None,
        }
    }
}
