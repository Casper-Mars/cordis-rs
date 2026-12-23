//! 服务接口绑定表（§6.4 的第二张表）与类型化代理（§8.2 的两条路径之一）。
//!
//! **宿主认识的服务接口**（在宿主绑定表里）走**类型化代理**（D-M4-12 的「类型化」一侧）：
//!
//! - 组件 **export** 的服务接口 → 构造代理（`Rc<Proxy>` 实现宿主 trait），`ctx.provide` 登记进内核
//!   （同名冲突走 `lifecycle.service_conflict`，退役随 `provide` 的 effect）；
//! - 组件 **import** 的服务接口 → 激活时 `ctx.service(接口全名)` 取出代理，绑进这个实例的 `Linker`
//!   （import 名 = 接口全名；代理的方法转发到提供方 guest 的 export）。
//!
//! **宿主不认识的服务接口**不在本卡（T6 的动态桥）：不在绑定表里的 service export 在激活期拒成
//! `wasm.interface_missing`；不在绑定表里的 service import 也拒（同一条码）。
//!
//! ## 绑定表怎么写（`bind_service!`）
//!
//! 宿主维护者写一个原生 trait + 一行 `bind_service!`（WIT 接口全名 ↔ 代理 ↔ 函数签名）：
//!
//! ```ignore
//! pub trait Greeter {
//!     fn greet(&self, name: String) -> Result<String, String>;
//! }
//!
//! cordis_wasm::bind_service! {
//!     /// greeter 的宿主绑定。
//!     pub GREETER: "cordis:plugin-services/greeter@0.1.0" => GreeterProxy : Greeter {
//!         fn greet(name: String) -> Result<String, String>;
//!     }
//! }
//! ```
//!
//! 宏生成三样东西：代理类型 `GreeterProxy`（`impl Greeter`；`GreeterProxy::SERVICE_NAME` 是接口全名）、
//! 绑定表常量 `GREETER: ServiceBinding`（交给 `ContractBuilder::service`）、以及「原生消费者怎么拿」：
//! `ctx.get(&ServiceKey::<GreeterProxy>::new(GreeterProxy::SERVICE_NAME))`。
//!
//! ## 服务函数的错误约定（D-M4-12 / W-12）
//!
//! 服务函数统一 `result<_, string>`：代理的每个方法返回 `Result<T, String>`，提供方 guest 返回的 `err`
//! 与「提供方没了 / 提供方 trap / 重入被拒」都变成这一个 `Err(String)`（消息里带提供方插件名），
//! **消费方不跟着失败**（D-M4-26 的隔离在类型化路径上同样成立）。

use std::any::Any;
use std::fmt;
use std::rc::{Rc, Weak};

use cordis_core::{Context, CordisError, Disposer};
use wasmtime::component::{ComponentNamedList, Lift, Linker, Lower};

use crate::adapter::InstanceSlot;
use crate::engine::HostState;

/// 服务接口绑定表的一行（§6.4 的「可选」那张表）：接口全名 ↔ 原生 trait 代理。
///
/// 由 `bind_service!` 生成；宿主把它交给 `ContractBuilder::service`。表为空时所有服务接口都按
/// 「宿主不认识」处理（本卡一律拒，动态桥在 T6）。
#[derive(Clone, Copy)]
pub struct ServiceBinding {
    /// 接口全名（含版本），如 `cordis:plugin-services/greeter@0.1.0`。
    pub name: &'static str,
    /// 提供方登记：把组件 export 的这个接口做成类型化代理，`ctx.provide` 进内核。
    ///
    /// 冲突（同一个接口全名已有提供方）原样回 `lifecycle.service_conflict`。
    pub provide: fn(&Context, Rc<GuestCall>) -> Result<Disposer, CordisError>,
    /// 消费方绑定：把已经提供在实例 `services` 表里的代理绑进这个实例的 `Linker`。
    ///
    /// 生成的 `func_wrap` 闭包不捕获代理（wasmtime 要求 `Send + Sync`）：它按接口全名从该实例的
    /// `Store` 数据里取代理再转发。
    pub bind_import: fn(&mut Linker<HostState>) -> Result<(), CordisError>,
    /// 反向 downcast：内核里这个名字下面的值是不是本绑定认识的类型化代理（不是 → 激活期拒）。
    pub accepts: fn(&dyn Any) -> bool,
}

impl fmt::Debug for ServiceBinding {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ServiceBinding")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// 类型化代理 → 提供方 guest 的调用面（§8.2）：一次进 guest 的 typed call。
///
/// 代理方法通过它调到提供方实例的 export。它只持提供方实例槽的**弱**引用：提供方退役之后
/// 再调就是 `Err("... the provider instance is gone")`（不拖住旧 `Store`）。
pub struct GuestCall {
    slot: Weak<InstanceSlot>,
    plugin: String,
    interface: String,
}

impl fmt::Debug for GuestCall {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GuestCall")
            .field("plugin", &self.plugin)
            .field("interface", &self.interface)
            .finish()
    }
}

impl GuestCall {
    /// 构造（适配器在登记服务 export 时建一个）。
    pub(crate) fn new(slot: Weak<InstanceSlot>, plugin: String, interface: String) -> Self {
        Self {
            slot,
            plugin,
            interface,
        }
    }

    /// 提供方插件名。
    pub fn plugin(&self) -> &str {
        &self.plugin
    }

    /// 服务接口全名（组件 export 的那个）。
    pub fn interface(&self) -> &str {
        &self.interface
    }

    /// 调提供方 export 的一个函数（typed：参数与返回值走组件模型的 canonical ABI）。
    ///
    /// 失败统一成 `Err(String)`（`result<_, string>` 的错误通道）：消息里带提供方插件名，
    /// 消费方这次调用只拿到 `err`，不级联失败（D-M4-26）。
    pub fn call<Params, Results>(&self, func: &str, params: Params) -> Result<Results, String>
    where
        Params: ComponentNamedList + Lower + 'static,
        Results: ComponentNamedList + Lift + 'static,
    {
        let Some(slot) = self.slot.upgrade() else {
            return Err(format!(
                "plugin `{}`: service `{}` / `{func}` is unavailable (the provider instance is gone)",
                self.plugin, self.interface
            ));
        };
        slot.call_export(&self.interface, func, params)
            .map_err(|error| error.message)
    }
}

/// `bind_service!` 展开出来的 `func_wrap` 闭包按接口全名取代理（`HostState` 里那张「本实例绑到的
/// 服务」表）。取不到 / 类型不对都按 wasmtime 错误上抛（会变成这次调用的 trap；正常路径上适配器
/// 在激活时已经检查过 `accepts`）。
#[doc(hidden)]
pub fn __service_proxy<T: 'static>(
    state: &HostState,
    name: &str,
) -> Result<Rc<T>, wasmtime::Error> {
    state
        .service(name)
        .and_then(|value| value.downcast::<T>().ok())
        .ok_or_else(|| {
            wasmtime::Error::msg(format!(
                "cordis-wasm: service `{name}` is not bound to a host proxy in this instance"
            ))
        })
}

/// 把一个宿主认识的服务接口绑进绑定表（§6.4 / §8.2）：生成类型化代理 + 绑定表一行。
///
/// 语法（`pub` 可省）：
///
/// ```ignore
/// bind_service! {
///     /// 文档（同时挂在代理类型与绑定表常量上）。
///     pub GREETER: "cordis:plugin-services/greeter@0.1.0" => GreeterProxy : Greeter {
///         fn greet(name: String) -> Result<String, String>;
///     }
/// }
/// ```
///
/// 每个函数的签名按 Rust 类型写：参数与返回值都要是 wasmtime 组件模型能 lift / lower 的类型
/// （`String` / `u32` / `u64` / …），返回值固定 `Result<T, String>`（服务函数统一
/// `result<_, string>`，D-M4-12）。
#[macro_export]
macro_rules! bind_service {
    (
        $(#[$meta:meta])*
        $vis:vis $binding:ident : $iface:literal => $proxy:ident : $trait:path {
            $(
                fn $method:ident ( $($arg:ident : $arg_ty:ty),* $(,)? ) -> Result<$ok:ty, String>;
            )*
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug)]
        $vis struct $proxy {
            call: ::std::rc::Rc<$crate::GuestCall>,
        }

        impl $proxy {
            /// 这个服务接口的全名（组件 import / export 里出现的那个）。
            pub const SERVICE_NAME: &'static str = $iface;

            $(
                $vis fn $method(&self, $($arg: $arg_ty),*) -> Result<$ok, String> {
                    let results = self.call.call::<($($arg_ty,)*), (Result<$ok, String>,)>(
                        stringify!($method),
                        ($($arg,)*),
                    )?;
                    let (outcome,) = results;
                    outcome
                }
            )*
        }

        impl $trait for $proxy {
            $(
                fn $method(&self, $($arg: $arg_ty),*) -> Result<$ok, String> {
                    $proxy::$method(self, $($arg),*)
                }
            )*
        }

        $(#[$meta])*
        $vis const $binding: $crate::ServiceBinding = {
            fn provide(
                ctx: &$crate::__private::Context,
                call: ::std::rc::Rc<$crate::GuestCall>,
            ) -> Result<$crate::__private::Disposer, $crate::__private::CordisError> {
                ctx.provide(
                    $crate::__private::ServiceKey::<$proxy>::new($iface),
                    ::std::rc::Rc::new($proxy { call }),
                )
            }

            fn bind_import(
                linker: &mut $crate::__private::Linker<$crate::HostState>,
            ) -> Result<(), $crate::__private::CordisError> {
                let mut interface = linker.instance($iface).map_err(|error| {
                    $crate::__private::CordisError::new(
                        $crate::__private::ErrorCode::Internal,
                        format!("cordis-wasm: cannot bind service import `{}`: {error}", $iface),
                    )
                })?;
                $(
                    interface
                        .func_wrap(
                            stringify!($method),
                            |store: $crate::__private::StoreContextMut<'_, $crate::HostState>,
                             ($($arg,)*): ($($arg_ty,)*)|
                             -> Result<(Result<$ok, String>,), $crate::__private::Error> {
                                let proxy = $crate::__service_proxy::<$proxy>(store.data(), $iface)?;
                                Ok(($proxy::$method(&proxy, $($arg),*),))
                            },
                        )
                        .map_err(|error| {
                            $crate::__private::CordisError::new(
                                $crate::__private::ErrorCode::Internal,
                                format!(
                                    "cordis-wasm: cannot bind service import `{}` / `{}`: {error}",
                                    $iface,
                                    stringify!($method)
                                ),
                            )
                        })?;
                )*
                Ok(())
            }

            fn accepts(value: &dyn ::std::any::Any) -> bool {
                value.is::<$proxy>()
            }

            $crate::ServiceBinding {
                name: $iface,
                provide,
                bind_import,
                accepts,
            }
        };
    };
}
