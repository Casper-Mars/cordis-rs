//! 取消原语（P1-02 方案 §6.1 / §5.11 / D-P1-02-07）。
//!
//! 对应 TS 的 `AbortSignal`：**调用方持有令牌、被调方在边界上检查**（全 crate 唯一的一份取消原语，
//! P1-03 / P1-05 / P1-06 消费它，不另造）。
//!
//! - [`CancelToken`]：`Rc<RefCell<Option<CancelReason>>>` 的轻量句柄，`clone` 出来的是**同一个**取消槽
//!   （任何一份触发，所有份都看见）；单线程 crate，不需要原子类型。
//! - [`CancelReason`]：取消理由枚举（TS 允许任意值，这里用枚举 + `Other(String)` 装自由文本）。
//! - 语义（照 TS）：**已取消 → 一次存储访问都不发生**（I/O 在**开始前**检查，长循环在边界检查）；
//!   取消**不回滚**已写的字节。
//! - 首个 `cancel` 定下 reason；之后再 `cancel` 不改写它（与 `AbortController.abort()` 的
//!   「第一次 abort 定 reason」同款）。
//!
//! 与设计稿 §6.1 的一处实现差异：设计稿写的是 `Rc<Cell<Option<CancelReason>>>`，但 `CancelReason`
//! 带 `Other(String)` 不是 `Copy`，`Cell::get` 读不出来（只能 `take` 走，读一次就丢了 reason）。
//! 因此槽用 `Rc<RefCell<Option<CancelReason>>>`：对外形状（`clone` 共享、`is_cancelled` / `reason` /
//! `check`）与方案一致。

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use crate::error::{DshError, ErrorCode};

/// 取消理由（方案 §6.1）：不做 `unknown` 透传，自由文本走 [`CancelReason::Other`]。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CancelReason {
    /// 调用方主动取消（用户 / 上游请求撤回）。
    Caller,
    /// 持有者被释放（会话 / 句柄 dispose）。
    Disposed,
    /// 插件卸载（fiber 停掉）。
    Unload,
    /// 超时。
    Timeout,
    /// 其它理由（自由文本，原样进错误消息）。
    Other(String),
}

impl CancelReason {
    /// 稳定短名（进日志 / 断言；`Other` 一律 `"other"`，文本走 `Display`）。
    pub const fn as_str(&self) -> &'static str {
        match self {
            CancelReason::Caller => "caller",
            CancelReason::Disposed => "disposed",
            CancelReason::Unload => "unload",
            CancelReason::Timeout => "timeout",
            CancelReason::Other(_) => "other",
        }
    }
}

impl fmt::Display for CancelReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CancelReason::Caller
            | CancelReason::Disposed
            | CancelReason::Unload
            | CancelReason::Timeout => f.write_str(self.as_str()),
            CancelReason::Other(text) => write!(f, "other({text})"),
        }
    }
}

/// `session.cancelled` 的**唯一**构造路径（方案 §6.1 / §6.6）：带操作名 + 会话 id 的那条
/// （`session_persistence::errors::cancelled`，被 `session_persistence::check_cancel` 等调用点用）
/// 与无上下文的最小形态（[`CancelToken::check`]）都调它。
///
/// 两条的句式逐字一致（`{subject} was not started: the cancel token was already triggered
/// (reason: {reason}); no storage access was made`），只是 `subject` 不同：带上下文时是
/// `session "<id>" <operation>`，无上下文时是 `the cancelled operation`。码恒为
/// `session.cancelled`；reason 同时进消息与 `context`（方案 §6.1「reason 放 context」）。
pub(crate) fn cancelled_error(subject: &str, reason: &CancelReason) -> DshError {
    DshError::new(
        ErrorCode::Cancelled,
        format!(
            "{subject} was not started: the cancel token was already triggered (reason: {reason}); no storage access was made"
        ),
    )
    .with_context(DshError::new(
        ErrorCode::Cancelled,
        format!("cancel reason: {reason}"),
    ))
}

/// 取消令牌（方案 §6.1）：`clone` 出来的句柄共享同一个取消槽。
#[derive(Clone, Default)]
pub struct CancelToken {
    reason: Rc<RefCell<Option<CancelReason>>>,
}

impl CancelToken {
    /// 造一个未触发的令牌。
    pub fn new() -> Self {
        Self {
            reason: Rc::new(RefCell::new(None)),
        }
    }

    /// 触发取消（首次触发定下 reason；已触发后再调不改写已有 reason）。
    pub fn cancel(&self, reason: CancelReason) {
        let mut slot = self.reason.borrow_mut();
        if slot.is_none() {
            *slot = Some(reason);
        }
    }

    /// 是否已触发。
    pub fn is_cancelled(&self) -> bool {
        self.reason.borrow().is_some()
    }

    /// 触发时的理由（未触发返回 `None`）。
    pub fn reason(&self) -> Option<CancelReason> {
        self.reason.borrow().clone()
    }

    /// 边界检查：已触发则回 `session.cancelled`（reason 同时进消息与 `context`），未触发 `Ok`。
    ///
    /// 本方法不知道操作名与会话 id（这两样由调用点经
    /// `session_persistence::errors::cancelled` / `session_persistence::check_cancel` 补进消息）；
    /// 它返回的是**无上下文的最小形态**：与带操作名 + id 的那条走同一条构造路径
    /// （`crate::cancel::cancelled_error`），句式逐字一致，只少开头那一截 `session "<id>" <operation>`。
    /// `context` 里再带一份 reason（方案 §6.1「reason 放 context」）。
    ///
    /// # Errors
    ///
    /// `session.cancelled`：令牌已触发。
    pub fn check(&self) -> Result<(), DshError> {
        let Some(reason) = self.reason() else {
            return Ok(());
        };
        Err(cancelled_error("the cancelled operation", &reason))
    }
}

impl fmt::Debug for CancelToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CancelToken")
            .field("reason", &self.reason())
            .finish()
    }
}
