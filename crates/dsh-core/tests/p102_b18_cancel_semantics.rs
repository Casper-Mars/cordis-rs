//! P1-02 / T5 · P102-B18：取消语义（方案 §6.1 / §7.2 第 4 步 / AC9）——**已取消 → 一次存储访问都不发生**
//! （create / open / stat / list / reserve_deletion 的 spy 断言）、`append` 的取消在**写开始前**观察且
//! **不回滚已写**（文件仍是上次成功写的前缀）、事件留在 pending、`flush` 的取消同样不碰存储、
//! reason 原样传播（消息 + context）、`list` 在每个目录边界复查取消；「等写句柄可取消 + 迟到句柄被关」
//! （spy 断言 `close` 被调）。

mod support;

use std::rc::Rc;

use dsh_core::cancel::{CancelReason, CancelToken};
use dsh_core::error::ErrorCode;
use dsh_core::session::SessionLogOffset;
use dsh_core::session_data::{OpenMode, SessionDataOpenOptions, SessionDataService};
use dsh_core::session_persistence::{
    SessionAccess, SessionPersistence, SessionPersistenceCreateOptions,
    SessionPersistenceOpenOptions,
};
use dsh_core::session_persistence_jsonl::layout::JsonlCompression;
use dsh_core::session_persistence_jsonl::{JsonlConfig, JsonlFileStore, JsonlSessionPersistence};
use support::expect_error;
use support::jsonl::{expect_refused, temp_root, write_stored_session};
use support::p102::fixed_header;
use support::persistence::FakeHandle;
use support::runtime::block_on;
use support::t5::{line_count, LateWriterPersistence, T5Store};
use support::user_event;

/// 后端面的取消：已取消不碰存储 / 追加取消不回滚 / flush 取消 / list 的逐目录复查。
#[test]
fn p102_b18_cancel_semantics() {
    let root = temp_root("b18");
    let store = Rc::new(T5Store::new());
    let backend = JsonlSessionPersistence::with_store(
        JsonlConfig::new(&root).with_compression(JsonlCompression::None),
        Rc::clone(&store) as Rc<dyn JsonlFileStore>,
    );

    // ---- 已取消的 create：一次存储访问都没有 ----
    let stopped = CancelToken::new();
    stopped.cancel(CancelReason::Caller);
    let created = fixed_header("s-cancel-create", Some("/work/demo"), false);
    let refused = block_on(backend.create(
        created,
        SessionPersistenceCreateOptions {
            cancel: Some(stopped.clone()),
            ..SessionPersistenceCreateOptions::default()
        },
    ));
    let error = match refused {
        Ok(_) => panic!("a cancelled create must refuse"),
        Err(error) => error,
    };
    expect_error(
        &error,
        ErrorCode::Cancelled,
        &[
            "s-cancel-create",
            "create was not started",
            "reason: caller",
            "no storage access",
        ],
    );
    let context = error
        .context()
        .expect("the cancel reason travels in context");
    assert!(
        context.message().contains("cancel reason: caller"),
        "context carries the reason: {}",
        context.message()
    );
    assert_eq!(store.total(), 0, "a cancelled create touches no storage");

    // ---- 已取消的 open / stat / list / reserve_deletion：同样一个字节都不碰 ----
    let header = fixed_header("s-cancel", Some("/work/demo"), false);
    let path = write_stored_session(
        &root,
        &header,
        &[user_event(0, "m-0", "hello")],
        JsonlCompression::None,
    );
    let id = header.id.clone();
    store.clear();
    let unloading = CancelToken::new();
    unloading.cancel(CancelReason::Unload);
    expect_refused(
        block_on(backend.open(
            &id,
            SessionAccess::Read,
            SessionPersistenceOpenOptions {
                cancel: Some(unloading.clone()),
            },
        )),
        ErrorCode::Cancelled,
        &["s-cancel", "open was not started", "reason: unload"],
    );
    expect_refused(
        block_on(backend.open(
            &id,
            SessionAccess::Write,
            SessionPersistenceOpenOptions {
                cancel: Some(unloading.clone()),
            },
        )),
        ErrorCode::Cancelled,
        &["s-cancel", "open was not started", "reason: unload"],
    );
    let error = block_on(backend.stat(&id, Some(&unloading))).expect_err("cancelled stat");
    expect_error(
        &error,
        ErrorCode::Cancelled,
        &["s-cancel", "stat was not started", "reason: unload"],
    );
    let error = block_on(backend.list(Some(&unloading))).expect_err("cancelled list");
    expect_error(
        &error,
        ErrorCode::Cancelled,
        &[
            "the cancelled operation was not started",
            "cancel token was already triggered",
            "reason: unload",
            "no storage access was made",
        ],
    );
    let error = match block_on(backend.reserve_deletion(&id, Some(&unloading))) {
        Ok(_) => panic!("a cancelled reserve_deletion must refuse"),
        Err(error) => error,
    };
    expect_error(
        &error,
        ErrorCode::Cancelled,
        &[
            "s-cancel",
            "reserve_deletion was not started",
            "reason: unload",
        ],
    );
    assert_eq!(
        store.total(),
        0,
        "cancelled open / stat / list / reserve_deletion touch no storage"
    );

    // ---- append 的取消在写开始前观察：不回滚已写、事件留在 pending ----
    let handle = block_on(backend.open(
        &id,
        SessionAccess::Write,
        SessionPersistenceOpenOptions::default(),
    ))
    .expect("open(Write)");
    block_on(handle.append(
        vec![support::persistence::user_message_event(1, "second")],
        None,
    ))
    .expect("append one event");
    assert_eq!(line_count(&path), 3, "header + 2 committed events");
    let prefix = std::fs::read(&path).expect("read the artifact");
    let stop = CancelToken::new();
    stop.cancel(CancelReason::Other("user pressed stop".to_string()));
    let error = block_on(handle.append(
        vec![support::persistence::user_message_event(2, "third")],
        Some(&stop),
    ))
    .expect_err("a cancelled append refuses");
    expect_error(
        &error,
        ErrorCode::Cancelled,
        &["s-cancel", "append was not started", "user pressed stop"],
    );
    assert_eq!(
        std::fs::read(&path).expect("read the artifact"),
        prefix,
        "a cancelled append leaves the last successfully written prefix intact (no rollback)"
    );
    // 被取消的 append 没丢：事件留在 pending，下一次（未取消的）flush 把它写下去。
    let pending_read = block_on(handle.read(SessionLogOffset::new(0), None, None)).expect("read");
    assert_eq!(pending_read.len(), 3, "the cancelled event stays buffered");
    let error = block_on(handle.flush(Some(&stop))).expect_err("a cancelled flush refuses");
    expect_error(
        &error,
        ErrorCode::Cancelled,
        &["s-cancel", "flush was not started", "user pressed stop"],
    );
    assert_eq!(
        std::fs::read(&path).expect("read the artifact"),
        prefix,
        "a cancelled flush writes nothing"
    );
    block_on(handle.flush(None)).expect("an uncancelled flush retries the buffered event");
    assert_eq!(line_count(&path), 4, "header + 3 events after the retry");
    block_on(handle.close()).expect("close");

    // ---- list 的取消：每个目录边界复查（不在入口查一次就扫完整个根） ----
    let list_root = temp_root("b18-list");
    let list_store = Rc::new(T5Store::new());
    let list_backend = JsonlSessionPersistence::with_store(
        JsonlConfig::new(&list_root).with_compression(JsonlCompression::None),
        Rc::clone(&list_store) as Rc<dyn JsonlFileStore>,
    );
    for name in ["s-list-a", "s-list-b"] {
        let stored = fixed_header(name, Some("/work/demo"), false);
        write_stored_session(
            &list_root,
            &stored,
            &[user_event(0, "m-0", "hello")],
            JsonlCompression::None,
        );
    }
    let boundary = CancelToken::new();
    list_store.cancel_on_list_dir(boundary.clone());
    let error = block_on(list_backend.list(Some(&boundary)))
        .expect_err("the list stops at the next directory boundary");
    expect_error(
        &error,
        ErrorCode::Cancelled,
        &["cancel token was already triggered"],
    );
    assert_eq!(
        list_store.count("list_dir"),
        1,
        "cancellation is re-checked at every directory boundary (the scan stops after the first)"
    );

    std::fs::remove_dir_all(&root).expect("clean the temp root");
    std::fs::remove_dir_all(&list_root).expect("clean the temp root");
}

/// 「等写句柄可取消 + 迟到句柄被关」（spy 断言 `close` 被调）。
#[test]
fn p102_b18_waiting_writer_cancel_closes_late_handle() {
    let token = CancelToken::new();
    let header = support::persistence::test_header("s-late");
    let handle = FakeHandle::new(
        header.clone(),
        SessionLogOffset::new(0),
        SessionAccess::Write,
        Vec::new(),
    );
    let spy = LateWriterPersistence::new(Rc::clone(&handle), token.clone());
    let service = SessionDataService::new().with_persistence(spy.clone());
    let error = block_on(service.open_with_options(
        &header.id,
        SessionDataOpenOptions {
            mode: OpenMode::Write,
            cancel: Some(token.clone()),
        },
    ))
    .expect_err("the open is cancelled while waiting for the write handle");
    expect_error(
        &error,
        ErrorCode::Cancelled,
        &["s-late", "open was not started", "reason: caller"],
    );
    assert_eq!(
        spy.open_calls(),
        1,
        "the backend was asked for the handle once"
    );
    assert_eq!(
        handle.close_calls(),
        1,
        "the late-arriving write handle is closed (no leaked write ownership)"
    );
}
