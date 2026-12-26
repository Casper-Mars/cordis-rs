//! P1-02 / T2 · P102-B7：版本 / 编码 / 世代的拒绝顺序与 `formatStatus`（方案 §5.8 / §5.12 第 1–5 步）。
//!
//! 顺序（R2 起与上游 `e018ed8` 的 `resolveGenerationInDirectory` 同口径）：目录里有**另一个物理编码**的
//! **任一**规范世代 → `format_unsupported`（点名那个文件；「两种后缀都叫当前世代」是这一步的特例）→
//! 配置的编码里取最高 → 最高 > 4 拒（升级）→ 最高 < 4 走迁移（`formatStatus = migration-required`，本卡
//! **照拒**：消息点明「迁移待另立」）→ 无世代 → 找不到 → header 的 `version` ≠ 4 拒（先于结构校验）。
//! `stat` / `list` / 读打开共用 `classify_generation` 这一处（不各写一份）。

mod support;

use std::path::{Path, PathBuf};

use dsh_core::error::ErrorCode;
use dsh_core::session::SessionId;
use dsh_core::session_persistence::{
    FormatStatus as SeamFormatStatus, SessionAccess, SessionPersistence,
    SessionPersistenceOpenOptions,
};
use dsh_core::session_persistence_jsonl::generation::{
    classify_generation, resolve_open_generation, FormatStatus,
};
use dsh_core::session_persistence_jsonl::layout::JsonlCompression;
use dsh_core::session_persistence_jsonl::scan::scan_plain_log;
use dsh_core::session_persistence_jsonl::{JsonlConfig, JsonlSessionPersistence};
use support::expect_error;
use support::p102::fixed_header;
use support::runtime::block_on;

const ROOT: &str = "/var/lib/dsh/sessions";
/// 不压缩档（`.jsonl`）。
const PLAIN: JsonlCompression = JsonlCompression::None;
/// zstd 档（`.jsonl.zstd`）。
const ZSTD: JsonlCompression = JsonlCompression::Zstd;

fn dir() -> PathBuf {
    PathBuf::from(ROOT).join("--dsh-workspace--").join("s-1")
}

fn dir_entries(names: &[&str]) -> Vec<PathBuf> {
    names.iter().map(|name| dir().join(name)).collect()
}

fn id() -> SessionId {
    SessionId::new("s-1").expect("session id")
}

/// 干净目录（配置与盘上编码一致）：当前世代选出来，打开给同一份选择。
fn the_current_generation_is_selected() {
    let entries = dir_entries(&["session.v4.jsonl", "session.lock"]);
    let selected = classify_generation(&dir(), &entries, PLAIN)
        .expect("classification")
        .expect("a generation");
    assert_eq!(selected.format_status, FormatStatus::Current);
    assert_eq!(selected.version, 4);
    assert_eq!(selected.compression, JsonlCompression::None);
    assert_eq!(selected.path, dir().join("session.v4.jsonl"));
    let opened = resolve_open_generation(&dir(), &entries, &id(), Path::new(ROOT), PLAIN)
        .expect("the current generation opens");
    assert_eq!(opened, selected);

    // 配置 zstd 的干净目录：同一个分类，选中的是 zstd 那个文件。
    let zstd_entries = dir_entries(&["session.v4.jsonl.zstd", "session.lock"]);
    let selected = classify_generation(&dir(), &zstd_entries, ZSTD)
        .expect("classification")
        .expect("a generation");
    assert_eq!(selected.format_status, FormatStatus::Current);
    assert_eq!(selected.version, 4);
    assert_eq!(selected.compression, JsonlCompression::Zstd);
    assert_eq!(selected.path, dir().join("session.v4.jsonl.zstd"));

    // 当前世代 + 历史世代（**同一编码**）：用当前世代（历史世代保留不动）。
    let mixed = dir_entries(&["session.v4.jsonl", "session.v3.jsonl", "session.jsonl"]);
    let selected = classify_generation(&dir(), &mixed, PLAIN)
        .expect("classification")
        .expect("a generation");
    assert_eq!(
        selected.version, 4,
        "same-encoding generations pick the highest"
    );
    assert_eq!(selected.format_status, FormatStatus::Current);
    assert_eq!(selected.path, dir().join("session.v4.jsonl"));

    // 同一编码多个世代：取数值最高的（v3 压 v2 / v0）。
    let historical = dir_entries(&["session.jsonl", "session.v2.jsonl", "session.v3.jsonl"]);
    let selected = classify_generation(&dir(), &historical, PLAIN)
        .expect("classification")
        .expect("a generation");
    assert_eq!(selected.version, 3);
    assert_eq!(selected.format_status, FormatStatus::MigrationRequired);
}

/// 只有历史世代（同一编码）：`formatStatus = migration-required`；打开给 `format_unsupported` 并点明「迁移待另立」。
fn historical_generations_are_migration_required_and_refused_on_open() {
    for (compression, names) in [
        (PLAIN, vec!["session.v3.jsonl"]),
        (PLAIN, vec!["session.jsonl"]),
        (ZSTD, vec!["session.v2.jsonl.zstd"]),
        (ZSTD, vec!["session.v3.jsonl.zstd", "session.v0.jsonl.zstd"]),
    ] {
        let entries = dir_entries(&names);
        let selected = classify_generation(&dir(), &entries, compression)
            .expect("classification")
            .expect("a historical generation");
        assert_eq!(
            selected.format_status,
            FormatStatus::MigrationRequired,
            "{names:?} is historical"
        );
        assert!(selected.version < 4);
        let err = resolve_open_generation(&dir(), &entries, &id(), Path::new(ROOT), compression)
            .expect_err("this card has no migration path");
        expect_error(
            &err,
            ErrorCode::FormatUnsupported,
            &[
                "migration is deferred to a separate card",
                "迁移待另立",
                "historical generation",
            ],
        );
    }
}

/// 另一个物理编码里有**任一**规范世代（当前 / 历史都算）→ `format_unsupported`，消息点名那个文件。
///
/// 与上游 `resolveGenerationInDirectory` 同口径：「先判 opposite 的任一世代，再在配置的编码里取最高」。
/// 「两种后缀都叫当前世代」是这一步的特例（不是单独一条规则）。
fn an_opposite_encoding_generation_is_refused() {
    // 1) opposite 的**当前**世代（配置 zstd / 盘上只有不压缩档的 v4）。
    let entries = dir_entries(&["session.v4.jsonl"]);
    let err = classify_generation(&dir(), &entries, ZSTD).expect_err("the opposite v4 is refused");
    expect_error(
        &err,
        ErrorCode::FormatUnsupported,
        &[
            "other physical encoding",
            "configured for .jsonl.zstd",
            "session.v4.jsonl",
            "only one physical encoding",
            "remove or move the other file",
        ],
    );
    // 反向（配置不压缩档 / 盘上只有 zstd 的 v4）。
    let entries = dir_entries(&["session.v4.jsonl.zstd"]);
    let err = classify_generation(&dir(), &entries, PLAIN).expect_err("the opposite v4 is refused");
    expect_error(
        &err,
        ErrorCode::FormatUnsupported,
        &[
            "other physical encoding",
            "configured for .jsonl",
            "session.v4.jsonl.zstd",
            "only one physical encoding",
        ],
    );

    // 2) opposite 的**历史**世代（v3）：旧口径会照开（合并取最高 / 只看 opposite 的 v4），R2 起照拒。
    let entries = dir_entries(&["session.v3.jsonl"]);
    let err =
        classify_generation(&dir(), &entries, ZSTD).expect_err("the opposite v3 is refused too");
    expect_error(
        &err,
        ErrorCode::FormatUnsupported,
        &[
            "generation v3",
            "other physical encoding",
            "session.v3.jsonl",
            "only one physical encoding",
        ],
    );
    let entries = dir_entries(&["session.v3.jsonl.zstd"]);
    let err =
        classify_generation(&dir(), &entries, PLAIN).expect_err("the opposite v3 is refused too");
    expect_error(
        &err,
        ErrorCode::FormatUnsupported,
        &[
            "generation v3",
            "other physical encoding",
            "session.v3.jsonl.zstd",
        ],
    );
    // 配置的编码里当前世代齐全、另一个编码只留了历史世代 → 照样拒（点名的就是那个历史文件）。
    let entries = dir_entries(&["session.v4.jsonl", "session.v3.jsonl.zstd"]);
    let err = classify_generation(&dir(), &entries, PLAIN)
        .expect_err("a leftover opposite historical generation is refused");
    expect_error(
        &err,
        ErrorCode::FormatUnsupported,
        &[
            "generation v3",
            "session.v3.jsonl.zstd",
            "only one physical encoding",
        ],
    );

    // 3) 两种后缀都叫当前世代：上面的特例 —— 点名的那个就是「另一个编码」的文件。
    let entries = dir_entries(&["session.v4.jsonl", "session.v4.jsonl.zstd"]);
    let err = classify_generation(&dir(), &entries, ZSTD).expect_err("two current artifacts");
    expect_error(
        &err,
        ErrorCode::FormatUnsupported,
        &[
            "generation v4",
            "other physical encoding",
            "session.v4.jsonl",
            "only one physical encoding",
        ],
    );
    assert!(
        !err.message().contains("session.v4.jsonl.zstd"),
        "the refusal names the opposite artifact, not the configured one: {}",
        err.message()
    );
    let err = classify_generation(&dir(), &entries, PLAIN).expect_err("two current artifacts");
    expect_error(
        &err,
        ErrorCode::FormatUnsupported,
        &["generation v4", "session.v4.jsonl.zstd"],
    );
    assert!(
        !err.message().contains("session.v4.jsonl\""),
        "the refusal names the opposite artifact, not the configured one: {}",
        err.message()
    );
    // 打开路径共用同一个判定（同一码、同一句）。
    let err = resolve_open_generation(&dir(), &entries, &id(), Path::new(ROOT), ZSTD)
        .expect_err("open refuses the same way");
    assert_eq!(err.code(), ErrorCode::FormatUnsupported);
    assert!(err.message().contains("only one physical encoding"));
}

/// 世代 > 当前：`format_unsupported`（方向：升级）。
///
/// 另一个编码的世代先撞「opposite 任一世代」那一支（§5.12 第 1 步在第 3 步之前）——与 TS 同序。
fn a_future_generation_is_refused_as_an_upgrade() {
    let entries = dir_entries(&["session.v5.jsonl"]);
    let err = classify_generation(&dir(), &entries, PLAIN).expect_err("v5 is newer");
    expect_error(
        &err,
        ErrorCode::FormatUnsupported,
        &[
            "generation v5 is newer than the current generation v4",
            "upgrade the harness",
            "session.v5.jsonl",
        ],
    );
    // 配置的编码是 zstd、盘上只有 zstd 的 v6：同一支（前进方向）。
    let entries = dir_entries(&["session.v6.jsonl.zstd"]);
    let err = classify_generation(&dir(), &entries, ZSTD).expect_err("v6 is newer");
    expect_error(
        &err,
        ErrorCode::FormatUnsupported,
        &[
            "generation v6 is newer than the current generation v4",
            "upgrade the harness",
        ],
    );
    // 另一个编码的 v5：先撞 opposite 那一支（点名的就是那个 v5 文件）。
    let entries = dir_entries(&["session.v4.jsonl", "session.v5.jsonl.zstd"]);
    let err =
        classify_generation(&dir(), &entries, PLAIN).expect_err("the opposite v5 comes first");
    expect_error(
        &err,
        ErrorCode::FormatUnsupported,
        &[
            "generation v5",
            "other physical encoding",
            "session.v5.jsonl.zstd",
        ],
    );
}

/// 没有可识别的世代文件名（两种编码都没有）：分类是 `None`，打开给 `persistence_not_found`。
fn no_recognisable_generation_is_not_found() {
    for names in [
        Vec::<&str>::new(),
        vec!["session.lock"],
        vec!["session.v4.jsonl.tmp", "session.v04.jsonl", "notes.txt"],
    ] {
        let entries = dir_entries(&names);
        for compression in [PLAIN, ZSTD] {
            assert_eq!(
                classify_generation(&dir(), &entries, compression).expect("classification"),
                None,
                "{names:?} holds no canonical generation"
            );
            let err =
                resolve_open_generation(&dir(), &entries, &id(), Path::new(ROOT), compression)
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
}

/// `stat` / `list` / 读打开同口径：同一个混合编码目录，三者都在世代分类这一步拒（点名那个文件）；
/// 配置与盘上编码一致的干净目录，三者都正常。
///
/// 每条拒绝断言里**只有一个**会被拒的会话目录（不同情形各给一个根）：`list` 撞到哪个被拒目录报哪个，
/// 多个候选时由 `read_dir` 的顺序决定，不承诺、断言也不依赖它。
fn stat_and_list_share_the_same_opposite_encoding_refusal() {
    let root = support::jsonl::temp_root("b7-opposite-stat-list");
    let header = fixed_header("s-b7", Some("/dsh/workspace"), false);
    let events = vec![support::user_event(0, "m-0", "hello")];
    let plain_path = support::jsonl::write_stored_session(&root, &header, &events, PLAIN);

    // 配置 zstd、盘上只有不压缩档的 v4：stat / list / open 都在 classify_generation 上拒。
    let zstd_backend = JsonlSessionPersistence::new(JsonlConfig::new(&root).with_compression(ZSTD));
    let fragments = [
        "other physical encoding",
        "only one physical encoding",
        "session.v4.jsonl",
    ];
    let err = block_on(zstd_backend.stat(&header.id, None)).expect_err("stat refuses");
    expect_error(&err, ErrorCode::FormatUnsupported, &fragments);
    let err = block_on(zstd_backend.list(None)).expect_err("list refuses the same way");
    expect_error(&err, ErrorCode::FormatUnsupported, &fragments);
    let err = match block_on(zstd_backend.open(
        &header.id,
        SessionAccess::Read,
        SessionPersistenceOpenOptions::default(),
    )) {
        Ok(_) => panic!("open refuses the same way"),
        Err(error) => error,
    };
    expect_error(&err, ErrorCode::FormatUnsupported, &fragments);
    drop(zstd_backend);

    // 历史世代在另一个编码里：stat / list 也拒（不是跳过、不是 migration-required）。
    //
    // 单独一个根（根里只有这一个会话目录）：`list` 报的是它**先碰到**的那个被拒目录，多个被拒目录时
    // 点哪个由 `read_dir` 的顺序决定（surface.rs 明文「调用方不得依赖顺序」），所以断言只在单目录上
    // 点名文件 —— 同一个根里同时放「opposite 当前世代」与「opposite 历史世代」两个目录时，overlayfs 与
    // tmpfs 给的消息不一定相同。单目录下 stat / list 两条的点名与顺序无关。
    let v3_root = support::jsonl::temp_root("b7-opposite-v3-stat-list");
    support::jsonl::write_raw(
        &v3_root,
        "s-b7-v3",
        Some("/dsh/workspace"),
        "session.v3.jsonl",
        b"{}",
    );
    let v3_backend =
        JsonlSessionPersistence::new(JsonlConfig::new(&v3_root).with_compression(ZSTD));
    let v3_id = SessionId::new("s-b7-v3").expect("session id");
    let v3_fragments = [
        "generation v3",
        "other physical encoding",
        "only one physical encoding",
        "session.v3.jsonl",
    ];
    let err = block_on(v3_backend.stat(&v3_id, None)).expect_err("stat refuses the opposite v3");
    expect_error(&err, ErrorCode::FormatUnsupported, &v3_fragments);
    let err = block_on(v3_backend.list(None)).expect_err("list refuses the opposite v3");
    expect_error(&err, ErrorCode::FormatUnsupported, &v3_fragments);
    drop(v3_backend);
    std::fs::remove_dir_all(&v3_root).expect("clean the v3 temp root");

    // 配置与盘上编码一致 → stat / list / open 都正常（干净目录正例）。
    let plain_backend =
        JsonlSessionPersistence::new(JsonlConfig::new(&root).with_compression(PLAIN));
    let snapshot = block_on(plain_backend.stat(&header.id, None))
        .expect("stat ok")
        .expect("the stored session");
    assert_eq!(snapshot.format_status, Some(SeamFormatStatus::Current));
    assert_eq!(
        snapshot.location.expect("location").path,
        plain_path.display().to_string()
    );
    let listed = block_on(plain_backend.list(None)).expect("list ok");
    let ids: Vec<String> = listed
        .iter()
        .map(|snapshot| snapshot.header.id.as_str().to_string())
        .collect();
    assert_eq!(ids, vec!["s-b7".to_string()], "the clean directory lists");
    let handle = block_on(plain_backend.open(
        &header.id,
        SessionAccess::Read,
        SessionPersistenceOpenOptions::default(),
    ))
    .expect("open ok");
    block_on(handle.close()).expect("close");
    drop(plain_backend);

    std::fs::remove_dir_all(&root).expect("clean the temp root");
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
}

/// P102-B7 的具名用例（docs/parity-p1.md §9 的 P102 组编号）：逐条跑本文件的分项断言
/// （分项函数留着，红了能直接点名是哪一段）。
#[test]
fn p102_b7_format_and_generation_selection() {
    the_current_generation_is_selected();
    historical_generations_are_migration_required_and_refused_on_open();
    an_opposite_encoding_generation_is_refused();
    a_future_generation_is_refused_as_an_upgrade();
    no_recognisable_generation_is_not_found();
    stat_and_list_share_the_same_opposite_encoding_refusal();
    a_v4_filename_with_a_foreign_header_version_refuses_to_upgrade();
}
