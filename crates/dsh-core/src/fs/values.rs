//! `fs` 接缝的值类型（P1-07 / T1；方案 v1.0 §5.1 + v1.1 §5；账本 P107-B1 / B6 的断言面）。
//!
//! 逐字段照上游 `@deepseek-ai/dsh-fs` 的 `src/types.ts`（上游基线 `e018ed8`）：
//!
//! - **身份**：[`FsTargetKey`]（不透明键，**不得解析**）、[`FsTarget`]（键 + 面向人的拼写）、
//!   [`FsVersion`]（新鲜度令牌，同样不透明）、[`FsObservation`]（两形：在场 / 确认不存在）；
//! - **元数据**：[`FsInfo`] + [`FsKind`]（**跟**符号链：三值，永不 `Symlink`）、
//!   [`FsPathInfo`] + [`FsPathKind`]（**不跟**末段链：四值，能报 `Symlink`）、[`FsDirEntry`]（只带元数据）；
//! - **守卫与请求**：[`FsWriteIntent`]（两形；缺省 `None` = 无守卫写，**不是第三档**）、
//!   [`FsEditRequest`]、[`MoveOptions`]；
//! - **结果**：[`FsWriteOutcome`] + [`WriteOperation`]、[`FsEditOutcome`]、[`FsDeleteOutcome`]、
//!   [`FsMoveOutcome`] + [`FsMoveSourceFailure`]（不变式 I16：`source_deleted == false` ⇔
//!   `source_failure.is_some()`）、复合读 [`FsRegularRead`]（四态）。
//!
//! 本文件只有纯值：不碰盘、不读时钟、不 `use` 任何服务模块（不变式 I2）。
//!
//! [`MoveOptions`] 的 `hunks` 借上游的 `PatchHunk`（[`crate::fs_patch::PatchHunk`]，v1.3 §1.2 允许的
//! 三个值类型依赖之一）。
//!
//! **与方案的一处对账**：未落 `FsDisplayPath` newtype —— 方案 §5.1 第 212/213 行的表格自相矛盾（同
//! 一行写 `FsTargetKey` / `FsDisplayPath` 两个 newtype，下一行的 `FsTarget` 形状却是
//! `display_path: String`）；实现取 `display_path: String`，与 §6.1 的全部签名相容（T7 落账本 /
//! wiki 时按这一句写）。

use std::fmt;

use crate::fs::error::FsErrorCode;
use crate::fs_patch::PatchHunk;

/// `FsTarget` 的不透明身份键（上游 `FsTargetKey` 的 branded string）。
///
/// 后端自己定义它的内容（本地后端是 realpath 身份）；消费方**不得解析**它，也不得假定它是一条本地
/// 绝对路径（D-P1-07-07）。同一份文件的不同拼写（别名）必须得到同一个键。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FsTargetKey(String);

impl FsTargetKey {
    /// 用一个后端原始键串造键（不做任何校验 / 规范化 —— 键由后端负责）。
    pub fn new(key: impl Into<String>) -> Self {
        FsTargetKey(key.into())
    }

    /// 键的原始字符串（给断言与诊断用；消费方不该按它做解析）。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for FsTargetKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// 一次解析的产物（上游 `FsTarget`）：其它每个操作都吃它，不再吃裸路径串。
///
/// `Eq`（与 `Hash`）**含 `display_path`**：同一份文件的两种拼写（别名）彼此不等；**按身份索引请用
/// `target_key`**（`FsTargetKey`），别拿 `FsTarget` 当 map 键（会把别名静默拆开）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FsTarget {
    /// 不透明身份键（stale 守卫与按目标查找都按它）。
    pub target_key: FsTargetKey,
    /// 给人 / 模型看的拼写（本地后端是绝对化后的原拼写：保留 `..` 与调用方写法）。
    pub display_path: String,
}

impl FsTarget {
    /// 用键与展示拼写造一个目标。
    pub fn new(target_key: FsTargetKey, display_path: impl Into<String>) -> Self {
        FsTarget {
            target_key,
            display_path: display_path.into(),
        }
    }
}

/// 不透明的新鲜度令牌（上游 `FsVersion`）：写 / 改 / 删 / 移的守卫按它判 stale。
///
/// 本地后端从 stat 的身份与新鲜度字段派生它；远端后端可能是修订号。消费方**不得解释**这个令牌。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FsVersion(String);

impl FsVersion {
    /// 用一个后端原始版本串造令牌（不做任何校验 —— 令牌由后端负责）。
    pub fn new(version: impl Into<String>) -> Self {
        FsVersion(version.into())
    }

    /// 令牌的原始字符串（给断言与诊断用）。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for FsVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// 一次权威观察（上游 `FsObservation`）：在场带版本（守卫替换用），确认不存在（**只**授权守卫创建，
/// 永不授权编辑）。本期只落类型与 `fs/observed` 的形参，语义归批次 2。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum FsObservation {
    /// 在场，带这次观察到的版本。
    Present {
        /// 观察到的版本令牌。
        version: FsVersion,
    },
    /// 确认不存在。
    Absent,
}

/// [`FsInfo`] 的目标种类（上游 `type: 'file' | 'directory' | 'other'`）：**跟**符号链，所以**永不**
/// `Symlink` —— 末段是符号链时看的是它指向的东西。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FsKind {
    /// 普通文件。
    File,
    /// 目录。
    Directory,
    /// 其它（设备、管道、套接字、跟链后的符号链等）。
    Other,
}

impl FsKind {
    /// 闭集三值。
    pub const ALL: [FsKind; 3] = [FsKind::File, FsKind::Directory, FsKind::Other];

    /// 上游的字符串拼写（`file` / `directory` / `other`）。
    pub const fn as_str(&self) -> &'static str {
        match self {
            FsKind::File => "file",
            FsKind::Directory => "directory",
            FsKind::Other => "other",
        }
    }
}

impl fmt::Display for FsKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 目标元数据（上游 `FsInfo`，[`crate::fs::FileSystem::stat`] 的产物）：策略层据此在**读之前**拒掉
/// 目录 / 特殊文件，并按 `size` 选 `read_text` 还是 `stream_text`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsInfo {
    /// 目标此刻的新鲜度令牌。
    pub version: FsVersion,
    /// 种类（**跟**符号链：永不 `Symlink`）。
    pub kind: FsKind,
    /// 普通文件的字节长（后端报得出才给）。
    pub size: Option<u64>,
}

/// [`FsPathInfo`] 的路径条目种类（上游 `type: 'file' | 'directory' | 'symlink' | 'other'`）：
/// **不跟**末段符号链，所以能报 `Symlink` —— 有信任边界规则的消费方据此拒掉仓库里自带的链接。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FsPathKind {
    /// 普通文件。
    File,
    /// 目录。
    Directory,
    /// 符号链（**不跟**末段链时的末段本身）。
    Symlink,
    /// 其它。
    Other,
}

impl FsPathKind {
    /// 闭集四值。
    pub const ALL: [FsPathKind; 4] = [
        FsPathKind::File,
        FsPathKind::Directory,
        FsPathKind::Symlink,
        FsPathKind::Other,
    ];

    /// 上游的字符串拼写（`file` / `directory` / `symlink` / `other`）。
    pub const fn as_str(&self) -> &'static str {
        match self {
            FsPathKind::File => "file",
            FsPathKind::Directory => "directory",
            FsPathKind::Symlink => "symlink",
            FsPathKind::Other => "other",
        }
    }
}

impl fmt::Display for FsPathKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 路径层元数据（上游 `FsPathInfo`，[`crate::fs::FileSystem::lstat`] 的产物）：与 [`FsInfo`] 的
/// 区别是**不跟**末段符号链（[`FsPathKind`] 因此能报 `Symlink`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsPathInfo {
    /// 路径条目此刻的新鲜度令牌。
    pub version: FsVersion,
    /// 种类（**不跟**末段链）。
    pub kind: FsPathKind,
    /// 路径条目的字节长（后端报得出才给）。
    pub size: Option<u64>,
}

/// 列目录的一条直接子项（上游 `FsDirEntry`）：只带元数据与已解析的目标，**不读内容**。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsDirEntry {
    /// 子项在目录里的基名（basename）。
    pub name: String,
    /// 种类（**跟**符号链）。
    pub kind: FsKind,
    /// 已解析的子项目标（后续操作直接吃它）。
    pub target: FsTarget,
    /// 后端能便宜地给出元数据时的新鲜度令牌。
    pub version: Option<FsVersion>,
    /// 普通文件的字节长（只在 `File` 时给）。
    pub size: Option<u64>,
}

/// 带守卫的写意图（上游 `FsWriteIntent`）：`CreateIfAbsent` 撞已有目标 ⇒ `FS_NOT_OBSERVED`；
/// `ReplaceIfVersion` 缺失或版本不符 ⇒ `FS_STALE_VERSION`。
///
/// **缺省（`None`）= 无守卫创建或覆盖，不是第三档**（上游同一条说明）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FsWriteIntent {
    /// 目标必须尚不存在（创建守卫）。
    CreateIfAbsent,
    /// 目标必须仍在场且版本等于给定令牌（替换守卫）。
    ReplaceIfVersion {
        /// 期望的版本令牌。
        version: FsVersion,
    },
}

/// 字面量替换的编辑请求（上游 `FsEditRequest`）：`old_string` 在 LF 归一的文本上逐字匹配。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsEditRequest {
    /// 要替换的字面量旧文本（非空；空串 ⇒ `FS_EDIT_NOT_FOUND`）。
    pub old_string: String,
    /// 替换后的文本（空串 = 删掉匹配段）。
    pub new_string: String,
    /// `true` = 替全部命中；`false` = 要求恰好一处命中（多处 ⇒ `FS_AMBIGUOUS_EDIT`）。
    pub replace_all: bool,
}

/// 写结果里的操作种类（上游 `operation: 'create' | 'update'`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WriteOperation {
    /// 新建（目标此前不存在）。
    Create,
    /// 覆盖（目标此前存在）。
    Update,
}

impl WriteOperation {
    /// 上游的字符串拼写（`create` / `update`）。
    pub const fn as_str(&self) -> &'static str {
        match self {
            WriteOperation::Create => "create",
            WriteOperation::Update => "update",
        }
    }
}

impl fmt::Display for WriteOperation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 一次整文件写的结果（上游 `FsWriteOutcome`）。
///
/// `before` 与 `after` 都是 **LF 归一**的存储文本（diff basis），**不是 diff**：消费方在 `before` 在场时
/// 由两者算结果期上下文 diff，否则退回整文件 diff。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsWriteOutcome {
    /// 这次写是新建还是覆盖。
    pub operation: WriteOperation,
    /// 写后目标的新鲜度令牌。
    pub version: FsVersion,
    /// 写前的内容（LF 归一）；新建、旧内容二进制 / 非 UTF-8、或任一侧触到独占上界时为 `None`。
    pub before: Option<String>,
    /// 写后的内容（LF 归一：由写入内容去掉 `\r\n` 得到）。
    pub after: String,
}

/// 一次字面量编辑的结果（上游 `FsEditOutcome`）：`before` / `after` 都 LF 归一。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsEditOutcome {
    /// 编辑后目标的新鲜度令牌。
    pub version: FsVersion,
    /// 编辑前的内容（LF 归一）。
    pub before: String,
    /// 编辑后的内容（LF 归一）。
    pub after: String,
}

/// 复合读的产物（上游 `readRegular` 的四个状态，D-P1-07-03 的默认实现也回它）。
///
/// | 状态 | 何时 |
/// |---|---|
/// | `Absent` | `stat` 回 `None` |
/// | `NotFile` | 目标在场但种类不是普通文件 |
/// | `Stream` | 普通文件且 `size >= stream_min_size`（**不读内容**） |
/// | `File` | 普通文件且不满足流式阈值 ⇒ 整读内容 |
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FsRegularRead {
    /// 目标不存在。
    Absent {
        /// 解析出来的目标。
        target: FsTarget,
    },
    /// 目标在场但不是普通文件（目录 / 特殊文件）。
    NotFile {
        /// 解析出来的目标。
        target: FsTarget,
        /// 这次 `stat` 的元数据。
        info: FsInfo,
    },
    /// 该流式读（给了阈值且 `size` 够大）：**不读内容**。
    Stream {
        /// 解析出来的目标。
        target: FsTarget,
        /// 这次 `stat` 的元数据。
        info: FsInfo,
    },
    /// 该整读：带内容。
    File {
        /// 解析出来的目标。
        target: FsTarget,
        /// 这次 `stat` 的元数据。
        info: FsInfo,
        /// 整读的内容（后端已剥首个 BOM、LF 归一不是读路径的事）。
        content: String,
    },
}

/// 一次守卫删除的结果（上游 `FsDeleteOutcome`）：`before` 的有界 basis 口径同
/// [`FsWriteOutcome::before`]（取不到 / 二进制 / 非 UTF-8 / 超界 ⇒ `None`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsDeleteOutcome {
    /// 被删内容的 LF 归一 basis；取不到时为 `None`。
    pub before: Option<String>,
}

/// 移动的源删除失败（上游 `FsMoveSourceFailure`）：目标已发布、源仍在时返回的可序列化失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsMoveSourceFailure {
    /// 删源失败的码（`FS_PERMISSION_DENIED` 或 `FS_IO_ERROR`）。
    pub code: FsErrorCode,
    /// 指明源与这次失败删除的诊断。
    pub message: String,
}

/// 一次移动的结果（上游 `FsMoveOutcome` 的两个分支合并成「布尔 + 可选失败」，方案 v1.1 §5）：
/// **不变式 I16**：`source_deleted == false` ⇔ `source_failure.is_some()`；删源失败**不是**错误，
/// 调用仍得到 `Ok`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsMoveOutcome {
    /// 源文本的有界 LF basis（移动锁内取）。
    pub source_before: Option<String>,
    /// 目标那一侧的写入结果。
    pub destination: FsWriteOutcome,
    /// 源是否已被删掉。
    pub source_deleted: bool,
    /// 源没删掉时的失败面（`source_deleted == false` 时恒为 `Some`）。
    pub source_failure: Option<FsMoveSourceFailure>,
}

/// 移动的选项（上游 `fileOperations.moveFile` 的三项，方案 v1.1 §5）：`hunks` 应用于源文本再发布到
/// 目标；`expected_source` 是源守卫（同 `patch_text`）；`expected_destination` 是目标守卫
/// （同 `write_text`）。全缺省 = 无守卫、原样搬家。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MoveOptions {
    /// 应用到源文本的补丁块（`Some` ⇒ 先 `apply_hunks` 再发布，失配 ⇒ `FS_PATCH_MISMATCH`）。
    pub hunks: Option<Vec<PatchHunk>>,
    /// 源守卫：源的期望版本。
    pub expected_source: Option<FsVersion>,
    /// 目标守卫：与 `write_text` 的 `expected` 同形。
    pub expected_destination: Option<FsWriteIntent>,
}
