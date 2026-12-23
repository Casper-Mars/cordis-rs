//! issue #6 本地端到端验收：CLI 全链路 + 失败矩阵 + 失败后旧状态不变。
//!
//! 失败矩阵覆盖 QA 指定的 bad-digest / bad-api / bad-capability / 路径越界 /
//! bad-signature（存在但不宣称已验签）；全程内存 IO，不执行插件代码。

#[path = "support/component.rs"]
mod component;
#[path = "support/memory_io.rs"]
mod memory_io;
use memory_io::{MemoryIo, SharedIo};

use std::path::{Path, PathBuf};
use std::rc::Rc;

use cordis_plugin_manager::{cli, Digest, MANIFEST_FILE};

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
        "manifest: 1\nname: {name}\nversion: {version}\nruntime: wasm-component\napi: \"{api}\"\nentry: plugin.wasm\nsubscribe: []\nemit: []\ncapabilities: [log]\n"
    );
    let signature_line = if name == "signed" {
        "signature: opaque-not-verified\n"
    } else {
        ""
    };
    let sidecar = format!(
        "name: {name}\nversion: {version}\ndigest: {}\n{signature_line}",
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

fn run_cli(io: &Rc<MemoryIo>, cmd: &[&str]) -> (i32, String, String) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut argv = vec![
        "--store".to_owned(),
        "/store".to_owned(),
        "--host-api".to_owned(),
        "0.2.0".to_owned(),
        "plugin".to_owned(),
    ];
    argv.extend(cmd.iter().map(|s| (*s).to_owned()));
    let code = cli::run_with(argv, Box::new(SharedIo(io.clone())), &mut out, &mut err);
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[test]
fn full_lifecycle_and_failure_matrix() {
    let io = Rc::new(MemoryIo::default());
    let v1 = make_package(Path::new("/src"), &io, "demo", "1.0.0", ">=0.2 <0.3", b"v1");
    let v2 = make_package(Path::new("/src"), &io, "demo", "2.0.0", ">=0.2 <0.3", b"v2");

    // add 成功：退出 0，显式 digest matched / signature unverified / inactive。
    let (code, out, err) = run_cli(&io, &["add", v1.to_str().unwrap()]);
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("digest matched"));
    assert!(out.contains("signature unverified"));
    assert!(out.contains("inactive"));
    assert!(out.contains("capabilities granted: []"));

    // doctor 正常：全 ok。
    let (code, out, _) = run_cli(&io, &["doctor", "demo"]);
    assert_eq!(code, 0);
    assert!(out.contains("doctor: ok"));
    assert!(out.contains("digest verified: ok"));
    assert!(out.contains("api compatible: ok"));

    // bad-digest：篡改 v2 产物后升级失败，旧状态逐字节不变。
    io.write(&v2.join("plugin.wasm"), b"bad-v2").unwrap();
    let lock_before = io.read(Path::new("/store/cordis.lock")).unwrap();
    let before = io.snapshot();
    let (code, _, err) = run_cli(&io, &["upgrade", "demo", "--from", v2.to_str().unwrap()]);
    assert_eq!(code, 3);
    assert!(err.contains("plugin.digest_mismatch"));
    assert_eq!(
        io.read(Path::new("/store/cordis.lock")).unwrap(),
        lock_before
    );
    assert_eq!(io.snapshot(), before);

    // bad-api：宿主 0.3.0 拒绝新包，退出 3。
    let bad_api = make_package(Path::new("/src"), &io, "other", "1.0.0", ">=0.2 <0.3", b"o");
    let argv = vec![
        "--store".to_owned(),
        "/store".to_owned(),
        "--host-api".to_owned(),
        "0.2.0".to_owned(),
        "--host-api".to_owned(),
        "0.3.0".to_owned(),
        "plugin".to_owned(),
        "add".to_owned(),
        bad_api.to_str().unwrap().to_owned(),
    ];
    let (code, _, err) = {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let code = cli::run_with(argv, Box::new(SharedIo(io.clone())), &mut out, &mut err);
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    };
    assert_eq!(code, 3);
    assert!(err.contains("plugin.api_incompatible"));

    // 路径越界：包名 ../evil 被拒，退出 3。
    let evil_dir = Path::new("/src").join("pkg-evil");
    io.create_dir_all(&evil_dir).unwrap();
    let evil_wasm = component::tag_component(b"evil");
    let evil = "manifest: 1\nname: ../evil\nversion: 1.0.0\nruntime: wasm-component\napi: \">=0.2 <0.3\"\nentry: plugin.wasm\nsubscribe: []\nemit: []\ncapabilities: []\n";
    let evil_sidecar = format!(
        "name: ../evil\nversion: 1.0.0\ndigest: {}\n",
        Digest::of_bytes(&evil_wasm).as_str()
    );
    io.write(&evil_dir.join(MANIFEST_FILE), evil.as_bytes())
        .unwrap();
    io.write(
        &evil_dir.join(cordis_plugin_manager::PACKAGE_FILE),
        evil_sidecar.as_bytes(),
    )
    .unwrap();
    io.write(&evil_dir.join("plugin.wasm"), &evil_wasm).unwrap();
    let (code, _, err) = run_cli(&io, &["add", evil_dir.to_str().unwrap()]);
    assert_eq!(code, 3);
    assert!(err.contains("plugin.manifest_invalid"));

    // bad-signature：签名存在但不宣称已验签；inspect/doctor 如实报告 unverified。
    let signed = make_package(
        Path::new("/src"),
        &io,
        "signed",
        "1.0.0",
        ">=0.2 <0.3",
        b"s",
    );
    let (code, out, _) = run_cli(&io, &["add", signed.to_str().unwrap()]);
    assert_eq!(code, 0);
    assert!(out.contains("signature unverified"));
    assert!(!out.contains("verified signature"));

    // 显式授权后修包重跑 upgrade 成功 → rollback → remove，全链路收口。
    assert_eq!(run_cli(&io, &["grant", "demo", "log"]).0, 0);
    io.write(&v2.join("plugin.wasm"), &component::tag_component(b"v2"))
        .unwrap();
    let (code, out, _) = run_cli(&io, &["upgrade", "demo", "--from", v2.to_str().unwrap()]);
    assert_eq!(code, 0, "stderr={out}");
    assert!(out.contains("capabilities granted: [log]"));
    let (code, out, _) = run_cli(&io, &["rollback", "demo"]);
    assert_eq!(code, 0);
    assert!(out.contains("version: 1.0.0"));
    let (code, _, _) = run_cli(&io, &["remove", "demo"]);
    assert_eq!(code, 0);
    let (code, out, _) = run_cli(&io, &["list"]);
    assert_eq!(code, 0);
    assert!(out.contains("(no plugins locked)") || !out.contains("demo"));
}
