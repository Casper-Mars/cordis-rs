//! # hello（骨架）
//!
//! M4 的示例插件落点（方案 §7.4 / §8.7）：`configure` 解析空配置、`start` 里
//! `ctx.log("hello").info("helloworld")`（输出走宿主日志接口，不授 WASI、不直接写 stdout）。
//!
//! **本卡只有骨架**：hello 组件与跑通四阶段 / 清理是 T4 的垂直切片。
