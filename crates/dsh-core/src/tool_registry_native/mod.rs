//! 原生工具根注册表（方案 §6.11；账本 P105-B10）。
//!
//! 对应上游 `tool-registry-native`（44 行）：造一个 [`NativeToolRegistry`] 作根，按配置的 `allow`
//! 名单决定它**给出哪些条目**（名单只影响可见性，不影响贡献 —— `register` / `include` 照进内层根）：
//!
//! | 配置 | 语义 |
//! |---|---|
//! | 省略 `allow`（`None`） | 全给（原样 `set_root`） |
//! | `allow: []`（`Some(vec![])`） | 一个不给（`get_all` 空、`get` 全 `None`） |
//! | `allow: ["a"]` | 只给名单里的名字 |
//!
//! 插件 [`NativeToolRegistryPlugin`] 的名字是 `"native-tool-registry"`、要求 `tools` 服务（`inject`）；
//! 它把根装进 `ctx.tools.set_root`（`ctx.effect`，插件卸载 ⇒ 根卸载 —— 卸载的根留在根表里，
//! 之后调用回 `TOOL_REGISTRY_UNAVAILABLE`，不落到别的根上）。
//!
//! 配置不合法（`allow` 不是数组 / 元素不是非空字符串 / 顶层不是对象）⇒ 插件加载失败
//! （[`CordisError`]，消息点名配置键 `allow`）。

use std::collections::HashSet;
use std::fmt;
use std::rc::Rc;

use cordis_core::{Context, CordisError, Disposer, ErrorCode, Inject, LocalBoxFuture, Plugin};
use serde_json::Value;

use crate::scope::ScopeKey;
use crate::tools::definition::ToolDefinition;
use crate::tools::registry::{NativeToolRegistry, ToolRegistry};
use crate::tools::result::CompositionFault;
use crate::tools::service::TOOLS;

/// 插件名（`ctx.plugin` 的身份与 fiber 名字）。
pub const PLUGIN_NAME: &str = "native-tool-registry";

/// 原生根插件与根标签共用的缺省标签。
pub const ROOT_LABEL: &str = "native-tool-registry";

/// 原生根注册表的配置（方案 §6.11）：`allow: None`（省略 = 全给）与 `Some(vec![])`（一个不给）**不同**。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NativeRegistryConfig {
    /// 这个根可以声明与执行的工具名（`None` = 全给；`Some([])` = 一个不给）。
    pub allow: Option<Vec<String>>,
}

/// 配置不合法时的消息（点名配置键 `allow`）。
fn config_error(detail: &str) -> CordisError {
    CordisError::new(
        ErrorCode::PluginInvalid,
        format!("{PLUGIN_NAME}: invalid config: {detail}"),
    )
}

impl NativeRegistryConfig {
    /// 从插件配置值解析（`null` 或缺 `allow` ⇒ 全给；`allow` 必须是非空字符串的数组）。
    ///
    /// # Errors
    ///
    /// [`CordisError`]（`plugin.invalid`）：顶层不是对象 / `allow` 不是数组 / `allow` 里有空串或非字符串
    /// （消息点名配置键 `allow`）。
    pub fn from_value(config: &Value) -> Result<Self, CordisError> {
        let allow = match config {
            Value::Null => None,
            Value::Object(map) => match map.get("allow") {
                None => None,
                Some(Value::Array(items)) => Some(parse_allow(items)?),
                Some(_) => {
                    return Err(config_error(
                        "config key \"allow\" must be an array of non-empty tool names (omit it to offer every visible tool)",
                    ))
                }
            },
            _ => {
                return Err(config_error(
                    "config must be an object with an optional \"allow\" array (or null to offer every visible tool)",
                ))
            }
        };
        Ok(Self { allow })
    }
}

fn parse_allow(items: &[Value]) -> Result<Vec<String>, CordisError> {
    items
        .iter()
        .map(|item| match item {
            Value::String(name) if !name.is_empty() => Ok(name.clone()),
            _ => Err(config_error(
                "config key \"allow\" must be an array of non-empty tool names",
            )),
        })
        .collect()
}

/// 带 `allow` 名单的根包装（上游 `apply` 里 `ctx.tools.setRoot({...})` 那个对象）：名单只影响
/// **可见性**（`get` / `get_all` 过滤），`register` / `include` 照进内层根。
struct AllowListedRegistry {
    inner: Rc<NativeToolRegistry>,
    allowed: HashSet<String>,
}

impl fmt::Debug for AllowListedRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AllowListedRegistry")
            .field("inner", &self.inner)
            .field("allowed", &self.allowed)
            .finish()
    }
}

impl ToolRegistry for AllowListedRegistry {
    fn register(&self, tool: Rc<ToolDefinition>) -> Result<Disposer, CompositionFault> {
        self.inner.register(tool)
    }

    fn include(&self, registry: Rc<dyn ToolRegistry>) -> Result<Disposer, CompositionFault> {
        self.inner.include(registry)
    }

    fn get(
        &self,
        name: &str,
        scope: Option<&ScopeKey>,
    ) -> Result<Option<Rc<ToolDefinition>>, CompositionFault> {
        match self.allowed.contains(name) {
            true => self.inner.get(name, scope),
            false => Ok(None),
        }
    }

    fn get_all(
        &self,
        scope: Option<&ScopeKey>,
    ) -> Result<Vec<Rc<ToolDefinition>>, CompositionFault> {
        self.inner.get_all(scope).map(|list| {
            list.into_iter()
                .filter(|tool| self.allowed.contains(&tool.name))
                .collect()
        })
    }
}

/// `native-tool-registry` 插件（方案 §6.11）：造一个原生根并按 `allow` 名单装进 `ctx.tools`。
///
/// `inject = ["tools"]`（`tools` 服务没挂时 fiber 停在 `Pending`）；`set_root` 挂在插件的 fiber 上
/// （插件卸载 ⇒ 根卸载、槽留在根表里）。
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeToolRegistryPlugin;

impl Plugin for NativeToolRegistryPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn inject(&self) -> Inject {
        Inject::of(&["tools"])
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let config = NativeRegistryConfig::from_value(&config)?;
            let tools = ctx.get(&TOOLS).ok_or_else(|| {
                config_error("the \"tools\" service is not mounted; load the tools plugin first")
            })?;
            let root = Rc::new(NativeToolRegistry::new(ROOT_LABEL));
            let registry: Rc<dyn ToolRegistry> = match config.allow {
                None => root,
                Some(names) => Rc::new(AllowListedRegistry {
                    inner: root,
                    allowed: names.into_iter().collect(),
                }),
            };
            let _ = tools.set_root(&ctx, registry).map_err(|fault| {
                CordisError::new(
                    ErrorCode::PluginInvalid,
                    format!("{PLUGIN_NAME}: failed to install the root tool registry: {fault}"),
                )
            })?;
            Ok(())
        })
    }
}
