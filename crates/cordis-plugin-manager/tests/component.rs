//! 组件接口静态检查：合法 component、core module 拒绝、imports/exports 报告、CLI doctor/inspect 对接。

#[path = "support/component.rs"]
mod component;
#[path = "support/memory_io.rs"]
mod memory_io;

use std::path::{Path, PathBuf};
use std::rc::Rc;

use cordis_plugin_manager::{
    check_component, cli, ComponentInterface, Digest, Error, HostApiVersion, SignatureInfo, Store,
};
use memory_io::{MemoryIo, SharedIo};
use wasm_encoder::{
    Component, ComponentExportKind, ComponentExportSection, ComponentImportSection,
    ComponentTypeRef, ComponentTypeSection,
};

fn store(io: Rc<MemoryIo>) -> Store {
    Store::new(
        PathBuf::from("/store"),
        Box::new(SharedIo(io)),
        HostApiVersion::parse("0.2.0").unwrap(),
    )
    .unwrap()
}

fn component_with_interface(imports: &[&str], exports: &[&str]) -> Vec<u8> {
    let mut types = ComponentTypeSection::new();
    types
        .function()
        .params([] as [(&str, wasm_encoder::ComponentValType); 0])
        .results([] as [(&str, wasm_encoder::ComponentValType); 0]);
    let mut import_section = ComponentImportSection::new();
    for name in imports {
        import_section.import(name, ComponentTypeRef::Func(0));
    }
    let mut export_section = ComponentExportSection::new();
    for name in exports {
        export_section.export(name, ComponentExportKind::Func, 0, None);
    }
    let mut c = Component::new();
    c.section(&types);
    if !imports.is_empty() {
        c.section(&import_section);
    }
    if !exports.is_empty() {
        c.section(&export_section);
    }
    c.finish()
}

fn manifest_yaml(name: &str, version: &str, artifact: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let runtime = format!(
        "manifest: 1\nname: {name}\nversion: {version}\nruntime: wasm-component\napi: \">=0.2 <0.3\"\nentry: plugin.wasm\nsubscribe: []\nemit: []\ncapabilities: [log]\n"
    )
    .into_bytes();
    let sidecar = format!(
        "name: {name}\nversion: {version}\ndigest: {}\n",
        Digest::of_bytes(artifact).as_str()
    )
    .into_bytes();
    (runtime, sidecar)
}

#[test]
fn minimal_component_ok_and_empty_interface() {
    let iface = check_component(&component::tag_component(b"v1")).unwrap();
    assert_eq!(iface, ComponentInterface::default());
}

#[test]
fn component_imports_exports_reported() {
    let bytes = component_with_interface(&["cordis:plugin/host"], &["pricing"]);
    let iface = check_component(&bytes).unwrap();
    assert_eq!(iface.imports, ["cordis:plugin/host"]);
    assert_eq!(iface.exports, ["pricing"]);
    // 宿主已知 import 集由 #5 Linker 注入：空集时未满足列表就是全部 imports。
    assert_eq!(
        iface.unsatisfied_imports(&[]),
        ["cordis:plugin/host".to_owned()]
    );
    assert!(iface
        .unsatisfied_imports(&["cordis:plugin/host".to_owned()])
        .is_empty());
}

#[test]
fn core_module_and_garbage_rejected() {
    // core wasm module 头（不是 component）。
    let core = b"\0asm\x01\x00\x00\x00";
    let err = check_component(core).unwrap_err();
    assert_eq!(err.code(), "plugin.component_invalid");
    assert!(matches!(err, Error::ComponentInvalid(_)));

    for bad in [
        &b""[..],
        b"not-wasm",
        b"\0asm",
        b"\0asm\x0d\x00\x01\x00\xff\xff",
    ] {
        let err = check_component(bad).unwrap_err();
        assert_eq!(err.code(), "plugin.component_invalid");
    }
}

#[test]
fn install_rejects_non_component_and_keeps_store_unchanged() {
    let io = Rc::new(MemoryIo::default());
    let store = store(io.clone());
    let raw = b"plain-wasm-not-a-component";
    let (manifest, sidecar) = manifest_yaml("demo", "1.0.0", raw);
    let err = store
        .install_bytes(
            "local",
            &manifest,
            &sidecar,
            raw,
            SignatureInfo::unverified(),
        )
        .expect_err("非 component 产物必须拒绝");
    assert_eq!(err.code(), "plugin.component_invalid");
    assert!(!io.exists(Path::new("/store/demo")));
    assert!(!io.exists(Path::new("/store/cordis.lock")));
}

#[test]
fn doctor_and_inspect_report_component_interface() {
    let io = Rc::new(MemoryIo::default());
    let shared = SharedIo(io.clone());
    let store = store(io.clone());
    let artifact = component_with_interface(&["cordis:plugin/host"], &["pricing"]);
    let (manifest, sidecar) = manifest_yaml("demo", "1.0.0", &artifact);
    store
        .install_bytes(
            "local",
            &manifest,
            &sidecar,
            &artifact,
            SignatureInfo::unverified(),
        )
        .unwrap();

    let run = |cmd: &[&str]| -> (i32, String, String) {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let argv: Vec<String> = cmd.iter().map(|s| (*s).to_owned()).collect();
        let code = cli::run_with(argv, Box::new(shared.clone()), &mut out, &mut err);
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    };

    let (code, out, err) = run(&[
        "--store",
        "/store",
        "--host-api",
        "0.2.0",
        "plugin",
        "doctor",
        "demo",
    ]);
    assert_eq!(code, 0, "stderr={err}");
    assert!(out.contains("component: ok imports=[cordis:plugin/host] exports=[pricing]"));
    assert!(out.contains("doctor: ok"));

    let (code, out, _) = run(&[
        "--store",
        "/store",
        "--host-api",
        "0.2.0",
        "plugin",
        "inspect",
        "demo",
    ]);
    assert_eq!(code, 0);
    assert!(out.contains("component imports: [cordis:plugin/host]"));
    assert!(out.contains("component exports: [pricing]"));

    // 把 store 内产物替换成非 component：doctor 报 plugin.component_invalid 并退出 3。
    io.write(Path::new("/store/demo/1.0.0/plugin.wasm"), b"tampered")
        .unwrap();
    let (code, _, err) = run(&[
        "--store",
        "/store",
        "--host-api",
        "0.2.0",
        "plugin",
        "doctor",
        "demo",
    ]);
    assert_eq!(code, 3);
    assert!(err.contains("plugin.digest_mismatch") || err.contains("plugin.component_invalid"));
}
