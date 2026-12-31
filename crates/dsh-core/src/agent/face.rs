//! Agent 的**契约面**（方案 v1.3 §6.1 / §6.14）：`AgentFace`（15 个方法）+ `Agent = Rc<dyn AgentFace>`。
//!
//! **为什么单独一个文件（不是 `values.rs`、也不是 `registry.rs`）**：
//!
//! - 值层（[`crate::agent::values`]）的约束是「不引任何服务类型」（`Session` / `Context` / 模型面都不进去），
//!   而 `AgentFace` 的方法面必须能交出 `Rc<Session>`、`&Context`、`AgentModel`；把契约面放进值层就会把
//!   `session_store` 引进去（违反那条约束，B1 的源码断言看住）。
//! - 注册表（[`crate::agent::registry`]）是服务层：值层（`RequestFinishPayload.agent`）不该反过来引它。
//! - 所以契约面自成一层（**契约层**）：值层只引 [`Agent`]（契约句柄），注册表与事件链转出
//!   [`AgentFace`] / [`Agent`] / [`agents_same`]。
//!
//! **为什么是对象安全形态**（两处与 §6.1 的字面差，都不改语义）：
//!
//! 1. `inbox()` 回 `Rc<dyn AgentInbox>`：方案写的是 `inbox() -> LoopInbox`，但 `LoopInbox` 在驱动层（T2），
//!    而 `agent` 不引驱动层（§4.2 规则 1）—— 命令面由值层的 [`AgentInbox`] 定形（签名逐条照 §6.4），
//!    `LoopInbox` 实现它；
//! 2. `run_maintenance` 收 [`AgentMaintenance`]（类型擦成回 `Result<(), DshError>`）：泛型方法没有
//!    对象安全，而契约面必须以 `Rc<dyn AgentFace>` 存在；任务的**错误原样保留**。
//!
//! **`status()` 读哪里**：状态位由**注册表持有**（每个活条目一个 [`crate::agent::registry::AgentStatusCell`]），
//! 实现从 [`crate::agent::registry::AgentRegistry::status_of`] 读 —— 状态翻转与 `agent/status` 的去重
//! （I11）是产品侧的行为，不由各实现自己发明。
//!
//! **`dispose` 不在契约面上**（§4.7 接口隔离：`dispose` 只在 `AgentHandle`）。

use std::rc::Rc;

use cordis_core::{Context, LocalBoxFuture};

use crate::agent::model_selection::AgentModel;
use crate::agent::values::{
    AgentCancelCause, AgentInbox, AgentMaintenance, AgentOptions, AgentStatus, InboxTarget,
};
use crate::error::DshError;
use crate::session::SessionId;
use crate::session_store::Session;
use crate::values::UserMessage;

/// Agent 的**契约面**（方案 §6.1，v1.3）：消费者与驱动之间的**唯一**接口。
///
/// 15 个方法逐条照 §6.1；默认驱动是它的一个实现，自写 agent-loop 只要实现这 15 个方法
/// （§6.14 必须做的第 1 项）。[Agent] = `Rc<dyn AgentFace>`，注册表 / 事件载荷 / 消费方一律用它
/// —— **换 driver 不改契约、不改消费方**。
///
/// 两处对象安全形态与 §6.1 的字面差见模块文档（`inbox()` 回 `Rc<dyn AgentInbox>`、
/// `run_maintenance` 收 [AgentMaintenance]）。
pub trait AgentFace {
    /// 身份（恒等于它的会话身份：`agent.id() == agent.session().id()`，上游同款）。
    fn id(&self) -> SessionId;

    /// 它驱动的那条会话（它的日志是落盘真值源）。
    fn session(&self) -> Rc<Session>;

    /// 当前的路由与输出控制**快照**（活取值经 `LiveOptions` 每读一次取一次；不校验）。
    fn options(&self) -> AgentOptions;

    /// 模型选择面（[AgentModel]）：`current` 读下一个 step 的选择，`select` 落一条 `model/selection`。
    fn model(&self) -> AgentModel;

    /// inbox 命令面（[AgentInbox]：§6.4 的 7 个命令 + 3 个内部命令）。
    fn inbox(&self) -> Rc<dyn AgentInbox>;

    /// 当前生命周期状态（只有 `idle` / `running`；dispose 不是第三个）。
    ///
    /// 状态位由注册表持有，实现从 [`crate::agent::registry::AgentRegistry::status_of`] 读。
    fn status(&self) -> AgentStatus;

    /// 它的**作用域子 Context**：消费者拿它注册监听者。
    ///
    /// **只做作用域准入**：`agent.ctx` **没有自己的 fiber**（`create_scope` 只注解、不造 fiber；方案 §10
    /// 例外 E9）。注册**随注册方 fiber 摘**、**不随 `AgentHandle.dispose` 摘** —— 要跟着 dispose 一起摘的
    /// 消费者**自持 `Disposer`**。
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
