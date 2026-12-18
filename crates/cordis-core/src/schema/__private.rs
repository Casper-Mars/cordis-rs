//! 派生宏生成代码用的支撑函数（`#[doc(hidden)]`；不是给手写调用方的公开 API）。
//!
//! `#[derive(Config)]` 的生成代码只引用 `::cordis_core::` 路径（设计 §1.3.1：与 serde derive 同形），
//! 所以值 ←→ 字段类型的 serde 转换、对象拼装与懒构造都收在这里，生成代码不直接写
//! `serde_json` / `serde` 的路径。
//!
//! 错误口径：schema 校验（`resolve`）先跑，负责 dsh 的英文文案与 `$.field` 路径；这里只把
//! **schema 放行但 Rust 类型装不下**（越界整数、未知形状、缺字段等）的 serde 报错转成
//! `ValidationError`：字段级转换带 `$.field` 路径，整结构体转换用根路径。
//!
//! 导出方向的**退化口径**：`to_raw` / `field_raw` / `volatile_raw` / `default_of` 的返回值是
//! `Value`（`Config::to_raw` 的签名没有错误通道），`Serialize` 失败时退回 `Value::Null`——
//! 只用于展示 / 回写，**不参与相等判定**；volatile 内容的比较走 `VolatileHandle::same_value`，
//! 序列化失败时它返回 `false`（不判等）。

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{Map, Value};

pub use serde_json::Value as JsonValue;

use super::error::{ConfigPath, PathSeg, ValidationError};
use super::node::SchemaNode;
use super::volatile::Volatile;

/// 整结构体反序列化：把 `resolve` 的产出装进配置类型（根路径报错）。
///
/// 错误只来自 serde（shape 已被 `resolve` 放行但 Rust 类型装不下：缺非 Option 字段、整数越界等），
/// 路径是根路径（serde 的 `from_value` 不报字段路径；字段级错误走 `field_from_value`）。
pub fn from_resolved<T: DeserializeOwned>(value: &Value) -> Result<T, ValidationError> {
    serde_json::from_value(value.clone()).map_err(|error| ValidationError::new(error.to_string()))
}

/// 整结构体序列化：`Config::to_raw` 的缺省走法。
///
/// 退化口径：`Serialize` 失败退回 `Value::Null`（`Config::to_raw` 没有错误通道）。
pub fn to_raw<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// 单字段反序列化（带 `$.<key>` 路径报错）。
pub fn field_from_value<T: DeserializeOwned>(
    value: &Value,
    key: &str,
) -> Result<T, ValidationError> {
    let item = value.get(key).cloned().unwrap_or(Value::Null);
    serde_json::from_value(item).map_err(|error| field_error(key, error.to_string()))
}

/// `Volatile<T>` 字段：从解析结果造稳定引用（带 `$.<key>` 路径报错）。
pub fn volatile_field<T>(value: &Value, key: &str) -> Result<Volatile<T>, ValidationError>
where
    T: Clone + Serialize + DeserializeOwned + 'static,
{
    let item = value.get(key).cloned().unwrap_or(Value::Null);
    Volatile::from_value(item).map_err(|error| error.attach_path(&field_path(key)))
}

/// 单字段序列化（`to_raw` 的 volatile 配置路径）。
///
/// 退化口径：`Serialize` 失败退回 `Value::Null`（只用于回写，不参与相等判定）。
pub fn field_raw<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// volatile 字段序列化成普通值（回写形状里 volatile 是快照内容，不是引用）。
pub fn volatile_raw<T>(value: &Volatile<T>) -> Value
where
    T: Clone + Serialize + DeserializeOwned + 'static,
{
    serde_json::to_value(&*value.get()).unwrap_or(Value::Null)
}

/// 用 `(键, 值)` 对拼一个 JSON 对象（`to_raw` 的 volatile 配置路径）。
pub fn object_of<K: Into<String>>(fields: impl IntoIterator<Item = (K, Value)>) -> Value {
    let mut map = Map::new();
    for (key, value) in fields {
        map.insert(key.into(), value);
    }
    Value::Object(map)
}

/// `#[config(default)]`（不带表达式）：用字段类型的 `Default` 转成 JSON 值。
///
/// 退化口径：`Serialize` 失败退回 `Value::Null`。
///
/// (default 值的序列化在本仓库里总能成功；保留退化只为不 panic。)
pub fn default_of<T: Default + Serialize>() -> Value {
    serde_json::to_value(T::default()).unwrap_or(Value::Null)
}

/// `#[config(lazy)]`：把字段 schema 包成延迟构造的节点（递归 schema 用，S12）。
pub fn lazy_schema(build: impl Fn() -> SchemaNode + 'static) -> SchemaNode {
    SchemaNode::lazy(std::rc::Rc::new(build))
}

fn field_path(key: &str) -> ConfigPath {
    ConfigPath::from_segments([PathSeg::Key(key.to_owned())])
}

fn field_error(key: &str, message: String) -> ValidationError {
    ValidationError::at(&field_path(key), message)
}
