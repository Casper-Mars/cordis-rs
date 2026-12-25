//! 数据视图与服务面（方案 §5.8 / §6.4 / §6.7；对应 TS `@deepseek-ai/dsh-session-data`）。
//!
//! - [`ReadonlySessionData`]：只读视图（header / 切点 / 日志读 / 状态读 / `fork`）；
//! - [`SessionData`]：可写视图（+ `append` / `flush` / `close` / `readonly_view` / 状态推进）；
//! - [`SessionDataService`]（`ctx.sessionData` 的内存 provider，别名 [`MemorySessionDataService`]）：
//!   `create` 可跑，`open` 一律拒（码 `session.data_unavailable`，消息点名 P1-02）；
//! - 状态表入口：`register_state` / `get_state` / `get_states`（§6.4）。
//!
//! 本单元**没有任何持久化后端**：`MemorySessionDataService` 只提供内存数据，`flush` 是空操作、
//! `fork` 与 `open` 一律拒（分叉种子与持久化都属 P1-02）。

use std::cell::Cell;
use std::fmt;
use std::rc::Rc;

use cordis_core::LocalBoxFuture;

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

/// 内存 provider 的内部状态：状态表 + 过期标记（服务卸载后 `create` / `open` 在任何访问之前拒）。
struct SessionDataServiceInner {
    table: Rc<StateTable>,
    expired: Cell<bool>,
}

impl fmt::Debug for SessionDataServiceInner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionDataService")
            .field("expired", &self.expired.get())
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
            .finish()
    }
}

impl Default for SessionDataService {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionDataService {
    /// 造一个内存 provider（状态表空、未过期）。
    pub fn new() -> Self {
        Self {
            inner: Rc::new(SessionDataServiceInner {
                table: StateTable::new(),
                expired: Cell::new(false),
            }),
        }
    }

    /// 服务面 `create`（§6.4）：校验 header、造内存数据；服务已过期则在任何存储访问之前拒。
    ///
    /// # Errors
    ///
    /// `session.data_unavailable`（服务已卸载）、`session.header_invalid`（header 字段规则，含 `seedLength`）。
    pub fn create(
        &self,
        id: &SessionId,
        meta: Option<SessionHeaderMeta>,
    ) -> LocalBoxFuture<'static, Result<Rc<dyn SessionData>, DshError>> {
        let inner = self.inner.clone();
        let id = id.clone();
        let meta = meta.unwrap_or_default();
        Box::pin(async move {
            inner.assert_live(&id, "create")?;
            let header = build_session_header(&id, &meta)?;
            let data = ArraySessionData::new(
                header,
                SessionLogOffset::new(0),
                Vec::new(),
                inner.table.clone(),
            );
            Ok(Rc::new(data) as Rc<dyn SessionData>)
        })
    }

    /// 从一份已校验的 header 与既有日志造数据（恢复 / 种子路径；`prepare` 会再回放表面与校验切点）。
    ///
    /// 本单元没有持久化读入：这是恢复路径与用例的入口（P1-02 的 `open` 会接在这条路径后面）。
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

    /// 服务面 `open`（§6.4）：本单元的内存 provider **一律拒**——持久化 provider 才有这个能力（P1-02）。
    ///
    /// # Errors
    ///
    /// `session.data_unavailable`：消息含操作名 `open`、会话 id 与「P1-02」。
    pub fn open(
        &self,
        id: &SessionId,
        mode: OpenMode,
    ) -> LocalBoxFuture<'static, Result<Rc<dyn SessionData>, DshError>> {
        let inner = self.inner.clone();
        let id = id.clone();
        Box::pin(async move {
            inner.assert_live(&id, "open")?;
            Err(DshError::new(
                ErrorCode::DataUnavailable,
                format!(
                    "session \"{id}\" open ({} mode) is not available: this unit only provides in-memory session data; a persistence backend lands in P1-02",
                    mode.as_str()
                ),
            ))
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
