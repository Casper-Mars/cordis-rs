//! CLI push（仅本地/隔离 registry）+ enable/disable 委托；以及配合 DevOps 本地隔离 HTTPS registry
//! （zot + 自签测试 CA）的 HTTPS 拉取冒烟（未设置 CORDIS_TEST_REGISTRY_TLS 时跳过）。

#[path = "support/mod.rs"]
mod support;

use std::io::Write as _;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use cordis_plugin_distribution::cli;
use cordis_plugin_distribution::oci::OciClient;
use cordis_plugin_distribution::reference::OciReference;
use cordis_plugin_distribution::transport::{Transport, UreqTransport};
use support::memory_io::{MemoryIo, SharedIo};
use support::pkg;
use support::registry::TestRegistry;

fn run_cli(io: &SharedIo, cmd: &[&str]) -> (i32, String, String) {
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

fn io_with_trust_root() -> SharedIo {
    let shared = SharedIo(Rc::new(MemoryIo::default()));
    shared.put("/trust.json", pkg::trust_root_json().as_bytes());
    shared
}

/// 在内存 IO 的 `/src/demo` 下准备已签名本地包。
fn put_local_signed_package(io: &SharedIo) -> (pkg::TestPackage, Vec<u8>) {
    let wasm = pkg::component(b"wasm-push-v1");
    let manifest = pkg::signed_manifest("demo", "1.0.0", &wasm);
    io.put("/src/demo/manifest.yaml", &manifest.runtime);
    io.put("/src/demo/cordis-package.yaml", &manifest.package);
    io.put("/src/demo/plugin.wasm", &wasm);
    (manifest, wasm)
}

#[test]
fn cli_push_local_then_verify_add_and_enable_disable() {
    let registry = TestRegistry::start();
    let io = io_with_trust_root();
    put_local_signed_package(&io);
    let target = registry.oci("cordis/demo:1.0.0");

    let (code, _, err) = run_cli(
        &io,
        &[
            "--store",
            "/store",
            "--registry-ca",
            "/ca.pem",
            "plugin",
            "push",
            "/src/demo",
            &target,
        ],
    );
    // /ca.pem 不存在 → CA 读取失败退出 3 且未推送。
    assert_eq!(code, 3);
    assert!(err.contains("plugin.oci_ca_invalid"), "err={err}");

    // 不带 --registry-ca：明文 oci+http 回环地址直接推送。
    let (code, out, err) = run_cli(
        &io,
        &[
            "--store",
            "/store",
            "--trust-root",
            "/trust.json",
            "plugin",
            "push",
            "/src/demo",
            &target,
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("manifest digest: sha256:"));
    assert!(out.contains("signature: present"));
    assert!(out.contains("local/isolated registry only"));

    // push 后 verify（签名由信任根验证通过）→ add 安装 → enable/disable 委托 manager。
    let (code, out, err) = run_cli(
        &io,
        &[
            "--store",
            "/store",
            "--trust-root",
            "/trust.json",
            "plugin",
            "verify",
            &target,
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("signature verified: key=cordis-test-key"));
    assert!(out.contains("component: ok"));

    let (code, out, err) = run_cli(
        &io,
        &[
            "--store",
            "/store",
            "--trust-root",
            "/trust.json",
            "plugin",
            "add",
            &target,
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("signature verified: key=cordis-test-key"));
    assert!(out.contains("enabled: false"));

    let (code, out, _) = run_cli(&io, &["--store", "/store", "plugin", "enable", "demo"]);
    assert_eq!(code, 0);
    assert!(out.contains("enabled: true"));
    assert!(out.contains("inactive: not started in this host session"));
    let (code, out, _) = run_cli(&io, &["--store", "/store", "plugin", "enable", "demo"]);
    assert_eq!(code, 0);
    assert!(out.contains("enabled: true"));
    let (code, out, err) = run_cli(&io, &["--store", "/store", "plugin", "doctor", "demo"]);
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("signature verified: key=cordis-test-key"));
    assert!(out.contains("component: ok"));
    assert!(out.contains("enabled: true (intent)"));
    let (code, out, _) = run_cli(&io, &["--store", "/store", "plugin", "disable", "demo"]);
    assert_eq!(code, 0);
    assert!(out.contains("enabled: false"));
}

#[test]
fn cli_push_refuses_public_registry_and_bad_local_package() {
    let io = io_with_trust_root();
    put_local_signed_package(&io);
    // 对外 registry 一律拒绝推送（不发起任何网络请求）。
    let (code, _, err) = run_cli(
        &io,
        &[
            "--store",
            "/store",
            "plugin",
            "push",
            "/src/demo",
            "oci://ghcr.io/cordis/demo:1.0.0",
        ],
    );
    assert_eq!(code, 3);
    assert!(err.contains("plugin.oci_push_refused"), "err={err}");

    // 本地包 digest 与 manifest 不符：推前拒绝，registry 不留 manifest。
    io.put("/src/demo/plugin.wasm", b"tampered-bytes");
    let registry = TestRegistry::start();
    let target = registry.oci("cordis/bad:1.0.0");
    let (code, _, err) = run_cli(
        &io,
        &["--store", "/store", "plugin", "push", "/src/demo", &target],
    );
    assert_eq!(code, 3);
    assert!(err.contains("plugin.digest_mismatch"), "err={err}");
    let reference = OciReference::parse(&target).unwrap();
    let client = OciClient::new(UreqTransport::new());
    let err = client.pull(&reference).expect_err("坏包不应被推送");
    assert_eq!(err.code(), "plugin.oci_pull_failed");
}

#[test]
fn https_local_registry_smoke_when_env_set() {
    let Ok(registry_tls) = std::env::var("CORDIS_TEST_REGISTRY_TLS") else {
        eprintln!("skip: CORDIS_TEST_REGISTRY_TLS 未设置（需 DevOps start-registry.sh）");
        return;
    };
    let Ok(ca_path) = std::env::var("CORDIS_TEST_CA") else {
        panic!("设置了 CORDIS_TEST_REGISTRY_TLS 但缺少 CORDIS_TEST_CA");
    };
    let ca_pem = std::fs::read(&ca_path).expect("读取 CORDIS_TEST_CA");
    let registry = registry_tls
        .strip_prefix("https://")
        .expect("CORDIS_TEST_REGISTRY_TLS 应形如 https://host:port")
        .to_owned();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let repo = format!("cordis/eng-https-{nanos}:1.0.0");

    let io = io_with_trust_root();
    io.put("/ca.crt", &ca_pem);
    put_local_signed_package(&io);
    let target = format!("oci://{registry}/{repo}");

    // 注入测试 CA（禁用系统根）→ HTTPS 推送到本地隔离 zot。
    let (code, out, err) = run_cli(
        &io,
        &[
            "--store",
            "/store",
            "--trust-root",
            "/trust.json",
            "--registry-ca",
            "/ca.crt",
            "plugin",
            "push",
            "/src/demo",
            &target,
        ],
    );
    assert_eq!(
        code, 0,
        "HTTPS push 失败（registry 是否已按 start-registry.sh 启动？）stderr={err}"
    );
    assert!(out.contains("manifest digest: sha256:"));

    // HTTPS 拉取 + 验签 + 组件检查 + 安装。
    let (code, out, err) = run_cli(
        &io,
        &[
            "--store",
            "/store",
            "--trust-root",
            "/trust.json",
            "--registry-ca",
            "/ca.crt",
            "plugin",
            "add",
            &target,
        ],
    );
    assert_eq!(code, 0, "HTTPS add 失败 stderr={err}");
    assert!(out.contains("signature verified: key=cordis-test-key"));
    assert!(out.contains("digest matched"));
    assert!(out.contains("enabled: false"));

    // 不注入 CA（系统根不含测试 CA）→ TLS 校验失败，归 OCI 传输错误退出 4，store 不变。
    let (code, _, err) = run_cli(
        &io,
        &[
            "--store",
            "/store2",
            "--trust-root",
            "/trust.json",
            "plugin",
            "verify",
            &target,
        ],
    );
    assert_eq!(code, 4, "无 CA 的 HTTPS 应传输失败 err={err}");
    assert!(err.contains("plugin.oci_pull_failed"));

    // 注入错误 CA（信任根文件内容无效）→ 退出 4。
    io.put(
        "/bad-ca.crt",
        b"-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
    );
    let (code, _, err) = run_cli(
        &io,
        &[
            "--store",
            "/store2",
            "--trust-root",
            "/trust.json",
            "--registry-ca",
            "/bad-ca.crt",
            "plugin",
            "verify",
            &target,
        ],
    );
    assert_eq!(code, 4, "坏 CA 应传输失败 err={err}");

    // HTTPS 拉取网络失败：关掉端口方向的地址（同端口换成不可达路径）——用不存在仓库验证 404 归 4。
    let missing = format!("oci://{registry}/cordis/does-not-exist-{nanos}:1.0.0");
    let (code, _, err) = run_cli(
        &io,
        &[
            "--store",
            "/store2",
            "--trust-root",
            "/trust.json",
            "--registry-ca",
            "/ca.crt",
            "plugin",
            "verify",
            &missing,
        ],
    );
    assert_eq!(code, 4, "HTTPS 404 应归 OCI 传输错误 err={err}");
    assert!(err.contains("plugin.oci_pull_failed"));
}

#[test]
fn ureq_transport_https_to_dead_port_is_transport_error() {
    // 确定性网络失败：不依赖任何外部 registry。
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    drop(listener);
    let transport = UreqTransport::new();
    let err = transport
        .request("GET", &format!("https://{addr}/v2/"), &[], None)
        .expect_err("关闭的端口应传输失败");
    assert!(err.contains("传输失败"), "err={err}");
    // CA 注入且 PEM 非法 → 构建连接器前明确报错。
    let bad = UreqTransport::with_ca_pem("not-a-pem");
    let err = bad
        .request("GET", "https://127.0.0.1:1/v2/", &[], None)
        .expect_err("非法 CA 应报错");
    assert!(err.contains("PEM") || err.contains("CA"), "err={err}");
    let _ = std::io::stdout().flush();
}
