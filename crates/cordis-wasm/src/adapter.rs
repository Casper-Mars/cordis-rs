//! 适配器（§5.5 / §5.6 / §7.3 / §8.1 / §8.4 / §8.7）：[`WasmPlugin`] 把动态插件接进内核的 entry 树。
//!
//! ## 一次激活走的路（§8.1 第 5 步）
//!
//! | 步 | 做什么 | 失败 |
//! | --- | --- | --- |
//! | 1 | 账本 `spawn`（`Loading`） | — |
//! | 2 | 注册 `wasm:instance` effect（**注册最早** ⇒ LIFO 最后清：丢 `Store`、账本 `Disposed`） | `apply` 返回错 |
//! | 3 | 建 `Store`（每实例一份）+ `Linker`（绑宿主 import `logs` / `effects`）+ `instantiate` | 分类成 `wasm.trap` / `wasm.limit_*` |
//! | 4 | 调 `init` → 账本 `Configuring` | 同上 |
//! | 5 | 调 `configure(config-json)` → 账本 `Starting` | guest 返回 `Err` ⇒ `config.invalid` |
//! | 6 | 调 `start` → 注册 `wasm:stop` effect（**注册最晚** ⇒ LIFO 最先清）→ 账本 `Active` | guest 返回 `Err` ⇒ `wasm.trap` |
//!
//! 任一步失败：账本 `fail`（`Failed` + 那个错，`fiber.error()` 与账本同一个错）、`apply` 返回错，
//! 已登记的 effect 由内核按 LIFO 回滚（`wasm:instance` 会跑，它只丢 `Store`；`Failed` 不被覆盖成
//! `Disposed`，好让「错误可见」撑到查询那一刻）。
//!
//! ## 卸载（§8.4）
//!
//! 内核 LIFO：`wasm:stop` 的 disposer 调 guest `stop` 并把实例置 `Stopping` → 每条 guest 清理
//! 各跑一次（逆注册序）→ `wasm:instance` 丢 `Store`、账本 `Disposed`。
//!
//! ## 宿主能力（§5.6 的三行）
//!
//! - `effects::register(label)` → **1:1** 换成一条内核 `ctx.effect(label, ..)`，disposer 里调 guest
//!   `callbacks::run-effect(handle)`（所以清理顺序就是内核 LIFO = 逆注册序，AC-04）；
//! - `logs::{debug,info,warn,error}(msg)` → 内核 `Logger` 门面（label = `<WasmConfig.label>:<插件名>`），
//!   **不直接写 stdout**（AC-12 / W-14）；
//! - `timers` / `events-in` 不绑（T5 / T7 的事）：组件真 import 了它们而宿主没绑，`instantiate` 会
//!   如实失败（不是静默跳过）。
//!
//! ## 两个必须写明的实现口径
//!
//! 1. **重入与借用**：进 guest 一律经 [`InstanceSlot::call`] —— 它把 `Store` 从槽里「借出」再
//!    调，调用期间槽不持 `RefCell` 借用（这样 guest 回调宿主 import 时还能回到槽 / adapter）；
//!    借出期间再进一次 guest 会拿到 `wasm.stopped`（不是 panic）；
//! 2. **guest 自己报的错**：`configure` 返回 `Err` 归 `config.invalid`（配置非法），`start` 返回 `Err` 归
//!    `wasm.trap`；消息里带插件名与 guest 给的那句话（W-03 的「错误可读」）。

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fmt;
use std::rc::{Rc, Weak};

use cordis_core::{
    Context, CordisError, Disposer, ErrorCode, Inject, LocalBoxFuture, LogLevel, Logger, Plugin,
};
use serde_json::Value;
use wasmtime::component::{
    Component, ComponentNamedList, Instance, Lift, Linker, Lower, TypedFunc,
};
use wasmtime::{Store, StoreContextMut};

use crate::capability::{is_host_interface, Capability};
use crate::contract::Contract;
use crate::engine::{build_linker, build_store, reset_budgets, HostState};
use crate::fault::{classify_error, fault_error};
use crate::host::WasmHost;
use crate::manifest::Manifest;
use crate::registry::{InstanceId, InstancePhase, WasmRegistry};

/// 组件导出的生命周期接口全名（§7.1）。
const LIFECYCLE_INTERFACE: &str = "cordis:plugin/lifecycle@0.1.0";

/// 组件导出的回调接口全名（§7.1）。
const CALLBACKS_INTERFACE: &str = "cordis:plugin/callbacks@0.1.0";

/// Wasm 插件适配器（§7.3）：`WasmPluginFactory::spawn` 装进内核的就是它。
///
/// 它把「解析期就该知道的事」（清单 / 编译好的组件 / 契约 / 产物指纹）变成「纤维期内的事」
/// （每实例 `Store`、四阶段、桥接、故障）。`Config` 是 `Value`：真正的配置校验在 guest 的
/// `configure` 里（§7.3）。
pub struct WasmPlugin {
    host: Rc<WasmHost>,
    manifest: Manifest,
    component: Component,
    contract: Rc<Contract>,
    artifact: Option<String>,
    service_imports: Vec<String>,
}

impl fmt::Debug for WasmPlugin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WasmPlugin")
            .field("manifest", &self.manifest.name)
            .field("version", &self.manifest.version)
            .field("artifact", &self.artifact)
            .field("service_imports", &self.service_imports)
            .finish()
    }
}

impl WasmPlugin {
    /// 构造（`WasmPluginFactory::spawn` 的落点）：`resolve` 期读到的东西原样钉进来。
    pub(crate) fn new(
        host: Rc<WasmHost>,
        manifest: Manifest,
        component: Component,
        contract: Rc<Contract>,
        artifact: Option<String>,
    ) -> Self {
        let service_imports = service_imports_of(&component, host.engine());
        Self {
            host,
            manifest,
            component,
            contract,
            artifact,
            service_imports,
        }
    }

    /// 这次 `resolve` 读到的清单。
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// 产物指纹（组件字节的 [`crate::artifact_fingerprint`]）；经 `WasmHost::factory` 直接构造时
    /// 没有字节面，回 `None`。
    pub fn artifact(&self) -> Option<&str> {
        self.artifact.as_deref()
    }

    /// 它挂着的宿主（共享 `Engine` 与账本）。
    pub fn host(&self) -> &Rc<WasmHost> {
        &self.host
    }

    /// 组件 import 的服务接口全名（v1.1：从组件类型推导，清单不再声明；`inject()` 用它）。
    pub fn service_imports(&self) -> &[String] {
        &self.service_imports
    }

    /// 适配器钉着的宿主契约。
    pub fn contract(&self) -> &Rc<Contract> {
        &self.contract
    }

    /// 一次激活（§8.1 第 5 步）：四阶段 + 账本 + 两条端点 effect。
    fn activate(&self, ctx: Context, config: Value) -> Result<(), CordisError> {
        let host = Rc::clone(&self.host);
        let registry: WasmRegistry = host.registry();
        let limits = *host.limits();
        let plugin = self.manifest.name.clone();
        let artifact = self.artifact.clone().unwrap_or_else(zero_artifact);
        let id = registry.spawn(
            plugin.clone(),
            self.manifest.version.to_string(),
            artifact.clone(),
            limits,
        );
        let logger = ctx.logger(&format!("{}:{}", host.config().label, plugin));

        // 实例槽：Store / Instance 都在里面；adapter 经 Weak 指回来（不留环）。
        let slot = Rc::new(InstanceSlot::new(plugin.clone()));
        let adapter = Rc::new(AdapterCtx::new(
            ctx.clone(),
            logger.clone(),
            Rc::downgrade(&slot),
            plugin.clone(),
        ));

        let outcome = self.run_activation(
            &ctx, &config, &host, &registry, &slot, &adapter, id, &logger,
        );

        if let Err(error) = &outcome {
            // 账本与 fiber 同一个错（§8.1 第 6 步）：`fiber.error()` 读得到，账本里也读得到。
            registry.fail(id, error.clone());
            logger.error(format!(
                "plugin `{plugin}` failed during activation: {}: {}",
                error.code.as_str(),
                error.message
            ));
            slot.drop_store();
            return outcome;
        }

        logger.info(format!(
            "plugin `{plugin}` v{} activated (artifact {artifact}, api {}, capabilities {:?})",
            self.manifest.version, self.manifest.api_range, self.manifest.capabilities
        ));
        outcome
    }

    /// 激活的主体（把 `activate` 的收尾分开：失败时统一记账 + 打日志）。
    #[allow(clippy::too_many_arguments)]
    fn run_activation(
        &self,
        ctx: &Context,
        config: &Value,
        host: &Rc<WasmHost>,
        registry: &WasmRegistry,
        slot: &Rc<InstanceSlot>,
        adapter: &Rc<AdapterCtx>,
        id: InstanceId,
        logger: &Logger,
    ) -> Result<(), CordisError> {
        let plugin = self.manifest.name.as_str();

        // ② wasm:instance（注册最早 ⇒ LIFO 最后清）：丢 Store、账本 Disposed（`Failed` 不覆盖）。
        {
            let slot = Rc::clone(slot);
            let registry = registry.clone();
            ctx.effect("wasm:instance", move |_scope| {
                Ok(Disposer::from_fn(move || {
                    slot.drop_store();
                    let failed =
                        registry.get(id).map(|entry| entry.phase) == Some(InstancePhase::Failed);
                    if !failed {
                        registry.transition(id, InstancePhase::Disposed);
                    }
                }))
            })?;
        }

        // ③ 每实例一份 Store + Linker（宿主 import 按能力表绑），然后实例化。
        let mut store = build_store(host.engine(), &host.config().limits)?;
        store.data_mut().adapter = Some(Rc::clone(adapter));
        let mut linker = build_linker(host.engine());
        bind_host_imports(&mut linker)?;
        linker
            .define_unknown_imports_as_traps(&self.component)
            .map_err(|error| {
                CordisError::new(ErrorCode::Internal, format!("EXP: traps: {error}"))
            })?;
        let instance = linker
            .instantiate(&mut store, &self.component)
            .map_err(|error| {
                let fault = classify_error(store.data().limiter.denied(), &error);
                fault_error(fault, plugin, "instantiate", &format!("{error:#}"))
            })?;
        slot.install(store, instance);

        // ④ init → Configuring。
        slot.call_init()?;
        registry.transition(id, InstancePhase::Configuring);

        // ⑤ configure(config-json) → Starting。
        let config_json = serde_json::to_string(config).unwrap_or_else(|_| "null".to_string());
        slot.call_configure(&config_json)?;
        registry.transition(id, InstancePhase::Starting);

        // ⑥ start → 注册 wasm:stop（注册最晚 ⇒ LIFO 最先清）→ Active。
        slot.call_start()?;
        {
            let slot = Rc::clone(slot);
            let registry = registry.clone();
            let logger = logger.clone();
            let plugin = plugin.to_owned();
            ctx.effect("wasm:stop", move |_scope| {
                Ok(Disposer::from_fn(move || {
                    registry.transition(id, InstancePhase::Stopping);
                    slot.mark_stopping();
                    if let Err(error) = slot.call_stop() {
                        logger.error(format!(
                            "plugin `{plugin}`: guest stop failed: {}: {}",
                            error.code.as_str(),
                            error.message
                        ));
                    }
                    registry.transition(id, InstancePhase::Stopped);
                    // 之后所有「正常运行期」的入口一律 wasm.stopped；清理回调（run-effect）仍然放行
                    // （§8.4 第 5 步的清理排在 stop 之后）。
                    slot.mark_stopped();
                }))
            })?;
        }
        registry.transition(id, InstancePhase::Active);
        Ok(())
    }
}

impl Plugin for WasmPlugin {
    type Config = Value;

    /// 插件名 = 清单的 `name`（进 fiber 名、日志 label、账本键）。
    fn name(&self) -> &str {
        &self.manifest.name
    }

    /// 依赖声明（v1.1：由组件 import 的服务接口生成，清单不再写 `requires`）。
    ///
    /// 本卡里 hello 只 import 宿主接口（`logs` / `effects`），所以是 `Inject::none()`；有服务接口
    /// import 时按接口全名进依赖，缺依赖 ⇒ fiber 停在 `Pending`（T6 用它）。
    fn inject(&self) -> Inject {
        if self.service_imports.is_empty() {
            return Inject::none();
        }
        let names = self
            .service_imports
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        Inject::of(&names)
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move { self.activate(ctx, config) })
    }
}

/// 没有字节面时的占位产物指纹（`WasmHost::factory` 直接构造的工厂）。
fn zero_artifact() -> String {
    crate::artifact::artifact_fingerprint(&[])
}

/// 组件 import 的服务接口全名（v1.1）：不是宿主包、带包名限定（含 `:`）的那些。
fn service_imports_of(component: &Component, engine: &wasmtime::Engine) -> Vec<String> {
    component
        .component_type()
        .imports(engine)
        .filter(|(name, _)| {
            !is_host_interface(name) && !name.starts_with("wasi:") && name.contains(':')
        })
        .map(|(name, _)| name.to_owned())
        .collect()
}

/// 实例槽的阶段（生命周期门）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SlotPhase {
    /// 激活完成之后、卸载之前：所有入口放行。
    #[default]
    Live,
    /// `wasm:stop` 的 disposer 正在跑（`stop` 调完之前）。
    Stopping,
    /// 已停：运行期入口一律 `wasm.stopped`，只有清理回调还放行。
    Stopped,
}

#[derive(Default)]
struct SlotInner {
    store: Option<Store<HostState>>,
    instance: Option<Instance>,
    phase: SlotPhase,
}

/// 一个 Wasm 插件实例的槽（`Store` + `Instance`；取用即「进 guest」）。
///
/// 进 guest 一律经 [`InstanceSlot::call`]：它把 `Store` 借出槽（调用期间槽不持 `RefCell`
/// 借用），所以 guest 回调宿主 import 时还能回到槽；借出期间再进一次 guest 拿 `wasm.stopped`。
struct InstanceSlot {
    plugin: String,
    inner: RefCell<SlotInner>,
}

impl fmt::Debug for InstanceSlot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let inner = self.inner.borrow();
        formatter
            .debug_struct("InstanceSlot")
            .field("plugin", &self.plugin)
            .field("has_store", &inner.store.is_some())
            .field("phase", &inner.phase)
            .finish()
    }
}

impl InstanceSlot {
    fn new(plugin: String) -> Self {
        Self {
            plugin,
            inner: RefCell::new(SlotInner::default()),
        }
    }

    /// 把刚实例化好的 `Store` + `Instance` 放进来（激活期，`init` 之前）。
    fn install(&self, store: Store<HostState>, instance: Instance) {
        let mut inner = self.inner.borrow_mut();
        inner.store = Some(store);
        inner.instance = Some(instance);
    }

    /// 丢 `Store`（`wasm:instance` 的 disposer）：句柄表、线性内存、实例全没（§8.4 第 6 步）。
    fn drop_store(&self) -> bool {
        let mut inner = self.inner.borrow_mut();
        inner.phase = SlotPhase::Stopped;
        let dropped = inner.store.take().is_some();
        inner.instance = None;
        dropped
    }

    /// 置 `Stopping`（`wasm:stop` 的 disposer 开头，§8.4 第 2 步）：`stop` 调用期间就已经挡新入口。
    fn mark_stopping(&self) {
        self.inner.borrow_mut().phase = SlotPhase::Stopping;
    }

    /// 置 `Stopped`（`wasm:stop` 的 disposer 收尾）：之后运行期入口一律 `wasm.stopped`。
    fn mark_stopped(&self) {
        self.inner.borrow_mut().phase = SlotPhase::Stopped;
    }

    /// `wasm.stopped`：停用 / 已丢 `Store` 之后还有进 guest 的调用（重入也算这条路）。
    fn stopped_error(&self) -> CordisError {
        CordisError::new(
            ErrorCode::WasmStopped,
            format!(
                "plugin `{}`: the wasm instance is stopped (or busy with another call), entry into the guest is rejected",
                self.plugin
            ),
        )
    }

    /// 进 guest 的唯一入口：`teardown = false` 时 `Stopping` / `Stopped` 一律拒；
    /// `teardown = true` 只给清理回调（`run-effect`）与 `stop` 用。
    fn call<R>(
        &self,
        teardown: bool,
        f: impl FnOnce(&mut Store<HostState>, Instance) -> Result<R, CordisError>,
    ) -> Result<R, CordisError> {
        let (mut store, instance) = {
            let mut inner = self.inner.borrow_mut();
            if !teardown && inner.phase != SlotPhase::Live {
                return Err(self.stopped_error());
            }
            match (inner.store.take(), inner.instance) {
                (Some(store), Some(instance)) => (store, instance),
                (store, instance) => {
                    inner.store = store;
                    inner.instance = instance;
                    return Err(self.stopped_error());
                }
            }
        };
        let outcome = f(&mut store, instance);
        // 调用期间槽可能被 `wasm:instance` 丢掉（那时 `instance` 已经是 None）：不再放回。
        let mut inner = self.inner.borrow_mut();
        if inner.store.is_none() && inner.instance.is_some() {
            inner.store = Some(store);
        }
        outcome
    }

    fn call_init(&self) -> Result<(), CordisError> {
        self.call(false, |store, instance| {
            reset_budgets(store)?;
            let func =
                typed_export::<(), ()>(store, instance, &self.plugin, LIFECYCLE_INTERFACE, "init")?;
            func.call(&mut *store, ())
                .map_err(|error| self.trap_error(store, "init", &error))
        })
    }

    fn call_configure(&self, config_json: &str) -> Result<(), CordisError> {
        self.call(false, |store, instance| {
            reset_budgets(store)?;
            let func = typed_export::<(String,), (Result<(), String>,)>(
                store,
                instance,
                &self.plugin,
                LIFECYCLE_INTERFACE,
                "configure",
            )?;
            let (outcome,) = func
                .call(&mut *store, (config_json.to_owned(),))
                .map_err(|error| self.trap_error(store, "configure", &error))?;
            match outcome {
                Ok(()) => Ok(()),
                Err(message) => Err(CordisError::new(
                    ErrorCode::ConfigInvalid,
                    format!(
                        "plugin `{}`: guest configure rejected the config: {message}",
                        self.plugin
                    ),
                )),
            }
        })
    }

    fn call_start(&self) -> Result<(), CordisError> {
        self.call(false, |store, instance| {
            reset_budgets(store)?;
            let func = typed_export::<(), (Result<(), String>,)>(
                store,
                instance,
                &self.plugin,
                LIFECYCLE_INTERFACE,
                "start",
            )?;
            let (outcome,) = func
                .call(&mut *store, ())
                .map_err(|error| self.trap_error(store, "start", &error))?;
            match outcome {
                Ok(()) => Ok(()),
                Err(message) => Err(CordisError::new(
                    ErrorCode::WasmTrap,
                    format!(
                        "plugin `{}`: guest start returned an error: {message}",
                        self.plugin
                    ),
                )),
            }
        })
    }

    fn call_stop(&self) -> Result<(), CordisError> {
        self.call(true, |store, instance| {
            reset_budgets(store)?;
            let func =
                typed_export::<(), ()>(store, instance, &self.plugin, LIFECYCLE_INTERFACE, "stop")?;
            func.call(&mut *store, ())
                .map_err(|error| self.trap_error(store, "stop", &error))
        })
    }

    /// 宿主回调 guest 的清理回调（`callbacks::run-effect`）：卸载期也放行（§8.4 第 5 步）。
    fn call_run_effect(&self, handle: u32) -> Result<(), CordisError> {
        self.call(true, |store, instance| {
            reset_budgets(store)?;
            let func = typed_export::<(u32,), ()>(
                store,
                instance,
                &self.plugin,
                CALLBACKS_INTERFACE,
                "run-effect",
            )?;
            func.call(&mut *store, (handle,))
                .map_err(|error| self.trap_error(store, "run-effect", &error))
        })
    }

    /// 陷阱 / 超限分类（§5.3）：先看 limiter 拒绝标记，再看 trap code，兼记账本的 `traps`。
    fn trap_error(
        &self,
        store: &Store<HostState>,
        entry: &str,
        error: &wasmtime::Error,
    ) -> CordisError {
        let fault = classify_error(store.data().limiter.denied(), error);
        fault_error(fault, &self.plugin, entry, &format!("{error:#}"))
    }
}

/// 取一个组件导出函数（`interface` -> `func`）并钉住它的类型。
///
/// 缺导出 / 类型不符都归 `wasm.interface_missing`（§7.5：缺的是哪个接口 / 事件）。
fn typed_export<Params, Results>(
    store: &mut Store<HostState>,
    instance: Instance,
    plugin: &str,
    interface: &str,
    func: &str,
) -> Result<TypedFunc<Params, Results>, CordisError>
where
    Params: ComponentNamedList + Lower,
    Results: ComponentNamedList + Lift,
{
    let missing = |what: &str| {
        CordisError::new(
            ErrorCode::WasmInterfaceMissing,
            format!(
                "plugin `{plugin}`: the component does not export `{interface}` / `{func}` ({what})"
            ),
        )
    };
    let iface = instance
        .get_export_index(&mut *store, None, interface)
        .ok_or_else(|| missing("interface"))?;
    let index = instance
        .get_export_index(&mut *store, Some(&iface), func)
        .ok_or_else(|| missing("function"))?;
    let funcref = instance
        .get_func(&mut *store, index)
        .ok_or_else(|| missing("not a function"))?;
    funcref.typed::<Params, Results>(&*store).map_err(|error| {
        CordisError::new(
            ErrorCode::WasmInterfaceMissing,
            format!(
                "plugin `{plugin}`: the export `{interface}` / `{func}` has an unexpected type: {error}"
            ),
        )
    })
}

/// 适配器与内核之间的桥：宿主 import（`logs` / `effects`）与每条清理的 disposer 都经它。
pub(crate) struct AdapterCtx {
    ctx: Context,
    logger: Logger,
    slot: Weak<InstanceSlot>,
    plugin: String,
    /// 交给 guest 的句柄 → 内核那条 effect 的 `Disposer`（供 `effects::dispose` 提前注销）。
    disposers: RefCell<BTreeMap<u32, Disposer>>,
    next_handle: Cell<u32>,
}

impl fmt::Debug for AdapterCtx {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AdapterCtx")
            .field("plugin", &self.plugin)
            .field("handles", &self.next_handle.get())
            .finish()
    }
}

impl AdapterCtx {
    fn new(ctx: Context, logger: Logger, slot: Weak<InstanceSlot>, plugin: String) -> Self {
        Self {
            ctx,
            logger,
            slot,
            plugin,
            disposers: RefCell::new(BTreeMap::new()),
            next_handle: Cell::new(0),
        }
    }

    /// `effects::register(label)`：1:1 换成一条内核 effect，disposer 里回调 guest 的 `run-effect`。
    fn register_effect(&self, label: &str) -> Result<u32, CordisError> {
        let Some(slot) = self.slot.upgrade() else {
            return Err(CordisError::new(
                ErrorCode::WasmStopped,
                format!(
                    "plugin `{}`: the instance is gone; guest effect `{label}` is rejected",
                    self.plugin
                ),
            ));
        };
        let handle = self.next_handle.get();
        let logger = self.logger.clone();
        let plugin = self.plugin.clone();
        let cleanup_label = label.to_owned();
        let disposer = self.ctx.effect(label, move |_scope| {
            Ok(Disposer::from_fn(move || {
                // 清理回调里 guest 可能 trap（§8.8：记错并继续清理，不中断其余 disposer）。
                if let Err(error) = slot.call_run_effect(handle) {
                    logger.error(format!(
                        "plugin `{plugin}`: guest cleanup `{cleanup_label}` failed: {}: {}",
                        error.code.as_str(),
                        error.message
                    ));
                }
            }))
        })?;
        self.next_handle.set(handle + 1);
        self.disposers.borrow_mut().insert(handle, disposer);
        Ok(handle)
    }

    /// `effects::dispose(handle)`：提前注销（幂等：没这条 / 已注销 / 已跑过都无副作用）。
    fn dispose_effect(&self, handle: u32) {
        if let Some(disposer) = self.disposers.borrow_mut().remove(&handle) {
            // 同步清理在 `dispose()` 里就地跑完（`start()` 已经在里面调过）；返回的 future 只用来
            // join 异步清理 —— 这一路是同步 disposer，所以显式 drop 掉即可。
            drop(disposer.dispose());
        }
    }
}

/// 绑宿主 import（§5.6）：`logs` 四级走内核 `Logger`；`effects` 的 register / dispose 走 adapter。
///
/// `timers` / `events-in` 不在本卡（T5 / T7）：组件真 import 了它们时 `instantiate` 会如实报错。
fn bind_host_imports(linker: &mut Linker<HostState>) -> Result<(), CordisError> {
    let setup_error = |what: &str, error: wasmtime::Error| {
        CordisError::new(
            ErrorCode::Internal,
            format!("cordis-wasm: cannot bind host import `{what}`: {error}"),
        )
    };

    let logs_name = Capability::Log.interface_name();
    let mut logs = linker
        .instance(logs_name)
        .map_err(|error| setup_error(logs_name, error))?;
    logs.func_wrap(
        "debug",
        |store: StoreContextMut<'_, HostState>,
         (message,): (String,)|
         -> Result<(), wasmtime::Error> {
            host_log(&store, LogLevel::Debug, &message);
            Ok(())
        },
    )
    .map_err(|error| setup_error("cordis:plugin/logs/debug", error))?;
    logs.func_wrap(
        "info",
        |store: StoreContextMut<'_, HostState>,
         (message,): (String,)|
         -> Result<(), wasmtime::Error> {
            host_log(&store, LogLevel::Info, &message);
            Ok(())
        },
    )
    .map_err(|error| setup_error("cordis:plugin/logs/info", error))?;
    logs.func_wrap(
        "warn",
        |store: StoreContextMut<'_, HostState>,
         (message,): (String,)|
         -> Result<(), wasmtime::Error> {
            host_log(&store, LogLevel::Warn, &message);
            Ok(())
        },
    )
    .map_err(|error| setup_error("cordis:plugin/logs/warn", error))?;
    logs.func_wrap(
        "error",
        |store: StoreContextMut<'_, HostState>,
         (message,): (String,)|
         -> Result<(), wasmtime::Error> {
            host_log(&store, LogLevel::Error, &message);
            Ok(())
        },
    )
    .map_err(|error| setup_error("cordis:plugin/logs/error", error))?;

    let effects_name = Capability::Effect.interface_name();
    let mut effects = linker
        .instance(effects_name)
        .map_err(|error| setup_error(effects_name, error))?;
    effects
        .func_wrap(
            "register",
            |store: StoreContextMut<'_, HostState>,
             (label,): (String,)|
             -> Result<(u32,), wasmtime::Error> {
                let Some(adapter) = store.data().adapter.as_ref().map(Rc::clone) else {
                    return Err(wasmtime::Error::msg(
                        "cordis-wasm: effects::register called outside an activated instance",
                    ));
                };
                adapter
                    .register_effect(&label)
                    .map(|handle| (handle,))
                    .map_err(|error| {
                        wasmtime::Error::msg(format!("{}: {}", error.code.as_str(), error.message))
                    })
            },
        )
        .map_err(|error| setup_error("cordis:plugin/effects/register", error))?;
    effects
        .func_wrap(
            "dispose",
            |store: StoreContextMut<'_, HostState>,
             (handle,): (u32,)|
             -> Result<(), wasmtime::Error> {
                if let Some(adapter) = store.data().adapter.as_ref().map(Rc::clone) {
                    adapter.dispose_effect(handle);
                }
                Ok(())
            },
        )
        .map_err(|error| setup_error("cordis:plugin/effects/dispose", error))?;

    Ok(())
}

/// guest 的一条日志 → 内核 `Logger` 门面（label = `<WasmConfig.label>:<插件名>`，阈值由它管）。
fn host_log(store: &StoreContextMut<'_, HostState>, level: LogLevel, message: &str) {
    let Some(adapter) = store.data().adapter.as_ref() else {
        return;
    };
    match level {
        LogLevel::Debug => adapter.logger.debug(message),
        LogLevel::Info => adapter.logger.info(message),
        LogLevel::Warn => adapter.logger.warn(message),
        LogLevel::Error => adapter.logger.error(message),
    }
}
