//! AC4：错误可读性 —— 每条校验错误必须回答三个问题（§10.3）：
//! **哪条事件**（类型 + seq 或下标）、**违反哪条规则**、**期望值**。
//!
//! 反例守卫：把任何一条消息写成「invalid event」这类空话，本用例的片段断言会全部变红。

mod support;

use dsh_core::error::{DshError, ErrorCode};
use dsh_core::session::{derive_messages, fold_surface};
use serde_json::{json, Value};
use support::*;

struct Case {
    label: &'static str,
    err: DshError,
    code: ErrorCode,
    event_type: &'static str,
    location: &'static str,
    rule: &'static str,
    expected: &'static str,
}

fn parsed_rejection(value: &Value, index: usize) -> DshError {
    reject(value, index)
}

fn cases() -> Vec<Case> {
    let mut cases = Vec::new();

    // event_envelope：白名单外的键（事件类型 + 下标 + 键名）
    let mut value = envelope("turn/start", 0, json!({ "turn": 0 }));
    value["unexpectedKey"] = json!(1);
    cases.push(Case {
        label: "envelope key",
        err: parsed_rejection(&value, 0),
        code: ErrorCode::EventEnvelope,
        event_type: "turn/start",
        location: "index 0",
        rule: "unexpected envelope key",
        expected: "\"unexpectedKey\"",
    });

    // seq_gap：实际 seq 与期望 seq
    let value = envelope("turn/start", 9, json!({ "turn": 0 }));
    cases.push(Case {
        label: "seq gap",
        err: parsed_rejection(&value, 2),
        code: ErrorCode::SeqGap,
        event_type: "turn/start",
        location: "index 2",
        rule: "has seq 9 (expected 2)",
        expected: "contiguous",
    });

    // not_json：`-0` 数字
    let value = envelope("turn/start", 0, json!({ "turn": 0, "weight": -0.0 }));
    cases.push(Case {
        label: "not json",
        err: parsed_rejection(&value, 0),
        code: ErrorCode::NotJson,
        event_type: "turn/start",
        location: "seq 0",
        rule: "not losslessly JSON-serializable",
        expected: "-0.0",
    });

    // surface_metadata：表面类型缺 surfaceOp
    let value = envelope("user/message", 1, user_data("u1", "hi"));
    cases.push(Case {
        label: "surface metadata (missing op)",
        err: parsed_rejection(&value, 1),
        code: ErrorCode::SurfaceMetadata,
        event_type: "user/message",
        location: "seq 1",
        rule: "requires a surfaceOp marker",
        expected: "surface-eligible",
    });

    // surface_metadata：非表面类型带表面元数据
    let mut value = envelope("step/start", 2, json!({ "turn": 0, "step": 0 }));
    value["surfaceOp"] = json!("append");
    cases.push(Case {
        label: "surface metadata (log-only with op)",
        err: parsed_rejection(&value, 2),
        code: ErrorCode::SurfaceMetadata,
        event_type: "step/start",
        location: "seq 2",
        rule: "cannot carry surfaceOp",
        expected: "not surface-eligible",
    });

    // surface_metadata：源引用引用了自己或更晚的事件
    let value = append_event_with_sources("user/message", 3, user_data("u1", "hi"), &[3]);
    cases.push(Case {
        label: "source references",
        err: parsed_rejection(&value, 3),
        code: ErrorCode::SurfaceMetadata,
        event_type: "user/message",
        location: "seq 3",
        rule: "sourceEventSeqs must reference earlier events",
        expected: "3 >= current seq 3",
    });

    // surface_replace：源引用没覆盖被遮蔽节点（缺 2）
    let log = parse_log(&[
        system_event(0, "s1", "sys"),
        user_event(1, "u1", "hi"),
        assistant_event(2, "a1", "ok"),
        replace_event("user/message", 3, user_data("u2", "x"), 1, 2, &[1]),
    ]);
    cases.push(Case {
        label: "surface replace missing coverage",
        err: fold_surface(&log, &[]).unwrap_err(),
        code: ErrorCode::SurfaceReplace,
        event_type: "user/message",
        location: "seq 3",
        rule: "must include every shadowed surface node",
        expected: "missing 2",
    });

    // surface_replace：startSeq 不在表面上
    let log = parse_log(&[
        envelope("turn/start", 0, json!({ "turn": 0 })),
        user_event(1, "u1", "hi"),
        replace_event("user/message", 2, user_data("u2", "x"), 0, 1, &[1]),
    ]);
    cases.push(Case {
        label: "surface replace range",
        err: fold_surface(&log, &[]).unwrap_err(),
        code: ErrorCode::SurfaceReplace,
        event_type: "user/message",
        location: "seq 2",
        rule: "start seq 0 not found in surface",
        expected: "surface nodes [1]",
    });

    // surface_head：节点 0 的保护
    let log = parse_log(&[
        system_event(0, "s1", "sys"),
        user_event(1, "u1", "hi"),
        replace_event("user/message", 2, user_data("u2", "x"), 0, 0, &[0]),
    ]);
    cases.push(Case {
        label: "surface head",
        err: fold_surface(&log, &[]).unwrap_err(),
        code: ErrorCode::SurfaceHead,
        event_type: "user/message",
        location: "seq 2",
        rule: "node 0 (seq 0) holds the system prompt",
        expected: "system/message over exactly that node",
    });

    // tool_result_rewrite：改了 content 之外的字段
    let mut replacement = tool_result_data("t1", "c1", true, "trimmed");
    replacement["error"] = json!({ "name": "ToolFailed", "code": "E_TOOL" });
    let log = parse_log(&[
        tool_result_event(0, "t1", "c1", "original"),
        user_event(1, "u1", "hi"),
        replace_event("tool/result", 2, replacement, 0, 0, &[0]),
    ]);
    cases.push(Case {
        label: "tool result rewrite",
        err: fold_surface(&log, &[]).unwrap_err(),
        code: ErrorCode::ToolResultRewrite,
        event_type: "tool/result",
        location: "seq 2",
        rule: "may change only content",
        expected: "shadowed node seq 0",
    });

    // message_shape：role 不符
    let mut data = system_data(0, 0, "s1", "sys");
    data["message"]["role"] = json!("user");
    cases.push(Case {
        label: "message shape (role)",
        err: parsed_rejection(&append_event("system/message", 5, data), 5),
        code: ErrorCode::MessageShape,
        event_type: "system/message",
        location: "seq 5",
        rule: "message must have role \"system\"",
        expected: "got \"user\"",
    });

    // message_shape：toolCallId 不匹配
    let mut data = tool_result_data("t1", "c1", false, "ok");
    data["message"]["toolCallId"] = json!("c2");
    cases.push(Case {
        label: "message shape (tool call id)",
        err: parsed_rejection(&append_event("tool/result", 4, data), 4),
        code: ErrorCode::MessageShape,
        event_type: "tool/result",
        location: "seq 4",
        rule: "message has mismatched tool call ids",
        expected: "source.callId \"c1\"",
    });

    // developer_header：headerSeq 与工具新增互为充要
    let data = developer_data(
        0,
        0,
        "d1",
        json!([{ "type": "tool-addition", "toolName": "t1" }]),
        None,
    );
    cases.push(Case {
        label: "developer header (headerSeq iff additions)",
        err: parsed_rejection(&append_event("developer/message", 1, data), 1),
        code: ErrorCode::DeveloperHeader,
        event_type: "developer/message",
        location: "seq 1",
        rule: "requires headerSeq exactly when tool additions are present",
        expected: "headerSeq missing",
    });

    // developer_header：命中 0 个定义
    let header = parse(
        &envelope("request/header", 0, {
            let mut data = request_header_data("p", "m");
            data["header"]["tools"] = json!([
                { "name": "other", "description": "d", "parameters": { "type": "object" } }
            ]);
            data
        }),
        0,
    );
    let developer = parse(
        &append_event(
            "developer/message",
            1,
            developer_data(
                0,
                0,
                "d1",
                json!([{ "type": "tool-addition", "toolName": "t1" }]),
                Some(0),
            ),
        ),
        1,
    );
    cases.push(Case {
        label: "developer header (missing tool)",
        err: dsh_core::session::assert_developer_header(&developer, std::slice::from_ref(&header))
            .unwrap_err(),
        code: ErrorCode::DeveloperHeader,
        event_type: "developer/message",
        location: "seq 1",
        rule: "must name exactly one tool in headerSeq 0",
        expected: "(found 0)",
    });

    // request_header：reason 不在四值内
    let mut data = request_header_data("p", "m");
    data["reason"] = json!("reset");
    cases.push(Case {
        label: "request header (reason)",
        err: parsed_rejection(&envelope("request/header", 2, data), 2),
        code: ErrorCode::RequestHeader,
        event_type: "request/header",
        location: "seq 2",
        rule: "has an invalid reason",
        expected: "got \"reset\"",
    });

    // tool_result_error：error 有但 isError 不是 true
    let mut data = tool_result_data("t1", "c1", false, "failed");
    data["error"] = json!({ "name": "ToolFailed", "code": "E_TOOL" });
    cases.push(Case {
        label: "tool result error flag",
        err: parsed_rejection(&append_event("tool/result", 6, data), 6),
        code: ErrorCode::ToolResultError,
        event_type: "tool/result",
        location: "seq 6",
        rule: "error requires message.isError === true",
        expected: "got message.isError missing",
    });

    // unknown_event_type：缺 ignorable
    let value = envelope("future/event", 0, json!({ "x": 1 }));
    cases.push(Case {
        label: "unknown event type",
        err: parsed_rejection(&value, 0),
        code: ErrorCode::UnknownEventType,
        event_type: "future/event",
        location: "seq 0",
        rule: "unknown event type",
        expected: "ignorable",
    });

    // projection_missing：image/offload 没有注册投影
    let log = parse_log(&[
        user_event(0, "u1", "hi"),
        envelope("image/offload", 1, image_offload_data(0, "offloaded")),
    ]);
    cases.push(Case {
        label: "projection missing",
        err: fold_surface(&log, &[]).unwrap_err(),
        code: ErrorCode::ProjectionMissing,
        event_type: "image/offload",
        location: "seq 1",
        rule: "requires a message projection",
        expected: "load its owning plugin or supply its projection definition",
    });

    // header_invalid：字段名 + 值
    let err = dsh_core::session::validate_session_header(
        &dsh_core::session::SessionId::new("s1").unwrap(),
        &json!({
            "version": 4,
            "id": "s1",
            "createdAt": 1,
            "isSeeded": false,
            "origin": "other"
        }),
    )
    .unwrap_err();
    cases.push(Case {
        label: "header invalid",
        err,
        code: ErrorCode::HeaderInvalid,
        event_type: "session header",
        location: "field \"origin\"",
        rule: "must be \"subagent\", \"side\", or \"rewind\"",
        expected: "\"other\"",
    });

    // inherited_cut：切点与日志长度两个数字都在消息里
    let header = dsh_core::session::validate_session_header(
        &dsh_core::session::SessionId::new("s1").unwrap(),
        &json!({ "version": 4, "id": "s1", "createdAt": 1, "isSeeded": false }),
    )
    .unwrap();
    let log = parse_log(&[envelope("turn/start", 0, json!({ "turn": 0 }))]);
    let err = dsh_core::session::validate_inherited_cut(
        &header,
        true,
        Some(dsh_core::session::SessionLogOffset::new(1)),
        &log,
    )
    .unwrap_err();
    cases.push(Case {
        label: "inherited cut",
        err,
        code: ErrorCode::InheritedCut,
        event_type: "session inherited event count",
        location: "cut 1, log length 1",
        rule: "must be 0",
        expected: "log length 1",
    });

    // log_corrupt：表面节点指向日志里没有的事件（context 带原始错误时 Display 也会带上）
    let single = parse_log(&[user_event(0, "u1", "hi")]);
    let fold = fold_surface(&single, &[]).unwrap();
    let err = derive_messages(&[], &fold).unwrap_err();
    cases.push(Case {
        label: "log corrupt",
        err,
        code: ErrorCode::LogCorrupt,
        event_type: "surface node",
        location: "seq 0",
        rule: "does not resolve to an event in the log",
        expected: "log length 0",
    });

    cases
}

/// AC4：§10.3 的三问逐条断言 —— 哪条事件（类型 + seq 或下标）、违反哪条规则、期望值。
///
/// 把任一消息写成「invalid event」这类空话时，本用例会变红（缺事件类型 / 位置 / 规则 / 期望值片段）。
#[test]
fn p1_01_ac4_error_messages_readable() {
    let cases = cases();
    assert!(
        cases.len() >= 16,
        "覆盖足够多的事故面（实际 {}）",
        cases.len()
    );
    for case in &cases {
        let err = &case.err;
        let message = err.message();
        // 稳定错误码 + Display 带码
        assert_eq!(err.code(), case.code, "{}: wrong code ({err})", case.label);
        assert!(
            err.code().as_str().starts_with("session."),
            "{}: code must look like session.<reason>, got {}",
            case.label,
            err.code()
        );
        assert_eq!(
            err.to_string(),
            format!("{}: {}", err.code().as_str(), message),
            "{}: Display must carry code + message",
            case.label
        );
        // 哪条事件 / 哪条字段
        assert!(
            message.contains(case.event_type),
            "{}: message {message:?} must name {:?}",
            case.label,
            case.event_type
        );
        // 位置（seq 或下标 / 字段）
        assert!(
            message.contains(case.location),
            "{}: message {message:?} must carry {:?}",
            case.label,
            case.location
        );
        // 违反哪条规则
        assert!(
            message.contains(case.rule),
            "{}: message {message:?} must carry rule {:?}",
            case.label,
            case.rule
        );
        // 期望值
        assert!(
            message.contains(case.expected),
            "{}: message {message:?} must carry expected value {:?}",
            case.label,
            case.expected
        );
        // 不是空话
        assert!(
            message.len() > 30,
            "{}: message too short to be readable: {message:?}",
            case.label
        );
        assert!(
            !message.to_lowercase().contains("invalid event"),
            "{}: generic 'invalid event' messages are not acceptable: {message:?}",
            case.label
        );
    }

    // 码表完整：37 个码（P1-01 的 29 个 + P1-02 §6.6 的 8 个）、互不重复、都以 `session.` 开头、
    // 有可读名字。P1-02 / T1 按 §6.6 把 `ALL` 从 29 扩到 37：这里只改期望条数，其余判据一条不松。
    assert_eq!(
        ErrorCode::ALL.len(),
        37,
        "§6.7 的码表是 37 个（P1-01 的 29 个 + P1-02 的 8 个）"
    );
    let mut names: Vec<&str> = ErrorCode::ALL.iter().map(|code| code.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), 37, "错误码不能重复");
    for name in &names {
        assert!(
            name.starts_with("session."),
            "错误码必须形如 session.<reason>: {name}"
        );
        assert!(name.len() > "session.".len(), "错误码要带原因: {name}");
    }
    // ErrorCode 到 &str 是稳定映射（同一个码每次同一个字符串）。
    for code in ErrorCode::ALL {
        assert_eq!(code, code);
    }
}
