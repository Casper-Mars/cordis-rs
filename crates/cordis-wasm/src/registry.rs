//! 实例账本（M4 方案 §6.2）：`InstanceSnapshot` 字段、状态机与 `wasm` 注册表服务的数据面。
//!
//! 账本是进程内活、不落盘、不记时间戳（不变式 6 的 Clock 条款：观察面不引时间源）。宿主经
//! [`crate::WasmHost::registry`] 拿 [`WasmRegistry`]（`Rc` 共享句柄，克隆即同一份账本）；
//! `wasm` 服务（[`crate::WasmHostPlugin`]）提供的就是它。
//!
//! **字段**：`id` / `name` / `version` / `artifact` / `phase` / `error` / `limits` / `fuel_used` /
//! `memory_bytes` / `calls` / `traps` —— 与 §6.2 的表逐条对齐（没有 `started_at`：不记时间戳）。
//!
//! **状态机**（§6.2 的转移表，唯一一份在 [`InstancePhase::can_transition`]）：
//!
//! | 从 | 到 | 触发 |
//! | --- | --- | --- |
//! | — | `Loading` | spawn（[`WasmRegistry::spawn`]） |
//! | `Loading` → `Configuring` → `Starting` → `Active` | | `init` / `configure` / `start` 推进 |
//! | `Loading` / `Configuring` / `Starting` | `Failed` | 任意阶段出错（含实例化 trap） |
//! | `Active` | `Stopping` → `Stopped` | 卸载（`wasm:stop` 的 disposer 驱动） |
//! | `Active` | `Failed` | 运行期 trap / 超限 |
//! | 任意 | `Disposed` | `Store` 被丢弃（账本条目保留，便于验收「卸载后还在不在」） |
//!
//! **每个转移写一条日志**（§6.2 的表头 / API-38）：由适配器（`adapter::log_transition`）在调用
//! [`WasmRegistry::transition`] 的同一处打，经内核 `Logger` 门面（label = `<WasmConfig.label>:<插件名>`），
//! 不是直接写 stdout。账本自己只改状态、不打日志（`spawn` 那条不算转移，它的日志是「装载成功」那条）。

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use cordis_core::CordisError;

use crate::limits::WasmLimits;

/// 实例身份：`InstanceId(u64)`，自增；同名插件重装是新 id（账本保留上一代，状态 `Disposed`）。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InstanceId(u64);

impl InstanceId {
    /// 用原始数值造一个 id（一般由 [`WasmRegistry::spawn`] 分配，测试里也可直接指定）。
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// 原始数值。
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Debug for InstanceId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "InstanceId({})", self.0)
    }
}

/// 实例阶段（§6.2 的状态机）：八个状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InstancePhase {
    /// 已 spawn，还没跑 `init`。
    Loading,
    /// `init` 之后、`configure` 期间。
    Configuring,
    /// `configure` 之后、`start` 期间。
    Starting,
    /// 激活完成（四阶段走到 `start` 成功）。
    Active,
    /// 卸载中（fiber 进入 Unloading，由 `wasm:stop` 的 disposer 驱动）。
    Stopping,
    /// 已停（`Stopped` 之后桥接入口一律 `wasm.stopped`）。
    Stopped,
    /// 失败（`error` 是那个错）。
    Failed,
    /// `Store` 被丢弃（账本条目保留到宿主查询）。
    Disposed,
}

impl InstancePhase {
    /// 阶段名（日志 / 断言用）。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Loading => "Loading",
            Self::Configuring => "Configuring",
            Self::Starting => "Starting",
            Self::Active => "Active",
            Self::Stopping => "Stopping",
            Self::Stopped => "Stopped",
            Self::Failed => "Failed",
            Self::Disposed => "Disposed",
        }
    }

    /// 状态机的转移判定（§6.2 的表，唯一一份）：
    ///
    /// - `Loading` → `Configuring`；`Configuring` → `Starting`；`Starting` → `Active`；
    /// - `Loading` / `Configuring` / `Starting` / `Active` → `Failed`；
    /// - `Active` → `Stopping`；`Stopping` → `Stopped`；
    /// - 任意 → `Disposed`。
    ///
    /// 其它组合（如 `Active` → `Configuring`、`Loading` → `Active`、`Stopped` → `Active`）都不合法。
    pub fn can_transition(self, to: Self) -> bool {
        use InstancePhase::{
            Active, Configuring, Disposed, Failed, Loading, Starting, Stopped, Stopping,
        };
        matches!(
            (self, to),
            (_, Disposed)
                | (Loading, Configuring)
                | (Configuring, Starting)
                | (Starting, Active)
                | (Loading | Configuring | Starting | Active, Failed)
                | (Active, Stopping)
                | (Stopping, Stopped)
        )
    }
}

/// 实例账本的一条快照（§6.2）：字段逐条对齐方案的表（**没有时间戳**）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceSnapshot {
    /// 实例身份（自增；同名插件重装是新 id）。
    pub id: InstanceId,
    /// 清单名。
    pub name: String,
    /// 清单版本（热换后看它变没变）。
    pub version: String,
    /// 产物指纹（[`crate::artifact_fingerprint`]：字节长 + 首尾 8 字节；不引 `sha2` 的落法，§6.2）。
    pub artifact: String,
    /// 当前阶段（§6.2 的八态）。
    pub phase: InstancePhase,
    /// 失败原因（`code` + `message`）；成功激活后清空。
    pub error: Option<CordisError>,
    /// 生效的限额（宿主配置给）。
    pub limits: WasmLimits,
    /// 上一次**真进过 guest** 的调用的燃料消耗（诊断用；不承诺跨版本可比）。
    ///
    /// 口径（评审 minor 1）：没进 guest 的尝试（缺导出 / `Store` 已置毒 / `reset_budgets` 失败）不算一次
    /// 调用、也不覆写这个读数；卸载期那次进不去的 `stop` 因此不会把它冲成 0。
    pub fuel_used: u64,
    /// 当前线性内存字节数。
    ///
    /// 口径（评审 minor 2）：来自 limiter 每次被放行的 `memory_growing` 的 `desired`。组件模型下最多
    /// `MEMORIES = 2` 块线性内存，而 limiter 的回调不带「哪一块」的标识，所以这个字段是**最近一次增长的
    /// 那一块**的字节数，不是各块之和（实测组件只有 1 块内存，所以与「当前线性内存字节数」一致）。
    pub memory_bytes: u64,
    /// 累计进出 guest 次数（**真进过 guest 的调用**才 +1，口径同 `fuel_used`）。
    pub calls: u64,
    /// 累计陷阱次数（每次 guest 陷阱 / limiter 拒绝 +1，含实例化期与激活期）。
    pub traps: u64,
}

/// 账本里的一条：对外是 [`InstanceSnapshot`]，内部多带一个「还占不占着 `Store`」的标记。
///
/// **为什么占位不能从相位推（评审 major 2）**：落 `Failed` 之后 `Store` 不一定已经丢掉 —— 运行期故障
/// 走 §8.5 的 `restart` 卸载才丢，而**延后**的故障（restart 还没被驱动，见 `adapter` 的
/// `transitions_quiescent`）那会儿 `Store` 还在槽里、服务 / 事件 hook / 定时器都还挂着。按相位判
/// 会把这种实例算成「不占位」，= `max_instances` 按 `live_count` 卡上限时会放超。所以占位只看一件事：
/// **`Store` 还在不在**（`spawn` 置 `true`、适配器丢 `Store` 时 `release_store` 置 `false`、转 `Disposed` 也置
/// `false`）。
#[derive(Debug)]
struct Entry {
    snapshot: InstanceSnapshot,
    /// 这个实例还占着一份 `Store`（= 还占资源）。
    store_live: bool,
}

#[derive(Debug, Default)]
struct Ledger {
    next_id: u64,
    entries: Vec<Entry>,
}

/// 实例账本（§6.2 / §10.3）：`Rc` 共享的注册表数据面，`wasm` 服务的观察面。
///
/// 克隆 [`WasmRegistry`] 拿到的是**同一份账本**（`Rc` 共享），不是拷贝。
#[derive(Debug, Clone, Default)]
pub struct WasmRegistry {
    inner: Rc<RefCell<Ledger>>,
}

impl WasmRegistry {
    /// 空账本。
    pub fn new() -> Self {
        Self::default()
    }

    /// spawn 一条记录：分配自增 id，初始阶段 `Loading`（§6.2 的第一行），`error = None`，统计归零。
    pub fn spawn(
        &self,
        name: impl Into<String>,
        version: impl Into<String>,
        artifact: impl Into<String>,
        limits: WasmLimits,
    ) -> InstanceId {
        let mut ledger = self.inner.borrow_mut();
        ledger.next_id += 1;
        let id = InstanceId::new(ledger.next_id);
        ledger.entries.push(Entry {
            snapshot: InstanceSnapshot {
                id,
                name: name.into(),
                version: version.into(),
                artifact: artifact.into(),
                phase: InstancePhase::Loading,
                error: None,
                limits,
                fuel_used: 0,
                memory_bytes: 0,
                calls: 0,
                traps: 0,
            },
            // 刚 spawn 的实例占着一份 Store（激活期就在建它）。
            store_live: true,
        });
        id
    }

    /// 按 §6.2 的状态机推进一条记录；不合法（或 id 不存在）回 `false` 且不改账本。
    ///
    /// 推进到 `Active` 时清空 `error`（§6.2：「成功激活后清空」）；推进到 `Disposed` 时把
    /// 「占位」放掉（注册表这层能确定的事：这条已经退役）。
    pub fn transition(&self, id: InstanceId, to: InstancePhase) -> bool {
        let mut ledger = self.inner.borrow_mut();
        let Some(entry) = ledger
            .entries
            .iter_mut()
            .find(|entry| entry.snapshot.id == id)
        else {
            return false;
        };
        if !entry.snapshot.phase.can_transition(to) {
            return false;
        }
        entry.snapshot.phase = to;
        if to == InstancePhase::Active {
            entry.snapshot.error = None;
        }
        if to == InstancePhase::Disposed {
            entry.store_live = false;
        }
        true
    }

    /// 记一次失败：走状态机推进到 `Failed` 并写入 `error`（不合法或 id 不存在回 `false`）。
    ///
    /// **不动「占位」**：落 `Failed` 不代表 `Store` 已经丢掉（延后失败的实例那会儿还在槽里），
    /// 占位由 `release_store`（适配器丢 `Store` 那一刻调，`pub(crate)`）按「`Store` 真的丢了」放掉（评审 major 2）。
    pub fn fail(&self, id: InstanceId, error: CordisError) -> bool {
        let mut ledger = self.inner.borrow_mut();
        let Some(entry) = ledger
            .entries
            .iter_mut()
            .find(|entry| entry.snapshot.id == id)
        else {
            return false;
        };
        if !entry.snapshot.phase.can_transition(InstancePhase::Failed) {
            return false;
        }
        entry.snapshot.phase = InstancePhase::Failed;
        entry.snapshot.error = Some(error);
        true
    }

    /// 放掉「占位」（§6.2 / §10.3）：**这条实例的 `Store` 生命期结束**时调 —— `wasm:instance` 的 disposer 跑过
    /// （→ `InstanceSlot::drop_store`，那里无条件调它）。**此时可能还没有建过 `Store`**（激活期在
    /// `check_unbound_imports` / `build_store` / `linker.instantiate` / `slot.install` 就失败的那几条路），
    /// 所以不能按「槽里取到过 `Store`」来判要不要放。幂等。
    pub(crate) fn release_store(&self, id: InstanceId) -> bool {
        let mut ledger = self.inner.borrow_mut();
        let Some(entry) = ledger
            .entries
            .iter_mut()
            .find(|entry| entry.snapshot.id == id)
        else {
            return false;
        };
        entry.store_live = false;
        true
    }

    /// 记一次进 / 出 guest 调用：`calls += 1`，并更新上一次调用的 `fuel_used` 与 `memory_bytes`。
    pub fn record_call(&self, id: InstanceId, fuel_used: u64, memory_bytes: u64) -> bool {
        let mut ledger = self.inner.borrow_mut();
        let Some(entry) = ledger
            .entries
            .iter_mut()
            .find(|entry| entry.snapshot.id == id)
        else {
            return false;
        };
        entry.snapshot.calls += 1;
        entry.snapshot.fuel_used = fuel_used;
        entry.snapshot.memory_bytes = memory_bytes;
        true
    }

    /// 记一次陷阱：`traps += 1`。
    pub fn record_trap(&self, id: InstanceId) -> bool {
        let mut ledger = self.inner.borrow_mut();
        let Some(entry) = ledger
            .entries
            .iter_mut()
            .find(|entry| entry.snapshot.id == id)
        else {
            return false;
        };
        entry.snapshot.traps += 1;
        true
    }

    /// 全部快照（按 id 升序；含 `Disposed` 的旧代）。
    pub fn snapshot(&self) -> Vec<InstanceSnapshot> {
        self.inner
            .borrow()
            .entries
            .iter()
            .map(|entry| entry.snapshot.clone())
            .collect()
    }

    /// 按清单名找**最新一代**（id 最大的那条，含 `Disposed` 的旧代）。
    ///
    /// 同名重装后新 id 是后插入的，所以这里回的是最新一代；要看上一代用 [`WasmRegistry::snapshot`]。
    pub fn find(&self, name: &str) -> Option<InstanceSnapshot> {
        self.inner
            .borrow()
            .entries
            .iter()
            .rev()
            .find(|entry| entry.snapshot.name == name)
            .map(|entry| entry.snapshot.clone())
    }

    /// 账本条目数（含 `Disposed` 的旧代：条目保留到宿主查询）。
    pub fn count(&self) -> usize {
        self.inner.borrow().entries.len()
    }

    /// **还占着资源的条目数**：`Store` 还在（`store_live`）的条数。
    ///
    /// 判据是「`Store` 还在不在」，**不是相位**（评审 major 2 的收口）：落 `Failed` 之后 `Store` 不一定
    /// 已经丢掉 —— 运行期故障要走 §8.5 的 `restart` 卸载才丢，而**延后**的故障（restart 还没被驱动，
    /// 见 `adapter` 的 `transitions_quiescent`）那会儿 `Store` 还在槽里、服务 / 事件 hook / 定时器都还挂着。
    /// 那时 `Failed` 仍然**占位**；`Store` 真的丢了（适配器 `release_store`）或这条转 `Disposed` 才放掉。
    ///
    /// `max_instances` 的上限判定（§7.6）与「还占着资源吗」都用它，别拿 `count()`（`count()` 含历史条目）。
    pub fn live_count(&self) -> usize {
        self.inner
            .borrow()
            .entries
            .iter()
            .filter(|entry| entry.store_live)
            .count()
    }

    /// 某个插件仍持有 Store 的实例数，不计失败或释放后的历史记录。
    pub fn live_count_for(&self, name: &str) -> usize {
        self.inner
            .borrow()
            .entries
            .iter()
            .filter(|entry| entry.store_live && entry.snapshot.name == name)
            .count()
    }

    /// 按 id 取一条快照。
    pub fn get(&self, id: InstanceId) -> Option<InstanceSnapshot> {
        self.inner
            .borrow()
            .entries
            .iter()
            .find(|entry| entry.snapshot.id == id)
            .map(|entry| entry.snapshot.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cordis_core::ErrorCode;

    fn limits() -> WasmLimits {
        WasmLimits::default()
    }

    /// spawn 落 `Loading`（§6.2 第一行）；`snapshot` 字段齐全且统计归零。
    #[test]
    fn spawn_starts_in_loading_with_all_fields_present() {
        let registry = WasmRegistry::new();
        let id = registry.spawn("hello", "0.1.0", "artifact-1", limits());
        let snapshot = registry.get(id).expect("刚 spawn 的记录要在");
        assert_eq!(snapshot.id, id);
        assert_eq!(snapshot.name, "hello");
        assert_eq!(snapshot.version, "0.1.0");
        assert_eq!(snapshot.artifact, "artifact-1");
        assert_eq!(snapshot.phase, InstancePhase::Loading);
        assert_eq!(snapshot.error, None);
        assert_eq!(snapshot.limits, limits());
        assert_eq!(snapshot.fuel_used, 0);
        assert_eq!(snapshot.memory_bytes, 0);
        assert_eq!(snapshot.calls, 0);
        assert_eq!(snapshot.traps, 0);
        assert_eq!(registry.count(), 1);
        assert_eq!(registry.snapshot().len(), 1);
    }

    /// 正常激活路径：`Loading → Configuring → Starting → Active`（§6.2）；`error` 在成功激活后清空。
    #[test]
    fn activation_path_walks_the_four_phases_and_clears_error() {
        let registry = WasmRegistry::new();
        let id = registry.spawn("hello", "0.1.0", "artifact-1", limits());

        // 先失败一次，再「重试」到 Active（同一 id 上 Failed 不能回 Configuring，所以单独造一条验证清错）。
        let retry = registry.spawn("hello", "0.1.1", "artifact-2", limits());
        assert!(registry.fail(retry, CordisError::new(ErrorCode::WasmTrap, "boom")));
        assert!(registry.get(retry).unwrap().error.is_some());
        assert!(!registry.transition(retry, InstancePhase::Configuring));

        let fresh = registry.spawn("hello", "0.1.2", "artifact-3", limits());
        assert!(registry.transition(fresh, InstancePhase::Configuring));
        assert!(registry.transition(fresh, InstancePhase::Starting));
        assert!(registry.transition(fresh, InstancePhase::Active));
        let snapshot = registry.get(fresh).unwrap();
        assert_eq!(snapshot.phase, InstancePhase::Active);
        assert_eq!(snapshot.error, None);

        // 原 id 也能走完整路径。
        assert!(registry.transition(id, InstancePhase::Configuring));
        assert!(registry.transition(id, InstancePhase::Starting));
        assert!(registry.transition(id, InstancePhase::Active));
        assert_eq!(registry.get(id).unwrap().phase, InstancePhase::Active);
    }

    /// 失败路径：`Loading` / `Configuring` / `Starting` / `Active` 都能到 `Failed`，`error` 记着那个错。
    #[test]
    fn failure_is_reachable_from_every_running_phase() {
        let error = CordisError::new(ErrorCode::WasmTrap, "start trapped");
        for path in [
            &[][..],
            &[InstancePhase::Configuring][..],
            &[InstancePhase::Configuring, InstancePhase::Starting][..],
            &[
                InstancePhase::Configuring,
                InstancePhase::Starting,
                InstancePhase::Active,
            ][..],
        ] {
            let registry = WasmRegistry::new();
            let id = registry.spawn("p", "0.1.0", "a", limits());
            for phase in path {
                assert!(registry.transition(id, *phase));
            }
            assert!(registry.fail(id, error.clone()));
            let snapshot = registry.get(id).unwrap();
            assert_eq!(snapshot.phase, InstancePhase::Failed);
            assert_eq!(snapshot.error, Some(error.clone()));
        }
    }

    /// 卸载路径：`Active → Stopping → Stopped`；`Stopping` 不能直接回 `Active`，`Stopped` 之后不能再激活。
    #[test]
    fn unloading_path_is_active_to_stopping_to_stopped() {
        let registry = WasmRegistry::new();
        let id = registry.spawn("p", "0.1.0", "a", limits());
        assert!(registry.transition(id, InstancePhase::Configuring));
        assert!(registry.transition(id, InstancePhase::Starting));
        assert!(registry.transition(id, InstancePhase::Active));
        assert!(registry.transition(id, InstancePhase::Stopping));
        assert!(
            !registry.transition(id, InstancePhase::Active),
            "Stopping 不能回 Active"
        );
        assert!(registry.transition(id, InstancePhase::Stopped));
        assert!(
            !registry.transition(id, InstancePhase::Active),
            "Stopped 之后不能再激活"
        );
        assert!(!registry.transition(id, InstancePhase::Configuring));
        assert_eq!(registry.get(id).unwrap().phase, InstancePhase::Stopped);
    }

    /// 非法转移一概拒绝且不改账本（`Active → Configuring` / `Loading → Active` / `Failed → Active`）。
    #[test]
    fn illegal_transitions_are_rejected_without_touching_the_ledger() {
        let registry = WasmRegistry::new();
        let loading = registry.spawn("p", "0.1.0", "a", limits());
        assert!(!registry.transition(loading, InstancePhase::Active));
        assert!(!registry.transition(loading, InstancePhase::Stopping));
        assert_eq!(registry.get(loading).unwrap().phase, InstancePhase::Loading);

        let active = registry.spawn("q", "0.1.0", "a", limits());
        assert!(registry.transition(active, InstancePhase::Configuring));
        assert!(registry.transition(active, InstancePhase::Starting));
        assert!(registry.transition(active, InstancePhase::Active));
        assert!(!registry.transition(active, InstancePhase::Configuring));
        assert!(!registry.transition(active, InstancePhase::Loading));

        let failed = registry.spawn("r", "0.1.0", "a", limits());
        assert!(registry.fail(failed, CordisError::new(ErrorCode::WasmTrap, "x")));
        assert!(!registry.transition(failed, InstancePhase::Active));
        assert!(!registry.transition(failed, InstancePhase::Configuring));
        assert_eq!(registry.get(failed).unwrap().phase, InstancePhase::Failed);

        // id 不存在：一律 false。
        assert!(!registry.transition(InstanceId::new(999), InstancePhase::Configuring));
        assert!(!registry.fail(
            InstanceId::new(999),
            CordisError::new(ErrorCode::WasmTrap, "x")
        ));
        assert!(!registry.record_call(InstanceId::new(999), 1, 1));
        assert!(!registry.record_trap(InstanceId::new(999)));
    }

    /// 任意阶段都能到 `Disposed`（含 `Loading` / `Failed` / `Stopped`）；旧代留在账本里。
    #[test]
    fn any_phase_can_be_disposed_and_history_is_retained() {
        let registry = WasmRegistry::new();
        let loading = registry.spawn("p", "0.1.0", "a", limits());
        assert!(registry.transition(loading, InstancePhase::Disposed));
        assert_eq!(
            registry.get(loading).unwrap().phase,
            InstancePhase::Disposed
        );

        let failed = registry.spawn("p", "0.1.1", "b", limits());
        assert!(registry.fail(failed, CordisError::new(ErrorCode::WasmTrap, "x")));
        assert!(registry.transition(failed, InstancePhase::Disposed));

        let stopped = registry.spawn("p", "0.1.2", "c", limits());
        assert!(registry.transition(stopped, InstancePhase::Configuring));
        assert!(registry.transition(stopped, InstancePhase::Starting));
        assert!(registry.transition(stopped, InstancePhase::Active));
        assert!(registry.transition(stopped, InstancePhase::Stopping));
        assert!(registry.transition(stopped, InstancePhase::Stopped));
        assert!(registry.transition(stopped, InstancePhase::Disposed));

        // 同名插件重装：新 id，旧代状态 Disposed 仍在账本里；find 回最新一代；count 计全部。
        let latest = registry.spawn("p", "0.2.0", "d", limits());
        assert!(latest > stopped);
        assert_eq!(registry.count(), 4, "账本保留旧代");
        assert_eq!(registry.live_count(), 1, "只有最新一代还活着");
        let found = registry.find("p").expect("find 回最新一代");
        assert_eq!(found.id, latest);
        assert_eq!(found.version, "0.2.0");
        assert_eq!(found.phase, InstancePhase::Loading);
        assert_eq!(registry.snapshot().len(), 4);
        assert_eq!(registry.find("nope"), None);
    }

    /// 评审 major 2：占位按「Store 还在不在」算，**不按相位** —— 落 `Failed` 但 Store 还没丢的条目仍然占位
    /// （延后失败的实例就是这种），要到 `release_store`（适配器丢 Store）或转 `Disposed` 才放掉。
    #[test]
    fn a_failed_entry_keeps_occupying_until_its_store_is_released() {
        let registry = WasmRegistry::new();
        let id = registry.spawn("p", "0.1.0", "a", limits());
        assert_eq!(registry.live_count(), 1, "刚 spawn 的实例占着 Store");
        assert!(registry.fail(id, CordisError::new(ErrorCode::WasmTrap, "boom")));
        assert_eq!(
            registry.live_count(),
            1,
            "落 Failed 但 Store 还在（延后失败）：仍然占位"
        );
        assert!(registry.release_store(id), "丢 Store 时放掉占位");
        assert_eq!(registry.live_count(), 0, "Store 丢了才不占位");
        assert!(registry.release_store(id), "放占位是幂等的");
        assert!(
            !registry.release_store(InstanceId::new(999)),
            "不存在的 id 回 false"
        );

        // 转 Disposed 也放掉（注册表这层能确定的事）。
        let other = registry.spawn("q", "0.1.0", "b", limits());
        assert_eq!(registry.live_count(), 1);
        assert!(registry.transition(other, InstancePhase::Disposed));
        assert_eq!(registry.live_count(), 0, "Disposed 不占位");
    }

    /// `record_call` / `record_trap` 更新统计（`calls` / `traps` / `fuel_used` / `memory_bytes`）。
    #[test]
    fn call_and_trap_stats_are_recorded() {
        let registry = WasmRegistry::new();
        let id = registry.spawn("p", "0.1.0", "a", limits());
        assert!(registry.record_call(id, 1200, 4096));
        assert!(registry.record_call(id, 800, 8192));
        assert!(registry.record_trap(id));
        let snapshot = registry.get(id).unwrap();
        assert_eq!(snapshot.calls, 2);
        assert_eq!(snapshot.traps, 1);
        assert_eq!(snapshot.fuel_used, 800, "fuel_used 是**上一次**调用的消耗");
        assert_eq!(snapshot.memory_bytes, 8192);
    }
}
