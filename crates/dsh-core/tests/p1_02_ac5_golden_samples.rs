//! P1-02-AC5：黄金样本入仓（清单 / 判官口径）+ 四种坏样本负例（删行 / 版本 / 截尾 / 改名）。
//!
//! 防静默改写三层里的两层在这里：清单字段 ↔ 文件（Rust 用例核）、坏样本负例；第三层（sha 门）是
//! scripts/check-p1-02-fixtures.sh（CI `gates` job，不依赖 cargo）。

mod support;

use std::fs;

use dsh_core::error::{DshError, ErrorCode};
use dsh_core::session::{SessionId, SessionLogOffset};
use dsh_core::session_persistence::{
    SessionAccess, SessionPersistence, SessionPersistenceOpenOptions,
};
use dsh_core::session_persistence_jsonl::layout::JsonlCompression;
use dsh_core::session_persistence_jsonl::scan::scan_plain_log;
use dsh_core::session_persistence_jsonl::zstd::read_zstd_log;
use dsh_core::session_persistence_jsonl::{JsonlConfig, JsonlSessionPersistence};
use support::exchange::{fixture_bytes, fixtures_dir, manifest, sample_files, sha256_hex, verdict};
use support::expect_error;
use support::runtime::block_on;

#[test]
fn p1_02_ac5_golden_sample_manifest() {
    // sha256 自证（空串 / "abc"）：清单门要的摘要算法没写错。
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );

    let manifest = manifest();
    assert_eq!(manifest["schema"], "p1-02-fixtures-v1");
    assert_eq!(
        manifest["upstream"]["baseline"], "e018ed8b99eca2bef24dcd5299146e4e9ab002c4",
        "the manifest names the upstream pin"
    );
    assert_eq!(manifest["verdict"], "ts-verdict.json");
    let samples = manifest["samples"].as_array().expect("manifest.samples");
    assert_eq!(samples.len(), 5, "3 TS samples + 2 Rust expected outputs");

    // 样本缺失 / 多出：清单列的文件集合必须恰好等于 fixtures 目录里的文件集合。
    let mut listed: Vec<String> = samples
        .iter()
        .map(|sample| sample["path"].as_str().expect("path").to_string())
        .collect();
    listed.sort();
    assert_eq!(
        listed,
        sample_files(),
        "manifest.json and the fixture tree must list the same files (missing or extra sample)"
    );

    let mut seen_names: Vec<String> = Vec::new();
    for sample in samples {
        let name = sample["name"].as_str().expect("name");
        seen_names.push(name.to_string());
        let rel = sample["path"].as_str().expect("path");
        let bytes = fixture_bytes(rel);
        // sha 与字节数。
        assert_eq!(
            sha256_hex(&bytes),
            sample["sha256"].as_str().expect("sha256"),
            "{name}: sha256 must match the committed bytes"
        );
        assert_eq!(
            bytes.len() as u64,
            sample["bytes"].as_u64().expect("bytes"),
            "{name}: byte count must match"
        );
        // 编码 ↔ 后缀（写错后缀就是读法错）。
        let encoding = sample["encoding"].as_str().expect("encoding");
        let is_zstd = rel.ends_with(".jsonl.zstd");
        assert_eq!(
            is_zstd,
            encoding == "zstd",
            "{name}: suffix and encoding must agree"
        );
        // 读回：header id / 版本 / 事件数。
        let path = fixtures_dir().join(rel);
        let (header, count) = if is_zstd {
            let scan = read_zstd_log(&bytes, &path).expect("the zstd sample reads back");
            assert!(scan.truncate_to.is_none(), "{name}: no torn frame");
            assert!(scan.recovered_tail.is_empty(), "{name}: no recovered tail");
            (scan.header, scan.events.len())
        } else {
            let scan = scan_plain_log(&bytes, &path).expect("the plain sample reads back");
            assert!(scan.truncate_to.is_none(), "{name}: no torn tail");
            (scan.header, scan.events.len())
        };
        assert_eq!(
            header.id.as_str(),
            sample["headerId"].as_str().expect("headerId"),
            "{name}: header id must match the manifest"
        );
        assert_eq!(header.version, 4, "{name}: every sample is format v4");
        assert_eq!(
            count as u64,
            sample["events"].as_u64().expect("events"),
            "{name}: event count must match the manifest"
        );
        // provenance 说得清是谁造的（上游夹具 / codec 编的 / Rust 写的）。
        let provenance = sample["provenance"].as_str().expect("provenance");
        assert!(
            matches!(provenance, "upstream-fixture" | "ts-codec" | "rust-writer"),
            "{name}: provenance must name how the file was produced, got {provenance}"
        );
        assert!(
            !sample["source"].as_str().expect("source").is_empty(),
            "{name}: provenance must say where it came from"
        );
    }
    assert_eq!(seen_names.len(), 5, "sample names are unique");
    // 逐份对得上：S1 上游夹具；S2 / S3 由 TS codec 编；R1 / R2 由 Rust 写。
    assert_eq!(samples[0]["name"], "ts-v4-plain");
    assert_eq!(samples[0]["provenance"], "upstream-fixture");
    assert_eq!(samples[1]["name"], "ts-v4-zstd");
    assert_eq!(samples[1]["provenance"], "ts-codec");
    assert_eq!(samples[2]["name"], "ts-approval");
    assert_eq!(samples[2]["provenance"], "ts-codec");
    assert_eq!(samples[3]["name"], "rust-v4-plain");
    assert_eq!(samples[3]["provenance"], "rust-writer");
    assert_eq!(samples[4]["name"], "rust-v4-zstd");
    assert_eq!(samples[4]["provenance"], "rust-writer");

    // TS 判官：每份样本都有 verdict，sha / 字节数 / 事件数 / header id 与 manifest 同源且都过。
    let verdict = verdict();
    assert_eq!(verdict["schema"], "p1-02-ts-verdict-v1");
    assert_eq!(verdict["result"], "pass");
    let entries = verdict["samples"].as_object().expect("verdict.samples");
    assert_eq!(
        entries.len(),
        samples.len(),
        "ts-verdict.json must cover every manifest sample (a missing verdict is refused)"
    );
    for sample in samples {
        let name = sample["name"].as_str().expect("name");
        let entry = entries
            .get(name)
            .unwrap_or_else(|| panic!("{name} has no verdict entry (TS 判官没读过它)"));
        assert_eq!(
            entry["sha256"], sample["sha256"],
            "{name}: verdict sha256 must equal manifest sha256"
        );
        assert_eq!(entry["bytes"], sample["bytes"], "{name}: verdict bytes");
        assert_eq!(entry["events"], sample["events"], "{name}: verdict events");
        assert_eq!(
            entry["headerId"], sample["headerId"],
            "{name}: verdict header id"
        );
        assert_eq!(entry["decoded"], true, "{name}: TS decoded the sample");
        assert_eq!(
            entry["relationships"], true,
            "{name}: TS relationship ledger passed"
        );
    }
}

/// 经真读路径（`open(Read)` + `read`）读一份被改过的样本：返回事件数或拒绝。
fn read_mutated(name: &str, file_name: &str, bytes: &[u8]) -> Result<usize, DshError> {
    let root = support::jsonl::temp_root(&format!("ac5-mut-{name}"));
    support::jsonl::write_raw(
        &root,
        "preview-showcase",
        Some("/dsh/workspace"),
        file_name,
        bytes,
    );
    let id = SessionId::new("preview-showcase").expect("session id");
    // 后端按配置的物理编码读世代（§5.8）：样本挂在哪个后缀上就配哪个编码 —— 另一个编码的任一
    // 规范世代文件都会让读打开被拒（与上游 `resolveGenerationInDirectory` 同口径）。
    let compression = if file_name.ends_with(".zstd") {
        JsonlCompression::Zstd
    } else {
        JsonlCompression::None
    };
    let backend =
        JsonlSessionPersistence::new(JsonlConfig::new(&root).with_compression(compression));
    let outcome = block_on(backend.open(
        &id,
        SessionAccess::Read,
        SessionPersistenceOpenOptions::default(),
    ))
    .and_then(|handle| {
        let events = block_on(handle.read(SessionLogOffset::new(0), None, None));
        let closed = block_on(handle.close());
        let count = events?.len();
        closed?;
        Ok(count)
    });
    drop(backend);
    let _ = fs::remove_dir_all(&root);
    outcome
}

#[test]
fn p1_02_ac5_bad_samples_are_refused() {
    let plain = fixture_bytes("ts-v4-plain/session.v4.jsonl");
    let text = String::from_utf8(plain.clone()).expect("the plain sample is UTF-8");
    let lines: Vec<&str> = text.split('\n').collect();
    assert_eq!(
        lines.last(),
        Some(&""),
        "the plain sample ends with a newline"
    );

    // ---- 1) 删一行（去掉 seq 1 的 user/message）→ seq 跳号 ----
    let mut deleted_lines = lines.clone();
    deleted_lines.remove(2);
    let deleted = deleted_lines.join("\n");
    let err = read_mutated("seq-gap", "session.v4.jsonl", deleted.as_bytes())
        .expect_err("a deleted row is refused");
    expect_error(
        &err,
        ErrorCode::SeqGap,
        &["has seq 2", "expected 1", "contiguous from 0"],
    );

    // ---- 2) header 的 version 4 → 5 → format_unsupported（升级方向） ----
    let bumped = text.replacen("\"version\":4", "\"version\":5", 1);
    assert_ne!(bumped, text, "the header row carries \"version\":4");
    let err = read_mutated("version-5", "session.v4.jsonl", bumped.as_bytes())
        .expect_err("a newer format version is refused");
    expect_error(
        &err,
        ErrorCode::FormatUnsupported,
        &["declares version 5", "upgrade"],
    );

    // ---- 3) 截尾（最后一行断在中间）→ 更短前缀、不报错 ----
    let truncated = &plain[..plain.len() - 25];
    let scan = scan_plain_log(truncated, &fixtures_dir().join("ac5-truncated.jsonl"))
        .expect("a torn tail is not an error");
    assert_eq!(scan.events.len(), 210, "the torn last row is dropped");
    assert_eq!(
        scan.truncate_to,
        Some(scan.committed_bytes),
        "the write path would truncate at committed_bytes"
    );
    assert!(
        scan.committed_bytes < truncated.len() as u64,
        "the torn bytes stay past committed_bytes"
    );
    let count = read_mutated("torn-tail", "session.v4.jsonl", truncated)
        .expect("a torn tail reads back as a shorter prefix");
    assert_eq!(count, 210, "the read path returns the prefix, not an error");

    // ---- 4) 改名：后缀决定读法（内容与后缀错配 → 按后缀读的那个码） ----
    // 不压缩档的字节挂到 .jsonl.zstd：按 zstd 档读 → 帧扫描拒（magic 不对）。
    let err = read_mutated("plain-as-zstd", "session.v4.jsonl.zstd", &plain)
        .expect_err("plain bytes under the zstd suffix are refused");
    expect_error(&err, ErrorCode::LogCorrupt, &["invalid frame magic"]);
    // 反过来：zstd 帧挂到 .jsonl → 按不压缩档读 → header 行不是合法 UTF-8。
    let zstd = fixture_bytes("ts-v4-zstd/session.v4.jsonl.zstd");
    let err = read_mutated("zstd-as-plain", "session.v4.jsonl", &zstd)
        .expect_err("zstd frames under the plain suffix are refused");
    expect_error(
        &err,
        ErrorCode::LogCorrupt,
        &["header row is not valid UTF-8"],
    );
    // 正例对照：同一批字节在正确后缀下读得回 211 条（拒是因为后缀里的读法，不是字节本身）。
    assert_eq!(
        read_mutated("plain-as-plain", "session.v4.jsonl", &plain).expect("plain suffix reads"),
        211
    );
    assert_eq!(
        read_mutated("zstd-as-zstd", "session.v4.jsonl.zstd", &zstd).expect("zstd suffix reads"),
        211
    );
}
