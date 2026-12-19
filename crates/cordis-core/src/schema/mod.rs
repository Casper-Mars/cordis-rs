//! schema 引擎（API-7 / API-18；K10 / K11 / L1 / L3 / L12）。
//!
//! 语义来源：`docs/parity-schema.md`（S1–S12 与 S20–S22）；设计
//! `docs/tech/m2-config-loader-design-v1.0.md` §6.1 / §6.2 / §7.1.1。
//!
//! 四件能力共用同一份 schema **数据**（D-M2-01，`SchemaNode`）：
//!
//! | 能力 | 入口 | 语义 |
//! |---|---|---|
//! | 描述 | `Schema` trait + `#[derive(Config)]`（本模块 re-export） | 每个配置类型给出自己的 `SchemaNode`；手写 `impl Schema` 是一等公民 |
//! | 解析 | `resolve`（+`resolve_detailed`） | S1–S12 的判定顺序；失败给 `ValidationError` |
//! | 回写 | `simplify` | 等于默认不落盘（`None`）、volatile 取快照值、递归口径见 S10 |
//! | 比较 | `equal_except_volatile` | 两份原始配置「只差 volatile」；不执行回调、不校验、不改输入 |
//! | 引用 | `Volatile<T>` / `VolatileHandle` / `ResolvedConfig` | 固定对象路径上的稳定引用与类型擦除句柄 |
//!
//! 元数据 `pattern` 只保留不执行（`cordis-core` 的依赖边界里没有正则引擎，账本 S23）；
//! 内建类型集按 S14 取舍，不做 `date / regExp / buffer / bitset / natural / percent /
//! function / is`，也不支持 `Schema.extend`（S15：自定义类型走 `impl Schema` 编译期实现）。
//!
//! # 例子：`#[derive(Config)]`（派生宏在本模块与 crate 根都有 re-export）
//!
//! ```
//! use cordis_core::schema::Config;
//! use serde_json::json;
//!
//! #[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, Config)]
//! struct Greeting {
//!     #[config(default = json!("hello"))]
//!     text: String,
//!     #[config(default = json!(1), min = 0.0)]
//!     times: u32,
//! }
//!
//! let config = Greeting::validate(&json!({})).expect("默认值填上");
//! assert_eq!(config, Greeting { text: "hello".into(), times: 1 });
//! assert_eq!(config.to_raw(), json!({"text": "hello", "times": 1}));
//! ```
//!
//! # 例子：默认值、unknown 字段与回写形状
//!
//! ```
//! use cordis_core::schema::{resolve, simplify, ResolveOptions, SchemaNode};
//! use serde_json::json;
//!
//! let schema = SchemaNode::object([
//!     ("title", SchemaNode::string().default_value(json!("hello")).volatile()),
//!     ("count", SchemaNode::number().default_value(json!(1))),
//! ]);
//! let parsed = resolve(
//!     &schema,
//!     &json!({"count": 2, "extra": true}),
//!     &ResolveOptions::default(),
//! )
//! .expect("默认值填充 + 未知字段并回");
//! assert_eq!(parsed["title"], "hello");
//! assert_eq!(parsed["count"], 2);
//! assert_eq!(parsed["extra"], true);
//! // 等于默认的 title 不落盘；unknown 字段不进回写形状（S10 的 object 口径）。
//! assert_eq!(simplify(&schema, &parsed), Some(json!({"count": 2})));
//! ```
//!
//! # 例子：只差 volatile 的两份原始配置
//!
//! ```
//! use cordis_core::schema::{equal_except_volatile, SchemaNode};
//! use serde_json::json;
//!
//! let schema = SchemaNode::object([
//!     ("live", SchemaNode::string().volatile()),
//!     ("fixed", SchemaNode::string()),
//! ]);
//! assert!(equal_except_volatile(
//!     &json!({"live": "old", "fixed": "same"}),
//!     &json!({"live": "new", "fixed": "same"}),
//!     Some(&schema),
//! ));
//! assert!(!equal_except_volatile(
//!     &json!({"live": "old", "fixed": "same"}),
//!     &json!({"live": "new", "fixed": "changed"}),
//!     Some(&schema),
//! ));
//! ```

mod diff;
mod error;
mod node;
mod resolve;
mod resolved;
mod schema_trait;
mod simplify;
mod volatile;

#[doc(hidden)]
pub mod __private;

pub use diff::equal_except_volatile;
pub use error::{ConfigPath, Issue, PathSeg, ValidationError};
pub use node::{LazyBuilder, SchemaKind, SchemaMeta, SchemaNode, TransformCallback};
pub use resolve::{resolve, resolve_detailed, ResolveOptions, Resolved};
pub use resolved::ResolvedConfig;
pub use schema_trait::Schema;
pub use simplify::simplify;
pub use volatile::{Volatile, VolatileHandle};

/// `Config` trait 的再导出：`use cordis_core::schema::Config;` 同时拿到 trait 与派生宏。
pub use crate::config::Config;

/// 配置适配器 `ConfigOps`（D-M2-13）的再导出（与 `cordis_core::ConfigOps` 同一类型）。
pub use crate::config::ConfigOps;

/// `#[derive(Config)]`：生成 `impl Schema` 与 `impl Config`（API-18）。
///
/// 与 crate 根的 `cordis_core::Config`（trait）同名的宏 re-export；在
/// `cordis_core::schema::Config` 与 `cordis_core::Config` 两个路径都能用（两处都同时导出
/// trait 与宏，所以一条 `use` 就够）。
///
/// 形状、字段属性（`#[config(default = …)]` / `required` / `loose` / `volatile` / `min` /
/// `max` / `step` / `pattern` / `lazy` 等）与生成内容见 `cordis_core_macros` 的 crate 文档；
/// 用法见本模块顶部的例子。
///
/// # 不支持的形状在编译期报错（不是运行期 panic）
///
/// 枚举、元组结构体、union、带泛型参数的结构体，以及把 `#[config(volatile)]` 写在非
/// `Volatile<T>` 字段上，都在编译期报错：
///
/// ```compile_fail
/// use cordis_core::Config;
///
/// // 枚举不是配置结构体：derive 在编译期报错
/// #[derive(Clone, Config)]
/// enum Shape {
///     A,
/// }
/// ```
///
/// ```compile_fail
/// use cordis_core::Config;
///
/// #[derive(Clone, Config)]
/// struct Bad {
///     // #[config(volatile)] 只能落在 Volatile<T> 字段上：这个字段是 String，编译期报错
///     #[config(volatile)]
///     live: String,
/// }
/// ```
///
/// ```compile_fail
/// use cordis_core::Config;
/// use serde::{Deserialize, Serialize};
///
/// #[derive(Clone, Serialize, Deserialize, Config)]
/// struct Renamed {
///     // serde rename 会让 serde 期望的键名与 schema 的 Rust 字段名不一致：derive 在编译期拒绝
///     #[serde(rename = "n")]
///     name: String,
/// }
/// ```
pub use cordis_core_macros::Config;
