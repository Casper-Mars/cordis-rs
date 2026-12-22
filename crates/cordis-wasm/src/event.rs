//! 宿主事件表的一条（§6.4：事件名 ↔ WIT 载荷变体分支）与 `bind_event!` 宏。
//!
//! 事件的**名字归宿主**（§6.1）：清单的 `subscribe` / `emit` 写宿主事件名（如 `hello/ping`），
//! WIT 契约里的 `event-payload` 变体分支按事件表生成（分支名如 `hello-ping`）。本卡只落表与宏
//! —— 载荷的双向转换与派发挂接是事件桥（T7）的事。

/// 宿主事件表的一行：宿主事件名 + WIT `event-payload` 的分支名。
///
/// 两个名字都是宿主构建期的常量（事件归宿主），所以是 `&'static str`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HostEvent {
    /// 宿主事件名（清单 `subscribe` / `emit` 里写的那个，如 `hello/ping`）。
    pub name: &'static str,
    /// WIT `event-payload` 变体里的分支名（如 `hello-ping`）。
    pub variant: &'static str,
}

impl HostEvent {
    /// 造一行事件表（`const`：常在 `bind_event!` 展开里用）。
    pub const fn new(name: &'static str, variant: &'static str) -> Self {
        Self { name, variant }
    }
}

/// 把一个宿主事件绑进事件表（§6.4）：生成一个 `const` 的 [`HostEvent`]，再交给
/// [`crate::ContractBuilder::event`] 登记。
///
/// 用法：
///
/// ```
/// use cordis_wasm::{bind_event, Contract};
///
/// bind_event!(pub HELLO_PING: "hello/ping" => "hello-ping");
/// bind_event!(HELLO_PONG: "hello/pong" => "hello-pong");
///
/// let contract = Contract::builder()
///     .event(HELLO_PING)
///     .event(HELLO_PONG)
///     .build();
/// assert_eq!(contract.event("hello/ping").map(|e| e.variant), Some("hello-ping"));
/// assert!(contract.event("hello/pong").is_some());
/// ```
///
/// 语法：`bind_event!([可见性] 常量名: "事件名" => "变体分支名");`。可见性可省（省了就是私有
/// `const`，同一模块里用）。
#[macro_export]
macro_rules! bind_event {
    ($(#[$meta:meta])* $vis:vis $ident:ident : $name:literal => $variant:literal) => {
        $(#[$meta])*
        $vis const $ident: $crate::HostEvent = $crate::HostEvent::new($name, $variant);
    };
}
