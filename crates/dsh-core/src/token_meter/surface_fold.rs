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

/// 给整张节点表定价（本期节点的 `tokens` 就是固定启发式价）。
pub fn price_surface(nodes: &[MeterSurfaceNode]) -> SurfacePricing {
    let mut surface_tokens = 0u64;
    let mut priced = Vec::with_capacity(nodes.len());
    for node in nodes {
        surface_tokens = surface_tokens.saturating_add(node.heuristic_tokens);
        priced.push(TokenSurfaceNode {
            seq: node.seq,
            tokens: node.heuristic_tokens,
        });
    }
    SurfacePricing {
        nodes: priced,
        surface_tokens,
    }
}
