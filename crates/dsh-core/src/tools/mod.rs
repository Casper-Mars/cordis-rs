//! 工具注册与执行管线（P1-05）：本卡（T1）先落**值层与纯算法层**，注册表 / 服务 / 管线 / 钩子 /
//! 审批 / 时钟 / 批 / 检查点由后续卡在同一目录追加（方案 §4.1 / §5.1 / §5.2 / §5.3 / §5.4）。
//!
//! | 子模块 | 层 | 职责 |
//! |---|---|---|
//! | [`definition`] | 值 | 工具定义（[`define_tool`] / [`try_define_tool`] 链式构造，纯、不查服务）、输出声明 `{ schema, render }`、模型可见投影 [`project_tool_schema`] |
//! | [`json_schema`] | 纯算法 | JSON Schema 闭环关键字表（8 约束 + 4 注解）与 [`assert_supported_schema`] / [`validate_value`]（违规按遍历序） |
//! | [`result`] | 值 | 结果与失败形状（`ToolOutcome` / `ToolSuccess` / `ToolFailureOutcome` / `ToolFailure` / `ToolErrorInfo` / `ToolErrorCode`）、六个规范结果构造、成功值的归一；两个失败族 `ToolFault` / `CompositionFault`（§5.5） |
//! | [`execution`] | 值 | 执行上下文（`ToolCallContext` / `ToolExecution` / `ToolRunContext` / `StepDeclarations`）、决策枚举（`PreToolDecision` / `PostToolDecision` / `ToolGuardDenial` / `ToolRestriction`）与参数整形 `shape_arguments` |
//!
//! 分层判据（方案 §4.1）：值层只含数据与 `derive`，不含 `Context` / 服务键 / `Plugin`；纯算法层给输入
//! 算输出，不读时钟、不查服务、不写状态。
//!
//! 依赖方向（方案 §4.2 规则 ①，可断言）：值层四文件（`definition` / `result` / `execution` /
//! `json_schema`）不 `use` 服务 / 管线 / 钩子 / 会话运行时模块（`crate::tools::service` /
//! `pipeline` / `hooks` / `crate::session_store`）。`Session` 句柄在这里转一手：模块根
//! `use crate::session_store::Session;`，值层文件只写 `use super::Session;`（会话不是值层的依赖面，
//! D-P1-05-09 的妥协只落在模块根）。
//!
//! 工具错误码是**第三个错误族**（D-P1-05-08）：`ToolErrorCode` 大写词，与上游逐字；`error.rs` 的
//! 37 条 `session.*` 一行不改。

// 值层唯一的会话转手：D-P1-05-09 的妥协面（`tools` 认识 `session_store`）只落在模块根这一行；
// definition / json_schema / result / execution 四个值层文件的正文一个 `session_store` 都不出现
// （`p105_b1` 的源码断言按「四文件正文不含 session_store 子串」+「本文件恰有一处
// `use crate::session_store::Session;`」守）。
use crate::session_store::Session;

pub mod definition;
pub mod execution;
pub mod json_schema;
pub mod layers;
pub mod registry;
pub mod result;
pub mod service;

pub use definition::{
    define_tool, project_tool_schema, try_define_tool, ToolBody, ToolDefinition, ToolGuidance,
    ToolOutputDefinition, ToolRender,
};
pub use execution::{
    shape_arguments, validate_arguments, CallParent, ExecutionToken, PostToolDecision,
    PreToolDecision, StepDeclarations, ToolCallContext, ToolExecution, ToolGuardDenial,
    ToolRestriction, ToolRunContext,
};
pub use json_schema::{
    assert_supported_schema, is_lossless_json, validate_value, ANNOTATION_KEYWORDS,
    CONSTRAINT_KEYWORDS, SCHEMA_TYPES,
};
pub use result::{
    aborted_before_dispatch_result, aborted_result, blocked_result, create_success_result,
    denied_result, error_result, timeout_result, CompositionFault, ToolErrorCode, ToolErrorInfo,
    ToolFailure, ToolFailureOutcome, ToolFault, ToolOutcome, ToolSuccess,
};

pub use layers::{
    resolve_tool_list, CompiledRestriction, ToolCandidate, ToolGuard, ToolLayer, ToolLayers,
    ToolNames, RUN_CODE_NAME,
};
pub use registry::{NativeToolRegistry, ToolRegistry};
pub use service::{
    ToolChangeListener, ToolsDiagnostics, ToolsPlugin, ToolsService, HOOK_CHANGE, HOOK_EXECUTE,
    HOOK_POST_EXECUTE, HOOK_PRE_EXECUTE, HOOK_RESULT, TOOLS,
};
