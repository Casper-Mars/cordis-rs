//! 十个内置事件（K9、§7.2）：事件名与参数形状是外部契约（插件 ABI），改名等于改契约。
//!
//! | 事件 | 形态 | M1 的触发点 |
//! | --- | --- | --- |
//! | `internal/plugin` | plain | 子 fiber 激活前（PENDING 视图）、teardown（disposed 视图）—— §8.1 / §8.3 已接 |
//! | `internal/status` | plain | fiber 状态变化（带 fiber 与旧状态）—— §10.2 已接 |
//! | `internal/service` | plain | 服务表变化（provide / 退役）后的 notify，按隔离标签过滤监听者 —— 已接 |
//! | `internal/update` | waterfall | `Fiber::update` 的 per-fiber hook 链（不调 `next` 即保留实例）—— 已接 |
//! | `internal/commit` | plain | `Fiber::update` 落原始值之前 —— 已接 |
//! | `internal/config` | waterfall | 配置解析（K10：激活时按 raw 解析 + 已挂上依赖的 `Fiber::update` 候选解析；未激活 update 不解析）—— 已接 |
//! | `internal/get` | waterfall | **只建派发点**（Proxy 形态不搬，见 K15） |
//! | `internal/set` | waterfall | **只建派发点**（同上） |
//! | `internal/listener` | bail | **只建派发点**（可替换注册的落地在 M2 的 loader） |
//! | `internal/dispatch` | plain | 每次**非 internal** 事件派发之前（`internal/*` 不触发它）—— 已接 |
//!
//! 上面标「只建派发点」的四个只有描述符与形状（名字、参数、形态），触发点留给后续里程碑；
//! 那四个的返回值形状先留白（`R = ()`：不调 `next` / 返回 `Some` 表示否决），替换语义随触发点一起补。
//!
//! 没有 JS 的 `thisArg`：派发的作用域是显式的 `EventScope`（D-M1-07）。

use std::rc::Rc;

use serde_json::Value;

use crate::event::{Event, HookForm};
use crate::fiber::{Fiber, FiberState};

/// `internal/plugin` 的两种视图（§8.1 / §8.3）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginPhase {
    /// 子 fiber 已建、**尚未激活**：此时子 fiber 是 PENDING 视图（§8.1 第 2 步）。
    Pending,
    /// teardown：fiber 已经 dispose（§8.3 第 1 步）。
    Disposed,
}

impl PluginPhase {
    /// 视图名（`pending` / `disposed`，进日志与诊断）。
    pub fn as_str(self) -> &'static str {
        match self {
            PluginPhase::Pending => "pending",
            PluginPhase::Disposed => "disposed",
        }
    }
}

/// `internal/plugin` 的 payload（K9）。
#[derive(Clone, Debug)]
pub struct PluginEvent {
    fiber: Fiber,
    phase: PluginPhase,
    config: Value,
}

impl PluginEvent {
    /// 造一条插件事件（内核在发布与 teardown 时用；测试与工具也可以直接造）。
    pub fn new(fiber: Fiber, phase: PluginPhase, config: Value) -> Self {
        Self {
            fiber,
            phase,
            config,
        }
    }

    /// 事件的子 fiber（PENDING 视图是未激活的子 fiber，disposed 视图是刚 dispose 的那个）。
    pub fn fiber(&self) -> Fiber {
        self.fiber.clone()
    }

    /// 视图（激活前 / teardown）。
    pub fn phase(&self) -> PluginPhase {
        self.phase
    }

    /// 配置原文（M1 里是 `Fiber::config_raw`：没有 loader 之前恒为 `Value::Null`）。
    pub fn config(&self) -> &Value {
        &self.config
    }
}

/// `internal/status` 的 payload（§10.2：带 fiber 与旧状态；新状态读 `Fiber::state`）。
#[derive(Clone, Debug)]
pub struct StatusEvent {
    fiber: Fiber,
    old_state: FiberState,
}

impl StatusEvent {
    /// 造一条状态变化通知（内核用；测试与工具也可以直接造）。
    pub fn new(fiber: Fiber, old_state: FiberState) -> Self {
        Self { fiber, old_state }
    }

    /// 状态变了的那条 fiber。
    pub fn fiber(&self) -> Fiber {
        self.fiber.clone()
    }

    /// 变化之前的状态。
    pub fn old_state(&self) -> FiberState {
        self.old_state
    }
}

/// `internal/service` 的 payload（K2、K9）。
#[derive(Clone, Debug)]
pub struct ServiceEvent {
    name: Rc<str>,
}

impl ServiceEvent {
    /// 造一条服务通知（内核在 provide / 退役的 notify 里发；测试与工具也可以直接造）。
    pub fn new(name: Rc<str>) -> Self {
        Self { name }
    }

    /// 服务名。
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// `internal/update` waterfall 的结果（K9）：**不调用 `next` 即表示保留实例**。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateDecision {
    /// 继续：落原始值并重挂（终端的 `next()` 返回它）。
    Apply,
    /// 保留实例：不重挂（监听者不调 `next` 直接返回它）。
    Retain,
}

/// `internal/update` 的 payload（K9）：一次配置更新请求。
#[derive(Clone, Debug)]
pub struct UpdateEvent {
    fiber: Fiber,
    config: Value,
}

impl UpdateEvent {
    /// 造一条更新请求（内核用；测试与工具也可以直接造）。
    pub fn new(fiber: Fiber, config: Value) -> Self {
        Self { fiber, config }
    }

    /// 被更新的 fiber。
    pub fn fiber(&self) -> Fiber {
        self.fiber.clone()
    }

    /// 候选配置原文。
    pub fn config(&self) -> &Value {
        &self.config
    }
}

/// `internal/commit` 的 payload（K10）：把原始配置落进 `Fiber::config_raw`。
#[derive(Clone, Debug)]
pub struct CommitEvent {
    fiber: Fiber,
    raw: Value,
}

impl CommitEvent {
    /// 造一条原始值落地通知（内核用；测试与工具也可以直接造）。
    pub fn new(fiber: Fiber, raw: Value) -> Self {
        Self { fiber, raw }
    }

    /// 落原始值的那条 fiber。
    pub fn fiber(&self) -> Fiber {
        self.fiber.clone()
    }

    /// 要落进去的原始配置。
    pub fn raw(&self) -> &Value {
        &self.raw
    }
}

/// `internal/config` 的 payload（K10）：解析并校验候选配置。
#[derive(Clone, Debug)]
pub struct ConfigEvent {
    fiber: Fiber,
    raw: Value,
}

impl ConfigEvent {
    /// 造一条配置解析请求（内核用；测试与工具也可以直接造）。
    pub fn new(fiber: Fiber, raw: Value) -> Self {
        Self { fiber, raw }
    }

    /// 解析配置的那条 fiber。
    pub fn fiber(&self) -> Fiber {
        self.fiber.clone()
    }

    /// 候选配置原文（waterfall 的返回值是解析后的原文，交给 `Config::validate`）。
    pub fn raw(&self) -> &Value {
        &self.raw
    }
}

/// `internal/get` 的 payload：按名字取值（M1 只建派发点）。
#[derive(Clone, Debug)]
pub struct GetEvent {
    name: Rc<str>,
}

impl GetEvent {
    /// 造一条取值请求。
    pub fn new(name: Rc<str>) -> Self {
        Self { name }
    }

    /// 取的名字。
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// `internal/set` 的 payload：按名字写值（M1 只建派发点）。
#[derive(Clone, Debug)]
pub struct SetEvent {
    name: Rc<str>,
}

impl SetEvent {
    /// 造一条写值请求。
    pub fn new(name: Rc<str>) -> Self {
        Self { name }
    }

    /// 写的名字。
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// `internal/listener` 的 payload：一次监听注册（bail，可替换注册；M1 只建派发点）。
#[derive(Clone, Debug)]
pub struct ListenerEvent {
    name: &'static str,
    form: HookForm,
    once: bool,
    global: bool,
}

impl ListenerEvent {
    /// 造一条监听注册通知（触发点留给 M2 的 loader）。
    pub fn new(name: &'static str, form: HookForm, once: bool, global: bool) -> Self {
        Self {
            name,
            form,
            once,
            global,
        }
    }

    /// 被注册的事件名。
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// 监听形态（`plain` / `query` / `waterfall`）。
    pub fn form(&self) -> HookForm {
        self.form
    }

    /// 是否一次性监听。
    pub fn once(&self) -> bool {
        self.once
    }

    /// 是否绕过作用域过滤的全局监听。
    pub fn global(&self) -> bool {
        self.global
    }
}

/// `internal/dispatch` 的 payload：一次**非 internal** 事件的派发（K9）。
#[derive(Clone, Debug)]
pub struct DispatchEvent {
    name: &'static str,
}

impl DispatchEvent {
    /// 造一条派发通知（内核用；测试与工具也可以直接造）。
    pub fn new(name: &'static str) -> Self {
        Self { name }
    }

    /// 被派发的事件名（一定是非 `internal/*`）。
    pub fn name(&self) -> &'static str {
        self.name
    }
}

/// `internal/plugin`（plain）：子 fiber 激活前与 teardown。
pub fn plugin() -> Event<PluginEvent> {
    Event::new("internal/plugin")
}

/// `internal/status`（plain）：fiber 状态变化（带旧状态）。
pub fn status() -> Event<StatusEvent> {
    Event::new("internal/status")
}

/// `internal/service`（plain）：服务通知（触发点是服务表的 provide / 退役 / notify）。
pub fn service() -> Event<ServiceEvent> {
    Event::new("internal/service")
}

/// `internal/update`（waterfall）：配置更新的 per-fiber hook 链，不调 `next` 即保留实例。
pub fn update() -> Event<UpdateEvent> {
    Event::new("internal/update")
}

/// `internal/commit`（plain）：原始配置落地。
pub fn commit() -> Event<CommitEvent> {
    Event::new("internal/commit")
}

/// `internal/config`（waterfall）：解析并校验候选配置。
pub fn config() -> Event<ConfigEvent> {
    Event::new("internal/config")
}

/// `internal/get`（waterfall）：按名字取值（M1 只建派发点）。
pub fn get() -> Event<GetEvent> {
    Event::new("internal/get")
}

/// `internal/set`（waterfall）：按名字写值（M1 只建派发点）。
pub fn set() -> Event<SetEvent> {
    Event::new("internal/set")
}

/// `internal/listener`（bail）：监听注册可被替换（M1 只建派发点）。
pub fn listener() -> Event<ListenerEvent> {
    Event::new("internal/listener")
}

/// `internal/dispatch`（plain）：每次非 internal 事件派发之前（`internal/*` 不触发它）。
pub fn dispatch() -> Event<DispatchEvent> {
    Event::new("internal/dispatch")
}
