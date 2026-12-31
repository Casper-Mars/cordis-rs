//! 失败补 tool result（方案 v1.5 §6.11 / §7.4；账本 P106-B26；不变式 I5 · I10）。
//!
//! step 抛错 / 取消时，**模型广告过、但还没被结果收口**的每个调用补一条错误 `tool/result`
//! （`TOOL_OUTCOME_UNKNOWN` / `TOOL_NOT_STARTED`），补完再写 `step/end`；原失败原样进
//! `turn/end.reason`，补结果失败 ⇒ 聚合错误（原失败仍是主因）。
//!
//! ## 复用形态（§6.11 写死，本单元不改 `session_data_persisted` 一行）
//!
//! 回放与合成消息全用 P1-02 的 [`ToolCallRecovery`]（`pub use` 已导出）：
//!
//! 1. `ToolCallRecovery::new(OpenTurnCloseCause::Interrupted)` —— **必须显式传 cause**；
//! 2. 从这一步那条 `step/start` 的 offset 起 `await session.read_events(Some(from), None)`
//!    （它是 **async**，入参是两个 `Option<SessionLogOffset>`）→ 逐条 `observe`；
//! 3. 对 `results()` 的每条：把 `data` 重建成 [`EventPayload::Core`] 里的 `ToolResult`（`ToolResultEvent`）+
//!    [`SurfaceIntent`] 的 **append** 形态（`sourceEventSeqs` 用结果自带的那一段）再 `append`；
//! 4. 补完由调用方（`driver/mod.rs` 的 `run_turn`）写 `step/end`。
//!
//! **回放区间是「本 step 的 `step/start` 之后」**：`ToolCallRecovery` 见到 `step/end` / `turn/end`
//! 会清掉待答项，而 `step/end` 还没写 ⇒ `observe` 到的是本步的全部广告与已结算结果。
//!
//! ## 不重补的两类（别多做）
//!
//! - **被取消压过的调用**由 P1-05 的批补 `ABORTED_BEFORE_DISPATCH`（`D-P1-06-17`）：批照常回
//!   `Ok`，结果已经落盘 ⇒ 回放后没有待答项，这里一条都不写（取消路照样调本函数，是幂等的）；
//! - **已结算的**调用：`tool/result`（表面 append）会把那条从待答项里消掉，不重复补。
//!
//! 合成消息的 `id` 里烘着合成时的 seq（见 `closers.rs` 的 `interrupted-tool-result-<callId>-<seq>`）
//! —— **不要去断言它**；判据按「每个未应答调用恰一条结果 + 码名 + 文案前缀」。

use std::rc::Rc;

use crate::agent::values::AgentFailure;
use crate::error::{DshError, ErrorCode};
use crate::session::{CoreEvent, EventInput, EventPayload, SessionLogOffset, SurfaceIntent};
use crate::session_data_persisted::{OpenTurnCloseCause, ToolCallRecovery};
use crate::session_store::Session;

/// 补上「模型广告过、但还没被结果收口」的每个调用的一条错误 `tool/result`（§6.11）。
///
/// `from` 是本 step 那条 `step/start` 的 offset（回放从这里起到日志末尾）。回补条数
/// （没有待答项就是 `0` —— 取消路由批补过的那条路走这里，一条都不写）。
///
/// # Errors
///
/// - 回放读日志失败（`session.read_events` 的错原样上抛）；
/// - 合成事件建不出来（`ToolCallRecovery::results` 的信封校验，实际不可达）；
/// - 某条 `tool/result` 追加失败（`session.append` 的错原样上抛）。
pub async fn recover_step_tool_results(
    session: &Rc<Session>,
    from: SessionLogOffset,
) -> Result<usize, DshError> {
    let events = session.read_events(Some(from), None).await?;
    let mut recovery = ToolCallRecovery::new(OpenTurnCloseCause::Interrupted);
    for event in &events {
        recovery.observe(event);
    }
    let mut patched = 0;
    for synthetic in recovery.results()? {
        // `sourceEventSeqs` 用结果自带的那一段（记过 `tool/call` 的带 `[callSeq]`，没记过的不带）。
        let source_event_seqs = synthetic
            .surface
            .as_ref()
            .map(|meta| meta.source_event_seqs.clone())
            .unwrap_or_default();
        // 载荷从结果的 `data` 重建（`results()` 只造 `tool/result`，别的变体在这里就是内部错）。
        let payload = match &synthetic.payload {
            EventPayload::Core(CoreEvent::ToolResult(data)) => {
                EventPayload::Core(CoreEvent::ToolResult(data.clone()))
            }
            other => {
                return Err(DshError::new(
                    ErrorCode::LogCorrupt,
                    format!(
                        "tool result recovery produced \"{}\", not \"tool/result\"",
                        other.type_name()
                    ),
                ))
            }
        };
        // 表面类型必带意图（`EventInput::new` 强制）：**append** 形态 + 源引用。
        let input = EventInput::new(payload, Some(SurfaceIntent::Append { source_event_seqs }))?;
        session.append(input)?;
        patched += 1;
    }
    Ok(patched)
}

/// 补结果失败的聚合（§6.11 第 4 步）：**原失败仍是主因** —— 原失败的码与文本原样在前，
/// 补结果的失败接在同一条文本后面（`LlmFailure` 的形状照旧保留，`UNKNOWN` 也照旧是 `UNKNOWN`）。
///
/// `AgentFailure` 是 T1 的值类型（两个变体、没有 context 字段，本单元不改 `agent/**`）——
/// 聚合落在 `message` 上：`<原文本> (also: <补结果的失败>)`。
#[must_use]
pub fn aggregate_failure(original: AgentFailure, patch: &DshError) -> AgentFailure {
    let detail = format!("cannot patch the unanswered tool results: {patch}");
    match original {
        AgentFailure::Llm(mut failure) => {
            failure.message = format!("{} (also: {detail})", failure.message);
            AgentFailure::Llm(failure)
        }
        AgentFailure::Unknown { message } => {
            AgentFailure::unknown(format!("{message} (also: {detail})"))
        }
    }
}
