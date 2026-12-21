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
//! ## 执行器是**弱**引用（不成环、不拖住 Runtime）
//!
//! 记下来的执行器是 `Weak<LocalSet>`，**不是** `Rc`：到点任务由同一个 `LocalSet` 拥有、又持
//! `Rc<Inner>`，要是 `Inner` 也强持 `LocalSet`，就成了
//! `LocalSet → 任务 → Rc<Inner> → Rc<LocalSet>` 的强引用环 —— 只要 Drop Runtime 时还有没跑完的
//! `sleep_until` 任务（关停时几乎总有），那个 `LocalSet` 与它上面挂着的所有任务就**永不释放**。
//! 执行器的寿命由 `Runtime` 的 `Core` 保活，所以弱引用刚好：升级成功就用，升级失败
//! （Runtime 已经丢了）按「没有执行器」回 `internal`。同仓库的既有口径一致：内核只持
//! `Weak<dyn LocalSpawner>`（D-M1-15）、timer 插件的 sink 只持 `Weak<TimerService>`。
//!
//! ## 两条契约
//!
//! - **不得在 `schedule` 返回前同步调 sink**：到点任务是一条 `spawn_local` 出去的本地任务，`schedule`
//!   只把它排进队列，不会在返回前 poll 它；
//! - `cancel` **幂等**，而且是**真取消**：摘表之后 abort 那条到点任务（所以它不会继续睡到原到期
//!   时刻 —— `u64::MAX` 那种饱和到 `FAR_FUTURE` 的调度也不会在原地挂一辈子）；不存在 / 已到点 /
//!   已取消的 id 静默忽略。任务先醒来、`cancel` 后到的那个次序（单线程内核上两者不会真重叠）由
//!   「到点先摘表再回调」兜住：表里没有它就不回调。

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use cordis_core::{CordisError, ErrorCode};
use cordis_plugin_timer::{ScheduleId, TimerDriver};
use tokio::task::{AbortHandle, LocalSet};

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
    /// 还挂着的调度：身份 → 那条到点任务的取消句柄（`cancel` 直接 abort 它；到点回调时摘掉自己那
    /// 一条，所以表里在 = 还没到点也没被取消）。
    armed: BTreeMap<ScheduleId, AbortHandle>,
    sink: Option<Rc<dyn Fn(ScheduleId)>>,
    /// 内核执行器（`set_sink` / 第一次 `schedule` 时记下）：到点任务要投回它。
    ///
    /// **弱**引用：到点任务由这个 `LocalSet` 拥有、又持 `Rc<Inner>`，这里要是 `Rc` 就是
    /// `LocalSet → 任务 → Rc<Inner> → Rc<LocalSet>` 的强引用环，Drop 掉 Runtime 之后两者都永不释放
    /// （见模块文档）。执行器的寿命由 `Core.local` 保活。
    local: Option<Weak<LocalSet>>,
}

impl fmt::Debug for TokioTimerDriver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.inner.state.borrow();
        f.debug_struct("TokioTimerDriver")
            .field("now", &self.inner.now())
            .field("pending", &state.armed.len())
            .field("has_sink", &state.sink.is_some())
            .field(
                "has_executor",
                &state
                    .local
                    .as_ref()
                    .is_some_and(|local| local.strong_count() > 0),
            )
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
    ///
    /// 记下的是弱引用，所以这里要 `upgrade`：Runtime 还活着（`Core.local` 保活着它）就升级得到；
    /// Runtime 已经被丢掉就按「没有执行器」回 `None`（调用方转成 `internal` 错误，不 panic）。
    fn executor(&self) -> Option<Rc<LocalSet>> {
        if let Some(local) = self.state.borrow().local.as_ref().and_then(Weak::upgrade) {
            return Some(local);
        }
        let current = driving_local()?;
        self.state.borrow_mut().local = Some(Rc::downgrade(&current));
        Some(current)
    }

    /// 到点：**先摘表再回调**（与 `ManualClock` / `TimerService` 同一口径：回调里的 `cancel` 与再排期
    /// 不会撞借用，被取消的 id 也不会双触发）。
    fn fire(&self, id: ScheduleId) {
        let sink = {
            let mut state = self.state.borrow_mut();
            if state.armed.remove(&id).is_none() {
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
            ScheduleId::new(state.next_id)
        };
        // 一条本地任务睡到那一毫秒：到点醒来时表里还有它才算数（被 cancel 的已经被 abort，醒不来）。
        // 投出去的任务不会在 `schedule` 返回前被 poll —— 契约那条「不得同步调 sink」由此成立。
        let inner = self.inner.clone();
        let deadline = deadline_of(self.inner.base, at_ms);
        let task = local.spawn_local(async move {
            tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)).await;
            inner.fire(id);
        });
        // 记下取消句柄（JoinHandle 本身丢掉 = 不 join 它，任务照常自己跑完）。
        self.inner
            .state
            .borrow_mut()
            .armed
            .insert(id, task.abort_handle());
        Ok(id)
    }

    fn cancel(&self, id: ScheduleId) {
        // 幂等：不在表里（不存在 / 已到点 / 已取消）就什么都不做。
        let armed = self.inner.state.borrow_mut().armed.remove(&id);
        if let Some(armed) = armed {
            // 真取消：那条任务不再睡到原到期时刻（否则 `FAR_FUTURE` 的调度会一直挂着）。
            armed.abort();
        }
    }

    fn set_sink(self: Rc<Self>, sink: Rc<dyn Fn(ScheduleId)>) {
        let mut state = self.inner.state.borrow_mut();
        state.sink = Some(sink);
        // 内核执行器就在这一刻记下来（弱引用，见模块文档）：`set_sink` 由 `TimerPlugin` 在激活 / 卸载
        // 的路上（内核线程、执行器正在驱动）调用，之后的 `schedule` 即使发生在 `block_on` 之外也
        // 投得回同一个 `LocalSet`。
        if let Some(local) = driving_local() {
            state.local = Some(Rc::downgrade(&local));
        }
    }
}

/// 驱动内部两条回归（评审第 2 轮的 M1 / m1）：引用不成环、cancel 是真取消。
///
/// 这两条要看的是驱动的**内部状态**（执行器的弱引用、排期表与到点任务的持有关系），所以落在单元测试
/// 里；行为面的判定仍在 `tests/timer_driver.rs`（只判结果、不判时刻）。
#[cfg(test)]
mod tests {
    use super::*;
    use cordis_plugin_timer::{TimerPlugin, TIMER_KEY};
    use serde_json::Value;

    use crate::{yield_now, Runtime, RuntimeConfig, RuntimeHandle};

    /// 装好一个「Runtime + timer 插件（真驱动）」的现场，返回 (Runtime, 句柄, 根上下文, 驱动)。
    fn armed() -> (
        Runtime,
        RuntimeHandle,
        cordis_core::Context,
        Rc<TokioTimerDriver>,
    ) {
        let runtime = Runtime::builder(RuntimeConfig::default())
            .build()
            .expect("建 Runtime");
        let handle = runtime.handle();
        let root = runtime.root_context();
        let driver = Rc::new(TokioTimerDriver::new());
        let fiber = root
            .plugin(TimerPlugin::new(driver.clone()), Value::Null)
            .expect("装 timer 插件");
        handle
            .block_on(fiber.await_settled())
            .expect("驱动逻辑环")
            .expect("timer 插件激活");
        (runtime, handle, root, driver)
    }

    /// M1：驱动的执行器引用必须是**弱**的 —— 有没跑完的到点任务时 Drop 掉 Runtime，执行器也要释放。
    ///
    /// 到点任务由 `LocalSet` 拥有、又持 `Rc<Inner>`；`Inner` 要是强持 `LocalSet` 就是
    /// `LocalSet → 任务 → Rc<Inner> → Rc<LocalSet>` 的强引用环，Drop 掉 Runtime 之后两者都永不释放
    /// （把 `state.local` 改回 `Rc` 这条用例立刻红：下面第一个 `upgrade` 在 Drop 之后仍会成功）。
    #[test]
    fn dropping_the_runtime_releases_the_executor_with_pending_sleeps() {
        let (runtime, _handle, root, driver) = armed();
        let service = root.get(&TIMER_KEY).expect("timer 服务");
        // 一条远期调度：那条 `sleep_until` 任务还挂在执行器上（Drop Runtime 时它肯定没跑完）。
        let _scheduled = service
            .timeout(&root, || {}, 60_000)
            .expect("排一次远期 timeout");
        let armed = driver
            .inner
            .state
            .borrow()
            .local
            .clone()
            .expect("set_sink 时记下了执行器");
        assert!(
            armed.upgrade().is_some(),
            "Runtime 活着时执行器还活着（记录的是弱引用，指向的就是这个 LocalSet）"
        );
        // 不关停就丢掉 Runtime：这正是「Drop 掉 Runtime 时还有没跑完的 sleep 任务」那条路径。
        drop(runtime);
        assert!(
            armed.upgrade().is_none(),
            "Drop 掉 Runtime 之后执行器（LocalSet）必须被释放：驱动里那份引用要是强的就会与到点任务成环"
        );
        assert!(
            driver.inner.executor().is_none(),
            "升级失败按「没有执行器」处理（schedule 会回 internal，不 panic）"
        );
    }

    /// m1：`cancel` 是真取消 —— abort 那条到点任务，它不再睡到原到期时刻、也不再持着驱动的状态。
    ///
    /// 观测量是 `Rc<Inner>` 的强计数：排期后到点任务持一份（+1），cancel + 驱动一轮之后那份要还回来。
    /// 不 abort 的话它会一直占到原到期时刻（这里是 30 秒），计数不会回落。
    #[test]
    fn cancelling_aborts_the_sleeping_task_so_it_stops_holding_the_driver() {
        let (_runtime, handle, root, driver) = armed();
        let service = root.get(&TIMER_KEY).expect("timer 服务");
        let idle = Rc::strong_count(&driver.inner);
        let scheduled = service
            .timeout(&root, || {}, 30_000)
            .expect("排一次远期 timeout");
        let with_task = Rc::strong_count(&driver.inner);
        assert!(
            with_task > idle,
            "到点任务持着驱动的状态（idle={idle}, with_task={with_task}）"
        );
        // dispose → TimerService → driver.cancel → abort。
        scheduled.dispose();
        assert!(
            driver.inner.state.borrow().armed.is_empty(),
            "取消之后排期表是空的（表里在 = 还没到点也没被取消）"
        );
        // abort 要等执行器再驱动一轮才把那条任务丢掉。
        let mut after = with_task;
        for _ in 0..64 {
            handle.block_on(yield_now()).expect("驱动一轮");
            after = Rc::strong_count(&driver.inner);
            if after == idle {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            after, idle,
            "cancel 之后那条 sleep 任务应当被 abort 掉、不再持着驱动的状态（不 abort 会占到原到期时刻）"
        );
    }
}
