//! 升级与回滚（T5）的黑盒用例：`upgrade`（装新版 → 探针 → 切 `active` / `previous` / `last_failure`，
//! 失败保留旧版）、`upgrade --rollback`、版本并存；覆盖 M5 附录 D 的 M5-AC09 / AC10 与 §8.2 / §6.6。
//!
//! 夹具（仓库里已有的，不新造 guest 插件）：
//! - `crates/cordis-wasm/tests/fixtures/hello`（`hello` 0.1.0，`start` 正常）；
//! - `.../reload-trap`（`start` 里 trap 的组件）：清单改成 `hello` 0.2.0 当「起不来的 v2」
//!   （探针失败 `wasm.trap`）；
//! - 正常的新版本目录用 `support::plugin_variant` 改清单 `version` 造（组件相同）。
//!
//! 全部用临时 home（`--home <临时目录>`），不读环境变量、不碰真实 home。

mod support;

use std::fs;
use std::path::{Path, PathBuf};

use cordis_plugin_store::{Entries, Home, Lock};

/// 一个空 home（`--home <临时目录>`，不建任何文件）。
fn fresh_home(label: &str) -> (support::TempDir, Home) {
    let temp = support::TempDir::new(label);
    let home_dir = temp.join("home");
    let home = support::home_at(&home_dir);
    (temp, home)
}

/// 正常夹具 `hello`（0.1.0）。
fn hello_dir() -> PathBuf {
    support::hello_plugin_dir()
}

/// `start` 里 trap 的夹具组件（`greeter-provider` 0.3.0，清单名与版本见 `trap_variant`）。
fn trap_dir() -> PathBuf {
    support::fixtures_dir().join("reload-trap")
}

/// 造一个「只改清单 `version`」的新版本目录（组件与 `source` 相同）。
fn variant(source: &Path, destination: &Path, version: &str) -> PathBuf {
    support::plugin_variant(
        source,
        destination,
        &[("version: 0.1.0", &format!("version: {version}"))],
    )
}

/// `start` 里 trap 的新版本（`hello` 0.2.0，组件借 `reload-trap` 那份：解析期全过、`start` 里
/// `wasm.trap`）。
///
/// `reload-trap` 夹具的清单名是 `greeter-provider`（还 export 了 greeter 服务接口）——rscordis 宿主
/// 没有服务绑定表（D-M5-17），那个名字的插件连 `add` 都过不了探针；所以这里只借它「`start` 里 trap」
/// 的组件，清单改成 `hello` 0.2.0（`start` 先 trap，还没走到登记服务那一步）。
fn trap_variant(destination: &Path) -> PathBuf {
    support::plugin_variant(
        &trap_dir(),
        destination,
        &[
            ("name: greeter-provider", "name: hello"),
            ("version: 0.3.0", "version: 0.2.0"),
        ],
    )
}

/// `plugin add <dir> --yes`。
fn add_dir(home: &Home, dir: &Path) -> support::CliRun {
    support::run_cli(home, &["plugin", "add", dir.to_str().unwrap(), "--yes"])
}

/// 场景 ③（版本并存）+ 升级成功：`active` / `previous` 切对、两份版本目录都在、`list` 跟着走、
/// `--json` 的 `data` 按 §7.2；`remove <name>@旧版` 仍允许（旧版不是 active）。
#[test]
fn upgrade_switches_pointers_and_keeps_both_versions_on_disk() {
    let (temp, home) = fresh_home("upgrade-flow");
    assert_eq!(add_dir(&home, &hello_dir()).code, 0);
    let v2 = variant(&hello_dir(), &temp.join("hello-0.2.0"), "0.2.0");

    let run = support::run_cli(
        &home,
        &[
            "--json",
            "plugin",
            "upgrade",
            "hello",
            "--source",
            v2.to_str().unwrap(),
            "--yes",
        ],
    );
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert!(
        run.stderr.is_empty(),
        "--json 不该写 stderr：{}",
        run.stderr
    );
    let value = run.json();
    assert_eq!(value["schema"], 1);
    assert_eq!(value["command"], "upgrade");
    assert_eq!(value["ok"], true);
    let data = &value["data"];
    assert_eq!(data["name"], "hello");
    assert_eq!(data["version"], "0.2.0");
    assert_eq!(data["state"], "enabled");
    assert_eq!(data["source"]["kind"], "local");
    assert_eq!(data["source"]["path"], v2.to_str().unwrap());
    assert_eq!(
        data["digest"],
        "sha256:7c83059e02bf2c49ef26737fabedca6f569eccdfa59dbf8b392ab317f9158ca8"
    );
    assert_eq!(data["api"], ">=0.1.0 <0.2.0");
    assert_eq!(data["capabilities"], serde_json::json!(["log", "effect"]));
    assert_eq!(data["entry"]["id"], "hello");
    assert_eq!(data["entry"]["enabled"], true);
    assert_eq!(data["probe"], "ok");
    assert_eq!(data["active"], "0.2.0");
    assert_eq!(data["previous"], "0.1.0");
    assert!(value["findings"].as_array().unwrap().is_empty());
    assert!(value["errors"].as_array().unwrap().is_empty());

    // 锁：active = 0.2.0、previous = 0.1.0、两个版本都在 installed、last_failure 无；
    // 旧版本那条 installed 记录没被改动，新版本记的 source 是新来源路径。
    let lock = Lock::load(&home.lock_file()).expect("lock parses");
    let plugin = lock.plugin("hello").expect("lock has hello");
    assert_eq!(plugin.active.as_deref(), Some("0.2.0"));
    assert_eq!(plugin.previous.as_deref(), Some("0.1.0"));
    let versions: Vec<&str> = plugin
        .installed
        .iter()
        .map(|installed| installed.version.as_str())
        .collect();
    assert_eq!(versions, vec!["0.1.0", "0.2.0"]);
    assert!(plugin.last_failure.is_none());
    assert_eq!(
        plugin
            .installed_version("0.2.0")
            .unwrap()
            .source
            .path
            .as_deref(),
        Some(v2.to_str().unwrap())
    );
    assert_eq!(
        plugin
            .installed_version("0.1.0")
            .unwrap()
            .source
            .path
            .as_deref(),
        Some(hello_dir().to_str().unwrap())
    );

    // 版本并存：旧版目录原样还在（逐字节等于夹具），新版目录也在。
    assert_eq!(
        fs::read(home.version_dir("hello", "0.1.0").join("hello.wasm")).expect("old component"),
        fs::read(hello_dir().join("hello.wasm")).expect("fixture component"),
        "升级不动旧版本目录"
    );
    assert_eq!(
        fs::read_to_string(home.version_dir("hello", "0.1.0").join("manifest.yaml"))
            .expect("old manifest"),
        fs::read_to_string(hello_dir().join("manifest.yaml")).expect("fixture manifest")
    );
    assert!(home
        .version_dir("hello", "0.2.0")
        .join("manifest.yaml")
        .is_file());
    assert!(
        !home.tmp_dir().join("upgrade").exists(),
        "提交后 .tmp/upgrade 不该残留"
    );

    // entry 行保持启用。
    let entries = Entries::load(&home.plugins_yaml()).expect("plugins.yaml parses");
    assert_eq!(entries.disabled("hello"), Some(false));

    // list 跟着指针走（只读）。
    let list = support::run_cli(&home, &["--json", "plugin", "list"]);
    assert_eq!(list.code, 0, "stderr: {}", list.stderr);
    let value = list.json();
    let row = &value["data"]["plugins"][0];
    assert_eq!(row["name"], "hello");
    assert_eq!(row["active"], "0.2.0");
    assert_eq!(row["installed"], serde_json::json!(["0.1.0", "0.2.0"]));
    assert_eq!(row["state"], "enabled");
    assert_eq!(row["last_failure"], serde_json::Value::Null);

    // `remove <name>@旧版` 仍允许（旧版不是 active）：只删旧版的目录与锁条目，active 不动。
    let remove = support::run_cli(&home, &["plugin", "remove", "hello@0.1.0"]);
    assert_eq!(remove.code, 0, "stderr: {}", remove.stderr);
    assert!(!home.version_dir("hello", "0.1.0").exists());
    assert!(home.version_dir("hello", "0.2.0").is_dir());
    let lock = Lock::load(&home.lock_file()).expect("lock parses");
    let plugin = lock.plugin("hello").expect("lock has hello");
    assert_eq!(plugin.active.as_deref(), Some("0.2.0"));
    assert!(
        plugin.previous.is_none(),
        "previous 指向被删的 0.1.0 → 清掉"
    );
    assert_eq!(plugin.installed.len(), 1);
}

/// 验收 9（M5-AC09）场景 ①：升级到 `start` 里 trap 的 v2 → 退出 6、`active` 仍旧版、`last_failure`
/// 记新版、`list` 的 active 仍是 v1、旧版目录仍在、起宿主仍加载旧版。
#[test]
fn upgrade_to_trapping_version_exits_6_and_keeps_old_version_active() {
    let (temp, home) = fresh_home("upgrade-trap");
    assert_eq!(add_dir(&home, &hello_dir()).code, 0);
    let trap = trap_variant(&temp.join("hello-0.2.0-trap"));

    let failed = support::run_cli(
        &home,
        &[
            "plugin",
            "upgrade",
            "hello",
            "--source",
            trap.to_str().unwrap(),
            "--yes",
        ],
    );
    assert_eq!(failed.code, 6, "stderr: {}", failed.stderr);
    assert!(
        failed.stderr.contains("plugin.activation_failed"),
        "{}",
        failed.stderr
    );
    assert!(failed.stderr.contains("wasm.trap"), "{}", failed.stderr);
    assert!(failed.stderr.contains("0.2.0"), "{}", failed.stderr);
    assert!(
        failed.stderr.contains("0.1.0"),
        "消息要写清旧版仍在服务：{}",
        failed.stderr
    );
    assert!(failed.stdout.is_empty(), "stdout: {}", failed.stdout);

    // 锁：active 仍旧版、previous 不动（无）、last_failure 记新版、两个版本都在 installed。
    let lock = Lock::load(&home.lock_file()).expect("lock parses");
    let plugin = lock.plugin("hello").expect("lock has hello");
    assert_eq!(plugin.active.as_deref(), Some("0.1.0"));
    assert!(plugin.previous.is_none(), "失败时 previous 不动");
    let versions: Vec<&str> = plugin
        .installed
        .iter()
        .map(|installed| installed.version.as_str())
        .collect();
    assert_eq!(versions, vec!["0.1.0", "0.2.0"]);
    let failure = plugin.last_failure.as_ref().expect("last_failure 入锁");
    assert_eq!(failure.version, "0.2.0");
    assert_eq!(failure.code, "wasm.trap");
    assert!(!failure.message.is_empty());
    assert!(failure.at.ends_with('Z'), "{}", failure.at);

    // entry 行保持原状态（启用）。
    let entries = Entries::load(&home.plugins_yaml()).expect("plugins.yaml parses");
    assert_eq!(entries.disabled("hello"), Some(false));

    // 旧版目录在、新版目录也落盘了（已装但没激活）。
    assert!(home
        .version_dir("hello", "0.1.0")
        .join("hello.wasm")
        .is_file());
    assert!(home
        .version_dir("hello", "0.2.0")
        .join("reload_trap.wasm")
        .is_file());

    // list：active 仍是 0.1.0、last_failure 带版本与码、state 仍 enabled。
    let list = support::run_cli(&home, &["--json", "plugin", "list"]);
    assert_eq!(list.code, 0, "stderr: {}", list.stderr);
    let value = list.json();
    let row = &value["data"]["plugins"][0];
    assert_eq!(row["name"], "hello");
    assert_eq!(row["active"], "0.1.0");
    assert_eq!(row["installed"], serde_json::json!(["0.1.0", "0.2.0"]));
    assert_eq!(row["state"], "enabled");
    assert_eq!(row["last_failure"]["version"], "0.2.0");
    assert_eq!(row["last_failure"]["code"], "wasm.trap");
    let human = support::run_cli(&home, &["plugin", "list"]);
    assert_eq!(human.code, 0, "stderr: {}", human.stderr);
    assert!(
        human.stderr.contains("v0.2.0 failed: wasm.trap"),
        "{}",
        human.stderr
    );

    // 起宿主：加载的仍是旧版（清单行有 version=0.1.0 与旧版目录）。
    let mut host = support::HostProcess::start(&home);
    let line = host.wait_for_line("manifest entry=managed:hello");
    assert!(line.contains("version=0.1.0"), "{line}");
    assert!(
        line.contains(&home.version_dir("hello", "0.1.0").display().to_string()),
        "{line}"
    );
    host.wait_for_line("entry=managed:hello phase=active");
    host.wait_for_line("helloworld");
    host.signal("TERM");
    assert_eq!(host.wait_exit(), 0, "stderr: {}", host.stderr());

    // --json 的失败外壳：ok=false、errors[0] 是 plugin.activation_failed、data 带 state / probe /
    // last_failure / active。
    let json_failed = support::run_cli(
        &home,
        &[
            "--json",
            "plugin",
            "upgrade",
            "hello",
            "--source",
            trap.to_str().unwrap(),
            "--yes",
        ],
    );
    assert_eq!(json_failed.code, 6, "stderr: {}", json_failed.stderr);
    assert!(
        json_failed.stderr.is_empty(),
        "--json 不该写 stderr：{}",
        json_failed.stderr
    );
    let value = json_failed.json();
    assert_eq!(value["command"], "upgrade");
    assert_eq!(value["ok"], false);
    assert_eq!(value["errors"][0]["code"], "plugin.activation_failed");
    let data = &value["data"];
    assert_eq!(data["name"], "hello");
    assert_eq!(data["version"], "0.2.0");
    assert_eq!(data["state"], "enabled");
    assert_eq!(data["probe"], "failed");
    assert_eq!(data["entry"]["enabled"], true);
    assert_eq!(data["active"], "0.1.0");
    assert_eq!(data["previous"], serde_json::Value::Null);
    assert_eq!(data["last_failure"]["version"], "0.2.0");
    assert_eq!(data["last_failure"]["code"], "wasm.trap");
}

/// 验收 10（M5-AC10）场景 ②：`upgrade --rollback` 交换 `active` / `previous`，再起宿主加载旧版；
/// 再回滚一次能切回去（交换语义）。
#[test]
fn rollback_swaps_pointers_and_host_loads_the_previous_version() {
    let (temp, home) = fresh_home("upgrade-rollback");
    assert_eq!(add_dir(&home, &hello_dir()).code, 0);
    let v2 = variant(&hello_dir(), &temp.join("hello-0.2.0"), "0.2.0");
    let up = support::run_cli(
        &home,
        &[
            "plugin",
            "upgrade",
            "hello",
            "--source",
            v2.to_str().unwrap(),
            "--yes",
        ],
    );
    assert_eq!(up.code, 0, "stderr: {}", up.stderr);
    assert!(
        up.stderr.contains("upgraded hello: 0.1.0 -> 0.2.0"),
        "{}",
        up.stderr
    );
    assert!(up.stderr.contains("probe:        ok"), "{}", up.stderr);
    assert!(up.stderr.contains("active:       0.2.0"), "{}", up.stderr);
    assert!(up.stderr.contains("previous:     0.1.0"), "{}", up.stderr);

    // --rollback：交换 active / previous（previous 记回 0.2.0）；退出 0、探针 ok、entry 行启用。
    let back = support::run_cli(&home, &["plugin", "upgrade", "hello", "--rollback"]);
    assert_eq!(back.code, 0, "stderr: {}", back.stderr);
    assert!(
        back.stderr.contains("rolled back hello: 0.2.0 -> 0.1.0"),
        "{}",
        back.stderr
    );
    assert!(back.stderr.contains("probe:        ok"), "{}", back.stderr);
    assert!(
        back.stderr.contains("entry:        id=hello enabled=true"),
        "{}",
        back.stderr
    );
    assert!(back.stdout.is_empty(), "stdout: {}", back.stdout);

    let lock = Lock::load(&home.lock_file()).expect("lock parses");
    let plugin = lock.plugin("hello").expect("lock has hello");
    assert_eq!(plugin.active.as_deref(), Some("0.1.0"));
    assert_eq!(plugin.previous.as_deref(), Some("0.2.0"));
    assert_eq!(plugin.installed.len(), 2);
    let entries = Entries::load(&home.plugins_yaml()).expect("plugins.yaml parses");
    assert_eq!(entries.disabled("hello"), Some(false));

    // 再起宿主：加载的是旧版（0.1.0 的目录）。
    let mut host = support::HostProcess::start(&home);
    let line = host.wait_for_line("manifest entry=managed:hello");
    assert!(line.contains("version=0.1.0"), "{line}");
    assert!(
        line.contains(&home.version_dir("hello", "0.1.0").display().to_string()),
        "{line}"
    );
    host.wait_for_line("helloworld");
    host.signal("TERM");
    assert_eq!(host.wait_exit(), 0, "stderr: {}", host.stderr());

    // 交换语义：再 rollback 一次切回 0.2.0；--json 的 data 带 rollback / active / previous。
    let again = support::run_cli(
        &home,
        &["--json", "plugin", "upgrade", "hello", "--rollback"],
    );
    assert_eq!(again.code, 0, "stderr: {}", again.stderr);
    let value = again.json();
    assert_eq!(value["command"], "upgrade");
    assert_eq!(value["ok"], true);
    let data = &value["data"];
    assert_eq!(data["name"], "hello");
    assert_eq!(data["version"], "0.2.0");
    assert_eq!(data["state"], "enabled");
    assert_eq!(data["probe"], "ok");
    assert_eq!(data["active"], "0.2.0");
    assert_eq!(data["previous"], "0.1.0");
    assert_eq!(data["rollback"], true);
    assert_eq!(data["entry"]["enabled"], true);
    assert_eq!(
        data["digest"],
        "sha256:7c83059e02bf2c49ef26737fabedca6f569eccdfa59dbf8b392ab317f9158ca8"
    );
    let lock = Lock::load(&home.lock_file()).expect("lock parses");
    let plugin = lock.plugin("hello").expect("lock has hello");
    assert_eq!(plugin.active.as_deref(), Some("0.2.0"));
    assert_eq!(plugin.previous.as_deref(), Some("0.1.0"));
}

/// 没有 `previous` 时 `--rollback` → `plugin.state_conflict`（退出 7，「没有可回滚的版本」），不改任何东西；
/// 没装的插件 `--rollback` → `plugin.not_installed`（退出 3）。
#[test]
fn rollback_without_previous_exits_7_and_changes_nothing() {
    let (_temp, home) = fresh_home("upgrade-no-previous");
    assert_eq!(add_dir(&home, &hello_dir()).code, 0);
    let before = support::snapshot_store(&home);
    let run = support::run_cli(&home, &["plugin", "upgrade", "hello", "--rollback"]);
    assert_eq!(run.code, 7, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("plugin.state_conflict"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("previous"), "{}", run.stderr);
    assert!(run.stderr.contains("没有可回滚的版本"), "{}", run.stderr);
    assert_eq!(support::snapshot_store(&home), before);

    let (_, other_home) = fresh_home("upgrade-no-previous-other");
    let not_installed =
        support::run_cli(&other_home, &["plugin", "upgrade", "hello", "--rollback"]);
    assert_eq!(not_installed.code, 3, "stderr: {}", not_installed.stderr);
    assert!(
        not_installed.stderr.contains("plugin.not_installed"),
        "{}",
        not_installed.stderr
    );
}

/// 回滚探针失败（「上一版本身也坏了」）→ 不动、退出 6：三处逐字节不变、指针不换、也不记 `last_failure`。
#[test]
fn rollback_probe_failure_keeps_the_pointers_and_exits_6() {
    let (temp, home) = fresh_home("upgrade-rollback-trap");
    assert_eq!(add_dir(&home, &hello_dir()).code, 0);
    let v2 = variant(&hello_dir(), &temp.join("hello-0.2.0"), "0.2.0");
    let up = support::run_cli(
        &home,
        &[
            "plugin",
            "upgrade",
            "hello",
            "--source",
            v2.to_str().unwrap(),
            "--yes",
        ],
    );
    assert_eq!(up.code, 0, "stderr: {}", up.stderr);
    // 先回滚到 0.1.0（active=0.1.0、previous=0.2.0），再把 0.2.0 的目录弄坏。
    let first = support::run_cli(&home, &["plugin", "upgrade", "hello", "--rollback"]);
    assert_eq!(first.code, 0, "stderr: {}", first.stderr);
    fs::write(
        home.version_dir("hello", "0.2.0").join("manifest.yaml"),
        "manifest: 1\nname: hello\n",
    )
    .expect("corrupt the previous version's manifest");

    let before = support::snapshot_store(&home);
    let run = support::run_cli(&home, &["plugin", "upgrade", "hello", "--rollback"]);
    assert_eq!(run.code, 6, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("plugin.activation_failed"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("0.2.0"), "{}", run.stderr);
    assert!(
        run.stderr.contains("wasm.manifest"),
        "根因码要透出：{}",
        run.stderr
    );

    assert_eq!(
        support::snapshot_store(&home),
        before,
        "回滚失败不动三处（不写锁、不写条目）"
    );
    let lock = Lock::load(&home.lock_file()).expect("lock parses");
    let plugin = lock.plugin("hello").expect("lock has hello");
    assert_eq!(plugin.active.as_deref(), Some("0.1.0"));
    assert_eq!(plugin.previous.as_deref(), Some("0.2.0"));
    assert!(
        plugin.last_failure.is_none(),
        "回滚失败不记 last_failure（§8.2：失败 → 不动）"
    );

    // 宿主照旧加载 active 的 0.1.0。
    let mut host = support::HostProcess::start(&home);
    let line = host.wait_for_line("manifest entry=managed:hello");
    assert!(line.contains("version=0.1.0"), "{line}");
    host.wait_for_line("helloworld");
    host.signal("TERM");
    assert_eq!(host.wait_exit(), 0, "stderr: {}", host.stderr());
}

/// 升级成功后 `last_failure` 清掉（之前那次失败记录不再挂着）。
#[test]
fn upgrade_success_clears_last_failure() {
    let (temp, home) = fresh_home("upgrade-clear-failure");
    assert_eq!(add_dir(&home, &hello_dir()).code, 0);
    let trap = trap_variant(&temp.join("hello-0.2.0-trap"));
    let failed = support::run_cli(
        &home,
        &[
            "plugin",
            "upgrade",
            "hello",
            "--source",
            trap.to_str().unwrap(),
            "--yes",
        ],
    );
    assert_eq!(failed.code, 6, "stderr: {}", failed.stderr);
    assert!(Lock::load(&home.lock_file())
        .unwrap()
        .plugin("hello")
        .unwrap()
        .last_failure
        .is_some());

    // 再升级到一个正常的 0.3.0（`hello` 组件只改清单 version）：成功 → `last_failure` 清掉。
    let v3 = variant(&hello_dir(), &temp.join("hello-0.3.0"), "0.3.0");
    let ok = support::run_cli(
        &home,
        &[
            "plugin",
            "upgrade",
            "hello",
            "--source",
            v3.to_str().unwrap(),
            "--yes",
        ],
    );
    assert_eq!(ok.code, 0, "stderr: {}", ok.stderr);
    assert!(
        ok.stderr.contains("upgraded hello: 0.1.0 -> 0.3.0"),
        "{}",
        ok.stderr
    );
    let lock = Lock::load(&home.lock_file()).expect("lock parses");
    let plugin = lock.plugin("hello").expect("lock has hello");
    assert_eq!(plugin.active.as_deref(), Some("0.3.0"));
    assert_eq!(plugin.previous.as_deref(), Some("0.1.0"));
    assert!(
        plugin.last_failure.is_none(),
        "升级成功 → last_failure 清掉"
    );
    let list = support::run_cli(&home, &["--json", "plugin", "list"]);
    assert_eq!(list.code, 0, "stderr: {}", list.stderr);
    let value = list.json();
    let row = &value["data"]["plugins"][0];
    assert_eq!(row["active"], "0.3.0");
    assert_eq!(row["last_failure"], serde_json::Value::Null);
    assert_eq!(row["state"], "enabled");
}

/// 同版本已装且摘要相同、目标版本已经是 active 且 entry 启用 → 幂等（退出 0、不写任何文件）。
#[test]
fn upgrading_to_the_active_version_is_idempotent_and_writes_nothing() {
    let (_temp, home) = fresh_home("upgrade-idempotent");
    assert_eq!(add_dir(&home, &hello_dir()).code, 0);
    let before = support::snapshot_store(&home);
    let run = support::run_cli(
        &home,
        &[
            "--json",
            "plugin",
            "upgrade",
            "hello@0.1.0",
            "--source",
            hello_dir().to_str().unwrap(),
            "--yes",
        ],
    );
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let value = run.json();
    assert_eq!(value["command"], "upgrade");
    assert_eq!(value["ok"], true);
    let data = &value["data"];
    assert_eq!(data["version"], "0.1.0");
    assert_eq!(data["state"], "enabled");
    assert_eq!(data["probe"], "skipped");
    assert_eq!(data["already_installed"], true);
    assert_eq!(data["active"], "0.1.0");
    assert_eq!(data["previous"], serde_json::Value::Null);
    assert_eq!(support::snapshot_store(&home), before, "幂等不改任何文件");
    assert!(!home.tmp_dir().join("upgrade").exists());

    let human = support::run_cli(
        &home,
        &[
            "plugin",
            "upgrade",
            "hello",
            "--source",
            hello_dir().to_str().unwrap(),
            "--yes",
        ],
    );
    assert_eq!(human.code, 0, "stderr: {}", human.stderr);
    assert!(
        human.stderr.contains("already installed: hello@0.1.0"),
        "{}",
        human.stderr
    );
    assert!(
        human.stderr.contains("already active and enabled"),
        "{}",
        human.stderr
    );
    assert_eq!(support::snapshot_store(&home), before);
}

/// 目标版本已在锁里（同摘要）但不是 active：不重装、换 `active`（允许降级）；位置参数写成路径也认。
#[test]
fn upgrade_to_an_already_installed_older_version_switches_active() {
    let (temp, home) = fresh_home("upgrade-switch");
    assert_eq!(add_dir(&home, &hello_dir()).code, 0);
    let v2 = variant(&hello_dir(), &temp.join("hello-0.2.0"), "0.2.0");
    let up = support::run_cli(
        &home,
        &[
            "plugin",
            "upgrade",
            "hello",
            "--source",
            v2.to_str().unwrap(),
            "--yes",
        ],
    );
    assert_eq!(up.code, 0, "stderr: {}", up.stderr);
    let installed_before = Lock::load(&home.lock_file())
        .unwrap()
        .plugin("hello")
        .unwrap()
        .installed
        .clone();

    // 位置参数写成路径（§7.1 第 1 行）：名字 / 版本从清单读，0.1.0 已装 → 只切指针。
    let back = support::run_cli(
        &home,
        &["plugin", "upgrade", hello_dir().to_str().unwrap(), "--yes"],
    );
    assert_eq!(back.code, 0, "stderr: {}", back.stderr);
    assert!(
        back.stderr.contains("upgraded hello: 0.2.0 -> 0.1.0"),
        "{}",
        back.stderr
    );
    assert!(back.stderr.contains("probe:        ok"), "{}", back.stderr);
    let lock = Lock::load(&home.lock_file()).expect("lock parses");
    let plugin = lock.plugin("hello").expect("lock has hello");
    assert_eq!(plugin.active.as_deref(), Some("0.1.0"));
    assert_eq!(plugin.previous.as_deref(), Some("0.2.0"));
    assert_eq!(
        plugin.installed, installed_before,
        "已装那份不重写（installed 记录逐字段不变）"
    );
}

/// 目标插件没装 → `plugin.not_installed`（退出 3）、不改任何东西（名字形态与路径形态都算）。
#[test]
fn upgrade_of_a_plugin_that_is_not_installed_exits_3_and_changes_nothing() {
    let (_temp, home) = fresh_home("upgrade-not-installed");
    let before = support::snapshot_store(&home);
    let run = support::run_cli(
        &home,
        &[
            "plugin",
            "upgrade",
            "hello",
            "--source",
            hello_dir().to_str().unwrap(),
            "--yes",
        ],
    );
    assert_eq!(run.code, 3, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("plugin.not_installed"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("hello"), "{}", run.stderr);
    assert_eq!(support::snapshot_store(&home), before);
    assert!(!home.plugins_dir().exists(), "没装 → 不该留下 plugins/");
    assert!(
        !home.tmp_dir().join("upgrade").exists(),
        "没装 → 不该留下暂存"
    );

    let by_path = support::run_cli(
        &home,
        &["plugin", "upgrade", hello_dir().to_str().unwrap(), "--yes"],
    );
    assert_eq!(by_path.code, 3, "stderr: {}", by_path.stderr);
    assert!(
        by_path.stderr.contains("plugin.not_installed"),
        "{}",
        by_path.stderr
    );
    assert_eq!(support::snapshot_store(&home), before);
    assert!(!home.tmp_dir().join("upgrade").exists());
}

/// 同 `name@version` 已在锁里但摘要不同 → `plugin.digest_conflict`（退出 7），不改任何东西。
#[test]
fn upgrade_same_version_with_a_different_digest_conflicts() {
    let (temp, home) = fresh_home("upgrade-digest-conflict");
    assert_eq!(add_dir(&home, &hello_dir()).code, 0);
    // 同名同版本（hello 0.1.0）、组件换成 reload-trap 那份（静态校验过，载荷摘要不同）。
    let conflict = temp.join("hello-conflict-0.1.0");
    fs::create_dir_all(&conflict).expect("create conflict dir");
    let manifest = fs::read_to_string(trap_dir().join("manifest.yaml"))
        .expect("read trap manifest")
        .replace("name: greeter-provider", "name: hello")
        .replace("version: 0.3.0", "version: 0.1.0");
    fs::write(conflict.join("manifest.yaml"), manifest).expect("write conflict manifest");
    fs::copy(
        trap_dir().join("reload_trap.wasm"),
        conflict.join("reload_trap.wasm"),
    )
    .expect("copy conflict component");

    let before = support::snapshot_store(&home);
    let run = support::run_cli(
        &home,
        &[
            "plugin",
            "upgrade",
            "hello@0.1.0",
            "--source",
            conflict.to_str().unwrap(),
            "--yes",
        ],
    );
    assert_eq!(run.code, 7, "stderr: {}", run.stderr);
    assert!(
        run.stderr.contains("plugin.digest_conflict"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("hello"), "{}", run.stderr);
    assert_eq!(support::snapshot_store(&home), before);
}

/// 非 TTY 且没有 `--yes` → `plugin.usage`（退出 2）、不落盘、提示「非交互环境请加 --yes」。
#[test]
fn upgrade_without_yes_in_non_interactive_mode_exits_2_and_writes_nothing() {
    let (temp, home) = fresh_home("upgrade-nontty");
    assert_eq!(add_dir(&home, &hello_dir()).code, 0);
    let v2 = variant(&hello_dir(), &temp.join("hello-0.2.0"), "0.2.0");
    let before = support::snapshot_store(&home);
    let run = support::run_cli(
        &home,
        &[
            "plugin",
            "upgrade",
            "hello",
            "--source",
            v2.to_str().unwrap(),
        ],
    );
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
    assert!(
        run.stderr.contains("usage: rscordis plugin upgrade"),
        "{}",
        run.stderr
    );
    assert_eq!(support::snapshot_store(&home), before);
    assert!(!home.tmp_dir().join("upgrade").exists());
    assert!(!home.version_dir("hello", "0.2.0").exists());
    assert!(run.stdout.is_empty(), "stdout: {}", run.stdout);
}

/// 确认环节（TTY）：回答 `n` → 拒绝（退出 1、`cancelled`、三处逐字节不变）；回答 `Yes` → 升级成功。
#[test]
fn upgrade_confirmation_rejects_and_accepts_in_a_pty() {
    let (temp, home) = fresh_home("upgrade-confirm");
    assert_eq!(add_dir(&home, &hello_dir()).code, 0);
    let v2 = variant(&hello_dir(), &temp.join("hello-0.2.0"), "0.2.0");
    let v2_arg = v2.to_str().unwrap().to_owned();

    let before = support::snapshot_store(&home);
    let rejected = support::run_cli_in_pty(
        &home,
        &["plugin", "upgrade", "hello", "--source", &v2_arg],
        "n\n",
    );
    assert_eq!(rejected.code, 1, "output: {}", rejected.stdout);
    let output = rejected.stdout;
    assert!(output.contains("about to install:"), "{output}");
    assert!(output.contains("name:      hello"), "{output}");
    assert!(output.contains("version:   0.2.0"), "{output}");
    assert!(output.contains("(local)"), "{output}");
    assert!(output.contains("digest:    sha256:7c83"), "{output}");
    assert!(output.contains("proceed? [y/N]"), "{output}");
    assert!(output.contains("cancelled"), "{output}");
    assert_eq!(
        support::snapshot_store(&home),
        before,
        "拒绝后三处要逐字节不变"
    );
    assert!(!home.tmp_dir().join("upgrade").exists());

    let accepted = support::run_cli_in_pty(
        &home,
        &["plugin", "upgrade", "hello", "--source", &v2_arg],
        "Yes\n",
    );
    assert_eq!(accepted.code, 0, "output: {}", accepted.stdout);
    assert!(
        accepted.stdout.contains("upgraded hello: 0.1.0 -> 0.2.0"),
        "{}",
        accepted.stdout
    );
    let lock = Lock::load(&home.lock_file()).expect("lock parses");
    assert_eq!(
        lock.plugin("hello")
            .expect("lock has hello")
            .active
            .as_deref(),
        Some("0.2.0")
    );
}

/// `--no-probe` 跳过探针（仍做静态校验），输出 `probe: skipped`：upgrade 与 --rollback 两边都认。
#[test]
fn no_probe_skips_the_probe_for_upgrade_and_rollback() {
    let (temp, home) = fresh_home("upgrade-no-probe");
    assert_eq!(add_dir(&home, &hello_dir()).code, 0);
    let trap = trap_variant(&temp.join("hello-0.2.0-trap"));
    // 新版 `start` 里 trap，但 `--no-probe` 不探针 → 退出 0、probe: skipped、active 切到新版。
    let up = support::run_cli(
        &home,
        &[
            "plugin",
            "upgrade",
            "hello",
            "--source",
            trap.to_str().unwrap(),
            "--yes",
            "--no-probe",
        ],
    );
    assert_eq!(up.code, 0, "stderr: {}", up.stderr);
    assert!(up.stderr.contains("probe:        skipped"), "{}", up.stderr);
    let lock = Lock::load(&home.lock_file()).expect("lock parses");
    let plugin = lock.plugin("hello").expect("lock has hello");
    assert_eq!(plugin.active.as_deref(), Some("0.2.0"));
    assert_eq!(plugin.previous.as_deref(), Some("0.1.0"));
    assert!(plugin.last_failure.is_none());
    let entries = Entries::load(&home.plugins_yaml()).expect("plugins.yaml parses");
    assert_eq!(entries.disabled("hello"), Some(false));

    // 回滚也用 `--no-probe`：跳过探针、仍做静态校验 → 切回 0.1.0。
    let back = support::run_cli(
        &home,
        &["plugin", "upgrade", "hello", "--rollback", "--no-probe"],
    );
    assert_eq!(back.code, 0, "stderr: {}", back.stderr);
    assert!(
        back.stderr.contains("probe:        skipped"),
        "{}",
        back.stderr
    );
    let lock = Lock::load(&home.lock_file()).expect("lock parses");
    let plugin = lock.plugin("hello").expect("lock has hello");
    assert_eq!(plugin.active.as_deref(), Some("0.1.0"));
    assert_eq!(plugin.previous.as_deref(), Some("0.2.0"));

    // `--json` 的 `probe` 也写 `skipped`。
    let json = support::run_cli(
        &home,
        &[
            "--json",
            "plugin",
            "upgrade",
            "hello",
            "--rollback",
            "--no-probe",
        ],
    );
    assert_eq!(json.code, 0, "stderr: {}", json.stderr);
    let value = json.json();
    let data = &value["data"];
    assert_eq!(data["probe"], "skipped");
    assert_eq!(data["active"], "0.2.0");
    assert_eq!(data["previous"], "0.1.0");
    assert_eq!(data["rollback"], true);
}

/// 用法错（退出 2）：位置参数与来源包对不上、`--rollback` 收版本 / 来源开关、不加 `rollback` 子命令、
/// registry 来源的 upgrade 不属本卡；这些都不改任何东西。
#[test]
fn upgrade_rejects_mismatched_targets_and_non_local_sources_as_usage_errors() {
    let (_temp, home) = fresh_home("upgrade-usage");
    assert_eq!(add_dir(&home, &hello_dir()).code, 0);
    let timer = support::fixtures_dir().join("timer-guest");
    assert_eq!(add_dir(&home, &timer).code, 0);
    let before = support::snapshot_store(&home);
    let hello_arg = hello_dir().to_str().unwrap().to_owned();

    // 位置参数的版本与来源清单写的不一致。
    let wrong_version = support::run_cli(
        &home,
        &[
            "plugin",
            "upgrade",
            "hello@9.9.9",
            "--source",
            &hello_arg,
            "--yes",
        ],
    );
    assert_eq!(wrong_version.code, 2, "stderr: {}", wrong_version.stderr);
    assert!(
        wrong_version.stderr.contains("plugin.usage"),
        "{}",
        wrong_version.stderr
    );
    assert!(
        wrong_version.stderr.contains("9.9.9") && wrong_version.stderr.contains("0.1.0"),
        "{}",
        wrong_version.stderr
    );
    assert!(
        wrong_version
            .stderr
            .contains("usage: rscordis plugin upgrade"),
        "{}",
        wrong_version.stderr
    );

    // 位置参数的名字（已装的 timer-guest）与来源清单（hello）不一致。
    let wrong_name = support::run_cli(
        &home,
        &[
            "plugin",
            "upgrade",
            "timer-guest",
            "--source",
            &hello_arg,
            "--yes",
        ],
    );
    assert_eq!(wrong_name.code, 2, "stderr: {}", wrong_name.stderr);
    assert!(
        wrong_name.stderr.contains("plugin.usage"),
        "{}",
        wrong_name.stderr
    );
    assert!(
        wrong_name.stderr.contains("timer-guest") && wrong_name.stderr.contains("hello"),
        "{}",
        wrong_name.stderr
    );

    // `--rollback` 不收版本、也不收来源开关。
    for argv in [
        vec!["plugin", "upgrade", "hello@0.1.0", "--rollback"],
        vec![
            "plugin",
            "upgrade",
            "hello",
            "--rollback",
            "--source",
            &hello_arg,
        ],
        vec![
            "plugin",
            "upgrade",
            "hello",
            "--rollback",
            "--registry",
            "ghcr.io",
        ],
    ] {
        let run = support::run_cli(&home, &argv);
        assert_eq!(run.code, 2, "{argv:?} → stderr: {}", run.stderr);
        assert!(
            run.stderr.contains("plugin.usage"),
            "{argv:?} → {}",
            run.stderr
        );
    }

    // 不加 `rollback` 子命令：未知子命令 → plugin.usage（退出 2）。
    let subcommand = support::run_cli(&home, &["plugin", "rollback", "hello"]);
    assert_eq!(subcommand.code, 2, "stderr: {}", subcommand.stderr);
    assert!(
        subcommand.stderr.contains("plugin.usage"),
        "{}",
        subcommand.stderr
    );

    // registry 来源的 upgrade 不属本卡（T7）→ plugin.usage（退出 2）。
    let registry = support::run_cli(
        &home,
        &[
            "plugin",
            "upgrade",
            "hello@0.1.0",
            "--registry",
            "ghcr.io",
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

    // vendored 来源的 upgrade 也不属本卡（T9 的来源入口在 `add` 上）→ plugin.usage（退出 2）：
    // `--vendor` 传进 `resolve_plugin_source`（allow_non_local = false），落到 vendor 来源被拒；
    // 消息要指向 `add <name>@<version> --vendor`（评审 8 条 minor 里的那条：这条分支之前没钉）。
    let vendored = support::run_cli(
        &home,
        &["plugin", "upgrade", "hello@0.1.0", "--vendor", "--yes"],
    );
    assert_eq!(vendored.code, 2, "stderr: {}", vendored.stderr);
    assert!(
        vendored.stderr.contains("plugin.usage"),
        "{}",
        vendored.stderr
    );
    assert!(vendored.stderr.contains("vendor"), "{}", vendored.stderr);
    assert!(
        vendored.stderr.contains("add <name>@<version> --vendor"),
        "消息要给出 vendored 的入口：{}",
        vendored.stderr
    );

    assert_eq!(support::snapshot_store(&home), before, "用法错不改任何东西");
}

/// entry 行 `disabled` 的口径（§6.6：探针通过是 `enabled` 的进入条件）：升级**失败** → 行保持原状态
/// （停用的还是停用）；升级 / 回滚**成功** → 行写回 `disabled: false`（原本停用的行被重新启用）。
#[test]
fn upgrade_keeps_a_disabled_row_on_failure_and_reenables_it_on_success() {
    let (temp, home) = fresh_home("upgrade-disabled-row");
    assert_eq!(add_dir(&home, &hello_dir()).code, 0);
    let disabled = support::run_cli(&home, &["plugin", "disable", "hello"]);
    assert_eq!(disabled.code, 0, "stderr: {}", disabled.stderr);
    let entries = Entries::load(&home.plugins_yaml()).expect("plugins.yaml parses");
    assert_eq!(entries.disabled("hello"), Some(true), "先把行停用");

    // 失败（start 里 trap 的 0.2.0）：退出 6，entry 行保持原状态（仍 disabled）、active 仍是 0.1.0。
    let trap = trap_variant(&temp.join("hello-0.2.0-trap"));
    let failed = support::run_cli(
        &home,
        &[
            "plugin",
            "upgrade",
            "hello",
            "--source",
            trap.to_str().unwrap(),
            "--yes",
        ],
    );
    assert_eq!(failed.code, 6, "stderr: {}", failed.stderr);
    let entries = Entries::load(&home.plugins_yaml()).expect("plugins.yaml parses");
    assert_eq!(entries.disabled("hello"), Some(true), "失败不动 entry 行");
    let lock = Lock::load(&home.lock_file()).expect("lock parses");
    let plugin = lock.plugin("hello").expect("lock has hello");
    assert_eq!(plugin.active.as_deref(), Some("0.1.0"));
    assert!(plugin.previous.is_none());

    // 成功（正常的 0.3.0）：行写回 disabled: false（原本停用的行被重新启用）、active / previous 切对。
    let v3 = variant(&hello_dir(), &temp.join("hello-0.3.0"), "0.3.0");
    let ok = support::run_cli(
        &home,
        &[
            "plugin",
            "upgrade",
            "hello",
            "--source",
            v3.to_str().unwrap(),
            "--yes",
        ],
    );
    assert_eq!(ok.code, 0, "stderr: {}", ok.stderr);
    assert!(
        ok.stderr.contains("entry:        id=hello enabled=true"),
        "{}",
        ok.stderr
    );
    let entries = Entries::load(&home.plugins_yaml()).expect("plugins.yaml parses");
    assert_eq!(
        entries.disabled("hello"),
        Some(false),
        "升级成功 → 行写回 disabled: false"
    );
    let lock = Lock::load(&home.lock_file()).expect("lock parses");
    let plugin = lock.plugin("hello").expect("lock has hello");
    assert_eq!(plugin.active.as_deref(), Some("0.3.0"));
    assert_eq!(plugin.previous.as_deref(), Some("0.1.0"));
    assert!(plugin.last_failure.is_none());
    let list = support::run_cli(&home, &["--json", "plugin", "list"]);
    assert_eq!(list.code, 0, "stderr: {}", list.stderr);
    let value = list.json();
    let row = &value["data"]["plugins"][0];
    assert_eq!(row["state"], "enabled");
    assert_eq!(row["entry"]["enabled"], true);

    // 回滚成功同样把行写回 disabled: false（再停用一次、然后回滚到 0.1.0 → 行被启用）。
    let disable_again = support::run_cli(&home, &["plugin", "disable", "hello"]);
    assert_eq!(disable_again.code, 0, "stderr: {}", disable_again.stderr);
    let entries = Entries::load(&home.plugins_yaml()).expect("plugins.yaml parses");
    assert_eq!(entries.disabled("hello"), Some(true));
    let back = support::run_cli(&home, &["plugin", "upgrade", "hello", "--rollback"]);
    assert_eq!(back.code, 0, "stderr: {}", back.stderr);
    let entries = Entries::load(&home.plugins_yaml()).expect("plugins.yaml parses");
    assert_eq!(
        entries.disabled("hello"),
        Some(false),
        "回滚成功 → 行写回 disabled: false"
    );
    let lock = Lock::load(&home.lock_file()).expect("lock parses");
    assert_eq!(
        lock.plugin("hello")
            .expect("lock has hello")
            .active
            .as_deref(),
        Some("0.1.0")
    );
}
