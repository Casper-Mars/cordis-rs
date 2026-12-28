//! 凭据插件（P1-03 方案 §6.4）：[`DeepSeekApiKeyPlugin`] 把 `deepseek-official` 路由注册进 `ctx.llm`。
//!
//! 注册归 `ctx.effect` 拥有：插件卸载（fiber dispose）时路由一起摘掉 —— 不写 `Drop`，卸载即摘。
//! 装载顺序：先 `LlmServicePlugin`（提供 `llm` 服务），再本插件；没有 `llm` 服务就装不上
//! （`PluginInvalid`，消息写明先装谁）。

use std::fmt;
use std::rc::Rc;

use cordis_core::{Context, CordisError, Disposer, ErrorCode, LocalBoxFuture, Plugin};
use serde_json::Value;

use crate::llm::{LlmRuntime, LLM};
use crate::llm_deepseek::DeepSeekAdapter;

use super::options::ApiKeyOptions;
use super::provider::DeepSeekApiKeyProvider;
use super::source::ApiKeySource;

/// 注册的 provider 路由键（与上游同名；方案 §6.4）。
pub const PROVIDER_ROUTE: &str = "deepseek-official";

/// api-key 凭据插件：装一个 `DeepSeekAdapter` + `DeepSeekApiKeyProvider`，注册 `deepseek-official`。
pub struct DeepSeekApiKeyPlugin {
    options: ApiKeyOptions,
    source: Option<Rc<dyn ApiKeySource>>,
}

impl DeepSeekApiKeyPlugin {
    /// 用选项造插件（凭据来源 = 进程环境）。
    pub fn new(options: ApiKeyOptions) -> Self {
        DeepSeekApiKeyPlugin {
            options,
            source: None,
        }
    }

    /// 用选项与注入的凭据来源造插件（P1-09 的凭证服务走这一条）。
    pub fn with_source(options: ApiKeyOptions, source: Rc<dyn ApiKeySource>) -> Self {
        DeepSeekApiKeyPlugin {
            options,
            source: Some(source),
        }
    }
}

impl fmt::Debug for DeepSeekApiKeyPlugin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeepSeekApiKeyPlugin")
            .field("options", &self.options)
            .field(
                "source",
                &self.source.as_ref().map(|_| "<dyn ApiKeySource>"),
            )
            .finish()
    }
}

impl Plugin for DeepSeekApiKeyPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        "llm-deepseek-api-key"
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let llm: Rc<LlmRuntime> = ctx.get(&LLM).ok_or_else(|| {
                CordisError::new(
                    ErrorCode::PluginInvalid,
                    "llm-deepseek-api-key requires the \"llm\" service: load the llm plugin before the api-key provider plugin",
                )
            })?;
            let provider = match &self.source {
                Some(source) => {
                    DeepSeekApiKeyProvider::with_source(self.options.clone(), Rc::clone(source))
                }
                None => DeepSeekApiKeyProvider::new(self.options.clone()),
            }
            .map_err(|err| {
                CordisError::new(
                    ErrorCode::PluginInvalid,
                    format!("llm-deepseek-api-key: cannot build the provider: {err}"),
                )
            })?;
            let adapter = Rc::new(DeepSeekAdapter::new(
                Rc::clone(&self.options.transport),
                Rc::new(provider),
            ));
            let registration = llm
                .register_adapter(vec![PROVIDER_ROUTE.to_string()], adapter)
                .map_err(|err| {
                    CordisError::new(
                        ErrorCode::PluginInvalid,
                        format!(
                            "llm-deepseek-api-key cannot register the {PROVIDER_ROUTE:?} route: {err}"
                        ),
                    )
                })?;
            let cleanup = registration.clone();
            let effect = ctx.effect("llm-deepseek-api-key.adapter", move |_scope| {
                Ok(Disposer::from_fn(move || cleanup.dispose()))
            });
            if let Err(err) = effect {
                // 挂 `ctx.effect` 失败：把刚注册的路由摘掉（`dispose` 幂等），不留「插件装失败但路由还在」
                // 的半装状态 —— 否则下一次装载会在 `DUPLICATE_ADAPTER` 上卡住。
                registration.dispose();
                return Err(err);
            }
            Ok(())
        })
    }
}
