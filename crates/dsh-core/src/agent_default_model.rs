//! 部署默认模型（方案 v1.6 §6.12；账本 P106-B30；例外 **E3**）。
//!
//! 对应上游 `agent-default-model`（`packages/core/agent-default-model/src/index.ts`，98 行）：本期只有
//! **只读**那一面 ——
//!
//! | 面 | 语义 |
//! |---|---|
//! | [`AgentDefaultModelConfig`] | 三份配置：`provider` / `model`（**必填非空**）与 `reasoning_effort`（可缺省） |
//! | `current_selection()` | 把配置逐字段映射成一条 [`ModelSelection`]；`reasoning_effort` 缺省时**返回结构里就没有这个键**（不写 `null`，§5.2） |
//! | `save_selection(ModelSelection)` | **空操作**（本单元没有 `configEditor` / `settings` 服务；例外 E3，批次 2 再补） |
//! | 服务键 [`AGENT_DEFAULT_MODEL`]（`agent_default_model`） | 由本模块的插件 [`AgentDefaultModelPlugin`] 在装配时提供 |
//!
//! ## 注入方：部署装配（不是 env、不是全局单例）
//!
//! 配置由**部署装配**（装配里那一行插件的 config）注入：同一个进程里装两份不同 config 的插件实例，
//! 得到的就是两份不同的默认模型 —— 模块里**没有**环境变量读取、**没有**全局单例存储、**不挂**
//! `settings`（方案 §6.12 写死）。测试（`tests/p106_flow.rs`）自己注 config 自己断言。
//!
//! ## 配置面与 §5.2 的落盘载荷同名
//!
//! 结构字段 `provider` / `model` / `reasoning_effort` 与 [`ModelSelection`] 一一对应；插件配置值
//! （JSON）的键是 `provider` / `model` / `reasoningEffort`（与 `model/selection` 的落盘载荷同一套键，
//! 见 [`ModelSelection::to_json`]）。**这就是 E3「只读」的前提**：配置面由装配给，本单元不写回。
//!
//! **键集是 [`ModelSelection::from_json`] 的第二份副本**：`provider` / `model` / `reasoningEffort`
//! 三键在 [`AgentDefaultModelConfig::from_value`] 与 [`ModelSelection::from_json`] 各写一遍
//! （`§5.2` 的落盘载荷口径）；**改 §5.2 时两处一起改**，别只动一处。
//!
//! ## 校验口径
//!
//! `provider` / `model` 必填非空；`reasoning_effort` 可缺省，给了就不得是空串 —— 与
//! [`ModelSelection::new`] **同一份**规则（本模块不另写一套）。

use std::rc::Rc;

use cordis_core::{Context, CordisError, LocalBoxFuture, Plugin, ServiceKey};
use serde_json::Value as JsonValue;

use crate::agent::values::ModelSelection;
use crate::error::DshError;

/// 服务键：`agent_default_model`（§6.12）。
pub const AGENT_DEFAULT_MODEL: ServiceKey<AgentDefaultModel> =
    ServiceKey::new("agent_default_model");

/// 插件名（`agent-default-model`）。
pub const PLUGIN_NAME: &str = "agent-default-model";

/// 配置里三份字段的 JSON 键（与 `model/selection` 的落盘载荷同一套键，§5.2）。
const PROVIDER_KEY: &str = "provider";
const MODEL_KEY: &str = "model";
const REASONING_EFFORT_KEY: &str = "reasoningEffort";

/// 配置不合法时的消息（点名配置键；与 `tool_registry_native` 的 `config_error` 同形）。
fn config_error(detail: &str) -> CordisError {
    CordisError::new(
        cordis_core::ErrorCode::PluginInvalid,
        format!("{PLUGIN_NAME}: invalid config: {detail}"),
    )
}

/// 部署默认模型的配置（§6.12）：`provider` / `model` 必填非空，`reasoning_effort` 可缺省。
///
/// 字段名与 §5.2 的落盘载荷一致；**由部署装配注入**（插件 config），不读 env、不建全局单例、
/// 不挂 `settings`。`None` 的 `reasoning_effort` 意思是「走适配器默认」，映射出来的
/// [`ModelSelection`] 里**没有这个键**（不写 `null`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentDefaultModelConfig {
    /// 默认 provider 路由（必填非空）。
    pub provider: String,
    /// 默认模型 id（必填非空）。
    pub model: String,
    /// 显式推理档位（`None` = 走适配器默认）。
    pub reasoning_effort: Option<String>,
}

impl AgentDefaultModelConfig {
    /// 造一份配置：口径与 [`ModelSelection::new`] **同一份**（`provider` / `model` 非空，
    /// `reasoning_effort` 给了就非空）。
    ///
    /// # Errors
    ///
    /// `session.message_shape`：`provider` / `model` 是空串，或 `reasoning_effort` 是空串。
    pub fn new(
        provider: impl Into<String>,
        model: impl Into<String>,
        reasoning_effort: Option<String>,
    ) -> Result<Self, DshError> {
        let selection = ModelSelection::new(provider, model, reasoning_effort)?;
        Ok(Self::from_selection(&selection))
    }

    /// 把一份选择的三份字段抄回配置（[`ModelSelection`] 的字段访问口逐一取）。
    fn from_selection(selection: &ModelSelection) -> Self {
        Self {
            provider: selection.provider().to_string(),
            model: selection.model().to_string(),
            reasoning_effort: selection.reasoning_effort().map(str::to_owned),
        }
    }

    /// 逐字段映射成一条 [`ModelSelection`]（`reasoning_effort` 为 `None` 时返回结构里没有这个键）。
    ///
    /// # Errors
    ///
    /// `session.message_shape`：字段被直接改成空串（`pub` 字段的兜底；走 [`Self::new`] 不会发生）。
    fn to_selection(&self) -> Result<ModelSelection, DshError> {
        ModelSelection::new(
            self.provider.clone(),
            self.model.clone(),
            self.reasoning_effort.clone(),
        )
    }

    /// 从插件配置值解析：`{provider, model, reasoningEffort?}`（与 `model/selection` 的落盘载荷同一套键）。
    ///
    /// # Errors
    ///
    /// [`CordisError`]（`plugin.invalid`）：顶层不是对象 / 缺 `provider` 或 `model` /
    /// 字段不是字符串或为空串 / `reasoningEffort` 是空串 / 有别的键（消息点名配置键）。
    pub fn from_value(config: &JsonValue) -> Result<Self, CordisError> {
        let Some(object) = config.as_object() else {
            return Err(config_error(
                "config must be an object with non-empty string \"provider\" and \"model\" (and an optional \"reasoningEffort\")",
            ));
        };
        for key in object.keys() {
            if !matches!(
                key.as_str(),
                PROVIDER_KEY | MODEL_KEY | REASONING_EFFORT_KEY
            ) {
                return Err(config_error(&format!(
                    "unexpected config key \"{key}\" (only \"provider\", \"model\" and \"reasoningEffort\" are allowed)"
                )));
            }
        }
        let text_field = |name: &str| -> Result<String, CordisError> {
            match object.get(name) {
                Some(JsonValue::String(text)) if !text.is_empty() => Ok(text.clone()),
                Some(JsonValue::String(_)) => Err(config_error(&format!(
                    "config key \"{name}\" must be a non-empty string"
                ))),
                Some(_) => Err(config_error(&format!(
                    "config key \"{name}\" must be a string"
                ))),
                None => Err(config_error(&format!(
                    "config key \"{name}\" is required (a non-empty string)"
                ))),
            }
        };
        let provider = text_field(PROVIDER_KEY)?;
        let model = text_field(MODEL_KEY)?;
        let reasoning_effort = match object.get(REASONING_EFFORT_KEY) {
            None => None,
            Some(JsonValue::String(text)) if !text.is_empty() => Some(text.clone()),
            Some(_) => {
                return Err(config_error(&format!(
                    "config key \"{REASONING_EFFORT_KEY}\" must be a non-empty string when present (omit it to use the adapter default)"
                )))
            }
        };
        Self::new(provider, model, reasoning_effort).map_err(|err| config_error(&err.to_string()))
    }
}

/// `agent_default_model` 服务（§6.12）：**只读**的部署默认模型。
///
/// 由 [`AgentDefaultModelPlugin`] 在装配时按注入的 [`AgentDefaultModelConfig`] 提供；
/// `current_selection()` 回按配置映射好的 [`ModelSelection`]，`save_selection()` 是**空操作**
/// （无 `configEditor` 服务，例外 E3）。
#[derive(Debug, Clone)]
pub struct AgentDefaultModel {
    config: AgentDefaultModelConfig,
    selection: ModelSelection,
}

impl AgentDefaultModel {
    /// 按一份配置造服务：三份字段在构造时就映射成 [`ModelSelection`]（逐字段映射，一次校验）。
    ///
    /// # Errors
    ///
    /// `session.message_shape`：`provider` / `model` 是空串，或 `reasoning_effort` 是空串
    /// （字段是 `pub`，直接写字段的调用方才走到这里；走 [`AgentDefaultModelConfig::new`] 不会）。
    pub fn new(config: AgentDefaultModelConfig) -> Result<Self, DshError> {
        let selection = config.to_selection()?;
        Ok(Self { config, selection })
    }

    /// 注入的那份配置（诊断 / 断言用；服务本身不改它）。
    pub fn config(&self) -> &AgentDefaultModelConfig {
        &self.config
    }

    /// 当前的默认模型选择（§6.12 的判法）：三份字段逐项映射到 [`ModelSelection`]；
    /// `reasoning_effort` 缺省时返回结构里**没有这个键**（不写 `null`）。
    ///
    /// **构造时映射并缓存，配置不可变**：映射在一次 [`Self::new`] 里做完（那一次校验也做完了），
    /// 之后每次读取都是同一份快照的克隆；服务本身不改配置（`save_selection` 是空操作，E3）。
    pub fn current_selection(&self) -> ModelSelection {
        self.selection.clone()
    }

    /// 保存一份默认模型选择 —— 本单元**空操作**（例外 E3）。
    ///
    /// 本期没有 `configEditor` / `settings` 服务，默认模型**不回写配置**：不落盘、不改
    /// [`Self::current_selection`] 的读数，返回的 future 立刻完成。批次 2 接 `settings` 再补。
    pub fn save_selection(&self, selection: ModelSelection) -> LocalBoxFuture<'static, ()> {
        // 空操作：选择直接丢开（E3）。写成 async 块是为了保持「调用方照常 await」这一面。
        drop(selection);
        Box::pin(async {})
    }
}

/// `agent-default-model` 插件（§6.12）：按注入的配置提供 `agent_default_model` 服务。
///
/// 没有 `inject`（只读配置，不依赖别的服务）；配置不合法 ⇒ 插件加载失败（[`CordisError`]，
/// 消息点名配置键）。服务是插件 fiber 的 effect：卸载即退役。
#[derive(Debug, Clone, Copy, Default)]
pub struct AgentDefaultModelPlugin;

impl Plugin for AgentDefaultModelPlugin {
    type Config = JsonValue;

    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        config: JsonValue,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let config = AgentDefaultModelConfig::from_value(&config)?;
            let service =
                AgentDefaultModel::new(config).map_err(|err| config_error(&err.to_string()))?;
            ctx.provide(AGENT_DEFAULT_MODEL, Rc::new(service))?;
            Ok(())
        })
    }
}
