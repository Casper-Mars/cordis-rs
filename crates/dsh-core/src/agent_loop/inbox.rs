//! `inbox` 投影与命令面（方案 v1.3 §5.1 / §5.3 / §6.4 / §7.6；上游 `e018ed8` 的 `agent-loop/src/inbox.ts`）。
//!
//! | 件 | 内容 |
//! |---|---|
//! | [`apply_inbox`] | `inbox` 投影（v3）的纯 fold：四个分支（`agent/inbox/spliced` / `step/start` / `turn/end` / `session/end-seed`） |
//! | [`inbox_projection`] | 键 `inbox` / `stateVersion 3` 的投影定义（**注册归驱动层硬化模块**，方案 §4.6；本模块不注册） |
//! | [`inbox_wire_view`] / [`fold_inbox`] | wire 视图（**只给两个队列**，D-P1-06-07）与整份日志的 fold |
//! | [`LoopInbox`] | 命令面（实现契约层的 [`AgentInbox`]）：`next_turn` / `next_step` / `has_pending` / `append` / `prepend` / `replace` / `remove` / `splice` / `clear` / `claim` / `return_claims` / `restore_interrupted` |
//!
//! **四条写死（§5.1 / §6.4）**：
//!
//! 1. 每次变更**恰一条归一化**的 `agent/inbox/spliced`；`removed == 0 && inserted` 空 ⇒ **不落日志**
//!    （`append` / `prepend` / `replace` / `remove` 回 `false`）；
//! 2. `clear` 先清 `next-step` 再清 `next-turn`；
//! 3. `append/prepend/replace/remove/clear` 的删除带 `outcome: canceled` 并发 `agent/inbox/discarded`；
//!    `claim` 的删除**不带** `outcome`（认领）并发 `agent/inbox/claimed`；每次插入发
//!    `agent/inbox/inserted` —— 三个 live 通知走 T1 的 [`AgentEventChain`]（`emit` 模式，吞错）；
//! 4. 两个队列合计的 `MessageId` **不重复**：命令面重复即拒（不落日志、不发通知、回假），
//!    落盘 fold 读到重复按「非法持久化的 splice」拒。
//! 5. `replace` / `remove` **按两个队列合计按 id 找**（先 `next-turn` 再 `next-step`，与上游
//!    `ReactLoopInbox.locate` 同口径；T1 的 trait 文档只写了 `next-turn` —— **待方案 errata**，
//!    已交 Leader 回写 §6.4；本卡不改 `agent/**`）。
//! 6. `LoopInbox` 的命令面**只在 `impl AgentInbox` 里实现一份**（inherent 只留私有辅助）：调用方
//!    `use AgentInbox` 即可，语义唯一不两份。
//!
//! **`AgentSpawner` 契约（本 crate 侧补写，`agent/**` 不改）**：`spawn_local` **接受即返回 `Ok(())`**，
//! **不得在 `spawn_local` 里内联 poll 提交的任务** —— `LoopControl::wake_driver` 在提交返回后再复核相位
//! 并记 `agent/status`（见 [`crate::agent_loop::wake`]）；内联 poll 会让「起活动 / 收敛 / 状态翻转」
//! 交错，状态位就不可信。宿主的真实执行器（`RuntimeHandle::spawn_local`）天然满足；手控测试夹具
//! （`tests/support/agent_spawner.rs`）也是入队不跑。
//!
//! **命令面与落盘是两套口径**（§5.1）：命令面在写之前把 `start` / `delete_count` 归一到队列长度上
//! （[`InboxSplice::normalized`]），落盘读回按严格口径判（[`InboxSplice::from_json`] + 本文件的
//! 坐标上界 / 重复 id 检查），非法即 `invalid persisted inbox splice at session seq N`。
//!
//! **通知不用强引用 Agent**：`LoopInbox` 只按 `Weak<dyn AgentFace>` 认它所属的 Agent
//! （[`LoopInbox::attach_agent`] 挂上）—— 否则「Agent → inbox → AgentEvents → Agent」会成 `Rc` 环，
//! 拆解后整条链都放不掉（同形先例：T1 `detach_entry` 的断环）。

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::fmt;
use std::rc::{Rc, Weak};

use serde_json::json;
use serde_json::Value as JsonValue;

use crate::agent::events::{AgentEventChain, AgentInboxEvent, InboxEvent};
use crate::agent::face::{Agent, AgentFace};
use crate::agent::values::{AgentInbox, InboxTarget};
use crate::error::{DshError, ErrorCode};
use crate::scope::{scope_of, ScopeKey};
use crate::session::{
    CoreEvent, EventInput, EventPayload, SessionEvent, SessionHeader, SessionLogOffset,
};
use crate::session_projection::ProjectionDefinition;
use crate::session_store::Session;
use crate::values::{MessageId, UserMessage};

use crate::agent_loop::values::{
    invalid_persisted_splice, InboxClaim, InboxOutcome, InboxQueues, InboxSplice, InboxState,
};

/// `inbox` 投影键（§5.3 / D-P1-06-08）。
pub const INBOX_PROJECTION_KEY: &str = "inbox";
/// `inbox` 投影状态版本（§5.3 / D-P1-06-08）。
pub const INBOX_STATE_VERSION: u64 = 3;
/// 落盘事件名（词表已有，本单元只读写、不改词表）。
pub const INBOX_SPLICED_EVENT: &str = "agent/inbox/spliced";

/// 读一次 `inbox` 投影状态的端口（接线：`ProjectionHandle::state_of` 或 [`fold_inbox`]）。
pub type ReadInboxState = Rc<dyn Fn() -> Result<InboxState, DshError>>;

/// wire 视图（§5.3 / D-P1-06-07）：**只给两个队列** —— `claim` 是宿主检查点用的，不进 wire。
#[must_use]
pub fn inbox_wire_view(state: &InboxState) -> InboxQueues {
    state.queues.clone()
}

/// 按一条事件推进 `inbox` 状态（§5.3 的 fold；上游 `inboxProjectionDefinition.apply`）。
///
/// | 事件 | 状态变化 |
/// |---|---|
/// | `agent/inbox/spliced` | 严格读回 + 队列 splice + 认领 / 丢弃两义（见下） |
/// | `step/start` | `claim.pending` 清空（**非空才动**） |
/// | `turn/end` | **结算 claim**（上游 `e018ed8` `inbox.ts:109-111` 同口径）：两个 claim 都空时原样返回；否则 `pending = []`、`interrupted = reason.kind == "interrupted" ? pending : []`（**覆盖**，不是追加） |
/// | `session/end-seed{inherited:true}` | 两个 claim 都清（fork 不继承父 turn 的未开步认领） |
/// | 其它 | 原状态 |
///
/// **splice 的两义**（§5.1）：没有 `outcome` 的删除 = **认领**（`removed` 按序进 `claim.pending`）；
/// `outcome: canceled` 的删除 = **丢弃**（从 `claim.pending` / `claim.interrupted` 里按 id 划掉，
/// `inserted` 里的 id 不算被丢）。
///
/// # Errors
///
/// `session.event_envelope`：`invalid persisted inbox splice at session seq N`（载荷形状非法 /
/// 坐标越界 / 两队列合计出现重复 `MessageId`）。
pub fn apply_inbox(state: &InboxState, event: &SessionEvent) -> Result<InboxState, DshError> {
    match &event.payload {
        EventPayload::Opaque { type_name, data } if type_name == INBOX_SPLICED_EVENT => {
            fold_splice(state, event.seq, data)
        }
        EventPayload::Core(CoreEvent::StepStart(_)) => {
            if state.claim.pending.is_empty() {
                return Ok(state.clone());
            }
            Ok(InboxState {
                queues: state.queues.clone(),
                claim: InboxClaim {
                    pending: Vec::new(),
                    interrupted: state.claim.interrupted.clone(),
                },
            })
        }
        EventPayload::Core(CoreEvent::TurnEnd(end)) => {
            // `turn/end` **结算 claim**（上游 `e018ed8` 的 `inbox.ts:109-111` 同口径，**覆盖**不是追加）：
            //
            // - `pending` 交回发生在 `turn/end` 之前（上游 `returnClaims` 的约束 —— 驱动在落
            //   `turn/end` 之前先调 `return_claims()`），所以到这里只把 `pending` 结算掉；
            // - `interrupted` 只保留**本轮** interrupted 留下的那一批：`reason.kind == "interrupted"`
            //   时用 `pending` 覆盖，其余情况清空（不是「保留旧批」也不是「追加」）；
            // - 两个 claim 都空时原样返回（**不能**只判 `pending` 空 —— `pending` 空但 `interrupted`
            //   非空时，非 interrupted 的 `turn/end` 仍然要把它清掉，这也是上游的行为）。
            //
            // 交回那半走 resume 的 `restore_interrupted()`；fork 不继承那半走
            // `session/end-seed{inherited:true}`（§7.6）。
            if state.claim.pending.is_empty() && state.claim.interrupted.is_empty() {
                return Ok(state.clone());
            }
            let interrupted = if end.reason.kind() == "interrupted" {
                state.claim.pending.clone()
            } else {
                Vec::new()
            };
            Ok(InboxState {
                queues: state.queues.clone(),
                claim: InboxClaim {
                    pending: Vec::new(),
                    interrupted,
                },
            })
        }
        EventPayload::Core(CoreEvent::SessionEndSeed(seed)) => {
            let inherited = seed.inherited == Some(true);
            if !inherited || (state.claim.pending.is_empty() && state.claim.interrupted.is_empty())
            {
                return Ok(state.clone());
            }
            Ok(InboxState {
                queues: state.queues.clone(),
                claim: InboxClaim::default(),
            })
        }
        _ => Ok(state.clone()),
    }
}

fn fold_splice(
    state: &InboxState,
    seq: crate::session::SessionSeq,
    data: &JsonValue,
) -> Result<InboxState, DshError> {
    let splice = InboxSplice::from_json(seq, data)?;
    let len = state.queues.len_of(splice.target);
    let start = usize::try_from(splice.start).unwrap_or(usize::MAX);
    let removed_count = usize::try_from(splice.removed()).unwrap_or(usize::MAX);
    if start > len || start + removed_count > len {
        return Err(invalid_persisted_splice(
            seq,
            &format!(
                "splice coordinates out of range: target={}, start={start}, removedCount={removed_count}, len={len}",
                splice.target
            ),
        ));
    }
    let (queues, removed) = splice_queue(&state.queues, &splice, removed_count)
        .map_err(|cause| invalid_persisted_splice(seq, &cause))?;
    if removed.is_empty() {
        return Ok(InboxState {
            queues,
            claim: state.claim.clone(),
        });
    }
    let claim = &state.claim;
    match splice.outcome {
        // 没有 outcome 的删除 = 认领。
        None => {
            let mut pending = claim.pending.clone();
            pending.extend(removed);
            Ok(InboxState {
                queues,
                claim: InboxClaim {
                    pending,
                    interrupted: claim.interrupted.clone(),
                },
            })
        }
        // outcome = canceled 的删除 = 丢弃：按 id 划掉（inserted 里的 id 不算被丢）。
        Some(InboxOutcome::Canceled) => {
            let mut discarded: BTreeSet<MessageId> =
                removed.iter().map(|message| message.id.clone()).collect();
            for message in &splice.inserted {
                discarded.remove(&message.id);
            }
            let keep = |message: &UserMessage| !discarded.contains(&message.id);
            Ok(InboxState {
                queues,
                claim: InboxClaim {
                    pending: claim
                        .pending
                        .iter()
                        .filter(|message| keep(message))
                        .cloned()
                        .collect(),
                    interrupted: claim
                        .interrupted
                        .iter()
                        .filter(|message| keep(message))
                        .cloned()
                        .collect(),
                },
            })
        }
    }
}

/// 在 `queues` 上做一次 splice（**已归一化 / 已过坐标检查**）：回新队列与被删的那批（按序）。
///
/// 新队列的两个队列合计出现重复 `MessageId` ⇒ `session.message_shape`
/// （`message "<id>" is already pending`）：命令面据此拒，fold 据此包成
/// `invalid persisted inbox splice at session seq N`。
fn splice_queue(
    queues: &InboxQueues,
    splice: &InboxSplice,
    removed_count: usize,
) -> Result<(InboxQueues, Vec<UserMessage>), DshError> {
    let start = usize::try_from(splice.start).unwrap_or(usize::MAX);
    let queue = queues.get(splice.target);
    let end = start.saturating_add(removed_count);
    if start > queue.len() || end > queue.len() {
        return Err(DshError::new(
            ErrorCode::MessageShape,
            format!(
                "splice coordinates out of range: start={start}, removedCount={removed_count}, len={}",
                queue.len()
            ),
        ));
    }
    let removed: Vec<UserMessage> = queue[start..end].to_vec();
    let mut next_queue = Vec::with_capacity(queue.len() - removed_count + splice.inserted.len());
    next_queue.extend(queue[..start].iter().cloned());
    next_queue.extend(splice.inserted.iter().cloned());
    next_queue.extend(queue[end..].iter().cloned());
    let mut next = queues.clone();
    match splice.target {
        InboxTarget::NextTurn => next.next_turn = next_queue,
        InboxTarget::NextStep => next.next_step = next_queue,
    }
    let mut seen: BTreeSet<&MessageId> = BTreeSet::new();
    for message in next.next_turn.iter().chain(next.next_step.iter()) {
        if !seen.insert(&message.id) {
            return Err(DshError::new(
                ErrorCode::MessageShape,
                format!("message \"{}\" is already pending", message.id),
            ));
        }
    }
    Ok((next, removed))
}

/// `inbox` 投影定义（键 `inbox` / `stateVersion 3`，§5.3 / D-P1-06-08）。
///
/// **注册归驱动层的硬化模块**（方案 §4.6）：拿到 `sessionProjections` 服务后用
/// [`crate::session_projection::SessionProjectionRegistry::register`] 注册它即可，本模块不注册。
/// `wire` 元数据只保形（P1-02 的读面不消费它）：真正的 wire 视图是 [`inbox_wire_view`] /
/// [`InboxQueues::to_json`] —— **只给两个队列**。
#[must_use]
pub fn inbox_projection() -> ProjectionDefinition<InboxState> {
    ProjectionDefinition::new(
        INBOX_PROJECTION_KEY,
        |_header: &SessionHeader, _offset: SessionLogOffset| InboxState::initial(),
        |state: &InboxState, event: &SessionEvent| apply_inbox(state, event),
    )
    .with_state_version(INBOX_STATE_VERSION)
    .with_wire(json!({ "view": "queues", "fields": ["next-turn", "next-step"] }))
}

/// 折叠出一份完整日志的 `inbox` 状态（没有投影句柄时的读法：与投影**同一份** fold，不另写实现）。
///
/// # Errors
///
/// 见 [`apply_inbox`]。
pub fn fold_inbox(events: &[Rc<SessionEvent>]) -> Result<InboxState, DshError> {
    let mut state = InboxState::initial();
    for event in events {
        state = apply_inbox(&state, event)?;
    }
    Ok(state)
}

/// 一次通知要用的三个东西（链 + 作用域键 + 所属 Agent 的弱引用）。
struct InboxNotify {
    chain: Rc<AgentEventChain>,
    scope_key: Option<ScopeKey>,
    agent: Weak<dyn AgentFace>,
}

/// 驱动层持有的耐久 inbox 实现（§6.4；上游 `ReactLoopInbox`）：实现契约层的 [`AgentInbox`]。
///
/// 读投影状态（[`ReadInboxState`] 端口，不缓存）；每次变更落**一条**归一化的
/// `agent/inbox/spliced` 并发三个 live 通知（走 [`AgentEventChain`]）。
///
/// **失败处理**：契约面回 `bool` / `Vec` / `()`，没有错误通道 —— 读投影失败、落盘被会话拒
/// （例如会话未公告 / 重入 append）、或插入的 id 与两个队列合计重复时，**拒这次变更**：
/// 不落日志、不发通知、回假 / 空（并记一条 warn）。`splice` 回被删除的那批（按序）。
pub struct LoopInbox {
    read_state: ReadInboxState,
    session: Rc<Session>,
    chain: Rc<AgentEventChain>,
    notify: RefCell<Option<InboxNotify>>,
    /// `clear` 丢掉过最新一次 `claim` 的那批 ⇒ `return_claims` 不归还（§7.6）。
    claim_discarded: Cell<bool>,
    /// 没接 `attach_agent` 时的「warn 只记一次」标记。
    notify_warned: Cell<bool>,
}

impl fmt::Debug for LoopInbox {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoopInbox")
            .field("session", &self.session.id())
            .field("attached", &self.notify.borrow().is_some())
            .field("claim_discarded", &self.claim_discarded.get())
            .finish()
    }
}

impl LoopInbox {
    /// 造一个 inbox 命令面：`read_state` 读这个会话的 `inbox` 投影状态，`session` 收落盘的 splice，
    /// `chain` 派发三个 live 通知（`agent/inbox/inserted|claimed|discarded`）。
    #[must_use]
    pub fn new(
        read_state: ReadInboxState,
        session: Rc<Session>,
        chain: Rc<AgentEventChain>,
    ) -> Rc<LoopInbox> {
        Rc::new(LoopInbox {
            read_state,
            session,
            chain,
            notify: RefCell::new(None),
            claim_discarded: Cell::new(false),
            notify_warned: Cell::new(false),
        })
    }

    /// 挂上这个 inbox 属于哪个 Agent（通知的 `agent` 字段与作用域键从这里来）。
    ///
    /// **必需接线**（造出 `Agent` 之后立刻调一次；分工表见 `agent_loop` 模块 doc）：三个 live 通知
    /// （`inserted` / `claimed` / `discarded`）的 `agent` 字段与作用域键都从这里来。
    ///
    /// 存的是 `Weak<dyn AgentFace>`（不是强引用）：**断掉「Agent → inbox → 通知 → Agent」的 `Rc` 环**。
    /// 漏调 / Agent 已释放 ⇒ 命令面照常落盘（splice 一条不少），但**不发通知**，且第一次变更时记一条
    /// warn（不是静默降级）。
    pub fn attach_agent(&self, agent: &Agent) {
        *self.notify.borrow_mut() = Some(InboxNotify {
            chain: Rc::clone(&self.chain),
            scope_key: scope_of(agent.ctx()),
            agent: Rc::downgrade(agent),
        });
    }

    fn logger(&self) -> cordis_core::Logger {
        self.chain.logger()
    }

    fn read(&self) -> Option<InboxState> {
        match (self.read_state)() {
            Ok(state) => Some(state),
            Err(err) => {
                self.logger().warn(format!(
                    "agent inbox: reading the inbox projection failed: {err}"
                ));
                None
            }
        }
    }

    fn emit(&self, event: InboxEvent, message: &UserMessage, turn: Option<u64>) {
        let (chain, scope_key, agent) = {
            let notify = self.notify.borrow();
            let Some(notify) = notify.as_ref() else {
                return;
            };
            let Some(agent) = notify.agent.upgrade() else {
                return;
            };
            (Rc::clone(&notify.chain), notify.scope_key.clone(), agent)
        };
        let payload = match event {
            InboxEvent::Inserted => AgentInboxEvent::inserted(agent, message.clone()),
            InboxEvent::Claimed => {
                AgentInboxEvent::claimed(agent, message.clone(), turn.unwrap_or(0))
            }
            InboxEvent::Discarded => AgentInboxEvent::discarded(agent, message.clone()),
        };
        chain.emit_inbox(scope_key.as_ref(), &payload);
    }

    /// 一次变更：归一化 → 落一条 splice → 发通知。`None` = 没做 / 被拒（不落日志、不发通知）。
    fn commit(
        &self,
        target: InboxTarget,
        start: i64,
        delete_count: u32,
        inserted: Vec<UserMessage>,
        discard_removed: bool,
    ) -> Option<Vec<UserMessage>> {
        let state = self.read()?;
        let len = state.queues.len_of(target);
        let outcome = if discard_removed {
            Some(InboxOutcome::Canceled)
        } else {
            None
        };
        let splice = InboxSplice::normalized(target, len, start, delete_count, inserted, outcome)?;
        let removed_count = usize::try_from(splice.removed()).unwrap_or(usize::MAX);
        let (_, removed) = match splice_queue(&state.queues, &splice, removed_count) {
            Ok(result) => result,
            Err(err) => {
                self.logger().warn(format!(
                    "agent inbox: splice rejected ({}): {err}",
                    splice.target
                ));
                return None;
            }
        };
        let input = match EventInput::new(
            EventPayload::Opaque {
                type_name: INBOX_SPLICED_EVENT.to_string(),
                data: splice.to_json(),
            },
            None,
        ) {
            Ok(input) => input,
            Err(err) => {
                self.logger().warn(format!(
                    "agent inbox: splice payload rejected ({}): {err}",
                    splice.target
                ));
                return None;
            }
        };
        if let Err(err) = self.session.append(input) {
            self.logger().warn(format!(
                "agent inbox: recording the splice failed ({}): {err}",
                splice.target
            ));
            return None;
        }
        // 要发通知了：没接 attach_agent 的话，第一次变更记一条 warn（不静默降级）。
        if !removed.is_empty() || !splice.inserted.is_empty() {
            self.warn_if_detached();
        }
        if discard_removed {
            for message in &removed {
                self.emit(InboxEvent::Discarded, message, None);
            }
        }
        for message in &splice.inserted {
            self.emit(InboxEvent::Inserted, message, None);
        }
        Some(removed)
    }

    /// 按 id 在两个队列里找一条（先 `next-turn` 再 `next-step`）。
    fn locate(&self, id: &MessageId) -> Option<(InboxTarget, usize)> {
        let state = self.read()?;
        for target in [InboxTarget::NextTurn, InboxTarget::NextStep] {
            let index = state
                .queues
                .get(target)
                .iter()
                .position(|message| &message.id == id);
            if let Some(index) = index {
                return Some((target, index));
            }
        }
        None
    }
}

impl LoopInbox {
    /// 把一批认领还回 `next-turn` 头（跳过已在两个队列里的 id；没有新插入就不落日志）。
    fn return_claim(&self, claims: Vec<UserMessage>) {
        if claims.is_empty() {
            return;
        }
        let Some(state) = self.read() else {
            return;
        };
        let queued: BTreeSet<MessageId> = state
            .queues
            .next_turn
            .iter()
            .chain(state.queues.next_step.iter())
            .map(|message| message.id.clone())
            .collect();
        let inserted: Vec<UserMessage> = claims
            .into_iter()
            .filter(|message| !queued.contains(&message.id))
            .collect();
        if inserted.is_empty() {
            return;
        }
        self.commit(InboxTarget::NextTurn, 0, 0, inserted, true);
    }

    /// 发一条 live 通知；没接 `attach_agent` 时记一条 **warn 一次**（不是静默降级）。
    fn warn_if_detached(&self) {
        if self.notify.borrow().is_some() || self.notify_warned.get() {
            return;
        }
        self.notify_warned.set(true);
        self.logger().warn(format!(
            "agent inbox (session \"{}\"): live notifications are not wired; \
             call LoopInbox::attach_agent(&agent) after constructing the Agent",
            self.session.id()
        ));
    }
}

impl AgentInbox for LoopInbox {
    /// `next-turn` 队列的当前内容（读投影，不缓存）。
    fn next_turn(&self) -> Vec<UserMessage> {
        self.read()
            .map(|state| state.queues.next_turn)
            .unwrap_or_default()
    }

    /// `next-step` 队列的当前内容（读投影，不缓存）。
    fn next_step(&self) -> Vec<UserMessage> {
        self.read()
            .map(|state| state.queues.next_step)
            .unwrap_or_default()
    }

    /// 两个队列里还有没有活。
    fn has_pending(&self) -> bool {
        self.read()
            .map(|state| !state.queues.next_turn.is_empty() || !state.queues.next_step.is_empty())
            .unwrap_or(false)
    }

    /// 追加到 `next-turn` 尾（`start = i64::MAX` ⇒ 归一化夹到 `len`，与 `LoopControl::send`
    /// 同一种「追加到队尾」写法）；`false` = 没发生变更 / 被拒。
    fn append(&self, message: UserMessage) -> bool {
        self.commit(InboxTarget::NextTurn, i64::MAX, 0, vec![message], true)
            .is_some()
    }

    /// 插到 `next-turn` 头（`start = 0`）；`false` = 没发生变更 / 被拒。
    fn prepend(&self, message: UserMessage) -> bool {
        self.commit(InboxTarget::NextTurn, 0, 0, vec![message], true)
            .is_some()
    }

    /// 按 id 替换一条：**按两个队列合计按 id 找（先 `next-turn` 再 `next-step`）**；`false` = 找不到。
    ///
    /// **待方案 errata**：T1 的 `AgentInbox::replace` 文档写的是「`next-turn` 里的一条」，本文件按
    /// 上游 `ReactLoopInbox.locate` 的口径在两队列合计里找（消息可能在 `next-step` 里排队）。
    /// 本卡不改 `agent/**`（T1 已交付）；这条已交 Leader 回写方案 §6.4。
    fn replace(&self, id: &MessageId, message: UserMessage) -> bool {
        let Some((target, index)) = self.locate(id) else {
            return false;
        };
        let start = i64::try_from(index).unwrap_or(i64::MAX);
        self.commit(target, start, 1, vec![message], true).is_some()
    }

    /// 按 id 删掉一条（丢弃；搜索范围同 [`AgentInbox::replace`]：两队列合计、先 `next-turn`
    /// 再 `next-step`）；`false` = 找不到。
    fn remove(&self, id: &MessageId) -> bool {
        let Some((target, index)) = self.locate(id) else {
            return false;
        };
        let start = i64::try_from(index).unwrap_or(i64::MAX);
        self.commit(target, start, 1, Vec::new(), true).is_some()
    }

    /// 在 `target` 队列上做一次 splice（§6.4）：回**被删除的那批消息**（按序）。
    ///
    /// `start` 负数从尾数（`max(len + start, 0)`）、正数夹到 `len`；`delete_count` 夹到
    /// `[0, len - start]`；有删除 ⇒ 带 `outcome: canceled` 并发 `discarded`。
    fn splice(
        &self,
        target: InboxTarget,
        start: i64,
        delete_count: u32,
        inserted: Vec<UserMessage>,
    ) -> Vec<UserMessage> {
        self.commit(target, start, delete_count, inserted, true)
            .unwrap_or_default()
    }

    /// 清空两个队列（**先 `next-step` 再 `next-turn`**），并标记 `claim` 已丢（§6.4 / §7.6）。
    fn clear(&self) {
        self.claim_discarded.set(true);
        let Some(state) = self.read() else {
            return;
        };
        let next_step = u32::try_from(state.queues.next_step.len()).unwrap_or(u32::MAX);
        let next_turn = u32::try_from(state.queues.next_turn.len()).unwrap_or(u32::MAX);
        self.commit(InboxTarget::NextStep, 0, next_step, Vec::new(), true);
        self.commit(InboxTarget::NextTurn, 0, next_turn, Vec::new(), true);
    }

    /// 认领（§6.4 / §7.6）：先清 `next-step` 全部，`target == next-turn` 时再取一条；
    /// 每条被认领的消息发一条 `agent/inbox/claimed`（带 `turn`）。
    fn claim(&self, target: InboxTarget, turn: u64) -> Vec<UserMessage> {
        self.claim_discarded.set(false);
        let next_step = self
            .read()
            .map(|state| u32::try_from(state.queues.next_step.len()).unwrap_or(u32::MAX))
            .unwrap_or(0);
        let mut claimed = self
            .commit(InboxTarget::NextStep, 0, next_step, Vec::new(), false)
            .unwrap_or_default();
        if target == InboxTarget::NextTurn {
            let more = self
                .commit(InboxTarget::NextTurn, 0, 1, Vec::new(), false)
                .unwrap_or_default();
            claimed.extend(more);
        }
        for message in &claimed {
            self.emit(InboxEvent::Claimed, message, Some(turn));
        }
        claimed
    }

    /// 归还认领（§7.6）：turn 在 `step/start` 之前结束 ⇒ 把 `claim.pending` 还回 `next-turn` 头；
    /// `clear` 丢过这批 ⇒ 不还（内部标记 `claim_discarded`）。按序插，跳过已在队列里的 id。
    fn return_claims(&self) {
        if !self.claim_discarded.get() {
            let claims = self
                .read()
                .map(|state| state.claim.pending)
                .unwrap_or_default();
            self.return_claim(claims);
        }
    }

    /// 恢复上次中断留下的认领（`resume` 时在 `agent/created` 之前）：把 `claim.interrupted`
    /// 还回 `next-turn` 头（没有中断留下的 claim 时是空操作）。
    fn restore_interrupted(&self) {
        let claims = self
            .read()
            .map(|state| state.claim.interrupted)
            .unwrap_or_default();
        self.return_claim(claims);
    }
}
