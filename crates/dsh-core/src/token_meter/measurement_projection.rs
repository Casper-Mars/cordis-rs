//! `tokenMeasurement` 投影单位（P1-03 方案 §5.5 / §6.6 / §7.6；账本 P103-B37）：
//! `stateVersion 2`、固定大小的恢复事实 `{ headerSeq, stepStart, anchor, invalidSeq }`。
//!
//! 对应上游 `token-meter/src/measurement-projection.ts`：
//!
//! - [`advance_measurement`] 是纯转移（不改进度、不动输入）：`request/header` 记 `headerSeq`、
//!   `step/start` 开一步（未闭合又来一个即拒）、`step/end` 清它（没有匹配的 `step/start` 即拒）、
//!   `assistant/message` 记 `anchor`（有 `usage` 且有 header 时锚点价用
//!   [`assemble_assistant_stream`] 的结果，
//!   否则退回 `derive_event_message` + `estimate_message`）；
//! - [`measurement_projection_definition`] 的 `apply` 捕错并记**首个失败位置** `invalidSeq`
//!   （不规则位置之后的事件不再折），`measure` 在该位置重算并报**同一个错**（不换码）；
//! - **注册不在这里**：本模块只给定义与纯函数，注册发生在 `TokenMeterPlugin` 的 `ctx.effect` 里
//!   （`session_projection` 注册表保持零内置定义）。
//!
//! 边界不合的码：`session.log_corrupt`（`measure` 读日志失败原样上抛 `session.*`，不新增码，§6.8；
//! 与 `llm_retry` 对坏载荷的码同口径）。消息点名事件类型、seq 与原因。

use crate::error::{DshError, ErrorCode};
use crate::llm::assembler::BlockAssembler;
use crate::llm::assistant_stream::assemble_assistant_stream;
use crate::session::{
    derive_event_message, CoreEvent, EventPayload, SessionEvent, SessionHeader, SessionLogOffset,
    SessionSeq,
};
use crate::session_projection::ProjectionDefinition;
use crate::token_meter::estimate::{estimate_content, estimate_message, ROLE_OVERHEAD};
use crate::values::TokenUsage;

/// 投影键：`tokenMeasurement`（方案 §5.5）。
pub const TOKEN_MEASUREMENT_PROJECTION_KEY: &str = "tokenMeasurement";

/// 投影状态的持久化形态版本（方案 §5.5）：`2`。
pub const TOKEN_MEASUREMENT_STATE_VERSION: u64 = 2;

/// 一个打开的步（`stepStart` 的 `{ turn, step }`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StepPosition {
    /// 轮次号。
    pub turn: u64,
    /// 步号。
    pub step: u64,
}

/// 最近一次成功 `assistant/message` 的锚点事实（`anchor`）。
#[derive(Debug, Clone, PartialEq)]
pub struct MeasurementAnchor {
    /// 记锚点时的当前 header 引用（没有 header 即 `None`）。
    pub header_seq: Option<SessionSeq>,
    /// 该 assistant 消息的启发式价（有 `usage` 且解析出内容块时用流装配结果，否则用派生消息）。
    pub assistant_tokens: u64,
    /// 适配器报的 token 计数（只有「有 usage 且有 header」时带上）。
    pub usage: Option<TokenUsage>,
}

/// `tokenMeasurement` 单位的状态：一个 header 引用、一个打开的步、最近一次成功调用的锚点与首个失败位置。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MeasurementState {
    /// 最新 `request/header` 的 seq。
    pub header_seq: Option<SessionSeq>,
    /// 当前打开的 `step/start`（没有即 `None`）。
    pub step_start: Option<StepPosition>,
    /// 最近一次 `assistant/message` 的锚点。
    pub anchor: Option<MeasurementAnchor>,
    /// 首个失败位置（`apply` 捕错时记下；有了它之后不再折进任何事件）。
    pub invalid_seq: Option<SessionSeq>,
}

/// 一条边界 / 载荷错误：点名事件类型、seq 与原因；码是 `session.log_corrupt`（不新增码）。
fn measurement_error(event: &SessionEvent, detail: impl AsRef<str>) -> DshError {
    DshError::new(
        ErrorCode::LogCorrupt,
        format!(
            "token meter: {} at seq {} {}",
            event.type_name(),
            event.seq.get(),
            detail.as_ref()
        ),
    )
}

/// `state.step_start` 是否正好是 `turn` / `step` 那一步。
fn step_matches(state: &MeasurementState, turn: u64, step: u64) -> bool {
    state
        .step_start
        .is_some_and(|open| open.turn == turn && open.step == step)
}

/// 推进一条计量前缀，不改上一份状态（方案的 `advanceMeasurement`）。
///
/// `request/header` 只记 seq：上游这里的 `canonicalHeader(...)` 校验在 Rust 侧的写入边界已经做过
/// （`session.request_header` 拒非规范 header，读回也必过同一条校验），这里不重复判。
///
/// # Errors
///
/// `session.log_corrupt`：`step/start` 在上一步结束前又来一个、`step/end` / `assistant/message`
/// 没有匹配的 `step/start`，或 `assistant/message` 的流记录装不出内容块。消息点名事件类型、seq 与原因。
pub fn advance_measurement(
    state: &MeasurementState,
    event: &SessionEvent,
) -> Result<MeasurementState, DshError> {
    let EventPayload::Core(core) = &event.payload else {
        return Ok(state.clone());
    };
    match core {
        CoreEvent::RequestHeader(_) => Ok(MeasurementState {
            header_seq: Some(event.seq),
            ..state.clone()
        }),
        CoreEvent::StepStart(payload) => {
            if let Some(open) = state.step_start {
                return Err(measurement_error(
                    event,
                    format!("arrived before turn {}/step {} ended", open.turn, open.step),
                ));
            }
            Ok(MeasurementState {
                step_start: Some(StepPosition {
                    turn: payload.turn,
                    step: payload.step,
                }),
                ..state.clone()
            })
        }
        CoreEvent::StepEnd(payload) => {
            if !step_matches(state, payload.turn, payload.step) {
                return Err(measurement_error(event, "has no matching step/start event"));
            }
            Ok(MeasurementState {
                step_start: None,
                ..state.clone()
            })
        }
        CoreEvent::AssistantMessage(payload) => {
            if !step_matches(state, payload.turn, payload.step) {
                return Err(measurement_error(event, "has no matching step/start event"));
            }
            let (assistant_tokens, usage) = if payload.usage.is_some() && state.header_seq.is_some()
            {
                let mut assembler = BlockAssembler::new();
                assemble_assistant_stream(&payload.stream, &mut assembler).map_err(|err| {
                    measurement_error(
                        event,
                        format!("carries a stream that cannot be assembled: {err}"),
                    )
                })?;
                let content = assembler.blocks().map_err(|err| {
                    measurement_error(
                        event,
                        format!("carries a stream that cannot be assembled: {err}"),
                    )
                })?;
                let tokens = if content.is_empty() {
                    0
                } else {
                    estimate_content(&content).saturating_add(ROLE_OVERHEAD)
                };
                (tokens, payload.usage.clone())
            } else {
                let message = derive_event_message(event, None);
                (message.as_deref().map_or(0, estimate_message), None)
            };
            Ok(MeasurementState {
                anchor: Some(MeasurementAnchor {
                    header_seq: state.header_seq,
                    assistant_tokens,
                    usage,
                }),
                ..state.clone()
            })
        }
        _ => Ok(state.clone()),
    }
}

/// 单位的一次转移（含捕错）：已经记下首个失败位置就原样返回；否则 [`advance_measurement`]，
/// 失败时把 `invalid_seq` 记成这条事件的 seq（其余字段停失败之前）。
pub(crate) fn apply_measurement_event(
    state: &MeasurementState,
    event: &SessionEvent,
) -> MeasurementState {
    if state.invalid_seq.is_some() {
        return state.clone();
    }
    match advance_measurement(state, event) {
        Ok(next) => next,
        Err(_) => MeasurementState {
            invalid_seq: Some(event.seq),
            ..state.clone()
        },
    }
}

/// `measurement` 单位的投影定义（键 `tokenMeasurement`、`stateVersion 2`、`summary` 缺省 `true`）。
///
/// 注册它的是 `TokenMeterPlugin`（`ctx.effect`），不是 `session_projection` 注册表。
pub fn measurement_projection_definition() -> ProjectionDefinition<MeasurementState> {
    ProjectionDefinition::new(
        TOKEN_MEASUREMENT_PROJECTION_KEY,
        |_header: &SessionHeader, _inherited: SessionLogOffset| MeasurementState::default(),
        |state: &MeasurementState, event: &SessionEvent| -> Result<MeasurementState, DshError> {
            Ok(apply_measurement_event(state, event))
        },
    )
    .with_state_version(TOKEN_MEASUREMENT_STATE_VERSION)
}
