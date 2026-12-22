//! # cordis-plugin-sdk（骨架）
//!
//! M4 的 guest 侧 SDK 落点（方案 §7.4）：四阶段 trait `Plugin`、`Ctx`（log / effect / on / emit /
//! timer / service）、`Config::parse`、`export_plugin!` 与 `build.rs` 的 world 生成。
//!
//! **本卡只有骨架**（T3 的交付是「guest 独立 workspace 不进宿主 workspace」）：SDK 内容与
//! `wit-bindgen` 依赖在 T4 落。这个 crate 只依赖 `cordis:plugin@0.1.0` 的绑定（经 wit-bindgen），
//! **不依赖任何宿主 crate**（`cordis-*` 一个都不出现，AC-10）。
