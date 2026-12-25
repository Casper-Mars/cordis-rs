//! P101-B1 与 AC4 的定义侧：信封键白名单、`seq == 下标`、`ignorable`、无损 JSON。

mod support;

use dsh_core::error::ErrorCode;
use dsh_core::session::{SessionSeq, UnixMillis};
use serde_json::{json, Value};
use support::*;

/// P101-B1：信封键白名单、`seq == 下标`、有无损 JSON 要求（TS `assertSessionEventEnvelope` /
/// `validateSeedEvent`）。
#[test]
fn p101_b1_envelope_and_seq() {
    // 合法信封放行，且 to_json 与输入逐项相等（无损往返）。
    let valid = envelope("turn/start", 0, json!({ "turn": 7 }));
    let event = parse(&valid, 0);
    assert_seq(&event, 0);
    assert_eq!(event.type_name(), "turn/start");
    assert!(event.surface.is_none());
    assert!(!event.ignorable);
    assert_eq!(event.to_json(), valid);

    // 信封键白名单：多出任何键即拒（消息带类型名 + 下标 + 哪个键）。
    let mut extra_key = envelope("turn/start", 0, json!({ "turn": 7 }));
    extra_key["plugin"] = json!(true);
    let err = reject(&extra_key, 0);
    expect_error(
        &err,
        ErrorCode::EventEnvelope,
        &[
            "event \"turn/start\"",
            "index 0",
            "unexpected envelope key \"plugin\"",
        ],
    );

    // 缺 `data` / 缺 `time` / 缺 `type` 都是事件信封不合法。
    let mut missing_data = envelope("turn/start", 0, json!({ "turn": 7 }));
    missing_data.as_object_mut().unwrap().remove("data");
    expect_error(
        &reject(&missing_data, 0),
        ErrorCode::EventEnvelope,
        &["event \"turn/start\"", "index 0", "missing \"data\""],
    );
    let mut missing_time = envelope("turn/start", 0, json!({ "turn": 7 }));
    missing_time.as_object_mut().unwrap().remove("time");
    expect_error(
        &reject(&missing_time, 0),
        ErrorCode::EventEnvelope,
        &["event \"turn/start\"", "index 0", "missing \"time\""],
    );
    let missing_type = json!({ "seq": 0, "time": TIME, "data": {} });
    expect_error(
        &reject(&missing_type, 0),
        ErrorCode::EventEnvelope,
        &["index 0", "\"type\" must be a string event name"],
    );

    // 字段类型不对：`time` 负数 / `seq` 是浮点。
    let mut bad_time = envelope("turn/start", 0, json!({ "turn": 7 }));
    bad_time["time"] = json!(-5);
    expect_error(
        &reject(&bad_time, 0),
        ErrorCode::EventEnvelope,
        &[
            "event \"turn/start\"",
            "index 0",
            "\"time\"",
            "non-negative safe integer",
        ],
    );
    let mut float_seq = envelope("turn/start", 0, json!({ "turn": 7 }));
    float_seq["seq"] = json!(1.5);
    expect_error(
        &reject(&float_seq, 0),
        ErrorCode::EventEnvelope,
        &[
            "event \"turn/start\"",
            "index 0",
            "\"seq\"",
            "non-negative safe integer",
        ],
    );

    // `ignorable` 只允许写 true；省略 = 必需事件。
    let mut ignorable_false = envelope("turn/start", 0, json!({ "turn": 7 }));
    ignorable_false["ignorable"] = json!(false);
    expect_error(
        &reject(&ignorable_false, 0),
        ErrorCode::EventEnvelope,
        &[
            "event \"turn/start\"",
            "index 0",
            "\"ignorable\"",
            "must be true",
        ],
    );
    let mut ignorable_true = envelope("turn/start", 0, json!({ "turn": 7 }));
    ignorable_true["ignorable"] = json!(true);
    let kept = parse(&ignorable_true, 0);
    assert!(kept.ignorable);
    assert_eq!(kept.to_json(), ignorable_true);

    // `seq != 日志下标` → seq_gap，消息带实际 seq 与期望 seq。
    let skipped = envelope("turn/start", 3, json!({ "turn": 3 }));
    let err = reject(&skipped, 2);
    expect_error(
        &err,
        ErrorCode::SeqGap,
        &[
            "event \"turn/start\"",
            "index 2",
            "has seq 3 (expected 2)",
            "contiguous",
        ],
    );

    // 无损 JSON：`-0` 不是无损 JSON（TS `snapshotJsonValue` 同口径）→ not_json。
    let negative_zero = envelope("turn/start", 0, json!({ "turn": 7, "weight": -0.0 }));
    let err = reject(&negative_zero, 0);
    expect_error(
        &err,
        ErrorCode::NotJson,
        &[
            "event \"turn/start\"",
            "seq 0",
            "not losslessly JSON-serializable",
        ],
    );

    // 信封不是对象（字符串 / 数组）→ event_envelope。
    let err = reject(&json!("turn/start"), 0);
    expect_error(
        &err,
        ErrorCode::EventEnvelope,
        &["index 0", "must be a JSON object"],
    );
    let err = reject(&json!([1, 2, 3]), 4);
    expect_error(
        &err,
        ErrorCode::EventEnvelope,
        &["index 4", "must be a JSON object"],
    );
}

/// AC4 定义侧（信封与序号规则）：§6.7 `session.event_envelope` / `session.seq_gap` / `session.not_json`
/// 各有负例，每条断言「错误码 + 消息片段 + 事件类型与 seq」。
#[test]
fn p1_01_ac4_envelope_and_seq_rules() {
    // event_envelope：白名单外的键（键名 + 类型 + 下标）
    let mut unknown_key = envelope("step/start", 4, json!({ "turn": 0, "step": 0 }));
    unknown_key["sessionId"] = json!("s1");
    let err = reject(&unknown_key, 4);
    expect_error(
        &err,
        ErrorCode::EventEnvelope,
        &[
            "event \"step/start\"",
            "index 4",
            "unexpected envelope key \"sessionId\"",
        ],
    );

    // event_envelope：`ignorable` 不是 true
    let mut bad_ignorable = envelope("step/end", 1, json!({ "turn": 0, "step": 0 }));
    bad_ignorable["ignorable"] = json!("yes");
    let err = reject(&bad_ignorable, 1);
    expect_error(
        &err,
        ErrorCode::EventEnvelope,
        &[
            "event \"step/end\"",
            "index 1",
            "\"ignorable\"",
            "must be true",
        ],
    );

    // event_envelope：核心载荷字段形状不对（缺 turn 字段）
    let bad_payload = envelope("turn/start", 0, json!({ "turn": "one" }));
    let err = reject(&bad_payload, 0);
    expect_error(
        &err,
        ErrorCode::EventEnvelope,
        &["event \"turn/start\"", "seq 0", "invalid payload", "turn"],
    );

    // seq_gap：实际 seq 与期望 seq 都要在消息里
    let gap = envelope("step/start", 5, json!({ "turn": 0, "step": 0 }));
    let err = reject(&gap, 1);
    expect_error(
        &err,
        ErrorCode::SeqGap,
        &["event \"step/start\"", "index 1", "has seq 5 (expected 1)"],
    );

    // not_json：`-0` 数字（事件类型 + seq + 规则）
    let not_json = envelope(
        "step/start",
        0,
        json!({ "turn": 0, "step": 0, "delta": -0.0 }),
    );
    let err = reject(&not_json, 0);
    expect_error(
        &err,
        ErrorCode::NotJson,
        &[
            "event \"step/start\"",
            "seq 0",
            "not losslessly JSON-serializable",
        ],
    );

    // 合法信封：最小 time = 0、seq = 0 放行
    let zero_time = json!({ "type": "turn/start", "seq": 0, "time": 0, "data": { "turn": 0 } });
    let event = parse(&zero_time, 0);
    assert_eq!(event.seq, SessionSeq::new(0));
    assert_eq!(event.time, UnixMillis::new(0));
    assert_eq!(event.to_json(), zero_time);

    // 防御性：下标与 seq 都用 JSON 数字，浮点 / 负数不合法
    for bad in [Value::from(-1), Value::from(1.25), json!("0")] {
        let mut value = envelope("turn/start", 0, json!({ "turn": 0 }));
        value["seq"] = bad;
        let err = reject(&value, 0);
        expect_error(
            &err,
            ErrorCode::EventEnvelope,
            &[
                "event \"turn/start\"",
                "index 0",
                "\"seq\"",
                "non-negative safe integer",
            ],
        );
    }
}
