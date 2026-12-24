//! 探针（M5 方案 §5.6 / D-M5-07）：启用闸门——装 / 启之前起一次最小宿主，跑一遍 `start`。
//!
//! ## 步骤（§5.6，逐步对应）
//!
//! 1. 建临时 `Runtime` + 静默日志 sink（`crate::host::build_wasm_stack`：与宿主同一份接线）；
//! 2. `WasmHost` + 契约与宿主**逐字段相同**（D-M5-17：空事件表、无服务绑定表、`dynamic_services = false`、
//!    `auto_tick = Some(5ms)`、`label = "wasm"`、`limits` 取 `host.yaml` 或默认）；
//! 3. `wasm` 服务插件与 `timer` 原生插件（同一份 `crate::host::build_wasm_stack`）；
//! 4. `LoaderPlugin`：`base_url` 指向一个**不存在**的临时文件（只为提供基准目录）；
//! 5. 一条 entry `{ id: "probe", name: <目录绝对路径>, config: <entry 的 config> }`（没有 config 键时
//!    不写它 —— 与宿主的 entry 同口径，见 `crate::lifecycle::probe_entry`）；
//! 6. `loader.await_ready()` + 轮询 `EntryPhase` 到 `Active` / `Failed` / `Disabled`，超时 30 s
//!    （`plugin.probe_timeout`，退出 6）；
//! 7. 读 `entry.error()`，`shutdown()`，断言 `wasm` 注册表 `Active` 实例 0、effects 0（残留非 0 判失败，
//!    防止「起得来但有残留」）。
//!
//! **返回**：`ProbeOutcome` 的 `Ok` / `Failed { code, message }` / `Timeout`。探针自己的装配失败
//! （`host.yaml` 不合法、`WasmHost` 起不来）才回 `Err(CliError)`。
//!
//! ## 边界
//!
//! - 只跑 `start` 这一个相位：不做定时器回调、不发事件（宿主事件表是空的）；不授 WASI、不授网络，
//!   **不会有外部副作用**（§5.6）；
//! - **不碰** `WasmResolver` / `WasmPluginFactory` 的任何代码：路径解析直接走
//!   `wasm.resolver(store, contract)` 同一个 `WasmResolver`；
//! - 日志走静默 sink（探针是闸门，不往用户的 stderr 灌插件日志）。

use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use cordis_core::{LogRecord, LogSink};
use cordis_loader::entry::EntryOptions;
use cordis_loader::fs::FileStore;
use cordis_loader::loader::{Loader, LoaderPlugin, LOADER_KEY};
use cordis_loader::observer::EntryPhase;
use cordis_loader::resolve::PluginResolver;
use cordis_loader::value::ConfigValue;
use cordis_plugin_store::Home;
use cordis_runtime::StdFileStore;
use serde_json::json;

use crate::error::{self, CliError};
use crate::host::{build_wasm_stack, shutdown_counts, split_error, SHUTDOWN_TIMEOUT};
use crate::lifecycle::probe_entry;
use crate::resolve::HostSettings;

/// 探针超时（§5.6 / §7.3：30 s 不收敛 → `plugin.probe_timeout`，退出 6）。
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(30);

/// 探针 entry 的 id（§5.6 第 ⑤ 步）。
pub const PROBE_ENTRY_ID: &str = "probe";

/// 探针结论（§5.6）：通过 / 失败（带根因码与原文）/ 30 s 没收敛。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeOutcome {
    /// `probe` entry 落 `Active`，且关停后 `Active` 实例 0、残留 0。
    Ok,
    /// 激活失败：`code` 是根因码（`wasm.*` / `config.invalid` / `plugin.internal` …），`message` 是原文。
    Failed {
        /// 根因码（`entry.error()` 的 `<code>`）。
        code: String,
        /// 原因原文（`entry.error()` 的 `<message>`）。
        message: String,
    },
    /// 轮询到超时还没落到终态（`plugin.probe_timeout`，退出 6）。
    Timeout,
}

/// 静默日志 sink（§5.6 第 ① 步）：探针的临时 Runtime 不往 stderr 灌日志。
#[derive(Debug)]
pub(crate) struct SilentSink;

impl LogSink for SilentSink {
    fn log(&self, _record: &LogRecord) {}
}

/// 跑一次探针（§5.6），30 s 超时（`PROBE_TIMEOUT`）。
///
/// `dir` 是**落盘后**的版本目录（`<home>/plugins/<name>/<version>/`）；`config` 是托管 entry 行的
/// `config`（没有就 `None`）。
///
/// # Errors
///
/// 只有探针自己的装配失败（`host.yaml` 不合法 → `plugin.usage`、`WasmHost` 起不来 → `plugin.internal`）
/// 才回 `Err`；插件起不来是 `ProbeOutcome::Failed`，不是错误。
pub fn probe(
    home: &Home,
    dir: &Path,
    config: Option<&ConfigValue>,
) -> Result<ProbeOutcome, CliError> {
    probe_with_timeout(home, dir, config, PROBE_TIMEOUT)
}

/// 同 `probe`，超时可注入（用例与脚本用）。
pub fn probe_with_timeout(
    home: &Home,
    dir: &Path,
    config: Option<&ConfigValue>,
    timeout: Duration,
) -> Result<ProbeOutcome, CliError> {
    // 1–3：临时 Runtime + 静默 sink、WasmHost（与宿主同一份 WasmConfig）、wasm / timer 服务插件、
    // 与宿主逐字段相同的契约（§5.6 第 ①②③ 步）。
    let settings = HostSettings::load(home)?;
    let stack = build_wasm_stack(home, &settings, Rc::new(SilentSink))?;
    let handle = stack.handle;
    let root = stack.root;
    let wasm = stack.wasm;
    let contract = stack.contract;
    let timer = stack.timer;
    let registry = stack.registry;
    // 保住执行器（句柄只是编号 + 线程 id）。
    let _runtime = stack.runtime;

    // 4：FileStore + 直接走 `WasmResolver`（路径形态：entry 的 name 是目录绝对路径）；
    // `LoaderPlugin` 的 `base_url` 指向一个不存在的临时文件（只为提供基准目录）。
    let store: Rc<dyn FileStore> = Rc::new(StdFileStore::new());
    let wasm_resolver = wasm.resolver(Rc::clone(&store), Rc::clone(&contract));
    let resolver: Rc<dyn PluginResolver> = wasm_resolver;
    let base_url = home.tmp_dir().join("probe-base.yaml");
    let loader_fiber = root
        .plugin(
            LoaderPlugin::new(store, resolver),
            json!({ "base_url": base_url.display().to_string() }),
        )
        .map_err(|error| {
            error::internal(format!(
                "probe: cannot install the loader plugin: {}: {}",
                error.code.as_str(),
                error.message
            ))
        })?;
    settle(&handle, &loader_fiber)?;
    let loader: Rc<Loader> = root.get(&LOADER_KEY).ok_or_else(|| {
        error::internal("probe: the loader service is missing after installing the loader plugin")
    })?;

    // 5：建一条 entry { id: "probe", name: <目录绝对路径>, config: <entry 的 config> }。
    let dir = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
    let options = EntryOptions::from_json(&probe_entry(&dir, config));
    handle
        .block_on(loader.entry_tree().create(options, None, None))
        .map_err(|error| {
            error::internal(format!(
                "probe: cannot create the probe entry: {}: {}",
                error.code.as_str(),
                error.message
            ))
        })?
        .map_err(|error| {
            error::internal(format!("probe: cannot create the probe entry: {error}"))
        })?;

    // 6：等收敛 + 轮询 EntryPhase 到 Active / Failed / Disabled，超时按 timeout。
    //
    // 超时从建完 entry 起算：先看相位（已落终态就不必等）；还没落终态且期限已过 → 直接按超时收；
    // 否则先驱动一次 `loader.await_ready()`（loader 是 async 的、没有 async 超时——tokio 没开 `time`
    // feature），之后按 2 ms 轮询到期限。这样短超时（含 0 ms）也能走到 `Timeout` 分支。
    let deadline = Instant::now() + timeout;
    let mut drove_ready = false;
    let mut outcome = loop {
        match loader
            .entry(PROBE_ENTRY_ID)
            .map(|snapshot| snapshot.phase())
        {
            Some(EntryPhase::Active) => break ProbeOutcome::Ok,
            Some(EntryPhase::Failed) => {
                let (code, message) = match loader
                    .entry(PROBE_ENTRY_ID)
                    .and_then(|snapshot| snapshot.error().map(str::to_owned))
                {
                    Some(error) => {
                        let (code, message) = split_error(&error);
                        let (code, message) = root_cause(code, message);
                        (code, message)
                    }
                    None => (
                        error::INTERNAL.to_owned(),
                        "the probe entry failed without an error message".to_owned(),
                    ),
                };
                break ProbeOutcome::Failed { code, message };
            }
            Some(EntryPhase::Disabled) => {
                break ProbeOutcome::Failed {
                    code: error::INTERNAL.to_owned(),
                    message: "the probe entry landed in phase Disabled".to_owned(),
                };
            }
            // 还没落终态（Mounting / Pending）或 entry 还看不见：等到超时。
            Some(_) | None => {
                if Instant::now() >= deadline {
                    break ProbeOutcome::Timeout;
                }
                if drove_ready {
                    std::thread::sleep(Duration::from_millis(2));
                } else {
                    handle.block_on(loader.await_ready()).map_err(|error| {
                        error::internal(format!(
                            "probe: await_ready failed: {}: {}",
                            error.code.as_str(),
                            error.message
                        ))
                    })?;
                    drove_ready = true;
                }
            }
        }
    };

    // 7：shutdown + 断言 wasm 注册表 Active 实例 0、残留 0（§5.6）。
    let _ = handle.block_on(handle.shutdown_timeout(SHUTDOWN_TIMEOUT));
    let counts = shutdown_counts(&root, loader.entry_tree(), &registry, &timer);
    if outcome == ProbeOutcome::Ok && (counts.active != 0 || counts.residual != 0) {
        outcome = ProbeOutcome::Failed {
            code: error::INTERNAL.to_owned(),
            message: format!(
                "probe left residual state after shutdown: active={} residual={}",
                counts.active, counts.residual
            ),
        };
    }
    Ok(outcome)
}

/// 把 loader 包过的解析期错误还原成根因码（§7.3：「`plugin.activation_failed`（附 `cause` = M4 的
/// `wasm.*` 码）」）。
///
/// loader 在 import / 解析期把解析器回的错误包成 `internal: failed to import plugin module <路径>:
/// wasm.api_version: …`；这里从消息里把内层 `<码>: ` 片段揪出来当根因（外层已经是具体码时不改）。
fn root_cause(code: &str, message: &str) -> (String, String) {
    // loader 包过的解析期错误外层码是内核的 `internal`（不是 CLI 的 `plugin.internal`）；两种都试一次。
    if code != "internal" && code != error::INTERNAL {
        return (code.to_owned(), message.to_owned());
    }
    match embedded_root_code(message) {
        Some((root_code, root_message)) => (root_code.to_owned(), root_message.to_owned()),
        None => (code.to_owned(), message.to_owned()),
    }
}

/// 在错误消息里找第一个内层码片段（`wasm.*` / `config.*` / `lifecycle.*` / `plugin.*` + `: `）。
fn embedded_root_code(message: &str) -> Option<(&str, &str)> {
    for prefix in ["wasm.", "config.", "lifecycle.", "plugin."] {
        let mut offset = 0usize;
        while let Some(position) = message[offset..].find(prefix) {
            let absolute = offset + position;
            let rest = &message[absolute..];
            if let Some((candidate, tail)) = rest.split_once(": ") {
                if candidate
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_')
                {
                    return Some((candidate, tail.trim_start()));
                }
            }
            offset = absolute + prefix.len();
        }
    }
    None
}

/// 等一个 fiber 落定（装载收敛）；失败原样成 `plugin.internal`。
fn settle(
    handle: &cordis_runtime::RuntimeHandle,
    fiber: &cordis_core::Fiber,
) -> Result<(), CliError> {
    let result = handle.block_on(fiber.await_settled()).map_err(|error| {
        error::internal(format!(
            "probe: loader settle failed: {}: {}",
            error.code.as_str(),
            error.message
        ))
    })?;
    result.map_err(|error| {
        error::internal(format!(
            "probe: loader settle failed: {}: {}",
            error.code.as_str(),
            error.message
        ))
    })
}
