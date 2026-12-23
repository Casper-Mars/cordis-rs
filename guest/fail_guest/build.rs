//! 生成 fail_guest 的 world 与胶水（清单 capabilities 含 log / timer / effect、subscribe 含 hello/ping）。
fn main() {
    let manifest = format!("{}/manifest.yaml", env!("CARGO_MANIFEST_DIR"));
    cordis_plugin_sdk::build::generate_world(manifest)
        .expect("generate the fail_guest guest world");
}
