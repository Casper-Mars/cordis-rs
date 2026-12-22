//! M4 / T5 的定时器用例（W-M4-05 / W-13：`TimerPort` 与 guest 定时器打通）。
//!
//! | 用例 | 判定（AC / W 行） | 判据 |
//! | --- | --- | --- |
//! | `w_m4_05_guest_timer_fires_on_the_clock_and_cancel_is_idempotent` | AC4（W-13） | 注入 `TimerServicePort`（M3 的 `TimerService` + 手控时钟 `ManualClock`）→ guest 的 `after(100)` 到点触发 `callbacks::on-timer`（回调写日志、只一次）；`every(200)` 每 tick 一次；被取消的 `after(50)` 连取消两次（幂等）后到点**不**触发 |
//! | `w_m4_05_trapped_timer_callback_is_dropped_and_cancelled` | AC4 的故障路径（评审 major 1 的最小防御） | 周期回调 trap 一次之后：宿主记一条 `name=… timer=0 code=wasm.trap` 的 error，并把该 handle 摘表 + 取消 `TimerPort` 调度（`clock.pending() == 0`、`ledger().pending == 0`）；再推进时钟不再每周期重打 |
//! | `w_m4_05_unloading_the_guest_leaves_zero_pending_timers` | AC4（W-13 / 残留 0） | guest 卸掉后：宿主侧挂着的定时器计数归零（`TimerService::ledger().pending == 0`、`TimerServicePort::pending() == 0`、`ManualClock::pending() == 0`）；再推进时钟不再有回调 |
//!
//! 被测的是真组件 `guest/timer_guest`（`capabilities: [log, timer]` → world import `timers`），按
//! wasm32-wasip2 编出来的 wasm，fixture 取 `crates/cordis-wasm/tests/fixtures/timer-guest/`。
//! 默认时间源不进内核（不变式 6）：这里注入的是 **手控时钟**（`ManualClock`），宿主生产/示例宿主用
//! `TokioTimerDriver`（见 `crates/cordis-runtime/examples/wasm_host.rs`）。

use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::{Context, CordisError, Fiber, FiberState, LogRecord, LogSink};
use cordis_loader::fs::MemoryFileStore;
use cordis_loader::resolve::PluginFactory;
use cordis_plugin_timer::{ManualClock, TimerDriver, TimerPlugin, TimerService, TIMER_KEY};
use cordis_wasm::{Contract, TimerPort, TimerServicePort, WasmConfig, WasmHost, WasmResolver};
use serde_json::Value;

/// `guest/timer_guest`：`Ctx::timer()` 的 after / every / cancel。
const TIMER_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/timer-guest/manifest.yaml"
));
const TIMER_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/timer-guest/timer_guest.wasm"
));

/// 最小的单线程驱动（同 adapter.rs 的写法）。
fn block_on<F: Future>(fut: F) -> F::Output {
    let waker: &Waker = Waker::noop();
    let mut cx = TaskContext::from_waker(waker);
    let mut fut = Box::pin(fut);
    for _ in 0..10_000 {
        if let Poll::Ready(value) = fut.as_mut().poll(&mut cx) {
            return value;
        }
    }
    panic!("block_on: the future did not settle within 10000 polls");
}

/// 内存日志 sink（guest 的回调经宿主 `Logger` 写记录）。
#[derive(Debug, Default)]
struct RecordingSink {
    records: RefCell<Vec<LogRecord>>,
}

impl RecordingSink {
    fn new() -> Rc<Self> {
        Rc::new(Self::default())
    }

    fn messages_matching(&self, needle: &str) -> Vec<String> {
        self.records
            .borrow()
            .iter()
            .filter(|record| record.message.contains(needle))
            .map(|record| record.message.clone())
            .collect()
    }
}

impl LogSink for RecordingSink {
    fn log(&self, record: &LogRecord) {
        self.records.borrow_mut().push(record.clone());
    }
}

/// 一次装配现场：根上下文 + `TimerPlugin`（手控时钟）+ `TimerServicePort` + `WasmHost` + 契约。
struct Harness {
    sink: Rc<RecordingSink>,
    host: Rc<WasmHost>,
    root: Context,
    contract: Rc<Contract>,
    clock: Rc<ManualClock>,
    service: Rc<TimerService>,
    port: Rc<TimerServicePort>,
}

impl Harness {
    fn new() -> Self {
        let sink = RecordingSink::new();
        let root = Context::root();
        root.install_log_sink(sink.clone());
        let host = WasmHost::new(WasmConfig::default());

        // 手控时钟：时间只在测试推进时前进（确定性）。
        let clock: Rc<ManualClock> = Rc::new(ManualClock::new());
        let driver: Rc<dyn TimerDriver> = clock.clone();
        let fiber = root
            .plugin(TimerPlugin::new(driver), Value::Null)
            .expect("install the timer plugin");
        block_on(fiber.await_settled()).expect("the timer plugin activates");
        let service = root.get(&TIMER_KEY).expect("the timer service is provided");
        let port = Rc::new(TimerServicePort::new(service.clone()));
        let port_dyn: Rc<dyn TimerPort> = port.clone();
        let contract = Rc::new(Contract::builder().timer(port_dyn).build());
        Self {
            sink,
            host,
            root,
            contract,
            clock,
            service,
            port,
        }
    }

    fn load_timer_guest(&self) -> Result<Rc<cordis_wasm::WasmPluginFactory>, CordisError> {
        let store = Rc::new(MemoryFileStore::new());
        store.set_file("/plugins/timer-guest/manifest.yaml", TIMER_MANIFEST);
        store.set_file_bytes("/plugins/timer-guest/timer_guest.wasm", TIMER_WASM.to_vec());
        let resolver: Rc<WasmResolver> = self.host.resolver(store, Rc::clone(&self.contract));
        resolver.load("/plugins/timer-guest")
    }

    fn spawn_timer_guest(&self) -> Fiber {
        self.spawn_timer_guest_with(Value::Null)
    }

    fn spawn_timer_guest_with(&self, config: Value) -> Fiber {
        let factory = self.load_timer_guest().expect("resolve timer-guest");
        let fiber = factory
            .spawn(&self.root, config)
            .expect("spawn timer-guest");
        let _ = block_on(fiber.await_settled());
        assert_eq!(
            fiber.state(),
            FiberState::Active,
            "timer-guest must be active (error: {:?})",
            fiber.error()
        );
        fiber
    }
}

/// 把 fiber 卸掉（`dispose` 是异步清理，要驱动）。
fn dispose(fiber: &Fiber) {
    block_on(fiber.dispose());
}

/// AC4（W-13）：到点触发 guest 的 `on-timer` 回调；`every` 周期触发；取消幂等（重复取消不再触发）。
#[test]
fn w_m4_05_guest_timer_fires_on_the_clock_and_cancel_is_idempotent() {
    let harness = Harness::new();
    let fiber = harness.spawn_timer_guest();

    // 激活之后还没到点：四条调度都挂着（100 / 50（已取消）/ 200 周期 / 10_000），只有 3 条真的在等。
    assert_eq!(
        harness.sink.messages_matching("timer fired after100"),
        Vec::<String>::new(),
        "时钟没推进时一次回调都不该触发"
    );
    assert_eq!(
        harness.clock.pending(),
        3,
        "还挂着的调度数：after(100) + every(200) + after(10_000)；被取消的 after(50) 已经不在"
    );
    assert_eq!(
        harness.port.pending(),
        3,
        "TimerServicePort 的 pending 是同一口径"
    );

    // ① 推进到 100ms：after(100) 到点 → 宿主调 callbacks::on-timer → guest 回调写日志（一次）。
    harness.clock.advance(100);
    assert_eq!(
        harness.sink.messages_matching("timer fired after100"),
        vec!["timer-guest: timer fired after100".to_string()],
        "after(100) 到点触发 guest 的 on-timer 回调（且只触发一次）"
    );
    // 被取消的 after(50) 到点不触发（取消两次是幂等的，没有把别人取消掉、也没有复活自己）。
    assert_eq!(
        harness.sink.messages_matching("cancelled timer fired"),
        Vec::<String>::new(),
        "取消过的定时器到点不触发"
    );
    assert_eq!(
        harness.sink.messages_matching("timer tick"),
        Vec::<String>::new(),
        "every(200) 在 100ms 处还没到点"
    );

    // ② 再推进到 200ms：every(200) 第一次 tick；周期回调每 200ms 一次。
    harness.clock.advance(100);
    assert_eq!(
        harness.sink.messages_matching("timer tick"),
        vec!["timer-guest: timer tick".to_string()],
        "every(200) 到点触发一次"
    );
    harness.clock.advance(200);
    assert_eq!(
        harness.sink.messages_matching("timer tick"),
        vec![
            "timer-guest: timer tick".to_string(),
            "timer-guest: timer tick".to_string(),
        ],
        "every(200) 周期回调再触发一次"
    );
    // after 的 one-shot 不会重复触发。
    assert_eq!(
        harness.sink.messages_matching("timer fired after100").len(),
        1,
        "after(100) 是 one-shot，只触发一次"
    );

    // 卸载前还挂着 10_000 的远期定时器与周期定时器。
    assert!(
        harness.service.ledger().pending > 0,
        "卸载前宿主侧还有挂着的定时器（实际 pending={}）",
        harness.service.ledger().pending
    );
    dispose(&fiber);
}

/// AC4（W-13 / 「残留 0」）：卸载后宿主侧挂着的定时器计数为 0；再推进时钟不再有回调。
#[test]
fn w_m4_05_unloading_the_guest_leaves_zero_pending_timers() {
    let harness = Harness::new();
    let fiber = harness.spawn_timer_guest();
    assert_eq!(harness.clock.pending(), 3, "激活后有 3 条挂着的调度");
    assert!(harness.service.ledger().pending > 0);

    // 卸载：wasm:stop 的 disposer 停实例 → 定时器 effect 随 fiber 的 LIFO 清理取消 → 丢 Store。
    dispose(&fiber);
    assert_eq!(fiber.state(), FiberState::Disposed);
    assert_eq!(
        harness.service.ledger().pending,
        0,
        "卸载后宿主侧（TimerService）挂着的定时器计数为 0"
    );
    assert_eq!(
        harness.port.pending(),
        0,
        "TimerServicePort 的 pending 也是 0"
    );
    assert_eq!(harness.clock.pending(), 0, "手控时钟上没有还挂着的调度");

    // 再推进时钟：已卸掉的 guest 不再被回调（没有 long timer / tick 的日志）。
    let before = harness.sink.messages_matching("timer tick").len();
    harness.clock.advance(20_000);
    assert_eq!(
        harness.sink.messages_matching("timer tick").len(),
        before,
        "卸载后 every 的回调不再触发"
    );
    assert_eq!(
        harness.sink.messages_matching("long timer fired"),
        Vec::<String>::new(),
        "卸载后远期定时器不再触发（已经被取消）"
    );
}

/// 评审 major 1 的最小防御（**修前会红**）：周期回调 trap 一次之后，宿主把该 handle 从定时器表
/// 摘掉并取消 `TimerPort` 上的调度 —— 不再每个周期往一个已经故障的实例里再打进去。
///
/// 修前会怎样红：`fire_timer` 只 `logger.error` 一条、不摘表不取消 —— 于是 TimerService 把这次
/// `every` 的下一 tick 排上（`clock.pending() == 1`、`ledger().pending == 1`），继续推进时钟会
/// 每条周期再记一条 `timer=0` 的 error。修后：`clock.pending() == 0`、`port.pending() == 0`、
/// 再推进 1000ms 也只有那一条 error。
#[test]
fn w_m4_05_trapped_timer_callback_is_dropped_and_cancelled() {
    let harness = Harness::new();
    // `{"trap_every": true}`：`timer_guest` 只排一条「回调里 panic」的周期定时器（100ms）。
    let fiber = harness.spawn_timer_guest_with(serde_json::json!({ "trap_every": true }));
    assert_eq!(harness.clock.pending(), 1, "只有一条 every(100) 调度挂着");
    assert_eq!(harness.port.pending(), 1);
    assert_eq!(harness.service.ledger().pending, 1);

    harness.clock.advance(100);
    // 回调 trap：宿主记一条 error（带插件名、句柄与码）→ 摘表 + 取消调度。
    let errors = harness.sink.messages_matching("timer=0");
    assert_eq!(errors.len(), 1, "trap 记一条 error（实际：{errors:?}）");
    assert!(
        errors[0].contains("name=timer-guest") && errors[0].contains("code=wasm.trap"),
        "错误行带插件名与 wasm.trap 码：{}",
        errors[0]
    );
    assert_eq!(
        harness.clock.pending(),
        0,
        "handle 摘表 + 调度取消：不再有挂着的周期（修前 clock.pending() == 1）"
    );
    assert_eq!(
        harness.service.ledger().pending,
        0,
        "TimerService 侧挂着的调度归零（修前仍是 1）"
    );
    assert_eq!(harness.port.pending(), 0, "TimerServicePort 侧也归零");

    // 再推进时钟：不再往实例里打（没有第二条 error）。
    harness.clock.advance(1000);
    assert_eq!(
        harness.sink.messages_matching("timer=0").len(),
        1,
        "不再每个周期打进去（修前会随周期累积 error）"
    );
    dispose(&fiber);
}
