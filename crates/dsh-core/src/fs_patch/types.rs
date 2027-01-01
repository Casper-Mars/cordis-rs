//! `fs_patch` 的值类型（P1-07 方案 v1.1 §5；账本 `P107-B69` / `P107-B70`）。
//!
//! 逐字段照上游 `@deepseek-ai/dsh-fs-patch` 的 `src/types.ts`（上游基线 `e018ed8`）：
//! 补丁语法在**文本层**描述文件操作（路径尚未解析），模块只做纯算法，不碰盘、不 `use` 任何服务
//! 模块（不变式 I17）。
//!
//! - [`PatchHunk`]：一个连续的更新块（`@@` 头及其后的上下文 / 删除 / 新增行）。
//! - [`PatchOperation`]：有序的文件操作（add / delete / update）；move 是带 `move_to` 的 update。
//! - [`HunkApplyFailure`]：第一个锚或旧行匹配失败的 hunk，带四个失败字段。
//! - [`ApplyHunksResult`]：完整的新文本，或匹配失败（**失败不带半成品文本**）。
//! - [`PatchParseError`]：语法失败，带原始输入（含外层包装）里的 1-based 行号与原因。

use std::fmt;

/// 一个连续的更新块。
///
/// 字段照上游 `PatchHunk`：`line_number` 是 1-based（补丁原始输入里包含 `@@` 标记或首条隐式
/// hunk 行的行号）、`context` 是 `@@ ` 之后的搜索锚、`old_lines` / `new_lines` 不含补丁前缀与
/// 行尾、`is_end_of_file` 表示本 hunk 之后跟着 `*** End of File`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchHunk {
    /// 补丁原始输入里（1-based）包含 `@@` 标记或首条隐式 hunk 行的行号。
    pub line_number: usize,
    /// `@@ ` 之后的文本，作文本匹配器的搜索锚；`@@`（不带锚）或隐式 hunk 为 `None`。
    pub context: Option<String>,
    /// 上下文与删除行，不含补丁前缀与行尾。
    pub old_lines: Vec<String>,
    /// 上下文与新增行，不含补丁前缀与行尾。
    pub new_lines: Vec<String>,
    /// 本 hunk 之后是否跟着 `*** End of File`。
    pub is_end_of_file: bool,
}

/// 有序的文件操作；move 是带 `move_to` 的 update。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchOperation {
    /// `*** Add File: <path>`：新增文件；`content` 是新增行按 LF 拼接（每行以 LF 收尾）。
    Add {
        /// 头部 `*** Add File: ` 之后的路径（未解析）。
        path: String,
        /// 头部在补丁原始输入里的 1-based 行号。
        line_number: usize,
        /// 新增内容：每行按 LF 拼起来，**每一行都带结尾 LF**。
        content: String,
    },
    /// `*** Delete File: <path>`：删除文件。
    Delete {
        /// 头部 `*** Delete File: ` 之后的路径（未解析）。
        path: String,
        /// 头部在补丁原始输入里的 1-based 行号。
        line_number: usize,
    },
    /// `*** Update File: <path>`：更新文件；带 `*** Move to:` 时是「移到目标路径」。
    Update {
        /// 头部 `*** Update File: ` 之后的路径（未解析）。
        path: String,
        /// 头部在补丁原始输入里的 1-based 行号。
        line_number: usize,
        /// `*** Move to: ` 之后的目标路径；没写就是 `None`。
        move_to: Option<String>,
        /// 按输入顺序排列的 hunk（至少一个，且最后一个 hunk 不得为空）。
        hunks: Vec<PatchHunk>,
    },
}

/// 匹配失败的阶段（上游 `stage: 'context' | 'oldLines'`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HunkApplyStage {
    /// 搜索 `@@ ` 之后的锚文本（上游 `"context"`）。
    Context,
    /// 搜索 hunk 的旧行序列（上游 `"oldLines"`）。
    OldLines,
}

impl HunkApplyStage {
    /// 上游的字符串值（`"context"` / `"oldLines"`），用于错误消息与断言。
    pub const fn as_str(&self) -> &'static str {
        match self {
            HunkApplyStage::Context => "context",
            HunkApplyStage::OldLines => "oldLines",
        }
    }
}

impl fmt::Display for HunkApplyStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 第一个锚或旧行无法在原文本里定位的 hunk。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HunkApplyFailure {
    /// 失败 hunk 在补丁原始输入里的 1-based 行号。
    pub hunk_line_number: usize,
    /// 失败的锚搜索或旧行搜索。
    pub stage: HunkApplyStage,
    /// 0-based 的搜索游标（从上一个 hunk 停下的位置起）；EOF 搜索用尾部候选覆盖它。
    pub search_start: usize,
    /// 原始锚或旧行（含结尾空行哨兵——它会被去掉再重试一次）。
    pub pattern: Vec<String>,
}

/// 完整的新文本，或一次匹配失败；**失败不带半成品文本**。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyHunksResult {
    /// 全部 hunk 都应用成功：`after` 是完整的新文本（非空输出恒以 LF 结尾）。
    Ok {
        /// 完整的新文本。
        after: String,
    },
    /// 第一个匹配失败的 hunk；不含任何部分更新后的文本。
    Err(HunkApplyFailure),
}

/// 语法失败：带原始输入（含外层包装）里的 1-based 行号与原因。
///
/// `#[non_exhaustive]`：字段集合只由本模块维护，外部用 [`PatchParseError::new`] 构造（照仓库
/// 「公开错误类型带 `#[non_exhaustive]`、用 `new` 构造」的约定）。
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchParseError {
    /// 原始输入里的 1-based 行号（含外层包装）。
    pub line_number: usize,
    /// 失败原因（上游的 `reason` 文案）。
    pub reason: String,
}

impl PatchParseError {
    /// 造一条语法失败。
    pub fn new(line_number: usize, reason: impl Into<String>) -> Self {
        Self {
            line_number,
            reason: reason.into(),
        }
    }
}

impl fmt::Display for PatchParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Invalid patch at line {}: {}",
            self.line_number, self.reason
        )
    }
}

impl std::error::Error for PatchParseError {}
