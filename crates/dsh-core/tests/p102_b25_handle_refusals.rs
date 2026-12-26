//! P1-02 · P102-B25：句柄拒绝面（方案 §6.2 句柄状态机 / §6.7）：关闭后 / 只读句柄 / 独占写 / 不存在 /
//! 重复 id，各一条负例断言到码与消息。
//!
//! 状态机（`session_persistence/handle.rs` 的契约）：活跃 → `close` → 关闭；关闭后除 `close` 之外任何
//! 操作 → `session.persistence_closed`（`close` 幂等）；读句柄的 `append` / `flush` →
//! `session.data_readonly`；同 id 第二个写方 → `session.persistence_owned`；没有这个会话 →
//! `session.persistence_not_found`；`create` 重用一个已存在的 id → `session.store_duplicate_id`。

mod support;

use std::fs;
use std::rc::Rc;

use dsh_core::error::ErrorCode;
use dsh_core::session::{
    build_session_header, SessionEvent, SessionHeaderMeta, SessionId, SessionLogOffset, UnixMillis,
};
use dsh_core::session_persistence::{
    SessionAccess, SessionPersistence, SessionPersistenceCreateOptions,
    SessionPersistenceOpenOptions,
};
use dsh_core::session_persistence_jsonl::{JsonlConfig, JsonlSessionPersistence};
use serde_json::json;
use support::expect_error;
use support::runtime::block_on;
use support::TIME;

#[test]
fn p102_b25_handle_refusals() {
    let root = support::jsonl::temp_root("b25-handles");
    let id = SessionId::new("s-handles").expect("session id");
    let header = build_session_header(
        &id,
        &SessionHeaderMeta {
            cwd: Some("/work/demo".to_string()),
            created_at: Some(UnixMillis::new(TIME)),
            ..SessionHeaderMeta::default()
        },
    )
    .expect("header");
    let backend = JsonlSessionPersistence::new(JsonlConfig::new(&root));

    // ---- 建一份会话（写句柄活着）→ 同 id 第二个写方 / 重复 create 都被拒 ----
    let handle =
        block_on(backend.create(header.clone(), SessionPersistenceCreateOptions::default()))
            .expect("create");
    let events: Vec<Rc<SessionEvent>> = [
        support::envelope("turn/start", 0, json!({ "turn": 1 })),
        support::user_event(1, "m-1", "hello"),
    ]
    .iter()
    .enumerate()
    .map(|(index, value)| Rc::new(SessionEvent::from_json(value, index).expect("a valid event")))
    .collect();
    block_on(handle.append(events, None)).expect("append");
    block_on(handle.flush(None)).expect("flush");

    support::jsonl::expect_refused(
        block_on(backend.open(
            &id,
            SessionAccess::Write,
            SessionPersistenceOpenOptions::default(),
        )),
        ErrorCode::PersistenceOwned,
        &["s-handles", "in-process write handle"],
    );
    support::jsonl::expect_refused(
        block_on(backend.create(header.clone(), SessionPersistenceCreateOptions::default())),
        ErrorCode::StoreDuplicateId,
        &[
            "s-handles",
            "already exists",
            "must not reuse an existing id",
        ],
    );

    // ---- 关闭后：read / append / flush 都被拒；close 幂等 ----
    block_on(handle.close()).expect("close");
    let err = block_on(handle.read(SessionLogOffset::new(0), None, None))
        .expect_err("read after close is refused");
    expect_error(
        &err,
        ErrorCode::PersistenceClosed,
        &[
            "s-handles",
            "read is not allowed after close",
            "expected an open handle",
        ],
    );
    let err = block_on(handle.append(Vec::new(), None)).expect_err("append after close is refused");
    expect_error(
        &err,
        ErrorCode::PersistenceClosed,
        &[
            "append is not allowed after close",
            "close itself is idempotent",
        ],
    );
    let err = block_on(handle.flush(None)).expect_err("flush after close is refused");
    expect_error(
        &err,
        ErrorCode::PersistenceClosed,
        &["flush is not allowed after close"],
    );
    block_on(handle.close()).expect("close is idempotent");

    // ---- 只读句柄：append / flush → session.data_readonly ----
    let reader = block_on(backend.open(
        &id,
        SessionAccess::Read,
        SessionPersistenceOpenOptions::default(),
    ))
    .expect("open(Read) after close");
    let err =
        block_on(reader.append(Vec::new(), None)).expect_err("append on a read handle is refused");
    expect_error(
        &err,
        ErrorCode::DataReadonly,
        &["s-handles", "read-only", "expected a write handle"],
    );
    let err = block_on(reader.flush(None)).expect_err("flush on a read handle is refused");
    expect_error(&err, ErrorCode::DataReadonly, &["s-handles", "flush"]);
    block_on(reader.close()).expect("close the read handle");

    // ---- 不存在的会话：open → session.persistence_not_found ----
    let missing = SessionId::new("s-missing").expect("session id");
    support::jsonl::expect_refused(
        block_on(backend.open(
            &missing,
            SessionAccess::Read,
            SessionPersistenceOpenOptions::default(),
        )),
        ErrorCode::PersistenceNotFound,
        &["s-missing", "session.v4.jsonl", "canonical generation file"],
    );

    drop(backend);
    let _ = fs::remove_dir_all(&root);
}
