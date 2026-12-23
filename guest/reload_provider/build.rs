//! 生成 reload_provider 的 world 与胶水：与 greeter_provider 同一个服务接口（export greeter）。
fn main() {
    let manifest = format!("{}/manifest.yaml", env!("CARGO_MANIFEST_DIR"));
    let services = cordis_plugin_sdk::build::ServiceSet::new()
        .package(include_str!("../wit/greeter.wit"))
        .export("cordis:plugin-services/greeter@0.1.0");
    cordis_plugin_sdk::build::generate_world_with(manifest, services)
        .expect("generate the reload_provider guest world");
}
