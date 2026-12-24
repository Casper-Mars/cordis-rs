//! `cordis.lock`：安装记录（M5 方案 §6.1 / D-M5-07 / D-M5-08 / D-M5-13）。
//!
//! 数据模型（`lock_version: 1`）：
//!
//! - `plugins[]`：`name` / `active` / `previous` / `installed[]` / `last_failure`；
//! - `installed[]`：`version` / `source`（`kind` + `ref` | `path` | `vendor`）/ `digest` /
//!   `manifest_sha256` / `api` / `capabilities` / `installed_at`；
//! - `last_failure`：`version` / `code` / `message` / `at`。
//!
//! 校验规则（`plugin.lock_broken`）：`lock_version` 非 1；未知顶层键（锁是机器文件，不向前兼容；
//! 嵌套层的未知键同样拒）；`active` / `previous` 必须是 `installed` 里的版本（D7 指针悬空）；
//! 插件名重复、同插件内版本重复、版本不是 semver、摘要不是 `sha256:<64 小写 hex>`、`source` 的
//! `kind` 与定位键对不上。空文件 / 缺文件 = 合法空表。
//!
//! 写回：整文件重写（[crate::write_atomic]：临时文件 + fsync + rename）；键序固定（按 §6.1 的表）；
//! 数组按 `name` / `version` 升序（版本按 semver 序）。

use std::collections::BTreeSet;
use std::path::Path;

use cordis_loader::emit::{stringify, AliasPolicy, StringifyOptions};
use cordis_loader::value::{ConfigObject, ConfigValue};
use cordis_loader::yaml::parse_entry_yaml;
use semver::Version;

use crate::error::{StoreError, LOCK_BROKEN};
use crate::storage::write_atomic;

/// 支持的锁格式版本（§6.1：别的值 → `plugin.lock_broken`）。
pub const LOCK_VERSION: i64 = 1;

/// 摘要的格式前缀（`sha256:` + 64 位小写 hex）。
pub const DIGEST_PREFIX: &str = "sha256:";

/// `cordis.lock` 的整份内容（`lock_version` 恒为 1，写回时总是写它）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Lock {
    /// 已登记的插件，按 `name` 唯一。
    pub plugins: Vec<LockedPlugin>,
}

/// 一个插件的安装记录（§6.1）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedPlugin {
    /// 插件名（满足清单名规则 `[A-Za-z0-9._-]`、1..=64 字符、唯一）。
    pub name: String,
    /// 当前指针；`None` = 已装但未激活。必须是 `installed[].version` 之一。
    pub active: Option<String>,
    /// 上一次的 `active`（`--rollback` 用，可选）；同样必须在 `installed` 内。
    pub previous: Option<String>,
    /// 已落盘的版本（`version` 唯一，按 version 升序写回）。
    pub installed: Vec<InstalledVersion>,
    /// 最近一次失败的激活尝试（可选）：`version` / `code` / `message` / `at`。
    pub last_failure: Option<LastFailure>,
}

impl LockedPlugin {
    /// 造一条只有名字的空记录。
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            active: None,
            previous: None,
            installed: Vec::new(),
            last_failure: None,
        }
    }

    /// 某个版本是否已装。
    pub fn has_installed(&self, version: &str) -> bool {
        self.installed
            .iter()
            .any(|installed| installed.version == version)
    }

    /// 取某个已装版本（没有返回 `None`）。
    pub fn installed_version(&self, version: &str) -> Option<&InstalledVersion> {
        self.installed
            .iter()
            .find(|installed| installed.version == version)
    }

    /// 取当前 active 的那条安装记录（没有 active 或指针悬空返回 `None`）。
    pub fn active_version(&self) -> Option<&InstalledVersion> {
        let active = self.active.as_deref()?;
        self.installed_version(active)
    }
}

/// 一个已落盘版本的记录（§6.1）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledVersion {
    /// semver 字符串（同插件内唯一）。
    pub version: String,
    /// 来源（`kind` + 对应的定位键）。
    pub source: Source,
    /// **载荷**摘要（去掉 `cordis.manifest` 段后其余字节的 sha256，§5.3）：`sha256:<64 hex>`。
    pub digest: String,
    /// 落盘那份 `manifest.yaml` 的 sha256。
    pub manifest_sha256: String,
    /// 清单 `api` 原文（记账 + `list` 展示）。
    pub api: String,
    /// 清单 `capabilities` 原值（记账 + `list` 展示）。
    pub capabilities: Vec<String>,
    /// 安装时间（RFC 3339 UTC，由写锁的调用方给）。
    pub installed_at: String,
}

/// 来源类（§6.1 的闭集）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    /// `registry`：OCI ref。
    Registry,
    /// `local`：本地单文件或目录的路径。
    Local,
    /// `vendor`：相对 home 的 vendored 单文件路径。
    Vendor,
}

impl SourceKind {
    /// 锁里写的字符串（`registry` / `local` / `vendor`）。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Registry => "registry",
            Self::Local => "local",
            Self::Vendor => "vendor",
        }
    }

    /// 从字符串读（闭集之外返回 `None`）。
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "registry" => Some(Self::Registry),
            "local" => Some(Self::Local),
            "vendor" => Some(Self::Vendor),
            _ => None,
        }
    }
}

/// 来源（§6.1）：`kind` 决定 `ref` / `path` / `vendor` 三键里哪一个有值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// 来源类。
    pub kind: SourceKind,
    /// `registry` 的 OCI ref（锁里的键是 `ref`）。
    pub reference: Option<String>,
    /// `local` 的路径。
    pub path: Option<String>,
    /// `vendor` 的单文件（相对 home 的路径）。
    pub vendor: Option<String>,
}

impl Source {
    /// `registry` 来源。
    pub fn registry(reference: impl Into<String>) -> Self {
        Self {
            kind: SourceKind::Registry,
            reference: Some(reference.into()),
            path: None,
            vendor: None,
        }
    }

    /// `local` 来源。
    pub fn local(path: impl Into<String>) -> Self {
        Self {
            kind: SourceKind::Local,
            reference: None,
            path: Some(path.into()),
            vendor: None,
        }
    }

    /// `vendor` 来源。
    pub fn vendor(vendor: impl Into<String>) -> Self {
        Self {
            kind: SourceKind::Vendor,
            reference: None,
            path: None,
            vendor: Some(vendor.into()),
        }
    }

    /// 来源定位（按 kind 取对应的那个键；`list` / `doctor` 展示用）。
    pub fn locate(&self) -> Option<&str> {
        match self.kind {
            SourceKind::Registry => self.reference.as_deref(),
            SourceKind::Local => self.path.as_deref(),
            SourceKind::Vendor => self.vendor.as_deref(),
        }
    }
}

/// 最近一次失败的激活尝试（§6.1）：`version` / `code` / `message` / `at`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastFailure {
    /// 探针失败的那个版本。
    pub version: String,
    /// `wasm.*` 之类的根因码（原样记）。
    pub code: String,
    /// 原因原文。
    pub message: String,
    /// 失败时间（RFC 3339 UTC，由调用方给）。
    pub at: String,
}

impl Lock {
    /// 空表（等价于缺文件 / 空文件）。
    pub fn empty() -> Self {
        Self {
            plugins: Vec::new(),
        }
    }

    /// 按名字取一条插件记录。
    pub fn plugin(&self, name: &str) -> Option<&LockedPlugin> {
        self.plugins.iter().find(|plugin| plugin.name == name)
    }

    /// 按名字取一条插件记录（可改）。
    pub fn plugin_mut(&mut self, name: &str) -> Option<&mut LockedPlugin> {
        self.plugins.iter_mut().find(|plugin| plugin.name == name)
    }

    /// 解析一份 `cordis.lock` 源文；`path` 只进错误消息（不读文件）。
    ///
    /// 空文件 / 只有注释 / 裸 `---` = 合法空表；任何格式或指针问题都是 `plugin.lock_broken`。
    pub fn parse(source: &str, path: &str) -> Result<Self, StoreError> {
        let document = match parse_entry_yaml(path, source) {
            Ok(Some(document)) => document,
            Ok(None) => return Ok(Self::empty()),
            Err(error) => {
                return Err(lock_error(
                    path,
                    format!(
                        "invalid yaml: {} (at {})",
                        error.message(),
                        error.location()
                    ),
                ));
            }
        };
        let ConfigValue::Object(object) = document.value() else {
            return Err(lock_error(
                path,
                format!(
                    "cordis.lock must be a mapping, got {}",
                    value_kind(document.value())
                ),
            ));
        };
        // 1) 未知顶层键先拒（锁是机器文件，不向前兼容）。
        for (key, _) in object.iter() {
            if !matches!(key, "lock_version" | "plugins") {
                return Err(lock_error(
                    path,
                    format!(
                        "unknown top-level key `{key}` (cordis.lock accepts: lock_version, plugins)"
                    ),
                ));
            }
        }
        match object.get("lock_version") {
            None => {
                return Err(lock_error(
                    path,
                    format!(
                        "missing required field `lock_version` (expected integer {LOCK_VERSION})"
                    ),
                ));
            }
            Some(ConfigValue::Int(version)) if *version == LOCK_VERSION => {}
            Some(ConfigValue::Int(version)) => {
                return Err(lock_error(
                    path,
                    format!(
                        "field `lock_version`: unsupported lock version {version} (this build supports {LOCK_VERSION})"
                    ),
                ));
            }
            Some(other) => {
                return Err(lock_error(
                    path,
                    format!(
                        "field `lock_version`: expected integer {LOCK_VERSION}, got {}",
                        value_kind(other)
                    ),
                ));
            }
        }
        let plugins = match object.get("plugins") {
            None | Some(ConfigValue::Null) => Vec::new(),
            Some(ConfigValue::Array(items)) => {
                let mut plugins = Vec::with_capacity(items.len());
                for (index, item) in items.iter().enumerate() {
                    plugins.push(parse_plugin(item, path, index)?);
                }
                plugins
            }
            Some(other) => {
                return Err(lock_error(
                    path,
                    format!(
                        "field `plugins`: expected an array, got {}",
                        value_kind(other)
                    ),
                ));
            }
        };
        let lock = Self { plugins };
        lock.validate_named(path)?;
        Ok(lock)
    }

    /// 从文件读锁：缺文件 / 空文件 = 合法空表（§6.1）；读不了 / 解析不了 → `plugin.lock_broken`。
    pub fn load(path: &Path) -> Result<Self, StoreError> {
        let label = path.display().to_string();
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text, &label),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::empty()),
            Err(error) => Err(lock_error(
                &label,
                format!("cannot read cordis.lock: {error}"),
            )),
        }
    }

    /// 校验这份锁（错误消息里的文件名写 `cordis.lock`）。
    ///
    /// 规则见模块文档：名字 / 版本唯一且合法、版本是 semver、摘要形状、`source` 与 kind 自洽、
    /// `active` / `previous` 指向 `installed` 内。
    pub fn validate(&self) -> Result<(), StoreError> {
        self.validate_named("cordis.lock")
    }

    /// 校验并在消息里带给定的文件名。
    fn validate_named(&self, path: &str) -> Result<(), StoreError> {
        let mut names = BTreeSet::new();
        for plugin in &self.plugins {
            validate_plugin_name(path, &plugin.name)?;
            if !names.insert(plugin.name.as_str()) {
                return Err(lock_error(
                    path,
                    format!("duplicate plugin `{}`", plugin.name),
                ));
            }
            let mut versions = BTreeSet::new();
            for installed in &plugin.installed {
                if Version::parse(&installed.version).is_err() {
                    return Err(lock_error(
                        path,
                        format!(
                            "plugin `{}`: installed version `{}` is not a semver version",
                            plugin.name, installed.version
                        ),
                    ));
                }
                if !versions.insert(installed.version.as_str()) {
                    return Err(lock_error(
                        path,
                        format!(
                            "plugin `{}`: duplicate installed version `{}`",
                            plugin.name, installed.version
                        ),
                    ));
                }
                validate_digest(path, &plugin.name, "digest", &installed.digest)?;
                validate_digest(
                    path,
                    &plugin.name,
                    "manifest_sha256",
                    &installed.manifest_sha256,
                )?;
                validate_source(path, &plugin.name, &installed.source)?;
            }
            if let Some(active) = &plugin.active {
                if !versions.contains(active.as_str()) {
                    return Err(lock_error(
                        path,
                        format!(
                            "plugin `{}`: field `active` points at `{active}`, which is not in installed",
                            plugin.name
                        ),
                    ));
                }
            }
            if let Some(previous) = &plugin.previous {
                if !versions.contains(previous.as_str()) {
                    return Err(lock_error(
                        path,
                        format!(
                            "plugin `{}`: field `previous` points at `{previous}`, which is not in installed",
                            plugin.name
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    /// 序列化整份锁（键序按 §6.1 的表；`plugins` 按 `name` 升序；`installed` 按 version 升序）。
    ///
    /// 写之前先 [`Lock::validate`]（不把指针悬空 / 重复版本写进文件）。
    pub fn to_yaml(&self) -> Result<String, StoreError> {
        self.validate()?;
        let mut plugins: Vec<&LockedPlugin> = self.plugins.iter().collect();
        plugins.sort_by(|left, right| left.name.cmp(&right.name));

        let mut root = ConfigObject::new();
        root.insert("lock_version", ConfigValue::Int(LOCK_VERSION));
        let mut plugin_rows = Vec::with_capacity(plugins.len());
        for plugin in plugins {
            let mut row = ConfigObject::new();
            row.insert("name", ConfigValue::str(plugin.name.as_str()));
            if let Some(active) = &plugin.active {
                row.insert("active", ConfigValue::str(active.as_str()));
            }
            if let Some(previous) = &plugin.previous {
                row.insert("previous", ConfigValue::str(previous.as_str()));
            }
            let mut installed: Vec<&InstalledVersion> = plugin.installed.iter().collect();
            installed.sort_by(|left, right| {
                version_key(&left.version).cmp(&version_key(&right.version))
            });
            let installed_rows = installed
                .into_iter()
                .map(installed_to_value)
                .collect::<Vec<_>>();
            row.insert("installed", ConfigValue::array(installed_rows));
            if let Some(failure) = &plugin.last_failure {
                let mut failure_row = ConfigObject::new();
                failure_row.insert("version", ConfigValue::str(failure.version.as_str()));
                failure_row.insert("code", ConfigValue::str(failure.code.as_str()));
                failure_row.insert("message", ConfigValue::str(failure.message.as_str()));
                failure_row.insert("at", ConfigValue::str(failure.at.as_str()));
                row.insert("last_failure", ConfigValue::object(failure_row));
            }
            plugin_rows.push(ConfigValue::object(row));
        }
        root.insert("plugins", ConfigValue::array(plugin_rows));

        Ok(stringify(
            &ConfigValue::object(root),
            &StringifyOptions::default(),
            AliasPolicy::Expand,
        ))
    }

    /// 整文件写回（原子写：临时文件 + fsync + rename；父目录缺就建）。
    pub fn write(&self, path: &Path) -> Result<(), StoreError> {
        let text = self.to_yaml()?;
        write_atomic(path, text.as_bytes())
    }
}

/// 一条 `installed[]` 记录的 YAML 形态（键序按 §6.1）。
fn installed_to_value(installed: &InstalledVersion) -> ConfigValue {
    let mut row = ConfigObject::new();
    row.insert("version", ConfigValue::str(installed.version.as_str()));

    let mut source = ConfigObject::new();
    source.insert("kind", ConfigValue::str(installed.source.kind.as_str()));
    match installed.source.kind {
        SourceKind::Registry => {
            if let Some(reference) = &installed.source.reference {
                source.insert("ref", ConfigValue::str(reference.as_str()));
            }
        }
        SourceKind::Local => {
            if let Some(path) = &installed.source.path {
                source.insert("path", ConfigValue::str(path.as_str()));
            }
        }
        SourceKind::Vendor => {
            if let Some(vendor) = &installed.source.vendor {
                source.insert("vendor", ConfigValue::str(vendor.as_str()));
            }
        }
    }
    row.insert("source", ConfigValue::object(source));
    row.insert("digest", ConfigValue::str(installed.digest.as_str()));
    row.insert(
        "manifest_sha256",
        ConfigValue::str(installed.manifest_sha256.as_str()),
    );
    row.insert("api", ConfigValue::str(installed.api.as_str()));
    row.insert(
        "capabilities",
        ConfigValue::array(
            installed
                .capabilities
                .iter()
                .map(|word| ConfigValue::str(word.as_str()))
                .collect(),
        ),
    );
    row.insert(
        "installed_at",
        ConfigValue::str(installed.installed_at.as_str()),
    );
    ConfigValue::object(row)
}

/// 解析一条 `plugins[]` 记录。
fn parse_plugin(value: &ConfigValue, path: &str, index: usize) -> Result<LockedPlugin, StoreError> {
    let ConfigValue::Object(object) = value else {
        return Err(lock_error(
            path,
            format!(
                "plugins[{index}]: expected a mapping, got {}",
                value_kind(value)
            ),
        ));
    };
    for (key, _) in object.iter() {
        if !matches!(
            key,
            "name" | "active" | "previous" | "installed" | "last_failure"
        ) {
            return Err(lock_error(
                path,
                format!(
                    "plugins[{index}]: unknown key `{key}` (accepts: name, active, previous, installed, last_failure)"
                ),
            ));
        }
    }
    let name = required_str(object, path, &format!("plugins[{index}]"), "name")?;
    let active = optional_str(object, path, &format!("plugins[{index}]"), "active")?;
    let previous = optional_str(object, path, &format!("plugins[{index}]"), "previous")?;
    let installed = match object.get("installed") {
        None | Some(ConfigValue::Null) => Vec::new(),
        Some(ConfigValue::Array(items)) => {
            let mut installed = Vec::with_capacity(items.len());
            for (item_index, item) in items.iter().enumerate() {
                installed.push(parse_installed(
                    item,
                    path,
                    &format!("plugins[{index}].installed[{item_index}]"),
                )?);
            }
            installed
        }
        Some(other) => {
            return Err(lock_error(
                path,
                format!(
                    "plugins[{index}].installed: expected an array, got {}",
                    value_kind(other)
                ),
            ));
        }
    };
    let last_failure = match object.get("last_failure") {
        None | Some(ConfigValue::Null) => None,
        Some(ConfigValue::Object(failure)) => {
            let context = format!("plugins[{index}].last_failure");
            for (key, _) in failure.iter() {
                if !matches!(key, "version" | "code" | "message" | "at") {
                    return Err(lock_error(
                        path,
                        format!(
                            "{context}: unknown key `{key}` (accepts: version, code, message, at)"
                        ),
                    ));
                }
            }
            Some(LastFailure {
                version: required_str(failure, path, &context, "version")?,
                code: required_str(failure, path, &context, "code")?,
                message: required_str(failure, path, &context, "message")?,
                at: required_str(failure, path, &context, "at")?,
            })
        }
        Some(other) => {
            return Err(lock_error(
                path,
                format!(
                    "plugins[{index}].last_failure: expected a mapping, got {}",
                    value_kind(other)
                ),
            ));
        }
    };
    Ok(LockedPlugin {
        name,
        active,
        previous,
        installed,
        last_failure,
    })
}

/// 解析一条 `installed[]` 记录。
fn parse_installed(
    value: &ConfigValue,
    path: &str,
    context: &str,
) -> Result<InstalledVersion, StoreError> {
    let ConfigValue::Object(object) = value else {
        return Err(lock_error(
            path,
            format!("{context}: expected a mapping, got {}", value_kind(value)),
        ));
    };
    for (key, _) in object.iter() {
        if !matches!(
            key,
            "version"
                | "source"
                | "digest"
                | "manifest_sha256"
                | "api"
                | "capabilities"
                | "installed_at"
        ) {
            return Err(lock_error(
                path,
                format!(
                    "{context}: unknown key `{key}` (accepts: version, source, digest, manifest_sha256, api, capabilities, installed_at)"
                ),
            ));
        }
    }
    let version = required_str(object, path, context, "version")?;
    let source = parse_source(object.get("source"), path, &format!("{context}.source"))?;
    let digest = required_str(object, path, context, "digest")?;
    let manifest_sha256 = required_str(object, path, context, "manifest_sha256")?;
    let api = required_str(object, path, context, "api")?;
    let capabilities = match object.get("capabilities") {
        None | Some(ConfigValue::Null) => Vec::new(),
        Some(ConfigValue::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items.iter() {
                match item {
                    ConfigValue::Str(word) => out.push(word.to_string()),
                    other => {
                        return Err(lock_error(
                            path,
                            format!(
                                "{context}.capabilities: expected an array of strings, got element {}",
                                value_kind(other)
                            ),
                        ));
                    }
                }
            }
            out
        }
        Some(other) => {
            return Err(lock_error(
                path,
                format!(
                    "{context}.capabilities: expected an array of strings, got {}",
                    value_kind(other)
                ),
            ));
        }
    };
    let installed_at = required_str(object, path, context, "installed_at")?;
    Ok(InstalledVersion {
        version,
        source,
        digest,
        manifest_sha256,
        api,
        capabilities,
        installed_at,
    })
}

/// 解析 `source`：`kind` 是闭集，按 kind 恰好带 `ref` / `path` / `vendor` 三键之一。
fn parse_source(
    value: Option<&ConfigValue>,
    path: &str,
    context: &str,
) -> Result<Source, StoreError> {
    let Some(ConfigValue::Object(object)) = value else {
        return Err(lock_error(
            path,
            format!("{context}: expected a mapping with `kind`"),
        ));
    };
    for (key, _) in object.iter() {
        if !matches!(key, "kind" | "ref" | "path" | "vendor") {
            return Err(lock_error(
                path,
                format!("{context}: unknown key `{key}` (accepts: kind, ref, path, vendor)"),
            ));
        }
    }
    let kind_word = required_str(object, path, context, "kind")?;
    let Some(kind) = SourceKind::parse(&kind_word) else {
        return Err(lock_error(
            path,
            format!("{context}.kind: unknown source kind `{kind_word}` (expected registry, local or vendor)"),
        ));
    };
    let expected_key = match kind {
        SourceKind::Registry => "ref",
        SourceKind::Local => "path",
        SourceKind::Vendor => "vendor",
    };
    let locate = match object.get(expected_key) {
        Some(ConfigValue::Str(text)) => text.to_string(),
        Some(other) => {
            return Err(lock_error(
                path,
                format!(
                    "{context}.{expected_key}: expected a string, got {}",
                    value_kind(other)
                ),
            ));
        }
        None => {
            return Err(lock_error(
                path,
                format!(
                    "{context}: source kind `{}` requires `{expected_key}`",
                    kind.as_str()
                ),
            ));
        }
    };
    for key in ["ref", "path", "vendor"] {
        if key != expected_key && object.contains_key(key) {
            return Err(lock_error(
                path,
                format!(
                    "{context}: source kind `{}` does not accept `{key}`",
                    kind.as_str()
                ),
            ));
        }
    }
    Ok(match kind {
        SourceKind::Registry => Source::registry(locate),
        SourceKind::Local => Source::local(locate),
        SourceKind::Vendor => Source::vendor(locate),
    })
}

/// `source` 与 kind 自洽（写之前的校验）。
fn validate_source(path: &str, plugin: &str, source: &Source) -> Result<(), StoreError> {
    let (expected_key, present) = match source.kind {
        SourceKind::Registry => (
            "ref",
            (
                source.reference.is_some(),
                source.path.is_some() || source.vendor.is_some(),
            ),
        ),
        SourceKind::Local => (
            "path",
            (
                source.path.is_some(),
                source.reference.is_some() || source.vendor.is_some(),
            ),
        ),
        SourceKind::Vendor => (
            "vendor",
            (
                source.vendor.is_some(),
                source.reference.is_some() || source.path.is_some(),
            ),
        ),
    };
    if !present.0 {
        return Err(lock_error(
            path,
            format!(
                "plugin `{plugin}`: source kind `{}` requires `{expected_key}`",
                source.kind.as_str()
            ),
        ));
    }
    if present.1 {
        return Err(lock_error(
            path,
            format!(
                "plugin `{plugin}`: source kind `{}` accepts only `{expected_key}`",
                source.kind.as_str()
            ),
        ));
    }
    Ok(())
}

/// 摘要形状校验：`sha256:` + 64 位小写 hex。
fn validate_digest(path: &str, plugin: &str, field: &str, digest: &str) -> Result<(), StoreError> {
    if !is_sha256_digest(digest) {
        return Err(lock_error(
            path,
            format!(
                "plugin `{plugin}`: field `{field}` must be `sha256:` followed by 64 lowercase hex characters, got `{digest}`"
            ),
        ));
    }
    Ok(())
}

/// 字符串是不是 `sha256:<64 小写 hex>`（[`crate::vendor`] 共用同一份判据）。
pub(crate) fn is_sha256_digest(text: &str) -> bool {
    let Some(hex) = text.strip_prefix(DIGEST_PREFIX) else {
        return false;
    };
    hex.len() == 64
        && hex
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
}

/// 插件名规则（与清单 `name` 同口径）：非空、≤ 64 字符、`[A-Za-z0-9._-]`，且不是 `.` / `..`。
///
/// **唯一一份插件名校验**（store 侧导出 [`valid_plugin_name`]，T4 / T6 复用它，别在 `rscordis`
/// 里再写第三份）：`cordis-wasm` 的清单侧 `validate_name` 是它自己那份（那层在 store 之下，
/// 不能反向依赖 store）。`.` / `..` 两个全点名额外挡掉：目录布局拿插件名当路径段
/// （[`crate::Home::version_dir`]），`plugins/./0.1.0` 与 `plugins/../0.1.0` 会逃出 `plugins/`。
fn validate_plugin_name(path: &str, name: &str) -> Result<(), StoreError> {
    if name.is_empty() {
        return Err(lock_error(
            path,
            "plugin `name` must not be empty (expected 1..=64 chars of [A-Za-z0-9._-])",
        ));
    }
    if name == "." || name == ".." {
        return Err(lock_error(
            path,
            format!(
                "plugin `name` must not be `{name}` (a plugin name is a directory segment under plugins/)"
            ),
        ));
    }
    if name.chars().count() > 64 {
        return Err(lock_error(
            path,
            format!(
                "plugin `name` must be at most 64 characters, got {} (expected [A-Za-z0-9._-])",
                name.chars().count()
            ),
        ));
    }
    if let Some(bad) = name
        .chars()
        .find(|c| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')))
    {
        return Err(lock_error(
            path,
            format!("plugin `name`: invalid character `{bad}` (expected [A-Za-z0-9._-])"),
        ));
    }
    Ok(())
}

/// 插件名是否合法（插件名校验的布尔面，规则与同文件的 `validate_plugin_name` 同一条：非空、≤ 64 字符、
/// `[A-Za-z0-9._-]`、不是 `.` / `..`）。
///
/// **这一份规则是唯一的**：T4（`add` 的名字校验）与 T6（`doctor`）调它，不在 `rscordis` 里另写
/// 第三份；保留名（`plugin.name_reserved`）是另一条规则，由 T4 在 store 模块里按同一处追加。
pub fn valid_plugin_name(name: &str) -> bool {
    validate_plugin_name("plugin name", name).is_ok()
}

/// 取一个必填字符串字段（缺 / 类型不对都归 `plugin.lock_broken`）。
fn required_str(
    object: &ConfigObject,
    path: &str,
    context: &str,
    key: &str,
) -> Result<String, StoreError> {
    match object.get(key) {
        Some(ConfigValue::Str(text)) => Ok(text.to_string()),
        Some(other) => Err(lock_error(
            path,
            format!(
                "{context}.{key}: expected a string, got {}",
                value_kind(other)
            ),
        )),
        None => Err(lock_error(
            path,
            format!("{context}: missing required field `{key}` (expected string)"),
        )),
    }
}

/// 取一个可选字符串字段（缺 / `null` = `None`；非字符串拒）。
fn optional_str(
    object: &ConfigObject,
    path: &str,
    context: &str,
    key: &str,
) -> Result<Option<String>, StoreError> {
    match object.get(key) {
        None | Some(ConfigValue::Null) => Ok(None),
        Some(ConfigValue::Str(text)) => Ok(Some(text.to_string())),
        Some(other) => Err(lock_error(
            path,
            format!(
                "{context}.{key}: expected a string, got {}",
                value_kind(other)
            ),
        )),
    }
}

/// 值的类型名（错误消息里用）。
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

/// 版本排序键（semver 序；先校验过，解析失败按 0.0.0 兜底，不 panic）。
///
/// **唯一一份版本排序规则**：锁写回（`Lock::to_yaml` 的 `installed` 升序）与结构检查的版本遍历
/// （[`crate::check`]）都用它 —— 别在别处再写一遍字典序。
pub(crate) fn version_key(version: &str) -> Version {
    Version::parse(version).unwrap_or_else(|_| Version::new(0, 0, 0))
}

/// 锁侧错误：`plugin.lock_broken`，消息带文件路径（§7.3）。
fn lock_error(path: &str, message: impl Into<String>) -> StoreError {
    StoreError::new(LOCK_BROKEN, format!("{path}: {}", message.into()))
}
