//! 第二阶段可重复端到端：本地回环 registry（HTTP）真实往返 + 组件检查 + push/enable/disable +
//! 失败矩阵（坏签名/缺签名/坏 api/篡改 blob/坏组件/路径越界/网络失败）且失败后旧状态逐字节不变。
//!
//! 与 `push_and_https.rs` 的 HTTPS 冒烟互补：本文件不依赖外部进程，CI/本机随时可重复运行。

#[path = "support/mod.rs"]
mod support;

use std::rc::Rc;

use cordis_plugin_distribution::cli;
use cordis_plugin_distribution::oci::OciClient;
use cordis_plugin_distribution::reference::OciReference;
use cordis_plugin_distribution::transport::UreqTransport;
use cordis_plugin_manager::Digest;
use support::memory_io::{MemoryIo, SharedIo};
use support::pkg;
use support::registry::TestRegistry;

fn io_with_trust_root() -> SharedIo {
    let shared = SharedIo(Rc::new(MemoryIo::default()));
    shared.put("/trust.json", pkg::trust_root_json().as_bytes());
    shared
}

fn run(io: &SharedIo, cmd: &[&str]) -> (i32, String, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let argv: Vec<String> = cmd.iter().map(|s| (*s).to_owned()).collect();
    let code = cli::run_with(argv, Box::new(io.clone()), &mut out, &mut err);
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

fn manifest_with_api(name: &str, version: &str, artifact: &[u8], api: &str) -> pkg::TestPackage {
    let runtime = format!(
        "manifest: 1\nname: {name}\nversion: {version}\nruntime: wasm-component\napi: \"{api}\"\nentry: plugin.wasm\nsubscribe: []\nemit: []\ncapabilities: [log]\n"
    )
    .into_bytes();
    let package = format!(
        "name: {name}\nversion: {version}\ndigest: {}\n",
        Digest::of_bytes(artifact).as_str()
    )
    .into_bytes();
    pkg::TestPackage { runtime, package }
}

/// 把本地已签名包写入内存 IO 的 `/src/<name>/` 供 CLI push 使用。
/// 只看 `/store` 下的文件（lock/grants/已装产物）做旧状态不变断言；不含测试自己改的本地源包。
fn store_state(io: &SharedIo) -> Vec<(String, Vec<u8>)> {
    let (files, _dirs) = io.snapshot();
    let mut v: Vec<(String, Vec<u8>)> = files
        .into_iter()
        .map(|(p, b)| (p.display().to_string().replace('\\', "/"), b))
        .filter(|(p, _)| p.starts_with("/store"))
        .collect();
    v.sort();
    v
}

fn put_local(io: &SharedIo, name: &str, pkg: &pkg::TestPackage, artifact: &[u8]) {
    io.put(&format!("/src/{name}/manifest.yaml"), &pkg.runtime);
    io.put(&format!("/src/{name}/cordis-package.yaml"), &pkg.package);
    io.put(&format!("/src/{name}/plugin.wasm"), artifact);
}

fn flip_signature_hex(mut pkg: pkg::TestPackage) -> pkg::TestPackage {
    let text = String::from_utf8(pkg.package).unwrap();
    let (prefix, sig_part) = text.split_once("ed25519:").unwrap();
    let mut chars: Vec<char> = sig_part.chars().collect();
    let idx = "cordis-test-key:".len();
    chars[idx] = if chars[idx] == '0' { '1' } else { '0' };
    pkg.package = format!("{prefix}ed25519:{}", chars.into_iter().collect::<String>()).into_bytes();
    pkg
}

#[test]
fn phase2_e2e_roundtrip_matrix_and_state_invariance() {
    let registry = TestRegistry::start();
    let io = io_with_trust_root();
    let client = OciClient::new(UreqTransport::new());

    // 1) 本地已签名包 push（回环 http registry）→ verify → add → doctor。
    let wasm_v1 = pkg::component(b"wasm-e2e-v1");
    let m_v1 = pkg::signed_manifest("demo", "1.0.0", &wasm_v1);
    put_local(&io, "demo", &m_v1, &wasm_v1);
    let ref_v1 = registry.oci("cordis/demo:1.0.0");
    let (code, out, err) = run(
        &io,
        &["--store", "/store", "plugin", "push", "/src/demo", &ref_v1],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("signature: present"));

    let (code, out, err) = run(
        &io,
        &[
            "--store",
            "/store",
            "--trust-root",
            "/trust.json",
            "plugin",
            "verify",
            &ref_v1,
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("signature verified: key=cordis-test-key"));
    assert!(out.contains("component: ok"));
    assert!(out.contains("not installed (verify only)"));
    assert!(!io.exists_path("/store/demo"));

    let (code, out, err) = run(
        &io,
        &[
            "--store",
            "/store",
            "--trust-root",
            "/trust.json",
            "plugin",
            "add",
            &ref_v1,
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("digest matched"));
    assert!(out.contains("signature verified: key=cordis-test-key"));
    assert!(out.contains("enabled: false"));
    assert!(out.contains("inactive"));

    let (code, out, err) = run(&io, &["--store", "/store", "plugin", "doctor", "demo"]);
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("component: ok"));
    assert!(out.contains("digest verified: ok"));
    assert!(out.contains("enabled: false (intent)"));
    assert!(out.contains("inactive"));
    assert!(out.contains("doctor: ok"));

    // 2) enable / disable（声明式意图，仍 inactive）。
    let (code, out, _) = run(&io, &["--store", "/store", "plugin", "enable", "demo"]);
    assert_eq!(code, 0);
    assert!(out.contains("enabled: true"));
    assert!(out.contains("inactive: not started in this host session"));
    let (code, out, _) = run(&io, &["--store", "/store", "plugin", "doctor", "demo"]);
    assert_eq!(code, 0);
    assert!(out.contains("enabled: true (intent)"));
    assert!(out.contains("inactive"));

    // 3) 失败矩阵：每一步都断言 exit code + 机读码 + 旧状态（lock/grants/store 快照）逐字节不变。
    let lock_v1 = io.get("/store/cordis.lock");
    let snapshot_v1 = store_state(&io);

    // 3a) 缺签名（unsigned v2）→ Required 拒绝。
    let wasm_v2 = pkg::component(b"wasm-e2e-v2");
    let m_v2_unsigned = pkg::unsigned_manifest("demo", "2.0.0", &wasm_v2);
    let ref_v2 = registry.oci("cordis/demo:2.0.0");
    let r2 = OciReference::parse(&ref_v2).unwrap();
    client
        .push(
            &r2,
            &m_v2_unsigned.runtime,
            &m_v2_unsigned.package,
            &wasm_v2,
        )
        .unwrap();
    let (code, _, err) = run(
        &io,
        &[
            "--store",
            "/store",
            "--trust-root",
            "/trust.json",
            "plugin",
            "upgrade",
            "demo",
            "--from",
            &ref_v2,
        ],
    );
    assert_eq!(code, 3);
    assert!(err.contains("plugin.signature_missing"), "err={err}");
    assert_eq!(store_state(&io), snapshot_v1);

    // 3b) 坏签名（合法格式但签名值错误）→ signature_invalid。
    let m_v2_bad = flip_signature_hex(pkg::signed_manifest("demo", "2.0.0", &wasm_v2));
    client
        .push(&r2, &m_v2_bad.runtime, &m_v2_bad.package, &wasm_v2)
        .unwrap();
    let (code, _, err) = run(
        &io,
        &[
            "--store",
            "/store",
            "--trust-root",
            "/trust.json",
            "plugin",
            "upgrade",
            "demo",
            "--from",
            &ref_v2,
        ],
    );
    assert_eq!(code, 3);
    assert!(err.contains("plugin.signature_invalid"), "err={err}");
    assert_eq!(store_state(&io), snapshot_v1);

    // 3c) 坏 api（签名有效但 api 范围与宿主不兼容）→ api_incompatible。
    let wasm_v2_api = pkg::component(b"wasm-e2e-v2-badapi");
    let m_v2_bad_api = pkg::sign_manifest(
        &manifest_with_api("demo", "2.0.0", &wasm_v2_api, ">=9.0 <10.0"),
        pkg::TEST_KEY_ID,
    );
    client
        .push(
            &r2,
            &m_v2_bad_api.runtime,
            &m_v2_bad_api.package,
            &wasm_v2_api,
        )
        .unwrap();
    let (code, _, err) = run(
        &io,
        &[
            "--store",
            "/store",
            "--trust-root",
            "/trust.json",
            "plugin",
            "upgrade",
            "demo",
            "--from",
            &ref_v2,
        ],
    );
    assert_eq!(code, 3);
    assert!(err.contains("plugin.api_incompatible"), "err={err}");
    assert_eq!(store_state(&io), snapshot_v1);

    // 3d) registry 篡改 blob（digest 不符）→ oci_digest_mismatch。
    let m_v2_ok = pkg::signed_manifest("demo", "2.0.0", &wasm_v2);
    client
        .push(&r2, &m_v2_ok.runtime, &m_v2_ok.package, &wasm_v2)
        .unwrap();
    registry.tamper_blob(Digest::of_bytes(&wasm_v2).as_str());
    let (code, _, err) = run(
        &io,
        &[
            "--store",
            "/store",
            "--trust-root",
            "/trust.json",
            "plugin",
            "upgrade",
            "demo",
            "--from",
            &ref_v2,
        ],
    );
    assert_eq!(code, 3);
    assert!(err.contains("plugin.oci_digest_mismatch"), "err={err}");
    assert_eq!(store_state(&io), snapshot_v1);
    registry.clear_tamper();

    // 3e) 坏组件（本地包非 WebAssembly component）→ push 被本地校验拒绝，registry 无该 tag。
    let bad_wasm = b"not-a-component".to_vec();
    let m_bad_comp = pkg::signed_manifest("demo", "3.0.0", &bad_wasm);
    put_local(&io, "bad-demo", &m_bad_comp, &bad_wasm);
    let ref_v3 = registry.oci("cordis/demo:3.0.0");
    let (code, _, err) = run(
        &io,
        &[
            "--store",
            "/store",
            "plugin",
            "push",
            "/src/bad-demo",
            &ref_v3,
        ],
    );
    assert_eq!(code, 3);
    assert!(err.contains("plugin.component_invalid"), "err={err}");
    assert!(client.pull(&OciReference::parse(&ref_v3).unwrap()).is_err());

    // 3f) 路径越界引用（repository 含 ..）→ oci_invalid_reference。
    let (code, _, err) = run(
        &io,
        &[
            "--store",
            "/store",
            "--trust-root",
            "/trust.json",
            "plugin",
            "verify",
            &format!("oci+http://{}/../evil:1.0.0", registry.addr),
        ],
    );
    assert_eq!(code, 3);
    assert!(err.contains("plugin.oci_invalid_reference"), "err={err}");

    // 3g) 网络失败（不可达端口）→ oci_pull_failed 退出 4。
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dead = listener.local_addr().unwrap().to_string();
    drop(listener);
    let (code, _, err) = run(
        &io,
        &[
            "--store",
            "/store",
            "--trust-root",
            "/trust.json",
            "plugin",
            "verify",
            &format!("oci+http://{dead}/cordis/demo:1.0.0"),
        ],
    );
    assert_eq!(code, 4);
    assert!(err.contains("plugin.oci_pull_failed"), "err={err}");
    assert_eq!(store_state(&io), snapshot_v1);

    // 4) 先显式授权 logger（fail-closed 要求），修好后 upgrade 成功（保留 enabled=true），再 rollback、disable、remove 收口。
    let (code, out, err) = run(
        &io,
        &["--store", "/store", "plugin", "grant", "demo", "log"],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("capabilities granted: [log]"));
    let (code, out, err) = run(
        &io,
        &[
            "--store",
            "/store",
            "--trust-root",
            "/trust.json",
            "plugin",
            "upgrade",
            "demo",
            "--from",
            &ref_v2,
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("version: 2.0.0"));
    assert!(out.contains("enabled: true"));
    assert!(out.contains("signature verified: key=cordis-test-key"));

    let before_rollback = store_state(&io);
    let (code, _, error) = run(&io, &["--store", "/store", "plugin", "rollback", "demo"]);
    assert_eq!(code, 3);
    assert!(error.contains("plugin.signature_unknown_key"), "{error}");
    assert_eq!(store_state(&io), before_rollback);
    let (code, out, error) = run(
        &io,
        &[
            "--store",
            "/store",
            "--trust-root",
            "/trust.json",
            "plugin",
            "rollback",
            "demo",
        ],
    );
    assert_eq!(code, 0, "{error}");
    assert!(out.contains("version: 1.0.0"));

    let (code, out, _) = run(&io, &["--store", "/store", "plugin", "disable", "demo"]);
    assert_eq!(code, 0);
    assert!(out.contains("enabled: false"));

    let (code, _, _) = run(&io, &["--store", "/store", "plugin", "remove", "demo"]);
    assert_eq!(code, 0);
    assert!(!io.exists_path("/store/demo"));
    let (code, out, _) = run(&io, &["--store", "/store", "plugin", "list"]);
    assert_eq!(code, 0);
    assert!(out.contains("(no plugins locked)"));
    // 卸载后 lock 记录清空且 lock 已更新（不再是命中 v1 时的字节）。
    assert_ne!(io.get("/store/cordis.lock"), lock_v1);
}

fn manifest_full(name: &str, version: &str, artifact: &[u8], services: &str) -> pkg::TestPackage {
    let runtime = format!(
        "manifest: 1\nname: {name}\nversion: {version}\nruntime: wasm-component\napi: \">=0.1.0 <0.2.0\"\nentry: plugin.wasm\nsubscribe: []\nemit: []\ncapabilities: [{services}]\n"
    )
    .into_bytes();
    let package = format!(
        "name: {name}\nversion: {version}\ndigest: {}\n",
        Digest::of_bytes(artifact).as_str()
    )
    .into_bytes();
    pkg::TestPackage { runtime, package }
}

#[test]
fn phase2_e2e_grant_confirm_deny_and_upgrade_reconfirm() {
    let registry = TestRegistry::start();
    let io = io_with_trust_root();

    // v1：请求 logger；v2：新增 timer。
    let wasm_v1 = pkg::component(b"wasm-grant-v1");
    let m_v1 = pkg::sign_manifest(
        &manifest_full("demo", "1.0.0", &wasm_v1, "log"),
        pkg::TEST_KEY_ID,
    );
    put_local(&io, "demo", &m_v1, &wasm_v1);
    let ref_v1 = registry.oci("cordis/demo:1.0.0");
    assert_eq!(
        run(
            &io,
            &["--store", "/store", "plugin", "push", "/src/demo", &ref_v1]
        )
        .0,
        0
    );
    let (code, out, err) = run(
        &io,
        &[
            "--store",
            "/store",
            "--trust-root",
            "/trust.json",
            "plugin",
            "add",
            &ref_v1,
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("capabilities granted: []"));
    assert!(out.contains("capabilities unconfirmed: [log]"));

    // 显式确认 logger。
    let (code, out, err) = run(
        &io,
        &["--store", "/store", "plugin", "grant", "demo", "log"],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("capabilities granted: [log]"));
    assert!(out.contains("capabilities unconfirmed: [] (default denied until granted)"));

    // v2 升级新增能力 timer：未授权 fail-closed（exit 3 plugin.grant_required，不切指针、不激活）。
    let wasm_v2 = pkg::component(b"wasm-grant-v2");
    let m_v2 = pkg::sign_manifest(
        &manifest_full("demo", "2.0.0", &wasm_v2, "log, timer"),
        pkg::TEST_KEY_ID,
    );
    put_local(&io, "demo", &m_v2, &wasm_v2);
    let ref_v2 = registry.oci("cordis/demo:2.0.0");
    assert_eq!(
        run(
            &io,
            &["--store", "/store", "plugin", "push", "/src/demo", &ref_v2]
        )
        .0,
        0
    );
    let (code, _, err) = run(
        &io,
        &[
            "--store",
            "/store",
            "--trust-root",
            "/trust.json",
            "plugin",
            "upgrade",
            "demo",
            "--from",
            &ref_v2,
        ],
    );
    assert_eq!(code, 3, "err={err}");
    assert!(err.contains("plugin.grant_required"), "err={err}");
    let (code, out, err) = run(&io, &["--store", "/store", "plugin", "inspect", "demo"]);
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("version: 1.0.0"));

    // 显式拒绝 timer → denied；旧授权 logger 保留；lock 指针仍未切换。
    let (code, out, err) = run(
        &io,
        &["--store", "/store", "plugin", "deny", "demo", "timer"],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("capabilities denied: [timer]"));
    assert!(out.contains("capabilities granted: [log]"));
    let (code, out, err) = run(&io, &["--store", "/store", "plugin", "doctor", "demo"]);
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("granted: [log]; denied: [timer]; unconfirmed: []"));

    // 非法授权（未请求的服务）→ plugin.grant_invalid 且 grants 状态不变。
    let state_before = store_state(&io);
    let (code, _, err) = run(
        &io,
        &["--store", "/store", "plugin", "grant", "demo", "ghost"],
    );
    assert_eq!(code, 3);
    assert!(err.contains("plugin.grant_invalid"), "err={err}");
    assert_eq!(store_state(&io), state_before);

    // 被拒绝的 timer 升级仍 fail-closed。
    let (code, _, err) = run(
        &io,
        &[
            "--store",
            "/store",
            "--trust-root",
            "/trust.json",
            "plugin",
            "upgrade",
            "demo",
            "--from",
            &ref_v2,
        ],
    );
    assert_eq!(code, 3, "err={err}");
    assert!(err.contains("plugin.grant_required"), "err={err}");

    // 显式确认可覆盖 denied：timer 从 denied 移到 granted；重试 upgrade 成功。
    let (code, out, _) = run(
        &io,
        &["--store", "/store", "plugin", "grant", "demo", "timer"],
    );
    assert_eq!(code, 0);
    assert!(out.contains("capabilities granted: [log, timer]"));
    assert!(out.contains("capabilities denied: []"));
    assert!(out.contains("capabilities unconfirmed: []"));
    let (code, out, err) = run(
        &io,
        &[
            "--store",
            "/store",
            "--trust-root",
            "/trust.json",
            "plugin",
            "upgrade",
            "demo",
            "--from",
            &ref_v2,
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("version: 2.0.0"));
    assert!(out.contains("capabilities granted: [log, timer]"));
    assert!(!out.contains("grant review required"));

    // grants 状态展示（无参数列出全部已装插件）。
    let (code, out, _) = run(&io, &["--store", "/store", "plugin", "grants"]);
    assert_eq!(code, 0);
    assert!(out.contains("capabilities requested: [log, timer]"));
    assert!(out.contains("capabilities granted: [log, timer]"));
    assert!(!out.contains("runtime: active"));
}
