//! P1-02 / T7 · P1-02-AC4（I5）：checkpoint 落点在边界之前 —— 边界体开始时文件已含全部已提交事件。
//!
//! 判据（模型请求为主，三边界都验）：
//! 1. 追加是 live 写（逐事件 append、不 fsync）：追加之后同步次数不变；
//! 2. `before_model_request` 成功（`Ok`）的那一刻多一次 fsync（`ctx.sessions.flush`）——「边界体」从这一刻开始；
//! 3. 边界体里读盘（`open(Read)` + `read(0..)`）：条数与 `session.own_events()` 相同、逐条 `to_json()` 相等、
//!    seq 连续、文件行数 = 1（header）+ 事件条数；
//! 4. 上一个边界之后再提交的事件，在下一次边界之前不 fsync；下一次边界把它补上（三边界同形）。

mod support;

use std::cell::Cell;
use std::rc::Rc;

use cordis_core::LocalBoxFuture;
use dsh_core::error::DshError;
use dsh_core::session::{
    build_session_header, ConstructionMode, SessionHeaderMeta, SessionId, SessionLogOffset,
    UnixMillis,
};
use dsh_core::session_checkpoint_policy::{
    before_model_request, before_step, before_tool_dispatch, CheckpointPolicyPlugin,
    SESSION_CHECKPOINT_POLICY,
};
use dsh_core::session_persistence::{
    SessionAccess, SessionPersistence, SessionPersistenceOpenOptions,
};
use dsh_core::session_persistence_jsonl::layout::JsonlCompression;
use dsh_core::session_persistence_jsonl::JsonlFileStore;
use dsh_core::session_store::Session;
use serde_json::Value;
use support::runtime::{block_on, user_input};
use support::t5::{artifact_path, line_count, mount_jsonl_with_store, T5Store};
use support::TIME;

/// 三个边界入口的共同签名。
type BoundaryEntry = fn(
    &cordis_core::Context,
    &Rc<Session>,
    Option<&dsh_core::cancel::CancelToken>,
) -> LocalBoxFuture<'static, Result<(), DshError>>;

fn header_meta() -> SessionHeaderMeta {
    SessionHeaderMeta {
        cwd: Some("/work/ac4".to_string()),
        created_at: Some(UnixMillis::new(TIME)),
        ..SessionHeaderMeta::default()
    }
}

/// 边界体：读盘并断言「已提交的事件全都在文件里、逐条相等、seq 连续」。
fn assert_artifact_holds_committed(
    stack: &support::t5::JsonlStack,
    session: &Rc<Session>,
    label: &str,
) {
    let id = session.id().clone();
    let own = session.own_events();
    let reader = block_on(stack.backend.open(
        &id,
        SessionAccess::Read,
        SessionPersistenceOpenOptions::default(),
    ))
    .unwrap_or_else(|err| panic!("{label}: open(Read) at the boundary: {err}"));
    let events = block_on(reader.read(SessionLogOffset::new(0), None, None))
        .unwrap_or_else(|err| panic!("{label}: read at the boundary: {err}"));
    assert_eq!(
        events.len(),
        own.len(),
        "{label}: the artifact holds every committed event at the boundary"
    );
    for (position, (on_disk, committed)) in events.iter().zip(own.iter()).enumerate() {
        assert_eq!(
            on_disk.to_json(),
            committed.to_json(),
            "{label}: event {position} on disk equals the committed event"
        );
        assert_eq!(
            on_disk.seq.get(),
            position as u64,
            "{label}: the on-disk seqs are contiguous"
        );
    }
    block_on(reader.close()).unwrap_or_else(|err| panic!("{label}: close the reader: {err}"));
}

/// P1-02-AC4：`before_model_request`（以及工具 / pre-step 两边界）的落点在边界体之前。
#[test]
fn p1_02_ac4_checkpoint_before_model_request() {
    let root_dir = support::jsonl::temp_root("ac4-checkpoint");
    let store = Rc::new(T5Store::new());
    let stack = mount_jsonl_with_store(
        &root_dir,
        JsonlCompression::None,
        Some(Rc::clone(&store) as Rc<dyn JsonlFileStore>),
    );
    let policy_fiber = stack
        .root
        .plugin(CheckpointPolicyPlugin, Value::Null)
        .expect("mount session-checkpoint-policy");
    block_on(policy_fiber.await_settled()).expect("session-checkpoint-policy active");
    let policy = stack
        .root
        .get(&SESSION_CHECKPOINT_POLICY)
        .expect("sessionCheckpointPolicy service");

    let id = SessionId::new("s-ac4-checkpoint").expect("session id");
    let header = build_session_header(&id, &header_meta()).expect("header");
    let path = artifact_path(&root_dir, &header, JsonlCompression::None);
    let data = block_on(stack.data.create(&id, Some(header_meta()))).expect("create data");
    let session = stack
        .sessions
        .prepare(data, ConstructionMode::Create)
        .expect("prepare");
    let _entered = stack.sessions.enter(session.clone()).expect("enter");
    stack.sessions.announce(&session).expect("announce");

    // ---- 1. 追加是 live 写：事件落行，但不 fsync ----
    session
        .append(user_input("m-0", "hello"))
        .expect("append m-0");
    let syncs_after_materialize = store.count("sync");
    assert!(
        syncs_after_materialize > 0,
        "the first live append materializes the session (its fsyncs)"
    );
    session
        .append(user_input("m-1", "again"))
        .expect("append m-1");
    assert_eq!(
        store.count("sync"),
        syncs_after_materialize,
        "live appends do not fsync: only a checkpoint makes them durable"
    );
    assert_eq!(line_count(&path), 3, "header line + 2 event lines");

    // ---- 2. 模型请求边界：flush 成功 → 边界体开始，文件已含全部已提交事件 ----
    let body_ran = Cell::new(false);
    let outcome = block_on(before_model_request(&stack.root, &session, None));
    if outcome.is_ok() {
        // 「边界体」从这一行开始：文件内容必须已经完整
        body_ran.set(true);
        assert_eq!(
            store.count("sync"),
            syncs_after_materialize + 1,
            "the checkpoint fsyncs before the body starts"
        );
        assert_artifact_holds_committed(&stack, &session, "before_model_request");
        assert_eq!(
            line_count(&path),
            1 + session.seq().get() as usize,
            "the artifact line count matches every committed event"
        );
    }
    if let Err(err) = outcome {
        panic!("before_model_request must pass: {err}");
    }
    assert!(body_ran.get(), "the boundary body ran after the checkpoint");

    // 第二个模型请求（下一轮）：上一次边界之后提交的事件，在这一次边界之前不 fsync
    session
        .append(user_input("m-2", "next turn"))
        .expect("append m-2");
    assert_eq!(
        store.count("sync"),
        syncs_after_materialize + 1,
        "the new committed event is written but not fsynced yet"
    );
    let syncs_before = store.count("sync");
    let outcome = block_on(before_model_request(&stack.root, &session, None));
    if outcome.is_ok() {
        assert_eq!(
            store.count("sync"),
            syncs_before + 1,
            "the second checkpoint fsyncs again"
        );
        assert_artifact_holds_committed(&stack, &session, "second before_model_request");
    }
    if let Err(err) = outcome {
        panic!("the second before_model_request must pass: {err}");
    }

    // ---- 3. 另两个边界同形（顶层工具 / pre-step） ----
    let boundaries: [(&str, BoundaryEntry, &str); 2] = [
        ("before_tool_dispatch", before_tool_dispatch, "m-3"),
        ("before_step", before_step, "m-4"),
    ];
    for (name, entry, message) in boundaries {
        session
            .append(user_input(message, "at the boundary"))
            .expect("append one event before the boundary");
        let syncs_before = store.count("sync");
        let outcome = block_on(entry(&stack.root, &session, None));
        if outcome.is_ok() {
            assert_eq!(
                store.count("sync"),
                syncs_before + 1,
                "{name}: the checkpoint fsyncs before the body starts"
            );
            assert_artifact_holds_committed(&stack, &session, name);
            assert_eq!(
                line_count(&path),
                1 + session.seq().get() as usize,
                "{name}: the artifact line count matches every committed event"
            );
        }
        if let Err(err) = outcome {
            panic!("{name} must pass: {err}");
        }
    }

    // 三个边界都记进计数（次数 4、失败 0）
    let diag = policy.diagnostics();
    assert_eq!(
        diag.calls, 4,
        "two model requests + one tool boundary + one step boundary"
    );
    assert_eq!(diag.failures, 0);
    assert!(diag.last_error.is_none());

    block_on(stack.jsonl_fiber.dispose());
    block_on(stack.sessions_fiber.dispose());
    block_on(policy_fiber.dispose());
    block_on(stack.data_fiber.dispose());
    std::fs::remove_dir_all(&root_dir).expect("clean the temp root");
}
