//! 结果与失败的值形状 + 六个规范结果构造（方案 §5.4 / §5.5 / §6.5 3d / §6.13；账本 P105-B19 / B20 / B22）。
//!
//! 失败结果是「不崩、不吞」（AC2）的载体，三条不变式写进类型：
//!
//! 1. `content` 恒为至少一个文本块，形如 `Error: <message>`（`message` **不带** `Error: ` 前缀）；
//! 2. 失败**没有** `value`（`ToolFailureOutcome` 里根本没有这个字段）；
//! 3. 失败**必带** `failure`（`message` + 可选的 `info`）。
//!
//! **六个规范结果构造只在 T1 写一次**（T3 / T4 只调用）：`error` / `denied` / `aborted` /
//! `aborted_before_dispatch` / `timeout` / `blocked`。成功值的**归一**（3d：`validate_value` +
//! `render`，方案 §4.7 #8）也在这里：`create_success_result` 是纯算法，违约 / `render` 抛错都落成
//! `INVALID_TOOL_OUTPUT` 的 `ToolFailure`。
//!
//! `ToolErrorCode` 是**第三个错误族**（D-P1-05-08）：大写词，与上游逐字；`error.rs` 的 37 条
//! `session.*` 一行不改。`ToolFault` 与 `CompositionFault`（§5.5 / D-P1-05-20）也在本文件：两个失败族
//! 只在服务 / 注册表面回类型，不外泄成模型可见码。

use std::fmt;
use std::panic::{catch_unwind, AssertUnwindSafe};

use serde_json::Value as JsonValue;

use crate::tools::definition::ToolOutputDefinition;
use crate::tools::json_schema::validate_value;
use crate::values::{ContentBlock, JsonObject, TextBlock, UserMessage};

/// 取消结算的 `error.name`（§5.5 的表）。
pub const ABORT_ERROR_NAME: &str = "AbortError";
/// 超时结算的 `error.name`（§5.5 的表）。
pub const TIMEOUT_ERROR_NAME: &str = "ToolTimeoutError";
/// 输出违约的 `error.name`（§5.5 的表）。
pub const OUTPUT_ERROR_NAME: &str = "ToolOutputError";
/// 未知工具（没有可见定义 / 步没声明 / 派发时被撤）的 `error.name`：上游 `ToolNotFoundError` 显式把
/// `name` 设为 `ToolNotFoundError`（`contracts.ts:407-423`），管线 `errorInfo()` 取 `{ name, code }`；
/// 本仓库 P1-01 的 `tool/result` 载荷 `ToolResultError.name` 是必填 String，所以这里**不能留空串**。
pub const TOOL_NOT_FOUND_ERROR_NAME: &str = "ToolNotFoundError";
/// 组合失败（歧义 / 环）的 `error.name`（§5.5 的表）。
pub const COMPOSITION_ERROR_NAME: &str = "ToolCompositionError";
/// 注册表不可用的 `error.name`（§5.5 的表）。
pub const REGISTRY_UNAVAILABLE_ERROR_NAME: &str = "ToolRegistryUnavailableError";
/// 审批拒绝 / 取消 / 不可用的 `error.name`（§5.5 的表）。
pub const APPROVAL_ERROR_NAME: &str = "ApprovalError";
/// 检查点失败（P1-02 的 `DshError`）的 `error.name`（§5.5 的表；码沿用 `session.*`）。
pub const SESSION_ERROR_NAME: &str = "SessionError";
/// PTC 未实现的 `error.name`（§5.5 的表）。
pub const CODE_RUN_ERROR_NAME: &str = "CodeRunError";
/// 体缺上下文 / 嵌套调用的 `error.name`（§6.14 / §5.5 的表）。
pub const CONTEXT_UNAVAILABLE_ERROR_NAME: &str = "ToolContextUnavailableError";

/// 工具错误码（§5.5）：14 个大写词，`as_str()` 是稳定机器码（与上游逐字）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolErrorCode {
    /// `ABORTED`：体已被调、调用方取消 ⇒ 成功结果改判。
    Aborted,
    /// `ABORTED_BEFORE_DISPATCH`：体还没被调就取消。
    AbortedBeforeDispatch,
    /// `UNKNOWN_TOOL`：没有可见定义 / 步没声明 / 派发时被撤。
    UnknownTool,
    /// `INVALID_TOOL_OUTPUT`：成功值不合 `output.schema`，或 `render` 抛错。
    InvalidToolOutput,
    /// `INVALID_TOOL_COMPOSITION`：注册表组合失败（歧义 / 环）。
    InvalidToolComposition,
    /// `TOOL_CONTEXT_UNAVAILABLE`：体缺上下文 / 嵌套调用本期不支持。
    ToolContextUnavailable,
    /// `TOOL_TIMEOUT`：`timeout_ms` 到点。
    ToolTimeout,
    /// `TOOL_REGISTRY_UNAVAILABLE`：没有活根。
    ToolRegistryUnavailable,
    /// `UNSUPPORTED_SCHEMA`：原始 schema 违约关键字闭集。
    UnsupportedSchema,
    /// `APPROVAL_REJECTED`：审批被拒。
    ApprovalRejected,
    /// `APPROVAL_CANCELLED`：审批被取消。
    ApprovalCancelled,
    /// `APPROVAL_UNAVAILABLE`：要审批但没有审批服务 / 作用域 / 会话。
    ApprovalUnavailable,
    /// `CODE_RUN_UNAVAILABLE`：PTC 未实现。
    CodeRunUnavailable,
    /// `CODE_RUN_FAILED`：PTC 程序执行失败（批次 2）。
    CodeRunFailed,
}

impl ToolErrorCode {
    /// 全部 14 个码（顺序 = 方案 §5.5 的表）。
    pub const ALL: [ToolErrorCode; 14] = [
        ToolErrorCode::Aborted,
        ToolErrorCode::AbortedBeforeDispatch,
        ToolErrorCode::UnknownTool,
        ToolErrorCode::InvalidToolOutput,
        ToolErrorCode::InvalidToolComposition,
        ToolErrorCode::ToolContextUnavailable,
        ToolErrorCode::ToolTimeout,
        ToolErrorCode::ToolRegistryUnavailable,
        ToolErrorCode::UnsupportedSchema,
        ToolErrorCode::ApprovalRejected,
        ToolErrorCode::ApprovalCancelled,
        ToolErrorCode::ApprovalUnavailable,
        ToolErrorCode::CodeRunUnavailable,
        ToolErrorCode::CodeRunFailed,
    ];

    /// 稳定机器码（大写词，逐字同上游）。
    pub const fn as_str(self) -> &'static str {
        match self {
            ToolErrorCode::Aborted => "ABORTED",
            ToolErrorCode::AbortedBeforeDispatch => "ABORTED_BEFORE_DISPATCH",
            ToolErrorCode::UnknownTool => "UNKNOWN_TOOL",
            ToolErrorCode::InvalidToolOutput => "INVALID_TOOL_OUTPUT",
            ToolErrorCode::InvalidToolComposition => "INVALID_TOOL_COMPOSITION",
            ToolErrorCode::ToolContextUnavailable => "TOOL_CONTEXT_UNAVAILABLE",
            ToolErrorCode::ToolTimeout => "TOOL_TIMEOUT",
            ToolErrorCode::ToolRegistryUnavailable => "TOOL_REGISTRY_UNAVAILABLE",
            ToolErrorCode::UnsupportedSchema => "UNSUPPORTED_SCHEMA",
            ToolErrorCode::ApprovalRejected => "APPROVAL_REJECTED",
            ToolErrorCode::ApprovalCancelled => "APPROVAL_CANCELLED",
            ToolErrorCode::ApprovalUnavailable => "APPROVAL_UNAVAILABLE",
            ToolErrorCode::CodeRunUnavailable => "CODE_RUN_UNAVAILABLE",
            ToolErrorCode::CodeRunFailed => "CODE_RUN_FAILED",
        }
    }
}

impl fmt::Display for ToolErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 结构化错误身份（§5.4；同时就是 `tool/result` 载荷 `error{name, code, reason?}` 的源）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolErrorInfo {
    /// `error.name`（§5.5 的表；未知工具也是 `ToolNotFoundError` —— 它进 `tool/result` 的持久日志，
    /// 必填、不留空串）。
    pub name: String,
    /// `error.code`（`ToolErrorCode::as_str()` 或 `session.*` 码）。
    pub code: String,
    /// 面向用户的细节：进日志、**不进** `content`（§11）。
    pub reason: Option<String>,
}

impl ToolErrorInfo {
    /// 只给 `name` 与 `code`（`reason` 缺省 `None`）。
    pub fn new(name: impl Into<String>, code: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            code: code.into(),
            reason: None,
        }
    }

    /// 附上 `reason`（只进日志，不进模型可见内容）。
    pub fn with_reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

/// 失败细节（§5.4）：`message` **不带** `Error: ` 前缀。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolFailure {
    /// 人读消息（`Error: <message>` 的 `message`）。
    pub message: String,
    /// 结构化错误身份（可选）。
    pub info: Option<ToolErrorInfo>,
}

impl ToolFailure {
    /// 只有消息（`info` 缺省 `None`）。
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            info: None,
        }
    }

    /// 消息 + 错误身份。
    pub fn with_info(message: impl Into<String>, info: ToolErrorInfo) -> Self {
        Self {
            message: message.into(),
            info: Some(info),
        }
    }
}

/// 成功值形状（§5.4）：`value` 只在本次调用内可见，**不进日志**（只有 `content` 进）。
#[derive(Debug, Clone, PartialEq)]
pub struct ToolSuccess {
    /// 规范化过的成功值（过 `output.schema`）。
    pub value: JsonValue,
    /// 模型可见内容块（`output.render` 的输出，顺序即渲染顺序）。
    pub content: Vec<ContentBlock>,
    /// 可选元数据（进 `tool/result` 的 `data.meta`）。
    pub meta: Option<JsonValue>,
    /// 体延迟的上下文（`deferContext` 的顺序）。
    pub additional_contexts: Vec<UserMessage>,
    /// `concludeTurn` 标记（只挂在成功结果上，§5.4 / P105-B27）。
    pub concludes_turn: bool,
}

/// 失败值形状（§5.4）：**没有** `value`（类型上不可达），**必带** `failure`。
#[derive(Debug, Clone, PartialEq)]
pub struct ToolFailureOutcome {
    /// 模型可见内容块（至少一个文本块，首块以 `Error: ` 起）。
    pub content: Vec<ContentBlock>,
    /// 可选元数据（进 `tool/result` 的 `data.meta`）。
    pub meta: Option<JsonValue>,
    /// 失败细节（恒在）。
    pub failure: ToolFailure,
    /// 上下文（取消 / blocked 时可能带 `prior` 的上下文）。
    pub additional_contexts: Vec<UserMessage>,
}

/// 一次调用的结果（§5.4）：成功或失败。
#[derive(Debug, Clone, PartialEq)]
pub enum ToolOutcome {
    /// 成功（带 `value` 与 `content`）。
    Success(ToolSuccess),
    /// 失败（没有 `value`）。
    Failure(ToolFailureOutcome),
}

impl ToolOutcome {
    /// 是否失败（`isError`）。
    pub fn is_error(&self) -> bool {
        matches!(self, ToolOutcome::Failure(_))
    }

    /// 成功值（失败恒 `None`）。
    pub fn value(&self) -> Option<&JsonValue> {
        match self {
            ToolOutcome::Success(success) => Some(&success.value),
            ToolOutcome::Failure(_) => None,
        }
    }

    /// 模型可见内容块。
    pub fn content(&self) -> &[ContentBlock] {
        match self {
            ToolOutcome::Success(success) => &success.content,
            ToolOutcome::Failure(failure) => &failure.content,
        }
    }

    /// 失败细节（成功恒 `None`）。
    pub fn failure(&self) -> Option<&ToolFailure> {
        match self {
            ToolOutcome::Success(_) => None,
            ToolOutcome::Failure(failure) => Some(&failure.failure),
        }
    }

    /// 本次调用的上下文（成功即 `additional_contexts`，失败同名字段）。
    pub fn additional_contexts(&self) -> &[UserMessage] {
        match self {
            ToolOutcome::Success(success) => &success.additional_contexts,
            ToolOutcome::Failure(failure) => &failure.additional_contexts,
        }
    }

    /// 取出失败那一支（成功回 `None`）。
    pub fn into_failure(self) -> Option<ToolFailureOutcome> {
        match self {
            ToolOutcome::Success(_) => None,
            ToolOutcome::Failure(failure) => Some(failure),
        }
    }
}

fn text_block(text: impl Into<String>) -> ContentBlock {
    ContentBlock::Text(TextBlock {
        text: text.into(),
        extra: JsonObject::new(),
    })
}

fn failure_outcome(
    failure: ToolFailure,
    content: Vec<ContentBlock>,
    additional_contexts: Vec<UserMessage>,
) -> ToolOutcome {
    ToolOutcome::Failure(ToolFailureOutcome {
        content,
        meta: None,
        failure,
        additional_contexts,
    })
}

/// 1/6 规范结果构造 `error`：通用失败结果（体抛 `ToolFailure` / 未知工具 / 输出违约 / 钩子报错）。
/// `content` 恒为一个文本块 `Error: <message>`。
pub fn error_result(failure: ToolFailure) -> ToolOutcome {
    let content = vec![text_block(format!("Error: {}", failure.message))];
    failure_outcome(failure, content, Vec::new())
}

/// 规范结果构造 `denied`：策略 / 守卫 / 审批拒绝（`Error: <reason>`，`info` 可省略）。
/// 与 `error_result` 同一形状；单独的构造让拒绝面在调用点一眼可读。
pub fn denied_result(reason: &str, info: Option<ToolErrorInfo>) -> ToolOutcome {
    error_result(ToolFailure {
        message: reason.to_string(),
        info,
    })
}

/// 规范结果构造 `aborted`：体已被调、调用方取消 ⇒ `ABORTED`（`Error: tool call aborted`）。
/// `additional_contexts` 来自取消前的那个结果（上游 `prior`），没有就给空表。
pub fn aborted_result(additional_contexts: Vec<UserMessage>) -> ToolOutcome {
    failure_outcome(
        ToolFailure::with_info(
            "tool call aborted",
            ToolErrorInfo::new(ABORT_ERROR_NAME, ToolErrorCode::Aborted.as_str()),
        ),
        vec![text_block("Error: tool call aborted")],
        additional_contexts,
    )
}

/// 规范结果构造 `aborted-before-dispatch`：体还没被调就取消 ⇒ `ABORTED_BEFORE_DISPATCH`
/// （`Error: tool call aborted before dispatch`）。
pub fn aborted_before_dispatch_result(additional_contexts: Vec<UserMessage>) -> ToolOutcome {
    failure_outcome(
        ToolFailure::with_info(
            "tool call aborted before dispatch",
            ToolErrorInfo::new(
                ABORT_ERROR_NAME,
                ToolErrorCode::AbortedBeforeDispatch.as_str(),
            ),
        ),
        vec![text_block("Error: tool call aborted before dispatch")],
        additional_contexts,
    )
}

/// 规范结果构造 `timeout`：`timeout_ms` 到点 ⇒ `TOOL_TIMEOUT`，文案逐字
/// `tool call timed out after <ms>ms`（§4.4 ① / §6.6）。
pub fn timeout_result(timeout_ms: u64) -> ToolOutcome {
    error_result(ToolFailure::with_info(
        format!("tool call timed out after {timeout_ms}ms"),
        ToolErrorInfo::new(TIMEOUT_ERROR_NAME, ToolErrorCode::ToolTimeout.as_str()),
    ))
}

/// 规范结果构造 `blocked`：`post-execute` 的 `Block` —— `feedback` 原样即 `content`，
/// `message` 取文本块拼接（空则那句默认文案），`info` 可省略（§6.5 第 4 步 / §7.2）。
pub fn blocked_result(
    feedback: Vec<ContentBlock>,
    info: Option<ToolErrorInfo>,
    additional_contexts: Vec<UserMessage>,
) -> ToolOutcome {
    let message = blocked_message(&feedback);
    failure_outcome(ToolFailure { message, info }, feedback, additional_contexts)
}

/// `block` 的 message 推导（上游 `failureMessageFromContent`）：文本块取 `text`、非文本块写
/// `[<type> content]`，按 `\n` 拼接；空则 `tool result blocked by post-execute policy`。
fn blocked_message(content: &[ContentBlock]) -> String {
    let text = content
        .iter()
        .map(|block| match block {
            ContentBlock::Text(text) => text.text.clone(),
            other => format!("[{} content]", other.block_type()),
        })
        .collect::<Vec<_>>()
        .join("\n");
    if text.is_empty() {
        "tool result blocked by post-execute policy".to_string()
    } else {
        text
    }
}

/// 3d 的归一（纯算法；§4.7 #8）：先 `validate_value` 再 `render`。
///
/// - 成功值过 `output.schema`、`render(args, value)` 给出内容块（顺序原样保留）；
/// - 值违约 ⇒ `Err(ToolFailure)`（消息 `tool "<name>" returned invalid output: <违规清单>`，
///   `info = { name: "ToolOutputError", code: "INVALID_TOOL_OUTPUT" }`）；
/// - `render` 抛 panic ⇒ 同码的 `Err`，消息点名 `output.render failed`（不外泄栈 / 路径；前提是
///   unwind profile，见函数体里的注释）；
/// - 上游 `createSuccessResult` 在 `render` 之后还有一步 `snapshotProjection`（`render` 的结果必须是
///   无损 JSON，`pipeline.ts:728-740`）：Rust 侧的 `render` 返回 `Vec<ContentBlock>`（强类型，
///   `ContentBlock` 自身就是无损 JSON 的形状），那一步**不可达**，所以这里没有对应的运行时检查
///   （T6 记账本的口径）。
pub fn create_success_result(
    tool_name: &str,
    output: &ToolOutputDefinition,
    args: &JsonValue,
    value: JsonValue,
) -> Result<ToolSuccess, ToolFailure> {
    let violations = validate_value(&output.schema, &value, "value");
    if !violations.is_empty() {
        return Err(invalid_output_failure(tool_name, &violations));
    }
    // 前提：依赖 unwind profile（工作区没有 `panic = "abort"` 配置）；若将来把 profile 改成
    // `panic = "abort"`，这里的 `catch_unwind` 会退化成进程中止 —— `render` panic 不再落成
    // `INVALID_TOOL_OUTPUT`，而是直接杀掉进程。
    let rendered = match catch_unwind(AssertUnwindSafe(|| (output.render)(args, &value))) {
        Ok(rendered) => rendered,
        Err(payload) => {
            return Err(invalid_output_failure(
                tool_name,
                &[render_failure_detail(payload.as_ref())],
            ));
        }
    };
    Ok(ToolSuccess {
        value,
        content: rendered,
        meta: None,
        additional_contexts: Vec::new(),
        concludes_turn: false,
    })
}

fn invalid_output_failure(tool_name: &str, violations: &[String]) -> ToolFailure {
    ToolFailure::with_info(
        format!(
            "tool \"{tool_name}\" returned invalid output: {}",
            violations.join("; ")
        ),
        ToolErrorInfo::new(OUTPUT_ERROR_NAME, ToolErrorCode::InvalidToolOutput.as_str()),
    )
}

/// `render` 的 panic 载荷 → 违规条目（只取消息文本，不带栈）。
fn render_failure_detail(payload: &(dyn std::any::Any + Send)) -> String {
    let message = payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned());
    match message {
        Some(message) => format!("output.render failed: {message}"),
        None => "output.render failed".to_string(),
    }
}

/// 组合面（注册表 / 可见性）的失败（§5.5 / D-P1-05-20）：`ToolRegistry` 的 `Err` 只回这一族。
/// 每个变体带一句可读消息；注册表面不泄服务 / 管线的内部失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompositionFault {
    /// 同作用域重名注册。
    Duplicate {
        /// 重名的工具名。
        name: String,
    },
    /// 包含后同名歧义（两处给同名）。
    Ambiguous {
        /// 歧义的工具名。
        name: String,
    },
    /// `include` 成环。
    Cycle,
    /// 这个注册表不能在这里组合（例如同一作用域再设根）。
    NotComposable,
    /// `restrict` 需要一个作用域（无作用域的 `restrict` 会抹掉所有 Agent）。
    Unscoped,
    /// 空过滤器（`allow` 与 `deny` 都没给）是坏配置。
    EmptyFilter,
    /// 保留名（`run_code`）不能进 `allow` 名单。
    ReservedName {
        /// 被点名的保留名。
        name: String,
    },
    /// `allow` 里点了不在继承集合里的名字。
    UnknownAllowName {
        /// 那个未知的名字。
        name: String,
    },
}

impl fmt::Display for CompositionFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CompositionFault::Duplicate { name } => write!(
                f,
                "tool \"{name}\" is already registered in this scope; per-agent variants must use the agent.ctx"
            ),
            CompositionFault::Ambiguous { name } => write!(
                f,
                "tool \"{name}\" is ambiguous: more than one included registry offers it"
            ),
            CompositionFault::Cycle => f.write_str("tool registry include forms a cycle"),
            CompositionFault::NotComposable => {
                f.write_str("this tool registry cannot be composed here: a root is already active")
            }
            CompositionFault::Unscoped => {
                f.write_str("restrict requires a scope: the calling context has no scope")
            }
            CompositionFault::EmptyFilter => {
                f.write_str("tool restriction is an empty filter with neither allow nor deny (bad configuration)")
            }
            CompositionFault::ReservedName { name } => {
                write!(f, "tool name \"{name}\" is reserved and cannot be allowed")
            }
            CompositionFault::UnknownAllowName { name } => {
                write!(f, "restriction allow names \"{name}\" which is not an inherited tool")
            }
        }
    }
}

impl std::error::Error for CompositionFault {}

/// `ToolFault::InvalidDefinition` 的「工具名空」消息（`try_define_tool` 的第一档拒绝；T2 / T3 断言
/// 直接用这个常量，不手抄文案）。
pub const EMPTY_TOOL_NAME_MESSAGE: &str = "tool name must not be empty";

/// `ToolFault::InvalidDefinition` 的「`parameters` 不是 JSON 对象」消息（`try_define_tool` 的第二档
/// 拒绝；格式 `tool "<name>" parameters must be a JSON Schema object`）。
pub fn non_object_parameters_message(name: &str) -> String {
    format!("tool \"{name}\" parameters must be a JSON Schema object")
}

/// 服务与管线面的失败（§5.5；不外泄成模型可见码）。服务面的返回一律 `ToolFault`；
/// 组合失败以 `ToolFault::Composition` 原样带着走（`From<CompositionFault>` 就是这一个变体）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolFault {
    /// 没有活根（或根已卸载）：`TOOL_REGISTRY_UNAVAILABLE`。
    RegistryUnavailable,
    /// `post-execute` 的决策不合法（`content` 与 `value` 同给 / 对失败结果换 `value`）。
    InvalidPostDecision {
        /// 判定的消息（如 `post-execute cannot replace both content and value`）。
        message: String,
    },
    /// 定义构造期：名字空（[`ToolFault::empty_tool_name`]）/ `parameters` 不是对象
    /// （[`ToolFault::non_object_parameters`]）。两档的稳定消息见 [`EMPTY_TOOL_NAME_MESSAGE`] 与
    /// [`non_object_parameters_message`]。
    InvalidDefinition {
        /// 判定的消息（用上面两个构造器造，不手写）。
        message: String,
    },
    /// 原始 schema 违约关键字闭集（消息逐条列 `路径.关键字`）。
    UnsupportedSchema {
        /// 逐条违规（`assert_supported_schema` 的原样输出）。
        violations: Vec<String>,
    },
    /// 内部不变式（如 `next` 被调两次、`log` 缺会话）。
    Invariant {
        /// 判定的消息。
        message: String,
    },
    /// 组合面失败原样带着走（注册表 / 可见性）。
    Composition(CompositionFault),
}

impl fmt::Display for ToolFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ToolFault::RegistryUnavailable => f.write_str("the tool registry is unavailable"),
            ToolFault::InvalidPostDecision { message }
            | ToolFault::InvalidDefinition { message }
            | ToolFault::Invariant { message } => f.write_str(message),
            ToolFault::UnsupportedSchema { violations } => {
                write!(f, "unsupported JSON schema: {}", violations.join("; "))
            }
            ToolFault::Composition(fault) => fault.fmt(f),
        }
    }
}

impl std::error::Error for ToolFault {}

impl ToolFault {
    /// 构造期拒绝（一）：工具名空（消息 = [`EMPTY_TOOL_NAME_MESSAGE`]）。
    pub fn empty_tool_name() -> Self {
        ToolFault::InvalidDefinition {
            message: EMPTY_TOOL_NAME_MESSAGE.to_string(),
        }
    }

    /// 构造期拒绝（二）：`parameters` 不是 JSON 对象（消息 = [`non_object_parameters_message`]）。
    pub fn non_object_parameters(name: &str) -> Self {
        ToolFault::InvalidDefinition {
            message: non_object_parameters_message(name),
        }
    }
}

impl From<CompositionFault> for ToolFault {
    fn from(fault: CompositionFault) -> Self {
        ToolFault::Composition(fault)
    }
}
