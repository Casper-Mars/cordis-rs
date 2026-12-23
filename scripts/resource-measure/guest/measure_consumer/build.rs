//! 生成 measure_consumer 的 world 与胶水：import 两条 noop 接口、export 两条 probe 接口。
fn main() {
    let manifest = format!("{}/manifest.yaml", env!("CARGO_MANIFEST_DIR"));
    let services = cordis_plugin_sdk::build::ServiceSet::new()
        .package(include_str!("../wit/measure_typed.wit"))
        .package(include_str!("../wit/measure_dyn.wit"))
        .import("cordis:measure-typed/noop@0.1.0")
        .import("cordis:measure-dyn/noop@0.1.0")
        .export("cordis:measure-typed/probe@0.1.0")
        .export("cordis:measure-dyn/probe@0.1.0");
    cordis_plugin_sdk::build::generate_world_with(manifest, services)
        .expect("generate the measure_consumer guest world");
}
