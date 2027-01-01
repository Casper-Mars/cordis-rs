//! `fs`：文件系统的**接缝**（P1-07 / T1；方案 v1.0 §4.1 / §5.1 / §5.2 / §6.1 / §6.3 + v1.1 §5 / §6
//! + v1.3 §1.2 / §3）。
//!
//! | 文件 | 内容 |
//! |---|---|
//! | [`values`] | 值层：`FsTargetKey` / `FsTarget` / `FsVersion` / `FsObservation` / `FsInfo` + `FsKind` / `FsPathInfo` + `FsPathKind` / `FsDirEntry` / `FsWriteIntent` / `FsEditRequest` / `FsWriteOutcome` + `WriteOperation` / `FsEditOutcome` / `FsRegularRead` / `FsDeleteOutcome` / `FsMoveOutcome` + `FsMoveSourceFailure` / `MoveOptions` |
//! | [`error`] | 错误面：`FsErrorCode` **16 码**（闭集）+ `FsFault`（`Display` / `std::error::Error`）+ `from_errno`（宿主 errno 归类） |
//! | [`provider`] | 端口 `FileSystem`（**21 个方法 = 16 必须 + 5 默认**）+ 服务键 `FS`（`"fs"`）+ `FsWatchDisposer` |
//! | [`hooks`] | 四条产品层钩子链（`fs/write-intent` / `fs/edit-intent` / `fs/delete-intent` / `fs/observed`）与 `FsHookChain` |
//!
//! ## 边界（可断言）
//!
//! - **服务依赖为零**（方案 v1.3 §1.5 / 不变式 I2）：`fs` 不 `use` 任何服务模块（`session` / `tools` /
//!   `system_prompt` / `session_projection` / `session_store` / `session_data` / `agent*` / `llm*`），
//!   也不 `use crate::sandbox_policy`（那是服务）。
//! - **类型面依赖只有三处值**（v1.3 §1.2）：`crate::cancel::CancelToken`、
//!   `crate::sandbox::{SandboxMode, SandboxExecutionPolicy}`、`crate::fs_patch::PatchHunk`；
//!   另加 `crate::error::DshError`（`fs/observed` 监听者的失败通道，方案 §6.3 写死；它是错误词汇、
//!   不是服务 —— `error.rs` 的 37 条 `session.*` 码表**一行不改**，E17）。
//! - **不落**（本单元之外）：本地后端（`fs_local`：解析 / 原子发布 / 版本令牌 / 行尾 / basis / 取消点 /
//!   插件 `fs-local`）、围栏装饰器（`fs_sandbox`）、补丁算法（`fs_patch`）、策略服务（`sandbox_policy`）。
//! - **`watch` 只有默认拒绝**（E1）：P1 无实现者、无调用者；真实现的依赖面决策留批次 2。
//! - **零内建监听者**（I14）：四条钩子链建出来都是空的。

pub mod error;
pub mod hooks;
pub mod provider;
pub mod values;

pub use error::{from_errno, FsErrorCode, FsFault};
pub use hooks::{
    FsHookChain, DELETE_INTENT_EVENT, EDIT_INTENT_EVENT, OBSERVED_EVENT, WRITE_INTENT_EVENT,
};
pub use provider::{FileSystem, FsWatchDisposer, FS};
pub use values::{
    FsDeleteOutcome, FsDirEntry, FsEditOutcome, FsEditRequest, FsInfo, FsKind, FsMoveOutcome,
    FsMoveSourceFailure, FsObservation, FsPathInfo, FsPathKind, FsRegularRead, FsTarget,
    FsTargetKey, FsVersion, FsWriteIntent, FsWriteOutcome, MoveOptions, WriteOperation,
};
