//! 最小语义垂直切片的集成用例（AC-01 / AC-04 / AC-10 / AC-12 与 W-03）。
//!
//! 被测的是**真组件**（`guest/hello` 与 `guest/fail_configure` 编出来的 wasm32-wasip2 组件），
//! fixture 默认取仓库内 `crates/cordis-wasm/tests/fixtures/`，CI 用 `CORDIS_WASM_FIXTURE_DIR` 指到
//! 刚构建的产物（见本 crate 的 `build.rs`）。组件字节与清单都进 `MemoryFileStore`——本文件**不做
//! 任何运行期文件系统调用**（不变式 6：文件系统那几个 `std` 接口只在 `crates/cordis-runtime/` 里用；
//! fixture 用 `include_bytes!` / `include_str!` 编译期进二进制）。
//!
//! | 用例 | 判定（AC） | 判据 |
//! | --- | --- | --- |
//! | `w_m4_01_hello_runs_the_four_lifecycle_phases_once` | AC-01（W-M4-01） | 四个阶段各一条 guest 记录（init / configure / start 在激活期、stop 在卸载期）；账本 `phase` 最终 `Active`（卸载后 `Disposed`） |
//! | `w_m4_04_guest_cleanups_fire_once_in_reverse_order` | AC-04（W-M4-04） | 三条清理各 1 次、无重复、逆注册序（c → b → a）；每条 guest 清理 1:1 一条内核 effect |
//! | `w_m4_10_hello_only_depends_on_the_sdk_and_the_component_runs` | AC-10（W-M4-10） | `guest/hello` 只依赖 `cordis-plugin-sdk`；guest 是独立 workspace（不进宿主 members）；该组件跑通 AC-01 / AC-04 |
//! | `w_m4_12_guest_logs_go_through_the_kernel_logger` | AC-12（W-M4-12） | helloworld 走内核 `Logger`（内存 sink，label = `wasm:<插件名>`），阈值生效；日志走的是 `cordis:plugin/logs@0.1.0`（不是 stdout：宿主一个 WASI 接口都不绑，调用即 trap） |
//! | `configure_error_lands_in_fiber_failed_with_a_readable_error` | W-03 | `configure` 返回 `Err` 的插件 → fiber `Failed`、`fiber.error()` 可读，账本里是同一个错 |
//! | `capability_and_api_version_minimal_failures_report_readable_codes` | AC-05 | 缺能力 → `wasm.capability_denied`；版本不兼容 → `wasm.api_version` |

use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::{
    Context, CordisError, Exporter, Fiber, FiberState, LogLevel, LogRecord, LogSink, Message,
};
use cordis_loader::fs::MemoryFileStore;
use cordis_loader::resolve::PluginFactory;
use cordis_wasm::{Contract, InstancePhase, WasmConfig, WasmHost, WasmPluginFactory, WasmResolver};
use serde_json::Value;

/// hello 组件与清单（编译期定死 fixture 目录，见本 crate 的 `build.rs`）（与 `guest/hello` 同源，`scripts/build-guest-fixtures.sh` 重生成）。
const HELLO_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/hello/manifest.yaml"
));
const HELLO_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/hello/hello.wasm"
));
/// 最小失败插件（`configure` 返回 `Err`）的组件与清单。
const FAIL_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/fail-configure/manifest.yaml"
));
const FAIL_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/fail-configure/fail_configure.wasm"
));

/// `guest/hello` 与两个 workspace 清单（纯文本编译期读进来，测试不做文件系统调用）。
const HELLO_CARGO_TOML: &str = include_str!("../../../guest/hello/Cargo.toml");
const GUEST_WORKSPACE_TOML: &str = include_str!("../../../guest/Cargo.toml");
const HOST_WORKSPACE_TOML: &str = include_str!("../../../Cargo.toml");

/// 最小的单线程驱动（与 core 的 doctest / 本项目其它测试同一个写法）。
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

/// 内存日志 sink（AC-12：guest 的日志走内核 `Logger`，测试用内存 sink 收）。
#[derive(Debug, Default)]
struct RecordingSink {
    records: RefCell<Vec<LogRecord>>,
}

impl RecordingSink {
    fn new() -> Rc<Self> {
        Rc::new(Self::default())
    }

    fn messages(&self) -> Vec<String> {
        self.records
            .borrow()
            .iter()
            .map(|record| record.message.clone())
            .collect()
    }

    /// 名字（logger label）等于 `name` 的消息。
    fn messages_from(&self, name: &str) -> Vec<String> {
        self.records
            .borrow()
            .iter()
            .filter(|record| record.name == name)
            .map(|record| record.message.clone())
            .collect()
    }

    /// 含 `needle` 的消息（按先后顺序）。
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

/// 记录日志出口（W-14「走同一个门面与阈值」：exporter 扇出这条真路径，宿主 sink 那条 M1 兼容路
/// 不过阈值——见 `Logger::emit_body`）。
#[derive(Debug, Default)]
struct RecordingExporter {
    messages: RefCell<Vec<(String, String)>>,
}

impl RecordingExporter {
    fn new() -> Rc<Self> {
        Rc::new(Self::default())
    }

    /// 收到过的 `(门面名, 正文)`。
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

/// 一次装配现场：一块内存 store（一份插件目录）+ 一台宿主 + 一个根上下文（装了内存 sink）。
struct Harness {
    sink: Rc<RecordingSink>,
    host: Rc<WasmHost>,
    root: Context,
}

impl Harness {
    fn new() -> Self {
        let sink = RecordingSink::new();
        let root = Context::root();
        root.install_log_sink(sink.clone());
        let host = WasmHost::new(WasmConfig::default());
        Self { sink, host, root }
    }

    /// 把一份插件目录（清单 + 组件字节）放进内存 store，键是 `/plugins/<名字>/…`。
    fn store(plugin: &str, manifest: &str, entry: &str, bytes: &[u8]) -> Rc<MemoryFileStore> {
        let store = Rc::new(MemoryFileStore::new());
        store.set_file(format!("/plugins/{plugin}/manifest.yaml"), manifest);
        store.set_file_bytes(format!("/plugins/{plugin}/{entry}"), bytes.to_vec());
        store
    }

    fn resolver(&self, store: Rc<MemoryFileStore>) -> Rc<WasmResolver> {
        let contract = Rc::new(Contract::builder().build());
        self.host.resolver(store, contract)
    }

    /// 走完 `resolve`（读清单 → 读字节 → 编译 → 加载前校验），拿到工厂。
    fn load(
        &self,
        plugin: &str,
        manifest: &str,
        entry: &str,
        bytes: &[u8],
    ) -> Result<Rc<WasmPluginFactory>, CordisError> {
        self.resolver(Self::store(plugin, manifest, entry, bytes))
            .load(&format!("/plugins/{plugin}"))
    }

    /// `load` → `spawn` → 驱动到收敛，返回 fiber（激活失败了也返回，调用方自己判状态）。
    fn spawn(&self, factory: &Rc<WasmPluginFactory>) -> Fiber {
        let fiber = factory
            .spawn(&self.root, Value::Null)
            .expect("spawn the wasm plugin");
        let _ = block_on(fiber.await_settled());
        fiber
    }

    /// 装 hello（AC-01 / AC-04 / AC-12 的公共前半段）。
    fn activate_hello(&self) -> Fiber {
        let factory = self
            .load("hello", HELLO_MANIFEST, "hello.wasm", HELLO_WASM)
            .expect("resolve hello");
        let fiber = self.spawn(&factory);
        assert_eq!(
            fiber.state(),
            FiberState::Active,
            "hello must be active (error: {:?})",
            fiber.error()
        );
        fiber
    }
}

/// 把 fiber 卸掉（`dispose` 是异步清理，要驱动）。
fn dispose(fiber: &Fiber) {
    block_on(fiber.dispose());
}

/// AC-01（W-M4-01）：四阶段各一次 —— init / configure / start 在激活期、stop 在卸载期；账本 phase
/// 激活后 `Active`，卸载后 `Disposed`。
#[test]
fn w_m4_01_hello_runs_the_four_lifecycle_phases_once() {
    let harness = Harness::new();
    let fiber = harness.activate_hello();

    // 激活期的三条阶段记录（guest 自己在四个阶段各写一条，经宿主 logs 接口外送）。
    let active_phases = harness.sink.messages_matching("phase ");
    assert_eq!(
        active_phases,
        vec![
            "hello: phase init".to_string(),
            "hello: phase configure".to_string(),
            "hello: phase start".to_string(),
        ],
        "激活期 init / configure / start 各 1 次，且按阶段顺序"
    );

    // 账本：phase 最终 Active、error 清空。
    let active = harness
        .host
        .registry()
        .find("hello")
        .expect("the ledger has an entry for hello");
    assert_eq!(active.phase, InstancePhase::Active);
    assert_eq!(active.error, None);
    assert_eq!(active.name, "hello");
    assert_eq!(active.version, "0.1.0");

    // 卸载：stop 补上第 4 条，且只此一次。
    dispose(&fiber);
    let all_phases = harness.sink.messages_matching("phase ");
    assert_eq!(
        all_phases,
        vec![
            "hello: phase init".to_string(),
            "hello: phase configure".to_string(),
            "hello: phase start".to_string(),
            "hello: phase stop".to_string(),
        ],
        "卸载期 stop 恰好 1 次，四阶段各 1 条、没有重复"
    );
    let disposed = harness.host.registry().find("hello").expect("ledger entry");
    assert_eq!(disposed.phase, InstancePhase::Disposed);
    assert_eq!(fiber.state(), FiberState::Disposed);
}

/// AC-04（W-M4-04）：三条清理各执行 1 次、无重复，顺序是**逆注册序**（c → b → a）；每条 guest
/// 清理 1:1 映射成一条内核 effect（加上 `wasm:instance` / `wasm:stop` 两条端点）。
#[test]
fn w_m4_04_guest_cleanups_fire_once_in_reverse_order() {
    let harness = Harness::new();
    let fiber = harness.activate_hello();

    // 1:1：guest 的三条清理各自是一条内核 effect（注册序 a → b → c，夹在两条端点之间）。
    let labels: Vec<String> = fiber
        .effects()
        .into_iter()
        .map(|effect| effect.label().to_owned())
        .collect();
    assert_eq!(
        labels,
        vec![
            "wasm:instance".to_string(),
            "hello/a".to_string(),
            "hello/b".to_string(),
            "hello/c".to_string(),
            "wasm:stop".to_string(),
        ],
        "三条 guest 清理 1:1 成三条内核 effect；wasm:instance 最先注册、wasm:stop 最晚"
    );

    // 卸载：逆注册序各 1 次。
    dispose(&fiber);
    let cleanups = harness.sink.messages_matching("cleanup ");
    assert_eq!(
        cleanups,
        vec![
            "hello: cleanup c".to_string(),
            "hello: cleanup b".to_string(),
            "hello: cleanup a".to_string(),
        ],
        "清理顺序是逆注册序（c → b → a），各 1 次、无重复"
    );

    // 再卸一次：内核 effect 只清一次 —— 清理不重复跑。
    dispose(&fiber);
    let after_second_dispose = harness.sink.messages_matching("cleanup ");
    assert_eq!(
        after_second_dispose, cleanups,
        "重复卸载不再跑清理（各 1 次、无重复）"
    );
    assert_eq!(
        fiber.effects().len(),
        0,
        "卸载后这个 fiber 名下不再留 effect"
    );
}

/// AC-10（W-M4-10）：`guest/hello` **只依赖 `cordis-plugin-sdk`**；guest 是独立 workspace（不在宿主
/// workspace 的 members 里）；该组件跑通 AC-01 与 AC-04（同一条垂直切片）。
#[test]
fn w_m4_10_hello_only_depends_on_the_sdk_and_the_component_runs() {
    // ① 依赖面：hello 的 [dependencies] 只有 cordis-plugin-sdk（build-dependencies 也是同一个 SDK）。
    let dependencies = toml_section(HELLO_CARGO_TOML, "[dependencies]");
    let crate_deps: Vec<&str> = dependencies.lines().filter_map(dependency_name).collect();
    assert_eq!(
        crate_deps,
        vec!["cordis-plugin-sdk"],
        "guest/hello 的 [dependencies] 只依赖 cordis-plugin-sdk（不依赖任何宿主 crate）"
    );
    let build_deps: Vec<&str> = toml_section(HELLO_CARGO_TOML, "[build-dependencies]")
        .lines()
        .filter_map(dependency_name)
        .collect();
    assert_eq!(
        build_deps,
        vec!["cordis-plugin-sdk"],
        "build.rs 的 world 生成用的是同一个 SDK（不是第三个 crate）"
    );
    for forbidden in [
        "cordis-core",
        "cordis-loader",
        "cordis-wasm",
        "cordis-runtime",
    ] {
        assert!(
            !HELLO_CARGO_TOML.contains(forbidden)
                || HELLO_CARGO_TOML.contains(&format!("-- {forbidden}")),
            "guest/hello 的 Cargo.toml 不该出现宿主 crate `{forbidden}`（只在注释里说明也不行）"
        );
    }

    // ② 构建面：guest 是独立 workspace，宿主 workspace 的 members 里没有它。
    assert!(
        GUEST_WORKSPACE_TOML.contains("[workspace]"),
        "guest/ 自己是 workspace"
    );
    assert!(
        GUEST_WORKSPACE_TOML.contains("\"cordis-plugin-sdk\"")
            && GUEST_WORKSPACE_TOML.contains("\"hello\""),
        "guest workspace 的 members 有 SDK 与 hello"
    );
    let host_members = toml_section(HOST_WORKSPACE_TOML, "members = [");
    assert!(
        !host_members.contains("guest"),
        "宿主 workspace 的 members 里没有 guest（独立构建面）"
    );

    // ③ 组件真的能跑：AC-01 + AC-04 在这份 wasm32-wasip2 产出的组件上成立。
    let harness = Harness::new();
    let fiber = harness.activate_hello();
    assert!(
        harness.sink.messages_matching("phase ").len() == 3,
        "hello 组件激活期写下 init / configure / start 三条阶段记录"
    );
    assert!(
        harness
            .sink
            .messages_matching("helloworld")
            .contains(&"hello: helloworld".to_string()),
        "hello 组件输出 helloworld（走宿主日志接口）"
    );
    dispose(&fiber);
    assert_eq!(
        harness.sink.messages_matching("cleanup ").len(),
        3,
        "hello 组件卸载时三条清理各跑一次"
    );
    assert_eq!(
        harness.sink.messages_matching("phase stop").len(),
        1,
        "卸载期 stop 一次"
    );
}

/// AC-12（W-M4-12）：guest 的日志走内核 `Logger`（内存 sink），**不直接写 stdout**；阈值生效。
#[test]
fn w_m4_12_guest_logs_go_through_the_kernel_logger() {
    let harness = Harness::new();
    let fiber = harness.activate_hello();

    // ① 走内核门面：记录进 sink，label = `<WasmConfig.label>:<插件名>`（默认 wasm:hello）。
    let from_guest = harness.sink.messages_from("wasm:hello");
    assert!(
        from_guest.contains(&"hello: helloworld".to_string()),
        "helloworld 走内核 Logger 到了内存 sink（sender label 是 wasm:hello，实际：{from_guest:?}）"
    );
    assert!(
        harness.sink.messages_matching("helloworld").len() == 1,
        "helloworld 只出现一次"
    );

    // ② 日志走的是宿主接口（不是 stdout）：组件 import 里必须有 cordis:plugin/logs@0.1.0。
    //
    // 说明（D-M4-11「不授 WASI」的落点，T4 实测口径）：guest 按 --target wasm32-wasip2 编，那套
    // std 在链接期必然带进 16 个 wasi:* import（cli/stdout、cli/environment、io/poll …）——所以
    // 「不授 WASI」不能按「组件不得 import wasi:*」判（那会让任何 wasi 目标的插件装不上，加载前
    // 就被 validate 拒）。落点在宿主侧：一个 wasi:* 都不绑（adapter 用 define_unknown_imports_as_traps
    // 兜住），真去调 wasi:cli/stdout::write 只会拿到一次 wasm.trap —— 写不了 stdout。
    let factory = harness
        .load("hello", HELLO_MANIFEST, "hello.wasm", HELLO_WASM)
        .expect("resolve hello");
    let imports: Vec<String> = factory
        .component()
        .component_type()
        .imports(harness.host.engine())
        .map(|(name, _)| name.to_owned())
        .collect();
    assert!(
        imports
            .iter()
            .any(|name| name == "cordis:plugin/logs@0.1.0"),
        "日志走的是 cordis:plugin/logs@0.1.0 这条宿主接口（实际 import：{imports:?}）"
    );
    assert!(
        imports
            .iter()
            .any(|name| name == "cordis:plugin/effects@0.1.0"),
        "清理登记走的是 cordis:plugin/effects@0.1.0"
    );
    assert!(
        harness
            .sink
            .messages()
            .iter()
            .any(|line| line == "hello: helloworld"),
        "记录确实进了内核 sink（不是写 stdout 后被谁抄了一份进来）"
    );
    dispose(&fiber);

    // ③ 阈值生效（W-14「走同一个门面与阈值」）：走 exporter 扇出那条真路径（宿主 sink 是 M1 兼容
    //    路、按内核口径不过阈值）。级别抬到 Warn 之后，info 级的 helloworld 连 exporter 都收不到。
    let loud = Harness::new();
    let loud_exporter = RecordingExporter::new();
    loud.root
        .logger_service()
        .exporter(&loud.root, loud_exporter.clone())
        .expect("register the recording exporter");
    let fiber = loud.activate_hello();
    assert!(
        loud_exporter
            .messages()
            .iter()
            .any(|(name, content)| name == "wasm:hello" && content.contains("helloworld")),
        "默认阈值下 exporter 收到 guest 的 helloworld（门面名是 wasm:hello）"
    );
    dispose(&fiber);

    let quiet = Harness::new();
    let quiet_exporter = RecordingExporter::new();
    quiet
        .root
        .logger_service()
        .exporter(&quiet.root, quiet_exporter.clone())
        .expect("register the recording exporter");
    quiet.root.logger_service().set_level(LogLevel::Warn);
    let fiber = quiet.activate_hello();
    assert!(
        !quiet_exporter
            .messages()
            .iter()
            .any(|(_, content)| content.contains("helloworld")),
        "级别抬到 Warn 之后 info 级记录被门面拦下（阈值与原生同一条路）"
    );
    dispose(&fiber);
}

/// W-03：`configure` 返回 `Err` 的插件落到 fiber `Failed`，`fiber.error()` 可读；账本里是同一个错。
#[test]
fn configure_error_lands_in_fiber_failed_with_a_readable_error() {
    let harness = Harness::new();
    let factory = harness
        .load(
            "fail-configure",
            FAIL_MANIFEST,
            "fail_configure.wasm",
            FAIL_WASM,
        )
        .expect("resolve fail-configure");
    let fiber = factory
        .spawn(&harness.root, Value::Null)
        .expect("spawn fail-configure");
    let outcome = block_on(fiber.await_settled());
    assert!(outcome.is_err(), "configure 返回 Err 时激活必须失败");

    assert_eq!(fiber.state(), FiberState::Failed);
    let error = fiber.error().expect("fiber.error() 可读");
    assert_eq!(
        error.code.as_str(),
        "config.invalid",
        "guest 的 configure 返回 Err 归 config.invalid（配置非法）"
    );
    assert!(
        error.message.contains("fail-configure"),
        "错误消息里有插件名：{}",
        error.message
    );
    assert!(
        error
            .message
            .contains("config is never valid for fail-configure"),
        "错误消息里有 guest 给的那句话：{}",
        error.message
    );

    // 第一次失败（init 走过了）有记录；configure 之后不再往下走（start 不调）。
    let records = harness.sink.messages_matching("phase ");
    assert_eq!(
        records,
        vec![
            "fail-configure: phase init".to_string(),
            "fail-configure: phase configure".to_string(),
        ],
        "init 到了、configure 报错、start 不再调"
    );

    // 账本里是同一个错（§8.1 第 6 步：fiber.error() 与注册表里都是这个错）。
    let entry = harness
        .host
        .registry()
        .find("fail-configure")
        .expect("the ledger has an entry for fail-configure");
    assert_eq!(entry.phase, InstancePhase::Failed);
    let ledger_error = entry.error.expect("注册表里也有那个错");
    assert_eq!(ledger_error.code, error.code);
    assert_eq!(ledger_error.message, error.message);
}

/// AC-05 的另一半：最小失败插件（缺能力 / 版本不兼容）在**加载前**就被拒，给可读的 `wasm.*` 码。
#[test]
fn capability_and_api_version_minimal_failures_report_readable_codes() {
    let harness = Harness::new();

    // ① 缺能力：hello 组件 import 了 effects，但清单的 capabilities 没声明 effect。
    let manifest = HELLO_MANIFEST.replace("capabilities: [log, effect]", "capabilities: [log]");
    assert_ne!(manifest, HELLO_MANIFEST, "测试要真的改到 capabilities");
    let error = harness
        .load(
            "hello-missing-capability",
            &manifest,
            "hello.wasm",
            HELLO_WASM,
        )
        .expect_err("缺能力要拒");
    assert_eq!(error.code.as_str(), "wasm.capability_denied");
    assert!(
        error.message.contains("cordis:plugin/effects@0.1.0") && error.message.contains("effect"),
        "错误消息指出缺哪个接口、要加哪项 capability：{}",
        error.message
    );

    // ② 版本不兼容：清单的 api 范围不覆盖宿主契约版本。
    let manifest = HELLO_MANIFEST.replace("api: \">=0.1.0 <0.2.0\"", "api: \">=0.2.0 <0.3.0\"");
    assert_ne!(manifest, HELLO_MANIFEST, "测试要真的改到 api");
    let error = harness
        .load("hello-bad-api", &manifest, "hello.wasm", HELLO_WASM)
        .expect_err("版本不兼容要拒");
    assert_eq!(error.code.as_str(), "wasm.api_version");
    assert!(
        error.message.contains(">=0.2.0 <0.3.0") && error.message.contains("0.1.0"),
        "错误消息给插件要求范围与宿主契约版本：{}",
        error.message
    );
}

/// 取 TOML 里某个小节（`[dependencies]` 这种）的正文行；找不到回空串。
fn toml_section<'a>(source: &'a str, header: &str) -> &'a str {
    let Some(start) = source.find(header) else {
        return "";
    };
    let rest = &source[start + header.len()..];
    let end = rest.find("\n[").unwrap_or(rest.len());
    &rest[..end]
}

/// 一行是不是依赖声明（`name = { .. }` 或 `name = "1"`），是就给出 crate 名。
fn dependency_name(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('[') {
        return None;
    }
    let (name, _rest) = trimmed.split_once('=')?;
    Some(name.trim())
}
