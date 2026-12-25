//! AC3：未知类型没有 `ignorable` 即拒、带则保留并跳过；4 个 retired 类型识别为仅日志。

mod support;

use dsh_core::error::ErrorCode;
use dsh_core::session::{
    derive_event_message, fold_surface, is_known_event_type, is_retired_event_type, EventPayload,
    RETIRED_EVENT_TYPES,
};
use serde_json::json;
use support::*;

/// P101-B12：未知类型没有 `ignorable` 即拒，有则保留并跳过。
#[test]
fn p101_b12_unknown_type_ignorable() {
    // 未知类型、没有 ignorable → unknown_event_type（消息带名字 + seq + 缺 ignorable）
    let required = envelope("nobody/knows-this", 0, json!({ "x": 1 }));
    let err = reject(&required, 0);
    expect_error(
        &err,
        ErrorCode::UnknownEventType,
        &[
            "event \"nobody/knows-this\"",
            "seq 0",
            "unknown event type",
            "ignorable",
        ],
    );

    // 带 ignorable: true → 保留为不透明载荷，且不进表面、不出消息
    let mut ignorable = envelope("nobody/knows-this", 0, json!({ "x": 1 }));
    ignorable["ignorable"] = json!(true);
    let event = parse(&ignorable, 0);
    assert!(matches!(event.payload, EventPayload::Opaque { .. }));
    assert_eq!(event.to_json(), ignorable);
    assert!(fold_surface(std::slice::from_ref(&event), &[])
        .unwrap()
        .nodes
        .is_empty());
    assert!(derive_event_message(&event, None).is_none());

    // plugin: 记录只能是 ignorable 事件；没有 ignorable 时消息点名 plugin 规则
    let plugin_required = envelope("plugin:demo/cache", 0, json!({ "hit": true }));
    let err = reject(&plugin_required, 0);
    expect_error(
        &err,
        ErrorCode::UnknownEventType,
        &[
            "event \"plugin:demo/cache\"",
            "seq 0",
            "plugin records must carry",
        ],
    );
    let mut plugin_ignorable = plugin_required.clone();
    plugin_ignorable["ignorable"] = json!(true);
    assert!(parse(&plugin_ignorable, 0).ignorable);

    // 未知 ignorable 记录上的表面元数据按 TS 口径忽略（不拒、不进表面）
    let mut with_op = envelope("nobody/knows-this", 0, json!({ "x": 1 }));
    with_op["ignorable"] = json!(true);
    with_op["surfaceOp"] = json!("append");
    let event = parse(&with_op, 0);
    assert!(event.surface.is_none());
    let fold = fold_surface(std::slice::from_ref(&event), &[]).unwrap();
    assert!(fold.nodes.is_empty());
    assert_eq!(fold.replace_generation, 0);
    assert_eq!(fold.content_generation, 0);

    // 已知非核心类型（50 个里的）不带 ignorable 也放行（名字在已知集里）
    let known_non_core = envelope("todo/write", 0, json!({ "items": [] }));
    assert!(matches!(
        parse(&known_non_core, 0).payload,
        EventPayload::Opaque { .. }
    ));
}

/// AC3：未知类型没有 ignorable 即拒、带 ignorable 保留并跳过。
#[test]
fn p1_01_ac3_unknown_type_refused_unless_ignorable() {
    // 拒：缺 ignorable（三种写法都试）
    for value in [
        envelope("future/event", 2, json!(null)),
        envelope("future/event", 2, json!({ "payload": [1, 2, 3] })),
    ] {
        let err = reject(&value, 2);
        expect_error(
            &err,
            ErrorCode::UnknownEventType,
            &[
                "event \"future/event\"",
                "seq 2",
                "unknown event type",
                "ignorable",
            ],
        );
    }

    // 保留并跳过：带 ignorable 的未知事件进日志（Opaque）、不进表面折叠的节点表
    let mut kept = envelope("future/event", 0, json!({ "payload": [1, 2, 3] }));
    kept["ignorable"] = json!(true);
    let kept_event = parse(&kept, 0);
    assert_eq!(kept_event.to_json(), kept);
    let fold = fold_surface(std::slice::from_ref(&kept_event), &[]).unwrap();
    assert!(fold.nodes.is_empty(), "未知 ignorable 事件不进表面");
    assert_eq!(fold.content_generation, 0);
    assert!(derive_event_message(&kept_event, None).is_none());

    // 已知类型带 ignorable 也允许（标志只是保真，不改变语义）
    let mut known_ignorable = envelope("turn/start", 0, json!({ "turn": 1 }));
    known_ignorable["ignorable"] = json!(true);
    assert!(parse(&known_ignorable, 0).ignorable);
}

/// P101-B13：4 个 retired 类型识别为仅日志（保留不强解）。
#[test]
fn p101_b13_retired_types_retained() {
    for (index, name) in RETIRED_EVENT_TYPES.iter().enumerate() {
        assert!(is_known_event_type(name), "{name} 在已知集里（保留）");
        assert!(is_retired_event_type(name), "{name} 是 retired 类型");
        let value = envelope(name, index as u64, json!({ "runId": "r1", "name": "wf" }));
        let event = parse(&value, index);
        assert!(matches!(event.payload, EventPayload::Opaque { .. }));
        assert_eq!(event.to_json(), value);
        // 仅日志：不出消息（不进表面由下面的闭合日志折叠用例覆盖）
        assert!(derive_event_message(&event, None).is_none());
    }
    assert_eq!(RETIRED_EVENT_TYPES.len(), 4);
    // retired 事件不能带表面元数据（不是表面类型）
    let mut with_op = envelope(
        "tool-workflow/run-start",
        0,
        json!({ "runId": "r1", "name": "wf" }),
    );
    with_op["surfaceOp"] = json!("append");
    let err = reject(&with_op, 0);
    expect_error(
        &err,
        ErrorCode::SurfaceMetadata,
        &[
            "event \"tool-workflow/run-start\"",
            "seq 0",
            "not surface-eligible",
        ],
    );
}

/// AC3：4 个 retired 类型识别为仅日志 —— 在真实日志里折叠时不进表面、不出消息，载荷原样保留。
#[test]
fn p1_01_ac3_retired_types_retained_opaque() {
    // 日志：turn/start(0), 4 个 retired(1..4), user/message(5)
    let mut values = vec![envelope("turn/start", 0, json!({ "turn": 0 }))];
    for (offset, name) in RETIRED_EVENT_TYPES.iter().enumerate() {
        values.push(envelope(name, 1 + offset as u64, json!({ "runId": "r1" })));
    }
    values.push(user_event(5, "u1", "hello"));
    let log = parse_log(&values);
    for (index, name) in RETIRED_EVENT_TYPES.iter().enumerate() {
        let event = &log[1 + index];
        assert_eq!(event.type_name(), *name);
        assert!(matches!(event.payload, EventPayload::Opaque { .. }));
        assert!(derive_event_message(event, None).is_none());
        assert_eq!(event.to_json(), values[1 + index]);
    }
    let fold = fold_surface(&log, &[]).unwrap();
    assert_eq!(
        fold.nodes,
        vec![dsh_core::session::SessionSeq::new(5)],
        "retired 事件不进表面，只有 user/message 是节点"
    );
    assert_eq!(fold.replace_generation, 0);
    assert_eq!(fold.content_generation, 0);
    let messages = dsh_core::session::derive_messages(&log, &fold).unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].id.as_str(), "u1");
}
