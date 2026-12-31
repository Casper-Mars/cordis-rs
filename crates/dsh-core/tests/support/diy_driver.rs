//! B33 的最小 DIY driver 夹具（方案 v1.3 §6.14）：**自己实现 `AgentFace`（15 个方法）与
//! `AgentFactory`**、不接 LLM、不引驱动层 —— 替掉默认 loop 能起一次 turn。
//!
//! 它做什么：
//!
//! - [DiyFactory]：走 §7.1 的创建序（取数据 → 备会话 → 作用域子 Context → 进 `SessionStore` →
//!   公告 `session/created` → `setup` / `commit` → 注册表 `enter` → serial `agent/created` →
//!   `track_handle` → 交回 `AgentHandle`），`log` 记 `diy:*` 几步与 teardown 的起止（用例按它判序）；
//! - [DiyAgent]：15 个方法的最小形态（`status()` 从注册表读 —— 状态位由产品侧持有）；
//! - [run_minimal_turn]：**替身活动体**（一次最小 turn：`running` → `turn/start` → `user/message` →
//!   `agent/error` → `turn/end{completed}` → `idle`），状态与事件都走**产品侧**
//!   （`AgentRegistry::set_agent_status` / `agent_events` 的融合派发器）。真 turn 的写入序、真活动
//!   归属由 T3 断言；这里只把「活动持有者显式带句柄」这条 E4 替代形态演出来；
//! - [EmptyInbox]：`AgentInbox` 的**空**实现（T1 不落 inbox 命令面；T2 的 `LoopInbox` 才是真实现）；
//! - [YieldOnce]：让出一次 poll 的 future（把 teardown 做成「必须被等」）。
//!
//! 只服务 `tests/p106_registry.rs` 的 `p106_b33_loop_replacement` 与 B5 / B7 / B8 / B9 的最小活体。

use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll};

use cordis_core::{Context, LocalBoxFuture};
use dsh_core::agent::{
    agent_events, fold_model_selection, Agent, AgentCancelCause, AgentFace, AgentFactory,
    AgentFailure, AgentHandle, AgentInbox, AgentMaintenance, AgentModel, AgentOptions,
    AgentRegistry, AgentStartRequest, AgentStatus, InboxTarget, LiveOptions,
};
use dsh_core::cancel::CancelToken;
use dsh_core::error::DshError;
use dsh_core::scope::{create_scope, CreateScopeOptions, ScopeKey};
use dsh_core::session::{
    ConstructionMode, CoreEvent, EventInput, EventPayload, SurfaceIntent, TurnEndEvent,
    TurnEndReason, TurnStartEvent,
};
use dsh_core::session_data::SessionDataService;
use dsh_core::session_store::{Session, SessionsService};
use dsh_core::values::{ContentBlock, MessageId, UserMessage};

/// 让出一次 poll 的 future（第一次 poll 回 `Pending` 并自唤醒，之后 `Ready`）。
///
/// 用它把 DIY 的 teardown 做成「**必须被等**」：只要有人真正 await 这份 teardown，`teardown-end`
/// 才会被记下；只摘条目不 await 的卸载路径会漏掉后半段（B33 的判据之一）。
pub struct YieldOnce {
    polled: bool,
}

impl YieldOnce {
    /// 造一个「先让出一次」的 future。
    pub fn new() -> Self {
        YieldOnce { polled: false }
    }
}

impl Default for YieldOnce {
    fn default() -> Self {
        Self::new()
    }
}

impl Future for YieldOnce {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<()> {
        if self.polled {
            return Poll::Ready(());
        }
        self.polled = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

/// `AgentInbox` 的空实现（T1 不落 inbox 命令面：全部命令都回「没发生变更」）。
#[derive(Debug, Default)]
pub struct EmptyInbox;

impl AgentInbox for EmptyInbox {
    fn next_turn(&self) -> Vec<UserMessage> {
        Vec::new()
    }

    fn next_step(&self) -> Vec<UserMessage> {
        Vec::new()
    }

    fn has_pending(&self) -> bool {
        false
    }

    fn append(&self, _message: UserMessage) -> bool {
        false
    }

    fn prepend(&self, _message: UserMessage) -> bool {
        false
    }

    fn replace(&self, _id: &MessageId, _message: UserMessage) -> bool {
        false
    }

    fn remove(&self, _id: &MessageId) -> bool {
        false
    }

    fn splice(
        &self,
        _target: InboxTarget,
        _start: i64,
        _delete_count: u32,
        _inserted: Vec<UserMessage>,
    ) -> Vec<UserMessage> {
        Vec::new()
    }

    fn clear(&self) {}

    fn claim(&self, _target: InboxTarget, _turn: u64) -> Vec<UserMessage> {
        Vec::new()
    }

    fn return_claims(&self) {}

    fn restore_interrupted(&self) {}
}

/// 一条消息的纯文本（取第一个文本块；没有就空串）。
fn message_text(message: &UserMessage) -> String {
    message
        .content
        .iter()
        .find_map(|block| match block {
            ContentBlock::Text(text) => Some(text.text.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

/// 一次**最小 turn**（替身活动体）：`running` → `turn/start` → `user/message` → `agent/error` →
/// `turn/end{completed}` → `idle`。回轮次号。
///
/// 三件产品侧的东西都在这里被用到（用例据此断言它们的行为）：
///
/// - 状态翻转走 [`AgentRegistry::set_agent_status`]（状态位由注册表持有，I11 的去重在产品侧）；
/// - 事件走 [`agent_events`] 的融合派发器：`agent` 字段与作用域键由派发器绑死（活动归属 = E4 的
///   替代形态：活动持有者显式把自己的句柄交给派发器）；
/// - 归因用的 `agent/error` 文本就是这条消息的文本（最小夹具没有真模型失败，拿它当失败文本）。
///
/// **不是真驱动**：不排队、不认领、不重试、不推流、不写 system/request 事件；真 turn 的写入序由 T3 断言。
pub fn run_minimal_turn(registry: &Rc<AgentRegistry>, agent: &Agent, message: UserMessage) -> u64 {
    let id = agent.id();
    let session = agent.session();
    let turn = session
        .own_events()
        .iter()
        .filter(|event| event.payload.type_name() == "turn/start")
        .count() as u64
        + 1;
    registry.set_agent_status(&id, AgentStatus::Running);
    let start = EventInput::new(
        EventPayload::Core(CoreEvent::TurnStart(TurnStartEvent {
            turn,
            extra: Default::default(),
        })),
        None,
    );
    if let Ok(input) = start {
        let _ = session.append(input);
    }
    let text = message_text(&message);
    let user = EventInput::new(
        EventPayload::Core(CoreEvent::UserMessage(message)),
        Some(SurfaceIntent::append()),
    );
    if let Ok(input) = user {
        let _ = session.append(input);
    }
    agent_events(registry.events(), agent).emit_error(turn, 1, AgentFailure::unknown(text));
    let end = EventInput::new(
        EventPayload::Core(CoreEvent::TurnEnd(TurnEndEvent {
            turn,
            reason: TurnEndReason::completed(),
            extra: Default::default(),
        })),
        None,
    );
    if let Ok(input) = end {
        let _ = session.append(input);
    }
    registry.set_agent_status(&id, AgentStatus::Idle);
    turn
}

/// 最小 DIY driver 的工厂（`AgentFactory` 的一个实现：自己造 `AgentFace`，不接默认 loop）。
pub struct DiyFactory {
    /// 注册表（事件链与 `enter` / `announce` / `track_handle` 从这里拿）。
    pub registry: Rc<AgentRegistry>,
    /// `ctx.sessionData`（`create` 取数据）。
    pub data: Rc<SessionDataService>,
    /// `ctx.sessions`（备会话 / 进场 / 公告）。
    pub sessions: Rc<SessionsService>,
    /// 记录序（`diy:*` 与 `teardown-*`）。
    pub log: Rc<RefCell<Vec<String>>>,
    /// 造好句柄之后要不要调 `track_handle` 登记给注册表（§6.14 必须做的第 7 项）。
    ///
    /// `true` = 正常路径（工厂卸载时先停这个句柄、等收敛、再摘工厂）；`false` = **B33 的「未 track」
    /// 反例**：条目退化成「只摘条目不拆句柄」—— 工厂卸载后句柄没被 `dispose`、活动没被拆。
    pub track_handle: bool,
}

impl std::fmt::Debug for DiyFactory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiyFactory").finish_non_exhaustive()
    }
}

impl AgentFactory for DiyFactory {
    fn start(
        &self,
        owner_ctx: Context,
        request: AgentStartRequest,
    ) -> LocalBoxFuture<'static, Result<AgentHandle, DshError>> {
        let registry = Rc::clone(&self.registry);
        let data_service = Rc::clone(&self.data);
        let sessions = Rc::clone(&self.sessions);
        let log = Rc::clone(&self.log);
        let track_handle = self.track_handle;
        Box::pin(async move {
            let (session_id, meta, start, given_data, source) = match request {
                AgentStartRequest::Create {
                    session_id,
                    meta,
                    start,
                } => (
                    session_id,
                    meta,
                    start,
                    None,
                    dsh_core::agent::SessionStartSource::Startup,
                ),
                AgentStartRequest::Data { data, start } => {
                    let id = data.header().id.clone();
                    (
                        id,
                        None,
                        start,
                        Some(data),
                        dsh_core::agent::SessionStartSource::Startup,
                    )
                }
                AgentStartRequest::Resume { session_id, start } => (
                    session_id,
                    None,
                    start,
                    None,
                    dsh_core::agent::SessionStartSource::Resume,
                ),
            };
            // ① 取数据
            log.borrow_mut().push("diy:data".to_string());
            let data = match given_data {
                Some(data) => data,
                None => data_service.create(&session_id, meta).await?,
            };
            let keep_data = Rc::clone(&data);
            // ② 备会话（最小夹具：三条路径都按 Create 备；真驱动的 restore 序在 T3）
            log.borrow_mut().push("diy:prepare".to_string());
            let session = sessions.prepare(Rc::clone(&data), ConstructionMode::Create)?;
            // ③ 作用域子 Context + 最小驱动器（未公告）
            let scope = create_scope(&owner_ctx, ScopeKey::new(), &CreateScopeOptions::default())
                .map_err(|err| {
                DshError::new(dsh_core::error::ErrorCode::DataUnavailable, err.to_string())
            })?;
            let agent_ctx = scope.ctx().clone();
            let options = start
                .agent_options
                .clone()
                .unwrap_or_else(|| LiveOptions::constant(AgentOptions::default()));
            let reader = {
                let session = Rc::clone(&session);
                Rc::new(move || fold_model_selection(&session.own_events()))
            };
            let model = AgentModel::new(reader, Rc::clone(&session), options.clone());
            let agent: Agent = Rc::new(DiyAgent {
                registry: Rc::clone(&registry),
                session: Rc::clone(&session),
                ctx: agent_ctx.clone(),
                options,
                model,
                inbox: Rc::new(EmptyInbox),
            });
            log.borrow_mut().push("diy:scope".to_string());
            // ④ 进 SessionStore → 公告 session/created
            let entered = sessions.enter(Rc::clone(&session))?;
            if let Err(err) = sessions.announce(&session) {
                entered.detach();
                let _ = keep_data.close().await;
                return Err(err);
            }
            // ⑤ setup → 可选 commit
            let prepared = match &start.setup {
                Some(setup) => setup(&agent_ctx, &agent).await,
                None => Ok(None),
            };
            let committed = match prepared {
                Ok(commit) => match commit {
                    Some(commit) => commit.commit(),
                    None => Ok(()),
                },
                Err(err) => Err(err),
            };
            if let Err(err) = committed {
                log.borrow_mut().push("diy:rollback".to_string());
                entered.detach();
                let _ = keep_data.close().await;
                return Err(err);
            }
            // ⑥ 进 AgentRegistry → serial agent/created
            let detach = registry.enter(Rc::clone(&agent))?;
            if let Err(err) = registry
                .announce(&agent, source, start.cancel.clone())
                .await
            {
                detach.detach();
                entered.detach();
                let _ = keep_data.close().await;
                return Err(err);
            }
            // ⑦ 造句柄、登记给注册表（工厂卸载时它先停这个句柄再摘工厂），交回消费者
            log.borrow_mut().push("diy:ready".to_string());
            let teardown_log = Rc::clone(&log);
            let teardown = move || -> LocalBoxFuture<'static, Result<(), DshError>> {
                Box::pin(async move {
                    teardown_log.borrow_mut().push("teardown-start".to_string());
                    YieldOnce::new().await;
                    detach.detach();
                    entered.detach();
                    teardown_log.borrow_mut().push("teardown-end".to_string());
                    Ok(())
                })
            };
            let handle = AgentHandle::new(agent, teardown);
            if track_handle {
                registry.track_handle(&handle);
            }
            Ok(handle)
        })
    }
}

/// 最小 DIY driver 的 Agent（`AgentFace` 的 15 个方法各一条最小形态）。
pub struct DiyAgent {
    registry: Rc<AgentRegistry>,
    session: Rc<Session>,
    ctx: Context,
    options: LiveOptions,
    model: AgentModel,
    inbox: Rc<dyn AgentInbox>,
}

impl std::fmt::Debug for DiyAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiyAgent")
            .field("id", &self.session.id())
            .finish_non_exhaustive()
    }
}

impl DiyAgent {
    /// 起一次最小 turn（`followup` / `steer` / `send(wakeup=true)` 共用）：句柄从注册表按 id 取，
    /// 活动归属由这个活动持有者显式给出（见 [`run_minimal_turn`]）。
    fn run_turn(&self, message: UserMessage) {
        if let Some(agent) = self.registry.get(self.session.id()) {
            run_minimal_turn(&self.registry, &agent, message);
        }
    }
}

impl AgentFace for DiyAgent {
    fn id(&self) -> dsh_core::session::SessionId {
        self.session.id().clone()
    }

    fn session(&self) -> Rc<Session> {
        Rc::clone(&self.session)
    }

    fn options(&self) -> AgentOptions {
        self.options.read()
    }

    fn model(&self) -> AgentModel {
        self.model.clone()
    }

    fn inbox(&self) -> Rc<dyn AgentInbox> {
        Rc::clone(&self.inbox)
    }

    fn status(&self) -> AgentStatus {
        self.registry.status_of(self.session.id())
    }

    fn ctx(&self) -> &Context {
        &self.ctx
    }

    fn followup(&self, message: UserMessage) {
        self.run_turn(message);
    }

    fn steer(&self, message: UserMessage) {
        self.run_turn(message);
    }

    fn inject(&self, _message: UserMessage) {
        // 最小夹具没有队列：inject 不唤醒、也不排队。
    }

    fn send(&self, message: UserMessage, _target: InboxTarget, wakeup: bool) {
        if wakeup {
            self.run_turn(message);
        }
    }

    fn wake(&self) {}

    fn cancel(&self, _cause: AgentCancelCause, _keep_inbox: bool) {}

    fn when_idle(&self) -> LocalBoxFuture<'static, ()> {
        Box::pin(async {})
    }

    fn run_maintenance(
        &self,
        task: AgentMaintenance,
    ) -> LocalBoxFuture<'static, Result<(), DshError>> {
        let token = CancelToken::new();
        Box::pin(async move { task(token).await })
    }
}
