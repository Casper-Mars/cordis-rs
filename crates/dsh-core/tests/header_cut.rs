//! AC4 的定义侧：会话头字段规则（§5.2，`session.header_invalid`）与继承切点（§6.7 `session.inherited_cut`）。

mod support;

use dsh_core::error::ErrorCode;
use dsh_core::session::{
    build_session_header, is_inherited_seed_marker, snapshot_session_header,
    validate_inherited_cut, validate_session_header, SessionHeaderMeta, SessionId,
    SessionLogOffset, SessionOrigin, UnixMillis, SESSION_FORMAT_VERSION,
};
use serde_json::{json, Value};
use support::*;

fn header_with(extra: Value) -> Value {
    let mut header = json!({
        "version": SESSION_FORMAT_VERSION,
        "id": "s1",
        "createdAt": 100,
        "isSeeded": false
    });
    if let Some(extra) = extra.as_object() {
        for (key, value) in extra {
            if value.is_null() {
                header.as_object_mut().unwrap().remove(key);
            } else {
                header[key] = value.clone();
            }
        }
    }
    header
}

fn id() -> SessionId {
    SessionId::new("s1").expect("non-empty session id")
}

/// 一份合法的最小会话头（`extra.seedLength` 与空值在 `header_with` 里处理）。
fn seeded_header(is_seeded: bool) -> dsh_core::session::SessionHeader {
    validate_session_header(
        &id(),
        &json!({
            "version": SESSION_FORMAT_VERSION,
            "id": "s1",
            "createdAt": 100,
            "isSeeded": is_seeded
        }),
    )
    .expect("valid header")
}

/// 继承切点用例的日志事件（`turn/start` 与 `session/end-seed`）。
fn log_events(specs: &[&str]) -> Vec<dsh_core::session::SessionEvent> {
    specs
        .iter()
        .enumerate()
        .map(|(index, kind)| {
            let value = match *kind {
                "turn" => envelope("turn/start", index as u64, json!({ "turn": 0 })),
                "marker" => envelope(
                    "session/end-seed",
                    index as u64,
                    json!({ "inherited": true }),
                ),
                "plain" => envelope("session/end-seed", index as u64, json!({})),
                other => panic!("unknown log event kind {other}"),
            };
            parse(&value, index)
        })
        .collect()
}

fn expect_header_error(value: &Value, fragments: &[&str]) {
    let err = validate_session_header(&id(), value).unwrap_err();
    expect_error(&err, ErrorCode::HeaderInvalid, fragments);
}

fn expect_cut_error(
    header: &dsh_core::session::SessionHeader,
    has_seed: bool,
    supplied: Option<u64>,
    log_specs: &[&str],
    fragments: &[&str],
) {
    let log = log_events(log_specs);
    let supplied = supplied.map(SessionLogOffset::new);
    let err = validate_inherited_cut(header, has_seed, supplied, &log).unwrap_err();
    expect_error(&err, ErrorCode::InheritedCut, fragments);
}

/// AC4：header 字段规则（`session.header_invalid`：字段名 + 值）与继承切点（`session.inherited_cut`：两个数字）。
#[test]
fn p1_01_ac4_header_and_inherited_cut_rules() {
    // 合法最小头：默认字段落全，未知字段原样保留，往返无损。
    let valid = header_with(json!({ "futureField": { "a": 1 } }));
    let header = validate_session_header(&id(), &valid).unwrap();
    assert_eq!(header.version, SESSION_FORMAT_VERSION);
    assert_eq!(header.id, id());
    assert_eq!(header.created_at, UnixMillis::new(100));
    assert!(!header.is_seeded);
    assert!(header.cwd.is_none() && header.origin.is_none());
    assert_eq!(header.extra.get("futureField"), Some(&json!({ "a": 1 })));
    assert_eq!(header.to_json(), valid);

    // 完整可选字段放行。
    let full = header_with(json!({
        "cwd": "/work/repo",
        "parentSession": "s0",
        "origin": "rewind",
        "delegationDepth": 2,
        "agentPreset": "default",
        "isSeeded": true
    }));
    let header = validate_session_header(&id(), &full).unwrap();
    assert_eq!(header.cwd.as_deref(), Some("/work/repo"));
    assert_eq!(
        header.parent_session.as_ref().map(|p| p.as_str()),
        Some("s0")
    );
    assert_eq!(header.origin, Some(SessionOrigin::Rewind));
    assert_eq!(header.delegation_depth, Some(2));
    assert_eq!(header.agent_preset.as_deref(), Some("default"));
    assert!(header.is_seeded);
    assert_eq!(header.to_json(), full);

    // 禁止字段 seedLength（字段名 + 值）
    expect_header_error(
        &header_with(json!({ "seedLength": 3 })),
        &["field \"seedLength\" is not allowed", "3"],
    );

    // version 不等于 4 / 缺失
    expect_header_error(
        &header_with(json!({ "version": 3 })),
        &["field \"version\" must be 4", "3"],
    );
    expect_header_error(
        &header_with(json!({ "version": null })),
        &["field \"version\" must be 4", "missing"],
    );

    // id 不一致 / 缺失
    expect_header_error(
        &header_with(json!({ "id": "s2" })),
        &["field \"id\" is \"s2\"", "session id is \"s1\""],
    );
    expect_header_error(&header_with(json!({ "id": null })), &["field \"id\""]);

    // createdAt 非负安全整数
    expect_header_error(
        &header_with(json!({ "createdAt": -1 })),
        &[
            "field \"createdAt\" must be a non-negative safe integer",
            "-1",
        ],
    );
    expect_header_error(
        &header_with(json!({ "createdAt": 1.5 })),
        &["field \"createdAt\"", "1.5"],
    );

    // cwd 必须是绝对路径字符串
    expect_header_error(
        &header_with(json!({ "cwd": "relative/path" })),
        &[
            "field \"cwd\" must be an absolute path",
            "\"relative/path\"",
        ],
    );
    expect_header_error(
        &header_with(json!({ "cwd": 5 })),
        &["field \"cwd\" must be a string", "5"],
    );

    // parentSession 必须是（非空）字符串
    expect_header_error(
        &header_with(json!({ "parentSession": 5 })),
        &["field \"parentSession\" must be a string", "5"],
    );
    expect_header_error(
        &header_with(json!({ "parentSession": "" })),
        &["field \"parentSession\" must be a non-empty string"],
    );

    // isSeeded 必填布尔
    expect_header_error(
        &header_with(json!({ "isSeeded": null })),
        &["field \"isSeeded\""],
    );
    expect_header_error(
        &header_with(json!({ "isSeeded": "yes" })),
        &["field \"isSeeded\" must be a boolean", "\"yes\""],
    );

    // origin 三值
    expect_header_error(
        &header_with(json!({ "origin": "other" })),
        &[
            "field \"origin\" must be \"subagent\", \"side\", or \"rewind\"",
            "\"other\"",
        ],
    );

    // delegationDepth 非负安全整数
    expect_header_error(
        &header_with(json!({ "delegationDepth": -2 })),
        &[
            "field \"delegationDepth\" must be a non-negative safe integer",
            "-2",
        ],
    );

    // agentPreset 必须是字符串
    expect_header_error(
        &header_with(json!({ "agentPreset": 7 })),
        &["field \"agentPreset\" must be a string", "7"],
    );

    // header 不是对象
    let err = validate_session_header(&id(), &json!("header")).unwrap_err();
    expect_error(
        &err,
        ErrorCode::HeaderInvalid,
        &["session header must be a JSON object, got string"],
    );

    // SessionId 空串拒
    let err = SessionId::new("").unwrap_err();
    expect_error(
        &err,
        ErrorCode::HeaderInvalid,
        &["\"id\" must not be empty"],
    );

    // build_session_header：校验 meta（相对 cwd 拒；合法 meta 落齐字段）
    let err = build_session_header(
        &id(),
        &SessionHeaderMeta {
            cwd: Some("relative".into()),
            ..SessionHeaderMeta::default()
        },
    )
    .unwrap_err();
    expect_error(
        &err,
        ErrorCode::HeaderInvalid,
        &["field \"cwd\" must be an absolute path", "\"relative\""],
    );
    let built = build_session_header(
        &id(),
        &SessionHeaderMeta {
            cwd: Some("/work/repo".into()),
            parent_session: Some(SessionId::new("s0").unwrap()),
            created_at: Some(UnixMillis::new(42)),
            is_seeded: true,
            origin: Some(SessionOrigin::Subagent),
            delegation_depth: Some(1),
            agent_preset: Some("default".into()),
        },
    )
    .unwrap();
    assert_eq!(built.created_at, UnixMillis::new(42));
    assert_eq!(built.origin, Some(SessionOrigin::Subagent));
    // createdAt 省略 = 当前时间（非负）
    let now_built = build_session_header(&id(), &SessionHeaderMeta::default()).unwrap();
    assert!(now_built.created_at.get() > 0);
    assert_eq!(now_built.version, SESSION_FORMAT_VERSION);
    assert!(!now_built.is_seeded);

    // snapshot_session_header：拷一份、保留未知字段、重新校验
    let source = validate_session_header(&id(), &header_with(json!({ "futureField": 1 }))).unwrap();
    let snapshot = snapshot_session_header(&id(), &source).unwrap();
    assert_eq!(snapshot, source);
    let other_id = SessionId::new("s2").unwrap();
    let err = snapshot_session_header(&other_id, &source).unwrap_err();
    expect_error(
        &err,
        ErrorCode::HeaderInvalid,
        &["field \"id\" is \"s1\"", "session id is \"s2\""],
    );

    // 继承切点：未打标头 → 切点必须 0
    let unseeded = seeded_header(false);
    let ok = validate_inherited_cut(
        &unseeded,
        true,
        Some(SessionLogOffset::new(0)),
        &log_events(&["turn"]),
    );
    assert_eq!(ok.unwrap().get(), 0);
    let ok = validate_inherited_cut(&unseeded, false, None, &[]);
    assert_eq!(ok.unwrap().get(), 0);
    expect_cut_error(
        &unseeded,
        true,
        Some(1),
        &["turn", "turn"],
        &[
            "unseeded session inherited event count must be 0",
            "cut 1",
            "log length 2",
        ],
    );

    // 继承切点：seeded 头缺 seed / 缺切点
    let seeded = seeded_header(true);
    expect_cut_error(
        &seeded,
        false,
        Some(0),
        &[],
        &[
            "seeded session requires an explicit constructor seed",
            "cut 0",
            "log length 0",
        ],
    );
    expect_cut_error(
        &seeded,
        true,
        None,
        &[],
        &[
            "seeded session requires an inherited event count",
            "cut none",
            "log length 0",
        ],
    );

    // 继承切点：切点超界（两个数字都在消息里）
    expect_cut_error(
        &seeded,
        true,
        Some(3),
        &["turn"],
        &[
            "session inherited event count exceeds its event log",
            "cut 3",
            "log length 1",
        ],
    );

    // 继承切点：切点 == 日志长度 放行
    let ok = validate_inherited_cut(
        &seeded,
        true,
        Some(SessionLogOffset::new(1)),
        &log_events(&["turn"]),
    );
    assert_eq!(ok.unwrap().get(), 1);

    // 继承切点：切点落在标记事件上 放行（前缀 + 切点标记）
    let ok = validate_inherited_cut(
        &seeded,
        true,
        Some(SessionLogOffset::new(1)),
        &log_events(&["turn", "marker"]),
    );
    assert_eq!(ok.unwrap().get(), 1);
    let ok = validate_inherited_cut(
        &seeded,
        true,
        Some(SessionLogOffset::new(0)),
        &log_events(&["marker", "turn"]),
    );
    assert_eq!(ok.unwrap().get(), 0);

    // 继承切点：seeded 但既不到末尾、切点处也没有标记 → 拒
    expect_cut_error(
        &seeded,
        true,
        Some(0),
        &["turn", "turn"],
        &[
            "seeded session constructor seed must equal its inherited prefix or mark its inherited cut",
            "cut 0",
            "log length 2",
        ],
    );

    // 继承切点：标记不是最后一个 → 拒（两个数字）
    expect_cut_error(
        &seeded,
        true,
        Some(1),
        &["turn", "marker", "marker"],
        &[
            "session inherited event count must identify the final inherited marker",
            "cut 1",
            "log length 3",
        ],
    );

    // is_inherited_seed_marker 只认 `{ inherited: true }`
    let markers = log_events(&["marker", "plain", "turn"]);
    assert!(is_inherited_seed_marker(&markers[0]));
    assert!(!is_inherited_seed_marker(&markers[1]));
    assert!(!is_inherited_seed_marker(&markers[2]));
}
