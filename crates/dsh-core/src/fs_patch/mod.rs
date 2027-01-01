//! 补丁解析与应用（P1-07 / T8；上游 `@deepseek-ai/dsh-fs-patch`，`parse.ts` 175 + `apply.ts` 116 +
//! `types.ts` 54 = 345 行纯算法，上游基线 `e018ed8`）。
//!
//! | 子模块 | 层 | 职责 |
//! |---|---|---|
//! | [`types`] | 值 | [`types::PatchHunk`] / [`types::PatchOperation`] / [`types::HunkApplyFailure`] / [`types::HunkApplyStage`] / [`types::ApplyHunksResult`] / [`types::PatchParseError`] |
//! | [`parse`] | 纯算法 | [`parse_patch`]：补丁文本 → `Vec<PatchOperation>`（`@@ -a,b +c,d @@` 头、上下文 / 删除 / 新增行、`*** End of File`、`*** Move to:`、非法输入报错） |
//! | [`apply`] | 纯算法 | [`apply_hunks`]：已解析 hunk → 新文本（先 `context` 锚后 `old_lines`、四遍归一匹配、EOF 尾部候选、失败四字段且不带半成品文本） |
//!
//! 账本行（`docs/parity-p1.md` §9.7，**由 T7 落**）：`P107-B69`（`p107_b69_patch_parse`）/ `P107-B70`
//! （`p107_b70_patch_apply`）；用例在 `crates/dsh-core/tests/p107_fs_patch.rs`。
//!
//! 边界（方案 v1.1 §8 不变式 I17）：本模块是**纯算法**——它的依赖面只有 `std::fmt`（错误文案）、
//! `std::borrow::Cow`（归一借用）与 `super::types`，不引用任何服务模块、不引用文件系统模块、不读写
//! 文件；与盘面相关的方法（`patch_text` / `delete_file` / `move_file`）归 `fs` 的后续卡，本模块不
//! 反向依赖它们。补丁与结果值都是纯数据（`Debug` / `Clone` / `PartialEq` / `Eq`），唯一的 `Display`
//! / `Error` 实现是 [`PatchParseError`]。
//!
//! 空白清边规则只有一份（模块根的 `trim_whitespace`）：按 Unicode `White_Space`（Rust
//! `char::is_whitespace`，即上游的 `/\p{White_Space}/u`，**不含 BOM**）去首尾或只去尾部；parse 的
//! `trim` / `trimEnd` 与 apply 的 `trimWhitespace` 是同一条规则。

pub mod apply;
pub mod parse;
pub mod types;

pub use apply::apply_hunks;
pub use parse::parse_patch;
pub use types::{
    ApplyHunksResult, HunkApplyFailure, HunkApplyStage, PatchHunk, PatchOperation, PatchParseError,
};

/// 空白清边（parse 与 apply 唯一的共用实现）：`leading` 为真去首尾、为假只去尾部。
///
/// 按 Unicode `White_Space` 清边（Rust `char::is_whitespace` 即该属性，**不含 BOM**——上游特意
/// 不用 JS 内建 `trim` 也是为了不剥 BOM）；上游 parse 的 `trim` / `trimEnd` 与 apply 的
/// `trimWhitespace` 都是这一条规则。
pub(crate) fn trim_whitespace(value: &str, leading: bool) -> &str {
    if leading {
        value.trim_matches(|ch: char| ch.is_whitespace())
    } else {
        value.trim_end_matches(|ch: char| ch.is_whitespace())
    }
}
