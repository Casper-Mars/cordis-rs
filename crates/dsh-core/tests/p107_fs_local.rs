//! P1-07 / T2 的 27 条具名用例（`docs/parity-p1.md` §9.7 的 **P107-B7…B27**（21 条）+ **P107-B63…B68**（6 条）；
//! 用例名逐字）。
//!
//! | 用例 | 账本行 | 判据 |
//! |---|---|---|
//! | [`p107_b7_resolve_identity`] | P107-B7 | 别名同一身份键、display 保留 `..` 拼写、空路径拒、父段非目录拒 |
//! | [`p107_b8_resolve_missing_suffix`] | P107-B8 | 缺失身份 = 最近存在祖先 realpath + 缺失后缀；`..` 跨缺失目录拒 |
//! | [`p107_b9_expand_home_and_cwd`] | P107-B9 | `~` / `~/` 展开，`~user` 与后段 `~` 不展开；显式 `cwd` 优先于配置 `cwd` |
//! | [`p107_b10_process_path_contains_url`] | P107-B10 | `process_path` = key；`file_url` 前缀与百分号编码；`contains` 父子 / 自身 / 兄弟 / 反向 |
//! | [`p107_b11_stat_lstat`] | P107-B11 | `stat` 跟链（三值）、`lstat` 不跟末段链（能报 `Symlink`）；缺失都 `None` |
//! | [`p107_b12_read_text_rules`] | P107-B12 | 前 8192 字节 NUL 采样、非法 UTF-8、剥首个 BOM、非普通文件 |
//! | [`p107_b13_stream_text_rules`] | P107-B13 | 跨块 UTF-8 carry（中文 / emoji 边界）、跨块 NUL 采样只前 8192、末块截断报错、只首块剥 BOM |
//! | [`p107_b14_read_bytes_bound`] | P107-B14 | 恰好上界通过 / 上界 +1 拒；多读 1 字节检测增长 |
//! | [`p107_b15_read_byte_range`] | P107-B15 | 三段窗口 + 越尾短读 / 空 + 零长 |
//! | [`p107_b16_list_dir`] | P107-B16 | UTF-8 字节序名序；消失 / 悬空子项 type `other` 无 version / size；非目录 / 缺失两条码 |
//! | [`p107_b17_write_guards`] | P107-B17 | createIfAbsent 撞已有 / replaceIfVersion 缺失 / 版本不符 / 非普通文件 / 无守卫放行 |
//! | [`p107_b18_atomic_publish`] | P107-B18 | 旧权限位保持（`0o640`）、目录不留 staging、新建 `0600`、缺目录递归建 |
//! | [`p107_b19_create_if_absent_link`] | P107-B19 | createIfAbsent 正常创建 + 撞已有 / 目标非普通文件（text 与 bytes 两路） |
//! | [`p107_b20_write_outcome`] | P107-B20 | create / update、`before` / `after` LF 归一、basis 独占上界、二进制 / 非法 UTF-8 ⇒ `None` |
//! | [`p107_b21_write_bytes`] | P107-B21 | 含 NUL / CRLF 的字节原样落盘；结果只报 operation + version |
//! | [`p107_b22_edit_rules`] | P107-B22 | 守卫先于匹配；空 `old_string` / 0 命中 / 多命中；`replace_all` |
//! | [`p107_b23_edit_line_endings`] | P107-B23 | CRLF 与 LF 两侧；CRLF 采样 = 前 4096 个 **UTF-16 码元**（é 与 emoji 两条边界证据） |
//! | [`p107_b24_version_token`] | P107-B24 | 令牌形状 `dev:ino:size:mtime_ns:ctime_ns`；未改相等（stat / lstat 同源）；写后变化 |
//! | [`p107_b25_cancel_checkpoints`] | P107-B25 | 各方法预置取消 ⇒ `FS_ABORTED` + `<verb> aborted`、目标未改；提交后取消不回退 |
//! | [`p107_b26_fs_local_config`] | P107-B26 | 三份合法 + 三份非法（0 / 负 / 超上限）+ 类型错；插件加载失败 / 服务 provide；+ I3 / I17 源码断言 |
//! | [`p107_b27_write_failure_codes`] | P107-B27 | `EACCES` / `EPERM` ⇒ `FS_PERMISSION_DENIED`、其它 errno ⇒ `FS_IO_ERROR`、`FS_*` 原样透传 |
//! | [`p107_b63_delete_guards`] | P107-B63 | 版本不符 / 缺失 ⇒ `FS_STALE_VERSION`、目录 ⇒ `FS_NOT_REGULAR_FILE`、`before` 归一 / 二进制 / 超界 |
//! | [`p107_b64_delete_failure_and_cancel`] | P107-B64 | 预置取消（移除前，文件仍在）+ 真实删除失败（`/proc/version` 的 unlink 恒 EPERM） |
//! | [`p107_b65_move_guards`] | P107-B65 | 同靶 + 源三条 + 目标两条；两侧都未改 |
//! | [`p107_b66_move_publish_then_remove`] | P107-B66 | 正常移动（权限位与行尾随源）+ 删源失败仍 `Ok`（目标已发布、源仍在）+ 提交点取消 |
//! | [`p107_b67_move_outcome`] | P107-B67 | 四组字段 + 带 hunks 的移动 + 移到已有目标（update）+ hunks 失配两侧不动 |
//! | [`p107_b68_patch_text`] | P107-B68 | 成功 / 版本不符 / 失配（`(context)` 与 `(oldLines)`）/ 预置取消 / CRLF 写回 |
//!
//! ## 判法口径（方案 §9.5）
//!
//! **码稳定 + 关键片段**（不整句比文案）；版本令牌只断言形状（`^\d+:\d+:\d+:\d+:\d+$`，手写判，不引正则依赖）；
//! 路径断言用 `TmpDir` 拼，不硬写根。
//!
//! ## 平台依赖（CI 是 ubuntu-latest，容器是 Linux）
//!
//! B27 的「其它 errno ⇒ `FS_IO_ERROR`」一例用 **ENAMETOOLONG**：250 字符的目标基名本身合法（resolve / 守卫
//! 都能过），而 staging 目录名 `.<basename>.<counter>.<nonce>.tmpdir` 必超 `NAME_MAX` 255 ⇒ 建 staging 得
//! E36 ⇒ `write_failure` 归 `FS_IO_ERROR` + 原错片段。**root 与非 root 同码同消息**（不依赖 uid、不依赖
//! `/sys` 的挂载点权限 —— 那里 root 得 `EROFS`、非 root 的 CI runner 得 `EACCES`，换 uid 就翻）。
//!
//! 容器里跑的是 root（`CAP_DAC_OVERRIDE`），`chmod 0555` 拦不住写 / 删 ⇒ 另需「真实 errno」的三处
//! （B14 的增长检测、B64 删除失败、B66 删源失败）用 Linux 的 `/proc/version`（普通文件、stat size 恒 0、
//! unlink 恒 `EPERM`，root 与非 root 都是 `EPERM`）。它**只读 / 只被尝试 unlink**，不会真的改到那份伪文件。
//! 环境里没有 `/proc/version` 时 B14 的增长一段跳过（该段在 ubuntu / Linux 容器里恒在）；B64 / B66 依赖它，
//! 找不到就显式 panic（不静默变绿）。

mod support;

use std::fs as stdfs;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use cordis_core::{Context, ErrorCode as KernelErrorCode, Plugin};
use dsh_core::cancel::{CancelReason, CancelToken};
use dsh_core::fs::{
    FileSystem, FsEditRequest, FsErrorCode, FsFault, FsKind, FsPathKind, FsTarget, FsTargetKey,
    FsVersion, FsWriteIntent, MoveOptions, WriteOperation, FS,
};
use dsh_core::fs_local::{
    display_path, expand_home, home_dir, publish::write_failure, resolve_target, FsLocalPlugin,
    LocalFileSystem, LocalFileSystemConfig, DEFAULT_DIFF_BASIS_MAX_BYTES, ERR_DIFF_BASIS_MAX_BYTES,
    PLUGIN_NAME,
};
use dsh_core::fs_patch::PatchHunk;
use serde_json::json;
use support::fs_tmp::TmpDir;
use support::runtime::block_on;

/// 缺省的 diff basis 上界（配置缺省：10 MiB）。
const DEFAULT_BOUND: u64 = 10 * 1024 * 1024;

/// 以 `root` 为 cwd 的本地后端（指定 diff basis 上界）。
fn local_with(root: &TmpDir, diff_basis_max_bytes: u64) -> LocalFileSystem {
    LocalFileSystem::new(LocalFileSystemConfig {
        cwd: root_str(root),
        diff_basis_max_bytes,
    })
    .expect("a valid local backend")
}

/// 以 `root` 为 cwd、缺省上界的本地后端。
fn local_at(root: &TmpDir) -> LocalFileSystem {
    local_with(root, DEFAULT_BOUND)
}

/// 临时根的字符串拼写。
fn root_str(root: &TmpDir) -> String {
    root.root().to_string_lossy().into_owned()
}

/// 解析一条目标（配置 cwd 下）。
fn resolved(fs: &LocalFileSystem, path: &str) -> FsTarget {
    fs.resolve(path, None, None).expect("resolve a target")
}

/// 一次失败（否则 panic）。
fn fault<T: std::fmt::Debug>(result: Result<T, FsFault>) -> FsFault {
    result.expect_err("expected a failure")
}

/// 断言码 + 消息片段（每个片段都必须出现）。
fn expect_code(err: &FsFault, code: FsErrorCode, fragments: &[&str]) {
    assert_eq!(err.code, code, "wrong error code for: {err}");
    for fragment in fragments {
        assert!(
            err.message.contains(fragment),
            "error message {:?} must contain {:?}",
            err.message,
            fragment
        );
    }
}

/// 版本令牌形状：`dev:ino:size:mtime_ns:ctime_ns`（五段十进制整数；手写判，不引正则）。
fn assert_version_shape(version: &str) {
    let parts: Vec<&str> = version.split(':').collect();
    assert_eq!(
        parts.len(),
        5,
        "version {version:?} must have 5 colon parts"
    );
    for part in parts {
        assert!(
            !part.is_empty() && part.chars().all(|ch| ch.is_ascii_digit()),
            "version {version:?} has a non-numeric part {part:?}"
        );
    }
}

/// 一条已触发的取消令牌。
fn cancelled() -> CancelToken {
    let token = CancelToken::new();
    token.cancel(CancelReason::Caller);
    token
}

/// 一条编辑请求。
fn edit(old: &str, new: &str, replace_all: bool) -> FsEditRequest {
    FsEditRequest {
        old_string: old.to_string(),
        new_string: new.to_string(),
        replace_all,
    }
}

/// 一条补丁块（行号 2，供 `hunk at patch line 2` 断言）。
fn hunk(context: Option<&str>, old_lines: &[&str], new_lines: &[&str]) -> PatchHunk {
    PatchHunk {
        line_number: 2,
        context: context.map(str::to_string),
        old_lines: old_lines.iter().map(|line| line.to_string()).collect(),
        new_lines: new_lines.iter().map(|line| line.to_string()).collect(),
        is_end_of_file: false,
    }
}

// ---- P107-B7…B10：目标解析 ----

#[test]
fn p107_b7_resolve_identity() {
    let tmp = TmpDir::new("b7");
    let fs = local_at(&tmp);
    tmp.write_text("a.txt", "hello");
    tmp.mkdir("sub");

    // 两条别名同一身份键：原拼写 + 经 `sub/..` 的物理遍历；display 保留 `..` 拼写。
    let plain = resolved(&fs, "a.txt");
    let alias = resolved(&fs, "sub/../a.txt");
    assert_eq!(
        plain.target_key, alias.target_key,
        "aliases must share the realpath identity"
    );
    let real = stdfs::canonicalize(tmp.path("a.txt")).expect("realpath a.txt");
    assert_eq!(
        plain.target_key,
        FsTargetKey::new(real.to_string_lossy().into_owned()),
        "the key is the realpath identity"
    );
    assert_eq!(plain.display_path, tmp.display("a.txt"));
    assert!(
        alias.display_path.ends_with("sub/../a.txt"),
        "display keeps the physical .. spelling: {}",
        alias.display_path
    );
    assert_eq!(
        alias.display_path,
        display_path(&root_str(&tmp), "sub/../a.txt"),
        "display_path is the absolute spelling with .. kept"
    );

    // 空路径拒：FS_NOT_FOUND + 消息。
    let err = fault(fs.resolve("   ", None, None));
    expect_code(
        &err,
        FsErrorCode::FsNotFound,
        &["file_path must be a non-empty string"],
    );

    // 父段是文件 ⇒ FS_NOT_FOUND（a parent path segment is not a directory）。
    let err = fault(fs.resolve("a.txt/child.txt", None, None));
    expect_code(
        &err,
        FsErrorCode::FsNotFound,
        &["cannot resolve", "a parent path segment is not a directory"],
    );
}

#[test]
fn p107_b8_resolve_missing_suffix() {
    let tmp = TmpDir::new("b8");
    let fs = local_at(&tmp);
    let real_root = stdfs::canonicalize(tmp.root()).expect("realpath the temp root");
    let real_root = real_root.to_string_lossy().into_owned();

    // 缺失目标的身份 = 最近存在祖先的 realpath + 缺失后缀。
    let missing = resolved(&fs, "missing/child/deep.txt");
    assert_eq!(
        missing.target_key.as_str(),
        format!("{real_root}/missing/child/deep.txt")
    );
    assert_eq!(missing.display_path, tmp.display("missing/child/deep.txt"));
    assert_eq!(
        resolve_target(&root_str(&tmp), "missing/child/deep.txt").expect("resolve directly"),
        missing,
        "resolve_target is the one implementation behind FileSystem::resolve"
    );

    // 更深一层的缺失同理（最近祖先仍是根）。
    let deep = resolved(&fs, "missing/child/grand/deep.txt");
    assert_eq!(
        deep.target_key.as_str(),
        format!("{real_root}/missing/child/grand/deep.txt")
    );

    // `..` 跨缺失目录 ⇒ FS_NOT_FOUND（parent traversal crosses a missing directory）。
    let err = fault(fs.resolve("missing/../a.txt", None, None));
    expect_code(
        &err,
        FsErrorCode::FsNotFound,
        &[
            "cannot resolve",
            "parent traversal crosses a missing directory",
        ],
    );

    // 存在的祖先 + 缺失后缀里不带 `..` 时仍可解析（不误伤）。
    tmp.mkdir("here");
    let child = resolved(&fs, "here/new.txt");
    assert_eq!(
        child.target_key.as_str(),
        format!("{real_root}/here/new.txt")
    );
}

#[test]
fn p107_b9_expand_home_and_cwd() {
    let home = home_dir();
    assert!(!home.is_empty(), "home_dir must not be empty");

    // `~` 与 `~/` 展开；`~user` 与后段 `~` 保持字面量。
    assert_eq!(expand_home("~"), home);
    assert_eq!(expand_home("~/note.txt"), format!("{home}/note.txt"));
    assert_eq!(expand_home("~user/note.txt"), "~user/note.txt");
    assert_eq!(expand_home("~user"), "~user");
    assert_eq!(expand_home("/a/~/b.txt"), "/a/~/b.txt");
    assert_eq!(expand_home("a/~/b.txt"), "a/~/b.txt");
    assert_eq!(expand_home("plain.txt"), "plain.txt");

    let tmp = TmpDir::new("b9");
    let fs = local_at(&tmp);
    tmp.mkdir("dir-a");
    tmp.mkdir("dir-b");

    // 相对路径按配置 cwd（缺省）。
    let by_config = resolved(&fs, "rel.txt");
    assert_eq!(by_config.display_path, tmp.display("rel.txt"));
    // 显式 cwd 优先于配置 cwd。
    let by_explicit = fs
        .resolve("rel.txt", Some(&tmp.display("dir-b")), None)
        .expect("resolve with an explicit cwd");
    assert_eq!(by_explicit.display_path, tmp.display("dir-b/rel.txt"));
    assert_ne!(by_explicit.target_key, by_config.target_key);
    // 显式 cwd 是相对拼写时，按进程当前目录补绝对（不炸、也不落到配置 cwd）。
    let rel_cwd = display_path("dir-a", "x.txt");
    assert!(rel_cwd.ends_with("dir-a/x.txt"), "{rel_cwd}");

    // `~` 在解析里先展开：`expand_home` 与 `display_path` 都不碰盘 ⇒ 直接比 display 拼写，不依赖 `$HOME`
    // 的权限 / 是否存在（非 root + `HOME=/root` 时对 `$HOME` 做 realpath 会得 FS_PERMISSION_DENIED）。
    assert_eq!(
        display_path(&root_str(&tmp), &expand_home("~/p107-b9-probe.txt")),
        format!("{home}/p107-b9-probe.txt")
    );
}

#[test]
fn p107_b10_process_path_contains_url() {
    let tmp = TmpDir::new("b10");
    let fs = local_at(&tmp);
    tmp.mkdir("dir");
    tmp.write_text("dir/child.txt", "x");
    let dir = resolved(&fs, "dir");
    let child = resolved(&fs, "dir/child.txt");
    let sibling = resolved(&fs, "dir2");

    // process_path = target_key（本地后端把 key 当绝对路径用）。
    assert_eq!(fs.process_path(&dir), dir.target_key.as_str());
    // process_path_from_host_path：绝对路径给词法归一键，相对路径给 None。
    assert_eq!(
        fs.process_path_from_host_path(&tmp.display("dir")),
        Some(tmp.display("dir"))
    );
    assert_eq!(
        fs.process_path_from_host_path("/tmp/../tmp/p107"),
        Some("/tmp/p107".to_string())
    );
    assert_eq!(fs.process_path_from_host_path("relative/path"), None);

    // file_url = file:// + 百分号编码（保留 unreserved 与 /）。
    let spaced = resolved(&fs, "a b/c.txt");
    let url = fs.file_url(&spaced);
    assert!(url.starts_with("file:///"), "{url}");
    assert!(url.contains("a%20b"), "{url}");
    assert!(!url.contains(' '), "{url}");
    assert_eq!(
        fs.file_url(&dir),
        format!("file://{}", dir.target_key.as_str())
    );

    // contains：父子真、自身真、兄弟假、反向假。
    assert!(fs.contains(&dir, &child));
    assert!(fs.contains(&dir, &dir));
    assert!(!fs.contains(&dir, &sibling));
    assert!(!fs.contains(&child, &dir));
}

// ---- P107-B11…B16：读路径 ----

#[test]
fn p107_b11_stat_lstat() {
    let tmp = TmpDir::new("b11");
    let fs = local_at(&tmp);
    tmp.write_text("real.txt", "hello");
    symlink(tmp.path("real.txt"), tmp.path("link.txt")).expect("a symlink");
    tmp.mkdir("dir");

    // stat 跟链：符号链目标是普通文件；version 形状与 size 在场。
    let link = resolved(&fs, "link.txt");
    let stat = fs.stat(&link, None).expect("stat a link").expect("present");
    assert_eq!(stat.kind, FsKind::File);
    assert_eq!(stat.size, Some(5));
    assert_version_shape(stat.version.as_str());
    let real = stdfs::canonicalize(tmp.path("real.txt")).expect("realpath");
    assert_eq!(link.target_key.as_str(), real.to_string_lossy());

    // lstat 不跟末段链：同一个输入报 Symlink。
    let path_info = fs
        .lstat("link.txt", None, None)
        .expect("lstat a link")
        .expect("present");
    assert_eq!(path_info.kind, FsPathKind::Symlink);
    assert_version_shape(path_info.version.as_str());

    // 目录：两侧都报目录；lstat 直接吃目录拼写。
    let dir = resolved(&fs, "dir");
    assert_eq!(
        fs.stat(&dir, None)
            .expect("stat a dir")
            .expect("present")
            .kind,
        FsKind::Directory
    );
    assert_eq!(
        fs.lstat("dir", None, None)
            .expect("lstat a dir")
            .expect("present")
            .kind,
        FsPathKind::Directory
    );
    assert_eq!(
        fs.lstat("real.txt", None, None)
            .expect("lstat a file")
            .expect("present")
            .kind,
        FsPathKind::File
    );

    // 缺失：两者都 Ok(None)（不是错误）。
    assert!(fs
        .stat(&resolved(&fs, "gone.txt"), None)
        .expect("stat missing")
        .is_none());
    assert!(fs
        .lstat("gone.txt", None, None)
        .expect("lstat missing")
        .is_none());

    // lstat 空路径拒。
    let err = fault(fs.lstat("   ", None, None));
    expect_code(
        &err,
        FsErrorCode::FsNotFound,
        &["file_path must be a non-empty string"],
    );
}

#[test]
fn p107_b12_read_text_rules() {
    let tmp = TmpDir::new("b12");
    let fs = local_at(&tmp);

    // 前 8192 字节采样含 NUL ⇒ FS_NOT_TEXT（binary file）。
    tmp.write("binary.bin", b"ok\x00rest");
    let err = fault(fs.read_text(&resolved(&fs, "binary.bin"), None));
    expect_code(
        &err,
        FsErrorCode::FsNotText,
        &["cannot read", "binary file"],
    );

    // 非法 UTF-8 ⇒ FS_NOT_TEXT（invalid UTF-8 text）。
    tmp.write("invalid.bin", &[0x61, 0xFF, 0x62]);
    let err = fault(fs.read_text(&resolved(&fs, "invalid.bin"), None));
    expect_code(&err, FsErrorCode::FsNotText, &["invalid UTF-8 text"]);

    // 剥首个 BOM：读出文本的首字符不是 U+FEFF。
    tmp.write("bom.txt", b"\xEF\xBB\xBFhello");
    let text = fs
        .read_text(&resolved(&fs, "bom.txt"), None)
        .expect("read a BOM file");
    assert_eq!(text, "hello");
    assert!(
        !text.starts_with('\u{FEFF}'),
        "the leading BOM is stripped: {text:?}"
    );

    // 首字符不是 BOM 时，正文里的 U+FEFF 原样保留（只剥「首个 BOM」）。
    tmp.write_text("inner-bom.txt", "a\u{FEFF}b");
    assert_eq!(
        fs.read_text(&resolved(&fs, "inner-bom.txt"), None)
            .expect("read"),
        "a\u{FEFF}b"
    );

    // 多字节内容（中文 / emoji）整读无损。
    tmp.write_text("utf8.txt", "中文😀 尾巴");
    assert_eq!(
        fs.read_text(&resolved(&fs, "utf8.txt"), None)
            .expect("read"),
        "中文😀 尾巴"
    );

    // NUL 在第 8192 字节之后：整读只采样前 8192 字节，不报二进制（NUL 本身是合法 UTF-8）。
    let mut late = vec![b'a'; 9000];
    late.push(0);
    tmp.write("late-nul.txt", &late);
    let text = fs
        .read_text(&resolved(&fs, "late-nul.txt"), None)
        .expect("a NUL past the leading sample is not a read failure");
    assert_eq!(text.len(), 9001);
    assert!(text.contains('\0'));

    // 非普通文件 ⇒ FS_NOT_REGULAR_FILE。
    tmp.mkdir("dir");
    let err = fault(fs.read_text(&resolved(&fs, "dir"), None));
    expect_code(
        &err,
        FsErrorCode::FsNotRegularFile,
        &["cannot read", "not a regular file"],
    );
}

#[test]
fn p107_b13_stream_text_rules() {
    let tmp = TmpDir::new("b13");
    let fs = local_at(&tmp);
    tmp.mkdir("dir");

    // 多字节跨块：块边界落在 '中' 的首字节之后（块 64 KiB），中文 + emoji + 尾巴都要拼回原文。
    let mut cross = "a".repeat(65535);
    cross.push('中');
    cross.push('😀');
    cross.push_str("尾巴");
    tmp.write_text("cross.txt", &cross);
    let chunks: Vec<String> = fs
        .stream_text(&resolved(&fs, "cross.txt"), None)
        .expect("stream")
        .map(|item| item.expect("a decoded chunk"))
        .collect();
    assert!(chunks.len() >= 2, "the sample spans more than one chunk");
    assert_eq!(chunks.concat(), cross, "carried bytes reassemble the text");

    // 跨块 NUL 采样只前 8192：NUL 在第 9000 字节不报错。
    let mut late = vec![b'a'; 9000];
    late.push(0);
    late.extend_from_slice(b"tail");
    tmp.write("late-nul.bin", &late);
    let streamed: String = fs
        .stream_text(&resolved(&fs, "late-nul.bin"), None)
        .expect("stream")
        .map(|item| item.expect("a decoded chunk"))
        .collect();
    assert_eq!(streamed.len(), 9005);
    assert!(streamed.contains('\0'));

    // 首块就含 NUL ⇒ FS_NOT_TEXT（binary file）。
    tmp.write("binary.bin", b"a\x00b");
    let mut iterator = fs
        .stream_text(&resolved(&fs, "binary.bin"), None)
        .expect("the stream opens");
    let first = iterator
        .next()
        .expect("a chunk result")
        .expect_err("a NUL in the leading sample fails the read");
    expect_code(&first, FsErrorCode::FsNotText, &["binary file"]);

    // 末块截断字符 ⇒ FS_NOT_TEXT（invalid UTF-8 text）：文件止于 '中' 的首字节 0xE4。
    tmp.write("truncated.txt", &[b'o', b'k', 0xE4]);
    let items: Vec<Result<String, FsFault>> = fs
        .stream_text(&resolved(&fs, "truncated.txt"), None)
        .expect("stream")
        .collect();
    assert!(
        items.iter().any(|item| matches!(
            item,
            Err(err)
                if err.code == FsErrorCode::FsNotText
                    && err.message.contains("invalid UTF-8 text")
        )),
        "a character split across the end of the file is rejected: {items:?}"
    );
    assert_eq!(
        items
            .iter()
            .filter_map(|item| item.as_ref().ok())
            .map(String::as_str)
            .collect::<String>(),
        "ok",
        "the decodable prefix is delivered before the final error"
    );

    // 只首块剥 BOM：文件开头的 BOM 剥掉。
    tmp.write("bom-first.txt", b"\xEF\xBB\xBFhello");
    let streamed: String = fs
        .stream_text(&resolved(&fs, "bom-first.txt"), None)
        .expect("stream")
        .map(|item| item.expect("a decoded chunk"))
        .collect();
    assert_eq!(streamed, "hello");

    // 只首块剥 BOM：落在第二块开头的 BOM 不剥（offset > tail.len() 之后不再剥）。
    let mut second_bom = "a".repeat(65536);
    second_bom.push('\u{FEFF}');
    second_bom.push('b');
    tmp.write_text("bom-second.txt", &second_bom);
    let streamed: String = fs
        .stream_text(&resolved(&fs, "bom-second.txt"), None)
        .expect("stream")
        .map(|item| item.expect("a decoded chunk"))
        .collect();
    assert_eq!(
        streamed, second_bom,
        "a BOM opening a later chunk is preserved"
    );

    // 非普通文件 ⇒ 调用就失败（FS_NOT_REGULAR_FILE）。
    let err = fault(fs.stream_text(&resolved(&fs, "dir"), None).map(|_| ()));
    expect_code(
        &err,
        FsErrorCode::FsNotRegularFile,
        &["cannot read", "not a regular file"],
    );
}

#[test]
fn p107_b14_read_bytes_bound() {
    let tmp = TmpDir::new("b14");
    let fs = local_at(&tmp);
    let data = tmp.write("data.bin", b"0123456789");
    drop(data);
    let target = resolved(&fs, "data.bin");

    // 恰好 maxBytes 通过。
    assert_eq!(
        fs.read_bytes(&target, None, 10).expect("at the bound"),
        b"0123456789"
    );
    // maxBytes + 1 拒：消息带实际字节数与上限。
    let err = fault(fs.read_bytes(&target, None, 9));
    expect_code(
        &err,
        FsErrorCode::FsTooLarge,
        &["cannot read", "10 bytes exceeds the 9-byte limit"],
    );

    // 不解码、不判二进制：含 NUL 的字节原样读回。
    tmp.write("nul.bin", b"a\x00b");
    assert_eq!(
        fs.read_bytes(&resolved(&fs, "nul.bin"), None, 3)
            .expect("raw bytes"),
        b"a\x00b"
    );

    // 非普通文件 ⇒ FS_NOT_REGULAR_FILE。
    tmp.mkdir("dir");
    let err = fault(fs.read_bytes(&resolved(&fs, "dir"), None, 10));
    expect_code(
        &err,
        FsErrorCode::FsNotRegularFile,
        &["cannot read", "not a regular file"],
    );

    // 多读 1 字节检测增长：/proc/version 的 stat size 恒 0，内容却非空 ⇒ 第二档消息。
    if Path::new("/proc/version").exists() {
        let proc_target = fs.resolve("/proc/version", None, None).expect("resolve");
        let err = fault(fs.read_bytes(&proc_target, None, 1));
        expect_code(
            &err,
            FsErrorCode::FsTooLarge,
            &["cannot read", "content exceeds the 1-byte limit"],
        );
    }
}

#[test]
fn p107_b15_read_byte_range() {
    let tmp = TmpDir::new("b15");
    let fs = local_at(&tmp);
    tmp.write("data.bin", b"0123456789");
    let target = resolved(&fs, "data.bin");

    // 三段窗口。
    assert_eq!(
        fs.read_byte_range(&target, 0, 4, None).expect("head"),
        b"0123"
    );
    assert_eq!(
        fs.read_byte_range(&target, 4, 4, None).expect("middle"),
        b"4567"
    );
    assert_eq!(
        fs.read_byte_range(&target, 9, 1, None).expect("last byte"),
        b"9"
    );
    // 越尾短读 / 空。
    assert_eq!(
        fs.read_byte_range(&target, 5, 10, None)
            .expect("short tail"),
        b"56789"
    );
    assert_eq!(
        fs.read_byte_range(&target, 20, 3, None)
            .expect("past the end"),
        b""
    );
    // 零长 ⇒ 空（即使 offset 越尾）。
    assert_eq!(
        fs.read_byte_range(&target, 0, 0, None)
            .expect("zero length"),
        b""
    );
    assert_eq!(
        fs.read_byte_range(&target, 99, 0, None)
            .expect("zero length past the end"),
        b""
    );
    // 非普通文件 ⇒ FS_NOT_REGULAR_FILE。
    tmp.mkdir("dir");
    let err = fault(fs.read_byte_range(&resolved(&fs, "dir"), 0, 1, None));
    expect_code(
        &err,
        FsErrorCode::FsNotRegularFile,
        &["cannot read", "not a regular file"],
    );
}

#[test]
fn p107_b16_list_dir() {
    let tmp = TmpDir::new("b16");
    let fs = local_at(&tmp);
    for name in ["b.txt", "a.txt", "Z.txt", "ä.txt", "中.txt"] {
        tmp.write(&format!("dir/{name}"), b"x");
    }
    // 悬空链子项：解析得到身份，但探不到元数据 ⇒ type other、无 version / size。
    symlink(tmp.path("dir/nowhere"), tmp.path("dir/dangling")).expect("a dangling symlink");
    let dir = resolved(&fs, "dir");

    let entries = fs.list_dir(&dir, None).expect("list the dir");
    let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["Z.txt", "a.txt", "b.txt", "dangling", "ä.txt", "中.txt"],
        "names are sorted by UTF-8 bytes"
    );

    let a = entries
        .iter()
        .find(|entry| entry.name == "a.txt")
        .expect("a.txt");
    assert_eq!(a.kind, FsKind::File);
    assert_eq!(a.size, Some(1));
    assert_version_shape(a.version.as_ref().expect("a version").as_str());
    assert_eq!(a.target.display_path, tmp.display("dir/a.txt"));
    let real = stdfs::canonicalize(tmp.path("dir/a.txt")).expect("realpath");
    assert_eq!(a.target.target_key.as_str(), real.to_string_lossy());

    let dangling = entries
        .iter()
        .find(|entry| entry.name == "dangling")
        .expect("dangling");
    assert_eq!(dangling.kind, FsKind::Other);
    assert_eq!(dangling.version, None, "no version for a vanished child");
    assert_eq!(dangling.size, None, "no size for a vanished child");
    assert_eq!(dangling.target.display_path, tmp.display("dir/dangling"));

    // 非目录 ⇒ FS_NOT_DIRECTORY。
    tmp.write_text("file.txt", "x");
    let err = fault(fs.list_dir(&resolved(&fs, "file.txt"), None));
    expect_code(
        &err,
        FsErrorCode::FsNotDirectory,
        &["cannot list", "not a directory"],
    );
    // 缺失 ⇒ FS_NOT_FOUND。
    let err = fault(fs.list_dir(&resolved(&fs, "ghost"), None));
    expect_code(&err, FsErrorCode::FsNotFound, &["cannot list", "not found"]);
}
// ---- P107-B17…B27：写 / 改 / 版本 / 取消 / 配置 / 归码 ----

#[test]
fn p107_b17_write_guards() {
    let tmp = TmpDir::new("b17");
    let fs = local_at(&tmp);
    tmp.write_text("doc.txt", "one");
    tmp.mkdir("dir");
    let target = resolved(&fs, "doc.txt");
    let version = fs
        .stat(&target, None)
        .expect("stat")
        .expect("present")
        .version;

    // createIfAbsent 撞已有 ⇒ FS_NOT_OBSERVED（原内容不变）。
    let err = fault(fs.write_text(
        &target,
        "two",
        Some(&FsWriteIntent::CreateIfAbsent),
        None,
        None,
    ));
    expect_code(
        &err,
        FsErrorCode::FsNotObserved,
        &["cannot overwrite existing", "without reading it first"],
    );
    assert_eq!(tmp.read_text("doc.txt"), "one");

    // replaceIfVersion 缺失 ⇒ FS_STALE_VERSION（file no longer exists）。
    let ghost = resolved(&fs, "ghost.txt");
    let err = fault(fs.write_text(
        &ghost,
        "x",
        Some(&FsWriteIntent::ReplaceIfVersion {
            version: version.clone(),
        }),
        None,
        None,
    ));
    expect_code(
        &err,
        FsErrorCode::FsStaleVersion,
        &["cannot write", "file no longer exists"],
    );
    assert!(!tmp.exists("ghost.txt"), "a stale guard writes nothing");

    // replaceIfVersion 版本不符 ⇒ FS_STALE_VERSION（file changed since it was read）。
    let err = fault(fs.write_text(
        &target,
        "two",
        Some(&FsWriteIntent::ReplaceIfVersion {
            version: FsVersion::new("1:2:3:4:5"),
        }),
        None,
        None,
    ));
    expect_code(
        &err,
        FsErrorCode::FsStaleVersion,
        &["cannot write", "file changed since it was read"],
    );
    assert_eq!(tmp.read_text("doc.txt"), "one");

    // 非普通文件（目录）⇒ FS_NOT_REGULAR_FILE（无守卫也拒）。
    let err = fault(fs.write_text(&resolved(&fs, "dir"), "x", None, None, None));
    expect_code(
        &err,
        FsErrorCode::FsNotRegularFile,
        &["cannot write", "not a regular file"],
    );

    // 无守卫写（None）放行并覆盖。
    let outcome = fs
        .write_text(&target, "two", None, None, None)
        .expect("an unguarded write overwrites");
    assert_eq!(outcome.operation, WriteOperation::Update);
    assert_eq!(tmp.read_text("doc.txt"), "two");

    // 正确的 replaceIfVersion 守卫通过。
    let current = fs
        .stat(&target, None)
        .expect("stat")
        .expect("present")
        .version;
    fs.write_text(
        &target,
        "three",
        Some(&FsWriteIntent::ReplaceIfVersion { version: current }),
        None,
        None,
    )
    .expect("a fresh version passes the guard");
    assert_eq!(tmp.read_text("doc.txt"), "three");
}

#[test]
fn p107_b18_atomic_publish() {
    let tmp = TmpDir::new("b18");
    let fs = local_at(&tmp);

    // 旧文件的权限位（0o640）在发布后保持。
    let path = tmp.write_text("doc.txt", "old");
    stdfs::set_permissions(&path, stdfs::Permissions::from_mode(0o640)).expect("chmod 0o640");
    let target = resolved(&fs, "doc.txt");
    fs.write_text(&target, "new", None, None, None)
        .expect("overwrite");
    assert_eq!(tmp.read_text("doc.txt"), "new");
    let mode = stdfs::metadata(tmp.path("doc.txt"))
        .expect("stat doc.txt")
        .mode()
        & 0o777;
    assert_eq!(mode, 0o640, "the old permission bits are carried over");
    assert!(
        !tmp.names().iter().any(|name| name.ends_with(".tmpdir")),
        "no staging directory is left behind: {:?}",
        tmp.names()
    );

    // 新建文件：以 0600 落盘（staging 临时文件只有属主权限），且不留 staging。
    let fresh = resolved(&fs, "fresh.txt");
    let outcome = fs
        .write_text(&fresh, "made", None, None, None)
        .expect("create");
    assert_eq!(outcome.operation, WriteOperation::Create);
    assert_eq!(tmp.read_text("fresh.txt"), "made");
    let mode = stdfs::metadata(tmp.path("fresh.txt"))
        .expect("stat fresh.txt")
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "a new file is published owner-only");
    assert!(
        !tmp.names().iter().any(|name| name.ends_with(".tmpdir")),
        "no staging directory is left behind: {:?}",
        tmp.names()
    );
    assert_eq!(
        tmp.names(),
        vec!["doc.txt".to_string(), "fresh.txt".to_string()],
        "the target directory holds exactly the published files"
    );

    // 缺的父目录会被递归建出来，再原子发布。
    let nested = resolved(&fs, "deep/er/doc.txt");
    fs.write_text(&nested, "nested", None, None, None)
        .expect("create in a new directory");
    assert_eq!(tmp.read_text("deep/er/doc.txt"), "nested");
    assert!(
        !stdfs::read_dir(tmp.path("deep/er"))
            .expect("list deep/er")
            .any(|entry| entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .ends_with(".tmpdir")),
        "no staging directory is left behind in a new directory"
    );
}

#[test]
fn p107_b19_create_if_absent_link() {
    let tmp = TmpDir::new("b19");
    let fs = local_at(&tmp);

    // 正常创建：createIfAbsent 在不存在目标上成功。
    let fresh = resolved(&fs, "created.txt");
    let outcome = fs
        .write_text(
            &fresh,
            "first",
            Some(&FsWriteIntent::CreateIfAbsent),
            None,
            None,
        )
        .expect("a guarded create on a missing target");
    assert_eq!(outcome.operation, WriteOperation::Create);
    assert_eq!(tmp.read_text("created.txt"), "first");

    // 撞已有 ⇒ FS_NOT_OBSERVED，原内容不变。
    let err = fault(fs.write_text(
        &fresh,
        "second",
        Some(&FsWriteIntent::CreateIfAbsent),
        None,
        None,
    ));
    expect_code(
        &err,
        FsErrorCode::FsNotObserved,
        &["cannot overwrite existing", "without reading it first"],
    );
    assert_eq!(tmp.read_text("created.txt"), "first");

    // 目标非普通文件（目录）⇒ FS_NOT_REGULAR_FILE。
    tmp.mkdir("taken");
    let err = fault(fs.write_text(
        &resolved(&fs, "taken"),
        "x",
        Some(&FsWriteIntent::CreateIfAbsent),
        None,
        None,
    ));
    expect_code(
        &err,
        FsErrorCode::FsNotRegularFile,
        &["cannot write", "not a regular file"],
    );

    // write_bytes 的 createIfAbsent 同形（同一份守卫与发布路径）。
    let bytes_fresh = resolved(&fs, "created.bin");
    fs.write_bytes(
        &bytes_fresh,
        b"\x00\x01",
        Some(&FsWriteIntent::CreateIfAbsent),
        None,
        None,
    )
    .expect("a guarded byte create");
    assert_eq!(tmp.read("created.bin"), b"\x00\x01");
    let err = fault(fs.write_bytes(
        &bytes_fresh,
        b"zz",
        Some(&FsWriteIntent::CreateIfAbsent),
        None,
        None,
    ));
    expect_code(
        &err,
        FsErrorCode::FsNotObserved,
        &["cannot overwrite existing", "without reading it first"],
    );
    assert_eq!(tmp.read("created.bin"), b"\x00\x01");
}

#[test]
fn p107_b20_write_outcome() {
    let tmp = TmpDir::new("b20");
    // 小上界（8 字节）以便把「独占上界」两侧都摆出来。
    let fs = local_with(&tmp, 8);

    // create：operation = Create、before = None、after = 写入内容的 LF 归一。
    let fresh = resolved(&fs, "new.txt");
    let outcome = fs
        .write_text(&fresh, "a\r\nb", None, None, None)
        .expect("create");
    assert_eq!(outcome.operation, WriteOperation::Create);
    assert_eq!(outcome.before, None);
    assert_eq!(outcome.after, "a\nb", "after is LF-normalized");
    assert_version_shape(outcome.version.as_str());
    assert_eq!(
        tmp.read("new.txt"),
        b"a\r\nb",
        "the written bytes keep the caller's line endings"
    );

    // update：before = 旧内容的 LF 归一（旧 CRLF 已归一）。
    tmp.write("old.txt", b"x\r\ny\r\n");
    let old = resolved(&fs, "old.txt");
    let outcome = fs
        .write_text(&old, "new", None, None, None)
        .expect("update");
    assert_eq!(outcome.operation, WriteOperation::Update);
    assert_eq!(outcome.before.as_deref(), Some("x\ny\n"));
    assert_eq!(outcome.after, "new");

    // basis 独占上界：旧内容 8 字节 >= 8 ⇒ before = None（新内容 4 字节 < 8，本来会去读 basis）。
    tmp.write_text("big.txt", "12345678");
    let outcome = fs
        .write_text(&resolved(&fs, "big.txt"), "tiny", None, None, None)
        .expect("update");
    assert_eq!(outcome.operation, WriteOperation::Update);
    assert_eq!(
        outcome.before, None,
        "a basis at or above the exclusive bound is not read"
    );

    // 新写内容触界（8 字节 >= 8）同样跳过 basis。
    tmp.write_text("small.txt", "abc");
    let outcome = fs
        .write_text(&resolved(&fs, "small.txt"), "12345678", None, None, None)
        .expect("update");
    assert_eq!(
        outcome.before, None,
        "content at the exclusive bound skips the basis"
    );

    // 两侧都在界内 ⇒ before 在场。
    tmp.write_text("within.txt", "abc");
    let outcome = fs
        .write_text(&resolved(&fs, "within.txt"), "de", None, None, None)
        .expect("update");
    assert_eq!(outcome.before.as_deref(), Some("abc"));

    // 二进制 / 非法 UTF-8 旧内容 ⇒ before = None（只损失可选 basis）。
    tmp.write("bin.dat", b"a\x00b");
    let outcome = fs
        .write_text(&resolved(&fs, "bin.dat"), "ok", None, None, None)
        .expect("overwrite a binary file");
    assert_eq!(
        outcome.before, None,
        "a binary previous file costs only the optional basis"
    );
    tmp.write("badutf8.dat", &[0x61, 0xFF]);
    let outcome = fs
        .write_text(&resolved(&fs, "badutf8.dat"), "ok", None, None, None)
        .expect("overwrite a non-UTF-8 file");
    assert_eq!(outcome.before, None);
}

#[test]
fn p107_b21_write_bytes() {
    let tmp = TmpDir::new("b21");
    let fs = local_at(&tmp);
    let target = resolved(&fs, "raw.bin");

    // 含 NUL 与 CRLF 的字节原样落盘；结果只报 operation + version。
    let outcome = fs
        .write_bytes(&target, b"a\x00b\r\nc", None, None, None)
        .expect("write bytes");
    assert_eq!(outcome.operation, WriteOperation::Create);
    assert_version_shape(outcome.version.as_str());
    assert_eq!(outcome.before, None, "no basis for a byte write");
    assert_eq!(
        outcome.after, "",
        "write_bytes reports only operation + version (empty placeholder)"
    );
    assert_eq!(
        tmp.read("raw.bin"),
        b"a\x00b\r\nc",
        "bytes land verbatim (no decoding, no normalization)"
    );

    // 再写覆盖：operation = Update；CRLF 字节不被改写。
    let outcome = fs
        .write_bytes(&target, b"z\r\n", None, None, None)
        .expect("overwrite bytes");
    assert_eq!(outcome.operation, WriteOperation::Update);
    assert_eq!(tmp.read("raw.bin"), b"z\r\n");
    assert_eq!(
        fs.read_bytes(&target, None, 16).expect("read back"),
        b"z\r\n"
    );
    // version 随写入变化。
    let current = fs
        .stat(&target, None)
        .expect("stat")
        .expect("present")
        .version;
    assert_eq!(current, outcome.version);
}

#[test]
fn p107_b22_edit_rules() {
    let tmp = TmpDir::new("b22");
    let fs = local_at(&tmp);
    tmp.write_text("doc.txt", "alpha beta alpha");
    let target = resolved(&fs, "doc.txt");
    let version = fs
        .stat(&target, None)
        .expect("stat")
        .expect("present")
        .version;

    // 守卫先于匹配：旧版本 + 不匹配内容 ⇒ FS_STALE_VERSION（不是 FS_EDIT_NOT_FOUND）。
    let stale = FsVersion::new("1:2:3:4:5");
    let err = fault(fs.edit_text(&target, &edit("nope", "x", false), Some(&stale), None, None));
    expect_code(
        &err,
        FsErrorCode::FsStaleVersion,
        &["cannot edit", "file changed since it was read"],
    );
    assert_eq!(tmp.read_text("doc.txt"), "alpha beta alpha");

    // 空 old_string ⇒ FS_EDIT_NOT_FOUND（old_string must be a non-empty string）。
    let err = fault(fs.edit_text(&target, &edit("", "x", false), Some(&version), None, None));
    expect_code(
        &err,
        FsErrorCode::FsEditNotFound,
        &["old_string must be a non-empty string"],
    );

    // 0 命中 ⇒ FS_EDIT_NOT_FOUND。
    let err = fault(fs.edit_text(
        &target,
        &edit("gamma", "x", false),
        Some(&version),
        None,
        None,
    ));
    expect_code(
        &err,
        FsErrorCode::FsEditNotFound,
        &["old_string was not found", "doc.txt"],
    );

    // 多命中且 !replace_all ⇒ FS_AMBIGUOUS_EDIT（消息带次数与 replace_all 提示）。
    let err = fault(fs.edit_text(
        &target,
        &edit("alpha", "x", false),
        Some(&version),
        None,
        None,
    ));
    expect_code(
        &err,
        FsErrorCode::FsAmbiguousEdit,
        &["matched 2 times", "replace_all"],
    );
    assert_eq!(tmp.read_text("doc.txt"), "alpha beta alpha");

    // replace_all = true ⇒ 全替；before / after 都 LF 归一、version 变化。
    let replaced = fs
        .edit_text(
            &target,
            &edit("alpha", "omega", true),
            Some(&version),
            None,
            None,
        )
        .expect("replace all");
    assert_eq!(replaced.before, "alpha beta alpha");
    assert_eq!(replaced.after, "omega beta omega");
    assert_ne!(replaced.version, version);
    assert_version_shape(replaced.version.as_str());
    assert_eq!(tmp.read_text("doc.txt"), "omega beta omega");

    // 单命中 + !replace_all 成功（吃上一次写回的版本）。
    let outcome = fs
        .edit_text(
            &target,
            &edit("beta", "BETA", false),
            Some(&replaced.version),
            None,
            None,
        )
        .expect("single match");
    assert_eq!(outcome.before, "omega beta omega");
    assert_eq!(outcome.after, "omega BETA omega");
    assert_eq!(tmp.read_text("doc.txt"), "omega BETA omega");
}
#[test]
fn p107_b23_edit_line_endings() {
    let tmp = TmpDir::new("b23");
    let fs = local_at(&tmp);

    // CRLF 文件：编辑后仍是 CRLF；before / after 都 LF 归一（不含 \r）。
    tmp.write("crlf.txt", b"one\r\ntwo\r\ntwo\r\n");
    let target = resolved(&fs, "crlf.txt");
    let outcome = fs
        .edit_text(&target, &edit("two", "2", true), None, None, None)
        .expect("edit a CRLF file");
    assert_eq!(outcome.before, "one\ntwo\ntwo\n");
    assert_eq!(outcome.after, "one\n2\n2\n");
    assert!(!outcome.before.contains('\r'));
    assert!(!outcome.after.contains('\r'));
    assert_eq!(
        tmp.read("crlf.txt"),
        b"one\r\n2\r\n2\r\n",
        "the CRLF style is preserved"
    );

    // LF 文件：不加 \r。
    tmp.write_text("lf.txt", "one\ntwo\n");
    let target = resolved(&fs, "lf.txt");
    let outcome = fs
        .edit_text(&target, &edit("two", "2", false), None, None, None)
        .expect("edit an LF file");
    assert_eq!(outcome.before, "one\ntwo\n");
    assert_eq!(outcome.after, "one\n2\n");
    assert_eq!(tmp.read("lf.txt"), b"one\n2\n", "LF stays LF");

    // CRLF 采样 = 前 4096 个 UTF-16 码元：CRLF 落在前 4096 字节之外、但在前 4096 码元之内 ⇒ 仍判 CRLF。
    // 前缀 = 4000 个 'a'（4000 码元 / 4000 字节）+ 48 个 'é'（48 码元 / 96 字节）= 4048 码元 / 4096 字节。
    let mut utf16_window = "a".repeat(4000);
    utf16_window.push_str(&"é".repeat(48));
    utf16_window.push_str("\r\n\r\n\r\n\r\n\r\n");
    tmp.write_text("utf16-window.txt", &utf16_window);
    let target = resolved(&fs, "utf16-window.txt");
    let outcome = fs
        .edit_text(&target, &edit("\n", "\n", true), None, None, None)
        .expect("edit the UTF-16 window sample");
    assert!(
        outcome.after.starts_with("a"),
        "the LF-normalized content survived"
    );
    assert!(!outcome.after.contains('\r'));
    assert_eq!(
        tmp.read_text("utf16-window.txt"),
        utf16_window,
        "the CRLF pairs fall inside the 4096 UTF-16-unit sample (byte sampling would judge LF)"
    );

    // 非 BMP 字符占 2 个 UTF-16 码元：2048 个 emoji 就吃掉 4096 码元，其后的 CRLF 落在采样之外 ⇒ 判 LF。
    let mut emoji_window = "\u{1F600}".repeat(2048);
    emoji_window.push_str("\r\n\r\n\r\n");
    tmp.write_text("emoji-window.txt", &emoji_window);
    let target = resolved(&fs, "emoji-window.txt");
    let outcome = fs
        .edit_text(&target, &edit("\n", "\n", true), None, None, None)
        .expect("edit the emoji sample");
    let lf_only = format!("{}\n\n\n", "\u{1F600}".repeat(2048));
    assert_eq!(
        outcome.after, lf_only,
        "the CRLF pairs are past the 4096 UTF-16-unit sample, so the content is LF-normalized"
    );
    assert_eq!(
        tmp.read_text("emoji-window.txt"),
        lf_only,
        "a non-BMP char counts as two UTF-16 units (a code-point sample would judge CRLF)"
    );
}

#[test]
fn p107_b24_version_token() {
    let tmp = TmpDir::new("b24");
    let fs = local_at(&tmp);
    tmp.write_text("doc.txt", "hello");
    let target = resolved(&fs, "doc.txt");

    // 形状：dev:ino:size:mtime_ns:ctime_ns。
    let first = fs
        .stat(&target, None)
        .expect("stat")
        .expect("present")
        .version;
    assert_version_shape(first.as_str());
    assert_eq!(first.as_str().split(':').count(), 5);

    // 未改时相等；stat 与 lstat 共用同一份 version_of（I12）。
    let second = fs
        .stat(&target, None)
        .expect("stat")
        .expect("present")
        .version;
    assert_eq!(first, second);
    let path_info = fs
        .lstat("doc.txt", None, None)
        .expect("lstat")
        .expect("present");
    assert_eq!(
        path_info.version, first,
        "stat and lstat read the one version_of"
    );

    // 写后变化；写后取版本与随后的 stat 一致。
    let outcome = fs
        .write_text(&target, "hello again", None, None, None)
        .expect("write");
    assert_ne!(outcome.version, first);
    assert_version_shape(outcome.version.as_str());
    let after = fs
        .stat(&target, None)
        .expect("stat")
        .expect("present")
        .version;
    assert_eq!(after, outcome.version);
    // size 段随写入变化（hello = 5，hello again = 11）。
    let size_part: u64 = outcome
        .version
        .as_str()
        .split(':')
        .nth(2)
        .expect("size part")
        .parse()
        .expect("numeric size");
    assert_eq!(size_part, 11);
}

#[test]
fn p107_b25_cancel_checkpoints() {
    let tmp = TmpDir::new("b25");
    let fs = local_at(&tmp);
    tmp.write_text("doc.txt", "original");
    tmp.mkdir("dir");
    let doc = resolved(&fs, "doc.txt");
    let dir = resolved(&fs, "dir");
    let token = cancelled();

    // 读 / stat / lstat / resolve / list：预置取消 ⇒ FS_ABORTED + <verb> aborted。
    expect_code(
        &fault(fs.read_text(&doc, Some(&token))),
        FsErrorCode::FsAborted,
        &["read aborted"],
    );
    expect_code(
        &fault(fs.read_bytes(&doc, Some(&token), 100)),
        FsErrorCode::FsAborted,
        &["read aborted"],
    );
    expect_code(
        &fault(fs.read_byte_range(&doc, 0, 2, Some(&token))),
        FsErrorCode::FsAborted,
        &["read aborted"],
    );
    expect_code(
        &fault(fs.stream_text(&doc, Some(&token)).map(|_| ())),
        FsErrorCode::FsAborted,
        &["read aborted"],
    );
    expect_code(
        &fault(fs.list_dir(&dir, Some(&token))),
        FsErrorCode::FsAborted,
        &["list aborted"],
    );
    expect_code(
        &fault(fs.stat(&doc, Some(&token))),
        FsErrorCode::FsAborted,
        &["stat aborted"],
    );
    expect_code(
        &fault(fs.lstat("doc.txt", None, Some(&token))),
        FsErrorCode::FsAborted,
        &["stat aborted"],
    );
    expect_code(
        &fault(fs.resolve("doc.txt", None, Some(&token))),
        FsErrorCode::FsAborted,
        &["resolve aborted"],
    );

    // 写 / 改 / 补丁 / 删 / 移：预置取消 ⇒ FS_ABORTED + 方法动词，目标未被改。
    let hunks = vec![hunk(Some("original"), &["original"], &["patched"])];
    let moved = resolved(&fs, "moved.txt");
    expect_code(
        &fault(fs.write_text(&doc, "changed", None, Some(&token), None)),
        FsErrorCode::FsAborted,
        &["write aborted"],
    );
    expect_code(
        &fault(fs.write_bytes(&doc, b"changed", None, Some(&token), None)),
        FsErrorCode::FsAborted,
        &["write aborted"],
    );
    expect_code(
        &fault(fs.edit_text(
            &doc,
            &edit("original", "changed", false),
            None,
            Some(&token),
            None,
        )),
        FsErrorCode::FsAborted,
        &["edit aborted"],
    );
    expect_code(
        &fault(fs.patch_text(&doc, &hunks, None, Some(&token), None)),
        FsErrorCode::FsAborted,
        &["patch aborted"],
    );
    expect_code(
        &fault(fs.delete_file(&doc, None, Some(&token), None)),
        FsErrorCode::FsAborted,
        &["delete aborted"],
    );
    expect_code(
        &fault(fs.move_file(&doc, &moved, &MoveOptions::default(), Some(&token), None)),
        FsErrorCode::FsAborted,
        &["move aborted"],
    );
    assert_eq!(
        tmp.read_text("doc.txt"),
        "original",
        "an aborted mutation changes nothing"
    );
    assert!(!tmp.exists("moved.txt"));

    // 发布后取消不回退：成功的写提交之后触发取消，已写字节保持不变。
    fs.write_text(&doc, "committed", None, None, None)
        .expect("write");
    assert_eq!(tmp.read_text("doc.txt"), "committed");
    let later = cancelled();
    expect_code(
        &fault(fs.read_text(&doc, Some(&later))),
        FsErrorCode::FsAborted,
        &["read aborted"],
    );
    assert_eq!(
        tmp.read_text("doc.txt"),
        "committed",
        "a later cancel never rolls back committed bytes"
    );
}

#[test]
fn p107_b26_fs_local_config() {
    // ① 合法：空配置 / null = 全缺省（cwd = 进程当前目录、diffBasisMaxBytes = 10485760）。
    let defaults = LocalFileSystemConfig::from_config(&json!({})).expect("empty config is valid");
    assert_eq!(defaults.diff_basis_max_bytes, DEFAULT_BOUND);
    assert_eq!(defaults.diff_basis_max_bytes, DEFAULT_DIFF_BASIS_MAX_BYTES);
    assert_eq!(
        defaults.cwd,
        std::env::current_dir()
            .expect("a current directory")
            .to_string_lossy()
    );
    let null_config = LocalFileSystemConfig::from_config(&json!(null)).expect("null is valid");
    assert_eq!(null_config, defaults);

    // ② 合法：两键都显式给。
    let explicit = LocalFileSystemConfig::from_config(&json!({
        "cwd": "/tmp/p107-config-cwd",
        "diffBasisMaxBytes": 4096
    }))
    .expect("explicit config is valid");
    assert_eq!(explicit.cwd, "/tmp/p107-config-cwd");
    assert_eq!(explicit.diff_basis_max_bytes, 4096);

    // ③ 合法：只给 cwd（另一个走缺省）。
    let partial = LocalFileSystemConfig::from_config(&json!({ "cwd": "/tmp/p107-config-cwd" }))
        .expect("partial config is valid");
    assert_eq!(partial.cwd, "/tmp/p107-config-cwd");
    assert_eq!(partial.diff_basis_max_bytes, DEFAULT_BOUND);

    // 非法三份：0 / 负 / 超上限 ⇒ plugin.invalid + 消息点名配置键。
    let illegal = [
        json!({ "diffBasisMaxBytes": 0 }),
        json!({ "diffBasisMaxBytes": -1 }),
        json!({ "diffBasisMaxBytes": (1u64 << 30) + 1 }),
    ];
    for bad in &illegal {
        let error =
            LocalFileSystemConfig::from_config(bad).expect_err("an illegal bound is refused");
        assert_eq!(error.code, KernelErrorCode::PluginInvalid);
        assert!(
            error.message.contains("diffBasisMaxBytes"),
            "the message names the key: {}",
            error.message
        );
        assert_eq!(error.message, ERR_DIFF_BASIS_MAX_BYTES);
    }

    // 类型错与顶层形状错（消息点名配置键 / 顶层对象）。
    let type_error =
        LocalFileSystemConfig::from_config(&json!({ "cwd": 7 })).expect_err("non-string cwd");
    assert_eq!(type_error.code, KernelErrorCode::PluginInvalid);
    assert!(type_error.message.contains("cwd"), "{}", type_error.message);
    let not_object =
        LocalFileSystemConfig::from_config(&json!([1, 2])).expect_err("a non-object config");
    assert_eq!(not_object.code, KernelErrorCode::PluginInvalid);
    // 构造口同样校验（直接写结构体也拦得住）。
    let direct = LocalFileSystem::new(LocalFileSystemConfig {
        cwd: "/tmp".to_string(),
        diff_basis_max_bytes: 0,
    })
    .map(|_| ());
    assert_eq!(
        direct
            .expect_err("a zero bound is refused at construction")
            .code,
        KernelErrorCode::PluginInvalid
    );

    // 插件：非法配置 ⇒ 加载失败（plugin.invalid，消息逐字），服务不 provide。
    let root = Context::root();
    let fiber = root
        .plugin(FsLocalPlugin, json!({ "diffBasisMaxBytes": 0 }))
        .expect("the fiber spawns; the failure shows up in its settle result");
    let error = block_on(fiber.await_settled()).expect_err("invalid config fails the plugin load");
    assert_eq!(error.code, KernelErrorCode::PluginInvalid);
    assert_eq!(error.message, ERR_DIFF_BASIS_MAX_BYTES);
    assert!(
        root.get(&FS).is_none(),
        "a failed plugin provides no fs service"
    );

    // 插件：合法配置 ⇒ 服务 provide；服务可解析 / 写字节 / watch 走默认拒绝。
    assert_eq!(FsLocalPlugin.name(), "fs-local");
    assert_eq!(PLUGIN_NAME, "fs-local");
    let tmp = TmpDir::new("b26");
    let root = Context::root();
    let fiber = root
        .plugin(
            FsLocalPlugin,
            json!({
                "cwd": root_str(&tmp),
                "diffBasisMaxBytes": 65536
            }),
        )
        .expect("load fs-local");
    block_on(fiber.await_settled()).expect("fs-local active");
    let service = root.get(&FS).expect("the fs service is provided");
    let target = service
        .resolve("rel.txt", None, None)
        .expect("the provided service resolves");
    assert_eq!(target.display_path, tmp.display("rel.txt"));
    let outcome = service
        .write_bytes(&target, b"raw", None, None, None)
        .expect("the local backend overrides the write_bytes default");
    assert_eq!(outcome.operation, WriteOperation::Create);
    assert_eq!(tmp.read("rel.txt"), b"raw");
    let watch = fault(
        service
            .watch(&target, &mut |_: Option<&FsFault>| {}, None)
            .map(|_| ()),
    );
    expect_code(
        &watch,
        FsErrorCode::FsIoError,
        &["Filesystem watching is not supported by this provider."],
    );

    // 源码断言（I3 / I17）：fs_local 的代码行不引用服务模块 / sandbox_policy / fs_sandbox；
    // crate::sandbox 只出现一次（值类型 SandboxExecutionPolicy，trait 签名强制 —— I3 的唯一例外）；
    // std::fs 是白名单面（正面证据：扫到）；进程与网络 API 一字不落。
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join("fs_local");
    let mut files: Vec<PathBuf> = stdfs::read_dir(&dir)
        .expect("read the fs_local directory")
        .map(|entry| entry.expect("a directory entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
        .collect();
    files.sort();
    assert_eq!(
        files.len(),
        5,
        "fs_local is mod + target + read + publish + mutate: {files:?}"
    );
    let forbidden = [
        "crate::sandbox_policy",
        "crate::fs_sandbox",
        "crate::tools",
        "crate::system_prompt",
        "crate::session_store",
        "crate::session_data",
        "crate::session_projection",
        "crate::agent",
        "crate::llm",
        concat!("std::", "process"),
        concat!("std::", "net"),
    ];
    let mut sandbox_uses: Vec<String> = Vec::new();
    let mut std_fs_mentions = 0usize;
    for file in &files {
        let text = stdfs::read_to_string(file).expect("read an fs_local source file");
        for (index, line) in text.lines().enumerate() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            for needle in forbidden {
                assert!(
                    !line.contains(needle),
                    "{}:{} must not mention {needle}: {}",
                    file.display(),
                    index + 1,
                    line.trim()
                );
            }
            if line.contains("crate::sandbox") {
                sandbox_uses.push(format!("{}:{}: {}", file.display(), index + 1, line.trim()));
            }
            if line.contains("std::fs") {
                std_fs_mentions += 1;
            }
        }
    }
    assert_eq!(
        sandbox_uses.len(),
        1,
        "crate::sandbox is referenced once (the trait-signature value type): {sandbox_uses:?}"
    );
    assert!(
        sandbox_uses[0].contains("use crate::sandbox::SandboxExecutionPolicy;"),
        "{sandbox_uses:?}"
    );
    assert!(
        std_fs_mentions > 0,
        "fs_local does use std::fs (positive control for the whitelist)"
    );

    // I17：fs_patch 不反向依赖 fs_local，也不碰 std::fs（纯算法）。
    let patch_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join("fs_patch");
    for entry in stdfs::read_dir(&patch_dir).expect("read the fs_patch directory") {
        let file = entry.expect("a directory entry").path();
        if file.extension().is_none_or(|ext| ext != "rs") {
            continue;
        }
        let text = stdfs::read_to_string(&file).expect("read an fs_patch source file");
        for (index, line) in text.lines().enumerate() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            assert!(
                !line.contains("crate::fs_local") && !line.contains(concat!("std::", "fs")),
                "{}:{} breaks I17: {}",
                file.display(),
                index + 1,
                line.trim()
            );
        }
    }
}

#[test]
fn p107_b27_write_failure_codes() {
    // ① 写路径归码映射（B27）：EACCES / EPERM ⇒ FS_PERMISSION_DENIED，其它 errno ⇒ FS_IO_ERROR。
    let display = "/tmp/p107/b27.txt";
    expect_code(
        &write_failure(display, &std::io::Error::from_raw_os_error(13)),
        FsErrorCode::FsPermissionDenied,
        &["cannot write", "permission denied"],
    );
    expect_code(
        &write_failure(display, &std::io::Error::from_raw_os_error(1)),
        FsErrorCode::FsPermissionDenied,
        &["cannot write", "permission denied"],
    );
    let other = write_failure(display, &std::io::Error::from_raw_os_error(30));
    assert_eq!(other.code, FsErrorCode::FsIoError, "{other}");
    assert!(other
        .message
        .starts_with("cannot write \"/tmp/p107/b27.txt\":"));

    // ② 真实写失败（与 uid 无关）：250 字符的**目标基名**本身合法（resolve / 守卫都过得去），但 staging 目录名
    // （改 publish 的 staging 名形状时要重看这一段 —— 它靠「staging 名 > NAME_MAX」拿到 E36）
    // 是 `.<basename>.<counter>.<nonce>.tmpdir`（≥262 字节 > NAME_MAX 255）⇒ 建 staging 得 ENAMETOOLONG
    // （其它 errno，E36）⇒ `write_failure` 归 `FS_IO_ERROR` + 原错片段。root 与非 root 同码同消息。
    let tmp = TmpDir::new("b27");
    let fs = local_at(&tmp);
    let long_name = "a".repeat(250);
    let long_target = resolved(&fs, &long_name);
    assert_eq!(long_target.display_path, tmp.display(&long_name));
    let err = fault(fs.write_text(&long_target, "x", None, None, None));
    let prefix = format!("cannot write \"{}\": ", long_target.display_path);
    assert_eq!(
        err.code,
        FsErrorCode::FsIoError,
        "a non-EACCES/EPERM errno (ENAMETOOLONG) maps to FS_IO_ERROR: {err}"
    );
    assert!(
        err.message.starts_with(&prefix),
        "the write failure names the target: {}",
        err.message
    );
    assert!(
        err.message.contains("File name too long") && err.message.contains("os error 36"),
        "the original errno text is carried: {}",
        err.message
    );
    assert!(
        stdfs::symlink_metadata(tmp.path(&long_name)).is_err(),
        "a failed write leaves no target behind"
    );
    assert!(
        !tmp.names().iter().any(|name| name.ends_with(".tmpdir")),
        "no staging directory is left behind: {:?}",
        tmp.names()
    );

    // ③ FS_* 原样透传：写守卫的失败不被归成 FS_IO_ERROR。
    tmp.mkdir("dir");
    let err = fault(fs.write_text(&resolved(&fs, "dir"), "x", None, None, None));
    expect_code(
        &err,
        FsErrorCode::FsNotRegularFile,
        &["cannot write", "not a regular file"],
    );

    // ④ 写路径的 ENOTDIR / EEXIST 归 FS_IO_ERROR（不归 FS_NOT_FOUND）：父段是普通文件。
    tmp.write_text("blocker", "x");
    let blocked = FsTarget::new(
        FsTargetKey::new(tmp.display("blocker/child.txt")),
        tmp.display("blocker/child.txt"),
    );
    let err = fault(fs.write_text(&blocked, "x", None, None, None));
    assert_eq!(err.code, FsErrorCode::FsIoError, "{err}");
    assert!(err.message.contains("cannot write"), "{}", err.message);
}

// ---- P107-B63…B68：删 / 移 / 补丁（v1.1 §7 的三条路径） ----

#[test]
fn p107_b63_delete_guards() {
    let tmp = TmpDir::new("b63");
    let fs = local_at(&tmp);

    // 正常删除：before = LF 归一的旧内容（CRLF 已归一）；文件消失。
    tmp.write("crlf.txt", b"line1\r\nline2\r\n");
    let target = resolved(&fs, "crlf.txt");
    let outcome = fs
        .delete_file(&target, None, None, None)
        .expect("delete a CRLF file");
    assert_eq!(outcome.before.as_deref(), Some("line1\nline2\n"));
    assert!(!tmp.exists("crlf.txt"));

    // 版本不符 ⇒ FS_STALE_VERSION（文件仍在）。
    tmp.write_text("doc.txt", "hello");
    let target = resolved(&fs, "doc.txt");
    let version = fs
        .stat(&target, None)
        .expect("stat")
        .expect("present")
        .version;
    let err = fault(fs.delete_file(&target, Some(&FsVersion::new("1:2:3:4:5")), None, None));
    expect_code(
        &err,
        FsErrorCode::FsStaleVersion,
        &["cannot delete", "file changed since it was read"],
    );
    assert!(tmp.exists("doc.txt"));

    // 缺失 ⇒ FS_STALE_VERSION。
    let err = fault(fs.delete_file(&resolved(&fs, "ghost.txt"), None, None, None));
    expect_code(
        &err,
        FsErrorCode::FsStaleVersion,
        &["cannot delete", "file changed since it was read"],
    );

    // 非普通文件（目录）⇒ FS_NOT_REGULAR_FILE。
    tmp.mkdir("dir");
    let err = fault(fs.delete_file(&resolved(&fs, "dir"), None, None, None));
    expect_code(
        &err,
        FsErrorCode::FsNotRegularFile,
        &["cannot delete", "not a regular file"],
    );
    assert!(tmp.exists("dir"));

    // 正确版本守卫才删。
    fs.delete_file(&target, Some(&version), None, None)
        .expect("delete with a fresh version");
    assert!(!tmp.exists("doc.txt"));

    // 二进制旧内容 ⇒ before = None。
    tmp.write("bin.dat", b"a\x00b");
    let outcome = fs
        .delete_file(&resolved(&fs, "bin.dat"), None, None, None)
        .expect("delete a binary file");
    assert_eq!(outcome.before, None);

    // 超过独占上界 ⇒ before = None（bound = 8，旧内容 8 字节 >= 8）。
    let small = local_with(&tmp, 8);
    tmp.write_text("big.txt", "12345678");
    let outcome = small
        .delete_file(&resolved(&small, "big.txt"), None, None, None)
        .expect("delete a big file");
    assert_eq!(outcome.before, None);
    // 界内 ⇒ before 在场。
    tmp.write_text("small.txt", "abc");
    let outcome = small
        .delete_file(&resolved(&small, "small.txt"), None, None, None)
        .expect("delete a small file");
    assert_eq!(outcome.before.as_deref(), Some("abc"));
}

#[test]
fn p107_b64_delete_failure_and_cancel() {
    let tmp = TmpDir::new("b64");
    let fs = local_at(&tmp);

    // 预置取消：删除检查点在移除前 ⇒ FS_ABORTED + delete aborted，文件仍在。
    tmp.write_text("doc.txt", "keep");
    let target = resolved(&fs, "doc.txt");
    let token = cancelled();
    expect_code(
        &fault(fs.delete_file(&target, None, Some(&token), None)),
        FsErrorCode::FsAborted,
        &["delete aborted"],
    );
    assert_eq!(tmp.read_text("doc.txt"), "keep");

    // 真实删除失败：/proc/version 是普通文件，但 procfs 的 unlink 恒 EPERM（root 也一样）⇒
    // FS_PERMISSION_DENIED + cannot delete "<display>": <原错>；源仍在。
    let proc_source = Path::new("/proc/version");
    assert!(
        proc_source.exists(),
        "the Linux procfs probe source (/proc/version) is required"
    );
    let probe = fs
        .resolve("/proc/version", None, None)
        .expect("resolve the procfs probe");
    let err = fault(fs.delete_file(&probe, None, None, None));
    assert_eq!(
        err.code,
        FsErrorCode::FsPermissionDenied,
        "an EPERM delete maps to FS_PERMISSION_DENIED: {err}"
    );
    assert!(
        err.message.starts_with("cannot delete \"/proc/version\":"),
        "{}",
        err.message
    );
    assert!(proc_source.exists(), "the probe source is still there");
}

#[test]
fn p107_b65_move_guards() {
    let tmp = TmpDir::new("b65");
    let fs = local_at(&tmp);
    tmp.write_text("src.txt", "source");
    tmp.write_text("dst.txt", "destination");
    tmp.mkdir("dir");
    let src = resolved(&fs, "src.txt");
    let dst = resolved(&fs, "dst.txt");

    // 同靶 ⇒ FS_SAME_TARGET（消息 cannot move "<display>" to itself）。
    let same = fault(fs.move_file(&src, &src, &MoveOptions::default(), None, None));
    expect_code(
        &same,
        FsErrorCode::FsSameTarget,
        &["cannot move", "to itself"],
    );

    // 源守卫：缺失 ⇒ FS_STALE_VERSION。
    let ghost = resolved(&fs, "ghost.txt");
    let err = fault(fs.move_file(&ghost, &dst, &MoveOptions::default(), None, None));
    expect_code(
        &err,
        FsErrorCode::FsStaleVersion,
        &["cannot move", "file changed since it was read"],
    );

    // 源守卫：版本不符 ⇒ FS_STALE_VERSION。
    let options = MoveOptions {
        expected_source: Some(FsVersion::new("1:2:3:4:5")),
        ..MoveOptions::default()
    };
    let err = fault(fs.move_file(&src, &dst, &options, None, None));
    expect_code(
        &err,
        FsErrorCode::FsStaleVersion,
        &["cannot move", "file changed since it was read"],
    );

    // 源守卫：非普通文件 ⇒ FS_NOT_REGULAR_FILE。
    let dir = resolved(&fs, "dir");
    let err = fault(fs.move_file(&dir, &dst, &MoveOptions::default(), None, None));
    expect_code(
        &err,
        FsErrorCode::FsNotRegularFile,
        &["cannot move", "not a regular file"],
    );

    // 目标守卫：createIfAbsent 撞已有 ⇒ FS_NOT_OBSERVED。
    let options = MoveOptions {
        expected_destination: Some(FsWriteIntent::CreateIfAbsent),
        ..MoveOptions::default()
    };
    let err = fault(fs.move_file(&src, &dst, &options, None, None));
    expect_code(
        &err,
        FsErrorCode::FsNotObserved,
        &["cannot overwrite existing", "without reading it first"],
    );

    // 目标守卫：replaceIfVersion 版本不符 ⇒ FS_STALE_VERSION。
    let options = MoveOptions {
        expected_destination: Some(FsWriteIntent::ReplaceIfVersion {
            version: FsVersion::new("1:2:3:4:5"),
        }),
        ..MoveOptions::default()
    };
    let err = fault(fs.move_file(&src, &dst, &options, None, None));
    expect_code(
        &err,
        FsErrorCode::FsStaleVersion,
        &["cannot write", "file changed since it was read"],
    );

    // 两侧都未改。
    assert_eq!(tmp.read_text("src.txt"), "source");
    assert_eq!(tmp.read_text("dst.txt"), "destination");
}

#[test]
fn p107_b66_move_publish_then_remove() {
    let tmp = TmpDir::new("b66");
    let fs = local_at(&tmp);

    // 正常移动：权限位与行尾取源；源被删掉。
    let src_path = tmp.write("src.txt", b"one\r\ntwo\r\n");
    stdfs::set_permissions(&src_path, stdfs::Permissions::from_mode(0o640)).expect("chmod 0o640");
    let src = resolved(&fs, "src.txt");
    let dst = resolved(&fs, "out/dst.txt");
    let outcome = fs
        .move_file(&src, &dst, &MoveOptions::default(), None, None)
        .expect("move");
    assert!(outcome.source_deleted);
    assert_eq!(outcome.source_failure, None);
    assert_eq!(
        tmp.read("out/dst.txt"),
        b"one\r\ntwo\r\n",
        "the source line-ending style is carried to the destination"
    );
    let mode = stdfs::metadata(tmp.path("out/dst.txt"))
        .expect("stat the destination")
        .mode()
        & 0o777;
    assert_eq!(mode, 0o640, "the source permission bits are carried");
    assert!(!tmp.exists("src.txt"), "the source is removed");

    // 注入删源失败：/proc/version 是普通文件、可读，但 unlink 恒 EPERM ⇒ 仍 Ok、source_deleted = false、
    // 目标已发布、源仍在（I16）。
    let proc_source = Path::new("/proc/version");
    assert!(
        proc_source.exists(),
        "the Linux procfs probe source (/proc/version) is required"
    );
    let proc_target = fs
        .resolve("/proc/version", None, None)
        .expect("resolve the procfs probe");
    let dest = resolved(&fs, "proc-copy.txt");
    let outcome = fs
        .move_file(&proc_target, &dest, &MoveOptions::default(), None, None)
        .unwrap_or_else(|err| panic!("a source that cannot be removed is not an error: {err}"));
    assert!(!outcome.source_deleted, "source_deleted is false");
    let failure = outcome
        .source_failure
        .expect("source_failure accompanies source_deleted == false");
    assert_eq!(failure.code, FsErrorCode::FsPermissionDenied, "{failure:?}");
    assert!(
        failure
            .message
            .starts_with("cannot delete \"/proc/version\":"),
        "{}",
        failure.message
    );
    assert!(tmp.exists("proc-copy.txt"), "the destination is published");
    assert_eq!(
        tmp.read("proc-copy.txt"),
        stdfs::read("/proc/version").expect("read the probe source"),
        "the destination holds the source content"
    );
    assert!(proc_source.exists(), "the source is still there");

    // 入口处拦截：预置取消 ⇒ FS_ABORTED + move aborted，两侧都不动（预置令牌在 `mutate.rs` 的入口
    // `check_aborted("move", …)` 就已命中，提交点那次检查被短路 —— 提交点检查目前无用例覆盖）。
    tmp.write_text("a.txt", "alpha");
    let src = resolved(&fs, "a.txt");
    let dst = resolved(&fs, "b.txt");
    let token = cancelled();
    expect_code(
        &fault(fs.move_file(&src, &dst, &MoveOptions::default(), Some(&token), None)),
        FsErrorCode::FsAborted,
        &["move aborted"],
    );
    assert!(tmp.exists("a.txt"), "the source is untouched");
    assert!(!tmp.exists("b.txt"), "the destination is not created");
}

#[test]
fn p107_b67_move_outcome() {
    let tmp = TmpDir::new("b67");
    let fs = local_at(&tmp);

    // 一次正常移动的四组字段。
    let src_path = tmp.write("src.txt", b"a\r\nb\r\n");
    stdfs::set_permissions(&src_path, stdfs::Permissions::from_mode(0o600)).expect("chmod 0o600");
    let src = resolved(&fs, "src.txt");
    let dst = resolved(&fs, "dst.txt");
    let outcome = fs
        .move_file(&src, &dst, &MoveOptions::default(), None, None)
        .expect("move");
    assert_eq!(
        outcome.source_before.as_deref(),
        Some("a\nb\n"),
        "source_before is the LF-normalized source text"
    );
    assert_eq!(outcome.destination.operation, WriteOperation::Create);
    assert_eq!(outcome.destination.before, None);
    assert_eq!(outcome.destination.after, "a\nb\n");
    assert_version_shape(outcome.destination.version.as_str());
    assert!(outcome.source_deleted);
    assert_eq!(outcome.source_failure, None);
    assert_eq!(tmp.read("dst.txt"), b"a\r\nb\r\n");

    // 带 hunks 的移动：补丁应用于源文本再发布。
    tmp.write_text("patch-src.txt", "one\ntwo\nthree\n");
    let src = resolved(&fs, "patch-src.txt");
    let dst = resolved(&fs, "patch-dst.txt");
    let options = MoveOptions {
        hunks: Some(vec![hunk(Some("one"), &["two"], &["TWO"])]),
        ..MoveOptions::default()
    };
    let outcome = fs
        .move_file(&src, &dst, &options, None, None)
        .expect("move with hunks");
    assert_eq!(outcome.source_before.as_deref(), Some("one\ntwo\nthree\n"));
    assert_eq!(outcome.destination.after, "one\nTWO\nthree\n");
    assert_eq!(tmp.read_text("patch-dst.txt"), "one\nTWO\nthree\n");
    assert!(!tmp.exists("patch-src.txt"));

    // 移到已有目标 ⇒ operation = Update + `before` = 目标旧内容（LF 归一）。
    tmp.write("existing.txt", b"old\r\ndst\r\n");
    tmp.write_text("mover.txt", "new\n");
    let src = resolved(&fs, "mover.txt");
    let dst = resolved(&fs, "existing.txt");
    let outcome = fs
        .move_file(&src, &dst, &MoveOptions::default(), None, None)
        .expect("move over an existing file");
    assert_eq!(outcome.destination.operation, WriteOperation::Update);
    assert_eq!(outcome.destination.before.as_deref(), Some("old\ndst\n"));
    assert_eq!(outcome.destination.after, "new\n");
    assert_eq!(tmp.read_text("existing.txt"), "new\n");
    assert!(!tmp.exists("mover.txt"));

    // hunks 失配 ⇒ FS_PATCH_MISMATCH（消息带 hunk 行号与 stage），两侧都不动。
    tmp.write_text("m1.txt", "alpha\nbeta\n");
    let src = resolved(&fs, "m1.txt");
    let dst = resolved(&fs, "m2.txt");
    let options = MoveOptions {
        hunks: Some(vec![hunk(Some("missing anchor"), &["beta"], &["BETA"])]),
        ..MoveOptions::default()
    };
    let err = fault(fs.move_file(&src, &dst, &options, None, None));
    assert_eq!(err.code, FsErrorCode::FsPatchMismatch, "{err}");
    assert!(err.message.contains("cannot patch"), "{}", err.message);
    assert!(
        err.message.contains("hunk at patch line 2"),
        "{}",
        err.message
    );
    assert!(err.message.contains("(context)"), "{}", err.message);
    assert!(tmp.exists("m1.txt"), "the source is untouched");
    assert!(!tmp.exists("m2.txt"), "the destination is not created");
}

#[test]
fn p107_b68_patch_text() {
    let tmp = TmpDir::new("b68");
    let fs = local_at(&tmp);
    tmp.write_text("doc.txt", "line one\nline two\nline three\n");
    let target = resolved(&fs, "doc.txt");
    let version = fs
        .stat(&target, None)
        .expect("stat")
        .expect("present")
        .version;
    let hunks = vec![hunk(Some("line one"), &["line two"], &["line TWO"])];

    // 成功：应用 hunks；before / after LF 归一；version 变化。
    let outcome = fs
        .patch_text(&target, &hunks, Some(&version), None, None)
        .expect("patch");
    assert_eq!(outcome.before, "line one\nline two\nline three\n");
    assert_eq!(outcome.after, "line one\nline TWO\nline three\n");
    assert_ne!(outcome.version, version);
    assert_version_shape(outcome.version.as_str());
    assert_eq!(tmp.read_text("doc.txt"), "line one\nline TWO\nline three\n");

    // 版本不符 ⇒ FS_STALE_VERSION（守卫先于匹配；文件不变）。
    let stale = FsVersion::new("1:2:3:4:5");
    let err = fault(fs.patch_text(&target, &hunks, Some(&stale), None, None));
    expect_code(
        &err,
        FsErrorCode::FsStaleVersion,
        &["cannot patch", "file changed since it was read"],
    );
    assert_eq!(tmp.read_text("doc.txt"), "line one\nline TWO\nline three\n");

    // 失配（context 锚）⇒ FS_PATCH_MISMATCH + 消息带 hunk 行号与 stage。
    let current = fs
        .stat(&target, None)
        .expect("stat")
        .expect("present")
        .version;
    let bad_context = vec![hunk(Some("no such anchor"), &["line two"], &["X"])];
    let err = fault(fs.patch_text(&target, &bad_context, Some(&current), None, None));
    assert_eq!(err.code, FsErrorCode::FsPatchMismatch, "{err}");
    assert!(err.message.contains("cannot patch"), "{}", err.message);
    assert!(
        err.message.contains("hunk at patch line 2"),
        "{}",
        err.message
    );
    assert!(err.message.contains("(context)"), "{}", err.message);
    assert_eq!(tmp.read_text("doc.txt"), "line one\nline TWO\nline three\n");

    // 失配（oldLines）⇒ 同码 + stage oldLines。
    let bad_lines = vec![hunk(Some("line one"), &["line nope"], &["X"])];
    let err = fault(fs.patch_text(&target, &bad_lines, Some(&current), None, None));
    assert_eq!(err.code, FsErrorCode::FsPatchMismatch, "{err}");
    assert!(
        err.message.contains("hunk at patch line 2"),
        "{}",
        err.message
    );
    assert!(err.message.contains("(oldLines)"), "{}", err.message);
    assert_eq!(tmp.read_text("doc.txt"), "line one\nline TWO\nline three\n");

    // 预置取消 ⇒ FS_ABORTED + patch aborted，文件不变（发布前检查点）。
    let token = cancelled();
    expect_code(
        &fault(fs.patch_text(&target, &hunks, None, Some(&token), None)),
        FsErrorCode::FsAborted,
        &["patch aborted"],
    );
    assert_eq!(tmp.read_text("doc.txt"), "line one\nline TWO\nline three\n");

    // CRLF 文件：按原行尾风格写回。
    tmp.write("crlf.txt", b"a\r\nb\r\n");
    let crlf = resolved(&fs, "crlf.txt");
    let outcome = fs
        .patch_text(&crlf, &[hunk(Some("a"), &["b"], &["B"])], None, None, None)
        .expect("patch a CRLF file");
    assert_eq!(outcome.before, "a\nb\n");
    assert_eq!(outcome.after, "a\nB\n");
    assert_eq!(tmp.read("crlf.txt"), b"a\r\nB\r\n");
}
