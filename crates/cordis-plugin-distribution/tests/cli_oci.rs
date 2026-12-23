//! 宿主 CLI 的 OCI 接入：add / upgrade / verify、信任根、退出码 0/2/3/4 与失败不改旧状态。

#[path = "support/mod.rs"]
mod support;

use std::rc::Rc;

use cordis_plugin_distribution::cli;
use cordis_plugin_distribution::oci::OciClient;
use cordis_plugin_distribution::reference::OciReference;
use cordis_plugin_distribution::transport::UreqTransport;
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

#[test]
fn cli_add_oci_roundtrip_inspect_doctor_remove() {
    let registry = TestRegistry::start();
    let io = io_with_trust_root();
    let wasm = pkg::component(b"wasm-v1");
    let manifest = pkg::signed_manifest("demo", "1.0.0", &wasm);
    let source = registry.oci("cordis/demo:1.0.0");
    let reference = OciReference::parse(&source).unwrap();
    let client = OciClient::new(UreqTransport::new());
    client
        .push(&reference, &manifest.runtime, &manifest.package, &wasm)
        .unwrap();

    let (code, out, err) = run_cli(
        &io,
        &[
            "--store",
            "/store",
            "--trust-root",
            "/trust.json",
            "plugin",
            "add",
            &source,
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("digest matched"));
    assert!(out.contains("signature verified: key=cordis-test-key"));
    assert!(out.contains("capabilities granted: []"));
    assert!(out.contains("inactive"));
    assert!(!out.contains("signature unverified"));

    // 本地委托路径：inspect / doctor 也显示真实验签状态。
    let (code, out, _) = run_cli(&io, &["--store", "/store", "plugin", "inspect", "demo"]);
    assert_eq!(code, 0);
    assert!(out.contains("signature verified: key=cordis-test-key"));
    assert!(out.contains("digest verified"));

    let (code, out, err) = run_cli(&io, &["--store", "/store", "plugin", "doctor", "demo"]);
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("signature verified: key=cordis-test-key"));
    assert!(out.contains("doctor: ok"));

    let (code, _, _) = run_cli(&io, &["--store", "/store", "plugin", "remove", "demo"]);
    assert_eq!(code, 0);
    assert!(!io.exists_path("/store/demo"));
}

#[test]
fn cli_verify_only_does_not_install() {
    let registry = TestRegistry::start();
    let io = io_with_trust_root();
    let wasm = pkg::component(b"wasm-v1");
    let manifest = pkg::signed_manifest("demo", "1.0.0", &wasm);
    let source = registry.oci("cordis/demo:1.0.0");
    let reference = OciReference::parse(&source).unwrap();
    OciClient::new(UreqTransport::new())
        .push(&reference, &manifest.runtime, &manifest.package, &wasm)
        .unwrap();

    let (code, out, err) = run_cli(
        &io,
        &[
            "--store",
            "/store",
            "--trust-root",
            "/trust.json",
            "plugin",
            "verify",
            &source,
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("signature verified: key=cordis-test-key"));
    assert!(out.contains("not installed (verify only)"));
    assert!(!io.exists_path("/store/demo"));
    assert!(!io.exists_path("/store/cordis.lock"));
}

#[test]
fn cli_bad_signature_upgrade_exit_3_and_keeps_old_state() {
    let registry = TestRegistry::start();
    let io = io_with_trust_root();
    let client = OciClient::new(UreqTransport::new());
    let wasm_v1 = pkg::component(b"wasm-v1");
    let m_v1 = pkg::signed_manifest("demo", "1.0.0", &wasm_v1);
    let r_v1 = OciReference::parse(&registry.oci("cordis/demo:1.0.0")).unwrap();
    client
        .push(&r_v1, &m_v1.runtime, &m_v1.package, &wasm_v1)
        .unwrap();
    let (code, _, err) = run_cli(
        &io,
        &[
            "--store",
            "/store",
            "--trust-root",
            "/trust.json",
            "plugin",
            "add",
            &registry.oci("cordis/demo:1.0.0"),
        ],
    );
    assert_eq!(code, 0, "stderr={err}");

    // v2 无签名：Required 策略下拒绝。
    let wasm_v2 = pkg::component(b"wasm-v2");
    let m_v2 = pkg::unsigned_manifest("demo", "2.0.0", &wasm_v2);
    let r_v2 = OciReference::parse(&registry.oci("cordis/demo:2.0.0")).unwrap();
    client
        .push(&r_v2, &m_v2.runtime, &m_v2.package, &wasm_v2)
        .unwrap();
    let lock_before = io.get("/store/cordis.lock");
    let snapshot_before = io.snapshot();
    let (code, _, err) = run_cli(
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
            &registry.oci("cordis/demo:2.0.0"),
        ],
    );
    assert_eq!(code, 3);
    assert!(err.contains("plugin.signature_missing"));
    assert_eq!(io.get("/store/cordis.lock"), lock_before);
    assert_eq!(io.snapshot(), snapshot_before);
    assert!(!io.exists_path("/store/demo/2.0.0"));
}

#[test]
fn cli_network_failure_exit_4_and_usage_exit_2() {
    let io = io_with_trust_root();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_addr = listener.local_addr().unwrap().to_string();
    drop(listener);
    let source = format!("oci://{dead_addr}/cordis/demo:1.0.0");
    let (code, _, err) = run_cli(
        &io,
        &[
            "--store",
            "/store",
            "--trust-root",
            "/trust.json",
            "plugin",
            "add",
            &source,
        ],
    );
    assert_eq!(code, 4);
    assert!(err.contains("plugin.oci_pull_failed"));
    assert!(err.contains("hint:"));
    assert!(!io.exists_path("/store/demo"));

    // 缺 --trust-root → 用法错误 2。
    let (code, _, err) = run_cli(&io, &["--store", "/store", "plugin", "add", &source]);
    assert_eq!(code, 2);
    assert!(err.contains("--trust-root"));
}

#[test]
fn cli_add_oci_without_host_api_defaults_to_contract_0_1_0() {
    // 不带 --host-api 的 OCI add 必须默认上游 CONTRACT_VERSION=0.1.0，
    // 对 M4 v1.1 包（api >=0.1.0 <0.2.0）不报 plugin.api_incompatible。
    let registry = TestRegistry::start();
    let io = io_with_trust_root();
    let wasm = pkg::component(b"wasm-default-api");
    let pkg = pkg::signed_manifest("demo", "1.0.0", &wasm);
    assert!(String::from_utf8_lossy(&pkg.runtime).contains(">=0.1.0 <0.2.0"));
    let reference = OciReference::parse(&registry.oci("cordis/demo:1.0.0")).unwrap();
    OciClient::new(UreqTransport::new())
        .push(&reference, &pkg.runtime, &pkg.package, &wasm)
        .unwrap();
    let (code, out, err) = run_cli(
        &io,
        &[
            "--store",
            "/store",
            "--trust-root",
            "/trust.json",
            "plugin",
            "add",
            &registry.oci("cordis/demo:1.0.0"),
        ],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("signature verified: key=cordis-test-key"));
    let (code, out, err) = run_cli(&io, &["--store", "/store", "plugin", "doctor", "demo"]);
    assert_eq!(code, 0, "stderr={err} out={out}");
    assert!(out.contains("doctor: ok"));
}

#[test]
fn cli_verify_rereads_package_digest_and_checks_api_with_explicit_optional_mode() {
    let registry = TestRegistry::start();
    let io = SharedIo(Rc::new(MemoryIo::default()));
    let wasm = pkg::component(b"release");
    let rebuilt = pkg::component(b"release-rebuilt");
    let meta = pkg::unsigned_manifest("demo", "1.0.0", &wasm);
    let good = registry.oci("cordis/demo:1.0.0");
    let stale = registry.oci("cordis/demo:stale-build");
    let client = OciClient::new(UreqTransport::new());
    for (uri, bytes) in [(&good, &wasm), (&stale, &rebuilt)] {
        client
            .push(
                &OciReference::parse(uri).unwrap(),
                &meta.runtime,
                &meta.package,
                bytes,
            )
            .unwrap();
    }
    let before = io.0.snapshot();
    let (code, out, err) = run_cli(&io, &["--allow-unsigned", "plugin", "verify", &good]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("signature unverified"));
    let (code, _, err) = run_cli(&io, &["--allow-unsigned", "plugin", "verify", &stale]);
    assert_eq!(code, 3, "{err}");
    assert!(err.contains("plugin.digest_mismatch"), "{err}");
    let (code, _, err) = run_cli(
        &io,
        &[
            "--host-api",
            "0.2.0",
            "--allow-unsigned",
            "plugin",
            "verify",
            &good,
        ],
    );
    assert_eq!(code, 3, "{err}");
    assert!(err.contains("plugin.api_incompatible"), "{err}");
    let (code, _, err) = run_cli(&io, &["plugin", "verify", &good]);
    assert_eq!(code, 2, "{err}");
    assert_eq!(io.0.snapshot(), before);
}
