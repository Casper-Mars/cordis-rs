//! `sandbox`：同世界进程围栏的**接缝**（P1-07 / T3；方案 v1.0 §5.5 / §6.6 + v1.3 §2 的 I2 例外）。
//!
//! | 文件 | 内容 |
//! |---|---|
//! | [`values`] | 值层与错误面：`SandboxMode`（3 值）/ `ConfinedSandboxMode`（2 值）/ `SANDBOX_RUNNERS`（4 值）与 `SandboxRunner` / `SandboxEnforcement`（2 值）/ `SandboxExecutionPolicy` + `SandboxPolicy` / `RunnerFailureRule` / `ConfinedArgv` / `SandboxBackendDescription`；`SandboxErrorCode` **8 个码** + 四个具名错误类型 + 扁平错误面 `SandboxFault` |
//! | [`provider`] | 端口 `SandboxProvider`（`confine` + `describe` 默认 `Ok(None)`）与服务键 `SANDBOX`（`"sandbox"`，与 `FS` 同形） |
//! | [`roots`] | 可写根：[`canonical_path`] / [`workspace_writable_roots`] / [`writable_roots`] |
//! | [`diagnostics`] | 三个纯函数：[`classify_runner_failure`] / [`matches_signature`] / [`is_runner_spawn_failure`] |
//! | [`escalation`] | 升级词汇：`WIDER_MODES` / `ESCALATION_TARGETS` / `validate_escalation_args` / 三条模型可见文案 / `ESCALATION_SCHEMA_FIELDS` 三族 |
//! | [`bwrap`] | [`bwrap_profile_args`] + `BWRAP_DENIAL_SIGNATURES` / `BWRAP_RUNNER_FAILURE_RULES` |
//!
//! ## 边界
//!
//! - **服务依赖**（方案 v1.3 §1.5）：`sandbox` 不 `use` 任何服务模块（`tools` / `system_prompt` /
//!   `session_projection` / `session_store` / `session_data` / `agent*` / `llm*`），也不 `use` 那个策略
//!   服务模块；`session` **只**以 `SessionId` 值类型出现（v1.3 §2 的 I2 精确例外，全文唯一一处
//!   `use`，在 [`values`]）。
//! - **不落**（本单元之外）：平台后端（`sandbox_local`：选 runner + 拼 argv + 两张表）、策略服务与投影
//!   （`sandbox_policy`）、`approveEscalation` 编排与三语展示文案（P1-09，E7）、Landlock 的 profile 构造
//!   （E5）、Windows ACL（E6）、远端策略（E4）。
//! - **不 spawn 任何进程**：`confine` 只算 argv；真 spawn 在 P1-08。
//! - 错误码**不进** `error.rs` 的 37 条 `session.*` 码表（E17）。

pub mod bwrap;
pub mod diagnostics;
pub mod escalation;
pub mod provider;
pub mod roots;
pub mod values;

pub use bwrap::{bwrap_profile_args, BWRAP_DENIAL_SIGNATURES, BWRAP_RUNNER_FAILURE_RULES};
pub use diagnostics::{classify_runner_failure, is_runner_spawn_failure, matches_signature};
pub use escalation::{
    escalation_hint_marker, sandbox_denial_marker, sandbox_permissions_description,
    validate_escalation_args, wider_modes, EscalationSchemaFields, ESCALATION_SCHEMA_FIELDS,
    ESCALATION_TARGETS, WIDER_MODES,
};
pub use provider::{SandboxProvider, SANDBOX};
pub use roots::{canonical_path, workspace_writable_roots, writable_roots};
pub use values::{
    ConfinedArgv, ConfinedSandboxMode, RunnerFailureRule, SandboxBackendDescription,
    SandboxEnforcement, SandboxErrorCode, SandboxEscalationError, SandboxExecutionPolicy,
    SandboxFault, SandboxInvalidRootError, SandboxMode, SandboxPolicy, SandboxPreparationError,
    SandboxRunner, SandboxUnavailableError, SANDBOX_RUNNERS,
};
