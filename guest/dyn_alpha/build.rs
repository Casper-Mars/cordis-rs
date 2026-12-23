//! W-17 的 A：export alpha、import counter（两个接口都在 cordis:plugin-dyn 包里）。
fn main() {
    let manifest = format!("{}/manifest.yaml", env!("CARGO_MANIFEST_DIR"));
    let services = cordis_plugin_sdk::build::ServiceSet::new()
        .package(include_str!("../wit/dynamic.wit"))
        .import("cordis:plugin-dyn/counter@0.1.0")
        .export("cordis:plugin-dyn/alpha@0.1.0");
    cordis_plugin_sdk::build::generate_world_with(manifest, services)
        .expect("generate the dyn_alpha guest world");
}
