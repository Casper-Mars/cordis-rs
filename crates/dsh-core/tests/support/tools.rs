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

// ---- T3 追加：钩子 / 守卫 / 审批 / 观察者 / 可编程体夹具 + 结果断言（p105_pipeline / ac1 / ac2 用）----

use std::cell::RefCell;

use cordis_core::Disposer;
use dsh_core::cancel::{CancelReason, CancelToken};
use dsh_core::scope::ScopeKey;
use dsh_core::tools::approval::{ApprovalOutcome, ApprovalPort, ApprovalRequest, APPROVAL};
use dsh_core::tools::execution::{
    PostToolDecision, PreToolDecision, ToolCallContext, ToolExecution,
};
use dsh_core::tools::hooks::{
    ExecuteHook, ExecuteNext, PostNext, PostToolHook, PreNext, PreToolHook, ToolResultObserver,
};
use dsh_core::tools::result::{ToolFault, ToolOutcome, ToolSuccess};
use dsh_core::tools::{ToolGuard, ToolGuardDenial};
use dsh_core::values::{ToolCallId, UserMessage};

/// 调用序列表（钩子 / 守卫 / 审批 / 体往这里记条目；期望序列写死在用例里）。
pub type CallLog = Rc<RefCell<Vec<String>>>;

/// 新的一份调用序列表。
pub fn call_log() -> CallLog {
    Rc::new(RefCell::new(Vec::new()))
}

/// 往序列表记一条。
pub fn log_event(log: &CallLog, event: impl Into<String>) {
    log.borrow_mut().push(event.into());
}

/// 序列表的当前快照。
pub fn log_entries(log: &CallLog) -> Vec<String> {
    log.borrow().clone()
}

/// 内容块的文本序列（文本块取 `text`，非文本块写 `[<type> content]`）。
pub fn content_texts(blocks: &[ContentBlock]) -> Vec<String> {
    blocks
        .iter()
        .map(|block| match block {
            ContentBlock::Text(text) => text.text.clone(),
            other => format!("[{} content]", other.block_type()),
        })
        .collect()
}

/// 断言成功结果（失败时把整个结果打出来）。
pub fn expect_success(outcome: &ToolOutcome) -> &ToolSuccess {
    match outcome {
        ToolOutcome::Success(success) => success,
        other => panic!("expected a success outcome, got {other:?}"),
    }
}

/// 断言失败结果的三件形状：`content` 恰一个 `Error: <message>` 文本块、`failure.message` 逐字、
/// `info`（可省）逐字段、以及**失败结果没有 `value`**（§5.4 / AC2）。
pub fn assert_failure(outcome: &ToolOutcome, message: &str, info: Option<(&str, &str)>) {
    assert!(
        outcome.is_error(),
        "expected a failure outcome, got {outcome:?}"
    );
    assert_eq!(outcome.value(), None, "a failed result has no value");
    let failure = outcome
        .failure()
        .expect("a failure outcome carries its failure");
    assert_eq!(failure.message, message, "failure.message");
    assert!(
        !failure.message.is_empty(),
        "failure.message is never empty (I2)"
    );
    let expected = info.map(|(name, code)| ToolErrorInfo::new(name, code));
    assert_eq!(failure.info, expected, "failure.info");
    let texts = content_texts(outcome.content());
    assert_eq!(
        texts,
        vec![format!("Error: {message}")],
        "the failure content is exactly one `Error: <message>` text block"
    );
}

/// 造一次调用输入（`root_call_id` / `scope` / `session` / `step` 缺省 `None`）。
pub fn call_context(
    id: &str,
    name: &str,
    arguments: JsonValue,
    cancel: &CancelToken,
) -> ToolCallContext {
    ToolCallContext::new(
        ToolCallId::new(id).expect("call id"),
        name,
        arguments,
        cancel.clone(),
    )
}

/// 给一次调用挂作用域（`ToolCallContext.scope`）。
pub fn with_scope(mut call: ToolCallContext, scope: &ScopeKey) -> ToolCallContext {
    call.scope = Some(scope.clone());
    call
}

/// 在 `ctx.tools` 上跑一次 `execute_call`（`ctx` 给根 ctx 或作用域 ctx）。
pub fn run_call(service: &ToolsService, ctx: &Context, call: ToolCallContext) -> ToolOutcome {
    block_on(service.execute_call(ctx, call))
}

/// 可编程体：每次调用先计次、跑一段 `action`（`defer_context` / `conclude_turn` / `cancel` 等），
/// 再回给定的结果（缺省 `{ "echo": "scripted" }`）。
pub struct ScriptedBody {
    calls: Rc<Cell<usize>>,
    action: Rc<dyn Fn(&ToolRunContext)>,
    result: Rc<dyn Fn() -> Result<JsonValue, ToolFailure>>,
}

impl ScriptedBody {
    /// 计次 + 跑 `action` + 回 `{ "echo": "scripted" }` 的体。
    pub fn new(action: impl Fn(&ToolRunContext) + 'static) -> Self {
        Self::returning(action, || Ok(json!({ "echo": "scripted" })))
    }

    /// 计次 + 跑 `action` + 回 `result()` 给的成败。
    pub fn returning(
        action: impl Fn(&ToolRunContext) + 'static,
        result: impl Fn() -> Result<JsonValue, ToolFailure> + 'static,
    ) -> Self {
        Self {
            calls: Rc::new(Cell::new(0)),
            action: Rc::new(action),
            result: Rc::new(result),
        }
    }

    /// 调用计数句柄（每次进体 +1）。
    pub fn calls(&self) -> Rc<Cell<usize>> {
        self.calls.clone()
    }
}

impl ToolBody for ScriptedBody {
    fn call(
        &self,
        _args: Rc<JsonValue>,
        run: ToolRunContext,
    ) -> LocalBoxFuture<'static, Result<JsonValue, ToolFailure>> {
        self.calls.set(self.calls.get() + 1);
        (self.action)(&run);
        let result = (self.result)();
        Box::pin(async move { result })
    }
}

/// 可编程夹具工具（`echo` 输出声明 + [`ScriptedBody`]）。
pub fn scripted_tool(name: &str, body: ScriptedBody) -> ToolDefinition {
    define_tool(
        name,
        "scripted fixture",
        echo_parameters(),
        echo_output(),
        Rc::new(body),
    )
}

/// `tools/pre-execute` 夹具的行为脚本。
#[derive(Debug, Clone)]
pub enum PreScript {
    /// 调 `next()` 把结果返回。
    Next,
    /// 不调 `next()` 直接回 `Allow`。
    Allow,
    /// 不调 `next()` 回 `Deny`（`info` 可省）。
    Deny {
        /// 拒绝理由（模型可见的 `Error: <reason>`）。
        reason: String,
        /// 结构化错误身份（可省）。
        info: Option<ToolErrorInfo>,
    },
    /// 不调 `next()` 回 `Cancel`。
    Cancel,
    /// 不调 `next()` 回 `Ask`。
    Ask {
        /// 审计用的审批理由。
        reason: Option<String>,
        /// 本地化提示文案。
        display_reason: Option<String>,
    },
    /// 调 `next()` 两次（第二次必回 `Invariant`；把第二次的错返回）。
    NextTwice,
}

/// `tools/pre-execute` 夹具：进钩子记一条 `pre:<label>`；`Next` 在 `next()` 回后再记
/// `pre:<label>:after`；自己计调用次数、存它看到的执行视图（B6 用）。
pub struct PreHook {
    label: String,
    log: CallLog,
    script: PreScript,
    calls: Rc<Cell<usize>>,
    seen: Rc<RefCell<Vec<ToolExecution>>>,
}

impl PreHook {
    /// 造一个 pre-execute 钩子夹具。
    pub fn new(label: &str, log: CallLog, script: PreScript) -> Self {
        Self {
            label: label.to_string(),
            log,
            script,
            calls: Rc::new(Cell::new(0)),
            seen: Rc::new(RefCell::new(Vec::new())),
        }
    }

    /// 调用计数句柄。
    pub fn calls(&self) -> Rc<Cell<usize>> {
        self.calls.clone()
    }

    /// 它看到过的执行视图（按调用序）。
    pub fn seen(&self) -> Rc<RefCell<Vec<ToolExecution>>> {
        self.seen.clone()
    }
}

impl PreToolHook for PreHook {
    fn on_pre_execute(
        &self,
        exec: &ToolExecution,
        next: PreNext,
    ) -> LocalBoxFuture<'static, Result<PreToolDecision, ToolFault>> {
        self.calls.set(self.calls.get() + 1);
        self.seen.borrow_mut().push(exec.clone());
        log_event(&self.log, format!("pre:{}", self.label));
        let script = self.script.clone();
        let label = self.label.clone();
        let log = self.log.clone();
        Box::pin(async move {
            match script {
                PreScript::Next => {
                    let decision = next.call().await?;
                    log_event(&log, format!("pre:{label}:after"));
                    Ok(decision)
                }
                PreScript::Allow => Ok(PreToolDecision::Allow),
                PreScript::Deny { reason, info } => Ok(PreToolDecision::Deny { reason, info }),
                PreScript::Cancel => Ok(PreToolDecision::Cancel),
                PreScript::Ask {
                    reason,
                    display_reason,
                } => Ok(PreToolDecision::Ask {
                    reason,
                    display_reason,
                }),
                PreScript::NextTwice => {
                    let _first = next.call().await?;
                    next.call().await
                }
            }
        })
    }
}

/// 闭包版 `tools/pre-execute` 钩子夹具（自定义行为的用例用）。
pub struct FnPreHook<F> {
    func: F,
}

impl<F> PreToolHook for FnPreHook<F>
where
    F: Fn(&ToolExecution, PreNext) -> LocalBoxFuture<'static, Result<PreToolDecision, ToolFault>>
        + 'static,
{
    fn on_pre_execute(
        &self,
        exec: &ToolExecution,
        next: PreNext,
    ) -> LocalBoxFuture<'static, Result<PreToolDecision, ToolFault>> {
        (self.func)(exec, next)
    }
}

/// 造一个闭包版 pre-execute 钩子。
pub fn pre_hook<F>(func: F) -> Rc<dyn PreToolHook>
where
    F: Fn(&ToolExecution, PreNext) -> LocalBoxFuture<'static, Result<PreToolDecision, ToolFault>>
        + 'static,
{
    Rc::new(FnPreHook { func })
}

/// 闭包版 `tools/execute` 包裹层夹具。
pub struct FnExecuteHook<F> {
    func: F,
}

impl<F> ExecuteHook for FnExecuteHook<F>
where
    F: Fn(&ToolExecution, ExecuteNext) -> LocalBoxFuture<'static, Result<ToolOutcome, ToolFault>>
        + 'static,
{
    fn on_execute(
        &self,
        exec: &ToolExecution,
        next: ExecuteNext,
    ) -> LocalBoxFuture<'static, Result<ToolOutcome, ToolFault>> {
        (self.func)(exec, next)
    }
}

/// 造一个闭包版 execute 包裹层。
pub fn execute_hook<F>(func: F) -> Rc<dyn ExecuteHook>
where
    F: Fn(&ToolExecution, ExecuteNext) -> LocalBoxFuture<'static, Result<ToolOutcome, ToolFault>>
        + 'static,
{
    Rc::new(FnExecuteHook { func })
}

/// 记一条 `exec:<label>` 并调 `next()` 的 execute 包裹层（透传）。
pub fn logging_execute_next(label: &str, log: CallLog) -> Rc<dyn ExecuteHook> {
    let label = label.to_string();
    execute_hook(move |_exec, next| {
        log_event(&log, format!("exec:{label}"));
        next.call()
    })
}

/// 记一条 `exec:<label>`、不调 `next()` 直接回给定结果的 execute 包裹层（体零调用）。
pub fn short_circuit_execute(
    label: &str,
    log: CallLog,
    outcome: ToolOutcome,
) -> Rc<dyn ExecuteHook> {
    let label = label.to_string();
    execute_hook(move |_exec, _next| {
        log_event(&log, format!("exec:{label}"));
        let outcome = outcome.clone();
        Box::pin(async move { Ok(outcome) })
    })
}

/// 造一个成功结果（execute 包裹层短路 / 自造结果用）。
pub fn success_outcome(value: JsonValue, content: Vec<ContentBlock>) -> ToolOutcome {
    ToolOutcome::Success(ToolSuccess {
        value,
        content,
        meta: None,
        additional_contexts: Vec::new(),
        concludes_turn: false,
    })
}

/// `tools/post-execute` 夹具的行为脚本。
#[derive(Debug, Clone)]
pub enum PostScript {
    /// 调 `next()`（终端 `Accept{}`）。
    Next,
    /// 不调 `next()` 直接回 `Accept`（`content` / `value` 可省；同给用来测 `InvalidPostDecision`）。
    Accept {
        /// 替换内容块。
        content: Option<Vec<ContentBlock>>,
        /// 替换成功值。
        value: Option<JsonValue>,
        /// 追加到体的上下文之后的上下文。
        additional_contexts: Vec<UserMessage>,
    },
    /// 不调 `next()` 直接回 `Block`。
    Block {
        /// 纠正性反馈（原样即 `content`）。
        feedback: Vec<ContentBlock>,
        /// 结构化错误身份（可省）。
        info: Option<ToolErrorInfo>,
        /// 只留 block 自己的上下文。
        additional_contexts: Vec<UserMessage>,
    },
}

/// `tools/post-execute` 夹具：进钩子记一条 `post:<label>`。
pub struct PostHook {
    label: String,
    log: CallLog,
    script: PostScript,
}

impl PostHook {
    /// 造一个 post-execute 钩子夹具。
    pub fn new(label: &str, log: CallLog, script: PostScript) -> Self {
        Self {
            label: label.to_string(),
            log,
            script,
        }
    }
}

impl PostToolHook for PostHook {
    fn on_post_execute(
        &self,
        _exec: &ToolExecution,
        _outcome: &ToolOutcome,
        next: PostNext,
    ) -> LocalBoxFuture<'static, Result<PostToolDecision, ToolFault>> {
        log_event(&self.log, format!("post:{}", self.label));
        let script = self.script.clone();
        Box::pin(async move {
            match script {
                PostScript::Next => next.call().await,
                PostScript::Accept {
                    content,
                    value,
                    additional_contexts,
                } => Ok(PostToolDecision::Accept {
                    content,
                    value,
                    additional_contexts,
                }),
                PostScript::Block {
                    feedback,
                    info,
                    additional_contexts,
                } => Ok(PostToolDecision::Block {
                    feedback,
                    info,
                    additional_contexts,
                }),
            }
        })
    }
}

/// `tools/result` 观察者夹具：记一条 `result:<label>`、存收到的结果与执行视图；`panicker` 时 panic。
pub struct ObserverHook {
    label: String,
    log: CallLog,
    panicker: bool,
    outcomes: Rc<RefCell<Vec<ToolOutcome>>>,
    execs: Rc<RefCell<Vec<ToolExecution>>>,
}

impl ObserverHook {
    /// 正常观察者（不 panic）。
    pub fn new(label: &str, log: CallLog) -> Self {
        Self::build(label, log, false)
    }

    /// 每次通知都 panic 的观察者（`tools/result` 的失败被隔离）。
    pub fn panicking(label: &str, log: CallLog) -> Self {
        Self::build(label, log, true)
    }

    fn build(label: &str, log: CallLog, panicker: bool) -> Self {
        Self {
            label: label.to_string(),
            log,
            panicker,
            outcomes: Rc::new(RefCell::new(Vec::new())),
            execs: Rc::new(RefCell::new(Vec::new())),
        }
    }

    /// 收到的结果（按通知序）。
    pub fn outcomes(&self) -> Rc<RefCell<Vec<ToolOutcome>>> {
        self.outcomes.clone()
    }

    /// 收到的执行视图（按通知序）。
    pub fn execs(&self) -> Rc<RefCell<Vec<ToolExecution>>> {
        self.execs.clone()
    }
}

impl ToolResultObserver for ObserverHook {
    fn on_result(&self, exec: &ToolExecution, outcome: &ToolOutcome) {
        self.outcomes.borrow_mut().push(outcome.clone());
        self.execs.borrow_mut().push(exec.clone());
        log_event(&self.log, format!("result:{}", self.label));
        if self.panicker {
            panic!("result observer exploded");
        }
    }
}

/// 记一条 `guard:<label>` 并回给定拒绝（`None` = 放行）的守卫夹具。
///
/// `ToolGuard` 是别名 `Rc<dyn Fn(&ToolExecution) -> Option<ToolGuardDenial>>`（T2 落）：「回字符串」
/// 与「回 `{reason, info}`」两种形状在 Rust 里是 `info: None` 与 `info: Some(..)`。
pub fn logging_guard(label: &str, log: CallLog, denial: Option<ToolGuardDenial>) -> ToolGuard {
    let label = label.to_string();
    Rc::new(move |_exec: &ToolExecution| {
        log_event(&log, format!("guard:{label}"));
        denial.clone()
    })
}

/// 审批端口夹具：回一个固定四态、记一条 `approval`、留下收到的请求；可选在 `request` 里触发调用方取消。
pub struct ScriptedApproval {
    outcome: ApprovalOutcome,
    log: CallLog,
    requests: Rc<RefCell<Vec<ApprovalRequest>>>,
    cancel_on_request: Option<CancelToken>,
}

impl ScriptedApproval {
    /// 造一个回固定四态的审批端口夹具（不碰调用方取消令牌）。
    pub fn new(outcome: ApprovalOutcome, log: CallLog) -> Self {
        Self {
            outcome,
            log,
            requests: Rc::new(RefCell::new(Vec::new())),
            cancel_on_request: None,
        }
    }

    /// 同 [`ScriptedApproval::new`]，但 `request` 时也把调用方令牌触发（测「审批取消 + 调用方也取消」）。
    pub fn cancelling(outcome: ApprovalOutcome, log: CallLog, cancel: CancelToken) -> Self {
        Self {
            outcome,
            log,
            requests: Rc::new(RefCell::new(Vec::new())),
            cancel_on_request: Some(cancel),
        }
    }

    /// 收到的请求（按序）。
    pub fn requests(&self) -> Rc<RefCell<Vec<ApprovalRequest>>> {
        self.requests.clone()
    }
}

impl ApprovalPort for ScriptedApproval {
    fn request(&self, request: ApprovalRequest) -> LocalBoxFuture<'static, ApprovalOutcome> {
        self.requests.borrow_mut().push(request);
        log_event(&self.log, "approval");
        if let Some(cancel) = &self.cancel_on_request {
            cancel.cancel(CancelReason::Caller);
        }
        let outcome = self.outcome;
        Box::pin(async move { outcome })
    }
}

/// 把审批端口挂成 `approval` 服务（`ctx.provide(&APPROVAL, …)`）；disposer 摘掉即卸。
pub fn mount_approval(ctx: &Context, port: Rc<dyn ApprovalPort>) -> Disposer {
    ctx.provide(APPROVAL, Rc::new(port))
        .expect("provide approval")
}

// ---- T4 追加：手动时钟（超时用例用；方案 §6.6 / §9.4：用例不依赖真实流逝，不许 sleep）----

use dsh_core::tools::clock::ToolClock;

/// 手动时钟（方案 §6.6 / §9.4）：`now_ms()` 从 0 起，`advance(ms)` 推进；`Clone` 出来的句柄**共享**同一份
/// 读数（用例推进、端口读表，看的是同一个槽）。
#[derive(Debug, Clone, Default)]
pub struct ManualToolClock {
    now_ms: Rc<Cell<u64>>,
}

impl ManualToolClock {
    /// 从 0 起的手动时钟。
    pub fn new() -> Self {
        Self::default()
    }

    /// 推进 `ms` 毫秒（只增不减）。
    pub fn advance(&self, ms: u64) {
        self.now_ms.set(self.now_ms.get() + ms);
    }

    /// 当前读数（与 `ToolClock::now_ms` 同一份）。
    pub fn now_ms(&self) -> u64 {
        self.now_ms.get()
    }

    /// 一个 `Rc<dyn ToolClock>` 句柄（与本体共享读数；端口 / 管线吃这个）。
    pub fn handle(&self) -> Rc<dyn ToolClock> {
        Rc::new(self.clone())
    }
}

impl ToolClock for ManualToolClock {
    fn now_ms(&self) -> u64 {
        self.now_ms.get()
    }
}
