//! P101-B8 与 AC4（request/header 形状）：不许带 `system`、不许空 `tools` / 空 `adapterDefaults`、
//! `startsSeries` 只能是 true、`reason` 四值之一、`config` 必须有非空 provider / model（§6.7
//! `session.request_header`）。

mod support;

use dsh_core::error::ErrorCode;
use serde_json::{json, Value};
use support::*;

fn header_event(data: Value) -> Value {
    envelope("request/header", 0, data)
}

/// P101-B8：`request/header` 的非规范字段。
#[test]
fn p101_b8_request_header_shape() {
    // 不许出现 header.system
    let mut data = request_header_data("p", "m");
    data["header"]["system"] = json!("legacy prompt");
    let err = reject(&header_event(data), 0);
    expect_error(
        &err,
        ErrorCode::RequestHeader,
        &[
            "event \"request/header\"",
            "seq 0",
            "must omit header.system; use system/message",
            "got header.system \"legacy prompt\"",
        ],
    );

    // tools 不许是空数组
    let mut data = request_header_data("p", "m");
    data["header"]["tools"] = json!([]);
    let err = reject(&header_event(data), 0);
    expect_error(
        &err,
        ErrorCode::RequestHeader,
        &[
            "event \"request/header\"",
            "seq 0",
            "must omit empty tools (got tools [])",
        ],
    );

    // adapterDefaults 不许是空对象
    let mut data = request_header_data("p", "m");
    data["header"]["adapterDefaults"] = json!({});
    let err = reject(&header_event(data), 0);
    expect_error(
        &err,
        ErrorCode::RequestHeader,
        &[
            "event \"request/header\"",
            "seq 0",
            "must omit empty adapterDefaults (got {})",
        ],
    );

    // adapterDefaults 只允许 reasoningEffort / maxTokens 两个键且值为 true
    let mut data = request_header_data("p", "m");
    data["header"]["adapterDefaults"] = json!({ "temperature": true });
    expect_error(
        &reject(&header_event(data), 0),
        ErrorCode::RequestHeader,
        &[
            "event \"request/header\"",
            "seq 0",
            "has invalid adapterDefaults (entry \"temperature\": true)",
        ],
    );
    let mut data = request_header_data("p", "m");
    data["header"]["adapterDefaults"] = json!({ "reasoningEffort": false });
    expect_error(
        &reject(&header_event(data), 0),
        ErrorCode::RequestHeader,
        &["has invalid adapterDefaults (entry \"reasoningEffort\": false)"],
    );
    // 标记为 true 但 config 里没有对应字段
    let mut data = request_header_data("p", "m");
    data["header"]["adapterDefaults"] = json!({ "reasoningEffort": true });
    expect_error(
        &reject(&header_event(data), 0),
        ErrorCode::RequestHeader,
        &[
            "event \"request/header\"",
            "seq 0",
            "has invalid adapterDefaults (\"reasoningEffort\" is true but config has no \"reasoningEffort\")",
        ],
    );
    // adapterDefaults 不是对象
    let mut data = request_header_data("p", "m");
    data["header"]["adapterDefaults"] = json!("nope");
    expect_error(
        &reject(&header_event(data), 0),
        ErrorCode::RequestHeader,
        &[
            "event \"request/header\"",
            "seq 0",
            "has invalid adapterDefaults (got \"nope\")",
        ],
    );

    // startsSeries 只能是 true
    let mut data = request_header_data("p", "m");
    data["startsSeries"] = json!(false);
    expect_error(
        &reject(&header_event(data), 0),
        ErrorCode::RequestHeader,
        &[
            "event \"request/header\"",
            "seq 0",
            "has an invalid startsSeries marker (only true is allowed, got false)",
        ],
    );

    // reason 必须是四值之一
    for bad in [json!("bogus"), json!(42), Value::Null] {
        let mut data = request_header_data("p", "m");
        data["reason"] = bad;
        let err = reject(&header_event(data), 0);
        expect_error(
            &err,
            ErrorCode::RequestHeader,
            &[
                "event \"request/header\"",
                "seq 0",
                "has an invalid reason (expected one of \"initial\" / \"resume\" / \"change\" / \"series\"",
            ],
        );
    }
    let mut data = request_header_data("p", "m");
    data.as_object_mut().unwrap().remove("reason");
    expect_error(
        &reject(&header_event(data), 0),
        ErrorCode::RequestHeader,
        &[
            "event \"request/header\"",
            "seq 0",
            "has an invalid reason",
            "got missing",
        ],
    );

    // config 必须有非空 provider / model
    for (provider, model) in [("", "m"), ("p", ""), ("p", ""), ("p", " ")] {
        let mut data = request_header_data(provider, model);
        if provider == " " || model == " " {
            // 空白字符串在 TS 里也算非空（只判 length > 0）；这里只验证空串被拒，空白放行。
            continue;
        }
        let err = reject(&header_event(data.clone()), 0);
        expect_error(
            &err,
            ErrorCode::RequestHeader,
            &["event \"request/header\"", "seq 0", "lacks provider/model"],
        );
        let _ = &mut data;
    }
    let mut data = request_header_data("p", "m");
    data["header"]["config"] = json!({ "provider": "p" });
    expect_error(
        &reject(&header_event(data), 0),
        ErrorCode::RequestHeader,
        &[
            "event \"request/header\"",
            "seq 0",
            "lacks provider/model (provider \"p\", model missing)",
        ],
    );

    // reasoningEffort 必须是非空字符串
    let mut data = request_header_data("p", "m");
    data["header"]["config"]["reasoningEffort"] = json!("");
    expect_error(
        &reject(&header_event(data), 0),
        ErrorCode::RequestHeader,
        &[
            "event \"request/header\"",
            "seq 0",
            "has an invalid reasoningEffort (got \"\")",
        ],
    );

    // data / header 不是对象
    let err = reject(&header_event(json!("not an object")), 0);
    expect_error(
        &err,
        ErrorCode::RequestHeader,
        &[
            "event \"request/header\"",
            "seq 0",
            "data must be an object, got \"not an object\"",
        ],
    );
    let err = reject(
        &header_event(json!({ "header": "nope", "reason": "initial" })),
        0,
    );
    expect_error(
        &err,
        ErrorCode::RequestHeader,
        &[
            "event \"request/header\"",
            "seq 0",
            "header must be an object, got \"nope\"",
        ],
    );

    // 正例：带 tools / adapterDefaults / startsSeries / reason = series 全部放行
    let mut data = request_header_data("p", "m");
    data["reason"] = json!("series");
    data["startsSeries"] = json!(true);
    data["header"]["config"]["reasoningEffort"] = json!("high");
    data["header"]["config"]["maxTokens"] = json!(1024);
    data["header"]["adapterDefaults"] = json!({ "reasoningEffort": true, "maxTokens": true });
    data["header"]["tools"] = json!([
        { "name": "t1", "description": "d", "parameters": { "type": "object" } }
    ]);
    let event = parse(&header_event(data.clone()), 0);
    assert_eq!(event.type_name(), "request/header");
    assert!(event.surface.is_none(), "request/header 是仅日志事件");
    assert_eq!(event.to_json(), header_event(data));
}

/// AC4（request/header 规则）：§6.7 `session.request_header` 的每条负例断言
/// 「错误码 + 消息片段 + 事件类型与 seq」。
#[test]
fn p1_01_ac4_request_header_rules() {
    // system 字段（seq 2）
    let mut data = request_header_data("p", "m");
    data["header"]["system"] = json!("old");
    expect_error(
        &reject(&envelope("request/header", 2, data), 2),
        ErrorCode::RequestHeader,
        &[
            "event \"request/header\"",
            "seq 2",
            "must omit header.system",
        ],
    );
    // 空 tools（seq 1）
    let mut data = request_header_data("p", "m");
    data["header"]["tools"] = json!([]);
    expect_error(
        &reject(&envelope("request/header", 1, data), 1),
        ErrorCode::RequestHeader,
        &["event \"request/header\"", "seq 1", "must omit empty tools"],
    );
    // 空 adapterDefaults（seq 3）
    let mut data = request_header_data("p", "m");
    data["header"]["adapterDefaults"] = json!({});
    expect_error(
        &reject(&envelope("request/header", 3, data), 3),
        ErrorCode::RequestHeader,
        &[
            "event \"request/header\"",
            "seq 3",
            "must omit empty adapterDefaults",
        ],
    );
    // startsSeries 不是 true（seq 4）
    let mut data = request_header_data("p", "m");
    data["startsSeries"] = json!(1);
    expect_error(
        &reject(&envelope("request/header", 4, data), 4),
        ErrorCode::RequestHeader,
        &[
            "event \"request/header\"",
            "seq 4",
            "has an invalid startsSeries marker",
        ],
    );
    // reason 不在四值内（seq 5）
    let mut data = request_header_data("p", "m");
    data["reason"] = json!("reset");
    expect_error(
        &reject(&envelope("request/header", 5, data), 5),
        ErrorCode::RequestHeader,
        &[
            "event \"request/header\"",
            "seq 5",
            "has an invalid reason",
            "got \"reset\"",
        ],
    );
    // 缺 provider / model（seq 6）
    let mut data = request_header_data("p", "m");
    data["header"]["config"] = json!({ "model": "m" });
    expect_error(
        &reject(&envelope("request/header", 6, data), 6),
        ErrorCode::RequestHeader,
        &[
            "event \"request/header\"",
            "seq 6",
            "lacks provider/model (provider missing, model \"m\")",
        ],
    );
    // 正例：合法 request/header 放行
    let data = request_header_data("p", "m");
    assert!(parse(&envelope("request/header", 0, data), 0)
        .surface
        .is_none());
}
