#![cfg(feature = "wasm")]

//! 第三阶段真实 Wasm 运行时接入用例：使用仓内预编译 .wasm 夹具（不依赖 wasm32-wasip2 target）。

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use cordis_plugin_host::{install_local, HostSession, CONTRACT_VERSION};

#[path = "../../cordis-plugin-distribution/tests/support/pkg.rs"]
mod signing_fixture;

static SEQ: AtomicU64 = AtomicU64::new(1);

struct TempStore {
    path: PathBuf,
}

impl TempStore {
    fn new(label: &str) -> Self {
        let seq = SEQ.fetch_add(1, Ordering::SeqCst);
        let base = std::env::var_os("CORDIS_HOST_TEST_TMP")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let base = base.canonicalize().expect("existing temporary directory");
        let path = base.join(format!("cordis-host-{}-{label}-{seq}", std::process::id()));
        std::fs::create_dir(&path).expect("create private test store");
        Self { path }
    }
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../cordis-wasm/tests/fixtures")
        .join(name)
}

fn package_variant(dst_label: &str, fixture_name: &str, manifest: &str) -> (PathBuf, TempStore) {
    let store = TempStore::new(dst_label);
    let src = store.path.join("src");
    std::fs::create_dir_all(&src).unwrap();
    let src_fixture = fixture(fixture_name);
    let entry = std::fs::read_dir(&src_fixture)
        .unwrap()
        .filter_map(|e| e.ok())
        .find(|e| e.path().extension().and_then(|x| x.to_str()) == Some("wasm"))
        .expect("fixture wasm")
        .path();
    let wasm_name = entry.file_name().unwrap().to_string_lossy().to_string();
    std::fs::copy(&entry, src.join(&wasm_name)).unwrap();
    std::fs::write(src.join("manifest.yaml"), manifest).unwrap();
    let bytes = std::fs::read(src.join(&wasm_name)).unwrap();
    let digest = cordis_plugin_manager::Digest::of_bytes(&bytes);
    let version = manifest
        .lines()
        .find_map(|l| l.strip_prefix("version:").map(str::trim))
        .unwrap_or("0.1.0");
    let name = manifest
        .lines()
        .find_map(|l| l.strip_prefix("name:").map(str::trim))
        .unwrap_or("demo");
    std::fs::write(
        src.join("cordis-package.yaml"),
        format!(
            "name: {name}
version: {version}
digest: {}
",
            digest.as_str()
        ),
    )
    .unwrap();
    (src, store)
}

#[test]
fn activation_requires_grants_and_tracks_real_instances() {
    let store = TempStore::new("hello");
    let pkg = install_local(&store.path, CONTRACT_VERSION, &fixture("hello")).unwrap();
    assert_eq!(pkg.name, "hello");
    assert!(!pkg.enabled);

    let mut session = HostSession::new(&store.path, CONTRACT_VERSION, None).unwrap();
    // 默认为未确认（grant_required），未激活。
    let err = session.activate("hello").expect_err("未授权必须拒绝激活");
    assert_eq!(err.code, "plugin.grant_required");
    assert_eq!(err.exit, 3);
    assert_eq!(session.active_instance_count(), 0);
    // 仅授予 log 仍缺 effect → 仍拒绝。
    session.store().grant("hello", &["log".to_owned()]).unwrap();
    let err = session.activate("hello").expect_err("缺 effect 仍须拒绝");
    assert_eq!(err.code, "plugin.grant_required");
    assert_eq!(session.active_instance_count(), 0);

    // 显式授权全集后真实激活：账本出现 Active 实例。
    session
        .store()
        .grant("hello", &["log".to_owned(), "effect".to_owned()])
        .unwrap();
    let report = session.activate("hello").unwrap();
    assert!(report.active);
    assert_eq!(report.version, "0.1.0");
    assert_eq!(report.phase, "Active");
    assert_eq!(report.instance_phase, "Active");
    assert_eq!(session.active_instance_count(), 1);

    // 停用：真实 dispose，账本无 Active 实例。
    let remaining = session.deactivate("hello").unwrap();
    assert_eq!(remaining, 0);
    assert_eq!(session.active_instance_count(), 0);

    let shutdown = session.shutdown().unwrap();
    assert_eq!(shutdown.active_instances, 0);
    assert_eq!(shutdown.event_hooks, 0);
    assert_eq!(shutdown.timer_pending, 0);
    assert_eq!(shutdown.wasm_service, 0);
    assert_eq!(shutdown.root_effects, 0);
}

#[test]
fn enable_sets_intent_only_after_real_activation_and_disable_stops_it() {
    let store = TempStore::new("enable");
    install_local(&store.path, CONTRACT_VERSION, &fixture("hello")).unwrap();
    let mut session = HostSession::new(&store.path, CONTRACT_VERSION, None).unwrap();
    // 未授权 enable 失败且不写 enabled。
    let err = session.enable("hello").expect_err("未授权 enable 必须失败");
    assert_eq!(err.code, "plugin.grant_required");
    assert!(!session.store().inspect("hello").unwrap().enabled);
    assert_eq!(session.active_instance_count(), 0);

    session
        .store()
        .grant("hello", &["log".to_owned(), "effect".to_owned()])
        .unwrap();
    let report = session.enable("hello").unwrap();
    assert!(report.active);
    assert!(session.store().inspect("hello").unwrap().enabled);
    assert_eq!(session.active_instance_count(), 1);

    // disable：真实停用 + 清意图。
    let remaining = session.disable("hello").unwrap();
    assert_eq!(remaining, 0);
    assert!(!session.store().inspect("hello").unwrap().enabled);
    assert_eq!(session.active_instance_count(), 0);
    let shutdown = session.shutdown().unwrap();
    assert_eq!(shutdown.active_instances, 0);
}

#[test]
fn failing_guest_never_becomes_enabled_or_active() {
    let store = TempStore::new("fail-configure");
    install_local(&store.path, CONTRACT_VERSION, &fixture("fail-configure")).unwrap();
    let mut session = HostSession::new(&store.path, CONTRACT_VERSION, None).unwrap();
    session
        .store()
        .grant("fail-configure", &["log".to_owned()])
        .unwrap();
    let err = session
        .enable("fail-configure")
        .expect_err("configure 失败必须拒绝");
    assert_eq!(err.code, "plugin.activate_failed");
    assert!(!session.store().inspect("fail-configure").unwrap().enabled);
    assert_eq!(session.active_instance_count(), 0);
    let shutdown = session.shutdown().unwrap();
    assert_eq!(shutdown.active_instances, 0);
}

#[test]
fn upgrade_runtime_failure_keeps_old_instance_and_lock() {
    let store = TempStore::new("hotswap");
    install_local(&store.path, CONTRACT_VERSION, &fixture("greeter-provider")).unwrap();
    let mut session = HostSession::new(&store.path, CONTRACT_VERSION, None).unwrap();
    session
        .store()
        .grant("greeter-provider", &["log".to_owned()])
        .unwrap();
    let first = session.enable("greeter-provider").unwrap();
    assert!(first.active);
    assert_eq!(first.version, "0.1.0");

    // 0.1.0 → 0.2.0 热换成功。
    let up = session
        .upgrade("greeter-provider", &fixture("reload-provider"))
        .unwrap();
    assert!(up.runtime_active);
    assert_eq!(up.version, "0.2.0");
    let report = session.active_for("greeter-provider").unwrap();
    assert_eq!(report.version, "0.2.0");
    assert_eq!(
        session
            .store()
            .inspect("greeter-provider")
            .unwrap()
            .current
            .version,
        "0.2.0"
    );
    assert!(session
        .instance_summaries()
        .iter()
        .any(|(n, v, p)| n == "greeter-provider" && v == "0.2.0" && p == "Active"));

    let original_lock = std::fs::read(store.path.join("cordis.lock")).unwrap();
    let grants_before = std::fs::read(store.path.join("grants.json")).unwrap();
    // 0.2.0 → 0.3.0（start trap）失败：当前和 previous 保持原状，旧实例继续服务。
    let err = session
        .upgrade("greeter-provider", &fixture("reload-trap"))
        .expect_err("trap 版本必须失败");
    assert!(err.exit == 3);
    let lock_after = session.store().inspect("greeter-provider").unwrap();
    assert_eq!(lock_after.current.version, "0.2.0");
    assert_eq!(lock_after.previous.unwrap().version, "0.1.0");
    assert_eq!(
        std::fs::read(store.path.join("cordis.lock")).unwrap(),
        original_lock
    );
    assert_eq!(
        std::fs::read(store.path.join("grants.json")).unwrap(),
        grants_before
    );
    assert!(!store.path.join("greeter-provider/0.3.0").exists());
    assert!(store.path.join("greeter-provider/0.1.0").is_dir());
    let report = session.active_for("greeter-provider").unwrap();
    assert!(report.active);
    assert_eq!(report.version, "0.2.0");
    assert_eq!(solitary_active(&session, "greeter-provider"), 1);
    assert!(session
        .instance_summaries()
        .iter()
        .any(|(n, v, p)| n == "greeter-provider" && v == "0.2.0" && p == "Active"));

    let shutdown = session.shutdown().unwrap();
    assert_eq!(shutdown.active_instances, 0);
}

#[test]
fn rollback_hot_swaps_back_to_previous_version() {
    let store = TempStore::new("rollback");
    install_local(&store.path, CONTRACT_VERSION, &fixture("greeter-provider")).unwrap();
    let mut session = HostSession::new(&store.path, CONTRACT_VERSION, None).unwrap();
    session
        .store()
        .grant("greeter-provider", &["log".to_owned()])
        .unwrap();
    let first = session.enable("greeter-provider").unwrap();
    assert_eq!(first.version, "0.1.0");
    let up = session
        .upgrade("greeter-provider", &fixture("reload-provider"))
        .unwrap();
    assert!(up.runtime_active);
    assert_eq!(up.version, "0.2.0");
    let rb = session.rollback("greeter-provider").unwrap();
    assert!(rb.runtime_active);
    assert_eq!(rb.version, "0.1.0");
    assert_eq!(
        session
            .store()
            .inspect("greeter-provider")
            .unwrap()
            .current
            .version,
        "0.1.0"
    );
    assert_eq!(solitary_active(&session, "greeter-provider"), 1);
    assert!(session
        .instance_summaries()
        .iter()
        .any(|(n, v, p)| n == "greeter-provider" && v == "0.1.0" && p == "Active"));
    let shutdown = session.shutdown().unwrap();
    assert_eq!(shutdown.active_instances, 0);
}

fn solitary_active(session: &HostSession, name: &str) -> usize {
    session
        .instance_summaries()
        .into_iter()
        .filter(|(n, _, p)| n == name && p == "Active")
        .count()
}

#[test]
fn upgrade_new_capability_is_fail_closed_until_granted() {
    let fixture_dir = fixture("hello");
    let wasm = std::fs::read(fixture_dir.join("hello.wasm")).unwrap();
    assert!(!wasm.is_empty());
    let manifest_v2 = "manifest: 1\nname: hello\nversion: 0.2.0\nruntime: wasm-component\napi: \">=0.1.0 <0.2.0\"\nentry: hello.wasm\nsubscribe: []\nemit: []\ncapabilities: [log, effect, timer]\n";
    let (src, _src_store) = package_variant("hello-v2", "hello", manifest_v2);

    let store = TempStore::new("failclosed");
    install_local(&store.path, CONTRACT_VERSION, &fixture_dir).unwrap();
    let mut session = HostSession::new(&store.path, CONTRACT_VERSION, None).unwrap();
    session
        .store()
        .grant("hello", &["log".to_owned(), "effect".to_owned()])
        .unwrap();
    session.enable("hello").unwrap();
    assert_eq!(solitary_active(&session, "hello"), 1);

    // 新增 timer 未授权：upgrade fail-closed，不切指针、不打扰旧实例。
    let err = session
        .upgrade("hello", &src)
        .expect_err("新增能力未授权必须 fail-closed");
    assert_eq!(err.code, "plugin.grant_required");
    assert_eq!(err.exit, 3);
    assert_eq!(
        session.store().inspect("hello").unwrap().current.version,
        "0.1.0"
    );
    assert_eq!(session.active_for("hello").unwrap().version, "0.1.0");
    assert_eq!(solitary_active(&session, "hello"), 1);

    // 显式 grant 新增能力（canonical 词可预授权）后重试 upgrade 成功。
    session
        .store()
        .grant("hello", &["timer".to_owned()])
        .unwrap();
    let up = session.upgrade("hello", &src).unwrap();
    assert!(up.runtime_active);
    assert_eq!(up.version, "0.2.0");
    assert_eq!(
        session.store().inspect("hello").unwrap().current.version,
        "0.2.0"
    );
    assert_eq!(solitary_active(&session, "hello"), 1);
    let shutdown = session.shutdown().unwrap();
    assert_eq!(shutdown.active_instances, 0);
}

#[test]
fn remove_stops_instance_and_clears_lock_and_grants() {
    let store = TempStore::new("remove");
    install_local(&store.path, CONTRACT_VERSION, &fixture("hello")).unwrap();
    let mut session = HostSession::new(&store.path, CONTRACT_VERSION, None).unwrap();
    session
        .store()
        .grant("hello", &["log".to_owned(), "effect".to_owned()])
        .unwrap();
    session.enable("hello").unwrap();
    assert_eq!(session.active_instance_count(), 1);

    let cleanup = session.remove("hello").unwrap();
    assert_eq!(cleanup.active_instances, 0);
    assert_eq!(solitary_active(&session, "hello"), 0);
    assert!(session.store().inspect("hello").is_err());
    let grants = session.store().load_grants().unwrap();
    assert!(grants.granted_for("hello").is_empty());
    assert!(!session.store().root().join("hello").exists());
    let shutdown = session.shutdown().unwrap();
    assert_eq!(shutdown.active_instances, 0);
}

#[test]
fn unsupported_capabilities_are_rejected_at_runtime_gate() {
    // M4 v1.1 闭集能力词：非闭集能力词（含旧 services/net/fs 模型）在运行时 manifest 解析即拒收。
    let bad_manifest = "manifest: 1
name: hello
version: 0.1.0
runtime: wasm-component
api: \">=0.1.0 <0.2.0\"
entry: hello.wasm
subscribe: []
emit: []
capabilities: [log, wasi]
";
    let (src, _src_store) = package_variant("badcap", "hello", bad_manifest);
    let err = install_local(&TempStore::new("badcap-store").path, CONTRACT_VERSION, &src)
        .expect_err("非闭集能力必须拒绝");
    assert_eq!(err.code, "plugin.manifest_invalid");
}

#[allow(dead_code)]
fn _sink_type_check(_sink: Option<Rc<dyn cordis_core::LogSink>>) {}

#[test]
fn activate_refuses_tampered_store_bytes_and_manifest() {
    let store = TempStore::new("tamper");
    install_local(&store.path, CONTRACT_VERSION, &fixture("hello")).unwrap();
    let wasm_path = store.path.join("hello/0.1.0/hello.wasm");
    let mut wasm = std::fs::read(&wasm_path).unwrap();
    wasm.extend_from_slice(b"tampered");
    std::fs::write(&wasm_path, &wasm).unwrap();
    let mut session = HostSession::new(&store.path, CONTRACT_VERSION, None).unwrap();
    session
        .store()
        .grant("hello", &["log".to_owned(), "effect".to_owned()])
        .unwrap();
    let err = session.activate("hello").expect_err("篡改产物必须拒绝激活");
    assert_eq!(err.code, "plugin.digest_mismatch");
    assert_eq!(session.active_instance_count(), 0);
    let _ = std::fs::remove_file(&wasm_path);
    std::fs::write(&wasm_path, &wasm[..wasm.len() - 8]).unwrap();
    let manifest_path = store.path.join("hello/0.1.0/manifest.yaml");
    let manifest = std::fs::read_to_string(&manifest_path)
        .unwrap()
        .replace("[log, effect]", "[log, effect, timer]");
    std::fs::write(&manifest_path, manifest).unwrap();
    let err = session
        .activate("hello")
        .expect_err("篡改 manifest 必须拒绝激活");
    assert_eq!(err.code, "plugin.manifest_invalid");
    assert_eq!(session.active_instance_count(), 0);
    let shutdown = session.shutdown().unwrap();
    assert_eq!(shutdown.active_instances, 0);
}

#[test]
fn rollback_after_revocation_refuses_ungranted_version() {
    let store = TempStore::new("revoke");
    install_local(&store.path, CONTRACT_VERSION, &fixture("greeter-provider")).unwrap();
    let mut session = HostSession::new(&store.path, CONTRACT_VERSION, None).unwrap();
    session
        .store()
        .grant("greeter-provider", &["log".to_owned()])
        .unwrap();
    session.enable("greeter-provider").unwrap();
    session
        .upgrade("greeter-provider", &fixture("reload-provider"))
        .unwrap();
    session
        .store()
        .revoke("greeter-provider", &["log".to_owned()])
        .unwrap();
    let err = session
        .rollback("greeter-provider")
        .expect_err("撤销后回滚必须拒绝");
    assert_eq!(err.code, "plugin.grant_required");
    assert_eq!(
        session
            .store()
            .inspect("greeter-provider")
            .unwrap()
            .current
            .version,
        "0.2.0"
    );
    assert_eq!(solitary_active(&session, "greeter-provider"), 1);
    let shutdown = session.shutdown().unwrap();
    assert_eq!(shutdown.active_instances, 0);
}

#[test]
fn hotswap_failure_reports_restore_state_without_swallowing() {
    let store = TempStore::new("inject");
    install_local(&store.path, CONTRACT_VERSION, &fixture("greeter-provider")).unwrap();
    let mut session = HostSession::new(&store.path, CONTRACT_VERSION, None).unwrap();
    session
        .store()
        .grant("greeter-provider", &["log".to_owned()])
        .unwrap();
    session.enable("greeter-provider").unwrap();
    session.inject_next_read_failure();
    let err = session
        .upgrade("greeter-provider", &fixture("reload-provider"))
        .expect_err("注入失败必须报错");
    assert!(
        err.message.contains("lock_committed=false"),
        "err={}",
        err.message
    );
    assert!(
        err.message.contains("runtime_files_restored=true"),
        "err={}",
        err.message
    );
    assert_eq!(
        session
            .store()
            .inspect("greeter-provider")
            .unwrap()
            .current
            .version,
        "0.1.0"
    );
    assert_eq!(solitary_active(&session, "greeter-provider"), 1);
    let shutdown = session.shutdown().unwrap();
    assert_eq!(shutdown.active_instances, 0);
}

#[test]
fn revalidation_after_revocation_releases_previous_instance() {
    let store = TempStore::new("cached-revoke");
    install_local(&store.path, CONTRACT_VERSION, &fixture("timer-guest")).unwrap();
    let mut session = HostSession::new(&store.path, CONTRACT_VERSION, None).unwrap();
    session
        .store()
        .grant("timer-guest", &["log".to_owned(), "timer".to_owned()])
        .unwrap();
    let baseline_hooks = session.live_resources().event_hooks;
    let first = session.enable("timer-guest").unwrap();
    assert!(first.active);
    assert_eq!(session.live_resources().stores, 1);
    assert!(session.live_resources().timer_pending > 0);
    session
        .store()
        .revoke("timer-guest", &["timer".to_owned()])
        .unwrap();
    let error = session
        .activate("timer-guest")
        .expect_err("revoked capability");
    assert_eq!(error.code, "plugin.grant_required");
    assert_eq!(session.active_instance_count(), 0);
    assert!(session.active_for("timer-guest").is_none());
    assert_eq!(session.live_resources().stores, 0);
    assert_eq!(session.live_resources().timer_pending, 0);
    assert_eq!(session.live_resources().event_hooks, baseline_hooks);
    assert!(session
        .instance_summaries()
        .iter()
        .any(|(name, _, phase)| name == "timer-guest" && phase == "Disposed"));
    let shutdown = session.shutdown().unwrap();
    assert_eq!(shutdown.timer_pending, 0);
    assert_eq!(shutdown.event_hooks, 0);
}

#[test]
fn rollback_read_failure_preserves_previous_and_current_records() {
    let store = TempStore::new("rollback-read");
    install_local(&store.path, CONTRACT_VERSION, &fixture("greeter-provider")).unwrap();
    let mut session = HostSession::new(&store.path, CONTRACT_VERSION, None).unwrap();
    session
        .store()
        .grant("greeter-provider", &["log".to_owned()])
        .unwrap();
    session.enable("greeter-provider").unwrap();
    session
        .upgrade("greeter-provider", &fixture("reload-provider"))
        .unwrap();
    let expected = session.store().load_lockfile().unwrap();
    let grants = session.store().load_grants().unwrap();
    let active = session.active_for("greeter-provider").unwrap();
    session.inject_next_read_failure();
    let error = session
        .rollback("greeter-provider")
        .expect_err("resolver read must fail");
    assert!(error.message.contains("injected read failure"), "{error}");
    assert_eq!(session.store().load_lockfile().unwrap(), expected);
    assert_eq!(session.store().load_grants().unwrap(), grants);
    assert_eq!(session.active_for("greeter-provider").unwrap(), active);
    assert_eq!(solitary_active(&session, "greeter-provider"), 1);
    session.shutdown().unwrap();
}

#[test]
fn cli_default_host_apis_are_aligned_with_contract_version() {
    assert_eq!(
        cordis_plugin_manager::cli::DEFAULT_HOST_API,
        cordis_plugin_distribution::cli::DEFAULT_HOST_API
    );
    assert_eq!(
        cordis_plugin_manager::cli::DEFAULT_HOST_API,
        CONTRACT_VERSION
    );
    assert_eq!(
        cordis_plugin_distribution::cli::DEFAULT_HOST_API,
        CONTRACT_VERSION
    );
}

#[test]
fn one_click_add_grant_enable_roundtrip_on_real_registry() {
    // 环境门控：需要 DevOps 本地 zot（start-registry.sh 已跑）。
    let Some(tls) = std::env::var_os("CORDIS_TEST_REGISTRY_TLS") else {
        eprintln!("skip: CORDIS_TEST_REGISTRY_TLS 未设置");
        return;
    };
    let Some(ca_path_os) = std::env::var_os("CORDIS_TEST_CA") else {
        eprintln!("skip: CORDIS_TEST_CA 未设置");
        return;
    };
    use cordis_plugin_distribution::oci::OciClient;
    use cordis_plugin_distribution::reference::OciReference;
    use cordis_plugin_distribution::transport::UreqTransport;

    let tls = tls.to_string_lossy().to_string();
    let ca_path = std::path::PathBuf::from(ca_path_os);
    let ca_pem = std::fs::read_to_string(&ca_path).unwrap();
    let dir = fixture("hello");
    let (runtime, package, wasm) = cordis_plugin_host::read_package_dir(&dir).unwrap();
    let oci_base = tls.replacen("https://", "oci://", 1);
    let repo = format!("{oci_base}/cordis/dot-add-{}", std::process::id());
    let reference = OciReference::parse(&format!("{repo}:0.1.0")).unwrap();
    let client = OciClient::new(UreqTransport::with_ca_pem(&ca_pem));
    client
        .push(&reference, &runtime, &package, &wasm)
        .expect("push 到本地隔离 registry 应成功");

    let digest = cordis_plugin_manager::Digest::of_bytes(&wasm);
    let index = format!(
        r#"{{"schema_version":1,"plugins":[{{"name":"hello","description":"oneclick","keywords":[],
        "versions":[{{"version":"0.1.0","oci":"{repo}:0.1.0","digest":"{}","api":">=0.1.0 <0.2.0","capabilities":{{"services":["log","effect"]}}}}]}}]}}"#,
        digest.as_str()
    );
    let store = TempStore::new("oneclick");
    let index_path = store.path.join("index.json");
    std::fs::write(&index_path, index).unwrap();

    // 未授权：保留已装包，NeedsGrant（不伪造 active）。
    let outcome = cordis_plugin_host::add_from_index_and_enable(
        &store.path,
        CONTRACT_VERSION,
        &index_path,
        "hello@0.1.0",
        None,
        Some(&ca_path),
        true,
    )
    .unwrap();
    let cordis_plugin_host::AddOutcome::NeedsGrant { missing, .. } = outcome else {
        panic!("未授权时必须 NeedsGrant");
    };
    assert_eq!(missing, ["log", "effect"], "missing={missing:?}");
    assert!(store.path.join("hello/0.1.0/hello.wasm").exists());

    // 授权后重复 add（同版本冲突路径）→ 真实启用（grant 走已开 session 的 store）。
    let session = HostSession::new(&store.path, CONTRACT_VERSION, None).unwrap();
    session
        .store()
        .grant("hello", &["log".to_owned(), "effect".to_owned()])
        .unwrap();
    let outcome = cordis_plugin_host::add_from_index_and_enable(
        &store.path,
        CONTRACT_VERSION,
        &index_path,
        "hello@0.1.0",
        None,
        Some(&ca_path),
        true,
    )
    .unwrap();
    let cordis_plugin_host::AddOutcome::EnabledWithSession { report, .. } = outcome else {
        panic!("授权后必须 EnabledWithSession");
    };
    assert!(report.active);
    assert_eq!(report.version, "0.1.0");
    let shutdown = session.shutdown().unwrap();
    assert_eq!(shutdown.active_instances, 0);
}

#[test]
fn cli_one_click_name_at_ver_roundtrip() {
    // CLI 级：cordis plugin add hello@0.1.0 --index 全链路（NeedsGrant exit 3 → grant → exit 0 active）。
    let Some(tls) = std::env::var_os("CORDIS_TEST_REGISTRY_TLS") else {
        eprintln!("skip: CORDIS_TEST_REGISTRY_TLS 未设置");
        return;
    };
    let Some(ca_path_os) = std::env::var_os("CORDIS_TEST_CA") else {
        eprintln!("skip: CORDIS_TEST_CA 未设置");
        return;
    };
    use cordis_plugin_distribution::oci::OciClient;
    use cordis_plugin_distribution::reference::OciReference;
    use cordis_plugin_distribution::transport::UreqTransport;

    let tls = tls.to_string_lossy().to_string();
    let ca_path = std::path::PathBuf::from(ca_path_os);
    let ca_pem = std::fs::read_to_string(&ca_path).unwrap();
    let (runtime, package, wasm) = cordis_plugin_host::read_package_dir(&fixture("hello")).unwrap();
    let oci_base = tls.replacen("https://", "oci://", 1);
    let repo = format!("{oci_base}/cordis/dot-cli-{}", std::process::id());
    let reference = OciReference::parse(&format!("{repo}:0.1.0")).unwrap();
    let client = OciClient::new(UreqTransport::with_ca_pem(&ca_pem));
    client.push(&reference, &runtime, &package, &wasm).unwrap();
    let digest = cordis_plugin_manager::Digest::of_bytes(&wasm);
    let index = format!(
        r#"{{"schema_version":1,"plugins":[{{"name":"hello","description":"cli","keywords":[],
        "versions":[{{"version":"0.1.0","oci":"{repo}:0.1.0","digest":"{}","api":">=0.1.0 <0.2.0","capabilities":{{"services":["log","effect"]}}}}]}}]}}"#,
        digest.as_str()
    );
    let store = TempStore::new("oneclick-cli");
    let index_path = store.path.join("index.json");
    std::fs::write(&index_path, index).unwrap();

    let bin = std::path::PathBuf::from(env!("CARGO_BIN_EXE_rscordis"));
    let run = |args: &[&str]| {
        let out = std::process::Command::new(&bin)
            .args(args)
            .output()
            .expect("run cordis");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )
    };
    let store_arg = store.path.to_string_lossy().to_string();
    let index_arg = index_path.to_string_lossy().to_string();
    let ca_arg = ca_path.to_string_lossy().to_string();

    // 未授权：exit 3 plugin.grant_required，已装包保留，不伪造 active。
    let (code, _, err) = run(&[
        "--store",
        &store_arg,
        "--allow-unsigned",
        "--registry-ca",
        &ca_arg,
        "plugin",
        "add",
        "hello@0.1.0",
        "--index",
        &index_arg,
    ]);
    assert_eq!(code, 3, "stderr={err}");
    assert!(err.contains("plugin.grant_required"), "err={err}");
    assert!(err.contains("enabled: false (intent)"), "err={err}");
    assert!(
        err.contains("inactive: not started in this host session"),
        "err={err}"
    );
    assert!(store.path.join("hello/0.1.0/hello.wasm").exists());

    // 授权后重复 add：exit 0，真实启用。
    let (code, _, err) = run(&[
        "--store", &store_arg, "plugin", "grant", "hello", "log", "effect",
    ]);
    assert_eq!(code, 0, "stderr={err}");
    let (code, out, err) = run(&[
        "--store",
        &store_arg,
        "--allow-unsigned",
        "--registry-ca",
        &ca_arg,
        "plugin",
        "add",
        "hello@0.1.0",
        "--index",
        &index_arg,
    ]);
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("runtime: active instance="), "out={out}");
    assert!(out.contains("phase=Active"), "out={out}");

    let lock_before = std::fs::read(store.path.join("cordis.lock")).unwrap();
    let grants_before = std::fs::read(store.path.join("grants.json")).unwrap();
    let mut ordinary_repack = runtime.clone();
    ordinary_repack.extend_from_slice(b"\n# updated source comment\n");
    let repack = OciReference::parse(&format!("{repo}:review-copy")).unwrap();
    client
        .push(&repack, &ordinary_repack, &package, &wasm)
        .unwrap();
    let index_for = |name: &str, version: &str, tag: &str| {
        serde_json::json!({"schema_version":1,"plugins":[{"name":name,"versions":[{
            "version":version,"oci":format!("{repo}:{tag}"),"digest":digest.as_str(),"api":">=0.1.0 <0.2.0"
        }]}]}).to_string()
    };
    std::fs::write(&index_path, index_for("hello", "0.1.0", "review-copy")).unwrap();
    let (code, out, error) = run(&[
        "--store",
        &store_arg,
        "--allow-unsigned",
        "--registry-ca",
        &ca_arg,
        "plugin",
        "add",
        "hello@0.1.0",
        "--index",
        &index_arg,
    ]);
    assert_eq!(code, 3, "stdout={out} stderr={error}");
    assert!(error.contains("plugin.index_digest_mismatch"), "{error}");
    assert_eq!(
        std::fs::read(store.path.join("cordis.lock")).unwrap(),
        lock_before
    );
    assert_eq!(
        std::fs::read(store.path.join("grants.json")).unwrap(),
        grants_before
    );

    let next_runtime = String::from_utf8(runtime)
        .unwrap()
        .replace("version: 0.1.0", "version: 0.2.0");
    let next_sidecar = String::from_utf8(package)
        .unwrap()
        .replace("version: 0.1.0", "version: 0.2.0");
    let target = OciReference::parse(&format!("{repo}:0.2.0")).unwrap();
    client
        .push(
            &target,
            next_runtime.as_bytes(),
            next_sidecar.as_bytes(),
            &wasm,
        )
        .unwrap();
    std::fs::write(&index_path, index_for("hello", "0.2.0", "0.2.0")).unwrap();
    let (code, out, error) = run(&[
        "--store",
        &store_arg,
        "--allow-unsigned",
        "--registry-ca",
        &ca_arg,
        "plugin",
        "upgrade",
        "hello@0.2.0",
        "--index",
        &index_arg,
    ]);
    assert_eq!(code, 0, "stdout={out} stderr={error}");
    assert!(
        out.contains("version: 0.2.0") && out.contains("hot-swapped"),
        "{out}"
    );
    assert!(out.contains("active_instances=0 live_stores=0"), "{out}");
    assert_eq!(
        std::fs::read(store.path.join("grants.json")).unwrap(),
        grants_before
    );

    let (code, out, error) = run(&["--store", &store_arg, "plugin", "rollback", "hello"]);
    assert_eq!(code, 0, "stdout={out} stderr={error}");
    assert!(
        out.contains("version: 0.1.0") && out.contains("runtime: active (rolled back)"),
        "{out}"
    );
    let (code, out, error) = run(&["--store", &store_arg, "plugin", "remove", "hello"]);
    assert_eq!(code, 0, "stdout={out} stderr={error}");
    assert!(!store.path.join("hello").exists());
}

#[test]
fn index_digest_mismatch_rejects_install() {
    // 索引声明错误 digest：fresh-install 路径必须在 install_bytes 之前拒绝。
    let Some(tls) = std::env::var_os("CORDIS_TEST_REGISTRY_TLS") else {
        eprintln!("skip: CORDIS_TEST_REGISTRY_TLS 未设置");
        return;
    };
    let Some(ca_path_os) = std::env::var_os("CORDIS_TEST_CA") else {
        eprintln!("skip: CORDIS_TEST_CA 未设置");
        return;
    };
    use cordis_plugin_distribution::oci::OciClient;
    use cordis_plugin_distribution::reference::OciReference;
    use cordis_plugin_distribution::transport::UreqTransport;

    let tls = tls.to_string_lossy().to_string();
    let ca_path = std::path::PathBuf::from(ca_path_os);
    let ca_pem = std::fs::read_to_string(&ca_path).unwrap();
    let (runtime, package, wasm) = cordis_plugin_host::read_package_dir(&fixture("hello")).unwrap();
    let oci_base = tls.replacen("https://", "oci://", 1);
    let repo = format!("{oci_base}/cordis/dot-digest-{}", std::process::id());
    let reference = OciReference::parse(&format!("{repo}:0.1.0")).unwrap();
    OciClient::new(UreqTransport::with_ca_pem(&ca_pem))
        .push(&reference, &runtime, &package, &wasm)
        .unwrap();
    // 索引声明一个错误 digest（不匹配实包）。
    let wrong_digest = "sha256:1111111111111111111111111111111111111111111111111111111111111111";
    let index = format!(
        r#"{{"schema_version":1,"plugins":[{{"name":"hello","description":"digest-bind","keywords":[],
        "versions":[{{"version":"0.1.0","oci":"{repo}:0.1.0","digest":"{wrong_digest}","api":">=0.1.0 <0.2.0","capabilities":{{"services":["log","effect"]}}}}]}}]}}"#
    );
    let store = TempStore::new("digest-bind");
    let index_path = store.path.join("index.json");
    std::fs::write(&index_path, index).unwrap();
    let err = cordis_plugin_host::add_from_index_and_enable(
        &store.path,
        CONTRACT_VERSION,
        &index_path,
        "hello@0.1.0",
        None,
        Some(&ca_path),
        true,
    )
    .expect_err("索引 digest 不一致必须拒绝安装");
    assert_eq!(err.code, "plugin.index_digest_mismatch");
    assert!(!store.path.join("hello/0.1.0").exists());
    assert!(!store.path.join("cordis.lock").exists());
}

#[test]
fn configured_signature_policy_rejects_unsigned_package_before_activation() {
    use cordis_plugin_distribution::{SignaturePolicy, TrustRoot};
    let temp = TempStore::new("signatures-required");
    install_local(&temp.path, CONTRACT_VERSION, &fixture("hello")).unwrap();
    let mut session = HostSession::with_trust_root(
        &temp.path,
        CONTRACT_VERSION,
        None,
        TrustRoot::default(),
        SignaturePolicy::Required,
    )
    .unwrap();
    session
        .store()
        .grant("hello", &["log".to_owned(), "effect".to_owned()])
        .unwrap();
    let lock = session.store().load_lockfile().unwrap();
    let error = session
        .enable("hello")
        .expect_err("configured policy requires a signature");
    assert_eq!(error.code, "plugin.signature_missing");
    assert_eq!(session.store().load_lockfile().unwrap(), lock);
    assert_eq!(session.live_resources().stores, 0);
    session.shutdown().unwrap();
}

#[test]
fn signed_runtime_rechecks_trust_and_exact_manifest_on_reuse() {
    use cordis_plugin_distribution::{
        verify_signature, SignaturePolicy, SignatureVerification, TrustRoot,
    };
    use cordis_plugin_manager::{parse_manifest, SignatureInfo};
    let temp = TempStore::new("signed-runtime");
    let (runtime, sidecar, wasm) = cordis_plugin_host::read_package_dir(&fixture("hello")).unwrap();
    let signed = signing_fixture::sign_manifest(
        &signing_fixture::TestPackage {
            runtime: runtime.clone(),
            package: sidecar,
        },
        signing_fixture::TEST_KEY_ID,
    );
    let root = TrustRoot::from_json_str(&signing_fixture::trust_root_json()).unwrap();
    let m = parse_manifest(
        std::str::from_utf8(&runtime).unwrap(),
        std::str::from_utf8(&signed.package).unwrap(),
    )
    .unwrap()
    .manifest;
    let proof = verify_signature(&runtime, &m, &root, SignaturePolicy::Required).unwrap();
    let SignatureVerification::Verified { key_id } = proof else {
        panic!("expected test signature");
    };
    let mut no_trust = HostSession::new(&temp.path, CONTRACT_VERSION, None).unwrap();
    no_trust
        .store()
        .install_bytes(
            "fixture",
            &runtime,
            &signed.package,
            &wasm,
            SignatureInfo::verified(key_id),
        )
        .unwrap();
    no_trust
        .store()
        .grant("hello", &["log".to_owned(), "effect".to_owned()])
        .unwrap();
    let error = no_trust
        .enable("hello")
        .expect_err("lock metadata does not establish trust");
    assert_eq!(error.code, "plugin.signature_unknown_key");
    assert_eq!(no_trust.active_instance_count(), 0);
    no_trust.shutdown().unwrap();
    let mut session = HostSession::with_trust_root(
        &temp.path,
        CONTRACT_VERSION,
        None,
        root,
        SignaturePolicy::Optional,
    )
    .unwrap();
    let report = session.enable("hello").unwrap();
    assert_eq!(
        session.activate("hello").unwrap().instance_id,
        report.instance_id
    );
    let lock = session.store().load_lockfile().unwrap();
    let path = temp.path.join("hello/0.1.0/manifest.yaml");
    let mut altered = runtime;
    altered.extend_from_slice(b"\n# local manifest edit\n");
    std::fs::write(path, altered).unwrap();
    let error = session
        .activate("hello")
        .expect_err("changed actual runtime manifest bytes require reverification");
    assert_eq!(error.code, "plugin.signature_invalid");
    assert_eq!(session.store().load_lockfile().unwrap(), lock);
    assert_eq!(session.live_resources().stores, 0);
    assert!(session.active_for("hello").is_none());
    session.shutdown().unwrap();
}

#[test]
fn signed_rollback_target_is_reverified_before_the_store_or_live_instance_changes() {
    use cordis_plugin_distribution::{SignaturePolicy, TrustRoot};
    use cordis_plugin_manager::SignatureInfo;
    let temp = TempStore::new("signed-rollback");
    let (runtime, sidecar, wasm) = cordis_plugin_host::read_package_dir(&fixture("hello")).unwrap();
    let unsigned = sidecar.clone();
    let first = signing_fixture::sign_manifest(
        &signing_fixture::TestPackage {
            runtime: runtime.clone(),
            package: sidecar,
        },
        signing_fixture::TEST_KEY_ID,
    );
    let v2 = signing_fixture::sign_manifest(
        &signing_fixture::TestPackage {
            runtime: String::from_utf8(runtime)
                .unwrap()
                .replace("version: 0.1.0", "version: 0.2.0")
                .into_bytes(),
            package: String::from_utf8(unsigned.clone())
                .unwrap()
                .replace("version: 0.1.0", "version: 0.2.0")
                .into_bytes(),
        },
        signing_fixture::TEST_KEY_ID,
    );
    let root = TrustRoot::from_json_str(&signing_fixture::trust_root_json()).unwrap();
    let mut session = HostSession::with_trust_root(
        &temp.path,
        CONTRACT_VERSION,
        None,
        root,
        SignaturePolicy::Required,
    )
    .unwrap();
    session
        .store()
        .install_bytes(
            "signed-fixture",
            &first.runtime,
            &first.package,
            &wasm,
            SignatureInfo::verified(signing_fixture::TEST_KEY_ID),
        )
        .unwrap();
    session
        .store()
        .grant("hello", &["log".to_owned(), "effect".to_owned()])
        .unwrap();
    session
        .store()
        .upgrade_bytes(
            "hello",
            "signed-fixture",
            &v2.runtime,
            &v2.package,
            &wasm,
            SignatureInfo::verified(signing_fixture::TEST_KEY_ID),
        )
        .unwrap();
    let before = session.enable("hello").unwrap();
    let lock = std::fs::read(temp.path.join("cordis.lock")).unwrap();
    let grants = session.store().load_grants().unwrap();
    std::fs::write(temp.path.join("hello/0.1.0/cordis-package.yaml"), unsigned).unwrap();
    assert_eq!(
        session.store().rollback("hello").unwrap_err().code(),
        "plugin.signature_missing"
    );
    assert_eq!(
        session.rollback("hello").unwrap_err().code,
        "plugin.signature_missing"
    );
    assert_eq!(std::fs::read(temp.path.join("cordis.lock")).unwrap(), lock);
    assert_eq!(session.store().load_grants().unwrap(), grants);
    assert_eq!(session.active_for("hello").unwrap(), before);
    assert_eq!(session.live_resources().stores, 1);
    session.shutdown().unwrap();
}
