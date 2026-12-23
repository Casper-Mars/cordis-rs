//! 最小插件市场索引：静态 JSON 文件（不接外网、不发布）。
//!
//! 只提供元数据 / 搜索 / 版本列表与严格校验；条目的 `oci` 是可直接交给 `plugin add`
//! 的 `oci://` / `oci+http://` 引用，`digest` 是 manifest 声明的产物 sha256。

use cordis_plugin_manager::version::{ApiRange, PluginVersion};
use cordis_plugin_manager::{Capabilities, Digest};
use serde::{Deserialize, Serialize};

use crate::error::DistError;
use crate::reference::OciReference;

/// 索引 schema 版本（当前只接受 1）。
pub const INDEX_SCHEMA_VERSION: u32 = 1;

/// 静态市场索引根。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketIndex {
    /// 固定为 [`INDEX_SCHEMA_VERSION`]。
    pub schema_version: u32,
    /// 插件条目列表。
    pub plugins: Vec<PluginEntry>,
}

/// 一个插件的元数据与版本列表。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginEntry {
    /// 插件名（同 manifest.name 规则）。
    pub name: String,
    /// 一句话描述。
    #[serde(default)]
    pub description: String,
    /// 搜索关键词。
    #[serde(default)]
    pub keywords: Vec<String>,
    /// 可用版本（至少 1 个，版本号不重复）。
    pub versions: Vec<VersionEntry>,
}

/// 一个版本的可分发元数据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionEntry {
    /// 插件版本 semver。
    pub version: String,
    /// 可拉取的 OCI 引用（`oci://` 默认 https，或本地/隔离 `oci+http://`）。
    pub oci: String,
    /// 产物 sha256 digest（`sha256:<64 hex>`）。
    pub digest: String,
    /// 宿主插件 API 兼容范围（如 `>=0.2 <0.3`）。
    pub api: String,
    /// 权限请求（与 manifest.capabilities 同构）。
    #[serde(default)]
    pub capabilities: Capabilities,
    /// 期望的签名 key id（索引元数据；真实信任仍由宿主 `--trust-root` 决定）。
    #[serde(default)]
    pub signature_key_id: Option<String>,
    /// 发布时间（自由文本，仅展示）。
    #[serde(default)]
    pub published_at: Option<String>,
}

impl MarketIndex {
    /// 解析静态索引 JSON 并做全量结构校验；非法报 [`DistError::IndexInvalid`]。
    pub fn parse(json: &str) -> Result<Self, DistError> {
        let index: MarketIndex = serde_json::from_str(json)
            .map_err(|e| DistError::IndexInvalid(format!("JSON 解析失败：{e}")))?;
        index.validate()?;
        Ok(index)
    }

    /// 校验：schema 版本、插件名唯一且合法、版本非空/唯一/合法、digest/oci/api/capabilities 合法。
    pub fn validate(&self) -> Result<(), DistError> {
        if self.schema_version != INDEX_SCHEMA_VERSION {
            return Err(DistError::IndexInvalid(format!(
                "schema_version 必须为 {INDEX_SCHEMA_VERSION}：{}",
                self.schema_version
            )));
        }
        let mut names = std::collections::BTreeSet::new();
        for plugin in &self.plugins {
            validate_plugin_name(&plugin.name)?;
            if !names.insert(plugin.name.as_str()) {
                return Err(DistError::IndexInvalid(format!(
                    "插件名重复：{}",
                    plugin.name
                )));
            }
            if plugin.versions.is_empty() {
                return Err(DistError::IndexInvalid(format!(
                    "插件 {} 没有任何版本",
                    plugin.name
                )));
            }
            let mut versions = std::collections::BTreeSet::new();
            for v in &plugin.versions {
                let parsed = PluginVersion::parse(&v.version)
                    .map_err(|e| DistError::IndexInvalid(format!("{}: {e}", plugin.name)))?;
                if !versions.insert(parsed.0.to_string()) {
                    return Err(DistError::IndexInvalid(format!(
                        "插件 {} 版本重复：{}",
                        plugin.name, v.version
                    )));
                }
                Digest::parse(&v.digest).map_err(|e| {
                    DistError::IndexInvalid(format!("{}@{}: {e}", plugin.name, v.version))
                })?;
                OciReference::parse(&v.oci).map_err(|e| {
                    DistError::IndexInvalid(format!("{}@{}: {e}", plugin.name, v.version))
                })?;
                ApiRange::parse(&v.api).map_err(|e| {
                    DistError::IndexInvalid(format!("{}@{}: {e}", plugin.name, v.version))
                })?;
                validate_capabilities(&v.capabilities).map_err(|m| {
                    DistError::IndexInvalid(format!("{}@{}: {m}", plugin.name, v.version))
                })?;
                if let Some(key) = &v.signature_key_id {
                    if key.is_empty() || key.chars().any(char::is_whitespace) {
                        return Err(DistError::IndexInvalid(format!(
                            "{}@{} signature_key_id 非法",
                            plugin.name, v.version
                        )));
                    }
                }
            }
        }
        Ok(())
    }

    /// 按插件名取元数据。
    pub fn get(&self, name: &str) -> Option<&PluginEntry> {
        self.plugins.iter().find(|p| p.name == name)
    }

    /// 按插件名取版本列表（保持索引顺序）。
    pub fn versions(&self, name: &str) -> Option<&[VersionEntry]> {
        self.get(name).map(|p| p.versions.as_slice())
    }

    /// 解析条目：`version = None` 取 semver 最大版本，`Some(v)` 精确匹配。
    pub fn resolve(&self, name: &str, version: Option<&str>) -> Option<&VersionEntry> {
        let plugin = self.get(name)?;
        match version {
            Some(wanted) => {
                let wanted_parsed = PluginVersion::parse(wanted).ok()?;
                plugin.versions.iter().find(|v| {
                    PluginVersion::parse(&v.version).ok().as_ref() == Some(&wanted_parsed)
                })
            }
            None => plugin.versions.iter().max_by(|a, b| {
                let va = PluginVersion::parse(&a.version).ok().map(|p| p.0);
                let vb = PluginVersion::parse(&b.version).ok().map(|p| p.0);
                va.cmp(&vb)
            }),
        }
    }

    /// 大小写不敏感搜索（匹配 name / description / keywords）；空查询返回全部；按名排序。
    pub fn search(&self, query: &str) -> Vec<&PluginEntry> {
        let q = query.trim().to_ascii_lowercase();
        let mut hits: Vec<&PluginEntry> = self
            .plugins
            .iter()
            .filter(|p| {
                q.is_empty()
                    || p.name.to_ascii_lowercase().contains(&q)
                    || p.description.to_ascii_lowercase().contains(&q)
                    || p.keywords
                        .iter()
                        .any(|k| k.to_ascii_lowercase().contains(&q))
            })
            .collect();
        hits.sort_by(|a, b| a.name.cmp(&b.name));
        hits
    }
}

/// 插件名合法性（与 manifest 规则一致：ASCII 字母数字开头，只含字母数字 `_` `-` `.`，不含 `..`）。
fn validate_plugin_name(name: &str) -> Result<(), DistError> {
    let mut chars = name.chars();
    let first = chars
        .next()
        .ok_or_else(|| DistError::IndexInvalid("插件名不能为空".to_owned()))?;
    if !first.is_ascii_alphanumeric()
        || !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        || name.contains("..")
    {
        return Err(DistError::IndexInvalid(format!("插件名非法：{name}")));
    }
    Ok(())
}

fn validate_capabilities(caps: &Capabilities) -> Result<(), String> {
    for entries in [&caps.services, &caps.net, &caps.fs] {
        for entry in entries {
            if entry.is_empty()
                || entry.contains('/')
                || entry.contains('\\')
                || entry.contains("..")
                || entry.chars().any(|c| c.is_control() || c.is_whitespace())
            {
                return Err(format!("capabilities 条目不合法：{entry}"));
            }
        }
    }
    Ok(())
}
