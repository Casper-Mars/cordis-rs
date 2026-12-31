//! P1-06 / T1 的注册表 / 句柄 / 生命周期 / 可替换性账本用例（方案 **v1.3** §9.1 / 附录 A：
//! P106-B1…B9 + P106-B33），外加三块契约面值面（consumed_work / turnBoundary / modelSelection）的
//! fold 与读面用例，以及监听者生命周期（注册方 fiber 卸载自动摘除）的用例。
//!
//! 十条账本用例名逐字是账本的用例列（T6 登记账本时按名比对）：
//! p106_b1_registry_create_get_list / p106_b2_handle_dispose / p106_b3_created_serial /
//! p106_b4_disposed_contained / p106_b5_status_transitions / p106_b6_create_rejects_history /
//! p106_b7_creation_order / p106_b8_setup_failure_rollback / p106_b9_agent_attribution /
//! p106_b33_loop_replacement。
//!
//! **本卡只有契约层**：契约面是 trait（Agent = Rc<dyn AgentFace>，§6.1 / §6.14），创建归工厂
//! （AgentFactory）。用例里的 TestFactory + TestAgent 是 §7.1 创建序与 15 个契约方法的最小替身；
//! 真 turn / step / 活动归属的生产序由 T3（agent_loop）断言，这里不假装已经落地 —— 下面每条 B 用例
//! 的注释都写清「断言落在产品侧哪一件上」。
//!
//! **B5 / B7 / B8 / B9 的判据落在产品侧**：
//! - B5：状态位由注册表持有（AgentRegistry::status_of / set_agent_status），一次 turn 起止恰两条
//!   agent/status 由产品侧的 AgentStatusCell 去重产出；
//! - B7：序来自产品侧事件（session/created 走 on_session_created、agent/created 走事件链）与注册表
//!   状态（setup / commit 时注册表为空、created 时条目已在册），工厂只按契约调用、自己不记序；
//! - B8：断言注册表在 setup 失败后的清理与条目回收（无条目、零 agent/created、零 agent/disposed、
//!   会话已摘除但已写事件保留）；
//! - B9：活动归属按 E4 的替代形态（活动持有者显式把自己的句柄交给融合派发器）——「活动」是
//!   support::diy_driver::run_minimal_turn 这个替身活动体，被验的是产品侧的融合派发器（agent 字段
//!   注入）与作用域准入；真活动的归属由 T3 断言。
//!
//! 源码断言（B1 里）钉两条：values.rs 不 use 任何服务；agent 模块不 use 驱动层。

mod support;

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll};

use cordis_core::{Context, Disposer, Inject, LocalBoxFuture};
use dsh_core::agent::{
    accounts_for_claim, agents_same, apply_model_selection, apply_turn_boundary,
    fold_consumed_work, fold_consumed_work_for_event, fold_model_selection, fold_turn_boundary,
    model_selection_projection, model_switch_notice, turn_boundary_projection, Agent,
    AgentCancelCause, AgentFace, AgentFactory, AgentHandle, AgentInbox, AgentMaintenance,
    AgentModel, AgentOptions, AgentRegistry, AgentRegistryPlugin, AgentSetup, AgentSetupCommit,
    AgentStartOptions, AgentStartRequest, AgentStatus, CreateAgentOptions, DetachFn, InboxTarget,
    LiveOptions, ModelSelection, ModelSelectionProjectionState, ResumeAgentOptions,
    SessionStartSource, StepBoundary, StepBoundaryKind, TurnBoundaryProjection, AGENTS,
    AGENT_INVALID_OPTIONS, AGENT_SPAWNER, MODEL_SELECTION_EVENT, MODEL_SELECTION_PROJECTION_KEY,
    MODEL_SELECTION_STATE_VERSION, NO_AGENT_FACTORY_MESSAGE, TURN_BOUNDARY_PROJECTION_KEY,
    TURN_BOUNDARY_STATE_VERSION,
};
use dsh_core::cancel::CancelToken;
use dsh_core::error::{DshError, ErrorCode};
use dsh_core::scope::{create_scope, CreateScopeOptions, ScopeKey};
use dsh_core::session::{
    ConstructionMode, CoreEvent, EventPayload, RequestHeaderReason, SessionEvent,
    SessionHeaderMeta, SessionId, SessionLogOffset, SessionOrigin, SessionSeq, StepEndEvent,
    StepStartEvent, TurnEndEvent, TurnEndReason, TurnStartEvent,
};
use dsh_core::session_data::SessionDataService;
use dsh_core::session_persistence::ParentSource;
use dsh_core::session_store::{on_session_created, Entered, Session, SessionsService};
use dsh_core::values::{ContentBlock, MessageRole, UserMessage};
use serde_json::{json, Value as JsonValue};
use support::diy_driver::{run_minimal_turn, DiyFactory, EmptyInbox};
use support::runtime::{
    block_on, event_at, log_input, request_header_payload, setup_store, setup_store_in, user_input,
    user_message, StoreHarness,
};

/// AgentFactory::start 的返回形态。
type StartFuture = LocalBoxFuture<'static, Result<AgentHandle, DshError>>;
/// 拆解闭包的返回形态。
type TeardownFuture = LocalBoxFuture<'static, Result<(), DshError>>;
/// 记录序（用例自己的 callback / 产品侧监听者记的串）。
type Log = Rc<RefCell<Vec<String>>>;

// ---- 最小契约实现：15 个方法（status() 从注册表读；真驱动在 T3）----

struct TestAgent {
    registry: Rc<AgentRegistry>,
    session: Rc<Session>,
    ctx: Context,
    options: LiveOptions,
    model: AgentModel,
    inbox: Rc<dyn AgentInbox>,
}

impl TestAgent {
    /// 一次最小 turn：走产品侧的 run_minimal_turn（状态翻转 = 注册表；事件 = 融合派发器）。
    ///
    /// 真 turn 的写入序、准入与工具批归 T3；这里是替身活动体，B5 / B9 靠它把「活动」落下来。
    fn run_turn(&self, message: UserMessage) {
        if let Some(agent) = self.registry.get(self.session.id()) {
            run_minimal_turn(&self.registry, &agent, message);
        }
    }
}

impl AgentFace for TestAgent {
    fn id(&self) -> SessionId {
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

    fn inject(&self, _message: UserMessage) {}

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

/// 造一个契约面的 Agent（Rc<TestAgent> 强制转成 Rc<dyn AgentFace>）。
fn build_agent(
    registry: &Rc<AgentRegistry>,
    session: Rc<Session>,
    ctx: Context,
    options: LiveOptions,
) -> Agent {
    let reader = {
        let session = Rc::clone(&session);
        Rc::new(move || fold_model_selection(&session.own_events()))
    };
    let model = AgentModel::new(reader, Rc::clone(&session), options.clone());
    Rc::new(TestAgent {
        registry: Rc::clone(registry),
        session,
        ctx,
        options,
        model,
        inbox: Rc::new(EmptyInbox),
    }) as Agent
}

// ---- 测试替身：§7.1 创建序的最小工厂（只按契约调用，自己不记序）----

struct TestFactory {
    data: Rc<SessionDataService>,
    sessions: Rc<SessionsService>,
    registry: Rc<AgentRegistry>,
    /// 「放行队列」的替身计数：真驱动在这里起 turn（T3）；B7 断言它在 agent/created 之后才动。
    model_calls: Rc<Cell<usize>>,
}

impl AgentFactory for TestFactory {
    fn start(&self, owner_ctx: Context, request: AgentStartRequest) -> StartFuture {
        let data_service = Rc::clone(&self.data);
        let sessions = Rc::clone(&self.sessions);
        let registry = Rc::clone(&self.registry);
        let model_calls = Rc::clone(&self.model_calls);
        Box::pin(async move {
            let (session_id, meta, start, given_data, source) = match request {
                AgentStartRequest::Create {
                    session_id,
                    meta,
                    start,
                } => (session_id, meta, start, None, SessionStartSource::Startup),
                AgentStartRequest::Data { data, start } => {
                    let id = data.header().id.clone();
                    (id, None, start, Some(data), SessionStartSource::Startup)
                }
                AgentStartRequest::Resume { session_id, start } => {
                    (session_id, None, start, None, SessionStartSource::Resume)
                }
            };
            // ① 取数据
            let data = match given_data {
                Some(data) => data,
                None => data_service.create(&session_id, meta).await?,
            };
            let keep_data = Rc::clone(&data);
            // ② 备会话
            let session = sessions.prepare(Rc::clone(&data), ConstructionMode::Create)?;
            // ③ 作用域子 Context + 契约实现（未公告）
            let scope =
                create_scope(&owner_ctx, ScopeKey::new(), &CreateScopeOptions::default())
                    .map_err(|err| DshError::new(ErrorCode::DataUnavailable, err.to_string()))?;
            let agent_ctx = scope.ctx().clone();
            let options = start
                .agent_options
                .clone()
                .unwrap_or_else(|| LiveOptions::constant(AgentOptions::default()));
            let agent = build_agent(&registry, Rc::clone(&session), agent_ctx.clone(), options);
            // ④ 进 SessionStore → 公告 session/created
            let entered = sessions.enter(Rc::clone(&session))?;
            if let Err(err) = sessions.announce(&session) {
                entered.detach();
                let _ = keep_data.close().await;
                return Err(err);
            }
            // ⑤ setup → 可选 commit（任一步失败：逆序拆解、原错上抛、队列不跑）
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
            // ⑦ 造句柄、登记给注册表（工厂卸载时先停句柄再摘工厂），放行队列、交回消费者
            let teardown = move || -> TeardownFuture {
                Box::pin(async move {
                    detach.detach();
                    entered.detach();
                    Ok(())
                })
            };
            let handle = AgentHandle::new(agent, teardown);
            registry.track_handle(&handle);
            model_calls.set(model_calls.get() + 1);
            Ok(handle)
        })
    }
}

// ---- 夹具 ----

struct Harness {
    root: Context,
    store: StoreHarness,
    registry: Rc<AgentRegistry>,
    model_calls: Rc<Cell<usize>>,
    /// 工厂注册返回的 Disposer（挂在 root ctx 的 fiber 上）：留在这里表达「Disposer 必须被留着」。
    _factory: Disposer,
}

fn harness() -> Harness {
    let root = Context::root();
    let store = setup_store_in(&root);
    let fiber = root
        .plugin(AgentRegistryPlugin, JsonValue::Null)
        .expect("load agent-registry plugin");
    block_on(fiber.await_settled()).expect("agent-registry plugin active");
    let registry = root.get(&AGENTS).expect("agents service");
    let model_calls = Rc::new(Cell::new(0));
    let factory = Rc::new(TestFactory {
        data: Rc::clone(&store.data_service),
        sessions: Rc::clone(&store.sessions),
        registry: Rc::clone(&registry),
        model_calls: Rc::clone(&model_calls),
    });
    let factory_disposer = registry
        .set_factory(&root, factory)
        .expect("register the agent factory");
    Harness {
        root,
        store,
        registry,
        model_calls,
        _factory: factory_disposer,
    }
}

impl Harness {
    fn create(&self, options: CreateAgentOptions) -> Result<AgentHandle, DshError> {
        block_on(self.registry.create(options))
    }

    fn agent(&self, id: &str) -> Agent {
        let session_id = SessionId::new(id).expect("session id");
        self.registry.get(&session_id).expect("live agent")
    }

    /// 一个只 enter 不 announce 的 Agent（新会话 + 作用域子 Context）。
    fn unannounced_agent(&self, id: &str) -> (Agent, DetachFn, Entered) {
        let (session, entered) = self.store.open_session(id);
        let scope = create_scope(&self.root, ScopeKey::new(), &CreateScopeOptions::default())
            .expect("scope");
        let options = LiveOptions::constant(AgentOptions::default());
        let agent = build_agent(&self.registry, session, scope.ctx().clone(), options);
        let detach = self.registry.enter(Rc::clone(&agent)).expect("enter");
        (agent, detach, entered)
    }
}

/// 去掉注释后的代码行（源码断言用；行注释里提到的名字不算 use）。
fn code_lines(source: &str) -> Vec<String> {
    source
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.starts_with("//") {
                return None;
            }
            Some(line.split("//").next().unwrap_or("").to_string())
        })
        .collect()
}

fn assert_no_use(file: &str, source: &str, forbidden: &[&str]) {
    for line in code_lines(source) {
        for needle in forbidden {
            assert!(
                !line.contains(needle),
                "{file}: forbidden reference {needle:?} in code line: {line}"
            );
        }
    }
}

// ---- P106-B1：注册表 create 分配 / 指定 id，get，list 保注册序（判法：三个活条目 + 一次冲突） ----

#[test]
fn p106_b1_registry_create_get_list() {
    // 源码断言 ①：agent::values 不 use 任何服务（连契约服务层 registry 也不引 —— 契约面在 face.rs）。
    assert_no_use(
        "src/agent/values.rs",
        include_str!("../src/agent/values.rs"),
        &[
            "crate::session_store",
            "crate::session_data",
            "crate::session_projection",
            "crate::session_persistence",
            "crate::tools",
            "crate::system_prompt",
            "crate::llm::service",
            "crate::agent_loop",
            "crate::agent::registry",
        ],
    );
    // 源码断言 ②：agent 模块不 use 驱动层（§4.2 规则 1）。
    for (file, source) in [
        (
            "src/agent/values.rs",
            include_str!("../src/agent/values.rs"),
        ),
        ("src/agent/face.rs", include_str!("../src/agent/face.rs")),
        (
            "src/agent/events.rs",
            include_str!("../src/agent/events.rs"),
        ),
        (
            "src/agent/registry.rs",
            include_str!("../src/agent/registry.rs"),
        ),
        (
            "src/agent/projection.rs",
            include_str!("../src/agent/projection.rs"),
        ),
        (
            "src/agent/model_selection.rs",
            include_str!("../src/agent/model_selection.rs"),
        ),
        (
            "src/agent/consumed_work.rs",
            include_str!("../src/agent/consumed_work.rs"),
        ),
        ("src/agent/mod.rs", include_str!("../src/agent/mod.rs")),
    ] {
        assert_no_use(file, source, &["agent_loop"]);
    }

    let harness = harness();
    assert!(
        harness.registry.list().is_empty(),
        "a fresh registry is empty"
    );

    // 指定 id
    let first = harness
        .create(CreateAgentOptions {
            id: Some(SessionId::new("s1").expect("id")),
            ..CreateAgentOptions::default()
        })
        .expect("create s1");
    // 缺省 id ⇒ 注册表分配（走 P1-01 的 SessionId 校验）
    let second = harness
        .create(CreateAgentOptions::default())
        .expect("create with allocated id");
    let third = harness
        .create(CreateAgentOptions {
            id: Some(SessionId::new("s3").expect("id")),
            ..CreateAgentOptions::default()
        })
        .expect("create s3");
    assert_eq!(
        second.agent().id().as_str(),
        "agent-1",
        "the registry allocates the next agent id"
    );

    // get(id) 取活条目（同一个句柄面：契约面是 Rc<dyn AgentFace>，按 Rc 同一性比）
    let looked_up = harness.agent("s1");
    assert!(
        agents_same(&looked_up, first.agent()),
        "get returns the same handle"
    );
    assert!(
        agents_same(&harness.agent("agent-1"), second.agent()),
        "get returns the allocated agent"
    );
    assert!(
        agents_same(&harness.agent("s3"), third.agent()),
        "get returns the third agent"
    );
    // list() 按注册序
    let listed: Vec<String> = harness
        .registry
        .list()
        .iter()
        .map(|agent| agent.id().as_str().to_string())
        .collect();
    assert_eq!(
        listed,
        vec!["s1", "agent-1", "s3"],
        "list() keeps registration order"
    );
    // 三个活条目 + 一次冲突：同 id 再进即拒
    let conflict = harness
        .registry
        .enter(Rc::clone(first.agent()))
        .expect_err("a duplicate id is rejected");
    assert_eq!(conflict.code(), ErrorCode::StoreDuplicateId);
    assert!(
        conflict
            .message()
            .contains(r#"agent "s1" is already registered"#),
        "conflict text: {}",
        conflict.message()
    );
    assert_eq!(
        harness.registry.list().len(),
        3,
        "the conflict changes nothing"
    );

    // 没有工厂就 create / resume 是早失败（§5.5 的文本）
    let bare = Rc::new(AgentRegistry::new(&harness.root));
    let no_factory = block_on(bare.create(CreateAgentOptions::default()))
        .expect_err("create without a factory fails");
    assert_eq!(no_factory.code(), ErrorCode::DataUnavailable);
    assert_eq!(no_factory.message(), NO_AGENT_FACTORY_MESSAGE);
    let no_factory_resume = block_on(bare.resume(ResumeAgentOptions {
        resume_session_id: SessionId::new("s1").expect("id"),
        start: AgentStartOptions::default(),
    }))
    .expect_err("resume without a factory fails");
    assert_eq!(no_factory_resume.message(), NO_AGENT_FACTORY_MESSAGE);
    // create_from_data 同一条早失败（入场即接管所有权）。
    let data = harness.store.create_data("data-1");
    let no_factory_data = block_on(bare.create_from_data(data, AgentStartOptions::default()))
        .expect_err("create_from_data without a factory fails");
    assert_eq!(no_factory_data.message(), NO_AGENT_FACTORY_MESSAGE);

    // 工厂唯一注册：重复注册即拒（§6.2 setFactory / §6.14）；注册挂在调用方 ctx 的 fiber 上。
    let duplicate_factory = harness
        .registry
        .set_factory(
            &harness.root,
            Rc::new(TestFactory {
                data: Rc::clone(&harness.store.data_service),
                sessions: Rc::clone(&harness.store.sessions),
                registry: Rc::clone(&harness.registry),
                model_calls: Rc::clone(&harness.model_calls),
            }),
        )
        .expect_err("a second factory is rejected");
    assert_eq!(
        duplicate_factory.code,
        cordis_core::ErrorCode::LifecycleServiceConflict,
        "duplicate factory code"
    );
    assert!(
        duplicate_factory
            .message
            .contains("an agent factory is already registered"),
        "duplicate factory text: {}",
        duplicate_factory.message
    );

    // 缺省 id 跳过已占用的号（m8）：显式建过 agent-2 之后，再走缺省 id 拿到 agent-3，不撞号。
    let explicit = harness
        .create(CreateAgentOptions {
            id: Some(SessionId::new("agent-2").expect("id")),
            ..CreateAgentOptions::default()
        })
        .expect("create agent-2 explicitly");
    assert_eq!(explicit.agent().id().as_str(), "agent-2");
    let skipped = harness
        .create(CreateAgentOptions::default())
        .expect("create with an allocated id after an explicit agent-2");
    assert_eq!(
        skipped.agent().id().as_str(),
        "agent-3",
        "the allocator skips ids that are already live"
    );

    // resume 从 crate 外可调：复开一个已存会话（来源 = resume），拿到句柄后能 dispose。
    let sources: Rc<RefCell<Vec<(String, SessionStartSource)>>> = Rc::new(RefCell::new(Vec::new()));
    let record = Rc::clone(&sources);
    let resume_listener = harness
        .registry
        .events()
        .on_created(&harness.root, move |event| {
            Rc::clone(&record)
                .borrow_mut()
                .push((event.agent.id().as_str().to_string(), event.source));
            Box::pin(async move { Ok(()) })
        })
        .expect("register the resume observer");
    let live = harness
        .create(CreateAgentOptions {
            id: Some(SessionId::new("res-1").expect("id")),
            ..CreateAgentOptions::default()
        })
        .expect("create res-1");
    block_on(live.dispose()).expect("dispose res-1");
    let resumed = block_on(harness.registry.resume(ResumeAgentOptions {
        resume_session_id: SessionId::new("res-1").expect("id"),
        start: AgentStartOptions::default(),
    }))
    .expect("resume res-1");
    assert_eq!(resumed.agent().id().as_str(), "res-1");
    assert!(
        agents_same(&harness.agent("res-1"), resumed.agent()),
        "resume returns a live handle in the registry"
    );
    assert_eq!(
        sources.borrow().clone(),
        vec![
            ("res-1".to_string(), SessionStartSource::Startup),
            ("res-1".to_string(), SessionStartSource::Resume),
        ],
        "resume announces with source = resume"
    );
    block_on(resumed.dispose()).expect("dispose the resumed agent");
    assert!(
        harness
            .registry
            .get(&SessionId::new("res-1").expect("id"))
            .is_none(),
        "dispose removes the resumed agent from the registry"
    );
    block_on(resume_listener.dispose());
}

// ---- P106-B2：AgentHandle.dispose 幂等、等同一份收敛、失败上抛（判法：两次调用 + 注入一次失败） ----

/// 第一次 poll 回 Pending、之后回 Ready（同一条挂起流上的两次等待用）。
struct PendOnce {
    polled: bool,
}

impl Future for PendOnce {
    type Output = Result<(), DshError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        if self.polled {
            return Poll::Ready(Ok(()));
        }
        self.polled = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

#[test]
fn p106_b2_handle_dispose() {
    let harness = harness();
    let created = harness
        .create(CreateAgentOptions::default())
        .expect("create");
    let agent = Rc::clone(created.agent());

    // 两次 dispose 等同一份，且拆解只跑一次（一条挂起的流）。
    let runs = Rc::new(Cell::new(0));
    let counter = Rc::clone(&runs);
    let handle = AgentHandle::new(Rc::clone(&agent), move || -> TeardownFuture {
        counter.set(counter.get() + 1);
        Box::pin(PendOnce { polled: false })
    });
    let (first, second) = block_on(async move {
        let first = handle.dispose();
        let second = handle.dispose();
        (first.await, second.await)
    });
    assert!(first.is_ok(), "the first dispose converges: {first:?}");
    assert!(second.is_ok(), "the second dispose reuses it: {second:?}");
    assert_eq!(runs.get(), 1, "the teardown runs exactly once");

    // 注入一次失败：原错原样上抛，两次调用拿到同一份失败。
    let failure_runs = Rc::new(Cell::new(0));
    let failure_counter = Rc::clone(&failure_runs);
    let failing = AgentHandle::new(agent, move || -> TeardownFuture {
        failure_counter.set(failure_counter.get() + 1);
        Box::pin(async move {
            Err(DshError::new(
                ErrorCode::DataUnavailable,
                "teardown injected failure",
            ))
        })
    });
    let first_failure = block_on(failing.dispose()).expect_err("the injected failure propagates");
    assert_eq!(first_failure.message(), "teardown injected failure");
    let second_failure =
        block_on(failing.dispose()).expect_err("the same failure is returned again");
    assert_eq!(
        second_failure, first_failure,
        "both calls see the same failure"
    );
    assert_eq!(failure_runs.get(), 1, "a failed teardown is not retried");

    // 工厂给的句柄拆解会走注册表的摘除（条目移除）。
    let disposed = harness
        .create(CreateAgentOptions::default())
        .expect("create second agent");
    assert!(
        harness.registry.get(&disposed.agent().id()).is_some(),
        "the agent is live before dispose"
    );
    block_on(disposed.dispose()).expect("dispose the created agent");
    assert!(
        harness.registry.get(&disposed.agent().id()).is_none(),
        "dispose removes the registry entry through its detach"
    );
}

// ---- P106-B3：agent/created 是 serial，source = startup | resume（判法：两个监听者的调用序 + source） ----

#[test]
fn p106_b3_created_serial() {
    let harness = harness();
    let trace: Log = Rc::new(RefCell::new(Vec::new()));
    let sources: Rc<RefCell<Vec<(String, SessionStartSource, String)>>> =
        Rc::new(RefCell::new(Vec::new()));

    // 两个监听者：按注册序被等完（每个都先记开始、在返回的 future 里等一段、再记结束）。
    let first_trace = Rc::clone(&trace);
    let first_sources = Rc::clone(&sources);
    let first = harness
        .registry
        .events()
        .on_created(&harness.root, move |event| {
            let trace = Rc::clone(&first_trace);
            let sources = Rc::clone(&first_sources);
            sources.borrow_mut().push((
                "first".to_string(),
                event.source,
                event.agent.id().as_str().to_string(),
            ));
            trace.borrow_mut().push("first-start".to_string());
            Box::pin(async move {
                trace.borrow_mut().push("first-await".to_string());
                trace.borrow_mut().push("first-end".to_string());
                Ok(())
            })
        })
        .expect("register the first agent/created listener");
    let second_trace = Rc::clone(&trace);
    let second_sources = Rc::clone(&sources);
    let second = harness
        .registry
        .events()
        .on_created(&harness.root, move |event| {
            let trace = Rc::clone(&second_trace);
            let sources = Rc::clone(&second_sources);
            sources.borrow_mut().push((
                "second".to_string(),
                event.source,
                event.agent.id().as_str().to_string(),
            ));
            trace.borrow_mut().push("second-start".to_string());
            Box::pin(async move {
                trace.borrow_mut().push("second-end".to_string());
                Ok(())
            })
        })
        .expect("register the second agent/created listener");

    let handle = harness
        .create(CreateAgentOptions {
            id: Some(SessionId::new("serial-1").expect("id")),
            ..CreateAgentOptions::default()
        })
        .expect("create");
    assert_eq!(
        trace.borrow().clone(),
        vec![
            "first-start",
            "first-await",
            "first-end",
            "second-start",
            "second-end"
        ],
        "serial listeners are awaited in registration order"
    );
    let seen = sources.borrow().clone();
    assert_eq!(seen.len(), 2, "both listeners ran");
    assert_eq!(seen[0].0, "first");
    assert_eq!(seen[1].0, "second");
    assert_eq!(seen[0].1, SessionStartSource::Startup, "startup source");
    assert_eq!(seen[1].1, SessionStartSource::Startup, "startup source");
    assert_eq!(seen[0].2, "serial-1", "the listener sees the created agent");
    assert_eq!(seen[1].2, "serial-1");
    assert_eq!(
        handle.agent().id().as_str(),
        "serial-1",
        "announce settles before create returns"
    );

    // 配对口径（m7 / I2）：按「已开始公告」算 —— 公告一开始，摘除就补一条 agent/disposed。
    let disposed_seen: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let record = Rc::clone(&disposed_seen);
    let disposed_listener = harness
        .registry
        .events()
        .on_disposed(&harness.root, move |event| {
            Rc::clone(&record)
                .borrow_mut()
                .push(event.agent.id().as_str().to_string());
        })
        .expect("register the agent/disposed observer");

    // serial：第一个 Err 即 bail，后面的监听者被跳过，原错上抛到 create。
    let bail_trace: Log = Rc::new(RefCell::new(Vec::new()));
    let bail = Rc::clone(&bail_trace);
    let failing = harness
        .registry
        .events()
        .on_created(&harness.root, move |_| {
            Rc::clone(&bail).borrow_mut().push("failing".to_string());
            Box::pin(async move {
                Err(DshError::new(
                    ErrorCode::DataUnavailable,
                    "created listener rejected",
                ))
            })
        })
        .expect("register the failing listener");
    let skipped = Rc::clone(&bail_trace);
    let skipped_listener = harness
        .registry
        .events()
        .on_created(&harness.root, move |_| {
            Rc::clone(&skipped).borrow_mut().push("skipped".to_string());
            Box::pin(async move { Ok(()) })
        })
        .expect("register the skipped listener");
    let failed = harness
        .create(CreateAgentOptions::default())
        .expect_err("a failing created listener fails creation");
    assert_eq!(failed.message(), "created listener rejected");
    assert_eq!(bail_trace.borrow().clone(), vec!["failing".to_string()]);
    assert_eq!(
        harness.registry.list().len(),
        1,
        "the failed creation is rolled back out of the registry"
    );
    assert_eq!(
        disposed_seen.borrow().clone(),
        vec!["agent-1".to_string()],
        "a creation whose agent/created dispatch already started is paired with one agent/disposed on rollback"
    );

    // 摘除凭据随 Disposer 走：摘掉之后不再被调。
    block_on(first.dispose());
    block_on(second.dispose());
    block_on(failing.dispose());
    block_on(skipped_listener.dispose());
    block_on(disposed_listener.dispose());
    trace.borrow_mut().clear();
    let third = harness
        .create(CreateAgentOptions::default())
        .expect("create after disposers");
    assert!(
        trace.borrow().is_empty(),
        "disposed listeners are not called again"
    );
    // 被拒的那次创建已经用掉了 agent-1（id 分配不回收；上游的 UUID 也一样）。
    assert_eq!(third.agent().id().as_str(), "agent-2");
}

// ---- P106-B4：agent/disposed 是 emit，监听者失败被吞进日志（判法：抛错监听者 + 正常监听者） ----

#[test]
fn p106_b4_disposed_contained() {
    let harness = harness();
    let seen: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));

    // 抛错（panic）监听者在前：不许影响后面的，也不许阻断拆解。
    let panicking = harness
        .registry
        .events()
        .on_disposed(&harness.root, |_| panic!("disposed listener panic"))
        .expect("register the panicking listener");
    let recording = Rc::clone(&seen);
    let normal = harness
        .registry
        .events()
        .on_disposed(&harness.root, move |event| {
            Rc::clone(&recording)
                .borrow_mut()
                .push(event.agent.id().as_str().to_string());
        })
        .expect("register the normal listener");

    let handle = harness
        .create(CreateAgentOptions {
            id: Some(SessionId::new("disposed-1").expect("id")),
            ..CreateAgentOptions::default()
        })
        .expect("create");
    let id = handle.agent().id().clone();
    block_on(handle.dispose()).expect("dispose is not blocked by a panicking listener");
    assert_eq!(
        seen.borrow().clone(),
        vec!["disposed-1".to_string()],
        "the later listener still runs"
    );
    assert!(
        harness.registry.get(&id).is_none(),
        "the entry is removed even though a listener panicked"
    );
    assert!(harness.registry.list().is_empty());

    // 没公告过的条目摘除不发 agent/disposed（I2：created 与 disposed 一一配对）。
    seen.borrow_mut().clear();
    let (agent, detach, _entered) = harness.unannounced_agent("unannounced-1");
    assert!(harness.registry.get(&agent.id()).is_some());
    detach.detach();
    assert!(
        harness.registry.get(&agent.id()).is_none(),
        "detach removes an unannounced entry"
    );
    assert!(
        seen.borrow().is_empty(),
        "an unannounced entry emits no agent/disposed"
    );
    // 摘除是单次的、绑死那一个条目：再摘一次无副作用。
    detach.detach();
    assert!(seen.borrow().is_empty());

    // 公告期间到达的摘除请求延后到 serial 派发结算后执行（D-P1-06-06：监听者看到同一个活条目）。
    let during: Rc<RefCell<Vec<bool>>> = Rc::new(RefCell::new(Vec::new()));
    let (agent, detach, _entered) = harness.unannounced_agent("deferred-live");
    assert!(harness.registry.get(&agent.id()).is_some());
    let live_id = agent.id().clone();
    let created_view = Rc::clone(&during);
    let created_registry = Rc::clone(&harness.registry);
    let created_detach = detach.clone();
    let created_listener = harness
        .registry
        .events()
        .on_created(&harness.root, move |_| {
            // 监听者看到的是同一个活条目；它在派发里请求摘除。
            created_view
                .borrow_mut()
                .push(created_registry.get(&live_id).is_some());
            created_detach.detach();
            Box::pin(async move { Ok(()) })
        })
        .expect("register the deferred-detach observer");
    block_on(
        harness
            .registry
            .announce(&agent, SessionStartSource::Startup, None),
    )
    .expect("announce");
    assert_eq!(
        during.borrow().clone(),
        vec![true],
        "the entry stays live for the whole agent/created dispatch"
    );
    assert!(
        harness.registry.get(&agent.id()).is_none(),
        "the deferred detach runs after the serial dispatch settles"
    );
    assert_eq!(
        seen.borrow().clone(),
        vec![agent.id().as_str().to_string()],
        "the deferred detach emits the paired agent/disposed"
    );
    block_on(created_listener.dispose());

    block_on(panicking.dispose());
    block_on(normal.dispose());
}

// ---- P106-B5：agent/status 只在 idle / running 变换时发（判法：一 turn 起止恰两条） ----
//
// 产品侧被验的是：状态位由注册表持有（status_of / set_agent_status）、去重在产品侧的 AgentStatusCell。
// 「活动」是替身活动体 run_minimal_turn（一次最小 turn）；真 turn 的完整生命周期由 T3 断言。

#[test]
fn p106_b5_status_transitions() {
    let harness = harness();
    let statuses: Rc<RefCell<Vec<AgentStatus>>> = Rc::new(RefCell::new(Vec::new()));
    let recorded = Rc::clone(&statuses);
    let listener = harness
        .registry
        .events()
        .on_status(&harness.root, move |event| {
            Rc::clone(&recorded).borrow_mut().push(event.status);
        })
        .expect("register the agent/status listener");

    let handle = harness
        .create(CreateAgentOptions {
            id: Some(SessionId::new("status-1").expect("id")),
            ..CreateAgentOptions::default()
        })
        .expect("create");
    let agent = Rc::clone(handle.agent());
    let id = agent.id();
    assert_eq!(
        harness.registry.status_of(&id),
        AgentStatus::Idle,
        "a new agent starts idle"
    );
    assert_eq!(agent.status(), AgentStatus::Idle);
    assert!(
        statuses.borrow().is_empty(),
        "creation emits no agent/status"
    );

    // 一次 turn 的起止（替身活动体：followup 跑一次最小 turn）：恰两条 running / idle。
    agent.followup(user_message("status-u1", "turn one"));
    assert_eq!(
        statuses.borrow().clone(),
        vec![AgentStatus::Running, AgentStatus::Idle],
        "one turn start-to-end is exactly two agent/status events"
    );
    assert_eq!(agent.status(), AgentStatus::Idle);

    // 重复的同一状态不发声：注册表收同一状态回 false、不发第二条。
    assert!(
        !harness.registry.set_agent_status(&id, AgentStatus::Idle),
        "setting idle again emits nothing"
    );
    assert_eq!(statuses.borrow().len(), 2);
    // 真的变了才发（并回 true）。
    assert!(harness.registry.set_agent_status(&id, AgentStatus::Running));
    assert!(harness.registry.set_agent_status(&id, AgentStatus::Idle));
    assert_eq!(
        statuses.borrow().clone(),
        vec![
            AgentStatus::Running,
            AgentStatus::Idle,
            AgentStatus::Running,
            AgentStatus::Idle
        ],
        "each real transition is exactly one agent/status event"
    );
    // 没在册的 id：换状态是空操作（不为不在册的 Agent 发事件）。
    assert!(!harness
        .registry
        .set_agent_status(&SessionId::new("ghost").expect("id"), AgentStatus::Running));
    assert_eq!(statuses.borrow().len(), 4);
    block_on(listener.dispose());
}

// ---- P106-B6：create 只起空会话：seeded / 继承事件输入被拒（判法：三个非法输入各一次） ----

#[test]
fn p106_b6_create_rejects_history() {
    let harness = harness();
    let seeded = SessionHeaderMeta {
        is_seeded: true,
        ..SessionHeaderMeta::default()
    };
    let illegal_inputs = [
        CreateAgentOptions {
            meta: Some(seeded),
            ..CreateAgentOptions::default()
        },
        CreateAgentOptions {
            inherited_event_count: Some(SessionLogOffset::new(1)),
            ..CreateAgentOptions::default()
        },
        CreateAgentOptions {
            parent_source: Some(ParentSource {
                session_id: SessionId::new("parent").expect("parent id"),
                end_seq: SessionLogOffset::new(0),
                continuation: Vec::new(),
            }),
            ..CreateAgentOptions::default()
        },
    ];
    for options in illegal_inputs {
        let err = harness
            .create(options)
            .expect_err("history inputs are rejected on create");
        assert_eq!(err.code(), ErrorCode::HeaderInvalid);
        assert!(
            err.message().contains("starts an empty Session"),
            "message: {}",
            err.message()
        );
        assert!(
            err.message().contains(AGENT_INVALID_OPTIONS),
            "the message carries the identifier: {}",
            err.message()
        );
    }
    assert!(
        harness.registry.list().is_empty(),
        "a rejected create registers nothing"
    );
    assert_eq!(
        harness.model_calls.get(),
        0,
        "no model call on a rejected create"
    );

    // 正对照：合法的 meta（五项之内）照样能起。
    let ok = harness
        .create(CreateAgentOptions {
            meta: Some(SessionHeaderMeta {
                cwd: Some("/tmp/p106".to_string()),
                agent_preset: Some("default".to_string()),
                delegation_depth: Some(0),
                origin: Some(SessionOrigin::Subagent),
                ..SessionHeaderMeta::default()
            }),
            ..CreateAgentOptions::default()
        })
        .expect("a legal create still works");
    assert_eq!(harness.registry.list().len(), 1);
    assert_eq!(
        ok.agent().session().header().cwd.as_deref(),
        Some("/tmp/p106"),
        "the meta reaches the session header"
    );
}

// ---- P106-B7：创建序：session/created → setup → commit → agent/created → 放行队列 ----
//
// 判据落在产品侧：序来自产品事件（on_session_created、事件链的 agent/created）与注册表状态
// （setup / commit 时注册表为空、created 时条目已在册且队列未放行）。工厂只按契约调用、自己不记序。

#[test]
fn p106_b7_creation_order() {
    let harness = harness();
    let trace: Log = Rc::new(RefCell::new(Vec::new()));

    let session_trace = Rc::clone(&trace);
    let session_listener = on_session_created(&harness.root, move |session| {
        Rc::clone(&session_trace)
            .borrow_mut()
            .push(format!("session/created:{}", session.id()));
        Ok(())
    })
    .expect("register session/created listener");

    // 产品侧探针：agent/created 那一刻（条目在册?，队列放行计数）
    let created_probe: Rc<RefCell<Vec<(bool, usize)>>> = Rc::new(RefCell::new(Vec::new()));
    let probe = Rc::clone(&created_probe);
    let probe_registry = Rc::clone(&harness.registry);
    let probe_calls = Rc::clone(&harness.model_calls);
    let created_trace = Rc::clone(&trace);
    let created_listener = harness
        .registry
        .events()
        .on_created(&harness.root, move |event| {
            probe.borrow_mut().push((
                probe_registry.get(&event.agent.id()).is_some(),
                probe_calls.get(),
            ));
            Rc::clone(&created_trace)
                .borrow_mut()
                .push(format!("agent/created:{}", event.agent.id()));
            Box::pin(async move { Ok(()) })
        })
        .expect("register agent/created listener");

    // setup / commit：产品侧探针 = 各自那一刻注册表里有没有这个条目（应当没有：还没 enter）
    let unpublished: Rc<RefCell<Vec<bool>>> = Rc::new(RefCell::new(Vec::new()));
    let setup_trace = Rc::clone(&trace);
    let setup_unpublished = Rc::clone(&unpublished);
    let setup_registry = Rc::clone(&harness.registry);
    let setup: AgentSetup = Rc::new(move |_ctx, agent| {
        let id = agent.id();
        let trace = Rc::clone(&setup_trace);
        let probe = Rc::clone(&setup_unpublished);
        let registry = Rc::clone(&setup_registry);
        trace.borrow_mut().push("setup".to_string());
        probe.borrow_mut().push(registry.get(&id).is_some());
        let commit_trace = Rc::clone(&trace);
        let commit_probe = Rc::clone(&probe);
        let commit_registry = Rc::clone(&registry);
        Box::pin(async move {
            Ok(Some(AgentSetupCommit::new(move || {
                commit_trace.borrow_mut().push("commit".to_string());
                commit_probe
                    .borrow_mut()
                    .push(commit_registry.get(&id).is_some());
                Ok(())
            })))
        })
    });

    let handle = harness
        .create(CreateAgentOptions {
            id: Some(SessionId::new("order-1").expect("id")),
            start: AgentStartOptions {
                setup: Some(setup),
                ..AgentStartOptions::default()
            },
            ..CreateAgentOptions::default()
        })
        .expect("create");

    assert_eq!(
        trace.borrow().clone(),
        vec![
            "session/created:order-1",
            "setup",
            "commit",
            "agent/created:order-1",
        ],
        "§7.1 creation order: session/created then setup then commit then agent/created"
    );
    assert_eq!(
        unpublished.borrow().clone(),
        vec![false, false],
        "setup and commit run before the registry entry exists"
    );
    assert_eq!(
        created_probe.borrow().clone(),
        vec![(true, 0)],
        "agent/created sees a live entry and a queue that has not been released yet"
    );
    assert_eq!(
        harness.model_calls.get(),
        1,
        "the queue is released after agent/created (create returns with the release done)"
    );
    assert_eq!(
        handle.agent().id().as_str(),
        "order-1",
        "create returns the agent after its announcement settled"
    );
    assert!(
        harness.registry.get(&handle.agent().id()).is_some(),
        "the published agent is live"
    );
    block_on(session_listener.dispose());
    block_on(created_listener.dispose());
}

// ---- P106-B8：setup 失败回滚：逆序拆解、原错上抛、队列不跑（判法：失败注入 + 断言零调用） ----
//
// 判据落在产品侧：注册表在 setup 失败后的清理与条目回收（无条目、零 agent/created、零 agent/disposed、
// 会话从 SessionStore 摘掉但已写事件保留）。

#[test]
fn p106_b8_setup_failure_rollback() {
    let harness = harness();
    let created_count = Rc::new(Cell::new(0usize));
    let record = Rc::clone(&created_count);
    let created_listener = harness
        .registry
        .events()
        .on_created(&harness.root, move |_| {
            record.set(record.get() + 1);
            Box::pin(async move { Ok(()) })
        })
        .expect("register the agent/created counter");
    let disposed_count = Rc::new(Cell::new(0usize));
    let record = Rc::clone(&disposed_count);
    let disposed_listener = harness
        .registry
        .events()
        .on_disposed(&harness.root, move |_| {
            record.set(record.get() + 1);
        })
        .expect("register the agent/disposed counter");

    let captured: Rc<RefCell<Option<Rc<Session>>>> = Rc::new(RefCell::new(None));
    let seen = Rc::clone(&captured);
    let setup: AgentSetup = Rc::new(move |_ctx, agent| {
        let seen = Rc::clone(&seen);
        let session = agent.session();
        *seen.borrow_mut() = Some(Rc::clone(&session));
        Box::pin(async move {
            // 已经写进去的事件：回滚之后仍然保留（§7.1）。
            session.append(user_input("setup-user-1", "written before setup failed"))?;
            Err(DshError::new(
                ErrorCode::DataUnavailable,
                "setup injected failure",
            ))
        })
    });

    let err = harness
        .create(CreateAgentOptions {
            id: Some(SessionId::new("rollback-1").expect("id")),
            start: AgentStartOptions {
                setup: Some(setup),
                ..AgentStartOptions::default()
            },
            ..CreateAgentOptions::default()
        })
        .expect_err("a failing setup fails creation");
    assert_eq!(
        err.message(),
        "setup injected failure",
        "the original error surfaces unchanged"
    );
    assert!(
        harness.registry.list().is_empty(),
        "a rolled back creation registers nothing"
    );
    assert!(
        harness
            .registry
            .get(&SessionId::new("rollback-1").expect("id"))
            .is_none(),
        "the unpublished agent never enters the registry"
    );
    assert_eq!(
        created_count.get(),
        0,
        "a rolled back creation emits no agent/created"
    );
    assert_eq!(
        disposed_count.get(),
        0,
        "an entry that never announced emits no agent/disposed (I2 pairing)"
    );
    assert_eq!(
        harness.model_calls.get(),
        0,
        "the queue never runs after a rolled back setup"
    );
    assert!(
        harness
            .store
            .sessions
            .get(&SessionId::new("rollback-1").expect("id"))
            .is_none(),
        "the rollback detaches the Session from the store"
    );
    let session = captured
        .borrow()
        .clone()
        .expect("the setup saw the session");
    let names: Vec<String> = session
        .own_events()
        .iter()
        .map(|event| event.payload.type_name().to_string())
        .collect();
    assert_eq!(
        names,
        vec!["user/message".to_string()],
        "events already written to the session remain after the rollback"
    );
    block_on(created_listener.dispose());
    block_on(disposed_listener.dispose());
}

// ---- P106-B9：活动归属：正在跑的活动属于那个 Agent（判法：两个 Agent 并发时各收各的） ----
//
// E4 的替代形态：没有隐式异步上下文，归属由**活动持有者**显式把自己的句柄交给融合派发器。
// 这里两个「活动」是两次替身最小 turn（run_minimal_turn：状态 + 事件都走产品侧）；被验的是产品侧的
// 融合派发器（注入 agent 字段 + 作用域键）与作用域准入。真活动的归属由 T3 断言。

#[test]
fn p106_b9_agent_attribution() {
    let harness = harness();
    let first = Rc::clone(
        harness
            .create(CreateAgentOptions {
                id: Some(SessionId::new("attr-1").expect("id")),
                ..CreateAgentOptions::default()
            })
            .expect("create first")
            .agent(),
    );
    let second = Rc::clone(
        harness
            .create(CreateAgentOptions {
                id: Some(SessionId::new("attr-2").expect("id")),
                ..CreateAgentOptions::default()
            })
            .expect("create second")
            .agent(),
    );

    type Seen = Rc<RefCell<Vec<(String, String)>>>;
    let errors_first: Seen = Rc::new(RefCell::new(Vec::new()));
    let errors_second: Seen = Rc::new(RefCell::new(Vec::new()));
    let errors_global: Seen = Rc::new(RefCell::new(Vec::new()));

    let record = Rc::clone(&errors_first);
    let first_listener = harness
        .registry
        .events()
        .on_error(first.ctx(), move |event| {
            Rc::clone(&record).borrow_mut().push((
                event.agent.id().as_str().to_string(),
                event.error.message().to_string(),
            ));
        })
        .expect("register the first agent-scoped error listener");
    let record = Rc::clone(&errors_second);
    let second_listener = harness
        .registry
        .events()
        .on_error(second.ctx(), move |event| {
            Rc::clone(&record).borrow_mut().push((
                event.agent.id().as_str().to_string(),
                event.error.message().to_string(),
            ));
        })
        .expect("register the second agent-scoped error listener");
    let record = Rc::clone(&errors_global);
    let global_listener = harness
        .registry
        .events()
        .on_error(&harness.root, move |event| {
            Rc::clone(&record).borrow_mut().push((
                event.agent.id().as_str().to_string(),
                event.error.message().to_string(),
            ));
        })
        .expect("register the unscoped error listener");

    // status 的作用域规则 + 载荷里的 agent 是同一个句柄（按身份比）
    let second_status: Rc<RefCell<Vec<Agent>>> = Rc::new(RefCell::new(Vec::new()));
    let record = Rc::clone(&second_status);
    let status_listener = harness
        .registry
        .events()
        .on_status(second.ctx(), move |event| {
            Rc::clone(&record)
                .borrow_mut()
                .push(Rc::clone(&event.agent));
        })
        .expect("register the second agent-scoped status listener");

    // 第一个 Agent 的活动：只有它自己的作用域监听者 + 根监听者收
    first.followup(user_message("attr-u1", "boom-first"));
    assert_eq!(
        errors_first.borrow().clone(),
        vec![("attr-1".to_string(), "boom-first".to_string())],
        "an agent-scoped listener receives only its own agent"
    );
    assert!(
        errors_second.borrow().is_empty(),
        "the other agent receives nothing from the first activity"
    );
    assert!(
        second_status.borrow().is_empty(),
        "the second agent status listener is not woken by the first agent"
    );
    assert_eq!(
        errors_global.borrow().clone(),
        vec![("attr-1".to_string(), "boom-first".to_string())],
        "an unscoped listener receives it"
    );

    // 第二个 Agent 的活动：各归各的
    second.followup(user_message("attr-u2", "boom-second"));
    assert_eq!(
        errors_second.borrow().clone(),
        vec![("attr-2".to_string(), "boom-second".to_string())],
        "the other agent receives only its own"
    );
    assert_eq!(
        errors_global.borrow().clone(),
        vec![
            ("attr-1".to_string(), "boom-first".to_string()),
            ("attr-2".to_string(), "boom-second".to_string()),
        ],
        "an unscoped listener receives both, in order"
    );
    let status_agents = second_status.borrow().clone();
    assert_eq!(
        status_agents.len(),
        2,
        "the second agent turn is one running/idle pair"
    );
    for agent in &status_agents {
        assert!(
            agents_same(agent, &second),
            "the payload carries that same agent handle"
        );
    }
    assert!(
        !second_status
            .borrow()
            .iter()
            .any(|agent| agents_same(agent, &first)),
        "no first-agent payload leaks into the second agent listener"
    );

    block_on(first_listener.dispose());
    block_on(second_listener.dispose());
    block_on(global_listener.dispose());
    block_on(status_listener.dispose());
}

// ---- P106-B33：工厂可替换：set_factory 唯一注册、重复即拒；卸载时先停活句柄、等收敛、再摘工厂；
//      换一个 driver 只改装配、不改契约（判法：最小 DIY driver 夹具替掉默认 loop 起一次 turn） ----

#[test]
fn p106_b33_loop_replacement() {
    assert_eq!(
        AGENT_SPAWNER.name(),
        "agentSpawner",
        "the executor port service key name (§5.4)"
    );
    let root = Context::root();
    let store = setup_store_in(&root);
    let fiber = root
        .plugin(AgentRegistryPlugin, JsonValue::Null)
        .expect("load agent-registry plugin");
    block_on(fiber.await_settled()).expect("agent-registry plugin active");
    let registry = root.get(&AGENTS).expect("agents service");

    let log: Log = Rc::new(RefCell::new(Vec::new()));
    // ① 装配期就决定用 DIY driver：set_factory 唯一注册（不装默认 loop）。
    let disposer = registry
        .set_factory(
            &root,
            Rc::new(DiyFactory {
                registry: Rc::clone(&registry),
                data: Rc::clone(&store.data_service),
                sessions: Rc::clone(&store.sessions),
                log: Rc::clone(&log),
                track_handle: true,
            }),
        )
        .expect("the DIY factory registers");

    // ② ctx.agents.create 走的是新工厂；agent/created 也走链（契约面不绑死默认实现）。
    let created: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let created_agents: Rc<RefCell<Vec<Agent>>> = Rc::new(RefCell::new(Vec::new()));
    let record = Rc::clone(&created);
    let record_agent = Rc::clone(&created_agents);
    let created_listener = registry
        .events()
        .on_created(&root, move |event| {
            Rc::clone(&record)
                .borrow_mut()
                .push(format!("{}:{}", event.agent.id(), event.source));
            Rc::clone(&record_agent)
                .borrow_mut()
                .push(Rc::clone(&event.agent));
            Box::pin(async move { Ok(()) })
        })
        .expect("register the agent/created observer");
    let disposed: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let factory_present_on_dispose: Rc<RefCell<Vec<bool>>> = Rc::new(RefCell::new(Vec::new()));
    let record = Rc::clone(&disposed);
    let present_record = Rc::clone(&factory_present_on_dispose);
    let probe_registry = Rc::clone(&registry);
    let probe_root = root.clone();
    let probe_data = Rc::clone(&store.data_service);
    let probe_sessions = Rc::clone(&store.sessions);
    let disposed_listener = registry
        .events()
        .on_disposed(&root, move |event| {
            Rc::clone(&record)
                .borrow_mut()
                .push(event.agent.id().as_str().to_string());
            // 卸载序的产品侧探针：句柄被拆的这一刻工厂槽还在不在（重复注册必被拒 = 还在）——
            // 证明「先停活句柄、等收敛、再摘工厂」的先后（工厂先摘掉的话这里会注册成功）。
            let still_registered = probe_registry
                .set_factory(
                    &probe_root,
                    Rc::new(DiyFactory {
                        registry: Rc::clone(&probe_registry),
                        data: Rc::clone(&probe_data),
                        sessions: Rc::clone(&probe_sessions),
                        log: Rc::new(RefCell::new(Vec::new())),
                        track_handle: true,
                    }),
                )
                .is_err();
            Rc::clone(&present_record)
                .borrow_mut()
                .push(still_registered);
        })
        .expect("register the agent/disposed observer");
    let statuses: Rc<RefCell<Vec<AgentStatus>>> = Rc::new(RefCell::new(Vec::new()));
    let record = Rc::clone(&statuses);
    let status_listener = registry
        .events()
        .on_status(&root, move |event| {
            Rc::clone(&record).borrow_mut().push(event.status);
        })
        .expect("register the agent/status observer");
    let errors: Rc<RefCell<Vec<(String, String)>>> = Rc::new(RefCell::new(Vec::new()));
    let record = Rc::clone(&errors);
    let error_listener = registry
        .events()
        .on_error(&root, move |event| {
            Rc::clone(&record).borrow_mut().push((
                event.agent.id().as_str().to_string(),
                event.error.message().to_string(),
            ));
        })
        .expect("register the agent/error observer");

    let handle = block_on(registry.create(CreateAgentOptions {
        id: Some(SessionId::new("diy-1").expect("id")),
        ..CreateAgentOptions::default()
    }))
    .expect("create through the DIY factory");
    assert_eq!(handle.agent().id().as_str(), "diy-1");
    assert_eq!(
        created.borrow().clone(),
        vec!["diy-1:startup".to_string()],
        "agent/created comes from the DIY factory agent (source = startup)"
    );
    assert!(
        agents_same(&created_agents.borrow()[0], handle.agent()),
        "the created payload carries the same contract handle"
    );
    assert!(
        log.borrow().iter().any(|step| step == "diy:ready"),
        "the DIY factory walked the creation order: {:?}",
        log.borrow()
    );

    // get 拿得到（同一个句柄面：契约面是 Agent = Rc<dyn AgentFace>）。
    let looked_up = registry
        .get(&SessionId::new("diy-1").expect("id"))
        .expect("live in registry");
    assert!(
        agents_same(&looked_up, handle.agent()),
        "get returns the same handle the DIY factory returned"
    );

    // ③ DIY driver 起一次 turn（不接 LLM、不装默认 loop）：
    //    running → turn/start → user/message → turn/end{completed} → idle；agent/error 走事件链（不落日志）。
    handle
        .agent()
        .followup(user_message("diy-u1", "hello from the DIY driver"));
    let names: Vec<String> = handle
        .agent()
        .session()
        .own_events()
        .iter()
        .map(|event| event.payload.type_name().to_string())
        .collect();
    assert_eq!(
        names,
        vec![
            "turn/start".to_string(),
            "user/message".to_string(),
            "turn/end".to_string(),
        ],
        "the minimal DIY turn writes turn/start then user/message then turn/end to the session"
    );
    assert_eq!(
        errors.borrow().clone(),
        vec![("diy-1".to_string(), "hello from the DIY driver".to_string())],
        "the DIY turn emits agent/error on the event chain with its own handle"
    );
    assert_eq!(
        statuses.borrow().clone(),
        vec![AgentStatus::Running, AgentStatus::Idle],
        "the turn is one running/idle pair"
    );
    assert_eq!(
        handle.agent().status(),
        AgentStatus::Idle,
        "the DIY agent settles back to idle"
    );

    // ④ 工厂唯一注册：再装一个（默认 loop 或另一个 DIY driver）也被拒。
    let rejected = registry
        .set_factory(
            &root,
            Rc::new(DiyFactory {
                registry: Rc::clone(&registry),
                data: Rc::clone(&store.data_service),
                sessions: Rc::clone(&store.sessions),
                log: Rc::new(RefCell::new(Vec::new())),
                track_handle: true,
            }),
        )
        .expect_err("a second factory is rejected while the DIY one is loaded");
    assert_eq!(
        rejected.code,
        cordis_core::ErrorCode::LifecycleServiceConflict,
        "duplicate factory code"
    );
    assert!(
        rejected
            .message
            .contains("an agent factory is already registered"),
        "duplicate factory text: {}",
        rejected.message
    );
    // 被拒的注册不影响在册的那一个：create 仍走 DIY 工厂。
    let another = block_on(registry.create(CreateAgentOptions::default()))
        .expect("create still goes through the loaded DIY factory");
    assert_eq!(another.agent().id().as_str(), "agent-1");

    // ⑤ 卸载：先停全部活句柄、逐个等收敛（teardown-end 出现 = 等过），再摘工厂。
    block_on(disposer.dispose());
    let steps = log.borrow().clone();
    let last_ready = steps
        .iter()
        .rposition(|step| step == "diy:ready")
        .expect("the DIY ready marker is recorded");
    assert_eq!(
        steps[last_ready + 1..].to_vec(),
        vec![
            "teardown-start",
            "teardown-end",
            "teardown-start",
            "teardown-end"
        ],
        "factory unload stops each live handle and waits for convergence (registration order) before the factory slot is cleared: {steps:?}"
    );
    assert!(
        registry.list().is_empty(),
        "unloading the factory first tears down the live handles"
    );
    assert!(
        registry
            .get(&SessionId::new("diy-1").expect("id"))
            .is_none(),
        "the first DIY agent is detached"
    );
    assert!(
        registry.get(&another.agent().id()).is_none(),
        "the second DIY agent is detached"
    );
    assert_eq!(
        disposed.borrow().clone(),
        vec!["diy-1".to_string(), "agent-1".to_string()],
        "the live handles are torn down in registration order before the factory is removed"
    );
    assert_eq!(
        factory_present_on_dispose.borrow().clone(),
        vec![true, true],
        "each live handle is torn down while the factory is still registered (handles first, then the factory)"
    );
    assert!(
        !log.borrow().iter().any(|step| step == "diy:rollback"),
        "a clean unload is not a rollback"
    );
    // 工厂也摘掉了：create 早失败（没有工厂）。
    let no_factory = block_on(registry.create(CreateAgentOptions::default()))
        .expect_err("create without a factory fails after unload");
    assert_eq!(no_factory.message(), NO_AGENT_FACTORY_MESSAGE);

    // ⑥ 换一个 driver 只改装配：卸掉之后可以再装一个新的工厂，create 走的就是它。
    let turns_log: Log = Rc::new(RefCell::new(Vec::new()));
    let replaced = registry
        .set_factory(
            &root,
            Rc::new(DiyFactory {
                registry: Rc::clone(&registry),
                data: Rc::clone(&store.data_service),
                sessions: Rc::clone(&store.sessions),
                log: Rc::clone(&turns_log),
                track_handle: true,
            }),
        )
        .expect("a fresh factory can register after the old one is unloaded");
    let fresh = block_on(registry.create(CreateAgentOptions {
        id: Some(SessionId::new("diy-2").expect("id")),
        ..CreateAgentOptions::default()
    }))
    .expect("create through the replacement factory");
    fresh
        .agent()
        .followup(user_message("diy-u2", "the replacement driver"));
    let fresh_names: Vec<String> = fresh
        .agent()
        .session()
        .own_events()
        .iter()
        .map(|event| event.payload.type_name().to_string())
        .collect();
    assert_eq!(
        fresh_names,
        vec![
            "turn/start".to_string(),
            "user/message".to_string(),
            "turn/end".to_string(),
        ],
        "the replacement factory driver runs its own turn"
    );
    assert_eq!(
        errors.borrow().len(),
        2,
        "the replacement driver emits its own agent/error"
    );
    assert_eq!(
        errors.borrow()[1].0.as_str(),
        "diy-2",
        "the replacement agent/error carries its own handle"
    );
    block_on(fresh.dispose()).expect("dispose the fresh agent");
    assert_eq!(
        disposed.borrow().len(),
        3,
        "dispose of the fresh handle emits its agent/disposed"
    );
    block_on(replaced.dispose());
    assert!(registry.list().is_empty(), "everything is torn down again");

    // ⑦ **反例（债-4；方案 §6.14 必须做的第 7 项 + 附录 A B33 的「未 track」判法）**：
    //    工厂**不调 `track_handle`** ⇒ 该条目在工厂卸载时退化成「只摘条目不拆句柄」——
    //    条目被摘（注册表空了），但句柄**没被 dispose**、活动没被拆（teardown 一次都没跑）。
    let untracked_log: Log = Rc::new(RefCell::new(Vec::new()));
    let untracked = registry
        .set_factory(
            &root,
            Rc::new(DiyFactory {
                registry: Rc::clone(&registry),
                data: Rc::clone(&store.data_service),
                sessions: Rc::clone(&store.sessions),
                log: Rc::clone(&untracked_log),
                track_handle: false,
            }),
        )
        .expect("a factory that never tracks its handles registers");
    let untracked_handle = block_on(registry.create(CreateAgentOptions {
        id: Some(SessionId::new("diy-untracked").expect("id")),
        ..CreateAgentOptions::default()
    }))
    .expect("create through the untracked factory");
    assert!(
        untracked_log
            .borrow()
            .iter()
            .any(|step| step == "diy:ready"),
        "the untracked factory walked the creation order and reached ready"
    );
    // 卸载工厂：条目被摘掉（`teardown_live` 走没登记句柄的那一支），句柄的 teardown 一次都没跑。
    block_on(untracked.dispose());
    assert!(
        registry.list().is_empty(),
        "the untracked entry is detached when the factory is unloaded"
    );
    assert!(
        registry
            .get(&SessionId::new("diy-untracked").expect("id"))
            .is_none(),
        "the untracked entry is gone from the registry"
    );
    assert_eq!(
        disposed.borrow().last().map(String::as_str),
        Some("diy-untracked"),
        "detaching the entry still emits agent/disposed, got {:?}",
        disposed.borrow()
    );
    assert!(
        !untracked_log
            .borrow()
            .iter()
            .any(|step| step == "teardown-start"),
        "an entry that never called track_handle is detached WITHOUT disposing its handle: {:?}",
        untracked_log.borrow()
    );
    // 句柄仍然活着：它自己在之后 dispose 才跑 teardown（活动没被工厂卸载拆掉）。
    block_on(untracked_handle.dispose()).expect("dispose the untracked handle");
    let steps = untracked_log.borrow().clone();
    assert!(
        steps.iter().any(|step| step == "teardown-start")
            && steps.iter().any(|step| step == "teardown-end"),
        "the handle was still live after the unload: its own dispose runs the teardown, got {steps:?}"
    );

    block_on(created_listener.dispose());
    block_on(disposed_listener.dispose());
    block_on(status_listener.dispose());
    block_on(error_listener.dispose());
}

// ---- 监听者的生命期：注册方 fiber 卸载后监听者自动摘除（§6.3 写死第 4 条 / major 1） ----

#[test]
fn p106_t1_listener_fiber_unload() {
    let harness = harness();
    let seen: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let events = Rc::clone(harness.registry.events());
    let record = Rc::clone(&seen);
    let fiber = harness
        .root
        .inject(Inject::none(), move |ctx| {
            let events = Rc::clone(&events);
            let record = Rc::clone(&record);
            Box::pin(async move {
                events
                    .on_created(&ctx, move |event| {
                        Rc::clone(&record)
                            .borrow_mut()
                            .push(event.agent.id().as_str().to_string());
                        Box::pin(async move { Ok(()) })
                    })
                    .expect("register the agent/created listener on the fiber ctx");
                Ok(())
            })
        })
        .expect("inject the listener fiber");
    block_on(fiber.await_settled()).expect("listener fiber active");

    // 装载期：监听者在，被调一次。
    let first = harness
        .create(CreateAgentOptions {
            id: Some(SessionId::new("unload-1").expect("id")),
            ..CreateAgentOptions::default()
        })
        .expect("create unload-1");
    assert_eq!(
        seen.borrow().clone(),
        vec!["unload-1".to_string()],
        "the listener runs while its registering fiber is active"
    );

    // 卸载注册方 fiber → 监听者随 fiber 摘除：再建一个不再被调（同一条事件不被调第二遍）。
    block_on(fiber.dispose());
    let _second = harness
        .create(CreateAgentOptions {
            id: Some(SessionId::new("unload-2").expect("id")),
            ..CreateAgentOptions::default()
        })
        .expect("create unload-2");
    assert_eq!(
        seen.borrow().clone(),
        vec!["unload-1".to_string()],
        "after the registering fiber unloads the listener is gone (not called a second time)"
    );
    block_on(first.dispose()).expect("dispose unload-1");
}

// ---- 契约面值面：consumed_work / turnBoundary / modelSelection 的 fold 与读面（major 3） ----

/// 一条 turn/start 事件（固定 seq / TIME，经 support::runtime::event_at）。
fn turn_start_event(seq: u64, turn: u64) -> Rc<SessionEvent> {
    event_at(
        seq,
        log_input(EventPayload::Core(CoreEvent::TurnStart(TurnStartEvent {
            turn,
            extra: Default::default(),
        }))),
    )
}

/// 一条 turn/end 事件（kind 给 completed / blocked / aborted 等）。
fn turn_end_event(seq: u64, turn: u64, kind: &str) -> Rc<SessionEvent> {
    let reason =
        TurnEndReason::new(kind, serde_json::Map::new()).expect("a non-empty turn end kind");
    event_at(
        seq,
        log_input(EventPayload::Core(CoreEvent::TurnEnd(TurnEndEvent {
            turn,
            reason,
            extra: Default::default(),
        }))),
    )
}

/// 一条 step/start 事件。
fn step_start_event(seq: u64, turn: u64, step: u64) -> Rc<SessionEvent> {
    event_at(
        seq,
        log_input(EventPayload::Core(CoreEvent::StepStart(StepStartEvent {
            turn,
            step,
            extra: Default::default(),
        }))),
    )
}

/// 一条 step/end 事件。
fn step_end_event(seq: u64, turn: u64, step: u64) -> Rc<SessionEvent> {
    event_at(
        seq,
        log_input(EventPayload::Core(CoreEvent::StepEnd(StepEndEvent {
            turn,
            step,
            extra: Default::default(),
        }))),
    )
}

/// 一条 agent/inbox/spliced 事件（按上游字段名 removedCount / outcome / inserted 写）。
fn splice_event(
    seq: u64,
    removed_count: Option<u64>,
    outcome: Option<&str>,
    inserted: usize,
) -> Rc<SessionEvent> {
    let mut data = json!({ "target": "next-turn", "start": 0 });
    if let Some(count) = removed_count {
        data["removedCount"] = json!(count);
    }
    if let Some(kind) = outcome {
        data["outcome"] = json!(kind);
    }
    let messages: Vec<JsonValue> = (0..inserted)
        .map(|index| json!({ "id": format!("m{index}") }))
        .collect();
    data["inserted"] = json!(messages);
    event_at(
        seq,
        log_input(EventPayload::Opaque {
            type_name: "agent/inbox/spliced".to_string(),
            data,
        }),
    )
}

#[test]
fn p106_t1_consumed_work_fold() {
    // ① 非 canceled 且 turn 开着 ⇒ 记 claim；blocked 的 turn 结束给这批输入一个交代
    let events = vec![
        turn_start_event(0, 1),
        splice_event(1, Some(1), None, 1),
        turn_end_event(2, 1, "blocked"),
    ];
    let s1 = fold_consumed_work_for_event(None, &events[0]);
    assert_eq!(s1.open, Some(1), "turn/start opens the turn");
    let s2 = fold_consumed_work_for_event(Some(s1), &events[1]);
    assert!(
        s2.claimed.contains(&1),
        "a removal without outcome is a claim, recorded against the open turn: {s2:?}"
    );
    assert_eq!(s2.end, None);
    let folded = fold_consumed_work(&events);
    assert_eq!(
        folded.end.as_ref().map(|event| event.seq),
        Some(SessionSeq::new(2)),
        "a blocked turn accounts for the inputs it claimed"
    );
    assert!(!folded.dropped_unrun);

    // ② completed 的 turn 不替 claim 交代（accounts_for_claim 的 false 分支）
    let events = vec![
        turn_start_event(0, 1),
        splice_event(1, Some(1), None, 1),
        turn_end_event(2, 1, "completed"),
    ];
    let folded = fold_consumed_work(&events);
    assert_eq!(
        folded.end, None,
        "a completed turn does not account for a claim"
    );
    let reason = |kind: &str| TurnEndReason::new(kind, serde_json::Map::new()).expect("reason");
    assert!(!accounts_for_claim(&reason("completed")));
    assert!(accounts_for_claim(&reason("blocked")));
    assert!(accounts_for_claim(&reason("aborted")));

    // ③ canceled 且没留下任何 inserted ⇒ dropped_unrun
    let events = vec![
        turn_start_event(0, 1),
        splice_event(1, Some(1), Some("canceled"), 0),
    ];
    let folded = fold_consumed_work(&events);
    assert!(
        folded.dropped_unrun,
        "a canceled removal that inserts nothing is dropped unrun"
    );
    assert_eq!(folded.end, None);

    // ③b canceled 但插入了新消息 ⇒ 换个身份继续排队，不算丢掉
    let events = vec![
        turn_start_event(0, 1),
        splice_event(1, Some(1), Some("canceled"), 1),
    ];
    assert!(
        !fold_consumed_work(&events).dropped_unrun,
        "a canceled splice that inserts new messages is not dropped unrun"
    );

    // ④ 没有 removedCount 的 splice 事件被忽略（不算 claim、也不算丢掉）
    let events = vec![turn_start_event(0, 1), splice_event(1, None, None, 1)];
    let state = fold_consumed_work_for_event(
        Some(fold_consumed_work_for_event(None, &events[0])),
        &events[1],
    );
    assert!(
        state.claimed.is_empty(),
        "a splice event without removedCount is ignored: {state:?}"
    );
    assert!(!fold_consumed_work(&events).dropped_unrun);

    // ⑤ 进过模型步的 turn 结算后又丢活 ⇒ dropped_unrun 置位；结算它的 turn 一来就清掉
    let events = vec![
        turn_start_event(0, 1),
        step_start_event(1, 1, 1),
        splice_event(2, Some(1), Some("canceled"), 0),
        turn_end_event(3, 1, "completed"),
    ];
    let partial = fold_consumed_work(&events[..3]);
    assert!(
        partial.dropped_unrun,
        "dropped work after the last accounted turn is flagged"
    );
    let folded = fold_consumed_work(&events);
    assert_eq!(
        folded.end.as_ref().map(|event| event.seq),
        Some(SessionSeq::new(3)),
        "a turn that stepped accounts for itself"
    );
    assert!(
        !folded.dropped_unrun,
        "closing that turn clears the dropped-unrun flag"
    );
}

#[test]
fn p106_t1_turn_boundary_fold() {
    // 投影定义：键 turnBoundary / stateVersion 2（§5.3）
    let definition = turn_boundary_projection();
    assert_eq!(definition.key(), TURN_BOUNDARY_PROJECTION_KEY);
    assert_eq!(definition.state_version, Some(TURN_BOUNDARY_STATE_VERSION));
    assert_eq!(TURN_BOUNDARY_STATE_VERSION, 2);

    let events = vec![
        turn_start_event(0, 1),
        step_start_event(1, 1, 1),
        step_end_event(2, 1, 1),
        turn_end_event(3, 1, "completed"),
    ];
    let initial = TurnBoundaryProjection::initial();
    assert_eq!(initial.open_turn_start_seq, None);
    assert_eq!(initial.last_step_start_seq, None);
    assert_eq!(initial.last_step_boundary, None);
    assert_eq!(initial.last_turn, 0);

    // 分支 1：turn/start ⇒ 置开着的 turn 与 lastTurn
    let state = apply_turn_boundary(&initial, &events[0]);
    assert_eq!(state.open_turn_start_seq, Some(SessionSeq::new(0)));
    assert_eq!(state.last_turn, 1);

    // 分支 2：step/start ⇒ lastStepStartSeq + start 边界
    let state = apply_turn_boundary(&state, &events[1]);
    assert_eq!(state.last_step_start_seq, Some(SessionSeq::new(1)));
    assert_eq!(
        state.last_step_boundary,
        Some(StepBoundary {
            kind: StepBoundaryKind::Start,
            seq: SessionSeq::new(1),
        })
    );

    // 分支 3：step/end ⇒ end 边界（lastStepStartSeq 留着）
    let state = apply_turn_boundary(&state, &events[2]);
    assert_eq!(
        state.last_step_boundary,
        Some(StepBoundary {
            kind: StepBoundaryKind::End,
            seq: SessionSeq::new(2),
        })
    );
    assert_eq!(state.last_step_start_seq, Some(SessionSeq::new(1)));

    // 分支 4：turn/end ⇒ 清开着的 turn（lastTurn 留着）
    let state = apply_turn_boundary(&state, &events[3]);
    assert_eq!(state.open_turn_start_seq, None);
    assert_eq!(state.last_turn, 1);

    // 无关事件原样回传（值相等）
    let other = splice_event(4, Some(1), None, 1);
    assert_eq!(apply_turn_boundary(&state, &other), state);

    // 整份日志的 fold == 逐条 apply
    assert_eq!(fold_turn_boundary(&events), state);
    assert_eq!(
        fold_turn_boundary(&events[..1]).open_turn_start_seq,
        Some(SessionSeq::new(0)),
        "an open turn stays open until turn/end"
    );
}

#[test]
fn p106_t1_model_selection_face() {
    // 投影定义：键 modelSelection / stateVersion 3（§5.3）
    let definition = model_selection_projection();
    assert_eq!(definition.key(), MODEL_SELECTION_PROJECTION_KEY);
    assert_eq!(
        definition.state_version,
        Some(MODEL_SELECTION_STATE_VERSION)
    );
    assert_eq!(MODEL_SELECTION_PROJECTION_KEY, "modelSelection");
    assert_eq!(MODEL_SELECTION_STATE_VERSION, 3);

    // ---- ① modelSelection 的 fold（§5.3）：model/selection ⇒ pending；request/header ⇒ lastUsed，
    //      与之相等的 pending 清掉；wire 视图 next = pending ?? lastUsed。
    let selection = ModelSelection::new("deepseek", "deepseek-chat", None).expect("selection");
    let model_event = event_at(
        0,
        log_input(EventPayload::Opaque {
            type_name: MODEL_SELECTION_EVENT.to_string(),
            data: selection.to_json(),
        }),
    );
    let state = ModelSelectionProjectionState::default();
    let state = apply_model_selection(&state, &model_event).expect("fold model/selection");
    assert_eq!(state.pending.as_ref(), Some(&selection));
    assert_eq!(state.last_used, None);
    // 再记同一条：状态不变
    let again = apply_model_selection(&state, &model_event).expect("fold an equal model/selection");
    assert_eq!(again, state, "recording the same selection changes nothing");
    // request/header 用掉它：lastUsed = 头里的选择，与之相等的 pending 清掉
    let header_event = event_at(
        1,
        log_input(request_header_payload(
            "deepseek",
            "deepseek-chat",
            Vec::new(),
            RequestHeaderReason::Initial,
            false,
        )),
    );
    let used = apply_model_selection(&state, &header_event).expect("fold request/header");
    assert_eq!(used.last_used.as_ref(), Some(&selection));
    assert_eq!(
        used.pending, None,
        "pending equal to the header selection clears"
    );
    assert_eq!(
        used.view().next.as_ref(),
        Some(&selection),
        "wire view falls back to lastUsed when pending is empty"
    );
    // 记一条不同的选择：pending 留着，wire 的 next 取 pending
    let other =
        ModelSelection::new("deepseek", "deepseek-reasoner", None).expect("other selection");
    let pending_event = event_at(
        2,
        log_input(EventPayload::Opaque {
            type_name: MODEL_SELECTION_EVENT.to_string(),
            data: other.to_json(),
        }),
    );
    let pending = apply_model_selection(&used, &pending_event).expect("fold a second selection");
    assert_eq!(pending.pending.as_ref(), Some(&other));
    let view = pending.view();
    assert_eq!(view.last_used.as_ref(), Some(&selection));
    assert_eq!(
        view.next.as_ref(),
        Some(&other),
        "wire view next = pending ?? lastUsed"
    );
    // 换一个 header（不同模型）⇒ lastUsed 换成它、pending 清掉
    let change_event = event_at(
        3,
        log_input(request_header_payload(
            "deepseek",
            "deepseek-reasoner",
            Vec::new(),
            RequestHeaderReason::Change,
            false,
        )),
    );
    let changed = apply_model_selection(&pending, &change_event).expect("fold a changed header");
    assert_eq!(changed.last_used.as_ref(), Some(&other));
    assert_eq!(changed.pending, None);
    assert_eq!(changed.view().next.as_ref(), Some(&other));
    // 无关事件原样回传
    let unrelated = splice_event(4, Some(1), None, 1);
    assert_eq!(
        apply_model_selection(&changed, &unrelated).expect("fold an unrelated event"),
        changed
    );

    // ---- ② AgentModel::current() 的优先序：pending → lastUsed → 活 options（§6.5）----
    let harness = setup_store();
    let (session, _entered) = harness.open_session("ms-face");
    let recorded: Rc<RefCell<ModelSelectionProjectionState>> =
        Rc::new(RefCell::new(ModelSelectionProjectionState::default()));
    let reader = {
        let recorded = Rc::clone(&recorded);
        Rc::new(move || Ok(recorded.borrow().clone()))
    };
    let options = LiveOptions::constant(AgentOptions {
        provider: Some("opt-provider".to_string()),
        model: Some("opt-model".to_string()),
        reasoning_effort: None,
        max_tokens: None,
    });
    let model = AgentModel::new(reader, Rc::clone(&session), options);
    // 没有任何记录 ⇒ 活 options
    let from_options = model
        .current()
        .expect("current reads")
        .expect("options give a selection");
    assert_eq!(
        (from_options.provider(), from_options.model()),
        ("opt-provider", "opt-model")
    );
    // lastUsed 压过 options
    let last = ModelSelection::new("last", "last-model", None).expect("last");
    *recorded.borrow_mut() = ModelSelectionProjectionState {
        last_used: Some(last.clone()),
        pending: None,
    };
    let from_last = model.current().expect("current reads").expect("lastUsed");
    assert_eq!(
        (from_last.provider(), from_last.model()),
        ("last", "last-model")
    );
    // pending 压过 lastUsed
    let pend = ModelSelection::new("pend", "pend-model", None).expect("pending");
    *recorded.borrow_mut() = ModelSelectionProjectionState {
        last_used: Some(last),
        pending: Some(pend.clone()),
    };
    let from_pending = model.current().expect("current reads").expect("pending");
    assert_eq!(
        (from_pending.provider(), from_pending.model()),
        ("pend", "pend-model")
    );
    // 三个来源都没有（没 recorded、options 没给 provider/model）⇒ None
    *recorded.borrow_mut() = ModelSelectionProjectionState::default();
    let empty = AgentModel::new(
        {
            let recorded = Rc::clone(&recorded);
            Rc::new(move || Ok(recorded.borrow().clone()))
        },
        Rc::clone(&session),
        LiveOptions::constant(AgentOptions::default()),
    );
    assert!(
        empty.current().expect("current reads").is_none(),
        "no source gives provider + model"
    );
    // 活取值不合法（max_tokens = 0）⇒ 报错（§5.4 / D-P1-06-11）
    let invalid = AgentModel::new(
        {
            let recorded = Rc::clone(&recorded);
            Rc::new(move || Ok(recorded.borrow().clone()))
        },
        Rc::clone(&session),
        LiveOptions::constant(AgentOptions {
            provider: Some("p".to_string()),
            model: Some("m".to_string()),
            reasoning_effort: None,
            max_tokens: Some(0),
        }),
    );
    let invalid_err = invalid
        .current()
        .expect_err("invalid live options are rejected");
    assert_eq!(invalid_err.code(), ErrorCode::HeaderInvalid);

    // ---- ③ select：与已记录相等 = 空操作；不相等 = 落一条 model/selection ----
    let live = AgentModel::new(
        {
            let session = Rc::clone(&session);
            Rc::new(move || fold_model_selection(&session.own_events()))
        },
        Rc::clone(&session),
        LiveOptions::constant(AgentOptions::default()),
    );
    let before = session.seq().get();
    let chosen =
        ModelSelection::new("deepseek", "deepseek-chat", Some("high".to_string())).expect("chosen");
    live.select(&chosen)
        .expect("select writes a model/selection");
    assert_eq!(
        session.seq().get(),
        before + 1,
        "a fresh selection writes exactly one event"
    );
    let last_event = session
        .own_events()
        .last()
        .cloned()
        .expect("the appended model/selection");
    assert_eq!(last_event.payload.type_name(), MODEL_SELECTION_EVENT);
    assert_eq!(
        live.current().expect("current reads").as_ref(),
        Some(&chosen),
        "current reads the selection just recorded"
    );
    live.select(&chosen)
        .expect("selecting the recorded selection again is a no-op");
    assert_eq!(
        session.seq().get(),
        before + 1,
        "an equal select writes nothing"
    );

    // ---- ④ 模型切换通知（model_switch_notice）：文本前缀 + 来源形状 ----
    let previous = ModelSelection::new("deepseek", "deepseek-chat", None).expect("previous");
    let selected = ModelSelection::new("deepseek", "deepseek-reasoner", None).expect("selected");
    let notice = model_switch_notice(&previous, &selected).expect("model switch notice");
    assert_eq!(notice.role, MessageRole::User);
    let text = notice
        .content
        .iter()
        .find_map(|block| match block {
            ContentBlock::Text(block) => Some(block.text.clone()),
            _ => None,
        })
        .expect("notice text block");
    assert!(
        text.starts_with("[model changed: assistant turns above this point were generated by "),
        "notice text: {text}"
    );
    assert!(
        text.contains("generated by deepseek-chat;"),
        "same-provider label writes only the model: {text}"
    );
    assert!(
        text.contains("the session continues with deepseek-reasoner]"),
        "notice text: {text}"
    );
    assert_eq!(notice.source.kind(), "model-selection");
    assert_eq!(
        notice.source.get("form").and_then(JsonValue::as_str),
        Some("notice")
    );
    assert_eq!(
        notice.source.get("summary").and_then(JsonValue::as_str),
        Some("deepseek-chat → deepseek-reasoner")
    );
    // 换 provider 时标签写 provider/model
    let other_provider = ModelSelection::new("other", "m2", None).expect("other provider");
    let cross = model_switch_notice(&previous, &other_provider).expect("cross-provider notice");
    let cross_text = cross
        .content
        .iter()
        .find_map(|block| match block {
            ContentBlock::Text(block) => Some(block.text.clone()),
            _ => None,
        })
        .expect("cross-provider notice text");
    assert!(
        cross_text.contains("generated by deepseek/deepseek-chat;"),
        "cross-provider label writes provider/model: {cross_text}"
    );
    assert!(
        cross_text.contains("the session continues with other/m2]"),
        "cross-provider notice text: {cross_text}"
    );
}
