//! 消费包（C）：import cordis:plugin-dyn/counter@0.1.0（宿主不认识的动态接口）。
fn main() {
    let manifest = format!("{}/manifest.yaml", env!("CARGO_MANIFEST_DIR"));
    let services = cordis_plugin_sdk::build::ServiceSet::new()
        .package(include_str!("../wit/dynamic.wit"))
        .import("cordis:plugin-dyn/counter@0.1.0");
    cordis_plugin_sdk::build::generate_world_with(manifest, services)
        .expect("generate the dyn_consumer guest world");
}
