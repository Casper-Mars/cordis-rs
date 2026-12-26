//! P1-02 / T5 的夹具：把「JSONL 持久化 + 持久 SessionData + session-store」三件套装进一个 Context、
//! 一个能记调用 / 注入失败的 `JsonlFileStore` 替身，以及写面的小辅助（工具调用事件、行数 / 帧数）。

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use cordis_core::{Context, Fiber};
use dsh_core::cancel::CancelToken;
use dsh_core::error::{DshError, ErrorCode};
use dsh_core::session::{
    AssistantMessageEvent, CoreEvent, EventInput, EventPayload, ToolCallEvent,
};
use dsh_core::session_data::{SessionDataService, SESSION_DATA};
use dsh_core::session_data_persisted::PersistedSessionDataPlugin;
use dsh_core::session_persistence::errors;
use dsh_core::session_persistence::SessionPersistence;
use dsh_core::session_persistence_jsonl::layout::JsonlCompression;
use dsh_core::session_persistence_jsonl::{
    JsonlConfig, JsonlFileStore, JsonlSessionPersistence, JsonlSessionPersistencePlugin, LockGuard,
    StdJsonlFileStore,
};
use dsh_core::session_store::{SessionsPlugin, SessionsService, SESSIONS};
use dsh_core::values::{ContentBlock, ToolCallBlock, ToolCallId};
use serde_json::Value;

use super::runtime::{append_input, block_on, user_input};
use super::{assistant_data, envelope};

/// 装好的三件套：`ctx.sessionData`（带后端）+ `ctx.sessions` + JSONL 持久化（提供 `sessionPersistence`）。
pub struct JsonlStack {
    /// 根上下文（插件都在它下面）。
    pub root: Context,
    /// `ctx.sessionData`（装了 JSONL 后端）。
    pub data: Rc<SessionDataService>,
    /// `ctx.sessions`。
    pub sessions: Rc<SessionsService>,
    /// JSONL 后端本体（用例直接看笔数 / 句柄表）。
    pub backend: Rc<JsonlSessionPersistence>,
    /// session-data-persisted 插件的 fiber。
    pub data_fiber: Fiber,
    /// session-store 插件的 fiber。
    pub sessions_fiber: Fiber,
    /// session-persistence-jsonl 插件的 fiber（卸载时先摘监听再关句柄）。
    pub jsonl_fiber: Fiber,
}

impl JsonlStack {
    /// 卸下三件套（顺序：先 JSONL（摘监听 + 关句柄）→ session-store → session-data）。
    pub fn unload(self) {
        block_on(self.jsonl_fiber.dispose());
        block_on(self.sessions_fiber.dispose());
        block_on(self.data_fiber.dispose());
    }
}

/// 在一个新 `Context::root()` 上装三件套（缺省 `std::fs` store）。
pub fn mount_jsonl(root_dir: &Path, compression: JsonlCompression) -> JsonlStack {
    mount_jsonl_with_store(root_dir, compression, None)
}

/// 在一个新 `Context::root()` 上装三件套，注入一个 `JsonlFileStore` 替身。
pub fn mount_jsonl_with_store(
    root_dir: &Path,
    compression: JsonlCompression,
    store: Option<Rc<dyn JsonlFileStore>>,
) -> JsonlStack {
    mount_jsonl_in(Context::root(), root_dir, compression, store)
}

/// 在给定 `Context` 上装三件套（重启用例要显式重建 Context 时用它）。
pub fn mount_jsonl_in(
    root: Context,
    root_dir: &Path,
    compression: JsonlCompression,
    store: Option<Rc<dyn JsonlFileStore>>,
) -> JsonlStack {
    let config = JsonlConfig::new(root_dir).with_compression(compression);
    let plugin = match store {
        Some(store) => JsonlSessionPersistencePlugin::with_store(config, store),
        None => JsonlSessionPersistencePlugin::new(config),
    };
    let backend = plugin.backend();
    let persistence: Rc<dyn SessionPersistence> = Rc::clone(&backend) as Rc<dyn SessionPersistence>;
    let data_fiber = root
        .plugin(PersistedSessionDataPlugin::new(persistence), Value::Null)
        .expect("mount session-data-persisted");
    block_on(data_fiber.await_settled()).expect("session-data-persisted active");
    let data = root.get(&SESSION_DATA).expect("sessionData service");
    let sessions_fiber = root
        .plugin(SessionsPlugin, Value::Null)
        .expect("mount session-store");
    block_on(sessions_fiber.await_settled()).expect("session-store active");
    let sessions = root.get(&SESSIONS).expect("sessions service");
    let jsonl_fiber = root
        .plugin(plugin, Value::Null)
        .expect("mount session-persistence-jsonl");
    block_on(jsonl_fiber.await_settled()).expect("session-persistence-jsonl active");
    JsonlStack {
        root,
        data,
        sessions,
        backend,
        data_fiber,
        sessions_fiber,
        jsonl_fiber,
    }
}

/// 能记调用、能注入失败、能在列目录时触发取消的 `JsonlFileStore`（其余全部转给 `StdJsonlFileStore`）。
#[derive(Default)]
pub struct T5Store {
    inner: StdJsonlFileStore,
    /// 按调用顺序记下来的操作名（`read` / `append` / `sync` / `list_dir` / ...）。
    calls: RefCell<Vec<&'static str>>,
    /// `append` 注入失败（写路径的「写失败 → 回滚 / 失败闩」）。
    fail_append: Cell<bool>,
    /// `truncate` 注入失败（写失败之后的回滚也失败：原错仍是主错、回滚挂 context + 一条 warn）。
    fail_truncate: Cell<bool>,
    /// `sync` 注入失败（flush 的 fsync 失败）。
    fail_sync: Cell<bool>,
    /// 只让第 `nth` 次 `sync` 失败一次（m6 的「物化已发布、会话目录 fsync 失败」）。
    fail_sync_at: Cell<Option<usize>>,
    /// `sync` 被调了几次（从 1 起数）。
    sync_calls: Cell<usize>,
    /// `list_dir` 每调一次就触发这个令牌（`list` 的逐目录取消复查）。
    cancel_on_list_dir: RefCell<Option<CancelToken>>,
    fail_list_dir_after: Cell<Option<usize>>,
}

impl T5Store {
    /// 空替身（不注入任何失败）。
    pub fn new() -> Self {
        Self::default()
    }

    fn record(&self, name: &'static str) {
        self.calls.borrow_mut().push(name);
    }

    /// 某个操作被调了几次。
    pub fn count(&self, name: &str) -> usize {
        self.calls
            .borrow()
            .iter()
            .filter(|call| **call == name)
            .count()
    }

    /// 所有调用的总数。
    pub fn total(&self) -> usize {
        self.calls.borrow().len()
    }

    /// 清空调用记录。
    pub fn clear(&self) {
        self.calls.borrow_mut().clear();
    }

    /// 打开 / 关掉 `append` 的失败注入。
    pub fn set_fail_append(&self, fail: bool) {
        self.fail_append.set(fail);
    }

    /// 打开 / 关掉 `truncate` 的失败注入（回滚失败那一档）。
    pub fn set_fail_truncate(&self, fail: bool) {
        self.fail_truncate.set(fail);
    }

    /// 打开 / 关掉 `sync` 的失败注入。
    pub fn set_fail_sync(&self, fail: bool) {
        self.fail_sync.set(fail);
    }

    /// 只让第 `nth` 次 `sync` 失败一次（之后照常）—— 物化已发布、会话目录 fsync 失败的那一档。
    pub fn fail_sync_at(&self, nth: usize) {
        self.fail_sync_at.set(Some(nth));
    }

    /// 下一次（以及之后每一次）`list_dir` 都触发这个令牌（测「列目录的每个边界复查取消」）。
    pub fn cancel_on_list_dir(&self, token: CancelToken) {
        *self.cancel_on_list_dir.borrow_mut() = Some(token);
    }
}

fn injected(operation: &str, path: &Path) -> DshError {
    errors::persistence_io(operation, path, "injected store failure")
}

impl JsonlFileStore for T5Store {
    fn read(&self, path: &Path) -> Result<Vec<u8>, DshError> {
        self.record("read");
        self.inner.read(path)
    }

    fn write_all(&self, path: &Path, bytes: &[u8]) -> Result<(), DshError> {
        self.record("write_all");
        self.inner.write_all(path, bytes)
    }

    fn append(&self, path: &Path, bytes: &[u8]) -> Result<(), DshError> {
        self.record("append");
        if self.fail_append.get() {
            return Err(injected("append", path));
        }
        self.inner.append(path, bytes)
    }

    fn truncate(&self, path: &Path, len: u64) -> Result<(), DshError> {
        self.record("truncate");
        if self.fail_truncate.get() {
            return Err(injected("truncate", path));
        }
        self.inner.truncate(path, len)
    }

    fn sync(&self, path: &Path) -> Result<(), DshError> {
        self.record("sync");
        let nth = self.sync_calls.get() + 1;
        self.sync_calls.set(nth);
        if self.fail_sync_at.get() == Some(nth) {
            self.fail_sync_at.set(None);
            return Err(injected("fsync", path));
        }
        if self.fail_sync.get() {
            return Err(injected("fsync", path));
        }
        self.inner.sync(path)
    }

    fn mkdir_all(&self, path: &Path) -> Result<(), DshError> {
        self.record("mkdir_all");
        self.inner.mkdir_all(path)
    }

    fn list_dir(&self, path: &Path) -> Result<Vec<PathBuf>, DshError> {
        self.record("list_dir");
        if let Some(token) = self.cancel_on_list_dir.borrow().clone() {
            token.cancel(dsh_core::cancel::CancelReason::Caller);
        }
        self.inner.list_dir(path)
    }

    fn is_dir(&self, path: &Path) -> Result<bool, DshError> {
        self.record("is_dir");
        self.inner.is_dir(path)
    }

    fn size(&self, path: &Path) -> Result<Option<u64>, DshError> {
        self.record("size");
        self.inner.size(path)
    }

    fn hard_link(&self, from: &Path, to: &Path) -> Result<(), DshError> {
        self.record("hard_link");
        self.inner.hard_link(from, to)
    }

    fn rename(&self, from: &Path, to: &Path) -> Result<(), DshError> {
        self.record("rename");
        self.inner.rename(from, to)
    }

    fn remove_file(&self, path: &Path) -> Result<(), DshError> {
        self.record("remove_file");
        self.inner.remove_file(path)
    }

    fn remove_dir_all(&self, path: &Path) -> Result<(), DshError> {
        self.record("remove_dir_all");
        self.inner.remove_dir_all(path)
    }

    fn open_lock(&self, path: &Path) -> Result<LockGuard, DshError> {
        self.record("open_lock");
        self.inner.open_lock(path)
    }

    fn identity(
        &self,
        path: &Path,
    ) -> Result<Option<dsh_core::session_persistence_jsonl::FileIdentity>, DshError> {
        self.record("identity");
        self.inner.identity(path)
    }
}

/// 一条 `assistant/message`（带一个 `tool-call` 内容块）的追加输入：模型广告了一个工具调用。
pub fn assistant_tool_call_input(
    turn: u64,
    step: u64,
    id: &str,
    call_id: &str,
    name: &str,
    arguments: &str,
) -> EventInput {
    let mut message = super::runtime::assistant_message(id, "");
    message.content = vec![ContentBlock::ToolCall(ToolCallBlock {
        id: ToolCallId::new(call_id).expect("tool call id"),
        name: name.to_string(),
        arguments: arguments.to_string(),
        extra: Default::default(),
    })];
    append_input(EventPayload::Core(CoreEvent::AssistantMessage(
        AssistantMessageEvent {
            turn,
            step,
            message,
            stream: Vec::new(),
            usage: None,
            interrupted: None,
            extra: Default::default(),
        },
    )))
}

/// 一条 `tool/call` 的日志输入（记下「这个调用开始了」）。
pub fn tool_call_input(
    turn: u64,
    step: u64,
    call_id: &str,
    name: &str,
    arguments: &str,
) -> EventInput {
    super::runtime::log_input(EventPayload::Core(CoreEvent::ToolCall(ToolCallEvent {
        turn,
        step,
        call_id: ToolCallId::new(call_id).expect("tool call id"),
        name: name.to_string(),
        arguments: arguments.to_string(),
        extra: Default::default(),
    })))
}

/// 一条不透明载荷的日志输入（`approval/*` 这类非核心事件）。
pub fn opaque_log_input(type_name: &str, data: Value) -> EventInput {
    super::runtime::log_input(EventPayload::Opaque {
        type_name: type_name.to_string(),
        data,
    })
}

/// 一条 `user/message` 的追加输入（转手给 runtime 的同名函数）。
pub fn user_message_input(id: &str, text: &str) -> EventInput {
    user_input(id, text)
}

/// 一条 `assistant/message`（纯文本）的追加输入。
pub fn assistant_text_input(id: &str, text: &str) -> EventInput {
    super::runtime::assistant_input(id, text)
}

/// 不压缩档文件的行数（每行一个换行）。
pub fn line_count(path: &Path) -> usize {
    std::fs::read(path)
        .expect("read the session artifact")
        .iter()
        .filter(|byte| **byte == b'\n')
        .count()
}

/// zstd 档文件的帧数（结构扫描：magic + 描述符 + 块头 + 校验和）。
pub fn frame_count(path: &Path) -> usize {
    let bytes = std::fs::read(path).expect("read the session artifact");
    let scan = dsh_core::session_persistence_jsonl::zstd::scan_zstd_frames(&bytes)
        .expect("a well-formed zstd frame sequence");
    assert!(scan.torn_start.is_none(), "no torn frame in a flushed log");
    scan.frames.len()
}

/// 一个会话当前世代产物的路径（按 `header.cwd` 与编码算）。
pub fn artifact_path(
    root: &Path,
    header: &dsh_core::session::SessionHeader,
    compression: JsonlCompression,
) -> PathBuf {
    dsh_core::session_persistence_jsonl::layout::current_log_path(
        root,
        header.cwd.as_deref(),
        &header.id,
        compression,
    )
    .expect("current log path")
}

/// 一条 `user/message` 事件的信封（写盘字节夹具用）。
pub fn user_envelope(seq: u64, id: &str, text: &str) -> Value {
    super::user_event(seq, id, text)
}

/// 一个 `assistant/message` 信封（带 `tool-call` 块；写盘字节夹具用）。
pub fn assistant_tool_call_envelope(
    seq: u64,
    turn: u64,
    step: u64,
    id: &str,
    call_id: &str,
) -> Value {
    let mut data = assistant_data(turn, step, id, "");
    data["message"]["content"] = serde_json::json!([{
        "type": "tool-call",
        "id": call_id,
        "name": "probe",
        "arguments": "{}",
    }]);
    super::append_event("assistant/message", seq, data)
}

/// 一个 `tool/call` 信封（写盘字节夹具用）。
pub fn tool_call_envelope(seq: u64, turn: u64, step: u64, call_id: &str) -> Value {
    envelope(
        "tool/call",
        seq,
        serde_json::json!({
            "turn": turn,
            "step": step,
            "callId": call_id,
            "name": "probe",
            "arguments": "{}",
        }),
    )
}

/// 一个 `tool/result` 信封（写盘字节夹具用）。
pub fn tool_result_envelope(seq: u64, turn: u64, step: u64, id: &str, call_id: &str) -> Value {
    super::append_event(
        "tool/result",
        seq,
        serde_json::json!({
            "turn": turn,
            "step": step,
            "message": {
                "id": id,
                "role": "tool",
                "content": [{ "type": "text", "text": "ok" }],
                "source": { "kind": "tool", "callId": call_id },
                "toolCallId": call_id,
            },
        }),
    )
}

/// 「等写句柄」的接缝替身：`open` 的第一次 poll 触发取消令牌并回 Pending，下一次 poll 才把句柄交出来
/// （迟到的写句柄）—— 用例断言它被 `close` 掉（不泄漏写所有权，AC9）。
pub struct LateWriterPersistence {
    handle: Rc<dyn dsh_core::session_persistence::SessionHandle>,
    token: CancelToken,
    open_calls: RefCell<usize>,
}

impl LateWriterPersistence {
    /// 造一个替身：`handle` 是迟到的那一个写句柄，`token` 在等它期间被触发。
    pub fn new(handle: Rc<super::persistence::FakeHandle>, token: CancelToken) -> Rc<Self> {
        Rc::new(Self {
            handle: handle as Rc<dyn dsh_core::session_persistence::SessionHandle>,
            token,
            open_calls: RefCell::new(0),
        })
    }

    /// `open` 被调了几次。
    pub fn open_calls(&self) -> usize {
        *self.open_calls.borrow()
    }
}

/// 一次「迟到才交句柄」的 open future。
struct LateOpen {
    handle: Option<Rc<dyn dsh_core::session_persistence::SessionHandle>>,
    token: CancelToken,
    polled: bool,
}

impl std::future::Future for LateOpen {
    type Output = Result<Rc<dyn dsh_core::session_persistence::SessionHandle>, DshError>;

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        if self.polled {
            let handle = self
                .handle
                .take()
                .expect("the late handle is handed over exactly once");
            return std::task::Poll::Ready(Ok(handle));
        }
        // 第一次 poll：调用方在等写句柄期间取消（下一次 poll 才把句柄交出去）。
        self.polled = true;
        self.token.cancel(dsh_core::cancel::CancelReason::Caller);
        cx.waker().wake_by_ref();
        std::task::Poll::Pending
    }
}

impl dsh_core::session_persistence::SessionPersistence for LateWriterPersistence {
    fn create(
        &self,
        _header: dsh_core::session::SessionHeader,
        _options: dsh_core::session_persistence::SessionPersistenceCreateOptions,
    ) -> cordis_core::LocalBoxFuture<
        'static,
        Result<Rc<dyn dsh_core::session_persistence::SessionHandle>, DshError>,
    > {
        Box::pin(async {
            Err(DshError::new(
                ErrorCode::DataUnavailable,
                "late-writer spy: create is not exercised",
            ))
        })
    }

    fn open(
        &self,
        _id: &dsh_core::session::SessionId,
        _access: dsh_core::session_persistence::SessionAccess,
        _options: dsh_core::session_persistence::SessionPersistenceOpenOptions,
    ) -> cordis_core::LocalBoxFuture<
        'static,
        Result<Rc<dyn dsh_core::session_persistence::SessionHandle>, DshError>,
    > {
        *self.open_calls.borrow_mut() += 1;
        Box::pin(LateOpen {
            handle: Some(Rc::clone(&self.handle)),
            token: self.token.clone(),
            polled: false,
        })
    }

    fn flush(
        &self,
        _cancel: Option<&CancelToken>,
    ) -> cordis_core::LocalBoxFuture<'static, Result<(), DshError>> {
        Box::pin(async { Ok(()) })
    }

    fn stat(
        &self,
        _id: &dsh_core::session::SessionId,
        _cancel: Option<&CancelToken>,
    ) -> cordis_core::LocalBoxFuture<
        'static,
        Result<Option<dsh_core::session_persistence::SessionPersistenceSnapshot>, DshError>,
    > {
        Box::pin(async { Ok(None) })
    }

    fn list(
        &self,
        _cancel: Option<&CancelToken>,
    ) -> cordis_core::LocalBoxFuture<
        'static,
        Result<Vec<dsh_core::session_persistence::SessionPersistenceSnapshot>, DshError>,
    > {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn capabilities(&self) -> dsh_core::session_persistence::SessionPersistenceCapabilities {
        dsh_core::session_persistence::SessionPersistenceCapabilities { delete: true }
    }

    fn reserve_deletion(
        &self,
        _id: &dsh_core::session::SessionId,
        _cancel: Option<&CancelToken>,
    ) -> cordis_core::LocalBoxFuture<
        'static,
        Result<Rc<dyn dsh_core::session_persistence::SessionDeletionReservation>, DshError>,
    > {
        Box::pin(async {
            Err(DshError::new(
                ErrorCode::DataUnavailable,
                "late-writer spy: reserve_deletion is not exercised",
            ))
        })
    }
}

/// `turn/start` 的日志输入（turn 从 1 起，关系账本如此要求）。
pub fn turn_start_input(turn: u64) -> EventInput {
    super::runtime::log_input(super::runtime::turn_start_payload(turn))
}

/// `turn/end`（completed）的日志输入。
pub fn turn_end_input(turn: u64) -> EventInput {
    super::runtime::log_input(super::runtime::turn_end_payload(turn))
}

/// `step/start` 的日志输入。
pub fn step_start_input(turn: u64, step: u64) -> EventInput {
    super::runtime::log_input(super::runtime::step_start_payload(turn, step))
}

/// `step/end` 的日志输入。
pub fn step_end_input(turn: u64, step: u64) -> EventInput {
    super::runtime::log_input(super::runtime::step_end_payload(turn, step))
}

/// 指定 turn / step 的 `tool/result` 追加输入（`runtime::tool_result_input` 固定 turn 0 step 1）。
pub fn tool_result_input_at(
    turn: u64,
    step: u64,
    id: &str,
    call_id: &str,
    text: &str,
) -> EventInput {
    append_input(EventPayload::Core(CoreEvent::ToolResult(
        dsh_core::session::ToolResultEvent {
            turn,
            step,
            message: super::runtime::tool_result_message(id, call_id, false, text),
            error: None,
            meta: None,
            extra: Default::default(),
        },
    )))
}

/// 一条带 `ignorable: true` 的插件记录信封（句柄级 append / 写盘字节夹具用）。
pub fn ignorable_envelope(type_name: &str, seq: u64, data: Value) -> Value {
    let mut value = envelope(type_name, seq, data);
    value["ignorable"] = serde_json::json!(true);
    value
}
