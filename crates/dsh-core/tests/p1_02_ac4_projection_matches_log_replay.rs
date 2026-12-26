//! P1-02 / T7 · P1-02-AC4（I7）：投影增量 == 从头折叠（走独立重放路径）；`as_of_seq` 一致。
//!
//! 每一步都拿三条**互不依赖**的路径比：
//! 1. 增量读：`registry.read` 走状态表的单元格（随每次 append 推进）；
//! 2. 从头折叠：同一份事件进一个全新数据视图（`create_from_events` → 新 view_id → 单元格从 `init` 折起）；
//! 3. 测试侧独立折叠：直接在用例里按事件数 / 最后一条消息 id 数（不经过状态表与注册表）。
//!
//! 还钉两条：`as_of_seq`（快照切面）两边一致；事件流已经流过去之后再注册的投影也按从头折叠（懒建单元格）。

mod support;

use dsh_core::error::{DshError, ErrorCode};
use dsh_core::session::{
    CoreEvent, EventPayload, SessionEvent, SessionHeader, SessionLogOffset, SessionSeq,
};
use dsh_core::session_projection::{
    ProjectionDefinition, SessionProjectionPlugin, SESSION_PROJECTIONS,
};
use serde_json::Value;
use support::expect_error;
use support::runtime::{block_on, setup_store, user_input};

/// 用户消息计数（`user/message` 每条 +1）。
fn count_definition(key: &str) -> ProjectionDefinition<u64> {
    ProjectionDefinition::new(
        key,
        |_header: &SessionHeader, _inherited: SessionLogOffset| 0u64,
        |state: &u64, event: &SessionEvent| -> Result<u64, DshError> {
            Ok(match &event.payload {
                EventPayload::Core(CoreEvent::UserMessage(_)) => state + 1,
                _ => *state,
            })
        },
    )
}

/// 最后一条用户消息的 id。
fn last_definition(key: &str) -> ProjectionDefinition<Option<String>> {
    ProjectionDefinition::new(
        key,
        |_header: &SessionHeader, _inherited: SessionLogOffset| None,
        |state: &Option<String>, event: &SessionEvent| -> Result<Option<String>, DshError> {
            Ok(match &event.payload {
                EventPayload::Core(CoreEvent::UserMessage(message)) => {
                    Some(message.id.as_str().to_string())
                }
                _ => state.clone(),
            })
        },
    )
}

/// 用例侧独立折叠：数用户消息条数、记最后一条的 id（不经过状态表 / 注册表）。
fn manual_fold(events: &[std::rc::Rc<SessionEvent>]) -> (u64, Option<String>) {
    let mut count = 0u64;
    let mut last = None;
    for event in events {
        if let EventPayload::Core(CoreEvent::UserMessage(message)) = &event.payload {
            count += 1;
            last = Some(message.id.as_str().to_string());
        }
    }
    (count, last)
}

/// P1-02-AC4：投影增量 == 从头折叠（每步比），`as_of_seq` 一致。
#[test]
fn p1_02_ac4_projection_matches_log_replay() {
    let harness = setup_store();
    let proj_fiber = harness
        .root
        .plugin(SessionProjectionPlugin, Value::Null)
        .expect("mount session-projection");
    block_on(proj_fiber.await_settled()).expect("session-projection active");
    let registry = harness
        .root
        .get(&SESSION_PROJECTIONS)
        .expect("sessionProjections service");

    let count = registry
        .register(
            &harness.root,
            count_definition("userCount").with_state_version(1),
        )
        .expect("register userCount");
    let last = registry
        .register(&harness.root, last_definition("lastUser"))
        .expect("register lastUser");

    let (session, _entered) = harness.open_session("s-ac4");
    let view = session.readonly_view();

    // ---- 空日志：三条路径都是初值 ----
    let empty = registry
        .read::<u64>(&*view, "userCount")
        .expect("read")
        .expect("entry");
    assert_eq!(*empty.value, 0);
    assert_eq!(empty.meta.seq, None, "an empty log has no watermark");
    assert_eq!(
        registry.snapshot(&*view, None).as_of_seq,
        None,
        "an empty log snapshot has no as_of_seq"
    );
    let (manual_count, manual_last) = manual_fold(&session.own_events());
    assert_eq!(manual_count, 0);
    assert_eq!(manual_last, None);

    // ---- 逐步追加：每一步都比「增量 == 从头折叠 == 用例侧折叠」 ----
    for step in 0..5u64 {
        let id = format!("u{step}");
        session.append(user_input(&id, "payload")).expect("append");

        // 路径 1：增量读（状态表的单元格随 append 推进；读面再按需补折）
        let incremental = registry
            .read::<u64>(&*view, "userCount")
            .expect("incremental read")
            .expect("entry");
        let incremental_last = registry
            .read::<Option<String>>(&*view, "lastUser")
            .expect("incremental read")
            .expect("entry");

        // 路径 2：从头折叠（同一份事件进全新数据视图：新 view_id → `build_cell` 从 init 折起）
        let replayed_data = harness.data_with_events(
            &format!("s-ac4-replay-{step}"),
            false,
            session.own_events(),
            SessionLogOffset::new(0),
        );
        let replay_view = replayed_data.readonly_view();
        let replayed = registry
            .read::<u64>(&*replay_view, "userCount")
            .expect("replay read")
            .expect("entry");
        let replayed_last = registry
            .read::<Option<String>>(&*replay_view, "lastUser")
            .expect("replay read")
            .expect("entry");

        // 路径 3：用例侧独立折叠（不经过状态表）
        let (manual_count, manual_last) = manual_fold(&session.own_events());

        assert_eq!(
            *incremental.value, manual_count,
            "step {step}: the incremental read equals the manual fold"
        );
        assert_eq!(
            *replayed.value, manual_count,
            "step {step}: the from-scratch replay equals the manual fold"
        );
        assert_eq!(
            *incremental.value, *replayed.value,
            "step {step}: incremental == from-scratch replay"
        );
        assert_eq!(
            incremental.meta.seq, replayed.meta.seq,
            "step {step}: both paths fold the same watermark"
        );
        assert_eq!(
            incremental.meta.seq,
            Some(SessionSeq::new(step)),
            "step {step}: the watermark is the last committed seq"
        );
        assert!(incremental.meta.registered && replayed.meta.registered);
        assert!(!incremental.meta.error && !replayed.meta.error);
        assert_eq!(
            *incremental_last.value, manual_last,
            "step {step}: the incremental lastUser equals the manual fold"
        );
        assert_eq!(
            *replayed_last.value, manual_last,
            "step {step}: the replayed lastUser equals the manual fold"
        );
        assert_eq!(
            *count.state_of(&*view).expect("handle state_of"),
            manual_count,
            "step {step}: the handle reads the same state"
        );
        assert_eq!(
            *last.state_of(&*view).expect("handle state_of"),
            manual_last,
            "step {step}: the handle reads the same last message id"
        );

        // as_of_seq：两条路径的一致快照切面相同（同一个日志位置）
        let snapshot = registry.snapshot(&*view, None);
        let replay_snapshot = registry.snapshot(&*replay_view, None);
        assert_eq!(
            snapshot.as_of_seq,
            Some(SessionSeq::new(step)),
            "step {step}: the snapshot cut is the last committed seq"
        );
        assert_eq!(
            snapshot.as_of_seq, replay_snapshot.as_of_seq,
            "step {step}: as_of_seq agrees between incremental and replayed views"
        );
        assert_eq!(
            snapshot.value::<u64>("userCount").map(|value| *value),
            Some(manual_count)
        );
        assert_eq!(
            replay_snapshot
                .value::<u64>("userCount")
                .map(|value| *value),
            Some(manual_count)
        );
        assert_eq!(
            snapshot.meta.get("userCount").map(|meta| meta.seq),
            replay_snapshot.meta.get("userCount").map(|meta| meta.seq),
            "step {step}: meta seq agrees"
        );
        assert_eq!(
            snapshot
                .value::<Option<String>>("lastUser")
                .map(|value| value.as_ref().clone()),
            Some(manual_last)
        );
    }

    // ---- 事件流过去之后再注册的投影：懒建单元格，也是从头折叠 ----
    let late = registry
        .register(
            &harness.root,
            count_definition("lateCount").with_state_version(1),
        )
        .expect("register a projection after events already flowed");
    let late_value = registry
        .read::<u64>(&*view, "lateCount")
        .expect("read")
        .expect("entry");
    assert_eq!(
        *late_value.value, 5,
        "a late projection folds the whole existing log from init"
    );
    assert_eq!(late_value.meta.seq, Some(SessionSeq::new(4)));
    session
        .append(user_input("u5", "after the late registration"))
        .expect("append");
    let late_after = registry
        .read::<u64>(&*view, "lateCount")
        .expect("read")
        .expect("entry");
    assert_eq!(
        *late_after.value, 6,
        "and then keeps advancing incrementally"
    );
    let replayed_data = harness.data_with_events(
        "s-ac4-replay-final",
        false,
        session.own_events(),
        SessionLogOffset::new(0),
    );
    let replay_view = replayed_data.readonly_view();
    assert_eq!(
        registry
            .read::<u64>(&*replay_view, "lateCount")
            .expect("read")
            .expect("entry")
            .value,
        late_after.value,
        "the late projection also matches a from-scratch replay"
    );

    // ---- 卸载后的读拒仍然成立（同一套接缝） ----
    count.dispose();
    let err = registry
        .read::<u64>(&*view, "userCount")
        .expect_err("a removed projection refuses");
    expect_error(&err, ErrorCode::ProjectionRemoved, &["userCount"]);
    // 两个句柄在 fiber 卸载之前显式放掉（dispose 幂等）。
    drop((last, late));

    block_on(proj_fiber.dispose());
    block_on(harness.sessions_fiber.dispose());
    block_on(harness.data_fiber.dispose());
}
