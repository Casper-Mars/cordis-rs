//! 审批闸门缝（方案 §6.8 / §7.5；D-P1-05-22；账本 P105-B14）：端口 + 四态 + 服务键。**只留缝，
//! 不实现任何审批逻辑**（没有预设、没有交互、没有权限档位 —— P1-09 提供 `ApprovalPort` 的实现）。
//!
//! - [`APPROVAL`]：服务键，名字逐字 `approval`（上游 `ctx.get('approval')`）；
//! - [`ApprovalPort`]：一个方法 `request`，回四态 [`ApprovalOutcome`]；
//! - [`ApprovalRequest`]：审计与路由用（`scope` / `session` / `call_id` / `tool_name` / `reason` /
//!   `display_reason`）；
//! - **服务没挂**（`ctx.get(&APPROVAL)` 回 `None`）⇒ 管线按 `Unavailable` 拒绝（`APPROVAL_UNAVAILABLE`）；
//!   没有作用域 / 没有会话在 `ask` 时同此一条。
//!
//! **服务键的 Rust 签名与方案 §6.8 的一行差**：`ServiceKey<T>` 只收 `Sized` 的 `T`（内核
//! `PhantomData<fn() -> T>` + `Rc<T>` 的 downcast 都要求 `Sized`），所以键的类型是
//! `ServiceKey<Rc<dyn ApprovalPort>>` 而不是 `ServiceKey<ApprovalPort>`；提供方写
//! `ctx.provide(&APPROVAL, Rc::new(port))`（`port: Rc<dyn ApprovalPort>`），消费方经
//! `ctx.get(&APPROVAL)` 拿 `Rc<Rc<dyn ApprovalPort>>` 再 `Rc::clone` 里层。行为与方案同形。

use std::rc::Rc;

use cordis_core::{LocalBoxFuture, ServiceKey};

use crate::scope::ScopeKey;
use crate::tools::Session;
use crate::values::ToolCallId;

/// 服务键：`approval`（方案 §6.8；本单元**只读不提供**，P1-09 提供实现）。
pub const APPROVAL: ServiceKey<Rc<dyn ApprovalPort>> = ServiceKey::new("approval");

/// 审批端口（方案 §6.8）：回答一次 `ask`。本单元只调它，不实现它（P1-09 提供实现）。
pub trait ApprovalPort {
    /// 请求一次审批：管线在 `tools/pre-execute` 回了 `Ask` 之后调它。
    fn request(&self, request: ApprovalRequest) -> LocalBoxFuture<'static, ApprovalOutcome>;
}

/// 审批请求（方案 §6.8）：`scope` / `session` 是管线从执行上下文抄过来的（审计与路由用）。
#[derive(Debug, Clone)]
pub struct ApprovalRequest {
    /// 调用的作用域（`None` = 无作用域视图）。
    pub scope: Option<ScopeKey>,
    /// 会话句柄（落审计 / 路由用；`None` = 没有会话）。
    pub session: Option<Rc<Session>>,
    /// 模型给的调用 id。
    pub call_id: ToolCallId,
    /// 要审批的工具名。
    pub tool_name: String,
    /// 审计用的审批理由（`Ask.reason`）。
    pub reason: Option<String>,
    /// 本地化提示文案（`Ask.display_reason`；本期只落字段）。
    pub display_reason: Option<String>,
}

/// 审批四态（方案 §6.8 / §7.5）：只放行一档（`AllowedOnce`），其余三档都拒绝、码各不相同。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalOutcome {
    /// 放行这一次（当 `Allow` 继续）。
    AllowedOnce,
    /// 用户拒绝（`APPROVAL_REJECTED`）。
    Rejected,
    /// 审批被取消（`APPROVAL_CANCELLED`；调用方令牌也已触发 ⇒ 改判 `ABORTED_BEFORE_DISPATCH`）。
    Cancelled,
    /// 审批通道不可用（`APPROVAL_UNAVAILABLE`）。
    Unavailable,
}

/// 消息：没有审批服务 / 没有作用域 / 没有会话（方案 §6.8 / §7.5）。
pub fn approval_unavailable_message(tool_name: &str) -> String {
    format!("tool \"{tool_name}\" requires approval (not yet supported)")
}

/// 消息：用户拒绝（方案 §7.5）。
pub fn approval_rejected_message(tool_name: &str) -> String {
    format!("the user rejected tool \"{tool_name}\"")
}

/// 消息：审批被取消（方案 §7.5）。
pub fn approval_cancelled_message(tool_name: &str) -> String {
    format!("approval for tool \"{tool_name}\" was cancelled")
}

/// 消息：审批通道回了 `Unavailable`（方案 §7.5）。
pub fn approval_channel_unavailable_message(tool_name: &str) -> String {
    format!("tool \"{tool_name}\" requires approval, but no approval channel is available")
}
