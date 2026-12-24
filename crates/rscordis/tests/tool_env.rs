//! 工具查找的进程环境读取（`ToolLocator::from_env`）。
//!
//! 这个文件只放一个用例：它改进程环境变量，和同二进制里的其它用例并行会互相踩。

mod support;

use rscordis::tools::wkg::{ToolLocator, WkgTransport, CORDIS_WKG};
use rscordis::tools::ToolErrorKind;

#[test]
fn tool_locator_reads_cordis_wkg_and_path_from_the_environment() {
    let fake = support::fake_wkg("ok");
    let original_cordis = std::env::var_os(CORDIS_WKG);
    let original_path = std::env::var_os("PATH");

    // 1. CORDIS_WKG 指绝对路径 → 用它。
    std::env::set_var(CORDIS_WKG, &fake);
    let locator = ToolLocator::from_env();
    assert_eq!(locator.locate().expect("located"), fake);
    let transport = WkgTransport::discover(&locator).expect("discover");
    assert_eq!(transport.program(), fake.as_path());

    // 2. 没有 CORDIS_WKG 时在 PATH 上找。
    std::env::remove_var(CORDIS_WKG);
    std::env::set_var("PATH", support::fake_wkg_dir());
    let locator = ToolLocator::from_env();
    assert_eq!(
        locator.locate().expect("located on PATH"),
        support::fake_wkg_dir().join("wkg")
    );
    // 找到的是能跑的工具（假 wkg 的 ok 变体报 0.16.3，在支持的 0.16.x 线上）。
    let transport = WkgTransport::discover(&locator).expect("discover");
    let version = transport.version().expect("version");
    assert_eq!((version.version.major, version.version.minor), (0, 16));

    // 3. 版本线定在次版本上（`0.16.x`）：0.17.x 不在线上 → VersionUnsupported。
    std::env::set_var("FAKE_WKG_VERSION", "0.17.0");
    std::env::set_var("PATH", support::fake_wkg_dir());
    let locator = ToolLocator::from_env();
    let transport = WkgTransport::discover(&locator).expect("discover");
    let error = transport
        .version()
        .expect_err("0.17.0 is off the 0.16.x line");
    assert_eq!(error.kind, ToolErrorKind::VersionUnsupported);
    assert!(error.stderr.contains("0.17.0"), "{}", error.stderr);
    std::env::remove_var("FAKE_WKG_VERSION");

    // 4. 空 PATH 又没有 CORDIS_WKG → 找不到（转译成 plugin.tool_missing / 退出 5）。
    let empty = support::TempDir::new("env-empty-path");
    std::env::set_var("PATH", empty.path());
    let locator = ToolLocator::from_env();
    let error = WkgTransport::discover(&locator).expect_err("no tool on an empty PATH");
    let cli =
        rscordis::tools::translate_tool_error(rscordis::tools::ToolOperation::Pull, None, &error);
    assert_eq!(cli.code(), rscordis::error::TOOL_MISSING);
    assert_eq!(cli.exit_code(), 5);

    // 还原环境。
    match original_path {
        Some(value) => std::env::set_var("PATH", value),
        None => std::env::remove_var("PATH"),
    }
    match original_cordis {
        Some(value) => std::env::set_var(CORDIS_WKG, value),
        None => std::env::remove_var(CORDIS_WKG),
    }
}
