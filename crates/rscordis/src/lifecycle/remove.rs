//! `rscordis plugin remove <name>[@<version>]`（M5 方案 §8.3）。
//!
//! - `remove <name>`：① 读锁与 `plugins.yaml`；② 没这个插件 → `plugin.not_installed`（退出 3，不改任何
//!   东西）；③ 删 `plugins/<name>/` 整目录；④ 删锁里的整个 `name` 条目；⑤ 删 `plugins.yaml` 对应行；
//!   ⑥ 输出「删了什么、还剩什么」（三处 residue = 0）；退出 0；
//! - `remove <name>@<version>`：版本不是 `active` 才允许；是 `active` 且没有 `--force` →
//!   `plugin.state_conflict`（退出 7）；带 `--force`：删目录 + 删锁条目；若 `active` 就是这个版本 →
//!   退到 `previous`（或清空）；**entry 行不动**（它按名引用，名字还在）；
//! - **不查也不杀正在跑的宿主进程**（没有跨进程协议，不做 pid 文件）：被删的文件在运行中的进程里已加载，
//!   下一次启动才消失（§8.3 / 文档「改配置 / 装 / 卸都在下一次启动生效」）；
//! - `--json` 的 `data`：`name / removed_versions[] / entry_removed`（§7.2）。

use std::fs;
use std::path::Path;

use cordis_plugin_store::Home;
use serde_json::json;

use crate::cli::{GlobalFlags, RemoveArgs};
use crate::commands::CommandId;
use crate::error::{self, CliError};
use crate::lifecycle::{acquire_lock, parse_name_version, read_state, sort_versions, Printer};

/// `remove` 的正确用法一行（`plugin.usage` 的消息里带它）。
pub const REMOVE_USAGE: &str = "rscordis plugin remove <name>[@<version>] [--force]";

/// 跑 `plugin remove`：成功（含幂等删不存在的空壳）返回 0；其余按 §7.3 的码。
pub fn run(global: &GlobalFlags, args: &RemoveArgs) -> Result<u8, CliError> {
    let printer = Printer::new(global, CommandId::PluginRemove);
    let home = Home::discover(global.home.as_deref())?;
    let (name, version) = parse_name_version(&args.name, true, REMOVE_USAGE)?;
    // `--force` 只用于带版本的 remove（§8.3：删 active 的那个版本）；`remove <name>` 删整插件不需要它，
    // 静默接受会让用户以为「整插件删除也受影响」——给 `plugin.usage`（退出 2），不写任何东西。
    if version.is_none() && args.force {
        return Err(error::usage_error(
            REMOVE_USAGE,
            "`--force` only applies to `remove <name>@<version>` (removing the whole plugin needs no `--force`)",
        ));
    }

    // ①② 读锁与 plugins.yaml，判「没这个插件」——在拿锁 / 建目录之前，退出 3 时**不改任何东西**。
    // 三处里任一处还有这个插件（锁条目 / store 目录 / 托管 entry 行）都算「有这个插件」：
    // 只剩 entry 行（比如 `remove <name>@<ver> --force` 删掉最后一个版本后行不动）也要能清掉。
    let (lock, entries) = read_state(&home)?;
    let store_root = home.plugins_dir().join(&name);
    if lock.plugin(&name).is_none() && !store_root.exists() && entries.row(&name).is_none() {
        return Err(error::not_installed(&name));
    }
    if let Some(version) = &version {
        let installed = lock
            .plugin(&name)
            .map(|plugin| {
                plugin
                    .installed
                    .iter()
                    .map(|installed| installed.version.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if !installed.iter().any(|candidate| candidate == version)
            && !home.version_dir(&name, version).exists()
        {
            let mut sorted = installed;
            sort_versions(&mut sorted);
            return Err(error::version_not_installed(&name, version, &sorted));
        }
        let is_active = lock
            .plugin(&name)
            .and_then(|plugin| plugin.active.as_deref())
            .is_some_and(|active| active == version);
        if is_active && !args.force {
            return Err(error::state_conflict(format!(
                "plugin `{name}` version `{version}` is active; pass --force to remove the active version (active falls back to previous or is cleared)"
            )));
        }
    }

    // 写命令：取排他锁，重读状态（锁给了之后以最新为准）。
    let _guard = acquire_lock(&home)?;
    let (mut lock, mut entries) = read_state(&home)?;

    let (removed_versions, entry_removed, store_removed, lock_removed) = match &version {
        None => remove_all(&home, &mut lock, &mut entries, &name)?,
        Some(version) => remove_version(&home, &mut lock, &name, version)?,
    };

    // ⑥ 输出「删了什么、还剩什么」：三处 residue（目录 / 锁条目 / entry 行）各报 0 / 1。
    let residue_dir = usize::from(if version.is_some() {
        home.version_dir(&name, version.as_deref().unwrap_or_default())
            .exists()
    } else {
        store_root.exists()
    });
    let residue_lock = usize::from(lock.plugin(&name).is_some());
    let residue_entry = usize::from(entries.row(&name).is_some());
    let data = json!({
        "name": name,
        "removed_versions": removed_versions,
        "entry_removed": entry_removed,
    });
    let versions_text = if removed_versions.is_empty() {
        "none".to_owned()
    } else {
        removed_versions.join(", ")
    };
    let human = vec![
        format!(
            "removed plugin {name}{} (versions: {versions_text})",
            version
                .as_deref()
                .map(|version| format!("@{version}"))
                .unwrap_or_default()
        ),
        format!(
            "  store directory: {}",
            if store_removed { "removed" } else { "absent" }
        ),
        format!(
            "  lock entry:      {}",
            if lock_removed { "removed" } else { "absent" }
        ),
        format!(
            "  entry row:       {}",
            if entry_removed { "removed" } else { "kept" }
        ),
        format!("residue: store={residue_dir} lock={residue_lock} entries={residue_entry}"),
    ];
    printer.success(data, &human);
    Ok(0)
}

/// `remove <name>`：删整目录 + 删锁里整个 name 条目 + 删 plugins.yaml 对应行。
///
/// 返回 `(removed_versions, entry_removed, store_removed, lock_removed)`。
fn remove_all(
    home: &Home,
    lock: &mut cordis_plugin_store::Lock,
    entries: &mut cordis_plugin_store::Entries,
    name: &str,
) -> Result<(Vec<String>, bool, bool, bool), CliError> {
    // 被删的版本：锁里的 `installed` 与目录里实际有的版本取并集（崩溃残留的孤儿目录也报出来）。
    let mut versions: Vec<String> = lock
        .plugin(name)
        .map(|plugin| {
            plugin
                .installed
                .iter()
                .map(|installed| installed.version.clone())
                .collect()
        })
        .unwrap_or_default();
    let store_root = home.plugins_dir().join(name);
    if store_root.is_dir() {
        if let Ok(listing) = fs::read_dir(&store_root) {
            for entry in listing.flatten() {
                if entry.path().is_dir() {
                    versions.push(entry.file_name().to_string_lossy().into_owned());
                }
            }
        }
    }
    versions.sort();
    versions.dedup();
    sort_versions(&mut versions);

    // ③ 删 plugins/<name>/ 整目录。
    let store_removed = if store_root.exists() {
        fs::remove_dir_all(&store_root).map_err(|error| {
            error::internal(format!("cannot remove {}: {error}", store_root.display()))
        })?;
        true
    } else {
        false
    };

    // ④ 删锁里整个 name 条目。
    let lock_removed = if lock.plugin(name).is_some() {
        lock.plugins.retain(|plugin| plugin.name != name);
        lock.write(&home.lock_file())?;
        true
    } else {
        false
    };

    // ⑤ 删 plugins.yaml 对应行。
    let entry_removed = if entries.remove_row(name) {
        entries.write(&home.plugins_yaml())?;
        true
    } else {
        false
    };

    Ok((versions, entry_removed, store_removed, lock_removed))
}

/// 目录存在且为空（读不了 / 不是目录都算「不空」，调用方不删）。
fn is_empty_dir(path: &Path) -> bool {
    match fs::read_dir(path) {
        Ok(mut listing) => listing.next().is_none(),
        Err(_) => false,
    }
}

/// `remove <name>@<version>`：删那个版本的目录与锁条目（删空父目录 `plugins/<name>/`）；
/// `active` 指向它时退到 `previous`（或清空）；entry 行不动。返回
/// `(removed_versions, entry_removed, store_removed, lock_removed)`。
fn remove_version(
    home: &Home,
    lock: &mut cordis_plugin_store::Lock,
    name: &str,
    version: &str,
) -> Result<(Vec<String>, bool, bool, bool), CliError> {
    let dir = home.version_dir(name, version);
    let store_removed = if dir.exists() {
        fs::remove_dir_all(&dir).map_err(|error| {
            error::internal(format!("cannot remove {}: {error}", dir.display()))
        })?;
        // 删空父目录 `plugins/<name>/`（三处 residue = 0 的口径含空父目录；`plugins/` 根留着）。
        if let Some(parent) = dir.parent() {
            if parent != home.plugins_dir() && is_empty_dir(parent) {
                fs::remove_dir(parent).map_err(|error| {
                    error::internal(format!("cannot remove {}: {error}", parent.display()))
                })?;
            }
        }
        true
    } else {
        false
    };

    let mut lock_removed = false;
    let mut emptied = false;
    if let Some(plugin) = lock.plugin_mut(name) {
        let before = plugin.installed.len();
        plugin
            .installed
            .retain(|installed| installed.version != version);
        lock_removed = plugin.installed.len() != before;
        if plugin.previous.as_deref() == Some(version) {
            plugin.previous = None;
        }
        if plugin.active.as_deref() == Some(version) {
            // 退到 previous（若它还在 installed 里），否则清空；previous 被用掉后清掉（不让它自己指自己）。
            let fallback = plugin.previous.clone().filter(|previous| {
                plugin
                    .installed
                    .iter()
                    .any(|installed| &installed.version == previous)
            });
            plugin.active = fallback;
            if plugin.active.is_some() {
                plugin.previous = None;
            }
        }
        emptied = plugin.installed.is_empty();
    }
    if emptied {
        // 一个版本都不剩：整条记录删掉（与 remove <name> 的「删锁条目」同口径）。
        lock.plugins.retain(|candidate| candidate.name != name);
        lock_removed = true;
    }
    if lock_removed {
        lock.write(&home.lock_file())?;
    }
    Ok((vec![version.to_owned()], false, store_removed, lock_removed))
}
