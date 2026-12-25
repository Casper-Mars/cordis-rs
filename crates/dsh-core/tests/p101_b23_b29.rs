//! 行为账本 P101-B23 – P101-B29（附录 D 的行 ↔ 具名用例）。

mod support;

use std::rc::Rc;

use dsh_core::error::{DshError, ErrorCode};
use dsh_core::scope::ScopeKey;
use dsh_core::session::{
    CoreEvent, EventInput, EventPayload, RequestHeaderReason, SessionHeader, SessionLogOffset,
    SessionSeq,
};
use dsh_core::session_data::{ReadonlySessionData, SessionStateDefinition};
use dsh_core::session_store::{
    on_session_disposed, on_session_event, on_session_flush, SessionsService,
};
use support::runtime::*;
use support::OffloadProjection;

/// P101-B23：`session/flush` 返回参与数、失败传播（`session-store/src/index.ts` flush）。
#[test]
fn p101_b23_flush_participation() {
    let harness = setup_store();
    let (session, _entered) = harness.open_session("s-b23");
    assert!(
        !block_on(harness.sessions.flush(&session)).expect("no listeners"),
        "0 participants → false"
    );

    let settled = Rc::new(std::cell::Cell::new(0usize));
    let counter = settled.clone();
    let ok = on_session_flush(&harness.root, move |_session| {
        let counter = counter.clone();
        Box::pin(async move {
            counter.set(counter.get() + 1);
            Ok(())
        })
    })
    .expect("register ok flush listener");
    let counter = settled.clone();
    let ok2 = on_session_flush(&harness.root, move |_session| {
        let counter = counter.clone();
        Box::pin(async move {
            counter.set(counter.get() + 1);
            Ok(())
        })
    })
    .expect("register second flush listener");
    assert!(block_on(harness.sessions.flush(&session)).expect("2 participants"));
    assert_eq!(settled.get(), 2);

    // 先登记一个失败监听：第一个失败上抛，其余监听仍结算
    let original = DshError::new(ErrorCode::NotJson, "first flush failure");
    let failed = original.clone();
    let bad = on_session_flush(&harness.root, move |_session| {
        let error = failed.clone();
        Box::pin(async move { Err(error) })
    })
    .expect("register failing flush listener");
    let err = block_on(harness.sessions.flush(&session)).expect_err("failure propagates");
    assert_eq!(err.code(), ErrorCode::NotJson);
    assert_eq!(err.message(), "first flush failure");
    assert_eq!(settled.get(), 4, "both succeeding listeners still settled");
    let logs = harness.root.logger_service().history(50);
    assert!(logs
        .iter()
        .any(|message| message.content.contains("session/flush listener #2 failed")));
    block_on(bad.dispose());
    block_on(ok.dispose());
    block_on(ok2.dispose());
    assert!(!block_on(harness.sessions.flush(&session)).expect("no listeners again"));
}

/// P101-B24：监听失败隔离（append 仍成功；`invokeContainedSessionObservers`）。
#[test]
fn p101_b24_listener_containment() {
    let harness = setup_store();
    let (session, entered) = harness.open_session("s-b24");
    let failing = on_session_event(&harness.root, |_session, _event| {
        Err(DshError::new(ErrorCode::NotJson, "event listener throws"))
    })
    .expect("register failing event listener");
    let panicking = on_session_event(&harness.root, |_session, _event| {
        panic!("event listener panics on purpose");
    })
    .expect("register panicking event listener");
    let hitting = Rc::new(std::cell::Cell::new(0usize));
    let counter = hitting.clone();
    let healthy = on_session_event(&harness.root, move |_session, _event| {
        counter.set(counter.get() + 1);
        Ok(())
    })
    .expect("register healthy event listener");

    let event = session
        .append(user_input("u1", "committed anyway"))
        .expect("append survives listeners");
    assert_eq!(event.seq.get(), 0);
    assert_eq!(session.seq().get(), 1, "the log grew");
    assert_eq!(
        hitting.get(),
        1,
        "later listeners still run after a failing one"
    );
    let logs = harness.root.logger_service().history(100);
    assert!(logs
        .iter()
        .any(|message| message.content.contains("session/event listener threw")));
    assert!(logs
        .iter()
        .any(|message| message.content.contains("session/event listener panicked")));

    // disposed 监听失败也只记 warn：detach 仍完成
    let disposed = on_session_disposed(&harness.root, |_session| {
        Err(DshError::new(
            ErrorCode::NotJson,
            "disposed listener throws",
        ))
    })
    .expect("register failing disposed listener");
    let seen = Rc::new(std::cell::Cell::new(0usize));
    let counter = seen.clone();
    let healthy_disposed = on_session_disposed(&harness.root, move |_session| {
        counter.set(counter.get() + 1);
        Ok(())
    })
    .expect("register healthy disposed listener");
    entered.detach();
    assert_eq!(seen.get(), 1, "later disposed listeners still run");
    let logs = harness.root.logger_service().history(200);
    assert!(logs
        .iter()
        .any(|message| message.content.contains("session/disposed listener threw")));

    block_on(failing.dispose());
    block_on(panicking.dispose());
    block_on(healthy.dispose());
    block_on(disposed.dispose());
    block_on(healthy_disposed.dispose());
}

/// P101-B25：作用域准入真值表（同键 / 祖先 / 下播不收 / 未打标全收；`scope/src/index.ts` scopeTarget）。
#[test]
fn p101_b25_scope_admission_truth_table() {
    // 无标记 → 任意会话都收
    assert_eq!(
        scope_admission_row(None, Some(ScopeKey::new()), None, None),
        1
    );
    // 同键 → 收
    let key = ScopeKey::new();
    assert_eq!(
        scope_admission_row(None, Some(key.clone()), None, Some(key)),
        1
    );
    // 祖先监听 → 收后代
    let ancestor = ScopeKey::new();
    assert_eq!(
        scope_admission_row(
            Some(ancestor.clone()),
            Some(ScopeKey::new()),
            None,
            Some(ancestor)
        ),
        1
    );
    // 后代监听 → 不收祖先
    let parent = ScopeKey::new();
    assert_eq!(
        scope_admission_row(
            None,
            Some(parent.clone()),
            Some(parent),
            Some(ScopeKey::new())
        ),
        0
    );
    // 不同支 → 互不收
    assert_eq!(
        scope_admission_row(None, Some(ScopeKey::new()), None, Some(ScopeKey::new())),
        0
    );
    // 未打标的会话：只有无标记的监听收
    assert_eq!(scope_admission_row(None, None, None, None), 1);
    assert_eq!(
        scope_admission_row(None, None, None, Some(ScopeKey::new())),
        0
    );
}

/// P101-B26：可见面 ⊆ 已落日志（性质 + 固定种子随机序列；`properties.spec.ts` → A1）。
#[test]
fn p101_b26_visible_subset_of_logged() {
    use dsh_core::session::SessionMessageProjection;
    let harness = setup_store();
    let (session, _entered) = harness.open_session("s-b26");
    append_and_check(&session, system_input("sys", "prompt"), &[]);
    append_and_check(&session, user_input("u1", "hello"), &[]);
    append_and_check(&session, assistant_input("a1", ""), &[]);
    append_and_check(&session, log_input(attempt_payload(0, 0)), &[]);
    let projections: Vec<Rc<dyn SessionMessageProjection>> = Vec::new();
    assert_visible_subset_of_logged(&session);
    assert_log_only_events_not_visible(&session);
    assert_derived_cache_matches_scratch(&session, &projections);
    // 固定种子的随机序列：200 步，每步之后 A1–A5
    property_run(20_261_225, 200);
}

/// P101-B27：被拒的 append 不改可见面（`append.spec.ts` 的拒绝段 → A3）。
#[test]
fn p101_b27_rejected_append_leaves_surface() {
    let harness = setup_store();
    let (session, _entered) = harness.open_session("s-b27");
    append_and_check(&session, system_input("sys", "prompt"), &[]);
    append_and_check(&session, user_input("u1", "hello"), &[]);
    append_and_check(&session, tool_result_input("t1", "c1", "ok"), &[]);

    // 写入边界：未知类型
    assert_rejected_append_leaves_view_unchanged(
        &session,
        bad_unknown_candidate(),
        ErrorCode::UnknownEventType,
    );
    // 写入边界：不是无损 JSON
    let negative_zero = serde_json::Number::from_f64(-0.0).expect("finite");
    assert_rejected_append_leaves_view_unchanged(
        &session,
        log_input(EventPayload::Opaque {
            type_name: "todo/write".to_string(),
            data: serde_json::json!({ "ratio": negative_zero }),
        }),
        ErrorCode::NotJson,
    );
    // 表面元数据：replace 的两端越界
    assert_rejected_append_leaves_view_unchanged(
        &session,
        replace_input(user_payload("u9", "x"), 77, 77, &[77]),
        ErrorCode::SurfaceMetadata,
    );
    // 表面守卫：节点 0 保护
    assert_rejected_append_leaves_view_unchanged(
        &session,
        replace_input(user_payload("u9", "x"), 0, 0, &[0]),
        ErrorCode::SurfaceHead,
    );
    // 表面守卫：源事件没覆盖被遮蔽节点（节点 1 = user seq 1）
    assert_rejected_append_leaves_view_unchanged(
        &session,
        replace_input(user_payload("u9", "x"), 1, 1, &[0]),
        ErrorCode::SurfaceReplace,
    );
    // 表面守卫：tool/result 只许改 content（把 turn 改掉）
    let mut rewritten = tool_result_payload("t1", "c1", false, "rewritten");
    if let EventPayload::Core(CoreEvent::ToolResult(payload)) = &mut rewritten {
        payload.turn = 9;
    }
    assert_rejected_append_leaves_view_unchanged(
        &session,
        replace_input(rewritten, 2, 2, &[2]),
        ErrorCode::ToolResultRewrite,
    );
    // 消息形状：role 与事件类型不符
    let mut wrong_role = user_message("u9", "wrong role");
    wrong_role.role = dsh_core::values::MessageRole::Assistant;
    assert_rejected_append_leaves_view_unchanged(
        &session,
        append_input(EventPayload::Core(CoreEvent::UserMessage(wrong_role))),
        ErrorCode::MessageShape,
    );
    // 批里含非法成员：整批不改可见面
    let before = snapshot(&session);
    let err = session
        .append_batch(vec![user_input("u10", "ok"), log_input(bogus_payload())])
        .expect_err("bad batch member");
    assert_eq!(err.code(), ErrorCode::UnknownEventType);
    assert_eq!(snapshot(&session), before);
    // 之后仍可正常追加
    append_and_check(&session, user_input("u2", "still fine"), &[]);
}

/// P101-B28：消息投影缝：缺投影即拒、投影改内容不改节点、卸载后拒读（`message-projections.spec.ts`）。
#[test]
fn p101_b28_message_projection_seam() {
    let harness = setup_store();
    // 本单元零个内置定义
    assert!(harness.sessions.message_projections().is_empty());
    // 没有注册投影时写 image/offload → projection_missing
    let (plain, _plain_entered) = harness.open_session("s-b28-plain");
    append_and_check(&plain, user_input("u1", "original"), &[]);
    let before = snapshot(&plain);
    let err = plain
        .append(log_input(image_offload_payload(0, "must be projected")))
        .expect_err("a type that needs a projection is refused without one");
    assert_eq!(err.code(), ErrorCode::ProjectionMissing, "{err}");
    assert!(err.message().contains("image/offload"));
    assert_eq!(
        snapshot(&plain),
        before,
        "the rejected event changes nothing"
    );

    // 注册投影：同类型重复注册即拒
    let disposer = harness
        .sessions
        .register_message_projection(Rc::new(OffloadProjection))
        .expect("register projection");
    assert_eq!(harness.sessions.message_projections().len(), 1);
    let err = harness
        .sessions
        .register_message_projection(Rc::new(OffloadProjection))
        .expect_err("duplicate projection type");
    assert_eq!(err.code(), ErrorCode::ProjectionDuplicate, "{err}");

    // 投影改内容不改节点成员，content_generation +1
    let (session, _entered) = harness.open_session("s-b28");
    let projections: Vec<Rc<dyn dsh_core::session::SessionMessageProjection>> =
        vec![Rc::new(OffloadProjection)];
    append_and_check(&session, user_input("u1", "original"), &projections);
    let before_view = session.surface().expect("surface");
    append_and_check(
        &session,
        log_input(image_offload_payload(0, "offloaded placeholder")),
        &projections,
    );
    let after_view = session.surface().expect("surface");
    assert_eq!(
        before_view.nodes, after_view.nodes,
        "a projection changes no node membership"
    );
    assert_eq!(
        after_view.content_generation,
        before_view.content_generation + 1
    );
    let derived = session.derive_messages().expect("derive");
    assert_eq!(derived.len(), 1, "the node count is unchanged");
    assert!(format!("{:?}", derived[0].content).contains("offloaded placeholder"));
    let original_event = session.event_at(SessionSeq::new(0)).expect("event");
    assert_eq!(
        session
            .derive_event_message(&original_event)
            .expect("derive single")
            .expect("message")
            .id
            .as_str(),
        "u1"
    );

    // 卸载定义之后：缓存过它的派生读都拒（projection_removed）
    block_on(disposer.dispose());
    assert_eq!(
        session.surface().expect_err("surface read refuses").code(),
        ErrorCode::ProjectionRemoved
    );
    assert_eq!(
        session
            .derive_messages()
            .expect_err("derive refuses")
            .code(),
        ErrorCode::ProjectionRemoved
    );
    assert_eq!(
        session
            .derive_event_message(&original_event)
            .expect_err("single derive refuses")
            .code(),
        ErrorCode::ProjectionRemoved
    );

    // 重新注册的是**另一个定义实例**：缓存过旧定义的会话仍然拒读（TS 的口径：恢复了定义也不会给半个结果，
    // 要读它得用带新定义重建的会话）。
    let again = harness
        .sessions
        .register_message_projection(Rc::new(OffloadProjection))
        .expect("re-register projection");
    assert_eq!(
        session.derive_messages().expect_err("still refuses").code(),
        ErrorCode::ProjectionRemoved
    );
    // 新会话用新注册的定义：投影照常生效
    let (fresh, _fresh_entered) = harness.open_session("s-b28-fresh");
    let projections: Vec<Rc<dyn dsh_core::session::SessionMessageProjection>> =
        vec![Rc::new(OffloadProjection)];
    append_and_check(&fresh, user_input("u1", "original"), &projections);
    append_and_check(
        &fresh,
        log_input(image_offload_payload(0, "offloaded again")),
        &projections,
    );
    let derived = fresh.derive_messages().expect("fresh session derives");
    assert!(format!("{:?}", derived[0].content).contains("offloaded again"));

    // 插件卸载（服务所在 fiber 释放）也会摘掉投影：读面再一次拒
    block_on(harness.sessions_fiber.dispose());
    assert_eq!(
        fresh
            .surface()
            .expect_err("reads refuse after the plugin unloads")
            .code(),
        ErrorCode::ProjectionRemoved
    );
    block_on(again.dispose());
}

/// P101-B29：状态表生命周期 + 转移失败停在原位（每键一次 warn；`state.spec.ts` / `state-map.spec.ts`）。
#[test]
fn p101_b29_state_map_lifecycle() {
    let harness = setup_store();
    let counter = harness
        .data_service
        .register_state(SessionStateDefinition::new(
            "counter",
            |_header: &SessionHeader, _inherited: SessionLogOffset| 0u64,
            |state: &u64, event: &dsh_core::session::SessionEvent| -> Result<u64, DshError> {
                if event.seq.get() == 2 {
                    return Err(DshError::new(
                        ErrorCode::LogCorrupt,
                        "counter exploded at seq 2",
                    ));
                }
                Ok(state + 1)
            },
        ))
        .expect("register counter");

    let (session, _entered) = harness.open_session("s-b29");
    append_and_check(&session, user_input("u1", "a"), &[]);
    append_and_check(&session, user_input("u2", "b"), &[]);
    // 第三条事件上 apply 失败：该键停在 seq 1，记下错误
    append_and_check(&session, user_input("u3", "c"), &[]);

    let view = session.readonly_view();
    let entry = harness
        .data_service
        .get_state::<u64>(&*view, "counter")
        .expect("read")
        .expect("entry");
    assert_eq!(*entry.value, 2, "the accepted prefix is kept");
    assert_eq!(entry.meta.seq, Some(SessionSeq::new(1)));
    assert!(entry.meta.error);
    assert!(entry.meta.registered);
    let recorded = entry.error.clone().expect("the thrown error is recorded");
    assert_eq!(recorded.code(), ErrorCode::LogCorrupt);
    assert!(recorded.message().contains("counter exploded at seq 2"));

    // 其它键不受影响：requestHeader 照常推进
    append_and_check(
        &session,
        log_input(request_header_payload(
            "p",
            "m",
            Vec::new(),
            RequestHeaderReason::Initial,
            false,
        )),
        &[],
    );
    let header = session.request_header().expect("read").expect("header");
    assert_eq!(header.config.model, "m");
    let history = session.tool_history().expect("tool history still advances");
    assert!(history.tools.is_empty());
    let entry = harness
        .data_service
        .get_state::<u64>(&*view, "counter")
        .expect("read")
        .expect("entry");
    assert_eq!(
        entry.meta.seq,
        Some(SessionSeq::new(1)),
        "a stopped key never advances again"
    );

    // 每键一次 warn
    let logs = harness.root.logger_service().history(200);
    let warnings = logs
        .iter()
        .filter(|message| {
            message
                .content
                .contains("state \"counter\" stopped at seq 1")
        })
        .count();
    assert_eq!(warnings, 1, "the stop is reported once per key");

    // 最后一次释放之后：该代冻结（可读、不再推进）
    counter.dispose();
    let entry = harness
        .data_service
        .get_state::<u64>(&*view, "counter")
        .expect("read")
        .expect("entry");
    assert!(!entry.meta.registered);
    assert_eq!(*entry.value, 2, "a frozen generation keeps its state");
    append_and_check(&session, user_input("u4", "d"), &[]);
    let entry = harness
        .data_service
        .get_state::<u64>(&*view, "counter")
        .expect("read")
        .expect("entry");
    assert_eq!(*entry.value, 2, "a frozen generation does not advance");
    assert_eq!(entry.meta.seq, Some(SessionSeq::new(1)));

    // 再注册同一 key：开新一代（从 init 重折叠整份日志）
    let fresh = harness
        .data_service
        .register_state(SessionStateDefinition::new(
            "counter",
            |_header: &SessionHeader, _inherited: SessionLogOffset| 0u64,
            |state: &u64, _event: &dsh_core::session::SessionEvent| Ok(state + 1),
        ))
        .expect("re-register counter");
    let entry = harness
        .data_service
        .get_state::<u64>(&*view, "counter")
        .expect("read")
        .expect("entry");
    assert!(entry.meta.registered);
    assert_eq!(
        *entry.value,
        session.seq().get(),
        "a new generation refolds the whole log from init"
    );

    // 释放之后保留的句柄仍按需折叠（`state_of`）
    fresh.dispose();
    append_and_check(&session, user_input("u5", "e"), &[]);
    let state = fresh
        .state_of(&*view)
        .expect("a retained handle still folds on demand");
    assert_eq!(*state, session.seq().get());

    // 未注册的键：类型化读回 None；选键快照跳过它
    assert!(harness
        .data_service
        .get_state::<u64>(&*view, "absent")
        .expect("read")
        .is_none());
    let snapshot = harness.data_service.get_states(&*view, Some(&["absent"]));
    assert!(snapshot.states.is_empty());
    let all = harness.data_service.get_states(&*view, None);
    assert!(all.meta.contains_key("requestHeader"));
    assert!(all.meta.contains_key("toolHistory"));
    assert!(all.meta.contains_key("counter"));
    assert_eq!(
        all.meta["counter"].seq,
        Some(SessionSeq::new(5)),
        "the retained handle advanced the released generation's cell on demand"
    );
}

/// 辅助：`SessionStateDefinition` 与 `SessionLogOffset` 的导入被用到（生命周期用例的类型面）。
#[test]
fn t2_b23_helpers() {
    let _service: Option<fn(&dsh_core::session_data::SessionDataService) -> Rc<SessionsService>> =
        None;
    let _event_input: Option<EventInput> = None;
    let _ = (SessionLogOffset::new(0), SessionSeq::new(0));
    let _ = Rc::new(());
    let _trait_used: Option<&dyn ReadonlySessionData> = None;
}
