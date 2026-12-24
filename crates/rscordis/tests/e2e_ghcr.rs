//! 验收 2 / M5-AC02：真实 GHCR 端到端（附录 D：`#[ignore]` + 需 `CORDIS_E2E_GHCR=1`）。
//!
//! 一次跑完发布侧与安装侧：造 `helloworld@0.1.0` 插件目录（复用仓库里的 hello 组件）→ `pack` →
//! `publish --ref ghcr.io/casper-mars/helloworld:0.1.0`（**真** `wkg oci push`）→ **干净 home** 上
//! `plugin add helloworld@0.1.0 --registry ghcr.io/casper-mars --yes` → 锁里 `source.kind=registry` +
//! `source.ref` → 起宿主出现 `hello: helloworld` → SIGTERM 退出 0。
//!
//! 默认 `cargo test` 不跑（`#[ignore]`）。真跑一次：
//!
//! ```bash
//! CORDIS_E2E_GHCR=1 cargo test -p rscordis --test e2e_ghcr -- --ignored --nocapture
//! ```
//!
//! 前置条件：`wkg` 在 `PATH` 上（支持的版本线 `0.16.x`）、`wkg` 能自己读到 registry 凭据
//! （docker config / `wkg config`）、网络能到 `ghcr.io`。**凭据**：本用例不读、不存、不打印任何
//! token——由 `wkg` 自己读它的配置。
//!
//! 可覆盖：`CORDIS_E2E_GHCR_REF`（缺省 `ghcr.io/casper-mars/helloworld:0.1.0`）换 registry / namespace；
//! `add` 用的 `--registry` 从 ref 的命名空间派生，与 ref 保持一致。

mod support;

use std::fs;

use cordis_plugin_store::{Home, SourceKind};

/// 默认的 ref（可用 `CORDIS_E2E_GHCR_REF` 覆盖）。
const DEFAULT_REF: &str = "ghcr.io/casper-mars/helloworld:0.1.0";

/// 插件名与版本（与 ref 的末段 / tag 一致；清单里也写这一对）。
const NAME: &str = "helloworld";
const VERSION: &str = "0.1.0";

/// 开关没开就明确失败（不静默跳过：这个用例本来只在 `--ignored` 时才会被跑到）。
fn require_switch() {
    if std::env::var("CORDIS_E2E_GHCR").as_deref() != Ok("1") {
        panic!(
            "e2e_ghcr 会真的推 GHCR 并拉回来装一遍；要跑请设 CORDIS_E2E_GHCR=1（命令：CORDIS_E2E_GHCR=1 cargo test -p rscordis --test e2e_ghcr -- --ignored --nocapture）"
        );
    }
}

/// 造一个 `helloworld@0.1.0` 插件目录：清单改名改版本，组件用仓库里已有的 hello 组件。
///
/// 清单其余字段与 `crates/cordis-wasm/tests/fixtures/hello/manifest.yaml` 一致（同一个组件、同样的
/// 能力），只把 `name` 换成 `helloworld`（ref 与宿主日志都按这个名字）。
fn helloworld_plugin_dir(temp: &support::TempDir) -> std::path::PathBuf {
    let dir = temp.join("helloworld");
    fs::create_dir_all(&dir).expect("create plugin dir");
    let hello = support::hello_plugin_dir();
    fs::copy(hello.join("hello.wasm"), dir.join("hello.wasm")).expect("copy hello component");
    let manifest = format!(
        "manifest: 1\nname: {NAME}\nversion: {VERSION}\nruntime: wasm-component\napi: \">=0.1.0 <0.2.0\"\nentry: hello.wasm\nsubscribe: []\nemit: []\ncapabilities: [log, effect]\n"
    );
    fs::write(dir.join("manifest.yaml"), manifest).expect("write manifest");
    dir
}

/// 验收 2：真推 GHCR → 干净 home 装一遍 → 起宿主出现 helloworld。
#[test]
#[ignore = "真的推 GHCR 并拉回来装：需 CORDIS_E2E_GHCR=1"]
fn ghcr_publish_then_clean_home_install_and_host_boot() {
    require_switch();
    let reference = std::env::var("CORDIS_E2E_GHCR_REF").unwrap_or_else(|_| DEFAULT_REF.to_owned());
    let registry = reference
        .rsplit_once('/')
        .map(|(head, _)| head.to_owned())
        .unwrap_or_else(|| panic!("ref {reference} has no namespace"));

    // 发布侧：pack → publish（真 wkg oci push）。
    let temp = support::TempDir::new("e2e-ghcr");
    let plugin_dir = helloworld_plugin_dir(&temp);
    let publisher_home = support::home_at(&temp.join("publisher-home"));
    let packed = temp.join(&format!("{NAME}-{VERSION}.wasm"));
    let pack = support::run_cli(
        &publisher_home,
        &[
            "--json",
            "plugin",
            "pack",
            plugin_dir.to_str().expect("utf8 plugin dir"),
            "-o",
            packed.to_str().expect("utf8 packed path"),
        ],
    );
    assert_eq!(
        pack.code, 0,
        "pack 失败：stdout={} stderr={}",
        pack.stdout, pack.stderr
    );
    let pack_data = pack.json()["data"].clone();
    let payload_digest = pack_data["payload_digest"]
        .as_str()
        .expect("payload_digest")
        .to_owned();
    println!("[e2e] pack: payload_digest={payload_digest}");

    let publish = support::run_cli(
        &publisher_home,
        &[
            "--json",
            "plugin",
            "publish",
            plugin_dir.to_str().expect("utf8 plugin dir"),
            "--ref",
            &reference,
        ],
    );
    assert_eq!(
        publish.code, 0,
        "publish 失败（wkg 不在 PATH / 凭据读不到 / 网络 / 包名冲突都会落到这里）：stdout={} stderr={}",
        publish.stdout,
        publish.stderr
    );
    let publish_data = publish.json()["data"].clone();
    assert_eq!(publish_data["ref"], reference);
    assert_eq!(publish_data["payload_digest"], payload_digest.as_str());
    let artifact_digest = publish_data["digest"].as_str().map(str::to_owned);
    println!(
        "[e2e] publish: ref={reference} artifact_digest={} payload_digest={payload_digest}",
        artifact_digest.as_deref().unwrap_or("(not reported)")
    );
    let entry = &publish_data["index_entry"];
    assert_eq!(entry["name"], NAME);
    assert_eq!(entry["versions"][0]["version"], VERSION);
    assert_eq!(entry["versions"][0]["source"], reference);
    assert_eq!(entry["versions"][0]["digest"], payload_digest.as_str());
    println!("[e2e] index_entry={entry}");

    // 安装侧：干净 home（`mktemp -d` 的等价物 = 刚建的临时目录）上按 `name@version` + `--registry` 装。
    let clean = support::TempDir::new("e2e-ghcr-clean");
    let home: Home = support::home_at(&clean.join("home"));
    let add = support::run_cli(
        &home,
        &[
            "--json",
            "plugin",
            "add",
            &format!("{NAME}@{VERSION}"),
            "--registry",
            &registry,
            "--yes",
        ],
    );
    assert_eq!(
        add.code, 0,
        "干净 home 上 add {NAME}@{VERSION} --registry {registry} 失败：stdout={} stderr={}",
        add.stdout, add.stderr
    );
    let add_data = add.json()["data"].clone();
    assert_eq!(add_data["name"], NAME);
    assert_eq!(add_data["version"], VERSION);
    assert_eq!(add_data["digest"], payload_digest.as_str());
    assert_eq!(add_data["source"]["kind"], "registry");
    assert_eq!(add_data["source"]["ref"], reference);
    println!(
        "[e2e] add: name={NAME} version={VERSION} source={} digest={}",
        add_data["source"], add_data["digest"]
    );

    // 锁里：`source.kind=registry` + `source.ref` 指向推上去的那个 ref。
    let lock = cordis_plugin_store::Lock::load(&home.lock_file()).expect("read cordis.lock");
    let plugin = lock.plugin(NAME).expect("锁里有 helloworld");
    assert_eq!(plugin.active.as_deref(), Some(VERSION));
    let installed = plugin
        .installed_version(VERSION)
        .expect("锁里有 0.1.0 的安装记录");
    assert_eq!(installed.source.kind, SourceKind::Registry);
    assert_eq!(
        installed.source.reference.as_deref(),
        Some(reference.as_str())
    );
    assert_eq!(installed.digest, payload_digest);
    println!(
        "[e2e] lock: source.kind=registry source.ref={}",
        installed.source.reference.as_deref().unwrap_or("(none)")
    );

    // 起宿主：日志里出现 helloworld（guest 的 `hello: helloworld`），SIGTERM 干净退出 0。
    let mut host = support::HostProcess::start(&home);
    host.wait_for_line("entry=managed:helloworld phase=active");
    let hello = host.wait_for_line("hello: helloworld");
    println!("[e2e] host: {hello}");
    host.signal("TERM");
    let code = host.wait_exit();
    assert_eq!(code, 0, "宿主要干净退出：{}", host.stderr());
}
