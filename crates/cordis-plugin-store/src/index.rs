//! 索引数据面（M5 方案 §6.4 / §7.1 第 6 / 8 行）：索引 JSON v1 的容错解析与 `index-sources.yaml` 的读取。
//!
//! 这是索引解析的**唯一一份实现**（拆解计划 §4 第 2 条：数据层定形，CLI 只消费）；`rscordis` 的
//! `IndexLookup` 只是消费方接口，不在那里另开一份解析。
//!
//! 范围：
//!
//! - **解析** [`parse_index`]：`index.json` v1（`index_version` / `name` / `plugins[]`）；单条插件或版本
//!   条目不合法 → **跳过那一条并记一条 warning**；未知字段忽略并记 warning（向前兼容）；整份解析不了 /
//!   形状不对 / `index_version` 不支持 / 超限 → [`IndexError`]（带路径与具体原因）；
//! - **索引源** [`parse_index_sources`] / [`load_index_sources`]：`index-sources.yaml` 的 `sources[]`
//!   （`id` 必填、唯一、可作缓存文件名；`url` 必填）；
//! - **缓存读取** [`cached_index_path`] / [`load_cached_index`]：`<home>/cache/indexes/<id>.json`。
//!
//! - **写入**（T8）：[`render_index_sources`] / [`write_index_sources`]（走 loader 的同一个 YAML
//!   emitter）、[`write_cached_index`]（`index add` 与抓取成功时的缓存落盘）、[`cached_index_age_seconds`]
//!   （`cache.age_seconds` / 陈旧判定）；
//!
//! 不做：**抓取**（网络动作归 `rscordis` 的 `index_fetch`；本 crate 不引 HTTP 客户端、不碰任何网络模块）、
//! **选 CLI 码**（`plugin.index_invalid` / `plugin.index_unreachable` 的定码与上报归 CLI 层 T8；这里只给
//! 具体原因）。索引**不参与安全判定**（§5.7）：`source` 只用来定位，`digest` 只做预检，权威是包内清单。

use std::fmt;
use std::path::PathBuf;
use std::time::SystemTime;

use cordis_loader::emit::{stringify, AliasPolicy, StringifyOptions};
use cordis_loader::value::{ConfigObject, ConfigValue};
use cordis_loader::yaml::parse_entry_yaml;
use semver::Version;

use crate::error::{StoreError, INTERNAL};
use crate::home::Home;
use crate::lock::valid_plugin_name;
use crate::storage::write_atomic;

/// 支持的索引格式版本（§6.4：`index_version: 1`）。
pub const INDEX_VERSION: i64 = 1;
/// 单份索引的大小上限（§6.4：8 MiB）。
pub const MAX_INDEX_BYTES: usize = 8 * 1024 * 1024;
/// 单份索引的插件条目数上限（§6.4：10 000）。
pub const MAX_INDEX_PLUGINS: usize = 10_000;
/// 索引缓存超过这个秒数算陈旧（§6.4 / §8.6 D12：7 天）。
pub const CACHE_STALE_AFTER_SECONDS: u64 = 7 * 24 * 60 * 60;

/// 索引里的一个版本条目（§6.4：`version` semver 唯一 + `source` OCI ref 或 `file:` 路径；其余可选）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexVersion {
    /// 版本（semver 字符串，原样保留）。
    pub version: String,
    /// 定位来源：OCI ref 或 `file:` 路径（**只用来定位**，不参与安全判定）。
    pub source: String,
    /// 载荷摘要（只做预检，权威是包内清单；索引里没有这一项时为 `None`）。
    pub digest: Option<String>,
    /// 兼容范围原文。
    pub api: Option<String>,
    /// 声明需要的能力名单（原样保留）。
    pub capabilities: Vec<String>,
    /// 发布时间（RFC 3339 原文）。
    pub published_at: Option<String>,
}

/// 索引里的一个插件条目。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IndexPlugin {
    /// 插件名（满足 [`valid_plugin_name`]）。
    pub name: String,
    /// 描述（可选）。
    pub description: Option<String>,
    /// 该插件在索引里列出的版本（按索引原顺序；重复版本只留第一条）。
    pub versions: Vec<IndexVersion>,
}

impl IndexPlugin {
    /// 名字 + 版本精确命中（版本按字面量比较）。
    pub fn version(&self, version: &str) -> Option<&IndexVersion> {
        self.versions.iter().find(|entry| entry.version == version)
    }

    /// 最新稳定版本（无预发布，§7.1 第 8 行）：按 semver 取最大；没有稳定版返回 `None`。
    ///
    /// 解析不出 semver 的版本条目被跳过。
    pub fn latest_stable(&self) -> Option<&IndexVersion> {
        self.versions
            .iter()
            .filter_map(|entry| {
                let parsed = Version::parse(&entry.version).ok()?;
                parsed.pre.is_empty().then_some((parsed, entry))
            })
            .max_by(|(left, _), (right, _)| left.cmp(right))
            .map(|(_, entry)| entry)
    }
}

/// 一份解析好的索引。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Index {
    /// 索引用 `name`（可选）。
    pub name: Option<String>,
    /// 插件条目（按索引原顺序；同名条目都保留，查用 [`Index::plugin`] 取第一条）。
    pub plugins: Vec<IndexPlugin>,
}

impl Index {
    /// 空索引。
    pub fn empty() -> Self {
        Self::default()
    }

    /// 直接给条目（用例与将来的索引装配用）。
    pub fn from_plugins(plugins: Vec<IndexPlugin>) -> Self {
        Self {
            name: None,
            plugins,
        }
    }

    /// 按名字找插件条目（精确匹配；没有返回 `None`）。
    pub fn plugin(&self, name: &str) -> Option<&IndexPlugin> {
        self.plugins.iter().find(|plugin| plugin.name == name)
    }
}

/// 解析一份 `index.json` 的结论：索引 + 容错时记下的 warning（跳过坏条目 / 忽略未知字段）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedIndex {
    /// 解析出来的索引。
    pub index: Index,
    /// 容错 warning（T8 的 `doctor` / `search` 可以照打；不影响退出码）。
    pub warnings: Vec<String>,
}

/// 索引解析 / 读取失败：**带路径与具体原因**，不选 CLI 码（定码归 T8）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexError {
    path: String,
    reason: String,
}

impl IndexError {
    /// 用路径与具体原因造一个索引错误。
    pub fn new(path: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            reason: reason.into(),
        }
    }

    /// 出问题的文件（或资源）路径。
    pub fn path(&self) -> &str {
        &self.path
    }

    /// 具体原因（T8 拿它拼 `plugin.index_invalid` / `plugin.index_unreachable` 的消息）。
    pub fn reason(&self) -> &str {
        &self.reason
    }
}

impl fmt::Display for IndexError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.path, self.reason)
    }
}

impl std::error::Error for IndexError {}

/// 解析一份 `index.json` v1（§6.4）。
///
/// - 整份解析不了 / 顶层不是对象 / 缺 `index_version` 或 `plugins` / `index_version` 不支持 / 超大小或
///   条目数上限 → `Err(IndexError)`（带路径 + 原因）；
/// - 单条插件或版本条目不合法 → 跳过该条、记一条 warning；未知字段忽略并记 warning；
///   同一插件里重复的 `version` 只留第一条（后面的记 warning 跳过）。
pub fn parse_index(source: &str, path: &str) -> Result<ParsedIndex, IndexError> {
    if source.len() > MAX_INDEX_BYTES {
        return Err(IndexError::new(
            path,
            format!(
                "index is {} bytes, over the {MAX_INDEX_BYTES}-byte limit",
                source.len()
            ),
        ));
    }
    let value: serde_json::Value = serde_json::from_str(source)
        .map_err(|error| IndexError::new(path, format!("invalid JSON: {error}")))?;
    let object = value.as_object().ok_or_else(|| {
        IndexError::new(
            path,
            format!(
                "top-level value must be an object, got {}",
                json_kind(&value)
            ),
        )
    })?;
    let version_value = object
        .get("index_version")
        .ok_or_else(|| IndexError::new(path, "missing required field `index_version`"))?;
    match version_value.as_i64() {
        Some(INDEX_VERSION) => {}
        Some(other) => {
            return Err(IndexError::new(
                path,
                format!("index_version {other} is not supported (expected {INDEX_VERSION})"),
            ));
        }
        None => {
            return Err(IndexError::new(
                path,
                format!(
                    "index_version must be an integer, got {}",
                    json_kind(version_value)
                ),
            ));
        }
    }
    let mut warnings = Vec::new();
    for key in object.keys() {
        if !matches!(key.as_str(), "index_version" | "name" | "plugins") {
            warnings.push(format!("unknown top-level field `{key}` ignored"));
        }
    }
    let mut name = None;
    if let Some(value) = object.get("name") {
        match value.as_str() {
            Some(text) => name = Some(text.to_owned()),
            None => warnings.push(format!(
                "`name`: expected a string, got {}; ignored",
                json_kind(value)
            )),
        }
    }
    let plugins_value = object
        .get("plugins")
        .ok_or_else(|| IndexError::new(path, "missing required field `plugins`"))?;
    let plugins_array = plugins_value.as_array().ok_or_else(|| {
        IndexError::new(
            path,
            format!(
                "`plugins` must be an array, got {}",
                json_kind(plugins_value)
            ),
        )
    })?;
    if plugins_array.len() > MAX_INDEX_PLUGINS {
        return Err(IndexError::new(
            path,
            format!(
                "index lists {} plugins, over the {MAX_INDEX_PLUGINS}-plugin limit",
                plugins_array.len()
            ),
        ));
    }
    let mut plugins = Vec::new();
    for (position, item) in plugins_array.iter().enumerate() {
        if let Some(plugin) = parse_plugin(item, position, &mut warnings) {
            plugins.push(plugin);
        }
    }
    Ok(ParsedIndex {
        index: Index { name, plugins },
        warnings,
    })
}

/// 解析一条 `plugins[i]`：不合法返回 `None`（已记 warning）。
fn parse_plugin(
    value: &serde_json::Value,
    position: usize,
    warnings: &mut Vec<String>,
) -> Option<IndexPlugin> {
    let Some(object) = value.as_object() else {
        warnings.push(format!(
            "plugins[{position}]: expected an object, got {}; entry skipped",
            json_kind(value)
        ));
        return None;
    };
    let name = match object.get("name").and_then(serde_json::Value::as_str) {
        Some(name) if valid_plugin_name(name) => name.to_owned(),
        Some(name) => {
            warnings.push(format!(
                "plugins[{position}]: invalid plugin name `{name}`; entry skipped"
            ));
            return None;
        }
        None => {
            warnings.push(format!(
                "plugins[{position}]: missing required string field `name`; entry skipped"
            ));
            return None;
        }
    };
    for key in object.keys() {
        if !matches!(key.as_str(), "name" | "description" | "versions") {
            warnings.push(format!(
                "plugins[{position}] (`{name}`): unknown field `{key}` ignored"
            ));
        }
    }
    let description = match object.get("description") {
        None => None,
        Some(value) => match value.as_str() {
            Some(text) => Some(text.to_owned()),
            None => {
                warnings.push(format!(
                    "plugins[{position}] (`{name}`): `description` must be a string, got {}; ignored",
                    json_kind(value)
                ));
                None
            }
        },
    };
    let Some(versions_value) = object.get("versions") else {
        warnings.push(format!(
            "plugins[{position}] (`{name}`): missing required field `versions`; entry skipped"
        ));
        return None;
    };
    let Some(versions_array) = versions_value.as_array() else {
        warnings.push(format!(
            "plugins[{position}] (`{name}`): `versions` must be an array, got {}; entry skipped",
            json_kind(versions_value)
        ));
        return None;
    };
    let mut versions: Vec<IndexVersion> = Vec::new();
    for (version_position, entry) in versions_array.iter().enumerate() {
        let Some(version) = parse_version(entry, &name, version_position, warnings) else {
            continue;
        };
        if versions.iter().any(|seen| seen.version == version.version) {
            warnings.push(format!(
                "plugins[{position}] (`{name}`): duplicate version `{}` skipped",
                version.version
            ));
            continue;
        }
        versions.push(version);
    }
    Some(IndexPlugin {
        name,
        description,
        versions,
    })
}

/// 解析一条 `versions[i]`：不合法返回 `None`（已记 warning）。
fn parse_version(
    value: &serde_json::Value,
    plugin: &str,
    position: usize,
    warnings: &mut Vec<String>,
) -> Option<IndexVersion> {
    let Some(object) = value.as_object() else {
        warnings.push(format!(
            "plugins(`{plugin}`).versions[{position}]: expected an object, got {}; entry skipped",
            json_kind(value)
        ));
        return None;
    };
    let version = match object.get("version").and_then(serde_json::Value::as_str) {
        Some(text) if Version::parse(text).is_ok() => text.to_owned(),
        Some(text) => {
            warnings.push(format!(
                "plugins(`{plugin}`).versions[{position}]: not a semver version `{text}`; entry skipped"
            ));
            return None;
        }
        None => {
            warnings.push(format!(
                "plugins(`{plugin}`).versions[{position}]: missing required string field `version`; entry skipped"
            ));
            return None;
        }
    };
    let source = match object.get("source").and_then(serde_json::Value::as_str) {
        Some(text) if !text.trim().is_empty() => text.to_owned(),
        Some(_) => {
            warnings.push(format!(
                "plugins(`{plugin}`).versions[{position}]: `source` must not be empty; entry skipped"
            ));
            return None;
        }
        None => {
            warnings.push(format!(
                "plugins(`{plugin}`).versions[{position}]: missing required string field `source`; entry skipped"
            ));
            return None;
        }
    };
    for key in object.keys() {
        if !matches!(
            key.as_str(),
            "version" | "source" | "digest" | "api" | "capabilities" | "published_at"
        ) {
            warnings.push(format!(
                "plugins(`{plugin}`).versions[{version}]: unknown field `{key}` ignored"
            ));
        }
    }
    let optional_string = |key: &str, warnings: &mut Vec<String>| -> Option<String> {
        let value = object.get(key)?;
        match value.as_str() {
            Some(text) => Some(text.to_owned()),
            None => {
                warnings.push(format!(
                    "plugins(`{plugin}`).versions[{version}]: `{key}` must be a string, got {}; ignored",
                    json_kind(value)
                ));
                None
            }
        }
    };
    let digest = optional_string("digest", warnings);
    let api = optional_string("api", warnings);
    let published_at = optional_string("published_at", warnings);
    let mut capabilities = Vec::new();
    if let Some(value) = object.get("capabilities") {
        match value.as_array() {
            Some(items) => {
                for item in items {
                    match item.as_str() {
                        Some(text) => capabilities.push(text.to_owned()),
                        None => warnings.push(format!(
                            "plugins(`{plugin}`).versions[{version}]: `capabilities` item must be a string, got {}; ignored",
                            json_kind(item)
                        )),
                    }
                }
            }
            None => warnings.push(format!(
                "plugins(`{plugin}`).versions[{version}]: `capabilities` must be an array, got {}; ignored",
                json_kind(value)
            )),
        }
    }
    Some(IndexVersion {
        version,
        source,
        digest,
        api,
        capabilities,
        published_at,
    })
}

/// `index-sources.yaml` 里的一个索引源（§6.4）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexSource {
    /// 索引源 id（`--name` 或 URL 派生；表内唯一，同时是缓存文件名 `<id>.json`）。
    pub id: String,
    /// 索引地址（`https://` / `file://` / 本地路径）。
    pub url: String,
    /// 加入时间（RFC 3339 原文，可选）。
    pub added_at: Option<String>,
}

/// 解析 `index-sources.yaml`（§6.4）：`sources[]` 的 `id`（必填、唯一、可作缓存文件名）与 `url`（必填）。
///
/// 空文件 / 只有注释 = 空表；整份解析不了 / 顶层不是映射 / 缺 `sources` / 单条缺 `id` 或 `url` /
/// `id` 不合法或重复 → `Err(IndexError)`（带路径与位置 / id）。
pub fn parse_index_sources(source: &str, path: &str) -> Result<Vec<IndexSource>, IndexError> {
    let document = match parse_entry_yaml(path, source) {
        Ok(Some(document)) => document,
        Ok(None) => return Ok(Vec::new()),
        Err(error) => {
            return Err(IndexError::new(
                path,
                format!(
                    "invalid yaml: {} (at {})",
                    error.message(),
                    error.location()
                ),
            ));
        }
    };
    let Some(sources_value) = document.value().get("sources") else {
        return Err(IndexError::new(path, "missing required field `sources`"));
    };
    let ConfigValue::Array(items) = sources_value else {
        return Err(IndexError::new(
            path,
            format!(
                "`sources` must be an array, got {}",
                value_kind(sources_value)
            ),
        ));
    };
    let mut sources = Vec::new();
    for (position, item) in items.iter().enumerate() {
        if !matches!(item, ConfigValue::Object(_)) {
            return Err(IndexError::new(
                path,
                format!(
                    "sources[{position}]: expected a mapping, got {}",
                    value_kind(item)
                ),
            ));
        }
        let id = match item.get("id") {
            Some(ConfigValue::Str(text)) => text.to_string(),
            Some(other) => {
                return Err(IndexError::new(
                    path,
                    format!(
                        "sources[{position}].id: expected a string, got {}",
                        value_kind(other)
                    ),
                ));
            }
            None => {
                return Err(IndexError::new(
                    path,
                    format!("sources[{position}]: missing required field `id`"),
                ));
            }
        };
        if !valid_source_id(&id) {
            return Err(IndexError::new(
                path,
                format!(
                    "sources[{position}].id: `{id}` is not a valid source id (allowed: [A-Za-z0-9._-], no path separators)"
                ),
            ));
        }
        if sources.iter().any(|seen: &IndexSource| seen.id == id) {
            return Err(IndexError::new(
                path,
                format!("sources[{position}]: duplicate source id `{id}`"),
            ));
        }
        let url = match item.get("url") {
            Some(ConfigValue::Str(text)) if !text.trim().is_empty() => text.to_string(),
            Some(ConfigValue::Str(_)) => {
                return Err(IndexError::new(
                    path,
                    format!("sources[{position}].url: must not be empty"),
                ));
            }
            Some(other) => {
                return Err(IndexError::new(
                    path,
                    format!(
                        "sources[{position}].url: expected a string, got {}",
                        value_kind(other)
                    ),
                ));
            }
            None => {
                return Err(IndexError::new(
                    path,
                    format!("sources[{position}]: missing required field `url`"),
                ));
            }
        };
        let added_at = match item.get("added_at") {
            Some(ConfigValue::Str(text)) => Some(text.to_string()),
            Some(other) => {
                return Err(IndexError::new(
                    path,
                    format!(
                        "sources[{position}].added_at: expected a string, got {}",
                        value_kind(other)
                    ),
                ));
            }
            None => None,
        };
        sources.push(IndexSource { id, url, added_at });
    }
    Ok(sources)
}

/// 读 `<home>/index-sources.yaml`：缺文件 = 空表；读不了 / 解析不了 → `Err(IndexError)`。
pub fn load_index_sources(home: &Home) -> Result<Vec<IndexSource>, IndexError> {
    let path = home.index_sources_yaml();
    let label = path.display().to_string();
    match std::fs::read_to_string(&path) {
        Ok(text) => parse_index_sources(&text, &label),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(IndexError::new(
            &label,
            format!("cannot read index sources: {error}"),
        )),
    }
}

/// 某个索引源的缓存文件路径 `<home>/cache/indexes/<id>.json`（T8 写缓存也走它）。
pub fn cached_index_path(home: &Home, id: &str) -> PathBuf {
    home.cache_indexes_dir().join(format!("{id}.json"))
}

/// 读某个索引源的缓存文件：**缺文件 = `Ok(None)`**（这个源还没抓过，不算错）；
/// 读不了 / 内容解析不了 → `Err(IndexError)`（带路径与原因，T8 决定报 `index_invalid` 还是别的）。
pub fn load_cached_index(home: &Home, id: &str) -> Result<Option<ParsedIndex>, IndexError> {
    let path = cached_index_path(home, id);
    let label = path.display().to_string();
    match std::fs::read_to_string(&path) {
        Ok(text) => parse_index(&text, &label).map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(IndexError::new(
            &label,
            format!("cannot read cached index: {error}"),
        )),
    }
}

/// 把索引源清单序列化成 `index-sources.yaml` 的文本（走 loader 的同一个 YAML emitter，不另开一份）。
///
/// 形状见 §6.4：顶层 `sources[]`，每条 `id` / `url` / `added_at`（`None` 不写这个键）；空表写
/// `sources: []`。写出去的东西能被 [`parse_index_sources`] 原样读回来（同一份 schema）。
pub fn render_index_sources(sources: &[IndexSource]) -> String {
    let items = sources
        .iter()
        .map(|source| {
            let mut entry = ConfigObject::new();
            entry.insert("id", ConfigValue::str(source.id.as_str()));
            entry.insert("url", ConfigValue::str(source.url.as_str()));
            if let Some(added_at) = &source.added_at {
                entry.insert("added_at", ConfigValue::str(added_at.as_str()));
            }
            ConfigValue::object(entry)
        })
        .collect();
    let mut root = ConfigObject::new();
    root.insert("sources", ConfigValue::array(items));
    stringify(
        &ConfigValue::object(root),
        &StringifyOptions::default(),
        AliasPolicy::Expand,
    )
}

/// 原子写 `<home>/index-sources.yaml`（`index add` / `index remove` 的落盘；同目录临时文件 + fsync +
/// rename，走 [`write_atomic`]）。写失败是 `plugin.internal`（带路径 + io 原因），不是索引数据坏了。
pub fn write_index_sources(home: &Home, sources: &[IndexSource]) -> Result<(), StoreError> {
    let path = home.index_sources_yaml();
    write_atomic(&path, render_index_sources(sources).as_bytes())
}

/// 原子写某个索引源的缓存 `<home>/cache/indexes/<id>.json`（抓取成功 / `index add` 顺手填缓存）。
///
/// `id` 必须是 [`valid_source_id`] 认可的值（缓存文件名的一个路径段；不合法 → `plugin.internal`，
/// 不写文件）。
pub fn write_cached_index(home: &Home, id: &str, contents: &str) -> Result<(), StoreError> {
    if !valid_source_id(id) {
        return Err(StoreError::new(
            INTERNAL,
            format!("refusing to write a cache file for invalid index source id `{id}`"),
        ));
    }
    let path = cached_index_path(home, id);
    write_atomic(&path, contents.as_bytes())
}

/// 某个索引源缓存文件的年龄（秒，按文件 mtime 算）：**缺文件 = `Ok(None)`**（这个源还没缓存）；
/// 读不了元数据 / mtime → `Err(IndexError)`（带路径与原因）。
///
/// mtime 在未来（时钟回拨）按 0 秒算。陈旧判定用 [`CACHE_STALE_AFTER_SECONDS`]（这里是纯数据面，
/// 不替 CLI 判「要不要报 stale」）。
pub fn cached_index_age_seconds(home: &Home, id: &str) -> Result<Option<u64>, IndexError> {
    let path = cached_index_path(home, id);
    let label = path.display().to_string();
    let metadata = match std::fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(IndexError::new(
                &label,
                format!("cannot stat cached index: {error}"),
            ))
        }
    };
    let modified = metadata.modified().map_err(|error| {
        IndexError::new(&label, format!("cannot read cached index mtime: {error}"))
    })?;
    let now = SystemTime::now();
    let age = now
        .duration_since(modified)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    Ok(Some(age))
}

/// 索引源 id 的合法字符（缓存文件名的一个路径段）：`[A-Za-z0-9._-]`、非空、不是 `.` / `..`。
pub fn valid_source_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id != "."
        && id != ".."
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// JSON 值的类型名（错误 / warning 消息里用）。
fn json_kind(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "bool",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

/// 配置值的类型名（错误消息里用）。
fn value_kind(value: &ConfigValue) -> &'static str {
    match value {
        ConfigValue::Null => "null",
        ConfigValue::Bool(_) => "bool",
        ConfigValue::Int(_) => "int",
        ConfigValue::Float(_) => "float",
        ConfigValue::Str(_) => "string",
        ConfigValue::Array(_) => "array",
        ConfigValue::Object(_) => "mapping",
    }
}
