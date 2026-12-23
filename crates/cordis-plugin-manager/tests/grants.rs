#[path = "support/component.rs"]
mod component;
#[path = "support/memory_io.rs"]
mod memory_io;
use memory_io::{MemoryIo, SharedIo};

use std::path::{Path, PathBuf};
use std::rc::Rc;

use cordis_plugin_manager::{Digest, Error, HostApiVersion, Store, GRANTS_FILE, MANIFEST_FILE};

const HOST_API: &str = "0.2.0";
const STORE_ROOT: &str = "/store";

#[allow(clippy::too_many_arguments)]
fn make_package(
    root: &Path,
    io: &Rc<MemoryIo>,
    name: &str,
    version: &str,
    api: &str,
    artifact: &[u8],
    services: &str,
    signature: bool,
) -> PathBuf {
    let dir = root.join(format!("pkg-{name}-{version}"));
    io.create_dir_all(&dir).unwrap();
    let artifact = &component::tag_component(artifact);
    let digest = Digest::of_bytes(artifact).as_str().to_owned();
    let signature_line = if signature {
        "signature: opaque-not-verified\n"
    } else {
        ""
    };
    let manifest = format!(
        "manifest: 1\nname: {name}\nversion: {version}\nruntime: wasm-component\napi: \"{api}\"\nentry: plugin.wasm\nsubscribe: []\nemit: []\ncapabilities: [{services}]\n"
    );
    let sidecar = format!("name: {name}\nversion: {version}\ndigest: {digest}\n{signature_line}");
    io.write(&dir.join(MANIFEST_FILE), manifest.as_bytes())
        .unwrap();
    io.write(
        &dir.join(cordis_plugin_manager::PACKAGE_FILE),
        sidecar.as_bytes(),
    )
    .unwrap();
    io.write(&dir.join("plugin.wasm"), artifact).unwrap();
    dir
}

fn store(io: Rc<MemoryIo>, host_api: &str) -> Store {
    Store::new(
        PathBuf::from(STORE_ROOT),
        Box::new(SharedIo(io)),
        HostApiVersion::parse(host_api).unwrap(),
    )
    .unwrap()
}

#[test]
fn grants_default_deny_and_record_flow() {
    let io = Rc::new(MemoryIo::default());
    let pkg = make_package(
        Path::new("/src"),
        &io,
        "demo",
        "1.0.0",
        ">=0.2 <0.3",
        b"v1",
        "log",
        false,
    );
    let store = store(io.clone(), HOST_API);
    let outcome = store.install(&pkg).unwrap();
    // 默认拒绝：请求与授权分别存在，未授权非空即 review required 语义由宿主确认。
    assert_eq!(outcome.requested_services, ["log"]);
    assert!(outcome.granted_services.is_empty());
    assert!(!outcome.grant_review_required);

    // 宿主确认后落记录（本 crate 不发起授权动作）。
    let grants = store.record_grants("demo", vec!["log".to_owned()]).unwrap();
    assert_eq!(grants.granted_for("demo"), ["log"]);
    assert!(io.exists(PathBuf::from(STORE_ROOT).join(GRANTS_FILE).as_path()));

    let info = store.inspect("demo").unwrap();
    assert_eq!(info.granted_services, ["log"]);

    // 升级新增 canonical 能力 timer 未授权 → fail-closed（lock 指针不切换）。
    let v2 = make_package(
        Path::new("/src"),
        &io,
        "demo",
        "2.0.0",
        ">=0.2 <0.3",
        b"v2",
        "log, timer",
        false,
    );
    let err = store
        .upgrade("demo", &v2)
        .expect_err("新增能力未授权必须 fail-closed");
    assert_eq!(err.code(), "plugin.grant_required");
    assert_eq!(store.inspect("demo").unwrap().current.version, "1.0.0");
    // 显式 grant 新增能力后重试 upgrade 成功。
    store.grant("demo", &["timer".to_owned()]).unwrap();
    let up = store.upgrade("demo", &v2).unwrap();
    assert_eq!(up.version, "2.0.0");
    assert_eq!(up.granted_services, ["log", "timer"]);
    assert!(!up.grant_review_required);

    // remove 同一事务口径摘除 grants 条目。
    store.remove("demo").unwrap();
    let grants_after = store.load_grants().unwrap();
    assert!(grants_after.granted_for("demo").is_empty());
}

#[test]
fn remove_grants_failure_restores_lock_and_grants() {
    let io = Rc::new(MemoryIo::default());
    let pkg = make_package(
        Path::new("/src"),
        &io,
        "demo",
        "1.0.0",
        ">=0.2 <0.3",
        b"v1",
        "log",
        false,
    );
    let store = store(io.clone(), HOST_API);
    store.install(&pkg).unwrap();
    store.record_grants("demo", vec!["log".to_owned()]).unwrap();
    let lock_before = io
        .read(PathBuf::from(STORE_ROOT).join("cordis.lock").as_path())
        .unwrap();
    let grants_before = io
        .read(PathBuf::from(STORE_ROOT).join(GRANTS_FILE).as_path())
        .unwrap();
    io.fail_writes_on("grants.json.tmp");
    let err = store.remove("demo").expect_err("grants 写失败必须整体回滚");
    assert!(matches!(err, Error::WriteFailed(_)));
    assert_eq!(
        io.read(PathBuf::from(STORE_ROOT).join("cordis.lock").as_path())
            .unwrap(),
        lock_before
    );
    assert_eq!(
        io.read(PathBuf::from(STORE_ROOT).join(GRANTS_FILE).as_path())
            .unwrap(),
        grants_before
    );
    assert!(io.exists(
        PathBuf::from(STORE_ROOT)
            .join("demo/1.0.0/plugin.wasm")
            .as_path()
    ));
}

#[test]
fn grants_stale_is_detected() {
    let io = Rc::new(MemoryIo::default());
    let pkg = make_package(
        Path::new("/src"),
        &io,
        "demo",
        "1.0.0",
        ">=0.2 <0.3",
        b"v1",
        "log",
        false,
    );
    let store = store(io.clone(), HOST_API);
    store.install(&pkg).unwrap();
    store.record_grants("demo", vec!["log".to_owned()]).unwrap();
    let expected = store.load_grants().unwrap();
    // 模拟其他写入者改动 grants.json。
    io.write(
        &PathBuf::from(STORE_ROOT).join(GRANTS_FILE),
        br#"{"plugins":{"demo":["net"]}}"#,
    )
    .unwrap();
    let err = store
        .record_grants("demo", vec!["timer".to_owned()])
        .expect_err("grants.json 被外部改动后必须报 Stale");
    assert!(matches!(err, Error::Store(msg) if msg.contains("Stale")));
    let _ = expected;
}

#[test]
fn bad_capability_is_rejected() {
    let io = Rc::new(MemoryIo::default());
    let pkg = make_package(
        Path::new("/src"),
        &io,
        "demo",
        "1.0.0",
        ">=0.2 <0.3",
        b"v1",
        "../evil",
        false,
    );
    let store = store(io.clone(), HOST_API);
    let err = store.install(&pkg).expect_err("越界 capability 必须拒绝");
    assert!(matches!(err, Error::Manifest(msg) if msg.contains("capabilities")));
    assert!(!io.exists(Path::new("/store/demo")));
    assert!(!io.exists(PathBuf::from(STORE_ROOT).join("cordis.lock").as_path()));
}

#[test]
fn signature_present_is_never_claimed_verified() {
    let io = Rc::new(MemoryIo::default());
    let pkg = make_package(
        Path::new("/src"),
        &io,
        "demo",
        "1.0.0",
        ">=0.2 <0.3",
        b"v1",
        "log",
        true,
    );
    let store = store(io.clone(), HOST_API);
    let outcome = store.install(&pkg).unwrap();
    assert!(outcome.signature_unverified);
    assert!(outcome.inactive);
}

fn run_cli(io: &SharedIo, cmd: &[&str]) -> (i32, String, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut argv = vec![
        "--store".to_owned(),
        STORE_ROOT.to_owned(),
        "--host-api".to_owned(),
        "0.2.0".to_owned(),
        "plugin".to_owned(),
    ];
    argv.extend(cmd.iter().map(|s| (*s).to_owned()));
    let code = cordis_plugin_manager::cli::run_with(argv, Box::new(io.clone()), &mut out, &mut err);
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[test]
fn grant_deny_revoke_flow_and_status() {
    let io = Rc::new(MemoryIo::default());
    let pkg = make_package(
        Path::new("/src"),
        &io,
        "demo",
        "1.0.0",
        ">=0.2 <0.3",
        b"v1",
        "log, timer",
        false,
    );
    let store = store(io.clone(), HOST_API);
    store.install(&pkg).unwrap();

    // 默认拒绝：全部未确认。
    let st = store.grants_status("demo").unwrap();
    assert_eq!(st.requested, ["log", "timer"]);
    assert!(st.granted.is_empty());
    assert!(st.denied.is_empty());
    assert_eq!(st.unconfirmed, ["log", "timer"]);

    // 显式确认 log。
    let st = store.grant("demo", &["log".to_owned()]).unwrap();
    assert_eq!(st.granted, ["log"]);
    assert_eq!(st.unconfirmed, ["timer"]);

    // 显式拒绝 timer（从未确认移入 denied）。
    let st = store.deny("demo", &["timer".to_owned()]).unwrap();
    assert_eq!(st.denied, ["timer"]);
    assert!(st.unconfirmed.is_empty());

    // 撤销 log → 回到未确认（默认拒绝），不写入 denied。
    let st = store.revoke("demo", &["log".to_owned()]).unwrap();
    assert!(st.granted.is_empty());
    assert_eq!(st.denied, ["timer"]);
    assert_eq!(st.unconfirmed, ["log"]);

    // 显式确认 timer → 从 denied 移到 granted。
    let st = store.grant("demo", &["timer".to_owned()]).unwrap();
    assert_eq!(st.granted, ["timer"]);
    assert!(st.denied.is_empty());
    assert_eq!(st.unconfirmed, ["log"]);

    // 非法：未在 manifest 请求的服务 / 空列表 / 未安装 → plugin.grant_invalid 且状态不变。
    let before = io.snapshot();
    for (name, services) in [
        ("demo", vec!["net-x".to_owned()]),
        ("demo", Vec::new()),
        ("ghost", vec!["log".to_owned()]),
    ] {
        let err = store
            .grant(name, &services)
            .expect_err("非法 grant 必须拒绝");
        assert_eq!(err.code(), "plugin.grant_invalid");
        assert!(matches!(err, Error::Grant(_)));
        assert_eq!(io.snapshot(), before);
    }
}

#[test]
fn upgrade_new_permission_requires_explicit_confirmation() {
    let io = Rc::new(MemoryIo::default());
    let v1 = make_package(
        Path::new("/src"),
        &io,
        "demo",
        "1.0.0",
        ">=0.2 <0.3",
        b"v1",
        "log",
        false,
    );
    let v2 = make_package(
        Path::new("/src"),
        &io,
        "demo",
        "2.0.0",
        ">=0.2 <0.3",
        b"v2",
        "log, timer",
        false,
    );
    let store = store(io.clone(), HOST_API);
    store.install(&v1).unwrap();
    store.grant("demo", &["log".to_owned()]).unwrap();

    // 升级新增 timer：fail-closed，不切 lock 指针、不激活新版本；原授权保留。
    let err = store
        .upgrade("demo", &v2)
        .expect_err("新增能力未授权必须 fail-closed");
    assert_eq!(err.code(), "plugin.grant_required");
    match &err {
        Error::GrantRequired(missing) => assert_eq!(missing, &["timer".to_owned()]),
        other => panic!("expected GrantRequired, got {other:?}"),
    }
    assert_eq!(store.inspect("demo").unwrap().current.version, "1.0.0");
    let st = store.grants_status("demo").unwrap();
    assert_eq!(st.granted, ["log"]);

    // 显式确认新增能力后重试 upgrade 成功，review 清空。
    let st = store.grant("demo", &["timer".to_owned()]).unwrap();
    assert_eq!(st.granted, ["log", "timer"]);
    assert!(st.unconfirmed.is_empty());
    let up = store.upgrade("demo", &v2).unwrap();
    assert_eq!(up.version, "2.0.0");
    assert!(!up.grant_review_required);
    assert_eq!(up.granted_services, ["log", "timer"]);
    let info = store.inspect("demo").unwrap();
    assert_eq!(info.granted_services, ["log", "timer"]);
    assert!(info.unconfirmed_services.is_empty());
}

#[test]
fn explicit_deny_on_new_permission_keeps_denied() {
    let io = Rc::new(MemoryIo::default());
    let v1 = make_package(
        Path::new("/src"),
        &io,
        "demo",
        "1.0.0",
        ">=0.2 <0.3",
        b"v1",
        "log",
        false,
    );
    let v2 = make_package(
        Path::new("/src"),
        &io,
        "demo",
        "2.0.0",
        ">=0.2 <0.3",
        b"v2",
        "log, timer",
        false,
    );
    let store = store(io.clone(), HOST_API);
    store.install(&v1).unwrap();
    store.grant("demo", &["log".to_owned()]).unwrap();
    // 升级新增 timer 未授权 → fail-closed；显式拒绝后仍保持 denied 且不被授予。
    let err = store
        .upgrade("demo", &v2)
        .expect_err("新增能力未授权必须 fail-closed");
    assert_eq!(err.code(), "plugin.grant_required");
    let st = store.deny("demo", &["timer".to_owned()]).unwrap();
    assert_eq!(st.denied, ["timer"]);
    assert_eq!(st.granted, ["log"]);
    let err = store
        .upgrade("demo", &v2)
        .expect_err("被拒能力仍必须 fail-closed");
    assert_eq!(err.code(), "plugin.grant_required");
    let info = store.inspect("demo").unwrap();
    assert_eq!(info.current.version, "1.0.0");
    assert_eq!(info.denied_services, ["timer"]);
    assert!(info.unconfirmed_services.is_empty());
    assert!(!info.granted_services.contains(&"timer".to_owned()));
}

#[test]
fn grant_write_failure_preserves_state() {
    let io = Rc::new(MemoryIo::default());
    let pkg = make_package(
        Path::new("/src"),
        &io,
        "demo",
        "1.0.0",
        ">=0.2 <0.3",
        b"v1",
        "log, timer",
        false,
    );
    let store = store(io.clone(), HOST_API);
    store.install(&pkg).unwrap();
    store.grant("demo", &["log".to_owned()]).unwrap();
    let lock_before = io.read(Path::new("/store/cordis.lock")).unwrap();
    let grants_before = io.read(Path::new("/store/grants.json")).unwrap();
    io.fail_writes_on("grants.json.tmp");
    // 写 grants 失败：报 plugin.write_failed，lock 与 grants 均保持原状（CAS + 原子替换失败回滚）。
    let err = store
        .deny("demo", &["timer".to_owned()])
        .expect_err("grants 写失败必须报错");
    assert_eq!(err.code(), "plugin.write_failed");
    assert_eq!(
        io.read(Path::new("/store/cordis.lock")).unwrap(),
        lock_before
    );
    assert_eq!(
        io.read(Path::new("/store/grants.json")).unwrap(),
        grants_before
    );
    let err = store
        .grant("demo", &["timer".to_owned()])
        .expect_err("grants 写失败必须报错");
    assert_eq!(err.code(), "plugin.write_failed");
    assert_eq!(
        io.read(Path::new("/store/grants.json")).unwrap(),
        grants_before
    );
}

#[test]
fn cli_grant_deny_revoke_and_status_display() {
    let io = Rc::new(MemoryIo::default());
    let shared = SharedIo(io.clone());
    let v1 = make_package(
        Path::new("/src"),
        &io,
        "demo",
        "1.0.0",
        ">=0.2 <0.3",
        b"v1",
        "log, timer",
        false,
    );
    let v2 = make_package(
        Path::new("/src"),
        &io,
        "demo",
        "2.0.0",
        ">=0.2 <0.3",
        b"v2",
        "log, timer, event",
        false,
    );
    let store = store(io.clone(), HOST_API);
    store.install(&v1).unwrap();

    let (code, out, err) = run_cli(&shared, &["grant", "demo", "log"]);
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("capabilities granted: [log]"));
    assert!(out.contains("capabilities unconfirmed: [timer] (default denied until granted)"));
    assert!(!out.contains("active"));

    let (code, out, _) = run_cli(&shared, &["deny", "demo", "timer"]);
    assert_eq!(code, 0);
    assert!(out.contains("capabilities denied: [timer]"));

    let (code, out, _) = run_cli(&shared, &["grants", "demo"]);
    assert_eq!(code, 0);
    assert!(out.contains("capabilities requested: [log, timer]"));
    assert!(out.contains("capabilities granted: [log]"));

    // 非法服务 → 退出 3 + plugin.grant_invalid。
    let (code, _, err) = run_cli(&shared, &["grant", "demo", "ghost"]);
    assert_eq!(code, 3);
    assert!(err.contains("plugin.grant_invalid"));

    // 升级新增能力（timer 被拒 + event 未确认）：fail-closed exit 3 plugin.grant_required，不切指针。
    let (code, _, err) = run_cli(
        &shared,
        &["upgrade", "demo", "--from", v2.to_str().unwrap()],
    );
    assert_eq!(code, 3);
    assert!(err.contains("plugin.grant_required"));

    // 显式 grant timer/event 后重试 upgrade 成功（review 清空）。
    let (code, out, _) = run_cli(&shared, &["grant", "demo", "timer", "event"]);
    assert_eq!(code, 0);
    assert!(out.contains("capabilities granted: [log, timer, event]"));
    let (code, out, err) = run_cli(
        &shared,
        &["upgrade", "demo", "--from", v2.to_str().unwrap()],
    );
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("capabilities granted: [log, timer, event]"));
    assert!(!out.contains("grant review required"));

    // revoke log → 回到未确认（不写入 denied）；timer/event 保持 granted。
    let (code, out, _) = run_cli(&shared, &["revoke", "demo", "log"]);
    assert_eq!(code, 0);
    assert!(out.contains("capabilities granted: [timer, event]"));
    assert!(out.contains("capabilities denied: []"));
    assert!(out.contains("capabilities unconfirmed: [log]"));

    // doctor 展示 denied/unconfirmed 全量状态。
    let (code, out, err) = run_cli(&shared, &["doctor", "demo"]);
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("capabilities requested: [log, timer, event]; granted: [timer, event]; denied: []; unconfirmed: [log]"));
}

#[test]
fn remove_clears_denied_only_and_both_maps() {
    // 仅 deny 未 grant：remove 后 grants.json 不得残留 denied.demo 键。
    let io = Rc::new(MemoryIo::default());
    let pkg = make_package(
        Path::new("/src"),
        &io,
        "demo",
        "1.0.0",
        ">=0.2 <0.3",
        b"v1",
        "log, timer",
        false,
    );
    let store1 = store(io.clone(), HOST_API);
    store1.install(&pkg).unwrap();
    store1.deny("demo", &["timer".to_owned()]).unwrap();
    let raw_before = String::from_utf8(io.read(Path::new("/store/grants.json")).unwrap()).unwrap();
    assert!(raw_before.contains("demo"), "{raw_before}");

    store1.remove("demo").expect("remove 应成功");
    assert!(!io.exists(Path::new("/store/demo")));
    let grants = store1.load_grants().unwrap();
    assert!(grants.granted_for("demo").is_empty());
    assert!(grants.denied_for("demo").is_empty());
    let raw_after = String::from_utf8(io.read(Path::new("/store/grants.json")).unwrap()).unwrap();
    assert!(
        !raw_after.contains("demo"),
        "grants 残留插件键：{raw_after}"
    );

    // 同时有 granted 与 denied：remove 两个映射都清掉。
    let io2 = Rc::new(MemoryIo::default());
    let pkg2 = make_package(
        Path::new("/src"),
        &io2,
        "demo",
        "1.0.0",
        ">=0.2 <0.3",
        b"v1",
        "log, timer",
        false,
    );
    let store2 = store(io2.clone(), HOST_API);
    store2.install(&pkg2).unwrap();
    store2.grant("demo", &["log".to_owned()]).unwrap();
    store2.deny("demo", &["timer".to_owned()]).unwrap();
    store2.remove("demo").expect("remove 应成功");
    let grants2 = store2.load_grants().unwrap();
    assert!(grants2.granted_for("demo").is_empty());
    assert!(grants2.denied_for("demo").is_empty());
    let raw2 = String::from_utf8(io2.read(Path::new("/store/grants.json")).unwrap()).unwrap();
    assert!(!raw2.contains("demo"), "grants 残留插件键：{raw2}");
    assert!(
        !io2.exists(Path::new("/store/cordis.lock"))
            || store2.load_lockfile().unwrap().plugins.is_empty()
    );
}

#[test]
fn remove_denied_only_grants_write_failure_restores_state() {
    let io = Rc::new(MemoryIo::default());
    let pkg = make_package(
        Path::new("/src"),
        &io,
        "demo",
        "1.0.0",
        ">=0.2 <0.3",
        b"v1",
        "log, timer",
        false,
    );
    let store = store(io.clone(), HOST_API);
    store.install(&pkg).unwrap();
    // 仅 denied（无 granted）：grants_changed 也必须为真，写失败时回滚 lock。
    store.deny("demo", &["timer".to_owned()]).unwrap();
    let lock_before = io.read(Path::new("/store/cordis.lock")).unwrap();
    let grants_before = io.read(Path::new("/store/grants.json")).unwrap();
    let snapshot_before = io.snapshot();
    io.fail_writes_on("grants.json.tmp");
    let err = store.remove("demo").expect_err("grants 写失败必须整体回滚");
    assert_eq!(err.code(), "plugin.write_failed");
    assert_eq!(
        io.read(Path::new("/store/cordis.lock")).unwrap(),
        lock_before
    );
    assert_eq!(
        io.read(Path::new("/store/grants.json")).unwrap(),
        grants_before
    );
    assert_eq!(io.snapshot(), snapshot_before);
    assert!(io.exists(Path::new("/store/demo/1.0.0/plugin.wasm")));
}
