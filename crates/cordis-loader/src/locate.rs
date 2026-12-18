//! 选项路径 → 源位置（设计 §6.7 的 `Locate` / §8.7 的位置链三支、行为断言 S-YML-05）。
//!
//! `Entry::get_location(path)` 在 entry 树那张卡里；本模块给的是它能直接用的**数据层映射**：
//! 三支各一个构造器加一档「没有位置」，[`Locator::locate`] 就是 `Locate` 的形状
//! （[`Locate`] 类型别名：`&[PathSeg] -> Option<SourceLocation>`）。
//!
//! | 支 | 构造器 | 位置在哪 |
//! | --- | --- | --- |
//! | ① 文件本身 | [`Locator::file`] | 这份文档里 `base ++ path`（`seek`，取最深的已存在祖先） |
//! | ② patch 覆盖 | [`Locator::patch_override`] | 父 entry 的 `config.patches[i]` 下（`parent_base ++ config.patches[index] ++ path`） |
//! | ③ patch 内嵌 | [`Locator::patch_embedded`] | `insert` / `config` 的路径前缀下（`patch_path ++ tail ++ path`） |
//! | — | [`Locator::runtime`] | **没有位置**：运行时改过、还没落盘的值（journal 里的改动一律无位置） |
//!
//! `base` / `parent_base` 都是「这份文档里那段路径」：entry 卡握着 entry 自己的位置前缀，
//! 拼一次交给这里；三支最终都落到 [`Document::locate`] 的同一次 `seek` 上（口径只有一套）。
//!
//! **位置口径**（对齐 dsh 的 `seek`，见设计 §8.7 的实现口径段）：
//!
//! - **被键持有的集合**取「**持有它的键**」的起点——dsh 的 `seek` 对集合节点的注释是
//!   「A collection is represented by the key that holds it」：`config:\n  value: 1` 里
//!   `config` 这个集合的位置是 `config` 那一列（第 2 行），不是集合体首行（第 3 行）；
//! - 序列项里的块映射取它自己**首个键**的起点（yaml-rust2 的 `MappingStart` marker 落在首个键
//!   之后的冒号上，所以这里改用它自己记下的首个键位置）；块序列取首个 `-`；flow 集合取 `[` / `{`；
//! - **标量**取它自己的起点；**带 tag 的标量**取「值」的起点（`!!int 16` 落到 `16` 那一列，
//!   不是 `!!int` 那一列）；**别名**取 `*alias` 自己的起点。
//!
//! 也就是说行号与列号都与 dsh 同口径；唯一还带着 yaml-rust2 痕迹的是「序列项里的块序列 / flow
//! 集合」那两档（见上），它们与 dsh 的节点起点一致（首个 `-` / `[` / `{`）。

use std::rc::Rc;

use crate::yaml::{Document, PathSeg, SourceLocation};

/// `Locate` 的形状（设计 §6.7）：把「选项路径」映射到源位置。
///
/// [`Locator`] 的 `locate` 就是它的一个实现。
pub type Locate<'a> = dyn Fn(&[PathSeg]) -> Option<SourceLocation> + 'a;

/// 选项路径到源位置的三支 + 「没有位置」（设计 §8.7 / S-YML-05）。
///
/// 构造器都是一次性给出「这段路径在文档里怎么拼」，[`locate`](Self::locate) 只做拼接 + `seek`。
#[derive(Clone, Debug)]
pub enum Locator {
    /// ① 文件本身：`base` 是 entry 的选项根在这份文档里的路径。
    File {
        /// 解析出来的那份文档。
        document: Rc<Document>,
        /// entry 的选项根在文档里的路径（根 entry 传空）。
        base: Vec<PathSeg>,
    },
    /// ② patch 覆盖：位置转到**父 entry 的 `config.patches[index]`**。
    PatchOverride {
        /// 解析出来的那份文档（父 entry 与 patch 都在同一份文件里）。
        document: Rc<Document>,
        /// 父 entry 的选项根在文档里的路径。
        parent_base: Vec<PathSeg>,
        /// 用的是父 entry 的第几个 patch。
        index: usize,
    },
    /// ③ patch 内嵌：`insert` / `config` 的路径前缀（[`patch_path`] 再接 [`insert_tail`] 或
    /// [`config_tail`]）。
    Embedded {
        /// 解析出来的那份文档。
        document: Rc<Document>,
        /// 文档里的完整前缀（含 `config.patches[i]` 那几段）。
        prefix: Vec<PathSeg>,
    },
    /// **没有位置**：运行时改过、还没落盘的值（journal 里的改动）。
    Runtime,
}

impl Locator {
    /// ① 文件本身那一支：`seek`（[`Document::locate`]）。
    pub fn file(document: Rc<Document>, base: &[PathSeg]) -> Self {
        Self::File {
            document,
            base: base.to_vec(),
        }
    }

    /// ② patch 覆盖那一支：位置在父 entry 的 `config.patches[index]` 上。
    pub fn patch_override(document: Rc<Document>, parent_base: &[PathSeg], index: usize) -> Self {
        Self::PatchOverride {
            document,
            parent_base: parent_base.to_vec(),
            index,
        }
    }

    /// ③ patch 内嵌那一支：`insert` / `config` 的路径前缀。
    ///
    /// `tail` 是前缀的最后一段（[`insert_tail`] 或 [`config_tail`]）。
    pub fn patch_embedded(
        document: Rc<Document>,
        parent_base: &[PathSeg],
        index: usize,
        tail: &[PathSeg],
    ) -> Self {
        let mut prefix = patch_path(parent_base, index);
        prefix.extend_from_slice(tail);
        Self::Embedded { document, prefix }
    }

    /// 运行时改过、还没落盘：**没有位置**。
    pub fn runtime() -> Self {
        Self::Runtime
    }

    /// 选项路径 → 源位置（`Locate` 的形状）。
    ///
    /// 拼出来的整条路径找不到时，`seek` 退回**最深的已存在祖先**（与 dsh 的 `getLocation` 同口径）；
    /// [`Locator::runtime`] 恒为 `None`。
    pub fn locate(&self, path: &[PathSeg]) -> Option<SourceLocation> {
        match self {
            Self::File { document, base } => {
                let mut full = base.clone();
                full.extend_from_slice(path);
                document.locate(&full)
            }
            Self::PatchOverride {
                document,
                parent_base,
                index,
            } => {
                let mut full = patch_path(parent_base, *index);
                full.extend_from_slice(path);
                document.locate(&full)
            }
            Self::Embedded { document, prefix } => {
                let mut full = prefix.clone();
                full.extend_from_slice(path);
                document.locate(&full)
            }
            Self::Runtime => None,
        }
    }
}

/// `parent_base ++ config.patches[index]`：patch 项在这份文档里的路径。
///
/// patch 覆盖支内部用它；patch 内嵌支拼 `insert` / `config` 前缀时也用它。
pub fn patch_path(parent_base: &[PathSeg], index: usize) -> Vec<PathSeg> {
    let mut path = parent_base.to_vec();
    path.push(PathSeg::Key(Rc::from("config")));
    path.push(PathSeg::Key(Rc::from("patches")));
    path.push(PathSeg::Index(index));
    path
}

/// patch 内嵌支里 `insert[j]` 的那一段。
pub fn insert_tail(insert_index: usize) -> Vec<PathSeg> {
    vec![
        PathSeg::Key(Rc::from("insert")),
        PathSeg::Index(insert_index),
    ]
}

/// patch 内嵌支里 `config` 的那一段（patch 把配置嵌在 `config` 下面时用）。
pub fn config_tail() -> Vec<PathSeg> {
    vec![PathSeg::Key(Rc::from("config"))]
}
