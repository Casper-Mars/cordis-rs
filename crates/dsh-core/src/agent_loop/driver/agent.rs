//! 默认驱动的**工厂与句柄**（上游口径 `e018ed8`：`AgentFactory.start` + `ReactLoopAgent` 的 15 个方法）。
//!
//! | 项 | 出处 |
//! |---|---|
//! | [`ReactLoopFactory`] | §7.1 的创建序（取数据 → 备会话 → 作用域子 Context → 进 SessionStore → 公告 `session/created` → 恢复中断 claim → `setup` / `commit` → 注册表 `enter` → serial `agent/created` → `track_handle` → 交回 `AgentHandle`） |
//! | [`ReactLoopAgent`] | `AgentFace` 的 15 个方法（**全部委派**到 `LoopControl` / `LoopInbox` / `AgentModel`；主循环在 `driver/mod.rs` 的 turn 循环与 `driver/step.rs`） |
//!
//! 造出 Agent 之后的两处必需接线：`inbox.attach_agent(&agent)` 与 `DriverCore.agent`（事件派发器的句柄，
//! 拆解时清空 —— 断环）。执行器端口用 `control.set_spawner_resolver`（**现读**，见 `wake.rs`）。

use super::*;

// ---- 工厂（§7.1 的创建序）----

/// 默认驱动的创建工厂（`AgentFactory` 的实现；§6.14 的「换 driver = 换工厂」）。
pub struct ReactLoopFactory {
    services: Rc<LoopServices>,
}

impl std::fmt::Debug for ReactLoopFactory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReactLoopFactory")
            .field("has_spawner", &(self.services.spawner)().is_some())
            .finish_non_exhaustive()
    }
}

impl ReactLoopFactory {
    /// 用一组服务造工厂（服务从 `ctx` 取，由硬化插件建好）。
    #[must_use]
    pub fn new(services: Rc<LoopServices>) -> Self {
        ReactLoopFactory { services }
    }
}

impl AgentFactory for ReactLoopFactory {
    fn start(
        &self,
        owner_ctx: Context,
        request: AgentStartRequest,
    ) -> LocalBoxFuture<'static, Result<AgentHandle, DshError>> {
        let services = Rc::clone(&self.services);
        Box::pin(async move {
            let (session_id, meta, start, given_data, source, mode) = match request {
                AgentStartRequest::Create {
                    session_id,
                    meta,
                    start,
                } => (
                    session_id,
                    meta,
                    start,
                    None,
                    SessionStartSource::Startup,
                    crate::session::ConstructionMode::Create,
                ),
                AgentStartRequest::Data { data, start } => (
                    data.header().id.clone(),
                    None,
                    start,
                    Some(data),
                    SessionStartSource::Startup,
                    crate::session::ConstructionMode::Create,
                ),
                AgentStartRequest::Resume { session_id, start } => (
                    session_id,
                    None,
                    start,
                    None,
                    SessionStartSource::Resume,
                    crate::session::ConstructionMode::Restore,
                ),
            };
            // ① 取数据：create ⇒ sessionData.create；resume ⇒ open(write)；data ⇒ 调用方给的。
            let data = match given_data {
                Some(data) => data,
                None => match source {
                    SessionStartSource::Resume => {
                        services.data.open(&session_id, OpenMode::Write).await?
                    }
                    _ => services.data.create(&session_id, meta).await?,
                },
            };
            let keep_data = Rc::clone(&data);
            // ② 备会话。
            let session = services.sessions.prepare(Rc::clone(&data), mode)?;
            // ③ 作用域子 Context + 驱动器（未公告）。
            let scope_key = ScopeKey::new();
            let scope = crate::scope::create_scope(
                &owner_ctx,
                scope_key,
                &crate::scope::CreateScopeOptions::default(),
            )
            .map_err(|err| {
                DshError::new(
                    ErrorCode::DataUnavailable,
                    format!("agent \"{session_id}\": cannot create the agent scope: {err}"),
                )
            })?;
            let agent_ctx = scope.ctx().clone();
            let options = start
                .agent_options
                .clone()
                .unwrap_or_else(|| LiveOptions::constant(AgentOptions::default()));
            let inbox = LoopInbox::new(
                services.projections.inbox_reader(&session),
                Rc::clone(&session),
                Rc::clone(services.registry.events()),
            );
            let model = AgentModel::new(
                services.projections.model_selection_reader(&session),
                Rc::clone(&session),
                options.clone(),
            );
            // 上游 `requestSurfaceGeneration = session.surface.contentGeneration`
            let surface_generation = session
                .surface()
                .map(|surface| surface.content_generation)
                .unwrap_or(0);
            let core = Rc::new(DriverCore {
                session: Rc::clone(&session),
                ctx: agent_ctx.clone(),
                scope: scope_of(&agent_ctx),
                options: options.clone(),
                model: model.clone(),
                inbox: Rc::clone(&inbox),
                registry: Rc::clone(&services.registry),
                services: Rc::clone(&services),
                agent: RefCell::new(None),
                attempt_ordinal: Cell::new(0),
                revision: Cell::new(0),
                header_written: Cell::new(false),
                surface_generation: Cell::new(surface_generation),
            });
            let control = LoopControl::new(LoopControlConfig {
                agent_id: session.id().clone(),
                registry: Rc::clone(&services.registry),
                inbox: Rc::clone(&inbox),
                // 端口**现读**（major 5）：静态字段留 `None`，解析口在下一行接上。
                spawner: None,
                kick: driver_loop(Rc::clone(&core)),
                last_turn: services.registry.turn_boundary_of(&session).last_turn,
                logger: services.logger.clone(),
            });
            control.set_spawner_resolver(Rc::clone(&services.spawner));
            let agent: Agent = Rc::new(ReactLoopAgent {
                control: Rc::clone(&control),
                ctx: agent_ctx.clone(),
                options: options.clone(),
                model,
                inbox: Rc::clone(&inbox),
                session: Rc::clone(&session),
                registry: Rc::clone(&services.registry),
            });
            // 造出 Agent 之后的两处必需接线：inbox 的通知 + 事件派发器的句柄。
            inbox.attach_agent(&agent);
            *core.agent.borrow_mut() = Some(Rc::clone(&agent));
            // ④ 进 SessionStore → 公告 session/created → 恢复中断 claim（在 agent/created 之前）。
            let entered = services.sessions.enter(Rc::clone(&session))?;
            if let Err(err) = services.sessions.announce(&session) {
                entered.detach();
                let _ = keep_data.close().await;
                return Err(err);
            }
            inbox.restore_interrupted();
            // ⑤ setup → 可选 commit（任何一步失败都回滚：逆序拆解 + 原错上抛 + 队列不跑）。
            let setup_outcome = match &start.setup {
                Some(setup) => setup(&agent_ctx, &agent).await,
                None => Ok(None),
            };
            let commit_outcome = match setup_outcome {
                Ok(commit) => match commit {
                    Some(commit) => commit.commit(),
                    None => Ok(()),
                },
                Err(err) => Err(err),
            };
            if let Err(err) = commit_outcome {
                rollback(&control, &entered).await;
                let _ = keep_data.close().await;
                return Err(err);
            }
            // ⑥ 进 AgentRegistry → serial agent/created（source = startup | resume）。
            let detach = services.registry.enter(Rc::clone(&agent))?;
            if let Err(err) = services
                .registry
                .announce(&agent, source, start.cancel.clone())
                .await
            {
                detach.detach();
                entered.detach();
                let _ = keep_data.close().await;
                return Err(err);
            }
            // ⑦ 放行队列（ready）；返回句柄。队列的唤醒由 followup / steer / wake 触发，不在创建期跑。
            let teardown = {
                let control = Rc::clone(&control);
                let core = Rc::clone(&core);
                let services = Rc::clone(&services);
                let id = session.id().clone();
                move || -> LocalBoxFuture<'static, Result<(), DshError>> {
                    Box::pin(async move {
                        // 已就绪那支的拆解序（`agent_loop` 模块分工表）：关起驱动的门 + cancel(disposed)，
                        // 等在跑活动收敛，再摘会话 / 释放作用域、断掉 agent 的强引用环。
                        control.end_lifetime();
                        control.when_idle().await;
                        *core.agent.borrow_mut() = None;
                        detach.detach();
                        entered.detach();
                        services.system_prompt.forget_session(&id);
                        keep_data.close().await
                    })
                }
            };
            let handle = AgentHandle::new(Rc::clone(&agent), teardown);
            services.registry.track_handle(&handle);
            Ok(handle)
        })
    }
}

/// setup / commit 失败的回滚（逆序：未就绪那支的取消是 `cancel(disposed, keep=true)`，再摘已公告的会话）。
async fn rollback(control: &Rc<LoopControl>, entered: &crate::session_store::Entered) {
    control.cancel(AgentCancelCause::Disposed, true);
    control.when_idle().await;
    entered.detach();
}

/// 默认驱动的 Agent（`AgentFace` 的 15 个方法：方法面全部委派到产品侧件，主循环在 `driver/`）。
pub struct ReactLoopAgent {
    control: Rc<LoopControl>,
    ctx: Context,
    options: LiveOptions,
    model: AgentModel,
    inbox: Rc<LoopInbox>,
    session: Rc<Session>,
    registry: Rc<AgentRegistry>,
}

impl std::fmt::Debug for ReactLoopAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReactLoopAgent")
            .field("id", &self.session.id())
            .field("control", &self.control)
            .finish_non_exhaustive()
    }
}

impl AgentFace for ReactLoopAgent {
    fn id(&self) -> crate::session::SessionId {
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
        Rc::clone(&self.inbox) as Rc<dyn AgentInbox>
    }

    fn status(&self) -> AgentStatus {
        self.registry.status_of(self.session.id())
    }

    fn ctx(&self) -> &Context {
        &self.ctx
    }

    fn followup(&self, message: UserMessage) {
        self.control.followup(message);
    }

    fn steer(&self, message: UserMessage) {
        self.control.steer(message);
    }

    fn inject(&self, message: UserMessage) {
        self.control.inject(message);
    }

    fn send(&self, message: UserMessage, target: InboxTarget, wakeup: bool) {
        self.control.send(message, target, wakeup);
    }

    fn wake(&self) {
        self.control.wake();
    }

    fn cancel(&self, cause: AgentCancelCause, keep_inbox: bool) {
        self.control.cancel(cause, keep_inbox);
    }

    fn when_idle(&self) -> LocalBoxFuture<'static, ()> {
        self.control.when_idle()
    }

    fn run_maintenance(
        &self,
        task: AgentMaintenance,
    ) -> LocalBoxFuture<'static, Result<(), DshError>> {
        self.control.run_maintenance(task)
    }
}
