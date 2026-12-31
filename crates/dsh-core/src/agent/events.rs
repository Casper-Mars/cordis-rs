//! `agent/*` 的产品层钩子链与事件声明（方案 §4.1 / §6.3；账本 P106-B3 / B4 / B9 的断言面）。
//!
//! **不是内核事件总线**（D-P1-06-02 / 账本 §10 例外 E1）：事件名与载荷逐字同上游 `e018ed8`，
//! 载体是本文件的 [`AgentEventChain`]（`cordis-core` 的 `ctx.on` 收不到 `agent/*`）。
//!
//! 三种派发模式（写死，别猜）：
//!
//! | 模式 | 回调形状 | 语义 |
//! |---|---|---|
//! | emit | 同步 `Fn(&Payload)`（回 `()`） | 逐个调；**一个监听者的 panic 被吞进日志**（不能否决生命周期、也不能饿死后面的观察者） |
//! | serial | `Fn(&Payload) -> LocalBoxFuture<Result<(), DshError>>` | **按注册序等完**；第一个 `Err` 即 bail 并上抛（后面的监听者被跳过） |
//! | waterfall | `Fn(&Payload, Next<T>) -> LocalBoxFuture<T>` | `next()` 是链尾默认；监听者可以不调 `next()` 直接回值 |
//!
//! **注册挂到注册方的 fiber 上**（§6.3 写死第 4 条）：每个 `on_*` 都走 `ctx.effect`（先例：
//! `session_store::dispatch`），所以**注册方 fiber 卸载 / HMR 重载时监听者自动摘除**（不留在表里被
//! 调第二遍），返回的 `Disposer` 也能提前摘。注册在已 dispose / 正在卸载的 ctx 上会被拒
//! （`lifecycle.inactive_effect`），且**不会进表**（`add` 在 `ctx.effect` 的 init 闭包里）。
//!
//! **作用域过滤**：监听者的作用域在**注册时**取（`scope_of(ctx)`；`None` = 全收），派发时拿它与目标的
//! `ScopeKey` 过 [`crate::scope::scope_admits`]（这里的「目标」= 那个 Agent 的作用域键 —— 它与这个
//! Agent 的 `SessionId` 一一对应；契约面不把作用域键放进 15 个方法，派发时从
//! `agent.ctx()` 的作用域注解读 —— `scope_of`，与注册侧同一份）。
//! 一个 Agent 的作用域监听者只收这一个 Agent 的事件；根作用域注册的监听者全收。
//!
//! **一个 Agent 的 `agent` 字段与作用域键不可能分叉**：[`agent_events`] 把两者绑成一份派发器
//! （上游 `dispatch.ts` 的同一条约束），它注入 `agent` 字段、并把这个 Agent 的键当派发目标。
//!
//! **E7（`agent/paused` / `agent/resumed`）**：事件名已声明（[`AGENT_PAUSED_EVENT`] /
//! [`AGENT_RESUMED_EVENT`]），但本单元**不产**、也没有注册面（那两值由审批与问答触发，属 P1-09；
//! 载荷形状记在账本）。

use std::cell::{Cell, RefCell};
use std::fmt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;

use cordis_core::{Context, CordisError, Disposer, LocalBoxFuture, Logger};

use crate::agent::face::Agent;
use crate::agent::values::{
    AgentFailure, AgentStatus, AssistantStreamFrame, ModelSelection, PreStepDecision,
    RequestFinishAction, RequestFinishPayload, SessionStartSource,
};
use crate::cancel::CancelToken;
use crate::error::DshError;
use crate::scope::{scope_admits, scope_of, ScopeKey};
use crate::system_prompt::context::AssembleContext;
use crate::values::{CallConfig, UserMessage};

/// 事件名：`agent/disposed`（emit）。
pub const AGENT_DISPOSED_EVENT: &str = "agent/disposed";
/// 事件名：`agent/created`（serial）。
pub const AGENT_CREATED_EVENT: &str = "agent/created";
/// 事件名：`agent/status`（emit）。
pub const AGENT_STATUS_EVENT: &str = "agent/status";
/// 事件名：`agent/paused`（emit；本单元**不产**，E7 —— 只有名字）。
pub const AGENT_PAUSED_EVENT: &str = "agent/paused";
/// 事件名：`agent/resumed`（emit；本单元**不产**，E7 —— 只有名字）。
pub const AGENT_RESUMED_EVENT: &str = "agent/resumed";
/// 事件名：`agent/inbox/inserted`（emit）。
pub const AGENT_INBOX_INSERTED_EVENT: &str = "agent/inbox/inserted";
/// 事件名：`agent/inbox/claimed`（emit）。
pub const AGENT_INBOX_CLAIMED_EVENT: &str = "agent/inbox/claimed";
/// 事件名：`agent/inbox/discarded`（emit）。
pub const AGENT_INBOX_DISCARDED_EVENT: &str = "agent/inbox/discarded";
/// 事件名：`agent/pre-step`（waterfall）。
pub const AGENT_PRE_STEP_EVENT: &str = "agent/pre-step";
/// 事件名：`agent/request`（waterfall；**已弃用**，只许改 controls）。
pub const AGENT_REQUEST_EVENT: &str = "agent/request";
/// 事件名：`agent/request-finish`（waterfall）。
pub const AGENT_REQUEST_FINISH_EVENT: &str = "agent/request-finish";
/// 事件名：`agent/turn-stopping`（serial）。
pub const AGENT_TURN_STOPPING_EVENT: &str = "agent/turn-stopping";
/// 事件名：`agent/assistant-stream`（emit）。
pub const AGENT_ASSISTANT_STREAM_EVENT: &str = "agent/assistant-stream";
/// 事件名：`agent/error`（emit）。
pub const AGENT_ERROR_EVENT: &str = "agent/error";

/// `agent/created` 的载荷（serial，§6.3）：`{source, cancel?}` + 注入的 `agent`。
#[derive(Clone)]
pub struct AgentCreated {
    /// 新注册的那个 Agent（它的会话与 setup 都已完成）。
    pub agent: Agent,
    /// 这次创建 / 恢复的来源（本单元只产 `startup` / `resume`，E8）。
    pub source: SessionStartSource,
    /// 工厂初始化期间的取消令牌（给了才出现）。
    pub cancel: Option<CancelToken>,
}

/// `agent/disposed` 的载荷（emit，§6.3）。
#[derive(Clone)]
pub struct AgentDisposed {
    /// 被摘掉的那一个 Agent。
    pub agent: Agent,
}

/// `agent/status` 的载荷（emit，§6.3）。
#[derive(Clone)]
pub struct AgentStatusEvent {
    /// 状态翻转的那个 Agent。
    pub agent: Agent,
    /// 刚进入的状态（变换的目的地）。
    pub status: AgentStatus,
}

/// `agent/inbox/*` 三个通知的种类（§6.3）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InboxEvent {
    /// `agent/inbox/inserted`：一条消息进了 inbox。
    Inserted,
    /// `agent/inbox/claimed`：一条消息在它开着的 turn 里被认领出 inbox。
    Claimed,
    /// `agent/inbox/discarded`：一条消息被丢弃。
    Discarded,
}

impl InboxEvent {
    /// 三个事件名里对应的那一个。
    pub const fn event_name(self) -> &'static str {
        match self {
            InboxEvent::Inserted => AGENT_INBOX_INSERTED_EVENT,
            InboxEvent::Claimed => AGENT_INBOX_CLAIMED_EVENT,
            InboxEvent::Discarded => AGENT_INBOX_DISCARDED_EVENT,
        }
    }
}

/// `agent/inbox/inserted|claimed|discarded` 的载荷（emit，§6.3）。
#[derive(Clone)]
pub struct AgentInboxEvent {
    /// inbox 变了的那个 Agent。
    pub agent: Agent,
    /// 三个通知里的哪一个。
    pub kind: InboxEvent,
    /// 进 / 出 inbox 的那条消息。
    pub message: UserMessage,
    /// `claimed` 带的轮次号（另两个通知是 `None`）。
    pub turn: Option<u64>,
}

impl AgentInboxEvent {
    /// `inserted`。
    pub fn inserted(agent: Agent, message: UserMessage) -> Self {
        AgentInboxEvent {
            agent,
            kind: InboxEvent::Inserted,
            message,
            turn: None,
        }
    }

    /// `claimed`（带 owning turn）。
    pub fn claimed(agent: Agent, message: UserMessage, turn: u64) -> Self {
        AgentInboxEvent {
            agent,
            kind: InboxEvent::Claimed,
            message,
            turn: Some(turn),
        }
    }

    /// `discarded`。
    pub fn discarded(agent: Agent, message: UserMessage) -> Self {
        AgentInboxEvent {
            agent,
            kind: InboxEvent::Discarded,
            message,
            turn: None,
        }
    }
}

/// `agent/pre-step` 的载荷（waterfall，§6.3 / §6.7 第 5 步）。
#[derive(Clone)]
pub struct PreStepPayload {
    /// 提出这一步的 Agent。
    pub agent: Agent,
    /// 这一步从 inbox 认领到的消息。
    pub messages: Vec<UserMessage>,
    /// 将要拥有这一步的轮次号。
    pub turn: u64,
    /// 循环提出的步号。
    pub step: u64,
    /// 这个 turn 的取消令牌。
    pub cancel: CancelToken,
    /// 捕获到的这一步的选择（重试不重捕；缺省 effort 走适配器默认）。
    pub model_selection: ModelSelection,
}

/// `agent/request` 的载荷（waterfall，§6.3；**已弃用**，保留给既有监听者）。
#[derive(Clone)]
pub struct RequestPayload {
    /// 发出模型调用的 Agent。
    pub agent: Agent,
    /// 开着的轮次号。
    pub turn: u64,
    /// 这次请求属于哪一步。
    pub step: u64,
    /// 这个 turn 的取消令牌。
    pub cancel: CancelToken,
}

/// `agent/turn-stopping` 的载荷（serial，§6.3 / §6.13）。
#[derive(Clone)]
pub struct TurnStopping {
    /// 走到它停止边界的那个 Agent。
    pub agent: Agent,
    /// 即将闭合的轮次号。
    pub turn: u64,
    /// 这个 turn 的取消令牌。
    pub cancel: CancelToken,
}

/// `agent/assistant-stream` 的载荷（emit，§6.3）。
#[derive(Clone)]
pub struct AgentStreamPayload {
    /// 产出这一帧的那个 Agent。
    pub agent: Agent,
    /// 一帧 start / chunk / end。
    pub frame: AssistantStreamFrame,
}

/// `agent/error` 的载荷（emit，§6.3 / §11）。
#[derive(Clone)]
pub struct AgentErrorEvent {
    /// 出错的那个 Agent。
    pub agent: Agent,
    /// 失败浮现所在的轮次号。
    pub turn: u64,
    /// 失败浮现所在的步号。
    pub step: u64,
    /// 失败事实（原样：`LlmFailure` 或 `UNKNOWN` + 文本链，§5.5）。
    pub error: AgentFailure,
}

/// waterfall 的「下一环」句柄（§6.3 的 `Next<T>`）：链尾默认也装成同一个形状，
/// 监听者不需要知道自己是第几个。
pub struct Next<T: 'static> {
    run: Rc<dyn Fn() -> LocalBoxFuture<'static, T>>,
}

impl<T: 'static> Next<T> {
    fn new(run: Rc<dyn Fn() -> LocalBoxFuture<'static, T>>) -> Self {
        Next { run }
    }

    /// 走下一环（链尾 = 调用方给的终端）。
    pub fn call(&self) -> LocalBoxFuture<'static, T> {
        (self.run)()
    }
}

impl<T: 'static> Clone for Next<T> {
    fn clone(&self) -> Self {
        Next {
            run: Rc::clone(&self.run),
        }
    }
}

impl<T: 'static> fmt::Debug for Next<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Next").finish_non_exhaustive()
    }
}

type CreatedListener = dyn Fn(&AgentCreated) -> LocalBoxFuture<'static, Result<(), DshError>>;
type DisposedListener = dyn Fn(&AgentDisposed);
type StatusListener = dyn Fn(&AgentStatusEvent);
type InboxListener = dyn Fn(&AgentInboxEvent);
type PreStepListener =
    dyn Fn(&PreStepPayload, Next<PreStepDecision>) -> LocalBoxFuture<'static, PreStepDecision>;
type RequestListener =
    dyn Fn(&RequestPayload, Next<CallConfig>) -> LocalBoxFuture<'static, CallConfig>;
type RequestFinishListener = dyn Fn(
    &RequestFinishPayload,
    Next<RequestFinishAction>,
) -> LocalBoxFuture<'static, RequestFinishAction>;
type TurnStoppingListener = dyn Fn(&TurnStopping) -> LocalBoxFuture<'static, Result<(), DshError>>;
type ErrorListener = dyn Fn(&AgentErrorEvent);
type StreamListener = dyn Fn(&AgentStreamPayload);

/// waterfall 的终端形态（链尾默认也装成同一个形状：监听者不调 `next()` 时由它收场）。
pub type Terminal<P, T> = Rc<dyn Fn(&P) -> LocalBoxFuture<'static, T>>;
/// `agent/pre-step` waterfall 的终端（链尾默认：监听者不调 `next()` 时由它收场）。
pub type PreStepTerminal = Terminal<PreStepPayload, PreStepDecision>;
/// `agent/request` waterfall 的终端。
pub type RequestTerminal = Terminal<RequestPayload, CallConfig>;
/// `agent/request-finish` waterfall 的终端（默认回 `None` = 不重试）。
pub type RequestFinishTerminal = Terminal<RequestFinishPayload, RequestFinishAction>;

/// 一条注册过的监听者：它的 id（注册面回给调用方的摘除凭据）、注册时的作用域标记、回调。
struct Scoped<F: ?Sized> {
    id: u64,
    scope: Option<ScopeKey>,
    listener: Rc<F>,
}

/// 一种事件的监听表：按注册序存放，派发时按作用域准入过滤。
struct Slot<F: ?Sized> {
    entries: RefCell<Vec<Scoped<F>>>,
}

impl<F: ?Sized> Slot<F> {
    fn new() -> Self {
        Slot {
            entries: RefCell::new(Vec::new()),
        }
    }

    fn add(&self, id: u64, scope: Option<ScopeKey>, listener: Rc<F>) {
        self.entries.borrow_mut().push(Scoped {
            id,
            scope,
            listener,
        });
    }

    fn remove(&self, id: u64) {
        self.entries.borrow_mut().retain(|entry| entry.id != id);
    }

    fn admitted(&self, target: Option<&ScopeKey>) -> Vec<Rc<F>> {
        self.entries
            .borrow()
            .iter()
            .filter(|entry| scope_admits(entry.scope.as_ref(), target))
            .map(|entry| Rc::clone(&entry.listener))
            .collect()
    }

    fn len(&self) -> usize {
        self.entries.borrow().len()
    }
}

/// 十四个 `agent/*` 事件的产品层钩子链（§6.3）：三种派发模式 + 注册时取作用域 + 返回 `Disposer`。
///
/// 由 [`crate::agent::registry::AgentRegistry`] 持有；一处实现，`registry` / 驱动 / `inbox` 共用
/// （方案 §4.2 规则 5：跨层的事件派发只有这一处）。
pub struct AgentEventChain {
    logger: Logger,
    created: Slot<CreatedListener>,
    disposed: Slot<DisposedListener>,
    status: Slot<StatusListener>,
    inbox_inserted: Slot<InboxListener>,
    inbox_claimed: Slot<InboxListener>,
    inbox_discarded: Slot<InboxListener>,
    pre_step: Slot<PreStepListener>,
    request: Slot<RequestListener>,
    request_finish: Slot<RequestFinishListener>,
    turn_stopping: Slot<TurnStoppingListener>,
    assistant_stream: Slot<StreamListener>,
    error: Slot<ErrorListener>,
    next_id: Cell<u64>,
}

impl fmt::Debug for AgentEventChain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentEventChain")
            .field("created", &self.created.len())
            .field("disposed", &self.disposed.len())
            .field("status", &self.status.len())
            .field(
                "inbox",
                &(self.inbox_inserted.len()
                    + self.inbox_claimed.len()
                    + self.inbox_discarded.len()),
            )
            .field("pre_step", &self.pre_step.len())
            .field("request", &self.request.len())
            .field("request_finish", &self.request_finish.len())
            .field("turn_stopping", &self.turn_stopping.len())
            .field("assistant_stream", &self.assistant_stream.len())
            .field("error", &self.error.len())
            .finish()
    }
}

impl AgentEventChain {
    /// 造一条空链：`ctx` 只用来取日志门面（`ctx.logger("agent")`）。
    pub fn new(ctx: &Context) -> Self {
        AgentEventChain {
            logger: ctx.logger("agent"),
            created: Slot::new(),
            disposed: Slot::new(),
            status: Slot::new(),
            inbox_inserted: Slot::new(),
            inbox_claimed: Slot::new(),
            inbox_discarded: Slot::new(),
            pre_step: Slot::new(),
            request: Slot::new(),
            request_finish: Slot::new(),
            turn_stopping: Slot::new(),
            assistant_stream: Slot::new(),
            error: Slot::new(),
            next_id: Cell::new(1),
        }
    }

    /// 日志门面（emit 模式的监听者失败记 warn 用它）。
    pub fn logger(&self) -> Logger {
        self.logger.clone()
    }

    fn mint_id(&self) -> u64 {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        id
    }

    /// 挂一个 `agent/created` 监听者（serial；作用域取 `scope_of(ctx)`）。
    ///
    /// **注册挂到 `ctx` 的 fiber 上**（`ctx.effect`）：注册方 fiber 卸载 / HMR 重载时自动摘除
    /// （§6.3 写死第 4 条；同形先例 `session_store::dispatch`）—— 监听者不会留在表里被调第二遍。
    ///
    /// # Errors
    ///
    /// `cordis_core::CordisError`：`lifecycle.inactive_effect`（fiber 正在卸载 / 已 dispose）。
    pub fn on_created(
        self: &Rc<Self>,
        ctx: &Context,
        listener: impl Fn(&AgentCreated) -> LocalBoxFuture<'static, Result<(), DshError>> + 'static,
    ) -> Result<Disposer, CordisError> {
        let id = self.mint_id();
        let scope = scope_of(ctx);
        let callback = Rc::new(listener);
        let chain = Rc::clone(self);
        ctx.effect("agent/created", move |_scope| {
            chain.created.add(id, scope, callback);
            let chain = Rc::clone(&chain);
            Ok(Disposer::from_fn(move || chain.created.remove(id)))
        })
    }

    /// 挂一个 `agent/disposed` 监听者（emit；panic 被吞进日志）。注册随 `ctx` 的 fiber 卸载而摘除。
    ///
    /// # Errors
    ///
    /// `cordis_core::CordisError`：`lifecycle.inactive_effect`（fiber 正在卸载 / 已 dispose）。
    pub fn on_disposed(
        self: &Rc<Self>,
        ctx: &Context,
        listener: impl Fn(&AgentDisposed) + 'static,
    ) -> Result<Disposer, CordisError> {
        let id = self.mint_id();
        let scope = scope_of(ctx);
        let callback = Rc::new(listener);
        let chain = Rc::clone(self);
        ctx.effect("agent/disposed", move |_scope| {
            chain.disposed.add(id, scope, callback);
            let chain = Rc::clone(&chain);
            Ok(Disposer::from_fn(move || chain.disposed.remove(id)))
        })
    }

    /// 挂一个 `agent/status` 监听者（emit）。注册随 `ctx` 的 fiber 卸载而摘除。
    ///
    /// # Errors
    ///
    /// `cordis_core::CordisError`：`lifecycle.inactive_effect`（fiber 正在卸载 / 已 dispose）。
    pub fn on_status(
        self: &Rc<Self>,
        ctx: &Context,
        listener: impl Fn(&AgentStatusEvent) + 'static,
    ) -> Result<Disposer, CordisError> {
        let id = self.mint_id();
        let scope = scope_of(ctx);
        let callback = Rc::new(listener);
        let chain = Rc::clone(self);
        ctx.effect("agent/status", move |_scope| {
            chain.status.add(id, scope, callback);
            let chain = Rc::clone(&chain);
            Ok(Disposer::from_fn(move || chain.status.remove(id)))
        })
    }

    /// 挂一个 `agent/inbox/*` 监听者（emit；`kind` 选三个里的哪一个）。注册随 `ctx` 的 fiber 卸载而摘除。
    ///
    /// # Errors
    ///
    /// `cordis_core::CordisError`：`lifecycle.inactive_effect`（fiber 正在卸载 / 已 dispose）。
    pub fn on_inbox(
        self: &Rc<Self>,
        ctx: &Context,
        kind: InboxEvent,
        listener: impl Fn(&AgentInboxEvent) + 'static,
    ) -> Result<Disposer, CordisError> {
        let id = self.mint_id();
        let scope = scope_of(ctx);
        let callback = Rc::new(listener);
        let chain = Rc::clone(self);
        ctx.effect(kind.event_name(), move |_scope| {
            chain.inbox_slot(kind).add(id, scope, callback);
            let chain = Rc::clone(&chain);
            Ok(Disposer::from_fn(move || chain.inbox_slot(kind).remove(id)))
        })
    }

    fn inbox_slot(&self, kind: InboxEvent) -> &Slot<InboxListener> {
        match kind {
            InboxEvent::Inserted => &self.inbox_inserted,
            InboxEvent::Claimed => &self.inbox_claimed,
            InboxEvent::Discarded => &self.inbox_discarded,
        }
    }

    /// 挂一个 `agent/pre-step` 监听者（waterfall）。注册随 `ctx` 的 fiber 卸载而摘除。
    ///
    /// # Errors
    ///
    /// `cordis_core::CordisError`：`lifecycle.inactive_effect`（fiber 正在卸载 / 已 dispose）。
    pub fn on_pre_step(
        self: &Rc<Self>,
        ctx: &Context,
        listener: impl Fn(&PreStepPayload, Next<PreStepDecision>) -> LocalBoxFuture<'static, PreStepDecision>
            + 'static,
    ) -> Result<Disposer, CordisError> {
        let id = self.mint_id();
        let scope = scope_of(ctx);
        let callback = Rc::new(listener);
        let chain = Rc::clone(self);
        ctx.effect("agent/pre-step", move |_scope| {
            chain.pre_step.add(id, scope, callback);
            let chain = Rc::clone(&chain);
            Ok(Disposer::from_fn(move || chain.pre_step.remove(id)))
        })
    }

    /// 挂一个 `agent/request` 监听者（waterfall；**已弃用**，只许改 controls）。
    /// 注册随 `ctx` 的 fiber 卸载而摘除。
    ///
    /// # Errors
    ///
    /// `cordis_core::CordisError`：`lifecycle.inactive_effect`（fiber 正在卸载 / 已 dispose）。
    pub fn on_request(
        self: &Rc<Self>,
        ctx: &Context,
        listener: impl Fn(&RequestPayload, Next<CallConfig>) -> LocalBoxFuture<'static, CallConfig>
            + 'static,
    ) -> Result<Disposer, CordisError> {
        let id = self.mint_id();
        let scope = scope_of(ctx);
        let callback = Rc::new(listener);
        let chain = Rc::clone(self);
        ctx.effect("agent/request", move |_scope| {
            chain.request.add(id, scope, callback);
            let chain = Rc::clone(&chain);
            Ok(Disposer::from_fn(move || chain.request.remove(id)))
        })
    }

    /// 挂一个 `agent/request-finish` 监听者（waterfall）。注册随 `ctx` 的 fiber 卸载而摘除。
    ///
    /// # Errors
    ///
    /// `cordis_core::CordisError`：`lifecycle.inactive_effect`（fiber 正在卸载 / 已 dispose）。
    pub fn on_request_finish(
        self: &Rc<Self>,
        ctx: &Context,
        listener: impl Fn(
                &RequestFinishPayload,
                Next<RequestFinishAction>,
            ) -> LocalBoxFuture<'static, RequestFinishAction>
            + 'static,
    ) -> Result<Disposer, CordisError> {
        let id = self.mint_id();
        let scope = scope_of(ctx);
        let callback = Rc::new(listener);
        let chain = Rc::clone(self);
        ctx.effect("agent/request-finish", move |_scope| {
            chain.request_finish.add(id, scope, callback);
            let chain = Rc::clone(&chain);
            Ok(Disposer::from_fn(move || chain.request_finish.remove(id)))
        })
    }

    /// 挂一个 `agent/turn-stopping` 监听者（serial）。注册随 `ctx` 的 fiber 卸载而摘除。
    ///
    /// # Errors
    ///
    /// `cordis_core::CordisError`：`lifecycle.inactive_effect`（fiber 正在卸载 / 已 dispose）。
    pub fn on_turn_stopping(
        self: &Rc<Self>,
        ctx: &Context,
        listener: impl Fn(&TurnStopping) -> LocalBoxFuture<'static, Result<(), DshError>> + 'static,
    ) -> Result<Disposer, CordisError> {
        let id = self.mint_id();
        let scope = scope_of(ctx);
        let callback = Rc::new(listener);
        let chain = Rc::clone(self);
        ctx.effect("agent/turn-stopping", move |_scope| {
            chain.turn_stopping.add(id, scope, callback);
            let chain = Rc::clone(&chain);
            Ok(Disposer::from_fn(move || chain.turn_stopping.remove(id)))
        })
    }

    /// 挂一个 `agent/error` 监听者（emit）。注册随 `ctx` 的 fiber 卸载而摘除。
    ///
    /// # Errors
    ///
    /// `cordis_core::CordisError`：`lifecycle.inactive_effect`（fiber 正在卸载 / 已 dispose）。
    pub fn on_error(
        self: &Rc<Self>,
        ctx: &Context,
        listener: impl Fn(&AgentErrorEvent) + 'static,
    ) -> Result<Disposer, CordisError> {
        let id = self.mint_id();
        let scope = scope_of(ctx);
        let callback = Rc::new(listener);
        let chain = Rc::clone(self);
        ctx.effect("agent/error", move |_scope| {
            chain.error.add(id, scope, callback);
            let chain = Rc::clone(&chain);
            Ok(Disposer::from_fn(move || chain.error.remove(id)))
        })
    }

    /// 挂一个 `agent/assistant-stream` 监听者（emit；观察 start / chunk / end 三帧）。
    /// 注册随 `ctx` 的 fiber 卸载而摘除。
    ///
    /// **这一条在方案 §6.3 的注册清单之外**（那里列了 9 个 `on_*`）：`agent/assistant-stream` 在
    /// 模式表里是 emit 事件、账本 P106-B29 要观察帧，但清单里没有它的注册面；没有它这个事件就没有
    /// 监听者（`emit_assistant_stream` 成了死代码）。为守住「§6.3 的 9 条一条不少」而**加性**补这一条
    /// （方案 errata，代码保持、不重开）。
    ///
    /// # Errors
    ///
    /// `cordis_core::CordisError`：`lifecycle.inactive_effect`（fiber 正在卸载 / 已 dispose）。
    pub fn on_assistant_stream(
        self: &Rc<Self>,
        ctx: &Context,
        listener: impl Fn(&AgentStreamPayload) + 'static,
    ) -> Result<Disposer, CordisError> {
        let id = self.mint_id();
        let scope = scope_of(ctx);
        let callback = Rc::new(listener);
        let chain = Rc::clone(self);
        ctx.effect("agent/assistant-stream", move |_scope| {
            chain.assistant_stream.add(id, scope, callback);
            let chain = Rc::clone(&chain);
            Ok(Disposer::from_fn(move || chain.assistant_stream.remove(id)))
        })
    }

    // ---- 派发：emit（吞错） ----

    /// 派发 `agent/disposed`（emit）：监听者的 panic 被吞成一条 warn。
    pub fn emit_disposed(&self, target: Option<&ScopeKey>, payload: &AgentDisposed) {
        self.emit_each(
            AGENT_DISPOSED_EVENT,
            self.disposed.admitted(target),
            payload,
        );
    }

    /// 派发 `agent/status`（emit）。
    pub fn emit_status(&self, target: Option<&ScopeKey>, payload: &AgentStatusEvent) {
        self.emit_each(AGENT_STATUS_EVENT, self.status.admitted(target), payload);
    }

    /// 派发 `agent/inbox/inserted|claimed|discarded`（emit；`payload.kind` 选表）。
    pub fn emit_inbox(&self, target: Option<&ScopeKey>, payload: &AgentInboxEvent) {
        let slot = self.inbox_slot(payload.kind);
        self.emit_each(payload.kind.event_name(), slot.admitted(target), payload);
    }

    /// 派发 `agent/assistant-stream`（emit）。
    pub fn emit_assistant_stream(&self, target: Option<&ScopeKey>, payload: &AgentStreamPayload) {
        self.emit_each(
            AGENT_ASSISTANT_STREAM_EVENT,
            self.assistant_stream.admitted(target),
            payload,
        );
    }

    /// 派发 `agent/error`（emit）。
    pub fn emit_error(&self, target: Option<&ScopeKey>, payload: &AgentErrorEvent) {
        self.emit_each(AGENT_ERROR_EVENT, self.error.admitted(target), payload);
    }

    /// 逐个调 emit 监听者：一个监听者的 panic 不影响后面的、也不上抛（I13）。
    fn emit_each<P, F>(&self, event: &str, listeners: Vec<Rc<F>>, payload: &P)
    where
        F: Fn(&P) + ?Sized,
    {
        for listener in listeners {
            let outcome = catch_unwind(AssertUnwindSafe(|| listener(payload)));
            if let Err(panic) = outcome {
                self.logger.warn(format!(
                    "agent event \"{event}\" listener failed: {}",
                    panic_message(panic.as_ref())
                ));
            }
        }
    }

    // ---- 派发：serial（按注册序等完、首错即 bail） ----

    /// 派发 `agent/created`（serial）：按注册序等完；第一个 `Err` 即 bail 并上抛。
    pub fn serial_created(
        &self,
        target: Option<&ScopeKey>,
        payload: AgentCreated,
    ) -> LocalBoxFuture<'static, Result<(), DshError>> {
        let listeners = self.created.admitted(target);
        Box::pin(async move {
            for listener in listeners {
                listener(&payload).await?;
            }
            Ok(())
        })
    }

    /// 派发 `agent/turn-stopping`（serial）：按注册序等完；第一个 `Err` 即 bail 并上抛。
    pub fn serial_turn_stopping(
        &self,
        target: Option<&ScopeKey>,
        payload: TurnStopping,
    ) -> LocalBoxFuture<'static, Result<(), DshError>> {
        let listeners = self.turn_stopping.admitted(target);
        Box::pin(async move {
            for listener in listeners {
                listener(&payload).await?;
            }
            Ok(())
        })
    }

    // ---- 派发：waterfall（围绕中间件；终端由调用方给） ----

    /// 派发 `agent/pre-step`（waterfall）：终端是链尾默认（`enter(claimed)` 那一档）。
    pub fn waterfall_pre_step(
        &self,
        target: Option<&ScopeKey>,
        payload: PreStepPayload,
        terminal: PreStepTerminal,
    ) -> LocalBoxFuture<'static, PreStepDecision> {
        waterfall_step(
            Rc::new(self.pre_step.admitted(target)),
            Rc::new(payload),
            0,
            terminal,
            |listener, payload, next| (listener)(payload, next),
        )
    }

    /// 派发 `agent/request`（waterfall；**已弃用**）。
    pub fn waterfall_request(
        &self,
        target: Option<&ScopeKey>,
        payload: RequestPayload,
        terminal: RequestTerminal,
    ) -> LocalBoxFuture<'static, CallConfig> {
        waterfall_step(
            Rc::new(self.request.admitted(target)),
            Rc::new(payload),
            0,
            terminal,
            |listener, payload, next| (listener)(payload, next),
        )
    }

    /// 派发 `agent/request-finish`（waterfall）。
    pub fn waterfall_request_finish(
        &self,
        target: Option<&ScopeKey>,
        payload: RequestFinishPayload,
        terminal: RequestFinishTerminal,
    ) -> LocalBoxFuture<'static, RequestFinishAction> {
        waterfall_step(
            Rc::new(self.request_finish.admitted(target)),
            Rc::new(payload),
            0,
            terminal,
            |listener, payload, next| (listener)(payload, next),
        )
    }
}

/// waterfall 的一步：走到表尾就是终端；`next()` 走下一环。
fn waterfall_step<P, T, F>(
    listeners: Rc<Vec<Rc<F>>>,
    payload: Rc<P>,
    index: usize,
    terminal: Terminal<P, T>,
    call: fn(&F, &P, Next<T>) -> LocalBoxFuture<'static, T>,
) -> LocalBoxFuture<'static, T>
where
    P: 'static,
    T: 'static,
    F: ?Sized + 'static,
{
    Box::pin(async move {
        let Some(listener) = listeners.get(index).cloned() else {
            return terminal(&payload).await;
        };
        let next = {
            let listeners = Rc::clone(&listeners);
            let payload = Rc::clone(&payload);
            let terminal = Rc::clone(&terminal);
            Next::new(Rc::new(move || {
                waterfall_step(
                    Rc::clone(&listeners),
                    Rc::clone(&payload),
                    index + 1,
                    Rc::clone(&terminal),
                    call,
                )
            }))
        };
        call(&listener, &payload, next).await
    })
}

/// 从 panic 载荷里取消息文本（不带栈 / 路径）。
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&'static str>()
        .map(|text| (*text).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "listener panicked".to_string())
}

/// `agent_events` 的产物：把一个 Agent 的 `agent` 字段与它的作用域键绑成一份的融合派发器
/// （§6.3 / 上游 `agentEvents`）。`emit` / `serial` / `waterfall` 三个入口都在这里，
/// **作用域键 = 这个 Agent 的键**（与它的 `SessionId` 一一对应）。
pub struct AgentEvents {
    chain: Rc<AgentEventChain>,
    agent: Agent,
    scope_key: Option<ScopeKey>,
}

impl fmt::Debug for AgentEvents {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentEvents")
            .field("agent", &self.agent.id())
            .field("scope_key", &self.scope_key)
            .finish()
    }
}

impl AgentEvents {
    /// 这个派发器代表的 Agent。
    pub fn agent(&self) -> &Agent {
        &self.agent
    }

    /// 派发用的作用域键（这个 Agent 的作用域子 Context 上的键；没打标就是 `None` = 全收）。
    pub fn scope_key(&self) -> Option<&ScopeKey> {
        self.scope_key.as_ref()
    }

    /// 发 `agent/disposed`（emit）。
    pub fn emit_disposed(&self) {
        self.chain.emit_disposed(
            self.scope_key.as_ref(),
            &AgentDisposed {
                agent: self.agent.clone(),
            },
        );
    }

    /// 发 `agent/status`（emit）。
    pub fn emit_status(&self, status: AgentStatus) {
        self.chain.emit_status(
            self.scope_key.as_ref(),
            &AgentStatusEvent {
                agent: self.agent.clone(),
                status,
            },
        );
    }

    /// 发 `agent/inbox/inserted|claimed|discarded`（emit）。
    pub fn emit_inbox(&self, kind: InboxEvent, message: UserMessage, turn: Option<u64>) {
        self.chain.emit_inbox(
            self.scope_key.as_ref(),
            &AgentInboxEvent {
                agent: self.agent.clone(),
                kind,
                message,
                turn,
            },
        );
    }

    /// 发 `agent/assistant-stream`（emit）。
    pub fn emit_assistant_stream(&self, frame: AssistantStreamFrame) {
        self.chain.emit_assistant_stream(
            self.scope_key.as_ref(),
            &AgentStreamPayload {
                agent: self.agent.clone(),
                frame,
            },
        );
    }

    /// 发 `agent/error`（emit）。
    pub fn emit_error(&self, turn: u64, step: u64, error: AgentFailure) {
        self.chain.emit_error(
            self.scope_key.as_ref(),
            &AgentErrorEvent {
                agent: self.agent.clone(),
                turn,
                step,
                error,
            },
        );
    }

    /// 发 `agent/created`（serial）：等完再回。
    pub fn serial_created(
        &self,
        source: SessionStartSource,
        cancel: Option<CancelToken>,
    ) -> LocalBoxFuture<'static, Result<(), DshError>> {
        self.chain.serial_created(
            self.scope_key.as_ref(),
            AgentCreated {
                agent: self.agent.clone(),
                source,
                cancel,
            },
        )
    }

    /// 发 `agent/turn-stopping`（serial）。
    pub fn serial_turn_stopping(
        &self,
        turn: u64,
        cancel: CancelToken,
    ) -> LocalBoxFuture<'static, Result<(), DshError>> {
        self.chain.serial_turn_stopping(
            self.scope_key.as_ref(),
            TurnStopping {
                agent: self.agent.clone(),
                turn,
                cancel,
            },
        )
    }

    /// 发 `agent/pre-step`（waterfall）。
    pub fn waterfall_pre_step(
        &self,
        messages: Vec<UserMessage>,
        turn: u64,
        step: u64,
        cancel: CancelToken,
        model_selection: ModelSelection,
        terminal: PreStepTerminal,
    ) -> LocalBoxFuture<'static, PreStepDecision> {
        self.chain.waterfall_pre_step(
            self.scope_key.as_ref(),
            PreStepPayload {
                agent: self.agent.clone(),
                messages,
                turn,
                step,
                cancel,
                model_selection,
            },
            terminal,
        )
    }

    /// 发 `agent/request`（waterfall；**已弃用**）。
    pub fn waterfall_request(
        &self,
        turn: u64,
        step: u64,
        cancel: CancelToken,
        terminal: RequestTerminal,
    ) -> LocalBoxFuture<'static, CallConfig> {
        self.chain.waterfall_request(
            self.scope_key.as_ref(),
            RequestPayload {
                agent: self.agent.clone(),
                turn,
                step,
                cancel,
            },
            terminal,
        )
    }

    /// 发 `agent/request-finish`（waterfall）：`agent` 字段由这里**强制**注入。
    ///
    /// **覆盖语义（写死）**：调用方传进来的 `payload.agent` 会被替换成派发器代表的这一个，载荷里的
    /// `agent` 与派发用的作用域键不可能分叉（§6.3 / 上游 `dispatch.ts` 的同一条约束）；调用方给的值
    /// 不会被采用。
    pub fn waterfall_request_finish(
        &self,
        mut payload: RequestFinishPayload,
        terminal: RequestFinishTerminal,
    ) -> LocalBoxFuture<'static, RequestFinishAction> {
        payload.agent = self.agent.clone();
        self.chain
            .waterfall_request_finish(self.scope_key.as_ref(), payload, terminal)
    }
}

/// 造一个 Agent 的融合派发器（§6.3 / 上游 `agentEvents(ctx, agent)`）：
/// 注入 `agent` 字段、作用域键取这个 Agent 的作用域子 Context 上的标记（`scope_of(agent.ctx())`；
/// 契约面不把作用域键放进 15 个方法，它从 Context 注解读 —— 与注册侧同一份 `scope_of`）。
pub fn agent_events(chain: &Rc<AgentEventChain>, agent: &Agent) -> AgentEvents {
    AgentEvents {
        chain: Rc::clone(chain),
        agent: Rc::clone(agent),
        scope_key: scope_of(agent.ctx()),
    }
}

/// 一次按 Agent 组装起来的提示词装配上下文（§4.6 / 上游 `assembleContextFor`）：
/// 会话 / 作用域 / 可选取消令牌一起给，**会话与作用域不可能只给一个**。
///
/// `AssembleContext` 上没有 `agent` 字段（P1-04 §4.4 例外 E5）—— 归属靠 `scope`；
/// `ModelSelection` / `StepDeclarations` 两个扩展由装配方（驱动）自己塞。
pub fn assemble_context_for(agent: &Agent, cancel: Option<CancelToken>) -> AssembleContext {
    let mut context = AssembleContext::new().with_session(agent.session());
    if let Some(scope_key) = scope_of(agent.ctx()) {
        context = context.with_scope(scope_key);
    }
    match cancel {
        Some(cancel) => context.with_cancel(cancel),
        None => context,
    }
}

// ---- 载荷的 Debug（`Agent` 是 `Rc<dyn AgentFace>`，没有自己的 Debug：只印它的 id）----

impl fmt::Debug for AgentCreated {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentCreated")
            .field("agent", &self.agent.id())
            .field("source", &self.source)
            .field("cancel", &self.cancel)
            .finish()
    }
}

impl fmt::Debug for AgentDisposed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentDisposed")
            .field("agent", &self.agent.id())
            .finish()
    }
}

impl fmt::Debug for AgentStatusEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentStatusEvent")
            .field("agent", &self.agent.id())
            .field("status", &self.status)
            .finish()
    }
}

impl fmt::Debug for AgentInboxEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentInboxEvent")
            .field("agent", &self.agent.id())
            .field("kind", &self.kind)
            .field("message", &self.message.id)
            .field("turn", &self.turn)
            .finish()
    }
}

impl fmt::Debug for PreStepPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreStepPayload")
            .field("agent", &self.agent.id())
            .field("messages", &self.messages.len())
            .field("turn", &self.turn)
            .field("step", &self.step)
            .field("cancel", &self.cancel)
            .field("model_selection", &self.model_selection)
            .finish()
    }
}

impl fmt::Debug for RequestPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RequestPayload")
            .field("agent", &self.agent.id())
            .field("turn", &self.turn)
            .field("step", &self.step)
            .field("cancel", &self.cancel)
            .finish()
    }
}

impl fmt::Debug for TurnStopping {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TurnStopping")
            .field("agent", &self.agent.id())
            .field("turn", &self.turn)
            .field("cancel", &self.cancel)
            .finish()
    }
}

impl fmt::Debug for AgentStreamPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentStreamPayload")
            .field("agent", &self.agent.id())
            .field("frame", &self.frame)
            .finish()
    }
}

impl fmt::Debug for AgentErrorEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentErrorEvent")
            .field("agent", &self.agent.id())
            .field("turn", &self.turn)
            .field("step", &self.step)
            .field("error", &self.error)
            .finish()
    }
}
