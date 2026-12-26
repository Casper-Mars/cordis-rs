//! P1-02 / T1 的接缝替身：`SpyPersistence`（记下每一次 `create` / `open` 调用）与 `FakeHandle`
//! （给 `sessionData.open` / `create` 读回的句柄）。
//!
//! 替身只实现 [`SessionPersistence`] / [`SessionHandle`] 的接缝面——本卡没有任何后端实现，
//! 所以「已取消不碰存储」的 spy 断言打在接缝上（零调用 = 一次存储访问都没发生）。

use std::cell::RefCell;
use std::rc::Rc;

use cordis_core::LocalBoxFuture;
use dsh_core::cancel::CancelToken;
use dsh_core::error::{DshError, ErrorCode};
use dsh_core::session::{
    build_session_header, SessionEvent, SessionHeader, SessionHeaderMeta, SessionId,
    SessionLogOffset, UnixMillis,
};
use dsh_core::session_persistence::{
    SessionAccess, SessionDeletionReservation, SessionHandle, SessionPersistence,
    SessionPersistenceCapabilities, SessionPersistenceCreateOptions, SessionPersistenceOpenOptions,
    SessionPersistenceSnapshot,
};

use super::{parse, user_event};

/// 固定 `created_at` 的会话头（用例不依赖当前时间）。
pub fn test_header(id: &str) -> SessionHeader {
    let meta = SessionHeaderMeta {
        created_at: Some(UnixMillis::new(1_766_534_400_000)),
        ..SessionHeaderMeta::default()
    };
    build_session_header(&SessionId::new(id).expect("session id"), &meta).expect("header")
}

/// 一条 `user/message` 事件（`seq` 从 0 连续）。
pub fn user_message_event(seq: u64, text: &str) -> Rc<SessionEvent> {
    Rc::new(parse(
        &user_event(seq, &format!("m-{seq}"), text),
        seq as usize,
    ))
}

/// `create` 的一次调用记录（`postcard` 式快照：断言用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateCall {
    /// 会话 id。
    pub id: String,
    /// 是否带了取消令牌。
    pub cancel: bool,
    /// 继承前缀长度。
    pub inherited_event_count: Option<u64>,
    /// fork 的父会话 id。
    pub parent_source: Option<String>,
}

/// `open` 的一次调用记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCall {
    /// 会话 id。
    pub id: String,
    /// 访问模式（`"read"` / `"write"`）。
    pub access: &'static str,
    /// 是否带了取消令牌。
    pub cancel: bool,
}

/// 替身对下一次调用的回答（用完即取走）。
pub enum SpyResponse {
    /// 回一个句柄。
    Handle(Rc<dyn SessionHandle>),
    /// 回一个错误。
    Error(DshError),
}

/// `sessionPersistence` 的测试替身：记下每一次 `create` / `open`，可选地回句柄或错误。
#[derive(Default)]
pub struct SpyPersistence {
    create_calls: RefCell<Vec<CreateCall>>,
    open_calls: RefCell<Vec<OpenCall>>,
    flush_calls: RefCell<usize>,
    stat_calls: RefCell<usize>,
    list_calls: RefCell<usize>,
    reserve_calls: RefCell<usize>,
    create_response: RefCell<Option<SpyResponse>>,
    open_response: RefCell<Option<SpyResponse>>,
}

impl SpyPersistence {
    /// 空替身（还没有任何回答）。
    pub fn new() -> Self {
        Self::default()
    }

    /// `create` 下一次回这个句柄。
    pub fn answer_create_with(&self, handle: Rc<dyn SessionHandle>) {
        *self.create_response.borrow_mut() = Some(SpyResponse::Handle(handle));
    }

    /// `create` 下一次回这个错误。
    pub fn fail_create(&self, error: DshError) {
        *self.create_response.borrow_mut() = Some(SpyResponse::Error(error));
    }

    /// `open` 下一次回这个句柄。
    pub fn answer_open_with(&self, handle: Rc<dyn SessionHandle>) {
        *self.open_response.borrow_mut() = Some(SpyResponse::Handle(handle));
    }

    /// `open` 下一次回这个错误。
    pub fn fail_open(&self, error: DshError) {
        *self.open_response.borrow_mut() = Some(SpyResponse::Error(error));
    }

    /// 所有 `create` 调用的记录（按调用顺序）。
    pub fn create_calls(&self) -> Vec<CreateCall> {
        self.create_calls.borrow().clone()
    }

    /// 所有 `open` 调用的记录（按调用顺序）。
    pub fn open_calls(&self) -> Vec<OpenCall> {
        self.open_calls.borrow().clone()
    }

    /// 接缝上任何一次调用的总数（`flush` / `stat` / `list` / `reserve_deletion` 也计）。
    pub fn total_calls(&self) -> usize {
        self.create_calls.borrow().len()
            + self.open_calls.borrow().len()
            + *self.flush_calls.borrow()
            + *self.stat_calls.borrow()
            + *self.list_calls.borrow()
            + *self.reserve_calls.borrow()
    }

    fn take(response: &RefCell<Option<SpyResponse>>, what: &str) -> SpyResponse {
        response.borrow_mut().take().unwrap_or_else(|| {
            SpyResponse::Error(DshError::new(
                ErrorCode::PersistenceIo,
                format!("spy: no {what} response configured (the test must set one up first)"),
            ))
        })
    }
}

fn respond(response: SpyResponse) -> Result<Rc<dyn SessionHandle>, DshError> {
    match response {
        SpyResponse::Handle(handle) => Ok(handle),
        SpyResponse::Error(error) => Err(error),
    }
}

impl SessionPersistence for SpyPersistence {
    fn create(
        &self,
        header: SessionHeader,
        options: SessionPersistenceCreateOptions,
    ) -> LocalBoxFuture<'static, Result<Rc<dyn SessionHandle>, DshError>> {
        self.create_calls.borrow_mut().push(CreateCall {
            id: header.id.as_str().to_string(),
            cancel: options.cancel.is_some(),
            inherited_event_count: options.inherited_event_count.map(SessionLogOffset::get),
            parent_source: options
                .parent_source
                .map(|source| source.session_id.as_str().to_string()),
        });
        let response = SpyPersistence::take(&self.create_response, "create");
        Box::pin(async move { respond(response) })
    }

    fn open(
        &self,
        id: &SessionId,
        access: SessionAccess,
        options: SessionPersistenceOpenOptions,
    ) -> LocalBoxFuture<'static, Result<Rc<dyn SessionHandle>, DshError>> {
        self.open_calls.borrow_mut().push(OpenCall {
            id: id.as_str().to_string(),
            access: access.as_str(),
            cancel: options.cancel.is_some(),
        });
        let response = SpyPersistence::take(&self.open_response, "open");
        Box::pin(async move { respond(response) })
    }

    fn flush(
        &self,
        _cancel: Option<&CancelToken>,
    ) -> LocalBoxFuture<'static, Result<(), DshError>> {
        *self.flush_calls.borrow_mut() += 1;
        Box::pin(async { Ok(()) })
    }

    fn stat(
        &self,
        _id: &SessionId,
        _cancel: Option<&CancelToken>,
    ) -> LocalBoxFuture<'static, Result<Option<SessionPersistenceSnapshot>, DshError>> {
        *self.stat_calls.borrow_mut() += 1;
        Box::pin(async { Ok(None) })
    }

    fn list(
        &self,
        _cancel: Option<&CancelToken>,
    ) -> LocalBoxFuture<'static, Result<Vec<SessionPersistenceSnapshot>, DshError>> {
        *self.list_calls.borrow_mut() += 1;
        Box::pin(async { Ok(Vec::new()) })
    }

    fn capabilities(&self) -> SessionPersistenceCapabilities {
        SessionPersistenceCapabilities { delete: true }
    }

    fn reserve_deletion(
        &self,
        _id: &SessionId,
        _cancel: Option<&CancelToken>,
    ) -> LocalBoxFuture<'static, Result<Rc<dyn SessionDeletionReservation>, DshError>> {
        *self.reserve_calls.borrow_mut() += 1;
        Box::pin(async {
            Err(DshError::new(
                ErrorCode::DataUnavailable,
                "spy: reserve_deletion is not exercised",
            ))
        })
    }
}

/// 读回用替身句柄：header / 继承计数 / 事件数组 + 调用计数。
pub struct FakeHandle {
    header: SessionHeader,
    inherited_event_count: SessionLogOffset,
    access: SessionAccess,
    events: Vec<Rc<SessionEvent>>,
    read_calls: RefCell<Vec<(u64, Option<usize>)>>,
    close_calls: RefCell<usize>,
}

impl FakeHandle {
    /// 造一个替身句柄（事件按 `seq` 升序给）。
    pub fn new(
        header: SessionHeader,
        inherited_event_count: SessionLogOffset,
        access: SessionAccess,
        events: Vec<Rc<SessionEvent>>,
    ) -> Rc<Self> {
        Rc::new(Self {
            header,
            inherited_event_count,
            access,
            events,
            read_calls: RefCell::new(Vec::new()),
            close_calls: RefCell::new(0),
        })
    }

    /// 所有 `read` 调用的 `(offset, length)`。
    pub fn read_calls(&self) -> Vec<(u64, Option<usize>)> {
        self.read_calls.borrow().clone()
    }

    /// `close` 被调了几次。
    pub fn close_calls(&self) -> usize {
        *self.close_calls.borrow()
    }
}

impl SessionHandle for FakeHandle {
    fn id(&self) -> &SessionId {
        &self.header.id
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
        _cancel: Option<&CancelToken>,
    ) -> LocalBoxFuture<'static, Result<Vec<Rc<SessionEvent>>, DshError>> {
        self.read_calls.borrow_mut().push((offset.get(), length));
        let start = usize::try_from(offset.get()).unwrap_or(usize::MAX);
        let mut events: Vec<Rc<SessionEvent>> = self
            .events
            .get(start..)
            .map(|rest| rest.to_vec())
            .unwrap_or_default();
        if let Some(limit) = length {
            events.truncate(limit);
        }
        Box::pin(async move { Ok(events) })
    }

    fn append(
        &self,
        _events: Vec<Rc<SessionEvent>>,
        _cancel: Option<&CancelToken>,
    ) -> LocalBoxFuture<'static, Result<(), DshError>> {
        Box::pin(async { Ok(()) })
    }

    fn flush(
        &self,
        _cancel: Option<&CancelToken>,
    ) -> LocalBoxFuture<'static, Result<(), DshError>> {
        Box::pin(async { Ok(()) })
    }

    fn close(&self) -> LocalBoxFuture<'static, Result<(), DshError>> {
        *self.close_calls.borrow_mut() += 1;
        Box::pin(async { Ok(()) })
    }
}
