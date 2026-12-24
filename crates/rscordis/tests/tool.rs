//! `wkg` 适配器的用例（假 `wkg` 五情形 + 转译表）：缺失 / 版本不符 / 非 0 / 超时 / 落成 0 或 2 个文件，
//! 逐条断言 CLI 码与退出码（T2 的 ①）。

mod support;

use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use semver::Version;

use rscordis::error;
use rscordis::tools::wkg::{
    artifact_name, ToolLocator, WkgTransport, DEFAULT_TIMEOUT_SECS, SUPPORTED_VERSION_LINE,
};
use rscordis::tools::{
    translate_pull_error, translate_tool_error, PullError, ToolErrorKind, ToolOperation, Transport,
};

const REFERENCE: &str = "ghcr.io/casper-mars/helloworld:0.1.0";

fn locator_for(mode: &str) -> ToolLocator {
    ToolLocator::from_parts(Some(support::fake_wkg(mode)), None)
}

fn transport_for(mode: &str) -> WkgTransport {
    WkgTransport::discover(&locator_for(mode)).expect("fake wkg is located")
}

#[test]
fn locator_uses_cordis_wkg_else_path() {
    let fake = support::fake_wkg("ok");
    let locator = ToolLocator::from_parts(Some(fake.clone()), None);
    assert_eq!(locator.locate().expect("located"), fake);

    // PATH 上有 wkg 就找到它（不需要 CORDIS_WKG）。
    let dir = support::fake_wkg_dir();
    let path = OsString::from(dir.to_str().expect("utf8"));
    let locator = ToolLocator::from_parts(None, Some(&path));
    assert_eq!(locator.locate().expect("located"), dir.join("wkg"));

    // 相对路径的 CORDIS_WKG 不认（§7.4：CORDIS_WKG 指定绝对路径）。
    let locator = ToolLocator::from_parts(Some(PathBuf::from("wkg")), None);
    let error = locator.locate().expect_err("relative path is rejected");
    assert_eq!(error.kind, ToolErrorKind::Missing);

    // 空 PATH 又没有 CORDIS_WKG → Missing。
    let empty = support::TempDir::new("empty-path");
    let path = OsString::from(empty.path().to_str().expect("utf8"));
    let locator = ToolLocator::from_parts(None, Some(&path));
    assert_eq!(
        locator.locate().expect_err("not found").kind,
        ToolErrorKind::Missing
    );
}

#[test]
fn missing_tool_translates_to_tool_missing_exit_5() {
    let locator = ToolLocator::from_parts(Some(PathBuf::from("not-absolute")), None);
    let error = WkgTransport::discover(&locator).expect_err("no tool");
    assert_eq!(error.kind, ToolErrorKind::Missing);
    let cli = translate_tool_error(ToolOperation::Pull, Some(REFERENCE), &error);
    assert_eq!(cli.code(), error::TOOL_MISSING);
    assert_eq!(cli.exit_code(), 5);
    let message = cli.message();
    assert!(message.contains("wkg"), "{message}");
    assert!(message.contains(SUPPORTED_VERSION_LINE), "{message}");
    assert!(message.contains("CORDIS_WKG"), "{message}");
}

#[test]
fn version_ok_is_parsed_and_cached() {
    let transport = transport_for("ok");
    let version = transport.version().expect("version");
    assert_eq!(version.version, Version::new(0, 16, 3));
    assert!(version.raw.contains("wkg 0.16.3"), "{}", version.raw);
    // 第二次读缓存（同一个结论）。
    assert_eq!(transport.version().expect("cached"), version);
}

#[test]
fn version_mismatch_translates_to_tool_version_exit_5() {
    let transport = transport_for("version-mismatch");
    let error = transport
        .version()
        .expect_err("1.2.3 is off the 0.16.x line");
    assert_eq!(error.kind, ToolErrorKind::VersionUnsupported);
    assert_eq!(
        error.exit, None,
        "版本不符不是进程退出码（与 ToolError 的字段文档一致）"
    );
    let cli = translate_tool_error(ToolOperation::VersionCheck, None, &error);
    assert_eq!(cli.code(), error::TOOL_VERSION);
    assert_eq!(cli.exit_code(), 5);
    assert!(cli.message().contains("1.2.3"), "{}", cli.message());
    assert!(
        cli.message().contains(SUPPORTED_VERSION_LINE),
        "{}",
        cli.message()
    );
}

#[test]
fn version_check_nonzero_translates_to_tool_failed_exit_5() {
    let transport = transport_for("version-fail");
    let error = transport.version().expect_err("exit 3");
    assert_eq!(error.kind, ToolErrorKind::Failed);
    assert_eq!(error.exit, Some(3));
    let cli = translate_tool_error(ToolOperation::VersionCheck, None, &error);
    assert_eq!(cli.code(), error::TOOL_FAILED);
    assert_eq!(cli.exit_code(), 5);
    let message = cli.message();
    assert!(message.contains("wkg --version"), "{message}");
    assert!(message.contains("exit code 3"), "{message}");
    assert!(message.contains("cannot report version"), "{message}");
}

#[test]
fn default_timeout_is_120_seconds_and_injectable() {
    assert_eq!(DEFAULT_TIMEOUT_SECS, 120);
    let transport = transport_for("ok");
    assert_eq!(transport.timeout(), Duration::from_secs(120));
    let short = transport.with_timeout(Duration::from_millis(250));
    assert_eq!(short.timeout(), Duration::from_millis(250));
}

#[test]
fn pull_success_leaves_exactly_one_wasm_and_returns_it() {
    let temp = support::TempDir::new("pull-ok");
    let transport = transport_for("ok");
    let path = transport.pull(REFERENCE, temp.path()).expect("pull okay");
    assert_eq!(path, temp.path().join("helloworld.wasm"));
    assert_eq!(
        fs::read(&path).expect("read pulled file"),
        b"fake-component-bytes"
    );
    let wasm = fs::read_dir(temp.path())
        .expect("list dir")
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "wasm")
        })
        .count();
    assert_eq!(wasm, 1, "拉完目录里恰好一个 .wasm");
}

#[test]
fn pull_nonzero_translates_to_source_unreachable_exit_5() {
    let temp = support::TempDir::new("pull-fail");
    let transport = transport_for("pull-fail");
    let error = transport.pull(REFERENCE, temp.path()).expect_err("exits 1");
    let PullError::Tool(tool_error) = &error else {
        panic!("expected a tool error, got {error:?}");
    };
    assert_eq!(tool_error.kind, ToolErrorKind::Failed);
    assert_eq!(tool_error.exit, Some(1));
    assert_eq!(tool_error.stderr.lines().count(), 5);

    let cli = translate_pull_error(REFERENCE, &error);
    assert_eq!(cli.code(), error::SOURCE_UNREACHABLE);
    assert_eq!(cli.exit_code(), 5);
    let message = cli.message();
    assert!(message.contains(REFERENCE), "{message}");
    for line in 1..=3 {
        assert!(
            message.contains(&format!("error line {line}")),
            "消息要带 stderr 前 3 行：{message}"
        );
    }
    assert!(
        !message.contains("error line 4"),
        "消息只带前 3 行：{message}"
    );
    assert!(message.contains("offline"), "{message}");
    assert!(message.contains("--vendor"), "{message}");
    let detail = cli.detail().expect("完整 stderr 只在 --verbose 下打");
    assert!(detail.contains("error line 5"), "{detail}");
}

#[test]
fn pull_zero_files_is_package_invalid_exit_4() {
    let temp = support::TempDir::new("pull-zero");
    let transport = transport_for("zero-files");
    let error = transport
        .pull(REFERENCE, temp.path())
        .expect_err("no .wasm");
    let cli = translate_pull_error(REFERENCE, &error);
    assert_eq!(cli.code(), error::PACKAGE_INVALID);
    assert_eq!(cli.exit_code(), 4);
    let message = cli.message();
    assert!(
        message.contains("expected exactly one `.wasm`"),
        "{message}"
    );
    assert!(message.contains("0 `.wasm`"), "{message}");
    assert!(message.contains(REFERENCE), "{message}");
    assert!(cli.detail().is_some(), "目录清单只在 --verbose 下打");
}

#[test]
fn pull_two_files_is_package_invalid_exit_4() {
    let temp = support::TempDir::new("pull-two");
    let transport = transport_for("two-files");
    let error = transport
        .pull(REFERENCE, temp.path())
        .expect_err("two .wasm");
    let PullError::Artifacts { found, .. } = &error else {
        panic!("expected an artifacts error, got {error:?}");
    };
    assert_eq!(found, &vec!["a.wasm".to_owned(), "b.wasm".to_owned()]);
    let cli = translate_pull_error(REFERENCE, &error);
    assert_eq!(cli.code(), error::PACKAGE_INVALID);
    assert_eq!(cli.exit_code(), 4);
    let message = cli.message();
    assert!(message.contains("2 `.wasm`"), "{message}");
    assert!(message.contains("a.wasm"), "{message}");
    assert!(message.contains("b.wasm"), "{message}");
    assert!(
        message.contains("expected exactly one `.wasm`"),
        "{message}"
    );
}

#[test]
fn pull_timeout_translates_to_source_unreachable_exit_5() {
    let temp = support::TempDir::new("pull-timeout");
    let transport = transport_for("timeout").with_timeout(Duration::from_secs(1));
    let error = transport.pull(REFERENCE, temp.path()).expect_err("timeout");
    let PullError::Tool(tool_error) = &error else {
        panic!("expected a tool error, got {error:?}");
    };
    assert_eq!(tool_error.kind, ToolErrorKind::Timeout);
    assert_eq!(tool_error.timeout, Some(Duration::from_secs(1)));
    let cli = translate_pull_error(REFERENCE, &error);
    assert_eq!(cli.code(), error::SOURCE_UNREACHABLE);
    assert_eq!(cli.exit_code(), 5);
    let message = cli.message();
    assert!(message.contains("timed out after 1s"), "{message}");
    assert!(message.contains(REFERENCE), "{message}");
    assert!(message.contains("offline"), "{message}");
}

#[test]
fn push_success_reports_manifest_digest() {
    let temp = support::TempDir::new("push-ok");
    let component = temp.join("helloworld.wasm");
    fs::write(&component, b"fake-component-bytes").expect("write component");
    let transport = transport_for("ok");
    let pushed = transport.push(REFERENCE, &component).expect("push okay");
    assert_eq!(pushed.reference, REFERENCE);
    let digest = pushed.digest.expect("digest from wkg output");
    assert!(digest.starts_with("sha256:"), "{digest}");
    assert_eq!(digest.len(), "sha256:".len() + 64);
}

#[test]
fn push_nonzero_translates_to_tool_failed_exit_5() {
    let temp = support::TempDir::new("push-fail");
    let component = temp.join("helloworld.wasm");
    fs::write(&component, b"fake-component-bytes").expect("write component");
    let transport = transport_for("push-fail");
    let error = transport.push(REFERENCE, &component).expect_err("exits 2");
    assert_eq!(error.kind, ToolErrorKind::Failed);
    assert_eq!(error.exit, Some(2));

    let cli = translate_tool_error(ToolOperation::Push, Some(REFERENCE), &error);
    assert_eq!(cli.code(), error::TOOL_FAILED);
    assert_eq!(cli.exit_code(), 5);
    let message = cli.message();
    assert!(message.contains("wkg"), "{message}");
    assert!(message.contains("exit code 2"), "{message}");
    assert!(message.contains("error line 1"), "{message}");
    assert!(message.contains("error line 3"), "{message}");
    assert!(
        !message.contains("error line 4"),
        "消息只带前 3 行：{message}"
    );
    let detail = cli.detail().expect("完整 stderr 只在 --verbose 下打");
    assert!(detail.contains("error line 5"), "{detail}");
}

#[test]
fn push_timeout_translates_to_tool_failed_exit_5() {
    let temp = support::TempDir::new("push-timeout");
    let component = temp.join("helloworld.wasm");
    fs::write(&component, b"fake-component-bytes").expect("write component");
    let transport = transport_for("timeout").with_timeout(Duration::from_secs(1));
    let error = transport.push(REFERENCE, &component).expect_err("timeout");
    let cli = translate_tool_error(ToolOperation::Push, Some(REFERENCE), &error);
    assert_eq!(cli.code(), error::TOOL_FAILED);
    assert_eq!(cli.exit_code(), 5);
    let message = cli.message();
    assert!(message.contains("wkg oci push"), "{message}");
    assert!(message.contains("timed out after 1s"), "{message}");
}

#[test]
fn pull_argv_is_an_argument_array_not_a_shell_string() {
    assert_eq!(artifact_name(REFERENCE), "helloworld");
    let digest_ref = format!("ghcr.io/casper-mars/helloworld@sha256:{}", "a".repeat(64));
    assert_eq!(artifact_name(&digest_ref), "helloworld");
    assert_eq!(
        artifact_name("registry.internal:5000/team/hello.v2:1.0.0"),
        "hello.v2"
    );
    assert_eq!(artifact_name("^^^"), "component");

    // ref 里带 shell 元字符：不经 shell 就不会被执行；文件名把元字符滤掉。
    let temp = support::TempDir::new("pull-no-shell");
    let transport = transport_for("ok");
    let reference = "ghcr.io/casper-mars/hello;touch:0.1.0";
    let path = transport.pull(reference, temp.path()).expect("pull okay");
    assert_eq!(path, temp.path().join("hellotouch.wasm"));
    assert!(path.is_file());
    assert!(!temp.join("pwned").exists());
}

#[test]
fn timeout_is_wall_clock_bounded_even_when_a_grandchild_holds_the_pipes() {
    // 假 wkg 的 timeout-orphan 变体：派生一个握着 stdout / stderr 的 sleep 5 后台进程再 exec 长睡。
    // 父进程被 kill 之后管道不会立刻关；读者线程有 READER_GRACE_SECS 上限，所以总时长约
    // 「1 s 超时 + 1 s 收尾」，不会等到孙子进程 5 s 后才回来。
    let temp = support::TempDir::new("pull-orphan");
    let transport = transport_for("timeout-orphan").with_timeout(Duration::from_secs(1));
    let started = Instant::now();
    let error = transport.pull(REFERENCE, temp.path()).expect_err("timeout");
    let elapsed = started.elapsed();
    let PullError::Tool(tool_error) = &error else {
        panic!("expected a tool error, got {error:?}");
    };
    assert_eq!(tool_error.kind, ToolErrorKind::Timeout);
    let cli = translate_pull_error(REFERENCE, &error);
    assert_eq!(cli.code(), error::SOURCE_UNREACHABLE);
    assert_eq!(cli.exit_code(), 5);
    assert!(
        cli.message().contains("timed out after 1s"),
        "{}",
        cli.message()
    );
    assert!(
        elapsed >= Duration::from_secs(1),
        "至少等到超时：{elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(4),
        "读者线程有上限（约 1 s 超时 + 1 s READER_GRACE），不该等孙子进程 5 s：{elapsed:?}"
    );
}
