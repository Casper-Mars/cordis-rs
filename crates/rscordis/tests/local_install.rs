//! 本地生命周期（T4）的黑盒用例：`add`（目录 / 单文件 / 确认 / 探针 / 幂等）、`remove` 三处、
//! `disable` / `enable` 探针门禁、`list` 只读展示、两个 `--home` 隔离、并发锁。
//!
//! 覆盖附录 D 的 M5-AC01 / AC03 / AC11 / AC12 / AC17 与 M5-U10 / U11；全部用临时 home（不污染真实
//! home、不读环境变量），夹具用仓库里已有的 `crates/cordis-wasm/tests/fixtures/hello`（插件名 `hello`，
//! `start` 里打 `helloworld`）与 `timer-guest`。

mod support;

use std::fs::{self, OpenOptions};
use std::io::Write as _;

use cordis_plugin_store::{Entries, Home, InstalledVersion, Lock, LockedPlugin, Source};

/// 一个空 home（`--home <临时目录>`，不建任何文件）。
fn fresh_home(label: &str) -> (support::TempDir, Home) {
    let temp = support::TempDir::new(label);
    let home_dir = temp.join("home");
    let home = support::home_at(&home_dir);
    (temp, home)
}

/// 用 `--yes` 装 hello 夹具目录。
fn add_hello(home: &Home) -> support::CliRun {
    let dir = support::hello_plugin_dir();
    support::run_cli(home, &["plugin", "add", dir.to_str().unwrap(), "--yes"])
}

/// 一个固定假摘要（锁校验只认形状）。
const FAKE_DIGEST: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const FAKE_MANIFEST: &str =
    "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// 验收 1（AC01）：`add <hello 目录> --yes` → 退出 0、`list` 有该版本、entry 行在、起宿主日志出现
/// `helloworld`；store 里存原始组件 + 抽出的 `manifest.yaml`。
#[test]
fn local_directory_install_enables_plugin_and_host_logs_helloworld() {
    let (_temp, home) = fresh_home("install-flow");
    let hello = support::hello_plugin_dir();
    let run = add_hello(&home);
    assert_eq!(run.code, 0, "stdout: {} stderr: {}", run.stdout, run.stderr);
    assert!(
        run.stderr.contains("installed hello@0.1.0"),
        "stderr: {}",
        run.stderr
    );
    assert!(
        run.stderr.contains("probe:        ok"),
        "stderr: {}",
        run.stderr
    );
    assert!(run.stderr.contains("entry:        id=hello enabled=true"));
    assert!(
        run.stdout.is_empty(),
        "人读模式 stdout 不该有内容：{}",
        run.stdout
    );

    // store：原始组件（逐字节等于夹具）+ 抽出的 manifest.yaml。
    let store_dir = home.version_dir("hello", "0.1.0");
    assert_eq!(
        fs::read(store_dir.join("hello.wasm")).expect("stored component"),
        fs::read(hello.join("hello.wasm")).expect("fixture component"),
        "store 里的组件应与来源逐字节相同"
    );
    assert_eq!(
        fs::read_to_string(store_dir.join("manifest.yaml")).expect("stored manifest"),
        fs::read_to_string(hello.join("manifest.yaml")).expect("fixture manifest")
    );
    assert!(
        !home.tmp_dir().join("add").exists(),
        "提交后 .tmp/add 不该残留"
    );

    // 锁：active = 0.1.0、installed 一项、来源 local 记路径、摘要 = 载荷 sha256。
    let lock = Lock::load(&home.lock_file()).expect("lock parses");
    let plugin = lock.plugin("hello").expect("lock has hello");
    assert_eq!(plugin.active.as_deref(), Some("0.1.0"));
    assert_eq!(plugin.installed.len(), 1);
    let installed = &plugin.installed[0];
    assert_eq!(
        installed.digest,
        "sha256:7c83059e02bf2c49ef26737fabedca6f569eccdfa59dbf8b392ab317f9158ca8"
    );
    assert_eq!(installed.source.kind.as_str(), "local");
    assert_eq!(
        installed.source.path.as_deref(),
        Some(hello.to_str().unwrap()),
        "source.path 记原路径"
    );
    assert_eq!(installed.api, ">=0.1.0 <0.2.0");
    assert_eq!(installed.capabilities, vec!["log", "effect"]);
    assert!(
        installed.installed_at.ends_with('Z'),
        "{}",
        installed.installed_at
    );

    // 托管 entry 行：id / name = hello、disabled: false。
    let entries = Entries::load(&home.plugins_yaml()).expect("plugins.yaml parses");
    assert_eq!(entries.disabled("hello"), Some(false));
    let row = entries.row("hello").expect("entry row");
    assert_eq!(
        row.get("id"),
        Some(&cordis_loader::value::ConfigValue::str("hello"))
    );

    // list 有该版本（人读 + --json）。
    let list = support::run_cli(&home, &["plugin", "list"]);
    assert_eq!(list.code, 0, "stderr: {}", list.stderr);
    let table = list.stderr.lines().next().expect("header line");
    assert!(table.starts_with("NAME"), "表头：{table}");
    assert!(
        list.stderr.contains("hello") && list.stderr.contains("0.1.0"),
        "{}",
        list.stderr
    );
    assert!(list.stderr.contains("enabled"), "{}", list.stderr);
    assert!(list.stderr.contains("unverified"), "{}", list.stderr);
    let json = support::run_cli(&home, &["--json", "plugin", "list"]);
    assert_eq!(json.code, 0);
    let value = json.json();
    assert_eq!(value["command"], "list");
    assert_eq!(value["ok"], true);
    assert_eq!(value["data"]["home"], home.root().display().to_string());
    let plugins = value["data"]["plugins"].as_array().expect("plugins array");
    assert_eq!(plugins.len(), 1);
    assert_eq!(plugins[0]["name"], "hello");
    assert_eq!(plugins[0]["active"], "0.1.0");
    assert_eq!(plugins[0]["installed"][0], "0.1.0");
    assert_eq!(plugins[0]["entry"]["id"], "hello");
    assert_eq!(plugins[0]["entry"]["enabled"], true);
    assert_eq!(plugins[0]["signature"], "unverified");
    assert_eq!(plugins[0]["state"], "enabled");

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

/// `--json` 的 `add` 外壳：schema 1、命令 `add`、`data` 带 §7.2 的字段（success_data）。
#[test]
fn add_json_output_carries_the_section_7_2_fields() {
    let (_temp, home) = fresh_home("install-json");
    let hello = support::hello_plugin_dir();
    let run = support::run_cli(
        &home,
        &["--json", "plugin", "add", hello.to_str().unwrap(), "--yes"],
    );
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert!(
        run.stderr.is_empty(),
        "--json 不该写 stderr：{}",
        run.stderr
    );
    let value = run.json();
    assert_eq!(value["schema"], 1);
    assert_eq!(value["command"], "add");
    assert_eq!(value["ok"], true);
    let data = &value["data"];
    assert_eq!(data["name"], "hello");
    assert_eq!(data["version"], "0.1.0");
    assert_eq!(data["state"], "enabled");
    assert_eq!(data["source"]["kind"], "local");
    assert_eq!(data["source"]["path"], hello.to_str().unwrap());
    assert_eq!(
        data["digest"],
        "sha256:7c83059e02bf2c49ef26737fabedca6f569eccdfa59dbf8b392ab317f9158ca8"
    );
    assert_eq!(data["api"], ">=0.1.0 <0.2.0");
    assert_eq!(data["capabilities"], serde_json::json!(["log", "effect"]));
    assert_eq!(data["entry"]["id"], "hello");
    assert_eq!(data["entry"]["enabled"], true);
    assert_eq!(data["probe"], "ok");
    assert!(value["findings"].as_array().unwrap().is_empty());
    assert!(value["errors"].as_array().unwrap().is_empty());
}

/// 验收 3 前半（AC03）：非 TTY 且没有 `--yes` → 不落盘、退出 2、提示「非交互环境请加 --yes」；
/// store / `cordis.lock` / `plugins.yaml` 与确认前逐字节相同、`.tmp/add` 无残留。
#[test]
fn add_without_yes_in_non_interactive_mode_exits_2_and_writes_nothing() {
    let (_temp, home) = fresh_home("install-nontty");
    let before = support::snapshot_store(&home);
    let hello = support::hello_plugin_dir();
    let run = support::run_cli(&home, &["plugin", "add", hello.to_str().unwrap()]);
    assert_eq!(run.code, 2, "stderr: {}", run.stderr);
    assert!(run.stderr.contains("plugin.usage"), "{}", run.stderr);
    assert!(
        run.stderr.contains("non-interactive environment"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("--yes"), "{}", run.stderr);
    assert!(
        run.stderr.contains("非交互环境请加 --yes"),
        "{}",
        run.stderr
    );
    assert_eq!(support::snapshot_store(&home), before);
    assert!(!home.tmp_dir().join("add").exists(), ".tmp/add 应删干净");
    assert!(
        !home.plugins_dir().exists(),
        "被拒的 add 不该留下空 plugins/ 目录"
    );
    assert!(run.stdout.is_empty(), "stdout: {}", run.stdout);
}

/// 验收 3 后半（AC03）：TTY 里回答 `n` → 拒绝：退出 1、打印 `cancelled`、store / 锁 / 条目逐字节不变、
/// `.tmp/add` 无残留；提示里 digest 是完整 64 位。
#[test]
fn add_confirmation_rejects_with_cancelled_and_leaves_no_residue() {
    let (_temp, home) = fresh_home("install-reject");
    let before = support::snapshot_store(&home);
    let hello = support::hello_plugin_dir();
    let run = support::run_cli_in_pty(&home, &["plugin", "add", hello.to_str().unwrap()], "n\n");
    assert_eq!(run.code, 1, "output: {}", run.stdout);
    let output = run.stdout;
    assert!(output.contains("about to install:"), "{output}");
    assert!(output.contains("name:      hello"), "{output}");
    assert!(output.contains("version:   0.1.0"), "{output}");
    assert!(output.contains("(local)"), "{output}");
    assert!(
        output.contains(
            "digest:    sha256:7c83059e02bf2c49ef26737fabedca6f569eccdfa59dbf8b392ab317f9158ca8"
        ),
        "确认提示的 digest 要完整 64 位：{output}"
    );
    assert!(output.contains("api:       >=0.1.0 <0.2.0"), "{output}");
    assert!(output.contains("capabilities: log, effect"), "{output}");
    assert!(output.contains("proceed? [y/N]"), "{output}");
    assert!(output.contains("cancelled"), "{output}");
    assert_eq!(
        support::snapshot_store(&home),
        before,
        "拒绝后三处要逐字节不变"
    );
    assert!(
        !home.tmp_dir().join("add").exists(),
        ".tmp/add 应整目录删除"
    );
    assert!(
        !home.plugins_dir().exists(),
        "被拒的 add 不该留下空 plugins/ 目录"
    );
}

/// 验收 3（接受路径）：TTY 里 `Yes`（大小写不敏感）→ 装上；`--yes` 跳过确认（非 TTY 也能装）。
#[test]
fn add_confirmation_accepts_yes_case_insensitively() {
    let (_temp, home) = fresh_home("install-accept");
    let hello = support::hello_plugin_dir();
    let run = support::run_cli_in_pty(&home, &["plugin", "add", hello.to_str().unwrap()], "Yes\n");
    assert_eq!(run.code, 0, "output: {}", run.stdout);
    assert!(
        run.stdout.contains("installed hello@0.1.0"),
        "{}",
        run.stdout
    );
    let entries = Entries::load(&home.plugins_yaml()).expect("entries");
    assert_eq!(entries.disabled("hello"), Some(false));
}

/// `--source <path>` / `file:<path>` 的本地来源也能装（§7.1 的第 2 / 4 行）。
#[test]
fn add_accepts_source_flag_and_file_scheme_for_local_paths() {
    let hello = support::hello_plugin_dir();
    let hello_text = hello.to_str().unwrap();

    let (_temp_a, home_a) = fresh_home("install-source-flag");
    let run = support::run_cli(
        &home_a,
        &["plugin", "add", "hello", "--source", hello_text, "--yes"],
    );
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert_eq!(
        Lock::load(&home_a.lock_file())
            .unwrap()
            .plugin("hello")
            .and_then(|plugin| plugin.active.clone())
            .as_deref(),
        Some("0.1.0")
    );

    let (_temp_b, home_b) = fresh_home("install-file-scheme");
    let spec = format!("file:{hello_text}");
    let run = support::run_cli(&home_b, &["plugin", "add", &spec, "--yes"]);
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert_eq!(
        Lock::load(&home_b.lock_file())
            .unwrap()
            .plugin("hello")
            .and_then(|plugin| plugin.active.clone())
            .as_deref(),
        Some("0.1.0")
    );
}

/// `--no-probe`：跳过探针但仍做静态校验；输出标 `probe: skipped`；`--json` 探针位写 `skipped`。
#[test]
fn no_probe_skips_the_probe_but_still_static_checks() {
    let (temp, home) = fresh_home("install-no-probe");
    let hello = support::hello_plugin_dir();
    let run = support::run_cli(
        &home,
        &[
            "--json",
            "plugin",
            "add",
            hello.to_str().unwrap(),
            "--yes",
            "--no-probe",
        ],
    );
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let value = run.json();
    assert_eq!(value["data"]["probe"], "skipped");
    assert_eq!(value["data"]["state"], "enabled");
    assert_eq!(value["data"]["entry"]["enabled"], true);
    let human = support::run_cli(&home, &["plugin", "list", "--json"]);
    assert_eq!(human.code, 0);

    // 静态校验仍然跑：api 不兼容的目录带 --no-probe 也退 4。
    let (_temp_b, home_b) = fresh_home("install-no-probe-bad");
    let bad = support::plugin_variant(
        &support::hello_plugin_dir(),
        &temp.join("bad-api-no-probe"),
        &[("api: \">=0.1.0 <0.2.0\"", "api: \">=0.2.0 <0.3.0\"")],
    );
    let rejected = support::run_cli(
        &home_b,
        &[
            "plugin",
            "add",
            bad.to_str().unwrap(),
            "--yes",
            "--no-probe",
        ],
    );
    assert_eq!(rejected.code, 4, "stderr: {}", rejected.stderr);
    assert!(
        rejected.stderr.contains("wasm.api_version"),
        "{}",
        rejected.stderr
    );
    assert!(support::snapshot_store(&home_b).is_empty());
}

/// 探针失败：已装未启用（`installed` 有、`active` 无、没有 entry 行）、`last_failure` 入锁、退出 6；
/// `--json` 也带 `state: inactive` / `probe: failed` / `last_failure`；`list` 显示失败原因。
#[test]
fn probe_failure_leaves_installed_but_not_enabled_and_exits_6() {
    let (_temp, home) = fresh_home("install-probe-fail");
    let fail = support::fixtures_dir().join("fail-configure");
    let run = support::run_cli(&home, &["plugin", "add", fail.to_str().unwrap(), "--yes"]);
    assert_eq!(run.code, 6, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("plugin.activation_failed"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("config.invalid"), "{}", run.stderr);
    assert!(
        run.stderr.contains("installed but not enabled"),
        "{}",
        run.stderr
    );

    // 已装：目录在、锁里有 installed、没有 active、没有 entry 行；last_failure 入锁。
    assert!(home.version_dir("fail-configure", "0.1.0").is_dir());
    let lock = Lock::load(&home.lock_file()).unwrap();
    let plugin = lock.plugin("fail-configure").expect("installed record");
    assert_eq!(plugin.active, None, "探针失败不写 active");
    assert_eq!(plugin.installed.len(), 1);
    let failure = plugin.last_failure.as_ref().expect("last_failure recorded");
    assert_eq!(failure.version, "0.1.0");
    assert_eq!(failure.code, "config.invalid");
    assert!(!failure.message.is_empty());
    assert!(failure.at.ends_with('Z'));
    let entries = Entries::load(&home.plugins_yaml()).unwrap();
    assert!(
        entries.row("fail-configure").is_none(),
        "探针失败不写 entry 行"
    );

    // list：已装未启用 + last_failure 括注。
    let list = support::run_cli(&home, &["plugin", "list"]);
    assert_eq!(list.code, 0);
    assert!(list.stderr.contains("fail-configure"), "{}", list.stderr);
    assert!(list.stderr.contains("inactive"), "{}", list.stderr);
    assert!(
        list.stderr.contains("(v0.1.0 failed: config.invalid)"),
        "{}",
        list.stderr
    );

    // 宿主仍能起（没有 plugins.yaml / cordis.yaml = 空宿主）。
    let mut host = support::HostProcess::start(&home);
    host.wait_for_line("empty home");
    host.signal("TERM");
    assert_eq!(host.wait_exit(), 0, "stderr: {}", host.stderr());

    // 同版本同摘要再 add：幂等退出 0（already installed；不会因为上次失败就重装）。
    let again = support::run_cli(&home, &["plugin", "add", fail.to_str().unwrap(), "--yes"]);
    assert_eq!(again.code, 0, "stderr: {}", again.stderr);
    assert!(
        again.stderr.contains("already installed"),
        "{}",
        again.stderr
    );

    // --json 形态：ok:false + data（state inactive / probe failed / last_failure）+ errors[0]。
    let (_temp_b, home_b) = fresh_home("install-probe-fail-json");
    let json = support::run_cli(
        &home_b,
        &["--json", "plugin", "add", fail.to_str().unwrap(), "--yes"],
    );
    assert_eq!(json.code, 6, "stderr: {}", json.stderr);
    assert!(
        json.stderr.is_empty(),
        "--json 不该写 stderr：{}",
        json.stderr
    );
    let value = json.json();
    assert_eq!(value["command"], "add");
    assert_eq!(value["ok"], false);
    assert_eq!(value["errors"][0]["code"], "plugin.activation_failed");
    assert_eq!(value["data"]["state"], "inactive");
    assert_eq!(value["data"]["probe"], "failed");
    assert_eq!(value["data"]["entry"]["enabled"], false);
    assert_eq!(value["data"]["last_failure"]["code"], "config.invalid");
    assert_eq!(value["data"]["last_failure"]["version"], "0.1.0");
}

/// 探针短超时（进程内调 `probe_with_timeout`，不等 30 s）：`ProbeOutcome::Timeout` 分支可达
/// （建完 entry 时还没落终态、期限 0 ms 已过 → 直接按超时收）；同一条路径上 `add` / `enable` 把
/// `Timeout` 映射成 `plugin.probe_timeout`（退出 6），错误码映射见 `tests/error_codes.rs`。
#[test]
fn probe_with_zero_timeout_hits_the_timeout_branch() {
    let (_temp, home) = fresh_home("probe-timeout");
    let dir = home.version_dir("hello", "0.1.0");
    support::install_plugin(&support::hello_plugin_dir(), &dir);
    let outcome = rscordis::probe::probe_with_timeout(&home, &dir, None, std::time::Duration::ZERO)
        .expect("probe wiring");
    assert_eq!(
        outcome,
        rscordis::probe::ProbeOutcome::Timeout,
        "0 ms 预算应在轮询阶段收成 Timeout"
    );
    // 正常预算（30 s 真实值不可等：这里给足 30 s 的上限不跑；用 5 s 上限证明同一目录能 Ok）。
    let ok =
        rscordis::probe::probe_with_timeout(&home, &dir, None, std::time::Duration::from_secs(5))
            .expect("probe wiring");
    assert_eq!(ok, rscordis::probe::ProbeOutcome::Ok);
}

/// 同摘要幂等：第二次 `add` 退出 0、输出 `already installed`、store / 锁 / 条目逐字节不变（M5-U11 前半）。
#[test]
fn idempotent_add_same_digest_exits_0_without_writing() {
    let (_temp, home) = fresh_home("install-idempotent");
    let first = add_hello(&home);
    assert_eq!(first.code, 0, "stderr: {}", first.stderr);
    let before = support::snapshot_store(&home);
    let second = add_hello(&home);
    assert_eq!(second.code, 0, "stderr: {}", second.stderr);
    assert!(
        second.stderr.contains("already installed: hello@0.1.0"),
        "{}",
        second.stderr
    );
    assert_eq!(support::snapshot_store(&home), before, "幂等不该写任何文件");
    let json = support::run_cli(
        &home,
        &[
            "--json",
            "plugin",
            "add",
            support::hello_plugin_dir().to_str().unwrap(),
            "--yes",
        ],
    );
    assert_eq!(json.code, 0);
    let value = json.json();
    assert_eq!(value["data"]["already_installed"], true);
    assert_eq!(value["data"]["probe"], "skipped");
    assert_eq!(value["data"]["state"], "enabled");
}

/// 单文件来源（`.wasm` + `cordis.manifest` 段）：抽清单、比载荷摘要、store 里存原始带段组件。
#[test]
fn single_file_package_installs_and_keeps_the_original_component() {
    let (temp, home) = fresh_home("install-file");
    let hello = support::hello_plugin_dir();
    let packed = support::pack_plugin(&hello, &[], None);
    let path = temp.join("hello-0.1.0.wasm");
    fs::write(&path, &packed).expect("write package");

    let run = support::run_cli(
        &home,
        &["--json", "plugin", "add", path.to_str().unwrap(), "--yes"],
    );
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let value = run.json();
    assert_eq!(value["data"]["name"], "hello");
    assert_eq!(value["data"]["version"], "0.1.0");
    assert_eq!(value["data"]["probe"], "ok");
    assert_eq!(value["data"]["source"]["kind"], "local");
    assert_eq!(value["data"]["source"]["path"], path.to_str().unwrap());
    assert_eq!(
        value["data"]["digest"],
        "sha256:7c83059e02bf2c49ef26737fabedca6f569eccdfa59dbf8b392ab317f9158ca8"
    );

    // store：原始组件（保留 cordis.manifest 段）+ 抽出来的 manifest.yaml（含补齐的 digest 行）。
    let store_dir = home.version_dir("hello", "0.1.0");
    assert_eq!(
        fs::read(store_dir.join("hello.wasm")).expect("stored component"),
        packed,
        "store 里存原始带段组件"
    );
    let stored_manifest = fs::read_to_string(store_dir.join("manifest.yaml")).expect("manifest");
    assert!(
        stored_manifest.contains(
            "digest: sha256:7c83059e02bf2c49ef26737fabedca6f569eccdfa59dbf8b392ab317f9158ca8"
        ),
        "{stored_manifest}"
    );
    let lock = Lock::load(&home.lock_file()).unwrap();
    let installed = lock
        .plugin("hello")
        .and_then(|plugin| plugin.installed_version("0.1.0"))
        .expect("installed record");
    assert_eq!(
        installed.digest,
        "sha256:7c83059e02bf2c49ef26737fabedca6f569eccdfa59dbf8b392ab317f9158ca8"
    );
}

/// 验收 11（AC11）：`remove <name>` 三处清干净（`plugins/<name>/`、锁条目、entry 行）；输出删了什么、
/// 剩什么（residue = 0）；再 remove → `plugin.not_installed`（退出 3）。
#[test]
fn remove_cleans_store_lock_and_entry_row() {
    let (_temp, home) = fresh_home("install-remove");
    assert_eq!(add_hello(&home).code, 0);

    // 人读：删了什么、还剩什么。
    let run = support::run_cli(&home, &["plugin", "remove", "hello"]);
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("removed plugin hello"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("versions: 0.1.0"), "{}", run.stderr);
    assert!(
        run.stderr.contains("store directory: removed"),
        "{}",
        run.stderr
    );
    assert!(
        run.stderr.contains("lock entry:      removed"),
        "{}",
        run.stderr
    );
    assert!(
        run.stderr.contains("entry row:       removed"),
        "{}",
        run.stderr
    );
    assert!(
        run.stderr.contains("residue: store=0 lock=0 entries=0"),
        "{}",
        run.stderr
    );

    // 三处 residue = 0。
    assert!(
        !home.plugins_dir().join("hello").exists(),
        "store 目录要删掉"
    );
    let lock = Lock::load(&home.lock_file()).unwrap();
    assert!(lock.plugin("hello").is_none(), "锁条目要删掉");
    let entries = Entries::load(&home.plugins_yaml()).unwrap();
    assert!(entries.row("hello").is_none(), "entry 行要删掉");

    // 再 remove：not_installed（退出 3），不改任何东西。
    let before = support::snapshot_store(&home);
    let again = support::run_cli(&home, &["plugin", "remove", "hello"]);
    assert_eq!(again.code, 3, "stderr: {}", again.stderr);
    assert!(
        again.stderr.contains("plugin.not_installed"),
        "{}",
        again.stderr
    );
    assert_eq!(support::snapshot_store(&home), before);

    // --json 的 data：name / removed_versions[] / entry_removed。
    assert_eq!(add_hello(&home).code, 0);
    let json = support::run_cli(&home, &["--json", "plugin", "remove", "hello"]);
    assert_eq!(json.code, 0, "stderr: {}", json.stderr);
    let value = json.json();
    assert_eq!(value["command"], "remove");
    assert_eq!(value["ok"], true);
    assert_eq!(value["data"]["name"], "hello");
    assert_eq!(
        value["data"]["removed_versions"],
        serde_json::json!(["0.1.0"])
    );
    assert_eq!(value["data"]["entry_removed"], true);
    assert!(value["errors"].as_array().unwrap().is_empty());
}

/// `remove <name>@<version>`：`active` 版本要 `--force`；`--force` 后 `active` 退到 `previous`；
/// entry 行不动；版本不在 → `plugin.version_not_installed`（退出 3）。
#[test]
fn remove_version_requires_force_for_active_and_falls_back_to_previous() {
    let (temp, home) = fresh_home("install-remove-version");
    assert_eq!(add_hello(&home).code, 0);
    // 同插件的第二个版本（0.2.0：只改清单 version，组件相同）。
    let v2 = support::plugin_variant(
        &support::hello_plugin_dir(),
        &temp.join("hello-0.2.0"),
        &[("version: 0.1.0", "version: 0.2.0")],
    );
    let add2 = support::run_cli(&home, &["plugin", "add", v2.to_str().unwrap(), "--yes"]);
    assert_eq!(add2.code, 0, "stderr: {}", add2.stderr);
    let lock = Lock::load(&home.lock_file()).unwrap();
    let plugin = lock.plugin("hello").unwrap();
    assert_eq!(plugin.active.as_deref(), Some("0.2.0"));
    assert_eq!(plugin.previous.as_deref(), Some("0.1.0"));
    assert_eq!(plugin.installed.len(), 2);

    // 删 active 版本且没有 --force → state_conflict（退出 7），不改任何东西。
    let before = support::snapshot_store(&home);
    let blocked = support::run_cli(&home, &["plugin", "remove", "hello@0.2.0"]);
    assert_eq!(blocked.code, 7, "stderr: {}", blocked.stderr);
    assert!(
        blocked.stderr.contains("plugin.state_conflict"),
        "{}",
        blocked.stderr
    );
    assert!(blocked.stderr.contains("--force"), "{}", blocked.stderr);
    assert_eq!(support::snapshot_store(&home), before);

    // --force：删 0.2.0 的目录与锁条目，active 退到 previous（0.1.0），entry 行不动。
    let forced = support::run_cli(
        &home,
        &["--json", "plugin", "remove", "hello@0.2.0", "--force"],
    );
    assert_eq!(forced.code, 0, "stderr: {}", forced.stderr);
    let value = forced.json();
    assert_eq!(value["data"]["name"], "hello");
    assert_eq!(
        value["data"]["removed_versions"],
        serde_json::json!(["0.2.0"])
    );
    assert_eq!(value["data"]["entry_removed"], false);
    assert!(!home.version_dir("hello", "0.2.0").exists());
    assert!(home.version_dir("hello", "0.1.0").is_dir());
    let lock = Lock::load(&home.lock_file()).unwrap();
    let plugin = lock.plugin("hello").unwrap();
    assert_eq!(plugin.active.as_deref(), Some("0.1.0"));
    assert_eq!(plugin.installed.len(), 1);
    let entries = Entries::load(&home.plugins_yaml()).unwrap();
    assert_eq!(
        entries.disabled("hello"),
        Some(false),
        "按名引用的 entry 行不动"
    );

    // 版本不在：version_not_installed（退出 3），消息带插件名 + 已装版本列表。
    let missing = support::run_cli(&home, &["plugin", "remove", "hello@9.9.9", "--force"]);
    assert_eq!(missing.code, 3, "stderr: {}", missing.stderr);
    assert!(
        missing.stderr.contains("plugin.version_not_installed"),
        "{}",
        missing.stderr
    );
    assert!(missing.stderr.contains("hello"), "{}", missing.stderr);
    assert!(missing.stderr.contains("0.1.0"), "{}", missing.stderr);

    // --force 删最后一个（active）版本：active 清空（没有 previous 可退）、锁条目删掉、entry 行不动。
    let last = support::run_cli(&home, &["plugin", "remove", "hello@0.1.0", "--force"]);
    assert_eq!(last.code, 0, "stderr: {}", last.stderr);
    assert!(!home.version_dir("hello", "0.1.0").exists());
    assert!(
        !home.plugins_dir().join("hello").exists(),
        "删完版本目录后空的 plugins/<name>/ 也要一并删掉（三处 residue = 0 含空父目录）"
    );
    let lock = Lock::load(&home.lock_file()).unwrap();
    assert!(
        lock.plugin("hello").is_none(),
        "没有版本了 → 整条锁记录删掉"
    );
    let entries = Entries::load(&home.plugins_yaml()).unwrap();
    assert!(entries.row("hello").is_some(), "entry 行不动");
    // 只剩 entry 行时 `remove <name>` 仍能把它清掉（「有这个插件」按三处任一判）。
    let sweep = support::run_cli(&home, &["plugin", "remove", "hello"]);
    assert_eq!(sweep.code, 0, "stderr: {}", sweep.stderr);
    assert!(
        sweep.stderr.contains("residue: store=0 lock=0 entries=0"),
        "{}",
        sweep.stderr
    );
    let entries = Entries::load(&home.plugins_yaml()).unwrap();
    assert!(entries.row("hello").is_none());
}

/// 验收 12（AC12 / ⑤）：`disable` 后宿主只加载启用的一条、`enable` 经探针恢复；
/// `disable` 不改锁、不动 `active`；已停用再 `disable` 退出 0。
#[test]
fn disable_and_enable_gate_the_host_and_keep_the_lock_untouched() {
    let (_temp, home) = fresh_home("install-toggle");
    assert_eq!(add_hello(&home).code, 0);
    let timer = support::fixtures_dir().join("timer-guest");
    let add_timer = support::run_cli(&home, &["plugin", "add", timer.to_str().unwrap(), "--yes"]);
    assert_eq!(add_timer.code, 0, "stderr: {}", add_timer.stderr);

    // disable：只改 plugins.yaml 的 disabled，锁逐字节不变。
    let lock_before = fs::read(home.lock_file()).expect("lock bytes");
    let disabled = support::run_cli(&home, &["--json", "plugin", "disable", "hello"]);
    assert_eq!(disabled.code, 0, "stderr: {}", disabled.stderr);
    let value = disabled.json();
    assert_eq!(value["command"], "disable");
    assert_eq!(value["data"]["name"], "hello");
    assert_eq!(value["data"]["enabled"], false);
    assert_eq!(value["data"]["probe"], "skipped");
    assert_eq!(
        fs::read(home.lock_file()).unwrap(),
        lock_before,
        "disable 不改锁"
    );
    let entries = Entries::load(&home.plugins_yaml()).unwrap();
    assert_eq!(entries.disabled("hello"), Some(true));
    assert!(home.version_dir("hello", "0.1.0").is_dir(), "目录还在");

    // 已停用再 disable：退出 0（幂等），不重写文件。
    let entries_bytes = fs::read(home.plugins_yaml()).unwrap();
    let again = support::run_cli(&home, &["plugin", "disable", "hello"]);
    assert_eq!(again.code, 0, "stderr: {}", again.stderr);
    assert!(
        again.stderr.contains("already disabled"),
        "{}",
        again.stderr
    );
    assert_eq!(fs::read(home.plugins_yaml()).unwrap(), entries_bytes);

    // list：hello disabled；timer-guest enabled。
    let list = support::run_cli(&home, &["--json", "plugin", "list"]);
    assert_eq!(list.code, 0);
    let value = list.json();
    let plugins = value["data"]["plugins"].as_array().unwrap();
    let hello_row = plugins
        .iter()
        .find(|row| row["name"] == "hello")
        .expect("hello row");
    assert_eq!(hello_row["state"], "disabled");
    assert_eq!(hello_row["entry"]["enabled"], false);
    assert_eq!(hello_row["active"], "0.1.0");
    let timer_row = plugins
        .iter()
        .find(|row| row["name"] == "timer-guest")
        .expect("timer-guest row");
    assert_eq!(timer_row["state"], "enabled");

    // 宿主：只加载启用的 timer-guest；hello 那条 phase=disabled、不出现 helloworld。
    let mut host = support::HostProcess::start(&home);
    host.wait_for_line("entry=managed:timer-guest phase=active");
    host.signal("TERM");
    assert_eq!(host.wait_exit(), 0, "stderr: {}", host.stderr());
    assert!(
        host.stderr().contains("entry=managed:hello phase=disabled"),
        "{}",
        host.stderr()
    );
    assert!(
        !host.stderr().contains("hello: helloworld"),
        "被停用的插件不该执行：{}",
        host.stderr()
    );

    // enable：先探针；通过 → 写 disabled: false（active 不变）→ 宿主日志出现 helloworld。
    let enabled = support::run_cli(&home, &["--json", "plugin", "enable", "hello"]);
    assert_eq!(enabled.code, 0, "stderr: {}", enabled.stderr);
    let value = enabled.json();
    assert_eq!(value["command"], "enable");
    assert_eq!(value["data"]["name"], "hello");
    assert_eq!(value["data"]["enabled"], true);
    assert_eq!(value["data"]["probe"], "ok");
    let entries = Entries::load(&home.plugins_yaml()).unwrap();
    assert_eq!(entries.disabled("hello"), Some(false));

    let mut host = support::HostProcess::start(&home);
    host.wait_for_line("hello: helloworld");
    host.wait_for_line("entry=managed:hello phase=active");
    host.signal("TERM");
    assert_eq!(host.wait_exit(), 0, "stderr: {}", host.stderr());
    assert!(
        host.stderr().contains("shutdown active=0 residual=0"),
        "{}",
        host.stderr()
    );
}

/// `enable` 的探针门禁：探针失败 → 退出 6、`last_failure` 入锁、行保持停用、`active` 不动。
#[test]
fn enable_probe_failure_exits_6_and_keeps_the_row_disabled() {
    let (_temp, home) = fresh_home("install-enable-fail");
    // 先 --no-probe 装上再停用，然后改坏 store 里的清单（api 不兼容）让探针失败。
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
    assert_eq!(
        support::run_cli(&home, &["plugin", "disable", "hello"]).code,
        0
    );
    let manifest_path = home.version_dir("hello", "0.1.0").join("manifest.yaml");
    let original = fs::read_to_string(&manifest_path).unwrap();
    let broken = original.replace("api: \">=0.1.0 <0.2.0\"", "api: \">=0.2.0 <0.3.0\"");
    assert_ne!(broken, original);
    fs::write(&manifest_path, broken).unwrap();

    let lock_before = fs::read(home.lock_file()).unwrap();
    let enable = support::run_cli(&home, &["--json", "plugin", "enable", "hello"]);
    assert_eq!(enable.code, 6, "stderr: {}", enable.stderr);
    let value = enable.json();
    assert_eq!(value["ok"], false);
    assert_eq!(value["errors"][0]["code"], "plugin.activation_failed");
    assert_eq!(value["data"]["name"], "hello");
    assert_eq!(value["data"]["enabled"], false);
    assert_eq!(value["data"]["probe"], "failed");

    // 行保持停用；active 不动；last_failure 入锁。
    let entries = Entries::load(&home.plugins_yaml()).unwrap();
    assert_eq!(entries.disabled("hello"), Some(true), "行保持停用");
    let lock = Lock::load(&home.lock_file()).unwrap();
    let plugin = lock.plugin("hello").unwrap();
    assert_eq!(plugin.active.as_deref(), Some("0.1.0"), "active 不动");
    let failure = plugin.last_failure.as_ref().expect("last_failure");
    assert_eq!(failure.version, "0.1.0");
    assert_eq!(failure.code, "wasm.api_version");
    assert_ne!(
        fs::read(home.lock_file()).unwrap(),
        lock_before,
        "last_failure 写进锁"
    );
    let json = support::run_cli(&home, &["plugin", "list"]);
    assert_eq!(json.code, 0);
    assert!(
        json.stderr
            .contains("disabled (v0.1.0 failed: wasm.api_version)"),
        "{}",
        json.stderr
    );

    // 修好清单后再 enable：探针通过、行恢复启用、last_failure 清掉。
    fs::write(&manifest_path, original).unwrap();
    let enable = support::run_cli(&home, &["plugin", "enable", "hello"]);
    assert_eq!(enable.code, 0, "stderr: {}", enable.stderr);
    assert!(enable.stderr.contains("probe: ok"), "{}", enable.stderr);
    let entries = Entries::load(&home.plugins_yaml()).unwrap();
    assert_eq!(entries.disabled("hello"), Some(false));
    let lock = Lock::load(&home.lock_file()).unwrap();
    assert!(lock.plugin("hello").unwrap().last_failure.is_none());
}

/// `enable` 在没有 `active` 时取 `installed` 里最新版本，探针通过后写 `active`。
#[test]
fn enable_without_active_picks_the_latest_installed_version() {
    let (temp, home) = fresh_home("install-enable-latest");
    assert_eq!(add_hello(&home).code, 0);
    let v2 = support::plugin_variant(
        &support::hello_plugin_dir(),
        &temp.join("hello-0.2.0"),
        &[("version: 0.1.0", "version: 0.2.0")],
    );
    assert_eq!(
        support::run_cli(&home, &["plugin", "add", v2.to_str().unwrap(), "--yes"]).code,
        0
    );
    // 把锁的 active / previous 清掉（模拟「已装未启用、多个版本都在」）。
    let mut lock = Lock::load(&home.lock_file()).unwrap();
    {
        let plugin = lock.plugin_mut("hello").unwrap();
        plugin.active = None;
        plugin.previous = None;
    }
    lock.write(&home.lock_file()).unwrap();
    assert_eq!(
        support::run_cli(&home, &["plugin", "disable", "hello"]).code,
        0
    );

    let enabled = support::run_cli(&home, &["plugin", "enable", "hello"]);
    assert_eq!(enabled.code, 0, "stderr: {}", enabled.stderr);
    assert!(
        enabled.stderr.contains("version 0.2.0"),
        "{}",
        enabled.stderr
    );
    let lock = Lock::load(&home.lock_file()).unwrap();
    assert_eq!(
        lock.plugin("hello").unwrap().active.as_deref(),
        Some("0.2.0"),
        "没有 active 时取 installed 里最新（0.2.0）"
    );
    let entries = Entries::load(&home.plugins_yaml()).unwrap();
    assert_eq!(entries.disabled("hello"), Some(false));
}

/// 验收 17（AC17 / ⑥）：两个 `--home` 各装一遍互不影响（装 / 停用 / 卸在一处不碰另一处）。
#[test]
fn two_homes_are_isolated() {
    let (_temp_a, home_a) = fresh_home("install-home-a");
    let (_temp_b, home_b) = fresh_home("install-home-b");
    assert_eq!(add_hello(&home_a).code, 0);
    assert_eq!(add_hello(&home_b).code, 0);

    // A 里停用：B 仍是启用。
    assert_eq!(
        support::run_cli(&home_a, &["plugin", "disable", "hello"]).code,
        0
    );
    let list_a = support::run_cli(&home_a, &["--json", "plugin", "list"]).json();
    assert_eq!(list_a["data"]["plugins"][0]["state"], "disabled");
    let list_b = support::run_cli(&home_b, &["--json", "plugin", "list"]).json();
    assert_eq!(list_b["data"]["plugins"][0]["state"], "enabled");
    assert_eq!(list_b["data"]["home"], home_b.root().display().to_string());

    // A 里卸载：B 的目录 / 锁 / 条目都还在。
    assert_eq!(
        support::run_cli(&home_a, &["plugin", "remove", "hello"]).code,
        0
    );
    assert!(!home_a.plugins_dir().join("hello").exists());
    assert!(home_b.version_dir("hello", "0.1.0").is_dir());
    assert!(Lock::load(&home_b.lock_file())
        .unwrap()
        .plugin("hello")
        .is_some());
    assert_eq!(
        Entries::load(&home_b.plugins_yaml())
            .unwrap()
            .disabled("hello"),
        Some(false)
    );

    // B 起宿主照常出现 helloworld。
    let mut host = support::HostProcess::start(&home_b);
    host.wait_for_line("hello: helloworld");
    host.signal("TERM");
    assert_eq!(host.wait_exit(), 0, "stderr: {}", host.stderr());
}

/// M5-U10：写命令拿不到 `<home>/.lock` → `plugin.state_conflict`（退出 7，消息带占锁 pid）；锁放掉后
/// 同一个命令成功。
#[test]
fn concurrent_write_is_state_conflict_with_the_lock_holder_pid() {
    let (_temp, home) = fresh_home("install-lock");
    fs::create_dir_all(home.root()).expect("create home");
    let lock_guard = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(home.lock_guard())
        .expect("open .lock");
    lock_guard.try_lock().expect("take the exclusive lock");
    {
        let mut writer = &lock_guard;
        writer
            .write_all(format!("{}\n", std::process::id()).as_bytes())
            .expect("write holder pid");
        writer.flush().expect("flush holder pid");
    }

    let blocked = add_hello(&home);
    assert_eq!(blocked.code, 7, "stderr: {}", blocked.stderr);
    assert!(
        blocked.stderr.contains("plugin.state_conflict"),
        "{}",
        blocked.stderr
    );
    assert!(
        blocked.stderr.contains(&std::process::id().to_string()),
        "消息要带占锁进程 pid：{}",
        blocked.stderr
    );
    let lock_path = home.lock_guard().display().to_string();
    assert!(blocked.stderr.contains(&lock_path), "{}", blocked.stderr);
    assert!(
        support::snapshot_store(&home).is_empty(),
        "抢不到锁不装任何东西"
    );
    assert!(!home.tmp_dir().join("add").exists());

    drop(lock_guard);
    let ok = add_hello(&home);
    assert_eq!(ok.code, 0, "stderr: {}", ok.stderr);
}

/// `list` 只读：`broken` / `enabled` / `disabled` / `inactive` 四种 state 按判定顺序；人读表六列按
/// `name` 升序；不写任何文件、不持锁（不建 `.lock` / `.tmp`）；空 home 也能列。
#[test]
fn list_is_read_only_and_reports_the_four_states() {
    let (temp, home) = fresh_home("install-list");
    let home_dir = home.root();
    fs::create_dir_all(home_dir).expect("create home");
    // 四份插件目录：alpha / beta / gamma 在，delta 缺（broken）。
    for name in ["alpha", "beta", "gamma"] {
        support::install_plugin(
            &support::hello_plugin_dir(),
            &home.version_dir(name, "0.1.0"),
        );
    }
    let installed = |version: &str| InstalledVersion {
        version: version.to_owned(),
        source: Source::local(format!("/tmp/fixture-{version}")),
        digest: FAKE_DIGEST.to_owned(),
        manifest_sha256: FAKE_MANIFEST.to_owned(),
        api: ">=0.1.0 <0.2.0".to_owned(),
        capabilities: vec!["log".to_owned(), "effect".to_owned()],
        installed_at: "2026-12-23T12:00:00Z".to_owned(),
    };
    let mut lock = Lock::empty();
    for name in ["alpha", "beta", "gamma", "delta"] {
        lock.plugins.push(LockedPlugin {
            name: name.to_owned(),
            active: Some("0.1.0".to_owned()),
            previous: None,
            installed: vec![installed("0.1.0")],
            last_failure: None,
        });
    }
    lock.write(&home.lock_file()).expect("write lock");
    fs::write(
        home.plugins_yaml(),
        "- id: alpha\n  name: alpha\n  disabled: false\n- id: beta\n  name: beta\n  disabled: true\n- id: delta\n  name: delta\n  disabled: false\n",
    )
    .expect("write plugins.yaml");

    let before = support::snapshot_store(&home);
    let json = support::run_cli(&home, &["--json", "plugin", "list"]);
    assert_eq!(json.code, 0, "stderr: {}", json.stderr);
    let value = json.json();
    assert_eq!(value["data"]["home"], home_dir.display().to_string());
    let plugins = value["data"]["plugins"].as_array().unwrap();
    let names: Vec<&str> = plugins
        .iter()
        .map(|row| row["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec!["alpha", "beta", "delta", "gamma"],
        "按 name 升序"
    );
    let state_of = |name: &str| {
        plugins.iter().find(|row| row["name"] == name).expect("row")["state"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(state_of("alpha"), "enabled");
    assert_eq!(state_of("beta"), "disabled");
    assert_eq!(state_of("gamma"), "inactive");
    assert_eq!(state_of("delta"), "broken");
    for row in plugins {
        assert_eq!(row["signature"], "unverified");
        assert_eq!(row["installed"][0], "0.1.0");
        assert!(
            row["source"].is_object(),
            "source 带 kind / ref / path / vendor：{row}"
        );
    }
    let beta = plugins.iter().find(|row| row["name"] == "beta").unwrap();
    assert_eq!(beta["entry"]["enabled"], false);
    let gamma = plugins.iter().find(|row| row["name"] == "gamma").unwrap();
    assert_eq!(gamma["entry"]["enabled"], false, "没有行 → enabled false");
    assert_eq!(gamma["entry"]["id"], "gamma");

    // 人读表：六列、按 name 升序、signature=unverified。
    let human = support::run_cli(&home, &["plugin", "list"]);
    assert_eq!(human.code, 0, "stderr: {}", human.stderr);
    let lines: Vec<&str> = human.stderr.lines().collect();
    assert!(
        lines[0].contains("NAME") && lines[0].contains("STATE"),
        "{:?}",
        lines
    );
    for column in ["NAME", "ACTIVE", "INSTALLED", "ENTRY", "SIGNATURE", "STATE"] {
        assert!(lines[0].contains(column), "缺列 {column}：{}", lines[0]);
    }
    let positions: Vec<usize> = ["alpha", "beta", "delta", "gamma"]
        .iter()
        .map(|name| {
            lines
                .iter()
                .position(|line| line.starts_with(name))
                .unwrap_or_else(|| panic!("table row for {name} missing: {lines:?}"))
        })
        .collect();
    assert!(
        positions.windows(2).all(|pair| pair[0] < pair[1]),
        "{lines:?}"
    );
    assert!(human.stderr.contains("unverified"), "{}", human.stderr);
    assert!(human.stderr.contains("broken"), "{}", human.stderr);
    assert!(human.stderr.contains("inactive"), "{}", human.stderr);
    assert!(human.stderr.contains("disabled"), "{}", human.stderr);

    // 只读：三处逐字节不变；不建 .lock、不建 .tmp。
    assert_eq!(support::snapshot_store(&home), before);
    assert!(!home.lock_guard().exists(), "list 不持锁 / 不建 .lock");
    assert!(!home.tmp_dir().exists(), "list 不建 .tmp");

    // 空（不存在的）home：list 也退 0、不建目录。
    let (_temp2, missing) = fresh_home("install-list-missing");
    let empty = support::run_cli(&missing, &["--json", "plugin", "list"]);
    assert_eq!(empty.code, 0, "stderr: {}", empty.stderr);
    let value = empty.json();
    assert_eq!(value["data"]["home"], missing.root().display().to_string());
    assert_eq!(value["data"]["plugins"], serde_json::json!([]));
    assert!(!missing.root().exists(), "list 不该建 home 目录");
    let _ = temp;
}
