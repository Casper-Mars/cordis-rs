//! M4 / T6 的动态服务桥用例（§1.3.3 / §6.4 / §7.5 / §8.2 第二条路径 / §8.8 的异常行；W-M4-13 与
//! W-15 / W-16 / W-17 的具名用例）。
//!
//! | 用例 | 判定（AC / W 行） | 判据 |
//! | --- | --- | --- |
//! | `w_m4_13_dynamic_bridge_connects_plugin_defined_interface_without_host_binding` | AC1（W-M4-13 / W-15） | A（`dyn-definition`）定义接口包、B（`dyn-provider`）实现、C（`dyn-consumer`）消费，宿主绑定表**空**；B `Active`、C `Active` 且调通；返回值（`bump(1)=1` / `bump(2)=3` / `calls()=2`）与调用计数（提供方日志 `bump #1` / `#2`、`calls -> 2`）有断言；内核服务名 = 接口全名；同名再 provide 撞 `lifecycle.service_conflict` |
//! | `w_m4_13_dynamic_service_dependencies_converge_on_provider_unload` | AC1（W-15 的依赖面） | C 先装 → `Pending`（注入名 = 接口全名）；B 就绪 → C 自动激活并调通；卸掉 B → C 收敛回 `Pending`、服务退表；重搭 B → C 重激活（新实例计数归零） |
//! | `w_m4_13_dynamic_interface_type_mismatch_is_wasm_interface_mismatch_and_old_instances_stay` | AC2（W-15） | 拿改过签名的接口包编出的 C′ 对上一个没改的 B → 激活失败 `wasm.interface_mismatch`（消息给接口全名与两边类型摘要：`u64` vs `u32`）；旧实例（B 与 C）仍 `Active`、B 没被多打一次 |
//! | `w_m4_13_changed_provider_signature_breaks_the_unmodified_consumer` | AC2（W-15） | 换一个改了签名的 B′（`bump(u64)`）→ 原消费方 C（`bump(u32)`）装不上、`wasm.interface_mismatch`、两边类型摘要进消息；B′ 自己仍 `Active` |
//! | `w_m4_13_dynamic_provider_trap_becomes_err_and_provider_fails_in_the_ledger` | AC4 | B 配 `{"trap": true}` 在 `bump` 里 trap → C 那次调用拿到 `err`（消息带 `dyn-provider` 与 `wasm.trap`）、B 的实例账本落 `Failed`（`traps == 1`）、C 仍 `Active`、第二次调用仍是 `err`（消息带 `failed earlier`、不再 trap，不级联） |
//! | `w_m4_13_dynamic_services_off_falls_back_to_host_knows_all_service_interfaces` | AC5 | `WasmConfig.dynamic_services` 默认开；关掉后同一插件装不上：C 在加载前 `wasm.interface_missing`（消息含接口全名与 `dynamic_services`）、B 在激活期登记服务时 `wasm.interface_missing` |
//! | `w_m4_13_dynamic_bridge_carries_composite_values` | 评审 minor 6（W-15） | 复合 `Val` 过动态桥：record（`point`，入参与返回）/ list（`list<point>`）/ option（`option<string>`）/ variant（`mark`）/ tuple（`tuple<u32, string>`）——返回值与提供方入参日志都有断言 |
//! | `w_m4_13_dynamic_handle_wrong_val_shape_is_err_without_failing_provider` | 评审 minor 1（AC2 边界） | 宿主传错 `Val` 形状（`bump` 的参数给 string）→ 进 guest 之前被校掉、这次调用 `Err`、提供方账本仍 `Active` 且 `traps == 0`、不打故障日志、之后正确的 `bump(2)` 照常调通 |
//! | `w_m4_13_dynamic_import_provided_by_a_non_handle_value_is_mismatch` | AC2 边界 | 动态接口名下的值不是 `WasmService` 句柄（`provide_named` 塞 `u32`）→ 激活期反向 downcast 失败 `wasm.interface_mismatch` |
//! | `w_16_dynamic_service_interface_violations_are_unsupported_before_load` | AC3（W-16） | 含 `resource` / 函数返回不是 `result<_, string>` 的动态服务接口在**加载前** `wasm.interface_unsupported`（消息含接口全名与触发点；不实例化） |
//! | `w_17_synchronous_callback_chain_a_b_a_returns_err_and_does_not_cascade` | AC3（W-17） | 宿主调 A（`dyn-alpha`）的 `ping` → 动态桥进 B（`dyn-provider`）的 `bump` → B 的日志回调里同步再调 A 的 `ping`（A→B→A）→ 内层拿到 `err`（消息带 `reentrant` 与 `dyn-alpha`）、不级联（A / B 仍 `Active`、账本 `traps == 0`）、外层照常返回、再调一次照常成功 |
//!
//! 被测的是真组件：`guest/dyn_definition`（定义包 A）、`guest/dyn_provider`（实现包 B）、
//! `guest/dyn_consumer`（消费包 C）、`guest/dyn_provider_alt` / `guest/dyn_consumer_alt`（改了签名的
//! 类型比对对照）、`guest/dyn_alpha`（W-17 的 A），fixture 在 `crates/cordis-wasm/tests/fixtures/`
//! （`scripts/build-guest-fixtures.sh` 重生成）。W-16 的两条用 WAT 文本组件（`Component::new` 在
//! `wat` feature 下直接吃文本，不碰文件系统）。

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::{Context, CordisError, ErrorCode, Fiber, FiberState, LogRecord, LogSink};
use cordis_loader::fs::MemoryFileStore;
use cordis_loader::resolve::PluginFactory;
use cordis_wasm::{
    Contract, InstancePhase, Val, WasmConfig, WasmHost, WasmPluginFactory, WasmResolver,
    WasmService,
};
use serde_json::Value;

/// 定义包（A，`guest/dyn_definition`）。
const DEFINITION_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/dyn-definition/manifest.yaml"
));
const DEFINITION_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/dyn-definition/dyn_definition.wasm"
));

/// 实现包（B，`guest/dyn_provider`）：export `counter`。
const PROVIDER_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/dyn-provider/manifest.yaml"
));
const PROVIDER_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/dyn-provider/dyn_provider.wasm"
));

/// 消费包（C，`guest/dyn_consumer`）：import `counter`。
const CONSUMER_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/dyn-consumer/manifest.yaml"
));
const CONSUMER_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/dyn-consumer/dyn_consumer.wasm"
));

/// 改了签名的实现包（B′，`guest/dyn_provider_alt`：`bump(u64)`）。
const PROVIDER_ALT_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/dyn-provider-alt/manifest.yaml"
));
const PROVIDER_ALT_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/dyn-provider-alt/dyn_provider_alt.wasm"
));

/// 改了签名的消费包（C′，`guest/dyn_consumer_alt`：import `bump(u64)`）。
const CONSUMER_ALT_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/dyn-consumer-alt/manifest.yaml"
));
const CONSUMER_ALT_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/dyn-consumer-alt/dyn_consumer_alt.wasm"
));

/// W-17 的 A（`guest/dyn_alpha`）：export `alpha`、import `counter`。
const ALPHA_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/dyn-alpha/manifest.yaml"
));
const ALPHA_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/dyn-alpha/dyn_alpha.wasm"
));

/// 复合值实现包（评审 minor 6，`guest/dyn_value_provider`）：export `shapes`（record / list / option / variant / tuple）。
const VALUE_PROVIDER_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/dyn-value-provider/manifest.yaml"
));
const VALUE_PROVIDER_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/dyn-value-provider/dyn_value_provider.wasm"
));

/// 复合值消费包（评审 minor 6，`guest/dyn_value_consumer`）：import `shapes`。
const VALUE_CONSUMER_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/dyn-value-consumer/manifest.yaml"
));
const VALUE_CONSUMER_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/dyn-value-consumer/dyn_value_consumer.wasm"
));

/// 动态服务接口全名（宿主绑定表里**没有**它）。
const COUNTER: &str = "cordis:plugin-dyn/counter@0.1.0";
/// 复合值动态接口全名（宿主绑定表里同样没有它）。
const SHAPES: &str = "cordis:plugin-dyn/shapes@0.1.0";
/// W-17 的 `alpha` 接口全名（宿主绑定表里同样没有它）。
const ALPHA: &str = "cordis:plugin-dyn/alpha@0.1.0";

/// 最小的单线程驱动（同其它 wasm 用例的写法）。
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

/// 内存日志 sink（guest 的日志与宿主的绑定 / 故障日志都走内核 `Logger`）。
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

/// W-17 用的 sink：收到提供方 `bump #…` 的日志时**同步**再调一次 `alpha.ping`（A→B→A），把那次
/// 重入调用的结果记下来（期望是 `err("… reentrant …")`）。只触发一次（`armed`），重入期间不再触发。
#[derive(Debug, Default)]
struct ReentrantSink {
    records: RefCell<Vec<LogRecord>>,
    target: RefCell<Option<Rc<WasmService>>>,
    reentry_outcomes: RefCell<Vec<Result<Vec<Val>, String>>>,
    armed: Cell<bool>,
    in_reentry: Cell<bool>,
}

impl ReentrantSink {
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

    /// 布好「收到 `bump #` 日志就重入 `alpha.ping`」的机关。
    fn arm(&self, service: Rc<WasmService>) {
        *self.target.borrow_mut() = Some(service);
        self.armed.set(true);
    }

    fn reentry_outcomes(&self) -> Vec<Result<Vec<Val>, String>> {
        self.reentry_outcomes.borrow().clone()
    }
}

impl LogSink for ReentrantSink {
    fn log(&self, record: &LogRecord) {
        self.records.borrow_mut().push(record.clone());
        if !self.armed.get() || self.in_reentry.get() || !record.message.contains("bump #") {
            return;
        }
        let Some(service) = self.target.borrow().clone() else {
            return;
        };
        self.armed.set(false);
        self.in_reentry.set(true);
        let outcome = service.call("ping", &[]);
        self.in_reentry.set(false);
        self.reentry_outcomes.borrow_mut().push(outcome);
    }
}

/// 一次装配现场：一块内存 store + 一台宿主 + 一个带内存 sink 的根上下文 + **空**服务绑定表。
struct Harness<S: LogSink + 'static> {
    sink: Rc<S>,
    host: Rc<WasmHost>,
    root: Context,
    contract: Rc<Contract>,
}

impl<S: LogSink + 'static> Harness<S> {
    fn with_sink(sink: Rc<S>, dynamic_services: bool) -> Self {
        let root = Context::root();
        root.install_log_sink(sink.clone());
        let host = WasmHost::new(WasmConfig {
            dynamic_services,
            ..WasmConfig::default()
        });
        // 宿主绑定表里**一条都没有**：cordis:plugin-dyn 的接口宿主不认识（走动态桥）。
        let contract = Rc::new(Contract::builder().build());
        Self {
            sink,
            host,
            root,
            contract,
        }
    }

    /// `resolve`（读清单 → 读字节 → 编译 → 加载前校验）拿到工厂。
    fn load(
        &self,
        plugin: &str,
        manifest: &str,
        entry: &str,
        bytes: &[u8],
    ) -> Result<Rc<WasmPluginFactory>, CordisError> {
        let store = Rc::new(MemoryFileStore::new());
        store.set_file(format!("/plugins/{plugin}/manifest.yaml"), manifest);
        store.set_file_bytes(format!("/plugins/{plugin}/{entry}"), bytes.to_vec());
        let resolver: Rc<WasmResolver> = self.host.resolver(store, Rc::clone(&self.contract));
        resolver.load(&format!("/plugins/{plugin}"))
    }

    /// `spawn` 一个工厂并驱动它到收敛（激活失败了也返回，调用方自己判状态）。
    fn spawn_with(&self, factory: &Rc<WasmPluginFactory>, config: Value) -> Fiber {
        let fiber = factory
            .spawn(&self.root, config)
            .expect("spawn the wasm plugin");
        let _ = block_on(fiber.await_settled());
        fiber
    }

    /// 空配置的 `spawn_with`。
    fn spawn(&self, factory: &Rc<WasmPluginFactory>) -> Fiber {
        self.spawn_with(factory, Value::Null)
    }

    fn load_provider(&self) -> Rc<WasmPluginFactory> {
        self.load(
            "dyn-provider",
            PROVIDER_MANIFEST,
            "dyn_provider.wasm",
            PROVIDER_WASM,
        )
        .expect("resolve dyn-provider")
    }

    fn load_consumer(&self) -> Rc<WasmPluginFactory> {
        self.load(
            "dyn-consumer",
            CONSUMER_MANIFEST,
            "dyn_consumer.wasm",
            CONSUMER_WASM,
        )
        .expect("resolve dyn-consumer")
    }

    fn load_provider_alt(&self) -> Rc<WasmPluginFactory> {
        self.load(
            "dyn-provider-alt",
            PROVIDER_ALT_MANIFEST,
            "dyn_provider_alt.wasm",
            PROVIDER_ALT_WASM,
        )
        .expect("resolve dyn-provider-alt")
    }

    fn load_consumer_alt(&self) -> Rc<WasmPluginFactory> {
        self.load(
            "dyn-consumer-alt",
            CONSUMER_ALT_MANIFEST,
            "dyn_consumer_alt.wasm",
            CONSUMER_ALT_WASM,
        )
        .expect("resolve dyn-consumer-alt")
    }

    fn load_alpha(&self) -> Rc<WasmPluginFactory> {
        self.load("dyn-alpha", ALPHA_MANIFEST, "dyn_alpha.wasm", ALPHA_WASM)
            .expect("resolve dyn-alpha")
    }

    fn load_value_provider(&self) -> Rc<WasmPluginFactory> {
        self.load(
            "dyn-value-provider",
            VALUE_PROVIDER_MANIFEST,
            "dyn_value_provider.wasm",
            VALUE_PROVIDER_WASM,
        )
        .expect("resolve dyn-value-provider")
    }

    fn load_value_consumer(&self) -> Rc<WasmPluginFactory> {
        self.load(
            "dyn-value-consumer",
            VALUE_CONSUMER_MANIFEST,
            "dyn_value_consumer.wasm",
            VALUE_CONSUMER_WASM,
        )
        .expect("resolve dyn-value-consumer")
    }

    /// 内核里按接口全名取动态服务句柄（`ctx.provide_named` 登记的那一个）。
    fn dynamic_handle(&self, interface: &str) -> Rc<WasmService> {
        self.root
            .service(interface)
            .unwrap_or_else(|| {
                panic!("dynamic service `{interface}` must be registered in the kernel")
            })
            .downcast::<WasmService>()
            .unwrap_or_else(|_| panic!("service `{interface}` must be a WasmService handle"))
    }

    /// 装一个提供方（`dyn-provider`），断言它激活成功。
    fn spawn_provider(&self) -> Fiber {
        let fiber = self.spawn(&self.load_provider());
        assert_eq!(
            fiber.state(),
            FiberState::Active,
            "dyn-provider must be active (error: {:?})",
            fiber.error()
        );
        fiber
    }

    /// 装一个消费方（`dyn-consumer`），断言它激活成功。
    fn spawn_consumer(&self) -> Fiber {
        let fiber = self.spawn(&self.load_consumer());
        assert_eq!(
            fiber.state(),
            FiberState::Active,
            "dyn-consumer must be active (error: {:?})",
            fiber.error()
        );
        fiber
    }
}

impl Harness<RecordingSink> {
    fn new(dynamic_services: bool) -> Self {
        Self::with_sink(RecordingSink::new(), dynamic_services)
    }
}

impl Harness<ReentrantSink> {
    fn reentrant() -> Self {
        Self::with_sink(ReentrantSink::new(), true)
    }
}

/// 把 fiber 卸掉（`dispose` 是异步清理，要驱动）。
fn dispose(fiber: &Fiber) {
    block_on(fiber.dispose());
}

/// 一次动态服务调用的返回值：`Val::Result(Ok(Some(U32(n))))` → `Ok(n)`，`Err(string)` → `Err(string)`。
fn result_u32(value: &Val) -> Result<u32, String> {
    match value {
        Val::Result(Ok(Some(inner))) => match inner.as_ref() {
            Val::U32(number) => Ok(*number),
            other => panic!("expected a u32 ok payload, got {other:?}"),
        },
        Val::Result(Err(Some(inner))) => match inner.as_ref() {
            Val::String(message) => Err(message.clone()),
            other => panic!("expected a string err payload, got {other:?}"),
        },
        other => panic!("expected a result value, got {other:?}"),
    }
}

/// 一次动态服务调用的返回值：`Val::Result(Ok(Some(String(s))))` → `Ok(s)`，`Err(string)` → `Err(string)`。
fn result_string(value: &Val) -> Result<String, String> {
    match value {
        Val::Result(Ok(Some(inner))) => match inner.as_ref() {
            Val::String(text) => Ok(text.clone()),
            other => panic!("expected a string ok payload, got {other:?}"),
        },
        Val::Result(Err(Some(inner))) => match inner.as_ref() {
            Val::String(message) => Err(message.clone()),
            other => panic!("expected a string err payload, got {other:?}"),
        },
        other => panic!("expected a result value, got {other:?}"),
    }
}

/// AC1（W-M4-13 / W-15）：A 定义接口包、B 实现、C 消费，**宿主绑定表里没有这个接口**——动态桥把
/// B 的 export 用 `ctx.provide_named(接口全名, WasmService)` 登记、把 C 的 import 用 `func_new` 转发到
/// B 的 export；返回值与调用计数有断言。
#[test]
fn w_m4_13_dynamic_bridge_connects_plugin_defined_interface_without_host_binding() {
    let harness = Harness::new(true);
    // 宿主绑定表是空的：这个接口宿主根本不认识（W-15 的「宿主不参与」）。
    assert_eq!(harness.contract.service_bindings().count(), 0);
    assert!(harness.contract.service_binding(COUNTER).is_none());
    assert!(harness.root.service(COUNTER).is_none());

    // A（定义包）：带着接口包正文的普通插件，照样激活（它不 import / export 这个接口）。
    let definition = harness.spawn(
        &harness
            .load(
                "dyn-definition",
                DEFINITION_MANIFEST,
                "dyn_definition.wasm",
                DEFINITION_WASM,
            )
            .expect("resolve dyn-definition"),
    );
    assert_eq!(
        definition.state(),
        FiberState::Active,
        "dyn-definition must be active (error: {:?})",
        definition.error()
    );
    assert!(
        harness.root.service(COUNTER).is_none(),
        "定义包自己不提供接口"
    );

    // B（实现包）：export 的接口不在宿主绑定表里 → 动态桥用 ctx.provide_named 登记。
    let provider = harness.spawn_provider();
    let handle = harness.dynamic_handle(COUNTER);
    assert_eq!(handle.plugin(), "dyn-provider");
    assert_eq!(handle.interface(), COUNTER);

    // C（消费包）：import 的接口不在表里 → 激活期结构比对（通过）→ func_new 转发到 B 的 export。
    let consumer = harness.spawn_consumer();

    // 返回值：C 的 start 里 bump(1) / bump(2) / calls()，结果都写日志（返回值 + 调用计数）。
    let consumer_logs = harness.sink.messages_matching("consumer bump");
    assert_eq!(
        consumer_logs,
        vec![
            "dyn-consumer: consumer bump1=ok 1".to_string(),
            "dyn-consumer: consumer bump2=ok 3".to_string(),
        ],
        "动态桥的返回值：bump(1)=1、bump(2)=3"
    );
    assert_eq!(
        harness.sink.messages_matching("consumer calls="),
        vec!["dyn-consumer: consumer calls=ok 2".to_string()],
        "调用计数：C 调了两次 bump"
    );
    let provider_logs = harness.sink.messages_matching("dyn-provider: bump #");
    assert_eq!(
        provider_logs,
        vec![
            "dyn-provider: bump #1 steps=1 total=1".to_string(),
            "dyn-provider: bump #2 steps=2 total=3".to_string(),
        ],
        "提供方每次被调都记了一条（顺序与参数一致）"
    );
    assert_eq!(
        harness.sink.messages_matching("dyn-provider: calls ->"),
        vec!["dyn-provider: calls -> 2".to_string()]
    );
    // §10.2 的「动态服务绑定」日志：iface / provider / consumer / ok。
    let binding_logs = harness.sink.messages_matching("iface=");
    assert_eq!(
        binding_logs,
        vec![format!(
            "iface={COUNTER} provider=dyn-provider consumer=dyn-consumer ok=true"
        )],
        "激活期结构比对通过时打一条 ok=true 的绑定日志"
    );
    // 账本：两侧都 Active。
    let registry = harness.host.registry();
    assert_eq!(
        registry.find("dyn-provider").map(|entry| entry.phase),
        Some(InstancePhase::Active)
    );
    assert_eq!(
        registry.find("dyn-consumer").map(|entry| entry.phase),
        Some(InstancePhase::Active)
    );

    // 宿主侧也能拿到同一个动态句柄按 Val 调（不是原生消费者：Rust 侧没有这个接口的类型，这里只是
    // 验一下动态句柄的 call 面）：再调一次 bump(1) → 累计 4。
    let results = handle
        .call("bump", &[Val::U32(1)])
        .expect("the dynamic handle can call the provider export");
    assert_eq!(
        result_u32(&results[0]),
        Ok(4),
        "提供方累计值继续加（3 + 1）"
    );

    // W-04 的动态侧：同名（同一接口全名）再 provide 撞 lifecycle.service_conflict，第一个提供方不受影响。
    let second = harness.spawn(&harness.load_provider());
    assert_eq!(second.state(), FiberState::Failed);
    let conflict = second.error().expect("fiber.error() 可读");
    assert_eq!(
        conflict.code,
        ErrorCode::LifecycleServiceConflict,
        "同名再 provide 报内核的 lifecycle.service_conflict：{}",
        conflict.message
    );
    assert!(
        conflict.message.contains(COUNTER),
        "错误消息指出是哪个接口：{}",
        conflict.message
    );
    assert_eq!(
        harness
            .dynamic_handle(COUNTER)
            .call("calls", &[])
            .map(|values| result_u32(&values[0])),
        Ok(Ok(3)),
        "第一个提供方与它的服务不受冲突影响（第三次调用计数是 3）"
    );

    dispose(&second);
    dispose(&consumer);
    dispose(&provider);
    dispose(&definition);
}

/// AC1 的依赖面（W-15 / W-02 / W-05 的动态版）：组件 import 的服务接口（宿主不认识）照样进 `Inject`；
/// 缺依赖 `Pending`、就绪后自动激活；提供方退役 → 依赖方收敛；重新提供后重激活、服务调用照常。
#[test]
fn w_m4_13_dynamic_service_dependencies_converge_on_provider_unload() {
    let harness = Harness::new(true);

    // ① 先装消费方：组件 import 了 COUNTER，没人提供 → fiber 停在 Pending；依赖名由组件 import 推导。
    let consumer = harness.spawn(&harness.load_consumer());
    assert_eq!(
        consumer.state(),
        FiberState::Pending,
        "没有提供方时 fiber 停在 Pending（error: {:?}）",
        consumer.error()
    );
    let names: Vec<String> = consumer.inject().names().map(str::to_owned).collect();
    assert_eq!(
        names,
        vec![COUNTER.to_string()],
        "inject() 由组件 import 的服务接口全名推导（动态接口也一样）"
    );
    assert_eq!(
        harness.sink.messages_matching("consumer bump"),
        Vec::<String>::new(),
        "Pending 期间不进 apply（start 没跑）"
    );

    // ② 提供方就绪 → 依赖方自动激活、动态桥调通。
    let provider = harness.spawn_provider();
    let _ = block_on(consumer.await_settled());
    assert_eq!(
        consumer.state(),
        FiberState::Active,
        "提供方就绪后依赖方自动激活（error: {:?}）",
        consumer.error()
    );
    assert_eq!(
        harness.sink.messages_matching("consumer bump"),
        vec![
            "dyn-consumer: consumer bump1=ok 1".to_string(),
            "dyn-consumer: consumer bump2=ok 3".to_string(),
        ],
        "自动激活后动态服务调用照常（返回值）"
    );

    // ③ 提供方退役 → 动态服务退表、依赖方收敛回 Pending。
    dispose(&provider);
    let _ = block_on(consumer.await_settled());
    assert_eq!(
        consumer.state(),
        FiberState::Pending,
        "提供方退役 → 依赖方收敛回 Pending（error: {:?}）",
        consumer.error()
    );
    assert!(
        consumer.effects().is_empty(),
        "收敛时内核把依赖方的 effect 清干净（实际：{:?}）",
        consumer.effects().len()
    );
    assert!(harness.root.service(COUNTER).is_none(), "动态服务退表");

    // ④ 重新提供（新的提供方实例）→ 依赖方重激活（重新实例化）。
    let provider = harness.spawn_provider();
    let _ = block_on(consumer.await_settled());
    assert_eq!(
        consumer.state(),
        FiberState::Active,
        "提供方重新就绪后依赖方重激活（error: {:?}）",
        consumer.error()
    );
    let bumps = harness
        .sink
        .messages_matching("dyn-consumer: consumer bump1=");
    assert_eq!(
        bumps,
        vec![
            "dyn-consumer: consumer bump1=ok 1".to_string(),
            "dyn-consumer: consumer bump1=ok 1".to_string(),
        ],
        "重激活后动态服务调用照常（consumer 的 start 再跑一次、新提供方实例计数从 0 起）"
    );

    dispose(&consumer);
    dispose(&provider);
}

/// AC2（W-15）：**改了签名的接口包编出的消费方 C′ 装不上**——激活期结构比对不一致 →
/// `wasm.interface_mismatch`（消息给接口全名与两边类型摘要）；**旧实例不动**（原来的 B 与 C 仍
/// `Active`、B 没被多打一次）。
#[test]
fn w_m4_13_dynamic_interface_type_mismatch_is_wasm_interface_mismatch_and_old_instances_stay() {
    let harness = Harness::new(true);
    let provider = harness.spawn_provider();
    let consumer = harness.spawn_consumer();
    let provider_calls_before = harness.sink.messages_matching("dyn-provider: bump #").len();

    // 新的消费方 C′（拿改过签名的接口包编的：bump 的参数是 u64）对上一个没改的 B（bump(u32)）。
    let consumer_alt = harness.spawn(&harness.load_consumer_alt());
    assert_eq!(
        consumer_alt.state(),
        FiberState::Failed,
        "类型对不上的消费方装不上（error: {:?}）",
        consumer_alt.error()
    );
    let error = consumer_alt.error().expect("fiber.error() 可读");
    assert_eq!(
        error.code,
        ErrorCode::WasmInterfaceMismatch,
        "激活期结构比对不一致归 wasm.interface_mismatch：{}",
        error.message
    );
    assert!(
        error.message.contains(COUNTER),
        "消息带接口全名：{}",
        error.message
    );
    assert!(
        error.message.contains("dyn-provider"),
        "消息带提供方插件名：{}",
        error.message
    );
    assert!(
        error
            .message
            .contains("func(steps: u32) -> result<u32, string>"),
        "消息给提供方的类型摘要（bump(u32)）：{}",
        error.message
    );
    assert!(
        error
            .message
            .contains("func(steps: u64) -> result<u32, string>"),
        "消息给消费方的类型摘要（bump(u64)）：{}",
        error.message
    );
    // 失配的那条比对打一条 ok=false 的绑定日志（§10.2）。
    assert!(
        harness
            .sink
            .messages_matching("ok=false")
            .iter()
            .any(|line| line.contains(COUNTER)
                && line.contains("provider=dyn-provider")
                && line.contains("consumer=dyn-consumer-alt")),
        "绑定日志 ok=false（实际：{:?}）",
        harness.sink.messages_matching("ok=false")
    );

    // 旧实例不动：B 与 C 仍 Active、B 的调用计数没变（C′ 没进到调用）、C′ 的 start 没跑。
    assert_eq!(provider.state(), FiberState::Active);
    assert_eq!(consumer.state(), FiberState::Active);
    assert_eq!(
        harness
            .host
            .registry()
            .find("dyn-provider")
            .map(|e| e.phase),
        Some(InstancePhase::Active),
        "提供方账本仍 Active"
    );
    assert_eq!(
        harness.sink.messages_matching("dyn-provider: bump #").len(),
        provider_calls_before,
        "C′ 的激活失败没让提供方被多打一次"
    );
    assert_eq!(
        harness
            .sink
            .messages_matching("dyn-consumer-alt: phase start"),
        Vec::<String>::new(),
        "C′ 在激活期绑定阶段就失败（start 没跑）"
    );
    assert_eq!(
        harness
            .dynamic_handle(COUNTER)
            .call("bump", &[Val::U32(1)])
            .map(|values| result_u32(&values[0])),
        Ok(Ok(4)),
        "旧实例仍可用：再调一次 bump(1) → 累计 4"
    );

    dispose(&consumer_alt);
    dispose(&consumer);
    dispose(&provider);
}

/// AC2（W-15）：**换一个改了签名的提供方 B′（`bump(u64)`）** → 没改的原消费方 C（`bump(u32)`）装不上、
/// `wasm.interface_mismatch`、两边类型摘要进消息；B′ 自己仍 `Active`（旧实例不动）。
#[test]
fn w_m4_13_changed_provider_signature_breaks_the_unmodified_consumer() {
    let harness = Harness::new(true);
    let provider = harness.spawn(&harness.load_provider_alt());
    assert_eq!(
        provider.state(),
        FiberState::Active,
        "dyn-provider-alt must be active (error: {:?})",
        provider.error()
    );
    assert_eq!(harness.dynamic_handle(COUNTER).plugin(), "dyn-provider-alt");

    let consumer = harness.spawn(&harness.load_consumer());
    assert_eq!(
        consumer.state(),
        FiberState::Failed,
        "原消费方对不上改了签名的提供方（error: {:?}）",
        consumer.error()
    );
    let error = consumer.error().expect("fiber.error() 可读");
    assert_eq!(error.code, ErrorCode::WasmInterfaceMismatch);
    assert!(
        error.message.contains(COUNTER) && error.message.contains("dyn-provider-alt"),
        "消息带接口全名与提供方插件名：{}",
        error.message
    );
    assert!(
        error
            .message
            .contains("func(steps: u64) -> result<u32, string>")
            && error
                .message
                .contains("func(steps: u32) -> result<u32, string>"),
        "两边类型摘要（提供方 u64 / 消费方 u32）：{}",
        error.message
    );
    assert_eq!(
        provider.state(),
        FiberState::Active,
        "提供方（旧实例）不受消费方激活失败影响"
    );

    dispose(&consumer);
    dispose(&provider);
}

/// AC4：provider 在动态调用里 trap → consumer 那次调用得到 `err`（消息带 provider 名）、provider 的
/// **实例账本**落 `Failed`、consumer 仍 `Active`、再调一次仍是 `err`（不级联、不重复 trap）。
#[test]
fn w_m4_13_dynamic_provider_trap_becomes_err_and_provider_fails_in_the_ledger() {
    let harness = Harness::new(true);
    let provider = harness.spawn_with(
        &harness.load_provider(),
        serde_json::json!({ "trap": true }),
    );
    assert_eq!(
        provider.state(),
        FiberState::Active,
        "dyn-provider (trap mode) must be active before any call (error: {:?})",
        provider.error()
    );

    let consumer = harness.spawn_consumer();
    assert_eq!(
        consumer.state(),
        FiberState::Active,
        "consumer 不级联：provider trap 之后它仍是 Active（error: {:?}）",
        consumer.error()
    );

    // C 的三次调用都是 err：消息带提供方名（第一次是 trap 的原文，之后是 failed earlier）。
    let logs = harness.sink.messages_matching("dyn-consumer: consumer ");
    let bump1 = logs
        .iter()
        .find(|line| line.contains("bump1=err"))
        .unwrap_or_else(|| panic!("bump1 要拿到 err（实际：{logs:?}）"));
    assert!(
        bump1.contains("dyn-provider") && bump1.contains("wasm.trap"),
        "第一次调用：err 消息带提供方名与 wasm.trap 码：{bump1}"
    );
    let bump2 = logs
        .iter()
        .find(|line| line.contains("bump2=err"))
        .unwrap_or_else(|| panic!("bump2 要拿到 err（实际：{logs:?}）"));
    assert!(
        bump2.contains("dyn-provider") && bump2.contains("failed earlier"),
        "再调一次仍是 err（不级联、不重复 trap）：{bump2}"
    );
    let calls = logs
        .iter()
        .find(|line| line.contains("calls=err"))
        .unwrap_or_else(|| panic!("calls 要拿到 err（实际：{logs:?}）"));
    assert!(calls.contains("dyn-provider"), "{calls}");
    assert!(
        logs.iter().all(|line| !line.contains("=ok")),
        "provider trap 之后三次调用全是 err：{logs:?}"
    );

    // provider 的实例账本落 Failed、error 是 wasm.trap、traps 记一次。T8 起 §8.5 的 restart + apply 已接上：
    // 这条故障发生在 guest → guest 的调用栈上，延后的 restart 由下一个可运行点兑现（口径见
    // docs/test-baseline.md §4.16.1 第 2 条），所以用例里的 provider fiber 此刻仍是 Active —— 下面那条
    // 「provider 的 fiber 保持 Active」断言因此继续成立（不是「fiber 不转 Failed」的旧口径）。
    let registry = harness.host.registry();
    let provider_entry = registry.find("dyn-provider").expect("provider entry");
    assert_eq!(
        provider_entry.phase,
        InstancePhase::Failed,
        "provider 的实例账本落 Failed"
    );
    assert_eq!(
        provider_entry.error.as_ref().map(|error| error.code),
        Some(ErrorCode::WasmTrap),
        "账本里的错是 wasm.trap"
    );
    assert_eq!(
        provider_entry.traps, 1,
        "只记一次 trap（第二次调用不重复 trap）"
    );
    assert_eq!(
        provider.state(),
        FiberState::Active,
        "provider 的 fiber 保持 Active（T5 口径，T8 接 §8.5）"
    );
    assert_eq!(
        registry.find("dyn-consumer").map(|entry| entry.phase),
        Some(InstancePhase::Active),
        "consumer 的账本仍 Active"
    );

    // 提供方侧打了一条 §10.2 的故障日志（name / instance / code / call / message），只此一条。
    let faults = harness.sink.messages_matching("call=bump");
    assert_eq!(faults.len(), 1, "只记一次故障日志（实际：{faults:?}）");
    assert!(
        faults[0].contains("name=dyn-provider")
            && faults[0].contains("code=wasm.trap")
            && faults[0].contains("dyn-provider"),
        "故障日志带插件名、码与原因：{}",
        faults[0]
    );
    assert!(
        harness
            .sink
            .messages_matching("dyn-provider: bump #")
            .is_empty(),
        "trap 的那次调用在写 bump 日志之前就 trap 了"
    );

    // 宿主直接拿动态句柄再调一次：仍是 err（failed earlier），traps 不涨。
    let handle = harness.dynamic_handle(COUNTER);
    let outcome = handle.call("bump", &[Val::U32(1)]).expect_err("仍 err");
    assert!(
        outcome.contains("dyn-provider") && outcome.contains("failed earlier"),
        "{outcome}"
    );
    assert_eq!(
        harness
            .host
            .registry()
            .find("dyn-provider")
            .map(|e| e.traps),
        Some(1),
        "再调也不重复 trap"
    );

    dispose(&consumer);
    dispose(&provider);
}

/// AC5：`WasmConfig.dynamic_services` 默认开；关掉之后同一批插件装不上（退回「宿主认识所有服务接口」）：
/// 消费方在**加载前** `wasm.interface_missing`，提供方在激活期登记服务时 `wasm.interface_missing`。
#[test]
fn w_m4_13_dynamic_services_off_falls_back_to_host_knows_all_service_interfaces() {
    assert!(
        WasmConfig::default().dynamic_services,
        "dynamic_services 的默认值是 true（不改默认值）"
    );

    let harness = Harness::new(false);

    // 消费方：import 的动态服务接口在加载前（validate ⑤）就被拒。
    let error = harness
        .load(
            "dyn-consumer",
            CONSUMER_MANIFEST,
            "dyn_consumer.wasm",
            CONSUMER_WASM,
        )
        .expect_err("dynamic_services = false 时消费方要拒");
    assert_eq!(
        error.code,
        ErrorCode::WasmInterfaceMissing,
        "关闭动态桥后不认识的服务接口 import 归 wasm.interface_missing：{}",
        error.message
    );
    assert!(
        error.message.contains(COUNTER) && error.message.contains("dynamic_services"),
        "消息带接口全名与开关：{}",
        error.message
    );

    // 提供方：加载期只查 import，所以 resolve 能过；激活期登记服务时（导出未知接口）被拒。
    let provider = harness.spawn(&harness.load_provider());
    assert_eq!(
        provider.state(),
        FiberState::Failed,
        "dynamic_services = false 时未知 export 的提供方装不上"
    );
    let error = provider.error().expect("fiber.error() 可读");
    assert_eq!(
        error.code,
        ErrorCode::WasmInterfaceMissing,
        "未知 export 归 wasm.interface_missing：{}",
        error.message
    );
    assert!(
        error.message.contains(COUNTER) && error.message.contains("dynamic_services"),
        "消息带接口全名与开关：{}",
        error.message
    );
    assert!(
        harness.root.service(COUNTER).is_none(),
        "被拒的提供方不留下任何服务登记"
    );
}

/// AC2 的边界：动态接口名下的值不是 `WasmService` 句柄（有人用 `provide_named` 塞了个 `u32`）→
/// 激活期反向 downcast 失败 `wasm.interface_mismatch`（不是拖到调用才 trap）。
#[test]
fn w_m4_13_dynamic_import_provided_by_a_non_handle_value_is_mismatch() {
    let harness = Harness::new(true);
    let _disposer = harness
        .root
        .provide_named(COUNTER, Rc::new(0u32))
        .expect("provide a non-handle value under the interface name");
    let consumer = harness.spawn(&harness.load_consumer());
    assert_eq!(
        consumer.state(),
        FiberState::Failed,
        "动态接口下是别的东西 → 激活失败"
    );
    let error = consumer.error().expect("fiber.error() 可读");
    assert_eq!(
        error.code,
        ErrorCode::WasmInterfaceMismatch,
        "反向 downcast 失败归 wasm.interface_mismatch：{}",
        error.message
    );
    assert!(
        error.message.contains(COUNTER),
        "消息带接口全名：{}",
        error.message
    );
}

/// AC3（W-16 / D-M4-25）：动态服务接口**含 resource** 或**函数返回不是 `result<_, string>`** 的组件在
/// **加载前**（`validate` ⑤）被拒成 `wasm.interface_unsupported`（消息含接口全名与触发点），宿主
/// 绑定表里没有它们（走的是动态路径的口径），也不会实例化。
#[test]
fn w_16_dynamic_service_interface_violations_are_unsupported_before_load() {
    const MANIFEST: &str = r#"manifest: 1
name: wat
version: 0.1.0
runtime: wasm-component
api: ">=0.1.0 <0.2.0"
entry: wat.wasm
subscribe: []
emit: []
capabilities: []
"#;
    const SERVICE_WITH_RESOURCE: &str = r#"(component
  (import "example:svc/api@0.1.0" (instance
    (export "scheduled" (type (sub resource)))
    (export "get" (func (result (result (error string)))))
  ))
)"#;
    const SERVICE_BAD_RESULT: &str = r#"(component
  (import "example:svc/greeter@0.1.0" (instance
    (export "greet" (func (param "name" string) (result u32)))
  ))
)"#;

    let host = WasmHost::new(WasmConfig::default());
    let contract = Rc::new(Contract::builder().build());
    assert_eq!(
        contract.service_bindings().count(),
        0,
        "宿主绑定表为空：这两份组件走的是动态路径的口径"
    );

    for (component, interface, trigger) in [
        (SERVICE_WITH_RESOURCE, "example:svc/api@0.1.0", "scheduled"),
        (SERVICE_BAD_RESULT, "example:svc/greeter@0.1.0", "greet"),
    ] {
        let store = Rc::new(MemoryFileStore::new());
        store.set_file("/plugins/wat/manifest.yaml", MANIFEST);
        store.set_file_bytes("/plugins/wat/wat.wasm", component.as_bytes().to_vec());
        let resolver = host.resolver(store, Rc::clone(&contract));
        let error = resolver
            .load("/plugins/wat")
            .expect_err("含 resource / 返回不是 result<_, string> 的动态接口要在加载前拒");
        assert_eq!(
            error.code,
            ErrorCode::WasmInterfaceUnsupported,
            "加载前拒归 wasm.interface_unsupported：{}",
            error.message
        );
        assert!(
            error.message.contains(interface),
            "消息带接口全名：{}",
            error.message
        );
        assert!(
            error.message.contains(trigger),
            "消息指出触发它的函数 / resource：{}",
            error.message
        );
    }
    assert_eq!(
        host.registry().count(),
        0,
        "加载前就拒了：一个实例都没 spawn"
    );
}

/// AC3（W-17）：同步回调链 A→B→A 拿到 `err`（`reentrant`，消息带提供方名）、不级联；重入被挡在
/// 动态桥的槽借用检查上（`InstanceSlot` 的 Store 还在外层调用里），不是 wasmtime 的 store 投毒。
#[test]
fn w_17_synchronous_callback_chain_a_b_a_returns_err_and_does_not_cascade() {
    let harness = Harness::reentrant();
    let provider = harness.spawn_provider();
    let alpha = harness.spawn(&harness.load_alpha());
    assert_eq!(
        alpha.state(),
        FiberState::Active,
        "dyn-alpha must be active (error: {:?})",
        alpha.error()
    );
    let alpha_handle = harness.dynamic_handle(ALPHA);
    assert_eq!(alpha_handle.plugin(), "dyn-alpha");

    // 布机关：B（dyn-provider）一打 bump 日志，sink 就同步再调一次 A（dyn-alpha）的 ping（A→B→A）。
    harness.sink.arm(Rc::clone(&alpha_handle));

    // 外层：宿主调 A 的 ping → 动态桥进 B 的 bump → B 的日志回调里重入 A 的 ping（被挡成 err）。
    let results = alpha_handle
        .call("ping", &[])
        .expect("外层 A→B→A 调用照常返回（重入只挡内层那一次）");
    assert_eq!(
        result_string(&results[0]),
        Ok("alpha ping total=1".to_string()),
        "外层返回 A 的 ping 结果"
    );

    // 内层（重入）那一次拿到 err：消息带 reentrant、提供方名（dyn-alpha）与接口 / 函数。
    let outcomes = harness.sink.reentry_outcomes();
    assert_eq!(outcomes.len(), 1, "重入只发生一次（实际：{outcomes:?}）");
    let reentrant = outcomes[0]
        .as_ref()
        .expect_err("A→B→A 的重入要被挡成 err，不是成功");
    assert!(
        reentrant.contains("reentrant"),
        "err 消息写明 reentrant：{reentrant}"
    );
    assert!(
        reentrant.contains("dyn-alpha") && reentrant.contains(ALPHA) && reentrant.contains("ping"),
        "err 消息带提供方插件名、接口全名与函数名：{reentrant}"
    );

    // 不级联：A 与 B 都还是 Active、账本 traps == 0（重入是拒绝，不是 trap）；提供方的 bump 照常跑完。
    assert_eq!(alpha.state(), FiberState::Active);
    assert_eq!(provider.state(), FiberState::Active);
    let registry = harness.host.registry();
    assert_eq!(
        registry.find("dyn-alpha").map(|entry| entry.phase),
        Some(InstancePhase::Active)
    );
    assert_eq!(
        registry.find("dyn-provider").map(|entry| entry.phase),
        Some(InstancePhase::Active)
    );
    assert_eq!(
        registry.find("dyn-provider").map(|entry| entry.traps),
        Some(0),
        "重入被拒不是 trap"
    );
    assert_eq!(
        harness.sink.messages_matching("dyn-provider: bump #"),
        vec!["dyn-provider: bump #1 steps=1 total=1".to_string()],
        "提供方那一次 bump 照常跑完"
    );
    assert_eq!(
        harness
            .sink
            .messages_matching("dyn-alpha: alpha ping done")
            .len(),
        1,
        "A 的外层 ping 照常收尾"
    );

    // 再调一次（sink 已不再触发重入）：照常成功，证明没有投毒、不级联。
    let results = alpha_handle
        .call("ping", &[])
        .expect("重入被拒之后 A 的导出照常可用");
    assert_eq!(
        result_string(&results[0]),
        Ok("alpha ping total=2".to_string()),
        "再调一次照常成功（累计 2）"
    );

    dispose(&alpha);
    dispose(&provider);
}

/// 评审 minor 6：动态桥的 `Val` 搬运对**复合值**也通——record（`point`，作参数与返回值）、
/// list（`list<point>`）、option（`option<string>`）、variant（`mark`）、tuple（`tuple<u32, string>`）
/// 过同一个 `func_new` 转发；返回值与两边日志都有断言。
#[test]
fn w_m4_13_dynamic_bridge_carries_composite_values() {
    let harness = Harness::new(true);
    let provider = harness.spawn(&harness.load_value_provider());
    assert_eq!(
        provider.state(),
        FiberState::Active,
        "dyn-value-provider must be active (error: {:?})",
        provider.error()
    );
    assert_eq!(
        harness.dynamic_handle(SHAPES).plugin(),
        "dyn-value-provider"
    );

    let consumer = harness.spawn(&harness.load_value_consumer());
    assert_eq!(
        consumer.state(),
        FiberState::Active,
        "dyn-value-consumer must be active (error: {:?})",
        consumer.error()
    );

    // 消费方看到的返回值：sum 返回 record（(1,2)+(3,4)=(4,6)）；describe 返回 tuple（合计 10 + 描述）。
    assert_eq!(
        harness.sink.messages_matching("dyn-value-consumer: value "),
        vec![
            "dyn-value-consumer: value sum=ok (4, 6)".to_string(),
            "dyn-value-consumer: value describe=ok 10 l:text(t)".to_string(),
            "dyn-value-consumer: value describe2=ok 10 none:number(7)".to_string(),
        ],
        "record / list / option / variant / tuple 过动态桥后的返回值"
    );
    // 提供方收到的入参（list<point> 与 option/variant 都落到了 guest 的类型上）。
    assert_eq!(
        harness.sink.messages_matching("dyn-value-provider: "),
        vec![
            "dyn-value-provider: phase configure".to_string(),
            "dyn-value-provider: phase start".to_string(),
            "dyn-value-provider: sum -> (4, 6)".to_string(),
            "dyn-value-provider: describe -> (10, l:text(t))".to_string(),
            "dyn-value-provider: describe -> (10, none:number(7))".to_string(),
        ],
        "提供方收到的复合值入参（日志按调用序）"
    );
    assert_eq!(
        harness
            .host
            .registry()
            .find("dyn-value-provider")
            .map(|e| e.phase),
        Some(InstancePhase::Active)
    );
    assert_eq!(
        harness
            .host
            .registry()
            .find("dyn-value-consumer")
            .map(|e| e.phase),
        Some(InstancePhase::Active)
    );

    dispose(&consumer);
    dispose(&provider);
}

/// 评审 minor 1：宿主传错 `Val` 形状时 `Func::call` 回来的**不是 trap**（只是这次调用的类型校验
/// 失败）——桥接层给这次调用 `Err`，但**不把提供方落 `Failed`、不涨 `traps`**（只有真 `Trap` /
/// limiter 拒绝才落），提供方之后还能照常调。
///
/// 改前会红：`call_dynamic` 按 `error.code == wasm.trap` 判 `mark_failed`（`trap_error` 对没有 trap 的
/// 错误也兜底归 `wasm.trap`）→ 账本变 `Failed`、`traps == 1`、再调 `bump` 回 `failed earlier`。
#[test]
fn w_m4_13_dynamic_handle_wrong_val_shape_is_err_without_failing_provider() {
    let harness = Harness::new(true);
    let provider = harness.spawn_provider();
    let handle = harness.dynamic_handle(COUNTER);

    // bump 的参数是 u32；给一个 string 的 Val —— 类型校在不进 guest 的 lower 阶段就失败。
    let message = handle
        .call("bump", &[Val::String("not-a-u32".to_owned())])
        .expect_err("wrong Val shape must be an Err");
    assert!(
        message.contains("dyn-provider"),
        "err 消息带提供方插件名：{message}"
    );

    // 非 trap 错：提供方实例不落 Failed、traps 不涨、不打故障日志（没有 call=bump 那条）。
    let entry = harness
        .host
        .registry()
        .find("dyn-provider")
        .expect("provider entry");
    assert_eq!(
        entry.phase,
        InstancePhase::Active,
        "wrong Val shape 不算提供方故障（评审 minor 1）"
    );
    assert_eq!(entry.traps, 0, "不涨 traps");
    assert!(
        harness.sink.messages_matching("call=bump").is_empty(),
        "不打故障日志（实际：{:?}）",
        harness.sink.messages_matching("call=bump")
    );

    // 提供方还活着：正确的参数照常调通（bump #1 total=2）。
    let results = handle
        .call("bump", &[Val::U32(2)])
        .expect("provider must still be callable");
    assert_eq!(result_u32(&results[0]), Ok(2));
    assert_eq!(
        harness.sink.messages_matching("dyn-provider: bump #"),
        vec!["dyn-provider: bump #1 steps=2 total=2".to_string()],
        "之后正确的调用照常进 guest"
    );

    dispose(&provider);
}
