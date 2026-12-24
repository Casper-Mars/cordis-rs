//! 本地索引数据面（T2 的最小读取形态）。
//!
//! 只读 `<home>/index-sources.yaml` 列出的 `<home>/cache/indexes/<id>.json`（§6.4 的 `index.json` v1 形态），
//! **不抓取**（T8）、**不写缓存**、不连网络。
//!
//! T2 的容错口径（只够来源解析用，T8 才管索引本身的报错）：
//!
//! - `index-sources.yaml` 缺失 / 解析不了 → 当作没有索引源；
//! - 某个 id 没缓存文件 / 缓存整份解析不了 / `index_version` 不是 1 → 当作没有命中
//!   （`plugin.index_unreachable` / `plugin.index_invalid` 归 T8）；
//! - 单条缺必填字段（`name` / `version` / `source`）→ 跳过那一条，其余照用。
//!
//! 接缝是 [`IndexLookup`]：T8 做完抓取与完整容错解析之后，实现同一张 trait 就能换进来，
//! [`crate::resolve`] 不用改。

use std::fmt;
use std::path::PathBuf;

use cordis_loader::yaml::parse_entry_yaml;
use cordis_plugin_store::Home;
use semver::Version;

use crate::error::{self, CliError};

/// 索引里的一个版本条目（§6.4：`version` semver 唯一 + `source` OCI ref 或 `file:` 路径）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexVersion {
    /// 版本（semver 字符串，原样保留）。
    pub version: String,
    /// 定位来源：OCI ref 或 `file:` 路径（**只用来定位**，不参与安全判定，§5.7）。
    pub source: String,
}

/// 索引里的一个插件条目。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IndexPlugin {
    /// 插件名。
    pub name: String,
    /// 该插件在索引里列出的版本（按索引原顺序）。
    pub versions: Vec<IndexVersion>,
}

impl IndexPlugin {
    /// 名字 + 版本精确命中（版本按 semver 比较字面量相同）。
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

/// 索引查询接缝（T8 的抓取 / 缓存实现可以直接实现它）。
pub trait IndexLookup: fmt::Debug {
    /// 按名字找插件条目（精确匹配；没有返回 `None`）。
    fn lookup(&self, name: &str) -> Option<&IndexPlugin>;
}

/// 本地索引快照：按 `index-sources.yaml` 里 id 的顺序读缓存文件。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalIndex {
    plugins: Vec<IndexPlugin>,
}

impl LocalIndex {
    /// 空索引（没有配置任何索引源时的形态）。
    pub fn empty() -> Self {
        Self::default()
    }

    /// 直接给条目（用例与将来的索引解析用）。
    pub fn from_plugins(plugins: Vec<IndexPlugin>) -> Self {
        Self { plugins }
    }

    /// 读本地缓存：`<home>/index-sources.yaml` 给出 id 顺序，`<home>/cache/indexes/<id>.json` 是缓存。
    ///
    /// 文件缺失 / 坏内容一律当作没有命中（见模块文档的容错口径）；只有读文件本身出错才给
    /// `plugin.internal`（退出 1）。
    pub fn load(home: &Home) -> Result<Self, CliError> {
        let sources_path = home.index_sources_yaml();
        let source_ids = match std::fs::read_to_string(&sources_path) {
            Ok(text) => parse_source_ids(&text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => {
                return Err(CliError::new(
                    error::INTERNAL,
                    format!("cannot read {}: {error}", sources_path.display()),
                ));
            }
        };
        let mut plugins = Vec::new();
        for id in source_ids {
            let cache_path: PathBuf = home.cache_indexes_dir().join(format!("{id}.json"));
            match std::fs::read_to_string(&cache_path) {
                Ok(text) => plugins.extend(parse_cached_index(&text)),
                Err(_) => continue,
            }
        }
        Ok(Self { plugins })
    }
}

impl IndexLookup for LocalIndex {
    fn lookup(&self, name: &str) -> Option<&IndexPlugin> {
        self.plugins.iter().find(|plugin| plugin.name == name)
    }
}

/// 从 `index-sources.yaml` 里抽 `sources[].id`（解析不了就当没有；id 带路径分隔符 / `..` 的丢掉）。
fn parse_source_ids(text: &str) -> Vec<String> {
    let document = match parse_entry_yaml("index-sources.yaml", text) {
        Ok(Some(document)) => document,
        _ => return Vec::new(),
    };
    let Some(sources) = document
        .value()
        .get("sources")
        .and_then(|value| match value {
            cordis_loader::value::ConfigValue::Array(items) => Some(items.as_slice()),
            _ => None,
        })
    else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for item in sources {
        let Some(id) = item.get("id").and_then(|value| match value {
            cordis_loader::value::ConfigValue::Str(text) => Some(text.to_string()),
            _ => None,
        }) else {
            continue;
        };
        if id.is_empty()
            || id.contains('/')
            || id.contains('\\')
            || id.contains("..")
            || id.contains(':')
        {
            continue;
        }
        ids.push(id);
    }
    ids
}

/// 解析一份缓存的索引（§6.4 的 `index.json` v1）：`index_version` 必须是 1，否则整份当没有。
fn parse_cached_index(text: &str) -> Vec<IndexPlugin> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return Vec::new();
    };
    if value
        .get("index_version")
        .and_then(serde_json::Value::as_u64)
        != Some(1)
    {
        return Vec::new();
    }
    let Some(plugins) = value.get("plugins").and_then(serde_json::Value::as_array) else {
        return Vec::new();
    };
    let mut parsed = Vec::new();
    for plugin in plugins {
        let Some(name) = plugin.get("name").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let mut versions = Vec::new();
        if let Some(entries) = plugin.get("versions").and_then(serde_json::Value::as_array) {
            for entry in entries {
                let Some(version) = entry.get("version").and_then(serde_json::Value::as_str) else {
                    continue;
                };
                let Some(source) = entry.get("source").and_then(serde_json::Value::as_str) else {
                    continue;
                };
                versions.push(IndexVersion {
                    version: version.to_owned(),
                    source: source.to_owned(),
                });
            }
        }
        parsed.push(IndexPlugin {
            name: name.to_owned(),
            versions,
        });
    }
    parsed
}
