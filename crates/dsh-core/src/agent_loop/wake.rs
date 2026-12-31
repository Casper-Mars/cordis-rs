//! 驱动的唤醒面（方案 v1.3 §6.13 / §7.5 / §8 I15 / D-P1-06-19；上游 `e018ed8` 的 `wakeDriver` /
//! `whenIdle` / `runMaintenance` / `cancel` / `send` 那一层）。
//!
//! **本文件是产品片段，真 driver 复用它**：T3 的 `ReactLoopAgent` 把它的 `kick`（turn / step 主循环）
//! 交给 [`LoopControl`]，`send` / `cancel` / `when_idle` / `run_maintenance` / `status` 全部由这里给；
//! 本卡的 `tests/p106_inbox.rs` 用同一份 `LoopControl` + 一个替身活动体（`p106_b32_wake_drives`）。
//!
//! **发起（谁跑）**：`wake_driver`（私有）是唯一的发起入口 —— 空闲时**立刻**把一个 driver 任务
//! 提交给宿主注入的 [`AgentSpawner`]（任务体 = `kick()` + 收敛）；提交失败 / 端口缺席 ⇒ 记一条 warn、
//! 把唤醒位记成 latch，**不吞、不 panic**（§6.13）。
//!
//! **收敛（跑到哪儿算完）**：[`LoopControl::when_idle`] 等当前活动并**跟着替换工作走**
//! （`activity` 换了就接着等新的）；它**不发起**执行 —— 只在 latch 还挂着且队列有活时**兜底 inline
//! 驱动一次**（I15：唤醒位永不到丢）。
//!
//! **latch 的五种情形**（§6.13 表，逐条照上游）：
//!
//! | 情形 | 行为 |
//! |---|---|
//! | 活动正在跑（`running`） | 不重复起 driver；driver 自己会重读队列 |
//! | 维护任务在跑（`maintenance`） | 置 `wake_requested`；任务结算 ⇒ 回 `idle` ⇒ **立刻提交 driver**（重放） |
//! | 活动已被取消但还没收敛 | 置 `wake_requested`（唤醒输入归 `next-turn`）；收敛后重放 |
//! | 取消原因是 `disposed` | **不**置位、也不重放（拆解不接新工作） |
//! | 端口缺席 / 提交失败 | 置 idle latch；`when_idle()` 兜底 inline 接上 |
//!
//! **取消原因的两份面**（§5.4）：`turn/end` 的权威来源是活动里记着的 `AgentCancelCause`
//! （[`LoopControl::activity_cancel_cause`]）；取消令牌上的 `CancelReason` 只服务 `CancelToken::check`
//! （映射见 [`crate::agent_loop::values::cancel_reason_of`]）。`cancel()` 是这个循环拥有的**唯一**
//! 触发者（上游同口径），所以两者不会分叉。
//!
//! **令牌每 turn 换一次**（§4.4 第 7 条）：`begin_next_turn` 是唯一换令牌的地方（一个 turn 结算完、
//! 队列还有活 ⇒ 换新令牌 / 清 latch / `step` 归零）；驱动体在每个 turn 开头**重读**
//! [`LoopControl::activity_token`]，不缓存。

use std::cell::RefCell;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::{LocalBoxFuture, Logger};

use crate::agent::registry::AgentRegistry;
use crate::agent::values::{
    AgentCancelCause, AgentInbox, AgentMaintenance, AgentSpawner, AgentStatus, InboxTarget,
};
use crate::agent_loop::inbox::LoopInbox;
use crate::agent_loop::values::{cancel_reason_of, Phase};
use crate::cancel::CancelToken;
use crate::error::{DshError, ErrorCode};
use crate::session::SessionId;
use crate::values::UserMessage;

/// 执行器端口的**现读**解析口（结构评审 major 5）：每次提交 driver 时调一次 —— 宿主在
/// agent-loop **之后**才 `ctx.provide(AGENT_SPAWNER, …)` 也生效（T2 的构造期 `spawner` 是静态快照，
/// 用例仍走它）。
pub type SpawnerResolver = Rc<dyn Fn() -> Option<Rc<dyn AgentSpawner>>>;

/// 驱动体（`kick`）：从队列跑 turn 的循环（T3 的 turn / step 主循环；本卡用例给替身活动体）。
///
/// 入参是控制面自己 —— 驱动体从它读当前活动的取消令牌 / 取消原因（[`LoopControl::activity_token`] /
/// [`LoopControl::activity_cancel_cause`]）、记轮次 / 步号（[`LoopControl::note_turn`] /
/// [`LoopControl::note_step`]）、换下一 turn 的令牌（[`LoopControl::begin_next_turn`]），以及拿
/// inbox（[`LoopControl::inbox`]）。
///
/// **收敛由控制面做**（`kick` 返回后置 `idle` 并按 latch 重放）：驱动体**不要**自己调 `setPhase` /
/// 重放（上游是 `kick` 的 `finally` 做；这里把它收进控制面，替身与真 driver 都不可能漏）。
///
/// **驱动体与产品侧的契约**（T3 的真 driver 必须照这几条写；本卡用例的替身活动体是同款形态）：
///
/// 1. **每个 turn 开头重读令牌**（[`LoopControl::activity_token`]）：换令牌只发生在
///    [`LoopControl::begin_next_turn`]；令牌已触发 ⇒ **不再开新 turn、不认领队列、不写任何事件**，
///    直接返回让控制面收敛（上游 `turn()` 的 `signal.throwIfAborted()` 在 `turn/start` 之前）。
/// 2. **abort 结算的序**：活动在 turn 中被取消 ⇒ 先 [`AgentInbox::return_claims`]
///    （队列没被 `clear` 时把认领还回 `next-turn` 头），**再**落 `turn/end` ——
///    `reason` 用 [`crate::agent_loop::values::aborted_turn_end_reason`]`(&activity_cancel_cause())`
///    （只抄 `AgentCancelCause` 的字段），然后返回收敛；
/// 3. `turn/end` 的 `completed` / `max-tokens` / `error` / `blocked` 分支与队列还有活就
///    [`LoopControl::begin_next_turn`] 的判断归真 driver（本卡替身只落 `completed` / `aborted` 两面）；
/// 4. 记轮次 / 步号用 [`LoopControl::note_turn`] / [`LoopControl::note_step`]（`turn/start` /
///    `step/start` 落盘之后）。
pub type DriverLoop = Rc<dyn Fn(&Rc<LoopControl>) -> LocalBoxFuture<'static, ()>>;

/// 完成信号（`when_idle` 等的那个「当前活动」）：resolve 一次，多个等者都能看见。
struct Done {
    inner: RefCell<DoneInner>,
}

struct DoneInner {
    done: bool,
    wakers: Vec<Waker>,
}

impl fmt::Debug for Done {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Done")
            .field("done", &self.inner.borrow().done)
            .finish()
    }
}

impl Done {
    fn new() -> Rc<Done> {
        Rc::new(Done {
            inner: RefCell::new(DoneInner {
                done: false,
                wakers: Vec::new(),
            }),
        })
    }

    fn resolve(&self) {
        let wakers = {
            let mut inner = self.inner.borrow_mut();
            if inner.done {
                return;
            }
            inner.done = true;
            std::mem::take(&mut inner.wakers)
        };
        for waker in wakers {
            waker.wake();
        }
    }

    fn wait(self: &Rc<Done>) -> DoneWait {
        DoneWait {
            done: Rc::clone(self),
        }
    }
}

struct DoneWait {
    done: Rc<Done>,
}

impl Future for DoneWait {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<()> {
        let mut inner = self.done.inner.borrow_mut();
        if inner.done {
            return Poll::Ready(());
        }
        inner.wakers.push(cx.waker().clone());
        Poll::Pending
    }
}

/// [`LoopControl`] 的构造入参（字段见各条文档）。
pub struct LoopControlConfig {
    /// 这个 agent 的身份（状态位与 warn 文本用它）。
    pub agent_id: SessionId,
    /// 注册表：状态位与 `agent/status` 的去重由它的 [`AgentStatusCell`](crate::agent::registry::AgentStatusCell) 持有（I11）。
    pub registry: Rc<AgentRegistry>,
    /// 它的 inbox 命令面（`has_pending` / `clear` / `splice`）。
    pub inbox: Rc<LoopInbox>,
    /// 宿主的执行器端口（`None` = 端口缺席 ⇒ 退化成 `when_idle()` 的 inline 驱动，I15）。
    pub spawner: Option<Rc<dyn AgentSpawner>>,
    /// 驱动体（T3 的 `kick`；用例给替身活动体）。
    pub kick: DriverLoop,
    /// 上一个 turn 的轮次号（来自 `turnBoundaryOf(session).lastTurn`）。
    pub last_turn: u64,
    /// 日志门面（端口缺席 / 提交失败 / 维护期重入的 warn）。
    pub logger: Logger,
}

impl fmt::Debug for LoopControlConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LoopControlConfig")
            .field("agent_id", &self.agent_id)
            // 配置里只有构造期的静态端口（现读解析口在 `LoopControl` 上），这里的 `is_some()` 就是全部。
            .field("has_spawner", &self.spawner.is_some())
            .field("last_turn", &self.last_turn)
            .finish_non_exhaustive()
    }
}

struct ControlState {
    phase: Phase,
    /// 当前活动（`running` / `maintenance`）的取消令牌；`idle` 时是一个没人用的新令牌。
    abort: CancelToken,
    /// `cancel()` 定的取消原因（只在自己拥有的令牌被触发时是 `Some`）。
    cancel_cause: Option<AgentCancelCause>,
    /// 活动期的 latch（维护期 / 已取消活动里到的唤醒输入）。
    wake_requested: bool,
    /// 空闲但提交不上去的 latch（端口缺席 / 执行器拒绝）—— 等 `when_idle()` 兜底 inline。
    idle_latch: bool,
    /// 当前活动的完成信号（`idle` 时 `None`）。
    activity: Option<Rc<Done>>,
    /// 生命周期已结束（拆解起）：之后不再起驱动、也不再 latch。
    lifetime_ended: bool,
}

/// 驱动的唤醒面（§6.13）：相位 / 活动令牌 / 唤醒位 / 提交给 [`AgentSpawner`] / latch 重放 / `when_idle`。
///
/// 一个 Agent 一份；`AgentFace` 的 `send / followup / steer / inject / wake / cancel / when_idle /
/// run_maintenance / status` 全部委派到它（真 driver 与用例同一条路）。
pub struct LoopControl {
    id: SessionId,
    registry: Rc<AgentRegistry>,
    inbox: Rc<LoopInbox>,
    /// 构造期给的执行器端口（静态快照；T2 的用例走它）。
    spawner: Option<Rc<dyn AgentSpawner>>,
    /// **现读**的执行器端口解析口（硬化模块接 `ctx.get(&AGENT_SPAWNER)`）。设了它就以它为准。
    spawner_resolver: RefCell<Option<SpawnerResolver>>,
    kick: DriverLoop,
    logger: Logger,
    state: RefCell<ControlState>,
}

impl fmt::Debug for LoopControl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.state.borrow();
        f.debug_struct("LoopControl")
            .field("agent", &self.id)
            .field("phase", &state.phase)
            .field("wake_requested", &state.wake_requested)
            .field("idle_latch", &state.idle_latch)
            // 现读端口（major 5）：静态字段为 `None` 时也要打得出解析口给出的那一份。
            .field("has_spawner", &self.has_spawner())
            .finish()
    }
}

impl LoopControl {
    /// 造一个唤醒面（初始相位 `idle`；不发起任何驱动）。
    #[must_use]
    pub fn new(config: LoopControlConfig) -> Rc<LoopControl> {
        let LoopControlConfig {
            agent_id,
            registry,
            inbox,
            spawner,
            kick,
            last_turn,
            logger,
        } = config;
        Rc::new(LoopControl {
            id: agent_id,
            registry,
            inbox,
            spawner,
            spawner_resolver: RefCell::new(None),
            kick,
            logger,
            state: RefCell::new(ControlState {
                phase: Phase::Idle { last_turn },
                abort: CancelToken::new(),
                cancel_cause: None,
                wake_requested: false,
                idle_latch: false,
                activity: None,
                lifetime_ended: false,
            }),
        })
    }

    /// 这个 agent 的身份。
    #[must_use]
    pub fn agent_id(&self) -> &SessionId {
        &self.id
    }

    /// 给执行器端口挂一个**现读**的解析口（结构评审 major 5）：每次提交 driver 时问它一次 ——
    /// 宿主在 agent-loop **之后**才 provide 端口也生效；未设 ⇒ 回落到构造期的 `spawner`。
    pub fn set_spawner_resolver(&self, resolver: SpawnerResolver) {
        *self.spawner_resolver.borrow_mut() = Some(resolver);
    }

    /// 现在有没有可用的执行器端口（静态的或现读解析口给的）。
    #[must_use]
    pub fn has_spawner(&self) -> bool {
        self.resolve_spawner().is_some()
    }

    fn resolve_spawner(&self) -> Option<Rc<dyn AgentSpawner>> {
        let resolver = self.spawner_resolver.borrow().clone();
        match resolver {
            Some(resolve) => resolve(),
            None => self.spawner.clone(),
        }
    }

    /// 它的 inbox 命令面（驱动体与 `AgentFace::inbox()` 共用同一份）。
    #[must_use]
    pub fn inbox(&self) -> &Rc<LoopInbox> {
        &self.inbox
    }

    /// 当前生命周期状态（`AgentFace::status()` 就读它 —— 状态位由注册表持有）。
    #[must_use]
    pub fn status(&self) -> AgentStatus {
        self.registry.status_of(&self.id)
    }

    /// 当前相位（`idle` / `maintenance` / `running`）。
    #[must_use]
    pub fn phase(&self) -> Phase {
        self.state.borrow().phase
    }

    /// 队列里还有没有活。
    #[must_use]
    pub fn has_pending(&self) -> bool {
        self.inbox.has_pending()
    }

    /// 当前活动的取消令牌（`idle` 时 `None`）。驱动体**每个 turn 开头重读一次**，不要跨 turn 缓存
    /// （换令牌只发生在 [`LoopControl::begin_next_turn`]）。
    #[must_use]
    pub fn activity_token(&self) -> Option<CancelToken> {
        let state = self.state.borrow();
        if state.phase.is_idle() {
            None
        } else {
            Some(state.abort.clone())
        }
    }

    /// 当前活动的取消原因（令牌已触发时是 `Some`；未触发 / `idle` 是 `None`）。
    ///
    /// `turn/end{aborted}` 的 `reason` 就抄它（[`crate::agent_loop::values::aborted_turn_end_reason`]）。
    #[must_use]
    pub fn activity_cancel_cause(&self) -> Option<AgentCancelCause> {
        let state = self.state.borrow();
        if state.abort.is_cancelled() {
            state.cancel_cause.clone()
        } else {
            None
        }
    }

    /// 当前轮次号（`Running` 时是正在跑的那个；否则是上一个）。
    #[must_use]
    pub fn current_turn(&self) -> u64 {
        self.state.borrow().phase.last_turn()
    }

    /// 记下当前活动跑到第几个 turn（`turn/start` 落盘后调；收敛时进 `Idle.last_turn`）。
    pub fn note_turn(&self, turn: u64) {
        let mut state = self.state.borrow_mut();
        if matches!(state.phase, Phase::Running { .. }) {
            state.phase = Phase::Running { turn, step: 0 };
        }
    }

    /// 记下当前活动跑到第几步（`step/start` 落盘后调）。
    pub fn note_step(&self, step: u64) {
        let mut state = self.state.borrow_mut();
        if let Phase::Running { turn, .. } = state.phase {
            state.phase = Phase::Running { turn, step };
        }
    }

    /// 一个 turn 结算后、队列还有活 ⇒ **换活动令牌**、清 latch、`step` 归零；回 `true` 表示接着跑。
    ///
    /// 这是全循环唯一换令牌的地方（§4.4 第 7 条）：`begin_next_turn` 之外不换。
    pub fn begin_next_turn(&self) -> bool {
        if !self.inbox.has_pending() {
            return false;
        }
        let mut state = self.state.borrow_mut();
        let Phase::Running { turn, .. } = state.phase else {
            return false;
        };
        state.phase = Phase::Running { turn, step: 0 };
        state.abort = CancelToken::new();
        state.cancel_cause = None;
        state.wake_requested = false;
        true
    }

    /// 结束这个 agent 的生命周期（拆解起，等价于上游的 `lifetimeSignal.aborted`）：
    /// **先关掉起驱动的门**（之后的 `wake_driver` / [`LoopControl::wake`] 一律空操作、不 latch），
    /// **再走一遍** [`LoopControl::cancel`]`(AgentCancelCause::Disposed, false)` —— 清两个队列 +
    /// 触发在跑活动的令牌（`disposed` 原因），所以在跑的活动会收敛，不会挂死。
    ///
    /// **这是「已就绪」那支**（`keep_inbox = false`，清队列）：`end_lifetime()` **不是**拆解的唯一入口 ——
    /// 初始化失败 / 未就绪那一路由 T3 自己先 `cancel(Disposed, true)`（保留队列；上游
    /// `index.ts:395` 的 `keepInbox: !ready` / `agent.ts:196` 的 `if (!options.keepInbox) inbox.clear()`）
    /// + 等收敛，不经过本方法。分支与序见 `mod.rs` 的分工表。
    ///
    /// **dispose 的调用序**（T3 的 `AgentHandle` teardown 按这个序写，`mod.rs` 分工表同款）：
    ///
    /// 1. `control.end_lifetime()` —— 关起驱动的门 + `cancel(disposed, keep_inbox=false)`；
    /// 2. `control.when_idle().await` —— 等在跑的活动收敛（已取消 ⇒ 它写 `turn/end{aborted, disposed}`
    ///    后返回；`end_lifetime` 之后没有 latch / 没有 inline 兜底，不会起新活动）；
    /// 3. 摘会话 / 释放作用域（T1 的 `DetachFn` / scope，归 T3）。
    pub fn end_lifetime(&self) {
        self.state.borrow_mut().lifetime_ended = true;
        self.cancel(AgentCancelCause::Disposed, false);
    }

    /// 生命周期是否已结束。
    #[must_use]
    pub fn is_lifetime_ended(&self) -> bool {
        self.state.borrow().lifetime_ended
    }

    /// 排一条消息到 `target`，`wakeup` 决定是否立刻起驱动（`followup` / `steer` / `inject` 共用）。
    ///
    /// **已取消活动里的唤醒输入归 `next-turn`**（§6.13 / 账本 P106-B11）：`wakeup` 且当前活动已取消
    /// ⇒ 目标改成 `next-turn`、不加入已取消的活动。判定在**插入之前**取（重入的取消 / 通知不能
    /// 把它重新分类 —— 上游同口径）。
    pub fn send(self: &Rc<Self>, message: UserMessage, target: InboxTarget, wakeup: bool) {
        let waking_after_abort = wakeup && {
            let state = self.state.borrow();
            !state.phase.is_idle() && state.abort.is_cancelled()
        };
        let resolved = if waking_after_abort {
            InboxTarget::NextTurn
        } else {
            target
        };
        self.inbox.splice(resolved, i64::MAX, 0, vec![message]);
        if wakeup {
            self.wake_driver(waking_after_abort);
        }
    }

    /// 排队到 `next-turn` 并立刻起驱动（§6.1）。
    pub fn followup(self: &Rc<Self>, message: UserMessage) {
        self.send(message, InboxTarget::NextTurn, true);
    }

    /// 排队到 `next-step` 并立刻起驱动（§6.1）。
    pub fn steer(self: &Rc<Self>, message: UserMessage) {
        self.send(message, InboxTarget::NextStep, true);
    }

    /// 排队到 `next-step`，不唤醒（下一条已开的步会把它带上）。
    pub fn inject(self: &Rc<Self>, message: UserMessage) {
        self.send(message, InboxTarget::NextStep, false);
    }

    /// 队列有活就起驱动（对已收敛的 agent 是空操作；§6.13）。
    pub fn wake(self: &Rc<Self>) {
        {
            let state = self.state.borrow();
            if state.lifetime_ended || !self.inbox.has_pending() {
                return;
            }
        }
        let wake_after_abort = {
            let state = self.state.borrow();
            !state.phase.is_idle() && state.abort.is_cancelled()
        };
        self.wake_driver(wake_after_abort);
    }

    /// 取消（§6.10 / §6.13）：清队列（除非 `keep_inbox`）再触发活动令牌。
    ///
    /// 队列先清（落两条 splice，`next-step` 先、`next-turn` 后），令牌最后触发 —— 队列落盘失败不能挡住
    /// 取消已准入的工作（上游同款 `try/finally`）。`keep_inbox = false` 时清掉活动期 latch；
    /// `keep_inbox = true` 保留。
    ///
    /// **空闲时 cancel = 清队列 + 不装备令牌**：相位仍是 `idle`（不发 `agent/status`、不建活动），
    /// 之后的 `followup` / `steer` 照常起一个新的 turn（`keep_inbox = true` 时空闲 cancel 什么都不动）。
    pub fn cancel(&self, cause: AgentCancelCause, keep_inbox: bool) {
        if !keep_inbox {
            self.inbox.clear();
        }
        let mut state = self.state.borrow_mut();
        if state.phase.is_idle() {
            return;
        }
        if !keep_inbox {
            state.wake_requested = false;
        }
        if !state.abort.is_cancelled() {
            state.cancel_cause = Some(cause.clone());
            state.abort.cancel(cancel_reason_of(&cause));
        }
    }

    /// 从真空闲起跑一次维护任务（§6.13 / §7.5）：带它自己的取消令牌；期间 `status` 仍报 `idle`
    /// （不发 `agent/status`）；任务结算后回 `idle`，latch 挂着且队列有活 ⇒ 立刻提交 driver（重放）。
    ///
    /// 任务的返回 / 错误**原样保留**；不在真空闲 ⇒ `session.data_unavailable`
    /// （`agent "<id>" already has active work`，沿用 P1-01 既有码，不新增码）。
    pub fn run_maintenance(
        self: &Rc<Self>,
        task: AgentMaintenance,
    ) -> LocalBoxFuture<'static, Result<(), DshError>> {
        let this = Rc::clone(self);
        Box::pin(async move {
            let (token, done) = {
                let mut state = this.state.borrow_mut();
                if !state.phase.is_idle() {
                    return Err(DshError::new(
                        ErrorCode::DataUnavailable,
                        format!("agent \"{}\" already has active work", this.id),
                    ));
                }
                let last_turn = state.phase.last_turn();
                let token = CancelToken::new();
                let done = Done::new();
                state.phase = Phase::Maintenance { last_turn };
                state.abort = token.clone();
                state.cancel_cause = None;
                // 空闲的 latch（端口缺席 / 提交失败留下的唤醒位）转成维护期的 latch：
                // 维护任务结算后照样重放，唤醒位不会因为起了一次维护就丢掉（I15）。
                state.wake_requested = state.idle_latch;
                state.idle_latch = false;
                state.activity = Some(Rc::clone(&done));
                (token, done)
            };
            // 维护期 status 不变（idle）：不调注册表（I11）。
            let result = task(token).await;
            let (wake_requested, cause) = {
                let mut state = this.state.borrow_mut();
                let last_turn = state.phase.last_turn();
                let wake_requested = state.wake_requested;
                let cause = if state.abort.is_cancelled() {
                    state.cancel_cause.clone()
                } else {
                    None
                };
                state.phase = Phase::Idle { last_turn };
                state.abort = CancelToken::new();
                state.cancel_cause = None;
                state.wake_requested = false;
                state.activity = None;
                (wake_requested, cause)
            };
            let disposed = matches!(cause, Some(AgentCancelCause::Disposed));
            if !disposed && wake_requested && this.inbox.has_pending() {
                this.wake_driver(false);
            }
            done.resolve();
            result
        })
    }

    /// 等当前活动**收敛**（§6.13）：**不发起**执行、跟着替换工作走（`activity` 换了就接着等）。
    ///
    /// 唯一的例外是**兜底 inline**：端口缺席 / 提交失败留下的 idle latch 还挂着、队列又有活时，
    /// 就地跑一次驱动体（I15：唤醒位永不到丢）。返回时队列必然已空（或已被取消清掉 / 被 `disposed`
    /// 取消留着不跑）。
    pub fn when_idle(self: &Rc<Self>) -> LocalBoxFuture<'static, ()> {
        let this = Rc::clone(self);
        Box::pin(async move {
            loop {
                let activity = this.state.borrow().activity.clone();
                if let Some(activity) = activity {
                    activity.wait().await;
                    continue;
                }
                let drive = {
                    let mut state = this.state.borrow_mut();
                    let latched =
                        state.idle_latch && state.phase.is_idle() && !state.lifetime_ended;
                    state.idle_latch = false;
                    latched && this.inbox.has_pending()
                };
                if !drive {
                    return;
                }
                if this.begin_running().is_none() {
                    return;
                }
                this.registry
                    .set_agent_status(&this.id, AgentStatus::Running);
                (this.kick)(&this).await;
                this.converge_running();
            }
        })
    }

    /// 唯一的发起入口（§6.13，对标上游 `wakeDriver`）：空闲时**立刻**把 driver 任务提交给
    /// [`AgentSpawner`]；活动在跑 / 维护期 / 已取消活动只**记账**（latch），不重复起。
    fn wake_driver(self: &Rc<Self>, wake_after_abort: bool) {
        {
            let mut state = self.state.borrow_mut();
            if state.lifetime_ended {
                return;
            }
            if !state.phase.is_idle() {
                let disposed = matches!(state.cancel_cause, Some(AgentCancelCause::Disposed));
                let latches = matches!(state.phase, Phase::Maintenance { .. }) || wake_after_abort;
                if !disposed && latches {
                    state.wake_requested = true;
                }
                return;
            }
        }
        let Some(done) = self.begin_running() else {
            return;
        };
        // 端口**现读**（结构评审 major 5）：每次提交都问一次解析口，宿主后挂也生效。
        let Some(spawner) = self.resolve_spawner() else {
            self.latch_idle("no agent spawner is registered (AGENT_SPAWNER)");
            return;
        };
        let this = Rc::clone(self);
        let task: LocalBoxFuture<'static, ()> = Box::pin(async move {
            let kick = Rc::clone(&this.kick);
            kick(&this).await;
            this.converge_running();
        });
        match spawner.spawn_local(task) {
            Ok(()) => {
                // **先复核相位再记状态**：`AgentSpawner::spawn_local` 的契约是「接受即返回、不得内联
                // poll 提交的任务」（`mod.rs` 的契约节），所以这里活动一定还在 `running`。要是宿主
                // 违约把任务同步跑完了（相位已收敛 / 换成了别的活动），就别把状态误报成 `running`。
                let still_running = {
                    let state = self.state.borrow();
                    matches!(state.phase, Phase::Running { .. })
                        && state
                            .activity
                            .as_ref()
                            .is_some_and(|activity| Rc::ptr_eq(activity, &done))
                };
                if still_running {
                    self.registry
                        .set_agent_status(&self.id, AgentStatus::Running);
                }
            }
            Err(err) => {
                self.latch_idle(&format!("submitting the driver task failed: {err}"));
            }
        }
    }

    /// 起一个新活动（`idle` → `running`）：建活动完成信号与取消令牌；不是真空闲 / 生命期已结束 ⇒ `None`。
    fn begin_running(&self) -> Option<Rc<Done>> {
        let mut state = self.state.borrow_mut();
        if state.lifetime_ended || !state.phase.is_idle() {
            return None;
        }
        let last_turn = state.phase.last_turn();
        let done = Done::new();
        state.phase = Phase::Running {
            turn: last_turn,
            step: 0,
        };
        state.abort = CancelToken::new();
        state.cancel_cause = None;
        state.wake_requested = false;
        state.idle_latch = false;
        state.activity = Some(Rc::clone(&done));
        Some(done)
    }

    /// 提交失败 / 端口缺席：回滚到 `idle` 并把唤醒位记成 idle latch（等 `when_idle()` 兜底 inline）。
    fn latch_idle(&self, reason: &str) {
        self.logger.warn(format!("agent \"{}\": {reason}", self.id));
        let mut state = self.state.borrow_mut();
        let last_turn = state.phase.last_turn();
        state.phase = Phase::Idle { last_turn };
        state.abort = CancelToken::new();
        state.cancel_cause = None;
        state.wake_requested = false;
        state.activity = None;
        state.idle_latch = true;
    }

    /// 收敛（`running` → `idle`）：发状态翻转、按 latch 重放（队列有活就立刻再起一个 driver）、
    /// 最后 resolve 活动完成信号（等者据此跟着替换工作走）。
    fn converge_running(self: &Rc<Self>) {
        let (wake_requested, done) = {
            let mut state = self.state.borrow_mut();
            let Phase::Running { turn, .. } = state.phase else {
                return;
            };
            let wake_requested = state.wake_requested;
            let done = state.activity.take();
            state.phase = Phase::Idle { last_turn: turn };
            state.abort = CancelToken::new();
            state.cancel_cause = None;
            state.wake_requested = false;
            (wake_requested, done)
        };
        self.registry.set_agent_status(&self.id, AgentStatus::Idle);
        if wake_requested && self.inbox.has_pending() {
            self.wake_driver(false);
        }
        if let Some(done) = done {
            done.resolve();
        }
    }
}
