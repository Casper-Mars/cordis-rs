//! # dsh-core
//!
//! dsh 产品层（P1，D21）的**会话定义层**：单 crate 多模块，建在 M1–M5 的内核之上、**不改内核既有 API**
//! （P1-01 方案 §4.1 / §4.4 / §5 / §6.7 / 附录 A·B·C.1·C.2）。
//!
//! | 模块 | 职责 |
//! |---|---|
//! | [`error`] | 统一错误类型 [`DshError`] 与 `session.<reason>` 错误码表（§6.7 全表） |
//! | [`values`] | 值类型：`Message` / `ContentBlock` / `MessageSource` / `ToolSchema` / `TokenUsage` / `CallConfig` / `EpochHeader` / `AssistantStreamRecord` |
//! | [`scope`] | 作用域键与父链、`scope_of` / `create_scope`、路由准入谓词（无业务字段） |
//! | [`session`] | 会话的纯定义：66 词表、`SessionId` / `SessionSeq` / `SessionLogOffset`、会话头与继承切点、事件信封、14 个核心 payload、校验器、表面折叠（`fold_surface`）与单事件派生（`derive_event_message`）、消息投影缝 |
//!
//! ## 边界
//!
//! - **依赖方向**：只向上依赖 `cordis-core`（+ `serde` / `serde_json`）；不含 `cordis-loader` /
//!   `cordis-runtime` / `cordis-wasm` / tokio / wasmtime / notify（`scripts/check-deps.sh` 断言）。
//! - **本单元不落**：持久化后端（P1-02）、`session-data` / `session-store` 模块（T2）、消息投影的内置
//!   定义（批次 2）、`fork` / 崩溃尾修复 / `seq-ranges`（P1-02）。
//! - **服务名**：`sessions` / `sessionData` 两个服务键由 `session_store` / `session_data` 模块提供
//!   （§6.1；本单元不建这两个模块，不留空壳）。
//! - 模块与骨架由 P1-01 / T1 定形（D-P1-01-14）：后来者只加模块、不改已有模块的对外导出。

#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rustdoc::broken_intra_doc_links)]
#![forbid(unsafe_code)]

pub mod error;
pub mod scope;
pub mod session;
pub mod session_data;
pub mod session_store;
pub mod values;

pub use error::{DshError, ErrorCode};
