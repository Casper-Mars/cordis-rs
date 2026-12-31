//! Agent 注册表、句柄、契约面与生命周期（方案 v1.3 §4.1 / §5.4 / §6.1 / §6.2 / §7.1 / §6.14；
//! 账本 P106-B1…B9 与 P106-B33）。
//!
//! - [AgentFace]：**契约面**（15 个方法）—— 消费者与驱动之间的**唯一**接口；默认驱动
//!   （驱动层的 `ReactLoopAgent`，T3）只是它的一个实现，自写 loop 只要实现这 15 个方法（§6.14）。
//!   注册表 / 事件 / 消费方一律用 [Agent] = `Rc<dyn AgentFace>`（不是具体结构体）。
//! - [AgentRegistry]（服务键 [AGENTS] = `agents`，与 `tools` / `systemPrompt` 同形）：
//!   `create` / `resume` / `create_from_data` / `get` / `list` / `enter` / `announce` / `set_factory` /
//!   `turn_boundary_of`；
//! - [AgentHandle]：消费者唯一能拆的那个句柄 —— `AgentHandle { agent, dispose }`，`dispose` **幂等**、
//!   每次调用都等**同一份**收敛（挂起的那份也算），失败原样上抛；
//! - [AgentFactory] + [AgentStartRequest]：创建归工厂 —— 驱动层的插件注册它的工厂（T3），本模块只做
//!   校验、id 分配、委派与「进入 / 公告 / 摘除」三段（方案 §4.2 规则 1：`agent` 不引驱动层）。
//!
//! **三段生命周期**（§6.2 / 上游 `AgentRegistry`）：
//!
//! 1. [AgentRegistry::enter]：未公告的入场，回一个**单次、绑死那一个条目**的摘除能力（旧能力摘不掉
//!    后来同 id 的新条目）；同 id 再进即拒 `agent "<id>" is already registered`；
//! 2. [AgentRegistry::announce]：`agent/created` 的 `serial` 派发 —— **按注册序等完**，第一个 `Err`
//!    上抛并跳过后面的监听者；只有 `enter` 过的活条目能公告，公告过（含正在公告）再公告即拒；
//! 3. **摘除**：`announce` 期间到达的摘除请求**延后**到 serial 派发结算后执行（D-P1-06-06，监听者必须
//!    看到同一个活条目）；没公告过的条目摘除**不发** `agent/disposed`；公告过的发（emit，监听者 panic
//!    被吞进日志、不阻断拆解）。
//!
//! **`list()` 保注册序**（账本 P106-B1）：条目表用 `Vec` 按进场序存（方案 D-P1-06-05 写的 `BTreeMap`
//! 按 `SessionId` 排，会把注册序打掉，这里按可观察结果取 `Vec`）。
//!
//! **`set_factory` 可替换**（§6.2 / §6.14 / 账本 P106-B33）：唯一注册、重复即拒；回的 [Disposer]
//! **卸载时先拆活句柄、再摘工厂**（在线换 driver = 断会话，上游同口径）。
//!
//! **`turn_boundary_of` 的读法**：键 `turnBoundary` 的**注册归驱动层的硬化模块**（方案 §4.6 末两行），
//! 所以注册表不自己注册它 —— 它持有的投影句柄由注册方交给 [AgentRegistry::set_turn_boundary_handle]；
//! 没交句柄时按**同一份 fold** 从会话日志现折（[crate::agent::projection::fold_turn_boundary]，与投影定义
//! 共用 `apply`，不是第二份实现）。

use std::cell::{Cell, RefCell};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::{Context, CordisError, Disposer, LocalBoxFuture, Logger, Plugin, ServiceKey};
use serde_json::Value;

use crate::agent::events::{agent_events, AgentEventChain};
use crate::agent::model_selection::AgentModel;
use crate::agent::projection::{fold_turn_boundary, TURN_BOUNDARY_PROJECTION_KEY};
use crate::agent::values::{
    AgentCancelCause, AgentInbox, AgentMaintenance, AgentOptions, AgentStatus, InboxTarget,
    LiveOptions, SessionStartSource, TurnBoundaryProjection, AGENT_INVALID_OPTIONS,
    NO_AGENT_FACTORY_MESSAGE,
};
use crate::cancel::CancelToken;
use crate::error::{DshError, ErrorCode};
use crate::session::{SessionEvent, SessionHeaderMeta, SessionId, SessionLogOffset, SessionSeq};
use crate::session_data::SessionData;
use crate::session_persistence::ParentSource;
use crate::session_projection::ProjectionHandle;
use crate::session_store::Session;
use crate::values::UserMessage;

/// 服务键：`agents`（§6.2）。[AgentRegistry] 是它的提供方（[AgentRegistryPlugin]）。
pub const AGENTS: ServiceKey<AgentRegistry> = ServiceKey::new("agents");

/// `agent-registry` 插件：把 [AgentRegistry] 装进 `ctx`（服务键 [AGENTS]）。
///
/// 只提供注册表本身；工厂由驱动插件在它自己的 setup 里用 [AgentRegistry::set_factory] 挂上
/// （方案 §6.6）。
#[derive(Debug, Clone, Copy, Default)]
pub struct AgentRegistryPlugin;

impl Plugin for AgentRegistryPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        "agent-registry"
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let registry = Rc::new(AgentRegistry::new(&ctx));
            let _ = ctx.provide(AGENTS, registry)?;
            Ok(())
        })
    }
}

// ---- 契约面（§6.1 / §6.14）----

/// Agent 的**契约面**（方案 §6.1，v1.3）：消费者与驱动之间的**唯一**接口。
///
/// 15 个方法逐条照 §6.1；默认驱动（驱动层的 `ReactLoopAgent`，T3）是它的一个实现，自写
/// agent-loop 只要实现这 15 个方法（§6.14 必须做的第 1 项）。[Agent] = `Rc<dyn AgentFace>`，
/// 注册表 / 事件载荷 / 消费方一律用它 —— **换 driver 不改契约、不改消费方**。
///
/// **为什么是对象安全形态**（两处与 §6.1 的字面差，都不改语义）：
///
/// 1. `inbox()` 回 `Rc<dyn AgentInbox>`：方案写的是 `inbox() -> LoopInbox`，但 `LoopInbox` 在
///    驱动层模块（T2），而 `agent` 不引驱动层（§4.2 规则 1）—— 命令面由契约层的
///    [AgentInbox] 定形（签名逐条照 §6.4），`LoopInbox` 实现它；
///
/// 2. `run_maintenance` 收 [AgentMaintenance]（类型擦成回 `Result<(), DshError>`）：泛型方法没有
///    对象安全，而契约面必须以 `Rc<dyn AgentFace>` 存在；任务的**错误原样保留**。
///
/// `dispose` **不在**契约面上（§4.7 接口隔离：`dispose` 只在 [AgentHandle]）。
pub trait AgentFace {
    /// 身份（恒等于它的会话身份：`agent.id() == agent.session().id()`，上游同款）。
    fn id(&self) -> SessionId;

    /// 它驱动的那条会话（它的日志是落盘真值源）。
    fn session(&self) -> Rc<Session>;

    /// 当前的路由与输出控制**快照**（活取值经 [LiveOptions] 每读一次取一次；不校验）。
    fn options(&self) -> AgentOptions;

    /// 模型选择面（[AgentModel]）：`current` 读下一个 step 的选择，`select` 落一条 `model/selection`。
    fn model(&self) -> AgentModel;

    /// inbox 命令面（[AgentInbox]：§6.4 的 7 个命令 + 3 个内部命令）。
    fn inbox(&self) -> Rc<dyn AgentInbox>;

    /// 当前生命周期状态（只有 `idle` / `running`；dispose 不是第三个）。
    fn status(&self) -> AgentStatus;

    /// 它的**作用域子 Context**：消费者拿它注册监听者（作用域与生命周期天然对齐）。
    fn ctx(&self) -> &Context;

    /// 排队到 `next-turn` 并**立刻起驱动**（`wake_driver`，§6.13）。
    fn followup(&self, message: UserMessage);

    /// 排队到 `next-step` 并**立刻起驱动**（§6.13）。
    fn steer(&self, message: UserMessage);

    /// 排队到 `next-step`，**不唤醒**（下一条已开的步会把它带上）。
    fn inject(&self, message: UserMessage);

    /// 按目标队列送一条消息；`wakeup` 决定是否立刻起驱动（§6.13 的 latch 规则看它）。
    fn send(&self, message: UserMessage, target: InboxTarget, wakeup: bool);

    /// 队列有活就起驱动（对已收敛的 agent 是空操作；§6.13）。
    fn wake(&self);

    /// 清队列（除非 `keep_inbox`）再取消活动令牌（§6.10：单令牌、不换令牌）。
    fn cancel(&self, cause: AgentCancelCause, keep_inbox: bool);

    /// 等当前活动**收敛**（§6.13）：**不发起执行**、跟着替换工作走；端口缺席时兜底 inline 驱动一次。
    fn when_idle(&self) -> LocalBoxFuture<'static, ()>;

    /// 从真空闲起跑一次维护任务（§6.13 / §7.5）：带它自己的取消令牌；期间 `status` 仍报 `idle`；
    /// 任务结算后立刻提交排队好的活；任务的错误**原样保留**。
    fn run_maintenance(
        &self,
        task: AgentMaintenance,
    ) -> LocalBoxFuture<'static, Result<(), DshError>>;
}

/// 契约面的句柄类型（§6.1）：注册表 / 事件载荷 / 消费方一律用它（**不是**具体实现类型）。
pub type Agent = Rc<dyn AgentFace>;

/// 两个 [Agent] 是不是同一个（`Rc` 同一性）：事件载荷里的 `agent` 字段与注册表里那个句柄按它判
/// （账本 P106-B9 的判据）。
pub fn agents_same(left: &Agent, right: &Agent) -> bool {
    Rc::ptr_eq(left, right)
}

/// 一个 Agent 的状态位（`idle` / `running`；**dispose 不是第三个**）。
///
/// 换状态走 [AgentStatusCell::set]：只在真的变了的时候发一条 `agent/status`（I11 —— 一次 turn
/// 起止恰两条）。契约面（[AgentFace::status]）与驱动共用这一份，别各写一套。
#[derive(Debug)]
pub struct AgentStatusCell {
    status: Cell<AgentStatus>,
}

impl AgentStatusCell {
    /// 初始状态：`idle`。
    pub fn new() -> Self {
        AgentStatusCell {
            status: Cell::new(AgentStatus::Idle),
        }
    }

    /// 当前状态。
    pub fn get(&self) -> AgentStatus {
        self.status.get()
    }

    /// 换状态：先写状态位，再在**真的变了**时发一条 `agent/status`（监听者读到的
    /// `agent.status()` 是新值）。回 `true` 表示真的发了。
    pub fn set(&self, chain: &Rc<AgentEventChain>, agent: &Agent, next: AgentStatus) -> bool {
        if self.status.get() == next {
            return false;
        }
        self.status.set(next);
        agent_events(chain, agent).emit_status(next);
        true
    }
}

impl Default for AgentStatusCell {
    fn default() -> Self {
        Self::new()
    }
}

// ---- 句柄（§6.1）----

/// 拆解闭包：一次性的（`dispose` 只跑它一次；以后每次 `dispose` 都等这次的结果）。
pub type AgentTeardown = Box<dyn FnOnce() -> LocalBoxFuture<'static, Result<(), DshError>>>;

/// 一份拆解的一次性共享态（`dispose` 幂等 + 每次调用都等同一份收敛）。
#[derive(Default)]
struct DisposeShared {
    teardown: RefCell<Option<AgentTeardown>>,
    future: RefCell<Option<LocalBoxFuture<'static, Result<(), DshError>>>>,
    outcome: RefCell<Option<Result<(), DshError>>>,
    waiters: RefCell<Vec<Waker>>,
}

/// 消费者的拆解句柄（§6.1）：`AgentHandle { agent, dispose }`。
///
/// `dispose` **幂等**：第一次调用跑拆解闭包并把结果记下来，之后每次调用都回**同一份**结果
/// （挂起的那次也一样 —— 后来者在同一个 future 上等，不重跑拆解）；失败原样上抛（账本 P106-B2）。
pub struct AgentHandle {
    agent: Agent,
    shared: Rc<DisposeShared>,
}

impl fmt::Debug for AgentHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentHandle")
            .field("agent", &self.agent.id())
            .finish_non_exhaustive()
    }
}

impl Clone for AgentHandle {
    fn clone(&self) -> Self {
        AgentHandle {
            agent: Rc::clone(&self.agent),
            shared: Rc::clone(&self.shared),
        }
    }
}

impl AgentHandle {
    /// 造一个句柄：`agent` 是它拥有的是谁，`teardown` 是要怎么拆（`dispose` 第一次调用时跑它）。
    pub fn new(
        agent: Agent,
        teardown: impl FnOnce() -> LocalBoxFuture<'static, Result<(), DshError>> + 'static,
    ) -> Self {
        AgentHandle {
            agent,
            shared: Rc::new(DisposeShared {
                teardown: RefCell::new(Some(Box::new(teardown))),
                future: RefCell::new(None),
                outcome: RefCell::new(None),
                waiters: RefCell::new(Vec::new()),
            }),
        }
    }

    /// 这个句柄拥有的那个 Agent（`ctx.agents.get(id)` 拿到的也是同一个句柄面）。
    pub fn agent(&self) -> &Agent {
        &self.agent
    }

    /// 拿走它拥有的那个 Agent（不拆解）。
    pub fn into_agent(self) -> Agent {
        self.agent
    }

    /// 拆解这个 Agent（幂等；每次调用都等同一份收敛，失败原样上抛）。
    pub fn dispose(&self) -> LocalBoxFuture<'static, Result<(), DshError>> {
        Box::pin(DisposeFuture {
            shared: Rc::clone(&self.shared),
        })
    }
}

struct DisposeFuture {
    shared: Rc<DisposeShared>,
}

impl Future for DisposeFuture {
    type Output = Result<(), DshError>;

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        poll_dispose(&self.shared, cx)
    }
}

/// 在共享态上推进一步：没开跑就先开跑；跑完了把结果记下来并唤醒所有等待者。
fn poll_dispose(
    shared: &Rc<DisposeShared>,
    cx: &mut TaskContext<'_>,
) -> Poll<Result<(), DshError>> {
    if let Some(outcome) = shared.outcome.borrow().clone() {
        return Poll::Ready(outcome);
    }
    {
        let Ok(mut future_slot) = shared.future.try_borrow_mut() else {
            // 另一个 dispose 正在同一个 future 上（单线程里只可能是重入）：排队等它唤醒。
            shared.waiters.borrow_mut().push(cx.waker().clone());
            return Poll::Pending;
        };
        if future_slot.is_none() {
            if let Some(teardown) = shared.teardown.borrow_mut().take() {
                *future_slot = Some(teardown());
            }
        }
    }
    let Ok(mut future_slot) = shared.future.try_borrow_mut() else {
        shared.waiters.borrow_mut().push(cx.waker().clone());
        return Poll::Pending;
    };
    let Some(future) = future_slot.as_mut() else {
        // 拆解闭包已被取走但 future 不在、结果也没记下：内部不变量破了，按「已完成」收场。
        return Poll::Ready(Ok(()));
    };
    let outcome = match future.as_mut().poll(cx) {
        Poll::Ready(outcome) => outcome,
        Poll::Pending => {
            drop(future_slot);
            shared.waiters.borrow_mut().push(cx.waker().clone());
            return Poll::Pending;
        }
    };
    *shared.outcome.borrow_mut() = Some(outcome.clone());
    future_slot.take();
    drop(future_slot);
    for waker in shared.waiters.borrow_mut().drain(..) {
        waker.wake();
    }
    Poll::Ready(outcome)
}

// ---- 创建入参（§6.1 / §5.4） ----

/// `setup` 在**公告之前**的那一步（上游 `AgentSetupCommit`）：需要在校验与发布同一个提交点上检查的
/// 东西放在这里；`commit` 回 `Err` ⇒ 未公告的 Agent 整个回滚。
pub struct AgentSetupCommit {
    commit: Box<dyn FnOnce() -> Result<(), DshError>>,
}

impl fmt::Debug for AgentSetupCommit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentSetupCommit").finish_non_exhaustive()
    }
}

impl AgentSetupCommit {
    /// 造一个同步提交点。
    pub fn new(commit: impl FnOnce() -> Result<(), DshError> + 'static) -> Self {
        AgentSetupCommit {
            commit: Box::new(commit),
        }
    }

    /// 校验并提交（在发布 Agent 的紧前面调）。
    ///
    /// # Errors
    ///
    /// 回调自己的错：发布必须把未公告的 Agent 回滚掉。
    pub fn commit(self) -> Result<(), DshError> {
        (self.commit)()
    }
}

/// 未公告 Agent 的组装回调（上游 `AgentSetup`）：`session/created` 之后跑，可以回一个同步提交点。
///
/// 拿到的第一个参数是这个 Agent 的作用域子 Context，第二个是还没公告的那个 Agent。
/// `setup` 或 `commit` 失败 ⇒ 往作用域外回滚，但**已经写进会话的事件保留**（§7.1）。
pub type AgentSetup = Rc<
    dyn Fn(&Context, &Agent) -> LocalBoxFuture<'static, Result<Option<AgentSetupCommit>, DshError>>,
>;

/// 三条创建路径共有的入参（§5.4）。
#[derive(Clone, Default)]
pub struct AgentStartOptions {
    /// 路由与输出控制的活取值面。
    pub agent_options: Option<LiveOptions>,
    /// 组装回调（`session/created` 之后、公告之前）。
    pub setup: Option<AgentSetup>,
    /// 取消令牌：取消获取与 setup（拿到的句柄与它的取消无关）。
    pub cancel: Option<CancelToken>,
}

impl fmt::Debug for AgentStartOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentStartOptions")
            .field("agent_options", &self.agent_options.is_some())
            .field("setup", &self.setup.is_some())
            .field("cancel", &self.cancel)
            .finish()
    }
}

/// 起一个**空会话**并入册（§5.4 / §7.1 的 `create`）。
///
/// `create` 只起空会话：`meta.is_seeded` / [CreateAgentOptions::inherited_event_count] /
/// [CreateAgentOptions::parent_source] 三个历史输入出现即拒 `AGENT_INVALID_OPTIONS`
/// （要导入或分叉历史用 [AgentRegistry::create_from_data]；账本 P106-B6）。
#[derive(Clone, Default)]
pub struct CreateAgentOptions {
    /// 会话身份（缺省 ⇒ 注册表分配一个，并走 P1-01 的 `SessionId` 校验）。
    pub id: Option<SessionId>,
    /// 初始会话头（`cwd` / `agentPreset` / `parentSession` / `origin` / `delegationDepth` 五项；
    /// `is_seeded` 出现即拒）。
    pub meta: Option<SessionHeaderMeta>,
    /// 三条创建路径共有的入参。
    pub start: AgentStartOptions,
    /// 继承前缀长度（`create` 上出现即拒 `AGENT_INVALID_OPTIONS`）。
    pub inherited_event_count: Option<SessionLogOffset>,
    /// fork 的父来源（`create` 上出现即拒 `AGENT_INVALID_OPTIONS`）。
    pub parent_source: Option<ParentSource>,
}

impl fmt::Debug for CreateAgentOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateAgentOptions")
            .field("id", &self.id)
            .field("meta", &self.meta)
            .field("start", &self.start)
            .field("inherited_event_count", &self.inherited_event_count)
            .field("has_parent_source", &self.parent_source.is_some())
            .finish()
    }
}

/// 复开一个已存会话（§5.4 / §7.1 的 `resume`）：**只有一个 id 来源**，不出现第二个。
#[derive(Clone)]
pub struct ResumeAgentOptions {
    /// 要复开（写模式）的那个已存会话。
    pub resume_session_id: SessionId,
    /// 三条创建路径共有的入参。
    pub start: AgentStartOptions,
}

impl fmt::Debug for ResumeAgentOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResumeAgentOptions")
            .field("resume_session_id", &self.resume_session_id)
            .field("start", &self.start)
            .finish()
    }
}

/// 交给工厂的一次创建请求（上游 `AgentStartRequest`）：**恰好一个**会话来源 + 调用方的入参。
#[derive(Clone)]
pub enum AgentStartRequest {
    /// 起一个空会话（来源已校验、id 已定）。
    Create {
        /// 会话身份（显式给的或注册表分配的）。
        session_id: SessionId,
        /// 已校验过的会话头（历史输入不会有：那三项在 `create` 上被拒过）。
        meta: Option<SessionHeaderMeta>,
        /// 共有的入参。
        start: AgentStartOptions,
    },
    /// 接管调用方给的已写数据（入场即接管所有权，失败也关）。
    Data {
        /// 调用方给的、还没用来构造过 `Session` 的可写数据。
        data: Rc<dyn SessionData>,
        /// 共有的入参。
        start: AgentStartOptions,
    },
    /// 复开一个已存会话（来源 = `resume`）。
    Resume {
        /// 已存会话身份。
        session_id: SessionId,
        /// 共有的入参。
        start: AgentStartOptions,
    },
}

impl fmt::Debug for AgentStartRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AgentStartRequest::Create {
                session_id,
                meta,
                start,
            } => f
                .debug_struct("AgentStartRequest::Create")
                .field("session_id", session_id)
                .field("meta", meta)
                .field("start", start)
                .finish(),
            AgentStartRequest::Data { data, start } => f
                .debug_struct("AgentStartRequest::Data")
                .field("session", &data.header().id)
                .field("start", start)
                .finish(),
            AgentStartRequest::Resume { session_id, start } => f
                .debug_struct("AgentStartRequest::Resume")
                .field("session_id", session_id)
                .field("start", start)
                .finish(),
        }
    }
}

/// 驱动侧注册的创建工厂（§6.2 / §6.14 / 上游 `AgentFactory`）。
///
/// 工厂负责 §7.1 的创建序：取数据 → 备会话 → 造驱动器与作用域子 Context → 进 `SessionStore` →
/// 公告 `session/created` → 恢复中断 claim → `setup` → 可选 `commit` → [AgentRegistry::enter] →
/// [AgentRegistry::announce] → 放行队列；任一步失败按逆序拆解、原错上抛、队列不跑。
///
/// **换 driver = 换工厂**：默认 loop（驱动层模块，T3）与自写 loop 都是它的实现；自写的实现回
/// 自己的 [AgentFace]（§6.14）。
pub trait AgentFactory {
    /// 走完一次创建 / 恢复，返回消费者拥有的句柄。
    fn start(
        &self,
        owner_ctx: Context,
        request: AgentStartRequest,
    ) -> LocalBoxFuture<'static, Result<AgentHandle, DshError>>;
}

// ---- 注册表 ----

/// `enter` 的返回值：**单次、绑死那一个条目**的摘除能力（§6.2 / D-P1-06-06）。
#[derive(Clone)]
pub struct DetachFn {
    run: Rc<dyn Fn()>,
}

impl fmt::Debug for DetachFn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DetachFn").finish_non_exhaustive()
    }
}

impl DetachFn {
    /// 摘掉那一个条目（摘两次无副作用；在 `agent/created` 的 serial 派发期间到达的请求**延后**到
    /// 派发结算后执行）。
    pub fn detach(&self) {
        (self.run)();
    }
}

/// 一条注册过的 Agent 的生命周期状态（上游 `AgentEntry`）。
struct AgentEntry {
    agent: Agent,
    announced: Cell<bool>,
    announcing: Cell<bool>,
    detach_requested: Cell<bool>,
    detached: Cell<bool>,
}

/// 活 Agent 的注册表（服务键 [AGENTS] = `agents`；§6.2）。
///
/// 谁是活的：`get` / `list` 只看注册表；创建与驱动由工厂给（[AgentRegistry::set_factory]）。
pub struct AgentRegistry {
    ctx: Context,
    chain: Rc<AgentEventChain>,
    logger: Logger,
    entries: RefCell<Vec<Rc<AgentEntry>>>,
    factory: Rc<RefCell<Option<Rc<dyn AgentFactory>>>>,
    turn_boundary: RefCell<Option<ProjectionHandle<TurnBoundaryProjection>>>,
    next_agent_id: Cell<u64>,
}

impl fmt::Debug for AgentRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentRegistry")
            .field("live", &self.entries.borrow().len())
            .field("has_factory", &self.factory.borrow().is_some())
            .field(
                "turn_boundary_handle",
                &self.turn_boundary.borrow().is_some(),
            )
            .finish()
    }
}

impl AgentRegistry {
    /// 造一张空表：事件链从 `ctx` 取日志门面（`ctx.logger("agent")`）。
    pub fn new(ctx: &Context) -> Self {
        AgentRegistry {
            ctx: ctx.clone(),
            chain: Rc::new(AgentEventChain::new(ctx)),
            logger: ctx.logger("agent"),
            entries: RefCell::new(Vec::new()),
            factory: Rc::new(RefCell::new(None)),
            turn_boundary: RefCell::new(None),
            next_agent_id: Cell::new(1),
        }
    }

    /// 事件链（消费者 / 驱动从这里挂监听者）。
    pub fn events(&self) -> &Rc<AgentEventChain> {
        &self.chain
    }

    /// 注册表的事件链（别名，给工厂用）。
    pub fn chain(&self) -> &Rc<AgentEventChain> {
        &self.chain
    }

    /// 挂上 `turnBoundary` 投影句柄（**注册归驱动层的硬化模块**，方案 §4.6；它注册完把句柄交给
    /// 这里，[AgentRegistry::turn_boundary_of] 就走 `ProjectionHandle::state_of` 这一层薄函数）。
    pub fn set_turn_boundary_handle(&self, handle: ProjectionHandle<TurnBoundaryProjection>) {
        *self.turn_boundary.borrow_mut() = Some(handle);
    }

    /// 读一个会话里记录的回合 / 步边界（§5.3 / 上游 `turnBoundaryOf`）。
    ///
    /// 有投影句柄就按句柄读（`ProjectionHandle::state_of`，§5.3 的薄函数）；没交句柄、或句柄读不出
    /// （例如状态注册已释放）时按**同一份 fold** 从日志现折 —— 两条路共用
    /// [crate::agent::projection::apply_turn_boundary]，不另写实现。
    pub fn turn_boundary_of(&self, session: &Session) -> TurnBoundaryProjection {
        let view = session.readonly_view();
        if let Some(handle) = self.turn_boundary.borrow().as_ref() {
            if handle.key() == TURN_BOUNDARY_PROJECTION_KEY {
                if let Ok(state) = handle.state_of(view.as_ref()) {
                    return (*state).clone();
                }
            }
        }
        fold_turn_boundary(&all_events(session))
    }

    /// 注册创建工厂（§6.2 / §6.14 / 上游 `setFactory`）：**唯一注册、重复即拒**。
    ///
    /// 回的 [Disposer] **卸载时先拆活句柄、再摘工厂**（§6.2；在线换 driver 会打断正在跑的会话，
    /// 上游同口径）：先把注册表里的活条目逐个摘掉（公告过的各发一条 `agent/disposed`，顺序 = 注册序），
    /// 再清掉工厂槽。所以「换一个 driver」= 不装默认的 agent-loop，或先卸它再装自己的。
    ///
    /// # Errors
    ///
    /// `session.already_attached`：已经有一个工厂在册（文本 `an agent factory is already registered`；
    /// 账本 P106-B33 的判据）。
    pub fn set_factory(
        self: &Rc<Self>,
        factory: Rc<dyn AgentFactory>,
    ) -> Result<Disposer, DshError> {
        {
            let mut slot = self.factory.borrow_mut();
            if slot.is_some() {
                return Err(DshError::new(
                    ErrorCode::AlreadyAttached,
                    "an agent factory is already registered",
                ));
            }
            *slot = Some(factory);
        }
        let slot = Rc::clone(&self.factory);
        let registry = Rc::clone(self);
        Ok(Disposer::from_fn(move || {
            registry.detach_all_live();
            *slot.borrow_mut() = None;
        }))
    }

    /// 摘掉全部活条目（`set_factory` 的卸载序第一步：先拆活句柄；注册序、逐个摘）。
    fn detach_all_live(&self) {
        let live: Vec<Rc<AgentEntry>> = self.entries.borrow().clone();
        for entry in live {
            self.detach_entry(&entry);
        }
    }

    fn require_factory(&self) -> Result<Rc<dyn AgentFactory>, DshError> {
        self.factory
            .borrow()
            .clone()
            .ok_or_else(|| DshError::new(ErrorCode::DataUnavailable, NO_AGENT_FACTORY_MESSAGE))
    }

    /// 起一个**空会话**并入册（§6.2 / §7.1）：校验 meta 与三个历史输入 → 定 id → 委派工厂。
    ///
    /// # Errors
    ///
    /// `session.header_invalid`（`AGENT_INVALID_OPTIONS`：给了 history 输入）、
    /// `session.data_unavailable`（没有工厂）、以及工厂自己的失败（原样上抛）。
    pub fn create(
        self: &Rc<Self>,
        options: CreateAgentOptions,
    ) -> LocalBoxFuture<'static, Result<AgentHandle, DshError>> {
        let registry = Rc::clone(self);
        Box::pin(async move {
            let meta = fresh_session_meta(&options)?;
            let session_id = match options.id.clone() {
                Some(id) => SessionId::new(id.as_str())?,
                None => registry.allocate_id()?,
            };
            let factory = registry.require_factory()?;
            let request = AgentStartRequest::Create {
                session_id,
                meta,
                start: options.start,
            };
            factory.start(registry.ctx.clone(), request).await
        })
    }

    /// 复开一个已存会话并入册（§6.2 / §7.1）：来源 = `resume`。
    ///
    /// # Errors
    ///
    /// `session.data_unavailable`（没有工厂）、以及工厂自己的失败（原样上抛）。
    pub fn resume(
        self: &Rc<Self>,
        options: ResumeAgentOptions,
    ) -> LocalBoxFuture<'static, Result<AgentHandle, DshError>> {
        let registry = Rc::clone(self);
        Box::pin(async move {
            let factory = registry.require_factory()?;
            let request = AgentStartRequest::Resume {
                session_id: options.resume_session_id,
                start: options.start,
            };
            factory.start(registry.ctx.clone(), request).await
        })
    }

    /// 接管调用方给的已写数据并入册（§6.2 / §7.1）：**入场即接管所有权 —— 失败也关**。
    ///
    /// 没有工厂 / 工厂拒绝时把数据关掉（关失败只记一条 warn），再把**原错**照抛。
    pub fn create_from_data(
        self: &Rc<Self>,
        data: Rc<dyn SessionData>,
        options: AgentStartOptions,
    ) -> LocalBoxFuture<'static, Result<AgentHandle, DshError>> {
        let registry = Rc::clone(self);
        Box::pin(async move {
            let outcome = match registry.require_factory() {
                Ok(factory) => {
                    factory
                        .start(
                            registry.ctx.clone(),
                            AgentStartRequest::Data {
                                data: Rc::clone(&data),
                                start: options,
                            },
                        )
                        .await
                }
                Err(err) => Err(err),
            };
            match outcome {
                Ok(handle) => Ok(handle),
                Err(err) => {
                    if let Err(close_err) = data.close().await {
                        registry.logger.warn(format!(
                            "agent create_from_data: closing the rejected Session failed: {close_err}"
                        ));
                    }
                    Err(err)
                }
            }
        })
    }

    /// 找一个活条目（§6.2）。
    pub fn get(&self, id: &SessionId) -> Option<Agent> {
        self.entries
            .borrow()
            .iter()
            .find(|entry| entry.agent.id() == *id)
            .map(|entry| Rc::clone(&entry.agent))
    }

    /// 全部活条目，**按注册序**（§6.2；账本 P106-B1 的判据）。
    pub fn list(&self) -> Vec<Agent> {
        self.entries
            .borrow()
            .iter()
            .map(|entry| Rc::clone(&entry.agent))
            .collect()
    }

    /// 未公告的入场（§6.2）：回一个单次、绑死这个条目的摘除能力。
    ///
    /// # Errors
    ///
    /// `session.store_duplicate_id`：同 id 已经有一个活条目（`agent "<id>" is already registered`）。
    pub fn enter(self: &Rc<Self>, agent: Agent) -> Result<DetachFn, DshError> {
        let id = agent.id();
        if self.get(&id).is_some() {
            return Err(DshError::new(
                ErrorCode::StoreDuplicateId,
                format!(r#"agent "{id}" is already registered"#),
            ));
        }
        let entry = Rc::new(AgentEntry {
            agent,
            announced: Cell::new(false),
            announcing: Cell::new(false),
            detach_requested: Cell::new(false),
            detached: Cell::new(false),
        });
        self.entries.borrow_mut().push(Rc::clone(&entry));
        let registry = Rc::clone(self);
        Ok(DetachFn {
            run: Rc::new(move || registry.detach_entry(&entry)),
        })
    }

    /// 摘掉一个条目（§6.2 / 上游 `detachEntered`）：公告期内的请求延后到 serial 派发结算后；
    /// 没公告过的条目摘除**不发** `agent/disposed`；旧能力摘不掉后来同 id 的新条目（按条目身份比）。
    fn detach_entry(&self, entry: &Rc<AgentEntry>) {
        if entry.detached.get() {
            return;
        }
        if entry.announcing.get() {
            entry.detach_requested.set(true);
            return;
        }
        entry.detached.set(true);
        entry.detach_requested.set(false);
        self.entries
            .borrow_mut()
            .retain(|existing| !Rc::ptr_eq(existing, entry));
        if !entry.announced.get() {
            return;
        }
        agent_events(&self.chain, &entry.agent).emit_disposed();
    }

    /// 公告一个已经 `enter` 过的 Agent（§6.2）：`agent/created` 的 serial 派发，等完才回。
    ///
    /// # Errors
    ///
    /// `session.not_live`（不是这个 id 的那个活条目）、`session.already_announced`（公告过 / 正在公告，
    /// 含创建监听者里的重入调用）、以及**监听者的第一个 `Err`**（原样上抛，后面的监听者被跳过）。
    pub fn announce(
        self: &Rc<Self>,
        agent: &Agent,
        source: SessionStartSource,
        cancel: Option<CancelToken>,
    ) -> LocalBoxFuture<'static, Result<(), DshError>> {
        let registry = Rc::clone(self);
        let agent = Rc::clone(agent);
        Box::pin(async move {
            let candidate = registry
                .entries
                .borrow()
                .iter()
                .find(|entry| agents_same(&entry.agent, &agent))
                .cloned();
            let Some(entry) = candidate else {
                return Err(DshError::new(
                    ErrorCode::NotLive,
                    format!(r#"agent "{}" is not live in this registry"#, agent.id()),
                ));
            };
            if entry.announced.get() || entry.announcing.get() {
                return Err(DshError::new(
                    ErrorCode::AlreadyAnnounced,
                    format!(r#"agent "{}" was already announced"#, agent.id()),
                ));
            }
            // 派发前先标记：创建监听者里的重入不能造出第二条生命周期边；摘除仍要配对一条已经部分
            // 投出去的第一条边。
            entry.announcing.set(true);
            entry.announced.set(true);
            let outcome = agent_events(&registry.chain, &entry.agent)
                .serial_created(source, cancel)
                .await;
            entry.announcing.set(false);
            if entry.detach_requested.get() {
                registry.detach_entry(&entry);
            }
            outcome
        })
    }

    /// 分配一个新的会话 / Agent 身份（走 P1-01 的 `SessionId` 校验）。
    fn allocate_id(&self) -> Result<SessionId, DshError> {
        let next = self.next_agent_id.get();
        self.next_agent_id.set(next + 1);
        SessionId::new(format!("agent-{next}"))
    }
}

/// `create` 只起空会话（上游 `freshSessionMeta`）：三个历史输入任意一个出现即拒。
fn fresh_session_meta(options: &CreateAgentOptions) -> Result<Option<SessionHeaderMeta>, DshError> {
    let seeded = options.meta.as_ref().is_some_and(|meta| meta.is_seeded);
    if seeded || options.parent_source.is_some() || options.inherited_event_count.is_some() {
        return Err(DshError::new(
            ErrorCode::HeaderInvalid,
            format!(
                "ctx.agents.create() starts an empty Session. Use ctx.agents.create_from_data() to import or fork history ({AGENT_INVALID_OPTIONS})"
            ),
        ));
    }
    Ok(options.meta.clone())
}

/// 一个会话的完整日志（`turn_boundary_of` 的回退读法用；同步，不引异步驱动）。
fn all_events(session: &Session) -> Vec<Rc<SessionEvent>> {
    let total = session.seq().get();
    (0..total)
        .filter_map(|raw| session.event_at(SessionSeq::new(raw)))
        .collect()
}
