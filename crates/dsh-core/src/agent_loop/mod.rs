//! `agent_loop`：默认 driver 的耐久面（P1-06 / T2；方案 **v1.3** 的 §4.1 行 / §5.1 / §5.3 / §6.4 /
//! §6.13 / §7.5 / §7.6 / §8 的 I6·I7·I15）。
//!
//! | 文件 | 内容 |
//! |---|---|
//! | [`values`] | 值层：[`InboxSplice`]（命令面归一化 + 落盘严格读回两套口径）、[`InboxState`]（`queues` + `claim`）、[`Phase`]、[`PreparedStep`]、`cancel_reason_of` / `aborted_turn_end_reason` |
//! | [`inbox`] | `inbox` 投影（键 `inbox` / **v3**）的纯 fold（四个分支）+ 定义 + wire 视图（只给两个队列）+ 命令面 [`LoopInbox`]（`AgentInbox` 的实现：splice / 认领 / 归还 / 恢复 / 三个 live 通知） |
//! | [`wake`] | 唤醒面 [`LoopControl`]：唤醒位 + 提交给 `AgentSpawner` + latch 重放 + `when_idle` 的 inline 兜底 + 维护期 + 取消 + `send` 的目标重分类 |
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
//! ## 边界（方案 §4.2）
//!
//! - `agent_loop` **单向依赖** `agent`（句柄面 / 事件链 / 注册表 / 投影定义）；`agent` 不引本模块。
//! - 不写模型请求、不注册任何内建工具、不引新依赖（`check-deps.sh` 零增量）。
//! - 值层不查服务：`values.rs` 只引值类型（`agent::values` / `cancel` / `session` 的值），不引
//!   `Session` / `Context` / `AgentRegistry`。
//! - `inbox` 键与 `stateVersion 3` 不改（D-P1-06-08）；失败不新增 `ErrorCode`（`error.rs` 一行不改）。

pub mod inbox;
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
