//! P1-02-AC3（S6 的后半）：Rust 写 → TS 读（两档）。
//!
//! - Rust 写：从零 `create` + `append` + `flush`（两档各一份，固定输入 → 字节确定、两遍相等、读回一致）；
//!   再算一遍「TS 样本 + 2 条追加」的期望输出（= 仓内 R1 / R2，与 AC2 冻结的是同一份字节）；
//! - TS 读：看 ts-verdict.json（离线 TS 判官）对 Rust 写出的 R1 / R2 的读回判定 —— 解码 / 行准入 /
//!   关系账本全过、事件数 213、sha256 与 manifest 同源。CI 里不跑 node：判官结论固化在 verdict 里，
//!   字节由 sha 门（scripts/check-p1-02-fixtures.sh）看住。

mod support;

use std::fs;
use std::rc::Rc;

use dsh_core::session::{
    build_session_header, SessionEvent, SessionHeaderMeta, SessionId, UnixMillis,
};
use dsh_core::session_persistence::{SessionPersistence, SessionPersistenceCreateOptions};
use dsh_core::session_persistence_jsonl::layout::JsonlCompression;
use dsh_core::session_persistence_jsonl::scan::scan_plain_log;
use dsh_core::session_persistence_jsonl::zstd::read_zstd_log;
use dsh_core::session_persistence_jsonl::{JsonlConfig, JsonlSessionPersistence};
use serde_json::{json, Value};
use support::exchange::{
    append_to_sample, appended_events, fixture_bytes, fixtures_dir, manifest_sample, sha256_hex,
    verdict,
};
use support::runtime::block_on;
use support::TIME;

/// Rust 从零写的那一份固定输入（6 条事件的一个完整 turn）。
fn fixed_events() -> Vec<Value> {
    vec![
        support::envelope("turn/start", 0, json!({ "turn": 1 })),
        support::envelope("step/start", 1, json!({ "turn": 1, "step": 1 })),
        support::user_event(2, "m-1", "hello"),
        support::append_event(
            "assistant/message",
            3,
            support::assistant_data(1, 1, "m-2", "hi"),
        ),
        support::envelope("step/end", 4, json!({ "turn": 1, "step": 1 })),
        support::envelope(
            "turn/end",
            5,
            json!({ "turn": 1, "reason": { "kind": "completed" } }),
        ),
    ]
}

/// 从零写一份会话（`create` → `append` → `flush` → `close`），返回产物字节。
fn write_fresh(
    name: &str,
    compression: JsonlCompression,
) -> (Vec<u8>, dsh_core::session::SessionHeader) {
    let root = support::jsonl::temp_root(&format!("ac3-write-{name}"));
    let id = SessionId::new("p1-02-rust-write").expect("session id");
    let header = build_session_header(
        &id,
        &SessionHeaderMeta {
            cwd: Some("/work/demo".to_string()),
            created_at: Some(UnixMillis::new(TIME)),
            ..SessionHeaderMeta::default()
        },
    )
    .expect("header");
    let path = support::jsonl::log_path(&root, &header, compression);
    let backend =
        JsonlSessionPersistence::new(JsonlConfig::new(&root).with_compression(compression));
    let events: Vec<Rc<SessionEvent>> = fixed_events()
        .iter()
        .enumerate()
        .map(|(index, value)| {
            Rc::new(SessionEvent::from_json(value, index).expect("a valid fixed event"))
        })
        .collect();
    let handle =
        block_on(backend.create(header.clone(), SessionPersistenceCreateOptions::default()))
            .expect("create");
    block_on(handle.append(events, None)).expect("append the fixed turn");
    block_on(handle.flush(None)).expect("flush");
    let bytes = fs::read(&path).expect("the fresh artifact");
    block_on(handle.close()).expect("close");
    drop(backend);
    fs::remove_dir_all(&root).expect("clean the temp root");
    (bytes, header)
}

#[test]
fn p1_02_ac3_rust_write_ts_read() {
    // ---- 1) Rust 从零写：两档各一份，字节确定（写两遍相等）且能读回同一批事件 ----
    for compression in [JsonlCompression::None, JsonlCompression::Zstd] {
        let (first, header) = write_fresh("a", compression);
        let (second, _) = write_fresh("b", compression);
        assert_eq!(
            first, second,
            "the Rust writer is deterministic ({compression:?})"
        );
        let path = fixtures_dir().join(match compression {
            JsonlCompression::None => "ts-v4-plain/session.v4.jsonl",
            JsonlCompression::Zstd => "ts-v4-zstd/session.v4.jsonl.zstd",
        });
        let events: Vec<Value> = match compression {
            JsonlCompression::None => {
                let scan = scan_plain_log(&first, &path).expect("the fresh plain log reads back");
                assert_eq!(scan.header.id, header.id);
                assert_eq!(scan.header.cwd, header.cwd);
                assert_eq!(scan.header.created_at, header.created_at);
                assert!(scan.truncate_to.is_none());
                scan.events.iter().map(SessionEvent::to_json).collect()
            }
            JsonlCompression::Zstd => {
                let scan = read_zstd_log(&first, &path).expect("the fresh zstd log reads back");
                assert_eq!(scan.header.id, header.id);
                assert_eq!(scan.header.cwd, header.cwd);
                assert_eq!(scan.header.created_at, header.created_at);
                assert!(scan.truncate_to.is_none());
                assert!(scan.recovered_tail.is_empty());
                scan.events.iter().map(SessionEvent::to_json).collect()
            }
        };
        assert_eq!(events, fixed_events(), "the fresh log reads back verbatim");
    }

    // ---- 2) Rust 写出的期望输出（TS 样本 + 追加 2 条）：与仓内 R1 / R2 逐字节相等 ----
    let plain = fixture_bytes("ts-v4-plain/session.v4.jsonl");
    let plain_path = fixtures_dir().join("ts-v4-plain/session.v4.jsonl");
    let plain_scan = scan_plain_log(&plain, &plain_path).expect("the TS plain sample");
    let produced_plain = append_to_sample(
        "ac3-plain",
        &plain,
        JsonlCompression::None,
        &plain_scan.header,
    );
    assert_eq!(
        produced_plain,
        fixture_bytes("rust-v4-plain/session.v4.jsonl"),
        "Rust's plain write must equal the frozen expected output"
    );
    let zstd = fixture_bytes("ts-v4-zstd/session.v4.jsonl.zstd");
    let produced_zstd = append_to_sample(
        "ac3-zstd",
        &zstd,
        JsonlCompression::Zstd,
        &plain_scan.header,
    );
    assert_eq!(
        produced_zstd,
        fixture_bytes("rust-v4-zstd/session.v4.jsonl.zstd"),
        "Rust's zstd write must equal the frozen expected output"
    );
    assert_eq!(appended_events().len(), 2, "two fixed appended events");

    // ---- 3) TS 判官读通过：ts-verdict.json 覆盖 Rust 写的两份期望输出 ----
    let verdict = verdict();
    assert_eq!(verdict["result"], "pass", "the offline TS judge passed");
    assert_eq!(
        verdict["upstream"]["baseline"],
        "e018ed8b99eca2bef24dcd5299146e4e9ab002c4"
    );
    for name in ["rust-v4-plain", "rust-v4-zstd"] {
        let entry = &verdict["samples"][name];
        assert!(
            !entry.is_null(),
            "ts-verdict.json must carry an entry for {name} (TS read the Rust-written bytes)"
        );
        assert_eq!(
            entry["decoded"], true,
            "{name}: TS decoded the header and every row"
        );
        assert_eq!(
            entry["relationships"], true,
            "{name}: TS relationship ledger passed"
        );
        assert_eq!(entry["events"], 213, "{name}: TS decoded 213 events");
        assert_eq!(
            entry["headerId"], "preview-showcase",
            "{name}: TS read the header id"
        );
        let bytes = fixture_bytes(manifest_sample(name)["path"].as_str().expect("path"));
        assert_eq!(
            entry["sha256"].as_str().expect("verdict sha256"),
            sha256_hex(&bytes),
            "{name}: the verdict sha256 matches the committed bytes"
        );
        assert_eq!(
            entry["sha256"],
            manifest_sample(name)["sha256"],
            "{name}: verdict and manifest name the same bytes"
        );
    }
}
