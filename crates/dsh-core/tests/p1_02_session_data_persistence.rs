//! P1-02 / T1：`session_data` 的加性改造（方案 §6.4）——`with_persistence` 之后 `create` / `open` 走后端，
//! 没装后端时 `open` 仍拒 `session.data_unavailable`（P1-01 的断言不回归），选项原样转手。

mod support;

use std::path::Path;
use std::rc::Rc;

use dsh_core::cancel::{CancelReason, CancelToken};
use dsh_core::error::ErrorCode;
use dsh_core::session::{build_session_header, SessionHeaderMeta, SessionId, SessionLogOffset};
use dsh_core::session_data::{
    OpenMode, SessionDataCreateOptions, SessionDataOpenOptions, SessionDataService,
};
use dsh_core::session_persistence::{errors, ParentSource, SessionAccess};
use support::expect_error;
use support::persistence::{
    test_header, user_message_event, CreateCall, FakeHandle, OpenCall, SpyPersistence,
};
use support::runtime::block_on;

fn id(value: &str) -> SessionId {
    SessionId::new(value).expect("session id")
}

/// `with_persistence` 之后 `open(Write)` 走后端：spy 记下 `(id, write, 无取消)`、句柄被读回成数据。
#[test]
fn p1_02_with_persistence_open_routes_to_backend() {
    let spy = Rc::new(SpyPersistence::new());
    let header = test_header("s-open");
    let events = vec![
        user_message_event(0, "hello"),
        user_message_event(1, "again"),
    ];
    let handle = FakeHandle::new(
        header.clone(),
        SessionLogOffset::new(0),
        SessionAccess::Write,
        events,
    );
    spy.answer_open_with(handle.clone());
    let service = SessionDataService::new().with_persistence(spy.clone());
    let data = block_on(service.open(&header.id, OpenMode::Write))
        .expect("open goes to the persistence backend");
    assert_eq!(
        spy.open_calls(),
        vec![OpenCall {
            id: "s-open".to_string(),
            access: "write",
            cancel: false,
        }],
        "open asks the backend once with the write access"
    );
    assert_eq!(
        handle.read_calls(),
        vec![(0, None)],
        "the handle is the authority: open reads it back from offset 0"
    );
    assert_eq!(data.header(), &header, "data carries the backend header");
    assert_eq!(data.seq().get(), 2, "data carries the backend events");
    let read_back = block_on(data.read_events(None, None)).expect("read back");
    assert_eq!(read_back.len(), 2);
    assert_eq!(read_back[1].seq.get(), 1);
}

/// `open(Read)` 造只读数据（`append` 回 `session.data_readonly`），访问模式按 `read` 传给后端。
#[test]
fn p1_02_with_persistence_open_read_is_readonly() {
    let spy = Rc::new(SpyPersistence::new());
    let header = test_header("s-read");
    let handle = FakeHandle::new(
        header.clone(),
        SessionLogOffset::new(0),
        SessionAccess::Read,
        vec![user_message_event(0, "hello")],
    );
    spy.answer_open_with(handle);
    let service = SessionDataService::new().with_persistence(spy.clone());
    let data = block_on(
        service.open_with_options(&header.id, SessionDataOpenOptions::new(OpenMode::Read)),
    )
    .expect("read open goes to the persistence backend");
    assert_eq!(
        spy.open_calls(),
        vec![OpenCall {
            id: "s-read".to_string(),
            access: "read",
            cancel: false,
        }]
    );
    assert_eq!(
        block_on(data.read_events(None, None))
            .expect("read back")
            .len(),
        1
    );
    let err = data
        .append(&[user_message_event(1, "nope")])
        .expect_err("a read-opened session refuses writes");
    expect_error(&err, ErrorCode::DataReadonly, &["s-read", "read-only"]);
}

/// `with_persistence` 之后 `create` 走后端：spy 记下一次 `create`（选项全空），句柄被读回成数据。
#[test]
fn p1_02_with_persistence_create_routes_to_backend() {
    let spy = Rc::new(SpyPersistence::new());
    let header = test_header("s-create");
    let handle = FakeHandle::new(
        header.clone(),
        SessionLogOffset::new(0),
        SessionAccess::Write,
        Vec::new(),
    );
    spy.answer_create_with(handle.clone());
    let service = SessionDataService::new().with_persistence(spy.clone());
    let data =
        block_on(service.create(&header.id, None)).expect("create goes to the persistence backend");
    assert_eq!(
        spy.create_calls(),
        vec![CreateCall {
            id: "s-create".to_string(),
            cancel: false,
            inherited_event_count: None,
            parent_source: None,
        }]
    );
    assert_eq!(handle.read_calls(), vec![(0, None)]);
    assert_eq!(data.header().id.as_str(), "s-create");
    assert_eq!(data.seq().get(), 0);
}

/// `create` 的选项（取消 / 继承计数 / `parentSource`）转手给后端（§6.4 的 fork 条款）：
/// 带 `parentSource` 时数据层先读父的前 `endSeq` 条（只读句柄）并把 `continuation` 补齐/校验好，
/// 再把校验过的继承计数与 `parentSource` 交给 `persistence.create`。
#[test]
fn p1_02_create_options_pass_through_to_backend() {
    let spy = Rc::new(SpyPersistence::new());
    let meta = SessionHeaderMeta {
        parent_session: Some(id("s-parent")),
        is_seeded: true,
        ..SessionHeaderMeta::default()
    };
    let child_header = build_session_header(&id("s-child"), &meta).expect("child header");
    let handle = FakeHandle::new(
        child_header.clone(),
        SessionLogOffset::new(1),
        SessionAccess::Write,
        vec![user_message_event(0, "inherited")],
    );
    let parent_handle = FakeHandle::new(
        test_header("s-parent"),
        SessionLogOffset::new(0),
        SessionAccess::Read,
        vec![user_message_event(0, "inherited")],
    );
    spy.answer_open_with(parent_handle.clone());
    spy.answer_create_with(handle.clone());
    let service = SessionDataService::new().with_persistence(spy.clone());
    let token = CancelToken::new();
    // 切点 = 1，contination 为空：数据层按 TS `appendInheritedSeedMarker` 在末位补一个继承标记。
    let parent = ParentSource {
        session_id: id("s-parent"),
        end_seq: SessionLogOffset::new(1),
        continuation: Vec::new(),
    };
    let data = block_on(service.create_with_options(
        &child_header.id,
        Some(meta),
        SessionDataCreateOptions {
            cancel: Some(token),
            inherited_event_count: Some(SessionLogOffset::new(1)),
            parent_source: Some(parent),
        },
    ))
    .expect("create with options goes to the persistence backend");
    assert_eq!(
        spy.open_calls(),
        vec![OpenCall {
            id: "s-parent".to_string(),
            access: "read",
            cancel: true,
        }],
        "the data layer reads the parent prefix with a read handle (cancel forwarded) before create"
    );
    assert_eq!(
        parent_handle.read_calls(),
        vec![(0, None)],
        "the parent prefix is read from offset 0"
    );
    assert_eq!(parent_handle.close_calls(), 1, "the read handle is closed");
    assert_eq!(
        spy.create_calls(),
        vec![CreateCall {
            id: "s-child".to_string(),
            cancel: true,
            inherited_event_count: Some(1),
            parent_source: Some("s-parent".to_string()),
        }],
        "every create option is handed to the backend unchanged"
    );
    assert_eq!(data.header(), &child_header);
    assert_eq!(
        data.inherited_event_count(),
        SessionLogOffset::new(1),
        "the inherited count comes from the handle"
    );
    assert_eq!(data.seq().get(), 1, "the inherited prefix is read back");
}

/// 后端错误原样上抛（`open` / `create` 两个方向）。
#[test]
fn p1_02_backend_errors_propagate() {
    let spy = Rc::new(SpyPersistence::new());
    let service = SessionDataService::new().with_persistence(spy.clone());
    let gone = id("s-gone");
    spy.fail_open(errors::persistence_not_found(
        &gone,
        Path::new("/var/lib/dsh/sessions"),
    ));
    let err = block_on(service.open(&gone, OpenMode::Read)).expect_err("backend errors propagate");
    expect_error(
        &err,
        ErrorCode::PersistenceNotFound,
        &[
            "s-gone",
            "/var/lib/dsh/sessions",
            "canonical generation file",
        ],
    );
    assert_eq!(spy.open_calls().len(), 1);
    let taken = id("s-taken");
    spy.fail_create(errors::persistence_owned_in_process(&taken));
    let err = block_on(service.create(&taken, None)).expect_err("backend errors propagate");
    expect_error(
        &err,
        ErrorCode::PersistenceOwned,
        &["s-taken", "in-process write handle"],
    );
    assert_eq!(spy.create_calls().len(), 1);
}

/// 没装后端时 `open` 仍拒 `session.data_unavailable`（P1-01 的断言不回归），`create` 照旧可用。
#[test]
fn p1_02_without_persistence_open_still_unavailable() {
    let service = SessionDataService::new();
    let memory = id("s-memory");
    let err =
        block_on(service.open(&memory, OpenMode::Write)).expect_err("memory provider has no open");
    expect_error(
        &err,
        ErrorCode::DataUnavailable,
        &["s-memory", "open", "write", "P1-02"],
    );
    let err =
        block_on(service.open(&memory, OpenMode::Read)).expect_err("memory provider has no open");
    expect_error(
        &err,
        ErrorCode::DataUnavailable,
        &["s-memory", "open", "read", "P1-02"],
    );
    let data = block_on(service.create(&memory, None)).expect("memory create still works");
    assert_eq!(data.header().id, memory);
    assert_eq!(data.seq().get(), 0);
}

/// 没装后端时，`create` 的跨会话选项（`parentSource` / 继承计数）不静默丢：回 `session.data_unavailable`。
#[test]
fn p1_02_memory_create_refuses_cross_session_options() {
    let service = SessionDataService::new();
    let child = id("s-memory-fork");
    let err = block_on(service.create_with_options(
        &child,
        None,
        SessionDataCreateOptions {
            parent_source: Some(ParentSource {
                session_id: id("s-parent"),
                end_seq: SessionLogOffset::new(2),
                continuation: Vec::new(),
            }),
            ..SessionDataCreateOptions::default()
        },
    ))
    .expect_err("the in-memory provider has no inherited prefix");
    expect_error(
        &err,
        ErrorCode::DataUnavailable,
        &["s-memory-fork", "parentSource", "P1-02"],
    );
    let err = block_on(service.create_with_options(
        &child,
        None,
        SessionDataCreateOptions {
            inherited_event_count: Some(SessionLogOffset::new(0)),
            ..SessionDataCreateOptions::default()
        },
    ))
    .expect_err("the in-memory provider starts empty");
    expect_error(
        &err,
        ErrorCode::DataUnavailable,
        &["s-memory-fork", "inherited event count", "P1-02"],
    );
}

/// 取消检查在任何存储访问之前：没装后端 + 已取消的令牌 → 先回 `session.cancelled`。
#[test]
fn p1_02_cancel_is_checked_before_anything_else() {
    let service = SessionDataService::new();
    let token = CancelToken::new();
    token.cancel(CancelReason::Unload);
    let err = block_on(service.open_with_options(
        &id("s-memory"),
        SessionDataOpenOptions {
            mode: OpenMode::Read,
            cancel: Some(token),
        },
    ))
    .expect_err("a cancelled open refuses before any other check");
    expect_error(
        &err,
        ErrorCode::Cancelled,
        &["s-memory", "open was not started", "reason: unload"],
    );
}
