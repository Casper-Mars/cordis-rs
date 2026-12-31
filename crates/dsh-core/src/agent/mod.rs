//! `agent`：Agent 契约面（P1-06 / T1；方案 **v1.3** 的 §4.1 行 / §5.3 / §5.4 / §6.1–§6.3 / §6.5 / §6.14 / §7.1）。
//!
//! | 文件 | 内容 |
//! |---|---|
//! | [`values`] | 值层：`AgentOptions`（**纯数据快照**）/ `LiveOptions` / `ModelSelection` / `AgentStatus` / `PreStepDecision` / `RequestFinishAction` + `RequestFinishPayload` / `AssistantStreamFrame` / `AgentCancelCause` / `AgentFailure` / 两个投影的值形态 / inbox 的队列名与 `AgentInbox` 契约 / 执行器端口 `AgentSpawner` + `AGENT_SPAWNER` |
//! | [`events`] | `agent/*` 的产品层钩子链 [`AgentEventChain`]（三个派发模式 + 9 条注册面，**加性**补 `on_assistant_stream`）、事件声明的载荷与名字常量、融合派发器 [`agent_events`]、提示词装配入口 [`assemble_context_for`] |
//! | [`face`] | 契约面 [`AgentFace`]（15 个方法）+ [`Agent`] = `Rc<dyn AgentFace>` + [`agents_same`]（契约层：值层只引它、注册表转出它） |
//! | [`registry`] | 服务键 [`AGENTS`]（`agents`）与 [`AgentRegistry`]（`create` / `resume` / `create_from_data` / `get` / `list` / `enter` / `announce` / `set_factory` / `track_handle` / `status_of` / `set_agent_status` / `turn_boundary_of`）、`AgentHandle`（幂等 `dispose`）、`AgentFactory` + `AgentStartRequest`、`AgentStatusCell`（状态位由注册表持有） |
//! | [`model_selection`] | [`AgentModel`]（`current` / `select`）、`modelSelection` v3 投影定义、`model_switch_notice` |
//! | [`projection`] | `turnBoundary` v2 投影定义与纯 fold |
//! | [`consumed_work`] | `fold_consumed_work`（消耗工作的账） |
//!
//! ## 边界（方案 §4.2 规则 1 / 2）
//!
//! - **`agent` 不 `use` 驱动层模块**：`agent` 是契约层（值 + 事件链 + 注册表 / 句柄 / 生命周期 + 模型选择），
//!   驱动（turn / step / inbox）在驱动层（T2 / T3）；用例 `p106_b1_registry_create_get_list` 里的
//!   源码断言看住这条。`inbox()` 因此回契约层的 `AgentInbox`（`LoopInbox` 实现它），不引驱动类型。
//! - **不新增 `ErrorCode`**（`error.rs` 的 37 条一行不改）：失败沿用 P1-01 的码，映射表在 [`values`] 的
//!   模块文档。
//! - **投影只定义、不注册**（方案 §4.6 末两行）：`turnBoundary` / `modelSelection` 的**注册**归
//!   驱动层的硬化模块（T3）；本模块给纯 fold 与定义工厂。
//! - **`agent/*` 走产品层钩子链，不走内核事件总线**（D-P1-06-02）：`cordis-core` 的 `ctx.on` 收不到它们。
//! - **契约面是 trait（可替换）**（§0 第 6 条 / §6.14）：`Agent` 是 `Rc<dyn AgentFace>`，默认驱动
//!   （驱动层的 `ReactLoopAgent`）只是它的一个实现；换 driver = 换 `AgentFactory`（`set_factory`）。
//! - **未落地的面（由 T3 断言）**：真 turn / step 的写入序、`agent/pre-step` 准入、活动归属的真实生产者
//!   （驱动层）不在本模块；用例里 B5 / B7 / B9 的「活动」是替身活动体
//!   （`tests/support/diy_driver.rs` 的 `run_minimal_turn`），被验的是注册表 / 状态位 / 事件链这些产品侧件；
//!   真生产序由 T3 断言。
//! - **监听者生命期**：事件链的每个 `on_*` 走 `ctx.effect` 挂到注册方 fiber 上 —— 卸载 / HMR 重载自动摘除；
//!   `set_factory` 同理（卸载时先停活句柄、逐个等收敛、再摘工厂）。

pub mod consumed_work;
pub mod events;
pub mod face;
pub mod model_selection;
pub mod projection;
pub mod registry;
pub mod values;

pub use consumed_work::{
    accounts_for_claim, fold_consumed_work, fold_consumed_work_for_event, ConsumedWork,
    ConsumedWorkFoldState,
};
pub use events::{
    agent_events, assemble_context_for, AgentCreated, AgentDisposed, AgentErrorEvent,
    AgentEventChain, AgentEvents, AgentInboxEvent, AgentStatusEvent, AgentStreamPayload,
    InboxEvent, Next, PreStepPayload, PreStepTerminal, RequestFinishTerminal, RequestPayload,
    RequestTerminal, TurnStopping, AGENT_ASSISTANT_STREAM_EVENT, AGENT_CREATED_EVENT,
    AGENT_DISPOSED_EVENT, AGENT_ERROR_EVENT, AGENT_INBOX_CLAIMED_EVENT,
    AGENT_INBOX_DISCARDED_EVENT, AGENT_INBOX_INSERTED_EVENT, AGENT_PAUSED_EVENT,
    AGENT_PRE_STEP_EVENT, AGENT_REQUEST_EVENT, AGENT_REQUEST_FINISH_EVENT, AGENT_RESUMED_EVENT,
    AGENT_STATUS_EVENT, AGENT_TURN_STOPPING_EVENT,
};
pub use face::{agents_same, Agent, AgentFace};
pub use model_selection::{
    apply_model_selection, bound_context_summary, fold_model_selection, model_selection_projection,
    model_switch_notice, selection_of_header, AgentModel, ReadModelSelectionState,
    CONTEXT_SUMMARY_MAX_CHARS, MODEL_SELECTION_EVENT, MODEL_SELECTION_PROJECTION_KEY,
    MODEL_SELECTION_SOURCE_KIND, MODEL_SELECTION_STATE_VERSION,
};
pub use projection::{
    apply_turn_boundary, fold_turn_boundary, turn_boundary_projection,
    TURN_BOUNDARY_PROJECTION_KEY, TURN_BOUNDARY_STATE_VERSION,
};
pub use registry::{
    AgentFactory, AgentHandle, AgentRegistry, AgentRegistryPlugin, AgentSetup, AgentSetupCommit,
    AgentStartOptions, AgentStartRequest, AgentStatusCell, AgentTeardown, CreateAgentOptions,
    DetachFn, ResumeAgentOptions, AGENTS,
};
pub use values::{
    AgentCancelCause, AgentFailure, AgentInbox, AgentMaintenance, AgentOptions, AgentSpawner,
    AgentStatus, AssistantStreamFrame, InboxTarget, LiveOptions, ModelSelection,
    ModelSelectionProjection, ModelSelectionProjectionState, PreStepDecision, RequestFinishAction,
    RequestFinishPayload, RetryRequest, RetryResend, SessionStartSource, StepBoundary,
    StepBoundaryKind, StreamEndOutcome, TurnBoundaryProjection, AGENT_INVALID_OPTIONS,
    AGENT_SPAWNER, NO_AGENT_FACTORY_MESSAGE,
};
