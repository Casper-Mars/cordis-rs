//! # cordis-plugin-host（#6 第三阶段）
//!
//! 宿主侧插件运行时接入：把 `cordis-plugin-manager` 安装到 store 的真实 Wasm Component
//! 通过上游 `cordis-wasm` 的 `WasmResolver` / `WasmHost` / `Loader` / `EntryTree` 装进
//! `cordis-runtime`，不新造 PluginBackend、不改内核。
//!
//! 口径（第三阶段定案）：
//! - `enabled` 只是 lockfile 里的宿主意图；**active 只来自本宿主进程里真实的实例/句柄**；
//! - 激活前按 `grants.json` 做 capability 门：未确认/被拒 → `plugin.grant_required`（exit 3）；
//! - 运行时能力闭集 `log/timer/effect/event`；`net/fs` 与未知能力在 #5 不授 WASI 前明确拒绝；
//! - 升级新增能力未授权时 fail-closed：manager `upgrade_bytes` 不切换 lock 指针，旧实例保持；
//! - 已验证激活的插件热换走上游 `reload_entry_with_rollback`，失败自动装回旧实例并回滚 lock。
//!
//! AC-09 隔离门：`--no-default-features` 时整个 wasm 会话不编（空 lib 仍可编译）。
#![cfg(feature = "wasm")]

impl From<cordis_plugin_distribution::DistError> for HostError {
    fn from(e: cordis_plugin_distribution::DistError) -> Self {
        Self::new(e.code(), e.to_string(), None, e.exit_code())
    }
}

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use cordis_core::{Context, CordisError, LogRecord, LogSink};
use cordis_loader::entry::EntryOptions;
use cordis_loader::fs::{FileError, FileStore};
use cordis_loader::loader::{Loader, LoaderPlugin, LOADER_KEY};
use cordis_loader::observer::EntryPhase;
use cordis_loader::tree::EntryTree;
use cordis_plugin_distribution::signature::TrustedSignatures;
use cordis_plugin_distribution::{
    install_indexed, pull_and_verify, pull_indexed, MarketIndex, OciClient, OciReference,
    SignaturePolicy, TrustRoot, UreqTransport, VerifiedPull,
};
use cordis_plugin_manager::{
    parse_manifest, HostApiVersion, SignatureInfo, StdHostIo, Store, VerifiedPackage,
    VersionChange, VersionRecord,
};
use cordis_plugin_timer::{TimerPlugin, TIMER_KEY};
use cordis_runtime::{
    yield_now, Runtime, RuntimeConfig, RuntimeHandle, TokioTimerDriver, WasmConfig, WasmHost,
    WASM_SERVICE,
};
use cordis_wasm::{
    reload_entry_with_rollback, Contract, InstancePhase, TimerPort, TimerServicePort, WasmRegistry,
};
use serde_json::{json, Value};

#[cfg(test)]
mod transaction_tests;
mod virtual_files;
use virtual_files::VirtualFiles;

/// 默认宿主插件 API 版本：权威源 `cordis-wasm` 的 `CONTRACT_VERSION = 0.1.0`。
pub const CONTRACT_VERSION: &str = cordis_wasm::CONTRACT_VERSION;
/// 退出码：校验 / 状态 / 授权要求。
pub const EXIT_VALIDATION: i32 = 3;
/// 退出码：宿主 IO 写入失败。
pub const EXIT_WRITE: i32 = 5;

/// 宿主运行时错误（带机读码与退出码；`wasm.*` 码原样透传）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostError {
    /// 机读错误码（`plugin.*` 或上游 `wasm.*`）。
    pub code: String,
    /// 人读消息。
    pub message: String,
    /// 修复提示。
    pub hint: Option<String>,
    /// 进程退出码。
    pub exit: i32,
}

impl HostError {
    pub fn new(code: &str, message: impl Into<String>, hint: Option<&str>, exit: i32) -> Self {
        Self {
            code: code.to_owned(),
            message: message.into(),
            hint: hint.map(str::to_owned),
            exit,
        }
    }

    /// 用法错误（exit 2）。
    pub fn usage(message: impl Into<String>) -> Self {
        Self {
            code: "plugin.usage".to_owned(),
            message: message.into(),
            hint: Some(
                "用法：cordis --store <DIR> [--host-api <VER>] plugin <add|list|inspect|upgrade|rollback|remove|enable|disable|activate|deactivate|status|runtime-status|grant|deny|revoke|grants|doctor|search|show|verify|push> ...；status/runtime-status 会在本宿主会话对 enabled 插件触发启动扫描并真实实例化后才报告 active，仅启用意图而无授权/启动成功时不写 active".to_owned(),
            ),
            exit: 2,
        }
    }

    fn from_wasm(error: CordisError, action: &str) -> Self {
        let code = error.code.as_str();
        let exit = if code == "plugin.write_failed" {
            EXIT_WRITE
        } else {
            EXIT_VALIDATION
        };
        Self::new(
            code,
            format!("{action} 失败：{}: {}", error.code.as_str(), error.message),
            None,
            exit,
        )
    }
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for HostError {}

impl From<cordis_plugin_manager::Error> for HostError {
    fn from(error: cordis_plugin_manager::Error) -> Self {
        let code = error.code();
        let exit = if code == "plugin.write_failed" || code == "plugin.read_failed" {
            EXIT_WRITE
        } else {
            EXIT_VALIDATION
        };
        let hint = match code {
            "plugin.grant_required" => {
                Some("先用 rscordis plugin grant <NAME> <CAPABILITY> 授权后重试")
            }
            "plugin.grant_invalid" => {
                Some("能力必须是请求集合里的项或 canonical 能力词 log/timer/effect/event")
            }
            "plugin.store_error" => Some("查看 list / inspect / doctor 确认安装与 lock 状态"),
            _ => Some("按机读错误码修复后重试"),
        };
        Self::new(code, error.to_string(), hint, exit)
    }
}

/// 捕获插件日志的 sink（CLI 可装 stdout sink；库默认丢弃）。
#[derive(Debug, Default, Clone)]
pub struct CaptureSink {
    lines: Rc<RefCell<Vec<String>>>,
}

impl LogSink for CaptureSink {
    fn log(&self, record: &LogRecord) {
        self.lines.borrow_mut().push(format!(
            "{} {} {}",
            record.level.as_str(),
            record.name,
            record.message
        ));
    }
}

impl CaptureSink {
    /// 已捕获的日志行。
    pub fn lines(&self) -> Vec<String> {
        self.lines.borrow().clone()
    }
}

/// 一个已激活插件的运行时报告（active 只来自本进程实测）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivationReport {
    /// 插件名。
    pub name: String,
    /// 激活的版本。
    pub version: String,
    /// entry id。
    pub entry_id: String,
    /// entry 相位（Active 才是成功）。
    pub phase: String,
    /// wasm 实例 id（账本实测）。
    pub instance_id: u64,
    /// wasm 实例相位（Active 才是成功）。
    pub instance_phase: String,
    /// 本进程是否真有 active 实例（来自账本）。
    pub active: bool,
}

/// 宿主会话：一个 Runtime + WasmHost + Loader/EntryTree + manager Store。
pub struct HostSession {
    runtime: Runtime,
    handle: RuntimeHandle,
    root: Context,
    store: Store,
    fs: Rc<VirtualFiles>,
    resolver: Rc<cordis_wasm::WasmResolver>,
    tree: EntryTree,
    loader: Rc<Loader>,
    registry: WasmRegistry,
    active: BTreeMap<String, ActivationReport>,
    _timer_fiber: cordis_core::Fiber,
    _loaded: bool,
    #[cfg(test)]
    fail_restore_read: bool,
}

const BASE_URL: &str = "/runtime/cordis.yaml";

/// 本地包三元组：`(manifest.yaml, cordis-package.yaml, 产物字节)`。
type PackageBytes = (Vec<u8>, Vec<u8>, Vec<u8>);

fn drive<F: std::future::Future>(
    handle: &RuntimeHandle,
    future: F,
) -> Result<F::Output, CordisError> {
    handle.block_on(future)
}

impl HostSession {
    /// 建会话：本地无签名包可用；带签名的包不会在没有信任根时启动。
    pub fn new(
        store_root: impl Into<PathBuf>,
        host_api: &str,
        sink: Option<Rc<dyn LogSink>>,
    ) -> Result<Self, HostError> {
        Self::with_store(open_store(store_root.into(), host_api)?, sink)
    }

    /// 建会话并指定可信公钥和签名策略。
    pub fn with_trust_root(
        store_root: impl Into<PathBuf>,
        host_api: &str,
        sink: Option<Rc<dyn LogSink>>,
        trust_root: TrustRoot,
        policy: SignaturePolicy,
    ) -> Result<Self, HostError> {
        let store = open_store(store_root.into(), host_api)?
            .with_signature_verifier(Box::new(TrustedSignatures::new(trust_root, policy)));
        Self::with_store(store, sink)
    }

    /// 用调用方提供的 store、IO 和验签策略建会话。
    pub fn with_store(store: Store, sink: Option<Rc<dyn LogSink>>) -> Result<Self, HostError> {
        Self::build_with(store, sink, |timer| {
            Contract::builder().timer(timer).build()
        })
    }

    fn build_with(
        store: Store,
        sink: Option<Rc<dyn LogSink>>,
        contract: impl FnOnce(Rc<dyn TimerPort>) -> Contract,
    ) -> Result<Self, HostError> {
        let runtime = Runtime::builder(RuntimeConfig::default())
            .build()
            .map_err(|e| HostError::from_wasm(e, "创建 Runtime"))?;
        let handle = runtime.handle();
        let root = runtime.root_context();
        if let Some(sink) = sink {
            root.install_log_sink(sink);
        }
        let wasm_host = WasmHost::new(WasmConfig {
            auto_tick: Some(Duration::from_millis(5)),
            ..WasmConfig::default()
        });
        let registry = wasm_host.registry();
        let wasm_fiber = root
            .plugin(wasm_host.host_plugin(), Value::Null)
            .map_err(|e| HostError::from_wasm(e, "挂载 wasm 服务插件"))?;
        drive(&handle, wasm_fiber.await_settled())
            .map_err(|e| HostError::from_wasm(e, "等待 wasm 服务插件"))?
            .map_err(|e| HostError::from_wasm(e, "wasm 服务插件初始化"))?;

        let timer_fiber = root
            .plugin(
                TimerPlugin::new(Rc::new(TokioTimerDriver::new())),
                Value::Null,
            )
            .map_err(|e| HostError::from_wasm(e, "挂载 timer 插件"))?;
        drive(&handle, timer_fiber.await_settled())
            .map_err(|e| HostError::from_wasm(e, "等待 timer 插件"))?
            .map_err(|e| HostError::from_wasm(e, "timer 插件初始化"))?;
        let timer_service = root.get(&TIMER_KEY).ok_or_else(|| {
            HostError::new(
                "plugin.runtime_error",
                "timer 服务不可用",
                None,
                EXIT_VALIDATION,
            )
        })?;
        let timer_port: Rc<dyn TimerPort> = Rc::new(TimerServicePort::new(timer_service.clone()));
        let contract = Rc::new(contract(timer_port));
        let fs = Rc::new(VirtualFiles::default());
        let fs_dyn: Rc<dyn FileStore> = fs.clone();
        let resolver = wasm_host.resolver(Rc::clone(&fs_dyn), contract);
        let loader_fiber = root
            .plugin(
                LoaderPlugin::new(Rc::clone(&fs_dyn), resolver.clone()),
                json!({ "base_url": BASE_URL }),
            )
            .map_err(|e| HostError::from_wasm(e, "挂载 loader 插件"))?;
        drive(&handle, loader_fiber.await_settled())
            .map_err(|e| HostError::from_wasm(e, "等待 loader 插件"))?
            .map_err(|e| HostError::from_wasm(e, "loader 插件初始化"))?;
        let loader = root.get(&LOADER_KEY).ok_or_else(|| {
            HostError::new(
                "plugin.runtime_error",
                "loader 服务不可用",
                None,
                EXIT_VALIDATION,
            )
        })?;
        let tree = loader.entry_tree().clone();
        Ok(Self {
            runtime,
            handle,
            root,
            store,
            fs,
            resolver,
            tree,
            loader,
            registry,
            active: BTreeMap::new(),
            _timer_fiber: timer_fiber,
            _loaded: true,
            #[cfg(test)]
            fail_restore_read: false,
        })
    }

    /// 底层 store（只读查询）。
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// 已激活报告（本进程实测）。
    pub fn active_reports(&self) -> &BTreeMap<String, ActivationReport> {
        &self.active
    }

    /// 当前 wasm 账本里 phase=Active 的实例数（本进程实测）。
    pub fn active_instance_count(&self) -> usize {
        self.registry
            .snapshot()
            .iter()
            .filter(|entry| entry.phase == InstancePhase::Active)
            .count()
    }

    /// 账本快照摘要（name/version/phase）。
    pub fn instance_summaries(&self) -> Vec<(String, String, String)> {
        self.registry
            .snapshot()
            .iter()
            .map(|s| {
                (
                    s.name.clone(),
                    s.version.clone(),
                    s.phase.as_str().to_owned(),
                )
            })
            .collect()
    }

    /// 供测试注入一次虚拟读取失败，模拟解析服务的普通 IO 错误。
    #[doc(hidden)]
    pub fn inject_next_read_failure(&mut self) {
        self.fs
            .fail_next_read(FileError::Other("injected read failure".to_owned()));
    }

    fn prepare_virtual(
        &self,
        name: &str,
        record: &VersionRecord,
    ) -> Result<VerifiedPackage, HostError> {
        // 真正使用的字节来自同一次读取和校验；绝不在验签后重新从磁盘加载。
        Ok(self.store.read_activation_package(name, record)?)
    }

    /// 等一条 entry 收敛并检查账本实例。
    fn settle(
        &self,
        entry_id: &str,
        name: &str,
        version: &str,
    ) -> Result<ActivationReport, HostError> {
        drive(&self.handle, self.loader.await_ready())
            .map_err(|e| HostError::from_wasm(e, "等待 loader 收敛"))?;
        let mut phase = EntryPhase::Pending;
        let mut err: Option<String> = None;
        for _ in 0..128 {
            let snapshot = self.loader.entry(entry_id).ok_or_else(|| {
                HostError::new("plugin.runtime_error", "entry 丢失", None, EXIT_VALIDATION)
            })?;
            phase = snapshot.phase();
            err = snapshot.error().map(str::to_owned);
            if matches!(
                phase,
                EntryPhase::Active | EntryPhase::Failed | EntryPhase::Disabled
            ) {
                break;
            }
            drive(&self.handle, yield_now()).map_err(|e| HostError::from_wasm(e, "驱动内核"))?;
        }
        if phase != EntryPhase::Active {
            let message = err.unwrap_or_else(|| format!("entry phase={}", phase.as_str()));
            return Err(HostError::new(
                "plugin.activate_failed",
                format!(
                    "插件 {name} 激活失败（entry phase={}）：{message}",
                    phase.as_str()
                ),
                Some("查看条目的 wasm.* 错误码；未能激活时不会写 enabled"),
                EXIT_VALIDATION,
            ));
        }
        self.observe_active(entry_id, name, version)
    }

    fn observe_active(
        &self,
        id: &str,
        name: &str,
        version: &str,
    ) -> Result<ActivationReport, HostError> {
        let instances = self.registry.snapshot();
        let mut active = instances
            .iter()
            .filter(|item| item.name == name && item.phase == InstancePhase::Active);
        let instance = active.next().filter(|item| item.version == version);
        if self.loader.entry(id).map(|entry| entry.phase()) != Some(EntryPhase::Active)
            || instance.is_none()
            || active.next().is_some()
        {
            return Err(HostError::new(
                "plugin.state_inconsistent",
                format!("插件 {name}@{version} 没有唯一且匹配的 Active entry 和实例"),
                None,
                EXIT_VALIDATION,
            ));
        }
        let instance = instance.expect("verified active instance");
        Ok(ActivationReport {
            name: name.to_owned(),
            version: version.to_owned(),
            entry_id: id.to_owned(),
            phase: entry_phase_name(EntryPhase::Active),
            instance_id: instance.id.get(),
            instance_phase: instance.phase.as_str().to_owned(),
            active: true,
        })
    }

    /// 当前 Wasm 与宿主计时器、事件资源的实际占用。账本保留 Disposed 历史行。
    pub fn live_resources(&self) -> RuntimeResources {
        RuntimeResources {
            stores: self.registry.live_count(),
            event_hooks: self.root.event_hook_count(),
            timer_pending: self
                .root
                .get(&TIMER_KEY)
                .map_or(0, |service| service.ledger().pending),
        }
    }

    /// 激活已安装包；缓存仅在字节、授权、实例身份全部有效时才能命中。
    pub fn activate(&mut self, name: &str) -> Result<ActivationReport, HostError> {
        let desired = self
            .store
            .inspect(name)
            .map_err(HostError::from)
            .and_then(|info| self.prepare_virtual(name, &info.current));
        let package = match desired {
            Ok(package) => package,
            Err(error) => return Err(self.cleanup_error(name, error)),
        };
        let dir = virtual_dir(name);
        if let Some(report) = self.active_for(name) {
            if self.active.get(name) == Some(&report)
                && self.fs.get(&dir).as_deref() == Some(&package)
            {
                return Ok(report);
            }
        }
        // 不只丢报告。先等原 entry 及其 Store/事件/定时器真正释放。
        self.deactivate(name)?;
        let version = package.manifest.version.clone();
        self.fs.replace(dir, Some(Rc::new(package)));
        let id = entry_id(name);
        let options =
            EntryOptions::from_json(&json!({ "id": id, "name": format!("./plugins/{name}") }));
        let activation = drive(&self.handle, self.tree.create(options, None, None))
            .map_err(|e| HostError::from_wasm(e, "创建 entry"))
            .and_then(|result| {
                result.map_err(|e| {
                    HostError::new(
                        "plugin.activate_failed",
                        format!("创建 entry 失败：{e:?}"),
                        None,
                        EXIT_VALIDATION,
                    )
                })
            })
            .and_then(|created| self.settle(&created, name, &version));
        match activation {
            Ok(report) => {
                self.active.insert(name.to_owned(), report.clone());
                Ok(report)
            }
            Err(error) => Err(self.cleanup_error(name, error)),
        }
    }

    fn cleanup_error(&mut self, name: &str, mut error: HostError) -> HostError {
        if let Err(cleanup) = self.deactivate(name) {
            error.message.push_str(&format!("；清理失败：{cleanup}"));
            error.hint = Some("检查 doctor；此会话的资源可能尚未释放".to_owned());
        }
        error
    }

    /// 停用实际 entry 并等待资源释放；失败时保留用于重试的追踪信息。
    pub fn deactivate(&mut self, name: &str) -> Result<usize, HostError> {
        let fallback = entry_id(name);
        let id = self
            .active
            .get(name)
            .map_or(fallback.as_str(), |report| report.entry_id.as_str());
        if self.loader.entry(id).is_some() {
            drive(&self.handle, self.tree.remove(id))
                .map_err(|e| HostError::from_wasm(e, "移除 entry"))?
                .map_err(|e| {
                    HostError::new(
                        "plugin.runtime_error",
                        format!("移除 entry 失败：{e:?}"),
                        None,
                        EXIT_VALIDATION,
                    )
                })?;
            drive(&self.handle, self.loader.await_ready())
                .map_err(|e| HostError::from_wasm(e, "等待 loader 收敛"))?;
        }
        // 不把 Failed 等仍持有资源的实例当成已释放。Disposed 历史账本行可以保留。
        for _ in 0..16 {
            if self.registry.live_count_for(name) == 0 {
                self.active.remove(name);
                self.fs.replace(virtual_dir(name), None);
                return Ok(0);
            }
            drive(&self.handle, yield_now()).map_err(|e| HostError::from_wasm(e, "驱动清理"))?;
        }
        Err(HostError::new(
            "plugin.runtime_error",
            format!("停用后插件 {name} 仍有未释放的实例"),
            None,
            EXIT_VALIDATION,
        ))
    }

    /// 启用：先真实激活（能力门 + Wasm），成功后才写 enabled 意图；写锁失败则撤回实例。
    pub fn enable(&mut self, name: &str) -> Result<ActivationReport, HostError> {
        let report = self.activate(name)?;
        if let Err(error) = self.store.set_enabled(name, true) {
            return Err(self.cleanup_error(name, error.into()));
        }
        Ok(report)
    }

    /// 停用：真实释放实例后再写 enabled=false 意图。
    pub fn disable(&mut self, name: &str) -> Result<usize, HostError> {
        let remaining = self.deactivate(name)?;
        self.store.set_enabled(name, false)?;
        Ok(remaining)
    }

    /// 启动所有 `enabled` 且能力已授权的插件（返回成功与跳过/失败清单）。
    pub fn start_enabled(&mut self) -> (Vec<ActivationReport>, Vec<(String, HostError)>) {
        let mut ok = Vec::new();
        let mut failed = Vec::new();
        let lock = match self.store.load_lockfile() {
            Ok(lock) => lock,
            Err(e) => return (ok, vec![("(lock)".to_owned(), e.into())]),
        };
        for (name, entry) in lock.plugins {
            if !entry.enabled {
                continue;
            }
            match self.activate(&name) {
                Ok(report) => ok.push(report),
                Err(error) => failed.push((name, error)),
            }
        }
        (ok, failed)
    }

    /// 校验实际宿主接口并安装已拉取的包，不启动或改写启用意图。
    pub fn install_pulled(
        &self,
        reference: &OciReference,
        verified: &VerifiedPull,
    ) -> Result<cordis_plugin_manager::Outcome, HostError> {
        self.preflight_component(Rc::new(package_from_pull(verified)))?;
        Ok(self.store.install_bytes(
            &reference.original,
            &verified.pulled.manifest_yaml,
            &verified.pulled.package_yaml,
            &verified.pulled.wasm,
            verified.signature.clone(),
        )?)
    }

    /// 升级本地包；运行中插件先试热换，成功后才落盘。
    pub fn upgrade(&mut self, name: &str, source_dir: &Path) -> Result<UpgradeReport, HostError> {
        let (runtime, sidecar, wasm) = read_package_dir(source_dir)?;
        let change = self.store.prepare_upgrade_bytes(
            name,
            &source_dir.display().to_string(),
            &runtime,
            &sidecar,
            &wasm,
            SignatureInfo::unverified(),
        )?;
        self.apply_version_change(change, "升级")
    }

    /// 升级分发侧已拉取的包，使用与本地升级一致的实际热换事务。
    pub fn upgrade_pulled(
        &mut self,
        name: &str,
        reference: &OciReference,
        verified: VerifiedPull,
    ) -> Result<UpgradeReport, HostError> {
        let pulled = verified.pulled;
        let change = self.store.prepare_upgrade_bytes(
            name,
            &reference.original,
            &pulled.manifest_yaml,
            &pulled.package_yaml,
            &pulled.wasm,
            verified.signature,
        )?;
        self.apply_version_change(change, "升级")
    }

    /// 先对目标版本做实时校验；失败不变更当前 lock、虚拟包或实例。
    pub fn rollback(&mut self, name: &str) -> Result<UpgradeReport, HostError> {
        let change = self.store.prepare_rollback(name)?;
        self.apply_version_change(change, "回滚")
    }

    fn apply_version_change(
        &mut self,
        change: VersionChange,
        action: &str,
    ) -> Result<UpgradeReport, HostError> {
        self.store.check_version_activation(&change)?;
        let name = change.package().manifest.name.clone();
        let from = change.prior().version.clone();
        let version = change.target().version.clone();
        let dir = virtual_dir(&name);
        let prior_record = change.prior().clone();
        let before = match self.active_for(&name) {
            Some(report) => {
                let before = self
                    .fs
                    .get(&dir)
                    .filter(|package| package.manifest.version == from)
                    .ok_or_else(|| {
                        HostError::new(
                            "plugin.state_inconsistent",
                            format!("{name} 没有与当前版本 {from} 对应的虚拟包"),
                            None,
                            EXIT_VALIDATION,
                        )
                    })?;
                if self
                    .store
                    .check_activation_snapshot(&before, &prior_record)
                    .is_ok()
                {
                    Some((report, before))
                } else {
                    // 既然旧包现在不允许启动，就不能交给上游热换的自动装回路径。
                    None
                }
            }
            None => None,
        };
        let Some((old, before)) = before else {
            self.deactivate(&name)?;
            self.preflight_component(Rc::new(change.package().clone()))?;
            self.store.commit_version_change(change)?;
            return Ok(UpgradeReport {
                name,
                from,
                version,
                runtime_active: false,
                message: "stored; not started in this host session".to_owned(),
            });
        };
        self.fs
            .replace(dir, Some(Rc::new(change.package().clone())));
        let swapped = self.hot_swap(&old.entry_id, &name, &version, action);
        match swapped.and_then(|report| {
            self.store.commit_version_change(change)?;
            Ok(report)
        }) {
            Ok(report) => {
                self.active.insert(name.clone(), report);
                Ok(UpgradeReport {
                    name,
                    from,
                    version,
                    runtime_active: true,
                    message: "hot-swapped and committed".to_owned(),
                })
            }
            Err(error) => Err(self.restore_after_failure(&old, &prior_record, before, error)),
        }
    }

    fn hot_swap(
        &self,
        id: &str,
        name: &str,
        version: &str,
        action: &str,
    ) -> Result<ActivationReport, HostError> {
        let report = drive(&self.handle, reload_entry_with_rollback(&self.tree, id))
            .map_err(|error| HostError::from_wasm(error, action))?
            .map_err(|error| HostError::from_wasm(error, action))?;
        if report.ok && !report.restored && report.to == EntryPhase::Active {
            return self.observe_active(id, name, version);
        }
        Err(report.error.map_or_else(
            || {
                HostError::new(
                    "plugin.activate_failed",
                    format!("{action}后 entry 处于 {}", report.to.as_str()),
                    None,
                    EXIT_VALIDATION,
                )
            },
            |error| HostError::from_wasm(error, action),
        ))
    }

    fn restore_after_failure(
        &mut self,
        old: &ActivationReport,
        prior_record: &VersionRecord,
        previous: Rc<VerifiedPackage>,
        mut error: HostError,
    ) -> HostError {
        let dir = virtual_dir(&old.name);
        self.fs.replace(dir.clone(), Some(previous.clone()));
        // 解析阶段失败时旧实例仍在；激活阶段失败时上游可能已用旧工厂装回了新 ID。
        // 写 lock 失败发生在成功热换之后，此时用旧的虚拟快照重新装配，不依赖改变后的磁盘。
        let restored = self
            .store
            .check_activation_snapshot(&previous, prior_record)
            .map_err(HostError::from)
            .and_then(|()| {
                self.observe_active(&old.entry_id, &old.name, &old.version)
                    .or_else(|_| {
                        #[cfg(test)]
                        if std::mem::take(&mut self.fail_restore_read) {
                            self.fs.fail_next_read(FileError::Other(
                                "injected restore read failure".to_owned(),
                            ));
                        }
                        let result = drive(&self.handle, self.tree.reload_entry(&old.entry_id))
                            .map_err(|e| HostError::from_wasm(e, "装回前一运行实例"))?
                            .map_err(|e| HostError::from_wasm(e.into(), "装回前一运行实例"))?;
                        if let Some(e) = result.current {
                            return Err(HostError::from_wasm(e, "装回前一运行实例"));
                        }
                        self.settle(&old.entry_id, &old.name, &old.version)
                    })
            });
        let runtime_restored = restored.is_ok();
        match restored {
            Ok(report) => {
                self.active.insert(old.name.clone(), report);
            }
            Err(cause) => {
                error.message.push_str(&format!("；恢复实例失败：{cause}"));
                error = self.cleanup_error(&old.name, error);
                self.fs.replace(dir, Some(previous));
                error.hint = Some(
                    "版本指针未由本次操作提交；原实例未恢复，请检查 doctor 后重新启动".to_owned(),
                );
            }
        }
        error.message.push_str(&format!("；lock_committed=false, runtime_files_restored=true, runtime_restored={runtime_restored}"));
        error
    }

    fn preflight_component(&self, package: Rc<VerifiedPackage>) -> Result<(), HostError> {
        // 只解析及校验当前宿主可满足的接口，不调用任何 guest 生命周期入口。
        let path = "/runtime/.preflight";
        self.fs.replace(PathBuf::from(path), Some(package));
        let result = self.resolver.load(path);
        self.fs.replace(PathBuf::from(path), None);
        result
            .map(|_| ())
            .map_err(|e| HostError::from_wasm(e, "检查组件接口"))
    }

    /// 卸载：先真实停用并等账本无 Active 实例，再摘 lock/grants/目录。
    pub fn remove(&mut self, name: &str) -> Result<CleanupReport, HostError> {
        self.deactivate(name)?;
        self.store.remove(name)?;
        let report = CleanupReport {
            name: name.to_owned(),
            active_instances: self
                .registry
                .snapshot()
                .iter()
                .filter(|s| s.name == name && s.phase == InstancePhase::Active)
                .count(),
            event_hooks: self.root.event_hook_count(),
            ledger_entries: self.registry.snapshot().len(),
        };
        Ok(report)
    }

    /// 关停会话，即使某个 entry 报错也继续清理其它 entry 和 Runtime。
    pub fn shutdown(mut self) -> Result<ShutdownReport, HostError> {
        let names: BTreeSet<String> = self
            .active
            .keys()
            .cloned()
            .chain(self.registry.snapshot().into_iter().map(|item| item.name))
            .collect();
        let timer = self.root.get(&TIMER_KEY);
        let mut problems = Vec::new();
        for name in names {
            if let Err(error) = self.deactivate(&name) {
                problems.push(error.to_string());
            }
        }
        if let Err(error) = drive(&self.handle, self.handle.shutdown()) {
            problems.push(HostError::from_wasm(error, "shutdown").to_string());
        }
        let report = ShutdownReport {
            active_instances: self.active_instance_count(),
            live_stores: self.registry.live_count(),
            event_hooks: self.root.event_hook_count(),
            timer_pending: timer.as_ref().map_or(0, |service| service.ledger().pending),
            wasm_service: usize::from(self.root.service(WASM_SERVICE).is_some()),
            root_effects: self.root.fiber().effects().len(),
            ledger_entries: self.registry.snapshot().len(),
        };
        let _ = &self.runtime;
        if report.active_instances != 0
            || report.live_stores != 0
            || report.event_hooks != 0
            || report.timer_pending != 0
            || report.wasm_service != 0
            || report.root_effects != 0
        {
            problems.push(format!("关停仍有资源占用：{report:?}"));
        }
        if problems.is_empty() {
            Ok(report)
        } else {
            Err(HostError::new(
                "plugin.shutdown_failed",
                problems.join("; "),
                None,
                EXIT_VALIDATION,
            ))
        }
    }

    /// 返回仍与会话实际账本匹配的激活报告。
    pub fn active_for(&self, name: &str) -> Option<ActivationReport> {
        let cached = self.active.get(name)?;
        self.observe_active(&cached.entry_id, name, &cached.version)
            .ok()
    }

    /// 直接读取 loader 的 entry 相位，不从缓存推断。
    pub fn entry_phase(&self, name: &str) -> Option<String> {
        self.loader
            .entry(&entry_id(name))
            .map(|entry| entry_phase_name(entry.phase()))
    }

    /// 对照锁定版本、虚拟包与实际实例，保留不一致明细。
    pub fn session_inconsistencies(&self, name: &str) -> Vec<String> {
        let mut issues = Vec::new();
        if let Some(cached) = self.active.get(name) {
            if self
                .observe_active(&cached.entry_id, name, &cached.version)
                .as_ref()
                != Ok(cached)
            {
                issues.push("entry、实例 ID / 版本 / 相位与启动报告不一致".to_owned());
            }
            match self
                .store
                .inspect(name)
                .and_then(|info| self.store.read_activation_package(name, &info.current))
            {
                Ok(locked)
                    if self.fs.get(&virtual_dir(name)).as_deref() == Some(&locked)
                        && cached.version == locked.manifest.version => {}
                Ok(_) => issues.push("lock、已存包和当前运行字节不一致".to_owned()),
                Err(error) => issues.push(format!("无法核对当前安装记录：{error}")),
            }
        } else if self.registry.live_count_for(name) != 0 {
            issues.push("无启动报告但仍有未释放的实例".to_owned());
        }
        issues
    }
}

/// 会话中实际占用的资源数量。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeResources {
    /// 仍持有资源的 Wasm store。
    pub stores: usize,
    /// 根事件 hook。
    pub event_hooks: usize,
    /// 待执行的计时器。
    pub timer_pending: usize,
}

fn entry_id(name: &str) -> String {
    format!("plugin-{name}")
}

fn virtual_dir(name: &str) -> PathBuf {
    PathBuf::from("/runtime").join("plugins").join(name)
}

fn open_store(store_root: PathBuf, host_api: &str) -> Result<Store, HostError> {
    let api = HostApiVersion::parse(host_api)?;
    Ok(Store::new(store_root, Box::new(StdHostIo), api)?)
}

/// 一键 `plugin add <NAME>[@<VER>] --index` 的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddOutcome {
    /// 已安装并真实启用，附真实 intent 与会话关停报告。
    EnabledWithSession {
        /// 激活报告。
        report: ActivationReport,
        /// lockfile 中的真实 enabled intent。
        enabled: bool,
        /// 原会话的关停报告。
        shutdown: Option<ShutdownReport>,
    },
    /// 已安装但能力未授权：保留已装包，enabled=false、无 active（不得伪造）。
    NeedsGrant {
        /// 插件名。
        name: String,
        /// 已安装版本。
        version: String,
        /// 未授权能力。
        missing: Vec<String>,
        /// 当前的启用意图（已有安装因撤权失败时可能仍为 true）。
        enabled: bool,
    },
}

/// 从宿主指定的文件读取可信公钥；不使用包中附带的密钥。
pub fn load_trust_root(path: Option<&Path>) -> Result<TrustRoot, HostError> {
    match path {
        Some(path) => Ok(TrustRoot::from_json_str(
            &std::fs::read_to_string(path).map_err(|e| {
                HostError::new(
                    "plugin.trust_root_invalid",
                    format!("读取 {} 失败：{e}", path.display()),
                    None,
                    EXIT_VALIDATION,
                )
            })?,
        )?),
        None => Ok(TrustRoot::default()),
    }
}

fn distribution_policy(
    trust_root_path: Option<&Path>,
    allow_unsigned: bool,
) -> Result<SignaturePolicy, HostError> {
    if allow_unsigned {
        Ok(SignaturePolicy::Optional)
    } else if trust_root_path.is_some() {
        Ok(SignaturePolicy::Required)
    } else {
        Err(HostError::usage(
            "OCI 安装/升级需要 --trust-root <FILE>（仅测试可用 --allow-unsigned）",
        ))
    }
}

fn registry_client(ca_path: Option<&Path>) -> Result<OciClient<UreqTransport>, HostError> {
    let transport = match ca_path {
        Some(path) => UreqTransport::with_ca_pem(std::fs::read_to_string(path).map_err(|e| {
            HostError::new(
                "plugin.oci_ca_invalid",
                format!("读取 {} 失败：{e}", path.display()),
                None,
                EXIT_VALIDATION,
            )
        })?),
        None => UreqTransport::new(),
    };
    Ok(OciClient::new(transport))
}

/// 从静态索引解析并校验所选包的身份和内容。
pub fn fetch_indexed(
    index_path: &Path,
    spec: &str,
    ca_path: Option<&Path>,
    root: &TrustRoot,
    policy: SignaturePolicy,
) -> Result<(OciReference, VerifiedPull), HostError> {
    let text = std::fs::read_to_string(index_path).map_err(|e| {
        HostError::new(
            "plugin.index_invalid",
            format!("读取 {} 失败：{e}", index_path.display()),
            None,
            EXIT_VALIDATION,
        )
    })?;
    let index = MarketIndex::parse(&text)?;
    Ok(pull_indexed(
        &registry_client(ca_path)?,
        &index,
        spec,
        root,
        policy,
    )?)
}

/// 从 OCI 引用拉取并验签，不更动安装状态。
pub fn fetch_oci(
    spec: &str,
    ca_path: Option<&Path>,
    root: &TrustRoot,
    policy: SignaturePolicy,
) -> Result<(OciReference, VerifiedPull), HostError> {
    let reference = OciReference::parse(spec)?;
    let result = pull_and_verify(&registry_client(ca_path)?, &reference, root, policy)?;
    Ok((reference, result))
}

/// 一键拉取、验签、安装，授权齐全时启用；未授权时只保留已装包。
#[allow(clippy::too_many_arguments)]
pub fn add_from_index_and_enable(
    store_root: &Path,
    host_api: &str,
    index_path: &Path,
    spec: &str,
    trust_root_path: Option<&Path>,
    registry_ca_path: Option<&Path>,
    allow_unsigned: bool,
) -> Result<AddOutcome, HostError> {
    let policy = distribution_policy(trust_root_path, allow_unsigned)?;
    let root = load_trust_root(trust_root_path)?;
    let (reference, verified) = fetch_indexed(index_path, spec, registry_ca_path, &root, policy)?;
    let session = HostSession::with_trust_root(store_root, host_api, None, root, policy)?;
    session.preflight_component(Rc::new(package_from_pull(&verified)))?;
    install_indexed(session.store(), &reference, &verified)?;
    finish_enable(session, &verified.manifest.name)
}

fn package_from_pull(verified: &VerifiedPull) -> VerifiedPackage {
    VerifiedPackage {
        manifest: verified.manifest.clone(),
        manifest_yaml: verified.pulled.manifest_yaml.clone(),
        package_yaml: verified.pulled.package_yaml.clone(),
        wasm: verified.pulled.wasm.clone(),
    }
}

fn finish_enable(mut session: HostSession, name: &str) -> Result<AddOutcome, HostError> {
    let activated = session.enable(name);
    let outcome = match activated {
        Ok(report) => session
            .store()
            .inspect(name)
            .map_err(HostError::from)
            .map(|info| AddOutcome::EnabledWithSession {
                report,
                enabled: info.enabled,
                shutdown: None,
            }),
        Err(error) if error.code == "plugin.grant_required" => session
            .store()
            .inspect(name)
            .map_err(HostError::from)
            .map(|info| {
                let missing = info
                    .current
                    .capabilities
                    .services
                    .iter()
                    .filter(|cap| {
                        info.denied_services.contains(cap)
                            || info.unconfirmed_services.contains(cap)
                    })
                    .cloned()
                    .collect();
                AddOutcome::NeedsGrant {
                    name: name.to_owned(),
                    version: info.current.version,
                    missing,
                    enabled: info.enabled,
                }
            }),
        Err(error) => Err(error),
    };
    match (outcome, session.shutdown()) {
        (
            Ok(AddOutcome::EnabledWithSession {
                report, enabled, ..
            }),
            Ok(shutdown),
        ) => Ok(AddOutcome::EnabledWithSession {
            report,
            enabled,
            shutdown: Some(shutdown),
        }),
        (Ok(outcome), Ok(_)) => Ok(outcome),
        (Ok(_), Err(cleanup)) => Err(cleanup),
        (Err(mut error), Err(cleanup)) => {
            error.message.push_str(&format!("；关停失败：{cleanup}"));
            Err(error)
        }
        (Err(error), Ok(_)) => Err(error),
    }
}

/// 升级/回滚报告。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradeReport {
    /// 插件名。
    pub name: String,
    /// 升级前版本。
    pub from: String,
    /// 新版本（回滚则是旧版本）。
    pub version: String,
    /// 本会话是否真有运行时实例。
    pub runtime_active: bool,
    /// 说明。
    pub message: String,
}

/// 卸载清理报告。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupReport {
    /// 插件名。
    pub name: String,
    /// 该插件剩余 active 实例（应为 0）。
    pub active_instances: usize,
    /// 根事件 hook 数。
    pub event_hooks: usize,
    /// 账本条目数（账本保留历史 Disposed）。
    pub ledger_entries: usize,
}

/// 关停报告（清理观察面）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShutdownReport {
    /// 剩余 active 实例（应为 0）。
    pub active_instances: usize,
    /// 仍占用资源的 Wasm Store。
    pub live_stores: usize,
    /// 根事件 hook 数（应为 0）。
    pub event_hooks: usize,
    /// timer pending（应为 0）。
    pub timer_pending: usize,
    /// wasm 服务是否仍在（应为 0）。
    pub wasm_service: usize,
    /// 根 fiber effects（应为 0）。
    pub root_effects: usize,
    /// 账本条目数。
    pub ledger_entries: usize,
}

fn entry_phase_name(phase: EntryPhase) -> String {
    match phase {
        EntryPhase::Active => "Active".to_owned(),
        EntryPhase::Failed => "Failed".to_owned(),
        EntryPhase::Disabled => "Disabled".to_owned(),
        other => other.as_str().to_owned(),
    }
}

/// 读取本地包目录：运行时 manifest.yaml + 侧车 cordis-package.yaml + 产物字节（M4 v1.1 严格闭集）。
pub fn read_package_dir(dir: &Path) -> Result<PackageBytes, HostError> {
    let manifest_path = dir.join("manifest.yaml");
    let package_path = dir.join(cordis_plugin_manager::PACKAGE_FILE);
    let runtime = std::fs::read(&manifest_path).map_err(|e| {
        HostError::new(
            "plugin.manifest_invalid",
            format!("读取 {} 失败：{e}", manifest_path.display()),
            None,
            EXIT_VALIDATION,
        )
    })?;
    let package = std::fs::read(&package_path).map_err(|e| {
        HostError::new(
            "plugin.manifest_invalid",
            format!("读取 {} 失败：{e}", package_path.display()),
            None,
            EXIT_VALIDATION,
        )
    })?;
    let runtime_text = std::str::from_utf8(&runtime).map_err(|_| {
        HostError::new(
            "plugin.manifest_invalid",
            "manifest.yaml 不是合法 UTF-8",
            None,
            EXIT_VALIDATION,
        )
    })?;
    let package_text = std::str::from_utf8(&package).map_err(|_| {
        HostError::new(
            "plugin.manifest_invalid",
            "cordis-package.yaml 不是合法 UTF-8",
            None,
            EXIT_VALIDATION,
        )
    })?;
    let parsed = cordis_plugin_manager::parse_manifest(runtime_text, package_text)?;
    let wasm = std::fs::read(dir.join(&parsed.manifest.entry)).map_err(|e| {
        HostError::new(
            "plugin.read_failed",
            format!("读取 {} 失败：{e}", parsed.manifest.entry),
            None,
            EXIT_VALIDATION,
        )
    })?;
    Ok((runtime, package, wasm))
}

/// 安装本地真实 guest 包目录（运行时 manifest + 侧车 cordis-package.yaml）到 store，默认 enabled=false。
pub fn install_local(
    store_root: &Path,
    host_api: &str,
    source_dir: &Path,
) -> Result<cordis_plugin_manager::Outcome, HostError> {
    let session = HostSession::new(store_root, host_api, None)?;
    let (manifest_yaml, package_yaml, wasm) = read_package_dir(source_dir)?;
    let manifest = parse_manifest(
        std::str::from_utf8(&manifest_yaml).expect("read_package_dir has checked UTF-8"),
        std::str::from_utf8(&package_yaml).expect("read_package_dir has checked UTF-8"),
    )?
    .manifest;
    cordis_plugin_manager::check_api_compatibility(
        &manifest.api_range()?,
        session.store().host_api(),
    )?;
    manifest.artifact_digest()?.verify(&wasm)?;
    session.preflight_component(Rc::new(VerifiedPackage {
        manifest,
        manifest_yaml: manifest_yaml.clone(),
        package_yaml: package_yaml.clone(),
        wasm: wasm.clone(),
    }))?;
    let outcome = session.store().install_bytes(
        &source_dir.display().to_string(),
        &manifest_yaml,
        &package_yaml,
        &wasm,
        SignatureInfo::unverified(),
    );
    session.shutdown()?;
    Ok(outcome?)
}
