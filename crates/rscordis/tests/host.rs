//! 宿主接线的黑盒用例（T3 / 方案 §5.5 的启动十步 / §8.9 / §5.4 / 任务级验收 ①②③）。
//!
//! 起真的 `rscordis` 进程（`--home <临时 home>`），按 stderr 行断言启动清单 / entry 相位 / 关停摘要，
//! 再发信号（SIGINT / SIGTERM）看退出码；临时 home 由 Drop guard 清掉，不污染真实 home。

mod support;

use std::fs;

use cordis_plugin_store::Home;

/// 一个带 hello 夹具（`<home>/plugins/helloworld/0.1.0/`）+ 一份锁的 home。
fn home_with_stored_hello(label: &str) -> (support::TempDir, Home) {
    let temp = support::TempDir::new(label);
    let home_dir = temp.join("home");
    fs::create_dir_all(&home_dir).expect("create home");
    let home = support::home_at(&home_dir);
    support::install_plugin(
        &support::hello_plugin_dir(),
        &home.version_dir("helloworld", "0.1.0"),
    );
    support::write_lock(&home, &[("helloworld", Some("0.1.0"))]);
    (temp, home)
}

/// 场景 ①：手工放 helloworld 进 store + 一行托管 entry → 起宿主 → 日志里出现 helloworld
/// （启动清单 + `phase=active` + guest 的 `helloworld` 日志）；SIGTERM → 关停摘要 → 退出 0。
#[test]
fn stored_plugin_entry_activates_and_logs_helloworld() {
    let (_temp, home) = home_with_stored_hello("host-store");
    fs::write(
        home.plugins_yaml(),
        "- id: helloworld
  name: helloworld
  disabled: false
",
    )
    .expect("write plugins.yaml");
    let mut host = support::HostProcess::start(&home);

    // ① 启动清单（§8.9）：entry / name / version / dir 一行；`entry` 是树里的**完整 id**
    //    （`managed:helloworld`），与下面相位行的 `entry=` 同一口径（评审 minor 3）。
    let manifest =
        host.wait_for_line("manifest entry=managed:helloworld name=helloworld version=0.1.0 dir=");
    let dir = home.version_dir("helloworld", "0.1.0");
    assert!(manifest.ends_with(&dir.display().to_string()), "{manifest}");
    assert!(manifest.starts_with("[info] rscordis "), "{manifest}");

    // ② 每个 entry 一行 id / phase（托管 entry 在 managed 子树里：`managed:<id>`；与清单行的
    //    `entry=` 同一个 id）。
    let phase = host.wait_for_line("entry=managed:helloworld phase=active");
    assert!(phase.starts_with("[info] rscordis "), "{phase}");

    // ③ 根行：managed 根的 file 指向 <home>/plugins.yaml。
    let root = host.wait_for_line("root id=managed file=");
    assert!(
        root.ends_with(&home.plugins_yaml().display().to_string()),
        "{root}"
    );

    // ④ guest 的日志走宿主 Logger → stderr sink（消息里有 helloworld）。
    let hello = host.wait_for_line("hello: helloworld");
    assert!(hello.contains("helloworld"), "{hello}");

    host.signal("TERM");
    assert_eq!(host.wait_exit(), 0, "stderr: {}", host.stderr());
    assert!(
        host.stderr().contains("shutdown active=0 residual=0"),
        "{}",
        host.stderr()
    );
    assert!(
        host.stdout().is_empty(),
        "宿主只写 stderr：{}",
        host.stdout()
    );
}

/// 场景 ②：坏 entry（引未装名 / 缺目录 / 未激活 / 坏内置名）与好 entry 同树 → 好的一条照常 Active、
/// 坏的那条 Failed 且带码；宿主进程不退出；SIGINT → 退出 0。
#[test]
fn bad_entries_stay_failed_while_good_entries_activate() {
    let (_temp, home) = home_with_stored_hello("host-bad-entries");
    // 锁里：helloworld（目录在）、broken（目录缺）、inactive（active 指针空）。
    support::write_lock(
        &home,
        &[
            ("helloworld", Some("0.1.0")),
            ("broken", Some("0.1.0")),
            ("inactive", None),
        ],
    );
    fs::write(
        home.plugins_yaml(),
        "- id: helloworld
  name: helloworld
  disabled: false
- id: ghost
  name: ghost
  disabled: false
- id: broken
  name: broken
  disabled: false
- id: inactive
  name: inactive
  disabled: false
",
    )
    .expect("write plugins.yaml");
    fs::write(
        home.cordis_yaml(),
        "- id: nope
  name: cordis:unknown
  disabled: false
",
    )
    .expect("write cordis.yaml");
    let mut host = support::HostProcess::start(&home);

    // 好的一条照常 Active。
    host.wait_for_line("entry=managed:helloworld phase=active");
    // 坏的一条 Failed 且带码：
    let ghost = host.wait_for_line("entry=managed:ghost phase=failed");
    assert!(ghost.contains("code=loader.module_not_found"), "{ghost}");
    assert!(ghost.contains("ghost"), "{ghost}");
    let broken = host.wait_for_line("entry=managed:broken phase=failed");
    assert!(broken.contains("plugin.store_missing"), "{broken}");
    let inactive = host.wait_for_line("entry=managed:inactive phase=failed");
    assert!(inactive.contains("plugin.store_missing"), "{inactive}");
    let nope = host.wait_for_line("entry=user:nope phase=failed");
    assert!(nope.contains("code=loader.module_not_found"), "{nope}");
    // 宿主进程不退出（只有启动前置失败才非 0 退出）。
    assert!(host.is_running(), "stderr: {}", host.stderr());

    host.signal("INT");
    assert_eq!(host.wait_exit(), 0, "stderr: {}", host.stderr());
    assert!(
        host.stderr().contains("shutdown active=0 residual=0"),
        "{}",
        host.stderr()
    );
}

/// 场景 ③：手工路径 entry（`cordis.yaml` 里写路径）仍能跑（M4 行为不变）。
#[test]
fn manual_path_entry_in_cordis_yaml_still_works() {
    let temp = support::TempDir::new("host-manual-path");
    let home_dir = temp.join("home");
    fs::create_dir_all(&home_dir).expect("create home");
    let home = support::home_at(&home_dir);
    // 手工装法：插件目录放 `<home>/some/dir`，entry 写 `./some/dir`（相对 cordis.yaml 所在目录）。
    support::install_plugin(
        &support::hello_plugin_dir(),
        &home_dir.join("some").join("dir"),
    );
    fs::write(
        home.cordis_yaml(),
        "- id: manual
  name: ./some/dir
  disabled: false
",
    )
    .expect("write cordis.yaml");
    let mut host = support::HostProcess::start(&home);

    host.wait_for_line("entry=user:manual phase=active");
    host.wait_for_line("hello: helloworld");
    // 没有托管 entry 树：没有启动清单行。
    assert!(
        !host.stderr().contains("manifest entry="),
        "{}",
        host.stderr()
    );
    host.signal("TERM");
    assert_eq!(host.wait_exit(), 0, "stderr: {}", host.stderr());
}

/// 两条 yaml 都不存在 = 空宿主（打一行提示，不报错）；SIGTERM → 退出 0。
#[test]
fn missing_entry_trees_mean_an_empty_host() {
    let temp = support::TempDir::new("host-empty");
    let home_dir = temp.join("home");
    fs::create_dir_all(&home_dir).expect("create home");
    let home = support::home_at(&home_dir);
    let mut host = support::HostProcess::start(&home);

    host.wait_for_line("empty home: neither cordis.yaml nor plugins.yaml exists");
    assert!(host.is_running(), "stderr: {}", host.stderr());
    host.signal("TERM");
    assert_eq!(host.wait_exit(), 0, "stderr: {}", host.stderr());
    assert!(
        host.stderr().contains("shutdown active=0 residual=0"),
        "{}",
        host.stderr()
    );
}

/// 锁解析不了：宿主**不拒绝启动**，托管 entry 逐条报 `plugin.lock_broken`；SIGTERM → 退出 0。
#[test]
fn broken_lock_reports_lock_broken_per_entry_without_stopping_the_host() {
    let (_temp, home) = home_with_stored_hello("host-broken-lock");
    fs::write(
        home.plugins_yaml(),
        "- id: helloworld
  name: helloworld
  disabled: false
",
    )
    .expect("write plugins.yaml");
    // `lock_version` 不是 1 → lock_broken（§6.1）。
    fs::write(home.lock_file(), "lock_version: 2\nplugins: []\n").expect("write broken lock");

    let mut host = support::HostProcess::start(&home);
    let line = host.wait_for_line("entry=managed:helloworld phase=failed");
    assert!(line.contains("plugin.lock_broken"), "{line}");
    assert!(host.is_running(), "stderr: {}", host.stderr());
    assert!(
        !host.stderr().contains("manifest entry="),
        "锁解析不了时没有启动清单行：{}",
        host.stderr()
    );
    host.signal("TERM");
    assert_eq!(host.wait_exit(), 0, "stderr: {}", host.stderr());
}

/// 启动前置失败之一：`cordis.lock` **读不了**（是目录）→ 非 0 退出（`plugin.lock_broken` → 7）。
#[test]
fn unreadable_lock_is_a_startup_failure() {
    let temp = support::TempDir::new("host-lock-unreadable");
    let home_dir = temp.join("home");
    fs::create_dir_all(&home_dir).expect("create home");
    let home = support::home_at(&home_dir);
    fs::create_dir_all(home.lock_file()).expect("make cordis.lock a directory (unreadable)");

    let mut host = support::HostProcess::start(&home);
    assert_eq!(host.wait_exit(), 7, "stderr: {}", host.stderr());
    let stderr = host.stderr();
    assert!(stderr.contains("plugin.lock_broken"), "{stderr}");
    assert!(stderr.contains("cannot read cordis.lock"), "{stderr}");
}

/// 启动前置失败之二：`cordis.yaml` **读不了**（是目录）→ 非 0 退出（`plugin.entries_broken` → 7）。
#[test]
fn unreadable_entry_tree_is_a_startup_failure() {
    let temp = support::TempDir::new("host-entries-unreadable");
    let home_dir = temp.join("home");
    fs::create_dir_all(&home_dir).expect("create home");
    let home = support::home_at(&home_dir);
    fs::create_dir_all(home.cordis_yaml()).expect("make cordis.yaml a directory (unreadable)");

    let mut host = support::HostProcess::start(&home);
    assert_eq!(host.wait_exit(), 7, "stderr: {}", host.stderr());
    let stderr = host.stderr();
    assert!(stderr.contains("plugin.entries_broken"), "{stderr}");
    assert!(stderr.contains("cannot read entry tree"), "{stderr}");
}

/// D2 的缺件判据优先于清单字段校验（T6 收口的口径）：清单里读得出 `entry`、组件又不在、清单其余字段
/// 还不合法（未知键）→ entry 落 `plugin.store_missing`（不是 `wasm.manifest`）；宿主照常起来，SIGTERM → 退出 0。
#[test]
fn invalid_manifest_fields_plus_missing_component_is_store_missing() {
    let (_temp, home) = home_with_stored_hello("host-manifest-invalid-component-missing");
    let dir = home.version_dir("helloworld", "0.1.0");
    let manifest = fs::read_to_string(dir.join("manifest.yaml")).expect("read manifest");
    // 清单加一个未知键（`Manifest::parse` 会报 `wasm.manifest`），`entry:` 还在；组件删掉。
    fs::write(dir.join("manifest.yaml"), format!("{manifest}bogus: 1\n")).expect("write manifest");
    fs::remove_file(dir.join("hello.wasm")).expect("remove component");
    fs::write(
        home.plugins_yaml(),
        "- id: helloworld\n  name: helloworld\n  disabled: false\n",
    )
    .expect("write plugins.yaml");

    let mut host = support::HostProcess::start(&home);
    let line = host.wait_for_line("entry=managed:helloworld phase=failed");
    assert!(
        line.contains("plugin.store_missing"),
        "缺件优先于清单字段校验：{line}"
    );
    assert!(line.contains("component is missing"), "{line}");
    assert!(!line.contains("wasm.manifest"), "{line}");
    assert!(host.is_running(), "stderr: {}", host.stderr());
    host.signal("TERM");
    assert_eq!(host.wait_exit(), 0, "stderr: {}", host.stderr());
}
