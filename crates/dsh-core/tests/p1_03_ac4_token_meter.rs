//! P1-03 / T7 的可重放计量用例（账本 P103-B34–B37 + AC4）：固定启发式、`tokenMeasurement` 单位、
//! 表面折价、`TokenMeter` 服务与 `TokenMeterPlugin`。
//!
//! 账本行对应用例名（差集门按 `p103_b<n>_` 前缀认）：
//! B34 `p103_b34_estimate_heuristics` / B35 `p103_b35_measure_baseline` /
//! B36 `p103_b36_measure_is_replayable` / B37 `p103_b37_measurement_projection`；
//! AC4 的用例：`p1_03_ac4_measure_three_readings_identical`（三种读法逐字段相等）、
//! `p1_03_ac4_unit_registration`（插件只注册 `tokenMeasurement` 一个单位）、
//! `p1_03_ac4_measure_reads_no_clock_random_or_env`（源码里不读时钟 / 随机 / 环境）。
//!
//! 数都是手算的（不是拿实现回头算）：4 字符/token、块开销 4、角色开销 4。富日志的价：
//! - `system/message` `"system prompt"`（13 字符）→ `ceil(13/4)+4 = 8`；
//! - `user/message` `"hello"`（5 字符）→ `ceil(5/4)+4+4 = 10`；
//! - `assistant/message` `"stream-answer"`（13 字符）→ `8+4 = 12`；
//! - `user/message` `"more"`（4 字符）→ `ceil(4/4)+4+4 = 9`；`"x"`（1 字符）→ `9`；
//! - 工具 schema 一份（`probe`）：`ceil(76/4)+4 = 23`（76 = `[{"name":"probe","description":"probe tool","parameters":{"type":"object"}}]` 的长度）。

mod support;

use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

use cordis_core::Fiber;
use dsh_core::error::ErrorCode;
use dsh_core::llm::assistant_stream::AssistantStreamRecord;
use dsh_core::session::{
    AssistantMessageEvent, ConstructionMode, CoreEvent, EventInput, EventPayload,
    RequestHeaderReason, SessionEndSeedEvent, SessionEvent, SessionLogOffset, SessionSeq,
    UnixMillis,
};
use dsh_core::session_data::SessionData;
use dsh_core::session_projection::{
    SessionProjectionPlugin, SessionProjectionRegistry, SESSION_PROJECTIONS,
};
use dsh_core::session_store::Session;
use dsh_core::token_meter::estimate::{
    estimate_content, estimate_message, estimate_structural_block, estimate_system_message,
    estimate_tools_tokens, BLOCK_OVERHEAD, CHARS_PER_TOKEN, ROLE_OVERHEAD,
};
use dsh_core::token_meter::measurement_projection::{
    advance_measurement, measurement_projection_definition, MeasurementState, StepPosition,
    TOKEN_MEASUREMENT_PROJECTION_KEY, TOKEN_MEASUREMENT_STATE_VERSION,
};
use dsh_core::token_meter::{
    TokenMeasurement, TokenMeasurementBaseline, TokenMeter, TokenMeterPlugin, TokenSurfaceNode,
    TOKEN_METER,
};
use dsh_core::values::{
    ContentBlock, ImageBlock, Message, MessageRole, ReasoningBlock, TextBlock, TokenUsage,
    ToolCallBlock, ToolCallId, ToolSchema,
};
use serde_json::{json, Value};
use support::expect_error;
use support::runtime::{
    append_input, assistant_message, block_on, epoch_header, log_input, replace_input,
    request_header_payload, setup_store, step_end_payload, step_start_payload, system_input,
    tool_schema, turn_end_payload, turn_start_payload, user_input, user_payload, StoreHarness,
};
use support::TIME;

// ---- 夹具 ----

/// 装好 store + `session-projection` + `token-meter` 的一套服务（`meter` 是当前那份服务）。
struct MeterStack {
    store: StoreHarness,
    projection_fiber: Fiber,
    meter_fiber: Fiber,
    meter: Rc<TokenMeter>,
}

impl MeterStack {
    fn mount() -> Self {
        let store = setup_store();
        let projection_fiber = store
            .root
            .plugin(SessionProjectionPlugin, Value::Null)
            .expect("mount session-projection");
        block_on(projection_fiber.await_settled()).expect("session-projection active");
        let meter_fiber = store
            .root
            .plugin(TokenMeterPlugin, Value::Null)
            .expect("mount token-meter");
        block_on(meter_fiber.await_settled()).expect("token-meter active");
        let meter = store.root.get(&TOKEN_METER).expect("tokenMeter service");
        Self {
            store,
            projection_fiber,
            meter_fiber,
            meter,
        }
    }

    /// 卸掉 `token-meter` 插件再装一份新的：新服务实例、空缓存、投影单位的新一代注册。
    fn remount_meter(&mut self) -> Rc<TokenMeter> {
        let previous = Rc::clone(&self.meter);
        let fiber = self.meter_fiber.clone();
        block_on(fiber.dispose());
        assert!(
            self.store.root.get(&TOKEN_METER).is_none(),
            "unloading the token-meter plugin withdraws the tokenMeter service"
        );
        let meter_fiber = self
            .store
            .root
            .plugin(TokenMeterPlugin, Value::Null)
            .expect("mount token-meter again");
        block_on(meter_fiber.await_settled()).expect("token-meter active again");
        self.meter_fiber = meter_fiber;
        self.meter = self
            .store
            .root
            .get(&TOKEN_METER)
            .expect("tokenMeter service");
        assert!(
            !Rc::ptr_eq(&previous, &self.meter),
            "the remounted service is a new instance"
        );
        Rc::clone(&self.meter)
    }

    fn registry(&self) -> Rc<SessionProjectionRegistry> {
        let outer = self
            .store
            .root
            .get(&SESSION_PROJECTIONS)
            .expect("sessionProjections service");
        let inner: Rc<SessionProjectionRegistry> = (*outer).clone();
        inner
    }

    /// 开一个进 store 的会话（create → prepare → enter → announce），返回会话与自己持有的 data。
    fn open(&self, id: &str) -> (Rc<Session>, Rc<dyn SessionData>) {
        let data = self.store.create_data(id);
        let session = self
            .store
            .sessions
            .prepare(Rc::clone(&data), ConstructionMode::Create)
            .expect("prepare session");
        let entered = self
            .store
            .sessions
            .enter(Rc::clone(&session))
            .expect("enter session");
        self.store
            .sessions
            .announce(&session)
            .expect("announce session");
        drop(entered);
        (session, data)
    }
}

fn text_block(text: &str) -> ContentBlock {
    ContentBlock::Text(TextBlock {
        text: text.to_string(),
        extra: Default::default(),
    })
}

fn reasoning_block(text: &str) -> ContentBlock {
    ContentBlock::Reasoning(ReasoningBlock {
        text: text.to_string(),
        extra: Default::default(),
    })
}

fn tool_call_block(id: &str, name: &str, arguments: &str) -> ContentBlock {
    ContentBlock::ToolCall(ToolCallBlock {
        id: ToolCallId::new(id).expect("tool call id is non-empty"),
        name: name.to_string(),
        arguments: arguments.to_string(),
        extra: Default::default(),
    })
}

fn message(role: MessageRole, blocks: Vec<ContentBlock>) -> Message {
    Message {
        id: dsh_core::values::MessageId::new("m").expect("message id"),
        role,
        content: blocks,
        source: dsh_core::values::MessageSource::of_kind("user").expect("source"),
        tool_call_id: None,
        is_error: None,
        extra: Default::default(),
    }
}

fn usage(input: u64, output: u64) -> TokenUsage {
    TokenUsage {
        input_tokens: input,
        output_tokens: output,
        total_tokens: None,
        cache_read_tokens: None,
        cache_write_tokens: None,
        reasoning_tokens: None,
        extra: Default::default(),
    }
}

/// 一段 `text-chunks`（相邻成员时间差给 0：装配只看文本）。
fn text_chunks(text: &str) -> AssistantStreamRecord {
    AssistantStreamRecord::TextChunks {
        time0: TIME,
        index: 0,
        dt: Vec::new(),
        texts: vec![text.to_string()],
    }
}

/// `assistant/message` 的追加输入（`message` 与 `stream` 各给一份，usage 可缺）。
fn assistant_input_with(
    id: &str,
    text: &str,
    turn: u64,
    step: u64,
    usage: Option<TokenUsage>,
    stream: Vec<AssistantStreamRecord>,
) -> EventInput {
    append_input(EventPayload::Core(CoreEvent::AssistantMessage(
        AssistantMessageEvent {
            turn,
            step,
            message: assistant_message(id, text),
            stream,
            usage,
            interrupted: None,
            extra: Default::default(),
        },
    )))
}

fn end_seed_input() -> EventInput {
    log_input(EventPayload::Core(CoreEvent::SessionEndSeed(
        SessionEndSeedEvent {
            inherited: None,
            extra: Default::default(),
        },
    )))
}

fn node(seq: u64, tokens: u64) -> TokenSurfaceNode {
    TokenSurfaceNode {
        seq: SessionSeq::new(seq),
        tokens,
    }
}

/// 逐字段断言两份 `TokenMeasurement` 相等（六个字段各一条，最后整份相等）。
fn assert_same_measurement(context: &str, left: &TokenMeasurement, right: &TokenMeasurement) {
    assert_eq!(
        left.log_revision, right.log_revision,
        "{context}: logRevision"
    );
    assert_eq!(left.baseline, right.baseline, "{context}: baseline");
    assert_eq!(
        left.surface_delta_tokens, right.surface_delta_tokens,
        "{context}: surfaceDeltaTokens"
    );
    assert_eq!(
        left.total_tokens, right.total_tokens,
        "{context}: totalTokens"
    );
    assert_eq!(
        left.surface_tokens, right.surface_tokens,
        "{context}: surfaceTokens"
    );
    assert_eq!(left.nodes, right.nodes, "{context}: nodes");
    assert_eq!(left, right, "{context}: the whole measurement");
}

/// 把一份富日志写进一个会话（12 条事件，末条是 `session/end-seed`，所以重开会话不会追加事件）。
///
/// | seq | 事件 | 结果 |
/// |---|---|---|
/// | 0 | `request/header`（`p`/`m`，工具 `probe`）| headerSeq = 0；工具价 23 |
/// | 1 | `system/message` `"system prompt"` | 表面价 8 |
/// | 2 | `user/message` `"hello"` | 表面价 18 |
/// | 3 | `turn/start` | — |
/// | 4 | `step/start(1,1)` | stepStart = (1,1) |
/// | 5 | `assistant/message`（usage 100+50，流与消息都 `"stream-answer"`）| 锚点：assistantTokens 12、usage 150；表面价 30 |
/// | 6 | `step/end(1,1)` | stepStart = None |
/// | 7 | `turn/end` | — |
/// | 8 | `user/message` `"more"` | 表面价 39（锚点价 30，delta +9）|
/// | 9 | `user/message` `"x"` 替换 [2..8] | 表面 [1, 9]：8 + 9 = 17（delta -13）|
/// | 10 | `request/header`（换 `m2`，change）| header 与锚点 header 不等 ⇒ 估算分支 |
/// | 11 | `session/end-seed` | — |
fn write_rich_log(stack: &MeterStack, id: &str) -> (Rc<Session>, Rc<dyn SessionData>) {
    let (session, data) = stack.open(id);
    session
        .append(log_input(request_header_payload(
            "p",
            "m",
            vec![tool_schema("probe")],
            RequestHeaderReason::Initial,
            false,
        )))
        .expect("seq 0 request/header");
    session
        .append(system_input("m-sys", "system prompt"))
        .expect("seq 1 system/message");
    session
        .append(user_input("m-u1", "hello"))
        .expect("seq 2 user/message");
    session
        .append(log_input(turn_start_payload(1)))
        .expect("seq 3 turn/start");
    session
        .append(log_input(step_start_payload(1, 1)))
        .expect("seq 4 step/start");
    session
        .append(assistant_input_with(
            "m-a1",
            "stream-answer",
            1,
            1,
            Some(usage(100, 50)),
            vec![text_chunks("stream-answer")],
        ))
        .expect("seq 5 assistant/message");
    session
        .append(log_input(step_end_payload(1, 1)))
        .expect("seq 6 step/end");
    session
        .append(log_input(turn_end_payload(1)))
        .expect("seq 7 turn/end");
    session
        .append(user_input("m-u2", "more"))
        .expect("seq 8 user/message");
    session
        .append(replace_input(user_payload("m-u3", "x"), 2, 8, &[2, 5, 8]))
        .expect("seq 9 replace [2..8]");
    session
        .append(log_input(request_header_payload(
            "p",
            "m2",
            vec![tool_schema("probe")],
            RequestHeaderReason::Change,
            false,
        )))
        .expect("seq 10 request/header change");
    session
        .append(end_seed_input())
        .expect("seq 11 session/end-seed");
    (session, data)
}

/// 一份很短的日志：一条 `user/message`（没有 header）：表面价 10、估算基线 10。
fn write_short_log(stack: &MeterStack, id: &str) -> (Rc<Session>, Rc<dyn SessionData>) {
    let (session, data) = stack.open(id);
    session
        .append(user_input("m-short", "hello"))
        .expect("user/message");
    (session, data)
}

/// 手搓一条带 seq 的事件（`advance_measurement` 的纯转移用例不需要会话）。
fn manual_event(seq: u64, input: EventInput) -> SessionEvent {
    input.into_event(SessionSeq::new(seq), UnixMillis::new(TIME))
}

// ---- B34：固定启发式 ----

/// P103-B34：固定启发式估算的四个常数与逐类计价（text / reasoning / tool-call / 结构块 / system /
/// 工具 schema）；服务面的 `estimate_message` 与纯函数同值。
#[test]
fn p103_b34_estimate_heuristics() {
    // 1. 三个公开常数 + system 空内容为 0。
    assert_eq!(CHARS_PER_TOKEN, 4, "4 characters per token");
    assert_eq!(BLOCK_OVERHEAD, 4, "per-block structural overhead");
    assert_eq!(ROLE_OVERHEAD, 4, "role framing overhead");
    let empty_system = message(MessageRole::System, Vec::new());
    assert_eq!(
        estimate_system_message(&empty_system),
        0,
        "an empty system prompt prices as 0"
    );
    assert_eq!(
        estimate_message(&empty_system),
        0,
        "estimate_message agrees for system"
    );

    // 2. text / reasoning：ceil(字符/4) + 块开销。
    assert_eq!(
        estimate_content(&[text_block("abcdefgh")]),
        6,
        "8 chars -> 2 + 4"
    );
    assert_eq!(
        estimate_content(&[text_block("abcde")]),
        6,
        "5 chars -> ceil(5/4)=2 + 4"
    );
    assert_eq!(
        estimate_content(&[reasoning_block("123456789")]),
        7,
        "9 chars -> ceil(9/4)=3 + 4"
    );

    // 2b. 非 BMP 字符按 UTF-16 码元计（= JS `String.length`）：😀 是 2 个码元，不是 1 个字符也不是 4 个字节。
    assert_eq!(
        estimate_content(&[text_block("😀")]),
        5,
        "one astral char is 2 UTF-16 units -> ceil(2/4)+4 = 5"
    );
    assert_eq!(
        estimate_content(&[text_block("😀😀")]),
        5,
        "two astral chars are 4 units -> ceil(4/4)+4 = 5"
    );
    let astral_unknown = ContentBlock::Other(json!({ "type": "mystery", "note": "😀😀😀" }));
    let astral_json = r#"{"type":"mystery","note":"😀😀😀"}"#;
    assert_eq!(
        astral_json.encode_utf16().count(),
        34,
        "fixture UTF-16 length"
    );
    assert_eq!(
        astral_json.chars().count(),
        31,
        "chars().count() would under-price astral text"
    );
    assert_eq!(
        astral_json.len(),
        40,
        "byte length would over-price astral text"
    );
    assert_eq!(
        estimate_structural_block(&astral_unknown),
        13,
        "structural JSON price counts UTF-16 units: 4 + ceil(34/4) = 13 (chars: 12, bytes: 14)"
    );

    // 3. tool-call：ceil(name/4) + ceil(arguments/4) + 块开销。
    assert_eq!(
        estimate_content(&[tool_call_block("call-1", "probe", r#"{"a":1}"#)]),
        8,
        "name 'probe' (5 -> 2) + arguments (7 -> 2) + 4"
    );

    // 4. 其余块（未知块 / image）按 JSON 结构价 4 + ceil(JSON/4)。
    let unknown = ContentBlock::Other(json!({ "type": "mystery" }));
    let unknown_json = r#"{"type":"mystery"}"#;
    assert_eq!(unknown_json.len(), 18, "fixture JSON length");
    assert_eq!(
        estimate_structural_block(&unknown),
        4 + (unknown_json.len() as u64).div_ceil(CHARS_PER_TOKEN),
        "unknown block -> 4 + ceil(18/4) = 9"
    );
    let image = ContentBlock::Image(ImageBlock {
        attachment: json!({ "kind": "ref" }),
        offloaded: Some(true),
        extra: Default::default(),
    });
    let plain_image = ContentBlock::Image(ImageBlock {
        attachment: json!({ "kind": "ref" }),
        offloaded: None,
        extra: Default::default(),
    });
    let reference_json = r#"{"type":"image","attachment":{"kind":"ref"}}"#;
    assert_eq!(
        estimate_structural_block(&image),
        4 + (reference_json.len() as u64).div_ceil(CHARS_PER_TOKEN),
        "image reference price ignores the offloaded mark"
    );
    assert_eq!(
        estimate_structural_block(&image),
        estimate_structural_block(&plain_image),
        "offloaded does not change the structural price"
    );

    // 5. 多块相加：text 6 + reasoning 7 + tool-call 8 = 21。
    let mixed = vec![
        text_block("abcdefgh"),
        reasoning_block("123456789"),
        tool_call_block("call-1", "probe", r#"{"a":1}"#),
    ];
    assert_eq!(estimate_content(&mixed), 21, "block prices add up");

    // 6. system 消息：trim + 空行分隔（两个换行算 2 字符）+ 角色开销。
    let system_hello = message(MessageRole::System, vec![text_block("hello")]);
    assert_eq!(
        estimate_system_message(&system_hello),
        6,
        "5 chars -> 2 + 4"
    );
    assert_eq!(
        estimate_system_message(&message(MessageRole::System, vec![text_block("   ")])),
        0,
        "a whitespace-only system prompt is empty"
    );
    assert_eq!(
        estimate_system_message(&message(
            MessageRole::System,
            vec![text_block("aaaa"), text_block("bbbb")],
        )),
        7,
        "4 + 2 (blank-line separator) + 4 = 10 chars -> ceil(10/4)=3 + 4"
    );
    assert_eq!(
        estimate_system_message(&message(
            MessageRole::System,
            vec![text_block("hello"), unknown.clone()]
        )),
        11,
        "5 + 2 + 18 = 25 chars -> ceil(25/4)=7 + 4"
    );

    // 7. estimate_message：system 走 system 价，其余角色加角色开销。
    let user = message(MessageRole::User, vec![text_block("abcdefgh")]);
    assert_eq!(estimate_message(&user), 10, "6 + ROLE_OVERHEAD");
    let assistant = message(
        MessageRole::Assistant,
        vec![text_block("abcdefgh"), reasoning_block("123456789")],
    );
    assert_eq!(estimate_message(&assistant), 17, "6 + 7 + 4");
    assert_eq!(
        estimate_message(&system_hello),
        estimate_system_message(&system_hello),
        "system role dispatches to the system price"
    );
    let developer_json = r#"{"type":"tool-addition","toolName":"probe"}"#;
    assert_eq!(developer_json.len(), 43, "fixture JSON length");
    let developer = message(
        MessageRole::Developer,
        vec![ContentBlock::ToolAddition(
            dsh_core::values::ToolAdditionBlock {
                tool_name: "probe".to_string(),
                extra: Default::default(),
            },
        )],
    );
    assert_eq!(
        estimate_message(&developer),
        4 + (developer_json.len() as u64).div_ceil(CHARS_PER_TOKEN) + ROLE_OVERHEAD,
        "unknown-shape block -> structural price + role overhead"
    );

    // 8. 工具 schema：没有 / 空 => 0；一份 probe => ceil(76/4)+4 = 23。
    assert_eq!(estimate_tools_tokens(None), 0, "no header -> 0");
    let no_tools = epoch_header("p", "m", Vec::new());
    assert_eq!(estimate_tools_tokens(Some(&no_tools)), 0, "no tools -> 0");
    let with_tools = epoch_header("p", "m", vec![tool_schema("probe")]);
    let tools_json =
        r#"[{"name":"probe","description":"probe tool","parameters":{"type":"object"}}]"#;
    assert_eq!(tools_json.len(), 76, "fixture JSON length");
    assert_eq!(
        serde_json::to_string(with_tools.tools.as_ref().expect("tools")).expect("tools json"),
        tools_json,
        "the tool schema serializes to the fixture JSON"
    );
    assert_eq!(
        estimate_tools_tokens(Some(&with_tools)),
        23,
        "ceil(76/4)+4 = 23"
    );
    let tools: Vec<ToolSchema> = with_tools.tools.clone().expect("tools");

    // 9. 服务面与纯函数同值（TokenMeter::estimate_message）。
    let stack = MeterStack::mount();
    assert_eq!(stack.meter.estimate_message(&user), estimate_message(&user));
    assert_eq!(stack.meter.estimate_message(&system_hello), 6);
    assert_eq!(tools.len(), 1, "fixture holds one tool schema");

    // 10. 工具 schema 的 JSON 结构价也按 UTF-16 码元计（非 BMP 在 schema 里照样算 2 个码元）。
    let astral_tool = ToolSchema {
        defer_loading: None,
        name: "probe".to_string(),
        description: Some("emoji 😀😀😀".to_string()),
        parameters: Some(json!({ "type": "object" })),
        extra: Default::default(),
    };
    let astral_header = epoch_header("p", "m", vec![astral_tool]);
    let astral_tools_json =
        serde_json::to_string(astral_header.tools.as_ref().expect("tools")).expect("tools json");
    assert_ne!(
        astral_tools_json.len(),
        astral_tools_json.encode_utf16().count(),
        "the fixture carries astral text so bytes != UTF-16 units"
    );
    assert_eq!(
        estimate_tools_tokens(Some(&astral_header)),
        4 + (astral_tools_json.encode_utf16().count() as u64).div_ceil(CHARS_PER_TOKEN),
        "tool-schema JSON price counts UTF-16 units"
    );
}

// ---- B35：基线三分支 / 表面折价 / 节点表 ----

/// P103-B35：基线三分支（none / estimated / usage）、表面折价（append / replace / 锚点）、节点表与
/// `totalTokens`（含负的 `surfaceDeltaTokens`）；锚点价用 `assemble_assistant_stream` 的结果。
#[test]
fn p103_b35_measure_baseline() {
    let stack = MeterStack::mount();
    let (session, _data) = stack.open("s-b35");

    // ---- 1. none 分支：没有 header 且表面为空 ----
    let empty = stack
        .meter
        .measure(&session, None)
        .expect("measure an empty session");
    assert_eq!(
        empty.log_revision,
        SessionLogOffset::new(0),
        "logRevision 0"
    );
    assert_eq!(
        empty.baseline,
        TokenMeasurementBaseline::None { tokens: 0 },
        "no header and empty surface -> none"
    );
    assert_eq!(empty.baseline.kind(), "none");
    assert_eq!(empty.surface_delta_tokens, 0);
    assert_eq!(empty.total_tokens, 0);
    assert_eq!(empty.surface_tokens, 0);
    assert!(empty.nodes.is_empty());

    // ---- 2. 估算分支（没有锚点）：工具 schema 计入基线 ----
    session
        .append(log_input(request_header_payload(
            "p",
            "m",
            vec![tool_schema("probe")],
            RequestHeaderReason::Initial,
            false,
        )))
        .expect("seq 0 request/header");
    let after_header = stack
        .meter
        .measure(&session, None)
        .expect("measure after header");
    assert_eq!(after_header.log_revision, SessionLogOffset::new(1));
    assert_eq!(
        after_header.baseline,
        TokenMeasurementBaseline::Estimated { tokens: 23 },
        "no anchor, header with one tool schema -> 23"
    );
    assert_eq!(after_header.baseline.kind(), "estimated");
    assert_eq!(after_header.surface_delta_tokens, 0);
    assert_eq!(after_header.total_tokens, 23);
    assert!(after_header.nodes.is_empty());

    session
        .append(system_input("m-sys", "system prompt"))
        .expect("seq 1 system/message");
    let after_system = stack
        .meter
        .measure(&session, None)
        .expect("measure after system");
    assert_eq!(
        after_system.baseline,
        TokenMeasurementBaseline::Estimated { tokens: 31 },
        "23 + 8"
    );
    assert_eq!(after_system.surface_tokens, 8);
    assert_eq!(after_system.nodes, vec![node(1, 8)]);

    session
        .append(user_input("m-u1", "hello"))
        .expect("seq 2 user/message");
    let after_user = stack
        .meter
        .measure(&session, None)
        .expect("measure after user");
    assert_eq!(
        after_user.baseline,
        TokenMeasurementBaseline::Estimated { tokens: 41 },
        "23 + (8 + 10)"
    );
    assert_eq!(after_user.surface_tokens, 18);
    assert_eq!(after_user.nodes, vec![node(1, 8), node(2, 10)]);

    session
        .append(log_input(turn_start_payload(1)))
        .expect("seq 3 turn/start");
    session
        .append(log_input(step_start_payload(1, 1)))
        .expect("seq 4 step/start");
    let before_assistant = stack
        .meter
        .measure(&session, None)
        .expect("measure before assistant");
    assert_eq!(before_assistant.log_revision, SessionLogOffset::new(5));
    assert_eq!(
        before_assistant.baseline, after_user.baseline,
        "turn/step markers do not change the baseline"
    );
    assert_eq!(before_assistant.surface_tokens, after_user.surface_tokens);
    assert_eq!(before_assistant.nodes, after_user.nodes);
    assert_eq!(before_assistant.total_tokens, after_user.total_tokens);

    // ---- 3. usage 分支：有 usage 且有 header，usage 不小于估价值 ----
    session
        .append(assistant_input_with(
            "m-a1",
            "stream-answer",
            1,
            1,
            Some(usage(100, 50)),
            vec![text_chunks("stream-answer")],
        ))
        .expect("seq 5 assistant/message");
    let after_assistant = stack
        .meter
        .measure(&session, None)
        .expect("measure after assistant");
    assert_eq!(after_assistant.log_revision, SessionLogOffset::new(6));
    assert_eq!(
        after_assistant.baseline,
        TokenMeasurementBaseline::Usage {
            tokens: 150,
            usage: usage(100, 50),
        },
        "usage 100 + 50 = 150 >= estimate 23 + 18 + 12 = 53"
    );
    assert_eq!(after_assistant.baseline.kind(), "usage");
    assert_eq!(
        after_assistant.surface_delta_tokens, 0,
        "surface equals the anchored price"
    );
    assert_eq!(after_assistant.total_tokens, 150);
    assert_eq!(after_assistant.surface_tokens, 30);
    assert_eq!(
        after_assistant.nodes,
        vec![node(1, 8), node(2, 10), node(5, 12)]
    );
    let shape = serde_json::to_value(&after_assistant).expect("measurement serializes");
    assert_eq!(
        shape,
        json!({
            "logRevision": 6,
            "baseline": {
                "kind": "usage",
                "tokens": 150,
                "usage": { "inputTokens": 100, "outputTokens": 50 }
            },
            "surfaceDeltaTokens": 0,
            "totalTokens": 150,
            "surfaceTokens": 30,
            "nodes": [
                { "seq": 1, "tokens": 8 },
                { "seq": 2, "tokens": 10 },
                { "seq": 5, "tokens": 12 }
            ]
        }),
        "the measurement wire shape is camelCase with {{seq, tokens}} nodes"
    );

    session
        .append(log_input(step_end_payload(1, 1)))
        .expect("seq 6 step/end");
    session
        .append(log_input(turn_end_payload(1)))
        .expect("seq 7 turn/end");
    let after_turn = stack
        .meter
        .measure(&session, None)
        .expect("measure after turn end");
    assert_eq!(after_turn.log_revision, SessionLogOffset::new(8));
    assert_eq!(
        after_turn.baseline, after_assistant.baseline,
        "step/turn boundaries keep the anchor"
    );

    // ---- 4. 追加的表面节点：delta 为正 ----
    session
        .append(user_input("m-u2", "more"))
        .expect("seq 8 user/message");
    let grown = stack
        .meter
        .measure(&session, None)
        .expect("measure after more");
    assert_eq!(grown.surface_tokens, 39, "30 + 9");
    assert_eq!(grown.surface_delta_tokens, 9, "39 - anchored 30");
    assert_eq!(grown.total_tokens, 159, "150 + 9");
    assert_eq!(
        grown.nodes,
        vec![node(1, 8), node(2, 10), node(5, 12), node(8, 9)]
    );

    // ---- 5. replace：用一个节点替换一段并减掉被遮蔽节点的价（delta 为负）----
    session
        .append(replace_input(user_payload("m-u3", "x"), 2, 8, &[2, 5, 8]))
        .expect("seq 9 replace [2..8]");
    let shrunk = stack
        .meter
        .measure(&session, None)
        .expect("measure after replace");
    assert_eq!(shrunk.log_revision, SessionLogOffset::new(10));
    assert_eq!(shrunk.surface_tokens, 17, "8 + 9");
    assert_eq!(
        shrunk.nodes,
        vec![node(1, 8), node(9, 9)],
        "the replacement sits where the shadowed range started; the rest stays"
    );
    assert_eq!(shrunk.surface_delta_tokens, -13, "17 - anchored 30");
    assert_eq!(
        shrunk.total_tokens, 137,
        "150 + (-13): baseline + signed delta"
    );
    assert_eq!(
        shrunk.total_tokens,
        shrunk.baseline.tokens() - 13,
        "totalTokens = baseline.tokens + surfaceDeltaTokens"
    );

    // ---- 6. header 变了（锚点 header 与当前 header 不等）⇒ 估算分支，delta 归 0 ----
    session
        .append(log_input(request_header_payload(
            "p",
            "m2",
            vec![tool_schema("probe")],
            RequestHeaderReason::Change,
            false,
        )))
        .expect("seq 10 request/header change");
    let changed = stack
        .meter
        .measure(&session, None)
        .expect("measure after header change");
    assert_eq!(changed.log_revision, SessionLogOffset::new(11));
    assert_eq!(
        changed.baseline,
        TokenMeasurementBaseline::Estimated { tokens: 40 },
        "23 + 17 (no anchor applies)"
    );
    assert_eq!(changed.surface_delta_tokens, 0);
    assert_eq!(changed.total_tokens, 40);
    assert_eq!(changed.surface_tokens, 17);

    // ---- 7. request_header 覆盖：替换最新 envelope（既换基线分支也换工具价）----
    let anchor_header = epoch_header("p", "m", vec![tool_schema("probe")]);
    let overridden = stack
        .meter
        .measure(&session, Some(&anchor_header))
        .expect("measure with a replacing header");
    assert_eq!(
        overridden.baseline,
        TokenMeasurementBaseline::Usage {
            tokens: 150,
            usage: usage(100, 50),
        },
        "the override matches the anchor header again -> usage baseline"
    );
    assert_eq!(overridden.surface_delta_tokens, -13);
    assert_eq!(overridden.total_tokens, 137);
    assert_eq!(
        overridden.surface_tokens, 17,
        "the node set is always the current surface"
    );
    let no_tools = epoch_header("p", "m", Vec::new());
    let tool_free = stack
        .meter
        .measure(&session, Some(&no_tools))
        .expect("measure with a tool-free header");
    assert_eq!(
        tool_free.baseline,
        TokenMeasurementBaseline::Estimated { tokens: 17 },
        "no tools + surface 17"
    );
    assert_eq!(tool_free.surface_delta_tokens, 0);
    assert_eq!(tool_free.total_tokens, 17);

    // ---- 8. 锚点价用 assemble_assistant_stream 的结果（流与消息内容不同时看得出来）----
    let (stream_session, _stream_data) = stack.open("s-b35-stream");
    stream_session
        .append(log_input(request_header_payload(
            "p",
            "m",
            Vec::new(),
            RequestHeaderReason::Initial,
            false,
        )))
        .expect("seq 0 request/header");
    stream_session
        .append(log_input(step_start_payload(1, 1)))
        .expect("seq 1 step/start");
    stream_session
        .append(assistant_input_with(
            "m-a2",
            "message-side",
            1,
            1,
            Some(usage(1, 1)),
            vec![text_chunks("abcd")],
        ))
        .expect("seq 2 assistant/message");
    let stream_priced = stack
        .meter
        .measure(&stream_session, None)
        .expect("measure the stream-anchored session");
    // 流 "abcd"（4 字符）→ ceil(4/4)+4+4 = 9；消息 "message-side"（12 字符）→ ceil(12/4)+4+4 = 11。
    assert_eq!(
        stream_priced.baseline,
        TokenMeasurementBaseline::Estimated { tokens: 9 },
        "usage 2 < estimate 9 -> the anchor price comes from assembling the stream, not the message"
    );
    assert_eq!(
        stream_priced.surface_tokens, 11,
        "the surface node prices its derived message"
    );
    assert_eq!(stream_priced.surface_delta_tokens, 2, "11 - anchored 9");
    assert_eq!(stream_priced.total_tokens, 11);
    assert_eq!(stream_priced.nodes, vec![node(2, 11)]);

    // 对照：同一条日志但**没有 usage** ⇒ 锚点退回派生消息（11）。
    let (no_usage_session, _no_usage_data) = stack.open("s-b35-no-usage");
    no_usage_session
        .append(log_input(request_header_payload(
            "p",
            "m",
            Vec::new(),
            RequestHeaderReason::Initial,
            false,
        )))
        .expect("seq 0 request/header");
    no_usage_session
        .append(log_input(step_start_payload(1, 1)))
        .expect("seq 1 step/start");
    no_usage_session
        .append(assistant_input_with(
            "m-a3",
            "message-side",
            1,
            1,
            None,
            vec![text_chunks("abcd")],
        ))
        .expect("seq 2 assistant/message");
    let message_priced = stack
        .meter
        .measure(&no_usage_session, None)
        .expect("measure the message-anchored session");
    assert_eq!(
        message_priced.baseline,
        TokenMeasurementBaseline::Estimated { tokens: 11 },
        "without usage the anchor prices the derived message"
    );
    assert_eq!(message_priced.surface_delta_tokens, 0);
    assert_eq!(message_priced.total_tokens, 11);

    // 对照：有 usage 但**没有 header** ⇒ 锚点也退回派生消息，且不记 usage。
    let (headerless_session, _headerless_data) = stack.open("s-b35-headerless");
    headerless_session
        .append(log_input(step_start_payload(1, 1)))
        .expect("seq 0 step/start");
    headerless_session
        .append(assistant_input_with(
            "m-a4",
            "hello",
            1,
            1,
            Some(usage(7, 7)),
            vec![text_chunks("zzzz")],
        ))
        .expect("seq 1 assistant/message");
    let headerless = stack
        .meter
        .measure(&headerless_session, None)
        .expect("measure the headerless session");
    assert_eq!(
        headerless.baseline,
        TokenMeasurementBaseline::Estimated { tokens: 10 },
        "no header -> the anchor uses the derived message (10) and records no usage"
    );
    assert_eq!(headerless.surface_tokens, 10);
    assert_eq!(headerless.surface_delta_tokens, 0);
    assert_eq!(headerless.total_tokens, 10);
    let anchor_state = stack
        .registry()
        .read::<MeasurementState>(
            &*headerless_session.readonly_view(),
            TOKEN_MEASUREMENT_PROJECTION_KEY,
        )
        .expect("read the unit")
        .expect("the unit is registered");
    let anchor = anchor_state
        .value
        .anchor
        .as_ref()
        .expect("the assistant message recorded an anchor");
    assert_eq!(anchor.header_seq, None, "no header reference");
    assert!(
        anchor.usage.is_none(),
        "usage is only recorded with a header"
    );
    assert_eq!(
        anchor.assistant_tokens, 10,
        "falls back to the derived message"
    );

    // ---- 9. TokenMeasurement 的读回：三条基线各一条 from_value 往返（camelCase、logRevision、usage?）----
    let none_json = json!({
        "logRevision": 0,
        "baseline": { "kind": "none", "tokens": 0 },
        "surfaceDeltaTokens": 0,
        "totalTokens": 0,
        "surfaceTokens": 0,
        "nodes": []
    });
    let none: TokenMeasurement =
        serde_json::from_value(none_json.clone()).expect("the none baseline round-trips");
    assert_eq!(
        none.log_revision,
        SessionLogOffset::new(0),
        "logRevision reads back"
    );
    assert_eq!(none.baseline, TokenMeasurementBaseline::None { tokens: 0 });
    assert_eq!(none.surface_delta_tokens, 0);
    assert_eq!(none.total_tokens, 0);
    assert_eq!(none.surface_tokens, 0);
    assert!(none.nodes.is_empty());
    assert_eq!(
        serde_json::to_value(&none).expect("the none measurement serializes"),
        none_json,
        "the none measurement round-trips back to the same JSON"
    );

    let estimated_json = json!({
        "logRevision": 7,
        "baseline": { "kind": "estimated", "tokens": 40 },
        "surfaceDeltaTokens": -13,
        "totalTokens": 27,
        "surfaceTokens": 17,
        "nodes": [ { "seq": 1, "tokens": 8 }, { "seq": 9, "tokens": 9 } ]
    });
    let estimated: TokenMeasurement = serde_json::from_value(estimated_json.clone())
        .expect("the estimated baseline round-trips (no usage field needed)");
    assert_eq!(estimated.log_revision, SessionLogOffset::new(7));
    assert_eq!(
        estimated.baseline,
        TokenMeasurementBaseline::Estimated { tokens: 40 },
        "the estimated branch carries no usage"
    );
    assert_eq!(
        estimated.surface_delta_tokens, -13,
        "the signed delta reads back negative"
    );
    assert_eq!(estimated.total_tokens, 27);
    assert_eq!(estimated.surface_tokens, 17);
    assert_eq!(estimated.nodes, vec![node(1, 8), node(9, 9)]);
    assert_eq!(
        serde_json::to_value(&estimated).expect("the estimated measurement serializes"),
        estimated_json
    );

    let usage_json = json!({
        "logRevision": 6,
        "baseline": {
            "kind": "usage",
            "tokens": 150,
            "usage": { "inputTokens": 100, "outputTokens": 50 }
        },
        "surfaceDeltaTokens": 0,
        "totalTokens": 150,
        "surfaceTokens": 30,
        "nodes": [
            { "seq": 1, "tokens": 8 },
            { "seq": 2, "tokens": 10 },
            { "seq": 5, "tokens": 12 }
        ]
    });
    let recorded: TokenMeasurement =
        serde_json::from_value(usage_json.clone()).expect("the usage baseline round-trips");
    assert_eq!(recorded.log_revision, SessionLogOffset::new(6));
    assert_eq!(
        recorded.baseline,
        TokenMeasurementBaseline::Usage {
            tokens: 150,
            usage: usage(100, 50),
        },
        "the usage object reads back (camelCase buckets; absent optionals stay absent)"
    );
    assert_eq!(
        serde_json::to_value(&recorded).expect("the usage measurement serializes"),
        usage_json,
        "the usage measurement round-trips back to the same JSON"
    );

    // usage 只在 usage 分支出现（缺它即拒、不发明）；未知 kind 也拒。
    let missing_usage = json!({ "kind": "usage", "tokens": 150 });
    assert!(
        serde_json::from_value::<TokenMeasurementBaseline>(missing_usage).is_err(),
        "a usage baseline without usage is refused"
    );
    let unknown_kind = json!({ "kind": "guessed", "tokens": 1 });
    assert!(
        serde_json::from_value::<TokenMeasurementBaseline>(unknown_kind).is_err(),
        "an unknown baseline kind is refused"
    );
}

// ---- B36：可重放 ----

/// P103-B36：同一日志的三/四种读法逐字段相等（重复调 / 新实例 / 重开会话 / 打乱调用顺序）。
#[test]
fn p103_b36_measure_is_replayable() {
    let mut stack = MeterStack::mount();
    let (session, data) = write_rich_log(&stack, "s-b36");

    let first = stack.meter.measure(&session, None).expect("first measure");
    assert_eq!(
        first.log_revision,
        SessionLogOffset::new(12),
        "12 durable events"
    );
    assert_eq!(
        first.baseline,
        TokenMeasurementBaseline::Estimated { tokens: 40 },
        "23 tools + 17 surface (header changed away from the anchor)"
    );
    assert_eq!(first.surface_delta_tokens, 0);
    assert_eq!(first.total_tokens, 40);
    assert_eq!(first.surface_tokens, 17);
    assert_eq!(first.nodes, vec![node(1, 8), node(9, 9)]);

    // ① 重复调用（同一实例）：相等。
    let repeated = stack.meter.measure(&session, None).expect("second measure");
    assert_same_measurement("repeat call", &first, &repeated);

    // ② 新实例（弃掉缓存后重算）：新服务实例 + 空缓存 + 投影单位新一代。
    let fresh_meter = stack.remount_meter();
    let cold = fresh_meter
        .measure(&session, None)
        .expect("measure with a new meter");
    assert_same_measurement("new instance (cold cache)", &first, &cold);

    // ③ 重开会话（同一份日志，重新打开后算）：日志不长（末条是 session/end-seed）、会话是新对象。
    let reopened = Session::from_data(Rc::clone(&data), ConstructionMode::Restore)
        .expect("reopen the session from the same data");
    assert_eq!(
        reopened.seq(),
        session.seq(),
        "reopening a log that ends with session/end-seed appends nothing"
    );
    assert!(
        !Rc::ptr_eq(&reopened, &session),
        "the reopened session is a new handle"
    );
    let after_reopen = fresh_meter
        .measure(&reopened, None)
        .expect("measure the reopened session");
    assert_same_measurement("reopened session", &first, &after_reopen);

    // ④ 打乱调用顺序不影响结果（另开一个会话，交替读）。
    let (other, _other_data) = write_short_log(&stack, "s-b36-other");
    let other_first = fresh_meter
        .measure(&other, None)
        .expect("measure the other session");
    assert_eq!(other_first.log_revision, SessionLogOffset::new(1));
    assert_eq!(
        other_first.baseline,
        TokenMeasurementBaseline::Estimated { tokens: 10 },
        "no header + surface 10 -> estimated 10"
    );
    assert_eq!(other_first.surface_delta_tokens, 0);
    assert_eq!(other_first.total_tokens, 10);
    assert_eq!(other_first.surface_tokens, 10);
    assert_eq!(other_first.nodes, vec![node(0, 10)]);

    let again = fresh_meter
        .measure(&session, None)
        .expect("measure the original after the other session");
    assert_same_measurement("interleaved reads (original)", &first, &again);
    let other_again = fresh_meter
        .measure(&other, None)
        .expect("measure the other again");
    assert_same_measurement("interleaved reads (other)", &other_first, &other_again);
}

// ---- B37：measurement 单位的边界与首个失败位置 ----

/// P103-B37：正常序列的四个字段（`headerSeq` / `stepStart` / `anchor` / `invalidSeq`）；三条边界错在纯转移里
/// 直接拒；`step/end` 没有匹配的 `step/start` ⇒ 记首个失败位置，`measure` 在该位置报**原错**（不换码）。
#[test]
fn p103_b37_measurement_projection() {
    // ---- 1. 正常序列：headerSeq / stepStart / anchor / invalidSeq ----
    let initial = MeasurementState::default();
    assert_eq!(initial.header_seq, None);
    assert_eq!(initial.step_start, None);
    assert!(initial.anchor.is_none());
    assert_eq!(initial.invalid_seq, None);

    let header = manual_event(
        0,
        log_input(request_header_payload(
            "p",
            "m",
            vec![tool_schema("probe")],
            RequestHeaderReason::Initial,
            false,
        )),
    );
    let after_header =
        advance_measurement(&initial, &header).expect("request/header records headerSeq");
    assert_eq!(after_header.header_seq, Some(SessionSeq::new(0)));
    assert_eq!(after_header.step_start, None);
    assert!(after_header.anchor.is_none());
    assert_eq!(after_header.invalid_seq, None);

    let step_start = manual_event(1, log_input(step_start_payload(1, 1)));
    let opened = advance_measurement(&after_header, &step_start).expect("step/start opens a step");
    assert_eq!(opened.header_seq, Some(SessionSeq::new(0)));
    assert_eq!(opened.step_start, Some(StepPosition { turn: 1, step: 1 }));
    assert!(opened.anchor.is_none());
    assert_eq!(opened.invalid_seq, None);

    let used = usage(1, 1);
    let assistant = manual_event(
        2,
        assistant_input_with(
            "m-a",
            "abcd",
            1,
            1,
            Some(used.clone()),
            vec![text_chunks("abcd")],
        ),
    );
    let anchored =
        advance_measurement(&opened, &assistant).expect("assistant/message records the anchor");
    assert_eq!(anchored.header_seq, Some(SessionSeq::new(0)));
    assert_eq!(
        anchored.step_start,
        Some(StepPosition { turn: 1, step: 1 }),
        "assistant/message does not close the step"
    );
    let anchor = anchored.anchor.as_ref().expect("anchor recorded");
    assert_eq!(anchor.header_seq, Some(SessionSeq::new(0)));
    assert_eq!(
        anchor.assistant_tokens, 9,
        "stream 'abcd' (4 chars) -> ceil(4/4)+4+4 = 9"
    );
    assert_eq!(anchor.usage, Some(used.clone()));
    assert_eq!(anchored.invalid_seq, None);

    let step_end = manual_event(3, log_input(step_end_payload(1, 1)));
    let closed = advance_measurement(&anchored, &step_end).expect("step/end closes the step");
    assert_eq!(closed.header_seq, Some(SessionSeq::new(0)));
    assert_eq!(closed.step_start, None);
    assert_eq!(
        closed.anchor.as_ref(),
        anchored.anchor.as_ref(),
        "closing a step keeps the anchor"
    );
    assert_eq!(closed.invalid_seq, None);

    // ---- 2. 纯转移直接拒的三条边界（消息点名事件类型、seq 与原因）----
    let second_start = manual_event(2, log_input(step_start_payload(1, 2)));
    let err = advance_measurement(&opened, &second_start)
        .expect_err("a second step/start before the step ends is refused");
    expect_error(
        &err,
        ErrorCode::LogCorrupt,
        &[
            "token meter",
            "step/start at seq 2",
            "arrived before turn 1/step 1 ended",
        ],
    );

    let stray_end = manual_event(1, log_input(step_end_payload(1, 1)));
    let err = advance_measurement(&after_header, &stray_end)
        .expect_err("step/end without a matching step/start is refused");
    expect_error(
        &err,
        ErrorCode::LogCorrupt,
        &[
            "token meter",
            "step/end at seq 1",
            "has no matching step/start event",
        ],
    );

    let mismatched_end = manual_event(2, log_input(step_end_payload(2, 1)));
    let err = advance_measurement(&opened, &mismatched_end)
        .expect_err("step/end with a different turn is refused");
    expect_error(
        &err,
        ErrorCode::LogCorrupt,
        &["step/end at seq 2", "has no matching step/start event"],
    );

    let stray_assistant = manual_event(
        1,
        assistant_input_with("m-a", "abcd", 1, 1, None, Vec::new()),
    );
    let err = advance_measurement(&after_header, &stray_assistant)
        .expect_err("assistant/message without a matching step/start is refused");
    expect_error(
        &err,
        ErrorCode::LogCorrupt,
        &[
            "assistant/message at seq 1",
            "has no matching step/start event",
        ],
    );

    // ---- 3. invalidSeq：首个失败位置；其后的事件不再折进；measure 在该位置报原错 ----
    let stack = MeterStack::mount();
    let (session, _data) = stack.open("s-b37-invalid");
    session
        .append(log_input(request_header_payload(
            "p",
            "m",
            Vec::new(),
            RequestHeaderReason::Initial,
            false,
        )))
        .expect("seq 0 request/header");
    session
        .append(log_input(step_end_payload(1, 1)))
        .expect("seq 1 step/end without step/start");
    session
        .append(log_input(request_header_payload(
            "p",
            "m2",
            Vec::new(),
            RequestHeaderReason::Change,
            false,
        )))
        .expect("seq 2 request/header after the failure");

    let registry = stack.registry();
    let read = registry
        .read::<MeasurementState>(&*session.readonly_view(), TOKEN_MEASUREMENT_PROJECTION_KEY)
        .expect("read the unit")
        .expect("the unit is registered");
    assert_eq!(
        read.value.invalid_seq,
        Some(SessionSeq::new(1)),
        "the unit keeps the first failed position"
    );
    assert_eq!(
        read.value.header_seq,
        Some(SessionSeq::new(0)),
        "events after the first failure are not folded"
    );
    assert_eq!(read.value.step_start, None);
    assert!(read.value.anchor.is_none());
    assert_eq!(
        read.meta.seq,
        Some(SessionSeq::new(2)),
        "the unit still consumed the whole prefix (apply caught the error)"
    );
    assert_eq!(
        read.meta.state_version,
        Some(TOKEN_MEASUREMENT_STATE_VERSION)
    );

    let event0 = session.event_at(SessionSeq::new(0)).expect("seq 0");
    let event1 = session.event_at(SessionSeq::new(1)).expect("seq 1");
    let prefix = advance_measurement(&MeasurementState::default(), &event0)
        .expect("seq 0 folds into the measurement state");
    let original = advance_measurement(&prefix, &event1)
        .expect_err("the boundary at seq 1 is invalid in the pure transition too");
    let measured = stack
        .meter
        .measure(&session, None)
        .expect_err("measure reports the original error at invalidSeq");
    assert_eq!(
        measured, original,
        "measure reports the very same error (same code and message), not a remapped one"
    );
    assert_eq!(measured.code(), ErrorCode::LogCorrupt);
    assert!(
        measured.message().contains("step/end at seq 1"),
        "the error names the event and its seq: {}",
        measured.message()
    );
    assert!(
        measured
            .message()
            .contains("has no matching step/start event"),
        "the error names the rule: {}",
        measured.message()
    );
    let repeated = stack
        .meter
        .measure(&session, None)
        .expect_err("measure keeps reporting the same error");
    assert_eq!(
        repeated, measured,
        "the error is deterministic across calls"
    );
}

// ---- AC4：三种读法逐字段相等 / 单位注册 / 不读时钟随机环境 ----

/// P1-03-AC4：同一份日志的三种读法（重复调用 / 新实例 / 重开会话）逐字段相等。
#[test]
fn p1_03_ac4_measure_three_readings_identical() {
    let mut stack = MeterStack::mount();
    let (session, data) = write_rich_log(&stack, "s-ac4");

    let first = stack
        .meter
        .measure(&session, None)
        .expect("reading 1: first call");
    let repeated = stack
        .meter
        .measure(&session, None)
        .expect("reading 1: same instance again");
    let fresh_meter = stack.remount_meter();
    let cold = fresh_meter
        .measure(&session, None)
        .expect("reading 2: new instance, cold cache");
    let reopened = Session::from_data(Rc::clone(&data), ConstructionMode::Restore)
        .expect("reopen the session for the third reading");
    let third = fresh_meter
        .measure(&reopened, None)
        .expect("reading 3: reopened session");

    let readings: [(&str, &TokenMeasurement); 4] = [
        ("reading 1 (second call)", &repeated),
        ("reading 2 (new instance)", &cold),
        ("reading 3 (reopened session)", &third),
        ("reading 1 (first call)", &first),
    ];
    for (name, measurement) in readings {
        assert_same_measurement(name, &first, measurement);
        assert_eq!(
            measurement.log_revision,
            SessionLogOffset::new(12),
            "{name}: logRevision"
        );
        assert_eq!(
            measurement.baseline,
            TokenMeasurementBaseline::Estimated { tokens: 40 },
            "{name}: baseline"
        );
        assert_eq!(
            measurement.surface_delta_tokens, 0,
            "{name}: surfaceDeltaTokens"
        );
        assert_eq!(measurement.total_tokens, 40, "{name}: totalTokens");
        assert_eq!(measurement.surface_tokens, 17, "{name}: surfaceTokens");
        assert_eq!(
            measurement.nodes,
            vec![node(1, 8), node(9, 9)],
            "{name}: nodes"
        );
    }
}

/// P1-03-AC4：`TokenMeterPlugin` 在 `ctx.effect` 里只注册 `tokenMeasurement` 这一个单位（`stateVersion 2`），
/// 注册表本身零内置定义；卸载插件后服务与注册一起消失。
#[test]
fn p1_03_ac4_unit_registration() {
    let stack = MeterStack::mount();
    let registry = stack.registry();

    // 只有插件注册的那一个单位（注册表自己没有内置定义）。
    let diagnostics = registry.diagnostics();
    assert_eq!(
        diagnostics.registrations.len(),
        1,
        "the token-meter plugin registers exactly one unit: {:?}",
        diagnostics.registrations
    );
    let registration = &diagnostics.registrations[0];
    assert_eq!(registration.key, "tokenMeasurement");
    assert_eq!(registration.state_version, Some(2), "stateVersion 2");
    assert!(registration.registered);
    assert!(registration.summary, "summary defaults to true");
    assert_eq!(diagnostics.active, 1);
    assert_eq!(diagnostics.removed, 0);

    // 这个键确实在注册表里：再注册同键被拒（projection_duplicate）。
    let duplicate = registry
        .register(&stack.store.root, measurement_projection_definition())
        .expect_err("the unit key is already registered by the plugin");
    expect_error(
        &duplicate,
        ErrorCode::ProjectionDuplicate,
        &["tokenMeasurement"],
    );

    // 读这个键：状态版本 2、空日志上是全空的初值。
    let (session, _data) = stack.open("s-unit");
    let read = registry
        .read::<MeasurementState>(&*session.readonly_view(), TOKEN_MEASUREMENT_PROJECTION_KEY)
        .expect("read the unit")
        .expect("the unit is registered");
    assert_eq!(
        read.meta.state_version,
        Some(TOKEN_MEASUREMENT_STATE_VERSION)
    );
    assert_eq!(
        *read.value,
        MeasurementState::default(),
        "the initial state is empty"
    );
    assert_eq!(read.meta.seq, None, "no event consumed yet");
    assert!(read.meta.registered);

    // 卸载插件：服务撤掉、注册释放（active 回 0）。
    let fiber = stack.meter_fiber.clone();
    block_on(fiber.dispose());
    assert!(
        stack.store.root.get(&TOKEN_METER).is_none(),
        "unloading the plugin withdraws the tokenMeter service"
    );
    let after = stack.registry().diagnostics();
    assert_eq!(
        after.active, 0,
        "unloading the plugin releases its registration"
    );
    assert_eq!(after.removed, 1);

    // 投影接缝随它自己的插件卸载转「已卸载」（单位不再可读）。
    let projection_fiber = stack.projection_fiber.clone();
    block_on(projection_fiber.dispose());
    assert!(
        registry.diagnostics().unloaded,
        "unloading session-projection unloads the projection seam"
    );
}

/// 装载顺序错的 fail-closed：不装 `session-projection` 就装 `token-meter` ⇒ `PluginInvalid` 且 `tokenMeter` 未提供。
#[test]
fn p1_03_ac4_plugin_requires_session_projections() {
    let root = cordis_core::Context::root();
    let fiber = root
        .plugin(TokenMeterPlugin, Value::Null)
        .expect("the fiber spawns; the failure shows up in its settle result");
    let err = block_on(fiber.await_settled())
        .expect_err("token-meter without the sessionProjections service fails the plugin");
    assert_eq!(
        err.code,
        cordis_core::ErrorCode::PluginInvalid,
        "the missing service is reported as PluginInvalid: {err}"
    );
    assert!(
        err.message.contains("sessionProjections"),
        "the message names the missing service: {}",
        err.message
    );
    assert!(
        root.get(&TOKEN_METER).is_none(),
        "a failed token-meter plugin provides no tokenMeter service"
    );
}

/// 去掉 Rust 源码里的行注释（`//` 起到行尾；`src/token_meter` 没有块注释、也没有含 `//` 的字符串字面量）。
fn strip_comments(source: &str) -> String {
    source
        .lines()
        .map(|line| match line.find("//") {
            Some(index) => &line[..index],
            None => line,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// P1-03-AC4：`measure` 不读时钟 / 随机 / 环境（源码断言）+ 同一日志两次调用互证。
#[test]
fn p1_03_ac4_measure_reads_no_clock_random_or_env() {
    let dir: PathBuf = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/token_meter");
    assert!(
        dir.is_dir(),
        "the token_meter module directory exists: {dir:?}"
    );
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .expect("read the token_meter module directory")
        .map(|entry| entry.expect("dir entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
        .collect();
    files.sort();
    let names: Vec<String> = files
        .iter()
        .map(|path| path.file_name().unwrap().to_string_lossy().to_string())
        .collect();
    for expected in [
        "mod.rs",
        "estimate.rs",
        "measurement_projection.rs",
        "surface_fold.rs",
        "baseline.rs",
        "replay_cache.rs",
    ] {
        assert!(
            names.iter().any(|name| name == expected),
            "src/token_meter holds {expected}: {names:?}"
        );
    }

    // 自证：注释剥离只丢注释、不动代码（文档里的「不读时钟 / 随机 / 环境」会误伤，必须先剥）。
    assert_eq!(
        strip_comments("// clock\nlet x = 1; // env\n"),
        "\nlet x = 1; "
    );

    let mut code = String::new();
    for path in &files {
        let source = fs::read_to_string(path).expect("read a source file");
        code.push_str(&strip_comments(&source).to_lowercase());
        code.push('\n');
    }
    // 扫描面自证：去注释后的代码里确实有这几块实现（不是空扫）。
    for needle in [
        "pub fn measure",
        "pub fn estimate_message",
        "pub fn advance_measurement",
        "pub fn plan_surface_tokens",
        "pub fn select_baseline",
        "pub const token_meter",
        "chars_per_token",
        "tokenmeasurement",
    ] {
        assert!(
            code.contains(needle),
            "the scanned code holds {needle:?} (the source assertion sees the real module)"
        );
    }
    // 时钟 / 随机 / 环境 / 进程面一律不许出现在 measure 的实现里。
    for forbidden in [
        "std::env",
        "std::time",
        "systemtime",
        "env::var",
        "std::process",
        "rand::",
        "thread_rng",
        "getrandom",
        "instant::now",
        "::now(",
        "uuid",
    ] {
        assert!(
            !code.contains(forbidden),
            "token_meter must not read clocks / randomness / env, found {forbidden:?}"
        );
    }

    // 互证：同一日志两次调用（含一次换实例）逐字段相等。
    let mut stack = MeterStack::mount();
    let (session, _data) = write_rich_log(&stack, "s-ac4-source");
    let first = stack.meter.measure(&session, None).expect("first measure");
    let second = stack.meter.measure(&session, None).expect("second measure");
    assert_same_measurement("same log twice", &first, &second);
    let fresh = stack.remount_meter();
    let third = fresh
        .measure(&session, None)
        .expect("third measure (new instance)");
    assert_same_measurement("same log, new instance", &first, &third);
}
