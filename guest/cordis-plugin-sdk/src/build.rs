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
//! **本卡的范围**：`subscribe` / `emit`（事件双向桥）是 T7 的事、`timers` 是 T5 的事——清单里出现
//! 非空的 `subscribe` / `emit` 或 `timer` 能力时**直接报错**（不静默生成一个装不上的 world）。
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

/// 按清单生成 world + 胶水，写进 `OUT_DIR`（环境变量，套件默认；测试里可用 [`generate_world_into`]）。
///
/// # Errors
///
/// 清单读不到 / 列表字段的写法不认识 / 出现本卡不支持的能力（`timer`）或事件面（非空
/// `subscribe` / `emit`），或 `OUT_DIR` 没设。
pub fn generate_world(manifest_path: impl AsRef<Path>) -> Result<GeneratedWorld, String> {
    let out_dir = PathBuf::from(env::var("OUT_DIR").map_err(|_| {
        "cordis-plugin-sdk: OUT_DIR is not set (generate_world runs in build.rs)".to_owned()
    })?);
    let manifest_path = manifest_path.as_ref();
    // 两个输入都要登记：清单（capabilities 决定 world 的 import）与**契约正文**（`include_str!` 进来的
    // 那一份 `crates/cordis-wasm/wit/cordis-plugin.wit`：它改了不重生成，胶水里的 import / 类型会旧）。
    println!("cargo:rerun-if-changed={}", manifest_path.display());
    println!("cargo:rerun-if-changed={CONTRACT_PATH}");
    println!("cargo:rerun-if-env-changed=OUT_DIR");
    generate_world_into(manifest_path, &out_dir)
}

/// 同 [`generate_world`]，但不读 `OUT_DIR` 环境变量（测试里给它一个临时目录）。
///
/// # Errors
///
/// 同 [`generate_world`]（除 `OUT_DIR` 那一条）。
pub fn generate_world_into(manifest_path: &Path, out_dir: &Path) -> Result<GeneratedWorld, String> {
    let source = fs::read_to_string(manifest_path).map_err(|error| {
        format!(
            "cordis-plugin-sdk: cannot read manifest {}: {error}",
            manifest_path.display()
        )
    })?;
    let inputs = parse_manifest(&source)?;
    validate_inputs(&inputs)?;
    let wit = render_wit(&inputs);
    let glue = render_glue(&inputs);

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

/// 本卡支持的能力面：`log` / `effect`；`timer`（T5）与事件（T7）明确的报错。
fn validate_inputs(inputs: &WorldInputs) -> Result<(), String> {
    for capability in &inputs.capabilities {
        match capability.as_str() {
            "log" | "effect" => {}
            "timer" => {
                return Err(
                    "cordis-plugin-sdk: the 'timer' capability is not supported in this milestone (timers land in T5)"
                        .to_owned(),
                )
            }
            "event" => {
                return Err(
                    "cordis-plugin-sdk: the 'event' capability is not supported in this milestone (the event bridge lands in T7)"
                        .to_owned(),
                )
            }
            other => {
                return Err(format!(
                    "cordis-plugin-sdk: unknown capability '{other}' (expected one of log / timer / effect / event)"
                ))
            }
        }
    }
    if !inputs.subscribe.is_empty() {
        return Err(
            "cordis-plugin-sdk: 'subscribe' is not supported in this milestone (the event bridge lands in T7)"
                .to_owned(),
        );
    }
    if !inputs.emit.is_empty() {
        return Err(
            "cordis-plugin-sdk: 'emit' is not supported in this milestone (the event bridge lands in T7)"
                .to_owned(),
        );
    }
    Ok(())
}

/// 拼出「契约 + world」的 WIT 正文：契约正文原样抄（与宿主同一份），world 按 capabilities 定 import。
fn render_wit(inputs: &WorldInputs) -> String {
    let mut world = String::new();
    world.push_str(
        "\n/// guest 的 world（由 cordis-plugin-sdk 的 build.rs 按清单 capabilities 生成）。\n",
    );
    world.push_str(&format!("world {WORLD_NAME} {{\n"));
    for capability in &inputs.capabilities {
        match capability.as_str() {
            "log" => world.push_str("  import logs;\n"),
            "effect" => world.push_str("  import effects;\n"),
            other => world.push_str(&format!(
                "  // capability '{other}' has no host interface in v0.1.0\n"
            )),
        }
    }
    world.push_str("  export lifecycle;\n");
    world.push_str("  export callbacks;\n");
    world.push_str("}\n");
    format!("{CONTRACT_WIT}{world}")
}

/// 生成胶水：绑定 + 两个导出实现 + `export!` + 能力桥。
fn render_glue(inputs: &WorldInputs) -> String {
    let has_log = inputs.capabilities.iter().any(|c| c == "log");
    let has_effect = inputs.capabilities.iter().any(|c| c == "effect");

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

    format!(
        r##"// 由 cordis-plugin-sdk 的 build.rs 助手生成（清单 capabilities: {caps:?}）—— 不要手改。
// 生成面：WORLD_FILE（契约 + world）与这里引用的 inline WIT 是同一份正文。
cordis_plugin_sdk::__wit_bindgen::generate!({{
    inline: r#"{wit}"#,
    world: "{world}",
    runtime_path: "cordis_plugin_sdk::__wit_bindgen::rt",
}});

/// 插件导出面的适配器：把生成的 Guest 接口转给 SDK 的四阶段分派。
struct __CordisGuest;

impl exports::cordis::plugin::lifecycle::Guest for __CordisGuest {{
    fn init() {{
        cordis_plugin_sdk::__install_bridge(Box::new(__CordisBridge));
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

export!(__CordisGuest);

/// 宿主能力桥：只实现清单 capabilities 里声明过的那几项（没声明的走 SDK 的默认实现 = 明确报错）。
struct __CordisBridge;

impl cordis_plugin_sdk::Bridge for __CordisBridge {{
{bridge_methods}}}
"##,
        caps = inputs.capabilities,
        wit = render_wit(inputs),
        world = WORLD_NAME,
        bridge_methods = bridge_methods,
    )
}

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
        let wit = render_wit(&both);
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
        let wit = render_wit(&log_only);
        assert!(wit.contains("  import logs;\n"));
        assert!(
            !wit.contains("  import effects;\n"),
            "没声明 effect 就不 import effects"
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
        let glue = render_glue(&log_only);
        assert!(glue.contains("fn log(&self, level: cordis_plugin_sdk::Level, message: &str)"));
        assert!(!glue.contains("fn effect_register"));
        assert!(glue.contains("export!(__CordisGuest);"));
        assert!(glue.contains("cordis_plugin_sdk::__guest_start::<__CordisPlugin>()"));

        let effect_only = WorldInputs {
            capabilities: vec!["effect".to_owned()],
            subscribe: vec![],
            emit: vec![],
        };
        let glue = render_glue(&effect_only);
        assert!(!glue.contains("fn log(&self"));
        assert!(glue.contains("fn effect_register(&self, label: &str) -> u32"));
        assert!(glue.contains("cordis::plugin::effects::register(label)"));
    }

    /// 本卡不支持的面明确报错（timer 是 T5、事件是 T7），不静默生成一个装不上的 world。
    #[test]
    fn unsupported_capabilities_and_event_fields_are_rejected() {
        let timer = WorldInputs {
            capabilities: vec!["timer".to_owned()],
            subscribe: vec![],
            emit: vec![],
        };
        let error = validate_inputs(&timer).expect_err("timer 本卡不授");
        assert!(error.contains("timer"), "{error}");
        assert!(error.contains("T5"), "{error}");

        let event = WorldInputs {
            capabilities: vec!["event".to_owned()],
            subscribe: vec![],
            emit: vec![],
        };
        assert!(validate_inputs(&event)
            .expect_err("event 本卡不授")
            .contains("T7"));

        let subscribe = WorldInputs {
            capabilities: vec!["log".to_owned()],
            subscribe: vec!["hello/ping".to_owned()],
            emit: vec![],
        };
        assert!(validate_inputs(&subscribe)
            .expect_err("subscribe 本卡不做")
            .contains("T7"));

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
