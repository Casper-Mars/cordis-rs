//! Engine / 每实例 Store / Linker 的骨架（M4 方案 §5.1–§5.3）。
//!
//! 这一段是「限额都显式设、不开 async」的落点：
//!
//! | 机制 | 落法（§5.3 的表） |
//! | --- | --- |
//! | `Engine` | 一个 `WasmHost` 一份；`Config` 显式设 `consume_fuel(true)` / `epoch_interruption(true)` / `max_wasm_stack` / `wasm_component_model(true)` |
//! | `Store` | 每个插件实例一份：`Store<HostState>`；`limiter`（`memory_size` 按限额 + 表元素 / 表 / 内存 / 实例四个常量，见 `TABLE_ELEMENTS` / `TABLES` / `MEMORIES` / `INSTANCES`）；`set_fuel`；`set_max_component_handles`；`set_epoch_deadline` |
//! | `Linker` | 每个实例一份：`Linker<HostState>::new(engine)`（宿主 import 的绑定在适配器那半，T4） |
//! | 每次进 guest 前 | [`reset_budgets`]：重设 fuel 与 epoch deadline、清 limiter 拒绝标记 |
//!
//! **不开 async**（D-M4-03）：`wasmtime` 的 `async` / `component-model-async` feature 不在
//! `crates/cordis-wasm/Cargo.toml` 里（`default-features = false` + 显式 feature 表；
//! `cargo tree -e features -p cordis-wasm` 可核）—— wasmtime 52 的 `Config::async_support` 在没开
//! `async` feature 时根本不编出来，所以「不开 async」是构建期保证，不是运行时开关。
//!
//! **limiter 拒绝标记**（§5.3）：`HostLimits` 包着 wasmtime 的 `StoreLimits`，`memory_growing`
//! 被拒时置 `denied = Some(Denied::Memory)`，供 [`crate::classify`] 把错误归到 `wasm.limit_memory`。

use std::rc::Rc;

use cordis_core::{CordisError, ErrorCode};
use wasmtime::component::Linker;
use wasmtime::{
    Config as WasmtimeConfig, Engine, ResourceLimiter, Store, StoreLimits, StoreLimitsBuilder,
};

use crate::adapter::AdapterCtx;
use crate::fault::Denied;
use crate::limits::WasmLimits;

/// Store 的宿主状态（§5.3 的 `HostState`）：限额 / limiter 拒绝标记 + 适配器的实例上下文。
///
/// 适配器经 `adapter` 字段带「该实例的 `Context`、桥接器、契约、绑到的服务代理与定时器表」；
/// 类型化服务 import 的 `func_wrap` 闭包经 [`HostState::service`] 取代理（闭包本身要 `Send + Sync`，
/// 不能捕获 `Rc`，所以状态挂在 Store 数据里）。
#[derive(Debug)]
pub struct HostState {
    /// 该实例生效的限额（`reset_budgets` 从这里取回 fuel 与 epoch tick 数）。
    pub limits: WasmLimits,
    /// limiter：线性内存与表的上限 + limiter 拒绝标记（§5.3）。
    pub limiter: HostLimits,
    /// 适配器注入的实例上下文：宿主 import（`logs` / `timers` / `effects`）、服务代理与清理 disposer
    /// 都经它回到内核的 `Context` / `Logger`。`None` 只在「裸 Store」（`build_store` 的测试面）里。
    pub(crate) adapter: Option<Rc<AdapterCtx>>,
}

impl HostState {
    /// 本实例按接口全名绑到的类型化服务代理（`Linker` 里那些 `func_wrap` 闭包经它取代理）。
    ///
    /// 值为 `ctx.service(接口全名)` 取出的那个对象（宿主绑定表认的类型化代理）；没绑这个接口或
    /// 还没激活时回 `None`。
    pub fn service(&self, name: &str) -> Option<Rc<dyn std::any::Any>> {
        self.adapter
            .as_ref()
            .and_then(|adapter| adapter.service(name))
    }

    /// 本实例按接口全名绑到的**动态服务句柄**（动态桥的 `func_new` 闭包经它取提供方；T6）。
    ///
    /// 值为消费方激活时从 `ctx.service(接口全名)` 取出并过了结构比对的 [`crate::WasmService`]；
    /// 没绑这个接口 / 还没激活时回 `None`。闭包要 `Send + Sync`、不能捕获 `Rc`，所以句柄挂在
    /// `Store` 数据里（与类型化路径的 [`HostState::service`] 同一个落法）。
    pub fn dynamic_service(&self, name: &str) -> Option<Rc<crate::WasmService>> {
        self.adapter
            .as_ref()
            .and_then(|adapter| adapter.dynamic_service(name))
    }
}

/// limiter 的表元素上限：一个组件实例化的表里塞的是函数引用。T4 实测 hello 组件要 ≥ 14 个（`tables`
/// 要 ≥ 2、`instances` 要 ≥ 2）——§5.3 原表写的「各 1」装不下任何真组件，所以这四项从「各 1」放宽到
/// 这里并留余量（口径变更记录见 `docs/test-baseline.md` §4.12）。
pub const TABLE_ELEMENTS: usize = 1024;
/// limiter 的表数上限（实测一个组件至少 2 张表：guest 模块 + component 的 shim）。
pub const TABLES: usize = 4;
/// limiter 的线性内存数上限（实测 1 够用；给 2 留余量）。
pub const MEMORIES: usize = 2;
/// limiter 的核心实例数上限（实测至少 2 个核心实例；给 8 留余量）。
pub const INSTANCES: usize = 8;

/// 包着 wasmtime `StoreLimits` 的 limiter：拒绝时置「内存」标记（§5.3 的 `denied = Memory`）。
///
/// 上限：`memory_size(bytes)`（按限额）+ 表元素 / 表 / 内存 / 实例四个常量
/// （`TABLE_ELEMENTS` / `TABLES` / `MEMORIES` / `INSTANCES`，都有实测依据）。
/// 只管 guest 线性内存与表（宿主侧分配不在这里，见 §9.5）。
///
/// **limiter 拒绝统一归 `wasm.limit_memory`**（Leader 裁定，2026-12-22 评审收口）：`memory_growing`
/// 与 `table_growing` 被拒**都**置 `Denied::Memory`（线性内存与表超限同一个标记，不落到 `wasm.trap`）；
/// 方案 §7.5 把 `wasm.limit_memory` 写成「limiter 拒绝（内存超限）」，表超限也归这里，措辞偏差记在
/// 任务 PR 的未覆盖项请 CTO 回填。
#[derive(Debug)]
pub struct HostLimits {
    limits: StoreLimits,
    denied: Option<Denied>,
    /// 最近一次被允许的 `memory_growing` 的 `desired`（T8 的账本 `memory_bytes`）。
    ///
    /// 为什么从 limiter 记而不是从 `Store` 读：wasmtime 没有「这个 Store 现在多少线性内存」的查询面
    /// （组件模型下内存藏在核心实例里），而每一次内存增长（含初始分配）都要过 `memory_growing` ——
    /// 被放行的那一刻的 `desired` 就是那一块增长之后的字节数。被拒的那次不改它（内存没涨）。
    ///
    /// **口径（评审 minor 2）**：回调不带「哪一块内存」的标识，而 limiter 允许 `MEMORIES = 2` 块线性内存，
    /// 所以这个数是**最近一次增长的那一块**的字节数，**不是各块之和**。实测组件只有 1 块线性内存
    /// （`MEMORIES` 给 2 是留余量），所以它与「当前线性内存字节数」一致；真出现第二块时它只反映
    /// 最后增长的那块 —— 要精确到总量得按块记（wasmtime 这层给不了），这里记在案。
    memory_bytes: usize,
}

impl HostLimits {
    /// 按限额造一个 limiter（五个上限都显式设）。
    pub fn new(limits: &WasmLimits) -> Self {
        let store_limits = StoreLimitsBuilder::new()
            .memory_size(limits.memory_bytes)
            .table_elements(TABLE_ELEMENTS)
            .tables(TABLES)
            .memories(MEMORIES)
            .instances(INSTANCES)
            .build();
        Self {
            limits: store_limits,
            denied: None,
            memory_bytes: 0,
        }
    }

    /// 当前线性内存字节数（最近一次被放行的 `memory_growing` 的 `desired`；还没分配过是 0）。
    ///
    /// 账本 `InstanceSnapshot::memory_bytes` 的来源（§6.2 的「当前线性内存字节数」）。
    pub fn memory_bytes(&self) -> usize {
        self.memory_bytes
    }

    /// 当前的 limiter 拒绝标记。
    pub fn denied(&self) -> Option<Denied> {
        self.denied
    }

    /// 清掉拒绝标记（每次进 guest 前由 [`reset_budgets`] 调）。
    pub fn clear_denied(&mut self) {
        self.denied = None;
    }
}

impl ResourceLimiter for HostLimits {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        let allowed = <StoreLimits as ResourceLimiter>::memory_growing(
            &mut self.limits,
            current,
            desired,
            maximum,
        )?;
        if allowed {
            // 被放行的那一刻的 desired 就是增长之后的字节数（初始分配也走这里）。
            self.memory_bytes = desired;
        } else {
            self.denied = Some(Denied::Memory);
        }
        Ok(allowed)
    }

    fn memory_grow_failed(&mut self, error: wasmtime::Error) -> wasmtime::Result<()> {
        <StoreLimits as ResourceLimiter>::memory_grow_failed(&mut self.limits, error)
    }

    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        let allowed = <StoreLimits as ResourceLimiter>::table_growing(
            &mut self.limits,
            current,
            desired,
            maximum,
        )?;
        if !allowed {
            // 表超限与内存超限同一个标记：limiter 拒绝统一归 wasm.limit_memory（不落 wasm.trap）。
            self.denied = Some(Denied::Memory);
        }
        Ok(allowed)
    }

    fn table_grow_failed(&mut self, error: wasmtime::Error) -> wasmtime::Result<()> {
        <StoreLimits as ResourceLimiter>::table_grow_failed(&mut self.limits, error)
    }

    fn instances(&self) -> usize {
        ResourceLimiter::instances(&self.limits)
    }

    fn tables(&self) -> usize {
        ResourceLimiter::tables(&self.limits)
    }

    fn memories(&self) -> usize {
        ResourceLimiter::memories(&self.limits)
    }
}

/// 按限额造一份显式配置好的 wasmtime `Config`（§5.3 的 `Engine` 那一行）：
///
/// - `consume_fuel(true)`（fuel 兜底）；
/// - `epoch_interruption(true)`（墙钟时间片靠 epoch）；
/// - `max_wasm_stack(limits.max_stack_bytes)`（防深递归打穿宿主栈）；
/// - `wasm_component_model(true)`（组件模型**显式设**，不赌默认值）。
///
/// **不开 async**（D-M4-03）是构建期的事：`Cargo.toml` 用 `default-features = false` 关掉了
/// wasmtime 的 `async` / `component-model-async`（默认 feature 里带 `async`，所以必须显式关）；
/// 没开那个 feature 时 `Config::async_support` 根本不存在，也就没有「忘了关」的口子。
pub fn engine_config(limits: &WasmLimits) -> WasmtimeConfig {
    let mut config = WasmtimeConfig::new();
    config.consume_fuel(true);
    config.epoch_interruption(true);
    config.max_wasm_stack(limits.max_stack_bytes);
    config.wasm_component_model(true);
    config
}

/// 建一个 `Engine`（一个 `WasmHost` 一份）。限额非法（`max_stack_bytes == 0`）回 `config.invalid`。
pub fn build_engine(limits: &WasmLimits) -> Result<Engine, CordisError> {
    limits.validate()?;
    Engine::new(&engine_config(limits)).map_err(|error| {
        CordisError::new(
            ErrorCode::ConfigInvalid,
            format!("wasm engine configuration rejected: {error}"),
        )
    })
}

/// 建一个每实例的 `Store<HostState>`：limiter、fuel、句柄上限、epoch deadline **都显式设**。
///
/// 失败只有一种：限额非法（`config.invalid`）或 `set_fuel` 被引擎拒（那说明 `consume_fuel` 没开，
/// 属于配置错误，同样归 `config.invalid`）。
pub fn build_store(engine: &Engine, limits: &WasmLimits) -> Result<Store<HostState>, CordisError> {
    limits.validate()?;
    let mut store = Store::new(
        engine,
        HostState {
            limits: *limits,
            limiter: HostLimits::new(limits),
            adapter: None,
        },
    );
    store.limiter(|state| &mut state.limiter);
    store.set_fuel(limits.fuel).map_err(|error| {
        CordisError::new(
            ErrorCode::ConfigInvalid,
            format!("wasm store: set_fuel failed (consume_fuel must be on): {error}"),
        )
    })?;
    store.set_max_component_handles(limits.max_handles as usize);
    store.set_epoch_deadline(limits.epoch_ticks().unwrap_or(u64::MAX));
    Ok(store)
}

/// 每次进 guest 之前重设预算（§5.3：预算按「一次调用」算，不是按激活期总时长）：
///
/// - `set_fuel(limits.fuel)`；
/// - `set_epoch_deadline(ceil(time_ms / tick_ms))`（`time_ms == 0` 时设 `u64::MAX`，等于不设上限）；
/// - 清掉上一次调用的 limiter 拒绝标记。
pub fn reset_budgets(store: &mut Store<HostState>) -> Result<(), CordisError> {
    let limits = store.data().limits;
    store.set_fuel(limits.fuel).map_err(|error| {
        CordisError::new(
            ErrorCode::ConfigInvalid,
            format!("wasm store: set_fuel failed: {error}"),
        )
    })?;
    store.set_epoch_deadline(limits.epoch_ticks().unwrap_or(u64::MAX));
    store.data_mut().limiter.clear_denied();
    Ok(())
}

/// 建一个每实例的 `Linker<HostState>`（§5.3：一个实例一份）。
///
/// 本卡只建空 Linker —— 宿主 import（log / timer / effects / events）的绑定在适配器那半（T4）。
pub fn build_linker(engine: &Engine) -> Linker<HostState> {
    Linker::new(engine)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fault::{classify, WasmFault};

    /// §5.3：`Config` 的四项都显式设（fuel / epoch / wasm 栈 / 组件模型），`async_support(false)`。
    /// 可读到的三项用 wasmtime 的 getter 断言，组件模型与 async 靠能编出组件 + feature 表核。
    #[test]
    fn engine_config_sets_fuel_epoch_stack_and_component_model_explicitly() {
        let limits = WasmLimits {
            max_stack_bytes: 256 * 1024,
            ..WasmLimits::default()
        };
        let config = engine_config(&limits);
        let engine = Engine::new(&config).expect("显式配置要能建出 Engine");
        assert!(engine.get_consume_fuel(), "fuel 兜底要开");
        assert!(engine.get_epoch_interruption(), "epoch 中断要开");
        assert_eq!(engine.get_max_wasm_stack(), 256 * 1024, "wasm 栈上限按限额");
    }

    /// 零栈上限在 `build_engine` 就被拦（`config.invalid`），不是让 `Engine::new` 抛内部错。
    #[test]
    fn build_engine_rejects_zero_stack_limit() {
        let limits = WasmLimits {
            max_stack_bytes: 0,
            ..WasmLimits::default()
        };
        let error = build_engine(&limits).expect_err("0 栈上限要拒");
        assert_eq!(error.code, ErrorCode::ConfigInvalid);
    }

    /// 每实例 Store：fuel 显式设、句柄上限显式设、epoch deadline 设得进、limiter 挂上（`set_fuel` 能
    /// 成功本身就说明 `consume_fuel` 开了）。
    #[test]
    fn build_store_applies_fuel_handles_and_epoch_budgets() {
        let limits = WasmLimits {
            fuel: 1234,
            time_ms: 251,
            tick_ms: 5,
            max_handles: 77,
            ..WasmLimits::default()
        };
        let engine = build_engine(&WasmLimits::default()).expect("engine");
        let store = build_store(&engine, &limits).expect("store");
        assert_eq!(store.data().limits, limits, "限额挂在 HostState 上");
        assert_eq!(store.get_fuel().expect("fuel 可读"), 1234);
        assert_eq!(store.max_component_handles(), 77, "句柄上限显式设");
        assert_eq!(
            limits.epoch_ticks(),
            Some(51),
            "251 ms / 5 ms = 51 tick（向上取整）"
        );
        assert_eq!(store.data().limiter.denied(), None);
        // Linker 建得起来（每实例一份）。
        let _linker = build_linker(&engine);
    }

    /// §5.3：`reset_budgets` 每次进 guest 前重设 fuel 与 epoch deadline，并清掉上一次的 limiter 拒绝标记。
    #[test]
    fn reset_budgets_restores_fuel_and_clears_the_denial_mark() {
        let limits = WasmLimits {
            fuel: 100,
            memory_bytes: 64 * 1024,
            ..WasmLimits::default()
        };
        let engine = build_engine(&limits).expect("engine");
        let mut store = build_store(&engine, &limits).expect("store");

        // 花掉一部分燃料，再制造一次 limiter 拒绝（内存涨过 64 KiB）。
        store.set_fuel(3).expect("set_fuel");
        let denied = store
            .data_mut()
            .limiter
            .memory_growing(0, 128 * 1024, None)
            .expect("memory_growing 不算错");
        assert!(!denied, "涨过上限要被 limiter 拒");
        assert_eq!(store.data().limiter.denied(), Some(Denied::Memory));
        assert_eq!(
            classify(store.data().limiter.denied(), None),
            WasmFault::LimitMemory
        );

        reset_budgets(&mut store).expect("reset_budgets");
        assert_eq!(store.get_fuel().expect("fuel"), 100, "fuel 回到上限");
        assert_eq!(store.data().limiter.denied(), None, "拒绝标记清掉");
    }

    /// limiter 的五个上限都是显式设的：内存按限额，表元素 / 表 / 内存 / 实例按四个常量（T4 实测值）。
    #[test]
    fn host_limiter_denies_memory_growth_and_records_the_mark() {
        let limits = WasmLimits {
            memory_bytes: 64 * 1024,
            ..WasmLimits::default()
        };
        let mut limiter = HostLimits::new(&limits);
        assert_eq!(limiter.instances(), INSTANCES);
        assert_eq!(limiter.tables(), TABLES);
        assert_eq!(limiter.memories(), MEMORIES);
        assert_eq!(limiter.denied(), None);

        assert!(
            limiter
                .memory_growing(0, 64 * 1024, None)
                .expect("允许在限额内"),
            "刚好等于上限允许"
        );
        assert_eq!(limiter.denied(), None, "放行不置标记");

        assert!(
            !limiter
                .memory_growing(64 * 1024, 128 * 1024, None)
                .expect("超限不是 Err 是 Ok(false)"),
            "涨过上限要被拒"
        );
        assert_eq!(limiter.denied(), Some(Denied::Memory), "被拒要置内存标记");
        assert_eq!(
            classify(limiter.denied(), None),
            WasmFault::LimitMemory,
            "拒绝标记直接归 limit_memory"
        );

        limiter.clear_denied();
        assert_eq!(limiter.denied(), None);
    }

    /// limiter 拒绝统一归 `wasm.limit_memory`：`table_growing` 被拒也置同一个标记（不落 `wasm.trap`），
    /// 与 `fault.rs` 的 `Denied::Memory` 注释对齐（评审 minor 1 的收口）。
    #[test]
    fn host_limiter_denies_table_growth_and_records_the_same_mark() {
        let mut limiter = HostLimits::new(&WasmLimits::default());
        assert_eq!(limiter.tables(), TABLES, "表数上限显式设（T4 实测值）");
        assert_eq!(limiter.denied(), None);

        assert!(
            limiter
                .table_growing(0, TABLE_ELEMENTS, None)
                .expect("限额内允许"),
            "刚好等于表元素上限允许"
        );
        assert_eq!(limiter.denied(), None, "放行不置标记");

        assert!(
            !limiter
                .table_growing(TABLE_ELEMENTS, TABLE_ELEMENTS * 2, None)
                .expect("超限不是 Err 是 Ok(false)"),
            "涨过表上限要被拒"
        );
        assert_eq!(
            limiter.denied(),
            Some(Denied::Memory),
            "表超限也要置 limiter 拒绝标记"
        );
        assert_eq!(
            classify(limiter.denied(), None),
            WasmFault::LimitMemory,
            "表超限与内存超限一样归 wasm.limit_memory（不落 wasm.trap）"
        );
    }
}
