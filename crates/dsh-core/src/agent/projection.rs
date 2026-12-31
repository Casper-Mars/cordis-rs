//! `turnBoundary` 投影（§4.1 / §5.3 的 v2；`turn_boundary_of` 的读面）。
//!
//! **只定义、不注册**：键 `turnBoundary` / `stateVersion 2` 的注册归 `agent_loop::hardening`
//! （方案 §4.6 末两行）；本文件给纯 fold 与定义工厂，注册表用同一份 fold 读它
//! （[`crate::agent::registry::AgentRegistry::turn_boundary_of`]）。
//!
//! fold（逐条照上游 `e018ed8` 的 `ProjectionDefinition<'turnBoundary', TurnBoundaryProjection>`）：
//!
//! | 事件 | 状态变化 |
//! |---|---|
//! | `turn/start` | `openTurnStartSeq = seq`、`lastTurn = data.turn` |
//! | `turn/end` | `openTurnStartSeq = None` |
//! | `step/start` | `lastStepStartSeq = seq`、`lastStepBoundary = {kind:"start", seq}` |
//! | `step/end` | `lastStepBoundary = {kind:"end", seq}` |
//! | 其它 | 原状态（同一个值，不重造） |

use std::rc::Rc;

use crate::agent::values::{StepBoundary, StepBoundaryKind, TurnBoundaryProjection};
use crate::error::DshError;
use crate::session::{CoreEvent, EventPayload, SessionEvent, SessionHeader, SessionLogOffset};
use crate::session_projection::ProjectionDefinition;

/// 投影键（§5.3）。
pub const TURN_BOUNDARY_PROJECTION_KEY: &str = "turnBoundary";
/// 投影状态版本（§5.3 / D-P1-06-08）。
pub const TURN_BOUNDARY_STATE_VERSION: u64 = 2;

/// 纯 fold：按一条事件推进 `turnBoundary` 状态（[`turn_boundary_projection`] 的 `apply` 就是它）。
///
/// 不读服务、不改输入；四个分支之外的任何事件都原样回传。
pub fn apply_turn_boundary(
    state: &TurnBoundaryProjection,
    event: &SessionEvent,
) -> TurnBoundaryProjection {
    match &event.payload {
        EventPayload::Core(CoreEvent::TurnStart(start)) => TurnBoundaryProjection {
            open_turn_start_seq: Some(event.seq),
            last_turn: start.turn,
            ..state.clone()
        },
        EventPayload::Core(CoreEvent::TurnEnd(_)) => TurnBoundaryProjection {
            open_turn_start_seq: None,
            ..state.clone()
        },
        EventPayload::Core(CoreEvent::StepStart(_)) => TurnBoundaryProjection {
            last_step_start_seq: Some(event.seq),
            last_step_boundary: Some(StepBoundary {
                kind: StepBoundaryKind::Start,
                seq: event.seq,
            }),
            ..state.clone()
        },
        EventPayload::Core(CoreEvent::StepEnd(_)) => TurnBoundaryProjection {
            last_step_boundary: Some(StepBoundary {
                kind: StepBoundaryKind::End,
                seq: event.seq,
            }),
            ..state.clone()
        },
        _ => state.clone(),
    }
}

/// `turnBoundary` 投影定义（键 `turnBoundary` / `stateVersion 2`）。
///
/// **注册归 `agent_loop::hardening`**（方案 §4.6）：拿到 `sessionProjections` 服务后用
/// [`crate::session_projection::SessionProjectionRegistry::register`] 注册它即可，本模块不注册。
pub fn turn_boundary_projection() -> ProjectionDefinition<TurnBoundaryProjection> {
    ProjectionDefinition::new(
        TURN_BOUNDARY_PROJECTION_KEY,
        |_header: &SessionHeader, _offset: SessionLogOffset| TurnBoundaryProjection::initial(),
        |state: &TurnBoundaryProjection,
         event: &SessionEvent|
         -> Result<TurnBoundaryProjection, DshError> {
            Ok(apply_turn_boundary(state, event))
        },
    )
    .with_state_version(TURN_BOUNDARY_STATE_VERSION)
}

/// 从一份完整日志折叠出当前边界（没有投影句柄时的读法：与投影**同一份** fold，不另写实现）。
pub fn fold_turn_boundary(events: &[Rc<SessionEvent>]) -> TurnBoundaryProjection {
    let mut state = TurnBoundaryProjection::initial();
    for event in events {
        state = apply_turn_boundary(&state, event);
    }
    state
}
