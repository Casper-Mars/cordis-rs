//! P1-02-AC9（取消半边）：方案 §6.1 / §8 I8 / §7.2 ——**已取消 → 一次存储访问都不发生**（spy 断言）；
//! **等写句柄可取消 + 迟到句柄被关掉**（spy 断言 `close` 被调）；**取消不回滚已写的字节**（文件仍是
//! 上次成功写的前缀）；reason 原样传播。

mod support;

use std::rc::Rc;

use dsh_core::cancel::{CancelReason, CancelToken};
use dsh_core::error::ErrorCode;
use dsh_core::session::{
    ConstructionMode, SessionHeaderMeta, SessionId, SessionLogOffset, UnixMillis,
};
use dsh_core::session_data::{OpenMode, SessionDataOpenOptions, SessionDataService};
use dsh_core::session_persistence::{
    SessionAccess, SessionPersistence, SessionPersistenceCreateOptions,
    SessionPersistenceOpenOptions,
};
use dsh_core::session_persistence_jsonl::layout::JsonlCompression;
use dsh_core::session_persistence_jsonl::{JsonlConfig, JsonlSessionPersistence};
use support::expect_error;
use support::jsonl::{expect_refused, log_path, temp_root, write_stored_session};
use support::p102::fixed_header;
use support::persistence::{test_header, user_message_event, FakeHandle, SpyPersistence};
use support::runtime::{block_on, user_input};
use support::t5::{line_count, mount_jsonl, LateWriterPersistence};
use support::user_event;

/// P1-02-AC9（取消半边）的具名用例：已取消不碰存储（spy 未被调）；等写句柄可取消 + 迟到句柄被关闭；
/// 取消不回滚已写的字节（§8 I8）。四个场景各是一段，按顺序跑（各自独立的临时根 / 替身）。
#[test]
fn p1_02_ac9_cancel_semantics() {
    cancelled_data_ops_touch_no_storage();
    waiting_writer_cancel_closes_late_handle();
    cancel_does_not_roll_back_written_bytes();
    cancelled_backend_reads_touch_no_storage();
}
fn meta() -> SessionHeaderMeta {
    SessionHeaderMeta {
        cwd: Some("/work/demo".to_string()),
        created_at: Some(UnixMillis::new(support::TIME)),
        ..SessionHeaderMeta::default()
    }
}

/// 已取消的 create / open 在数据层就拒：spy 后端一次都没被调（不碰存储）；reason 进消息与 context。
fn cancelled_data_ops_touch_no_storage() {
    let spy = Rc::new(SpyPersistence::new());
    let service = SessionDataService::new().with_persistence(spy.clone());
    let header = test_header("s-ac9-spy");
    let token = CancelToken::new();
    token.cancel(CancelReason::Unload);
    let error = match block_on(service.create_with_options(
        &header.id,
        None,
        dsh_core::session_data::SessionDataCreateOptions {
            cancel: Some(token.clone()),
            ..dsh_core::session_data::SessionDataCreateOptions::default()
        },
    )) {
        Ok(_) => panic!("a cancelled create must refuse"),
        Err(error) => error,
    };
    expect_error(
        &error,
        ErrorCode::Cancelled,
        &["s-ac9-spy", "create was not started", "reason: unload"],
    );
    let error = match block_on(service.open_with_options(
        &header.id,
        SessionDataOpenOptions {
            mode: OpenMode::Write,
            cancel: Some(token.clone()),
        },
    )) {
        Ok(_) => panic!("a cancelled open must refuse"),
        Err(error) => error,
    };
    expect_error(
        &error,
        ErrorCode::Cancelled,
        &["s-ac9-spy", "open was not started", "reason: unload"],
    );
    assert_eq!(
        spy.total_calls(),
        0,
        "a cancelled create / open makes no storage access (the spy backend is never called)"
    );
}

/// 等写句柄可取消 + 迟到句柄被关掉：spy 后端把句柄迟到地交出来 → 它被 `close` 掉。
fn waiting_writer_cancel_closes_late_handle() {
    let token = CancelToken::new();
    let header = test_header("s-ac9-late");
    let handle = FakeHandle::new(
        header.clone(),
        SessionLogOffset::new(0),
        SessionAccess::Write,
        Vec::new(),
    );
    let spy = LateWriterPersistence::new(Rc::clone(&handle), token.clone());
    let service = SessionDataService::new().with_persistence(spy.clone());
    let error = match block_on(service.open_with_options(
        &header.id,
        SessionDataOpenOptions {
            mode: OpenMode::Write,
            cancel: Some(token),
        },
    )) {
        Ok(_) => panic!("the open must refuse when cancelled while waiting for the handle"),
        Err(error) => error,
    };
    expect_error(
        &error,
        ErrorCode::Cancelled,
        &["s-ac9-late", "open was not started", "reason: caller"],
    );
    assert_eq!(
        spy.open_calls(),
        1,
        "the backend was asked for the write handle once"
    );
    assert_eq!(
        handle.close_calls(),
        1,
        "the late-arriving write handle is closed (its write ownership is not leaked)"
    );
}

/// 取消**不回滚**已写的字节：已取消的 append 之后文件仍是上次成功写的前缀（§8 I8）。
fn cancel_does_not_roll_back_written_bytes() {
    // 走完整的装配（ctx.sessionData → 句柄绑定 → 后端的写句柄），再在句柄上取消。
    let root = temp_root("ac9-cancel");
    let stack = mount_jsonl(&root, JsonlCompression::None);
    let id = SessionId::new("s-ac9-write").expect("session id");
    let header = dsh_core::session::build_session_header(&id, &meta()).expect("header");
    let path = dsh_core::session_persistence_jsonl::layout::current_log_path(
        &root,
        header.cwd.as_deref(),
        &id,
        JsonlCompression::None,
    )
    .expect("current log path");
    let data = block_on(stack.data.create(&id, Some(meta()))).expect("create data");
    let session = stack
        .sessions
        .prepare(data.clone(), ConstructionMode::Create)
        .expect("prepare");
    let entered = stack.sessions.enter(session.clone()).expect("enter");
    stack.sessions.announce(&session).expect("announce");
    session
        .append(user_input("m-0", "committed"))
        .expect("append");
    block_on(stack.sessions.flush(&session)).expect("flush");
    assert_eq!(line_count(&path), 2, "header + the committed event");
    let committed = std::fs::read(&path).expect("read the artifact");

    // 句柄上的已取消 append：一个字节都不写，也不回滚已写的那一行。
    let handle = block_on(stack.backend.open(
        &id,
        SessionAccess::Read,
        SessionPersistenceOpenOptions::default(),
    ))
    .expect("open(Read) to check the log");
    let read = block_on(handle.read(SessionLogOffset::new(0), None, None)).expect("read");
    assert_eq!(
        read.len(),
        1,
        "one committed event before the cancelled append"
    );
    block_on(handle.close()).expect("close the reader");
    // 换一个写句柄（先放下数据层的写句柄，才能拿到后端的写打开）：
    entered.detach();
    block_on(data.close()).expect("close the data (releases the write handle)");
    let writer = block_on(stack.backend.open(
        &id,
        SessionAccess::Write,
        SessionPersistenceOpenOptions::default(),
    ))
    .expect("open(Write)");
    let stop = CancelToken::new();
    stop.cancel(CancelReason::Other("user stopped the turn".to_string()));
    let error = block_on(writer.append(vec![user_message_event(1, "cancelled")], Some(&stop)))
        .expect_err("the cancelled append refuses");
    expect_error(
        &error,
        ErrorCode::Cancelled,
        &[
            "s-ac9-write",
            "append was not started",
            "user stopped the turn",
        ],
    );
    assert_eq!(
        std::fs::read(&path).expect("read the artifact"),
        committed,
        "the artifact still holds the last successfully written prefix (cancelling never rolls back)"
    );
    let context = error
        .context()
        .expect("the cancel reason travels in context");
    assert!(
        context
            .message()
            .contains("cancel reason: other(user stopped the turn)"),
        "context carries the original reason: {}",
        context.message()
    );
    // 事件留在 pending：下一次未取消的 flush 把它写下去（取消不是丢弃）。
    block_on(writer.flush(None)).expect("flush after the cancel");
    assert_eq!(
        line_count(&path),
        3,
        "the buffered event reaches the artifact"
    );
    block_on(writer.close()).expect("close");

    stack.unload();
    std::fs::remove_dir_all(&root).expect("clean the temp root");
}

/// 后端面的取消：已取消的 stat / list 与 open 一样不碰存储（store 的调用计数为 0）。
fn cancelled_backend_reads_touch_no_storage() {
    let root = temp_root("ac9-backend");
    let header = fixed_header("s-ac9-backend", Some("/work/demo"), false);
    let path = write_stored_session(
        &root,
        &header,
        &[user_event(0, "m-0", "hello")],
        JsonlCompression::None,
    );
    let backend = JsonlSessionPersistence::new(
        JsonlConfig::new(&root).with_compression(JsonlCompression::None),
    );
    let token = CancelToken::new();
    token.cancel(CancelReason::Disposed);
    let error = block_on(backend.stat(&header.id, Some(&token))).expect_err("cancelled stat");
    expect_error(
        &error,
        ErrorCode::Cancelled,
        &["s-ac9-backend", "stat was not started", "reason: disposed"],
    );
    let error = block_on(backend.list(Some(&token))).expect_err("cancelled list");
    expect_error(
        &error,
        ErrorCode::Cancelled,
        &["cancel token was already triggered", "reason: disposed"],
    );
    expect_refused(
        block_on(backend.create(
            header,
            SessionPersistenceCreateOptions {
                cancel: Some(token.clone()),
                ..SessionPersistenceCreateOptions::default()
            },
        )),
        ErrorCode::Cancelled,
        &["s-ac9-backend", "create was not started"],
    );
    assert!(
        log_path(
            &root,
            &fixed_header("s-ac9-backend", Some("/work/demo"), false),
            JsonlCompression::None
        )
        .exists(),
        "the stored artifact is untouched by the refused calls"
    );
    assert_eq!(line_count(&path), 2, "header + the one stored event");
    std::fs::remove_dir_all(&root).expect("clean the temp root");
}
