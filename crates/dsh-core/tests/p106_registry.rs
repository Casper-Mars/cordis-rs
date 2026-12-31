//! P1-06 / T1 的注册表 / 句柄 / 生命周期 / 可替换性账本用例（方案 **v1.3** §9.1 / 附录 A：
//! P106-B1…B9 + P106-B33）。
//!
//! 十个用例名逐字是账本的用例列（T6 登记账本时按名比对）：
//! `p106_b1_registry_create_get_list` / `p106_b2_handle_dispose` / `p106_b3_created_serial` /
//! `p106_b4_disposed_contained` / `p106_b5_status_transitions` / `p106_b6_create_rejects_history` /
//! `p106_b7_creation_order` / `p106_b8_setup_failure_rollback` / `p106_b9_agent_attribution` /
//! `p106_b33_loop_replacement`。
//!
//! 本卡只有契约层：**契约面是 trait**（`Agent = Rc<dyn AgentFace>`，§6.1 / §6.14），创建归工厂
//! （`AgentFactory`）。用例里的 `TestFactory` + `TestAgent` 是 §7.1 创建序与 15 个契约方法的最小
//! 替身（取数据 → 备会话 → 作用域子 Context → 进 SessionStore → 公告 session/created → setup → commit →
//! 进注册表 → serial agent/created → 放行队列 → 模拟一次模型调用），驱动本体在 T3 的 `agent_loop`；
//! B33 的 DIY driver 夹具在 `tests/support/diy_driver.rs`（**不进产品模块**、不引 `agent_loop`）。
//! 源码断言（B1 里）钉两条：`values.rs` 不 `use` 任何服务；`agent` 模块不 `use` `agent_loop`。

mod support;

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll};

use cordis_core::{Context, LocalBoxFuture};
use dsh_core::agent::{
    agent_events, agents_same, fold_model_selection, Agent, AgentCancelCause, AgentFace,
    AgentFactory, AgentFailure, AgentHandle, AgentInbox, AgentMaintenance, AgentModel,
    AgentOptions, AgentRegistry, AgentRegistryPlugin, AgentSetup, AgentSetupCommit,
    AgentStartOptions, AgentStartRequest, AgentStatus, AgentStatusCell, CreateAgentOptions,
    DetachFn, InboxTarget, LiveOptions, ResumeAgentOptions, SessionStartSource, AGENTS,
    AGENT_INVALID_OPTIONS, NO_AGENT_FACTORY_MESSAGE,
};
use dsh_core::cancel::CancelToken;
use dsh_core::error::{DshError, ErrorCode};
use dsh_core::scope::{create_scope, CreateScopeOptions, ScopeKey};
use dsh_core::session::{
    ConstructionMode, SessionHeaderMeta, SessionId, SessionLogOffset, SessionOrigin,
};
use dsh_core::session_data::SessionDataService;
use dsh_core::session_persistence::ParentSource;
use dsh_core::session_store::{on_session_created, Entered, Session, SessionsService};
use dsh_core::values::UserMessage;
use serde_json::Value as JsonValue;
use support::diy_driver::{DiyFactory, EmptyInbox};
use support::runtime::{block_on, setup_store_in, user_input, user_message, StoreHarness};

/// `AgentFactory::start` 的返回形态。
type StartFuture = LocalBoxFuture<'static, Result<AgentHandle, DshError>>;
/// 拆解闭包的返回形态。
type TeardownFuture = LocalBoxFuture<'static, Result<(), DshError>>;

/// 记录序：工厂、监听者、setup 都往同一条 trace 里记（B7 按它比整条序）。
type Log = Rc<RefCell<Vec<String>>>;

/// 每个 Agent 的状态位（用例要翻转状态用；状态位在契约实现里，`AgentFace::status()` 读它）。
type StatusCells = Rc<RefCell<BTreeMap<String, Rc<AgentStatusCell>>>>;

// ---- 契约实现：15 个方法的最小形态（T1 不落驱动；真驱动在 T3 的 `agent_loop`）----

struct TestAgent {
    session: Rc<Session>,
    ctx: Context,
    options: LiveOptions,
    model: AgentModel,
    inbox: Rc<dyn AgentInbox>,
    status: Rc<AgentStatusCell>,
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
        self.status.get()
    }

    fn ctx(&self) -> &Context {
        &self.ctx
    }

    fn followup(&self, _message: UserMessage) {
        // 最小契约实现：驱动方法面（排队 / 唤醒 / 取消 / 维护）归 T2 / T3 的 `agent_loop`。
    }

    fn steer(&self, _message: UserMessage) {}

    fn inject(&self, _message: UserMessage) {}

    fn send(&self, _message: UserMessage, _target: InboxTarget, _wakeup: bool) {}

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

/// 造一个契约面的 Agent（`Rc<TestAgent>` 强制转成 `Rc<dyn AgentFace>`）：状态位交给用例记住。
fn build_agent(
    session: Rc<Session>,
    ctx: Context,
    options: LiveOptions,
    statuses: &StatusCells,
) -> Agent {
    let reader = {
        let session = Rc::clone(&session);
        Rc::new(move || fold_model_selection(&session.own_events()))
    };
    let model = AgentModel::new(reader, Rc::clone(&session), options.clone());
    let status = Rc::new(AgentStatusCell::new());
    statuses
        .borrow_mut()
        .insert(session.id().as_str().to_string(), Rc::clone(&status));
    let concrete = Rc::new(TestAgent {
        session,
        ctx,
        options,
        model,
        inbox: Rc::new(EmptyInbox),
        status,
    });
    concrete as Agent
}

// ---- 测试替身：§7.1 创建序的最小工厂 ----

struct TestFactory {
    data: Rc<SessionDataService>,
    sessions: Rc<SessionsService>,
    registry: Rc<AgentRegistry>,
    log: Log,
    model_calls: Rc<Cell<usize>>,
    statuses: StatusCells,
}

impl AgentFactory for TestFactory {
    fn start(&self, owner_ctx: Context, request: AgentStartRequest) -> StartFuture {
        let log = Rc::clone(&self.log);
        let data_service = Rc::clone(&self.data);
        let sessions = Rc::clone(&self.sessions);
        let registry = Rc::clone(&self.registry);
        let model_calls = Rc::clone(&self.model_calls);
        let statuses = Rc::clone(&self.statuses);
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
            log.borrow_mut().push("data".to_string());
            let data = match given_data {
                Some(data) => data,
                None => data_service.create(&session_id, meta).await?,
            };
            let keep_data = Rc::clone(&data);
            // ② 备会话
            log.borrow_mut().push("prepare".to_string());
            let session = sessions.prepare(Rc::clone(&data), ConstructionMode::Create)?;
            // ③ 构造驱动器 + 作用域子 Context（未公告）
            let scope =
                create_scope(&owner_ctx, ScopeKey::new(), &CreateScopeOptions::default())
                    .map_err(|err| DshError::new(ErrorCode::DataUnavailable, err.to_string()))?;
            let agent_ctx = scope.ctx().clone();
            let options = start
                .agent_options
                .clone()
                .unwrap_or_else(|| LiveOptions::constant(AgentOptions::default()));
            let agent = build_agent(Rc::clone(&session), agent_ctx.clone(), options, &statuses);
            log.borrow_mut().push("scope".to_string());
            // ④ 进 SessionStore → 公告 session/created
            log.borrow_mut().push("session-enter".to_string());
            let entered = sessions.enter(Rc::clone(&session))?;
            log.borrow_mut().push("session-announce".to_string());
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
                log.borrow_mut().push("rollback".to_string());
                entered.detach();
                if let Err(close_err) = keep_data.close().await {
                    log.borrow_mut()
                        .push(format!("rollback-close-failed: {close_err}"));
                }
                return Err(err);
            }
            // ⑥ 进 AgentRegistry → serial agent/created
            log.borrow_mut().push("agent-enter".to_string());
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
            // ⑦ 放行队列 → 一次模型调用（队列在 created 之前不跑）
            log.borrow_mut().push("queue-release".to_string());
            model_calls.set(model_calls.get() + 1);
            log.borrow_mut().push("model-call".to_string());
            let teardown = move || -> TeardownFuture {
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

// ---- 夹具 ----

struct Harness {
    root: Context,
    store: StoreHarness,
    registry: Rc<AgentRegistry>,
    log: Log,
    model_calls: Rc<Cell<usize>>,
    statuses: StatusCells,
}

fn harness() -> Harness {
    let root = Context::root();
    let store = setup_store_in(&root);
    let fiber = root
        .plugin(AgentRegistryPlugin, JsonValue::Null)
        .expect("load agent-registry plugin");
    block_on(fiber.await_settled()).expect("agent-registry plugin active");
    let registry = root.get(&AGENTS).expect("agents service");
    let log: Log = Rc::new(RefCell::new(Vec::new()));
    let model_calls = Rc::new(Cell::new(0));
    let statuses: StatusCells = Rc::new(RefCell::new(BTreeMap::new()));
    let factory = Rc::new(TestFactory {
        data: Rc::clone(&store.data_service),
        sessions: Rc::clone(&store.sessions),
        registry: Rc::clone(&registry),
        log: Rc::clone(&log),
        model_calls: Rc::clone(&model_calls),
        statuses: Rc::clone(&statuses),
    });
    let _factory_disposer = registry
        .set_factory(factory)
        .expect("register the agent factory");
    Harness {
        root,
        store,
        registry,
        log,
        model_calls,
        statuses,
    }
}

impl Harness {
    fn recorded(&self) -> Vec<String> {
        self.log.borrow().clone()
    }

    fn create(&self, options: CreateAgentOptions) -> Result<AgentHandle, DshError> {
        block_on(self.registry.create(options))
    }

    fn agent(&self, id: &str) -> Agent {
        let session_id = SessionId::new(id).expect("session id");
        self.registry.get(&session_id).expect("live agent")
    }

    /// 一个只 `enter` 不 `announce` 的 Agent（新会话 + 作用域子 Context）。
    fn unannounced_agent(&self, id: &str) -> (Agent, DetachFn, Entered) {
        let (session, entered) = self.store.open_session(id);
        let scope = create_scope(&self.root, ScopeKey::new(), &CreateScopeOptions::default())
            .expect("scope");
        let options = LiveOptions::constant(AgentOptions::default());
        let agent = build_agent(session, scope.ctx().clone(), options, &self.statuses);
        let detach = self.registry.enter(Rc::clone(&agent)).expect("enter");
        (agent, detach, entered)
    }

    /// 翻转某个活 Agent 的状态位（只在 `idle ⇄ running` 真的变了时发 `agent/status`）。
    fn set_status(&self, id: &str, status: AgentStatus) {
        let agent = self.agent(id);
        let cell = self
            .statuses
            .borrow()
            .get(id)
            .cloned()
            .expect("the test agent records its status cell");
        cell.set(self.registry.chain(), &agent, status);
    }
}

/// 去掉注释后的代码行（源码断言用；行注释里提到的名字不算 `use`）。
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
    // 源码断言 ①：`agent::values` 不 `use` 任何服务（方案 §4.1 末段）。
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
        ],
    );
    // 源码断言 ②：`agent` 模块不 `use` `agent_loop`（方案 §4.2 规则 1）。
    for (file, source) in [
        (
            "src/agent/values.rs",
            include_str!("../src/agent/values.rs"),
        ),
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

    // get(id) 取活条目（同一个句柄面：契约面是 `Rc<dyn AgentFace>`，按 Rc 同一性比）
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
            .contains("agent \"s1\" is already registered"),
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

    // 工厂重复注册即拒（§6.2 setFactory）。
    let duplicate_factory = harness
        .registry
        .set_factory(Rc::new(TestFactory {
            data: Rc::clone(&harness.store.data_service),
            sessions: Rc::clone(&harness.store.sessions),
            registry: Rc::clone(&harness.registry),
            log: Rc::clone(&harness.log),
            model_calls: Rc::clone(&harness.model_calls),
            statuses: Rc::clone(&harness.statuses),
        }))
        .expect_err("a second factory is rejected");
    assert_eq!(duplicate_factory.code(), ErrorCode::AlreadyAttached);
    assert!(
        duplicate_factory
            .message()
            .contains("an agent factory is already registered"),
        "duplicate factory text: {}",
        duplicate_factory.message()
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
        });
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
    let handle = AgentHandle::new(agent.clone(), move || -> TeardownFuture {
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
        });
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
        });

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
        });
    let skipped = Rc::clone(&bail_trace);
    let skipped_listener = harness
        .registry
        .events()
        .on_created(&harness.root, move |_| {
            Rc::clone(&skipped).borrow_mut().push("skipped".to_string());
            Box::pin(async move { Ok(()) })
        });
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

    // 摘除凭据随 Disposer 走：摘掉之后不再被调。
    block_on(first.dispose());
    block_on(second.dispose());
    block_on(failing.dispose());
    block_on(skipped_listener.dispose());
    trace.borrow_mut().clear();
    let third = harness
        .create(CreateAgentOptions::default())
        .expect("create after disposers");
    assert!(
        trace.borrow().is_empty(),
        "disposed listeners are not called again"
    );
    // 被拒的那次创建已经用掉了 agent-1（id 分配不回收；上游的 UUID 也一样）。",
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
        .on_disposed(&harness.root, |_| panic!("disposed listener panic"));
    let recording = Rc::clone(&seen);
    let normal = harness
        .registry
        .events()
        .on_disposed(&harness.root, move |event| {
            Rc::clone(&recording)
                .borrow_mut()
                .push(event.agent.id().as_str().to_string());
        });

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
        });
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

// ---- P106-B5：agent/status 只在 idle ⇄ running 变换时发（判法：一 turn 起止恰两条） ----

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
        });

    let handle = harness
        .create(CreateAgentOptions {
            id: Some(SessionId::new("status-1").expect("id")),
            ..CreateAgentOptions::default()
        })
        .expect("create");
    let agent = Rc::clone(handle.agent());
    assert_eq!(agent.status(), AgentStatus::Idle, "a new agent starts idle");
    assert!(
        statuses.borrow().is_empty(),
        "creation emits no agent/status"
    );

    // 一次 turn 的起止：running →（重复的 running 不发）→ idle。
    harness.set_status("status-1", AgentStatus::Running);
    assert_eq!(agent.status(), AgentStatus::Running);
    harness.set_status("status-1", AgentStatus::Running);
    harness.set_status("status-1", AgentStatus::Idle);
    assert_eq!(agent.status(), AgentStatus::Idle);
    assert_eq!(
        statuses.borrow().clone(),
        vec![AgentStatus::Running, AgentStatus::Idle],
        "one turn start-to-end is exactly two agent/status events"
    );
    assert_eq!(
        statuses
            .borrow()
            .iter()
            .map(|status| status.as_str())
            .collect::<Vec<_>>(),
        vec!["running", "idle"]
    );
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
    assert!(
        harness.recorded().is_empty(),
        "a rejected create never reaches the factory"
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

// ---- P106-B7：创建序：session/created → setup → commit → agent/created → 放行队列（判法：记录序 + 模型调用在 created 之后） ----

#[test]
fn p106_b7_creation_order() {
    let harness = harness();
    // 工厂、监听者与 setup 都往同一条 trace 里记（harness.log）。
    let trace = Rc::clone(&harness.log);

    let session_trace = Rc::clone(&trace);
    let session_listener = on_session_created(&harness.root, move |session| {
        Rc::clone(&session_trace)
            .borrow_mut()
            .push(format!("session/created:{}", session.id()));
        Ok(())
    })
    .expect("register session/created listener");
    let created_trace = Rc::clone(&trace);
    let created_listener = harness
        .registry
        .events()
        .on_created(&harness.root, move |event| {
            Rc::clone(&created_trace)
                .borrow_mut()
                .push(format!("agent/created:{}", event.agent.id()));
            Box::pin(async move { Ok(()) })
        });
    // setup 记一步、回一个同步提交点；commit 记一步。
    let setup_trace = Rc::clone(&trace);
    let setup: AgentSetup = Rc::new(move |_ctx, _agent| {
        let trace = Rc::clone(&setup_trace);
        trace.borrow_mut().push("setup".to_string());
        let commit_trace = Rc::clone(&trace);
        Box::pin(async move {
            Ok(Some(AgentSetupCommit::new(move || {
                commit_trace.borrow_mut().push("commit".to_string());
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

    let observed = harness.recorded();
    assert_eq!(
        observed,
        vec![
            "data",
            "prepare",
            "scope",
            "session-enter",
            "session-announce",
            "session/created:order-1",
            "setup",
            "commit",
            "agent-enter",
            "agent/created:order-1",
            "queue-release",
            "model-call",
        ],
        "§7.1 creation order: session/created → setup → commit → agent/created → queue release"
    );
    let model_call_position = observed
        .iter()
        .position(|step| step == "model-call")
        .expect("the model call is recorded");
    let created_position = observed
        .iter()
        .position(|step| step == "agent/created:order-1")
        .expect("agent/created is recorded");
    assert!(
        model_call_position > created_position,
        "the model call happens after agent/created"
    );
    assert_eq!(harness.model_calls.get(), 1);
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

#[test]
fn p106_b8_setup_failure_rollback() {
    let harness = harness();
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
    let steps = harness.recorded();
    assert!(
        steps.contains(&"rollback".to_string()),
        "the factory unwinds after the setup failure: {steps:?}"
    );
    assert!(
        !steps
            .iter()
            .any(|step| step.starts_with("rollback-close-failed")),
        "closing the data succeeds: {steps:?}"
    );
    assert!(
        !steps.iter().any(|step| step == "agent-enter"),
        "the unpublished agent never enters the registry: {steps:?}"
    );
    assert!(
        !steps
            .iter()
            .any(|step| step == "queue-release" || step == "model-call"),
        "the queue never runs after a rolled back setup: {steps:?}"
    );
    assert_eq!(
        harness.model_calls.get(),
        0,
        "zero model calls on a rolled back creation"
    );
    assert!(
        harness.registry.list().is_empty(),
        "a rolled back creation registers nothing"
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
}

// ---- P106-B9：活动归属：正在跑的活动属于那个 Agent（判法：两个 Agent 并发时各收各的） ----

#[test]
fn p106_b9_agent_attribution() {
    let harness = harness();
    let first = harness
        .create(CreateAgentOptions {
            id: Some(SessionId::new("attr-1").expect("id")),
            ..CreateAgentOptions::default()
        })
        .expect("create first")
        .agent()
        .clone();
    let second = harness
        .create(CreateAgentOptions {
            id: Some(SessionId::new("attr-2").expect("id")),
            ..CreateAgentOptions::default()
        })
        .expect("create second")
        .agent()
        .clone();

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
        });
    let record = Rc::clone(&errors_second);
    let second_listener = harness
        .registry
        .events()
        .on_error(second.ctx(), move |event| {
            Rc::clone(&record).borrow_mut().push((
                event.agent.id().as_str().to_string(),
                event.error.message().to_string(),
            ));
        });
    let record = Rc::clone(&errors_global);
    let global_listener = harness
        .registry
        .events()
        .on_error(&harness.root, move |event| {
            Rc::clone(&record).borrow_mut().push((
                event.agent.id().as_str().to_string(),
                event.error.message().to_string(),
            ));
        });

    // 两个活动各归各的 Agent：agent/error 的 agent 字段就是这个句柄
    // （融合派发器从 `agent` 的 `ctx()` 的作用域标记取派发键 —— 契约面不把作用域键放进 15 个方法）。
    agent_events(harness.registry.chain(), &first).emit_error(
        1,
        1,
        AgentFailure::unknown("boom-first"),
    );
    agent_events(harness.registry.chain(), &second).emit_error(
        1,
        1,
        AgentFailure::unknown("boom-second"),
    );

    assert_eq!(
        errors_first.borrow().clone(),
        vec![("attr-1".to_string(), "boom-first".to_string())],
        "an agent-scoped listener receives only its own agent"
    );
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
        "an unscoped listener receives both"
    );

    // 同样的作用域规则对 agent/status 成立，且载荷里的 agent 是同一个句柄（按身份比）。
    let statuses: Rc<RefCell<Vec<Agent>>> = Rc::new(RefCell::new(Vec::new()));
    let record = Rc::clone(&statuses);
    let status_listener = harness
        .registry
        .events()
        .on_status(second.ctx(), move |event| {
            Rc::clone(&record)
                .borrow_mut()
                .push(Rc::clone(&event.agent));
        });
    harness.set_status("attr-1", AgentStatus::Running);
    assert!(
        statuses.borrow().is_empty(),
        "the first agent's status is not delivered to the second's listener"
    );
    harness.set_status("attr-2", AgentStatus::Running);
    assert_eq!(statuses.borrow().len(), 1);
    assert!(
        agents_same(&statuses.borrow()[0], &second),
        "the payload carries that same agent handle"
    );

    block_on(first_listener.dispose());
    block_on(second_listener.dispose());
    block_on(global_listener.dispose());
    block_on(status_listener.dispose());
}

// ---- P106-B33：工厂可替换：set_factory 唯一注册、重复即拒；卸载时先拆活句柄再摘工厂；
//      换一个 driver 只改装配、不改契约（判法：最小 DIY driver 夹具替掉默认 loop 起一次 turn） ----

#[test]
fn p106_b33_loop_replacement() {
    let root = Context::root();
    let store = setup_store_in(&root);
    let fiber = root
        .plugin(AgentRegistryPlugin, JsonValue::Null)
        .expect("load agent-registry plugin");
    block_on(fiber.await_settled()).expect("agent-registry plugin active");
    let registry = root.get(&AGENTS).expect("agents service");

    let log: Log = Rc::new(RefCell::new(Vec::new()));
    let turns = Rc::new(Cell::new(0));
    // ① 装配期就决定用 DIY driver：set_factory 唯一注册（不装默认的 agent_loop）。
    let disposer = registry
        .set_factory(Rc::new(DiyFactory {
            registry: Rc::clone(&registry),
            data: Rc::clone(&store.data_service),
            sessions: Rc::clone(&store.sessions),
            log: Rc::clone(&log),
            turns: Rc::clone(&turns),
        }))
        .expect("the DIY factory registers");

    // ② ctx.agents.create 走的是新工厂；agent/created 也走链（契约面不绑死默认实现）。
    let created: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let created_agents: Rc<RefCell<Vec<Agent>>> = Rc::new(RefCell::new(Vec::new()));
    let record = Rc::clone(&created);
    let record_agent = Rc::clone(&created_agents);
    let created_listener = registry.events().on_created(&root, move |event| {
        Rc::clone(&record)
            .borrow_mut()
            .push(format!("{}:{}", event.agent.id(), event.source));
        Rc::clone(&record_agent)
            .borrow_mut()
            .push(Rc::clone(&event.agent));
        Box::pin(async move { Ok(()) })
    });
    let disposed: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let record = Rc::clone(&disposed);
    let disposed_listener = registry.events().on_disposed(&root, move |event| {
        Rc::clone(&record)
            .borrow_mut()
            .push(event.agent.id().as_str().to_string());
    });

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

    // ③ DIY driver 起一次 turn（不接 LLM、不装 agent_loop）：
    //    running → turn/start → user/message → turn/end{completed} → idle。
    let statuses: Rc<RefCell<Vec<AgentStatus>>> = Rc::new(RefCell::new(Vec::new()));
    let record = Rc::clone(&statuses);
    let status_listener = registry.events().on_status(&root, move |event| {
        Rc::clone(&record).borrow_mut().push(event.status);
    });
    handle
        .agent()
        .followup(user_message("diy-u1", "hello from the DIY driver"));
    assert_eq!(turns.get(), 1, "the DIY driver ran one turn");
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
            "turn/end".to_string()
        ],
        "the minimal DIY turn writes turn/start then user/message then turn/end"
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

    // ④ 工厂唯一注册：再装一个（默认 agent_loop 或另一个 DIY driver）也被拒。
    let rejected = registry
        .set_factory(Rc::new(DiyFactory {
            registry: Rc::clone(&registry),
            data: Rc::clone(&store.data_service),
            sessions: Rc::clone(&store.sessions),
            log: Rc::clone(&log),
            turns: Rc::new(Cell::new(0)),
        }))
        .expect_err("a second factory is rejected while the DIY one is loaded");
    assert_eq!(rejected.code(), ErrorCode::AlreadyAttached);
    assert!(
        rejected
            .message()
            .contains("an agent factory is already registered"),
        "duplicate factory text: {}",
        rejected.message()
    );
    // 被拒的注册不影响在册的那一个：create 仍走 DIY 工厂。
    let another = block_on(registry.create(CreateAgentOptions::default()))
        .expect("create still goes through the loaded DIY factory");
    assert_eq!(another.agent().id().as_str(), "agent-1");

    // ⑤ 卸载：先拆活句柄（注册序、公告过的各发一条 agent/disposed），再摘工厂。
    block_on(disposer.dispose());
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
    // 工厂也摘掉了：create 早失败（没有工厂）。
    let no_factory = block_on(registry.create(CreateAgentOptions::default()))
        .expect_err("create without a factory fails after unload");
    assert_eq!(no_factory.message(), NO_AGENT_FACTORY_MESSAGE);

    // ⑥ 换一个 driver 只改装配：卸掉之后可以再装一个新的工厂，create 走的就是它。
    let turns_after = Rc::new(Cell::new(0));
    let replaced = registry
        .set_factory(Rc::new(DiyFactory {
            registry: Rc::clone(&registry),
            data: Rc::clone(&store.data_service),
            sessions: Rc::clone(&store.sessions),
            log: Rc::clone(&log),
            turns: Rc::clone(&turns_after),
        }))
        .expect("a fresh factory can register after the old one is unloaded");
    let fresh = block_on(registry.create(CreateAgentOptions {
        id: Some(SessionId::new("diy-2").expect("id")),
        ..CreateAgentOptions::default()
    }))
    .expect("create through the replacement factory");
    fresh
        .agent()
        .followup(user_message("diy-u2", "the replacement driver"));
    assert_eq!(
        turns_after.get(),
        1,
        "the replacement factory driver runs its own turn"
    );
    block_on(fresh.dispose()).expect("dispose the fresh agent");
    assert_eq!(
        disposed.borrow().len(),
        3,
        "dispose of the fresh handle emits its agent/disposed"
    );
    block_on(replaced.dispose());
    assert!(registry.list().is_empty(), "everything is torn down again");

    block_on(created_listener.dispose());
    block_on(disposed_listener.dispose());
    block_on(status_listener.dispose());
}
