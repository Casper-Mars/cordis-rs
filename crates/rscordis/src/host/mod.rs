//! 宿主接线（M5 方案 §5.5 的启动十步 / §8.9 / §5.4 / §7.5）：`rscordis` 不带子命令时起宿主。
//!
//! ## 启动十步（§5.5，一步不落）
//!
//! | 步 | 做什么 | 落在哪 |
//! | --- | --- | --- |
//! | 1 | 读 `host.yaml`（缺失用默认）、`cordis.lock`（解析不了 → 托管 entry 逐条报 `plugin.lock_broken`，宿主不拒绝启动）、两条 yaml 的存在性 | [`Host::start`] 开头 |
//! | 2 | 建 `Runtime` + 日志 sink（stderr，格式沿用 M4 的 `[level] name message`） | [`Host::start`] 第 2 步 |
//! | 3 | 建 `WasmHost`（D-M5-17 的 `WasmConfig`：空事件表、无服务绑定表、`dynamic_services = false`、`auto_tick = Some(5ms)`、`label = "wasm"`、`limits` 取 `host.yaml` 或默认） | 第 3 步 |
//! | 4 | 装 `wasm` 服务插件（注册表观察面）与 `timer` 原生插件（`TokioTimerDriver`） | 第 4 步 |
//! | 5 | 建契约：`Contract::builder().timer(TimerServicePort)` | 第 5 步 |
//! | 6 | `StdFileStore` + 解析器链（`StoreResolver` → `StaticResolver` → `WasmResolver`） | 第 6 步 |
//! | 7 | 装 `LoaderPlugin`：`base_url = <home>/cordis.yaml` | 第 7 步 |
//! | 8 | 两条 `cordis:include` 根：`id: user` → `cordis.yaml`（存在才挂）、`id: managed` → `plugins.yaml`（存在才挂）；都不存在 = 空宿主（打一行提示，不报错） | 第 8 步 |
//! | 9 | `loader.await_ready()` → 启动清单（`entry` / `name` / `version` / `dir`，§8.9）与每个 entry 的 `id / phase`（失败带 `code` 与消息） | 第 9 步 |
//! | 10 | 等信号：SIGINT / SIGTERM → `shutdown_timeout(5s)` → 退出 0；关停期间第二个信号 → 立刻退出 1 | [`Host::serve`] + [`signals`] |
//!
//! ## 契约面（D-M5-17）
//!
//! **空事件表**、**无服务绑定表**、四个宿主接口（`log` / `timer` / `effect` / `event`）恒在（M4 编进宿主的
//! 常量）；`WasmConfig { dynamic_services: false, auto_tick: Some(5ms), limits, label: "wasm" }`。
//! 本期 rscordis **不提供任何宿主事件、也不提供任何宿主自定义服务**：插件声明的事件 / import 的服务接口
//! 在宿主表里没有 → `wasm.interface_missing`（装上就失败，不静默）。
//!
//! ## 坏 entry 不拖垮宿主（§8.9）
//!
//! 某条 entry 解析 / 激活失败 → 该 entry 留 `Failed`（`loader.module_not_found` / `internal` 的消息里带
//! `plugin.*` / `wasm.*` 码），其余 entry 照常 `Active`、宿主进程不退出。**只有启动前置失败**
//! （`cordis.lock` 读不了、两条 yaml 读不了）才非 0 退出（码与退出码按 §7.3 的表）。
//!
//! ## 日志行（stderr，可机读）
//!
//! - `[info] rscordis root id=<user|managed> file=<path>`：挂上的 include 根（空宿主时是
//!   `empty home: neither cordis.yaml nor plugins.yaml exists; nothing to load` 一行提示）；
//! - `[info] rscordis manifest entry=<id> name=<name> version=<version> dir=<dir>`：启动清单（§8.9）；
//! - `[info] rscordis entry=<id> phase=<phase>`（失败：`... code=<code> message=<message>`）；
//! - `[info] rscordis shutdown active=<n> residual=<n>`：关停摘要（§10.1）。
//!
//! 插件自己的日志沿用 M4（`[info] wasm:<name> … phase=Active`），走同一个 stderr sink。

pub mod signals;
pub mod store_resolver;

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use cordis_core::{Context, CordisError, Fiber, LogRecord, LogSink};
use cordis_loader::entry::EntryOptions;
use cordis_loader::fs::FileStore;
use cordis_loader::loader::{LoaderPlugin, LOADER_KEY};
use cordis_loader::observer::{EntryPhase, EntrySnapshot};
use cordis_loader::resolve::{
    plugin_factory, PluginResolver, StaticResolver, CORDIS_INCLUDE, DEFAULT_SCOPE_MARKERS,
};
use cordis_loader::tree::EntryTree;
use cordis_plugin_store::{Home, Lock};
use cordis_plugin_timer::{TimerPlugin, TimerService, TIMER_KEY};
use cordis_runtime::{Runtime, RuntimeConfig, RuntimeHandle, StdFileStore, TokioTimerDriver};
use cordis_wasm::{
    Contract, InstancePhase, TimerPort, TimerServicePort, WasmConfig, WasmHost, WasmRegistry,
    WASM_SERVICE,
};
use serde_json::{json, Value};

use self::signals::{shutdown_on_signals, ServeOutcome, Signals, TokioSignals};
use self::store_resolver::{LockState, StoreResolver};
use crate::cli::GlobalFlags;
use crate::error::{self, CliError, ENTRIES_BROKEN, INTERNAL, LOCK_BROKEN};
use crate::resolve::HostSettings;

/// 关停总超时（§5.5 第 10 步：`shutdown_timeout(5s)`）。
pub const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// rscordis 自己那几行日志的 logger 名（`[info] rscordis ...`）。
pub const LOG_NAME: &str = "rscordis";

/// 宿主契约的 `WasmConfig.label`（D-M5-17：`"wasm"`）。
pub const WASM_LABEL: &str = "wasm";

/// 用户 entry 树的 include 根 id（`cordis.yaml`）。
pub const ROOT_USER: &str = "user";

/// 托管 entry 树的 include 根 id（`plugins.yaml`）。
pub const ROOT_MANAGED: &str = "managed";

/// 托管根子树里 entry 的完整 id 前缀（`managed:` + 局部 id；与 `EntryTree::SEP` 同一条分隔符）。
/// 启动清单行与相位行都用这个全 id（同一个 `entry=` 字段只有一种口径）。
const MANAGED_PREFIX: &str = "managed:";

/// 原生注册名（§5.4 的 StaticResolver 那一层：rscordis 只注册 `timer`）。
pub const NATIVE_TIMER: &str = "timer";

/// stderr 的日志 sink（§5.5 第 2 步）：格式沿用 M4 的 `[level] name message`。
#[derive(Debug)]
struct StderrSink;

impl LogSink for StderrSink {
    fn log(&self, record: &LogRecord) {
        eprintln!(
            "[{}] {} {}",
            record.level.as_str(),
            record.name,
            record.message
        );
    }
}

/// 启动清单的一行（§8.9：`entry` / `name` / `version` / `dir`）。
///
/// `entry` 用**树里的完整 entry id**（托管 entry 带 `managed:` 前缀，如 `managed:helloworld`）——
/// 与第 9 步相位行 `entry=<id>` 同一口径（两行按同一个 id 对得上；早期版本清单行用局部 id，
/// 评审指出同一字段两种口径，已统一成全 id）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestLine {
    /// 托管 entry 的**完整树 id**（`managed:<id>`；与相位行的 `entry=` 同一口径）。
    pub entry: String,
    /// 插件名（`plugins.yaml` 行的 `name`，也是锁里的键）。
    pub name: String,
    /// 当前 `active` 版本（锁里那个）。
    pub version: String,
    /// 安装目录 `<home>/plugins/<name>/<version>/`。
    pub dir: String,
}

impl ManifestLine {
    /// 日志正文（不带 `[info] rscordis ` 前缀）。
    pub fn render(&self) -> String {
        format!(
            "manifest entry={} name={} version={} dir={}",
            self.entry, self.name, self.version, self.dir
        )
    }
}

/// 关停摘要（§10.1）：`active` 实例数与残留登记数。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShutdownSummary {
    /// `wasm` 注册表里 `Active` 实例数（关停后应为 0）。
    pub active: usize,
    /// 残留登记数（`wasm` 服务 / 事件监听 / timer 未结 / 根 effect / entry 上的 effect）。
    pub residual: usize,
}

impl ShutdownSummary {
    /// 日志正文（不带 `[info] rscordis ` 前缀）。
    pub fn render(&self) -> String {
        format!("shutdown active={} residual={}", self.active, self.residual)
    }
}

/// 就绪的宿主（§5.5 的 1–9 步跑完、等信号之前）。
pub struct Host {
    /// 保住执行器（句柄只是编号 + 线程 id，`Runtime` 丢掉后句柄就指不到任何东西）；只持有、不读。
    _runtime: Runtime,
    handle: RuntimeHandle,
    root: Context,
    tree: EntryTree,
    wasm: Rc<WasmHost>,
    contract: Rc<Contract>,
    registry: WasmRegistry,
    timer: Rc<TimerService>,
    wasm_config: WasmConfig,
    manifest: Vec<ManifestLine>,
    entries: Vec<EntrySnapshot>,
}

impl std::fmt::Debug for Host {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Host")
            .field("entries", &self.entries.len())
            .field("manifest", &self.manifest.len())
            .field("wasm_config", &self.wasm_config)
            .finish()
    }
}

impl Host {
    /// 起宿主：§5.5 的 1–9 步（起出来就已经 `await_ready` 并打过启动清单）。
    ///
    /// # Errors
    ///
    /// 只有**启动前置失败**才回错（非 0 退出）：`cordis.lock` 读不了（`plugin.lock_broken`，退出 7）、
    /// `cordis.yaml` / `plugins.yaml` 读不了（`plugin.entries_broken`，退出 7）、`host.yaml` 不合法
    /// （`plugin.usage`，退出 2）、宿主自身装不起来（`plugin.internal`，退出 1）。
    /// **entry 级的失败不在这里**：留在快照里（`Failed`），宿主照常起。
    pub fn start(home: &Home) -> Result<Self, CliError> {
        // 第 1 步：读 host.yaml（缺失用默认）、cordis.lock、两条 yaml 的存在性。
        let settings = HostSettings::load(home)?;
        let lock = load_lock(home)?;
        let roots = Roots::probe(home)?;

        // 第 2–5 步：Runtime + 日志 sink、WasmHost（D-M5-17 的 WasmConfig）、wasm / timer 服务插件、
        // 契约。这一段抽成 [`build_wasm_stack`]，探针（§5.6）复用同一份接线，不另写一套「像宿主的」。
        let WasmStack {
            runtime,
            handle,
            root,
            wasm,
            contract,
            timer,
            wasm_config,
            registry,
        } = build_wasm_stack(home, &settings, Rc::new(StderrSink))?;

        // 第 6 步：FileStore + 解析器链（StoreResolver → StaticResolver → WasmResolver）。
        let store: Rc<dyn FileStore> = Rc::new(StdFileStore::new());
        let wasm_resolver = wasm.resolver(Rc::clone(&store), Rc::clone(&contract));
        let native = Rc::new(StaticResolver::new(scope_markers()));
        // StaticResolver 那一层（§5.4 的「原生注册名」）：rscordis 只注册 `timer`。
        //
        // 注意这里的 `timer` **只为兼容原生注册名**，是**另一个** `TimerPlugin` / `TimerService`
        // 实例（每次 `spawn` 新建一个 `TokioTimerDriver` + `TimerService`），与第 4 步装在 root 上的
        // 那个**不是同一实例** —— 第 4 步那个才是契约 `TimerPort` 与宿主 timer 的来源。手写
        // `name: timer` 的 entry 会与第 4 步的 timer 撞同一个服务名 `timer`：`Context::provide` 对同
        // label 重复 provide 回 `lifecycle.service_conflict`（不覆盖旧表），该 entry 落 `Failed`、
        // 宿主本身不挂。「`timer` 不得作托管插件名」的安装期保留名校验（`plugin.name_reserved`，
        // D-M5-22）归 T4，本卡不做。
        native.register(
            NATIVE_TIMER,
            plugin_factory(|| TimerPlugin::new(Rc::new(TokioTimerDriver::new()))),
        );
        let resolver: Rc<dyn PluginResolver> = Rc::new(StoreResolver::new(
            home.clone(),
            lock.clone(),
            Rc::clone(&wasm_resolver),
            native,
        ));

        // 第 7 步：装 LoaderPlugin（base_url = <home>/cordis.yaml）。
        let base_url = home.cordis_yaml();
        let loader_fiber = root
            .plugin(
                LoaderPlugin::new(Rc::clone(&store), resolver),
                json!({ "base_url": base_url.display().to_string() }),
            )
            .map_err(internal)?;
        settle(&handle, &loader_fiber)?;
        let loader = root.get(&LOADER_KEY).ok_or_else(|| {
            CliError::new(
                INTERNAL,
                "the loader service is missing after installing the loader plugin",
            )
        })?;
        let tree = loader.entry_tree().clone();

        // 第 8 步：两条 cordis:include 根（存在才挂；都不存在 = 空宿主，打一行提示）。
        mount_roots(&handle, &tree, &roots)?;

        // 第 9 步：等收敛 → 启动清单与每个 entry 的相位。
        handle.block_on(loader.await_ready()).map_err(internal)?;
        let entries = loader.snapshot();
        let manifest = manifest_lines(home, &lock, &entries);
        for line in &manifest {
            log_line(&line.render());
        }
        for snapshot in &entries {
            log_line(&entry_line(snapshot));
        }

        Ok(Self {
            _runtime: runtime,
            handle,
            root,
            tree,
            wasm,
            contract,
            registry,
            timer,
            wasm_config,
            manifest,
            entries,
        })
    }

    /// 启动时拍下的每条 entry 快照（顺序同 `Loader::snapshot`）。
    pub fn entries(&self) -> &[EntrySnapshot] {
        &self.entries
    }

    /// 启动清单（§8.9：`entry` / `name` / `version` / `dir`）。
    pub fn manifest(&self) -> &[ManifestLine] {
        &self.manifest
    }

    /// 宿主用的 `WasmConfig`（D-M5-17）。
    pub fn wasm_config(&self) -> &WasmConfig {
        &self.wasm_config
    }

    /// 宿主用的契约（D-M5-17：空事件表、无服务绑定表、TimerPort）。
    pub fn contract(&self) -> &Rc<Contract> {
        &self.contract
    }

    /// 它装的 `WasmHost`（`auto_tick` 的 ticker 线程观察面：`auto_tick_running()`）。
    pub fn wasm_host(&self) -> &Rc<WasmHost> {
        &self.wasm
    }

    /// 等信号并关停（第 10 步）：第一个信号 → `shutdown_timeout(5s)` → [`ServeOutcome::Shutdown`]；
    /// 关停期间第二个信号 → 立刻 [`ServeOutcome::Interrupted`]（不把关停等完）。
    pub fn serve<S: Signals>(self, signals: &mut S) -> ServeOutcome {
        let handle = self.handle;
        let outcome = match handle.block_on(shutdown_on_signals(
            signals,
            handle.shutdown_timeout(SHUTDOWN_TIMEOUT),
        )) {
            Ok(outcome) => outcome,
            // block_on 只有在错线程 / 执行器没了时才回错：先打一行 `shutdown failed: …`（别静默），
            // 再按「没关成」处理（退出 1）。
            Err(error) => {
                log_error(&format!(
                    "shutdown failed: {}: {}",
                    error.code.as_str(),
                    error.message
                ));
                ServeOutcome::Interrupted
            }
        };
        if outcome == ServeOutcome::Shutdown {
            let summary = self.summary();
            log_line(&summary.render());
        }
        outcome
    }

    /// 直接关停（不等信号：`shutdown_timeout(5s)` + 一行关停摘要）。
    pub fn shutdown(self) -> ShutdownSummary {
        let handle = self.handle;
        let _ = handle.block_on(handle.shutdown_timeout(SHUTDOWN_TIMEOUT));
        let summary = self.summary();
        log_line(&summary.render());
        summary
    }

    /// 关停后的观察面：`Active` 实例数与残留登记数（§10.1 的关停摘要）。
    fn summary(&self) -> ShutdownSummary {
        shutdown_counts(&self.root, &self.tree, &self.registry, &self.timer)
    }
}

/// 宿主契约栈（§5.5 的第 2–5 步）：`Runtime` + 日志 sink、`WasmHost`（D-M5-17 的 `WasmConfig`）、
/// `wasm` 服务插件与 `timer` 原生插件、契约（空事件表、无服务绑定表、`TimerPort`）与注册表观察面。
///
/// 抽出来是为了让探针（§5.6）与宿主用**同一份**接线：契约、限额、`WasmResolver` 的来源都是这里，
/// 探针不另写一套「像宿主的」契约（拆解计划 §4 第 4 条）。
pub(crate) struct WasmStack {
    /// 保住执行器（句柄只是编号 + 线程 id）；只持有、不读。
    pub(crate) runtime: Runtime,
    /// 运行时句柄。
    pub(crate) handle: RuntimeHandle,
    /// 根上下文（wasm / timer 服务装在这里）。
    pub(crate) root: Context,
    /// `WasmHost`（引擎 + 注册表观察面）。
    pub(crate) wasm: Rc<WasmHost>,
    /// 契约（D-M5-17：空事件表、无服务绑定表、`TimerPort`）。
    pub(crate) contract: Rc<Contract>,
    /// timer 服务（契约 `TimerPort` 的来源，也是残留观察面）。
    pub(crate) timer: Rc<TimerService>,
    /// 宿主用的 `WasmConfig`。
    pub(crate) wasm_config: WasmConfig,
    /// `wasm` 注册表观察面（关停摘要 / 探针断言用）。
    pub(crate) registry: WasmRegistry,
}

/// 宿主与 `doctor` 共用的 `WasmConfig`（D-M5-17）：空事件表 / 无服务绑定由契约面管；这里只有限额、
/// `auto_tick`、`label` 与 `dynamic_services = false`。**唯一一份正文**——`build_wasm_stack`（宿主 / 探针 /
/// `doctor` 的 D6）与 `doctor` 的 D16（`WasmConfig::validate`）都调它，不各造一份配置。
pub(crate) fn wasm_config(settings: &HostSettings) -> WasmConfig {
    WasmConfig {
        limits: settings.wasm.limits,
        auto_tick: Some(Duration::from_millis(settings.wasm.auto_tick_ms)),
        label: WASM_LABEL.to_owned(),
        dynamic_services: false,
    }
}

/// 建宿主契约栈（§5.5 的第 2–5 步）：宿主与探针共用这一份接线。
///
/// `sink` 是日志 sink：宿主给 stderr sink，探针给静默 sink（§5.6 第 ① 步）。
pub(crate) fn build_wasm_stack(
    home: &Home,
    settings: &HostSettings,
    sink: Rc<dyn LogSink>,
) -> Result<WasmStack, CliError> {
    // 第 2 步：建 Runtime + 日志 sink。
    let runtime = Runtime::builder(RuntimeConfig::default())
        .build()
        .map_err(internal)?;
    let handle = runtime.handle();
    let root = runtime.root_context();
    root.install_log_sink(sink);

    // 第 3 步：建 WasmHost（D-M5-17 的 WasmConfig）：配置正文只有一份，在 [`wasm_config`]。
    let wasm_config = wasm_config(settings);
    let wasm =
        WasmHost::try_new(wasm_config.clone()).map_err(|error| wasm_config_error(home, &error))?;

    // 第 4 步：装 wasm 服务插件与 timer 原生插件（TokioTimerDriver）。
    let wasm_fiber = root
        .plugin(wasm.host_plugin(), Value::Null)
        .map_err(internal)?;
    settle(&handle, &wasm_fiber)?;
    let timer_fiber = root
        .plugin(
            TimerPlugin::new(Rc::new(TokioTimerDriver::new())),
            Value::Null,
        )
        .map_err(internal)?;
    settle(&handle, &timer_fiber)?;
    let timer = root.get(&TIMER_KEY).ok_or_else(|| {
        CliError::new(
            INTERNAL,
            "the timer service is missing after installing the timer plugin",
        )
    })?;

    // 第 5 步：建契约（D-M5-17：空事件表、无服务绑定表、TimerPort）。
    let timer_port: Rc<dyn TimerPort> = Rc::new(TimerServicePort::new(timer.clone()));
    let contract = Rc::new(Contract::builder().timer(timer_port).build());
    let registry = wasm_registry(&root)?;

    Ok(WasmStack {
        runtime,
        handle,
        root,
        wasm,
        contract,
        timer,
        wasm_config,
        registry,
    })
}

/// 关停后的观察面（§10.1 / §5.6）：`Active` 实例数与残留登记数（`wasm` 服务 / 事件监听 / timer 未结 /
/// 根 effect / entry 上的 effect）。
pub(crate) fn shutdown_counts(
    root: &Context,
    tree: &EntryTree,
    registry: &WasmRegistry,
    timer: &TimerService,
) -> ShutdownSummary {
    let active = registry
        .snapshot()
        .iter()
        .filter(|entry| entry.phase == InstancePhase::Active)
        .count();
    let dangling = tree
        .entries()
        .iter()
        .filter(|entry| {
            entry
                .fiber()
                .is_some_and(|fiber| !fiber.effects().is_empty())
        })
        .count();
    let residual = usize::from(root.service(WASM_SERVICE).is_some())
        + root.event_hook_count()
        + timer.ledger().pending
        + root.fiber().effects().len()
        + dangling;
    ShutdownSummary { active, residual }
}

/// `rscordis` 无子命令（T3 / §5.5 / §7.1 的 Host 行）：起宿主、等信号、关停。
///
/// 退出码：0（关停跑完）；1（关停期间第二个信号 / 启动前置失败里的 `plugin.internal`）；其余按
/// [crate::error::exit_code_for] 的表（`plugin.lock_broken` / `plugin.entries_broken` → 7、
/// `plugin.usage` → 2）。
pub fn run(global: &GlobalFlags) -> Result<(), CliError> {
    let home = Home::discover(global.home.as_deref()).map_err(CliError::from)?;
    // 信号先装好（install 返回前处理器已就位）：宿主启动后不会漏掉早到的信号。
    let mut signals = TokioSignals::install()?;
    let host = Host::start(&home)?;
    match host.serve(&mut signals) {
        ServeOutcome::Shutdown => Ok(()),
        ServeOutcome::Interrupted => Err(error::interrupted()),
    }
}

/// 两条 include 根：`cordis.yaml`（`user`）与 `plugins.yaml`（`managed`）的存在性（第 1 步探好）。
struct Roots {
    user: Option<PathBuf>,
    managed: Option<PathBuf>,
}

impl Roots {
    /// 探两条 yaml：不存在 → 不挂；存在 → 必须**读得了**（读不了 = 启动前置失败，`plugin.entries_broken`）。
    ///
    /// 「读不了」的判据是 `read_to_string` 失败（权限 / 不是文件 / 是目录…）。**解析不了**不在这里拒：
    /// 那是 include 载体自己的 `loader.config_file` 错误，落在 entry 上（宿主照常起）。
    fn probe(home: &Home) -> Result<Self, CliError> {
        Ok(Self {
            user: probe_root(&home.cordis_yaml())?,
            managed: probe_root(&home.plugins_yaml())?,
        })
    }
}

/// 一条 yaml 根：不存在 → `None`；存在且读得了 → `Some(path)`；存在但读不了 → 启动前置失败。
fn probe_root(path: &Path) -> Result<Option<PathBuf>, CliError> {
    let label = path.display().to_string();
    match std::fs::read_to_string(path) {
        Ok(_) => Ok(Some(path.to_path_buf())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(CliError::new(
            ENTRIES_BROKEN,
            format!("{label}: cannot read entry tree: {error}"),
        )),
    }
}

/// 挂 include 根（第 8 步）：存在的那条才挂；两条都挂上时先 `user` 后 `managed`；都不存在 = 空宿主。
fn mount_roots(handle: &RuntimeHandle, tree: &EntryTree, roots: &Roots) -> Result<(), CliError> {
    let mut mounted = 0usize;
    for (id, path) in [(ROOT_USER, &roots.user), (ROOT_MANAGED, &roots.managed)] {
        let Some(path) = path else { continue };
        let file = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(id)
            .to_owned();
        let options = EntryOptions::from_json(&json!({
            "id": id,
            "name": CORDIS_INCLUDE,
            "config": { "path": file },
        }));
        handle
            .block_on(tree.create(options, None, None))
            .map_err(internal)?
            .map_err(|error| {
                CliError::new(
                    INTERNAL,
                    format!("cannot mount the {id} include root: {error}"),
                )
            })?;
        log_line(&format!("root id={id} file={}", path.display()));
        mounted += 1;
    }
    if mounted == 0 {
        log_line("empty home: neither cordis.yaml nor plugins.yaml exists; nothing to load");
    }
    Ok(())
}

/// 读 `cordis.lock`（第 1 步）：
///
/// - 缺文件 → 空表（合法）；
/// - **读不了**（I/O 错）→ 启动前置失败（`plugin.lock_broken`，退出 7）；
/// - **解析不了** → [`LockState::Broken`]（**不拒启动**：托管 entry 逐条报 `plugin.lock_broken`）。
fn load_lock(home: &Home) -> Result<LockState, CliError> {
    let path = home.lock_file();
    let label = path.display().to_string();
    match std::fs::read_to_string(&path) {
        Ok(text) => match Lock::parse(&text, &label) {
            Ok(lock) => Ok(LockState::Ready(lock)),
            Err(error) => Ok(LockState::Broken(error.message().to_owned())),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(LockState::Ready(Lock::empty()))
        }
        Err(error) => Err(CliError::new(
            LOCK_BROKEN,
            format!("{label}: cannot read cordis.lock: {error}"),
        )),
    }
}

/// 启动清单（§8.9）：只列**托管根子树**里、且在锁里有 `active` 的那些 entry（按树里的顺序）。
///
/// `entry` 取快照的**完整 id**（`managed:<id>`），与相位行同一个口径：两行按同一个 id 对得上
/// （评审 minor：原先清单行用 `plugins.yaml` 的局部 id、相位行用全 id，同一个 `entry=` 字段两种写法）。
/// 只认托管根的直接子项（`managed:group:child` 这类嵌套子树里的行不算托管 entry）；托管根自己
/// （`managed`，不是插件）与 `user` 子树也都不列。
///
/// 锁解析不了 / `plugins.yaml` 解析不了时清单为空：那两种情况由 entry 的相位行报（`Failed` + 码），
/// 不在这里另造一条错误。
fn manifest_lines(home: &Home, lock: &LockState, entries: &[EntrySnapshot]) -> Vec<ManifestLine> {
    let LockState::Ready(lock) = lock else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    for snapshot in entries {
        let Some(local) = snapshot.id().strip_prefix(MANAGED_PREFIX) else {
            continue;
        };
        if local.is_empty() || local.contains(EntryTree::SEP) {
            continue;
        }
        let name = snapshot.name();
        let Some(plugin) = lock.plugin(name) else {
            continue;
        };
        let Some(active) = plugin.active.as_deref() else {
            continue;
        };
        let dir = home.version_dir(name, active);
        lines.push(ManifestLine {
            entry: snapshot.id().to_owned(),
            name: name.to_owned(),
            version: active.to_owned(),
            dir: dir.display().to_string(),
        });
    }
    lines
}

/// 一条 entry 的相位行（第 9 步）：`entry=<id> phase=<phase>`；`Failed` 带 `code` 与消息。
pub fn entry_line(snapshot: &EntrySnapshot) -> String {
    let phase = snapshot.phase().as_str();
    match snapshot.error() {
        Some(error) if snapshot.phase() == EntryPhase::Failed => {
            let (code, message) = split_error(error);
            format!(
                "entry={} phase={} code={} message={}",
                snapshot.id(),
                phase,
                code,
                message
            )
        }
        _ => format!("entry={} phase={}", snapshot.id(), phase),
    }
}

/// 错误文本拆成 `code` 与消息（`CordisError::to_string` 的 `<code>: <message> (<details>)` 形态）。
pub(crate) fn split_error(error: &str) -> (&str, &str) {
    match error.split_once(": ") {
        Some((code, message)) => (code, message),
        None => (error, ""),
    }
}

/// 写一行 rscordis 自己的日志（stderr；`[info] rscordis <line>`）。
fn log_line(line: &str) {
    eprintln!("[info] {LOG_NAME} {line}");
}

/// 写一行 rscordis 自己的失败日志（stderr；`[error] rscordis <line>`）。
fn log_error(line: &str) {
    eprintln!("[error] {LOG_NAME} {line}");
}

/// 插件的可用性 / 激活失败包成 CLI 错误（`plugin.internal`，退出 1）：宿主自己的启动前置失败。
fn internal(error: CordisError) -> CliError {
    CliError::new(
        INTERNAL,
        format!("{}: {}", error.code.as_str(), error.message),
    )
}

/// `host.yaml` 的 wasm 配置不合法（`config.invalid`）→ `plugin.usage`（退出 2），与 T2 / T6 的
/// `host.yaml` 口径同一档。
///
/// **宿主与 `doctor` 的 D16 共用这一份格式化**（文件 + `wasm config:` + 码 + 原因；`doctor` 拿
/// `.message()` 当 finding 的 message），不各拼一份消息。
pub(crate) fn wasm_config_error(home: &Home, error: &CordisError) -> CliError {
    error::usage_error(
        crate::cli::ROOT_USAGE,
        format!(
            "{}: wasm config: {}: {}",
            home.host_yaml().display(),
            error.code.as_str(),
            error.message
        ),
    )
}

/// `StaticResolver` 的项目标记探测：目录里有没有 `.cordis` / `cordis.toml`（loader 的默认口径；
/// loader 不碰文件系统，这一问由宿主答）。
fn scope_markers() -> impl Fn(&Path) -> bool + 'static {
    |dir: &Path| {
        DEFAULT_SCOPE_MARKERS
            .iter()
            .any(|marker| dir.join(marker).exists())
    }
}

/// 等一个 fiber 落定（装载 / 卸载收敛）；失败原样成 `plugin.internal`。
fn settle(handle: &RuntimeHandle, fiber: &Fiber) -> Result<(), CliError> {
    let result = handle.block_on(fiber.await_settled()).map_err(internal)?;
    result.map_err(internal)
}

/// 从 `wasm` 服务拿注册表观察面（关停摘要的 `Active` 实例数从它来）。
fn wasm_registry(root: &Context) -> Result<WasmRegistry, CliError> {
    root.service(WASM_SERVICE)
        .and_then(|value| value.downcast_ref::<WasmRegistry>().cloned())
        .ok_or_else(|| CliError::new(INTERNAL, "the wasm service is not available"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resolve::{WasmSettings, DEFAULT_REF_TEMPLATE};
    use cordis_wasm::WasmLimits;

    /// `WasmConfig` 只有一份正文（`wasm_config`）：`build_wasm_stack` 建栈用的那一份与它逐字段相同
    /// （`doctor` 的 D16 校验与 D6 也调同一个 `wasm_config`）。同一份 `host.yaml` 的 `limits` / `auto_tick_ms`
    /// 在宿主栈与 `doctor` 那里取值一致——改口径只改 `wasm_config` 一处，不会漏判。
    #[test]
    fn wasm_config_is_the_single_source_for_host_and_doctor() {
        let settings = HostSettings {
            registry_default: None,
            ref_template: DEFAULT_REF_TEMPLATE.to_owned(),
            wasm: WasmSettings {
                limits: WasmLimits {
                    max_instances: 3,
                    ..WasmLimits::default()
                },
                auto_tick_ms: 7,
            },
        };
        let expected = wasm_config(&settings);
        assert_eq!(expected.limits.max_instances, 3);
        assert_eq!(
            expected.limits.memory_bytes,
            WasmLimits::default().memory_bytes
        );
        assert_eq!(expected.auto_tick, Some(Duration::from_millis(7)));
        assert_eq!(expected.label, WASM_LABEL);
        assert!(!expected.dynamic_services);

        // 建栈（宿主 / 探针 / doctor 的 D6 同一份接线）用的就是这一份，不另造一份配置。
        let temp = std::env::temp_dir().join(format!(
            "rscordis-wasm-config-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        let home = Home::resolve(Some(&temp), None, None, &temp).expect("resolve temp home");
        let stack = build_wasm_stack(&home, &settings, Rc::new(crate::probe::SilentSink))
            .expect("build the wasm stack");
        assert_eq!(stack.wasm_config, expected);
        assert_eq!(stack.wasm.config().limits.max_instances, 3);
        assert_eq!(
            stack.wasm.config().auto_tick,
            Some(Duration::from_millis(7))
        );
        drop(stack);
        let _ = std::fs::remove_dir_all(&temp);
    }
}
