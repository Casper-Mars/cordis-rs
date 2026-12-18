//! 插件配置（API-7）。M1 只有「激活时校验一次」的最小 Config；schema / volatile 是 M2。

use serde_json::Value;

use crate::error::ConfigError;

/// 插件配置（API-7）：校验并归一化原始配置文本。
///
/// 需要 `Clone`：同一 fiber 每次激活都要把配置交给 `Plugin::apply`（`restart()` / 依赖收敛会重跑）。
pub trait Config: Sized + Clone + 'static {
    /// 校验并归一化原始配置文本。
    ///
    /// # Errors
    ///
    /// 配置不合法时返回 `ConfigError`；调用方（`Fiber::update` / 激活）把它转成
    /// `config.invalid`。
    fn validate(raw: &Value) -> Result<Self, ConfigError>;

    /// 把有效配置导出成配置原文（写 `Fiber::config_effective`，§6.4）。
    ///
    /// 默认 `Value::Null`：M1 只有这一处写入点，M2 的 loader 会给出真正的配置原文。
    fn to_raw(&self) -> Value {
        Value::Null
    }
}

/// 无结构配置：原文照收（`ctx.inject` 的匿名插件用它）。
impl Config for Value {
    fn validate(raw: &Value) -> Result<Self, ConfigError> {
        Ok(raw.clone())
    }

    fn to_raw(&self) -> Value {
        self.clone()
    }
}
