//! **准入**（方案 v1.5 §6.7 的第 1–6 步；上游 `agent.ts` 的 `preStep`）。
//!
//! 从 `driver/mod.rs` 拆出来（结构评审的返工：`pre_step` 与 `mod.rs` 的 **turn 循环**是两个职责，按
//! `遗留登记 §1 债-2` 的「出现第二个职责就拆」拆成 `driver/pre_step.rs`；拆完 `driver/mod.rs` 从 777 行
//! 降到约 650 行）。**纯搬运、行为一字未改**：`run_turn` 的 `pre_step` 调用、
//! `PreStep::Reject` / `PreStep::Enter` 的两种结果、链尾默认（`enter(claimed [+ project(sections)])`）
//! 都在这里；可见性只在四处从私有变成 `pub(super)`（`PreStep` / `EnteredStep` / `into_parts` / `pre_step`）。
//!
//! 步骤：claim → `model.current()` → `StepDeclarations`（只此一次，重试不重捕）→ `system_prompt.assemble`
//! → 链尾 `project(sections)` → `agent/pre-step`（waterfall）。取消检查两处（assemble 之后、
//! waterfall 之后；上游的 `throwIfAborted`）。

use super::*;

/// 一次准入的产物：否决，或进入这一步（带装配面与上下文）。
pub(super) enum PreStep {
    /// `agent/pre-step` 否决。
    Reject,
    /// 进入这一步（装箱：`EnteredStep` 装得下装配面与两个夹具，`Reject` 一个字节都不带）。
    Enter(Box<EnteredStep>),
}

/// 进入这一步要用的东西（装配面 / 装配上下文 / 消息 / 是否开新系列 / **准入期捕获的选择与声明**）。
///
/// 选择与逐步声明在 `pre_step` 里捕获一次，**直接随这里交出去**（上游 `PreparedStep` 也是把它们挂在
/// 同一个对象上）—— 不再从装配上下文的扩展袋里读回来，所以没有 `expect` / panic 点。
pub(super) struct EnteredStep {
    messages: Vec<UserMessage>,
    starts_request_series: bool,
    assembly: PromptAssembly,
    assemble_ctx: AssembleContext,
    selection: ModelSelection,
    declarations: Rc<StepDeclarations>,
}

impl EnteredStep {
    pub(super) fn into_parts(
        self,
    ) -> (
        Vec<UserMessage>,
        bool,
        PromptAssembly,
        AssembleContext,
        ModelSelection,
        Rc<StepDeclarations>,
    ) {
        (
            self.messages,
            self.starts_request_series,
            self.assembly,
            self.assemble_ctx,
            self.selection,
            self.declarations,
        )
    }
}

/// 准入（上游 `preStep`）：claim → model.current → StepDeclarations → assemble → `agent/pre-step`。
///
/// 链尾默认（上游的同形）：`renderContextSections(assembly)` → `project(sections)` → 有快照就接在认领的
/// 消息后面。**取消检查**在 assemble 之后与 waterfall 之后各一次（上游两处 `throwIfAborted`）。
///
/// # 例外
///
/// `AgentFailure` 是 T1 的值类型（`LlmFailure` 含 168 字节），不为 clippy 的阈值改签名。
#[allow(clippy::result_large_err)]
pub(super) async fn pre_step(
    core: &Rc<DriverCore>,
    turn: u64,
    step: u64,
    target: InboxTarget,
    token: &CancelToken,
) -> Result<PreStep, AgentFailure> {
    let claimed = core.inbox.claim(target, turn);
    if token.is_cancelled() {
        return Err(AgentFailure::unknown(
            "cancelled before the step was proposed",
        ));
    }
    // 2. selection = model.current()（没有 ⇒ `has no provider/model`，上游文案）。
    let selection = match core.model.current() {
        Ok(Some(selection)) => selection,
        Ok(None) => {
            return Err(AgentFailure::unknown(format!(
                "agent \"{}\" has no provider/model: set AgentOptions.provider and AgentOptions.model or record a model selection",
                core.session.id()
            )))
        }
        Err(err) => return Err(AgentFailure::unknown(error_text(&err))),
    };
    // 3. 逐步声明：只捕获一次（重试不重捕）。
    let declarations = match core.services.tools.get_all(core.scope.as_ref()) {
        Ok(entries) => Rc::new(StepDeclarations::new(entries)),
        Err(fault) => {
            return Err(AgentFailure::unknown(format!(
                "cannot read the tool registry: {fault}"
            )))
        }
    };
    // 4. 装配。
    let assemble_ctx = assemble_context(core, token, &selection, &declarations);
    let assembly = match core.services.system_prompt.assemble(&assemble_ctx) {
        Ok(assembly) => assembly,
        Err(fault) => {
            return Err(AgentFailure::unknown(format!(
                "system prompt assembly failed: {fault}"
            )))
        }
    };
    if token.is_cancelled() {
        return Err(AgentFailure::unknown("cancelled after the prompt assembly"));
    }
    // 5. 链尾默认：`project(sections)`（有变化才有一条快照）。
    let sections = match runtime_context::sections_of(&assembly) {
        Ok(sections) => sections,
        Err(err) => return Err(AgentFailure::unknown(error_text(&err))),
    };
    let context = match runtime_context::project(&core.session, &sections) {
        Ok(context) => context,
        Err(err) => return Err(AgentFailure::unknown(error_text(&err))),
    };
    let decision = {
        let Some(events) = core.events() else {
            return Err(AgentFailure::unknown("the agent handle is not bound"));
        };
        let terminal = default_pre_step_terminal(context);
        events
            .waterfall_pre_step(
                claimed,
                turn,
                step,
                token.clone(),
                selection.clone(),
                terminal,
            )
            .await
    };
    if token.is_cancelled() {
        return Err(AgentFailure::unknown(
            "cancelled after the pre-step waterfall",
        ));
    }
    match decision {
        PreStepDecision::Reject => Ok(PreStep::Reject),
        PreStepDecision::Enter {
            messages,
            starts_request_series,
        } => Ok(PreStep::Enter(Box::new(EnteredStep {
            messages,
            starts_request_series,
            assembly,
            assemble_ctx,
            selection,
            declarations,
        }))),
    }
}

/// 一次装配的上下文：会话 / 作用域 / 取消 + 两个扩展（`ModelSelection` 与 `StepDeclarations`）。
fn assemble_context(
    core: &Rc<DriverCore>,
    token: &CancelToken,
    selection: &ModelSelection,
    declarations: &Rc<StepDeclarations>,
) -> AssembleContext {
    let mut context = AssembleContext::new().with_session(Rc::clone(&core.session));
    if let Some(scope) = &core.scope {
        context = context.with_scope(scope.clone());
    }
    context
        .with_cancel(token.clone())
        .with_extension::<ModelSelection>(Rc::new(selection.clone()))
        .with_extension::<StepDeclarations>(Rc::clone(declarations))
}

/// `agent/pre-step` 的链尾默认（上游 `agent.ts` 的 terminal）：`enter(claimed [+ project(sections)])`。
fn default_pre_step_terminal(context: Option<UserMessage>) -> PreStepTerminal {
    Rc::new(move |payload: &PreStepPayload| {
        let mut messages = payload.messages.clone();
        if let Some(context) = &context {
            messages.push(context.clone());
        }
        Box::pin(async move { PreStepDecision::enter(messages) })
    })
}
