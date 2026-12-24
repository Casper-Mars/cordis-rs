//! 索引查询接缝（**消费面**）：`IndexLookup` + 本地索引快照 `LocalIndex`。
//!
//! 索引的数据面（`index.json` v1 的容错解析、`index-sources.yaml` 的读取与 id 解析）**只有一份实现**，
//! 在 `cordis_plugin_store::index`（M5 拆解计划 §4 第 2 条：数据层定形，CLI 只消费）；这里只做消费：
//! 按 home 把 `index-sources.yaml` 列出的缓存文件读成一张快照，供 [`crate::resolve`] 查。
//!
//! - **不抓取、不写缓存**（T8）；**不选码**：解析失败把 store 的 [`IndexError`]（带路径与具体原因）原样
//!   带回，`plugin.index_invalid` / `plugin.index_unreachable` 的定码与上报归 T8 的索引读取入口；
//! - 缺 `index-sources.yaml` = 空索引；某个源缺缓存文件 = 这个源还没抓过（跳过、不算错）；
//!   配置或缓存**在但解析不了** → `Err`（不吞成「无命中」）。

use std::fmt;

use cordis_plugin_store::index::{self, Index};
use cordis_plugin_store::Home;

pub use cordis_plugin_store::index::{IndexError, IndexPlugin, IndexVersion};

/// 索引查询接缝（T8 抓取 / 缓存实现可以直接实现它；`resolve` 只认这张 trait）。
pub trait IndexLookup: fmt::Debug {
    /// 按名字找插件条目（精确匹配；没有返回 `None`）。
    fn lookup(&self, name: &str) -> Option<&IndexPlugin>;
}

/// 本地索引快照：按 `<home>/index-sources.yaml` 的 id 顺序读 `<home>/cache/indexes/<id>.json`
/// （解析在 `cordis_plugin_store::index`：坏条目跳过 + warning、未知字段忽略 + warning）。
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

    /// 读本地缓存：`index-sources.yaml` 缺失 = 空索引；某个源缺缓存 = 跳过；
    /// 配置解析不了 / 缓存内容解析不了 → 把 store 的 [`IndexError`]（路径 + 原因）原样带回。
    pub fn load(home: &Home) -> Result<Self, IndexError> {
        let mut plugins = Vec::new();
        for source in index::load_index_sources(home)? {
            let Some(parsed) = index::load_cached_index(home, &source.id)? else {
                continue;
            };
            plugins.extend(parsed.index.plugins);
        }
        Ok(Self {
            index: Index::from_plugins(plugins),
        })
    }
}

impl IndexLookup for LocalIndex {
    fn lookup(&self, name: &str) -> Option<&IndexPlugin> {
        self.index.plugin(name)
    }
}
