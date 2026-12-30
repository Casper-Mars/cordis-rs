//! 批结算与落日志（方案 §6.9 / §7.6 / §5.4 的映射；D-P1-05-11 / D-P1-05-18；账本 P105-B28）。
//!
//! [`execute_batch`] 按 `calls` 的**输入序**逐条跑 `prepare → dispatch → complete`（每条就是一次
//! `execute_call`）：**恰一条结果**、**不做并行**（服务上的 `executing` 是全局布尔，一次只容许一个体
//! 在跑 —— 顺序是硬要求，§6.14）。
//!
//! | 面 | 口径 |
//! |---|---|
//! | 中途取消 | 还没开始的调用补 `ABORTED_BEFORE_DISPATCH` 结果（体零调用），批量结果照常返回（不抛） |
//! | 上下文 | 各结果的 `additional_contexts` 按结果序拼接 |
//! | `concluded` | 任一**成功**结果带 `concludes_turn` 即真 |
//! | 落日志 | `log` 给了就写 `tool/call`（每条调用开始时）与 `tool/result`（结算时；表面意图 `append`、`sourceEventSeqs` 指该调用那条 `tool/call` 的 seq）⇒ **日志条数 = 2 × 调用数** |
//! | 批级 `Err` | **只有两种**（都是 `ToolFault::Invariant`）：① `log` 给了而会话为 `None`；② **落日志失败**（`session.append` 回错，消息保留 `session.*` 码名） |
//!
//! 日志的载荷用 P1-01 的现成类型（`ToolCallEvent` / `ToolResultEvent`，F6）：本模块不造第二套形状、
//! 不改词表（`tool/call` 仅日志、`tool/result` 是 5 个表面类型之一）。`tool/result` 的消息形状照
//! P1-01 的 `session.message_shape` 校验器造（`role = tool`、`toolCallId == source.callId`、
//! `error` 只在 `isError` 时出现）—— 写错就被会话侧拒，不会静默落盘。
//!
//! **没有活根走批也不抛**（v1.7，D-P1-05-31）：`execute_call` / `execute_batch` 都**不抛**注册表错，落成
//! **每调用一条** `TOOL_REGISTRY_UNAVAILABLE` 的失败结果（与不变式 I1「每调用恰一条结果」一致）；`get` / `get_all` 那两个
//! **直接查询**仍回 `Err(ToolFault::RegistryUnavailable)`。这条由端口那一侧（[`CallExecutor`] 的实现）决定，批只把每条
//! 结果原样收进 `results`。
//!
//! **落日志失败的半截状态**（v1.7 追记，§10 例外 **E13** 归 T6 写账本）：批级 `Err`（含落日志失败）会把**已完成调用的
//! 结果整批丢掉**（`ToolBatchResult` 不返回），而日志里可能**留着孤立的 `tool/call`**（没有对应的
//! `tool/result`）。上游的 `ToolBatchExecutionError` 带 `partial` 结果、调用方据此补记恢复结果；**本单元不带**
//! （要带得改 `execute_batch` 的返回类型，属加性入口、留批次 2）⇒ 恢复由调用方（agent loop / turn 边界）负责。
//! 这是已知代价、不是「以后再说」：方案 §12.1 的风险 8 就是它，例外 E13 在账本 §10 登记。
//!
//! **批只认端口**（v1.7，D-P1-05-30 / §4.2 规则 ⑤）：本模块**不 `use` 服务**，只认 [`CallExecutor`] 端口
//! （由 `ToolsService` 实现 ⇒ 服务 → 批 **单向**）。批把端口句柄带进自己的 future（它是 `'static` 的），
//! 逐条调 `execute_call` —— 那个入口自带 `executing` 互斥闸（嵌套调用落 `TOOL_CONTEXT_UNAVAILABLE`）与
//! 诊断计数（`executions` / `failures` / `timeouts` …）。

use std::rc::Rc;

use cordis_core::{Context, LocalBoxFuture};
use serde_json::Value as JsonValue;

use crate::cancel::CancelToken;
use crate::error::DshError;
use crate::scope::ScopeKey;
use crate::session::{
    CoreEvent, EventInput, EventPayload, SessionSeq, SurfaceIntent, ToolCallEvent, ToolResultError,
    ToolResultEvent,
};
use crate::session_store::Session;
use crate::tools::execution::{shape_arguments, StepDeclarations, ToolCallContext};
use crate::tools::result::{aborted_before_dispatch_result, ToolFault, ToolOutcome};
use crate::values::{
    ContentBlock, JsonObject, Message, MessageId, MessageRole, MessageSource, ToolCallBlock,
    ToolCallId, UserMessage,
};

/// 批只认的端口（v1.7，D-P1-05-30 / §4.2 规则 ⑤）：**谁替批跑一次调用**。
///
/// 由 `ToolsService` 实现（`service.rs`）；本模块不 `use` 服务，只认这个 trait ⇒ 服务 → 批 单向。
/// 形状照方案 §6.9 的签名块：`&self` 只在**造 future 的那一帧**里用，回的 future 自己 `'static`
/// （不借用执行者）—— 所以批可以把句柄带进自己的 `'static` future 里、逐条顺序点火。
pub trait CallExecutor {
    /// 跑一次调用，回该调用**唯一**的结果（失败落成失败结果，不抛 `Err`）。
    fn execute_call(
        &self,
        ctx: &Context,
        call: ToolCallContext,
    ) -> LocalBoxFuture<'static, ToolOutcome>;
}

/// `log` 给了而 `session` 为 `None` 的消息（§6.9：一条断言用例按它判）。
pub const LOG_REQUIRES_SESSION_MESSAGE: &str =
    "a batch log requires a session: the tool batch input provided a log without a session";

/// 日志的表头（`tool/call` 与 `tool/result` 的 `turn` / `step`；只有给了 `log` 才落）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchLog {
    /// 轮次号。
    pub turn: u64,
    /// 步号。
    pub step: u64,
}

/// 一批调用的输入（§6.9）：模型给的原始调用块 + 调用上下文（作用域 / 会话 / 取消 / 步声明）+ 可选日志。
#[derive(Debug, Clone)]
pub struct ToolBatchInput {
    /// 模型给的调用（**输入序**就是结算序；`arguments` 是原始 JSON 文本，进本模块后用
    /// [`shape_arguments`] 整形）。
    pub calls: Vec<ToolCallBlock>,
    /// 调用上下文（`None` = 无作用域视图）。
    pub scope: Option<ScopeKey>,
    /// 会话句柄（落日志与检查点用；`log` 给了就必须有它）。
    pub session: Option<Rc<Session>>,
    /// 调用方取消（唯一一份取消原语）：触发后未开始的调用补 `ABORTED_BEFORE_DISPATCH`。
    pub cancel: CancelToken,
    /// 本步声明的条目集合（`None` = 不钉住）。
    pub step: Option<Rc<StepDeclarations>>,
    /// 落日志用的表头（`None` = 不落日志）。
    pub log: Option<BatchLog>,
}

/// 一条调用的结果（`call_id` + 它那唯一一条结果；`results` 按输入序排）。
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCallResult {
    /// 模型给的调用 id。
    pub call_id: ToolCallId,
    /// 该调用的结果（失败也在这里，不抛）。
    pub outcome: ToolOutcome,
}

/// 一批调用的结果（§6.9）：输入序的结果 + 聚合上下文 + `concluded`。
#[derive(Debug, Clone, PartialEq)]
pub struct ToolBatchResult {
    /// 每条调用恰一条，**输入序**。
    pub results: Vec<ToolCallResult>,
    /// 各结果的 `additional_contexts` 按结果序拼接。
    pub additional_contexts: Vec<UserMessage>,
    /// 任一成功结果带 `concludes_turn` 即真。
    pub concluded: bool,
}

/// 跑一批工具调用（方案 §6.9 / §7.6）。见模块文档。
///
/// 返回 `Err` 的只有**两种批级问题**（都是 `ToolFault::Invariant`）：`log` 给了而会话为 `None`、
/// 落日志失败（消息保留 `session.*` 码名）；单个调用的问题一律进它的结果（不抛给批量层）。批级 `Err` 会把
/// 已完成调用的结果整批丢掉（半截状态见模块文档与 §10 例外 E13）。
///
/// **与 §6.9 的一处形状差（照实说）**：`executor` 拿的是**拥有**的端口句柄（`Rc<dyn CallExecutor>`），不是
/// `&dyn CallExecutor` —— 批的 future 是 `'static` 的（服务面的公开签名不变：
/// `execute_batch(&self, ctx, input) -> LocalBoxFuture<'static, …>`），而 `&dyn` 的借用活不过那一帧；
/// `Rc` 让「每次 `execute_call` 都回 `'static` 的 future」与「逐条顺序点火」两件事同时成立。
pub fn execute_batch(
    ctx: &Context,
    input: ToolBatchInput,
    executor: Rc<dyn CallExecutor>,
) -> LocalBoxFuture<'static, Result<ToolBatchResult, ToolFault>> {
    let ctx = ctx.clone();
    Box::pin(async move {
        // `log` 必须配会话（§6.9）：缺会话 ⇒ 内部错（不是某个调用的失败）。
        if input.log.is_some() && input.session.is_none() {
            return Err(ToolFault::Invariant {
                message: LOG_REQUIRES_SESSION_MESSAGE.to_string(),
            });
        }
        let mut results: Vec<ToolCallResult> = Vec::with_capacity(input.calls.len());
        let mut contexts: Vec<UserMessage> = Vec::new();
        let mut concluded = false;
        for block in &input.calls {
            // 起点：`log` 给了就先写 tool/call（seq 留着做 tool/result 的 sourceEventSeqs）。
            let call_seq = match (&input.log, &input.session) {
                (Some(log), Some(session)) => Some(append_tool_call(session, log, block)?),
                _ => None,
            };
            let outcome = if input.cancel.is_cancelled() {
                // 中途取消：还没开始的调用补结果（体零调用、不跑策略），批量照常返回。
                aborted_before_dispatch_result(Vec::new())
            } else {
                // 批只认端口（D-P1-05-30）：谁替批跑这次调用由 `CallExecutor` 决定（服务那一侧的实现自带
                // `executing` 互斥闸与诊断计数）。
                executor
                    .execute_call(&ctx, call_context(block, &input))
                    .await
            };
            // 结算：`log` 给了就写 tool/result（表面意图 append、sourceEventSeqs 指上面那条 tool/call）。
            if let (Some(log), Some(session), Some(seq)) = (&input.log, &input.session, call_seq) {
                append_tool_result(session, log, &block.id, &outcome, seq)?;
            }
            if matches!(&outcome, ToolOutcome::Success(success) if success.concludes_turn) {
                concluded = true;
            }
            contexts.extend(outcome.additional_contexts().iter().cloned());
            results.push(ToolCallResult {
                call_id: block.id.clone(),
                outcome,
            });
        }
        Ok(ToolBatchResult {
            results,
            additional_contexts: contexts,
            concluded,
        })
    })
}

/// 一条调用块 → `execute_call` 的输入：参数整形（§7.1 步骤 1：空串 ⇒ `{}`、坏 JSON 保留原文）
/// + 调用上下文装配（作用域 / 会话 / 取消令牌 / 步声明都从批的输入来）。
fn call_context(block: &ToolCallBlock, input: &ToolBatchInput) -> ToolCallContext {
    let mut call = ToolCallContext::new(
        block.id.clone(),
        block.name.clone(),
        shape_arguments(&block.arguments),
        input.cancel.clone(),
    );
    call.scope = input.scope.clone();
    call.session = input.session.clone();
    call.step = input.step.clone();
    call
}

/// `tool/call`（调用开始时写；**仅日志**，没有表面意图）：`{turn, step, callId, name, arguments}`，
/// `arguments` 是模型给的原始文本（不解析）。返回那条事件的 seq（`tool/result` 的 `sourceEventSeqs`）。
fn append_tool_call(
    session: &Rc<Session>,
    log: &BatchLog,
    block: &ToolCallBlock,
) -> Result<SessionSeq, ToolFault> {
    let payload = EventPayload::Core(CoreEvent::ToolCall(ToolCallEvent {
        turn: log.turn,
        step: log.step,
        call_id: block.id.clone(),
        name: block.name.clone(),
        arguments: block.arguments.clone(),
        extra: JsonObject::new(),
    }));
    let input = EventInput::new(payload, None).map_err(log_fault)?;
    let event = session.append(input).map_err(log_fault)?;
    Ok(event.seq)
}

/// `tool/result`（结算时写；**表面事件**）：表面意图 `append`、`sourceEventSeqs = [那条 tool/call 的
/// seq]`；载荷按 §5.4 的映射造（`content` / `isError` / `callId` / `error` / `meta`）。
fn append_tool_result(
    session: &Rc<Session>,
    log: &BatchLog,
    call_id: &ToolCallId,
    outcome: &ToolOutcome,
    call_seq: SessionSeq,
) -> Result<(), ToolFault> {
    let payload = EventPayload::Core(CoreEvent::ToolResult(ToolResultEvent {
        turn: log.turn,
        step: log.step,
        message: tool_result_message(call_id, outcome.content().to_vec(), outcome.is_error())?,
        error: outcome
            .failure()
            .and_then(|failure| failure.info.as_ref())
            .map(|info| ToolResultError {
                name: info.name.clone(),
                code: info.code.clone(),
                reason: info.reason.clone(),
                extra: JsonObject::new(),
            }),
        meta: outcome_meta(outcome),
        extra: JsonObject::new(),
    }));
    let intent = SurfaceIntent::Append {
        source_event_seqs: vec![call_seq],
    };
    let input = EventInput::new(payload, Some(intent)).map_err(log_fault)?;
    let _ = session.append(input).map_err(log_fault)?;
    Ok(())
}

/// 结果里的 `meta`（成功与失败都可能有；`None` 就不写这个字段）。
fn outcome_meta(outcome: &ToolOutcome) -> Option<JsonValue> {
    match outcome {
        ToolOutcome::Success(success) => success.meta.clone(),
        ToolOutcome::Failure(failure) => failure.meta.clone(),
    }
}

/// 工具结果消息（§5.4 / D-P1-05-18）：`role = tool`、`source{kind: "tool", callId}`、
/// `toolCallId = source.callId`、`isError`（P1-01 的 `session.message_shape` 校验器逐条判）。
///
/// 消息 id 用调用 id 派生（非空即可 —— 校验器只要求非空字符串；上游用随机 uuid，这里不引入随机）。
fn tool_result_message(
    call_id: &ToolCallId,
    content: Vec<ContentBlock>,
    is_error: bool,
) -> Result<Message, ToolFault> {
    let mut fields = JsonObject::new();
    fields.insert(
        "callId".to_string(),
        JsonValue::String(call_id.as_str().to_string()),
    );
    let source = MessageSource::new("tool", fields).map_err(log_fault)?;
    let id = MessageId::new(format!("tool-result:{}", call_id.as_str())).map_err(log_fault)?;
    Ok(Message {
        id,
        role: MessageRole::Tool,
        content,
        source,
        tool_call_id: Some(call_id.clone()),
        is_error: Some(is_error),
        extra: JsonObject::new(),
    })
}

/// 日志追加失败 → 批的 `Err`（§6.9 只回 `ToolFault`）：消息保留会话侧的 `session.*` 码名。
fn log_fault(err: DshError) -> ToolFault {
    ToolFault::Invariant {
        message: format!("tool batch log could not be appended: {err}"),
    }
}
