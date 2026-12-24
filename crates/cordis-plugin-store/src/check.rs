//! 结构性检查（M5 方案 §8.6 的 D1–D4 / D7 / D8 / D10）：只读，只给 finding，不接 CLI。
//!
//! 数据层只做「文件与锁对不上」这一层的检查（编译 / api / 接口 / 能力归 M4 的加载前校验，
//! 索引 / vendor / 工具归后续卡）：
//!
//! | # | 检查 | 码 | 级别 |
//! | --- | --- | --- | --- |
//! | D1 / D7 | `cordis.lock` 能解析、版本支持、数组合法、`active` / `previous` 指向 `installed` 内 | `plugin.lock_broken` | 错误 |
//! | D2 | 每个 `installed` 版本都有 `plugins/<name>/<version>/` 目录，且清单与 `entry` 组件都在 | `plugin.store_missing` | 错误 |
//! | D3 | `sha256(载荷) == lock.digest` | `plugin.digest_mismatch` | 错误 |
//! | D4 | `sha256(manifest.yaml) == lock.manifest_sha256` | `plugin.manifest_mismatch` | 错误 |
//! | D8 | `plugins.yaml` 能解析、同名不重复、`id` 不冲突；每行 `name` 是已装且有 active 的插件 | `plugin.entries_broken` / `plugin.entry_broken` | 错误 |
//! | D10 | `plugins/` 下有锁里没有的版本目录 | `plugin.store_orphan` | 警告 |
//!
//! **不改任何文件**（`doctor` 全程只读）：本函数只 `read` / `read_dir`，不建目录、不写文件。
//!
//! D2 的判据（版本目录 / 清单 / `entry` 组件在不在）有**唯一实现**：[`locate_version`] +
//! [`VersionFiles::component`]；本模块的 `check_structure` 与宿主解析期的 `StoreResolver` 都调它。
//!
//! ## 输出顺序（T6 的 `doctor` 把它当输出顺序约定）
//!
//! 与 [`check_structure`] 的 push 序一致，**按这条走**：
//!
//! 1. 锁级 finding（D1 / D7 的 `plugin.lock_broken`，最多一条）；
//! 2. 逐插件（按 `name` 升序）× 逐已装版本（按 semver 升序）的版本级 finding：每个版本内按
//!    目录缺 → 清单缺 → D4 清单摘要 → `entry` 越界 / 组件缺 → D3 载荷摘要 的顺序（同一条能 continue
//!    就落一条、不重复报）；`plugin.digest_mismatch` 两种来源见下；
//! 3. 条目级 finding（D8：`entries_broken` / `entry_broken`，按 `plugins.yaml` 行序）；
//! 4. 孤立目录 finding（D10 `store_orphan`，按插件名 / 版本字典序）。
//!
//! ## D3 的两种来源（固定前缀，按码分桶时靠它区分）
//!
//! `plugin.digest_mismatch` 有两个来源，`message` 用固定前缀区分（不另造码，见 API-57）：
//!
//! - [`DIGEST_MISMATCH_PREFIX`]（`payload digest mismatch:`）：组件合法、实算的载荷摘要与锁里的
//!   `digest` 真不符；
//! - [`COMPONENT_INVALID_PREFIX`]（`component invalid:`）：组件字节不合法 / 多段 / 读不出载荷摘要
//!   （`Package::open` 失败），按「`sha256(载荷) == lock.digest` 不成立」落同一个码。

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::PathBuf;

use cordis_loader::entry::EntryOptions;
use cordis_loader::value::ConfigValue;
use cordis_loader::yaml::parse_entry_yaml;

use crate::entries::Entries;
use crate::error::{
    DIGEST_MISMATCH, ENTRIES_BROKEN, ENTRY_BROKEN, LOCK_BROKEN, MANIFEST_MISMATCH, STORE_MISSING,
    STORE_ORPHAN,
};
use crate::home::Home;
use crate::lock::{version_key, Lock};
use crate::package::{sha256_digest, Package};

/// `cordis.lock` 里的清单文件名（§5.2 / M4 §5.7 同口径）。
const MANIFEST_FILE: &str = "manifest.yaml";

/// D3 的固定来源前缀（一）：组件合法、实算载荷摘要与锁里的 `digest` 真不符。
///
/// `plugin.digest_mismatch` 的 `message` 固定以它开头（插件名 / 版本前缀之后紧接），T6 按码分桶时
/// 靠它区分「摘要真不符」与「组件不合法」（[`COMPONENT_INVALID_PREFIX`]）。
pub const DIGEST_MISMATCH_PREFIX: &str = "payload digest mismatch:";

/// D3 的固定来源前缀（二）：组件字节不合法 / 多段 / 算不出载荷摘要（`Package::open` 失败）。
///
/// 与 [`DIGEST_MISMATCH_PREFIX`] 共用 `plugin.digest_mismatch` 码（不另造码，API-57 的取舍）。
pub const COMPONENT_INVALID_PREFIX: &str = "component invalid:";

/// finding 的级别（与 `doctor --json` 的 `severity` 同口径）。
///
/// **排序口径：最重的是 `Error`** —— 手写 [`Ord`] 让 `Error > Warning > Info`（不是枚举声明序），
/// 所以 `findings.iter().map(|f| f.severity).max()` 拿到的就是最重的级别：
/// `== Some(Severity::Error)` 即「有错误级 finding（`doctor` 退出码 8）」，`Warning` 次之，
/// `Info` 最轻。别用派生序（派生会让 `Error` 变成最小）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// 错误：`doctor` 退出码 8（最重）。
    Error,
    /// 警告：只报，不影响退出码。
    Warning,
    /// 信息项（本卡不产出；留给后续卡；最轻）。
    Info,
}

impl Severity {
    /// 机读字符串（`error` / `warning` / `info`）。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Info => "info",
        }
    }

    /// 严重度权重（越大越重：`Error` = 2 > `Warning` = 1 > `Info` = 0）。
    ///
    /// [`Ord`] 就是按这个权重比的；要「最重」直接 `max()`，要判有没有错误看 `== Error`。
    pub fn weight(self) -> u8 {
        match self {
            Self::Error => 2,
            Self::Warning => 1,
            Self::Info => 0,
        }
    }
}

impl Ord for Severity {
    fn cmp(&self, other: &Self) -> Ordering {
        self.weight().cmp(&other.weight())
    }
}

impl PartialOrd for Severity {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// 一条结构检查 finding（§7.2 的 `doctor --json` 字段：`severity` / `code` / `plugin` / `version` / `path` / `message`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// 级别。
    pub severity: Severity,
    /// 稳定错误码（`plugin.*`）。
    pub code: &'static str,
    /// 涉及的插件名（锁级 / 条目级 / 版本级 finding 有；没有就是 `None`）。
    pub plugin: Option<String>,
    /// 涉及的版本（版本级 finding 有）。
    pub version: Option<String>,
    /// 相关路径（文件 / 目录）。
    pub path: Option<String>,
    /// 给人读的原因（必含期望值 / 实际值或缺失项）。
    pub message: String,
}

impl Finding {
    /// 造一条错误级 finding。
    fn error(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Error,
            code,
            plugin: None,
            version: None,
            path: None,
            message: message.into(),
        }
    }

    /// 填上插件与版本。
    fn with_plugin(mut self, plugin: &str, version: Option<&str>) -> Self {
        self.plugin = Some(plugin.to_owned());
        self.version = version.map(str::to_owned);
        self
    }

    /// 填上路径。
    fn with_path(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }
}

/// 一个已装版本目录里读到的「目录 + 清单」（D2 判据的前半：版本目录与 `manifest.yaml` 都在）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionFiles {
    /// `<home>/plugins/<name>/<version>/`。
    pub dir: PathBuf,
    /// `<dir>/manifest.yaml`。
    pub manifest_path: PathBuf,
    /// 落盘清单的字节（原样）。
    pub manifest_bytes: Vec<u8>,
}

/// D2 的缺件类别（「目录 / 清单 / `entry` 组件在不在」的哪一种不成立；消息由调用方按各自口径渲染）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionDefect {
    /// 版本目录缺。
    MissingDirectory {
        /// 期望的版本目录。
        dir: PathBuf,
    },
    /// 清单文件缺（`NotFound`）。
    MissingManifest {
        /// 期望的清单路径。
        path: PathBuf,
    },
    /// 清单读不了（权限 / 不是文件…）。
    UnreadableManifest {
        /// 清单路径。
        path: PathBuf,
        /// io 原因。
        reason: String,
    },
    /// 清单的 `entry` 跳出版本目录。
    EscapingEntry {
        /// 清单 `entry` 原文。
        entry: String,
        /// 清单路径。
        manifest_path: PathBuf,
    },
    /// 清单 `entry:` 组件缺 / 读不了。
    ComponentUnreadable {
        /// 清单 `entry` 原文。
        entry: String,
        /// 期望的组件路径。
        path: PathBuf,
        /// io 原因。
        reason: String,
    },
}

/// 一个已装版本目录里读到的 `entry` 组件（D2 判据的后半）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionComponent {
    /// 清单里的 `entry` 原文。
    pub entry: String,
    /// `<dir>/<entry>`。
    pub path: PathBuf,
    /// 组件字节（原样）。
    pub bytes: Vec<u8>,
}

/// D2 的前半（「版本目录 + 清单都在」）的**唯一实现**：`check_structure`（`doctor` 的 D2）与宿主解析期的
/// `StoreResolver` 都调它，不各写一份。
///
/// 只读；缺什么回 [`VersionDefect`]，消息由调用方按各自口径渲染（两处措辞不同、判据同源）。
pub fn locate_version(
    home: &Home,
    name: &str,
    version: &str,
) -> Result<VersionFiles, VersionDefect> {
    let dir = home.version_dir(name, version);
    if !dir.is_dir() {
        return Err(VersionDefect::MissingDirectory { dir });
    }
    let manifest_path = dir.join(MANIFEST_FILE);
    let manifest_bytes = match std::fs::read(&manifest_path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(VersionDefect::MissingManifest {
                path: manifest_path,
            });
        }
        Err(error) => {
            return Err(VersionDefect::UnreadableManifest {
                path: manifest_path,
                reason: error.to_string(),
            });
        }
    };
    Ok(VersionFiles {
        dir,
        manifest_path,
        manifest_bytes,
    })
}

impl VersionFiles {
    /// D2 的后半（「清单 `entry:` 的组件在」）的**唯一实现**。
    ///
    /// - `Ok(Some(component))`：组件在（字节也读出来了）；
    /// - `Ok(None)`：清单里读不出 `entry`（YAML 解析不了 / 没有字符串 `entry`）——这一条归清单校验那一层
    ///   （D5 / `wasm.manifest`），D2 不报；
    /// - `Err(VersionDefect::EscapingEntry)`：`entry` 越界；
    /// - `Err(VersionDefect::ComponentUnreadable)`：组件缺 / 读不了。
    pub fn component(&self) -> Result<Option<VersionComponent>, VersionDefect> {
        let manifest_label = self.manifest_path.display().to_string();
        let Some(entry) = manifest_entry(&manifest_label, &self.manifest_bytes) else {
            return Ok(None);
        };
        if !is_safe_entry(&entry) {
            return Err(VersionDefect::EscapingEntry {
                entry,
                manifest_path: self.manifest_path.clone(),
            });
        }
        let path = self.dir.join(&entry);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                return Err(VersionDefect::ComponentUnreadable {
                    entry,
                    path,
                    reason: error.to_string(),
                });
            }
        };
        Ok(Some(VersionComponent { entry, path, bytes }))
    }
}

/// 把 [`VersionDefect`] 渲染成 D2 的 `plugin.store_missing` finding（`check_structure` 的口径）。
fn store_missing_finding(name: &str, version: &str, defect: &VersionDefect) -> Finding {
    let (message, path) = match defect {
        VersionDefect::MissingDirectory { dir } => (
            format!("plugin `{name}` version `{version}`: version directory is missing"),
            dir.display().to_string(),
        ),
        VersionDefect::MissingManifest { path } => (
            format!(
                "plugin `{name}` version `{version}`: {MANIFEST_FILE} is missing or unreadable (file not found)"
            ),
            path.display().to_string(),
        ),
        VersionDefect::UnreadableManifest { path, reason } => (
            format!(
                "plugin `{name}` version `{version}`: {MANIFEST_FILE} is missing or unreadable ({reason})"
            ),
            path.display().to_string(),
        ),
        VersionDefect::EscapingEntry {
            entry,
            manifest_path,
        } => (
            format!(
                "plugin `{name}` version `{version}`: manifest `entry` `{entry}` escapes the version directory"
            ),
            manifest_path.display().to_string(),
        ),
        VersionDefect::ComponentUnreadable {
            entry,
            path,
            reason,
        } => (
            format!(
                "plugin `{name}` version `{version}`: entry component `{entry}` is missing or unreadable ({reason})"
            ),
            path.display().to_string(),
        ),
    };
    Finding::error(STORE_MISSING, message)
        .with_plugin(name, Some(version))
        .with_path(path)
}

/// 做一遍结构性检查（D1–D4 / D7 / D8 / D10），返回 finding 列表。
///
/// **顺序稳定**（模块文档的「输出顺序」那四条：锁级 → 逐插件（`name` 升序）× 逐版本（semver 升序，
/// 与锁写回同一条 `version_key`）的版本级 finding → 条目级 → 孤立目录），T6 的 `doctor` 拿它当输出顺序。
///
/// **只读**：不改任何文件、不建目录。没有 finding = 这一层对得上。
pub fn check_structure(home: &Home) -> Vec<Finding> {
    let mut findings: Vec<Finding> = Vec::new();
    let lock_path = home.lock_file();
    let lock_label = lock_path.display().to_string();
    let entries_path = home.plugins_yaml();
    let entries_label = entries_path.display().to_string();

    // D1 + D7：锁能解析、版本支持、指针不悬空（validate 在 parse 里跑过）。
    let lock = match Lock::load(&lock_path) {
        Ok(lock) => Some(lock),
        Err(error) => {
            findings
                .push(Finding::error(LOCK_BROKEN, error.message()).with_path(lock_label.as_str()));
            None
        }
    };

    // D2 / D3 / D4：每个已装版本核对目录、清单、组件与两个摘要。
    if let Some(lock) = &lock {
        let mut plugins: Vec<&crate::lock::LockedPlugin> = lock.plugins.iter().collect();
        plugins.sort_by(|left, right| left.name.cmp(&right.name));
        for plugin in plugins {
            let mut installed: Vec<&crate::lock::InstalledVersion> =
                plugin.installed.iter().collect();
            // 版本排序与锁写回同一条规则（semver 序，`lock::version_key`）：字典序会把 0.10.0 排在 0.9.0 前。
            installed.sort_by(|left, right| {
                version_key(&left.version).cmp(&version_key(&right.version))
            });
            for item in installed {
                let name = plugin.name.as_str();
                let version = item.version.as_str();
                // D2：目录 / 清单 / `entry` 组件在不在（判据的唯一实现是 store 的 `locate_version` +
                // `VersionFiles::component`；宿主解析期的 `StoreResolver` 调同一份）。
                let files = match locate_version(home, name, version) {
                    Ok(files) => files,
                    Err(defect) => {
                        findings.push(store_missing_finding(name, version, &defect));
                        continue;
                    }
                };

                // D4：落盘清单的 sha256 == 锁里的 manifest_sha256。
                let actual_manifest_digest = sha256_digest(&files.manifest_bytes);
                if actual_manifest_digest != item.manifest_sha256 {
                    findings.push(
                        Finding::error(
                            MANIFEST_MISMATCH,
                            format!(
                                "plugin `{name}` version `{version}`: {MANIFEST_FILE} digest mismatch: expected {}, got {}",
                                item.manifest_sha256, actual_manifest_digest
                            ),
                        )
                        .with_plugin(name, Some(version))
                        .with_path(files.manifest_path.display().to_string()),
                    );
                }

                // D2 的后半（`entry` 越界 / 组件缺；清单读不出 `entry` 时归清单校验那一层，这里跳过）。
                let component = match files.component() {
                    Ok(Some(component)) => component,
                    Ok(None) => continue,
                    Err(defect) => {
                        findings.push(store_missing_finding(name, version, &defect));
                        continue;
                    }
                };
                let component_label = component.path.display().to_string();

                // D3：sha256(载荷) == lock.digest。
                match Package::open(component.bytes, &component_label) {
                    Ok(package) => {
                        if package.digest() != item.digest {
                            findings.push(
                                Finding::error(
                                    DIGEST_MISMATCH,
                                    format!(
                                        "plugin `{name}` version `{version}`: {DIGEST_MISMATCH_PREFIX} expected {}, got {}",
                                        item.digest,
                                        package.digest()
                                    ),
                                )
                                .with_plugin(name, Some(version))
                                .with_path(component_label),
                            );
                        }
                    }
                    Err(error) => {
                        findings.push(
                            Finding::error(
                                DIGEST_MISMATCH,
                                format!(
                                    "plugin `{name}` version `{version}`: {COMPONENT_INVALID_PREFIX} payload digest cannot be computed: {}; expected {}",
                                    error.message(),
                                    item.digest
                                ),
                            )
                            .with_plugin(name, Some(version))
                            .with_path(component_label),
                        );
                    }
                }
            }
        }
    }

    // D8：托管 entry 树（能解析、同名不重复、id 不冲突、引用已装且有 active 的插件）。
    match Entries::load(&entries_path) {
        Ok(entries) => check_entries(&entries, &entries_label, lock.as_ref(), &mut findings),
        Err(error) => {
            findings.push(
                Finding::error(ENTRIES_BROKEN, error.message()).with_path(entries_label.as_str()),
            );
        }
    }

    // D10：plugins/ 下有锁里没有的版本目录（警告级）。
    if let Some(lock) = &lock {
        check_orphans(home, lock, &mut findings);
    }

    findings
}

/// D8：条目文件里的重复与悬空引用。
fn check_entries(
    entries: &Entries,
    entries_path: &str,
    lock: Option<&Lock>,
    findings: &mut Vec<Finding>,
) {
    let mut seen_names: BTreeMap<String, usize> = BTreeMap::new();
    let mut seen_ids: BTreeMap<String, usize> = BTreeMap::new();
    for (index, row) in entries.rows().iter().enumerate() {
        let options = EntryOptions::from_value(row.clone());
        let name = options.name().unwrap_or_default().to_owned();
        let id = options
            .id()
            .map(str::to_owned)
            .unwrap_or_else(|| name.clone());

        if let Some(first) = seen_names.insert(name.clone(), index) {
            findings.push(
                Finding::error(
                    ENTRIES_BROKEN,
                    format!(
                        "entry[{index}]: duplicate managed entry for plugin `{name}` (first at entry[{first}])"
                    ),
                )
                .with_plugin(&name, None)
                .with_path(entries_path),
            );
        }
        if let Some(first) = seen_ids.insert(id.clone(), index) {
            if first != index {
                findings.push(
                    Finding::error(
                        ENTRIES_BROKEN,
                        format!(
                            "entry[{index}]: duplicate entry id `{id}` (first at entry[{first}])"
                        ),
                    )
                    .with_plugin(&name, None)
                    .with_path(entries_path),
                );
            }
        }

        // 引用检查（锁能解析时才有意义）：entry 行必须指向已装且有 active 的插件。
        if let Some(lock) = lock {
            match lock.plugin(&name) {
                None => {
                    findings.push(
                        Finding::error(
                            ENTRY_BROKEN,
                            format!(
                                "entry[{index}] (id `{id}`): plugin `{name}` is not installed (no entry in cordis.lock)"
                            ),
                        )
                        .with_plugin(&name, None)
                        .with_path(entries_path),
                    );
                }
                Some(plugin) if plugin.active.is_none() => {
                    findings.push(
                        Finding::error(
                            ENTRY_BROKEN,
                            format!(
                                "entry[{index}] (id `{id}`): plugin `{name}` has no active version (enable it after a successful probe)"
                            ),
                        )
                        .with_plugin(&name, None)
                        .with_path(entries_path),
                    );
                }
                Some(_) => {}
            }
        }
    }
}

/// D10：`plugins/` 下有锁里没有的版本目录（警告级；只报不改）。
fn check_orphans(home: &Home, lock: &Lock, findings: &mut Vec<Finding>) {
    let plugins_dir = home.plugins_dir();
    let Ok(names) = std::fs::read_dir(&plugins_dir) else {
        return;
    };
    let mut plugin_dirs: Vec<(String, std::path::PathBuf)> = Vec::new();
    for entry in names.flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        plugin_dirs.push((name, entry.path()));
    }
    plugin_dirs.sort_by(|left, right| left.0.cmp(&right.0));
    for (name, plugin_dir) in plugin_dirs {
        let Ok(versions) = std::fs::read_dir(&plugin_dir) else {
            continue;
        };
        let mut version_dirs: Vec<(String, std::path::PathBuf)> = Vec::new();
        for entry in versions.flatten() {
            if !entry.path().is_dir() {
                continue;
            }
            let version = entry.file_name().to_string_lossy().into_owned();
            version_dirs.push((version, entry.path()));
        }
        version_dirs.sort_by(|left, right| left.0.cmp(&right.0));
        for (version, path) in version_dirs {
            let recorded = lock
                .plugin(&name)
                .map(|plugin| plugin.has_installed(&version))
                .unwrap_or(false);
            if recorded {
                continue;
            }
            let mut finding = Finding::error(
                STORE_ORPHAN,
                format!(
                    "plugin `{name}` version `{version}`: version directory is not recorded in cordis.lock"
                ),
            )
            .with_plugin(&name, Some(&version))
            .with_path(path.display().to_string());
            finding.severity = Severity::Warning;
            findings.push(finding);
        }
    }
}

/// 从清单源文里轻量读 `entry` 字段（组件路径）。
///
/// 只读字段、不校验清单（字段 / 未知键 / api 的校验是 M4 的 `Manifest::parse`，D5 归 T6 的 `doctor`）。
/// 清单解析不了 / 没有字符串 `entry` 时返回 `None`（这一版的检查跳过组件那一条；D4 的摘要已经报过）。
fn manifest_entry(path: &str, bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    let document = parse_entry_yaml(path, text).ok()??;
    let ConfigValue::Object(object) = document.value() else {
        return None;
    };
    match object.get("entry") {
        Some(ConfigValue::Str(entry)) => Some(entry.to_string()),
        _ => None,
    }
}

/// `entry` 只能是版本目录内的相对路径（不绝对、不跳出目录）。
fn is_safe_entry(entry: &str) -> bool {
    use std::path::{Component, Path};
    if entry.is_empty() {
        return false;
    }
    let path = Path::new(entry);
    if path.is_absolute() {
        return false;
    }
    path.components()
        .all(|component| matches!(component, Component::Normal(_) | Component::CurDir))
}
