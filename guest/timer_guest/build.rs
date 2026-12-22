//! 生成 timer_guest 的 world 与胶水（清单 capabilities 含 timer → world import timers）。
fn main() {
    let manifest = format!("{}/manifest.yaml", env!("CARGO_MANIFEST_DIR"));
    cordis_plugin_sdk::build::generate_world(manifest)
        .expect("generate the timer_guest guest world");
}
