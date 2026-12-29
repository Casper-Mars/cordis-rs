//! PTC 注册表的接口面（方案 §6.12 / §1 的表；账本 P105-B32；AC5）。
//!
//! 对应上游 `packages/core/tool-registry-ptc`（`index.ts#PtcToolRegistry`、`contracts.ts#RUN_CODE_NAME`）。
//! **本单元只落接口**：类型、端口、两个持久载荷、两条错误面与两个 ts 生成函数的签名；调用一律回
//! `Err(PtcNotImplemented)`，[PtcNotImplemented::into_tool_failure] 的失败码是 `CODE_RUN_UNAVAILABLE`
//! （§6.13 的「PTC 未实现」一行、§5.5 的 `CodeRunError`）。
//!
//! | 符号 | 角色 |
//! |---|---|
//! | [RUN_CODE_NAME] | 程序入口的保留名（`run_code`）：**不在本模块声明**，只 `pub use` 转出 `crate::tools` 的同一条常量（声明在 `tools::layers`；`tools` 的 `restrict` 拒的也是它）—— 别在这里另写 run_code 字面量 |
//! | [PtcConfig] | 程序调用限额（缺省 1024 / 10，§6.12） |
//! | [PtcToolRegistryOptions] / [PtcToolRegistry] | 注册表与选项：本期可构造，`program_entry()` 恒 `Err` |
//! | [PtcProgramRuntime] | 程序运行时的端口（批次 2 的 `ptc-runtime-node` 实现）；入参 / 出参见 [PtcDispatchRequest] / [PtcDispatchOutcome] |
//! | [PtcDispatchStartEventData] / [PtcDispatchEventData] | `tool/ptc-dispatch-start` 与 `tool/ptc-dispatch` 两个持久载荷（**只落类型**，派发在批次 2）与 [PTC_DISPATCH_LOG_EVENT] |
//! | [CodeRunErrorCode] / [PtcNotImplemented] | PTC 的两个码与「未实现」错误面 |
//! | [json_schema_to_ts] / [render_tools_sdk] | ts 生成的两个签名（本期恒 `Err`） |
//!
//! **明确留到批次 2**（§6.12 的「明确留到批次 2」清单；账本 §10 例外 E9）：本模块的 `impl ToolRegistry`
//! 与绑定条目、`ToolStep` 的绑定步骤、`ptc-calls`（子调用限流与 `<parent>:ptc:<n>` 子 id）、
//! `program-images`（程序镜像缓存）、`ts-types` 的完整实现（类型生成的输出形状）、
//! `tools/ptc-dispatch-log` 的实际派发、`client.ts` 与插件本体（`inject = ['tools', 'systemPrompt',
//! 'ptcRuntime']`，`ptcRuntime` 在批次 2）。
//!
//! ## 0c 根拒绝的口径（方案 §6.5 / D-P1-05-28；本模块只记口径，不接线）
//!
//! 端口 `ToolExecutionSource::reject` **本期恒 `None`** ⇒ 管线 §6.5 的 0c「根拒绝」这一格在管线里
//! **不可达、没有用例**（与账本 §10 例外 E9 同一口径；本卡**不填 `reject`、不加用例**）。批次 2 的
//! PTC 根实现时把 `reject` 接线对齐 §6.5 的 0c：**落端口给的那个 [ToolFailure] 的失败结果**
//! （`error_result(failure)`，**不是** `UNKNOWN_TOOL`）；**取消已触发 ⇒ 取消压过拒绝**（落
//! `ABORTED_BEFORE_DISPATCH`）。
//!
//! ## 依赖方向（方案 §4.2）
//!
//! 本模块只依赖 `tools` 的值层（`definition` / `result`）与 `cordis-core`（外加值类型 `crate::values`）；
//! 不依赖 `session_store` / `checkpoint` / 服务与管线（绑定条目与插件本体在批次 2，才需要它们）。
//! [RUN_CODE_NAME] 走 `tools` 模块根的 re-export（箭头是 `tool_registry_ptc` → `tools`）。

use std::fmt;

use cordis_core::LocalBoxFuture;
use serde_json::Value as JsonValue;

use crate::tools::definition::ToolDefinition;
use crate::tools::result::{ToolErrorCode, ToolErrorInfo, ToolFailure, CODE_RUN_ERROR_NAME};
use crate::values::{ContentBlock, ToolCallId, ToolSchema};

/// 程序入口的保留名（`run_code`）：**同一条常量**由 `tools` 提供（声明在 `tools::layers`、由
/// `tools` 模块根 re-export），这里只 `pub use` 转出 —— `tools` 的 `restrict` 拒的也是它
/// （方案 §6.12；T2 口径裁定：别在 ptc 里另写字面量）。
pub use crate::tools::RUN_CODE_NAME;

/// 「PTC 还没实现」的人读消息（[PtcNotImplemented] 的 `Display` 与 [PtcNotImplemented::into_tool_failure]
/// 共用；`Error: <message>` 的 `<message>` 部分不带 `Error: ` 前缀）。
const NOT_IMPLEMENTED_MESSAGE: &str =
    "the PTC program runtime is not implemented in this unit; the PTC registry lands in batch 2";

/// 程序执行限额（方案 §6.12；上游 `config.ts` 的 `Config`）：缺省
/// `max_sub_calls_per_minute = 1024`、`max_parallel_sub_calls = 10`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PtcConfig {
    /// 每 1 分钟（按解析后的运行超时折算）允许的子调用尝试次数（上游 `maxSubCallsPerMinute`，缺省 1024）。
    pub max_sub_calls_per_minute: u32,
    /// 可重叠的并发安全程序子调用上限（上游 `maxParallelSubCalls`，缺省 10；为 1 则子调用串行）。
    pub max_parallel_sub_calls: u32,
}

impl Default for PtcConfig {
    fn default() -> Self {
        Self {
            max_sub_calls_per_minute: 1024,
            max_parallel_sub_calls: 10,
        }
    }
}

/// PTC 注册表的选项（方案 §6.12；上游 `PtcToolRegistryOptions` 的 Rust 面）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtcToolRegistryOptions {
    /// 程序入口的模型可见名字（根注册表用 [RUN_CODE_NAME]）。
    pub name: String,
    /// 能力说明（替换运行时缺省的入口描述；`None` = 用缺省）。
    pub description: Option<String>,
    /// 程序调用限额（缺省 [PtcConfig::default]）。
    pub config: PtcConfig,
}

/// PTC 注册表（**接口期占位**，方案 §6.12）：一条程序入口（[RUN_CODE_NAME]），其余工具是程序内绑定。
/// 本期只有选项与 [PtcToolRegistry::program_entry] 的签名 —— `impl ToolRegistry` 与绑定条目留批次 2。
#[derive(Debug, Clone)]
pub struct PtcToolRegistry {
    options: PtcToolRegistryOptions,
}

impl PtcToolRegistry {
    /// 可构造（选项原样存着；不查服务、不装插件 —— 接口期的构造是纯的）。
    pub fn new(options: PtcToolRegistryOptions) -> Self {
        Self { options }
    }

    /// 构造时给的选项。
    pub fn options(&self) -> &PtcToolRegistryOptions {
        &self.options
    }

    /// 程序入口的定义（方案 §6.12）：**本期恒 `Err(PtcNotImplemented)`** —— 入口的执行体随 PTC 运行时
    /// （`ptc-runtime-node`）在批次 2 落地。
    ///
    /// # Errors
    ///
    /// 恒 [PtcNotImplemented]（本期）。
    pub fn program_entry(&self) -> Result<ToolDefinition, PtcNotImplemented> {
        Err(PtcNotImplemented)
    }
}

/// 一次子调用派发请求（端口 [PtcProgramRuntime::dispatch] 的入参）。
///
/// **字段形状留到批次 2**：方案 v1.5 §6.12 只给出了端口签名里的类型名，没定字段 —— 随
/// `ptc-runtime-node` 的绑定条目一起定形，本期只占位（让端口签名可编译）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PtcDispatchRequest {}

/// 一次子调用派发的结果（端口 [PtcProgramRuntime::dispatch] 的出参）。
///
/// 同 [PtcDispatchRequest]：字段形状留到批次 2，本期只占位。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PtcDispatchOutcome {}

/// PTC 程序运行时的端口（方案 §6.12）：**只有 trait**，实现方是批次 2 的 `ptc-runtime-node`。
pub trait PtcProgramRuntime {
    /// 派发一次程序子调用（批次 2 的实现方填行为；本单元只有端口声明）。
    fn dispatch(
        &self,
        request: PtcDispatchRequest,
    ) -> LocalBoxFuture<'static, Result<PtcDispatchOutcome, ToolFailure>>;
}

/// PTC 程序执行的两个码（方案 §6.12；上游 `errors.ts` 的 `CODE_RUN_ERROR_CODES` 逐字）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CodeRunErrorCode {
    /// `CODE_RUN_FAILED`：程序运行失败（批次 2）。
    CodeRunFailed,
    /// `CODE_RUN_UNAVAILABLE`：注册表还没跑起来（本期「未实现」给的就是这个码）。
    CodeRunUnavailable,
}

impl CodeRunErrorCode {
    /// 全部两个码（顺序 = 上游 `CODE_RUN_ERROR_CODES`）。
    pub const ALL: [CodeRunErrorCode; 2] = [
        CodeRunErrorCode::CodeRunFailed,
        CodeRunErrorCode::CodeRunUnavailable,
    ];

    /// 稳定机器码（大写词，逐字同上游）。
    pub const fn as_str(self) -> &'static str {
        match self {
            CodeRunErrorCode::CodeRunFailed => "CODE_RUN_FAILED",
            CodeRunErrorCode::CodeRunUnavailable => "CODE_RUN_UNAVAILABLE",
        }
    }
}

impl fmt::Display for CodeRunErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 「PTC 还没实现」的错误面（方案 §6.12）：`Display` + `std::error::Error`，并能落成模型可见的失败
/// （[PtcNotImplemented::into_tool_failure] ⇒ `info = { name: "CodeRunError", code: "CODE_RUN_UNAVAILABLE" }`，
/// §5.5 的表 / §6.13 的「PTC 未实现」一行）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PtcNotImplemented;

impl PtcNotImplemented {
    /// 变成管线 / 结果面认的 [ToolFailure]：消息 + `info = { name: "CodeRunError",
    /// code: "CODE_RUN_UNAVAILABLE" }`（`name` 取 §5.5 表的 `CodeRunError`，`code` 取
    /// `ToolErrorCode::CodeRunUnavailable`）。
    pub fn into_tool_failure(self) -> ToolFailure {
        ToolFailure::with_info(
            NOT_IMPLEMENTED_MESSAGE,
            ToolErrorInfo::new(
                CODE_RUN_ERROR_NAME,
                ToolErrorCode::CodeRunUnavailable.as_str(),
            ),
        )
    }
}

impl fmt::Display for PtcNotImplemented {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(NOT_IMPLEMENTED_MESSAGE)
    }
}

impl std::error::Error for PtcNotImplemented {}

/// `tool/ptc-dispatch-start` 的持久载荷（方案 §5.7 / §6.12；上游 `types.ts#PtcDispatchStartEventData`）：
/// 一条程序内子调用开始时的 5 个字段。**只落类型**，派发在批次 2（账本 §10 例外 E9）。
#[derive(Debug, Clone, PartialEq)]
pub struct PtcDispatchStartEventData {
    /// 外层执行树根的调用 id（上游 `rootCallId` = `exec.rootCallId`）。
    pub root_call_id: ToolCallId,
    /// 父 `run_code` 调用的 id（上游 `parentCallId` = `exec.callId`）。
    pub parent_call_id: ToolCallId,
    /// 不透明的子调用 id（新调用用 `<parent>:ptc:<n>`，批次 2）。
    pub sub_call_id: ToolCallId,
    /// 被派发的子工具名。
    pub name: String,
    /// 派发那一刻的 JSON 归一化参数（上游 `arguments: unknown`；这里用无损 JSON 值）。
    pub arguments: JsonValue,
}

/// `tool/ptc-dispatch` 的持久载荷（方案 §5.7 / §6.12；上游 `types.ts#PtcDispatchEventData`）：
/// 上面 5 个字段 + 结算结果（`is_error` / `content` / `meta?` / `error?`）。**只落类型**，派发在批次 2。
#[derive(Debug, Clone, PartialEq)]
pub struct PtcDispatchEventData {
    /// 外层执行树根的调用 id（上游 `rootCallId`）。
    pub root_call_id: ToolCallId,
    /// 父 `run_code` 调用的 id（上游 `parentCallId`）。
    pub parent_call_id: ToolCallId,
    /// 与 `tool/ptc-dispatch-start` 配对的子调用 id（上游 `subCallId`）。
    pub sub_call_id: ToolCallId,
    /// 被派发的子工具名。
    pub name: String,
    /// 与开始事件同一份 JSON 归一化参数。
    pub arguments: JsonValue,
    /// 子调用是否以失败结算（上游 `isError`）。
    pub is_error: bool,
    /// 子调用完整的模型可见内容（与 `tool/result` 同一套内容块词汇）。
    pub content: Vec<ContentBlock>,
    /// 可重放的呈现元数据（上游 `meta?`；`None` 就整字段省略）。
    pub meta: Option<JsonValue>,
    /// 失败身份与细节（上游 `error?`；`None` 就整字段省略）。
    pub error: Option<ToolErrorInfo>,
}

/// `tools/ptc-dispatch-log` 瀑布事件名（方案 §6.12；账本 §10 例外 E9）：本期只落常量与两个载荷类型，
/// 实际派发在批次 2。
pub const PTC_DISPATCH_LOG_EVENT: &str = "tools/ptc-dispatch-log";

/// JSON Schema → TypeScript 类型文本（方案 §6.12；上游 `ts-types.ts` 的接口期签名）：**本期恒
/// `Err(PtcNotImplemented)`** —— 类型生成的输出形状留批次 2（账本 §10 例外 E9）。
///
/// # Errors
///
/// 恒 [PtcNotImplemented]（本期）。
pub fn json_schema_to_ts(schema: &JsonValue) -> Result<String, PtcNotImplemented> {
    let _ = schema;
    Err(PtcNotImplemented)
}

/// 已注册工具的 schema → `tools` SDK 文本（方案 §6.12；上游 `ts-types.ts#renderToolsSdk` 的接口期签名）：
/// **本期恒 `Err(PtcNotImplemented)`** —— 输出形状留批次 2（账本 §10 例外 E9）。
///
/// # Errors
///
/// 恒 [PtcNotImplemented]（本期）。
pub fn render_tools_sdk(schemas: &[ToolSchema]) -> Result<String, PtcNotImplemented> {
    let _ = schemas;
    Err(PtcNotImplemented)
}
