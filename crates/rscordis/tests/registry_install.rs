//! 注册来源（T7 / M5 方案 §7.1 第 4–8 行、§7.4、§8.1 步 3–5、§5.7）：`add <name>@<ver>` 解析到 ref →
//! `wkg oci pull`（假 `wkg`，不连网）→ 包与摘要校验 → 落盘 / 启用，锁里记 `source.kind: registry` +
//! `source.ref`；工具失败按 §7.3 转译。
//!
//! 覆盖验收 15（私有 registry）与 §7.3 的来源 / 工具码；真实 `wkg` / GHCR 端到端归 T10。

mod support;

use std::fs;
use std::path::{Path, PathBuf};

use cordis_plugin_store::{Entries, Home, Lock};

/// 假 `wkg` 的某个变体（`ok` / `pull-fail` / `zero-files` / `two-files` / `version-mismatch`）。
fn fake(mode: &str) -> PathBuf {
    support::fake_wkg(mode)
}

/// 一个空 home（`--home <临时目录>`，不建任何文件）。
fn fresh_home(label: &str) -> (support::TempDir, Home) {
    let temp = support::TempDir::new(label);
    let home_dir = temp.join("home");
    let home = support::home_at(&home_dir);
    (temp, home)
}

/// 一份合法的 hello 组件包（清单嵌进 `cordis.manifest` 段，`digest` 算对）写到临时文件。
fn hello_package(temp: &support::TempDir) -> PathBuf {
    let bytes = support::pack_plugin(&support::hello_plugin_dir(), &[], None);
    let path = temp.join("hello-package.wasm");
    fs::write(&path, bytes).expect("write package");
    path
}

/// 假 `wkg` 的环境变量：工具路径 + `FAKE_WKG_SOURCE`（把合法组件拷到 `-o`）+ `FAKE_WKG_TRACE`
/// （把每次调用的 argv 追加进一个文件）。
fn wkg_env(program: &str, package: &str, trace: &str) -> Vec<(String, String)> {
    vec![
        ("CORDIS_WKG".to_owned(), program.to_owned()),
        ("FAKE_WKG_SOURCE".to_owned(), package.to_owned()),
        ("FAKE_WKG_TRACE".to_owned(), trace.to_owned()),
    ]
}

/// 读 trace 文件（不存在 = 空）；每行一次 `wkg` 调用的 argv。
fn trace_lines(path: &Path) -> Vec<String> {
    match fs::read_to_string(path) {
        Ok(text) => text.lines().map(str::to_owned).collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("cannot read trace {}: {error}", path.display()),
    }
}

/// 验收 15 ①：私有 registry 来源装成功（`--registry` 走 `ref_template` 拼 ref）：退出 0、进 store、
/// 启用、锁里 `source.kind=registry` 且 `source.ref` 指向拼出来的 ref；`list` 显示已装；`wkg` 收到
/// 的 argv 是 `oci pull <ref> -o <home>/.tmp/add/hello.wasm`。
#[test]
fn private_registry_install_with_flag_lands_in_store_and_lock() {
    let (temp, home) = fresh_home("registry-flag");
    let package = hello_package(&temp);
    let trace = temp.join("wkg-trace.log");
    let reference = "registry.internal/team/hello:0.1.0";
    let env = wkg_env(
        fake("ok").to_str().unwrap(),
        package.to_str().unwrap(),
        trace.to_str().unwrap(),
    );
    let run = support::run_cli_env(
        &home,
        &[
            "plugin",
            "add",
            "hello@0.1.0",
            "--registry",
            "registry.internal/team",
            "--yes",
        ],
        &env,
    );
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("installed hello@0.1.0"),
        "stderr: {}",
        run.stderr
    );
    assert!(run.stderr.contains("probe:        ok"), "{}", run.stderr);
    assert!(
        run.stderr
            .contains("registry.internal/team/hello:0.1.0 (registry)"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("entry:        id=hello enabled=true"));
    assert!(run.stdout.is_empty(), "stdout: {}", run.stdout);

    // store：两个文件（manifest.yaml + 清单 entry 指的组件），拉下来的临时文件不留在 store 里。
    let store_dir = home.version_dir("hello", "0.1.0");
    let mut stored: Vec<String> = fs::read_dir(&store_dir)
        .expect("read store dir")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    stored.sort();
    assert_eq!(
        stored,
        vec!["hello.wasm".to_owned(), "manifest.yaml".to_owned()]
    );
    assert_eq!(
        fs::read(store_dir.join("hello.wasm")).expect("stored component"),
        fs::read(&package).expect("pulled package"),
        "store 里存原始组件（含 cordis.manifest 段的拉回来的字节）"
    );
    assert!(
        !home.tmp_dir().join("add").exists(),
        "提交后 .tmp/add 不该残留"
    );

    // 锁：active、source kind / ref（原样）都记对。
    let lock = Lock::load(&home.lock_file()).expect("lock parses");
    let plugin = lock.plugin("hello").expect("lock has hello");
    assert_eq!(plugin.active.as_deref(), Some("0.1.0"));
    assert_eq!(plugin.installed.len(), 1);
    let installed = &plugin.installed[0];
    assert_eq!(installed.source.kind.as_str(), "registry");
    assert_eq!(installed.source.reference.as_deref(), Some(reference));
    assert!(installed.source.path.is_none());
    assert!(installed.source.vendor.is_none());
    assert_eq!(installed.api, ">=0.1.0 <0.2.0");
    assert_eq!(installed.capabilities, vec!["log", "effect"]);

    // 托管 entry 行：id / name = hello、disabled: false。
    let entries = Entries::load(&home.plugins_yaml()).expect("plugins.yaml parses");
    assert_eq!(entries.disabled("hello"), Some(false));

    // list 显示已装。
    let list = support::run_cli(&home, &["plugin", "list"]);
    assert_eq!(list.code, 0, "stderr: {}", list.stderr);
    assert!(
        list.stderr.contains("hello") && list.stderr.contains("0.1.0"),
        "{}",
        list.stderr
    );
    assert!(list.stderr.contains("enabled"), "{}", list.stderr);

    // 假 wkg 的 argv：先 `--version`（一次），再 `oci pull <ref> -o <home>/.tmp/add/hello.wasm`。
    let calls = trace_lines(&trace);
    assert_eq!(
        calls.first().map(String::as_str),
        Some("--version"),
        "{calls:?}"
    );
    let pull = calls
        .iter()
        .find(|line| line.starts_with("oci pull "))
        .unwrap_or_else(|| panic!("no oci pull call in {calls:?}"));
    assert!(pull.contains(reference), "{pull}");
    assert!(pull.contains("-o "), "{pull}");
    let expected_output = home.tmp_dir().join("add").join("hello.wasm");
    assert!(
        pull.contains(&expected_output.display().to_string()),
        "pull 的 -o 应落在 <home>/.tmp/add/hello.wasm: {pull}"
    );
}

/// `--source <ref>` 直接给 ref：锁里 `source.ref` 就是给的那个 ref（不拼模板）。
#[test]
fn source_flag_with_an_oci_ref_installs_from_that_ref() {
    let (temp, home) = fresh_home("registry-source-flag");
    let package = hello_package(&temp);
    let trace = temp.join("wkg-trace.log");
    let reference = "registry.internal:5000/plugins/hello:0.1.0";
    let env = wkg_env(
        fake("ok").to_str().unwrap(),
        package.to_str().unwrap(),
        trace.to_str().unwrap(),
    );
    let run = support::run_cli_env(
        &home,
        &[
            "plugin",
            "add",
            "hello@0.1.0",
            "--source",
            reference,
            "--yes",
        ],
        &env,
    );
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let lock = Lock::load(&home.lock_file()).expect("lock parses");
    let installed = &lock.plugin("hello").expect("lock has hello").installed[0];
    assert_eq!(installed.source.kind.as_str(), "registry");
    assert_eq!(installed.source.reference.as_deref(), Some(reference));
    let calls = trace_lines(&trace);
    assert!(
        calls.iter().any(|line| line.contains(reference)),
        "{calls:?}"
    );
}

/// 验收 15 / ③：`host.yaml` 的默认 registry + 自定义 `ref_template` 拼 ref；干净 home 上 `add name@ver`
/// 成功、落盘 + 启用 + 起宿主日志出现插件名（`helloworld`）。
#[test]
fn host_default_registry_and_custom_template_install_on_a_clean_home() {
    let (temp, home) = fresh_home("registry-host-default");
    fs::create_dir_all(home.root()).expect("create home");
    fs::write(
        home.host_yaml(),
        "host_version: 1\nregistry:\n  default: registry.internal:5000/team\n  ref_template: \"{registry}/{name}@{version}\"\n",
    )
    .expect("write host.yaml");
    let package = hello_package(&temp);
    let trace = temp.join("wkg-trace.log");
    let env = wkg_env(
        fake("ok").to_str().unwrap(),
        package.to_str().unwrap(),
        trace.to_str().unwrap(),
    );
    let run = support::run_cli_env(&home, &["plugin", "add", "hello@0.1.0", "--yes"], &env);
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let expected_ref = "registry.internal:5000/team/hello@0.1.0";
    let lock = Lock::load(&home.lock_file()).expect("lock parses");
    let plugin = lock.plugin("hello").expect("lock has hello");
    assert_eq!(plugin.active.as_deref(), Some("0.1.0"));
    assert_eq!(plugin.installed[0].source.kind.as_str(), "registry");
    assert_eq!(
        plugin.installed[0].source.reference.as_deref(),
        Some(expected_ref)
    );
    assert!(
        trace_lines(&trace)
            .iter()
            .any(|line| line.contains(expected_ref)),
        "wkg 收到 ref_template 拼出来的 ref"
    );

    // 起宿主：managed 根 → 按名解析 → 日志出现 helloworld；SIGTERM → 退出 0。
    let mut host = support::HostProcess::start(&home);
    host.wait_for_line("helloworld");
    host.wait_for_line("entry=managed:hello phase=active");
    host.signal("TERM");
    assert_eq!(host.wait_exit(), 0, "stderr: {}", host.stderr());
    assert!(
        host.stderr().contains("shutdown active=0 residual=0"),
        "{}",
        host.stderr()
    );
}

/// `--json` 的 data.source 形状按 §7.2：`kind=registry`、`ref` 是那个 ref、`path` / `vendor` 为 null。
#[test]
fn add_json_reports_the_registry_source_shape() {
    let (temp, home) = fresh_home("registry-json");
    let package = hello_package(&temp);
    let trace = temp.join("wkg-trace.log");
    let env = wkg_env(
        fake("ok").to_str().unwrap(),
        package.to_str().unwrap(),
        trace.to_str().unwrap(),
    );
    let run = support::run_cli_env(
        &home,
        &[
            "--json",
            "plugin",
            "add",
            "hello@0.1.0",
            "--registry",
            "registry.internal/team",
            "--yes",
        ],
        &env,
    );
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert!(
        run.stderr.is_empty(),
        "--json 不该写 stderr：{}",
        run.stderr
    );
    let value = run.json();
    assert_eq!(value["command"], "add");
    assert_eq!(value["ok"], true);
    let data = &value["data"];
    assert_eq!(data["name"], "hello");
    assert_eq!(data["version"], "0.1.0");
    assert_eq!(data["state"], "enabled");
    assert_eq!(data["source"]["kind"], "registry");
    assert_eq!(data["source"]["ref"], "registry.internal/team/hello:0.1.0");
    assert!(data["source"]["path"].is_null(), "{}", data["source"]);
    assert!(data["source"]["vendor"].is_null(), "{}", data["source"]);
}

/// 第 6 / 8 行：索引命中用条目的 `source` 作 ref；`<name>` 无版本时取最新稳定版本（跳过预发布）。
#[test]
fn index_hit_uses_the_entry_source_and_bare_name_takes_latest_stable() {
    let (temp, home) = fresh_home("registry-index");
    fs::create_dir_all(home.cache_indexes_dir()).expect("create cache dir");
    fs::write(
        home.index_sources_yaml(),
        "sources:\n  - id: main\n    url: https://index.invalid/index.json\n",
    )
    .expect("write index sources");
    fs::write(
        home.cache_indexes_dir().join("main.json"),
        "{\"index_version\":1,\"name\":\"test\",\"plugins\":[{\"name\":\"hello\",\"versions\":[{\"version\":\"0.1.0\",\"source\":\"index.internal/team/hello:0.1.0\"},{\"version\":\"0.2.0-rc.1\",\"source\":\"index.internal/team/hello:0.2.0-rc.1\"}]}]}",
    )
    .expect("write cached index");
    let package = hello_package(&temp);

    // `hello@0.1.0`：第 6 行（索引精确命中）。
    let trace = temp.join("wkg-trace-exact.log");
    let env = wkg_env(
        fake("ok").to_str().unwrap(),
        package.to_str().unwrap(),
        trace.to_str().unwrap(),
    );
    let exact = support::run_cli_env(&home, &["plugin", "add", "hello@0.1.0", "--yes"], &env);
    assert_eq!(exact.code, 0, "stderr: {}", exact.stderr);
    let lock = Lock::load(&home.lock_file()).expect("lock parses");
    assert_eq!(
        lock.plugin("hello").expect("hello").installed[0]
            .source
            .reference
            .as_deref(),
        Some("index.internal/team/hello:0.1.0"),
        "用索引条目的 source 作 ref"
    );

    // `hello`（无版本）：第 8 行，取最新稳定 0.1.0（0.2.0-rc.1 是预发布，跳过）。
    let (_temp2, home2) = fresh_home("registry-index-latest");
    fs::create_dir_all(home2.cache_indexes_dir()).expect("create cache dir");
    fs::write(
        home2.index_sources_yaml(),
        "sources:\n  - id: main\n    url: https://index.invalid/index.json\n",
    )
    .expect("write index sources");
    fs::write(
        home2.cache_indexes_dir().join("main.json"),
        "{\"index_version\":1,\"name\":\"test\",\"plugins\":[{\"name\":\"hello\",\"versions\":[{\"version\":\"0.1.0\",\"source\":\"index.internal/team/hello:0.1.0\"},{\"version\":\"0.2.0-rc.1\",\"source\":\"index.internal/team/hello:0.2.0-rc.1\"}]}]}",
    )
    .expect("write cached index");
    let trace2 = temp.join("wkg-trace-latest.log");
    let env2 = wkg_env(
        fake("ok").to_str().unwrap(),
        package.to_str().unwrap(),
        trace2.to_str().unwrap(),
    );
    let latest = support::run_cli_env(&home2, &["plugin", "add", "hello", "--yes"], &env2);
    assert_eq!(latest.code, 0, "stderr: {}", latest.stderr);
    let lock2 = Lock::load(&home2.lock_file()).expect("lock parses");
    let plugin2 = lock2.plugin("hello").expect("hello");
    assert_eq!(plugin2.active.as_deref(), Some("0.1.0"));
    assert_eq!(
        plugin2.installed[0].source.reference.as_deref(),
        Some("index.internal/team/hello:0.1.0")
    );
    assert!(
        trace_lines(&trace2)
            .iter()
            .any(|line| line.contains("index.internal/team/hello:0.1.0")),
        "{:?}",
        trace_lines(&trace2)
    );
}

/// `--offline` + registry 来源（`--registry` / `--source <ref>`）：退出 5、`plugin.source_unreachable`、
/// 消息含「已开启 --offline」提示；**不调 wkg**（trace 文件没被写）。
#[test]
fn offline_blocks_registry_sources_without_invoking_wkg() {
    let (temp, home) = fresh_home("registry-offline");
    let package = hello_package(&temp);
    for argv in [
        vec![
            "--offline",
            "plugin",
            "add",
            "hello@0.1.0",
            "--registry",
            "registry.internal/team",
            "--yes",
        ],
        vec![
            "--offline",
            "plugin",
            "add",
            "hello@0.1.0",
            "--source",
            "registry.internal/team/hello:0.1.0",
            "--yes",
        ],
    ] {
        let trace = temp.join("wkg-trace-offline.log");
        let _ = fs::remove_file(&trace);
        let env = wkg_env(
            fake("ok").to_str().unwrap(),
            package.to_str().unwrap(),
            trace.to_str().unwrap(),
        );
        let run = support::run_cli_env(&home, &argv, &env);
        assert_eq!(run.code, 5, "{argv:?} stderr: {}", run.stderr);
        assert!(
            run.stderr.contains("plugin.source_unreachable"),
            "{argv:?}: {}",
            run.stderr
        );
        assert!(
            run.stderr.contains("已开启 --offline"),
            "{argv:?}: {}",
            run.stderr
        );
        assert!(run.stderr.contains("--source"), "{}", run.stderr);
        assert!(
            trace_lines(&trace).is_empty(),
            "--offline 不该调 wkg: {:?}",
            trace_lines(&trace)
        );
    }
    assert!(!home.root().exists(), "解析期就挡住了，不该建 home / 拿锁");
}

/// 验收 15 ②：`wkg oci pull` 非 0（网络 / 认证 / 404）→ 退出 5、`plugin.source_unreachable`，消息含
/// ref + stderr 前 3 行 + 离线入口提示，且不把第 4 / 5 行带进来；store 无残留。
#[test]
fn wkg_pull_failure_is_source_unreachable_with_ref_stderr_head_and_offline_hint() {
    let (temp, home) = fresh_home("registry-pull-fail");
    let trace = temp.join("wkg-trace.log");
    let env = [
        ("CORDIS_WKG", fake("pull-fail").to_str().unwrap().to_owned()),
        ("FAKE_WKG_LINES", "5".to_owned()),
        ("FAKE_WKG_TRACE", trace.to_str().unwrap().to_owned()),
    ];
    let run = support::run_cli_env(
        &home,
        &[
            "plugin",
            "add",
            "hello@0.1.0",
            "--registry",
            "registry.internal/team",
            "--yes",
        ],
        &env,
    );
    let reference = "registry.internal/team/hello:0.1.0";
    assert_eq!(run.code, 5, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("plugin.source_unreachable"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains(reference), "{}", run.stderr);
    for line in 1..=3 {
        assert!(
            run.stderr
                .contains(&format!("wkg: pull error line {line} for {reference}")),
            "缺 stderr 第 {line} 行：{}",
            run.stderr
        );
    }
    assert!(
        !run.stderr.contains("pull error line 4"),
        "消息只带前 3 行：{}",
        run.stderr
    );
    assert!(run.stderr.contains("offline"), "{}", run.stderr);
    assert!(run.stderr.contains("--vendor"), "{}", run.stderr);
    assert!(
        support::snapshot_store(&home).is_empty(),
        "失败的拉包不该落 store / 锁 / 条目"
    );
    assert!(!home.tmp_dir().join("add").exists(), ".tmp/add 应删干净");
}

/// 验收 15 ②：`wkg` 不在（`CORDIS_WKG` 指空 / `PATH` 里没有）→ 退出 5、`plugin.tool_missing`，
/// 消息含工具名 + 需要的版本线（`0.16.x`）+ `CORDIS_WKG` + 离线入口。
#[test]
fn missing_wkg_is_tool_missing_with_version_line_and_offline_entry() {
    let (temp, home) = fresh_home("registry-tool-missing");
    let missing_program = temp.join("no-such-wkg");
    let missing_text = missing_program.to_str().unwrap().to_owned();
    let cases: [Vec<(&str, &str)>; 2] = [
        vec![("CORDIS_WKG", missing_text.as_str()), ("PATH", "")],
        vec![("PATH", "")],
    ];
    for env in &cases {
        let run = support::run_cli_env(
            &home,
            &[
                "plugin",
                "add",
                "hello@0.1.0",
                "--registry",
                "registry.internal/team",
                "--yes",
            ],
            env,
        );
        assert_eq!(run.code, 5, "stderr: {}", run.stderr);
        assert!(run.stderr.contains("plugin.tool_missing"), "{}", run.stderr);
        assert!(run.stderr.contains("wkg"), "{}", run.stderr);
        assert!(
            run.stderr.contains(rscordis::tools::SUPPORTED_VERSION_LINE),
            "{}",
            run.stderr
        );
        assert!(run.stderr.contains("CORDIS_WKG"), "{}", run.stderr);
        assert!(run.stderr.contains("offline"), "{}", run.stderr);
    }
}

/// `wkg --version` 不在支持的版本线 → 退出 5、`plugin.tool_version`（实际版本 + 期望线）。
#[test]
fn unsupported_wkg_version_is_tool_version_exit_5() {
    let (temp, home) = fresh_home("registry-tool-version");
    let trace = temp.join("wkg-trace.log");
    let env = [
        (
            "CORDIS_WKG",
            fake("version-mismatch").to_str().unwrap().to_owned(),
        ),
        ("FAKE_WKG_TRACE", trace.to_str().unwrap().to_owned()),
    ];
    let run = support::run_cli_env(
        &home,
        &[
            "plugin",
            "add",
            "hello@0.1.0",
            "--registry",
            "registry.internal/team",
            "--yes",
        ],
        &env,
    );
    assert_eq!(run.code, 5, "stderr: {}", run.stderr);
    assert!(run.stderr.contains("plugin.tool_version"), "{}", run.stderr);
    assert!(run.stderr.contains("1.2.3"), "{}", run.stderr);
    assert!(
        run.stderr.contains(rscordis::tools::SUPPORTED_VERSION_LINE),
        "{}",
        run.stderr
    );
    let calls = trace_lines(&trace);
    assert_eq!(calls, vec!["--version".to_owned()], "{calls:?}");
}

/// 验收 15 ②：`wkg oci pull` 落了 0 / 2 个 `.wasm` → 退出 4、`plugin.package_invalid`（期望「恰好一个」）。
#[test]
fn pull_leaving_zero_or_two_wasm_files_is_package_invalid_exit_4() {
    let (temp, home) = fresh_home("registry-file-count");
    for mode in ["zero-files", "two-files"] {
        let trace = temp.join("wkg-trace.log");
        let env = [
            ("CORDIS_WKG", fake(mode).to_str().unwrap().to_owned()),
            ("FAKE_WKG_TRACE", trace.to_str().unwrap().to_owned()),
        ];
        let run = support::run_cli_env(
            &home,
            &[
                "plugin",
                "add",
                "hello@0.1.0",
                "--registry",
                "registry.internal/team",
                "--yes",
            ],
            &env,
        );
        assert_eq!(run.code, 4, "{mode} stderr: {}", run.stderr);
        assert!(
            run.stderr.contains("plugin.package_invalid"),
            "{mode}: {}",
            run.stderr
        );
        assert!(
            run.stderr.contains("expected exactly one"),
            "{mode}: {}",
            run.stderr
        );
        if mode == "two-files" {
            assert!(run.stderr.contains("a.wasm"), "{}", run.stderr);
            assert!(run.stderr.contains("b.wasm"), "{}", run.stderr);
        } else {
            assert!(run.stderr.contains("found: none"), "{}", run.stderr);
        }
        assert!(
            support::snapshot_store(&home).is_empty(),
            "{mode}: 校验失败不该落 store"
        );
    }
}

/// registry 拉回来的组件坏掉：没有 `cordis.manifest` 段 → `plugin.package_invalid`（退出 4）；
/// 清单 `digest` 与载荷 sha256 不符 → `plugin.digest_mismatch`（退出 4）。
#[test]
fn pulled_component_without_manifest_or_with_bad_digest_is_exit_4() {
    let (temp, home) = fresh_home("registry-bad-package");
    // 一份合法的 hello 组件（没有 cordis.manifest 段）：不是 cordis 插件包 → package_invalid。
    let bare_component = temp.join("hello-bare.wasm");
    fs::copy(
        support::hello_plugin_dir().join("hello.wasm"),
        &bare_component,
    )
    .expect("copy bare component");
    let ok_program = fake("ok");
    let ok_text = ok_program.to_str().unwrap().to_owned();
    let trace = temp.join("wkg-trace.log");
    let env = [
        ("CORDIS_WKG", ok_text.clone()),
        (
            "FAKE_WKG_SOURCE",
            bare_component.to_str().unwrap().to_owned(),
        ),
        ("FAKE_WKG_TRACE", trace.to_str().unwrap().to_owned()),
    ];
    let run = support::run_cli_env(
        &home,
        &[
            "plugin",
            "add",
            "hello@0.1.0",
            "--registry",
            "registry.internal/team",
            "--yes",
        ],
        &env,
    );
    assert_eq!(run.code, 4, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("plugin.package_invalid"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("cordis.manifest"), "{}", run.stderr);
    assert!(support::snapshot_store(&home).is_empty());

    // 摘要不符的包：清单说另一个 digest。
    let wrong = support::pack_plugin(
        &support::hello_plugin_dir(),
        &[],
        Some("sha256:1111111111111111111111111111111111111111111111111111111111111111"),
    );
    let wrong_path = temp.join("wrong-digest.wasm");
    fs::write(&wrong_path, wrong).expect("write wrong digest package");
    let env = [
        ("CORDIS_WKG", ok_text),
        ("FAKE_WKG_SOURCE", wrong_path.to_str().unwrap().to_owned()),
        ("FAKE_WKG_TRACE", trace.to_str().unwrap().to_owned()),
    ];
    let run = support::run_cli_env(
        &home,
        &[
            "plugin",
            "add",
            "hello@0.1.0",
            "--registry",
            "registry.internal/team",
            "--yes",
        ],
        &env,
    );
    assert_eq!(run.code, 4, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("plugin.digest_mismatch"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("sha256:1111"), "{}", run.stderr);
    assert!(support::snapshot_store(&home).is_empty());
}

/// 第 9 / 10 行（CLI 层）：无版本的裸名无索引 → `plugin.version_required`（2）；`name@ver` 无索引也无
/// `--registry` / `--source` → `plugin.source_unresolved`（2，三条来源入口各一行）——落到 add 上验一遍。
#[test]
fn add_reports_version_required_and_source_unresolved_exit_2() {
    let (temp, home) = fresh_home("registry-unresolved");
    let package = hello_package(&temp);
    let trace = temp.join("wkg-trace.log");
    let env = wkg_env(
        fake("ok").to_str().unwrap(),
        package.to_str().unwrap(),
        trace.to_str().unwrap(),
    );
    let bare = support::run_cli_env(&home, &["plugin", "add", "hello", "--yes"], &env);
    assert_eq!(bare.code, 2, "stderr: {}", bare.stderr);
    assert!(
        bare.stderr.contains("plugin.version_required"),
        "{}",
        bare.stderr
    );
    let unresolved = support::run_cli_env(&home, &["plugin", "add", "hello@0.1.0", "--yes"], &env);
    assert_eq!(unresolved.code, 2, "stderr: {}", unresolved.stderr);
    assert!(
        unresolved.stderr.contains("plugin.source_unresolved"),
        "{}",
        unresolved.stderr
    );
    for entry in ["--source", "--registry", "index"] {
        assert!(
            unresolved
                .stderr
                .lines()
                .any(|line| line.trim_start().starts_with(entry)),
            "缺来源入口 {entry}：{}",
            unresolved.stderr
        );
    }
    assert!(
        trace_lines(&trace).is_empty(),
        "没解析到 ref 不该调 wkg: {:?}",
        trace_lines(&trace)
    );
    assert!(!home.root().exists(), "解析期就失败了，不该建 home");
}
