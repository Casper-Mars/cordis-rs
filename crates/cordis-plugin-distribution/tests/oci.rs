//! OCI 分发链路与真实签名校验：真实回环 registry 往返、坏签名、篡改、网络失败、回滚不污染旧状态。

#[path = "support/mod.rs"]
mod support;

use std::net::TcpListener;
use std::path::PathBuf;
use std::rc::Rc;

use cordis_plugin_distribution::{
    flow::{pull_and_verify, pull_install, pull_upgrade},
    oci::OciClient,
    reference::OciReference,
    signature::{SignaturePolicy, TrustRoot},
    transport::UreqTransport,
};
use cordis_plugin_manager::{Digest, HostApiVersion, Store};
use support::memory_io::{MemoryIo, SharedIo};
use support::pkg;
use support::registry::TestRegistry;

const HOST_API: &str = "0.1.0";

fn store(io: Rc<MemoryIo>) -> Store {
    Store::new(
        PathBuf::from("/store"),
        Box::new(SharedIo(io)),
        HostApiVersion::parse(HOST_API).unwrap(),
    )
    .unwrap()
}

fn trust_root() -> TrustRoot {
    TrustRoot::from_json_str(&pkg::trust_root_json()).unwrap()
}

#[test]
fn reference_parsing() {
    let r = OciReference::parse("oci://127.0.0.1:5000/cordis/demo:1.0.0").unwrap();
    assert_eq!(r.registry, "127.0.0.1:5000");
    assert_eq!(r.repository, "cordis/demo");
    assert_eq!(r.tag.as_deref(), Some("1.0.0"));
    assert!(r.digest.is_none());
    // oci:// 默认 https；明文 http 只允许本地/隔离 registry。
    assert_eq!(r.scheme, "https");
    assert_eq!(r.base_url(), "https://127.0.0.1:5000");
    let plain = OciReference::parse("oci+http://127.0.0.1:5000/cordis/demo:1.0.0").unwrap();
    assert_eq!(plain.scheme, "http");
    assert_eq!(plain.base_url(), "http://127.0.0.1:5000");
    assert!(OciReference::parse("oci+http://ghcr.io/cordis/demo:1.0.0").is_err());
    assert!(cordis_plugin_distribution::reference::is_local_or_isolated(
        "localhost:5443"
    ));
    assert!(cordis_plugin_distribution::reference::is_local_or_isolated(
        "192.168.1.2:5000"
    ));
    assert!(!cordis_plugin_distribution::reference::is_local_or_isolated("ghcr.io"));
    assert!(!cordis_plugin_distribution::reference::is_local_or_isolated("8.8.8.8"));

    let d = "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    let pinned = OciReference::parse(&format!("oci://reg/repo@{d}")).unwrap();
    assert_eq!(pinned.digest.as_deref(), Some(d));
    assert_eq!(pinned.pull_reference().unwrap(), d);

    assert!(OciReference::parse("http://reg/repo:tag").is_err());
    assert!(OciReference::parse("oci://reg/../evil:tag").is_err());
    assert!(OciReference::parse("oci://reg/repo@md5:abc").is_err());
}

#[test]
fn push_pull_roundtrip_verify_and_install() {
    let registry = TestRegistry::start();
    let io = Rc::new(MemoryIo::default());
    let store = store(io.clone());
    let wasm = pkg::component(b"wasm-v1-bytes");
    let manifest = pkg::signed_manifest("demo", "1.0.0", &wasm);
    let reference = OciReference::parse(&registry.oci("cordis/demo:1.0.0")).unwrap();
    let client = OciClient::new(UreqTransport::new());

    let pushed_digest = client
        .push(&reference, &manifest.runtime, &manifest.package, &wasm)
        .unwrap();
    assert!(pushed_digest.starts_with("sha256:"));
    // 真实往返：registry 里确实存了 wasm 层 blob。
    assert_eq!(
        registry.blob(Digest::of_bytes(&wasm).as_str()).unwrap(),
        wasm
    );

    let outcome = pull_install(
        &client,
        &reference,
        &trust_root(),
        SignaturePolicy::Required,
        &store,
        None,
    )
    .expect("签名有效的 OCI 包应安装成功");
    assert!(outcome.signature_verified);
    assert_eq!(outcome.signed_by.as_deref(), Some(pkg::TEST_KEY_ID));
    assert!(outcome.inactive);
    assert!(!outcome.signature_unverified);
    assert_eq!(io.get("/store/demo/1.0.0/plugin.wasm"), wasm);
    let lock = store.load_lockfile().unwrap();
    assert_eq!(lock.plugins["demo"].current.source, reference.original);
    assert!(lock.plugins["demo"].current.signature_verified);
    assert_eq!(
        lock.plugins["demo"].current.signed_by.as_deref(),
        Some(pkg::TEST_KEY_ID)
    );
    let info = store.inspect("demo").unwrap();
    assert!(info.signature_verified);
    assert!(!info.signature_unverified);
}

#[test]
fn unsigned_package_policy_required_vs_optional() {
    let registry = TestRegistry::start();
    let reference = OciReference::parse(&registry.oci("cordis/demo:1.0.0")).unwrap();
    let client = OciClient::new(UreqTransport::new());
    let wasm = pkg::component(b"wasm-unsigned");
    let manifest = pkg::unsigned_manifest("demo", "1.0.0", &wasm);
    client
        .push(&reference, &manifest.runtime, &manifest.package, &wasm)
        .unwrap();

    let err = pull_and_verify(
        &client,
        &reference,
        &trust_root(),
        SignaturePolicy::Required,
    )
    .expect_err("Required 策略下无签名必须拒绝");
    assert_eq!(err.code(), "plugin.signature_missing");

    let verified = pull_and_verify(
        &client,
        &reference,
        &trust_root(),
        SignaturePolicy::Optional,
    )
    .expect("Optional 策略允许未签名");
    assert!(!verified.signature.verified);
}

#[test]
fn bad_signature_rejected_and_preserves_old_state_and_grants() {
    let registry = TestRegistry::start();
    let io = Rc::new(MemoryIo::default());
    let store = store(io.clone());
    let trust_root = trust_root();
    let client = OciClient::new(UreqTransport::new());

    // v1 正常安装并写入授权记录。
    let wasm_v1 = pkg::component(b"wasm-v1");
    let m_v1 = pkg::signed_manifest("demo", "1.0.0", &wasm_v1);
    let r_v1 = OciReference::parse(&registry.oci("cordis/demo:1.0.0")).unwrap();
    client
        .push(&r_v1, &m_v1.runtime, &m_v1.package, &wasm_v1)
        .unwrap();
    pull_install(
        &client,
        &r_v1,
        &trust_root,
        SignaturePolicy::Required,
        &store,
        None,
    )
    .unwrap();
    store
        .record_grants("demo", vec!["logger".to_owned()])
        .unwrap();

    // v2：签名格式合法但签的是别的消息（坏签名）。
    let wasm_v2 = pkg::component(b"wasm-v2");
    let mut m_v2 = pkg::signed_manifest("demo", "2.0.0", &wasm_v2);
    // 把签名值里的首字节翻转，保持格式合法。
    let text = String::from_utf8(m_v2.package).unwrap();
    let (prefix, sig_part) = text.split_once("ed25519:").unwrap();
    let mut chars: Vec<char> = sig_part.chars().collect();
    let flip_idx = "cordis-test-key:".len();
    chars[flip_idx] = if chars[flip_idx] == '0' { '1' } else { '0' };
    m_v2.package =
        format!("{prefix}ed25519:{}", chars.into_iter().collect::<String>()).into_bytes();
    let r_v2 = OciReference::parse(&registry.oci("cordis/demo:2.0.0")).unwrap();
    client
        .push(&r_v2, &m_v2.runtime, &m_v2.package, &wasm_v2)
        .unwrap();

    let lock_before = io.get("/store/cordis.lock");
    let grants_before = io.get("/store/grants.json");
    let snapshot_before = io.snapshot();
    let err = pull_upgrade(
        &client,
        "demo",
        &r_v2,
        &trust_root,
        SignaturePolicy::Required,
        &store,
        None,
    )
    .expect_err("坏签名升级必须拒绝");
    assert_eq!(err.code(), "plugin.signature_invalid");
    assert_eq!(err.exit_code(), 3);
    assert_eq!(io.get("/store/cordis.lock"), lock_before);
    assert_eq!(io.get("/store/grants.json"), grants_before);
    assert_eq!(io.snapshot(), snapshot_before);
    assert_eq!(io.get("/store/demo/1.0.0/plugin.wasm"), wasm_v1);
    assert!(!io.exists_path("/store/demo/2.0.0"));
}

#[test]
fn unknown_key_and_tampered_manifest_rejected() {
    let registry = TestRegistry::start();
    let io = Rc::new(MemoryIo::default());
    let store = store(io.clone());
    let trust_root = trust_root();
    let client = OciClient::new(UreqTransport::new());

    // 未知 key id：签名由不在信任根里的 key 签名。
    let wasm = pkg::component(b"wasm");
    let unsigned = pkg::unsigned_manifest("demo", "1.0.0", &wasm);
    let signed_other = pkg::sign_manifest(&unsigned, "not-in-trust-root");
    let r = OciReference::parse(&registry.oci("cordis/demo:1.0.0")).unwrap();
    client
        .push(&r, &signed_other.runtime, &signed_other.package, &wasm)
        .unwrap();
    let err = pull_install(
        &client,
        &r,
        &trust_root,
        SignaturePolicy::Required,
        &store,
        None,
    )
    .expect_err("未知 key 必须拒绝");
    assert_eq!(err.code(), "plugin.signature_unknown_key");

    // 篡改 manifest 语义字段（digest 改动使被签名消息变化）→ 签名失效。
    let wasm2 = pkg::component(b"wasm-2");
    let good = pkg::signed_manifest("demo", "1.0.0", &wasm2);
    let runtime = String::from_utf8(good.runtime)
        .unwrap()
        .replace("version: 1.0.0", "version: 9.9.9");
    let sidecar = String::from_utf8(good.package)
        .unwrap()
        .replace("version: 1.0.0", "version: 9.9.9");
    let r2 = OciReference::parse(&registry.oci("cordis/demo:1.0.0-tampered")).unwrap();
    client
        .push(&r2, runtime.as_bytes(), sidecar.as_bytes(), &wasm2)
        .unwrap();
    let err = pull_and_verify(&client, &r2, &trust_root, SignaturePolicy::Required)
        .expect_err("manifest 被改后签名必须失效");
    assert_eq!(err.code(), "plugin.signature_invalid");
    assert!(!io.exists_path("/store/demo"));
}

#[test]
fn tampered_blob_rejected_without_touching_store() {
    let registry = TestRegistry::start();
    let io = Rc::new(MemoryIo::default());
    let store = store(io.clone());
    let wasm = pkg::component(b"wasm-v1");
    let manifest = pkg::signed_manifest("demo", "1.0.0", &wasm);
    let r = OciReference::parse(&registry.oci("cordis/demo:1.0.0")).unwrap();
    let client = OciClient::new(UreqTransport::new());
    client
        .push(&r, &manifest.runtime, &manifest.package, &wasm)
        .unwrap();

    registry.tamper_blob(Digest::of_bytes(&wasm).as_str());
    let before = io.snapshot();
    let err = pull_install(
        &client,
        &r,
        &trust_root(),
        SignaturePolicy::Required,
        &store,
        None,
    )
    .expect_err("blob 被篡改必须拒绝");
    assert_eq!(err.code(), "plugin.oci_digest_mismatch");
    assert_eq!(io.snapshot(), before);

    // manifest 层 blob 被篡改同样被 digest 校验拦下。
    registry.clear_tamper();
    registry.tamper_blob(Digest::of_bytes(&manifest.runtime).as_str());
    let err = pull_and_verify(&client, &r, &trust_root(), SignaturePolicy::Required)
        .expect_err("manifest 层 blob 被篡改必须拒绝");
    assert_eq!(err.code(), "plugin.oci_digest_mismatch");
}

#[test]
fn network_failure_and_http_errors_report_pull_failed() {
    // 拿一个空闲端口后关闭监听，模拟 registry 不可达。
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_addr = listener.local_addr().unwrap().to_string();
    drop(listener);
    let r = OciReference::parse(&format!("oci://{dead_addr}/cordis/demo:1.0.0")).unwrap();
    let client = OciClient::new(UreqTransport::new());
    let err = client.pull(&r).expect_err("不可达 registry 应失败");
    assert_eq!(err.code(), "plugin.oci_pull_failed");
    assert_eq!(err.exit_code(), 4);

    // registry 返回 500/404 也归 pull_failed。
    let registry = TestRegistry::start();
    let r2 = OciReference::parse(&registry.oci("cordis/missing:1.0.0")).unwrap();
    let err = client.pull(&r2).expect_err("缺失 manifest 应 404");
    assert_eq!(err.code(), "plugin.oci_pull_failed");
    registry.force_status(500);
    let err = client.pull(&r2).expect_err("500 应失败");
    assert_eq!(err.code(), "plugin.oci_pull_failed");
    assert_eq!(err.exit_code(), 4);
}
