//! 生成 hello 的 world 与导出胶水（方案 §7.1：插件作者不手写 world）。
fn main() {
    let manifest = format!("{}/manifest.yaml", env!("CARGO_MANIFEST_DIR"));
    cordis_plugin_sdk::build::generate_world(manifest).expect("generate the hello guest world");
}
