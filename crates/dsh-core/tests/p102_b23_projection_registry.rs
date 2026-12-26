//! P1-02 / T7 · P102-B23：投影接缝（方案 §6.5 / D-P1-02-10）——注册 / 一致快照读 / meta / 卸载后读拒 /
//! 重复注册拒 / 零内置定义 / `wire` 与 `summary` 只保形不消费。
//!
//! 判据：
//! 1. 零内置定义：服务一装上，注册表空、快照空、读未注册键回 `None`；
//! 2. 注册挂 effect：重复键在活注册期间再注册 → `projection_duplicate`；卸载（句柄 `dispose` / 所在
//!    fiber 卸载 / 插件卸载）后读 → `projection_removed`，快照里不再出现该键；
//! 3. 一致快照读：`as_of_seq` + 每键 meta（seq / registered / error / stateVersion）；多键同一个日志切面；
//! 4. `wire` / `summary` 只保形：诊断里看得见，读出来的仍是状态值（不是 wire 视图）；
//! 5. 转移失败停在原位：`meta.error = true`、`read` 抛那个错、`snapshot` 仍给前缀值 + `error`。

mod support;

use std::cell::RefCell;
use std::rc::Rc;

use cordis_core::{Context, CordisError, LocalBoxFuture, Plugin};
use dsh_core::error::{DshError, ErrorCode};
use dsh_core::session::{
    CoreEvent, EventPayload, SessionEvent, SessionHeader, SessionLogOffset, SessionSeq,
};
use dsh_core::session_projection::{
    ProjectionDefinition, ProjectionHandle, SessionProjectionPlugin, SESSION_PROJECTIONS,
};
use serde_json::{json, Value};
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

/// 用户消息 id 列表（`user/message` 每条 push）。
fn ids_definition(key: &str) -> ProjectionDefinition<Vec<String>> {
    ProjectionDefinition::new(
        key,
        |_header: &SessionHeader, _inherited: SessionLogOffset| Vec::<String>::new(),
        |state: &Vec<String>, event: &SessionEvent| -> Result<Vec<String>, DshError> {
            let mut next = state.clone();
            if let EventPayload::Core(CoreEvent::UserMessage(message)) = &event.payload {
                next.push(message.id.as_str().to_string());
            }
            Ok(next)
        },
    )
}

/// 注册所在 fiber 卸时释放投影的测试插件（证明「卸载 fiber 后活跃句柄回 0」）。
struct RegistrantPlugin {
    handle: Rc<RefCell<Option<Rc<ProjectionHandle<u64>>>>>,
}

impl Plugin for RegistrantPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        "test-projection-registrant"
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let registry = ctx.get(&SESSION_PROJECTIONS).ok_or_else(|| {
                CordisError::new(
                    cordis_core::ErrorCode::PluginInvalid,
                    "the sessionProjections service is not mounted",
                )
            })?;
            let handle = registry
                .register(&ctx, count_definition("fiberCount"))
                .map_err(|err| {
                    CordisError::new(cordis_core::ErrorCode::PluginInvalid, err.to_string())
                })?;
            *self.handle.borrow_mut() = Some(Rc::new(handle));
            Ok(())
        })
    }
}

/// P102-B23：投影接缝全套判据。
#[test]
fn p102_b23_projection_registry() {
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

    // ---- 1. 零内置定义 ----
    let fresh = registry.diagnostics();
    assert!(
        fresh.registrations.is_empty(),
        "zero built-in definitions: {:?}",
        fresh.registrations
    );
    assert_eq!(fresh.active, 0);
    assert_eq!(fresh.removed, 0);
    assert!(!fresh.unloaded);

    let (session, _entered) = harness.open_session("s-b23");
    let view = session.readonly_view();
    assert!(
        registry
            .read::<u64>(&*view, "userCount")
            .expect("an unregistered key is Ok(None)")
            .is_none(),
        "an unregistered key reads as None (same as read_state)"
    );
    let empty = registry.snapshot(&*view, None);
    assert!(empty.values.is_empty(), "no values before any registration");
    assert!(empty.meta.is_empty());
    assert_eq!(empty.as_of_seq, None, "an empty log has no as_of_seq");

    // ---- 2. 注册（wire / summary 只保形）+ 重复注册拒 ----
    let handle = registry
        .register(
            &harness.root,
            count_definition("userCount")
                .with_state_version(2)
                .with_wire(json!({ "view": "count", "kind": "summary" }))
                .with_summary(false),
        )
        .expect("register userCount");
    assert_eq!(handle.key(), "userCount");
    assert!(handle.is_registered());
    let err = registry
        .register(&harness.root, count_definition("userCount"))
        .expect_err("a live key refuses a second registration");
    expect_error(&err, ErrorCode::ProjectionDuplicate, &["userCount"]);

    let diag = registry.diagnostics();
    assert_eq!(diag.active, 1, "one live registration");
    assert_eq!(diag.registrations.len(), 1);
    assert_eq!(diag.registrations[0].key, "userCount");
    assert_eq!(diag.registrations[0].state_version, Some(2));
    assert_eq!(
        diag.registrations[0].wire,
        Some(json!({ "view": "count", "kind": "summary" })),
        "wire is accepted and kept as shape metadata"
    );
    assert!(
        !diag.registrations[0].summary,
        "summary is kept as shape metadata"
    );
    assert!(diag.registrations[0].registered);

    // 读出来的是状态值（u64 计数），不是 wire JSON：wire / summary 不消费
    let zero = registry
        .read::<u64>(&*view, "userCount")
        .expect("read")
        .expect("the live key has an entry");
    assert_eq!(*zero.value, 0);
    assert_eq!(zero.meta.seq, None, "no event folded yet");
    assert_eq!(zero.meta.state_version, Some(2));
    assert!(zero.meta.registered);
    assert!(!zero.meta.error);

    // 第二个投影键（不同状态类型）：多键快照要同一个日志切面
    let ids = registry
        .register(&harness.root, ids_definition("userIds"))
        .expect("register userIds");

    // ---- 3. 一致快照读（as_of_seq + 每键 meta） ----
    session
        .append(user_input("u1", "first"))
        .expect("append u1");
    session
        .append(user_input("u2", "second"))
        .expect("append u2");
    session
        .append(user_input("u3", "third"))
        .expect("append u3");
    assert_eq!(ids.key(), "userIds");

    let after = registry
        .read::<u64>(&*view, "userCount")
        .expect("read")
        .expect("entry");
    assert_eq!(
        *after.value, 3,
        "incremental read counts three user messages"
    );
    assert_eq!(after.meta.seq, Some(SessionSeq::new(2)));

    let snapshot = registry.snapshot(&*view, None);
    assert_eq!(snapshot.as_of_seq, Some(SessionSeq::new(2)));
    assert_eq!(
        snapshot.value::<u64>("userCount").map(|value| *value),
        Some(3)
    );
    assert_eq!(
        snapshot
            .value::<Vec<String>>("userIds")
            .map(|value| value.as_slice().to_vec()),
        Some(vec!["u1".to_string(), "u2".to_string(), "u3".to_string()]),
        "every key reflects the same log cut"
    );
    let count_meta = snapshot.meta.get("userCount").expect("userCount meta");
    assert_eq!(count_meta.seq, Some(SessionSeq::new(2)));
    assert_eq!(count_meta.state_version, Some(2));
    assert!(count_meta.registered);
    assert!(!count_meta.error);
    let ids_meta = snapshot.meta.get("userIds").expect("userIds meta");
    assert_eq!(ids_meta.seq, Some(SessionSeq::new(2)));
    assert!(ids_meta.registered);
    assert!(snapshot.error.is_none());

    // 选键读：只算选中的键；选不存在的键 → 空 values/meta，但 as_of_seq 仍是日志切面
    let only_count = registry.snapshot(&*view, Some(&["userCount"]));
    assert_eq!(only_count.values.len(), 1);
    assert!(only_count.meta.contains_key("userCount"));
    assert!(!only_count.meta.contains_key("userIds"));
    assert_eq!(only_count.as_of_seq, Some(SessionSeq::new(2)));
    let missing = registry.snapshot(&*view, Some(&["nope"]));
    assert!(missing.values.is_empty());
    assert!(missing.meta.is_empty());
    assert_eq!(
        missing.as_of_seq,
        Some(SessionSeq::new(2)),
        "as_of_seq is the log cut, not a key"
    );

    // ---- 4. 转移失败停在原位 ----
    let boom = registry
        .register(
            &harness.root,
            ProjectionDefinition::new(
                "boom",
                |_header: &SessionHeader, _inherited: SessionLogOffset| 0u64,
                |state: &u64, event: &SessionEvent| -> Result<u64, DshError> {
                    if event.seq.get() >= 1 {
                        return Err(DshError::new(
                            ErrorCode::LogCorrupt,
                            format!("boom at seq {}", event.seq.get()),
                        ));
                    }
                    Ok(state + 1)
                },
            ),
        )
        .expect("register boom");
    let err = registry
        .read::<u64>(&*view, "boom")
        .expect_err("a stopped transition is thrown by read");
    expect_error(&err, ErrorCode::LogCorrupt, &["boom at seq 1"]);
    let snapshot = registry.snapshot(&*view, None);
    let boom_meta = snapshot.meta.get("boom").expect("boom meta");
    assert!(boom_meta.error, "the stopped key reports meta.error");
    assert_eq!(
        boom_meta.seq,
        Some(SessionSeq::new(0)),
        "the stopped key stays at the prefix it accepted"
    );
    assert_eq!(
        snapshot.value::<u64>("boom").map(|value| *value),
        Some(1),
        "snapshot still serves the accepted prefix value"
    );
    assert_eq!(
        snapshot.error.as_ref().map(DshError::code),
        Some(ErrorCode::LogCorrupt),
        "the snapshot carries the first stopped key's error"
    );
    assert_eq!(
        snapshot.value::<u64>("userCount").map(|value| *value),
        Some(3),
        "other keys keep advancing"
    );
    assert_eq!(boom.key(), "boom");

    // ---- 5. 卸载（句柄 dispose）：读拒 projection_removed，快照里不再出现 ----
    handle.dispose();
    handle.dispose(); // 幂等
    assert!(!handle.is_registered());
    let err = registry
        .read::<u64>(&*view, "userCount")
        .expect_err("a removed key refuses reads");
    expect_error(
        &err,
        ErrorCode::ProjectionRemoved,
        &["userCount", "removed"],
    );
    let snapshot = registry.snapshot(&*view, None);
    assert!(!snapshot.values.contains_key("userCount"));
    assert!(!snapshot.meta.contains_key("userCount"));
    assert!(
        snapshot.values.contains_key("userIds"),
        "the other live key still reads"
    );
    assert_eq!(
        *handle
            .state_of(&*view)
            .expect("the retained handle still folds"),
        3,
        "a retained handle folds with its original unit after release (TS shape)"
    );
    let diag = registry.diagnostics();
    assert_eq!(diag.active, 2, "userIds + boom are still live");
    assert_eq!(diag.removed, 1);
    assert!(!diag
        .registrations
        .iter()
        .any(|registration| { registration.key == "userCount" && registration.registered }));

    // 释放之后可以再注册同一个键：状态表开新一代、从 init 重折叠
    let again = registry
        .register(
            &harness.root,
            count_definition("userCount").with_state_version(2),
        )
        .expect("a released key can register again");
    let value = registry
        .read::<u64>(&*view, "userCount")
        .expect("read")
        .expect("entry");
    assert_eq!(*value.value, 3, "the new generation refolds the whole log");
    assert!(value.meta.registered);
    let diag = registry.diagnostics();
    assert_eq!(diag.active, 3);
    assert_eq!(diag.removed, 0, "the key is live again");

    // ---- 6. 卸载注册所在的 fiber：活跃句柄回 0、读拒 ----
    let slot: Rc<RefCell<Option<Rc<ProjectionHandle<u64>>>>> = Rc::new(RefCell::new(None));
    let fiber = harness
        .root
        .plugin(
            RegistrantPlugin {
                handle: Rc::clone(&slot),
            },
            Value::Null,
        )
        .expect("mount the test registrant");
    block_on(fiber.await_settled()).expect("the registrant activated");
    assert_eq!(registry.diagnostics().active, 4);
    assert!(
        registry
            .read::<u64>(&*view, "fiberCount")
            .expect("read")
            .is_some(),
        "the fiber-owned projection reads while the fiber is live"
    );
    block_on(fiber.dispose());
    assert!(
        !slot.borrow().as_ref().expect("handle").is_registered(),
        "disposing the owner fiber releases the registration"
    );
    let err = registry
        .read::<u64>(&*view, "fiberCount")
        .expect_err("the fiber-owned key is removed with its fiber");
    expect_error(&err, ErrorCode::ProjectionRemoved, &["fiberCount"]);
    assert_eq!(
        registry.diagnostics().active,
        3,
        "active registrations drop back when the owner fiber unloads"
    );

    // ---- 7. 卸载 sessionProjections 插件：整张表已卸载，所有读都拒 ----
    block_on(proj_fiber.dispose());
    let diag = registry.diagnostics();
    assert!(
        diag.unloaded,
        "unloading the plugin marks the seam unloaded"
    );
    assert_eq!(diag.active, 0, "unload releases every live registration");
    let err = registry
        .read::<u64>(&*view, "userCount")
        .expect_err("the unloaded seam refuses reads");
    expect_error(&err, ErrorCode::ProjectionRemoved, &["sessionProjections"]);
    let snapshot = registry.snapshot(&*view, None);
    assert!(snapshot.values.is_empty());
    assert!(snapshot.meta.is_empty());
    assert!(
        harness.root.get(&SESSION_PROJECTIONS).is_none(),
        "the service is gone with its plugin"
    );
    let err = registry
        .register(&harness.root, count_definition("late"))
        .expect_err("an unloaded registry refuses registration");
    expect_error(&err, ErrorCode::DataUnavailable, &["late"]);
    assert!(
        diag.reads > 0 && diag.refusals > 0,
        "diagnostics count reads and refusals"
    );

    block_on(harness.sessions_fiber.dispose());
    block_on(harness.data_fiber.dispose());
    // 三个句柄与「再注册」的那一个在这里显式放掉（卸载与释放都是幂等的）。
    drop((again, ids, boom, zero));
}
