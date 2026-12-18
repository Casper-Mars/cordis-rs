//! 插件配置（API-7）：schema + 校验 + 序列化往返 + 回写形状 + volatile 引用枚举。
//!
//! 五个方法**都有默认实现**（D-M2-03）：M1 手写的 `validate / to_raw` 实现不用补新方法也能编；
//! `#[derive(Config)]`（M2 第二段，`cordis-core-macros`）会生成 `schema` / `validate` /
//! `volatile_refs` / `simplify`，`to_raw` 走 serde。
//!
//! 注意默认实现的失败路径（D-M2-03）：忘写 `schema` 的类型悄悄退化成 `Any`（差异比较退回全量
//! raw 比较、`simplify` 也只脱一层）；忘写 `validate` 的类型会在校验时返回「未实现」错误，
//! 不会静默通过。

use serde_json::Value;

use crate::schema::{self, ConfigPath, SchemaNode, ValidationError, VolatileHandle};

/// 插件配置（API-7）：schema、校验、序列化往返、回写形状与 volatile 引用枚举。
///
/// 需要 `Clone`：同一 fiber 每次激活都要把配置交给 `Plugin::apply`（`restart()` / 依赖收敛会重跑）。
/// 需要 `Serialize / Deserialize` 的类型由用户自己 `#[derive]`（D-M2-02）；trait 本身不要求它们。
pub trait Config: Sized + Clone + 'static {
    /// 该配置的 schema（默认 `Any`：原样通过，没有默认值 / volatile 元数据）。
    ///
    /// 缺省是 `SchemaNode::any()`；忘写 schema 的类型会退化成 `Any`（差异比较退回全量 raw 比较）。
    fn schema() -> SchemaNode {
        SchemaNode::any()
    }

    /// 校验并归一化原始配置文本（默认实现返回「未实现」校验错误）。
    ///
    /// 默认实现无法通用地构造 `Self`（trait 没有 `Deserialize` 约束），因此它对没写
    /// `validate` 的类型**报错而不是静默通过**；`#[derive(Config)]` 会生成真正的实现，
    /// 手写实现也照旧提供它。
    ///
    /// # Errors
    ///
    /// 配置不合法时返回 [`ValidationError`]；调用方（`Fiber` 的激活 / 更新）把它转成
    /// `config.invalid`。
    fn validate(_raw: &Value) -> Result<Self, ValidationError> {
        Err(ValidationError::new(
            "Config::validate is not implemented for this type",
        ))
    }

    /// 把有效配置导出成可序列化形状（写 `Fiber::config_effective`；缺省 `Value::Null`）。
    fn to_raw(&self) -> Value {
        Value::Null
    }

    /// 回写形状（L12、S10）：等于默认的字段不落盘、volatile 字段落成快照值。
    ///
    /// 缺省 = `schema::simplify(&Self::schema(), &self.to_raw())`；`schema::simplify` 返回
    /// `None`（等于默认值）时本方法返回 `Value::Null`（API-7 的签名是 `Value`；
    /// 需要区分「不落盘」与「值就是 null」的调用方直接用 `schema::simplify` 的 `Option`）。
    fn simplify(&self) -> Value {
        schema::simplify(&Self::schema(), &self.to_raw()).unwrap_or(Value::Null)
    }

    /// volatile 引用枚举（K11）：`(路径, 类型擦除句柄)`；默认空（没有 volatile 引用的配置）。
    ///
    /// `#[derive(Config)]` 生成它；手写实现可以按自己的字段返回。
    fn volatile_refs(&self) -> Vec<(ConfigPath, VolatileHandle)> {
        Vec::new()
    }
}

/// 无结构配置：原文照收（`ctx.inject` 的匿名插件用它）。
impl Config for Value {
    fn schema() -> SchemaNode {
        SchemaNode::any()
    }

    fn validate(raw: &Value) -> Result<Self, ValidationError> {
        Ok(raw.clone())
    }

    fn to_raw(&self) -> Value {
        self.clone()
    }
}
