//! 队列式手控 spawner（方案 v1.3 §6.13 / §9.4）：`AgentSpawner` 的测试夹具 ——
//! **提交记账 + 由测试决定何时推进**。
//!
//! - [`ManualSpawner`]：`spawn_local` 只**记账 + 入队**（接受即 `Ok(())`，不在这里 poll 任务）；
//!   测试自己调 [`ManualSpawner::poll_front`] / [`ManualSpawner::drain`] 决定何时推进，
//!   用 [`ManualSpawner::submissions`] 断言「唤醒即驱动」的提交次数（账本 P106-B32）；
//!   `reject_submissions(true)` 模拟执行器拒绝提交（§6.13 的「提交失败 ⇒ latch」）。
//! - [`Gate`]：手控闸门 —— 替身活动体在 turn 中间 `gate.wait().await` 挂住，测试在挂起期间
//!   `cancel` / `send`，再 `open` 放行（不读系统时钟、不用全局状态）。
//!
//! 只服务 `tests/p106_inbox.rs`（B10–B17 / B32 的手控执行器与挂起点）。

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::LocalBoxFuture;
use dsh_core::agent::AgentSpawner;
use dsh_core::error::{DshError, ErrorCode};

/// 一条已提交、还没跑完的本地任务。
type Task = Pin<Box<dyn Future<Output = ()>>>;

#[derive(Default)]
struct SpawnerState {
    queue: VecDeque<Task>,
    /// 累计提交次数（**接受与否都记**：提交失败也算一次尝试；被拒的另计 `rejected`）。
    submissions: usize,
    rejected: usize,
    rejecting: bool,
}

/// 队列式手控 spawner：提交只入队，推进由测试决定。
///
/// `spawn_local` 同步返回（不 poll 任务）：与 `AgentSpawner` 的「接受即返回 `Ok(())`（任务由执行器
/// poll，不在这里跑）」一致。
pub struct ManualSpawner {
    state: RefCell<SpawnerState>,
}

impl std::fmt::Debug for ManualSpawner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.state.borrow();
        f.debug_struct("ManualSpawner")
            .field("submissions", &state.submissions)
            .field("queued", &state.queue.len())
            .field("rejecting", &state.rejecting)
            .finish()
    }
}

impl ManualSpawner {
    /// 造一个空队列的手控 spawner。
    #[must_use]
    pub fn new() -> Rc<ManualSpawner> {
        Rc::new(ManualSpawner {
            state: RefCell::new(SpawnerState::default()),
        })
    }

    /// 累计提交次数（成功接受 + 被拒都算；被拒的另见 [`ManualSpawner::rejected`]）。
    #[must_use]
    pub fn submissions(&self) -> usize {
        self.state.borrow().submissions
    }

    /// 被拒的提交次数。
    #[must_use]
    pub fn rejected(&self) -> usize {
        self.state.borrow().rejected
    }

    /// 队列里还没跑完的任务数。
    #[must_use]
    pub fn queued(&self) -> usize {
        self.state.borrow().queue.len()
    }

    /// 之后的提交一律拒绝（模拟执行器已关闭 / 队列满）。
    pub fn reject_submissions(&self, rejecting: bool) {
        self.state.borrow_mut().rejecting = rejecting;
    }

    /// poll 队首任务一次：完成就移出队列并回 `true`；挂起则留在队首回 `false`；队空回 `false`。
    ///
    /// 轮询前先**放掉借用**：任务在收敛时可能再提交新任务（latch 重放），边持有借用边 poll 会自锁。
    pub fn poll_front(&self) -> bool {
        let task = self.state.borrow_mut().queue.pop_front();
        let Some(mut task) = task else {
            return false;
        };
        let waker = Waker::noop();
        let mut cx = TaskContext::from_waker(waker);
        match task.as_mut().poll(&mut cx) {
            Poll::Ready(()) => true,
            Poll::Pending => {
                // 放回队首：挂起的那个活动还是「当前活动」。
                self.state.borrow_mut().queue.push_front(task);
                false
            }
        }
    }

    /// 把队列里能跑完的任务都跑完：队首挂起（等 [`Gate`]）就停手。
    ///
    /// 回 `true` = 队列已空（当前没有 pending 的任务）。
    pub fn drain(&self) -> bool {
        loop {
            if self.state.borrow().queue.is_empty() {
                return true;
            }
            if !self.poll_front() {
                return false;
            }
        }
    }
}

impl AgentSpawner for ManualSpawner {
    fn spawn_local(&self, task: LocalBoxFuture<'static, ()>) -> Result<(), DshError> {
        let mut state = self.state.borrow_mut();
        state.submissions += 1;
        if state.rejecting {
            state.rejected += 1;
            return Err(DshError::new(
                ErrorCode::DataUnavailable,
                "manual spawner rejected the driver task",
            ));
        }
        state.queue.push_back(task);
        Ok(())
    }
}

/// 手控闸门：`wait()` 挂起直到 `open()`（可重复 `open`，一旦开了就一直放行）。
#[derive(Debug, Default)]
pub struct Gate {
    open: Cell<bool>,
}

impl Gate {
    /// 造一个关着的闸门。
    #[must_use]
    pub fn new() -> Rc<Gate> {
        Rc::new(Gate {
            open: Cell::new(false),
        })
    }

    /// 放行（之后所有 `wait()` 立刻完成）。
    pub fn open(&self) {
        self.open.set(true);
    }

    /// 是否已放行。
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.open.get()
    }

    /// 等到放行。
    #[must_use]
    pub fn wait(self: &Rc<Gate>) -> GateWait {
        GateWait {
            gate: Rc::clone(self),
        }
    }
}

/// [`Gate::wait`] 的 future。
pub struct GateWait {
    gate: Rc<Gate>,
}

impl Future for GateWait {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<()> {
        if self.gate.open.get() {
            return Poll::Ready(());
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}
