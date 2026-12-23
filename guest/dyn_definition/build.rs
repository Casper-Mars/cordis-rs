//! 定义包（A）：把服务接口包正文拼进 world 的 WIT（不 import / export 任何服务接口）。
fn main() {
    let manifest = format!("{}/manifest.yaml", env!("CARGO_MANIFEST_DIR"));
    let services = cordis_plugin_sdk::build::ServiceSet::new()
        .package(include_str!("../wit/dynamic.wit"));
    cordis_plugin_sdk::build::generate_world_with(manifest, services)
        .expect("generate the dyn_definition guest world");
}
