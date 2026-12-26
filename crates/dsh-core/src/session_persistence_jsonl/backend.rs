//! JSONL 后端本体（方案 §6.3 / §5.9 / §7.8 / §6.2 的 `stat` / `list` / `capabilities` / `reserve_deletion`）。
//!
//! 这一份是 `sessionPersistence` 服务的 JSONL 提供方：`create` / `open` / `flush` / `stat` / `list` /
//! `capabilities` / `reserve_deletion` 七个面 + 会话句柄的状态机。基线
//! `session-persistence-jsonl/src/{index,storage,lease,deletion}.ts`。
//!
//! **本卡（T4）的边界**：写租约、删除预约、会话面（`stat` / `list` / pending 可见性）与句柄状态机。
//! **不做**写入面（惰性落盘 / 追加 / 回滚 / fsync / 失败闩 / live 路由三监听 / 崩溃修复 closer —— T5）、
//! **不做** fork（T6）、**不做**迁移链（另立卡）。所以：
//!
//! - 写句柄的 `append` 拒（`session.data_unavailable`，文案点名卡边界）：这一轮一个字节都不落盘；
//! - 写句柄的 `flush`：`open(Write)` 的句柄已经物化、本轮又没有待写缓冲 → **空操作**（真实屏障归 T5）；
//!   创建出来还没物化的那一档要先物化才算「空会话也活过这个进程」→ 拒（同上，T5 补）；
//! - `create` 只登记 pending（**不建目录、不取锁、不写 header**：新会话只在第一次写时取锁，§5.9）。
//!
//! 记账（`BackendState`）三样，都是**进程内**的：
//!
//! 1. **写句柄表** `writers`：同 id 只能有一个写方（写句柄 / 建到一半的 claim / 删除预约的 claim）——
//!    同 id 第二个写句柄 → `session.persistence_owned`（**不靠文件锁**：文件锁管跨进程）；
//! 2. **pending 表**：创建但**未物化**的会话，本进程的 `stat` / `list` / `open(Read)` 看得见；句柄一关
//!    （或进程一退）就没有了 —— 盘上一个字节都没有；
//! 3. **残渣失败账**：删不掉的 `~deleting-` 目录（下一次 `list` 会再删一次）。
//!
//! 与 TS 的差异（§5.11 逐条替代）：`waitForWriter`（`open(Write)` 等同 id 活跃写句柄）→ 本轮**不等**
//! 直接拒（等写句柄 + 可取消 + 迟到句柄关闭归 T5）；`pLimit` 并发限流 → 顺序执行；`listedHeaders` /
//! `coldLogMemo` 缓存 → 无（每 `stat` / `list` 重读 header，慢但结果相同）；收尾（`install` 的 effect：
//! 释放遗留预约、关掉遗留句柄）→ T5。

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use cordis_core::LocalBoxFuture;

use crate::cancel::CancelToken;
use crate::error::{DshError, ErrorCode};
use crate::session::{SessionEvent, SessionHeader, SessionId, SessionLogOffset};
use crate::session_persistence::errors::{
    check_cancel, persistence_closed, persistence_not_found, persistence_owned_in_process,
};
use crate::session_persistence::{
    SessionAccess, SessionDeletionReservation, SessionHandle, SessionPersistence,
    SessionPersistenceCapabilities, SessionPersistenceCreateOptions, SessionPersistenceOpenOptions,
    SessionPersistenceSnapshot,
};

use super::deletion::{JsonlDeletionOwner, JsonlDeletionReservation};
use super::generation::GenerationSelection;
use super::layout::{JsonlCompression, DEFAULT_COMPRESSION};
use super::lease::SessionWriteLease;
use super::scan::scan_plain_log;
use super::store::StdJsonlFileStore;
use super::surface::{
    self, file_revision, read_generation_header, read_listed_header, StoredSession,
};
use super::zstd::read_zstd_log;
use super::JsonlFileStore;

/// 后端标签（内存 `revision` 的令牌前缀，与上游 `memory:<name>:<counter>` 同形）。
const BACKEND_NAME: &str = "jsonl";

/// JSONL 后端的配置（方案 §6.3）：根目录 + 物理编码。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonlConfig {
    /// 会话根目录（绝对路径；不存在时在首次落盘前建，§5.1）。
    pub root: PathBuf,
    /// 物理编码（缺省 `Zstd`，与 TS 的 `DEFAULT_COMPRESSION` 一致）。
    pub compression: JsonlCompression,
}

impl JsonlConfig {
    /// 用根目录造一份配置（物理编码取缺省 `Zstd`）。
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            compression: DEFAULT_COMPRESSION,
        }
    }

    /// 换物理编码（`None` = 只写 `.jsonl`；读时仍按 §5.8 选世代，配置不同不拒读另一档）。
    pub const fn with_compression(mut self, compression: JsonlCompression) -> Self {
        self.compression = compression;
        self
    }
}

/// 一个创建但**未物化**的会话（只在这个进程里存在）。
#[derive(Debug, Clone)]
struct PendingSession {
    header: SessionHeader,
    revision: crate::session_persistence::Revision,
    inherited_event_count: SessionLogOffset,
}

/// 写句柄表的一项：`None` = 正在构造 / 删除预约的 claim（还没路由任何东西）；`Some` = 活跃写句柄。
type WriterSlot = Option<Weak<JsonlSessionHandle>>;

/// 后端的进程内记账（见模块文档的三样 + 写句柄表）。
pub(crate) struct BackendState {
    root: PathBuf,
    compression: JsonlCompression,
    store: Rc<dyn JsonlFileStore>,
    /// 写句柄表：同 id 一个写方。
    writers: RefCell<BTreeMap<SessionId, WriterSlot>>,
    /// 创建但未物化的会话（进程内可见，进程退即无）。
    pending: RefCell<BTreeMap<SessionId, PendingSession>>,
    /// 内存 `revision` 的计数器（`memory:jsonl:<counter>`）。
    counter: Cell<u64>,
    /// 删除残渣名的计数器。
    residue_seq: Cell<u64>,
    /// 删不掉的残渣（路径 + 原因）：下一次 `list` 再删；也供调用方看。
    residue_failures: RefCell<Vec<(PathBuf, String)>>,
}

impl fmt::Debug for BackendState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BackendState")
            .field("root", &self.root)
            .field("compression", &self.compression)
            .field("writers", &self.writers.borrow().len())
            .field("pending", &self.pending.borrow().len())
            .finish()
    }
}

impl BackendState {
    /// 这个 id 有没有写方（写句柄 / claim / 删除预约）。
    fn has_writer(&self, id: &SessionId) -> bool {
        self.writers.borrow().contains_key(id)
    }

    /// 占一个写方名额（`None` = 还没构造完的 claim）。
    fn claim_write(&self, id: &SessionId) {
        self.writers.borrow_mut().insert(id.clone(), None);
    }

    /// 掉一个写方名额，并清掉 pending 里那一条（未物化的创建回滚 / 句柄关闭）。
    fn release_claim(&self, id: &SessionId) {
        self.writers.borrow_mut().remove(id);
        self.pending.borrow_mut().remove(id);
    }

    /// 写句柄构造完：把 claim 换成真正的句柄（弱引用，避免成环）。
    fn bind_writer(&self, id: &SessionId, handle: &Rc<JsonlSessionHandle>) {
        self.writers
            .borrow_mut()
            .insert(id.clone(), Some(Rc::downgrade(handle)));
    }

    /// 句柄关闭时的记账（上游 `release`）：掉写方名额；**没物化**的创建不留痕迹 —— 会话从没存在过。
    fn release_handle(&self, id: &SessionId, materialized: bool) {
        self.writers.borrow_mut().remove(id);
        if !materialized {
            self.pending.borrow_mut().remove(id);
        }
    }

    /// pending 里那一条。
    fn pending_of(&self, id: &SessionId) -> Option<PendingSession> {
        self.pending.borrow().get(id).cloned()
    }

    /// 这个 id 是不是本进程里「创建但未物化」的会话。
    fn is_pending(&self, id: &SessionId) -> bool {
        self.pending.borrow().contains_key(id)
    }

    /// 造一条 pending 实体（登记 + 写句柄名额一起拿）。
    fn register_created(
        &self,
        header: &SessionHeader,
        inherited_event_count: SessionLogOffset,
    ) -> PendingSession {
        let counter = self.counter.get() + 1;
        self.counter.set(counter);
        let pending = PendingSession {
            header: header.clone(),
            revision: crate::session_persistence::Revision::new(format!(
                "memory:{BACKEND_NAME}:{counter}"
            )),
            inherited_event_count,
        };
        self.writers.borrow_mut().insert(header.id.clone(), None);
        self.pending
            .borrow_mut()
            .insert(header.id.clone(), pending.clone());
        pending
    }

    /// 残渣名的唯一后缀（十六进制，不含 `~`：编码过的会话 id 里也不会出现这段）。
    fn new_residue_token(&self) -> String {
        let seq = self.residue_seq.get() + 1;
        self.residue_seq.set(seq);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        format!("{nanos:012x}{seq:04x}")
    }

    /// 记一笔删不掉的残渣。
    fn note_residue_failure(&self, path: &Path, error: &DshError) {
        self.residue_failures
            .borrow_mut()
            .push((path.to_path_buf(), error.message().to_string()));
    }

    /// 当前世代选出来之后把整份日志读回（T2 / T3 的扫描器：不压缩档 `scan_plain_log`、
    /// zstd 档 `read_zstd_log`；两份都跑关系账本与继承切点）。
    fn read_log(
        &self,
        selection: &GenerationSelection,
    ) -> Result<(SessionHeader, Vec<SessionEvent>, SessionLogOffset), DshError> {
        let bytes = self.store.read(&selection.path)?;
        match selection.compression {
            JsonlCompression::None => {
                let scan = scan_plain_log(&bytes, &selection.path)?;
                Ok((
                    scan.header,
                    scan.events,
                    SessionLogOffset::new(scan.inherited_event_count),
                ))
            }
            JsonlCompression::Zstd => {
                let scan = read_zstd_log(&bytes, &selection.path)?;
                Ok((
                    scan.header,
                    scan.events,
                    SessionLogOffset::new(scan.inherited_event_count),
                ))
            }
        }
    }
}

impl JsonlDeletionOwner for BackendState {
    fn end_reservation(&self, id: &SessionId, lease: Option<SessionWriteLease>) {
        if let Some(mut lease) = lease {
            lease.release();
        }
        self.release_claim(id);
    }

    fn report_residue(&self, path: &Path, error: &DshError) {
        self.note_residue_failure(path, error);
    }

    fn next_residue_token(&self) -> String {
        self.new_residue_token()
    }
}

/// JSONL 持久化后端（`sessionPersistence` 的提供方）。
///
/// `clone` 便宜（共享同一份进程内记账：写句柄表与 pending 表是**每个后端实例一份**）。
#[derive(Clone)]
pub struct JsonlSessionPersistence {
    state: Rc<BackendState>,
}

impl fmt::Debug for JsonlSessionPersistence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JsonlSessionPersistence")
            .field("state", &self.state)
            .finish()
    }
}

impl JsonlSessionPersistence {
    /// 用缺省的 `std::fs` store 造后端（`StdJsonlFileStore`，D-P1-02-02）。
    pub fn new(config: JsonlConfig) -> Self {
        Self::with_store(config, Rc::new(StdJsonlFileStore::new()))
    }

    /// 注入一个 `JsonlFileStore`（测试替身 / 别的落盘实现）。
    pub fn with_store(config: JsonlConfig, store: Rc<dyn JsonlFileStore>) -> Self {
        Self {
            state: Rc::new(BackendState {
                root: config.root,
                compression: config.compression,
                store,
                writers: RefCell::new(BTreeMap::new()),
                pending: RefCell::new(BTreeMap::new()),
                counter: Cell::new(0),
                residue_seq: Cell::new(0),
                residue_failures: RefCell::new(Vec::new()),
            }),
        }
    }

    /// 配置的根目录。
    pub fn root(&self) -> &Path {
        &self.state.root
    }

    /// 配置的物理编码。
    pub fn compression(&self) -> JsonlCompression {
        self.state.compression
    }

    /// 这个 id 在本进程里有没有写方（写句柄 / 建到一半的 claim / 删除预约的 claim）。
    ///
    /// 诊断用：同 id 的第二个写方被拒之后，调用方 / 用例能看出名额到底有没有漏掉。
    pub fn has_writer(&self, id: &SessionId) -> bool {
        self.state.has_writer(id)
    }

    /// 这个 id 是不是本进程里「创建但未物化」的会话（`stat` / `list` 看得见、盘上一个字节都没有）。
    pub fn is_pending(&self, id: &SessionId) -> bool {
        self.state.is_pending(id)
    }

    /// 到此刻为止删不掉的删除残渣（路径 + 原因）：`delete()` 或 `list` 的清理失败会进这里。
    pub fn residue_failures(&self) -> Vec<(PathBuf, String)> {
        self.state.residue_failures.borrow().clone()
    }

    /// `create` 的本体。
    fn create_session(
        &self,
        header: SessionHeader,
        options: &SessionPersistenceCreateOptions,
    ) -> Result<Rc<dyn SessionHandle>, DshError> {
        let state = &self.state;
        check_cancel(options.cancel.as_ref(), "create", &header.id)?;
        if let Some(parent) = &options.parent_source {
            // fork（§7.6）不是本卡的面：静默忽略会让子会话缺继承前缀 —— 宁可直接拒。
            return Err(DshError::new(
                ErrorCode::DataUnavailable,
                format!(
                    "session \"{}\" create with a parentSource (fork from \"{}\") is not implemented in this build: fork lands in card P1-02 / T6",
                    header.id, parent.session_id
                ),
            ));
        }
        if state.has_writer(&header.id) {
            return Err(duplicate_create(&header.id));
        }
        if surface::locate_session(&*state.store, &state.root, &header.id)?.is_some() {
            return Err(duplicate_create(&header.id));
        }
        let inherited = match (header.is_seeded, options.inherited_event_count) {
            (true, None) => {
                return Err(DshError::new(
                    ErrorCode::InheritedCut,
                    format!(
                        "session \"{}\" isSeeded but create carried no inheritedEventCount (expected the exact fork-inherited prefix length; cut 0, isSeeded true)",
                        header.id
                    ),
                ))
            }
            (_, Some(count)) => count,
            (false, None) => SessionLogOffset::new(0),
        };
        state.register_created(&header, inherited);
        let handle = Rc::new(JsonlSessionHandle {
            state: Rc::clone(&self.state),
            id: header.id.clone(),
            header,
            access: SessionAccess::Write,
            inherited_event_count: inherited,
            events: RefCell::new(Vec::new()),
            lease: RefCell::new(None),
            materialized: Cell::new(false),
            closed: Cell::new(false),
        });
        state.bind_writer(&handle.id, &handle);
        Ok(handle)
    }

    /// `open` 的本体（读 / 写两条路）。
    fn open_session(
        &self,
        id: &SessionId,
        access: SessionAccess,
        options: &SessionPersistenceOpenOptions,
    ) -> Result<Rc<dyn SessionHandle>, DshError> {
        let state = &self.state;
        check_cancel(options.cancel.as_ref(), "open", id)?;
        match access {
            SessionAccess::Read => self.open_read(id),
            SessionAccess::Write => {
                if state.has_writer(id) {
                    return Err(persistence_owned_in_process(id));
                }
                state.claim_write(id);
                match self.open_write_claimed(id) {
                    Ok(handle) => Ok(handle),
                    Err(error) => {
                        // 回滚：掉 claim（文件锁还没取或已被 release），原错上抛（上游 rollbackWriteClaim）。
                        state.release_claim(id);
                        Err(error)
                    }
                }
            }
        }
    }

    /// `open(Read)`：不取得写所有权（同 id 可以同时有多个读句柄）。
    fn open_read(&self, id: &SessionId) -> Result<Rc<dyn SessionHandle>, DshError> {
        let state = &self.state;
        if let Some(pending) = state.pending_of(id) {
            // 创建但未物化：本进程看得见这条会话（0 条事件、没有产物）。
            return Ok(Rc::new(JsonlSessionHandle {
                state: Rc::clone(&self.state),
                id: id.clone(),
                header: pending.header,
                access: SessionAccess::Read,
                inherited_event_count: pending.inherited_event_count,
                events: RefCell::new(Vec::new()),
                lease: RefCell::new(None),
                materialized: Cell::new(false),
                closed: Cell::new(false),
            }));
        }
        let Some(located) = surface::locate_session(&*state.store, &state.root, id)? else {
            return Err(persistence_not_found(id, &state.root));
        };
        let selection = located.require_current(id, &state.root)?;
        let (header, events, inherited) = state.read_log(&selection)?;
        Ok(Rc::new(JsonlSessionHandle {
            state: Rc::clone(&self.state),
            id: id.clone(),
            header,
            access: SessionAccess::Read,
            inherited_event_count: inherited,
            events: RefCell::new(events.into_iter().map(Rc::new).collect()),
            lease: RefCell::new(None),
            materialized: Cell::new(true),
            closed: Cell::new(false),
        }))
    }

    /// `open(Write)`：claim 已经拿到的前提下取文件锁 + 读回。
    fn open_write_claimed(&self, id: &SessionId) -> Result<Rc<dyn SessionHandle>, DshError> {
        let state = &self.state;
        let Some(located) = surface::locate_session(&*state.store, &state.root, id)? else {
            return Err(persistence_not_found(id, &state.root));
        };
        let selection = located.require_current(id, &state.root)?;
        let lease = SessionWriteLease::acquire(&*state.store, &located.dir, id)?;
        let (header, events, inherited) = state.read_log(&selection)?;
        let handle = Rc::new(JsonlSessionHandle {
            state: Rc::clone(&self.state),
            id: id.clone(),
            header,
            access: SessionAccess::Write,
            inherited_event_count: inherited,
            events: RefCell::new(events.into_iter().map(Rc::new).collect()),
            lease: RefCell::new(Some(lease)),
            materialized: Cell::new(true),
            closed: Cell::new(false),
        });
        state.bind_writer(id, &handle);
        Ok(handle)
    }

    /// `stat` 的本体。
    fn stat_session(
        &self,
        id: &SessionId,
        cancel: Option<&CancelToken>,
    ) -> Result<Option<SessionPersistenceSnapshot>, DshError> {
        let state = &self.state;
        check_cancel(cancel, "stat", id)?;
        if let Some(pending) = state.pending_of(id) {
            return Ok(Some(pending_snapshot(&pending)));
        }
        let Some(located) = surface::locate_session(&*state.store, &state.root, id)? else {
            return Ok(None);
        };
        let Some(generation) =
            read_generation_header(&*state.store, &state.root, &located, Some(id))?
        else {
            return Ok(None);
        };
        let Some(identity) = state.store.identity(&located.selection.path)? else {
            return Ok(None);
        };
        Ok(Some(
            StoredSession {
                dir: located.dir,
                selection: located.selection,
                generation,
                revision: file_revision(&identity),
                size_bytes: identity.size,
            }
            .snapshot(),
        ))
    }

    /// `list` 的本体：盘上的产物 + 本进程 pending 的会话（同一 id 只报一条）。
    fn list_sessions(
        &self,
        cancel: Option<&CancelToken>,
    ) -> Result<Vec<SessionPersistenceSnapshot>, DshError> {
        let state = &self.state;
        if let Some(token) = cancel {
            // `list` 没有会话 id：reason 走 `CancelToken::check`（不编一个假 id 进消息）。
            token.check()?;
        }
        // 先快照 pending（扫盘期间刚物化的会话于是仍在这一次列举里，创建到可列没有空档）。
        let pending: Vec<(SessionId, PendingSession)> = state
            .pending
            .borrow()
            .iter()
            .map(|(id, entry)| (id.clone(), entry.clone()))
            .collect();
        let enumerated = surface::enumerate_sessions(&*state.store, &state.root)?;
        for residue in &enumerated.residues {
            if let Err(error) = state.store.remove_dir_all(residue) {
                state.note_residue_failure(residue, &error);
            }
        }
        let mut snapshots: Vec<SessionPersistenceSnapshot> = Vec::new();
        let mut listed: Vec<SessionId> = Vec::new();
        for stored in &enumerated.sessions {
            listed.push(stored.generation.header.id.clone());
            snapshots.push(stored.snapshot());
        }
        for (id, entry) in pending {
            if !listed.contains(&id) {
                snapshots.push(pending_snapshot(&entry));
            }
        }
        Ok(snapshots)
    }

    /// `reserve_deletion` 的本体（§7.8 第 1 步）。
    fn reserve_deletion_inner(
        &self,
        id: &SessionId,
        cancel: Option<&CancelToken>,
    ) -> Result<Rc<dyn SessionDeletionReservation>, DshError> {
        let state = &self.state;
        check_cancel(cancel, "reserve_deletion", id)?;
        if state.has_writer(id) {
            return Err(persistence_owned_in_process(id));
        }
        state.claim_write(id);
        match self.reserve_deletion_claimed(id) {
            Ok(reservation) => Ok(reservation),
            Err(error) => {
                state.release_claim(id);
                Err(error)
            }
        }
    }

    /// `reserve_deletion` 在 claim 之后的那一段：找目录 + 取锁 + 核 header。
    fn reserve_deletion_claimed(
        &self,
        id: &SessionId,
    ) -> Result<Rc<dyn SessionDeletionReservation>, DshError> {
        let state = &self.state;
        let located = surface::locate_session(&*state.store, &state.root, id)?;
        let dir = located.as_ref().map(|found| found.dir.clone());
        let lease = match &dir {
            Some(dir) => Some(SessionWriteLease::acquire(&*state.store, dir, id)?),
            None => None,
        };
        if let Some(located) = &located {
            // 有些文件系统按大小写不敏感匹配目录名：读过 header 才知道这份产物是谁的。
            // 读不出 header 的日志仍可删（删除是坏日志的修复路径）。
            if let Some(generation) = read_listed_header(&*state.store, &state.root, located)? {
                if generation.header.id != *id {
                    return Err(DshError::new(
                        ErrorCode::PersistenceNotFound,
                        format!(
                            "session \"{id}\": deletion refused because the stored log \"{}\" names session \"{}\" (expected the log of the requested session)",
                            located.selection.path.display(),
                            generation.header.id
                        ),
                    ));
                }
            }
        }
        let owner: Rc<dyn JsonlDeletionOwner> = self.state.clone();
        let reservation = Rc::new(JsonlDeletionReservation::new(
            owner,
            Rc::clone(&state.store),
            id.clone(),
            dir,
            lease,
        ));
        Ok(reservation)
    }
}

/// 同进程 / 盘上已经有同 id 的会话 → `session.store_duplicate_id`（上游 `SessionAlreadyExistsError`）。
fn duplicate_create(id: &SessionId) -> DshError {
    DshError::new(
        ErrorCode::StoreDuplicateId,
        format!(
            "session \"{id}\" already exists: a create must not reuse an existing id (in-process write ownership or a stored artifact)"
        ),
    )
}

/// pending 会话的快照：只有 header 与内存 `revision`（没有产物 → `formatStatus` / `sizeBytes` /
/// `location` 都是 `None`，§6.2）。
fn pending_snapshot(pending: &PendingSession) -> SessionPersistenceSnapshot {
    SessionPersistenceSnapshot {
        header: pending.header.clone(),
        format_status: None,
        revision: pending.revision.clone(),
        event_count: None,
        size_bytes: None,
        location: None,
    }
}

impl SessionPersistence for JsonlSessionPersistence {
    fn create(
        &self,
        header: SessionHeader,
        options: SessionPersistenceCreateOptions,
    ) -> LocalBoxFuture<'static, Result<Rc<dyn SessionHandle>, DshError>> {
        let outcome = self.create_session(header, &options);
        Box::pin(async move { outcome })
    }

    fn open(
        &self,
        id: &SessionId,
        access: SessionAccess,
        options: SessionPersistenceOpenOptions,
    ) -> LocalBoxFuture<'static, Result<Rc<dyn SessionHandle>, DshError>> {
        let outcome = self.open_session(id, access, &options);
        Box::pin(async move { outcome })
    }

    fn flush(&self, cancel: Option<&CancelToken>) -> LocalBoxFuture<'static, Result<(), DshError>> {
        let outcome = self.flush_all(cancel);
        Box::pin(async move { outcome })
    }

    fn stat(
        &self,
        id: &SessionId,
        cancel: Option<&CancelToken>,
    ) -> LocalBoxFuture<'static, Result<Option<SessionPersistenceSnapshot>, DshError>> {
        let outcome = self.stat_session(id, cancel);
        Box::pin(async move { outcome })
    }

    fn list(
        &self,
        cancel: Option<&CancelToken>,
    ) -> LocalBoxFuture<'static, Result<Vec<SessionPersistenceSnapshot>, DshError>> {
        let outcome = self.list_sessions(cancel);
        Box::pin(async move { outcome })
    }

    fn capabilities(&self) -> SessionPersistenceCapabilities {
        SessionPersistenceCapabilities { delete: true }
    }

    fn reserve_deletion(
        &self,
        id: &SessionId,
        cancel: Option<&CancelToken>,
    ) -> LocalBoxFuture<'static, Result<Rc<dyn SessionDeletionReservation>, DshError>> {
        let outcome = self.reserve_deletion_inner(id, cancel);
        Box::pin(async move { outcome })
    }
}

impl JsonlSessionPersistence {
    /// 服务级屏障（§6.2）：把每个活跃写句柄排空 + fsync。
    ///
    /// 本轮（T4）没有写入面：已经物化的写句柄（`open(Write)` 来的）没有待写缓冲 → 空操作；还没物化的
    /// 那一档要先物化才算「空会话也活过这个进程」→ 拒（T5 补）。失败的句柄照做完，最后抛第一个失败
    /// （上游 `AggregateError` 的替代：后面的失败挂在 `context` 链上）。
    fn flush_all(&self, cancel: Option<&CancelToken>) -> Result<(), DshError> {
        if let Some(token) = cancel {
            token.check()?;
        }
        let writers: Vec<Weak<JsonlSessionHandle>> = self
            .state
            .writers
            .borrow()
            .values()
            .filter_map(|slot| slot.clone())
            .collect();
        let mut failure: Option<DshError> = None;
        for weak in writers {
            let Some(handle) = weak.upgrade() else {
                continue;
            };
            if let Err(error) = handle.flush_inner(None) {
                failure = Some(match failure {
                    Some(first) => first.with_context(error),
                    None => error,
                });
            }
        }
        match failure {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

/// 只读句柄上的写操作 → `session.data_readonly`（§6.2；文案与 P1-01 的 `session_data` 同款）。
fn read_only(id: &SessionId, operation: &str) -> DshError {
    DshError::new(
        ErrorCode::DataReadonly,
        format!(
            "session \"{id}\" data is read-only: {operation} is not allowed on a read handle (expected a write handle)"
        ),
    )
}

/// 一个会被写路径用到的错误（本轮拒的那一条：写面还没落地）。
fn write_surface_pending(id: &SessionId, operation: &str) -> DshError {
    DshError::new(
        ErrorCode::DataUnavailable,
        format!(
            "session \"{id}\": {operation} is not available in this build — the JSONL write surface (lazy materialisation / append / rollback / fsync / failure latch) lands in card P1-02 / T5; a T4 write handle only holds the write lease"
        ),
    )
}

/// JSONL 会话句柄（§6.2 `SessionHandle`）：`create` / `open` 的产物。
///
/// 状态机：活跃 → `close` → 关闭；关闭后除 `close` 之外任何操作 → `session.persistence_closed`；
/// 读句柄的 `append` / `flush` → `session.data_readonly`；只读句柄同时可以有多个，写句柄一个。
pub struct JsonlSessionHandle {
    state: Rc<BackendState>,
    id: SessionId,
    header: SessionHeader,
    access: SessionAccess,
    inherited_event_count: SessionLogOffset,
    /// 打开时的逻辑日志（读句柄每次 `read` 重扫当前世代；写句柄自己持着租约，外面改不了它）。
    events: RefCell<Vec<Rc<SessionEvent>>>,
    /// 写句柄的文件锁（`open(Write)` 即取；`create` 要到首次物化才取 —— T5）。
    lease: RefCell<Option<SessionWriteLease>>,
    /// 会话有没有落到盘上（`create` 的句柄最初是 `false`）。
    materialized: Cell<bool>,
    closed: Cell<bool>,
}

impl fmt::Debug for JsonlSessionHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JsonlSessionHandle")
            .field("id", &self.id)
            .field("access", &self.access.as_str())
            .field("inherited_event_count", &self.inherited_event_count.get())
            .field("materialized", &self.materialized.get())
            .field("closed", &self.closed.get())
            .field("lease_held", &self.lease.borrow().is_some())
            .finish()
    }
}

impl JsonlSessionHandle {
    /// 已关闭的句柄上做任何操作（`close` 自身不查）→ `session.persistence_closed`。
    fn assert_open(&self, operation: &str) -> Result<(), DshError> {
        if self.closed.get() {
            return Err(persistence_closed(&self.id, operation));
        }
        Ok(())
    }

    /// 读当前世代（读句柄用：别的句柄 / 别的进程可能已经写进去了）。
    ///
    /// 会话不在盘上又是 pending → 0 条事件（创建未物化）；都不是 → `session.persistence_not_found`。
    fn rescan(&self) -> Result<Vec<Rc<SessionEvent>>, DshError> {
        let state = &self.state;
        let Some(located) = surface::locate_session(&*state.store, &state.root, &self.id)? else {
            if state.is_pending(&self.id) {
                return Ok(Vec::new());
            }
            return Err(persistence_not_found(&self.id, &state.root));
        };
        let selection = located.require_current(&self.id, &state.root)?;
        let (_header, events, _inherited) = state.read_log(&selection)?;
        Ok(events.into_iter().map(Rc::new).collect())
    }

    /// `flush` 的本体（服务级屏障也走它）。
    fn flush_inner(&self, cancel: Option<&CancelToken>) -> Result<(), DshError> {
        self.assert_open("flush")?;
        if self.access != SessionAccess::Write {
            return Err(read_only(&self.id, "flush"));
        }
        check_cancel(cancel, "flush", &self.id)?;
        if self.materialized.get() {
            // 已物化 + 本轮没有任何待写缓冲 → 真的没有事要做（真实屏障归 T5）。
            return Ok(());
        }
        Err(write_surface_pending(&self.id, "flush"))
    }
}

impl SessionHandle for JsonlSessionHandle {
    fn id(&self) -> &SessionId {
        &self.id
    }

    fn header(&self) -> &SessionHeader {
        &self.header
    }

    fn inherited_event_count(&self) -> SessionLogOffset {
        self.inherited_event_count
    }

    fn access(&self) -> SessionAccess {
        self.access
    }

    fn read(
        &self,
        offset: SessionLogOffset,
        length: Option<usize>,
        cancel: Option<&CancelToken>,
    ) -> LocalBoxFuture<'static, Result<Vec<Rc<SessionEvent>>, DshError>> {
        let outcome = (|| {
            // 关闭后的拒绝先于参数 / 取消检查（上游 assertOpen 在最前面）。
            self.assert_open("read")?;
            check_cancel(cancel, "read", &self.id)?;
            let events = match self.access {
                SessionAccess::Read => self.rescan()?,
                SessionAccess::Write => self.events.borrow().clone(),
            };
            let start = usize::try_from(offset.get()).unwrap_or(usize::MAX);
            let mut slice: Vec<Rc<SessionEvent>> = events
                .get(start..)
                .map(<[Rc<SessionEvent>]>::to_vec)
                .unwrap_or_default();
            if let Some(limit) = length {
                slice.truncate(limit);
            }
            Ok(slice)
        })();
        Box::pin(async move { outcome })
    }

    fn append(
        &self,
        _events: Vec<Rc<SessionEvent>>,
        cancel: Option<&CancelToken>,
    ) -> LocalBoxFuture<'static, Result<(), DshError>> {
        let outcome = (|| {
            self.assert_open("append")?;
            if self.access != SessionAccess::Write {
                return Err(read_only(&self.id, "append"));
            }
            check_cancel(cancel, "append", &self.id)?;
            Err(write_surface_pending(&self.id, "append"))
        })();
        Box::pin(async move { outcome })
    }

    fn flush(&self, cancel: Option<&CancelToken>) -> LocalBoxFuture<'static, Result<(), DshError>> {
        let outcome = self.flush_inner(cancel);
        Box::pin(async move { outcome })
    }

    fn close(&self) -> LocalBoxFuture<'static, Result<(), DshError>> {
        // 幂等、不可取消：先放锁，再掉进程内记账（写句柄掉名额；没物化的创建不留痕迹）。
        if !self.closed.get() {
            self.closed.set(true);
            if let Some(mut lease) = self.lease.borrow_mut().take() {
                lease.release();
            }
            if self.access == SessionAccess::Write {
                self.state.release_handle(&self.id, self.materialized.get());
            }
        }
        Box::pin(async { Ok(()) })
    }
}
