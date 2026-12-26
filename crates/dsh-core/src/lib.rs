//! # dsh-core
//!
//! dsh 产品层（P1，D21）的会话定义层：单 crate 多模块，建在 M1–M5 的内核之上、**不改内核既有 API**
//! （P1-01 方案 §4.1 / §4.4 / §5 / §6.7 附录 A·B·C.1·C.2；P1-02 方案 §4.1 / §6）。
//!
//! | 模块 | 职责 |
//! |---|---|
//! | [`error`] | 统一错误类型 [`DshError`] 与 `session.<reason>` 错误码表（§6.7 全表，37 个码） |
//! | [`values`] | 值类型：`Message` / `ContentBlock` / `MessageSource` / `ToolSchema` / `TokenUsage` / `CallConfig` / `EpochHeader` / `AssistantStreamRecord` |
//! | [`scope`] | 作用域键与父链、`scope_of` / `create_scope`、路由准入谓词（无业务字段） |
//! | [`session`] | 会话的纯定义：66 词表、`SessionId` / `SessionSeq` / `SessionLogOffset`、会话头与继承切点、事件信封、14 个核心 payload、校验器、表面折叠（`fold_surface`）与单事件派生（`derive_event_message`）、消息投影缝 |
//! | [`session_data`] | 只读 / 可写数据视图、状态表、`ctx.sessionData` 的内存 provider（P1-02 的 `with_persistence` 与选项 / 取消是加性入口） |
//! | [`session_store`] | `Session` 的 append / derive / request_header / request_context / tool_history、`ctx.sessions` 与生命周期 + 四个 `session/*` 事件 |
//! | [`cancel`] | 取消原语：`CancelToken` / `CancelReason`（P1-02 §6.1；全 crate 唯一的一份） |
//! | [`session_persistence`] | 持久化接缝（P1-02 §6.2）：`sessionPersistence` 服务键、`SessionPersistence` / `SessionHandle` / `SessionDeletionReservation` 全接口面、选项（带取消）与 8 个新码的拒绝面构造 |
//! | [`session_persistence_jsonl`] | JSONL 后端的注入接缝 `JsonlFileStore`（只定形状，D-P1-02-02；后端实现从 T2 起） |
//! | [`session_data_persisted`] | 持久 SessionData（模块声明占位；实现归 P1-02 / T5） |
//! | [`session_projection`] | 投影接缝（模块声明占位；实现归 P1-02 / T7） |
//! | [`session_checkpoint_policy`] | 检查点三个边界入口（模块声明占位；实现归 P1-02 / T7） |
//!
//! ## 边界
//!
//! - **依赖方向**：只向上依赖 `cordis-core`（+ `serde` / `serde_json`）；不含 `cordis-loader` /
//!   `cordis-runtime` / `cordis-wasm` / tokio / wasmtime / notify（`scripts/check-deps.sh` 断言）。
//! - **本单元不落**：持久化后端的实现（P1-02 的后续卡：JSONL 读回 / 压缩 / 租约 / 写入 / fork / 迁移）、
//!   消息投影的内置定义（批次 2）、客户端 `wire` / `summary`（评审定不做）。
//! - **服务名**：`sessions` / `sessionData` / `sessionPersistence` 三个服务键分别由 `session_store` /
//!   `session_data` / `session_persistence` 定形（§6.1 / §6.2）；`sessionProjections` 归 P1-02 / T7。
//! - 模块与骨架由 P1-01 / T1 定形（D-P1-01-14）：后来者只加模块、不改已有模块的对外导出。

#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rustdoc::broken_intra_doc_links)]
#![forbid(unsafe_code)]

pub mod cancel;
pub mod error;
pub mod scope;
pub mod session;
pub mod session_checkpoint_policy;
pub mod session_data;
pub mod session_data_persisted;
pub mod session_persistence;
pub mod session_persistence_jsonl;
pub mod session_projection;
pub mod session_store;
pub mod values;

pub use error::{DshError, ErrorCode};
