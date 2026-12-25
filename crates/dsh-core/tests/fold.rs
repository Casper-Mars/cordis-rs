//! P101-B15 与 AC1（表面折叠纯函数半边）：append / replace / 投影三态与两代计数。

mod support;

use std::rc::Rc;

use dsh_core::error::ErrorCode;
use dsh_core::session::{
    derive_messages, fold_surface, SessionMessageProjection, SessionSeq, SurfaceOp,
};
use serde_json::json;
use support::*;

/// P101-B15：全日志折叠 —— append / replace / 投影三态与两代计数。
#[test]
fn p101_b15_fold_surface() {
    // (a) 只有 append：节点按事件顺序，两代计数都是 0。
    let append_only = parse_log(&[
        system_event(0, "s1", "sys"),
        user_event(1, "u1", "hi"),
        assistant_event(2, "a1", "ok"),
    ]);
    let fold = fold_surface(&append_only, &[]).unwrap();
    assert_eq!(
        fold.nodes,
        vec![SessionSeq::new(0), SessionSeq::new(1), SessionSeq::new(2)]
    );
    assert!(fold.replacements.is_empty());
    assert!(fold.projected_messages.is_empty());
    assert_eq!(fold.replace_generation, 0);
    assert_eq!(fold.content_generation, 0);

    // (b) replace：节点表换成本节点；两代计数各 +1；被遮蔽节点仍在日志里。
    let replaced = parse_log(&[
        system_event(0, "s1", "sys"),
        user_event(1, "u1", "hi"),
        assistant_event(2, "a1", "ok"),
        replace_event(
            "user/message",
            3,
            user_data("u2", "rewritten"),
            1,
            2,
            &[1, 2],
        ),
    ]);
    let fold = fold_surface(&replaced, &[]).unwrap();
    assert_eq!(fold.nodes, vec![SessionSeq::new(0), SessionSeq::new(3)]);
    assert_eq!(fold.replace_generation, 1);
    assert_eq!(fold.content_generation, 1);
    assert_eq!(fold.replacements.len(), 1);
    let replacement = &fold.replacements[0];
    assert_eq!(replacement.seq, SessionSeq::new(3));
    assert_eq!(replacement.start, SessionSeq::new(1));
    assert_eq!(replacement.end, SessionSeq::new(2));
    assert_eq!(
        replacement.shadowed_seqs,
        vec![SessionSeq::new(1), SessionSeq::new(2)],
        "实际遮蔽的节点由折叠当场算出"
    );
    assert_eq!(replaced.len(), 4, "被遮蔽的节点仍在日志里（日志只增）");
    assert_eq!(replaced[1].type_name(), "user/message");

    // (c) 投影三态：注册了 → 调并让 content_generation +1；需要投影却没有注册 → projection_missing。
    let with_offload = parse_log(&[
        user_event(0, "u1", "original"),
        envelope("image/offload", 1, image_offload_data(0, "offloaded")),
    ]);
    let missing = fold_surface(&with_offload, &[]).unwrap_err();
    expect_error(
        &missing,
        ErrorCode::ProjectionMissing,
        &[
            "event \"image/offload\"",
            "seq 1",
            "requires a message projection",
        ],
    );
    let projections: Vec<Rc<dyn SessionMessageProjection>> = vec![Rc::new(OffloadProjection)];
    let fold = fold_surface(&with_offload, &projections).unwrap();
    assert_eq!(fold.nodes, vec![SessionSeq::new(0)], "投影不改节点成员");
    assert_eq!(fold.replace_generation, 0);
    assert_eq!(fold.content_generation, 1, "投影让 content_generation +1");
    assert!(fold.projected_messages.contains_key(&SessionSeq::new(0)));
    let messages = derive_messages(&with_offload, &fold).unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].id.as_str(), "u1");

    // (d) 仅日志事件不进节点表、不动两代计数。
    let log_only = parse_log(&[
        envelope("turn/start", 0, json!({ "turn": 0 })),
        envelope("request/header", 1, request_header_data("p", "m")),
        envelope("step/start", 2, json!({ "turn": 0, "step": 0 })),
        envelope(
            "assistant/attempt",
            3,
            json!({ "turn": 0, "step": 0, "stream": [] }),
        ),
        envelope("request/context", 4, request_context_data()),
        user_event(5, "u1", "hi"),
    ]);
    let fold = fold_surface(&log_only, &[]).unwrap();
    assert_eq!(fold.nodes, vec![SessionSeq::new(5)]);
    assert_eq!(fold.replace_generation, 0);
    assert_eq!(fold.content_generation, 0);

    // (e) 日志 seq 不连续 → fold 自己判 seq_gap（不等下标）。
    let duplicate = vec![append_only[0].clone(), append_only[0].clone()];
    let err = fold_surface(&duplicate, &[]).unwrap_err();
    expect_error(
        &err,
        ErrorCode::SeqGap,
        &[
            "event \"system/message\"",
            "index 1",
            "has seq 0 (expected 1)",
        ],
    );
}

/// AC1：表面折叠的 append / replace 与派生一致（附录 C.1 / C.2）。
#[test]
fn p1_01_ac1_surface_fold_append_and_replace() {
    // append：普通追加不改变 content_generation。
    let mut log = parse_log(&[
        system_event(0, "s1", "sys"),
        user_event(1, "u1", "hi"),
        assistant_event(2, "a1", "ok"),
    ]);
    let fold = fold_surface(&log, &[]).unwrap();
    assert_eq!(fold.content_generation, 0);
    assert_eq!(
        fold.nodes,
        vec![SessionSeq::new(0), SessionSeq::new(1), SessionSeq::new(2)]
    );
    let messages = derive_messages(&log, &fold).unwrap();
    let ids: Vec<&str> = messages.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["s1", "u1", "a1"]);

    // replace：遮蔽 1..=2 的新节点落进节点表原位置，派生只剩当前节点。
    log.push(parse(
        &replace_event(
            "user/message",
            3,
            user_data("u2", "rewritten"),
            1,
            2,
            &[1, 2],
        ),
        3,
    ));
    let fold = fold_surface(&log, &[]).unwrap();
    assert_eq!(fold.nodes, vec![SessionSeq::new(0), SessionSeq::new(3)]);
    let messages = derive_messages(&log, &fold).unwrap();
    let ids: Vec<&str> = messages.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["s1", "u2"], "被遮蔽节点的消息不再派生");
    // 派生 == 按当前节点从头投影
    let from_nodes: Vec<String> = fold
        .nodes
        .iter()
        .map(|seq| {
            dsh_core::session::derive_event_message(&log[seq.get() as usize], None)
                .expect("node projects a message")
                .id
                .as_str()
                .to_string()
        })
        .collect();
    let derived_ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
    assert_eq!(derived_ids, from_nodes);
    // 被遮蔽的节点还在日志里（event_at 仍读得到）
    assert_eq!(log[1].type_name(), "user/message");
    assert_eq!(log[2].type_name(), "assistant/message");
    let shadowed = &fold.replacements[0].shadowed_seqs;
    assert_eq!(shadowed, &vec![SessionSeq::new(1), SessionSeq::new(2)]);

    // 再 replace 一次：遮住上一次的替换节点；两代计数各 +1；replacements 记两条。
    log.push(parse(
        &replace_event("user/message", 4, user_data("u3", "final"), 3, 3, &[3]),
        4,
    ));
    let fold = fold_surface(&log, &[]).unwrap();
    assert_eq!(fold.nodes, vec![SessionSeq::new(0), SessionSeq::new(4)]);
    assert_eq!(fold.replace_generation, 2);
    assert_eq!(fold.content_generation, 2);
    assert_eq!(fold.replacements.len(), 2);
    assert_eq!(
        fold.replacements[1].shadowed_seqs,
        vec![SessionSeq::new(3)],
        "第二次 replace 遮住的是上一次的替换节点"
    );
    let messages = derive_messages(&log, &fold).unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[1].id.as_str(), "u3");

    // 表面操作形状：append 与 replace 两种 op 都能从事件上读回来。
    assert_eq!(
        log[0].surface.as_ref().map(|meta| meta.op),
        Some(SurfaceOp::Append)
    );
    assert_eq!(
        log[3].surface.as_ref().map(|meta| meta.op),
        Some(SurfaceOp::Replace {
            start: SessionSeq::new(1),
            end: SessionSeq::new(2)
        })
    );
}
