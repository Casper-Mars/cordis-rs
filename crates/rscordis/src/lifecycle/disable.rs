//! `rscordis plugin disable <name>`（M5 方案 §8.4）。
//!
//! - 插件已装（没装 → `plugin.not_installed`，退出 3）；
//! - 把 `plugins.yaml` 该行 `disabled` 置 `true`（没有行则补一行 `disabled: true`）；
//! - **不改锁、不动 `active`**；已停用 → 退出 0（不重写文件）；
//! - `--json` 的 `data`：`name / enabled(false) / probe`（没跑探针 → `skipped`）。

use cordis_plugin_store::Home;
use serde_json::json;

use crate::cli::{DisableArgs, GlobalFlags};
use crate::commands::CommandId;
use crate::error::CliError;
use crate::lifecycle::{
    acquire_lock, ensure_installed, parse_name_version, read_lock, read_state, Printer,
};

/// `disable` 的正确用法一行（`plugin.usage` 的消息里带它）。
pub const DISABLE_USAGE: &str = "rscordis plugin disable <name>";

/// 跑 `plugin disable`：成功 / 已停用返回 0；没装退出 3。
pub fn run(global: &GlobalFlags, args: &DisableArgs) -> Result<u8, CliError> {
    let printer = Printer::new(global, CommandId::PluginDisable);
    let home = Home::discover(global.home.as_deref())?;
    let (name, _) = parse_name_version(&args.name, false, DISABLE_USAGE)?;

    // 没装 → 退出 3，不改任何东西（在拿锁 / 建目录之前判）。
    let lock = read_lock(&home)?;
    ensure_installed(&home, &lock, &name)?;

    let _guard = acquire_lock(&home)?;
    let (_lock, mut entries) = read_state(&home)?;

    let was = entries.disabled(&name);
    if was == Some(true) {
        // 已停用 → 退出 0（不重写文件，§7.6 的幂等边界）。
        printer.success(
            json!({ "name": name, "enabled": false, "probe": "skipped" }),
            &[format!("disabled {name} (already disabled)")],
        );
        return Ok(0);
    }
    // 行已存在（原本是启用的）→ 只改 disabled；没有行 → 补一行 disabled: true。
    entries.ensure_row(&name, &name, true);
    entries.write(&home.plugins_yaml())?;
    printer.success(
        json!({ "name": name, "enabled": false, "probe": "skipped" }),
        &[format!("disabled {name}")],
    );
    Ok(0)
}
