//! Loader 的观察面（API-16；L11；设计 §6.4 / §10.3；S-LD-06）。
//!
//! 这一面**只读**（D-M2-25）：[`EntryPhase`] / [`EntrySnapshot`] 与 [`crate::loader::Loader`] 的
//! `snapshot` / `entry` / `locate` / `tasks` / `await_ready` 都不提供「让某 entry 变成某状态」的
//! API；写入口仍是 [`crate::tree::EntryTree`] 与 Include。
//!
//! ## 五态（§6.4）
//!
//! | 态 | 判定 |
//! | --- | --- |
//! | `Disabled` | 自身或父链 `disabled`（`group` 自身恒不 disabled；父链 disabled 让子项不启动） |
//! | `Failed` | import 失败（`Entry::last_error`）或 fiber 处于 `Failed`（配置校验失败 / 激活失败） |
//! | `Mounting` | fiber 转移在飞（`Loading` / `Unloading`），或 entry 尚未建出 fiber |
//! | `Pending` | fiber 在 `Pending`（缺依赖） |
//! | `Active` | fiber 在 `Active` |
//!
//! 判定顺序即上面自上而下的顺序（`Disabled` 先于 `Failed`：停用的 entry 的失败是历史，不再算作
//! 当前态；错误值本身仍留在快照的 `error` 里，不抹掉旧值直到成功）。
//!
//! ## `EntrySnapshot`（§6.4）
//!
//! `{ id, name, group, phase, error: Option<String>, source: Option<SourceLocation>, fiber: Option<FiberState> }`：
//! `error` 是**最后一次失败的原因**（entry 的导入 / 启动失败，或 fiber 的激活失败），**不抹掉旧值直到
//! 成功**（entry 侧成功建出 fiber 才清；fiber 侧只有 `Fiber::update` 成功才清）；`source` 是源位置
//! （树装了 [`crate::tree::EntryTree::set_entry_source`] 的 `Locate` 时才有；没有就是 `None`）。

use std::fmt;

use cordis_core::FiberState;

use crate::entry::Entry;
use crate::yaml::SourceLocation;

/// entry 的完整 id（`Entry::id()`：父树路径 + `EntryTree::SEP` + 局部 id；根树的 entry 就是局部 id）。
///
/// `Loader::locate` 的返回值与 `TaskHandle::entry` 用它；`Loader::entry(id)` 按 [`crate::tree::EntryTree::resolve`]
/// 的 id 形态解析（可带嵌套子树前缀）。
pub type EntryId = String;

/// entry 的观察态（§6.4 的五态）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EntryPhase {
    /// 自身或父链 `disabled`（group 自身恒不 disabled，但父链 disabled 让子项不启动）。
    Disabled,
    /// import / init 在飞（fiber 未建，或 fiber 处在 `Loading` / `Unloading`）。
    Mounting,
    /// fiber 在 `Pending`（缺依赖，含等服务可用性谓词）。
    Pending,
    /// fiber 在 `Active`。
    Active,
    /// import 失败、options 校验失败、配置校验失败、激活失败之一。
    Failed,
}

impl EntryPhase {
    /// 稳定的小写名字（日志 / 诊断用）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Mounting => "mounting",
            Self::Pending => "pending",
            Self::Active => "active",
            Self::Failed => "failed",
        }
    }
}

impl fmt::Display for EntryPhase {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// entry 的只读快照（§6.4 / API-16 / S-LD-06）：`Loader::snapshot()` 与 `Loader::entry(id)` 的产物。
///
/// 字段与设计 §6.4 的表一一对应（`id` / `name` / `group` / `phase` / `error` / `source` / `fiber`）；
/// 只读访问器，不提供任何「改成某状态」的入口（D-M2-25）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntrySnapshot {
    id: String,
    name: String,
    group: bool,
    phase: EntryPhase,
    error: Option<String>,
    source: Option<SourceLocation>,
    fiber: Option<FiberState>,
}

impl EntrySnapshot {
    /// 从 entry 拍一份快照（`Loader::snapshot` / `Loader::entry` / `Entry::snapshot` 共用这一份实现）。
    pub fn of(entry: &Entry) -> Self {
        Self {
            id: entry.id(),
            name: entry
                .options()
                .name()
                .map(str::to_owned)
                .unwrap_or_default(),
            group: entry.options().group(),
            phase: entry_phase(entry),
            error: entry_snapshot_error(entry),
            source: entry_source(entry),
            fiber: entry.fiber().map(|fiber| fiber.state()),
        }
    }

    /// 完整 entry id（父树路径 + SEP + 局部 id）。
    pub fn id(&self) -> &str {
        &self.id
    }

    /// 选项里的插件名（`name`；缺失 / 非字符串时为空串）。
    pub fn name(&self) -> &str {
        &self.name
    }

    /// 是否 group 条目（`group: true`）。
    pub fn group(&self) -> bool {
        self.group
    }

    /// 观察态（五态之一）。
    pub fn phase(&self) -> EntryPhase {
        self.phase
    }

    /// 最后一次失败的原因（不抹掉旧值直到成功）；没失败过是 `None`。
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// 源位置（树装了 `Locate` 时）；没有来源是 `None`。
    pub fn source(&self) -> Option<&SourceLocation> {
        self.source.as_ref()
    }

    /// entry 的 fiber 状态（还没建 fiber 时是 `None`；停用 / 移除后是 `Some(Disposed)`）。
    pub fn fiber(&self) -> Option<FiberState> {
        self.fiber
    }
}

impl Entry {
    /// 当前观察态（§6.4 的五态；判定顺序见 [`crate::observer`] 的模块文档）。
    pub fn phase(&self) -> EntryPhase {
        entry_phase(self)
    }

    /// 一份只读快照（`Loader::snapshot()` / `Loader::entry(id)` 的单个形态）。
    pub fn snapshot(&self) -> EntrySnapshot {
        EntrySnapshot::of(self)
    }

    /// 源位置：树装了 `EntryTree::set_entry_source` 的 `Locate` 时，按本 entry 的局部 id 查。
    pub fn source(&self) -> Option<SourceLocation> {
        entry_source(self)
    }
}

/// 五态判定（§6.4 的判定顺序：Disabled → Failed → Mounting / Pending / Active）。
fn entry_phase(entry: &Entry) -> EntryPhase {
    if entry.disabled() {
        return EntryPhase::Disabled;
    }
    // entry 侧的失败（import / 启动失败）：`Entry::init` 成功建出 fiber 才清。
    if entry.last_error().is_some() {
        return EntryPhase::Failed;
    }
    match entry.fiber() {
        // 还没有 fiber（构造后、init 之前）：init 在飞。
        None => EntryPhase::Mounting,
        Some(fiber) => match fiber.state() {
            FiberState::Active => EntryPhase::Active,
            FiberState::Failed => EntryPhase::Failed,
            FiberState::Pending => EntryPhase::Pending,
            FiberState::Loading | FiberState::Unloading => EntryPhase::Mounting,
            // 存活 entry 的 fiber 被 dispose 只发生在停用 / 移除路径上（前两条判定已覆盖停用；
            // 移除后 entry 不在快照里）。真走到这里按失败态报，不粉饰成 Active。
            FiberState::Disposed => EntryPhase::Failed,
        },
    }
}

/// 快照的 `error`：entry 的导入 / 启动失败优先，其次 fiber 的最后一次失败（不抹旧值直到成功）。
fn entry_snapshot_error(entry: &Entry) -> Option<String> {
    if let Some(error) = entry.last_error() {
        return Some(error.to_string());
    }
    entry
        .fiber()
        .and_then(|fiber| fiber.error())
        .map(|error| error.to_string())
}

/// 快照的 `source`：按局部 id 问所属树的 `Locate`（没装 / 没 id 就是 `None`）。
fn entry_source(entry: &Entry) -> Option<SourceLocation> {
    let tree = entry.tree()?;
    let id = entry.options().id()?.to_owned();
    tree.entry_source(&id)
}
