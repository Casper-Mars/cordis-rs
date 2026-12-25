//! AC5：内存 store 全链路（`create → prepare → enter → announce → append → derive`）、
//! store 成员与重复 id、flush 参与计数与失败传播、`session/created` / `session/disposed` 的否决与隔离、
//! 以及作用域准入真值表六行。

mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use cordis_core::{Context, Inject};
use dsh_core::error::{DshError, ErrorCode};
use dsh_core::scope::{create_scope, CreateScopeOptions, ScopeKey};
use dsh_core::session::{ConstructionMode, SessionEvent, SessionId, SessionSeq};
use dsh_core::session_data::{OpenMode, SessionDataService};
use dsh_core::session_store::{
    on_session_created, on_session_disposed, on_session_event, on_session_flush, Entered, Session,
};
use support::runtime::*;

/// AC5 全链路：`create → prepare → enter → announce → append → derive` 走通；
/// `flush` 在没有任何持久化监听时返回 `false`（正确行为，不是错误）。
#[test]
fn p1_01_ac5_memory_store_append_derive() {
    let harness = setup_store();
    let id = SessionId::new("s-ac5").expect("id");
    let data = harness.create_data("s-ac5");
    assert!(data.is_empty(), "fresh data has no events");

    // prepare：未 enter 的会话，仍然只读
    let session = harness
        .sessions
        .prepare(data, ConstructionMode::Create)
        .expect("prepare");
    assert_eq!(session.id(), &id);
    assert_eq!(session.seq().get(), 0);
    assert_eq!(session.first_live_seq().get(), 0);
    assert_eq!(session.first_lifecycle_seq().get(), 0);
    assert!(
        harness.sessions.get(&id).is_none(),
        "prepared session is not in the store yet"
    );
    let err = session
        .append(user_input("u0", "before enter"))
        .expect_err("prepared session cannot append");
    assert_eq!(
        err.code(),
        ErrorCode::NotLive,
        "prepare 之后未 enter：not_live ({err})"
    );

    // enter：进表 + detach 句柄，仍然只读
    let entered = harness.sessions.enter(session.clone()).expect("enter");
    assert!(
        harness.sessions.get(&id).is_some(),
        "entered session is live"
    );
    let err = session
        .append(user_input("u0", "before announce"))
        .expect_err("unannounced session cannot append");
    assert_eq!(
        err.code(),
        ErrorCode::NotAnnounced,
        "enter 之后未 announce：not_announced ({err})"
    );

    // announce：公告完成之后才允许 append
    harness.sessions.announce(&session).expect("announce");
    let first = append_and_check(&session, user_input("u1", "hello"), &[]);
    assert_eq!(first.seq, SessionSeq::new(0));
    append_and_check(&session, assistant_input("a1", "world"), &[]);

    // derive：按表面节点顺序派生（user → assistant）
    let messages = session.derive_messages().expect("derive messages");
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].id.as_str(), "u1");
    assert_eq!(messages[1].id.as_str(), "a1");
    let view = session.surface().expect("surface view");
    assert_eq!(view.nodes, vec![SessionSeq::new(0), SessionSeq::new(1)]);
    assert_eq!(
        view.content_generation, 0,
        "普通 append 不改 content_generation"
    );
    assert_eq!(view.replace_generation, 0);

    // flush：没有任何持久化监听 → 参与数 0 → false（不是错误）
    let participated = block_on(harness.sessions.flush(&session)).expect("flush without listeners");
    assert!(
        !participated,
        "flush with no persistence listener must return false (participants = 0)"
    );

    // detach 之后 append → not_live；get 查不到；detach 幂等
    entered.detach();
    assert!(
        harness.sessions.get(&id).is_none(),
        "detached session leaves the store"
    );
    let err = session
        .append(user_input("u2", "after detach"))
        .expect_err("detached session cannot append");
    assert_eq!(
        err.code(),
        ErrorCode::NotLive,
        "detach 之后 append：not_live ({err})"
    );
    assert!(entered.is_detached());
    entered.detach();
    assert!(
        harness.sessions.get(&id).is_none(),
        "second detach is a no-op"
    );

    // 派生在 detach 之后仍可读（日志与视图还在）
    let messages = session.derive_messages().expect("derive after detach");
    assert_eq!(messages.len(), 2);
}

/// AC5 / P101-B21：store 成员与重复 id（`prepare` 与 `enter` 各查一次）、
/// 未 enter / 未公告 / 已 detach 各自的行为，以及 detach 句柄的单次能力。
#[test]
fn p1_01_ac5_store_membership_and_duplicate_id() {
    let harness = setup_store();
    let id = SessionId::new("s-dup").expect("id");
    let (session, entered) = harness.open_session("s-dup");
    assert_eq!(harness.sessions.list().len(), 1);

    // prepare 查一次：store 里已有同 id → store_duplicate_id
    let data = harness.create_data("s-dup");
    let err = harness
        .sessions
        .prepare(data, ConstructionMode::Create)
        .expect_err("prepare must reject a duplicate id");
    assert_eq!(err.code(), ErrorCode::StoreDuplicateId, "{err}");
    assert!(err.message().contains("s-dup"));

    // enter 查一次：任意未发布的 prepare 之后，权威的重复 id 检查在 enter
    let data = harness.create_data("s-dup");
    let second = Session::from_data(data, ConstructionMode::Create).expect("independent session");
    let err = harness
        .sessions
        .enter(second.clone())
        .expect_err("enter must reject a duplicate id");
    assert_eq!(err.code(), ErrorCode::StoreDuplicateId, "{err}");

    // 两次 prepare 同 id 都可以（都还没进表）；先到的 enter 成功，后到的被拒
    let first_prepared = harness
        .sessions
        .prepare(harness.create_data("s-late"), ConstructionMode::Create)
        .expect("first prepare");
    let second_prepared = harness
        .sessions
        .prepare(harness.create_data("s-late"), ConstructionMode::Create)
        .expect("second prepare");
    let late_entered = harness.sessions.enter(first_prepared).expect("enter first");
    let err = harness
        .sessions
        .enter(second_prepared)
        .expect_err("enter second with the same id must be rejected");
    assert_eq!(err.code(), ErrorCode::StoreDuplicateId, "{err}");
    late_entered.detach();

    // already_attached：同一条会话再进另一个 store 的 enter
    let other = StoreHarnessBuilder::new().build();
    let err = other
        .sessions
        .enter(session.clone())
        .expect_err("a session already attached to a store cannot enter another");
    assert_eq!(err.code(), ErrorCode::AlreadyAttached, "{err}");
    assert!(err.message().contains("s-dup"));

    // already_announced：第二次 announce
    let err = harness
        .sessions
        .announce(&session)
        .expect_err("second announce must be rejected");
    assert_eq!(err.code(), ErrorCode::AlreadyAnnounced, "{err}");

    // not_live：未 enter 的会话 announce / flush
    let loose = Session::from_data(harness.create_data("s-loose"), ConstructionMode::Create)
        .expect("independent session");
    let err = harness
        .sessions
        .announce(&loose)
        .expect_err("independent session is not live");
    assert_eq!(err.code(), ErrorCode::NotLive, "{err}");
    let err =
        block_on(harness.sessions.flush(&loose)).expect_err("independent session is not live");
    assert_eq!(err.code(), ErrorCode::NotLive, "{err}");

    // detach 句柄是单次能力：不会删掉同 id 的新会话
    entered.detach();
    assert!(harness.sessions.get(&id).is_none());
    let (replacement, replacement_entered) = harness.open_session("s-dup");
    assert!(harness.sessions.get(&id).is_some(), "same id re-entered");
    entered.detach();
    assert!(
        harness.sessions.get(&id).is_some(),
        "a spent detach capability cannot remove a later same-id session"
    );
    assert_eq!(
        harness.sessions.list().len(),
        1,
        "only the replacement session stays live"
    );
    replacement_entered.detach();
    assert!(harness.sessions.get(&replacement.id().clone()).is_none());
}

/// 每个用例一个独立根上下文（`already_attached` 需要第二个独立 store）。
struct StoreHarnessBuilder;

impl StoreHarnessBuilder {
    fn new() -> Self {
        StoreHarnessBuilder
    }

    fn build(&self) -> support::runtime::StoreHarness {
        setup_store()
    }
}

/// AC5 / P101-B23：`flush` 的参与计数与失败传播（等所有监听结算，任一失败→首个错误上抛）。
#[test]
fn p1_01_ac5_flush_participation_and_failure() {
    let harness = setup_store();
    let (session, _entered) = harness.open_session("s-flush");

    // 无监听 → false
    assert!(!block_on(harness.sessions.flush(&session)).expect("flush"));

    // 一个成功监听 → true
    let settled = Rc::new(Cell::new(0usize));
    let ok_counter = settled.clone();
    let ok_disposer = on_session_flush(&harness.root, move |_session| {
        let counter = ok_counter.clone();
        Box::pin(async move {
            counter.set(counter.get() + 1);
            Ok(())
        })
    })
    .expect("register flush listener");
    assert!(block_on(harness.sessions.flush(&session)).expect("flush with listener"));

    // 一个失败监听（先登记）+ 一个成功监听：等两者都结算，把第一个失败原样上抛
    let original = DshError::new(ErrorCode::NotJson, "flush listener failed on purpose");
    let failing_disposer = on_session_flush(&harness.root, move |_session| {
        let error = original.clone();
        Box::pin(async move { Err(error) })
    })
    .expect("register failing flush listener");
    let err =
        block_on(harness.sessions.flush(&session)).expect_err("flush must propagate the failure");
    assert_eq!(err.code(), ErrorCode::NotJson, "{err}");
    assert_eq!(err.message(), "flush listener failed on purpose");
    assert_eq!(
        settled.get(),
        2,
        "the second listener (first registered) still settled"
    );

    // 监听失败也记 warn（其余失败不吞）
    let logs = harness.root.logger_service().history(50);
    assert!(
        logs.iter()
            .any(|message| message.content.contains("session/flush listener #1 failed")),
        "flush failure must be logged for the failing listener"
    );

    // 去掉失败监听 → 只算参与的（成功）监听 → true（Disposer 要显式 dispose 才摘）
    block_on(failing_disposer.dispose());
    assert!(block_on(harness.sessions.flush(&session)).expect("flush after removing failure"));
    assert_eq!(settled.get(), 3);
    block_on(ok_disposer.dispose());
    assert!(!block_on(harness.sessions.flush(&session)).expect("flush after removing all"));
}

/// AC5 / P101-B22 / P101-B24：`session/created` 同步否决 → 回滚 + paired disposal；
/// `session/event` 与 `session/disposed` 的监听失败隔离。
#[test]
fn p1_01_ac5_created_disposed_containment() {
    let harness = setup_store();
    let disposed_ids: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let record = disposed_ids.clone();
    let _disposed = on_session_disposed(&harness.root, move |session| {
        record.borrow_mut().push(session.id().to_string());
        Ok(())
    })
    .expect("register disposed listener");

    // created 否决：announce 上抛原错；detach 时补发 paired disposal（公告过的才发）
    let veto = DshError::new(ErrorCode::UnknownEventType, "vetoed by a created listener");
    let veto_error = veto.clone();
    let veto_disposer = on_session_created(&harness.root, move |_session| Err(veto_error.clone()))
        .expect("register created listener");
    let data = harness.create_data("s-veto");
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
    assert_eq!(err.message(), "vetoed by a created listener");
    let err = session
        .append(user_input("u1", "nope"))
        .expect_err("a failed announcement still forbids append");
    assert_eq!(err.code(), ErrorCode::NotAnnounced, "{err}");
    entered.detach();
    assert!(
        disposed_ids.borrow().iter().any(|id| id == "s-veto"),
        "paired disposal is emitted on rollback"
    );
    assert!(harness
        .sessions
        .get(&SessionId::new("s-veto").expect("id"))
        .is_none());
    block_on(veto_disposer.dispose());

    // 正常公告 + 事件监听失败：隔离（append 仍成功，日志增长，记 warn）
    let (session, entered) = harness.open_session("s-contain");
    let _bad_event = on_session_event(&harness.root, move |_session, _event| {
        Err(DshError::new(
            ErrorCode::NotJson,
            "event listener failed on purpose",
        ))
    })
    .expect("register event listener");
    let event = session
        .append(user_input("u2", "still committed"))
        .expect("append survives a failing listener");
    assert_eq!(event.seq, SessionSeq::new(0));
    assert_eq!(
        session.seq().get(),
        1,
        "the log grew despite the failing listener"
    );
    let logs = harness.root.logger_service().history(50);
    assert!(
        logs.iter()
            .any(|message| message.content.contains("session/event listener threw")),
        "event listener failure must be logged"
    );

    // created 监听里请求的 detach 延后到派发结束
    let deferred: Rc<RefCell<Option<Entered>>> = Rc::new(RefCell::new(None));
    let slot = deferred.clone();
    let _deferred_created = on_session_created(&harness.root, move |session| {
        assert!(session.id().as_str() == "s-defer");
        if let Some(handle) = slot.borrow().as_ref() {
            handle.detach();
        }
        Ok(())
    })
    .expect("register deferred detach listener");
    let data = harness.create_data("s-defer");
    let deferred_session = harness
        .sessions
        .prepare(data, ConstructionMode::Create)
        .expect("prepare");
    let deferred_entered = harness
        .sessions
        .enter(deferred_session.clone())
        .expect("enter");
    *deferred.borrow_mut() = Some(deferred_entered);
    harness
        .sessions
        .announce(&deferred_session)
        .expect("announce completes even when a listener requested detach");
    assert!(
        harness
            .sessions
            .get(&SessionId::new("s-defer").expect("id"))
            .is_none(),
        "the deferred detach ran after the announcement finished"
    );
    assert!(disposed_ids.borrow().iter().any(|id| id == "s-defer"));

    // disposed 监听失败：只记 warn，detach 仍完成
    let _bad_disposed = on_session_disposed(&harness.root, move |_session| {
        Err(DshError::new(
            ErrorCode::NotJson,
            "disposed listener failed on purpose",
        ))
    })
    .expect("register failing disposed listener");
    entered.detach();
    assert_eq!(session.seq().get(), 1);
    let logs = harness.root.logger_service().history(100);
    assert!(
        logs.iter()
            .any(|message| message.content.contains("session/disposed listener threw")),
        "disposed listener failure must be logged"
    );
}

/// 跑一行作用域准入真值表：在 `target` 作用域下装 store 并开会话，监听注册在 `listener` 作用域上，
/// 追加一条事件并返回监听被调用的次数（1 = 收，0 = 不收）。
fn scope_row(
    target_parent: Option<ScopeKey>,
    target_key: Option<ScopeKey>,
    listener_parent: Option<ScopeKey>,
    listener_key: Option<ScopeKey>,
) -> usize {
    let root = Context::root();
    let target_scope = target_key.map(|key| {
        create_scope(
            &root,
            key,
            &CreateScopeOptions {
                parent: target_parent,
            },
        )
        .expect("target scope")
    });
    let mount_ctx = target_scope
        .as_ref()
        .map_or_else(|| root.clone(), |scope| scope.ctx().clone());
    let harness = setup_store_in(&mount_ctx);
    let (session, _entered) = harness.open_session("scope-row");
    let listener_scope = listener_key.map(|key| {
        create_scope(
            &root,
            key,
            &CreateScopeOptions {
                parent: listener_parent,
            },
        )
        .expect("listener scope")
    });
    let listener_ctx = listener_scope
        .as_ref()
        .map_or_else(|| root.clone(), |scope| scope.ctx().clone());
    let hits = Rc::new(Cell::new(0usize));
    let counter = hits.clone();
    let _disposer = on_session_event(&listener_ctx, move |_session, _event| {
        counter.set(counter.get() + 1);
        Ok(())
    })
    .expect("register scoped listener");
    let event: Rc<SessionEvent> = session
        .append(user_input("u1", "scope probe"))
        .expect("append");
    assert_eq!(event.seq, SessionSeq::new(0));
    hits.get()
}

/// AC5 / P101-B25：作用域准入真值表六行（§6.5）。
#[test]
fn p1_01_ac5_scope_admission_truth_table() {
    // 行 1：无标记的监听，派发到任意作用域的会话（键 K）→ 收
    let k = ScopeKey::new();
    assert_eq!(
        scope_row(None, Some(k), None, None),
        1,
        "row 1: untagged listener always receives"
    );

    // 行 2：键 K 的监听，派发到的会话同键 K → 收
    let k = ScopeKey::new();
    assert_eq!(
        scope_row(None, Some(k.clone()), None, Some(k)),
        1,
        "row 2: same key receives"
    );

    // 行 3：键 K（祖先）的监听，派发到的会话是 K 的后代 → 收（事件沿链向上走）
    let parent = ScopeKey::new();
    let descendant = ScopeKey::new();
    assert_eq!(
        scope_row(Some(parent.clone()), Some(descendant), None, Some(parent)),
        1,
        "row 3: an ancestor listener receives descendant events"
    );

    // 行 4：键 K（后代）的监听，派发到的会话在祖先上 → 不收（不向下播）
    let ancestor = ScopeKey::new();
    let child = ScopeKey::new();
    assert_eq!(
        scope_row(None, Some(ancestor.clone()), Some(ancestor), Some(child)),
        0,
        "row 4: events never flow down the scope chain"
    );

    // 行 5：键 K 的监听，派发到的会话在另一支 J 上 → 不收
    let k = ScopeKey::new();
    let j = ScopeKey::new();
    assert_eq!(
        scope_row(None, Some(j), None, Some(k)),
        0,
        "row 5: sibling scopes never receive each other's events"
    );

    // 行 6：未打标的会话：只有无标记的监听收；打了标的监听都不收
    assert_eq!(
        scope_row(None, None, None, None),
        1,
        "row 6a: untagged listener receives unscoped sessions"
    );
    let k = ScopeKey::new();
    assert_eq!(
        scope_row(None, None, None, Some(k)),
        0,
        "row 6b: tagged listeners never receive unscoped sessions"
    );
}

/// `OpenMode` 的两个模式名（进错误消息用）。
#[test]
fn open_mode_names_are_stable() {
    assert_eq!(OpenMode::Read.as_str(), "read");
    assert_eq!(OpenMode::Write.as_str(), "write");
}

/// 让 `Inject` 与 `SessionDataService` 的导入被用到（scope 行外的辅助面）。
#[test]
fn t2_harness_surface_smoke() {
    let root = Context::root();
    let service = SessionDataService::new();
    assert!(format!("{service:?}").contains("SessionDataService"));
    let fiber = root
        .inject(Inject::none(), |_ctx| Box::pin(async { Ok(()) }))
        .expect("inject");
    block_on(fiber.await_settled()).expect("fiber settled");
    let _ = root;
}
