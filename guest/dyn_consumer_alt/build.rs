//! 类型比对对照（C′）：import 同接口全名、但 bump 参数类型是 u64 的 counter。
fn main() {
    let manifest = format!("{}/manifest.yaml", env!("CARGO_MANIFEST_DIR"));
    let services = cordis_plugin_sdk::build::ServiceSet::new()
        .package(include_str!("../wit/dynamic-changed.wit"))
        .import("cordis:plugin-dyn/counter@0.1.0");
    cordis_plugin_sdk::build::generate_world_with(manifest, services)
        .expect("generate the dyn_consumer_alt guest world");
}
