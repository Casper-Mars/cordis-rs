//! P1-02 / T2 · P102-B22：v4 关系账本全量（方案 §5.10，D-P1-02-09）：turn / step、tool 生命周期、表面替换、
//! developer / system、PTC、llm/retry、compaction、command / title、catalog 去重；「不完整的尾」不判错。
//!
//! 逐类违例各一条负例（码 `session.log_corrupt`，消息前缀 `v4 relationship ledger:`；`developer/message`
//! 的 `headerSeq` 沿用 P1-01 的 `session.developer_header`），加开着的 turn / step 等正例。

mod support;

use dsh_core::error::{DshError, ErrorCode};
use dsh_core::session::SessionEvent;
use dsh_core::session_persistence_jsonl::relationships::assert_released_v4_relationships;
use serde_json::{json, Value};
use std::path::Path;
use support::{append_event, envelope, parse_log};

/// 账本拒绝消息里的位置（§6.6 的三要素：路径 + 事件 seq + 规则）。
const LEDGER_PATH: &str = "/var/lib/dsh/sessions/--dsh-workspace--/s-ledger/session.v4.jsonl";

fn accept(log: &[Value]) -> Result<(), DshError> {
    let events: Vec<SessionEvent> = parse_log(log);
    assert_released_v4_relationships(&events, Path::new(LEDGER_PATH))
}

/// 账本负例的统一断言：码 + 路径 + 违规事件的 seq + 规则片段。
///
/// 本文件的负例都把「触发拒绝的那条事件」放在日志末尾，所以期望的 seq 恒等于 `日志长度 - 1`；
/// 消息里必须是它（缺位置或位置指错都红）。
fn expects_refusal(log: &[Value], code: ErrorCode, fragments: &[&str]) {
    let err = accept(log).expect_err("the ledger must refuse this log");
    assert_eq!(err.code(), code, "wrong error code for: {err}");
    let seq = log.len().saturating_sub(1);
    let mut expected: Vec<String> = vec![LEDGER_PATH.to_string(), format!("seq {seq}")];
    expected.extend(fragments.iter().map(|fragment| fragment.to_string()));
    for fragment in &expected {
        assert!(
            err.message().contains(fragment.as_str()),
            "error message {:?} must contain {:?}",
            err.message(),
            fragment
        );
    }
}

fn expects_ledger_refusal(log: &[Value], fragments: &[&str]) {
    expects_refusal(log, ErrorCode::LogCorrupt, fragments);
}

fn user(seq: u64, id: &str) -> Value {
    support::user_event(seq, id, "hello")
}

fn turn_start(seq: u64, turn: u64) -> Value {
    envelope("turn/start", seq, json!({ "turn": turn }))
}

fn turn_end(seq: u64, turn: u64) -> Value {
    envelope(
        "turn/end",
        seq,
        json!({ "turn": turn, "reason": { "kind": "completed" } }),
    )
}

fn step_start(seq: u64, turn: u64, step: u64) -> Value {
    envelope("step/start", seq, json!({ "turn": turn, "step": step }))
}

fn step_end(seq: u64, turn: u64, step: u64) -> Value {
    envelope("step/end", seq, json!({ "turn": turn, "step": step }))
}

fn assistant_data(turn: u64, step: u64, id: &str, content: Value) -> Value {
    json!({
        "turn": turn,
        "step": step,
        "message": {
            "id": id,
            "role": "assistant",
            "content": content,
            "source": { "kind": "model", "provider": "p", "model": "m" }
        },
        "stream": []
    })
}

fn tool_call_block(id: &str, name: &str, arguments: &str) -> Value {
    json!({ "type": "tool-call", "id": id, "name": name, "arguments": arguments })
}

fn tool_call(seq: u64, turn: u64, step: u64, call_id: &str, name: &str, arguments: &str) -> Value {
    envelope(
        "tool/call",
        seq,
        json!({ "turn": turn, "step": step, "callId": call_id, "name": name, "arguments": arguments }),
    )
}

fn tool_result(seq: u64, turn: u64, step: u64, id: &str, call_id: &str, text: &str) -> Value {
    append_event(
        "tool/result",
        seq,
        json!({
            "turn": turn,
            "step": step,
            "message": {
                "id": id,
                "role": "tool",
                "content": [{ "type": "text", "text": text }],
                "source": { "kind": "tool", "callId": call_id },
                "toolCallId": call_id
            }
        }),
    )
}

/// 开着的尾（turn / step 都没关）**不判错**：它正是崩溃恢复的输入（§5.10）。
fn an_open_turn_and_step_tail_is_allowed() {
    assert!(accept(&[user(0, "m-0"), turn_start(1, 1), step_start(2, 1, 1)]).is_ok());
    assert!(accept(&[user(0, "m-0"), turn_start(1, 1)]).is_ok());
    assert!(accept(&[user(0, "m-0")]).is_ok());
    assert!(
        accept(&[]).is_ok(),
        "an empty log has no relationship to break"
    );
    // 一个完整 turn（含 tool 生命周期收口 + 表面 append）。
    let complete = vec![
        user(0, "m-0"),
        turn_start(1, 1),
        step_start(2, 1, 1),
        append_event(
            "assistant/message",
            3,
            assistant_data(
                1,
                1,
                "a-1",
                json!([tool_call_block("call-1", "read", "{}")]),
            ),
        ),
        tool_call(4, 1, 1, "call-1", "read", "{}"),
        tool_result(5, 1, 1, "r-1", "call-1", "done"),
        step_end(6, 1, 1),
        turn_end(7, 1),
    ];
    assert!(accept(&complete).is_ok());
}

/// turn / step 的开合与编号：`turn/end` 无开着 turn、`step/start` 跳号、step 事件落在 step 外。
fn turn_and_step_relationships_are_refused() {
    expects_ledger_refusal(
        &[user(0, "m-0"), turn_end(1, 1)],
        &["turn/end does not match the open turn with no open step"],
    );
    expects_ledger_refusal(
        &[user(0, "m-0"), turn_start(1, 1), step_start(2, 1, 2)],
        &["step/start does not match the open turn and next step"],
    );
    expects_ledger_refusal(
        &[
            user(0, "m-0"),
            turn_start(1, 1),
            envelope(
                "assistant/attempt",
                2,
                json!({ "turn": 1, "step": 1, "stream": [] }),
            ),
        ],
        &["assistant/attempt does not match an open turn and step"],
    );
    expects_ledger_refusal(
        &[
            user(0, "m-0"),
            turn_start(1, 1),
            step_start(2, 1, 1),
            step_end(3, 1, 1),
            turn_end(4, 2),
        ],
        &["turn/end does not match the open turn with no open step"],
    );
    expects_ledger_refusal(
        &[user(0, "m-0"), turn_start(1, 2)],
        &["turn/start does not open the expected turn"],
    );
}

/// tool 生命周期：未收口、无生命周期、重复广告 id、不是精确的 TOOL_NOT_STARTED 修补。
fn tool_lifecycle_relationships_are_refused() {
    expects_ledger_refusal(
        &[
            user(0, "m-0"),
            turn_start(1, 1),
            step_start(2, 1, 1),
            append_event(
                "assistant/message",
                3,
                assistant_data(
                    1,
                    1,
                    "a-1",
                    json!([tool_call_block("call-1", "read", "{}")]),
                ),
            ),
            step_end(4, 1, 1),
        ],
        &["step/end leaves unresolved tool call call-1"],
    );
    expects_ledger_refusal(
        &[
            user(0, "m-0"),
            turn_start(1, 1),
            step_start(2, 1, 1),
            tool_call(3, 1, 1, "call-9", "read", "{}"),
        ],
        &["tool/call call-9 has no advertised tool lifecycle"],
    );
    expects_ledger_refusal(
        &[
            user(0, "m-0"),
            turn_start(1, 1),
            step_start(2, 1, 1),
            append_event(
                "assistant/message",
                3,
                assistant_data(
                    1,
                    1,
                    "a-1",
                    json!([
                        tool_call_block("call-1", "read", "{}"),
                        tool_call_block("call-1", "read", "{}")
                    ]),
                ),
            ),
        ],
        &["assistant/message repeats advertised tool call call-1"],
    );
    expects_ledger_refusal(
        &[
            user(0, "m-0"),
            turn_start(1, 1),
            step_start(2, 1, 1),
            append_event(
                "assistant/message",
                3,
                assistant_data(
                    1,
                    1,
                    "a-1",
                    json!([tool_call_block("call-1", "read", "{}")]),
                ),
            ),
            tool_result(4, 1, 1, "r-1", "call-1", "done"),
        ],
        &["tool/result call-1 is not the exact TOOL_NOT_STARTED repair"],
    );
    expects_ledger_refusal(
        &[
            user(0, "m-0"),
            turn_start(1, 1),
            step_start(2, 1, 1),
            append_event(
                "assistant/message",
                3,
                assistant_data(
                    1,
                    1,
                    "a-1",
                    json!([tool_call_block("call-1", "read", "{}")]),
                ),
            ),
            tool_call(4, 1, 1, "call-1", "write", "{}"),
        ],
        &["tool/call call-1 does not match one advertised tool call"],
    );
}

/// 表面替换：区间不在当前表面、源引用漏节点、掩掉保护的系统头、system/message 需要 0 号面头。
fn surface_replacement_relationships_are_refused() {
    let replacement = |seq: u64, start: u64, end: u64, sources: Value, data: Value| {
        let mut value = envelope("user/message", seq, data);
        value["surfaceOp"] = json!({ "op": "replace", "startSeq": start, "endSeq": end });
        value["sourceEventSeqs"] = sources;
        value
    };
    expects_ledger_refusal(
        &[
            user(0, "m-0"),
            turn_start(1, 1),
            step_start(2, 1, 1),
            replacement(3, 0, 2, json!([0, 2]), support::user_data("m-1", "x")),
        ],
        &["replacement range is not on the current surface"],
    );
    expects_ledger_refusal(
        &[
            user(0, "m-0"),
            user(1, "m-1"),
            replacement(2, 0, 1, json!([0]), support::user_data("m-2", "x")),
        ],
        &["replacement sourceEventSeqs omit a shadowed surface node"],
    );
    let system_first = append_event(
        "system/message",
        2,
        support::system_data(1, 1, "s-1", "prompt"),
    );
    expects_ledger_refusal(
        &[
            turn_start(0, 1),
            step_start(1, 1, 1),
            system_first.clone(),
            user(3, "m-0"),
            replacement(4, 2, 2, json!([2]), support::user_data("m-1", "x")),
        ],
        &["surface replacement cannot shadow the protected system head"],
    );
    expects_ledger_refusal(
        &[
            user(0, "m-0"),
            turn_start(1, 1),
            step_start(2, 1, 1),
            append_event(
                "system/message",
                3,
                support::system_data(1, 1, "s-1", "prompt"),
            ),
        ],
        &["system/message requires a protected first surface head"],
    );
}

/// developer / system：`headerSeq` 必须指向更早的 `request/header`（沿用 P1-01 的 `developer_header`）。
fn developer_header_relationships_are_refused() {
    let blocks = json!([{ "type": "tool-addition", "toolName": "read" }]);
    expects_refusal(
        &[
            turn_start(0, 1),
            step_start(1, 1, 1),
            append_event(
                "developer/message",
                2,
                support::developer_data(1, 1, "d-1", blocks.clone(), Some(0)),
            ),
        ],
        ErrorCode::DeveloperHeader,
        &[
            "developer/message at seq 2",
            "must reference an earlier request/header",
            "turn/start",
        ],
    );
    // 正例：`headerSeq` 指向真正的 `request/header`，且工具定义完整。
    let header = json!({
        "header": {
            "config": { "provider": "p", "model": "m" },
            "tools": [{ "name": "read", "description": "read a file", "parameters": { "type": "object" } }]
        },
        "reason": "initial"
    });
    assert!(accept(&[
        turn_start(0, 1),
        step_start(1, 1, 1),
        envelope("request/header", 2, header),
        append_event(
            "developer/message",
            3,
            support::developer_data(1, 1, "d-1", blocks, Some(2)),
        ),
    ])
    .is_ok());
}

/// PTC dispatch：没有唯一 start、重复 start、settle 与 start 不一致。
fn ptc_dispatch_relationships_are_refused() {
    let dispatch = |seq: u64, sub: &str, root: &str, parent: &str, name: &str| {
        envelope(
            "tool/ptc-dispatch",
            seq,
            json!({ "subCallId": sub, "rootCallId": root, "parentCallId": parent, "name": name, "arguments": "{}" }),
        )
    };
    let start = |seq: u64, sub: &str, root: &str, parent: &str, name: &str| {
        envelope(
            "tool/ptc-dispatch-start",
            seq,
            json!({ "subCallId": sub, "rootCallId": root, "parentCallId": parent, "name": name, "arguments": "{}" }),
        )
    };
    expects_ledger_refusal(
        &[
            turn_start(0, 1),
            dispatch(1, "sub-1", "root-1", "root-1", "read"),
        ],
        &["PTC dispatch has no unique start"],
    );
    expects_ledger_refusal(
        &[
            turn_start(0, 1),
            start(1, "sub-1", "root-1", "root-1", "read"),
            start(2, "sub-1", "root-1", "root-1", "read"),
        ],
        &["PTC dispatch repeats subCallId"],
    );
    expects_ledger_refusal(
        &[
            turn_start(0, 1),
            start(1, "sub-1", "root-1", "root-1", "read"),
            dispatch(2, "sub-1", "root-1", "root-1", "write"),
        ],
        &["PTC dispatch does not match its start"],
    );
    expects_ledger_refusal(
        &[
            turn_start(0, 1),
            start(1, "sub-2", "root-1", "sub-9", "read"),
        ],
        &["PTC parentCallId does not belong to rootCallId"],
    );
    assert!(accept(&[
        turn_start(0, 1),
        start(1, "sub-1", "root-1", "root-1", "read"),
        dispatch(2, "sub-1", "root-1", "root-1", "read"),
    ])
    .is_ok());
}

/// llm/retry：attempt 序号必须连续、provider 与开着的 header 一致、`retry-started` 要有排程。
fn llm_retry_relationships_are_refused() {
    let retry = |seq: u64, retry_id: &str, attempt: u64, provider: &str| {
        envelope(
            "llm/retry",
            seq,
            json!({
                "retryId": retry_id, "retry": attempt, "provider": provider,
                "policyKey": "k", "turn": 1, "step": 1
            }),
        )
    };
    let open_step = |with_header: bool| {
        let mut log = vec![user(0, "m-0"), turn_start(1, 1), step_start(2, 1, 1)];
        if with_header {
            log.push(envelope(
                "request/header",
                3,
                support::request_header_data("p", "m"),
            ));
        }
        log
    };
    let mut log = open_step(true);
    log.push(retry(4, "r-1", 2, "p"));
    expects_ledger_refusal(&log, &["llm/retry skips its policy attempt sequence"]);

    let mut log = open_step(true);
    log.push(retry(4, "r-1", 1, "other"));
    expects_ledger_refusal(
        &log,
        &["llm/retry provider does not match the open request/header"],
    );

    let mut log = open_step(false);
    log.push(envelope(
        "llm/retry-started",
        3,
        json!({ "retryId": "r-1", "retry": 1, "turn": 1, "step": 1 }),
    ));
    expects_ledger_refusal(
        &log,
        &["llm/retry-started pairs no prior scheduled attempt"],
    );

    // 正例：排程 + 起跑 + 下一条 attempt 连续。
    let mut log = open_step(true);
    log.push(retry(4, "r-1", 1, "p"));
    log.push(envelope(
        "llm/retry-started",
        5,
        json!({ "retryId": "r-1", "retry": 1, "turn": 1, "step": 1 }),
    ));
    log.push(retry(6, "r-1", 2, "p"));
    assert!(accept(&log).is_ok());
}

/// compaction：重叠、重复 summary、无 summary 的成功 end、`shadowedSeqs` 不是一段当前表面、跨开着 compaction。
fn compaction_relationships_are_refused() {
    let start = |seq: u64, id: &str| {
        envelope(
            "compaction/start",
            seq,
            json!({ "compactionId": id, "sourceCommandId": "cmd-1", "turn": 1 }),
        )
    };
    let summary = |seq: u64| {
        envelope(
            "compaction/summary",
            seq,
            json!({
                "compactionId": "c-1", "sourceCommandId": "cmd-1", "turn": 1,
                "shadowedRange": { "start": 0, "end": 0 }, "shadowedSeqs": [0]
            }),
        )
    };
    expects_ledger_refusal(
        &[
            user(0, "m-0"),
            turn_start(1, 1),
            start(2, "c-1"),
            start(3, "c-2"),
        ],
        &["compaction/start overlaps an open compaction"],
    );
    expects_ledger_refusal(
        &[
            user(0, "m-0"),
            turn_start(1, 1),
            start(2, "c-1"),
            summary(3),
            summary(4),
        ],
        &["compaction/summary repeats"],
    );
    expects_ledger_refusal(
        &[
            user(0, "m-0"),
            turn_start(1, 1),
            start(2, "c-1"),
            envelope(
                "compaction/end",
                3,
                json!({ "compactionId": "c-1", "sourceCommandId": "cmd-1", "turn": 1 }),
            ),
        ],
        &["successful compaction/end requires one summary"],
    );
    expects_ledger_refusal(
        &[
            user(0, "m-0"),
            turn_start(1, 1),
            start(2, "c-1"),
            envelope(
                "compaction/prune",
                3,
                json!({
                    "compactionId": "c-1", "sourceCommandId": "cmd-1", "turn": 1,
                    "shadowedRange": { "start": 0, "end": 0 }, "shadowedSeqs": [0, 1]
                }),
            ),
        ],
        &["compaction/prune shadowedSeqs do not name an exact current surface span"],
    );
    expects_ledger_refusal(
        &[
            user(0, "m-0"),
            turn_start(1, 1),
            start(2, "c-1"),
            turn_end(3, 1),
        ],
        &["turn/end crosses an open compaction"],
    );
    // 负例（strict turn 归属）：`turn: null` 开着的 compaction 只认字面的 `null`；
    // `"x"` 这类别的值 / 缺字段都必须拒（TS 的 `data['turn'] !== current.turn`）。
    let null_compaction = |seq: u64, kind: &str, turn: Value| {
        envelope(
            kind,
            seq,
            json!({
                "compactionId": "c-1", "sourceCommandId": "cmd-1", "turn": turn,
                "shadowedRange": { "start": 0, "end": 0 }, "shadowedSeqs": [0]
            }),
        )
    };
    expects_ledger_refusal(
        &[
            user(0, "m-0"),
            null_compaction(1, "compaction/start", json!(null)),
            null_compaction(2, "compaction/summary", json!(null)),
            null_compaction(3, "compaction/end", json!("x")),
        ],
        &["compaction/end changes its owner turn"],
    );
    expects_ledger_refusal(
        &[
            user(0, "m-0"),
            null_compaction(1, "compaction/start", json!(null)),
            null_compaction(2, "compaction/summary", json!(null)),
            envelope(
                "compaction/end",
                3,
                json!({ "compactionId": "c-1", "sourceCommandId": "cmd-1" }),
            ),
        ],
        &["compaction/end changes its owner turn"],
    );
    // 正例：`turn: null` 的 compaction 一路写 `null`（turn 外开着的 compaction 形态）。
    assert!(accept(&[
        user(0, "m-0"),
        null_compaction(1, "compaction/start", json!(null)),
        null_compaction(2, "compaction/summary", json!(null)),
        null_compaction(3, "compaction/end", json!(null)),
    ])
    .is_ok());
    // 正例：开始 → summary → 成功 end。
    assert!(accept(&[
        user(0, "m-0"),
        turn_start(1, 1),
        start(2, "c-1"),
        summary(3),
        envelope(
            "compaction/end",
            4,
            json!({ "compactionId": "c-1", "sourceCommandId": "cmd-1", "turn": 1 }),
        ),
    ])
    .is_ok());
}

/// command / title：`command/done` 无 `command/run`、重复 `commandId`、`session/title` 的 `messageSeqs` 规则。
fn command_and_title_relationships_are_refused() {
    expects_ledger_refusal(
        &[
            user(0, "m-0"),
            turn_start(1, 1),
            envelope(
                "command/done",
                2,
                json!({ "commandId": "cmd-1", "kind": "success" }),
            ),
        ],
        &["command/done has no prior command/run"],
    );
    expects_ledger_refusal(
        &[
            user(0, "m-0"),
            turn_start(1, 1),
            envelope("command/run", 2, json!({ "commandId": "cmd-1" })),
            envelope("command/run", 3, json!({ "commandId": "cmd-1" })),
        ],
        &["command/run repeats commandId cmd-1"],
    );
    expects_ledger_refusal(
        &[
            user(0, "m-0"),
            turn_start(1, 1),
            envelope(
                "session/title",
                2,
                json!({ "title": "t", "messageSeqs": [0], "source": { "kind": "user" } }),
            ),
        ],
        &["session/title messageSeqs must be empty exactly for a user title"],
    );
    expects_ledger_refusal(
        &[
            user(0, "m-0"),
            turn_start(1, 1),
            envelope(
                "session/title",
                2,
                json!({ "title": "t", "messageSeqs": [1], "source": { "kind": "model" } }),
            ),
        ],
        &[
            "must cite distinct earlier human user/message events",
            "seq 1",
        ],
    );
    // 正例：user 标题的空引用 + LLM 标题引用真正的用户消息。
    assert!(accept(&[
        user(0, "m-0"),
        turn_start(1, 1),
        envelope(
            "session/title",
            2,
            json!({ "title": "t", "messageSeqs": [], "source": { "kind": "user" } }),
        ),
        envelope(
            "session/title-llm-request",
            3,
            json!({
                "messageSeqs": [0],
                "messages": [{
                    "role": "user",
                    "content": [{ "type": "text", "text": "t" }],
                    "source": { "kind": "dsh-session-title-llm" }
                }]
            }),
        ),
    ])
    .is_ok());
}

/// catalog 去重只覆盖**当前世代**（继承前缀里的重复不算）；重复的 childId / name 各一条负例。
fn duplicate_catalog_entries_are_refused() {
    let catalog = |seq: u64, data: Value| envelope("subagent/catalog", seq, data);
    expects_ledger_refusal(
        &[
            user(0, "m-0"),
            turn_start(1, 1),
            catalog(
                2,
                json!({ "version": 0, "childId": "c-1", "childCreatedAt": 1, "mode": "one-shot", "label": "A" }),
            ),
            catalog(
                3,
                json!({ "version": 0, "childId": "c-1", "childCreatedAt": 2, "mode": "one-shot" }),
            ),
        ],
        &["duplicate catalog child c-1"],
    );
    expects_ledger_refusal(
        &[
            user(0, "m-0"),
            turn_start(1, 1),
            catalog(
                2,
                json!({ "version": 3, "childId": "c-1", "childCreatedAt": 1, "mode": "external", "name": "alpha" }),
            ),
            catalog(
                3,
                json!({ "version": 3, "childId": "c-2", "childCreatedAt": 2, "mode": "external", "name": "alpha" }),
            ),
        ],
        &["duplicate catalog child name alpha"],
    );
    // 继承前缀里的重复不算（切点之前的 catalog 不在去重范围）。
    assert!(accept(&[
        catalog(
            0,
            json!({ "version": 0, "childId": "c-1", "childCreatedAt": 1, "mode": "one-shot" }),
        ),
        catalog(
            1,
            json!({ "version": 0, "childId": "c-1", "childCreatedAt": 2, "mode": "one-shot" }),
        ),
        envelope("session/end-seed", 2, json!({ "inherited": true })),
    ])
    .is_ok());
}

/// P102-B22 的具名用例（docs/parity-p1.md §9 的 P102 组编号）：逐条跑本文件的分项断言
/// （分项函数留着，红了能直接点名是哪一段）。
#[test]
fn p102_b22_v4_relationship_ledger() {
    an_open_turn_and_step_tail_is_allowed();
    turn_and_step_relationships_are_refused();
    tool_lifecycle_relationships_are_refused();
    surface_replacement_relationships_are_refused();
    developer_header_relationships_are_refused();
    ptc_dispatch_relationships_are_refused();
    llm_retry_relationships_are_refused();
    compaction_relationships_are_refused();
    command_and_title_relationships_are_refused();
    duplicate_catalog_entries_are_refused();
}
