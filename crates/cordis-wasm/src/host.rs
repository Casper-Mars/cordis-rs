//! 宿主（§7.3 的 `WasmHost`）：一个 `Engine` + 一份配置 + 一份实例账本。
//!
//! 一个宿主一份 `Engine`（`Component` 可跨实例复用）；每个插件实例一份 `Store` / `Linker`
//! （[`crate::build_store`] / [`crate::build_linker`]）。注册表（`wasm` 服务的观察面）也挂在这里，
//! 由 [`WasmHost::registry`] 取 `Rc` 共享句柄。
//!
//! **auto_tick**（§2.6 / §9.5 第 8 项）：[`WasmConfig::auto_tick`] 为 `Some(interval)` 时，宿主起**一个**
//! epoch 推进线程（[`EpochTicker`]），每隔 `interval` 只做 `Engine::increment_epoch()` —— 只碰
//! `Engine`（`Send` / `Sync`），**不碰内核 / 适配器的 `!Send` 状态**（§5.2 许可的唯一跨线程动作）；
//! `None` 时不起线程、行为与没有自动推进时一致，用 [`WasmHost::advance_epoch`] 手动推进（测试与确定性
//! 宿主的口径）。宿主被 drop 时 ticker 的 `Drop` 发停止信号并 join，线程不泄漏、不残留。
//!
//! **ticker 不是「可运行点」**：它只推 epoch，不碰 adapter 的延后 restart 队列（那是 `!Send` 的内核
//! 状态）—— 延后 restart 仍只在「下一次进 guest / 手动 `advance_epoch`」这两个主线程入口被推（见
//! `adapter` 模块文档与 `docs/test-baseline.md` §4.16.1 第 2 条）。

use std::rc::Rc;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use cordis_core::{CordisError, ErrorCode};
use cordis_loader::fs::FileStore;
use cordis_loader::resolve::PluginFactory;
use wasmtime::component::Component;
use wasmtime::Engine;

use crate::config::WasmConfig;
use crate::contract::Contract;
use crate::engine::build_engine;
use crate::factory::WasmPluginFactory;
use crate::host_plugin::WasmHostPlugin;
use crate::limits::WasmLimits;
use crate::manifest::Manifest;
use crate::registry::WasmRegistry;
use crate::resolver::WasmResolver;

/// `auto_tick = Some(interval)` 时宿主起的 epoch 推进线程（§2.6 / §9.5 第 8 项）。
///
/// **线程里只有两样东西**：`Engine` 的一个克隆（`Send` / `Sync`，`increment_epoch` 只动引擎自己的
/// 原子 epoch 计数）与一个停止信号通道。它**不持有** `Rc<WasmHost>` / `Context` / `Store` / adapter
/// 的任何状态（那些都是 `!Send`，也不许跨线程碰）—— 这是 §5.2 给 `cordis-wasm` 的唯一跨线程许可用途。
///
/// 周期用 `Receiver::recv_timeout(interval)` 而不是 `sleep`：宿主 drop 时 [`EpochTicker`] 的 `Drop` 发一次
/// 停止信号，线程立刻从 `recv_timeout` 醒来退出，`join` 不会拖到下一个 `interval`（哪怕 `interval` 很长）。
#[derive(Debug)]
struct EpochTicker {
    /// 停止信号（宿主 drop 时发一次；线程收到或通道断开就退出）。
    stop: Sender<()>,
    /// 线程句柄（`Drop` 里 `join`，所以 drop 返回时线程已经停了）。
    handle: Option<JoinHandle<()>>,
}

impl EpochTicker {
    /// 起线程：每隔 `interval` 推进一次 epoch（`Engine::increment_epoch`）；`interval` 由
    /// [`WasmConfig::validate`] 保证非零。只有线程起不来才回错（`internal`，`config.invalid` 不覆盖系统资源）。
    fn start(engine: &Engine, interval: Duration) -> Result<Self, CordisError> {
        let (stop, shutdown) = mpsc::channel::<()>();
        let engine = engine.clone();
        let handle = thread::Builder::new()
            .name(TICKER_THREAD_NAME.to_string())
            .spawn(move || loop {
                match shutdown.recv_timeout(interval) {
                    // 宿主 drop 发了停止信号 / 发送端已丢：线程退出。
                    Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
                    // 到点：只推 epoch（不碰任何内核 / adapter 状态）。
                    Err(RecvTimeoutError::Timeout) => engine.increment_epoch(),
                }
            })
            .map_err(|error| {
                CordisError::new(
                    ErrorCode::Internal,
                    format!("wasm host: cannot spawn the epoch ticker thread: {error}"),
                )
            })?;
        Ok(Self {
            stop,
            handle: Some(handle),
        })
    }
}

impl Drop for EpochTicker {
    fn drop(&mut self) {
        // 先发停止信号（线程从 recv_timeout 立刻醒来），再 join —— drop 返回时线程已结束。
        let _ = self.stop.send(());
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// epoch 推进线程的名字（`std::thread::Builder::name`；Linux 下也是 `/proc/self/task/<tid>/comm` 的
/// 前 15 字符内可读名，观察线程数时按它数 —— 名字短于 15 字符，不会被 Linux 截断）。
const TICKER_THREAD_NAME: &str = "wasm-epoch";

/// 宿主（§7.3）：一份 `Engine` + 一份 [`WasmConfig`] + 一份实例账本 [`WasmRegistry`]。
///
/// 用 [`WasmHost::new`]（配置非法即 panic）或 [`WasmHost::try_new`]（回 `config.invalid`）构造；
/// 持有 `Rc<WasmHost>`，解析器 / 工厂 / `wasm` 服务插件都共享它。
///
/// `auto_tick = Some(interval)` 时还带着一个 epoch ticker 线程（见上方模块文档）；`None` 时
/// 不起线程。
#[derive(Debug)]
pub struct WasmHost {
    engine: Engine,
    config: WasmConfig,
    limits: WasmLimits,
    registry: WasmRegistry,
    ticker: Option<EpochTicker>,
}

impl WasmHost {
    /// 按配置建宿主（§7.3 的签名）。配置非法时 panic；要可恢复的错用 [`WasmHost::try_new`]。
    pub fn new(config: WasmConfig) -> Rc<Self> {
        Self::try_new(config)
            .unwrap_or_else(|error| panic!("WasmHost::new rejected the config: {error}"))
    }

    /// 按配置建宿主，配置非法回 `config.invalid`（[`WasmConfig::validate`] + `Engine::new`）。
    pub fn try_new(config: WasmConfig) -> Result<Rc<Self>, CordisError> {
        config.validate()?;
        let limits = config.limits;
        let engine = build_engine(&limits)?;
        // `auto_tick = Some(interval)`：起一个只碰 `Engine` 的 epoch 推进线程（`None` 不起线程）。
        let ticker = match config.auto_tick {
            Some(interval) => Some(EpochTicker::start(&engine, interval)?),
            None => None,
        };
        Ok(Rc::new(Self {
            engine,
            config,
            limits,
            registry: WasmRegistry::new(),
            ticker,
        }))
    }

    /// 共享的 `Engine`（一个宿主一份）。
    pub fn engine(&self) -> &Engine {
        &self.engine
    }

    /// 宿主配置（限额 / auto_tick / label / dynamic_services）。
    pub fn config(&self) -> &WasmConfig {
        &self.config
    }

    /// 宿主是否带着 epoch ticker 线程（`auto_tick = Some(interval)` 构造时为 `true`，`None` 为 `false`）。
    ///
    /// 线程本身随宿主 drop 停止（`EpochTicker` 的 `Drop` 发停止信号并 join）—— 这个 getter 只报
    /// 「本宿主是否持有它」，要观察真实线程数看 `/proc/self/task` 里名为 `wasm-epoch` 的线程
    /// （`docs/test-baseline.md` §4.20 的线程可观察用例）。
    pub fn auto_tick_running(&self) -> bool {
        self.ticker.is_some()
    }

    /// 宿主限额（[`WasmConfig::limits`] 的抄本）。
    pub fn limits(&self) -> &WasmLimits {
        &self.limits
    }

    /// 实例账本的 `Rc` 共享句柄（观察面；`wasm` 服务提供的就是它）。
    pub fn registry(&self) -> WasmRegistry {
        self.registry.clone()
    }

    /// 手动推进 epoch（确定性宿主 / 测试的口径，§5.2）：`auto_tick = None` 时靠这个把墙钟预算推到期。
    ///
    /// 顺带当一个**可运行点**（§8.5 第 4 步）：把延后的 `fiber.restart()`（故障发生在「现在驱动会停住」
    /// 的入口时挂起来的那些）推一次 —— 只在确认本线程上没有 fiber 转移在飞时动手。
    ///
    /// **`auto_tick = Some` 的 ticker 线程不会替你做这件事**：它只调 `Engine::increment_epoch()`，
    /// 不碰 adapter 的延后队列（`!Send` 的内核状态，§2.6 只许跨线程碰 `Engine`）。所以无论 ticker
    /// 开没开，延后 restart 仍只能由「下一次进 guest」或这里的 `advance_epoch()` 推（§4.16.1 第 2 条）。
    pub fn advance_epoch(&self) {
        self.engine.increment_epoch();
        crate::adapter::pump_pending_restarts();
    }

    /// 建解析器（§7.3）：吃注入的 [`FileStore`] 与宿主契约 [`Contract`]。
    ///
    /// 返回的 [`WasmResolver`] 实现 `cordis_loader::resolve::PluginResolver`：先问内层原生解析器
    /// （[`WasmResolver::with_inner`] 挂），找不到且 name 是路径时走 Wasm 插件路径。
    pub fn resolver(
        self: &Rc<Self>,
        store: Rc<dyn FileStore>,
        contract: Rc<Contract>,
    ) -> Rc<WasmResolver> {
        Rc::new(WasmResolver::new(Rc::clone(self), store, contract))
    }

    /// 用现成的清单 + 组件 + 契约建一个工厂（§7.3）；不读字节，产物指纹为空（`None`）。
    ///
    /// 走完整加载流程（读清单 / 读字节 / 编译 / 加载前校验 / 算产物指纹）的入口是
    /// `WasmResolver::resolve`。
    pub fn factory(
        self: &Rc<Self>,
        manifest: Manifest,
        component: Component,
        contract: Rc<Contract>,
    ) -> Rc<dyn PluginFactory> {
        Rc::new(WasmPluginFactory::new(
            Rc::clone(self),
            manifest,
            component,
            contract,
            None,
        ))
    }

    /// `wasm` 服务插件（§7.3 / §10.3）：装上后提供 `wasm` 服务（[`crate::WASM_SERVICE`]），观察面就是
    /// [`WasmHost::registry`]。
    pub fn host_plugin(self: &Rc<Self>) -> WasmHostPlugin {
        WasmHostPlugin::new(Rc::clone(self))
    }
}
