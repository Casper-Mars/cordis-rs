//! 加载前校验（M4 方案 §8.1 第 2 步；全部在进激活之前做完）。
//!
//! | 校验 | 失败码 |
//! | --- | --- |
//! | ① `api` 范围覆盖 [`crate::CONTRACT_VERSION`] | `wasm.api_version` |
//! | ①′ 宿主事件表整表自洽：每行声明的分支 == 载荷类型的 `HostPayload::VARIANT`（错配的行会让宿主 → guest 静默投错分支），且**每个变体分支只被一行绑**（两行自洽却绑同一分支 → 宿主 → guest 也会静默投到同一分支）；整张表逐行拒 | `wasm.interface_missing` |
//! | ② `subscribe` / `emit` 的事件名都在宿主事件表里 | `wasm.interface_missing` |
//! | ②′ `subscribe` / `emit` 里同一事件不重复出现（重复项会挂两条 hook、guest 的 `on-event` 被调两次） | `wasm.manifest` |
//! | ③ 组件 import 的每个**宿主**接口宿主都认识（`cordis:plugin/` 包里的四个能力接口，精确到契约版本） | `wasm.interface_missing` |
//! | ③a 类型接口 `cordis:plugin/event-types@0.1.0`（§7.1 的 `event-payload` 变体）：**放行**（没有函数、不要能力、宿主不绑；用了事件接口的组件会顺带 import 它） | 不拒 |
//! | ③′ 组件 import 了 `wasi:*`：**放行**（wasm32-wasip2 的 std 必然带进这些 import），但宿主一个都不绑、真调用就 trap（D-M4-11「不授 WASI」的落点） | 不拒 |
//! | ④ 每个宿主 import 都被清单 `capabilities` 覆盖 | `wasm.capability_denied` |
//! | ⑤ 组件 import 的服务接口满足统一签名约定（不含 `resource`、函数返回 `result<_, string>`；类型化与动态两条路径都要求） | `wasm.interface_unsupported` |
//! | ⑥ `subscribe` 非空时组件确实导出了 `on-events` | `wasm.interface_missing` |
//! | ⑦ `emit` 非空时组件确实 import 了 `events-in` | `wasm.interface_missing` |
//!
//! **服务接口不在宿主表里**（v1.1，§5.4）：`cordis:plugin/` 之外的包是服务接口，只查「是否满足
//! 统一签名约定」（⑤：`result<_, string>` + 不含 `resource`，宿主绑定表认识的类型化路径与 T6 的动态
//! 路径都要求这一条），不查「宿主认不认识」。**`wasi:` 前缀单列一条**（③′）：**放行 import、但
//! 一律不授能力**（D-M4-11）——guest 按 `--target wasm32-wasip2` 编，那套 std 在链接期必然带进
//! 十几个 `wasi:*` import（T4 实测 16 个），所以不能在加载前按「不认识的 import」拒（那会让
//! `wasm32-wasip2` 的任何插件都装不上）；「不授」落在宿主侧：一个 `wasi:*` 都不绑，真调用即 trap
//! （`wasm.trap`）。**不是**动态服务接口走不通（不能把 `wasm.interface_unsupported` 甩给 WASI）。
//! `WasmConfig.dynamic_services = false`（D-M4-27 的回退开关）时，**宿主绑定表不认识**的服务接口
//! 一律按 `wasm.interface_missing` 拒（表里认识的走类型化路径，不受这个开关影响；T5）。

use cordis_core::{CordisError, ErrorCode};
use semver::Version;
use wasmtime::component::types::ComponentItem;
use wasmtime::component::{Component, Type};
use wasmtime::Engine;

use crate::capability::{
    is_host_interface, Capability, EVENT_TYPES_INTERFACE, HOST_INTERFACES, ON_EVENTS_INTERFACE,
};
use crate::contract::Contract;
use crate::manifest::Manifest;
use crate::CONTRACT_VERSION;

/// 加载前校验（§8.1 第 2 步）：`manifest` + 编译好的 `component` 对 `contract` 逐条查，任一不过返回
/// 对应的 `wasm.*` 错（见模块文档的表）。
///
/// `dynamic_services` 是 [`crate::WasmConfig::dynamic_services`]（默认 `true`）。
pub fn validate(
    manifest: &Manifest,
    component: &Component,
    engine: &Engine,
    contract: &Contract,
    dynamic_services: bool,
) -> Result<(), CordisError> {
    // ① api 范围覆盖宿主契约版本（§6.5：范围覆盖才算兼容；消息给「插件要求范围 + 宿主版本」）。
    let host_version =
        Version::parse(CONTRACT_VERSION).expect("CONTRACT_VERSION must be a valid semver version");
    if !manifest.api_matches(&host_version) {
        return Err(CordisError::new(
            ErrorCode::WasmApiVersion,
            format!(
                "plugin `{}`: manifest api range `{}` does not cover host contract version {}",
                manifest.name, manifest.api_range, CONTRACT_VERSION
            ),
        ));
    }

    // ①′ 宿主事件表整表的载荷绑定自洽（major 1）：每行「声明成 `variant` 的分支」必须等于它的载荷类型
    //     实际编出的分支（`HostPayload::VARIANT`）。错配的行（把 `u32` 绑到声明成 `hello-zap` 的行上）会让
    //     宿主 → guest 把 `HelloPing` 静默投到 `hello-ping`。这里对整张表逐行拒（不看清单引用了哪几行 ——
    //     宿主把表配错就该响）：`wasm.interface_missing`，消息给事件名、声明的分支与载荷类型实际的分支。
    for event in contract.events() {
        if let Some(payload_variant) = event.misbound_branch() {
            return Err(CordisError::new(
                ErrorCode::WasmInterfaceMissing,
                format!(
                    "plugin `{}`: host event table row `{}` declares variant `{}` but its payload type encodes to variant `{payload_variant}` (the event table row is mis-bound: a payload type and the variant branch of an event table row must match)",
                    manifest.name, event.name, event.variant
                ),
            ));
        }
        // 整表变体唯一（复审 minor 1）：两行**各自自洽**却绑到同一个变体分支时，guest → 宿主会在 emit 那一刻
        // 被歧义串拦住，但宿主 → guest 仍会把那个分支静默投进 guest（两行挂的 hook 接的是同一个 `Event<T>`）。
        // 所以对每行再查一次「绑这个变体的行只有它自己」——不唯一就拒（`wasm.interface_missing`，消息列出
        // 绑这个分支的所有事件名与分支名；口径同 §4.14.2 ⑨ 的歧义串）。
        let same_variant = contract.events_for_variant(event.variant);
        if same_variant.len() > 1 {
            let names = same_variant
                .iter()
                .map(|row| row.name)
                .collect::<Vec<_>>()
                .join(", ");
            return Err(CordisError::new(
                ErrorCode::WasmInterfaceMissing,
                format!(
                    "plugin `{}`: host event table rows [{names}] all bind variant `{}` (row `{}` included); each event-payload branch must be bound by exactly one row (the host event table is ambiguous)",
                    manifest.name, event.variant, event.name
                ),
            ));
        }
    }

    // ② subscribe / emit：同一事件不重复出现（minor 2：重复项会挂两条 hook、guest 的 `on-event` 被调两次），
    //    且事件名都在宿主事件表里（事件归宿主，§6.1）。
    for (field, names) in [("subscribe", &manifest.subscribe), ("emit", &manifest.emit)] {
        let mut seen: Vec<&str> = Vec::new();
        for event in names {
            if seen.contains(&event.as_str()) {
                return Err(CordisError::new(
                    ErrorCode::WasmManifest,
                    format!(
                        "plugin `{}`: manifest `{field}` lists event `{event}` more than once (list each event once)",
                        manifest.name
                    ),
                ));
            }
            seen.push(event.as_str());
            if contract.event(event).is_none() {
                return Err(CordisError::new(
                    ErrorCode::WasmInterfaceMissing,
                    format!(
                        "plugin `{}`: manifest `{field}` names event `{event}` which is not in the host event table",
                        manifest.name
                    ),
                ));
            }
        }
    }

    let component_type = component.component_type();
    let mut imports_events_in = false;

    // ③ + ④ + ⑤：逐条看组件的 import。
    for (name, external) in component_type.imports(engine) {
        if is_host_interface(name) {
            // ③a 类型接口 `cordis:plugin/event-types@0.1.0`（§7.1 的 `event-payload`）：没有函数、不要求
            //     能力声明、宿主也不用绑 —— 只要用了事件接口（import `events-in` / export `on-events`），
            //     wit-bindgen 就会让组件顺带 import 它。放行（不是「宿主不认识的接口」）。
            if name == EVENT_TYPES_INTERFACE {
                continue;
            }
            // ③ 宿主接口：必须在宿主接口表里（精确匹配含契约版本的全名）。
            let Some(interface) = contract.host_interface(name) else {
                let known = HOST_INTERFACES
                    .iter()
                    .map(|iface| iface.name)
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(CordisError::new(
                    ErrorCode::WasmInterfaceMissing,
                    format!(
                        "plugin `{}`: component imports host interface `{name}` which the host does not know (host contract {} knows: {known})",
                        manifest.name, CONTRACT_VERSION
                    ),
                ));
            };
            if name == Capability::Event.interface_name() {
                imports_events_in = true;
            }
            // ④ 能力覆盖：清单 `capabilities` 必须声明这个接口对应的能力。
            if !manifest.has_capability(interface.capability) {
                return Err(CordisError::new(
                    ErrorCode::WasmCapabilityDenied,
                    format!(
                        "plugin `{}`: component imports host interface `{name}` but manifest capabilities do not declare `{}` (add `{}` to capabilities)",
                        manifest.name,
                        interface.capability.as_str(),
                        interface.capability.as_str()
                    ),
                ));
            }
        } else if name.starts_with("wasi:") {
            // ③′ WASI 的 import 放行、但**一律不授**（D-M4-11）。
            //
            // 为什么不是「见到 wasi:* 就拒」：guest 是按 --target wasm32-wasip2 编的，那套标准库
            // （std）在链接期必然带进 16 个 wasi:* import（cli/stdout、cli/environment、io/poll、
            // clocks/*、cli/terminal-* 等）——哪怕插件一行 WASI 都不调。若在加载前按「不认识的
            // import」拒掉，wasm32-wasip2 的任何插件都装不上（§8.7 的 hello 就是这种）。
            //
            // 「不授 WASI」的可观察口径落在**绑不绑 + 调了就怎样**，不落在「能不能 import」：
            // 宿主一个 wasi:* 都不绑（adapter 里只给 wasi:* 兜 trap stub，见 check_unbound_imports），
            // 所以插件真去调 wasi:cli/exit 或 wasi:cli/stdout::write 只会拿到一次 wasm.trap。
            // 这条分支什么都不做（= 放行）：不留空绑定，判据在宿主侧。
        } else if name.contains(':') {
            // 服务接口（v1.1：不在宿主表里；§8.1 第 2 步 ⑤）。
            //
            // T5 起分两档：宿主绑定表认识的（`bind_service!`）走类型化代理，**不受**
            // `dynamic_services` 开关影响；不认识的（表里没有）才由动态桥接（T6）——
            // `dynamic_services = false` 时一律 `wasm.interface_missing`（D-M4-27 的回退开关）。
            if !dynamic_services && contract.service_binding(name).is_none() {
                return Err(CordisError::new(
                    ErrorCode::WasmInterfaceMissing,
                    format!(
                        "plugin `{}`: component imports service interface `{name}` but dynamic_services is disabled and the host has no binding for it",
                        manifest.name
                    ),
                ));
            }
            // 服务函数统一 `result<_, string>`（D-M4-12 / W-12）：两条路径都查（含 resource → 不支持）。
            check_dynamic_interface(&manifest.name, name, &external.ty, engine)?;
        } else {
            // 既不是宿主包也不是包限定的服务接口：宿主不认识的 import（裸函数 / 裸实例）。
            return Err(CordisError::new(
                ErrorCode::WasmInterfaceMissing,
                format!(
                    "plugin `{}`: component imports unknown interface `{name}`",
                    manifest.name
                ),
            ));
        }
    }

    // ⑥ subscribe 非空 ⇒ 组件确实导出了 on-events。
    if !manifest.subscribe.is_empty()
        && component_type
            .get_export(engine, ON_EVENTS_INTERFACE)
            .is_none()
    {
        return Err(CordisError::new(
            ErrorCode::WasmInterfaceMissing,
            format!(
                "plugin `{}`: manifest subscribes to [{}] but component does not export `{ON_EVENTS_INTERFACE}`",
                manifest.name,
                manifest.subscribe.join(", ")
            ),
        ));
    }

    // ⑦ emit 非空 ⇒ 组件确实 import 了 events-in。
    if !manifest.emit.is_empty() && !imports_events_in {
        return Err(CordisError::new(
            ErrorCode::WasmInterfaceMissing,
            format!(
                "plugin `{}`: manifest emits [{}] but component does not import `{}`",
                manifest.name,
                manifest.emit.join(", "),
                Capability::Event.interface_name()
            ),
        ));
    }

    Ok(())
}

/// 服务接口的统一签名约定（§8.1 第 2 步 ⑤ / D-M4-12 / D-M4-24 / D-M4-25）：
///
/// - 含 `resource`（resource 句柄只能在同一个 `Store` 里传）→ `wasm.interface_unsupported`；
/// - 函数的返回类型不是 `result<_, string>`（没有 string 错误通道）→ `wasm.interface_unsupported`。
///
/// 这两条对服务接口的**两条路径都成立**（宿主绑定表认识的类型化代理与 T6 的动态桥；T5 起
/// `validate` 对表里认识的类型化服务接口 import 也跑这份检查，评审 minor 2），所以错误消息不再写
/// 「走不通动态路径」。消息里带接口全名与触发它的函数 / 参数（§7.5）。
fn check_dynamic_interface(
    plugin: &str,
    interface: &str,
    item: &ComponentItem,
    engine: &Engine,
) -> Result<(), CordisError> {
    let ComponentItem::ComponentInstance(instance) = item else {
        return Err(unsupported(
            plugin,
            interface,
            "the import is not an interface instance",
        ));
    };
    for (name, external) in instance.exports(engine) {
        match &external.ty {
            ComponentItem::Resource(_) => {
                return Err(unsupported(plugin, interface, format!("resource `{name}`")));
            }
            ComponentItem::ComponentFunc(function) => {
                for (param, ty) in function.params() {
                    if contains_resource(&ty) {
                        return Err(unsupported(
                            plugin,
                            interface,
                            format!("function `{name}` parameter `{param}` uses a resource"),
                        ));
                    }
                }
                let results: Vec<Type> = function.results().collect();
                for ty in &results {
                    if contains_resource(ty) {
                        return Err(unsupported(
                            plugin,
                            interface,
                            format!("function `{name}` result uses a resource"),
                        ));
                    }
                }
                let has_error_channel = results.len() == 1
                    && matches!(&results[0], Type::Result(result) if result.err() == Some(Type::String));
                if !has_error_channel {
                    return Err(unsupported(
                        plugin,
                        interface,
                        format!(
                            "function `{name}` does not return `result<_, string>` (no string error channel)"
                        ),
                    ));
                }
            }
            ComponentItem::Type(ty) => {
                if contains_resource(ty) {
                    return Err(unsupported(
                        plugin,
                        interface,
                        format!("type `{name}` uses a resource"),
                    ));
                }
            }
            ComponentItem::ComponentInstance(inner) => {
                check_dynamic_interface(
                    plugin,
                    interface,
                    &ComponentItem::ComponentInstance(inner.clone()),
                    engine,
                )?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// 服务接口不满足统一签名约定的错误：`wasm.interface_unsupported`，消息带接口全名与触发点。
///
/// 措辞按评审 minor 2 改准：约束对**类型化与动态两条路径都成立**（不是「走不通动态路径」——
/// 宿主绑定表认识的类型化服务接口 import 也会跑到这里）。
fn unsupported(plugin: &str, interface: &str, detail: impl std::fmt::Display) -> CordisError {
    CordisError::new(
        ErrorCode::WasmInterfaceUnsupported,
        format!(
            "plugin `{plugin}`: service interface `{interface}` violates the service function convention (`result<_, string>`, no `resource`; both the typed and the dynamic path require it): {detail}"
        ),
    )
}

/// 类型里是否含 resource（`own<T>` / `borrow<T>` 或任意嵌套里的 resource）。
fn contains_resource(ty: &Type) -> bool {
    match ty {
        Type::Own(_) | Type::Borrow(_) => true,
        Type::List(list) => contains_resource(&list.ty()),
        Type::Map(map) => contains_resource(&map.key()) || contains_resource(&map.value()),
        Type::Record(record) => record.fields().any(|field| contains_resource(&field.ty)),
        Type::Tuple(tuple) => tuple.types().any(|ty| contains_resource(&ty)),
        Type::Variant(variant) => variant
            .cases()
            .any(|case| case.ty.as_ref().is_some_and(contains_resource)),
        Type::Option(option) => contains_resource(&option.ty()),
        Type::Result(result) => {
            result.ok().is_some_and(|ty| contains_resource(&ty))
                || result.err().is_some_and(|ty| contains_resource(&ty))
        }
        Type::FixedLengthList(list) => contains_resource(&list.ty()),
        Type::Future(future) => future.ty().is_some_and(|ty| contains_resource(&ty)),
        Type::Stream(stream) => stream.ty().is_some_and(|ty| contains_resource(&ty)),
        _ => false,
    }
}
