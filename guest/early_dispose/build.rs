//! 生成 early_dispose 的 world 与导出胶水。
fn main() {
    let manifest = format!("{}/manifest.yaml", env!("CARGO_MANIFEST_DIR"));
    cordis_plugin_sdk::build::generate_world(manifest)
        .expect("generate the early_dispose guest world");
}
