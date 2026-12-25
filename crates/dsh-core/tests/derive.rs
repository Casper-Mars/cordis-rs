//! AC1（派生纯函数半边）：单事件派生（附录 C.1）与按表面节点顺序派生消息。

mod support;

use std::rc::Rc;

use dsh_core::session::{
    derive_event_message, derive_messages, fold_surface, CoreEvent, EventPayload,
    SessionMessageProjection, SessionSeq,
};
use dsh_core::values::{ContentBlock, MessageRole, TextBlock};
use serde_json::json;
use support::*;

/// P101-B14：单事件投影的五类型规则 + 空内容不出消息。
#[test]
fn p101_b14_derive_event_message() {
    // user/message：`data` 本身就是消息
    let user = parse(&user_event(0, "u1", "hi"), 0);
    let message = derive_event_message(&user, None).expect("user/message projects its own message");
    assert_eq!(message.id.as_str(), "u1");
    assert_eq!(message.role, MessageRole::User);
    assert!(
        matches!(message.content.first(), Some(ContentBlock::Text(block)) if block.text == "hi")
    );

    // system / developer / assistant：内容为空 → 无消息；非空 → data.message
    let system = parse(&system_event(0, "s1", "prompt"), 0);
    let message = derive_event_message(&system, None).expect("system/message projects its message");
    assert_eq!(message.id.as_str(), "s1");
    assert_eq!(message.role, MessageRole::System);

    let empty_system = parse(&system_event(0, "s2", ""), 0);
    assert!(
        derive_event_message(&empty_system, None).is_none(),
        "空内容的 system 节点不出消息"
    );

    let assistant = parse(&assistant_event(0, "a1", "answer"), 0);
    let message = derive_event_message(&assistant, None).expect("assistant/message projects");
    assert_eq!(message.role, MessageRole::Assistant);
    let empty_assistant = parse(&assistant_event(0, "a2", ""), 0);
    assert!(
        derive_event_message(&empty_assistant, None).is_none(),
        "空内容的 assistant 不出消息"
    );

    let developer = parse(
        &append_event(
            "developer/message",
            0,
            developer_data(0, 0, "d1", json!([]), None),
        ),
        0,
    );
    assert!(
        derive_event_message(&developer, None).is_none(),
        "空内容的 developer 不出消息"
    );
    let developer_with_block = parse(
        &append_event(
            "developer/message",
            0,
            developer_data(
                0,
                0,
                "d2",
                json!([{ "type": "tool-removal", "toolName": "t1" }]),
                None,
            ),
        ),
        0,
    );
    let message = derive_event_message(&developer_with_block, None)
        .expect("non-empty developer projects its message");
    assert_eq!(message.role, MessageRole::Developer);

    // tool/result：data.message
    let tool_result = parse(&tool_result_event(0, "t1", "c1", "ok"), 0);
    let message = derive_event_message(&tool_result, None).expect("tool/result projects");
    assert_eq!(message.role, MessageRole::Tool);
    assert_eq!(
        message.tool_call_id.as_ref().map(|id| id.as_str()),
        Some("c1")
    );

    // 仅日志事件与未知 ignorable 记录：无消息
    let log_only = [
        envelope("turn/start", 0, json!({ "turn": 0 })),
        envelope("step/start", 0, json!({ "turn": 0, "step": 0 })),
        envelope("step/end", 0, json!({ "turn": 0, "step": 0 })),
        envelope(
            "assistant/attempt",
            0,
            json!({ "turn": 0, "step": 0, "stream": [] }),
        ),
        envelope("request/header", 0, request_header_data("p", "m")),
        envelope("request/context", 0, request_context_data()),
        envelope("session/end-seed", 0, json!({ "inherited": true })),
        envelope("todo/write", 0, json!({ "items": [] })),
    ];
    for value in log_only {
        let event = parse(&value, 0);
        assert!(
            derive_event_message(&event, None).is_none(),
            "{} 不该派生消息",
            event.type_name()
        );
    }
    let mut unknown = envelope("future/event", 0, json!({ "x": 1 }));
    unknown["ignorable"] = json!(true);
    assert!(derive_event_message(&parse(&unknown, 0), None).is_none());

    // 投影覆盖：有投影结果就直接返回它（即使是仅日志事件）
    let projected = Rc::new(dsh_core::values::Message {
        id: dsh_core::session::MessageId::new("projected").unwrap(),
        role: MessageRole::User,
        content: vec![ContentBlock::Text(TextBlock {
            text: "from projection".into(),
            extra: Default::default(),
        })],
        source: dsh_core::values::MessageSource::of_kind("user").unwrap(),
        tool_call_id: None,
        is_error: None,
        extra: Default::default(),
    });
    let turn_start = parse(&envelope("turn/start", 0, json!({ "turn": 0 })), 0);
    let derived = derive_event_message(&turn_start, Some(&projected)).expect("projection wins");
    assert_eq!(derived.id.as_str(), "projected");
    let user_override = derive_event_message(&user, Some(&projected)).expect("projection wins");
    assert_eq!(user_override.id.as_str(), "projected");
}

/// AC1：单事件派生规则（附录 C.1 逐条）与 derive_messages 的节点顺序 / 空内容跳过。
#[test]
fn p1_01_ac1_derive_event_message_rules() {
    // 日志：system(0, 空内容), system(1, 有内容), user(2), assistant(3, 空), assistant(4, 有内容), tool/result(5)
    let values = vec![
        system_event(0, "s-empty", ""),
        system_event(1, "s-full", "prompt"),
        user_event(2, "u1", "hi"),
        assistant_event(3, "a-empty", ""),
        assistant_event(4, "a-full", "answer"),
        tool_result_event(5, "t1", "c1", "ok"),
    ];
    let log = parse_log(&values);
    let fold = fold_surface(&log, &[]).unwrap();
    assert_eq!(
        fold.nodes,
        vec![
            SessionSeq::new(0),
            SessionSeq::new(1),
            SessionSeq::new(2),
            SessionSeq::new(3),
            SessionSeq::new(4),
            SessionSeq::new(5),
        ],
        "六个表面事件都进节点表（含空内容的节点）"
    );
    let messages = derive_messages(&log, &fold).unwrap();
    let ids: Vec<&str> = messages.iter().map(|message| message.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["s-full", "u1", "a-full", "t1"],
        "空内容的 system / assistant 节点留在节点表但不出消息；顺序按节点顺序"
    );
    let roles: Vec<MessageRole> = messages.iter().map(|message| message.role).collect();
    assert_eq!(
        roles,
        vec![
            MessageRole::System,
            MessageRole::User,
            MessageRole::Assistant,
            MessageRole::Tool
        ]
    );
    assert_eq!(messages[1].content.len(), 1);

    // derive_messages 等于「对每个节点调 derive_event_message，丢掉无消息」
    let expected: Vec<Rc<dsh_core::values::Message>> = fold
        .nodes
        .iter()
        .filter_map(|seq| derive_event_message(&log[seq.get() as usize], None))
        .collect();
    assert_eq!(messages, expected);

    // 投影结果按 seq 覆盖对应节点的派生内容（不改节点成员、不新增消息）
    let projected = Rc::new(dsh_core::values::Message {
        id: dsh_core::values::MessageId::new("u1").unwrap(),
        role: MessageRole::User,
        content: vec![ContentBlock::Text(TextBlock {
            text: "offloaded".into(),
            extra: Default::default(),
        })],
        source: dsh_core::values::MessageSource::of_kind("user").unwrap(),
        tool_call_id: None,
        is_error: None,
        extra: Default::default(),
    });
    let mut fold_with_projection = fold.clone();
    fold_with_projection
        .projected_messages
        .insert(SessionSeq::new(2), projected);
    let messages = derive_messages(&log, &fold_with_projection).unwrap();
    assert_eq!(messages.len(), 4, "投影不改节点成员，消息条数不变");
    assert!(matches!(
        messages[1].content.first(),
        Some(ContentBlock::Text(block)) if block.text == "offloaded"
    ));
    assert_eq!(fold_with_projection.nodes, fold.nodes, "投影不改表面节点");

    // 事件类型与载荷变体一一对应（名字由变体决定，不可能不一致）
    let payload = &log[2].payload;
    assert!(matches!(
        payload,
        EventPayload::Core(CoreEvent::UserMessage(_))
    ));
    assert_eq!(log[2].type_name(), "user/message");
}

/// 投影定义真的能改派生内容（`derive_messages` 读到投影后的文本），节点成员不变。
#[test]
fn derive_messages_apply_projections_without_changing_nodes() {
    let values = vec![
        user_event(0, "u1", "original"),
        envelope(
            "image/offload",
            1,
            image_offload_data(0, "offloaded placeholder"),
        ),
    ];
    let log = parse_log(&values);
    let projections: Vec<Rc<dyn SessionMessageProjection>> = vec![Rc::new(OffloadProjection)];
    let fold = fold_surface(&log, &projections).unwrap();
    assert_eq!(fold.nodes, vec![SessionSeq::new(0)]);
    assert_eq!(
        fold.content_generation, 1,
        "一次投影让 content_generation +1"
    );
    assert_eq!(fold.replace_generation, 0);
    let messages = derive_messages(&log, &fold).unwrap();
    assert_eq!(messages.len(), 1);
    assert!(matches!(
        messages[0].content.first(),
        Some(ContentBlock::Text(block)) if block.text == "offloaded placeholder"
    ));
    assert_eq!(messages[0].id.as_str(), "u1", "消息身份保留");
}
