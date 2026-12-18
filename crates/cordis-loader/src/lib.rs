//! # cordis-loader
//!
//! Cordis V4 的**装载层**（M2）。到 m2_dev_yaml 这一卡为止装的是数据层四面：
//!
//! - [`value`]：共享配置值 [`value::ConfigValue`]（`Rc` 共享节点、整数与浮点分开存、到
//!   `serde_json::Value` 的边界转换显式）；
//! - [`yaml`]：YAML 1.2 core 解析（`.json` 走同一条解析）、1 基行 / 列且列按 UTF-16 的源码位置、
//!   `!!js` 只识别不求值（`config.expression_unsupported`）；
//! - [`emit`]：两条写回路径共用的 serializer 骨架——[`emit::stringify_entries`] 不输出 alias，
//!   [`emit::dump_include`] 保留共享节点输出 `&anchor` / `*alias`，差别只有 [`emit::AliasPolicy`] 一个开关；
//! - [`locate`]：选项路径到源位置的三支（文件 / patch 覆盖 / patch 内嵌）+ 「运行时改过还没落盘」无位置。
//!
//! ## 定位与边界
//!
//! - **不碰文件系统**（不变式 6）：解析与写回只吃字符串与文件名，读写由注入的 `FileStore` 负责（后续卡）。
//! - **整数与浮点分开存**：`1` 与 `1.0` 不互变（设计 §6.7 / D-M2-19、账本 S21）。
//! - **不做表达式**（D9）：`!!js` 是认识的 tag，但这里直接拒绝并给位置，不求值、也不产出表达式节点；
//!   写回路径也没有产出表达式的路径。
//! - **本卡不做**：entry 树 / patch / include / Loader（后续卡，`Entry::get_location` 由它拿 [`locate::Locator`]
//!   接上）、`FileStore` / `PluginResolver` 接缝（并行卡）。

#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rustdoc::broken_intra_doc_links)]
// 本 crate 只做纯数据与解析，不碰裸指针。
#![forbid(unsafe_code)]

pub mod emit;
pub mod locate;
pub mod value;
pub mod yaml;
