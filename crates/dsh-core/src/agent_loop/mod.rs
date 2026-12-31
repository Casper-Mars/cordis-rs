//! `agent_loop`：默认 driver 的耐久面（P1-06 / T2；方案 **v1.3** 的 §4.1 行 / §5.1 / §5.3 / §6.4 /
//! §6.13 / §7.5 / §7.6 / §8 的 I6·I7·I15）。
//!
//! | 文件 | 内容 |
//! |---|---|
//! | [`values`] | 值层：[`InboxSplice`]（命令面归一化 + 落盘严格读回两套口径）、[`InboxState`]（`queues` + `claim`）、[`Phase`]、[`PreparedStep`]、`cancel_reason_of` / `aborted_turn_end_reason` |
//! | [`inbox`] | `inbox` 投影（键 `inbox` / **v3**）的纯 fold（四个分支）+ 定义 + wire 视图（只给两个队列）+ 命令面 [`LoopInbox`]（`AgentInbox` 的实现：splice / 认领 / 归还 / 恢复 / 三个 live 通知） |
//! | [`wake`] | 唤醒面 [`LoopControl`]：唤醒位 + 提交给 `AgentSpawner` + latch 重放 + `when_idle` 的 inline 兜底 + 维护期 + 取消 + `send` 的目标重分类 |
//! | [`driver`] | 默认驱动 [`ReactLoopAgent`] + 工厂 [`ReactLoopFactory`]：turn / step 主循环（pre-step、准入序、请求构造、推流、工具批、`turn/end` 的取值） |
//! | [`runtime_context`] | runtime-context 快照（链尾默认的 `user/message`，**上游口径**）：`<system-reminder>` 包裹 + 两段 intro + 清空文案 + 闭合标签转义 + `retained` 三态（无变化不写；**一律 append**，E-17） |
//! | [`assistant_stream`] | 一次模型流尝试的帧与结算（[`AttemptSink`]：同一串 chunk 同时喂 `BlockAssembler` 与 `AssistantStreamAccumulator`） |
//! | [`hardening`] | 硬化面 [`AgentLoop`] 服务 + 插件：四个投影注册、挂工厂、`{{provider}}` / `{{model}}` 变量、两个**现读**端口（时钟 / 执行器） |
//! | [`listeners`] | 内建监听者的位置约定：① 模型切换通知（T3）+ ② 重试决策（T4） |
//! | [`retry`] | 重试面（§6.9 / D-P1-06-10）：[`RetryWait`] 端口 + [`RetryEngine`] + 内置监听者 `retry_listener`（`llm/retry` / `llm/retry-started` 的落盘与等待） |
//! | [`recovery`] | 失败补 tool result（§6.11）：[`recover_step_tool_results`]（复用 P1-02 的 `ToolCallRecovery`）+ [`aggregate_failure`] |
//!
//! ## 本卡与 T3 的分工（Leader 已定）
//!
//! - **T2（本卡）落耐久面与唤醒面**：`agent_loop::values` / `agent_loop::inbox` / `agent_loop::wake`。
//! - **T3 落 turn / step 主循环**（`driver.rs` 等）：把它的 `kick` 交给 [`LoopControl`]
//!   （[`DriverLoop`]），再实现 `AgentFace` 的 15 个方法（`send / cancel / when_idle /
//!   run_maintenance / status / inbox` 委派到 `LoopControl` / `LoopInbox`）。
//! - **B32（唤醒即驱动）的断言落在本卡的 [`LoopControl`]**：`followup` 之后**不
//!   await** driver 也已被提交（`AgentSpawner` 的提交计数 ≥ 1）；`when_idle()` 只等收敛；维护期 /
//!   已取消活动的唤醒位在收敛后重放；`disposed` 的取消不重放；端口缺席时 `when_idle()` 兜底 inline。
//!   **真 driver 复用这段、由 T3 再断言**（`tests/p106_step.rs` / `tests/p106_turn.rs` 里的真活动）。
//! - **投影注册不在这里**：`inbox` 的定义在 [`inbox`]，**注册**归驱动层硬化模块（T3，方案 §4.6 末两行）。
//!
//! ## T3 的装配 / 拆解接线（产品侧已做、工厂侧照这个序接）
//!
//! | 时机 | 必做 | 漏了会怎样 |
//! |---|---|---|
//! | 造出 `Agent` 之后 | `inbox.attach_agent(&agent)`（live 通知的**必需**接线） | 命令面照常落盘（splice 一条不少），但 `agent/inbox/*` 三个通知不发；**第一次变更记一条 warn**（`LoopInbox::attach_agent`，不静默） |
//! | 同上 | 注册投影（`inbox_projection()` 等，T3 的硬化模块） | 投影句柄读不到；`LoopInbox` 的读端口自己接（`state_of` 或 `fold_inbox`） |
//! | `AgentHandle` teardown（**已就绪**那支） | ① `control.end_lifetime()`（= 关起驱动的门 + `cancel(disposed, keep_inbox=false)`）→ ② `control.when_idle().await`（在跑活动被 `disposed` 取消后收敛，**不会挂死**；之后没有 latch、没有 inline 兜底）→ ③ 摘会话 / 释放作用域（T1 的 `DetachFn` / scope）。**`end_lifetime()` 不是拆解的唯一入口**：初始化失败 / 未就绪那一路由 T3 自己先 `cancel(Disposed, true)`（保留队列，上游 `index.ts:395` 的 `keepInbox: !ready` 读法）+ 等收敛，再走 ③ | 只调 `when_idle()` 不调 `end_lifetime()` ⇒ 活动没被取消、可能永久等下去；只调 `end_lifetime()` 不等收敛 ⇒ 拆解与在跑的写入交错 |
//! | `spawn_local`（宿主实现） | **接受即返回 `Ok(())`，不得内联 poll 提交的任务**（契约；`dsh-core` 不引运行时依赖，只能写成契约） | `wake_driver` 的「起活动 → 收敛 → 记状态」会交错；产品侧已在提交返回后**复核相位**再记 `agent/status`，但宿主违约时的状态位仍不可信 |
//!
//! **待方案 errata（交 Leader 回写 §6.4）**：T1 的 `AgentInbox::replace` / `remove` 文档写的是「`next-turn` 里的一条」，本模块按上游 `ReactLoopInbox.locate` 的口径在**两个队列合计里按 id 找**（先 `next-turn` 再 `next-step`）。本卡不改 `agent/**`（T1 已交付）；行为与上游一致、与 trait 文档差一句，等你回写。
//!
//! ## 与上游对齐的三处（口径裁定：以 `e018ed8` 的行为 / 语义为准；方案对应处记 errata）
//!
//! 1. **runtime-context 快照一律 `append`**（上游 `agent.ts:445-464`）—— 方案 §6.7 第 9 步的「就地替换」
//!    让位，记 **E-17**；快照文案 / `source.form` / `retained` 三态全按上游（见 [`runtime_context`]）；
//! 2. **`developer/message` 只在有基线请求头且本次写了请求头时落**（上游 `agent.ts:696` 的闸）；
//! 3. **认领只在失败 / 取消路径归还**（上游 `returnClaims` 只在 `turn()` 的 `catch` 里）—— `blocked` 与
//!    「首步空批次」不归还（与 §7.6 的字面有差，同记 errata）。
//!
//! ## 边界（方案 §4.2）
//!
//! - `agent_loop` **单向依赖** `agent`（句柄面 / 事件链 / 注册表 / 投影定义）；`agent` 不引本模块。
//! - 不写模型请求、不注册任何内建工具、不引新依赖（`check-deps.sh` 零增量）。
//! - 值层不查服务：`values.rs` 只引值类型（`agent::values` / `cancel` / `session` 的值），不引
//!   `Session` / `Context` / `AgentRegistry`。
//! - `inbox` 键与 `stateVersion 3` 不改（D-P1-06-08）；失败不新增 `ErrorCode`（`error.rs` 一行不改）。

pub mod assistant_stream;
pub mod driver;
pub mod hardening;
pub mod inbox;
pub mod listeners;
pub mod recovery;
pub mod retry;
pub mod runtime_context;
pub mod values;
pub mod wake;

pub use inbox::{
    apply_inbox, fold_inbox, inbox_projection, inbox_wire_view, LoopInbox, ReadInboxState,
    INBOX_PROJECTION_KEY, INBOX_SPLICED_EVENT, INBOX_STATE_VERSION,
};
pub use values::{
    aborted_turn_end_reason, cancel_reason_of, InboxClaim, InboxOutcome, InboxQueues, InboxSplice,
    InboxState, Phase, PreparedStep,
};
pub use wake::{DriverLoop, LoopControl, LoopControlConfig};

pub use assistant_stream::{
    assistant_attempt_input, attempt_id, AttemptSettlement, AttemptSink, FrameEmitter,
    RevisionAllocator,
};
pub use driver::{ReactLoopAgent, ReactLoopFactory};
pub use hardening::{
    llm_retry_projection, AgentLoop, AgentLoopPlugin, LoopProjections, LoopServices, AGENT_LOOP,
    AGENT_LOOP_CLOCK, AGENT_LOOP_PLUGIN_NAME, DEFAULT_MAX_PARALLEL_TOOL_CALLS, MODEL_VARIABLE,
    PROVIDER_VARIABLE,
};
pub use listeners::{model_switch_listener, retry_listener, variable_reader};
pub use recovery::{aggregate_failure, recover_step_tool_results};
pub use retry::{ImmediateRetryWait, RetryEngine, RetryWait, RetryWaitOutcome};
pub use runtime_context::{
    escape_closing_tag, is_snapshot, project, retained, sections_changed, sections_of,
    sections_of_event, sections_of_message, snapshot_message, snapshot_text, Retained,
    RUNTIME_CONTEXT_CLEARED_MESSAGE, RUNTIME_CONTEXT_FIRST_INTRO, RUNTIME_CONTEXT_NEXT_INTRO,
    RUNTIME_CONTEXT_SECTIONS_KEY, RUNTIME_CONTEXT_SOURCE_FORM, RUNTIME_CONTEXT_SOURCE_KIND,
    RUNTIME_CONTEXT_TAG,
};
