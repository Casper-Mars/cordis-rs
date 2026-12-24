//! `rscordis plugin enable <name>`（M5 方案 §8.4 / D-M5-07）：**先探针**，通过才启用。
//!
//! - 前置：插件已装（没装 → `plugin.not_installed`，退出 3）；
//! - 选版本：有 `active` 用 `active`；没有就取 `installed` 里最新（semver 最大值）；
//! - 探针（§5.6）：用**落盘后的目录** + 托管 entry 行的 `config`（没有就按 loader 缺省 = `null`）；
//!   **通过** → 写 `active`（如需要）与 `plugins.yaml` 行 `disabled: false`；**失败** → 退出 6，
//!   `last_failure` 入锁，行保持停用（不写 / 不改 `plugins.yaml`）；
//! - **没有 `--no-probe`**：§7.2 的 `--no-probe` 只属 `add` / `upgrade`（`EnableArgs` 没有这个开关）；
//! - 已启用再 `enable` → 退出 0 + 探针（§7.6 的幂等边界）；
//! - `--json` 的 `data`：`name / enabled(bool) / probe`（§7.2）。

use cordis_plugin_store::Home;
use serde_json::json;

use crate::cli::{EnableArgs, GlobalFlags};
use crate::commands::CommandId;
use crate::error::{self, CliError};
use crate::lifecycle::{
    acquire_lock, ensure_installed, entry_config, now_rfc3339, parse_name_version, read_lock,
    read_state, sort_versions, Printer,
};
use crate::probe::{probe, ProbeOutcome, PROBE_TIMEOUT};

/// `enable` 的正确用法一行（`plugin.usage` 的消息里带它）。
pub const ENABLE_USAGE: &str = "rscordis plugin enable <name>";

/// 跑 `plugin enable`：成功返回 0；探针失败 / 超时退出 6；没装退出 3。
pub fn run(global: &GlobalFlags, args: &EnableArgs) -> Result<u8, CliError> {
    let printer = Printer::new(global, CommandId::PluginEnable);
    let home = Home::discover(global.home.as_deref())?;
    let (name, _) = parse_name_version(&args.name, false, ENABLE_USAGE)?;

    // 没装 → 退出 3，不改任何东西（在拿锁 / 建目录之前判）。
    let lock = read_lock(&home)?;
    ensure_installed(&home, &lock, &name)?;

    let _guard = acquire_lock(&home)?;
    let (mut lock, mut entries) = read_state(&home)?;

    // 选版本：active 优先；没有就取 installed 里最新（semver 最大）。
    let Some(plugin) = lock.plugin(&name) else {
        return Err(error::not_installed(&name));
    };
    if plugin.installed.is_empty() {
        return Err(error::not_installed(&name));
    }
    let chosen = match &plugin.active {
        Some(active) if plugin.has_installed(active) => active.clone(),
        _ => {
            let mut versions: Vec<String> = plugin
                .installed
                .iter()
                .map(|installed| installed.version.clone())
                .collect();
            sort_versions(&mut versions);
            versions.pop().unwrap_or_default()
        }
    };
    let dir = home.version_dir(&name, &chosen);
    let config = entry_config(&entries, &name);

    match probe(&home, &dir, config.as_ref())? {
        ProbeOutcome::Ok => {
            let plugin = lock.plugin_mut(&name).ok_or_else(|| {
                error::internal(format!("plugin `{name}` disappeared from cordis.lock"))
            })?;
            let old_active = plugin.active.clone();
            if old_active.as_deref() != Some(chosen.as_str()) {
                if let Some(old) = old_active {
                    plugin.previous = Some(old);
                }
                plugin.active = Some(chosen.clone());
            }
            if plugin
                .last_failure
                .as_ref()
                .is_some_and(|failure| failure.version == chosen)
            {
                plugin.last_failure = None;
            }
            lock.write(&home.lock_file())?;

            let was = entries.disabled(&name);
            let added = entries.ensure_row(&name, &name, false);
            if added || was != Some(false) {
                entries.write(&home.plugins_yaml())?;
            }
            printer.success(
                json!({ "name": name, "enabled": true, "probe": "ok" }),
                &[
                    format!("enabled {name} (version {chosen})"),
                    "probe: ok".to_owned(),
                ],
            );
            Ok(0)
        }
        ProbeOutcome::Failed { code, message } => {
            fail_probe(&home, &mut lock, &name, &chosen, &code, &message)?;
            let error = error::activation_failed(
                &chosen,
                &code,
                &message,
                "the plugin stays disabled (plugins.yaml was not changed)",
            )
            .with_data(failure_data(&name));
            Err(error)
        }
        ProbeOutcome::Timeout => {
            let message = format!(
                "the probe entry did not settle within {}",
                error::format_duration(PROBE_TIMEOUT)
            );
            fail_probe(
                &home,
                &mut lock,
                &name,
                &chosen,
                error::PROBE_TIMEOUT,
                &message,
            )?;
            let error = error::probe_timeout(
                &chosen,
                PROBE_TIMEOUT,
                "the plugin stays disabled (plugins.yaml was not changed)",
            )
            .with_data(failure_data(&name));
            Err(error)
        }
    }
}

/// 探针失败：`last_failure` 入锁（`version / code / message / at`），不动 `active`、不动 entry 行。
fn fail_probe(
    home: &Home,
    lock: &mut cordis_plugin_store::Lock,
    name: &str,
    version: &str,
    code: &str,
    message: &str,
) -> Result<(), CliError> {
    let plugin = lock
        .plugin_mut(name)
        .ok_or_else(|| error::internal(format!("plugin `{name}` disappeared from cordis.lock")))?;
    plugin.last_failure = Some(cordis_plugin_store::LastFailure {
        version: version.to_owned(),
        code: code.to_owned(),
        message: message.to_owned(),
        at: now_rfc3339(),
    });
    lock.write(&home.lock_file())?;
    Ok(())
}

/// 探针失败时的 `--json` `data`：`name / enabled(false) / probe(failed)`。
fn failure_data(name: &str) -> serde_json::Value {
    json!({ "name": name, "enabled": false, "probe": "failed" })
}
