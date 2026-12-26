//! P1-02 / T5 · P102-B17：崩溃修复 closer（方案 §7.3，TS `repair.ts` 的 `openTurnClosers` /
//! `interruptedTurnClosers`）——顺序（错误 tool/result → `step/end` → `turn/end`）、id
//! （`interrupted-tool-result-<callId>-<seq>`）、错误码（`TOOL_OUTCOME_UNKNOWN` / `TOOL_NOT_STARTED`）、
//! `time` 复用最后一条真实事件、`seq` 连续、`sourceEventSeqs: [callSeq]`；**读打开不写**、**写打开追加**、
//! **再开幂等**；写出去的 closer 过得了关系账本（再读一次能过）。

mod support;

use dsh_core::error::ErrorCode;
use dsh_core::session::{ConstructionMode, SessionId};
use dsh_core::session_data::OpenMode;
use dsh_core::session_persistence_jsonl::layout::JsonlCompression;
use serde_json::Value;
use support::expect_error;
use support::jsonl::{temp_root, write_stored_session};
use support::p102::fixed_header;
use support::runtime::block_on;
use support::t5::{
    assistant_tool_call_envelope, line_count, mount_jsonl, tool_call_envelope, user_envelope,
};
use support::{envelope, TIME};

/// 一份停在开着 turn / step 的日志（模型广告了 `call-1`、`tool/call` 记过：TOOL_OUTCOME_UNKNOWN）。
fn open_turn_started() -> Vec<Value> {
    vec![
        envelope("turn/start", 0, serde_json::json!({ "turn": 1 })),
        envelope("step/start", 1, serde_json::json!({ "turn": 1, "step": 1 })),
        user_envelope(2, "m-2", "hi"),
        assistant_tool_call_envelope(3, 1, 1, "m-3", "call-1"),
        tool_call_envelope(4, 1, 1, "call-1"),
    ]
}

/// 一份停在开着 turn / step、但广告的调用**没记过 `tool/call`** 的日志（TOOL_NOT_STARTED）。
fn open_turn_not_started() -> Vec<Value> {
    vec![
        envelope("turn/start", 0, serde_json::json!({ "turn": 1 })),
        envelope("step/start", 1, serde_json::json!({ "turn": 1, "step": 1 })),
        assistant_tool_call_envelope(2, 1, 1, "m-2", "call-2"),
    ]
}

fn event_text_equals(event: &Value, message_id: &str) -> bool {
    event["data"]["message"]["id"].as_str() == Some(message_id)
}

/// closer：顺序 / id / 错误码 / time 复用；读不写、写追加、再开幂等。
#[test]
fn p102_b17_interrupted_closers() {
    let root = temp_root("b17");
    let stack = mount_jsonl(&root, JsonlCompression::None);

    // ---- 写打开：合成 closer 并落盘 ----
    let started = fixed_header("s-open-started", Some("/work/demo"), false);
    let started_path = write_stored_session(
        &root,
        &started,
        &open_turn_started(),
        JsonlCompression::None,
    );
    assert_eq!(line_count(&started_path), 6, "header + 5 committed events");
    let id = started.id.clone();
    let data = block_on(stack.data.open(&id, OpenMode::Write)).expect("open(Write)");
    assert_eq!(
        data.seq().get(),
        8,
        "5 stored events + 3 synthesized closers"
    );
    let events = block_on(data.read_events(None, None)).expect("read back");
    let values: Vec<Value> = events.iter().map(|event| event.to_json()).collect();
    // 顺序：tool/result → step/end → turn/end。
    assert_eq!(values[5]["type"], "tool/result");
    assert_eq!(values[6]["type"], "step/end");
    assert_eq!(values[7]["type"], "turn/end");
    // id：interrupted-tool-result-<callId>-<seq>（seq 是 closer 自己的 seq）。
    assert!(
        event_text_equals(&values[5], "interrupted-tool-result-call-1-5"),
        "closer id carries the call id and its own seq: {}",
        values[5]
    );
    // 错误码与名字（记过 tool/call → 结果未知）。
    assert_eq!(
        values[5]["data"]["error"]["name"],
        "ToolOutcomeUnknownError"
    );
    assert_eq!(values[5]["data"]["error"]["code"], "TOOL_OUTCOME_UNKNOWN");
    // sourceEventSeqs 指回 tool/call 的 seq。
    assert_eq!(values[5]["sourceEventSeqs"], serde_json::json!([4]));
    assert_eq!(values[5]["surfaceOp"], "append");
    // turn / step 与广告的调用一致。
    assert_eq!(values[5]["data"]["turn"], 1);
    assert_eq!(values[5]["data"]["step"], 1);
    // time 复用最后一条真实事件（不发明未来时间）。
    for (index, value) in values.iter().enumerate().skip(5) {
        assert_eq!(
            value["time"].as_u64(),
            Some(TIME),
            "closer at seq {index} reuses the last real event's time"
        );
    }
    // seq 连续。
    for (index, value) in values.iter().enumerate() {
        assert_eq!(value["seq"].as_u64(), Some(index as u64));
    }
    // turn/end 的 reason 是 interrupted；step/end 的编号与开着的 step 一致。
    assert_eq!(values[7]["data"]["reason"]["kind"], "interrupted");
    assert_eq!(values[6]["data"]["step"], 1);
    assert_eq!(values[6]["data"]["turn"], 1);

    // 写打开把 closer 落盘了（写半边）。
    assert_eq!(
        line_count(&started_path),
        9,
        "the write open appended the closers"
    );
    // 再开幂等：轮次已经闭合 → 不再追加第二个 turn/end。
    block_on(data.close()).expect("close the write data");
    let reopened = block_on(stack.data.open(&id, OpenMode::Write)).expect("reopen(Write)");
    assert_eq!(reopened.seq().get(), 8, "no second round of closers");
    assert_eq!(line_count(&started_path), 9, "the artifact is unchanged");
    // 拼上 closer 的整份日志过得了表面回放（closer 是合法事件）。
    let session = stack
        .sessions
        .prepare(reopened.clone(), ConstructionMode::Restore)
        .expect("the closers replay cleanly");
    assert!(session.derive_messages().is_ok());
    // Restore 的 end-seed 标记由数据层的 flush 落盘（P1-01 的恢复行为）。
    block_on(reopened.close()).expect("close");
    assert_eq!(
        line_count(&started_path),
        10,
        "the restore marker is flushed once"
    );

    // 写出去的 closer 过得了关系账本：整份再读一次（scan_plain_log 跑账本）。
    let reader = block_on(stack.data.open(&id, OpenMode::Read)).expect("open(Read) after repair");
    assert_eq!(
        reader.seq().get(),
        9,
        "the repaired log reads back whole (8 events + the restore end-seed)"
    );
    let read_back = block_on(reader.read_events(None, None)).expect("read back");
    assert_eq!(read_back.len(), 9);
    assert_eq!(line_count(&started_path), 10, "a read open never writes");

    // ---- 读打开不写：closer 只留在内存里 ----
    let not_started = fixed_header("s-open-read", Some("/work/demo"), false);
    let not_started_path = write_stored_session(
        &root,
        &not_started,
        &open_turn_not_started(),
        JsonlCompression::None,
    );
    assert_eq!(
        line_count(&not_started_path),
        4,
        "header + 3 committed events"
    );
    let read_id = not_started.id.clone();
    let read = block_on(stack.data.open(&read_id, OpenMode::Read)).expect("open(Read)");
    assert_eq!(
        read.seq().get(),
        6,
        "read opens expose the closers in memory (3 stored + 3 synthesized)"
    );
    assert_eq!(
        line_count(&not_started_path),
        4,
        "a read open must not write the closers to the artifact"
    );
    let err = read
        .append(&[])
        .expect_err("a read-opened data refuses appends");
    expect_error(&err, ErrorCode::DataReadonly, &["s-open-read"]);
    let read_values: Vec<Value> = block_on(read.read_events(None, None))
        .expect("read back")
        .iter()
        .map(|event| event.to_json())
        .collect();
    // 未记过 tool/call → TOOL_NOT_STARTED（精确的修补文案与 id），没有 sourceEventSeqs。
    assert!(
        event_text_equals(&read_values[3], "interrupted-tool-result-call-2-3"),
        "not-started closer id: {}",
        read_values[3]
    );
    assert_eq!(
        read_values[3]["data"]["error"]["name"],
        "ToolNotStartedError"
    );
    assert_eq!(read_values[3]["data"]["error"]["code"], "TOOL_NOT_STARTED");
    assert!(
        read_values[3].get("sourceEventSeqs").is_none(),
        "a not-started repair cites no tool/call seq"
    );
    assert_eq!(read_values[4]["type"], "step/end");
    assert_eq!(read_values[5]["type"], "turn/end");
    assert_eq!(read_values[5]["data"]["reason"]["kind"], "interrupted");

    // ---- 写打开 TOOL_NOT_STARTED 那份：closer 落盘 + 账本过得去 ----
    let written = block_on(stack.data.open(&read_id, OpenMode::Write)).expect("open(Write)");
    assert_eq!(written.seq().get(), 6);
    assert_eq!(
        line_count(&not_started_path),
        7,
        "the write open appended the not-started closers"
    );
    block_on(written.close()).expect("close");
    let reread = block_on(stack.data.open(&read_id, OpenMode::Read))
        .expect("the repaired log (TOOL_NOT_STARTED) passes the relationship ledger");
    assert_eq!(reread.seq().get(), 6);

    stack.unload();
    std::fs::remove_dir_all(&root).expect("clean the temp root");
}

/// 一份闭合的日志（有 turn/end）：不合成任何 closer（幂等 / 空集的另一半）。
#[test]
fn p102_b17_balanced_log_has_no_closers() {
    let root = temp_root("b17-balanced");
    let stack = mount_jsonl(&root, JsonlCompression::None);
    let header = fixed_header("s-balanced", Some("/work/demo"), false);
    let events = vec![
        envelope("turn/start", 0, serde_json::json!({ "turn": 1 })),
        envelope("step/start", 1, serde_json::json!({ "turn": 1, "step": 1 })),
        user_envelope(2, "m-2", "hi"),
        envelope("step/end", 3, serde_json::json!({ "turn": 1, "step": 1 })),
        envelope(
            "turn/end",
            4,
            serde_json::json!({ "turn": 1, "reason": { "kind": "completed" } }),
        ),
    ];
    let path = write_stored_session(&root, &header, &events, JsonlCompression::None);
    let id = header.id.clone();
    let data = block_on(stack.data.open(&id, OpenMode::Write)).expect("open(Write)");
    assert_eq!(data.seq().get(), 5, "a balanced log gains no closers");
    assert_eq!(line_count(&path), 6, "header + 5 events, nothing appended");
    block_on(data.close()).expect("close");
    stack.unload();
    std::fs::remove_dir_all(&root).expect("clean the temp root");
}

// 用例里用到的 `SessionId` 类型提示（读打开断言用的 id 形态）。
#[allow(dead_code)]
fn _id(value: &str) -> SessionId {
    SessionId::new(value).expect("session id")
}

/// m4：同一个 callId 被广告两次时原位覆盖（上游 `Map.set` 语义）→ 只补**一条** closer。
#[test]
fn p102_b17_duplicate_advertisement_overwrites_in_place() {
    use dsh_core::session::SessionEvent;
    use dsh_core::session_data_persisted::interrupted_turn_closers;
    let values = [
        envelope("turn/start", 0, serde_json::json!({ "turn": 1 })),
        envelope("step/start", 1, serde_json::json!({ "turn": 1, "step": 1 })),
        assistant_tool_call_envelope(2, 1, 1, "m-a", "call-9"),
        assistant_tool_call_envelope(3, 1, 1, "m-b", "call-9"),
    ];
    let events: Vec<SessionEvent> = values
        .iter()
        .enumerate()
        .map(|(index, value)| SessionEvent::from_json(value, index).expect("a valid event"))
        .collect();
    let closers = interrupted_turn_closers(&events).expect("closers");
    let results: Vec<&SessionEvent> = closers
        .iter()
        .filter(|event| event.type_name() == "tool/result")
        .collect();
    assert_eq!(
        results.len(),
        1,
        "a repeated advertisement overwrites the pending call in place (one closer, not two)"
    );
    let message_id = results[0].to_json()["data"]["message"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert_eq!(message_id, "interrupted-tool-result-call-9-4");
    assert_eq!(closers.last().expect("turn/end").type_name(), "turn/end");
    assert_eq!(closers.len(), 3, "one result, step/end, turn/end");
}
