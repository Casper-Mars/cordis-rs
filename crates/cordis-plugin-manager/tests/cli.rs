#[path = "support/component.rs"]
mod component;
#[path = "support/memory_io.rs"]
mod memory_io;
use memory_io::{MemoryIo, SharedIo};

use std::path::{Path, PathBuf};
use std::rc::Rc;

use cordis_plugin_manager::{cli, Digest, MANIFEST_FILE};

fn args(cmd: &[&str]) -> Vec<String> {
    let mut v = vec![
        "--store".to_owned(),
        "/store".to_owned(),
        "--host-api".to_owned(),
        "0.2.0".to_owned(),
        "plugin".to_owned(),
    ];
    v.extend(cmd.iter().map(|s| (*s).to_owned()));
    v
}

fn run_cli(io: &Rc<MemoryIo>, cmd: &[&str]) -> (i32, String, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let code = cli::run_with(
        args(cmd),
        Box::new(SharedIo(io.clone())),
        &mut out,
        &mut err,
    );
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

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
        "manifest: 1\nname: {name}\nversion: {version}\nruntime: wasm-component\napi: \"{api}\"\nentry: plugin.wasm\nsubscribe: []\nemit: []\ncapabilities: [log, timer]\n"
    );
    let sidecar = format!(
        "name: {name}\nversion: {version}\ndigest: {}\n",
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

#[test]
fn add_list_inspect_and_remove() {
    let io = Rc::new(MemoryIo::default());
    let pkg = make_package(Path::new("/src"), &io, "demo", "1.0.0", ">=0.2 <0.3", b"v1");
    let (code, out, err) = run_cli(&io, &["add", pkg.to_str().unwrap()]);
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("digest matched"));
    assert!(out.contains("signature unverified"));
    assert!(out.contains("inactive"));
    assert!(out.contains("version: 1.0.0"));

    let (code, out, _) = run_cli(&io, &["list"]);
    assert_eq!(code, 0);
    assert!(out.contains("demo version=1.0.0"));

    let (code, out, _) = run_cli(&io, &["inspect", "demo", "--locked"]);
    assert_eq!(code, 0);
    assert!(out.contains("api: >=0.2 <0.3"));
    assert!(out.contains("capabilities requested: [log, timer]"));
    assert!(out.contains("capabilities granted: []"));
    assert!(out.contains("digest verified"));
    assert!(out.contains("signature unverified"));
    assert!(out.contains("inactive"));

    // store 内产物被篡改后，inspect 必须诚实报告 mismatch 而不是 matched/verified。
    io.write(Path::new("/store/demo/1.0.0/plugin.wasm"), b"tampered")
        .unwrap();
    let (code, out, _) = run_cli(&io, &["inspect", "demo", "--locked"]);
    assert_eq!(code, 0);
    assert!(out.contains("digest mismatch: plugin.digest_mismatch"));

    let (code, out, _) = run_cli(&io, &["remove", "demo"]);
    assert_eq!(code, 0);
    assert!(out.contains("removed: demo"));
    let (code, out, _) = run_cli(&io, &["list"]);
    assert_eq!(code, 0);
    assert!(out.contains("(no plugins locked)"));
}

#[test]
fn api_incompatible_and_digest_mismatch_report_codes_and_keep_state() {
    let io = Rc::new(MemoryIo::default());
    let pkg = make_package(Path::new("/src"), &io, "demo", "1.0.0", ">=0.2 <0.3", b"v1");
    let before = io.snapshot();
    let mut custom = vec![
        "--store".to_owned(),
        "/store".to_owned(),
        "--host-api".to_owned(),
        "0.2.0".to_owned(),
        "--host-api".to_owned(),
        "0.3.0".to_owned(),
        "plugin".to_owned(),
    ];
    custom.push("add".to_owned());
    custom.push(pkg.to_str().unwrap().to_owned());
    let (code, _, err) = {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = cli::run_with(custom, Box::new(SharedIo(io.clone())), &mut out, &mut err);
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    };
    assert_eq!(code, 3);
    assert!(err.contains("plugin.api_incompatible"));
    assert!(err.contains("hint:"));
    assert_eq!(io.snapshot(), before);

    io.write(&pkg.join("plugin.wasm"), b"tampered").unwrap();
    let before = io.snapshot();
    let (code, _, err) = run_cli(&io, &["add", pkg.to_str().unwrap()]);
    assert_eq!(code, 3);
    assert!(err.contains("plugin.digest_mismatch"));
    assert!(err.contains("hint:"));
    assert_eq!(io.snapshot(), before);
}

#[test]
fn upgrade_failure_to_write_keeps_old_state() {
    let io = Rc::new(MemoryIo::default());
    let v1 = make_package(Path::new("/src"), &io, "demo", "1.0.0", ">=0.2 <0.3", b"v1");
    let v2 = make_package(Path::new("/src"), &io, "demo", "2.0.0", ">=0.2 <0.3", b"v2");
    assert_eq!(run_cli(&io, &["add", v1.to_str().unwrap()]).0, 0);
    assert_eq!(run_cli(&io, &["grant", "demo", "log", "timer"]).0, 0);
    let lock_before = io.read(Path::new("/store/cordis.lock")).unwrap();
    io.write(&v2.join("plugin.wasm"), b"bad-v2").unwrap();
    let (code, _, err) = run_cli(&io, &["upgrade", "demo", "--from", v2.to_str().unwrap()]);
    assert_eq!(code, 3);
    assert!(err.contains("plugin.digest_mismatch"));
    assert_eq!(
        io.read(Path::new("/store/cordis.lock")).unwrap(),
        lock_before
    );
    assert!(!io.exists(Path::new("/store/demo/2.0.0")));

    // 修包后重跑成功，再回滚。
    io.write(&v2.join("plugin.wasm"), &component::tag_component(b"v2"))
        .unwrap();
    assert_eq!(
        run_cli(&io, &["upgrade", "demo", "--from", v2.to_str().unwrap()]).0,
        0
    );
    let (code, out, _) = run_cli(&io, &["rollback", "demo"]);
    assert_eq!(code, 0);
    assert!(out.contains("version: 1.0.0"));
}

#[test]
fn write_failure_returns_exit_5_and_preserves_state() {
    let io = Rc::new(MemoryIo::default());
    let v1 = make_package(Path::new("/src"), &io, "alpha", "1.0.0", ">=0.2 <0.3", b"a");
    assert_eq!(run_cli(&io, &["add", v1.to_str().unwrap()]).0, 0);
    let lock_before = io.read(Path::new("/store/cordis.lock")).unwrap();
    let v2 = make_package(Path::new("/src"), &io, "beta", "1.0.0", ">=0.2 <0.3", b"b");
    io.fail_writes_on("cordis.lock.tmp");
    let (code, _, err) = run_cli(&io, &["add", v2.to_str().unwrap()]);
    assert_eq!(code, 5);
    assert!(err.contains("plugin.write_failed"));
    assert_eq!(
        io.read(Path::new("/store/cordis.lock")).unwrap(),
        lock_before
    );
    assert!(!io.exists(Path::new("/store/beta/1.0.0")));
}

#[test]
fn usage_errors_return_exit_2() {
    let io = Rc::new(MemoryIo::default());
    assert_eq!(run_cli(&io, &[]).0, 2);
    assert_eq!(run_cli(&io, &["unknown"]).0, 2);
    assert_eq!(run_cli(&io, &["add"]).0, 2);
}

#[test]
fn enable_disable_declarative_flag() {
    let io = Rc::new(MemoryIo::default());
    let pkg = make_package(Path::new("/src"), &io, "demo", "1.0.0", ">=0.2 <0.3", b"v1");
    let (code, out, err) = run_cli(&io, &["add", pkg.to_str().unwrap()]);
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("enabled: false"));

    let (code, out, _) = run_cli(&io, &["enable", "demo"]);
    assert_eq!(code, 0);
    assert!(out.contains("enabled: true"));
    assert!(out.contains("enabled: true (intent)"));
    assert!(out.contains("inactive: not started in this host session"));

    let (code, out, _) = run_cli(&io, &["inspect", "demo"]);
    assert_eq!(code, 0);
    assert!(out.contains("enabled: true"));
    let (code, out, _) = run_cli(&io, &["list"]);
    assert_eq!(code, 0);
    assert!(out.contains("enabled=true"));

    let (code, out, _) = run_cli(&io, &["disable", "demo"]);
    assert_eq!(code, 0);
    assert!(out.contains("enabled: false"));
    let (code, out, _) = run_cli(&io, &["list"]);
    assert_eq!(code, 0);
    assert!(out.contains("enabled=false"));

    // 未安装插件 enable → 退出 3（plugin.store_error）。
    let (code, _, err) = run_cli(&io, &["enable", "missing"]);
    assert_eq!(code, 3);
    assert!(err.contains("plugin.store_error"));
}

#[test]
fn upgrade_preserves_enabled_flag() {
    let io = Rc::new(MemoryIo::default());
    let v1 = make_package(Path::new("/src"), &io, "demo", "1.0.0", ">=0.2 <0.3", b"v1");
    let v2 = make_package(Path::new("/src"), &io, "demo", "2.0.0", ">=0.2 <0.3", b"v2");
    assert_eq!(run_cli(&io, &["add", v1.to_str().unwrap()]).0, 0);
    assert_eq!(run_cli(&io, &["grant", "demo", "log", "timer"]).0, 0);
    assert_eq!(run_cli(&io, &["enable", "demo"]).0, 0);
    let (code, out, err) = run_cli(&io, &["upgrade", "demo", "--from", v2.to_str().unwrap()]);
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("enabled: true"));
    let lock = String::from_utf8(io.read(Path::new("/store/cordis.lock")).unwrap()).unwrap();
    assert!(lock.contains("enabled: true"), "{lock}");
}
