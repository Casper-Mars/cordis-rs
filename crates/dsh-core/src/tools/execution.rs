//! 执行上下文与决策枚举（值层；方案 §5.3 / §6.5 / §6.6 / §7.1 步骤 1；账本 P105-B6 / B29）。
//!
//! - [`ToolCallContext`]：调用方给的输入（调用 id / 根调用 id / 名字 / 已整形参数 / 作用域 / 会话 /
//!   取消令牌 / 步声明）；
//! - [`ToolExecution`]：管线铸的只读视图（自增 [`ExecutionToken`]、**策略开始前**捕获的定义、
//!   `root_call_id` 缺省 = `call_id`）；
//! - [`ToolRunContext`]：交给体的上下文（`defer_context` / `conclude_turn` / `cancel` / `deadline`）；
//! - [`StepDeclarations`]：本步声明的条目集合（按定义身份钉住；捕获归 P1-06，本单元只校验）；
//! - 决策枚举 [`PreToolDecision`]（allow / deny / cancel / ask 四态）与 [`PostToolDecision`]
//!   （`Accept` / `Block`）、[`ToolGuardDenial`]、[`ToolRestriction`]；
//! - [`shape_arguments`]：参数整形（空串 ⇒ `{}` / 合法 JSON ⇒ 原值 / 坏 JSON 保留原文）；
//!   [`validate_arguments`]：0a 步的非无损 JSON 门（**策略前**判）。
//!
//! 依赖方向（§4.2 规则 ①）：本文件是值层，不 `use` 服务 / 管线 / 钩子 / 会话运行时模块；`Session`
//! 句柄经 `tools` 模块根转一手（`use super::Session;`）。
//!
//! 超时是协作式的（D-P1-05-01）：`ToolExecution.deadline` 与 `ToolRunContext::deadline()` 由超时那张卡
//! 随 `tools::clock` 追加（T4）—— 字段只是**数据**（`Option<ToolDeadline>` 句柄），值层不读时钟、不查
//! 服务：算死亡线（`deadline_for`）与问 `expired()` 都在管线里（`tools::pipeline` 的 3c / 3e / 第 5 步）。

use std::cell::{Cell, RefCell};
use std::fmt;
use std::ops::Deref;
use std::rc::Rc;

use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::cancel::CancelToken;
use crate::scope::ScopeKey;
use crate::tools::clock::ToolDeadline;
use crate::tools::definition::ToolDefinition;
use crate::tools::json_schema::is_lossless_json;
use crate::tools::result::{ToolErrorInfo, ToolFailure};
use crate::tools::Session;
use crate::values::{ContentBlock, ToolCallId, UserMessage};

thread_local! {
    static NEXT_EXECUTION_TOKEN: Cell<u64> = const { Cell::new(1) };
}

/// 执行令牌（§5.3；形态替换：上游的 `Symbol` 身份 → 自增 `u64`）：每次调用新铸，两次调用不相等。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ExecutionToken(u64);

impl ExecutionToken {
    /// 铸一个新令牌（进程内自增，从 1 起）。
    pub fn next() -> Self {
        let value = NEXT_EXECUTION_TOKEN.with(|next| {
            let value = next.get();
            next.set(value + 1);
            value
        });
        Self(value)
    }

    /// 序号值（诊断用）。
    pub fn value(self) -> u64 {
        self.0
    }
}

/// 嵌套调用的父执行（§5.3）：本期恒 `None`，字段留给 PTC（批次 2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallParent {
    /// 父执行的令牌（同一次调用树的身份）。
    pub token: ExecutionToken,
}

/// 调用方给的输入（§5.3）：来自批或直接调用。`arguments` 已经过 [`shape_arguments`] 整形，
/// 必须是无损 JSON（0a 步的 [`validate_arguments`] 判）。
#[derive(Debug, Clone)]
pub struct ToolCallContext {
    /// 模型给的调用 id。
    pub call_id: ToolCallId,
    /// 嵌套树根（本期无嵌套；缺省 = `call_id`）。
    pub root_call_id: Option<ToolCallId>,
    /// 工具名。
    pub name: String,
    /// 已整形参数（无损 JSON）。
    pub arguments: JsonValue,
    /// 调用上下文（`None` = 无作用域视图；P1-06 填）。
    pub scope: Option<ScopeKey>,
    /// 检查点与落日志用（P1-06 填）。
    pub session: Option<Rc<Session>>,
    /// 调用方取消（唯一一份取消原语）。
    pub cancel: CancelToken,
    /// 本步声明的条目集合（P1-06 捕获后填）。
    pub step: Option<Rc<StepDeclarations>>,
}

impl ToolCallContext {
    /// 最小输入（`root_call_id` / `scope` / `session` / `step` 缺省 `None`），其余字段可再赋值。
    pub fn new(
        call_id: ToolCallId,
        name: impl Into<String>,
        arguments: JsonValue,
        cancel: CancelToken,
    ) -> Self {
        Self {
            call_id,
            root_call_id: None,
            name: name.into(),
            arguments,
            scope: None,
            session: None,
            cancel,
            step: None,
        }
    }
}

/// 管线铸的只读执行视图（§5.3）：令牌、策略开始前捕获的定义、父执行 + [`ToolCallContext`] 的字段。
/// 包裹层看到的可替换视图只有 `deadline`（D-P1-05-02：取消令牌没有替换入口，死亡线有）。
#[derive(Debug, Clone)]
pub struct ToolExecution {
    /// 本次调用的身份（自增）。
    pub token: ExecutionToken,
    /// 模型给的调用 id。
    pub call_id: ToolCallId,
    /// 解析过的根调用 id（调用方没给就是 `call_id`）。
    pub root_call_id: ToolCallId,
    /// 工具名。
    pub name: String,
    /// 已整形参数（无损 JSON）。
    pub arguments: JsonValue,
    /// 调用上下文（`None` = 无作用域视图）。
    pub scope: Option<ScopeKey>,
    /// 会话句柄（检查点与落日志用）。
    pub session: Option<Rc<Session>>,
    /// 调用方取消令牌（**只读语义**：包裹层没有替换入口）。
    pub cancel: CancelToken,
    /// 本步声明的条目集合。
    pub step: Option<Rc<StepDeclarations>>,
    /// 策略开始前捕获的定义（`None` = 没有可见定义或步没声明）。
    pub definition: Option<Rc<ToolDefinition>>,
    /// 父执行（本期恒 `None`）。
    pub parent: Option<CallParent>,
    /// 派发前算出的死亡线（管线 3c 调 `tools::clock::deadline_for` 后填；`None` = 无死亡线 / 还没算）。
    pub deadline: Option<ToolDeadline>,
}

impl ToolExecution {
    /// 换一条死亡线（**只有 `deadline` 可换**：没有换取消令牌的入口，D-P1-05-02）。
    ///
    /// 唯一的生产调用点是 `tools/execute` 包裹层的「更紧的死亡线」入口
    /// （[`ExecuteNext::with_deadline`](crate::tools::hooks::ExecuteNext::with_deadline)）：包裹层拿到的
    /// 是只读的 `&ToolExecution`，它通过 `next` 句柄把换过的死亡线交给后面的包裹层与终端（管线 3c 再与
    /// 定义上的预算取**更早到点**的那一条）。其余字段原样保留。
    pub fn with_deadline(mut self, deadline: Option<ToolDeadline>) -> Self {
        self.deadline = deadline;
        self
    }

    /// 由调用方输入铸一次执行视图（管线 0a 步）：`root_call_id` 缺省 = `call_id`；`parent` 缺省
    /// `None`；`definition` 是调用方（管线）在策略开始前捕获的那一份。
    pub fn from_call(
        call: ToolCallContext,
        token: ExecutionToken,
        definition: Option<Rc<ToolDefinition>>,
    ) -> Self {
        let root_call_id = call.root_call_id.unwrap_or_else(|| call.call_id.clone());
        Self {
            token,
            call_id: call.call_id,
            root_call_id,
            name: call.name,
            arguments: call.arguments,
            scope: call.scope,
            session: call.session,
            cancel: call.cancel,
            step: call.step,
            definition,
            parent: None,
            deadline: None,
        }
    }
}

/// 交给体的运行时上下文（§5.3）：[`ToolExecution`] 的字段经 `Deref` 可读，外加
/// [`defer_context`](ToolRunContext::defer_context) / [`conclude_turn`](ToolRunContext::conclude_turn) /
/// [`cancel`](ToolRunContext::cancel)。`deadline()` 随 `tools::clock` 追加（超时那张卡）。
///
/// **T3 补的共享态**（管线要读回体写的两样东西，P105-B26 / B27）：`deferred_contexts` 与
/// `concluded` 走 `Rc<RefCell<…>>` / `Rc<Cell<…>>`，`Clone` 出来的句柄共享同一份状态。管线给体的
/// 是自己那份 `ToolRunContext` 的克隆，体调 `defer_context` / `conclude_turn` 之后管线仍读得到
/// （不改任何公开方法名与语义，`new` 的签名不变）。
#[derive(Debug, Clone)]
pub struct ToolRunContext {
    execution: ToolExecution,
    deferred_contexts: Rc<RefCell<Vec<UserMessage>>>,
    concluded: Rc<Cell<bool>>,
}

impl ToolRunContext {
    /// 由执行视图铸一个交给体的上下文。
    pub fn new(execution: ToolExecution) -> Self {
        Self {
            execution,
            deferred_contexts: Rc::new(RefCell::new(Vec::new())),
            concluded: Rc::new(Cell::new(false)),
        }
    }

    /// 只读的执行视图（包裹层 / 观察者看它）。
    pub fn execution(&self) -> &ToolExecution {
        &self.execution
    }

    /// 延迟一条上下文到本次调用的结果（`deferContext`；进结果的 `additional_contexts`，按调用序）。
    pub fn defer_context(&self, context: UserMessage) {
        self.deferred_contexts.borrow_mut().push(context);
    }

    /// 把本次成功结果标记为「本回合到此结束」（`concludeTurn`；标记只挂在成功结果上）。
    pub fn conclude_turn(&self) {
        self.concluded.set(true);
    }

    /// 体是否调过 `conclude_turn`（成功结果上写 `ToolSuccess::concludes_turn`）。
    pub fn concludes_turn(&self) -> bool {
        self.concluded.get()
    }

    /// 取走体延迟的上下文（管线结算时调；取走后清空）。
    pub fn take_deferred_contexts(&self) -> Vec<UserMessage> {
        std::mem::take(&mut *self.deferred_contexts.borrow_mut())
    }

    /// 调用方取消令牌（**只读语义**：包裹层只能看 / 查，不能换掉它 —— 调用方取消永不被摘掉）。
    pub fn cancel(&self) -> &CancelToken {
        &self.execution.cancel
    }

    /// 调用方是否已取消。
    pub fn is_cancelled(&self) -> bool {
        self.execution.cancel.is_cancelled()
    }

    /// 本次调用的死亡线（管线 3c 算好交给体；`None` = 工具没给预算，无死亡线）。
    ///
    /// 体可以拿 [`remaining_ms`](ToolDeadline::remaining_ms) 当等待上限，或在自己的边界查
    /// [`expired`](ToolDeadline::expired)；管线**等体落定**再判定（协作式，不硬停 —— 方案 §6.6）。
    pub fn deadline(&self) -> Option<&ToolDeadline> {
        self.execution.deadline.as_ref()
    }

    /// 把交给体的那份执行视图换一条死亡线（**只有 `deadline` 可换**；取消令牌没有替换入口，
    /// D-P1-05-02）。
    ///
    /// 管线 3c 用 `Some(...)` 把算好的**有效**死亡线交给体（定义预算与 `tools/execute` 包裹层设的那一条
    /// 里更早到点的那一条 —— 包裹层走 `ExecuteNext::with_deadline`，见 `tools::hooks`）；其余字段原样保留。
    pub fn with_deadline(mut self, deadline: Option<ToolDeadline>) -> Self {
        self.execution.deadline = deadline;
        self
    }
}

impl Deref for ToolRunContext {
    type Target = ToolExecution;

    fn deref(&self) -> &Self::Target {
        &self.execution
    }
}

/// 本步声明的条目集合（D-P1-05-14）：调用方（P1-06）捕获后填进 [`ToolCallContext::step`]，
/// 管线只做「只执行声明的那一份定义，否则 `UNKNOWN_TOOL`」。声明按**定义身份**钉住：
/// 同名但另一份对象不算声明（上游 `entries.get(name) === definition`）。
#[derive(Debug, Clone, Default)]
pub struct StepDeclarations {
    entries: Vec<Rc<ToolDefinition>>,
}

impl StepDeclarations {
    /// 从声明的定义集合建一份（声明序保留；同名以第一条为准的行为不在这里判，归调用方）。
    pub fn new(entries: Vec<Rc<ToolDefinition>>) -> Self {
        Self { entries }
    }

    /// 声明序的条目（上游 `ToolStep.declarations`）。
    pub fn declarations(&self) -> &[Rc<ToolDefinition>] {
        &self.entries
    }

    /// 按名字取声明的那一份定义（没有声明过 ⇒ `None`）。
    pub fn declared(&self, name: &str) -> Option<Rc<ToolDefinition>> {
        self.entries
            .iter()
            .find(|entry| entry.name == name)
            .cloned()
    }

    /// 这一步是否声明了**这一份**定义（同名且同一个对象）。
    pub fn declares(&self, definition: &Rc<ToolDefinition>) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.name == definition.name && Rc::ptr_eq(entry, definition))
    }
}

/// 派发前决策（§5.3；上游 `PreToolDecision` 四态）：`display_reason` 只落字段（本期不渲染）。
#[derive(Debug, Clone, PartialEq)]
pub enum PreToolDecision {
    /// 放行（终端决策）。
    Allow,
    /// 拒绝：`reason` 即模型可见的 `Error: <reason>`，`info` 可选。
    Deny {
        /// 拒绝理由（模型可见）。
        reason: String,
        /// 结构化错误身份（可选）。
        info: Option<ToolErrorInfo>,
    },
    /// 取消（不碰令牌；结算成 `ABORTED_BEFORE_DISPATCH`）。
    Cancel,
    /// 要审批（没有审批服务 / 作用域 / 会话 ⇒ `APPROVAL_UNAVAILABLE`）。
    Ask {
        /// 审计用的审批理由。
        reason: Option<String>,
        /// 本地化提示文案（本期只落字段，不渲染）。
        display_reason: Option<String>,
    },
}

/// 派发后决策（§5.3；上游 `PostToolDecision`）：`Accept` 的 `content` 与 `value` 同给即内部错
/// （`InvalidPostDecision`）；失败结果不许换 `value`（同上）。
#[derive(Debug, Clone, PartialEq)]
pub enum PostToolDecision {
    /// 接受：可换 `content` 或 `value`（不能同时），可附上下文。
    Accept {
        /// 替换模型可见内容块（`None` = 保留渲染输出）。
        content: Option<Vec<ContentBlock>>,
        /// 替换成功值（`None` = 保留；对失败结果给 `Some` 是内部错）。
        value: Option<JsonValue>,
        /// 追加到体的上下文之后的上下文。
        additional_contexts: Vec<UserMessage>,
    },
    /// 阻断：`feedback` 原样即 `content`，`reason` 取文本拼接（空则默认文案），`info` 可选。
    Block {
        /// 纠正性反馈（模型可见内容块）。
        feedback: Vec<ContentBlock>,
        /// 结构化错误身份（可选）。
        info: Option<ToolErrorInfo>,
        /// 上下文（体的上下文被丢掉，只留 block 自己的）。
        additional_contexts: Vec<UserMessage>,
    },
}

impl Default for PostToolDecision {
    fn default() -> Self {
        Self::Accept {
            content: None,
            value: None,
            additional_contexts: Vec::new(),
        }
    }
}

/// 守卫拒绝（§5.3）：`reason` 即模型可见的 `Error: <reason>`，`info` 可选（守卫单调：只有拒绝一档）。
#[derive(Debug, Clone, PartialEq)]
pub struct ToolGuardDenial {
    /// 拒绝理由（模型可见）。
    pub reason: String,
    /// 结构化错误身份（可选）。
    pub info: Option<ToolErrorInfo>,
}

/// 显式限制面（§5.3 / D-P1-05-06）：`allow` / `deny` 求交、本层注册豁免；同形的上游 `ToolRestriction`。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolRestriction {
    /// 继承的工具里留哪些名字（`None` = 不按 allow 过滤）。
    pub allow: Option<Vec<String>>,
    /// 继承的工具里摘掉哪些名字（`None` = 不按 deny 过滤）。
    pub deny: Option<Vec<String>>,
}

/// 参数整形（§7.1 步骤 1 / P105-B29；上游 `parseArguments`）：
///
/// - 空串 ⇒ `{}`；
/// - 是合法 JSON ⇒ 原值；
/// - 不是合法 JSON ⇒ **保留原文**（当一个 JSON 字符串值，不再解析），留给工具自己的参数诊断。
pub fn shape_arguments(raw: &str) -> JsonValue {
    if raw.is_empty() {
        return JsonValue::Object(JsonMap::new());
    }
    serde_json::from_str::<JsonValue>(raw).unwrap_or_else(|_| JsonValue::String(raw.to_string()))
}

/// 0a 步的非无损 JSON 门（§6.5 / §7.2）：`arguments` 不是无损 JSON ⇒ 规范失败的
/// `message` 逐字 `tool execution arguments must be losslessly JSON-serializable`（`info` 为
/// `None`）；合格 ⇒ `Ok(())`。管线在 0a 拿它造 `FinalResult` 且**不跑策略**；本层只给判定与文案。
///
/// # Errors
///
/// `ToolFailure`：参数不是无损 JSON（Rust 侧的 `Value` 里可观测的只有 `-0.0`）。
pub fn validate_arguments(arguments: &JsonValue) -> Result<(), ToolFailure> {
    if is_lossless_json(arguments) {
        Ok(())
    } else {
        Err(ToolFailure::new(
            "tool execution arguments must be losslessly JSON-serializable",
        ))
    }
}

impl fmt::Display for ExecutionToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "execution-token#{}", self.0)
    }
}
