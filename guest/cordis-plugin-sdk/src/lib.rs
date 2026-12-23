//! # cordis-plugin-sdk
//!
//! Cordis V4 的 Wasm 插件 guest SDK（M4 方案 §7.4）。一个 guest 插件只依赖本 crate：写一个
//! `impl Plugin`（四个阶段），写一份 `manifest.yaml`，然后 `cordis_plugin_sdk::export_plugin!(你的类型);`。
//!
//! ## 落了什么
//!
//! | 面 | 落点 |
//! | --- | --- |
//! | 四阶段 trait | [`Plugin`]（`init` / `configure` / `start` / `stop`，与 `cordis:plugin/lifecycle@0.1.0` 一一对应） |
//! | 桥接句柄 | [`Ctx`]（[`Ctx::log`] → [`Log`] 四级；[`Ctx::effect`] → [`EffectHandle`] 自动登记清理；[`Ctx::timer`] → [`Timer`] 的 after / every / cancel；[`Ctx::on`] / [`Ctx::emit`] → 事件双向桥，见 [`HostEvent`]） |
//! | 配置解析 | [`Config`]（[`Config::parse`]：JSON 文本 → `serde` 类型，错误原样回给宿主） |
//! | 导出胶水 | [`export_plugin!`]（把插件的四个阶段接到生成的 `lifecycle` / `callbacks` 导出上） |
//! | world + 胶水生成 | [`build::generate_world`]（`build.rs` 里一行；按清单 `capabilities` 决定 world 的 import、按 `subscribe` 加 `export on-events`） |
//!
//! ## 边界
//!
//! - **不依赖任何宿主 crate**（`cordis-*` 一个都不出现）：guest 侧与宿主 workspace 彻底分开
//!   （方案 §9.2 / AC-10）。跨边界的只有 `cordis:plugin@0.1.0` 的 WIT 契约；
//! - **不授 WASI**（D-M4-11）：日志走宿主接口 `cordis:plugin/logs`，不直接写 stdout；
//! - **清理是 1:1 的**（D-M4-05）：每条 [`Ctx::effect`] 向宿主登记一个句柄（`effects::register`），
//!   卸载时宿主逐条回调 `callbacks::run-effect`，各跑一次（顺序由内核 LIFO 决定 = 逆注册序）；
//! - **能力没声明就明确报错**（不静默丢弃）：[`Bridge`] 的默认实现在被用到时 panic，报出缺哪项能力。
//!
//! ## 两处已知耦合 / 边界（评审已记账，别踩）
//!
//! 1. **契约正文是 `include_str!` 进来的**：[`build`] 模块直接读
//!    `crates/cordis-wasm/wit/cordis-plugin.wit`（宿主 workspace 里的那份 == 契约的唯一正文）。
//!    所以 **`guest/` 这个「独立 workspace」在仓库树之外单独编不了**（少了那份 WIT 就编不过）——
//!    独立指的是「不在宿主 workspace 的 members 里、有自己的一套构建与 lock」，不是「能整个搬走」。
//!    要不要把契约正文复制进 `guest/` 由后续工单定（复制就是两份事实源，本期选同源一份）。
//! 2. **清理闭包只在两个地方跑**：宿主卸载时回调 `callbacks::run-effect`、或作者自己调
//!    [`EffectHandle::dispose`]；两条都以宿主那条内核 effect 的 disposer 为入口（方案 §5.6），所以
//!    「跑几次」永远由内核那条 effect 决定（恰好一次），SDK 这边不重复计数。
//!
//! ## 例子（hello 的全貌）
//!
//! ```ignore
//! use cordis_plugin_sdk::{Ctx, Plugin};
//!
//! #[derive(Default)]
//! struct Hello;
//!
//! impl Plugin for Hello {
//!     fn start(&mut self, ctx: &Ctx) -> Result<(), String> {
//!         ctx.log("hello").info("helloworld");
//!         ctx.effect("hello/cleanup", || {});
//!         Ok(())
//!     }
//! }
//!
//! cordis_plugin_sdk::export_plugin!(Hello);
//! ```

#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rustdoc::broken_intra_doc_links)]
#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// `wit-bindgen` 的再导出：`export_plugin!` 展开后的生成代码与 `build` 助手生成的胶水都经它取
/// 绑定（插件 crate 自己不依赖 `wit-bindgen`）。**不是稳定 API**，只给生成代码用。
pub use wit_bindgen as __wit_bindgen;

pub mod build;

/// 日志级别（与 `cordis:plugin/logs` 的四个函数一一对应）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Level {
    /// `logs::debug`。
    Debug,
    /// `logs::info`。
    Info,
    /// `logs::warn`。
    Warn,
    /// `logs::error`。
    Error,
}

/// 日志级别名（报错消息用）。
fn level_name(level: Level) -> &'static str {
    match level {
        Level::Debug => "debug",
        Level::Info => "info",
        Level::Warn => "warn",
        Level::Error => "error",
    }
}

/// 四阶段 trait（方案 §7.4）：与 `cordis:plugin/lifecycle@0.1.0` 的四个函数一一对应。
///
/// 宿主在 `apply` 里按 `init` → `configure` → `start` 各调一次（失败即停）；`stop` 在卸载时由
/// 宿主那条 `wasm:stop` effect 的 disposer 调一次。
pub trait Plugin {
    /// 第一段：实例化之后立刻调（拿不到配置）。
    fn init(&mut self, ctx: &Ctx) {
        let _ = ctx;
    }

    /// 第二段：解析配置（`config-json` 是宿主 entry 的原始配置值序列化后的 JSON 文本）。
    ///
    /// 返回 `Err` 就是「配置非法」：宿主把 `apply` 判成 `Failed`，消息原样回给宿主侧。
    fn configure(&mut self, ctx: &Ctx, config: Config) -> Result<(), String> {
        let _ = (ctx, config);
        Ok(())
    }

    /// 第三段：启动（登记清理、提供服务 / 订阅都在这里）。
    fn start(&mut self, ctx: &Ctx) -> Result<(), String>;

    /// 第四段：卸载（宿主已经关掉注册门；这里只做收尾）。
    fn stop(&mut self, ctx: &Ctx) {
        let _ = ctx;
    }
}

/// 桥接句柄（方案 §7.4）：plugin 的每个阶段都拿到它，用它写日志、登记清理。
///
/// 它是零大小的：宿主能力经 SDK 里的桥走（一次实例一份）。`Ctx` 只在本实例的回调栈上有效，
/// 不持有它、不把它存出去。
#[derive(Debug, Clone, Copy)]
pub struct Ctx;

impl Ctx {
    /// 取一个名字叫 target 的日志出口（`ctx.log("hello").info("helloworld")`）。
    ///
    /// 说明：`cordis:plugin@0.1.0` 的 `logs` 只有 `message: string` 一个参数（没有 target 位），
    /// 所以 target 由 SDK 拼在正文前面（空串时原样发）。等契约加 target 参数时这里改成走契约位。
    pub fn log<'a>(&self, target: &'a str) -> Log<'a> {
        Log { target }
    }

    /// 登记一条清理（方案 §5.6 / §7.4）：1:1 换成宿主的一条内核 effect。
    ///
    /// 卸载时宿主按内核 LIFO（= 逆注册序）回调本闭包，**每条恰好一次**。返回的
    /// [`EffectHandle`] 可以提前 [`EffectHandle::dispose`] 掉（它会立刻把这条清理跑一次并注销，
    /// 幂等）；丢掉句柄不会提前注销（闭包留到卸载时跑）。
    pub fn effect(&self, label: &str, cleanup: impl FnOnce() + 'static) -> EffectHandle {
        let handle = bridge().effect_register(label);
        CLEANUPS.with(|cleanups| {
            let mut table = cleanups.borrow_mut();
            if handle as usize >= table.len() {
                table.resize_with(handle as usize + 1, || None);
            }
            table[handle as usize] = Some(Box::new(cleanup));
        });
        EffectHandle { handle }
    }

    /// 定时器门面（方案 §5.6 / §7.4）：`after` 一次、`every` 周期，回调在宿主调 `callbacks::on-timer`
    /// 时跑（W-13）。调度挂在宿主当前 `ctx` 的 effect 上（快照/卸载时随 fiber 一起取消）。
    pub fn timer(&self) -> Timer {
        Timer
    }

    /// 静态订阅一个宿主事件（§7.4 / §8.3）：**只在激活期**（`init` / `configure` / `start`）生效。
    ///
    /// 清单 `subscribe` 里声明过这个事件才会收到回调（宿主激活时按清单给每个事件挂一条 plain hook，
    /// 载荷编成 WIT 变体再回调 guest）；没声明的 handler 注册了也永远不触发。
    ///
    /// **运行期不做动态订阅**（§8.3 / W-07 的静态订阅口径）：在事件 / 定时器 / 清理回调（或 `stop`）
    /// 里调用这里返回 `Err`，消息说明要改清单并重新激活插件（不是 panic、不静默丢）。
    pub fn on<E: HostEvent>(&self, handler: impl Fn(E::Payload) + 'static) -> Result<(), String> {
        register_event_handler::<E>(handler)
    }

    /// 发一个宿主事件（§8.3 插件 → 宿主总线）：`events-in::emit` → 宿主
    /// `ctx.emit(..., Unfiltered)`（同步：返回时宿主监听者已经跑完）。
    ///
    /// 清单 `emit` 要声明这个名字、`capabilities` 要含 `event`（组件 import 了 `events-in`；没声明
    /// 时走 [`Bridge::event_emit`] 的默认实现 = 明确报错）。返回 `Err` 是宿主给的错误串（事件表没有
    /// 这一行 / 某个监听者 trap 的聚合串）。
    pub fn emit<E: HostEvent>(&self, payload: E::Payload) -> Result<(), String> {
        bridge().event_emit(&E::to_event(payload))
    }
}

/// 定时器门面（[`Ctx::timer`] 的返回）：`after` 一次 / `every` 周期，返回 [`TimerHandle`]（可取消）。
///
/// 每个回调在 guest 自己的回调表里占一个下标，就是宿主 `callbacks::on-timer(handle)` 里的 `handle`
/// （宿主与 SDK 按同一次调用序编号，从 0 起）。
///
/// **排定时器必须经这里（`Ctx::timer()`）**：宿主按「本实例内 `after` / `every` 的调用序号」把
/// `callbacks::on-timer(handle)` 打回 guest，SDK 用同一个序号（`NEXT_TIMER`）的回调表分派；WIT 的
/// `scheduled` 是不透明 resource，两边**没有校验面**。直接调生成的契约函数
/// （`cordis::plugin::timers::after` / `every`）会让宿主计数器 +1 而 SDK 计数器不动 —— 之后所有
/// 定时器回调**静默错投或丢失**（不会报错）。所以直调不是正路，一律走 `Ctx::timer()`
/// （见 `docs/embedding-contract.md` API-45 与 `docs/test-baseline.md` §4.13.2 第 6 条）。
#[derive(Debug, Clone, Copy, Default)]
pub struct Timer;

impl Timer {
    /// 排一次定时（`delay_ms` 毫秒后调一次 `callback`）。
    pub fn after(&self, delay_ms: u64, callback: impl Fn() + 'static) -> TimerHandle {
        self.schedule(true, delay_ms, Box::new(callback))
    }

    /// 排周期定时（每 `period_ms` 毫秒调一次 `callback`）。
    pub fn every(&self, period_ms: u64, callback: impl Fn() + 'static) -> TimerHandle {
        self.schedule(false, period_ms, Box::new(callback))
    }

    fn schedule(&self, once: bool, delay_ms: u64, callback: Box<dyn Fn()>) -> TimerHandle {
        let handle = NEXT_TIMER.with(|next| {
            let handle = next.get();
            next.set(handle + 1);
            handle
        });
        TIMERS.with(|timers| {
            let mut table = timers.borrow_mut();
            let index = handle as usize;
            if index >= table.len() {
                table.resize_with(index + 1, || None);
            }
            table[index] = Some(TimerEntry { callback, once });
        });
        if once {
            bridge().timer_after(handle, delay_ms);
        } else {
            bridge().timer_every(handle, delay_ms);
        }
        TimerHandle { handle }
    }
}

/// 一条定时器的句柄（[`Timer::after`] / [`Timer::every`] 的返回）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TimerHandle {
    handle: u32,
}

impl TimerHandle {
    /// 原始句柄（宿主 `callbacks::on-timer` 收到的那个数；日志 / 断言用）。
    pub const fn get(self) -> u32 {
        self.handle
    }

    /// 取消这次调度（**幂等**：重复取消 / 已到点 / 卸载之后都是 no-op；回调不会再跑）。
    ///
    /// 先把回调表里这条摘掉（之后同 handle 的 `on-timer` 只记 warn），再让胶水取消宿主的调度并把
    /// 那个 `scheduled` 句柄从表里摘掉（第二次取消时表里已经没有它，什么都不做）。
    pub fn cancel(self) {
        TIMERS.with(|timers| {
            let mut table = timers.borrow_mut();
            if let Some(slot) = table.get_mut(self.handle as usize) {
                *slot = None;
            }
        });
        bridge().timer_cancel(self.handle);
    }
}

/// 一条已登记的定时器回调（下标 = 宿主 `callbacks::on-timer` 的 handle）。
struct TimerEntry {
    callback: Box<dyn Fn()>,
    /// `after`（一次）跑完即摘；`every`（周期）跑完放回表里等下一 tick。
    once: bool,
}

/// [`Ctx::log`] 的出口（debug / info / warn / error 四级）。
#[derive(Debug)]
pub struct Log<'a> {
    target: &'a str,
}

impl Log<'_> {
    /// `logs::debug`。
    pub fn debug(&self, message: &str) {
        self.emit(Level::Debug, message);
    }

    /// `logs::info`。
    pub fn info(&self, message: &str) {
        self.emit(Level::Info, message);
    }

    /// `logs::warn`。
    pub fn warn(&self, message: &str) {
        self.emit(Level::Warn, message);
    }

    /// `logs::error`。
    pub fn error(&self, message: &str) {
        self.emit(Level::Error, message);
    }

    fn emit(&self, level: Level, message: &str) {
        let line = if self.target.is_empty() {
            message.to_owned()
        } else {
            format!("{}: {message}", self.target)
        };
        bridge().log(level, &line);
    }
}

/// 一条已登记清理的句柄（[`Ctx::effect`] 的返回）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EffectHandle {
    handle: u32,
}

impl EffectHandle {
    /// 原始句柄（宿主 `effects::register` 返回的那个数；日志 / 断言用）。
    pub const fn get(self) -> u32 {
        self.handle
    }

    /// 提前注销这条清理（幂等：重复注销 / 注销后再卸载都无副作用）。
    ///
    /// **清理在这里就跑掉一次**，不是「丢掉不跑」：宿主收到 `effects::dispose(handle)` 后把那条内核
    /// effect 推到完成（方案 §5.6：disposer 里调 guest 的 `callbacks::run-effect`），于是本闭包被回调
    /// 一次并摘表；卸载时内核那条 effect 已经不在，不会重复跑。第二次 `dispose` 宿主那边已经没有这个
    /// 句柄，空操作。
    ///
    /// 注意：宿主可能把这次回调**推迟到当前 guest 调用返回之后**再跑（同一实例不许重入，§1.3.2）——
    /// 也就是 `dispose()` 返回时闭包可能还没执行，但保证恰好执行一次。
    pub fn dispose(self) {
        bridge().effect_dispose(self.handle);
    }
}

/// 宿主事件的一个载荷变体（§7.1 `event-types::event-payload` 的 guest 侧形态）。
///
/// 分支与契约一致：`HelloPing(u32)` ↔ `hello-ping`（宿主事件 `hello/ping`）、`HelloPong(String)` ↔
/// `hello-pong`（宿主事件 `hello/pong`）。SDK 的 [`Ctx::on`] / [`Ctx::emit`] 用 [`HostEvent`] 的
/// 标记类型选事件，这里只是它们的载荷载体（胶水负责与生成的 WIT 类型互转）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// 宿主事件 `hello/ping`（分支 `hello-ping`，载荷 `u32`）。
    HelloPing(u32),
    /// 宿主事件 `hello/pong`（分支 `hello-pong`，载荷 `String`）。
    HelloPong(String),
}

/// 宿主事件（§6.4 事件表在 guest 侧的对应）：事件名 + 载荷类型 + 与 [`Event`] 的互转。
///
/// 两个示例事件的标记类型是 [`HelloPing`] / [`HelloPong`]：
/// `ctx.on::<HelloPing>(|value: u32| …)` / `ctx.emit::<HelloPong>("hi".to_string())`。
pub trait HostEvent {
    /// 宿主事件名（清单 `subscribe` / `emit` 里写的那个，如 `hello/ping`）。
    const NAME: &'static str;
    /// 事件载荷类型。
    type Payload: 'static;
    /// 从载荷变体取出本事件的载荷；分支不匹配回 `None`。
    fn from_event(event: &Event) -> Option<Self::Payload>;
    /// 把本事件的载荷编成载荷变体。
    fn to_event(payload: Self::Payload) -> Event;
}

/// 宿主事件 `hello/ping`（载荷 `u32`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct HelloPing;

impl HostEvent for HelloPing {
    const NAME: &'static str = "hello/ping";
    type Payload = u32;

    fn from_event(event: &Event) -> Option<u32> {
        match event {
            Event::HelloPing(value) => Some(*value),
            Event::HelloPong(_) => None,
        }
    }

    fn to_event(payload: u32) -> Event {
        Event::HelloPing(payload)
    }
}

/// 宿主事件 `hello/pong`（载荷 `String`）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct HelloPong;

impl HostEvent for HelloPong {
    const NAME: &'static str = "hello/pong";
    type Payload = String;

    fn from_event(event: &Event) -> Option<String> {
        match event {
            Event::HelloPong(value) => Some(value.clone()),
            Event::HelloPing(_) => None,
        }
    }

    fn to_event(payload: String) -> Event {
        Event::HelloPong(payload)
    }
}

/// 配置（方案 §7.4）：宿主 entry 的原始配置值序列化成的 JSON 文本。
#[derive(Debug, Clone)]
pub struct Config {
    raw: String,
}

impl Config {
    /// 把 JSON 文本解析成作者自己的类型；失败就是 `Err(<serde 的错>)`，由 `configure` 原样回给宿主。
    pub fn parse<T: serde::de::DeserializeOwned>(&self) -> Result<T, String> {
        serde_json::from_str(&self.raw).map_err(|error| error.to_string())
    }

    /// 原始 JSON 文本（`Config::parse` 吃不下的形状时自己看）。
    pub fn raw(&self) -> &str {
        &self.raw
    }
}

/// 宿主能力桥（由 `build` 助手生成的胶水实现）：SDK 的日志与清理登记都经它落到 WIT import 上。
///
/// **默认实现是「明确报错」不是静默丢弃**：清单 `capabilities` 没声明某项能力时，胶水不实现对应
/// 方法，用到就 panic，宿主侧看到 `wasm.trap`（带这条消息），而不是悄悄没了。
pub trait Bridge {
    /// 发一条日志（`cordis:plugin/logs@0.1.0`）。
    fn log(&self, level: Level, message: &str) {
        panic!(
            "cordis-plugin-sdk: the '{}' log call needs the 'log' capability in manifest.yaml (message: {message})",
            level_name(level)
        );
    }

    /// 登记一条清理（`cordis:plugin/effects@0.1.0` 的 `register`），返回句柄。
    fn effect_register(&self, label: &str) -> u32 {
        panic!(
            "cordis-plugin-sdk: effect '{label}' needs the 'effect' capability in manifest.yaml"
        );
    }

    /// 提前注销一条清理（`cordis:plugin/effects@0.1.0` 的 `dispose`）。
    fn effect_dispose(&self, handle: u32) {
        panic!("cordis-plugin-sdk: disposing effect {handle} needs the 'effect' capability in manifest.yaml");
    }

    /// 排一次定时（`cordis:plugin/timers@0.1.0` 的 `after`）；`handle` 是本实例的回调表下标。
    fn timer_after(&self, handle: u32, delay_ms: u64) {
        panic!(
            "cordis-plugin-sdk: timer after({delay_ms}ms) (handle {handle}) needs the 'timer' capability in manifest.yaml"
        );
    }

    /// 排周期定时（`cordis:plugin/timers@0.1.0` 的 `every`）。
    fn timer_every(&self, handle: u32, period_ms: u64) {
        panic!(
            "cordis-plugin-sdk: timer every({period_ms}ms) (handle {handle}) needs the 'timer' capability in manifest.yaml"
        );
    }

    /// 取消一次调度（`cordis:plugin/timers@0.1.0` 的 `cancel`，幂等）。
    fn timer_cancel(&self, handle: u32) {
        panic!(
            "cordis-plugin-sdk: timer cancel(handle {handle}) needs the 'timer' capability in manifest.yaml"
        );
    }

    /// 发一个宿主事件（`cordis:plugin/events-in@0.1.0` 的 `emit`；清单要声明 `event` 能力）。
    fn event_emit(&self, event: &Event) -> Result<(), String> {
        panic!(
            "cordis-plugin-sdk: emitting {event:?} needs the 'event' capability in manifest.yaml"
        );
    }
}

thread_local! {
    /// 宿主能力桥（一次实例一份；`Guest::init` 里由生成的胶水装上）。
    static BRIDGE: RefCell<Option<Box<dyn Bridge>>> = const { RefCell::new(None) };
    /// 清理闭包表（下标 = 宿主 `effects::register` 返回的句柄）。
    static CLEANUPS: RefCell<Vec<Option<Box<dyn FnOnce()>>>> = const { RefCell::new(Vec::new()) };
    /// 定时器回调表（下标 = 宿主 `callbacks::on-timer` 的 handle = 本实例 `after` / `every` 的调用序号）。
    static TIMERS: RefCell<Vec<Option<TimerEntry>>> = const { RefCell::new(Vec::new()) };
    /// 下一个定时器句柄（从 0 起；与宿主按同一次调用序编号）。
    static NEXT_TIMER: Cell<u32> = const { Cell::new(0) };
    /// 事件回调表（[`Ctx::on`] 注册；宿主 `on-events::on-event` 经 [`__guest_on_event`] 分派）。
    static EVENT_HANDLERS: RefCell<Vec<Rc<dyn Fn(&Event)>>> = const { RefCell::new(Vec::new()) };
    /// 订阅窗口（激活期 `init` / `configure` / `start` 里 +1，返回时 −1）：为 0 时 [`Ctx::on`] 拒。
    static ACTIVATION_DEPTH: Cell<u32> = const { Cell::new(0) };
    /// 插件本体（第一次生命周期回调时用 `P::default()` 建；四个阶段都经它分派）。
    static PLUGIN: RefCell<Option<Box<dyn Plugin>>> = const { RefCell::new(None) };
}

/// 借出当前的宿主能力桥（还没装就报错：生命周期回调必须先走 `init`）。
fn bridge() -> BridgeGuard {
    BridgeGuard
}

/// `bridge()` 的落点：借用 `BRIDGE` 里的桥（借用期间不许再进一次——桥本身不回调 SDK）。
struct BridgeGuard;

impl BridgeGuard {
    fn with<R>(&self, f: impl FnOnce(&dyn Bridge) -> R) -> R {
        BRIDGE.with(|slot| {
            let borrow = slot.borrow();
            let Some(bridge) = borrow.as_ref() else {
                panic!(
                    "cordis-plugin-sdk: the host bridge is not installed yet (lifecycle must start with 'init')"
                );
            };
            f(bridge.as_ref())
        })
    }

    fn log(&self, level: Level, message: &str) {
        self.with(|bridge| bridge.log(level, message));
    }

    fn effect_register(&self, label: &str) -> u32 {
        self.with(|bridge| bridge.effect_register(label))
    }

    fn effect_dispose(&self, handle: u32) {
        self.with(|bridge| bridge.effect_dispose(handle));
    }

    fn timer_after(&self, handle: u32, delay_ms: u64) {
        self.with(|bridge| bridge.timer_after(handle, delay_ms));
    }

    fn timer_every(&self, handle: u32, period_ms: u64) {
        self.with(|bridge| bridge.timer_every(handle, period_ms));
    }

    fn timer_cancel(&self, handle: u32) {
        self.with(|bridge| bridge.timer_cancel(handle));
    }

    fn event_emit(&self, event: &Event) -> Result<(), String> {
        self.with(|bridge| bridge.event_emit(event))
    }
}

/// 装宿主能力桥（生成的胶水在 `lifecycle::init` 里调一次）。**不是稳定 API**。
#[doc(hidden)]
pub fn __install_bridge(bridge: Box<dyn Bridge>) {
    BRIDGE.with(|slot| {
        *slot.borrow_mut() = Some(bridge);
    });
}

/// 取出插件本体跑一段（第一次跑时用 `P::default()` 建）。
///
/// 跑的时候插件本体**暂时离开** `PLUGIN` 槽：插件代码里会调 `ctx.effect` / `ctx.log` 回到 SDK 这边，
/// 不能让 `RefCell` 的借用跨进插件代码。
fn with_plugin<P, R>(f: impl FnOnce(&mut dyn Plugin) -> R) -> R
where
    P: Plugin + Default + 'static,
{
    let mut plugin: Box<dyn Plugin> = PLUGIN.with(|slot| {
        slot.borrow_mut()
            .take()
            .unwrap_or_else(|| Box::new(P::default()))
    });
    let out = f(plugin.as_mut());
    PLUGIN.with(|slot| {
        *slot.borrow_mut() = Some(plugin);
    });
    out
}

/// `lifecycle::init` 的分派（生成的胶水调用）。**不是稳定 API**。
#[doc(hidden)]
pub fn __guest_init<P>()
where
    P: Plugin + Default + 'static,
{
    let _activation = ActivationGuard::enter();
    let ctx = Ctx;
    with_plugin::<P, _>(|plugin| plugin.init(&ctx));
}

/// 激活期窗口的守卫：`init` / `configure` / `start` 各开一层，离开时 −1（panic 也 −1）。
struct ActivationGuard;

impl ActivationGuard {
    fn enter() -> Self {
        ACTIVATION_DEPTH.with(|depth| depth.set(depth.get() + 1));
        Self
    }
}

impl Drop for ActivationGuard {
    fn drop(&mut self) {
        ACTIVATION_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// 注册一条事件回调（[`Ctx::on`] 的落点）：只在激活期受理；运行期返回「需重新激活」的错误。
///
/// **运行期不做动态订阅**（§8.3）：订阅是静态的（清单 `subscribe` + 激活时宿主挂 hook），要加事件得
/// 改清单并重新激活。这里返回错误串、不 panic（调用方把它当普通 `Result` 处理）。
fn register_event_handler<E: HostEvent>(
    handler: impl Fn(E::Payload) + 'static,
) -> Result<(), String> {
    if ACTIVATION_DEPTH.with(Cell::get) == 0 {
        return Err(format!(
            "cordis-plugin-sdk: subscribing to `{}` at runtime is not supported (static subscription only): add it to the manifest `subscribe` list and reactivate the plugin",
            E::NAME
        ));
    }
    EVENT_HANDLERS.with(|handlers| {
        handlers.borrow_mut().push(Rc::new(move |event: &Event| {
            if let Some(payload) = E::from_event(event) {
                handler(payload);
            }
        }));
    });
    Ok(())
}

/// `on-events::on-event` 的分派（生成的胶水调用）：把宿主事件投给 [`Ctx::on`] 注册过的回调。
///
/// **回调调用期间不持表借用**（回调里可以再发事件 / 打日志 / 改表）；没注册任何回调时静默（清单
/// `subscribe` 是宿主侧的事实，guest 这边只是没接）。**不是稳定 API**。
#[doc(hidden)]
pub fn __guest_on_event(event: Event) {
    let handlers: Vec<Rc<dyn Fn(&Event)>> =
        EVENT_HANDLERS.with(|handlers| handlers.borrow().clone());
    for handler in handlers {
        handler(&event);
    }
}

/// `lifecycle::configure` 的分派（生成的胶水调用）。**不是稳定 API**。
#[doc(hidden)]
pub fn __guest_configure<P>(config_json: &str) -> Result<(), String>
where
    P: Plugin + Default + 'static,
{
    let _activation = ActivationGuard::enter();
    let ctx = Ctx;
    let config = Config {
        raw: config_json.to_owned(),
    };
    with_plugin::<P, _>(|plugin| plugin.configure(&ctx, config))
}

/// `lifecycle::start` 的分派（生成的胶水调用）。**不是稳定 API**。
#[doc(hidden)]
pub fn __guest_start<P>() -> Result<(), String>
where
    P: Plugin + Default + 'static,
{
    let _activation = ActivationGuard::enter();
    let ctx = Ctx;
    with_plugin::<P, _>(|plugin| plugin.start(&ctx))
}

/// `lifecycle::stop` 的分派（生成的胶水调用）。**不是稳定 API**。
#[doc(hidden)]
pub fn __guest_stop<P>()
where
    P: Plugin + Default + 'static,
{
    let ctx = Ctx;
    with_plugin::<P, _>(|plugin| plugin.stop(&ctx));
}

/// `callbacks::run-effect` 的分派（生成的胶水调用）：跑第 handle 条清理（跑完即摘，幂等）。
/// **不是稳定 API**。
#[doc(hidden)]
pub fn __guest_run_effect(handle: u32) {
    let cleanup = CLEANUPS.with(|cleanups| {
        cleanups
            .borrow_mut()
            .get_mut(handle as usize)
            .and_then(Option::take)
    });
    match cleanup {
        Some(cleanup) => cleanup(),
        None => {
            // 幂等：已经跑过 / 没登记过 / 已被提前注销 —— 记一条 warn，不 panic（不打断其余清理）。
            bridge().log(
                Level::Warn,
                &format!("cordis-plugin-sdk: run-effect({handle}) has no registered cleanup"),
            );
        }
    }
}

/// `callbacks::on-timer` 的分派（生成的胶水调用）：跑第 handle 条定时器回调（W-13）。
///
/// **回调调用期间不持表借用**（回调里可以再排期 / 取消 / 打日志）；`after` 跑完即摘（同时经
/// `bridge().timer_cancel(handle)` 把宿主侧 / 胶水表里那条 `scheduled` 句柄一起收掉，**不是**留着
/// 等卸载），`every` 跑完放回表里等下一 tick。
///
/// **回调 trap（评审 major 1）**：表项在调用**之前**就 `take` 出来了，所以回调 trap 走不到「放回」
/// 那一步 —— 该 handle 不再留在回调表里（下次同 handle 的 `on-timer` 只记一条 warn），宿主那边
/// `fire_timer` 也会把该 handle 摘表并取消 `TimerPort` 上的调度，两边同口径：不再往一个已经故障的
/// 实例每个周期重打。没有这条回调（已取消 / 已到点 / 没登记）记一条 warn，不 panic。
/// **不是稳定 API**。
#[doc(hidden)]
pub fn __guest_on_timer(handle: u32) {
    let entry = TIMERS.with(|timers| {
        timers
            .borrow_mut()
            .get_mut(handle as usize)
            .and_then(Option::take)
    });
    match entry {
        Some(entry) => {
            (entry.callback)();
            if entry.once {
                // 一次性的已经到点：把宿主句柄表 / 调度与胶水表里的 `scheduled` 一起收掉（幂等）。
                bridge().timer_cancel(handle);
            } else {
                TIMERS.with(|timers| {
                    let mut table = timers.borrow_mut();
                    let index = handle as usize;
                    if index >= table.len() {
                        table.resize_with(index + 1, || None);
                    }
                    table[index] = Some(entry);
                });
            }
        }
        None => {
            bridge().log(
                Level::Warn,
                &format!("cordis-plugin-sdk: on-timer({handle}) has no registered callback"),
            );
        }
    }
}

/// 把插件的四个阶段接到 `cordis:plugin` 的导出上（方案 §7.1 / §7.4）。
///
/// 用法：`cordis_plugin_sdk::export_plugin!(Hello);` —— 展开成「`build.rs` 生成的胶水进本 crate」：
/// 胶水里有 `wit_bindgen::generate!` 的绑定、`lifecycle` / `callbacks` 两个导出实现与 `export!`。
/// 一处调用，一次生成。
///
/// 注意：展开里出现的 `__CordisPlugin` 类型别名是本宏定义的，胶水用它建插件本体
/// （`P: Plugin + Default`）。
#[macro_export]
macro_rules! export_plugin {
    ($ty:ty) => {
        #[allow(dead_code)]
        type __CordisPlugin = $ty;
        include!(concat!(env!("OUT_DIR"), "/cordis_plugin_glue.rs"));
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::rc::Rc;

    /// 测试用桥：只记 warn 日志；定时器的三个 import 空实现（不碰宿主）。
    struct TestBridge {
        warns: Rc<RefCell<Vec<String>>>,
    }

    impl Bridge for TestBridge {
        fn log(&self, level: Level, message: &str) {
            if level == Level::Warn {
                self.warns.borrow_mut().push(message.to_owned());
            }
        }

        fn timer_after(&self, _handle: u32, _delay_ms: u64) {}

        fn timer_every(&self, _handle: u32, _period_ms: u64) {}

        fn timer_cancel(&self, _handle: u32) {}
    }

    /// 评审 major 1 ④：周期回调 trap 之后，SDK 的回调表里那个 handle 不再留着（表项在调用**之前**
    /// 就 take 出来跑，trap 走不到「放回」那一步；宿主也在 fire_timer 里把该 handle 摘表 + 取消调度），
    /// 之后同 handle 的 on-timer 只记一条 warn，不再跑回调。
    ///
    /// 这是一条**回归守卫**（a631c4e 的 take-在前 写法本来就满足「不放回」，所以这条在改前也是绿的）：
    /// 若有人把 __guest_on_timer 改成「先跑回调、跑完统一放回」的写法，回调 panic 被 catch_unwind
    /// 抓住后表项还在（left == true），这条用例就红。
    #[test]
    fn trapped_timer_callback_is_not_put_back_in_the_table() {
        let warns: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        __install_bridge(Box::new(TestBridge {
            warns: Rc::clone(&warns),
        }));

        let handle = Ctx
            .timer()
            .every(100, || panic!("timer callback trapped on purpose"));
        assert_eq!(handle.get(), 0, "第一个定时器的 handle 是 0");

        // 周期回调 panic（wasm 里就是一次 trap）：表项在调用前已经 take 出来，走不到「放回」。
        let outcome = catch_unwind(AssertUnwindSafe(|| __guest_on_timer(0)));
        assert!(outcome.is_err(), "回调 panic 要被看见");
        let left = TIMERS.with(|timers| {
            timers
                .borrow()
                .get(0)
                .map(|slot| slot.is_some())
                .unwrap_or(false)
        });
        assert!(!left, "trap 的 handle 不再留在回调表里（every 也不会放回）");

        // 之后同 handle 的 on-timer：只记一条 warn，不再跑回调。
        __guest_on_timer(0);
        let warnings = warns.borrow();
        assert_eq!(warnings.len(), 1, "只记一条 warn：{warnings:?}");
        assert!(warnings[0].contains("on-timer(0)"), "{warnings:?}");
    }

    /// 事件面（T7）：激活期 `Ctx::on` 受理、运行期被拒（需重新激活）；宿主 `on-event` 按分支分派；
    /// `Ctx::emit` 走桥（`Bridge::event_emit` 记下发出的事件）。
    #[test]
    fn event_handlers_dispatch_by_variant_and_runtime_subscribe_is_rejected() {
        struct EventBridge {
            emitted: Rc<RefCell<Vec<Event>>>,
            warns: Rc<RefCell<Vec<String>>>,
        }

        impl Bridge for EventBridge {
            fn log(&self, level: Level, message: &str) {
                if level == Level::Warn {
                    self.warns.borrow_mut().push(message.to_owned());
                }
            }

            fn event_emit(&self, event: &Event) -> Result<(), String> {
                self.emitted.borrow_mut().push(event.clone());
                Ok(())
            }
        }

        // 干净的事件状态（同线程里别的用例可能注册过回调）。
        EVENT_HANDLERS.with(|handlers| handlers.borrow_mut().clear());
        let emitted: Rc<RefCell<Vec<Event>>> = Rc::new(RefCell::new(Vec::new()));
        __install_bridge(Box::new(EventBridge {
            emitted: Rc::clone(&emitted),
            warns: Rc::new(RefCell::new(Vec::new())),
        }));

        // 运行期（不在激活窗口里）订阅 → Err（需重新激活）。
        let error = Ctx
            .on::<HelloPing>(|_| {})
            .expect_err("运行期订阅要拒（不做运行期动态订阅）");
        assert!(error.contains("reactivate the plugin"), "{error}");
        assert!(error.contains("hello/ping"), "{error}");
        assert!(
            EVENT_HANDLERS.with(|handlers| handlers.borrow().is_empty()),
            "被拒的订阅不进回调表"
        );

        // 激活窗口里（`__guest_init` 的分派）订阅 → 受理；handler 收到 ping 就发一条 pong。
        #[derive(Default)]
        struct Subscriber;
        impl Plugin for Subscriber {
            fn init(&mut self, ctx: &Ctx) {
                let ctx = *ctx;
                ctx.on::<HelloPing>(move |value: u32| {
                    let _ = ctx.emit::<HelloPong>(format!("got-{value}"));
                })
                .expect("激活期订阅要受理");
            }

            fn start(&mut self, _ctx: &Ctx) -> Result<(), String> {
                Ok(())
            }
        }
        __guest_init::<Subscriber>();
        assert_eq!(
            EVENT_HANDLERS.with(|handlers| handlers.borrow().len()),
            1,
            "激活期订阅登记进回调表"
        );

        // 分支不匹配不触发 handler。
        __guest_on_event(Event::HelloPong("ignored".to_string()));
        assert!(emitted.borrow().is_empty(), "pong 不触发 ping 的 handler");

        // 宿主 on-event(hello/ping 7) → handler 经 `Ctx::emit` 发一条 hello/pong。
        __guest_on_event(Event::HelloPing(7));
        assert_eq!(
            *emitted.borrow(),
            vec![Event::HelloPong("got-7".to_string())],
            "ping 的 handler 发出了一条 pong"
        );

        // 激活窗口之外（`__guest_init` 返回之后）再订阅 → 又被拒。
        let error = Ctx.on::<HelloPong>(|_| {}).expect_err("激活结束后订阅要拒");
        assert!(error.contains("hello/pong"), "{error}");
        assert_eq!(
            EVENT_HANDLERS.with(|handlers| handlers.borrow().len()),
            1,
            "被拒的订阅没有登记"
        );
    }
}
