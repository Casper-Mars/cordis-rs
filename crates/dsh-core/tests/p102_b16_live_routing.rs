//! P1-02 / T5 · P102-B16：live 路由三监听（方案 §6.3 / §7.2 / §7.4）——`session/event` 逐事件 append（不
//! fsync）、`session/flush` 排空 + fsync（参与计数为 true）、`session/disposed` 排空 + close、卸载时先摘
//! 监听再关句柄；live 写失败：事件保留 + 每会话 warn 一次 + 失败闩（不再自动重试）→ 显式 flush 报
//! `persistence_io` → 恢复后成功。没有持久化监听时 `ctx.sessions.flush` 仍返回 false（P1-01 不回归）。

mod support;

use std::rc::Rc;

use dsh_core::error::ErrorCode;
use dsh_core::session::{
    build_session_header, ConstructionMode, SessionHeaderMeta, SessionId, SessionLogOffset,
    UnixMillis, SESSION_FORMAT_VERSION,
};
use dsh_core::session_persistence::{
    SessionAccess, SessionPersistence, SessionPersistenceOpenOptions,
};
use dsh_core::session_persistence_jsonl::layout::JsonlCompression;
use dsh_core::session_persistence_jsonl::JsonlFileStore;
use support::expect_error;
use support::runtime::{block_on, setup_store, user_input};
use support::t5::{artifact_path, line_count, mount_jsonl, mount_jsonl_with_store, T5Store};
use support::TIME;

/// 一份固定 `createdAt` / `cwd` 的会话头（用例不依赖当前时间）。
fn live_header_meta() -> SessionHeaderMeta {
    SessionHeaderMeta {
        cwd: Some("/work/demo".to_string()),
        created_at: Some(UnixMillis::new(TIME)),
        ..SessionHeaderMeta::default()
    }
}

/// 三监听 + 失败闩 + 卸载收尾。
#[test]
fn p102_b16_live_routing() {
    let root_dir = temp_root_dir("b16");
    let store = Rc::new(T5Store::new());
    let stack = mount_jsonl_with_store(
        &root_dir,
        JsonlCompression::None,
        Some(Rc::clone(&store) as Rc<dyn JsonlFileStore>),
    );
    let id = SessionId::new("s-live").expect("session id");
    let header = build_session_header(&id, &live_header_meta()).expect("header");
    let path = artifact_path(&root_dir, &header, JsonlCompression::None);

    let data = block_on(stack.data.create(&id, Some(live_header_meta())))
        .expect("create data through the persisted sessionData service");
    let session = stack
        .sessions
        .prepare(data, ConstructionMode::Create)
        .expect("prepare");
    let entered = stack.sessions.enter(session.clone()).expect("enter");
    stack.sessions.announce(&session).expect("announce");
    assert!(
        !path.exists(),
        "nothing is materialized before the first live event"
    );

    // ---- session/event：逐事件 append（首次物化取锁），不 fsync ----
    let syncs_before = store.count("sync");
    session
        .append(user_input("m-0", "hello"))
        .expect("append one live event");
    assert!(path.exists(), "the live route materialized the session");
    assert_eq!(line_count(&path), 2, "header line + 1 event line");
    assert_eq!(
        store.count("sync"),
        syncs_before + 5,
        "only the materialization fsyncs (its parent dirs, temp file and session dir); the routed append does not"
    );
    session
        .append(user_input("m-1", "again"))
        .expect("append a second live event");
    assert_eq!(line_count(&path), 3, "one more event line");
    assert_eq!(
        store.count("sync"),
        syncs_before + 5,
        "routed live appends do not fsync"
    );

    // ---- session/flush：排空 + fsync，参与计数为 true ----
    let participated = block_on(stack.sessions.flush(&session)).expect("flush");
    assert!(participated, "the persistence flush listener participates");
    assert_eq!(
        store.count("sync"),
        syncs_before + 6,
        "session/flush fsyncs"
    );

    // ---- live 写失败：事件保留 + warn 一次 + 失败闩 ----
    store.set_fail_append(true);
    session
        .append(user_input("m-2", "lost"))
        .expect("a failed live write does not fail the append (failure isolation)");
    session
        .append(user_input("m-3", "lost-again"))
        .expect("the next append succeeds too");
    assert_eq!(
        line_count(&path),
        3,
        "neither failed event reached the artifact"
    );
    let logs = stack.root.logger_service().history(100);
    let live_failures = logs
        .iter()
        .filter(|message| message.content.contains("live write failed at seq"))
        .count();
    assert_eq!(
        live_failures, 1,
        "the first failure point is warned once per session"
    );
    assert!(
        logs.iter()
            .any(|message| message.content.contains("buffered: 1")),
        "the warning reports the buffered count"
    );

    // ---- 失败闩：显式 flush 重试并上抛 persistence_io ----
    let error = block_on(stack.sessions.flush(&session)).expect_err("flush retries and reports");
    expect_error(&error, ErrorCode::PersistenceIo, &["append"]);
    assert_eq!(line_count(&path), 3, "the failed flush writes no bytes");
    let logs = stack.root.logger_service().history(100);
    assert!(
        logs.iter()
            .any(|message| message.content.contains("flush retry failed")),
        "a failed flush retry is logged"
    );

    // ---- 恢复：同一批事件重试成功，文件回到连续日志 ----
    store.set_fail_append(false);
    let participated = block_on(stack.sessions.flush(&session)).expect("flush after recovery");
    assert!(participated);
    assert_eq!(
        line_count(&path),
        5,
        "header + 4 event lines after recovery"
    );
    let reader = block_on(stack.backend.open(
        &id,
        SessionAccess::Read,
        SessionPersistenceOpenOptions::default(),
    ))
    .expect("open(Read)");
    let events = block_on(reader.read(SessionLogOffset::new(0), None, None)).expect("read");
    assert_eq!(
        events.len(),
        4,
        "every committed event reached the artifact once"
    );
    for (index, event) in events.iter().enumerate() {
        assert_eq!(event.seq.get(), index as u64);
    }
    block_on(reader.close()).expect("close the reader");

    // ---- session/disposed：排空 + fsync + close（写所有权放掉） ----
    assert!(stack.backend.has_writer(&id));
    let syncs_before_dispose = store.count("sync");
    entered.detach();
    assert!(
        !stack.backend.has_writer(&id),
        "session/disposed closes the write handle and drops the claim"
    );
    assert_eq!(
        store.count("sync"),
        syncs_before_dispose + 1,
        "session/disposed closes with a fsync (close = drain + fsync + release)"
    );
    assert_eq!(line_count(&path), 5, "the disposed log is intact");

    // ---- 卸载：先摘监听、再关句柄 ----
    let before = stack.sessions.diagnostics();
    assert_eq!(before.event_listeners, 1, "one session/event listener");
    assert_eq!(before.flush_listeners, 1, "one session/flush listener");
    assert_eq!(
        before.disposed_listeners, 1,
        "one session/disposed listener"
    );
    let held = block_on(stack.backend.open(
        &id,
        SessionAccess::Write,
        SessionPersistenceOpenOptions::default(),
    ))
    .expect("open(Write) before unloading");
    assert_eq!(
        stack.backend.open_handle_count(),
        1,
        "the open write handle is tracked"
    );
    block_on(stack.jsonl_fiber.dispose());
    let after = stack.sessions.diagnostics();
    assert_eq!(
        after.event_listeners, 0,
        "unload removes the event listener"
    );
    assert_eq!(
        after.flush_listeners, 0,
        "unload removes the flush listener"
    );
    assert_eq!(
        after.disposed_listeners, 0,
        "unload removes the disposed listener"
    );
    assert_eq!(
        stack.backend.open_handle_count(),
        0,
        "unload closes every open handle after removing the listeners"
    );
    let error = block_on(held.read(SessionLogOffset::new(0), None, None))
        .expect_err("the handle was closed by the unload");
    expect_error(&error, ErrorCode::PersistenceClosed, &["s-live", "read"]);
    block_on(stack.sessions_fiber.dispose());
    block_on(stack.data_fiber.dispose());

    std::fs::remove_dir_all(&root_dir).expect("clean the temp root");
}

/// 没有持久化监听时 `ctx.sessions.flush` 仍返回 false（P1-01 的行为不回归）。
#[test]
fn p102_b16_flush_without_backend_is_false() {
    let harness = setup_store();
    let data = harness.create_data("s-memory");
    let session = harness
        .sessions
        .prepare(data, ConstructionMode::Create)
        .expect("prepare");
    let _entered = harness.sessions.enter(session.clone()).expect("enter");
    harness.sessions.announce(&session).expect("announce");
    let participated = block_on(harness.sessions.flush(&session)).expect("flush");
    assert!(
        !participated,
        "no persistence listener mounted: flush reports no participation"
    );
}

/// 每个用例一个独立的临时根（名字 + 进程 id）。
fn temp_root_dir(name: &str) -> std::path::PathBuf {
    support::jsonl::temp_root(name)
}

// 让 `SESSION_FORMAT_VERSION` 的引用保持有意义的断言（产物名用当前世代）。
#[test]
fn p102_b16_artifact_is_current_generation() {
    assert_eq!(SESSION_FORMAT_VERSION, 4);
}

/// M2：create 出来的写句柄也进活跃句柄表 —— 卸载收尾会 close 它、`open_handle_count()` 也数它。
#[test]
fn p102_b16_unload_closes_created_handle() {
    let root_dir = temp_root_dir("b16-m2");
    let stack = mount_jsonl(&root_dir, JsonlCompression::None);
    let id = SessionId::new("s-created").expect("session id");
    let data = block_on(stack.data.create(&id, Some(live_header_meta())))
        .expect("create data through the persisted sessionData service");
    assert_eq!(data.seq().get(), 0);
    assert!(
        stack.backend.has_writer(&id),
        "create owns the write handle"
    );
    assert_eq!(
        stack.backend.open_handle_count(),
        1,
        "the create handle is tracked as an open handle"
    );
    assert!(stack.backend.is_pending(&id), "nothing is materialized yet");

    // 卸载收尾：close_all_handles 关掉这个 create 句柄（释放锁 + 掉写方名额 + 清 pending）。
    block_on(stack.jsonl_fiber.dispose());
    assert_eq!(
        stack.backend.open_handle_count(),
        0,
        "the unload closed the created handle"
    );
    assert!(
        !stack.backend.has_writer(&id),
        "the closed create handle released the write ownership"
    );
    assert!(
        !stack.backend.is_pending(&id),
        "an unmaterialized create leaves nothing behind once its handle is closed"
    );
    block_on(stack.sessions_fiber.dispose());
    block_on(stack.data_fiber.dispose());
    std::fs::remove_dir_all(&root_dir).expect("clean the temp root");
}
