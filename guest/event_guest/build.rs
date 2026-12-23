//! 生成 event_guest 的 world 与胶水（清单 capabilities 含 event → world import events-in；subscribe
//! 非空 → world export on-events）。
fn main() {
    let manifest = format!("{}/manifest.yaml", env!("CARGO_MANIFEST_DIR"));
    cordis_plugin_sdk::build::generate_world(manifest)
        .expect("generate the event_guest guest world");
}
