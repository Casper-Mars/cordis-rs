//! 连接事实与配置解析（P1-03 方案 §6.3；上游 `config.ts` / `types.ts` 的协议子集）。
//!
//! 一次解析产生一份冻结的 [`DeepSeekConnection`]：端点、缺省请求值、静态目录、空闲预算、重试策略与
//! 端点安全开关。**不含**图片 / Files 的 6 个字段（不做，D-P1-03-12），也**不读环境变量**
//! （`DEEPSEEK_BASE_URL` 之类归装配层 P1-14，记进账本 §10 例外）。
//!
//! 端点安全（D-P1-03-19）：`base_url` 必须 `https://`，除非配置显式 `allow_insecure_http = true`
//! （凭据是明文头，写到 `http://` 上等于泄漏；回环用例走显式放行）。非 `https` / 带用户名口令 /
//! 带查询串或片段一律 `INVALID_CONFIG`。

use serde_json::Value as JsonValue;

use crate::llm::{
    resolve_retry_policy, LlmError, LlmFailure, LlmFailureCode, ResolvedRetryPolicy,
    RetryPolicyConfig,
};

/// 缺省端点（官方 Messages 根；自定义路径原样保留）。
pub const DEFAULT_BASE_URL: &str = "https://api.deepseek.com/anthropic";

/// 缺省单次请求输出上限。
pub const DEFAULT_MAX_TOKENS: u64 = 256_000;

/// 缺省上下文容量（目录里没给精确值时用它）。
pub const DEFAULT_CONTEXT_WINDOW: u64 = 1_000_000;

/// 缺省空闲预算（一次流式读的最长无活动间隔，毫秒）。
pub const DEFAULT_STREAM_IDLE_TIMEOUT_MS: u64 = 300_000;

/// 缺省 provider 展示名（`provider_info` 的 `name`；provider 可覆盖成自己的品牌名）。
pub const DEFAULT_PROVIDER_NAME: &str = "DeepSeek";

/// 支持的四档推理档位（从低到高）。
pub const REASONING_EFFORTS: [&str; 4] = ["off", "low", "high", "max"];

/// `systemPromptUpdate` 唯一认识的取值：端点会读历史里最新的一条 `system`。
pub const SYSTEM_PROMPT_UPDATE_IN_HISTORY: &str = "in-history";

/// `toolUpdate` 认识的取值：只认 `tool_addition`。
pub const TOOL_UPDATE_ADDITION_ONLY: &str = "addition-only";

/// `toolUpdate` 认识的取值：`tool_addition` 与 `tool_removal` 都认。
pub const TOOL_UPDATE_IN_HISTORY: &str = "in-history";

/// thinking 模式的缺省（`enabled` / `disabled`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThinkingMode {
    /// `enabled`（缺省）。
    #[default]
    Enabled,
    /// `disabled`：不再发 `output_config`，档位只能是 `off`。
    Disabled,
}

impl ThinkingMode {
    /// 从字符串解析（只认 `enabled` / `disabled`）。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "enabled" => Some(ThinkingMode::Enabled),
            "disabled" => Some(ThinkingMode::Disabled),
            _ => None,
        }
    }

    /// 落盘字符串。
    pub const fn as_str(self) -> &'static str {
        match self {
            ThinkingMode::Enabled => "enabled",
            ThinkingMode::Disabled => "disabled",
        }
    }
}

/// 推理档位（`off` / `low` / `high` / `max`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReasoningEffort {
    /// `off`：`thinking.type = disabled` 且不带 `output_config`。
    Off,
    /// `low`。
    Low,
    /// `high`（thinking 开着时的缺省）。
    High,
    /// `max`。
    Max,
}

impl ReasoningEffort {
    /// 从字符串解析（不在四值里就是 `None` —— 由调用方按 `UNSUPPORTED_REASONING_EFFORT` 拒）。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "off" => Some(ReasoningEffort::Off),
            "low" => Some(ReasoningEffort::Low),
            "high" => Some(ReasoningEffort::High),
            "max" => Some(ReasoningEffort::Max),
            _ => None,
        }
    }

    /// 落盘字符串。
    pub const fn as_str(self) -> &'static str {
        match self {
            ReasoningEffort::Off => "off",
            ReasoningEffort::Low => "low",
            ReasoningEffort::High => "high",
            ReasoningEffort::Max => "max",
        }
    }
}

/// 每条请求都会套上的缺省（thinking 模式与档位）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RequestDefaults {
    /// `thinking` 缺省（缺省 `enabled`）。
    pub thinking: ThinkingMode,
    /// `reasoningEffort` 缺省（没配就是 `None`：开 thinking 时落 `high`）。
    pub reasoning_effort: Option<ReasoningEffort>,
}

/// 静态目录里的一个模型条目（上游 `DeepSeekCatalogModel`；不含图片 / 模态字段）。
#[derive(Debug, Clone, PartialEq)]
pub struct DeepSeekCatalogModel {
    /// wire 模型 id。
    pub id: String,
    /// 选择器里的展示名（缺省用 `id`）。
    pub name: Option<String>,
    /// 选择器里的补充说明（部署方有多个相近模型时用）。
    pub description: Option<String>,
    /// 已知的上下文容量（不知道就不填：回落到连接的 `default_context_window`）。
    pub context_window: Option<u64>,
    /// 该模型的输出上限（缺省回落到连接的 `max_tokens`）。
    pub max_tokens: Option<u64>,
    /// `in-history` = 端点会读历史里最新的 `system`；缺省 = 只读开头一条。
    pub system_prompt_update: Option<String>,
    /// `addition-only` / `in-history`；缺省 = 每次声明完整工具表。
    pub tool_update: Option<String>,
}

/// 一次解析冻结的连接事实（上游 `DeepSeekConnectionOptions` 的协议子集）。
#[derive(Debug, Clone, PartialEq)]
pub struct DeepSeekConnection {
    /// Messages API 根（自定义路径原样保留；由 `messages_api::messages_api_root` 补 `/v1`）。
    pub base_url: String,
    /// 缺省请求值。
    pub defaults: RequestDefaults,
    /// 缺省输出上限（请求值与目录值都没有时用它）。
    pub max_tokens: u64,
    /// 缺省上下文容量（目录里没给精确值时用它）。
    pub default_context_window: u64,
    /// 静态目录（请求不受它限制：不在目录里的模型照发，只是没有精确能力）。
    pub models: Vec<DeepSeekCatalogModel>,
    /// 空闲预算（毫秒）：一次流式读的最长无活动间隔。
    pub stream_idle_timeout_ms: u64,
    /// 已解析、已冻结的重试策略（决策由 `llm_retry::plan_retry` 做；适配器只负责报出来）。
    pub retry_policy: ResolvedRetryPolicy,
    /// 是否放行明文 `http://` 端点（缺省 `false`）。
    pub allow_insecure_http: bool,
}

impl DeepSeekConnection {
    /// 全缺省的连接事实（官方端点 + 两个内置模型 + 缺省重试策略；不放行明文）。
    ///
    /// # Errors
    ///
    /// 缺省重试策略解析不出来（不该发生：缺省值合法）。
    pub fn public_default() -> Result<Self, LlmError> {
        resolve_options(&DeepSeekOptions::default())
    }

    /// 目录里该模型的条目（没有就是 `None`，请求照发）。
    pub fn model_entry(&self, model: &str) -> Option<&DeepSeekCatalogModel> {
        self.models.iter().find(|entry| entry.id == model)
    }
}

/// 未校验的配置输入（上游 `Options` 的协议子集；字段全 `Option`，缺省见各常量）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DeepSeekOptions {
    /// 端点根（缺省 [`DEFAULT_BASE_URL`]）。
    pub base_url: Option<String>,
    /// thinking 缺省模式。
    pub thinking: Option<ThinkingMode>,
    /// 缺省推理档位（字符串：不在四值里要按 `INVALID_CONFIG` 拒）。
    pub reasoning_effort: Option<String>,
    /// 缺省输出上限。
    pub max_tokens: Option<u64>,
    /// 缺省上下文容量。
    pub default_context_window: Option<u64>,
    /// 静态目录（缺省 = 两个内置模型）。
    pub models: Option<Vec<DeepSeekCatalogModel>>,
    /// 空闲预算（毫秒）。
    pub stream_idle_timeout_ms: Option<u64>,
    /// 重试策略配置（缺省 = `normal` 缺省值）。
    pub retry_policy: Option<RetryPolicyConfig>,
    /// 是否放行明文 `http://` 端点（缺省 `false`）。
    pub allow_insecure_http: Option<bool>,
}

impl DeepSeekOptions {
    /// 只给一个端点（其余全缺省；回环用例用）。
    #[must_use]
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }

    /// 放行明文 `http://`（回环用例显式放行；缺省拒）。
    #[must_use]
    pub fn with_allow_insecure_http(mut self, allow: bool) -> Self {
        self.allow_insecure_http = Some(allow);
        self
    }
}

fn invalid(message: impl Into<String>) -> LlmError {
    LlmError::new(LlmFailure::new(message, LlmFailureCode::InvalidConfig))
}

/// 校验并冻结一份连接事实（方案 §6.3 / D-P1-03-19）。
///
/// 校验项（逐条对上上游 `resolveAdapterOptions` 的拒绝面，去掉图片 / Files 的字段）：
///
/// - `base_url`：必须是 `https://`，除非 `allow_insecure_http = true`（`http://` 才放行）；
///   其它协议、带用户名口令、带查询串、带片段一律拒（尾斜杠原样保留）；
/// - 档位：不在 `off` / `low` / `high` / `max` 里，或 `thinking = disabled` 而档位不是 `off` ⇒ 拒；
/// - 目录：`id` 非空、不重复；`name` 给了就非空；两种「中途更新」模式只认已知取值；
/// - 数值：`max_tokens` / `default_context_window` / `stream_idle_timeout_ms` 都必须 > 0。
///
/// # Errors
///
/// `INVALID_CONFIG`：上面任一条不满足（消息点名是哪一条）。
pub fn resolve_options(options: &DeepSeekOptions) -> Result<DeepSeekConnection, LlmError> {
    let allow_insecure_http = options.allow_insecure_http.unwrap_or(false);
    let base_url = options
        .base_url
        .clone()
        .unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
    validate_base_url(&base_url, allow_insecure_http)?;

    let thinking = options.thinking.unwrap_or_default();
    let reasoning_effort = match &options.reasoning_effort {
        None => None,
        Some(raw) => match ReasoningEffort::parse(raw) {
            Some(effort) => Some(effort),
            None => {
                return Err(invalid(format!(
                    "llm-deepseek: unsupported reasoning effort {raw:?} (expected off / low / high / max)"
                )))
            }
        },
    };
    if thinking == ThinkingMode::Disabled
        && reasoning_effort.is_some_and(|effort| effort != ReasoningEffort::Off)
    {
        return Err(invalid(
            "llm-deepseek: reasoning effort must be off when thinking is disabled",
        ));
    }

    let max_tokens = options.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS);
    if max_tokens == 0 {
        return Err(invalid("llm-deepseek: maxTokens must be positive"));
    }
    let default_context_window = options
        .default_context_window
        .unwrap_or(DEFAULT_CONTEXT_WINDOW);
    if default_context_window == 0 {
        return Err(invalid(
            "llm-deepseek: defaultContextWindow must be positive",
        ));
    }
    let stream_idle_timeout_ms = options
        .stream_idle_timeout_ms
        .unwrap_or(DEFAULT_STREAM_IDLE_TIMEOUT_MS);
    if stream_idle_timeout_ms == 0 {
        return Err(invalid(
            "llm-deepseek: streamIdleTimeoutMs must be positive",
        ));
    }

    let models = match &options.models {
        None => crate::llm_deepseek::catalog::default_models(),
        Some(models) => {
            validate_models(models)?;
            models.clone()
        }
    };

    let retry_policy = resolve_retry_policy(options.retry_policy.as_ref())?;

    Ok(DeepSeekConnection {
        base_url,
        defaults: RequestDefaults {
            thinking,
            reasoning_effort,
        },
        max_tokens,
        default_context_window,
        models,
        stream_idle_timeout_ms,
        retry_policy,
        allow_insecure_http,
    })
}

fn validate_models(models: &[DeepSeekCatalogModel]) -> Result<(), LlmError> {
    let mut seen: Vec<&str> = Vec::with_capacity(models.len());
    for model in models {
        if model.id.is_empty() {
            return Err(invalid("llm-deepseek: catalog model id must not be empty"));
        }
        if seen.contains(&model.id.as_str()) {
            return Err(invalid(format!(
                "llm-deepseek: duplicate catalog model id {:?}",
                model.id
            )));
        }
        seen.push(&model.id);
        if model.name.as_deref() == Some("") {
            return Err(invalid(format!(
                "llm-deepseek: catalog model {:?} has an empty name",
                model.id
            )));
        }
        if let Some(update) = &model.system_prompt_update {
            if update != SYSTEM_PROMPT_UPDATE_IN_HISTORY {
                return Err(invalid(format!(
                    "llm-deepseek: model {:?} has unsupported systemPromptUpdate {update:?}",
                    model.id
                )));
            }
        }
        if let Some(update) = &model.tool_update {
            if update != TOOL_UPDATE_ADDITION_ONLY && update != TOOL_UPDATE_IN_HISTORY {
                return Err(invalid(format!(
                    "llm-deepseek: model {:?} has unsupported toolUpdate {update:?}",
                    model.id
                )));
            }
        }
        if model.max_tokens == Some(0) {
            return Err(invalid(format!(
                "llm-deepseek: model {:?} has a zero maxTokens",
                model.id
            )));
        }
        if model.context_window == Some(0) {
            return Err(invalid(format!(
                "llm-deepseek: model {:?} has a zero contextWindow",
                model.id
            )));
        }
    }
    Ok(())
}

fn validate_base_url(base_url: &str, allow_insecure_http: bool) -> Result<(), LlmError> {
    let Some((scheme, rest)) = base_url.split_once("://") else {
        return Err(invalid(format!(
            "llm-deepseek: baseURL {base_url:?} must be an absolute https URL"
        )));
    };
    let https = scheme.eq_ignore_ascii_case("https");
    let http = scheme.eq_ignore_ascii_case("http");
    if !https && !http {
        return Err(invalid(format!(
            "llm-deepseek: unsupported baseURL scheme {scheme:?} (only https is accepted)"
        )));
    }
    if http && !allow_insecure_http {
        return Err(invalid(format!(
            "llm-deepseek: refused a plaintext baseURL {base_url:?}: allow_insecure_http is false by default"
        )));
    }
    // authority 段 = 到第一个 '/' 之前。
    let authority = match rest.split_once('/') {
        Some((authority, _)) => authority,
        None => rest,
    };
    if authority.is_empty() {
        return Err(invalid(format!(
            "llm-deepseek: baseURL {base_url:?} has no host"
        )));
    }
    if authority.contains('@') {
        return Err(invalid(format!(
            "llm-deepseek: baseURL {base_url:?} must not carry credentials"
        )));
    }
    if base_url.contains('?') || base_url.contains('#') {
        return Err(invalid(format!(
            "llm-deepseek: baseURL {base_url:?} must not carry a query or fragment"
        )));
    }
    Ok(())
}

/// 目录条目的 JSON 视图（诊断与用例用；`None` 的键不出现）。
pub fn catalog_model_json(model: &DeepSeekCatalogModel) -> JsonValue {
    let mut object = serde_json::Map::new();
    object.insert("id".into(), JsonValue::String(model.id.clone()));
    if let Some(name) = &model.name {
        object.insert("name".into(), JsonValue::String(name.clone()));
    }
    if let Some(description) = &model.description {
        object.insert("description".into(), JsonValue::String(description.clone()));
    }
    if let Some(context_window) = model.context_window {
        object.insert("contextWindow".into(), JsonValue::from(context_window));
    }
    if let Some(max_tokens) = model.max_tokens {
        object.insert("maxTokens".into(), JsonValue::from(max_tokens));
    }
    if let Some(update) = &model.system_prompt_update {
        object.insert(
            "systemPromptUpdate".into(),
            JsonValue::String(update.clone()),
        );
    }
    if let Some(update) = &model.tool_update {
        object.insert("toolUpdate".into(), JsonValue::String(update.clone()));
    }
    JsonValue::Object(object)
}
