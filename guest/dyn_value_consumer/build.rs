//! 复合值消费包：import cordis:plugin-dyn/shapes@0.1.0。
fn main() {
    let manifest = format!("{}/manifest.yaml", env!("CARGO_MANIFEST_DIR"));
    let services = cordis_plugin_sdk::build::ServiceSet::new()
        .package(include_str!("../wit/dynamic-value.wit"))
        .import("cordis:plugin-dyn/shapes@0.1.0");
    cordis_plugin_sdk::build::generate_world_with(manifest, services)
        .expect("generate the dyn_value_consumer guest world");
}
