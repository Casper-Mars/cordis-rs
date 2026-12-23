//! 动态服务桥（M4 方案 §1.3.3 / §6.4 动态桥那一栏 / §7.5 的两个既有码 / §8.2 第二条路径 / §8.8 的异常行；
//! D-M4-21 / 22 / 24 / 25 / 26 / 27）：`cordis-wasm` 内置、宿主**不认识**的服务接口走的那条路。
//!
//! ## 两条边（§8.2）
//!
//! | 边 | 什么时候 | 做什么 | 失败 |
//! | --- | --- | --- | --- |
//! | 提供（`start` 成功后） | 组件 export 的接口**不在**宿主绑定表里 | 造一个 [`WasmService`] 句柄（提供方实例槽 + 接口的 export 类型），`ctx.provide_named(接口全名, 句柄)` 登记进内核（内核名 = 接口全名，带版本；同名冲突照旧 `lifecycle.service_conflict`） | `wasm.interface_missing`（`dynamic_services` 关掉时） |
//! | 消费（建 `Linker` 时） | 组件 import 的接口**不在**宿主绑定表里 | 取 `ctx.service(接口全名)` → 必须是对应 [`WasmService`] → **激活期结构比对**（consumer 的 import 类型 vs provider 的 export 类型，按函数名 / 参数类型 / 返回类型逐项比）→ 一致就为每个 import 函数建 `LinkerInstance::func_new` 转发函数（`Func::call` 把 `Val` 转给提供方的 export） | 不是动态句柄 / 类型对不上 → `wasm.interface_mismatch`（消息给接口全名与两边类型摘要） |
//!
//! ## `Val` 转发与错误语义（§8.2 / D-M4-26）
//!
//! 动态接口的函数统一 `result<_, string>`（加载前 `validate` 的 ⑤ 查：含 `resource` 或返回不是
//! `result<_, string>` → `wasm.interface_unsupported`，D-M4-25）。所以桥接层有一个**错误通道**：
//!
//! - 提供方在调用里 trap / 超限 → 宿主的 `func_new` 闭包**不把自己 trap 掉**（那会把 consumer 也炸成
//!   `Failed`，级联失败）—— 把 `err("<原因>")` 放进这次调用的返回值（消息带提供方插件名），consumer
//!   那次调用只拿到 `err`、**不级联**；提供方的实例账本落 `Failed`（`registry.fail`），之后再调仍是
//!   `err`（`SlotPhase::Failed`，不重复 trap）。
//! - 重入（A→B→A）→ 提供方实例的 `Store` 还在外层调用里（`InstanceSlot` 的借用位）→ 返回
//!   `err("… reentrant …")`（消息带提供方插件名与接口 / 函数），不级联（W-17 的边界）。
//! - 提供方没了 / 停了 → `err("… unavailable …")`。
//!
//! `func_new` 的闭包要 `Send + Sync`，不能捕获 `Rc`：和类型化路径一样，动态句柄挂在消费方
//! `Store` 的 `HostState`（`AdapterCtx` 的 `dynamic_services` 表）里，闭包只捕获接口 / 函数名，
//! 调用时按接口全名从 `store.data()` 取回 [`WasmService`]。
//!
//! ## 本模块不做的（边界）
//!
//! 不做原生消费者（Rust 类型躲不开，§1.3.3）、不做跨 Store 的 resource 传值、不做同步回调链
//! （重入统一 `err`）。`dynamic_services = false`（D-M4-27 的回退开关）时两条边都不走：宿主不认识
//! 的服务接口一律 `wasm.interface_missing`（退回「宿主认识所有服务接口」）。

use std::collections::BTreeMap;
use std::fmt;
use std::rc::{Rc, Weak};

use cordis_core::ErrorCode;
use wasmtime::component::types::{ComponentFunc, ComponentItem};
use wasmtime::component::{Type, Val};
use wasmtime::Engine;

use crate::adapter::InstanceSlot;

/// 动态服务句柄（§8.2 第 3 步）：`ctx.provide_named(接口全名, WasmService)` 登记进内核的那个值。
///
/// **不是给原生消费者 downcast 的**——Rust 侧没有这个接口的类型（§1.3.3）；它只给桥接层用：
/// 消费方激活时取出来做类型比对、为每个 import 函数建 `func_new` 转发。宿主 / 测试要直接调一次动态
/// 服务函数时用 [`WasmService::call`]（按接口全名从 `ctx.service(name)` 拿到句柄再 downcast）。
///
/// 只持提供方实例槽的**弱**引用：提供方退役之后句柄还在（内核服务表里那条 effect 会先退役），但调用
/// 回 `Err("… the provider instance is gone")`，不拖住旧 `Store`。
pub struct WasmService {
    slot: Weak<InstanceSlot>,
    plugin: String,
    interface: String,
    /// 提供方组件 export 的那个接口的类型（结构比对的右边；比对要用 `Engine` 现算）。
    export_type: ComponentItem,
    /// 提供方 export 的每个函数的签名（参数名 + 类型 / 返回类型），构造时从 `export_type` 摘出来。
    ///
    /// 用来在**进 guest 之前**校宿主传进来的 `Val` 形状（评审 minor 1）：形状不对就直接回 `Err`，
    /// 不调 `Func::call`（wasmtime 对任何一次失败的 `Func::call` 都会把那个 `Store` 置毒，之后再进
    /// 就是 `cannot enter component instance`）——提供方实例因此不落 `Failed`、不涨 `traps`。
    functions: BTreeMap<String, FunctionSpec>,
}

/// 一个动态服务函数的签名（参数名 + 类型、返回类型）：只给 `WasmService::call` 的 `Val` 形状校验用。
#[derive(Debug, Clone)]
struct FunctionSpec {
    params: Vec<(String, Type)>,
}

impl fmt::Debug for WasmService {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WasmService")
            .field("plugin", &self.plugin)
            .field("interface", &self.interface)
            .finish()
    }
}

impl WasmService {
    /// 构造（适配器在登记动态服务 export 时建一个）：顺手从 `export_type` `engine` 摘出函数签名
    /// （`Val` 形状校验的表）。
    pub(crate) fn new(
        slot: Weak<InstanceSlot>,
        plugin: String,
        interface: String,
        export_type: ComponentItem,
        engine: &Engine,
    ) -> Self {
        let functions = interface_functions(engine, &export_type);
        Self {
            slot,
            plugin,
            interface,
            export_type,
            functions,
        }
    }

    /// 提供方插件名（清单名；错误消息与日志用）。
    pub fn plugin(&self) -> &str {
        &self.plugin
    }

    /// 服务接口全名（组件 export 的那个，含版本）。
    pub fn interface(&self) -> &str {
        &self.interface
    }

    /// 提供方 export 的接口类型（结构比对的右边；`func_new` 绑定前由消费方经 [`compare_interface_types`] 比）。
    pub(crate) fn export_type(&self) -> &ComponentItem {
        &self.export_type
    }

    /// 按 `Val` 调提供方 export 的一个函数（`Func::call` 的 `Val` 面；§8.2 的转发）。
    ///
    /// 返回的是**提供方函数的原始结果值**（通常是 `Val::Result(Ok(...))`，因为动态接口统一
    /// `result<_, string>`）；失败统一成 `Err(String)`（消息里带提供方插件名）：
    ///
    /// - 提供方实例没了 / 停了 / 失败过 → `unavailable`；
    /// - 重入（A→B→A，提供方 `Store` 还在外层调用里）→ `reentrant`；
    /// - 提供方调用里出错（trap / 超限 / wasmtime 的进 guest 失败）→ 这次调用是 `Err`，且提供方实例
    ///   账本落 `Failed`（之后仍是 `Err`，不重复 trap）；
    /// - **宿主传错 `Val` 形状 / 函数名**（评审 minor 1）→ **在进 guest 之前**按提供方 export 的签名
    ///   校掉，直接回 `Err`：不调 `Func::call`（wasmtime 会把失败的调用之后那个 `Store` 置毒，之后
    ///   再进是 `cannot enter component instance`）、**不落 `Failed`、不涨 `traps`**、提供方实例之后
    ///   还能照常调，也不打故障日志。
    ///
    /// 消费方不跟着失败（D-M4-26 的隔离）：调用方看到的就是这个 `Err(String)`。
    pub fn call(&self, func: &str, params: &[Val]) -> Result<Vec<Val>, String> {
        let Some(spec) = self.functions.get(func) else {
            let known: Vec<&str> = self.functions.keys().map(String::as_str).collect();
            return Err(format!(
                "plugin `{}`: dynamic service `{}` has no function `{func}` (functions: {})",
                self.plugin,
                self.interface,
                known.join(", ")
            ));
        };
        if let Err(reason) = validate_params(spec, params) {
            return Err(format!(
                "plugin `{}`: dynamic service `{}` / `{func}` was called with a wrong `Val` shape: {reason} (the provider instance was not entered)",
                self.plugin, self.interface
            ));
        }
        let Some(slot) = self.slot.upgrade() else {
            return Err(format!(
                "{}: plugin `{}`: dynamic service `{}` / `{func}` is unavailable (the provider instance is gone)",
                ErrorCode::WasmStopped.as_str(),
                self.plugin,
                self.interface
            ));
        };
        slot.call_dynamic(&self.interface, func, params)
            .map_err(|error| format!("{}: {}", error.code.as_str(), error.message))
    }
}

/// 从提供方 export 的接口类型里摘出每个函数的签名（参数名 + 类型 / 返回类型）：`Val` 形状校验用。
fn interface_functions(engine: &Engine, item: &ComponentItem) -> BTreeMap<String, FunctionSpec> {
    let ComponentItem::ComponentInstance(instance) = item else {
        return BTreeMap::new();
    };
    instance
        .exports(engine)
        .filter_map(|(name, external)| {
            let ComponentItem::ComponentFunc(function) = external.ty else {
                return None;
            };
            let params = function
                .params()
                .map(|(param, ty)| (param.to_owned(), ty))
                .collect();
            Some((name.to_owned(), FunctionSpec { params }))
        })
        .collect()
}

/// 校一次 `WasmService::call` 的 `Val` 形状：参数个数 + 每个参数的类型结构（评审 minor 1）。
fn validate_params(spec: &FunctionSpec, params: &[Val]) -> Result<(), String> {
    if spec.params.len() != params.len() {
        return Err(format!(
            "expected {} parameter(s), got {}",
            spec.params.len(),
            params.len()
        ));
    }
    for ((name, ty), value) in spec.params.iter().zip(params) {
        validate_val(value, ty).map_err(|reason| format!("parameter `{name}`: {reason}"))?;
    }
    Ok(())
}

/// 一个 `Val` 是否与 WIT 类型 `ty` 的结构相符（递归；只认动态路径能表达的值类型）。
fn validate_val(value: &Val, ty: &Type) -> Result<(), String> {
    let mismatch = || {
        format!(
            "expected `{}`, got {}",
            describe_type(ty),
            describe_val(value)
        )
    };
    match (ty, value) {
        (Type::Bool, Val::Bool(_)) => Ok(()),
        (Type::S8, Val::S8(_)) => Ok(()),
        (Type::U8, Val::U8(_)) => Ok(()),
        (Type::S16, Val::S16(_)) => Ok(()),
        (Type::U16, Val::U16(_)) => Ok(()),
        (Type::S32, Val::S32(_)) => Ok(()),
        (Type::U32, Val::U32(_)) => Ok(()),
        (Type::S64, Val::S64(_)) => Ok(()),
        (Type::U64, Val::U64(_)) => Ok(()),
        (Type::Float32, Val::Float32(_)) => Ok(()),
        (Type::Float64, Val::Float64(_)) => Ok(()),
        (Type::Char, Val::Char(_)) => Ok(()),
        (Type::String, Val::String(_)) => Ok(()),
        (Type::List(list), Val::List(values)) => {
            let element = list.ty();
            for (index, value) in values.iter().enumerate() {
                validate_val(value, &element)
                    .map_err(|reason| format!("element {index}: {reason}"))?;
            }
            Ok(())
        }
        (Type::FixedLengthList(list), Val::FixedLengthList(values)) => {
            let element = list.ty();
            if values.len() != list.len() as usize {
                return Err(format!(
                    "expected {} element(s), got {}",
                    list.len(),
                    values.len()
                ));
            }
            for (index, value) in values.iter().enumerate() {
                validate_val(value, &element)
                    .map_err(|reason| format!("element {index}: {reason}"))?;
            }
            Ok(())
        }
        (Type::Map(map), Val::Map(entries)) => {
            for (key, value) in entries {
                validate_val(key, &map.key()).map_err(|reason| format!("map key: {reason}"))?;
                validate_val(value, &map.value())
                    .map_err(|reason| format!("map value: {reason}"))?;
            }
            Ok(())
        }
        (Type::Record(record), Val::Record(fields)) => {
            let expected: Vec<_> = record.fields().collect();
            if expected.len() != fields.len() {
                return Err(format!(
                    "expected {} field(s), got {}",
                    expected.len(),
                    fields.len()
                ));
            }
            for (field, (name, value)) in expected.iter().zip(fields) {
                if field.name != name {
                    return Err(format!("expected field `{}`, got `{name}`", field.name));
                }
                validate_val(value, &field.ty)
                    .map_err(|reason| format!("field `{name}`: {reason}"))?;
            }
            Ok(())
        }
        (Type::Tuple(tuple), Val::Tuple(values)) => {
            let expected: Vec<Type> = tuple.types().collect();
            if expected.len() != values.len() {
                return Err(format!(
                    "expected {} element(s), got {}",
                    expected.len(),
                    values.len()
                ));
            }
            for (index, (value, ty)) in values.iter().zip(expected.iter()).enumerate() {
                validate_val(value, ty).map_err(|reason| format!("element {index}: {reason}"))?;
            }
            Ok(())
        }
        (Type::Variant(variant), Val::Variant(name, payload)) => {
            let Some(case) = variant.cases().find(|case| case.name == name) else {
                return Err(format!("unknown variant case `{name}`"));
            };
            match (case.ty, payload) {
                (Some(ty), Some(value)) => validate_val(value, &ty),
                (None, None) => Ok(()),
                (Some(ty), None) => Err(format!(
                    "variant case `{name}` expects a `{}` payload",
                    describe_type(&ty)
                )),
                (None, Some(_)) => Err(format!("variant case `{name}` takes no payload")),
            }
        }
        (Type::Enum(enum_), Val::Enum(name)) => {
            if enum_.names().any(|case| case == name) {
                Ok(())
            } else {
                Err(format!("unknown enum case `{name}`"))
            }
        }
        (Type::Option(option), Val::Option(payload)) => match payload {
            Some(value) => validate_val(value, &option.ty()),
            None => Ok(()),
        },
        (Type::Result(result), Val::Result(outcome)) => match outcome {
            Ok(payload) => match (result.ok(), payload) {
                (Some(ty), Some(value)) => validate_val(value, &ty),
                (None, None) => Ok(()),
                (Some(ty), None) => Err(format!(
                    "result ok payload expects a `{}`",
                    describe_type(&ty)
                )),
                (None, Some(_)) => Err("result has no ok payload".to_owned()),
            },
            Err(payload) => match (result.err(), payload) {
                (Some(ty), Some(value)) => validate_val(value, &ty),
                (None, None) => Ok(()),
                (Some(ty), None) => Err(format!(
                    "result err payload expects a `{}`",
                    describe_type(&ty)
                )),
                (None, Some(_)) => Err("result has no err payload".to_owned()),
            },
        },
        (Type::Flags(flags), Val::Flags(names)) => {
            for name in names {
                if !flags.names().any(|flag| flag == name) {
                    return Err(format!("unknown flag `{name}`"));
                }
            }
            Ok(())
        }
        (Type::Own(_) | Type::Borrow(_), Val::Resource(_)) => Ok(()),
        (Type::Future(_) | Type::Stream(_) | Type::ErrorContext, _) => Err(format!(
            "type `{}` is not supported on the dynamic path",
            describe_type(ty)
        )),
        _ => Err(mismatch()),
    }
}

/// 一个 `Val` 的短名（`Val` 形状校验的错消息用）。
fn describe_val(value: &Val) -> &'static str {
    match value {
        Val::Bool(_) => "bool",
        Val::S8(_) => "s8",
        Val::U8(_) => "u8",
        Val::S16(_) => "s16",
        Val::U16(_) => "u16",
        Val::S32(_) => "s32",
        Val::U32(_) => "u32",
        Val::S64(_) => "s64",
        Val::U64(_) => "u64",
        Val::Float32(_) => "f32",
        Val::Float64(_) => "f64",
        Val::Char(_) => "char",
        Val::String(_) => "string",
        Val::List(_) => "list",
        Val::Map(_) => "map",
        Val::Record(_) => "record",
        Val::Tuple(_) => "tuple",
        Val::Variant(..) => "variant",
        Val::Enum(_) => "enum",
        Val::Option(_) => "option",
        Val::Result(_) => "result",
        Val::Flags(_) => "flags",
        Val::Resource(_) => "resource",
        Val::Future(_) => "future",
        Val::Stream(_) => "stream",
        Val::ErrorContext(_) => "error-context",
        Val::FixedLengthList(_) => "fixed-length list",
    }
}

/// 激活期的结构比对（§8.2 第 3 步 / D-M4-24）：consumer 的 import 类型 vs provider 的 export 类型。
///
/// 逐项比：consumer **要求的**每个导出都必须在 provider 里，且函数的**名字 / 参数类型（按序）/ 返回
/// 类型（按序）**与导出类型（`type X = …`）结构一致。参数名不参与比较（canonical ABI 只认类型）。
///
/// **命名类型按名对齐**（评审 minor 5）：consumer 导出的 `type X = …` 必须在 provider 的 export 里
/// **同名**存在，再比结构（`Type` 的结构等值）；名字不同 / 缺一个都算失配（`wasm.interface_mismatch`）。
/// 本卡只比顶层导出名（接口的 `type X`），不追嵌套名字空间。
///
/// **consumer 是子集**（实现口径，评审看）：组件类型里 consumer 的 import 接口只列**它真用到的函数**
/// （wit-bindgen 会把没调用的函数裁掉），provider 的 export 接口是完整实现——所以按 component-model 的
/// 实例子类型口径：**provider 多出来的导出不算失配**（consumer 没要求它），consumer 要求的缺一个 /
/// 签名不对就是 `Err(原因)`（一句话，调用方拼进 `wasm.interface_mismatch` 的消息，并附两边类型摘要）。
pub(crate) fn compare_interface_types(
    engine: &Engine,
    consumer: &ComponentItem,
    provider: &ComponentItem,
) -> Result<(), String> {
    let consumer = interface_exports(engine, consumer, "the consumer import")?;
    let provider = interface_exports(engine, provider, "the provider export")?;

    for (name, consumer_item) in &consumer {
        let Some(provider_item) = provider.get(name) else {
            return Err(format!(
                "export `{name}` is required by the consumer import but missing from the provider export"
            ));
        };
        compare_export(engine, name, consumer_item, provider_item)?;
    }
    Ok(())
}

/// 把一个组件接口（`ComponentItem`）的导出收成「名字 → 类型」表；不是接口实例就回 Err。
fn interface_exports(
    engine: &Engine,
    item: &ComponentItem,
    who: &str,
) -> Result<std::collections::BTreeMap<String, ComponentItem>, String> {
    let ComponentItem::ComponentInstance(instance) = item else {
        return Err(format!("{who} is not an interface instance"));
    };
    Ok(instance
        .exports(engine)
        .map(|(name, external)| (name.to_owned(), external.ty))
        .collect())
}

/// 比一个导出的结构：函数按参数 / 返回类型逐项比，类型导出按结构等值比，其余形态不认。
fn compare_export(
    engine: &Engine,
    name: &str,
    consumer: &ComponentItem,
    provider: &ComponentItem,
) -> Result<(), String> {
    match (consumer, provider) {
        (ComponentItem::ComponentFunc(consumer), ComponentItem::ComponentFunc(provider)) => {
            compare_function(name, consumer, provider)
        }
        (ComponentItem::Type(consumer), ComponentItem::Type(provider)) => {
            // 名字已经在 `compare_interface_types` 里按导出名对齐过（同名才走到这里）；这里比结构。
            if consumer == provider {
                Ok(())
            } else {
                Err(format!(
                    "type `{name}` differs: consumer `{}` vs provider `{}`",
                    describe_type(consumer),
                    describe_type(provider)
                ))
            }
        }
        (
            ComponentItem::ComponentInstance(consumer),
            ComponentItem::ComponentInstance(provider),
        ) => {
            // 服务接口不会嵌套导出接口实例；真出现了也按同一套结构比。
            let _ = engine;
            let _ = (consumer, provider);
            Err(format!(
                "nested interface export `{name}` is not supported on the dynamic path"
            ))
        }
        (consumer, provider) => Err(format!(
            "export `{name}` has incompatible kinds: consumer {} vs provider {}",
            item_kind(consumer),
            item_kind(provider)
        )),
    }
}

/// 两个函数的类型比：参数个数 / 每个参数类型（按序）、返回个数 / 每个返回类型（按序）。参数名不比。
fn compare_function(
    name: &str,
    consumer: &ComponentFunc,
    provider: &ComponentFunc,
) -> Result<(), String> {
    let consumer_params: Vec<(String, Type)> = consumer
        .params()
        .map(|(param, ty)| (param.to_owned(), ty))
        .collect();
    let provider_params: Vec<(String, Type)> = provider
        .params()
        .map(|(param, ty)| (param.to_owned(), ty))
        .collect();
    if consumer_params.len() != provider_params.len() {
        return Err(format!(
            "function `{name}` takes {} parameter(s) in the consumer import but {} in the provider export",
            consumer_params.len(),
            provider_params.len()
        ));
    }
    for ((consumer_name, consumer_ty), (provider_name, provider_ty)) in
        consumer_params.iter().zip(provider_params.iter())
    {
        if consumer_ty != provider_ty {
            return Err(format!(
                "function `{name}` parameter `{consumer_name}` has type `{}` in the consumer import but `{}` (`{provider_name}`) in the provider export",
                describe_type(consumer_ty),
                describe_type(provider_ty)
            ));
        }
    }
    let consumer_results: Vec<Type> = consumer.results().collect();
    let provider_results: Vec<Type> = provider.results().collect();
    if consumer_results.len() != provider_results.len() {
        return Err(format!(
            "function `{name}` returns {} value(s) in the consumer import but {} in the provider export",
            consumer_results.len(),
            provider_results.len()
        ));
    }
    for (index, (consumer_ty, provider_ty)) in consumer_results
        .iter()
        .zip(provider_results.iter())
        .enumerate()
    {
        if consumer_ty != provider_ty {
            return Err(format!(
                "function `{name}` result #{index} has type `{}` in the consumer import but `{}` in the provider export",
                describe_type(consumer_ty),
                describe_type(provider_ty)
            ));
        }
    }
    Ok(())
}

/// 一边类型摘要（`wasm.interface_mismatch` 的消息要给两边摘要，§7.5）：接口的导出列成
/// `{ 函数名: func(参数: 类型, …) -> 返回类型; … }`（按名字排序，便于比对 / 断言）。
pub(crate) fn summarize_interface(engine: &Engine, item: &ComponentItem) -> String {
    match item {
        ComponentItem::ComponentInstance(instance) => {
            let mut entries: Vec<String> = instance
                .exports(engine)
                .map(|(name, external)| match &external.ty {
                    ComponentItem::ComponentFunc(function) => summarize_function(name, function),
                    ComponentItem::Type(ty) => format!("type {name} = {}", describe_type(ty)),
                    ComponentItem::Resource(_) => format!("resource {name}"),
                    other => format!("{name}: {}", item_kind(other)),
                })
                .collect();
            entries.sort();
            format!("{{ {} }}", entries.join("; "))
        }
        ComponentItem::ComponentFunc(function) => summarize_function("<function>", function),
        ComponentItem::Type(ty) => format!("type {}", describe_type(ty)),
        other => item_kind(other).to_owned(),
    }
}

fn summarize_function(name: &str, function: &ComponentFunc) -> String {
    let params: Vec<String> = function
        .params()
        .map(|(param, ty)| format!("{param}: {}", describe_type(&ty)))
        .collect();
    let results: Vec<String> = function.results().map(|ty| describe_type(&ty)).collect();
    if results.is_empty() {
        format!("{name}: func({})", params.join(", "))
    } else {
        format!(
            "{name}: func({}) -> {}",
            params.join(", "),
            results.join(", ")
        )
    }
}

fn item_kind(item: &ComponentItem) -> &'static str {
    match item {
        ComponentItem::ComponentFunc(_) => "a function",
        ComponentItem::CoreFunc(_) => "a core function",
        ComponentItem::Module(_) => "a module",
        ComponentItem::Component(_) => "a component",
        ComponentItem::ComponentInstance(_) => "an interface instance",
        ComponentItem::Type(_) => "a type",
        ComponentItem::Resource(_) => "a resource",
    }
}

/// 类型的人读摘要（`wasm.interface_mismatch` 消息里的「两边类型摘要」用；WIT 记法）。
fn describe_type(ty: &Type) -> String {
    match ty {
        Type::Bool => "bool".to_owned(),
        Type::S8 => "s8".to_owned(),
        Type::U8 => "u8".to_owned(),
        Type::S16 => "s16".to_owned(),
        Type::U16 => "u16".to_owned(),
        Type::S32 => "s32".to_owned(),
        Type::U32 => "u32".to_owned(),
        Type::S64 => "s64".to_owned(),
        Type::U64 => "u64".to_owned(),
        Type::Float32 => "f32".to_owned(),
        Type::Float64 => "f64".to_owned(),
        Type::Char => "char".to_owned(),
        Type::String => "string".to_owned(),
        Type::List(list) => format!("list<{}>", describe_type(&list.ty())),
        Type::Map(map) => format!(
            "map<{}, {}>",
            describe_type(&map.key()),
            describe_type(&map.value())
        ),
        Type::Record(record) => {
            let fields: Vec<String> = record
                .fields()
                .map(|field| format!("{}: {}", field.name, describe_type(&field.ty)))
                .collect();
            format!("record {{ {} }}", fields.join(", "))
        }
        Type::Tuple(tuple) => {
            let types: Vec<String> = tuple.types().map(|ty| describe_type(&ty)).collect();
            format!("tuple<{}>", types.join(", "))
        }
        Type::Variant(variant) => {
            let cases: Vec<String> = variant
                .cases()
                .map(|case| match &case.ty {
                    Some(ty) => format!("{}({})", case.name, describe_type(ty)),
                    None => case.name.to_owned(),
                })
                .collect();
            format!("variant {{ {} }}", cases.join(", "))
        }
        Type::Enum(enum_) => {
            let names: Vec<&str> = enum_.names().collect();
            format!("enum {{ {} }}", names.join(", "))
        }
        Type::Option(option) => format!("option<{}>", describe_type(&option.ty())),
        Type::Result(result) => match (result.ok(), result.err()) {
            (Some(ok), Some(err)) => {
                format!("result<{}, {}>", describe_type(&ok), describe_type(&err))
            }
            (Some(ok), None) => format!("result<{}>", describe_type(&ok)),
            (None, Some(err)) => format!("result<_, {}>", describe_type(&err)),
            (None, None) => "result".to_owned(),
        },
        Type::Flags(flags) => {
            let names: Vec<&str> = flags.names().collect();
            format!("flags {{ {} }}", names.join(", "))
        }
        Type::Own(_) | Type::Borrow(_) => "resource".to_owned(),
        Type::Future(future) => match future.ty() {
            Some(ty) => format!("future<{}>", describe_type(&ty)),
            None => "future".to_owned(),
        },
        Type::Stream(stream) => match stream.ty() {
            Some(ty) => format!("stream<{}>", describe_type(&ty)),
            None => "stream".to_owned(),
        },
        Type::ErrorContext => "error-context".to_owned(),
        Type::FixedLengthList(list) => {
            format!("list<{}, {}>", describe_type(&list.ty()), list.len())
        }
    }
}

/// 把 `err(message)` 写进一次动态服务调用的返回值位置（`func_new` 闭包的失败路径）。
///
/// 动态接口的函数统一 `result<_, string>`（加载前 `validate` 已查）；真遇到别的形状（例如
/// `Factory` 直连绕过 `validate` 造出来的组件）就回 wasmtime 错误——那是宿主侧的类型不符，
/// 不能把一个错的 `Val` 硬塞进结果槽。
pub(crate) fn write_error_result(
    ty: &ComponentFunc,
    results: &mut [Val],
    message: String,
) -> Result<(), wasmtime::Error> {
    let result_types: Vec<Type> = ty.results().collect();
    let is_string_error_result = result_types.len() == 1
        && matches!(&result_types[0], Type::Result(result) if result.err() == Some(Type::String));
    if !is_string_error_result || results.len() != 1 {
        return Err(wasmtime::Error::msg(format!(
            "cordis-wasm: cannot deliver the dynamic service error `{message}`: the service function does not return `result<_, string>`"
        )));
    }
    results[0] = Val::Result(Err(Some(Box::new(Val::String(message)))));
    Ok(())
}

/// 内核 `Rc<dyn Any>` 里的动态句柄 downcast 的便捷面（类型化路径的 `accepts` 是同一形态）。
pub(crate) fn downcast_service(value: &Rc<dyn std::any::Any>) -> Option<Rc<WasmService>> {
    value.clone().downcast::<WasmService>().ok()
}
