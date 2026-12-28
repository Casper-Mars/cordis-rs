//! 表面折价（P1-03 方案 §5.5 / §7.6 第 2 步；账本 P103-B35）：每个保留节点带身份与启发式价，
//! 每个表面事件按 `append` / `replace` 给出「新节点 + 取代价差」的计划，再提交到节点表。
//!
//! 对应上游 `token-meter/src/surface-fold.ts` 的「计划 / 提交」两步（本单元不做路由定价，所以节点只带
//! 固定启发式价：没有图片 / 文件的附件出现位置，也没有 `heuristicTokens` 与路由价之分）：
//!
//! - [`plan_surface_tokens`] 只读地算出一条表面事件的价：`append` 加一个节点、`replace` 用一个节点替换
//!   一段（并减掉被遮蔽节点的价）；replace 的范围在已提交的节点表里找不到即拒（提交时已过表面校验，
//!   走到这里说明日志坏了，响亮地失败而不是跳过）；
//! - [`commit_surface_tokens`] 就地落地计划（不会失败，所以不会留下半落地的节点表）；
//! - [`price_surface`] 把节点表变成服务面上的 [`TokenSurfaceNode`] 列表与表面总价。
//!
//! 节点的价由该事件**派生出来的消息**定（[`derive_event_message`]，无投影视图：表面事件自己的消息
//! 不来自投影）；派生不出消息的节点价为 0。

use crate::error::{DshError, ErrorCode};
use crate::session::{derive_event_message, SessionEvent, SessionSeq, SurfaceOp};
use crate::token_meter::estimate::estimate_message;
use crate::token_meter::{signed_delta, TokenSurfaceNode};
use crate::values::Message;

/// 节点表里的一个节点：事件身份 + 固定启发式价（可重建的位置价格缓存的内容）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeterSurfaceNode {
    /// 表面事件的持久 seq。
    pub seq: SessionSeq,
    /// 该节点派生消息的启发式价（派生不出消息即 0）。
    pub heuristic_tokens: u64,
}

/// 计划把新节点放在哪里。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceTokenTarget {
    /// 追加到表尾。
    Append,
    /// 取代含首尾的下标区间（`replace` 的当前范围）。
    Replace {
        /// 被取代区间的首个下标（含）。
        start_idx: usize,
        /// 被取代区间的末个下标（含）。
        end_idx: usize,
    },
}

/// 一次表面事件的价格变化计划（[`plan_surface_tokens`] 的产物）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceTokenPlan {
    /// 事件自己节点的价（派生不出消息即 0）。
    pub tokens: u64,
    /// 表面总价的有符号变化：`tokens` 减去被遮蔽节点的价。
    pub delta_tokens: i64,
    /// 提交时插入的节点。
    pub node: MeterSurfaceNode,
    /// 提交位置。
    pub target: SurfaceTokenTarget,
}

/// 一条表面事件的节点（`message` 为该事件派生的消息）。
fn analyze_node(seq: SessionSeq, message: Option<&Message>) -> MeterSurfaceNode {
    MeterSurfaceNode {
        seq,
        heuristic_tokens: message.map_or(0, estimate_message),
    }
}

fn range_error(event: &SessionEvent, start: SessionSeq, end: SessionSeq) -> DshError {
    DshError::new(
        ErrorCode::LogCorrupt,
        format!(
            "token surface: replace at seq {} has invalid current range {start}-{end}",
            event.seq.get()
        ),
    )
}

/// 校验并给一条表面事件定价，不改节点表（方案 §5.5 的 `planSurfaceTokens`）。
///
/// # Errors
///
/// `session.log_corrupt`：表面类型的事件没带表面元数据（提交时已校验过，走到这里说明日志坏了），或
/// `replace` 声明的范围在节点表里找不到 / 次序颠倒。
pub fn plan_surface_tokens(
    nodes: &[MeterSurfaceNode],
    event: &SessionEvent,
) -> Result<SurfaceTokenPlan, DshError> {
    let derived = derive_event_message(event, None);
    let node = analyze_node(event.seq, derived.as_deref());
    let tokens = node.heuristic_tokens;
    let Some(surface) = &event.surface else {
        return Err(DshError::new(
            ErrorCode::LogCorrupt,
            format!(
                "token surface: surface event \"{}\" at seq {} carries no surface metadata",
                event.type_name(),
                event.seq.get()
            ),
        ));
    };
    match surface.op {
        SurfaceOp::Append => Ok(SurfaceTokenPlan {
            tokens,
            delta_tokens: signed_delta(tokens, 0),
            node,
            target: SurfaceTokenTarget::Append,
        }),
        SurfaceOp::Replace { start, end } => {
            let start_idx = nodes.iter().position(|candidate| candidate.seq == start);
            let end_idx = nodes.iter().position(|candidate| candidate.seq == end);
            let (Some(start_idx), Some(end_idx)) = (start_idx, end_idx) else {
                return Err(range_error(event, start, end));
            };
            if start_idx > end_idx {
                return Err(range_error(event, start, end));
            }
            let removed = nodes[start_idx..=end_idx]
                .iter()
                .fold(0u64, |total, candidate| {
                    total.saturating_add(candidate.heuristic_tokens)
                });
            Ok(SurfaceTokenPlan {
                tokens,
                delta_tokens: signed_delta(tokens, removed),
                node,
                target: SurfaceTokenTarget::Replace { start_idx, end_idx },
            })
        }
    }
}

/// 把一条已校验的计划落地到节点表（不会失败，所以不会留下半落地的节点表）。
pub fn commit_surface_tokens(nodes: &mut Vec<MeterSurfaceNode>, plan: SurfaceTokenPlan) {
    match plan.target {
        SurfaceTokenTarget::Append => nodes.push(plan.node),
        SurfaceTokenTarget::Replace { start_idx, end_idx } => {
            nodes.splice(start_idx..=end_idx, [plan.node]);
        }
    }
}

/// 一次表面定价的产物：可对账的节点列表（`{ seq, tokens }`）与表面总价（= 节点价之和）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfacePricing {
    /// 当前表面节点（模型可见顺序）。
    pub nodes: Vec<TokenSurfaceNode>,
    /// 表面总价。
    pub surface_tokens: u64,
}

/// 节点表的总价（只求和：锚点前的表面只要总价，不用构造一整张 [`TokenSurfaceNode`] 表）。
pub fn surface_tokens(nodes: &[MeterSurfaceNode]) -> u64 {
    nodes.iter().fold(0u64, |total, node| {
        total.saturating_add(node.heuristic_tokens)
    })
}

/// 给整张节点表定价（本期节点的 `tokens` 就是固定启发式价）。
pub fn price_surface(nodes: &[MeterSurfaceNode]) -> SurfacePricing {
    SurfacePricing {
        nodes: nodes
            .iter()
            .map(|node| TokenSurfaceNode {
                seq: node.seq,
                tokens: node.heuristic_tokens,
            })
            .collect(),
        surface_tokens: surface_tokens(nodes),
    }
}

#[cfg(test)]
mod tests {
    use super::{plan_surface_tokens, surface_tokens, MeterSurfaceNode};
    use crate::error::ErrorCode;
    use crate::session::{
        CoreEvent, EventInput, EventPayload, SessionEvent, SessionSeq, SurfaceIntent, UnixMillis,
    };
    use crate::values::{ContentBlock, Message, MessageId, MessageRole, MessageSource, TextBlock};

    fn node(seq: u64, heuristic_tokens: u64) -> MeterSurfaceNode {
        MeterSurfaceNode {
            seq: SessionSeq::new(seq),
            heuristic_tokens,
        }
    }

    /// 一条 `user/message` 的 replace 事件（声明范围 `start..end`）。
    fn replace_event(seq: u64, start: u64, end: u64) -> SessionEvent {
        let message = Message {
            id: MessageId::new("m-replace").expect("message id"),
            role: MessageRole::User,
            content: vec![ContentBlock::Text(TextBlock {
                text: "x".to_string(),
                extra: Default::default(),
            })],
            source: MessageSource::of_kind("user").expect("source"),
            tool_call_id: None,
            is_error: None,
            extra: Default::default(),
        };
        let input = EventInput::new(
            EventPayload::Core(CoreEvent::UserMessage(message)),
            Some(SurfaceIntent::replace(
                SessionSeq::new(start),
                SessionSeq::new(end),
                vec![SessionSeq::new(start)],
            )),
        )
        .expect("a user/message replace carries its surface intent");
        input.into_event(SessionSeq::new(seq), UnixMillis::new(1))
    }

    /// `replace` 的当前范围在节点表里找不到 / 次序颠倒 ⇒ `session.log_corrupt`（提交时已过表面校验，
    /// 走到这里说明日志坏了，响亮失败而不是跳过）。这条路径在真实会话上不可达（`Session` 的写入与
    /// 回放都会先拒掉坏 replace），所以只有纯函数这一条断言。
    #[test]
    fn plan_rejects_a_replace_range_absent_from_the_node_table() {
        let nodes = vec![node(0, 8)];
        let err = plan_surface_tokens(&nodes, &replace_event(6, 3, 5))
            .expect_err("a replace range absent from the node table is log corruption");
        assert_eq!(err.code(), ErrorCode::LogCorrupt);
        assert!(
            err.message()
                .contains("token surface: replace at seq 6 has invalid current range 3-5"),
            "the message names the event, seq and the declared range: {}",
            err.message()
        );

        let reversed = vec![node(3, 8), node(5, 8)];
        let err = plan_surface_tokens(&reversed, &replace_event(6, 5, 3))
            .expect_err("a reversed replace range is refused");
        assert_eq!(err.code(), ErrorCode::LogCorrupt);
        assert!(
            err.message().contains("invalid current range 5-3"),
            "the reversed range is named: {}",
            err.message()
        );
    }

    /// 总价只求和：节点数不影响结果，价格相加（锚点前的表面用得到）。
    #[test]
    fn surface_tokens_sums_node_prices() {
        assert_eq!(surface_tokens(&[]), 0);
        assert_eq!(surface_tokens(&[node(1, 8)]), 8);
        assert_eq!(surface_tokens(&[node(1, 8), node(2, 10), node(5, 12)]), 30);
    }
}
