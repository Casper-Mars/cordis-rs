//! P1-02 / T6 · P102-B19：fork 与 `parentSource`（方案 §7.6 / §5.4 / §5.10 的 fork-result）。
//!
//! - **fork 语义**：子日志 = 父的前 `end_seq` 条 + `continuation`；`inherited_event_count == end_seq`；
//!   `isSeeded` 与 `session/end-seed{inherited:true}` 互为充要；
//! - **拒绝面**：continuation 不连续 → `session.seq_gap`；计数不一致 → `session.inherited_cut`；
//!   父前缀不足 → `session.format_unsupported`（消息点明前缀不足）；父不存在 → `session.persistence_not_found`；
//! - **父有活跃写句柄时仍可 fork**：先等父把已接受事件落盘（写失败闩住的那一批）；
//! - **fork-result 关系账本（T2 遗留）**：`forked-tool-result-*` 的形状按上游 `fork-result.ts` 补齐校验，
//!   形状坏 → `session.log_corrupt`（不再只放行前缀）。

mod support;

use std::rc::Rc;

use dsh_core::error::{DshError, ErrorCode};
use dsh_core::session::{SessionEvent, SessionHeader, SessionId, SessionLogOffset};
use dsh_core::session_persistence::{
    ParentSource, SessionAccess, SessionHandle, SessionPersistence,
    SessionPersistenceCreateOptions, SessionPersistenceOpenOptions,
};
use dsh_core::session_persistence_jsonl::layout::JsonlCompression;
use dsh_core::session_persistence_jsonl::relationships::assert_released_v4_relationships;
use dsh_core::session_persistence_jsonl::{JsonlConfig, JsonlSessionPersistence};
use serde_json::{json, Value};
use support::jsonl::{expect_refused, log_path, temp_root, write_stored_session};
use support::p102::{fixed_header, log_bytes};
use support::runtime::block_on;
use support::t5::T5Store;
use support::{append_event, envelope, parse, parse_log, user_event, TIME};

fn id(value: &str) -> SessionId {
    SessionId::new(value).expect("session id")
}

fn plain_backend(root: &std::path::Path) -> JsonlSessionPersistence {
    JsonlSessionPersistence::new(JsonlConfig::new(root).with_compression(JsonlCompression::None))
}

/// 一条 `user/message` 的 `SessionEvent`（句柄级 append / fork 的 continuation 用）。
fn event(seq: u64, key: &str) -> Rc<SessionEvent> {
    Rc::new(parse(&user_event(seq, key, "hello"), seq as usize))
}

/// `session/end-seed { inherited: true }` 的落盘信封（fork 子日志的继承标记，切点 = `end_seq`）。
fn inherited_marker(seq: u64) -> Value {
    json!({
        "type": "session/end-seed",
        "seq": seq,
        "time": TIME,
        "data": { "inherited": true },
    })
}

fn marker_event(seq: u64) -> Rc<SessionEvent> {
    Rc::new(parse(&inherited_marker(seq), seq as usize))
}

fn create(
    backend: &JsonlSessionPersistence,
    header: SessionHeader,
    inherited_event_count: Option<u64>,
    parent_source: Option<ParentSource>,
) -> Result<Rc<dyn SessionHandle>, DshError> {
    block_on(backend.create(
        header,
        SessionPersistenceCreateOptions {
            cancel: None,
            inherited_event_count: inherited_event_count.map(SessionLogOffset::new),
            parent_source,
        },
    ))
}

fn read_back(
    backend: &JsonlSessionPersistence,
    id: &SessionId,
) -> (SessionHeader, SessionLogOffset, Vec<Value>) {
    let handle = block_on(backend.open(
        id,
        SessionAccess::Read,
        SessionPersistenceOpenOptions::default(),
    ))
    .expect("open(Read)");
    let header = handle.header().clone();
    let inherited = handle.inherited_event_count();
    let events = block_on(handle.read(SessionLogOffset::new(0), None, None)).expect("read back");
    block_on(handle.close()).expect("close the read handle");
    (
        header,
        inherited,
        events.iter().map(|event| event.to_json()).collect(),
    )
}

/// fork 的正常路径：子日志 = 父的前 `end_seq` 条 + continuation（继承标记）；计数 / 切点 / 落盘字节一致。
fn fork_child_log_is_prefix_plus_continuation() {
    let root = temp_root("b19-fork");
    let backend = plain_backend(&root);
    let parent_header = fixed_header("s-parent", Some("/work/demo"), false);
    let parent_events = vec![
        user_event(0, "m-0", "zero"),
        user_event(1, "m-1", "one"),
        user_event(2, "m-2", "two"),
    ];
    let parent_path = write_stored_session(
        &root,
        &parent_header,
        &parent_events,
        JsonlCompression::None,
    );

    // fork 在 seq 1（end_seq = 2）：子日志 = 父的 0 / 1 + 切点标记（seq 2）。
    let child_header = fixed_header("s-child", Some("/work/demo"), true);
    let child_path = log_path(&root, &child_header, JsonlCompression::None);
    let source = ParentSource {
        session_id: parent_header.id.clone(),
        end_seq: SessionLogOffset::new(2),
        continuation: vec![marker_event(2)],
    };
    let handle = create(&backend, child_header.clone(), Some(2), Some(source))
        .expect("fork creates the child");
    assert!(handle.header().is_seeded, "the child header is seeded");
    assert_eq!(
        handle.inherited_event_count(),
        SessionLogOffset::new(2),
        "inherited_event_count == end_seq"
    );
    let events = block_on(handle.read(SessionLogOffset::new(0), None, None)).expect("read");
    assert_eq!(events.len(), 3, "prefix (2) + the inherited marker");
    assert_eq!(
        events[0].to_json(),
        parent_events[0],
        "seq 0 from the parent"
    );
    assert_eq!(
        events[1].to_json(),
        parent_events[1],
        "seq 1 from the parent"
    );
    assert_eq!(events[2].to_json(), inherited_marker(2), "the cut marker");
    block_on(handle.close()).expect("close the write handle");

    let expected = log_bytes(
        &child_header,
        &[
            parent_events[0].clone(),
            parent_events[1].clone(),
            inherited_marker(2),
        ],
    );
    assert_eq!(
        std::fs::read(&child_path).expect("the child artifact"),
        expected,
        "the child artifact is the parent prefix followed by the continuation"
    );
    assert_eq!(
        std::fs::read(&parent_path).expect("the parent artifact"),
        log_bytes(&parent_header, &parent_events),
        "fork never rewrites the parent"
    );

    // 读回：切点 = 标记的 seq（2），isSeeded 与标记互为充要。
    let (header, inherited, events) = read_back(&backend, &child_header.id);
    assert_eq!(header.id, child_header.id, "the child keeps its identity");
    assert!(header.is_seeded, "isSeeded survives the round trip");
    assert_eq!(header.cwd, child_header.cwd, "cwd survives the round trip");
    assert_eq!(inherited, SessionLogOffset::new(2));
    assert_eq!(events.len(), 3);
    assert_eq!(events[2], inherited_marker(2));
    std::fs::remove_dir_all(&root).expect("clean the temp root");
}

/// 子会话的 `isSeeded` 必须有标记：continuation 不带继承标记 → 读回 `session.inherited_cut`。
///
/// 这条是**后端直调**的行为记录：后端只做 `checkForkSource` 的计数 / 连续性、读父前缀、照调用方给的
/// 字节写下去 —— 它不校验、不补继承标记、不做表面回放（TS 也不在 backend 回放）。数据层入口
/// （`session_data_persisted` 的 `create` / `fork`）会在 `persistence.create` **之前**补标记或拒掉
/// （见 `p1_02_ac10_fork_parent_source` 的 `seeded_continuation_without_marker_gets_one` /
/// `create_with_parent_source_refusals`）。两条路径的断言不矛盾：后端照写，数据层把关。
fn seeded_child_without_marker_is_refused_on_read_back() {
    let root = temp_root("b19-no-marker");
    let backend = plain_backend(&root);
    let parent_header = fixed_header("s-parent", Some("/work/demo"), false);
    write_stored_session(
        &root,
        &parent_header,
        &[user_event(0, "m-0", "zero"), user_event(1, "m-1", "one")],
        JsonlCompression::None,
    );
    let child_header = fixed_header("s-child", Some("/work/demo"), true);
    let source = ParentSource {
        session_id: parent_header.id.clone(),
        end_seq: SessionLogOffset::new(1),
        continuation: vec![event(1, "m-1")],
    };
    let handle = create(&backend, child_header.clone(), Some(1), Some(source))
        .expect("the backend writes the log the caller asked for");
    block_on(handle.close()).expect("close");
    expect_refused(
        block_on(backend.open(
            &child_header.id,
            SessionAccess::Read,
            SessionPersistenceOpenOptions::default(),
        )),
        ErrorCode::InheritedCut,
        &[
            "s-child",
            "seeded session lacks an inherited end-seed marker",
        ],
    );
    std::fs::remove_dir_all(&root).expect("clean the temp root");
}

/// 计数不一致 / continuation 不连续 / 父前缀不足 / 父不存在：各自一条负例。
fn fork_refusals() {
    let root = temp_root("b19-refusals");
    let backend = plain_backend(&root);
    let parent_header = fixed_header("s-parent", Some("/work/demo"), false);
    let parent_path = write_stored_session(
        &root,
        &parent_header,
        &[user_event(0, "m-0", "zero"), user_event(1, "m-1", "one")],
        JsonlCompression::None,
    );

    // 计数不一致：seeded 子会话继承 3 条，但父共享的只有 2 条（endSeq = 2）→ inherited_cut。
    let child = fixed_header("s-mismatch", Some("/work/demo"), true);
    let mismatch = create(
        &backend,
        child.clone(),
        Some(3),
        Some(ParentSource {
            session_id: parent_header.id.clone(),
            end_seq: SessionLogOffset::new(2),
            continuation: vec![marker_event(2)],
        }),
    );
    expect_refused(
        mismatch,
        ErrorCode::InheritedCut,
        &[
            "s-mismatch",
            "fork inherits 3 events",
            "shares 2",
            "s-parent",
        ],
    );
    assert!(
        !log_path(&root, &child, JsonlCompression::None).exists(),
        "a refused fork writes nothing"
    );

    // 未 seeded 却带非 0 的继承计数 → inherited_cut（TS toHeaderLine 的同一条）。
    let unseeded = fixed_header("s-unseeded", Some("/work/demo"), false);
    let refused = create(
        &backend,
        unseeded.clone(),
        Some(2),
        Some(ParentSource {
            session_id: parent_header.id.clone(),
            end_seq: SessionLogOffset::new(2),
            continuation: vec![marker_event(2)],
        }),
    );
    expect_refused(
        refused,
        ErrorCode::InheritedCut,
        &["s-unseeded", "isSeeded false", "inheritedEventCount 2"],
    );

    // continuation 不连续：首批必须从 endSeq 起（seq 3 ≠ 2）→ seq_gap。
    let child = fixed_header("s-gap", Some("/work/demo"), true);
    let gap = create(
        &backend,
        child.clone(),
        Some(2),
        Some(ParentSource {
            session_id: parent_header.id.clone(),
            end_seq: SessionLogOffset::new(2),
            continuation: vec![marker_event(3)],
        }),
    );
    expect_refused(
        gap,
        ErrorCode::SeqGap,
        &[
            "s-gap",
            "fork continuation seq mismatch",
            "index 0",
            "expected 2",
            "got 3",
        ],
    );
    assert!(
        !log_path(&root, &child, JsonlCompression::None).exists(),
        "a refused continuation writes nothing"
    );

    // 父前缀不足：父只有 2 条已存事件，fork 要 endSeq 3 → format_unsupported（消息点明前缀不足）。
    let child = fixed_header("s-short", Some("/work/demo"), true);
    let short = create(
        &backend,
        child.clone(),
        Some(3),
        Some(ParentSource {
            session_id: parent_header.id.clone(),
            end_seq: SessionLogOffset::new(3),
            continuation: vec![marker_event(3)],
        }),
    );
    expect_refused(
        short,
        ErrorCode::FormatUnsupported,
        &[
            &parent_path.display().to_string(),
            "parent session \"s-parent\" is not persisted through 3 events",
            "stored log holds 2",
            "endSeq 3 exceeds the stored log",
        ],
    );
    assert!(
        !log_path(&root, &child, JsonlCompression::None).exists(),
        "an insufficient parent prefix writes nothing for the child"
    );
    assert!(
        !backend.has_writer(&child.id),
        "a refused fork leaves no write claim"
    );

    // 父不存在 → persistence_not_found（消息含父 id 与根目录）。
    let child = fixed_header("s-orphan", Some("/work/demo"), true);
    let missing = create(
        &backend,
        child,
        Some(1),
        Some(ParentSource {
            session_id: id("s-missing"),
            end_seq: SessionLogOffset::new(1),
            continuation: vec![marker_event(1)],
        }),
    );
    expect_refused(
        missing,
        ErrorCode::PersistenceNotFound,
        &[
            "s-missing",
            &root.display().to_string(),
            "canonical generation file",
        ],
    );
    std::fs::remove_dir_all(&root).expect("clean the temp root");
}

/// 父有活跃写句柄时仍可 fork：先等父把已接受事件落盘（写失败闩住的那一批）再读前缀。
fn fork_settles_an_active_parent_writer() {
    let root = temp_root("b19-settle");
    let store = Rc::new(T5Store::new());
    let backend = JsonlSessionPersistence::with_store(
        JsonlConfig::new(&root).with_compression(JsonlCompression::None),
        Rc::clone(&store) as Rc<dyn dsh_core::session_persistence_jsonl::JsonlFileStore>,
    );
    let parent_header = fixed_header("s-parent", Some("/work/demo"), false);
    let parent_path = log_path(&root, &parent_header, JsonlCompression::None);

    // 父的写句柄：先 flush 出 header 行（物化），再让 append 失败 —— 两条事件落在句柄的 pending 里（闩住）。
    let parent = create(&backend, parent_header.clone(), None, None).expect("create parent");
    block_on(parent.flush(None)).expect("materialize the parent header");
    store.set_fail_append(true);
    let failed = block_on(parent.append(vec![event(0, "m-0"), event(1, "m-1")], None));
    assert!(
        failed.is_err(),
        "the injected append failure must reach the caller"
    );
    let before = std::fs::read(&parent_path).expect("the parent artifact");
    assert_eq!(
        String::from_utf8(before).expect("utf-8").lines().count(),
        1,
        "the failed append wrote no event row"
    );

    // 父句柄仍然活着（活跃写句柄）；fork 先把它已接受的两条落盘，再读前缀。
    store.set_fail_append(false);
    let child_header = fixed_header("s-child", Some("/work/demo"), true);
    let handle = create(
        &backend,
        child_header.clone(),
        Some(2),
        Some(ParentSource {
            session_id: parent_header.id.clone(),
            end_seq: SessionLogOffset::new(2),
            continuation: vec![marker_event(2)],
        }),
    )
    .expect("fork succeeds while the parent still holds its write handle");
    block_on(handle.close()).expect("close the child");
    block_on(parent.close()).expect("close the parent");

    let after = std::fs::read(&parent_path).expect("the parent artifact");
    assert_eq!(
        String::from_utf8(after).expect("utf-8").lines().count(),
        3,
        "settling the parent writer stored both accepted events"
    );
    let (_, inherited, events) = read_back(&backend, &child_header.id);
    assert_eq!(inherited, SessionLogOffset::new(2));
    assert_eq!(events.len(), 3, "parent prefix (2) + marker");
    assert_eq!(events[0], user_event(0, "m-0", "hello"));
    assert_eq!(events[1], user_event(1, "m-1", "hello"));
    std::fs::remove_dir_all(&root).expect("clean the temp root");
}

/// zstd 档：fork 的子产物按配置的编码写（header 帧 + 事件帧），读回同义。
fn fork_child_in_zstd() {
    let root = temp_root("b19-zstd");
    let backend = JsonlSessionPersistence::new(
        JsonlConfig::new(&root).with_compression(JsonlCompression::Zstd),
    );
    let parent_header = fixed_header("s-parent", Some("/work/demo"), false);
    write_stored_session(
        &root,
        &parent_header,
        &[user_event(0, "m-0", "zero"), user_event(1, "m-1", "one")],
        JsonlCompression::Zstd,
    );
    let child_header = fixed_header("s-child", Some("/work/demo"), true);
    let handle = create(
        &backend,
        child_header.clone(),
        Some(2),
        Some(ParentSource {
            session_id: parent_header.id.clone(),
            end_seq: SessionLogOffset::new(2),
            continuation: vec![marker_event(2)],
        }),
    )
    .expect("fork in the zstd encoding");
    block_on(handle.close()).expect("close");
    let (_, inherited, events) = read_back(&backend, &child_header.id);
    assert_eq!(inherited, SessionLogOffset::new(2));
    assert_eq!(events.len(), 3);
    assert_eq!(events[2], inherited_marker(2));
    std::fs::remove_dir_all(&root).expect("clean the temp root");
}

/// fork-result 关系账本（T2 遗留）：`forked-tool-result-*` 的形状按上游 `fork-result.ts` 校验。
fn fork_result_shapes_are_checked() {
    const LEDGER_PATH: &str = "/var/lib/dsh/sessions/--dsh-workspace--/s-ledger/session.v4.jsonl";
    let accept = |log: &[Value]| -> Result<(), DshError> {
        assert_released_v4_relationships(&parse_log(log), std::path::Path::new(LEDGER_PATH))
    };

    let turn_start = envelope("turn/start", 1, json!({ "turn": 1 }));
    let step_start = envelope("step/start", 2, json!({ "turn": 1, "step": 1 }));
    let mut assistant = support::assistant_data(1, 1, "a-1", "");
    assistant["message"]["content"] = json!([{
        "type": "tool-call",
        "id": "call-1",
        "name": "probe",
        "arguments": "{}",
    }]);
    let assistant = append_event("assistant/message", 3, assistant);

    let fork_result =
        |seq: u64, message_id: &str, error_name: &str, seq_suffix: Option<u64>| -> Value {
            let mut value = append_event(
                "tool/result",
                seq,
                json!({
                    "turn": 1,
                    "step": 1,
                    "message": {
                        "id": message_id,
                        "role": "tool",
                        "isError": true,
                        "content": [{ "type": "text", "text": "The parent may have executed it." }],
                        "source": { "kind": "tool", "callId": "call-1" },
                        "toolCallId": "call-1",
                    },
                    "error": { "name": error_name, "code": "TOOL_NOT_STARTED" },
                }),
            );
            if let Some(source_seq) = seq_suffix {
                value["sourceEventSeqs"] = json!([source_seq]);
            }
            value
        };
    let base = |result: Value| -> Vec<Value> {
        vec![
            user_event(0, "m-0", "hello"),
            turn_start.clone(),
            step_start.clone(),
            assistant.clone(),
            result,
        ]
    };

    // 正例：append 的 fork 结果（id 后缀 = 自己的 seq，无 sourceEventSeqs，TOOL_NOT_STARTED + 单文本块）。
    assert!(
        accept(&base(fork_result(
            4,
            "forked-tool-result-call-1-4",
            "ToolNotStartedError",
            None
        )))
        .is_ok(),
        "a well-formed forked not-started result is accepted"
    );

    // 负例（形状坏 → log_corrupt，消息带路径 + 违规 seq + 规则）：
    // 1) append 的 fork 结果 id 后缀 ≠ 自己的 seq。
    let log = base(fork_result(
        4,
        "forked-tool-result-call-1-7",
        "ToolNotStartedError",
        None,
    ));
    let err = accept(&log).expect_err("an append fork result must carry its own seq");
    assert_eq!(err.code(), ErrorCode::LogCorrupt, "{err}");
    assert!(
        err.message().contains("invalid V4 not-started fork result")
            && err.message().contains(LEDGER_PATH)
            && err.message().contains("seq 4"),
        "unexpected message: {err}"
    );

    // 2) id 的 callId 段与 message.source.callId 不符。
    let log = base(fork_result(
        4,
        "forked-tool-result-call-9-4",
        "ToolNotStartedError",
        None,
    ));
    let err = accept(&log).expect_err("the id must name the source call");
    assert_eq!(err.code(), ErrorCode::LogCorrupt, "{err}");
    assert!(
        err.message()
            .contains("must start with \"forked-tool-result-call-1-\""),
        "unexpected message: {err}"
    );

    // 3) append 的 fork 结果带了 sourceEventSeqs。
    let log = base(fork_result(
        4,
        "forked-tool-result-call-1-4",
        "ToolNotStartedError",
        Some(3),
    ));
    let err = accept(&log).expect_err("an append fork result must not carry sourceEventSeqs");
    assert_eq!(err.code(), ErrorCode::LogCorrupt, "{err}");
    assert!(
        err.message().contains("must not carry sourceEventSeqs"),
        "unexpected message: {err}"
    );

    // 4) error.name 不是 ToolNotStartedError。
    let log = base(fork_result(
        4,
        "forked-tool-result-call-1-4",
        "ToolOutcomeUnknownError",
        None,
    ));
    let err = accept(&log).expect_err("the error name is pinned");
    assert_eq!(err.code(), ErrorCode::LogCorrupt, "{err}");
    assert!(
        err.message()
            .contains("needs error.name ToolNotStartedError"),
        "unexpected message: {err}"
    );

    // 5) content 不是恰一个 text 块。
    let mut bad_content = fork_result(
        4,
        "forked-tool-result-call-1-4",
        "ToolNotStartedError",
        None,
    );
    bad_content["data"]["message"]["content"] = json!([{ "type": "text", "text": 7 }]);
    let err = accept(&base(bad_content)).expect_err("the content must hold one text block");
    assert_eq!(err.code(), ErrorCode::LogCorrupt, "{err}");
    assert!(
        err.message().contains("exactly one text content block"),
        "unexpected message: {err}"
    );

    // 6) replace 的 fork 结果必须保留更早的身份（后缀 < 自己的 seq）。
    let tool_call = envelope(
        "tool/call",
        4,
        json!({ "turn": 1, "step": 1, "callId": "call-1", "name": "probe", "arguments": "{}" }),
    );
    let normal_result = append_event(
        "tool/result",
        5,
        json!({
            "turn": 1,
            "step": 1,
            "message": {
                "id": "r-1",
                "role": "tool",
                "content": [{ "type": "text", "text": "ok" }],
                "source": { "kind": "tool", "callId": "call-1" },
                "toolCallId": "call-1",
            },
        }),
    );
    let replace_base = |result: Value| -> Vec<Value> {
        vec![
            user_event(0, "m-0", "hello"),
            turn_start.clone(),
            step_start.clone(),
            assistant.clone(),
            tool_call.clone(),
            normal_result.clone(),
            result,
        ]
    };
    let fork_replacement = |message_id: &str, sources: &[u64]| -> Value {
        support::replace_event(
            "tool/result",
            6,
            json!({
                "turn": 1,
                "step": 1,
                "message": {
                    "id": message_id,
                    "role": "tool",
                    "isError": true,
                    "content": [{ "type": "text", "text": "The history inherited by this branch may have executed it." }],
                    "source": { "kind": "tool", "callId": "call-1" },
                    "toolCallId": "call-1",
                },
                "error": { "name": "ToolNotStartedError", "code": "TOOL_NOT_STARTED" },
            }),
            5,
            5,
            sources,
        )
    };
    let err = accept(&replace_base(fork_replacement(
        "forked-tool-result-call-1-6",
        &[5],
    )))
    .expect_err("a replacement fork result must keep an earlier identity");
    assert_eq!(err.code(), ErrorCode::LogCorrupt, "{err}");
    assert!(
        err.message().contains("must retain an earlier identity")
            && err.message().contains("seq 6"),
        "unexpected message: {err}"
    );

    // 7) replace 的 fork 结果必须恰好引用 [后缀] 这一个源事件。
    let err = accept(&replace_base(fork_replacement(
        "forked-tool-result-call-1-5",
        &[4],
    )))
    .expect_err("a replacement fork result cites exactly its own identity");
    assert_eq!(err.code(), ErrorCode::LogCorrupt, "{err}");
    assert!(
        err.message()
            .contains("must cite exactly sourceEventSeqs [5]"),
        "unexpected message: {err}"
    );
}

/// P102-B19 的具名用例（docs/parity-p1.md §9 的 P102 组编号）：逐段跑本文件的分项断言。
#[test]
fn p102_b19_fork_parent_source() {
    fork_child_log_is_prefix_plus_continuation();
    seeded_child_without_marker_is_refused_on_read_back();
    fork_refusals();
    fork_settles_an_active_parent_writer();
    fork_child_in_zstd();
    fork_result_shapes_are_checked();
}
