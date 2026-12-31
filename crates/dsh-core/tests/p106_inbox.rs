//! P1-06 / T2 的 inbox 耐久面账本用例（方案 **v1.3** §5.1 / §5.3 / §6.4 / §6.13 / §7.6 / §8 的 I6·I7·I15；
//! 附录 A 的 P106-B10…B17 + P106-B32）。
//!
//! 九条账本用例名逐字是账本的用例列（T6 登记账本时按名比对）：
//! p106_b10_send_targets / p106_b11_wake_after_abort / p106_b12_cancel_semantics /
//! p106_b13_when_idle / p106_b14_maintenance / p106_b15_inbox_splice / p106_b16_inbox_fold /
//! p106_b17_claim_return / p106_b32_wake_drives。
//!
//! **本卡只落耐久面与唤醒面**（`agent_loop::values` / `agent_loop::inbox` / `agent_loop::wake`）：
//! - 真 driver 的 turn / step 主循环归 T3；本文件的「替身活动体」[`stand_in_driver`] 只做
//!   「turn/start → 认领 → user/message → turn/end」四步（不推流、不调模型、不写 request 事件），
//!   让 `send` / `cancel` / `when_idle` / `run_maintenance` 的语义可断言；
//! - **B32（唤醒即驱动）断言落在产品侧的 [`LoopControl`]**：`followup` 之后不 await 也已被提交
//!   （[`ManualSpawner`] 的提交计数 ≥ 1）、`when_idle()` 只等收敛、维护期 / 已取消活动的唤醒位在
//!   收敛后重放、`disposed` 的取消不重放、端口缺席 / 提交失败时 `when_idle()` 兜底 inline（I15）。
//!   **真 driver 复用这段、由 T3 再断言**（`tests/p106_step.rs` / `tests/p106_turn.rs` 的真活动）；
//! - 投影的 **fold** 与 **wire 视图**用注册后的 `ProjectionHandle::state_of` 读（键 `inbox` / v3），
//!   命令面走 [`LoopInbox`]（`AgentInbox` 的真实现），三个 live 通知走 T1 的 `AgentEventChain`；
//! - 跨语言形状保底（§12.5 第 7 条）：`p106_t2_splice_wire_shape` 手写 `e018ed8` 字段名
//!   （`removedCount` / `outcome` / `inserted`）的 splice JSON 逐条读回；非法坐标 / 重复 id 被拒。

mod support;

use std::cell::RefCell;
use std::rc::Rc;

use cordis_core::{Context, Fiber, LocalBoxFuture};
use dsh_core::agent::{
    fold_model_selection, Agent, AgentCancelCause, AgentFace, AgentInbox, AgentMaintenance,
    AgentModel, AgentOptions, AgentRegistry, AgentRegistryPlugin, AgentSpawner, AgentStatus,
    DetachFn, InboxEvent, InboxTarget, LiveOptions, AGENTS, AGENT_SPAWNER,
};
use dsh_core::agent_loop::{
    aborted_turn_end_reason, apply_inbox, fold_inbox, inbox_projection, inbox_wire_view,
    DriverLoop, InboxOutcome, InboxSplice, InboxState, LoopControl, LoopControlConfig, LoopInbox,
    Phase, ReadInboxState, INBOX_PROJECTION_KEY, INBOX_SPLICED_EVENT, INBOX_STATE_VERSION,
};
use dsh_core::error::{DshError, ErrorCode};
use dsh_core::scope::{create_scope, CreateScopeOptions, ScopeKey};
use dsh_core::session::{
    CoreEvent, EventInput, EventPayload, SessionEndSeedEvent, SessionEvent, SessionId, SessionSeq,
    StepStartEvent, SurfaceIntent, TurnEndEvent, TurnEndReason, TurnStartEvent, UnixMillis,
};
use dsh_core::session_projection::{
    ProjectionHandle, SessionProjectionPlugin, SESSION_PROJECTIONS,
};
use dsh_core::session_store::{Entered, Session};
use dsh_core::values::{MessageId, UserMessage};
use serde_json::{json, Value as JsonValue};
use support::agent_spawner::{Gate, ManualSpawner};
use support::loop_kit::{loop_harness, reason_kind};
use support::runtime::{block_on, poll_once, setup_store_in, user_message, StoreHarness};
use support::TIME;

/// 执行器端口的三种形态：手控队列 / 提交即拒 / 端口缺席（`when_idle` 兜底 inline）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Port {
    /// 手控队列（[`ManualSpawner`]）：提交记账、测试决定何时推进。
    Manual,
    /// 提交一律被拒（模拟执行器已关闭 / 队列满）。
    Rejecting,
    /// 没有注入 `AGENT_SPAWNER`。
    Absent,
}

/// 一个 inbox 耐久面的最小活体：注册表 + inbox 投影（注册后的句柄）+ 手控 spawner + 替身活动体 + Agent。
struct Fixture {
    root: Context,
    _store: StoreHarness,
    registry: Rc<AgentRegistry>,
    session: Rc<Session>,
    _entered: Entered,
    inbox: Rc<LoopInbox>,
    control: Rc<LoopControl>,
    agent: Agent,
    spawner: Option<Rc<ManualSpawner>>,
    projection: Rc<ProjectionHandle<InboxState>>,
    _detach: DetachFn,
    _fiber: Fiber,
    _proj_fiber: Fiber,
}

/// 契约面的最小 Agent（15 个方法全委派给产品侧的 [`LoopControl`] / [`LoopInbox`] / `AgentModel`）。
///
/// 真 turn / step 在 T3 的 `ReactLoopAgent`；这里只把 `AgentFace` 的入口接到本卡的产品片段上，
/// 好让 B10 / B11 / B12 / B13 / B14 / B32 走**契约面**（`agent.followup(...)` 等）而不是旁路。
struct TestAgent {
    control: Rc<LoopControl>,
    inbox: Rc<LoopInbox>,
    session: Rc<Session>,
    ctx: Context,
    options: LiveOptions,
    model: AgentModel,
    registry: Rc<AgentRegistry>,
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

// ---- 替身活动体（真 driver 的 kick 归 T3）----

/// 替身活动体（[`DriverLoop`]）：与真 driver 的 `kick` 同形（有活就接着跑下一个 turn），但一个 turn
/// 只有四步：`turn/start` → 认领（`next-step` 全清 + `next-turn` 一条）→ `user/message` → `turn/end`。
///
/// **生产侧由 T3 的真 driver 断言**：下面两条是 `DriverLoop` 的产品侧契约（`wake.rs` 的 `DriverLoop`
/// doc），本文件只是替身活动体 —— 真 turn 的写入序、`step/start`、工具批与推流由 T3 断言。
///
/// 与真 driver 共用的产品侧语义（这几条就是要被断言的）：
/// - **每个 turn 开头重读令牌**（`activity_token`；换令牌只在 `begin_next_turn`），令牌已触发 ⇒
///   **不开 turn、不认领队列**（上游 `signal.throwIfAborted()` 在 `turn/start` 之前），直接收敛；
/// - 挂起点（`hold` gate）放行后若活动已取消 ⇒ 先 `return_claims()`（队列没被 clear 时把认领还回
///   `next-turn` 头）再落 `turn/end{aborted, reason}`，然后收敛（不重放，除非 latch 挂着）；
/// - 正常结算落 `turn/end{completed}`，队列还有活就 `begin_next_turn()` 接着跑。
fn stand_in_driver(session: Rc<Session>, hold: Option<Rc<Gate>>) -> DriverLoop {
    Rc::new(move |control: &Rc<LoopControl>| {
        let control = Rc::clone(control);
        let session = Rc::clone(&session);
        let hold = hold.clone();
        Box::pin(async move {
            loop {
                let Some(token) = control.activity_token() else {
                    return;
                };
                if token.is_cancelled() {
                    return;
                }
                let turn = control.current_turn() + 1;
                append_core(
                    &session,
                    CoreEvent::TurnStart(TurnStartEvent {
                        turn,
                        extra: Default::default(),
                    }),
                );
                control.note_turn(turn);
                let claimed = control.inbox().claim(InboxTarget::NextTurn, turn);
                for message in &claimed {
                    let input = EventInput::new(
                        EventPayload::Core(CoreEvent::UserMessage(message.clone())),
                        Some(SurfaceIntent::append()),
                    )
                    .expect("user/message input");
                    session.append(input).expect("append user/message");
                }
                if let Some(gate) = &hold {
                    gate.wait().await;
                }
                let cause = control.activity_cancel_cause();
                if cause.is_some() {
                    control.inbox().return_claims();
                }
                let reason = match &cause {
                    Some(cause) => aborted_turn_end_reason(cause),
                    None => TurnEndReason::completed(),
                };
                append_core(
                    &session,
                    CoreEvent::TurnEnd(TurnEndEvent {
                        turn,
                        reason,
                        extra: Default::default(),
                    }),
                );
                if cause.is_some() {
                    return;
                }
                if !control.begin_next_turn() {
                    return;
                }
            }
        })
    })
}

// ---- 装配与断言辅助 ----

fn fixture(id: &str, port: Port) -> Fixture {
    fixture_with_gate(id, port, None)
}

fn fixture_with_gate(id: &str, port: Port, hold: Option<Rc<Gate>>) -> Fixture {
    let root = Context::root();
    let store = setup_store_in(&root);
    let fiber = root
        .plugin(AgentRegistryPlugin, JsonValue::Null)
        .expect("load agent-registry plugin");
    block_on(fiber.await_settled()).expect("agent-registry plugin active");
    let registry = root.get(&AGENTS).expect("agents service");
    let proj_fiber = root
        .plugin(SessionProjectionPlugin, JsonValue::Null)
        .expect("load session-projection plugin");
    block_on(proj_fiber.await_settled()).expect("session-projection plugin active");
    let projections = root
        .get(&SESSION_PROJECTIONS)
        .expect("sessionProjections service");
    let (session, entered) = store.open_session(id);
    let projection = Rc::new(
        projections
            .register(&root, inbox_projection())
            .expect("register the inbox projection"),
    );
    let read_state: ReadInboxState = {
        let projection = Rc::clone(&projection);
        let session = Rc::clone(&session);
        Rc::new(move || {
            let view = session.readonly_view();
            projection
                .state_of(view.as_ref())
                .map(|state| (*state).clone())
        })
    };
    let inbox = LoopInbox::new(
        read_state,
        Rc::clone(&session),
        Rc::clone(registry.events()),
    );
    let spawner = match port {
        Port::Absent => None,
        Port::Manual | Port::Rejecting => Some(ManualSpawner::new()),
    };
    if matches!(port, Port::Rejecting) {
        if let Some(spawner) = &spawner {
            spawner.reject_submissions(true);
        }
    }
    let kick = stand_in_driver(Rc::clone(&session), hold);
    let control = LoopControl::new(LoopControlConfig {
        agent_id: session.id().clone(),
        registry: Rc::clone(&registry),
        inbox: Rc::clone(&inbox),
        spawner: spawner
            .clone()
            .map(|spawner| spawner as Rc<dyn AgentSpawner>),
        kick,
        last_turn: 0,
        logger: root.logger("agent-loop"),
    });
    let options = LiveOptions::constant(AgentOptions::default());
    let reader = {
        let session = Rc::clone(&session);
        Rc::new(move || fold_model_selection(&session.own_events()))
    };
    let model = AgentModel::new(reader, Rc::clone(&session), options.clone());
    let scope =
        create_scope(&root, ScopeKey::new(), &CreateScopeOptions::default()).expect("agent scope");
    let agent: Agent = Rc::new(TestAgent {
        control: Rc::clone(&control),
        inbox: Rc::clone(&inbox),
        session: Rc::clone(&session),
        ctx: scope.ctx().clone(),
        options,
        model,
        registry: Rc::clone(&registry),
    });
    inbox.attach_agent(&agent);
    let detach = registry.enter(Rc::clone(&agent)).expect("enter agent");
    Fixture {
        root,
        _store: store,
        registry,
        session,
        _entered: entered,
        inbox,
        control,
        agent,
        spawner,
        projection,
        _detach: detach,
        _fiber: fiber,
        _proj_fiber: proj_fiber,
    }
}

fn spawner_of(fx: &Fixture) -> Rc<ManualSpawner> {
    fx.spawner.clone().expect("fixture has a manual spawner")
}

/// 一条用户消息（`support::runtime::user_message` 的短别名）。
fn user(id: &str, text: &str) -> UserMessage {
    user_message(id, text)
}

fn mid(id: &str) -> MessageId {
    MessageId::new(id).expect("message id")
}

/// 队列里的消息 id（按序）。
fn ids(messages: &[UserMessage]) -> Vec<String> {
    messages
        .iter()
        .map(|message| message.id.to_string())
        .collect()
}

fn append_core(session: &Rc<Session>, core: CoreEvent) -> Rc<SessionEvent> {
    let input = EventInput::new(EventPayload::Core(core), None).expect("log-only core event input");
    session.append(input).expect("append core event")
}

/// 从 `from` 起的日志切片。
fn events_since(session: &Session, from: usize) -> Vec<Rc<SessionEvent>> {
    session.own_events().into_iter().skip(from).collect()
}

/// 从 `from` 起的 `agent/inbox/spliced` 载荷（按序）。
fn splices_since(session: &Session, from: usize) -> Vec<JsonValue> {
    events_since(session, from)
        .into_iter()
        .filter(|event| event.payload.type_name() == INBOX_SPLICED_EVENT)
        .map(|event| event.data_json())
        .collect()
}

/// 从 `from` 起的事件类型名序列。
fn names_since(session: &Session, from: usize) -> Vec<String> {
    events_since(session, from)
        .into_iter()
        .map(|event| event.payload.type_name().to_string())
        .collect()
}

/// 已经落了多少条 `turn/start`。
fn turns(session: &Session) -> usize {
    session
        .own_events()
        .iter()
        .filter(|event| event.payload.type_name() == "turn/start")
        .count()
}

/// 最后一条 `turn/end` 的 reason。
fn last_turn_end(session: &Session) -> TurnEndReason {
    let events = session.own_events();
    let event = events
        .iter()
        .rev()
        .find(|event| event.payload.type_name() == "turn/end")
        .expect("a turn/end must be logged");
    match &event.payload {
        EventPayload::Core(CoreEvent::TurnEnd(end)) => end.reason.clone(),
        other => panic!("expected turn/end payload, got {}", other.type_name()),
    }
}

/// 读一次注册后的 `inbox` 投影状态（`ProjectionHandle::state_of`）。
fn inbox_state(fx: &Fixture) -> InboxState {
    let view = fx.session.readonly_view();
    (*fx.projection
        .state_of(view.as_ref())
        .expect("read the inbox projection"))
    .clone()
}

/// 一条手写的 `agent/inbox/spliced` 事件（不进日志：直接给 fold 用）。
fn splice_event(seq: u64, data: JsonValue) -> Rc<SessionEvent> {
    Rc::new(SessionEvent {
        seq: SessionSeq::new(seq),
        time: UnixMillis::new(TIME),
        payload: EventPayload::Opaque {
            type_name: INBOX_SPLICED_EVENT.to_string(),
            data,
        },
        surface: None,
        ignorable: false,
    })
}

fn core_event(seq: u64, core: CoreEvent) -> Rc<SessionEvent> {
    Rc::new(SessionEvent {
        seq: SessionSeq::new(seq),
        time: UnixMillis::new(TIME),
        payload: EventPayload::Core(core),
        surface: None,
        ignorable: false,
    })
}

/// 一条 `e018ed8` 形状的用户消息（logged message 的 JSON：`id` / `role` / `content` / `source`）。
fn message_json(id: &str, text: &str) -> JsonValue {
    json!({
        "id": id,
        "role": "user",
        "content": [{ "type": "text", "text": text }],
        "source": { "kind": "user" }
    })
}

// ---- P106-B10：send / followup / steer / inject 的目标队列与唤醒位 ----

#[test]
fn p106_b10_send_targets() {
    let fx = fixture("s-b10", Port::Manual);
    let spawner = spawner_of(&fx);
    let inbox = &fx.inbox;
    let log_start = fx.session.own_events().len();

    // ① followup：next-turn 尾 + 唤醒位（立刻提交 driver）
    fx.agent.followup(user("m1", "one"));
    assert_eq!(ids(&inbox.next_turn()), vec!["m1"], "followup → next-turn");
    assert!(inbox.next_step().is_empty());
    assert_eq!(spawner.submissions(), 1, "followup 立刻起驱动（wakeup）");
    assert_eq!(fx.control.phase(), Phase::Running { turn: 0, step: 0 });
    assert_eq!(
        fx.agent.status(),
        AgentStatus::Running,
        "活动起 ⇒ status 报 running"
    );

    // ② inject：next-step、不唤醒（活动已在跑：不重复起 driver）
    fx.agent.inject(user("m2", "two"));
    assert_eq!(ids(&inbox.next_step()), vec!["m2"], "inject → next-step");
    assert_eq!(ids(&inbox.next_turn()), vec!["m1"]);
    assert_eq!(spawner.submissions(), 1, "inject 不唤醒");

    // ③ steer：next-step 尾 + 唤醒位（活动已在跑 ⇒ 不重复起 driver，由它自己重读队列）
    fx.agent.steer(user("m3", "three"));
    assert_eq!(
        ids(&inbox.next_step()),
        vec!["m2", "m3"],
        "steer → next-step 尾"
    );
    assert_eq!(spawner.submissions(), 1, "活动在跑：不重复起 driver");

    // ④ send(target, wakeup)：目标与唤醒位各一条
    fx.agent
        .send(user("m4", "four"), InboxTarget::NextTurn, false);
    assert_eq!(ids(&inbox.next_turn()), vec!["m1", "m4"]);
    assert_eq!(spawner.submissions(), 1, "wakeup=false 不唤醒");
    fx.agent
        .send(user("m5", "five"), InboxTarget::NextTurn, true);
    assert_eq!(ids(&inbox.next_turn()), vec!["m1", "m4", "m5"]);
    assert_eq!(
        spawner.submissions(),
        1,
        "活动在跑：wakeup=true 也不重复起 driver"
    );
    assert_eq!(spawner.queued(), 1, "只有一份 driver 任务在队");

    // 每次队列变更恰一条归一化 splice（I6）：五次 send 五次 splice，载荷只有 inserted
    let splices = splices_since(&fx.session, log_start);
    assert_eq!(splices.len(), 5, "五次 send 恰五条 splice：{splices:?}");
    let expected = [
        ("next-turn", 0u64, "m1"),
        ("next-step", 0, "m2"),
        ("next-step", 1, "m3"),
        ("next-turn", 1, "m4"),
        ("next-turn", 2, "m5"),
    ];
    for (index, splice) in splices.iter().enumerate() {
        let (target, start, id) = expected[index];
        assert_eq!(splice["target"], json!(target), "splice #{index}: {splice}");
        assert_eq!(
            splice["start"],
            json!(start),
            "append 到队尾 ⇒ start = 当时的 len: {splice}"
        );
        assert!(
            splice.get("removedCount").is_none(),
            "纯插入不带 removedCount: {splice}"
        );
        assert!(
            splice.get("outcome").is_none(),
            "纯插入不带 outcome: {splice}"
        );
        assert_eq!(
            splice["inserted"][0]["id"],
            json!(id),
            "inserted 是整条消息（带 id）"
        );
    }

    // ⑤ 空队列的 idle agent：wakeup 决定「提交 vs 不提交」
    let idle = fixture("s-b10-idle", Port::Manual);
    let idle_spawner = spawner_of(&idle);
    idle.agent
        .send(user("i1", "i1"), InboxTarget::NextTurn, false);
    assert_eq!(ids(&idle.inbox.next_turn()), vec!["i1"]);
    assert_eq!(
        idle_spawner.submissions(),
        0,
        "wakeup=false 落 next-turn 但不唤醒"
    );
    assert_eq!(
        idle.control.phase(),
        Phase::Idle { last_turn: 0 },
        "没起活动"
    );
    idle.agent
        .send(user("i2", "i2"), InboxTarget::NextStep, true);
    assert_eq!(ids(&idle.inbox.next_step()), vec!["i2"]);
    assert_eq!(idle_spawner.submissions(), 1, "wakeup=true 立刻起驱动");
    assert_eq!(idle.control.phase(), Phase::Running { turn: 0, step: 0 });
}

// ---- P106-B11：已取消活动里的唤醒输入归 next-turn ----

#[test]
fn p106_b11_wake_after_abort() {
    let fx = fixture("s-b11", Port::Manual);
    let spawner = spawner_of(&fx);
    // 起一个活动（还没跑），再取消它但保留队列 ⇒ 活动已取消、还没收敛
    fx.agent.followup(user("m1", "one"));
    fx.agent.cancel(AgentCancelCause::User, true);
    assert_eq!(
        fx.control
            .activity_token()
            .map(|token| token.is_cancelled()),
        Some(true),
        "取消触发的是当前活动的令牌"
    );
    assert!(!fx.control.phase().is_idle(), "还没收敛：相位仍是 running");

    // 唤醒输入（steer / wakeup=true）：目标重分类为 next-turn —— 不加入已取消的活动
    fx.agent.steer(user("m2", "two"));
    assert!(
        fx.inbox.next_step().is_empty(),
        "已取消活动里的唤醒输入不进 next-step"
    );
    assert_eq!(
        ids(&fx.inbox.next_turn()),
        vec!["m1", "m2"],
        "唤醒输入归 next-turn"
    );
    // 非唤醒输入（inject）仍按调用方给的目标落（不重分类）
    fx.agent.inject(user("m3", "three"));
    assert_eq!(ids(&fx.inbox.next_step()), vec!["m3"]);

    // 已取消的活动收敛时不开 turn、不写 user/message；latch 重放起新活动把队列跑完
    let log_start = fx.session.own_events().len();
    assert!(spawner.poll_front(), "活动 A 收敛（已取消 ⇒ 不开 turn）");
    assert!(
        names_since(&fx.session, log_start).is_empty(),
        "已取消的活动不开 turn、不落任何事件"
    );
    assert_eq!(
        spawner.submissions(),
        2,
        "收敛后重放唤醒位（活动 B 已提交）"
    );
    assert!(spawner.drain(), "活动 B 把队列跑完");
    assert!(fx.inbox.next_turn().is_empty() && fx.inbox.next_step().is_empty());
    assert_eq!(turns(&fx.session), 2, "m1/m2 两个 turn 各开一次");
    assert_eq!(
        names_since(&fx.session, log_start),
        vec![
            "turn/start",
            "agent/inbox/spliced", // claim：清 next-step 全部（m3）
            "agent/inbox/spliced", // claim：取 next-turn 一条（m1）
            "user/message",
            "user/message",
            "turn/end",
            "turn/start",
            "agent/inbox/spliced", // claim：取 next-turn 一条（m2）
            "user/message",
            "turn/end",
        ],
        "重放后的写入序：turn 1 认领 next-step(m3) + next-turn(m1)；turn 2 认领 m2"
    );
    assert_eq!(fx.control.phase(), Phase::Idle { last_turn: 2 });

    // 对照：活动没被取消时，steer 仍落 next-step（不重分类）
    let live = fixture("s-b11-live", Port::Manual);
    live.agent.followup(user("l1", "l1"));
    live.agent.steer(user("l2", "l2"));
    assert_eq!(ids(&live.inbox.next_step()), vec!["l2"]);
    assert_eq!(ids(&live.inbox.next_turn()), vec!["l1"]);
}

// ---- P106-B12：cancel(cause, keep_inbox) 的四种 cause × keep_inbox 真/假 ----

#[test]
fn p106_b12_cancel_semantics() {
    let causes = [
        (AgentCancelCause::User, "user", None),
        (AgentCancelCause::Parent, "parent", None),
        (AgentCancelCause::Disposed, "disposed", None),
        (
            AgentCancelCause::Hook {
                reason: "policy".to_string(),
            },
            "hook",
            Some("policy"),
        ),
    ];
    for (index, (cause, kind, hook_reason)) in causes.into_iter().enumerate() {
        for keep_inbox in [false, true] {
            let id = format!("s-b12-{index}-{keep_inbox}");
            let gate = Gate::new();
            let fx = fixture_with_gate(&id, Port::Manual, Some(Rc::clone(&gate)));
            let spawner = spawner_of(&fx);

            // 起活动并推到 turn 中间（turn/start + 认领 + user/message 之后挂在 gate 上）
            fx.agent.followup(user("m1", "one"));
            fx.agent.inject(user("m2", "two"));
            assert_eq!(spawner.submissions(), 1);
            assert!(!spawner.poll_front(), "替身活动体挂起在 turn 中间");
            // 挂起期间排队的新输入（cancel 要清的队列）
            fx.agent.inject(user("q1", "q1"));
            fx.agent
                .send(user("q2", "q2"), InboxTarget::NextTurn, false);
            assert_eq!(ids(&fx.inbox.next_step()), vec!["q1"]);
            assert_eq!(ids(&fx.inbox.next_turn()), vec!["q2"]);

            let clear_start = fx.session.own_events().len();
            fx.agent.cancel(cause.clone(), keep_inbox);
            assert!(
                fx.control
                    .activity_token()
                    .is_some_and(|token| token.is_cancelled()),
                "[{id}] 取消令牌已触发"
            );
            let cleared = splices_since(&fx.session, clear_start);
            if keep_inbox {
                assert!(cleared.is_empty(), "[{id}] keep_inbox: 队列不动");
                assert_eq!(ids(&fx.inbox.next_step()), vec!["q1"]);
                assert_eq!(ids(&fx.inbox.next_turn()), vec!["q2"]);
            } else {
                assert_eq!(
                    cleared.len(),
                    2,
                    "[{id}] 清两个队列 ⇒ 两条 splice：{cleared:?}"
                );
                assert_eq!(cleared[0]["target"], json!("next-step"), "先清 next-step");
                assert_eq!(cleared[1]["target"], json!("next-turn"), "再清 next-turn");
                for splice in &cleared {
                    assert_eq!(
                        splice["outcome"],
                        json!("canceled"),
                        "clear 的删除带 outcome"
                    );
                }
                assert!(fx.inbox.next_step().is_empty() && fx.inbox.next_turn().is_empty());
            }

            // 放行：活动在已取消状态里结算 ⇒ turn/end{aborted, cause}
            gate.open();
            assert!(spawner.drain(), "活动收敛");
            let reason = last_turn_end(&fx.session);
            assert_eq!(reason.kind(), "aborted", "[{id}] turn/end.reason.kind");
            let recorded = reason.cancel_cause().expect("aborted 带 reason");
            assert_eq!(recorded.kind(), kind, "[{id}] cause.kind");
            if let Some(expected) = hook_reason {
                assert_eq!(
                    recorded.fields().get("reason").and_then(JsonValue::as_str),
                    Some(expected),
                    "[{id}] hook 的 reason 抄进 turn/end"
                );
                assert_eq!(
                    recorded.to_json().as_object().map(|object| object.len()),
                    Some(2),
                    "[{id}] 只抄 kind + reason（不带运行期字段）"
                );
            } else {
                assert!(
                    recorded.fields().is_empty(),
                    "[{id}] 只抄 kind: {:?}",
                    recorded.fields()
                );
            }

            // 队列内容：clear 过的空；keep_inbox 的仍留着（认领归还回 next-turn 头，按序）
            if keep_inbox {
                assert_eq!(
                    ids(&fx.inbox.next_turn()),
                    vec!["m2", "m1", "q2"],
                    "[{id}] keep_inbox: 认领还回 next-turn 头 + 排队的留着"
                );
                assert_eq!(
                    ids(&fx.inbox.next_step()),
                    vec!["q1"],
                    "[{id}] next-step 留着"
                );
            } else {
                assert!(
                    fx.inbox.next_turn().is_empty() && fx.inbox.next_step().is_empty(),
                    "[{id}] clear 过：归还被丢弃，队列空"
                );
            }
            // 没 set 过 latch（cancel 期间没来新的唤醒输入）⇒ 收敛后不再起 driver
            assert_eq!(spawner.submissions(), 1, "[{id}] 不重放");
            assert_eq!(
                fx.control.phase(),
                Phase::Idle { last_turn: 1 },
                "[{id}] 收敛"
            );
        }
    }

    // 空闲 cancel = 清队列 + 不装备令牌（相位仍 idle、不发 status）；之后 followup 照常起 turn
    let fx = fixture("s-b12-idle", Port::Manual);
    let spawner = spawner_of(&fx);
    fx.agent
        .send(user("m1", "one"), InboxTarget::NextTurn, false);
    assert_eq!(ids(&fx.inbox.next_turn()), vec!["m1"]);
    let idle_start = fx.session.own_events().len();
    fx.agent.cancel(AgentCancelCause::User, false);
    assert!(fx.inbox.next_turn().is_empty(), "空闲 cancel 清队列");
    assert_eq!(
        fx.control.phase(),
        Phase::Idle { last_turn: 0 },
        "空闲 cancel 不装备令牌（相位不变）"
    );
    assert!(
        fx.control.activity_token().is_none(),
        "空闲时没有活动令牌可取消"
    );
    assert_eq!(
        splices_since(&fx.session, idle_start).len(),
        1,
        "清队列落一条 splice（带 outcome: canceled）"
    );
    assert_eq!(spawner.submissions(), 0, "空闲 cancel 不提交 driver");
    fx.agent.followup(user("m2", "two"));
    assert_eq!(
        spawner.submissions(),
        1,
        "空闲 cancel 之后 followup 照常起一个 turn"
    );
    assert_eq!(
        splices_since(&fx.session, idle_start).len(),
        2,
        "followup 落的是纯插入那条 splice"
    );
    assert!(spawner.drain());
    assert_eq!(turns(&fx.session), 1);
    assert_eq!(
        splices_since(&fx.session, idle_start).len(),
        3,
        "driver 认领 m2 再落一条（认领的 splice）"
    );
    assert_eq!(last_turn_end(&fx.session).kind(), "completed");

    // 取消原因的两份面（§5.4）：令牌上的 CancelReason 只服务 session.cancelled 文本
    assert!(matches!(
        dsh_core::agent_loop::cancel_reason_of(&AgentCancelCause::Disposed),
        dsh_core::cancel::CancelReason::Disposed
    ));
}

// ---- P106-B13：when_idle 等当前活动并跟着替换工作走 ----

#[test]
fn p106_b13_when_idle() {
    let fx = fixture("s-b13", Port::Manual);
    let spawner = spawner_of(&fx);

    // ① 无活时立刻完成（不发起执行）
    let mut idle = Box::pin(fx.control.when_idle());
    assert!(poll_once(&mut idle).is_some(), "无活时 when_idle 立刻完成");
    assert_eq!(spawner.submissions(), 0, "when_idle 不发起执行");

    // ② 两段活动：A 被取消 ⇒ 收敛后重放 B；when_idle 跟着替换工作走
    fx.agent.followup(user("m1", "one"));
    fx.agent.cancel(AgentCancelCause::User, true);
    fx.agent
        .send(user("m2", "two"), InboxTarget::NextTurn, true);
    assert_eq!(spawner.submissions(), 1, "活动 A 已在跑（重放等收敛）");

    let mut idle = Box::pin(fx.control.when_idle());
    assert!(poll_once(&mut idle).is_none(), "活动 A 还没收敛");

    assert!(spawner.poll_front(), "活动 A 收敛（已取消 ⇒ 不开 turn）");
    assert_eq!(spawner.submissions(), 2, "latch 重放：活动 B 已提交");
    assert!(
        poll_once(&mut idle).is_none(),
        "活动被替换成 B ⇒ 继续等新活动"
    );

    assert!(spawner.drain(), "活动 B 跑完");
    assert!(poll_once(&mut idle).is_some(), "两段活动都收敛后才完成");
    assert_eq!(spawner.submissions(), 2, "两段活动：恰两份 driver 任务");
    assert_eq!(turns(&fx.session), 2, "B 把 m1 / m2 各跑一个 turn");
    assert!(
        fx.inbox.next_turn().is_empty() && fx.inbox.next_step().is_empty(),
        "返回时队列已空"
    );
    assert_eq!(fx.control.phase(), Phase::Idle { last_turn: 2 });
    assert_eq!(fx.agent.status(), AgentStatus::Idle);
}

// ---- P106-B14：run_maintenance 只能从真空闲起；维护期 status 仍 idle；唤醒位延后 ----

#[test]
fn p106_b14_maintenance() {
    let fx = fixture("s-b14", Port::Manual);
    let spawner = spawner_of(&fx);
    let statuses: Rc<RefCell<Vec<AgentStatus>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let statuses = Rc::clone(&statuses);
        fx.registry
            .events()
            .on_status(&fx.root, move |event| {
                statuses.borrow_mut().push(event.status)
            })
            .expect("register on_status");
    }

    // 维护任务：挂在 gate 上（手控）
    let gate = Gate::new();
    let task_gate = Rc::clone(&gate);
    let maintenance: AgentMaintenance = Box::new(move |_token| {
        let gate = Rc::clone(&task_gate);
        Box::pin(async move {
            gate.wait().await;
            Ok(())
        })
    });
    let mut running = Box::pin(fx.control.run_maintenance(maintenance));
    assert!(poll_once(&mut running).is_none(), "维护任务挂起");

    // 维护期：相位三元的 maintenance、status 仍报 idle
    assert_eq!(fx.control.phase(), Phase::Maintenance { last_turn: 0 });
    assert_eq!(
        fx.agent.status(),
        AgentStatus::Idle,
        "维护期 status 仍报 idle"
    );

    // 维护期间的唤醒输入：排队 + 置 latch（不提交 driver、不发 status）
    fx.agent.followup(user("m1", "one"));
    assert_eq!(ids(&fx.inbox.next_turn()), vec!["m1"]);
    assert_eq!(spawner.submissions(), 0, "维护期不提交 driver（latch）");
    assert!(statuses.borrow().is_empty(), "维护期零 agent/status 事件");

    // 只能从真空闲起：维护期再起维护被拒，错误文本带 agent id
    let busy = block_on(fx.control.run_maintenance(Box::new(|_token| {
        Box::pin(async { Ok::<(), DshError>(()) })
    })))
    .expect_err("维护期不能再起维护任务");
    assert_eq!(busy.code(), ErrorCode::DataUnavailable);
    assert!(
        busy.message().contains("already has active work"),
        "错误文本: {}",
        busy.message()
    );

    // 任务结算 ⇒ 回 idle ⇒ 立刻提交 driver（latch 重放）；维护期本身没有伪 status 翻转
    gate.open();
    let outcome = poll_once(&mut running);
    assert!(matches!(outcome, Some(Ok(()))), "维护任务结算（回值保留）");
    assert_eq!(
        statuses.borrow().as_slice(),
        &[AgentStatus::Running],
        "维护期本身不发 status；结算时重放的 driver 立刻起活动 ⇒ 只有这一条 Running"
    );
    assert_eq!(
        spawner.submissions(),
        1,
        "维护结算后立刻提交 driver（latch 重放）"
    );
    assert!(spawner.drain(), "重放的 driver 跑完");
    assert_eq!(
        statuses.borrow().as_slice(),
        &[AgentStatus::Running, AgentStatus::Idle],
        "一次 turn 起止恰两条 agent/status（I11）"
    );
    assert!(fx.inbox.next_turn().is_empty(), "维护结算后接上排队的活");
    assert_eq!(fx.control.phase(), Phase::Idle { last_turn: 1 });

    // 维护任务的错误原样保留（run_maintenance 把任务回值 / 错误照传）
    let error_fx = fixture("s-b14-error", Port::Manual);
    let err = block_on(error_fx.control.run_maintenance(Box::new(|_token| {
        Box::pin(async {
            Err::<(), DshError>(DshError::new(
                ErrorCode::DataUnavailable,
                "maintenance job failed",
            ))
        })
    })))
    .expect_err("维护任务的错误原样上抛");
    assert_eq!(err.message(), "maintenance job failed");
    assert_eq!(error_fx.control.phase(), Phase::Idle { last_turn: 0 });
}

// ---- P106-B15：inbox splice 归一化 + 三个 live 通知 ----

#[test]
fn p106_b15_inbox_splice() {
    let fx = fixture("s-b15", Port::Absent);
    let inbox = &fx.inbox;
    let session = &fx.session;

    // 三个 live 通知的监听者（走 T1 的 AgentEventChain）
    let notifications: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    for (kind, label) in [
        (InboxEvent::Inserted, "inserted"),
        (InboxEvent::Claimed, "claimed"),
        (InboxEvent::Discarded, "discarded"),
    ] {
        let notifications = Rc::clone(&notifications);
        fx.registry
            .events()
            .on_inbox(&fx.root, kind, move |event| {
                let turn = match event.turn {
                    Some(turn) => turn.to_string(),
                    None => "-".to_string(),
                };
                notifications
                    .borrow_mut()
                    .push(format!("{label}:{}:{turn}", event.message.id));
            })
            .expect("register on_inbox");
    }

    let log_start = session.own_events().len();

    // ① append：next-turn 尾（start = len）
    assert!(inbox.append(user("m1", "one")));
    // ② prepend：next-turn 头（start = 0）
    assert!(inbox.prepend(user("m0", "zero")));
    // ③ splice：负 start 从尾数（next-turn 是 [m0, m1] ⇒ start = 1），删 1 插 1
    let removed = inbox.splice(InboxTarget::NextTurn, -1, 1, vec![user("m9", "nine")]);
    assert_eq!(ids(&removed), vec!["m1"], "splice 回被删的那批（按序）");
    assert_eq!(ids(&inbox.next_turn()), vec!["m0", "m9"]);
    // ④ replace：按 id 换掉 m0（在第 0 位）
    assert!(inbox.replace(&mid("m0"), user("m2", "two")));
    assert_eq!(ids(&inbox.next_turn()), vec!["m2", "m9"]);
    // ⑤ 没有可做的不落日志、不发通知：删 0 插 0 / remove 找不到
    assert!(inbox
        .splice(InboxTarget::NextStep, 0, 0, Vec::new())
        .is_empty());
    assert!(!inbox.remove(&mid("nope")));
    assert!(!inbox.replace(&mid("nope"), user("x", "x")));
    assert_eq!(
        splices_since(session, log_start).len(),
        4,
        "空操作 / 找不到都不落日志"
    );
    // ⑥ next-step 上的 splice（绝对起点 0）
    assert!(inbox
        .splice(InboxTarget::NextStep, 0, 0, vec![user("s1", "s1")])
        .is_empty());
    assert_eq!(ids(&inbox.next_step()), vec!["s1"]);
    // ⑦ clear：先 next-step 再 next-turn，删除带 outcome canceled
    let clear_start = session.own_events().len();
    inbox.clear();
    let cleared = splices_since(session, clear_start);
    assert_eq!(
        cleared
            .iter()
            .map(|splice| splice["target"].clone())
            .collect::<Vec<_>>(),
        vec![json!("next-step"), json!("next-turn")],
        "clear 先清 next-step 再清 next-turn"
    );
    assert_eq!(cleared[0]["removedCount"], json!(1));
    assert_eq!(cleared[1]["removedCount"], json!(2));
    for splice in &cleared {
        assert_eq!(splice["outcome"], json!("canceled"), "丢弃删除带 outcome");
        assert_eq!(splice["start"], json!(0));
        assert_eq!(splice["inserted"], json!([]));
    }
    assert!(inbox.next_turn().is_empty() && inbox.next_step().is_empty());
    // ⑧ claim：先清 next-step 全部、再取 next-turn 一条；删除**不带** outcome
    assert!(inbox
        .splice(InboxTarget::NextStep, 0, 0, vec![user("n1", "n1")])
        .is_empty());
    assert!(inbox
        .splice(InboxTarget::NextTurn, 0, 0, vec![user("t1", "t1")])
        .is_empty());
    let claim_start = session.own_events().len();
    let claimed = inbox.claim(InboxTarget::NextTurn, 7);
    assert_eq!(
        ids(&claimed),
        vec!["n1", "t1"],
        "先 next-step 后 next-turn 一条"
    );
    let claims = splices_since(session, claim_start);
    assert_eq!(
        claims.len(),
        2,
        "claim 两条 splice（next-step / next-turn）"
    );
    assert_eq!(claims[0]["target"], json!("next-step"));
    assert_eq!(claims[1]["target"], json!("next-turn"));
    for splice in &claims {
        assert!(
            splice.get("outcome").is_none(),
            "认领的删除不带 outcome: {splice}"
        );
        assert_eq!(splice["removedCount"], json!(1));
    }
    // ⑨ 重复 MessageId（两队列合计）被拒：不落日志、不发通知
    let dup_start = session.own_events().len();
    assert!(inbox
        .splice(InboxTarget::NextTurn, 0, 0, vec![user("dup", "dup")])
        .is_empty());
    let before = session.own_events().len();
    assert!(
        !inbox.append(user("dup", "again")),
        "重复 id 的 append 被拒（回 false）"
    );
    assert!(
        !inbox.prepend(user("dup", "again")),
        "重复 id 的 prepend 被拒"
    );
    assert!(
        inbox
            .splice(InboxTarget::NextTurn, 0, 0, vec![user("dup", "again")])
            .is_empty(),
        "重复 id 的 splice 被拒"
    );
    assert_eq!(session.own_events().len(), before, "被拒的变更不落日志");
    assert_eq!(ids(&inbox.next_turn()), vec!["dup"], "队列不变");
    assert_eq!(
        splices_since(session, dup_start).len(),
        1,
        "只有第一条 dup 落了"
    );

    // 通知序列：插入按 inserted、丢弃按 discarded、认领按 claimed（带 turn），且每个变更恰一轮
    let log = notifications.borrow().clone();
    assert_eq!(
        log,
        vec![
            "inserted:m1:-",
            "inserted:m0:-",
            "discarded:m1:-",
            "inserted:m9:-",
            "discarded:m0:-",
            "inserted:m2:-",
            "inserted:s1:-",
            "discarded:s1:-",
            "discarded:m2:-",
            "discarded:m9:-",
            "inserted:n1:-",
            "inserted:t1:-",
            "claimed:n1:7",
            "claimed:t1:7",
            "inserted:dup:-",
        ],
        "三个 live 通知（插入 / 认领 / 丢弃）按序各起"
    );

    // 每条 splice 的落盘形状：字段名照 e018ed8（removedCount / outcome / inserted），0 时缺省
    let all = splices_since(session, log_start);
    for splice in &all {
        assert!(splice.get("target").is_some());
        assert!(splice.get("start").and_then(JsonValue::as_u64).is_some());
        assert!(splice
            .get("inserted")
            .and_then(JsonValue::as_array)
            .is_some());
        if let Some(count) = splice.get("removedCount") {
            assert!(
                count.as_u64().is_some_and(|count| count > 0),
                "removedCount 只在 >0 时出现"
            );
        }
        if let Some(outcome) = splice.get("outcome") {
            assert_eq!(outcome, &json!("canceled"), "outcome 只有 canceled");
        }
        assert!(splice.get("removed").is_none() && splice.get("deleteCount").is_none());
    }
}

// ---- P106-B16：inbox 投影 fold 的四个分支 + wire 视图 ----

#[test]
fn p106_b16_inbox_fold() {
    let fx = fixture("s-b16", Port::Absent);
    let inbox = &fx.inbox;

    // ① splice 的两义（认领 / 丢弃）
    assert!(inbox.append(user("m1", "one")));
    assert!(inbox.append(user("m2", "two")));
    assert_eq!(ids(&inbox.next_turn()), vec!["m1", "m2"]);
    assert!(inbox_state(&fx).claim.pending.is_empty(), "还没认领");

    let claimed = inbox.claim(InboxTarget::NextTurn, 1);
    assert_eq!(ids(&claimed), vec!["m1"]);
    let state = inbox_state(&fx);
    assert_eq!(
        ids(&state.claim.pending),
        vec!["m1"],
        "没有 outcome 的删除 = 认领（进 pending）"
    );
    assert_eq!(ids(&state.queues.next_turn), vec!["m2"], "队列剩下 m2");
    assert!(state.claim.interrupted.is_empty());

    // 归还（splice 插入 next-turn 头）不动 claim.pending；随后丢弃删除按 id 划掉它
    inbox.return_claims();
    let state = inbox_state(&fx);
    assert_eq!(ids(&state.queues.next_turn), vec!["m1", "m2"]);
    assert_eq!(
        ids(&state.claim.pending),
        vec!["m1"],
        "归还不清 pending（等 step/start 或 turn/end）"
    );
    assert!(inbox.remove(&mid("m1")));
    let state = inbox_state(&fx);
    assert!(
        state.claim.pending.is_empty(),
        "outcome: canceled 的删除从 pending 里按 id 划掉"
    );
    assert_eq!(ids(&state.queues.next_turn), vec!["m2"]);

    // 丢弃删除时 inserted 里的 id 不算被丢（换身份继续排队）
    assert!(
        inbox
            .splice(InboxTarget::NextTurn, 0, 1, vec![user("m3", "three")])
            .len()
            == 1
    );
    let claimed = inbox.claim(InboxTarget::NextTurn, 2);
    assert_eq!(ids(&claimed), vec!["m3"]);
    assert_eq!(ids(&inbox_state(&fx).claim.pending), vec!["m3"]);
    inbox.return_claims();
    assert!(inbox.replace(&mid("m3"), user("m3", "three-again")));
    let state = inbox_state(&fx);
    assert_eq!(
        ids(&state.claim.pending),
        vec!["m3"],
        "同 id 换掉不算丢弃（inserted 里的 id 不算被丢）"
    );
    assert_eq!(ids(&state.queues.next_turn), vec!["m3"]);

    // ② step/start 清 claim.pending（非空才动：空的照旧）
    let step_event = core_event(
        10,
        CoreEvent::StepStart(StepStartEvent {
            turn: 2,
            step: 1,
            extra: Default::default(),
        }),
    );
    let before = inbox_state(&fx);
    let after = apply_inbox(&before, &step_event).expect("fold step/start");
    assert!(
        after.claim.pending.is_empty(),
        "step/start 清 claim.pending"
    );
    assert_eq!(after.queues, before.queues, "step/start 不动队列");
    let empty = InboxState::initial();
    assert_eq!(
        apply_inbox(&empty, &step_event).expect("fold step/start on empty"),
        empty,
        "pending 空时 step/start 原样回"
    );
    append_core(
        &fx.session,
        CoreEvent::StepStart(StepStartEvent {
            turn: 2,
            step: 1,
            extra: Default::default(),
        }),
    );
    assert!(
        inbox_state(&fx).claim.pending.is_empty(),
        "step/start 之后 pending 空"
    );

    // ③ turn/end 结算 claim（上游 e018ed8 的覆盖口径：interrupted 用 pending 覆盖 / 非 interrupted 清空）
    let mut with_pending = InboxState::initial();
    with_pending.claim.pending = vec![user("p1", "p1")];
    with_pending.queues.next_turn = vec![user("q1", "q1")];
    let reason =
        |kind: &str| TurnEndReason::new(kind, serde_json::Map::new()).expect("turn end reason");
    let turn_end = |seq: u64, kind: &str| {
        core_event(
            seq,
            CoreEvent::TurnEnd(TurnEndEvent {
                turn: 1,
                reason: reason(kind),
                extra: Default::default(),
            }),
        )
    };
    let interrupted_state = apply_inbox(&with_pending, &turn_end(11, "interrupted"))
        .expect("fold turn/end interrupted");
    assert!(interrupted_state.claim.pending.is_empty());
    assert_eq!(
        ids(&interrupted_state.claim.interrupted),
        vec!["p1"],
        "interrupted 的 turn/end 把 pending 移进 interrupted"
    );
    let completed_state =
        apply_inbox(&with_pending, &turn_end(12, "completed")).expect("fold turn/end completed");
    assert!(completed_state.claim.pending.is_empty());
    assert!(
        completed_state.claim.interrupted.is_empty(),
        "非 interrupted 的 turn/end 不把 pending 移进 interrupted"
    );
    // 非 interrupted 的 turn/end **清空**已经记着的 interrupted（上游 `inbox.ts:109-111` 的覆盖口径：
    // `interrupted = kind === "interrupted" ? pending : []`）；`pending` 空但 `interrupted` 非空时也照清
    // （早返回条件是两个 claim 都空）。
    let mut with_interrupted = InboxState::initial();
    with_interrupted.claim.interrupted = vec![user("i1", "i1")];
    with_interrupted.claim.pending = vec![user("p2", "p2")];
    let settled =
        apply_inbox(&with_interrupted, &turn_end(13, "completed")).expect("fold turn/end");
    assert!(
        settled.claim.pending.is_empty(),
        "非 interrupted 的 turn/end 清 pending"
    );
    assert!(
        settled.claim.interrupted.is_empty(),
        "非 interrupted 的 turn/end 清空 interrupted"
    );
    let mut only_interrupted = InboxState::initial();
    only_interrupted.claim.interrupted = vec![user("i1", "i1")];
    let settled =
        apply_inbox(&only_interrupted, &turn_end(17, "completed")).expect("fold turn/end");
    assert!(
        settled.claim.interrupted.is_empty(),
        "pending 空但 interrupted 非空时，非 interrupted 的 turn/end 照样清掉它（早返回只看两个 claim 都空）"
    );
    assert_eq!(settled, InboxState::initial(), "清完之后就是初始状态");
    // interrupted 是**覆盖**不是追加：第二次 interrupted 的 pending 覆盖第一批
    let first =
        apply_inbox(&with_pending, &turn_end(15, "interrupted")).expect("fold 1st interrupted");
    assert_eq!(ids(&first.claim.interrupted), vec!["p1"]);
    let mut second_input = first.clone();
    second_input.claim.pending = vec![user("p2", "p2")];
    let second =
        apply_inbox(&second_input, &turn_end(16, "interrupted")).expect("fold 2nd interrupted");
    assert!(second.claim.pending.is_empty());
    assert_eq!(
        ids(&second.claim.interrupted),
        vec!["p2"],
        "第二次 interrupted 的 pending 覆盖第一次（覆盖，不追加）"
    );
    assert_eq!(
        apply_inbox(&empty, &turn_end(14, "completed")).expect("fold turn/end on empty"),
        empty
    );
    // 真日志里也走一遍：claim → turn/end{interrupted}
    let fx2 = fixture("s-b16-interrupted", Port::Absent);
    assert!(fx2.inbox.append(user("p1", "p1")));
    let claimed = fx2.inbox.claim(InboxTarget::NextTurn, 1);
    assert_eq!(ids(&claimed), vec!["p1"]);
    append_core(
        &fx2.session,
        CoreEvent::TurnEnd(TurnEndEvent {
            turn: 1,
            reason: reason("interrupted"),
            extra: Default::default(),
        }),
    );
    let state = inbox_state(&fx2);
    assert!(state.claim.pending.is_empty());
    assert_eq!(
        ids(&state.claim.interrupted),
        vec!["p1"],
        "投影句柄读到 interrupted"
    );

    // ④ session/end-seed{inherited:true} 清两个 claim（fork 不继承父 turn 的未开步认领）
    let mut with_claims = InboxState::initial();
    with_claims.claim.pending = vec![user("p1", "p1")];
    with_claims.claim.interrupted = vec![user("i1", "i1")];
    with_claims.queues.next_turn = vec![user("q1", "q1")];
    let end_seed = |seq: u64, inherited: Option<bool>| {
        core_event(
            seq,
            CoreEvent::SessionEndSeed(SessionEndSeedEvent {
                inherited,
                extra: Default::default(),
            }),
        )
    };
    let forked = apply_inbox(&with_claims, &end_seed(15, Some(true))).expect("fold end-seed");
    assert!(forked.claim.pending.is_empty() && forked.claim.interrupted.is_empty());
    assert_eq!(
        ids(&forked.queues.next_turn),
        vec!["q1"],
        "fork 继承队列但不继承 claim"
    );
    let not_inherited = apply_inbox(&with_claims, &end_seed(16, None)).expect("fold end-seed");
    assert_eq!(
        not_inherited.claim.pending.len() + not_inherited.claim.interrupted.len(),
        2,
        "inherited 不为 true 时两个 claim 不动"
    );
    append_core(
        &fx2.session,
        CoreEvent::SessionEndSeed(SessionEndSeedEvent {
            inherited: Some(true),
            extra: Default::default(),
        }),
    );
    let state = inbox_state(&fx2);
    assert!(
        state.claim.interrupted.is_empty(),
        "end-seed inherited:true 清两个 claim"
    );

    // ⑤ wire 视图只给两个队列（claim 不进 wire）
    let state = inbox_state(&fx);
    let wire = inbox_wire_view(&state).to_json();
    let mut keys: Vec<&String> = wire.as_object().expect("wire object").keys().collect();
    keys.sort();
    assert_eq!(
        keys,
        vec!["next-step", "next-turn"],
        "wire 只给 queues: {wire}"
    );
    assert!(wire.get("claim").is_none(), "wire 不带 claim");
    let definition = inbox_projection();
    assert_eq!(definition.key(), INBOX_PROJECTION_KEY);
    assert_eq!(definition.state_version, Some(INBOX_STATE_VERSION));
    assert_eq!(INBOX_PROJECTION_KEY, "inbox");
    assert_eq!(INBOX_STATE_VERSION, 3);
    assert_eq!(
        definition.wire.as_ref().and_then(|wire| wire.get("view")),
        Some(&json!("queues")),
        "注册元数据的 wire 也只声明 queues"
    );

    // ⑥ 整份日志的 fold 与投影读出来的是同一份（fold_inbox 对拍）
    assert_eq!(fold_inbox(&fx.session.own_events()).expect("fold"), state);
    assert_eq!(
        InboxState::initial(),
        InboxState {
            queues: Default::default(),
            claim: Default::default()
        }
    );
}

// ---- P106-B17：认领归还与恢复（认领 → 归还 → 再认领；resume 恢复；clear 后不归还） ----

#[test]
fn p106_b17_claim_return() {
    let fx = fixture("s-b17", Port::Absent);
    let inbox = &fx.inbox;

    // ① 认领 → 归还 → 再认领（同一条消息）
    assert!(inbox.append(user("m1", "one")));
    let claimed = inbox.claim(InboxTarget::NextTurn, 1);
    assert_eq!(ids(&claimed), vec!["m1"], "认领一条 next-turn");
    assert!(inbox.next_turn().is_empty(), "认领后队列空");
    assert_eq!(ids(&inbox_state(&fx).claim.pending), vec!["m1"]);

    let return_start = fx.session.own_events().len();
    inbox.return_claims();
    assert_eq!(
        ids(&inbox.next_turn()),
        vec!["m1"],
        "turn 在 step/start 之前结束 ⇒ 认领还回 next-turn 头"
    );
    let returned = splices_since(&fx.session, return_start);
    assert_eq!(returned.len(), 1, "归还恰一条 splice");
    assert_eq!(returned[0]["target"], json!("next-turn"));
    assert_eq!(returned[0]["start"], json!(0), "插到 next-turn 头");
    assert!(returned[0].get("removedCount").is_none(), "归还是纯插入");
    assert_eq!(returned[0]["inserted"][0]["id"], json!("m1"));

    // 同一条消息再被认领（认领事件带新 turn）
    let again = inbox.claim(InboxTarget::NextTurn, 2);
    assert_eq!(ids(&again), vec!["m1"], "归还后同一条消息再被认领");
    // 归还跳过已在队列里的 id（不重复插入 —— I6）
    let fx_skip = fixture("s-b17-skip", Port::Absent);
    assert!(fx_skip.inbox.append(user("m1", "one")));
    let claimed = fx_skip.inbox.claim(InboxTarget::NextTurn, 1);
    assert_eq!(ids(&claimed), vec!["m1"]);
    // 认领还挂在 pending 上时，同一条消息又排回队列
    assert!(fx_skip.inbox.append(user("m1", "one")));
    assert_eq!(ids(&fx_skip.inbox.next_turn()), vec!["m1"]);
    let skip_start = fx_skip.session.own_events().len();
    fx_skip.inbox.return_claims();
    assert_eq!(
        ids(&fx_skip.inbox.next_turn()),
        vec!["m1"],
        "已在队列里的 id 不重复插入"
    );
    assert!(
        splices_since(&fx_skip.session, skip_start).is_empty(),
        "没有新插入就不落日志"
    );

    // ② step/start 之后（pending 已清）不归还
    let fx2 = fixture("s-b17-step", Port::Absent);
    assert!(fx2.inbox.append(user("m1", "one")));
    let claimed = fx2.inbox.claim(InboxTarget::NextTurn, 1);
    assert_eq!(ids(&claimed), vec!["m1"]);
    append_core(
        &fx2.session,
        CoreEvent::StepStart(StepStartEvent {
            turn: 1,
            step: 1,
            extra: Default::default(),
        }),
    );
    let view = fx2.session.readonly_view();
    let settled = fx2.projection.state_of(view.as_ref()).expect("state");
    assert!(
        settled.claim.pending.is_empty(),
        "step/start 之后 pending 已清"
    );
    let step_start = fx2.session.own_events().len();
    fx2.inbox.return_claims();
    assert!(
        fx2.inbox.next_turn().is_empty(),
        "step/start 之后 claim 已结算 ⇒ 不归还"
    );
    assert!(
        splices_since(&fx2.session, step_start).is_empty(),
        "不归还 ⇒ 不落日志"
    );

    // ③ clear 之后不归还（claim 已被丢弃）
    let fx3 = fixture("s-b17-clear", Port::Absent);
    assert!(fx3.inbox.append(user("m1", "one")));
    let claimed = fx3.inbox.claim(InboxTarget::NextTurn, 1);
    assert_eq!(ids(&claimed), vec!["m1"]);
    fx3.inbox.clear();
    let clear_start = fx3.session.own_events().len();
    fx3.inbox.return_claims();
    assert!(
        fx3.inbox.next_turn().is_empty(),
        "clear 丢过这批认领 ⇒ 不归还"
    );
    assert!(
        splices_since(&fx3.session, clear_start).is_empty(),
        "clear 之后归还不动日志"
    );

    // ④ resume 恢复：turn/end{interrupted} 留下的 claim 由 restore_interrupted 还回头
    let fx4 = fixture("s-b17-resume", Port::Absent);
    assert!(fx4.inbox.append(user("m1", "one")));
    let claimed = fx4.inbox.claim(InboxTarget::NextTurn, 1);
    assert_eq!(ids(&claimed), vec!["m1"]);
    append_core(
        &fx4.session,
        CoreEvent::TurnEnd(TurnEndEvent {
            turn: 1,
            reason: TurnEndReason::new("interrupted", serde_json::Map::new())
                .expect("interrupted reason"),
            extra: Default::default(),
        }),
    );
    let state = inbox_state(&fx4);
    assert!(state.claim.pending.is_empty());
    assert_eq!(ids(&state.claim.interrupted), vec!["m1"]);
    let restore_start = fx4.session.own_events().len();
    fx4.inbox.restore_interrupted();
    assert_eq!(
        ids(&fx4.inbox.next_turn()),
        vec!["m1"],
        "恢复上次中断留下的 claim（resume 时在 agent/created 之前）"
    );
    assert_eq!(
        splices_since(&fx4.session, restore_start).len(),
        1,
        "恢复恰一条 splice"
    );
    // 完成的 turn 之后没有可恢复的（空操作）
    let fx5 = fixture("s-b17-completed", Port::Absent);
    assert!(fx5.inbox.append(user("m1", "one")));
    let claimed = fx5.inbox.claim(InboxTarget::NextTurn, 1);
    assert_eq!(ids(&claimed), vec!["m1"]);
    append_core(
        &fx5.session,
        CoreEvent::TurnEnd(TurnEndEvent {
            turn: 1,
            reason: TurnEndReason::completed(),
            extra: Default::default(),
        }),
    );
    let done_start = fx5.session.own_events().len();
    fx5.inbox.restore_interrupted();
    assert!(
        fx5.inbox.next_turn().is_empty(),
        "completed 的 turn 什么都不留"
    );
    assert!(splices_since(&fx5.session, done_start).is_empty());
}

// ---- P106-B32：唤醒即驱动（对标 wakeDriver；真 driver 复用 LoopControl、由 T3 再断言） ----

#[test]
fn p106_b32_wake_drives() {
    // ① followup / steer / wake 落到队列后 driver 立刻被提交（不等它跑，提交计数就 ≥ 1）
    let fx = fixture("s-b32-a", Port::Manual);
    let spawner = spawner_of(&fx);
    assert_eq!(spawner.submissions(), 0);
    fx.agent.followup(user("m1", "one"));
    assert!(
        spawner.submissions() >= 1,
        "followup 落 splice 之后立刻提交 driver（不等它跑）"
    );
    assert_eq!(spawner.queued(), 1, "一份 driver 任务在队里");
    assert_eq!(fx.control.phase(), Phase::Running { turn: 0, step: 0 });

    // ② when_idle() 只等收敛（不自己起驱动）
    let mut idle = Box::pin(fx.control.when_idle());
    assert!(poll_once(&mut idle).is_none(), "活动还在跑");
    assert!(poll_once(&mut idle).is_none());
    assert_eq!(spawner.submissions(), 1, "when_idle 不发起执行");
    assert!(spawner.drain(), "推进 driver");
    assert!(poll_once(&mut idle).is_some(), "收敛后 when_idle 完成");
    assert_eq!(spawner.submissions(), 1, "整个等待期间没有再提交");
    assert!(fx.inbox.next_turn().is_empty(), "返回时队列已空（I15）");
    assert_eq!(fx.control.phase(), Phase::Idle { last_turn: 1 });

    // wake()：队列有活才起驱动；已收敛的 agent 上重复 wake 是空操作
    fx.agent.wake();
    assert_eq!(spawner.submissions(), 1, "队列空 ⇒ wake 是空操作");
    fx.agent
        .send(user("m2", "two"), InboxTarget::NextTurn, false);
    fx.agent.wake();
    assert_eq!(spawner.submissions(), 2, "队列有活 ⇒ wake 起驱动");
    assert!(spawner.drain());
    assert!(fx.inbox.next_turn().is_empty());

    // ③ 维护期的唤醒位：收敛后重放
    let fx = fixture("s-b32-maint", Port::Manual);
    let spawner = spawner_of(&fx);
    let gate = Gate::new();
    let task_gate = Rc::clone(&gate);
    let maintenance: AgentMaintenance = Box::new(move |_token| {
        let gate = Rc::clone(&task_gate);
        Box::pin(async move {
            gate.wait().await;
            Ok(())
        })
    });
    let mut running = Box::pin(fx.control.run_maintenance(maintenance));
    assert!(poll_once(&mut running).is_none());
    fx.agent.steer(user("m2", "two"));
    assert_eq!(ids(&fx.inbox.next_step()), vec!["m2"]);
    assert_eq!(spawner.submissions(), 0, "维护期只置唤醒位（latch）");
    gate.open();
    assert!(poll_once(&mut running).is_some(), "维护任务结算");
    assert_eq!(spawner.submissions(), 1, "维护结算后重放唤醒位");
    assert!(spawner.drain());
    assert!(fx.inbox.next_step().is_empty() && fx.inbox.next_turn().is_empty());
    assert_eq!(
        turns(&fx.session),
        1,
        "重放的 driver 认领了队列里的 steer 输入"
    );

    // ④ 已取消活动的唤醒位：收敛后重放
    let fx = fixture("s-b32-abort", Port::Manual);
    let spawner = spawner_of(&fx);
    fx.agent.followup(user("m1", "one"));
    fx.agent.cancel(AgentCancelCause::User, true);
    fx.agent.steer(user("m2", "two"));
    assert_eq!(ids(&fx.inbox.next_turn()), vec!["m1", "m2"]);
    assert_eq!(spawner.submissions(), 1);
    assert!(spawner.poll_front(), "活动 A 收敛（已取消 ⇒ 不开 turn）");
    assert_eq!(spawner.submissions(), 2, "收敛后重放唤醒位");
    assert!(spawner.drain());
    assert!(fx.inbox.next_turn().is_empty());
    assert_eq!(turns(&fx.session), 2);

    // ⑤ disposed 的取消不重放（拆解不接新工作）
    let fx = fixture("s-b32-disposed", Port::Manual);
    let spawner = spawner_of(&fx);
    fx.agent.followup(user("m1", "one"));
    fx.agent.cancel(AgentCancelCause::Disposed, true);
    fx.agent.followup(user("m2", "two"));
    assert_eq!(
        ids(&fx.inbox.next_turn()),
        vec!["m1", "m2"],
        "唤醒输入归 next-turn"
    );
    assert!(spawner.drain(), "活动 A 收敛（已取消 ⇒ 不开 turn）");
    assert_eq!(spawner.submissions(), 1, "disposed 的取消不重放");
    assert_eq!(spawner.queued(), 0, "没有新的 driver 任务");
    assert_eq!(fx.control.phase(), Phase::Idle { last_turn: 0 });
    assert_eq!(
        ids(&fx.inbox.next_turn()),
        vec!["m1", "m2"],
        "队列留着不跑（拆解不接新工作）"
    );
    assert_eq!(turns(&fx.session), 0, "拆解后没有新 turn");

    // ⑥ 生命周期结束（end_lifetime）= 关起驱动的门 + cancel(disposed, keep_inbox=false)：
    //   在跑的活动被取消并**收敛**（不是挂死），之后不再起驱动、也不 latch。
    let gate = Gate::new();
    let lifetime = fixture_with_gate("s-b32-lifetime", Port::Manual, Some(Rc::clone(&gate)));
    let lifetime_spawner = spawner_of(&lifetime);
    lifetime.agent.followup(user("m1", "one"));
    lifetime.agent.inject(user("m2", "two"));
    assert!(!lifetime_spawner.poll_front(), "活动挂起在 turn 中间");
    lifetime.agent.inject(user("q1", "q1"));
    lifetime.control.end_lifetime();
    assert!(lifetime.control.is_lifetime_ended());
    assert_eq!(
        lifetime
            .control
            .activity_token()
            .map(|token| token.is_cancelled()),
        Some(true),
        "end_lifetime 取消在跑活动的令牌（disposed 原因）"
    );
    assert!(
        lifetime.inbox.next_turn().is_empty() && lifetime.inbox.next_step().is_empty(),
        "end_lifetime 走 cancel(disposed, keep_inbox=false) ⇒ 清两个队列"
    );
    let mut idle = Box::pin(lifetime.control.when_idle());
    assert!(poll_once(&mut idle).is_none(), "活动还没收敛");
    gate.open();
    assert!(
        lifetime_spawner.drain(),
        "已取消的活动收敛（写 aborted + disposed 的 turn/end）"
    );
    let reason = last_turn_end(&lifetime.session);
    assert_eq!(reason.kind(), "aborted");
    assert_eq!(
        reason.cancel_cause().map(|cause| cause.kind().to_string()),
        Some("disposed".to_string()),
        "turn/end 的 cause 是 disposed"
    );
    assert!(
        poll_once(&mut idle).is_some(),
        "end_lifetime 之后活动会收敛（不是挂死）"
    );
    assert_eq!(
        lifetime_spawner.submissions(),
        1,
        "end_lifetime 不重放、不再提交"
    );
    lifetime.agent.followup(user("m3", "three"));
    assert_eq!(lifetime_spawner.submissions(), 1, "生命周期结束后不再提交");
    assert_eq!(
        ids(&lifetime.inbox.next_turn()),
        vec!["m3"],
        "send 仍落队列，但不再驱动"
    );
    let mut idle = Box::pin(lifetime.control.when_idle());
    assert!(
        poll_once(&mut idle).is_some(),
        "没有 latch ⇒ when_idle 立刻完成（队列留着不跑）"
    );

    // ⑦ 端口缺席：when_idle() 兜底 inline（I15 唤醒位永不到丢）
    let fx = fixture("s-b32-absent", Port::Absent);
    fx.agent.followup(user("m1", "one"));
    assert_eq!(
        fx.control.phase(),
        Phase::Idle { last_turn: 0 },
        "没有执行器 ⇒ 没能起活动，唤醒位挂在 latch 上"
    );
    assert!(fx.control.has_pending());
    let mut idle = Box::pin(fx.control.when_idle());
    assert!(
        poll_once(&mut idle).is_some(),
        "端口缺席 ⇒ when_idle 兜底 inline 驱动一次"
    );
    assert!(fx.inbox.next_turn().is_empty(), "返回时队列已空（I15）");
    assert_eq!(turns(&fx.session), 1, "inline 驱动真的跑了那个 turn");
    assert_eq!(fx.control.phase(), Phase::Idle { last_turn: 1 });

    // ⑦b 空闲 latch 撞上维护任务：唤醒位转成维护期的 latch，结算后照样重放（I15 不丢）
    let fx = fixture("s-b32-latch-maint", Port::Absent);
    fx.agent.followup(user("m1", "one"));
    assert!(fx.control.has_pending(), "端口缺席 ⇒ 唤醒位挂在 latch 上");
    block_on(fx.control.run_maintenance(Box::new(|_token| {
        Box::pin(async { Ok::<(), DshError>(()) })
    })))
    .expect("维护任务结算");
    assert!(
        fx.control.has_pending(),
        "维护结算后队列还有活（重放的 wake_driver 撞上端口缺席 ⇒ 又挂回 latch）"
    );
    let mut idle = Box::pin(fx.control.when_idle());
    assert!(
        poll_once(&mut idle).is_some(),
        "维护没把唤醒位吃掉 ⇒ when_idle 仍能兜底 inline"
    );
    assert!(fx.inbox.next_turn().is_empty(), "队列跑空");
    assert_eq!(turns(&fx.session), 1);

    // ⑧ 提交被拒（执行器拒绝）：同样挂在 latch 上，when_idle() 兜底
    let fx = fixture("s-b32-reject", Port::Rejecting);
    let spawner = spawner_of(&fx);
    fx.agent.followup(user("m1", "one"));
    assert_eq!(spawner.submissions(), 1, "尝试提交一次");
    assert_eq!(spawner.rejected(), 1, "被执行器拒绝");
    assert_eq!(fx.control.phase(), Phase::Idle { last_turn: 0 });
    let mut idle = Box::pin(fx.control.when_idle());
    assert!(
        poll_once(&mut idle).is_some(),
        "提交失败 ⇒ when_idle 兜底 inline"
    );
    assert!(fx.inbox.next_turn().is_empty());
    assert_eq!(turns(&fx.session), 1);
}

// ---- 跨语言形状保底（§12.5 第 7 条；真样本留 P1-14） ----

#[test]
fn p106_t2_splice_wire_shape() {
    // ① 字段齐的 splice（e018ed8 的字段名：target / start / removedCount / inserted / outcome）
    let full = json!({
        "target": "next-turn",
        "start": 0,
        "removedCount": 1,
        "inserted": [message_json("m2", "two")],
        "outcome": "canceled"
    });
    let parsed = InboxSplice::from_json(SessionSeq::new(3), &full).expect("parse the full shape");
    assert_eq!(parsed.target, InboxTarget::NextTurn);
    assert_eq!(parsed.start, 0);
    assert_eq!(parsed.removed_count, Some(1));
    assert_eq!(parsed.removed(), 1);
    assert_eq!(ids(&parsed.inserted), vec!["m2"]);
    assert_eq!(parsed.outcome, Some(InboxOutcome::Canceled));
    assert_eq!(parsed.to_json(), full, "同一份 JSON 写回逐字相等");

    // ② removed_count 缺省（0 时缺省）
    let omitted = json!({
        "target": "next-step",
        "start": 1,
        "inserted": [message_json("s1", "steer")]
    });
    let parsed =
        InboxSplice::from_json(SessionSeq::new(4), &omitted).expect("parse the omitted shape");
    assert_eq!(parsed.target, InboxTarget::NextStep);
    assert_eq!(parsed.start, 1);
    assert_eq!(parsed.removed_count, None);
    assert_eq!(parsed.removed(), 0);
    assert_eq!(parsed.outcome, None);
    assert_eq!(parsed.to_json(), omitted, "removedCount 缺省写回仍缺省");

    // ③ outcome: canceled（纯丢弃、不插）
    let canceled = json!({
        "target": "next-turn",
        "start": 0,
        "removedCount": 2,
        "inserted": [],
        "outcome": "canceled"
    });
    let parsed =
        InboxSplice::from_json(SessionSeq::new(5), &canceled).expect("parse the canceled shape");
    assert_eq!(parsed.outcome, Some(InboxOutcome::Canceled));
    assert_eq!(parsed.removed(), 2);
    assert_eq!(parsed.to_json(), canceled);

    // ④ 三种形态逐条喂进 fold（一份手写的 TS 形状日志）
    let log = vec![
        splice_event(
            0,
            json!({
                "target": "next-turn",
                "start": 0,
                "inserted": [message_json("m1", "one"), message_json("m2", "two")]
            }),
        ),
        splice_event(
            1,
            json!({
                "target": "next-step",
                "start": 0,
                "inserted": [message_json("s1", "steer")]
            }),
        ),
        splice_event(
            2,
            json!({
                "target": "next-turn",
                "start": 0,
                "removedCount": 1,
                "inserted": [],
                "outcome": "canceled"
            }),
        ),
    ];
    let state = fold_inbox(&log).expect("fold the hand-written log");
    assert_eq!(ids(&state.queues.next_turn), vec!["m2"]);
    assert_eq!(ids(&state.queues.next_step), vec!["s1"]);
    assert!(
        state.claim.pending.is_empty(),
        "canceled 的删除是丢弃，不进 claim"
    );

    // ⑤ 非法坐标被拒：负 start / 越界 / 重复 id（同一条错误文本）
    let err = InboxSplice::from_json(
        SessionSeq::new(7),
        &json!({ "target": "next-turn", "start": -1, "inserted": [] }),
    )
    .expect_err("negative start is refused");
    assert_eq!(
        err.message(),
        "invalid persisted inbox splice at session seq 7",
        "负 start 的拒绝文本"
    );
    assert_eq!(err.code(), ErrorCode::EventEnvelope);

    let out_of_range = apply_inbox(
        &InboxState::initial(),
        &splice_event(
            8,
            json!({ "target": "next-turn", "start": 1, "inserted": [] }),
        ),
    )
    .expect_err("start beyond len is refused");
    assert_eq!(
        out_of_range.message(),
        "invalid persisted inbox splice at session seq 8"
    );
    let removed_out_of_range = apply_inbox(
        &state,
        &splice_event(
            9,
            json!({
                "target": "next-turn",
                "start": 0,
                "removedCount": 2,
                "inserted": [],
                "outcome": "canceled"
            }),
        ),
    )
    .expect_err("start + removed beyond len is refused");
    assert_eq!(
        removed_out_of_range.message(),
        "invalid persisted inbox splice at session seq 9"
    );

    // 重复 id（两队列合计）：next-turn 已有 m2 / next-step 已有 s1
    let duplicate = apply_inbox(
        &state,
        &splice_event(
            10,
            json!({
                "target": "next-turn",
                "start": 0,
                "inserted": [message_json("s1", "again")]
            }),
        ),
    )
    .expect_err("a duplicate MessageId is refused");
    assert_eq!(
        duplicate.message(),
        "invalid persisted inbox splice at session seq 10"
    );
    assert!(
        duplicate
            .context()
            .is_some_and(|cause| cause.message().contains("already pending")),
        "内层原因带 already pending"
    );

    // inserted 缺 id / outcome 不是 canceled / removedCount 负数 / 缺 start：都按非法拒
    for bad in [
        json!({ "target": "next-turn", "start": 0, "inserted": [{ "role": "user" }] }),
        json!({ "target": "next-turn", "start": 0, "inserted": [], "outcome": "claimed" }),
        json!({ "target": "next-turn", "start": 0, "inserted": [], "removedCount": -1 }),
        json!({ "target": "next-turn", "inserted": [] }),
    ] {
        let err = InboxSplice::from_json(SessionSeq::new(11), &bad)
            .expect_err(&format!("bad splice must be refused: {bad}"));
        assert_eq!(
            err.message(),
            "invalid persisted inbox splice at session seq 11"
        );
    }

    // 命令面归一化 vs 落盘严格读回是两套口径（§5.1）：负 start 在命令面是合法输入
    let normalized = InboxSplice::normalized(
        InboxTarget::NextTurn,
        3,
        -2,
        5,
        Vec::new(),
        Some(InboxOutcome::Canceled),
    )
    .expect("normalize");
    assert_eq!(normalized.start, 1, "负 start ⇒ max(len + start, 0)");
    assert_eq!(
        normalized.removed_count,
        Some(2),
        "delete_count 夹到 len - start"
    );
    let clamped =
        InboxSplice::normalized(InboxTarget::NextTurn, 2, 99, 1, vec![user("x", "x")], None)
            .expect("normalize");
    assert_eq!(clamped.start, 2, "正 start ⇒ min(start, len)");
    assert_eq!(clamped.removed_count, None, "len - start = 0 ⇒ 没有可删");
    assert_eq!(ids(&clamped.inserted), vec!["x"]);
    assert!(
        InboxSplice::normalized(InboxTarget::NextTurn, 2, 99, 1, Vec::new(), None).is_none(),
        "夹到 len 之后没有可删、也没插入 ⇒ 不落日志"
    );
    assert!(
        InboxSplice::normalized(InboxTarget::NextTurn, 0, 0, 0, Vec::new(), None).is_none(),
        "removed == 0 && inserted 空 ⇒ 不落日志"
    );
    assert!(
        InboxSplice::normalized(InboxTarget::NextTurn, 0, 0, 0, vec![user("x", "x")], None)
            .is_some(),
        "纯插入也是一次变更"
    );
}

/// 债-5（AC9 / E-23；§6.13）：`agentSpawner` **不进 inject**，提交 driver 时**现读** ——
/// 宿主在 loop 插件之后才 provide 的 spawner 也生效（后挂的端口接过「发起即跑」）。
#[test]
fn p106_t35_late_provided_spawner_takes_over() {
    let harness = loop_harness();
    let spawner = ManualSpawner::new();
    let port: Rc<dyn AgentSpawner> = Rc::clone(&spawner) as Rc<dyn AgentSpawner>;
    harness
        .root
        .provide(AGENT_SPAWNER, Rc::new(port))
        .expect("provide the spawner after the loop plugin is active");
    let agent = harness.create_agent("t35-late-spawner");
    harness.mock.script_text("ok");
    agent.followup(user_message("t35-ls-u1", "hello"));
    assert!(
        spawner.submissions() >= 1,
        "the driver was submitted to the spawner provided after the plugin loaded, got {}",
        spawner.submissions()
    );
    // 同文件惯例：`drain()` 在队首 `Pending` 时回 `false`（`Waker::noop()`）—— 回归成挂起时这条
    // `assert!` 直接红，`while !drain() {}` 会空转卡死。
    assert!(spawner.drain(), "后挂 spawner 里的 driver 跑完");
    block_on(agent.when_idle());
    assert_eq!(
        reason_kind(&harness.turn_end_reasons(&agent)[0]),
        "completed",
        "the turn completes under the late-provided spawner"
    );
}
