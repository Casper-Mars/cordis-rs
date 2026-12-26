//! P1-02 / T7 · P102-B24：checkpoint 三个边界 + fail-closed（方案 §6.5 / §7.5 / D-P1-02-11 / §11）。
//!
//! 判据：
//! 1. 三个边界入口（`before_model_request` / `before_tool_dispatch` / `before_step`）都先 `ctx.sessions.flush`
//!    ——成功才放行（`Ok`），放行那一刻文件已含全部已提交事件；
//! 2. flush 失败（fsync 失败 / live 写失败闩 / 取消）→ 入口回 `Err`，**边界体不被调用**（fail-closed）；
//! 3. 计数（§11）：次数 / 失败 / 最后错误逐次增加；`last_error` 保留最后一次失败的码；
//! 4. 没有持久化监听（空载 flush）不算失败；`sessionCheckpointPolicy` 服务没挂 → 拒（fail-closed）。

mod support;

use std::cell::Cell;
use std::rc::Rc;

use cordis_core::{Context, LocalBoxFuture};
use dsh_core::cancel::{CancelReason, CancelToken};
use dsh_core::error::{DshError, ErrorCode};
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
use support::expect_error;
use support::runtime::{block_on, setup_store, user_input};
use support::t5::{artifact_path, line_count, mount_jsonl_with_store, T5Store};
use support::TIME;

/// 三个边界入口的共同签名（回执 / 循环里按名字取）。
type BoundaryEntry = fn(
    &Context,
    &Rc<Session>,
    Option<&CancelToken>,
) -> LocalBoxFuture<'static, Result<(), DshError>>;

fn header_meta() -> SessionHeaderMeta {
    SessionHeaderMeta {
        cwd: Some("/work/b24".to_string()),
        created_at: Some(UnixMillis::new(TIME)),
        ..SessionHeaderMeta::default()
    }
}

/// P102-B24：三个边界 + fail-closed + 计数。
#[test]
fn p102_b24_checkpoint_boundaries() {
    let root_dir = support::jsonl::temp_root("b24");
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

    let id = SessionId::new("s-b24").expect("session id");
    let header = build_session_header(&id, &header_meta()).expect("header");
    let path = artifact_path(&root_dir, &header, JsonlCompression::None);
    let data = block_on(stack.data.create(&id, Some(header_meta()))).expect("create data");
    let session = stack
        .sessions
        .prepare(data, ConstructionMode::Create)
        .expect("prepare");
    let _entered = stack.sessions.enter(session.clone()).expect("enter");
    stack.sessions.announce(&session).expect("announce");
    session
        .append(user_input("m-0", "hello"))
        .expect("append m-0");
    session
        .append(user_input("m-1", "again"))
        .expect("append m-1");
    assert_eq!(
        line_count(&path),
        3,
        "header line + 2 committed event lines"
    );

    // ---- 1. 三个边界入口：flush 成功才放行，放行那一刻文件已含全部已提交事件 ----
    let boundaries: [(&str, BoundaryEntry); 3] = [
        ("before_model_request", before_model_request),
        ("before_tool_dispatch", before_tool_dispatch),
        ("before_step", before_step),
    ];
    for (index, (name, entry)) in boundaries.iter().enumerate() {
        session
            .append(user_input(&format!("m-b{index}"), "at the boundary"))
            .expect("append one event before the boundary");
        let committed = session.seq().get() as usize;
        assert_eq!(
            line_count(&path),
            1 + committed,
            "{name}: the live route lands every append before the boundary"
        );
        let syncs_before = store.count("sync");
        let body_ran = Cell::new(false);
        let outcome = block_on(entry(&stack.root, &session, None));
        if outcome.is_ok() {
            // 「边界体」开始：这一刻文件里必须已经躺着全部已提交事件（逐条 seq 连续）
            body_ran.set(true);
            assert_eq!(
                line_count(&path),
                1 + committed,
                "{name}: the artifact holds every committed event before the body starts"
            );
            let reader = block_on(stack.backend.open(
                &id,
                SessionAccess::Read,
                SessionPersistenceOpenOptions::default(),
            ))
            .expect("open(Read) at the boundary");
            let events = block_on(reader.read(SessionLogOffset::new(0), None, None))
                .expect("read at the boundary");
            assert_eq!(
                events.len(),
                committed,
                "{name}: every committed event is durable at the boundary"
            );
            for (position, event) in events.iter().enumerate() {
                assert_eq!(event.seq.get(), position as u64, "{name}: contiguous seqs");
            }
            block_on(reader.close()).expect("close the reader");
        }
        if let Err(err) = outcome {
            panic!("{name} must pass: {err}");
        }
        assert!(body_ran.get(), "{name}: the boundary body runs");
        assert_eq!(
            store.count("sync"),
            syncs_before + 1,
            "{name}: the checkpoint flushes (drain + fsync)"
        );
    }
    let diag = policy.diagnostics();
    assert_eq!(diag.calls, 3, "three boundaries were checked");
    assert_eq!(diag.failures, 0, "all three passed");
    assert!(diag.last_error.is_none());

    // ---- 2a. flush 失败（fsync 失败）→ fail-closed（边界体不被调用）+ 计数 ----
    store.set_fail_sync(true);
    session
        .append(user_input("m-fsync", "written but not synced"))
        .expect("the live append survives a failing fsync");
    let body_ran = Cell::new(false);
    let err = block_on(before_model_request(&stack.root, &session, None))
        .expect_err("a failed flush must fail the checkpoint");
    expect_error(&err, ErrorCode::PersistenceIo, &["fsync"]);
    assert!(
        !body_ran.get(),
        "fail-closed: the boundary body is not called"
    );
    let diag = policy.diagnostics();
    assert_eq!(diag.calls, 4);
    assert_eq!(diag.failures, 1);
    assert_eq!(
        diag.last_error.as_ref().map(DshError::code),
        Some(ErrorCode::PersistenceIo),
        "last_error keeps the failure of the failed checkpoint"
    );

    // 恢复之后：同一批事件重试成功，边界放行
    store.set_fail_sync(false);
    if let Err(err) = block_on(before_tool_dispatch(&stack.root, &session, None)) {
        panic!("after the fsync recovers the checkpoint must pass: {err}");
    }
    assert_eq!(
        line_count(&path),
        1 + session.seq().get() as usize,
        "the artifact is complete once the checkpoint passes"
    );
    let diag = policy.diagnostics();
    assert_eq!(diag.calls, 5);
    assert_eq!(
        diag.failures, 1,
        "a passing checkpoint does not clear the failure counter"
    );
    assert_eq!(
        diag.last_error.as_ref().map(DshError::code),
        Some(ErrorCode::PersistenceIo),
        "last_error keeps the last failure"
    );

    // ---- 2b. live 写失败（失败闩）→ 下一次边界的 flush 报错 → fail-closed ----
    store.set_fail_append(true);
    session
        .append(user_input("m-lost-0", "buffered"))
        .expect("a failed live write does not fail the append (failure isolation)");
    session
        .append(user_input("m-lost-1", "buffered"))
        .expect("the next append succeeds too");
    let committed = session.seq().get() as usize;
    assert_eq!(
        line_count(&path),
        1 + committed - 2,
        "the two failed events never reached the artifact"
    );
    let err = block_on(before_step(&stack.root, &session, None))
        .expect_err("the latched write failure stops the boundary");
    expect_error(&err, ErrorCode::PersistenceIo, &["append"]);
    let diag = policy.diagnostics();
    assert_eq!(diag.calls, 6);
    assert_eq!(diag.failures, 2);
    assert_eq!(
        diag.last_error.as_ref().map(DshError::code),
        Some(ErrorCode::PersistenceIo)
    );
    store.set_fail_append(false);
    if let Err(err) = block_on(before_step(&stack.root, &session, None)) {
        panic!("after the store recovers the boundary must pass: {err}");
    }
    assert_eq!(
        line_count(&path),
        1 + committed,
        "the checkpoint's flush writes the buffered events"
    );
    let diag = policy.diagnostics();
    assert_eq!(diag.calls, 7);
    assert_eq!(diag.failures, 2);

    // ---- 2c. 已取消的令牌 → 不碰存储、fail-closed ----
    let token = CancelToken::new();
    token.cancel(CancelReason::Caller);
    let syncs_before = store.count("sync");
    let err = block_on(before_model_request(&stack.root, &session, Some(&token)))
        .expect_err("a cancelled checkpoint refuses");
    expect_error(&err, ErrorCode::Cancelled, &["checkpoint", "caller"]);
    assert_eq!(
        store.count("sync"),
        syncs_before,
        "a cancelled checkpoint makes no storage access"
    );
    let diag = policy.diagnostics();
    assert_eq!(diag.calls, 8);
    assert_eq!(diag.failures, 3);
    assert_eq!(
        diag.last_error.as_ref().map(DshError::code),
        Some(ErrorCode::Cancelled)
    );

    // ---- 3. 服务没挂 → 拒（fail-closed）；空载 flush（没有持久化监听）不算失败 ----
    let bare = setup_store();
    let (plain, _plain_entered) = bare.open_session("s-b24-bare");
    let err = block_on(before_step(&bare.root, &plain, None))
        .expect_err("no sessionCheckpointPolicy service: fail-closed");
    expect_error(
        &err,
        ErrorCode::DataUnavailable,
        &["sessionCheckpointPolicy", "s-b24-bare"],
    );
    let bare_policy_fiber = bare
        .root
        .plugin(CheckpointPolicyPlugin, Value::Null)
        .expect("mount session-checkpoint-policy on the bare store");
    block_on(bare_policy_fiber.await_settled()).expect("policy active");
    let bare_policy = bare
        .root
        .get(&SESSION_CHECKPOINT_POLICY)
        .expect("sessionCheckpointPolicy service");
    if let Err(err) = block_on(before_model_request(&bare.root, &plain, None)) {
        panic!("an idle flush (no persistence listener) is a no-op success: {err}");
    }
    let diag = bare_policy.diagnostics();
    assert_eq!(diag.calls, 1, "the idle checkpoint is still counted");
    assert_eq!(diag.failures, 0, "an idle flush is not a failure");
    assert!(diag.last_error.is_none());

    block_on(stack.jsonl_fiber.dispose());
    block_on(stack.sessions_fiber.dispose());
    block_on(policy_fiber.dispose());
    block_on(stack.data_fiber.dispose());
    block_on(bare_policy_fiber.dispose());
    block_on(bare.sessions_fiber.dispose());
    block_on(bare.data_fiber.dispose());
    std::fs::remove_dir_all(&root_dir).expect("clean the temp root");
}
