//! 手控重试等待（方案 v1.5 §6.9 / §9.4；D-P1-06-10）：`RetryWait` 端口的测试实现 —— **不读系统时钟**。
//!
//! - 缺省（`hold(false)`）：`wait` **立刻**回 `Elapsed`，只把收到的 `millis` 记下来（断言「排了多少」）；
//! - `hold(true)`：`wait` **一直挂起**，直到测试 `release()`（回 `Elapsed`）或取消令牌触发（回
//!   `Cancelled`）—— 用它把驱动**停在重试等待上**，好在挂起期间 `cancel` 再放行
//!   （「被取消的等待不写 `llm/retry-started`」）。
//!
//! 只服务 `tests/p1_06_ac.rs` / `tests/p106_step.rs` / `tests/p106_turn.rs` 的重试面。

use std::cell::{Cell, RefCell};
use std::future::poll_fn;
use std::rc::Rc;
use std::task::Poll;

use cordis_core::LocalBoxFuture;
use dsh_core::agent_loop::{RetryWait, RetryWaitOutcome};
use dsh_core::cancel::CancelToken;

/// 等待的状态（`Rc` 共享给 `'static` 的 future）。
#[derive(Default)]
struct WaitState {
    /// 每次 `wait` 收到的毫秒（按调用序）。
    waits: Vec<u64>,
    /// 当前有没有一个 `wait` 还挂着（`hold` 模式下才可能为真）。
    hanging: bool,
    /// 放行开关（`release()` 打开）。
    released: bool,
}

/// 手控重试等待（见模块文档）。
pub struct ManualRetryWait {
    state: Rc<RefCell<WaitState>>,
    hold: Cell<bool>,
}

impl std::fmt::Debug for ManualRetryWait {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.state.borrow();
        f.debug_struct("ManualRetryWait")
            .field("waits", &state.waits)
            .field("hanging", &state.hanging)
            .field("released", &state.released)
            .field("hold", &self.hold.get())
            .finish()
    }
}

impl ManualRetryWait {
    /// 造一个手控等待（缺省**不挂起**：每次 `wait` 立刻放行）。
    #[must_use]
    pub fn new() -> Rc<ManualRetryWait> {
        Rc::new(ManualRetryWait {
            state: Rc::new(RefCell::new(WaitState::default())),
            hold: Cell::new(false),
        })
    }

    /// 之后的等待要不要挂起（`true` = 挂到测试放行 / 取消）。
    pub fn hold(&self, holding: bool) {
        self.hold.set(holding);
    }

    /// 放行当前与之后的等待（回 `Elapsed`）。
    pub fn release(&self) {
        self.state.borrow_mut().released = true;
    }

    /// 每次 `wait` 收到的毫秒（按调用序）。
    #[must_use]
    pub fn waits(&self) -> Vec<u64> {
        self.state.borrow().waits.clone()
    }

    /// 当前有没有一个等待挂着。
    #[must_use]
    pub fn hanging(&self) -> bool {
        self.state.borrow().hanging
    }
}

impl RetryWait for ManualRetryWait {
    fn wait(&self, millis: u64, cancel: CancelToken) -> LocalBoxFuture<'static, RetryWaitOutcome> {
        let holding = self.hold.get();
        {
            let mut state = self.state.borrow_mut();
            state.waits.push(millis);
            if holding && !state.released {
                state.hanging = true;
            }
        }
        let state = Rc::clone(&self.state);
        Box::pin(async move {
            if !holding || state.borrow().released {
                return RetryWaitOutcome::Elapsed;
            }
            // 挂起：每次 poll 看取消令牌与放行开关（**不读系统时钟、不注册定时器**）。
            poll_fn(move |_cx| {
                if cancel.is_cancelled() {
                    state.borrow_mut().hanging = false;
                    return Poll::Ready(RetryWaitOutcome::Cancelled);
                }
                if state.borrow().released {
                    state.borrow_mut().hanging = false;
                    return Poll::Ready(RetryWaitOutcome::Elapsed);
                }
                Poll::Pending
            })
            .await
        })
    }
}
