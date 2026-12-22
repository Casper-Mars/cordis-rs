//! 生成 greeter_consumer 的 world 与胶水：清单 capabilities + 作者声明的服务接口（import greeter）。
fn main() {
    let manifest = format!("{}/manifest.yaml", env!("CARGO_MANIFEST_DIR"));
    let services = cordis_plugin_sdk::build::ServiceSet::new()
        .package(include_str!("../wit/greeter.wit"))
        .import("cordis:plugin-services/greeter@0.1.0");
    cordis_plugin_sdk::build::generate_world_with(manifest, services)
        .expect("generate the greeter_consumer guest world");
}
