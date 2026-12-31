//! Agent 日志的「消耗工作」账（方案 §4.1 / 上游 `e018ed8` 的 `agent/src/consumed-work.ts`）。
//!
//! 用 inbox 的删除与取消结果**区分「消费掉的输入」与「丢掉的活」**（上游模块注释）：
//!
//! - 一个进了模型步的 turn，或一个认领了 inbox 输入之后失败 / 被停 / 被拒的 turn，是「consumed work 的
//!   结算者」（[`ConsumedWork::end`]）；
//! - 在那之后被 `outcome: canceled` 的删除**丢掉的、一行都没跑**的活（且那次替换没留下任何插入），
//!   记 [`ConsumedWork::dropped_unrun`] —— 没有任何 `turn/end` 能描述它。
//!
//! 单遍 fold；输入**只有日志本身**（调用方不必在取消前采样活状态），所以「谁取消的」读出来是同一份。
//!
//! **只用上游字段名读载荷**：`agent/inbox/spliced` 的 `removedCount`（camelCase，`e018ed8` 的落盘形状；
//! Rust 侧的值层字段名是 T2 `InboxSplice.removed_count`，两者是同一字段的两个面）。

use std::collections::BTreeSet;
use std::rc::Rc;

use crate::session::{CoreEvent, EventPayload, SessionEvent, TurnEndReason};

/// 一个 Agent 日志对它消费掉的活的结算（上游 `ConsumedWork`）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ConsumedWork {
    /// 最后一个对「consumed work」有交代的闭合 turn：进过模型步，或认领过 inbox 输入之后失败 / 被停 /
    /// 被拒。一个 turn 都没闭合过就是 `None`。
    pub end: Option<Rc<SessionEvent>>,
    /// 那个 turn 之后，有没有被取消从 inbox 里丢掉、一行都没跑的活。
    pub dropped_unrun: bool,
}

/// [`fold_consumed_work_for_event`] 的中间状态（上游 `ConsumedWorkFoldState`）：
/// 结算结果 + 还开着的 turn 与两个记名的集合。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ConsumedWorkFoldState {
    /// 已结算的那个 turn（见 [`ConsumedWork::end`]）。
    pub end: Option<Rc<SessionEvent>>,
    /// 见 [`ConsumedWork::dropped_unrun`]。
    pub dropped_unrun: bool,
    /// 当前开着的 turn（认领记到它头上）。
    pub open: Option<u64>,
    /// 进过模型步、还没闭合的 turn。
    pub stepped: BTreeSet<u64>,
    /// 认领过 inbox 输入、还没闭合的 turn。
    pub claimed: BTreeSet<u64>,
}

/// 一个「认领过输入、但没进模型步」的 turn，它的结束方式算不算对那批输入有交代（上游 `accountsForClaim`）。
///
/// 只有 `completed` 不算（它的认领被改写掉了，本来就没活可跑）；`blocked` 也算 —— 产生它的 pre-step
/// 否决丢弃了认领的那批消息。未知种类一律按「有交代」处理：不能让一个叫不出名字的结束读成成功。
pub fn accounts_for_claim(reason: &TurnEndReason) -> bool {
    !matches!(reason.kind(), "completed")
}

/// 把一整份日志（或它的一段后缀）折成它的 consumed-work 账（上游 `foldConsumedWork`）。
pub fn fold_consumed_work(events: &[Rc<SessionEvent>]) -> ConsumedWork {
    let mut state: Option<ConsumedWorkFoldState> = None;
    for event in events {
        state = Some(fold_consumed_work_for_event(state, event));
    }
    match state {
        Some(state) => ConsumedWork {
            end: state.end,
            dropped_unrun: state.dropped_unrun,
        },
        None => ConsumedWork::default(),
    }
}

/// 按日志的**下一条**事件推进一次 fold（上游 `foldConsumedWorkForEvent`）。
///
/// `state` 取前面事件折出来的状态（第一条事件之前给 `None`）；它的两个 turn 集合随返回值带走
/// —— 每个状态只推进一次。
pub fn fold_consumed_work_for_event(
    state: Option<ConsumedWorkFoldState>,
    event: &Rc<SessionEvent>,
) -> ConsumedWorkFoldState {
    let ConsumedWorkFoldState {
        mut end,
        mut dropped_unrun,
        mut open,
        mut stepped,
        mut claimed,
    } = state.unwrap_or_default();
    match &event.payload {
        EventPayload::Core(CoreEvent::TurnStart(start)) => {
            open = Some(start.turn);
        }
        EventPayload::Core(CoreEvent::StepStart(step)) => {
            stepped.insert(step.turn);
        }
        EventPayload::Core(CoreEvent::TurnEnd(turn_end)) => {
            let turn = turn_end.turn;
            open = None;
            let had_step = stepped.remove(&turn);
            let had_claim = claimed.remove(&turn);
            if had_step || (had_claim && accounts_for_claim(&turn_end.reason)) {
                end = Some(Rc::clone(event));
                // 这个 turn 闭合之前丢掉的那些，已经由它自己的结束交代了；只有之后丢的才算没交代。
                dropped_unrun = false;
            }
        }
        EventPayload::Opaque { type_name, data } if type_name == "agent/inbox/spliced" => {
            let Some(object) = data.as_object() else {
                return ConsumedWorkFoldState {
                    end,
                    dropped_unrun,
                    open,
                    stepped,
                    claimed,
                };
            };
            if !object.contains_key("removedCount") {
                return ConsumedWorkFoldState {
                    end,
                    dropped_unrun,
                    open,
                    stepped,
                    claimed,
                };
            }
            if object.get("outcome").and_then(serde_json::Value::as_str) == Some("canceled") {
                // 替换会让那批活换个身份继续排队 —— 只有「取消且什么都没留下」才算丢掉。
                let inserted = object
                    .get("inserted")
                    .and_then(serde_json::Value::as_array)
                    .map_or(0, Vec::len);
                dropped_unrun = dropped_unrun || inserted == 0;
            } else if open.is_some() {
                // 认领是循环自己在步边界上的读，永远发生在 turn 之内。
                let current = open;
                if let Some(turn) = current {
                    claimed.insert(turn);
                }
            }
        }
        _ => {}
    }
    ConsumedWorkFoldState {
        end,
        dropped_unrun,
        open,
        stepped,
        claimed,
    }
}
