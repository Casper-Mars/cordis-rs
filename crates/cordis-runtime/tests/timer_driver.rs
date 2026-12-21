//! API-32 的真时钟定时驱动（`TokioTimerDriver`）用例：**只判结果，不判时刻**（A-3 的缓解口径）。
//!
//! 真驱动本体是 `cordis_runtime::TokioTimerDriver`（tokio `time` + `LocalSet::spawn_local`）：这里走
//! 「宿主注入驱动 → `TimerPlugin` → `TimerService`」这条真路径，判的是结果（到点完成了没有、
//! 取消之后还触不触发、interval 收到几次 tick），**不判**具体时刻。
//!
//! 驱动层还补两条：没有内核执行器时 `schedule` 回错（不 panic）；`cancel` 幂等。
//! 手控时钟的确定性判定仍在 `crates/cordis-plugin-timer/tests/timer.rs`（T1 / T2 的十条编号用例）。

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use cordis_core::{Context, ErrorCode, FiberState};
use cordis_plugin_timer::{Interval, ScheduleId, TimerDriver, TimerPlugin, TIMER_KEY};
use cordis_runtime::{Runtime, RuntimeConfig, RuntimeHandle, TokioTimerDriver};
use serde_json::Value;

/// 装好 timer 插件的一次现场（§9.2 第 3 步：宿主造驱动、交给插件）。
struct Timers {
    /// 持有 Runtime：丢了它执行器就跟着没了。
    runtime: Runtime,
    handle: RuntimeHandle,
    root: Context,
}

impl Timers {
    fn build() -> Self {
        let runtime = Runtime::builder(RuntimeConfig::default())
            .build()
            .expect("建 Runtime");
        let handle = runtime.handle();
        let root = runtime.root_context();
        let driver = Rc::new(TokioTimerDriver::new());
        let fiber = root
            .plugin(TimerPlugin::new(driver), Value::Null)
            .expect("装 timer 插件");
        handle
            .block_on(fiber.await_settled())
            .expect("驱动逻辑环")
            .expect("timer 插件激活");
        assert_eq!(fiber.state(), FiberState::Active, "timer 插件激活");
        Self {
            runtime,
            handle,
            root,
        }
    }

    fn shutdown(self) {
        self.handle
            .block_on(self.handle.shutdown())
            .expect("驱动关闭");
        drop(self.runtime);
    }
}

/// T1-B2 的真时钟面：到点完成、句柄取消、interval 的读被 tick 完成 —— 全在真时钟驱动上走一遍。
///
/// （姓名沿用 `t1_b2_` 前缀，但没和 `cordis-plugin-timer/tests/timer.rs` 里的
/// `t1_b2_timeout_once_rejects_on_owner_disposal` / `t1_b2_timeout_handle_cancels` 撞名。）
#[test]
fn t1_b2_tokio_driver_fires_timeouts_and_honours_cancellation() {
    let timers = Timers::build();
    let service = timers.root.get(&TIMER_KEY).expect("timer 服务");

    // 1. timeout_once：真时钟下到点完成（只判 Ok(())，不判时刻）。
    //    排期发生在 block_on 之外（执行器是 set_sink 时记下的那一个），这是宿主最常见的写法。
    let result = timers
        .handle
        .block_on(service.timeout_once(&timers.root, 20))
        .expect("驱动逻辑环");
    assert_eq!(result, Ok(()), "真时钟下 timeout_once 到点完成");

    // 2. timeout 的回调到点触发一次：用一次更长的 timeout_once 把执行器驱动足够久，
    //    之后再看那次 10ms 的回调有没有跑过（不判它具体在什么时刻跑）。
    let fired = Rc::new(Cell::new(0u32));
    let counter = fired.clone();
    let _scheduled = service
        .timeout(&timers.root, move || counter.set(counter.get() + 1), 10)
        .expect("排一次 timeout");
    let result = timers
        .handle
        .block_on(service.timeout_once(&timers.root, 80))
        .expect("驱动逻辑环");
    assert_eq!(result, Ok(()));
    assert_eq!(fired.get(), 1, "真时钟下 timeout 的回调到点触发一次");

    // 3. cancel 之后不再触发：dispose 摘掉句柄与驱动上的那条调度。
    let cancelled = Rc::new(Cell::new(0u32));
    let counter = cancelled.clone();
    let scheduled = service
        .timeout(&timers.root, move || counter.set(counter.get() + 1), 10)
        .expect("排一次 timeout");
    scheduled.dispose();
    let result = timers
        .handle
        .block_on(service.timeout_once(&timers.root, 80))
        .expect("驱动逻辑环");
    assert_eq!(result, Ok(()));
    assert_eq!(cancelled.get(), 0, "取消之后回调不再触发");

    // 4. interval：读被下一个 tick 完成（至少收到一次 tick，不判时刻）。
    let interval: Interval = service.interval(&timers.root, 15).expect("interval");
    let tick = timers.handle.block_on(interval.next()).expect("驱动逻辑环");
    assert_eq!(tick, Ok(Some(())), "interval 的读被下一个 tick 完成");
    interval.close();

    timers.shutdown();
}

/// 驱动自己的两条小账：没有内核执行器时回错（不 panic）、`cancel` 幂等。
#[test]
fn a_driver_without_a_kernel_executor_reports_an_error_instead_of_panicking() {
    let driver = Rc::new(TokioTimerDriver::new());
    // 没 set_sink 过、也不在任何 Runtime 的 block_on 里：没有可投的执行器 → 回 internal，不 panic。
    let error = driver
        .schedule(driver.now() + 10)
        .expect_err("没有内核执行器时 schedule 应当回错");
    assert_eq!(error.code, ErrorCode::Internal, "拒绝排期用 internal 码");
    // 取消一个不存在的 id 静默忽略（取消与触发竞争的兜底）。
    driver.cancel(ScheduleId::new(7));
    driver.cancel(ScheduleId::new(7));
}

/// `now()` 是单调毫秒（跑在真时钟上）：时间往前走，刻度就往前走。
#[test]
fn now_advances_on_the_real_clock() {
    let driver = TokioTimerDriver::new();
    let start = driver.now();
    let until = Instant::now() + Duration::from_secs(5);
    while driver.now() == start && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        driver.now() > start,
        "now() 是单调毫秒：真实时间往前走之后刻度也要往前"
    );
}
