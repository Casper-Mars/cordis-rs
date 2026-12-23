//! # wasm_host 示例（M4 / T4 起，T10 补到 §9.3 的九步）
//!
//! §9.3 的九步接线，本示例**一步不落**（T10 补齐第 3 步的两张表与第 8 步的热换）：
//!
//! | 步 | 做什么 | 落在哪 |
//! | --- | --- | --- |
//! | 1 | 建 `Runtime` + 装 console 日志 sink（`LogWriter` 写 stdout：本示例用 `StdoutSink`） | `run` 开头 |
//! | 2 | 建 `WasmHost`：`WasmConfig { limits: 默认, auto_tick: Some(5ms), label }` | `run` 第 2 步 |
//! | 3 | 宿主侧两张表：`bind_event!`（`hello/ping` 与 `hello/pong`）+ `bind_service!`（`hello.greeter` 走类型化路径）+ `TimerPort`（`TimerService` 实现，`TokioTimerDriver` 真时钟） | 本文件顶部的绑定 + `run` 第 3 步 |
//! | 4 | 装 `wasm` 服务插件（`wasm_host.host_plugin()`） | `run` 第 4 步 |
//! | 5 | `WasmResolver`（内层 `StaticResolver` 装原生插件名单 + 外层 Wasm 路径解析）+ `LoaderPlugin` | `run` 第 5 步 |
//! | 6 | 建 entry 树：`./hello`（helloworld）与 `./greeter`（服务接口，供第 8 步热换） | `run` 第 6 步 |
//! | 7 | 等 entry 收敛、断言 `phase = Active`、终端出现 `helloworld` | `run` 第 7 步 |
//! | 8 | 热换：`./greeter` 换 0.1.0 → 0.2.0（服务由新版提供）；再换 0.3.0（`start` 里 trap）→ 旧版仍在服务、错误可见 | `run` 第 8 步（`reload_entry_with_rollback`） |
//! | 9 | 关停：`shutdown()` → `wasm` 注册表里没有 `Active` 实例、内核侧四类登记为 0 | `run` 第 9 步 |
//!
//! ## 怎么跑
//!
//! ```text
//! bash scripts/build-guest-fixtures.sh                                       # 干净 checkout 先跑这一条：预置 guest/hello/hello.wasm
//! cargo run -p cordis-runtime --features wasm --example wasm_host            # 默认 guest/hello
//! cargo run -p cordis-runtime --features wasm --example wasm_host -- guest/hello crates/cordis-wasm/tests/fixtures
//! ```
//!
//! 前置（**干净 checkout 先跑第一步**）：`bash scripts/build-guest-fixtures.sh` 会把 `hello.wasm` 放到
//! `guest/hello/hello.wasm`（与清单同目录）—— 它是 `guest/.gitignore` 里的构建产物、不进仓库，所以上面两条
//! `cargo run` 之前**先**跑这一条；热换那一幕的夹具在 `crates/cordis-wasm/tests/fixtures/{greeter-provider,reload-provider,reload-trap}`
//! （已提交进仓库）。本示例把两个插件目录的 `manifest.yaml` 与清单 `entry:` 指定的组件文件复制到
//! 临时目录后跑（**不写仓库**：宿主 crate 的 `git status` 干净；`TempWorkdir` 的 Drop 在成功或提前
//! 返回时都会把临时目录删掉 —— 目录里只有那两个文件，不搬整份源码树），`./hello` 与 `./greeter`
//! 都以那个临时目录为 `base_url`。
//!
//! ## 「换插件不重编宿主」（AC-12 的后半句）
//!
//! 这个 example 的构建图里**没有** `guest/` —— 插件在 guest 独立 workspace 里按 `wasm32-wasip2` 编成
//! 组件，宿主只在运行期读它的字节（`StdFileStore` → `WasmResolver`）。所以拿另一个插件目录跑同一条
//! 命令时，`examples/wasm_host` 的产物 hash 不变、宿主源码 `git status` 干净：这条结构性保证来自
//! `guest/` 不在宿主 workspace 的 members 里（`Cargo.toml`），不是靠人看。
//!
//! ## 终端里能看到什么（第 7 / 8 / 9 步的判据）
//!
//! 先看到 guest 的 `helloworld`（走内核 `Logger` → console exporter → `LogWriter`），再看到第 7 步的
//! entry 相位、第 8 步两次热换的结果（`ok=true restored=false` / `ok=false restored=true` + `wasm.reload`）、
//! 最后是第 9 步的计数行。`tests/wasm_smoke.rs` 用同一套接线顺序把这三步断言成用例。

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use cordis_core::{Context, CordisError, ErrorCode, LogRecord, LogSink, ServiceKey};
use cordis_loader::entry::EntryOptions;
use cordis_loader::fs::FileStore;
use cordis_loader::loader::{Loader, LoaderPlugin, LOADER_KEY};
use cordis_loader::observer::EntryPhase;
use cordis_loader::tree::EntryTree;
use cordis_plugin_timer::{TimerPlugin, TIMER_KEY};
use cordis_runtime::{
    yield_now, Runtime, RuntimeConfig, RuntimeHandle, StdFileStore, TokioTimerDriver, WasmConfig,
    WasmHost, WASM_SERVICE,
};
use cordis_wasm::{
    bind_event, reload_entry_with_rollback, Contract, InstancePhase, TimerPort, TimerServicePort,
    WasmRegistry,
};
use serde_json::{json, Value};

/// entry 的 id（配置行里写死，观察面按它查）。
const HELLO_ENTRY: &str = "hello";
/// 热换那条 entry 的 id（`./greeter`：提供 `cordis:plugin-services/greeter@0.1.0`）。
const GREETER_ENTRY: &str = "greeter";
/// 示例服务接口的全名（宿主绑定表的一行 + 热换那一步的判据）。
const GREETER: &str = "cordis:plugin-services/greeter@0.1.0";

// 第 3 步的第一张表：宿主事件表（`hello/ping` 与 `hello/pong` 两行，带载荷类型）。
bind_event!(pub HELLO_PING: "hello/ping" => "hello-ping": u32);
bind_event!(pub HELLO_PONG: "hello/pong" => "hello-pong": String);

/// 宿主侧的 greeter trait（第 3 步第二张表的类型面）：服务函数统一 `result<_, string>`。
pub trait Greeter {
    /// 打一次招呼。
    fn greet(&self, name: String) -> Result<String, String>;
    /// 已经打过几次招呼。
    fn calls(&self) -> Result<u32, String>;
}

// 第 3 步的第二张表：宿主绑定表的一行（`hello.greeter` 走类型化路径；W-M4-13 的演示不登记它，走动态桥）。
cordis_wasm::bind_service! {
    /// 宿主绑定表的一行：接口全名 ↔ 类型化代理 ↔ 原生 trait。
    pub GREETER_BINDING: "cordis:plugin-services/greeter@0.1.0" => GreeterProxy : Greeter {
        fn greet(name: String) -> Result<String, String>;
        fn calls() -> Result<u32, String>;
    }
}

/// 写 stdout 的宿主日志 sink（§9.3 第 1 步；不变式 6：出口由宿主给，插件不碰 stdout）。
///
/// 用 sink 而不是 `logger-console` 的 exporter：根 fiber 的**顶层 effect 是并发卸载的**
/// （`cordis-core` 的 `run_unload`），exporter 挂在插件 fiber 上，关机时可能先于 guest 的
/// `stop` / 清理回调被摘掉——那几条日志就看不见了。sink 挂在内核上、不随某个 fiber 走，
/// 所以装载与卸载两个方向的记录都能打到终端（这也是 `Runtime::install_log_sink` 的口径）。
struct StdoutSink;

impl LogSink for StdoutSink {
    fn log(&self, record: &LogRecord) {
        println!(
            "[{}] {} {}",
            record.level.as_str(),
            record.name,
            record.message
        );
    }
}

/// 驱动一次异步步骤（`block_on` 同时驱动内核的本地任务环）。
fn drive<F: std::future::Future>(
    handle: &RuntimeHandle,
    future: F,
) -> Result<F::Output, CordisError> {
    handle.block_on(future)
}

/// 把相对路径按当前目录补成绝对路径（loader 的 base_url 用绝对形态时 entry 的相对 name 才归一得准）。
fn absolute(path: &Path) -> Result<PathBuf, CordisError> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    let cwd = std::env::current_dir().map_err(|error| {
        CordisError::new(
            ErrorCode::Internal,
            format!("wasm_host: cannot read the current directory: {error}"),
        )
    })?;
    Ok(cwd.join(path))
}

/// 把一次 io 失败包成 `CordisError`（示例的宿主侧错误面）。
fn io_error(action: &str, error: std::io::Error) -> CordisError {
    CordisError::new(ErrorCode::Internal, format!("wasm_host: {action}: {error}"))
}

/// 从清单里读出 `entry:` 的文件名（v1 清单的固定一行 `entry: hello.wasm`）；只接受本目录下的平铺文件名。
fn manifest_entry(manifest: &str) -> Option<&str> {
    manifest.lines().find_map(|line| {
        let value = line.trim().strip_prefix("entry:")?.trim().trim_matches('"');
        let valid = !value.is_empty() && !value.contains('/') && !value.contains('\\');
        valid.then_some(value)
    })
}

/// 把一个插件目录**按清单复制**进 `dst`：只复制 `manifest.yaml` 与清单 `entry:` 指的那个组件文件
/// （**不整目录拷** —— 插件目录可能是一份源码树，整拷会把 `Cargo.toml` / `src/` 一起搬进临时目录）。
fn copy_plugin(source: &Path, destination: &Path) -> Result<(), CordisError> {
    std::fs::create_dir_all(destination)
        .map_err(|error| io_error("create the work directory", error))?;
    let manifest_path = source.join("manifest.yaml");
    let manifest = std::fs::read_to_string(&manifest_path)
        .map_err(|error| io_error(&format!("read {}", manifest_path.display()), error))?;
    let entry = manifest_entry(&manifest)
        .ok_or_else(|| {
            CordisError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "wasm_host: {} has no usable `entry:` line in its manifest",
                    source.display()
                ),
            )
        })?
        .to_owned();
    std::fs::write(destination.join("manifest.yaml"), manifest.as_bytes())
        .map_err(|error| io_error("copy the manifest", error))?;
    std::fs::copy(source.join(&entry), destination.join(&entry))
        .map_err(|error| io_error(&format!("copy {entry}"), error))?;
    Ok(())
}

/// 示例的临时工作目录：**Drop 时整棵删掉** —— 成功、提前 `return Err` 或某一步 `?` 都清干净，
/// 不在 `/tmp` 留残留（目录里只有各插件的 manifest 与 entry 指定的组件，不放整份源码树）。
struct TempWorkdir {
    path: PathBuf,
}

impl TempWorkdir {
    /// 建一个空目录（同一 pid 之前残留的旧目录先清掉）。
    fn create() -> Result<Self, CordisError> {
        let path = std::env::temp_dir().join(format!("cordis-wasm-host-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path)
            .map_err(|error| io_error("create the work directory", error))?;
        Ok(Self { path })
    }

    /// 目录路径（`base_url` 与两个插件目录都在它下面）。
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempWorkdir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// 宿主侧的类型化 greeter 代理（`ctx.get` 拿到绑定表登记的那一份）。
fn greeter_key() -> ServiceKey<GreeterProxy> {
    ServiceKey::new(GREETER)
}

/// 调一次 greeter 服务（第 7 / 8 步的判据：返回值里能读出是哪一版在服务）。
fn greet_host(root: &Context, who: &str) -> Result<String, CordisError> {
    let proxy = root.get(&greeter_key()).ok_or_else(|| {
        CordisError::new(
            ErrorCode::Internal,
            "wasm_host: the greeter proxy is not in the service table",
        )
    })?;
    Greeter::greet(&*proxy, who.to_owned()).map_err(|message| {
        CordisError::new(
            ErrorCode::Internal,
            format!("wasm_host: greet failed: {message}"),
        )
    })
}

/// 等一条 entry 收敛（loader 的在飞任务清空 + entry 的 phase 落定），返回收敛后的相位与错误。
fn settle_entry(
    handle: &RuntimeHandle,
    loader: &Loader,
    tree: &EntryTree,
    id: &str,
) -> Result<(EntryPhase, Option<String>), CordisError> {
    let _ = tree;
    drive(handle, loader.await_ready())?;
    let mut snapshot = loader.entry(id).ok_or_else(|| {
        CordisError::new(
            ErrorCode::Internal,
            format!("wasm_host: entry {id} vanished"),
        )
    })?;
    for _ in 0..64 {
        if matches!(
            snapshot.phase(),
            EntryPhase::Active | EntryPhase::Failed | EntryPhase::Disabled
        ) {
            break;
        }
        drive(handle, yield_now())?;
        snapshot = loader.entry(id).ok_or_else(|| {
            CordisError::new(
                ErrorCode::Internal,
                format!("wasm_host: entry {id} vanished"),
            )
        })?;
    }
    Ok((snapshot.phase(), snapshot.error().map(str::to_owned)))
}

/// 一次演示跑完之后的观察面（打印出来；断言在 `run` 里已经过）。
struct Observation {
    /// 第 7 步：`./hello` entry 的 phase（应为 `Active`）。
    hello_phase: EntryPhase,
    /// 第 7 步：`./greeter` entry 的 phase（应为 `Active`）。
    greeter_phase: EntryPhase,
    /// 第 7 步：服务返回值（旧版 0.1.0：`hello host`）。
    first_greeting: String,
    /// 第 8 步：第一次热换（0.1.0 → 0.2.0）的结果。
    swap_ok: bool,
    swap_restored: bool,
    /// 第 8 步：热换之后的服务返回值（`hello host from 0.2.0`）。
    swap_greeting: String,
    /// 第 8 步：第二次热换（0.3.0，`start` 里 trap）的结果与错误码。
    rollback_ok: bool,
    rollback_restored: bool,
    rollback_error: Option<String>,
    /// 第 8 步：装回之后的服务返回值（仍是 `hello host from 0.2.0`）。
    rollback_greeting: String,
    /// 第 9 步：关停之后的计数（都应为 0）。
    active_instances: usize,
    wasm_service: usize,
    event_hooks: usize,
    timer_pending: usize,
    root_effects: usize,
    ledger_entries: usize,
}

/// 跑一次演示：`plugin_dir` 是 hello 的插件目录，`swap_root` 是热换夹具的根（三个版本目录）。
fn run(plugin_dir: &str, swap_root: &str) -> Result<Observation, CordisError> {
    // 1. 建 Runtime + 装 console 日志 sink（§9.3 第 1 步：宿主的出口写 stdout，插件不碰 stdout）。
    let runtime = Runtime::builder(RuntimeConfig::default()).build()?;
    let handle = runtime.handle();
    let root: Context = runtime.root_context();
    root.install_log_sink(Rc::new(StdoutSink));

    // 2. 建 WasmHost（example 是活宿主：auto_tick 5ms 自动推进 epoch，不靠手动 advance_epoch）。
    let host = WasmHost::new(WasmConfig {
        auto_tick: Some(Duration::from_millis(5)),
        ..WasmConfig::default()
    });

    // 4. 装 wasm 服务插件（注册表观察面）。
    let wasm_service = root.plugin(host.host_plugin(), Value::Null)?;
    drive(&handle, wasm_service.await_settled())??;

    // 3′. 定时器宿主的注入物（第 3 步的 TimerPort）：M3 的 TimerPlugin（真时钟驱动）→ TimerService
    //     → TimerServicePort。
    let timer_fiber = root.plugin(
        TimerPlugin::new(Rc::new(TokioTimerDriver::new())),
        Value::Null,
    )?;
    drive(&handle, timer_fiber.await_settled())??;
    let timer_service = root.get(&TIMER_KEY).ok_or_else(|| {
        CordisError::new(
            ErrorCode::Internal,
            "wasm_host: the timer service is missing",
        )
    })?;
    let timer_port: Rc<dyn TimerPort> = Rc::new(TimerServicePort::new(timer_service.clone()));

    // 把两个插件目录按清单复制进临时工作目录（不写仓库）：./hello（helloworld）与 ./greeter（服务接口）。
    // 只复制 manifest 与 entry 指定的组件；目录由 Drop guard 清理（任何提前返回都不会留残留）。
    let source = absolute(Path::new(plugin_dir))?;
    let swap_source = absolute(Path::new(swap_root))?;
    let workdir = TempWorkdir::create()?;
    let hello_dir = workdir.path().join("hello");
    let greeter_dir = workdir.path().join("greeter");
    copy_plugin(&source, &hello_dir)?;
    copy_plugin(&swap_source.join("greeter-provider"), &greeter_dir)?;

    // 5. FileStore + 契约（第 3 步的两张表：事件表 + 服务绑定表 + TimerPort 注入）+ WasmResolver
    //    → LoaderPlugin。
    let store: Rc<dyn FileStore> = Rc::new(StdFileStore::new());
    let contract = Rc::new(
        Contract::builder()
            .event(HELLO_PING)
            .event(HELLO_PONG)
            .service(GREETER_BINDING)
            .timer(timer_port)
            .build(),
    );
    let resolver = host.resolver(Rc::clone(&store), contract);
    let base_url = workdir.path().join("cordis.example.yaml");
    let loader_fiber = root.plugin(
        LoaderPlugin::new(Rc::clone(&store), resolver),
        json!({ "base_url": base_url.display().to_string() }),
    )?;
    drive(&handle, loader_fiber.await_settled())??;
    let loader = root.get(&LOADER_KEY).ok_or_else(|| {
        CordisError::new(
            ErrorCode::Internal,
            "wasm_host: the loader service is missing",
        )
    })?;
    let tree = loader.entry_tree().clone();

    // 6. 建 entry 树：./hello（helloworld）与 ./greeter（服务接口，热换那一幕）。
    let mut ids = Vec::new();
    for (id, name) in [(HELLO_ENTRY, "./hello"), (GREETER_ENTRY, "./greeter")] {
        let options = EntryOptions::from_json(&json!({ "id": id, "name": name }));
        let created = drive(&handle, tree.create(options, None, None))?.map_err(|error| {
            CordisError::new(
                ErrorCode::LoaderEntryInvalid,
                format!("wasm_host: cannot create entry {id}: {error:?}"),
            )
        })?;
        ids.push(created);
    }
    let (hello_id, greeter_id) = (&ids[0], &ids[1]);

    // 7. 等 entry 收敛（loader 的在飞任务清空 + entry 的 phase 落定），断言 phase = Active。
    let (hello_phase, hello_error) = settle_entry(&handle, &loader, &tree, hello_id)?;
    let (greeter_phase, greeter_error) = settle_entry(&handle, &loader, &tree, greeter_id)?;
    if hello_phase != EntryPhase::Active {
        return Err(CordisError::new(
            ErrorCode::Internal,
            format!(
                "wasm_host: entry {hello_id} did not activate (phase = {}, error = {:?})",
                hello_phase.as_str(),
                hello_error
            ),
        ));
    }
    if greeter_phase != EntryPhase::Active {
        return Err(CordisError::new(
            ErrorCode::Internal,
            format!(
                "wasm_host: entry {greeter_id} did not activate (phase = {}, error = {:?})",
                greeter_phase.as_str(),
                greeter_error
            ),
        ));
    }
    // 第 7 步的服务面：旧版 0.1.0 在服务（回应不带版本标记）。
    let first_greeting = greet_host(&root, "host")?;

    // 8. 热换（§8.6 / §9.3 第 8 步）：换 0.2.0 —— 服务由新版提供；再换 0.3.0（start 里 trap）——
    //    旧版仍在服务、错误可见。
    copy_plugin(&swap_source.join("reload-provider"), &greeter_dir)?;
    let report = drive(&handle, reload_entry_with_rollback(&tree, greeter_id))??;
    if !(report.ok && !report.restored && report.to == EntryPhase::Active) {
        return Err(CordisError::new(
            ErrorCode::Internal,
            format!(
                "wasm_host: hot swap to 0.2.0 did not succeed: ok={} restored={} to={} error={:?}",
                report.ok,
                report.restored,
                report.to.as_str(),
                report.error
            ),
        ));
    }
    let swap_greeting = greet_host(&root, "host")?;
    if swap_greeting != "hello host from 0.2.0" {
        return Err(CordisError::new(
            ErrorCode::Internal,
            format!("wasm_host: the swapped service answered {swap_greeting:?}, expected the 0.2.0 wording"),
        ));
    }

    copy_plugin(&swap_source.join("reload-trap"), &greeter_dir)?;
    let report = drive(&handle, reload_entry_with_rollback(&tree, greeter_id))??;
    let rollback_error = report
        .error
        .as_ref()
        .map(|error| error.code.as_str().to_owned());
    if report.ok
        || !report.restored
        || report.to != EntryPhase::Active
        || rollback_error.as_deref() != Some("wasm.reload")
    {
        return Err(CordisError::new(
            ErrorCode::Internal,
            format!(
                "wasm_host: hot swap to 0.3.0 should roll back to the old version: ok={} restored={} to={} error={:?}",
                report.ok,
                report.restored,
                report.to.as_str(),
                report.error
            ),
        ));
    }
    // 旧版本（0.2.0）仍在服务。
    let rollback_greeting = greet_host(&root, "host")?;
    if rollback_greeting != swap_greeting {
        return Err(CordisError::new(
            ErrorCode::Internal,
            format!(
                "wasm_host: after the failed swap the old version should keep serving; got {rollback_greeting:?}"
            ),
        ));
    }

    // 观察面：wasm 服务（注册表快照）——走服务表读，证明观察面在服务里。
    let registry = root
        .service(WASM_SERVICE)
        .and_then(|value| value.downcast_ref::<WasmRegistry>().cloned())
        .ok_or_else(|| {
            CordisError::new(
                ErrorCode::Internal,
                "wasm_host: the wasm service is not available",
            )
        })?;
    let ledger_entries = registry.snapshot().len();
    let active_before_shutdown = registry
        .snapshot()
        .iter()
        .filter(|entry| entry.phase == InstancePhase::Active)
        .count();
    // 关停前：hello 与 greeter（装回的 0.2.0）两条 Active 实例。
    let expected_active = 2;
    if active_before_shutdown != expected_active {
        return Err(CordisError::new(
            ErrorCode::Internal,
            format!(
                "wasm_host: expected {expected_active} active instances before shutdown, got {active_before_shutdown}"
            ),
        ));
    }

    // 9. 关停：根 fiber 的 effect 卸载（guest 的 stop → 三条清理 → 丢 Store）。顶层 effect 是并发
    //    卸载的（cordis-core 的 run_unload），所以这里读的是「都清完」之后的观察面。
    drive(&handle, handle.shutdown())?;
    let active_instances = registry
        .snapshot()
        .iter()
        .filter(|entry| entry.phase == InstancePhase::Active)
        .count();
    let wasm_service = usize::from(root.service(WASM_SERVICE).is_some());
    let event_hooks = root.event_hook_count();
    let timer_pending = timer_service.ledger().pending;
    let root_effects = root.fiber().effects().len();
    let dangling_entries: Vec<String> = tree
        .entries()
        .iter()
        .filter(|entry| {
            entry
                .fiber()
                .is_some_and(|fiber| !fiber.effects().is_empty())
        })
        .map(|entry| entry.id().to_owned())
        .collect();

    let observation = Observation {
        hello_phase,
        greeter_phase,
        first_greeting,
        swap_ok: true,
        swap_restored: false,
        swap_greeting,
        rollback_ok: false,
        rollback_restored: true,
        rollback_error,
        rollback_greeting,
        active_instances,
        wasm_service,
        event_hooks,
        timer_pending,
        root_effects,
        ledger_entries,
    };

    if active_instances != 0
        || wasm_service != 0
        || event_hooks != 0
        || timer_pending != 0
        || root_effects != 0
        || !dangling_entries.is_empty()
    {
        return Err(CordisError::new(
            ErrorCode::Internal,
            format!(
                "wasm_host: shutdown left registrations behind: active={active_instances} wasm_service={wasm_service} event_hooks={event_hooks} timer_pending={timer_pending} root_effects={root_effects} dangling_entries={dangling_entries:?}"
            ),
        ));
    }

    // 临时工作目录由 `TempWorkdir` 的 Drop 清理（成功 / 提前返回都走它，不留在仓库或 /tmp 里）。
    Ok(observation)
}

fn main() {
    let plugin_dir = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "guest/hello".to_owned());
    let swap_root = std::env::args()
        .nth(2)
        .unwrap_or_else(|| "crates/cordis-wasm/tests/fixtures".to_owned());
    println!("== wasm_host 示例（方案 §9.3 的九步；hello 插件目录：{plugin_dir}；热换夹具根：{swap_root}） ==");
    match run(&plugin_dir, &swap_root) {
        Ok(observed) => {
            println!(
                "== 第 7 步：./hello entry phase = {}；./greeter entry phase = {}；服务 = {} ==",
                observed.hello_phase.as_str(),
                observed.greeter_phase.as_str(),
                observed.first_greeting
            );
            println!(
                "== 第 8 步：热换 0.2.0 → ok={} restored={}；服务 = {} ==",
                observed.swap_ok, observed.swap_restored, observed.swap_greeting
            );
            println!(
                "== 第 8 步：热换 0.3.0（start trap）→ ok={} restored={}；旧版仍在服务 = {}；错误 = {} ==",
                observed.rollback_ok,
                observed.rollback_restored,
                observed.rollback_greeting,
                observed.rollback_error.as_deref().unwrap_or("无")
            );
            println!(
                "== 第 9 步：账本 {ledger} 条 / Active 实例 = {} / wasm 服务 = {} / event hooks = {} / timer pending = {} / root effects = {} ==",
                observed.active_instances,
                observed.wasm_service,
                observed.event_hooks,
                observed.timer_pending,
                observed.root_effects,
                ledger = observed.ledger_entries
            );
            println!("== 关停完成 ==");
        }
        Err(error) => {
            println!("wasm_host 失败：{}: {}", error.code.as_str(), error.message);
            std::process::exit(1);
        }
    }
}
