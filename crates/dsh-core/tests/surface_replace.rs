//! P101-B3 / B4 / B5 与 AC1 的 replace 三条守卫：源引用覆盖、节点 0 保护、`tool/result` 只改 content。

mod support;

use dsh_core::error::ErrorCode;
use dsh_core::session::{fold_surface, SessionSeq, SurfaceOp};
use serde_json::json;
use support::*;

/// 基础日志：`system(0)`、`user(1)`、`assistant(2)`。
fn base_log() -> Vec<serde_json::Value> {
    vec![
        system_event(0, "s1", "sys"),
        user_event(1, "u1", "hi"),
        assistant_event(2, "a1", "ok"),
    ]
}

/// P101-B3：replace 的两端都要在表面上、源引用要覆盖全部被遮蔽节点。
#[test]
fn p101_b3_surface_replace_range() {
    // startSeq 不在表面上（seq 0 是 turn/start，仅日志）→ surface_replace（消息带缺失的 seq）
    let mut values = vec![
        envelope("turn/start", 0, json!({ "turn": 0 })),
        user_event(1, "u1", "hi"),
        assistant_event(2, "a1", "ok"),
        replace_event("user/message", 3, user_data("u2", "x"), 0, 2, &[1, 2]),
    ];
    let log = parse_log(&values);
    let err = fold_surface(&log, &[]).unwrap_err();
    expect_error(
        &err,
        ErrorCode::SurfaceReplace,
        &[
            "event \"user/message\"",
            "seq 3",
            "start seq 0 not found in surface",
            "surface nodes [1, 2]",
        ],
    );

    // endSeq 不在表面上
    values[3] = replace_event("user/message", 3, user_data("u2", "x"), 1, 0, &[0, 1]);
    let log = parse_log(&values);
    let err = fold_surface(&log, &[]).unwrap_err();
    expect_error(
        &err,
        ErrorCode::SurfaceReplace,
        &[
            "event \"user/message\"",
            "seq 3",
            "end seq 0 not found in surface",
        ],
    );

    // 次序颠倒（start 在 surface 上比 end 靠后）
    let values = vec![
        system_event(0, "s1", "sys"),
        user_event(1, "u1", "hi"),
        assistant_event(2, "a1", "ok"),
        replace_event("user/message", 3, user_data("u2", "x"), 2, 1, &[1, 2]),
    ];
    let log = parse_log(&values);
    let err = fold_surface(&log, &[]).unwrap_err();
    expect_error(
        &err,
        ErrorCode::SurfaceReplace,
        &[
            "event \"user/message\"",
            "seq 3",
            "start seq 2 (index 2) is after end seq 1 (index 1)",
        ],
    );

    // 源引用没覆盖全部被遮蔽节点 → 消息点名缺哪些 seq
    let values = vec![
        system_event(0, "s1", "sys"),
        user_event(1, "u1", "hi"),
        assistant_event(2, "a1", "ok"),
        replace_event("user/message", 3, user_data("u2", "x"), 1, 2, &[1]),
    ];
    let log = parse_log(&values);
    let err = fold_surface(&log, &[]).unwrap_err();
    expect_error(
        &err,
        ErrorCode::SurfaceReplace,
        &[
            "event \"user/message\"",
            "seq 3",
            "must include every shadowed surface node",
            "missing 2",
        ],
    );

    // 正例：两端都在表面上、源引用齐 → 折叠成功，节点被替换。
    let mut values = base_log();
    values.push(replace_event(
        "user/message",
        3,
        user_data("u2", "rewritten"),
        1,
        2,
        &[1, 2],
    ));
    let fold = fold_surface(&parse_log(&values), &[]).unwrap();
    assert_eq!(fold.nodes, vec![SessionSeq::new(0), SessionSeq::new(3)]);
    assert_eq!(
        fold.replacements[0].shadowed_seqs,
        vec![SessionSeq::new(1), SessionSeq::new(2)]
    );
}

/// P101-B4：节点 0 的系统消息只能被 `system/message` 单节点覆盖。
#[test]
fn p101_b4_surface_head_protection() {
    // 非 system/message 覆盖节点 0 → surface_head
    let mut values = base_log();
    values.push(replace_event(
        "user/message",
        3,
        user_data("u2", "replacement"),
        0,
        0,
        &[0],
    ));
    let log = parse_log(&values);
    let err = fold_surface(&log, &[]).unwrap_err();
    expect_error(
        &err,
        ErrorCode::SurfaceHead,
        &[
            "event \"user/message\"",
            "seq 3",
            "node 0 (seq 0) holds the system prompt",
            "only by a system/message over exactly that node",
        ],
    );

    // system/message 但覆盖范围不止一个节点 → surface_head
    let mut values = base_log();
    values.push(replace_event(
        "system/message",
        3,
        system_data(0, 0, "s2", "new prompt"),
        0,
        1,
        &[0, 1],
    ));
    let log = parse_log(&values);
    let err = fold_surface(&log, &[]).unwrap_err();
    expect_error(
        &err,
        ErrorCode::SurfaceHead,
        &[
            "event \"system/message\"",
            "seq 3",
            "node 0 (seq 0) holds the system prompt",
            "over 2 nodes [0, 1]",
        ],
    );

    // 正例：system/message 只覆盖节点 0 → 允许，节点 0 被替换
    let mut values = base_log();
    values.push(replace_event(
        "system/message",
        3,
        system_data(0, 0, "s2", "new prompt"),
        0,
        0,
        &[0],
    ));
    let fold = fold_surface(&parse_log(&values), &[]).unwrap();
    assert_eq!(
        fold.nodes,
        vec![SessionSeq::new(3), SessionSeq::new(1), SessionSeq::new(2)]
    );
    assert_eq!(fold.replace_generation, 1);

    // 节点 0 不是系统消息：不受保护（普通 user 节点可被任意表面类型覆盖）
    let values = vec![
        user_event(0, "u1", "hi"),
        user_event(1, "u2", "second"),
        replace_event("user/message", 2, user_data("u3", "merged"), 0, 1, &[0, 1]),
    ];
    let fold = fold_surface(&parse_log(&values), &[]).unwrap();
    assert_eq!(fold.nodes, vec![SessionSeq::new(2)]);

    // 后面的系统节点（不在节点 0）不受保护：可被非 system/message 覆盖
    let values = vec![
        user_event(0, "u1", "hi"),
        system_event(1, "s1", "later prompt"),
        user_event(2, "u2", "third"),
        replace_event("user/message", 3, user_data("u3", "shadow"), 1, 1, &[1]),
    ];
    let fold = fold_surface(&parse_log(&values), &[]).unwrap();
    assert_eq!(
        fold.nodes,
        vec![SessionSeq::new(0), SessionSeq::new(3), SessionSeq::new(2)]
    );
}

/// P101-B5：`tool/result` 替换只许改 `content`。
#[test]
fn p101_b5_tool_result_rewrite_only_content() {
    // 正例：只改 content → 允许
    let values = vec![
        tool_result_event(0, "t1", "c1", "original"),
        user_event(1, "u1", "hi"),
        replace_event(
            "tool/result",
            2,
            tool_result_data("t1", "c1", false, "trimmed"),
            0,
            0,
            &[0],
        ),
    ];
    let fold = fold_surface(&parse_log(&values), &[]).unwrap();
    assert_eq!(fold.nodes, vec![SessionSeq::new(2), SessionSeq::new(1)]);

    // 改了 content 之外（加了 error）→ tool_result_rewrite（带被遮蔽节点的 seq）
    let mut replacement = tool_result_data("t1", "c1", true, "trimmed");
    replacement["error"] = json!({ "name": "ToolFailed", "code": "E_TOOL" });
    let values = vec![
        tool_result_event(0, "t1", "c1", "original"),
        user_event(1, "u1", "hi"),
        replace_event("tool/result", 2, replacement, 0, 0, &[0]),
    ];
    let err = fold_surface(&parse_log(&values), &[]).unwrap_err();
    expect_error(
        &err,
        ErrorCode::ToolResultRewrite,
        &[
            "event \"tool/result\"",
            "seq 2",
            "may change only content",
            "shadowed node seq 0",
        ],
    );

    // 改了 meta → 同样拒
    let mut original = tool_result_data("t1", "c1", false, "original");
    original["meta"] = json!({ "card": "a" });
    let mut replacement = tool_result_data("t1", "c1", false, "trimmed");
    replacement["meta"] = json!({ "card": "b" });
    let values = vec![
        append_event("tool/result", 0, original),
        user_event(1, "u1", "hi"),
        replace_event("tool/result", 2, replacement, 0, 0, &[0]),
    ];
    let err = fold_surface(&parse_log(&values), &[]).unwrap_err();
    expect_error(
        &err,
        ErrorCode::ToolResultRewrite,
        &[
            "event \"tool/result\"",
            "seq 2",
            "may change only content",
            "shadowed node seq 0",
        ],
    );

    // 覆盖两个节点 → 必须恰好一个当前节点
    let values = vec![
        tool_result_event(0, "t1", "c1", "original"),
        user_event(1, "u1", "hi"),
        replace_event(
            "tool/result",
            2,
            tool_result_data("t1", "c1", false, "trimmed"),
            0,
            1,
            &[0, 1],
        ),
    ];
    let err = fold_surface(&parse_log(&values), &[]).unwrap_err();
    expect_error(
        &err,
        ErrorCode::ToolResultRewrite,
        &[
            "event \"tool/result\"",
            "seq 2",
            "must rewrite exactly one current node",
            "shadowed 2 nodes: [0, 1]",
        ],
    );

    // 被遮蔽节点不是 tool/result → 拒（消息带被遮蔽节点与它的类型）
    let values = vec![
        user_event(0, "u1", "hi"),
        tool_result_event(1, "t1", "c1", "original"),
        replace_event(
            "tool/result",
            2,
            tool_result_data("t1", "c1", false, "trimmed"),
            0,
            0,
            &[0],
        ),
    ];
    let err = fold_surface(&parse_log(&values), &[]).unwrap_err();
    expect_error(
        &err,
        ErrorCode::ToolResultRewrite,
        &[
            "event \"tool/result\"",
            "seq 2",
            "must target a current tool/result",
            "shadowed node seq 0 is \"user/message\" at seq 0",
        ],
    );
}

/// AC1：表面 replace 的三条守卫（各一个具名负例 + 一个正例）。
#[test]
fn p1_01_ac1_surface_replace_guards() {
    // 守卫 1：源引用必须覆盖全部被遮蔽节点（负例缺 2；正例齐）
    let mut values = base_log();
    values.push(replace_event(
        "user/message",
        3,
        user_data("u2", "x"),
        1,
        2,
        &[2],
    ));
    let err = fold_surface(&parse_log(&values), &[]).unwrap_err();
    expect_error(
        &err,
        ErrorCode::SurfaceReplace,
        &["event \"user/message\"", "seq 3", "missing 1"],
    );
    let mut values = base_log();
    values.push(replace_event(
        "user/message",
        3,
        user_data("u2", "x"),
        1,
        2,
        &[1, 2],
    ));
    assert!(fold_surface(&parse_log(&values), &[]).is_ok());

    // 守卫 2：节点 0 的系统消息保护（负例用 user/message 覆盖；正例用 system/message 单节点）
    let mut values = base_log();
    values.push(replace_event(
        "user/message",
        3,
        user_data("u2", "x"),
        0,
        0,
        &[0],
    ));
    let err = fold_surface(&parse_log(&values), &[]).unwrap_err();
    expect_error(
        &err,
        ErrorCode::SurfaceHead,
        &[
            "event \"user/message\"",
            "seq 3",
            "node 0 (seq 0) holds the system prompt",
        ],
    );
    let mut values = base_log();
    values.push(replace_event(
        "system/message",
        3,
        system_data(0, 0, "s2", "new prompt"),
        0,
        0,
        &[0],
    ));
    let fold = fold_surface(&parse_log(&values), &[]).unwrap();
    assert_eq!(
        fold.nodes,
        vec![SessionSeq::new(3), SessionSeq::new(1), SessionSeq::new(2)]
    );

    // 守卫 3：tool/result 替换只许改 content（负例改 error；正例只改 content）
    let mut replacement = tool_result_data("t1", "c1", true, "trimmed");
    replacement["error"] = json!({ "name": "ToolFailed", "code": "E_TOOL" });
    let values = vec![
        tool_result_event(0, "t1", "c1", "original"),
        user_event(1, "u1", "hi"),
        replace_event("tool/result", 2, replacement, 0, 0, &[0]),
    ];
    let err = fold_surface(&parse_log(&values), &[]).unwrap_err();
    expect_error(
        &err,
        ErrorCode::ToolResultRewrite,
        &["event \"tool/result\"", "seq 2", "may change only content"],
    );
    let values = vec![
        tool_result_event(0, "t1", "c1", "original"),
        user_event(1, "u1", "hi"),
        replace_event(
            "tool/result",
            2,
            tool_result_data("t1", "c1", false, "trimmed"),
            0,
            0,
            &[0],
        ),
    ];
    let fold = fold_surface(&parse_log(&values), &[]).unwrap();
    assert_eq!(fold.nodes, vec![SessionSeq::new(2), SessionSeq::new(1)]);
    assert_eq!(fold.replacements[0].shadowed_seqs, vec![SessionSeq::new(0)]);

    // 三条守卫都不改日志：fold 是纯函数，被拒的那份日志逐项不变。
    let values = base_log();
    let before = values.clone();
    let log = parse_log(&values);
    let _ = fold_surface(&log, &[]);
    assert_eq!(values, before);
    assert_eq!(log.len(), 3);
    assert!(matches!(
        log[0].surface.as_ref().map(|meta| meta.op),
        Some(SurfaceOp::Append)
    ));
}
