//! M4 / T10 的语义对拍用例（W-M4-11 / AC-11；方案 `10.1 的共享集）。
//!
//! 共享集 = W-01–W-14 的 14 条行为，每条用例都是「原生 fixture + guest 实现」两份，逐条比对
//! **状态变化 / 事件顺序 / 清理顺序 / 错误语义**。其中 W-01 / W-04 / W-05 / W-06 / W-10 / W-11
//! 六条是**成对跑**的（两份实现的可观察轨迹逐条相等；U-M4-04 的默认口径）；W-07 / W-08 / W-09 /
//! W-12 四条是账本登记的**形态替换**行（差异按行里的口径断言：不默默跳过，也不假装相等）；
//! W-02 / W-03 / W-13 / W-14 三条实现同为「同」行（同样逐条比对）。
//!
//! | 用例 | W 行 | 比对什么（原生 ↔ guest） |
//! | --- | --- | --- |
//! | `w_m4_11_01_lifecycle_activation_and_reactivation_match_native` | W-01 | 激活一次 / 重激活再走一遍；状态序列 `Active → Active → Disposed`；guest 的四阶段折成「一次激活」与原生 `apply` 计数相等 |
//! | `w_m4_11_02_dependency_readiness_pending_then_active` | W-02 | 消费方先装 → `Pending`；提供方就绪 → 自动 `Active` 并调通；提供方退役 → 回 `Pending`；再提供 → 重激活（状态序列与调用的返回值相等） |
//! | `w_m4_11_03_activation_failure_error_semantics_match_native` | W-03 | 激活失败 → `Failed`；`fiber.error()` 的码（`config.invalid`）、插件名与原因句都相等、都读得出来 |
//! | `w_m4_11_04_service_provide_and_duplicate_conflict` | W-04 | 提供服务可读；同 label 重复 provide → `lifecycle.service_conflict`（消息带服务名）；第一个提供方不受影响；退役后服务退表 |
//! | `w_m4_11_05_service_consume_and_convergence` | W-05 | 消费方激活时 `get` 一次并调通；提供方退役 → 依赖方收敛回 `Pending`、`get` 读不到；重新提供 → 重激活再调通 |
//! | `w_m4_11_06_host_event_to_plugin_registration_order_matches_native` | W-06 | 宿主监听者（先 / 后各一条）与两个插件监听者按**注册序**各收到一次；同步（`emit` 返回时都跑完） |
//! | `w_m4_11_07_plugin_event_to_host_is_a_form_replacement` | W-07 | 两边都能发到宿主（同步、plain 收得到）；差异按账本断言：guest 只发 `Unfiltered`、只支持 plain 监听（`bail` / `serial` / `waterfall` 拿不到 guest 的返回协商） |
//! | `w_m4_11_08_same_instance_reentry_is_a_form_replacement` | W-08 | 原生**嵌套执行**；guest 同实例重入**排队（FIFO）+ 最外层桥接返回前 drain** —— 差异逐条断言（共享集不含嵌套断言，U-M4-04） |
//! | `w_m4_11_09_event_payload_types_are_a_form_replacement` | W-09 | 原生载荷是任意 Rust 类型（运行期可注册新事件）；guest 是 WIT 变体 + 编译期事件表（表外事件加载前拒 `wasm.interface_missing`） |
//! | `w_m4_11_10_cleanup_order_lifo_each_once_matches_native` | W-10 | 三条清理按**逆注册序** c → b → a 各一次；再卸不重复；fiber 名下 effect 清零 |
//! | `w_m4_11_11_failure_isolation_matches_native` | W-11 | 一个插件失败不波及健康插件（服务与事件照常）；失败实例的清理按归属回滚一次；宿主还能再装 / 再卸 |
//! | `w_m4_11_12_typed_service_needs_the_host_table` | W-12 | 原生：任意 Rust 类型（无表）；guest：原生消费者只认宿主绑定表里的接口（表外的走动态桥，原生拿不到类型化句柄） |
//! | `w_m4_11_13_timers_attach_to_ctx_and_cancel_is_idempotent` | W-13 | 同一个手控时钟：到点触发一次、取消幂等（重复取消不再触发）、卸载后挂着数归零 |
//! | `w_m4_11_14_logging_goes_through_the_same_logger_facade` | W-14 | 走同一个 Logger 门面与阈值：默认阈值收到一次 `helloworld`；抬到 `warn` 之后两条都收不到 |
//!
//! **被测件是真组件**（`guest/hello` / `guest/fail_configure` / `guest/greeter_provider` / `guest/greeter_consumer` /
//! `guest/event_guest` / `guest/event_listener` / `guest/timer_guest` / `guest/fail_guest` 按 wasm32-wasip2 编出来的
//! wasm，fixture 取 `crates/cordis-wasm/tests/fixtures/`）；**原生 fixture** 是同一文件里用
//! `cordis-core` 直接写的小插件（`FnPlugin` + 几条 helper），两边写的是同一组可观察行为。
//!
//! 报文规范化：guest 的日志正文由 SDK 带上 target 前缀（`hello: cleanup a`），比对前剥掉
//! （`strip_target`）—— 于是两边的「正文」逐条可比；这不是放宽断言，前缀不参与账本比对口径
//! （W-14 的 label 另有断言）。

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::{
    Context, CordisError, Disposer, ErrorCode, Event, EventScope, Exporter, Fiber, FiberState,
    Hook, Inject, LocalBoxFuture, LogLevel, LogRecord, LogSink, Message, Plugin, ServiceKey,
};
use cordis_loader::fs::MemoryFileStore;
use cordis_loader::resolve::PluginFactory;
use cordis_plugin_timer::{ManualClock, TimerDriver, TimerPlugin, TimerService, TIMER_KEY};
use cordis_wasm::{
    bind_event, Contract, TimerPort, TimerServicePort, WasmConfig, WasmHost, WasmPluginFactory,
    WasmResolver,
};
use serde_json::{json, Value};

// ---------- 宿主侧绑定（与 tests/services.rs / tests/events.rs 同一份口径） ----------

/// 宿主侧的 greeter trait（原生消费者的类型面）。
pub trait Greeter {
    /// 打一次招呼。
    fn greet(&self, name: String) -> Result<String, String>;
    /// 已经打过几次招呼。
    fn calls(&self) -> Result<u32, String>;
}

cordis_wasm::bind_service! {
    /// 宿主绑定表的一行：接口全名 ↔ 类型化代理 ↔ 原生 trait。
    pub GREETER_BINDING: "cordis:plugin-services/greeter@0.1.0" => GreeterProxy : Greeter {
        fn greet(name: String) -> Result<String, String>;
        fn calls() -> Result<u32, String>;
    }
}

bind_event!(pub PING_EVENT: "hello/ping" => "hello-ping": u32);
bind_event!(pub PONG_EVENT: "hello/pong" => "hello-pong": String);

/// 示例服务接口的全名（组件 import / export 里出现的那个）。
const GREETER: &str = "cordis:plugin-services/greeter@0.1.0";

/// `hello/ping` 的内核事件描述符（宿主载荷 u32）。
fn ping() -> Event<u32> {
    Event::new("hello/ping")
}

/// `hello/pong` 的内核事件描述符（宿主载荷 String）。
fn pong() -> Event<String> {
    Event::new("hello/pong")
}

// ---------- fixture（编译期定死目录，见本 crate 的 build.rs） ----------

const HELLO_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/hello/manifest.yaml"
));
const HELLO_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/hello/hello.wasm"
));

const FAIL_CONFIGURE_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/fail-configure/manifest.yaml"
));
const FAIL_CONFIGURE_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/fail-configure/fail_configure.wasm"
));

const PROVIDER_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/greeter-provider/manifest.yaml"
));
const PROVIDER_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/greeter-provider/greeter_provider.wasm"
));

const CONSUMER_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/greeter-consumer/manifest.yaml"
));
const CONSUMER_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/greeter-consumer/greeter_consumer.wasm"
));

const EVENT_GUEST_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/event-guest/manifest.yaml"
));
const EVENT_GUEST_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/event-guest/event_guest.wasm"
));

const EVENT_LISTENER_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/event-listener/manifest.yaml"
));
const EVENT_LISTENER_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/event-listener/event_listener.wasm"
));

const TIMER_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/timer-guest/manifest.yaml"
));
const TIMER_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/timer-guest/timer_guest.wasm"
));

const FAIL_GUEST_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/fail-guest/manifest.yaml"
));
const FAIL_GUEST_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/fail-guest/fail_guest.wasm"
));

/// `guest/early_dispose`：`configure` 登记清理、`start` 回 Err（激活失败回滚的夹具）。
const EARLY_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/early-dispose/manifest.yaml"
));
const EARLY_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/early-dispose/early_dispose.wasm"
));

// ---------- 小工具 ----------

/// 最小的单线程驱动（同 tests/services.rs / tests/events.rs 的写法）。
fn block_on<F: Future>(fut: F) -> F::Output {
    let waker: &Waker = Waker::noop();
    let mut cx = TaskContext::from_waker(waker);
    let mut fut = Box::pin(fut);
    for _ in 0..50_000 {
        if let Poll::Ready(value) = fut.as_mut().poll(&mut cx) {
            return value;
        }
    }
    panic!("block_on: the future did not settle within 50000 polls");
}

/// guest SDK 的 target 前缀（比对前剥掉；见模块文档「报文规范化」）。
const TARGETS: [&str; 9] = [
    "hello",
    "event-guest",
    "event-listener",
    "greeter-provider",
    "greeter-consumer",
    "timer-guest",
    "fail-guest",
    "fail-configure",
    "early-dispose",
];

/// 剥掉 guest SDK 拼在正文前的 `<target>: ` 前缀（原生 fixture 的正文本来就没有前缀）。
fn strip_target(message: &str) -> String {
    for target in TARGETS {
        if let Some(rest) = message.strip_prefix(target) {
            if let Some(rest) = rest.strip_prefix(": ") {
                return rest.to_owned();
            }
        }
    }
    message.to_owned()
}

/// 内存日志 sink（两边都用它收可观察轨迹）。
#[derive(Debug, Default)]
struct RecordingSink {
    records: RefCell<Vec<LogRecord>>,
}

impl RecordingSink {
    fn new() -> Rc<Self> {
        Rc::new(Self::default())
    }

    /// 全部正文（按记录顺序、已剥 target 前缀）。
    fn bodies(&self) -> Vec<String> {
        self.records
            .borrow()
            .iter()
            .map(|record| strip_target(&record.message))
            .collect()
    }

    /// 正文含任一 needle 的行（按记录顺序）。
    fn matching(&self, needles: &[&str]) -> Vec<String> {
        self.bodies()
            .into_iter()
            .filter(|body| needles.iter().any(|needle| body.contains(needle)))
            .collect()
    }

    /// 正文含 needle 的条数。
    fn count(&self, needle: &str) -> usize {
        self.matching(&[needle]).len()
    }
}

impl LogSink for RecordingSink {
    fn log(&self, record: &LogRecord) {
        self.records.borrow_mut().push(record.clone());
    }
}

/// 记录 exporter（W-14 的阈值走 exporter 扇出那条真路径）。
#[derive(Debug, Default)]
struct RecordingExporter {
    messages: RefCell<Vec<(String, String)>>,
}

impl RecordingExporter {
    fn new() -> Rc<Self> {
        Rc::new(Self::default())
    }

    fn messages(&self) -> Vec<(String, String)> {
        self.messages.borrow().clone()
    }
}

impl Exporter for RecordingExporter {
    fn export(&self, message: &Message) {
        self.messages
            .borrow_mut()
            .push((message.name.to_string(), message.content.clone()));
    }
}

// ---------- 原生 fixture ----------

/// 由闭包拼出的原生插件（`name` + `inject` + 一个 `apply` 体；`apply` 可以重跑 —— 重激活会再调）。
struct FnPlugin<F> {
    name: &'static str,
    inject: Inject,
    apply: F,
}

impl<F> FnPlugin<F>
where
    F: Fn(Context) -> LocalBoxFuture<'static, Result<(), CordisError>> + 'static,
{
    fn new(name: &'static str, apply: F) -> Self {
        Self {
            name,
            inject: Inject::none(),
            apply,
        }
    }

    fn with_inject(name: &'static str, inject: Inject, apply: F) -> Self {
        Self {
            name,
            inject,
            apply,
        }
    }
}

impl<F> Plugin for FnPlugin<F>
where
    F: Fn(Context) -> LocalBoxFuture<'static, Result<(), CordisError>> + 'static,
{
    type Config = Value;

    fn name(&self) -> &str {
        self.name
    }

    fn inject(&self) -> Inject {
        self.inject.clone()
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        (self.apply)(ctx)
    }
}

/// 装一个原生插件并驱动到收敛（失败也返回：调用方自己判状态）。
fn spawn_plugin<F>(root: &Context, plugin: FnPlugin<F>) -> Fiber
where
    F: Fn(Context) -> LocalBoxFuture<'static, Result<(), CordisError>> + 'static,
{
    let fiber = root
        .plugin(plugin, Value::Null)
        .expect("spawn the native plugin");
    let _ = block_on(fiber.await_settled());
    fiber
}

/// 装一个无依赖的原生插件（`apply` 闭包）。
fn spawn_native<F>(root: &Context, name: &'static str, apply: F) -> Fiber
where
    F: Fn(Context) -> LocalBoxFuture<'static, Result<(), CordisError>> + 'static,
{
    spawn_plugin(root, FnPlugin::new(name, apply))
}

/// 原生 fixture 的 greeter 服务对象（与 guest 的 greeter_provider 同一组可观察行为）。
#[derive(Debug, Default)]
struct NativeGreeter {
    calls: Cell<u32>,
}

impl NativeGreeter {
    fn greet(&self, name: &str) -> String {
        let next = self.calls.get() + 1;
        self.calls.set(next);
        format!("hello {name}")
    }

    fn calls(&self) -> u32 {
        self.calls.get()
    }
}

/// 原生 greeter 的服务名（与 guest 组件 export 的接口全名相同 —— 两边的可观察名字一致）。
const NATIVE_GREETER: ServiceKey<NativeGreeter> = ServiceKey::new(GREETER);

/// 原生 fixture 的 provider（提供 `NATIVE_GREETER`，并挂一条 ping 监听写 `greet #<n> <v>`）。
fn spawn_native_provider(root: &Context) -> Fiber {
    spawn_native(root, "native-provider", |ctx| {
        Box::pin(async move {
            let greeter = Rc::new(NativeGreeter::default());
            ctx.provide(NATIVE_GREETER, Rc::clone(&greeter))?;
            let logger = ctx.logger("native");
            let hook_logger = logger.clone();
            let served = Rc::clone(&greeter);
            ctx.on(
                ping(),
                Hook::plain(move |value: &u32| {
                    let count = served.calls() + 1;
                    let _ = served.greet(&format!("{value}"));
                    hook_logger.info(format!("greet #{count} {value}"));
                    Ok(())
                }),
            )?;
            logger.info("provide ok");
            Ok(())
        })
    })
}

/// 原生 fixture 的 consumer（声明依赖 `GREETER`，激活时 `get` 一次并调通）。
fn spawn_native_consumer(root: &Context) -> Fiber {
    spawn_plugin(
        root,
        FnPlugin::with_inject("native-consumer", Inject::of(&[GREETER]), |ctx| {
            Box::pin(async move {
                let greeter = ctx.get(&NATIVE_GREETER).ok_or_else(|| {
                    CordisError::new(
                        ErrorCode::Internal,
                        "native-consumer: the greeter dependency is missing in apply",
                    )
                })?;
                let logger = ctx.logger("native");
                let greeting = greeter.greet("guest");
                logger.info(format!("consumer greet={greeting}"));
                logger.info(format!("consumer calls={}", greeter.calls()));
                Ok(())
            })
        }),
    )
}

// ---------- guest 现场 ----------

/// 一次 guest 装配现场：根上下文（内存 sink）+ `WasmHost` + `TimerPlugin`（手控时钟）+
/// 契约（greeter 绑定 + 两行事件 + TimerPort）。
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
    /// 标准契约：greeter 绑定 + 两行示例事件 + TimerPort。
    fn new() -> Self {
        Self::build(true)
    }

    /// 空服务绑定表（W-12 的「宿主不认识的服务接口」场景；动态桥默认开）。
    fn without_service_bindings() -> Self {
        Self::build(false)
    }

    fn build(with_greeter_binding: bool) -> Self {
        let sink = RecordingSink::new();
        let root = Context::root();
        root.install_log_sink(sink.clone());
        let host = WasmHost::new(WasmConfig::default());

        let clock: Rc<ManualClock> = Rc::new(ManualClock::new());
        let driver: Rc<dyn TimerDriver> = clock.clone();
        let fiber = root
            .plugin(TimerPlugin::new(driver), Value::Null)
            .expect("install the timer plugin");
        block_on(fiber.await_settled()).expect("the timer plugin activates");
        let service = root.get(&TIMER_KEY).expect("the timer service is provided");
        let port = Rc::new(TimerServicePort::new(service.clone()));
        let port_dyn: Rc<dyn TimerPort> = port.clone();

        let mut builder = Contract::builder()
            .event(PING_EVENT)
            .event(PONG_EVENT)
            .timer(port_dyn);
        if with_greeter_binding {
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

    /// 把一份 fixture 放进 `MemoryFileStore` 并走 `WasmResolver::load`（加载前校验在这里发生）。
    fn load_fixture(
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

    /// 装一只 fixture 并等它收敛（失败也返回：调用方自己判状态）。
    fn spawn_raw(
        &self,
        dir: &str,
        manifest: &str,
        entry: &str,
        wasm: &[u8],
        config: Value,
    ) -> Fiber {
        let factory = self
            .load_fixture(dir, manifest, entry, wasm)
            .expect("the fixture resolves (pre-load validation passes)");
        let fiber = factory
            .spawn(&self.root, config)
            .expect("spawn the wasm plugin");
        let _ = block_on(fiber.await_settled());
        fiber
    }

    /// 装一只 fixture 并断言它收敛到 `Active`。
    fn spawn_active(
        &self,
        dir: &str,
        manifest: &str,
        entry: &str,
        wasm: &[u8],
        config: Value,
    ) -> Fiber {
        let fiber = self.spawn_raw(dir, manifest, entry, wasm, config);
        assert_eq!(
            fiber.state(),
            FiberState::Active,
            "{dir} must be active (error: {:?})",
            fiber.error()
        );
        fiber
    }

    fn spawn_provider(&self) -> Fiber {
        self.spawn_active(
            "greeter-provider",
            PROVIDER_MANIFEST,
            "greeter_provider.wasm",
            PROVIDER_WASM,
            Value::Null,
        )
    }

    fn spawn_consumer(&self, config: Value) -> Fiber {
        self.spawn_raw(
            "greeter-consumer",
            CONSUMER_MANIFEST,
            "greeter_consumer.wasm",
            CONSUMER_WASM,
            config,
        )
    }

    fn spawn_event_listener(&self, tag: &str) -> Fiber {
        self.spawn_active(
            "event-listener",
            EVENT_LISTENER_MANIFEST,
            "event_listener.wasm",
            EVENT_LISTENER_WASM,
            json!({ "tag": tag }),
        )
    }

    /// 装一只 `event_guest`：`tag` 进日志，`extra` 是额外配置。
    fn spawn_event_guest(&self, tag: &str, extra: Value) -> Fiber {
        let mut config = serde_json::Map::new();
        config.insert("tag".to_string(), Value::String(tag.to_owned()));
        if let Value::Object(extra) = extra {
            for (key, value) in extra {
                config.insert(key, value);
            }
        }
        self.spawn_active(
            "event-guest",
            EVENT_GUEST_MANIFEST,
            "event_guest.wasm",
            EVENT_GUEST_WASM,
            Value::Object(config),
        )
    }

    /// greeter 类型化代理的服务键（绑定表登记的接口）。
    fn greeter_key() -> ServiceKey<GreeterProxy> {
        ServiceKey::new(GREETER)
    }
}

/// 把 fiber 卸掉（`dispose` 是异步清理，要驱动）。
fn dispose(fiber: &Fiber) {
    block_on(fiber.dispose());
}

// ============================================================================
// W-01 生命周期：激活四阶段、重复激活重走一遍
// ============================================================================

/// W-01（**成对跑**）：原生 `apply` 一次 / 重激活重跑 `apply`；guest 的 `init` + `configure` +
/// `start` 折成「一次激活」、`stop` 由 effect 触发。两边的激活次数与状态序列逐条相等。
#[test]
fn w_m4_11_01_lifecycle_activation_and_reactivation_match_native() {
    // ---- 原生 fixture ----
    let root = Context::root();
    let native_sink = RecordingSink::new();
    root.install_log_sink(native_sink.clone());
    let native = spawn_native(&root, "native-lifecycle", |ctx| {
        Box::pin(async move {
            ctx.logger("native").info("activate");
            Ok(())
        })
    });
    let mut native_states = vec![native.state()];
    assert!(block_on(native.restart()).is_ok(), "native restart settles");
    native_states.push(native.state());
    block_on(native.dispose());
    native_states.push(native.state());

    // ---- guest 实现（hello：四阶段 + helloworld + 三条清理）----
    let harness = Harness::new();
    let guest = harness.spawn_active(
        "hello",
        HELLO_MANIFEST,
        "hello.wasm",
        HELLO_WASM,
        Value::Null,
    );
    let mut guest_states = vec![guest.state()];
    assert!(
        block_on(guest.restart()).is_ok(),
        "guest restart settles (re-instantiates the component)"
    );
    guest_states.push(guest.state());
    dispose(&guest);
    guest_states.push(guest.state());

    // 状态变化：两个方向都是 Active → Active → Disposed。
    assert_eq!(
        native_states, guest_states,
        "状态变化逐条相等（原生 vs guest）"
    );
    assert_eq!(
        native_states,
        vec![FiberState::Active, FiberState::Active, FiberState::Disposed]
    );

    // 激活次数：原生 `apply` 跑了两次；guest 的四阶段每组一次（init + configure + start 各 2 条）。
    let native_activations = native_sink.count("activate");
    assert_eq!(native_activations, 2, "原生 apply 一次 + 重激活重跑一次");

    let guest_phases = harness
        .sink
        .matching(&["phase init", "phase configure", "phase start"]);
    let guest_activations = guest_phases
        .iter()
        .filter(|line| line.as_str() == "phase start")
        .count();
    assert_eq!(
        guest_activations, native_activations,
        "重激活重走一遍（原生 apply 次数 == guest start 次数）"
    );
    assert_eq!(
        guest_phases,
        vec![
            "phase init".to_string(),
            "phase configure".to_string(),
            "phase start".to_string(),
            "phase init".to_string(),
            "phase configure".to_string(),
            "phase start".to_string(),
        ],
        "四阶段在 apply 里按 init → configure → start 各一次（重激活再走一遍）"
    );
    // 卸载期：每个实例 stop 一次（重激活卸旧实例 1 次 + 最终卸载 1 次）。
    assert_eq!(
        harness.sink.count("phase stop"),
        2,
        "每实例 stop 一次（重激活卸旧实例 1 次 + 最终卸载 1 次）"
    );
}

// ============================================================================
// W-02 依赖就绪：缺依赖 Pending，就绪后自动激活
// ============================================================================

/// W-02：消费方先装 → `Pending`；提供方就绪 → 自动 `Active` 并调通；提供方退役 → 收敛回 `Pending`；
/// 再提供 → 重激活（状态序列与消费方日志逐条相等）。
#[test]
fn w_m4_11_02_dependency_readiness_pending_then_active() {
    // ---- 原生 fixture ----
    let root = Context::root();
    let native_sink = RecordingSink::new();
    root.install_log_sink(native_sink.clone());
    let native_consumer = spawn_native_consumer(&root);
    let mut native_states = vec![native_consumer.state()];
    assert_eq!(native_consumer.state(), FiberState::Pending);
    let provider = spawn_native_provider(&root);
    let _ = block_on(native_consumer.await_settled());
    native_states.push(native_consumer.state());
    dispose(&provider);
    let _ = block_on(native_consumer.await_settled());
    native_states.push(native_consumer.state());
    let provider = spawn_native_provider(&root);
    let _ = block_on(native_consumer.await_settled());
    native_states.push(native_consumer.state());
    dispose(&native_consumer);
    dispose(&provider);

    // ---- guest 实现（greeter_consumer 的 inject 由组件 import 推导）----
    let harness = Harness::new();
    let guest_consumer = harness.spawn_consumer(Value::Null);
    let mut guest_states = vec![guest_consumer.state()];
    assert_eq!(guest_consumer.state(), FiberState::Pending);
    let provider = harness.spawn_provider();
    let _ = block_on(guest_consumer.await_settled());
    guest_states.push(guest_consumer.state());
    dispose(&provider);
    let _ = block_on(guest_consumer.await_settled());
    guest_states.push(guest_consumer.state());
    let provider = harness.spawn_provider();
    let _ = block_on(guest_consumer.await_settled());
    guest_states.push(guest_consumer.state());
    dispose(&guest_consumer);
    dispose(&provider);

    // 状态变化逐条相等：Pending → Active → Pending → Active。
    assert_eq!(
        native_states, guest_states,
        "状态变化逐条相等（原生 vs guest）"
    );
    assert_eq!(
        native_states,
        vec![
            FiberState::Pending,
            FiberState::Active,
            FiberState::Pending,
            FiberState::Active
        ]
    );

    // 消费方调到的返回值与计数：两边各两次、每次都是 `hello guest` / `calls=1`。
    let native_calls = native_sink.matching(&["consumer greet=", "consumer calls="]);
    let guest_calls = harness
        .sink
        .matching(&["consumer greet=", "consumer calls="]);
    assert_eq!(native_calls, guest_calls, "服务调用的返回值与计数相等");
    assert_eq!(
        guest_calls,
        vec![
            "consumer greet=hello guest".to_string(),
            "consumer calls=1".to_string(),
            "consumer greet=hello guest".to_string(),
            "consumer calls=1".to_string(),
        ],
        "等待期间不进 apply；就绪与重激活各调通一次"
    );
}

// ============================================================================
// W-03 激活失败 → Failed，错误可读
// ============================================================================

/// W-03：两边都落 `Failed`、`apply` 都回错误、码都是 `config.invalid`、消息都读得出插件名与原因。
#[test]
fn w_m4_11_03_activation_failure_error_semantics_match_native() {
    const REASON: &str = "config is never valid for fail-configure";

    // ---- 原生 fixture：apply 直接回 Err ----
    let root = Context::root();
    let native = spawn_native(&root, "fail-configure", |_ctx| {
        Box::pin(async move {
            Err(CordisError::new(
                ErrorCode::ConfigInvalid,
                format!("fail-configure: {REASON}"),
            ))
        })
    });

    // ---- guest 实现：configure 回 Err（宿主把它带到 apply 的 Err）----
    let harness = Harness::new();
    let guest = harness.spawn_raw(
        "fail-configure",
        FAIL_CONFIGURE_MANIFEST,
        "fail_configure.wasm",
        FAIL_CONFIGURE_WASM,
        Value::Null,
    );

    let native_error = native.error().expect("native fiber.error() is readable");
    let guest_error = guest.error().expect("guest fiber.error() is readable");

    assert_eq!(native.state(), FiberState::Failed);
    assert_eq!(guest.state(), FiberState::Failed, "guest 也落 Failed");
    assert_eq!(
        native_error.code.as_str(),
        "config.invalid",
        "原生 apply 回 Err 的码"
    );
    assert_eq!(
        guest_error.code.as_str(),
        native_error.code.as_str(),
        "错误码相等（错误语义）"
    );
    assert!(
        guest_error.message.contains("fail-configure")
            && native_error.message.contains("fail-configure"),
        "两边消息都带插件名：native={} / guest={}",
        native_error.message,
        guest_error.message
    );
    assert!(
        guest_error.message.contains(REASON) && native_error.message.contains(REASON),
        "两边消息都带原因句：native={} / guest={}",
        native_error.message,
        guest_error.message
    );

    // 失败是可观察的：await_settled 回 Err（两边一致）。
    let root2 = Context::root();
    let again = root2
        .plugin(
            FnPlugin::new("fail-configure", |_ctx| {
                Box::pin(async move { Err(CordisError::new(ErrorCode::ConfigInvalid, REASON)) })
            }),
            Value::Null,
        )
        .expect("spawn native failing plugin");
    assert!(
        block_on(again.await_settled()).is_err(),
        "原生失败插件的 await_settled 回 Err"
    );
    assert_eq!(again.state(), FiberState::Failed);

    dispose(&native);
    dispose(&guest);
}

// ============================================================================
// W-04 服务提供：注册成 effect；同 label 重复 provide 报错
// ============================================================================

/// W-04（**成对跑**）：提供方激活后服务可读；同 label 再 provide → `lifecycle.service_conflict`
/// （消息带服务名）；第一个提供方不受影响；退役后服务退表。
#[test]
fn w_m4_11_04_service_provide_and_duplicate_conflict() {
    // ---- 原生 fixture ----
    let root = Context::root();
    let native_sink = RecordingSink::new();
    root.install_log_sink(native_sink.clone());
    let first = spawn_native_provider(&root);
    let second = spawn_native_provider(&root);
    let native_first_state = first.state();
    let native_value = root
        .get(&NATIVE_GREETER)
        .map(|greeter| greeter.greet("host"));
    let native_provides = native_sink.count("provide ok");
    let native_duplicate_code = second.error().map(|error| error.code.as_str().to_owned());
    let native_duplicate_message = second.error().map(|error| error.message);
    dispose(&first);
    let native_after_retire = root.get(&NATIVE_GREETER).is_some();
    dispose(&second);

    // ---- guest 实现 ----
    let harness = Harness::new();
    let first = harness.spawn_provider();
    let second = harness.spawn_raw(
        "greeter-provider",
        PROVIDER_MANIFEST,
        "greeter_provider.wasm",
        PROVIDER_WASM,
        Value::Null,
    );
    let guest_first_state = first.state();
    let guest_value = harness
        .root
        .get(&Harness::greeter_key())
        .map(|proxy| Greeter::greet(&*proxy, "host".to_string()));
    let guest_duplicate_code = second.error().map(|error| error.code.as_str().to_owned());
    let guest_duplicate_message = second.error().map(|error| error.message);
    dispose(&first);
    let guest_after_retire = harness.root.get(&Harness::greeter_key()).is_some();
    dispose(&second);

    // 状态与错误语义：第一个 Active、第二个 Failed + `lifecycle.service_conflict`（消息带服务名）。
    assert_eq!(native_first_state, FiberState::Active);
    assert_eq!(guest_first_state, FiberState::Active);
    assert_eq!(
        native_duplicate_code.as_deref(),
        Some("lifecycle.service_conflict")
    );
    assert_eq!(
        guest_duplicate_code.as_deref(),
        Some("lifecycle.service_conflict")
    );
    assert_eq!(
        native_duplicate_code, guest_duplicate_code,
        "重复 provide 的错误码相等"
    );
    assert!(
        native_duplicate_message
            .as_deref()
            .is_some_and(|message| message.contains(GREETER)),
        "原生冲突消息带服务名：{native_duplicate_message:?}"
    );
    assert!(
        guest_duplicate_message
            .as_deref()
            .is_some_and(|message| message.contains(GREETER)),
        "guest 冲突消息带服务名：{guest_duplicate_message:?}"
    );
    // 第一个提供方不受影响（冲突不撞坏表）：服务可读、返回值一致。
    assert_eq!(native_value, Some("hello host".to_string()));
    assert_eq!(
        guest_value,
        Some(Ok("hello host".to_string())),
        "第一个提供方的服务不受冲突影响"
    );
    assert_eq!(native_provides, 1, "原生：第一次 provide 成功且只记一次");
    // 退役后的服务表状态相等（两边都读不到）。
    assert!(!native_after_retire, "原生：提供方退役后服务退表");
    assert!(!guest_after_retire, "guest：提供方退役后服务退表");
    assert_eq!(
        native_after_retire, guest_after_retire,
        "退役后的服务表状态相等"
    );
}

// ============================================================================
// W-05 服务消费：get 一次绑定；提供方退役触发依赖方收敛
// ============================================================================

/// W-05（**成对跑**）：消费方激活时取到服务并调通；提供方退役 → 依赖方收敛回 `Pending`、服务退表；
/// 重新提供 → 重激活再调通（两边的状态序列与消费方日志相等）。
#[test]
fn w_m4_11_05_service_consume_and_convergence() {
    // ---- 原生 fixture ----
    let root = Context::root();
    let native_sink = RecordingSink::new();
    root.install_log_sink(native_sink.clone());
    let provider = spawn_native_provider(&root);
    let native_consumer = spawn_native_consumer(&root);
    let mut native_states = vec![native_consumer.state()];
    let native_bound = root.get(&NATIVE_GREETER).is_some();
    dispose(&provider);
    let _ = block_on(native_consumer.await_settled());
    native_states.push(native_consumer.state());
    let native_after_retire = root.get(&NATIVE_GREETER).is_some();
    let provider = spawn_native_provider(&root);
    let _ = block_on(native_consumer.await_settled());
    native_states.push(native_consumer.state());
    dispose(&native_consumer);
    dispose(&provider);

    // ---- guest 实现 ----
    let harness = Harness::new();
    let provider = harness.spawn_provider();
    let guest_consumer = harness.spawn_consumer(Value::Null);
    let mut guest_states = vec![guest_consumer.state()];
    let guest_bound = harness.root.get(&Harness::greeter_key()).is_some();
    dispose(&provider);
    let _ = block_on(guest_consumer.await_settled());
    guest_states.push(guest_consumer.state());
    let guest_after_retire = harness.root.get(&Harness::greeter_key()).is_some();
    let provider = harness.spawn_provider();
    let _ = block_on(guest_consumer.await_settled());
    guest_states.push(guest_consumer.state());
    dispose(&guest_consumer);
    dispose(&provider);

    assert_eq!(
        native_states, guest_states,
        "状态变化逐条相等（原生 vs guest）"
    );
    assert_eq!(
        native_states,
        vec![FiberState::Active, FiberState::Pending, FiberState::Active],
        "提供方退役 → 依赖方收敛（Pending）；重新提供 → 重激活"
    );
    assert!(native_bound && guest_bound, "激活期 get 一次绑定拿到服务");
    assert!(
        !native_after_retire && !guest_after_retire,
        "提供方退役后两边都读不到服务（服务退表）"
    );
    let native_calls = native_sink.matching(&["consumer greet=", "consumer calls="]);
    let guest_calls = harness
        .sink
        .matching(&["consumer greet=", "consumer calls="]);
    assert_eq!(native_calls, guest_calls, "服务调用的返回值与计数相等");
    assert_eq!(
        guest_calls,
        vec![
            "consumer greet=hello guest".to_string(),
            "consumer calls=1".to_string(),
            "consumer greet=hello guest".to_string(),
            "consumer calls=1".to_string(),
        ],
        "重激活后重新绑定新提供方实例（计数从 0 起、一次调用后是 1）"
    );
}

// ============================================================================
// W-06 宿主事件 → 插件：同步派发、按注册序
// ============================================================================

/// W-06（**成对跑**）：注册序是「宿主监听者 1 → 插件 A → 宿主监听者 2 → 插件 B」，一次 `emit` 之后
/// 两边记录的顺序逐条相等，且 `emit` 返回时四条都跑完（同步）。
#[test]
fn w_m4_11_06_host_event_to_plugin_registration_order_matches_native() {
    // ---- 原生 fixture ----
    let root = Context::root();
    let native_sink = RecordingSink::new();
    root.install_log_sink(native_sink.clone());
    let host1 = root.logger("native");
    let _first = root
        .on(
            ping(),
            Hook::plain(move |value: &u32| {
                host1.info(format!("host-1 ping {value}"));
                Ok(())
            }),
        )
        .expect("register host listener 1");
    let _a = spawn_native(&root, "native-a", |ctx| {
        Box::pin(async move {
            let logger = ctx.logger("native");
            ctx.on(
                ping(),
                Hook::plain(move |value: &u32| {
                    logger.info(format!("ping {value} [A]"));
                    Ok(())
                }),
            )?;
            Ok(())
        })
    });
    let host2 = root.logger("native");
    let _second = root
        .on(
            ping(),
            Hook::plain(move |value: &u32| {
                host2.info(format!("host-2 ping {value}"));
                Ok(())
            }),
        )
        .expect("register host listener 2");
    let _b = spawn_native(&root, "native-b", |ctx| {
        Box::pin(async move {
            let logger = ctx.logger("native");
            ctx.on(
                ping(),
                Hook::plain(move |value: &u32| {
                    logger.info(format!("ping {value} [B]"));
                    Ok(())
                }),
            )?;
            Ok(())
        })
    });
    root.emit(&ping(), 7u32, EventScope::Unfiltered)
        .expect("emit hello/ping");
    let native_trace = native_sink.matching(&["ping"]);

    // ---- guest 实现 ----
    let harness = Harness::new();
    let host1 = harness.root.logger("native");
    let _first = harness
        .root
        .on(
            ping(),
            Hook::plain(move |value: &u32| {
                host1.info(format!("host-1 ping {value}"));
                Ok(())
            }),
        )
        .expect("register host listener 1");
    let _a = harness.spawn_event_listener("A");
    let host2 = harness.root.logger("native");
    let _second = harness
        .root
        .on(
            ping(),
            Hook::plain(move |value: &u32| {
                host2.info(format!("host-2 ping {value}"));
                Ok(())
            }),
        )
        .expect("register host listener 2");
    let _b = harness.spawn_event_listener("B");
    harness
        .root
        .emit(&ping(), 7u32, EventScope::Unfiltered)
        .expect("emit hello/ping");
    let guest_trace = harness.sink.matching(&["ping"]);

    assert_eq!(
        native_trace, guest_trace,
        "事件顺序与内容逐条相等（原生 vs guest）"
    );
    assert_eq!(
        guest_trace,
        vec![
            "host-1 ping 7".to_string(),
            "ping 7 [A]".to_string(),
            "host-2 ping 7".to_string(),
            "ping 7 [B]".to_string(),
        ],
        "同步派发、按注册序（宿主与 guest 不分先后组）"
    );
    // 同步：emit 返回之后记录已经在 sink 里（而不是被延后到下一轮）。
    assert_eq!(harness.sink.matching(&["ping 7"]).len(), 4);
}

// ============================================================================
// W-07 插件事件 → 宿主（形态替换：无协商、无过滤）
// ============================================================================

/// W-07（形态替换）：两边都把事件发到宿主总线、同步、plain 监听者收得到；差异按账本断言 ——
/// guest 只发 `Unfiltered`，且只支持 plain 监听（`bail` / `serial` 拿不到 guest 的返回协商）。
#[test]
fn w_m4_11_07_plugin_event_to_host_is_a_form_replacement() {
    // ---- 原生 fixture：apply 里发一条 hello/pong ----
    let root = Context::root();
    let native_sink = RecordingSink::new();
    root.install_log_sink(native_sink.clone());
    let host = root.logger("native");
    let _listener = root
        .on(
            pong(),
            Hook::plain(move |text: &String| {
                host.info(format!("host pong {text}"));
                Ok(())
            }),
        )
        .expect("register the host listener");
    let _plugin = spawn_native(&root, "native-emitter", |ctx| {
        Box::pin(async move {
            ctx.emit(&pong(), "native-pong".to_string(), EventScope::Unfiltered)
                .map_err(|error| {
                    CordisError::new(ErrorCode::Internal, format!("emit: {error:?}"))
                })?;
            Ok(())
        })
    });
    let native_trace = native_sink.matching(&["host pong"]);

    // ---- guest 实现：event_guest 在 start 里发一条 hello/pong ----
    let harness = Harness::new();
    let host = harness.root.logger("native");
    let _listener = harness
        .root
        .on(
            pong(),
            Hook::plain(move |text: &String| {
                host.info(format!("host pong {text}"));
                Ok(())
            }),
        )
        .expect("register the host listener");
    let _guest = harness.spawn_event_guest("A", json!({ "emit_on_start": "guest-pong" }));
    let guest_trace = harness.sink.matching(&["host pong"]);

    // 「同」的那一半：同步、plain 监听者都收到一次。
    assert_eq!(
        native_trace,
        vec!["host pong native-pong".to_string()],
        "原生 emit 到宿主监听者"
    );
    assert_eq!(
        guest_trace,
        vec!["host pong guest-pong".to_string()],
        "guest emit 到宿主监听者（同步：start 里发，激活返回时已收到）"
    );

    // 「形态替换」的差异：guest 的监听是 plain —— `bail` 的返回值协商看不到 guest。
    // 原生侧：注册一个 query 监听，`bail` 拿得到它的返回值；guest 侧：同一个 `bail` 返回 None。
    let native_root = Context::root();
    let _query = native_root
        .on(
            pong(),
            Hook::query(move |text: &String| Ok(Some(format!("native:{text}")))),
        )
        .expect("register the native query listener");
    let native_bail = native_root
        .bail(&pong(), "x".to_string(), EventScope::Unfiltered)
        .expect("native bail");
    assert_eq!(
        native_bail,
        Some("native:x".to_string()),
        "原生侧 query 监听参与 bail 的返回值协商"
    );
    let guest_bail: Option<String> = harness
        .root
        .bail(&pong(), "x".to_string(), EventScope::Unfiltered)
        .expect("guest bail");
    assert_eq!(
        guest_bail, None,
        "guest 的 hook 是 plain：bail 拿不到它的返回协商（W-07 的形态替换差异，不是 bug）"
    );
    // guest 只发 Unfiltered：它的 start 发出的事件对 plain 监听者一律可达（无过滤能力）。
    assert_eq!(
        harness.sink.count("host pong guest-pong"),
        1,
        "无过滤：宿主所有 plain 监听者各收一次"
    );
}

// ============================================================================
// W-08 重入（形态替换：原生嵌套执行 / guest FIFO 排队）
// ============================================================================

/// W-08（形态替换，U-M4-04：共享集不含嵌套断言）：原生是**嵌套执行** —— 内层事件在回调返回前
/// 就跑完；guest 同实例重入**排队（FIFO）**、最外层桥接返回前 drain。两条轨迹都断言到了。
#[test]
fn w_m4_11_08_same_instance_reentry_is_a_form_replacement() {
    // ---- 原生 fixture：ping 7 的回调里发 pong → pong 的回调里再发 ping 8（嵌套）----
    let root = Context::root();
    let native_sink = RecordingSink::new();
    root.install_log_sink(native_sink.clone());
    let ping_logger = root.logger("native");
    let root_in_ping = root.clone();
    let _ping_listener = root
        .on(
            ping(),
            Hook::plain(move |value: &u32| {
                let value = *value;
                ping_logger.info(format!("ping {value}"));
                root_in_ping
                    .emit(&pong(), format!("reply-{value}"), EventScope::Unfiltered)
                    .map_err(|error| {
                        CordisError::new(ErrorCode::Internal, format!("emit pong: {error:?}"))
                    })?;
                ping_logger.info(format!("done {value}"));
                Ok(())
            }),
        )
        .expect("register the native ping listener");
    let pong_logger = root.logger("native");
    let root_in_pong = root.clone();
    let _pong_listener = root
        .on(
            pong(),
            Hook::plain(move |text: &String| {
                pong_logger.info(format!("pong {text}"));
                if text == "reply-7" {
                    root_in_pong
                        .emit(&ping(), 8u32, EventScope::Unfiltered)
                        .map_err(|error| {
                            CordisError::new(ErrorCode::Internal, format!("emit ping: {error:?}"))
                        })?;
                }
                Ok(())
            }),
        )
        .expect("register the native pong listener");
    root.emit(&ping(), 7u32, EventScope::Unfiltered)
        .expect("emit hello/ping 7");
    let native_trace = native_sink.matching(&["ping", "pong", "done"]);

    // ---- guest 实现：guest A 收到 ping 7 就回发 pong（reply-7）→ 宿主 pong 监听者再发 ping 8 ----
    let harness = Harness::new();
    let host_logger = harness.root.logger("native");
    let root_in_pong = harness.root.clone();
    let _pong_listener = harness
        .root
        .on(
            pong(),
            Hook::plain(move |text: &String| {
                host_logger.info(format!("pong {text}"));
                if text == "reply-7" {
                    root_in_pong
                        .emit(&ping(), 8u32, EventScope::Unfiltered)
                        .map_err(|error| {
                            CordisError::new(ErrorCode::Internal, format!("emit ping: {error:?}"))
                        })?;
                }
                Ok(())
            }),
        )
        .expect("register the host pong listener");
    let _guest = harness.spawn_event_guest("A", json!({ "reply": true }));
    harness
        .root
        .emit(&ping(), 7u32, EventScope::Unfiltered)
        .expect("emit hello/ping 7");
    let guest_trace = harness.sink.matching(&["ping", "pong", "replied"]);

    // 原生：内层（pong → ping 8）在 ping 7 的回调返回前跑完 → `done 7` 在最后。
    assert_eq!(
        native_trace,
        vec![
            "ping 7".to_string(),
            "pong reply-7".to_string(),
            "ping 8".to_string(),
            "pong reply-8".to_string(),
            "done 8".to_string(),
            "done 7".to_string(),
        ],
        "原生：嵌套执行（内层 ping 8 在 ping 7 的回调返回前就跑完，外层回调最后才补 done）"
    );
    // guest：ping 7 的 on-event 跑完才轮到排队里的 ping 8（FIFO、最外层返回前 drain）。
    assert_eq!(
        guest_trace,
        vec![
            "ping 7 [A]".to_string(),
            "pong reply-7".to_string(),
            "replied 7 [A]".to_string(),
            "ping 8 [A]".to_string(),
            "pong reply-8".to_string(),
            "replied 8 [A]".to_string(),
        ],
        "guest：同实例重入排队（FIFO）+ 最外层桥接返回前 drain"
    );
    // 差异：同一条事件链上「谁先跑」不同 —— 按账本登记为形态替换（U-M4-04 的默认：共享集不含嵌套断言）。
    let native_nested_first = native_trace
        .iter()
        .position(|line| line == "ping 8")
        .zip(native_trace.iter().position(|line| line == "done 7"))
        .is_some_and(|(nested, outer_done)| nested < outer_done);
    let guest_reentry_after_outer = guest_trace
        .iter()
        .position(|line| line == "replied 7 [A]")
        .zip(guest_trace.iter().position(|line| line == "ping 8 [A]"))
        .is_some_and(|(outer_done, nested)| outer_done < nested);
    assert!(
        native_nested_first,
        "原生：重入的 ping 8 在外层回调收尾（done 7）之前就跑完（嵌套执行）"
    );
    assert!(
        guest_reentry_after_outer,
        "guest：重入的 ping 8 排在外层回调收尾（replied 7）之后（排队 FIFO）"
    );
    assert!(
        native_nested_first && guest_reentry_after_outer,
        "两条实现的顺序差异就是 W-08 登记的形态替换（不默默跳过）"
    );
}

// ============================================================================
// W-09 事件载荷类型（形态替换：新增事件要重编宿主）
// ============================================================================

/// W-09（形态替换）：原生载荷可以是任意 Rust 类型、事件在运行期随时注册；guest 是 WIT 变体 +
/// **编译期事件表**，表外事件在加载前就被拒。
#[test]
fn w_m4_11_09_event_payload_types_are_a_form_replacement() {
    /// 原生侧的自定义载荷（Rust 类型，没有表）。
    #[derive(Clone, Debug)]
    struct Ping {
        who: String,
    }

    // ---- 原生 fixture：运行期随便造一个事件名 + 自定义结构体载荷 ----
    let root = Context::root();
    let native_sink = RecordingSink::new();
    root.install_log_sink(native_sink.clone());
    let logger = root.logger("native");
    let _listener = root
        .on(
            Event::<Ping>::new("hello/never-heard-of-it"),
            Hook::plain(move |payload: &Ping| {
                logger.info(format!("payload who={}", payload.who));
                Ok(())
            }),
        )
        .expect("register an arbitrary native event");
    root.emit(
        &Event::<Ping>::new("hello/never-heard-of-it"),
        Ping {
            who: "native".to_string(),
        },
        EventScope::Unfiltered,
    )
    .expect("emit the arbitrary native event");
    let native_trace = native_sink.matching(&["payload"]);
    assert_eq!(
        native_trace,
        vec!["payload who=native".to_string()],
        "原生：任意 Rust 类型载荷、运行期新事件，不需要任何表"
    );

    // ---- guest 实现：WIT 变体（u32 ↔ hello-ping）经事件表编解码 ----
    let harness = Harness::new();
    let _listener = harness.spawn_event_listener("A");
    harness
        .root
        .emit(&ping(), 7u32, EventScope::Unfiltered)
        .expect("emit hello/ping");
    assert_eq!(
        harness.sink.matching(&["ping 7"]),
        vec!["ping 7 [A]".to_string()],
        "guest：事件表里的 u32 ↔ hello-ping 变体编解码后投进 guest"
    );

    // 差异（形态替换的落点）：表外事件在加载前就被拒 —— 新增事件要改宿主事件表并重编宿主。
    let manifest = EVENT_GUEST_MANIFEST.replace("hello/ping", "hello/unknown");
    let error = harness
        .load_fixture(
            "event-guest",
            &manifest,
            "event_guest.wasm",
            EVENT_GUEST_WASM,
        )
        .expect_err("an event outside the host event table is rejected before load");
    assert_eq!(
        error.code.as_str(),
        "wasm.interface_missing",
        "表外事件拒成 wasm.interface_missing：{}",
        error.message
    );
    assert!(
        error.message.contains("hello/unknown") && error.message.contains("host event table"),
        "消息指出事件名与宿主事件表：{}",
        error.message
    );
}

// ============================================================================
// W-10 清理：登记即 effect、逆注册序、各一次
// ============================================================================

/// W-10（**成对跑**）：三条清理按**逆注册序** c → b → a 各一次；再卸不重复；fiber 名下 effect 清零。
#[test]
fn w_m4_11_10_cleanup_order_lifo_each_once_matches_native() {
    // ---- 原生 fixture：apply 里登记 a / b / c 三条 effect ----
    let root = Context::root();
    let native_sink = RecordingSink::new();
    root.install_log_sink(native_sink.clone());
    let native = spawn_native(&root, "native-cleanup", |ctx| {
        Box::pin(async move {
            let logger = ctx.logger("native");
            for tag in ["a", "b", "c"] {
                let logger = logger.clone();
                ctx.effect(&format!("native/{tag}"), move |_scope| {
                    let logger = logger.clone();
                    Ok(Disposer::from_fn(move || {
                        logger.info(format!("cleanup {tag}"));
                    }))
                })?;
            }
            logger.info("phase start");
            Ok(())
        })
    });
    dispose(&native);
    let native_trace = native_sink.matching(&["cleanup"]);
    let native_effects_after = native.effects().len();
    dispose(&native);
    let native_after_second = native_sink.count("cleanup");

    // ---- guest 实现（hello 的 a / b / c 三条清理）----
    let harness = Harness::new();
    let guest = harness.spawn_active(
        "hello",
        HELLO_MANIFEST,
        "hello.wasm",
        HELLO_WASM,
        Value::Null,
    );
    dispose(&guest);
    let guest_trace = harness.sink.matching(&["cleanup"]);
    let guest_effects_after = guest.effects().len();
    dispose(&guest);
    let guest_after_second = harness.sink.count("cleanup");

    assert_eq!(
        native_trace, guest_trace,
        "清理顺序与次数逐条相等（原生 vs guest）"
    );
    assert_eq!(
        guest_trace,
        vec![
            "cleanup c".to_string(),
            "cleanup b".to_string(),
            "cleanup a".to_string(),
        ],
        "逆注册序（LIFO）各一次"
    );
    assert_eq!(
        native_effects_after, 0,
        "原生：卸载后 fiber 名下 effect 清零"
    );
    assert_eq!(
        guest_effects_after, 0,
        "guest：卸载后 fiber 名下 effect 清零"
    );
    assert_eq!(native_after_second, 3, "再卸一次不重复跑");
    assert_eq!(guest_after_second, 3, "再卸一次不重复跑");
}

// ============================================================================
// W-11 失败隔离：一个插件失败不波及别的；失败实例的资源按归属清
// ============================================================================

/// W-11（**成对跑**）：健康插件（服务 + 事件 + 清理）照常；失败插件的清理按归属**回滚一次**；
/// 失败之后宿主还能再装 / 再卸。
#[test]
fn w_m4_11_11_failure_isolation_matches_native() {
    // ---- 原生 fixture ----
    let root = Context::root();
    let native_sink = RecordingSink::new();
    root.install_log_sink(native_sink.clone());
    let healthy = spawn_native_provider(&root);
    let failing = spawn_native(&root, "native-fail", |ctx| {
        Box::pin(async move {
            let logger = ctx.logger("native");
            let cleanup_logger = logger.clone();
            ctx.effect("native-fail/cleanup", move |_scope| {
                let logger = cleanup_logger.clone();
                Ok(Disposer::from_fn(move || {
                    logger.info("failed cleanup ran");
                }))
            })?;
            Err(CordisError::new(
                ErrorCode::WasmTrap,
                "native plugin failed on purpose",
            ))
        })
    });
    let native_failed_state = failing.state();
    let native_failed_code = failing.error().map(|error| error.code.as_str().to_owned());
    let native_cleanup_count = native_sink.count("failed cleanup ran");
    let native_greet_still_works = root
        .get(&NATIVE_GREETER)
        .map(|greeter| greeter.greet("still"));
    root.emit(&ping(), 7u32, EventScope::Unfiltered)
        .expect("emit hello/ping after the failure");
    let native_event_after_failure = native_sink.matching(&["greet #"]);
    let failed_effects_after = failing.effects().len();
    // 宿主还能再装一个、再卸一次。
    let another = spawn_native(&root, "native-another", |ctx| {
        Box::pin(async move {
            ctx.logger("native").info("another activate");
            Ok(())
        })
    });
    let native_another_state = another.state();
    dispose(&another);
    dispose(&failing);
    dispose(&healthy);

    // ---- guest 实现：健康 = fail-guest（健康模式）+ greeter-provider；失败 = early-dispose（start 回 Err）----
    let harness = Harness::new();
    let health_provider = harness.spawn_provider();
    let health_guest = harness.spawn_active(
        "fail-guest",
        FAIL_GUEST_MANIFEST,
        "fail_guest.wasm",
        FAIL_GUEST_WASM,
        Value::Null,
    );
    let failing_guest = harness.spawn_raw(
        "early-dispose",
        EARLY_MANIFEST,
        "early_dispose.wasm",
        EARLY_WASM,
        json!({ "fail": true }),
    );
    let guest_failed_state = failing_guest.state();
    let guest_failed_code = failing_guest
        .error()
        .map(|error| error.code.as_str().to_owned());
    let guest_cleanup_count = harness.sink.count("cleanup early/configure");
    let guest_greet_still_works = harness
        .root
        .get(&Harness::greeter_key())
        .map(|proxy| Greeter::greet(&*proxy, "still".to_string()));
    harness
        .root
        .emit(&ping(), 7u32, EventScope::Unfiltered)
        .expect("emit hello/ping after the failure");
    let guest_event_after_failure = harness.sink.matching(&["event hello/ping"]);
    let guest_failed_effects_after = failing_guest.effects().len();
    let another = harness.spawn_active(
        "fail-guest",
        FAIL_GUEST_MANIFEST,
        "fail_guest.wasm",
        FAIL_GUEST_WASM,
        Value::Null,
    );
    let guest_another_state = another.state();
    dispose(&another);
    dispose(&failing_guest);
    dispose(&health_guest);
    dispose(&health_provider);

    // 失败语义：两边都落到 Failed（码按同一条口径：wasm.trap）。
    assert_eq!(native_failed_state, FiberState::Failed);
    assert_eq!(guest_failed_state, FiberState::Failed);
    assert_eq!(native_failed_code.as_deref(), Some("wasm.trap"));
    assert_eq!(
        native_failed_code, guest_failed_code,
        "失败码相等（错误语义）"
    );
    assert_eq!(
        failed_effects_after, 0,
        "原生：失败实例的 effect 回滚清干净"
    );
    assert_eq!(
        guest_failed_effects_after, 0,
        "guest：失败实例的 effect 回滚清干净"
    );

    // 失败不波及健康插件：服务调用与事件照常。
    assert_eq!(native_greet_still_works, Some("hello still".to_string()));
    assert_eq!(
        guest_greet_still_works,
        Some(Ok("hello still".to_string())),
        "健康插件的服务照常"
    );
    assert!(
        !native_event_after_failure.is_empty(),
        "原生：健康插件的 ping 监听照常（{native_event_after_failure:?}）"
    );
    assert_eq!(
        guest_event_after_failure,
        vec!["event hello/ping 7".to_string()],
        "guest：健康插件的 ping 监听照常"
    );
    // 宿主还能再装一个插件（两边都 Active）。
    assert_eq!(native_another_state, FiberState::Active);
    assert_eq!(guest_another_state, FiberState::Active);

    // 失败实例的资源按归属清：失败插件登记的清理**回滚时跑了一次**（两边各一次）。
    assert_eq!(
        native_cleanup_count, 1,
        "原生：失败实例的清理按归属回滚一次"
    );
    assert_eq!(
        guest_cleanup_count, 1,
        "guest：失败实例的清理按归属回滚一次（健康插件的清理还没跑）"
    );
}

// ============================================================================
// W-12 宿主认识的服务接口才能给原生消费者用（形态替换）
// ============================================================================

/// W-12（形态替换）：原生任意 Rust 类型即可（不需要表）；guest 的原生消费者只认宿主绑定表里的
/// 接口 —— 表外的接口能装（动态桥），但原生拿不到类型化句柄（要加接口就得重编宿主）。
#[test]
fn w_m4_11_12_typed_service_needs_the_host_table() {
    // ---- 原生 fixture：不放任何表，直接 provide + get 类型化对象 ----
    let root = Context::root();
    let _provider = spawn_native_provider(&root);
    let native_value = root
        .get(&NATIVE_GREETER)
        .map(|greeter| greeter.greet("native"));
    assert_eq!(
        native_value,
        Some("hello native".to_string()),
        "原生：任意 Rust 类型直接 provide / get（没有宿主绑定表）"
    );

    // ---- guest 实现：绑定表里没有 greeter → 动态桥能装，但原生拿不到类型化句柄 ----
    let harness = Harness::without_service_bindings();
    assert!(
        harness.contract.service_binding(GREETER).is_none(),
        "宿主绑定表里没有 greeter（W-12 的形态替换落点）"
    );
    let provider = harness.spawn_provider();
    assert_eq!(
        provider.state(),
        FiberState::Active,
        "表外的服务接口走动态桥装上"
    );
    assert!(
        harness.root.get(&Harness::greeter_key()).is_none(),
        "原生消费者拿不到类型化代理（接口不在宿主绑定表）"
    );
    let named = harness
        .root
        .service(GREETER)
        .expect("动态桥在服务表里登记了接口全名");
    assert!(
        named.downcast_ref::<GreeterProxy>().is_none(),
        "服务表里是动态句柄（WasmService），不是原生绑定的类型化代理"
    );
    // 要加一个给原生消费者用的服务接口 → 宿主绑定表要加一行并重编宿主。
    assert!(
        harness.contract.service_binding(GREETER).is_none(),
        "绑定表没有这一行"
    );
    dispose(&provider);

    // 同一条接口在绑定表里（标准契约）时原生消费者才拿得到 —— 正面对照。
    let bound = Harness::new();
    let provider = bound.spawn_provider();
    let proxy = bound.root.get(&Harness::greeter_key());
    assert_eq!(
        proxy.map(|proxy| Greeter::greet(&*proxy, "host".to_string())),
        Some(Ok("hello host".to_string())),
        "绑定表里有的接口：原生消费者用 ctx.get 拿到类型化代理"
    );
    dispose(&provider);
}

// ============================================================================
// W-13 定时器：挂当前 ctx 的 effect；取消幂等
// ============================================================================

/// W-13：同一个手控时钟：`after(100)` 到点触发一次、连续取消两次的 `after(50)` 不再触发、
/// `every(200)` 每 200ms 一次；卸载后两边都挂着 0 条。
#[test]
fn w_m4_11_13_timers_attach_to_ctx_and_cancel_is_idempotent() {
    // ---- 原生 fixture：apply 里用注入的 TimerService 排同样的四条 ----
    let clock: Rc<ManualClock> = Rc::new(ManualClock::new());
    let root = Context::root();
    let native_sink = RecordingSink::new();
    root.install_log_sink(native_sink.clone());
    let driver: Rc<dyn TimerDriver> = clock.clone();
    let timer_fiber = root
        .plugin(TimerPlugin::new(driver), Value::Null)
        .expect("install the timer plugin");
    block_on(timer_fiber.await_settled()).expect("the timer plugin activates");
    let service = root.get(&TIMER_KEY).expect("the timer service is provided");
    let service_in = service.clone();
    let native = spawn_native(&root, "native-timer", move |ctx| {
        let service = service_in.clone();
        Box::pin(async move {
            let logger = ctx.logger("native");
            let fired = logger.clone();
            let _ = service.timeout(&ctx, move || fired.info("timer fired after100"), 100)?;
            let cancelled_logger = logger.clone();
            let cancelled = service.timeout(
                &ctx,
                move || cancelled_logger.info("cancelled timer fired"),
                50,
            )?;
            cancelled.dispose();
            cancelled.dispose();
            let tick_logger = logger.clone();
            let _ = service.interval_callback(&ctx, move || tick_logger.info("timer tick"), 200)?;
            let long_logger = logger.clone();
            let _ = service.timeout(&ctx, move || long_logger.info("long timer fired"), 10_000)?;
            logger.info("phase start");
            Ok(())
        })
    });
    let native_pending_after_activate = clock.pending();
    clock.advance(100);
    clock.advance(100);
    clock.advance(200);
    let native_trace = native_sink.matching(&["timer fired", "timer tick", "cancelled"]);
    dispose(&native);
    let native_pending_after_unload = clock.pending();
    let native_ledger_after_unload = service.ledger().pending;
    clock.advance(20_000);

    // ---- guest 实现（timer_guest：同样的四条调度）----
    let harness = Harness::new();
    let guest = harness.spawn_active(
        "timer-guest",
        TIMER_MANIFEST,
        "timer_guest.wasm",
        TIMER_WASM,
        Value::Null,
    );
    let guest_pending_after_activate = harness.clock.pending();
    harness.clock.advance(100);
    harness.clock.advance(100);
    harness.clock.advance(200);
    let guest_trace = harness
        .sink
        .matching(&["timer fired", "timer tick", "cancelled"]);
    dispose(&guest);
    let guest_pending_after_unload = harness.clock.pending();
    let guest_ledger_after_unload = harness.service.ledger().pending;
    let guest_port_after_unload = harness.port.pending();
    harness.clock.advance(20_000);

    assert_eq!(
        native_trace, guest_trace,
        "到点触发的记录逐条相等（原生 vs guest）"
    );
    assert_eq!(
        guest_trace,
        vec![
            "timer fired after100".to_string(),
            "timer tick".to_string(),
            "timer tick".to_string(),
        ],
        "after(100) 到点一次、every(200) 每 200ms 一次、取消过的 after(50) 不触发"
    );
    assert_eq!(
        native_pending_after_activate, guest_pending_after_activate,
        "激活后挂着的调度数相等（100 + 200 周期 + 10_000；被取消那条不在）"
    );
    assert_eq!(guest_pending_after_activate, 3);
    assert_eq!(native_pending_after_unload, 0, "原生：卸载后挂着的调度归零");
    assert_eq!(guest_pending_after_unload, 0, "guest：卸载后挂着的调度归零");
    assert_eq!(native_ledger_after_unload, 0);
    assert_eq!(guest_ledger_after_unload, 0);
    assert_eq!(guest_port_after_unload, 0);
    assert_eq!(
        native_sink.matching(&["cancelled"]),
        Vec::<String>::new(),
        "取消幂等：原生被取消的 after(50) 到点不触发"
    );
    assert_eq!(
        harness.sink.matching(&["cancelled"]),
        Vec::<String>::new(),
        "取消幂等：guest 被取消的 after(50) 到点不触发"
    );
}

// ============================================================================
// W-14 日志：走同一个门面与阈值
// ============================================================================

/// W-14：两边都走内核 Logger 门面；默认阈值下 exporter 各收到一次 `helloworld`，级别抬到 `warn`
/// 之后都收不到（阈值是同一条路）。
#[test]
fn w_m4_11_14_logging_goes_through_the_same_logger_facade() {
    // ---- 原生 fixture ----
    let root = Context::root();
    let native_sink = RecordingSink::new();
    root.install_log_sink(native_sink.clone());
    let native_exporter = RecordingExporter::new();
    root.logger_service()
        .exporter(&root, native_exporter.clone())
        .expect("register the native recording exporter");
    let _native = spawn_native(&root, "native-log", |ctx| {
        Box::pin(async move {
            ctx.logger("native").info("helloworld");
            Ok(())
        })
    });
    let native_records = native_sink.matching(&["helloworld"]);
    let native_exported = native_exporter
        .messages()
        .iter()
        .filter(|(_, content)| content.contains("helloworld"))
        .count();

    // ---- guest 实现（hello 的 helloworld 走宿主 Logger）----
    let harness = Harness::new();
    let guest_exporter = RecordingExporter::new();
    harness
        .root
        .logger_service()
        .exporter(&harness.root, guest_exporter.clone())
        .expect("register the guest recording exporter");
    let _guest = harness.spawn_active(
        "hello",
        HELLO_MANIFEST,
        "hello.wasm",
        HELLO_WASM,
        Value::Null,
    );
    let guest_records = harness.sink.matching(&["helloworld"]);
    let guest_exported = guest_exporter
        .messages()
        .iter()
        .filter(|(_, content)| content.contains("helloworld"))
        .count();

    assert_eq!(
        native_records,
        vec!["helloworld".to_string()],
        "原生：走 Logger 门面到 sink（一次）"
    );
    assert_eq!(
        guest_records,
        vec!["helloworld".to_string()],
        "guest：helloworld 也走同一个门面到 sink（一次）"
    );
    assert_eq!(
        native_exported, guest_exported,
        "默认阈值下两边都被 exporter 收到（一次）"
    );
    assert_eq!(guest_exported, 1, "默认阈值：exporter 收到一次 helloworld");
    // label 的差别是账本里登记的 Wasm 落法（`ctx.logger("wasm")`）：guest 的门面名是 wasm:hello。
    let guest_label = guest_exporter
        .messages()
        .iter()
        .find(|(_, content)| content.contains("helloworld"))
        .map(|(name, _)| name.clone());
    assert_eq!(
        guest_label.as_deref(),
        Some("wasm:hello"),
        "guest 的门面名是 wasm:<插件名>（W-14 的 Wasm 落法）"
    );

    // 阈值：抬到 Warn 之后，两边都收不到 info 级的 helloworld。
    let quiet_native_root = Context::root();
    let quiet_native_exporter = RecordingExporter::new();
    quiet_native_root
        .logger_service()
        .exporter(&quiet_native_root, quiet_native_exporter.clone())
        .expect("register a quiet exporter");
    quiet_native_root.logger_service().set_level(LogLevel::Warn);
    let _quiet_native = spawn_native(&quiet_native_root, "native-log", |ctx| {
        Box::pin(async move {
            ctx.logger("native").info("helloworld");
            Ok(())
        })
    });
    let quiet_guest = Harness::new();
    let quiet_guest_exporter = RecordingExporter::new();
    quiet_guest
        .root
        .logger_service()
        .exporter(&quiet_guest.root, quiet_guest_exporter.clone())
        .expect("register a quiet exporter");
    quiet_guest.root.logger_service().set_level(LogLevel::Warn);
    let _quiet_guest_plugin = quiet_guest.spawn_active(
        "hello",
        HELLO_MANIFEST,
        "hello.wasm",
        HELLO_WASM,
        Value::Null,
    );
    assert_eq!(
        quiet_native_exporter
            .messages()
            .iter()
            .filter(|(_, content)| content.contains("helloworld"))
            .count(),
        quiet_guest_exporter
            .messages()
            .iter()
            .filter(|(_, content)| content.contains("helloworld"))
            .count(),
        "抬到 Warn 之后两边的阈值行为相等"
    );
    assert!(
        !quiet_guest_exporter
            .messages()
            .iter()
            .any(|(_, content)| content.contains("helloworld")),
        "guest 的 info 级记录被门面阈值拦下（与原生同一条路）"
    );
}
