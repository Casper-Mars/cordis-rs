//! 数据视图与服务面（方案 §5.8 / §6.4 / §6.7；对应 TS `@deepseek-ai/dsh-session-data`）。
//!
//! - [`ReadonlySessionData`]：只读视图（header / 切点 / 日志读 / 状态读 / `fork`）；
//! - [`SessionData`]：可写视图（+ `append` / `flush` / `close` / `readonly_view` / 状态推进）；
//! - [`SessionDataService`]（`ctx.sessionData` 的内存 provider，别名 [`MemorySessionDataService`]）：
//!   `create` 可跑，`open` 在没有后端时一律拒（码 `session.data_unavailable`，消息点名 P1-02）；
//! - 状态表入口：`register_state` / `get_state` / `get_states`（§6.4）；
//! - 持久化接缝的加性入口（P1-02 / T1）：[`SessionDataService::with_persistence`] +
//!   [`SessionDataCreateOptions`] / [`SessionDataOpenOptions`]（都带取消，`cancel` 已触发时
//!   **不碰存储**）。装了后端之后 `create` / `open` 走 `sessionPersistence` 后端；没装后端时行为与
//!   P1-01 完全一致。
//!
//! 本单元**没有自己的持久化后端实现**：`MemorySessionDataService` 只提供内存数据，`flush` 是空操作、
//! `fork` 一律拒（分叉种子在持久化数据层）；装后端之后，句柄绑定（append / flush / close 走句柄、
//! 未落盘后缀、closers、等写句柄的取消）与 `fork`（经 `create` 带 `parentSource`）由
//! `session_data_persisted` 接在 `open` / `create` 后面。

use std::cell::Cell;
use std::fmt;
use std::rc::Rc;

use cordis_core::LocalBoxFuture;

use crate::cancel::CancelToken;
use crate::error::{DshError, ErrorCode};
use crate::session::{
    build_session_header, snapshot_session_header, SessionEvent, SessionHeader, SessionHeaderMeta,
    SessionId, SessionLogOffset, SessionSeq,
};
use crate::session_data::array::ArraySessionData;
use crate::session_data::state::{
    RawStateEntry, SessionStateDefinition, StateEntry, StateFailure, StateHandle, StateSnapshot,
    StateTable,
};
use crate::session_persistence::{
    check_cancel, ParentSource, SessionAccess, SessionPersistence, SessionPersistenceCreateOptions,
};

/// 服务键：`sessionData`（§6.1）。`SessionDataService` 是它的提供方（内存 provider）。
pub const SESSION_DATA: cordis_core::ServiceKey<SessionDataService> =
    cordis_core::ServiceKey::new("sessionData");

/// 打开既有存储数据的访问模式（§6.4 `OpenMode`；本单元的内存 provider 对两种模式都拒）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum OpenMode {
    /// 只读打开。
    Read,
    /// 可写打开。
    Write,
}

impl OpenMode {
    /// 操作名（进错误消息）。
    pub const fn as_str(self) -> &'static str {
        match self {
            OpenMode::Read => "read",
            OpenMode::Write => "write",
        }
    }
}

impl From<OpenMode> for SessionAccess {
    fn from(mode: OpenMode) -> Self {
        match mode {
            OpenMode::Read => SessionAccess::Read,
            OpenMode::Write => SessionAccess::Write,
        }
    }
}

/// `sessionData.create` 的选项（P1-02 §6.4 的加性改造）：取消令牌 + 后端 create 的转手字段。
///
/// 三个字段一开始就带上，不留第二个入口（§6.4 的 fork 条款要求经 `sessionData.create` 带
/// `parentSource`；`session_data` 只由 T1 改一次，所以这里把后端
/// [`SessionPersistenceCreateOptions`] 的字段原样转手，后面的卡不用再加参数）。
#[derive(Debug, Clone, Default)]
pub struct SessionDataCreateOptions {
    /// 取消令牌：已触发 → `create` 在任何存储访问之前拒（`session.cancelled`，reason 在 context）。
    pub cancel: Option<CancelToken>,
    /// 继承前缀长度（`header.is_seeded == true` 时必填；需要持久化后端）。
    pub inherited_event_count: Option<SessionLogOffset>,
    /// fork 的父来源（§7.6；需要持久化后端）。
    pub parent_source: Option<ParentSource>,
}

/// `sessionData.open` 的选项（P1-02 §6.4 的加性改造）：访问模式 + 取消令牌。
#[derive(Debug, Clone)]
pub struct SessionDataOpenOptions {
    /// 打开模式（只读 / 可写）。
    pub mode: OpenMode,
    /// 取消令牌：已触发 → `open` 在任何存储访问之前拒（`session.cancelled`，reason 在 context）；
    /// 未触发但打开期间被触发 → 后端在边界上检查；等写句柄期间被取消 → 迟到的写句柄会被关掉
    /// （`session_data_persisted` 的 `open(Write)`）。
    pub cancel: Option<CancelToken>,
}

impl SessionDataOpenOptions {
    /// 只给访问模式（不带取消令牌）。
    pub fn new(mode: OpenMode) -> Self {
        Self { mode, cancel: None }
    }
}

/// 只读会话数据视图（§5.8）：一个会话的 header、继承切点与事件日志的只读访问。
///
/// 方法都是 `&self`（内部可变性）：`event_at` / `seq` / `get_state` 走状态表；
/// `read_events` / `fork` 按 D-P1-01-07 一开始就是 `LocalBoxFuture`。
pub trait ReadonlySessionData: fmt::Debug {
    /// 已校验的会话头（不可变）。
    fn header(&self) -> &SessionHeader;
    /// 从分叉父会话继承的前缀长度。
    fn inherited_event_count(&self) -> SessionLogOffset;
    /// 下一条事件的 `seq`（= 当前事件数）。
    fn seq(&self) -> SessionLogOffset;
    /// 是否没有任何事件（`seq == 0`）。
    fn is_empty(&self) -> bool {
        self.seq().get() == 0
    }
    /// 随机读一条已落事件。
    fn event_at(&self, seq: SessionSeq) -> Option<Rc<SessionEvent>>;
    /// 半开区间的日志快照（`from` 缺省 0、`to` 缺省到末尾）；调用开始时就定下区间。
    fn read_events(
        &self,
        from: Option<SessionLogOffset>,
        to: Option<SessionLogOffset>,
    ) -> LocalBoxFuture<'static, Result<Vec<Rc<SessionEvent>>, DshError>>;
    /// 读一个已注册状态键（类型擦除；活键先推进到日志末尾，已释放的键只读不推进）。
    fn get_state(&self, key: &str) -> Option<RawStateEntry>;
    /// 一次一致读多个状态键（`keys = None` 读全部已注册键）。
    fn get_states(&self, keys: Option<&[&str]>) -> StateSnapshot;
    /// 状态单元格的键（同一份数据的只读视图与可写视图共用同一个键）。
    fn view_id(&self) -> u64;
    /// 分叉子数据；本单元的内存数据一律拒（§5.8）。
    fn fork(
        &self,
        child_id: &SessionId,
        at: SessionSeq,
    ) -> LocalBoxFuture<'static, Result<Rc<dyn SessionData>, DshError>>;
}

/// 可写会话数据（§5.8）：日志 + 写句柄。
///
/// 只有 `Session` 会调 `append`（在它自己校验完之后）；`flush` / `close` 在内存实现里是空操作
/// （语义在位、没有持久化后端）。
pub trait SessionData: ReadonlySessionData {
    /// 把已校验的事件按「下一个连续 seq」加进内存日志（不连续回 `session.seq_gap`）。
    fn append(&self, events: &[Rc<SessionEvent>]) -> Result<(), DshError>;
    /// 把写句柄里还没落盘的缓冲写出（内存实现空操作）。
    fn flush(&self) -> LocalBoxFuture<'static, Result<(), DshError>>;
    /// 释放写句柄（幂等；视图仍可读）。
    fn close(&self) -> LocalBoxFuture<'static, Result<(), DshError>>;
    /// 本数据的只读视图（每次给同一个对象；看得到后续 append）。
    fn readonly_view(&self) -> Rc<dyn ReadonlySessionData>;
    /// 把状态表里所有活代推进到刚提交的事件（§6.3 的推进次序契约：在 `session/event` 监听之前）。
    fn advance_states(&self, event: &Rc<SessionEvent>) -> Vec<StateFailure>;
}

/// 按声明的状态类型读一个键（类型不符回 `session.state_type_mismatch`；键未注册回 `None`）。
///
/// # Errors
///
/// `session.state_type_mismatch`：注册时的状态类型与 `S` 不符。
pub fn read_state<S: 'static>(
    data: &dyn ReadonlySessionData,
    key: &str,
) -> Result<Option<StateEntry<S>>, DshError> {
    let Some(raw) = data.get_state(key) else {
        return Ok(None);
    };
    let RawStateEntry {
        value,
        type_name,
        meta,
        error,
    } = raw;
    let value = value.downcast::<S>().map_err(|_| {
        DshError::new(
            ErrorCode::StateTypeMismatch,
            format!(
                "session state key \"{key}\" is registered with state type \"{type_name}\" but was read as \"{}\"",
                std::any::type_name::<S>()
            ),
        )
    })?;
    Ok(Some(StateEntry { value, meta, error }))
}

/// 服务内部状态：状态表 + 过期标记（服务卸载后 `create` / `open` 在任何访问之前拒）+
/// 可选的持久化后端（[`SessionDataService::with_persistence`] 装上的）。
struct SessionDataServiceInner {
    table: Rc<StateTable>,
    expired: Cell<bool>,
    persistence: Option<Rc<dyn SessionPersistence>>,
}

impl SessionDataServiceInner {
    /// 装后端时把后端原样转手给 `create` / `open`（`None` = P1-01 的内存 provider 行为）。
    fn persistence(&self) -> Option<Rc<dyn SessionPersistence>> {
        self.persistence.clone()
    }
}

impl fmt::Debug for SessionDataServiceInner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionDataService")
            .field("expired", &self.expired.get())
            .field("persistence", &self.persistence.is_some())
            .finish()
    }
}

impl SessionDataServiceInner {
    fn assert_live(&self, id: &SessionId, operation: &str) -> Result<(), DshError> {
        if self.expired.get() {
            return Err(DshError::new(
                ErrorCode::DataUnavailable,
                format!(
                    "session \"{id}\" {operation} needs a live \"sessionData\" service; this one has unloaded"
                ),
            ));
        }
        Ok(())
    }
}

/// `ctx.sessionData` 的提供方（§6.4）：本单元的内存 provider。
///
/// 服务面：`create`（内存数据可跑）、`open`（一律拒，持久化属 P1-02）、
/// 状态表的 `register_state` / `get_state` / `get_states`。也是方案 §5.8 的
/// `MemorySessionDataService`（别名同类型）。
#[derive(Clone)]
pub struct SessionDataService {
    inner: Rc<SessionDataServiceInner>,
}

/// 内存 provider 的别名（方案 §5.8 的 `MemorySessionDataService`；与 [`SessionDataService`] 同一类型）。
pub type MemorySessionDataService = SessionDataService;

impl fmt::Debug for SessionDataService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionDataService")
            .field("expired", &self.inner.expired.get())
            .field("persistence", &self.inner.persistence.is_some())
            .finish()
    }
}

impl Default for SessionDataService {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionDataService {
    /// 造一个内存 provider（状态表空、未过期、没装持久化后端）。
    pub fn new() -> Self {
        Self {
            inner: Rc::new(SessionDataServiceInner {
                table: StateTable::new(),
                expired: Cell::new(false),
                persistence: None,
            }),
        }
    }

    /// 装上持久化接缝（§6.4 的加性入口）：之后的 `create` / `open` 走 `sessionPersistence` 后端。
    ///
    /// 返回的实例与 `self` 共享同一张状态表、带上调用当时的过期标记（先 `with_persistence` 再装插件挂
    /// lifetime，过期由新实例自己的 `expire()` 驱动）；不装后端时行为与 P1-01 完全一致。
    ///
    /// **丢不得**：`#[must_use]` 是给「装了后端」这件事加的一道编译期提醒 —— 丢掉返回的实例等于
    /// 白装后端（拿回去用的仍是没装后端的内存 provider，写盘静默不发生），所以必须
    /// `let service = SessionDataService::new().with_persistence(..)` 这样接住它。
    #[must_use = "the returned service is the only one with the persistence backend installed; dropping it silently falls back to the in-memory provider"]
    pub fn with_persistence(self, persistence: Rc<dyn SessionPersistence>) -> Self {
        Self {
            inner: Rc::new(SessionDataServiceInner {
                table: self.inner.table.clone(),
                expired: Cell::new(self.inner.expired.get()),
                persistence: Some(persistence),
            }),
        }
    }

    /// 服务面 `create`（§6.4）：校验 header、造数据；服务已过期则在任何存储访问之前拒。
    ///
    /// 不传选项的入口（P1-01 的签名不变）；带取消 / 继承计数 / `parentSource` 的走
    /// [`SessionDataService::create_with_options`]。
    ///
    /// # Errors
    ///
    /// `session.data_unavailable`（服务已卸载）、`session.header_invalid`（header 字段规则，含 `seedLength`），
    /// 装了后端时再加上后端上抛的码。
    pub fn create(
        &self,
        id: &SessionId,
        meta: Option<SessionHeaderMeta>,
    ) -> LocalBoxFuture<'static, Result<Rc<dyn SessionData>, DshError>> {
        self.create_with_options(id, meta, SessionDataCreateOptions::default())
    }

    /// 服务面 `create` 的选项入口（§6.4 的加性改造）：取消 + 继承计数 + fork 的 `parentSource`。
    ///
    /// 装了后端（[`SessionDataService::with_persistence`]）时：
    /// 1. `assert_live` → 取消检查（**在任何存储访问之前**；已取消回 `session.cancelled`）；
    /// 2. `build_session_header`；
    /// 3. 带 `parent_source` 时**先**跑数据层的 fork 准备（`session_data_persisted::prepare_fork_create`：
    ///    计数 / 连续性校验、读父前缀、严格的继承切点、补 `session/end-seed{inherited:true}`、
    ///    表面回放 —— 全在 `persistence.create` 之前，不过就不落字节）；
    /// 4. `persistence.create(header, options)`（带 `parent_source` 时 `continuation` 是补好标记的那一段、
    ///    继承计数是校验过的切点）；
    /// 5. 句柄是权威来源：`handle.read(0, None)` 读回合法前缀后造数据（`inherited_event_count`
    ///    取句柄的值）。句柄绑定（`append` / `flush` / `close` 走句柄、未落盘后缀、closers）由
    ///    `session_data_persisted::bind_created` 接在这条路径后面。
    ///
    /// 没装后端时行为与 P1-01 一致（内存数据、0 事件）；`inherited_event_count` / `parent_source`
    /// 需要持久化后端，内存 provider 回 `session.data_unavailable`（不静默丢选项）。
    ///
    /// # Errors
    ///
    /// `session.data_unavailable`、`session.header_invalid`、`session.cancelled`，fork 准备的码
    /// （`session.inherited_cut` / `session.seq_gap` / `session.format_unsupported` / 表面回放的
    /// `session.log_corrupt`），以及后端上抛的码。
    pub fn create_with_options(
        &self,
        id: &SessionId,
        meta: Option<SessionHeaderMeta>,
        options: SessionDataCreateOptions,
    ) -> LocalBoxFuture<'static, Result<Rc<dyn SessionData>, DshError>> {
        let service = self.clone();
        let inner = self.inner.clone();
        let id = id.clone();
        let meta = meta.unwrap_or_default();
        Box::pin(async move {
            inner.assert_live(&id, "create")?;
            check_cancel(options.cancel.as_ref(), "create", &id)?;
            let header = build_session_header(&id, &meta)?;
            let Some(persistence) = inner.persistence() else {
                refuse_memory_create_options(&id, &options)?;
                let data = ArraySessionData::new(
                    header,
                    SessionLogOffset::new(0),
                    Vec::new(),
                    inner.table.clone(),
                );
                return Ok(Rc::new(data) as Rc<dyn SessionData>);
            };
            // fork（§7.6）：带 `parentSource` 时数据层先把 TS createData 的三步（校验 / 补继承标记 /
            // 表面回放）跑完 —— 全程在 `persistence.create` 之前，不过就一个字节都不落；回放只看一份
            // 正文（`session_data_persisted::fork::validate_fork_log`，`fork` 也走它）。
            let handle = match options.parent_source.as_ref() {
                Some(parent) => {
                    let prepared = crate::session_data_persisted::prepare_fork_create(
                        &persistence,
                        &header,
                        options.inherited_event_count,
                        parent,
                        options.cancel.as_ref(),
                    )
                    .await?;
                    persistence
                        .create(
                            header,
                            SessionPersistenceCreateOptions {
                                cancel: options.cancel.clone(),
                                inherited_event_count: Some(prepared.inherited),
                                parent_source: Some(ParentSource {
                                    session_id: parent.session_id.clone(),
                                    end_seq: prepared.end_seq,
                                    continuation: prepared.continuation,
                                }),
                            },
                        )
                        .await?
                }
                None => {
                    persistence
                        .create(
                            header,
                            SessionPersistenceCreateOptions {
                                cancel: options.cancel.clone(),
                                inherited_event_count: options.inherited_event_count,
                                parent_source: None,
                            },
                        )
                        .await?
                }
            };
            // 句柄绑进持久数据（T5）：种子 / 继承标记经数据层的 flush 送进句柄，live 事件走后端监听。
            crate::session_data_persisted::bind_created(
                &service,
                handle,
                options.cancel.as_ref(),
                inner.table.clone(),
            )
            .await
        })
    }

    /// 从一份已校验的 header 与既有日志造数据（恢复 / 种子路径；`prepare` 会再回放表面与校验切点）。
    ///
    /// 这是恢复路径与用例的入口（装了后端的 `open` 走 `session_data_persisted`）。
    ///
    /// # Errors
    ///
    /// `session.data_unavailable`（服务已卸载）、`session.header_invalid`（header 与 id 不符 / 字段非法）。
    pub fn create_from_events(
        &self,
        header: SessionHeader,
        events: Vec<Rc<SessionEvent>>,
        inherited_event_count: SessionLogOffset,
    ) -> LocalBoxFuture<'static, Result<Rc<dyn SessionData>, DshError>> {
        let inner = self.inner.clone();
        Box::pin(async move {
            let id = header.id.clone();
            inner.assert_live(&id, "create")?;
            let header = snapshot_session_header(&id, &header)?;
            let data =
                ArraySessionData::new(header, inherited_event_count, events, inner.table.clone());
            Ok(Rc::new(data) as Rc<dyn SessionData>)
        })
    }

    /// 服务面 `open`（§6.4）：没装后端时**一律拒**（持久化 provider 才有这个能力）；装了后端走它。
    ///
    /// 不传选项的入口（P1-01 的签名不变）；带取消的走 [`SessionDataService::open_with_options`]。
    ///
    /// # Errors
    ///
    /// `session.data_unavailable`：没装后端时消息含操作名 `open`、会话 id 与「P1-02」；
    /// 装了后端时上抛后端的码（如 `session.persistence_not_found`）。
    pub fn open(
        &self,
        id: &SessionId,
        mode: OpenMode,
    ) -> LocalBoxFuture<'static, Result<Rc<dyn SessionData>, DshError>> {
        self.open_with_options(id, SessionDataOpenOptions::new(mode))
    }

    /// 服务面 `open` 的选项入口（§6.4 的加性改造）：访问模式 + 取消令牌。
    ///
    /// 装了后端（[`SessionDataService::with_persistence`]）时：
    /// 1. `assert_live` → 取消检查（**在任何存储访问之前**；已取消回 `session.cancelled`）；
    /// 2. `persistence.open(id, access, { cancel })`（`OpenMode` → `SessionAccess`）；
    /// 3. 读回 + 句柄绑定走 `session_data_persisted`：`Read` 读回即关句柄（closer 只留在内存里）、
    ///    `Write` 读回 + 落 closer + 绑句柄；等写句柄期间被取消时迟到的句柄会被关掉。
    ///
    /// # Errors
    ///
    /// `session.data_unavailable`（没装后端 / 服务已卸载）、`session.cancelled`，以及后端上抛的码。
    pub fn open_with_options(
        &self,
        id: &SessionId,
        options: SessionDataOpenOptions,
    ) -> LocalBoxFuture<'static, Result<Rc<dyn SessionData>, DshError>> {
        let service = self.clone();
        let inner = self.inner.clone();
        let id = id.clone();
        Box::pin(async move {
            inner.assert_live(&id, "open")?;
            check_cancel(options.cancel.as_ref(), "open", &id)?;
            let Some(persistence) = inner.persistence() else {
                return Err(DshError::new(
                    ErrorCode::DataUnavailable,
                    format!(
                        "session \"{id}\" open ({} mode) is not available: this service has no persistence backend installed; a persistence backend lands in P1-02 (SessionDataService::with_persistence or the session-data-persisted plugin)",
                        options.mode.as_str()
                    ),
                ));
            };
            // 打开路径（§7.3，T5）：`Read` 读回即关句柄（closer 只留在内存里）；`Write` 读回 + 落 closer
            // + 绑句柄；等写句柄期间被取消时迟到的句柄会被关掉。
            match options.mode {
                OpenMode::Read => {
                    crate::session_data_persisted::open_read(
                        &service,
                        &persistence,
                        &id,
                        options.cancel.as_ref(),
                    )
                    .await
                }
                OpenMode::Write => {
                    crate::session_data_persisted::open_write(
                        &service,
                        &persistence,
                        &id,
                        options.cancel.as_ref(),
                        inner.table.clone(),
                    )
                    .await
                }
            }
        })
    }

    /// 注册一个状态定义（按 key 计代共享；`stateVersion` 冲突即拒）。
    ///
    /// 句柄的 `dispose` 释放这一次注册（幂等）；最后一次释放后该代冻结（可读、不再推进），
    /// 再注册同一 key 开新一代（从 `init` 重折叠）。
    ///
    /// # Errors
    ///
    /// `session.state_version_conflict`（同一 key 在活代的 `stateVersion` 不同）、
    /// `session.data_unavailable`（服务已卸载：不再接受注册）。
    pub fn register_state<S: 'static>(
        &self,
        def: SessionStateDefinition<S>,
    ) -> Result<StateHandle<S>, DshError> {
        let key = def.key().to_string();
        if self.inner.expired.get() {
            return Err(DshError::new(
                ErrorCode::DataUnavailable,
                format!(
                    "session state key \"{key}\" cannot be registered: the \"sessionData\" service has unloaded"
                ),
            ));
        }
        let entry = self.inner.table.retain(StateTable::erase(def))?;
        Ok(StateHandle::new(entry))
    }

    /// 读一个已注册状态键（活键先推进到日志末尾；已释放的键只读不推进）。
    ///
    /// # Errors
    ///
    /// `session.state_type_mismatch`：注册时的状态类型与 `S` 不符。
    pub fn get_state<S: 'static>(
        &self,
        data: &dyn ReadonlySessionData,
        key: &str,
    ) -> Result<Option<StateEntry<S>>, DshError> {
        read_state::<S>(data, key)
    }

    /// 一次一致读：`as_of_seq` + 每键值与 meta（§6.4）。
    pub fn get_states(
        &self,
        data: &dyn ReadonlySessionData,
        keys: Option<&[&str]>,
    ) -> StateSnapshot {
        data.get_states(keys)
    }

    /// 服务卸载（生命周期 effect 的清理）：过期 + 所有活代冻结。
    pub(crate) fn expire(&self) {
        self.inner.expired.set(true);
        self.inner.table.freeze_all();
    }
}

/// 没装后端时，`create` 的跨会话选项（继承计数 / `parentSource`）不静默丢：回 `session.data_unavailable`。
fn refuse_memory_create_options(
    id: &SessionId,
    options: &SessionDataCreateOptions,
) -> Result<(), DshError> {
    if options.parent_source.is_some() {
        return Err(DshError::new(
            ErrorCode::DataUnavailable,
            format!(
                "session \"{id}\" create with a parentSource is not available: forking needs the sessionPersistence backend (P1-02); the in-memory provider has no inherited prefix"
            ),
        ));
    }
    if options.inherited_event_count.is_some() {
        return Err(DshError::new(
            ErrorCode::DataUnavailable,
            format!(
                "session \"{id}\" create with an inherited event count is not available: an inherited prefix needs the sessionPersistence backend (P1-02); the in-memory provider starts empty"
            ),
        ));
    }
    Ok(())
}
