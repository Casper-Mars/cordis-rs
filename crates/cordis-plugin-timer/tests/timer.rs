//! timer 插件的行为项用例（方案 §10.1 的 T1 / T2 十条编号）+ AC 用例 + §8.1 的失败路径。
//!
//! 时间全部用手控时钟（[`ManualClock`]）：不靠真实 sleep，断言确定。
//!
//! | 用例 | 判据 |
//! | --- | --- |
//! | t1_b1_service_surface_and_no_deprecated_aliases | 方法面存在 + deprecated 别名不移植（D-M3-11） |
//! | t1_b2_timeout_once_rejects_on_owner_disposal | AC-02：owner 释放 → timer.disposed |
//! | t1_b2_timeout_handle_cancels | 带回调的句柄可取消 |
//! | t1_b3_interval_callback_stops_after_dispose | dispose 后不再 tick |
//! | t1_b4_interval_completes_one_read_per_tick | AC-03：三个 tick + 两个并发读，第三个 tick 不补发 |
//! | t1_b5_close_settles_pending_reads | close 后挂着的读全部 settle |
//! | t2_b1_disposal_flag_is_set_before_cancel | 释放顺序「先置 disposed 再取消」+ 账本归零 |
//! | t2_b2_wrappers_are_inert_after_owner_disposal | AC-04：释放后包装再调用静默 no-op |
//! | t2_b3_throttle_drops_the_trailing_call_when_asked | throttle 的 remaining 与 no_trailing |
//! | t2_b4_debounce_restarts_the_window | 连续三次触发只回调一次 |
//! | t2_b5_scheduled_does_not_forward_callback_outputs | 不转发回调返回值（类型层）+ dispose 幂等 |
//!
//! 其余用例是 §8.1 失败路径表的逐行判定（驱动失败 / 陈旧身份 / 回调 panic / 卸载期注册 /
//! 到期时刻已过）与插件卸载。

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::pin::{pin, Pin};
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::{
    Context, CordisError, ErrorCode, Fiber, LocalBoxFuture, LogLevel, LogRecord, LogSink, Plugin,
};
use cordis_plugin_timer::{
    ManualClock, ScheduleId, Scheduled, TimerDriver, TimerLedger, TimerPlugin, TimerService,
    DISPOSED_CODE, NAME, TIMER_KEY,
};
use serde_json::Value;

// ---- 驱动 ----

/// 每次 poll 都复 poll 到完成的最小驱动（与 core / loader 的测试驱动同一写法）。
fn block_on<F: Future>(future: F) -> F::Output {
    let waker = Waker::noop();
    let mut task = TaskContext::from_waker(waker);
    let mut future = pin!(future);
    for _ in 0..200_000 {
        if let Poll::Ready(value) = future.as_mut().poll(&mut task) {
            return value;
        }
    }
    panic!("future did not settle within 200000 polls");
}

/// poll 一次（判「挂着的读还没完成」用）。
fn poll_ready<F: Future>(future: &mut Pin<Box<F>>) -> Option<F::Output> {
    let waker = Waker::noop();
    let mut task = TaskContext::from_waker(waker);
    match future.as_mut().poll(&mut task) {
        Poll::Ready(value) => Some(value),
        Poll::Pending => None,
    }
}

/// 计数回调（timer 的回调是 FnMut() -> R：这里的返回值是 ()）。
fn bump(hits: &Rc<Cell<u32>>) -> impl FnMut() + 'static {
    let hits = hits.clone();
    move || hits.set(hits.get() + 1)
}

/// 什么都不做的插件：用来造一条「owner fiber」（timer 的调度挂在它的 effect 上）。
struct Owner;

impl Plugin for Owner {
    type Config = Value;

    fn name(&self) -> &str {
        "timer-test-owner"
    }

    fn apply(
        self: Rc<Self>,
        _ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async { Ok(()) })
    }
}

// ---- 测试骨架 ----

struct Setup {
    root: Context,
    clock: Rc<ManualClock>,
    service: Rc<TimerService>,
    /// owner fiber 的上下文：timer 的调度挂在它的 effect 上。
    owner: Context,
    owner_fiber: Fiber,
    timer_fiber: Fiber,
}

impl Setup {
    /// 释放 owner fiber（跑它的 effect 清理 → timer 的释放路径）。
    fn dispose_owner(&self) {
        block_on(self.owner_fiber.dispose());
    }
}

/// 装 timer 插件 + 一条 owner fiber（手控时钟）。
fn setup() -> Setup {
    let root = Context::root();
    let clock: Rc<ManualClock> = Rc::new(ManualClock::new());
    let driver: Rc<dyn TimerDriver> = clock.clone();
    let timer_fiber = root
        .plugin(TimerPlugin::new(driver), Value::Null)
        .expect("装 timer 插件");
    block_on(timer_fiber.await_settled()).expect("timer 插件激活");
    let service = root.get(&TIMER_KEY).expect("timer 服务");
    let owner_fiber = root.plugin(Owner, Value::Null).expect("装 owner fiber");
    block_on(owner_fiber.await_settled()).expect("owner 激活");
    let owner = owner_fiber.ctx();
    Setup {
        root,
        clock,
        service,
        owner,
        owner_fiber,
        timer_fiber,
    }
}

// ---- 记录日志的 sink（回调 panic 的 warn 判据）----

#[derive(Default)]
struct RecordingSink {
    records: RefCell<Vec<LogRecord>>,
}

impl LogSink for RecordingSink {
    fn log(&self, record: &LogRecord) {
        self.records.borrow_mut().push(record.clone());
    }
}

impl RecordingSink {
    fn warnings(&self) -> Vec<LogRecord> {
        self.records
            .borrow()
            .iter()
            .filter(|record| record.level == LogLevel::Warn)
            .cloned()
            .collect()
    }
}

// ---- T1：timeout 与 interval ----

/// T1-B1：TimerService 的方法面（timeout / timeout_once / interval / interval_callback / debounce /
/// throttle + ledger）各真调一次，且 deprecated 的 setTimeout / setInterval 别名不移植（D-M3-11）。
#[test]
fn t1_b1_service_surface_and_no_deprecated_aliases() {
    let env = setup();
    assert_eq!(NAME, "timer", "插件名与服务名都是 timer");
    assert_eq!(TIMER_KEY.name(), "timer");
    // 服务面：按名字查与按 TIMER_KEY 查是同一份实现（宿主与插件都从 ctx 取）。
    let by_name = env.root.service("timer").expect("timer 服务按名字可查");
    assert!(by_name.downcast_ref::<TimerService>().is_some());

    // 六个方法各真调一次。
    let hits = Rc::new(Cell::new(0u32));
    let timeout = env
        .service
        .timeout(&env.owner, bump(&hits), 100)
        .expect("timeout");
    let interval_callback = env
        .service
        .interval_callback(&env.owner, bump(&hits), 100)
        .expect("interval_callback");
    let interval = env.service.interval(&env.owner, 100).expect("interval");
    let debounce = env
        .service
        .debounce(&env.owner, bump(&hits), 100)
        .expect("debounce");
    let throttle = env
        .service
        .throttle(&env.owner, bump(&hits), 100, true)
        .expect("throttle");
    let mut once = Box::pin(env.service.timeout_once(&env.owner, 100));

    // 账本：六条调度各计一条（timeout / interval_callback / interval / debounce / throttle / timeout_once）。
    assert_eq!(
        env.service.ledger(),
        TimerLedger {
            pending: 6,
            fired: 0,
            disposed_reads: 0
        }
    );

    // 一次真实调用：到点各触发一次（throttle / debounce 还没被触发）。
    env.clock.advance(100);
    assert_eq!(hits.get(), 2, "timeout 与 interval_callback 各回调一次");
    assert_eq!(poll_ready(&mut once), Some(Ok(())), "timeout_once 到点完成");
    assert_eq!(
        env.service.ledger().fired,
        4,
        "timeout / interval_callback / interval 的 tick / timeout_once 各触发一次"
    );

    // interval 的读由下一个 tick 完成；两个包装各真调一次。
    let mut interval_read = Box::pin(interval.next());
    assert!(
        poll_ready(&mut interval_read).is_none(),
        "下一个 tick 还没到"
    );
    throttle.trigger();
    assert_eq!(hits.get(), 3, "throttle 的第一次触发立即回调");
    debounce.trigger();
    env.clock.advance(100);
    assert_eq!(
        poll_ready(&mut interval_read),
        Some(Ok(Some(()))),
        "下一个 tick 完成 interval 的读"
    );
    assert_eq!(
        hits.get(),
        5,
        "interval_callback 与 debounce 的窗口各回调一次"
    );
    assert_eq!(env.service.ledger().fired, 8);
    assert!(!debounce.is_disposed() && !throttle.is_disposed());
    assert!(!timeout.is_disposed() && !interval_callback.is_disposed());
    interval.close();

    // D-M3-11：deprecated 的 JS 别名不移植 —— 公开面（src）里出现即红。
    for source in [
        include_str!("../src/lib.rs"),
        include_str!("../src/service.rs"),
        include_str!("../src/plugin.rs"),
        include_str!("../src/driver.rs"),
        include_str!("../src/read.rs"),
    ] {
        assert!(
            !source.contains("set_timeout") && !source.contains("set_interval"),
            "setTimeout / setInterval 别名不移植（D-M3-11）：Rust 侧没有 JS profile 要兼容"
        );
    }
}

/// T1-B2（AC-02）：owner 释放后，挂着的 timeout_once 读以 timer.disposed 完成。
#[test]
fn t1_b2_timeout_once_rejects_on_owner_disposal() {
    let env = setup();
    let mut once = Box::pin(env.service.timeout_once(&env.owner, 100));
    assert!(poll_ready(&mut once).is_none(), "还没到点，读挂着");
    assert_eq!(env.service.ledger().pending, 1);
    assert_eq!(env.clock.scheduled_at(), vec![100]);

    env.dispose_owner();

    let error = poll_ready(&mut once)
        .expect("owner 释放后读被 settle")
        .expect_err("以 timer.disposed 失败");
    assert_eq!(
        error.code,
        ErrorCode::TimerDisposed,
        "AC-02：码是 timer.disposed（ErrorCode 的加性变体，方案 §6.5 的第一行）"
    );
    assert_eq!(error.code.as_str(), "timer.disposed", "机读码字符串");
    assert_eq!(
        DISPOSED_CODE,
        ErrorCode::TimerDisposed.as_str(),
        "DISPOSED_CODE 常量与 ErrorCode 的码字符串是同一个值（防漂移）"
    );
    assert_eq!(
        error.message, "context has been disposed",
        "message 含 context has been disposed（AC-02 的判定文本）"
    );
    assert_eq!(
        error.to_string(),
        "timer.disposed: context has been disposed",
        "Display = 码 + 消息"
    );
    assert_eq!(
        env.service.ledger(),
        TimerLedger {
            pending: 0,
            fired: 0,
            disposed_reads: 1
        },
        "释放后账本 pending 归零，挂着的读计一次 disposed_reads"
    );
    assert_eq!(env.clock.pending(), 0, "未到期的驱动调度被取消");
}

/// T1-B2 的另一半：带回调的句柄可取消（dispose 之后到点也不调回调）。
#[test]
fn t1_b2_timeout_handle_cancels() {
    let env = setup();
    let hits = Rc::new(Cell::new(0u32));
    let handle = env
        .service
        .timeout(&env.owner, bump(&hits), 100)
        .expect("timeout");
    assert!(!handle.is_disposed());
    handle.dispose();
    assert!(handle.is_disposed(), "dispose 之后 is_disposed 为真");
    env.clock.advance(500);
    assert_eq!(hits.get(), 0, "dispose 之后到点也不调回调");
    assert_eq!(
        env.service.ledger(),
        TimerLedger {
            pending: 0,
            fired: 0,
            disposed_reads: 0
        }
    );
    assert_eq!(env.clock.pending(), 0, "取消把驱动那边的调度也摘了");
}

/// T1-B3：interval 的回调形态在 dispose 之后不再 tick。
#[test]
fn t1_b3_interval_callback_stops_after_dispose() {
    let env = setup();
    let ticks = Rc::new(Cell::new(0u32));
    let handle = env
        .service
        .interval_callback(&env.owner, bump(&ticks), 100)
        .expect("interval_callback");
    env.clock.advance(100);
    env.clock.advance(100);
    assert_eq!(ticks.get(), 2, "每 tick 回调一次");
    handle.dispose();
    env.clock.advance(1_000);
    assert_eq!(ticks.get(), 2, "dispose 之后不再 tick");
    assert_eq!(env.service.ledger().pending, 0, "句柄摘表");
    assert_eq!(env.service.ledger().fired, 2, "触发了两次");
    assert_eq!(env.clock.pending(), 0, "不再排下一 tick");
}

/// T1-B4（AC-03）：三个 tick + 两个并发读 —— 两个读各完成一次，没有等待者的第三个 tick 不补发。
#[test]
fn t1_b4_interval_completes_one_read_per_tick() {
    let env = setup();
    let interval = env.service.interval(&env.owner, 100).expect("interval");
    let mut first = Box::pin(interval.next());
    let mut second = Box::pin(interval.next());
    assert!(poll_ready(&mut first).is_none(), "第一个读挂着");
    assert!(poll_ready(&mut second).is_none(), "第二个读也挂着");

    env.clock.advance(100);
    assert_eq!(
        poll_ready(&mut first),
        Some(Ok(Some(()))),
        "第一个 tick 完成队首（FIFO）"
    );
    assert!(
        poll_ready(&mut second).is_none(),
        "一个 tick 只完成一个读（并发的第二个还在等）"
    );

    env.clock.advance(100);
    assert_eq!(
        poll_ready(&mut second),
        Some(Ok(Some(()))),
        "第二个 tick 完成第二个读"
    );

    env.clock.advance(100); // 第三个 tick：队列空 → 丢弃
    assert_eq!(
        env.service.ledger(),
        TimerLedger {
            pending: 1,
            fired: 3,
            disposed_reads: 0
        },
        "三个 tick 各触发一次（interval 的句柄还计一条 pending）"
    );

    // 不补发：现在才来的读不因「已经被丢掉的 tick」立刻完成（AC-03）。
    let mut third = Box::pin(interval.next());
    assert!(
        poll_ready(&mut third).is_none(),
        "没有等待者的 tick 丢弃、不补发"
    );
    env.clock.advance(100);
    assert_eq!(
        poll_ready(&mut third),
        Some(Ok(Some(()))),
        "新读等的是下一个 tick"
    );
    interval.close();
}

/// T1-B5：close() 之后挂着的读全部 settle（迭代结束 = Ok(None)），且不计 disposed_reads。
#[test]
fn t1_b5_close_settles_pending_reads() {
    let env = setup();
    let interval = env.service.interval(&env.owner, 100).expect("interval");
    let mut reads: Vec<_> = (0..3).map(|_| Box::pin(interval.next())).collect();
    for read in reads.iter_mut() {
        assert!(poll_ready(read).is_none(), "三个读都挂着");
    }
    interval.close();
    for read in reads.iter_mut() {
        assert_eq!(
            poll_ready(read),
            Some(Ok(None)),
            "close 把所有挂着的读 settle 为迭代结束"
        );
    }
    // close 之后的新读也立刻结束（迭代已关闭）。
    let mut after = Box::pin(interval.next());
    assert_eq!(poll_ready(&mut after), Some(Ok(None)));
    assert!(interval.is_disposed());
    assert_eq!(
        env.service.ledger(),
        TimerLedger {
            pending: 0,
            fired: 0,
            disposed_reads: 0
        },
        "close 的 settle 不计入 disposed_reads（那是 owner 释放的账）"
    );
    assert_eq!(env.clock.pending(), 0, "close 也把驱动那边的调度摘了");
}

/// AC-02 的另一半：owner 释放时挂着的 interval 读以 timer.disposed 完成（不是 Ok(None)）。
#[test]
fn owner_release_settles_interval_reads_with_timer_disposed() {
    let env = setup();
    let interval = env.service.interval(&env.owner, 100).expect("interval");
    let mut first = Box::pin(interval.next());
    let mut second = Box::pin(interval.next());
    assert!(poll_ready(&mut first).is_none());
    assert!(poll_ready(&mut second).is_none());

    env.dispose_owner();

    for read in [&mut first, &mut second] {
        let error = poll_ready(read)
            .expect("owner 释放后读被 settle")
            .expect_err("以 timer.disposed 失败");
        assert_eq!(error.code, ErrorCode::TimerDisposed, "码是 timer.disposed");
        assert_eq!(error.message, "context has been disposed");
    }
    assert!(interval.is_disposed());
    assert_eq!(
        env.service.ledger(),
        TimerLedger {
            pending: 0,
            fired: 0,
            disposed_reads: 2
        },
        "两个挂着的读各计一次"
    );
    assert_eq!(env.clock.pending(), 0);

    // 释放之后才来的读：立刻以 timer.disposed 完成（不是迭代结束的 Ok(None)）。
    let mut late = Box::pin(interval.next());
    let error = poll_ready(&mut late)
        .expect("立刻 settle")
        .expect_err("以 timer.disposed 失败");
    assert_eq!(error.code, ErrorCode::TimerDisposed);
    assert_eq!(error.message, "context has been disposed");
}

// ---- T2：debounce / throttle 与释放后惰性 ----

/// 探针驱动：包一层 ManualClock，把 cancel 那一刻「句柄是否已经 disposed」记下来（T2-B1 的顺序判据）。
struct ProbeDriver {
    clock: Rc<ManualClock>,
    handle: RefCell<Option<Rc<Scheduled>>>,
    observed: RefCell<Vec<bool>>,
}

impl ProbeDriver {
    fn new(clock: Rc<ManualClock>) -> Rc<Self> {
        Rc::new(Self {
            clock,
            handle: RefCell::new(None),
            observed: RefCell::new(Vec::new()),
        })
    }

    fn watch(&self, handle: Rc<Scheduled>) {
        *self.handle.borrow_mut() = Some(handle);
    }
}

impl TimerDriver for ProbeDriver {
    fn now(&self) -> u64 {
        self.clock.now()
    }

    fn schedule(&self, at_ms: u64) -> Result<ScheduleId, CordisError> {
        self.clock.schedule(at_ms)
    }

    fn cancel(&self, id: ScheduleId) {
        // 观察「取消这一刻」句柄的 is_disposed：为真 = 先置 disposed 再取消。
        if let Some(handle) = self.handle.borrow().as_ref() {
            self.observed.borrow_mut().push(handle.is_disposed());
        }
        self.clock.cancel(id);
    }

    fn set_sink(self: Rc<Self>, sink: Rc<dyn Fn(ScheduleId)>) {
        self.clock.clone().set_sink(sink);
    }
}

/// T2-B1：释放路径的顺序是「先置 disposed，再取消」；释放后 is_disposed 为真、账本 pending 为 0。
#[test]
fn t2_b1_disposal_flag_is_set_before_cancel() {
    let root = Context::root();
    let clock: Rc<ManualClock> = Rc::new(ManualClock::new());
    let probe = ProbeDriver::new(clock.clone());
    let driver: Rc<dyn TimerDriver> = probe.clone();
    let timer_fiber = root
        .plugin(TimerPlugin::new(driver), Value::Null)
        .expect("装 timer 插件");
    block_on(timer_fiber.await_settled()).expect("timer 插件激活");
    let service = root.get(&TIMER_KEY).expect("timer 服务");
    let owner_fiber = root.plugin(Owner, Value::Null).expect("装 owner fiber");
    block_on(owner_fiber.await_settled()).expect("owner 激活");
    let owner = owner_fiber.ctx();

    let hits = Rc::new(Cell::new(0u32));
    let handle = Rc::new(service.timeout(&owner, bump(&hits), 100).expect("timeout"));
    probe.watch(handle.clone());

    block_on(owner_fiber.dispose()); // owner 释放 → effect 清理跑释放路径

    assert!(handle.is_disposed(), "释放后 is_disposed 为真");
    assert_eq!(
        probe.observed.borrow().clone(),
        vec![true],
        "取消那一刻句柄已经 disposed（顺序：先置 disposed，再取消）"
    );
    assert_eq!(
        service.ledger(),
        TimerLedger {
            pending: 0,
            fired: 0,
            disposed_reads: 0
        },
        "释放后账本 pending 为 0"
    );
    clock.advance(500);
    assert_eq!(hits.get(), 0, "释放后回调不再执行");
    assert_eq!(clock.pending(), 0);
}

/// T2-B2（AC-04）：owner 释放后，debounce / throttle 的包装再调用静默 no-op。
#[test]
fn t2_b2_wrappers_are_inert_after_owner_disposal() {
    let env = setup();
    let hits = Rc::new(Cell::new(0u32));
    let debounce = env
        .service
        .debounce(&env.owner, bump(&hits), 100)
        .expect("debounce");
    let throttle = env
        .service
        .throttle(&env.owner, bump(&hits), 100, false)
        .expect("throttle");
    debounce.trigger();
    throttle.trigger();
    assert_eq!(hits.get(), 1, "throttle 的第一次触发立即回调");
    assert_eq!(env.clock.pending(), 1, "debounce 触发后排了期");
    assert_eq!(env.service.ledger().pending, 2, "两个句柄各计一条");

    env.dispose_owner();

    assert!(debounce.is_disposed(), "释放后 debounce 句柄 disposed");
    assert!(throttle.is_disposed(), "释放后 throttle 句柄 disposed");

    // 释放后再调用包装：静默 no-op（不抛错、不查驱动、回调 0 次）。
    debounce.trigger();
    throttle.trigger();
    throttle.trigger();
    env.clock.advance(1_000);
    assert_eq!(hits.get(), 1, "AC-04：释放后包装再调用的回调 0 次");
    assert_eq!(
        env.service.ledger(),
        TimerLedger {
            pending: 0,
            fired: 1,
            disposed_reads: 0
        },
        "释放后账本 pending 归零，释放后的 trigger 不再触发任何调度"
    );
    assert_eq!(env.clock.pending(), 0, "释放后 trigger 没查驱动、也没排期");
}

/// T2-B3：throttle 用 last_call + delay - now() 算 remaining；no_trailing 为真时丢弃延迟调用。
#[test]
fn t2_b3_throttle_drops_the_trailing_call_when_asked() {
    // no_trailing = true：尾调用被丢。
    let env = setup();
    let hits = Rc::new(Cell::new(0u32));
    let handle = env
        .service
        .throttle(&env.owner, bump(&hits), 100, true)
        .expect("throttle");
    handle.trigger(); // t=0：没有 last_call → remaining <= 0 → 立即回调
    assert_eq!(hits.get(), 1);
    env.clock.advance(10); // t=10
    handle.trigger(); // remaining = 0 + 100 - 10 = 90 > 0，且 no_trailing → 丢弃
    assert_eq!(hits.get(), 1, "窗口内不重复回调");
    assert_eq!(env.clock.pending(), 0, "no_trailing 不排尾调用");
    env.clock.advance(200);
    assert_eq!(hits.get(), 1, "尾调用被丢（T2-B3）");
    assert_eq!(env.service.ledger().fired, 1);
    handle.dispose();

    // no_trailing = false：尾调用排到 last_call + delay，真的调到点。
    let env = setup();
    let hits = Rc::new(Cell::new(0u32));
    let handle = env
        .service
        .throttle(&env.owner, bump(&hits), 100, false)
        .expect("throttle");
    handle.trigger(); // t=0 立即
    env.clock.advance(10); // t=10
    handle.trigger(); // 尾调用排到 10 + 90 = 100
    assert_eq!(hits.get(), 1);
    assert_eq!(
        env.clock.scheduled_at(),
        vec![100],
        "尾调用排在 last_call + delay"
    );
    env.clock.advance(89); // t=99
    assert_eq!(hits.get(), 1, "还没到点");
    env.clock.advance(1); // t=100
    assert_eq!(hits.get(), 2, "尾调用调到点");
    assert_eq!(env.service.ledger().fired, 2);
    assert_eq!(env.clock.pending(), 0);
}

/// T2-B4：debounce 每次触发先取消旧调度再排新的 —— 连续三次触发只回调一次。
#[test]
fn t2_b4_debounce_restarts_the_window() {
    let env = setup();
    let hits = Rc::new(Cell::new(0u32));
    let handle = env
        .service
        .debounce(&env.owner, bump(&hits), 100)
        .expect("debounce");
    assert_eq!(env.clock.pending(), 0, "注册时不排期（第一次触发才排）");

    handle.trigger(); // t=0 → 排到 100
    assert_eq!(env.clock.scheduled_at(), vec![100]);
    env.clock.advance(50); // t=50
    handle.trigger(); // 取消旧的，排到 150
    assert_eq!(
        env.clock.scheduled_at(),
        vec![150],
        "debounce 每次触发重排窗口"
    );
    env.clock.advance(50); // t=100：原到期时刻，但窗口已经重排
    assert_eq!(hits.get(), 0, "被重排掉的旧窗口不再回调");
    handle.trigger(); // t=100 → 排到 200
    assert_eq!(env.clock.scheduled_at(), vec![200]);
    env.clock.advance(100); // t=200
    assert_eq!(hits.get(), 1, "连续三次触发只回调一次（T2-B4）");
    assert_eq!(
        env.service.ledger(),
        TimerLedger {
            pending: 1,
            fired: 1,
            disposed_reads: 0
        },
        "句柄还活着（仍计一条 pending），触发计数是 1"
    );
    assert_eq!(
        env.clock.pending(),
        0,
        "到点之后不再排新的（debounce 等下一次触发）"
    );
}

/// T2-B5：Scheduled 不转发回调返回值（类型层：trigger 返回 ()），且 dispose 幂等。
#[test]
fn t2_b5_scheduled_does_not_forward_callback_outputs() {
    let env = setup();
    let hits = Rc::new(Cell::new(0u32));
    let counter = hits.clone();
    // 回调带返回值（7u32）：Scheduled 没有返回值通道 —— trigger 的返回类型是 ()，那个 7 哪也去不了。
    let handle = env
        .service
        .debounce(
            &env.owner,
            move || {
                counter.set(counter.get() + 1);
                7u32
            },
            100,
        )
        .expect("debounce");
    let out: () = handle.trigger();
    assert_eq!(out, ());
    env.clock.advance(100);
    assert_eq!(hits.get(), 1, "回调执行了，返回值被丢掉");

    // dispose 幂等：第二次、第三次调用不报错、不改账本、不再查驱动。
    handle.dispose();
    assert!(handle.is_disposed());
    let after_first = env.service.ledger();
    assert_eq!(
        after_first,
        TimerLedger {
            pending: 0,
            fired: 1,
            disposed_reads: 0
        }
    );
    handle.dispose();
    handle.dispose();
    assert_eq!(
        env.service.ledger(),
        after_first,
        "dispose 幂等：重复调用不改账本"
    );
    assert_eq!(env.clock.pending(), 0);
}

// ---- §8.1 的失败路径与释放路径 ----

/// 排期一定失败的驱动（driver.schedule 的失败路径）。
struct FailingDriver;

impl TimerDriver for FailingDriver {
    fn now(&self) -> u64 {
        0
    }

    fn schedule(&self, _at_ms: u64) -> Result<ScheduleId, CordisError> {
        Err(CordisError::new(ErrorCode::Internal, "driver is closed").with_detail("test-detail"))
    }

    fn cancel(&self, _id: ScheduleId) {}

    fn set_sink(self: Rc<Self>, _sink: Rc<dyn Fn(ScheduleId)>) {}
}

/// 失败路径 1：driver.schedule 失败 → 错误原样返回，不建表项、不注册 effect。
#[test]
fn schedule_failure_is_returned_as_is_without_a_table_entry() {
    let root = Context::root();
    let timer_driver: Rc<dyn TimerDriver> = Rc::new(FailingDriver);
    let timer_fiber = root
        .plugin(TimerPlugin::new(timer_driver), Value::Null)
        .expect("装 timer 插件");
    block_on(timer_fiber.await_settled()).expect("timer 插件激活");
    let service = root.get(&TIMER_KEY).expect("timer 服务");
    let owner_fiber = root.plugin(Owner, Value::Null).expect("装 owner fiber");
    block_on(owner_fiber.await_settled()).expect("owner 激活");
    let owner = owner_fiber.ctx();
    let effects_before = owner_fiber.effects().len();

    let error = service
        .timeout(&owner, || {}, 100)
        .expect_err("排期失败原样上抛");
    assert_eq!(error.message, "driver is closed", "驱动给的错误原样返回");
    assert_eq!(error.code, ErrorCode::Internal);
    assert_eq!(
        error.details,
        vec!["test-detail".to_string()],
        "details 不丢"
    );
    assert_eq!(service.ledger().pending, 0, "不建表项");
    assert_eq!(
        owner_fiber.effects().len(),
        effects_before,
        "不注册 effect（不留半条调度）"
    );

    // timeout_once 走同一条路径：future 立刻以同一个错误完成。
    let mut once = Box::pin(service.timeout_once(&owner, 100));
    let error = poll_ready(&mut once).expect("立刻完成").expect_err("err");
    assert_eq!(error.message, "driver is closed");
    assert_eq!(service.ledger().pending, 0);

    // interval 也一样。
    let error = service.interval(&owner, 100).expect_err("err");
    assert_eq!(error.message, "driver is closed");
    assert_eq!(
        service.ledger(),
        TimerLedger {
            pending: 0,
            fired: 0,
            disposed_reads: 0
        }
    );
    assert_eq!(owner_fiber.effects().len(), effects_before);
}

/// 驱动回调的类型（测试里留一份，好在任意时刻手工调 sink）。
type Sink = Rc<dyn Fn(ScheduleId)>;

/// 一个不属于任何排期的身份（用来造「重入但不违约」的回调）。
const FOREIGN_ID: u64 = 9_999;

/// 把 sink 留一份的驱动：测试可以拿任意身份直接调 sink（「驱动回调来的 id 已被取消 / 不在表里」的判据）。
struct RawDriver {
    clock: Rc<ManualClock>,
    sink: RefCell<Option<Sink>>,
    /// 为真时 schedule 成功后立刻同步回调一个**不属于本次排期**的身份：重入本服务但不违约
    /// （契约禁止的是「在返回前 fire 本次的新 id」，见 TimerDriver::schedule）。
    reenter_on_schedule: Cell<bool>,
    /// 为真时 schedule **在返回前就把本次的新 id** 同步 fire 掉（违约驱动：N1 的分支判据）。
    early_fire_on_schedule: Cell<bool>,
}

impl RawDriver {
    fn new(clock: Rc<ManualClock>) -> Rc<Self> {
        Rc::new(Self {
            clock,
            sink: RefCell::new(None),
            reenter_on_schedule: Cell::new(false),
            early_fire_on_schedule: Cell::new(false),
        })
    }

    fn fire(&self, id: ScheduleId) {
        let sink = self.sink.borrow().clone();
        if let Some(sink) = sink {
            sink(id);
        }
    }
}

impl TimerDriver for RawDriver {
    fn now(&self) -> u64 {
        self.clock.now()
    }

    fn schedule(&self, at_ms: u64) -> Result<ScheduleId, CordisError> {
        let id = self.clock.schedule(at_ms)?;
        // 重入但合规：拿一个不属于本次排期的身份回调（此刻它当然不在表里 → 静默丢）。
        if self.reenter_on_schedule.get() {
            self.fire(ScheduleId::new(FOREIGN_ID));
        }
        // 违约：在返回前就把本次的新 id fire 掉（契约不允许；服务据此拒绝那次 arming）。
        if self.early_fire_on_schedule.get() {
            self.fire(id);
        }
        Ok(id)
    }

    fn cancel(&self, id: ScheduleId) {
        self.clock.cancel(id);
        // 故意「取消之后还来一次回调」：驱动 event 与 cancel 竞争的结果必须安全。
        self.fire(id);
    }

    fn set_sink(self: Rc<Self>, sink: Sink) {
        *self.sink.borrow_mut() = Some(sink.clone());
        self.clock.clone().set_sink(sink);
    }
}

/// 失败路径 2：驱动回调来的 ScheduleId 已被取消 / 不在表里 → 静默丢（幂等）。
#[test]
fn callbacks_for_unknown_or_cancelled_ids_are_dropped_silently() {
    let root = Context::root();
    let clock: Rc<ManualClock> = Rc::new(ManualClock::new());
    let raw = RawDriver::new(clock.clone());
    let driver: Rc<dyn TimerDriver> = raw.clone();
    let timer_fiber = root
        .plugin(TimerPlugin::new(driver), Value::Null)
        .expect("装 timer 插件");
    block_on(timer_fiber.await_settled()).expect("timer 插件激活");
    let service = root.get(&TIMER_KEY).expect("timer 服务");
    let owner_fiber = root.plugin(Owner, Value::Null).expect("装 owner fiber");
    block_on(owner_fiber.await_settled()).expect("owner 激活");
    let owner = owner_fiber.ctx();

    let hits = Rc::new(Cell::new(0u32));
    let handle = service.timeout(&owner, bump(&hits), 100).expect("timeout");

    // 不在表里的身份：静默丢（不 panic、不动账本）。
    raw.fire(ScheduleId::new(999));
    assert_eq!(
        service.ledger(),
        TimerLedger {
            pending: 1,
            fired: 0,
            disposed_reads: 0
        },
        "未知身份的回调不触发任何东西"
    );

    // 已取消之后来的回调（RawDriver::cancel 在取消后立刻再 fire 一次同一个 id）：静默丢。
    handle.dispose();
    assert_eq!(
        service.ledger(),
        TimerLedger {
            pending: 0,
            fired: 0,
            disposed_reads: 0
        },
        "已取消身份的迟到回调静默丢"
    );
    assert_eq!(hits.get(), 0);

    // 到点也不会再触发（驱动那边也取消了）。
    clock.advance(500);
    assert_eq!(hits.get(), 0);
}

/// 失败路径 3：回调 panic 被兜住并记一条 timer warn，interval 继续排下一 tick。
#[test]
fn a_panicking_callback_is_contained_and_the_interval_keeps_ticking() {
    let env = setup();
    let sink = Rc::new(RecordingSink::default());
    env.root.install_log_sink(sink.clone());

    let ticks = Rc::new(Cell::new(0u32));
    let counter = ticks.clone();
    let handle = env
        .service
        .interval_callback(
            &env.owner,
            move || {
                counter.set(counter.get() + 1);
                panic!("boom (captured by the timer service)");
            },
            100,
        )
        .expect("interval_callback");

    env.clock.advance(100);
    env.clock.advance(100);
    assert_eq!(ticks.get(), 2, "回调 panic 之后 interval 继续排下一 tick");

    let warnings = sink.warnings();
    assert_eq!(warnings.len(), 2, "每次 panic 各记一条 warn");
    assert!(
        warnings.iter().all(|record| record.name == "timer"),
        "记在 timer 门面上"
    );
    assert!(
        warnings
            .iter()
            .all(|record| record.message.contains("panicked")),
        "warn 的正文说清是回调 panic：{:?}",
        warnings[0].message
    );
    assert_eq!(env.service.ledger().fired, 2);

    handle.dispose();
    env.clock.advance(500);
    assert_eq!(ticks.get(), 2, "dispose 之后不再 tick");
    assert_eq!(env.clock.pending(), 0);
}

/// 失败路径 4：卸载期再注册 → 原样上抛 lifecycle.inactive_effect，且刚排的期回滚掉。
#[test]
fn registration_after_unload_raises_inactive_effect() {
    let env = setup();
    env.dispose_owner();

    let pending_before = env.clock.pending();
    let error = env
        .service
        .timeout(&env.owner, || {}, 100)
        .expect_err("卸载期注册被拒");
    assert_eq!(
        error.code,
        ErrorCode::LifecycleInactiveEffect,
        "原样上抛 ctx.effect 的 lifecycle.inactive_effect"
    );
    assert_eq!(
        env.clock.pending(),
        pending_before,
        "被拒的注册把刚排的期也回滚了（不留半条调度）"
    );
    assert_eq!(
        env.service.ledger(),
        TimerLedger {
            pending: 0,
            fired: 0,
            disposed_reads: 0
        }
    );

    // timeout_once 走同一条路径（错误经 future 上报）。
    let mut once = Box::pin(env.service.timeout_once(&env.owner, 100));
    let error = poll_ready(&mut once).expect("立刻完成").expect_err("err");
    assert_eq!(error.code, ErrorCode::LifecycleInactiveEffect);

    // debounce 也一样（它注册时不排期，但同样要过 ctx.effect 这道门）。
    let error = env
        .service
        .debounce(&env.owner, || {}, 100)
        .expect_err("被拒");
    assert_eq!(error.code, ErrorCode::LifecycleInactiveEffect);
    assert_eq!(env.clock.pending(), 0);
}

/// 失败路径 5：到期时刻已过（时钟快进多格）→ 只触发一次（不追补），fired 计 1。
#[test]
fn a_passed_deadline_fires_once_without_catch_up() {
    let env = setup();
    let hits = Rc::new(Cell::new(0u32));
    let handle = env
        .service
        .timeout(&env.owner, bump(&hits), 100)
        .expect("timeout");
    let mut once = Box::pin(env.service.timeout_once(&env.owner, 100));
    env.clock.advance(350); // 一次快进三格多
    assert_eq!(hits.get(), 1, "回调只触发一次，不追补");
    assert_eq!(
        poll_ready(&mut once),
        Some(Ok(())),
        "timeout_once 也只完成一次"
    );
    assert_eq!(
        env.service.ledger(),
        TimerLedger {
            pending: 0,
            fired: 2,
            disposed_reads: 0
        },
        "两条调度各触发一次（fired 计 1 每条，不追补）"
    );
    drop(handle);
    env.clock.advance(350);
    assert_eq!(hits.get(), 1, "再快进也不会补发");
}

/// 回调先摘表再执行：回调里 dispose 自己不会重入双执行，也不再排下一 tick。
#[test]
fn a_callback_can_dispose_its_own_handle_without_double_firing() {
    let env = setup();
    let ticks = Rc::new(Cell::new(0u32));
    let slot: Rc<RefCell<Option<Rc<Scheduled>>>> = Rc::new(RefCell::new(None));
    let counter = ticks.clone();
    let cell = slot.clone();
    let handle = Rc::new(
        env.service
            .interval_callback(
                &env.owner,
                move || {
                    counter.set(counter.get() + 1);
                    let handle = cell.borrow().clone();
                    if let Some(handle) = handle {
                        handle.dispose();
                    }
                },
                100,
            )
            .expect("interval_callback"),
    );
    *slot.borrow_mut() = Some(handle.clone());

    env.clock.advance(100);
    assert_eq!(ticks.get(), 1);
    env.clock.advance(500);
    assert_eq!(ticks.get(), 1, "回调里 dispose 之后不再 tick");
    assert!(handle.is_disposed());
    assert_eq!(env.service.ledger().pending, 0);
    assert_eq!(env.clock.pending(), 0, "回调里 dispose 掉就不再排下一 tick");
}

/// 插件卸载（timer.sink 的 effect 清理）：还挂着的调度按释放路径收干净，服务关门口。
#[test]
fn unloading_the_timer_plugin_settles_everything_and_closes_the_service() {
    let env = setup();
    let hits = Rc::new(Cell::new(0u32));
    let timeout = env
        .service
        .timeout(&env.owner, bump(&hits), 100)
        .expect("timeout");
    let mut once = Box::pin(env.service.timeout_once(&env.owner, 100));
    let interval = env.service.interval(&env.owner, 100).expect("interval");
    let mut read = Box::pin(interval.next());
    assert!(poll_ready(&mut read).is_none());
    assert_eq!(env.service.ledger().pending, 3);

    block_on(env.timer_fiber.dispose()); // 卸载 timer 插件

    assert_eq!(
        env.service.ledger().pending,
        0,
        "插件卸载后账本 pending 归零"
    );
    assert!(timeout.is_disposed());
    assert!(interval.is_disposed());
    let error = poll_ready(&mut once).expect("settle").expect_err("err");
    assert_eq!(error.code, ErrorCode::TimerDisposed);
    assert_eq!(error.message, "context has been disposed");
    let error = poll_ready(&mut read).expect("settle").expect_err("err");
    assert_eq!(error.code, ErrorCode::TimerDisposed);
    assert_eq!(error.message, "context has been disposed");

    env.clock.advance(500);
    assert_eq!(hits.get(), 0, "卸载后回调不再执行");

    // 服务关了门口：卸载之后的新注册直接以 timer.disposed 失败（不排期、不注册 effect）。
    let error = env
        .service
        .timeout(&env.owner, || {}, 100)
        .expect_err("服务已关");
    assert_eq!(
        error.code,
        ErrorCode::TimerDisposed,
        "关门口后的注册以 timer.disposed 失败：{}",
        error.message
    );
    assert_eq!(env.clock.pending(), 0);
}
// ---- 第 3 轮评审补的回归用例（M1 / m1 / m2 / m3）----

/// 驱动在 cancel / schedule 里**同步回调进服务**（重入）：判定「不持 state 借用跨用户代码」
/// （service.rs 的模块约定 / 方案 §8.1「驱动 event 与 cancel 竞争的结果必须安全」）。
///
/// RawDriver::cancel 已经覆盖了 dispose / fire 一侧；这条走的是 debounce / throttle 的 **trigger** 路径。
#[test]
fn a_driver_that_reenters_the_service_during_cancel_and_schedule_does_not_panic() {
    let root = Context::root();
    let clock: Rc<ManualClock> = Rc::new(ManualClock::new());
    let raw = RawDriver::new(clock.clone());
    raw.reenter_on_schedule.set(true);
    let driver: Rc<dyn TimerDriver> = raw.clone();
    let timer_fiber = root
        .plugin(TimerPlugin::new(driver), Value::Null)
        .expect("装 timer 插件");
    block_on(timer_fiber.await_settled()).expect("timer 插件激活");
    let service = root.get(&TIMER_KEY).expect("timer 服务");
    let owner_fiber = root.plugin(Owner, Value::Null).expect("装 owner fiber");
    block_on(owner_fiber.await_settled()).expect("owner 激活");
    let owner = owner_fiber.ctx();

    // debounce：trigger 里既 schedule（驱动同步回调 fire 新 id）又 cancel（驱动回调 fire 旧 id）。
    let hits = Rc::new(Cell::new(0u32));
    let debounce = service
        .debounce(&owner, bump(&hits), 100)
        .expect("debounce");
    debounce.trigger(); // schedule → 驱动同步 fire(new_id)：还没入表 → 静默丢
    debounce.trigger(); // cancel(旧 id) → 驱动同步 fire(旧 id) + schedule → 再 fire(new_id)
    assert_eq!(
        hits.get(),
        0,
        "重入出来的回调不能把窗口内的 debounce 提前触发"
    );
    assert_eq!(service.ledger().fired, 0, "重入回调不进账本");
    clock.advance(100);
    assert_eq!(hits.get(), 1, "窗口到点只回调一次");
    assert_eq!(service.ledger().fired, 1);

    // throttle：第一次触发立即回调（不过驱动），第二次触发走 cancel + schedule 的尾调用路径（重入）。
    let hits = Rc::new(Cell::new(0u32));
    let throttle = service
        .throttle(&owner, bump(&hits), 100, false)
        .expect("throttle");
    throttle.trigger();
    assert_eq!(hits.get(), 1, "第一次触发立即回调");
    clock.advance(10);
    throttle.trigger(); // remaining > 0 → 排尾调用：schedule 重入
    assert_eq!(hits.get(), 1, "窗口内不重复回调");
    assert_eq!(service.ledger().fired, 2, "只有两次立即触发进了账本");
    clock.advance(90);
    assert_eq!(hits.get(), 2, "尾调用到点");

    debounce.dispose();
    throttle.dispose();
    assert_eq!(service.ledger().pending, 0);
}

/// M1 的另一半：驱动在 cancel 里同步重入时，dispose / owner 释放路径也不能是自己借着自己。
#[test]
fn a_dispose_with_a_reentrant_driver_cancel_does_not_panic() {
    let root = Context::root();
    let clock: Rc<ManualClock> = Rc::new(ManualClock::new());
    let raw = RawDriver::new(clock.clone());
    let driver: Rc<dyn TimerDriver> = raw.clone();
    let timer_fiber = root
        .plugin(TimerPlugin::new(driver), Value::Null)
        .expect("装 timer 插件");
    block_on(timer_fiber.await_settled()).expect("timer 插件激活");
    let service = root.get(&TIMER_KEY).expect("timer 服务");
    let owner_fiber = root.plugin(Owner, Value::Null).expect("装 owner fiber");
    block_on(owner_fiber.await_settled()).expect("owner 激活");
    let owner = owner_fiber.ctx();

    let hits = Rc::new(Cell::new(0u32));
    let handle = service.timeout(&owner, bump(&hits), 100).expect("timeout");
    handle.dispose(); // → cancel → RawDriver::cancel 立刻再 fire 同一个 id
    assert_eq!(hits.get(), 0, "取消后迟到的回调静默丢");
    assert_eq!(service.ledger().pending, 0);
    clock.advance(500);
    assert_eq!(hits.get(), 0);
}

/// m2：一次性调度到点后把它的 effect 节点也摘掉（长命 fiber 上多次 timeout 不会累积 effect）。
#[test]
fn a_fired_one_shot_releases_its_effect() {
    let env = setup();
    let baseline = env.owner_fiber.effects().len();
    let hits = Rc::new(Cell::new(0u32));
    let handle = env
        .service
        .timeout(&env.owner, bump(&hits), 100)
        .expect("timeout");
    let once = env.service.timeout_once(&env.owner, 100);
    assert_eq!(
        env.owner_fiber.effects().len(),
        baseline + 2,
        "注册即 effect：两条调度各挂一个 effect 节点"
    );

    env.clock.advance(100);
    assert_eq!(hits.get(), 1);
    assert_eq!(block_on(once), Ok(()));
    assert_eq!(
        env.owner_fiber.effects().len(),
        baseline,
        "到点后 effect 节点被摘（不再挂在 owner fiber 上）"
    );
    assert_eq!(env.service.ledger().pending, 0);
    drop(handle);
}

/// m3：丢掉未完成的 next() future 不留死格 —— 下一个 tick 跳过它，直接完成活着的读。
#[test]
fn a_dropped_read_is_skipped_by_the_next_tick() {
    let env = setup();
    let interval = env.service.interval(&env.owner, 100).expect("interval");
    drop(interval.next()); // 客户端取消等待：这个读烧掉
    let mut kept = Box::pin(interval.next());
    assert!(poll_ready(&mut kept).is_none(), "活着的读还在等");

    env.clock.advance(100);
    assert_eq!(
        poll_ready(&mut kept),
        Some(Ok(Some(()))),
        "被丢掉的读不占 tick：下一个 tick 直接完成活着的读"
    );
    assert_eq!(env.service.ledger().fired, 1);
    interval.close();
}

/// m1：delay = u64::MAX 时 now + delay / last_call + delay - now 都按饱和算（debug 不 panic、不回绕）。
#[test]
fn huge_delays_saturate_instead_of_overflowing() {
    let env = setup();
    env.clock.advance(10);
    let hits = Rc::new(Cell::new(0u32));
    let timeout = env
        .service
        .timeout(&env.owner, bump(&hits), u64::MAX)
        .expect("timeout");
    let throttle = env
        .service
        .throttle(&env.owner, bump(&hits), u64::MAX, false)
        .expect("throttle");
    throttle.trigger(); // 没有 last_call → 立即回调
    assert_eq!(hits.get(), 1);
    env.clock.advance(10);
    throttle.trigger(); // remaining = last + MAX - now → 饱和 → 尾调用排在 u64::MAX
    assert_eq!(
        env.clock.scheduled_at(),
        vec![u64::MAX, u64::MAX],
        "两条调度都饱和在 u64::MAX（debug 构建不 panic、release 不回绕）"
    );
    env.clock.advance(1_000);
    assert_eq!(hits.get(), 1, "饱和时刻还没到，不触发");
    timeout.dispose();
    throttle.dispose();
    assert_eq!(env.service.ledger().pending, 0);
}
// ---- 第 4 轮（复审 minor 补修 N1 / N2 / N4）----

/// N1：驱动**违约**在 `schedule` 返回前就同步 fire 了新 id（契约见 `TimerDriver::schedule`）。
///
/// 写死的行为：那个 id 按「不在表里」丢弃；那一次 arming 被拒绝提交（不在 armed 表里留孤儿条目，
/// 也不把 armed 写回表项）、并把该 id 在驱动那边取消掉；账本不记幽灵触发；之后槽位照常可用。
#[test]
fn a_driver_that_fires_before_schedule_returns_loses_that_tick_without_leaving_an_orphan() {
    let root = Context::root();
    let clock: Rc<ManualClock> = Rc::new(ManualClock::new());
    let raw = RawDriver::new(clock.clone());
    raw.early_fire_on_schedule.set(true);
    let driver: Rc<dyn TimerDriver> = raw.clone();
    let timer_fiber = root
        .plugin(TimerPlugin::new(driver), Value::Null)
        .expect("装 timer 插件");
    block_on(timer_fiber.await_settled()).expect("timer 插件激活");
    let service = root.get(&TIMER_KEY).expect("timer 服务");
    let owner_fiber = root.plugin(Owner, Value::Null).expect("装 owner fiber");
    block_on(owner_fiber.await_settled()).expect("owner 激活");
    let owner = owner_fiber.ctx();

    let hits = Rc::new(Cell::new(0u32));
    let debounce = service
        .debounce(&owner, bump(&hits), 100)
        .expect("debounce");
    debounce.trigger(); // schedule 里被提前 fire → 那一 tick 丢、arming 被拒

    assert_eq!(hits.get(), 0, "违约的提前回调不会把窗口提前触发");
    assert_eq!(service.ledger().fired, 0, "幽灵调用不进账本");
    assert_eq!(service.ledger().pending, 1, "表项还在（句柄没被搞坏）");
    assert_eq!(
        clock.pending(),
        0,
        "被拒的 arming 在驱动那边也取消了（不留孤儿调度）"
    );

    // 关掉违约开关：同一个槽位照常可用（不会永久停摆）。
    raw.early_fire_on_schedule.set(false);
    debounce.trigger();
    assert_eq!(clock.pending(), 1, "合规之后重新排上期");
    clock.advance(100);
    assert_eq!(hits.get(), 1, "窗口到点回调一次");
    assert_eq!(service.ledger().fired, 1);
    debounce.dispose();
    assert_eq!(service.ledger().pending, 0);
}

/// N2：`disposed_reads` 只计**还活着**的读（调用方已经丢掉的格子没被 settle，不计）。
#[test]
fn disposed_reads_counts_only_reads_that_were_still_awaited() {
    let env = setup();
    let interval = env.service.interval(&env.owner, 100).expect("interval");
    let mut kept = Box::pin(interval.next()); // 活着的读
    let mut once_kept = Box::pin(env.service.timeout_once(&env.owner, 100)); // 活着的 timeout_once 读
    drop(interval.next()); // 丢掉的读（死格）
    drop(env.service.timeout_once(&env.owner, 100)); // 丢掉的 timeout_once 读（死格）
    assert!(poll_ready(&mut kept).is_none());
    assert!(poll_ready(&mut once_kept).is_none());

    env.dispose_owner();

    let error = poll_ready(&mut kept).expect("settle").expect_err("err");
    assert_eq!(error.code, ErrorCode::TimerDisposed);
    let error = poll_ready(&mut once_kept)
        .expect("settle")
        .expect_err("err");
    assert_eq!(error.code, ErrorCode::TimerDisposed);
    let ledger = env.service.ledger();
    assert_eq!(ledger.pending, 0);
    assert_eq!(
        ledger.disposed_reads, 2,
        "只计还活着的两个读（interval 一个 + timeout_once 一个）；丢掉的格子不算 settle"
    );
    assert_eq!(env.clock.pending(), 0);
}

/// N4：throttle 的立即回调里重入 trigger 自己 —— 重入那次取不到回调（已被外层拿走），
/// 不该记一次 fired。
#[test]
fn a_throttle_callback_that_retriggers_itself_does_not_count_a_fired_that_was_not_called() {
    let env = setup();
    let hits = Rc::new(Cell::new(0u32));
    let slot: Rc<RefCell<Option<Rc<Scheduled>>>> = Rc::new(RefCell::new(None));
    let counter = hits.clone();
    let cell = slot.clone();
    let throttle = Rc::new(
        env.service
            .throttle(
                &env.owner,
                move || {
                    counter.set(counter.get() + 1);
                    let handle = cell.borrow().clone();
                    if let Some(handle) = handle {
                        handle.trigger();
                    }
                },
                0,
                false,
            )
            .expect("throttle"),
    );
    *slot.borrow_mut() = Some(throttle.clone());

    throttle.trigger();
    assert_eq!(hits.get(), 1, "回调只跑一次");
    assert_eq!(
        env.service.ledger().fired,
        1,
        "重入那次没拿到回调，不计 fired（旧实现记了 2）"
    );
    throttle.dispose();
    assert_eq!(env.service.ledger().pending, 0);
}
