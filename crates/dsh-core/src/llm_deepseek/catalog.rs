//! 静态模型目录与 `resolve_model` 的能力字段（P1-03 方案 §6.3 / D-P1-03-11；上游 `models.ts` /
//! `model-info.ts`）。
//!
//! 目录只有**两个内置模型**（不做 listing、不做 `/models`、不做目录缓存）；请求**不受目录限制**：
//! 不在目录里的模型照发，只是没有精确能力（上下文容量回落到连接的 `default_context_window`）。
//!
//! `resolve_model` 只回它真知道的事：上下文窗口、缺省输出上限、四档（或一档）推理档位、两种「中途
//! 更新」模式。**不编**上下文窗口（缺省实现只回 `{provider, id, name}` 的那条在 `llm::model_info`）。

use crate::llm::model_info::{ReasoningEffortInfo, ReasoningInfo, ResolvedModelInfo};

use super::config::{
    DeepSeekCatalogModel, DeepSeekConnection, ReasoningEffort, ThinkingMode,
    SYSTEM_PROMPT_UPDATE_IN_HISTORY, TOOL_UPDATE_ADDITION_ONLY,
};

/// 两个官方模型的上下文容量（官方 `/models` 列表声明的值）。
pub const OFFICIAL_CONTEXT_WINDOW: u64 = 1_048_576;

/// 内置的 `deepseek-flash` 模型 id。
pub const FLASH_MODEL_ID: &str = "deepseek-flash";

/// 内置的 `deepseek-v4-pro` 模型 id。
pub const PRO_MODEL_ID: &str = "deepseek-v4-pro";

/// 两个内置模型（上游 `DEFAULT_MODELS`；部署方可以整份替换）。
///
/// - `deepseek-flash`：声明 `systemPromptUpdate = in-history` 与 `toolUpdate = addition-only`；
/// - `deepseek-v4-pro`：只有上下文容量，没有中途更新能力。
pub fn default_models() -> Vec<DeepSeekCatalogModel> {
    vec![
        DeepSeekCatalogModel {
            id: FLASH_MODEL_ID.to_string(),
            name: Some("DeepSeek-V4.1-Flash".to_string()),
            description: None,
            context_window: Some(OFFICIAL_CONTEXT_WINDOW),
            max_tokens: None,
            system_prompt_update: Some(SYSTEM_PROMPT_UPDATE_IN_HISTORY.to_string()),
            tool_update: Some(TOOL_UPDATE_ADDITION_ONLY.to_string()),
        },
        DeepSeekCatalogModel {
            id: PRO_MODEL_ID.to_string(),
            name: Some("DeepSeek-V4-Pro".to_string()),
            description: Some(
                "Stronger agentic coding, knowledge, and difficult reasoning; suited to complex or quality-critical tasks at higher cost."
                    .to_string(),
            ),
            context_window: Some(OFFICIAL_CONTEXT_WINDOW),
            max_tokens: None,
            system_prompt_update: None,
            tool_update: None,
        },
    ]
}

/// 四档推理档位（thinking 开着时；与上游的 id / name / description 逐项一致）。
fn reasoning_efforts(
    thinking: ThinkingMode,
    default_effort: Option<ReasoningEffort>,
) -> ReasoningInfo {
    if thinking == ThinkingMode::Disabled {
        return ReasoningInfo {
            efforts: vec![ReasoningEffortInfo {
                id: "off".to_string(),
                name: "Off".to_string(),
                description: Some("Use for simple tasks that do not need reasoning.".to_string()),
            }],
            default_effort: Some("off".to_string()),
        };
    }
    ReasoningInfo {
        efforts: vec![
            ReasoningEffortInfo {
                id: "off".to_string(),
                name: "Off".to_string(),
                description: Some("Use for simple tasks that do not need reasoning.".to_string()),
            },
            ReasoningEffortInfo {
                id: "low".to_string(),
                name: "Low".to_string(),
                description: Some("Prefer for routine or latency-sensitive tasks.".to_string()),
            },
            ReasoningEffortInfo {
                id: "high".to_string(),
                name: "High".to_string(),
                description: Some("The default balance for most tasks.".to_string()),
            },
            ReasoningEffortInfo {
                id: "max".to_string(),
                name: "Max".to_string(),
                description: Some("Reserve for the hardest quality-first tasks.".to_string()),
            },
        ],
        // 连接的缺省档位：`off` / `low` / `max` 原样，其余（含没配）落 `high`。
        default_effort: Some(
            match default_effort {
                Some(ReasoningEffort::Off) => "off",
                Some(ReasoningEffort::Low) => "low",
                Some(ReasoningEffort::Max) => "max",
                Some(ReasoningEffort::High) | None => "high",
            }
            .to_string(),
        ),
    }
}

/// 一个精确 provider / model 路由的能力元数据（上游 `modelInfo`）。
///
/// 不在目录里的模型**不拒**：回 `{provider, id: model, name: model}` + 连接级缺省能力
/// （上下文容量用 `default_context_window`，输出上限用连接的 `max_tokens`，两种中途更新模式都没有）。
pub fn catalog_model_info(
    connection: &DeepSeekConnection,
    provider: &str,
    model: &str,
) -> ResolvedModelInfo {
    let configured = connection.model_entry(model);
    let context_window = configured
        .and_then(|entry| entry.context_window)
        .unwrap_or(connection.default_context_window);
    let default_max_tokens = configured
        .and_then(|entry| entry.max_tokens)
        .unwrap_or(connection.max_tokens);
    ResolvedModelInfo {
        provider: provider.to_string(),
        id: model.to_string(),
        name: configured
            .and_then(|entry| entry.name.clone())
            .unwrap_or_else(|| model.to_string()),
        context_window: Some(context_window),
        default_max_tokens: Some(default_max_tokens),
        reasoning: Some(reasoning_efforts(
            connection.defaults.thinking,
            connection.defaults.reasoning_effort,
        )),
        system_prompt_update: configured.and_then(|entry| entry.system_prompt_update.clone()),
        tool_update: configured.and_then(|entry| entry.tool_update.clone()),
    }
}
