//! 本地安装的校验拒绝路径（T4 / 方案 §8.1 的第 5–7 步 / §7.3 的码表）：
//! 摘要不符 / api 不兼容 / 缺接口 / 缺能力 / 保留名 / 坏包 / 同版本摘要冲突 / 未装。
//!
//! 验收场景 ③ 的四类拒绝各一次且码对（`plugin.digest_mismatch` / `wasm.api_version` /
//! `wasm.interface_missing` / `wasm.capability_denied`，都退 4）。

mod support;

use std::fs;

use cordis_plugin_store::Home;

/// 一个空 home（`--home <临时目录>`，不建任何文件）。
fn fresh_home(label: &str) -> (support::TempDir, Home) {
    let temp = support::TempDir::new(label);
    let home_dir = temp.join("home");
    let home = support::home_at(&home_dir);
    (temp, home)
}

/// 验收 ③ ①：载荷摘要不符 → `plugin.digest_mismatch`（退出 4），消息带期望值 + 实际值 + 来源。
#[test]
fn payload_digest_mismatch_is_plugin_digest_mismatch_exit_4() {
    let (temp, home) = fresh_home("verify-digest");
    let bad = support::plugin_variant(
        &support::hello_plugin_dir(),
        &temp.join("bad-digest"),
        &[(
            "capabilities: [log, effect]",
            "capabilities: [log, effect]\ndigest: sha256:0000000000000000000000000000000000000000000000000000000000000000",
        )],
    );
    let run = support::run_cli(&home, &["plugin", "add", bad.to_str().unwrap(), "--yes"]);
    assert_eq!(run.code, 4, "stdout: {} stderr: {}", run.stdout, run.stderr);
    assert!(
        run.stderr.contains("plugin.digest_mismatch"),
        "{}",
        run.stderr
    );
    assert!(
        run.stderr
            .contains("sha256:0000000000000000000000000000000000000000000000000000000000000000"),
        "期望值：{}",
        run.stderr
    );
    assert!(
        run.stderr
            .contains("sha256:7c83059e02bf2c49ef26737fabedca6f569eccdfa59dbf8b392ab317f9158ca8"),
        "实际值：{}",
        run.stderr
    );
    assert!(run.stderr.contains("bad-digest"), "来源：{}", run.stderr);

    // --json：同一码进 errors[]，外壳 schema 1。
    let json = support::run_cli(
        &home,
        &["--json", "plugin", "add", bad.to_str().unwrap(), "--yes"],
    );
    assert_eq!(json.code, 4);
    let value = json.json();
    assert_eq!(value["schema"], 1);
    assert_eq!(value["command"], "add");
    assert_eq!(value["ok"], false);
    assert_eq!(value["errors"][0]["code"], "plugin.digest_mismatch");

    // 什么也没落盘（确认前不落盘的口径在这里也成立：连确认都没走到）；空 plugins/ 目录也不留。
    assert!(support::snapshot_store(&home).is_empty());
    assert!(!home.plugins_dir().exists());
}

/// 验收 ③ ②：api 不兼容 → `wasm.api_version`（退出 4），原码透出。
#[test]
fn api_version_mismatch_is_wasm_api_version_exit_4() {
    let (temp, home) = fresh_home("verify-api");
    let bad = support::plugin_variant(
        &support::hello_plugin_dir(),
        &temp.join("bad-api"),
        &[("api: \">=0.1.0 <0.2.0\"", "api: \">=0.2.0 <0.3.0\"")],
    );
    let run = support::run_cli(&home, &["plugin", "add", bad.to_str().unwrap(), "--yes"]);
    assert_eq!(run.code, 4, "stderr: {}", run.stderr);
    assert!(run.stderr.contains("wasm.api_version"), "{}", run.stderr);
    assert!(run.stderr.contains(">=0.2.0 <0.3.0"), "{}", run.stderr);
    assert!(run.stderr.contains("0.1.0"), "{}", run.stderr);
    assert!(support::snapshot_store(&home).is_empty());
}

/// 验收 ③ ③（验收 6）：缺接口 → `wasm.interface_missing`（退出 4）；**宿主仍能起**。
#[test]
fn missing_interface_is_wasm_interface_missing_exit_4_and_host_still_starts() {
    let (_temp, home) = fresh_home("verify-interface");
    let consumer = support::fixtures_dir().join("greeter-consumer");
    let run = support::run_cli(
        &home,
        &["plugin", "add", consumer.to_str().unwrap(), "--yes"],
    );
    assert_eq!(run.code, 4, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("wasm.interface_missing"),
        "{}",
        run.stderr
    );
    assert!(
        run.stderr.contains("cordis:plugin-services/greeter@0.1.0"),
        "接口全名：{}",
        run.stderr
    );
    assert!(support::snapshot_store(&home).is_empty());

    // 宿主仍能起：空 home 打一行提示、收到信号退出 0。
    let mut host = support::HostProcess::start(&home);
    host.wait_for_line("empty home: neither cordis.yaml nor plugins.yaml exists");
    host.signal("TERM");
    assert_eq!(host.wait_exit(), 0, "stderr: {}", host.stderr());
}

/// 验收 ③ ④：缺能力 → `wasm.capability_denied`（退出 4）。
#[test]
fn missing_capability_is_wasm_capability_denied_exit_4() {
    let (temp, home) = fresh_home("verify-capability");
    let bad = support::plugin_variant(
        &support::hello_plugin_dir(),
        &temp.join("bad-capability"),
        &[("capabilities: [log, effect]", "capabilities: [log]")],
    );
    let run = support::run_cli(&home, &["plugin", "add", bad.to_str().unwrap(), "--yes"]);
    assert_eq!(run.code, 4, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("wasm.capability_denied"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("effect"), "{}", run.stderr);
    assert!(support::snapshot_store(&home).is_empty());
}

/// M5-U04：保留名拒装 → `plugin.name_reserved`（退出 4），消息带名字 + 保留名表。
#[test]
fn reserved_names_are_rejected_with_name_reserved_exit_4() {
    let (temp, home) = fresh_home("verify-reserved");
    for reserved in ["group", "include", "timer", "logger-console", "hmr"] {
        let dir_name = format!("reserved-{reserved}");
        let dest = temp.join(&dir_name);
        let name_line = format!("name: {reserved}");
        let dir = support::plugin_variant(
            &support::hello_plugin_dir(),
            &dest,
            &[("name: hello", name_line.as_str())],
        );
        let run = support::run_cli(&home, &["plugin", "add", dir.to_str().unwrap(), "--yes"]);
        assert_eq!(run.code, 4, "{reserved}: stderr: {}", run.stderr);
        assert!(
            run.stderr.contains("plugin.name_reserved"),
            "{reserved}: {}",
            run.stderr
        );
        assert!(run.stderr.contains(reserved), "{reserved}: {}", run.stderr);
        for listed in ["group", "include", "timer", "logger-console", "hmr"] {
            assert!(
                run.stderr.contains(listed),
                "{reserved}: 消息缺保留名表里的 {listed}：{}",
                run.stderr
            );
        }
    }
    assert!(support::snapshot_store(&home).is_empty());
}

/// 同 `name@version` 已装但载荷不同 → `plugin.digest_conflict`（退出 7），锁不变。
#[test]
fn same_version_with_different_payload_is_digest_conflict_exit_7() {
    let (temp, home) = fresh_home("verify-conflict");
    let hello = support::run_cli(
        &home,
        &[
            "plugin",
            "add",
            support::hello_plugin_dir().to_str().unwrap(),
            "--yes",
        ],
    );
    assert_eq!(hello.code, 0, "stderr: {}", hello.stderr);
    let before = support::snapshot_store(&home);

    // 同 name@version、另一个组件（fail-configure 的组件，静态校验能过；载荷摘要不同）。
    let other = support::plugin_variant(
        &support::fixtures_dir().join("fail-configure"),
        &temp.join("other-hello"),
        &[("name: fail-configure", "name: hello")],
    );
    let run = support::run_cli(&home, &["plugin", "add", other.to_str().unwrap(), "--yes"]);
    assert_eq!(run.code, 7, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("plugin.digest_conflict"),
        "{}",
        run.stderr
    );
    assert!(
        run.stderr
            .contains("7c83059e02bf2c49ef26737fabedca6f569eccdfa59dbf8b392ab317f9158ca8"),
        "已装摘要：{}",
        run.stderr
    );
    assert!(run.stderr.contains("hello"), "{}", run.stderr);
    assert_eq!(
        support::snapshot_store(&home),
        before,
        "冲突时不该写任何文件"
    );
}

/// 单文件坏包：没有 `cordis.manifest` 段 → `plugin.package_invalid`（退出 4）；
/// 清单缺 `digest`（打包形态必须声明）→ `plugin.package_invalid`（退出 4）。
#[test]
fn broken_single_file_packages_are_package_invalid_exit_4() {
    let (temp, home) = fresh_home("verify-package");
    let raw = fs::read(support::hello_plugin_dir().join("hello.wasm")).expect("read hello.wasm");
    let raw_path = temp.join("hello.wasm");
    fs::write(&raw_path, &raw).expect("write raw component");
    let run = support::run_cli(
        &home,
        &["plugin", "add", raw_path.to_str().unwrap(), "--yes"],
    );
    assert_eq!(run.code, 4, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("plugin.package_invalid"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("cordis.manifest"), "{}", run.stderr);

    // 打包形态缺 digest：走 embed 但清单不写 digest 行（hello 的清单本身没有 digest 行）。
    let manifest = fs::read_to_string(support::hello_plugin_dir().join("manifest.yaml")).unwrap();
    let entry = support::entry_of_manifest(&manifest);
    let component = fs::read(support::hello_plugin_dir().join(&entry)).unwrap();
    let embedded = cordis_plugin_store::embed_manifest(&component, manifest.as_bytes(), "test")
        .expect("embed without digest");
    let no_digest = temp.join("no-digest.wasm");
    fs::write(&no_digest, embedded).expect("write no-digest package");
    let run = support::run_cli(
        &home,
        &["plugin", "add", no_digest.to_str().unwrap(), "--yes"],
    );
    assert_eq!(run.code, 4, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("plugin.package_invalid"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("digest"), "{}", run.stderr);
    assert!(support::snapshot_store(&home).is_empty());
}

/// 单文件包清单声明了不对的 `digest` → `plugin.digest_mismatch`（退出 4）。
#[test]
fn packaged_file_with_wrong_digest_is_digest_mismatch_exit_4() {
    let (temp, home) = fresh_home("verify-pack-digest");
    let packed = support::pack_plugin(
        &support::hello_plugin_dir(),
        &[],
        Some("sha256:1111111111111111111111111111111111111111111111111111111111111111"),
    );
    let path = temp.join("wrong-digest.wasm");
    fs::write(&path, packed).expect("write package");
    let run = support::run_cli(&home, &["plugin", "add", path.to_str().unwrap(), "--yes"]);
    assert_eq!(run.code, 4, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("plugin.digest_mismatch"),
        "{}",
        run.stderr
    );
    assert!(
        run.stderr
            .contains("sha256:1111111111111111111111111111111111111111111111111111111111111111"),
        "{}",
        run.stderr
    );
    assert!(support::snapshot_store(&home).is_empty());
}

/// §7.3 的用法 / 来源码：`version_required`（2）、`source_unresolved`（2）；registry / vendor 来源本卡
/// 不做（T7 / T9）→ `plugin.usage`（2），不静默成功。
#[test]
fn missing_versions_and_sources_use_the_section_7_3_codes() {
    let (_temp, home) = fresh_home("verify-sources");

    let bare = support::run_cli(&home, &["plugin", "add", "helloworld", "--yes"]);
    assert_eq!(bare.code, 2, "stderr: {}", bare.stderr);
    assert!(
        bare.stderr.contains("plugin.version_required"),
        "{}",
        bare.stderr
    );
    assert!(bare.stderr.contains("helloworld@"), "{}", bare.stderr);
    assert!(bare.stderr.contains("--source"), "{}", bare.stderr);

    let unresolved = support::run_cli(&home, &["plugin", "add", "helloworld@0.1.0", "--yes"]);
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

    // registry / vendor 来源路径本卡不做：给明确的 plugin.usage（退出 2），不假装装上。
    let registry = support::run_cli(
        &home,
        &[
            "plugin",
            "add",
            "helloworld@0.1.0",
            "--registry",
            "ghcr.io/casper-mars",
            "--yes",
        ],
    );
    assert_eq!(registry.code, 2, "stderr: {}", registry.stderr);
    assert!(
        registry.stderr.contains("plugin.usage"),
        "{}",
        registry.stderr
    );
    assert!(registry.stderr.contains("registry"), "{}", registry.stderr);
    // `--vendor` 需要 <home>/vendor/<name>-<ver>.wasm；解析落到 vendor 来源，同样本卡不做。
    let vendor = support::run_cli(
        &home,
        &["plugin", "add", "helloworld@0.1.0", "--vendor", "--yes"],
    );
    assert_eq!(vendor.code, 2, "stderr: {}", vendor.stderr);
    assert!(vendor.stderr.contains("plugin.usage"), "{}", vendor.stderr);
    assert!(vendor.stderr.contains("vendor"), "{}", vendor.stderr);

    assert!(
        !home.root().exists(),
        "这些失败都发生在拿锁 / 建目录之前，home 不该被建出来"
    );
}

/// `remove <name> --force`（不带版本）：`--force` 只属带版本的 remove → `plugin.usage`（退出 2），
/// 不改任何东西（不静默接受一个不生效的开关）。
#[test]
fn remove_force_without_a_version_is_plugin_usage_exit_2() {
    let (_temp, home) = fresh_home("verify-force");
    let hello = support::hello_plugin_dir();
    let add = support::run_cli(
        &home,
        &[
            "plugin",
            "add",
            hello.to_str().unwrap(),
            "--yes",
            "--no-probe",
        ],
    );
    assert_eq!(add.code, 0, "stderr: {}", add.stderr);
    let before = support::snapshot_store(&home);
    let run = support::run_cli(&home, &["plugin", "remove", "hello", "--force"]);
    assert_eq!(run.code, 2, "stderr: {}", run.stderr);
    assert!(run.stderr.contains("plugin.usage"), "{}", run.stderr);
    assert!(
        run.stderr
            .contains("usage: rscordis plugin remove <name>[@<version>] [--force]"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("--force"), "{}", run.stderr);
    assert_eq!(
        support::snapshot_store(&home),
        before,
        "用法错不该改任何东西"
    );
}

/// 未装插件的 `remove` / `enable` / `disable` → `plugin.not_installed`（退出 3），不改任何东西。
#[test]
fn removing_or_toggling_an_unknown_plugin_is_not_installed_exit_3() {
    let (_temp, home) = fresh_home("verify-not-installed");
    for argv in [
        vec!["plugin", "remove", "ghost"],
        vec!["plugin", "enable", "ghost"],
        vec!["plugin", "disable", "ghost"],
        vec!["plugin", "remove", "ghost@0.1.0", "--force"],
    ] {
        let run = support::run_cli(&home, &argv);
        assert_eq!(run.code, 3, "{argv:?} stderr: {}", run.stderr);
        assert!(
            run.stderr.contains("plugin.not_installed"),
            "{argv:?}: {}",
            run.stderr
        );
        assert!(run.stderr.contains("ghost"), "{argv:?}: {}", run.stderr);
    }
    assert!(!home.root().exists(), "退出 3 不该碰 home");
}
