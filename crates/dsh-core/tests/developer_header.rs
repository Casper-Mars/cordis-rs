//! P101-B7 与 AC4（developer 的 headerSeq 规则）：`developer/message` 与 developer role 同进同出、
//! `headerSeq` 与工具新增互为充要、`toolName` 非空、无内联定义、`headerSeq` 指向更早的
//! `request/header` 且每个 `tool-addition` 恰好命中一个完整定义、`deferLoading` 必须为 true。

mod support;

use dsh_core::error::ErrorCode;
use dsh_core::session::{assert_developer_header, fold_surface};
use serde_json::{json, Value};
use support::*;

/// 一个带 `tools` 的 `request/header` 载荷。
fn header_with_tools(tools: Value) -> Value {
    let mut data = request_header_data("p", "m");
    data["header"]["tools"] = tools;
    data
}

/// 完整定义的工具。
fn complete_tool(name: &str) -> Value {
    json!({ "name": name, "description": "d", "parameters": { "type": "object" } })
}

/// P101-B7：developer/message 与 developer role 同进同出；headerSeq 与工具新增互为充要；
/// toolName 非空；无内联定义；headerSeq 指向更早的 request/header 且恰好命中一个完整定义；deferLoading 必须 true。
#[test]
fn p101_b7_developer_header_seq() {
    // ① 同进同出：developer/message 但 role 不是 developer
    let mut data = developer_data(0, 0, "d1", json!([]), None);
    data["message"]["role"] = json!("user");
    let err = reject(&append_event("developer/message", 0, data), 0);
    expect_error(
        &err,
        ErrorCode::DeveloperHeader,
        &[
            "event \"developer/message\"",
            "seq 0",
            "developer/message and developer role must occur together",
            "message.role \"user\"",
        ],
    );
    // ① 反向：system/message 但 role 是 developer
    let mut data = system_data(0, 0, "s1", "sys");
    data["message"]["role"] = json!("developer");
    let err = reject(&append_event("system/message", 0, data), 0);
    expect_error(
        &err,
        ErrorCode::DeveloperHeader,
        &[
            "event \"system/message\"",
            "seq 0",
            "developer/message and developer role must occur together",
            "message.role \"developer\"",
        ],
    );
    // ② 非 developer role 带 tool 变更块 → 拒
    let mut data = user_data("u1", "hi");
    data["content"] = json!([{ "type": "tool-addition", "toolName": "t1" }]);
    let err = reject(&append_event("user/message", 0, data), 0);
    expect_error(
        &err,
        ErrorCode::DeveloperHeader,
        &[
            "event \"user/message\"",
            "seq 0",
            "tool-change blocks require developer role",
        ],
    );
    // ③ toolName 必须非空
    let data = developer_data(0, 0, "d1", json!([{ "type": "tool-addition" }]), Some(0));
    let err = reject(&append_event("developer/message", 1, data), 1);
    expect_error(
        &err,
        ErrorCode::DeveloperHeader,
        &[
            "event \"developer/message\"",
            "seq 1",
            "tool-addition requires a nonempty toolName (got missing)",
        ],
    );
    let data = developer_data(
        0,
        0,
        "d1",
        json!([{ "type": "tool-removal", "toolName": "" }]),
        None,
    );
    let err = reject(&append_event("developer/message", 0, data), 0);
    expect_error(
        &err,
        ErrorCode::DeveloperHeader,
        &[
            "event \"developer/message\"",
            "seq 0",
            "tool-removal requires a nonempty toolName (got \"\")",
        ],
    );
    // ④ tool-addition 不得带内联 tool 定义
    let data = developer_data(
        0,
        0,
        "d1",
        json!([{ "type": "tool-addition", "toolName": "t1", "tool": { "name": "t1" } }]),
        Some(0),
    );
    let err = reject(&append_event("developer/message", 1, data), 1);
    expect_error(
        &err,
        ErrorCode::DeveloperHeader,
        &[
            "event \"developer/message\"",
            "seq 1",
            "tool-addition must omit inline tool definitions (toolName \"t1\"",
        ],
    );
    // ⑤ headerSeq 与工具新增互为充要：有新增却没带 → 拒
    let data = developer_data(
        0,
        0,
        "d1",
        json!([{ "type": "tool-addition", "toolName": "t1" }]),
        None,
    );
    let err = reject(&append_event("developer/message", 1, data), 1);
    expect_error(
        &err,
        ErrorCode::DeveloperHeader,
        &[
            "event \"developer/message\"",
            "seq 1",
            "requires headerSeq exactly when tool additions are present (tool additions present, headerSeq missing)",
        ],
    );
    // 没有新增却带了 headerSeq → 拒
    let data = developer_data(0, 0, "d1", json!([]), Some(0));
    let err = reject(&append_event("developer/message", 1, data), 1);
    expect_error(
        &err,
        ErrorCode::DeveloperHeader,
        &[
            "event \"developer/message\"",
            "seq 1",
            "requires headerSeq exactly when tool additions are present (no tool additions, headerSeq 0)",
        ],
    );
    // 只有 tool-removal 不算「新增」：带 headerSeq 也拒
    let data = developer_data(
        0,
        0,
        "d1",
        json!([{ "type": "tool-removal", "toolName": "t1" }]),
        Some(0),
    );
    let err = reject(&append_event("developer/message", 1, data), 1);
    expect_error(
        &err,
        ErrorCode::DeveloperHeader,
        &[
            "event \"developer/message\"",
            "seq 1",
            "no tool additions, headerSeq 0",
        ],
    );

    // 正例：带新增 + headerSeq 的 developer/message 在本层放行（引用解析在折叠里）
    let header = parse(
        &envelope(
            "request/header",
            0,
            header_with_tools(json!([complete_tool("t1")])),
        ),
        0,
    );
    let data = developer_data(
        0,
        0,
        "d1",
        json!([{ "type": "tool-addition", "toolName": "t1" }]),
        Some(0),
    );
    let developer = parse(&append_event("developer/message", 1, data), 1);
    assert!(assert_developer_header(&developer, std::slice::from_ref(&header)).is_ok());

    // ⑥ headerSeq 必须指向更早的 request/header
    let data = developer_data(
        0,
        0,
        "d1",
        json!([{ "type": "tool-addition", "toolName": "t1" }]),
        Some(0),
    );
    let candidate = parse(&append_event("developer/message", 1, data.clone()), 1);
    // 0 号事件是 user/message 而不是 request/header
    let earlier_user = parse(&user_event(0, "u1", "hi"), 0);
    let err = assert_developer_header(&candidate, std::slice::from_ref(&earlier_user)).unwrap_err();
    expect_error(
        &err,
        ErrorCode::DeveloperHeader,
        &[
            "developer/message at seq 1",
            "headerSeq 0 must reference an earlier request/header",
            "got \"user/message\" at seq 0",
        ],
    );
    // headerSeq 等于自己的 seq（不是更早）
    let self_data = developer_data(
        0,
        0,
        "d1",
        json!([{ "type": "tool-addition", "toolName": "t1" }]),
        Some(0),
    );
    let self_candidate = parse(&append_event("developer/message", 0, self_data), 0);
    let err = assert_developer_header(&self_candidate, &[]).unwrap_err();
    expect_error(
        &err,
        ErrorCode::DeveloperHeader,
        &[
            "developer/message at seq 0",
            "headerSeq 0 must reference an earlier request/header (current seq 0)",
        ],
    );
    // headerSeq 比自己的 seq 还大
    let future_data = developer_data(
        0,
        0,
        "d1",
        json!([{ "type": "tool-addition", "toolName": "t1" }]),
        Some(5),
    );
    let future_candidate = parse(&append_event("developer/message", 1, future_data), 1);
    let err =
        assert_developer_header(&future_candidate, std::slice::from_ref(&header)).unwrap_err();
    expect_error(
        &err,
        ErrorCode::DeveloperHeader,
        &[
            "developer/message at seq 1",
            "headerSeq 5 must reference an earlier request/header (current seq 1)",
        ],
    );

    // ⑦ 每个 tool-addition 在 header 的 tools 里恰好命中一个定义：0 个 / 2 个都拒
    let other_header = parse(
        &envelope(
            "request/header",
            0,
            header_with_tools(json!([complete_tool("other")])),
        ),
        0,
    );
    let log = [other_header];
    let err = fold_surface(
        &[
            log[0].clone(),
            parse(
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
            ),
        ],
        &[],
    )
    .unwrap_err();
    expect_error(
        &err,
        ErrorCode::DeveloperHeader,
        &[
            "developer/message at seq 1",
            "tool-addition \"t1\" must name exactly one tool in headerSeq 0 (found 0)",
        ],
    );
    let duplicate_header = parse(
        &envelope(
            "request/header",
            0,
            header_with_tools(json!([complete_tool("t1"), complete_tool("t1")])),
        ),
        0,
    );
    let err = fold_surface(
        &[
            duplicate_header,
            parse(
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
            ),
        ],
        &[],
    )
    .unwrap_err();
    expect_error(
        &err,
        ErrorCode::DeveloperHeader,
        &["tool-addition \"t1\" must name exactly one tool in headerSeq 0 (found 2)"],
    );

    // ⑧ 命中到的定义缺 description / parameters → 拒
    let incomplete_header = parse(
        &envelope(
            "request/header",
            0,
            header_with_tools(json!([{ "name": "t1" }])),
        ),
        0,
    );
    let err = fold_surface(
        &[
            incomplete_header,
            parse(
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
            ),
        ],
        &[],
    )
    .unwrap_err();
    expect_error(
        &err,
        ErrorCode::DeveloperHeader,
        &[
            "developer/message at seq 1",
            "tool-addition \"t1\" requires a complete tool definition (description string + parameters object) in headerSeq 0",
        ],
    );
    let scalar_parameters = parse(
        &envelope(
            "request/header",
            0,
            header_with_tools(json!([{ "name": "t1", "description": "d", "parameters": "nope" }])),
        ),
        0,
    );
    let err = fold_surface(
        &[
            scalar_parameters,
            parse(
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
            ),
        ],
        &[],
    )
    .unwrap_err();
    expect_error(
        &err,
        ErrorCode::DeveloperHeader,
        &["requires a complete tool definition (description string + parameters object)"],
    );

    // ⑨ deferLoading 存在时必须是 true
    let deferred_header = parse(
        &envelope(
            "request/header",
            0,
            header_with_tools(json!([
                { "name": "t1", "description": "d", "parameters": {}, "deferLoading": false }
            ])),
        ),
        0,
    );
    let err = fold_surface(
        &[
            deferred_header,
            parse(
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
            ),
        ],
        &[],
    )
    .unwrap_err();
    expect_error(
        &err,
        ErrorCode::DeveloperHeader,
        &[
            "developer/message at seq 1",
            "deferLoading must be true when present (headerSeq 0, got false)",
        ],
    );

    // 正例：deferLoading = true 的定义可用，折叠成功
    let ok_header = parse(
        &envelope(
            "request/header",
            0,
            header_with_tools(json!([
                { "name": "t1", "description": "d", "parameters": { "type": "object" }, "deferLoading": true }
            ])),
        ),
        0,
    );
    let log = vec![
        ok_header,
        parse(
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
        ),
    ];
    let fold = fold_surface(&log, &[]).unwrap();
    assert_eq!(
        fold.nodes,
        vec![dsh_core::session::SessionSeq::new(1)],
        "developer/message 是表面事件，进节点表"
    );
}

/// AC4（developer 的 headerSeq 规则）：§6.7 `session.developer_header` 的每条负例断言
/// 「错误码 + 消息片段 + 事件类型与 seq」。
#[test]
fn p1_01_ac4_developer_header_rules() {
    // 同进同出（developer/message at seq 2）
    let mut data = developer_data(0, 0, "d1", json!([]), None);
    data["message"]["role"] = json!("assistant");
    expect_error(
        &reject(&append_event("developer/message", 2, data), 2),
        ErrorCode::DeveloperHeader,
        &[
            "event \"developer/message\"",
            "seq 2",
            "must occur together",
        ],
    );
    // tool 变更块要求 developer role（assistant/message at seq 3）
    let mut data = assistant_data(0, 1, "a1", "ok");
    data["message"]["content"] = json!([{ "type": "tool-removal", "toolName": "t1" }]);
    expect_error(
        &reject(&append_event("assistant/message", 3, data), 3),
        ErrorCode::DeveloperHeader,
        &[
            "event \"assistant/message\"",
            "seq 3",
            "tool-change blocks require developer role",
            "\"tool-removal\"",
        ],
    );
    // toolName 空（developer/message at seq 1）
    let data = developer_data(
        0,
        0,
        "d1",
        json!([{ "type": "tool-addition", "toolName": "" }]),
        Some(0),
    );
    expect_error(
        &reject(&append_event("developer/message", 1, data), 1),
        ErrorCode::DeveloperHeader,
        &[
            "event \"developer/message\"",
            "seq 1",
            "tool-addition requires a nonempty toolName",
        ],
    );
    // 内联 tool 定义（developer/message at seq 1）
    let data = developer_data(
        0,
        0,
        "d1",
        json!([{ "type": "tool-addition", "toolName": "t1", "tool": {} }]),
        Some(0),
    );
    expect_error(
        &reject(&append_event("developer/message", 1, data), 1),
        ErrorCode::DeveloperHeader,
        &[
            "event \"developer/message\"",
            "seq 1",
            "tool-addition must omit inline tool definitions",
        ],
    );
    // headerSeq 充要（有新增缺 headerSeq）
    let data = developer_data(
        0,
        0,
        "d1",
        json!([{ "type": "tool-addition", "toolName": "t1" }]),
        None,
    );
    expect_error(
        &reject(&append_event("developer/message", 1, data), 1),
        ErrorCode::DeveloperHeader,
        &[
            "event \"developer/message\"",
            "seq 1",
            "requires headerSeq exactly when tool additions are present",
            "headerSeq missing",
        ],
    );
    // 引用解析：headerSeq 指向非 request/header（developer/message at seq 4）
    let candidate = parse(
        &append_event(
            "developer/message",
            4,
            developer_data(
                0,
                0,
                "d1",
                json!([{ "type": "tool-addition", "toolName": "t1" }]),
                Some(2),
            ),
        ),
        4,
    );
    let earlier = [
        parse(&user_event(0, "u1", "hi"), 0),
        parse(&user_event(1, "u2", "hi"), 1),
        parse(&envelope("turn/start", 2, json!({ "turn": 0 })), 2),
        parse(
            &envelope("step/start", 3, json!({ "turn": 0, "step": 0 })),
            3,
        ),
    ];
    let err = assert_developer_header(&candidate, &earlier).unwrap_err();
    expect_error(
        &err,
        ErrorCode::DeveloperHeader,
        &[
            "developer/message at seq 4",
            "headerSeq 2 must reference an earlier request/header",
            "got \"turn/start\" at seq 2",
        ],
    );
    // 引用解析：命中 0 个定义（developer/message at seq 1）
    let header = parse(
        &envelope(
            "request/header",
            0,
            header_with_tools(json!([complete_tool("other")])),
        ),
        0,
    );
    let candidate = parse(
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
    let err = assert_developer_header(&candidate, std::slice::from_ref(&header)).unwrap_err();
    expect_error(
        &err,
        ErrorCode::DeveloperHeader,
        &[
            "developer/message at seq 1",
            "tool-addition \"t1\" must name exactly one tool in headerSeq 0 (found 0)",
        ],
    );
}
