//! 产物归属的注入端口（API-29；D-M3-08）：[ArtifactIndex] / [ArtifactOwner] / [ArtifactId]，
//! 以及测试与宿主都能用的静态实现 [StaticArtifactIndex]。
//!
//! ## 分类输入由宿主给，hmr 不算闭包
//!
//! Tier 1 没有模块图：dsh 的「以 stashed 与 externals 为种子沿 getLinked 求闭包」换成宿主的声明 ——
//! 宿主知道产物之间的依赖，hmr 只问「这个路径变了会影响哪些插件名」（[ArtifactIndex::owners]），
//! 再做 name → entry id 的映射（用 loader.snapshot()，不猜）。
//!
//! ## replaceable
//!
//! `replaceable = false` 的产物是编译进宿主的原生插件：不热更，只 warn（D-M3-09 / U3）；
//! hmr 对它不重载、不产生记录，并在告警里提示需要宿主重启（H2-B3 / H2-B5）。

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

/// 产物身份（一次成功应用的那个产物的标识；宿主给，hmr 只记与比）。
///
/// 语义（D-M3-09 的形态替换）：Rust 侧没有模块缓存可 stash，「上一次成功应用的产物身份」就是它。
/// 失败的替换不更新这个身份（[crate::ReloadRecord::artifact] 保持旧值），下一次同一路径的变更仍按
/// 旧身份判定「是否真的换了产物」（H1-B4）。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ArtifactId(String);

impl ArtifactId {
    /// 用标识字符串造一个产物身份。
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    /// 标识字符串。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ArtifactId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl From<&str> for ArtifactId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl From<String> for ArtifactId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

/// 一个路径变更会影响的产物归属（[ArtifactIndex::owners] 的元素；方案 §6.4）。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ArtifactOwner {
    /// 受影响的插件名（entry 的 name；hmr 用它做 name → entry id 的映射）。
    pub name: String,
    /// 这个插件当前要用的产物身份（成功后记进 [crate::ReloadRecord::artifact]）。
    pub artifact: ArtifactId,
    /// 是否可热替换；false（编译进宿主的原生插件）只 warn、不重载、不产生记录（D-M3-09）。
    pub replaceable: bool,
}

impl ArtifactOwner {
    /// 造一条归属声明。
    pub fn new(
        name: impl Into<String>,
        artifact: impl Into<ArtifactId>,
        replaceable: bool,
    ) -> Self {
        Self {
            name: name.into(),
            artifact: artifact.into(),
            replaceable,
        }
    }
}

/// 注入口：产物归属（API-29；D-M3-08）。宿主实现它或在测试里用 [StaticArtifactIndex]。
pub trait ArtifactIndex {
    /// 这个路径变了会影响哪些插件名（闭包由宿主算；没有归属返回空表）。
    fn owners(&self, path: &Path) -> Vec<ArtifactOwner>;
}

/// 静态归属表（测试 / 宿主自测用）：按路径登记 [ArtifactOwner]。
///
/// 内部是 `RefCell<BTreeMap<..>>`：测试可以在批次之间就地改「这个路径现在归属谁 / 产物身份是什么」。
#[derive(Debug, Default)]
pub struct StaticArtifactIndex {
    owners: RefCell<BTreeMap<PathBuf, Vec<ArtifactOwner>>>,
}

impl StaticArtifactIndex {
    /// 造一张空表。
    pub fn new() -> Self {
        Self::default()
    }

    /// 给一个路径追加一条归属（同一路径可以有多条：一个产物影响多个插件）。
    pub fn add(&self, path: impl Into<PathBuf>, owner: ArtifactOwner) {
        self.owners
            .borrow_mut()
            .entry(path.into())
            .or_default()
            .push(owner);
    }

    /// 换掉一个路径的全部归属（空表 = 取消归属）。
    pub fn set(&self, path: impl Into<PathBuf>, owners: Vec<ArtifactOwner>) {
        let path = path.into();
        if owners.is_empty() {
            self.owners.borrow_mut().remove(&path);
        } else {
            self.owners.borrow_mut().insert(path, owners);
        }
    }

    /// 去掉一个路径的归属，返回它原来的归属。
    pub fn remove(&self, path: &Path) -> Vec<ArtifactOwner> {
        self.owners.borrow_mut().remove(path).unwrap_or_default()
    }

    /// 清空整张表。
    pub fn clear(&self) {
        self.owners.borrow_mut().clear();
    }

    /// 当前登记过的路径（按字典序）。
    pub fn paths(&self) -> Vec<PathBuf> {
        self.owners.borrow().keys().cloned().collect()
    }
}

impl ArtifactIndex for StaticArtifactIndex {
    fn owners(&self, path: &Path) -> Vec<ArtifactOwner> {
        self.owners.borrow().get(path).cloned().unwrap_or_default()
    }
}

impl fmt::Display for ArtifactOwner {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}@{}", self.name, self.artifact)
    }
}
