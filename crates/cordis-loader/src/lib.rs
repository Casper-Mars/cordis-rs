//! # cordis-loader
//!
//! Cordis V4 的**装载层**（M2）：entry 树 / patch / include / YAML / 解析 / 观察，以及宿主注入的
//! 两个接缝 —— 文件访问（API-21）与模块解析（API-22）。
//!
//! ## 定位与边界
//!
//! - **不直接碰文件系统**（不变式 6）：读整文件与写整文件都走注入的 [`fs::FileStore`]；默认实现是
//!   `cordis_runtime::StdFileStore`，测试用 [`fs::MemoryFileStore`]。本 crate 里不出现任何文件系统调用。
//! - **模块解析也是注入接口**（L10 静态部分）：[`resolve::PluginResolver`]（`scope_of` / `resolve`）
//!   由宿主给，本模块提供静态注册表实现 [`resolve::StaticResolver`]（按项目 scope 缓存解析结果、
//!   失败不缓存）；`cordis:` 内置名是数据契约（[`resolve::Builtins`]，M2 预置 `cordis:group` /
//!   `cordis:include`），[`resolve::resolve_name`] 是「内置名 → 相对路径 → 宿主解析器」的优先级入口。
//!   找不到只有「这个 name 本身找不到」才是 [`resolve::ResolveError::ModuleNotFound`]（报在 entry 的
//!   `name` 位置）。
//! - **已落地两面**（m2_dev_seams）：`fs`（API-21）与 `resolve`（API-22）；entry 树 / patch /
//!   include / YAML / 观察与 `Loader` 服务留给同一里程碑的后续卡。
//! - 写整文件带 `expected` 是「文件赢 + 冲突上报」的原子比较并写：不带预条件的写会静默覆盖外部编辑，
//!   冲突就观察不到（设计 §1.3.2）。

#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rustdoc::broken_intra_doc_links)]
// 本 crate 只做纯数据与注入接缝，不碰裸指针。
#![forbid(unsafe_code)]

pub mod fs;
pub mod resolve;
