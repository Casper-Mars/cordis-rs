//! 状态表（方案 §5.7 / §6.4 / §7.7；对应 TS `@deepseek-ai/dsh-session-data` 的 `state.ts`）。
//!
//! - 注册表按 key 计代：同一 key 的多个注册共享同一份定义（引用计数），最后一次释放后该代冻结
//!   （单元格仍可读、不再推进，`registered = false`），再注册同一 key 开新一代（从 `init` 重折叠）；
//! - 每个数据视图每键一个单元格：`state` + 水位 `observed_seq` + 可选的失败记录；
//! - 转移失败停在原位：该键冻结在最后一次接受的 `seq`、记下错误（`meta.error = true`），其它键不受影响；
//! - `SessionStateDefinition::apply` 是纯转移（`&S -> Result<S, DshError>`），失败时保留失败前的状态。
//!
//! **与 TS 的差异**（写进回执）：TS 的光标是 `SessionSeq | -1`；Rust 侧用 `Option<SessionSeq>`
//! （`None` = 还没有事件被接受，§5.1 的同一处有意差异）。

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::marker::PhantomData;
use std::rc::Rc;

use crate::error::{DshError, ErrorCode};
use crate::session::{SessionEvent, SessionHeader, SessionLogOffset, SessionSeq};
use crate::session_data::data::ReadonlySessionData;

/// 一个状态定义（§6.4）：键、初值、单事件转移；可选 `stateVersion`（版本冲突的判据）。
///
/// `init(header, inheritedEventCount)` 产生空日志的状态；`apply(state, event)` 是纯转移，
/// 返回 `Ok(state)`（事件不改变状态时可原样返回）或 `Err(err)`（该键停在这条事件之前）。
pub struct SessionStateDefinition<S: 'static> {
    key: String,
    state_version: Option<u64>,
    init: StateInit<S>,
    apply: StateApply<S>,
}

/// 状态定义的 `init` 闭包形状（`header + 继承切点 → 初值`）。
type StateInit<S> = Rc<dyn Fn(&SessionHeader, SessionLogOffset) -> S>;

/// 状态定义的 `apply` 闭包形状（`state + event → 下一个 state`）。
type StateApply<S> = Rc<dyn Fn(&S, &SessionEvent) -> Result<S, DshError>>;

impl<S: 'static> SessionStateDefinition<S> {
    /// 造一个状态定义（`stateVersion` 缺省 = 不参与持久化版本判定）。
    pub fn new<F, G>(key: impl Into<String>, init: F, apply: G) -> Self
    where
        F: Fn(&SessionHeader, SessionLogOffset) -> S + 'static,
        G: Fn(&S, &SessionEvent) -> Result<S, DshError> + 'static,
    {
        Self {
            key: key.into(),
            state_version: None,
            init: Rc::new(init),
            apply: Rc::new(apply),
        }
    }

    /// 挂上持久化形态版本（同一 key 在 `stateVersion` 不同的两个活注册之间冲突，码
    /// `session.state_version_conflict`；本单元不写持久化，只保留冲突判定）。
    #[must_use]
    pub fn with_state_version(mut self, version: u64) -> Self {
        self.state_version = Some(version);
        self
    }

    /// 状态键。
    pub fn key(&self) -> &str {
        &self.key
    }

    /// 持久化形态版本。
    pub fn state_version(&self) -> Option<u64> {
        self.state_version
    }

    fn into_erased(self) -> ErasedStateDefinition {
        let type_name = std::any::type_name::<S>();
        let init = self.init;
        let apply = self.apply;
        let key = self.key.clone();
        ErasedStateDefinition {
            key: self.key,
            state_version: self.state_version,
            type_name,
            init: Rc::new(move |header, inherited| Rc::new(init(header, inherited)) as Rc<dyn Any>),
            apply: Rc::new(move |state, event| {
                let typed = state
                    .downcast_ref::<S>()
                    .ok_or_else(|| type_mismatch(&key, type_name, type_name))?;
                let next = apply(typed, event)?;
                Ok(Rc::new(next) as Rc<dyn Any>)
            }),
        }
    }
}

impl<S: 'static> fmt::Debug for SessionStateDefinition<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionStateDefinition")
            .field("key", &self.key)
            .field("state_version", &self.state_version)
            .field("state_type", &std::any::type_name::<S>())
            .finish()
    }
}

/// 擦除类型后的状态定义（注册表内部驱动用）。
pub(crate) struct ErasedStateDefinition {
    key: String,
    state_version: Option<u64>,
    type_name: &'static str,
    init: ErasedInit,
    apply: ErasedApply,
}

/// 擦除后的 `init` 闭包（状态装箱成 `Rc<dyn Any>`）。
type ErasedInit = Rc<dyn Fn(&SessionHeader, SessionLogOffset) -> Rc<dyn Any>>;

/// 擦除后的 `apply` 闭包。
type ErasedApply = Rc<dyn Fn(&Rc<dyn Any>, &SessionEvent) -> Result<Rc<dyn Any>, DshError>>;

/// 一次推进里某个键的转移失败（`seq` 是它停住的最后一次接受的 seq）。
#[derive(Debug, Clone)]
pub struct StateFailure {
    /// 状态键。
    pub key: String,
    /// 该键最后一次接受的 `seq`（`None` = 一条都没接受）。
    pub seq: Option<SessionSeq>,
    /// `apply` 抛出的错误。
    pub error: DshError,
}

/// 位置与注册状态（§6.4 `SessionStateMeta`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StateMeta {
    /// 最后一次折进该状态的 `seq`（活键 = 日志末尾；已释放的键 = 冻结点）。
    pub seq: Option<SessionSeq>,
    /// 定义的 `stateVersion`（没带就是 `None`）。
    pub state_version: Option<u64>,
    /// 是否还有活注册在推进这个键（最后一次释放后为 `false`）。
    pub registered: bool,
    /// 该键的转移是否在 `seq` 之后那条事件上抛错（此后不再折叠任何事件）。
    pub error: bool,
}

/// 类型擦除的一条状态及其 meta（数据视图 `get_state` 的返回）。
#[derive(Clone)]
pub struct RawStateEntry {
    /// 状态值（按定义的 `S` 装箱）。
    pub value: Rc<dyn Any>,
    /// 该状态值的 Rust 类型名（类型不符时进错误消息）。
    pub type_name: &'static str,
    /// 位置与注册状态。
    pub meta: StateMeta,
    /// 转移抛出的值（恰在 `meta.error` 为真时存在）。
    pub error: Option<DshError>,
}

impl fmt::Debug for RawStateEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawStateEntry")
            .field("type_name", &self.type_name)
            .field("meta", &self.meta)
            .field("error", &self.error)
            .finish()
    }
}

/// 一条类型化状态及其 meta（`SessionDataService::get_state` 与 `read_state` 的返回）。
#[derive(Clone)]
pub struct StateEntry<S> {
    /// 状态值（不可变共享；调用方按只读对待）。
    pub value: Rc<S>,
    /// 位置与注册状态。
    pub meta: StateMeta,
    /// 转移抛出的值（恰在 `meta.error` 为真时存在）。
    pub error: Option<DshError>,
}

impl<S: fmt::Debug> fmt::Debug for StateEntry<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StateEntry")
            .field("value", &self.value)
            .field("meta", &self.meta)
            .field("error", &self.error)
            .finish()
    }
}

/// 一次一致读：`as_of_seq` + 每键值与 meta（§6.4 `get_states`）。
#[derive(Clone)]
pub struct StateSnapshot {
    /// 活状态反映到的最后一条事件 `seq`（空日志为 `None`）。
    pub as_of_seq: Option<SessionSeq>,
    /// 每键状态（类型擦除）。
    pub states: BTreeMap<String, Rc<dyn Any>>,
    /// 每键 meta。
    pub meta: BTreeMap<String, StateMeta>,
    /// 第一个 `meta.error` 为真的键抛出的值。
    pub error: Option<DshError>,
}

impl fmt::Debug for StateSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StateSnapshot")
            .field("as_of_seq", &self.as_of_seq)
            .field("keys", &self.states.keys().collect::<Vec<_>>())
            .field("meta", &self.meta)
            .field("error", &self.error)
            .finish()
    }
}

impl StateSnapshot {
    /// 按声明的状态类型读一个键（类型不符回 `None`，不会 panic）。
    pub fn value<S: 'static>(&self, key: &str) -> Option<Rc<S>> {
        let value = self.states.get(key)?.clone();
        value.downcast::<S>().ok()
    }
}

/// 每个数据视图每键的单元格（`observed_seq` + 状态 + 可选失败）。
struct StateCell {
    state: Rc<dyn Any>,
    observed_seq: Option<SessionSeq>,
    failure: Option<DshError>,
}

impl fmt::Debug for StateCell {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StateCell")
            .field("observed_seq", &self.observed_seq)
            .field("failure", &self.failure)
            .finish()
    }
}

/// 一代共享定义 + 它每个数据视图的单元格（引用计数决定是否还在推进）。
pub(crate) struct StateGeneration {
    def: Rc<ErasedStateDefinition>,
    cells: RefCell<HashMap<u64, StateCell>>,
    refs: Cell<usize>,
}

impl fmt::Debug for StateGeneration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StateGeneration")
            .field("key", &self.def.key)
            .field("refs", &self.refs.get())
            .field("cells", &self.cells.borrow().len())
            .finish()
    }
}

fn type_mismatch(key: &str, registered: &'static str, requested: &'static str) -> DshError {
    DshError::new(
        ErrorCode::StateTypeMismatch,
        format!(
            "session state key \"{key}\" is registered with state type \"{registered}\" but was read as \"{requested}\""
        ),
    )
}

fn version_text(version: Option<u64>) -> String {
    version.map_or_else(|| "none".to_string(), |value| value.to_string())
}

/// 日志偏移前的那条事件的光标（`offset = 0` 回 `None`，等价 TS 的 `-1`）。
pub(crate) fn cursor_before(offset: SessionLogOffset) -> Option<SessionSeq> {
    offset.get().checked_sub(1).map(SessionSeq::new)
}

fn missing_seq_error(key: &str, seq: u64) -> DshError {
    DshError::new(
        ErrorCode::LogCorrupt,
        format!("session state \"{key}\" cannot advance across missing seq {seq}"),
    )
}

/// 从 `init` 折叠 `view` 日志的 `[0, end_exclusive)` 前缀，产出水位在最后一条接受事件上的单元格。
fn build_cell(
    def: &ErasedStateDefinition,
    view: &dyn ReadonlySessionData,
    end_exclusive: u64,
) -> StateCell {
    let mut state = (def.init)(view.header(), view.inherited_event_count());
    let mut observed: Option<SessionSeq> = None;
    for raw in 0..end_exclusive {
        let seq = SessionSeq::new(raw);
        let Some(event) = view.event_at(seq) else {
            return StateCell {
                state,
                observed_seq: observed,
                failure: Some(missing_seq_error(&def.key, raw)),
            };
        };
        match (def.apply)(&state, &event) {
            Ok(next) => {
                state = next;
                observed = Some(seq);
            }
            Err(err) => {
                return StateCell {
                    state,
                    observed_seq: observed,
                    failure: Some(err),
                };
            }
        }
    }
    StateCell {
        state,
        observed_seq: observed,
        failure: None,
    }
}

/// 把已有单元格推进到 `through`（含）；失败键停在失败前，不再折叠。
fn advance_cell(
    def: &ErasedStateDefinition,
    cell: &mut StateCell,
    view: &dyn ReadonlySessionData,
    through: Option<SessionSeq>,
) {
    if cell.failure.is_some() {
        return;
    }
    let Some(through) = through else {
        return;
    };
    loop {
        let next_raw = match cell.observed_seq {
            Some(seq) => seq.get() + 1,
            None => 0,
        };
        if next_raw > through.get() {
            return;
        }
        let seq = SessionSeq::new(next_raw);
        let Some(event) = view.event_at(seq) else {
            cell.failure = Some(missing_seq_error(&def.key, next_raw));
            return;
        };
        match (def.apply)(&cell.state, &event) {
            Ok(next) => {
                cell.state = next;
                cell.observed_seq = Some(seq);
            }
            Err(err) => {
                cell.failure = Some(err);
                return;
            }
        }
    }
}

fn meta_of(def: &ErasedStateDefinition, cell: &StateCell, registered: bool) -> StateMeta {
    StateMeta {
        seq: cell.observed_seq,
        state_version: def.state_version,
        registered,
        error: cell.failure.is_some(),
    }
}

/// 注册表：key → 一代定义（+ 每个数据视图的单元格）。
#[derive(Debug, Default)]
pub(crate) struct StateTable {
    entries: RefCell<Vec<Rc<StateGeneration>>>,
}

impl StateTable {
    pub(crate) fn new() -> Rc<Self> {
        Rc::new(Self::default())
    }

    /// 注册一份定义（按 key 计代；`stateVersion` 冲突即拒）。
    pub(crate) fn retain(
        &self,
        def: ErasedStateDefinition,
    ) -> Result<Rc<StateGeneration>, DshError> {
        let mut entries = self.entries.borrow_mut();
        if let Some(existing) = entries.iter().find(|entry| entry.def.key == def.key) {
            if existing.refs.get() > 0 {
                // 版本冲突 = 活代的 `stateVersion` 与新注册的不相等（含 `Some(v)` vs `None`）。
                if existing.def.state_version != def.state_version {
                    return Err(DshError::new(
                        ErrorCode::StateVersionConflict,
                        format!(
                            "session state key \"{}\" is already registered at stateVersion {}; refusing to share it with stateVersion {}",
                            def.key,
                            version_text(existing.def.state_version),
                            version_text(def.state_version),
                        ),
                    ));
                }
                existing.refs.set(existing.refs.get() + 1);
                return Ok(existing.clone());
            }
            let entry = Rc::new(StateGeneration {
                def: Rc::new(def),
                cells: RefCell::new(HashMap::new()),
                refs: Cell::new(1),
            });
            let position = entries
                .iter()
                .position(|candidate| candidate.def.key == entry.def.key)
                .unwrap_or(entries.len());
            entries[position] = entry.clone();
            return Ok(entry);
        }
        let entry = Rc::new(StateGeneration {
            def: Rc::new(def),
            cells: RefCell::new(HashMap::new()),
            refs: Cell::new(1),
        });
        entries.push(entry.clone());
        Ok(entry)
    }

    /// 释放一次注册（幂等由句柄保证；这里只减计数）。
    pub(crate) fn release(entry: &StateGeneration) {
        entry.refs.set(entry.refs.get().saturating_sub(1));
    }

    /// 所有活代冻结（服务卸载时调用：`refs = 0`，单元格仍可读但不推进）。
    pub(crate) fn freeze_all(&self) {
        for entry in self.entries.borrow().iter() {
            entry.refs.set(0);
        }
    }

    /// 造一个状态定义对应的擦除定义（`SessionDataService::register_state` 用）。
    pub(crate) fn erase<S: 'static>(def: SessionStateDefinition<S>) -> ErasedStateDefinition {
        def.into_erased()
    }

    /// 读一个键在 `view` 日志末尾的状态（活键先推进；已释放的键只读不推进）。
    pub(crate) fn get_state(
        &self,
        view: &dyn ReadonlySessionData,
        key: &str,
    ) -> Option<RawStateEntry> {
        let entry = {
            let entries = self.entries.borrow();
            entries.iter().find(|entry| entry.def.key == key).cloned()?
        };
        self.read_entry(&entry, view)
    }

    /// 读选中键的一致快照（`keys = None` 读全部已注册键）。
    pub(crate) fn get_states(
        &self,
        view: &dyn ReadonlySessionData,
        keys: Option<&[&str]>,
    ) -> StateSnapshot {
        let entries: Vec<Rc<StateGeneration>> = self.entries.borrow().clone();
        let mut states: BTreeMap<String, Rc<dyn Any>> = BTreeMap::new();
        let mut meta: BTreeMap<String, StateMeta> = BTreeMap::new();
        let mut error: Option<DshError> = None;
        for entry in entries {
            if let Some(keys) = keys {
                if !keys.contains(&entry.def.key.as_str()) {
                    continue;
                }
            }
            let Some(raw) = self.read_entry(&entry, view) else {
                continue;
            };
            if raw.meta.error && error.is_none() {
                error = raw.error.clone();
            }
            states.insert(entry.def.key.clone(), raw.value);
            meta.insert(entry.def.key.clone(), raw.meta);
        }
        StateSnapshot {
            as_of_seq: cursor_before(view.seq()),
            states,
            meta,
            error,
        }
    }

    fn read_entry(
        &self,
        entry: &Rc<StateGeneration>,
        view: &dyn ReadonlySessionData,
    ) -> Option<RawStateEntry> {
        let registered = entry.refs.get() > 0;
        if registered {
            self.cell_for(entry, view);
        }
        let view_id = view.view_id();
        let cells = entry.cells.borrow();
        let cell = cells.get(&view_id)?;
        Some(RawStateEntry {
            value: cell.state.clone(),
            type_name: entry.def.type_name,
            meta: meta_of(&entry.def, cell, registered),
            error: cell.failure.clone(),
        })
    }

    fn cell_for(&self, entry: &Rc<StateGeneration>, view: &dyn ReadonlySessionData) {
        let view_id = view.view_id();
        let existing = entry.cells.borrow_mut().remove(&view_id);
        let cell = match existing {
            Some(mut cell) => {
                advance_cell(&entry.def, &mut cell, view, cursor_before(view.seq()));
                cell
            }
            None => build_cell(&entry.def, view, view.seq().get()),
        };
        entry.cells.borrow_mut().insert(view_id, cell);
    }

    /// 把每个活代推进到刚提交的事件（按注册顺序）；失败键报告一次并停在原位。
    pub(crate) fn advance(
        &self,
        view: &dyn ReadonlySessionData,
        event: &Rc<SessionEvent>,
    ) -> Vec<StateFailure> {
        let mut failures = Vec::new();
        let entries: Vec<Rc<StateGeneration>> = self
            .entries
            .borrow()
            .iter()
            .filter(|entry| entry.refs.get() > 0)
            .cloned()
            .collect();
        let view_id = view.view_id();
        for entry in entries {
            let existing = entry.cells.borrow_mut().remove(&view_id);
            if existing.as_ref().is_some_and(|cell| cell.failure.is_some()) {
                if let Some(cell) = existing {
                    entry.cells.borrow_mut().insert(view_id, cell);
                }
                continue;
            }
            let mut cell = match existing {
                Some(mut cell) => {
                    advance_cell(
                        &entry.def,
                        &mut cell,
                        view,
                        cursor_before(SessionLogOffset::new(event.seq.get())),
                    );
                    cell
                }
                None => build_cell(&entry.def, view, event.seq.get()),
            };
            if let Some(err) = &cell.failure {
                failures.push(StateFailure {
                    key: entry.def.key.clone(),
                    seq: cell.observed_seq,
                    error: err.clone(),
                });
                entry.cells.borrow_mut().insert(view_id, cell);
                continue;
            }
            let ahead = cell.observed_seq.is_none_or(|seq| seq < event.seq);
            if ahead {
                match (entry.def.apply)(&cell.state, event) {
                    Ok(next) => {
                        cell.state = next;
                        cell.observed_seq = Some(event.seq);
                    }
                    Err(err) => {
                        cell.failure = Some(err.clone());
                        failures.push(StateFailure {
                            key: entry.def.key.clone(),
                            seq: cell.observed_seq,
                            error: err,
                        });
                    }
                }
            }
            entry.cells.borrow_mut().insert(view_id, cell);
        }
        failures
    }
}

/// 一次注册的句柄：读该代的当前状态（释放后仍能按需折叠），`dispose` 幂等释放一次。
///
/// **不实现 `Drop`（有意的）**：释放由显式 `dispose()` 触发 —— 句柄是所属 effect 的清理闭包的一部分
/// （`register_state` 拿句柄、同一步把这个 `dispose` 挂进 `ctx.effect` 的清理），句柄被 drop 不代表
/// 这一次注册结束（例如 `SessionsPlugin` 持有的三个句柄由它那条 effect 在卸载时统一释放）。需要
/// 「注册失败不留句柄」的调用方把注册放进 effect 的 init 闭包（见 `SessionsPlugin::apply`）。
pub struct StateHandle<S: 'static> {
    entry: Rc<StateGeneration>,
    disposed: Cell<bool>,
    marker: PhantomData<fn() -> S>,
}

impl<S: 'static> fmt::Debug for StateHandle<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StateHandle")
            .field("key", &self.entry.def.key)
            .field("disposed", &self.disposed.get())
            .finish()
    }
}

impl<S: 'static> StateHandle<S> {
    pub(crate) fn new(entry: Rc<StateGeneration>) -> Self {
        Self {
            entry,
            disposed: Cell::new(false),
            marker: PhantomData,
        }
    }

    /// 状态键。
    pub fn key(&self) -> &str {
        &self.entry.def.key
    }

    /// 释放这一次注册（幂等；只释放一次）。
    pub fn dispose(&self) {
        if !self.disposed.replace(true) {
            StateTable::release(&self.entry);
        }
    }

    /// 读这个句柄所属那一代在 `data` 日志末尾的状态（释放后仍按需折叠，用原代的定义）。
    ///
    /// # Errors
    ///
    /// `session.state_type_mismatch`（`S` 与注册时的状态类型不符）、
    /// 以及该键的 `apply` 抛出的错误（单元格停在失败之前）。
    pub fn state_of(&self, data: &dyn ReadonlySessionData) -> Result<Rc<S>, DshError> {
        let def = &self.entry.def;
        let view_id = data.view_id();
        let existing = self.entry.cells.borrow_mut().remove(&view_id);
        let cell = match existing {
            Some(mut cell) => {
                advance_cell(def, &mut cell, data, cursor_before(data.seq()));
                cell
            }
            None => build_cell(def, data, data.seq().get()),
        };
        let state = cell.state.clone();
        let result = match &cell.failure {
            Some(err) => Err(err.clone()),
            None => state
                .downcast::<S>()
                .map_err(|_| type_mismatch(&def.key, def.type_name, std::any::type_name::<S>())),
        };
        self.entry.cells.borrow_mut().insert(view_id, cell);
        result
    }
}
