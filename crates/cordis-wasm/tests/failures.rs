//! M4 / T8 的四类失败、限额与隔离用例（W-M4-06 / W-M4-07，以及 W-M4-05 的卸载残留）。
//!
//! | 用例 | 判定（AC / W 行） | 判据 |
//! | --- | --- | --- |
//! | `w_m4_06_missing_interface_is_rejected_before_load` | AC1（W-M4-06a） | 缺接口两种形状都在**加载前**拒成 `wasm.interface_missing`：宿主不认识的服务接口（`dynamic_services = false`）、清单订阅了事件表里没有的事件；消息带插件名与缺的是哪个接口 / 事件 |
//! | `w_m4_06_api_version_is_rejected_before_load` | AC1（W-M4-06b） | `api: ">=0.2.0 <0.3.0"` 不覆盖宿主契约 `0.1.0` → 加载前拒 `wasm.api_version`；消息带插件名、插件要求的范围与宿主契约版本 |
//! | `w_m4_06_fuel_exhaustion_is_wasm_limit_fuel` | AC1（W-M4-06c-1） | 燃料给小 + guest 自旋 → `wasm.limit_fuel`，fiber `Failed`、账本同一个错，`traps / calls / fuel_used / memory_bytes` 都记真 |
//! | `w_m4_06_epoch_deadline_is_wasm_limit_time_with_a_manual_tick` | AC1（W-M4-06c-2）+ AC2 | `auto_tick = None` + 手控 `advance_epoch()`（**没有真实 sleep**）→ epoch 到期 → `wasm.limit_time` |
//! | `w_m4_06_memory_limit_is_wasm_limit_memory` | AC1（W-M4-06c-3） | 线性内存限额给小 + guest 分配大块 → limiter 拒绝 → `wasm.limit_memory` |
//! | `w_m4_06_trap_in_start_is_wasm_trap` | AC1（W-M4-06d） | `start` 里 panic → `wasm.trap`，消息带插件名与入口 |
//! | `w_m4_06_on_timer_trap_lands_the_fiber_in_failed` | AC3 + AC6①（T5 记的口径） | 运行期 `on-timer` trap → 故障位 + 账本 `Failed` + `fiber.restart()` → fiber `Failed` 且 `fiber.error()` 是那条错 |
//! | `w_m4_06_on_event_trap_lands_the_fiber_in_failed` | AC3 + AC6①（T7 记的口径） | 运行期 `on-event` trap → 同上 |
//! | `w_m4_06_service_call_trap_lands_the_fiber_in_failed` | AC3 + AC6①（T5 记的口径） | 运行期类型化服务调用 trap → 同上 |
//! | `w_m4_06_fault_bit_is_sticky_across_restart_and_update` | AC3 | 故障之后 `restart()` 仍 `Failed`（同一条错、不新增账本条目）；`update()` 清 error 之后重跑 `apply` 也被故障位挡回同一条错（**不实例化、不登记任何 effect**） |
//! | `w_m4_07_other_plugins_and_the_host_keep_working_after_each_failure_class` | AC4（W-M4-07） | 四类失败各跑一遍之后：健康插件的服务调用与事件照常，宿主还能再装一个、再卸一次 |
//! | `w_m4_05_unloading_leaves_no_kernel_registrations_and_releases_the_instance` | AC5（W-M4-05 残留 0） | 卸载后内核侧 service / event hook / timer / effect 计数为 0、账本条目 `Disposed`、`Weak` 探到实例数据已释放 |
//! | `max_instances_limit_rejects_the_third_instance_and_frees_the_slot_after_unload` | T12 / AC1（§7.6） | `max_instances = 2` 装到第 3 个 → 拒绝装载：`wasm.trap` + message 说明宿主实例数上限、`live_count / count` 不动（被拒的那次不占名额）；卸掉一个后第 3 个装得上（名额归还） |
//! | `auto_tick_interrupts_a_spinning_guest_without_a_manual_advance` | T12 / AC2（§2.6 / §9.5 第 8 项） | `auto_tick = Some(5ms)` + 小 `time_ms`：guest 自旋被 ticker 线程推的 epoch 打断 → `wasm.limit_time`，**没有手动 `advance_epoch`**（`epoch_advances == 0`） |
//!
//! 被测件是真组件：`guest/fail_guest`（T8 新增：按配置 trap / 自旋烧 fuel 与 epoch / 涨内存）、
//! `guest/greeter_provider`（T5 的提供方，T8 加了 `{"trap": true}` 开关）、`guest/greeter_consumer`、`guest/hello`。
//! fixture 取 `crates/cordis-wasm/tests/fixtures/`（`scripts/build-guest-fixtures.sh` 重生成）。
//!
//! **超限用例不用真实 sleep**（AC2）：epoch 靠 `WasmConfig.auto_tick = None` + 测试里的
//! `WasmHost::advance_epoch()` 手动推进（由日志 sink 在看到自旋标记时推一次）。
use std::cell::{Cell as StdCell, RefCell};
use std::future::Future;
use std::rc::{Rc, Weak};
use std::task::{Context as TaskContext, Poll, Waker};
use std::time::Duration;

use cordis_core::{
    Context, CordisError, ErrorCode, Event, EventScope, Fiber, FiberState, LogRecord, LogSink,
    ServiceKey,
};
use cordis_loader::fs::MemoryFileStore;
use cordis_loader::resolve::PluginFactory;
use cordis_plugin_timer::{ManualClock, TimerDriver, TimerPlugin, TimerService, TIMER_KEY};
use cordis_wasm::{
    bind_event, Contract, InstancePhase, TimerPort, TimerServicePort, WasmConfig, WasmHost,
    WasmLimits, WasmPluginFactory, WasmResolver,
};
use serde_json::Value;

// 事件表的两行示例事件（§6.4 / §7.1）：`fail-guest` 订阅 `hello/ping`。
bind_event!(pub HELLO_PING: "hello/ping" => "hello-ping": u32);
bind_event!(pub HELLO_PONG: "hello/pong" => "hello-pong": String);

/// 宿主侧的 greeter trait（原生消费者的类型面；与 `tests/services.rs` 同一份）。
pub trait Greeter {
    fn greet(&self, name: String) -> Result<String, String>;
    fn calls(&self) -> Result<u32, String>;
}

cordis_wasm::bind_service! {
    /// 宿主绑定表的一行：接口全名 ↔ 类型化代理 ↔ 原生 trait。
    pub GREETER_BINDING: "cordis:plugin-services/greeter@0.1.0" => GreeterProxy : Greeter {
        fn greet(name: String) -> Result<String, String>;
        fn calls() -> Result<u32, String>;
    }
}

/// 示例服务接口的全名（组件 import / export 里出现的那个）。
const GREETER: &str = "cordis:plugin-services/greeter@0.1.0";

/// `guest/fail_guest`（T8 的四类失败夹具）。
const FAIL_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/fail-guest/manifest.yaml"
));
const FAIL_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/fail-guest/fail_guest.wasm"
));

/// `guest/hello`（没有事件订阅、没有服务接口的干净插件：AC4 的「再装一个、再卸一次」）。
const HELLO_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/hello/manifest.yaml"
));
const HELLO_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/hello/hello.wasm"
));

/// `guest/greeter_provider`（类型化服务提供方；`{"trap": true}` 时 `greet` trap）。
const PROVIDER_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/greeter-provider/manifest.yaml"
));
const PROVIDER_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/greeter-provider/greeter_provider.wasm"
));

/// `guest/timer_guest`（import `cordis:plugin/timers@0.1.0`）：契约里没注入 `TimerPort` 时它在
/// `instantiate` 之前就被 `check_unbound_imports` 拒成 `wasm.interface_missing` —— 「激活期在建 `Store` 之前
/// 就失败」那条路的现成夹具（第 3 轮评审 major）。
const TIMER_GUEST_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/timer-guest/manifest.yaml"
));
const TIMER_GUEST_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/timer-guest/timer_guest.wasm"
));

/// `guest/greeter_consumer`（import 同一个服务接口：缺接口负例）。
const CONSUMER_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/greeter-consumer/manifest.yaml"
));
const CONSUMER_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/greeter-consumer/greeter_consumer.wasm"
));

/// 自旋的圈数（燃料 / epoch 两种超限的载荷：每圈一条日志 = 一次宿主 import 调用 + 一次回边检查）。
const SPIN: u64 = 100_000;
/// 燃料限额：够 init / configure 走完，撑不过 `SPIN` 圈（实测值，见 `docs/test-baseline.md` §4.16）。
const TIGHT_FUEL: u64 = 300_000;
/// 线性内存限额（字节）：够实例化与健康插件，撑不过 `{"alloc": 64 MiB}`。
const TIGHT_MEMORY: usize = 4 * 1024 * 1024;

/// `hello/ping` 的内核事件描述符（宿主载荷 u32）。
fn ping() -> Event<u32> {
    Event::new("hello/ping")
}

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
/// 内存日志 sink +（可选）**手动推进 epoch** 的钩子。
///
/// AC2：超限用例不许用真实 sleep。`limit_time` 那条靠这里 —— `auto_tick = None` 时 epoch 只有
/// `WasmHost::advance_epoch()` 能推，看到 guest 的 `spin i=` 那条日志就推一次（`increment_epoch`
/// 只碰引擎的原子计数、不碰正在借出的 `Store`，所以在日志回调里推是安全的）。
#[derive(Debug, Default)]
struct RecordingSink {
    records: RefCell<Vec<LogRecord>>,
    /// `(标记, 宿主)`：日志正文含这个标记时推一次 epoch，然后解挂。
    epoch_trigger: RefCell<Option<(String, Weak<WasmHost>)>>,
    /// 推过几次（断言「是手动推的」）。
    epoch_advances: StdCell<u32>,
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

    fn count_matching(&self, needle: &str) -> usize {
        self.messages_matching(needle).len()
    }

    /// 看到正文含 `marker` 的日志时推一次 epoch（只推一次）。
    fn arm_epoch_advance(&self, host: &Rc<WasmHost>, marker: &str) {
        *self.epoch_trigger.borrow_mut() = Some((marker.to_owned(), Rc::downgrade(host)));
    }

    fn epoch_advances(&self) -> u32 {
        self.epoch_advances.get()
    }
}

impl LogSink for RecordingSink {
    fn log(&self, record: &LogRecord) {
        self.records.borrow_mut().push(record.clone());
        let trigger = {
            let mut slot = self.epoch_trigger.borrow_mut();
            let hit = slot
                .as_ref()
                .is_some_and(|(marker, _)| record.message.contains(marker.as_str()));
            if hit {
                slot.take()
            } else {
                None
            }
        };
        if let Some((_, host)) = trigger {
            if let Some(host) = host.upgrade() {
                host.advance_epoch();
                self.epoch_advances.set(self.epoch_advances.get() + 1);
            }
        }
    }
}

/// 一次装配现场：根上下文（装内存 sink）+ `TimerPlugin`（手控时钟）+ `TimerServicePort` +
/// `WasmHost` + 契约（事件表 / 服务绑定表按需带）。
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
    /// 全量契约：事件表两行 + greeter 服务绑定 + 定时器端口。
    fn new(config: WasmConfig) -> Self {
        Self::build(config, true, true)
    }

    /// 按需裁契约：`with_events` = 事件表带不带示例事件；`with_greeter` = 绑定表带不带 greeter。
    fn build(config: WasmConfig, with_events: bool, with_greeter: bool) -> Self {
        Self::build_with(config, with_events, with_greeter, true)
    }

    /// 契约里**不带 `TimerPort`**（第 3 轮评审 major 的复现现场）：import `timers` 的组件会在
    /// `check_unbound_imports` 被拒成 `wasm.interface_missing` —— 那一步在 `build_store` 之前，
    /// 槽里根本没有 `Store`。
    fn without_timer_port() -> Self {
        Self::build_with(WasmConfig::default(), true, true, false)
    }

    fn build_with(
        config: WasmConfig,
        with_events: bool,
        with_greeter: bool,
        with_timer_port: bool,
    ) -> Self {
        let sink = RecordingSink::new();
        let root = Context::root();
        root.install_log_sink(sink.clone());
        let host = WasmHost::new(config);

        // 手控时钟：时间只在测试推进时前进（确定性）。
        let clock: Rc<ManualClock> = Rc::new(ManualClock::new());
        let driver: Rc<dyn TimerDriver> = clock.clone();
        let fiber = root
            .plugin(TimerPlugin::new(driver), Value::Null)
            .expect("install the timer plugin");
        block_on(fiber.await_settled()).expect("the timer plugin activates");
        let service = root.get(&TIMER_KEY).expect("the timer service is provided");
        let port = Rc::new(TimerServicePort::new(service.clone()));

        let mut builder = Contract::builder();
        if with_timer_port {
            builder = builder.timer(Rc::clone(&port) as Rc<dyn TimerPort>);
        }
        if with_events {
            builder = builder.event(HELLO_PING).event(HELLO_PONG);
        }
        if with_greeter {
            builder = builder.service(GREETER_BINDING);
        }
        let contract = Rc::new(builder.build());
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

    /// 走完 `resolve`（读清单 → 读字节 → 编译 → 加载前校验），拿到工厂。
    fn load(
        &self,
        dir: &str,
        manifest: &str,
        entry: &str,
        wasm: &[u8],
    ) -> Result<Rc<WasmPluginFactory>, CordisError> {
        let store = Rc::new(MemoryFileStore::new());
        store.set_file(format!("/plugins/{dir}/manifest.yaml"), manifest);
        store.set_file_bytes(format!("/plugins/{dir}/{entry}"), wasm.to_vec());
        let resolver: Rc<WasmResolver> = self.host.resolver(store, Rc::clone(&self.contract));
        resolver.load(&format!("/plugins/{dir}"))
    }

    fn load_fail_guest(&self) -> Rc<WasmPluginFactory> {
        self.load("fail-guest", FAIL_MANIFEST, "fail_guest.wasm", FAIL_WASM)
            .expect("resolve fail-guest")
    }

    fn load_provider(&self) -> Rc<WasmPluginFactory> {
        self.load(
            "greeter-provider",
            PROVIDER_MANIFEST,
            "greeter_provider.wasm",
            PROVIDER_WASM,
        )
        .expect("resolve greeter-provider")
    }

    /// `spawn` 一个工厂并驱动到收敛（激活失败了也返回，调用方自己判状态）。
    fn spawn(&self, factory: &Rc<WasmPluginFactory>, config: Value) -> Fiber {
        let fiber = factory
            .spawn(&self.root, config)
            .expect("spawn the wasm plugin");
        let _ = block_on(fiber.await_settled());
        fiber
    }

    /// `spawn` 并断言激活成功。
    fn spawn_active(&self, factory: &Rc<WasmPluginFactory>, config: Value) -> Fiber {
        let fiber = self.spawn(factory, config);
        assert_eq!(
            fiber.state(),
            FiberState::Active,
            "插件要激活成功（error: {:?}）",
            fiber.error()
        );
        fiber
    }

    /// 原生消费者：`ctx.get` 拿到类型化代理。
    fn native_proxy(&self) -> Rc<GreeterProxy> {
        self.root
            .get(&ServiceKey::<GreeterProxy>::new(GreeterProxy::SERVICE_NAME))
            .expect("原生消费者能 ctx.get 到类型化代理")
    }
}

/// 把 fiber 卸掉（`dispose` 是异步清理，要驱动）。
fn dispose(fiber: &Fiber) {
    block_on(fiber.dispose());
}
/// AC1（W-M4-06a）：**缺接口**两种形状都在加载前拒成 `wasm.interface_missing`，消息指向插件与缺的东西。
#[test]
fn w_m4_06_missing_interface_is_rejected_before_load() {
    // 形状一：组件 import 的服务接口宿主没有（动态桥关掉 = 退回「宿主认识所有服务接口」）。
    let harness = Harness::build(
        WasmConfig {
            dynamic_services: false,
            ..WasmConfig::default()
        },
        true,
        false,
    );
    let error = harness
        .load(
            "greeter-consumer",
            CONSUMER_MANIFEST,
            "greeter_consumer.wasm",
            CONSUMER_WASM,
        )
        .expect_err("宿主不认识服务接口：加载前就要拒");
    assert_eq!(error.code, ErrorCode::WasmInterfaceMissing);
    assert_eq!(error.code.as_str(), "wasm.interface_missing");
    assert!(
        error.message.contains("greeter-consumer"),
        "消息带插件名：{}",
        error.message
    );
    assert!(
        error.message.contains(GREETER) && error.message.contains("dynamic_services"),
        "消息指出缺的是哪个接口与原因：{}",
        error.message
    );

    // 形状二：清单订阅了宿主事件表里没有的事件。
    let harness = Harness::new(WasmConfig::default());
    let manifest = FAIL_MANIFEST.replace(
        "subscribe: [hello/ping, hello/pong]",
        "subscribe: [hello/nope]",
    );
    assert_ne!(manifest, FAIL_MANIFEST, "清单里要有 subscribe 那一行可改");
    let error = harness
        .load("fail-guest", &manifest, "fail_guest.wasm", FAIL_WASM)
        .expect_err("订阅事件表里没有的事件：加载前就要拒");
    assert_eq!(error.code, ErrorCode::WasmInterfaceMissing);
    assert!(
        error.message.contains("fail-guest") && error.message.contains("hello/nope"),
        "消息带插件名与事件名：{}",
        error.message
    );
    assert!(
        error.message.contains("host event table"),
        "消息说明原因（宿主事件表里没有）：{}",
        error.message
    );
}

/// AC1（W-M4-06b）：**版本不兼容**在加载前拒成 `wasm.api_version`，消息给插件要求的范围与宿主契约版本。
#[test]
fn w_m4_06_api_version_is_rejected_before_load() {
    let harness = Harness::new(WasmConfig::default());
    let manifest = HELLO_MANIFEST.replace("api: \">=0.1.0 <0.2.0\"", "api: \">=0.2.0 <0.3.0\"");
    assert_ne!(manifest, HELLO_MANIFEST, "清单里要有 api 那一行可改");

    let error = harness
        .load("hello", &manifest, "hello.wasm", HELLO_WASM)
        .expect_err("api 范围不覆盖宿主契约版本：加载前就要拒");
    assert_eq!(error.code, ErrorCode::WasmApiVersion);
    assert_eq!(error.code.as_str(), "wasm.api_version");
    assert!(
        error.message.contains("hello"),
        "消息带插件名：{}",
        error.message
    );
    assert!(
        error.message.contains(">=0.2.0 <0.3.0"),
        "消息带插件要求的范围：{}",
        error.message
    );
    assert!(
        error.message.contains("0.1.0"),
        "消息带宿主契约版本：{}",
        error.message
    );

    // 正面对照：同一份组件 + 原 api 范围能装。
    let factory = harness
        .load("hello", HELLO_MANIFEST, "hello.wasm", HELLO_WASM)
        .expect("原 api 范围覆盖 0.1.0，能解析");
    let fiber = harness.spawn_active(&factory, Value::Null);
    dispose(&fiber);
}

/// AC1（W-M4-06c-1）：**燃料耗尽** → `wasm.limit_fuel`；账本的统计字段（`calls` / `traps` /
/// `fuel_used` / `memory_bytes`）记的是真值（T4 起恒 0 的那条，T8 收口）。
#[test]
fn w_m4_06_fuel_exhaustion_is_wasm_limit_fuel() {
    let harness = Harness::new(WasmConfig {
        limits: WasmLimits {
            fuel: TIGHT_FUEL,
            // 不设墙钟上限（`time_ms = 0`）：这一条只让燃料耗尽，两个限额不打架。
            time_ms: 0,
            tick_ms: 0,
            ..WasmLimits::default()
        },
        ..WasmConfig::default()
    });
    let factory = harness.load_fail_guest();
    let fiber = harness.spawn(&factory, serde_json::json!({ "spin": SPIN }));

    assert_eq!(
        fiber.state(),
        FiberState::Failed,
        "燃料耗尽要落到 fiber Failed"
    );
    let error = fiber.error().expect("fiber.error() 要可读");
    assert_eq!(error.code, ErrorCode::WasmLimitFuel);
    assert_eq!(error.code.as_str(), "wasm.limit_fuel");
    assert!(
        error.message.contains("fail-guest"),
        "消息带插件名：{}",
        error.message
    );
    assert!(
        error.message.contains("plugin `fail-guest` at `"),
        "消息带发生在哪个入口：{}",
        error.message
    );

    // 账本同一个错 + 统计字段记真（§6.2：calls / traps / fuel_used / memory_bytes）。
    let entry = harness
        .host
        .registry()
        .find("fail-guest")
        .expect("账本条目要在");
    assert_eq!(entry.phase, InstancePhase::Failed);
    assert_eq!(
        entry.error.as_ref().map(|error| error.code),
        Some(ErrorCode::WasmLimitFuel),
        "账本里的错是同一个"
    );
    assert!(
        entry.traps >= 1,
        "traps 要记这次超限（实际 {}）",
        entry.traps
    );
    assert!(
        entry.calls >= 1,
        "calls 要记进 guest 的次数（实际 {}）",
        entry.calls
    );
    // fuel_used 是「上一次**真进过 guest** 的调用」烧掉的燃料（评审 minor 1 的口径）：故障之后的
    // `wasm:stop` 那次 `stop` 进不去（`Store` 已置毒、烧 0 燃料）→ 不算一次调用、也不覆写读数，
    // 所以这里读到的是**那次 trap 的 `start`** 烧掉的燃料（> 0、且不超过限额）。
    assert!(
        entry.fuel_used > 0 && entry.fuel_used <= TIGHT_FUEL,
        "fuel_used 是上一次真进过 guest 的调用烧掉的燃料（实际 {}）",
        entry.fuel_used
    );
    assert!(
        entry.memory_bytes > 0,
        "memory_bytes 要记此刻的线性内存字节数（实际 {}）",
        entry.memory_bytes
    );
}
/// AC1（W-M4-06c-2）+ AC2：**epoch 到期** → `wasm.limit_time`；`auto_tick = None` + 手动
/// `advance_epoch()`（日志 sink 看到自旋标记时推一次），**没有真实 sleep**。
#[test]
fn w_m4_06_epoch_deadline_is_wasm_limit_time_with_a_manual_tick() {
    let harness = Harness::new(WasmConfig {
        limits: WasmLimits {
            // ticks = ceil(5 / 5) = 1：推一次 epoch 就到期。
            time_ms: 5,
            tick_ms: 5,
            ..WasmLimits::default()
        },
        // AC2：不用真实时间（没有自动推进线程），epoch 只在测试调 advance_epoch 时前进。
        auto_tick: None,
        ..WasmConfig::default()
    });
    assert_eq!(
        harness.host.config().auto_tick,
        None,
        "超限用例必须走手动推进（auto_tick = None）"
    );
    harness.sink.arm_epoch_advance(&harness.host, "spin i=");

    let factory = harness.load_fail_guest();
    let fiber = harness.spawn(&factory, serde_json::json!({ "spin": SPIN }));

    assert_eq!(
        harness.sink.epoch_advances(),
        1,
        "epoch 是测试手动推的（WasmHost::advance_epoch），不是 sleep"
    );
    assert_eq!(fiber.state(), FiberState::Failed);
    let error = fiber.error().expect("fiber.error() 要可读");
    assert_eq!(error.code, ErrorCode::WasmLimitTime);
    assert_eq!(error.code.as_str(), "wasm.limit_time");
    assert!(
        error.message.contains("fail-guest"),
        "消息带插件名：{}",
        error.message
    );
    assert_eq!(
        harness
            .host
            .registry()
            .find("fail-guest")
            .map(|entry| entry.phase),
        Some(InstancePhase::Failed),
        "账本同一步落 Failed"
    );
}

/// AC1（W-M4-06c-3）：**线性内存超限** → limiter 拒绝 → `wasm.limit_memory`。
#[test]
fn w_m4_06_memory_limit_is_wasm_limit_memory() {
    let harness = Harness::new(WasmConfig {
        limits: WasmLimits {
            memory_bytes: TIGHT_MEMORY,
            ..WasmLimits::default()
        },
        ..WasmConfig::default()
    });
    let factory = harness.load_fail_guest();
    let fiber = harness.spawn(&factory, serde_json::json!({ "alloc": 64 * 1024 * 1024 }));

    assert_eq!(fiber.state(), FiberState::Failed);
    let error = fiber.error().expect("fiber.error() 要可读");
    assert_eq!(error.code, ErrorCode::WasmLimitMemory);
    assert_eq!(error.code.as_str(), "wasm.limit_memory");
    assert!(
        error.message.contains("fail-guest"),
        "消息带插件名：{}",
        error.message
    );
    let entry = harness
        .host
        .registry()
        .find("fail-guest")
        .expect("账本条目要在");
    assert_eq!(entry.phase, InstancePhase::Failed);
    assert_eq!(
        entry.error.as_ref().map(|error| error.code),
        Some(ErrorCode::WasmLimitMemory)
    );
    assert!(
        entry.memory_bytes as usize <= TIGHT_MEMORY,
        "账本的 memory_bytes 不超过限额（实际 {}）",
        entry.memory_bytes
    );
}

/// AC1（W-M4-06d）：**崩溃**（`start` 里 panic）→ `wasm.trap`，消息带插件名与入口。
#[test]
fn w_m4_06_trap_in_start_is_wasm_trap() {
    let harness = Harness::new(WasmConfig::default());
    let factory = harness.load_fail_guest();
    let fiber = harness.spawn(&factory, serde_json::json!({ "trap": "start" }));

    assert_eq!(fiber.state(), FiberState::Failed);
    let error = fiber.error().expect("fiber.error() 要可读");
    assert_eq!(error.code, ErrorCode::WasmTrap);
    assert_eq!(error.code.as_str(), "wasm.trap");
    assert!(
        error.message.contains("plugin `fail-guest` at `start`"),
        "消息带插件名与入口：{}",
        error.message
    );
    let entry = harness
        .host
        .registry()
        .find("fail-guest")
        .expect("账本条目要在");
    assert_eq!(entry.phase, InstancePhase::Failed);
    assert_eq!(
        entry.error.as_ref().map(|error| error.code),
        Some(ErrorCode::WasmTrap)
    );
    assert!(entry.traps >= 1, "traps 要记这次崩溃");
}
/// AC3 + AC6①：运行期 `on-timer` trap → 故障位 + 账本 `Failed` + `fiber.restart()` → fiber
/// `Failed`，`fiber.error()` 就是那条错（T5 记的「只记日志、实例仍算 `Active`」在 T8 收口）。
#[test]
fn w_m4_06_on_timer_trap_lands_the_fiber_in_failed() {
    let harness = Harness::new(WasmConfig::default());
    let factory = harness.load_fail_guest();
    let fiber = harness.spawn_active(&factory, serde_json::json!({ "trap": "timer" }));

    // 时钟推到 100ms：周期回调（`on-timer`）里 panic。
    harness.clock.advance(100);

    assert_eq!(
        fiber.state(),
        FiberState::Failed,
        "运行期 on-timer trap 要落到 fiber Failed（error: {:?}）",
        fiber.error()
    );
    let error = fiber.error().expect("fiber.error() 要可读");
    assert_eq!(error.code, ErrorCode::WasmTrap);
    assert!(
        error.message.contains("fail-guest") && error.message.contains("on-timer"),
        "消息带插件名与入口：{}",
        error.message
    );
    let entry = harness
        .host
        .registry()
        .find("fail-guest")
        .expect("账本条目要在");
    assert_eq!(entry.phase, InstancePhase::Failed);
    assert_eq!(
        entry.error.as_ref().map(|error| error.code),
        Some(ErrorCode::WasmTrap),
        "账本与 fiber 是同一个错"
    );

    // 故障日志（§10.2 的故障一行）带插件名、码与 `timer=<handle>` 定位。
    let faults = harness.sink.messages_matching("timer=0");
    assert_eq!(faults.len(), 1, "只记一条故障日志（实际：{faults:?}）");
    assert!(
        faults[0].contains("name=fail-guest") && faults[0].contains("code=wasm.trap"),
        "故障日志带插件名与码：{}",
        faults[0]
    );
}

/// AC3 + AC6①：运行期 `on-event` trap → 同一条 §8.5 故障路径（fiber `Failed`）。
#[test]
fn w_m4_06_on_event_trap_lands_the_fiber_in_failed() {
    let harness = Harness::new(WasmConfig::default());
    let factory = harness.load_fail_guest();
    let fiber = harness.spawn_active(&factory, serde_json::json!({ "trap": "event" }));

    // 宿主派发 hello/ping：guest 的 on-event 回调里 panic。
    let outcome = harness.root.emit(&ping(), 7, EventScope::Unfiltered);
    assert!(
        outcome.is_err(),
        "监听者 trap 的聚合错要冒给派发方（EmitError）"
    );

    assert_eq!(
        fiber.state(),
        FiberState::Failed,
        "运行期 on-event trap 要落到 fiber Failed（error: {:?}）",
        fiber.error()
    );
    let error = fiber.error().expect("fiber.error() 要可读");
    assert_eq!(error.code, ErrorCode::WasmTrap);
    assert!(
        error.message.contains("fail-guest") && error.message.contains("on-event"),
        "消息带插件名与入口：{}",
        error.message
    );
    assert_eq!(
        harness
            .host
            .registry()
            .find("fail-guest")
            .map(|entry| entry.phase),
        Some(InstancePhase::Failed)
    );
    let faults = harness.sink.messages_matching("event=on-event");
    assert!(
        faults
            .iter()
            .any(|line| line.contains("name=fail-guest") && line.contains("code=wasm.trap")),
        "故障日志带插件名、码与 event=on-event：{faults:?}"
    );
}

/// AC3 + AC6①：运行期**类型化服务调用** trap → fiber `Failed`；原生消费者这次调用拿到 `Err`，不级联。
#[test]
fn w_m4_06_service_call_trap_lands_the_fiber_in_failed() {
    let harness = Harness::new(WasmConfig::default());
    let factory = harness.load_provider();
    let provider = harness.spawn_active(&factory, serde_json::json!({ "trap": true }));
    let proxy = harness.native_proxy();

    // 原生消费者调 greet：提供方 trap → 这次调用拿到 Err（宿主侧消息），提供方落到 fiber Failed。
    let error = proxy
        .greet("x".to_string())
        .expect_err("提供方 trap 时这次调用是 Err");
    assert!(
        error.contains("greeter-provider"),
        "消息带提供方插件名：{error}"
    );
    assert!(
        error.contains("greet"),
        "消息带发生在哪个入口（greet）：{error}"
    );

    assert_eq!(
        provider.state(),
        FiberState::Failed,
        "运行期服务调用 trap 要落到 fiber Failed（error: {:?}）",
        provider.error()
    );
    let failure = provider.error().expect("fiber.error() 要可读");
    assert_eq!(failure.code, ErrorCode::WasmTrap);
    assert!(
        failure.message.contains("greeter-provider") && failure.message.contains("greet"),
        "消息带插件名与入口：{}",
        failure.message
    );
    assert_eq!(
        harness
            .host
            .registry()
            .find("greeter-provider")
            .map(|entry| entry.phase),
        Some(InstancePhase::Failed)
    );
}
/// AC3：故障位**粘住** —— `restart()` 之后仍 `Failed`（同一条错、不新增账本条目）；
/// `update()` 清了 error 重跑 `apply` 也被故障位挡回同一条错（不实例化、不登记任何 effect）。
#[test]
fn w_m4_06_fault_bit_is_sticky_across_restart_and_update() {
    let harness = Harness::new(WasmConfig::default());
    let factory = harness.load_fail_guest();
    let fiber = harness.spawn_active(&factory, serde_json::json!({ "trap": "timer" }));
    harness.clock.advance(100);
    assert_eq!(fiber.state(), FiberState::Failed);
    let faulted = fiber.error().expect("故障之后 fiber.error() 要有内容");
    let registry = harness.host.registry();
    let ledger_after_fault = registry.count();
    assert_eq!(ledger_after_fault, 1, "故障前只有一条账本条目");

    // ① `restart()`：不清 error（K3 / K4 边界），fiber 仍是那条错，也不再 spawn 账本条目。
    let outcome = block_on(fiber.restart());
    assert!(
        outcome.is_err(),
        "Failed 的 fiber 上 restart() 仍返回那条错"
    );
    assert_eq!(fiber.state(), FiberState::Failed);
    assert_eq!(
        fiber.error().map(|error| error.code),
        Some(faulted.code),
        "restart 之后仍是同一条错"
    );
    assert_eq!(
        registry.count(),
        ledger_after_fault,
        "restart 没有新 spawn 账本条目"
    );

    // ② `update()`：唯一清 error 的入口（会把 Failed 的 fiber 救回来）—— 重跑 apply，
    //    但故障位在，apply 一进来就返回那条错：fiber 又 Failed、账本条目还是不涨。
    let _ = block_on(fiber.update(Value::Null));
    assert_eq!(
        fiber.state(),
        FiberState::Failed,
        "update 之后仍是 Failed（故障位粘住）"
    );
    assert_eq!(
        fiber.error().map(|error| error.code),
        Some(faulted.code),
        "故障位里的那条错（不是重跑激活得到的新错）"
    );
    assert_eq!(
        registry.count(),
        ledger_after_fault,
        "故障位挡在 activate 开头：不 spawn 账本条目"
    );
    assert!(
        fiber.effects().is_empty(),
        "故障位挡在 activate 开头：一条 effect 都没登记"
    );
    dispose(&fiber);
}

/// AC4（W-M4-07）：四类失败各跑一遍之后，健康插件的服务调用与事件照常，宿主还能再装一个、再卸一次。
#[test]
fn w_m4_07_other_plugins_and_the_host_keep_working_after_each_failure_class() {
    let harness = Harness::new(WasmConfig {
        limits: WasmLimits {
            fuel: TIGHT_FUEL,
            time_ms: 5,
            tick_ms: 5,
            memory_bytes: TIGHT_MEMORY,
            ..WasmLimits::default()
        },
        ..WasmConfig::default()
    });
    harness.sink.arm_epoch_advance(&harness.host, "spin i=");

    // 健康插件：greeter 提供方（服务调用）+ fail-guest 健康模式（订阅 hello/ping + 清理 + 定时器）。
    let provider = harness.spawn_active(&harness.load_provider(), Value::Null);
    let healthy = harness.spawn_active(&harness.load_fail_guest(), Value::Null);

    // 每次失败之后都跑一遍的健康检查：服务调用 + 事件 + 再装一个、再卸一次。
    let check = |label: &str| {
        let proxy = harness.native_proxy();
        assert_eq!(
            proxy.greet("ok".to_string()),
            Ok("hello ok".to_string()),
            "{label} 之后健康插件的服务调用照常"
        );
        let before = harness.sink.count_matching("event hello/ping 7");
        harness
            .root
            .emit(&ping(), 7, EventScope::Unfiltered)
            .expect("健康插件的事件监听照常");
        assert_eq!(
            harness.sink.count_matching("event hello/ping 7"),
            before + 1,
            "{label} 之后健康插件的事件照常"
        );
        // 宿主还能再装一个、再卸一次。
        let extra = harness.spawn_active(&harness.load_fail_guest(), Value::Null);
        dispose(&extra);
    };

    // ① 缺接口（加载前拒：订阅的事件不在事件表里）。
    let missing = FAIL_MANIFEST.replace(
        "subscribe: [hello/ping, hello/pong]",
        "subscribe: [hello/nope]",
    );
    let error = harness
        .load("fail-guest-bad", &missing, "fail_guest.wasm", FAIL_WASM)
        .expect_err("缺接口：加载前拒");
    assert_eq!(error.code, ErrorCode::WasmInterfaceMissing);
    check("缺接口");

    // ② 版本不兼容（加载前拒）。
    let versioned = HELLO_MANIFEST.replace("api: \">=0.1.0 <0.2.0\"", "api: \">=0.2.0 <0.3.0\"");
    let error = harness
        .load("hello-bad", &versioned, "hello.wasm", HELLO_WASM)
        .expect_err("版本不兼容：加载前拒");
    assert_eq!(error.code, ErrorCode::WasmApiVersion);
    check("版本不兼容");

    // ③ 超限（运行期：燃料 / epoch 两个限额都紧，谁先到期算谁 —— 这一条只判「限额类」）。
    let limited = harness.spawn(
        &harness.load_fail_guest(),
        serde_json::json!({ "spin": SPIN }),
    );
    let limited_error = limited.error().expect("超限要落到 fiber.error()");
    assert!(
        matches!(
            limited_error.code,
            ErrorCode::WasmLimitFuel | ErrorCode::WasmLimitTime | ErrorCode::WasmLimitMemory
        ),
        "超限落到三类限额码之一（实际：{}）",
        limited_error.code.as_str()
    );
    check("超限");

    // ④ 崩溃（运行期：`start` 里 panic）。
    let crashed = harness.spawn(
        &harness.load_fail_guest(),
        serde_json::json!({ "trap": "start" }),
    );
    assert_eq!(
        crashed.error().map(|error| error.code),
        Some(ErrorCode::WasmTrap)
    );
    check("崩溃");

    dispose(&healthy);
    dispose(&provider);
}
/// AC5（W-M4-05 残留 0）：卸载后内核侧 service / event hook / timer / effect 四类登记为 0、账本条目
/// `Disposed`、`Weak` 探到实例数据已释放。
#[test]
fn w_m4_05_unloading_leaves_no_kernel_registrations_and_releases_the_instance() {
    let harness = Harness::new(WasmConfig::default());
    // 计时器插件自己的 hook（如果有）不算在 wasm 插件账上：先记一个基线。
    let hooks_baseline = harness.root.event_hook_count();
    let timers_baseline = harness.clock.pending();

    let provider = harness.spawn_active(&harness.load_provider(), Value::Null);
    let guest = harness.spawn_active(&harness.load_fail_guest(), Value::Null);
    let guest_uid = guest.uid().expect("guest fiber uid");
    // 卸载前先把代理拿在手里：卸载之后它是「`Weak` 探到实例数据已释放」的探针。
    let proxy = harness.native_proxy();

    // 卸载前：四类登记都在。
    assert!(
        harness.root.service(GREETER).is_some(),
        "卸载前服务在（类型化代理走 ctx.provide）"
    );
    assert!(
        harness.root.event_hook_count_of(guest_uid) >= 1,
        "卸载前 guest 名下有事件 hook"
    );
    assert!(
        harness.clock.pending() > timers_baseline,
        "卸载前有挂着的定时器"
    );
    assert!(
        !guest.effects().is_empty(),
        "卸载前 guest 名下有 effect（清理 / 定时器 / 事件 hook / 两条端点）"
    );
    assert!(
        !provider.effects().is_empty(),
        "卸载前 provider 名下有 effect"
    );
    // 账本的统计字段（§6.2 的 calls / fuel_used / memory_bytes：T4 起恒 0，T8 起记真）——正常激活之后
    // 最后一次进 guest 是 `start`：烧了燃料、内存也分配起来了。
    let before_unload = harness
        .host
        .registry()
        .find("fail-guest")
        .expect("账本条目要在");
    assert_eq!(
        before_unload.calls, 3,
        "calls **恰好**记了 init / configure / start 三次进 guest（评审 minor 1：没进 guest 的尝试不 +1）"
    );
    assert!(
        before_unload.fuel_used > 0,
        "fuel_used 记了上一次调用烧掉的燃料（实际 {}）",
        before_unload.fuel_used
    );
    assert!(
        before_unload.memory_bytes > 0,
        "memory_bytes 记了此刻的线性内存字节数（实际 {}）",
        before_unload.memory_bytes
    );

    // 卸载：内核 LIFO（wasm:stop → 事件 hook → 服务下线 → guest 清理 → 丢 Store）。
    dispose(&guest);
    dispose(&provider);
    assert_eq!(guest.state(), FiberState::Disposed);
    assert_eq!(provider.state(), FiberState::Disposed);

    // ① 内核侧四类登记为 0：service / event hook / timer / effect。
    assert!(
        harness.root.service(GREETER).is_none(),
        "卸载后服务下线（provide 的 effect 随 fiber 退役）"
    );
    assert_eq!(
        harness.root.event_hook_count_of(guest_uid),
        0,
        "卸载后 guest 名下的事件 hook 为 0"
    );
    assert_eq!(
        harness.root.event_hook_count(),
        hooks_baseline,
        "卸载后总 hook 数回到装 wasm 插件之前的基线"
    );
    assert_eq!(
        harness.clock.pending(),
        timers_baseline,
        "卸载后手控时钟上没有还挂着的定时器"
    );
    assert_eq!(harness.port.pending(), 0, "TimerServicePort 侧也归零");
    assert_eq!(
        harness.service.ledger().pending,
        0,
        "TimerService 侧挂着的调度归零"
    );
    assert!(
        guest.effects().is_empty(),
        "卸载后 guest 名下的 effect 为 0"
    );
    assert!(
        provider.effects().is_empty(),
        "卸载后 provider 名下的 effect 为 0"
    );

    // ② 账本条目 `Disposed`。
    let registry = harness.host.registry();
    assert_eq!(
        registry.find("greeter-provider").map(|entry| entry.phase),
        Some(InstancePhase::Disposed),
        "卸载后账本条目落 Disposed"
    );
    assert_eq!(
        registry.find("fail-guest").map(|entry| entry.phase),
        Some(InstancePhase::Disposed),
        "卸载后账本条目落 Disposed"
    );
    assert_eq!(registry.live_count(), 0, "卸载后没有还占位的条目");

    // ③ `Weak` 探到实例数据已释放：卸载前拿到的类型化代理只持实例槽的弱引用（`GuestCall` 的
    //    `Weak<InstanceSlot>`），实例槽已经随 effect 释放 → 再调只能拿到「provider instance is gone」。
    let error = proxy
        .greet("late".to_string())
        .expect_err("卸载之后代理调不动（实例数据已释放）");
    assert!(
        error.contains("the provider instance is gone"),
        "消息说明实例已释放：{error}"
    );
}

/// 一个**原生**插件：`inject` 了 greeter 服务接口，在**它自己的 `apply` 里**调那个 wasm 提供方。
///
/// 它把「本线程上没有 fiber 转移在飞」这条判据另一头的洞摆在明面上：原生的 `apply` 本身就在**一轮
/// fiber 转移里**（`claimed`），而 `cordis-wasm` 看不到那一轮（`APPLY_DEPTH` 只数本 crate 的
/// `apply`）—— 所以我方会先驱动一次 restart、在 `settle_dependents` 上停住，然后按
/// `restart=deferred` 记一条 error 并挂回延后队列（见 `InstanceSlot::schedule_restart`）。
struct NativeCaller {
    /// 那一次 `greet` 的返回值（`Err(String)` = 提供方 trap 了）。
    outcome: Rc<RefCell<Option<Result<String, String>>>>,
    /// `apply` 跑了几次（断言它没被莫名其妙地重跑）。
    applies: Rc<StdCell<u32>>,
}

impl cordis_core::Plugin for NativeCaller {
    type Config = Value;

    fn name(&self) -> &str {
        "native-caller"
    }

    fn inject(&self) -> cordis_core::Inject {
        cordis_core::Inject::of(&[GREETER])
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> cordis_core::LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            if let Some(proxy) =
                ctx.get(&ServiceKey::<GreeterProxy>::new(GreeterProxy::SERVICE_NAME))
            {
                *self.outcome.borrow_mut() = Some(proxy.greet("native-in-apply".to_string()));
            }
            self.applies.set(self.applies.get() + 1);
            Ok(())
        })
    }
}

/// 评审 major 1 的「过宽」那一半：故障发生在**别的 guest 的调用栈上**（宿主 → guest A → A 的
/// `events-in::emit` → guest B 的 `on-event` trap）。
///
/// 修前（判据是「有没有 guest 调用在栈上」）：B 的 restart 被跳过 —— B 的 fiber 停 `Active`、槽仍 `Live`、
/// `Store` 已置毒还挂着；之后每次投递再 trap 一次；B 的 `every` 也没有被取消。修后：故障位 + 账本 +
/// 槽 `Failed` 当场记，延后的 restart 在 **A 的 guest 调用返回那一刻**被推完 —— B 落 fiber `Failed`，
/// 它的 `every` 被取消，再投递不重复 trap、不重复记日志。
#[test]
fn w_m4_06_a_fault_inside_a_nested_guest_event_dispatch_lands_when_the_emitting_guest_returns() {
    let harness = Harness::new(WasmConfig::default());
    // A：收到 hello/ping 就回发 hello/pong（guest → guest 嵌套派发）。B：事件回调里 trap，还排着一条 every(100)。
    let emitter_manifest = FAIL_MANIFEST.replace("name: fail-guest", "name: fail-guest-a");
    let trapper_manifest = FAIL_MANIFEST.replace("name: fail-guest", "name: fail-guest-b");
    assert_ne!(
        emitter_manifest, FAIL_MANIFEST,
        "清单里要有 name 那一行可改"
    );
    let emitter = harness.spawn_active(
        &harness
            .load(
                "fail-guest-a",
                &emitter_manifest,
                "fail_guest.wasm",
                FAIL_WASM,
            )
            .expect("resolve fail-guest-a"),
        serde_json::json!({ "emit": "pong" }),
    );
    let trapper = harness.spawn_active(
        &harness
            .load(
                "fail-guest-b",
                &trapper_manifest,
                "fail_guest.wasm",
                FAIL_WASM,
            )
            .expect("resolve fail-guest-b"),
        serde_json::json!({ "trap": "event" }),
    );
    assert_eq!(
        harness.clock.pending(),
        1,
        "B 排了一条 every(100)（故障之后它必须被取消）"
    );

    // 宿主 emit hello/ping(7)：A 的 on-event 里发 hello/pong（**在 A 的 guest 调用栈上**），B 的 on-event 里 trap。
    let _ = harness.root.emit(&ping(), 7, EventScope::Unfiltered);

    assert_eq!(
        trapper.state(),
        FiberState::Failed,
        "B 要落到 fiber Failed（error: {:?}）",
        trapper.error()
    );
    let error = trapper.error().expect("fiber.error() 要可读");
    assert_eq!(error.code, ErrorCode::WasmTrap);
    assert!(
        error.message.contains("fail-guest-b") && error.message.contains("on-event"),
        "消息带插件名与入口：{}",
        error.message
    );
    assert_eq!(
        harness
            .host
            .registry()
            .find("fail-guest-b")
            .map(|entry| entry.phase),
        Some(InstancePhase::Failed)
    );
    // B 的 `every(100)` 被摘表 + 取消（不然每个周期往一个进不去的实例上空转）。
    assert_eq!(harness.clock.pending(), 0, "B 的 every(100) 被取消");
    assert_eq!(harness.port.pending(), 0, "TimerServicePort 侧也归零");
    assert_eq!(
        harness.service.ledger().pending,
        0,
        "TimerService 侧没有还挂着的调度"
    );
    // 只记一条故障日志；再投递不重复 trap、不重复记日志。
    assert_eq!(
        harness.sink.count_matching("event=on-event"),
        1,
        "只记一条故障日志（实际：{:?}）",
        harness.sink.messages_matching("event=on-event")
    );
    let traps = harness
        .host
        .registry()
        .find("fail-guest-b")
        .map(|entry| entry.traps);
    let _ = harness.root.emit(&ping(), 8, EventScope::Unfiltered);
    assert_eq!(
        harness
            .host
            .registry()
            .find("fail-guest-b")
            .map(|entry| entry.traps),
        traps,
        "再投递不重复 trap（槽已 Failed → wasm.stopped）"
    );
    assert_eq!(
        harness.sink.count_matching("event=on-event"),
        1,
        "也不重复记故障日志"
    );

    // A（发事件的那一个）照常：fiber 与账本都还 Active。
    assert_eq!(emitter.state(), FiberState::Active);
    assert_eq!(
        harness
            .host
            .registry()
            .find("fail-guest-a")
            .map(|entry| entry.phase),
        Some(InstancePhase::Active)
    );

    dispose(&emitter);
    dispose(&trapper);
}

/// 评审 major 1 的「过窄」那一半 + major 2：**原生插件在它自己的 `apply` 里调**那个 trap 的 wasm 提供方。
///
/// 那一轮转移我们在 `cordis-wasm` 里看不到（`APPLY_DEPTH` 只数本 crate 的 `apply`），所以驱动会先在
/// `settle_dependents` 上停住 —— 修前：空轮询 10_000 次后把 `None` **直接丢掉**（记一条 core
/// warn、fiber 停在 `Loading`、`error()` 仍 `None`、还没人知道）。修后：记一条
/// `restart=deferred` 的 error 并挂回延后队列 —— 下一个可运行点（这里用 `WasmHost::advance_epoch`）把
/// 它落到 fiber `Failed`；**挂起期间账本 `Failed` 的实例仍然占位**（`live_count` 按「`Store` 还在不在」算，
/// 不是按相位），落到 `Failed` 之后才不占。
#[test]
fn w_m4_06_a_fault_during_a_native_dependents_apply_is_deferred_logged_and_lands_later() {
    let harness = Harness::new(WasmConfig::default());
    let provider = harness.spawn_active(
        &harness.load_provider(),
        serde_json::json!({ "trap": true }),
    );

    let outcome: Rc<RefCell<Option<Result<String, String>>>> = Rc::new(RefCell::new(None));
    let applies = Rc::new(StdCell::new(0));
    let caller = NativeCaller {
        outcome: Rc::clone(&outcome),
        applies: Rc::clone(&applies),
    };
    let native = harness
        .root
        .plugin(caller, Value::Null)
        .expect("装原生消费方插件");
    let _ = block_on(native.await_settled());
    assert_eq!(
        applies.get(),
        1,
        "原生插件的 apply 跑了一次（它 inject 了 greeter、在 apply 里调提供方）"
    );
    let call = outcome.borrow().clone().expect("apply 里拿到过类型化代理");
    let failure = call.expect_err("提供方 trap 时那次调用是 Err");
    assert!(
        failure.contains("greeter-provider") && failure.contains("greet"),
        "消息带提供方插件名与入口：{failure}"
    );

    // 当场记的：账本 Failed + 一条故障日志 + 一条「restart 没落地」的 error（不静默丢）。
    let registry = harness.host.registry();
    assert_eq!(
        registry.find("greeter-provider").map(|entry| entry.phase),
        Some(InstancePhase::Failed),
        "账本当场落 Failed"
    );
    assert_eq!(
        registry
            .find("greeter-provider")
            .and_then(|entry| entry.error)
            .map(|error| error.code),
        Some(ErrorCode::WasmTrap)
    );
    assert!(
        harness.sink.count_matching("call=greet") >= 1,
        "故障日志（call=greet）要记（实际：{:?}）",
        harness.sink.messages_matching("call=greet")
    );
    let deferred_logs = harness.sink.messages_matching("restart=deferred");
    assert_eq!(
        deferred_logs.len(),
        1,
        "restart 没落地要记一条 error（**不静默丢**）：{deferred_logs:?}"
    );
    assert!(
        deferred_logs[0].contains("name=greeter-provider")
            && deferred_logs[0].contains("code=wasm.trap"),
        "这条 error 带插件名与码：{}",
        deferred_logs[0]
    );

    // major 2：账本已经 Failed，但 Store 还在槽里（延后失败）→ **仍然占位**。
    assert_eq!(
        registry.live_count(),
        1,
        "延后失败的实例仍占着 Store：live_count 要算它（按相位排除 Failed 就会放超）"
    );

    // 下一个可运行点：把延后的 restart 推完 —— 落到 fiber Failed，占位放掉。
    harness.host.advance_epoch();
    assert_eq!(
        provider.state(),
        FiberState::Failed,
        "可运行点之后 fiber 要落到 Failed（error: {:?}）",
        provider.error()
    );
    assert_eq!(
        provider.error().map(|error| error.code),
        Some(ErrorCode::WasmTrap)
    );
    assert_eq!(registry.live_count(), 0, "Store 丢掉之后不占位");
    assert_eq!(
        harness.sink.count_matching("restart=deferred"),
        1,
        "可运行点那一次落地了，不再追加 deferred"
    );
    assert_eq!(applies.get(), 1, "原生插件没有被莫名其妙地重跑 apply");
}

/// 第 3 轮评审 major：**激活期在建 `Store` 之前就失败**的条目也要把占位放掉（`live_count` 按「`Store` 还在不在」算，
/// 不能永久把一条从未建过 `Store` 的死条目算成占位 —— `max_instances` 按 `live_count` 卡上限时会白吃名额）。
///
/// 两条复现路都在 `build_store` / `linker.instantiate` 之前或那一带失败、且账本相位按 T4 契约停 `Failed`
/// 不转 `Disposed`：
/// - ① `check_unbound_imports`：`timer_guest` import 了 `timers`，而契约里没有 `TimerPort` →
///   `wasm.interface_missing`（槽里根本没有 `Store`）；
/// - ② `linker.instantiate`：`memory_bytes` 给小（1 KiB）→ limiter 在实例化期就拒 → `wasm.limit_memory`。
///
/// 修前（`drop_store` 里 `if dropped { release_store }`）：这两条的 `dropped` 都是 `false` → `release_store` 不调
/// → 死条目的 `store_live` 永远为真 → 下面两条 `live_count() == 0` 都会读到 1。
#[test]
fn w_m4_06_an_activation_failure_before_the_store_exists_does_not_keep_occupying() {
    // ① `check_unbound_imports` 在 `build_store` 之前拒（契约里没有 `TimerPort`）。
    let harness = Harness::without_timer_port();
    let factory = harness
        .load(
            "timer-guest",
            TIMER_GUEST_MANIFEST,
            "timer_guest.wasm",
            TIMER_GUEST_WASM,
        )
        .expect("`resolve` 只查 import / 清单，能过");
    let fiber = harness.spawn(&factory, Value::Null);
    assert_eq!(fiber.state(), FiberState::Failed);
    let error = fiber.error().expect("fiber.error() 要可读");
    assert_eq!(error.code, ErrorCode::WasmInterfaceMissing);
    assert!(
        error.message.contains("timer-guest") && error.message.contains("TimerPort"),
        "消息指出插件与缺的是 `TimerPort`：{}",
        error.message
    );
    assert_eq!(
        harness
            .host
            .registry()
            .find("timer-guest")
            .map(|entry| entry.phase),
        Some(InstancePhase::Failed),
        "账本按 T4 契约停 Failed（不转 Disposed）"
    );
    assert_eq!(
        harness.host.registry().live_count(),
        0,
        "建 Store 之前就失败：这条一个 Store 都没有，不该占位"
    );

    // ② `linker.instantiate` 期 limiter 拒绝（`memory_bytes = 1 KiB` 装不下组件的初始内存）。
    let harness = Harness::new(WasmConfig {
        limits: WasmLimits {
            memory_bytes: 1024,
            ..WasmLimits::default()
        },
        ..WasmConfig::default()
    });
    let fiber = harness.spawn(&harness.load_fail_guest(), Value::Null);
    assert_eq!(fiber.state(), FiberState::Failed);
    let error = fiber.error().expect("fiber.error() 要可读");
    assert!(
        matches!(error.code, ErrorCode::WasmLimitMemory | ErrorCode::WasmTrap),
        "实例化期失败（限额或 trap），实际 {}",
        error.code.as_str()
    );
    assert_eq!(
        harness.host.registry().live_count(),
        0,
        "实例化期就失败：Store 从没进过槽，不该占位"
    );

    // 正面对照：装得起来的实例照旧占位、卸掉之后放掉。
    let harness = Harness::new(WasmConfig::default());
    let fiber = harness.spawn_active(&harness.load_fail_guest(), Value::Null);
    assert_eq!(harness.host.registry().live_count(), 1, "活着的实例占位");
    dispose(&fiber);
    assert_eq!(harness.host.registry().live_count(), 0, "卸掉之后放掉占位");
}

/// T12 / AC1（§7.6）：**宿主实例数上限**在**建新 Store 之前**按 `live_count()` 卡：到上限拒绝装载
/// （`wasm.trap`，message 说明是宿主实例数上限，不新增码）；被拒的那次不落账本条目、不占名额；
/// 卸掉一个之后名额归还，同一份工厂能装上。
#[test]
fn max_instances_limit_rejects_the_third_instance_and_frees_the_slot_after_unload() {
    let harness = Harness::new(WasmConfig {
        limits: WasmLimits {
            max_instances: 2,
            ..WasmLimits::default()
        },
        auto_tick: None,
        ..WasmConfig::default()
    });
    let hello = harness
        .load("hello", HELLO_MANIFEST, "hello.wasm", HELLO_WASM)
        .expect("resolve hello");
    let fail_guest = harness.load_fail_guest();
    let provider = harness.load_provider();

    // 名额 2：前两个装得上，账本两条都占位。
    let first = harness.spawn_active(&hello, Value::Null);
    let second = harness.spawn_active(&fail_guest, Value::Null);
    assert_eq!(
        harness.host.registry().live_count(),
        2,
        "两个活实例占满名额"
    );
    assert_eq!(harness.host.registry().count(), 2);

    // 第 3 个：到上限 → 拒绝装载（wasm.trap + message 说明宿主实例数上限）。
    let rejected = harness.spawn(&provider, serde_json::json!({ "trap": false }));
    assert_eq!(
        rejected.state(),
        FiberState::Failed,
        "到 max_instances 上限要拒绝装载（error: {:?}）",
        rejected.error()
    );
    let error = rejected.error().expect("fiber.error() 要可读");
    assert_eq!(error.code, ErrorCode::WasmTrap, "码按 §7.6 沿用 wasm.trap");
    assert_eq!(error.code.as_str(), "wasm.trap");
    assert!(
        error.message.contains("greeter-provider"),
        "消息带插件名：{}",
        error.message
    );
    assert!(
        error.message.contains("host instance limit")
            && error.message.contains("max_instances = 2"),
        "message 说明是宿主实例数上限（带上限值）：{}",
        error.message
    );
    // 被拒的那次不占名额、不落账本条目（检查在 spawn 之前）。
    assert_eq!(
        harness.host.registry().live_count(),
        2,
        "被拒的实例不留占位"
    );
    assert_eq!(harness.host.registry().count(), 2, "被拒的实例不落账本条目");
    assert!(
        harness.host.registry().find("greeter-provider").is_none(),
        "被拒的实例不该出现在账本里"
    );

    // 卸一个 → 名额归还 → 第 3 个装得上。
    dispose(&first);
    assert_eq!(harness.host.registry().live_count(), 1, "卸掉的归还名额");
    let third = harness.spawn_active(&provider, serde_json::json!({ "trap": false }));
    assert_eq!(
        harness.host.registry().live_count(),
        2,
        "名额归还后第 3 个装上"
    );
    dispose(&second);
    dispose(&third);
    assert_eq!(harness.host.registry().live_count(), 0, "全卸掉归零");
}

/// T12 / AC2（§2.6 / §9.5 第 8 项）：`auto_tick = Some(5ms)` 时宿主起 ticker 线程，guest 自旋被
/// **ticker 线程**推的 epoch 打断（`wasm.limit_time`）—— 测试**不调 `advance_epoch`**、不靠手动推进。
///
/// 这条和 `w_m4_06_epoch_deadline_is_wasm_limit_time_with_a_manual_tick` 成对：那条是 `auto_tick = None`
/// + 手动推（断言 `epoch_advances == 1`），这条是 `Some(5ms)` + 不推（断言 `epoch_advances == 0`）。
#[test]
fn auto_tick_interrupts_a_spinning_guest_without_a_manual_advance() {
    let harness = Harness::new(WasmConfig {
        limits: WasmLimits {
            // ticks = ceil(20 / 5) = 4：ticker 每 5 ms 推一次，约 20 ms 到期。
            time_ms: 20,
            tick_ms: 5,
            // fuel 给足：这条要验的是 epoch（墙钟）打断，不是燃料兜底。
            fuel: 1_000_000_000,
            ..WasmLimits::default()
        },
        auto_tick: Some(Duration::from_millis(5)),
        ..WasmConfig::default()
    });
    assert_eq!(
        harness.host.config().auto_tick,
        Some(Duration::from_millis(5)),
        "这条走 ticker 线程（不是手动推进）"
    );
    // **不** arm_epoch_advance：sink 不调 advance_epoch（epoch_advances 全程为 0）。

    let factory = harness.load_fail_guest();
    let fiber = harness.spawn(&factory, serde_json::json!({ "spin": SPIN }));

    assert_eq!(
        harness.sink.epoch_advances(),
        0,
        "epoch 是 ticker 线程推的，不是测试手动 advance_epoch"
    );
    assert_eq!(
        fiber.state(),
        FiberState::Failed,
        "自旋要被 ticker 推的 epoch 打断（error: {:?}）",
        fiber.error()
    );
    let error = fiber.error().expect("fiber.error() 要可读");
    assert_eq!(error.code, ErrorCode::WasmLimitTime);
    assert_eq!(error.code.as_str(), "wasm.limit_time");
    assert!(
        error.message.contains("fail-guest"),
        "消息带插件名：{}",
        error.message
    );
    assert_eq!(
        harness
            .host
            .registry()
            .find("fail-guest")
            .map(|entry| entry.phase),
        Some(InstancePhase::Failed),
        "账本同一步落 Failed"
    );
}

/// 第 3 轮评审 minor 4：`greeter_provider` 的配置形状校验要有负向用例 —— 多带一个字段的配置要在 `configure`
/// 里被拒（宿主落 `config.invalid`），不能像 T8 第一版那样「`trap` 一开就整段跳过解析」。
#[test]
fn w_m4_06_a_malformed_guest_config_is_reported_as_config_invalid() {
    let harness = Harness::new(WasmConfig::default());
    let factory = harness.load_provider();
    let failed = harness.spawn(&factory, serde_json::json!({ "trap": true, "bogus": 1 }));
    assert_eq!(
        failed.state(),
        FiberState::Failed,
        "多带字段的配置要拒（error: {:?}）",
        failed.error()
    );
    let error = failed.error().expect("fiber.error() 要可读");
    assert_eq!(
        error.code,
        ErrorCode::ConfigInvalid,
        "配置非法走 config.invalid"
    );
    assert_eq!(error.code.as_str(), "config.invalid");
    assert!(
        error.message.contains("greeter-provider") && error.message.contains("unexpected config"),
        "消息带插件名与 guest 给的期望形状：{}",
        error.message
    );
    assert_eq!(
        harness
            .host
            .registry()
            .find("greeter-provider")
            .map(|entry| entry.phase),
        Some(InstancePhase::Failed)
    );
    assert_eq!(
        harness.host.registry().live_count(),
        0,
        "configure 失败 → 卸载已丢 Store → 不占位"
    );

    // 正面对照：`{"trap": false}` 是合法形状，照常激活（并且不会 trap）。
    let harness = Harness::new(WasmConfig::default());
    let provider = harness.spawn_active(
        &harness.load_provider(),
        serde_json::json!({ "trap": false }),
    );
    assert_eq!(
        harness.native_proxy().greet("ok".to_string()),
        Ok("hello ok".to_string()),
        "trap: false 时 greet 照常"
    );
    dispose(&provider);
}
