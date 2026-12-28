//! 可重放计量（P1-03 方案 §5.5 / §6.6 / §7.6；账本 P103-B34–B37）：固定启发式、measurement 单位、
//! 表面折价与 `TokenMeter` 服务。
//!
//! 对应上游 `@deepseek-ai/dsh-token-meter` 的**只做 `measure` 那一面**（D-P1-03-15）：一个文件一个职责：
//!
//! - [`estimate`]：固定启发式（`CHARS_PER_TOKEN` / `BLOCK_OVERHEAD` / `ROLE_OVERHEAD`、内容块 / 消息 /
//!   system / 工具 schema 的计价）；纯函数，可单独断言；
//! - [`measurement_projection`]：`tokenMeasurement` 投影单位（`stateVersion 2`；`headerSeq` / `stepStart` /
//!   `anchor` / `invalidSeq`）；只给定义与纯转移，注册在插件里；
//! - [`surface_fold`]：表面折价（`append` / `replace` 的计划与提交、节点计价）；
//! - [`baseline`]：基线三分支（`none` / `estimated` / `usage`）与 `totalTokens = max(0, baseline + delta)`；
//! - `replay_cache`（crate 内）：每会话一份可重建的位置价格缓存（追到日志尾部、与投影不一致就丢弃重算）；
//! - 本文件：服务面 [`TokenMeter`]（`measure` / `estimate_message`）、值类型与插件 [`TokenMeterPlugin`]。
//!
//! **确定性**（AC4 / §8 不变式 7）：`measure` 是 `(日志前缀, request_header)` 的纯函数，不读时钟 / 随机 /
//! 环境；容器内部只有可重建的缓存（同一日志重复调用 / 新实例 / 重开会话逐字段相等）。
//!
//! **不做**（D-P1-03-15，批次 2）：`tokenUsage` / `contextPressure` / 上下文分项 / turn-usage / 路由定价
//! （含图片的请求价与文件投影）。节点表只留 `{ seq, tokens }`（不带上游的 `heuristicTokens` —— 那条是
//! 影价协议的输入，分项投影不做，记账本 §10 例外，交 T9）。
//!
//! **错误码**（§6.8）：不新增 `session.*` 码。`measure` 读日志失败原样上抛 `session.*`；measurement 单位在
//! 边界不合（`step/start` 在上一步结束前又来一个、`step/end` / `assistant/message` 没有匹配的
//! `step/start`）或 `assistant/message` 的流装不出块时回 `session.log_corrupt`（与 `llm_retry` 对坏载荷的
//! 码同口径）；`apply` 捕错并记首个失败位置 `invalidSeq`，`measure` 在该位置重算并报**同一个错**（不换码）。
//!
//! **服务形状**：`TOKEN_METER = ServiceKey("tokenMeter")`，服务值 `Rc<TokenMeter>`；`measure(&self,
//! session: &Rc<Session>, request_header: Option<&EpochHeader>)` 与 `estimate_message(&self, message:
//! &Message)` 照 §6.6 草图（`Rc<Session>` 与 `Option<&EpochHeader>` 是仓内 `dsh-core` 服务的既有写法）。

pub mod baseline;
pub mod estimate;
pub mod measurement_projection;
pub(crate) mod replay_cache;
pub mod surface_fold;

use std::fmt;
use std::rc::Rc;

use cordis_core::{Context, CordisError, LocalBoxFuture, Plugin, ServiceKey};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::DshError;
use crate::session::{SessionLogOffset, SessionSeq};
use crate::session_projection::{ProjectionHandle, SESSION_PROJECTIONS};
use crate::session_store::Session;
use crate::values::{EpochHeader, Message, TokenUsage};

use baseline::{select_baseline, total_tokens, AnchorInputs};
use estimate::estimate_message;
use measurement_projection::{
    measurement_projection_definition, MeasurementState, TOKEN_MEASUREMENT_PROJECTION_KEY,
};
use replay_cache::{cached_header, ReplayCache};
use surface_fold::{price_surface, surface_tokens};

/// 服务键：`tokenMeter`（方案 §6.6）。
pub const TOKEN_METER: ServiceKey<TokenMeter> = ServiceKey::new("tokenMeter");

/// 两个非负价的差落到 `i64` 上（`current - anchor`；表面缩小时为负）。
pub(crate) fn signed_delta(current: u64, anchor: u64) -> i64 {
    if current >= anchor {
        i64::try_from(current - anchor).unwrap_or(i64::MAX)
    } else {
        -i64::try_from(anchor - current).unwrap_or(i64::MAX)
    }
}

/// 当前表面上的一个计价节点（`{ seq, tokens }`）。
///
/// 上游的节点还带 `heuristicTokens`（影价协议用）：分项投影不做（D-P1-03-15），所以本期只带一个价；
/// 差异记账本 §10 例外（交 T9）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenSurfaceNode {
    /// 表面事件的持久 seq。
    pub seq: SessionSeq,
    /// 该节点派生消息的请求压力 token（本期 = 固定启发式价）。
    pub tokens: u64,
}

/// 当前请求压力的基线（`TokenMeasurementBaseline`）：`none` / `estimated` / `usage` 三分支。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum TokenMeasurementBaseline {
    /// 没有锚点、没有 header 且表面为空：`{ kind: "none", tokens: 0 }`。
    None {
        /// 恒为 0。
        tokens: u64,
    },
    /// 启发式估算（含工具的 schema 价）：`{ kind: "estimated", tokens }`。
    Estimated {
        /// 估价值（`estimate_tools_tokens + 锚点价` 或 `estimate_tools_tokens + 表面价`）。
        tokens: u64,
    },
    /// 复用的 provider usage：`{ kind: "usage", tokens, usage }`。
    Usage {
        /// 互不相交的 usage 桶之和。
        tokens: u64,
        /// 适配器报的那份 token 计数（原样保留）。
        usage: TokenUsage,
    },
}

impl TokenMeasurementBaseline {
    /// 基线的 token 数（`none` 恒 0）。
    pub const fn tokens(&self) -> u64 {
        match self {
            TokenMeasurementBaseline::None { tokens }
            | TokenMeasurementBaseline::Estimated { tokens }
            | TokenMeasurementBaseline::Usage { tokens, .. } => *tokens,
        }
    }

    /// 基线的 kind 标签（`none` / `estimated` / `usage`）。
    pub const fn kind(&self) -> &'static str {
        match self {
            TokenMeasurementBaseline::None { .. } => "none",
            TokenMeasurementBaseline::Estimated { .. } => "estimated",
            TokenMeasurementBaseline::Usage { .. } => "usage",
        }
    }
}

/// 一次读数：某个已消费日志位置上的请求压力与表面快照（照 `token-meter/src/types.ts`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenMeasurement {
    /// 已消费的持久事件数（= 下一条未读事件的 seq）。
    pub log_revision: SessionLogOffset,
    /// 这次读数用的基线（provider usage 或启发式锚点）。
    pub baseline: TokenMeasurementBaseline,
    /// 当前表面相对基线锚点的有符号重新定价。
    pub surface_delta_tokens: i64,
    /// 非负的当前请求与响应压力（`max(0, baseline.tokens + surfaceDeltaTokens)`）。
    pub total_tokens: u64,
    /// 当前表面上全部节点的价之和（= `nodes` 的 `tokens` 之和）。
    pub surface_tokens: u64,
    /// 当前表面节点（按位置从头到尾）。
    pub nodes: Vec<TokenSurfaceNode>,
}

/// `tokenMeter` 服务：一个服务级的固定估算器 + 每会话一份可重建的位置价格缓存（方案 §6.6）。
///
/// 由 [`TokenMeterPlugin`] 提供；`measurement` 单位的注册句柄由本服务持有（注册挂插件 fiber 的 effect）。
pub struct TokenMeter {
    cache: ReplayCache,
    handle: ProjectionHandle<MeasurementState>,
}

impl fmt::Debug for TokenMeter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenMeter")
            .field("cache", &self.cache)
            .field("unit", &TOKEN_MEASUREMENT_PROJECTION_KEY)
            .finish()
    }
}

impl TokenMeter {
    fn new(handle: ProjectionHandle<MeasurementState>) -> Self {
        Self {
            cache: ReplayCache::new(),
            handle,
        }
    }

    /// 量一次当前请求压力与表面（方案 §6.6 / §7.6）：把可重建的价格缓存追到日志尾部、折出表面与
    /// 锚点、按三分支选基线、组装 [`TokenMeasurement`]。
    ///
    /// `request_header` 给了就**替换**最新日志里的 envelope：**工具 schema 价**（`estimate_tools_tokens`）
    /// 与**基线分支**（锚点 header 与它的比较）用它；节点价由节点自己的派生消息定、与 envelope 无关，
    /// 节点集合永远是当前会话表面。每次调用把节点克隆一份（O(表面)）；锚点前的表面只求和、不构造节点表。
    ///
    /// 结果只由 `(日志前缀, request_header)` 决定：不读时钟 / 随机 / 环境；重复调用、新实例、重开会话
    /// 逐字段相等（AC4）。
    ///
    /// # Errors
    ///
    /// `session.*`：读日志 / 读投影状态失败原样上抛；measurement 单位在首个失败位置重算出来的原错
    /// （`session.log_corrupt`，消息点名事件类型、seq 与原因）。
    pub fn measure(
        &self,
        session: &Rc<Session>,
        request_header: Option<&EpochHeader>,
    ) -> Result<TokenMeasurement, DshError> {
        let outcome = self.cache.sync(session, &self.handle)?;
        let prices = &outcome.prices;
        let header = match request_header {
            Some(header) => Some(header.canonical()),
            None => cached_header(prices, outcome.measurement.header_seq),
        };
        let surface = price_surface(&prices.surface);
        let anchor_surface_tokens = surface_tokens(&prices.anchor_nodes);
        let anchor = outcome
            .measurement
            .anchor
            .as_ref()
            .map(|anchor| AnchorInputs {
                cached_header: cached_header(prices, anchor.header_seq),
                assistant_tokens: anchor.assistant_tokens,
                usage: anchor.usage.as_ref(),
            });
        let selection = select_baseline(
            anchor.as_ref(),
            anchor_surface_tokens,
            header.as_ref(),
            surface.surface_tokens,
        );
        let total = total_tokens(selection.baseline.tokens(), selection.surface_delta_tokens);
        Ok(TokenMeasurement {
            log_revision: prices.consumed_events,
            baseline: selection.baseline,
            surface_delta_tokens: selection.surface_delta_tokens,
            total_tokens: total,
            surface_tokens: surface.surface_tokens,
            nodes: surface.nodes,
        })
    }

    /// 给一条模型可见消息估个价（服务面的 [`estimate::estimate_message`]）。
    pub fn estimate_message(&self, message: &Message) -> u64 {
        estimate_message(message)
    }
}

/// `token-meter` 插件：在 `ctx.effect` 里注册 `tokenMeasurement` 一个单位，并提供 `ctx.tokenMeter`。
///
/// 装载顺序：先 `session-data`，再 `session-projection`（提供 `sessionProjections`），再本插件；
/// 本插件**不**往 `session_projection` 注册表里硬编码任何内置定义（零内置定义的口径不破：注册发生在
/// 这里）。卸载时服务与那份注册一起释放（`tokenMeasurement` 转已卸载）。
#[derive(Debug, Clone, Copy, Default)]
pub struct TokenMeterPlugin;

impl Plugin for TokenMeterPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        "token-meter"
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let registry = ctx.get(&SESSION_PROJECTIONS).ok_or_else(|| {
                CordisError::new(
                    cordis_core::ErrorCode::PluginInvalid,
                    "token-meter requires the \"sessionProjections\" service: load the session-data and session-projection plugins before the token-meter plugin",
                )
            })?;
            let handle = registry
                .register(&ctx, measurement_projection_definition())
                .map_err(|err| {
                    CordisError::new(cordis_core::ErrorCode::PluginInvalid, err.to_string())
                })?;
            ctx.provide(TOKEN_METER, Rc::new(TokenMeter::new(handle)))?;
            Ok(())
        })
    }
}
