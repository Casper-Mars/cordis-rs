//! M4 / T5 的类型化服务用例（W-M4-02：AC-02 的第一条路径 + W-02 / W-05 / W-04）。
//!
//! | 用例 | 判定（AC / W 行） | 判据 |
//! | --- | --- | --- |
//! | `w_m4_02_typed_service_reaches_native_and_guest_consumers` | AC1（W-M4-02 第一半） | 宿主（原生）用 `ctx.get` 拿到类型化代理并调通（返回值 + 调用计数）；另一个 guest 用 import 调通（返回值 + 调用计数），两侧共享提供方的计数 |
//! | `w_m4_02_service_imports_drive_inject_and_converge_on_provider_unload` | AC2（W-02 / W-05） | 组件 import 的服务接口进 `Inject`（不看清单）：缺依赖 fiber `Pending`、就绪后自动激活；提供方卸掉 → 依赖方收敛、重搭提供方后重激活且服务调用照常 |
//! | `w_m4_02_duplicate_provide_reports_service_conflict` | AC3（W-04） | 同名（同一个接口全名）再 provide → `lifecycle.service_conflict`，第二个提供方 fiber `Failed`，第一个仍可用 |
//! | `typed_service_binding_table_is_part_of_the_contract` | AC5（W-12） | 宿主绑定表（`ContractBuilder::service` / `Contract::service_binding`）能查、未知接口回 `None`；服务接口 WIT 的每个函数都返回 `result<_, string>` |
//! | `unknown_service_export_and_import_are_rejected_as_interface_missing` | AC5 边界（T6 起的口径：`dynamic_services` 关掉） | 关掉动态桥（退回「宿主认识所有服务接口」）时：不在绑定表里的 service export 在激活期登记服务时拒成 `wasm.interface_missing`（消息带接口全名与 `dynamic_services`）；不在表里的 service import 在**加载前**拒成 `wasm.interface_missing`。开着的口径（动态桥）在 `tests/dynamic.rs` 的 `w_m4_13_*` |
//! | `service_import_outside_binding_table_stays_pending_without_provider` | AC5 边界（major 3 口径） | 表里没有的 service import、又没人提供 → fiber `Pending`、`fiber.error()` 为 `None`（与原生 `inject` 同口径；`wasm.interface_missing` 一次都不出现） |
//! | `service_provided_by_non_proxy_value_is_wasm_interface_mismatch` | AC5 边界（major 3 补的用例） | 绑定表认识这个接口、同名服务的值却不是绑定表认识的代理（`provide_named` 塞 `u32`）→ 激活期反向 downcast 失败 → `wasm.interface_mismatch` |
//!
//! 被测的是真组件：`guest/greeter_provider`（export `cordis:plugin-services/greeter@0.1.0`）与
//! `guest/greeter_consumer`（import 同一个接口）按 wasm32-wasip2 编出来的 wasm，fixture 取
//! `crates/cordis-wasm/tests/fixtures/`（`scripts/build-guest-fixtures.sh` 重生成）。

use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::{Context, CordisError, Fiber, FiberState, LogRecord, LogSink, ServiceKey};
use cordis_loader::fs::MemoryFileStore;
use cordis_loader::resolve::PluginFactory;
use cordis_wasm::{
    Contract, ServiceBinding, WasmConfig, WasmHost, WasmPluginFactory, WasmResolver,
};
use serde_json::Value;

/// greeter 提供方（`guest/greeter_provider`）。
const PROVIDER_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/greeter-provider/manifest.yaml"
));
const PROVIDER_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/greeter-provider/greeter_provider.wasm"
));

/// greeter 消费方（`guest/greeter_consumer`）：components import `cordis:plugin-services/greeter@0.1.0`。
const CONSUMER_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/greeter-consumer/manifest.yaml"
));
const CONSUMER_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/greeter-consumer/greeter_consumer.wasm"
));

/// 示例服务接口的全名（组件 import / export 里出现的那个）。
const GREETER: &str = "cordis:plugin-services/greeter@0.1.0";

/// 宿主侧的 greeter trait（原生消费者的类型面）。服务函数统一返回 `Result<_, String>`
/// （`result<_, string>`，D-M4-12 / W-12）。
pub trait Greeter {
    fn greet(&self, name: String) -> Result<String, String>;
    fn calls(&self) -> Result<u32, String>;
}

cordis_wasm::bind_service! {
    /// 宿主绑定表的一行（§6.4）：接口全名 ↔ 类型化代理 `GreeterProxy` ↔ 原生 trait `Greeter`。
    pub GREETER_BINDING: "cordis:plugin-services/greeter@0.1.0" => GreeterProxy : Greeter {
        fn greet(name: String) -> Result<String, String>;
        fn calls() -> Result<u32, String>;
    }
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

/// 内存日志 sink（guest 的日志走内核 `Logger`）。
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

/// 一次装配现场：一块内存 store + 一台宿主 + 一个带内存 sink 的根上下文 + 契约（带不带服务绑定）。
struct Harness {
    sink: Rc<RecordingSink>,
    host: Rc<WasmHost>,
    root: Context,
    contract: Rc<Contract>,
}

impl Harness {
    /// 带宿主绑定表的现场：宿主认识 `cordis:plugin-services/greeter@0.1.0`。
    fn with_greeter() -> Self {
        Self::new(Some(GREETER_BINDING)).expect("the greeter binding builds a contract")
    }

    /// 不带任何服务绑定的现场（宿主不认识服务接口：动态桥开着，请求落在 `tests/dynamic.rs`）。
    fn without_bindings() -> Self {
        Self::new(None).expect("the empty contract builds")
    }

    /// 不带绑定、且 `dynamic_services = false`（退回「宿主认识所有服务接口」的口径）。
    fn without_bindings_and_dynamic_off() -> Self {
        Self::with_dynamic_services(None, false).expect("the empty contract builds")
    }

    fn new(binding: Option<ServiceBinding>) -> Option<Self> {
        Self::with_dynamic_services(binding, true)
    }

    fn with_dynamic_services(
        binding: Option<ServiceBinding>,
        dynamic_services: bool,
    ) -> Option<Self> {
        let sink = RecordingSink::new();
        let root = Context::root();
        root.install_log_sink(sink.clone());
        let host = WasmHost::new(WasmConfig {
            dynamic_services,
            ..WasmConfig::default()
        });
        let mut builder = Contract::builder();
        if let Some(binding) = binding {
            builder = builder.service(binding);
        }
        let contract = Rc::new(builder.build());
        Some(Self {
            sink,
            host,
            root,
            contract,
        })
    }

    fn deref_contract(&self) -> Rc<Contract> {
        Rc::clone(&self.contract)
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
        let resolver: Rc<WasmResolver> = self.host.resolver(store, self.deref_contract());
        resolver.load(&format!("/plugins/{plugin}"))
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

    fn load_consumer(&self) -> Rc<WasmPluginFactory> {
        self.load(
            "greeter-consumer",
            CONSUMER_MANIFEST,
            "greeter_consumer.wasm",
            CONSUMER_WASM,
        )
        .expect("resolve greeter-consumer")
    }

    /// `spawn` 一个工厂并驱动它到收敛（激活失败了也返回，调用方自己判状态）。
    fn spawn(&self, factory: &Rc<WasmPluginFactory>) -> Fiber {
        let fiber = factory
            .spawn(&self.root, Value::Null)
            .expect("spawn the wasm plugin");
        let _ = block_on(fiber.await_settled());
        fiber
    }

    /// 装一个提供方（`greeter-provider`），断言它激活成功。
    fn spawn_provider(&self) -> Fiber {
        let fiber = self.spawn(&self.load_provider());
        assert_eq!(
            fiber.state(),
            FiberState::Active,
            "greeter-provider must be active (error: {:?})",
            fiber.error()
        );
        fiber
    }

    /// 原生消费者的服务键：`ServiceKey::<GreeterProxy>::new(接口全名)`。
    fn greeter_key() -> ServiceKey<GreeterProxy> {
        ServiceKey::new(GreeterProxy::SERVICE_NAME)
    }

    /// 原生消费者：`ctx.get` 拿到类型化代理。
    fn native_proxy(&self) -> Rc<GreeterProxy> {
        self.root
            .get(&Self::greeter_key())
            .expect("the native consumer can ctx.get the typed proxy")
    }
}

/// 把 fiber 卸掉（`dispose` 是异步清理，要驱动）。
fn dispose(fiber: &Fiber) {
    block_on(fiber.dispose());
}

/// AC1（W-M4-02 的第一半）：**两条消费者路径都调通**——
///
/// - 宿主（原生）用 `ctx.get` 拿到类型化代理 `GreeterProxy`，调 `greet` / `calls`；
/// - 另一个 guest（`greeter_consumer`）用 import 调同一个接口（`start` 里调 `greet` / `calls`）；
/// - 返回值与调用计数都有断言：返回值是 `hello <name>`，计数由提供方共享（原生调 2 次、guest 调 1 次 → 3）。
#[test]
fn w_m4_02_typed_service_reaches_native_and_guest_consumers() {
    let harness = Harness::with_greeter();
    let provider = harness.spawn_provider();

    // ① 原生消费者：ctx.get 拿到代理（ctx.provide 登记的那份，键是静态接口全名）。
    let proxy = harness.native_proxy();
    assert_eq!(GreeterProxy::SERVICE_NAME, GREETER, "代理上的接口全名");
    assert_eq!(
        Greeter::greet(&*proxy, "host".to_string()),
        Ok("hello host".to_string()),
        "原生消费者拿到返回值"
    );
    assert_eq!(
        Greeter::calls(&*proxy),
        Ok(1),
        "调用计数：原生调了一次 greet"
    );
    assert_eq!(
        proxy.greet("host2".to_string()),
        Ok("hello host2".to_string())
    );
    assert_eq!(proxy.calls(), Ok(2), "调用计数：原生调了两次 greet");

    // ② 另一个 guest 用 import 调同一个接口：它的 start 里调 greet("guest") + calls()。
    let consumer = harness.spawn(&harness.load_consumer());
    assert_eq!(
        consumer.state(),
        FiberState::Active,
        "greeter-consumer must be active (error: {:?})",
        consumer.error()
    );
    assert_eq!(
        harness.sink.messages_matching("consumer greet="),
        vec!["greeter-consumer: consumer greet=hello guest".to_string()],
        "guest 消费者拿到返回值（经 Linker 绑的类型化代理转发到提供方 export）"
    );
    assert_eq!(
        harness.sink.messages_matching("consumer calls="),
        vec!["greeter-consumer: consumer calls=3".to_string()],
        "guest 消费者读到的调用计数是 3（原生 2 次 + 它自己 1 次，同一份提供方状态）"
    );

    // ③ 两侧是同一个提供方实例：原生再读一次计数也是 3；提供方 guest 也记了三条 greet。
    assert_eq!(proxy.calls(), Ok(3));
    let provider_logs = harness.sink.messages_matching("greeter-provider: greet #");
    assert_eq!(
        provider_logs,
        vec![
            "greeter-provider: greet #1 host".to_string(),
            "greeter-provider: greet #2 host2".to_string(),
            "greeter-provider: greet #3 guest".to_string(),
        ],
        "提供方每次 greet 都记了一条（顺序：原生两次、guest 一次）"
    );

    // 卸载：提供方退役后服务退表（原生消费者读不到代理了）。
    dispose(&consumer);
    dispose(&provider);
    assert!(
        harness.root.get(&Harness::greeter_key()).is_none(),
        "提供方卸掉之后类型化代理退役（provide 是 effect）"
    );
}

/// AC2（W-02 / W-05）：依赖由组件 import 推导进 `Inject`（不看清单）；缺依赖 `Pending`、就绪后自动激活；
/// 提供方退役 → 依赖方收敛、重新提供后重激活、服务调用照常。
#[test]
fn w_m4_02_service_imports_drive_inject_and_converge_on_provider_unload() {
    let harness = Harness::with_greeter();

    // ① 先装消费方：组件 import 了 greeter，没人提供 → fiber 停在 Pending；inject 由组件类型推导。
    let consumer_factory = harness.load_consumer();
    let consumer = consumer_factory
        .spawn(&harness.root, Value::Null)
        .expect("spawn greeter-consumer");
    let _ = block_on(consumer.await_settled());
    assert_eq!(
        consumer.state(),
        FiberState::Pending,
        "没有提供方时 fiber 停在 Pending（error: {:?}）",
        consumer.error()
    );
    let names: Vec<String> = consumer.inject().names().map(str::to_owned).collect();
    assert_eq!(
        names,
        vec![GREETER.to_string()],
        "inject() 由组件 import 的服务接口全名推导（清单里没有 requires）"
    );
    assert_eq!(
        harness.sink.messages_matching("consumer greet="),
        Vec::<String>::new(),
        "Pending 期间不进 apply（start 没跑）"
    );

    // ② 提供方就绪 → 依赖方自动激活（不用重新 spawn 消费方）。
    let provider = harness.spawn_provider();
    let _ = block_on(consumer.await_settled());
    assert_eq!(
        consumer.state(),
        FiberState::Active,
        "提供方就绪后依赖方自动激活（error: {:?}）",
        consumer.error()
    );
    assert_eq!(
        harness.sink.messages_matching("consumer greet="),
        vec!["greeter-consumer: consumer greet=hello guest".to_string()],
        "自动激活后服务调用照常（返回值）"
    );
    assert_eq!(harness.native_proxy().calls(), Ok(1));

    // ③ 提供方退役 → 依赖方收敛（内核卸载它：effect / 服务 / 实例都清掉，回到 Pending）。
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
    assert!(harness.root.service(GREETER).is_none(), "服务退表");

    // ④ 重新提供（新的提供方实例）→ 依赖方重激活（重新实例化）。
    let provider = harness.spawn_provider();
    let _ = block_on(consumer.await_settled());
    assert_eq!(
        consumer.state(),
        FiberState::Active,
        "提供方重新就绪后依赖方重激活（error: {:?}）",
        consumer.error()
    );
    let greets = harness.sink.messages_matching("consumer greet=");
    assert_eq!(
        greets,
        vec![
            "greeter-consumer: consumer greet=hello guest".to_string(),
            "greeter-consumer: consumer greet=hello guest".to_string(),
        ],
        "重激活后服务调用照常（consumer 的 start 再跑一次）"
    );
    assert_eq!(
        harness.native_proxy().calls(),
        Ok(1),
        "重激活用的是新提供方实例（计数从 0 开始、一次 greet 后是 1）"
    );

    dispose(&consumer);
    dispose(&provider);
}

/// AC3（W-04）：同名（同一个接口全名）再 provide 报 `lifecycle.service_conflict`。
#[test]
fn w_m4_02_duplicate_provide_reports_service_conflict() {
    let harness = Harness::with_greeter();
    let first = harness.spawn_provider();

    // 第二个提供方装同一个接口：start 成功后登记服务时撞上内核的同 label 冲突。
    let second = harness.spawn(&harness.load_provider());
    assert_eq!(
        second.state(),
        FiberState::Failed,
        "同名再 provide 的提供方落到 fiber Failed"
    );
    let error = second.error().expect("fiber.error() 可读");
    assert_eq!(
        error.code.as_str(),
        "lifecycle.service_conflict",
        "同名再 provide 报内核的 lifecycle.service_conflict：{}",
        error.message
    );
    assert!(
        error.message.contains(GREETER),
        "错误消息指出是哪个接口：{}",
        error.message
    );

    // 第一个提供方与它的代理不受影响（冲突不撞坏表）。
    let proxy = harness.native_proxy();
    assert_eq!(
        Greeter::greet(&*proxy, "still".to_string()),
        Ok("hello still".to_string())
    );
    assert_eq!(proxy.calls(), Ok(1));

    dispose(&second);
    dispose(&first);
}

/// AC5（W-12）：宿主绑定表是契约的一部分；服务接口的每个函数都返回 `result<_, string>`。
#[test]
fn typed_service_binding_table_is_part_of_the_contract() {
    let harness = Harness::with_greeter();
    let contract = harness.contract.as_ref();
    let binding = contract
        .service_binding(GREETER)
        .expect("binding table has the greeter row");
    assert_eq!(binding.name, GREETER);
    assert_eq!(contract.service_bindings().count(), 1);
    assert!(
        contract
            .service_binding("cordis:plugin-services/unknown@0.1.0")
            .is_none(),
        "宿主不认识的接口不在表里（动态桥在 T6）"
    );
    // 空绑定表的宿主：一个服务接口都不认识。
    let empty = Contract::default();
    assert_eq!(empty.service_bindings().count(), 0);
    assert!(empty.service_binding(GREETER).is_none());

    // 服务接口 WIT 的约定：函数统一 `result<_, string>`（与 SDK 生成期检查同一个约定）。
    let mut resolve = wit_parser::Resolve::new();
    let package_id = resolve
        .push_str(
            "greeter.wit",
            include_str!("../../../guest/wit/greeter.wit"),
        )
        .expect("the service interface WIT parses");
    let package = &resolve.packages[package_id];
    assert_eq!(package.name.namespace, "cordis");
    assert_eq!(package.name.name, "plugin-services");
    assert_eq!(
        package
            .name
            .version
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("0.1.0")
    );
    let interface = &resolve.interfaces[package.interfaces["greeter"]];
    let mut names: Vec<&str> = interface.functions.keys().map(String::as_str).collect();
    names.sort_unstable();
    assert_eq!(names, ["calls", "greet"]);
    for (name, function) in &interface.functions {
        let result = function
            .result
            .unwrap_or_else(|| panic!("greeter::{name} 要有返回值"));
        let wit_parser::Type::Id(id) = result else {
            panic!("greeter::{name} 的返回类型要是 result<_, string>，得到 {result:?}");
        };
        match &resolve.types[id].kind {
            wit_parser::TypeDefKind::Result(result) => assert_eq!(
                result.err.as_ref(),
                Some(&wit_parser::Type::String),
                "greeter::{name} 的错误通道要是 string（服务函数统一 result<_, string>）"
            ),
            other => panic!("greeter::{name} 的返回类型不是 result，得到 {other:?}"),
        }
    }
}

/// AC5 的边界（T6 起的口径）：`dynamic_services = false` 时退回「宿主认识所有服务接口」——不在宿主
/// 绑定表里的服务接口一律 `wasm.interface_missing`（消息带接口全名与 `dynamic_services`）。
///
/// **口径变更（T6，逐条记在 `docs/test-baseline.md` §4.14.1）**：T5 时这条用例用的是默认开关
/// （`dynamic_services = true`）下的「一律拒」；T6 的动态桥把默认口径改成「表里没有就走动态桥」，
/// 于是本条改成显式关掉开关（`without_bindings_and_dynamic_off`）验回退行为，断言的性质不变。
#[test]
fn unknown_service_export_and_import_are_rejected_as_interface_missing() {
    // ① service export 不在绑定表里：提供方 start 成功后登记服务时拒。
    let harness = Harness::without_bindings_and_dynamic_off();
    let provider = harness.spawn(&harness.load_provider());
    assert_eq!(provider.state(), FiberState::Failed);
    let error = provider.error().expect("fiber.error() 可读");
    assert_eq!(
        error.code.as_str(),
        "wasm.interface_missing",
        "宿主不认识的服务接口导出要拒：{}",
        error.message
    );
    assert!(
        error.message.contains(GREETER) && error.message.contains("dynamic_services"),
        "消息指出接口全名与开关：{}",
        error.message
    );

    // ② service import 不在绑定表里：`dynamic_services = false` 时在加载前（validate）就拒。
    let error = harness
        .load(
            "greeter-consumer",
            CONSUMER_MANIFEST,
            "greeter_consumer.wasm",
            CONSUMER_WASM,
        )
        .expect_err("dynamic_services = false 时消费方要拒");
    assert_eq!(
        error.code.as_str(),
        "wasm.interface_missing",
        "关闭动态桥后不认识的服务接口 import 也要拒：{}",
        error.message
    );
    assert!(
        error.message.contains(GREETER) && error.message.contains("dynamic_services"),
        "消息指出接口全名与开关：{}",
        error.message
    );
}

/// 评审 major 3（Leader 裁定 (a) 的口径）：表里没有的服务接口 import —— **没有提供方时按缺失依赖
/// 停在 `Pending`（与原生 `inject` 同口径）**，`fiber.error()` 是 `None`，`wasm.interface_missing`
/// 一次都不会出现（它要等「有人按这个接口全名提供了值」才在激活期预检里出现，见下一条）。
#[test]
fn service_import_outside_binding_table_stays_pending_without_provider() {
    let harness = Harness::without_bindings();
    let consumer_factory = harness.load_consumer();
    let consumer = consumer_factory
        .spawn(&harness.root, Value::Null)
        .expect("spawn greeter-consumer");
    let _ = block_on(consumer.await_settled());
    assert_eq!(
        consumer.state(),
        FiberState::Pending,
        "表里没有的服务接口 import、又没人提供 → 停在 Pending（与原生 inject 同口径）"
    );
    assert_eq!(
        consumer.error(),
        None,
        "Pending 不是失败：fiber.error() 为 None"
    );
    let names: Vec<String> = consumer.inject().names().map(str::to_owned).collect();
    assert_eq!(
        names,
        vec![GREETER.to_string()],
        "依赖仍由组件 import 推导（表里有没有绑定都不影响 inject）"
    );
    assert_eq!(
        harness.sink.messages_matching("consumer greet="),
        Vec::<String>::new(),
        "Pending 期间不进 apply"
    );
}

/// 评审 major 3 的第四条：**`wasm.interface_mismatch` 的正面用例**（仓库里此前一条都没有）——
/// 绑定表认识这个接口（类型化路径），可是内核里同名服务的值不是绑定表认识的类型化代理（这里用
/// `provide_named` 塞了一个 `u32`）：激活期反向 downcast 失败 → `wasm.interface_mismatch`。
#[test]
fn service_provided_by_non_proxy_value_is_wasm_interface_mismatch() {
    let harness = Harness::with_greeter();
    let _disposer = harness
        .root
        .provide_named(GREETER, Rc::new(0u32))
        .expect("provide a non-proxy value under the interface name");
    let consumer = harness.spawn(&harness.load_consumer());
    assert_eq!(
        consumer.state(),
        FiberState::Failed,
        "绑定表认识但值不是代理 → 激活失败"
    );
    let error = consumer.error().expect("fiber.error() 可读");
    assert_eq!(
        error.code.as_str(),
        "wasm.interface_mismatch",
        "反向 downcast 失败归 wasm.interface_mismatch：{}",
        error.message
    );
    assert!(
        error.message.contains(GREETER),
        "消息带接口全名：{}",
        error.message
    );
}
