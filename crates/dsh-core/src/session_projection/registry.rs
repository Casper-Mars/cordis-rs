//! 投影注册表（P1-02 方案 §6.5 / D-P1-02-10）：按 key 注册、一致快照读、meta、卸载后读拒、零内置定义。
//!
//! 对应上游 `@deepseek-ai/dsh-session-projection` 的**服务端**（`SessionProjectionRegistry`）：
//!
//! - 注册：一次注册挂一条 `ctx.effect`（fiber 卸载 / 句柄 `dispose` 都释放）；同一键在活注册期间再注册
//!   即拒（`session.projection_duplicate`）；释放后可以再注册（状态表开新一代，从 `init` 重折叠）；
//! - 一致快照读：`as_of_seq` + 每键状态值 + 每键 meta（`seq` / `stateVersion` / `registered` / `error`），
//!   与 P1-01 的状态表一致（单线程顺序执行，`get_states` 一次定下同一个日志位置）；
//! - 卸载后读拒：已释放的键（或整张表随插件卸载）再读 → `session.projection_removed`；
//!   从未注册过的键 → `None`；`snapshot` 里已释放的键**不出现**（与 TS 的 `refs === 0` 跳过同形）；
//! - **零内置定义**（D-P1-02-10）：本模块不注册任何键，空表起步；
//! - `wire` / `summary` **只保形、不消费**（评审已定：客户端 `wire` / `summary` 不做）：注册时接受并原样
//!   记在诊断里，读面从不解释它们（读出来的永远是状态值，不是 wire 视图）。
//!
//! 与方案 §6.5 草图的两处口径（写进回执）：
//! 1. `ProjectionDefinition.state_version` 用 `Option<u64>`（与 P1-01 的 `SessionStateDefinition` /
//!    `StateMeta::state_version` 同型；草图写的 `Option<u32>` 会多一次转换，没好处）；
//! 2. `ProjectionDefinition` 的状态定义由 `new` 一起造（`state` 字段私有）：投影键与状态键**只能是同一个**，
//!    避免两个键写岔了导致「注册了 A、读的是 B」。

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::rc::Rc;

use cordis_core::{Context, CordisError, Disposer};
use serde_json::Value;

use crate::error::{DshError, ErrorCode};
use crate::session::{SessionEvent, SessionHeader, SessionLogOffset, SessionSeq};
use crate::session_data::state::StateHandle;
use crate::session_data::{
    read_state, ReadonlySessionData, SessionDataService, SessionStateDefinition, StateMeta,
};

/// 一份投影定义（方案 §6.5）：键 + 可选 `stateVersion` + 纯状态定义 + 两个「只保形不消费」的注册元数据。
///
/// `state` 由 [`ProjectionDefinition::new`] 连键一起造（投影键 = 状态键，只有一个键，写不岔）。
pub struct ProjectionDefinition<S: 'static> {
    /// 投影键（= 状态表的键）。
    pub key: String,
    /// 持久化形态版本（与 P1-01 的 `SessionStateDefinition::state_version` 同型）。
    pub state_version: Option<u64>,
    /// 客户端视图元数据（**保形，不消费**）。
    pub wire: Option<Value>,
    /// 会话 summary 的成员标记（**保形，不消费**；缺省 `true`，与 TS 的 `wire.summary` 缺省同款）。
    pub summary: bool,
    state: SessionStateDefinition<S>,
}

impl<S: 'static> ProjectionDefinition<S> {
    /// 造一份投影定义：`state_version` 缺省 `None`、`wire` 缺省 `None`、`summary` 缺省 `true`。
    pub fn new<F, G>(key: impl Into<String>, init: F, apply: G) -> Self
    where
        F: Fn(&SessionHeader, SessionLogOffset) -> S + 'static,
        G: Fn(&S, &SessionEvent) -> Result<S, DshError> + 'static,
    {
        let key = key.into();
        let state = SessionStateDefinition::new(key.clone(), init, apply);
        Self {
            key,
            state_version: None,
            wire: None,
            summary: true,
            state,
        }
    }

    /// 挂上持久化形态版本（同时写进状态定义：状态表的 `state_version_conflict` 判定照常生效）。
    #[must_use]
    pub fn with_state_version(mut self, version: u64) -> Self {
        self.state_version = Some(version);
        self.state = self.state.with_state_version(version);
        self
    }

    /// 挂上客户端视图元数据（**只保形，不消费**：诊断里能看见它，读面不解释它）。
    #[must_use]
    pub fn with_wire(mut self, wire: Value) -> Self {
        self.wire = Some(wire);
        self
    }

    /// 挂上 summary 标记（**只保形，不消费**）。
    #[must_use]
    pub fn with_summary(mut self, summary: bool) -> Self {
        self.summary = summary;
        self
    }

    /// 投影键。
    pub fn key(&self) -> &str {
        &self.key
    }
}

impl<S: 'static> fmt::Debug for ProjectionDefinition<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProjectionDefinition")
            .field("key", &self.key)
            .field("state_version", &self.state_version)
            .field("wire", &self.wire)
            .field("summary", &self.summary)
            .finish()
    }
}

/// 一条投影键的注册状态（一条键一份；释放后留在表里当「已卸载」的读拒判据）。
struct ProjectionEntry {
    key: String,
    state_version: Option<u64>,
    wire: Option<Value>,
    summary: bool,
    /// 还有活注册在推进这个键（最后一次释放后为 `false`，读面据此拒 `projection_removed`）。
    live: Cell<bool>,
    /// 释放这次注册的状态注册（`StateHandle::dispose`，幂等）。
    dispose_state: Rc<dyn Fn()>,
}

impl fmt::Debug for ProjectionEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProjectionEntry")
            .field("key", &self.key)
            .field("state_version", &self.state_version)
            .field("live", &self.live.get())
            .finish()
    }
}

/// 一条投影键在诊断里的注册元数据（`wire` / `summary` 保形，不消费）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionRegistration {
    /// 投影键。
    pub key: String,
    /// 注册时带的持久化形态版本。
    pub state_version: Option<u64>,
    /// 注册时带的客户端视图元数据（保形，不消费）。
    pub wire: Option<Value>,
    /// 注册时带的 summary 标记（保形，不消费）。
    pub summary: bool,
    /// 这一键是否还有活注册（`false` = 已卸载，读面拒 `projection_removed`）。
    pub registered: bool,
}

/// `SessionProjectionRegistry::diagnostics` 的产物（§11 诊断面）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionDiagnostics {
    /// 每键的注册元数据（注册顺序）。
    pub registrations: Vec<ProjectionRegistration>,
    /// 活注册的键数（判据：卸载 fiber 后回到 0）。
    pub active: usize,
    /// 释放过、还没再注册的键数。
    pub removed: usize,
    /// 读次数（`read` + `snapshot`）。
    pub reads: usize,
    /// 读拒次数（`projection_removed` / 状态转移抛错 / 类型不符）。
    pub refusals: usize,
    /// `sessionProjections` 服务是否已卸载（卸载后所有读都拒）。
    pub unloaded: bool,
}

/// 一次 `read` 的产物：状态值（按注册时的类型）+ 该键的 meta。
#[derive(Clone)]
pub struct ProjectionValue<S> {
    /// 状态值（不可变共享；调用方按只读对待）。
    pub value: Rc<S>,
    /// 位置与注册状态（`seq` / `state_version` / `registered` / `error`）。
    pub meta: StateMeta,
}

impl<S> fmt::Debug for ProjectionValue<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProjectionValue")
            .field("meta", &self.meta)
            .finish_non_exhaustive()
    }
}

/// 一次一致快照读（§6.5）：同一个日志位置（`as_of_seq`）上的全部选中投影键。
#[derive(Clone)]
pub struct ProjectionSnapshot {
    /// 这份快照反映到的最后一条事件 `seq`（空日志为 `None`）。
    pub as_of_seq: Option<SessionSeq>,
    /// 每键状态（类型擦除；按声明类型取用 [`ProjectionSnapshot::value`]）。
    pub values: BTreeMap<String, Rc<dyn Any>>,
    /// 每键 meta（`seq` / `state_version` / `registered` / `error`）。
    pub meta: BTreeMap<String, StateMeta>,
    /// 第一个 `meta.error` 为真的键抛出的值（此时该键的 `values` 停在它接受的前缀上）。
    pub error: Option<DshError>,
}

impl fmt::Debug for ProjectionSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProjectionSnapshot")
            .field("as_of_seq", &self.as_of_seq)
            .field("keys", &self.values.keys().collect::<Vec<_>>())
            .field("meta", &self.meta)
            .field("error", &self.error)
            .finish()
    }
}

impl ProjectionSnapshot {
    /// 按声明的状态类型读一个键（类型不符回 `None`，不会 panic）。
    pub fn value<S: 'static>(&self, key: &str) -> Option<Rc<S>> {
        let value = self.values.get(key)?.clone();
        value.downcast::<S>().ok()
    }
}

/// 一次投影注册的句柄：读这个键的当前状态、`dispose` 释放这次注册（幂等）。
///
/// 句柄持有状态注册的 `StateHandle`：即使这次注册已释放（fiber 卸载 / `dispose`），`state_of` 仍按**原
/// 定义**折叠新事件（TS 的 `ProjectionHandle.stateOf` 同形，读的是「这一代」）；要读「还在注册表里的」键
/// 用 [`SessionProjectionRegistry::read`] / [`SessionProjectionRegistry::snapshot`]。
///
/// **不实现 `Drop`（有意的）**：注册归 `ctx.effect` 拥有（fiber 卸载会释放），句柄被 drop 不代表注销。
pub struct ProjectionHandle<S: 'static> {
    key: String,
    state: Rc<StateHandle<S>>,
    entry: Rc<ProjectionEntry>,
    effect: Disposer,
}

impl<S: 'static> fmt::Debug for ProjectionHandle<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProjectionHandle")
            .field("key", &self.key)
            .field("registered", &self.entry.live.get())
            .finish()
    }
}

impl<S: 'static> ProjectionHandle<S> {
    /// 投影键。
    pub fn key(&self) -> &str {
        &self.key
    }

    /// 这次注册是否还活着（fiber 卸载 / `dispose` 之后为 `false`）。
    pub fn is_registered(&self) -> bool {
        self.entry.live.get()
    }

    /// 读这个键在 `data` 日志末尾的状态（按注册时的定义折叠；转移失败原样上抛）。
    ///
    /// # Errors
    ///
    /// 该键的 `apply` 抛出的错误（单元格停在失败之前），或 `session.state_type_mismatch`。
    pub fn state_of(&self, data: &dyn ReadonlySessionData) -> Result<Rc<S>, DshError> {
        self.state.state_of(data)
    }

    /// 释放这次注册（幂等）：状态注册释放（该代 `refs` 归零、冻结），键转成「已卸载」（再读拒
    /// `session.projection_removed`）。
    ///
    /// 先把键标成已卸载并放掉状态注册（就地生效），再驱动 effect 清理把节点从 fiber 的 effect 表上摘掉
    /// （清理链是同步的，第一次 poll 就完成；驱动不成功也不影响上面的释放）。
    ///
    /// 驱动上限是 **16 次 poll**：同步清理链一遍就走完，到上限还没完说明清理链里有依赖 waker 的悬挂
    /// 步骤 —— 这时放弃驱动（该节点留在 fiber 的 effect 表里，等 fiber 卸载时再清一次），不把注册方卡死。
    pub fn dispose(&self) {
        self.entry.live.set(false);
        (self.entry.dispose_state)();
        let wait = self.effect.dispose();
        let mut future = std::pin::pin!(wait);
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        let mut polls = 0;
        while future.as_mut().poll(&mut cx).is_pending() {
            polls += 1;
            if polls >= 16 {
                break;
            }
        }
    }
}

/// `ctx.sessionProjections` 的提供方（方案 §6.5）：投影键表 + 一致快照读 + 诊断，**零内置定义**。
///
/// 表用 `Rc` 内部可变：注册时挂的 effect 清理闭包也要动同一张表，所以字段都是共享句柄。
pub struct SessionProjectionRegistry {
    data: SessionDataService,
    entries: Rc<RefCell<Vec<Rc<ProjectionEntry>>>>,
    unloaded: Rc<Cell<bool>>,
    reads: Rc<Cell<usize>>,
    refusals: Rc<Cell<usize>>,
}

impl fmt::Debug for SessionProjectionRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let keys: Vec<String> = self
            .entries
            .borrow()
            .iter()
            .map(|entry| entry.key.clone())
            .collect();
        f.debug_struct("SessionProjectionRegistry")
            .field("keys", &keys)
            .field("unloaded", &self.unloaded.get())
            .finish()
    }
}

impl SessionProjectionRegistry {
    /// 造一张空表（零内置定义）；`data` 是状态表所在的 `ctx.sessionData`（注册状态定义要用它）。
    pub fn new(data: SessionDataService) -> Self {
        Self {
            data,
            entries: Rc::new(RefCell::new(Vec::new())),
            unloaded: Rc::new(Cell::new(false)),
            reads: Rc::new(Cell::new(0)),
            refusals: Rc::new(Cell::new(0)),
        }
    }

    /// 注册一份投影定义，挂到 `ctx` 的 effect 上（fiber 卸载与句柄 `dispose` 都释放这一次注册）。
    ///
    /// # Errors
    ///
    /// `session.projection_duplicate`（同一个键还有活注册）、`session.state_version_conflict`（状态表里
    /// 同一键有别的活代、版本不同）、`session.data_unavailable`（`sessionData` / `sessionProjections`
    /// 服务已卸载，或 effect 注册被拒）。
    pub fn register<S: 'static>(
        &self,
        ctx: &Context,
        def: ProjectionDefinition<S>,
    ) -> Result<ProjectionHandle<S>, DshError> {
        let key = def.key.clone();
        if self.unloaded.get() {
            return Err(DshError::new(
                ErrorCode::DataUnavailable,
                format!(
                    "session projection \"{key}\" cannot be registered: the \"sessionProjections\" service has unloaded"
                ),
            ));
        }
        if self
            .entries
            .borrow()
            .iter()
            .any(|entry| entry.key == key && entry.live.get())
        {
            return Err(DshError::new(
                ErrorCode::ProjectionDuplicate,
                format!("session projection \"{key}\" is already registered"),
            ));
        }
        let ProjectionDefinition {
            key: def_key,
            state_version,
            wire,
            summary,
            state,
        } = def;
        let data = self.data.clone();
        let entries = Rc::clone(&self.entries);
        let state_slot: Rc<RefCell<Option<Rc<StateHandle<S>>>>> = Rc::new(RefCell::new(None));
        let entry_slot: Rc<RefCell<Option<Rc<ProjectionEntry>>>> = Rc::new(RefCell::new(None));
        let captured: Rc<RefCell<Option<DshError>>> = Rc::new(RefCell::new(None));
        let init_slot = Rc::clone(&state_slot);
        let init_entry = Rc::clone(&entry_slot);
        let init_captured = Rc::clone(&captured);
        let effect = ctx.effect("sessionProjections.register", move |_scope| {
            let handle = match data.register_state(state) {
                Ok(handle) => Rc::new(handle),
                Err(err) => {
                    *init_captured.borrow_mut() = Some(err);
                    return Err(CordisError::new(
                        cordis_core::ErrorCode::Internal,
                        "session projection registration failed",
                    ));
                }
            };
            let dispose_state: Rc<dyn Fn()> = {
                let handle = Rc::clone(&handle);
                Rc::new(move || handle.dispose())
            };
            let entry = Rc::new(ProjectionEntry {
                key: def_key.clone(),
                state_version,
                wire,
                summary,
                live: Cell::new(true),
                dispose_state,
            });
            {
                let mut list = entries.borrow_mut();
                match list.iter().position(|existing| existing.key == entry.key) {
                    Some(position) => list[position] = Rc::clone(&entry),
                    None => list.push(Rc::clone(&entry)),
                }
            }
            *init_slot.borrow_mut() = Some(handle);
            *init_entry.borrow_mut() = Some(Rc::clone(&entry));
            let cleanup = Rc::clone(&entry);
            Ok(Disposer::from_fn(move || {
                cleanup.live.set(false);
                (cleanup.dispose_state)();
            }))
        });
        let effect = match effect {
            Ok(disposer) => disposer,
            Err(err) => {
                // 状态注册失败（版本冲突 / 服务已卸载）：原码原样交回调用方
                if let Some(captured_err) = captured.borrow_mut().take() {
                    return Err(captured_err);
                }
                return Err(DshError::new(
                    ErrorCode::DataUnavailable,
                    format!("session projection \"{key}\" cannot be registered: {err}"),
                ));
            }
        };
        // `ctx.effect` 回 Ok 时 init 闭包一定已经把两个 slot 填上（它是同步跑的，且填完才回 Ok）——
        // 走到这里还空就是内部不变量破了，直接点名，不留一条不可达的错误分支。
        let state = state_slot
            .borrow_mut()
            .take()
            .expect("the effect init stores the state handle before it returns Ok");
        let entry = entry_slot
            .borrow_mut()
            .take()
            .expect("the effect init stores the registry entry before it returns Ok");
        Ok(ProjectionHandle {
            key,
            state,
            entry,
            effect,
        })
    }

    /// 读一个已注册投影键在 `data` 日志末尾的值与 meta（类型按注册时的 `S` 取）。
    ///
    /// - 键从未注册过 → `Ok(None)`（与 P1-01 的 `read_state` 同口径）；
    /// - 键已卸载（注册释放 / 服务卸载）→ `Err(session.projection_removed)`；
    /// - 该键的转移抛过错 → `Err(`那个错`)`（状态停在前缀上；要看前缀值用 `snapshot` 或句柄的 `state_of`）。
    ///
    /// # Errors
    ///
    /// `session.projection_removed`、`session.state_type_mismatch`、该键的 `apply` 抛出的错误。
    pub fn read<S: 'static>(
        &self,
        data: &dyn ReadonlySessionData,
        key: &str,
    ) -> Result<Option<ProjectionValue<S>>, DshError> {
        self.reads.set(self.reads.get() + 1);
        let outcome = self.read_inner::<S>(data, key);
        if outcome.is_err() {
            self.refusals.set(self.refusals.get() + 1);
        }
        outcome
    }

    fn read_inner<S: 'static>(
        &self,
        data: &dyn ReadonlySessionData,
        key: &str,
    ) -> Result<Option<ProjectionValue<S>>, DshError> {
        if self.unloaded.get() {
            return Err(DshError::new(
                ErrorCode::ProjectionRemoved,
                format!(
                    "session projection \"{key}\" cannot be read: the \"sessionProjections\" service has unloaded"
                ),
            ));
        }
        let entry = self
            .entries
            .borrow()
            .iter()
            .find(|entry| entry.key == key)
            .cloned();
        let Some(entry) = entry else {
            return Ok(None);
        };
        if !entry.live.get() {
            return Err(DshError::new(
                ErrorCode::ProjectionRemoved,
                format!(
                    "session projection \"{key}\" was removed: its registration was released, cached reads refuse"
                ),
            ));
        }
        let Some(state) = read_state::<S>(data, key)? else {
            return Ok(None);
        };
        if let Some(err) = state.error {
            return Err(err);
        }
        Ok(Some(ProjectionValue {
            value: state.value,
            meta: state.meta,
        }))
    }

    /// 一次一致快照读（§6.5）：`as_of_seq` + 选中的活投影键的值 + 每键 meta。
    ///
    /// `keys = None` 读全部活键；给了选键列表就只算选中的那些（不在表里的键不出现，与 TS 同形）。
    /// 已释放（卸载）的键**不出现**在快照里；值取的是状态表的一致性切面（同一个日志位置）。
    ///
    /// **整表卸载**（`sessionProjections` 插件卸载 → 所有键转已卸载）之后：快照**不报错**，列出 0 个键
    /// （`values` / `meta` 都空、`error` 是 `None`），`as_of_seq` 仍按状态表给；要判「这个键没了」用 `read`
    /// （`session.projection_removed`）。
    pub fn snapshot(
        &self,
        data: &dyn ReadonlySessionData,
        keys: Option<&[&str]>,
    ) -> ProjectionSnapshot {
        self.reads.set(self.reads.get() + 1);
        let live_keys: Vec<String> = self
            .entries
            .borrow()
            .iter()
            .filter(|entry| entry.live.get())
            .filter(|entry| keys.is_none_or(|selected| selected.contains(&entry.key.as_str())))
            .map(|entry| entry.key.clone())
            .collect();
        let selected: Vec<&str> = live_keys.iter().map(String::as_str).collect();
        let states = data.get_states(Some(&selected));
        if states.error.is_some() {
            self.refusals.set(self.refusals.get() + 1);
        }
        ProjectionSnapshot {
            as_of_seq: states.as_of_seq,
            values: states.states,
            meta: states.meta,
            error: states.error,
        }
    }

    /// 诊断（§11）：每键注册元数据（含保形的 `wire` / `summary`）+ 计数。
    /// 判据：卸载 fiber 后 `active` 回 0。
    pub fn diagnostics(&self) -> ProjectionDiagnostics {
        let entries = self.entries.borrow();
        let registrations: Vec<ProjectionRegistration> = entries
            .iter()
            .map(|entry| ProjectionRegistration {
                key: entry.key.clone(),
                state_version: entry.state_version,
                wire: entry.wire.clone(),
                summary: entry.summary,
                registered: entry.live.get(),
            })
            .collect();
        let active = registrations
            .iter()
            .filter(|registration| registration.registered)
            .count();
        let removed = registrations.len() - active;
        ProjectionDiagnostics {
            registrations,
            active,
            removed,
            reads: self.reads.get(),
            refusals: self.refusals.get(),
            unloaded: self.unloaded.get(),
        }
    }

    /// 服务卸载（插件 lifetime effect 的清理）：表转成「已卸载」+ 所有活注册释放（该代 `refs` 归零、冻结）。
    pub(crate) fn unload(&self) {
        self.unloaded.set(true);
        let entries: Vec<Rc<ProjectionEntry>> = self.entries.borrow().clone();
        for entry in entries {
            if entry.live.replace(false) {
                (entry.dispose_state)();
            }
        }
    }
}
