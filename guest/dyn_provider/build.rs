//! 实现包（B）：export cordis:plugin-dyn/counter@0.1.0（包正文来自定义包 guest/wit/dynamic.wit）。
fn main() {
    let manifest = format!("{}/manifest.yaml", env!("CARGO_MANIFEST_DIR"));
    let services = cordis_plugin_sdk::build::ServiceSet::new()
        .package(include_str!("../wit/dynamic.wit"))
        .export("cordis:plugin-dyn/counter@0.1.0");
    cordis_plugin_sdk::build::generate_world_with(manifest, services)
        .expect("generate the dyn_provider guest world");
}
