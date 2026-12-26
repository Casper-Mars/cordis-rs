//! P1-02 / AC8 删除半边：预约 → 删除 → `stat` 无 / `list` 不含 / `open` 报 `persistence_not_found`
//! （方案 §5.9 / §7.8）。
//!
//! 这一条用例走 zstd 档（TS 的默认档）：删除与档无关，产物后缀不影响判据。删除之后换一个**新后端实例**
//! （全新的进程内记账）也看不见它 —— 删的是盘上的目录，不是进程内的表。

mod support;

use dsh_core::error::ErrorCode;
use dsh_core::session::SessionId;
use dsh_core::session_persistence::{
    SessionAccess, SessionDeletionReservation, SessionPersistence, SessionPersistenceOpenOptions,
};
use dsh_core::session_persistence_jsonl::{JsonlConfig, JsonlSessionPersistence};
use support::jsonl::{
    expect_refused, handoff_root, session_header, temp_root, write_stored_session,
};
use support::runtime::block_on;
use support::user_event;

fn reserve(
    backend: &JsonlSessionPersistence,
    id: &SessionId,
) -> Result<std::rc::Rc<dyn SessionDeletionReservation>, dsh_core::DshError> {
    block_on(backend.reserve_deletion(id, None))
}

/// AC8：删除之后 stat 无 / list 不含 / open 报 persistence_not_found；release 幂等。
#[test]
fn p1_02_ac8_reserve_deletion() {
    let handoff = temp_root("ac8-delete");
    let root = handoff_root(&handoff);
    let header = session_header("s-gone", Some("/work/demo"));
    let events = vec![user_event(0, "m-0", "hello")];
    // 缺省配置就是 zstd 档（与 TS 的 DEFAULT_COMPRESSION 同口径）。
    let path = write_stored_session(
        &root,
        &header,
        &events,
        dsh_core::session_persistence_jsonl::layout::JsonlCompression::Zstd,
    );
    let dir = path.parent().expect("the session directory").to_path_buf();
    let backend = JsonlSessionPersistence::new(JsonlConfig::new(&root));
    assert!(backend.capabilities().delete);

    // 删除前：stat / list / open 都看得见它。
    let before = block_on(backend.stat(&header.id, None))
        .expect("stat")
        .expect("the stored session is there before the delete");
    assert_eq!(before.header.id, header.id);
    assert_eq!(block_on(backend.list(None)).expect("list").len(), 1);

    // 预约 → 删除。
    let reservation = reserve(&backend, &header.id).expect("reserve_deletion");
    expect_refused(
        block_on(backend.open(
            &header.id,
            SessionAccess::Write,
            SessionPersistenceOpenOptions::default(),
        )),
        ErrorCode::PersistenceOwned,
        &["s-gone", "in-process write handle"],
    );
    block_on(reservation.delete()).expect("delete");

    // 删除之后三条：stat 无 / list 不含 / open 报 persistence_not_found。
    assert!(
        block_on(backend.stat(&header.id, None))
            .expect("stat")
            .is_none(),
        "stat finds nothing after delete"
    );
    assert!(
        block_on(backend.list(None)).expect("list").is_empty(),
        "list holds nothing after the delete"
    );
    expect_refused(
        block_on(backend.open(
            &header.id,
            SessionAccess::Read,
            SessionPersistenceOpenOptions::default(),
        )),
        ErrorCode::PersistenceNotFound,
        &["s-gone", "canonical generation file"],
    );
    expect_refused(
        block_on(backend.open(
            &header.id,
            SessionAccess::Write,
            SessionPersistenceOpenOptions::default(),
        )),
        ErrorCode::PersistenceNotFound,
        &["s-gone"],
    );

    // release 幂等（delete 之后是空操作）。
    block_on(reservation.release()).expect("release after delete");
    block_on(reservation.release()).expect("release is idempotent");

    // 目录（含 session.lock 与 zstd 产物）整份没了；换一个新后端实例也看不见它。
    assert!(!dir.exists(), "the whole session directory is gone");
    let fresh = JsonlSessionPersistence::new(JsonlConfig::new(&root));
    assert!(
        block_on(fresh.stat(&header.id, None))
            .expect("stat")
            .is_none(),
        "a fresh backend instance sees nothing either"
    );
    assert!(block_on(fresh.list(None)).expect("list").is_empty());
    std::fs::remove_dir_all(&handoff).expect("clean the temp root");
}
