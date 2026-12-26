//! P1-02 / T2 · P102-B2：`sourceEventSeqs` 的 RLE 编解码（方案 §5.5；双向各 6 条向量 + 往返）。
//!
//! 编码：严格递增时连续段长度 ≥3 写 `[start, end]`、长度 2 写两个单值、长度 1 写单值；不严格递增原样写。
//! 解码：区间合法 / 展开无重复 / 全部 < 本行 `seq` / 出现区间则必须严格递增；失败 → `session.event_envelope`。

mod support;

use dsh_core::error::ErrorCode;
use dsh_core::session_persistence_jsonl::row;
use dsh_core::session_persistence_jsonl::seq_ranges::{decode_seq_ranges, encode_seq_ranges};
use serde_json::{json, Value};
use support::expect_error;

/// 编码方向的 6 条向量（含「不严格递增原样写」）。
fn seq_ranges_encode_six_vectors() {
    let cases: [(&[u64], Value); 6] = [
        (&[0], json!([0])),
        (&[3, 4], json!([3, 4])),
        (&[5, 6, 7], json!([[5, 7]])),
        (&[3, 4, 5, 8], json!([[3, 5], 8])),
        (
            &[0, 1, 2, 4, 5, 7, 9, 10, 11],
            json!([[0, 2], 4, 5, 7, [9, 11]]),
        ),
        (&[5, 3], json!([5, 3])),
    ];
    for (values, expected) in cases {
        assert_eq!(
            Value::Array(encode_seq_ranges(values)),
            expected,
            "encode {values:?}"
        );
    }
    assert_eq!(
        Value::Array(encode_seq_ranges(&[4, 4])),
        json!([4, 4]),
        "a repeat is not strictly increasing: written as-is"
    );
    assert_eq!(
        Value::Array(encode_seq_ranges(&[9, 8, 7])),
        json!([9, 8, 7]),
        "a descending run is written as-is (no [start, end] compression)"
    );
}

/// 解码方向的 6 条向量（3 条合法 + 3 条区间非法 / 越界 / 不递增）。
fn seq_ranges_decode_six_vectors() {
    assert_eq!(decode_seq_ranges(&json!([0]), 1).expect("single"), vec![0]);
    assert_eq!(
        decode_seq_ranges(&json!([[5, 7]]), 8).expect("range"),
        vec![5, 6, 7]
    );
    assert_eq!(
        decode_seq_ranges(&json!([3, [5, 7]]), 8).expect("mixed"),
        vec![3, 5, 6, 7]
    );

    let err = decode_seq_ranges(&json!([[1, 2, 3]]), 8).expect_err("a range is a pair");
    expect_error(
        &err,
        ErrorCode::EventEnvelope,
        &["range must be a [start, end] pair"],
    );

    let err = decode_seq_ranges(&json!([[5, 3]]), 8).expect_err("reversed range");
    expect_error(&err, ErrorCode::EventEnvelope, &["exceeds the event seq"]);
    let err = decode_seq_ranges(&json!([[5, 7]]), 7).expect_err("end must be < seq");
    expect_error(&err, ErrorCode::EventEnvelope, &["exceeds the event seq"]);
    let err = decode_seq_ranges(&json!([[0, 9]]), 8).expect_err("range beyond the event seq");
    expect_error(&err, ErrorCode::EventEnvelope, &["exceeds the event seq"]);

    let err = decode_seq_ranges(&json!([4, [4, 6]]), 8).expect_err("duplicate expansion");
    expect_error(
        &err,
        ErrorCode::EventEnvelope,
        &["ranges must contain unique earlier seqs"],
    );
    let err = decode_seq_ranges(&json!([[5, 7], 3]), 8).expect_err("ranges must ascend");
    expect_error(
        &err,
        ErrorCode::EventEnvelope,
        &["ranges must be strictly increasing"],
    );

    let err = decode_seq_ranges(&json!("nope"), 8).expect_err("must be an array");
    expect_error(&err, ErrorCode::EventEnvelope, &["must be an array"]);
    let err = decode_seq_ranges(&json!(["x"]), 8).expect_err("member must be an integer");
    expect_error(
        &err,
        ErrorCode::EventEnvelope,
        &["member must be a non-negative safe integer"],
    );
}

/// 行读回里的 RLE（§5.3 / §5.5）：合法行按 RLE 展开、编回落盘形状；非法的区间 → `event_envelope`；
/// **展开上界绑行下标**——坏行写一个巨大的 `seq`（或巨大区间）先被拒，不做无界展开。
fn source_event_seqs_rows_go_through_the_row_reader() {
    let data = support::user_data("m-2", "hi");
    let row = json!({
        "type": "user/message",
        "seq": 3,
        "time": 1_766_534_400_000u64,
        "data": data,
        "surfaceOp": "append",
        "sourceEventSeqs": [[0, 2]],
    });
    let event = row::decode_event_row(&row.to_string(), 3).expect("a valid RLE row decodes");
    let sources: Vec<u64> = event
        .surface
        .as_ref()
        .expect("surface metadata")
        .source_event_seqs
        .iter()
        .map(|seq| seq.get())
        .collect();
    assert_eq!(sources, vec![0, 1, 2], "[[0, 2]] expands to 0, 1 and 2");
    assert_eq!(
        row::encode_event_row_json(&event)["sourceEventSeqs"],
        json!([[0, 2]]),
        "the on-disk shape is the RLE form (a run of 3 becomes [start, end])"
    );

    let mut bad = row.clone();
    bad["sourceEventSeqs"] = json!([[1, 2, 3]]);
    let err = row::decode_event_row(&bad.to_string(), 3).expect_err("a malformed range is refused");
    expect_error(
        &err,
        ErrorCode::EventEnvelope,
        &["range must be a [start, end] pair"],
    );

    let mut beyond = row.clone();
    beyond["sourceEventSeqs"] = json!([[0, 4_000_000_000u64]]);
    let err =
        row::decode_event_row(&beyond.to_string(), 3).expect_err("a range past the seq is refused");
    expect_error(&err, ErrorCode::EventEnvelope, &["exceeds the event seq"]);

    let mut huge_seq = row.clone();
    huge_seq["seq"] = json!(9_007_199_254_740_991u64);
    huge_seq["sourceEventSeqs"] = json!([[0, 4_000_000_000u64]]);
    let err =
        row::decode_event_row(&huge_seq.to_string(), 1).expect_err("the seq gap is refused first");
    expect_error(
        &err,
        ErrorCode::SeqGap,
        &["has seq 9007199254740991", "expected 1"],
    );
}
/// 往返：`decode(encode(values)) == values`（含不严格递增那条）。
fn seq_ranges_round_trip() {
    let cases: [(&[u64], u64); 5] = [
        (&[0], 1),
        (&[3, 4], 5),
        (&[3, 4, 5, 8], 9),
        (&[0, 1, 2, 4, 5, 7, 9, 10, 11], 12),
        (&[5, 3], 6),
    ];
    for (values, max_entries) in cases {
        let encoded = Value::Array(encode_seq_ranges(values));
        let decoded = decode_seq_ranges(&encoded, max_entries).expect("round trip");
        assert_eq!(decoded, values, "round trip of {values:?}");
    }
}

/// P102-B2 的具名用例（docs/parity-p1.md §9 的 P102 组编号）：逐条跑本文件的分项断言
/// （分项函数留着，红了能直接点名是哪一段）。
#[test]
fn p102_b2_seq_ranges() {
    seq_ranges_encode_six_vectors();
    seq_ranges_decode_six_vectors();
    seq_ranges_round_trip();
    source_event_seqs_rows_go_through_the_row_reader();
}
