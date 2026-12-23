#[path = "support/component.rs"]
mod component;
#[path = "support/memory_io.rs"]
mod memory_io;
use memory_io::{MemoryIo, SharedIo};

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use cordis_plugin_manager::{
    Digest, Error, HostApiVersion, HostIo, StdHostIo, Store, MANIFEST_FILE,
};

const HOST_API: &str = "0.2.0";
const STORE_ROOT: &str = "/store";

fn make_package(
    root: &Path,
    io: &Rc<MemoryIo>,
    name: &str,
    version: &str,
    api: &str,
    artifact: &[u8],
) -> PathBuf {
    let dir = root.join(format!("pkg-{name}-{version}"));
    io.create_dir_all(&dir).unwrap();
    let artifact = &component::tag_component(artifact);
    let digest = Digest::of_bytes(artifact);
    let manifest = format!(
        "manifest: 1
name: {name}
version: {version}
runtime: wasm-component
api: \"{api}\"
entry: plugin.wasm
subscribe: []
emit: []
capabilities: [log]
"
    );
    let sidecar = format!(
        "name: {name}
version: {version}
digest: {}
",
        digest.as_str()
    );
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
fn install_and_remove_on_real_filesystem() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir().join(format!("cordis-plugin-manager-{nanos}"));
    let src = std::env::temp_dir().join(format!("cordis-plugin-src-{nanos}"));
    let io = StdHostIo;
    io.create_dir_all(&src).unwrap();
    let wasm = component::tag_component(b"real-fs");
    let digest = Digest::of_bytes(&wasm);
    let manifest = "manifest: 1
name: demo
version: 1.0.0
runtime: wasm-component
api: \">=0.2 <0.3\"
entry: plugin.wasm
subscribe: []
emit: []
capabilities: []
";
    let sidecar = format!(
        "name: demo
version: 1.0.0
digest: {}
",
        digest.as_str()
    );
    io.write(&src.join(MANIFEST_FILE), manifest.as_bytes())
        .unwrap();
    io.write(
        &src.join(cordis_plugin_manager::PACKAGE_FILE),
        sidecar.as_bytes(),
    )
    .unwrap();
    io.write(&src.join("plugin.wasm"), &wasm).unwrap();

    let store = Store::with_std_io(root.clone(), HostApiVersion::parse(HOST_API).unwrap()).unwrap();
    let outcome = store.install(&src).expect("真实文件系统安装应成功");
    assert_eq!(outcome.digest, digest.as_str());
    assert_eq!(io.read(&root.join("demo/1.0.0/plugin.wasm")).unwrap(), wasm);
    store.remove("demo").unwrap();
    assert!(!io.exists(&root.join("demo")));
    let _ = io.remove_dir_all(&root);
    let _ = io.remove_dir_all(&src);
}

#[test]
fn lockfile_stale_is_detected_and_state_unchanged() {
    let io = Rc::new(MemoryIo::default());
    let v1 = make_package(Path::new("/src"), &io, "demo", "1.0.0", ">=0.2 <0.3", b"v1");
    let v2 = make_package(Path::new("/src"), &io, "demo", "2.0.0", ">=0.2 <0.3", b"v2");
    let store = store(io.clone(), HOST_API);
    store.install(&v1).unwrap();
    store.grant("demo", &["log".to_owned()]).unwrap();
    // 模拟其他写入者改过锁文件：内容仍可解析且含同一 entry，但字节不同。
    let mut tampered = io.read(Path::new("/store/cordis.lock")).unwrap();
    tampered.extend_from_slice(b"# tampered\n");
    io.write(Path::new("/store/cordis.lock"), &tampered)
        .unwrap();
    let err = store
        .upgrade("demo", &v2)
        .expect_err("锁文件被外部改动后必须报 Stale");
    assert!(
        matches!(&err, Error::Store(msg) if msg.contains("Stale")),
        "actual err = {err:?}"
    );
    assert_eq!(io.read(Path::new("/store/cordis.lock")).unwrap(), tampered);
    assert!(io.exists(Path::new("/store/demo/1.0.0/plugin.wasm")));
    assert!(!io.exists(Path::new("/store/demo/2.0.0")));
}

#[test]
fn remove_failure_restores_lock() {
    let io = Rc::new(MemoryIo::default());
    let v1 = make_package(Path::new("/src"), &io, "alpha", "1.0.0", ">=0.2 <0.3", b"a");
    let store = store(io.clone(), HOST_API);
    store.install(&v1).unwrap();
    let lock_before = io.read(Path::new("/store/cordis.lock")).unwrap();
    io.fail_removes_on("/store/alpha");
    let err = store.remove("alpha").expect_err("目录删除失败必须报错");
    assert!(matches!(err, Error::WriteFailed(_)));
    assert_eq!(
        io.read(Path::new("/store/cordis.lock")).unwrap(),
        lock_before
    );
    assert!(io.exists(Path::new("/store/alpha/1.0.0/plugin.wasm")));
}

#[test]
fn consecutive_upgrades_clean_orphans() {
    let io = Rc::new(MemoryIo::default());
    let v1 = make_package(Path::new("/src"), &io, "demo", "1.0.0", ">=0.2 <0.3", b"v1");
    let v2 = make_package(Path::new("/src"), &io, "demo", "2.0.0", ">=0.2 <0.3", b"v2");
    let v3 = make_package(Path::new("/src"), &io, "demo", "3.0.0", ">=0.2 <0.3", b"v3");
    let store = store(io.clone(), HOST_API);
    store.install(&v1).unwrap();
    store.grant("demo", &["log".to_owned()]).unwrap();
    store.upgrade("demo", &v2).unwrap();
    store.upgrade("demo", &v3).unwrap();
    assert!(!io.exists(Path::new("/store/demo/1.0.0")));
    assert!(io.exists(Path::new("/store/demo/2.0.0/plugin.wasm")));
    assert!(io.exists(Path::new("/store/demo/3.0.0/plugin.wasm")));
    let lock = store.load_lockfile().unwrap();
    assert_eq!(lock.plugins["demo"].current.version, "3.0.0");
    assert_eq!(
        lock.plugins["demo"].previous.as_ref().unwrap().version,
        "2.0.0"
    );
}

#[test]
fn promote_rename_failure_keeps_store_unchanged() {
    let io = Rc::new(MemoryIo::default());
    let v1 = make_package(Path::new("/src"), &io, "alpha", "1.0.0", ">=0.2 <0.3", b"a");
    let store = store(io.clone(), HOST_API);
    store.install(&v1).unwrap();
    let lock_before = io.read(Path::new("/store/cordis.lock")).unwrap();
    io.fail_renames_on(".staging");
    let v2 = make_package(Path::new("/src"), &io, "beta", "1.0.0", ">=0.2 <0.3", b"b");
    let err = store.install(&v2).expect_err("提升重命名失败必须整体回滚");
    assert!(matches!(err, Error::WriteFailed(_)));
    assert!(!io.exists(Path::new("/store/beta/1.0.0")));
    assert_eq!(
        io.read(Path::new("/store/cordis.lock")).unwrap(),
        lock_before
    );
}

#[test]
fn read_failure_reports_read_failed_code() {
    let io = Rc::new(MemoryIo::default());
    let v1 = make_package(Path::new("/src"), &io, "alpha", "1.0.0", ">=0.2 <0.3", b"a");
    let store = store(io.clone(), HOST_API);
    io.fail_reads_on("manifest.yaml");
    let err = store
        .install(&v1)
        .expect_err("manifest 读取失败必须报 read_failed");
    assert_eq!(err.code(), "plugin.read_failed");
    assert!(!io.exists(Path::new("/store/alpha/1.0.0")));
    assert!(!io.exists(Path::new("/store/cordis.lock")));
}

#[test]
fn install_failure_leaves_no_empty_dirs() {
    let io = Rc::new(MemoryIo::default());
    let pkg = make_package(Path::new("/src"), &io, "beta", "1.0.0", ">=0.2 <0.3", b"b");
    let store = store(io.clone(), HOST_API);
    io.fail_writes_on("cordis.lock.tmp");
    let err = store.install(&pkg).expect_err("锁文件写失败必须整体回滚");
    assert!(matches!(err, Error::WriteFailed(_)));
    assert!(!io.exists(Path::new("/store/beta")));
    assert!(!io.exists(Path::new("/store/.staging")));
    assert!(!io.exists(Path::new("/store/cordis.lock")));
}

#[test]
fn successful_install_removes_staging_root() {
    let io = Rc::new(MemoryIo::default());
    let pkg = make_package(Path::new("/src"), &io, "alpha", "1.0.0", ">=0.2 <0.3", b"a");
    let store = store(io.clone(), HOST_API);
    store.install(&pkg).unwrap();
    assert!(io.exists(Path::new("/store/alpha/1.0.0/plugin.wasm")));
    assert!(!io.exists(Path::new("/store/.staging")));
}

#[test]
fn install_failure_leaves_store_byte_identical() {
    let io = Rc::new(MemoryIo::default());
    let pkg = make_package(Path::new("/src"), &io, "beta", "1.0.0", ">=0.2 <0.3", b"b");
    let store = store(io.clone(), HOST_API);
    io.create_dir_all(Path::new("/store")).unwrap();
    let before = io.snapshot();
    io.fail_writes_on("cordis.lock.tmp");
    let err = store.install(&pkg).expect_err("锁文件写失败必须整体回滚");
    assert!(matches!(err, Error::WriteFailed(_)));
    // 目录级 + 文件级快照逐项相等：无空 <name>/、无 .staging、无半成品。
    assert_eq!(io.snapshot(), before);
}

#[test]
fn install_reclaims_orphan_dir_after_crash_window() {
    let io = Rc::new(MemoryIo::default());
    let v1 = make_package(Path::new("/src"), &io, "demo", "1.0.0", ">=0.2 <0.3", b"v1");
    let store = store(io.clone(), HOST_API);
    store.install(&v1).unwrap();
    // 模拟 remove 的崩溃窗口：锁记录已摘、目录仍在。
    io.write(Path::new("/store/cordis.lock"), b"plugins: {}\n")
        .unwrap();
    assert!(io.exists(Path::new("/store/demo/1.0.0/plugin.wasm")));
    // 同名同版本重装：孤儿目录被回收，安装成功。
    let outcome = store.install(&v1).expect("孤儿目录应被回收后重装成功");
    assert_eq!(outcome.version, "1.0.0");
    assert!(!io.read(Path::new("/store/cordis.lock")).unwrap().is_empty());
    assert!(io.exists(Path::new("/store/demo/1.0.0/plugin.wasm")));
}

#[test]
fn doctor_reports_grants_residue_without_lock_entry() {
    let io = Rc::new(MemoryIo::default());
    let pkg = make_package(Path::new("/src"), &io, "demo", "1.0.0", ">=0.2 <0.3", b"v1");
    let store = store(io.clone(), HOST_API);
    store.install(&pkg).unwrap();
    store.record_grants("demo", vec!["log".to_owned()]).unwrap();
    // 模拟「lock 无记录但 grants 有残留」的中间态。
    io.write(Path::new("/store/cordis.lock"), b"plugins: {}\n")
        .unwrap();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let argv: Vec<String> = [
        "--store",
        "/store",
        "--host-api",
        "0.2.0",
        "plugin",
        "doctor",
        "demo",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    let code = cordis_plugin_manager::cli::run_with(
        argv,
        Box::new(SharedIo(io.clone())),
        &mut out,
        &mut err,
    );
    let err = String::from_utf8(err).unwrap();
    assert_eq!(code, 3);
    assert!(err.contains("plugin.store_error"));
    assert!(err.contains("残留") || err.contains("grants"));
}

#[test]
fn rollback_rechecks_previous_host_api_without_mutating_store() {
    let io = Rc::new(MemoryIo::default());
    let prior = make_package(
        Path::new("/src"),
        &io,
        "demo",
        "1.0.0",
        ">=0.2 <0.3",
        b"prior",
    );
    let current = make_package(
        Path::new("/src"),
        &io,
        "demo",
        "2.0.0",
        ">=0.2 <0.4",
        b"current",
    );
    let original = store(io.clone(), "0.2.0");
    original.install(&prior).unwrap();
    original.grant("demo", &["log".to_owned()]).unwrap();
    original.upgrade("demo", &current).unwrap();
    let before = io.snapshot();
    let reopened = store(io.clone(), "0.3.0");
    let failure = reopened
        .rollback("demo")
        .expect_err("previous API no longer supported");
    assert_eq!(failure.code(), "plugin.api_incompatible");
    assert_eq!(io.snapshot(), before);
    assert_eq!(reopened.inspect("demo").unwrap().current.version, "2.0.0");
}
