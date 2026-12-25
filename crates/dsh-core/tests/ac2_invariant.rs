//! AC2：「模型可见 = 已落日志」不变式（§8）的五个可判定形态 + 固定种子的性质用例。
//!
//! 每条断言都在 `support::runtime` 里（A1–A5），`append_and_check` / `append_batch_and_check`
//! 在每次 append 之后**自动**调用（不靠人记得调）。
//!
//! ## 三条反例（方案 §8.4；实测均变红，不是口号）
//!
//! 1. 把 `derive_messages` 改成读「独立的消息缓存 / 整份日志的投影」而不看表面节点
//!    → **A1** 红（`p1_01_ac2_replacement_hides_but_keeps_log`：节点投影里没有被遮蔽节点派生出的消息）
//!    与 **A5** 红（性质用例：`derive_messages()` 不再等于「按当前 nodes 从头投影」）；
//! 2. 把 `append` 改成「候选先入日志、校验失败也不回滚」→ **A3** 红
//!    （每条 AC2 用例的 `assert_rejected_append_leaves_view_unchanged`：日志长度 / 可读性前后不相等）；
//! 3. 把 `assistant/attempt` 也放进表面节点 → **A4** 红
//!    （`p1_01_ac2_logged_attempt_not_visible` / `p1_01_ac2_visible_subset_of_logged`：仅日志事件进了 nodes）。
//!
//! 任何一条反例跑出绿 = 断言没写对（回退重写断言，不改反例）。

mod support;

use dsh_core::error::ErrorCode;
use dsh_core::session::{CoreEvent, EventInput, EventPayload, SessionSeq};
use dsh_core::values::MessageRole;
use serde_json::json;
use support::runtime::*;

/// 一个不是无损 JSON 的合法名字事件：`todo/write`（50 个非核心名之一）带 `-0.0`。
fn not_lossless_candidate() -> EventInput {
    let negative_zero = serde_json::Number::from_f64(-0.0).expect("finite f64");
    log_input(EventPayload::Opaque {
        type_name: "todo/write".to_string(),
        data: json!({ "items": [], "ratio": negative_zero }),
    })
}

/// AC2 / P101-B26：可见面 ⊆ 已落日志（A1）。
#[test]
fn p1_01_ac2_visible_subset_of_logged() {
    let harness = setup_store();
    let (session, _entered) = harness.open_session("s-a1");

    // 每一步之后 A1–A5 自动跑（append_and_check → check_invariants）
    append_and_check(&session, system_input("sys", "system prompt"), &[]);
    append_and_check(&session, user_input("u1", "hello"), &[]);
    append_and_check(&session, log_input(turn_start_payload(0)), &[]);
    append_and_check(&session, log_input(attempt_payload(0, 0)), &[]);
    append_and_check(&session, assistant_input("a1", ""), &[]);
    append_and_check(&session, assistant_input("a2", "answer"), &[]);
    append_and_check(&session, tool_result_input("t1", "c1", "ok"), &[]);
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

    // 可见面逐项可追溯到日志里的表面节点
    let view = session.surface().expect("surface");
    let derived = session.derive_messages().expect("derive");
    let log_len = session.seq().get();
    let message_ids: Vec<&str> = derived.iter().map(|message| message.id.as_str()).collect();
    assert_eq!(
        message_ids,
        vec!["sys", "u1", "a2", "t1"],
        "空内容的 assistant 节点不出消息"
    );
    for seq in &view.nodes {
        assert!(seq.get() < log_len, "node seq {seq} must be in the log");
        let event = session.event_at(*seq).expect("node event");
        assert!(event.is_surface_type());
    }
    // 每个派生消息都来自某个节点投影
    let mut from_nodes = Vec::new();
    for seq in &view.nodes {
        let event = session.event_at(*seq).expect("node event");
        if let Some(message) = session.derive_event_message(&event).expect("derive event") {
            from_nodes.push(message.id.as_str().to_string());
        }
    }
    assert_eq!(
        from_nodes,
        message_ids
            .iter()
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
    );
}

/// AC2 / P101-B27：被拒的 append 不改可见面（A3），逐条校验规则各一个负例。
#[test]
fn p1_01_ac2_rejected_append_leaves_view_unchanged() {
    let harness = setup_store();
    let (session, _entered) = harness.open_session("s-a3");
    append_and_check(&session, system_input("sys", "system prompt"), &[]);
    append_and_check(&session, user_input("u1", "hello"), &[]);
    append_and_check(&session, user_input("u2", "again"), &[]);
    append_and_check(&session, tool_result_input("t1", "c1", "ok"), &[]);

    // 未知类型：写入边界闸
    assert_rejected_append_leaves_view_unchanged(
        &session,
        bad_unknown_candidate(),
        ErrorCode::UnknownEventType,
    );
    // 不是无损 JSON
    assert_rejected_append_leaves_view_unchanged(
        &session,
        not_lossless_candidate(),
        ErrorCode::NotJson,
    );
    // 节点 0 的系统消息只能被 system/message 单节点覆盖
    assert_rejected_append_leaves_view_unchanged(
        &session,
        replace_input(user_payload("u9", "cover head"), 0, 0, &[0]),
        ErrorCode::SurfaceHead,
    );
    // replace 的源事件没覆盖被遮蔽节点（表面节点 1 = user seq1）
    assert_rejected_append_leaves_view_unchanged(
        &session,
        replace_input(user_payload("u9", "missing source"), 1, 1, &[0]),
        ErrorCode::SurfaceReplace,
    );
    // tool/result 替换只许改 content（把 turn 改掉）
    let mut rewritten = tool_result_payload("t1", "c1", false, "rewritten");
    if let EventPayload::Core(CoreEvent::ToolResult(payload)) = &mut rewritten {
        payload.turn = 7;
    }
    assert_rejected_append_leaves_view_unchanged(
        &session,
        replace_input(rewritten, 3, 3, &[3]),
        ErrorCode::ToolResultRewrite,
    );
    // 表面元数据：replace 的 startSeq 越界
    assert_rejected_append_leaves_view_unchanged(
        &session,
        replace_input(user_payload("u9", "out of range"), 99, 99, &[99]),
        ErrorCode::SurfaceMetadata,
    );
    // 消息形状（role 不符：user/message 的载荷写 role = assistant）
    let mut wrong_role = user_message("u9", "wrong role");
    wrong_role.role = MessageRole::Assistant;
    assert_rejected_append_leaves_view_unchanged(
        &session,
        append_input(EventPayload::Core(CoreEvent::UserMessage(wrong_role))),
        ErrorCode::MessageShape,
    );
    // 拒绝之后仍然能正常追加（状态没被半写）
    append_and_check(&session, user_input("u3", "still fine"), &[]);
    assert_eq!(session.derive_messages().expect("derive").len(), 5);
}

/// AC2：未落日志的候选不可见（A2）；追加之后才会出现。
#[test]
fn p1_01_ac2_unlogged_candidate_never_visible() {
    let harness = setup_store();
    let (session, _entered) = harness.open_session("s-a2");
    append_and_check(&session, user_input("u1", "hello"), &[]);

    let before = snapshot(&session);
    let candidate = assert_unlogged_candidate_never_visible(&session);
    assert_eq!(before.log_len, 1);
    assert_eq!(before.messages.len(), 1);
    assert_eq!(
        snapshot(&session),
        before,
        "an unappended candidate must not be visible"
    );

    // 真正追加之后才出现
    let event = append_and_check(&session, candidate, &[]);
    assert_eq!(event.seq, SessionSeq::new(1));
    let derived = session.derive_messages().expect("derive");
    let ids: Vec<&str> = derived.iter().map(|message| message.id.as_str()).collect();
    assert_eq!(ids.len(), 2);
    assert!(ids.iter().any(|id| id.starts_with("a2-probe-")));
    assert_eq!(session.surface().expect("surface").nodes.len(), 2);
}

/// AC2：仅日志事件永不入可见面（A4）；表面类型但内容为空的节点在节点表、不出消息。
#[test]
fn p1_01_ac2_logged_attempt_not_visible() {
    let harness = setup_store();
    let (session, _entered) = harness.open_session("s-a4");
    let log_only = vec![
        log_input(turn_start_payload(0)),
        log_input(step_start_payload(0, 0)),
        log_input(attempt_payload(0, 0)),
        log_input(step_end_payload(0, 0)),
        log_input(turn_end_payload(0)),
        log_input(request_header_payload(
            "p",
            "m",
            Vec::new(),
            dsh_core::session::RequestHeaderReason::Initial,
            false,
        )),
        log_input(request_context_payload("p", "m")),
    ];
    for input in log_only {
        append_and_check(&session, input, &[]);
    }
    let view = session.surface().expect("surface");
    let derived = session.derive_messages().expect("derive");
    assert!(
        view.nodes.is_empty(),
        "log-only events never enter the surface"
    );
    assert!(derived.is_empty(), "log-only events never derive messages");
    assert_eq!(session.seq().get(), 7, "all seven events are in the log");

    // 空内容的 system / assistant 节点：在 nodes 里，但不出消息
    append_and_check(&session, system_input("sys-empty", ""), &[]);
    append_and_check(&session, assistant_input("a-empty", ""), &[]);
    let view = session.surface().expect("surface");
    assert_eq!(view.nodes.len(), 2);
    assert_eq!(view.system_nodes.len(), 1);
    assert!(
        view.system_nodes[0].is_empty,
        "empty-content system node is reported as empty"
    );
    let derived = session.derive_messages().expect("derive");
    assert!(
        derived.is_empty(),
        "empty-content system / assistant nodes derive no message"
    );

    // 非空的后继节点才出消息
    append_and_check(&session, user_input("u1", "visible"), &[]);
    let derived = session.derive_messages().expect("derive");
    assert_eq!(derived.len(), 1);
    assert_eq!(derived[0].id.as_str(), "u1");
}

/// AC2：替换只遮挡可见面，不删日志（A5）。
#[test]
fn p1_01_ac2_replacement_hides_but_keeps_log() {
    let harness = setup_store();
    let (session, _entered) = harness.open_session("s-a5");
    append_and_check(&session, system_input("sys", "system prompt"), &[]);
    append_and_check(&session, user_input("u1", "question"), &[]);
    append_and_check(&session, assistant_input("a1", "first answer"), &[]);

    // user/message 允许携带 sourceEventSeqs（assistant/message 禁止）
    let event = append_and_check(
        &session,
        replace_input(user_payload("u2", "rewritten answer"), 2, 2, &[2]),
        &[],
    );
    assert_eq!(event.seq, SessionSeq::new(3));
    assert_replacement_hides_but_keeps_log(&session, &event, &[SessionSeq::new(2)], &[]);

    // 被遮蔽的节点还在日志里，但不在表面、不出消息
    assert!(
        session.event_at(SessionSeq::new(2)).is_some(),
        "shadowed event stays in the log"
    );
    let view = session.surface().expect("surface");
    assert_eq!(
        view.nodes,
        vec![SessionSeq::new(0), SessionSeq::new(1), SessionSeq::new(3)]
    );
    assert_eq!(view.replace_generation, 1);
    assert_eq!(view.content_generation, 1);
    let derived = session.derive_messages().expect("derive");
    let ids: Vec<&str> = derived.iter().map(|message| message.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["sys", "u1", "u2"],
        "the replacement message appears, the shadowed one does not"
    );
    assert_eq!(session.seq().get(), 4, "the log only grows");
}

/// AC2 / §8.2 A1（口径补记 2 第 3 项）：中段 replace 是原地 splice——替换节点插到老节点中间，
/// 后面旧节点的 seq 比它小；表面节点是有序集合而不是单调序列。**不占 P101-B* 编号**（返工卡
/// `w_e5022230` 的单点用例）。
#[test]
fn p1_01_ac2_mid_log_replace_splices_surface() {
    let harness = setup_store();
    let (session, _entered) = harness.open_session("s-a1-mid");
    append_and_check(&session, system_input("sys", "system prompt"), &[]);
    append_and_check(&session, user_input("u1", "first question"), &[]);
    append_and_check(&session, assistant_input("a1", "first answer"), &[]);
    append_and_check(&session, user_input("u3", "last question"), &[]);
    assert_eq!(
        session.surface().expect("surface").nodes,
        vec![
            SessionSeq::new(0),
            SessionSeq::new(1),
            SessionSeq::new(2),
            SessionSeq::new(3)
        ],
        "four surface nodes before the replace"
    );

    // 覆盖中间一段（节点 1..=2）的 replace：替换事件的 seq 是当时的日志末位（4）
    let event = append_and_check(
        &session,
        replace_input(user_payload("u-rep", "merged middle"), 1, 2, &[1, 2]),
        &[],
    );
    assert_eq!(
        event.seq,
        SessionSeq::new(4),
        "the replacement is the last event of the log"
    );

    // 节点 = 原前缀 + [替换节点] + 余下节点；后面的旧节点 seq(3) 比替换节点 seq(4) 小
    let nodes = session.surface().expect("surface").nodes;
    assert_eq!(
        nodes,
        vec![SessionSeq::new(0), SessionSeq::new(4), SessionSeq::new(3)],
        "middle replace splices in place: prefix + [replacement] + remaining nodes"
    );
    for (index, seq) in nodes.iter().enumerate() {
        assert!(
            !nodes[..index].contains(seq),
            "surface nodes must not repeat (seq {seq} appears again at index {index})"
        );
    }
    let derived = session.derive_messages().expect("derive");
    let ids: Vec<&str> = derived.iter().map(|message| message.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["sys", "u-rep", "u3"],
        "derived messages follow the surface node order (not seq order)"
    );

    // 被遮蔽节点仍在日志里、不在节点表；派生 == 按当前节点从头投影（A5）
    assert_replacement_hides_but_keeps_log(
        &session,
        &event,
        &[SessionSeq::new(1), SessionSeq::new(2)],
        &[],
    );

    // 中段替换之后的 A1–A4 + 派生等价：A1 的「⊆ 日志 + 无重复 + 顺序即表面顺序」在这里成立
    // （返工前的 `seq > previous` 断言会在这一步变红：4 之后是 3）。
    check_invariants(&session, &[]);
}

/// 固定种子的性质用例：200 步，每步随机做「合法 append / 非法 append / replace / 注册或卸载投影」，
/// 每一步之后跑 A1–A5（主体在 `support::runtime::property_run`）。
#[test]
fn p1_01_ac2_property_fixed_seed_200_steps() {
    property_run(20_261_225, 200);
}
