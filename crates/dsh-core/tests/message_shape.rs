//! P101-B6 与 AC4（消息形状规则）：消息必须有 id、role 与事件类型相符、`source` 合法、`content` 是数组、
//! `toolCallId` 与 `source.callId` 一致（§6.7 `session.message_shape`）。

mod support;

use dsh_core::error::ErrorCode;
use serde_json::json;
use support::*;

/// P101-B6：消息形状规则（TS `assertMessageEventShape`）。
#[test]
fn p101_b6_message_shape_rules() {
    // 缺 id / id 为空
    let mut missing_id = user_data("u1", "hi");
    missing_id.as_object_mut().unwrap().remove("id");
    let err = reject(&append_event("user/message", 0, missing_id), 0);
    expect_error(
        &err,
        ErrorCode::MessageShape,
        &[
            "event \"user/message\"",
            "seq 0",
            "lacks an identified message",
            "message id missing",
        ],
    );
    let err = reject(&append_event("user/message", 0, user_data("", "hi")), 0);
    expect_error(
        &err,
        ErrorCode::MessageShape,
        &[
            "event \"user/message\"",
            "seq 0",
            "lacks an identified message",
            "message id is empty",
        ],
    );

    // 缺 message 对象（system/message 只有 turn/step）
    let err = reject(
        &append_event("system/message", 2, json!({ "turn": 0, "step": 0 })),
        2,
    );
    expect_error(
        &err,
        ErrorCode::MessageShape,
        &[
            "event \"system/message\"",
            "seq 2",
            "lacks an identified message",
            "missing message object",
        ],
    );

    // role 与事件类型不符
    let mut wrong_role = system_data(0, 0, "s1", "sys");
    wrong_role["message"]["role"] = json!("user");
    let err = reject(&append_event("system/message", 1, wrong_role), 1);
    expect_error(
        &err,
        ErrorCode::MessageShape,
        &[
            "event \"system/message\"",
            "seq 1",
            "message must have role \"system\" (got \"user\")",
        ],
    );
    let mut tool_wrong_role = tool_result_data("t1", "c1", false, "ok");
    tool_wrong_role["message"]["role"] = json!("assistant");
    let err = reject(&append_event("tool/result", 0, tool_wrong_role), 0);
    expect_error(
        &err,
        ErrorCode::MessageShape,
        &[
            "event \"tool/result\"",
            "seq 0",
            "message must have role \"tool\"",
        ],
    );

    // source 不合法：不是对象 / kind 空 / kind 缺失
    let mut bad_source = user_data("u1", "hi");
    bad_source["source"] = json!("user");
    expect_error(
        &reject(&append_event("user/message", 0, bad_source), 0),
        ErrorCode::MessageShape,
        &[
            "event \"user/message\"",
            "seq 0",
            "message has invalid source",
        ],
    );
    let mut empty_kind = user_data("u1", "hi");
    empty_kind["source"] = json!({ "kind": "" });
    expect_error(
        &reject(&append_event("user/message", 0, empty_kind), 0),
        ErrorCode::MessageShape,
        &[
            "event \"user/message\"",
            "seq 0",
            "source.kind must be a non-empty string",
            "\"\"",
        ],
    );
    let mut missing_kind = user_data("u1", "hi");
    missing_kind["source"] = json!({});
    expect_error(
        &reject(&append_event("user/message", 0, missing_kind), 0),
        ErrorCode::MessageShape,
        &[
            "event \"user/message\"",
            "seq 0",
            "source.kind must be a non-empty string",
        ],
    );

    // content 不是数组
    let mut bad_content = user_data("u1", "hi");
    bad_content["content"] = json!({ "text": "hi" });
    expect_error(
        &reject(&append_event("user/message", 0, bad_content), 0),
        ErrorCode::MessageShape,
        &[
            "event \"user/message\"",
            "seq 0",
            "message has invalid content (content must be an array",
        ],
    );

    // system 消息：source.kind 必须是 system-prompt
    let mut bad_system_source = system_data(0, 0, "s1", "sys");
    bad_system_source["message"]["source"] = json!({ "kind": "user" });
    expect_error(
        &reject(&append_event("system/message", 0, bad_system_source), 0),
        ErrorCode::MessageShape,
        &[
            "event \"system/message\"",
            "seq 0",
            "message must have system-prompt source (got source.kind \"user\")",
        ],
    );

    // system 的 sections 归属：不是数组 / active 缺 contentIndex / 重名 / content 非纯 text
    let mut bad_sections = system_data(0, 0, "s1", "sys");
    bad_sections["message"]["source"]["sections"] = json!({ "name": "core" });
    expect_error(
        &reject(&append_event("system/message", 0, bad_sections), 0),
        ErrorCode::MessageShape,
        &[
            "event \"system/message\"",
            "seq 0",
            "has invalid system section attribution (sections must be an array)",
        ],
    );
    let mut active_without_index = system_data(0, 0, "s1", "sys");
    active_without_index["message"]["source"]["sections"] =
        json!([{ "name": "core", "state": "active", "order": 0 }]);
    expect_error(
        &reject(&append_event("system/message", 0, active_without_index), 0),
        ErrorCode::MessageShape,
        &[
            "event \"system/message\"",
            "seq 0",
            "has invalid system section attribution (active section \"core\" requires contentIndex)",
        ],
    );
    let mut duplicate_sections = system_data(0, 0, "s1", "sys");
    duplicate_sections["message"]["source"]["sections"] = json!([
        { "name": "core", "state": "active", "order": 0, "contentIndex": 0 },
        { "name": "core", "state": "retired" }
    ]);
    expect_error(
        &reject(&append_event("system/message", 0, duplicate_sections), 0),
        ErrorCode::MessageShape,
        &[
            "event \"system/message\"",
            "seq 0",
            "has invalid system section attribution (duplicate section name \"core\")",
        ],
    );
    let mut non_text_content = system_data(0, 0, "s1", "sys");
    non_text_content["message"]["content"] = json!([{ "type": "reasoning", "text": "x" }]);
    non_text_content["message"]["source"]["sections"] =
        json!([{ "name": "core", "state": "active", "order": 0, "contentIndex": 0 }]);
    expect_error(
        &reject(&append_event("system/message", 0, non_text_content), 0),
        ErrorCode::MessageShape,
        &[
            "event \"system/message\"",
            "seq 0",
            "has invalid system section attribution (section attribution requires text-only content blocks)",
        ],
    );

    // assistant 消息：source 必须是 model + provider + model
    let mut bad_model_source = assistant_data(0, 1, "a1", "ok");
    bad_model_source["message"]["source"] = json!({ "kind": "model", "provider": "p" });
    expect_error(
        &reject(&append_event("assistant/message", 0, bad_model_source), 0),
        ErrorCode::MessageShape,
        &[
            "event \"assistant/message\"",
            "seq 0",
            "message must have model source (kind \"model\" + provider + model",
        ],
    );
    let mut wrong_kind = assistant_data(0, 1, "a1", "ok");
    wrong_kind["message"]["source"] = json!({ "kind": "user" });
    expect_error(
        &reject(&append_event("assistant/message", 0, wrong_kind), 0),
        ErrorCode::MessageShape,
        &[
            "event \"assistant/message\"",
            "seq 0",
            "message must have model source",
        ],
    );

    // tool/result：source 必须是 tool + callId，且 toolCallId 与 source.callId 一致
    let mut missing_call_id = tool_result_data("t1", "c1", false, "ok");
    missing_call_id["message"]["source"] = json!({ "kind": "tool" });
    expect_error(
        &reject(&append_event("tool/result", 0, missing_call_id), 0),
        ErrorCode::MessageShape,
        &[
            "event \"tool/result\"",
            "seq 0",
            "message must have tool source (kind \"tool\" + callId",
        ],
    );
    let mut mismatched = tool_result_data("t1", "c1", false, "ok");
    mismatched["message"]["toolCallId"] = json!("c2");
    expect_error(
        &reject(&append_event("tool/result", 0, mismatched), 0),
        ErrorCode::MessageShape,
        &[
            "event \"tool/result\"",
            "seq 0",
            "message has mismatched tool call ids (toolCallId \"c2\", source.callId \"c1\")",
        ],
    );
    let mut missing_tool_call_id = tool_result_data("t1", "c1", false, "ok");
    missing_tool_call_id["message"]
        .as_object_mut()
        .unwrap()
        .remove("toolCallId");
    expect_error(
        &reject(&append_event("tool/result", 0, missing_tool_call_id), 0),
        ErrorCode::MessageShape,
        &[
            "event \"tool/result\"",
            "seq 0",
            "message has mismatched tool call ids",
        ],
    );
}

/// AC4（消息形状规则）：§6.7 `session.message_shape` 的每条负例断言
/// 「错误码 + 消息片段 + 事件类型与 seq」。
#[test]
fn p1_01_ac4_message_shape_rules() {
    // 缺 id（user/message at seq 4）
    let mut data = user_data("u1", "hi");
    data.as_object_mut().unwrap().remove("id");
    expect_error(
        &reject(&append_event("user/message", 4, data), 4),
        ErrorCode::MessageShape,
        &[
            "event \"user/message\"",
            "seq 4",
            "lacks an identified message",
        ],
    );

    // role 不符（developer/message 不行——developer 配对规则先咬；用 system/message at seq 3）
    let mut data = system_data(0, 0, "s1", "sys");
    data["message"]["role"] = json!("assistant");
    expect_error(
        &reject(&append_event("system/message", 3, data), 3),
        ErrorCode::MessageShape,
        &[
            "event \"system/message\"",
            "seq 3",
            "message must have role \"system\"",
        ],
    );

    // source 不合法（assistant/message at seq 2）
    let mut data = assistant_data(0, 1, "a1", "ok");
    data["message"]["source"] = json!({ "kind": "model", "provider": "p", "model": "" });
    expect_error(
        &reject(&append_event("assistant/message", 2, data), 2),
        ErrorCode::MessageShape,
        &[
            "event \"assistant/message\"",
            "seq 2",
            "message must have model source",
        ],
    );

    // content 不是数组（user/message at seq 1）
    let mut data = user_data("u1", "hi");
    data["content"] = json!("hi");
    expect_error(
        &reject(&append_event("user/message", 1, data), 1),
        ErrorCode::MessageShape,
        &[
            "event \"user/message\"",
            "seq 1",
            "message has invalid content",
        ],
    );

    // toolCallId 不匹配（tool/result at seq 5）
    let mut data = tool_result_data("t1", "c1", false, "ok");
    data["message"]["toolCallId"] = json!("other-call");
    expect_error(
        &reject(&append_event("tool/result", 5, data), 5),
        ErrorCode::MessageShape,
        &[
            "event \"tool/result\"",
            "seq 5",
            "message has mismatched tool call ids",
            "toolCallId \"other-call\"",
            "source.callId \"c1\"",
        ],
    );

    // 正例：合法消息放行（含 developer 的来源 kind 只要求非空字符串）
    let valid = append_event("user/message", 0, user_data("u1", "hi"));
    assert!(parse(&valid, 0).is_surface_type());
    let mut injected = user_data("u2", "injected context");
    injected["source"] = json!({ "kind": "file-change-notice", "paths": ["a.rs"] });
    assert!(parse(&append_event("user/message", 0, injected), 0).is_surface_type());
}
