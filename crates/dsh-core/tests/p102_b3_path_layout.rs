//! P1-02 / T2 · P102-B3：路径布局（方案 §5.1）：`projectKey` / `encodeSegment` / 251 截断 / `_no-cwd`
//! 与两种后缀。三组向量（ASCII + 上游夹具 / 中文 / emoji）逐字比对。

mod support;

use std::path::{Path, PathBuf};

use dsh_core::error::ErrorCode;
use dsh_core::session::SessionId;
use dsh_core::session_persistence_jsonl::layout::{
    current_log_path, encode_segment, encode_segment_raw, generation_log_filename,
    generation_log_path, parse_generation_log_filename, project_dir, project_key, session_dir,
    JsonlCompression, MAX_PROJECT_KEY_LEN, NO_CWD_PROJECT_DIR,
};
use support::expect_error;

fn id(value: &str) -> SessionId {
    SessionId::new(value).expect("session id")
}

fn root() -> &'static Path {
    Path::new("/var/lib/dsh/sessions")
}

/// 第一组（ASCII + 上游夹具）：`/dsh/workspace` → `--dsh-workspace--`，`preview-showcase` 原样。
fn path_layout_ascii_and_upstream_vector() {
    assert_eq!(
        project_key("/dsh/workspace").expect("key"),
        "--dsh-workspace--"
    );
    assert_eq!(
        project_key("/home/dev/app").expect("key"),
        "--home-dev-app--"
    );
    assert_eq!(
        project_key("C:\\Users\\dev").expect("key"),
        "--C-Users-dev--"
    );
    assert_eq!(encode_segment(&id("preview-showcase")), "preview-showcase");
    assert_eq!(
        session_dir(root(), Some("/dsh/workspace"), &id("preview-showcase")).expect("dir"),
        PathBuf::from("/var/lib/dsh/sessions/--dsh-workspace--/preview-showcase")
    );
    assert_eq!(
        current_log_path(
            root(),
            Some("/dsh/workspace"),
            &id("preview-showcase"),
            JsonlCompression::None
        )
        .expect("path"),
        PathBuf::from("/var/lib/dsh/sessions/--dsh-workspace--/preview-showcase/session.v4.jsonl")
    );
    assert_eq!(
        current_log_path(
            root(),
            Some("/dsh/workspace"),
            &id("preview-showcase"),
            JsonlCompression::Zstd
        )
        .expect("path"),
        PathBuf::from(
            "/var/lib/dsh/sessions/--dsh-workspace--/preview-showcase/session.v4.jsonl.zstd"
        )
    );
    assert_eq!(
        generation_log_filename(0, JsonlCompression::None),
        "session.jsonl"
    );
    assert_eq!(
        generation_log_filename(3, JsonlCompression::None),
        "session.v3.jsonl"
    );
    assert_eq!(
        generation_log_filename(4, JsonlCompression::None),
        "session.v4.jsonl"
    );
    assert_eq!(
        generation_log_filename(4, JsonlCompression::Zstd),
        "session.v4.jsonl.zstd"
    );
    assert_eq!(
        generation_log_path(
            root(),
            Some("/dsh/workspace"),
            &id("preview-showcase"),
            3,
            JsonlCompression::None
        )
        .expect("path"),
        PathBuf::from("/var/lib/dsh/sessions/--dsh-workspace--/preview-showcase/session.v3.jsonl")
    );
    assert_eq!(
        generation_log_path(
            root(),
            Some("/dsh/workspace"),
            &id("preview-showcase"),
            4,
            JsonlCompression::Zstd
        )
        .expect("path"),
        PathBuf::from(
            "/var/lib/dsh/sessions/--dsh-workspace--/preview-showcase/session.v4.jsonl.zstd"
        )
    );
}

/// 第二组（中文）：cwd / id 里的非安全码元按 UTF-16 码元 `~XXXX` 转义（大写、至少 4 位）。
fn path_layout_chinese_vector() {
    assert_eq!(
        project_key("/home/用户/项目").expect("key"),
        "--home-~7528~6237-~9879~76EE--"
    );
    assert_eq!(encode_segment(&id("会话-1")), "~4F1A~8BDD-1");
    assert_eq!(
        session_dir(root(), Some("/home/用户/项目"), &id("会话-1")).expect("dir"),
        PathBuf::from("/var/lib/dsh/sessions/--home-~7528~6237-~9879~76EE--/~4F1A~8BDD-1")
    );
    assert_eq!(
        current_log_path(
            root(),
            Some("/home/用户/项目"),
            &id("会话-1"),
            JsonlCompression::None
        )
        .expect("path"),
        PathBuf::from(
            "/var/lib/dsh/sessions/--home-~7528~6237-~9879~76EE--/~4F1A~8BDD-1/session.v4.jsonl"
        )
    );
}

/// 第三组（emoji）：非 BMP 字符拆成两个 UTF-16 代理码元，各写一个 `~XXXX`（与 JS 的 `charCodeAt` 同口径）。
fn path_layout_emoji_vector() {
    assert_eq!(
        project_key("/tmp/\u{1F680}").expect("key"),
        "--tmp-~D83D~DE80--"
    );
    assert_eq!(
        encode_segment(&id("session-\u{1F600}")),
        "session-~D83D~DE00"
    );
    assert_eq!(
        current_log_path(
            root(),
            Some("/tmp/\u{1F680}"),
            &id("session-\u{1F600}"),
            JsonlCompression::None
        )
        .expect("path"),
        PathBuf::from(
            "/var/lib/dsh/sessions/--tmp-~D83D~DE80--/session-~D83D~DE00/session.v4.jsonl"
        )
    );
}

/// `_no-cwd`（`header.cwd` 缺省）与 `encodeSegment` 的 `~` / `.` / `..` / 分隔符特例。
fn path_layout_no_cwd_and_segment_special_cases() {
    assert_eq!(
        project_dir(root(), None).expect("dir"),
        PathBuf::from("/var/lib/dsh/sessions").join(NO_CWD_PROJECT_DIR)
    );
    assert_eq!(
        current_log_path(
            root(),
            None,
            &id("preview-showcase"),
            JsonlCompression::None
        )
        .expect("path"),
        PathBuf::from("/var/lib/dsh/sessions/_no-cwd/preview-showcase/session.v4.jsonl")
    );
    assert_eq!(
        current_log_path(
            root(),
            None,
            &id("preview-showcase"),
            JsonlCompression::Zstd
        )
        .expect("path"),
        PathBuf::from("/var/lib/dsh/sessions/_no-cwd/preview-showcase/session.v4.jsonl.zstd")
    );
    assert_eq!(encode_segment(&id(".")), "~002E");
    assert_eq!(encode_segment(&id("..")), "~002E~002E");
    assert_eq!(encode_segment(&id("~")), "~007E");
    assert_eq!(encode_segment(&id("a/b")), "a~002Fb");
    assert_eq!(encode_segment(&id("a b")), "a~0020b");
    assert_eq!(encode_segment(&id("../escape")), "..~002Fescape");
    let err = encode_segment_raw("").expect_err("an empty segment is refused");
    expect_error(&err, ErrorCode::HeaderInvalid, &["empty path segment"]);
}

/// `projectKey` 的边界：分隔符连续段压一个 `-`、去开头 `-`、空成 `root`、251 截断、空 cwd 是错。
fn path_layout_project_key_edges() {
    assert_eq!(project_key("///a//b").expect("key"), "--a-b--");
    assert_eq!(project_key("/").expect("key"), "--root--");
    assert_eq!(project_key(":::").expect("key"), "--root--");
    assert_eq!(project_key("~").expect("key"), "--~007E--");
    let long = format!("/{}", "a".repeat(300));
    let key = project_key(&long).expect("key");
    assert_eq!(
        key,
        format!("--{}--", "a".repeat(MAX_PROJECT_KEY_LEN)),
        "the slug is truncated to 251 code units and stays wrapped in --"
    );
    let long_user = format!("/{}", "用".repeat(120));
    let key = project_key(&long_user).expect("key");
    assert_eq!(
        key.len(),
        MAX_PROJECT_KEY_LEN + 4,
        "escaped code units are truncated by the same 251 limit"
    );
    let err = project_key("").expect_err("an empty cwd is refused");
    expect_error(&err, ErrorCode::HeaderInvalid, &["empty project path"]);
}

/// 规范世代文件名的解析：v0 无 `.v` 段、vN 无前导零 / 大写 / `.v0`；后缀必须与配置一致。
fn generation_file_names_parse_only_canonical_names() {
    assert_eq!(
        parse_generation_log_filename("session.jsonl", JsonlCompression::None),
        Some(0)
    );
    assert_eq!(
        parse_generation_log_filename("session.v1.jsonl", JsonlCompression::None),
        Some(1)
    );
    assert_eq!(
        parse_generation_log_filename("session.v4.jsonl", JsonlCompression::None),
        Some(4)
    );
    assert_eq!(
        parse_generation_log_filename("session.v4.jsonl.zstd", JsonlCompression::Zstd),
        Some(4)
    );
    assert_eq!(
        parse_generation_log_filename("session.v4.jsonl", JsonlCompression::Zstd),
        None,
        "the zstd view does not accept the plain suffix"
    );
    assert_eq!(
        parse_generation_log_filename("session.v4.jsonl.zstd", JsonlCompression::None),
        None,
        "the plain view does not accept the zstd suffix"
    );
    for name in [
        "session.v0.jsonl",
        "session.v04.jsonl",
        "session.V4.jsonl",
        "session.v4.jsonl.tmp",
        "session.v4.jsonl.zstd.tmp",
        "session.lock",
        "session.v.jsonl",
        "session.v-1.jsonl",
    ] {
        assert_eq!(
            parse_generation_log_filename(name, JsonlCompression::None),
            None,
            "{name} is not a canonical generation name"
        );
    }
    assert_eq!(
        parse_generation_log_filename("session.v4.jsonl.zstd.tmp", JsonlCompression::Zstd),
        None
    );
}

/// P102-B3 的具名用例（docs/parity-p1.md §9 的 P102 组编号）：逐条跑本文件的分项断言
/// （分项函数留着，红了能直接点名是哪一段）。
#[test]
fn p102_b3_path_layout() {
    path_layout_ascii_and_upstream_vector();
    path_layout_chinese_vector();
    path_layout_emoji_vector();
    path_layout_no_cwd_and_segment_special_cases();
    path_layout_project_key_edges();
    generation_file_names_parse_only_canonical_names();
}
