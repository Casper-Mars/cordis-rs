//! 宿主事件表（§6.4：事件名 ↔ WIT 载荷变体分支 ↔ 载荷的双向转换）与 `bind_event!` 宏，以及
//! 事件桥两端的编解码（§8.3 / §7.1 / T7）。
//!
//! 事件的**名字归宿主**（§6.1）：清单的 `subscribe` / `emit` 写宿主事件名（如 `hello/ping`），
//! WIT 契约里的 `event-payload` 变体分支按事件表生成（分支名如 `hello-ping`）。事件表的一行 =
//! 事件名 + 变体分支名 + **载荷类型的双向转换**（[`HostPayload`]）：
//!
//! - 宿主 → guest（§8.3）：激活时按清单 `subscribe` 用这一行挂
//!   `ctx.on(Event<T>, Hook::plain(..))`，hook 里把 `T` 编成 [`EventPayload`] 的对应分支，再调
//!   guest 的 `on-events::on-event`（同步派发：`emit` 返回时 guest 已经跑完）；
//! - guest → 宿主：guest 调 `events-in::emit(payload)` → 宿主按变体分支查回这一行
//!   （[`crate::Contract::event_by_variant`]）→ 解成 `T` → `ctx.emit(ev, t, EventScope::Unfiltered)`
//!   （错误聚成字符串回给 guest，§8.3）。
//!
//! **新增一个事件的完整改动面（五处，缺一处就有校验拦住，不静默错投）**：
//!
//! 1. 契约 `crates/cordis-wasm/wit/cordis-plugin.wit` 的 `variant event-payload` 加一个分支；
//! 2. 宿主 `EventPayload` 加对应变体 + 一个**新的载荷类型** `impl HostPayload`（`encode` / `decode` +
//!    `const VARIANT` 写死它编出的那个分支名）；
//! 3. 事件表加一行 `bind_event!(NAME: "事件名" => "分支名": 载荷类型)`；
//! 4. guest 胶水两处：`guest/cordis-plugin-sdk/src/build.rs` 模板里 `__cordis_event_to_wit` /
//!    `__cordis_event_from_wit` 的 `match` 各加一支（+ SDK 的 `Event` / 标记类型）；
//! 5. 重编宿主与 guest 组件（W-09 的形态替换：载荷是 WIT 类型，不是 JSON 文本）。
//!
//! **错配是响的**：`HostPayload::VARIANT` 与事件表行声明的分支名对不上时，加载前校验直接拒
//! （`wasm.interface_missing`，消息给两个分支名），挂 hook / 从 guest emit 也会当场拒 —— 不会把
//! `u32` 编成 `HelloPing` 之后静默投到一个声明成别的分支的事件行上。
//!
//! 只有 `bind_event!(NAME: "事件名" => "分支名": 载荷类型)` 这一种写法带走桥所需的转换；
//! `bind_event!(NAME: "事件名" => "分支名")`（只登记名字与分支名，T3 起的旧写法）仍然可编、可按名字
//! 查回，但它是**没接桥**的一行：在它上面订阅 / 从 guest emit 会在激活期（或 `emit` 的返回串里）以
//! `wasm.interface_missing` 拒，消息指出该用带载荷类型的写法（不静默丢事件）。

use std::rc::Rc;

use cordis_core::{Context, CordisError, Disposer, ErrorCode, Event, EventScope, Hook};
use wasmtime::component::{ComponentType, Lift, Lower};

/// WIT `event-types::event-payload` 的宿主镜像（§7.1）：每个分支对应事件表里的一行。
///
/// 分支名（`hello-ping` / `hello-pong`）与**顺序**必须与 `wit/cordis-plugin.wit` 的
/// `variant event-payload` 一致（wasmtime 的 derive 按位置比对类型）：对不上时宿主侧的 import 绑定
/// 在激活期拒绝，guest 侧的 `on-event` 调用以 `wasm.interface_missing` 暴露。
#[derive(Debug, Clone, PartialEq, Eq, ComponentType, Lift, Lower)]
#[component(variant)]
pub enum EventPayload {
    /// 宿主事件 `hello/ping`（分支 `hello-ping`，载荷 `u32`）。
    #[component(name = "hello-ping")]
    HelloPing(u32),
    /// 宿主事件 `hello/pong`（分支 `hello-pong`，载荷 `string`）。
    #[component(name = "hello-pong")]
    HelloPong(String),
}

impl EventPayload {
    /// 变体分支名（与事件表行的 [`HostEvent::variant`] 对应；guest → 宿主按它查事件，§8.3）。
    pub fn variant(&self) -> &'static str {
        match self {
            Self::HelloPing(_) => "hello-ping",
            Self::HelloPong(_) => "hello-pong",
        }
    }
}

/// 事件表一行的**载荷类型**：宿主载荷 ↔ WIT `event-payload` 分支的双向转换（§6.4 / W-09）。
///
/// 只有契约 `event-payload` 里真有分支的事件载荷类型能实现它（本期：`u32` ↔ `hello-ping`、
/// `String` ↔ `hello-pong`）。`bind_event!(…: T)` 的载荷类型走这个 trait；事件桥挂 hook 时用
/// `T` 造 `Event<T>`（宿主监听者与 guest 监听者在同一个内核事件总线上、同一份载荷类型）。
pub trait HostPayload: Sized + 'static {
    /// 这个载荷类型在 WIT `event-payload` 里对应的**那一个**分支名（如 `u32` → `hello-ping`）。
    ///
    /// 载荷类型与分支是 1:1 的（`encode` 只会编出这一个分支）：事件表行声明的 `variant` 必须等于它，
    /// 否则是宿主把事件表配错了 —— 加载前校验（`validate`）与桥的入口（`subscribe_hook` / `emit_host`）
    /// 都会拒，**不静默把载荷投到另一个分支**（major 1 的收口）。新增事件时这里加新载荷类型。
    const VARIANT: &'static str;

    /// 把宿主载荷编成 WIT 变体分支（宿主 → guest）。
    fn encode(&self) -> EventPayload;

    /// 把 WIT 变体解回宿主载荷（guest → 宿主）；分支对不上回 `None`。
    fn decode(payload: &EventPayload) -> Option<Self>;
}

impl HostPayload for u32 {
    const VARIANT: &'static str = "hello-ping";

    fn encode(&self) -> EventPayload {
        EventPayload::HelloPing(*self)
    }

    fn decode(payload: &EventPayload) -> Option<Self> {
        match payload {
            EventPayload::HelloPing(value) => Some(*value),
            EventPayload::HelloPong(_) => None,
        }
    }
}

impl HostPayload for String {
    const VARIANT: &'static str = "hello-pong";

    fn encode(&self) -> EventPayload {
        EventPayload::HelloPong(self.clone())
    }

    fn decode(payload: &EventPayload) -> Option<Self> {
        match payload {
            EventPayload::HelloPong(value) => Some(value.clone()),
            EventPayload::HelloPing(_) => None,
        }
    }
}

/// 宿主 → guest 的投递回调：把编好的 `EventPayload` 送进 guest（适配器提供；同实例重入时排队）。
pub(crate) type DeliverEvent = Rc<dyn Fn(EventPayload) -> Result<(), CordisError>>;

/// 宿主 → guest：按清单 `subscribe` 挂一条 plain hook 的函数指针（事件表行携带）。
type SubscribeHook = fn(&HostEvent, &Context, DeliverEvent) -> Result<Disposer, CordisError>;

/// guest → 宿主：把 `events-in::emit` 的变体解成宿主载荷、`ctx.emit(..., Unfiltered)` 的函数指针。
type EmitHost = fn(&HostEvent, &Context, &EventPayload) -> Result<(), CordisError>;

/// 宿主事件表的一行：宿主事件名 + WIT `event-payload` 的分支名 + 载荷转换（事件桥用）。
///
/// 两个名字都是宿主构建期的常量（事件归宿主），所以是 `&'static str`；载荷转换是一对函数指针
/// （行本身仍 `Copy`、可进 `const`）。
#[derive(Debug, Clone, Copy)]
pub struct HostEvent {
    /// 宿主事件名（清单 `subscribe` / `emit` 里写的那个，如 `hello/ping`）。
    pub name: &'static str,
    /// WIT `event-payload` 变体里的分支名（如 `hello-ping`）。
    pub variant: &'static str,
    /// 宿主 → guest：按清单 `subscribe` 挂一条 plain hook（hook 里把载荷编成变体、回调 guest）。
    subscribe: SubscribeHook,
    /// guest → 宿主：把 `events-in::emit` 收到的变体解成宿主载荷、`ctx.emit(..., Unfiltered)`。
    emit: EmitHost,
    /// 载荷类型自己声明的 WIT 分支（`HostPayload::VARIANT`；`new` 造的行没有载荷类型 ⇒ `None`）。
    ///
    /// 与 `variant` 不相等 = 宿主把这条行绑错了分支（`u32` 绑到声明为 `hello-zap` 的行上）。
    payload_variant: Option<&'static str>,
}

/// 事件表行的**身份**是「事件名 + 变体分支」（载荷转换由 `bind::<T>` 带来，不进身份）：同名同分支的
/// 两行就是同一行（`ContractBuilder` 同名后者覆盖）。比的是字段文本、不比函数指针——函数指针地址
/// 不保证唯一（`unpredictable_function_pointer_comparisons`）。
impl PartialEq for HostEvent {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && self.variant == other.variant
    }
}

impl Eq for HostEvent {}

impl std::hash::Hash for HostEvent {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.name.hash(state);
        self.variant.hash(state);
    }
}

impl HostEvent {
    /// 造一行**只登记名字与分支名**的事件表（没有载荷转换；`bind_event!` 的两参数写法）。
    ///
    /// 这一行能按名字 / 分支名查回、能过加载前校验（②），但**不接事件桥**：在它上面订阅（激活期）或
    /// 从 guest `emit` 都会得到 `wasm.interface_missing`（消息指出该用带载荷类型的写法）。事件桥要
    /// 用 [`HostEvent::bind`]（`bind_event!(NAME: "事件名" => "分支名": 载荷类型)`）。
    pub const fn new(name: &'static str, variant: &'static str) -> Self {
        Self {
            name,
            variant,
            subscribe: unbound_subscribe,
            emit: unbound_emit,
            payload_variant: None,
        }
    }

    /// 造一行**带载荷类型**的事件表（§6.4：事件名 ↔ 变体分支 ↔ 宿主载荷 `T` 的双向转换）。
    ///
    /// `bind_event!` 的带载荷写法展开成它；`T` 走 [`HostPayload`]（本期 `u32` / `String`）。
    ///
    /// 这里**不 panic**（`const` 期比不了 `&str` 也没有可读消息）：`variant` 与 `T::VARIANT` 对不对得上
    /// 由加载前校验（`validate`：整张表逐行查）与桥的两个入口（`HostEvent::subscribe_hook` /
    /// `HostEvent::emit_host`：绕过校验的路径也拦）拒成 `wasm.interface_missing`，消息给两个分支名。
    pub const fn bind<T: HostPayload>(name: &'static str, variant: &'static str) -> Self {
        Self {
            name,
            variant,
            subscribe: subscribe_impl::<T>,
            emit: emit_impl::<T>,
            payload_variant: Some(T::VARIANT),
        }
    }

    /// 宿主 → guest：挂一条 plain hook（§8.3）。`deliver` 把编好的变体送进 guest（见适配器）。
    ///
    /// 返回 `Disposer` 是那条内核 effect 的清理句柄（`ctx.on` 的语义：hook 归 fiber，卸载自动摘）；
    /// 适配器丢掉它——卸载由内核 LIFO 做（§8.4 第 3 步）。
    pub(crate) fn subscribe_hook(
        &self,
        ctx: &Context,
        deliver: DeliverEvent,
    ) -> Result<Disposer, CordisError> {
        if let Some(error) = self.misbound_error() {
            return Err(error);
        }
        (self.subscribe)(self, ctx, deliver)
    }

    /// guest → 宿主：把 `events-in::emit` 的变体解成宿主载荷并派发到总线（§8.3）。
    pub(crate) fn emit_host(
        &self,
        ctx: &Context,
        payload: &EventPayload,
    ) -> Result<(), CordisError> {
        if let Some(error) = self.misbound_error() {
            return Err(error);
        }
        (self.emit)(self, ctx, payload)
    }

    /// 这条行把载荷类型绑错了分支时回 `Some(<载荷类型实际编出的分支名>)`（`new` 造的行回 `None`）。
    ///
    /// 「绑错」= 行声明的 `variant` ≠ `HostPayload::VARIANT`：`u32` 绑到声明为 `hello-zap` 的行上，
    /// 挂 hook 之后 `encode` 编出来的是 `HelloPing`（分支 `hello-ping`），会把事件静默投错分支。
    pub(crate) fn misbound_branch(&self) -> Option<&'static str> {
        let payload_variant = self.payload_variant?;
        (payload_variant != self.variant).then_some(payload_variant)
    }

    /// 绑错分支时的错（`wasm.interface_missing`，消息给表里声明的分支与载荷类型实际编出的分支）。
    fn misbound_error(&self) -> Option<CordisError> {
        self.misbound_branch().map(|payload_variant| {
            payload_error(
                self,
                format!(
                    "the event table row is mis-bound: it declares variant `{}` but its payload type encodes to variant `{payload_variant}`",
                    self.variant
                ),
            )
        })
    }
}

/// 事件表要的载荷类型（`bind::<T>` / 带载荷的 `bind_event!`）但载荷分不出这个分支：宿主把事件表配错
/// 了（或用了不带载荷类型的 `bind_event!`）。归 `wasm.interface_missing`（§7.5：缺的是哪个事件）。
fn payload_error(event: &HostEvent, detail: impl std::fmt::Display) -> CordisError {
    CordisError::new(
        ErrorCode::WasmInterfaceMissing,
        format!(
            "plugin event `{}` (variant `{}`): {detail}",
            event.name, event.variant
        ),
    )
}

/// 不带载荷类型的事件表行：订阅时拒（激活期，消息指出该用带载荷类型的写法）。
fn unbound_subscribe(
    event: &HostEvent,
    _ctx: &Context,
    _deliver: DeliverEvent,
) -> Result<Disposer, CordisError> {
    Err(payload_error(
        event,
        "the event table row has no payload binding, so the host cannot subscribe to it for the guest; bind it with a payload type: bind_event!(NAME: \"<event>\" => \"<variant>\": <host payload type>)",
    ))
}

/// 不带载荷类型的事件表行：从 guest `emit` 过来时拒（错误串回给 guest）。
fn unbound_emit(
    event: &HostEvent,
    _ctx: &Context,
    _payload: &EventPayload,
) -> Result<(), CordisError> {
    Err(payload_error(
        event,
        "the event table row has no payload binding, so the host cannot map this variant to a host event; bind it with a payload type: bind_event!(NAME: \"<event>\" => \"<variant>\": <host payload type>)",
    ))
}

/// 带载荷类型的事件表行：挂一条 plain hook（§8.3 宿主 → 插件）。
///
/// hook 形态是 [`Hook::plain`]（W-07 的边界）：guest **不参与** `serial` / `bail` / `waterfall` 的
/// 返回值协商——那三种派发按形态筛 hook，这条 plain hook 会被跳过（并记一条
/// `lifecycle.event_signature_mismatch` 告警），guest 收不到。
fn subscribe_impl<T: HostPayload>(
    event: &HostEvent,
    ctx: &Context,
    deliver: DeliverEvent,
) -> Result<Disposer, CordisError> {
    let descriptor = Event::<T>::new(event.name);
    ctx.on(
        descriptor,
        Hook::plain(move |payload: &T| deliver(payload.encode())),
    )
}

/// 带载荷类型的事件表行：guest 的 `emit` → 解成宿主载荷 → `ctx.emit(..., Unfiltered)`（§8.3 插件 →
/// 宿主）。
///
/// `Unfiltered`：事件是插件发到**宿主总线**上的，不是投给自己的；可观察结果与原生 `emit` 一致
/// （W-07 的「形态替换」：无协商、无过滤）。监听者的错误聚成字符串回到 guest（由 `events-in::emit`
/// 的 `result<_, string>` 承载）。
fn emit_impl<T: HostPayload>(
    event: &HostEvent,
    ctx: &Context,
    payload: &EventPayload,
) -> Result<(), CordisError> {
    let Some(value) = T::decode(payload) else {
        return Err(payload_error(
            event,
            format!(
                "the host payload type does not match variant `{}` (the event table row is mis-bound)",
                payload.variant()
            ),
        ));
    };
    ctx.emit(&Event::<T>::new(event.name), value, EventScope::Unfiltered)
        .map_err(CordisError::from)
}

/// 把一个宿主事件绑进事件表（§6.4）：生成一个 `const` 的 [`HostEvent`]，再交给
/// [`crate::ContractBuilder::event`] 登记。
///
/// 两种写法：
///
/// - **带载荷类型**（事件桥要的这种：宿主载荷 `T` ↔ WIT 分支）：
///   `bind_event!(NAME: "事件名" => "变体分支名": 载荷类型)`，如
///   `bind_event!(PING: "hello/ping" => "hello-ping": u32)`；
/// - 不带载荷类型的旧写法 `bind_event!(NAME: "事件名" => "变体分支名")`：只登记名字与变体分支、**不接
///   事件桥**（在它上面订阅 / emit 会以 `wasm.interface_missing` 拒，见 [`HostEvent::new`]）。
///
/// 可见性可省（省了就是私有 `const`，同一模块里用）。
///
/// ```
/// use cordis_wasm::{bind_event, Contract};
///
/// bind_event!(pub HELLO_PING: "hello/ping" => "hello-ping");
/// bind_event!(HELLO_PONG: "hello/pong" => "hello-pong");
/// // 事件桥要带载荷类型的写法：宿主载荷 ↔ WIT 变体分支的双向转换（§6.4）。
/// bind_event!(PING_BOUND: "hello/ping" => "hello-ping": u32);
///
/// let contract = Contract::builder()
///     .event(HELLO_PING)
///     .event(HELLO_PONG)
///     .event(PING_BOUND)
///     .build();
/// assert_eq!(contract.event("hello/ping").map(|e| e.variant), Some("hello-ping"));
/// assert!(contract.event("hello/pong").is_some());
/// assert_eq!(
///     contract.event_by_variant("hello-pong").map(|e| e.name),
///     Some("hello/pong")
/// );
/// ```
///
/// 不带载荷类型的旧写法 `bind_event!([可见性] 常量名: "事件名" => "变体分支名");` 仍然可用（只登记
/// 名字与变体分支、**不接事件桥**；在它上面订阅 / emit 会以 `wasm.interface_missing` 拒，见
/// [`HostEvent::new`]）。
#[macro_export]
macro_rules! bind_event {
    ($(#[$meta:meta])* $vis:vis $ident:ident : $name:literal => $variant:literal : $payload:ty) => {
        $(#[$meta])*
        $vis const $ident: $crate::HostEvent =
            $crate::HostEvent::bind::<$payload>($name, $variant);
    };
    ($(#[$meta:meta])* $vis:vis $ident:ident : $name:literal => $variant:literal) => {
        $(#[$meta])*
        $vis const $ident: $crate::HostEvent = $crate::HostEvent::new($name, $variant);
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 两行示例事件（§6.4 / §7.1）：事件名与变体分支照契约；宿主载荷类型 ↔ 变体分支互转是双射。
    #[test]
    fn example_events_round_trip_through_the_wit_variant() {
        crate::bind_event!(pub HELLO_PING: "hello/ping" => "hello-ping": u32);
        crate::bind_event!(pub HELLO_PONG: "hello/pong" => "hello-pong": String);
        assert_eq!(HELLO_PING.name, "hello/ping");
        assert_eq!(HELLO_PING.variant, "hello-ping");
        assert_eq!(HELLO_PONG.name, "hello/pong");
        assert_eq!(HELLO_PONG.variant, "hello-pong");

        let ping = 7u32.encode();
        assert_eq!(ping, EventPayload::HelloPing(7));
        assert_eq!(ping.variant(), "hello-ping");
        assert_eq!(u32::decode(&ping), Some(7));
        assert_eq!(String::decode(&ping), None, "分支对不上不算命中");

        let pong = "hi".to_string().encode();
        assert_eq!(pong, EventPayload::HelloPong("hi".to_string()));
        assert_eq!(pong.variant(), "hello-pong");
        assert_eq!(String::decode(&pong), Some("hi".to_string()));
        assert_eq!(u32::decode(&pong), None);
    }

    /// 旧写法（不带载荷类型）仍然可编、可按名字查；行的身份 = 事件名 + 变体分支（载荷转换不进身份）。
    #[test]
    fn a_row_without_a_payload_type_is_still_a_row_with_the_same_identity() {
        crate::bind_event!(PLAIN: "hello/ping" => "hello-ping");
        crate::bind_event!(BOUND: "hello/ping" => "hello-ping": u32);
        assert_eq!(PLAIN, BOUND, "同名同分支是同一行（载荷转换不进身份）");
        assert_eq!(PLAIN, HostEvent::new("hello/ping", "hello-ping"));
        assert_eq!(BOUND, HostEvent::bind::<u32>("hello/ping", "hello-ping"));
        assert_ne!(PLAIN, HostEvent::new("hello/ping", "hello-pong"));
        assert_ne!(PLAIN, HostEvent::new("hello/pong", "hello-ping"));
    }

    /// 不带载荷类型的行接不了桥：订阅时（激活期）以 `wasm.interface_missing` 拒、消息指出用带载荷写法。
    #[test]
    fn a_row_without_a_payload_type_rejects_subscribe_and_emit_with_a_readable_error() {
        let root = Context::root();
        crate::bind_event!(PLAIN: "hello/ping" => "hello-ping");
        let deliver: DeliverEvent = Rc::new(|_| Ok(()));
        let error = PLAIN
            .subscribe_hook(&root, deliver)
            .expect_err("不带载荷的行挂不了 hook");
        assert_eq!(error.code, ErrorCode::WasmInterfaceMissing);
        assert!(error.message.contains("hello/ping"), "{}", error.message);
        assert!(
            error.message.contains("payload"),
            "消息指出缺载荷转换：{}",
            error.message
        );

        let error = PLAIN
            .emit_host(&root, &EventPayload::HelloPing(1))
            .expect_err("不带载荷的行解不出宿主载荷");
        assert_eq!(error.code, ErrorCode::WasmInterfaceMissing);
        assert!(error.message.contains("hello-ping"), "{}", error.message);
    }

    /// 带载荷的行：订阅挂上的是一条 **plain** hook（W-07 的边界：不参与 query / waterfall 的协商），
    /// 同步派发（emit 返回时投递已经跑完）。
    #[test]
    fn a_bound_row_registers_a_plain_hook() {
        let root = Context::root();
        crate::bind_event!(PING: "hello/ping" => "hello-ping": u32);
        let seen = Rc::new(std::cell::RefCell::new(Vec::<u32>::new()));
        let log = Rc::clone(&seen);
        let deliver: DeliverEvent = Rc::new(move |payload| {
            if let EventPayload::HelloPing(value) = payload {
                log.borrow_mut().push(value);
            }
            Ok(())
        });
        let _disposer = PING
            .subscribe_hook(&root, deliver)
            .expect("带载荷的行能挂 hook");

        let descriptor = Event::<u32>::new("hello/ping");
        root.emit(&descriptor, 7, EventScope::Unfiltered)
            .expect("emit");
        root.emit(&descriptor, 8, EventScope::Unfiltered)
            .expect("emit");
        assert_eq!(*seen.borrow(), vec![7, 8], "按载荷类型编成变体投递");
    }

    /// major 1：载荷类型 → 变体分支是 1:1（`HostPayload::VARIANT`）；把 `u32` 绑到声明为别的分支的行上
    /// **不会**静默把 `HelloPing` 投到那个分支 —— 挂 hook 与 guest emit 都当场拒
    /// （`wasm.interface_missing`，消息给声明的分支 + 载荷类型实际编出的分支）。修前（没有
    /// `VARIANT` 也没有任何比较）：`ZAP.subscribe_hook` 成功、`deliver` 收到的是
    /// `EventPayload::HelloPing`（声明成 `hello-zap` 的行静默投到了 `hello-ping`）—— 这条用例会红。
    #[test]
    fn a_payload_type_bound_to_a_foreign_variant_is_rejected_not_silently_delivered() {
        assert_eq!(<u32 as HostPayload>::VARIANT, "hello-ping");
        assert_eq!(<String as HostPayload>::VARIANT, "hello-pong");
        crate::bind_event!(ZAP: "hello/zap" => "hello-zap": u32);
        assert_eq!(
            ZAP.misbound_branch(),
            Some("hello-ping"),
            "u32 编出来的是 hello-ping，不是行声明的 hello-zap"
        );

        // 对得上的行与没带载荷类型的旧行都不算「绑错分支」。
        crate::bind_event!(PING: "hello/ping" => "hello-ping": u32);
        assert_eq!(PING.misbound_branch(), None);
        crate::bind_event!(PLAIN_ROW: "hello/ping" => "hello-ping");
        assert_eq!(PLAIN_ROW.misbound_branch(), None);

        let root = Context::root();
        let deliver: DeliverEvent = Rc::new(|_| Ok(()));
        let error = ZAP
            .subscribe_hook(&root, deliver)
            .expect_err("绑错分支的行挂不了 hook（不静默投错分支）");
        assert_eq!(error.code, ErrorCode::WasmInterfaceMissing);
        assert!(
            error.message.contains("hello/zap") && error.message.contains("hello-zap"),
            "消息指出那行声明的分支：{}",
            error.message
        );
        assert!(
            error.message.contains("hello-ping"),
            "消息给载荷类型实际编出的分支：{}",
            error.message
        );
        assert!(error.message.contains("mis-bound"), "{}", error.message);

        let error = ZAP
            .emit_host(&root, &EventPayload::HelloPing(1))
            .expect_err("绑错分支的行也不能从 guest emit（不静默错投）");
        assert_eq!(error.code, ErrorCode::WasmInterfaceMissing);
        assert!(error.message.contains("mis-bound"), "{}", error.message);
    }
}
