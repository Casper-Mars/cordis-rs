//! # wasm_host 示例（M4 / T4；AC-12 的底本）
//!
//! §9.3 的九步里本卡覆盖 1–7 与 9（热换是 T9）：建 Runtime → 装 console 日志出口（`LogWriter` 写
//! stdout）→ 建 `WasmHost`（`auto_tick = 5ms`）→ 装 `wasm` 服务插件 → 建 `WasmResolver` +
//! `LoaderPlugin` → 建一条 `name: ./hello` 的 entry → 等收敛、读 entry 的 phase 与账本 → 关停。
//!
//! **T5 的宿主注入**（§6.4「两个宿主要给的注入物」）：装上 M3 的 `TimerPlugin`（`TokioTimerDriver`
//! 真时钟）→ 从 `ctx.get(&TIMER_KEY)` 取 `TimerService` → 包成 `TimerServicePort` 交给
//! `ContractBuilder::timer`（`cordis:plugin/timers@0.1.0` 的宿主实现）。guest 的 `timer` 能力走它；
//! 测试里同一份 `TimerServicePort` 用的是手控时钟（`ManualClock`，见 `crates/cordis-wasm/tests/timers.rs`）。
//!
//! ## 怎么跑
//!
//! ```text
//! cargo run -p cordis-runtime --features wasm --example wasm_host            # 默认 guest/hello
//! cargo run -p cordis-runtime --features wasm --example wasm_host -- guest/hello
//! ```
//!
//! 前置：`bash scripts/build-guest-fixtures.sh` 会把 `hello.wasm` 放到 `guest/hello/`（与清单同目录）；
//! 插件目录可以换成任何「清单 + 组件」的目录。
//!
//! ## 「换插件不重编宿主」（AC-12 的后半句）
//!
//! 这个 example 的构建图里**没有** `guest/` —— 插件在 guest 独立 workspace 里按 `wasm32-wasip2` 编成
//! 组件，宿主只在运行期读它的字节（`StdFileStore` → `WasmResolver`）。所以拿另一个插件目录跑同一条
//! 命令时，`examples/wasm_host` 的产物 hash 不变、宿主源码 `git status` 干净：这条结构性保证来自
//! `guest/` 不在宿主 workspace 的 members 里（`Cargo.toml`），不是靠人看。
//!
//! 终端会先看到 guest 的 `helloworld`（走内核 `Logger` → console exporter → `LogWriter`），
//! 再看到 entry / 账本 / 卸载的观察面。

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use cordis_core::{Context, CordisError, ErrorCode, LogRecord, LogSink};
use cordis_loader::entry::EntryOptions;
use cordis_loader::fs::FileStore;
use cordis_loader::loader::{LoaderPlugin, LOADER_KEY};
use cordis_loader::observer::EntryPhase;
use cordis_plugin_timer::{TimerPlugin, TIMER_KEY};
use cordis_runtime::{
    yield_now, Runtime, RuntimeConfig, RuntimeHandle, StdFileStore, TokioTimerDriver, WasmConfig,
    WasmHost, WASM_SERVICE,
};
use cordis_wasm::{Contract, TimerPort, TimerServicePort, WasmRegistry};
use serde_json::{json, Value};

/// entry 的 id（配置行里写死，观察面按它查）。
const ENTRY_ID: &str = "hello";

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

/// 一次演示跑完之后的观察面（打印出来）。
struct Observation {
    /// 激活之后 entry 的 phase（应为 `Active`）。
    entry_phase: EntryPhase,
    /// 激活失败时的原因（成功是 `None`）。
    entry_error: Option<String>,
    /// **关停之后**账本里的实例条数（取值与标签同名：读数发生在 `shutdown()` 之后 —— 账本条目
    /// 保留到宿主查询，所以这里仍是 1，只是 phase 已经 `Disposed`）。
    instances_after_shutdown: usize,
    /// 激活之后账本里这一实例的 phase（应为 `Active`）。
    phase_in_ledger: Option<String>,
    /// 关停之后账本里这一实例的 phase（应为 `Disposed`）。
    phase_after_shutdown: Option<String>,
}

/// 跑一次演示：`plugin_dir` 是「清单 + 组件」的插件目录（默认 `guest/hello`）。
fn run(plugin_dir: &str) -> Result<Observation, CordisError> {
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

    // 4′. 定时器宿主的注入物（§6.4）：M3 的 TimerPlugin（真时钟驱动）→ TimerService → TimerServicePort。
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
    let timer_port: Rc<dyn TimerPort> = Rc::new(TimerServicePort::new(timer_service));

    // 3 + 5. FileStore + 契约（带 TimerPort 注入） + WasmResolver → LoaderPlugin。
    let store: Rc<dyn FileStore> = Rc::new(StdFileStore::new());
    let contract = Rc::new(Contract::builder().timer(timer_port).build());
    let resolver = host.resolver(Rc::clone(&store), contract);
    let plugin_path = absolute(Path::new(plugin_dir))?;
    let leaf = plugin_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            CordisError::new(
                ErrorCode::ConfigInvalid,
                format!("wasm_host: {plugin_dir} is not a plugin directory"),
            )
        })?
        .to_owned();
    let base_url = plugin_path
        .parent()
        .ok_or_else(|| {
            CordisError::new(
                ErrorCode::ConfigInvalid,
                format!("wasm_host: {plugin_dir} has no parent directory"),
            )
        })?
        .join("cordis.example.yaml");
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

    // 6. 建一条 name: ./hello 的 entry（相对 specifier 按 base_url 归一）。
    let options = EntryOptions::from_json(&json!({
        "id": ENTRY_ID,
        "name": format!("./{leaf}"),
    }));
    let id = drive(&handle, tree.create(options, None, None))?.map_err(|error| {
        CordisError::new(
            ErrorCode::LoaderEntryInvalid,
            format!("wasm_host: cannot create entry {ENTRY_ID}: {error:?}"),
        )
    })?;

    // 7. 等 entry 收敛（loader 的在飞任务清空 + entry 的 phase 落定）。
    drive(&handle, loader.await_ready())?;
    let mut snapshot = loader.entry(&id).ok_or_else(|| {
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
        drive(&handle, yield_now())?;
        snapshot = loader.entry(&id).ok_or_else(|| {
            CordisError::new(
                ErrorCode::Internal,
                format!("wasm_host: entry {id} vanished"),
            )
        })?;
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
    // 账本按清单名索引（插件目录名 ≠ 清单名时 `find` 查不到），这里取最新一条快照。
    let phase_in_ledger = registry
        .snapshot()
        .last()
        .map(|entry| entry.phase.as_str().to_owned());
    // 9. 关停：根 fiber 的 effect 卸载（guest 的 stop → 三条清理 → 丢 Store）。顶层 effect 是并发
    //    卸载的（cordis-core 的 run_unload），所以这里读的是「都清完」之后的账本。
    drive(&handle, handle.shutdown())?;
    let phase_after_shutdown = registry
        .snapshot()
        .last()
        .map(|entry| entry.phase.as_str().to_owned());
    let observation = Observation {
        entry_phase: snapshot.phase(),
        entry_error: snapshot.error().map(str::to_owned),
        instances_after_shutdown: registry.snapshot().len(),
        phase_in_ledger,
        phase_after_shutdown,
    };

    if observation.entry_phase != EntryPhase::Active {
        return Err(CordisError::new(
            ErrorCode::Internal,
            format!(
                "wasm_host: entry {id} did not activate (phase = {}, error = {:?})",
                observation.entry_phase.as_str(),
                observation.entry_error
            ),
        ));
    }
    Ok(observation)
}

fn main() {
    let plugin_dir = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "guest/hello".to_owned());
    println!("== wasm_host 示例（插件目录：{plugin_dir}） ==");
    match run(&plugin_dir) {
        Ok(observed) => {
            println!("entry phase = {}", observed.entry_phase.as_str());
            println!(
                "账本里这一实例的 phase = {:?}（关停之后 = {:?}）",
                observed.phase_in_ledger, observed.phase_after_shutdown
            );
            println!(
                "关停之后账本里的实例条数 = {}",
                observed.instances_after_shutdown
            );
            println!("== 关停完成 ==");
        }
        Err(error) => {
            println!("wasm_host 失败：{}: {}", error.code.as_str(), error.message);
            std::process::exit(1);
        }
    }
}
