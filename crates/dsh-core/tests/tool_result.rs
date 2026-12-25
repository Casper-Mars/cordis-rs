//! P101-B9 与 AC4（`tool/result` 的 error 标记）：带 `error` 时 `message.isError` 必须为 true
//! （§6.7 `session.tool_result_error`）。

mod support;

use dsh_core::error::ErrorCode;
use serde_json::json;
use support::*;

/// P101-B9：`tool/result` 带 `error` 时 `message.isError` 必须为 true。
#[test]
fn p101_b9_tool_result_error_flag() {
    // error 有、isError 缺 → 拒（消息带 message.isError 与 error 值）
    let mut data = tool_result_data("t1", "c1", false, "failed");
    data["error"] = json!({ "name": "ToolFailed", "code": "E_TOOL" });
    let err = reject(&append_event("tool/result", 0, data), 0);
    expect_error(
        &err,
        ErrorCode::ToolResultError,
        &[
            "event \"tool/result\"",
            "seq 0",
            "error requires message.isError === true",
            "got message.isError missing",
        ],
    );

    // error 有、isError = false → 拒
    let mut data = tool_result_data("t1", "c1", false, "failed");
    data["message"]["isError"] = json!(false);
    data["error"] = json!({ "name": "ToolFailed", "code": "E_TOOL", "reason": "nope" });
    let err = reject(&append_event("tool/result", 0, data), 0);
    expect_error(
        &err,
        ErrorCode::ToolResultError,
        &[
            "event \"tool/result\"",
            "seq 0",
            "error requires message.isError === true",
            "got message.isError false",
        ],
    );

    // error 是 null 也算「出现」：ISError 缺 → 拒（TS 的 === undefined 判断同口径）
    let mut data = tool_result_data("t1", "c1", false, "failed");
    data["error"] = json!(null);
    expect_error(
        &reject(&append_event("tool/result", 0, data), 0),
        ErrorCode::ToolResultError,
        &[
            "event \"tool/result\"",
            "seq 0",
            "error requires message.isError === true",
        ],
    );

    // 正例：error 有、isError = true → 放行
    let mut data = tool_result_data("t1", "c1", true, "failed");
    data["error"] = json!({ "name": "ToolFailed", "code": "E_TOOL" });
    let event = parse(&append_event("tool/result", 0, data.clone()), 0);
    assert_eq!(
        event.to_json()["data"],
        append_event("tool/result", 0, data)["data"]
    );

    // 正例：没有 error、isError false / 缺 → 放行
    let no_error = tool_result_data("t1", "c1", false, "ok");
    assert!(parse(&append_event("tool/result", 0, no_error), 0).is_surface_type());
    let mut no_is_error = tool_result_data("t1", "c1", false, "ok");
    no_is_error["message"]
        .as_object_mut()
        .unwrap()
        .remove("isError");
    assert!(parse(&append_event("tool/result", 0, no_is_error), 0).is_surface_type());
}

/// AC4（`tool/result` 的 error 标记）：§6.7 `session.tool_result_error` 的负例断言
/// 「错误码 + 消息片段 + 事件类型与 seq」。
#[test]
fn p1_01_ac4_tool_result_error_rules() {
    let mut data = tool_result_data("t1", "c1", false, "failed");
    data["error"] = json!({ "name": "ToolFailed", "code": "E_TOOL" });
    expect_error(
        &reject(&append_event("tool/result", 3, data.clone()), 3),
        ErrorCode::ToolResultError,
        &[
            "event \"tool/result\"",
            "seq 3",
            "error requires message.isError === true",
            "got message.isError missing",
        ],
    );
    let mut data_false = data.clone();
    data_false["message"]["isError"] = json!(false);
    expect_error(
        &reject(&append_event("tool/result", 4, data_false), 4),
        ErrorCode::ToolResultError,
        &[
            "event \"tool/result\"",
            "seq 4",
            "error requires message.isError === true",
            "got message.isError false",
        ],
    );
    // 正例：isError = true 与 error 同时出现放行
    data["message"]["isError"] = json!(true);
    assert!(parse(&append_event("tool/result", 0, data), 0).is_surface_type());
}
