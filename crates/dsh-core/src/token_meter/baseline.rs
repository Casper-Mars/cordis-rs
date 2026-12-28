//! 基线选择（P1-03 方案 §5.5 / §6.6 / §7.6 第 4 步；账本 P103-B35）：三分支 + `totalTokens` 非负。
//!
//! 对应上游 `token-meter/src/index.ts` 的 `measure` 里的基线选择，抽成纯函数（不碰会话 / 服务 / 缓存，
//! 能单独断言）：
//!
//! - **锚点分支**：锚点的 header 与当前 header 相等（都缺也算相等）⇒ 锚点价 = 锚点前表面总价 +
//!   `anchor.assistantTokens`，再与 `usage`（互不相交桶之和）比大小：`usage` 不小于估价值就用
//!   `{ kind: usage }`，否则 `{ kind: estimated }`；`surfaceDeltaTokens = 当前表面价 - 锚点价`；
//! - **空分支**：没有 header 且表面为空 ⇒ `{ kind: none, tokens: 0 }`、`surfaceDeltaTokens = 0`；
//! - **估算分支**：其余 ⇒ `{ kind: estimated, tokens: estimateToolsTokens + 当前表面价 }`、`delta = 0`。
//!
//! 三条分支之后都是 `totalTokens = max(0, baseline.tokens + surfaceDeltaTokens)`（见 [`total_tokens`]）。

use crate::token_meter::estimate::estimate_tools_tokens;
use crate::token_meter::{signed_delta, TokenMeasurementBaseline};
use crate::values::{EpochHeader, TokenUsage};

/// 锚点分支要用的事实（调用方给：锚点 header 的缓存值、锚点前的表面价、锚点消息的价与 usage）。
#[derive(Debug, Clone)]
pub struct AnchorInputs<'a> {
    /// 锚点记下的 header 引用在价格缓存里解出来的值（`headerSeq` 为 `None` 或缓存里没有它即 `None`）。
    pub cached_header: Option<EpochHeader>,
    /// 锚点消息的启发式价（`anchor.assistantTokens`）。
    pub assistant_tokens: u64,
    /// 锚点记下的 usage（只有「有 usage 且有 header」时是 `Some`）。
    pub usage: Option<&'a TokenUsage>,
}

/// 一次基线选择的产物：基线本身与表面相对基线的有符号价差。
#[derive(Debug, Clone, PartialEq)]
pub struct BaselineSelection {
    /// 当前请求压力的基线。
    pub baseline: TokenMeasurementBaseline,
    /// 表面相对锚点的有符号价差（只有锚点分支非 0）。
    pub surface_delta_tokens: i64,
}

/// 一次模型调用的 usage 总价：把互不相交的桶相加（推理输出已含在 `output` 里，不重复计）。
pub fn usage_tokens(usage: &TokenUsage) -> u64 {
    usage
        .input_tokens
        .saturating_add(usage.cache_read_tokens.unwrap_or(0))
        .saturating_add(usage.cache_write_tokens.unwrap_or(0))
        .saturating_add(usage.output_tokens)
}

/// 两个可选信封的相等（都缺 = 相等；只有一个缺 = 不相等；都有 = [`EpochHeader::equals`]）。
fn optional_header_equals(left: Option<&EpochHeader>, right: Option<&EpochHeader>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => left.equals(right),
        (None, None) => true,
        _ => false,
    }
}

/// 选基线（三分支，见模块头）。`anchor_surface_tokens` 是锚点前的表面总价（不含锚点消息自己）。
pub fn select_baseline(
    anchor: Option<&AnchorInputs<'_>>,
    anchor_surface_tokens: u64,
    header: Option<&EpochHeader>,
    surface_tokens: u64,
) -> BaselineSelection {
    if let Some(anchor) = anchor {
        if optional_header_equals(anchor.cached_header.as_ref(), header) {
            let anchored_tokens = anchor_surface_tokens.saturating_add(anchor.assistant_tokens);
            let estimated_anchor_tokens =
                estimate_tools_tokens(header).saturating_add(anchored_tokens);
            let baseline = match (anchor.usage, anchor.usage.map(usage_tokens)) {
                (Some(usage), Some(usage_total)) if usage_total >= estimated_anchor_tokens => {
                    TokenMeasurementBaseline::Usage {
                        tokens: usage_total,
                        usage: usage.clone(),
                    }
                }
                _ => TokenMeasurementBaseline::Estimated {
                    tokens: estimated_anchor_tokens,
                },
            };
            return BaselineSelection {
                baseline,
                surface_delta_tokens: signed_delta(surface_tokens, anchored_tokens),
            };
        }
    }
    if header.is_none() && surface_tokens == 0 {
        return BaselineSelection {
            baseline: TokenMeasurementBaseline::None { tokens: 0 },
            surface_delta_tokens: 0,
        };
    }
    BaselineSelection {
        baseline: TokenMeasurementBaseline::Estimated {
            tokens: estimate_tools_tokens(header).saturating_add(surface_tokens),
        },
        surface_delta_tokens: 0,
    }
}

/// `totalTokens = max(0, baseline.tokens + surfaceDeltaTokens)`（有符号加法，结果非负）。
pub fn total_tokens(baseline_tokens: u64, surface_delta_tokens: i64) -> u64 {
    let total = i128::from(baseline_tokens) + i128::from(surface_delta_tokens);
    u64::try_from(total.max(0)).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::{signed_delta, total_tokens};

    /// `totalTokens` 的 `max(0, ...)` 夹取：负和落到 0，非负和照给。
    #[test]
    fn total_tokens_clamps_negative_sum_to_zero() {
        assert_eq!(total_tokens(10, -25), 0);
        assert_eq!(total_tokens(0, -1), 0);
        assert_eq!(total_tokens(10, -3), 7);
        assert_eq!(total_tokens(5, 2), 7);
        assert_eq!(total_tokens(12, 0), 12);
    }

    /// 有符号价的差两个方向都成立（表面缩小时是负差）。
    #[test]
    fn signed_delta_covers_both_directions() {
        assert_eq!(signed_delta(10, 4), 6);
        assert_eq!(signed_delta(4, 10), -6);
        assert_eq!(signed_delta(3, 3), 0);
    }
}
