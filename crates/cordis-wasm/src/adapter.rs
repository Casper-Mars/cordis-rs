//! 适配器（§5.5 / §5.6 / §7.3 / §8.1 / §8.4 / §8.7）：[`WasmPlugin`] 把动态插件接进内核的 entry 树。
//!
//! ## 一次激活走的路（§8.1 第 5 步）
//!
//! | 步 | 做什么 | 失败 |
//! | --- | --- | --- |
//! | 1 | 账本 `spawn`（`Loading`） | — |
//! | 2 | 注册 `wasm:instance` effect（**注册最早** ⇒ LIFO 最后清：丢 `Store`、账本 `Disposed`） | `apply` 返回错 |
//! | 3 | 建 `Store`（每实例一份）+ `Linker`（绑宿主 import `logs` / `timers` / `effects`，以及宿主绑定表认识的 service import 的类型化代理）+ `instantiate` | 分类成 `wasm.trap` / `wasm.limit_*` |
//! | 4 | 调 `init` → 账本 `Configuring` | 同上 |
//! | 5 | 调 `configure(config-json)` → 账本 `Starting` | guest 返回 `Err` ⇒ `config.invalid` |
//! | 6 | 调 `start` → 把组件 export 的服务接口登记进内核（类型化代理走 `ctx.provide`）→ 按清单 `subscribe` 挂事件 hook（`ctx.on`，§8.3 / T7）→ 注册 `wasm:stop` effect（**注册最晚** ⇒ LIFO 最先清）→ 账本 `Active` | guest 返回 `Err` ⇒ `wasm.trap`；服务同名冲突 ⇒ `lifecycle.service_conflict` |
//!
//! 任一步失败：账本 `fail`（`Failed` + 那个错，`fiber.error()` 与账本同一个错）、`apply` 返回错，
//! 已登记的 effect 由内核按 LIFO **回滚**——这时 `Store` 还在（**别在这里提前丢它**：内核是收到 `Err`
//! 之后才 `run_unload` 回滚的，提前丢会让「已登记的 guest 清理」全部空跑成 `wasm.stopped`），于是
//! 先登记的 guest 清理照常各跑一次，`wasm:instance` 最后丢 `Store`；账本已 `Failed` 时不覆盖成
//! `Disposed`（好让「错误可见」撑到查询那一刻）。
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
//! - `effects::dispose(handle)` → 把那条内核 effect 的 disposer **推到完成**（[drive_disposer]，
//!   仓库现成写法：noop waker 把 `DisposerFuture` poll 到 `Ready`）：effect 从内核的 effect 树上摘掉、
//!   它的清理（= 回调 guest 的 `run-effect`）**真的跑一次**，卸载时不会再跑第二次；重复调用空操作；
//!   若此刻正在 guest 调用里（`Store` 已借出，同一实例不许重入，§1.3.2），这次 `run-effect` 挂起到
//!   当前调用返回之后再跑（[InstanceSlot] 的 `pending_run_effects`），不丢、也不重入；进 guest 的事件
//!   投递同理 —— 排进 `pending_events` 的 FIFO 队列，最外层桥接返回前 drain（W-08 / D-M4-04）；
//! - `logs::{debug,info,warn,error}(msg)` → 内核 `Logger` 门面（label = `<WasmConfig.label>:<插件名>`），
//!   **不直接写 stdout**（AC-12 / W-14）；
//! - `timers::{after,every,cancel}` → 注入的 `TimerPort`（`Contract::timer_port`）：一次 / 周期各排一次，`scheduled`
//!   是宿主 resource（rep = 本实例的定时器句柄）；到点由适配器调 guest `callbacks::on-timer(handle)`，
//!   **handle 的约定**：实例内 `after` / `every` 的调用序号（从 0 起），宿主与 SDK 各记一份、按同一
//!   调用序对齐；`cancel` 幂等（重复 / 已到点 / 不存在都是 no-op）；`scheduled` 的 own 句柄被 guest
//!   丢掉时 dtor 取消那条调度；
//! - 事件双向桥（§8.3 / T7）：`events-in::emit(payload)` → 按变体分支查事件表
//!   （[crate::Contract::event_by_variant]）→ `ctx.emit(..., Unfiltered)`（错误聚成字符串回给 guest）；
//!   激活时按清单 `subscribe` 给每个事件挂一条 `ctx.on` 的 **plain** hook（注册在服务之后、`wasm:stop`
//!   之前 ⇒ 卸载 LIFO 是 `wasm:stop` → 事件 hook → 服务下线 → guest 清理 → 丢 `Store`，§8.4 第 2–6 步），
//!   hook 里调 guest `on-events::on-event`。**同实例重入不嵌套**（W-08 / D-M4-04）：guest 调用期间到的
//!   事件排进实例槽的 FIFO 队列，最外层桥接返回前 drain。
//! - 四个宿主 import（`logs` / `timers` / `effects` / `events-in`）T7 起**全都绑了**：`instantiate` 之前
//!   仍先预检 import 集合（[check_unbound_imports]），唯一还能被它拒的宿主接口是**宿主没注入
//!   `TimerPort` 时的 `timers`**（`wasm.interface_missing`）；只有 `wasi:*` 走
//!   `define_unknown_imports_as_traps` 的 trap stub（宿主一个都不授予：真调用即 `wasm.trap`）。
//!
//! ## 服务：两条路径（§8.2 / T5 类型化 + T6 动态桥）
//!
//! - **类型化路径**（接口在宿主绑定表里）：**提供**（`start` 成功后）组件 export 的服务接口全名逐个查
//!   绑定表 → 造 `GuestCall`、调绑定的 `provide`（`ctx.provide(ServiceKey::<Proxy>, proxy)`，同名冲突 =
//!   `lifecycle.service_conflict`）；**消费**（建 `Linker` 时）从 `ctx.service(全名)` 取出代理
//!   （`inject` 已经保证有提供方）、过 `accepts` 反向 downcast 后存进本实例的 `services` 表，再调绑定
//!   的 `bind_import` 把接口绑进 `Linker`（`func_wrap` 转发到代理方法）。
//! - **动态桥**（接口**不在**绑定表里、`WasmConfig.dynamic_services = true`；§8.2 第二条路径 / D-M4-21 / 22 /
//!   24 / 25 / 26 / 27）：**提供** → 造 [`crate::WasmService`] 句柄（提供方实例槽 + 接口的 export 类型），
//!   `ctx.provide_named(接口全名, 句柄)` 登记（内核名 = 接口全名，含版本）；**消费** → `ctx.service(全名)` 取
//!   出的值必须是那个动态句柄，**激活期结构比对**（consumer 的 import 类型 vs provider 的 export 类型）→
//!   不一致 `wasm.interface_mismatch`（消息给接口全名与两边类型摘要）→ 一致就为 import 的每个函数建
//!   `LinkerInstance::func_new` 转发函数，`Func::call(&[Val])` 把 `Val` 转给提供方的 export（细节在
//!   [`crate::dynamic`]）。提供方 trap 在桥接层接住 → consumer 那次调用得到 `err`（消息带提供方名）、
//!   提供方实例账本落 `Failed`、consumer 不级联；重入（A→B→A）返回 `err("… reentrant …")`。
//!   `dynamic_services = false`（回退开关，D-M4-27）时两条边都退回「宿主认识所有服务接口」：
//!   不认识的服务接口一律 `wasm.interface_missing`。
//!
//! ## 日志（§10.2 / API-38）
//!
//! 账本每次**转移**都在调 `transition` 的同一处打一条（[log_transition]），字段
//! `name=… instance=… phase=…`；卸载那条（`Disposed`）多带 `effects=…`（这次清了几条 guest 清理 —— 口径是
//! **登记成功过几条**：每条登记成功的清理恰好跑一次，早注销的在 dispose 时跑、其余卸载时跑，所以到那一刻
//! 这个数就等于「清了几条」；登记被拒的那次不计数）；
//! 装载成功一条 `name=… version=… artifact=… api=… limits=…`（按 §10.2 的表：打 `limits`，不打
//! `capabilities`）；装载 / 激活失败一条 `name=… phase=… code=… message=…`（`phase` 是**失败时停在哪一步**：`Loading` /
//! `Configuring` / `Starting`，不是 `Failed` —— 先拍相位再 `registry.fail`）。全部走内核 `Logger`
//! 门面（不直接写 stdout）。
//!
//! ## 两个必须写明的实现口径
//!
//! 1. **重入与借用**：进 guest 一律经 [`InstanceSlot::call`] —— 它把 `Store` 从槽里「借出」再
//!    调，调用期间槽不持 `RefCell` 借用（这样 guest 回调宿主 import 时还能回到槽 / adapter）；
//!    借出期间再进一次 guest 会拿到 `wasm.stopped`（不是 panic）；清理回调（`run-effect`）若是在
//!    一次 guest 调用里被要求的（`effects::dispose`），挂起等这次调用返回再跑；
//! 2. **guest 自己报的错**：`configure` 返回 `Err` 归 `config.invalid`（配置非法），`start` 返回 `Err` 归
//!    `wasm.trap`；消息里带插件名与 guest 给的那句话（W-03 的「错误可读」）。
//!
//! ## 运行期故障 → fiber `Failed`（§8.5 / T8）
//!
//! 四类故障（`wasm.trap` / `wasm.limit_memory` / `wasm.limit_time` / `wasm.limit_fuel`）在**运行期**
//! 从四条入口进来：类型化服务调用（`call_export`）、动态服务调用（`call_dynamic`）、事件回调
//! （`call_event`）、定时器回调（`call_timer`）。四条都走 [InstanceSlot::call] 的
//! `EntryMode::Runtime` 那条路，拿到故障四类的错之后交给 [InstanceSlot::raise_fault]：
//!
//! 1. 故障位（与 `WasmPlugin` 共享的 `Rc<RefCell<Option<CordisError>>>`）**钉住**那条错，只有
//!    第一次生效；2. `registry.fail`（账本 `Active → Failed` + `error`）；3. 一条 §10.2 的故障
//!    日志（`name=… instance=… code=… ` + 定位字段 + `message=…`）；4. `fiber.restart()` 推到完成
//!    —— `restart()` 重跑 `apply`，而 `activate` 一进来就看故障位、立刻返回那条错，于是内核把
//!    这条 fiber 落到 `Failed`、`fiber.error()` 就是这条错（**不加内核 API、不改内核失败语义**）。
//!    那一次 `restart` 触发的 unloading 会按 LIFO 清掉这条 fiber 的 effect（服务 / 事件 hook / 定时器 /
//!    guest 清理 / `wasm:instance` 丢 `Store`）—— 所以**故障路径上的资源同样按正常路径清干净**。
//!
//! **第 1–3 步当场做，第 4 步先问 [transitions_quiescent]**（判据是「本线程上有没有 fiber 转移可能正在
//! 飞」，见那个函数的文档）：能确认没有 → 当场把 `restart()` 推到完成；确认不了（另一次 guest 调用或
//! 一轮本 crate 的 `apply` 在栈上）→ 把这次 restart **挂进延后队列**，由下一个可运行点
//! （[pump_pending_restarts]：下一次进 guest、下一次 `advance_epoch`）推它。挂起期间故障位 / 账本
//! `Failed` / 扇区 `Failed` / 故障日志都已经生效 —— 所以后续入口一律 `wasm.stopped`（不再重复
//! trap），计时器也会被摘表取消（[fire_timer]）。
//!
//! 驱动没在预算内收敛时（最典型：调用方是**原生**插件的 `apply` —— 那一轮转移在 `cordis-wasm` 里
//! 观察不到）**不静默丢**：记一条 `restart=deferred` 的 error、把这次 restart 挂回延后队列；
//! `InertiaDriver` 的 `Drop` 会把那一轮 abort 并重排，fiber 不会卡在转移中态。
//!
//! **`auto_tick = Some` 的 ticker 线程不是可运行点**（§2.6 的跨线程许可只到 `Engine`）：它只调
//! `Engine::increment_epoch()`，不碰这里的 `PENDING_RESTARTS` / 内核状态（`!Send`）。所以 ticker 开没开，
//! 延后 restart 仍只在**主线程**上的两个入口被推：下一次进 guest、手动 `WasmHost::advance_epoch()`。
//!
//! 口径与边界记在 `docs/test-baseline.md` §4.16.1 第 2 条。
//!
//! **激活期失败**（`init` / `configure` / `start` 的错）不走这条路：错原样回给 `apply`，由内核
//! 自己的失败路径落 `Failed`（T4 起的口径，未改）。**清理回调**（`run-effect`）的 trap 只记日志并继续
//! （§8.8 的清理回调一行，`EntryMode::Teardown`）—— 它不该把一条正在卸载的实例再判一次死。
//!
//! ## 强引用环与解环（评审 minor 6，已知边界）
//!
//! 激活期存在这样一条环：`FiberCell → EffectNode → disposer 闭包 → Rc<InstanceSlot> → Store →
//! HostState → Rc<AdapterCtx> → Context → FiberCell`（闭包要能回调 guest，所以持槽；槽持 `Store`；
//! `Store` 的 `HostState` 持 adapter；adapter 持 `Context` 打日志与注册 effect）。**正常卸载 / 关停
//! 会解环**：`wasm:instance` 的 disposer 把 `Store` 从槽里摘掉，并在丢之前把 `HostState.adapter`
//! 置空、清掉 guest 清理表的 `Disposer`（[InstanceSlot::drop_store]），于是 `AdapterCtx → Context`
//! 那条边断了。[Runtime 未 shutdown 直接 drop] 时内核的 effect 一个都不跑，这条环会把该实例
//! （槽 + `Store` + adapter）留住——与 hmr 的 worker 环同口径的已知边界（记录在
//! `docs/test-baseline.md` §4.12.2）。

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::task::{Context as TaskContext, Waker};

use cordis_core::{
    Context, CordisError, Disposer, ErrorCode, Fiber, Inject, LocalBoxFuture, LogLevel, Logger,
    Plugin,
};
use serde_json::Value;
use wasmtime::component::types::{ComponentFunc, ComponentItem};
use wasmtime::component::{
    Component, ComponentNamedList, Func, Instance, Lift, Linker, Lower, Resource, ResourceType,
    TypedFunc, Val,
};
use wasmtime::{Engine, Store, StoreContextMut};

use crate::capability::{
    is_host_interface, Capability, EVENT_TYPES_INTERFACE, ON_EVENTS_INTERFACE,
};
use crate::contract::Contract;
use crate::dynamic::{
    compare_interface_types, downcast_service, summarize_interface, write_error_result, WasmService,
};
use crate::engine::{build_linker, build_store, reset_budgets, HostState};
use crate::event::EventPayload;
use crate::fault::{classify_error, fault_error};
use crate::host::WasmHost;
use crate::manifest::Manifest;
use crate::registry::{InstanceId, InstancePhase, WasmRegistry};
use crate::service::GuestCall;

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
    service_exports: Vec<String>,
    /// 故障位（§8.5 第 1 / 5 条）：运行期 trap / 超限的**第一手**错就钉在这里，粘到**这个
    /// `WasmPlugin` 实例**为止 —— `WasmPluginFactory::spawn` 每次都 `WasmPlugin::new` 建一个新的，
    /// 所以同一条 fiber 上的 `restart()` / `update()` 重跑 `apply` 都还是这条错，要清掉它得重新
    /// 解析 / 重新 spawn（新工厂 → 新 `WasmPlugin`）。`apply` 一进来先看它（[WasmPlugin::activate]
    /// 的开头），看到了就立刻返回那条错、不实例化也不登记任何 effect。
    ///
    /// 共享句柄：适配器（[InstanceSlot::raise_fault]）写，`apply` 读。
    fault: Rc<RefCell<Option<CordisError>>>,
}

impl fmt::Debug for WasmPlugin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WasmPlugin")
            .field("manifest", &self.manifest.name)
            .field("version", &self.manifest.version)
            .field("artifact", &self.artifact)
            .field("service_imports", &self.service_imports)
            .field("service_exports", &self.service_exports)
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
        let service_exports = service_exports_of(&component, host.engine());
        Self {
            host,
            manifest,
            component,
            contract,
            artifact,
            service_imports,
            service_exports,
            fault: Rc::new(RefCell::new(None)),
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

    /// 组件 export 的服务接口全名（v1.1：从组件类型推导；`start` 成功后按宿主绑定表登记）。
    pub fn service_exports(&self) -> &[String] {
        &self.service_exports
    }

    /// 适配器钉着的宿主契约。
    pub fn contract(&self) -> &Rc<Contract> {
        &self.contract
    }

    /// 一次激活（§8.1 第 5 步）：四阶段 + 账本 + 两条端点 effect。
    ///
    /// **先看故障位**（§8.5 第 3 / 5 条）：运行期 trap / 超限把故障位钉上之后，内核的 `restart()`
    /// 会重跑 `apply` —— 这里立刻返回那条错，不 spawn 账本条目、不建 `Store`、不登记任何 effect，
    /// 于是内核把这条 fiber 落到 `Failed`、`fiber.error()` 正是那条错。故障位粘住：再 `restart()`
    /// 多少次都是同一条错，直到宿主换一个工厂（重新解析 / 重装 = 新的 `WasmPlugin`）。
    fn activate(&self, ctx: Context, config: Value) -> Result<(), CordisError> {
        // 本 crate 的 apply 在栈上 = 有一轮 fiber 转移正在本线程上跑（[transitions_quiescent] 靠它判
        // 「能不能驱动 restart」）。守卫在函数开头就立起来，故障位那条早退也算在这一轮里。
        let _applying = ApplyGuard::enter();
        if let Some(error) = self.fault.borrow().clone() {
            return Err(error);
        }
        let host = Rc::clone(&self.host);
        let registry: WasmRegistry = host.registry();
        let limits = *host.limits();
        let plugin = self.manifest.name.clone();
        let artifact = self.artifact.clone().unwrap_or_else(zero_artifact);
        let logger = ctx.logger(&format!("{}:{}", host.config().label, plugin));

        // 宿主实例数上限（§7.6）：**建新 Store 之前**按 `live_count()` 判（T8 的占位口径：`Store` 还在就
        // 占位，延后失败的实例也算）。到上限就拒绝装载，错误码按方案 §7.6 沿用 `wasm.trap`（不新增第 15
        // 个码），message 说明是**宿主实例数上限**。**检查在 `spawn` 之前**：被拒的这次不落账本条目、
        // 不占名额（卸掉一个之后名额立刻归还，见 `max_instances_*` 用例）。
        // 注：`max_instances == 0` 不采用「一个都不许装」的语义 —— `WasmLimits::validate` 已把它拦成
        // `config.invalid`（否则 `live_count() >= 0` 恒真，所有装载都会被报成插件侧的 `wasm.trap`）。
        let live = registry.live_count();
        if live >= limits.max_instances {
            let error = CordisError::new(
                ErrorCode::WasmTrap,
                format!(
                    "plugin `{plugin}`: host instance limit reached (max_instances = {}, live instances = {live})",
                    limits.max_instances
                ),
            );
            // §10.2 的「装载 / 激活失败」一行（这次没有账本条目，所以 phase 记 `Loading`、不记 instance）。
            logger.error(format!(
                "name={plugin} phase=Loading code={} message={}",
                error.code.as_str(),
                error.message
            ));
            return Err(error);
        }

        let id = registry.spawn(
            plugin.clone(),
            self.manifest.version.to_string(),
            artifact.clone(),
            limits,
        );

        // 实例槽：Store / Instance 都在里面；adapter 经 Weak 指回来（环在卸载时解，见模块文档）。
        // 槽里带故障位（与 `WasmPlugin` 共享同一个 `Rc`）与这条 fiber 的句柄（§8.5 的 `restart()` 落点）。
        let slot = Rc::new(InstanceSlot::new(
            plugin.clone(),
            logger.clone(),
            registry.clone(),
            id,
            Rc::clone(&self.fault),
            ctx.fiber(),
        ));
        let adapter = Rc::new(AdapterCtx::new(
            ctx.clone(),
            logger.clone(),
            Rc::downgrade(&slot),
            plugin.clone(),
            Rc::clone(&self.contract),
        ));

        let outcome = self.run_activation(
            &ctx, &config, &host, &registry, &slot, &adapter, id, &logger,
        );

        if let Err(error) = &outcome {
            // §10.2 的「装载 / 激活失败」一行：name、phase、code、message。
            //
            // **phase 要在 `registry.fail` 之前读**：`fail` 一调账本相位就变成 `Failed` 了，那时再读
            // 只能读到 `Failed` —— 看不出失败停在哪一步（`Loading` = 实例化前后、`Configuring` =
            // configure 期间、`Starting` = start 期间）。所以先拍下这一步的相位，再记账。
            let phase = registry
                .get(id)
                .map(|entry| entry.phase.as_str().to_owned())
                .unwrap_or_else(|| InstancePhase::Loading.as_str().to_owned());
            // 账本与 fiber 同一个错（§8.1 第 6 步）：`fiber.error()` 读得到，账本里也读得到。
            registry.fail(id, error.clone());
            logger.error(format!(
                "name={plugin} phase={phase} code={} message={}",
                error.code.as_str(),
                error.message
            ));
            // **不在这里丢 `Store`**：内核是收到 `apply` 的 `Err` 之后才回滚本轮已登记的 effect 的
            // （`run_unload` → 逆序），提前丢会让「先登记清理、后失败」的插件的 guest 清理全部空跑成
            // `wasm.stopped`。丢 `Store` 由 `wasm:instance` 的 disposer 在 LIFO 最后做（§8.4 第 6 步）。
            return outcome;
        }

        // §10.2 的「装载成功」一行：name、version、artifact、api、limits（**不打 capabilities**）。
        logger.info(format!(
            "name={plugin} version={} artifact={artifact} api={} limits={}",
            self.manifest.version,
            self.manifest.api_range,
            format_limits(&host.config().limits)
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
            let logger = logger.clone();
            let plugin = plugin.to_owned();
            ctx.effect("wasm:instance", move |_scope| {
                Ok(Disposer::from_fn(move || {
                    // 这时 guest 清理都跑完了（LIFO 最后清）：这个数 = 这实例**登记成功过**几条 guest 清理
                    // = 到这一刻「清了几条」（每条恰好跑一次，含提前注销的）。
                    let effects = slot.guest_effects();
                    slot.drop_store();
                    let failed =
                        registry.get(id).map(|entry| entry.phase) == Some(InstancePhase::Failed);
                    if !failed {
                        // §10.2 的「卸载」一行：name、instance、effects（清了几条）。
                        log_transition(
                            &registry,
                            id,
                            InstancePhase::Disposed,
                            &logger,
                            &plugin,
                            Some(format!("effects={effects}")),
                        );
                    }
                }))
            })?;
        }

        // ③ 预检未绑 import（只放行宿主绑了的 logs / timers / effects、绑定表认识的服务接口、
        //    dynamic_services 开时的动态服务接口与 wasi:*），再建每实例 Store + Linker
        //    （宿主 import + 类型化 / 动态服务 import）。
        let dynamic_services = host.config().dynamic_services;
        check_unbound_imports(
            &self.component,
            host.engine(),
            plugin,
            &self.contract,
            dynamic_services,
        )?;
        let mut store = build_store(host.engine(), &host.config().limits)?;
        store.data_mut().adapter = Some(Rc::clone(adapter));
        let mut linker = build_linker(host.engine());
        bind_host_imports(&mut linker)?;
        bind_service_imports(
            &mut linker,
            &self.component,
            host.engine(),
            &self.service_imports,
            &self.contract,
            ctx,
            adapter,
            plugin,
            dynamic_services,
        )?;
        // 只给 `wasi:*` 兜 trap stub（上一步的预检保证走到这里时，未绑的非 `wasi:*` import 已经没有了）：
        // guest 按 wasm32-wasip2 编必然带 wasi import，宿主一个都不授 —— 真调用即 `wasm.trap`。
        linker
            .define_unknown_imports_as_traps(&self.component)
            .map_err(|error| {
                CordisError::new(
                    ErrorCode::Internal,
                    format!("cordis-wasm: cannot stub the unbound wasi imports as traps: {error}"),
                )
            })?;
        let instance = linker
            .instantiate(&mut store, &self.component)
            .map_err(|error| {
                let fault = classify_error(store.data().limiter.denied(), &error);
                // 账本的 `traps`（§6.2 的「陷阱次数」）：实例化期的 trap / limiter 拒绝也算一次。
                registry.record_trap(id);
                fault_error(fault, plugin, "instantiate", &format!("{error:#}"))
            })?;
        slot.install(store, instance);

        // ④ init → Configuring。
        slot.call_init()?;
        log_transition(
            registry,
            id,
            InstancePhase::Configuring,
            logger,
            plugin,
            None,
        );

        // ⑤ configure(config-json) → Starting。
        let config_json = serde_json::to_string(config).unwrap_or_else(|_| "null".to_string());
        slot.call_configure(&config_json)?;
        log_transition(registry, id, InstancePhase::Starting, logger, plugin, None);

        // ⑥ start → 登记组件 export 的服务接口（注册在 wasm:stop 之前、guest 清理之后：卸载按 LIFO
        //    先停实例、再摘服务（依赖方收敛）、再跑 guest 清理，§8.4 第 2–5 步）→ 注册 wasm:stop
        //    （注册最晚 ⇒ LIFO 最先清）→ Active。
        slot.call_start()?;
        register_services(
            ctx,
            slot,
            &self.service_exports,
            &self.contract,
            plugin,
            &self.component,
            host.engine(),
            dynamic_services,
        )?;
        // 宿主 → 插件（§8.3 / T7）：按清单 `subscribe` 给每个事件挂一条 plain hook（`ctx.on`）。注册在服务
        // 之后、`wasm:stop` 之前 ⇒ 卸载 LIFO 是 wasm:stop → 事件 hook → 服务下线 → guest 清理 → 丢 Store
        // （§8.4 第 2–6 步）。
        register_event_hooks(ctx, slot, &self.contract, &self.manifest.subscribe, plugin)?;
        {
            let slot = Rc::clone(slot);
            let registry = registry.clone();
            let logger = logger.clone();
            let plugin = plugin.to_owned();
            ctx.effect("wasm:stop", move |_scope| {
                Ok(Disposer::from_fn(move || {
                    log_transition(
                        &registry,
                        id,
                        InstancePhase::Stopping,
                        &logger,
                        &plugin,
                        None,
                    );
                    slot.mark_stopping();
                    if let Err(error) = slot.call_stop() {
                        logger.error(format!(
                            "name={plugin} instance={} phase=Stopping code={} message={}",
                            id.get(),
                            error.code.as_str(),
                            error.message
                        ));
                    }
                    log_transition(
                        &registry,
                        id,
                        InstancePhase::Stopped,
                        &logger,
                        &plugin,
                        None,
                    );
                    // 之后所有「正常运行期」的入口一律 wasm.stopped；清理回调（run-effect）仍然放行
                    // （§8.4 第 5 步的清理排在 stop 之后）。
                    slot.mark_stopped();
                }))
            })?;
        }
        log_transition(registry, id, InstancePhase::Active, logger, plugin, None);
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
    /// hello 只 import 宿主接口（`logs` / `effects`），所以是 `Inject::none()`；import 了服务接口
    /// （如 `cordis:plugin-services/greeter@0.1.0`）时按接口全名进依赖，缺依赖 ⇒ fiber 停在
    /// `Pending`，就绪后自动激活（W-02），提供方退役再收敛（W-05）。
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

/// 账本转移 + **在同一处**打一条日志（§6.2 的表头 / API-38 的「每个转移写一条日志」）。
///
/// 日志形状：`name=<插件> instance=<账本 id> phase=<目标阶段>`，卸载那条（`Disposed`）多带
/// `effects=<清了几条 guest 清理>`（§10.2 的「卸载」一行）—— 口径是「登记成功过几条」：每条恰好跑
/// 一次（早注销的在 dispose 时跑掉、其余卸载时跑），所以卸载那一刻它就等于「清了几条」。转移不合法（状态机不接受 / id 不在
/// 账本）时不打日志，返回 `false`（与 [`WasmRegistry::transition`] 同口径）。
fn log_transition(
    registry: &WasmRegistry,
    id: InstanceId,
    to: InstancePhase,
    logger: &Logger,
    plugin: &str,
    extra: Option<String>,
) -> bool {
    let moved = registry.transition(id, to);
    if moved {
        let suffix = extra.map(|extra| format!(" {extra}")).unwrap_or_default();
        logger.info(format!(
            "name={plugin} instance={} phase={}{suffix}",
            id.get(),
            to.as_str()
        ));
    }
    moved
}

/// 把限额按 §10.2 的「装载成功」那行的字段形状拼成一段（`limits=…`）。
fn format_limits(limits: &crate::limits::WasmLimits) -> String {
    format!(
        "fuel={} time_ms={} tick_ms={} memory_bytes={} max_handles={} max_stack_bytes={} max_instances={}",
        limits.fuel,
        limits.time_ms,
        limits.tick_ms,
        limits.memory_bytes,
        limits.max_handles,
        limits.max_stack_bytes,
        limits.max_instances
    )
}

/// 把一条 effect 的 disposer **推到完成**（同步入口用不了 `.await`）。
///
/// 仓库现成写法（`cordis-plugin-timer` 的 `drive_disposer`、`cordis-loader` 的 `poll_now` 同一个套路）：
/// noop waker 把 [`cordis_core::Disposer::dispose`] 返回的 `DisposerFuture` poll 到 `Ready`。内核
/// effect 的清理 future 是 `EffectCleanupWait`（可能要几轮才就绪，先清子 effect 再清自己），所以这里
/// 循环推、上限与 `poll_now` 同数；推不完也不丢（effect 节点自己留着清理 future，fiber 卸载时的
/// 等待点会接着推）。
fn drive_disposer(disposer: &Disposer) {
    let waker = Waker::noop();
    let mut task = TaskContext::from_waker(waker);
    let mut future = disposer.dispose();
    let mut future = Pin::new(&mut future);
    for _ in 0..10_000 {
        if future.as_mut().poll(&mut task).is_ready() {
            return;
        }
    }
}

/// 宿主**绑了**的宿主接口（**唯一事实源**）：预检放行表（[check_unbound_imports]）与绑定表
/// （[bind_host_imports]）都只读它。T7 起四个宿主接口（`logs` / `timers` / `effects` / `events-in`）
/// 全在表里；加 / 减一项只改这一个数组，别在另一边再抄一份（`bind_host_imports` 用
/// `let [logs_name, timers_name, effects_name, events_name] = …` 解构，长度变了它当场编不过）。
///
/// **服务接口**（`cordis:plugin/` 之外的包）不在这个表里：它们走宿主绑定表（[bind_service_imports] /
/// [register_services]），表里没有的在加载期/激活期拒（动态桥在 T6）。
const BOUND_HOST_INTERFACES: [Capability; 4] = [
    Capability::Log,
    Capability::Timer,
    Capability::Effect,
    Capability::Event,
];

/// [BOUND_HOST_INTERFACES] 的接口全名表（由它算出，加绑定时只改那一个数组）。
fn bound_host_interfaces() -> [&'static str; BOUND_HOST_INTERFACES.len()] {
    BOUND_HOST_INTERFACES.map(Capability::interface_name)
}

/// 预检组件 import（§5.6 / 评审 minor 1）：**只放行**宿主绑了的那几个与 `wasi:*`。
///
/// 为什么要有这一步：`define_unknown_imports_as_traps` 会把**所有**未绑 import 都兜成 trap stub，于是
/// 「`timers` 没绑时 `instantiate` 如实失败」这条不成立（变成调用才 trap），宿主侧漏绑也暴露不出来。
/// 这里先把「不是 `wasi:*` 又没绑」的 import 挡在 `instantiate` 之前，给一条能指到接口全名的
/// `wasm.interface_missing`；剩下的未绑 import 只有 `wasi:*`，trap stub 因此只作用在 wasi 上。
/// T7 起四个宿主接口全绑，「宿主认识但这一次没绑」的可达例子只剩**没注入 `TimerPort` 的 `timers`**
/// （下面单列的那条）。
///
/// 上游注意事项：`define_unknown_imports_as_traps` 是 **调试用途**（`Val` API 很重、编译器未优化时
/// 开销大），且**接 `own<T>` 的 import 会泄漏**（值要到 `Store` 丢掉才析构）——本期 wasi stub 只是
/// 「调用就 trap」，不真传资源；给 `timers` / `events-in` 真绑定时**别**顺手用这个方法给它们兜底
/// （T5 / T7 都是真绑的）。
fn check_unbound_imports(
    component: &Component,
    engine: &Engine,
    plugin: &str,
    contract: &Contract,
    dynamic_services: bool,
) -> Result<(), CordisError> {
    let bound = bound_host_interfaces();
    for (name, _) in component.component_type().imports(engine) {
        if name == EVENT_TYPES_INTERFACE {
            // 类型接口（§7.1 的 `event-payload`）：只有类型、没有函数 —— 不限能力、宿主不用绑（wasmtime
            // 对「只导出类型的实例 import」允许 Linker 里没有它）。用了事件接口的组件会顺带 import 它。
            continue;
        }
        if name == Capability::Timer.interface_name() && contract.timer_port().is_none() {
            // `timers` 在绑定表里，但宿主没注入 `TimerPort`：绑定不了（宿主配置问题，指到接口）。
            return Err(CordisError::new(
                ErrorCode::WasmInterfaceMissing,
                format!(
                    "plugin `{plugin}`: the component imports `{name}`, but the host contract has no `TimerPort` to bind it (inject one via `ContractBuilder::timer`)"
                ),
            ));
        }
        if bound.contains(&name) || name.starts_with("wasi:") {
            continue;
        }
        if contract.service_binding(name).is_some() {
            // 宿主认识的服务接口：类型化路径（`bind_service_imports` 负责绑）。
            continue;
        }
        if !is_host_interface(name) && name.contains(':') && dynamic_services {
            // 宿主不认识的服务接口 + 动态桥开着：`bind_service_imports` 会做激活期结构比对并绑 `func_new`
            // 转发函数（T6 / §8.2 第二条路径）。**宿主接口（`cordis:plugin/` 前缀）不走这条**——它们
            // 必须在宿主接口表里（[BOUND_HOST_INTERFACES]），没绑的（本期 `events-in`）仍在这里拒。
            continue;
        }
        let hint = if is_host_interface(name) {
            format!(
                "the host interface table does not know this contract version; bound: {}",
                bound.join(", ")
            )
        } else if name.contains(':') {
            "dynamic_services is disabled and the host has no service binding for it".to_owned()
        } else {
            format!("bound: {}", bound.join(", "))
        };
        return Err(CordisError::new(
            ErrorCode::WasmInterfaceMissing,
            format!(
                "plugin `{plugin}`: the component imports `{name}`, which this host does not bind ({hint})"
            ),
        ));
    }
    Ok(())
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

/// 组件 export 的服务接口全名（v1.1）：与 [service_imports_of] 同一过滤口径（不看清单）。
fn service_exports_of(component: &Component, engine: &wasmtime::Engine) -> Vec<String> {
    component
        .component_type()
        .exports(engine)
        .filter(|(name, _)| {
            !is_host_interface(name) && !name.starts_with("wasi:") && name.contains(':')
        })
        .map(|(name, _)| name.to_owned())
        .collect()
}

/// 消费方（§8.2 的两条路径）：对组件 import 的每个服务接口，按宿主绑定表分派。
///
/// - **类型化**（绑定表里有）：把内核里已经提供的代理存进本实例的 `services` 表，并把接口绑进
///   `Linker`（import 名 = 接口全名）。`inject` 已经保证「有提供方」；取不到值 →
///   `wasm.interface_missing`；取到的不是绑定表认识的代理 → `wasm.interface_mismatch`。
/// - **动态桥**（绑定表里没有且 `dynamic_services` 开着）：取 `ctx.service(全名)` 的值，必须是
///   [`WasmService`] 句柄（不是 → `wasm.interface_mismatch`）；**激活期结构比对** consumer 的 import
///   类型 vs provider 的 export 类型（不一致 → `wasm.interface_mismatch`，消息给接口全名与两边类型
///   摘要）→ 一致就把句柄记进本实例的 `dynamic_services` 表、为 import 的每个函数建 `func_new`
///   转发函数。每次比对打一条 §10.2 的「动态服务绑定」日志：`iface=… provider=… consumer=… ok=…`。
#[allow(clippy::too_many_arguments)]
fn bind_service_imports(
    linker: &mut Linker<HostState>,
    component: &Component,
    engine: &Engine,
    imports: &[String],
    contract: &Contract,
    ctx: &Context,
    adapter: &AdapterCtx,
    plugin: &str,
    dynamic_services: bool,
) -> Result<(), CordisError> {
    for name in imports {
        let value = ctx.service(name).ok_or_else(|| {
            CordisError::new(
                ErrorCode::WasmInterfaceMissing,
                format!(
                    "plugin `{plugin}`: service interface `{name}` has no provider at activation"
                ),
            )
        })?;
        if let Some(binding) = contract.service_binding(name) {
            if !(binding.accepts)(value.as_ref()) {
                return Err(CordisError::new(
                    ErrorCode::WasmInterfaceMismatch,
                    format!(
                        "plugin `{plugin}`: service `{name}` is provided, but not by a host-bound guest proxy (reverse downcast failed)"
                    ),
                ));
            }
            adapter.bind_service(binding.name, value);
            (binding.bind_import)(linker)?;
            continue;
        }
        if !dynamic_services {
            // 兜底：正常路径到不了这里——`dynamic_services = false` 时服务接口 import 在加载前就被
            // `validate`（⑤）拒掉，`check_unbound_imports` 也会先拦一遍（评审 minor 3）。留着是防
            // 「绕过加载前校验」的入口（例如直接用 `WasmHost::factory` 拼出来的工厂）。
            return Err(CordisError::new(
                ErrorCode::WasmInterfaceMissing,
                format!(
                    "plugin `{plugin}`: service interface `{name}` is not in the host service binding table and dynamic_services is disabled"
                ),
            ));
        }
        let Some(service) = downcast_service(&value) else {
            return Err(CordisError::new(
                ErrorCode::WasmInterfaceMismatch,
                format!(
                    "plugin `{plugin}`: service interface `{name}` is provided, but not by a dynamic wasm service handle (reverse downcast failed)"
                ),
            ));
        };
        let Some(import_type) = component_import_type(component, engine, name) else {
            return Err(CordisError::new(
                ErrorCode::WasmInterfaceMissing,
                format!(
                    "plugin `{plugin}`: the component does not import service interface `{name}`"
                ),
            ));
        };
        // 评审 minor 9：句柄自带的接口全名必须就是消费方 import 的这个名字——宿主把句柄登记到别的名字下时
        // 不能拿句柄自带的那个接口类型去比（比出来的结论会张冠李戴）。
        if service.interface() != name {
            return Err(CordisError::new(
                ErrorCode::WasmInterfaceMismatch,
                format!(
                    "plugin `{plugin}`: service interface `{name}` is provided by a dynamic handle that declares interface `{}` (provider `{}`); the handle must declare the same interface full name",
                    service.interface(),
                    service.plugin()
                ),
            ));
        }
        let provider = service.plugin().to_owned();
        match compare_interface_types(engine, &import_type, service.export_type()) {
            Ok(()) => {
                adapter.logger.info(format!(
                    "iface={name} provider={provider} consumer={plugin} ok=true"
                ));
                adapter.bind_dynamic_service(name.clone(), Rc::clone(&service));
                bind_dynamic_import_functions(linker, engine, name, &import_type, plugin)?;
            }
            Err(difference) => {
                adapter.logger.error(format!(
                    "iface={name} provider={provider} consumer={plugin} ok=false"
                ));
                let consumer_summary = summarize_interface(engine, &import_type);
                let provider_summary = summarize_interface(engine, service.export_type());
                return Err(CordisError::new(
                    ErrorCode::WasmInterfaceMismatch,
                    format!(
                        "plugin `{plugin}`: service interface `{name}` type mismatch between the consumer import and provider `{provider}`: consumer {consumer_summary} vs provider {provider_summary} ({difference})"
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// 组件 import 的某个服务接口的类型项（`ComponentItem`；结构比对的左边）。
fn component_import_type(
    component: &Component,
    engine: &Engine,
    name: &str,
) -> Option<ComponentItem> {
    component
        .component_type()
        .imports(engine)
        .find(|(import_name, _)| *import_name == name)
        .map(|(_, external)| external.ty)
}

/// 把动态服务接口绑进消费方的 `Linker`：为 import 的**每个函数**建一条 `func_new` 转发函数。
///
/// 闭包不捕获 `Rc`（wasmtime 要求 `Send + Sync`）：它只捕获接口 / 函数名，调用时按接口全名从
/// `store.data()` 取本实例绑到的 [`WasmService`] 句柄（[`HostState::dynamic_service`]）。提供方返回
/// 的 `Val` 原样填进结果槽；桥接层接住的错误（提供方 trap / 重入 / 提供方没了）写成 `err(message)`
/// —— 动态接口统一 `result<_, string>`，所以 consumer 这次调用只拿 `err`，不级联。
fn bind_dynamic_import_functions(
    linker: &mut Linker<HostState>,
    engine: &Engine,
    interface: &str,
    import_type: &ComponentItem,
    plugin: &str,
) -> Result<(), CordisError> {
    let ComponentItem::ComponentInstance(instance) = import_type else {
        return Err(CordisError::new(
            ErrorCode::WasmInterfaceMismatch,
            format!(
                "plugin `{plugin}`: service interface `{interface}` is not an interface instance"
            ),
        ));
    };
    let mut target = linker.instance(interface).map_err(|error| {
        CordisError::new(
            ErrorCode::Internal,
            format!("cordis-wasm: cannot bind dynamic service import `{interface}`: {error}"),
        )
    })?;
    for (func_name, external) in instance.exports(engine) {
        if !matches!(external.ty, ComponentItem::ComponentFunc(_)) {
            continue;
        }
        let interface_name = interface.to_owned();
        let function_name = func_name.to_owned();
        target
            .func_new(
                func_name,
                move |store: StoreContextMut<'_, HostState>,
                      ty: ComponentFunc,
                      params: &[Val],
                      results: &mut [Val]|
                      -> Result<(), wasmtime::Error> {
                    let service = store.data().dynamic_service(&interface_name);
                    let Some(service) = service else {
                        return Err(wasmtime::Error::msg(format!(
                            "cordis-wasm: dynamic service `{interface_name}` / `{function_name}` is not bound in this instance"
                        )));
                    };
                    match service.call(&function_name, params) {
                        Ok(values) => {
                            if values.len() != results.len() {
                                return Err(wasmtime::Error::msg(format!(
                                    "cordis-wasm: dynamic service `{interface_name}` / `{function_name}` returned {} value(s), expected {}",
                                    values.len(),
                                    results.len()
                                )));
                            }
                            for (slot, value) in results.iter_mut().zip(values) {
                                *slot = value;
                            }
                            Ok(())
                        }
                        Err(message) => write_error_result(&ty, results, message),
                    }
                },
            )
            .map_err(|error| {
                CordisError::new(
                    ErrorCode::Internal,
                    format!(
                        "cordis-wasm: cannot bind dynamic service import `{interface}` / `{func_name}`: {error}"
                    ),
                )
            })?;
    }
    Ok(())
}

/// 提供方（§8.2 的两条路径）：`start` 成功后，把组件 export 的每个服务接口登记进内核。
///
/// - 表里有（类型化）→ 造 `GuestCall`，调绑定的 `provide`（`ctx.provide`；同名冲突原样回
///   `lifecycle.service_conflict`）；
/// - 表里没有且 `dynamic_services` 开着（动态桥）→ 造 [`WasmService`] 句柄（提供方实例槽 + 该接口的
///   export 类型），`ctx.provide_named(接口全名, 句柄)` 登记（内核名 = 接口全名，含版本；同名冲突照旧
///   `lifecycle.service_conflict`）；
/// - 表里没有且 `dynamic_services` 关着 → `wasm.interface_missing`（退回「宿主认识所有服务接口」）。
///
/// **失败时机与后果（评审 minor 6，T5 记账、T6 延续）**：这一拒发生在 `start` 成功之后（登记服务这一步），
/// 所以 **`start` 的副作用已经跑过**；又因为 `wasm:stop` 还没登记（它在本函数之后注册，见
/// [WasmPlugin::run_activation] 第 ⑥ 步），内核 LIFO 回滚时**不会调 guest 的 `stop`**。回滚会跑的
/// 是：`wasm:instance`（丢 `Store`、账本到 `Failed` 不覆盖成 `Disposed`）与 `start` 里已经登记过的
/// guest 清理（各一次）。
#[allow(clippy::too_many_arguments)]
fn register_services(
    ctx: &Context,
    slot: &Rc<InstanceSlot>,
    exports: &[String],
    contract: &Contract,
    plugin: &str,
    component: &Component,
    engine: &Engine,
    dynamic_services: bool,
) -> Result<(), CordisError> {
    for name in exports {
        if let Some(binding) = contract.service_binding(name) {
            let call = Rc::new(GuestCall::new(
                Rc::downgrade(slot),
                plugin.to_owned(),
                name.clone(),
            ));
            // `provide` 自己就是一条 effect：随这个 fiber 卸载退役，依赖方收敛（W-05）。
            (binding.provide)(ctx, call)?;
            continue;
        }
        if !dynamic_services {
            return Err(CordisError::new(
                ErrorCode::WasmInterfaceMissing,
                format!(
                    "plugin `{plugin}`: the component exports service interface `{name}`, which is not in the host service binding table and dynamic_services is disabled"
                ),
            ));
        }
        let Some(export_type) = component
            .component_type()
            .get_export(engine, name)
            .map(|external| external.ty)
        else {
            return Err(CordisError::new(
                ErrorCode::WasmInterfaceMissing,
                format!(
                    "plugin `{plugin}`: the component does not export service interface `{name}`"
                ),
            ));
        };
        let service = WasmService::new(
            Rc::downgrade(slot),
            plugin.to_owned(),
            name.clone(),
            export_type,
            engine,
        );
        // `provide_named` 自己就是一条 effect：随本 fiber 卸载退役；同名冲突照旧
        // `lifecycle.service_conflict`（W-04 的动态侧）。
        ctx.provide_named(name, Rc::new(service))?;
    }
    Ok(())
}

/// 同实例重入事件的**上限**（major 2）：既是「一次最外层 drain 最多投几条排队事件」，也是「待投队列最长
/// 几条」。
///
/// 为什么要有：guest 在 `on-event` 里对自己（或一个会回流的事件环）发事件会形成不终止的 FIFO drain ——
/// 每次投递都 `reset_budgets` 重设 fuel（§5.3「预算按一次调用算」），limiter 抓不到，方案也没定这条的
/// 判定码。本卡先给一个**有限**的上限：到上限就记一条 error 并停止 drain（剩余事件丢弃、不再投递），
/// **不新增错误码**。
///
/// **T8 定案（上限与错误码口径）**：`MAX_EVENT_DRAIN = 64` **保持不变**（不调参：阈值与复核归 T11 + 负责人），
/// **不新增错误码** —— 超限只记一条 error（带 `drain_limit=` / `queue_limit=` 与丢弃条数），不把持续
/// 自发的 guest 算成一次 emit 失败。理由：这是宿主保护插件失控的**池级上限**，不是插件的错，
/// 与 `max_instances` 同一类（§7.6：池级上限不新增码）；并且方案 §7.5 的十四个 `wasm.*` 码表里没有
/// 「事件太多」这一项，加码是加性改动，留给需要的时候再评审。口径落在这份文档、
/// `crates/cordis-wasm/tests/events.rs` 的 `w_m4_03_event_drain_stops_at_the_limit_and_drops_the_rest` /
/// `w_m4_03_event_queue_full_drops_new_events_with_one_error` 与 `docs/test-baseline.md` §4.16 的记账；
/// `docs/embedding-contract.md` API-48 里那句「待 T8 / T10 定」已在第 2 轮由 Leader 授权回填成「已由 T8 定案」。
///
/// 两条触发路径：
/// - **队列满**（`InstanceSlot::deliver_event`，guest 调用期间排队的长度到上限）：新事件丢弃 + 记一条 error
///   （不把持续自发的 guest 算成一次 emit 失败，返回 `Ok(())`）；
/// - **drain 超限**（`InstanceSlot::drain_pending_events`）：本次最外层 drain 已投满 `MAX_EVENT_DRAIN` 条仍有
///   排队的，剩余的整批丢弃 + 记一条 error（带丢弃条数）+ 停止 drain。
pub const MAX_EVENT_DRAIN: usize = 64;

/// 宿主 → 插件（§8.3 / W-06 / T7）：按清单 `subscribe` 给每个事件挂一条 **plain** hook（`ctx.on`），
/// hook 里把宿主载荷编成 `event-payload` 的对应分支、调 guest 的 `on-events::on-event`。
///
/// **注册时机**：`start` 成功、服务登记之后，`wasm:stop` 之前 —— 与 §8.4 的卸载顺序对齐：LIFO 是
/// `wasm:stop`（第 2 步）→ 事件 hook（第 3 步）→ 服务下线（第 4 步）→ guest 清理（第 5 步）→ 丢
/// `Store`（第 6 步）。`ctx.on` 自己是一条 effect（label `event:<事件名>`，hook 归 fiber），返回的
/// `Disposer` 直接丢掉 —— 不提前摘，卸载由内核 LIFO 做。
///
/// **只支持 plain 监听**（W-07 的边界）：hook 形态是 `Hook::plain`，guest 不参与 `serial` / `bail` /
/// `waterfall` 的返回值协商（那三种派发按形态筛 hook，这条会被跳过并记一条
/// `lifecycle.event_signature_mismatch` 告警）。
///
/// **失败**（事件表配错：行没带载荷类型 / 名字不在表里）：返回错，`apply` 失败、fiber `Failed`；
/// 失败时机与 [register_services] 同一条口径 —— `start` 的副作用已跑过、`wasm:stop` 还没登记所以
/// guest 的 `stop` 不跑（回滚跑 `wasm:instance` 与 `start` 里已登记的 guest 清理）。
fn register_event_hooks(
    ctx: &Context,
    slot: &Rc<InstanceSlot>,
    contract: &Contract,
    subscribe: &[String],
    plugin: &str,
) -> Result<(), CordisError> {
    // 防御性去重（minor 2）：加载前校验 ②′ 已经把清单里重复的 `subscribe` 项拒了（`wasm.manifest`）；
    // 绕过校验的入口（`WasmHost::factory` 直接给清单）到这里也不会挂两条 hook（guest 的 on-event 只调一次）。
    let mut seen: Vec<&str> = Vec::new();
    for name in subscribe {
        if seen.contains(&name.as_str()) {
            continue;
        }
        seen.push(name.as_str());
        let Some(event) = contract.event(name) else {
            // 加载前校验 ② 已经拒过；走到这里说明有漏网（或有别的入口绕过校验）。
            return Err(CordisError::new(
                ErrorCode::WasmInterfaceMissing,
                format!(
                    "plugin `{plugin}`: manifest subscribes to `{name}` which is not in the host event table"
                ),
            ));
        };
        let weak = Rc::downgrade(slot);
        let deliver: Rc<dyn Fn(EventPayload) -> Result<(), CordisError>> =
            Rc::new(move |payload: EventPayload| {
                let Some(slot) = weak.upgrade() else {
                    // 槽已经没了（`wasm:instance` 跑过）：这条 hook 只是还没来得及被摘（兜底），静默丢。
                    return Ok(());
                };
                // 同实例重入不嵌套：正在 guest 调用里时这里只是排队（W-08），最外层桥接返回前投完。
                // 实例停了（`wasm.stopped`）也是静默丢 —— hook 在 `wasm:stop` 之后按 LIFO 摘掉，这条
                // 投递已经不该送进 guest 了（静默丢，不把停掉的实例算成一次 emit 失败）。
                match slot.deliver_event(payload) {
                    Err(error) if error.code == ErrorCode::WasmStopped => Ok(()),
                    other => other,
                }
            });
        let _hook = event.subscribe_hook(ctx, deliver)?;
    }
    Ok(())
}

thread_local! {
    /// 进 guest 的嵌套深度（[GuestCallGuard] 进出各 ±1）：`> 0` 表示此刻正有 guest 在执行
    /// （宿主 → guest → 宿主 import → 另一个 guest …）。
    ///
    /// 与 [APPLY_DEPTH] 一起构成 `fiber.restart()` 的**安全判据**（[transitions_quiescent]）：
    /// 进 guest 的那条调用栈可能是从一轮 fiber 转移里发出来的（消费方在它自己的 `start` 里调提供方），
    /// 那时不能驱动 restart。
    static GUEST_DEPTH: Cell<u32> = const { Cell::new(0) };

    /// 本 crate 的 `apply`（[WasmPlugin::activate]）在栈上的层数：`> 0` 说明有一轮 fiber 转移正在
    /// 本线程上跑（`apply` 只由内核的转移驱动调用），这时不能驱动 restart。
    static APPLY_DEPTH: Cell<u32> = const { Cell::new(0) };

    /// §8.5 第 4 步**延后**的 `fiber.restart()` 队列：故障发生在「现在驱动会停住」的入口时挂在这里，
    /// 由 [pump_pending_restarts] 在下一个可运行点推。
    static PENDING_RESTARTS: RefCell<Vec<PendingRestart>> = const { RefCell::new(Vec::new()) };

    /// [pump_pending_restarts] 正在跑（防重入：驱动里的 disposer 会再进 guest 调用）。
    static PUMPING: Cell<bool> = const { Cell::new(false) };
}

/// 一次「延后的 restart」：哪条 fiber、哪个实例、那条错、用哪个日志门面记它的失败。
#[derive(Debug)]
struct PendingRestart {
    fiber: Fiber,
    plugin: String,
    id: InstanceId,
    error: CordisError,
    logger: Logger,
    /// 已经记过 `restart=deferred` 了吗（同一次故障只记一条 —— 立即驱动失败一次、下一个可运行点再失败一次
    /// 不该刷两条一样的 error）。
    warned: bool,
}

/// **§8.5 第 4 步能不能现在驱动**（`fiber.restart()`）的判据：本线程上没有任何「fiber 转移正在飞」的
/// 迹象。
///
/// 要躲的是「有一轮 fiber 转移正握着它的 driver（`claimed`）」：那时驱动的 `run_unload` 会停在
/// `wait_for_provision_dependents` → `settle_dependents` 上等依赖方，而依赖方那一轮正被我们自己堵住
/// （同步驱动零进展），于是白 poll 一轮再把清理 future 丢掉。
///
/// cordis-wasm 观察不到内核里**别人**的转移轮次（`cordis-core` 没有这条查询面，也不许改），能确认的
/// 只有两件事：
///
/// - `APPLY_DEPTH == 0`：本 crate 的 `apply` 不在栈上（在，就一定有一轮转移在跑）；
/// - `GUEST_DEPTH == 0`：没有别的实例的 guest 调用在栈上（那可能是从一轮转移里发出来的，例如
///   消费方在它自己的 `start` 里调提供方）。
///
/// 两条都满足 = 我们这条调用栈上没有转移的迹象 → 驱动。
///
/// **判据的适用范围（第 3 轮评审 minor 3 写准）**：它只看得见「本 crate 的 `apply` 在栈上」与「别的实例的
/// guest 调用在栈上」这两种迹象。**任何别的 fiber 的一轮转移在飞、而它既不是本 crate 的 `apply` 也不是
/// 一次 guest 调用时，这条判据看不见** —— 已知三类：
///
/// 1. **原生插件**的 `apply`（在它里面调 wasm 服务）；
/// 2. **原生插件**的 unload（它卸载时调 wasm 服务 / 事件）；
/// 3. **本 crate 自己的卸载期**：`wasm:stop` 的 disposer 与 `run-effect`（那两个入口是 `EntryMode::Teardown`，
///    进出 guest 前后两个深度都是 0，而驱动它们的那一轮卸载正握着 driver）—— 所以 `call()` 对 `Teardown` 的
///    进出一律**不 pump**（见那里的注释）。
///
/// 前两类落到同一条兜底：会被驱动一次、在预算内不收敛，由 [InstanceSlot::schedule_restart] /
/// [drive_or_warn] 记一条 `restart=deferred` 的 error 并挂回延后队列（[pump_pending_restarts] 下次再推），
/// 不会把 fiber 卡死、也不会把 effect 泄漏掉（`run_unload` 是**先**等依赖方、**后**取 effect，停在那一步时
/// 一个 effect 都还没被拿走）。
fn transitions_quiescent() -> bool {
    GUEST_DEPTH.with(Cell::get) == 0 && APPLY_DEPTH.with(Cell::get) == 0
}

/// 把一次 restart 挂进延后队列（同一条 fiber 只留一条：`Fiber::same_fiber`）。
fn defer_restart(entry: PendingRestart) {
    PENDING_RESTARTS.with(|queue| {
        let mut queue = queue.borrow_mut();
        if queue
            .iter()
            .any(|pending| pending.fiber.same_fiber(&entry.fiber))
        {
            return;
        }
        queue.push(entry);
    });
}

/// `apply` 的深度守卫（`Drop` 时 −1，panic 也不会把深度漏成永久 > 0）。
struct ApplyGuard;

impl ApplyGuard {
    fn enter() -> Self {
        APPLY_DEPTH.with(|depth| depth.set(depth.get() + 1));
        Self
    }
}

impl Drop for ApplyGuard {
    fn drop(&mut self) {
        APPLY_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// **§8.5 第 4 步的「下一个可运行点」**：把延后队列里的 restart 往前推一次。
///
/// **调用点只有主线程上的两个**：下一次进 guest（`InstanceSlot::call` 的进出）与手动
/// `WasmHost::advance_epoch()`。`auto_tick = Some` 的 ticker 线程不调它（§2.6 只许跨线程碰 `Engine`，
/// 这里的队列与内核状态都是 `!Send`）。
///
/// 只在 [transitions_quiescent] 时动手（否则什么都不做）；推成功的摘掉，推不动的留在队列里并记一条
/// `restart=deferred` 的 error（不静默丢）。**重入守卫** [PUMPING]：驱动里的 disposer 会再进 guest
/// 调用（那又是一次 `InstanceSlot::call`），那时不该再进这个 pump。
///
/// 调用点（都是「本线程上没有转移在飞」的入口）：下一次进 guest（[InstanceSlot::call] 进 / 出各一次）
/// 与 `WasmHost::advance_epoch`。
pub(crate) fn pump_pending_restarts() {
    if PUMPING.with(Cell::get) || !transitions_quiescent() {
        return;
    }
    PUMPING.with(|flag| flag.set(true));
    let _reset = PumpGuard;
    loop {
        let batch: Vec<PendingRestart> =
            PENDING_RESTARTS.with(|queue| queue.borrow_mut().drain(..).collect());
        if batch.is_empty() {
            return;
        }
        let mut stalled = Vec::new();
        for mut entry in batch {
            if drive_or_warn(&mut entry) {
                continue;
            }
            stalled.push(entry);
        }
        if !stalled.is_empty() {
            PENDING_RESTARTS.with(|queue| queue.borrow_mut().extend(stalled));
            return;
        }
    }
}

/// 推一次 restart：收敛了回 `true`；没收敛回 `false` 并**记一条 `restart=deferred` 的 error**（同一次故障
/// 只记一条，见 [PendingRestart::warned] —— 不静默丢）。
fn drive_or_warn(entry: &mut PendingRestart) -> bool {
    if drive_now(entry.fiber.restart()).is_some() {
        return true;
    }
    if !entry.warned {
        entry.warned = true;
        entry.logger.error(format!(
            "name={} instance={} code={} restart=deferred message=the fault could not be landed now (a fiber transition is in flight elsewhere); the restart is retried at the next runnable point",
            entry.plugin,
            entry.id.get(),
            entry.error.code.as_str()
        ));
    }
    false
}

/// [pump_pending_restarts] 的收尾守卫（panic 也把重入标记清掉）。
struct PumpGuard;

impl Drop for PumpGuard {
    fn drop(&mut self) {
        PUMPING.with(|flag| flag.set(false));
    }
}

/// 进一次 guest 的深度守卫（`Drop` 时 −1，panic 也不会把深度漏成永久 > 0）。
struct GuestCallGuard;

impl GuestCallGuard {
    fn enter() -> Self {
        GUEST_DEPTH.with(|depth| depth.set(depth.get() + 1));
        Self
    }
}

impl Drop for GuestCallGuard {
    fn drop(&mut self) {
        GUEST_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// 一次 [InstanceSlot::call] 的入口身份（决定错误归谁，§8.5）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryMode {
    /// 激活期（`init` / `configure` / `start`）：错误原样回给 `apply`，由内核的失败路径落 `Failed`。
    Activation,
    /// 卸载期（`stop` / `run-effect`）：错误只记日志并继续（§8.8 的清理回调一行），不转故障。
    Teardown,
    /// 运行期入口（服务调用 / 事件回调 / 定时器回调）：trap / 超限走 §8.5 的故障路径。
    Runtime,
}

/// 这条错是不是「故障四类」之一（§5.3 的分类表：`wasm.trap` / `wasm.limit_memory` /
/// `wasm.limit_time` / `wasm.limit_fuel`）——只有它们才把实例落 `Failed`（§8.5）。
///
/// `wasm.stopped`（停用 / 重入 / 已失败过）与 `wasm.interface_missing`（宿主把桥接配错了）不是
/// 故障：前者是「不该再进」，后者是宿主 / 插件契约问题，都不该把一条活着的实例判死。
fn is_fault(code: ErrorCode) -> bool {
    matches!(
        code,
        ErrorCode::WasmTrap
            | ErrorCode::WasmLimitMemory
            | ErrorCode::WasmLimitTime
            | ErrorCode::WasmLimitFuel
    )
}

/// 把一个 future 在当前位置同步推到完成（noop waker；与 [drive_disposer] 同一个套路）。
///
/// 只给「本线程上没有 fiber 转移在飞」的入口用（[transitions_quiescent] 判过的那些）。推不完回
/// `None`：`InertiaDriver` 的 `Drop` 会把那一轮 abort 并重排（fiber 不卡在转移中态）；
/// 调用方**不许静默丢**这个结果 —— 见 [InstanceSlot::schedule_restart] 与 [pump_pending_restarts]。
fn drive_now<F: Future>(future: F) -> Option<F::Output> {
    let waker = Waker::noop();
    let mut task = TaskContext::from_waker(waker);
    let mut future = Box::pin(future);
    for _ in 0..10_000 {
        if let std::task::Poll::Ready(value) = future.as_mut().poll(&mut task) {
            return Some(value);
        }
    }
    None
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
    /// 运行期动态服务调用里 trap / 超限（T6 / §8.8 的「动态调用里提供方 trap」）：实例账本已经
    /// 落 `Failed`，之后再进来的动态调用一律回 `err("… failed earlier …")`（不重复 trap、不级联）。
    Failed,
}

#[derive(Default)]
struct SlotInner {
    store: Option<Store<HostState>>,
    instance: Option<Instance>,
    phase: SlotPhase,
    /// 失败的动态服务调用；`SlotPhase::Failed` 时给下一次调用一条可读的原因。
    failed: Option<CordisError>,
    /// 被要求「现在就跑」但当时正处在 guest 调用里的清理回调（`effects::dispose`）：挂起到这次调用
    /// 返回之后再跑（同一实例不许重入，§1.3.2）。
    pending_run_effects: Vec<u32>,
    /// 同实例重入的宿主事件（W-08 / D-M4-04）：guest 调用期间到的 `on-events::on-event` 不嵌套，排进
    /// 这条 **FIFO** 队列，由最外层 [InstanceSlot::call] 在返回前 drain。
    pending_events: VecDeque<EventPayload>,
}

/// 一个 Wasm 插件实例的槽（`Store` + `Instance`；取用即「进 guest」）。
///
/// 进 guest 一律经 [`InstanceSlot::call`]：它把 `Store` 借出槽（调用期间槽不持 `RefCell`
/// 借用），所以 guest 回调宿主 import 时还能回到槽；借出期间再进一次 guest 拿 `wasm.stopped`。
pub(crate) struct InstanceSlot {
    plugin: String,
    /// 这一实例的日志门面（推迟跑的清理回调失败时报一条；与 adapter 用同一个 label）。
    logger: Logger,
    /// 共享的实例账本（动态服务调用里 trap 时把本实例落 `Failed`，T6）。
    registry: WasmRegistry,
    /// 本实例在账本里的 id。
    id: InstanceId,
    /// 故障位（与 `WasmPlugin` 共享同一个 `Rc`；§8.5 第 1 / 5 条）。
    fault: Rc<RefCell<Option<CordisError>>>,
    /// 这条 fiber 的句柄（§8.5 第 2 条的 `restart()` 落点；激活时由 `Context::fiber()` 拿）。
    ///
    /// 它只在这条 fiber 的 effect 还挂着时活着（`wasm:instance` / `wasm:stop` 的 disposer 持槽），
    /// 所以不新增环：卸载之后 effect 节点被摘掉、槽随之释放（模块文档的「强引用环与解环」那条）。
    fiber: Fiber,
    /// 这实例**登记成功过**几条 guest 清理（§10.2 的「卸载」那行的 `effects=` 字段）。
    ///
    /// 口径：`effects::register` 成功一次 +1（登记被拒的那次不算）—— 每条登记成功的清理**恰好跑一次**
    /// （早注销的在 dispose 时就跑掉了，剩下的卸载时跑），所以到 `wasm:instance` 的 disposer 那一刻，
    /// 这个数就是「清了几条」。
    guest_effects: Cell<u32>,
    /// 收尾阶段正在跑（挂起清理 / 排队事件的 drain）——期间再进来的一次 [InstanceSlot::call] 只跑它自己的
    /// 挂起清理，不重入 drain（队列由最外层那个循环按 FIFO 投完，W-08）。
    draining: Cell<bool>,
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
    fn new(
        plugin: String,
        logger: Logger,
        registry: WasmRegistry,
        id: InstanceId,
        fault: Rc<RefCell<Option<CordisError>>>,
        fiber: Fiber,
    ) -> Self {
        Self {
            plugin,
            logger,
            registry,
            id,
            fault,
            fiber,
            guest_effects: Cell::new(0),
            draining: Cell::new(false),
            inner: RefCell::new(SlotInner::default()),
        }
    }

    /// 记一条 guest 清理登记成功（`ctx.effect(..)` 过了之后才 +1；被拒的那次不算）。
    fn bump_guest_effects(&self) {
        self.guest_effects.set(self.guest_effects.get() + 1);
    }

    /// 这实例登记成功过几条 guest 清理（= 卸载那一刻「清了几条」，含提前注销的）——卸载日志的 `effects=`。
    fn guest_effects(&self) -> u32 {
        self.guest_effects.get()
    }

    /// 把刚实例化好的 `Store` + `Instance` 放进来（激活期，`init` 之前）。
    fn install(&self, store: Store<HostState>, instance: Instance) {
        let mut inner = self.inner.borrow_mut();
        inner.store = Some(store);
        inner.instance = Some(instance);
    }

    /// 丢 `Store`（`wasm:instance` 的 disposer）：句柄表、线性内存、实例全没（§8.4 第 6 步）。
    ///
    /// **顺带解环**（评审 minor 6）：`Store` 的 `HostState` 持 `Rc<AdapterCtx>`，`AdapterCtx` 持
    /// `Context`（→ `FiberCell`），而 effect 的 disposer 闭包持 `Rc<InstanceSlot>`、槽又持 `Store` ——
    /// 丢之前先把 `HostState.adapter` 摘掉、清掉 adapter 里那张 guest 清理表的 `Disposer`，等于断掉
    /// `AdapterCtx → Context` 与闭包 → 槽的边，环就散了。
    fn drop_store(&self) -> bool {
        let mut inner = self.inner.borrow_mut();
        inner.phase = SlotPhase::Stopped;
        inner.pending_run_effects.clear();
        inner.pending_events.clear();
        let dropped = match inner.store.take() {
            Some(mut store) => {
                if let Some(adapter) = store.data_mut().adapter.take() {
                    adapter.disposers.borrow_mut().clear();
                }
                drop(store);
                true
            }
            None => false,
        };
        inner.instance = None;
        // 占位放掉（§6.2 / §10.3 的 `live_count`）：**无条件**放，不看这一槽里有没有取到 `Store` ——
        // 第 3 轮评审 major 的修法。这个 disposer 跑过 = 这条实例的 `Store` 生命期结束了；而 `spawn` 一调
        // 就把 `store_live` 置上了，可**激活期在建 `Store` 之前就失败**的那几条路（`check_unbound_imports` /
        // `build_store` / `linker.instantiate` / `slot.install`）槽里根本没有 `Store` 可取（`dropped == false`），
        // 那时 `take` 不到就会漏放 —— 账本相位又按 T4 契约停 `Failed` 不转 `Disposed`，那条死条目
        // 的 `store_live` 就永远为真（`max_instances` 按 `live_count` 卡上限时白吃一个名额）。
        // 早退失败放的这一下是幂等的，延后失败的实例（账本已 `Failed` 但 `Store` 还在槽里）也不会被
        // 误放 —— 那时这个 disposer 还没跑。
        self.registry.release_store(self.id);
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

    /// 进 guest 的唯一入口：除 `Teardown` 之外 `Stopping` / `Stopped` 一律拒；
    /// `Teardown` 只给清理回调（`run-effect`）与 `stop` 用（§8.4 的清理排在 stop 之后）。
    ///
    /// `mode` 决定**错误归谁**（§8.5）：`Activation` 把错原样回给 `apply`（内核的失败路径）、
    /// `Teardown` 只记日志并继续（§8.8 的清理回调一行）、`Runtime` 的 trap / 超限走故障路径
    /// （[InstanceSlot::raise_fault]：故障位 + 账本 `Failed` + `fiber.restart()`）。`detail` 是故障
    /// 日志里「在哪发生的」那几个字段（`call=greet` / `timer=0` / `event=on-event`）。
    fn call<R>(
        &self,
        mode: EntryMode,
        detail: &str,
        f: impl FnOnce(&mut Store<HostState>, Instance) -> Result<R, CordisError>,
    ) -> Result<R, CordisError> {
        let teardown = mode == EntryMode::Teardown;
        // 下一个可运行点（§8.5 第 4 步）：进 guest 之前先把延后的 restart 推一次（只在确认没有转移在飞时
        // 动手）。`Teardown` 的入口不 pump：那一段调用栈在一轮卸载里（判据看不到那一轮）。
        if mode != EntryMode::Teardown && transitions_quiescent() {
            pump_pending_restarts();
        }
        let (mut store, instance) = {
            let mut inner = self.inner.borrow_mut();
            if !teardown {
                match inner.phase {
                    SlotPhase::Live => {}
                    SlotPhase::Failed => {
                        // 评审 minor 2：`Failed` 单独一档文案（不是含糊的 stopped / busy）。
                        let earlier = inner
                            .failed
                            .as_ref()
                            .map(|error| format!("{}: {}", error.code.as_str(), error.message))
                            .unwrap_or_else(|| "unknown failure".to_owned());
                        return Err(CordisError::new(
                            ErrorCode::WasmStopped,
                            format!(
                                "plugin `{}`: the wasm instance failed earlier ({earlier}); entry into the guest is rejected",
                                self.plugin
                            ),
                        ));
                    }
                    SlotPhase::Stopping | SlotPhase::Stopped => return Err(self.stopped_error()),
                }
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
        let outcome = {
            // 进 guest 的嵌套深度（[transitions_quiescent] 靠它判「能不能现在驱动 restart」）。
            let _depth = GuestCallGuard::enter();
            f(&mut store, instance)
        };
        // 账本统计（§6.2 的 `calls` / `fuel_used` / `memory_bytes`）：**真进过 guest 才记**
        // （见 [InstanceSlot::record_call]）。
        self.record_call(&store);
        // §8.5 的第 1–3 步（故障位 + 槽 `Failed` + 账本 + 日志）**当场**做，排在收尾（挂起清理 / 排队事件）
        // 之前：那一刻槽已经是 `Failed`，同一实例的后续入口一律 `wasm.stopped`（不再进那口已经毒化的
        // `Store`、不重复 trap）。第 4 步（`fiber.restart()`）在收尾之后再做 —— 它会 unload 这个实例。
        let fault = match (&outcome, mode) {
            (Err(error), EntryMode::Runtime) if is_fault(error.code) => Some(error),
            _ => None,
        };
        let faulted = match fault {
            Some(error) => self.raise_fault(detail, error),
            None => false,
        };
        // 调用期间槽可能被 `wasm:instance` 丢掉（那时 `instance` 已经是 None）：不再放回。
        let pending = {
            let mut inner = self.inner.borrow_mut();
            if inner.store.is_none() && inner.instance.is_some() {
                inner.store = Some(store);
            }
            std::mem::take(&mut inner.pending_run_effects)
        };
        // 这次调用期间被要求「立刻跑」的清理回调（`effects::dispose` 走的那条路）：现在跑（逆序 ——
        // 几次 dispose 的先后按挂起序反过来，与内核 LIFO 同向）。失败只记一条错，不打断后面的。
        //
        // 收尾阶段（`draining` 为真）里再进来的调用只跑自己的挂起清理、不重入事件 drain：排队事件由
        // 最外层那个循环按 FIFO 投完（W-08）。
        let outer = !self.draining.replace(true);
        for handle in pending.into_iter().rev() {
            if let Err(error) = self.call_run_effect(handle) {
                self.logger.error(format!(
                    "name={} handle={handle} code={} message={}",
                    self.plugin,
                    error.code.as_str(),
                    error.message
                ));
            }
        }
        if outer {
            self.draining.set(false);
            // 这次调用期间排进来的同实例重入事件（W-08）：**最外层桥接返回前**按 FIFO 投完（D-M4-04）。
            self.drain_pending_events();
        }
        // 第 4 步：把故障落到 fiber（`restart()`）。只有第一次故障做一次；激活期的错原样回给 `apply`
        // （内核的失败路径），卸载期的错只记日志（§8.8 的清理回调一行）。
        let mut attempted = false;
        if faulted {
            if let Some(error) = fault {
                attempted = self.schedule_restart(error);
            }
        }
        // 离开这次 guest 调用 = 一个可运行点（嵌套在别处 guest 调用栈上的故障到这里就落地了：
        // 例如宿主 → guest A → A 的 `events-in::emit` → guest B 的 `on-event` trap）。
        // **本次已经对这条故障尝试过驱动就跳过**（minor 2：不然同一次故障被驱动两遍）；`Teardown` 的进出
        // 也不 pump —— 那一段调用栈本身就在一轮卸载里（判据看不到那一轮，见 [transitions_quiescent]）。
        if !attempted && mode != EntryMode::Teardown && transitions_quiescent() {
            pump_pending_restarts();
        }
        outcome
    }

    /// §8.5 的故障路径（运行期 trap / 超限）—— 第 1–3 步**当场**做，第 4 步交给 [schedule_restart]：
    ///
    /// 1. **故障位**：把这条错钉进与 `WasmPlugin` 共享的那一格（**只有第一次**生效：重复调用是
    ///    no-op，也不重复记日志 / 不重复 restart）——粘到**换一个 `WasmPlugin` 实例**为止
    ///    （`WasmPluginFactory::spawn` 每次都 `WasmPlugin::new` 建一个新的，所以 `restart` /
    ///    `update` 重跑 `apply` 还是同一条错，要清得重新解析 / 重新 spawn）；
    /// 2. **槽**：`SlotPhase::Failed` —— 这个实例之后的运行期入口一律 `wasm.stopped`（不再进那口
    ///    已经毒化的 `Store`、也不再重复 trap、不再涨 `traps`）；
    /// 3. **账本 + 日志**：`registry.fail`（`Active → Failed` + `error`）与 §10.2 的故障一行
    ///    （`name` / `instance` / `code` / `detail` / `message`）。
    ///
    /// 返回值是「是不是第一次故障」（后面的第 4 步只做一次）。**只调这一个入口**：四条运行期入口
    /// （类型化服务调用 / 动态服务调用 / `on-event` / `on-timer`）都经 [InstanceSlot::call] 到这里。
    fn raise_fault(&self, detail: &str, error: &CordisError) -> bool {
        let first = {
            let mut fault = self.fault.borrow_mut();
            if fault.is_some() {
                false
            } else {
                *fault = Some(error.clone());
                true
            }
        };
        // 槽置 Failed 每次都做（幂等）：哪怕故障位早就钉上了，这个槽也不该再放任何入口进来。
        {
            let mut inner = self.inner.borrow_mut();
            if inner.phase == SlotPhase::Live {
                inner.phase = SlotPhase::Failed;
                inner.failed = Some(error.clone());
            }
        }
        if !first {
            return false;
        }
        self.registry.fail(self.id, error.clone());
        self.logger.error(format!(
            "name={} instance={} code={} {detail} message={}",
            self.plugin,
            self.id.get(),
            error.code.as_str(),
            error.message
        ));
        true
    }

    /// §8.5 第 4 步：把 `fiber.restart()` 推到完成（`apply` 一进来返回故障位里那条错 →
    /// `fiber.error()` 正是这条错）。**不加内核 API、不改内核失败语义**。
    ///
    /// **先问 [transitions_quiescent]**：能确认本线程上没有 fiber 转移在飞就当场驱动；确认不了（另一次
    /// guest 调用或一轮本 crate 的 `apply` 在栈上）就挂进延后队列，等下一个可运行点
    /// （[pump_pending_restarts]）。**驱动没在预算内收敛时也不静默丢**：记一条 `restart=deferred` 的
    /// error，并把这次 restart 挂回延后队列（典型是原生插件的 `apply` 里调 wasm 服务 —— 那一轮
    /// 转移在 cordis-wasm 里观察不到）。口径记在 `docs/test-baseline.md` §4.16.1 第 2 条。
    /// 返回值：**本次是不是已经尝试驱动过**（`true` = 驱动过，不论成败）—— `call()` 的收尾靠它跳过
    /// 紧接着的那次 `pump_pending_restarts`，免得同一次故障被驱动两遍（第 3 轮评审 minor 2：以前
    /// `schedule_restart` 先白 poll 一次、收尾的 pump 又把刚挂回去的再 poll 一次，各 abort 一轮、
    /// 各一条 core warn，而 `restart=deferred` 因为 `warned` 只记一条所以看不出来）。
    fn schedule_restart(&self, error: &CordisError) -> bool {
        let mut pending = PendingRestart {
            fiber: self.fiber.clone(),
            plugin: self.plugin.clone(),
            id: self.id,
            error: error.clone(),
            logger: self.logger.clone(),
            warned: false,
        };
        if !transitions_quiescent() {
            // 观察得到「现在不该驱动」：挂进延后队列，由下一个可运行点推（不在这里白 poll）。
            defer_restart(pending);
            return false;
        }
        if !drive_or_warn(&mut pending) {
            // 没收敛（典型：调用方是原生插件的 `apply` —— 那一轮转移我们观察不到）：已经记了一条
            // `restart=deferred` 的 error，挂回延后队列等下一个可运行点。
            defer_restart(pending);
        }
        true
    }

    /// 记一次进 guest 的统计（§6.2：`calls` / `fuel_used` / `memory_bytes`）—— **只记真进过 guest 的**。
    ///
    /// `fuel_used` = 这一次烧掉的燃料（进 guest 前 `reset_budgets` 把燃料设回限额，所以是
    /// `fuel - 剩余`）；`memory_bytes` = limiter 记的最近一次放行的 `desired`（口径见
    /// [HostLimits::memory_bytes]）。
    ///
    /// **`fuel_used == 0` 就是没进过 guest**（评审 minor 1）：`reset_budgets` 刚把燃料设回限额，
    /// 一次真进去的调用至少烧掉入口那几条指令的燃料；反过来说，缺导出（`typed_export` 失败）、
    /// `Store` 已被置毒（`cannot enter component instance`）、`reset_budgets` 自己失败这几种
    /// 都没进 guest —— 那不算一次调用，也**不覆写** `fuel_used` / `memory_bytes`（卸载期那次
    /// 进不去的 `stop` 因此不会把上一次真调用的读数冲成 0）。
    fn record_call(&self, store: &Store<HostState>) {
        let limits = store.data().limits;
        let remaining = store.get_fuel().unwrap_or(limits.fuel);
        let fuel_used = limits.fuel.saturating_sub(remaining);
        if fuel_used == 0 {
            return;
        }
        let memory_bytes = store.data().limiter.memory_bytes() as u64;
        self.registry.record_call(self.id, fuel_used, memory_bytes);
    }

    /// 把一条宿主事件投进 guest（`on-events::on-event`，§8.3 / W-06）：事件 hook 落到这里。
    ///
    /// **同实例重入不嵌套**（W-08 / D-M4-04）：此刻正有一次 guest 调用（`Store` 已借出、实例还在）时，
    /// 这次投递排进 `pending_events` 的 **FIFO** 队列并当场返回 `Ok`（投递被受理了），由最外层
    /// [InstanceSlot::call] 在放回 `Store` 之后 drain（见 [InstanceSlot::drain_pending_events]）。
    /// 实例已经没了（`wasm:instance` 跑过）回 `wasm.stopped`（hook 只在实例活着时挂着，这条路是兜底）。
    fn deliver_event(&self, payload: EventPayload) -> Result<(), CordisError> {
        {
            let mut inner = self.inner.borrow_mut();
            match (inner.store.is_some(), inner.instance.is_some()) {
                // Store 借出但实例还在 = 正在 guest 调用里 → 排队，等外层返回（不嵌套）。
                (false, true) => {
                    if inner.pending_events.len() >= MAX_EVENT_DRAIN {
                        // 队列到上限（major 2）：这条丢弃 + 记一条 error，不再排（上限口径见 MAX_EVENT_DRAIN）。
                        let logger = self.logger.clone();
                        let plugin = self.plugin.clone();
                        let variant = payload.variant();
                        drop(inner);
                        logger.error(format!(
                            "name={plugin} event=on-event queue_limit={MAX_EVENT_DRAIN} message=queued event `{variant}` dropped: the pending event queue is full (a guest that triggers its own events does not terminate; T8 finalized: the limit stays MAX_EVENT_DRAIN and no error code is added, one error line only)"
                        ));
                        return Ok(());
                    }
                    inner.pending_events.push_back(payload);
                    return Ok(());
                }
                // 实例已经没了（`wasm:instance` 跑过）：没得投了。
                (_, false) => return Err(self.stopped_error()),
                (true, true) => {}
            }
        }
        self.call_event(payload)
    }

    /// 调 guest 的 `on-events::on-event(payload)`（宿主事件 → guest，W-06）。
    ///
    /// 正常期入口（`teardown = false`）：停用之后回 `wasm.stopped`——对事件 hook 来说那只是「这条已经
    /// 不该投了」（hook 在 `wasm:stop` 之后按 LIFO 摘掉），[InstanceSlot::drain_pending_events] 与适配器
    /// 的 hook 都把 `wasm.stopped` 当静默丢弃，不当错误。
    ///
    /// guest 回调 trap：错误原样回给派发方（`ctx.emit` 聚合成 `EmitError`；从 guest 的
    /// `events-in::emit` 进来时那个错误被聚成字符串回给 guest），**并且**（T8 起）走 §8.5 的故障
    /// 路径：`call_event` 是 `EntryMode::Runtime` 入口，[InstanceSlot::call] 拿到故障四类的错之后调
    /// [InstanceSlot::raise_fault]（故障位 + 账本 `Failed` + `fiber.restart()` → fiber `Failed`）。
    /// 发生在一层嵌套的 guest 调用栈上时只记故障位与账本，restart 由下一个可运行点兑现（口径见
    /// [InstanceSlot::raise_fault] 与 `docs/test-baseline.md` §4.16）。
    fn call_event(&self, payload: EventPayload) -> Result<(), CordisError> {
        self.call(EntryMode::Runtime, "event=on-event", |store, instance| {
            reset_budgets(store)?;
            let func = typed_export::<(EventPayload,), ()>(
                store,
                instance,
                &self.plugin,
                ON_EVENTS_INTERFACE,
                "on-event",
            )?;
            func.call(&mut *store, (payload,))
                .map_err(|error| self.trap_error(store, "on-event", &error))
        })
    }

    /// 把排队的同实例重入事件按 **FIFO** 投完（W-08 / D-M4-04）：在**最外层** [InstanceSlot::call] 放回
    /// `Store` 之后调，所以「最外层桥接返回前」它们都已经跑完。
    ///
    /// 进来时 `draining` 已由调用方置真（每条投递都是一次 guest 调用，收尾不会再重入这条循环）；
    /// 一条投递期间新排进来的事件也在同一个循环里接着按 FIFO 投（顺序 = 事件到达顺序）。
    /// 失败只记一条错、不打断后面的（与清理回调的「记错并继续」同口径）：`wasm.stopped` 静默丢——
    /// 队列里剩下的投递已经是给一个停掉的实例的。
    ///
    /// **上限（major 2）**：这一次 drain 最多投 [`MAX_EVENT_DRAIN`] 条排队事件（队列里直接投的那一条不算）；
    /// 投满之后队列里还有剩余的，整批丢弃 + 记一条 `drain_limit=… dropped=…` 的 error + 停止 drain。
    /// 为什么：guest 在 `on-event` 里发一个会回流的事件（自触发环）时，`call_event` 每次都 `reset_budgets`
    /// 重设 fuel、limiter 也不抓，**环不终止**；方案没定这条的判定码，本卡只把它变成有限的（不新增错误码），
    /// 上限与错误码口径由 T8 定案（`MAX_EVENT_DRAIN = 64` 保持、不新增错误码，见 [`MAX_EVENT_DRAIN`]）。
    fn drain_pending_events(&self) {
        self.draining.set(true);
        let mut delivered = 0usize;
        loop {
            if delivered >= MAX_EVENT_DRAIN {
                // 投满了：队列里还排着的整批丢弃（不新增错误码，只记一条 error），停止 drain。
                let remaining = {
                    let mut inner = self.inner.borrow_mut();
                    let remaining = inner.pending_events.len();
                    inner.pending_events.clear();
                    remaining
                };
                if remaining > 0 {
                    self.logger.error(format!(
                        "name={} event=on-event drain_limit={MAX_EVENT_DRAIN} dropped={remaining} message=the event drain limit is reached; the remaining queued events are dropped (a guest that triggers its own events does not terminate; T8 finalized: the limit stays MAX_EVENT_DRAIN and no error code is added, one error line only)",
                        self.plugin
                    ));
                }
                break;
            }
            let next = {
                let mut inner = self.inner.borrow_mut();
                inner.pending_events.pop_front()
            };
            let Some(payload) = next else { break };
            delivered += 1;
            if let Err(error) = self.call_event(payload) {
                if error.code == ErrorCode::WasmStopped {
                    continue;
                }
                self.logger.error(format!(
                    "name={} event=on-event code={} message={}",
                    self.plugin,
                    error.code.as_str(),
                    error.message
                ));
            }
        }
        self.draining.set(false);
    }

    /// 回调 guest 的清理回调；**若此刻正在一次 guest 调用里**（`Store` 已借出，同一实例不许重入），
    /// 挂起到那次调用返回之后再跑（[InstanceSlot::call] 的收尾会 drain）。返回 `Ok` 表示「受理了」。
    fn run_effect_or_defer(&self, handle: u32) -> Result<(), CordisError> {
        let deferred = {
            let mut inner = self.inner.borrow_mut();
            match (inner.store.is_some(), inner.instance.is_some()) {
                // Store 借出但实例还在 = 正在 guest 调用里 → 挂起，等外层返回。
                (false, true) => {
                    inner.pending_run_effects.push(handle);
                    true
                }
                // 实例已经没了（`wasm:instance` 跑过）：没得跑了。
                (_, false) => return Err(self.stopped_error()),
                (true, true) => false,
            }
        };
        if deferred {
            return Ok(());
        }
        self.call_run_effect(handle)
    }

    fn call_init(&self) -> Result<(), CordisError> {
        self.call(EntryMode::Activation, "init", |store, instance| {
            reset_budgets(store)?;
            let func =
                typed_export::<(), ()>(store, instance, &self.plugin, LIFECYCLE_INTERFACE, "init")?;
            func.call(&mut *store, ())
                .map_err(|error| self.trap_error(store, "init", &error))
        })
    }

    fn call_configure(&self, config_json: &str) -> Result<(), CordisError> {
        self.call(EntryMode::Activation, "configure", |store, instance| {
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
        self.call(EntryMode::Activation, "start", |store, instance| {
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
        self.call(EntryMode::Teardown, "stop", |store, instance| {
            reset_budgets(store)?;
            let func =
                typed_export::<(), ()>(store, instance, &self.plugin, LIFECYCLE_INTERFACE, "stop")?;
            func.call(&mut *store, ())
                .map_err(|error| self.trap_error(store, "stop", &error))
        })
    }

    /// 类型化服务代理 ——`进 guest`调提供方 export 的一个函数（§8.2 类型化路径）。
    ///
    /// `interface` / `func` 是组件 export 的全名与函数名；参数与返回值走 wasmtime 的 typed 绑定
    /// （`typed_export` 会核对类型，不符拿 `wasm.interface_missing`）。正常期入口（`teardown = false`）：
    /// 提供方 stop 之后拿 `wasm.stopped`。
    pub(crate) fn call_export<Params, Results>(
        &self,
        interface: &str,
        func: &str,
        params: Params,
    ) -> Result<Results, CordisError>
    where
        Params: ComponentNamedList + Lower + 'static,
        Results: ComponentNamedList + Lift + 'static,
    {
        let detail = format!("call={func}");
        self.call(EntryMode::Runtime, &detail, |store, instance| {
            reset_budgets(store)?;
            let typed =
                typed_export::<Params, Results>(store, instance, &self.plugin, interface, func)?;
            typed
                .call(&mut *store, params)
                .map_err(|error| self.trap_error(store, func, &error))
        })
    }

    /// 动态服务调用 —— 进 guest 调提供方 export 的一个函数（§8.2 第二条路径 / T6）。
    ///
    /// 与 [`InstanceSlot::call_export`] 的差别：参数与返回值走 `Val`（`Func::call(&[Val])` 的
    /// untyped 面），并且**先看槽的状态**给出三档可读返回（全是 `Err(String)` 给消费方那次调用的
    /// `err`，不级联）：
    ///
    /// - `SlotPhase::Live` 但 `Store` 已借出（实例还在）= 正在别的调用里 → **重入**（A→B→A，W-17）：
    ///   `wasm.stopped` + 消息写 `reentrant`（含提供方插件名与接口 / 函数）；
    /// - 实例已经失败过（`SlotPhase::Failed`，之前一次运行期入口 trap 过）→ `unavailable (failed earlier)`；
    ///   已经停 / 正在停 / 已丢 `Store` → `unavailable`；
    /// - 正常进入后 **trap / 超限**（`wasm.trap` / `wasm.limit_*`）→ 错误回出去，由 [InstanceSlot::call]
    ///   的 `EntryMode::Runtime` 那条路走 §8.5 的故障路径（槽与账本落 `Failed` + 故障位 + 一条 §10.2 的
    ///   故障日志 + 第 4 步的 restart）；之后的调用走上一档（不再重复 trap）。
    ///
    /// **调用前沿用 `reset_budgets`**（§8.2 第 4 步：provider 这一次也记一次预算）。
    pub(crate) fn call_dynamic(
        &self,
        interface: &str,
        func: &str,
        params: &[Val],
    ) -> Result<Vec<Val>, CordisError> {
        {
            let inner = self.inner.borrow();
            match inner.phase {
                SlotPhase::Live => {
                    if inner.store.is_none() && inner.instance.is_some() {
                        return Err(self.reentrant_error(interface, func));
                    }
                    if inner.store.is_none() {
                        return Err(self.unavailable_dynamic_error(
                            interface,
                            func,
                            "the provider instance is gone",
                        ));
                    }
                }
                SlotPhase::Failed => {
                    let earlier = inner
                        .failed
                        .as_ref()
                        .map(|error| format!("{}: {}", error.code.as_str(), error.message))
                        .unwrap_or_else(|| "unknown failure".to_owned());
                    return Err(self.unavailable_dynamic_error(
                        interface,
                        func,
                        &format!("the provider instance failed earlier ({earlier})"),
                    ));
                }
                SlotPhase::Stopping | SlotPhase::Stopped => {
                    return Err(self.unavailable_dynamic_error(
                        interface,
                        func,
                        "the provider instance is stopping or stopped",
                    ));
                }
            }
        }
        // 评审 minor 1：宿主传错 `Val` 形状在 `WasmService::call` 里**进 guest 之前**就按提供方
        // export 的签名校掉（不调 `Func::call`、不投毒 Store、不落 `Failed`）。所以走到这里的
        // `function.call` 出错就是提供方实例自己的故障（真 trap、wasmtime 的进 guest 失败、limiter 拒绝
        // 等）——一律落 `Failed` + `traps += 1`（wasmtime 也会把这个 `Store` 置毒，不能再进 guest）。
        let detail = format!("call={func}");
        self.call(EntryMode::Runtime, &detail, |store, instance| {
            reset_budgets(store)?;
            let function = export_func(store, instance, &self.plugin, interface, func)?;
            let result_count = function.ty(&*store).results().len();
            let mut results = vec![Val::Bool(false); result_count];
            if let Err(error) = function.call(&mut *store, params, &mut results) {
                // 提供方 trap / 超限：错误回出去由 [InstanceSlot::call] 的 `EntryMode::Runtime` 那条路走
                // §8.5 的故障路径（槽与账本落 `Failed` + 故障位 + 第 4 步的 restart 都在
                // [InstanceSlot::raise_fault] / [InstanceSlot::schedule_restart] 里，四条运行期入口同一条）。
                return Err(self.trap_error(store, func, &error));
            }
            Ok(results)
        })
    }

    /// 重入（A→B→A）：提供方 `Store` 还借在外层调用里（W-17 的边界，返回 `err`、不级联）。
    fn reentrant_error(&self, interface: &str, func: &str) -> CordisError {
        CordisError::new(
            ErrorCode::WasmStopped,
            format!(
                "plugin `{}`: dynamic service `{interface}` / `{func}` is reentrant (the provider instance is busy with another call); synchronous A→B→A callback chains are not supported",
                self.plugin
            ),
        )
    }

    /// 动态调用里提供方不在 / 已停 / 已失败：一条可读的 `err`（消息含提供方插件名与接口 / 函数）。
    fn unavailable_dynamic_error(&self, interface: &str, func: &str, reason: &str) -> CordisError {
        CordisError::new(
            ErrorCode::WasmStopped,
            format!(
                "plugin `{}`: dynamic service `{interface}` / `{func}` is unavailable ({reason})",
                self.plugin
            ),
        )
    }

    /// 宿主定时器到点 → 调 guest 的 `callbacks::on-timer(handle)`（W-13）。
    ///
    /// `handle` 是本实例内 `after` / `every` 的调用序号（宿主与 SDK 各记一份、按同一调用序对齐）。
    fn call_timer(&self, handle: u32) -> Result<(), CordisError> {
        let detail = format!("timer={handle}");
        self.call(EntryMode::Runtime, &detail, |store, instance| {
            reset_budgets(store)?;
            let func = typed_export::<(u32,), ()>(
                store,
                instance,
                &self.plugin,
                CALLBACKS_INTERFACE,
                "on-timer",
            )?;
            func.call(&mut *store, (handle,))
                .map_err(|error| self.trap_error(store, "on-timer", &error))
        })
    }

    /// 宿主回调 guest 的清理回调（`callbacks::run-effect`）：卸载期也放行（§8.4 第 5 步）。
    fn call_run_effect(&self, handle: u32) -> Result<(), CordisError> {
        let detail = format!("handle={handle}");
        self.call(EntryMode::Teardown, &detail, |store, instance| {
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

    /// 陷阱 / 超限分类（§5.3）：先看 limiter 拒绝标记，再看 trap code，并记一次账本的 `traps`
    /// （§6.2 的「陷阱次数」；每一次 guest 陷阱 / limiter 拒绝都算一次，含激活期与卸载期）。
    fn trap_error(
        &self,
        store: &Store<HostState>,
        entry: &str,
        error: &wasmtime::Error,
    ) -> CordisError {
        self.registry.record_trap(self.id);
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

/// 取一个组件导出函数（`interface` -> `func`）的 **untyped** 视图（动态桥用：`Func::call(&[Val])`）。
///
/// 与 [`typed_export`] 的区别只是不钉 Rust 类型（动态接口的签名由激活期的结构比对保证一致）；缺导出
/// 仍归 `wasm.interface_missing`。类型是否对得上由后面 `Func::call` 的 `Val` 校验兜底（对不上是
/// 宿主侧绑定缺陷，落一个 wasmtime 错误 → 这次动态调用被桥接层接住变成 `err`）。
fn export_func(
    store: &mut Store<HostState>,
    instance: Instance,
    plugin: &str,
    interface: &str,
    func: &str,
) -> Result<Func, CordisError> {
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
    instance
        .get_func(&mut *store, index)
        .ok_or_else(|| missing("not a function"))
}

/// 适配器与内核之间的桥：宿主 import（`logs` / `timers` / `effects`）、服务代理与每条清理的
/// disposer 都经它。
pub(crate) struct AdapterCtx {
    ctx: Context,
    logger: Logger,
    slot: Weak<InstanceSlot>,
    plugin: String,
    /// 宿主契约（定时器端口与宿主绑定表）。
    contract: Rc<Contract>,
    /// 交给 guest 的句柄 → 内核那条 effect 的 `Disposer`（供 `effects::dispose` 提前注销）。
    disposers: RefCell<BTreeMap<u32, Disposer>>,
    next_handle: Cell<u32>,
    /// 本实例绑到的类型化服务代理（接口全名 → 内核里取出的值；`Linker` 的 `func_wrap` 闭包按名字取）。
    services: RefCell<BTreeMap<&'static str, Rc<dyn Any>>>,
    /// 本实例绑到的动态服务句柄（接口全名 → [`WasmService`]；`func_new` 闭包按接口全名取，T6）。
    dynamic_services: RefCell<BTreeMap<String, Rc<WasmService>>>,
    /// 本实例的定时器：句柄（调用序号）→ `TimerPort` 的 job id。
    timers: RefCell<BTreeMap<u32, u64>>,
    /// 下一个定时器句柄（`after` / `every` 的调用序号，从 0 起；与 SDK 的回调表下标同序）。
    next_timer: Cell<u32>,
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
    fn new(
        ctx: Context,
        logger: Logger,
        slot: Weak<InstanceSlot>,
        plugin: String,
        contract: Rc<Contract>,
    ) -> Self {
        Self {
            ctx,
            logger,
            slot,
            plugin,
            contract,
            disposers: RefCell::new(BTreeMap::new()),
            next_handle: Cell::new(0),
            services: RefCell::new(BTreeMap::new()),
            dynamic_services: RefCell::new(BTreeMap::new()),
            timers: RefCell::new(BTreeMap::new()),
            next_timer: Cell::new(0),
        }
    }

    /// 把消费方（本实例）绑到的类型化代理记进表里（`Linker` 的 `func_wrap` 闭包按接口全名取）。
    fn bind_service(&self, name: &'static str, value: Rc<dyn Any>) {
        self.services.borrow_mut().insert(name, value);
    }

    /// 本实例按接口全名绑到的服务（`HostState::service` 的落点）。
    pub(crate) fn service(&self, name: &str) -> Option<Rc<dyn Any>> {
        self.services.borrow().get(name).cloned()
    }

    /// 把消费方绑到的动态服务句柄记进表里（`func_new` 闭包按接口全名取；T6）。
    fn bind_dynamic_service(&self, name: String, service: Rc<WasmService>) {
        self.dynamic_services.borrow_mut().insert(name, service);
    }

    /// 本实例按接口全名绑到的动态服务句柄（`HostState::dynamic_service` 的落点）。
    pub(crate) fn dynamic_service(&self, name: &str) -> Option<Rc<WasmService>> {
        self.dynamic_services.borrow().get(name).cloned()
    }

    /// `timers::after` / `timers::every`：经 `TimerPort` 排一次，返回本实例的定时器句柄
    /// （= `after` / `every` 的调用序号，也是传给 guest `callbacks::on-timer` 的那个数）。
    ///
    /// **句柄计数器只在端口排期成功之后 +1（评审 minor 4）**：`TimerPort::after` / `every` 失败时
    /// 不消耗句柄、也不写 `timers` 表（不留「宿主没有 job」的半条记录）。注意 guest SDK 是先写
    /// 回调表、再调宿主 import 的，所以端口失败那次 guest 侧已经占了一个号 —— 但那次调用会以
    /// wasmtime 错误回到 guest（trap、实例落 `Failed`），不会带着错位的计数器继续跑。
    fn schedule_timer(self: &Rc<Self>, periodic: bool, delay_ms: u64) -> Result<u32, CordisError> {
        let port = self.contract.timer_port().ok_or_else(|| {
            CordisError::new(
                ErrorCode::WasmInterfaceMissing,
                format!(
                    "plugin `{}`: the host contract has no `TimerPort` to bind `cordis:plugin/timers@0.1.0`",
                    self.plugin
                ),
            )
        })?;
        let handle = self.next_timer.get();
        let adapter = Rc::downgrade(self);
        let fire: Rc<dyn Fn()> = Rc::new(move || fire_timer(&adapter, handle));
        let job = if periodic {
            port.every(&self.ctx, delay_ms, fire)?
        } else {
            port.after(&self.ctx, delay_ms, fire)?
        };
        self.next_timer.set(handle + 1);
        self.timers.borrow_mut().insert(handle, job);
        Ok(handle)
    }

    /// `timers::cancel` 与 `scheduled` 的 dtor：取消那条调度（幂等：不在表里就是 no-op）。
    fn cancel_timer(&self, handle: u32) {
        let removed = self.timers.borrow_mut().remove(&handle);
        if let Some(job) = removed {
            if let Some(port) = self.contract.timer_port() {
                port.cancel(job);
            }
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
        let cleanup_slot = Rc::clone(&slot);
        let disposer = self.ctx.effect(label, move |_scope| {
            Ok(Disposer::from_fn(move || {
                // 清理回调里 guest 可能 trap（§8.8：记错并继续清理，不中断其余 disposer）。
                // 正在 guest 调用里（`effects::dispose` 走的那条）→ 挂起等这次调用返回再跑。
                if let Err(error) = cleanup_slot.run_effect_or_defer(handle) {
                    logger.error(format!(
                        "name={plugin} handle={handle} cleanup={cleanup_label} code={} message={}",
                        error.code.as_str(),
                        error.message
                    ));
                }
            }))
        })?;
        // 计数放在 `ctx.effect(..)` **成功之后**：被拒的那次（`lifecycle.inactive_effect` 等）没登记、
        // 也没有可跑的清理，不该算进 §10.2 的 `effects=`。
        slot.bump_guest_effects();
        self.next_handle.set(handle + 1);
        self.disposers.borrow_mut().insert(handle, disposer);
        Ok(handle)
    }

    /// `effects::dispose(handle)`：提前注销（幂等：没这条 / 已注销 / 已跑过都无副作用）。
    ///
    /// 把那条内核 effect 的 disposer **推到完成**（[drive_disposer]）：effect 从内核的 effect 树上摘掉，
    /// 它的清理（= 回调 guest 的 `run-effect`）真的跑一次 —— 不是把 future 一丢就完事（那样 effect
    /// 还挂着、guest 的清理闭包永远不会跑，卸载时还多一条「没有注册清理」的 warn）。若这次调用发生在
    /// 一次 guest 调用里（`Store` 已借出），`run-effect` 会被挂起、等那次调用返回后跑（见
    /// [InstanceSlot::run_effect_or_defer]）。
    fn dispose_effect(&self, handle: u32) {
        // **先把 `RefMut` 丢干净再推 disposer**：edition 2021 里 `if let Some(…) = self.disposers
        // .borrow_mut().remove(…)` 的临时量会活到整个块结束，于是 `drive_disposer` 期间这张表还被
        // 借着 —— 清理回调要是回到 `dispose_effect` / `register_effect`（现在挂起、以后可能有非挂起
        // 路径），就是一次 `RefCell already borrowed` panic。所以分两步：取出来，再推。
        let removed = self.disposers.borrow_mut().remove(&handle);
        if let Some(disposer) = removed {
            drive_disposer(&disposer);
        }
    }
}

/// `scheduled` resource 的宿主标记类型（`ResourceType::host::<TimerJob>()`）：rep 是本实例的定时器句柄。
#[derive(Debug)]
struct TimerJob;

/// 宿主定时器到点：调 guest 的 `callbacks::on-timer(handle)`。
///
/// **故障口径（评审 major 1 + T8 的 §8.5）**：
///
/// - 实例已经不在了 / 已经停了（`wasm.stopped`）—— 包括**槽已置 `Failed`**（运行期故障之后
///   这个实例不再收任何入口）—— 不记日志，但**照样摘表 + 取消调度**（见下一条）；
/// - **别的错（`wasm.trap` / `wasm.limit_*`）= 实例已经故障**：`call_timer` 走的是 `Runtime` 入口，
///   所以 `InstanceSlot::call` 已经把它交给 [InstanceSlot::raise_fault]（故障位 + 账本 `Failed` +
///   一条故障日志 + `fiber.restart()`），这里只补两件：**把该 handle 从本实例的定时器表摘掉、
///   取消 `TimerPort` 上那条调度**（[AdapterCtx::cancel_timer]，幂等）—— 不再每个周期往一个已经
///   故障的实例里再打进去（guest SDK 侧同一次 trap 也会把那句柄的回调条目摘掉，不再放回）；
/// - 不是故障四类（例如组件没 export `on-timer` → `wasm.interface_missing`）在这里记一条 error；
///   消费方拿到的是 `Err(String)`，不级联（§8.5 的动态路径隔离）。
fn fire_timer(adapter: &Weak<AdapterCtx>, handle: u32) {
    let Some(adapter) = adapter.upgrade() else {
        return;
    };
    let Some(slot) = adapter.slot.upgrade() else {
        return;
    };
    let Err(error) = slot.call_timer(handle) else {
        return;
    };
    // **任何错都把这个 handle 摘表 + 取消调度**（评审 major 1 ③）：不只是故障四类 ——
    // `wasm.stopped`（实例已经失败 / 正在停 / Store 已丢）也一样：实例进不去了，再让 `every` 每个
    // 周期往它身上打一枪就是空转（槽置 `Failed` 之后每次回调都会走这条 `wasm.stopped` 分支）。
    // 取消是幂等的：卸载时那条 effect 的 disposer 再来一次也没关系（从定时器自己的回调里取消也安全）。
    if error.code != ErrorCode::WasmStopped && !is_fault(error.code) {
        // 不是故障四类、也不是「进不去」（例如组件没 export `on-timer` → `wasm.interface_missing`）：
        // 只记一条。故障四类由 [InstanceSlot::raise_fault] 记（§10.2 的故障一行，`timer=<handle>` 字段
        // 就在这里）；`wasm.stopped` 是「这个实例已经不收了」，静默丢。
        adapter.logger.error(format!(
            "name={} timer={handle} code={} message={}",
            adapter.plugin,
            error.code.as_str(),
            error.message
        ));
    }
    adapter.cancel_timer(handle);
}
/// 绑宿主 import（§5.6）：`logs` 四级走内核 `Logger`；`timers` 的 after / every / cancel 走注入的
/// `TimerPort`（`scheduled` 是宿主 resource）；`effects` 的 register / dispose 走 adapter；
/// `events-in` 的 emit 走事件桥（§8.3 / T7：按变体分支查事件表 → `ctx.emit(..., Unfiltered)`，
/// 结果与错误都经 `result<_, string>` 回给 guest）。
///
/// 接口名取自 [BOUND_HOST_INTERFACES]（与 [check_unbound_imports] 同一份事实源）；解构写死成四个，
/// 所以加绑定时这里会编译不过 —— 那是提醒你把预检与绑定一起改。
fn bind_host_imports(linker: &mut Linker<HostState>) -> Result<(), CordisError> {
    let setup_error = |what: &str, error: wasmtime::Error| {
        CordisError::new(
            ErrorCode::Internal,
            format!("cordis-wasm: cannot bind host import `{what}`: {error}"),
        )
    };

    let [logs_name, timers_name, effects_name, events_name] = bound_host_interfaces();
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

    let mut timers = linker
        .instance(timers_name)
        .map_err(|error| setup_error(timers_name, error))?;
    timers
        .resource(
            "scheduled",
            ResourceType::host::<TimerJob>(),
            |store: StoreContextMut<'_, HostState>, rep: u32| -> Result<(), wasmtime::Error> {
                // guest 丢掉 own<scheduled>（或整个实例释放）：把那条调度取消（幂等）。
                if let Some(adapter) = store.data().adapter.as_ref().map(Rc::clone) {
                    adapter.cancel_timer(rep);
                }
                Ok(())
            },
        )
        .map_err(|error| setup_error("cordis:plugin/timers/scheduled", error))?;
    timers
        .func_wrap(
            "after",
            |store: StoreContextMut<'_, HostState>,
             (delay_ms,): (u64,)|
             -> Result<(Resource<TimerJob>,), wasmtime::Error> {
                let Some(adapter) = store.data().adapter.as_ref().map(Rc::clone) else {
                    return Err(wasmtime::Error::msg(
                        "cordis-wasm: timers::after called outside an activated instance",
                    ));
                };
                let handle = adapter.schedule_timer(false, delay_ms).map_err(|error| {
                    wasmtime::Error::msg(format!("{}: {}", error.code.as_str(), error.message))
                })?;
                Ok((Resource::<TimerJob>::new_own(handle),))
            },
        )
        .map_err(|error| setup_error("cordis:plugin/timers/after", error))?;
    timers
        .func_wrap(
            "every",
            |store: StoreContextMut<'_, HostState>,
             (period_ms,): (u64,)|
             -> Result<(Resource<TimerJob>,), wasmtime::Error> {
                let Some(adapter) = store.data().adapter.as_ref().map(Rc::clone) else {
                    return Err(wasmtime::Error::msg(
                        "cordis-wasm: timers::every called outside an activated instance",
                    ));
                };
                let handle = adapter.schedule_timer(true, period_ms).map_err(|error| {
                    wasmtime::Error::msg(format!("{}: {}", error.code.as_str(), error.message))
                })?;
                Ok((Resource::<TimerJob>::new_own(handle),))
            },
        )
        .map_err(|error| setup_error("cordis:plugin/timers/every", error))?;
    timers
        .func_wrap(
            "cancel",
            |store: StoreContextMut<'_, HostState>,
             (job,): (Resource<TimerJob>,)|
             -> Result<(), wasmtime::Error> {
                // 幂等：重复取消 / 已到点 / 不存在都是 no-op。
                if let Some(adapter) = store.data().adapter.as_ref().map(Rc::clone) {
                    adapter.cancel_timer(job.rep());
                }
                Ok(())
            },
        )
        .map_err(|error| setup_error("cordis:plugin/timers/cancel", error))?;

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

    // 插件 → 宿主总线（§8.3 / W-07）：`events-in::emit(payload)` → 按**变体分支**查事件表 → 解成宿主
    // 载荷 → `ctx.emit(..., Unfiltered)`。错误聚成字符串回给 guest（WIT 的 `result<_, string>`）：
    // 事件表没有这一行 / 行没带载荷类型 / 某个监听者 trap 的聚合串都在里面（`<code>: <message>`）。
    let mut events_in = linker
        .instance(events_name)
        .map_err(|error| setup_error(events_name, error))?;
    events_in
        .func_wrap(
            "emit",
            |store: StoreContextMut<'_, HostState>,
             (payload,): (EventPayload,)|
             -> Result<(Result<(), String>,), wasmtime::Error> {
                let Some(adapter) = store.data().adapter.as_ref().map(Rc::clone) else {
                    return Err(wasmtime::Error::msg(
                        "cordis-wasm: events-in::emit called outside an activated instance",
                    ));
                };
                let variant = payload.variant();
                // minor 1：同一变体分支被两行（及以上）绑上是宿主把事件表配错了 —— 不静默挑一行，回一条
                // 指明歧义的错误串（把候选事件名都列出来）；没这一行才是 wasm.interface_missing。
                let event = match adapter.contract.events_for_variant(variant).as_slice() {
                    [] => {
                        return Ok((Err(format!(
                            "wasm.interface_missing: plugin `{}`: event variant `{variant}` is not in the host event table (bind_event! must register the event with its payload type)",
                            adapter.plugin
                        )),))
                    }
                    [event] => *event,
                    many => {
                        let names = many
                            .iter()
                            .map(|event| event.name)
                            .collect::<Vec<_>>()
                            .join(", ");
                        return Ok((Err(format!(
                            "{}: plugin `{}`: the host event table is ambiguous for variant `{variant}` (bound by events: {names}); each event-payload branch must be bound by exactly one row",
                            ErrorCode::Internal.as_str(),
                            adapter.plugin
                        )),));
                    }
                };
                match event.emit_host(&adapter.ctx, &payload) {
                    Ok(()) => Ok((Ok(()),)),
                    Err(error) => Ok((
                        Err(format!("{}: {}", error.code.as_str(), error.message)),
                    )),
                }
            },
        )
        .map_err(|error| setup_error("cordis:plugin/events-in/emit", error))?;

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
