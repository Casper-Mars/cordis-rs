//! 工具侧的测试夹具（T1 建；T3 / T4 在同一文件追加，不另建文件）。
//!
//! 夹具工具四个（方案 §9.1）：成功 / 抛错 / 违约输出 / 慢体；外加步声明夹具与两个公用输出声明。
//! 全是不装插件的纯构造（`define_tool` 链式构造，不查服务、不注册）。

#![allow(dead_code)]

use std::cell::Cell;
use std::future::poll_fn;
use std::rc::Rc;
use std::task::Poll;

use cordis_core::{Context, Fiber, LocalBoxFuture};
use dsh_core::tool_registry_native::NativeToolRegistryPlugin;
use dsh_core::tools::definition::{define_tool, ToolBody, ToolDefinition, ToolOutputDefinition};
use dsh_core::tools::execution::{StepDeclarations, ToolRunContext};
use dsh_core::tools::result::{ToolErrorInfo, ToolFailure};
use dsh_core::tools::service::{ToolChangeListener, ToolsPlugin, ToolsService, TOOLS};
use dsh_core::values::{ContentBlock, JsonObject, TextBlock};
use serde_json::{json, Value as JsonValue};

use super::runtime::{block_on, setup_store_in, StoreHarness};

/// 文本块（`text` 块，无未知字段）。
pub fn text_block(text: impl Into<String>) -> ContentBlock {
    ContentBlock::Text(TextBlock {
        text: text.into(),
        extra: JsonObject::new(),
    })
}

/// 夹具工具的参数 schema：`{ type: object, properties: { text: { type: string } } }`（开集合）。
pub fn echo_parameters() -> JsonValue {
    json!({ "type": "object", "properties": { "text": { "type": "string" } } })
}

/// 夹具工具的成功值 schema：`echo` 必须是字符串，且显式关集合（`additionalProperties: false`）。
pub fn echo_output_schema() -> JsonValue {
    json!({
        "type": "object",
        "properties": { "echo": { "type": "string" } },
        "required": ["echo"],
        "additionalProperties": false
    })
}

/// 夹具工具的输出声明：schema 同 [`echo_output_schema`]；`render` 给两个文本块（`echo: ` + 值），
/// 顺序即渲染顺序（B2 的「合法值 ⇒ 内容块按 `render` 的顺序」）。
pub fn echo_output() -> ToolOutputDefinition {
    ToolOutputDefinition::new(echo_output_schema(), |_args, value| {
        vec![
            text_block("echo: "),
            text_block(
                value
                    .get("echo")
                    .and_then(JsonValue::as_str)
                    .unwrap_or_default()
                    .to_string(),
            ),
        ]
    })
}

/// 成功夹具：把参数里的 `text`（缺省空串）回显成 `{ "echo": "<text>" }`。
#[derive(Debug, Default)]
pub struct SuccessBody;

impl ToolBody for SuccessBody {
    fn call(
        &self,
        args: Rc<JsonValue>,
        _run: ToolRunContext,
    ) -> LocalBoxFuture<'static, Result<JsonValue, ToolFailure>> {
        let text = args
            .get("text")
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_string();
        Box::pin(async move { Ok(json!({ "echo": text })) })
    }
}

/// 抛错夹具：回给定的 `ToolFailure`（体自己抛的失败原样落成失败结果）。
#[derive(Debug, Clone)]
pub struct FailingBody {
    failure: ToolFailure,
}

impl FailingBody {
    /// 回指定失败。
    pub fn new(failure: ToolFailure) -> Self {
        Self { failure }
    }

    /// 缺省失败：消息 `boom`，错误身份 `{ name: "ToolBoomError", code: "E_TOOL_BOOM" }`。
    pub fn boom() -> Self {
        Self {
            failure: ToolFailure::with_info(
                "boom",
                ToolErrorInfo::new("ToolBoomError", "E_TOOL_BOOM"),
            ),
        }
    }
}

impl ToolBody for FailingBody {
    fn call(
        &self,
        _args: Rc<JsonValue>,
        _run: ToolRunContext,
    ) -> LocalBoxFuture<'static, Result<JsonValue, ToolFailure>> {
        let failure = self.failure.clone();
        Box::pin(async move { Err(failure) })
    }
}

/// 违约输出夹具：回一个不合 `echo_output_schema` 的值（`{ "echo": 1 }`）。
#[derive(Debug, Default)]
pub struct InvalidOutputBody;

impl ToolBody for InvalidOutputBody {
    fn call(
        &self,
        _args: Rc<JsonValue>,
        _run: ToolRunContext,
    ) -> LocalBoxFuture<'static, Result<JsonValue, ToolFailure>> {
        Box::pin(async move { Ok(json!({ "echo": 1 })) })
    }
}

/// 慢体夹具：先让出（`Pending`）`pending_polls` 次再回成功 `{ "echo": "slow" }`。
/// `polls` 计数每次 poll 加一（用例可在两次轮询之间推进时钟 / 触发取消）。
#[derive(Debug, Clone)]
pub struct SlowBody {
    pending_polls: usize,
    polls: Rc<Cell<usize>>,
}

impl SlowBody {
    /// 让出 `pending_polls` 次。
    pub fn new(pending_polls: usize) -> Self {
        Self {
            pending_polls,
            polls: Rc::new(Cell::new(0)),
        }
    }

    /// 轮询计数句柄（每次 poll 加一）。
    pub fn polls(&self) -> Rc<Cell<usize>> {
        self.polls.clone()
    }
}

impl ToolBody for SlowBody {
    fn call(
        &self,
        _args: Rc<JsonValue>,
        _run: ToolRunContext,
    ) -> LocalBoxFuture<'static, Result<JsonValue, ToolFailure>> {
        let remaining = Rc::new(Cell::new(self.pending_polls));
        let polls = self.polls.clone();
        Box::pin(poll_fn(move |cx| {
            polls.set(polls.get() + 1);
            if remaining.get() == 0 {
                Poll::Ready(Ok(json!({ "echo": "slow" })))
            } else {
                remaining.set(remaining.get() - 1);
                cx.waker().wake_by_ref();
                Poll::Pending
            }
        }))
    }
}

/// 成功夹具工具（`echo` 输出声明 + [`SuccessBody`]）。
pub fn success_tool(name: &str) -> ToolDefinition {
    define_tool(
        name,
        "success fixture",
        echo_parameters(),
        echo_output(),
        Rc::new(SuccessBody),
    )
}

/// 抛错夹具工具（失败由参数给定）。
pub fn failing_tool(name: &str, failure: ToolFailure) -> ToolDefinition {
    define_tool(
        name,
        "failing fixture",
        echo_parameters(),
        echo_output(),
        Rc::new(FailingBody::new(failure)),
    )
}

/// 抛错夹具工具（缺省 `boom` 失败）。
pub fn boom_tool(name: &str) -> ToolDefinition {
    define_tool(
        name,
        "failing fixture",
        echo_parameters(),
        echo_output(),
        Rc::new(FailingBody::boom()),
    )
}

/// 违约输出夹具工具（回 `{ "echo": 1 }`，不合成功值 schema）。
pub fn invalid_output_tool(name: &str) -> ToolDefinition {
    define_tool(
        name,
        "invalid-output fixture",
        echo_parameters(),
        echo_output(),
        Rc::new(InvalidOutputBody),
    )
}

/// 慢体夹具工具（让出 `pending_polls` 次后成功）。
pub fn slow_tool(name: &str, pending_polls: usize) -> ToolDefinition {
    define_tool(
        name,
        "slow fixture",
        echo_parameters(),
        echo_output(),
        Rc::new(SlowBody::new(pending_polls)),
    )
}

/// 步声明夹具：按给定条目造一份 `StepDeclarations`（声明序保留；同一个 `Rc` 才算「声明了这一份」）。
pub fn step_declarations(entries: Vec<Rc<ToolDefinition>>) -> Rc<StepDeclarations> {
    Rc::new(StepDeclarations::new(entries))
}

// ---- 服务骨架与变更监听夹具（T2 追加；T3 / T4 在同一文件继续追加）----

/// 只装好 `tools` 服务（**没有根**）的骨架：`ctx.sessionData` + `ctx.sessions` + `ctx.tools`。
pub struct ToolsBase {
    /// 根上下文。
    pub root: Context,
    /// 会话骨架（`sessionData` + `sessions`）。
    pub store: StoreHarness,
    /// `ctx.tools` 服务。
    pub tools: Rc<ToolsService>,
    /// `tools` 插件 fiber。
    pub tools_fiber: Fiber,
}

/// `sessions` + `tools` + `native` 三插件的骨架（方案 §9.1 的 `tools_harness()`）。
pub struct ToolsHarness {
    /// 根上下文。
    pub root: Context,
    /// 会话骨架（`sessionData` + `sessions`）。
    pub store: StoreHarness,
    /// `ctx.tools` 服务。
    pub tools: Rc<ToolsService>,
    /// `tools` 插件 fiber。
    pub tools_fiber: Fiber,
    /// `native-tool-registry` 插件 fiber（卸载它 = 卸载根）。
    pub native_fiber: Fiber,
}

/// 原生根插件的配置值：`None` = 省略 `allow`（全给）；`Some([])` = 一个不给；`Some(list)` = 名单。
pub fn native_config(allow: Option<Vec<&str>>) -> JsonValue {
    match allow {
        None => JsonValue::Null,
        Some(names) => json!({ "allow": names }),
    }
}

/// 起 `sessions` + `tools` 两个插件（**不装根**；`get` / `get_all` 回 `RegistryUnavailable`）。
pub fn tools_base() -> ToolsBase {
    let root = Context::root();
    let store = setup_store_in(&root);
    let tools_fiber = root
        .plugin(ToolsPlugin, JsonValue::Null)
        .expect("load tools plugin");
    block_on(tools_fiber.await_settled()).expect("tools plugin active");
    let tools = root.get(&TOOLS).expect("tools service");
    ToolsBase {
        root,
        store,
        tools,
        tools_fiber,
    }
}

/// 在给定骨架上装原生根插件（`allow` 省略 / 空 / 名单三种语义都走这里），返回它的 fiber。
pub fn load_native_root(base: &ToolsBase, allow: Option<Vec<&str>>) -> Fiber {
    let native_fiber = base
        .root
        .plugin(NativeToolRegistryPlugin, native_config(allow))
        .expect("load native-tool-registry plugin");
    block_on(native_fiber.await_settled()).expect("native tool registry plugin active");
    native_fiber
}

/// `tools_harness()`：`sessions` + `tools` + `native`（`allow` 省略 = 全给）。
pub fn tools_harness() -> ToolsHarness {
    tools_harness_with_allow(None)
}

/// `tools_harness_with_allow(allow)`：`allow` 省略 / `Some(vec![])` / `Some(list)`。
pub fn tools_harness_with_allow(allow: Option<Vec<&str>>) -> ToolsHarness {
    let base = tools_base();
    let native_fiber = load_native_root(&base, allow);
    ToolsHarness {
        root: base.root,
        store: base.store,
        tools: base.tools,
        tools_fiber: base.tools_fiber,
        native_fiber,
    }
}

/// `tools/change` 的计数监听夹具（每次通知 +1）。
#[derive(Debug, Default)]
pub struct CountingChangeListener {
    count: Rc<Cell<usize>>,
}

impl CountingChangeListener {
    /// 新的一份计数监听（计数从 0 起）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 当前计数。
    pub fn count(&self) -> usize {
        self.count.get()
    }
}

impl ToolChangeListener for CountingChangeListener {
    fn on_change(&self) {
        self.count.set(self.count.get() + 1);
    }
}

/// 每次通知都 panic 的监听夹具（`tools/change` 的监听失败只记 warn、不回滚贡献）。
#[derive(Debug, Default)]
pub struct PanickingChangeListener;

impl ToolChangeListener for PanickingChangeListener {
    fn on_change(&self) {
        panic!("change listener exploded");
    }
}

/// 把夹具工具包成 `Rc<ToolDefinition>`（注册面吃 `Rc<ToolDefinition>`）。
pub fn rc_tool(name: &str) -> Rc<ToolDefinition> {
    Rc::new(success_tool(name))
}
