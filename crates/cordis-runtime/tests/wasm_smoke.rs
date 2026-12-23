//! M4 / T10 的 `wasm_smoke`（`9.3 九步的库内 smoke；T4 的示例宿主补到九步，本卡把同一套接线断言成用例）。
//!
//! 与 `examples/wasm_host.rs` **同一套接线顺序**（`9.3 的九步），只是把宿主侧的两个文件出口换成
//! 内存件（`MemoryFileStore` + `RecordingSink`）以保确定性：
//!
//! | 步 | 做什么 | 判据 |
//! | --- | --- | --- |
//! | 1 | 建 `Runtime` + 内存 `LogSink` | `9.3 第 1 步 |
//! | 2 | 建 `WasmHost`（`auto_tick: None`，热换这条路径不推 epoch） | `9.3 第 2 步 |
//! | 3 | 两张宿主表：`bind_event!`（`hello/ping` / `hello/pong`）+ `bind_service!`（`hello.greeter`）+ `TimerPort`（`ManualClock` → `TimerPlugin` → `TimerServicePort`） | `9.3 第 3 步 |
//! | 4 | 装 `wasm` 服务插件 | `root.service(WASM_SERVICE)` 读得到账本 |
//! | 5 | `WasmResolver`（内层 `StaticResolver`）+ `LoaderPlugin` | `9.3 第 5 步 |
//! | 6 | 建 entry 树：`./hello`（helloworld）与 `./greeter`（服务接口，供第 8 步热换） | 两条 entry 都收敛 |
//! | 7 | 等收敛、断言 `phase = Active`、终端（内存 sink）出现 `helloworld` | `hello: helloworld` 恰好 1 条；服务回应 `hello host` |
//! | 8 | 热换：0.1.0 → 0.2.0（服务由新版提供）；再换 0.3.0（`start` 里 trap）→ 旧版仍在服务、错误可见 | `ReloadReport`：`ok` / `restored` / `to` / `error`；服务返回值读出是哪一版 |
//! | 9 | 关停：`shutdown()` | `wasm` 注册表无 `Active` 实例；内核侧四类登记（服务 / event hook / timer / effect）为 0 |
//!
//! 被测件是真组件：`guest/hello`、`guest/greeter_provider`（0.1.0）、`guest/reload_provider`（0.2.0）与
//! `guest/reload_trap`（0.3.0），字节用 `include_bytes!` / `include_str!` 编译期读进来（从
//! `crates/cordis-wasm/tests/fixtures/`，`scripts/build-guest-fixtures.sh` 重生成）。
//!
//! 整文件带 `#![cfg(all(feature = "wasm", feature = "std-fs"))]`：要 `cordis-wasm`（optional，feature
//! `wasm` 打开）与 `cordis-loader`（optional，默认 feature `std-fs` 打开）两个都在；默认 `cargo test
//! --workspace` 里本文件不编（`wasm` 默认关）。跑法：
//! `cargo test -p cordis-runtime --features wasm --test wasm_smoke`。

#![cfg(all(feature = "wasm", feature = "std-fs"))]

mod support;

use std::rc::Rc;

use cordis_core::{Context, CordisError, ServiceKey};
use cordis_loader::entry::EntryOptions;
use cordis_loader::fs::{FileStore, MemoryFileStore};
use cordis_loader::loader::{Loader, LoaderPlugin, LOADER_KEY};
use cordis_loader::observer::EntryPhase;
use cordis_loader::tree::EntryTree;
use cordis_plugin_timer::{ManualClock, TimerDriver, TimerPlugin, TIMER_KEY};
use cordis_runtime::{
    yield_now, Runtime, RuntimeConfig, RuntimeHandle, WasmConfig, WasmHost, WASM_SERVICE,
};
use cordis_wasm::{
    bind_event, reload_entry_with_rollback, Contract, InstancePhase, TimerPort, TimerServicePort,
    WasmRegistry,
};
use serde_json::{json, Value};

use support::{drive, RecordingSink};

// ---------- fixture ----------

const HELLO_MANIFEST: &str = include_str!("../../cordis-wasm/tests/fixtures/hello/manifest.yaml");
const HELLO_WASM: &[u8] = include_bytes!("../../cordis-wasm/tests/fixtures/hello/hello.wasm");

const PROVIDER_MANIFEST: &str =
    include_str!("../../cordis-wasm/tests/fixtures/greeter-provider/manifest.yaml");
const PROVIDER_WASM: &[u8] =
    include_bytes!("../../cordis-wasm/tests/fixtures/greeter-provider/greeter_provider.wasm");

const NEW_MANIFEST: &str =
    include_str!("../../cordis-wasm/tests/fixtures/reload-provider/manifest.yaml");
const NEW_WASM: &[u8] =
    include_bytes!("../../cordis-wasm/tests/fixtures/reload-provider/reload_provider.wasm");

const TRAP_MANIFEST: &str =
    include_str!("../../cordis-wasm/tests/fixtures/reload-trap/manifest.yaml");
const TRAP_WASM: &[u8] =
    include_bytes!("../../cordis-wasm/tests/fixtures/reload-trap/reload_trap.wasm");

// ---------- 第 3 步的两张宿主表 ----------

bind_event!(pub HELLO_PING: "hello/ping" => "hello-ping": u32);
bind_event!(pub HELLO_PONG: "hello/pong" => "hello-pong": String);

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

/// 示例服务接口的全名。
const GREETER: &str = "cordis:plugin-services/greeter@0.1.0";
/// 两条 entry 的 id。
const HELLO_ENTRY: &str = "hello";
const GREETER_ENTRY: &str = "greeter";
/// 树根（entry 的 `./hello` / `./greeter` 相对它解析）。
const BASE_URL: &str = "/plugins/cordis.example.yaml";

/// 等一条 entry 收敛（loader 的在飞任务清空 + 相位落定），返回相位与错误。
fn settle_entry(handle: &RuntimeHandle, loader: &Loader, id: &str) -> (EntryPhase, Option<String>) {
    drive(handle, loader.await_ready());
    let mut snapshot = loader.entry(id).expect("the entry exists");
    for _ in 0..64 {
        if matches!(
            snapshot.phase(),
            EntryPhase::Active | EntryPhase::Failed | EntryPhase::Disabled
        ) {
            break;
        }
        drive(handle, yield_now());
        snapshot = loader.entry(id).expect("the entry exists");
    }
    (snapshot.phase(), snapshot.error().map(str::to_owned))
}

/// 宿主侧的类型化 greeter 代理（`ctx.get` 拿到绑定表登记的那一份）。
fn greeter_key() -> ServiceKey<GreeterProxy> {
    ServiceKey::new(GREETER)
}

/// 调一次 greeter 服务（第 7 / 8 步的判据：返回值里能读出是哪一版在服务）。
fn greet_host(root: &Context, who: &str) -> Result<String, CordisError> {
    let proxy = root.get(&greeter_key()).ok_or_else(|| {
        CordisError::new(
            cordis_core::ErrorCode::Internal,
            "wasm_smoke: the greeter proxy is not in the service table",
        )
    })?;
    Greeter::greet(&*proxy, who.to_owned()).map_err(|message| {
        CordisError::new(
            cordis_core::ErrorCode::Internal,
            format!("wasm_smoke: greet failed: {message}"),
        )
    })
}

/// `9.3 九步的 smoke：`cargo test -p cordis-runtime --features wasm --test wasm_smoke`。
#[test]
fn wasm_host_nine_steps_activate_hot_swap_and_shut_down_cleanly() {
    // 1. 建 Runtime + 内存日志 sink（`9.3 第 1 步）。
    let runtime = Runtime::builder(RuntimeConfig::default())
        .build()
        .expect("build the runtime");
    let handle = runtime.handle();
    let root: Context = runtime.root_context();
    let sink = Rc::new(RecordingSink::new());
    root.install_log_sink(sink.clone());

    // 2. 建 WasmHost（第 2 步：热换路径不推 epoch，auto_tick 关掉）。
    let host = WasmHost::new(WasmConfig::default());

    // 4. 装 wasm 服务插件（第 4 步）。
    let wasm_service = root
        .plugin(host.host_plugin(), Value::Null)
        .expect("install the wasm service plugin");
    drive(&handle, wasm_service.await_settled()).expect("the wasm service plugin activates");

    // 3′. TimerPort 的宿主实现（第 3 步的第三个注入物）：手控时钟 → TimerPlugin → TimerServicePort。
    let clock: Rc<ManualClock> = Rc::new(ManualClock::new());
    let driver: Rc<dyn TimerDriver> = clock;
    let timer_fiber = root
        .plugin(TimerPlugin::new(driver), Value::Null)
        .expect("install the timer plugin");
    drive(&handle, timer_fiber.await_settled()).expect("the timer plugin activates");
    let timer_service = root.get(&TIMER_KEY).expect("the timer service is provided");
    let timer_port: Rc<dyn TimerPort> = Rc::new(TimerServicePort::new(timer_service.clone()));

    // 5. 内存 store + 契约（第 3 步的两张表 + TimerPort）+ WasmResolver → LoaderPlugin。
    let store = Rc::new(MemoryFileStore::new());
    store.set_file("/plugins/hello/manifest.yaml", HELLO_MANIFEST);
    store.set_file_bytes("/plugins/hello/hello.wasm", HELLO_WASM.to_vec());
    store.set_file("/plugins/greeter/manifest.yaml", PROVIDER_MANIFEST);
    store.set_file_bytes(
        "/plugins/greeter/greeter_provider.wasm",
        PROVIDER_WASM.to_vec(),
    );
    let contract = Rc::new(
        Contract::builder()
            .event(HELLO_PING)
            .event(HELLO_PONG)
            .service(GREETER_BINDING)
            .timer(timer_port)
            .build(),
    );
    let store_dyn: Rc<dyn FileStore> = store.clone();
    let resolver = host.resolver(Rc::clone(&store_dyn), contract);
    let loader_fiber = root
        .plugin(
            LoaderPlugin::new(store_dyn, resolver),
            json!({ "base_url": BASE_URL }),
        )
        .expect("install the loader plugin");
    drive(&handle, loader_fiber.await_settled()).expect("the loader plugin activates");
    let loader = root
        .get(&LOADER_KEY)
        .expect("the loader service is provided");
    let tree: EntryTree = loader.entry_tree().clone();

    // 6. 建 entry 树（第 6 步）：./hello（helloworld）与 ./greeter（服务接口）。
    for (id, name) in [(HELLO_ENTRY, "./hello"), (GREETER_ENTRY, "./greeter")] {
        let options = EntryOptions::from_json(&json!({ "id": id, "name": name }));
        let created = drive(&handle, tree.create(options, None, None)).expect("create the entry");
        assert_eq!(created, id, "entry id 按配置行的 id");
    }

    // 7. 等收敛（第 7 步）：两条都 Active；sink 里有 helloworld；服务由 0.1.0 提供。
    let (hello_phase, hello_error) = settle_entry(&handle, &loader, HELLO_ENTRY);
    assert_eq!(
        hello_phase,
        EntryPhase::Active,
        "./hello 要激活成功（error: {hello_error:?}）"
    );
    let (greeter_phase, greeter_error) = settle_entry(&handle, &loader, GREETER_ENTRY);
    assert_eq!(
        greeter_phase,
        EntryPhase::Active,
        "./greeter 要激活成功（error: {greeter_error:?}）"
    );
    let helloworld = sink
        .messages()
        .into_iter()
        .filter(|message| message == "hello: helloworld")
        .count();
    assert_eq!(
        helloworld, 1,
        "第 7 步：终端（内存 sink）出现 helloworld 恰好一次"
    );
    let first_greeting = greet_host(&root, "host").expect("the greeter service answers");
    assert_eq!(first_greeting, "hello host", "第 7 步：旧版 0.1.0 在服务");
    println!("== 第 7 步：./hello phase = active / ./greeter phase = active / 服务 = {first_greeting} ==");

    // 8. 热换（第 8 步）：换 0.2.0 → 服务由新版提供；再换 0.3.0（start trap）→ 旧版仍在服务、
    //    错误可见。
    store.set_file("/plugins/greeter/manifest.yaml", NEW_MANIFEST);
    store.set_file_bytes("/plugins/greeter/reload_provider.wasm", NEW_WASM.to_vec());
    let report = drive(&handle, reload_entry_with_rollback(&tree, GREETER_ENTRY))
        .expect("hot swap to 0.2.0");
    assert!(report.ok, "新版本（0.2.0）激活成功：{report:?}");
    assert!(!report.restored, "成功换版不走装回：{report:?}");
    assert_eq!(report.to, EntryPhase::Active, "热换后 entry 仍 Active");
    assert_eq!(report.from, EntryPhase::Active, "热换前 entry 是 Active");
    assert_eq!(report.name, "greeter-provider", "报告里的插件名是旧清单名");
    assert!(report.error.is_none(), "成功换版没有错误面：{report:?}");
    let swap_greeting = greet_host(&root, "host").expect("the swapped service answers");
    assert_eq!(
        swap_greeting, "hello host from 0.2.0",
        "第 8 步：服务由新版提供（返回值里读出 0.2.0）"
    );
    println!(
        "== 第 8 步：热换 0.2.0 → ok={} restored={}；服务 = {swap_greeting} ==",
        report.ok, report.restored
    );

    store.set_file("/plugins/greeter/manifest.yaml", TRAP_MANIFEST);
    store.set_file_bytes("/plugins/greeter/reload_trap.wasm", TRAP_WASM.to_vec());
    let report = drive(&handle, reload_entry_with_rollback(&tree, GREETER_ENTRY))
        .expect("hot swap to 0.3.0");
    assert!(!report.ok, "0.3.0 的 start trap → 换版失败：{report:?}");
    assert!(report.restored, "失败后旧版装回成功：{report:?}");
    assert_eq!(report.to, EntryPhase::Active, "装回之后 entry 回到 Active");
    let error = report.error.as_ref().expect("失败的热换有错误面");
    assert_eq!(error.code.as_str(), "wasm.reload", "错误面是 wasm.reload");
    assert!(
        error.message.contains("wasm.trap") && error.message.contains("restored=true"),
        "错误消息带根因码与 restored=：{}",
        error.message
    );
    let rollback_greeting = greet_host(&root, "host").expect("the old service still answers");
    assert_eq!(
        rollback_greeting, swap_greeting,
        "第 8 步：新版本起不来 → 旧版（0.2.0）继续服务"
    );
    println!(
        "== 第 8 步：热换 0.3.0（start trap）→ ok={} restored={}；旧版仍在服务 = {rollback_greeting}；错误 = {} ==",
        report.ok,
        report.restored,
        error.code.as_str()
    );
    // 热换的日志行（`10.2「热换」一行）：成功一条 info、失败一条 warn。
    let reload_logs = sink
        .messages()
        .into_iter()
        .filter(|message| message.starts_with("name=greeter-provider from="))
        .collect::<Vec<_>>();
    assert_eq!(
        reload_logs,
        vec![
            "name=greeter-provider from=active to=active ok=true restored=false".to_string(),
            "name=greeter-provider from=active to=active ok=false restored=true".to_string(),
        ],
        "`10.2 的「热换」日志：两次各一行"
    );

    // 观察面：wasm 服务（注册表快照）——走服务表读，证明观察面在服务里。
    let registry = root
        .service(WASM_SERVICE)
        .and_then(|value| value.downcast_ref::<WasmRegistry>().cloned())
        .expect("the wasm service is available");
    let active_before_shutdown = registry
        .snapshot()
        .iter()
        .filter(|entry| entry.phase == InstancePhase::Active)
        .count();
    assert_eq!(
        active_before_shutdown, 2,
        "关停前两条实例都 Active（hello + 装回的 greeter 0.2.0）"
    );

    // 9. 关停（第 9 步）：根 fiber 卸载 → 注册表无 Active、内核侧四类登记为 0。
    drive(&handle, handle.shutdown());
    let active_instances = registry
        .snapshot()
        .iter()
        .filter(|entry| entry.phase == InstancePhase::Active)
        .count();
    let wasm_service_left = usize::from(root.service(WASM_SERVICE).is_some());
    let event_hooks = root.event_hook_count();
    let timer_pending = timer_service.ledger().pending;
    let root_effects = root.fiber().effects().len();
    let dangling: Vec<String> = tree
        .entries()
        .iter()
        .filter(|entry| {
            entry
                .fiber()
                .is_some_and(|fiber| !fiber.effects().is_empty())
        })
        .map(|entry| entry.id().to_owned())
        .collect();
    println!(
        "== 第 9 步：Active 实例 = {active_instances} / wasm 服务 = {wasm_service_left} / event hooks = {event_hooks} / timer pending = {timer_pending} / root effects = {root_effects} =="
    );
    assert_eq!(active_instances, 0, "关停后 wasm 注册表里没有 Active 实例");
    assert_eq!(wasm_service_left, 0, "wasm 服务随 wasm 服务插件卸载退表");
    assert_eq!(event_hooks, 0, "内核侧事件监听为 0");
    assert_eq!(timer_pending, 0, "内核侧还挂着的定时器为 0");
    assert_eq!(root_effects, 0, "根 fiber 名下 effect 为 0");
    assert!(
        dangling.is_empty(),
        "entry 的 fiber 不留 effect：{dangling:?}"
    );
    assert!(
        !sink
            .messages()
            .iter()
            .any(|message| message.contains("wasm.stopped")),
        "关停没有撞上 wasm.stopped"
    );
    // 两条 entry 的 fiber 都已 Disposed。
    for id in [HELLO_ENTRY, GREETER_ENTRY] {
        let entry = tree.resolve(id).expect("the entry exists");
        let fiber = entry.fiber().expect("the entry has a fiber");
        assert_eq!(
            fiber.state(),
            cordis_core::FiberState::Disposed,
            "{id} 的 fiber 应当 Disposed"
        );
    }
}
