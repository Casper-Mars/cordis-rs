//! `Schema` trait（API-18）：配置的 schema 描述。
//!
//! 设计 `docs/tech/m2-config-loader-design-v1.0.md` §1.3.1 / §7.1.1：`#[derive(Config)]` 生成它，
//! 但**手写实现是一等公民**（derive 只是糖）：自定义类型写一个 `impl Schema` 就能作为派生配置的
//! 字段，或单独交给 `resolve` / `simplify` / `equal_except_volatile` 用。

use super::node::SchemaNode;

/// 配置类型的 schema 描述（API-18）。
///
/// 一个实现只回答一件事：**这个类型的 `SchemaNode` 长什么样**。解析、简化、比较、推导
/// 都共用这份数据（D-M2-01：schema 是数据，不是 trait object）。
///
/// `#[derive(Config)]` 会为结构体生成 `impl Schema`；没有 derive 的类型（枚举、带额外约束的
/// 类型、外部类型）手写这个 trait 即可。
///
/// 注意：`Config::schema()` 与 `Schema::schema()` 同名。同时把两个 trait 导入作用域时，
/// `T::schema()` 会有歧义，写 `<T as Schema>::schema()`（或只用 `Config::schema()`）。
/// derive 生成的代码内部都写全限定路径，不受这条影响。
///
/// # 例子：手写 `impl Schema` 并作为派生配置的字段
///
/// ```
/// use cordis_core::schema::{resolve, ResolveOptions, Schema, SchemaNode};
/// use cordis_core::Config;
/// use serde_json::json;
///
/// #[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
/// #[serde(transparent)]
/// struct Port(u16);
///
/// impl Schema for Port {
///     fn schema() -> SchemaNode {
///         SchemaNode::number().min(0.0).max(65535.0)
///     }
/// }
///
/// #[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, Config)]
/// struct Listen {
///     port: Port,
/// }
///
/// let config = Listen::validate(&json!({"port": 8080})).expect("校验通过");
/// assert_eq!(config.port, Port(8080));
/// assert_eq!(config.to_raw(), json!({"port": 8080}));
/// // 手写的 schema 约束照样生效
/// let error = Listen::validate(&json!({"port": 70000})).expect_err("越界");
/// assert_eq!(error.issues[0].path.to_string(), "$.port");
/// ```
pub trait Schema {
    /// 返回该类型的 schema 节点。
    fn schema() -> SchemaNode;
}
