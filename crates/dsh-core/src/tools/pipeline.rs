//! 受保护执行管线（方案 §6.5 / §7.1–§7.3 / §6.14；账本 P105-B6 / B12–B17 / B19–B21 / B24–B27）。
//!
//! 三阶段，按方案 §6.5 的编号表逐步照做（超时死亡线随 `tools::clock` 在 T4 接上：3c 算死亡线、
//! 3e 与第 5 步判定；判定顺序一律「取消 → 死亡线」，D-P1-05-03）：
//!
//! | 阶段 | 步骤 | 产出 |
//! |---|---|---|
//! | [`ToolExecutionPipeline::prepare`] | 0a 参数无损 JSON 门 · 0b 查定义（策略前捕获）+ 步声明钉住 · 0c 根拒绝（本期恒 `None`）· 0d 调用方取消 · 1 `tools/pre-execute` waterfall · 1a 审批闸门（未挂即拒）· 2 守卫（策略与审批之后，首个拒绝）· 2a 取消复查 | `Dispatch` / `PostResult` / `FinalResult` |
//! | [`ToolExecutionPipeline::dispatch`] | 3 `tools/execute` waterfall（终端 = 跑体）· 3a 重查定义 · 3b 取消（体零调用）· 3c `body_invoked = true` + 算死亡线 + 跑体 · 3d 归一（validate + render）· 3e 取消压过成功 / 死亡线到点 ⇐ `TOOL_TIMEOUT` · 3f 体抛的错原样 | `PostResult` / `FinalResult` |
//! | [`ToolExecutionPipeline::complete`] | 4 `tools/post-execute` waterfall（`Block` ⇒ 失败结果）· 5 取消复查（按体是否被调改判两码；失败原样）→ 死亡线复查（`post-execute` 花掉的时间算在预算里）· 6 `tools/result` 通知（结果已冻结） | `ToolOutcome`（每个调用恰一条） |
//!
//! **唯一的对外依赖**是 [`ToolExecutionSource`] 端口（D-P1-05-19）：三个阶段只认端口，不认服务；
//! `impl ToolExecutionSource for ToolsService` 按方案 §6.5 的落地约定 1 写在本文件末尾（同 crate 的
//! 另一个 `impl` 块，不改服务那张卡写的方法）。
//!
//! **取消的优先级**（D-P1-05-02 / 03；账本 §10 例外 E3）：`cancel → deadline`，取消压过拒绝与成功；
//! 体自己抛的 `ToolFailure` 原样保留（不改写成取消）。包裹层拿不到可改的取消令牌（`ToolExecution`
//! 里 `cancel` 只读，链的 `Next` 句柄也只有「走下一环」一个能力）⇒ 调用方取消永不被摘掉。
//!
//! **超时是协作式的**（方案 §6.6 / D-P1-05-01）：派发前（3c）算一条死亡线交给体（`run.deadline()`），
//! 管线**等体落定**，再在 3e 与第 5 步问 `expired()` —— 到点一律换 `TOOL_TIMEOUT`（覆盖体返回的
//! 任何东西，含体抛的失败；文案 `tool call timed out after <ms>ms`）。**死亡线有两个来源**：工具定义上的
//! 预算（`deadline_for`，唯一读点）与 `tools/execute` 包裹层用 `ExecuteNext::with_deadline` 设的那一条；
//! 有效死亡线取两者里**更早到点**的（`fuse_deadlines`，上游 `fuseToolSignals` 的「任一触发即中止」）
//! ⇒ 包裹层能收紧、放松不了。**判定顺序固定「取消 → 死亡线」**：
//! 取消已触发就**不再问死亡线**（取消的判定生效：成功改判 `ABORTED` / `ABORTED_BEFORE_DISPATCH`，体自己
//! 抛的失败原样保留）—— 这就是「取消 + 到点同时成立 ⇒ 取消码，不是 `TOOL_TIMEOUT`」的落点（P105-B23）。
//!
//! **与方案 §6.5 的一处签名差（照实说）**：端口 `get` 的 `Err` 类型是 [`ToolFault`] 而不是
//! `CompositionFault` —— 方案 §6.3 / §7.2 要求单调用在「没有活根」时落成 `TOOL_REGISTRY_UNAVAILABLE`
//! 的失败结果（`FinalResult`，`post-execute` 不跑），而 `CompositionFault` 的 8 个变体装不下
//! `RegistryUnavailable`；用 `ToolFault` 两类失败都能原样带过端口（`From<CompositionFault>` 已有）。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;

use cordis_core::LocalBoxFuture;

use crate::scope::ScopeKey;
use crate::tools::approval::{
    approval_cancelled_message, approval_channel_unavailable_message, approval_rejected_message,
    approval_unavailable_message, ApprovalOutcome, ApprovalPort, ApprovalRequest,
};
use crate::tools::clock::{deadline_for, SystemToolClock, ToolClock, ToolDeadline};
use crate::tools::definition::ToolDefinition;
use crate::tools::execution::ToolGuardDenial;
use crate::tools::execution::{
    validate_arguments, ExecutionToken, PostToolDecision, PreToolDecision, StepDeclarations,
    ToolCallContext, ToolExecution, ToolRunContext,
};
use crate::tools::hooks::{ExecuteTerminal, HookChain};
use crate::tools::result::{
    aborted_before_dispatch_result, aborted_result, blocked_result, create_success_result,
    denied_result, error_result, timeout_result, ToolErrorCode, ToolErrorInfo, ToolFailure,
    ToolFault, ToolOutcome, APPROVAL_ERROR_NAME, COMPOSITION_ERROR_NAME,
    CONTEXT_UNAVAILABLE_ERROR_NAME, REGISTRY_UNAVAILABLE_ERROR_NAME, TOOL_NOT_FOUND_ERROR_NAME,
};
use crate::values::{ToolCallId, UserMessage};

/// 组合失败时给模型的消息（§7.2 / 上游 `pipeline.lookup`）：劝模型别重试。
pub fn misconfigured_message(name: &str) -> String {
    format!(
        "tool \"{name}\" cannot run because it is misconfigured in this environment; do not retry it; use another tool or tell the user"
    )
}

/// 没有活根（工具注册表不可用）的消息（§6.13 / §7.2）。
pub const REGISTRY_UNAVAILABLE_MESSAGE: &str = "the tool registry is unavailable: load a native or PTC tool registry in this composition before running the agent";

/// 未知工具的消息（§6.13：`unknown tool "<name>"`）。
pub fn unknown_tool_message(name: &str) -> String {
    format!("unknown tool \"{name}\"")
}

/// 嵌套调用本期不支持的消息（§6.14；与「体缺上下文」同码，不新造码）。
pub const NESTED_EXECUTION_MESSAGE: &str =
    "nested tool execution is not supported in this unit; PTC lands in batch 2";

/// `post-execute` 的 `Accept` 同时给了 `content` 与 `value`（§5.3 / §6.13；上游同句）。
pub const INVALID_POST_DECISION_BOTH_MESSAGE: &str =
    "tools/post-execute accept decision cannot replace both value and content";

/// `post-execute` 要给失败结果换 `value`（§5.3 / §6.13；上游同句）。
pub const INVALID_POST_DECISION_FAILED_VALUE_MESSAGE: &str =
    "tools/post-execute cannot replace the value of a failed result";

/// 管线唯一的对外依赖（D-P1-05-19，v1.1）：由 `ToolsService` 实现（本文件末尾）；管线不认服务。
///
/// 六个方法（前五个是 T3 定义的，`clock()` 由 T4 随 `tools::clock` **加性**补上 —— 已写的调用点不动）：
///
/// | 方法 | 作用 |
/// |---|---|
/// | `get` | 谁看得见这个名字（含步声明校验）；组合失败 / 没有活根都从 `Err` 上抛 |
/// | `reject` | 策略前的拒绝（程序绑定等）；本期恒 `None`，批次 2 的 PTC 根填它 |
/// | `guards` | 沿链的守卫（全局层在前 → 沿链从远到近），**第一个拒绝** |
/// | `hooks` | 四个事件的钩子链（§6.4） |
/// | `approval` | 审批端口；没挂 ⇒ `None` ⇒ 按 `Unavailable` 拒绝 |
/// | `clock` | 时间源（缺省 `SystemToolClock`）：管线只在 3c 调 `deadline_for` 时读它 |
pub trait ToolExecutionSource {
    /// 谁看得见这个名字（含步声明校验）。
    ///
    /// # Errors
    ///
    /// `ToolFault::Composition`：这个名字在判定处有多个定义 / 包含成环；
    /// `ToolFault::RegistryUnavailable`：没有活根（根已卸载）。
    fn get(
        &self,
        name: &str,
        scope: Option<&ScopeKey>,
        step: Option<&StepDeclarations>,
    ) -> Result<Option<Rc<ToolDefinition>>, ToolFault>;

    /// 策略前的拒绝（程序绑定等）；**本期恒 `None`**（批次 2 的 PTC 根填它）。
    fn reject(&self, call: &ToolCallContext) -> Option<ToolFailure>;

    /// 策略与审批之后求值的守卫：**第一个拒绝**生效（单调：只有拒绝一档）。
    fn guards(&self, exec: &ToolExecution) -> Option<ToolGuardDenial>;

    /// 四个事件的钩子链（`tools/change` 不在这里，它是 T2 的 `on_change`）。
    fn hooks(&self) -> Rc<HookChain>;

    /// 审批端口；没挂服务 ⇒ `None`。
    fn approval(&self) -> Option<Rc<dyn ApprovalPort>>;

    /// 时间源（D-P1-05-01）：缺省是 `SystemToolClock`；管线只把它交给 `deadline_for`，自己不看表。
    fn clock(&self) -> Rc<dyn ToolClock>;
}

/// 管线某一阶段的出口（方案 §6.5）：`Dispatch` 还要派发；`PostResult` 还要走 `post-execute`；
/// `FinalResult` 跳过 `post-execute` 直接结算。
#[derive(Debug)]
pub enum ScheduledTool {
    /// 放行：交给 [`ToolExecutionPipeline::dispatch`]。
    Dispatch(ToolRunContext),
    /// 已有结果，`post-execute` 仍要跑。
    PostResult(ToolRunContext, ToolOutcome),
    /// 终局结果：`post-execute` 不跑（参数非无损 / 组合失败 / 注册表不可用 / 取消前置 / 钩子报错）。
    FinalResult(ToolRunContext, ToolOutcome),
}

impl ScheduledTool {
    /// 该调用一路携带的执行视图（`prepare` / `dispatch` / `complete` 传的是同一个调用）。
    pub fn run_context(&self) -> &ToolRunContext {
        match self {
            ScheduledTool::Dispatch(run)
            | ScheduledTool::PostResult(run, _)
            | ScheduledTool::FinalResult(run, _) => run,
        }
    }
}

/// 没有活根 / 读不到注册表时的失败结果（`TOOL_REGISTRY_UNAVAILABLE`；§6.13）。
pub fn registry_unavailable_result() -> ToolOutcome {
    error_result(ToolFailure::with_info(
        REGISTRY_UNAVAILABLE_MESSAGE,
        ToolErrorInfo::new(
            REGISTRY_UNAVAILABLE_ERROR_NAME,
            ToolErrorCode::ToolRegistryUnavailable.as_str(),
        ),
    ))
}

/// 嵌套 `execute_call` 的失败结果（§6.14）：不跑体、落成失败结果。
pub fn nested_execution_result() -> ToolOutcome {
    error_result(ToolFailure::with_info(
        NESTED_EXECUTION_MESSAGE,
        ToolErrorInfo::new(
            CONTEXT_UNAVAILABLE_ERROR_NAME,
            ToolErrorCode::ToolContextUnavailable.as_str(),
        ),
    ))
}

/// 一次调用的内部记号（管线私有；`ToolsService::execute_call` 做计数时读）。
#[derive(Clone, Default)]
struct CallMarks {
    /// 体是否被调过（3c 置位；取消两码按它选）。
    body_invoked: Rc<Cell<bool>>,
    /// 是否被策略 / 守卫 / 审批拒绝（`prepare` 的 deny 分支置位；诊断计数用）。
    denied: Rc<Cell<bool>>,
    /// 3c 算出的死亡线（`complete` 的第 5 步与体看到的是同一条；`None` = 没算 / 无死亡线）。
    deadline: Rc<RefCell<Option<ToolDeadline>>>,
}

/// 三阶段管线（`prepare` → `dispatch` → `complete`）：每个调用恰回一条 [`ToolOutcome`]。
///
/// 唯一的对外依赖是 [`ToolExecutionSource`]；内部记号（体是否被调 / 是否被拒）按 `ExecutionToken`
/// 记在 `marks` 里（取消两码按 `body_invoked` 选、`execute_call` 按 `denied` 累加诊断）。
#[derive(Clone)]
pub struct ToolExecutionPipeline {
    source: Rc<dyn ToolExecutionSource>,
    marks: Rc<RefCell<HashMap<u64, CallMarks>>>,
}

impl fmt::Debug for ToolExecutionPipeline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolExecutionPipeline")
            .field("source", &"<ToolExecutionSource>")
            .field("calls", &self.marks.borrow().len())
            .finish()
    }
}

impl ToolExecutionPipeline {
    /// 造一条管线：**只有这一个依赖**（管线的三个阶段只认 [`ToolExecutionSource`]）。
    pub fn new(source: Rc<dyn ToolExecutionSource>) -> Self {
        Self {
            source,
            marks: Rc::new(RefCell::new(HashMap::new())),
        }
    }

    /// 某次调用是否被策略 / 守卫 / 审批拒绝（`ToolsService::execute_call` 累加诊断计数用）。
    pub fn was_denied(&self, token: ExecutionToken) -> bool {
        self.marks
            .borrow()
            .get(&token.value())
            .is_some_and(|marks| marks.denied.get())
    }

    /// 摘掉某次调用的内部记号（`complete` 之后由调用方调；重复调无副作用）。
    pub fn forget(&self, token: ExecutionToken) {
        self.marks.borrow_mut().remove(&token.value());
    }

    /// 阶段 0–2（方案 §6.5 的 `prepare` 编号表）：铸令牌、查定义（策略前捕获）、根拒绝、取消前置、
    /// `tools/pre-execute` waterfall、审批闸门（`ask`）、守卫、取消复查。
    pub fn prepare(&self, input: ToolCallContext) -> LocalBoxFuture<'static, ScheduledTool> {
        let source = self.source.clone();
        let marks = self.marks.clone();
        Box::pin(async move {
            let token = ExecutionToken::next();
            marks
                .borrow_mut()
                .insert(token.value(), CallMarks::default());
            // 0a 参数整形复核：不是无损 JSON ⇒ 终局（不跑策略）。
            if let Err(failure) = validate_arguments(&input.arguments) {
                let run = ToolRunContext::new(ToolExecution::from_call(input, token, None));
                return ScheduledTool::FinalResult(run, error_result(failure));
            }
            let name = input.name.clone();
            let call_id = input.call_id.clone();
            let scope = input.scope.clone();
            // 0b 查定义：策略开始前捕获 + 步声明钉住；组合失败 / 没有活根 ⇒ 终局。
            // 查不到 ⇒ 继续（策略照跑，派发时才 UNKNOWN_TOOL —— 上游同形）。
            let definition = match source.get(&name, scope.as_ref(), input.step.as_deref()) {
                Ok(definition) => definition,
                Err(fault) => {
                    let outcome = lookup_fault_outcome(&source, &name, &call_id, &fault);
                    let run = ToolRunContext::new(ToolExecution::from_call(input, token, None));
                    return ScheduledTool::FinalResult(run, outcome);
                }
            };
            // 0c 根拒绝（本期恒 None）：取消压过拒绝。
            if let Some(failure) = source.reject(&input) {
                let outcome = if input.cancel.is_cancelled() {
                    aborted_before_dispatch_result(Vec::new())
                } else {
                    error_result(failure)
                };
                let run = ToolRunContext::new(ToolExecution::from_call(input, token, None));
                return ScheduledTool::FinalResult(run, outcome);
            }
            let exec = ToolRunContext::new(ToolExecution::from_call(input, token, definition));
            // 0d 调用方已取消 ⇒ ABORTED_BEFORE_DISPATCH（不跑策略）。
            if exec.is_cancelled() {
                return ScheduledTool::FinalResult(
                    exec,
                    aborted_before_dispatch_result(Vec::new()),
                );
            }
            // 1 tools/pre-execute waterfall（终端 Allow）。
            let chain = source.hooks();
            let gate = match chain.pre_execute(exec.execution()).await {
                Ok(decision) => decision,
                Err(fault) => {
                    let outcome = fault_outcome(&exec, &fault);
                    return ScheduledTool::FinalResult(exec, outcome);
                }
            };
            // 1a 审批闸门（ask）：没挂服务 / 没作用域 / 没会话 ⇒ APPROVAL_UNAVAILABLE 拒绝。
            let (decision, approval_cancelled) = match gate {
                PreToolDecision::Ask {
                    reason,
                    display_reason,
                } => resolve_ask(&source, exec.execution(), reason, display_reason).await,
                other => (other, false),
            };
            // 审批取消 + 调用方也已取消 ⇒ 改判 ABORTED_BEFORE_DISPATCH（上游 askResolution 那条）。
            if approval_cancelled && exec.is_cancelled() {
                return ScheduledTool::PostResult(exec, aborted_before_dispatch_result(Vec::new()));
            }
            // 2 守卫（只在 Allow 之后）与策略拒绝：拒绝 ⇒ PostResult（post-execute 仍跑）。
            let denial = match decision {
                PreToolDecision::Cancel => {
                    // 钩子回 Cancel（不碰令牌）；结算成 ABORTED_BEFORE_DISPATCH（post-execute 仍跑）。
                    return ScheduledTool::PostResult(
                        exec,
                        aborted_before_dispatch_result(Vec::new()),
                    );
                }
                PreToolDecision::Deny { reason, info } => Some(ToolGuardDenial { reason, info }),
                PreToolDecision::Allow => source.guards(exec.execution()),
                PreToolDecision::Ask { .. } => {
                    // resolve_ask 只产 Allow / Deny；走到这里说明实现改了 —— 不静默放行。
                    let fault = ToolFault::Invariant {
                        message: "tools/pre-execute ask was not resolved".to_string(),
                    };
                    let outcome = fault_outcome(&exec, &fault);
                    return ScheduledTool::FinalResult(exec, outcome);
                }
            };
            if let Some(denial) = denial {
                mark_denied(&marks, token);
                return ScheduledTool::PostResult(exec, denied_result(&denial.reason, denial.info));
            }
            // 2a 调用方取消复查（体还没跑）。
            if exec.is_cancelled() {
                return ScheduledTool::PostResult(exec, aborted_before_dispatch_result(Vec::new()));
            }
            ScheduledTool::Dispatch(exec)
        })
    }

    /// 阶段 3（方案 §6.5 的 `dispatch`）：`tools/execute` waterfall（终端 = 跑体 3a–3f）；包裹层自造的
    /// 结果按捕获的定义重走输出契约；体的延迟上下文前置；取消压过成功（按体是否被调选两码）。
    pub fn dispatch(&self, exec: ToolRunContext) -> LocalBoxFuture<'static, ScheduledTool> {
        let source = self.source.clone();
        let marks = self.marks.clone();
        Box::pin(async move {
            let call_marks = call_marks(&marks, exec.execution().token);
            let recorded: Rc<RefCell<Option<ToolOutcome>>> = Rc::new(RefCell::new(None));
            let terminal = body_terminal(
                source.clone(),
                exec.clone(),
                call_marks.clone(),
                recorded.clone(),
            );
            let result = source.hooks().execute(exec.execution(), terminal).await;
            let mut outcome = match result {
                Ok(outcome) => outcome,
                Err(fault) => {
                    let outcome = fault_outcome(&exec, &fault);
                    return ScheduledTool::FinalResult(exec, outcome);
                }
            };
            // 包裹层自造的结果（不是终端逐个字段还回来的那份）按捕获的定义重走输出契约。
            let from_body = recorded.borrow().as_ref() == Some(&outcome);
            if !from_body {
                outcome = normalize_wrapper_outcome(&exec, outcome);
            }
            // 体的延迟上下文前置（上游：`[...deferred, ...result.additionalContexts]`）。
            let deferred = exec.take_deferred_contexts();
            if !deferred.is_empty() {
                outcome = prepend_contexts(outcome, deferred);
            }
            // 取消压过成功（体跑过 ⇒ ABORTED；包裹层短路 ⇒ ABORTED_BEFORE_DISPATCH）。
            if exec.is_cancelled() && !outcome.is_error() {
                let contexts = outcome.additional_contexts().to_vec();
                outcome = if call_marks.body_invoked.get() {
                    aborted_result(contexts)
                } else {
                    aborted_before_dispatch_result(contexts)
                };
            }
            ScheduledTool::PostResult(exec, outcome)
        })
    }

    /// 阶段 4–6（方案 §6.5 的 `complete`）：`FinalResult` 跳过 `post-execute` 直接通知；`PostResult`
    /// 走 `tools/post-execute` waterfall、取消复查（只改判成功结果）、`tools/result` 通知。
    pub fn complete(
        &self,
        exec: ToolRunContext,
        outcome: ScheduledTool,
    ) -> LocalBoxFuture<'static, ToolOutcome> {
        let source = self.source.clone();
        let marks = self.marks.clone();
        Box::pin(async move {
            let (result, needs_post) = match outcome {
                ScheduledTool::PostResult(_, result) => (result, true),
                ScheduledTool::FinalResult(_, result) => (result, false),
                ScheduledTool::Dispatch(_) => {
                    let failure = ToolFailure::new(
                        "tools pipeline complete() received a dispatch state: dispatch() must run first",
                    );
                    return finish(&source, &exec, error_result(failure));
                }
            };
            if !needs_post {
                return finish(&source, &exec, result);
            }
            // 4 tools/post-execute waterfall（终端 Accept{}）。
            let decision = match source.hooks().post_execute(exec.execution(), &result).await {
                Ok(decision) => decision,
                Err(fault) => return finish(&source, &exec, fault_outcome(&exec, &fault)),
            };
            let mut settled = apply_post_decision(&exec, result, decision);
            // 5 取消复查 → 死亡线复查（顺序固定「取消 → 死亡线」，D-P1-05-03 / v1.7 §7.4）：
            //   ① 取消已触发 ⇒ 成功改判取消码、失败原样，**完全不看死亡线**（不是比较时间戳）；
            //   ② 取消没触发 ⇒ 看死亡线（post-execute 花掉的时间算在预算里）⇒ 到点换 TOOL_TIMEOUT
            //      （覆盖任何结果，含体抛的失败与 post-execute 的 block）。
            let call = call_marks(&marks, exec.execution().token);
            if exec.is_cancelled() {
                if !settled.is_error() {
                    let body_invoked = call.body_invoked.get();
                    let contexts = settled.additional_contexts().to_vec();
                    settled = if body_invoked {
                        aborted_result(contexts)
                    } else {
                        aborted_before_dispatch_result(contexts)
                    };
                }
            } else if let Some(deadline) = call.deadline.borrow().as_ref() {
                if deadline.expired() {
                    settled = timeout_result(deadline.timeout_ms());
                }
            }
            // 6 tools/result 通知（结果已冻结：观察者拿只读视图，失败被隔离）。
            finish(&source, &exec, settled)
        })
    }
}

/// 有效死亡线：工具定义上的预算（`deadline_for`）与 `tools/execute` 包裹层设的那一条里**更早到点**的
/// 那一条（相等取定义那条；只有一条就用那一条；都没有 ⇒ 无死亡线、不判超时）。
///
/// 这条合并规则就是「包裹层能收紧、放松不了定义上的预算」的落点（上游 `fuseToolSignals`：任一 signal
/// 触发即中止 ⇒ 两条都生效，谁先到点谁说话）。
fn fuse_deadlines(
    definition: Option<ToolDeadline>,
    wrapper: Option<ToolDeadline>,
) -> Option<ToolDeadline> {
    match (definition, wrapper) {
        (Some(definition), Some(wrapper)) => {
            if wrapper.at_ms() < definition.at_ms() {
                Some(wrapper)
            } else {
                Some(definition)
            }
        }
        (definition, None) => definition,
        (None, Some(wrapper)) => Some(wrapper),
    }
}

/// 某次调用的内部记号（没有就现造一份；`prepare` 一定先入过表）。
fn call_marks(marks: &Rc<RefCell<HashMap<u64, CallMarks>>>, token: ExecutionToken) -> CallMarks {
    marks.borrow_mut().entry(token.value()).or_default().clone()
}

/// 置「被策略 / 守卫 / 审批拒绝」的记号（诊断计数的 `denials`）。
fn mark_denied(marks: &Rc<RefCell<HashMap<u64, CallMarks>>>, token: ExecutionToken) {
    if let Some(call) = marks.borrow().get(&token.value()) {
        call.denied.set(true);
    }
}

/// 结算：通知 `tools/result` 后把结果原样交回（第 6 步）。
fn finish(
    source: &Rc<dyn ToolExecutionSource>,
    exec: &ToolRunContext,
    outcome: ToolOutcome,
) -> ToolOutcome {
    source.hooks().emit_result(exec.execution(), &outcome);
    outcome
}

/// `ToolFault` → 失败结果（§7.2 的错误面一览）：有稳定码的给 `info`，其余只带消息。
fn fault_failure(name: &str, fault: &ToolFault) -> ToolFailure {
    match fault {
        ToolFault::RegistryUnavailable => ToolFailure::with_info(
            REGISTRY_UNAVAILABLE_MESSAGE,
            ToolErrorInfo::new(
                REGISTRY_UNAVAILABLE_ERROR_NAME,
                ToolErrorCode::ToolRegistryUnavailable.as_str(),
            ),
        ),
        ToolFault::Composition(_) => ToolFailure::with_info(
            misconfigured_message(name),
            ToolErrorInfo::new(
                COMPOSITION_ERROR_NAME,
                ToolErrorCode::InvalidToolComposition.as_str(),
            ),
        ),
        other => ToolFailure::new(other.to_string()),
    }
}

/// `ToolFault` → 失败结果（失败的该调用）。
fn fault_outcome(exec: &ToolRunContext, fault: &ToolFault) -> ToolOutcome {
    error_result(fault_failure(&exec.name, fault))
}

/// 0b / 3a 的查定义失败：组合失败先记一条 warn（§11），再给模型「配置错了别重试」的消息；
/// 没有活根给 `TOOL_REGISTRY_UNAVAILABLE`；其余（内部错）只带消息。
fn lookup_fault_outcome(
    source: &Rc<dyn ToolExecutionSource>,
    name: &str,
    call_id: &ToolCallId,
    fault: &ToolFault,
) -> ToolOutcome {
    if let ToolFault::Composition(inner) = fault {
        source.hooks().logger().warn(format!(
            "tool \"{name}\" (call {call_id}) cannot run: {inner}"
        ));
    }
    error_result(fault_failure(name, fault))
}

/// 未知工具（没有可见定义 / 步没声明 / 派发时被撤）的失败（§6.13：`ToolNotFoundError` + `UNKNOWN_TOOL`）。
fn unknown_tool_failure(name: &str) -> ToolFailure {
    ToolFailure::with_info(
        unknown_tool_message(name),
        ToolErrorInfo::new(
            TOOL_NOT_FOUND_ERROR_NAME,
            ToolErrorCode::UnknownTool.as_str(),
        ),
    )
}

/// 1a：把 `Ask` 解析成 `Allow` / `Deny`（四态各一条；没挂服务 / 没作用域 / 没会话 ⇒ `APPROVAL_UNAVAILABLE`）。
/// 第二个返回值 = 审批通道报了 `Cancelled`（调用方也已取消时改判 `ABORTED_BEFORE_DISPATCH`）。
async fn resolve_ask(
    source: &Rc<dyn ToolExecutionSource>,
    exec: &ToolExecution,
    reason: Option<String>,
    display_reason: Option<String>,
) -> (PreToolDecision, bool) {
    let denial = |message: String, code: ToolErrorCode| PreToolDecision::Deny {
        reason: message,
        info: Some(ToolErrorInfo::new(APPROVAL_ERROR_NAME, code.as_str())),
    };
    let Some(port) = source.approval() else {
        return (
            denial(
                approval_unavailable_message(&exec.name),
                ToolErrorCode::ApprovalUnavailable,
            ),
            false,
        );
    };
    // 没有作用域 / 没有会话：没有可审计、可路由的地方 ⇒ 同缺省拒绝（§6.8）。
    if exec.scope.is_none() || exec.session.is_none() {
        return (
            denial(
                approval_unavailable_message(&exec.name),
                ToolErrorCode::ApprovalUnavailable,
            ),
            false,
        );
    }
    let request = ApprovalRequest {
        scope: exec.scope.clone(),
        session: exec.session.clone(),
        call_id: exec.call_id.clone(),
        tool_name: exec.name.clone(),
        reason,
        display_reason,
    };
    match port.request(request).await {
        ApprovalOutcome::AllowedOnce => (PreToolDecision::Allow, false),
        ApprovalOutcome::Rejected => (
            denial(
                approval_rejected_message(&exec.name),
                ToolErrorCode::ApprovalRejected,
            ),
            false,
        ),
        ApprovalOutcome::Cancelled => (
            denial(
                approval_cancelled_message(&exec.name),
                ToolErrorCode::ApprovalCancelled,
            ),
            true,
        ),
        ApprovalOutcome::Unavailable => (
            denial(
                approval_channel_unavailable_message(&exec.name),
                ToolErrorCode::ApprovalUnavailable,
            ),
            false,
        ),
    }
}

/// 终端（3a–3f）：重查定义、取消检查、算死亡线、跑体、归一、取消压过成功 / 死亡线到点。
fn body_terminal(
    source: Rc<dyn ToolExecutionSource>,
    exec: ToolRunContext,
    marks: CallMarks,
    recorded: Rc<RefCell<Option<ToolOutcome>>>,
) -> ExecuteTerminal {
    Rc::new(move |execution: &ToolExecution| {
        let source = source.clone();
        // 包裹层可能把死亡线收紧了（`ExecuteNext::with_deadline`）：它随执行视图传到终端，3c 拿它
        // 与定义上的预算取更早到点的那一条。
        let exec = exec.clone().with_deadline(execution.deadline.clone());
        let marks = marks.clone();
        let recorded = recorded.clone();
        Box::pin(async move {
            let outcome = run_body(&source, exec, &marks).await;
            *recorded.borrow_mut() = Some(outcome.clone());
            Ok(outcome)
        })
    })
}

/// 跑体（方案 §6.5 的 3a–3f）：所有失败都落成结果（`Ok(Failure)`），不抛 `Err`。
async fn run_body(
    source: &Rc<dyn ToolExecutionSource>,
    exec: ToolRunContext,
    marks: &CallMarks,
) -> ToolOutcome {
    let name = exec.name.clone();
    let call_id = exec.call_id.clone();
    // 3a 重查定义：捕获的那份与现在解析到的不一致 / 已撤走 ⇒ UNKNOWN_TOOL。
    let current = match source.get(&name, exec.scope.as_ref(), exec.step.as_deref()) {
        Ok(current) => current,
        Err(fault) => return lookup_fault_outcome(source, &name, &call_id, &fault),
    };
    let Some(definition) = exec.definition.clone() else {
        return error_result(unknown_tool_failure(&name));
    };
    let still_captured = current.is_some_and(|resolved| Rc::ptr_eq(&resolved, &definition));
    if !still_captured {
        return error_result(unknown_tool_failure(&name));
    }
    // 3b 调用方已取消 ⇒ ABORTED_BEFORE_DISPATCH（体零调用）。
    if exec.is_cancelled() {
        return aborted_before_dispatch_result(Vec::new());
    }
    // 3c body_invoked = true；算死亡线并交给体；跑体。
    // 有效死亡线 = 定义上的预算（`deadline_for` 是唯一读点；预算是 0 就是「到点时刻 = 现在」⇒ 第一次 3e
    // 即判超时）与 `tools/execute` 包裹层设的那一条（`ExecuteNext::with_deadline`）里**更早到点**的那一条
    // —— 包裹层只能收紧、放松不了定义上的预算（上游 `fuseToolSignals` 的「任一触发即中止」）。
    marks.body_invoked.set(true);
    let deadline = fuse_deadlines(
        deadline_for(&definition, &source.clock()),
        exec.execution().deadline.clone(),
    );
    *marks.deadline.borrow_mut() = deadline.clone();
    let exec = exec.with_deadline(deadline.clone());
    let args = Rc::new(exec.arguments.clone());
    let returned = definition.execute.call(args.clone(), exec.clone()).await;
    // 3d 归一（validate + render）；3f 体抛的 ToolFailure 原样落成失败结果（不改写成取消）。
    let outcome = match returned {
        Ok(value) => match create_success_result(&name, &definition.output, &args, value) {
            Ok(mut success) => {
                success.concludes_turn = exec.concludes_turn();
                ToolOutcome::Success(success)
            }
            Err(failure) => error_result(failure),
        },
        Err(failure) => error_result(failure),
    };
    // 3e 判定（顺序固定「取消 → 死亡线」，D-P1-05-03 / v1.7 §6.5 3e）：
    //   ① 调用方取消**且**结果成功 ⇒ 改判 ABORTED；结果已是失败 ⇒ 原样；**取消已触发就完全不看死亡线**
    //     （不是比较时间戳：连 `expired()` 都不问）—— 「取消 + 到点同时成立 ⇒ 取消码」（P105-B23）；
    //   ② 取消**没触发**才看死亡线：到点 ⇒ 换 TOOL_TIMEOUT，**覆盖体返回的任何东西**（含体抛的失败，P105-B22）。
    // 管线**等体落定**才走到这里（不硬停、不放弃体）。
    if exec.is_cancelled() {
        if !outcome.is_error() {
            return aborted_result(Vec::new());
        }
    } else if let Some(deadline) = &deadline {
        if deadline.expired() {
            return timeout_result(deadline.timeout_ms());
        }
    }
    outcome
}

/// 包裹层自造的结果的归一（上游 `normalizeDispatchResult`）：失败形状原样（类型已保证）；
/// 成功值按**捕获的定义**重走 `validate_value` + `render`（失败 ⇒ `INVALID_TOOL_OUTPUT`）。
fn normalize_wrapper_outcome(exec: &ToolRunContext, outcome: ToolOutcome) -> ToolOutcome {
    match outcome {
        ToolOutcome::Failure(failure) => ToolOutcome::Failure(failure),
        ToolOutcome::Success(success) => {
            let Some(definition) = exec.definition.clone() else {
                return error_result(unknown_tool_failure(&exec.name));
            };
            let contexts = success.additional_contexts;
            match create_success_result(
                &exec.name,
                &definition.output,
                &exec.arguments,
                success.value,
            ) {
                Ok(mut normalized) => {
                    normalized.additional_contexts = contexts;
                    normalized.concludes_turn = exec.concludes_turn();
                    ToolOutcome::Success(normalized)
                }
                Err(failure) => error_result(failure),
            }
        }
    }
}

/// 把体的延迟上下文前置到结果（顺序：体延迟的在前、结果已有的在后）。
fn prepend_contexts(outcome: ToolOutcome, mut contexts: Vec<UserMessage>) -> ToolOutcome {
    let existing = outcome.additional_contexts().to_vec();
    contexts.extend(existing);
    match outcome {
        ToolOutcome::Success(mut success) => {
            success.additional_contexts = contexts;
            ToolOutcome::Success(success)
        }
        ToolOutcome::Failure(mut failure) => {
            failure.additional_contexts = contexts;
            ToolOutcome::Failure(failure)
        }
    }
}

/// 第 4 步：把 `tools/post-execute` 的决策落到结果上（上游 `postExecute`）。
fn apply_post_decision(
    exec: &ToolRunContext,
    result: ToolOutcome,
    decision: PostToolDecision,
) -> ToolOutcome {
    match decision {
        PostToolDecision::Block {
            feedback,
            info,
            additional_contexts,
        } => blocked_result(feedback, info, additional_contexts),
        PostToolDecision::Accept {
            content,
            value,
            additional_contexts,
        } => {
            if content.is_some() && value.is_some() {
                return error_result(ToolFailure::new(INVALID_POST_DECISION_BOTH_MESSAGE));
            }
            if let Some(value) = value {
                if result.is_error() {
                    return error_result(ToolFailure::new(
                        INVALID_POST_DECISION_FAILED_VALUE_MESSAGE,
                    ));
                }
                let Some(definition) = exec.definition.clone() else {
                    return error_result(unknown_tool_failure(&exec.name));
                };
                return match create_success_result(
                    &exec.name,
                    &definition.output,
                    &exec.arguments,
                    value,
                ) {
                    Ok(mut success) => {
                        success.concludes_turn = exec.concludes_turn();
                        let mut contexts = result.additional_contexts().to_vec();
                        contexts.extend(additional_contexts);
                        success.additional_contexts = contexts;
                        ToolOutcome::Success(success)
                    }
                    Err(failure) => error_result(failure),
                };
            }
            let mut contexts = result.additional_contexts().to_vec();
            contexts.extend(additional_contexts);
            match result {
                ToolOutcome::Success(mut success) => {
                    if let Some(content) = content {
                        success.content = content;
                    }
                    success.additional_contexts = contexts;
                    ToolOutcome::Success(success)
                }
                ToolOutcome::Failure(mut failure) => {
                    if let Some(content) = content {
                        failure.content = content;
                    }
                    failure.additional_contexts = contexts;
                    ToolOutcome::Failure(failure)
                }
            }
        }
    }
}

// ---- 端口落点：`impl ToolExecutionSource for ToolsService`（方案 §6.5 落地约定 1）----

impl ToolExecutionSource for crate::tools::service::ToolsService {
    fn get(
        &self,
        name: &str,
        scope: Option<&ScopeKey>,
        step: Option<&StepDeclarations>,
    ) -> Result<Option<Rc<ToolDefinition>>, ToolFault> {
        self.lookup_definition(name, scope, step)
    }

    fn reject(&self, _call: &ToolCallContext) -> Option<ToolFailure> {
        // 本期恒 None（程序绑定拒绝随 PTC 运行时，账本 §10 例外 E9）。
        None
    }

    fn guards(&self, exec: &ToolExecution) -> Option<ToolGuardDenial> {
        self.check_guards(exec)
    }

    fn hooks(&self) -> Rc<HookChain> {
        self.hook_chain()
    }

    fn approval(&self) -> Option<Rc<dyn ApprovalPort>> {
        self.approval_port()
    }

    /// 时间源（T4 的**加性**扩展）：服务这一侧给缺省的 [`SystemToolClock`]（`std::time::Instant` 起点，
    /// 不加依赖）。原点在线程本地一次性 `Instant` 上，所以每次新造一个句柄读数仍同源；用例要手控时钟
    /// 时包一层端口装饰器（`tests/support/tools.rs` 的 `ManualToolClock`），不改服务。
    fn clock(&self) -> Rc<dyn ToolClock> {
        Rc::new(SystemToolClock::new())
    }
}
