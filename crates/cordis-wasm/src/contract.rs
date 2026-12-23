//! 宿主侧契约（§6.4 / §7.3）：宿主事件表 + `TimerPort` + 宿主接口表（固定的四个能力接口）。
//!
//! 【两层表怎么分】`cordis-wasm` 内置的宿主接口表（[`crate::HOST_INTERFACES`]：log / timer /
//! effect / event 四个接口）**由宿主构建期固化**，不在 `Contract` 里重复一份；`Contract` 装的是
//! 宿主自己给的两样东西：**事件表**（[`HostEvent`]，用 [`crate::bind_event!`] 生成后登记）与
//! **定时器端口**（[`TimerPort`]）。契约版本是常量 [`crate::CONTRACT_VERSION`]。
//!
//! 服务接口绑定表（§6.4 的「可选」那张，V1.1 / T5）：接口全名 → 类型化代理的绑定（[`ServiceBinding`]）。
//! 表为空时所有服务接口都按「宿主不认识」处理（本卡一律拒，动态桥在 T6）。

use std::collections::BTreeMap;
use std::fmt;
use std::rc::Rc;

use crate::capability::{host_interface, HostInterface, HOST_INTERFACES};
use crate::event::HostEvent;
use crate::service::ServiceBinding;
use crate::timer::TimerPort;

/// `Contract` 的构造器：先登记事件表与定时器端口，再 [`ContractBuilder::build`]。
///
/// 同名事件后者覆盖（事件表按名字作键）；不登记事件表就是空表（那时清单里任何 `subscribe` /
/// `emit` 都会以 `wasm.interface_missing` 被拒，因为名字不在宿主事件表里）。
#[derive(Default)]
pub struct ContractBuilder {
    events: Vec<HostEvent>,
    timer: Option<Rc<dyn TimerPort>>,
    services: Vec<ServiceBinding>,
}

impl fmt::Debug for ContractBuilder {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ContractBuilder")
            .field("events", &self.events)
            .field("has_timer", &self.timer.is_some())
            .field("services", &self.services)
            .finish()
    }
}

impl ContractBuilder {
    /// 空构造器。
    pub fn new() -> Self {
        Self::default()
    }

    /// 登记一个宿主事件（[`HostEvent`]，常由 [`crate::bind_event!`] 生成）。
    #[must_use]
    pub fn event(mut self, event: HostEvent) -> Self {
        self.events.push(event);
        self
    }

    /// 登记一批宿主事件。
    #[must_use]
    pub fn events(mut self, events: impl IntoIterator<Item = HostEvent>) -> Self {
        self.events.extend(events);
        self
    }

    /// 注入定时器端口（宿主用 M3 的 `TimerService` 实现：[`crate::TimerServicePort`]；测试可用手控端口）。
    #[must_use]
    pub fn timer(mut self, port: Rc<dyn TimerPort>) -> Self {
        self.timer = Some(port);
        self
    }

    /// 登记服务接口绑定表的一行（§6.4 的第二张表；`bind_service!` 生成的那个常量）。
    ///
    /// 同一个接口全名后者覆盖（表按接口全名作键）。
    #[must_use]
    pub fn service(mut self, binding: ServiceBinding) -> Self {
        self.services.push(binding);
        self
    }

    /// 登记一批服务接口绑定。
    #[must_use]
    pub fn services(mut self, bindings: impl IntoIterator<Item = ServiceBinding>) -> Self {
        self.services.extend(bindings);
        self
    }

    /// 收尾成 [`Contract`]。
    pub fn build(self) -> Contract {
        let mut events = BTreeMap::new();
        for event in self.events {
            events.insert(event.name, event);
        }
        let mut services = BTreeMap::new();
        for binding in self.services {
            services.insert(binding.name, binding);
        }
        Contract {
            events,
            timer: self.timer,
            services,
        }
    }
}

/// 宿主侧契约（§7.3）：事件表 + 定时器端口。
///
/// 用 [`Contract::builder`] 构造；[`crate::WasmHost::resolver`] 与 [`crate::WasmHost::factory`] 吃
/// 一个 `Rc<Contract>`。宿主接口表（四个能力接口）是内置常量（[`crate::HOST_INTERFACES`]），
/// 经 [`Contract::host_interface`] / [`Contract::host_interfaces`] 观察。
#[derive(Clone)]
pub struct Contract {
    events: BTreeMap<&'static str, HostEvent>,
    timer: Option<Rc<dyn TimerPort>>,
    services: BTreeMap<&'static str, ServiceBinding>,
}

impl fmt::Debug for Contract {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Contract")
            .field("events", &self.events.values().collect::<Vec<_>>())
            .field("has_timer", &self.timer.is_some())
            .field("services", &self.services)
            .finish()
    }
}

impl Default for Contract {
    fn default() -> Self {
        Self::builder().build()
    }
}

impl Contract {
    /// 空契约的构造器。
    pub fn builder() -> ContractBuilder {
        ContractBuilder::new()
    }

    /// 按事件名查宿主事件表（清单 `subscribe` / `emit` 的校验用，§8.1 第 2 步 ②）。
    pub fn event(&self, name: &str) -> Option<HostEvent> {
        self.events.get(name).copied()
    }

    /// 按**变体分支名**查事件表（guest → 宿主：`events-in::emit` 收到的是 `event-payload` 的一个分支，
    /// 要把它换回宿主事件与载荷类型，§8.3 / §7.1）。
    ///
    /// **只在唯一绑定时回 `Some`**：两行及以上绑到同一个变体分支是宿主把事件表配错了（minor 1）——这里
    /// 不再静默取字典序第一行（修前那写法会把事件按名字顺序悄悄派给其中一行）；`None` 同时表示「没这一行」
    /// 与「有歧义」，调用方要区分就调 [`Contract::events_for_variant`]（适配器的 `events-in::emit` 就是这么
    /// 干的：0 行 → `wasm.interface_missing`，>1 行 → `internal` 的歧义错误串）。
    pub fn event_by_variant(&self, variant: &str) -> Option<HostEvent> {
        match self.events_for_variant(variant).as_slice() {
            [event] => Some(*event),
            _ => None,
        }
    }

    /// 绑到某个**变体分支**的所有事件表行（按事件名字典序；0 行 = 没这一行，1 行 = 唯一，>1 行 = 歧义）。
    ///
    /// 事件表按名字作键、不按分支作键（§6.4：名字归宿主），所以「同一分支被两行绑上」只能在这里看出来；
    /// 契约要求每个 `event-payload` 分支**恰好**被一行绑（`bind_event!` 照契约分支写就满足）。
    pub fn events_for_variant(&self, variant: &str) -> Vec<HostEvent> {
        self.events
            .values()
            .filter(|event| event.variant == variant)
            .copied()
            .collect()
    }

    /// 事件表的所有行（按事件名字典序）。
    pub fn events(&self) -> impl Iterator<Item = HostEvent> + '_ {
        self.events.values().copied()
    }

    /// 宿主注入的定时器端口；没注入回 `None`（适配器要在备齐端口后才能绑 `timers`）。
    pub fn timer_port(&self) -> Option<Rc<dyn TimerPort>> {
        self.timer.clone()
    }

    /// 按接口全名（含版本）查服务接口绑定表（§6.4 的第二张表）；宿主不认识回 `None`（走动态桥，T6）。
    pub fn service_binding(&self, name: &str) -> Option<ServiceBinding> {
        self.services.get(name).copied()
    }

    /// 服务接口绑定表的所有行（按接口全名字典序）。
    pub fn service_bindings(&self) -> impl Iterator<Item = ServiceBinding> + '_ {
        self.services.values().copied()
    }

    /// 宿主接口表（固定的四个能力接口）。
    pub fn host_interfaces(&self) -> &'static [HostInterface] {
        &HOST_INTERFACES
    }

    /// 按接口全名（含版本）查宿主接口表；宿主不认识回 `None`。
    pub fn host_interface(&self, name: &str) -> Option<HostInterface> {
        host_interface(name)
    }

    /// 宿主支持的契约版本（[`crate::CONTRACT_VERSION`]）。
    pub fn contract_version(&self) -> &'static str {
        crate::CONTRACT_VERSION
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capability::Capability;

    /// 事件表：`bind_event!` 生成的常量登记后能按名字查回（名字与变体分支都对得上）。
    #[test]
    fn event_table_indexes_bound_events_by_name() {
        crate::bind_event!(HELLO_PING: "hello/ping" => "hello-ping");
        crate::bind_event!(HELLO_PONG: "hello/pong" => "hello-pong");
        let contract = Contract::builder()
            .event(HELLO_PING)
            .event(HELLO_PONG)
            .build();
        assert_eq!(
            contract.event("hello/ping"),
            Some(HostEvent::new("hello/ping", "hello-ping"))
        );
        assert_eq!(
            contract.event("hello/pong"),
            Some(HostEvent::new("hello/pong", "hello-pong"))
        );
        assert_eq!(contract.event("hello/other"), None);
        assert_eq!(contract.events().count(), 2);
    }

    /// 宿主接口表是内置的四行（log / timer / effect / event），按全名精确查。
    #[test]
    fn host_interface_table_is_built_in() {
        let contract = Contract::default();
        assert_eq!(contract.host_interfaces().len(), 4);
        assert_eq!(contract.contract_version(), "0.1.0");
        for cap in Capability::ALL {
            let iface = contract
                .host_interface(cap.interface_name())
                .expect("四个能力接口都要在表里");
            assert_eq!(iface.capability, cap);
        }
        assert_eq!(contract.host_interface("cordis:plugin/unknown@0.1.0"), None);
        assert!(contract.timer_port().is_none());
    }

    /// minor 1：**两行绑到同一个变体分支时不再静默取字典序第一行** —— `event_by_variant` 回 `None`，
    /// 要区分「没这一行」与「有歧义」得看 `events_for_variant`（修前：`event_by_variant("hello-ping")`
    /// 会回事件名字典序第一行，把事件悄悄派给那一行）。
    #[test]
    fn duplicate_variants_are_not_silently_resolved() {
        crate::bind_event!(ZAP: "hello/zap" => "hello-ping": u32);
        crate::bind_event!(PING: "hello/ping" => "hello-ping": u32);
        crate::bind_event!(PONG: "hello/pong" => "hello-pong": String);
        let contract = Contract::builder()
            .event(ZAP)
            .event(PING)
            .event(PONG)
            .build();

        assert_eq!(
            contract.event_by_variant("hello-ping"),
            None,
            "两行绑同一分支是歧义，不静默挑一行"
        );
        let ambiguous: Vec<&'static str> = contract
            .events_for_variant("hello-ping")
            .into_iter()
            .map(|event| event.name)
            .collect();
        assert_eq!(
            ambiguous,
            vec!["hello/ping", "hello/zap"],
            "歧义候选按事件名字典序"
        );
        assert_eq!(
            contract
                .event_by_variant("hello-pong")
                .map(|event| event.name),
            Some("hello/pong"),
            "唯一绑定的分支照常查回"
        );
        assert!(contract.events_for_variant("hello-other").is_empty());
    }
}
