//! AC4（运行时侧）：写入边界闸（未知类型 / 无损 JSON / 批路径共用）、继承切点按构造模式分流、
//! 只读数据、状态表的三个码、store 生命周期码、重入、内存 provider 的 open / fork 拒绝、
//! 推进次序契约、诊断计数与可读消息。

mod support;

use std::cell::RefCell;
use std::rc::Rc;

use cordis_core::{Context, Inject};
use dsh_core::error::{DshError, ErrorCode};
use dsh_core::session::{
    build_session_header, ConstructionMode, EventPayload, SessionHeaderMeta, SessionId,
    SessionLogOffset, SessionSeq,
};
use dsh_core::session_data::{
    ArraySessionData, OpenMode, ReadonlySessionData, SessionData, SessionStateDefinition,
};
use dsh_core::session_store::{
    on_session_event, request_header_state_definition, RequestHeaderState, Session,
};
use dsh_core::values::EpochHeader;
use serde_json::json;
use support::expect_error;
use support::runtime::*;

fn not_lossless_payload() -> EventPayload {
    let negative_zero = serde_json::Number::from_f64(-0.0).expect("finite f64");
    EventPayload::Opaque {
        type_name: "todo/write".to_string(),
        data: json!({ "items": [], "ratio": negative_zero }),
    }
}

/// 追加 A（§12 口径补记 1）：写入边界闸 —— 未知类型（非 ignorable）在 `append` 拒，码
/// `session.unknown_event_type`；消息带类型名与 seq 与同句 hint。
#[test]
fn p1_01_ac4_write_boundary_unknown_type_gate() {
    let harness = setup_store();
    let (session, _entered) = harness.open_session("s-gate");
    let err = session
        .append(log_input(bogus_payload()))
        .expect_err("unknown event types are refused at the write boundary");
    expect_error(
        &err,
        ErrorCode::UnknownEventType,
        &["bogus/event", "seq 0", "ignorable"],
    );
    assert_eq!(
        session.seq().get(),
        0,
        "the rejected event is not in the log"
    );

    // plugin: 记录在没有 ignorable 的写入面上同样被拒（EventInput 不表达 ignorable）
    let plugin_record = EventPayload::Opaque {
        type_name: "plugin:demo/thing".to_string(),
        data: json!({ "x": 1 }),
    };
    let err = session
        .append(log_input(plugin_record))
        .expect_err("plugin records must be ignorable, which the write surface cannot express");
    expect_error(
        &err,
        ErrorCode::UnknownEventType,
        &["plugin:demo/thing", "ignorable"],
    );

    // 66 名里的普通事件仍可写
    append_and_check(&session, log_input(turn_start_payload(0)), &[]);
    assert_eq!(session.seq().get(), 1);
}

/// 追加 A（§12 口径补记 1）：写入边界闸 —— 载荷不是无损 JSON 时拒，码 `session.not_json`。
#[test]
fn p1_01_ac4_write_boundary_lossless_json_gate() {
    let harness = setup_store();
    let (session, _entered) = harness.open_session("s-json");
    let err = session
        .append(log_input(not_lossless_payload()))
        .expect_err("a payload with -0.0 is not lossless JSON");
    expect_error(&err, ErrorCode::NotJson, &["todo/write", "seq 0"]);
    assert_eq!(session.seq().get(), 0);
    // 拒绝之后照常可写
    append_and_check(&session, user_input("u1", "fine"), &[]);
    assert_eq!(session.seq().get(), 1);
}

/// 追加 A（§12 口径补记 1）：批路径用同一处写入边界闸（别让批绕过）。
#[test]
fn p1_01_ac4_write_boundary_batch_uses_same_gate() {
    let harness = setup_store();
    let (session, _entered) = harness.open_session("s-batch-gate");

    // 批里第二条是未知类型 → 整批不落地
    let err = session
        .append_batch(vec![user_input("u1", "ok"), log_input(bogus_payload())])
        .expect_err("the batch path must use the same write-boundary gate");
    expect_error(&err, ErrorCode::UnknownEventType, &["bogus/event", "seq 1"]);
    assert_eq!(
        session.seq().get(),
        0,
        "nothing from a rejected batch enters the log"
    );
    let view = session.surface().expect("surface");
    assert!(view.nodes.is_empty());

    // 批里第二条不是无损 JSON → 同样整批不落地
    let err = session
        .append_batch(vec![
            user_input("u1", "ok"),
            log_input(not_lossless_payload()),
        ])
        .expect_err("the batch path must use the same lossless-JSON gate");
    expect_error(&err, ErrorCode::NotJson, &["todo/write", "seq 1"]);
    assert_eq!(session.seq().get(), 0);

    // 整批合法才落地
    let events = append_batch_and_check(
        &session,
        vec![user_input("u1", "a"), user_input("u2", "b")],
        &[],
    );
    assert_eq!(events.len(), 2);
    assert_eq!(session.seq().get(), 2);
}

/// 追加 B（§12 口径补记 2）：`Restore` 接受「seeded + 切点 < 日志末位 + 切点处无标记」（adopted 事件）。
#[test]
fn p1_01_ac4_restore_cut_accepts_adopted_prefix() {
    let harness = setup_store();
    let events = vec![
        event_at(0, user_input("u1", "a")),
        event_at(1, user_input("u2", "b")),
    ];
    let data = harness.data_with_events("s-restore", true, events, SessionLogOffset::new(1));
    let session = harness
        .sessions
        .prepare(data, ConstructionMode::Restore)
        .expect("restore skips the strict inherited-cut clause");
    assert_eq!(session.inherited_event_count().get(), 1);
    assert_eq!(session.first_live_seq().get(), 2);
    assert_eq!(
        session.first_lifecycle_seq().get(),
        2,
        "restore never marks the inherited cut as lifecycle start"
    );
    assert_eq!(
        session.seq().get(),
        3,
        "a restored log gets the ordinary resume marker"
    );
    let marker = session.event_at(SessionSeq::new(2)).expect("marker event");
    assert_eq!(marker.type_name(), "session/end-seed");
    assert_eq!(
        session.own_events().len(),
        2,
        "events after the inherited cut are own events"
    );
    assert!(!session.is_own_seq(SessionSeq::new(0)));
    assert!(session.is_own_seq(SessionSeq::new(1)));

    // 已经是 end-seed 结尾的恢复日志不再补一条
    let events = vec![
        event_at(0, user_input("u1", "a")),
        event_at(1, log_input(end_seed_payload(false))),
    ];
    let data = harness.data_with_events("s-restore-2", true, events, SessionLogOffset::new(1));
    let session = harness
        .sessions
        .prepare(data, ConstructionMode::Restore)
        .expect("restore accepts a log already ending in session/end-seed");
    assert_eq!(session.seq().get(), 2);
}

/// 追加 B（§12 口径补记 2）：`Create` 对同形状（seeded + 切点 < 末位 + 无标记）仍拒，码 `session.inherited_cut`；
/// 带标记的切点在 `Create` 下通过。
#[test]
fn p1_01_ac4_create_cut_rejects_unmarked_seeded_prefix() {
    let harness = setup_store();
    let events = vec![
        event_at(0, user_input("u1", "a")),
        event_at(1, user_input("u2", "b")),
    ];
    let data = harness.data_with_events("s-bad-cut", true, events, SessionLogOffset::new(1));
    let err = harness
        .sessions
        .prepare(data, ConstructionMode::Create)
        .expect_err("create requires the cut to equal the log end or carry the marker");
    expect_error(&err, ErrorCode::InheritedCut, &["1", "2"]);
    assert!(
        err.message().contains("cut 1"),
        "message carries the cut: {}",
        err.message()
    );
    assert!(
        err.message().contains("log length 2"),
        "message carries the log length: {}",
        err.message()
    );

    // 带标记的切点在 Create 下通过；first_lifecycle_seq = 继承切点
    let events = vec![
        event_at(0, user_input("u1", "a")),
        event_at(1, log_input(end_seed_payload(true))),
    ];
    let data = harness.data_with_events("s-marked-cut", true, events, SessionLogOffset::new(1));
    let session = harness
        .sessions
        .prepare(data, ConstructionMode::Create)
        .expect("a marked inherited cut is accepted by create");
    assert_eq!(
        session.seq().get(),
        2,
        "the tagged marker already sits at the cut"
    );
    assert_eq!(session.first_live_seq().get(), 2);
    assert_eq!(session.first_lifecycle_seq().get(), 1);

    // Create 对一个无 forks 的普通日志也会在末尾补 session/end-seed（非空、未 seeded）
    let events = vec![event_at(0, user_input("u1", "a"))];
    let data = harness.data_with_events("s-plain-create", false, events, SessionLogOffset::new(0));
    let session = harness
        .sessions
        .prepare(data, ConstructionMode::Create)
        .expect("create accepts unseeded data");
    assert_eq!(
        session.seq().get(),
        2,
        "non-empty unseeded data is closed with session/end-seed"
    );
    assert_eq!(
        session
            .event_at(SessionSeq::new(1))
            .expect("marker")
            .type_name(),
        "session/end-seed"
    );
    assert_eq!(session.first_lifecycle_seq().get(), 1);
}

/// AC4：只读数据上 append 回 `session.data_readonly`（§6.7）。
#[test]
fn p1_01_ac4_data_readonly_append_rejected() {
    let header = build_session_header(
        &SessionId::new("s-ro").expect("id"),
        &SessionHeaderMeta::default(),
    )
    .expect("header");
    let data = ArraySessionData::readonly(header, SessionLogOffset::new(0), Vec::new());
    let err = SessionData::append(&data, &[]).expect_err("read-only data refuses append");
    expect_error(&err, ErrorCode::DataReadonly, &["s-ro", "read-only"]);
    // 只读数据照样能读
    assert_eq!(ReadonlySessionData::seq(&data).get(), 0);
    assert!(ReadonlySessionData::is_empty(&data));
}

/// AC4：状态表的三个码 —— 未注册键（`tool_history` 路径）、类型不符、版本冲突；以及一致读快照。
#[test]
fn p1_01_ac4_state_unregistered_and_type_mismatch() {
    let harness = setup_store();
    let data = harness.create_data("s-state");
    let view = data.readonly_view();

    // 类型不符：requestHeader 注册的是 Option<Rc<EpochHeader>>，按 u64 读 → state_type_mismatch
    let err = harness
        .data_service
        .get_state::<u64>(&*view, "requestHeader")
        .expect_err("reading a registered key at the wrong type is refused");
    expect_error(
        &err,
        ErrorCode::StateTypeMismatch,
        &["requestHeader", "EpochHeader", "u64"],
    );

    // 未注册的键：类型化读回 None（不报错）；一致性快照里也没有它
    assert!(harness
        .data_service
        .get_state::<u64>(&*view, "no-such-key")
        .expect("unknown keys read as none")
        .is_none());
    let snapshot = harness
        .data_service
        .get_states(&*view, Some(&["no-such-key"]));
    assert!(snapshot.states.is_empty());
    assert!(
        snapshot.as_of_seq.is_none(),
        "an empty log has no as-of seq"
    );

    // `tool_history()` 在状态未注册时回 state_unregistered（独立会话）
    let bare = dsh_core::session_data::SessionDataService::new();
    let id = SessionId::new("s-bare").expect("id");
    let bare_data = block_on(bare.create(&id, None)).expect("data");
    let session =
        Session::from_data(Rc::clone(&bare_data), ConstructionMode::Create).expect("session");
    let err = session
        .tool_history()
        .expect_err("no toolHistory state is registered");
    expect_error(
        &err,
        ErrorCode::StateUnregistered,
        &["s-bare", "toolHistory"],
    );

    // 有注册表时的 snapshot：三个键都读、as_of_seq 指到最后一条事件
    let (session, _entered) = harness.open_session("s-state-read");
    append_and_check(
        &session,
        log_input(request_header_payload(
            "p",
            "m",
            vec![tool_schema("read")],
            dsh_core::session::RequestHeaderReason::Initial,
            false,
        )),
        &[],
    );
    let view = session.readonly_view();
    let snapshot = harness.data_service.get_states(&*view, None);
    assert_eq!(snapshot.as_of_seq, Some(SessionSeq::new(0)));
    let keys: Vec<&str> = snapshot.meta.keys().map(String::as_str).collect();
    assert_eq!(keys, vec!["requestContext", "requestHeader", "toolHistory"]);
    assert!(snapshot
        .meta
        .values()
        .all(|meta| meta.registered && !meta.error));
    let header = (*snapshot
        .value::<RequestHeaderState>("requestHeader")
        .expect("typed snapshot value"))
    .as_ref()
    .cloned()
    .expect("header present");
    assert_eq!(header.config.provider, "p");
    assert_eq!(header.tools.as_ref().map(Vec::len), Some(1));
    // 选键读只给选中的键
    let selected = harness
        .data_service
        .get_states(&*view, Some(&["toolHistory"]));
    assert_eq!(selected.meta.len(), 1);
    assert!(selected.meta.contains_key("toolHistory"));
}

/// AC4：状态表版本冲突（`session.state_version_conflict`，消息带 key 与两边版本）。
#[test]
fn p1_01_ac4_state_version_conflict() {
    let harness = setup_store();
    // 插件已经把 requestHeader 注册在 stateVersion = none；再以 stateVersion = 1 注册同一 key → 冲突
    let err = harness
        .data_service
        .register_state(
            SessionStateDefinition::<u64>::new(
                "requestHeader",
                |_header, _inherited| 0u64,
                |state: &u64, _event| Ok(*state),
            )
            .with_state_version(1),
        )
        .expect_err("a live generation at another stateVersion refuses to be shared");
    expect_error(
        &err,
        ErrorCode::StateVersionConflict,
        &["requestHeader", "none", "1"],
    );

    // 版本一致的重复注册共享同一代（引用计数）
    let register = |service: &dsh_core::session_data::SessionDataService| {
        service
            .register_state(
                SessionStateDefinition::<u64>::new(
                    "custom-counter",
                    |_header, _inherited| 0u64,
                    |state: &u64, _event| Ok(*state + 1),
                )
                .with_state_version(2),
            )
            .expect("register")
    };
    let first = register(&harness.data_service);
    let second = register(&harness.data_service);
    assert_eq!(first.key(), "custom-counter");
    first.dispose();
    // 还有一个活注册 → 该代仍在推进（registered 仍为 true）
    let (session, _entered) = harness.open_session("s-version");
    append_and_check(&session, user_input("u1", "a"), &[]);
    let view = session.readonly_view();
    let entry = harness
        .data_service
        .get_state::<u64>(&*view, "custom-counter")
        .expect("read")
        .expect("entry");
    assert_eq!(*entry.value, 1, "the shared generation is still advancing");
    assert!(entry.meta.registered);
    assert_eq!(entry.meta.state_version, Some(2));
    second.dispose();
    first.dispose(); // 幂等
    let entry = harness
        .data_service
        .get_state::<u64>(&*view, "custom-counter")
        .expect("read")
        .expect("entry");
    assert!(
        !entry.meta.registered,
        "after the final release the generation is frozen"
    );
    assert_eq!(
        *entry.value, 1,
        "a frozen generation keeps its accepted state"
    );

    // 另一个 stateVersion 与活代不同也算冲突（反向：先有 Some(2) 再以 Some(3)）
    let _live = register(&harness.data_service);
    let err = harness
        .data_service
        .register_state(
            SessionStateDefinition::<u64>::new(
                "custom-counter",
                |_header, _inherited| 0u64,
                |state: &u64, _event| Ok(*state + 1),
            )
            .with_state_version(3),
        )
        .expect_err("version 3 cannot share a live generation at version 2");
    expect_error(
        &err,
        ErrorCode::StateVersionConflict,
        &["custom-counter", "2", "3"],
    );
}

/// AC4：store 生命周期码（重复 id、已挂载、不在 store、已公告、未公告、已 detach）。
#[test]
fn p1_01_ac4_store_lifecycle_codes() {
    let harness = setup_store();
    let (session, entered) = harness.open_session("s-life");

    // 未公告就 append（已 enter、公告未开始）→ not_announced
    let data = harness.create_data("s-life-2");
    let pending = harness
        .sessions
        .prepare(data, ConstructionMode::Create)
        .expect("prepare");
    let _pending_entered = harness.sessions.enter(pending.clone()).expect("enter");
    let err = pending
        .append(user_input("u1", "x"))
        .expect_err("unannounced append is refused");
    expect_error(&err, ErrorCode::NotAnnounced, &["s-life-2"]);

    // 已公告过 → already_announced
    let err = harness
        .sessions
        .announce(&session)
        .expect_err("double announce");
    expect_error(&err, ErrorCode::AlreadyAnnounced, &["s-life"]);

    // 重复 id → store_duplicate_id（prepare 与 enter 各自查一次）
    let dup = harness.create_data("s-life");
    let err = harness
        .sessions
        .prepare(dup, ConstructionMode::Create)
        .expect_err("duplicate id at prepare");
    expect_error(&err, ErrorCode::StoreDuplicateId, &["s-life"]);
    let dup_session = Session::from_data(harness.create_data("s-life"), ConstructionMode::Create)
        .expect("session");
    let err = harness
        .sessions
        .enter(dup_session)
        .expect_err("duplicate id at enter");
    expect_error(&err, ErrorCode::StoreDuplicateId, &["s-life"]);

    // 已挂到别的 store → already_attached
    let other = setup_store();
    let err = other
        .sessions
        .enter(session.clone())
        .expect_err("already attached");
    expect_error(&err, ErrorCode::AlreadyAttached, &["s-life"]);

    // detach 之后 append / flush → not_live
    entered.detach();
    let err = session
        .append(user_input("u2", "x"))
        .expect_err("detached append is refused");
    expect_error(&err, ErrorCode::NotLive, &["s-life"]);
    assert_eq!(session.seq().get(), 0, "no append after detach");
    let err = block_on(harness.sessions.flush(&session)).expect_err("detached flush is refused");
    expect_error(&err, ErrorCode::NotLive, &["s-life"]);
    let err = harness
        .sessions
        .announce(&session)
        .expect_err("detached announce is refused");
    expect_error(&err, ErrorCode::NotLive, &["s-life"]);
    // 幂等：重复 detach 安全
    entered.detach();
    assert_eq!(
        harness.sessions.list().len(),
        1,
        "only the pending session is still live"
    );
}

/// AC4 / §6.8：在 append 的发布过程中再 append → `session.reentrant_append`（id + 两个 seq）。
#[test]
fn p1_01_ac4_reentrant_append_during_publication() {
    let harness = setup_store();
    let (session, _entered) = harness.open_session("s-reenter");
    let nested_error: Rc<RefCell<Option<DshError>>> = Rc::new(RefCell::new(None));
    let nested_session = session.clone();
    let slot = nested_error.clone();
    let listener = on_session_event(&harness.root, move |_session, event| {
        if event.type_name() == "user/message" {
            match nested_session.append(user_input("nested", "inside publication")) {
                Ok(_) => panic!("a reentrant append must be rejected"),
                Err(err) => *slot.borrow_mut() = Some(err),
            }
        }
        Ok(())
    })
    .expect("register reentrant listener");
    let event = session
        .append(user_input("u1", "outer"))
        .expect("the outer append succeeds");
    assert_eq!(event.seq, SessionSeq::new(0));
    let err = nested_error
        .borrow()
        .clone()
        .expect("the nested append ran and was rejected");
    expect_error(
        &err,
        ErrorCode::ReentrantAppend,
        &["s-reenter", "seq 1", "seq 0"],
    );
    assert_eq!(
        session.seq().get(),
        1,
        "the rejected nested append left no event"
    );
    block_on(listener.dispose());

    // 批发布过程中同样拒（`current_batch_publication` 指出正在派发的那条）
    let batch_errors: Rc<RefCell<Vec<DshError>>> = Rc::new(RefCell::new(Vec::new()));
    let batch_publications: Rc<RefCell<Vec<Option<SessionSeq>>>> =
        Rc::new(RefCell::new(Vec::new()));
    let nested_session = session.clone();
    let errors_slot = batch_errors.clone();
    let publications_slot = batch_publications.clone();
    let listener = on_session_event(&harness.root, move |session, _event| {
        publications_slot
            .borrow_mut()
            .push(session.current_batch_publication().map(|event| event.seq));
        if let Err(err) = nested_session.append(user_input("nested2", "inside batch publication")) {
            errors_slot.borrow_mut().push(err);
        }
        Ok(())
    })
    .expect("register batch listener");
    let events = append_batch_and_check(
        &session,
        vec![user_input("u2", "one"), user_input("u3", "two")],
        &[],
    );
    assert_eq!(events.len(), 2);
    let errors = batch_errors.borrow();
    assert_eq!(
        errors.len(),
        2,
        "each dispatched event rejects a nested append"
    );
    for err in errors.iter() {
        assert_eq!(err.code(), ErrorCode::ReentrantAppend, "{err}");
    }
    let publications = batch_publications.borrow();
    let last_two: Vec<Option<SessionSeq>> =
        publications.iter().rev().take(2).rev().cloned().collect();
    assert_eq!(
        last_two,
        vec![Some(SessionSeq::new(1)), Some(SessionSeq::new(2))],
        "current_batch_publication names the event being dispatched"
    );
    block_on(listener.dispose());
}

/// AC4：内存 provider 的 `open` / `fork` 一律拒（`session.data_unavailable`，消息点名 P1-02）；
/// 服务卸载（过期）之后 `create` / `open` 在任何访问之前拒。
#[test]
fn p1_01_ac4_memory_open_and_fork_unavailable() {
    let harness = setup_store();
    let id = SessionId::new("s-open").expect("id");
    let err = block_on(harness.data_service.open(&id, OpenMode::Read))
        .expect_err("the memory provider has no open");
    expect_error(
        &err,
        ErrorCode::DataUnavailable,
        &["s-open", "open", "P1-02"],
    );
    let err = block_on(harness.data_service.open(&id, OpenMode::Write))
        .expect_err("the memory provider has no open (write)");
    expect_error(&err, ErrorCode::DataUnavailable, &["write", "P1-02"]);

    let data = harness.create_data("s-fork");
    let child = SessionId::new("s-child").expect("id");
    let err = block_on(data.fork(&child, SessionSeq::new(0))).expect_err("memory fork is refused");
    expect_error(
        &err,
        ErrorCode::DataUnavailable,
        &["s-fork", "fork", "s-child", "P1-02"],
    );

    // 服务过期（插件 fiber 卸载）之后：create / open 在任何存储访问之前拒
    let service = harness.data_service.clone();
    block_on(harness.data_fiber.dispose());
    let err = block_on(service.create(&id, None)).expect_err("an expired service creates nothing");
    expect_error(
        &err,
        ErrorCode::DataUnavailable,
        &["s-open", "create", "unloaded"],
    );
    let err =
        block_on(service.open(&id, OpenMode::Read)).expect_err("an expired service opens nothing");
    expect_error(
        &err,
        ErrorCode::DataUnavailable,
        &["s-open", "open", "unloaded"],
    );
    // 过期之后登记新状态也拒（冻结世代）
    let err = service
        .register_state(SessionStateDefinition::<u64>::new(
            "late-key",
            |_header, _inherited| 0u64,
            |state: &u64, _event| Ok(*state),
        ))
        .expect_err("an expired service registers nothing");
    expect_error(&err, ErrorCode::DataUnavailable, &["late-key", "unloaded"]);
}

/// AC4：推进次序契约（§6.3）—— 状态推进在 `session/event` 监听之前完成，
/// 监听里读 `request_header()` / `tool_history()` / `request_context()` 拿到的是**含本次事件**的状态。
#[test]
fn p1_01_ac4_state_advance_order_before_event_listeners() {
    let harness = setup_store();
    let (session, _entered) = harness.open_session("s-order");
    let seen_header: Rc<RefCell<Option<(String, String, usize)>>> = Rc::new(RefCell::new(None));
    let seen_context: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    let header_slot = seen_header.clone();
    let context_slot = seen_context.clone();
    let listener = on_session_event(&harness.root, move |session, event| {
        match event.type_name() {
            "request/header" => {
                let header = session
                    .request_header()
                    .expect("read header in listener")
                    .expect("the state already includes this event");
                let history = session
                    .tool_history()
                    .expect("read tool history in listener");
                *header_slot.borrow_mut() = Some((
                    header.config.provider.clone(),
                    header.config.model.clone(),
                    history.tools.len(),
                ));
            }
            "request/context" => {
                let context = session
                    .request_context()
                    .expect("read context in listener")
                    .expect("the state already includes this event");
                *context_slot.borrow_mut() =
                    Some(format!("{}:{}", context.provider, context.model));
            }
            _ => {}
        }
        Ok(())
    })
    .expect("register order listener");

    append_and_check(
        &session,
        log_input(request_header_payload(
            "p1",
            "m1",
            vec![tool_schema("read")],
            dsh_core::session::RequestHeaderReason::Initial,
            false,
        )),
        &[],
    );
    assert_eq!(
        seen_header.borrow().clone(),
        Some(("p1".to_string(), "m1".to_string(), 1)),
        "the listener sees the state including the event it is being notified of"
    );
    append_and_check(
        &session,
        log_input(request_context_payload("p2", "m2")),
        &[],
    );
    assert_eq!(seen_context.borrow().clone(), Some("p2:m2".to_string()));
    block_on(listener.dispose());
}

/// AC4 / §10.4：诊断计数 —— 卸载注册了监听的 fiber 后，四个事件的监听数回到装载前的值。
#[test]
fn p1_01_ac4_diagnostics_listener_counts_reset() {
    let harness = setup_store();
    let baseline = harness.sessions.diagnostics();
    assert_eq!(
        (
            baseline.live_sessions,
            baseline.log_events,
            baseline.created_listeners,
            baseline.disposed_listeners,
            baseline.event_listeners,
            baseline.flush_listeners
        ),
        (0, 0, 0, 0, 0, 0)
    );

    let (session, _entered) = harness.open_session("s-diag");
    let fiber = harness
        .root
        .inject(Inject::none(), |ctx| {
            Box::pin(async move {
                let _disposers = subscribe_all(&ctx);
                Ok(())
            })
        })
        .expect("inject listener fiber");
    block_on(fiber.await_settled()).expect("listener fiber active");
    let with_listeners = harness.sessions.diagnostics();
    assert_eq!(
        (
            with_listeners.created_listeners,
            with_listeners.disposed_listeners,
            with_listeners.event_listeners,
            with_listeners.flush_listeners
        ),
        (1, 1, 1, 1),
        "all four session/* listener tables carry one listener"
    );
    assert_eq!(with_listeners.live_sessions, 1);

    append_and_check(&session, user_input("u1", "x"), &[]);
    let with_events = harness.sessions.diagnostics();
    assert_eq!(with_events.log_events, 1);
    assert_eq!(with_events.sessions.len(), 1);
    assert_eq!(with_events.sessions[0].id.as_str(), "s-diag");
    assert_eq!(with_events.sessions[0].surface_nodes, 1);
    assert_eq!(with_events.sessions[0].derived_messages, 1);

    // 卸载注册了监听的 fiber → 四个计数回到装载前的值（= 0）
    block_on(fiber.dispose());
    let after_unload = harness.sessions.diagnostics();
    assert_eq!(after_unload.created_listeners, baseline.created_listeners);
    assert_eq!(after_unload.disposed_listeners, baseline.disposed_listeners);
    assert_eq!(after_unload.event_listeners, baseline.event_listeners);
    assert_eq!(after_unload.flush_listeners, baseline.flush_listeners);
    assert_eq!(
        after_unload.live_sessions, 1,
        "unloading listeners does not touch live sessions"
    );
    assert_eq!(after_unload.log_events, 1);
}

/// AC4 / §10.4：在**已 dispose 的 ctx** 上注册四个订阅入口都失败，且四个监听计数不变
/// （「入表」与「取清理句柄」同一步的历史回归：先入表再 `ctx.effect` 会留下清理不了的孤儿监听）。
#[test]
fn p1_01_ac4_subscription_on_disposed_ctx_leaves_no_listeners() {
    let harness = setup_store();
    let baseline = harness.sessions.diagnostics();
    let (session, _entered) = harness.open_session("s-disposed-ctx");
    let disposed_ctx: Rc<RefCell<Option<Context>>> = Rc::new(RefCell::new(None));
    let slot = disposed_ctx.clone();
    let fiber = harness
        .root
        .inject(Inject::none(), move |ctx| {
            *slot.borrow_mut() = Some(ctx);
            Box::pin(async { Ok(()) })
        })
        .expect("inject ctx holder");
    block_on(fiber.await_settled()).expect("holder active");
    block_on(fiber.dispose());
    let ctx = disposed_ctx
        .borrow()
        .clone()
        .expect("the inject closure captured its ctx");
    assert!(
        ctx.effect("probe", |_scope| Ok(cordis_core::Disposer::noop()))
            .is_err(),
        "an effect on a disposed ctx is rejected"
    );

    let created_err = dsh_core::session_store::on_session_created(&ctx, |_session| Ok(()))
        .expect_err("subscription on a disposed ctx must fail");
    let disposed_err = dsh_core::session_store::on_session_disposed(&ctx, |_session| Ok(()))
        .expect_err("subscription on a disposed ctx must fail");
    let event_err = dsh_core::session_store::on_session_event(&ctx, |_session, _event| Ok(()))
        .expect_err("subscription on a disposed ctx must fail");
    let flush_err =
        dsh_core::session_store::on_session_flush(&ctx, |_session| Box::pin(async { Ok(()) }))
            .expect_err("subscription on a disposed ctx must fail");
    for err in [created_err, disposed_err, event_err, flush_err] {
        assert_eq!(
            err.code,
            cordis_core::ErrorCode::LifecycleInactiveEffect,
            "the rejection is the kernel's inactive-effect gate: {err}"
        );
    }

    let after = harness.sessions.diagnostics();
    assert_eq!(
        (
            after.created_listeners,
            after.disposed_listeners,
            after.event_listeners,
            after.flush_listeners
        ),
        (
            baseline.created_listeners,
            baseline.disposed_listeners,
            baseline.event_listeners,
            baseline.flush_listeners
        ),
        "a rejected subscription must leave all four listener counts unchanged"
    );
    assert_eq!(
        (
            after.created_listeners,
            after.disposed_listeners,
            after.event_listeners,
            after.flush_listeners
        ),
        (0, 0, 0, 0)
    );
    assert_eq!(after.live_sessions, 1);
    // 会话照常可用（失败的注册没有污染监听表）
    append_and_check(&session, user_input("u1", "still fine"), &[]);
    assert!(!block_on(harness.sessions.flush(&session)).expect("no flush listeners"));
}

/// AC4：运行期错误消息可读（码 + 消息片段；消息回答「哪条事件 / 违反哪条规则 / 期望值」）。
#[test]
fn p1_01_ac4_runtime_error_messages_readable() {
    let harness = setup_store();
    let (session, entered) = harness.open_session("s-msg");

    // 未知类型：类型名 + seq + hint
    let err = session
        .append(log_input(bogus_payload()))
        .expect_err("unknown type");
    assert!(err.message().contains("bogus/event"));
    assert!(err.message().contains("seq 0"));
    assert!(err.message().contains("ignorable"));

    // 表面守卫：节点 0 保护带事件类型 + seq
    append_and_check(&session, system_input("sys", "prompt"), &[]);
    let err = session
        .append(replace_input(user_payload("u1", "cover"), 0, 0, &[0]))
        .expect_err("node 0 protection");
    assert_eq!(err.code(), ErrorCode::SurfaceHead);
    assert!(err.message().contains("system/message"));
    assert!(
        err.message().contains("seq 1"),
        "the rejected event's seq: {}",
        err.message()
    );
    assert!(err.message().contains("node 0"));

    // 状态类型不符：key + 两边类型
    let view = session.readonly_view();
    let err = harness
        .data_service
        .get_state::<u64>(&*view, "toolHistory")
        .expect_err("type mismatch");
    assert!(err.message().contains("toolHistory"));
    assert!(err.message().contains("u64"));

    // 生命周期码的消息都带 id
    let err = harness
        .sessions
        .enter(session.clone())
        .expect_err("duplicate id");
    assert!(err.message().contains("s-msg"));
    let err = harness
        .sessions
        .announce(&session)
        .expect_err("already announced");
    assert!(err.message().contains("s-msg"));
    entered.detach();
    let err = block_on(harness.sessions.flush(&session)).expect_err("not live");
    assert!(err.message().contains("s-msg"));

    // request_header 状态读回的值是规范化快照（不是原始 header 文本）
    let (session, _entered) = harness.open_session("s-msg-2");
    append_and_check(
        &session,
        log_input(request_header_payload(
            "p",
            "m",
            Vec::new(),
            dsh_core::session::RequestHeaderReason::Initial,
            false,
        )),
        &[],
    );
    let header: Rc<EpochHeader> = session.request_header().expect("read").expect("present");
    assert_eq!(header.config.provider, "p");
    // 状态定义可直接注册到裸服务上（公开面可达）
    let service = dsh_core::session_data::SessionDataService::new();
    let handle = service
        .register_state(request_header_state_definition())
        .expect("register requestHeader on a bare service");
    assert_eq!(handle.key(), "requestHeader");
    handle.dispose();
}
