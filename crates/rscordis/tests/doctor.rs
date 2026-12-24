//! `rscordis plugin doctor` 的黑盒用例（M5 方案 §8.6 / §10.3 / §7.2；验收 13）：D1–D16、`--json`、`--fast`、
//! 退出码 0 / 8、只读（前后文件哈希一致）。全部用临时 home（不读环境变量里的 home、不污染真实 home）。
//!
//! 夹具：仓库里已有的 `crates/cordis-wasm/tests/fixtures/hello`（插件名 `hello`，`start` 里打 `helloworld`）；
//! 健康 home 走真实 CLI `plugin add <hello 目录> --yes` 装出来（锁 / 目录 / entry 行 / 探针都齐）。
//! D14 用假 `wkg`（`tests/support/bin/wkg`）：版本号跟着 `SUPPORTED_VERSION_LINE` 走，不写死
//! （T10 换版本线时用例跟着常量走）。

mod support;

use std::fs::{self, OpenOptions};
use std::path::Path;
use std::time::{Duration, SystemTime};

use cordis_plugin_store::{
    cached_index_path, sha256_digest, write_cached_index, write_index_sources, Entries, Home,
    IndexSource, Lock,
};
use serde_json::Value;

use rscordis::doctor::{
    CODE_ENTRY_INACTIVE, CODE_ENTRY_INVALID, CODE_ENTRY_UNMANAGED, CODE_INDEX_CACHE_INVALID,
    CODE_INDEX_SOURCES_INVALID, CODE_INDEX_STALE, CODE_TMP_RESIDUE, EXIT_INCONSISTENT,
};
use rscordis::tools::wkg::SUPPORTED_VERSION_LINE;

/// 一个空 home（目录都还没建）。
fn fresh_home(label: &str) -> (support::TempDir, Home) {
    let temp = support::TempDir::new(label);
    let home = support::home_at(&temp.join("home"));
    (temp, home)
}

/// 一个健康 home：`plugin add <hello 目录> --yes` 装出来（active / entry 行 / 探针都过）。
fn healthy_home(label: &str) -> (support::TempDir, Home) {
    let (temp, home) = fresh_home(label);
    let dir = support::hello_plugin_dir();
    let run = support::run_cli(&home, &["plugin", "add", dir.to_str().unwrap(), "--yes"]);
    assert_eq!(
        run.code, 0,
        "add hello failed：stdout: {} stderr: {}",
        run.stdout, run.stderr
    );
    (temp, home)
}

/// 跑一次人读 `plugin doctor [extra]`：D14 用「工具在、版本在线」的假 wkg（不依赖容器里的真 wkg）。
fn doctor(home: &Home, extra: &[&str]) -> support::CliRun {
    let envs = support::supported_wkg_envs();
    doctor_with_envs(home, extra, &envs)
}

/// 跑一次 `--json plugin doctor [extra]`：同上。
fn doctor_json(home: &Home, extra: &[&str]) -> support::CliRun {
    let envs = support::supported_wkg_envs();
    doctor_json_with_envs(home, extra, &envs)
}

fn doctor_with_envs(home: &Home, extra: &[&str], envs: &[(String, String)]) -> support::CliRun {
    let mut args = vec!["plugin", "doctor"];
    args.extend_from_slice(extra);
    support::run_cli_env(home, &args, envs)
}

fn doctor_json_with_envs(
    home: &Home,
    extra: &[&str],
    envs: &[(String, String)],
) -> support::CliRun {
    let mut args = vec!["--json", "plugin", "doctor"];
    args.extend_from_slice(extra);
    support::run_cli_env(home, &args, envs)
}

/// 把 `envs` 的 (&str, &str) 对变成 `run_cli_env` 要的 `Vec<(String, String)>`。
fn envs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

/// `--json` 外壳里的 `data.findings`。
fn findings(value: &Value) -> &Vec<Value> {
    value["data"]["findings"]
        .as_array()
        .unwrap_or_else(|| panic!("findings is not an array: {value}"))
}

/// `--json` 外壳里 `data.findings[].code`（按顺序）。
fn codes(value: &Value) -> Vec<String> {
    findings(value)
        .iter()
        .map(|finding| finding["code"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// `data.findings` 里有没有指定 code + 级别的 finding。
fn has_finding(value: &Value, code: &str, severity: &str) -> bool {
    findings(value)
        .iter()
        .any(|finding| finding["code"] == code && finding["severity"] == severity)
}

/// 改锁（走 store 的唯一实现：`Lock::load` → 改 → `Lock::write`）。
fn mutate_lock(home: &Home, edit: impl FnOnce(&mut Lock)) {
    let mut lock = Lock::load(&home.lock_file()).expect("lock parses");
    edit(&mut lock);
    lock.write(&home.lock_file()).expect("write lock");
}

/// 把已装版本改成「api 不兼容当前宿主」：改清单里的 api + 把锁的 `manifest_sha256` / `api` 对上
/// （D4 / D5 都过），只剩 D6 的 `wasm.api_version` 会报。
fn make_api_incompatible(home: &Home) {
    let manifest_path = home.version_dir("hello", "0.1.0").join("manifest.yaml");
    let manifest = fs::read_to_string(&manifest_path)
        .expect("read manifest")
        .replace(">=0.1.0 <0.2.0", ">=0.2.0 <0.3.0");
    fs::write(&manifest_path, &manifest).expect("write manifest");
    let sha = sha256_digest(manifest.as_bytes());
    mutate_lock(home, |lock| {
        let item = &mut lock.plugin_mut("hello").expect("lock has hello").installed[0];
        item.manifest_sha256 = sha;
        item.api = ">=0.2.0 <0.3.0".to_owned();
    });
}

/// 把文件的 mtime 改成 `seconds` 秒前（D12 的 stale 判定看 mtime）。
fn age_file(path: &Path, seconds: u64) {
    let file = OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap_or_else(|error| panic!("open {}: {error}", path.display()));
    file.set_modified(SystemTime::now() - Duration::from_secs(seconds))
        .expect("set mtime");
}

/// 整棵 home 的快照：相对路径 → 文件内容（目录记 `None`），按路径排序（只读断言用）。
fn snapshot(root: &Path) -> Vec<(String, Option<Vec<u8>>)> {
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort_by(|left, right| left.0.cmp(&right.0));
    out
}

fn walk(root: &Path, current: &Path, out: &mut Vec<(String, Option<Vec<u8>>)>) {
    let Ok(entries) = fs::read_dir(current) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let relative = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        if path.is_dir() {
            out.push((relative, None));
            walk(root, &path, out);
        } else {
            out.push((relative, Some(fs::read(&path).unwrap_or_default())));
        }
    }
}

// ---------------------------------------------------------------------------
// 健康 / 空 home 与「不启动插件」
// ---------------------------------------------------------------------------

/// 健康 home：没有 error 级 finding、退出 0、不启动插件（hello 的 start 会打 `helloworld`，doctor 不该有）。
#[test]
fn healthy_home_has_no_error_findings_exits_0_and_never_starts_the_plugin() {
    let (_temp, home) = healthy_home("doctor-healthy");
    let run = doctor(&home, &[]);
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert!(
        run.stdout.is_empty(),
        "人读模式不该写 stdout：{}",
        run.stdout
    );
    assert!(
        run.stderr
            .contains("findings: 0 (error 0, warning 0, info 0)"),
        "{}",
        run.stderr
    );
    assert!(run.stderr.contains("lock_version: 1"), "{}", run.stderr);
    assert!(run.stderr.contains("tools: wkg=wkg "), "{}", run.stderr);
    assert!(
        !run.stderr.contains("helloworld"),
        "doctor 不该启动插件（D6 只是静态编译）：{}",
        run.stderr
    );
    assert!(
        !run.stderr.lines().any(|line| line.starts_with("error ")),
        "健康 home 不该有 error 级别的 finding 行：{}",
        run.stderr
    );

    let json = doctor_json(&home, &[]);
    assert_eq!(json.code, 0, "stderr: {}", json.stderr);
    assert!(
        json.stderr.is_empty(),
        "--json 不写 stderr：{}",
        json.stderr
    );
    let value = json.json();
    assert_eq!(value["schema"], 1);
    assert_eq!(value["command"], "doctor");
    assert_eq!(value["ok"], true);
    assert!(findings(&value).is_empty(), "{value}");
    assert_eq!(value["data"]["home"], home.root().display().to_string());
    assert_eq!(value["data"]["lock_version"], 1);
    let wkg = value["data"]["tools"]["wkg"]
        .as_str()
        .expect("tools.wkg string");
    assert!(wkg.starts_with("wkg "), "{wkg}");
    assert!(value["errors"].as_array().expect("errors").is_empty());
}

/// 空 home（一个插件都没装）：人读报「无可检查项」、退出 0，且不建 home / 不写任何文件。
#[test]
fn empty_home_reports_nothing_to_check_exits_0_and_is_not_created() {
    let (_temp, home) = fresh_home("doctor-empty");
    let run = doctor(&home, &[]);
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert!(run.stderr.contains("无可检查项"), "{}", run.stderr);
    assert!(
        run.stderr
            .contains("findings: 0 (error 0, warning 0, info 0)"),
        "{}",
        run.stderr
    );
    assert!(!home.root().exists(), "doctor 只读：不该建 home");

    let json = doctor_json(&home, &[]);
    assert_eq!(json.code, 0, "stderr: {}", json.stderr);
    let value = json.json();
    assert_eq!(value["ok"], true);
    assert!(findings(&value).is_empty(), "{value}");
    assert!(
        value["data"]["message"]
            .as_str()
            .expect("message")
            .contains("nothing to check"),
        "{value}"
    );
    assert_eq!(value["data"]["home"], home.root().display().to_string());
    assert_eq!(value["data"]["lock_version"], 1);
    assert!(!home.root().exists(), "doctor 只读：--json 也不建 home");
}

// ---------------------------------------------------------------------------
// 卡片 ① 四种不一致（+ D4）：各报一条、退出 8
// ---------------------------------------------------------------------------

/// 卡片 ① 之一：删版本目录 → D2 `plugin.store_missing`（错误）；退出 8。
#[test]
fn deleting_a_version_directory_is_store_missing_exit_8() {
    let (_temp, home) = healthy_home("doctor-ac1-dir");
    let dir = home.version_dir("hello", "0.1.0");
    fs::remove_dir_all(&dir).expect("remove version dir");

    let human = doctor(&home, &[]);
    assert_eq!(
        human.code, EXIT_INCONSISTENT as i32,
        "stderr: {}",
        human.stderr
    );
    assert!(
        human
            .stderr
            .contains("error plugin.store_missing hello 0.1.0 "),
        "{}",
        human.stderr
    );
    assert!(
        human
            .stderr
            .contains(&format!("hello 0.1.0 {}", dir.display())),
        "{}",
        human.stderr
    );

    let run = doctor_json(&home, &[]);
    assert_eq!(run.code, EXIT_INCONSISTENT as i32, "stderr: {}", run.stderr);
    let value = run.json();
    assert_eq!(value["ok"], false);
    assert!(
        has_finding(&value, "plugin.store_missing", "error"),
        "{value}"
    );
    let finding = findings(&value)
        .iter()
        .find(|finding| finding["code"] == "plugin.store_missing")
        .expect("store_missing");
    assert_eq!(finding["plugin"], "hello");
    assert_eq!(finding["version"], "0.1.0");
    assert_eq!(finding["path"], dir.display().to_string());
    assert!(
        finding["message"]
            .as_str()
            .expect("message")
            .contains("version directory is missing"),
        "{finding}"
    );
}

/// 卡片 ① 之二：改锁里的 `digest` → D3 `plugin.digest_mismatch`；改 `manifest_sha256` → D4
/// `plugin.manifest_mismatch`；都退出 8。
#[test]
fn tampering_the_lock_digests_is_digest_or_manifest_mismatch_exit_8() {
    // D3：载荷摘要对不上。
    let (_temp, home) = healthy_home("doctor-ac1-digest");
    let wrong = sha256_digest(b"not the payload");
    mutate_lock(&home, |lock| {
        lock.plugin_mut("hello").expect("hello").installed[0].digest = wrong.clone();
    });
    let run = doctor_json(&home, &[]);
    assert_eq!(run.code, EXIT_INCONSISTENT as i32, "stderr: {}", run.stderr);
    let value = run.json();
    assert_eq!(value["ok"], false);
    let finding = findings(&value)
        .iter()
        .find(|finding| finding["code"] == "plugin.digest_mismatch")
        .unwrap_or_else(|| panic!("digest_mismatch finding: {value}"));
    assert_eq!(finding["severity"], "error");
    assert_eq!(finding["plugin"], "hello");
    assert_eq!(finding["version"], "0.1.0");
    assert!(
        finding["path"]
            .as_str()
            .expect("path")
            .ends_with("plugins/hello/0.1.0/hello.wasm"),
        "{finding}"
    );
    let message = finding["message"].as_str().expect("message");
    assert!(message.contains(&wrong), "消息要带期望值：{message}");
    assert!(
        message.contains(&sha256_digest(
            &fs::read(support::hello_plugin_dir().join("hello.wasm")).expect("fixture component")
        )),
        "消息要带实际值：{message}"
    );

    // D4：清单摘要对不上。
    let (_temp, home) = healthy_home("doctor-ac1-manifest-sha");
    let wrong = sha256_digest(b"not the manifest");
    mutate_lock(&home, |lock| {
        lock.plugin_mut("hello").expect("hello").installed[0].manifest_sha256 = wrong.clone();
    });
    let run = doctor_json(&home, &[]);
    assert_eq!(run.code, EXIT_INCONSISTENT as i32, "stderr: {}", run.stderr);
    let value = run.json();
    let finding = findings(&value)
        .iter()
        .find(|finding| finding["code"] == "plugin.manifest_mismatch")
        .unwrap_or_else(|| panic!("manifest_mismatch finding: {value}"));
    assert_eq!(finding["severity"], "error");
    let message = finding["message"].as_str().expect("message");
    assert!(message.contains(&wrong), "消息要带期望值：{message}");
    assert!(
        finding["path"]
            .as_str()
            .expect("path")
            .ends_with("plugins/hello/0.1.0/manifest.yaml"),
        "{finding}"
    );
}

/// 卡片 ① 之三：改组件 → D3 `plugin.digest_mismatch`（组件不合法时按固定前缀区分来源）；退出 8。
#[test]
fn tampering_the_component_is_digest_mismatch_exit_8() {
    let (_temp, home) = healthy_home("doctor-ac1-component");
    let component = home.version_dir("hello", "0.1.0").join("hello.wasm");
    fs::write(&component, b"tampered component bytes").expect("tamper component");

    let run = doctor_json(&home, &[]);
    assert_eq!(run.code, EXIT_INCONSISTENT as i32, "stderr: {}", run.stderr);
    let value = run.json();
    let finding = findings(&value)
        .iter()
        .find(|finding| finding["code"] == "plugin.digest_mismatch")
        .unwrap_or_else(|| panic!("digest_mismatch finding: {value}"));
    assert_eq!(finding["severity"], "error");
    assert!(
        finding["message"]
            .as_str()
            .expect("message")
            .contains("component invalid:"),
        "组件不合法 → 固定前缀 component invalid:：{finding}"
    );
    assert_eq!(finding["path"], component.display().to_string());

    // 组件被改过但仍是合法段（追加了别的段）→ 载荷摘要变，报 payload digest mismatch。
    let (_temp, home) = healthy_home("doctor-ac1-component-extra");
    let component = home.version_dir("hello", "0.1.0").join("hello.wasm");
    let mut bytes = fs::read(&component).expect("read component");
    bytes.extend_from_slice(b"\0\0\0\0");
    fs::write(&component, &bytes).expect("append bytes to component");
    let run = doctor_json(&home, &[]);
    assert_eq!(run.code, EXIT_INCONSISTENT as i32, "stderr: {}", run.stderr);
    let value = run.json();
    assert!(
        has_finding(&value, "plugin.digest_mismatch", "error"),
        "改过组件要报 digest_mismatch：{value}"
    );
}

/// 卡片 ① 之四：entry 指向未装插件 → D8 `plugin.entry_broken`；退出 8。
#[test]
fn an_entry_pointing_at_an_uninstalled_plugin_is_entry_broken_exit_8() {
    let (_temp, home) = healthy_home("doctor-ac1-entry");
    fs::write(
        home.plugins_yaml(),
        "- id: hello\n  name: hello\n  disabled: false\n- id: ghost\n  name: ghost\n  disabled: false\n",
    )
    .expect("write plugins.yaml");

    let run = doctor_json(&home, &[]);
    assert_eq!(run.code, EXIT_INCONSISTENT as i32, "stderr: {}", run.stderr);
    let value = run.json();
    assert_eq!(value["ok"], false);
    let finding = findings(&value)
        .iter()
        .find(|finding| finding["code"] == "plugin.entry_broken")
        .unwrap_or_else(|| panic!("entry_broken finding: {value}"));
    assert_eq!(finding["severity"], "error");
    assert_eq!(finding["plugin"], "ghost");
    assert!(
        finding["message"]
            .as_str()
            .expect("message")
            .contains("not installed"),
        "{finding}"
    );
    // 坏了条目不连带把好的 hello 也报出来。
    assert!(
        !findings(&value)
            .iter()
            .any(|finding| finding["plugin"] == "hello"),
        "hello 是好的：{value}"
    );
}

// ---------------------------------------------------------------------------
// 卡片 ② 只读
// ---------------------------------------------------------------------------

/// 卡片 ②：跑 doctor 前后整个 home（`cordis.lock` / `plugins.yaml` / `plugins/` / `.tmp` / `.lock`）
/// 逐字节一致——造一堆 finding 也不改、不清理、不创建。
#[test]
fn doctor_is_read_only_over_the_whole_home() {
    let (_temp, home) = healthy_home("doctor-readonly");
    // 造一组 finding：组件缺（错误）+ 孤儿目录（警告）+ .tmp 残留（信息）+ 幽灵 entry（错误）。
    fs::remove_file(home.version_dir("hello", "0.1.0").join("hello.wasm"))
        .expect("remove component");
    fs::create_dir_all(home.plugins_dir().join("ghost").join("0.2.0")).expect("orphan dir");
    let leftover = home.tmp_dir().join("leftover");
    fs::create_dir_all(&leftover).expect("tmp leftover dir");
    fs::write(leftover.join("partial.txt"), b"partial").expect("tmp leftover file");
    fs::write(
        home.plugins_yaml(),
        "- id: hello\n  name: hello\n  disabled: false\n- id: phantom\n  name: phantom\n  disabled: false\n",
    )
    .expect("write plugins.yaml");

    let before = snapshot(home.root());
    let paths: Vec<&str> = before.iter().map(|(path, _)| path.as_str()).collect();
    assert!(paths.contains(&".lock"), "快照要含 .lock：{paths:?}");
    assert!(paths.contains(&".tmp/leftover/partial.txt"), "{paths:?}");
    assert!(paths.contains(&"cordis.lock"), "{paths:?}");
    assert!(paths.contains(&"plugins.yaml"), "{paths:?}");

    for args in [vec![], vec!["--fast"]] {
        let human = doctor(&home, &args);
        assert_eq!(
            human.code, EXIT_INCONSISTENT as i32,
            "{args:?} → stderr: {}",
            human.stderr
        );
        let json = doctor_json(&home, &args);
        assert_eq!(
            json.code, EXIT_INCONSISTENT as i32,
            "{args:?} → stderr: {}",
            json.stderr
        );
    }

    let after = snapshot(home.root());
    assert_eq!(before, after, "doctor 不能改 home 的任何文件 / 目录");
    assert!(
        leftover.join("partial.txt").exists(),
        "doctor 不清理 .tmp 残留（只报不改）"
    );
}

// ---------------------------------------------------------------------------
// 卡片 ③ --json 字段
// ---------------------------------------------------------------------------

/// 卡片 ③：`data` 带 `home` / `findings[]`（六个字段）/ `tools{wkg}` / `lock_version`；外壳 `ok` = 退出码 0。
#[test]
fn json_data_carries_home_findings_tools_and_lock_version() {
    let (_temp, home) = healthy_home("doctor-json");
    let wrong = sha256_digest(b"not the payload");
    mutate_lock(&home, |lock| {
        lock.plugin_mut("hello").expect("hello").installed[0].digest = wrong;
    });

    let run = doctor_json(&home, &[]);
    assert_eq!(run.code, EXIT_INCONSISTENT as i32, "stderr: {}", run.stderr);
    assert!(run.stderr.is_empty(), "--json 不写 stderr：{}", run.stderr);
    let value = run.json();
    assert_eq!(value["schema"], 1);
    assert_eq!(value["command"], "doctor");
    assert_eq!(
        value["ok"], false,
        "有错误级 finding → 退出码 8 → ok 为 false"
    );
    assert!(value["errors"].as_array().expect("errors").is_empty());
    let data = &value["data"];
    assert_eq!(data["home"], home.root().display().to_string());
    assert_eq!(data["lock_version"], 1);
    let wkg = data["tools"]["wkg"].as_str().expect("tools.wkg string");
    assert!(wkg.starts_with("wkg "), "{wkg}");
    let list = findings(&value);
    assert_eq!(list.len(), 1, "{value}");
    let finding = &list[0];
    for key in ["severity", "code", "plugin", "version", "path", "message"] {
        assert!(
            finding.get(key).is_some(),
            "findings[] 缺字段 {key}：{finding}"
        );
        assert!(
            !finding[key].is_null(),
            "findings[] 的 {key} 不该是 null（这条 finding 六个字段都有）：{finding}"
        );
    }
    assert_eq!(finding["severity"], "error");
    assert_eq!(finding["code"], "plugin.digest_mismatch");
    assert_eq!(finding["plugin"], "hello");
    assert_eq!(finding["version"], "0.1.0");
    assert!(
        finding["path"]
            .as_str()
            .expect("path")
            .ends_with("plugins/hello/0.1.0/hello.wasm"),
        "{finding}"
    );
    assert!(
        finding["message"]
            .as_str()
            .expect("message")
            .contains("payload digest mismatch"),
        "{finding}"
    );
    // 外壳的 findings 与 data.findings 是同一份（§7.2：findings 只在 doctor 用）。
    assert_eq!(value["findings"], value["data"]["findings"]);
}

// ---------------------------------------------------------------------------
// 卡片 ④ --fast 跳过 D6
// ---------------------------------------------------------------------------

/// 卡片 ④：不带 `--fast` 时 D6 编译 + 加载前校验会报 `wasm.api_version`（退出 8）；`--fast` 跳过 D6，
/// 同一个 home 没有 `wasm.*` finding、退出 0。
#[test]
fn fast_skips_the_d6_compile_while_full_doctor_reports_wasm_api_version() {
    let (_temp, home) = healthy_home("doctor-fast");
    make_api_incompatible(&home);

    // 不带 --fast：D6 报 wasm.api_version（错误级 → 退出 8）。
    let full = doctor_json(&home, &[]);
    assert_eq!(
        full.code, EXIT_INCONSISTENT as i32,
        "stderr: {}",
        full.stderr
    );
    let value = full.json();
    assert_eq!(value["ok"], false);
    let finding = findings(&value)
        .iter()
        .find(|finding| finding["code"] == "wasm.api_version")
        .unwrap_or_else(|| panic!("wasm.api_version finding: {value}"));
    assert_eq!(finding["severity"], "error");
    assert_eq!(finding["plugin"], "hello");
    assert_eq!(finding["version"], "0.1.0");
    assert_eq!(
        finding["path"],
        home.version_dir("hello", "0.1.0").display().to_string()
    );
    let message = finding["message"].as_str().expect("message");
    assert!(
        message.contains("does not cover host contract version"),
        "{message}"
    );

    // --fast：跳过 D6（结构、摘要与条目检查照做）→ 没有 wasm.* finding、退出 0。
    let fast = doctor_json(&home, &["--fast"]);
    assert_eq!(fast.code, 0, "stderr: {}", fast.stderr);
    let value = fast.json();
    assert_eq!(value["ok"], true);
    assert!(
        findings(&value).is_empty(),
        "D3 / D4 / D5 都对上、D6 被 --fast 跳过：{value}"
    );
    assert!(
        !codes(&value).iter().any(|code| code.starts_with("wasm.")),
        "{value}"
    );

    // 人读的 --fast 同样没有 wasm.* 行。
    let human = doctor(&home, &["--fast"]);
    assert_eq!(human.code, 0, "stderr: {}", human.stderr);
    assert!(!human.stderr.contains("wasm."), "{}", human.stderr);
    assert!(
        human
            .stderr
            .contains("findings: 0 (error 0, warning 0, info 0)"),
        "{}",
        human.stderr
    );
}

// ---------------------------------------------------------------------------
// D5 / D9 / D10 / D11 / D12 / D13 / D14 / D15 / D16 / D1 / D7
// ---------------------------------------------------------------------------

/// D5：清单与锁对不上（api / capabilities / 清单解析不了）→ `plugin.manifest_mismatch`（错误）。
#[test]
fn manifest_that_disagrees_with_the_lock_is_plugin_manifest_mismatch() {
    // api 只改了锁 → D5。
    let (_temp, home) = healthy_home("doctor-d5-api");
    mutate_lock(&home, |lock| {
        lock.plugin_mut("hello").expect("hello").installed[0].api = ">=0.9.0 <1.0.0".to_owned();
    });
    let run = doctor_json(&home, &[]);
    assert_eq!(run.code, EXIT_INCONSISTENT as i32, "stderr: {}", run.stderr);
    let value = run.json();
    let finding = findings(&value)
        .iter()
        .find(|finding| finding["code"] == "plugin.manifest_mismatch")
        .unwrap_or_else(|| panic!("manifest_mismatch finding: {value}"));
    assert_eq!(finding["severity"], "error");
    let message = finding["message"].as_str().expect("message");
    assert!(
        message.contains("api: lock `>=0.9.0 <1.0.0` vs manifest `>=0.1.0 <0.2.0`"),
        "{message}"
    );
    assert!(
        !codes(&value).iter().any(|code| code.starts_with("wasm.")),
        "D5 不过就不跑 D6：{value}"
    );

    // capabilities 只改了锁 → D5（按词集合比，顺序无关）。
    let (_temp, home) = healthy_home("doctor-d5-caps");
    mutate_lock(&home, |lock| {
        lock.plugin_mut("hello").expect("hello").installed[0].capabilities = vec!["log".to_owned()];
    });
    let run = doctor_json(&home, &[]);
    assert_eq!(run.code, EXIT_INCONSISTENT as i32, "stderr: {}", run.stderr);
    let value = run.json();
    let finding = findings(&value)
        .iter()
        .find(|finding| finding["code"] == "plugin.manifest_mismatch")
        .unwrap_or_else(|| panic!("manifest_mismatch finding: {value}"));
    assert!(
        finding["message"]
            .as_str()
            .expect("message")
            .contains("capabilities: lock [log] vs manifest [effect, log]"),
        "{finding}"
    );

    // 清单本身解析不了（D4 对上、D5 报解析失败；不跑 D6，不重复报 wasm.manifest）。
    let (_temp, home) = healthy_home("doctor-d5-parse");
    let manifest_path = home.version_dir("hello", "0.1.0").join("manifest.yaml");
    let broken = "manifest: 1\nname: hello\n";
    fs::write(&manifest_path, broken).expect("write broken manifest");
    let sha = sha256_digest(broken.as_bytes());
    mutate_lock(&home, |lock| {
        lock.plugin_mut("hello").expect("hello").installed[0].manifest_sha256 = sha;
    });
    let run = doctor_json(&home, &[]);
    assert_eq!(run.code, EXIT_INCONSISTENT as i32, "stderr: {}", run.stderr);
    let value = run.json();
    let finding = findings(&value)
        .iter()
        .find(|finding| finding["code"] == "plugin.manifest_mismatch")
        .unwrap_or_else(|| panic!("manifest_mismatch finding: {value}"));
    assert!(
        finding["message"]
            .as_str()
            .expect("message")
            .contains("manifest cannot be parsed"),
        "{finding}"
    );
    assert!(
        !codes(&value).iter().any(|code| code.starts_with("wasm.")),
        "D5 不过就不跑 D6：{value}"
    );
}

/// D9：已装版本没有 entry 行（`inactive`）→ 信息项 `entry.inactive`（提示 `enable`）、退出 0。
#[test]
fn installed_plugin_without_an_entry_row_is_an_info_item() {
    let (_temp, home) = healthy_home("doctor-d9");
    let mut entries = Entries::load(&home.plugins_yaml()).expect("plugins.yaml");
    assert!(entries.remove_row("hello"), "row hello exists");
    entries.write(&home.plugins_yaml()).expect("write entries");

    let run = doctor_json(&home, &[]);
    assert_eq!(run.code, 0, "只有信息项 → 退出 0；stderr: {}", run.stderr);
    let value = run.json();
    assert_eq!(value["ok"], true);
    let finding = findings(&value)
        .iter()
        .find(|finding| finding["code"] == CODE_ENTRY_INACTIVE)
        .unwrap_or_else(|| panic!("entry.inactive finding: {value}"));
    assert_eq!(finding["severity"], "info");
    assert_eq!(finding["plugin"], "hello");
    assert!(
        finding["message"]
            .as_str()
            .expect("message")
            .contains("rscordis plugin enable hello"),
        "{finding}"
    );

    let human = doctor(&home, &[]);
    assert_eq!(human.code, 0, "stderr: {}", human.stderr);
    assert!(
        human.stderr.contains("info entry.inactive hello 0.1.0 "),
        "{}",
        human.stderr
    );
}

/// D10：`plugins/` 下有锁里没有的版本目录 → 警告 `plugin.store_orphan`、退出 0。
#[test]
fn orphan_version_directories_are_warnings_and_do_not_change_the_exit_code() {
    let (_temp, home) = healthy_home("doctor-d10");
    fs::create_dir_all(home.plugins_dir().join("hello").join("9.9.9")).expect("orphan version");
    fs::create_dir_all(home.plugins_dir().join("ghost").join("0.1.0")).expect("orphan plugin");

    let run = doctor_json(&home, &[]);
    assert_eq!(run.code, 0, "只有警告 → 退出 0；stderr: {}", run.stderr);
    let value = run.json();
    assert_eq!(value["ok"], true);
    let orphans: Vec<&Value> = findings(&value)
        .iter()
        .filter(|finding| finding["code"] == "plugin.store_orphan")
        .collect();
    assert_eq!(orphans.len(), 2, "{value}");
    for orphan in orphans {
        assert_eq!(orphan["severity"], "warning", "{orphan}");
        assert!(
            orphan["path"].as_str().expect("path").contains("plugins/"),
            "{orphan}"
        );
    }
}

/// D11：`cordis.yaml` 里指向路径 / 指向未装名的 entry → 信息项 `entry.unmanaged`、退出 0；
/// 坏 `cordis.yaml` → 警告 `entry.invalid`。
#[test]
fn manual_cordis_yaml_entries_are_info_entry_unmanaged_and_never_errors() {
    let (_temp, home) = healthy_home("doctor-d11");
    fs::write(
        home.cordis_yaml(),
        "- id: manual\n  name: ./some/dir\n  disabled: false\n- id: ghost\n  name: ghost\n  disabled: false\n- id: native\n  name: timer\n  disabled: false\n- id: hello\n  name: hello\n  disabled: false\n",
    )
    .expect("write cordis.yaml");

    let run = doctor_json(&home, &[]);
    assert_eq!(run.code, 0, "信息项不改退出码；stderr: {}", run.stderr);
    let value = run.json();
    assert_eq!(value["ok"], true);
    let unmanaged: Vec<&Value> = findings(&value)
        .iter()
        .filter(|finding| finding["code"] == CODE_ENTRY_UNMANAGED)
        .collect();
    assert_eq!(
        unmanaged.len(),
        2,
        "只有路径 entry 与未装名各一条（timer 是原生名、hello 已装）：{value}"
    );
    for finding in &unmanaged {
        assert_eq!(finding["severity"], "info", "{finding}");
        assert_eq!(finding["path"], home.cordis_yaml().display().to_string());
    }
    let messages: Vec<&str> = unmanaged
        .iter()
        .map(|finding| finding["message"].as_str().expect("message"))
        .collect();
    assert!(
        messages
            .iter()
            .any(|message| message.contains("name `./some/dir`") && message.contains("path entry")),
        "{messages:?}"
    );
    assert!(
        messages
            .iter()
            .any(|message| message.contains("name `ghost`") && message.contains("not installed")),
        "{messages:?}"
    );

    // 坏 cordis.yaml → 警告 entry.invalid（不是错误、不改退出码）。
    fs::write(home.cordis_yaml(), "not: an-array\n").expect("write bad cordis.yaml");
    let run = doctor_json(&home, &[]);
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let value = run.json();
    assert!(
        has_finding(&value, CODE_ENTRY_INVALID, "warning"),
        "{value}"
    );
}

/// D12：索引缓存解析不了 → 警告；超过 7 天 → 信息；坏 `index-sources.yaml` → 警告；都退出 0。
#[test]
fn index_cache_checks_are_info_or_warning_and_never_errors() {
    let (_temp, home) = fresh_home("doctor-d12");
    let sources = vec![IndexSource {
        id: "main".to_owned(),
        url: "https://example.com/cordis/index.json".to_owned(),
        added_at: None,
    }];
    write_index_sources(&home, &sources).expect("write index sources");

    // 坏缓存 → 警告 index.cache_invalid。
    write_cached_index(&home, "main", "not a json index").expect("write bad cache");
    let run = doctor_json(&home, &[]);
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let value = run.json();
    assert!(
        has_finding(&value, CODE_INDEX_CACHE_INVALID, "warning"),
        "{value}"
    );
    assert_eq!(value["ok"], true);

    // 好缓存 + 超过 7 天 → 信息 index.stale。
    write_cached_index(&home, "main", "{\"index_version\":1,\"plugins\":[]}").expect("write cache");
    age_file(&cached_index_path(&home, "main"), 8 * 86_400);
    let run = doctor_json(&home, &[]);
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let value = run.json();
    let stale = findings(&value)
        .iter()
        .find(|finding| finding["code"] == CODE_INDEX_STALE)
        .unwrap_or_else(|| panic!("index.stale finding: {value}"));
    assert_eq!(stale["severity"], "info");
    assert!(
        stale["message"]
            .as_str()
            .expect("message")
            .contains("stale"),
        "{stale}"
    );
    assert!(
        stale["path"]
            .as_str()
            .expect("path")
            .ends_with("cache/indexes/main.json"),
        "{stale}"
    );

    // 新缓存 → 没有 index.* finding。
    age_file(&cached_index_path(&home, "main"), 0);
    let run = doctor_json(&home, &[]);
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let value = run.json();
    assert!(
        !codes(&value).iter().any(|code| code.starts_with("index.")),
        "新缓存不该报：{value}"
    );

    // 坏 index-sources.yaml → 警告 index.sources_invalid。
    fs::write(home.index_sources_yaml(), "sources: not-an-array\n")
        .expect("write bad index sources");
    let run = doctor_json(&home, &[]);
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let value = run.json();
    assert!(
        has_finding(&value, CODE_INDEX_SOURCES_INVALID, "warning"),
        "{value}"
    );
}

/// D13：`vendor.lock` 与 `vendor/` 一致 → 不报；摘要不符 / 缺文件 / 锁不合法 → 警告
/// `plugin.vendor_mismatch`、退出 0。
#[test]
fn vendor_lock_matches_the_vendor_directory_or_warns() {
    let (_temp, home) = fresh_home("doctor-d13");
    fs::create_dir_all(home.vendor_dir()).expect("vendor dir");
    let bytes =
        fs::read(support::hello_plugin_dir().join("hello.wasm")).expect("fixture component");
    fs::write(home.vendor_dir().join("hello-0.1.0.wasm"), &bytes).expect("vendor file");
    let digest = sha256_digest(&bytes);
    let good_lock = format!(
        "vendor_version: 1\npackages:\n  - name: hello\n    version: 0.1.0\n    file: hello-0.1.0.wasm\n    digest: \"{digest}\"\n"
    );
    fs::write(home.vendor_lock(), &good_lock).expect("vendor.lock");

    // 一致 → 没有 vendor finding、退出 0。
    let run = doctor_json(&home, &[]);
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let value = run.json();
    assert!(
        !codes(&value)
            .iter()
            .any(|code| code == "plugin.vendor_mismatch"),
        "对得上就不报：{value}"
    );

    // 摘要不符 → 警告，消息带两个摘要。
    let wrong = sha256_digest(b"other bytes");
    let bad_lock = format!(
        "vendor_version: 1\npackages:\n  - name: hello\n    version: 0.1.0\n    file: hello-0.1.0.wasm\n    digest: \"{wrong}\"\n"
    );
    fs::write(home.vendor_lock(), &bad_lock).expect("vendor.lock");
    let run = doctor_json(&home, &[]);
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let value = run.json();
    let mismatch = findings(&value)
        .iter()
        .find(|finding| finding["code"] == "plugin.vendor_mismatch")
        .unwrap_or_else(|| panic!("vendor_mismatch finding: {value}"));
    assert_eq!(mismatch["severity"], "warning");
    assert_eq!(mismatch["plugin"], "hello");
    assert_eq!(mismatch["version"], "0.1.0");
    let message = mismatch["message"].as_str().expect("message");
    assert!(
        message.contains(&wrong) && message.contains(&digest),
        "消息要带两个摘要：{message}"
    );

    // 缺文件 → 警告。消息由 `cordis_plugin_store::vendor` 给（T9 上移：与 `add --vendor` 同一份实现，
    // 不再是 doctor 自己的措辞），断言按那份消息的判据走。
    fs::remove_file(home.vendor_dir().join("hello-0.1.0.wasm")).expect("remove vendor file");
    let run = doctor_json(&home, &[]);
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let value = run.json();
    assert!(
        findings(&value).iter().any(|finding| {
            finding["code"] == "plugin.vendor_mismatch"
                && finding["message"]
                    .as_str()
                    .expect("message")
                    .contains("is listed in vendor.lock")
        }),
        "{value}"
    );

    // vendor.lock 本身不合法 → 警告（带原因）。
    fs::write(home.vendor_lock(), "vendor_version: 2\npackages: []\n").expect("bad vendor.lock");
    let run = doctor_json(&home, &[]);
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let value = run.json();
    assert!(
        findings(&value).iter().any(|finding| {
            finding["code"] == "plugin.vendor_mismatch"
                && finding["message"]
                    .as_str()
                    .expect("message")
                    .contains("vendor_version")
        }),
        "{value}"
    );

    // 没有 vendor.lock → 不报（没东西可查）。
    fs::remove_file(home.vendor_lock()).expect("remove vendor.lock");
    let run = doctor_json(&home, &[]);
    let value = run.json();
    assert!(
        !codes(&value)
            .iter()
            .any(|code| code == "plugin.vendor_mismatch"),
        "{value}"
    );
}

/// D13 的边角口径（T9 的上移之后钉住）：`vendor.lock` 的解析与整文件校验走
/// `cordis_plugin_store::vendor`，与 `add --vendor` **同一份规则** —— 所以下面这些「旧 doctor 私有解析
/// 时的判法」都变了，各钉一条：
///
/// - **空表口径**：空文件 / 缺 `packages` / `packages: []` → 一条 vendor finding 都没有
///   （旧 doctor 把空文件报成「vendor.lock is invalid: file is empty」）；
/// - **`file` 带子目录**（`sub/hello-0.1.0.wasm`）→ 警告（旧的 `is_safe_relative` 曾放行相对子路径）；
/// - **未知键**（`note: x`）→ 警告（旧解析忽略未知键）；
/// - **摘要不是 `sha256:<64 小写 hex>`**（大写 hex / 别的算法前缀）→ 警告
///   （旧 doctor 用 `eq_ignore_ascii_case` 比摘要，大写 hex 曾放过）。
#[test]
fn d13_uses_the_shared_vendor_lock_rules() {
    let (_temp, home) = fresh_home("doctor-d13-rules");
    fs::create_dir_all(home.vendor_dir()).expect("vendor dir");
    let bytes =
        fs::read(support::hello_plugin_dir().join("hello.wasm")).expect("fixture component");
    fs::write(home.vendor_dir().join("hello-0.1.0.wasm"), &bytes).expect("vendor file");
    let digest = sha256_digest(&bytes);
    let head = "vendor_version: 1\npackages:\n  - name: hello\n    version: 0.1.0\n";

    // 这个 home 上所有 `plugin.vendor_mismatch` finding 的消息（顺便断言退出 0：D13 只是警告级）。
    let vendor_messages = |home: &Home| -> Vec<String> {
        let run = doctor_json(home, &[]);
        assert_eq!(run.code, 0, "stderr: {}", run.stderr);
        let value = run.json();
        findings(&value)
            .iter()
            .filter(|finding| finding["code"] == "plugin.vendor_mismatch")
            .map(|finding| {
                assert_eq!(finding["severity"], "warning", "{finding}");
                finding["message"].as_str().unwrap_or_default().to_owned()
            })
            .collect()
    };

    // ① 空表口径：空文件 / 缺 `packages` / `packages: []` 都不报。
    for (label, text) in [
        ("空文件", String::new()),
        ("缺 packages", "vendor_version: 1\n".to_owned()),
        (
            "packages: []",
            "vendor_version: 1\npackages: []\n".to_owned(),
        ),
    ] {
        fs::write(home.vendor_lock(), &text).expect("vendor.lock");
        let messages = vendor_messages(&home);
        assert!(messages.is_empty(), "{label} 不该报 D13：{messages:?}");
    }

    // ② `file` 带子目录 → 警告（不是裸文件名）。
    fs::write(
        home.vendor_lock(),
        format!("{head}    file: sub/hello-0.1.0.wasm\n    digest: \"{digest}\"\n"),
    )
    .expect("vendor.lock");
    let messages = vendor_messages(&home);
    assert!(
        messages
            .iter()
            .any(|message| message.contains("bare file name")),
        "子目录 file 要报：{messages:?}"
    );

    // ③ 未知键 → 警告（严格解析，不向前兼容）。
    fs::write(
        home.vendor_lock(),
        format!("{head}    file: hello-0.1.0.wasm\n    digest: \"{digest}\"\n    note: x\n"),
    )
    .expect("vendor.lock");
    let messages = vendor_messages(&home);
    assert!(
        messages
            .iter()
            .any(|message| message.contains("unknown key `note`")),
        "未知键要报：{messages:?}"
    );

    // ④ 摘要形状：大写 hex 与别的算法前缀都报（缓存一份大小写不敏感的旧判法已不再放行）。
    for (label, wrong) in [
        ("大写 hex", digest.to_uppercase()),
        ("别的前缀", digest.replace("sha256:", "sha512:")),
    ] {
        fs::write(
            home.vendor_lock(),
            format!("{head}    file: hello-0.1.0.wasm\n    digest: \"{wrong}\"\n"),
        )
        .expect("vendor.lock");
        let messages = vendor_messages(&home);
        assert!(
            messages
                .iter()
                .any(|message| message.contains("must be `sha256:`")),
            "{label} 的摘要要报：{messages:?}"
        );
    }

    // ⑤ 回到正确形态：不报（对照组，证明上面几条不是「怎么都报」）。
    fs::write(
        home.vendor_lock(),
        format!("{head}    file: hello-0.1.0.wasm\n    digest: \"{digest}\"\n"),
    )
    .expect("vendor.lock");
    assert!(
        vendor_messages(&home).is_empty(),
        "对得上的 vendor.lock 不该报"
    );
}

/// D14：`wkg` 缺失 / 版本不在线都只是警告（退出 0），`tools.wkg` 跟着结论走。
#[test]
fn wkg_missing_or_off_the_line_is_only_a_warning() {
    let (_temp, home) = fresh_home("doctor-d14");

    // 工具不在：警告 plugin.tool_missing（带工具名 + 版本线），退出 0，tools.wkg = null。
    let missing = format!("{}/no-such-wkg", home.root().display());
    let run = doctor_json_with_envs(&home, &[], &envs(&[("CORDIS_WKG", missing.as_str())]));
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let value = run.json();
    let finding = findings(&value)
        .iter()
        .find(|finding| finding["code"] == "plugin.tool_missing")
        .unwrap_or_else(|| panic!("tool_missing finding: {value}"));
    assert_eq!(finding["severity"], "warning");
    let message = finding["message"].as_str().expect("message");
    assert!(
        message.contains("wkg") && message.contains(SUPPORTED_VERSION_LINE),
        "{message}"
    );
    assert!(value["data"]["tools"]["wkg"].is_null(), "{value}");
    assert_eq!(value["ok"], true);

    // 版本不在线：警告 plugin.tool_version（带实际版本 + 期望线），退出 0，tools.wkg = 实际版本。
    let fake = support::fake_wkg("ok").display().to_string();
    let run = doctor_json_with_envs(
        &home,
        &[],
        &envs(&[("CORDIS_WKG", fake.as_str()), ("FAKE_WKG_VERSION", "9.9.9")]),
    );
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let value = run.json();
    let finding = findings(&value)
        .iter()
        .find(|finding| finding["code"] == "plugin.tool_version")
        .unwrap_or_else(|| panic!("tool_version finding: {value}"));
    assert_eq!(finding["severity"], "warning");
    let message = finding["message"].as_str().expect("message");
    assert!(
        message.contains("9.9.9") && message.contains(SUPPORTED_VERSION_LINE),
        "{message}"
    );
    assert_eq!(value["data"]["tools"]["wkg"], "9.9.9");
    assert_eq!(value["ok"], true);

    // 版本在线：没有 D14 finding，tools.wkg 是 wkg --version 的首行原文。
    let run = doctor_json(&home, &[]);
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let value = run.json();
    assert!(
        !codes(&value)
            .iter()
            .any(|code| code.starts_with("plugin.tool_")),
        "{value}"
    );
    assert_eq!(
        value["data"]["tools"]["wkg"],
        format!("wkg {}", support::supported_wkg_version())
    );

    // 人读：tools: 那一行跟着结论走。
    let human = doctor_with_envs(&home, &[], &envs(&[("CORDIS_WKG", missing.as_str())]));
    assert_eq!(human.code, 0, "stderr: {}", human.stderr);
    assert!(
        human.stderr.contains("tools: wkg=missing"),
        "{}",
        human.stderr
    );
}

/// D15：`.tmp/` 下有残留 → 信息项 `tmp.residue`、退出 0；doctor 不清理它。
#[test]
fn tmp_residue_is_an_info_item_and_doctor_leaves_it_alone() {
    let (_temp, home) = healthy_home("doctor-d15");
    let leftover = home.tmp_dir().join("add");
    fs::create_dir_all(&leftover).expect("tmp leftover");
    fs::write(leftover.join("partial.wasm"), b"partial").expect("partial file");

    let before = snapshot(home.root());
    let run = doctor_json(&home, &[]);
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let value = run.json();
    let finding = findings(&value)
        .iter()
        .find(|finding| finding["code"] == CODE_TMP_RESIDUE)
        .unwrap_or_else(|| panic!("tmp.residue finding: {value}"));
    assert_eq!(finding["severity"], "info");
    assert!(
        finding["path"]
            .as_str()
            .expect("path")
            .ends_with(".tmp/add"),
        "{finding}"
    );
    assert!(
        finding["message"]
            .as_str()
            .expect("message")
            .contains("does not remove"),
        "{finding}"
    );
    assert_eq!(value["ok"], true);
    assert_eq!(snapshot(home.root()), before, "doctor 不清理残留");
}

/// D16：坏 `host.yaml` → 错误级 `plugin.usage`（退出 8，消息单行）；D6 不跑；好的 host.yaml 不报。
#[test]
fn broken_host_yaml_is_plugin_usage_error_exit_8() {
    let (_temp, home) = healthy_home("doctor-d16");
    fs::write(
        home.host_yaml(),
        "host_version: 1\nwasm:\n  auto_tick_ms: nope\n",
    )
    .expect("write host.yaml");

    let run = doctor_json(&home, &[]);
    assert_eq!(run.code, EXIT_INCONSISTENT as i32, "stderr: {}", run.stderr);
    let value = run.json();
    let finding = findings(&value)
        .iter()
        .find(|finding| finding["code"] == "plugin.usage")
        .unwrap_or_else(|| panic!("plugin.usage finding: {value}"));
    assert_eq!(finding["severity"], "error");
    assert_eq!(finding["path"], home.host_yaml().display().to_string());
    assert!(
        finding["message"]
            .as_str()
            .expect("message")
            .contains("auto_tick_ms"),
        "{finding}"
    );
    assert_eq!(value["ok"], false);
    assert!(
        !codes(&value).iter().any(|code| code.starts_with("wasm.")),
        "host.yaml 不过 → D6 不跑：{value}"
    );

    // 人读：message 折成单行（host.yaml 的消息带 usage 行）。
    let human = doctor(&home, &[]);
    assert_eq!(
        human.code, EXIT_INCONSISTENT as i32,
        "stderr: {}",
        human.stderr
    );
    let line = human
        .stderr
        .lines()
        .find(|line| line.starts_with("error plugin.usage "))
        .unwrap_or_else(|| panic!("error plugin.usage line: {}", human.stderr));
    assert!(line.contains("auto_tick_ms"), "{line}");

    // host.yaml 解析得了、但 wasm 配置过不了宿主限额校验 → 同样是 D16 的错误级 plugin.usage
    // （`--fast` 也照查：这是配置层的事，不依赖 D6 的编译）。
    fs::write(
        home.host_yaml(),
        "host_version: 1\nwasm:\n  limits:\n    max_instances: 0\n",
    )
    .expect("write host.yaml with invalid limits");
    for args in [vec![], vec!["--fast"]] {
        let run = doctor_json(&home, &args);
        assert_eq!(
            run.code, EXIT_INCONSISTENT as i32,
            "{args:?} → stderr: {}",
            run.stderr
        );
        let value = run.json();
        let finding = findings(&value)
            .iter()
            .find(|finding| finding["code"] == "plugin.usage")
            .unwrap_or_else(|| panic!("plugin.usage finding for {args:?}: {value}"));
        assert_eq!(finding["severity"], "error");
        assert!(
            finding["message"]
                .as_str()
                .expect("message")
                .contains("max_instances"),
            "{finding}"
        );
        assert!(
            !codes(&value).iter().any(|code| code.starts_with("wasm.")),
            "D16 不过就不跑 D6：{value}"
        );
        assert!(
            !value["data"]
                .as_object()
                .expect("data object")
                .contains_key("message"),
            "有 error finding 时 data 不带「无可检查项」的 message：{value}"
        );
        let human = doctor(&home, &args);
        assert_eq!(
            human.code, EXIT_INCONSISTENT as i32,
            "{args:?} → stderr: {}",
            human.stderr
        );
        assert!(
            !human.stderr.contains("无可检查项"),
            "有 error finding 时别同时打「无可检查项」：{}",
            human.stderr
        );
    }

    // D16 的消息与宿主启动报的 wasm config 错误**逐字相同**（都走 host::wasm_config_error）：
    // doctor 与宿主同源（WasmConfig 同一份 host::wasm_config、消息同一份格式化）。
    let host_error = rscordis::host::Host::start(&home)
        .expect_err("host start must fail on the same wasm config");
    assert_eq!(host_error.code(), "plugin.usage");
    let run = doctor_json(&home, &[]);
    let value = run.json();
    let finding = findings(&value)
        .iter()
        .find(|finding| finding["code"] == "plugin.usage")
        .unwrap_or_else(|| panic!("plugin.usage finding: {value}"));
    assert_eq!(
        host_error.message(),
        finding["message"].as_str().expect("message"),
        "doctor 的 D16 消息应与宿主启动的 wasm config 错误是同一份"
    );

    // 好的 host.yaml（含合法的 wasm 段）→ 没有 finding、退出 0。
    fs::write(
        home.host_yaml(),
        "host_version: 1\nregistry:\n  default: ghcr.io/casper-mars\nwasm:\n  auto_tick_ms: 5\n  limits:\n    max_instances: 2\n",
    )
    .expect("write good host.yaml");
    let run = doctor_json(&home, &[]);
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let value = run.json();
    assert!(findings(&value).is_empty(), "{value}");
    let human = doctor(&home, &[]);
    assert_eq!(human.code, 0, "stderr: {}", human.stderr);
    assert!(human.stderr.contains("tools: wkg=wkg "), "{}", human.stderr);
}

/// D1 / D7：坏锁（`lock_version` 不支持）与指针悬空（`active` 指向未装版本）→ 错误级
/// `plugin.lock_broken`、退出 8；坏锁时 `data.lock_version` 是 `null`、不算「无可检查项」。
#[test]
fn broken_lock_and_dangling_pointers_are_plugin_lock_broken_exit_8() {
    // D1：lock_version 不支持。
    let (_temp, home) = fresh_home("doctor-d1");
    fs::create_dir_all(home.root()).expect("home dir");
    fs::write(home.lock_file(), "lock_version: 2\nplugins: []\n").expect("write bad lock");
    let run = doctor_json(&home, &[]);
    assert_eq!(run.code, EXIT_INCONSISTENT as i32, "stderr: {}", run.stderr);
    let value = run.json();
    let finding = findings(&value)
        .iter()
        .find(|finding| finding["code"] == "plugin.lock_broken")
        .unwrap_or_else(|| panic!("lock_broken finding: {value}"));
    assert_eq!(finding["severity"], "error");
    assert!(
        finding["message"]
            .as_str()
            .expect("message")
            .contains("lock_version"),
        "{finding}"
    );
    assert!(
        value["data"]["lock_version"].is_null(),
        "锁解析不了 → lock_version 是 null：{value}"
    );
    assert!(
        !value["data"]
            .as_object()
            .expect("data object")
            .contains_key("message"),
        "坏锁不算「无可检查项」：{value}"
    );

    // D7：active 指向 installed 外面（直接写 YAML：Lock::write 会先校验，写不出悬空指针）。
    let (_temp, home) = healthy_home("doctor-d7");
    let dir = home.version_dir("hello", "0.1.0");
    let component = fs::read(dir.join("hello.wasm")).expect("component");
    let manifest = fs::read(dir.join("manifest.yaml")).expect("manifest");
    let dangling = format!(
        "lock_version: 1\nplugins:\n  - name: hello\n    active: \"0.9.9\"\n    installed:\n      - version: 0.1.0\n        source:\n          kind: local\n          path: /tmp/hello\n        digest: \"{}\"\n        manifest_sha256: \"{}\"\n        api: \">=0.1.0 <0.2.0\"\n        capabilities: [log, effect]\n        installed_at: \"2026-12-23T12:00:00Z\"\n",
        sha256_digest(&component),
        sha256_digest(&manifest)
    );
    fs::write(home.lock_file(), dangling).expect("write dangling lock");
    let run = doctor_json(&home, &[]);
    assert_eq!(run.code, EXIT_INCONSISTENT as i32, "stderr: {}", run.stderr);
    let value = run.json();
    let finding = findings(&value)
        .iter()
        .find(|finding| finding["code"] == "plugin.lock_broken")
        .unwrap_or_else(|| panic!("lock_broken finding: {value}"));
    let message = finding["message"].as_str().expect("message");
    assert!(
        message.contains("active") && message.contains("0.9.9"),
        "{message}"
    );
}

/// 有 finding 就不打「无可检查项」（免得与 error / warning 行自相矛盾）：空 home + 坏 `host.yaml`（error，
/// 退出 8）与空 home + 缺 `wkg`（warning，退出 0）两种都不带那句 / 那个 `data.message`。
#[test]
fn findings_suppress_the_nothing_to_check_line() {
    let (_temp, home) = fresh_home("doctor-nothing-to-check-host");
    fs::create_dir_all(home.root()).expect("create home dir");
    fs::write(
        home.host_yaml(),
        "host_version: 1\nwasm:\n  auto_tick_ms: nope\n",
    )
    .expect("write bad host.yaml");
    let human = doctor(&home, &[]);
    assert_eq!(
        human.code, EXIT_INCONSISTENT as i32,
        "stderr: {}",
        human.stderr
    );
    assert!(
        human.stderr.contains("error plugin.usage"),
        "{}",
        human.stderr
    );
    assert!(
        !human.stderr.contains("无可检查项"),
        "有 error finding 时别同时打「无可检查项」：{}",
        human.stderr
    );
    let run = doctor_json(&home, &[]);
    let value = run.json();
    assert_eq!(value["ok"], false);
    assert!(
        !value["data"]
            .as_object()
            .expect("data object")
            .contains_key("message"),
        "有 error finding 时 data 不带 message：{value}"
    );

    // 空 home + 缺 wkg（只有 warning）：也不打「无可检查项」，但退出码仍是 0、不建 home。
    let (_temp, home) = fresh_home("doctor-nothing-to-check-wkg");
    let missing = format!("{}/no-such-wkg", home.root().display());
    let run = doctor_json_with_envs(&home, &[], &envs(&[("CORDIS_WKG", missing.as_str())]));
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let value = run.json();
    assert!(
        has_finding(&value, "plugin.tool_missing", "warning"),
        "{value}"
    );
    assert!(
        !value["data"]
            .as_object()
            .expect("data object")
            .contains_key("message"),
        "有 warning finding 时 data 不带 message：{value}"
    );
    assert!(!home.root().exists(), "doctor 只读：不该建 home");
}
