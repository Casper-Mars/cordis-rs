//! JSONL 后端本体（方案 §6.3 / §5.9 / §7.1–§7.4 / §7.8 / §6.2）：`sessionPersistence` 的 JSONL 提供方。
//!
//! 七个面：`create` / `open` / `flush` / `stat` / `list` / `capabilities` / `reserve_deletion` + 会话句柄的
//! 状态机与写入面。基线 `session-persistence-jsonl/src/{index,storage,lease,deletion}.ts`。
//!
//! **写入面（T5）**：`create` 只登记 pending（不建目录、不取锁、不写 header —— 新会话只在第一次写时取锁，
//! §5.9）；首次 append / flush 才物化（mkdir + 取 `session.lock` + 写 header 行 / header 帧 + 目录 fsync）；
//! 追加两档（不压缩档：行字节 + 换行；zstd 档：一个独立帧含本批行的明文），**append 不 fsync**（逐事件
//! live 写，D-P1-02-12），`flush` = 排空 + fsync（空会话的 flush 物化 header 行）；写失败回滚到写入前的
//! 文件长度、事件留在 pending、置失败闩、每会话 warn 一次；之后 live 路由不再自动重试，显式 `flush`
//! 重试并上抛 `session.persistence_io`（恢复后成功）；`close` 排空 + 放锁。
//!
//! 记账（`BackendState`）是**进程内**的：
//! 1. **写句柄表** `writers`：同 id 只能有一个写方（写句柄 / 建到一半的 claim / 删除预约的 claim）——
//!    同 id 第二个写句柄 → `session.persistence_owned`（**不靠文件锁**：文件锁管跨进程）；
//! 2. **pending 表**：创建但**未物化**的会话，本进程的 `stat` / `list` / `open(Read)` 看得见；句柄一关
//!    （或进程一退）就没有了 —— 盘上一个字节都没有；物化成功即从 pending 摘掉（盘上已经有产物）；
//! 3. **残渣失败账**：删不掉的 `~deleting-` 目录（下一次 `list` 会再删一次）；
//! 4. **活跃句柄表** `open_handles`（弱引用）：插件卸载时逐个 `close`（先摘监听、再关句柄，§6.3）。
//!
//! 与 TS 的差异（§5.11 逐条替代）：`waitForWriter`（`open(Write)` 等同 id 活跃写句柄）→ 同进程写句柄表
//! 直接拒 `persistence_owned`（T4 定形，p102_b13 判它）；「等写句柄可取消 + 迟到句柄被关」对发生在数据层
//! 的 `open(Write)`（`session_data_persisted`：后端的句柄在等它期间到达而被取消 → 关掉它）；`pLimit` 并发
//! 限流 → 顺序执行；`coldLogMemo` 缓存 → 无。

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use cordis_core::{LocalBoxFuture, Logger};

use crate::cancel::CancelToken;
use crate::error::{DshError, ErrorCode};
use crate::session::{SessionEvent, SessionHeader, SessionId, SessionLogOffset};
use crate::session_persistence::errors::{
    check_cancel, format_unsupported, persistence_closed, persistence_not_found,
    persistence_owned_in_process,
};
use crate::session_persistence::{
    SessionAccess, SessionDeletionReservation, SessionHandle, SessionPersistence,
    SessionPersistenceCapabilities, SessionPersistenceCreateOptions, SessionPersistenceOpenOptions,
    SessionPersistenceSnapshot,
};

use super::deletion::{JsonlDeletionOwner, JsonlDeletionReservation};
use super::generation::GenerationSelection;
use super::layout::{session_dir, JsonlCompression, DEFAULT_COMPRESSION};
use super::lease::SessionWriteLease;
use super::scan::scan_plain_log;
use super::store::StdJsonlFileStore;
use super::surface::{
    self, file_revision, read_generation_header, read_listed_header, StoredSession,
};
use super::write;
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

    /// 换物理编码（`None` = 只写 `.jsonl`；读 / `stat` / `list` 也按它选世代：目录里有另一编码的任一规范世代就拒，§5.8）。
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

/// 一次读回的整份物理合法前缀（T2 / T3 的扫描器 + 写入面要的截断信息）。
#[derive(Debug, Clone)]
pub(crate) struct LoadedLog {
    /// header 行解出的会话头。
    header: SessionHeader,
    /// 连续解码出来的事件前缀（zstd 档含撕裂帧恢复出的完整记录）。
    events: Vec<SessionEvent>,
    /// 继承切点。
    inherited_event_count: SessionLogOffset,
    /// 写前要截到的偏移（撕裂尾 / 撕裂帧起点）；没有撕裂尾是 `None`。
    truncate_to: Option<u64>,
    /// 从撕裂帧 flush 点恢复出的完整记录（截断之后要重新落盘）。
    recovered_tail: Vec<SessionEvent>,
}

/// 后端的进程内记账（见模块文档的四样）。
pub(crate) struct BackendState {
    root: PathBuf,
    compression: JsonlCompression,
    store: Rc<dyn JsonlFileStore>,
    /// 写句柄表：同 id 一个写方。
    writers: RefCell<BTreeMap<SessionId, WriterSlot>>,
    /// 创建但未物化的会话（进程内可见，进程退即无）。
    pending: RefCell<BTreeMap<SessionId, PendingSession>>,
    /// 活跃句柄（读 + 写；弱引用）：插件卸载的收尾逐个关掉。
    open_handles: RefCell<Vec<Weak<JsonlSessionHandle>>>,
    /// 内存 `revision` 的计数器（`memory:jsonl:<counter>`）。
    counter: Cell<u64>,
    /// 删除残渣名的计数器。
    residue_seq: Cell<u64>,
    /// 删不掉的残渣（路径 + 原因）：下一次 `list` 再删；也供调用方看。
    residue_failures: RefCell<Vec<(PathBuf, String)>>,
    /// 日志门面（插件挂上；直接构造的后端没有 logger —— 只影响可观测性，不影响语义）。
    logger: RefCell<Option<Logger>>,
}

impl fmt::Debug for BackendState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BackendState")
            .field("root", &self.root)
            .field("compression", &self.compression)
            .field("writers", &self.writers.borrow().len())
            .field("pending", &self.pending.borrow().len())
            .field("open_handles", &self.open_handles.borrow().len())
            .finish()
    }
}

impl BackendState {
    /// 日志门面（没有就 `None`）。
    fn logger(&self) -> Option<Logger> {
        self.logger.borrow().clone()
    }

    /// 这个 id 有没有**活着的**写方（写句柄 / claim / 删除预约）。
    ///
    /// `Some(weak)` 只在弱引用还升级得出来时才算写方：句柄被丢掉（没走 close）之后名额不算数
    /// （T4 转来的 minor：只看 key 会让一个被丢弃的句柄把 id 永久卡在 `persistence_owned`）。
    fn has_writer(&self, id: &SessionId) -> bool {
        self.writers
            .borrow()
            .get(id)
            .is_some_and(|slot| slot.as_ref().is_none_or(|weak| weak.upgrade().is_some()))
    }

    /// 这个 id 的活跃写句柄（`None` = 没有 / 还没构造完 / 已被丢弃）。
    fn writer_handle(&self, id: &SessionId) -> Option<Rc<JsonlSessionHandle>> {
        self.writers
            .borrow()
            .get(id)
            .and_then(|slot| slot.as_ref())
            .and_then(Weak::upgrade)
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

    /// 从活跃句柄表里摘掉**这一个**句柄（按指针身份：同 id 可能还有读句柄，不能按 id 一刀切）。
    ///
    /// 关闭 / 丢弃都走它（minor m3：只在 `close_all_handles` 里 `clear()` 的话，长进程的活跃句柄表
    /// 只增不减）；顺手把已经不活着的弱引用一起清掉。
    fn forget_open_handle(&self, handle: &JsonlSessionHandle) {
        self.open_handles
            .borrow_mut()
            .retain(|weak| match weak.upgrade() {
                Some(open) => !std::ptr::eq(&*open, handle),
                None => false,
            });
    }

    /// 句柄关闭时的记账（上游 `release`）：掉写方名额、从活跃句柄表里摘掉它；
    /// **没物化**的创建不留痕迹 —— 会话从没存在过。
    fn release_handle(&self, handle: &JsonlSessionHandle, materialized: bool) {
        let id = &handle.id;
        self.writers.borrow_mut().remove(id);
        if !materialized {
            self.pending.borrow_mut().remove(id);
        }
        self.forget_open_handle(handle);
    }

    /// 物化成功：盘上已经有产物，pending 表里那一条摘掉（`stat` / `list` 从此报盘上那一份）。
    fn mark_materialized(&self, id: &SessionId) {
        self.pending.borrow_mut().remove(id);
    }

    /// 收一个活跃句柄（弱引用）：插件卸载的收尾逐个关。
    fn adopt(&self, handle: &Rc<JsonlSessionHandle>) {
        self.open_handles.borrow_mut().push(Rc::downgrade(handle));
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
    /// zstd 档 `read_zstd_log`；两份都跑关系账本与继承切点），连同写入面要的截断信息。
    fn read_log(&self, selection: &GenerationSelection) -> Result<LoadedLog, DshError> {
        let bytes = self.store.read(&selection.path)?;
        match selection.compression {
            JsonlCompression::None => {
                let scan = scan_plain_log(&bytes, &selection.path)?;
                Ok(LoadedLog {
                    header: scan.header,
                    events: scan.events,
                    inherited_event_count: SessionLogOffset::new(scan.inherited_event_count),
                    truncate_to: scan.truncate_to,
                    recovered_tail: Vec::new(),
                })
            }
            JsonlCompression::Zstd => {
                let scan = read_zstd_log(&bytes, &selection.path)?;
                Ok(LoadedLog {
                    header: scan.header,
                    events: scan.events,
                    inherited_event_count: SessionLogOffset::new(scan.inherited_event_count),
                    truncate_to: scan.truncate_to,
                    recovered_tail: scan.recovered_tail,
                })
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
/// `clone` 便宜（共享同一份进程内记账：写句柄表、pending 表与活跃句柄表是**每个后端实例一份**）。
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
                open_handles: RefCell::new(Vec::new()),
                counter: Cell::new(0),
                residue_seq: Cell::new(0),
                residue_failures: RefCell::new(Vec::new()),
                logger: RefCell::new(None),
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

    /// 挂一个日志门面（插件用；`session/event` 的写失败 warn、物化 / 截断 / 恢复的 info 都走它）。
    pub fn attach_logger(&self, logger: Logger) {
        *self.state.logger.borrow_mut() = Some(logger);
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

    /// 当前还开着几个句柄（诊断用：卸载收尾之后必须回 0，§11）。
    ///
    /// 只数**没关**的（已 `close` 的句柄只要还被 Rc 持着就仍在表里，不算活跃）。
    pub fn open_handle_count(&self) -> usize {
        let mut handles = self.state.open_handles.borrow_mut();
        handles.retain(|weak| weak.upgrade().is_some_and(|handle| !handle.closed.get()));
        handles.len()
    }

    /// `create` 的本体（§7.6 的 fork 也在这一条路上：带 `parentSource` 时子日志在创建时就写下去）。
    fn create_session(
        &self,
        header: SessionHeader,
        options: &SessionPersistenceCreateOptions,
    ) -> Result<Rc<dyn SessionHandle>, DshError> {
        let state = &self.state;
        check_cancel(options.cancel.as_ref(), "create", &header.id)?;
        // 继承切点与 `isSeeded` 的一致性（TS toHeaderLine 的两条，先于任何存储访问）。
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
            (false, Some(count)) if count.get() != 0 => {
                return Err(DshError::new(
                    ErrorCode::InheritedCut,
                    format!(
                        "session \"{}\" isSeeded false but create carried inheritedEventCount {} (expected 0 for an unseeded session; cut {}, log length unknown)",
                        header.id, count.get(), count.get()
                    ),
                ))
            }
            (_, Some(count)) => count,
            (false, None) => SessionLogOffset::new(0),
        };
        if let Some(parent) = &options.parent_source {
            // fork 的父来源校验（TS checkForkSource，先于读父）：计数一致 + continuation 从 endSeq 起连续。
            if header.is_seeded && inherited != parent.end_seq {
                return Err(DshError::new(
                    ErrorCode::InheritedCut,
                    format!(
                        "session \"{}\": fork inherits {} events but shares {} with its parent \"{}\" (fork inheritedEventCount must equal parentSource.endSeq; cut {}, log length unknown)",
                        header.id, inherited.get(), parent.end_seq.get(), parent.session_id, inherited.get()
                    ),
                ));
            }
            for (index, event) in parent.continuation.iter().enumerate() {
                let expected = parent.end_seq.get() + index as u64;
                if event.seq.get() != expected {
                    return Err(DshError::new(
                        ErrorCode::SeqGap,
                        format!(
                            "session \"{}\": fork continuation seq mismatch at index {} (expected {expected}, got {}); the continuation must continue the shared prefix contiguously from endSeq {}",
                            header.id, index, event.seq.get(), parent.end_seq.get()
                        ),
                    ));
                }
            }
        }
        if state.has_writer(&header.id) {
            return Err(duplicate_create(&header.id));
        }
        if surface::locate_session(&*state.store, &state.root, &header.id, state.compression)?
            .is_some()
        {
            return Err(duplicate_create(&header.id));
        }
        state.register_created(&header, inherited);
        let compression = state.compression;
        let handle = JsonlSessionHandle::assemble(
            Rc::clone(&self.state),
            HandleSeed {
                id: header.id.clone(),
                header,
                access: SessionAccess::Write,
                inherited_event_count: inherited,
                events: Vec::new(),
                lease: None,
                materialized: false,
                path: None,
                compression,
                written: 0,
                torn_truncate_to: None,
                recovered_tail: None,
            },
        );
        state.bind_writer(&handle.id, &handle);
        // 创建路径的句柄也要进活跃句柄表（M2）：卸载收尾的 `close_all_handles` 要关它，
        // `open_handle_count` 也要数它（上游 storage.ts 对每个句柄都 `adopt`）。
        state.adopt(&handle);
        let Some(parent) = &options.parent_source else {
            return Ok(handle);
        };
        // fork（§7.6 第 2 步）：父的前 `end_seq` 条 + `continuation` 在创建时一起写下去（TS create 的同一路径）。
        let outcome = (|| -> Result<(), DshError> {
            let prefix = self.fork_prefix(&parent.session_id, parent.end_seq)?;
            let mut history: Vec<Rc<SessionEvent>> = prefix.into_iter().map(Rc::new).collect();
            history.extend(parent.continuation.iter().cloned());
            if history.is_empty() {
                handle.flush_inner(None)?;
            } else {
                handle.append_inner(history, options.cancel.as_ref())?;
                handle.flush_inner(None)?;
            }
            Ok(())
        })();
        match outcome {
            Ok(()) => Ok(handle),
            Err(error) => {
                // 回滚（TS 的 releaseClaim + handle.close）：没物化的子会话不留名额、不留字节，原错上抛。
                let _ = handle.close_sync();
                Err(error)
            }
        }
    }

    /// fork 的父前缀（§7.6）：**先等父的活跃写句柄把已接受事件落盘**，再读回父存储里的前 `end_seq` 条。
    ///
    /// # Errors
    ///
    /// `session.persistence_not_found`（父会话不在盘上）、父日志读回的码、`session.format_unsupported`
    /// （父存储的条数不足 `end_seq`，消息点明前缀不足）；父写句柄排空失败时上抛它的码。
    fn fork_prefix(
        &self,
        parent_id: &SessionId,
        end_seq: SessionLogOffset,
    ) -> Result<Vec<SessionEvent>, DshError> {
        let state = &self.state;
        if let Some(handle) = state.writer_handle(parent_id) {
            handle.settle_writer()?;
        }
        let Some(located) =
            surface::locate_session(&*state.store, &state.root, parent_id, state.compression)?
        else {
            return Err(persistence_not_found(parent_id, &state.root));
        };
        let selection = located.require_current(parent_id, &state.root, state.compression)?;
        let loaded = state.read_log(&selection)?;
        let stored = loaded.events.len() as u64;
        if end_seq.get() > stored {
            return Err(format_unsupported(
                &selection.path,
                &format!(
                    "parent session \"{parent_id}\" is not persisted through {end_seq} events (stored log holds {stored})"
                ),
                &format!(
                    "a fork child can only inherit a prefix its parent has stored (endSeq {} exceeds the stored log; nothing was written for the child)",
                    end_seq.get()
                ),
            ));
        }
        let mut prefix = loaded.events;
        prefix.truncate(usize::try_from(end_seq.get()).unwrap_or(usize::MAX));
        Ok(prefix)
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
            let compression = state.compression;
            let handle = JsonlSessionHandle::assemble(
                Rc::clone(&self.state),
                HandleSeed {
                    id: id.clone(),
                    header: pending.header,
                    access: SessionAccess::Read,
                    inherited_event_count: pending.inherited_event_count,
                    events: Vec::new(),
                    lease: None,
                    materialized: false,
                    path: None,
                    compression,
                    written: 0,
                    torn_truncate_to: None,
                    recovered_tail: None,
                },
            );
            state.adopt(&handle);
            return Ok(handle);
        }
        let Some(located) =
            surface::locate_session(&*state.store, &state.root, id, state.compression)?
        else {
            return Err(persistence_not_found(id, &state.root));
        };
        let selection = located.require_current(id, &state.root, state.compression)?;
        let loaded = state.read_log(&selection)?;
        let written = loaded.events.len() as u64;
        let compression = selection.compression;
        let path = selection.path.clone();
        let handle = JsonlSessionHandle::assemble(
            Rc::clone(&self.state),
            HandleSeed {
                id: id.clone(),
                header: loaded.header,
                access: SessionAccess::Read,
                inherited_event_count: loaded.inherited_event_count,
                events: loaded.events.into_iter().map(Rc::new).collect(),
                lease: None,
                materialized: true,
                path: Some(path),
                compression,
                written,
                torn_truncate_to: None,
                recovered_tail: None,
            },
        );
        state.adopt(&handle);
        Ok(handle)
    }

    /// `open(Write)`：claim 已经拿到的前提下取文件锁 + 读回（带撕裂尾 / 撕裂帧的修复信息）。
    fn open_write_claimed(&self, id: &SessionId) -> Result<Rc<dyn SessionHandle>, DshError> {
        let state = &self.state;
        let Some(located) =
            surface::locate_session(&*state.store, &state.root, id, state.compression)?
        else {
            return Err(persistence_not_found(id, &state.root));
        };
        let selection = located.require_current(id, &state.root, state.compression)?;
        let lease = SessionWriteLease::acquire(&*state.store, &located.dir, id)?;
        let loaded = state.read_log(&selection)?;
        let written = loaded.events.len() as u64;
        let compression = selection.compression;
        let path = selection.path;
        let recovered_tail = if loaded.truncate_to.is_some() {
            Some(loaded.recovered_tail)
        } else {
            None
        };
        let handle = JsonlSessionHandle::assemble(
            Rc::clone(&self.state),
            HandleSeed {
                id: id.clone(),
                header: loaded.header,
                access: SessionAccess::Write,
                inherited_event_count: loaded.inherited_event_count,
                events: loaded.events.into_iter().map(Rc::new).collect(),
                lease: Some(lease),
                materialized: true,
                path: Some(path),
                compression,
                written,
                torn_truncate_to: loaded.truncate_to,
                recovered_tail,
            },
        );
        state.bind_writer(id, &handle);
        state.adopt(&handle);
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
        let Some(located) =
            surface::locate_session(&*state.store, &state.root, id, state.compression)?
        else {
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
        // 取消一路传进列举（每个项目目录 / 会话目录边界复查一次，T4 转来的 minor）。
        let enumerated =
            surface::enumerate_sessions(&*state.store, &state.root, cancel, state.compression)?;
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
        let located = surface::locate_session(&*state.store, &state.root, id, state.compression)?;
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

    /// live 路由（`session/event` 监听）：把一条已提交事件交给该会话的写句柄（逐事件 append，不 fsync）。
    ///
    /// 没有写句柄（读打开 / 已关闭 / 没装后端）→ 什么也不做；写失败由句柄自己记闩并 warn 一次。
    pub fn route_live_event(&self, id: &SessionId, event: &Rc<SessionEvent>) {
        if let Some(handle) = self.state.writer_handle(id) {
            handle.enqueue_live(event);
        }
    }

    /// `session/flush` 监听：该会话的写句柄排空 + fsync（没有写句柄 → 空操作）。
    ///
    /// # Errors
    ///
    /// `session.persistence_io`：上一次写失败还没恢复 / fsync 失败（显式 flush 要上抛）。
    pub fn flush_session(&self, id: &SessionId) -> Result<(), DshError> {
        match self.state.writer_handle(id) {
            Some(handle) => handle.flush_inner(None),
            None => Ok(()),
        }
    }

    /// `session/disposed` 监听：该会话的写句柄排空 + 关（没有写句柄 → 空操作）。
    ///
    /// # Errors
    ///
    /// `session.persistence_io`：排空 / fsync 失败（调用方只记 warn，§11）。
    pub fn close_session(&self, id: &SessionId) -> Result<(), DshError> {
        match self.state.writer_handle(id) {
            Some(handle) => handle.close_sync(),
            None => Ok(()),
        }
    }

    /// 卸载收尾：关掉全部还活着的句柄（监听已先摘）；返回第一个失败（其余照关）。
    pub fn close_all_handles(&self) -> Result<(), DshError> {
        let handles: Vec<Rc<JsonlSessionHandle>> = {
            let mut open = self.state.open_handles.borrow_mut();
            let upgraded: Vec<Rc<JsonlSessionHandle>> =
                open.iter().filter_map(Weak::upgrade).collect();
            open.clear();
            upgraded
        };
        let mut failure: Option<DshError> = None;
        for handle in handles {
            if let Err(error) = handle.close_sync() {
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
    /// 失败的句柄照做完，最后抛第一个失败（上游 `AggregateError` 的替代：后面的失败挂在 `context` 链上）。
    fn flush_all(&self, cancel: Option<&CancelToken>) -> Result<(), DshError> {
        if let Some(token) = cancel {
            token.check()?;
        }
        let writers: Vec<Rc<JsonlSessionHandle>> = self
            .state
            .writers
            .borrow()
            .values()
            .filter_map(|slot| slot.as_ref())
            .filter_map(Weak::upgrade)
            .collect();
        let mut failure: Option<DshError> = None;
        for handle in writers {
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

/// 数据 / 序列错位（`append` 的批次不接在已存日志之后）→ `session.seq_gap`。
fn append_seq_mismatch(id: &SessionId, index: usize, expected: u64, actual: u64) -> DshError {
    DshError::new(
        ErrorCode::SeqGap,
        format!(
            "session \"{id}\": append seq mismatch at index {index} (expected {expected}, got {actual}); an append batch must continue the stored log contiguously"
        ),
    )
}

/// 一个会话句柄的初始状态（`create` / `open(Read)` / `open(Write)` 三处共用的入参）。
struct HandleSeed {
    id: SessionId,
    header: SessionHeader,
    access: SessionAccess,
    inherited_event_count: SessionLogOffset,
    events: Vec<Rc<SessionEvent>>,
    lease: Option<SessionWriteLease>,
    materialized: bool,
    path: Option<PathBuf>,
    compression: JsonlCompression,
    written: u64,
    torn_truncate_to: Option<u64>,
    recovered_tail: Option<Vec<SessionEvent>>,
}

/// 一批写的失败记账（M1 / m6）：`consumed` = 这批事件的内容其实已经在盘上（物化发布成功、只是
/// 会话目录 fsync 失败）—— `drain` 不能再把它们放回 pending 重写一遍。
struct PersistFailure {
    error: DshError,
    consumed: bool,
}

/// 物化的三档结果（m6）：全成 / 已发布但目录 fsync 失败 / 没发布就失败。
enum MaterializeOutcome {
    /// 建目录、发布、目录 fsync 都成了。
    Done,
    /// 文件已经发布（`hard_link` 成功），只是会话目录的 fsync 还没成：路径与游标已经记上，
    /// 目录 fsync 记成待补（`dir_sync_pending`）。
    PublishedButUnsynced(DshError),
    /// 没发布：什么都没落盘，等原样重试。
    Failed(DshError),
}

/// 物理编码的短名（日志用）：`jsonl` / `zstd`。
const fn encoding_name(compression: JsonlCompression) -> &'static str {
    match compression {
        JsonlCompression::None => "jsonl",
        JsonlCompression::Zstd => "zstd",
    }
}

/// JSONL 会话句柄（§6.2 `SessionHandle`）：`create` / `open` 的产物。
///
/// 状态机：活跃 → `close` → 关闭；关闭后除 `close` 之外任何操作 → `session.persistence_closed`；
/// 读句柄的 `append` / `flush` → `session.data_readonly`；只读句柄同时可以有多个，写句柄一个。
///
/// 写入面（§7.2）：`append` 把事件接受进 `pending`（含幂等跳过已落盘的前缀）→ 写开始前观察取消 →
/// 首次写物化 / 追加一帧 / 回滚 / 失败闩；`flush` = 排空 + fsync；`close` = 排空 + 放锁（幂等、不可取消）。
pub struct JsonlSessionHandle {
    state: Rc<BackendState>,
    id: SessionId,
    header: SessionHeader,
    access: SessionAccess,
    inherited_event_count: SessionLogOffset,
    /// 逻辑日志（读句柄每次 `read` 重扫当前世代；写句柄持着自己接受过的事件）。
    events: RefCell<Vec<Rc<SessionEvent>>>,
    /// 写句柄的文件锁（`open(Write)` 即取；`create` 要到首次物化才取，§5.9）。
    lease: RefCell<Option<SessionWriteLease>>,
    /// 会话有没有落到盘上（`create` 的句柄最初是 `false`）。
    materialized: Cell<bool>,
    closed: Cell<bool>,
    /// 当前世代产物的路径（`open(Write)` 打开时就有；`create` 到首次物化才算出来）。
    path: RefCell<Option<PathBuf>>,
    /// 写句柄落的物理编码（`create` 取后端配置；`open(Write)` 取选中的那个世代的后缀）。
    compression: Cell<JsonlCompression>,
    /// 已落盘的事件数（下一批追加的 `seq` 起点；含撕裂帧恢复出来、已重写回盘上的记录）。
    written: Cell<u64>,
    /// 已接收但还没落盘的事件（写失败时留在这里，等下一次显式 flush / close 重试）。
    pending: RefCell<Vec<Rc<SessionEvent>>>,
    /// 写前要截到的偏移（撕裂尾 / 撕裂帧的起点）；落第一批前消费。
    torn_truncate_to: Cell<Option<u64>>,
    /// 从撕裂帧 flush 点恢复出的完整记录：截断之后要重新写回盘上；落第一批前消费。
    recovered_tail: RefCell<Option<Vec<SessionEvent>>>,
    /// 失败闩：写失败之后（恢复之前）live 路由不再自动重试，等显式 flush / close 来重试。
    latched: Cell<bool>,
    /// 首次失败点已经 warn 过（每会话一次，§11）。
    warned: Cell<bool>,
    /// 物化已经发布（`hard_link` 成功）但**会话目录的 fsync 还没成**（minor m6）：
    /// 下一次写 / flush / close 先补这次目录 fsync。
    dir_sync_pending: Cell<bool>,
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
            .field("written", &self.written.get())
            .field("pending", &self.pending.borrow().len())
            .field("latched", &self.latched.get())
            .finish()
    }
}

impl JsonlSessionHandle {
    /// 由初始状态装出一个句柄（三处构造共用）。
    fn assemble(state: Rc<BackendState>, seed: HandleSeed) -> Rc<Self> {
        Rc::new(Self {
            state,
            id: seed.id,
            header: seed.header,
            access: seed.access,
            inherited_event_count: seed.inherited_event_count,
            events: RefCell::new(seed.events),
            lease: RefCell::new(seed.lease),
            materialized: Cell::new(seed.materialized),
            closed: Cell::new(false),
            path: RefCell::new(seed.path),
            compression: Cell::new(seed.compression),
            written: Cell::new(seed.written),
            pending: RefCell::new(Vec::new()),
            torn_truncate_to: Cell::new(seed.torn_truncate_to),
            recovered_tail: RefCell::new(seed.recovered_tail),
            latched: Cell::new(false),
            warned: Cell::new(false),
            dir_sync_pending: Cell::new(false),
        })
    }

    /// 已关闭的句柄上做任何操作（`close` 自身不查）→ `session.persistence_closed`。
    fn assert_open(&self, operation: &str) -> Result<(), DshError> {
        if self.closed.get() {
            return Err(persistence_closed(&self.id, operation));
        }
        Ok(())
    }

    /// 记一条 info（没挂 logger 就什么也不记）。
    fn info(&self, message: String) {
        if let Some(logger) = self.state.logger() {
            logger.info(message);
        }
    }

    /// 记一条 warn（没挂 logger 就什么也不记）。
    fn warn(&self, message: String) {
        if let Some(logger) = self.state.logger() {
            logger.warn(message);
        }
    }

    /// 当前世代产物的路径（`None` = 还没物化、且连规范路径都算不出来 —— 只发生在畸形 header 上）。
    ///
    /// 落盘 / 同步这种「必须有路径」的调用走 [`JsonlSessionHandle::materialized_path`]；
    /// 日志文案走 [`JsonlSessionHandle::artifact_path_text`]（算不出来写 `<unknown>`，不写空路径，m5）。
    fn artifact_path(&self) -> Option<PathBuf> {
        if let Some(path) = self.path.borrow().clone() {
            return Some(path);
        }
        // 还没物化：按配置的编码算规范路径（只用于日志文案；落盘不走它）。
        crate::session_persistence_jsonl::layout::current_log_path(
            &self.state.root,
            self.header.cwd.as_deref(),
            &self.id,
            self.compression.get(),
        )
        .ok()
    }

    /// 日志文案里的产物路径（算不出来写 `<unknown>`）。
    fn artifact_path_text(&self) -> String {
        self.artifact_path().map_or_else(
            || "<unknown>".to_string(),
            |path| path.display().to_string(),
        )
    }

    /// 已物化句柄的产物路径（物化时一定记过路径；没记就是记账不自洽，按 IO 失败报出来而不是 panic）。
    fn materialized_path(&self) -> Result<PathBuf, DshError> {
        self.path.borrow().clone().ok_or_else(|| {
            DshError::new(
                ErrorCode::PersistenceIo,
                format!(
                    "session \"{}\": a materialized handle has no artifact path (the session directory was never recorded)",
                    self.id
                ),
            )
        })
    }

    /// 补上一次没做成的会话目录 fsync（minor m6）：物化已发布、目录项还没落成持久时的重试入口。
    fn settle_dir_sync(&self, path: &Path) -> Result<(), DshError> {
        if !self.dir_sync_pending.get() {
            return Ok(());
        }
        let Some(dir) = path.parent() else {
            return Err(DshError::new(
                ErrorCode::PersistenceIo,
                format!(
                    "session \"{}\" artifact \"{}\" has no parent directory to fsync",
                    self.id,
                    path.display()
                ),
            ));
        };
        self.state.store.sync(dir)?;
        self.dir_sync_pending.set(false);
        Ok(())
    }

    /// 写句柄先拿会话目录的独占写锁（`open(Write)` 已经拿过；`create` 到首次写才拿，§5.9）。
    fn ensure_lease(&self) -> Result<(), DshError> {
        if self.lease.borrow().is_some() {
            return Ok(());
        }
        let dir = session_dir(&self.state.root, self.header.cwd.as_deref(), &self.id)?;
        let lease = SessionWriteLease::acquire(&*self.state.store, &dir, &self.id)?;
        *self.lease.borrow_mut() = Some(lease);
        Ok(())
    }

    /// 读当前世代（读句柄用：别的句柄 / 别的进程可能已经写进去了）。
    ///
    /// 会话不在盘上又是 pending → 0 条事件（创建未物化）；都不是 → `session.persistence_not_found`。
    fn rescan(&self) -> Result<Vec<Rc<SessionEvent>>, DshError> {
        let state = &self.state;
        let Some(located) =
            surface::locate_session(&*state.store, &state.root, &self.id, state.compression)?
        else {
            if state.is_pending(&self.id) {
                return Ok(Vec::new());
            }
            return Err(persistence_not_found(&self.id, &state.root));
        };
        let selection = located.require_current(&self.id, &state.root, state.compression)?;
        let loaded = state.read_log(&selection)?;
        Ok(loaded.events.into_iter().map(Rc::new).collect())
    }

    /// 把一批事件接进 `pending`：已落盘 / 已在队里的前缀**幂等跳过**，其余必须从 `written + pending` 起连续。
    ///
    /// 幂等跳过是给 live 路由与数据层 flush 撞在一起时用的（两边可能都送同一批：`session/event` 的监听
    /// 已经把事件写进句柄，数据层的 flush 又按 `stored_count` 送一遍 —— 上游 TS 的注释也承认这一点）。
    fn accept(&self, events: &[Rc<SessionEvent>]) -> Result<(), DshError> {
        let start = {
            let pending = self.pending.borrow();
            self.written.get() + pending.len() as u64
        };
        let mut next = start;
        for (index, event) in events.iter().enumerate() {
            let seq = event.seq.get();
            if seq < start {
                continue;
            }
            if seq != next {
                return Err(append_seq_mismatch(&self.id, index, next, seq));
            }
            next += 1;
        }
        let fresh: Vec<Rc<SessionEvent>> = events
            .iter()
            .filter(|event| event.seq.get() >= start)
            .cloned()
            .collect();
        if fresh.is_empty() {
            return Ok(());
        }
        self.pending.borrow_mut().extend(fresh.iter().cloned());
        self.events.borrow_mut().extend(fresh);
        Ok(())
    }

    /// 物化（首次落盘）：取锁 → `write::materialize`（逐级 mkdir + 各级目录 fsync + 临时文件 + 发布）→
    /// 记路径 / 物化标记 / 游标 → 最后 fsync 会话目录（M3 / m6）。
    ///
    /// 三档结果（`MaterializeOutcome`）：全成；已发布但会话目录 fsync 失败（记 `dir_sync_pending`，
    /// 下一次写 / flush / close 先补这一次 fsync）；没发布就失败（一切原样，等重试）。
    fn materialize_session(&self, plain: &[SessionEvent]) -> MaterializeOutcome {
        let state = &self.state;
        let compression = self.compression.get();
        // 先取锁（失败即没落任何字节）。
        if let Err(error) = self.ensure_lease() {
            return MaterializeOutcome::Failed(error);
        }
        let path = match write::materialize(
            &*state.store,
            &state.root,
            &self.header,
            plain,
            compression,
        ) {
            Ok(path) => path,
            Err(error) => return MaterializeOutcome::Failed(error),
        };
        // 已发布：路径 / 物化标记 / 游标立刻记上 —— 之后的重试不会再走物化分支，也不会撞
        // `hard_link` 的「已存在」（minor m6）。
        self.path.replace(Some(path.clone()));
        self.materialized.set(true);
        state.mark_materialized(&self.id);
        self.written.set(self.written.get() + plain.len() as u64);
        self.info(format!(
            "session \"{}\": materialized ({} events, {}); {}",
            self.id,
            plain.len(),
            encoding_name(compression),
            path.display()
        ));
        // 最后一步：会话目录 fsync（新 link 的目录项在此之前不算持久）。失败 = 已发布但未持久。
        let synced = match path.parent() {
            Some(dir) => state.store.sync(dir),
            None => Err(DshError::new(
                ErrorCode::PersistenceIo,
                format!(
                    "session \"{}\" artifact \"{}\" has no parent directory to fsync",
                    self.id,
                    path.display()
                ),
            )),
        };
        match synced {
            Ok(()) => MaterializeOutcome::Done,
            Err(error) => {
                self.dir_sync_pending.set(true);
                MaterializeOutcome::PublishedButUnsynced(error)
            }
        }
    }

    /// 落一批事件（写入前先补目录 fsync / 消费撕裂尾与撕裂帧恢复的尾巴），失败回滚到写入前的文件长度。
    ///
    /// `Err` 里的 `consumed` 决定这一批要不要放回 pending 重试（M1 / m6 的记账口径）：
    /// 物化已发布但目录 fsync 失败时，批次内容其实已经落盘，**不能**放回去重写一遍。
    fn persist_contiguous(&self, batch: &[Rc<SessionEvent>]) -> Result<(), PersistFailure> {
        let state = &self.state;
        let compression = self.compression.get();
        // 落盘的快照按值取（上游 materializeAppendBatch 同义：之后内存里再改不影响已发起的写）。
        let plain: Vec<SessionEvent> = batch.iter().map(|event| (**event).clone()).collect();
        // 追加失败后回滚也失败时的那条 warn 走句柄的日志门面（没挂 logger 就只挂 context）。
        let logger = state.logger();
        if !self.materialized.get() {
            return match self.materialize_session(&plain) {
                MaterializeOutcome::Done => Ok(()),
                MaterializeOutcome::PublishedButUnsynced(error) => Err(PersistFailure {
                    error,
                    consumed: true,
                }),
                MaterializeOutcome::Failed(error) => Err(PersistFailure {
                    error,
                    consumed: false,
                }),
            };
        }
        let path = match self.materialized_path() {
            Ok(path) => path,
            Err(error) => {
                return Err(PersistFailure {
                    error,
                    consumed: false,
                })
            }
        };
        let outcome: Result<(), DshError> = (|| {
            // 上一次物化发布之后没成的会话目录 fsync：追加之前先补上（目录项不持久就等于没发布）。
            self.settle_dir_sync(&path)?;
            if let Some(offset) = self.torn_truncate_to.get() {
                let before = state.store.size(&path)?.unwrap_or(offset);
                state.store.truncate(&path, offset)?;
                state.store.sync(&path)?;
                self.torn_truncate_to.set(None);
                self.info(format!(
                    "session \"{}\": truncated {} bytes at {}",
                    self.id,
                    before.saturating_sub(offset),
                    offset
                ));
            }
            // 撕裂帧恢复出的记录：**写成功之后才清**（M1）。失败时它们仍留在句柄里，
            // 下一次重试照原样重写 —— 提前清掉会让 `written` 已经算过的记录永远不在盘上，
            // 之后追加的 seq ≥ N 就断档了（上游 storage.ts 也是「每步落地后才清状态」）。
            let recovered: Option<Vec<SessionEvent>> = self.recovered_tail.borrow().clone();
            if let Some(tail) = recovered {
                if !tail.is_empty() {
                    write::append_batch(&*state.store, logger.as_ref(), &path, compression, &tail)?;
                    self.info(format!(
                        "session \"{}\": recovered {} records from a torn {} frame",
                        self.id,
                        tail.len(),
                        encoding_name(compression)
                    ));
                }
                self.recovered_tail.replace(None);
            }
            write::append_batch(&*state.store, logger.as_ref(), &path, compression, &plain)?;
            Ok(())
        })();
        match outcome {
            Ok(()) => {
                self.written.set(self.written.get() + batch.len() as u64);
                Ok(())
            }
            Err(error) => Err(PersistFailure {
                error,
                consumed: false,
            }),
        }
    }

    /// 排空 `pending`：每批一写；写开始前观察取消；失败把批次放回队首（已落盘的除外）、置失败闩、
    /// 上抛（不回滚已写的）。
    fn drain(&self, cancel: Option<&CancelToken>, operation: &str) -> Result<(), DshError> {
        loop {
            if self.pending.borrow().is_empty() {
                break;
            }
            check_cancel(cancel, operation, &self.id)?;
            let batch: Vec<Rc<SessionEvent>> = {
                let mut pending = self.pending.borrow_mut();
                pending.drain(..).collect()
            };
            if let Err(failure) = self.persist_contiguous(&batch) {
                if !failure.consumed {
                    // 这批还没落盘：放回队首，下一次重试照原样再写。
                    let tail: Vec<Rc<SessionEvent>> = {
                        let mut pending = self.pending.borrow_mut();
                        pending.drain(..).collect()
                    };
                    let mut restored = batch;
                    restored.extend(tail);
                    *self.pending.borrow_mut() = restored;
                }
                self.latched.set(true);
                return Err(failure.error);
            }
        }
        self.latched.set(false);
        Ok(())
    }

    /// live 写失败的那条 warn（每会话只 warn 一次「首次失败点」，§11）。
    fn warn_live_failure(&self, seq: u64, error: &DshError) {
        if self.warned.replace(true) {
            return;
        }
        let buffered = self.pending.borrow().len();
        let path = self.artifact_path_text();
        self.warn(format!(
            "session \"{}\": live write failed at seq {seq}: {error} (buffered: {buffered}, path {path})",
            self.id
        ));
    }

    /// 显式 flush 重试失败的那条 warn（每次都记：调用方看得到还在失败）。
    fn warn_flush_failure(&self, error: &DshError) {
        let (seq, buffered) = {
            let pending = self.pending.borrow();
            (
                pending
                    .first()
                    .map_or(self.written.get(), |event| event.seq.get()),
                pending.len(),
            )
        };
        let path = self.artifact_path_text();
        self.warn(format!(
            "session \"{}\": flush retry failed at seq {seq}: {error} (buffered: {buffered}, path {path})",
            self.id
        ));
    }

    /// live 路由的入队（`session/event` 监听调它）：收事件 → 没闩就立刻尝试落盘（不 fsync）；
    /// 失败留事件、置闩、warn 一次，之后等显式 flush / close 重试。
    pub(crate) fn enqueue_live(&self, event: &Rc<SessionEvent>) {
        if self.closed.get() || self.access != SessionAccess::Write {
            return;
        }
        if let Err(error) = self.accept(std::slice::from_ref(event)) {
            let seq = event.seq.get();
            self.latched.set(true);
            self.warn_live_failure(seq, &error);
            return;
        }
        if self.latched.get() {
            // 失败闩：缓冲留到下一次显式排空（不自动重试，免得每次事件都撞同一个错）。
            return;
        }
        if let Err(error) = self.drain(None, "append") {
            let seq = self
                .pending
                .borrow()
                .first()
                .map_or(event.seq.get(), |first| first.seq.get());
            self.warn_live_failure(seq, &error);
        }
    }

    /// `append` 的本体（`create` 的 fork 路径也走它）：接进 pending → 写开始前观察取消 → 排空。
    fn append_inner(
        &self,
        events: Vec<Rc<SessionEvent>>,
        cancel: Option<&CancelToken>,
    ) -> Result<(), DshError> {
        self.assert_open("append")?;
        if self.access != SessionAccess::Write {
            return Err(read_only(&self.id, "append"));
        }
        if events.is_empty() {
            check_cancel(cancel, "append", &self.id)?;
            return Ok(());
        }
        // 先接进 pending（顺序不对直接拒，一个字节都不碰）→ 写开始前观察取消 → 排空。
        self.accept(&events)?;
        self.drain(cancel, "append")
    }

    /// fork 前等这个写句柄把**已接受**事件落盘（TS `settleWriter` = 等写队列 settles 再 `flush`）：
    /// 直接走 `flush_inner` —— 排空 + fsync（空会话的 flush 还会物化 header 行，与 TS 的 flush 同义）。
    /// 失败照上抛（调用方拿不到半份前缀去建子会话）；`flush_inner` 的失败会置失败闩并按 §11 记一条
    /// warn（与显式 `flush` 的后果同款：事件留在缓冲里，下一次显式 flush / close 重试）。
    fn settle_writer(&self) -> Result<(), DshError> {
        self.flush_inner(None)
    }

    /// `flush` 的本体（服务级屏障也走它）：排空 + fsync；空会话的 flush 物化 header 行 / 帧。
    ///
    /// 显式 flush 的**任何**失败（排空 / 会话目录 fsync / 文件 fsync / 物化）都按 §11 记一条 warn
    /// 再上抛（minor m1：之前只有排空失败 warn，store.sync 失败是静默的）。
    fn flush_inner(&self, cancel: Option<&CancelToken>) -> Result<(), DshError> {
        self.assert_open("flush")?;
        if self.access != SessionAccess::Write {
            return Err(read_only(&self.id, "flush"));
        }
        check_cancel(cancel, "flush", &self.id)?;
        if let Err(error) = self.drain(cancel, "flush") {
            self.warn_flush_failure(&error);
            return Err(error);
        }
        if self.materialized.get() {
            let synced = self.materialized_path().and_then(|path| {
                self.settle_dir_sync(&path)?;
                self.state.store.sync(&path)
            });
            if let Err(error) = synced {
                self.latched.set(true);
                self.warn_flush_failure(&error);
                return Err(error);
            }
            self.latched.set(false);
            return Ok(());
        }
        // 还没物化、也没有待写事件：显式 flush 也要让这个空会话「活过这个进程」（上游 persistHeader）。
        match self.materialize_session(&[]) {
            MaterializeOutcome::Done => Ok(()),
            MaterializeOutcome::PublishedButUnsynced(error) => {
                self.latched.set(true);
                self.warn_flush_failure(&error);
                Err(error)
            }
            MaterializeOutcome::Failed(error) => {
                self.latched.set(true);
                self.warn_flush_failure(&error);
                Err(error)
            }
        }
    }

    /// `close` 的本体（幂等、不可取消）：排空 + fsync + 放锁 + 掉记账。
    ///
    /// §6.4 是「close 先 flush 再关句柄」；minor m2：`session/disposed` 走这里，不能只排空就放锁 ——
    /// 排空之后补一次文件 fsync（物化过才有）。失败记下、仍继续放锁与掉记账。
    fn close_sync(&self) -> Result<(), DshError> {
        if self.closed.get() {
            return Ok(());
        }
        let mut failure: Option<DshError> = None;
        if self.access == SessionAccess::Write {
            match self.drain(None, "close") {
                Err(error) => failure = Some(error),
                Ok(()) => {
                    if self.materialized.get() {
                        let synced = self.materialized_path().and_then(|path| {
                            self.settle_dir_sync(&path)?;
                            self.state.store.sync(&path)
                        });
                        if let Err(error) = synced {
                            self.latched.set(true);
                            failure = Some(error);
                        }
                    }
                }
            }
        }
        self.closed.set(true);
        if let Some(mut lease) = self.lease.borrow_mut().take() {
            lease.release();
        }
        if self.access == SessionAccess::Write {
            self.state.release_handle(self, self.materialized.get());
        } else {
            // 读句柄也要从活跃句柄表里摘掉（minor m3）。
            self.state.forget_open_handle(self);
        }
        match failure {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

impl Drop for JsonlSessionHandle {
    /// 句柄被丢掉（没走 `close`）：进程内记账不能留残渣 —— 掉写方名额、放锁、清 pending。
    ///
    /// 语义是「进程退 / 句柄丢」：不排空（缓冲里的内存事件随句柄一起丢），与崩溃同口径。
    fn drop(&mut self) {
        if self.closed.get() {
            return;
        }
        self.closed.set(true);
        if let Some(mut lease) = self.lease.borrow_mut().take() {
            lease.release();
        }
        if self.access == SessionAccess::Write {
            self.state.release_handle(self, self.materialized.get());
        } else {
            self.state.forget_open_handle(self);
        }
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
        events: Vec<Rc<SessionEvent>>,
        cancel: Option<&CancelToken>,
    ) -> LocalBoxFuture<'static, Result<(), DshError>> {
        let outcome = self.append_inner(events, cancel);
        Box::pin(async move { outcome })
    }

    fn flush(&self, cancel: Option<&CancelToken>) -> LocalBoxFuture<'static, Result<(), DshError>> {
        let outcome = self.flush_inner(cancel);
        Box::pin(async move { outcome })
    }

    fn close(&self) -> LocalBoxFuture<'static, Result<(), DshError>> {
        let outcome = self.close_sync();
        Box::pin(async move { outcome })
    }
}
