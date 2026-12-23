//! 能力表与宿主接口表（M4 方案 §5.4 / §6.4）。
//!
//! **能力**（清单 `capabilities` 里的四个词）：`log` / `timer` / `effect` / `event`。
//! **宿主接口**（组件 import 的 `cordis:plugin` 包里的四个接口，按契约版本 `@0.1.0` 定全名）：
//! `logs` / `timers` / `effects` / `events-in`。接口 → 能力的对应关系只有这一份
//! （清单的 `capabilities` 覆盖组件的每个**宿主** import 就是按它查的，§6.1 / §8.1）。
//!
//! 宿主不认识的**宿主**接口（`cordis:plugin/` 前缀但不在表里）→ `wasm.interface_missing`；
//! 其它包的接口是**服务接口**，不在宿主表里（v1.1 起从组件 import / export 类型推导，§6.1）。

/// 契约包名（§7.1）：`cordis:plugin`。
pub const CONTRACT_PACKAGE: &str = "cordis:plugin";

/// 宿主支持的契约版本（§6.5）：本期 `0.1.0`，与 WIT 包版本（`cordis:plugin@0.1.0`）同升。
///
/// 宿主**只支持自己这个次版本**（`0.1.x`）；插件清单 `api` 范围覆盖率判定见
/// [`crate::validate`]。
pub const CONTRACT_VERSION: &str = "0.1.0";

/// 宿主给插件的能力（清单 `capabilities` 的四个词，§6.1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Capability {
    /// `log`：日志接口 `cordis:plugin/logs@0.1.0`。
    Log,
    /// `timer`：定时器接口 `cordis:plugin/timers@0.1.0`（含 `resource scheduled`）。
    Timer,
    /// `effect`：清理登记接口 `cordis:plugin/effects@0.1.0`。
    Effect,
    /// `event`：事件接口 `cordis:plugin/events-in@0.1.0`。
    Event,
}

impl Capability {
    /// 四个能力（顺序与 §6.1 的表一致：log / timer / effect / event）。
    pub const ALL: [Capability; 4] = [
        Capability::Log,
        Capability::Timer,
        Capability::Effect,
        Capability::Event,
    ];

    /// 清单 `capabilities` 里写的那个词（`log` / `timer` / `effect` / `event`）。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Log => "log",
            Self::Timer => "timer",
            Self::Effect => "effect",
            Self::Event => "event",
        }
    }

    /// 从清单的 capability 词解析；不认识回 `None`（调用方报 `wasm.manifest`）。
    pub fn parse(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|cap| cap.as_str() == word)
    }

    /// 对应的宿主接口短名（WIT 接口名：`logs` / `timers` / `effects` / `events-in`）。
    pub const fn interface_short(self) -> &'static str {
        match self {
            Self::Log => "logs",
            Self::Timer => "timers",
            Self::Effect => "effects",
            Self::Event => "events-in",
        }
    }

    /// 对应的宿主接口**全名**（含契约版本，组件 import 里出现的就是它）。
    pub const fn interface_name(self) -> &'static str {
        match self {
            Self::Log => "cordis:plugin/logs@0.1.0",
            Self::Timer => "cordis:plugin/timers@0.1.0",
            Self::Effect => "cordis:plugin/effects@0.1.0",
            Self::Event => "cordis:plugin/events-in@0.1.0",
        }
    }
}

/// 一段宿主接口（§6.4 的宿主接口表的一行）：接口全名 ↔ 它需要的能力。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostInterface {
    /// 接口全名（含契约版本），如 `cordis:plugin/logs@0.1.0`。
    pub name: &'static str,
    /// 组件 import 这个接口时，清单 `capabilities` 必须声明的那一项。
    pub capability: Capability,
}

/// 宿主接口表（§6.4 的「必有」那张表）：本期四个接口，逐条对齐 §7.1 的 WIT 契约。
pub const HOST_INTERFACES: [HostInterface; 4] = [
    HostInterface {
        name: "cordis:plugin/logs@0.1.0",
        capability: Capability::Log,
    },
    HostInterface {
        name: "cordis:plugin/timers@0.1.0",
        capability: Capability::Timer,
    },
    HostInterface {
        name: "cordis:plugin/effects@0.1.0",
        capability: Capability::Effect,
    },
    HostInterface {
        name: "cordis:plugin/events-in@0.1.0",
        capability: Capability::Event,
    },
];

/// 模块内部用的捷径：组件 export 的 `on-events` 接口全名（`subscribe` 非空时必须导出）。
pub const ON_EVENTS_INTERFACE: &str = "cordis:plugin/on-events@0.1.0";

/// 契约里的**类型接口**全名：`cordis:plugin/event-types@0.1.0`（§7.1 的 `event-payload` 载荷变体）。
///
/// 它**不是能力接口**：没有函数、不要求清单声明能力、宿主不用绑进 `Linker`（wasmtime 对「只导出类型的
/// 实例 import」允许 Linker 里没有它 —— `matching.rs` 的 `instance(.., None)` 跳过 `TypeDef::Interface`
/// 导出）。只要组件 import / export 了 `events-in` / `on-events`，类型要跨接口共享，wit-bindgen 就会让
/// 组件顺带 import 它（T7 实测：`event_guest` / `event_listener` 的组件 import 里都有它）——所以
/// 加载前校验（③）与激活前预检都**放行**它（不按「宿主不认识的宿主接口」拒，也不要求能力覆盖）。
pub const EVENT_TYPES_INTERFACE: &str = "cordis:plugin/event-types@0.1.0";

/// 按接口全名查宿主接口表（**精确匹配**含版本的全名）；不认识的宿主接口回 `None`。
pub fn host_interface(name: &str) -> Option<HostInterface> {
    HOST_INTERFACES.into_iter().find(|iface| iface.name == name)
}

/// 这个 import / export 名字是不是**宿主**包（`cordis:plugin/` 前缀）里的接口。
///
/// 服务接口（`cordis:plugin-services/…`、`example:svc/…` 等）不是宿主包：v1.1 起它们不看宿主表，
/// 走动态桥（或宿主登记的类型化路径）。
pub fn is_host_interface(name: &str) -> bool {
    name.starts_with("cordis:plugin/")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 四个能力词与 WIT 接口短名 / 全名一一对应（§6.1 / §7.1），与宿主接口表逐条咬合。
    #[test]
    fn capabilities_map_to_the_wit_interfaces() {
        assert_eq!(Capability::ALL.len(), 4);
        let pairs = [
            (Capability::Log, "log", "logs", "cordis:plugin/logs@0.1.0"),
            (
                Capability::Timer,
                "timer",
                "timers",
                "cordis:plugin/timers@0.1.0",
            ),
            (
                Capability::Effect,
                "effect",
                "effects",
                "cordis:plugin/effects@0.1.0",
            ),
            (
                Capability::Event,
                "event",
                "events-in",
                "cordis:plugin/events-in@0.1.0",
            ),
        ];
        for (cap, word, short, full) in pairs {
            assert_eq!(cap.as_str(), word);
            assert_eq!(Capability::parse(word), Some(cap));
            assert_eq!(cap.interface_short(), short);
            assert_eq!(cap.interface_name(), full);
            let iface = host_interface(full).expect("宿主接口表要有这一行");
            assert_eq!(iface.capability, cap);
            assert_eq!(iface.name, full);
            assert!(is_host_interface(full));
        }
        assert_eq!(
            Capability::parse("logs"),
            None,
            "清单写的是能力词，不是接口名"
        );
        assert_eq!(
            host_interface("cordis:plugin/logs@0.2.0"),
            None,
            "宿主只认自己这个契约版本的接口全名"
        );
        assert!(!is_host_interface("cordis:plugin-services/greeter@0.1.0"));
        assert!(!is_host_interface("example:svc/greeter@0.1.0"));
    }
}
