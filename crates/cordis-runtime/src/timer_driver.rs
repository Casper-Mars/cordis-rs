//! 真时钟定时驱动 [`TokioTimerDriver`]（API-32）：`cordis_plugin_timer::TimerDriver` 的默认实现。
//!
//! ## 是什么、不是什么
//!
//! - **默认实现靠注入交出去**：时间源不进内核（不变式 6 的 Clock 条款 / D-M3-05），`TimerDriver`
//!   这个 trait 在 `cordis-plugin-timer`，本 crate 只提供「真时钟」那一份实现（D-M3-06）；
//!   宿主按 `Rc::new(TokioTimerDriver::new())` 造一个、交给 `TimerPlugin::new(driver)`（§9.2 第 3 步）。
//! - **只用 tokio 的 `time`**：不提 io、不起多线程运行时（crate 依赖里 `tokio` 只开
//!   `rt` / `sync` / `time`）。到点任务是用 `LocalSet::spawn_local` 投到**内核线程**上的一条本地任务，
//!   回调因此就在内核线程上发生（`sink` 是 `Rc<dyn Fn(ScheduleId)>`，`!Send`）。
//! - **不做轮询兜底**：到期由 tokio 的时间轮唤醒，不 sleep-then-poll 地反复查表。
//!
//! ## 执行器从哪来（调用方要守的一条）
//!
//! `TokioTimerDriver::new()` 不收参数，所以它不持 `RuntimeHandle`；内核执行器是**运行期记下来**的：
//!
//! 1. `set_sink`（`TimerPlugin` 在插件激活与卸载时调用，都在内核线程上、执行器正在驱动）把当轮的
//!    `LocalSet` 记进驱动；
//! 2. 还没记过时，`schedule` 顺手看一眼当前是否正在被驱动（在 `handle.block_on(..)` 里）并记下。
//!
//! 记下之后，`schedule` 即使在 `block_on` 之外调用也能把到点任务投回同一个 `LocalSet`（它下一次被
//! 驱动时开始跑）—— 宿主常见的写法 `handle.block_on(service.timeout_once(&owner, 20))` 里，那个
//! `timeout_once` 的排期正发生在 `block_on` 之外。两条都落空（从没 `set_sink` 过、也不在任何
//! `Runtime` 的 `block_on` 里）时 `schedule` **回 `internal` 错误**（不 panic，见
//! `TimerDriver::schedule` 的「驱动拒绝排期时回错误」）。
//!
//! ## 两条契约
//!
//! - **不得在 `schedule` 返回前同步调 sink**：到点任务是一条 `spawn_local` 出去的本地任务，`schedule`
//!   只把它排进队列，不会在返回前 poll 它；
//! - `cancel` **幂等**：不存在的 id 静默忽略；被取消的那条到点任务醒来时发现表里已经没有它，
//!   只做一次查表，不回调。

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt;
use std::rc::Rc;
use std::time::{Duration, Instant};

use cordis_core::{CordisError, ErrorCode};
use cordis_plugin_timer::{ScheduleId, TimerDriver};
use tokio::task::LocalSet;

use crate::runtime::driving_local;

/// 到期时刻算出「Instant 表示不了」时用的饱和距离（30 年）：实际等同「这一个进程里不会到点」，
/// 而不是 panic 或回绕（`TimerService` 的饱和算术口径）。
const FAR_FUTURE: Duration = Duration::from_secs(60 * 60 * 24 * 365 * 30);

/// 真时钟定时驱动（API-32）：`now()` 是单调毫秒（`std::time::Instant` 基准），`schedule(at_ms)` 用
/// tokio 的时间轮睡到那一毫秒、到点在内核线程上调一次 sink。
///
/// 造法：`Rc::new(TokioTimerDriver::new())`（宿主侧写一行），交给 `TimerPlugin::new(driver)`。
///
/// ## 例子
///
/// ```
/// use std::rc::Rc;
///
/// use cordis_core::FiberState;
/// use cordis_plugin_timer::TimerPlugin;
/// use cordis_runtime::{Runtime, RuntimeConfig, TokioTimerDriver};
/// use serde_json::Value;
///
/// let runtime = Runtime::builder(RuntimeConfig::default()).build().expect("建 Runtime");
/// let handle = runtime.handle();
/// let root = runtime.root_context();
/// // 宿主注入默认驱动（§9.2 第 3 步）：造一个、交给 timer 插件
/// let driver = Rc::new(TokioTimerDriver::new());
/// let fiber = root.plugin(TimerPlugin::new(driver), Value::Null).expect("装 timer 插件");
/// handle.block_on(fiber.await_settled()).expect("驱动").expect("激活");
/// assert_eq!(fiber.state(), FiberState::Active);
///
/// // 关的时候逆序卸载；timer 插件的清理会把驱动回调摘掉并把挂着的调度收干净
/// handle.block_on(handle.shutdown()).expect("驱动关闭");
/// ```
pub struct TokioTimerDriver {
    inner: Rc<Inner>,
}

/// 驱动的全部可变状态（单线程：内核线程上的一次 `RefCell`，不持借用跨回调）。
struct Inner {
    /// `now()` 的零点（单调时钟）。
    base: Instant,
    state: RefCell<State>,
}

#[derive(Default)]
struct State {
    next_id: u64,
    /// 还挂着的调度：身份 → 到期时刻（`now()` 的同一刻度，毫秒）。
    deadlines: BTreeMap<ScheduleId, u64>,
    sink: Option<Rc<dyn Fn(ScheduleId)>>,
    /// 内核执行器（`set_sink` / 第一次 `schedule` 时记下）：到点任务要投回它。
    local: Option<Rc<LocalSet>>,
}

impl fmt::Debug for TokioTimerDriver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.inner.state.borrow();
        f.debug_struct("TokioTimerDriver")
            .field("now", &self.inner.now())
            .field("pending", &state.deadlines.len())
            .field("has_sink", &state.sink.is_some())
            .field("has_executor", &state.local.is_some())
            .finish()
    }
}

impl TokioTimerDriver {
    /// 造一个真时钟驱动（`now()` 从 0 起）。还没装 sink、也还没记下执行器：`TimerPlugin` 激活时
    /// 会 `set_sink`，那时两样一起到位。
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Rc::new(Inner {
                base: Instant::now(),
                state: RefCell::new(State::default()),
            }),
        }
    }
}

impl Default for TokioTimerDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl Inner {
    /// 单调时钟毫秒（从建驱动那一刻起算）。
    fn now(&self) -> u64 {
        u64::try_from(self.base.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// 取内核执行器：优先用 `set_sink` 记下的那一个，没记过就看当前是不是正在被驱动（并在那时补记）。
    fn executor(&self) -> Option<Rc<LocalSet>> {
        if let Some(local) = self.state.borrow().local.clone() {
            return Some(local);
        }
        let current = driving_local()?;
        self.state.borrow_mut().local = Some(current.clone());
        Some(current)
    }

    /// 到点：**先摘表再回调**（与 `ManualClock` / `TimerService` 同一口径：回调里的 `cancel` 与再排期
    /// 不会撞借用，被取消的 id 也不会双触发）。
    fn fire(&self, id: ScheduleId) {
        let sink = {
            let mut state = self.state.borrow_mut();
            if state.deadlines.remove(&id).is_none() {
                return;
            }
            state.sink.clone()
        };
        if let Some(sink) = sink {
            sink(id);
        }
    }
}

/// `at_ms` 刻度（`now()` 的同一基准）对应的截止时刻：`Instant` 表示不了就饱和到最远的可表示时刻
/// （不 panic、不回绕）。
fn deadline_of(base: Instant, at_ms: u64) -> Instant {
    base.checked_add(Duration::from_millis(at_ms))
        .or_else(|| base.checked_add(FAR_FUTURE))
        .unwrap_or(base)
}

/// 没有内核执行器时 `schedule` 的错误：`internal`（宿主无处可修：要么先装插件，要么在 `block_on` 里调）。
fn no_executor() -> CordisError {
    CordisError::new(
        ErrorCode::Internal,
        "tokio timer driver has no kernel executor yet: inject it into TimerPlugin first (set_sink happens on the kernel thread), or schedule while the runtime is being driven by block_on",
    )
}

impl TimerDriver for TokioTimerDriver {
    fn now(&self) -> u64 {
        self.inner.now()
    }

    fn schedule(&self, at_ms: u64) -> Result<ScheduleId, CordisError> {
        let local = self.inner.executor().ok_or_else(no_executor)?;
        let id = {
            let mut state = self.inner.state.borrow_mut();
            state.next_id += 1;
            let id = ScheduleId::new(state.next_id);
            state.deadlines.insert(id, at_ms);
            id
        };
        // 一条本地任务睡到那一毫秒：到点醒来时表里还有它才算数（cancel 过的醒来只查一次表）。
        // 投出去的任务不会在 `schedule` 返回前被 poll —— 契约那条「不得同步调 sink」由此成立。
        let inner = self.inner.clone();
        let deadline = deadline_of(self.inner.base, at_ms);
        drop(local.spawn_local(async move {
            tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
            inner.fire(id);
        }));
        Ok(id)
    }

    fn cancel(&self, id: ScheduleId) {
        // 幂等：不存在的 id 静默忽略（到点任务醒来查表发现没有它，不回调）。
        self.inner.state.borrow_mut().deadlines.remove(&id);
    }

    fn set_sink(self: Rc<Self>, sink: Rc<dyn Fn(ScheduleId)>) {
        let mut state = self.inner.state.borrow_mut();
        state.sink = Some(sink);
        // 内核执行器就在这一刻记下来：`set_sink` 由 `TimerPlugin` 在激活 / 卸载的路上（内核线程、
        // 执行器正在驱动）调用，之后的 `schedule` 即使发生在 `block_on` 之外也投得回同一个 `LocalSet`。
        if let Some(local) = driving_local() {
            state.local = Some(local);
        }
    }
}
