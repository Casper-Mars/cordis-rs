//! B33 的最小 DIY driver 夹具（方案 v1.3 §6.14）：**自己实现 `AgentFace`（15 个方法）与
//! `AgentFactory`**、不接 LLM、不引 `agent_loop` —— 替掉默认 loop 能起一次 turn。
//!
//! 它做什么：
//!
//! - [DiyFactory]：走 §7.1 的创建序（取数据 → 备会话 → 作用域子 Context → 进 `SessionStore` →
//!   公告 `session/created` → `setup` / `commit` → 注册表 `enter` → serial `agent/created` →
//!   交回 `AgentHandle`），`log` 记每一步（用例按它判序）；
//! - [DiyAgent]：15 个方法的最小形态；`followup` 起**一次最小 turn**（`running` → `turn/start` →
//!   `user/message` → `turn/end{completed}` → `idle`），`turns` 记 turn 数；
//! - [EmptyInbox]：`AgentInbox` 的**空**实现（T1 不落 inbox 命令面；T2 的 `LoopInbox` 才是真实现）。
//!
//! 只服务 `tests/p106_registry.rs` 的 `p106_b33_loop_replacement`。**最小夹具不是真驱动**：
//! 不排队、不认领、不重试、不推流 —— 真驱动在 `agent_loop`（T2 / T3）。

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use cordis_core::{Context, LocalBoxFuture};
use dsh_core::agent::{
    fold_model_selection, Agent, AgentCancelCause, AgentFace, AgentFactory, AgentHandle,
    AgentInbox, AgentMaintenance, AgentModel, AgentOptions, AgentRegistry, AgentStartRequest,
    AgentStatus, AgentStatusCell, InboxTarget, LiveOptions,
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
use dsh_core::values::{MessageId, UserMessage};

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

/// 最小 DIY driver 的工厂（`AgentFactory` 的一个实现：自己造 `AgentFace`，不接默认 loop）。
pub struct DiyFactory {
    /// 注册表（事件链与 `enter` / `announce` 从这里拿）。
    pub registry: Rc<AgentRegistry>,
    /// `ctx.sessionData`（`create` 取数据）。
    pub data: Rc<SessionDataService>,
    /// `ctx.sessions`（备会话 / 进场 / 公告）。
    pub sessions: Rc<SessionsService>,
    /// 记录序（`diy:*` 几步）。
    pub log: Rc<RefCell<Vec<String>>>,
    /// DIY driver 跑过的 turn 数（B33 的「能起一次 turn」判据）。
    pub turns: Rc<Cell<usize>>,
}

impl std::fmt::Debug for DiyFactory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiyFactory")
            .field("turns", &self.turns.get())
            .finish_non_exhaustive()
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
        let turns = Rc::clone(&self.turns);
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
            let status = Rc::new(AgentStatusCell::new());
            let concrete = Rc::new(DiyAgent {
                registry: Rc::clone(&registry),
                session: Rc::clone(&session),
                ctx: agent_ctx.clone(),
                options,
                model,
                inbox: Rc::new(EmptyInbox),
                status: Rc::clone(&status),
                turns: Rc::clone(&turns),
                me: RefCell::new(None),
            });
            *concrete.me.borrow_mut() = Some(Rc::downgrade(&concrete));
            let agent: Agent = Rc::clone(&concrete) as Agent;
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
            // ⑦ 交回句柄（放行队列由消费者 followup 触发 —— 最小夹具没有自己的队列）
            log.borrow_mut().push("diy:ready".to_string());
            let teardown = move || -> LocalBoxFuture<'static, Result<(), DshError>> {
                Box::pin(async move {
                    detach.detach();
                    entered.detach();
                    Ok(())
                })
            };
            Ok(AgentHandle::new(agent, teardown))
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
    status: Rc<AgentStatusCell>,
    turns: Rc<Cell<usize>>,
    /// 自指（弱引用）：`agent/status` 的载荷需要那个 `Agent` 句柄面。
    me: RefCell<Option<Weak<DiyAgent>>>,
}

impl std::fmt::Debug for DiyAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiyAgent")
            .field("id", &self.session.id())
            .field("status", &self.status.get())
            .field("turns", &self.turns.get())
            .finish_non_exhaustive()
    }
}

impl DiyAgent {
    /// 自己的句柄面（`Rc<DiyAgent>` 强制转成 `Rc<dyn AgentFace>`；强弱环不泄漏）。
    fn handle(&self) -> Option<Agent> {
        self.me
            .borrow()
            .as_ref()
            .and_then(Weak::upgrade)
            .map(|rc| rc as Agent)
    }

    /// 起一次最小 turn：`running` → `turn/start` → `user/message` → `turn/end{completed}` → `idle`。
    fn run_turn(&self, message: UserMessage) {
        let Some(agent) = self.handle() else {
            return;
        };
        let chain = self.registry.chain();
        self.status.set(chain, &agent, AgentStatus::Running);
        let turn = self.turns.get() as u64 + 1;
        let start = EventInput::new(
            EventPayload::Core(CoreEvent::TurnStart(TurnStartEvent {
                turn,
                extra: Default::default(),
            })),
            None,
        );
        if let Ok(input) = start {
            let _ = self.session.append(input);
        }
        let user = EventInput::new(
            EventPayload::Core(CoreEvent::UserMessage(message)),
            Some(SurfaceIntent::append()),
        );
        if let Ok(input) = user {
            let _ = self.session.append(input);
        }
        let end = EventInput::new(
            EventPayload::Core(CoreEvent::TurnEnd(TurnEndEvent {
                turn,
                reason: TurnEndReason::completed(),
                extra: Default::default(),
            })),
            None,
        );
        if let Ok(input) = end {
            let _ = self.session.append(input);
        }
        self.turns.set(turn as usize);
        self.status.set(chain, &agent, AgentStatus::Idle);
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
        self.status.get()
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
