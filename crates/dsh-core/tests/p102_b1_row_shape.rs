//! P1-02 / T2 · P102-B1：v4 行型与序列化（header 10 键 + 事件 7 键、键白名单、`seq` 连续、真实样本读回）。
//!
//! 断言口径：值不比字节（方案 §5.2 的键序说明）。样本 S1 = 上游 `e018ed8` 的
//! `preview-showcase/session.v4.jsonl`（212 行 = header + 211 条事件）。

mod support;

use std::path::Path;

use dsh_core::error::ErrorCode;
use dsh_core::session::{
    build_session_header, SessionEvent, SessionHeader, SessionHeaderMeta, SessionId, UnixMillis,
};
use dsh_core::session_persistence_jsonl::row;
use dsh_core::session_persistence_jsonl::scan::scan_plain_log;
use serde_json::json;
use support::{append_event, expect_error, user_data};

const S1_SAMPLE: &[u8] = include_bytes!("fixtures/p1-02/ts-v4-plain/session.v4.jsonl");

fn id(value: &str) -> SessionId {
    SessionId::new(value).expect("session id")
}

fn path() -> &'static Path {
    Path::new("/var/lib/dsh/sessions/--dsh-workspace--/preview-showcase/session.v4.jsonl")
}

/// header 行的 10 个键与落盘形状：必填 6 个、可选 4 个（缺省省略，不写 null），`delegationDepth` 缺省写 0。
fn header_row_round_trips_the_ten_header_keys() {
    let bare = build_session_header(
        &id("s-1"),
        &SessionHeaderMeta {
            created_at: Some(UnixMillis::new(1_700_000_000_000)),
            ..SessionHeaderMeta::default()
        },
    )
    .expect("header");
    let row = row::encode_header_row_json(&bare).expect("encode");
    let keys: Vec<&str> = row
        .as_object()
        .expect("object")
        .keys()
        .map(String::as_str)
        .collect();
    let mut expected = vec![
        "createdAt",
        "delegationDepth",
        "id",
        "isSeeded",
        "type",
        "version",
    ];
    expected.sort_unstable();
    assert_eq!(
        keys, expected,
        "a bare header row is exactly the 6 required keys"
    );
    assert_eq!(row["type"], json!("session"));
    assert_eq!(row["version"], json!(4));
    assert_eq!(
        row["delegationDepth"],
        json!(0),
        "delegationDepth defaults to 0 on disk"
    );
    let decoded = row::decode_header_row(&row.to_string(), path()).expect("decode");
    assert_eq!(
        decoded.delegation_depth,
        Some(0),
        "the on-disk delegationDepth 0 is what a reader sees (缺省写 0、读时必须存在)"
    );
    assert!(
        decoded.extra.is_empty(),
        "type 是行的标签，不进逻辑 header 的 extra"
    );
    assert_eq!(
        decoded,
        SessionHeader {
            delegation_depth: Some(0),
            ..bare.clone()
        }
    );

    let full = build_session_header(
        &id("s-2"),
        &SessionHeaderMeta {
            cwd: Some("/dsh/workspace".to_string()),
            parent_session: Some(id("s-parent")),
            created_at: Some(UnixMillis::new(1_700_000_000_001)),
            is_seeded: true,
            origin: dsh_core::session::SessionOrigin::parse("side"),
            delegation_depth: Some(3),
            agent_preset: Some("standard".to_string()),
        },
    )
    .expect("header");
    let row = row::encode_header_row_json(&full).expect("encode");
    let object = row.as_object().expect("object");
    assert_eq!(object.len(), 10, "all ten header keys are written");
    for key in row::HEADER_KEYS {
        assert!(object.contains_key(key), "header row must carry {key}");
    }
    let decoded = row::decode_header_row(&row.to_string(), path()).expect("decode");
    assert_eq!(decoded, full);
    let line = row::encode_header_row_line(&full).expect("line");
    assert!(line.ends_with('\n'), "a header line is newline-terminated");
}

/// header 行：白名单之外的键 → `session.log_corrupt`（10 键白名单）。
fn header_row_whitelist_rejects_an_extra_field() {
    let row = json!({
        "type": "session",
        "version": 4,
        "id": "s-1",
        "createdAt": 1_700_000_000_000u64,
        "isSeeded": false,
        "delegationDepth": 0,
        "extraField": true,
    });
    let err = row::decode_header_row(&row.to_string(), path()).expect_err("extra key is refused");
    expect_error(
        &err,
        ErrorCode::LogCorrupt,
        &["unexpected field extraField", "10 current header keys"],
    );
}

/// header 行：缺必填键（`delegationDepth` 读时必须存在）与退休策略字段各一条负例。
fn header_row_requires_delegation_depth_and_refuses_retired_policy_fields() {
    let missing = json!({
        "type": "session",
        "version": 4,
        "id": "s-1",
        "createdAt": 1_700_000_000_000u64,
        "isSeeded": false,
    });
    let err = row::decode_header_row(&missing.to_string(), path()).expect_err("missing depth");
    expect_error(
        &err,
        ErrorCode::LogCorrupt,
        &["lacks required field delegationDepth"],
    );

    let retired = json!({
        "type": "session",
        "version": 4,
        "id": "s-1",
        "createdAt": 1_700_000_000_000u64,
        "isSeeded": false,
        "delegationDepth": 0,
        "approvalPolicy": "auto",
    });
    let err = row::decode_header_row(&retired.to_string(), path()).expect_err("retired field");
    expect_error(
        &err,
        ErrorCode::LogCorrupt,
        &["retired policy baseline fields", "approvalPolicy"],
    );

    let not_session = json!({
        "type": "turn/start",
        "version": 4,
        "id": "s-1",
        "createdAt": 1_700_000_000_000u64,
        "isSeeded": false,
        "delegationDepth": 0,
    });
    let err = row::decode_header_row(&not_session.to_string(), path()).expect_err("type");
    expect_error(&err, ErrorCode::LogCorrupt, &["must be session"]);
}

/// 版本闸先于结构校验（§5.12 第 5 步）：文件是 v4 但 `version` 字段是 5 → 升级方向的拒绝，不是「损坏」。
fn header_row_refuses_a_foreign_version_before_structural_validation() {
    let future = json!({
        "type": "session",
        "version": 5,
        "id": "s-future",
        "createdAt": 1_700_000_000_000u64,
        "isSeeded": false,
        "delegationDepth": 0,
        "unknownFutureField": { "nested": [1, 2, 3] },
    });
    let err = row::decode_header_row(&future.to_string(), path()).expect_err("version gate");
    expect_error(
        &err,
        ErrorCode::FormatUnsupported,
        &["version 5", "upgrade the harness", "session.v4.jsonl"],
    );

    // `{"version":4.0}`：数值上**等于**当前版本（TS 的 4.0 === 4），所以不是「外来版本 → 升级」，
    // 而是走结构校验那条 `session.log_corrupt`（版本字段必须是整数 4）。消息里不能出现升级方向的话。
    let float_version = json!({
        "type": "session",
        "version": 4.0,
        "id": "s-1",
        "createdAt": 1_700_000_000_000u64,
        "isSeeded": false,
        "delegationDepth": 0,
    });
    let err = row::decode_header_row(&float_version.to_string(), path())
        .expect_err("a float version is a structural refusal, not an upgrade");
    expect_error(
        &err,
        ErrorCode::LogCorrupt,
        &["fails the session header rules", "must be 4", "4.0"],
    );
    assert!(
        !err.message().contains("upgrade the harness"),
        "a float version must not be reported as an upgrade refusal: {}",
        err.message()
    );
}

/// 事件行：7 个键的信封形状（`ignorable` 只在 true 时写出）+ `seq` 连续（`seq` ≠ 下标 → `seq_gap`）。
fn event_row_keeps_the_seven_envelope_keys_and_seq_contiguity() {
    let mut with_sources = append_event("user/message", 1, user_data("m-1", "hi"));
    with_sources["surfaceOp"] = json!("append");
    with_sources["sourceEventSeqs"] = json!([0]);
    let event = SessionEvent::from_json(&with_sources, 1).expect("event");
    let row = row::encode_event_row_json(&event);
    let keys: Vec<&str> = row
        .as_object()
        .expect("object")
        .keys()
        .map(String::as_str)
        .collect();
    let mut expected = vec![
        "data",
        "seq",
        "sourceEventSeqs",
        "surfaceOp",
        "time",
        "type",
    ];
    expected.sort_unstable();
    assert_eq!(
        keys, expected,
        "an event row carries only the envelope whitelist"
    );
    assert!(
        !row.as_object().expect("object").contains_key("ignorable"),
        "ignorable is written only when true"
    );
    let decoded = row::decode_event_row(&row.to_string(), 1).expect("decode");
    assert_eq!(decoded, event);

    let ignorable = json!({
        "type": "plugin:demo/record",
        "seq": 0,
        "time": 1_700_000_000_000u64,
        "data": { "any": true },
        "ignorable": true,
    });
    let decoded = row::decode_event_row(&ignorable.to_string(), 0).expect("ignorable row");
    let row = row::encode_event_row_json(&decoded);
    assert_eq!(row["ignorable"], json!(true));

    let gap = json!({
        "type": "turn/start",
        "seq": 2,
        "time": 1_700_000_000_000u64,
        "data": { "turn": 1 },
    });
    let err = row::decode_event_row(&gap.to_string(), 1).expect_err("seq gap");
    expect_error(
        &err,
        ErrorCode::SeqGap,
        &["has seq 2", "expected 1", "contiguous from 0"],
    );

    let mut extra = append_event("turn/start", 0, json!({ "turn": 1 }));
    extra["unknownKey"] = json!(1);
    let err = row::decode_event_row(&extra.to_string(), 0).expect_err("envelope whitelist");
    expect_error(&err, ErrorCode::EventEnvelope, &["unexpected envelope key"]);

    assert_eq!(row::encode_event_row_line(&event).matches('\n').count(), 1);
}

/// S1 样本（上游真实 v4 文件）：读出 211 条事件、`seq` 从 0 连续、无撕裂尾。
#[test]
fn s1_sample_reads_211_contiguous_events() {
    let scan = scan_plain_log(S1_SAMPLE, path()).expect("the upstream v4 sample reads back");
    assert_eq!(scan.events.len(), 211, "S1 = 212 行 = header + 211 条事件");
    if let Some((index, event)) = scan
        .events
        .iter()
        .enumerate()
        .find(|(index, event)| event.seq.get() != *index as u64)
    {
        panic!("event at index {index} has seq {}", event.seq.get());
    }
    assert_eq!(scan.header.id.as_str(), "preview-showcase");
    assert_eq!(scan.header.cwd.as_deref(), Some("/dsh/workspace"));
    assert_eq!(scan.header.version, 4);
    assert!(!scan.header.is_seeded);
    assert_eq!(scan.header.delegation_depth, Some(0));
    assert_eq!(scan.header.agent_preset.as_deref(), Some("standard"));
    assert_eq!(scan.events[0].type_name(), "turn/start");
    assert_eq!(scan.events[210].type_name(), "turn/end");
    assert_eq!(scan.inherited_event_count, 0);
    assert_eq!(scan.truncate_to, None, "the sample has no torn tail");
    assert_eq!(scan.committed_bytes, S1_SAMPLE.len() as u64);
}

/// P102-B1 的具名用例（docs/parity-p1.md §9 的 P102 组编号）：逐条跑本文件的分项断言
/// （分项函数留着，红了能直接点名是哪一段）。
#[test]
fn p102_b1_row_shape() {
    header_row_round_trips_the_ten_header_keys();
    header_row_whitelist_rejects_an_extra_field();
    header_row_requires_delegation_depth_and_refuses_retired_policy_fields();
    header_row_refuses_a_foreign_version_before_structural_validation();
    event_row_keeps_the_seven_envelope_keys_and_seq_contiguity();
}
