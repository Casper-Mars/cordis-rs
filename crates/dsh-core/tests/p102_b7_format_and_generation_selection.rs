//! P1-02 / T2 · P102-B7：版本 / 编码 / 世代的拒绝顺序与 `formatStatus`（方案 §5.8 / §5.12 的第 1–5 步）。
//!
//! 顺序：同后缀取最高 → 最高 > 4 拒（升级）→ 两种后缀都叫当前世代拒（点名两个文件）→ 最高 < 4 走迁移
//! （`formatStatus = migration-required`，本卡**照拒**：消息点明「迁移待另立」）→ 无世代 → 找不到 →
//! header 的 `version` ≠ 4 拒（先于结构校验）。

mod support;

use std::path::{Path, PathBuf};

use dsh_core::error::ErrorCode;
use dsh_core::session::SessionId;
use dsh_core::session_persistence_jsonl::generation::{
    classify_generation, resolve_open_generation, FormatStatus,
};
use dsh_core::session_persistence_jsonl::layout::JsonlCompression;
use dsh_core::session_persistence_jsonl::scan::scan_plain_log;
use serde_json::json;
use support::expect_error;
use support::p102::fixed_header;

const ROOT: &str = "/var/lib/dsh/sessions";

fn dir() -> PathBuf {
    PathBuf::from(ROOT).join("--dsh-workspace--").join("s-1")
}

fn dir_entries(names: &[&str]) -> Vec<PathBuf> {
    names.iter().map(|name| dir().join(name)).collect()
}

fn id() -> SessionId {
    SessionId::new("s-1").expect("session id")
}

/// 当前世代：目录里只有 `session.v4.jsonl` → `Current`，打开给路径。
fn the_current_generation_is_selected() {
    let entries = dir_entries(&["session.v4.jsonl", "session.lock"]);
    let selected = classify_generation(&dir(), &entries)
        .expect("classification")
        .expect("a generation");
    assert_eq!(selected.format_status, FormatStatus::Current);
    assert_eq!(selected.version, 4);
    assert_eq!(selected.compression, JsonlCompression::None);
    assert_eq!(selected.path, dir().join("session.v4.jsonl"));
    let opened = resolve_open_generation(&dir(), &entries, &id(), Path::new(ROOT))
        .expect("the current generation opens");
    assert_eq!(opened, selected);

    // 当前世代 + 历史世代：用当前世代（历史世代保留不动）。
    let mixed = dir_entries(&["session.v4.jsonl", "session.v3.jsonl", "session.jsonl"]);
    let selected = classify_generation(&dir(), &mixed)
        .expect("classification")
        .expect("a generation");
    assert_eq!(
        selected.version, 4,
        "same-suffix generations pick the highest"
    );
    assert_eq!(selected.format_status, FormatStatus::Current);
    assert_eq!(selected.path, dir().join("session.v4.jsonl"));

    // 同一后缀多个世代：取数值最高的（v3 压 v2 / v0）。
    let historical = dir_entries(&["session.jsonl", "session.v2.jsonl", "session.v3.jsonl"]);
    let selected = classify_generation(&dir(), &historical)
        .expect("classification")
        .expect("a generation");
    assert_eq!(selected.version, 3);
    assert_eq!(selected.format_status, FormatStatus::MigrationRequired);
}

/// 只有历史世代：`formatStatus = migration-required`；打开给 `format_unsupported` 并点明「迁移待另立」。
fn historical_generations_are_migration_required_and_refused_on_open() {
    for names in [
        vec!["session.v3.jsonl"],
        vec!["session.jsonl"],
        vec!["session.v2.jsonl.zstd"],
        vec!["session.v3.jsonl", "session.v3.jsonl.zstd"],
    ] {
        let entries = dir_entries(&names);
        let selected = classify_generation(&dir(), &entries)
            .expect("classification")
            .expect("a historical generation");
        assert_eq!(
            selected.format_status,
            FormatStatus::MigrationRequired,
            "{names:?} is historical"
        );
        assert!(selected.version < 4);
        let err = resolve_open_generation(&dir(), &entries, &id(), Path::new(ROOT))
            .expect_err("this card has no migration path");
        expect_error(
            &err,
            ErrorCode::FormatUnsupported,
            &[
                "migration is deferred to a separate card",
                "\u{8fc1}\u{79fb}\u{5f85}\u{53e6}\u{7acb}",
                "historical generation",
            ],
        );
    }
}

/// 世代 > 当前：`format_unsupported`（方向：升级），并且先于其它判断。
fn a_future_generation_is_refused_as_an_upgrade() {
    let entries = dir_entries(&["session.v5.jsonl"]);
    let err = classify_generation(&dir(), &entries).expect_err("v5 is newer");
    expect_error(
        &err,
        ErrorCode::FormatUnsupported,
        &[
            "generation v5 is newer than the current generation v4",
            "upgrade the harness",
            "session.v5.jsonl",
        ],
    );
    // 同时有 v5 与两个后缀的 v4：先按「> 当前」拒（§5.12 第 2 步在第 3 步之前）。
    let entries = dir_entries(&[
        "session.v5.jsonl",
        "session.v4.jsonl",
        "session.v4.jsonl.zstd",
    ]);
    let err = classify_generation(&dir(), &entries).expect_err("v5 wins the first refusal");
    expect_error(&err, ErrorCode::FormatUnsupported, &["generation v5"]);
    // 另一种后缀的 v5 也是前进方向。
    let entries = dir_entries(&["session.v4.jsonl", "session.v6.jsonl.zstd"]);
    let err = classify_generation(&dir(), &entries).expect_err("v6 is newer");
    expect_error(&err, ErrorCode::FormatUnsupported, &["generation v6"]);
}

/// 两种后缀都叫当前世代：`format_unsupported`，消息点名两个文件（§5.12 第 3 步）。
fn both_suffixes_naming_the_current_generation_are_refused() {
    let entries = dir_entries(&["session.v4.jsonl", "session.v4.jsonl.zstd"]);
    let err = classify_generation(&dir(), &entries).expect_err("two current artifacts");
    expect_error(
        &err,
        ErrorCode::FormatUnsupported,
        &[
            "both suffixes name the current generation v4",
            "session.v4.jsonl",
            "session.v4.jsonl.zstd",
            "at most one current-generation artifact",
        ],
    );
    let err = resolve_open_generation(&dir(), &entries, &id(), Path::new(ROOT))
        .expect_err("open refuses the same way");
    assert_eq!(err.code(), ErrorCode::FormatUnsupported);
}

/// 没有可识别的世代文件名：分类是 `None`，打开给 `persistence_not_found`（id + 根目录 + 规范文件名）。
fn no_recognisable_generation_is_not_found() {
    for names in [
        Vec::<&str>::new(),
        vec!["session.lock"],
        vec!["session.v4.jsonl.tmp", "session.v04.jsonl", "notes.txt"],
    ] {
        let entries = dir_entries(&names);
        assert_eq!(
            classify_generation(&dir(), &entries).expect("classification"),
            None,
            "{names:?} holds no canonical generation"
        );
        let err = resolve_open_generation(&dir(), &entries, &id(), Path::new(ROOT))
            .expect_err("nothing to open");
        expect_error(
            &err,
            ErrorCode::PersistenceNotFound,
            &[
                "session \"s-1\" not found",
                ROOT,
                "canonical generation file",
            ],
        );
    }
}

/// 文件名是 v4 但 header 的 `version` 不是 4：整份读回先给 `format_unsupported`（升级），不是损坏。
fn a_v4_filename_with_a_foreign_header_version_refuses_to_upgrade() {
    let header = fixed_header("s-1", Some("/dsh/workspace"), false);
    let mut line = support::p102::header_line(&header);
    line = line.replace("\"version\":4", "\"version\":7");
    let err = scan_plain_log(line.as_bytes(), &dir().join("session.v4.jsonl"))
        .expect_err("a foreign version is an upgrade refusal");
    expect_error(
        &err,
        ErrorCode::FormatUnsupported,
        &[
            "declares version 7",
            "upgrade the harness",
            "session.v4.jsonl",
        ],
    );
    let _ = json!({});
}

/// P102-B7 的具名用例（docs/parity-p1.md §9 的 P102 组编号）：逐条跑本文件的分项断言
/// （分项函数留着，红了能直接点名是哪一段）。
#[test]
fn p102_b7_format_and_generation_selection() {
    the_current_generation_is_selected();
    historical_generations_are_migration_required_and_refused_on_open();
    a_future_generation_is_refused_as_an_upgrade();
    both_suffixes_naming_the_current_generation_are_refused();
    no_recognisable_generation_is_not_found();
    a_v4_filename_with_a_foreign_header_version_refuses_to_upgrade();
}
