//! P1-07 / T8 的账本用例（B69 / B70）：`fs_patch` 纯算法——补丁解析与补丁应用。
//!
//! 两条具名用例（差集门按 `p107_b69_` / `p107_b70_` 前缀认，T7 的账本与 `TABLE_TEST` 按名字接）：
//! - `p107_b69_patch_parse`：B69 `parsePatch`——四类样本（纯新增 / 上下文+删除 / `*** End of File` /
//!   `*** Move to:`）+ delete / 隐式 hunk / heredoc 包装 + 全部错误分支（缺 Begin / 缺 End / 空 hunk 三处 /
//!   `*** End of File` 后非 `@@` / update 非法行 / `*** End Patch` 后多余内容 / Environment ID / 未知顶层行 /
//!   add 内容非法）；
//! - `p107_b70_patch_apply`：B70 `applyHunks`——命中 / 锚失配（`context`）/ 旧行失配（`oldLines`）/
//!   多 hunk 顺次各一条，失败**不含部分文本**（+ 游标、EOF 尾部候选、结尾空行哨兵、结尾换行、标点归一、
//!   空文本、空行结尾的纯插入）。
//!
//! 纯函数，不碰盘、不装服务。

use dsh_core::fs_patch::{
    apply_hunks, parse_patch, ApplyHunksResult, HunkApplyFailure, HunkApplyStage, PatchHunk,
    PatchOperation, PatchParseError,
};

/// 造一个 hunk（测试里的字段字面量短写）。
fn hunk(
    line_number: usize,
    context: Option<&str>,
    old_lines: &[&str],
    new_lines: &[&str],
    is_end_of_file: bool,
) -> PatchHunk {
    PatchHunk {
        line_number,
        context: context.map(str::to_string),
        old_lines: old_lines.iter().map(|line| (*line).to_string()).collect(),
        new_lines: new_lines.iter().map(|line| (*line).to_string()).collect(),
        is_end_of_file,
    }
}

/// 解出匹配失败；成功（带 `after`）直接让用例红。
fn failure(result: ApplyHunksResult) -> HunkApplyFailure {
    match result {
        ApplyHunksResult::Err(failure) => failure,
        ApplyHunksResult::Ok { after } => {
            panic!("expected a match failure, got success: {after:?}")
        }
    }
}

/// B69：`parsePatch` 的解析结果结构与报错面（1-based 行号 / `@@ ` 之后作锚 / 行不含前缀与行尾 /
/// `*** End of File` / `*** Move to:`）。
#[test]
fn p107_b69_patch_parse() {
    // 样本 1：纯新增 —— add 的内容逐行带 LF；行号 1-based（`*** Begin Patch` 是第 1 行）。
    let add =
        parse_patch("*** Begin Patch\n*** Add File: docs/new.md\n+第一行\n+第二行\n*** End Patch")
            .expect("pure add patch parses");
    assert_eq!(
        add,
        vec![PatchOperation::Add {
            path: "docs/new.md".to_string(),
            line_number: 2,
            content: "第一行\n第二行\n".to_string(),
        }]
    );

    // 样本 2：上下文 + 删除 + 新增；两个 hunk 的 `@@` 头（带锚 / 不带锚），行号逐行 1-based。
    let update = parse_patch(
        "*** Begin Patch\n*** Update File: src/lib.rs\n@@ fn main\n keep\n-old\n+new\n@@\n tail\n*** End Patch",
    )
    .expect("context and removal patch parses");
    assert_eq!(
        update,
        vec![PatchOperation::Update {
            path: "src/lib.rs".to_string(),
            line_number: 2,
            move_to: None,
            hunks: vec![
                hunk(
                    3,
                    Some("fn main"),
                    &["keep", "old"],
                    &["keep", "new"],
                    false
                ),
                hunk(7, None, &["tail"], &["tail"], false),
            ],
        }]
    );

    // 样本 3：`*** End of File` 标在上一个 hunk 上（hunk 行号是 `@@` 行）。
    let eof = parse_patch(
        "*** Begin Patch\n*** Update File: notes.md\n@@ tail anchor\n last line\n*** End of File\n*** End Patch",
    )
    .expect("end-of-file patch parses");
    assert_eq!(
        eof,
        vec![PatchOperation::Update {
            path: "notes.md".to_string(),
            line_number: 2,
            move_to: None,
            hunks: vec![hunk(
                3,
                Some("tail anchor"),
                &["last line"],
                &["last line"],
                true
            )],
        }]
    );

    // 样本 4：`*** Move to:` —— move 是带 `move_to` 的 update，且必须出现在第一个 hunk 之前。
    let moved = parse_patch(
        "*** Begin Patch\n*** Update File: old/name.txt\n*** Move to: new/name.txt\n@@\n-old content\n+new content\n*** End Patch",
    )
    .expect("move patch parses");
    assert_eq!(
        moved,
        vec![PatchOperation::Update {
            path: "old/name.txt".to_string(),
            line_number: 2,
            move_to: Some("new/name.txt".to_string()),
            hunks: vec![hunk(4, None, &["old content"], &["new content"], false)],
        }]
    );

    // delete 操作；`line_number` 是头部在原始输入里的行号。
    let deleted = parse_patch("*** Begin Patch\n*** Delete File: legacy.txt\n*** End Patch")
        .expect("delete patch parses");
    assert_eq!(
        deleted,
        vec![PatchOperation::Delete {
            path: "legacy.txt".to_string(),
            line_number: 2,
        }]
    );

    // 隐式 hunk：没有 `@@` 时，首条上下文 / 删除 / 新增行成为 hunk 起点，行号取该行。
    let implicit =
        parse_patch("*** Begin Patch\n*** Update File: implicit.txt\n-old\n+new\n*** End Patch")
            .expect("implicit hunk patch parses");
    assert_eq!(
        implicit,
        vec![PatchOperation::Update {
            path: "implicit.txt".to_string(),
            line_number: 2,
            move_to: None,
            hunks: vec![hunk(3, None, &["old"], &["new"], false)],
        }]
    );

    // heredoc 包装：去掉首尾包装后行号仍按原始输入数（`*** Delete File` 是第 3 行）。
    let wrapped =
        parse_patch("<<EOF\n*** Begin Patch\n*** Delete File: wrapped.txt\n*** End Patch\nEOF\n")
            .expect("heredoc-wrapped patch parses");
    assert_eq!(
        wrapped,
        vec![PatchOperation::Delete {
            path: "wrapped.txt".to_string(),
            line_number: 3,
        }]
    );

    // 非法输入 1：缺 `*** Begin Patch` 头 → 报原始输入第 1 行。
    let missing_begin = parse_patch("*** Update File: a.txt\n@@\n-old\n+new\n*** End Patch")
        .expect_err("missing Begin Patch is rejected");
    assert_eq!(
        missing_begin,
        PatchParseError::new(1, "Expected '*** Begin Patch'")
    );

    // 非法输入 2：update 没有 hunk → 报在 update 头部那一行，文案带路径。
    let no_hunk = parse_patch("*** Begin Patch\n*** Update File: a.txt\n*** End Patch")
        .expect_err("update without hunks is rejected");
    assert_eq!(
        no_hunk,
        PatchParseError::new(2, "Update for 'a.txt' requires at least one hunk")
    );

    // add 的内容行不以 `+` 开头 → 报在那一行。
    let bad_add = parse_patch("*** Begin Patch\n*** Add File: a.txt\nnot added\n*** End Patch")
        .expect_err("add content without + is rejected");
    assert_eq!(
        bad_add,
        PatchParseError::new(
            3,
            "Expected an Add File, Delete File, or Update File header; added content must start with +"
        )
    );

    // 错误分支全覆盖（覆盖债）：尾缺失、空 hunk 三处（ensureUpdate / 下一个 @@ 前 / EOF 前）、EOF 后非 @@、
    // update 非法行、End Patch 后多余内容、Environment ID、未知顶层行。
    let missing_end = parse_patch("*** Begin Patch\n*** Delete File: a.txt\n")
        .expect_err("missing End Patch is rejected");
    assert_eq!(
        missing_end,
        PatchParseError::new(2, "Expected '*** End Patch'")
    );

    let empty_last_hunk = parse_patch("*** Begin Patch\n*** Update File: a.txt\n@@\n*** End Patch")
        .expect_err("empty trailing hunk is rejected");
    assert_eq!(
        empty_last_hunk,
        PatchParseError::new(
            4,
            "Update hunk must contain context, added, or removed lines"
        )
    );

    let empty_before_marker =
        parse_patch("*** Begin Patch\n*** Update File: a.txt\n@@\n@@\n*** End Patch")
            .expect_err("empty hunk before a new @@ is rejected");
    assert_eq!(
        empty_before_marker,
        PatchParseError::new(
            4,
            "Update hunk must contain context, added, or removed lines"
        )
    );

    let empty_before_eof =
        parse_patch("*** Begin Patch\n*** Update File: a.txt\n@@\n*** End of File\n*** End Patch")
            .expect_err("empty hunk before End of File is rejected");
    assert_eq!(
        empty_before_eof,
        PatchParseError::new(
            4,
            "Update hunk must contain context, added, or removed lines"
        )
    );

    let eof_then_non_marker = parse_patch(
        "*** Begin Patch\n*** Update File: a.txt\n@@\n-old\n*** End of File\njunk\n*** End Patch",
    )
    .expect_err("non-@@ line after End of File is rejected");
    assert_eq!(
        eof_then_non_marker,
        PatchParseError::new(6, "Expected '@@' after '*** End of File'")
    );

    let bad_update_line =
        parse_patch("*** Begin Patch\n*** Update File: a.txt\n@@\n?bad\n*** End Patch")
            .expect_err("unknown update line prefix is rejected");
    assert_eq!(
        bad_update_line,
        PatchParseError::new(
            4,
            "Expected a context (' '), added ('+'), removed ('-') line, or '@@'"
        )
    );

    let content_after_end =
        parse_patch("*** Begin Patch\n*** Delete File: a.txt\n*** End Patch\nstray\n*** End Patch")
            .expect_err("content after End Patch is rejected");
    assert_eq!(
        content_after_end,
        PatchParseError::new(4, "Unexpected content after '*** End Patch'")
    );

    let environment_id = parse_patch("*** Begin Patch\n*** Environment ID: 123\n*** End Patch")
        .expect_err("Environment ID header is rejected");
    assert_eq!(
        environment_id,
        PatchParseError::new(
            2,
            "Environment ID headers are unsupported; the caller selects the filesystem provider"
        )
    );

    let unknown_top_level = parse_patch("*** Begin Patch\n*** Frobnicate: a.txt\n*** End Patch")
        .expect_err("unknown top-level line is rejected");
    assert_eq!(
        unknown_top_level,
        PatchParseError::new(
            2,
            "Expected an Add File, Delete File, or Update File header; added content must start with +"
        )
    );

    // 报错面：`Display` 逐字与 `std::error::Error` 实装（下游转 `FS_PATCH_MISMATCH` 之前可 `?` 传播）。
    assert_eq!(
        missing_begin.to_string(),
        "Invalid patch at line 1: Expected '*** Begin Patch'"
    );
    let as_error: &dyn std::error::Error = &missing_begin;
    assert_eq!(as_error.to_string(), missing_begin.to_string());
}

/// B70：`applyHunks` 的命中 / 锚失配 / 旧行失配 / 多 hunk 顺次，以及失败**不含部分文本**。
#[test]
fn p107_b70_patch_apply() {
    // 命中：先找 `context` 锚（`@@ ` 之后的文本，游标移到锚的下一行），再匹配 `old_lines`。
    let before = "alpha\nbeta\ngamma\ndelta\n";
    assert_eq!(
        apply_hunks(
            before,
            &[hunk(3, Some("beta"), &["gamma"], &["GAMMA"], false)]
        ),
        ApplyHunksResult::Ok {
            after: "alpha\nbeta\nGAMMA\ndelta\n".to_string(),
        }
    );

    // 命中（无锚）；输入原本没有结尾换行，成功输出恒以 LF 结尾。
    assert_eq!(
        apply_hunks(
            "one\ntwo\nthree",
            &[hunk(2, None, &["two", "three"], &["TWO"], false)]
        ),
        ApplyHunksResult::Ok {
            after: "one\nTWO\n".to_string(),
        }
    );

    // 锚失配：stage = context，search_start / pattern 原样带回。
    let missing_anchor = failure(apply_hunks(
        "alpha\nbeta\n",
        &[hunk(7, Some("absent"), &["beta"], &["B"], false)],
    ));
    assert_eq!(
        missing_anchor,
        HunkApplyFailure {
            hunk_line_number: 7,
            stage: HunkApplyStage::Context,
            search_start: 0,
            pattern: vec!["absent".to_string()],
        }
    );
    assert_eq!(missing_anchor.stage.as_str(), "context");

    // 旧行失配：锚找到后游标移到锚的下一行；stage = oldLines，pattern 是**原始** old_lines。
    let missing_old = failure(apply_hunks(
        "alpha\nbeta\ngamma\n",
        &[hunk(5, Some("alpha"), &["beta", "nope"], &["B"], false)],
    ));
    assert_eq!(
        missing_old,
        HunkApplyFailure {
            hunk_line_number: 5,
            stage: HunkApplyStage::OldLines,
            search_start: 1,
            pattern: vec!["beta".to_string(), "nope".to_string()],
        }
    );
    assert_eq!(missing_old.stage.as_str(), "oldLines");

    // 多 hunk 顺次：第二个 hunk 从游标（上一个 hunk 停下的位置）起找，命中的是第二处 `dup`。
    let sequential = apply_hunks(
        "dup\nx\ndup\ny\n",
        &[
            hunk(2, None, &["dup", "x"], &["DX"], false),
            hunk(5, None, &["dup"], &["DUP"], false),
        ],
    );
    assert_eq!(
        sequential,
        ApplyHunksResult::Ok {
            after: "DX\nDUP\ny\n".to_string(),
        }
    );

    // 游标之前的行不再参与搜索：旧行失配的 search_start 就是上一个 hunk 停下的位置。
    let behind_cursor = failure(apply_hunks(
        "dup\nx\ndup\ny\n",
        &[
            hunk(2, None, &["dup", "x"], &["DX"], false),
            hunk(5, None, &["x"], &["X"], false),
        ],
    ));
    assert_eq!(
        behind_cursor,
        HunkApplyFailure {
            hunk_line_number: 5,
            stage: HunkApplyStage::OldLines,
            search_start: 2,
            pattern: vec!["x".to_string()],
        }
    );

    // 锚同样受游标约束：锚在游标之前（即使文本里有）就算失配。
    let context_behind_cursor = failure(apply_hunks(
        "alpha\nbeta\n",
        &[
            hunk(2, None, &["alpha"], &["ALPHA"], false),
            hunk(6, Some("alpha"), &["beta"], &["BETA"], false),
        ],
    ));
    assert_eq!(
        context_behind_cursor,
        HunkApplyFailure {
            hunk_line_number: 6,
            stage: HunkApplyStage::Context,
            search_start: 1,
            pattern: vec!["alpha".to_string()],
        }
    );

    // 失败不含部分文本：第一个 hunk 命中、第二个 hunk 失配时只返回失败四字段（`Err` 变体里没有
    // `after` 槽位，类型上就不可能带半成品文本）。
    let partial_failure = failure(apply_hunks(
        "one\ntwo\n",
        &[
            hunk(2, None, &["one"], &["ONE"], false),
            hunk(6, None, &["missing"], &["M"], false),
        ],
    ));
    assert_eq!(
        partial_failure,
        HunkApplyFailure {
            hunk_line_number: 6,
            stage: HunkApplyStage::OldLines,
            search_start: 1,
            pattern: vec!["missing".to_string()],
        }
    );

    // `is_end_of_file` 走尾部候选：文本里有两处 `a\nb`，游标已越过第一处；普通搜索会命中第一处，
    // EOF 搜索只试尾部唯一候选，命中最后一处。
    let eof = apply_hunks(
        "x\na\nb\na\nb\n",
        &[
            hunk(2, None, &["x"], &["X"], false),
            hunk(6, None, &["a", "b"], &["A", "B"], true),
        ],
    );
    assert_eq!(
        eof,
        ApplyHunksResult::Ok {
            after: "X\na\nb\nA\nB\n".to_string(),
        }
    );

    // EOF 搜索不看游标之前的行：pattern 只在开头出现、尾部没有 ⇒ 失配（普通搜索会命中开头）。
    let eof_miss = failure(apply_hunks(
        "a\nb\nc\n",
        &[hunk(4, None, &["a"], &["A"], true)],
    ));
    assert_eq!(
        eof_miss,
        HunkApplyFailure {
            hunk_line_number: 4,
            stage: HunkApplyStage::OldLines,
            search_start: 0,
            pattern: vec!["a".to_string()],
        }
    );

    // 结尾空行哨兵：old_lines 末尾的空串先参与匹配，失败时去掉它（new_lines 的尾空串也去掉）再试。
    assert_eq!(
        apply_hunks("a\nb\n", &[hunk(3, None, &["b", ""], &["B", ""], false)]),
        ApplyHunksResult::Ok {
            after: "a\nB\n".to_string(),
        }
    );
    // 重试仍失败时，失败里的 pattern 是**原始** old_lines（含被去掉的结尾空行哨兵）。
    let sentinel_failure = failure(apply_hunks(
        "a\nb\n",
        &[hunk(3, None, &["missing", ""], &["B", ""], false)],
    ));
    assert_eq!(
        sentinel_failure,
        HunkApplyFailure {
            hunk_line_number: 3,
            stage: HunkApplyStage::OldLines,
            search_start: 0,
            pattern: vec!["missing".to_string(), String::new()],
        }
    );

    // 纯插入（old_lines 为空）：插在末尾（末尾有空行时插在它前面）。
    assert_eq!(
        apply_hunks("a\n", &[hunk(3, None, &[], &["new"], false)]),
        ApplyHunksResult::Ok {
            after: "a\nnew\n".to_string(),
        }
    );

    // 空文本：`before == ""` ⇒ `after == ""`（结尾 LF 补齐分支不把空文本变成 "\n"）。
    assert_eq!(
        apply_hunks("", &[]),
        ApplyHunksResult::Ok {
            after: String::new(),
        }
    );

    // 纯插入且 `before` 以空行结尾（"a\n\n"）：初始只 pop 一个末尾空段，原文本仍以空行结尾，
    // `original.last() == ""` 的插入分支可达、插入点在那行空行之前（不是恒假分支）。
    assert_eq!(
        apply_hunks("a\n\n", &[hunk(2, None, &[], &["new"], false)]),
        ApplyHunksResult::Ok {
            after: "a\nnew\n".to_string(),
        }
    );

    // 四遍归一的最后一遍（统一标点）：弯引号 / 破折号折成 ASCII 后命中。
    assert_eq!(
        apply_hunks(
            "it\u{2019}s\u{2014}here\n",
            &[hunk(2, None, &["it's-here"], &["ok"], false)]
        ),
        ApplyHunksResult::Ok {
            after: "ok\n".to_string(),
        }
    );
}
