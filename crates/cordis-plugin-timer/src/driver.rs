//! 时间驱动的注入端口（API-28）：[`TimerDriver`] / [`ScheduleId`] / [`ManualClock`]。
//!
//! 时间源**不进内核**（不变式 6 的 Clock 条款，D-M3-05）：[`TimerDriver`] 定义在本 crate，内核不认识
//! 它；默认实现是 cordis-runtime 的活（M3 的 T7 卡），测试用手控的 [`ManualClock`]，所以时间语义可以
//! 确定性判定、不靠 sleep。
//!
//! ## 驱动要守的两条
//!
//! - [`TimerDriver::schedule`] 的失败**原样上抛**：TimerService 不建表项、不注册 effect（不留半条调度）；
//! - sink 是 Rc<dyn Fn(ScheduleId)>（!Send），**只能在内核线程上被调用**；跨线程的事件由驱动自己搬回来。

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt;
use std::rc::Rc;

use cordis_core::CordisError;

/// 调度身份：schedule 返回它，驱动回调 sink 与 cancel 都按它认领（API-28）。
///
/// 号由驱动自己发：TimerService 只把它当不透明句柄传回去（不假设它从 0 开始、也不假设连续）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ScheduleId(u64);

impl ScheduleId {
    /// 按原始序号造一个身份（驱动侧发号用）。
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// 原始序号（驱动自己发的号）。
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// 时间驱动（API-28）：宿主注入的时间端口。
///
/// TimerService 只看这个 trait：读时间（now）、排期（schedule）、取消（cancel）、装回调（set_sink）。
/// 单线程：全部方法都在内核线程上被调用。
pub trait TimerDriver: 'static {
    /// 单调时钟毫秒。起点由驱动定，TimerService 只做差值（now() + delay）。
    fn now(&self) -> u64;

    /// 在 at_ms（[`TimerDriver::now`] 的同一刻度）到点时调一次 sink，返回这次调度的身份。
    ///
    /// # 契约：**不得在返回前同步调 sink**
    ///
    /// 即使 `at_ms <= now()`（延迟 0、或到期时刻已过），回调也必须**异步**到来 —— 服务要拿到返回的
    /// id 才把它记进表项，所以在返回前 fire 出来的那个 id 会被当成「不在表里」丢掉，随后那一次
    /// arming 也被拒绝提交（见下）。违约的代价是**那一 tick 丢了**（重复形态的槽位因此停摆），
    /// 但不会 panic、不会双触发、也不会在服务的 armed 表里留孤儿条目（服务会把这个 id 在驱动那边
    /// 取消掉）。真实驱动（tokio time / 线程 + 队列）本来就不会在 schedule 里回调，这条是给
    /// 自写驱动的硬约束。
    ///
    /// # Errors
    ///
    /// 驱动拒绝排期时（执行器已关 / 资源耗尽）返回错误：错误**原样上抛**给调用方，
    /// TimerService 不建表项、不注册 effect。
    fn schedule(&self, at_ms: u64) -> Result<ScheduleId, CordisError>;

    /// 取消一次调度。**幂等**：不存在的 id 静默忽略（取消与触发竞争的兜底）。
    fn cancel(&self, id: ScheduleId);

    /// 装回调（由 TimerService 在插件激活时注入）。sink 只能在内核线程上被调用。
    fn set_sink(self: Rc<Self>, sink: Rc<dyn Fn(ScheduleId)>);
}

/// 手控时钟（API-28）：测试用驱动，时间只在 [`ManualClock::advance`] 时前进。
///
/// - [`ManualClock::advance`]：把时间推进 ms，再**按到期时刻升序**把这一次到期的调度各触发一次
///   （回调里新排的调度不在这一 pass 里触发 —— 「到期时刻已过只触发一次、不追补」）；
/// - [`ManualClock::pending`]：还没触发的调度数；
/// - [`ManualClock::scheduled_at`]：已排期的到期时刻（时刻刻度，升序）。
///
/// ## 例子
///
/// ```
/// use std::rc::Rc;
/// use cordis_plugin_timer::{ManualClock, ScheduleId, TimerDriver};
///
/// let clock: Rc<ManualClock> = Rc::new(ManualClock::new());
/// let driver: Rc<dyn TimerDriver> = clock.clone();
/// let seen = Rc::new(std::cell::Cell::new(0u32));
/// let hits = seen.clone();
/// driver.clone().set_sink(Rc::new(move |_id: ScheduleId| hits.set(hits.get() + 1)));
///
/// let _id = driver.schedule(100).unwrap();
/// assert_eq!(clock.pending(), 1);
/// assert_eq!(clock.scheduled_at(), vec![100]);
///
/// clock.advance(99);
/// assert_eq!(seen.get(), 0, "没到点不触发");
/// clock.advance(1);
/// assert_eq!(seen.get(), 1, "到点触发一次");
/// assert_eq!(clock.pending(), 0, "触发过的调度不再挂着");
/// ```
pub struct ManualClock {
    state: RefCell<ClockState>,
}

#[derive(Default)]
struct ClockState {
    now: u64,
    next_id: u64,
    /// 挂着的调度：身份 → 到期时刻（真正的触发序按 (到期时刻, 身份) 排）。
    deadlines: BTreeMap<ScheduleId, u64>,
    sink: Option<Rc<dyn Fn(ScheduleId)>>,
}

impl fmt::Debug for ManualClock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.state.borrow();
        f.debug_struct("ManualClock")
            .field("now", &state.now)
            .field("pending", &state.deadlines.len())
            .field("scheduled_at", &Self::sorted(&state))
            .field("has_sink", &state.sink.is_some())
            .finish()
    }
}

impl ManualClock {
    /// 造一只从 0 开始的手控时钟（还没装 sink：要先 [`TimerDriver::set_sink`] 才会回调）。
    pub fn new() -> Self {
        Self {
            state: RefCell::new(ClockState::default()),
        }
    }

    /// 当前时刻（毫秒，从 0 起）。
    pub fn now(&self) -> u64 {
        self.state.borrow().now
    }

    /// 把时间推进 ms 毫秒，并把这一次到期的调度各触发一次（按到期时刻升序、不追补）。
    ///
    /// 回调里新排的调度（含 interval 的下一 tick）在本 pass 里**不**触发：到期时刻已过的调度
    /// 只算一次（方案 §8.1 的失败路径表）。
    pub fn advance(&self, ms: u64) {
        // 先把「这一 pass 的到期清单」拍下来（按 (到期时刻, 身份) 排），再放开借用逐个触发：
        // 触发期间的回调可以任意排期 / 取消（含取消清单里后面的那几条）。
        let (now, sink, due) = {
            let mut state = self.state.borrow_mut();
            state.now += ms;
            let now = state.now;
            let mut due: Vec<(u64, ScheduleId)> = state
                .deadlines
                .iter()
                .filter(|(_, at)| **at <= now)
                .map(|(id, at)| (*at, *id))
                .collect();
            due.sort_unstable();
            (now, state.sink.clone(), due)
        };

        for (_, id) in due {
            // 清单里排着、但已被（回调里的 cancel / dispose）摘掉的：静默丢。
            let fired =
                matches!(self.state.borrow_mut().deadlines.remove(&id), Some(at) if at <= now);
            if fired {
                if let Some(sink) = &sink {
                    sink(id);
                }
            }
        }
    }

    /// 还没触发的调度数。
    pub fn pending(&self) -> usize {
        self.state.borrow().deadlines.len()
    }

    /// 已排期的到期时刻（毫秒刻度，升序）。
    pub fn scheduled_at(&self) -> Vec<u64> {
        Self::sorted(&self.state.borrow())
    }

    fn sorted(state: &ClockState) -> Vec<u64> {
        let mut at: Vec<u64> = state.deadlines.values().copied().collect();
        at.sort_unstable();
        at
    }
}

impl Default for ManualClock {
    fn default() -> Self {
        Self::new()
    }
}

impl TimerDriver for ManualClock {
    fn now(&self) -> u64 {
        ManualClock::now(self)
    }

    fn schedule(&self, at_ms: u64) -> Result<ScheduleId, CordisError> {
        let mut state = self.state.borrow_mut();
        state.next_id += 1;
        let id = ScheduleId::new(state.next_id);
        state.deadlines.insert(id, at_ms);
        Ok(id)
    }

    fn cancel(&self, id: ScheduleId) {
        self.state.borrow_mut().deadlines.remove(&id);
    }

    fn set_sink(self: Rc<Self>, sink: Rc<dyn Fn(ScheduleId)>) {
        self.state.borrow_mut().sink = Some(sink);
    }
}
