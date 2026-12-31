//! 补丁文本解析（P1-07 方案 v1.1 §5；账本 `P107-B69`）。
//!
//! 逐行为照上游 `@deepseek-ai/dsh-fs-patch` 的 `src/parse.ts`（上游基线 `e018ed8`；源自 OpenAI
//! Codex `rust-v0.158.0` 的 `parser.rs` / `streaming_parser.rs`，Apache-2.0 部分与修改声明见上游
//! `../LICENSE`）：纯 TypeScript 解析器，带原始输入行号诊断，不做任何环境路由。
//!
//! - 输入可选地包在字面量 heredoc（`<<EOF` / `<<'EOF'` / `<<"EOF"`）里；外层整段按 Unicode
//!   `White_Space`（Rust `char::is_whitespace`，即上游的 `/\p{White_Space}/u`，**不含 BOM**）
//!   去首尾空白；行号按原始输入数（先数出首部空白里的换行数）。
//! - 行尾：`split(/\r?\n/)` 的 CR 吃掉一次，Codex 的流式解析器再把 CR 剥一次（照抄两遍）。
//! - 头尾必须是 `*** Begin Patch` / `*** End Patch`（各自按 `White_Space` 去首尾再比）。
//! - 操作：`*** Add File: ` / `*** Delete File: ` / `*** Update File: `（update 可带
//!   `*** Move to: `）；add 的内容行必须以 `+` 开头并逐行拼成 LF 结尾的字符串。
//! - update 内的 `@@` / `@@ <anchor>` 开新 hunk（`@@ ` 之后是搜索锚）；`*** End of File` 标在
//!   上一个 hunk 上；没有 `@@` 时，第一行上下文 / 删除 / 新增行成为隐式 hunk 的起点（行号取该行）；
//!   空行算上下文行（前后都推空串）。
//! - 非法输入一律返回 [`PatchParseError`]（带 1-based 行号；文案与上游逐字）。
//!
//! 不读盘、不改文件、不碰任何服务模块（不变式 I17）。

use super::types::{PatchHunk, PatchOperation, PatchParseError};

const BEGIN: &str = "*** Begin Patch";
const END: &str = "*** End Patch";
const EOF: &str = "*** End of File";
const MOVE: &str = "*** Move to: ";
const ADD: &str = "*** Add File: ";
const DELETE: &str = "*** Delete File: ";
const UPDATE: &str = "*** Update File: ";
const ENVIRONMENT_ID: &str = "*** Environment ID:";

/// 一行原始输入（文本 + 1-based 行号）。
#[derive(Clone)]
struct InputLine {
    text: String,
    number: usize,
}

/// Unicode `White_Space`（= 上游的 `/\p{White_Space}/u`；Rust `char::is_whitespace` 即该属性，
/// 不含 BOM——上游特意不用 JS 内建 `trim` 也是为了不剥 BOM）。
fn trim_ws(value: &str) -> &str {
    value.trim_matches(|ch: char| ch.is_whitespace())
}

/// 只去尾部 Unicode `White_Space`（上游 `trimEnd`）。
fn trim_end_ws(value: &str) -> &str {
    value.trim_end_matches(|ch: char| ch.is_whitespace())
}

/// 把整段补丁切成带行号的输入行（上游 `patchLines`）：数首部空白里的换行定行号偏移、去外层
/// heredoc 包装、校验 `*** Begin Patch` / `*** End Patch` 头尾、按上游顺序剥两次 CR。
fn patch_lines(patch: &str) -> Result<Vec<InputLine>, PatchParseError> {
    let leading_bytes = patch
        .char_indices()
        .find(|(_, ch)| !ch.is_whitespace())
        .map(|(index, _)| index)
        .unwrap_or(patch.len());
    let offset = patch[..leading_bytes].matches('\n').count();
    let trimmed = trim_ws(patch);

    let mut texts: Vec<String> = trimmed.split('\n').map(str::to_string).collect();
    // `split(/\r?\n/)` 会把 CRLF 的 CR 当分隔符的一部分吃掉（最后一段除外）。
    let last_index = texts.len() - 1;
    for (index, text) in texts.iter_mut().enumerate() {
        if index < last_index && text.ends_with('\r') {
            text.pop();
        }
    }
    let mut lines: Vec<InputLine> = texts
        .into_iter()
        .enumerate()
        .map(|(index, text)| InputLine {
            text,
            number: offset + index + 1,
        })
        .collect();

    // split 恒至少产出一行；去掉 heredoc 包装后仍至少剩两行（上游条件 `lines.length >= 4`）。
    let first = &lines[0];
    let last = lines.last().expect("split always yields at least one line");
    if matches!(first.text.as_str(), "<<EOF" | "<<'EOF'" | "<<\"EOF\"")
        && last.text.ends_with("EOF")
        && lines.len() >= 4
    {
        lines = lines[1..lines.len() - 1].to_vec();
    }

    let start = &lines[0];
    let end = lines
        .last()
        .expect("removing a wrapper retains at least two lines");
    if trim_ws(&start.text) != BEGIN {
        return Err(PatchParseError::new(
            start.number,
            format!("Expected '{BEGIN}'"),
        ));
    }
    if trim_ws(&end.text) != END {
        return Err(PatchParseError::new(
            end.number,
            format!("Expected '{END}'"),
        ));
    }

    // Codex 把 Rust str::lines 的输出拼起来，流式解析器再剥一次 CR；这里照抄第二遍
    // （最后一行不剥）。
    let last_index = lines.len() - 1;
    for (index, line) in lines.iter_mut().enumerate() {
        if index < last_index && line.text.ends_with('\r') {
            line.text.pop();
        }
    }
    Ok(lines)
}

/// 空 hunk：既没有旧行也没有新行。
fn empty_hunk(hunk: &PatchHunk) -> bool {
    hunk.old_lines.is_empty() && hunk.new_lines.is_empty()
}

/// 校验上一个操作若是 update 则至少有一个 hunk、且最后一个 hunk 不为空（上游 `ensureUpdate`）。
fn ensure_update(
    operation: Option<&PatchOperation>,
    line_number: usize,
) -> Result<(), PatchParseError> {
    let Some(PatchOperation::Update {
        path,
        line_number: operation_line_number,
        hunks,
        ..
    }) = operation
    else {
        return Ok(());
    };
    let Some(last) = hunks.last() else {
        return Err(PatchParseError::new(
            *operation_line_number,
            format!("Update for '{path}' requires at least one hunk"),
        ));
    };
    if empty_hunk(last) {
        return Err(PatchParseError::new(
            line_number,
            "Update hunk must contain context, added, or removed lines",
        ));
    }
    Ok(())
}

/// 造一个空 hunk（行号取 `@@` 标记行或首条隐式 hunk 行）。
fn new_hunk(line_number: usize) -> PatchHunk {
    PatchHunk {
        line_number,
        context: None,
        old_lines: Vec::new(),
        new_lines: Vec::new(),
        is_end_of_file: false,
    }
}

/// 处理 update 操作里的一行（上游 `readUpdate`）：`*** Move to:` / `@@` 头 / `*** End of File` /
/// 上下文（` ` 或空行）/ 删除（`-`）/ 新增（`+`）行。
fn read_update(
    move_to: &mut Option<String>,
    hunks: &mut Vec<PatchHunk>,
    line: &InputLine,
) -> Result<(), PatchParseError> {
    let text = trim_end_ws(&line.text);
    let marker = text == "@@" || text.starts_with("@@ ");
    if hunks.last().is_some_and(|hunk| hunk.is_end_of_file) {
        if text.is_empty() {
            return Ok(());
        }
        if !marker {
            return Err(PatchParseError::new(
                line.number,
                "Expected '@@' after '*** End of File'",
            ));
        }
    }
    if hunks.is_empty() && move_to.is_none() {
        if let Some(path) = text.strip_prefix(MOVE) {
            *move_to = Some(path.to_string());
            return Ok(());
        }
    }
    if marker {
        if let Some(previous) = hunks.last() {
            if empty_hunk(previous) {
                return Err(PatchParseError::new(
                    line.number,
                    "Update hunk must contain context, added, or removed lines",
                ));
            }
        }
        let mut hunk = new_hunk(line.number);
        if let Some(context) = text.strip_prefix("@@ ") {
            hunk.context = Some(context.to_string());
        }
        hunks.push(hunk);
        return Ok(());
    }
    if text == EOF {
        if let Some(previous) = hunks.last_mut() {
            if empty_hunk(previous) {
                return Err(PatchParseError::new(
                    line.number,
                    "Update hunk must contain context, added, or removed lines",
                ));
            }
            previous.is_end_of_file = true;
        }
        return Ok(());
    }
    let prefix = line.text.chars().next();
    if !line.text.is_empty() && !matches!(prefix, Some(' ') | Some('+') | Some('-')) {
        return Err(PatchParseError::new(
            line.number,
            "Expected a context (' '), added ('+'), removed ('-') line, or '@@'",
        ));
    }
    if hunks.is_empty() {
        hunks.push(new_hunk(line.number));
    }
    // 前缀是单个 ASCII 字符（或空行）；空行的 slice(1) 是空串，前缀按上下文行算。
    let content = line.text.get(1..).unwrap_or_default().to_string();
    let hunk = hunks.last_mut().expect("hunk was just ensured");
    match prefix {
        Some('+') => hunk.new_lines.push(content),
        Some('-') => hunk.old_lines.push(content),
        _ => {
            hunk.old_lines.push(content.clone());
            hunk.new_lines.push(content);
        }
    }
    Ok(())
}

/// 头 / 内容不符合任何已知形态时的统一报错（上游最后一条 `else`）。
fn expected_header_error(line_number: usize) -> PatchParseError {
    PatchParseError::new(
        line_number,
        "Expected an Add File, Delete File, or Update File header; added content must start with +",
    )
}

/// 解析一份完整的 Codex 风格补丁，不读盘、不改文件（账本 `P107-B69`）。
///
/// 参数 `patch` 是补丁文本（可选地包在字面量 EOF heredoc 里）。返回按输入顺序排列、可比较的
/// [`PatchOperation`]；空补丁（只有头尾两行）返回空列表。
///
/// # Errors
///
/// 形态不合法（头尾缺失、update 没有 hunk 或空 hunk、`*** End of File` 后不是 `@@`、未知行、
/// 不支持 `*** Environment ID:` 头、`*** End Patch` 之后还有非空内容）时返回
/// [`PatchParseError`]，带原始输入（含外层包装）里的 1-based 行号与上游逐字原因。
pub fn parse_patch(patch: &str) -> Result<Vec<PatchOperation>, PatchParseError> {
    let lines = patch_lines(patch)?;
    let mut operations: Vec<PatchOperation> = Vec::new();
    let mut ended = false;
    let last_index = lines.len() - 1;
    for (index, line) in lines.iter().enumerate().skip(1) {
        let is_last = index == last_index;
        // 最后一个标记即使在 update 模式里也按 Codex batch-parser 的 finish 步骤 trim；
        // update 模式下的中间行只去尾部空白（锚与内容保留行首空格）。
        let header = if matches!(operations.last(), Some(PatchOperation::Update { .. })) && !is_last
        {
            trim_end_ws(&line.text)
        } else {
            trim_ws(&line.text)
        };
        if ended && !is_last {
            if !trim_ws(&line.text).is_empty() {
                return Err(PatchParseError::new(
                    line.number,
                    format!("Unexpected content after '{END}'"),
                ));
            }
            continue;
        }
        if header == END {
            ensure_update(operations.last(), line.number)?;
            ended = true;
        } else if let Some(path) = header.strip_prefix(ADD) {
            ensure_update(operations.last(), line.number)?;
            operations.push(PatchOperation::Add {
                path: path.to_string(),
                line_number: line.number,
                content: String::new(),
            });
        } else if let Some(path) = header.strip_prefix(DELETE) {
            ensure_update(operations.last(), line.number)?;
            operations.push(PatchOperation::Delete {
                path: path.to_string(),
                line_number: line.number,
            });
        } else if let Some(path) = header.strip_prefix(UPDATE) {
            ensure_update(operations.last(), line.number)?;
            operations.push(PatchOperation::Update {
                path: path.to_string(),
                line_number: line.number,
                move_to: None,
                hunks: Vec::new(),
            });
        } else if operations.is_empty() && header.starts_with(ENVIRONMENT_ID) {
            return Err(PatchParseError::new(
                line.number,
                "Environment ID headers are unsupported; the caller selects the filesystem provider",
            ));
        } else if let Some(PatchOperation::Update { move_to, hunks, .. }) = operations.last_mut() {
            read_update(move_to, hunks, line)?;
        } else if let Some(PatchOperation::Add { content, .. }) = operations.last_mut() {
            if let Some(rest) = line.text.strip_prefix('+') {
                content.push_str(rest);
                content.push('\n');
            } else {
                return Err(expected_header_error(line.number));
            }
        } else {
            return Err(expected_header_error(line.number));
        }
    }
    Ok(operations)
}
