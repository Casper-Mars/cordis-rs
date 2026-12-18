//! schema 引擎（API-7 / API-18；K10 / K11 / L1 / L3 / L12）。
//!
//! 语义来源：`docs/parity-schema.md`（S1–S12 与 S20–S22）；设计
//! `docs/tech/m2-config-loader-design-v1.0.md` §6.1 / §6.2 / §7.1.1。
//!
//! 四件能力共用同一份 schema **数据**（D-M2-01，`SchemaNode`）：
//!
//! | 能力 | 入口 | 语义 |
//! |---|---|---|
//! | 解析 | `resolve`（+`resolve_detailed`） | S1–S12 的判定顺序；失败给 `ValidationError` |
//! | 回写 | `simplify` | 等于默认不落盘（`None`）、volatile 取快照值、递归口径见 S10 |
//! | 比较 | `equal_except_volatile` | 两份原始配置「只差 volatile」；不执行回调、不校验、不改输入 |
//! | 引用 | `Volatile<T>` / `VolatileHandle` / `ResolvedConfig` | 固定对象路径上的稳定引用与类型擦除句柄 |
//!
//! 元数据 `pattern` 只保留不执行（`cordis-core` 的依赖边界里没有正则引擎）；
//! 内建类型集按 S14 取舍，不做 `date / regExp / buffer / bitset / natural / percent /
//! function / is`，也不支持 `Schema.extend`（S15：自定义类型走 `impl Schema` 编译期实现）。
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
mod simplify;
mod volatile;

pub use diff::equal_except_volatile;
pub use error::{ConfigPath, Issue, PathSeg, ValidationError};
pub use node::{LazyBuilder, SchemaKind, SchemaMeta, SchemaNode, TransformCallback};
pub use resolve::{resolve, resolve_detailed, ResolveOptions, Resolved};
pub use resolved::ResolvedConfig;
pub use simplify::simplify;
pub use volatile::{Volatile, VolatileHandle};
