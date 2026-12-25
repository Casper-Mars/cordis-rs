//! 行为账本 P101-B16 – P101-B22（附录 D 的行 ↔ 具名用例）。

mod support;

use std::cell::RefCell;
use std::rc::Rc;

use dsh_core::error::{DshError, ErrorCode};
use dsh_core::session::{
    ConstructionMode, CoreEvent, EventPayload, RequestHeaderReason, SessionMessageProjection,
};
use dsh_core::session_store::{
    canonical_header, header_equals, on_session_created, on_session_disposed, on_session_event,
};
use dsh_core::values::EpochHeader;
use support::runtime::*;
use support::OffloadProjection;

fn header_payload(
    provider: &str,
    model: &str,
    tools: Vec<dsh_core::values::ToolSchema>,
    reason: RequestHeaderReason,
    starts_series: bool,
) -> EventPayload {
    request_header_payload(provider, model, tools, reason, starts_series)
}

/// P101-B16：增量派生 == 从头重放（`session-store/tests/derived-cache.spec.ts`）。
#[test]
fn p101_b16_derived_cache_equivalence() {
    let harness = setup_store();
    let (session, _entered) = harness.open_session("s-b16");
    append_and_check(&session, system_input("sys", "prompt"), &[]);
    append_and_check(&session, user_input("u1", "hello"), &[]);
    assert_derived_cache_matches_scratch(&session, &[]);
    append_and_check(&session, assistant_input("a1", "answer"), &[]);
    assert_derived_cache_matches_scratch(&session, &[]);
    append_and_check(&session, assistant_input("a2", ""), &[]);
    assert_derived_cache_matches_scratch(&session, &[]);
    // 尾部替换让 content_generation 变化：缓存整清重算
    append_and_check(
        &session,
        replace_input(user_payload("u2", "rewritten tail"), 3, 3, &[3]),
        &[],
    );
    assert_derived_cache_matches_scratch(&session, &[]);
    // 投影也改内容代：带同一份投影定义重放仍然相等
    let disposer = harness
        .sessions
        .register_message_projection(Rc::new(OffloadProjection))
        .expect("register projection");
    let projections: Vec<Rc<dyn SessionMessageProjection>> = vec![Rc::new(OffloadProjection)];
    append_and_check(&session, user_input("u3", "placeholder"), &projections);
    append_and_check(
        &session,
        log_input(image_offload_payload(4, "offloaded")),
        &projections,
    );
    assert_derived_cache_matches_scratch(&session, &projections);
    // 再取一次缓存是稳定（确定性）的
    let first = session.derive_messages().expect("derive");
    let second = session.derive_messages().expect("derive twice");
    assert_eq!(fingerprints(&first), fingerprints(&second));
    // 状态推进不影响派生（只追加日志事件）
    append_and_check(
        &session,
        log_input(header_payload(
            "p",
            "m",
            Vec::new(),
            RequestHeaderReason::Initial,
            false,
        )),
        &projections,
    );
    assert_derived_cache_matches_scratch(&session, &projections);
    block_on(disposer.dispose());
}

/// P101-B17：请求头重建取最新快照并规范化，比较按字段（`request-header.ts` / `request-header.spec.ts`）。
#[test]
fn p101_b17_request_header_reconstruct() {
    let harness = setup_store();
    let (session, _entered) = harness.open_session("s-b17");
    assert!(session.request_header().expect("read").is_none());

    let first = {
        let mut header: EpochHeader = {
            let mut fields = support::runtime::epoch_header("p1", "m1", vec![tool_schema("read")]);
            fields.config.reasoning_effort = Some("high".to_string());
            fields
        };
        header.adapter_defaults = Some(dsh_core::values::AdapterDefaults {
            reasoning_effort: Some(true),
            max_tokens: None,
            extra: Default::default(),
        });
        header
            .extra
            .insert("headerLevelUnknown".into(), serde_json::json!(1));
        header
    };
    append_and_check(
        &session,
        log_input(EventPayload::Core(CoreEvent::RequestHeader(
            dsh_core::session::RequestHeaderEvent {
                header: first.clone(),
                reason: RequestHeaderReason::Initial,
                starts_series: None,
                extra: Default::default(),
            },
        ))),
        &[],
    );
    let snapshot = session.request_header().expect("read").expect("header");
    assert_eq!(*snapshot, canonical_header(&first));
    assert!(snapshot.extra.is_empty());
    assert_eq!(
        snapshot
            .adapter_defaults
            .as_ref()
            .and_then(|d| d.reasoning_effort),
        Some(true)
    );

    // 中间的非 header 事件不改快照
    append_and_check(&session, user_input("u1", "x"), &[]);
    assert_eq!(
        *session.request_header().expect("read").expect("header"),
        canonical_header(&first)
    );

    // 最新 header 换成第二个
    let second = support::runtime::epoch_header("p2", "m2", vec![tool_schema("grep")]);
    append_and_check(
        &session,
        log_input(EventPayload::Core(CoreEvent::RequestHeader(
            dsh_core::session::RequestHeaderEvent {
                header: second.clone(),
                reason: RequestHeaderReason::Change,
                starts_series: None,
                extra: Default::default(),
            },
        ))),
        &[],
    );
    assert_eq!(
        *session.request_header().expect("read").expect("header"),
        canonical_header(&second)
    );

    // 比较按字段：config 未知字段不参与，tools 逐项顺序敏感
    let mut left =
        support::runtime::epoch_header("p2", "m2", vec![tool_schema("a"), tool_schema("b")]);
    left.config
        .extra
        .insert("unknown".into(), serde_json::json!("left"));
    let mut right =
        support::runtime::epoch_header("p2", "m2", vec![tool_schema("a"), tool_schema("b")]);
    right
        .config
        .extra
        .insert("unknown".into(), serde_json::json!("right"));
    assert!(header_equals(
        &canonical_header(&left),
        &canonical_header(&right)
    ));
    let swapped =
        support::runtime::epoch_header("p2", "m2", vec![tool_schema("b"), tool_schema("a")]);
    assert!(!header_equals(
        &canonical_header(&left),
        &canonical_header(&swapped)
    ));
    let other =
        support::runtime::epoch_header("p2", "m3", vec![tool_schema("a"), tool_schema("b")]);
    assert!(!header_equals(
        &canonical_header(&left),
        &canonical_header(&other)
    ));
}

/// P101-B18：request series 的边界规则（`tool-history.ts:209` / `request-reconstruction.spec.ts`）。
#[test]
fn p101_b18_request_series_boundaries() {
    let harness = setup_store();
    let (session, _entered) = harness.open_session("s-b18");
    let headers = vec![
        ("m1", RequestHeaderReason::Initial, false, true),
        ("m2", RequestHeaderReason::Change, false, false),
        ("m3", RequestHeaderReason::Series, false, true),
        ("m4", RequestHeaderReason::Change, true, true),
        ("m5", RequestHeaderReason::Change, false, false),
        ("m6", RequestHeaderReason::Series, true, true),
    ];
    for (model, reason, starts_series, _starts) in headers {
        append_and_check(
            &session,
            log_input(header_payload(
                "p",
                model,
                Vec::new(),
                reason,
                starts_series,
            )),
            &[],
        );
    }
    let series = session.request_series();
    let starts: Vec<(u64, &str)> = series
        .iter()
        .map(|item| (item.start_seq.get(), item.header.config.model.as_str()))
        .collect();
    assert_eq!(
        starts,
        vec![(0, "m1"), (2, "m3"), (3, "m4"), (5, "m6")],
        "series start at the first header and each reason=series / startsSeries=true header"
    );
    assert_eq!(series[0].reason, RequestHeaderReason::Initial);
    assert_eq!(series[1].reason, RequestHeaderReason::Series);
    assert_eq!(series[2].reason, RequestHeaderReason::Change);
    assert_eq!(series[3].reason, RequestHeaderReason::Series);
    // 最新快照 = 最后一个 header
    assert_eq!(
        session
            .request_header()
            .expect("read")
            .expect("header")
            .config
            .model,
        "m6"
    );
    // 没有 header 的日志：空系列表
    let (empty, _entered) = harness.open_session("s-b18-empty");
    assert!(empty.request_series().is_empty());
}

/// P101-B19：工具历史折叠（池、链、基线重置、add/remove、回退形态；`tool-history.ts`）。
#[test]
fn p101_b19_tool_history_fold() {
    let harness = setup_store();
    let (session, _entered) = harness.open_session("s-b19");

    // 首个 header 之前：空折叠
    let history = session.tool_history().expect("tool history");
    assert!(history.tools.is_empty() && history.updates.is_empty());

    // header 0：initial，[read, write, grep]
    append_and_check(
        &session,
        log_input(header_payload(
            "p",
            "m",
            vec![
                tool_schema("read"),
                tool_schema("write"),
                tool_schema("grep"),
            ],
            RequestHeaderReason::Initial,
            false,
        )),
        &[],
    );
    let history = session.tool_history().expect("tool history");
    assert_eq!(
        history
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        vec!["read", "write", "grep"]
    );
    assert!(history.updates.is_empty());

    // developer d1（引用 header 0）：加 grep、移除 write → 活跃声明与可用名单对不上 → 回退形态
    append_and_check(
        &session,
        developer_input(
            "d1",
            vec![tool_addition_block("grep"), tool_removal_block("write")],
            Some(0),
        ),
        &[],
    );
    let history = session.tool_history().expect("fallback");
    assert_eq!(
        history
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        vec!["read", "write", "grep"],
        "fallback = the active declarations alone"
    );
    assert!(history.updates.is_empty());

    // header 1：change，[read, grep]（同名同定义 → 不重置基线）
    append_and_check(
        &session,
        log_input(header_payload(
            "p",
            "m",
            vec![tool_schema("read"), tool_schema("grep")],
            RequestHeaderReason::Change,
            false,
        )),
        &[],
    );
    let history = session.tool_history().expect("series history");
    assert_eq!(
        history
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        vec!["read", "write", "grep"],
        "the baseline tools of the current series"
    );
    assert_eq!(history.updates.len(), 1);
    assert_eq!(history.updates[0].message_id.as_str(), "d1");
    assert_eq!(
        history.updates[0]
            .additions
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        vec!["grep"]
    );

    // header 2：series，[read] → 基线重置
    append_and_check(
        &session,
        log_input(header_payload(
            "p",
            "m",
            vec![tool_schema("read")],
            RequestHeaderReason::Series,
            false,
        )),
        &[],
    );
    let history = session.tool_history().expect("after series reset");
    assert_eq!(history.tools.len(), 1);
    assert_eq!(history.tools[0].name, "read");
    assert!(history.updates.is_empty());

    // header 3：同名工具重新声明成不同定义（redeclared）→ 重置基线
    let mut renamed = tool_schema("read");
    renamed.description = Some("read v2".to_string());
    append_and_check(
        &session,
        log_input(header_payload(
            "p",
            "m",
            vec![renamed.clone(), tool_schema("grep")],
            RequestHeaderReason::Change,
            false,
        )),
        &[],
    );
    let history = session.tool_history().expect("after redeclaration");
    assert_eq!(history.tools.len(), 2);
    assert_eq!(history.tools[0].description.as_deref(), Some("read v2"));
    assert!(history.updates.is_empty());

    // header 4：startsSeries=true → 也重置基线
    append_and_check(
        &session,
        log_input(header_payload(
            "p",
            "m",
            vec![tool_schema("write")],
            RequestHeaderReason::Change,
            true,
        )),
        &[],
    );
    let history = session.tool_history().expect("after startsSeries");
    assert_eq!(
        history
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        vec!["write"]
    );
    assert!(history.updates.is_empty());

    // d2 引用更早的 header（headerSeq 5 的 write），而不是最新
    append_and_check(
        &session,
        developer_input("d2", vec![tool_addition_block("write")], Some(5)),
        &[],
    );
    let history = session.tool_history().expect("after d2");
    assert_eq!(history.updates.len(), 1);
    assert_eq!(history.updates[0].message_id.as_str(), "d2");
    assert_eq!(history.updates[0].additions[0].name, "write");
    // 池按 JSON 文本去重：read（旧定义）与 read v2 是两个不同定义，各自可解析
    assert_eq!(
        history.tools[0].description.as_deref(),
        Some("write tool"),
        "the addition resolves against the pool definition"
    );
}

/// P101-B20：批 append 原子性（观察者见完整一批；`append.spec.ts`）。
#[test]
fn p101_b20_batch_append_atomic() {
    let harness = setup_store();
    let (session, _entered) = harness.open_session("s-b20");
    type SeenRow = (u64, u64, usize, Option<u64>);
    let seen: Rc<RefCell<Vec<SeenRow>>> = Rc::new(RefCell::new(Vec::new()));
    let slot = seen.clone();
    let listener = on_session_event(&harness.root, move |session, event| {
        let view = session.surface().expect("surface");
        slot.borrow_mut().push((
            event.seq.get(),
            session.seq().get(),
            view.nodes.len(),
            session
                .current_batch_publication()
                .map(|event| event.seq.get()),
        ));
        Ok(())
    })
    .expect("register observer");

    let events = append_batch_and_check(
        &session,
        vec![
            log_input(turn_start_payload(0)),
            user_input("u1", "a"),
            assistant_input("a1", "b"),
        ],
        &[],
    );
    assert_eq!(events.len(), 3);
    let seen = seen.borrow();
    assert_eq!(seen.len(), 3, "each committed event is dispatched in order");
    assert_eq!(
        seen.iter().map(|row| row.0).collect::<Vec<_>>(),
        vec![0, 1, 2]
    );
    for (event_seq, session_seq, nodes, publication) in seen.iter() {
        assert_eq!(
            *session_seq, 3,
            "observers see the complete batch (log already at the end)"
        );
        assert_eq!(*nodes, 2, "the surface already holds the whole batch");
        assert_eq!(
            *publication,
            Some(*event_seq),
            "current_batch_publication names the event being dispatched"
        );
    }
    drop(seen);

    // 任一成员失败 → 整批不落地（日志 / 表面 / 两代计数 / 派生逐项不变）
    let before = snapshot(&session);
    let err = session
        .append_batch(vec![
            user_input("u2", "ok"),
            replace_input(user_payload("u3", "bad"), 0, 0, &[0]),
        ])
        .expect_err("a bad batch member rejects the whole batch");
    assert_eq!(err.code(), ErrorCode::SurfaceReplace, "{err}");
    assert_eq!(
        snapshot(&session),
        before,
        "a rejected batch changes nothing"
    );

    // 消息形状错误在第二个成员 → 同样整批拒绝
    let mut wrong_role = user_message("u4", "wrong role");
    wrong_role.role = dsh_core::values::MessageRole::Assistant;
    let err = session
        .append_batch(vec![
            user_input("u5", "ok"),
            append_input(EventPayload::Core(CoreEvent::UserMessage(wrong_role))),
        ])
        .expect_err("shape validation rejects the whole batch");
    assert_eq!(err.code(), ErrorCode::MessageShape, "{err}");
    assert_eq!(
        snapshot(&session),
        before,
        "the rejected second batch changes nothing"
    );

    // 空批直接回空
    assert!(session
        .append_batch(Vec::new())
        .expect("empty batch")
        .is_empty());
    assert_eq!(snapshot(&session), before);
    block_on(listener.dispose());
}

/// P101-B21：store 成员：重复 id、未 enter / 未公告 / 已 detach 各自的行为（`store-membership.spec.ts`）。
#[test]
fn p101_b21_store_membership_duplicate() {
    let harness = setup_store();
    let (session, entered) = harness.open_session("s-b21");
    let _ = session;
    // 重复 id：prepare 与 enter 各查一次
    let err = harness
        .sessions
        .prepare(harness.create_data("s-b21"), ConstructionMode::Create)
        .expect_err("prepare rejects a duplicate id");
    assert_eq!(err.code(), ErrorCode::StoreDuplicateId);
    let dup = dsh_core::session_store::Session::from_data(
        harness.create_data("s-b21"),
        ConstructionMode::Create,
    )
    .expect("independent");
    let err = harness
        .sessions
        .enter(dup)
        .expect_err("enter rejects a duplicate id");
    assert_eq!(err.code(), ErrorCode::StoreDuplicateId);

    // 未 enter（prepared）：not_live；已 enter 未公告：not_announced；已 detach：not_live
    let pending = harness
        .sessions
        .prepare(
            harness.create_data("s-b21-pending"),
            ConstructionMode::Create,
        )
        .expect("prepare");
    assert_eq!(
        pending
            .append(user_input("u1", "x"))
            .expect_err("prepared")
            .code(),
        ErrorCode::NotLive
    );
    let pending_entered = harness.sessions.enter(pending.clone()).expect("enter");
    assert_eq!(
        pending
            .append(user_input("u1", "x"))
            .expect_err("unannounced")
            .code(),
        ErrorCode::NotAnnounced
    );
    pending_entered.detach();

    let live_id = dsh_core::session::SessionId::new("s-b21").expect("id");
    entered.detach();
    assert!(harness.sessions.get(&live_id).is_none());
    assert_eq!(
        session
            .append(user_input("u1", "x"))
            .expect_err("detached")
            .code(),
        ErrorCode::NotLive
    );
    // list 只给活会话（按创建顺序）
    let (first, _entered_first) = harness.open_session("s-b21-a");
    let (second, _entered_second) = harness.open_session("s-b21-b");
    let ids: Vec<String> = harness
        .sessions
        .list()
        .iter()
        .map(|session| session.id().to_string())
        .collect();
    assert_eq!(ids, vec!["s-b21-a".to_string(), "s-b21-b".to_string()]);
    assert!(harness.sessions.get(first.id()).is_some());
    assert!(harness.sessions.get(second.id()).is_some());
}

/// P101-B22：`session/created` 同步否决 → 回滚 + paired disposal（`session-store/src/index.ts` announce）。
#[test]
fn p101_b22_announce_veto_rollback() {
    let harness = setup_store();
    let disposed: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let record = disposed.clone();
    let _disposed_listener = on_session_disposed(&harness.root, move |session| {
        record.borrow_mut().push(session.id().to_string());
        Ok(())
    })
    .expect("register disposed listener");
    let veto_error = DshError::new(ErrorCode::UnknownEventType, "veto from a created listener");
    let veto = veto_error.clone();
    let created_disposer = on_session_created(&harness.root, move |_session| Err(veto.clone()))
        .expect("register veto listener");

    let data = harness.create_data("s-b22");
    let session = harness
        .sessions
        .prepare(data, ConstructionMode::Create)
        .expect("prepare");
    let entered = harness.sessions.enter(session.clone()).expect("enter");
    let err = harness
        .sessions
        .announce(&session)
        .expect_err("a created listener error vetoes the announcement");
    assert_eq!(err.code(), ErrorCode::UnknownEventType);
    assert_eq!(err.message(), "veto from a created listener");
    // 公告失败：仍然不能 append（未完成公告）
    assert_eq!(
        session
            .append(user_input("u1", "x"))
            .expect_err("no append")
            .code(),
        ErrorCode::NotAnnounced
    );
    // 回滚：detach 句柄摘掉 entry，并补发 paired disposal
    entered.detach();
    assert!(
        disposed.borrow().iter().any(|id| id == "s-b22"),
        "paired disposal is emitted for a rolled back creation"
    );
    assert!(harness.sessions.get(session.id()).is_none());
    assert!(harness.sessions.list().is_empty());

    // 没有 created 监听时正常公告：detach 之后发一次 disposed
    block_on(created_disposer.dispose());
    let (session, entered) = harness.open_session("s-b22-ok");
    assert_eq!(
        session
            .append(user_input("u1", "x"))
            .expect("append allowed")
            .seq
            .get(),
        0
    );
    entered.detach();
    assert!(disposed.borrow().iter().any(|id| id == "s-b22-ok"));
}
