//! DeepSeek 适配器的用例夹具（P1-03 / T4）：消息与请求构造、Messages 事件脚本、计数 sink 与
//! 脚本化 provider。
//!
//! 复用 T3 的 `ScriptedTransport`（[`super::transport`]），不另造传输；这里只补 T4 自己的那一半：
//! 消息 / 请求 / 事件的构造，以及 `DeepSeekProvider` 的测试实现。

use std::cell::RefCell;
use std::rc::Rc;

use dsh_core::llm::transport::Transport;
use dsh_core::llm::{ChunkSink, GenerateRequest, LlmError, RequestMessage, StreamChunk};
use dsh_core::llm_deepseek::serialize::serialize;
use dsh_core::llm_deepseek::{
    resolve_options, DeepSeekCatalogModel, DeepSeekConnection, DeepSeekOptions, DeepSeekProvider,
    RequestAuth,
};
use dsh_core::values::{
    ContentBlock, FileBlock, ImageBlock, Message, MessageId, MessageRole, MessageSource,
    ReasoningBlock, TextBlock, ToolCallBlock, ToolCallId,
};
use serde_json::{json, Map as JsonMap, Value as JsonValue};

/// 用例里用的模型 id（上游 `helpers.ts` 的 `MODEL`）。
pub const MODEL: &str = "deepseek-v4-flash";

/// 用例里的 provider 路由键（上游同）。
pub const PROVIDER: &str = "deepseek-official";

/// 一个 text 块。
pub fn text(value: &str) -> ContentBlock {
    ContentBlock::Text(TextBlock {
        text: value.to_string(),
        extra: JsonMap::new(),
    })
}

/// 一个 reasoning 块。
pub fn reasoning(value: &str) -> ContentBlock {
    ContentBlock::Reasoning(ReasoningBlock {
        text: value.to_string(),
        extra: JsonMap::new(),
    })
}

/// 一个 tool-call 块。
pub fn call(id: &str) -> ContentBlock {
    call_with(id, "{\"path\":\"a\"}")
}

/// 一个带指定参数文本的 tool-call 块（工具名恒 `read`）。
pub fn call_with(id: &str, arguments: &str) -> ContentBlock {
    ContentBlock::ToolCall(ToolCallBlock {
        id: ToolCallId::new(id).expect("call id"),
        name: "read".to_string(),
        arguments: arguments.to_string(),
        extra: JsonMap::new(),
    })
}

/// 一个 image 块（本期不支持：请求里出现就 `UNSUPPORTED_CONTENT`）。
pub fn image() -> ContentBlock {
    ContentBlock::Image(ImageBlock {
        attachment: json!({ "attachmentId": "sha256:aaaa", "mediaType": "image/png" }),
        offloaded: None,
        extra: JsonMap::new(),
    })
}

/// 一个 file 块（本期不支持）。
pub fn file() -> ContentBlock {
    ContentBlock::File(FileBlock {
        attachment: json!({ "attachmentId": "sha256:bbbb" }),
        extra: JsonMap::new(),
    })
}

fn message(
    id: &str,
    role: MessageRole,
    content: Vec<ContentBlock>,
    source: MessageSource,
) -> Message {
    Message {
        id: MessageId::new(id).expect("message id"),
        role,
        content,
        source,
        tool_call_id: None,
        is_error: None,
        extra: JsonMap::new(),
    }
}

/// 一条 durable 的 user 消息（`source.kind = user`）。
pub fn user(value: &str) -> Message {
    user_content(vec![text(value)])
}

/// 一条内容自定义的 user 消息。
pub fn user_content(content: Vec<ContentBlock>) -> Message {
    message(
        "user",
        MessageRole::User,
        content,
        MessageSource::of_kind("user").expect("source"),
    )
}

/// 一条 assistant 消息（`source = model / deepseek-official / MODEL`，不带 replay）。
pub fn assistant(content: Vec<ContentBlock>) -> Message {
    assistant_with_replay(content, None)
}

/// 一条带（或不带）原生 replay 信封的 assistant 消息。
pub fn assistant_with_replay(content: Vec<ContentBlock>, replay: Option<JsonValue>) -> Message {
    let mut fields = JsonMap::new();
    fields.insert("provider".into(), json!("deepseek-official"));
    fields.insert("model".into(), json!(MODEL));
    if let Some(replay) = replay {
        fields.insert("replayState".into(), replay);
    }
    message(
        "assistant",
        MessageRole::Assistant,
        content,
        MessageSource::new("model", fields).expect("source"),
    )
}

/// 一条 developer 消息（`source.kind = tool-registry`）。
pub fn developer(content: Vec<ContentBlock>) -> Message {
    message(
        "developer",
        MessageRole::Developer,
        content,
        MessageSource::of_kind("tool-registry").expect("source"),
    )
}

/// 一条 system 消息（`source.kind = system-prompt`）。
pub fn system(value: &str) -> Message {
    system_content(vec![text(value)])
}

/// 一条内容自定义的 system 消息。
pub fn system_content(content: Vec<ContentBlock>) -> Message {
    message(
        "system",
        MessageRole::System,
        content,
        MessageSource::of_kind("system-prompt").expect("source"),
    )
}

/// 一条 tool 结果消息（`role = tool` + `toolCallId` + 可选 `isError`）。
pub fn tool_result(
    entry_call_id: &str,
    content: Vec<ContentBlock>,
    is_error: Option<bool>,
) -> Message {
    let mut fields = JsonMap::new();
    fields.insert("callId".into(), json!(entry_call_id));
    let mut message = message(
        "tool",
        MessageRole::Tool,
        content,
        MessageSource::new("tool", fields).expect("source"),
    );
    message.tool_call_id = Some(ToolCallId::new(entry_call_id).expect("call id"));
    message.is_error = is_error;
    message
}

/// 一次请求（`provider = deepseek-official`、`model = MODEL`、消息按顺序）。
pub fn request(messages: Vec<RequestMessage>) -> GenerateRequest {
    let mut request = GenerateRequest::new(PROVIDER, MODEL);
    request.messages = messages;
    request
}

/// durable 消息列表 → `RequestMessage` 列表。
pub fn durable(messages: Vec<Message>) -> Vec<RequestMessage> {
    messages.into_iter().map(RequestMessage::Message).collect()
}

/// 一次只带用户输入的请求（`RequestMessage::UserInput`）。
pub fn request_only_user_input(content: Vec<ContentBlock>) -> RequestMessage {
    RequestMessage::UserInput { content }
}
/// 缺省连接（全缺省：官方端点 + 两个内置模型 + 缺省重试策略）。
///
/// 走 `DeepSeekConnection::public_default()` 这一条公开面（T5 的 provider 起步用的就是它）。
pub fn connection() -> DeepSeekConnection {
    DeepSeekConnection::public_default().expect("default connection")
}

/// 带 `systemPromptUpdate = in-history` 的目录的能力连接（native 系统更新用例用）。
pub fn capable_connection() -> DeepSeekConnection {
    resolve_options(&DeepSeekOptions {
        models: Some(vec![DeepSeekCatalogModel {
            id: MODEL.to_string(),
            name: None,
            description: None,
            context_window: None,
            max_tokens: None,
            system_prompt_update: Some("in-history".to_string()),
            tool_update: None,
        }]),
        ..DeepSeekOptions::default()
    })
    .expect("capable connection")
}

/// 只带一个模型的连接（`model` + 可选字段）。
pub fn connection_with_model(model: DeepSeekCatalogModel) -> DeepSeekConnection {
    resolve_options(&DeepSeekOptions {
        models: Some(vec![model]),
        ..DeepSeekOptions::default()
    })
    .expect("connection with model")
}

/// 序列化一次请求，成功时回 JSON（失败就 panic —— 只用在不该失败的用例里）。
pub fn body_of(request: &GenerateRequest, connection: &DeepSeekConnection) -> JsonValue {
    let mut degrades: Vec<String> = Vec::new();
    let body = serialize(request, connection, &mut |reason| {
        degrades.push(reason.to_string())
    })
    .unwrap_or_else(|err| panic!("expected a serialized request, got: {err}"));
    body.to_json()
}

/// 序列化一次请求并断言被拒，回错误（工具 / 块 / 配对 / 档位四类拒绝面用）。
pub fn body_rejects(request: &GenerateRequest, connection: &DeepSeekConnection) -> LlmError {
    let mut degrades: Vec<String> = Vec::new();
    match serialize(request, connection, &mut |reason| {
        degrades.push(reason.to_string())
    }) {
        Ok(body) => panic!("expected a rejection, got: {}", body.to_json()),
        Err(err) => err,
    }
}

/// 序列化一次请求并收集降级回调里的原因（replay 降级用例用）。
pub fn body_with_degrades(
    request: &GenerateRequest,
    connection: &DeepSeekConnection,
) -> (JsonValue, Vec<String>) {
    let mut degrades: Vec<String> = Vec::new();
    let body = serialize(request, connection, &mut |reason| {
        degrades.push(reason.to_string())
    })
    .unwrap_or_else(|err| panic!("expected a serialized request, got: {err}"));
    (body.to_json(), degrades)
}

/// 收 chunk 的 sink（用例断言事件序用）。
#[derive(Debug, Default)]
pub struct VecSink {
    /// 收到的 chunk（按到达顺序）。
    pub chunks: Vec<StreamChunk>,
}

impl ChunkSink for VecSink {
    fn chunk(&mut self, chunk: StreamChunk) -> Result<(), LlmError> {
        self.chunks.push(chunk);
        Ok(())
    }
}

/// `helpers.ts` 的 `start`：`message_start`（usage = 12 / 1）。
pub fn start_event() -> JsonValue {
    json!({
        "type": "message_start",
        "message": { "id": "msg_1", "model": MODEL, "usage": { "input_tokens": 12, "output_tokens": 1 } }
    })
}

/// `helpers.ts` 的 `end(reason)`：`message_delta`（usage = 5）+ `message_stop`。
pub fn end_events(reason: &str) -> Vec<JsonValue> {
    vec![
        json!({ "type": "message_delta", "delta": { "stop_reason": reason }, "usage": { "output_tokens": 5 } }),
        json!({ "type": "message_stop" }),
    ]
}

/// `helpers.ts` 的 `textEvents`：一段 text 块 + 默认 `end_turn`。
pub fn text_events() -> Vec<JsonValue> {
    let mut events = vec![
        start_event(),
        json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "text", "text": "" } }),
        json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": "Hello 世界" } }),
        json!({ "type": "content_block_stop", "index": 0 }),
    ];
    events.extend(end_events("end_turn"));
    events
}

/// 一串事件 → SSE 文本（`event: <type>` + `data: <json>` + 空行，与 `helpers.ts#sse` 同形）。
pub fn sse_text(events: &[JsonValue]) -> String {
    let mut output = String::new();
    for event in events {
        let event_type = event
            .get("type")
            .and_then(JsonValue::as_str)
            .unwrap_or("message");
        output.push_str(&format!("event: {event_type}\n"));
        output.push_str(&format!("data: {event}\n\n"));
    }
    output
}

/// 一份 replay 信封的 JSON（`blocks` 是 (块类型, 签名) 的列表；签名 `None` 就不出现该键）。
pub fn replay_json(model: &str, blocks: &[(&str, Option<&str>)]) -> JsonValue {
    let blocks_json: Vec<JsonValue> = blocks
        .iter()
        .map(|(block_type, signature)| {
            let mut object = JsonMap::new();
            object.insert("type".into(), json!(block_type));
            if let Some(signature) = signature {
                object.insert("signature".into(), json!(signature));
            }
            JsonValue::Object(object)
        })
        .collect();
    json!({
        "response": { "kind": "deepseek-messages", "version": 1, "model": model },
        "blocks": blocks_json,
    })
}

/// 脚本化 provider（凭据头固定为 `x-api-key: test-key`；连接由用例给）。
pub struct TestProvider {
    connection: DeepSeekConnection,
    auth: Option<RequestAuth>,
    degrades: RefCell<Vec<String>>,
}

impl TestProvider {
    /// 用连接造一个 provider（有凭据：`x-api-key: test-key`）。
    pub fn new(connection: DeepSeekConnection) -> Self {
        TestProvider {
            connection,
            auth: Some(RequestAuth::new(vec![(
                "x-api-key".to_string(),
                "test-key".to_string(),
            )])),
            degrades: RefCell::new(Vec::new()),
        }
    }

    /// 无凭据的 provider（`resolve_auth` 回 `Ok(None)` ⇒ 适配器报 `missing_credential`）。
    pub fn without_credential(connection: DeepSeekConnection) -> Self {
        TestProvider {
            connection,
            auth: None,
            degrades: RefCell::new(Vec::new()),
        }
    }

    /// 收到的降级诊断（replay 用例用）。
    pub fn degrades(&self) -> Vec<String> {
        self.degrades.borrow().clone()
    }
}

impl DeepSeekProvider for TestProvider {
    fn connection(&self) -> DeepSeekConnection {
        self.connection.clone()
    }

    fn resolve_auth(
        &self,
        _connection: &DeepSeekConnection,
        _endpoint: &str,
    ) -> Result<Option<RequestAuth>, LlmError> {
        Ok(self.auth.clone())
    }

    fn on_replay_degrade(&self, detail: &dsh_core::llm_deepseek::ReplayDegrade) {
        self.degrades.borrow_mut().push(detail.reason.clone());
    }
}

/// 造一个适配器（传输 + 测试 provider）。
pub fn adapter(
    transport: Rc<dyn Transport>,
    provider: Rc<TestProvider>,
) -> dsh_core::llm_deepseek::DeepSeekAdapter {
    dsh_core::llm_deepseek::DeepSeekAdapter::new(transport, provider)
}
