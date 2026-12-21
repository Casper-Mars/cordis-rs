//! 真时钟（非手控）的等价用例：**只判结果，不判时刻**。
//!
//! 真时钟驱动的本体是 M3 的 T7 卡（cordis-runtime 的 TokioTimerDriver）；这里在测试内自建一个
//! std 时钟驱动（只用 std，不引异步运行时），证明 TimerService 的语义在真实时间下同样成立：
//! timeout_once 会到点完成、interval 的 next() 会等到下一个 tick、close / 释放之后该 settle 的都 settle。
//!
//! 为了让测试确定（不 flaky），时间读的是真实的 Instant，触发由测试在自己这一线程上显式 pump
//! （sink 只能在内核线程上被调用，见 TimerDriver 的约定）；到期清单与触发顺序**复用 [`ManualClock`]
//! 那一份实现**（pump 只把真实流逝的时间喂给它），不在这里另写第二份。

use std::future::Future;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};
use std::time::{Duration, Instant};

use cordis_core::{Context, CordisError, LocalBoxFuture, Plugin};
use cordis_plugin_timer::{Interval, ManualClock, ScheduleId, TimerDriver, TimerPlugin, TIMER_KEY};
use serde_json::Value;

/// 真时钟驱动：now() 读真实流逝毫秒（Instant）；**到期清单与触发顺序不在这里另写一份** ——
/// schedule / cancel / set_sink 全交给 [`ManualClock`]，pump 只把「真实流逝了多少毫秒」推给它。
struct RealClockDriver {
    start: Instant,
    clock: Rc<ManualClock>,
}

impl RealClockDriver {
    fn new() -> Rc<Self> {
        Rc::new(Self {
            start: Instant::now(),
            clock: Rc::new(ManualClock::new()),
        })
    }

    /// 把真实流逝的时间推给手控时钟：`ManualClock::advance` 的到期清单与触发逻辑就是唯一实现。
    fn pump(&self) {
        let delta = self.now().saturating_sub(self.clock.now());
        if delta > 0 {
            self.clock.advance(delta);
        }
    }
}

impl TimerDriver for RealClockDriver {
    fn now(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    fn schedule(&self, at_ms: u64) -> Result<ScheduleId, CordisError> {
        self.clock.schedule(at_ms)
    }

    fn cancel(&self, id: ScheduleId) {
        self.clock.cancel(id);
    }

    fn set_sink(self: Rc<Self>, sink: Rc<dyn Fn(ScheduleId)>) {
        self.clock.clone().set_sink(sink);
    }
}

/// 推着真时钟走，直到 future 完成（上限 5 秒；只判结果不判时刻）。
fn drive_until<F: Future>(clock: &RealClockDriver, future: F) -> F::Output {
    let waker = Waker::noop();
    let mut task = TaskContext::from_waker(waker);
    let mut future = pin!(future);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut task) {
            return value;
        }
        clock.pump();
        assert!(
            Instant::now() < deadline,
            "真时钟驱动在 5 秒内没有把 future 推到完成"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

struct Owner;

impl Plugin for Owner {
    type Config = Value;

    fn name(&self) -> &str {
        "timer-realtime-owner"
    }

    fn apply(
        self: Rc<Self>,
        _ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async { Ok(()) })
    }
}

/// 真时钟下走一遍：timeout_once 到点完成 → interval 的读被下一个 tick 完成 → close 后读 settle 为
/// 迭代结束 → 释放后账本归零。只判结果，不判具体时刻。
#[test]
fn realtime_driver_fires_timeout_and_interval_without_a_manual_clock() {
    let root = Context::root();
    let driver = RealClockDriver::new();
    let plugin_driver: Rc<dyn TimerDriver> = driver.clone();
    let timer_fiber = root
        .plugin(TimerPlugin::new(plugin_driver), Value::Null)
        .expect("装 timer 插件");
    drive_until(&driver, timer_fiber.await_settled()).expect("timer 插件激活");
    let service = root.get(&TIMER_KEY).expect("timer 服务");
    let owner_fiber = root.plugin(Owner, Value::Null).expect("装 owner fiber");
    drive_until(&driver, owner_fiber.await_settled()).expect("owner 激活");
    let owner = owner_fiber.ctx();

    // timeout_once：真实等待一次超时（只判 Ok(())）。
    let result = drive_until(&driver, service.timeout_once(&owner, 20));
    assert_eq!(result, Ok(()), "真时钟下 timeout_once 到点完成");

    // interval：真实等待下一个 tick 完成一次读。
    let interval: Interval = service.interval(&owner, 20).expect("interval");
    let read = interval.next();
    let result = drive_until(&driver, read);
    assert_eq!(
        result,
        Ok(Some(())),
        "真时钟下 interval 的读被下一个 tick 完成"
    );
    let ledger = service.ledger();
    assert_eq!(ledger.pending, 1, "interval 句柄还活着");
    assert!(
        ledger.fired >= 2,
        "timeout_once 与 interval 各触发过：{ledger:?}"
    );

    // 挂着一个还没到点的读，然后 close：它 settle 为迭代结束。
    let mut pending_read = Box::pin(interval.next());
    let waker = Waker::noop();
    let mut task = TaskContext::from_waker(waker);
    assert!(
        pending_read.as_mut().poll(&mut task).is_pending(),
        "下一个读还没到点"
    );
    interval.close();
    assert_eq!(
        pending_read.as_mut().poll(&mut task),
        Poll::Ready(Ok(None)),
        "close 之后读 settle 为迭代结束"
    );

    // 释放 owner：账本归零。
    drive_until(&driver, owner_fiber.dispose());
    let ledger = service.ledger();
    assert_eq!(ledger.pending, 0, "释放后账本 pending 归零：{ledger:?}");
}
