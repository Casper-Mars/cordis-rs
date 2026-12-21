//! # cordis-plugin-hmr
//!
//! M3 的 hmr 插件包（API-29）：把「改一处产物只让受影响的那一行重装」这条链路做通。
//!
//! ## 面（方案 §7.1 的 API-29）
//!
//! | 项 | 是什么 |
//! | --- | --- |
//! | [`NAME`] | 规范名 `hmr`（API-31 的名字表） |
//! | [`HmrPlugin::new`] | 插件入口：注入 [WatchDriver] 与 [ArtifactIndex] |
//! | [`HmrConfig`] | 配置：`root` / `debounce_ms` / `ignored`（默认 `["."]` / `100` / `["**/node_modules", "**/.git"]`） |
//! | [`WatchDriver`] / [`WatchHandle`] / [`WatchRequest`] / [`WatchEvent`] / [`WatchEventKind`] / [`WatchError`] | 文件监听的注入口 |
//! | [`ManualWatchDriver`] | 手控驱动（测试 / 宿主自测：同一线程投事件、可断言请求、可模拟就绪前失败与 ignore_initial） |
//! | [`matches_ignore_rules`] | 忽略规则的匹配语义正文（U-M3-02 的**一份实现**；[ManualWatchDriver] 与 T7 的 StdWatchDriver 都调它，别另写第二份） |
//! | [`ArtifactIndex`] / [`ArtifactOwner`] / [`ArtifactId`] | 产物归属的注入口（闭包由宿主算，D-M3-08） |
//! | [`StaticArtifactIndex`] | 静态归属表（测试 / 宿主自测） |
//! | [`ReloadRecord`] / [`ReloadStatus`] | 一次重载的记账与结果（§8.4 的表） |
//! | [`change_event`] / [`reload_event`] | 两个事件描述符（`hmr/change` 载荷 `PathBuf`；`hmr/reload` 载荷 `Vec<ReloadRecord>`） |
//!
//! ## 链路（方案 §8.3 / §8.4）
//!
//! ```text
//! WatchDriver 事件 → 忽略规则（驱动做）→ timer 的 debounce 收敛 → 批次
//!   ├─ 逐条发 hmr/change（收敛结束后、分类之前）
//!   ├─ 配置通道：路径 = 根文件 / 任一 include 文件 → Include::refresh()（不产生 ReloadRecord）
//!   ├─ 产物通道：ArtifactIndex::owners(path) → name → loader.snapshot() → entry id → tree.reload_entry(id)
//!   │     成功 → Applied；取产物失败 → Failed + hmr.artifact（旧实例不动）
//!   │     激活失败 → hmr.reload → 用换产物前记下的旧工厂 reload_entry_with 装回
//!   │               成功 → RolledBack；失败 → RestoreFailed（第二次失败只进 warnings）
//!   └─ 批次结束：发一次 hmr/reload
//! ```
//!
//! ## 边界
//!
//! - **不碰文件系统**（不变式 6）：监听走注入的 [WatchDriver]，读配置走 Loader 注入的 FileStore（在
//!   `Include::refresh()` 里）；本 crate 不出现任何文件系统 / 进程 / 网络调用（依赖边界门有 grep 断言）；
//! - **只热配置与可替换产物**（U3 / D-M3-09）：`replaceable = false` 的原生插件只 warn、不重载；
//!   「改源码即生效」在本期不成立；
//! - **不做模块图闭包**（D-M3-08）：分类输入是宿主的 [ArtifactIndex]；
//! - **不自退进程**：产物不可替换时提示需要宿主重启，进程退出由宿主决定；
//! - **配置热重读沿用 M2 的语义**（D-M3-10）：hmr 只调 `Include::refresh()`，不重写配置更新；
//! - **正常依赖**只到 `cordis-core` / `cordis-loader` / `cordis-plugin-timer` / `serde_json`（依赖边界门
//!   有正向 tree 断言）。
//!
//! ## 错误码（§6.5 的三个加性码，落在 `cordis-core` 的 `error.rs`）
//!
//! - `hmr.watch`（[`cordis_core::ErrorCode::HmrWatch`]）：watcher 起不来（就绪前的错误）；
//! - `hmr.artifact`（[`cordis_core::ErrorCode::HmrArtifact`]）：可替换产物取不到；
//! - `hmr.reload`（[`cordis_core::ErrorCode::HmrReload`]）：替换激活失败。

#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rustdoc::broken_intra_doc_links)]
// 本 crate 没有 unsafe：状态是 Rc / RefCell，不碰裸指针（不变式 1）。
#![forbid(unsafe_code)]

mod artifact;
mod config;
mod plugin;
mod record;
mod watch;

pub use artifact::{ArtifactId, ArtifactIndex, ArtifactOwner, StaticArtifactIndex};
pub use config::HmrConfig;
pub use plugin::{HmrPlugin, NAME};
pub use record::{
    change_event, reload_event, ReloadRecord, ReloadStatus, CHANGE_EVENT, RELOAD_EVENT,
};
pub use watch::{
    matches_ignore_rules, ManualWatchDriver, WatchDriver, WatchError, WatchEvent, WatchEventKind,
    WatchHandle, WatchRequest,
};
