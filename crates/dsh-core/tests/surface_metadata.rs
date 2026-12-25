//! P101-B2 与 AC4（表面元数据规则）：表面类型必带 `surfaceOp`、非表面类型不得带、
//! `surfaceOp` 形状与源引用的形状（§5.5 / §6.7 `session.surface_metadata`）。

mod support;

use dsh_core::error::ErrorCode;
use dsh_core::session::{SessionSeq, SurfaceOp};
use serde_json::json;
use support::*;

/// P101-B2：表面类型必带 `surfaceOp`、非表面类型不得带。
#[test]
fn p101_b2_surface_metadata_rules() {
    // 表面类型缺 surfaceOp → surface_metadata
    let missing_op = envelope("user/message", 0, user_data("u1", "hi"));
    let err = reject(&missing_op, 0);
    expect_error(
        &err,
        ErrorCode::SurfaceMetadata,
        &[
            "event \"user/message\"",
            "seq 0",
            "is surface-eligible and requires a surfaceOp marker",
        ],
    );
    // 5 个表面类型都这样
    for (name, data) in [
        ("system/message", system_data(0, 0, "s1", "sys")),
        (
            "developer/message",
            developer_data(0, 0, "d1", json!([]), None),
        ),
        ("user/message", user_data("u1", "hi")),
        ("assistant/message", assistant_data(0, 1, "a1", "ok")),
        ("tool/result", tool_result_data("t1", "c1", false, "ok")),
    ] {
        let value = envelope(name, 0, data);
        let err = reject(&value, 0);
        expect_error(
            &err,
            ErrorCode::SurfaceMetadata,
            &[
                &format!("event \"{name}\""),
                "seq 0",
                "requires a surfaceOp marker",
            ],
        );
    }

    // 非表面类型带 surfaceOp → surface_metadata
    let mut log_only_with_op = envelope("turn/start", 0, json!({ "turn": 0 }));
    log_only_with_op["surfaceOp"] = json!("append");
    let err = reject(&log_only_with_op, 0);
    expect_error(
        &err,
        ErrorCode::SurfaceMetadata,
        &[
            "event \"turn/start\"",
            "seq 0",
            "is not surface-eligible and cannot carry surfaceOp",
        ],
    );

    // 非表面类型带 sourceEventSeqs → surface_metadata
    let mut log_only_with_sources = envelope("turn/start", 1, json!({ "turn": 0 }));
    log_only_with_sources["sourceEventSeqs"] = json!([0]);
    let err = reject(&log_only_with_sources, 1);
    expect_error(
        &err,
        ErrorCode::SurfaceMetadata,
        &[
            "event \"turn/start\"",
            "seq 1",
            "is not surface-eligible and cannot carry sourceEventSeqs",
        ],
    );

    // surfaceOp 形状不对：未知字符串 / 缺 endSeq / 多一个键 / op 不是 replace / 负数
    for (seq, bad_op) in [
        (0usize, json!("weird")),
        (0usize, json!({ "op": "replace", "startSeq": 0 })),
        (
            1usize,
            json!({ "op": "replace", "startSeq": 0, "endSeq": 0, "extra": 1 }),
        ),
        (0usize, json!({ "op": "append" })),
        (
            0usize,
            json!({ "op": "replace", "startSeq": -1, "endSeq": 0 }),
        ),
    ] {
        let mut value = user_event(seq as u64, "u1", "hi");
        value["surfaceOp"] = bad_op;
        let err = reject(&value, seq);
        expect_error(
            &err,
            ErrorCode::SurfaceMetadata,
            &[
                "event \"user/message\"",
                &format!("seq {seq}"),
                "carries an invalid surfaceOp",
            ],
        );
    }

    // replace 的 startSeq / endSeq 必须 < 本事件 seq
    let mut value = user_event(1, "u1", "hi");
    value["surfaceOp"] = json!({ "op": "replace", "startSeq": 1, "endSeq": 0 });
    let err = reject(&value, 1);
    expect_error(
        &err,
        ErrorCode::SurfaceMetadata,
        &[
            "event \"user/message\"",
            "seq 1",
            "surface replace startSeq 1 / endSeq 0 must reference earlier events",
        ],
    );

    // sourceEventSeqs 形状：不是数组 / 空数组 / 非整数 / 重复 / 不更早
    let mut not_array = append_event("user/message", 1, user_data("u1", "hi"));
    not_array["sourceEventSeqs"] = json!("0");
    expect_error(
        &reject(&not_array, 1),
        ErrorCode::SurfaceMetadata,
        &[
            "event \"user/message\"",
            "seq 1",
            "sourceEventSeqs must be an array",
        ],
    );
    let empty = append_event_with_sources("user/message", 1, user_data("u1", "hi"), &[]);
    expect_error(
        &reject(&empty, 1),
        ErrorCode::SurfaceMetadata,
        &[
            "event \"user/message\"",
            "seq 1",
            "sourceEventSeqs must not be empty",
        ],
    );
    let mut non_integer = append_event("user/message", 1, user_data("u1", "hi"));
    non_integer["sourceEventSeqs"] = json!([0.5]);
    expect_error(
        &reject(&non_integer, 1),
        ErrorCode::SurfaceMetadata,
        &[
            "event \"user/message\"",
            "seq 1",
            "sourceEventSeqs must densely contain non-negative safe integers",
        ],
    );
    let duplicate = append_event_with_sources("user/message", 2, user_data("u1", "hi"), &[0, 0]);
    expect_error(
        &reject(&duplicate, 2),
        ErrorCode::SurfaceMetadata,
        &[
            "event \"user/message\"",
            "seq 2",
            "sourceEventSeqs must not contain duplicates (repeated 0)",
        ],
    );
    let not_earlier = append_event_with_sources("user/message", 2, user_data("u1", "hi"), &[2]);
    expect_error(
        &reject(&not_earlier, 2),
        ErrorCode::SurfaceMetadata,
        &[
            "event \"user/message\"",
            "seq 2",
            "sourceEventSeqs must reference earlier events: 2 >= current seq 2",
        ],
    );

    // assistant/message 禁止 sourceEventSeqs
    let assistant_with_sources = append_event_with_sources(
        "assistant/message",
        1,
        assistant_data(0, 1, "a1", "ok"),
        &[0],
    );
    expect_error(
        &reject(&assistant_with_sources, 1),
        ErrorCode::SurfaceMetadata,
        &[
            "event \"assistant/message\"",
            "seq 1",
            "embeds its source stream and cannot carry sourceEventSeqs",
        ],
    );

    // 正例：append + 源引用 → surface 元数据解析正确
    let valid = append_event_with_sources("user/message", 1, user_data("u1", "hi"), &[0]);
    let event = parse(&valid, 1);
    let surface = event.surface.as_ref().expect("surface metadata");
    assert_eq!(surface.op, SurfaceOp::Append);
    assert_eq!(surface.source_event_seqs, vec![SessionSeq::new(0)]);
    assert_eq!(event.to_json(), valid);

    // 正例：replace 的形状解析正确
    let valid = replace_event("user/message", 2, user_data("u1", "hi"), 0, 1, &[0, 1]);
    let event = parse(&valid, 2);
    assert_eq!(
        event.surface.as_ref().map(|meta| meta.op),
        Some(SurfaceOp::Replace {
            start: SessionSeq::new(0),
            end: SessionSeq::new(1)
        })
    );
    assert_eq!(event.to_json(), valid);

    // 非表面类型（已知非核心 / retired）不带表面元数据 → 放行
    let plain = envelope("todo/write", 0, json!({ "items": [] }));
    assert!(parse(&plain, 0).surface.is_none());
}

/// AC4（表面元数据规则）：§6.7 `session.surface_metadata` 的每条负例断言
/// 「错误码 + 消息片段 + 事件类型与 seq」。
#[test]
fn p1_01_ac4_surface_metadata_rules() {
    // 表面类型缺 surfaceOp（system/message at seq 5）
    let value = envelope("system/message", 5, system_data(0, 0, "s1", "sys"));
    expect_error(
        &reject(&value, 5),
        ErrorCode::SurfaceMetadata,
        &[
            "event \"system/message\"",
            "seq 5",
            "requires a surfaceOp marker",
        ],
    );

    // 非表面类型带 surfaceOp（step/end at seq 3）
    let mut value = envelope("step/end", 3, json!({ "turn": 0, "step": 0 }));
    value["surfaceOp"] = json!("append");
    expect_error(
        &reject(&value, 3),
        ErrorCode::SurfaceMetadata,
        &["event \"step/end\"", "seq 3", "cannot carry surfaceOp"],
    );

    // 非表面类型带 sourceEventSeqs（tool/call at seq 4）
    let mut value = envelope(
        "tool/call",
        4,
        json!({ "turn": 0, "step": 0, "callId": "c1", "name": "t", "arguments": "{}" }),
    );
    value["sourceEventSeqs"] = json!([1]);
    expect_error(
        &reject(&value, 4),
        ErrorCode::SurfaceMetadata,
        &[
            "event \"tool/call\"",
            "seq 4",
            "cannot carry sourceEventSeqs",
        ],
    );

    // surfaceOp 形状不对（developer/message at seq 2）
    let mut value = append_event(
        "developer/message",
        2,
        developer_data(0, 0, "d1", json!([]), None),
    );
    value["surfaceOp"] = json!({ "op": "replace" });
    expect_error(
        &reject(&value, 2),
        ErrorCode::SurfaceMetadata,
        &[
            "event \"developer/message\"",
            "seq 2",
            "carries an invalid surfaceOp",
        ],
    );

    // replace 两端必须比本事件更早（assistant/message at seq 1）
    let mut value = append_event("assistant/message", 1, assistant_data(0, 1, "a1", "ok"));
    value["surfaceOp"] = json!({ "op": "replace", "startSeq": 0, "endSeq": 1 });
    value["sourceEventSeqs"] = json!([0]);
    expect_error(
        &reject(&value, 1),
        ErrorCode::SurfaceMetadata,
        &[
            "event \"assistant/message\"",
            "seq 1",
            "must reference earlier events",
        ],
    );

    // sourceEventSeqs 重复（tool/result at seq 3）
    let duplicate = append_event_with_sources(
        "tool/result",
        3,
        tool_result_data("t1", "c1", false, "ok"),
        &[1, 1],
    );
    expect_error(
        &reject(&duplicate, 3),
        ErrorCode::SurfaceMetadata,
        &[
            "event \"tool/result\"",
            "seq 3",
            "must not contain duplicates",
        ],
    );

    // sourceEventSeqs 空（user/message at seq 0）
    let empty = append_event_with_sources("user/message", 0, user_data("u1", "hi"), &[]);
    expect_error(
        &reject(&empty, 0),
        ErrorCode::SurfaceMetadata,
        &["event \"user/message\"", "seq 0", "must not be empty"],
    );

    // 正例：合法表面元数据放行（append + 合法源引用）
    let valid = append_event_with_sources("user/message", 1, user_data("u1", "hi"), &[0]);
    assert!(parse(&valid, 1).surface.is_some());
}
