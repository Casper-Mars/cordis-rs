//! 生成 event_listener 的 world 与胶水（subscribe 非空 → world export on-events；没有 event 能力 →
//! 不 import events-in）。
fn main() {
    let manifest = format!("{}/manifest.yaml", env!("CARGO_MANIFEST_DIR"));
    cordis_plugin_sdk::build::generate_world(manifest)
        .expect("generate the event_listener guest world");
}
