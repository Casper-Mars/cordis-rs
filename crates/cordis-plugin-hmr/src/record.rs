//! 重载记账与两个 HMR 事件（API-29；方案 §6.4 / §7.2 / §8.4）。
//!
//! - [ReloadRecord]：一次重载的记账，也是 `hmr/reload` 事件的载荷元素；
//! - [ReloadStatus]：Applied / Failed / RolledBack / RestoreFailed 四种结果（§8.4 的表）；
//! - [change_event] / [reload_event]：两个事件描述符（名字 `hmr/change` / `hmr/reload`，载荷是纯数据）。
//!
//! ## 失败记录的两条规矩
//!
//! - [ReloadRecord::error] 在 Failed / RestoreFailed 时是**第一次**失败的原因（`hmr.artifact` 或
//!   `hmr.reload`）；装回旧插件也失败时，第二次失败只进 [ReloadRecord::warnings]（AC-10）；
//! - [ReloadRecord::artifact] 是「重载后成功应用的那个产物身份」：失败的替换**不更新**它，
//!   所以失败时它保持上一次成功应用的值（H1-B4）；没有更早的成功身份时记这次尝试的那一个。

use std::path::PathBuf;

use cordis_core::{CordisError, Event};

use crate::artifact::ArtifactId;

/// `hmr/change` 的事件名（载荷 `PathBuf`）。
pub const CHANGE_EVENT: &str = "hmr/change";
/// `hmr/reload` 的事件名（载荷 `Vec<ReloadRecord>`）。
pub const RELOAD_EVENT: &str = "hmr/reload";

/// 一次重载的结果（方案 §8.4 的表）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReloadStatus {
    /// 新产物装上并激活成功。
    Applied,
    /// 取产物失败（旧实例未动；`hmr.artifact`）。
    Failed,
    /// 激活失败、装回旧插件成功（error = 原始失败原因；warnings 空）。
    RolledBack,
    /// 激活失败、装回旧插件也失败（error = 第一次的原因；warnings 一条二次失败）。
    RestoreFailed,
}

impl ReloadStatus {
    /// 稳定的小写名字（日志 / 诊断用）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::Failed => "failed",
            Self::RolledBack => "rolled_back",
            Self::RestoreFailed => "restore_failed",
        }
    }
}

impl std::fmt::Display for ReloadStatus {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// 一次重载的记账（`hmr/reload` 的载荷元素；方案 §6.4）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReloadRecord {
    /// 被重载 entry 的完整 id（`Entry::id()`）。
    pub entry_id: String,
    /// 插件名（entry 的 `name`；归属声明的那个名字）。
    pub name: String,
    /// 重载后（成功时）应用的产物身份；失败时保持上一次成功应用的值（H1-B4）；**没有更早的成功身份时**
    /// （这个 name 从没成功应用过）记这次尝试的那一个（`artifact` 这条失败记录的「想换成什么」）。
    pub artifact: ArtifactId,
    /// 这次重载的结果。
    pub outcome: ReloadStatus,
    /// 失败原因（Failed / RolledBack / RestoreFailed 时是第一次失败的那一条；成功是 `None`）。
    pub error: Option<CordisError>,
    /// 只告警的内容（二次失败等；成功 / Failed 时为空）。
    pub warnings: Vec<String>,
}

/// `hmr/change` 的事件描述符（emit；载荷 [PathBuf]；发在收敛结束后、分类之前）。
///
/// 载荷是已经过忽略规则与收敛窗口的路径（一次批次的每个收敛路径各发一次）。
pub fn change_event() -> Event<PathBuf> {
    Event::new(CHANGE_EVENT)
}

/// `hmr/reload` 的事件描述符（emit；载荷 `Vec<ReloadRecord>`；一个批次只发一次，批次结束时发）。
///
/// 载荷是这一批里产生的**全部**重载记录（配置通道与 `replaceable = false` 不产生记录；
/// 只有配置变更 / 未归属变更的批次载荷是空表）。
pub fn reload_event() -> Event<Vec<ReloadRecord>> {
    Event::new(RELOAD_EVENT)
}
