//! # build.rs 助手：从清单生成 guest 的 WIT world 与导出胶水（方案 §7.1 / §7.4 / §9.2）
//!
//! 插件作者不手写 world。`build.rs` 里一行 [`generate_world`]：
//!
//! ```ignore
//! fn main() {
//!     cordis_plugin_sdk::build::generate_world("manifest.yaml").expect("generate the guest world");
//! }
//! ```
//!
//! 它做两件事，都写进 `OUT_DIR`：
//!
//! 1. `cordis-plugin-world.wit`：契约包 `cordis:plugin@0.1.0`（与宿主同一份正文，`include_str!` 自
//!    `crates/cordis-wasm/wit/cordis-plugin.wit`）+ 按**清单 `capabilities`** 决定的 `world cordis-guest`
//!    （`log` → import `logs`；`effect` → import `effects`；导出总是有 `lifecycle` 与 `callbacks`）；
//! 2. `cordis_plugin_glue.rs`：`export_plugin!` 展开时 `include!` 的那份 Rust——`wit_bindgen::generate!`
//!    的绑定、`lifecycle` / `callbacks` 两个导出实现（转发给 SDK 的四阶段分派）、`export!`，以及
//!    宿主能力桥 `__CordisBridge`（按 capabilities 生成方法与不生成方法）。
//!
//! **能力面**（M4 / T7 起全支持）：`log` / `timer` / `effect` / `event`（`event` → world 里
//! `import events-in` + 桥方法 `event_emit`）；清单 `subscribe` 非空 → world 里加 `export on-events`
//! 与对应的导出胶水（`__guest_on_event` 分派）。`emit` 非空但 `capabilities` 没声明 `event` 时**在
//! 生成期报错**（没有 `events-in` import 就发不出事件；宿主侧加载前校验也会拒 `capabilities` 没覆盖
//! 的 `events-in` import，这里提前到构建期给可读消息）。
//!
//! **服务接口**（§6.4 / §8.2 / W-12）：服务接口不在清单里（v1.1）。作者在 `build.rs` 里用
//! [`ServiceSet`] 声明「插件自己的服务 WIT 包 + 要 import / export 的接口全名」，交给
//! [`generate_world_with`]：包正文以**嵌套包**写法拼进同一份 inline WIT（`package … { … }`），world 里
//! 按接口全名 `import` / `export`。生成期顺带核对「服务函数统一 `result<_, string>`」（与宿主侧
//! `cordis-wasm` 的加载前校验同一个约定）。
//!
//! 本模块只在宿主侧（build script）跑：读清单、写 `OUT_DIR`。guest 运行时不用它。

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

/// 契约包的正文（与 `crates/cordis-wasm/wit/cordis-plugin.wit` 同一份文件）。
///
/// **这条 `include_str!` 是 guest 与宿主之间的一条构建期耦合**：`guest/` 这个「独立 workspace」不能在
/// 仓库树之外单独编（少了这份 WIT 就编不过）。独立 workspace 的含义是「不在宿主 workspace 的 members
/// 里、有自己的一套构建与 lock」，不是「能整个搬走」——要不要复制一份进 `guest/` 由后续工单定
/// （复制就是两份事实源，本期选同源一份，见 crate 文档的「两处已知耦合」）。
///
/// **级数**：`include_str!` 的路径按**本文件所在目录**（`guest/cordis-plugin-sdk/src/`）算，所以是
/// **三级** `../../../`；下面的 [`CONTRACT_PATH`] 按 **`CARGO_MANIFEST_DIR`**（`guest/cordis-plugin-sdk/`）
/// 算，只需**两级** `../../`。两者指向同一个文件，级数不同别抄错（多写一级指到不存在的路径时 cargo
/// 既不报错也不告警，但每次构建都会重跑 build script）。
const CONTRACT_WIT: &str = include_str!("../../../crates/cordis-wasm/wit/cordis-plugin.wit");

/// 契约正文在仓库里的路径（与上面的 `include_str!` 同一个文件）：给 build script 登记
/// `rerun-if-changed` 用 —— 契约改了要重生成胶水，不然 world 的 import / 类型会旧。
///
/// 相对的是 `CARGO_MANIFEST_DIR`（`guest/cordis-plugin-sdk`），所以是 **两级** `../../`；
/// `include_str!` 那边按源文件目录算是三级（见上条注释）。**这个路径必须存在**：`rerun-if-changed`
/// 指到不存在的文件时 cargo 不报错，但会让 build script 每次都必须重跑（guest 构建永不命中缓存）。
const CONTRACT_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../crates/cordis-wasm/wit/cordis-plugin.wit"
);

/// 生成的 world 名（`export!` 宏的名字由它派生）。
pub const WORLD_NAME: &str = "cordis-guest";

/// `OUT_DIR` 里的 world 文件名。
pub const WORLD_FILE: &str = "cordis-plugin-world.wit";

/// `OUT_DIR` 里的胶水文件名（`export_plugin!` 的 `include!` 目标）。
pub const GLUE_FILE: &str = "cordis_plugin_glue.rs";

/// 从清单读出来、生成 world 要用的三件事。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorldInputs {
    /// 清单 `capabilities`（`log` / `timer` / `effect` / `event`）。
    pub capabilities: Vec<String>,
    /// 清单 `subscribe`（本卡必须为空）。
    pub subscribe: Vec<String>,
    /// 清单 `emit`（本卡必须为空）。
    pub emit: Vec<String>,
}

/// 一次 world 生成要写进去的服务接口（§6.4 / §8.2 / W-12）：插件自己的 WIT 包 + 要 import / export 的
/// 接口全名。
///
/// 服务接口**不看清单**（v1.1）：作者在 `build.rs` 里声明，交给 [`generate_world_with`]。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServiceSet {
    /// 服务接口的 WIT 包正文（每项是一份完整的 `package <ns>:<name>@<version>; …` 文本）。
    pub packages: Vec<String>,
    /// 组件 import 的服务接口全名（如 `cordis:plugin-services/greeter@0.1.0`）。
    pub imports: Vec<String>,
    /// 组件 export 的服务接口全名。
    pub exports: Vec<String>,
}

impl ServiceSet {
    /// 空的服务集合。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 加一份服务接口包正文。
    #[must_use]
    pub fn package(mut self, wit: impl Into<String>) -> Self {
        self.packages.push(wit.into());
        self
    }

    /// 声明组件要 `import` 的服务接口全名（消费方）。
    #[must_use]
    pub fn import(mut self, name: &str) -> Self {
        self.imports.push(name.to_owned());
        self
    }

    /// 声明组件要 `export` 的服务接口全名（提供方）。
    #[must_use]
    pub fn export(mut self, name: &str) -> Self {
        self.exports.push(name.to_owned());
        self
    }
}

/// 一次生成的结果：两段文本 + 写下去的两个路径（作者自己要看时读它们）。
#[derive(Debug, Clone)]
pub struct GeneratedWorld {
    /// 契约 + world 的 WIT 正文（`OUT_DIR/cordis-plugin-world.wit` 的内容）。
    pub wit: String,
    /// 胶水（`OUT_DIR/cordis_plugin_glue.rs` 的内容）。
    pub glue: String,
    /// world 文件写到了哪儿。
    pub wit_path: PathBuf,
    /// 胶水文件写到了哪儿。
    pub glue_path: PathBuf,
    /// 这次生成读到的清单内容（三件事）。
    pub inputs: WorldInputs,
}

/// 按清单生成 world + 胶水（不带服务接口），写进 `OUT_DIR`（环境变量，构建脚本默认；测试里可用
/// [`generate_world_into`]）。
///
/// # Errors
///
/// 清单读不到 / 列表字段的写法不认识 / 出现本卡不支持的能力（`event`）或事件面（非空
/// `subscribe` / `emit`），或 `OUT_DIR` 没设。
pub fn generate_world(manifest_path: impl AsRef<Path>) -> Result<GeneratedWorld, String> {
    generate_world_with(manifest_path, ServiceSet::default())
}

/// 同 [`generate_world`]，另带服务接口（[`ServiceSet`]）：包正文拼进 inline WIT，world 按接口全名
/// `import` / `export`。
///
/// # Errors
///
/// 同 [`generate_world`]，外加：服务包正文缺 `package` 声明、服务函数返回不是 `result<_, string>`、
/// 声明了 import / export 的接口全名在包里找不到。
pub fn generate_world_with(
    manifest_path: impl AsRef<Path>,
    services: ServiceSet,
) -> Result<GeneratedWorld, String> {
    let out_dir = PathBuf::from(env::var("OUT_DIR").map_err(|_| {
        "cordis-plugin-sdk: OUT_DIR is not set (generate_world runs in build.rs)".to_owned()
    })?);
    let manifest_path = manifest_path.as_ref();
    // 两个输入都要登记：清单（capabilities 决定 world 的 import）与**契约正文**（`include_str!` 进来的
    // 那一份 `crates/cordis-wasm/wit/cordis-plugin.wit`：它改了不重生成，胶水里的 import / 类型会旧）。
    println!("cargo:rerun-if-changed={}", manifest_path.display());
    println!("cargo:rerun-if-changed={CONTRACT_PATH}");
    println!("cargo:rerun-if-env-changed=OUT_DIR");
    generate_world_into_with(manifest_path, &out_dir, services)
}

/// 同 [`generate_world_with`]，但不读 `OUT_DIR` 环境变量（测试里给它一个临时目录）。
///
/// # Errors
///
/// 同 [`generate_world_with`]（除 `OUT_DIR` 那一条）。
pub fn generate_world_into(manifest_path: &Path, out_dir: &Path) -> Result<GeneratedWorld, String> {
    generate_world_into_with(manifest_path, out_dir, ServiceSet::default())
}

/// 同 [`generate_world_with`]，但不读 `OUT_DIR` 环境变量（测试里给它一个临时目录）。
///
/// # Errors
///
/// 同 [`generate_world_with`]（除 `OUT_DIR` 那一条）。
pub fn generate_world_into_with(
    manifest_path: &Path,
    out_dir: &Path,
    services: ServiceSet,
) -> Result<GeneratedWorld, String> {
    let source = fs::read_to_string(manifest_path).map_err(|error| {
        format!(
            "cordis-plugin-sdk: cannot read manifest {}: {error}",
            manifest_path.display()
        )
    })?;
    let inputs = parse_manifest(&source)?;
    validate_inputs(&inputs)?;
    validate_services(&services)?;
    let wit = render_wit(&inputs, &services);
    let glue = render_glue(&inputs, &services);

    fs::create_dir_all(out_dir).map_err(|error| {
        format!(
            "cordis-plugin-sdk: cannot create {}: {error}",
            out_dir.display()
        )
    })?;
    let wit_path = out_dir.join(WORLD_FILE);
    let glue_path = out_dir.join(GLUE_FILE);
    fs::write(&wit_path, &wit).map_err(|error| {
        format!(
            "cordis-plugin-sdk: cannot write {}: {error}",
            wit_path.display()
        )
    })?;
    fs::write(&glue_path, &glue).map_err(|error| {
        format!(
            "cordis-plugin-sdk: cannot write {}: {error}",
            glue_path.display()
        )
    })?;

    Ok(GeneratedWorld {
        wit,
        glue,
        wit_path,
        glue_path,
        inputs,
    })
}

/// 清单里的三个列表字段（`key: [a, b]` 形态；本卡只认这一种写法，认不出就报错）。
///
/// 只读生成 world 要用的三件事——清单的其余字段（`name` / `api` / `entry` …）由**宿主**在装载时校验，
/// guest 侧不重复一份（同一份事实只校验一次）。
///
/// # Errors
///
/// 字段写成了别的形状（不是行内列表）。
pub fn parse_manifest(source: &str) -> Result<WorldInputs, String> {
    let capabilities = list_field(source, "capabilities")?;
    let subscribe = list_field(source, "subscribe")?;
    let emit = list_field(source, "emit")?;
    Ok(WorldInputs {
        capabilities,
        subscribe,
        emit,
    })
}

/// 取一个 `key: [...]` 的列表字段；字段缺席回空表（`subscribe` / `emit` 的缺省就是 `[]`，
/// `capabilities` 缺省也是空表）。
fn list_field(source: &str, key: &str) -> Result<Vec<String>, String> {
    for raw_line in source.lines() {
        let line = strip_comment(raw_line);
        let trimmed = line.trim();
        let Some((name, value)) = trimmed.split_once(':') else {
            continue;
        };
        if name.trim() != key {
            continue;
        }
        let value = value.trim();
        let Some(inner) = value
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        else {
            return Err(format!(
                "cordis-plugin-sdk: manifest field '{key}' must be an inline list like [a, b] (got {value})"
            ));
        };
        let mut items = Vec::new();
        for item in inner.split(',') {
            let item = item.trim();
            if !item.is_empty() {
                items.push(item.to_owned());
            }
        }
        return Ok(items);
    }
    Ok(Vec::new())
}

fn strip_comment(line: &str) -> &str {
    match line.find('#') {
        Some(index) => &line[..index],
        None => line,
    }
}

/// 支持的能力面：`log` / `timer` / `effect` / `event`；`subscribe` / `emit` 都可以非空。
///
/// 唯一一条组合约束：`emit` 非空必须声明 `event` 能力（发事件要 world import `events-in`，而宿主侧
/// 加载前校验要求 import 被清单 `capabilities` 覆盖——在这里提前报，消息指出缺哪一项）。`subscribe`
/// 非空不要求 `event` 能力：订阅只导出 `on-events`（宿主挂 hook 回调 guest），不 import `events-in`。
fn validate_inputs(inputs: &WorldInputs) -> Result<(), String> {
    let mut has_event = false;
    for capability in &inputs.capabilities {
        match capability.as_str() {
            "log" | "effect" | "timer" => {}
            "event" => has_event = true,
            other => {
                return Err(format!(
                    "cordis-plugin-sdk: unknown capability '{other}' (expected one of log / timer / effect / event)"
                ))
            }
        }
    }
    if !inputs.emit.is_empty() && !has_event {
        return Err(format!(
            "cordis-plugin-sdk: manifest 'emit' lists [{}] but capabilities do not declare 'event' (emitting needs the cordis:plugin/events-in@0.1.0 import, which the 'event' capability turns on)",
            inputs.emit.join(", ")
        ));
    }
    Ok(())
}

/// 服务接口包正文的加载前约定（D-M4-12 / W-12）：服务函数统一 `result<_, string>`。
///
/// 与宿主侧（`cordis-wasm` 的 `validate:::check_dynamic_interface`）同一个约定：两边都在构建期 /
/// 加载前拒掉没有 string 错误通道的签名。顺便核对「声明的每个 import / export 接口全名都在包里定义」。
fn validate_services(services: &ServiceSet) -> Result<(), String> {
    let mut provided: Vec<String> = Vec::new();
    for package in &services.packages {
        let (package_name, interfaces) = check_service_package(package)?;
        for interface in interfaces {
            provided.push(full_interface_name(&package_name, &interface));
        }
    }
    for name in services.imports.iter().chain(services.exports.iter()) {
        if !provided.iter().any(|candidate| candidate == name) {
            return Err(format!(
                "cordis-plugin-sdk: service interface `{name}` is not defined by any package in the service set (defined: {})",
                if provided.is_empty() {
                    "none".to_owned()
                } else {
                    provided.join(", ")
                }
            ));
        }
    }
    Ok(())
}

/// 读一份服务接口包正文：返回（包名，接口名列表），并核对每个 `func` 的返回是 `result<..., string>`。
fn check_service_package(source: &str) -> Result<(String, Vec<String>), String> {
    let mut package: Option<String> = None;
    let mut interfaces: Vec<String> = Vec::new();
    for raw in source.lines() {
        let line = match raw.find("//") {
            Some(index) => &raw[..index],
            None => raw,
        }
        .trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("package ") {
            let name = rest.trim_end_matches(';').trim();
            if name.ends_with('{') || name.contains('{') {
                return Err(
                    "cordis-plugin-sdk: a service WIT package must use the standalone `package <ns>:<name>@<version>;` form (the build helper nests it into the inline world)"
                        .to_owned(),
                );
            }
            package = Some(name.to_owned());
        } else if let Some(rest) = line.strip_prefix("interface ") {
            let name = rest
                .split(|c: char| c.is_whitespace() || c == '{')
                .next()
                .unwrap_or("");
            if name.is_empty() {
                return Err(format!(
                    "cordis-plugin-sdk: cannot read the interface name in `{line}`"
                ));
            }
            interfaces.push(name.to_owned());
        } else if line.contains(": func") {
            let Some(arrow) = line.find("->") else {
                return Err(format!(
                    "cordis-plugin-sdk: service function `{line}` must return `result<_, string>` (D-M4-12)"
                ));
            };
            let returns = line[arrow + 2..].trim().trim_end_matches(';').trim();
            if !(returns.starts_with("result<") && returns.ends_with(", string>")) {
                return Err(format!(
                    "cordis-plugin-sdk: service function `{line}` must return `result<_, string>` (got `{returns}`; D-M4-12)"
                ));
            }
        }
    }
    let Some(package) = package else {
        return Err(
            "cordis-plugin-sdk: a service WIT package must declare `package <ns>:<name>@<version>;`"
                .to_owned(),
        );
    };
    Ok((package, interfaces))
}

/// 包名（`ns:name@version`）+ 接口名 → 组件模型里的接口全名（`ns:name/interface@version`）。
fn full_interface_name(package: &str, interface: &str) -> String {
    match package.split_once('@') {
        Some((name, version)) => format!("{name}/{interface}@{version}"),
        None => format!("{package}/{interface}"),
    }
}

/// 把一份独立的 `package ns:name@ver; …` 服务包正文转成嵌套包写法（`package ns:name@ver { … }`），
/// 好与契约正文（`package cordis:plugin@0.1.0;`）拼在同一份 inline WIT 里。
fn nested_package(source: &str) -> Result<String, String> {
    let mut start = None;
    let mut offset = 0usize;
    for line in source.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("package ") {
            start = Some(offset + (line.len() - trimmed.len()));
            break;
        }
        offset += line.len();
    }
    let Some(start) = start else {
        return Err(
            "cordis-plugin-sdk: a service WIT package must declare `package <ns>:<name>@<version>;`"
                .to_owned(),
        );
    };
    let rest = &source[start..];
    let Some(semicolon) = rest.find(';') else {
        return Err(
            "cordis-plugin-sdk: a service WIT package must declare `package <ns>:<name>@<version>;`"
                .to_owned(),
        );
    };
    let header = rest[..semicolon].trim_end();
    let body = &rest[semicolon + 1..];
    Ok(format!("{header} {{{body}\n}}\n"))
}

/// 拼出「契约 + 服务包 + world」的 WIT 正文：契约正文原样抄（与宿主同一份），服务包用嵌套包写法，
/// world 按 capabilities 与作者声明的服务接口定 import / export。
fn render_wit(inputs: &WorldInputs, services: &ServiceSet) -> String {
    let mut world = String::new();
    if !services.packages.is_empty() {
        world.push_str(
            "\n// —— 服务接口包（插件自己的 WIT 包，嵌套包写法；宿主不编这份包，两边靠接口全名对齐）——\n",
        );
        for package in &services.packages {
            match nested_package(package) {
                Ok(nested) => {
                    world.push_str(&nested);
                    world.push('\n');
                }
                Err(error) => world.push_str(&format!("// {error}\n")),
            }
        }
    }
    world.push_str(
        "\n/// guest 的 world（由 cordis-plugin-sdk 的 build.rs 按清单 capabilities 与服务接口生成）。\n",
    );
    world.push_str(&format!("world {WORLD_NAME} {{\n"));
    for capability in &inputs.capabilities {
        match capability.as_str() {
            "log" => world.push_str("  import logs;\n"),
            "timer" => world.push_str("  import timers;\n"),
            "effect" => world.push_str("  import effects;\n"),
            // 事件（§8.3 / T7）：`event` 能力 = 组件 import `events-in`（插件 → 宿主总线）。
            "event" => world.push_str("  import events-in;\n"),
            other => world.push_str(&format!(
                "  // capability '{other}' has no host interface in v0.1.0\n"
            )),
        }
    }
    for interface in &services.imports {
        world.push_str(&format!("  import {interface};\n"));
    }
    world.push_str("  export lifecycle;\n");
    world.push_str("  export callbacks;\n");
    // 清单 `subscribe` 非空 ⇒ 导出 `on-events`（宿主事件 → guest；§7.1 / §8.3）。
    if !inputs.subscribe.is_empty() {
        world.push_str("  export on-events;\n");
    }
    for interface in &services.exports {
        world.push_str(&format!("  export {interface};\n"));
    }
    world.push_str("}\n");
    format!("{CONTRACT_WIT}{world}")
}

/// 生成胶水：绑定 + 两个导出实现 + `export!` + 能力桥。
fn render_glue(inputs: &WorldInputs, services: &ServiceSet) -> String {
    let has_log = inputs.capabilities.iter().any(|c| c == "log");
    let has_effect = inputs.capabilities.iter().any(|c| c == "effect");
    let has_timer = inputs.capabilities.iter().any(|c| c == "timer");
    let has_event = inputs.capabilities.iter().any(|c| c == "event");
    let has_subscribe = !inputs.subscribe.is_empty();

    let mut bridge_methods = String::new();
    if has_log {
        bridge_methods.push_str(
            "    fn log(&self, level: cordis_plugin_sdk::Level, message: &str) {
        match level {
            cordis_plugin_sdk::Level::Debug => cordis::plugin::logs::debug(message),
            cordis_plugin_sdk::Level::Info => cordis::plugin::logs::info(message),
            cordis_plugin_sdk::Level::Warn => cordis::plugin::logs::warn(message),
            cordis_plugin_sdk::Level::Error => cordis::plugin::logs::error(message),
        }
    }
",
        );
    }
    if has_effect {
        bridge_methods.push_str(
            "    fn effect_register(&self, label: &str) -> u32 {
        cordis::plugin::effects::register(label)
    }

    fn effect_dispose(&self, handle: u32) {
        cordis::plugin::effects::dispose(handle)
    }
",
        );
    }
    if has_timer {
        bridge_methods.push_str(
            "    fn timer_after(&self, handle: u32, delay_ms: u64) {
        let job = cordis::plugin::timers::after(delay_ms);
        __cordis_store_timer(&self.timers, handle, job);
    }

    fn timer_every(&self, handle: u32, period_ms: u64) {
        let job = cordis::plugin::timers::every(period_ms);
        __cordis_store_timer(&self.timers, handle, job);
    }

    fn timer_cancel(&self, handle: u32) {
        // 取消并把表项摘掉（评审 minor 3：单次 after 到点 / 取消之后不留着 Scheduled 句柄）。
        // 幂等：第二次调用时表里已经没有它，什么都不做；drop 掉 Scheduled 会触发它自己的
        // [resource-drop]（宿主 dtor 再取消一次，同样幂等）。
        let job = {
            let mut table = self.timers.borrow_mut();
            table
                .get_mut(handle as usize)
                .and_then(::std::option::Option::take)
        };
        if let ::std::option::Option::Some(job) = job {
            cordis::plugin::timers::cancel(&job);
        }
    }
",
        );
    }

    if has_event {
        bridge_methods.push_str(
            "    fn event_emit(&self, event: &cordis_plugin_sdk::Event) -> Result<(), String> {
        cordis::plugin::events_in::emit(&__cordis_event_to_wit(event))
    }
",
        );
    }

    // 事件（§8.3 / T7）：`subscribe` 非空时导出 `on-events` 的实现（宿主事件 → guest 的
    // `__guest_on_event` 分派）；`event` 能力或 `subscribe` 需要 SDK 的 [`Event`] 与生成的 WIT
    // `event-payload` 之间的互转（两个分支照契约：hello-ping ↔ HelloPing(u32)、hello-pong ↔
    // HelloPong(String)）。
    let on_events_impl = if has_subscribe {
        "impl exports::cordis::plugin::on_events::Guest for __CordisGuest {
    fn on_event(payload: exports::cordis::plugin::on_events::EventPayload) {
        cordis_plugin_sdk::__guest_on_event(__cordis_event_from_wit(payload));
    }
}

"
    } else {
        ""
    };
    let event_conversions = if has_subscribe || has_event {
        "#[allow(dead_code)]
fn __cordis_event_to_wit(
    event: &cordis_plugin_sdk::Event,
) -> cordis::plugin::event_types::EventPayload {
    match event {
        cordis_plugin_sdk::Event::HelloPing(value) => {
            cordis::plugin::event_types::EventPayload::HelloPing(*value)
        }
        cordis_plugin_sdk::Event::HelloPong(value) => {
            cordis::plugin::event_types::EventPayload::HelloPong(value.clone())
        }
    }
}

#[allow(dead_code)]
fn __cordis_event_from_wit(
    payload: cordis::plugin::event_types::EventPayload,
) -> cordis_plugin_sdk::Event {
    match payload {
        cordis::plugin::event_types::EventPayload::HelloPing(value) => {
            cordis_plugin_sdk::Event::HelloPing(value)
        }
        cordis::plugin::event_types::EventPayload::HelloPong(value) => {
            cordis_plugin_sdk::Event::HelloPong(value)
        }
    }
}

"
    } else {
        ""
    };

    let (bridge_definition, bridge_init) = if has_timer {
        (
            "/// 宿主能力桥：只实现清单 capabilities 里声明过的那几项（没声明的走 SDK 的默认实现 = 明确报错）。
struct __CordisBridge {
    timers: ::std::cell::RefCell<::std::vec::Vec<::std::option::Option<cordis::plugin::timers::Scheduled>>>,
}

fn __cordis_store_timer(
    timers: &::std::cell::RefCell<::std::vec::Vec<::std::option::Option<cordis::plugin::timers::Scheduled>>>,
    handle: u32,
    job: cordis::plugin::timers::Scheduled,
) {
    let mut table = timers.borrow_mut();
    let index = handle as usize;
    if index >= table.len() {
        table.resize_with(index + 1, || None);
    }
    table[index] = Some(job);
}
",
            "cordis_plugin_sdk::__install_bridge(Box::new(__CordisBridge { timers: ::std::cell::RefCell::new(::std::vec::Vec::new()) }));",
        )
    } else {
        (
            "/// 宿主能力桥：只实现清单 capabilities 里声明过的那几项（没声明的走 SDK 的默认实现 = 明确报错）。
struct __CordisBridge;
",
            "cordis_plugin_sdk::__install_bridge(Box::new(__CordisBridge));",
        )
    };

    format!(
        r##"// 由 cordis-plugin-sdk 的 build.rs 助手生成（清单 capabilities: {caps:?}）—— 不要手改。
// 生成面：WORLD_FILE（契约 + world）与这里引用的 inline WIT 是同一份正文。
cordis_plugin_sdk::__wit_bindgen::generate!({{
    inline: r#"{wit}"#,
    world: "{world}",
    runtime_path: "cordis_plugin_sdk::__wit_bindgen::rt",
    generate_all,
}});

/// 插件导出面的适配器：把生成的 Guest 接口转给 SDK 的四阶段分派。
///
/// 作者如果 export 了服务接口（`ServiceSet::export`），在这里补 `impl exports::…::Guest for __CordisGuest`。
pub struct __CordisGuest;

impl exports::cordis::plugin::lifecycle::Guest for __CordisGuest {{
    fn init() {{
        {bridge_init}
        cordis_plugin_sdk::__guest_init::<__CordisPlugin>();
    }}

    fn configure(config_json: String) -> Result<(), String> {{
        cordis_plugin_sdk::__guest_configure::<__CordisPlugin>(&config_json)
    }}

    fn start() -> Result<(), String> {{
        cordis_plugin_sdk::__guest_start::<__CordisPlugin>()
    }}

    fn stop() {{
        cordis_plugin_sdk::__guest_stop::<__CordisPlugin>();
    }}
}}

impl exports::cordis::plugin::callbacks::Guest for __CordisGuest {{
    fn run_effect(handle: u32) {{
        cordis_plugin_sdk::__guest_run_effect(handle);
    }}

    fn on_timer(handle: u32) {{
        cordis_plugin_sdk::__guest_on_timer(handle);
    }}
}}

{on_events_impl}{event_conversions}export!(__CordisGuest);

{bridge_definition}
impl cordis_plugin_sdk::Bridge for __CordisBridge {{
{bridge_methods}}}
"##,
        caps = inputs.capabilities,
        wit = render_wit(inputs, services),
        world = WORLD_NAME,
        bridge_init = bridge_init,
        bridge_definition = bridge_definition,
        bridge_methods = bridge_methods,
        on_events_impl = on_events_impl,
        event_conversions = event_conversions,
    )
}

// 评审 minor 7（记账）：这 8 条 build 单测写在 `pub mod build`（`src/build.rs`）里，所以 `cargo test`
// 真会跑。**若把本文件挪成 crate 根的 `build.rs`**（构建脚本的位置），`#[cfg(test)]` 的用例 cargo
// 不会执行（构建脚本只编译、不跑测试）—— 账本 `docs/test-baseline.md` §4.13 里那 8 条会变成空账。
#[cfg(test)]
mod tests {
    use super::*;

    const HELLO_MANIFEST: &str = r#"manifest: 1
name: hello
version: 0.1.0
runtime: wasm-component
api: ">=0.1.0 <0.2.0"
entry: hello.wasm
subscribe: []
emit: []
capabilities: [log, effect]
"#;

    /// 清单的三个列表字段读得出来（行内列表）；`#` 注释与空行不干扰。
    #[test]
    fn manifest_lists_are_parsed() {
        let inputs = parse_manifest(HELLO_MANIFEST).expect("parse");
        assert_eq!(
            inputs.capabilities,
            vec!["log".to_owned(), "effect".to_owned()]
        );
        assert!(inputs.subscribe.is_empty());
        assert!(inputs.emit.is_empty());

        let bare = "name: bare
";
        let inputs = parse_manifest(bare).expect("缺省即空表");
        assert!(inputs.capabilities.is_empty());
    }

    /// 列表字段写成了别的形状（不是 `[a, b]`）要报错，不静默当空表。
    #[test]
    fn non_inline_lists_are_rejected() {
        let error = parse_manifest("capabilities:\n  - log\n").expect_err("块列表要拒");
        assert!(error.contains("capabilities"), "{error}");
        assert!(error.contains("inline list"), "{error}");
    }

    /// world 按 capabilities 决定 import；导出恒有 lifecycle 与 callbacks。
    #[test]
    fn world_imports_follow_the_capabilities() {
        let both = WorldInputs {
            capabilities: vec!["log".to_owned(), "effect".to_owned()],
            subscribe: vec![],
            emit: vec![],
        };
        let wit = render_wit(&both, &ServiceSet::default());
        assert!(wit.contains(&format!("world {WORLD_NAME} {{")));
        assert!(wit.contains("  import logs;\n"));
        assert!(wit.contains("  import effects;\n"));
        assert!(wit.contains("  export lifecycle;\n"));
        assert!(wit.contains("  export callbacks;\n"));
        assert!(
            wit.contains("package cordis:plugin@0.1.0;"),
            "契约正文原样抄进来"
        );

        let log_only = WorldInputs {
            capabilities: vec!["log".to_owned()],
            subscribe: vec![],
            emit: vec![],
        };
        let wit = render_wit(&log_only, &ServiceSet::default());
        assert!(wit.contains("  import logs;\n"));
        assert!(
            !wit.contains("  import effects;\n"),
            "没声明 effect 就不 import effects"
        );

        let timer = WorldInputs {
            capabilities: vec!["timer".to_owned()],
            subscribe: vec![],
            emit: vec![],
        };
        let wit = render_wit(&timer, &ServiceSet::default());
        assert!(
            wit.contains("  import timers;\n"),
            "timer 能力 import timers"
        );

        let event = WorldInputs {
            capabilities: vec!["event".to_owned()],
            subscribe: vec!["hello/ping".to_owned()],
            emit: vec!["hello/pong".to_owned()],
        };
        let wit = render_wit(&event, &ServiceSet::default());
        assert!(
            wit.contains("  import events-in;\n"),
            "event 能力 import events-in"
        );
        assert!(
            wit.contains("  export on-events;\n"),
            "subscribe 非空导出 on-events"
        );

        let listener = WorldInputs {
            capabilities: vec!["log".to_owned()],
            subscribe: vec!["hello/ping".to_owned()],
            emit: vec![],
        };
        let wit = render_wit(&listener, &ServiceSet::default());
        assert!(
            !wit.contains("  import events-in;\n"),
            "只订阅不 import events-in"
        );
        assert!(wit.contains("  export on-events;\n"));

        let emitter = WorldInputs {
            capabilities: vec!["event".to_owned()],
            subscribe: vec![],
            emit: vec!["hello/pong".to_owned()],
        };
        let wit = render_wit(&emitter, &ServiceSet::default());
        assert!(wit.contains("  import events-in;\n"));
        assert!(
            !wit.contains("  export on-events;\n"),
            "subscribe 为空不导出 on-events"
        );
    }

    /// 服务接口包与 world 的 import / export：嵌套包写法 + 接口全名；服务函数统一 result<_, string>。
    #[test]
    fn service_packages_are_nested_and_wired_into_the_world() {
        const GREETER: &str = r#"package cordis:plugin-services@0.1.0;

interface greeter {
  greet: func(name: string) -> result<string, string>;
  calls: func() -> result<u32, string>;
}
"#;
        let services = ServiceSet::new()
            .package(GREETER)
            .export("cordis:plugin-services/greeter@0.1.0");
        validate_services(&services).expect("服务包合法");
        let inputs = WorldInputs {
            capabilities: vec!["log".to_owned()],
            subscribe: vec![],
            emit: vec![],
        };
        let wit = render_wit(&inputs, &services);
        assert!(
            wit.contains("package cordis:plugin-services@0.1.0 {"),
            "服务包用嵌套包写法拼进同一份 inline WIT：{wit}"
        );
        assert!(wit.contains("  export cordis:plugin-services/greeter@0.1.0;\n"));
        assert!(wit.contains("  import logs;\n"));
        assert!(wit.contains("world cordis-guest {"));

        let consumer = ServiceSet::new()
            .package(GREETER)
            .import("cordis:plugin-services/greeter@0.1.0");
        let wit = render_wit(&inputs, &consumer);
        assert!(wit.contains("  import cordis:plugin-services/greeter@0.1.0;\n"));
    }

    /// 服务函数的错误通道约定（D-M4-12 / W-12）：没有 result<_, string> 的签名在生成期就拒。
    #[test]
    fn service_functions_without_string_error_channel_are_rejected() {
        let bad = ServiceSet::new()
            .package(
                "package cordis:plugin-services@0.1.0;\ninterface greeter {\n  greet: func(name: string) -> string;\n}\n",
            )
            .export("cordis:plugin-services/greeter@0.1.0");
        let error = validate_services(&bad).expect_err("没有错误通道要拒");
        assert!(error.contains("result<_, string>"), "{error}");
        assert!(error.contains("greet"), "{error}");

        let unknown = ServiceSet::new()
            .package(
                "package cordis:plugin-services@0.1.0;\ninterface greeter {\n  greet: func(name: string) -> result<string, string>;\n}\n",
            )
            .import("cordis:plugin-services/nope@0.1.0");
        let error = validate_services(&unknown).expect_err("接口不在包里要拒");
        assert!(error.contains("not defined"), "{error}");
        assert!(
            error.contains("cordis:plugin-services/nope@0.1.0"),
            "{error}"
        );
    }

    /// 胶水按 capabilities 生成能力桥的方法：没声明的能力走 SDK 的默认实现（明确报错）。
    #[test]
    fn glue_only_implements_the_declared_bridge_methods() {
        let log_only = WorldInputs {
            capabilities: vec!["log".to_owned()],
            subscribe: vec![],
            emit: vec![],
        };
        let glue = render_glue(&log_only, &ServiceSet::default());
        assert!(glue.contains("fn log(&self, level: cordis_plugin_sdk::Level, message: &str)"));
        assert!(!glue.contains("fn effect_register"));
        assert!(glue.contains("export!(__CordisGuest);"));
        assert!(glue.contains("cordis_plugin_sdk::__guest_start::<__CordisPlugin>()"));

        let effect_only = WorldInputs {
            capabilities: vec!["effect".to_owned()],
            subscribe: vec![],
            emit: vec![],
        };
        let glue = render_glue(&effect_only, &ServiceSet::default());
        assert!(!glue.contains("fn log(&self"));
        assert!(glue.contains("fn effect_register(&self, label: &str) -> u32"));
        assert!(glue.contains("cordis::plugin::effects::register(label)"));

        let timer_only = WorldInputs {
            capabilities: vec!["timer".to_owned()],
            subscribe: vec![],
            emit: vec![],
        };
        let glue = render_glue(&timer_only, &ServiceSet::default());
        assert!(glue.contains("fn timer_after(&self, handle: u32, delay_ms: u64)"));
        assert!(glue.contains("cordis::plugin::timers::after(delay_ms)"));
        assert!(glue.contains("fn timer_cancel(&self, handle: u32)"));
        assert!(glue.contains("struct __CordisBridge {"));
        assert!(!glue.contains("fn log(&self"));
        assert!(
            !glue.contains("on_events::Guest"),
            "没订阅就不导出 on-events"
        );

        // T7：event 能力生成 emit 的桥方法；subscribe 非空生成 on-events 的导出胶水与 WIT↔SDK 互转。
        let event = WorldInputs {
            capabilities: vec!["event".to_owned()],
            subscribe: vec!["hello/ping".to_owned()],
            emit: vec!["hello/pong".to_owned()],
        };
        let glue = render_glue(&event, &ServiceSet::default());
        assert!(glue.contains(
            "fn event_emit(&self, event: &cordis_plugin_sdk::Event) -> Result<(), String>"
        ));
        assert!(glue.contains("cordis::plugin::events_in::emit(&__cordis_event_to_wit(event))"));
        assert!(glue.contains("impl exports::cordis::plugin::on_events::Guest for __CordisGuest"));
        assert!(
            glue.contains("cordis_plugin_sdk::__guest_on_event(__cordis_event_from_wit(payload))")
        );
        assert!(!glue.contains("fn log(&self"));
        assert!(!glue.contains("fn effect_register"));

        // 只订阅（没有 event 能力）：导出 on-events、不要 emit 的桥方法。
        let listener = WorldInputs {
            capabilities: vec!["log".to_owned()],
            subscribe: vec!["hello/ping".to_owned()],
            emit: vec![],
        };
        let glue = render_glue(&listener, &ServiceSet::default());
        assert!(glue.contains("on_events::Guest for __CordisGuest"));
        assert!(!glue.contains("fn event_emit"));
    }

    /// 能力面在 T7 起全支持：`event` / 非空 `subscribe` / 非空 `emit` 都生成得出来；唯一一条组合约束是
    /// `emit` 非空要声明 `event` 能力（没有 events-in import 就发不出去）；不认识的能力仍然拒。
    #[test]
    fn unsupported_capabilities_are_rejected_and_event_fields_are_generated() {
        let timer = WorldInputs {
            capabilities: vec!["timer".to_owned()],
            subscribe: vec![],
            emit: vec![],
        };
        assert!(
            validate_inputs(&timer).is_ok(),
            "timer 能力在 T5 起支持（world import timers + 桥方法）"
        );

        let event = WorldInputs {
            capabilities: vec!["event".to_owned()],
            subscribe: vec!["hello/ping".to_owned()],
            emit: vec!["hello/pong".to_owned()],
        };
        assert!(
            validate_inputs(&event).is_ok(),
            "T7 起 event / subscribe / emit 都支持"
        );

        let subscriber_only = WorldInputs {
            capabilities: vec!["log".to_owned()],
            subscribe: vec!["hello/ping".to_owned()],
            emit: vec![],
        };
        assert!(
            validate_inputs(&subscriber_only).is_ok(),
            "只订阅不需要 event 能力（不 import events-in）"
        );

        let emit_without_event = WorldInputs {
            capabilities: vec!["log".to_owned()],
            subscribe: vec![],
            emit: vec!["hello/pong".to_owned()],
        };
        let error = validate_inputs(&emit_without_event).expect_err("emit 要 event 能力");
        assert!(error.contains("'event'"), "{error}");
        assert!(error.contains("hello/pong"), "{error}");

        let unknown = WorldInputs {
            capabilities: vec!["nope".to_owned()],
            subscribe: vec![],
            emit: vec![],
        };
        assert!(validate_inputs(&unknown)
            .expect_err("不认识的能力要拒")
            .contains("unknown capability"));
    }

    /// `generate_world_into` 把 world 与胶水两份都写进目标目录，并回报路径与读到的清单内容。
    #[test]
    fn generate_world_writes_both_files() {
        let dir = std::env::temp_dir().join(format!(
            "cordis-plugin-sdk-test-{}-{}",
            std::process::id(),
            line!()
        ));
        let _ = fs::remove_dir_all(&dir);
        let manifest_path = dir.join("manifest.yaml");
        fs::create_dir_all(&dir).expect("create the temp dir");
        fs::write(&manifest_path, HELLO_MANIFEST).expect("write the manifest");

        let generated = generate_world_into(&manifest_path, &dir).expect("generate");
        assert_eq!(generated.wit_path, dir.join(WORLD_FILE));
        assert_eq!(generated.glue_path, dir.join(GLUE_FILE));
        assert!(generated.wit_path.exists(), "world 写出来了");
        assert!(generated.glue_path.exists(), "胶水写出来了");
        assert_eq!(generated.inputs.capabilities.len(), 2);
        assert!(generated.wit.contains(WORLD_NAME));
        assert!(generated
            .glue
            .contains("cordis_plugin_sdk::__wit_bindgen::generate!"));
        assert!(
            generated
                .glue
                .contains("runtime_path: \"cordis_plugin_sdk::__wit_bindgen::rt\""),
            "生成代码的 runtime 路径指回 SDK 的再导出（插件 crate 自己不依赖 wit-bindgen）"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
