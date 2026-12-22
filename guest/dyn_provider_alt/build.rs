//! 类型比对对照（B′）：export 同接口全名、但 bump 参数类型改成了 u64 的 counter。
fn main() {
    let manifest = format!("{}/manifest.yaml", env!("CARGO_MANIFEST_DIR"));
    let services = cordis_plugin_sdk::build::ServiceSet::new()
        .package(include_str!("../wit/dynamic-changed.wit"))
        .export("cordis:plugin-dyn/counter@0.1.0");
    cordis_plugin_sdk::build::generate_world_with(manifest, services)
        .expect("generate the dyn_provider_alt guest world");
}
