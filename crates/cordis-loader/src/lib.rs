//! # cordis-loader
//!
//! Cordis V4 的**装载层**（M2）：entry 树 / patch / include / YAML / 解析 / 观察，以及宿主注入的
//! 文件访问接口（API-21）。
//!
//! ## 定位与边界
//!
//! - **不直接碰文件系统**（不变式 6）：读整文件与写整文件都走注入的 [`fs::FileStore`]；默认实现是
//!   `cordis_runtime::StdFileStore`，测试用 [`fs::MemoryFileStore`]。本 crate 里不出现任何文件系统调用。
//! - **本段（m2_dev_seams 第 1 段）只落 `fs` 面**：entry 树 / patch / include / YAML / 解析 / 观察与
//!   `resolve` / `ScopeKey` / `PluginResolver` 都留给同一里程碑的后续卡。
//! - 写整文件带 `expected` 是「文件赢 + 冲突上报」的原子比较并写：不带预条件的写会静默覆盖外部编辑，
//!   冲突就观察不到（设计 §1.3.2）。

#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rustdoc::broken_intra_doc_links)]
// 本 crate 只做纯数据与注入接缝，不碰裸指针。
#![forbid(unsafe_code)]

pub mod fs;
