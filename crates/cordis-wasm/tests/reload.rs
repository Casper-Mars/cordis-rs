//! M4 / T9 的热换与回滚用例（AC-08 / W-M4-08a · b；方案 §8.6、§9.3 第 8 步）。
//!
//! | 用例 | 判定（AC / W 行） | 判据 |
//! | --- | --- | --- |
//! | `w_m4_08a_hot_swap_switches_to_the_new_version_and_disposes_the_old_instance` | AC1（W-M4-08a） | 换一个 `version` 变了的新版本（0.1.0 → 0.2.0，新组件字节）→ `reload_entry_with_rollback` 之后：服务由**新版**提供（`greet` 的回应里带 0.2.0，调用计数从 0 起 = 新实例）、账本旧条目 Disposed（0.1.0）与新条目 Active（0.2.0）、旧实例清理记录（`phase=Disposed` 的卸载日志）**恰好 1 条**、§10.2 的热换日志一行 `ok=true restored=false` |
//! | `w_m4_08b_activation_failure_restores_the_old_version_and_reports_wasm_reload` | AC2（W-M4-08b） | 新版 `start` 里 trap（0.3.0）→ 旧版本继续服务（回应是旧版格式、服务表里还是旧版代理）、错误可见（wasm.reload + 根因 wasm.trap，`details` 带 `root:` / `restored: true`，热换日志一行 `ok=false restored=true`）、旧实例没被清掉（装回的旧版实例 Active、`phase=Disposed` 清理记录**不多一条**：仍只有 1 条） |
//! | `w_m4_08b_resolve_failures_leave_the_old_instance_untouched` | AC3 | 解析期就失败（缺接口 / 版本不兼容 / 字节坏）→ 旧实例**一个字段没动**：清单（同一份工厂，旧 manifest）、服务（同一实例的状态继续累加）、effect（fiber 名下 effect 清单不变）、账本（`snapshot()` 逐字段相等，不多条目）都不动；错误是解析器的根因（消息里带 wasm.api_version / wasm.interface_missing / wasm.artifact，`details` 带 `entry: reload` / `stage: resolve` —— 评审 minor 2），热换日志 `ok=false restored=false` |
//! | `w_m4_08b_a_failed_restore_only_warns_and_leaves_an_observable_failed_entry` | AC4 | 装回也失败 → 只告警（热换那行 warn + 一条 `reload restore failed` warn；第二次失败不进 `error`）、不 panic、不半卸载（entry 停在 Failed、有 fiber 句柄、错误可见、服务退表、账本里旧条目 Disposed / 陷阱版 Failed）；错误仍是第一次的根因（wasm.reload + wasm.trap + `restored=false`） |
//! | `w_m4_08b_an_entry_without_a_prior_factory_reports_wasm_reload_without_trying_to_restore` | AC3 / AC4 的边角（评审 minor 5） | 没有旧工厂的行（首装就在解析期失败 → entry 是 `Failed` 残行、无 fiber、`current_factory() == None`）不试装回：照常报 `wasm.reload`（根因 `wasm.trap` + `restored=false`）、打热换 warn 行（`name` 退回 entry 的 `name` 选项），**不**调 `reload_entry_with`、**不**产生 `reload restore failed` 告警、不 panic；账本只有新版那一条 Failed |
//! | `w_m4_08b_a_failed_entry_with_a_resolve_failure_reports_a_neutral_wasm_reload` | AC3 的边界（评审 minor 1） | `Failed` 残行（有旧工厂）上再撞解析期失败：loader 的 `to` 仍是 `Failed` → 走一次装回（装回也失败）；错误面是 `wasm.reload` 但措辞**中性**（`failed: `，不写 `failed to activate`），根因码 `wasm.api_version` 在消息里、`details` 带 `entry:` / `root: internal` / `restored: false`；热换 warn 行 `from=failed to=failed` + 一条 `reload restore failed` warn；账本 3 条都停在 Disposed / Failed |
//!
//! **被测件是真组件**：`guest/greeter_provider`（旧版 0.1.0）、`guest/reload_provider`（新版 0.2.0，
//! 回应带版本标记）、`guest/reload_trap`（0.3.0，`start` 里 trap）、`guest/dyn_consumer`（「缺接口」那个
//! 形状的组件：import 宿主绑定表不认识的动态服务接口）。fixture 取 `crates/cordis-wasm/tests/fixtures/`。
//!
//! **热换走的入口全是既有件**：`EntryTree::reload_entry` / `reload_entry_with` / `Entry::current_factory`
//! （loader API-26，一个字没改）；`cordis_wasm::reload_entry_with_rollback` 只是把 §8.6 的第 5 / 6 步
//! （装回 + wasm.reload + §10.2 日志）串起来，不新造 swap 入口（git diff 里 `crates/cordis-loader` 与
//! `crates/cordis-plugin-hmr` 无改动）。
//!
//! **接线顺序照 §9.3**（第 2 / 4 / 5 / 6 步）：`WasmHost`（`auto_tick = None`，不用手动推进 epoch）→
//! `WasmResolver` + `LoaderPlugin` → 一条 `name: ./greeter-provider` 的 entry → 换产物 → 热换。
//! 热换的失败路径**不走 §8.5 的延后 restart**（新版激活失败是 `apply` 返回错、装回是另一次 `apply`），
//! 所以 T8 的「延后 restart 只有下一次进 guest 才兑现」这条边界在换版场景上不构成依赖（口径见
//! `docs/test-baseline.md` §4.17）。
use std::cell::{Cell, RefCell};
use std::future::Future;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::{
    Context, CordisError, ErrorCode, Fiber, FiberState, LogLevel, LogRecord, LogSink, ServiceKey,
};
use cordis_loader::entry::{Entry, EntryOptions};
use cordis_loader::fs::{FileStore, MemoryFileStore};
use cordis_loader::loader::{LoaderPlugin, LOADER_KEY};
use cordis_loader::observer::EntryPhase;
use cordis_loader::resolve::PluginFactory;
use cordis_loader::tree::EntryTree;
use cordis_wasm::{
    reload_entry_with_rollback, Contract, InstancePhase, InstanceSnapshot, ReloadReport,
    WasmConfig, WasmHost, WasmRegistry,
};
use serde_json::{json, Value};

/// 宿主侧的 greeter trait（与 `tests/services.rs` / `tests/failures.rs` 同一份）。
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
/// 热换的那条 entry 的 id 与配置名（`name` 是相对 `base_url` 的 specifier）。
const ENTRY_ID: &str = "reload";
const ENTRY_NAME: &str = "./greeter-provider";
/// 插件目录在 `MemoryFileStore` 里的键前缀（`base_url = /plugins/cordis.yml` 时的相对解析结果）。
const ENTRY_DIR: &str = "/plugins/greeter-provider";

/// `guest/greeter_provider`（旧版 0.1.0：类型化服务提供方）。
const PROVIDER_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/greeter-provider/manifest.yaml"
));
const PROVIDER_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/greeter-provider/greeter_provider.wasm"
));

/// `guest/reload_provider`（新版 0.2.0：同一接口、同一清单名，`greet` 的回应带 `from 0.2.0`）。
const NEW_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/reload-provider/manifest.yaml"
));
const NEW_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/reload-provider/reload_provider.wasm"
));

/// `guest/reload_trap`（0.3.0：`start` 里 trap → 激活期 `wasm.trap`）。
const TRAP_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/reload-trap/manifest.yaml"
));
const TRAP_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/reload-trap/reload_trap.wasm"
));

/// `guest/dyn_consumer`（「缺接口」那个形状的组件：import `cordis:plugin-dyn/counter@0.1.0`，
/// 宿主绑定表里没有它 → `dynamic_services = false` 时加载前 `wasm.interface_missing`）。
const CONSUMER_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/dyn-consumer/manifest.yaml"
));
const CONSUMER_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/dyn-consumer/dyn_consumer.wasm"
));

/// 最小的单线程驱动（同 `tests/failures.rs` / loader 的重载用例）。
fn block_on<F: Future>(future: F) -> F::Output {
    let waker = Waker::noop();
    let mut task = TaskContext::from_waker(waker);
    let mut future = pin!(future);
    for _ in 0..200_000 {
        if let Poll::Ready(value) = future.as_mut().poll(&mut task) {
            return value;
        }
    }
    panic!("block_on: the future did not settle within 200000 polls");
}

/// 内存日志 sink（只记 `LogRecord`，不推 epoch：热换的失败路径不依赖延后 restart）。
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

    fn records_matching(&self, needle: &str) -> Vec<LogRecord> {
        self.records
            .borrow()
            .iter()
            .filter(|record| record.message.contains(needle))
            .cloned()
            .collect()
    }

    fn count_matching(&self, needle: &str) -> usize {
        self.messages_matching(needle).len()
    }
}

impl LogSink for RecordingSink {
    fn log(&self, record: &LogRecord) {
        self.records.borrow_mut().push(record.clone());
    }
}

/// 把 entry 的 fiber 驱动到收敛（失败也返回：调用方自己判状态）。
fn settle(tree: &EntryTree, id: &str) {
    let entry = tree.resolve(id).expect("the entry exists");
    if let Some(fiber) = entry.fiber() {
        let _ = block_on(fiber.await_settled());
    }
}

/// 一次热换的现场：根上下文（装内存 sink）+ `WasmHost` + 契约（greeter 绑定）+ `LoaderPlugin` +
/// 一条 `name: ./greeter-provider` 的 entry（初始已装好旧版 0.1.0、已收敛）。
struct Harness {
    sink: Rc<RecordingSink>,
    host: Rc<WasmHost>,
    root: Context,
    store: Rc<MemoryFileStore>,
    tree: EntryTree,
    #[allow(dead_code)]
    loader_fiber: Fiber,
}

impl Harness {
    /// 按 §9.3 第 2 / 4 / 5 / 6 步接线；`dynamic_services` 默认开着（「缺接口」那条用例单独关）。
    fn new(dynamic_services: bool) -> Self {
        Self::build(
            dynamic_services,
            PROVIDER_MANIFEST,
            "greeter_provider.wasm",
            PROVIDER_WASM,
        )
    }

    /// 用给定的初始产物建现场（「首装就失败 → entry 是 `Failed` 残行、没有旧工厂」那条用例要换初始
    /// 产物）。
    fn with_initial_artifact(manifest: &str, entry_file: &str, wasm: &[u8]) -> Self {
        Self::build(true, manifest, entry_file, wasm)
    }

    fn build(dynamic_services: bool, manifest: &str, entry_file: &str, wasm: &[u8]) -> Self {
        let sink = RecordingSink::new();
        let root = Context::root();
        root.install_log_sink(sink.clone());
        let host = WasmHost::new(WasmConfig {
            dynamic_services,
            ..WasmConfig::default()
        });
        let store = Rc::new(MemoryFileStore::new());
        store.set_file(format!("{ENTRY_DIR}/manifest.yaml"), manifest);
        store.set_file_bytes(format!("{ENTRY_DIR}/{entry_file}"), wasm.to_vec());
        let contract = Rc::new(Contract::builder().service(GREETER_BINDING).build());
        let store_dyn: Rc<dyn FileStore> = store.clone();
        let resolver = host.resolver(Rc::clone(&store_dyn), contract);
        let loader_fiber = root
            .plugin(
                LoaderPlugin::new(store_dyn, resolver),
                json!({ "base_url": "/plugins/cordis.yml" }),
            )
            .expect("install the loader plugin");
        block_on(loader_fiber.await_settled()).expect("the loader plugin activates");
        let loader = root
            .get(&LOADER_KEY)
            .expect("the loader service is provided");
        let tree = loader.entry_tree().clone();
        let id = block_on(tree.create(
            EntryOptions::from_json(&json!({ "id": ENTRY_ID, "name": ENTRY_NAME })),
            None,
            None,
        ))
        .expect("create the entry");
        assert_eq!(id, ENTRY_ID);
        settle(&tree, ENTRY_ID);
        Self {
            sink,
            host,
            root,
            store,
            tree,
            loader_fiber,
        }
    }

    fn entry(&self) -> Rc<Entry> {
        self.tree.resolve(ENTRY_ID).expect("the entry exists")
    }

    fn registry(&self) -> WasmRegistry {
        self.host.registry()
    }

    /// 宿主侧的类型化代理（ctx.get 走服务表，与 `tests/failures.rs` 同一写法）。
    fn proxy(&self) -> Rc<GreeterProxy> {
        self.root
            .get(&ServiceKey::<GreeterProxy>::new(GreeterProxy::SERVICE_NAME))
            .expect("the greeter proxy is in the service table")
    }

    /// 换掉插件目录里的清单与组件字节（热换的「换文件」动作：同一路径上的内容变了）。
    fn replace_artifact(&self, manifest: &str, entry_file: &str, wasm: &[u8]) {
        self.store
            .set_file(format!("{ENTRY_DIR}/manifest.yaml"), manifest);
        self.store
            .set_file_bytes(format!("{ENTRY_DIR}/{entry_file}"), wasm.to_vec());
    }

    /// 断言初始状态：旧版 0.1.0 Active、服务可用。
    fn assert_old_version_active(&self) -> InstanceSnapshot {
        let entry = self.entry();
        assert_eq!(entry.phase(), EntryPhase::Active, "旧版 entry 要 Active");
        let fiber = entry.fiber().expect("旧版有 fiber");
        assert_eq!(fiber.state(), FiberState::Active, "旧版 fiber 要 Active");
        assert_eq!(fiber.name(), "greeter-provider");
        let ledger = self.registry().snapshot();
        assert_eq!(ledger.len(), 1, "初始只有旧版一条账本记录");
        assert_eq!(ledger[0].version, "0.1.0");
        assert_eq!(ledger[0].phase, InstancePhase::Active);
        assert_eq!(ledger[0].name, "greeter-provider");
        ledger[0].clone()
    }
}

/// 一条 entry 的「热换前状态」快照（AC3 的「一个字段没动」逐项比对它）。
struct Untouched {
    factory: Rc<dyn PluginFactory>,
    fiber: Fiber,
    effects: Vec<String>,
    ledger: Vec<InstanceSnapshot>,
    disposed_logs: usize,
    loaded_logs: usize,
}

fn capture_untouched(harness: &Harness) -> Untouched {
    let entry = harness.entry();
    let fiber = entry.fiber().expect("the old instance has a fiber");
    Untouched {
        factory: entry
            .current_factory()
            .expect("the old factory is recorded"),
        effects: fiber
            .effects()
            .into_iter()
            .map(|effect| effect.label().to_owned())
            .collect(),
        fiber,
        ledger: harness.registry().snapshot(),
        disposed_logs: harness.sink.count_matching("phase=Disposed"),
        loaded_logs: harness.sink.count_matching("version=0.1.0"),
    }
}

/// AC3 的逐条判据：清单 / 服务 / effect / 账本都不动，多出来的只有一条热换 warn 行。
fn assert_untouched(harness: &Harness, before: &Untouched, swap_warns: usize) {
    let entry = harness.entry();
    assert_eq!(entry.phase(), EntryPhase::Active, "旧实例还要 Active");
    assert_eq!(
        entry.snapshot().phase(),
        EntryPhase::Active,
        "观察面也要 Active"
    );
    assert_eq!(entry.snapshot().error(), None, "旧实例没失败过");
    // 清单：还是同一份工厂（旧 manifest 钉在工厂里），不换工厂。
    let factory = entry
        .current_factory()
        .expect("the old factory is still recorded");
    assert!(
        Rc::ptr_eq(&factory, &before.factory),
        "旧工厂（清单）一个字段没动：还是重装前那一份"
    );
    // fiber 身份与 effect 清单：一次都没卸过、没重挂。
    let fiber = entry.fiber().expect("the old fiber is still there");
    assert!(
        fiber.same_fiber(&before.fiber),
        "旧实例的 fiber 还是同一条（没卸、没重挂）"
    );
    assert_eq!(
        fiber.uid(),
        before.fiber.uid(),
        "fiber uid 不变（同一实例）"
    );
    let effects: Vec<String> = fiber
        .effects()
        .into_iter()
        .map(|effect| effect.label().to_owned())
        .collect();
    assert_eq!(effects, before.effects, "fiber 名下的 effect 清单不变");
    // 账本：逐字段相等（不多条目、统计不动）。
    assert_eq!(
        harness.registry().snapshot(),
        before.ledger,
        "账本一个字段没动（不多条目、相位/统计都不变）"
    );
    // 日志：没有多一条卸载、没有多一条装载成功；热换那行 warn 各多一条。
    assert_eq!(
        harness.sink.count_matching("phase=Disposed"),
        before.disposed_logs,
        "没卸旧实例：卸载日志不多一条"
    );
    assert_eq!(
        harness.sink.count_matching("version=0.1.0"),
        before.loaded_logs,
        "没重装成功：装载成功日志不多一条"
    );
    let swaps: Vec<LogRecord> = harness.sink.records_matching("restored=");
    assert_eq!(
        swaps.len(),
        swap_warns,
        "每次解析期失败恰好打一条热换日志：{:?}",
        swaps
            .iter()
            .map(|record| &record.message)
            .collect::<Vec<_>>()
    );
    let last = swaps.last().expect("a hot-swap log line");
    assert_eq!(last.level, LogLevel::Warn, "解析期失败打 warn");
    assert_eq!(last.name, "wasm", "§10.2 热换那行的门面固定 wasm");
    assert_eq!(
        last.message, "name=greeter-provider from=active to=active ok=false restored=false",
        "热换日志字段齐（name / from / to / ok / restored）"
    );
}

/// AC1（W-M4-08a）：成功换版 —— 服务由新版提供、旧实例清理记录 1 条、账本旧条目 Disposed 与新条目
/// Active。
#[test]
fn w_m4_08a_hot_swap_switches_to_the_new_version_and_disposes_the_old_instance() {
    let harness = Harness::new(true);
    let old = harness.assert_old_version_active();
    let old_id = old.id;
    let old_fiber = harness.entry().fiber().expect("the old fiber");
    let old_uid = old_fiber.uid();

    // 旧版服务可用：问候是旧版格式（不带版本标记），调用计数 1。
    assert_eq!(
        harness.proxy().greet("host".to_string()),
        Ok("hello host".to_string())
    );
    assert_eq!(harness.proxy().calls(), Ok(1));

    // 换版：清单 version 0.1.0 → 0.2.0 + 新组件字节（同一路径上换文件）。
    harness.replace_artifact(NEW_MANIFEST, "reload_provider.wasm", NEW_WASM);
    let report: ReloadReport = block_on(reload_entry_with_rollback(&harness.tree, ENTRY_ID))
        .expect("the helper returns a report");
    assert_eq!(report.id, ENTRY_ID);
    assert_eq!(report.name, "greeter-provider");
    assert_eq!(report.from, EntryPhase::Active);
    assert_eq!(report.to, EntryPhase::Active);
    assert!(report.ok, "新版本激活成功：{report:?}");
    assert!(!report.restored, "没走装回：{report:?}");
    assert_eq!(report.error, None, "成功没有错误面");

    // 服务由**新版**提供：回应里带 0.2.0（服务自证身份）；调用计数从 0 起（新实例，不是旧实例的状态）。
    assert_eq!(harness.proxy().calls(), Ok(0), "新实例的计数从 0 起");
    assert_eq!(
        harness.proxy().greet("host".to_string()),
        Ok("hello host from 0.2.0".to_string()),
        "服务由新版提供（回应带 0.2.0）"
    );
    assert_eq!(harness.proxy().calls(), Ok(1));

    // 账本：旧条目 Disposed（0.1.0）、新条目 Active（0.2.0）；产物指纹跟着变。
    let ledger = harness.registry().snapshot();
    assert_eq!(ledger.len(), 2, "账本多了一条新版本记录");
    assert_eq!(ledger[0].id, old_id);
    assert_eq!(ledger[0].version, "0.1.0");
    assert_eq!(
        ledger[0].phase,
        InstancePhase::Disposed,
        "旧条目要 Disposed"
    );
    assert_eq!(ledger[1].version, "0.2.0", "版本号可查");
    assert_eq!(ledger[1].phase, InstancePhase::Active, "新条目要 Active");
    assert_ne!(
        ledger[0].artifact, ledger[1].artifact,
        "换的是新组件（产物指纹变了）"
    );
    assert_eq!(
        ledger[1].artifact,
        cordis_wasm::artifact_fingerprint(NEW_WASM)
    );

    // 旧实例清理记录 1 条（§10.2 的卸载那一行：phase=Disposed，带清了几条 guest 清理）。
    let unloads = harness.sink.messages_matching("phase=Disposed");
    assert_eq!(unloads.len(), 1, "旧实例清理记录恰好 1 条：{unloads:?}");
    assert!(
        unloads[0].contains(&format!(
            "name=greeter-provider instance={} phase=Disposed",
            old_id.get()
        )),
        "卸载日志是旧实例那一条：{}",
        unloads[0]
    );

    // 树的观察面：新 fiber 是另一条（旧实例真的被换掉了）、entry Active 无错。
    let entry = harness.entry();
    assert_eq!(entry.phase(), EntryPhase::Active);
    assert_eq!(entry.snapshot().error(), None);
    let new_fiber = entry.fiber().expect("the new fiber");
    assert_eq!(new_fiber.state(), FiberState::Active);
    assert_ne!(new_fiber.uid(), old_uid, "装的是新实例（另一条 fiber）");

    // §10.2 的热换日志一行：name / from / to / ok / restored。
    let swaps = harness.sink.records_matching("restored=");
    assert_eq!(swaps.len(), 1, "热换恰好一条日志");
    assert_eq!(swaps[0].level, LogLevel::Info, "成功那趟打 info");
    assert_eq!(swaps[0].name, "wasm");
    assert_eq!(
        swaps[0].message,
        "name=greeter-provider from=active to=active ok=true restored=false"
    );
}

/// AC2（W-M4-08b）：新版激活失败（start 里 trap）→ 旧版本继续服务、错误可见（wasm.reload + 根因）、
/// 旧实例没被清掉（清理记录不多一条）。
#[test]
fn w_m4_08b_activation_failure_restores_the_old_version_and_reports_wasm_reload() {
    let harness = Harness::new(true);
    let old = harness.assert_old_version_active();
    let old_id = old.id;

    // 旧版服务可用：回应是旧版格式，计数 1。
    assert_eq!(
        harness.proxy().greet("host".to_string()),
        Ok("hello host".to_string())
    );
    assert_eq!(harness.proxy().calls(), Ok(1));

    // 换版：清单 version 0.3.0 + start 里 trap 的组件（解析期全过，失败只在激活期）。
    harness.replace_artifact(TRAP_MANIFEST, "reload_trap.wasm", TRAP_WASM);
    let report = block_on(reload_entry_with_rollback(&harness.tree, ENTRY_ID))
        .expect("the helper returns a report");
    assert_eq!(report.id, ENTRY_ID);
    assert_eq!(report.name, "greeter-provider");
    assert_eq!(report.from, EntryPhase::Active);
    assert_eq!(report.to, EntryPhase::Active, "装回成功：最终观察态 Active");
    assert!(!report.ok, "新版本没激活成功");
    assert!(report.restored, "旧版本装回成功");

    // 错误可见：wasm.reload + 根因（wasm.trap）+ restored=true。
    let error = report.error.clone().expect("the reload error");
    assert_eq!(error.code, ErrorCode::WasmReload);
    assert_eq!(error.code.as_str(), "wasm.reload");
    assert!(
        error.message.contains("wasm.trap"),
        "错误带根因码 wasm.trap：{}",
        error.message
    );
    assert!(
        error.message.contains("restored=true"),
        "错误带旧版本是否装回成功：{}",
        error.message
    );
    assert!(
        error.message.contains("greeter-provider") && error.message.contains(ENTRY_ID),
        "消息带插件名与 entry id：{}",
        error.message
    );
    assert!(
        error
            .details
            .iter()
            .any(|detail| detail == "root: wasm.trap"),
        "details 带根因码：{:?}",
        error.details
    );
    assert!(
        error
            .details
            .iter()
            .any(|detail| detail == "restored: true"),
        "details 带 restored：{:?}",
        error.details
    );

    // 旧版本继续服务：回应还是旧版格式（不带 0.2.0 / 0.3.0），计数从 0 起（装回的是旧版本的新实例）。
    assert_eq!(
        harness.proxy().calls(),
        Ok(0),
        "装回的旧版本实例计数从 0 起"
    );
    assert_eq!(
        harness.proxy().greet("host".to_string()),
        Ok("hello host".to_string()),
        "旧版本继续服务"
    );
    assert_eq!(harness.proxy().calls(), Ok(1));

    // 账本：旧条目 Disposed（0.1.0）、失败的新版 Failed（0.3.0，错误是 wasm.trap）、装回的旧版 Active。
    let ledger = harness.registry().snapshot();
    assert_eq!(ledger.len(), 3, "旧 + 失败的新版 + 装回的旧版");
    assert_eq!(ledger[0].id, old_id);
    assert_eq!(ledger[0].version, "0.1.0");
    assert_eq!(ledger[0].phase, InstancePhase::Disposed);
    assert_eq!(ledger[1].version, "0.3.0");
    assert_eq!(
        ledger[1].phase,
        InstancePhase::Failed,
        "新版停在 Failed（错误可见）"
    );
    assert_eq!(
        ledger[1].error.as_ref().map(|error| error.code),
        Some(ErrorCode::WasmTrap),
        "失败实例的账本错误是根因 wasm.trap"
    );
    assert_eq!(ledger[2].version, "0.1.0");
    assert_eq!(ledger[2].phase, InstancePhase::Active, "装回的旧版 Active");

    // 旧实例没被清掉（清理记录不多一条）：phase=Disposed 仍只有 1 条（旧实例那一次卸载）；
    // 失败的新版停在 Failed、不落 Disposed 日志；装回的旧版实例还在服务、没有卸载记录。
    let unloads = harness.sink.messages_matching("phase=Disposed");
    assert_eq!(
        unloads.len(),
        1,
        "清理记录不多一条（仍只有旧实例那 1 条）：{unloads:?}"
    );
    assert!(
        unloads[0].contains(&format!(
            "name=greeter-provider instance={} phase=Disposed",
            old_id.get()
        )),
        "那 1 条是旧实例的卸载：{}",
        unloads[0]
    );
    let restored_id = ledger[2].id;
    assert!(
        unloads
            .iter()
            .all(|line| !line.contains(&format!("instance={}", restored_id.get()))),
        "装回的旧版实例没有被清掉"
    );

    // 内核面 / 树的观察面：entry Active、fiber Active、没有残留错误。
    let entry = harness.entry();
    assert_eq!(entry.phase(), EntryPhase::Active);
    assert_eq!(entry.snapshot().error(), None);
    let fiber = entry.fiber().expect("the restored fiber");
    assert_eq!(fiber.state(), FiberState::Active);
    assert_eq!(fiber.name(), "greeter-provider");

    // §10.2 的热换日志一行：ok=false restored=true（装回成功打 info）。
    let swaps = harness.sink.records_matching("restored=");
    assert_eq!(swaps.len(), 1, "热换恰好一条日志");
    assert_eq!(swaps[0].level, LogLevel::Info, "装回成功那趟打 info");
    assert_eq!(swaps[0].name, "wasm");
    assert_eq!(
        swaps[0].message,
        "name=greeter-provider from=active to=active ok=false restored=true"
    );
    // 装回成功时没有第二条 restore failed 告警。
    assert_eq!(harness.sink.count_matching("reload restore failed"), 0);
}

/// AC3：解析期就失败（缺接口 / 版本不兼容 / 字节坏）→ 旧实例一个字段没动（清单 / 服务 / effect / 账本
/// 都不动）。
#[test]
fn w_m4_08b_resolve_failures_leave_the_old_instance_untouched() {
    // ---------- 形状一：版本不兼容（wasm.api_version）与 形状二：字节坏（wasm.artifact） ----------
    let harness = Harness::new(true);
    harness.assert_old_version_active();
    assert_eq!(
        harness.proxy().greet("host".to_string()),
        Ok("hello host".to_string()),
        "旧版服务可用"
    );
    assert_eq!(harness.proxy().calls(), Ok(1));

    // 形状一：清单 api 范围不覆盖宿主契约（0.1.0）→ 加载前 wasm.api_version。
    let incompatible =
        PROVIDER_MANIFEST.replace(r#"api: ">=0.1.0 <0.2.0""#, r#"api: ">=0.2.0 <0.3.0""#);
    assert_ne!(incompatible, PROVIDER_MANIFEST, "清单里要有 api 那一行可改");
    let before = capture_untouched(&harness);
    harness.replace_artifact(&incompatible, "greeter_provider.wasm", PROVIDER_WASM);
    let report = block_on(reload_entry_with_rollback(&harness.tree, ENTRY_ID))
        .expect("the helper returns a report");
    assert_eq!(report.from, EntryPhase::Active);
    assert_eq!(
        report.to,
        EntryPhase::Active,
        "解析期失败：旧实例原样 Active"
    );
    assert!(!report.ok);
    assert!(!report.restored, "没卸旧实例，没有可装回的");
    let error = report.error.clone().expect("解析器那个根因错");
    assert!(
        error.message.contains("wasm.api_version"),
        "错误带根因码 wasm.api_version：{}",
        error.message
    );
    assert_eq!(
        error.code,
        ErrorCode::Internal,
        "解析期失败是 loader 的 internal 包装"
    );
    // 可机读面（minor 2）：与激活失败那条 `wasm.reload` 的形状对称 —— `entry:` + `stage: resolve`。
    assert!(
        error.details.iter().any(|detail| detail == "entry: reload"),
        "details 带 entry：{:?}",
        error.details
    );
    assert!(
        error
            .details
            .iter()
            .any(|detail| detail == "stage: resolve"),
        "details 带 stage: resolve：{:?}",
        error.details
    );
    assert_untouched(&harness, &before, 1);

    // 形状二：清单合法（version 0.2.0）但组件字节是坏 → 加载前 wasm.artifact。
    let before = capture_untouched(&harness);
    harness.replace_artifact(
        NEW_MANIFEST,
        "reload_provider.wasm",
        b"definitely not a wasm component",
    );
    let report = block_on(reload_entry_with_rollback(&harness.tree, ENTRY_ID))
        .expect("the helper returns a report");
    assert_eq!(report.to, EntryPhase::Active);
    assert!(!report.ok);
    assert!(!report.restored);
    let error = report.error.clone().expect("解析器那个根因错");
    assert!(
        error.message.contains("wasm.artifact"),
        "错误带根因码 wasm.artifact：{}",
        error.message
    );
    assert!(
        error.details.iter().any(|detail| detail == "entry: reload")
            && error
                .details
                .iter()
                .any(|detail| detail == "stage: resolve"),
        "details 带 entry + stage: resolve：{:?}",
        error.details
    );
    assert_untouched(&harness, &before, 2);

    // 服务仍未换过实例：计数接着累加（1 → 2），回应还是旧版格式。
    assert_eq!(
        harness.proxy().greet("still-old".to_string()),
        Ok("hello still-old".to_string())
    );
    assert_eq!(
        harness.proxy().calls(),
        Ok(2),
        "还是同一个旧实例（状态没被重置）"
    );

    // ---------- 形状三：缺接口（wasm.interface_missing） ----------
    // 宿主关掉动态桥（dynamic_services = false）：组件 import 了宿主绑定表不认识的服务接口 →
    // 加载前就拒（旧实例照样不碰）。旧版 greeter_provider 不受这个开关影响（它 export 的接口在
    // 宿主绑定表里、import 只有宿主接口）。
    let harness = Harness::new(false);
    harness.assert_old_version_active();
    assert_eq!(
        harness.proxy().greet("host".to_string()),
        Ok("hello host".to_string())
    );
    assert_eq!(harness.proxy().calls(), Ok(1));
    let before = capture_untouched(&harness);
    // dyn-consumer：import cordis:plugin-dyn/counter@0.1.0（宿主绑定表里没有）。
    harness.replace_artifact(CONSUMER_MANIFEST, "dyn_consumer.wasm", CONSUMER_WASM);
    let report = block_on(reload_entry_with_rollback(&harness.tree, ENTRY_ID))
        .expect("the helper returns a report");
    assert_eq!(report.from, EntryPhase::Active);
    assert_eq!(report.to, EntryPhase::Active);
    assert!(!report.ok);
    assert!(!report.restored);
    let error = report.error.clone().expect("解析器那个根因错");
    assert!(
        error.message.contains("wasm.interface_missing"),
        "错误带根因码 wasm.interface_missing：{}",
        error.message
    );
    assert!(
        error.message.contains("dynamic_services"),
        "消息说明原因（动态桥关掉）：{}",
        error.message
    );
    assert!(
        error.details.iter().any(|detail| detail == "entry: reload")
            && error
                .details
                .iter()
                .any(|detail| detail == "stage: resolve"),
        "details 带 entry + stage: resolve：{:?}",
        error.details
    );
    assert_untouched(&harness, &before, 1);
    // 旧实例仍在服务、状态接着累加。
    assert_eq!(
        harness.proxy().greet("host".to_string()),
        Ok("hello host".to_string())
    );
    assert_eq!(harness.proxy().calls(), Ok(2));
}

/// 只成功一次的工厂包装（「装回也失败」的确定性造法；手法同 M3 HMR `tests/h3.rs` 的 `flaky_factory`）：
/// 第一次 spawn 委派给真正的旧工厂（旧版本真的在跑），之后每次 spawn 直接回错。
struct FlakyFactory {
    inner: Rc<dyn PluginFactory>,
    spawns: Cell<u32>,
    fail_message: &'static str,
}

impl PluginFactory for FlakyFactory {
    fn spawn(&self, ctx: &Context, config: Value) -> Result<Fiber, CordisError> {
        let count = self.spawns.get();
        self.spawns.set(count + 1);
        if count == 0 {
            self.inner.spawn(ctx, config)
        } else {
            Err(CordisError::new(ErrorCode::Internal, self.fail_message))
        }
    }
}

/// AC4：装回也失败 → 只告警（M3 既有行为）、不 panic、不半卸载（旧实例仍在服务或明确停在可观察状态）。
#[test]
fn w_m4_08b_a_failed_restore_only_warns_and_leaves_an_observable_failed_entry() {
    let harness = Harness::new(true);
    harness.assert_old_version_active();

    // 把 entry 的「当前实例用的工厂」换成一个只成功一次的包装：第一次 spawn 委派给真正的旧工厂
    // （旧版 0.1.0 真的在跑），之后的 spawn 都失败 —— 于是「装回」那一次会失败。
    let real = harness
        .entry()
        .current_factory()
        .expect("the old factory is recorded");
    let flaky = Rc::new(FlakyFactory {
        inner: real,
        spawns: Cell::new(0),
        fail_message: "old restore exploded",
    });
    let switched = block_on(harness.tree.reload_entry_with(ENTRY_ID, flaky.clone()))
        .expect("reload_entry_with returns an outcome");
    assert_eq!(switched.current, None, "只成功一次的包装第一次要装上");
    assert_eq!(switched.to, EntryPhase::Active);
    settle(&harness.tree, ENTRY_ID);
    assert_eq!(
        harness.proxy().greet("host".to_string()),
        Ok("hello host".to_string()),
        "旧版 0.1.0 真的在跑"
    );
    assert_eq!(
        harness.sink.count_matching("phase=Disposed"),
        1,
        "换工厂那一次卸了原实例一次"
    );

    // 换产物：0.3.0 的 start 里 trap 版本 → 新版本激活失败 → 装回（flaky 第二次 spawn）也失败。
    harness.replace_artifact(TRAP_MANIFEST, "reload_trap.wasm", TRAP_WASM);
    let report = block_on(reload_entry_with_rollback(&harness.tree, ENTRY_ID))
        .expect("the helper returns a report");
    assert_eq!(report.id, ENTRY_ID);
    assert_eq!(report.name, "greeter-provider");
    assert_eq!(report.from, EntryPhase::Active);
    assert_eq!(
        report.to,
        EntryPhase::Failed,
        "装回也失败：最终观察态 Failed"
    );
    assert!(!report.ok);
    assert!(!report.restored, "装回失败");

    // 错误仍是**第一次**的根因（wasm.reload + wasm.trap + restored=false）；第二次失败只进 warn。
    let error = report.error.clone().expect("the reload error");
    assert_eq!(error.code, ErrorCode::WasmReload);
    assert!(
        error.message.contains("wasm.trap"),
        "错误带第一次失败的根因码：{}",
        error.message
    );
    assert!(
        error.message.contains("restored=false"),
        "错误带「旧版本没装回」：{}",
        error.message
    );
    assert!(
        !error.message.contains("old restore exploded"),
        "第二次失败不进 error（M3 口径：只 warn）：{}",
        error.message
    );
    assert!(error
        .details
        .iter()
        .any(|detail| detail == "root: wasm.trap"));
    assert!(error
        .details
        .iter()
        .any(|detail| detail == "restored: false"));

    // 只告警：热换那行是 warn（ok=false restored=false），装回失败再一条 warn；热换相关的行没有 error 级。
    let swaps = harness.sink.records_matching("restored=");
    assert_eq!(swaps.len(), 1, "热换恰好一条日志");
    assert_eq!(
        swaps[0].level,
        LogLevel::Warn,
        "两边都失败打 warn（只告警）"
    );
    assert_eq!(swaps[0].name, "wasm");
    assert_eq!(
        swaps[0].message,
        "name=greeter-provider from=active to=failed ok=false restored=false"
    );
    let restore_warns = harness.sink.records_matching("reload restore failed");
    assert_eq!(restore_warns.len(), 1, "装回失败只有一条告警");
    assert_eq!(restore_warns[0].level, LogLevel::Warn);
    assert!(
        restore_warns[0].message.contains("old restore exploded")
            && restore_warns[0].message.contains("greeter-provider"),
        "告警带装回失败的原因与插件名：{}",
        restore_warns[0].message
    );

    // 不 panic（上面都跑完了）、不半卸载 / 明确停在可观察状态：
    // ① 树的观察面：entry Failed、错误可见、fiber 句柄仍挂着（重装前有 fiber ⇒ 句柄放回原处）；
    let entry = harness.entry();
    assert_eq!(
        entry.phase(),
        EntryPhase::Failed,
        "entry 停在 Failed（可观察）"
    );
    let visible = entry
        .snapshot()
        .error()
        .unwrap_or_else(|| panic!("entry 的失败原因要可见"))
        .to_owned();
    assert!(
        visible.contains("old restore exploded"),
        "树上的失败原因是装回那一次：{visible}"
    );
    let fiber = entry
        .fiber()
        .expect("树里不留半卸载状态：重装前有 fiber 就还有句柄");
    assert_eq!(
        fiber.state(),
        FiberState::Disposed,
        "放回原处的是卸掉的那条句柄（loader 的既有口径）"
    );
    // ② 服务面：旧版本没装回来，greeter 服务不在表里（不是「看起来还在服务」）。
    assert!(
        harness.root.service(GREETER).is_none(),
        "装回失败：旧版本的服务不在表里"
    );
    // ③ 账本：旧实例 Disposed、只成功一次那次装上的旧版被卸（Disposed）、陷阱版 Failed；
    //    装回那一次 spawn 就失败 ⇒ 不多出第四条记录。
    let ledger = harness.registry().snapshot();
    assert_eq!(ledger.len(), 3, "账本：原实例 + 换过工厂的旧版 + 陷阱版");
    assert_eq!(ledger[0].phase, InstancePhase::Disposed);
    assert_eq!(ledger[1].version, "0.1.0");
    assert_eq!(
        ledger[1].phase,
        InstancePhase::Disposed,
        "失败前那条旧版被卸"
    );
    assert_eq!(ledger[2].version, "0.3.0");
    assert_eq!(ledger[2].phase, InstancePhase::Failed);
    assert_eq!(
        ledger[2].error.as_ref().map(|error| error.code),
        Some(ErrorCode::WasmTrap)
    );
    // 卸载记录：原实例一次 + 换工厂那次的旧版一次 = 2 条（陷阱版失败不落 Disposed）。
    assert_eq!(
        harness.sink.count_matching("phase=Disposed"),
        2,
        "两次成功的卸载各一条（失败的那条不落 Disposed）"
    );
}
/// 边角用例（评审 minor 5）：**没有旧工厂**的行（从没装出过 fiber —— 首装就在解析期失败）不试装回：
/// 新版装不上时照常报 `wasm.reload`（`restored=false`）、打热换 warn 行，但不调 `reload_entry_with`、
/// 不产生 `reload restore failed` 告警，也不 panic。
#[test]
fn w_m4_08b_an_entry_without_a_prior_factory_reports_wasm_reload_without_trying_to_restore() {
    // 初始产物：清单 api 不兼容 → 首装就在解析期失败（entry Failed、没有 fiber、没有旧工厂）。
    let incompatible =
        PROVIDER_MANIFEST.replace(r#"api: ">=0.1.0 <0.2.0""#, r#"api: ">=0.2.0 <0.3.0""#);
    let harness =
        Harness::with_initial_artifact(&incompatible, "greeter_provider.wasm", PROVIDER_WASM);
    let entry = harness.entry();
    assert_eq!(
        entry.phase(),
        EntryPhase::Failed,
        "首装失败 → entry 是 Failed 残行"
    );
    assert!(entry.fiber().is_none(), "首装失败没建出 fiber");
    assert!(entry.current_factory().is_none(), "没有旧工厂可装回");
    assert!(
        harness.registry().snapshot().is_empty(),
        "首装失败没生成账本条目"
    );

    // 换产物：0.3.0 的 start 里 trap 版本 → 解析期能过、激活期 trap。
    harness.replace_artifact(TRAP_MANIFEST, "reload_trap.wasm", TRAP_WASM);
    let report = block_on(reload_entry_with_rollback(&harness.tree, ENTRY_ID))
        .expect("the helper returns a report");
    assert_eq!(report.from, EntryPhase::Failed);
    assert_eq!(report.to, EntryPhase::Failed);
    assert!(!report.ok);
    assert!(!report.restored, "没有旧工厂：不试装回");
    // 没有 fiber ⇒ name 退回 entry 的 name 选项（specifier）。
    assert_eq!(report.name, "./greeter-provider");
    let error = report.error.clone().expect("the reload error");
    assert_eq!(error.code, ErrorCode::WasmReload);
    assert!(
        error.message.contains("wasm.trap") && error.message.contains("restored=false"),
        "错误带根因码与 restored=false：{}",
        error.message
    );
    assert!(
        !error.message.contains("failed to activate"),
        "措辞中性，不写 failed to activate：{}",
        error.message
    );
    assert!(
        error
            .details
            .iter()
            .any(|detail| detail == "root: wasm.trap"),
        "details 带 root: wasm.trap：{:?}",
        error.details
    );

    // 只告警：热换那行 warn（from=failed to=failed）；没有 reload restore failed（根本没试装回）。
    let swaps = harness.sink.records_matching("restored=");
    assert_eq!(swaps.len(), 1);
    assert_eq!(swaps[0].level, LogLevel::Warn);
    assert_eq!(
        swaps[0].message,
        "name=./greeter-provider from=failed to=failed ok=false restored=false"
    );
    assert_eq!(
        harness.sink.count_matching("reload restore failed"),
        0,
        "没有旧工厂就不试装回（不产生 restore failed 告警）"
    );

    // 树 / 账本：新版装了一次、停在 Failed（错误留在账本里）；entry 停 Failed 且有那条失败 fiber。
    let entry = harness.entry();
    assert_eq!(entry.phase(), EntryPhase::Failed);
    assert_eq!(
        entry.fiber().map(|fiber| fiber.state()),
        Some(FiberState::Failed),
        "新版那条失败 fiber 挂着"
    );
    let ledger = harness.registry().snapshot();
    assert_eq!(ledger.len(), 1, "只 spawn 了新版那一条");
    assert_eq!(ledger[0].version, "0.3.0");
    assert_eq!(ledger[0].phase, InstancePhase::Failed);
    assert_eq!(
        ledger[0].error.as_ref().map(|error| error.code),
        Some(ErrorCode::WasmTrap)
    );
}

/// 边界用例（评审 minor 1）：**`Failed` 残行 + 新版解析期失败** —— 「装不上」判据看 loader 的 `to`
/// （残行上解析期失败也是 `Failed`），所以会走一次装回（有旧工厂时）；错误面是 `wasm.reload`，但措辞
/// **中性**（`failed:`，不写 `failed to activate` —— 这一路不是激活失败），根因码在消息里
/// （`wasm.api_version`）与 `details` 的 `root: internal` 里。
#[test]
fn w_m4_08b_a_failed_entry_with_a_resolve_failure_reports_a_neutral_wasm_reload() {
    let harness = Harness::new(true);
    harness.assert_old_version_active();

    // 先把 entry 弄成 Failed 残行：换 0.3.0 陷阱版 → 走 loader 的 reload_entry 直接失败；失败纤维挂着
    // 的工厂（陷阱版）就是这条残行的「旧工厂」。
    harness.replace_artifact(TRAP_MANIFEST, "reload_trap.wasm", TRAP_WASM);
    let failed =
        block_on(harness.tree.reload_entry(ENTRY_ID)).expect("reload_entry returns an outcome");
    assert_eq!(failed.to, EntryPhase::Failed);
    assert!(failed.current.is_some());
    settle(&harness.tree, ENTRY_ID);
    let entry = harness.entry();
    assert_eq!(entry.phase(), EntryPhase::Failed, "残行：entry Failed");
    assert!(
        entry.current_factory().is_some(),
        "残行仍记着上一次 spawn 出的工厂"
    );

    // 换产物：清单 api 不兼容 → 解析期失败；但 to 仍是 Failed → 走一次装回（装回也失败）。
    let incompatible =
        PROVIDER_MANIFEST.replace(r#"api: ">=0.1.0 <0.2.0""#, r#"api: ">=0.2.0 <0.3.0""#);
    harness.replace_artifact(&incompatible, "greeter_provider.wasm", PROVIDER_WASM);
    let report = block_on(reload_entry_with_rollback(&harness.tree, ENTRY_ID))
        .expect("the helper returns a report");
    assert_eq!(report.from, EntryPhase::Failed);
    assert_eq!(report.to, EntryPhase::Failed, "最终仍停在 Failed");
    assert!(!report.ok);
    assert!(!report.restored, "装回也失败");
    let error = report.error.clone().expect("the reload error");
    assert_eq!(error.code, ErrorCode::WasmReload);
    assert!(
        error.message.contains("failed: "),
        "措辞中性（failed:）：{}",
        error.message
    );
    assert!(
        !error.message.contains("failed to activate"),
        "这一路不是激活失败，不能写 failed to activate：{}",
        error.message
    );
    assert!(
        error.message.contains("wasm.api_version"),
        "根因码（解析器的 wasm.api_version）在消息里：{}",
        error.message
    );
    assert!(
        error.message.contains("restored=false"),
        "错误带 restored=false：{}",
        error.message
    );
    assert!(
        error.details.iter().any(|detail| detail == "entry: reload"),
        "details 带 entry：{:?}",
        error.details
    );
    assert!(
        error
            .details
            .iter()
            .any(|detail| detail == "root: internal"),
        "details 的 root 是 loader 那条 internal：{:?}",
        error.details
    );
    assert!(
        error
            .details
            .iter()
            .any(|detail| detail == "restored: false"),
        "details 带 restored: false：{:?}",
        error.details
    );

    // 日志：热换 warn（from=failed to=failed）+ 一条 restore failed warn（确实试了装回、装回也失败）。
    let swaps = harness.sink.records_matching("restored=");
    assert_eq!(swaps.len(), 1);
    assert_eq!(swaps[0].level, LogLevel::Warn);
    assert_eq!(
        swaps[0].message,
        "name=greeter-provider from=failed to=failed ok=false restored=false"
    );
    let restore_warns = harness.sink.records_matching("reload restore failed");
    assert_eq!(restore_warns.len(), 1, "走了一次装回、装回也失败");
    assert!(
        restore_warns[0].message.contains("wasm.trap"),
        "装回失败告警带装回那次的根因：{}",
        restore_warns[0].message
    );

    // 树 / 账本：entry 停在 Failed；账本 3 条（原实例 Disposed / 残行那版 Failed / 装回又装的陷阱版 Failed）。
    let entry = harness.entry();
    assert_eq!(entry.phase(), EntryPhase::Failed);
    let ledger = harness.registry().snapshot();
    assert_eq!(ledger.len(), 3, "原实例 + 残行那版 + 装回又装的那版");
    assert_eq!(ledger[0].phase, InstancePhase::Disposed);
    assert_eq!(ledger[1].version, "0.3.0");
    assert_eq!(ledger[1].phase, InstancePhase::Failed);
    assert_eq!(ledger[2].version, "0.3.0");
    assert_eq!(ledger[2].phase, InstancePhase::Failed);
}
