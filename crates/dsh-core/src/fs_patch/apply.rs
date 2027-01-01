//! 补丁应用（P1-07 方案 v1.1 §5；账本 `P107-B70`）。
//!
//! 逐行为照上游 `@deepseek-ai/dsh-fs-patch` 的 `src/apply.ts`（上游基线 `e018ed8`；源自 OpenAI
//! Codex `rust-v0.158.0` 的 `NormalizeToLf` 行为、`seek_sequence.rs` 与 `file_update.rs`，并带结构化
//! 匹配失败）：纯文本更新，不做 I/O、不改输入。
//!
//! - 入参 `before` 是调用方已做 LF 归一的文本（CR 不享受任何行尾处理）；按 `\n` 拆行，末尾空段
//!   弹出一次（即 `before` 以一个 LF 结尾时该 LF 不算额外一行）。
//! - 按 hunk 顺序应用：先找 `context` 锚（失败 stage = [`HunkApplyStage::Context`]），游标移到锚的
//!   下一行；再匹配 `old_lines`（失败 stage = [`HunkApplyStage::OldLines`]）；`old_lines` 为空时
//!   是纯插入（插在末尾，末尾空行之前）。
//! - 每次搜索都从游标 `line_index` 起；`is_end_of_file` 时改用尾部候选（`lines.len() - pattern.len()`
//!   起的唯一一个位置），**忽略游标**。
//! - 匹配尝试四遍（依次是：原样 / 去尾空白 / 去首尾空白 / 再统一标点），每遍先对整段 pattern
//!   归一，再在候选区间里逐位置比；先命中的遍与位置赢。第一遍失败且 pattern 以空串结尾时，去掉
//!   那个空行哨兵（`new_lines` 以空串结尾时也去掉）再重试一次。
//! - 搜索全在原始文本上进行；任一 hunk 失配即返回 [`ApplyHunksResult::Err`]（四个字段），
//!   **不带半成品文本**。成功时被替换的区间按 start 稳定排序后从后往前拼接；`hunk_line_number` 是
//!   hunk 在补丁输入里的 1-based 行号（`line_index` / `search_start` 是 0-based 行下标）。
//! - 成功输出非空时恒以 LF 结尾（原本没换行结尾的文本也会补一个）；空文本保持空串。
//!
//! 不读盘、不碰任何服务模块（不变式 I17）。

use std::borrow::Cow;

use super::trim_whitespace;
use super::types::{ApplyHunksResult, HunkApplyFailure, HunkApplyStage, PatchHunk};

/// 四遍匹配的归一方式（上游 `MATCH_PASSES` 的同形函数表）：原样 / 去尾空白 / 去首尾空白 / 统一标点。
/// 遍数由表长决定（`seek_sequence` 直接遍历这张表），不再有与表外常量同步的第二处编码。
const NORMALIZERS: [for<'a> fn(&'a str) -> Cow<'a, str>; 4] = [
    normalize_exact,
    normalize_trim_end,
    normalize_trim,
    normalize_punctuation_owned,
];

/// 第 1 遍：原样。
fn normalize_exact(value: &str) -> Cow<'_, str> {
    Cow::Borrowed(value)
}

/// 第 2 遍：只去尾部 Unicode `White_Space`（上游 `trimWhitespace(value, false)`）。
fn normalize_trim_end(value: &str) -> Cow<'_, str> {
    Cow::Borrowed(trim_whitespace(value, false))
}

/// 第 3 遍：去首尾 Unicode `White_Space`（上游 `trimWhitespace(value, true)`）。
fn normalize_trim(value: &str) -> Cow<'_, str> {
    Cow::Borrowed(trim_whitespace(value, true))
}

/// 第 4 遍：统一标点（借用不了就分配）。
fn normalize_punctuation_owned(value: &str) -> Cow<'_, str> {
    Cow::Owned(normalize_punctuation(value))
}

/// 统一标点（上游 `normalizePunctuation`）：先按 `leading = true` 去空白，再把弯引号 / 破折号 /
/// 异体空格折成 ASCII。逐段区间照抄上游（注意 `U+2000` / `U+2001` 不在空格替换列表里）。
fn normalize_punctuation(value: &str) -> String {
    let trimmed = trim_whitespace(value, true);
    let mut out = String::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        let mapped = match ch {
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            '\u{2018}'..='\u{201B}' => '\'',
            '\u{201C}'..='\u{201F}' => '"',
            '\u{00A0}' | '\u{2002}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}' => ' ',
            other => other,
        };
        out.push(mapped);
    }
    out
}

/// 在一段行里找一个连续 pattern 的起点（上游 `seekSequence`）。
///
/// 空 pattern 返回 `start`；pattern 比行数长返回 `None`。`eof` 为真时只试尾部候选
/// （`lines.len() - pattern.len()` 起的唯一位置，忽略 `start`），否则从 `start` 起到最后一个可放下的
/// 位置逐位置试。每遍归一对整段 pattern 与窗口中每行同时做。
fn seek_sequence(lines: &[String], pattern: &[String], start: usize, eof: bool) -> Option<usize> {
    if pattern.is_empty() {
        return Some(start);
    }
    if pattern.len() > lines.len() {
        return None;
    }
    let last = lines.len() - pattern.len();
    let first = if eof { last } else { start };
    for normalize in NORMALIZERS {
        let expected: Vec<Cow<'_, str>> = pattern.iter().map(|line| normalize(line)).collect();
        // 区间为空（first > last）时不迭代：游标越过最后一个可放下的位置即本遍无候选。
        for index in first..=last {
            let matched = (0..pattern.len()).all(|offset| {
                normalize(&lines[index + offset]).as_ref() == expected[offset].as_ref()
            });
            if matched {
                return Some(index);
            }
        }
    }
    None
}

/// 一次替换计划：把原文本的 `start..start + old_length`（0-based 行下标）换成 `new_lines`。
struct Replacement {
    start: usize,
    old_length: usize,
    new_lines: Vec<String>,
}

/// 把已解析的 hunk 应用到 LF 归一的文本上（账本 `P107-B70`）。
///
/// `before` 是调用方已做 LF 归一的文本（CR 不做行尾处理）；`hunks` 来自
/// [`parse_patch`](super::parse::parse_patch) 的顺序 hunk，`is_end_of_file` 走 `NormalizeToLf`
/// 的尾部候选语义。成功返回完整新文本；匹配失败返回第一个失配 hunk 的四个字段（**不带半成品
/// 文本**），匹配失败不 panic。
pub fn apply_hunks(before: &str, hunks: &[PatchHunk]) -> ApplyHunksResult {
    let mut original: Vec<String> = before.split('\n').map(str::to_string).collect();
    if original.last().is_some_and(String::is_empty) {
        original.pop();
    }
    let mut replacements: Vec<Replacement> = Vec::new();
    let mut line_index: usize = 0;

    for hunk in hunks {
        if let Some(context) = hunk.context.as_deref() {
            let pattern = vec![context.to_string()];
            let Some(found) = seek_sequence(&original, &pattern, line_index, false) else {
                return ApplyHunksResult::Err(HunkApplyFailure {
                    hunk_line_number: hunk.line_number,
                    stage: HunkApplyStage::Context,
                    search_start: line_index,
                    pattern,
                });
            };
            line_index = found + 1;
        }
        if hunk.old_lines.is_empty() {
            // 纯插入：末尾若是空行就插在它前面，否则插在最后（与上游 `original.at(-1) === ''`
            // 的分支一致）。
            // 可达（不是恒假）：`before` 以空行结尾（如 `"a\n\n"`）时初始只 pop 一个末尾空段，
            // `original` 仍以空行结尾，这里的 `last() == ""` 为真、插入点落在那一行空行之前。
            let start = if original.last().is_some_and(String::is_empty) {
                original.len() - 1
            } else {
                original.len()
            };
            replacements.push(Replacement {
                start,
                old_length: 0,
                new_lines: hunk.new_lines.clone(),
            });
            continue;
        }

        let mut pattern: Vec<String> = hunk.old_lines.clone();
        let mut new_lines: Vec<String> = hunk.new_lines.clone();
        let mut found = seek_sequence(&original, &pattern, line_index, hunk.is_end_of_file);
        if found.is_none() && pattern.last().is_some_and(String::is_empty) {
            // 去掉结尾空行哨兵再试一次；`new_lines` 的结尾空行同时去掉。
            pattern.pop();
            if new_lines.last().is_some_and(String::is_empty) {
                new_lines.pop();
            }
            found = seek_sequence(&original, &pattern, line_index, hunk.is_end_of_file);
        }
        let Some(found) = found else {
            // 失败里给的是**原始** `old_lines`（含被去掉重试的结尾空行哨兵）。
            return ApplyHunksResult::Err(HunkApplyFailure {
                hunk_line_number: hunk.line_number,
                stage: HunkApplyStage::OldLines,
                search_start: line_index,
                pattern: hunk.old_lines.clone(),
            });
        };
        replacements.push(Replacement {
            start: found,
            old_length: pattern.len(),
            new_lines,
        });
        line_index = found + pattern.len();
    }

    // 稳定排序也保住同一源下标上多次插入的补丁顺序。
    replacements.sort_by_key(|replacement| replacement.start);
    let mut lines = original;
    for replacement in replacements.iter().rev() {
        // 上游用 `slice` 前后拼接（apply.ts:107-113）：越界下标由 JS `slice` 夹到长度上。这里照样
        // 先夹再 `splice`，避免 Rust `splice` 因越界而 panic。当前算法下替换区间来自原文本的行下标
        // （同一遍搜索的结果），越界**不可达**；夹取只是照 JS `slice` 语义兜底、不改可达路径的行为。
        let start = replacement.start.min(lines.len());
        let end = replacement
            .start
            .saturating_add(replacement.old_length)
            .min(lines.len());
        lines.splice(start..end, replacement.new_lines.iter().cloned());
    }
    if lines.last().is_none_or(|line| !line.is_empty()) {
        lines.push(String::new());
    }
    ApplyHunksResult::Ok {
        after: lines.join("\n"),
    }
}
