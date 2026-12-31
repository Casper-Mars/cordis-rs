//! `agent_loop` 的值层（方案 v1.3 §4.1 / §5.1 / §6.4 / §6.13）：inbox 的落盘载荷与状态值、控制相位、
//! step 提案，以及取消原因在 `turn/end` 上的那一面。
//!
//! | 值 | 出处 | 说明 |
//! |---|---|---|
//! | [`InboxSplice`] | §5.1 | 落盘事件 `agent/inbox/spliced` 的载荷：**命令面归一化**与**落盘严格读回**两套口径分开写 |
//! | [`InboxOutcome`] | §5.1 | 只有 `canceled`（丢弃删除）；没有 outcome 的删除 = 认领 |
//! | [`InboxState`] / [`InboxQueues`] / [`InboxClaim`] | §5.3 | `inbox` 投影（v3）的状态；wire 视图只有两个队列 |
//! | [`Phase`] | §6.13 | 相位三元（idle / maintenance / running）；`status` 由它派生 |
//! | [`PreparedStep`] | §6.7 | 一步的提案（T3 在其上加装配 / 选择 / 工具声明） |
//! | [`cancel_reason_of`] / [`aborted_turn_end_reason`] | §5.4 / §7.3 | `AgentCancelCause` 的两个落点（令牌的 `CancelReason`、`turn/end` 的 `aborted`） |
//!
//! **两套口径分开写**（§5.1，写错就会把「调用方给的负数起点」当成落盘非法）：
//!
//! 1. **命令面归一化**（写之前，[`InboxSplice::normalized`]）：`start` 负数 ⇒ `max(len + start, 0)`、
//!    正数 ⇒ `min(start, len)`；`delete_count` 夹到 `[0, len - start]`；归一化后的值才落盘。
//! 2. **落盘严格读回**（读日志 / 投影 fold，[`InboxSplice::from_json`]）：`start` / `removedCount`
//!    必须非负整数、`inserted` 每条是合法消息（带 `id`）、`outcome` 只能是 `canceled`；
//!    坐标上界（`start + removed <= len`）与「两队列合计不重复 `MessageId`」由 fold 对着队列长度判
//!    （[`crate::agent_loop::inbox::apply_inbox`]）。任一非法 ⇒ 拒并报
//!    `invalid persisted inbox splice at session seq N`。
//!
//! **字段名（落盘）照 `e018ed8`**：`target` / `start` / `removedCount` / `inserted` / `outcome`；
//! Rust 侧的值层字段名是 `removed_count`（§5.1 的写法，两个面同一个字段），`0` 时**缺省**。
//!
//! **值是纯数据、不查服务**（§4.1 末）：本文件不 `use` `Session` / `Context` / 任何服务类型。

use std::fmt;

use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::agent::values::{AgentCancelCause, AgentStatus, InboxTarget};
use crate::cancel::CancelReason;
use crate::error::{DshError, ErrorCode};
use crate::session::{SessionSeq, TurnEndReason};
use crate::values::UserMessage;

/// `agent/inbox/spliced` 的 `outcome` 取值（§5.1）：只有「丢弃删除」一种。
///
/// 没有 `outcome` 的删除 = **认领**（进 `claim.pending`）；`outcome: canceled` 的删除 = **丢弃**
/// （从 `claim.pending` / `claim.interrupted` 里按 id 划掉）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InboxOutcome {
    /// 这批被删的消息是**丢弃**（`append` / `prepend` / `replace` / `remove` / `clear` 的删除）。
    Canceled,
}

impl InboxOutcome {
    /// 落盘字符串（`canceled`）。
    pub const fn as_str(self) -> &'static str {
        match self {
            InboxOutcome::Canceled => "canceled",
        }
    }
}

impl fmt::Display for InboxOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 落盘事件 `agent/inbox/spliced` 的载荷（§5.1；上游 `SessionEventMap['agent/inbox/spliced']`）。
///
/// **归一化后的**值才会落盘：`start` 夹在 `[0, len]`、`removed_count` 夹在 `[0, len - start]` 且
/// `0` 时缺省（[`InboxSplice::normalized`]）；读回时按严格口径校验（[`InboxSplice::from_json`]）。
///
/// 语义（上游）：
///
/// - `inserted` 在解析后的位置插入；被删的那批（按序）是 `removed`；
/// - 没有 `outcome` 的删除 = 认领（进 `claim.pending`）；`outcome = canceled` 的删除 = 丢弃
///   （从 `claim.pending` / `claim.interrupted` 里按 id 划掉，`inserted` 里的 id 不算被丢）。
#[derive(Debug, Clone, PartialEq)]
pub struct InboxSplice {
    /// 被改的是哪个队列（`next-turn` / `next-step`）。
    pub target: InboxTarget,
    /// 归一化后的起点（`[0, len]`）。
    pub start: u32,
    /// 删了多少条；**`0` 时缺省**（`None` 与 `Some(0)` 都序列化成缺省）。
    pub removed_count: Option<u32>,
    /// 在解析后位置插入的消息。
    pub inserted: Vec<UserMessage>,
    /// 只在「丢弃删除」时出现（`Some(Canceled)`）；认领 / 纯插入是 `None`。
    pub outcome: Option<InboxOutcome>,
}

impl InboxSplice {
    /// 命令面归一化（§5.1 ①）：把调用方的 `start` / `delete_count` 归一到长度 `len` 的队列上。
    ///
    /// `start` 负数 ⇒ `max(len + start, 0)`、正数 ⇒ `min(start, len)`；`delete_count`（`u32`，天然非负）
    /// 夹到 `[0, len - start]`。`outcome` 只在真的删了东西时保留（`removed == 0` ⇒ `None`）。
    ///
    /// 回 `None` 当且仅当**没有可做**（`removed == 0 && inserted` 空）：调用方据此**不落日志**、
    /// 不发通知（§6.4）。
    #[must_use]
    pub fn normalized(
        target: InboxTarget,
        len: usize,
        start: i64,
        delete_count: u32,
        inserted: Vec<UserMessage>,
        outcome: Option<InboxOutcome>,
    ) -> Option<InboxSplice> {
        let len_i = i64::try_from(len).unwrap_or(i64::MAX);
        let actual_start = if start < 0 {
            (len_i + start).max(0)
        } else {
            start.min(len_i)
        };
        let actual_start = usize::try_from(actual_start).unwrap_or(len).min(len);
        let delete_count = usize::try_from(delete_count).unwrap_or(usize::MAX);
        let actual_delete = delete_count.min(len - actual_start);
        if actual_delete == 0 && inserted.is_empty() {
            return None;
        }
        let removed_count = if actual_delete == 0 {
            None
        } else {
            Some(u32::try_from(actual_delete).unwrap_or(u32::MAX))
        };
        Some(InboxSplice {
            target,
            start: u32::try_from(actual_start).unwrap_or(u32::MAX),
            removed_count,
            inserted,
            outcome: if actual_delete > 0 { outcome } else { None },
        })
    }

    /// 删了多少条（`removed_count` 的缺省读法：`None` ⇒ `0`）。
    #[must_use]
    pub const fn removed(&self) -> u32 {
        match self.removed_count {
            Some(count) => count,
            None => 0,
        }
    }

    /// 落盘 JSON 形状（`e018ed8` 的字段名）：`removedCount` 与 `outcome` 缺省即不出现，
    /// `inserted` 恒出现。
    #[must_use]
    pub fn to_json(&self) -> JsonValue {
        let mut object = JsonMap::new();
        object.insert(
            "target".to_string(),
            JsonValue::String(self.target.as_str().to_string()),
        );
        object.insert("start".to_string(), JsonValue::from(self.start));
        if let Some(count) = self.removed_count.filter(|count| *count > 0) {
            object.insert("removedCount".to_string(), JsonValue::from(count));
        }
        let inserted: Vec<JsonValue> = self
            .inserted
            .iter()
            .map(|message| serde_json::to_value(message).unwrap_or(JsonValue::Null))
            .collect();
        object.insert("inserted".to_string(), JsonValue::Array(inserted));
        if let Some(outcome) = self.outcome {
            object.insert(
                "outcome".to_string(),
                JsonValue::String(outcome.as_str().to_string()),
            );
        }
        JsonValue::Object(object)
    }

    /// 落盘严格读回（§5.1 ②）：只解析**形状**（目标合法、整数非负、`inserted` 每条是带 `id` 的
    /// 消息、`outcome` 只能是 `canceled`）。
    ///
    /// 坐标上界（`start + removed <= len`）与「两队列合计不重复 `MessageId`」要对着队列长度判，
    /// 由 fold（[`crate::agent_loop::inbox::apply_inbox`]）用同一个错误文本拒。
    ///
    /// # Errors
    ///
    /// `session.event_envelope`：文本 `invalid persisted inbox splice at session seq {seq}`，
    /// 内层原因在 `context` 里。
    pub fn from_json(seq: SessionSeq, data: &JsonValue) -> Result<InboxSplice, DshError> {
        parse_splice(data).map_err(|cause| invalid_persisted_splice(seq, &cause))
    }
}

/// 落盘 splice 的非法形态（§5.1 ② / §5.5）：`invalid persisted inbox splice at session seq N`。
///
/// 内层原因进 `context`（与上游 `new Error(..., { cause })` 同形）。
pub(crate) fn invalid_persisted_splice(seq: SessionSeq, cause: &dyn fmt::Display) -> DshError {
    DshError::new(
        ErrorCode::EventEnvelope,
        format!("invalid persisted inbox splice at session seq {seq}"),
    )
    .with_context(DshError::new(ErrorCode::EventEnvelope, cause.to_string()))
}

fn shape_error(message: impl Into<String>) -> DshError {
    DshError::new(ErrorCode::EventEnvelope, message.into())
}

fn non_negative_u32(value: Option<&JsonValue>, field: &str) -> Result<u32, DshError> {
    let Some(value) = value else {
        return Err(shape_error(format!(
            "inbox splice field \"{field}\" is required"
        )));
    };
    let Some(raw) = value.as_u64() else {
        return Err(shape_error(format!(
            "inbox splice field \"{field}\" must be a non-negative integer, got {value}"
        )));
    };
    u32::try_from(raw).map_err(|_| {
        shape_error(format!(
            "inbox splice field \"{field}\" is out of range, got {raw}"
        ))
    })
}

fn parse_splice(data: &JsonValue) -> Result<InboxSplice, DshError> {
    let Some(object) = data.as_object() else {
        return Err(shape_error(format!(
            "inbox splice payload must be an object, got {data}"
        )));
    };
    let target = match object.get("target").and_then(JsonValue::as_str) {
        Some("next-turn") => InboxTarget::NextTurn,
        Some("next-step") => InboxTarget::NextStep,
        other => {
            return Err(shape_error(format!(
            "inbox splice field \"target\" must be \"next-turn\" or \"next-step\", got {other:?}"
        )))
        }
    };
    let start = non_negative_u32(object.get("start"), "start")?;
    let removed_count = match object.get("removedCount") {
        None => None,
        Some(value) => Some(non_negative_u32(Some(value), "removedCount")?),
    };
    let Some(inserted_raw) = object.get("inserted") else {
        return Err(shape_error("inbox splice field \"inserted\" is required"));
    };
    let Some(entries) = inserted_raw.as_array() else {
        return Err(shape_error(format!(
            "inbox splice field \"inserted\" must be an array, got {inserted_raw}"
        )));
    };
    let mut inserted = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        if entry.get("id").and_then(JsonValue::as_str).is_none() {
            return Err(shape_error(format!(
                "inbox splice inserted[{index}] must be an object with a string \"id\", got {entry}"
            )));
        }
        let message: UserMessage = serde_json::from_value(entry.clone()).map_err(|err| {
            shape_error(format!(
                "inbox splice inserted[{index}] is not a valid message: {err}"
            ))
        })?;
        inserted.push(message);
    }
    let outcome = match object.get("outcome") {
        None => None,
        Some(JsonValue::String(kind)) if kind == "canceled" => Some(InboxOutcome::Canceled),
        Some(other) => {
            return Err(shape_error(format!(
                "inbox splice field \"outcome\" must be \"canceled\" when present, got {other}"
            )))
        }
    };
    Ok(InboxSplice {
        target,
        start,
        removed_count: removed_count.filter(|count| *count > 0),
        inserted,
        outcome,
    })
}

/// 两个待认领队列（`next-turn` / `next-step`）：**wire 视图就是它**（§5.3 / D-P1-06-07）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InboxQueues {
    /// 等下一个 turn 边界的输入（`followup` / `wake` 落这里）。
    pub next_turn: Vec<UserMessage>,
    /// 等下一步的输入（`steer` / `inject` 落这里）。
    pub next_step: Vec<UserMessage>,
}

impl InboxQueues {
    /// 一个队列的只读切片。
    #[must_use]
    pub fn get(&self, target: InboxTarget) -> &[UserMessage] {
        match target {
            InboxTarget::NextTurn => &self.next_turn,
            InboxTarget::NextStep => &self.next_step,
        }
    }

    /// 一个队列的长度。
    #[must_use]
    pub fn len_of(&self, target: InboxTarget) -> usize {
        self.get(target).len()
    }

    /// wire 视图的 JSON 形状：**只有两个队列**（`{ "next-turn": [...], "next-step": [...] }`）。
    #[must_use]
    pub fn to_json(&self) -> JsonValue {
        let messages = |queue: &[UserMessage]| -> Vec<JsonValue> {
            queue
                .iter()
                .map(|message| serde_json::to_value(message).unwrap_or(JsonValue::Null))
                .collect()
        };
        let mut object = JsonMap::new();
        object.insert(
            "next-turn".to_string(),
            JsonValue::Array(messages(&self.next_turn)),
        );
        object.insert(
            "next-step".to_string(),
            JsonValue::Array(messages(&self.next_step)),
        );
        JsonValue::Object(object)
    }
}

/// 还没开步的认领句柄（`claim`）：当前这一批 + 被中断的 turn 留下的那一批（§5.3 / §7.6）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InboxClaim {
    /// 当前这一批还没开步的认领（`step/start` 清空；turn 在 `step/start` 之前结束时归还）。
    pub pending: Vec<UserMessage>,
    /// 被中断的 turn 留下的认领（`turn/end{interrupted}` 把 `pending` 移进来；resume 时归还）。
    pub interrupted: Vec<UserMessage>,
}

/// `inbox` 投影（v3）的状态值（§5.3）：`{queues, claim}`。
///
/// `queues` 是 wire 视图（[`crate::agent_loop::inbox::inbox_wire_view`] 只给它）；`claim` 是宿主检查点用的。
/// 初始状态：`{queues:{next-turn:[],next-step:[]}, claim:{pending:[],interrupted:[]}}`。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InboxState {
    /// 两个待认领队列（wire 视图）。
    pub queues: InboxQueues,
    /// 还没开步的认领句柄。
    pub claim: InboxClaim,
}

impl InboxState {
    /// 初始状态（§5.3）。
    #[must_use]
    pub fn initial() -> InboxState {
        InboxState::default()
    }
}

/// 控制相位（§6.13，上游 `Phase` 三元）：`status` 由它派生（`maintenance` 期报 `idle`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// 没有活动在跑；`last_turn` 是上一个 turn 的轮次号（还没跑过是 0）。
    Idle {
        /// 上一个 turn 的轮次号。
        last_turn: u64,
    },
    /// 维护任务在跑（`status` 仍报 `idle`）；`last_turn` 同 `Idle`。
    Maintenance {
        /// 上一个 turn 的轮次号。
        last_turn: u64,
    },
    /// 一个驱动活动在跑（`status` 报 `running`）。
    Running {
        /// 正在跑的轮次号。
        turn: u64,
        /// 正在跑的步号。
        step: u64,
    },
}

impl Phase {
    /// 对外生命周期状态（§5.4 / I11）：只有 `running` 相位才报 `running`。
    #[must_use]
    pub const fn status(self) -> AgentStatus {
        match self {
            Phase::Running { .. } => AgentStatus::Running,
            Phase::Idle { .. } | Phase::Maintenance { .. } => AgentStatus::Idle,
        }
    }

    /// 是不是真空闲（`idle` 相位；维护期不算）。
    #[must_use]
    pub const fn is_idle(self) -> bool {
        matches!(self, Phase::Idle { .. })
    }

    /// 上一个 turn 的轮次号（`Running` 时就是当前轮次号）。
    #[must_use]
    pub const fn last_turn(self) -> u64 {
        match self {
            Phase::Idle { last_turn } | Phase::Maintenance { last_turn } => last_turn,
            Phase::Running { turn, .. } => turn,
        }
    }
}

/// 一步的提案（§6.7 的 pre-step 产物）：这一步要有哪些消息 + 是否开新的请求系列。
///
/// **本卡只落值形态**：真 driver 的 pre-step 瀑布、装配面、模型选择与工具声明（`Assembly` /
/// `ModelSelection` / `ToolStep`）归 T3；届时在 `enter` 分支上加字段，本类型的两个字段语义不变。
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedStep {
    /// 这一步属于哪个 turn。
    pub turn: u64,
    /// 步号（turn 内从 1 开始）。
    pub step: u64,
    /// 这一步带上模型面的用户消息（`claim` 的 + pre-step 瀑布改写的 + runtime-context 快照）。
    pub messages: Vec<UserMessage>,
    /// 是否开一个新的请求系列（只有 `true` 才写 `startsSeries`）。
    pub starts_request_series: bool,
}

/// `AgentCancelCause` 落到取消令牌上的理由（§5.4 / §6.10）。
///
/// **两份面，别混**：`turn/end.reason` 的权威来源是活动里记着的那个 `AgentCancelCause`
/// （[`aborted_turn_end_reason`]），令牌上的 `CancelReason` 只服务 `CancelToken::check` 的
/// `session.cancelled` 文本 —— P1-02 的 `CancelReason` 没有 `parent` / `hook` 两臂，这里按最接近的
/// 语义映射（`Disposed` 直传，其余文本进 `Other`），**不**从它反推 cause。
#[must_use]
pub fn cancel_reason_of(cause: &AgentCancelCause) -> CancelReason {
    match cause {
        AgentCancelCause::User => CancelReason::Caller,
        AgentCancelCause::Parent => CancelReason::Other("parent".to_string()),
        AgentCancelCause::Disposed => CancelReason::Disposed,
        AgentCancelCause::Hook { reason } => CancelReason::Other(reason.clone()),
    }
}

/// `turn/end` 的 `aborted` 原因（§5.4 / §7.3）：**只抄** `AgentCancelCause` 的几个字段
/// （`{kind}` 或 `{kind:"hook", reason}`），不带运行期字段。
///
/// **不 panic**（本模块的姿态），但**也不静默降级**：`TurnEndReason::new` 唯一的失败条件是 `kind`
/// 为空，而这里给的是常量 `"aborted"` —— 那条 `Err` 路在**不变量成立时不可达**。真被走到只能意味着
/// 这个不变量被打破（有人改坏了 kind 的构造），所以那条路留一条可诊断痕迹：
///
/// - 调试构建 / 测试：`debug_assert!` 当场失败（归因到「被取消的 turn 被记成 completed」）；
/// - release 构建：退回 `TurnEndReason::completed()`，不 panic、不改 `turn/end` 恒写的形状。
#[must_use]
pub fn aborted_turn_end_reason(cause: &AgentCancelCause) -> TurnEndReason {
    let mut fields = JsonMap::new();
    fields.insert("reason".to_string(), cause.to_json());
    match TurnEndReason::new("aborted", fields) {
        Ok(reason) => reason,
        Err(err) => {
            debug_assert!(
                false,
                "aborted turn/end reason is unreachable (kind is the constant \"aborted\"): {err}"
            );
            TurnEndReason::completed()
        }
    }
}
