//! T2 的运行期测试辅助：store 骨架（`ctx.sessionData` + `ctx.sessions`）、事件输入构造、
//! 以及在**每次 append 之后自动调用**的 §8.2 五条断言（A1–A5）。
//!
//! - A1 [`assert_visible_subset_of_logged`]：可见面 ⊆ 已落日志（节点都在日志里、无重复、是表面类型；
//!   `derive_messages()` == 节点投影的拼接；节点是有序集合，与 seq 单调无关）；
//! - A2 [`assert_unlogged_candidate_never_visible`]：未落日志的候选不可见（表面 / 两代计数 / 派生逐项相等）；
//! - A3 [`assert_rejected_append_leaves_view_unchanged`]：被拒的 append 不改可见面（逐项相等）；
//! - A4 [`assert_log_only_events_not_visible`]：仅日志事件永不入可见面；空内容的表面节点在节点表但不出消息；
//! - A5 [`assert_replacement_hides_but_keeps_log`]：替换只遮挡可见面，不删日志。
//!
//! `append_and_check` / `append_batch_and_check` 在每次 append 之后**自动**跑 A1–A5（不靠人记得调）。

#![allow(dead_code)]

use std::future::Future;
use std::pin::{pin, Pin};
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::{Context, Fiber};
use dsh_core::error::{DshError, ErrorCode};
use dsh_core::scope::{create_scope, CreateScopeOptions, ScopeKey};
use dsh_core::session::{
    AssistantAttemptEvent, AssistantMessageEvent, ConstructionMode, CoreEvent,
    DeveloperMessageEvent, EventInput, EventPayload, RequestContextEvent, RequestHeaderEvent,
    RequestHeaderReason, SessionEvent, SessionHeader, SessionHeaderMeta, SessionId,
    SessionLogOffset, SessionMessageProjection, SessionSeq, StepEndEvent, StepStartEvent,
    SurfaceIntent, SystemMessageEvent, TurnEndEvent, TurnEndReason, TurnStartEvent,
};
use dsh_core::session_data::{SessionData, SessionDataPlugin, SessionDataService, SESSION_DATA};
use dsh_core::session_store::{
    on_session_created, on_session_disposed, on_session_event, on_session_flush, Entered, Session,
    SessionsPlugin, SessionsService, SESSIONS,
};
use dsh_core::values::{
    CallConfig, ContentBlock, EpochHeader, Message, MessageId, MessageRole, MessageSource,
    TextBlock, ToolCallId, ToolSchema,
};
use serde_json::{json, Value};

/// 每次 poll 都复 poll 到完成的最小驱动（与 core / timer 测试同一写法）。
pub fn block_on<F: Future>(future: F) -> F::Output {
    let waker = Waker::noop();
    let mut task = TaskContext::from_waker(waker);
    let mut future = pin!(future);
    for _ in 0..200_000 {
        if let Poll::Ready(value) = future.as_mut().poll(&mut task) {
            return value;
        }
    }
    panic!("future did not settle within 200000 polls");
}

/// poll 一次（判「还没完成」用）。
pub fn poll_once<F: Future>(future: &mut Pin<Box<F>>) -> Option<F::Output> {
    let waker = Waker::noop();
    let mut task = TaskContext::from_waker(waker);
    match future.as_mut().poll(&mut task) {
        Poll::Ready(value) => Some(value),
        Poll::Pending => None,
    }
}

/// 装好 `ctx.sessionData` 与 `ctx.sessions` 的测试骨架。
pub struct StoreHarness {
    /// 根上下文（或调用方给的上下文）。
    pub root: Context,
    /// `ctx.sessionData` 的内存 provider。
    pub data_service: Rc<SessionDataService>,
    /// `ctx.sessions`。
    pub sessions: Rc<SessionsService>,
    /// session-data 插件 fiber。
    pub data_fiber: Fiber,
    /// session-store 插件 fiber。
    pub sessions_fiber: Fiber,
}

/// 在给定 `root` 下装两个插件（先 session-data，再 session-store）。
pub fn setup_store_in(root: &Context) -> StoreHarness {
    let data_fiber = root
        .plugin(SessionDataPlugin, Value::Null)
        .expect("load session-data plugin");
    block_on(data_fiber.await_settled()).expect("session-data plugin active");
    let data_service = root.get(&SESSION_DATA).expect("sessionData service");
    let sessions_fiber = root
        .plugin(SessionsPlugin, Value::Null)
        .expect("load session-store plugin");
    block_on(sessions_fiber.await_settled()).expect("session-store plugin active");
    let sessions = root.get(&SESSIONS).expect("sessions service");
    StoreHarness {
        root: root.clone(),
        data_service,
        sessions,
        data_fiber,
        sessions_fiber,
    }
}

/// 用一个新的根上下文装骨架。
pub fn setup_store() -> StoreHarness {
    setup_store_in(&Context::root())
}

impl StoreHarness {
    /// `ctx.sessionData.create(id, None)`。
    pub fn create_data(&self, id: &str) -> Rc<dyn SessionData> {
        let session_id = SessionId::new(id).expect("session id");
        block_on(self.data_service.create(&session_id, None)).expect("create data")
    }

    /// `create → prepare(Create) → enter → announce` 全链路，返回会话与 detach 句柄。
    pub fn open_session(&self, id: &str) -> (Rc<Session>, Entered) {
        let data = self.create_data(id);
        let session = self
            .sessions
            .prepare(data, ConstructionMode::Create)
            .expect("prepare session");
        let entered = self.sessions.enter(session.clone()).expect("enter session");
        self.sessions.announce(&session).expect("announce session");
        (session, entered)
    }

    /// 用给定 header 与日志造一份 data（恢复 / 种子路径）。
    pub fn data_with_events(
        &self,
        id: &str,
        seeded: bool,
        events: Vec<Rc<SessionEvent>>,
        inherited_event_count: SessionLogOffset,
    ) -> Rc<dyn SessionData> {
        let mut meta = SessionHeaderMeta {
            created_at: Some(dsh_core::session::UnixMillis::new(1_766_534_400_000)),
            ..SessionHeaderMeta::default()
        };
        meta.is_seeded = seeded;
        if seeded {
            meta.parent_session = Some(SessionId::new("parent").expect("parent id"));
        }
        let header: SessionHeader =
            dsh_core::session::build_session_header(&SessionId::new(id).expect("id"), &meta)
                .expect("header");
        block_on(
            self.data_service
                .create_from_events(header, events, inherited_event_count),
        )
        .expect("create data from events")
    }
}

// ---- 消息 / 载荷构造 ----

/// 一个 `text` 块。
pub fn text_block(text: &str) -> ContentBlock {
    ContentBlock::Text(TextBlock {
        text: text.to_string(),
        extra: Default::default(),
    })
}

/// 一个 `tool-addition` 块。
pub fn tool_addition_block(tool_name: &str) -> ContentBlock {
    ContentBlock::ToolAddition(dsh_core::values::ToolAdditionBlock {
        tool_name: tool_name.to_string(),
        extra: Default::default(),
    })
}

/// 一个 `tool-removal` 块。
pub fn tool_removal_block(tool_name: &str) -> ContentBlock {
    ContentBlock::ToolRemoval(dsh_core::values::ToolRemovalBlock {
        tool_name: tool_name.to_string(),
        extra: Default::default(),
    })
}

fn message(
    id: &str,
    role: MessageRole,
    blocks: Vec<ContentBlock>,
    source: MessageSource,
) -> Message {
    Message {
        id: MessageId::new(id).expect("message id"),
        role,
        content: blocks,
        source,
        tool_call_id: None,
        is_error: None,
        extra: Default::default(),
    }
}

/// `user` 消息（空文本 → 空内容）。
pub fn user_message(id: &str, text: &str) -> Message {
    let blocks = if text.is_empty() {
        Vec::new()
    } else {
        vec![text_block(text)]
    };
    message(
        id,
        MessageRole::User,
        blocks,
        MessageSource::of_kind("user").expect("source"),
    )
}

/// `system` 消息（空文本 → 空内容；source.kind = system-prompt）。
pub fn system_message(id: &str, text: &str) -> Message {
    let blocks = if text.is_empty() {
        Vec::new()
    } else {
        vec![text_block(text)]
    };
    message(
        id,
        MessageRole::System,
        blocks,
        MessageSource::of_kind("system-prompt").expect("source"),
    )
}

/// `assistant` 消息（空文本 → 空内容；source = model{p,m}）。
pub fn assistant_message(id: &str, text: &str) -> Message {
    let blocks = if text.is_empty() {
        Vec::new()
    } else {
        vec![text_block(text)]
    };
    let mut fields = dsh_core::values::JsonObject::new();
    fields.insert("provider".into(), json!("p"));
    fields.insert("model".into(), json!("m"));
    message(
        id,
        MessageRole::Assistant,
        blocks,
        MessageSource::new("model", fields).expect("source"),
    )
}

/// `developer` 消息（内容用 tool-addition / tool-removal 块；空块 → 空内容）。
pub fn developer_message(id: &str, blocks: Vec<ContentBlock>) -> Message {
    message(
        id,
        MessageRole::Developer,
        blocks,
        MessageSource::of_kind("tool-registry").expect("source"),
    )
}

/// `tool` 结果消息（`toolCallId = source.callId = call_id`）。
pub fn tool_result_message(id: &str, call_id: &str, is_error: bool, text: &str) -> Message {
    let mut fields = dsh_core::values::JsonObject::new();
    fields.insert("callId".into(), json!(call_id));
    let mut message = message(
        id,
        MessageRole::Tool,
        vec![text_block(text)],
        MessageSource::new("tool", fields).expect("source"),
    );
    message.tool_call_id = Some(ToolCallId::new(call_id).expect("call id"));
    message.is_error = is_error.then_some(true);
    message
}

/// 工具声明（`description` / `parameters` 缺省为 `None`，引用处才判完整性）。
pub fn tool_schema(name: &str) -> ToolSchema {
    ToolSchema {
        defer_loading: None,
        name: name.to_string(),
        description: Some(format!("{name} tool")),
        parameters: Some(json!({ "type": "object" })),
        extra: Default::default(),
    }
}

/// `request/header` 的 `EpochHeader`（`tools` 为空就不写字段；`adapterDefaults` 同）。
pub fn epoch_header(provider: &str, model: &str, tools: Vec<ToolSchema>) -> EpochHeader {
    EpochHeader {
        config: CallConfig {
            provider: provider.to_string(),
            model: model.to_string(),
            reasoning_effort: None,
            temperature: None,
            max_tokens: None,
            stop: None,
            extra: Default::default(),
        },
        adapter_defaults: None,
        tools: if tools.is_empty() { None } else { Some(tools) },
        extra: Default::default(),
    }
}

// ---- EventPayload / EventInput 构造 ----

/// `user/message` 的载荷。
pub fn user_payload(id: &str, text: &str) -> EventPayload {
    EventPayload::Core(CoreEvent::UserMessage(user_message(id, text)))
}

/// `system/message` 的载荷。
pub fn system_payload(id: &str, text: &str) -> EventPayload {
    EventPayload::Core(CoreEvent::SystemMessage(SystemMessageEvent {
        turn: 0,
        step: 0,
        message: system_message(id, text),
        extra: Default::default(),
    }))
}

/// `assistant/message` 的载荷（`stream` 恒空）。
pub fn assistant_payload(id: &str, text: &str) -> EventPayload {
    EventPayload::Core(CoreEvent::AssistantMessage(AssistantMessageEvent {
        turn: 0,
        step: 1,
        message: assistant_message(id, text),
        stream: Vec::new(),
        usage: None,
        interrupted: None,
        extra: Default::default(),
    }))
}

/// `developer/message` 的载荷。
pub fn developer_payload(
    id: &str,
    blocks: Vec<ContentBlock>,
    header_seq: Option<u64>,
) -> EventPayload {
    EventPayload::Core(CoreEvent::DeveloperMessage(DeveloperMessageEvent {
        turn: 0,
        step: 1,
        message: developer_message(id, blocks),
        header_seq: header_seq.map(SessionSeq::new),
        extra: Default::default(),
    }))
}

/// `tool/result` 的载荷。
pub fn tool_result_payload(id: &str, call_id: &str, is_error: bool, text: &str) -> EventPayload {
    EventPayload::Core(CoreEvent::ToolResult(dsh_core::session::ToolResultEvent {
        turn: 0,
        step: 1,
        message: tool_result_message(id, call_id, is_error, text),
        error: None,
        meta: None,
        extra: Default::default(),
    }))
}

/// `turn/start` 的载荷。
pub fn turn_start_payload(turn: u64) -> EventPayload {
    EventPayload::Core(CoreEvent::TurnStart(TurnStartEvent {
        turn,
        extra: Default::default(),
    }))
}

/// `turn/end`（completed）的载荷。
pub fn turn_end_payload(turn: u64) -> EventPayload {
    EventPayload::Core(CoreEvent::TurnEnd(TurnEndEvent {
        turn,
        reason: TurnEndReason::completed(),
        extra: Default::default(),
    }))
}

/// `step/start` 的载荷。
pub fn step_start_payload(turn: u64, step: u64) -> EventPayload {
    EventPayload::Core(CoreEvent::StepStart(StepStartEvent {
        turn,
        step,
        extra: Default::default(),
    }))
}

/// `step/end` 的载荷。
pub fn step_end_payload(turn: u64, step: u64) -> EventPayload {
    EventPayload::Core(CoreEvent::StepEnd(StepEndEvent {
        turn,
        step,
        extra: Default::default(),
    }))
}

/// `assistant/attempt` 的载荷（仅日志）。
pub fn attempt_payload(turn: u64, step: u64) -> EventPayload {
    EventPayload::Core(CoreEvent::AssistantAttempt(AssistantAttemptEvent {
        turn,
        step,
        stream: Vec::new(),
        extra: Default::default(),
    }))
}

/// `request/header` 的载荷。
pub fn request_header_payload(
    provider: &str,
    model: &str,
    tools: Vec<ToolSchema>,
    reason: RequestHeaderReason,
    starts_series: bool,
) -> EventPayload {
    EventPayload::Core(CoreEvent::RequestHeader(RequestHeaderEvent {
        header: epoch_header(provider, model, tools),
        reason,
        starts_series: starts_series.then_some(true),
        extra: Default::default(),
    }))
}

/// `request/context` 的载荷。
pub fn request_context_payload(provider: &str, model: &str) -> EventPayload {
    EventPayload::Core(CoreEvent::RequestContext(RequestContextEvent {
        provider: provider.to_string(),
        model: model.to_string(),
        context_window: None,
        system_prompt_update: None,
        extra: Default::default(),
    }))
}

/// 需要消息投影的 `image/offload`（不透明载荷；本单元零个内置定义）。
pub fn image_offload_payload(target: u64, text: &str) -> EventPayload {
    EventPayload::Opaque {
        type_name: "image/offload".to_string(),
        data: json!({ "targetSeq": target, "text": text }),
    }
}

/// 一个未知类型的不透明载荷（写不进来：写入边界闸拦）。
pub fn bogus_payload() -> EventPayload {
    EventPayload::Opaque {
        type_name: "bogus/event".to_string(),
        data: json!({ "x": 1 }),
    }
}

/// 带表面意图的输入（表面类型用）。
pub fn input(payload: EventPayload, surface: SurfaceIntent) -> EventInput {
    EventInput::new(payload, Some(surface)).expect("valid surface intent for this payload")
}

/// 追加意图的输入（表面类型）。
pub fn append_input(payload: EventPayload) -> EventInput {
    input(payload, SurfaceIntent::append())
}

/// 无表面意图的输入（仅日志 / 投影类型）。
pub fn log_input(payload: EventPayload) -> EventInput {
    EventInput::new(payload, None).expect("valid log-only input")
}

/// 替换意图的输入。
pub fn replace_input(payload: EventPayload, start: u64, end: u64, sources: &[u64]) -> EventInput {
    input(
        payload,
        SurfaceIntent::replace(
            SessionSeq::new(start),
            SessionSeq::new(end),
            sources.iter().map(|seq| SessionSeq::new(*seq)).collect(),
        ),
    )
}

/// `user/message` 的追加输入。
pub fn user_input(id: &str, text: &str) -> EventInput {
    append_input(user_payload(id, text))
}

/// `system/message` 的追加输入。
pub fn system_input(id: &str, text: &str) -> EventInput {
    append_input(system_payload(id, text))
}

/// `assistant/message` 的追加输入。
pub fn assistant_input(id: &str, text: &str) -> EventInput {
    append_input(assistant_payload(id, text))
}

/// `developer/message` 的追加输入。
pub fn developer_input(id: &str, blocks: Vec<ContentBlock>, header_seq: Option<u64>) -> EventInput {
    append_input(developer_payload(id, blocks, header_seq))
}

/// `tool/result` 的追加输入。
pub fn tool_result_input(id: &str, call_id: &str, text: &str) -> EventInput {
    append_input(tool_result_payload(id, call_id, false, text))
}

// ---- 快照与断言（§8.2 的 A1–A5） ----

/// 一条派生消息的指纹（用例不比较整句文案之外的东西时用它做逐项相等）。
#[derive(Debug, Clone, PartialEq)]
pub struct MessageFingerprint {
    /// 消息 id。
    pub id: String,
    /// 角色。
    pub role: MessageRole,
    /// 内容块。
    pub content: Vec<ContentBlock>,
}

/// 表面快照：日志长度、节点、两代计数、派生消息（用于「调用前后逐项相等」的比较）。
#[derive(Debug, Clone, PartialEq)]
pub struct SurfaceSnapshot {
    /// 日志长度（`seq`）。
    pub log_len: u64,
    /// 表面节点。
    pub nodes: Vec<SessionSeq>,
    /// 位置替换次数。
    pub replace_generation: u64,
    /// 既有内容变更次数。
    pub content_generation: u64,
    /// 派生消息的指纹。
    pub messages: Vec<MessageFingerprint>,
    /// 表面 / 派生读是否还能读出来（读失败 = false，逐项比较时也算一处差异）。
    pub readable: bool,
}

/// 派生消息的指纹序列。
pub fn fingerprints(messages: &[Rc<Message>]) -> Vec<MessageFingerprint> {
    messages
        .iter()
        .map(|message| MessageFingerprint {
            id: message.id.as_str().to_string(),
            role: message.role,
            content: message.content.clone(),
        })
        .collect()
}

/// 当前表面快照（A2 / A3 的逐项相等比较用）。读失败不 panic：记 `readable = false`（也是一处差异）。
pub fn snapshot(session: &Session) -> SurfaceSnapshot {
    let log_len = session.seq().get();
    let (nodes, replace_generation, content_generation, surface_ok) = match session.surface() {
        Ok(view) => (
            view.nodes,
            view.replace_generation,
            view.content_generation,
            true,
        ),
        Err(_) => (Vec::new(), 0, 0, false),
    };
    let (messages, derive_ok) = match session.derive_messages() {
        Ok(messages) => (fingerprints(&messages), true),
        Err(_) => (Vec::new(), false),
    };
    SurfaceSnapshot {
        log_len,
        nodes,
        replace_generation,
        content_generation,
        messages,
        readable: surface_ok && derive_ok,
    }
}

fn describe(session: &Session) -> String {
    let log_len = session.seq().get();
    let view = match session.surface() {
        Ok(view) => view,
        Err(err) => return format!("log length {log_len}, surface read failed: {err}"),
    };
    let messages = match session.derive_messages() {
        Ok(messages) => messages,
        Err(err) => {
            return format!(
                "log length {log_len}, surface nodes {:?}, derive failed: {err}",
                view.nodes
            );
        }
    };
    let roles: Vec<String> = messages
        .iter()
        .map(|message| format!("{}:{}", message.id, message.role.as_str()))
        .collect();
    format!(
        "log length {log_len}, surface nodes {:?}, derived [{}]",
        view.nodes,
        roles.join(", ")
    )
}

/// **A1**：可见面 ⊆ 已落日志。
///
/// 遍历 `surface.nodes`：每个 `seq < seq()`、**无重复**、对应的日志事件是 5 个表面类型之一；
/// `derive_messages()` 的每个元素都来自某个节点的投影（按节点顺序连起来逐项相等）。
///
/// 说明：**节点是有序集合，与 seq 单调无关**。`fold_surface` / `apply_plan` 都是原地 splice——发生
/// **中段** `replace` 时替换节点插到老节点中间（它的 seq 更大），后面旧节点的 seq 会比它小。所以这里
/// 只判「⊆ 日志 + 无重复 + 顺序即表面顺序（`derive_messages()` == 按节点顺序投影的拼接）」，不判
/// seq 递增（方案 §8.2 的 A1 口径，口径补记 2 第 3 项）。
pub fn assert_visible_subset_of_logged(session: &Session) {
    let log_len = session.seq().get();
    let view = session.surface().expect("A1: surface view");
    let derived = session.derive_messages().expect("A1: derive messages");
    for (index, seq) in view.nodes.iter().enumerate() {
        assert!(
            seq.get() < log_len,
            "A1: surface node seq {seq} is not below the log length {log_len} ({})",
            describe(session)
        );
        assert!(
            !view.nodes[..index].contains(seq),
            "A1: surface nodes are an ordered set and must not repeat (seq {seq} also appears before index {index}; nodes are not required to be seq-monotonic) ({})",
            describe(session)
        );
        let event = session.event_at(*seq).unwrap_or_else(|| {
            panic!(
                "A1: surface node seq {seq} is not in the log (log length {log_len}) ({})",
                describe(session)
            )
        });
        assert!(
            event.is_surface_type(),
            "A1: surface node seq {seq} is \"{}\" which is not one of the five surface types ({})",
            event.type_name(),
            describe(session)
        );
    }
    let mut projected: Vec<Rc<Message>> = Vec::new();
    for seq in &view.nodes {
        let event = session.event_at(*seq).expect("A1: node event");
        if let Some(message) = session
            .derive_event_message(&event)
            .expect("A1: derive event message")
        {
            projected.push(message);
        }
    }
    assert_eq!(
        fingerprints(&derived),
        fingerprints(&projected),
        "A1: derive_messages() must equal the concatenated projection of the surface nodes in surface order (nodes are an ordered set, not a seq-monotonic sequence) ({})",
        describe(session)
    );
}

/// **A2**：未落日志的候选不可见。造一个合法候选事件但**不 append**：`derive_messages()` /
/// `surface.nodes` / `content_generation` / 日志长度与调用前逐项相等。返回候选（追加之后才会出现）。
pub fn assert_unlogged_candidate_never_visible(session: &Session) -> EventInput {
    let before = snapshot(session);
    let probe = user_input(
        &format!("a2-probe-{}", session.seq().get()),
        "an unappended candidate",
    );
    let after = snapshot(session);
    assert_eq!(
        before, after,
        "A2: an unappended candidate must leave log length / surface nodes / generations / derived messages unchanged ({})",
        describe(session)
    );
    probe
}

/// 一个必然被拒的候选（未知类型：写入边界闸）。
pub fn bad_unknown_candidate() -> EventInput {
    log_input(bogus_payload())
}

/// **A3**：被拒的 append 不改可见面。`candidate` 必须被拒（码 `expected_code`）；
/// 返回 `Err` 之后日志长度、`surface.nodes`、两代计数、`derive_messages()` 与调用前逐项相等。
pub fn assert_rejected_append_leaves_view_unchanged(
    session: &Session,
    candidate: EventInput,
    expected_code: ErrorCode,
) -> DshError {
    let before = snapshot(session);
    let err = session
        .append(candidate)
        .expect_err("A3: the candidate must be rejected");
    assert_eq!(
        err.code(),
        expected_code,
        "A3: unexpected rejection code for: {err} ({})",
        describe(session)
    );
    let after = snapshot(session);
    assert_eq!(
        before, after,
        "A3: a rejected append must leave log length / surface nodes / generations / derived messages unchanged ({})",
        describe(session)
    );
    err
}

/// **A4**：仅日志事件永不入可见面；表面类型但内容为空（system / developer / assistant）的节点在
/// `nodes` 里、但不出消息。
pub fn assert_log_only_events_not_visible(session: &Session) {
    let log_len = session.seq().get();
    let view = session.surface().expect("A4: surface view");
    let derived = session.derive_messages().expect("A4: derive messages");
    let derived_ids: Vec<String> = derived
        .iter()
        .map(|message| message.id.as_str().to_string())
        .collect();
    for raw in 0..log_len {
        let seq = SessionSeq::new(raw);
        let event = session.event_at(seq).expect("A4: log event");
        if !event.is_surface_type() {
            assert!(
                !view.nodes.contains(&seq),
                "A4: log-only event \"{}\" at seq {raw} must never enter surface nodes ({})",
                event.type_name(),
                describe(session)
            );
            continue;
        }
        let empty_message_id = match &event.payload {
            EventPayload::Core(CoreEvent::SystemMessage(payload)) => payload
                .message
                .content_is_empty()
                .then(|| payload.message.id.as_str().to_string()),
            EventPayload::Core(CoreEvent::DeveloperMessage(payload)) => payload
                .message
                .content_is_empty()
                .then(|| payload.message.id.as_str().to_string()),
            EventPayload::Core(CoreEvent::AssistantMessage(payload)) => payload
                .message
                .content_is_empty()
                .then(|| payload.message.id.as_str().to_string()),
            _ => None,
        };
        if let Some(message_id) = empty_message_id {
            if view.nodes.contains(&seq) {
                assert!(
                    !derived_ids.contains(&message_id),
                    "A4: empty-content surface node seq {raw} must not derive a message (message id \"{message_id}\" found) ({})",
                    describe(session)
                );
            }
        }
    }
}

/// **A5**：替换只遮挡可见面，不删日志。被遮蔽的 `seq` 仍在日志里（`event_at` 读得到）、
/// 不在 `nodes` 里；`derive_messages()` 不含它们；`derive_messages()` 仍等于「按当前 nodes 从头投影」。
pub fn assert_replacement_hides_but_keeps_log(
    session: &Session,
    replace_event: &Rc<SessionEvent>,
    shadowed: &[SessionSeq],
    projections: &[Rc<dyn SessionMessageProjection>],
) {
    let log_len = session.seq().get();
    let view = session.surface().expect("A5: surface view");
    let derived = session.derive_messages().expect("A5: derive messages");
    for seq in shadowed {
        assert!(
            session.event_at(*seq).is_some(),
            "A5: shadowed seq {seq} must stay in the log ({})",
            describe(session)
        );
        assert!(
            !view.nodes.contains(seq),
            "A5: shadowed seq {seq} must leave the surface nodes ({})",
            describe(session)
        );
    }
    let replace_seq = replace_event.seq;
    assert!(
        replace_seq.get() < log_len,
        "A5: replacement seq {replace_seq} must be in the log (log length {log_len})"
    );
    assert!(
        view.nodes.contains(&replace_seq),
        "A5: replacement node seq {replace_seq} must be on the surface ({})",
        describe(session)
    );
    let scratch = scratch_derive(session, projections);
    assert_eq!(
        fingerprints(&derived),
        fingerprints(&scratch),
        "A5: derive_messages() must equal a fresh projection from the current nodes after a replacement ({})",
        describe(session)
    );
}

/// 从日志从头重放一遍（`fold_surface` + `derive_messages`，T1 的纯函数）得到的派生消息。
pub fn scratch_derive(
    session: &Session,
    projections: &[Rc<dyn SessionMessageProjection>],
) -> Vec<Rc<Message>> {
    let values = log_values(session);
    let fold = dsh_core::session::fold_surface(&values, projections).expect("A5: fold_surface");
    dsh_core::session::derive_messages(&values, &fold).expect("A5: derive_messages")
}

/// 会话日志的值拷贝（按 seq 顺序）。
pub fn log_values(session: &Session) -> Vec<SessionEvent> {
    let mut values = Vec::new();
    for raw in 0..session.seq().get() {
        let event = session.event_at(SessionSeq::new(raw)).expect("log event");
        values.push((*event).clone());
    }
    values
}

/// 增量派生 == 从头重放（`p101_b16` 的等价判据）：逐项比较消息指纹。
pub fn assert_derived_cache_matches_scratch(
    session: &Session,
    projections: &[Rc<dyn SessionMessageProjection>],
) {
    let derived = session.derive_messages().expect("derived messages");
    let scratch = scratch_derive(session, projections);
    assert_eq!(
        fingerprints(&derived),
        fingerprints(&scratch),
        "derived cache must equal a scratch replay of the same log ({})",
        describe(session)
    );
}

/// **A1–A4 + 派生等价**一遍，供性质用例每步调用：A1（可见面 ⊆ 已落日志）、A2（未落日志候选不可见）、
/// A3（被拒 append 不改可见面）、A4（仅日志事件不入可见面）+ 「增量派生 == 从头重放」的 scratch 等价。
///
/// 不带候选的 A5（替换只遮挡可见面、不删日志）需要被遮蔽的 seq 列表，由 replace 用例显式调用
/// [`assert_replacement_hides_but_keeps_log`]（它内部也包含上面这条 scratch 等价）。
pub fn check_invariants(session: &Session, projections: &[Rc<dyn SessionMessageProjection>]) {
    assert_visible_subset_of_logged(session);
    let _ = assert_unlogged_candidate_never_visible(session);
    let _ = assert_rejected_append_leaves_view_unchanged(
        session,
        bad_unknown_candidate(),
        ErrorCode::UnknownEventType,
    );
    assert_log_only_events_not_visible(session);
    assert_derived_cache_matches_scratch(session, projections);
}

/// `append` 包装：append 成功之后**自动**跑 A1–A4 + 派生等价（A2 的「追加之后才会出现」也在这里判；
/// A5 的替换遮蔽检查由 replace 路径显式调 `assert_replacement_hides_but_keeps_log`）。
pub fn append_and_check(
    session: &Session,
    input: EventInput,
    projections: &[Rc<dyn SessionMessageProjection>],
) -> Rc<SessionEvent> {
    let _probe = assert_unlogged_candidate_never_visible(session);
    let event = session.append(input).expect("append must succeed");
    let view = session.surface().expect("surface view");
    if event.is_surface_type() {
        assert!(
            view.nodes.contains(&event.seq),
            "A2: the appended surface event at seq {} must appear on the surface ({})",
            event.seq,
            describe(session)
        );
    } else {
        assert!(
            !view.nodes.contains(&event.seq),
            "A4: the appended log-only event at seq {} must not enter surface nodes ({})",
            event.seq,
            describe(session)
        );
    }
    check_invariants(session, projections);
    event
}

/// 批 append 包装：整批成功之后自动跑 A1–A4 + 派生等价（同 `append_and_check`，不含需要候选的 A5）。
pub fn append_batch_and_check(
    session: &Session,
    inputs: Vec<EventInput>,
    projections: &[Rc<dyn SessionMessageProjection>],
) -> Vec<Rc<SessionEvent>> {
    let _probe = assert_unlogged_candidate_never_visible(session);
    let events = session
        .append_batch(inputs)
        .expect("batch append must succeed");
    check_invariants(session, projections);
    events
}

/// 订阅四类事件并返回它们的 disposer（监听泄漏用例用）。
pub fn subscribe_all(ctx: &Context) -> [cordis_core::Disposer; 4] {
    let created = on_session_created(ctx, |_session| Ok(())).expect("on_session_created");
    let disposed = on_session_disposed(ctx, |_session| Ok(())).expect("on_session_disposed");
    let event = on_session_event(ctx, |_session, _event| Ok(())).expect("on_session_event");
    let flush =
        on_session_flush(ctx, |_session| Box::pin(async { Ok(()) })).expect("on_session_flush");
    [created, disposed, event, flush]
}

/// 固定种子的性质用例主体：200 步（调用方给步数），每步随机做「合法 append / 非法 append / replace /
/// 注册或卸载投影」，每一步之后跑 A1–A5。
pub fn property_run(seed: u64, steps: usize) {
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            self.0 >> 33
        }
    }

    let harness = setup_store();
    let (session, _entered) = harness.open_session("s-prop");
    let mut rng = Lcg(seed);
    let mut next_id = 0u64;
    let mut projection: Option<cordis_core::Disposer> = None;
    let mut projection_used = false;
    let active =
        |projection: &Option<cordis_core::Disposer>| -> Vec<Rc<dyn SessionMessageProjection>> {
            if projection.is_some() {
                vec![Rc::new(super::OffloadProjection) as Rc<dyn SessionMessageProjection>]
            } else {
                Vec::new()
            }
        };

    for _step in 0..steps {
        match rng.next() % 8 {
            0..=2 => {
                next_id += 1;
                let id = format!("u{next_id}");
                let projections = active(&projection);
                append_and_check(&session, user_input(&id, "property text"), &projections);
            }
            3 => {
                next_id += 1;
                let id = format!("a{next_id}");
                let text = if rng.next().is_multiple_of(2) {
                    ""
                } else {
                    "answer"
                };
                let projections = active(&projection);
                append_and_check(&session, assistant_input(&id, text), &projections);
            }
            4 => {
                let payload = match rng.next() % 5 {
                    0 => turn_start_payload(1),
                    1 => step_start_payload(1, 1),
                    2 => step_end_payload(1, 1),
                    3 => attempt_payload(1, 1),
                    _ => request_context_payload("p", "m"),
                };
                let projections = active(&projection);
                append_and_check(&session, log_input(payload), &projections);
            }
            5 => {
                assert_rejected_append_leaves_view_unchanged(
                    &session,
                    bad_unknown_candidate(),
                    ErrorCode::UnknownEventType,
                );
                next_id += 1;
                let bad_replace = replace_input(
                    user_payload(&format!("bad{next_id}"), "out of range"),
                    9_999,
                    9_999,
                    &[9_999],
                );
                assert_rejected_append_leaves_view_unchanged(
                    &session,
                    bad_replace,
                    ErrorCode::SurfaceMetadata,
                );
            }
            6 => {
                // 只做尾部替换（被遮蔽节点是表面最后一个）；A1 不依赖 seq 单调，中段替换的另一条
                // 专门用例见 `ac2_invariant.rs` 的 `p1_01_ac2_mid_log_replace_splices_surface`
                let view = session.surface().expect("surface view");
                if let Some(last) = view.nodes.last().copied() {
                    next_id += 1;
                    let id = format!("r{next_id}");
                    let input = replace_input(
                        user_payload(&id, "replacement"),
                        last.get(),
                        last.get(),
                        &[last.get()],
                    );
                    let event = session.append(input).expect("suffix replace");
                    let projections = active(&projection);
                    assert_replacement_hides_but_keeps_log(&session, &event, &[last], &projections);
                }
            }
            _ => {
                if projection.is_none() && !projection_used {
                    let disposer = harness
                        .sessions
                        .register_message_projection(Rc::new(super::OffloadProjection))
                        .expect("register projection");
                    projection = Some(disposer);
                } else if let Some(disposer) = projection.take() {
                    if projection_used {
                        projection = Some(disposer);
                    } else {
                        block_on(disposer.dispose());
                    }
                }
            }
        }
        let projections = active(&projection);
        if rng.next().is_multiple_of(3) && projection.is_some() && !projection_used {
            let view = session.surface().expect("surface view");
            let target = view.nodes.iter().copied().find(|seq| {
                session
                    .event_at(*seq)
                    .is_some_and(|event| event.type_name() == "user/message")
            });
            if let Some(target) = target {
                append_and_check(
                    &session,
                    log_input(image_offload_payload(target.get(), "offloaded placeholder")),
                    &projections,
                );
                projection_used = true;
            }
        }
        let projections = active(&projection);
        check_invariants(&session, &projections);
    }
    let view = session.surface().expect("surface view");
    assert!(
        !view.nodes.is_empty(),
        "the property run must leave a non-empty surface"
    );
}

/// 跑一行作用域准入真值表：在 `target` 作用域下装 store 并开会话，监听注册在 `listener` 作用域上，
/// 追加一条事件并返回监听被调用的次数（1 = 收，0 = 不收）。
pub fn scope_admission_row(
    target_parent: Option<ScopeKey>,
    target_key: Option<ScopeKey>,
    listener_parent: Option<ScopeKey>,
    listener_key: Option<ScopeKey>,
) -> usize {
    let root = Context::root();
    let target_scope = target_key.map(|key| {
        create_scope(
            &root,
            key,
            &CreateScopeOptions {
                parent: target_parent,
            },
        )
        .expect("target scope")
    });
    let mount_ctx = target_scope
        .as_ref()
        .map_or_else(|| root.clone(), |scope| scope.ctx().clone());
    let harness = setup_store_in(&mount_ctx);
    let (session, _entered) = harness.open_session("scope-row");
    let listener_scope = listener_key.map(|key| {
        create_scope(
            &root,
            key,
            &CreateScopeOptions {
                parent: listener_parent,
            },
        )
        .expect("listener scope")
    });
    let listener_ctx = listener_scope
        .as_ref()
        .map_or_else(|| root.clone(), |scope| scope.ctx().clone());
    let hits = Rc::new(std::cell::Cell::new(0usize));
    let counter = hits.clone();
    let _disposer = on_session_event(&listener_ctx, move |_session, _event| {
        counter.set(counter.get() + 1);
        Ok(())
    })
    .expect("register scoped listener");
    let event = session
        .append(user_input("u1", "scope probe"))
        .expect("append");
    assert_eq!(event.seq, SessionSeq::new(0));
    hits.get()
}

/// `session/end-seed` 的载荷（`inherited = true` 是分叉继承切点标记）。
pub fn end_seed_payload(inherited: bool) -> EventPayload {
    EventPayload::Core(CoreEvent::SessionEndSeed(
        dsh_core::session::SessionEndSeedEvent {
            inherited: inherited.then_some(true),
            extra: Default::default(),
        },
    ))
}

/// 把一条输入按给定 `seq` 造成已构造事件（固定 `time`；用于种下既有日志的用例）。
pub fn event_at(seq: u64, input: EventInput) -> Rc<SessionEvent> {
    Rc::new(input.into_event(
        SessionSeq::new(seq),
        dsh_core::session::UnixMillis::new(super::TIME),
    ))
}
