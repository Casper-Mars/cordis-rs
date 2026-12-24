//! 索引查询接缝（**消费面**）与索引读取管线（T8）：`IndexLookup`、本地索引快照 `LocalIndex`、
//! 抓取 / 缓存 / 报码的 `load_indexes`。
//!
//! 索引的数据面（`index.json` v1 的容错解析、`index-sources.yaml` 的读写、缓存读写与年龄）**只有一份
//! 实现**，在 `cordis_plugin_store::index`（M5 拆解计划 §4 第 2 条：数据层定形，CLI 只消费）；这里只做
//! 消费与编排：
//!
//! - **读取** [`load_indexes`]：按 `index-sources.yaml` 的 id 顺序处理每个源 —— 没 `--offline` 时先抓
//!   （[`crate::index_fetch`]：https / file / 本地路径，超时 10 s、重试 1 次），抓成功就写缓存；抓失败
//!   （或 `--offline`）用 `<home>/cache/indexes/<id>.json` 的缓存并标 `stale`（超过 7 天报 warning）；
//!   缓存也没有 → 这个源不可用（记进 `unavailable`，由命令决定报码还是降级）；
//! - **报码**（归本模块与 [`crate::error`]）：坏 `index-sources.yaml` / 坏缓存 / 抓到的整份解析不了 →
//!   `plugin.index_invalid`（5）；**没法用**的源在 `search` / `info` 上 → `plugin.index_unreachable`（5，
//!   消息带 url + 原因 + 仍可用的源）；`add` 的解析只有在「索引里没命中且确实有源没读到」时才按
//!   `plugin.index_unreachable` 报（见 `lifecycle::resolve_plugin_source`）；
//! - **不参与安全判定**（§5.7）：`source` 只用来定位，`digest` 只做预检（`add` 拉回包之后与包内清单比，
//!   见 `lifecycle::add`），权威是包内清单；索引字段不拒已装插件（`info` 先看已装）。
//!
//! 缺 `index-sources.yaml` = 空索引；没有源 = 空快照（不是错误）。

use std::fmt;
use std::path::PathBuf;

use cordis_plugin_store::index::{self, Index, IndexPlugin, IndexSource, ParsedIndex};
use cordis_plugin_store::{
    cached_index_age_seconds, cached_index_path, load_cached_index, load_index_sources,
    write_cached_index, Home, CACHE_STALE_AFTER_SECONDS,
};

use crate::error::{self, CliError};
use crate::index_fetch;

pub use cordis_plugin_store::index::{IndexError, IndexVersion};

/// 索引读取的两个开关（全局 `--offline` 与 `index add --insecure-http`；抓取时共用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IndexOptions {
    /// `--offline`：一律不抓网络，只读缓存。
    pub offline: bool,
    /// `--insecure-http`：放行 `http://` 索引源（内网用；默认拒）。
    pub insecure_http: bool,
}

/// 索引查询接缝（`resolve` 只认这张 trait；[`LocalIndex`] 与 [`IndexSnapshot`] 都实现它）。
pub trait IndexLookup: fmt::Debug {
    /// 按名字找插件条目（精确匹配；没有返回 `None`）。
    fn lookup(&self, name: &str) -> Option<&IndexPlugin>;
}

/// 本地索引快照：按 `<home>/index-sources.yaml` 的 id 顺序读 `<home>/cache/indexes/<id>.json`
/// （**只读缓存、不抓取**；解析在 `cordis_plugin_store::index`：坏条目跳过 + warning、未知字段忽略 +
/// warning）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalIndex {
    index: Index,
}

impl LocalIndex {
    /// 空索引（没有配置任何索引源时的形态）。
    pub fn empty() -> Self {
        Self::default()
    }

    /// 直接给条目（用例与将来的索引装配用）。
    pub fn from_plugins(plugins: Vec<IndexPlugin>) -> Self {
        Self {
            index: Index::from_plugins(plugins),
        }
    }

    /// 读本地缓存（**不抓取**）：就是 [`load_indexes`] 在 `offline = true` 下的快照（**同一份读取管线**，
    /// 不另写一遍）—— `index-sources.yaml` 缺失 = 空索引；某个源缺缓存 = 跳过；
    /// 配置解析不了 / 缓存内容解析不了 → 把 store 的 [`IndexError`]（路径 + 原因）原样带回。
    ///
    /// 生产读取走 [`load_indexes`]（`search` / `info` / 依赖索引的 `add`）；这里保留给 `resolve` 的纯解析用例
    /// （`tests/resolve.rs`）与「只看本地缓存」的 [`IndexLookup`] 消费面。
    pub fn load(home: &Home) -> Result<Self, IndexError> {
        let options = IndexOptions {
            offline: true,
            insecure_http: false,
        };
        match load_snapshot(home, options) {
            Ok(snapshot) => Ok(Self {
                index: Index::from_plugins(
                    snapshot
                        .entries()
                        .iter()
                        .map(|entry| entry.plugin.clone())
                        .collect(),
                ),
            }),
            Err(LoadError::Index(error)) => Err(error),
            Err(LoadError::Cli(error)) => Err(IndexError::new("index", error.message().to_owned())),
        }
    }
}

impl IndexLookup for LocalIndex {
    fn lookup(&self, name: &str) -> Option<&IndexPlugin> {
        self.index.plugin(name)
    }
}

/// 一次读取里某个索引源的状态（`index list` / `search` / `info` 的机读面共用 §7.2 的
/// `cache{path, age_seconds, stale}`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceState {
    /// 索引源 id。
    pub id: String,
    /// 索引地址（原样）。
    pub url: String,
    /// 加入时间（RFC 3339 原文；没写是 `None`）。
    pub added_at: Option<String>,
    /// 缓存文件路径 `<home>/cache/indexes/<id>.json`。
    pub cache_path: PathBuf,
    /// 缓存年龄（秒）；还没缓存是 `None`。
    pub age_seconds: Option<u64>,
    /// 陈旧：缓存超过 7 天，或者这次抓取失败退回了缓存。
    pub stale: bool,
    /// 这次读取用了缓存（没抓成功 / `--offline`）。
    pub used_cache: bool,
    /// 抓取失败的原因（退回缓存才有值）。
    pub fetch_error: Option<String>,
}

/// 一个带来源的索引条目（`search` 的 `versions[].index` 用它）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedPlugin {
    /// 这条来自哪个索引源（`index-sources.yaml` 的 id）。
    pub index: String,
    /// 索引里的插件条目。
    pub plugin: IndexPlugin,
}

/// 这次读取里**没法用**的源（抓取失败且没有缓存，或者 `--offline` 下没有缓存）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnavailableSource {
    /// 索引源 id。
    pub id: String,
    /// 索引地址。
    pub url: String,
    /// 为什么没用上（抓取失败原因 / `--offline` 且无缓存）。
    pub reason: String,
}

/// 一次索引读取的结论：合并后的索引（`resolve` 消费）+ 逐源条目（`search` 消费）+ 各源状态 +
/// 容错 warning + 没法用的源。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexSnapshot {
    index: Index,
    entries: Vec<IndexedPlugin>,
    sources: Vec<SourceState>,
    unavailable: Vec<UnavailableSource>,
    warnings: Vec<String>,
}

impl IndexSnapshot {
    /// 空快照（没有配置任何索引源）。
    pub fn empty() -> Self {
        Self::default()
    }

    /// 逐源条目（按 `index-sources.yaml` 的顺序；同名插件在各源里各留一条）。
    pub fn entries(&self) -> &[IndexedPlugin] {
        &self.entries
    }

    /// 每个可用源的状态（按 `index-sources.yaml` 的顺序）。
    pub fn sources(&self) -> &[SourceState] {
        &self.sources
    }

    /// 这次没法用的源（`search` / `info` 据此报 `plugin.index_unreachable`）。
    pub fn unavailable(&self) -> &[UnavailableSource] {
        &self.unavailable
    }

    /// 容错 warning（坏条目跳过 / 未知字段忽略 / 用缓存 / 缓存陈旧）。
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// 仍可用的源 id（`plugin.index_unreachable` 的消息里列出它们）。
    pub fn available_ids(&self) -> Vec<String> {
        self.sources.iter().map(|state| state.id.clone()).collect()
    }

    /// 把没法用的源与仍可用的源拼成 `plugin.index_unreachable`（退出 5）。
    pub fn unreachable_error(&self) -> CliError {
        let failed: Vec<(String, String, String)> = self
            .unavailable
            .iter()
            .map(|source| (source.id.clone(), source.url.clone(), source.reason.clone()))
            .collect();
        error::index_unreachable(&failed, &self.available_ids())
    }
}

impl IndexLookup for IndexSnapshot {
    fn lookup(&self, name: &str) -> Option<&IndexPlugin> {
        self.index.plugin(name)
    }
}

/// 一个源读完之后的结果（内部用）。
enum ReadOutcome {
    /// 读到了（抓取成功并写缓存，或者用了缓存）。
    Ready {
        parsed: ParsedIndex,
        state: SourceState,
        warnings: Vec<String>,
    },
    /// 没法用（抓取失败且没有缓存，或 `--offline` 下没有缓存）。
    Unavailable(UnavailableSource),
}

/// 读取管线的内部错误：索引数据面自己的 [`IndexError`]（[`load_indexes`] 转 `plugin.index_invalid`，
/// [`LocalIndex::load`] 原样带回）vs 其余 [`CliError`]（写缓存失败的 `plugin.internal`、取不到 cwd）。
#[derive(Debug)]
enum LoadError {
    /// 索引数据面的错误（带路径 / url + 原因）。
    Index(IndexError),
    /// 其余 CLI 错误（不是索引数据的问题）。
    Cli(CliError),
}

impl LoadError {
    /// 转成 CLI 错误：索引数据面的一律 `plugin.index_invalid`（退出 5，带路径 / url + 原因）。
    fn into_cli(self) -> CliError {
        match self {
            Self::Index(error) => error::index_error(&error),
            Self::Cli(error) => error,
        }
    }
}

/// 读所有索引源（§8.7 / §6.4）：抓取（或读缓存）→ 合并条目 → 各源状态 + warning。
///
/// 只有**硬错误**返回 `Err`：坏 `index-sources.yaml`、坏缓存、抓到的整份解析不了 / 超限 →
/// `plugin.index_invalid`（退出 5，带路径 / url + 原因）。**没抓到的源**（无缓存）记进
/// [`IndexSnapshot::unavailable`]：`search` / `info` 据此报 `plugin.index_unreachable`，
/// `add` 的解析把它当「这个源没有贡献」。
pub fn load_indexes(home: &Home, options: IndexOptions) -> Result<IndexSnapshot, CliError> {
    load_snapshot(home, options).map_err(LoadError::into_cli)
}

/// [`load_indexes`] 的正文（错误保留 [`IndexError`] 原样，供 [`LocalIndex::load`] 复用同一份管线）。
fn load_snapshot(home: &Home, options: IndexOptions) -> Result<IndexSnapshot, LoadError> {
    let sources = load_index_sources(home).map_err(LoadError::Index)?;
    let cwd = std::env::current_dir().map_err(|error| {
        LoadError::Cli(error::internal(format!(
            "cannot determine the current directory: {error}"
        )))
    })?;
    let mut snapshot = IndexSnapshot::default();
    let mut plugins: Vec<IndexPlugin> = Vec::new();
    for source in &sources {
        match read_source(home, source, &cwd, options)? {
            ReadOutcome::Ready {
                parsed,
                state,
                warnings,
            } => {
                snapshot.warnings.extend(warnings);
                snapshot.sources.push(state);
                for plugin in parsed.index.plugins {
                    snapshot.entries.push(IndexedPlugin {
                        index: source.id.clone(),
                        plugin: plugin.clone(),
                    });
                    plugins.push(plugin);
                }
            }
            ReadOutcome::Unavailable(unavailable) => snapshot.unavailable.push(unavailable),
        }
    }
    snapshot.index = Index::from_plugins(plugins);
    Ok(snapshot)
}

/// 读一个源：能抓就抓（成功写缓存），抓不到（或 `--offline`）退缓存，缓存也没有 = 不可用。
fn read_source(
    home: &Home,
    source: &IndexSource,
    cwd: &std::path::Path,
    options: IndexOptions,
) -> Result<ReadOutcome, LoadError> {
    let cache_path = cached_index_path(home, &source.id);
    let age_before = cached_index_age_seconds(home, &source.id).map_err(LoadError::Index)?;
    let mut fetch_failure: Option<String> = None;
    if !options.offline {
        match index_fetch::classify(&source.url, cwd) {
            Err(url_error) => fetch_failure = Some(url_error.message().to_owned()),
            Ok(target) => match index_fetch::fetch_index(&target, options.insecure_http) {
                Ok(text) => {
                    let parsed =
                        index::parse_index(&text, &source.url).map_err(LoadError::Index)?;
                    write_cached_index(home, &source.id, &text)
                        .map_err(|error| LoadError::Cli(CliError::from(error)))?;
                    let age_seconds = cached_index_age_seconds(home, &source.id)
                        .map_err(LoadError::Index)?
                        .unwrap_or(0);
                    let warnings: Vec<String> = parsed
                        .warnings
                        .iter()
                        .map(|warning| format!("index `{}`: {warning}", source.id))
                        .collect();
                    let state = SourceState {
                        id: source.id.clone(),
                        url: source.url.clone(),
                        added_at: source.added_at.clone(),
                        cache_path,
                        age_seconds: Some(age_seconds),
                        stale: age_seconds > CACHE_STALE_AFTER_SECONDS,
                        used_cache: false,
                        fetch_error: None,
                    };
                    return Ok(ReadOutcome::Ready {
                        parsed,
                        state,
                        warnings,
                    });
                }
                // 内容不合法（超 8 MiB / 非 UTF-8）是索引自己的问题，不当「不可达」、也不退缓存。
                Err(error) if error.is_invalid_content() => {
                    return Err(LoadError::Index(IndexError::new(
                        &source.url,
                        error.reason(),
                    )));
                }
                Err(error) => fetch_failure = Some(error.reason()),
            },
        }
    }
    // 抓取失败 / `--offline`：用缓存（标 stale）。
    match load_cached_index(home, &source.id).map_err(LoadError::Index)? {
        Some(parsed) => {
            let stale_by_age =
                age_before.is_some_and(|seconds| seconds > CACHE_STALE_AFTER_SECONDS);
            let stale = stale_by_age || fetch_failure.is_some();
            let mut warnings: Vec<String> = parsed
                .warnings
                .iter()
                .map(|warning| format!("index `{}`: {warning}", source.id))
                .collect();
            if let Some(reason) = &fetch_failure {
                warnings.push(format!(
                    "index source `{}` ({}): fetch failed ({reason}); using the cached copy (stale)",
                    source.id, source.url
                ));
            }
            if stale_by_age {
                let days = age_before.unwrap_or(0) / 86_400;
                warnings.push(format!(
                    "index source `{}`: cached index is {days} day(s) old (over the 7-day stale threshold)",
                    source.id
                ));
            }
            let state = SourceState {
                id: source.id.clone(),
                url: source.url.clone(),
                added_at: source.added_at.clone(),
                cache_path,
                age_seconds: age_before,
                stale,
                used_cache: true,
                fetch_error: fetch_failure,
            };
            Ok(ReadOutcome::Ready {
                parsed,
                state,
                warnings,
            })
        }
        None => {
            let reason = match fetch_failure {
                Some(reason) => format!("fetch failed ({reason}) and there is no cached index"),
                None => "--offline is on and there is no cached index for this source".to_owned(),
            };
            Ok(ReadOutcome::Unavailable(UnavailableSource {
                id: source.id.clone(),
                url: source.url.clone(),
                reason,
            }))
        }
    }
}

/// `index list` 的每源状态：**只 stat 缓存**（不抓取、不解析缓存内容、不算「用了缓存」）。
///
/// `stale` 只看缓存年龄（超过 7 天）；还没缓存 → `age_seconds: None`、`stale: false`。
pub fn list_source_states(
    home: &Home,
    sources: &[IndexSource],
) -> Result<Vec<SourceState>, CliError> {
    let mut states = Vec::new();
    for source in sources {
        let age_seconds = cached_index_age_seconds(home, &source.id)
            .map_err(|error| error::index_error(&error))?;
        states.push(SourceState {
            id: source.id.clone(),
            url: source.url.clone(),
            added_at: source.added_at.clone(),
            cache_path: cached_index_path(home, &source.id),
            age_seconds,
            stale: age_seconds.is_some_and(|seconds| seconds > CACHE_STALE_AFTER_SECONDS),
            used_cache: false,
            fetch_error: None,
        });
    }
    Ok(states)
}

/// 抓一次索引并写缓存（`index add` 的「顺手抓一次填缓存」用）：成功返回索引里的插件条目数；
/// 失败给一行原因（**只告警、不让 `index add` 失败**）。`--offline` 下不抓（调用方判）。
///
/// 抓到的整份解析不了 / 超限也算失败原因（不写坏缓存）。
pub fn fetch_and_cache(
    home: &Home,
    source: &IndexSource,
    insecure_http: bool,
) -> Result<usize, String> {
    let cwd = std::env::current_dir()
        .map_err(|error| format!("cannot determine the current directory: {error}"))?;
    let target =
        index_fetch::classify(&source.url, &cwd).map_err(|error| error.message().to_owned())?;
    let text = index_fetch::fetch_index(&target, insecure_http).map_err(|error| error.reason())?;
    let parsed = index::parse_index(&text, &source.url)
        .map_err(|error| format!("{}: {}", error.path(), error.reason()))?;
    write_cached_index(home, &source.id, &text).map_err(|error| error.message().to_owned())?;
    Ok(parsed.index.plugins.len())
}
