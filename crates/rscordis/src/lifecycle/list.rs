//! `rscordis plugin list`（M5 方案 §8.5 / §7.2）：列已装、当前版本、启停、失败原因。
//!
//! ## 口径
//!
//! - **数据源**：`cordis.lock` + `plugins.yaml` + `plugins/` 目录（索引缓存不属本卡）；
//! - **`state` 判定顺序**（§8.5）：`broken`（锁里有且 `active` 指向的目录缺 / 清单坏）→
//!   `enabled`（有行且未停用）→ `disabled`（有行且停用）→ `inactive`（无行）；
//! - **人读表**按 `name` 升序：`NAME / ACTIVE / INSTALLED / ENTRY / SIGNATURE / STATE` 六列；
//!   `signature` 本期恒为 `unverified`；`last_failure` 以 state 括注显示（`enabled (v0.2.0 failed: wasm.trap)`）；
//! - **`--json` 的 `data`**：`home / plugins[]{name, active, installed[], entry{id,enabled}, source,
//!   signature, state, last_failure}`；
//! - **只读**：`list` 不写任何文件、不持锁、不出网（§8.5）。

use std::collections::BTreeSet;
use std::fs;

use cordis_plugin_store::lock::valid_plugin_name;
use cordis_plugin_store::{Entries, Home, LastFailure, Lock, LockedPlugin, Source};
use cordis_wasm::{Manifest, MANIFEST_FILE};
use serde_json::{json, Value};

use crate::cli::GlobalFlags;
use crate::error::CliError;
use crate::lifecycle::{pad, sort_versions, source_json, Printer};

/// 本期 `signature` 列恒为 `unverified`（签名不在 M5 本期，§6.3）。
pub const SIGNATURE_TEXT: &str = "unverified";

/// 跑 `plugin list`：永远返回 0（读不了锁 / 条目是 `plugin.lock_broken` / `plugin.entries_broken`，退出 7）。
pub fn run(global: &GlobalFlags) -> Result<u8, CliError> {
    let printer = Printer::new(global, "list");
    let home = Home::discover(global.home.as_deref())?;

    // 只读：缺文件 = 空表，不建目录、不持锁（§8.5）。
    let lock = Lock::load(&home.lock_file())?;
    let entries = Entries::load(&home.plugins_yaml())?;

    let rows = collect_rows(&home, &lock, &entries);
    let plugins: Vec<Value> = rows.iter().map(row_json).collect();
    let data = json!({
        "home": home.root().display().to_string(),
        "plugins": plugins,
    });

    if printer.is_json() {
        printer.success(data, &[]);
        return Ok(0);
    }
    let human = render_table(&rows);
    printer.success(data, &human);
    Ok(0)
}

/// `list` 的一行（一个插件名）。
struct Row {
    name: String,
    active: Option<String>,
    installed: Vec<String>,
    entry_id: String,
    has_row: bool,
    entry_enabled: bool,
    source: Option<Source>,
    state: &'static str,
    last_failure: Option<LastFailure>,
}

/// 收集插件名（锁 + 托管 entry 行 + `plugins/` 目录的并集），按 `name` 升序。
fn collect_rows(home: &Home, lock: &Lock, entries: &Entries) -> Vec<Row> {
    let mut names: BTreeSet<String> = BTreeSet::new();
    for plugin in &lock.plugins {
        names.insert(plugin.name.clone());
    }
    for row in entries.rows() {
        if let Some(key) = row_key(row) {
            names.insert(key.to_owned());
        }
    }
    for name in store_names(home) {
        names.insert(name);
    }
    names
        .into_iter()
        .filter(|name| valid_plugin_name(name))
        .map(|name| build_row(home, lock, entries, name))
        .collect()
}

/// 一个插件名的一行。
fn build_row(home: &Home, lock: &Lock, entries: &Entries, name: String) -> Row {
    let locked: Option<&LockedPlugin> = lock.plugin(&name);
    let mut installed: Vec<String> = match locked {
        Some(plugin) => plugin
            .installed
            .iter()
            .map(|installed| installed.version.clone())
            .collect(),
        None => version_dirs(home, &name),
    };
    sort_versions(&mut installed);
    let active = locked.and_then(|plugin| plugin.active.clone());
    let broken = active
        .as_deref()
        .is_some_and(|version| active_is_broken(home, &name, version));

    // entry 行：`id` 优先、缺省 `name`；没有行 → `id = name`、`enabled = false`。
    let row_id = entries
        .row(&name)
        .and_then(row_key)
        .unwrap_or(&name)
        .to_owned();
    let has_row = entries.row(&name).is_some();
    let disabled = entries.disabled(&name);
    let entry_enabled = has_row && disabled != Some(true);

    // state 判定顺序（§8.5）：broken → enabled → disabled → inactive。
    let state = if broken {
        "broken"
    } else {
        match disabled {
            Some(false) => "enabled",
            Some(true) => "disabled",
            None => "inactive",
        }
    };

    let source = locked.and_then(|plugin| {
        let preferred = plugin.active_version().or_else(|| {
            plugin.installed.iter().max_by(|left, right| {
                semver::Version::parse(&left.version)
                    .ok()
                    .cmp(&semver::Version::parse(&right.version).ok())
            })
        });
        preferred.map(|installed| installed.source.clone())
    });

    Row {
        name,
        active,
        installed,
        entry_id: row_id,
        has_row,
        entry_enabled,
        source,
        state,
        last_failure: locked.and_then(|plugin| plugin.last_failure.clone()),
    }
}

/// `active` 指向的目录缺 / 清单坏（§8.5 的 `broken` 判据）。
fn active_is_broken(home: &Home, name: &str, version: &str) -> bool {
    let dir = home.version_dir(name, version);
    if !dir.is_dir() {
        return true;
    }
    let manifest_path = dir.join(MANIFEST_FILE);
    match fs::read_to_string(&manifest_path) {
        Ok(text) => Manifest::parse(&text, &manifest_path.display().to_string()).is_err(),
        Err(_) => true,
    }
}

/// `<home>/plugins/` 下的插件名目录（没有目录 = 空）。
fn store_names(home: &Home) -> Vec<String> {
    let mut names = Vec::new();
    let Ok(listing) = fs::read_dir(home.plugins_dir()) else {
        return names;
    };
    for entry in listing.flatten() {
        if entry.path().is_dir() {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    names
}

/// `<home>/plugins/<name>/` 下的版本目录名（锁里没有记录时的兜底）。
fn version_dirs(home: &Home, name: &str) -> Vec<String> {
    let mut versions = Vec::new();
    let Ok(listing) = fs::read_dir(home.plugins_dir().join(name)) else {
        return versions;
    };
    for entry in listing.flatten() {
        if entry.path().is_dir() {
            versions.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    versions
}

/// 一行的 `--json` 形态（§7.2 的 `list` 行）。
fn row_json(row: &Row) -> Value {
    let last_failure = match &row.last_failure {
        Some(failure) => json!({
            "version": failure.version,
            "code": failure.code,
            "message": failure.message,
            "at": failure.at,
        }),
        None => Value::Null,
    };
    json!({
        "name": row.name,
        "active": row.active,
        "installed": row.installed,
        "entry": { "id": row.entry_id, "enabled": row.entry_enabled },
        "source": row.source.as_ref().map(source_json),
        "signature": SIGNATURE_TEXT,
        "state": row.state,
        "last_failure": last_failure,
    })
}

/// 人读表（§7.2）：`NAME / ACTIVE / INSTALLED / ENTRY / SIGNATURE / STATE`，按 name 升序。
fn render_table(rows: &[Row]) -> Vec<String> {
    let header = ["NAME", "ACTIVE", "INSTALLED", "ENTRY", "SIGNATURE", "STATE"];
    let mut table: Vec<[String; 6]> = vec![header.map(str::to_owned)];
    for row in rows {
        let active = row.active.clone().unwrap_or_else(|| "-".to_owned());
        let installed = if row.installed.is_empty() {
            "-".to_owned()
        } else {
            row.installed.join(", ")
        };
        let entry = if !row.has_row {
            "-".to_owned()
        } else if row.entry_enabled {
            "enabled".to_owned()
        } else {
            "disabled".to_owned()
        };
        let mut state = row.state.to_owned();
        if let Some(failure) = &row.last_failure {
            state = format!("{state} (v{} failed: {})", failure.version, failure.code);
        }
        table.push([
            row.name.clone(),
            active,
            installed,
            entry,
            SIGNATURE_TEXT.to_owned(),
            state,
        ]);
    }
    let widths: Vec<usize> = (0..6)
        .map(|column| {
            table
                .iter()
                .map(|cells| cells[column].chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    table
        .iter()
        .map(|cells| {
            let mut line = String::new();
            for (column, cell) in cells.iter().enumerate() {
                if column + 1 == cells.len() {
                    line.push_str(cell);
                } else {
                    line.push_str(&pad(cell, widths[column]));
                    line.push_str("  ");
                }
            }
            line.trim_end().to_owned()
        })
        .collect()
}

/// 一行的身份：`id` 优先，缺省用 `name`（托管行两者都是插件名）。
fn row_key(row: &cordis_loader::value::ConfigValue) -> Option<&str> {
    match row.get("id") {
        Some(cordis_loader::value::ConfigValue::Str(text)) => Some(text.as_ref()),
        _ => match row.get("name") {
            Some(cordis_loader::value::ConfigValue::Str(text)) => Some(text.as_ref()),
            _ => None,
        },
    }
}
