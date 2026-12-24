//! `search` / `info` / `index add|remove|list`（M5 方案 §8.7 / §5.7 / §6.4；AC 18 的读取入口）。
//!
//! - `index add <url> [--name <id>]`：写 `index-sources.yaml`（id 唯一；缺省从 URL 派生），顺手抓一次填
//!   缓存（**失败只告警，不让 add 失败**）；`--offline` 下只登记不抓取。`http://` 默认拒绝，要
//!   `--insecure-http`（全局开关，内网用）。
//! - `index remove <id>`：删条目与 `cache/indexes/<id>.json`；id 不存在 → `plugin.usage`（退出 2）。
//! - `index list`：列源与缓存年龄（`cache{path,age_seconds,stale}`；只 stat、不抓取）。
//! - `search <query>`：抓取（或读缓存）所有索引源，按 `name` 与 `description` 做大小写不敏感子串匹配，
//!   输出结果与每条的版本列表；抓取失败且有缓存 → 用缓存标 `stale`、退出 0；**有源没法用**（抓取失败
//!   且无缓存 / `--offline` 下无缓存）→ 退出 5 `plugin.index_unreachable`，消息列出仍可用的源。
//! - `info <name>[@<ver>]`：**先看已装**（锁 + `plugins.yaml`），再看索引；输出已装版本、`active`、
//!   entry 状态、索引里的版本列表 / 来源 / 兼容范围 / 能力 / 描述。坏的索引内容**不拒已装插件**（降级成
//!   warning）；名字既没装也不在索引里 → `plugin.not_installed`（退出 3）。
//!
//! 两条读命令都**不参与安全判定**：索引字段只做展示 / 定位（§5.7）。

use std::fs;

use cordis_plugin_store::index::{self, IndexPlugin, IndexSource, IndexVersion};
use cordis_plugin_store::{Entries, Home};
use serde_json::{json, Value};

use crate::cli::{GlobalFlags, IndexArgs, IndexCommand, InfoArgs, SearchArgs};
use crate::commands::{entry_of, CommandId};
use crate::error::{self, CliError};
use crate::index::{load_indexes, IndexOptions, IndexSnapshot, SourceState};
use crate::index_fetch;
use crate::lifecycle::{now_rfc3339, pad, parse_name_version, read_lock, sort_versions, Printer};

/// `info` 的用法一行。
pub fn info_usage() -> &'static str {
    entry_of(CommandId::PluginInfo).usage
}

/// 全局开关 → 索引读取的两个开关（`--offline` / `--insecure-http`）。
fn index_options(global: &GlobalFlags) -> IndexOptions {
    IndexOptions {
        offline: global.offline,
        insecure_http: global.insecure_http,
    }
}

// ---------------------------------------------------------------------------
// index add / remove / list
// ---------------------------------------------------------------------------

/// 跑 `plugin index <add|remove|list>`（§8.7）。
pub fn run_index(global: &GlobalFlags, args: &IndexArgs) -> Result<u8, CliError> {
    match &args.command {
        IndexCommand::Add { url, name } => run_index_add(global, url, name.as_deref()),
        IndexCommand::Remove { id } => run_index_remove(global, id),
        IndexCommand::List => run_index_list(global),
    }
}

/// `index add`：写 `index-sources.yaml` →（不在 `--offline` 时）顺手抓一次填缓存（失败只告警）。
fn run_index_add(global: &GlobalFlags, url: &str, name: Option<&str>) -> Result<u8, CliError> {
    let printer = Printer::new(global, CommandId::IndexAdd);
    let usage = entry_of(CommandId::IndexAdd).usage;
    let home = Home::discover(global.home.as_deref())?;
    let cwd = std::env::current_dir().map_err(|error| {
        error::internal(format!("cannot determine the current directory: {error}"))
    })?;
    // 地址形态在**登记时**就判：空地址 / 默认拒绝的 http:// 给 plugin.usage（退出 2，带用法一行）。
    match index_fetch::classify(url, &cwd) {
        Err(url_error) => return Err(error::usage_error(usage, url_error.message())),
        Ok(index_fetch::IndexTarget::Http(_)) if !global.insecure_http => {
            return Err(error::usage_error(
                usage,
                "`http://` index sources are refused by default; pass --insecure-http to allow plain HTTP on an internal network",
            ));
        }
        Ok(_) => {}
    }
    let id = match name {
        Some(id) => id.to_owned(),
        None => index_fetch::derive_source_id(url),
    };
    if !cordis_plugin_store::valid_source_id(&id) {
        return Err(error::usage_error(
            usage,
            format!(
                "invalid index source id `{id}` (allowed: [A-Za-z0-9._-], at most 64 chars, no path separators)"
            ),
        ));
    }
    let mut sources =
        index::load_index_sources(&home).map_err(|error| error::index_error(&error))?;
    if let Some(existing) = sources.iter().find(|source| source.id == id) {
        return Err(error::usage_error(
            usage,
            format!(
                "index source id `{id}` already exists (url: {}); pass --name <other-id> to register this source under another id",
                existing.url
            ),
        ));
    }
    let added = IndexSource {
        id: id.clone(),
        url: url.trim().to_owned(),
        added_at: Some(now_rfc3339()),
    };
    sources.push(added.clone());
    index::write_index_sources(&home, &sources)?;

    let mut warnings: Vec<String> = Vec::new();
    let mut human = vec![format!("added index source `{id}`: {}", added.url)];
    if global.offline {
        human.push(
            "  cache: not fetched (`--offline` is on; the source is registered only)".to_owned(),
        );
    } else {
        match crate::index::fetch_and_cache(&home, &added, global.insecure_http) {
            Ok(plugins) => human.push(format!(
                "  cache: {plugins} entries written to {}",
                index::cached_index_path(&home, &id).display()
            )),
            Err(reason) => {
                let warning = format!(
                    "index source `{id}` ({}): fetch failed ({reason}); the source is registered but not cached yet",
                    added.url
                );
                human.push(format!("  warning: {warning}"));
                warnings.push(warning);
            }
        }
    }

    let states = crate::index::list_source_states(&home, &sources)?;
    printer.success(index_data(&states, &warnings), &human);
    Ok(0)
}

/// `index remove`：删条目与缓存文件；id 不存在 → `plugin.usage`（退出 2，带用法一行）。
fn run_index_remove(global: &GlobalFlags, id: &str) -> Result<u8, CliError> {
    let printer = Printer::new(global, CommandId::IndexRemove);
    let usage = entry_of(CommandId::IndexRemove).usage;
    let home = Home::discover(global.home.as_deref())?;
    let mut sources =
        index::load_index_sources(&home).map_err(|error| error::index_error(&error))?;
    let Some(position) = sources.iter().position(|source| source.id == id) else {
        return Err(error::usage_error(
            usage,
            format!(
                "no index source with id `{id}`; `rscordis plugin index list` shows the registered sources"
            ),
        ));
    };
    sources.remove(position);
    index::write_index_sources(&home, &sources)?;
    let cache_path = index::cached_index_path(&home, id);
    let mut human = vec![format!("removed index source `{id}`")];
    match fs::remove_file(&cache_path) {
        Ok(()) => human.push(format!("  cache: deleted {}", cache_path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            human.push("  cache: none (no cache file was present)".to_owned());
        }
        Err(error) => {
            return Err(error::internal(format!(
                "cannot delete the cache file {}: {error}",
                cache_path.display()
            )));
        }
    }
    let states = crate::index::list_source_states(&home, &sources)?;
    printer.success(index_data(&states, &[]), &human);
    Ok(0)
}

/// `index list`：只读（不持锁、不抓取）：列源与缓存年龄（`cache{path,age_seconds,stale}`）。
fn run_index_list(global: &GlobalFlags) -> Result<u8, CliError> {
    let printer = Printer::new(global, CommandId::IndexList);
    let home = Home::discover(global.home.as_deref())?;
    let sources = index::load_index_sources(&home).map_err(|error| error::index_error(&error))?;
    let states = crate::index::list_source_states(&home, &sources)?;
    if states.is_empty() {
        let human = vec![
            "no index source configured (add one with `rscordis plugin index add <url>`)"
                .to_owned(),
        ];
        printer.success(index_data(&states, &[]), &human);
        return Ok(0);
    }
    printer.success(index_data(&states, &[]), &source_table_lines(&states));
    Ok(0)
}

/// `index add/remove/list` 的 `--json` data：`sources[]{id,url,added_at,cache{path,age_seconds,stale}}`
/// （§7.2）+ 这次命令的 `warnings[]`。
fn index_data(states: &[SourceState], warnings: &[String]) -> Value {
    let sources: Vec<Value> = states.iter().map(source_json).collect();
    json!({"sources": sources, "warnings": warnings})
}

/// 一个源按 §7.2 的 `sources[]` 形状（`cache{path,age_seconds,stale}`）。
fn source_json(state: &SourceState) -> Value {
    json!({
        "id": state.id,
        "url": state.url,
        "added_at": state.added_at,
        "cache": {
            "path": state.cache_path.display().to_string(),
            "age_seconds": state.age_seconds,
            "stale": state.stale,
        },
    })
}

/// `search` / `info` 的 `--json` data 里的 `indexes[]`（每源这次读取的状态；比 `sources[]` 多
/// `used_cache` / `fetch_error`）。
fn index_report_json(state: &SourceState) -> Value {
    json!({
        "id": state.id,
        "url": state.url,
        "added_at": state.added_at,
        "cache": {
            "path": state.cache_path.display().to_string(),
            "age_seconds": state.age_seconds,
            "stale": state.stale,
        },
        "used_cache": state.used_cache,
        "fetch_error": state.fetch_error,
    })
}

fn index_reports_json(snapshot: &IndexSnapshot) -> Vec<Value> {
    snapshot.sources().iter().map(index_report_json).collect()
}

/// 这次没法用的源（`plugin.index_unreachable` 的机器面：`id` / `url` / `reason`）。
fn unavailable_json(snapshot: &IndexSnapshot) -> Vec<Value> {
    snapshot
        .unavailable()
        .iter()
        .map(|source| {
            json!({
                "id": source.id,
                "url": source.url,
                "reason": source.reason,
            })
        })
        .collect()
}

/// `index list` 的人读表：`ID / URL / CACHE` + 缓存路径与年龄 / 陈旧标记。
fn source_table_lines(states: &[SourceState]) -> Vec<String> {
    if states.is_empty() {
        return Vec::new();
    }
    let id_width = states
        .iter()
        .map(|state| state.id.chars().count())
        .chain(std::iter::once("ID".len()))
        .max()
        .unwrap_or(2)
        + 2;
    let url_width = states
        .iter()
        .map(|state| state.url.chars().count())
        .chain(std::iter::once("URL".len()))
        .max()
        .unwrap_or(3)
        + 2;
    let mut lines = vec![format!(
        "{}{}CACHE",
        pad("ID", id_width),
        pad("URL", url_width)
    )];
    for state in states {
        lines.push(format!(
            "{}{}{}",
            pad(&state.id, id_width),
            pad(&state.url, url_width),
            format_cache_line(state)
        ));
    }
    lines
}

/// 一行缓存信息：`<path> (<age>, stale=<bool>)`。
fn format_cache_line(state: &SourceState) -> String {
    let age = match state.age_seconds {
        Some(seconds) => format_age(seconds),
        None => "no cache".to_owned(),
    };
    format!(
        "{} ({}, stale={})",
        state.cache_path.display(),
        age,
        state.stale
    )
}

/// 缓存年龄的可读写法：`Ns` / `Nm` / `Nd`。
fn format_age(seconds: u64) -> String {
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3_600 {
        format!("{}m", seconds / 60)
    } else {
        format!("{}d", seconds / 86_400)
    }
}

// ---------------------------------------------------------------------------
// search
// ---------------------------------------------------------------------------

/// 一条命中结果（按插件名合并各索引源的版本）。
struct SearchResult {
    name: String,
    description: Option<String>,
    versions: Vec<(String, IndexVersion)>,
}

/// 跑 `plugin search <query>`（§8.7）：抓取（或读缓存）所有索引源，按 `name` / `description` 子串匹配。
pub fn run_search(global: &GlobalFlags, args: &SearchArgs) -> Result<u8, CliError> {
    let printer = Printer::new(global, CommandId::PluginSearch);
    let home = Home::discover(global.home.as_deref())?;
    let snapshot = load_indexes(&home, index_options(global))?;
    let results = search_results(&snapshot, &args.query);
    let warnings = snapshot.warnings().to_vec();
    if !snapshot.unavailable().is_empty() {
        // 抓取失败且无缓存 / `--offline` 下无缓存：退出 5，消息列出仍可用的源（§8.7）。
        return Err(snapshot.unreachable_error().with_data(json!({
            "query": args.query,
            "results": results_json(&results),
            "indexes": index_reports_json(&snapshot),
            "unavailable": unavailable_json(&snapshot),
            "warnings": warnings,
        })));
    }
    let mut human = Vec::new();
    if results.is_empty() {
        human.push(format!(
            "no plugin matches `{}` (searched {} index source(s))",
            args.query,
            snapshot.sources().len()
        ));
    } else {
        human.push(format!("results for `{}` ({}):", args.query, results.len()));
        for result in &results {
            human.push(format!(
                "{} — {}",
                result.name,
                result.description.as_deref().unwrap_or("(no description)")
            ));
            human.extend(version_table_lines(&result.versions));
        }
    }
    for warning in &warnings {
        human.push(format!("warning: {warning}"));
    }
    let data = json!({
        "query": args.query,
        "results": results_json(&results),
        "indexes": index_reports_json(&snapshot),
        "warnings": warnings,
    });
    printer.success(data, &human);
    Ok(0)
}

/// 按 `name` / `description` 做大小写不敏感子串匹配（§8.7），同名插件跨源合并成一条（版本按源顺序）。
fn search_results(snapshot: &IndexSnapshot, query: &str) -> Vec<SearchResult> {
    let needle = query.trim().to_lowercase();
    let mut results: Vec<SearchResult> = Vec::new();
    for entry in snapshot.entries() {
        let plugin = &entry.plugin;
        let matched = plugin.name.to_lowercase().contains(&needle)
            || plugin
                .description
                .as_deref()
                .is_some_and(|description| description.to_lowercase().contains(&needle));
        if !matched {
            continue;
        }
        let position = match results.iter().position(|result| result.name == plugin.name) {
            Some(position) => {
                if results[position].description.is_none() {
                    results[position].description = plugin.description.clone();
                }
                position
            }
            None => {
                results.push(SearchResult {
                    name: plugin.name.clone(),
                    description: plugin.description.clone(),
                    versions: Vec::new(),
                });
                results.len() - 1
            }
        };
        for version in &plugin.versions {
            let seen = results[position].versions.iter().any(|(seen_index, seen)| {
                seen_index == &entry.index && seen.version == version.version
            });
            if !seen {
                results[position]
                    .versions
                    .push((entry.index.clone(), version.clone()));
            }
        }
    }
    results.sort_by(|left, right| left.name.cmp(&right.name));
    results
}

/// `search` 的 `results[]`（§7.2：`name` / `description` / `versions[]{version, source, digest, api,
/// capabilities, published_at, index}`）。
fn results_json(results: &[SearchResult]) -> Vec<Value> {
    results
        .iter()
        .map(|result| {
            let versions: Vec<Value> = result
                .versions
                .iter()
                .map(|(index, version)| version_json(version, index))
                .collect();
            json!({
                "name": result.name,
                "description": result.description,
                "versions": versions,
            })
        })
        .collect()
}

/// 一个版本条目的 `--json` 形状（`search` 的 `versions[]` 与 `info` 的 `index_versions[]` 共用）。
fn version_json(version: &IndexVersion, index: &str) -> Value {
    json!({
        "version": version.version,
        "source": version.source,
        "digest": version.digest,
        "api": version.api,
        "capabilities": version.capabilities,
        "published_at": version.published_at,
        "index": index,
    })
}

/// 版本表（人读）：`VERSION / SOURCE / API / CAPABILITIES / INDEX`。
fn version_table_lines(versions: &[(String, IndexVersion)]) -> Vec<String> {
    if versions.is_empty() {
        return vec!["  (no versions listed in the index)".to_owned()];
    }
    let capabilities = |version: &IndexVersion| -> String {
        if version.capabilities.is_empty() {
            "-".to_owned()
        } else {
            version.capabilities.join(", ")
        }
    };
    let api = |version: &IndexVersion| version.api.clone().unwrap_or_else(|| "-".to_owned());
    let width = |header: &str, pick: &dyn Fn(&(String, IndexVersion)) -> String| -> usize {
        versions
            .iter()
            .map(|entry| pick(entry).chars().count())
            .chain(std::iter::once(header.chars().count()))
            .max()
            .unwrap_or(0)
            + 2
    };
    let version_width = width("VERSION", &|(_, version)| version.version.clone());
    let source_width = width("SOURCE", &|(_, version)| version.source.clone());
    let api_width = width("API", &|(_, version)| api(version));
    let capabilities_width = width("CAPABILITIES", &|(_, version)| capabilities(version));
    let mut lines = vec![format!(
        "  {}{}{}{}INDEX",
        pad("VERSION", version_width),
        pad("SOURCE", source_width),
        pad("API", api_width),
        pad("CAPABILITIES", capabilities_width),
    )];
    for (index, version) in versions {
        lines.push(format!(
            "  {}{}{}{}{}",
            pad(&version.version, version_width),
            pad(&version.source, source_width),
            pad(&api(version), api_width),
            pad(&capabilities(version), capabilities_width),
            index
        ));
    }
    lines
}

// ---------------------------------------------------------------------------
// info
// ---------------------------------------------------------------------------

/// 跑 `plugin info <name>[@<ver>]`（§8.7）：**先看已装**（锁 + `plugins.yaml`），再看索引。
///
/// 坏的索引内容不拒已装插件：索引出错（`index_invalid` / `index_unreachable`）时已装的照样输出，
/// 原因写进 warning；没装的才把索引错误原样报出去。名字既没装也不在索引里 → `plugin.not_installed`（3）。
pub fn run_info(global: &GlobalFlags, args: &InfoArgs) -> Result<u8, CliError> {
    let printer = Printer::new(global, CommandId::PluginInfo);
    let home = Home::discover(global.home.as_deref())?;
    let (name, version_filter) = parse_name_version(&args.name, true, info_usage())?;
    let lock = read_lock(&home)?;
    let entries = Entries::load(&home.plugins_yaml())?;

    // 已装那边先读出来：**索引坏了也不该挡住已装插件**（§5.7：索引字段不参与安全判定）。
    let plugin = lock.plugin(&name);
    let mut installed_versions: Vec<String> = plugin
        .map(|plugin| {
            plugin
                .installed
                .iter()
                .map(|installed| installed.version.clone())
                .collect()
        })
        .unwrap_or_default();
    sort_versions(&mut installed_versions);
    let active = plugin.and_then(|plugin| plugin.active.clone());
    let entry_enabled = entries.disabled(&name).map(|disabled| !disabled);
    let installed_matches_filter = !installed_versions.is_empty()
        && version_filter
            .as_deref()
            .is_none_or(|version| installed_versions.iter().any(|seen| seen == version));

    let mut warnings: Vec<String> = Vec::new();
    let snapshot = match load_indexes(&home, index_options(global)) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            if installed_matches_filter {
                warnings.push(format!("{}: {}", error.code(), error.message()));
                IndexSnapshot::empty()
            } else {
                return Err(error);
            }
        }
    };
    if !snapshot.unavailable().is_empty() {
        if installed_matches_filter {
            let error = snapshot.unreachable_error();
            warnings.push(format!("{}: {}", error.code(), error.message()));
        } else {
            return Err(snapshot.unreachable_error());
        }
    }
    warnings.extend(snapshot.warnings().iter().cloned());

    // 索引里这个名字的条目（跨源合并版本列表；同名插件在各源里的版本都列出，`index` 标来源）。
    let description: Option<String> = snapshot
        .entries()
        .iter()
        .filter(|entry| entry.plugin.name == name)
        .find_map(|entry| entry.plugin.description.clone());
    let mut index_versions: Vec<(String, IndexVersion)> = Vec::new();
    for entry in snapshot
        .entries()
        .iter()
        .filter(|entry| entry.plugin.name == name)
    {
        for version in &entry.plugin.versions {
            if let Some(filter) = &version_filter {
                if version.version != *filter {
                    continue;
                }
            }
            if index_versions
                .iter()
                .any(|(_, seen)| seen.version == version.version)
            {
                continue;
            }
            index_versions.push((entry.index.clone(), version.clone()));
        }
    }
    if !installed_matches_filter && index_versions.is_empty() {
        return Err(error::not_installed_or_indexed(
            &name,
            version_filter.as_deref(),
        ));
    }

    // source / api / capabilities：已装优先（锁里的记录，权威）；没装从索引里选（指定版本 / 最新稳定）。
    let installed_record = plugin.and_then(|plugin| {
        let mut candidates: Vec<&cordis_plugin_store::InstalledVersion> = plugin
            .installed
            .iter()
            .filter(|installed| {
                version_filter
                    .as_deref()
                    .is_none_or(|version| installed.version == version)
            })
            .collect();
        candidates.sort_by(|left, right| {
            match (
                semver::Version::parse(&left.version),
                semver::Version::parse(&right.version),
            ) {
                (Ok(left), Ok(right)) => left.cmp(&right),
                _ => left.version.cmp(&right.version),
            }
        });
        if let Some(active) = plugin.active.as_deref() {
            if let Some(found) = candidates
                .iter()
                .find(|installed| installed.version == active)
            {
                return Some((*found).clone());
            }
        }
        candidates.last().map(|installed| (*installed).clone())
    });
    // 只按版本过滤 / 取最新稳定：从索引版本里选一条来展示 source / api / capabilities。
    let chosen_index: Option<(String, IndexVersion)> = match version_filter.as_deref() {
        Some(version) => index_versions
            .iter()
            .find(|(_, entry)| entry.version == version)
            .cloned(),
        None => {
            let combined = IndexPlugin {
                name: name.clone(),
                description: description.clone(),
                versions: index_versions
                    .iter()
                    .map(|(_, version)| version.clone())
                    .collect(),
            };
            combined
                .latest_stable()
                .or_else(|| combined.versions.first())
                .map(|chosen| {
                    let index = index_versions
                        .iter()
                        .find(|(_, seen)| seen.version == chosen.version)
                        .map(|(index, _)| index.clone())
                        .unwrap_or_default();
                    (index, chosen.clone())
                })
        }
    };

    let (source_value, source_text, api_value, capabilities_value) = match &installed_record {
        Some(record) => (
            crate::lifecycle::source_json(&record.source),
            crate::lifecycle::source_label(&record.source),
            Some(record.api.clone()),
            record.capabilities.clone(),
        ),
        None => match &chosen_index {
            Some((_, version)) => (
                index_source_json(&version.source),
                index_source_label(&version.source),
                version.api.clone(),
                version.capabilities.clone(),
            ),
            None => (Value::Null, "(none)".to_owned(), None, Vec::new()),
        },
    };

    // 人读输出（AC 18 的读取入口：名字、版本列表、来源、兼容范围）。
    let mut human = vec![
        format!("name:         {name}"),
        format!(
            "installed:    {} (versions: {})",
            installed_matches_filter,
            if installed_versions.is_empty() {
                "-".to_owned()
            } else {
                installed_versions.join(", ")
            }
        ),
        format!("active:       {}", active.as_deref().unwrap_or("-")),
        format!(
            "entry:        {}",
            match entry_enabled {
                Some(true) => "enabled",
                Some(false) => "disabled",
                None => "-",
            }
        ),
        format!("source:       {source_text}"),
        format!("api:          {}", api_value.as_deref().unwrap_or("-")),
        format!(
            "capabilities: {}",
            if capabilities_value.is_empty() {
                "-".to_owned()
            } else {
                capabilities_value.join(", ")
            }
        ),
        format!("description:  {}", description.as_deref().unwrap_or("-")),
        format!("index versions ({}):", index_versions.len()),
    ];
    human.extend(version_table_lines(&index_versions));
    for warning in &warnings {
        human.push(format!("warning: {warning}"));
    }

    let data = json!({
        "name": name,
        "installed": installed_matches_filter,
        "active": active,
        "installed_versions": installed_versions,
        "entry": {"id": name, "enabled": entry_enabled},
        "source": source_value,
        "api": api_value,
        "capabilities": capabilities_value,
        "description": description,
        "index_versions": index_versions
            .iter()
            .map(|(index, version)| version_json(version, index))
            .collect::<Vec<_>>(),
        "indexes": index_reports_json(&snapshot),
        "warnings": warnings,
    });
    printer.success(data, &human);
    Ok(0)
}

/// 索引条目的 `source`（OCI ref 或 `file:` 路径）→ 锁同形的 `source{kind,ref,path,vendor}`。
fn index_source_json(source: &str) -> Value {
    match source.strip_prefix("file:") {
        Some(path) => json!({"kind": "local", "ref": null, "path": path, "vendor": null}),
        None => json!({"kind": "registry", "ref": source, "path": null, "vendor": null}),
    }
}

/// 索引条目的 `source` 的人读一行（与 `lifecycle::source_label` 同形）。
fn index_source_label(source: &str) -> String {
    match source.strip_prefix("file:") {
        Some(path) => format!("{path} (local)"),
        None => format!("{source} (registry)"),
    }
}
