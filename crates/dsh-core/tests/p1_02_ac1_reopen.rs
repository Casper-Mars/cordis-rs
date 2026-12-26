//! P1-02-AC1：写 → 重启读回（方案 §7.1 / §2 的 AC1 行）——建会话 → 写各类事件（含 `tool/call` /
//! `tool/result` / `approval/*`）→ `ctx.sessions.flush(session)` → **丢弃全部内存对象并重建 Context 与提供方**
//! → `open(Write)` 读回 → 条数 / 逐条 `to_json` 相等；写后文件的**行数对得上**（header + 事件数）。

mod support;

use std::rc::Rc;

use dsh_core::session::{ConstructionMode, SessionHeaderMeta, SessionId, UnixMillis};
use dsh_core::session_data::SessionDataService;
use dsh_core::session_persistence_jsonl::layout::JsonlCompression;
use dsh_core::session_store::SESSIONS;
use serde_json::Value;
use support::runtime::{block_on, fingerprints, log_input, user_input};
use support::t5::{
    artifact_path, assistant_tool_call_input, line_count, mount_jsonl, opaque_log_input,
    step_end_input, step_start_input, tool_call_input, tool_result_input_at, turn_end_input,
    turn_start_input,
};
use support::TIME;

fn meta() -> SessionHeaderMeta {
    SessionHeaderMeta {
        cwd: Some("/work/demo".to_string()),
        created_at: Some(UnixMillis::new(TIME)),
        ..SessionHeaderMeta::default()
    }
}

/// AC1（不压缩档）：写 → flush → 重启 → 读回逐条相等；文件行数对得上。
#[test]
fn p1_02_ac1_reopen_after_restart() {
    let root = support::jsonl::temp_root("ac1-restart");
    let id = SessionId::new("s-ac1").expect("session id");
    let header = dsh_core::session::build_session_header(&id, &meta()).expect("header");
    let path = artifact_path(&root, &header, JsonlCompression::None);

    // ---- 第一个 Context：写满一个 turn（含 tool_call / tool_result / approval） ----
    let files_before: Vec<Value>;
    let seq_before: u64;
    let old_data: Rc<SessionDataService>;
    {
        let stack = mount_jsonl(&root, JsonlCompression::None);
        old_data = Rc::clone(&stack.data);
        let data = block_on(stack.data.create(&id, Some(meta()))).expect("create data");
        let session = stack
            .sessions
            .prepare(data.clone(), ConstructionMode::Create)
            .expect("prepare");
        let entered = stack.sessions.enter(session.clone()).expect("enter");
        stack.sessions.announce(&session).expect("announce");
        session.append(turn_start_input(1)).expect("turn/start");
        session.append(step_start_input(1, 1)).expect("step/start");
        session.append(user_input("m-1", "hello")).expect("user");
        session
            .append(assistant_tool_call_input(
                1, 1, "m-2", "call-1", "probe", "{}",
            ))
            .expect("assistant tool-call");
        session
            .append(tool_call_input(1, 1, "call-1", "probe", "{}"))
            .expect("tool/call");
        session
            .append(opaque_log_input(
                "approval/asked",
                serde_json::json!({ "callId": "call-1", "tool": "probe" }),
            ))
            .expect("approval/asked");
        session
            .append(opaque_log_input(
                "approval/decided",
                serde_json::json!({ "callId": "call-1", "approved": true }),
            ))
            .expect("approval/decided");
        session
            .append(tool_result_input_at(1, 1, "m-3", "call-1", "ok"))
            .expect("tool/result");
        session.append(step_end_input(1, 1)).expect("step/end");
        session.append(turn_end_input(1)).expect("turn/end");
        seq_before = session.seq().get();
        assert_eq!(seq_before, 10, "the turn writes 10 events");
        let participated = block_on(stack.sessions.flush(&session)).expect("flush");
        assert!(participated, "the persistence flush listener participates");
        assert_eq!(
            line_count(&path),
            11,
            "the artifact holds the header line plus every committed event"
        );
        files_before = block_on(data.read_events(None, None))
            .expect("read back from memory")
            .iter()
            .map(|event| event.to_json())
            .collect();
        assert_eq!(files_before.len(), 10);
        entered.detach();
        // 丢弃全部内存对象：先卸插件（先摘监听、再关句柄），再丢掉 Context。
        stack.unload();
    }

    // ---- 第二个 Context（全新）：所有提供方都是新的 ----
    let stack = mount_jsonl(&root, JsonlCompression::None);
    let fresh_data = stack
        .root
        .get(&dsh_core::session_data::SESSION_DATA)
        .expect("sessionData");
    let fresh_sessions = stack.root.get(&SESSIONS).expect("sessions");
    assert!(
        Rc::ptr_eq(&stack.data, &fresh_data),
        "the new Context serves its own sessionData"
    );
    assert!(
        Rc::ptr_eq(&stack.sessions, &fresh_sessions),
        "the new Context serves its own sessions"
    );
    assert!(
        !Rc::ptr_eq(&stack.data, &old_data),
        "the restart rebuilt the providers from scratch"
    );
    // 重启后的新数据服务与新 store（`ctx.sessionData` / `ctx.sessions` 由新插件提供）。
    let data = block_on(
        stack
            .data
            .open(&id, dsh_core::session_data::OpenMode::Write),
    )
    .expect("open(Write) after restart");
    assert_eq!(data.seq().get(), seq_before, "every event is read back");
    let reopened: Vec<Value> = block_on(data.read_events(None, None))
        .expect("read back after restart")
        .iter()
        .map(|event| event.to_json())
        .collect();
    assert_eq!(reopened.len(), files_before.len());
    for (index, (before, after)) in files_before.iter().zip(&reopened).enumerate() {
        assert_eq!(
            before, after,
            "event {index} must survive the restart verbatim"
        );
    }
    // 逐类型点一遍 AC1 要求的三类（tool/call / tool/result / approval）：
    let types: Vec<&str> = reopened
        .iter()
        .filter_map(|event| event["type"].as_str())
        .collect();
    assert!(types.contains(&"tool/call"));
    assert!(types.contains(&"tool/result"));
    assert!(types.contains(&"approval/asked"));
    assert!(types.contains(&"approval/decided"));

    // 恢复进 store：派生消息与写前一致（表面回放）。
    let session = stack
        .sessions
        .prepare(data.clone(), ConstructionMode::Restore)
        .expect("prepare(Restore)");
    let messages = session.derive_messages().expect("derive messages");
    assert!(
        !messages.is_empty(),
        "the visible history survives the restart"
    );
    // Restore 补的 end-seed 标记由数据层的 flush 落盘（TS agent-loop 的 appendUnstoredSuffix 同义）。
    block_on(data.flush()).expect("flush the restore marker");
    let entered = stack.sessions.enter(session.clone()).expect("enter");
    stack.sessions.announce(&session).expect("announce");
    // 数据层还认得自己的写句柄：再 append 一条新事件 → flush 落到同一个文件。
    session
        .append(user_input("m-4", "after restart"))
        .expect("append after restart");
    let participated = block_on(stack.sessions.flush(&session)).expect("flush");
    assert!(participated);
    assert_eq!(
        line_count(&path),
        seq_before as usize + 3,
        "header + every restored event + the restore marker + the new event"
    );
    entered.detach();
    block_on(data.close()).expect("close");
    stack.unload();
    std::fs::remove_dir_all(&root).expect("clean the temp root");
}

/// 重启后派生历史（`derive_messages` 指纹）与写前逐项相等。
#[test]
fn p1_02_ac1_reopen_derives_visible_history() {
    let root = support::jsonl::temp_root("ac1-derives");
    let id = SessionId::new("s-ac1-derive").expect("session id");
    let header = dsh_core::session::build_session_header(&id, &meta()).expect("header");
    let path = artifact_path(&root, &header, JsonlCompression::Zstd);

    let before: Vec<support::runtime::MessageFingerprint>;
    let seq_before: u64;
    {
        let stack = mount_jsonl(&root, JsonlCompression::Zstd);
        let data = block_on(stack.data.create(&id, Some(meta()))).expect("create data");
        let session = stack
            .sessions
            .prepare(data.clone(), ConstructionMode::Create)
            .expect("prepare");
        let entered = stack.sessions.enter(session.clone()).expect("enter");
        stack.sessions.announce(&session).expect("announce");
        session.append(turn_start_input(1)).expect("turn/start");
        session.append(step_start_input(1, 1)).expect("step/start");
        session.append(user_input("m-1", "hello")).expect("user");
        session
            .append(assistant_tool_call_input(
                1, 1, "m-2", "call-1", "probe", "{}",
            ))
            .expect("assistant tool-call");
        session
            .append(tool_call_input(1, 1, "call-1", "probe", "{}"))
            .expect("tool/call");
        session
            .append(tool_result_input_at(1, 1, "m-3", "call-1", "ok"))
            .expect("tool/result");
        session.append(step_end_input(1, 1)).expect("step/end");
        session
            .append(log_input(support::runtime::turn_end_payload(1)))
            .expect("turn/end");
        seq_before = session.seq().get();
        let participated = block_on(stack.sessions.flush(&session)).expect("flush");
        assert!(participated);
        // zstd 档：header 一个帧 + 每条事件一个帧（逐事件 live 写）。
        assert_eq!(
            support::t5::frame_count(&path),
            seq_before as usize + 1,
            "header frame + one frame per committed event"
        );
        let derived = session.derive_messages().expect("derive messages");
        before = fingerprints(&derived);
        assert_eq!(
            before.len(),
            3,
            "user, the tool-calling assistant message and the tool result are model-visible"
        );
        entered.detach();
        stack.unload();
    }

    let stack = mount_jsonl(&root, JsonlCompression::Zstd);
    let data = block_on(
        stack
            .data
            .open(&id, dsh_core::session_data::OpenMode::Write),
    )
    .expect("open(Write) after restart");
    assert_eq!(data.seq().get(), seq_before);
    let session = stack
        .sessions
        .prepare(data.clone(), ConstructionMode::Restore)
        .expect("prepare(Restore)");
    // Restore 补的 end-seed 标记先落盘，之后 live 事件才接得上 seq。
    block_on(data.flush()).expect("flush the restore marker");
    let after = fingerprints(&session.derive_messages().expect("derive messages"));
    let entered = stack.sessions.enter(session.clone()).expect("enter");
    stack.sessions.announce(&session).expect("announce");
    assert_eq!(
        after, before,
        "the derived visible history after a restart matches the pre-restart one"
    );
    // 继续写一条，重启过的会话还能往下写（写句柄绑在数据里）。
    session
        .append(user_input("m-4", "thanks"))
        .expect("append after restart");
    block_on(stack.sessions.flush(&session)).expect("flush");
    assert_eq!(
        support::t5::frame_count(&path),
        seq_before as usize + 3,
        "one more event frame plus the restore end-seed frame"
    );
    entered.detach();
    block_on(data.close()).expect("close");
    stack.unload();

    // 读打开看到的是同一份存储历史（只读快照：没有句柄、不写）。
    let stack = mount_jsonl(&root, JsonlCompression::Zstd);
    let data =
        block_on(stack.data.open(&id, dsh_core::session_data::OpenMode::Read)).expect("open(Read)");
    assert_eq!(
        data.seq().get(),
        seq_before + 2,
        "the read open sees the stored events, the restore marker and the appended event"
    );
    let read_events: Vec<Value> = block_on(data.read_events(None, None))
        .expect("read back")
        .iter()
        .map(|event| event.to_json())
        .collect();
    assert_eq!(read_events.len(), (seq_before + 2) as usize);
    assert_eq!(
        read_events[2]["type"], "user/message",
        "the visible user message is stored"
    );
    assert_eq!(
        read_events[8]["type"], "session/end-seed",
        "the restore marker is stored"
    );
    assert_eq!(
        read_events[9]["type"], "user/message",
        "the appended event is stored"
    );
    assert_eq!(
        support::t5::frame_count(&path),
        seq_before as usize + 3,
        "a read open never writes the artifact"
    );
    stack.unload();
    std::fs::remove_dir_all(&root).expect("clean the temp root");
}

// 让 `SessionDataService` 的导入被用到（`SESSION_DATA` 的取值断言）。
#[allow(dead_code)]
fn _service_type(_: &Rc<SessionDataService>) {}
