//! `rscordis plugin doctor`（M5 方案 §8.6 / §10.3 / §7.2）：只读自查 D1–D16。
//!
//! ## 判据（§8.6，逐行）
//!
//! | # | 检查 | 码 | 级别 | 落在哪 |
//! | --- | --- | --- | --- | --- |
//! | D1 | `cordis.lock` 能解析、`lock_version` 支持、数组写法合法 | `plugin.lock_broken` | 错误 | `cordis-plugin-store::check_structure` |
//! | D2 | 每个 `installed` 版本都有目录、清单与 `entry` 组件 | `plugin.store_missing` | 错误 | `check_structure`（判据唯一实现 `locate_version` + `VersionFiles::component`，宿主解析期同源） |
//! | D3 | `sha256(载荷) == lock.digest` | `plugin.digest_mismatch` | 错误 | 同上 |
//! | D4 | `sha256(manifest.yaml) == lock.manifest_sha256` | `plugin.manifest_mismatch` | 错误 | 同上 |
//! | D5 | 清单可解析，`name` / `version` / `api` / `capabilities` 与锁一致 | `plugin.manifest_mismatch` | 错误 | 本模块 |
//! | D6 | `WasmResolver::load(dir)` 通过（编译 + api + 接口 + 能力，按当前宿主） | `wasm.*` | 错误 | 本模块（宿主同一个 `host::build_wasm_stack` / `host::wasm_config`；`--fast` 跳过） |
//! | D7 | `active` / `previous` 指向 `installed` 内 | `plugin.lock_broken` | 错误 | `check_structure` |
//! | D8 | `plugins.yaml` 能解析、每行 `name` 是已装插件、同名不重复、`id` 不冲突 | `plugin.entries_broken` / `plugin.entry_broken` | 错误 | `check_structure` |
//! | D9 | 已装版本没有 entry 行（`inactive`） | [`CODE_ENTRY_INACTIVE`] | 信息 | 本模块 |
//! | D10 | `plugins/` 下有锁里没有的版本目录 | `plugin.store_orphan` | 警告 | `check_structure` |
//! | D11 | `cordis.yaml` 里指向路径 / 指向未装名的 entry（手工装法） | [`CODE_ENTRY_UNMANAGED`] | 信息 | 本模块 |
//! | D12 | 索引缓存可解析；超过 7 天标 `stale` | [`CODE_INDEX_STALE`] / [`CODE_INDEX_CACHE_INVALID`] / [`CODE_INDEX_SOURCES_INVALID`] | 信息 / 警告 | 本模块（消费 T8 的索引数据面） |
//! | D13 | `vendor.lock` 与 `vendor/` 一致 | `plugin.vendor_mismatch` | 警告 | 本模块 |
//! | D14 | `wkg` 存在性 + 版本线 | `plugin.tool_missing` / `plugin.tool_version` | 警告 | 本模块（T2 的 `ToolLocator` / `WkgTransport`） |
//! | D15 | `.tmp/` 有残留 | [`CODE_TMP_RESIDUE`] | 信息 | 本模块 |
//! | D16 | `host.yaml` 能解析（含 wasm 配置过得了宿主限额校验） | `plugin.usage` | 错误 | 本模块（宿主同一份 `host::wasm_config` / `host::wasm_config_error`） |
//!
//! **与宿主同一份配置 / 接线**：`WasmConfig` 只有一份正文——`host::wasm_config(&HostSettings)`（宿主 /
//! 探针的 `build_wasm_stack` 与 D16 的 `WasmConfig::validate` 都调它）；D16 的错误消息复用
//! `host::wasm_config_error` 的格式化；D6 走宿主同一个 `host::build_wasm_stack`。不在这里另造一份字段或消息。
//!
//! **信息 / 警告项的自有 code**（本模块的 `CODE_*` 常量）：D9 / D11 / D12 / D15 在 §8.6 的码列写
//! 「—」（D11 写 `entry.unmanaged`）——它们**不是** §7.3 的 `plugin.*` 码、不进 `ALL_CODES`、不影响退出码
//! （只有**错误级** finding 才退 8）。`--json` 的 `findings[].code` 要一个稳定标识，这里给出固定的那几个。
//!
//! ## 输出顺序（固定）
//!
//! 1. `check_structure` 的 finding（D1–D4 / D7 / D8 / D10，按它自己的 push 序）；
//! 2. 本模块的检查，按 D 号：D5 → D6 → D9 → D11 → D12 → D13 → D14 → D15 → D16。
//!
//! D5 / D6 逐插件（`name` 升序）× 逐已装版本（semver 升序，与锁写回同一条 `sort_versions`）；D9 逐插件；
//! D11 按 `cordis.yaml` 行序；D12 按 `index-sources.yaml` 的源序；D13 按 `vendor.lock` 的包序；
//! D15 按 `.tmp/` 条目名序。
//!
//! ## 只读（验收 13 / 卡片 ②）
//!
//! 全程只 `read` / `read_dir` / `metadata`：不建 home、不写 `.lock` / `.tmp` / 缓存 / 锁 / 条目、
//! 不持锁、不自动修复、不抓索引（D12 只读缓存）；**不启动插件**——D6 只是静态编译 + 加载前校验
//! （`WasmResolver::load`），不是激活，不打插件的任何日志。D14 会跑一次 `wkg --version`（本地子进程，
//! 不出网、不写文件）。
//!
//! ## 退出码（§8.6 / §7.3）
//!
//! 有**错误**级 finding → 8；只有警告 / 信息 → 0；空数据（没有任何可检查项）→ 人读报「无可检查项」、退出 0。
//! **退出码只看 finding 的 `severity`**（错误 → 8，警告 / 信息 → 0），**不走 §7.3 的「码 → 退出码」映射**
//! （`error::exit_code_for`）：同一个码在别的命令上可能是另一个退出码（如 `plugin.usage` 在 `add` 是 2、
//! 在 doctor 的 D16 是 8）。`--json` 的 `ok` = 退出码为 0（有错误级 finding 时 `ok: false`）。
//! 「无可检查项」只在**没有可查内容、且 findings 为空**时打（空 home 但有坏 `host.yaml` / 缺 `wkg` 这类
//! 带 finding 的情况不再打，免得与 error / warning 行自相矛盾）。

use std::collections::BTreeSet;
use std::fs;
use std::path::{Component, Path};
use std::rc::Rc;

use cordis_loader::entry::EntryOptions;
use cordis_loader::fs::FileStore;
use cordis_loader::value::ConfigValue;
use cordis_loader::yaml::parse_entry_yaml;
use cordis_plugin_store::index::{
    cached_index_age_seconds, cached_index_path, load_cached_index, load_index_sources,
    CACHE_STALE_AFTER_SECONDS,
};
use cordis_plugin_store::locate_version;
use cordis_plugin_store::{
    check_structure, sha256_digest, Entries, Finding, Home, InstalledVersion, Lock, LockedPlugin,
    Severity, LOCK_VERSION,
};
use cordis_runtime::StdFileStore;
use cordis_wasm::Manifest;
use serde_json::{json, Value};

use crate::cli::{DoctorArgs, GlobalFlags};
use crate::commands::CommandId;
use crate::error::{self, CliError, USAGE, VENDOR_MISMATCH};
use crate::host::{build_wasm_stack, wasm_config, wasm_config_error};
use crate::lifecycle::{sort_versions, Printer, RESERVED_NAMES};
use crate::probe::SilentSink;
use crate::resolve::HostSettings;
use crate::tools::{ToolErrorKind, ToolLocator, WkgTransport, SUPPORTED_VERSION_LINE, TOOL_NAME};

/// 有错误级 finding 时的退出码（§7.3 的固定表：8 = `doctor` 发现不一致）。
pub const EXIT_INCONSISTENT: u8 = 8;

/// D9 的 code：已装版本没有 entry 行（`inactive`，提示 `enable`）。信息项、不进 §7.3 的 `plugin.*` 码表。
pub const CODE_ENTRY_INACTIVE: &str = "entry.inactive";
/// D11 的 code：`cordis.yaml` 里指向路径 / 指向未装名的 entry（手工装法）。信息项（§8.6 / D-M5-23）。
pub const CODE_ENTRY_UNMANAGED: &str = "entry.unmanaged";
/// D11 的兜底 code：`cordis.yaml` 读不了 / 不是 entry 数组 / 某行没有名字。警告项。
pub const CODE_ENTRY_INVALID: &str = "entry.invalid";
/// D12 的 code：索引缓存超过 7 天（`stale`）。信息项。
pub const CODE_INDEX_STALE: &str = "index.stale";
/// D12 的 code：某个索引源的缓存文件解析不了。警告项。
pub const CODE_INDEX_CACHE_INVALID: &str = "index.cache_invalid";
/// D12 的 code：`index-sources.yaml` 解析不了 / 读不了。警告项。
pub const CODE_INDEX_SOURCES_INVALID: &str = "index.sources_invalid";
/// D15 的 code：`.tmp/` 下的残留（崩溃 / 被打断的命令留下的）。信息项。
pub const CODE_TMP_RESIDUE: &str = "tmp.residue";

/// `wkg` 的检查结论（D14 + `--json` 的 `tools.wkg` + 人读的 `tools:` 那一行）。
#[derive(Debug, Clone, PartialEq, Eq)]
enum WkgState {
    /// 找到工具且版本在支持的线上（`raw` 是 `wkg --version` 的首行原文）。
    Ok(String),
    /// 找到工具但版本不在支持的线上（`actual` 是实际版本原文）。
    Unsupported(String),
    /// 工具缺失（`CORDIS_WKG` 不合法 / `PATH` 上没有）。
    Missing,
    /// 工具在，但 `wkg --version` 跑不起来（非 0 / 超时）。
    Failed,
}

impl WkgState {
    /// `--json` 的 `tools.wkg`：找到且报得出结论时是版本 / 首行原文；缺失或跑不起来是 `null`。
    fn json(&self) -> Value {
        match self {
            Self::Ok(raw) | Self::Unsupported(raw) => json!(raw),
            Self::Missing | Self::Failed => Value::Null,
        }
    }

    /// 人读 `tools: wkg=...` 的值（不含前缀）。
    fn human(&self) -> String {
        match self {
            Self::Ok(raw) => raw.clone(),
            Self::Unsupported(actual) => {
                format!("{actual} (unsupported; expected {TOOL_NAME} {SUPPORTED_VERSION_LINE})")
            }
            Self::Missing => "missing".to_owned(),
            Self::Failed => "error".to_owned(),
        }
    }
}

/// 一次 `doctor` 的全部结论（人读与 `--json` 共用同一份数据，§10.2）。
#[derive(Debug)]
struct Report {
    findings: Vec<Finding>,
    lock_version: Option<i64>,
    wkg: WkgState,
    nothing_to_check: bool,
}

impl Report {
    /// 有没有错误级 finding（有 → 退出码 8）。
    fn has_errors(&self) -> bool {
        self.findings
            .iter()
            .any(|finding| finding.severity == Severity::Error)
    }

    /// `--json` 的 `data`（§7.2：`home` / `findings[]` / `tools{wkg}` / `lock_version`）。
    fn data(&self, home: &Home) -> Value {
        let findings: Vec<Value> = self.findings.iter().map(finding_json).collect();
        let mut data = json!({
            "home": home.root().display().to_string(),
            "findings": findings,
            "tools": { "wkg": self.wkg.json() },
            "lock_version": self.lock_version,
        });
        if self.nothing_to_check {
            data["message"] = json!("nothing to check (无可检查项): no plugins are installed");
        }
        data
    }

    /// 人读输出（stderr）：每条 finding 一行 `severity code plugin version path message`，
    /// 外加 `tools{wkg}`、锁版本与计数。
    fn human_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for finding in &self.findings {
            lines.push(format!(
                "{} {} {} {} {} {}",
                finding.severity.as_str(),
                finding.code,
                finding.plugin.as_deref().unwrap_or("-"),
                finding.version.as_deref().unwrap_or("-"),
                finding.path.as_deref().unwrap_or("-"),
                flatten(&finding.message)
            ));
        }
        let lock_version = self
            .lock_version
            .map(|version| version.to_string())
            .unwrap_or_else(|| "-".to_owned());
        let errors = self.count(Severity::Error);
        let warnings = self.count(Severity::Warning);
        let infos = self.count(Severity::Info);
        lines.push(format!("lock_version: {lock_version}"));
        lines.push(format!("tools: wkg={}", self.wkg.human()));
        lines.push(format!(
            "findings: {} (error {errors}, warning {warnings}, info {infos})",
            self.findings.len()
        ));
        if self.nothing_to_check {
            lines.push("nothing to check (无可检查项): no plugins are installed".to_owned());
        }
        lines
    }

    fn count(&self, severity: Severity) -> usize {
        self.findings
            .iter()
            .filter(|finding| finding.severity == severity)
            .count()
    }
}

/// 跑 `plugin doctor [--fast]`：只报不改；有错误级 finding → 退出码 8，否则 0。
///
/// 出口走共用的 [`Printer`]：`--json` 写 stdout 的 `findings` 外壳（`ok` = 退出码为 0），人读写 stderr。
pub fn run(global: &GlobalFlags, args: &DoctorArgs) -> Result<u8, CliError> {
    let printer = Printer::new(global, CommandId::PluginDoctor);
    let home = Home::discover(global.home.as_deref()).map_err(CliError::from)?;
    let report = check(&home, args.fast);
    let ok = !report.has_errors();
    printer.findings(ok, report.data(&home), &report.human_lines());
    Ok(if ok { 0 } else { EXIT_INCONSISTENT })
}

/// 跑一遍 D1–D16（只读），返回这份报告。
fn check(home: &Home, fast: bool) -> Report {
    // 1. store 的结构检查：D1–D4 / D7 / D8 / D10（唯一实现，与宿主解析期同源）。
    let mut findings = check_structure(home);
    let mut anything = false;

    // 锁与条目再读一份（只读）：D5 / D6 / D9 与 `lock_version` 要它们；坏文件已由 check_structure 报过。
    let lock = Lock::load(&home.lock_file()).ok();
    let entries = Entries::load(&home.plugins_yaml()).ok();
    if lock.is_none() || entries.is_none() {
        // 锁 / 条目解析不了：check_structure 已报 D1 / D8，这里不算「无可检查项」。
        anything = true;
    }
    if let Some(lock) = &lock {
        if !lock.plugins.is_empty() {
            anything = true;
        }
    }
    if let Some(entries) = &entries {
        if !entries.is_empty() {
            anything = true;
        }
    }
    if store_has_versions(home) {
        anything = true;
    }

    // host.yaml（D16）先读出来：D6 要用同一份宿主设置；解析失败 / wasm 配置不合法的 finding 按固定顺序放最后。
    // `WasmConfig` 走宿主那一份 `crate::host::wasm_config`（不另造一份）：D16 的 `validate()` 判的就是宿主
    // 建栈用的配置，D6 的宿主栈也用同一份。
    let host_settings = HostSettings::load(home);
    let host_wasm_config = host_settings.as_ref().ok().map(wasm_config);
    let host_wasm_config_error = host_wasm_config
        .as_ref()
        .and_then(|config| config.validate().err());
    // 只有「解析得了、wasm 配置也过得了限额校验」的 host.yaml 才能拿来跑 D6（不拿默认设置假装能校验）。
    let host_usable = host_settings
        .as_ref()
        .ok()
        .filter(|_| host_wasm_config_error.is_none());

    // 2. D5 / D6：逐插件（name 升序）× 逐已装版本（semver 升序）。
    let mut d5 = Vec::new();
    let mut d6 = Vec::new();
    let mut host_config_errors = Vec::new();
    if let Some(lock) = &lock {
        check_manifests(
            home,
            lock,
            &mut d5,
            fast,
            host_usable,
            &mut d6,
            &mut host_config_errors,
        );
    }
    findings.extend(d5);
    findings.extend(d6);

    // 3. D9：已装版本没有 entry 行（inactive，提示 enable）。
    if let (Some(lock), Some(entries)) = (&lock, &entries) {
        findings.extend(check_inactive_entries(home, lock, entries));
    }

    // 4. D11：cordis.yaml 里的手工 entry。
    if check_cordis_yaml(home, lock.as_ref(), &mut findings) {
        anything = true;
    }

    // 5. D12：索引缓存（消费 T8 的数据面：load_index_sources / load_cached_index / age）。
    if check_indexes(home, &mut findings) {
        anything = true;
    }

    // 6. D13：vendor.lock 与 vendor/。
    if check_vendor(home, &mut findings) {
        anything = true;
    }

    // 7. D14：wkg 存在性 + 版本线（本地形态不需要工具：只警告、不改退出码）。
    let wkg = check_tool(&mut findings);

    // 8. D15：.tmp/ 残留。
    if check_tmp(home, &mut findings) {
        anything = true;
    }

    // 9. D16：host.yaml 能解析（解析失败 / wasm 配置过不了宿主限额校验 / 宿主栈建不起来 → plugin.usage，
    // 错误级）。`--fast` 也照查前两条（它们是配置层的事，不依赖 D6 的编译）。
    let host_yaml = home.host_yaml().display().to_string();
    if let Err(error) = &host_settings {
        findings.push(finding(
            Severity::Error,
            USAGE,
            None,
            None,
            Some(host_yaml.clone()),
            error.message().to_owned(),
        ));
    }
    if let Some(error) = &host_wasm_config_error {
        // 消息口径与宿主启动同一份（`host::wasm_config_error` 的格式化）：文件 + `wasm config:` + 码 + 原因。
        findings.push(finding(
            Severity::Error,
            USAGE,
            None,
            None,
            Some(host_yaml),
            wasm_config_error(home, error).message().to_owned(),
        ));
    }
    findings.extend(host_config_errors);

    // 「无可检查项」只在「真没有东西可查」**且**没有报出任何 finding 时给：空 home + 坏 `host.yaml` /
    // 缺 `wkg` 这类会有 finding 的情况不再同时打「无可检查项」（免得跟 error / warning 行自相矛盾）。
    let nothing_to_check = !anything && findings.is_empty();
    Report {
        findings,
        lock_version: lock.as_ref().map(|_| LOCK_VERSION),
        wkg,
        nothing_to_check,
    }
}

/// D5：把清单与锁对一遍（可解析、`name` / `version` / `api` / `capabilities` 一致）；顺带收集 D6 的候选
/// （清单解析通过、`entry` 组件在的那些版本），交给 D6 逐个 `WasmResolver::load`。
///
/// 目录缺 / 清单读不了（D2 已报）、`entry` 组件缺（D2 已报）的版本**不在这里再报一遍**——同一条问题只落
/// 一条 finding；清单解析不了的版本报一条 D5，并且不跑 D6（`WasmResolver::load` 会报同一条 `wasm.manifest`）。
fn check_manifests(
    home: &Home,
    lock: &Lock,
    d5: &mut Vec<Finding>,
    fast: bool,
    host_settings: Option<&HostSettings>,
    d6: &mut Vec<Finding>,
    host_config_errors: &mut Vec<Finding>,
) {
    let mut plugins: Vec<&LockedPlugin> = lock.plugins.iter().collect();
    plugins.sort_by(|left, right| left.name.cmp(&right.name));

    let mut candidates: Vec<(String, String, String)> = Vec::new();
    for plugin in &plugins {
        let mut versions: Vec<String> = plugin
            .installed
            .iter()
            .map(|installed| installed.version.clone())
            .collect();
        sort_versions(&mut versions);
        for version in &versions {
            let Some(item) = plugin.installed_version(version) else {
                continue;
            };
            check_one_manifest(home, plugin, item, d5, &mut candidates);
        }
    }

    if fast || candidates.is_empty() {
        return;
    }
    let Some(settings) = host_settings else {
        // host.yaml 解析不了 / wasm 配置不合法：D16 会报，D6 按当前宿主「起不来」跳过。
        return;
    };
    // 与宿主 / 探针同一份接线（D-M5-17：空事件表、无服务绑定、dynamic_services = false、限额取 host.yaml）：
    // `build_wasm_stack` 内部调的也是 `host::wasm_config`（与 D16 校验的那一份配置同源）。
    //
    // 注意：`host.yaml` 的 `auto_tick ` 是 `Some(..)` 时，建栈会起一个推进 epoch 的 ticker 线程（只碰
    // `Engine`，不碰 home / 文件）；D6 只做静态编译，这个线程仅在 doctor 期间短暂存在、随栈 drop 结束，无害。
    let stack = match build_wasm_stack(home, settings, Rc::new(SilentSink)) {
        Ok(stack) => stack,
        Err(error) => {
            host_config_errors.push(finding(
                Severity::Error,
                error.code(),
                None,
                None,
                Some(home.host_yaml().display().to_string()),
                error.message().to_owned(),
            ));
            return;
        }
    };
    let store: Rc<dyn FileStore> = Rc::new(StdFileStore::new());
    let resolver = stack
        .wasm
        .resolver(Rc::clone(&store), Rc::clone(&stack.contract));
    // 保住执行器（句柄只是编号 + 线程 id）；D6 跑完之前不能丢。
    let _runtime = stack.runtime;
    for (name, version, dir) in candidates {
        if let Err(error) = resolver.load(&dir) {
            d6.push(finding(
                Severity::Error,
                error.code.as_str(),
                Some(&name),
                Some(&version),
                Some(dir),
                format!(
                    "plugin `{name}` version `{version}`: {}: {}",
                    error.code.as_str(),
                    error.message
                ),
            ));
        }
    }
}

/// D5 的一个已装版本：解析清单并与锁记录对一遍；通过时把目录放进 D6 候选。
fn check_one_manifest(
    home: &Home,
    plugin: &LockedPlugin,
    item: &InstalledVersion,
    d5: &mut Vec<Finding>,
    candidates: &mut Vec<(String, String, String)>,
) {
    let name = plugin.name.as_str();
    let version = item.version.as_str();
    // 目录 + 清单走 store 的 `locate_version`（D2 判据的唯一实现；缺件已由 D2 报，这里只跳过）。
    let Ok(files) = locate_version(home, name, version) else {
        return;
    };
    let manifest_label = files.manifest_path.display().to_string();
    let Ok(text) = std::str::from_utf8(&files.manifest_bytes) else {
        return;
    };
    let manifest = match Manifest::parse(text, &manifest_label) {
        Ok(manifest) => manifest,
        Err(error) => {
            d5.push(finding(
                Severity::Error,
                error::MANIFEST_MISMATCH,
                Some(name),
                Some(version),
                Some(manifest_label),
                format!(
                    "plugin `{name}` version `{version}`: manifest cannot be parsed: {}: {}",
                    error.code.as_str(),
                    error.message
                ),
            ));
            return;
        }
    };

    let mut differences: Vec<String> = Vec::new();
    if manifest.name != plugin.name {
        differences.push(format!(
            "name: lock `{}` vs manifest `{}`",
            plugin.name, manifest.name
        ));
    }
    if manifest.version.to_string() != version {
        differences.push(format!(
            "version: lock `{version}` vs manifest `{}`",
            manifest.version
        ));
    }
    if manifest.api_range != item.api {
        differences.push(format!(
            "api: lock `{}` vs manifest `{}`",
            item.api, manifest.api_range
        ));
    }
    let lock_capabilities = sorted_words(&item.capabilities);
    let manifest_capabilities = sorted_words(
        &manifest
            .capabilities
            .iter()
            .map(|capability| capability.as_str().to_owned())
            .collect::<Vec<_>>(),
    );
    if lock_capabilities != manifest_capabilities {
        differences.push(format!(
            "capabilities: lock [{}] vs manifest [{}]",
            lock_capabilities.join(", "),
            manifest_capabilities.join(", ")
        ));
    }
    if !differences.is_empty() {
        d5.push(finding(
            Severity::Error,
            error::MANIFEST_MISMATCH,
            Some(name),
            Some(version),
            Some(manifest_label),
            format!(
                "plugin `{name}` version `{version}`: manifest does not match cordis.lock: {}",
                differences.join("; ")
            ),
        ));
        return;
    }

    // D6 候选：清单解析通过、`entry` 组件在。组件判据直接调 store 的 `VersionFiles::component`（与 D2
    // 同一份实现：`entry` 路径归一 + 存在性只在那里写一次）；组件缺 / `entry` 越界已由 D2 报，这里不进候选。
    if matches!(files.component(), Ok(Some(_))) {
        candidates.push((
            name.to_owned(),
            version.to_owned(),
            files.dir.display().to_string(),
        ));
    }
}

/// D9：锁里有已装版本、`plugins.yaml` 里却没有对应行（`inactive`）→ 信息项（提示 `enable`）。
fn check_inactive_entries(home: &Home, lock: &Lock, entries: &Entries) -> Vec<Finding> {
    let mut plugins: Vec<&LockedPlugin> = lock.plugins.iter().collect();
    plugins.sort_by(|left, right| left.name.cmp(&right.name));
    let mut findings = Vec::new();
    for plugin in plugins {
        if plugin.installed.is_empty() || entries.row(&plugin.name).is_some() {
            continue;
        }
        findings.push(finding(
            Severity::Info,
            CODE_ENTRY_INACTIVE,
            Some(&plugin.name),
            plugin.active.as_deref(),
            Some(home.plugins_yaml().display().to_string()),
            format!(
                "plugin `{}` is installed but has no managed entry row (inactive); run `rscordis plugin enable {}` to enable it",
                plugin.name, plugin.name
            ),
        ));
    }
    findings
}

/// D11：`cordis.yaml` 里指向路径 / 指向未装名的 entry（手工装法）→ 信息项 `entry.unmanaged`。
///
/// 读不了 / 不是 entry 数组 / 某行没有名字 → 警告项 [`CODE_ENTRY_INVALID`]（不静默丢）。返回有没有需要检查
/// 的内容（给「无可检查项」用）。
fn check_cordis_yaml(home: &Home, lock: Option<&Lock>, findings: &mut Vec<Finding>) -> bool {
    let path = home.cordis_yaml();
    let label = path.display().to_string();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return false,
        Err(error) => {
            findings.push(finding(
                Severity::Warning,
                CODE_ENTRY_INVALID,
                None,
                None,
                Some(label.clone()),
                format!("{label}: cannot read cordis.yaml: {error}"),
            ));
            return true;
        }
    };
    let document = match parse_entry_yaml(&label, &text) {
        Ok(Some(document)) => document,
        Ok(None) => return false,
        Err(error) => {
            findings.push(finding(
                Severity::Warning,
                CODE_ENTRY_INVALID,
                None,
                None,
                Some(label),
                format!(
                    "cordis.yaml is invalid: {} (at {})",
                    error.message(),
                    error.location()
                ),
            ));
            return true;
        }
    };
    let ConfigValue::Array(items) = document.value() else {
        findings.push(finding(
            Severity::Warning,
            CODE_ENTRY_INVALID,
            None,
            None,
            Some(label),
            "cordis.yaml must be a top-level array of entries".to_owned(),
        ));
        return true;
    };
    if items.is_empty() {
        return false;
    }
    for (index, row) in items.iter().enumerate() {
        let options = EntryOptions::from_value(row.clone());
        let Some(name) = options.name() else {
            findings.push(finding(
                Severity::Warning,
                CODE_ENTRY_INVALID,
                None,
                None,
                Some(label.clone()),
                format!("cordis.yaml entry[{index}]: missing a string `name`"),
            ));
            continue;
        };
        let name = name.to_owned();
        // loader 的内置名与原生注册名不是托管插件（M4 的口径），不算「未装名」。
        if name.starts_with("cordis:") || RESERVED_NAMES.contains(&name.as_str()) {
            continue;
        }
        let path_like = name.contains('/')
            || name.contains('\\')
            || name.starts_with('.')
            || Path::new(&name).is_absolute();
        let installed = lock.is_some_and(|lock| lock.plugin(&name).is_some());
        if path_like || !installed {
            let reason = if path_like {
                "is a path entry (manual install)"
            } else {
                "names a plugin that is not installed in cordis.lock"
            };
            findings.push(finding(
                Severity::Info,
                CODE_ENTRY_UNMANAGED,
                if path_like { None } else { Some(&name) },
                None,
                Some(label.clone()),
                format!(
                    "cordis.yaml entry[{index}] (name `{name}`): {reason}; this entry is unmanaged by rscordis (migrate with `rscordis plugin add <dir>` and remove the old row)"
                ),
            ));
        }
    }
    true
}

/// D12：索引源与缓存（只读缓存、不抓取）。返回有没有索引源 / 坏配置（给「无可检查项」用）。
fn check_indexes(home: &Home, findings: &mut Vec<Finding>) -> bool {
    let sources = match load_index_sources(home) {
        Ok(sources) => sources,
        Err(error) => {
            findings.push(finding(
                Severity::Warning,
                CODE_INDEX_SOURCES_INVALID,
                None,
                None,
                Some(error.path().to_owned()),
                format!("index sources are unreadable: {}", error.reason()),
            ));
            return true;
        }
    };
    if sources.is_empty() {
        return false;
    }
    for source in &sources {
        let cache_path = cached_index_path(home, &source.id).display().to_string();
        match load_cached_index(home, &source.id) {
            Err(error) => findings.push(finding(
                Severity::Warning,
                CODE_INDEX_CACHE_INVALID,
                None,
                None,
                Some(cache_path),
                format!(
                    "index cache for source `{}` is invalid: {}",
                    source.id,
                    error.reason()
                ),
            )),
            Ok(None) => {}
            Ok(Some(_)) => match cached_index_age_seconds(home, &source.id) {
                Err(error) => findings.push(finding(
                    Severity::Warning,
                    CODE_INDEX_CACHE_INVALID,
                    None,
                    None,
                    Some(cache_path),
                    format!(
                        "index cache for source `{}` is unreadable: {}",
                        source.id,
                        error.reason()
                    ),
                )),
                Ok(Some(age)) if age > CACHE_STALE_AFTER_SECONDS => findings.push(finding(
                    Severity::Info,
                    CODE_INDEX_STALE,
                    None,
                    None,
                    Some(cache_path),
                    format!(
                        "index cache for source `{}` is stale: {age}s old (> {} days); refresh it with `rscordis plugin search`",
                        source.id,
                        CACHE_STALE_AFTER_SECONDS / 86_400
                    ),
                )),
                _ => {}
            },
        }
    }
    true
}

/// D13：`vendor.lock` 与 `vendor/` 一致（缺文件 / 摘要不符 / 锁本身不合法 → `plugin.vendor_mismatch` 警告）。
///
/// 只读：缺 `vendor.lock` 就没有要检查的；**不做** vendored 安装（T9），只检查。
fn check_vendor(home: &Home, findings: &mut Vec<Finding>) -> bool {
    let lock_path = home.vendor_lock();
    if !lock_path.is_file() {
        return false;
    }
    let label = lock_path.display().to_string();
    let text = match fs::read_to_string(&lock_path) {
        Ok(text) => text,
        Err(error) => {
            findings.push(finding(
                Severity::Warning,
                VENDOR_MISMATCH,
                None,
                None,
                Some(label.clone()),
                format!("{label}: cannot read vendor.lock: {error}"),
            ));
            return true;
        }
    };
    let packages = match parse_vendor_lock(&label, &text) {
        Ok(packages) => packages,
        Err(reason) => {
            findings.push(finding(
                Severity::Warning,
                VENDOR_MISMATCH,
                None,
                None,
                Some(label),
                format!("vendor.lock is invalid: {reason}"),
            ));
            return true;
        }
    };
    for package in &packages {
        let path = home.vendor_dir().join(&package.file);
        let path_label = path.display().to_string();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                findings.push(finding(
                    Severity::Warning,
                    VENDOR_MISMATCH,
                    Some(&package.name),
                    Some(&package.version),
                    Some(path_label),
                    format!(
                        "vendor file `{}` for `{}@{}` is missing or unreadable ({error})",
                        package.file, package.name, package.version
                    ),
                ));
                continue;
            }
        };
        let actual = sha256_digest(&bytes);
        if !actual.eq_ignore_ascii_case(&package.digest) {
            findings.push(finding(
                Severity::Warning,
                VENDOR_MISMATCH,
                Some(&package.name),
                Some(&package.version),
                Some(path_label),
                format!(
                    "vendor file `{}` for `{}@{}`: digest mismatch: vendor.lock declares {}, sha256(file) is {actual}",
                    package.file, package.name, package.version, package.digest
                ),
            ));
        }
    }
    true
}

/// `vendor.lock` 的一个包（§6.5：`name` / `version` / `file` / `digest`）。
#[derive(Debug)]
struct VendorPackage {
    name: String,
    version: String,
    file: String,
    digest: String,
}

/// 解析 `vendor.lock`（`vendor_version: 1` + `packages[]`）：不合法回原因（进 `plugin.vendor_mismatch` 的
/// 消息）。不写文件。
fn parse_vendor_lock(label: &str, text: &str) -> Result<Vec<VendorPackage>, String> {
    let document = match parse_entry_yaml(label, text) {
        Ok(Some(document)) => document,
        Ok(None) => return Err("file is empty".to_owned()),
        Err(error) => {
            return Err(format!(
                "invalid yaml: {} (at {})",
                error.message(),
                error.location()
            ))
        }
    };
    let ConfigValue::Object(root) = document.value() else {
        return Err("vendor.lock must be a top-level mapping".to_owned());
    };
    match root.get("vendor_version") {
        Some(ConfigValue::Int(1)) => {}
        Some(other) => {
            return Err(format!(
                "`vendor_version` must be 1, got {}",
                value_kind(other)
            ))
        }
        None => return Err("missing required field `vendor_version`".to_owned()),
    }
    let Some(ConfigValue::Array(items)) = root.get("packages") else {
        return Err("missing required array `packages`".to_owned());
    };
    let mut packages = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let ConfigValue::Object(object) = item else {
            return Err(format!(
                "packages[{index}]: expected a mapping, got {}",
                value_kind(item)
            ));
        };
        let field = |key: &str| -> Result<String, String> {
            match object.get(key) {
                Some(ConfigValue::Str(text)) if !text.trim().is_empty() => Ok(text.to_string()),
                Some(other) => Err(format!(
                    "packages[{index}].{key}: expected a non-empty string, got {}",
                    value_kind(other)
                )),
                None => Err(format!("packages[{index}]: missing required field `{key}`")),
            }
        };
        let name = field("name")?;
        let version = field("version")?;
        let file = field("file")?;
        let digest = field("digest")?;
        if !is_safe_relative(&file) {
            return Err(format!(
                "packages[{index}].file: `{file}` must be a relative path inside vendor/"
            ));
        }
        packages.push(VendorPackage {
            name,
            version,
            file,
            digest,
        });
    }
    Ok(packages)
}

/// D14：`wkg` 的存在性与版本线（本地形态不需要工具 → 警告级，不改退出码；`--offline` 不影响它，因为
/// `wkg --version` 不出网）。
fn check_tool(findings: &mut Vec<Finding>) -> WkgState {
    let locator = ToolLocator::from_env();
    let transport = match WkgTransport::discover(&locator) {
        Ok(transport) => transport,
        Err(error) => {
            findings.push(finding(
                Severity::Warning,
                error::TOOL_MISSING,
                None,
                None,
                None,
                error::tool_missing(SUPPORTED_VERSION_LINE, &error.stderr)
                    .message()
                    .to_owned(),
            ));
            return WkgState::Missing;
        }
    };
    match transport.version() {
        Ok(version) => WkgState::Ok(version.raw),
        Err(error) => match error.kind {
            ToolErrorKind::VersionUnsupported => {
                let actual = error.stderr.clone();
                findings.push(finding(
                    Severity::Warning,
                    error::TOOL_VERSION,
                    None,
                    None,
                    None,
                    error::tool_version(&actual, SUPPORTED_VERSION_LINE)
                        .message()
                        .to_owned(),
                ));
                WkgState::Unsupported(actual)
            }
            ToolErrorKind::Missing => {
                findings.push(finding(
                    Severity::Warning,
                    error::TOOL_MISSING,
                    None,
                    None,
                    None,
                    error::tool_missing(SUPPORTED_VERSION_LINE, &error.stderr)
                        .message()
                        .to_owned(),
                ));
                WkgState::Missing
            }
            ToolErrorKind::Failed | ToolErrorKind::Timeout => {
                findings.push(finding(
                    Severity::Warning,
                    error::TOOL_VERSION,
                    None,
                    None,
                    None,
                    format!(
                        "cannot determine the `{TOOL_NAME}` version: `{TOOL_NAME} --version` failed: {} (expected {TOOL_NAME} {SUPPORTED_VERSION_LINE})",
                        first_line(&error.stderr)
                    ),
                ));
                WkgState::Failed
            }
        },
    }
}

/// D15：`.tmp/` 下有残留（只在目录里真有东西时报；空 `.tmp/` 不算）。
fn check_tmp(home: &Home, findings: &mut Vec<Finding>) -> bool {
    let tmp = home.tmp_dir();
    let Ok(listing) = fs::read_dir(&tmp) else {
        return false;
    };
    let mut names: Vec<String> = listing
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    if names.is_empty() {
        return false;
    }
    for name in names {
        let path = tmp.join(&name);
        findings.push(finding(
            Severity::Info,
            CODE_TMP_RESIDUE,
            None,
            None,
            Some(path.display().to_string()),
            format!(
                "leftover `.tmp/{name}`: an interrupted command left it behind; doctor does not remove it (delete it yourself once no rscordis is running)"
            ),
        ));
    }
    true
}

/// `--json` 的 finding 对象（§7.2：`severity` / `code` / `plugin` / `version` / `path` / `message`）。
fn finding_json(finding: &Finding) -> Value {
    json!({
        "severity": finding.severity.as_str(),
        "code": finding.code,
        "plugin": finding.plugin,
        "version": finding.version,
        "path": finding.path,
        "message": finding.message,
    })
}

/// 造一条 finding。
fn finding(
    severity: Severity,
    code: &'static str,
    plugin: Option<&str>,
    version: Option<&str>,
    path: Option<String>,
    message: String,
) -> Finding {
    Finding {
        severity,
        code,
        plugin: plugin.map(str::to_owned),
        version: version.map(str::to_owned),
        path,
        message,
    }
}

/// 人读一行里的 message 要单行：把换行折成空格（`plugin.usage` 的 host.yaml 消息带 usage 行）。
fn flatten(message: &str) -> String {
    message
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// `wkg --version` 失败时的第一行（人读消息里的原因）。
fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("no output")
        .to_owned()
}

/// 能力词排序后比较（锁记原值、清单按写的来；顺序不算不一致）。
fn sorted_words(words: &[String]) -> Vec<String> {
    let mut sorted = words.to_vec();
    sorted.sort();
    sorted
}

/// `entry` 只能是相对路径、不跳出目录（`vendor.lock` 的 `file` 用）。
fn is_safe_relative(file: &str) -> bool {
    if file.is_empty() {
        return false;
    }
    let path = Path::new(file);
    if path.is_absolute() {
        return false;
    }
    path.components()
        .all(|component| matches!(component, Component::Normal(_)))
}

/// `plugins/` 下有没有版本目录（`plugins/<name>/<version>/`）：给「无可检查项」判有没有东西可查。
fn store_has_versions(home: &Home) -> bool {
    let mut names = BTreeSet::new();
    let Ok(listing) = fs::read_dir(home.plugins_dir()) else {
        return false;
    };
    for entry in listing.flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        names.insert(entry.file_name().to_string_lossy().into_owned());
    }
    for name in names {
        if let Ok(versions) = fs::read_dir(home.plugins_dir().join(&name)) {
            if versions.flatten().any(|entry| entry.path().is_dir()) {
                return true;
            }
        }
    }
    false
}

/// 值的类型名（`vendor.lock` 的错误消息里用）。
fn value_kind(value: &ConfigValue) -> &'static str {
    match value {
        ConfigValue::Null => "null",
        ConfigValue::Bool(_) => "bool",
        ConfigValue::Int(_) => "integer",
        ConfigValue::Float(_) => "float",
        ConfigValue::Str(_) => "string",
        ConfigValue::Array(_) => "array",
        ConfigValue::Object(_) => "mapping",
    }
}
