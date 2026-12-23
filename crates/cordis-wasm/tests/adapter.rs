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

/// 评审返工的夹具（`guest/early_dispose`）：`effects::dispose` 提前注销 + 激活失败回滚。
const EARLY_MANIFEST: &str = include_str!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/early-dispose/manifest.yaml"
));
const EARLY_WASM: &[u8] = include_bytes!(concat!(
    env!("CORDIS_WASM_FIXTURE_PATH"),
    "/early-dispose/early_dispose.wasm"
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

    /// `spawn` → 驱动到收敛，返回 fiber（激活失败了也返回，调用方自己判状态）。
    fn spawn_with(&self, factory: &Rc<WasmPluginFactory>, config: Value) -> Fiber {
        let fiber = factory
            .spawn(&self.root, config)
            .expect("spawn the wasm plugin");
        let _ = block_on(fiber.await_settled());
        fiber
    }

    /// 空配置的 `spawn_with`（entry 没写 `config` 时宿主给的就是 `Value::Null`）。
    fn spawn(&self, factory: &Rc<WasmPluginFactory>) -> Fiber {
        self.spawn_with(factory, Value::Null)
    }

    /// 装 early_dispose（评审返工的夹具）。
    fn load_early(&self) -> Rc<WasmPluginFactory> {
        self.load(
            "early-dispose",
            EARLY_MANIFEST,
            "early_dispose.wasm",
            EARLY_WASM,
        )
        .expect("resolve early-dispose")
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

    // §8.4 第 2 步 vs 第 5 步：`wasm:stop`（注册最晚 ⇒ LIFO 最先）先把 guest 的 `stop` 调完，才轮到
    // guest 清理 —— 直接按日志下标钉住（`phase stop` 必须在 `cleanup c` 之前）。
    let log = harness.sink.messages();
    let stop_at = log
        .iter()
        .position(|line| line == "hello: phase stop")
        .expect("卸载时 guest 的 stop 要跑一次");
    let first_cleanup_at = log
        .iter()
        .position(|line| line == "hello: cleanup c")
        .expect("卸载时第一条清理（逆注册序的 c）要跑一次");
    assert!(
        stop_at < first_cleanup_at,
        "guest 的 stop 必须在清理之前（§8.4 第 2 步先于第 5 步）：stop@{stop_at}、cleanup c@{first_cleanup_at}"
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
            // 严格判：整份 Cargo.toml（含注释）里都不许出现宿主 crate 的名字 —— 旧谓词放过
            // 「`-- cordis-core`」这种注释写法，与断言消息（「只在注释里说明也不行」）自相矛盾。
            !HELLO_CARGO_TOML.contains(forbidden),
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

    // §10.2 的「装载 / 激活失败」一行：`phase` 是**失败时停在哪一步** —— fail-configure 在 configure
    // 那一步失败（init 过了、账本已推 `Configuring`），日志里必须是 `phase=Configuring`，不是 `Failed`。
    let failure = harness.sink.messages_matching("code=config.invalid");
    assert_eq!(failure.len(), 1, "失败日志正好一条：{failure:?}");
    assert!(
        failure[0].contains("name=fail-configure") && failure[0].contains("phase=Configuring"),
        "失败日志的 phase 要是失败停的那一步（Configuring），不是 Failed：{}",
        failure[0]
    );
    assert!(
        !failure[0].contains("phase=Failed"),
        "phase 字段不许只打 Failed（那样看不出停在哪一步）：{}",
        failure[0]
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

// ---------- 评审返工的用例（三条 major + 两条 minor） ----------

/// 最小 WAT 组件：import `wasi:cli/exit@0.2.12`，在 `start` 里**调它**。
///
/// 宿主一个 wasi 接口都不绑（只给它 trap stub）——所以这次调用应当变成 `wasm.trap`
/// （D-M4-11「不授 WASI」的可观察判据）。`start` 的返回类型是 `result<_, string>`，flat 形态是
/// 三个 i32（tag 0 = ok）。
const WASI_EXIT_COMPONENT: &str = r#"(component
  ;; 一块由独立核心模块提供、再 alias 成组件级 core memory 的内存：canon lower / canon lift 都要它
  ;; （`(core memory …)` 在组件文本格式里不是合法字段，得有模块导出它）。
  (core module $mem-mod (memory (export "memory") 1))
  (core instance $mem-inst (instantiate $mem-mod))
  (alias core export $mem-inst "memory" (core memory $mem))
  ;; 被调用的 wasi 接口：宿主一个都不授，只有 trap stub。
  (type $exit-ty (func (param "status" (result))))
  (import "wasi:cli/exit@0.2.12" (instance $wasi (export "exit" (func (type $exit-ty)))))
  (alias export $wasi "exit" (func $exit))
  (core func $exit-lowered (canon lower (func $exit) (memory $mem)))
  (core module $m
    (import "env" "memory" (memory 1))
    (import "env" "exit" (func $env-exit (param i32)))
    (global $next (mut i32) (i32.const 1024))
    ;; 简陋 bump allocator：canon lift 的 configure 带一个 string 参数，host 要往 guest 内存里摆它。
    (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32)
      (local $p i32)
      (local.set $p (global.get $next))
      (global.set $next (i32.add (local.get $p) (local.get 2)))
      (local.get $p))
    (func (export "init"))
    ;; canonical ABI 的 MAX_FLAT_RESULTS 是 1：`result<_, string>` 的结果放内存里、核心函数只回一个
    ;; 指针（间接结果）。内存初始全零 = tag 0 = ok；这里给两个静态对齐的零区（配置 64 / start 128）。
    (func (export "configure") (param i32 i32) (result i32)
      i32.const 64)
    ;; 就在 start 里调 wasi:cli/exit —— 应当 trap（走不到返回那条 i32.const 128）。
    (func (export "start") (result i32)
      i32.const 0
      call $env-exit
      i32.const 128)
    (func (export "stop"))
  )
  (core instance $env
    (export "memory" (memory $mem))
    (export "exit" (func $exit-lowered)))
  (core instance $i (instantiate $m (with "env" (instance $env))))
  (alias core export $i "cabi_realloc" (core func $realloc))
  (type $init-ty (func))
  (type $configure-ty (func (param "config-json" string) (result (result (error string)))))
  (type $start-ty (func (result (result (error string)))))
  (func $init-f (type $init-ty) (canon lift (core func $i "init") (memory $mem) (realloc $realloc)))
  (func $configure-f (type $configure-ty)
    (canon lift (core func $i "configure") (memory $mem) (realloc $realloc)))
  (func $start-f (type $start-ty)
    (canon lift (core func $i "start") (memory $mem) (realloc $realloc)))
  (func $stop-f (type $init-ty) (canon lift (core func $i "stop") (memory $mem) (realloc $realloc)))
  (instance $lifecycle
    (export "init" (func $init-f))
    (export "configure" (func $configure-f))
    (export "start" (func $start-f))
    (export "stop" (func $stop-f)))
  (export "cordis:plugin/lifecycle@0.1.0" (instance $lifecycle))
)"#;

/// 最小 WAT 组件：import 一个**宿主认识但这一次没绑**的宿主接口 —— `timers`（宿主没注入 `TimerPort` 时
/// 绑不了它）。
///
/// 说明（T7 口径变更，逐条记在 `docs/test-baseline.md` §4.14.1 ①）：T4 写这条时拿 `timers` 当「宿主
/// 认识但没绑」的例子（当时写「`timers` T5 才绑」）；T5 把 `timers` 真绑上后改指仍然没绑的
/// `events-in`（「T7 才绑」）；T7 把四个宿主接口（`logs` / `timers` / `effects` / `events-in`）全绑上，
/// 于是「宿主认识但这一次没绑」唯一还剩的可达例子是**契约里没有 `TimerPort` 时的 `timers`**
/// （`check_unbound_imports` 里单列的那条），这里的组件与清单改回 `timers`。断言的**性质**不变：
/// 没绑的宿主 import 在 `instantiate` 之前被预检拒成 `wasm.interface_missing`（消息指出接口全名），
/// 不是被 trap stub 兜成「调用才 trap」。
const UNBOUND_COMPONENT: &str = r#"(component
  (import "cordis:plugin/timers@0.1.0" (instance
    (export "after" (func (param "delay-ms" u64) (result u32)))
  ))
)"#;

/// wasi 调用那条用的清单（`capabilities: []`：wasi 不是宿主给的能力，不要求声明）。
const WASI_MANIFEST: &str = "manifest: 1
name: wasi-caller
version: 0.1.0
runtime: wasm-component
api: \">=0.1.0 <0.2.0\"
entry: wasi.wasm
subscribe: []
emit: []
capabilities: []
";

/// 没绑宿主 import 那条用的清单（`capabilities: [timer]`：加载前校验能过 —— `timers` 是宿主接口表里的
/// 一行且能力声明了 —— 但这份契约没有 `TimerPort`，激活期预检拒）。
const UNBOUND_MANIFEST: &str = "manifest: 1
name: unbound-caller
version: 0.1.0
runtime: wasm-component
api: \">=0.1.0 <0.2.0\"
entry: unbound.wasm
subscribe: []
emit: []
capabilities: [timer]
";

/// major 1（评审返工）：`effects::dispose` **真的把清理跑一次**，卸载时不再重复，幂等。
///
/// 修复前：`dispose_effect` 只把 `disposer.dispose()` 返回的 future 丢掉 —— effect 节点还挂在 fiber
/// 上，guest 的清理闭包一次都不跑，卸载时还多一条「没有注册清理」的 warn。这条用例就是会因此变红。
#[test]
fn effects_dispose_runs_the_guest_cleanup_once() {
    let harness = Harness::new();
    let factory = harness.load_early();
    let fiber = harness.spawn(&factory);
    assert_eq!(
        fiber.state(),
        FiberState::Active,
        "early-dispose 要激活成功（error: {:?}）",
        fiber.error()
    );

    // ① 激活期就跑了（`start` 里 dispose 掉 `early/b`）—— 不是等到卸载。
    assert_eq!(
        harness.sink.messages_matching("cleanup early/b"),
        vec!["early-dispose: cleanup early/b".to_string()],
        "effects::dispose 要把那条清理跑一次（不是静默空操作）"
    );
    // ② 那条内核 effect 也真的摘掉了（fiber 名下只剩四条，`early/b` 不在）。
    let labels: Vec<String> = fiber
        .effects()
        .into_iter()
        .map(|effect| effect.label().to_owned())
        .collect();
    assert_eq!(
        labels,
        vec![
            "wasm:instance".to_string(),
            "early/configure".to_string(),
            "early/a".to_string(),
            "wasm:stop".to_string(),
        ],
        "提前注销的 effect 要从内核的 effect 树上摘掉（重复 dispose 只有一次 effect）"
    );
    // ③ 没有「没有注册清理」的 warn（幂等：第二次 dispose / 卸载时多回调一次都不该出现）。
    assert!(
        harness
            .sink
            .messages_matching("no registered cleanup")
            .is_empty(),
        "提前注销之后不该再有 run-effect 落下空（实际：{:?}）",
        harness.sink.messages_matching("no registered cleanup")
    );

    // ④ 卸载：`early/b` 不再重复跑；另外两条各 1 次。
    dispose(&fiber);
    assert_eq!(
        harness.sink.messages_matching("cleanup early/b").len(),
        1,
        "卸载时不再重复执行已注销的那条清理"
    );
    assert_eq!(harness.sink.messages_matching("cleanup early/a").len(), 1);
    assert_eq!(
        harness
            .sink
            .messages_matching("cleanup early/configure")
            .len(),
        1
    );
    // ⑤ 幂等：再卸一次，各条仍是 1 次。
    dispose(&fiber);
    assert_eq!(harness.sink.messages_matching("cleanup early/b").len(), 1);
    assert_eq!(harness.sink.messages_matching("cleanup early/a").len(), 1);
}

/// major 2（评审返工）：激活失败时内核按 LIFO 回滚，**已登记的 guest 清理仍各跑一次**。
///
/// 修复前：`apply` 在返回 `Err` 之前就 `drop_store()`，内核随后回滚到 guest 清理时 `Store` 已经没了
/// （拿 `wasm.stopped`），清理空跑 —— 这条用例会因此变红（`cleanup early/configure` 一条都没有）。
#[test]
fn activation_failure_rolls_back_guest_cleanups() {
    let harness = Harness::new();
    let factory = harness.load_early();
    let fiber = harness.spawn_with(&factory, serde_json::json!({ "fail": true }));

    assert_eq!(
        fiber.state(),
        FiberState::Failed,
        "start 返回 Err → fiber Failed"
    );
    let error = fiber.error().expect("fiber.error() 可读");
    assert_eq!(error.code.as_str(), "wasm.trap");
    assert!(
        error.message.contains("start failed on purpose"),
        "消息带 guest 给的那句话：{}",
        error.message
    );

    // 回滚：configure 阶段登记的那条 guest 清理各跑一次（不是 `wasm.stopped` 空跑）。
    assert_eq!(
        harness.sink.messages_matching("cleanup early/configure"),
        vec!["early-dispose: cleanup early/configure".to_string()],
        "激活失败的内核回滚要把已登记的 guest 清理跑掉（Store 不许提前丢）"
    );
    assert!(
        harness.sink.messages_matching("wasm.stopped").is_empty(),
        "回滚不该撞上 wasm.stopped（实际：{:?}）",
        harness.sink.messages_matching("wasm.stopped")
    );

    // 账本停在 Failed、错误与 fiber 同一个；`start` 之后不再往下走。
    let entry = harness
        .host
        .registry()
        .find("early-dispose")
        .expect("账本里有这一条");
    assert_eq!(entry.phase, InstancePhase::Failed);
    assert_eq!(
        entry.error.as_ref().map(|error| error.code),
        Some(error.code)
    );
    assert_eq!(
        harness.sink.messages_matching("phase=Disposed").len(),
        0,
        "失败的那条不落 Disposed 转移日志（账本停在 Failed）"
    );
}

/// major 3（评审返工）：账本每个转移在调 `transition` 的同一处打一条日志（§6.2 / API-38），
/// 装载成功那条打 `limits` 不打 `capabilities`，卸载那条带清理条数（§10.2）。
#[test]
fn lifecycle_transitions_log_every_phase_and_the_load_and_unload_lines() {
    let harness = Harness::new();
    let fiber = harness.activate_hello();

    // 只看这个适配器打的那些行（`name=…` 开头）；guest 自己的记录是 `hello: …`。
    let ours = |harness: &Harness| -> Vec<String> {
        harness
            .sink
            .messages()
            .into_iter()
            .filter(|line| line.starts_with("name=hello"))
            .collect()
    };

    let active_lines = ours(&harness);
    assert_eq!(
        active_lines.len(),
        4,
        "激活期 3 条转移 + 1 条装载成功（实际：{active_lines:?}）"
    );
    for (line, phase) in active_lines
        .iter()
        .zip(["Configuring", "Starting", "Active"])
    {
        assert!(
            line.starts_with(&format!("name=hello instance=1 phase={phase}")),
            "每条转移一条日志、字段 name / instance / phase（第 {phase} 条：{line}）"
        );
    }
    let loaded = active_lines.last().expect("装载成功那一条排在转移之后");
    for needed in [
        "version=0.1.0",
        "artifact=",
        "api=>=0.1.0 <0.2.0",
        "limits=fuel=50000000",
        "limits=",
    ] {
        assert!(
            loaded.contains(needed),
            "§10.2 的「装载成功」要带 {needed}：{loaded}"
        );
    }
    assert!(
        !loaded.contains("capabilities="),
        "§10.2 的装载成功那条打 limits、不打 capabilities：{loaded}"
    );

    // 卸载：Stopping → Stopped → Disposed（带 effects=3，这条实例登记过三条 guest 清理）。
    dispose(&fiber);
    let lines = ours(&harness);
    let unload: Vec<&String> = lines
        .iter()
        .filter(|line| {
            line.contains("phase=Stopping")
                || line.contains("phase=Stopped")
                || line.contains("phase=Disposed")
        })
        .collect();
    assert_eq!(unload.len(), 3, "卸载三条转移：{unload:?}");
    assert!(unload[0].contains("phase=Stopping"), "{:?}", unload[0]);
    assert!(unload[1].contains("phase=Stopped"), "{:?}", unload[1]);
    assert!(
        unload[2].contains("phase=Disposed") && unload[2].contains("effects=3"),
        "§10.2 的「卸载」要带 name / instance / effects（清了几条）：{:?}",
        unload[2]
    );

    // 全部走内核 Logger 门面（label = wasm:hello），不是直接写 stdout。
    let facade = harness.sink.messages_from("wasm:hello");
    assert!(
        facade.iter().any(|line| line.contains("phase=Disposed")),
        "转移日志走 <WasmConfig.label>:<插件名> 这条门面名"
    );
}

/// minor 1 + minor 3（评审返工）：`wasi:*` 调用即 `wasm.trap`；**除 wasi 之外**没绑的 import 在
/// `instantiate` 之前就被拒（不再被 trap stub 兜成「调用才 trap」）。
#[test]
fn wasi_calls_trap_and_unbound_host_imports_are_rejected_before_instantiate() {
    // ① 调 `wasi:cli/exit` → 一次 trap（宿主一个 wasi 接口都不绑、只给它 trap stub）。
    let harness = Harness::new();
    let factory = harness
        .load(
            "wasi-caller",
            WASI_MANIFEST,
            "wasi.wasm",
            WASI_EXIT_COMPONENT.as_bytes(),
        )
        .expect("wasi:* 的 import 放行（加载前只校验宿主接口 / 能力 / 动态接口）");
    let fiber = harness.spawn(&factory);
    assert_eq!(
        fiber.state(),
        FiberState::Failed,
        "调 wasi 的 import 要 trap 成 fiber Failed"
    );
    let error = fiber.error().expect("fiber.error() 可读");
    assert_eq!(
        error.code.as_str(),
        "wasm.trap",
        "不授 WASI 的判据：真调用 → wasm.trap（实际消息：{}）",
        error.message
    );
    assert!(
        error.message.contains("wasi-caller") || error.message.contains("exit"),
        "消息带插件名或入口：{}",
        error.message
    );

    // ② 宿主认识但这一次没绑的宿主接口（没注入 `TimerPort` 的 `timers`）→ instantiate 之前拒，报
    //    `wasm.interface_missing`。（T7 起四个宿主接口全绑，「没绑」只剩这一条可达路径；断言性质不变，
    //    见 UNBOUND_COMPONENT 的注释与 `docs/test-baseline.md` §4.14.1 ①。）
    let harness = Harness::new();
    let factory = harness
        .load(
            "unbound-caller",
            UNBOUND_MANIFEST,
            "unbound.wasm",
            UNBOUND_COMPONENT.as_bytes(),
        )
        .expect("加载前校验能过（timers 是宿主接口表里的一行、清单也声明了 timer 能力）");
    let fiber = harness.spawn(&factory);
    assert_eq!(fiber.state(), FiberState::Failed);
    let error = fiber.error().expect("fiber.error() 可读");
    assert_eq!(
        error.code.as_str(),
        "wasm.interface_missing",
        "没绑的宿主 import 要在 instantiate 之前被预检拒（不是调用才 trap）：{}",
        error.message
    );
    assert!(
        error.message.contains("cordis:plugin/timers@0.1.0"),
        "消息指出是哪个接口：{}",
        error.message
    );
}

/// 评审返工（第 5 轮）minor 5：组件 import 一个**服务接口** → `WasmPlugin::inject()` 里出现那个接口全名
/// （T6 的动态桥要接的面：`service_imports_of` 的过滤条件改错就会红）。
///
/// 断的是可观察面：`spawn` 出的 fiber 因为缺依赖停在 `Pending`，且它的 `inject().names()` 含接口全名。
/// （`WasmPlugin::new` 是 `pub(crate)`，测试这边拿不到 `service_imports()` 本体 —— `inject()` 就是读它的，
/// 所以这条等价于断言 `service_imports()`。）
///
/// 顺便钉住「`wasi:*` 不进 inject 推导」：同一份组件里再 import 一个 `wasi:` 接口，它**不该**出现在
/// `inject` 里（否则 fiber 会永远等一个不会来的依赖）。
#[test]
fn service_imports_show_up_in_inject_and_keep_the_fiber_pending() {
    /// 最小 WAT 组件：import 一个服务接口（函数返回 `result<_, string>`，走动态路径的装载前校验能过）
    /// + 一个 `wasi:` 接口（不进 inject 推导）。
    const SERVICE_COMPONENT: &str = r#"(component
  (import "example:svc/greeter@0.1.0" (instance
    (export "greet" (func (param "name" string) (result (result (error string)))))
  ))
  (import "wasi:cli/exit@0.2.12" (instance
    (export "exit" (func (param "status" (result))))
  ))
)"#;
    /// 服务接口的 import 不需要清单声明能力（它不是宿主给的接口）。
    const SERVICE_MANIFEST: &str = "manifest: 1
name: service-consumer
version: 0.1.0
runtime: wasm-component
api: \">=0.1.0 <0.2.0\"
entry: service.wasm
subscribe: []
emit: []
capabilities: []
";

    let harness = Harness::new();
    let factory = harness
        .load(
            "service-consumer",
            SERVICE_MANIFEST,
            "service.wasm",
            SERVICE_COMPONENT.as_bytes(),
        )
        .expect("服务接口 + wasi import 在加载前校验里能过（动态路径只看类型，不看宿主认不认识）");

    let fiber = harness.spawn(&factory);
    assert_eq!(
        fiber.state(),
        FiberState::Pending,
        "组件 import 的服务接口没人提供 → fiber 停在 Pending（不进 apply；error: {:?}）",
        fiber.error()
    );
    let names: Vec<String> = fiber.inject().names().map(str::to_owned).collect();
    assert_eq!(
        names,
        vec!["example:svc/greeter@0.1.0".to_string()],
        "inject() 只含组件 import 的**服务接口**（wasi:* 与前缀 cordis:plugin/ 的宿主接口不进）"
    );
}
