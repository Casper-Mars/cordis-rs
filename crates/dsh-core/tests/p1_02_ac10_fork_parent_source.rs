//! P1-02 / T6 · AC10（fork 半边）：`PersistedSessionData.fork` 经 `sessionData.create` 带 `parent_source`
//! 建子会话（方案 §6.4 / §7.6）。
//!
//! 断言：
//! - 子日志 = 父的前 `end_seq` 条 + 继承标记 + forked closers；`inherited_event_count == end_seq`；
//!   `isSeeded` 与 `session/end-seed{inherited:true}` 互为充要；
//! - 子会话的 live 续写接着继承下来的日志走（seq 连续、落盘）；
//! - 父有活跃写句柄时仍可 fork；
//! - **表面回放失败不落字节**（子产物 / 写方名额 / pending 都没有）；
//! - 直接经 `sessionData.create` 带 `parent_source`：计数不一致 → `inherited_cut`、continuation 不连续 →
//!   `seq_gap`、父前缀不足 → `format_unsupported`（消息点明前缀不足）；只读打开的父数据也能 fork。

mod support;

use std::rc::Rc;

use dsh_core::error::ErrorCode;
use dsh_core::session::{
    build_session_header, ConstructionMode, SessionEvent, SessionHeaderMeta, SessionId,
    SessionLogOffset, SessionSeq, UnixMillis,
};
use dsh_core::session_data::{OpenMode, SessionDataCreateOptions};
use dsh_core::session_persistence::ParentSource;
use dsh_core::session_persistence_jsonl::layout::JsonlCompression;
use serde_json::{json, Value};
use support::expect_error;
use support::jsonl::temp_root;
use support::runtime::{block_on, user_input};
use support::t5::{
    artifact_path, assistant_tool_call_input, line_count, mount_jsonl, step_start_input,
    turn_start_input,
};
use support::{append_event, developer_data, parse, user_event, TIME};

fn meta() -> SessionHeaderMeta {
    SessionHeaderMeta {
        cwd: Some("/work/demo".to_string()),
        created_at: Some(UnixMillis::new(TIME)),
        ..SessionHeaderMeta::default()
    }
}

fn seeded_meta() -> SessionHeaderMeta {
    SessionHeaderMeta {
        is_seeded: true,
        ..meta()
    }
}

fn id(value: &str) -> SessionId {
    SessionId::new(value).expect("session id")
}

fn event(value: &Value, index: usize) -> Rc<SessionEvent> {
    Rc::new(parse(value, index))
}

fn inherited_marker(seq: u64) -> Value {
    json!({
        "type": "session/end-seed",
        "seq": seq,
        "time": TIME,
        "data": { "inherited": true },
    })
}

/// fork 的正常路径 + 子会话 live 续写 + 父有活跃写句柄仍可 fork。
fn fork_child_log_and_live_continuation() {
    let root = temp_root("ac10-fork");
    let stack = mount_jsonl(&root, JsonlCompression::None);

    // ---- 父：进表 + 4 条 live 事件（末尾停在开着的 turn / step 与一个未开始的 tool-call）----
    let parent_id = id("s-parent");
    let parent_data = block_on(stack.data.create(&parent_id, Some(meta()))).expect("create parent");
    let parent_session = stack
        .sessions
        .prepare(parent_data.clone(), ConstructionMode::Create)
        .expect("prepare parent");
    let parent_entered = stack
        .sessions
        .enter(parent_session.clone())
        .expect("enter parent");
    stack
        .sessions
        .announce(&parent_session)
        .expect("announce parent");
    parent_session
        .append(user_input("m-0", "hello"))
        .expect("user");
    parent_session
        .append(turn_start_input(1))
        .expect("turn/start");
    parent_session
        .append(step_start_input(1, 1))
        .expect("step/start");
    parent_session
        .append(assistant_tool_call_input(
            1, 1, "a-1", "call-1", "probe", "{}",
        ))
        .expect("assistant tool call");
    assert_eq!(parent_session.seq().get(), 4);
    let parent_path = artifact_path(&root, parent_data.header(), JsonlCompression::None);
    assert_eq!(line_count(&parent_path), 5, "header + 4 live events");
    assert!(
        stack.backend.has_writer(&parent_id),
        "the parent keeps an active write handle while the child is forked"
    );

    // ---- fork：at = 3（end_seq = 4）----
    let child_id = id("s-fork-child");
    let child = block_on(parent_data.fork(&child_id, SessionSeq::new(3))).expect("fork");
    assert!(child.header().is_seeded, "the child header is seeded");
    assert_eq!(child.header().id, child_id);
    assert_eq!(
        child.header().cwd.as_deref(),
        Some("/work/demo"),
        "the child inherits the parent cwd"
    );
    assert_eq!(
        child.inherited_event_count(),
        SessionLogOffset::new(4),
        "inherited_event_count == end_seq"
    );
    // 子日志 = 父的前 4 条 + 继承标记（seq 4）+ forked closers（tool/result 5、step/end 6、turn/end 7）。
    assert_eq!(child.seq().get(), 8, "prefix (4) + marker + forked closers");
    let child_events = block_on(child.read_events(None, None)).expect("read child events");
    let kinds: Vec<&str> = child_events.iter().map(|event| event.type_name()).collect();
    assert_eq!(
        kinds,
        vec![
            "user/message",
            "turn/start",
            "step/start",
            "assistant/message",
            "session/end-seed",
            "tool/result",
            "step/end",
            "turn/end",
        ],
        "child log = parent prefix + inherited marker + forked closers"
    );
    let parent_events = block_on(parent_data.read_events(None, None)).expect("parent events");
    for index in 0..4 {
        assert_eq!(
            child_events[index].to_json(),
            parent_events[index].to_json(),
            "the inherited prefix copies parent event {index}"
        );
    }
    assert_eq!(
        child_events[4].to_json()["data"],
        json!({ "inherited": true }),
        "the cut marker is session/end-seed with inherited:true"
    );
    assert_eq!(
        child_events[4].time, child_events[3].time,
        "the marker reuses the boundary event time"
    );
    let forked = child_events[5].to_json();
    let message_id = forked["data"]["message"]["id"]
        .as_str()
        .expect("message id");
    assert!(
        message_id.starts_with("forked-tool-result-call-1-"),
        "the forked result names its call, got {message_id}"
    );
    assert_eq!(
        forked["data"]["error"]["code"], "TOOL_NOT_STARTED",
        "an unstarted call gets the not-started error"
    );
    assert!(
        forked["data"]["message"]["content"][0]["text"]
            .as_str()
            .expect("text")
            .starts_with("The history inherited by this branch"),
        "the forked result explains the inherited history"
    );
    assert_eq!(
        child_events[7].to_json()["data"]["reason"]["kind"],
        "forked",
        "the inherited open turn closes with reason forked"
    );

    // 子产物在盘上（创建时就提交），子会话拿着自己的写句柄。
    let child_path = artifact_path(&root, child.header(), JsonlCompression::None);
    assert_eq!(line_count(&child_path), 9, "header + 8 child events");
    assert!(
        stack.backend.has_writer(&child_id),
        "the child owns its write handle"
    );

    // 读回：切点 = 4，isSeeded 与标记互为充要；fork-result 形状过关系账本。
    let reopened = block_on(stack.data.open(&child_id, OpenMode::Read)).expect("open child read");
    assert!(reopened.header().is_seeded);
    assert_eq!(reopened.inherited_event_count(), SessionLogOffset::new(4));
    assert_eq!(reopened.seq().get(), 8);

    // 进表 + live 续写：接着继承下来的日志从 seq 8 起，落进子产物。
    let child_session = stack
        .sessions
        .prepare(child.clone(), ConstructionMode::Create)
        .expect("prepare the forked child");
    assert_eq!(
        child_session.inherited_event_count(),
        SessionLogOffset::new(4)
    );
    let child_entered = stack
        .sessions
        .enter(child_session.clone())
        .expect("enter child");
    stack
        .sessions
        .announce(&child_session)
        .expect("announce child");
    child_session
        .append(user_input("m-1", "next"))
        .expect("live append to child");
    assert_eq!(
        line_count(&child_path),
        10,
        "the live event lands in the child artifact"
    );
    block_on(child.close()).expect("close the child data");
    child_entered.detach();

    // ---- 只读打开的父数据也能 fork（前缀就在存储里；边界必须在已存范围内）----
    let read_parent =
        block_on(stack.data.open(&parent_id, OpenMode::Read)).expect("open parent read");
    let read_child_id = id("s-read-fork");
    let read_child = block_on(read_parent.fork(&read_child_id, SessionSeq::new(1)))
        .expect("fork from a read-opened parent");
    assert_eq!(read_child.inherited_event_count(), SessionLogOffset::new(2));
    let read_kinds: Vec<String> = block_on(read_child.read_events(None, None))
        .expect("read child events")
        .iter()
        .map(|event| event.type_name().to_string())
        .collect();
    assert_eq!(
        read_kinds,
        vec!["user/message", "turn/start", "session/end-seed", "turn/end"],
        "prefix (2) + marker + forked turn closer"
    );
    block_on(read_child.close()).expect("close the read-opened fork child");
    // 只读打开的父数据只在存储里的边界内可 fork：切在合成 closer 上 → 边界不合法。
    let late = block_on(read_parent.fork(&id("s-late-fork"), SessionSeq::new(5)))
        .expect_err("a boundary past the stored log is refused");
    expect_error(
        &late,
        ErrorCode::InheritedCut,
        &[
            "s-parent",
            "s-late-fork",
            "is not stored in session",
            "last stored seq: 3",
        ],
    );
    let past_end = block_on(read_parent.fork(&id("s-none-fork"), SessionSeq::new(7)))
        .expect_err("a boundary past the log is refused");
    expect_error(
        &past_end,
        ErrorCode::InheritedCut,
        &["s-parent", "does not exist in session", "last seq: 6"],
    );

    block_on(parent_data.close()).expect("close the parent data");
    parent_entered.detach();
    stack.unload();
    std::fs::remove_dir_all(&root).expect("clean the temp root");
}

/// 直接经 `sessionData.create` 带 `parent_source`：计数不一致 / continuation 不连续 / 父前缀不足。
fn create_with_parent_source_refusals() {
    let root = temp_root("ac10-direct");
    let stack = mount_jsonl(&root, JsonlCompression::None);
    let parent_id = id("s-parent");
    let parent_data = block_on(stack.data.create(&parent_id, Some(meta()))).expect("create parent");
    parent_data
        .append(&[
            event(&user_event(0, "m-0", "hello"), 0),
            event(&user_event(1, "m-1", "again"), 1),
        ])
        .expect("append to the parent log");
    block_on(parent_data.flush()).expect("store the parent events");
    assert_eq!(
        line_count(&artifact_path(
            &root,
            parent_data.header(),
            JsonlCompression::None
        )),
        3,
        "header + 2 stored parent events"
    );

    // 计数不一致：seeded 子会话继承 3 条、父共享 2 条 → inherited_cut。
    let mismatch = id("s-direct-mismatch");
    let err = block_on(stack.data.create_with_options(
        &mismatch,
        Some(seeded_meta()),
        SessionDataCreateOptions {
            cancel: None,
            inherited_event_count: Some(SessionLogOffset::new(3)),
            parent_source: Some(ParentSource {
                session_id: parent_id.clone(),
                end_seq: SessionLogOffset::new(2),
                continuation: Vec::new(),
            }),
        },
    ))
    .expect_err("a mismatched inherited count is refused");
    expect_error(
        &err,
        ErrorCode::InheritedCut,
        &[
            "s-direct-mismatch",
            "fork inherits 3 events",
            "shares 2",
            "s-parent",
        ],
    );

    // continuation 不连续：首批必须从 endSeq（2）起 → seq_gap。
    let gap = id("s-direct-gap");
    let err = block_on(stack.data.create_with_options(
        &gap,
        Some(seeded_meta()),
        SessionDataCreateOptions {
            cancel: None,
            inherited_event_count: Some(SessionLogOffset::new(2)),
            parent_source: Some(ParentSource {
                session_id: parent_id.clone(),
                end_seq: SessionLogOffset::new(2),
                continuation: vec![event(&inherited_marker(5), 5)],
            }),
        },
    ))
    .expect_err("a discontinuous continuation is refused");
    expect_error(
        &err,
        ErrorCode::SeqGap,
        &[
            "s-direct-gap",
            "fork continuation seq mismatch",
            "expected 2",
            "got 5",
        ],
    );

    // 父前缀不足：父只存了 2 条，fork 要 endSeq 6 → format_unsupported（消息点明前缀不足）。
    let short = id("s-direct-short");
    let err = block_on(stack.data.create_with_options(
        &short,
        Some(seeded_meta()),
        SessionDataCreateOptions {
            cancel: None,
            inherited_event_count: Some(SessionLogOffset::new(6)),
            parent_source: Some(ParentSource {
                session_id: parent_id.clone(),
                end_seq: SessionLogOffset::new(6),
                continuation: Vec::new(),
            }),
        },
    ))
    .expect_err("an insufficient parent prefix is refused");
    expect_error(
        &err,
        ErrorCode::FormatUnsupported,
        &[
            "s-parent",
            "is not persisted through 6 events",
            "stored log holds 2",
            "endSeq 6 exceeds the stored log",
        ],
    );
    for refused in [&mismatch, &gap, &short] {
        let header = build_session_header(refused, &seeded_meta()).expect("child header");
        let path = artifact_path(&root, &header, JsonlCompression::None);
        assert!(
            !path.exists(),
            "a refused create writes no artifact for {refused}"
        );
        assert!(
            !stack.backend.has_writer(refused),
            "no write claim leaks for {refused}"
        );
    }

    block_on(parent_data.close()).expect("close the parent data");
    stack.unload();
    std::fs::remove_dir_all(&root).expect("clean the temp root");
}

/// 表面回放失败不落字节：子日志过不了 P1-01 的 Restore 回放 → 子产物 / 写方名额 / pending 都没有。
fn surface_replay_failure_writes_nothing() {
    let root = temp_root("ac10-surface");
    let stack = mount_jsonl(&root, JsonlCompression::None);
    let parent_id = id("s-bad-parent");
    let parent_data = block_on(stack.data.create(&parent_id, Some(meta()))).expect("create parent");
    // 一条 from_json 能过、但表面回放必拒的 developer/message：headerSeq 指向 user/message（不是 request/header）。
    let bad_events = vec![
        event(&user_event(0, "m-0", "hello"), 0),
        event(
            &append_event(
                "developer/message",
                1,
                developer_data(
                    0,
                    0,
                    "d-1",
                    json!([{ "type": "tool-addition", "toolName": "probe" }]),
                    Some(0),
                ),
            ),
            1,
        ),
    ];
    parent_data
        .append(&bad_events)
        .expect("the in-memory append does not replay the surface");
    let child_id = id("s-bad-child");
    let err = block_on(parent_data.fork(&child_id, SessionSeq::new(1)))
        .expect_err("the surface replay must refuse the fork");
    expect_error(
        &err,
        ErrorCode::LogCorrupt,
        &["s-bad-child", "cannot be replayed"],
    );
    let header = build_session_header(&child_id, &seeded_meta()).expect("child header");
    let path = artifact_path(&root, &header, JsonlCompression::None);
    assert!(
        !path.exists(),
        "a surface replay failure writes no child bytes ({})",
        path.display()
    );
    assert!(
        !stack.backend.has_writer(&child_id),
        "a surface replay failure leaks no write claim"
    );
    assert!(
        !stack.backend.is_pending(&child_id),
        "a surface replay failure leaves no pending entry"
    );
    block_on(parent_data.close()).expect("close the parent data");
    stack.unload();
    std::fs::remove_dir_all(&root).expect("clean the temp root");
}

/// AC10（fork 半边）的具名用例：逐段跑本文件的分项断言。
#[test]
fn p1_02_ac10_fork_parent_source() {
    fork_child_log_and_live_continuation();
    create_with_parent_source_refusals();
    surface_replay_failure_writes_nothing();
}
