//! P1-02 / T4 · P102-B14：删除预约（方案 §5.9 / §7.8 / AC8）——`reserveDeletion` / `delete` / `release` /
//! `capabilities.delete`。
//!
//! 判据：`delete` 把会话目录改名到一边再递归删；之后 `stat` 查不到、`list` 不含、`open` 报
//! `persistence_not_found`；`release` 幂等（`delete` 之后再调是空操作）；预约期间进程内写方被拒；
//! 崩在改名之后的残渣（`~deleting-`）下一次 `list` 会清掉、且从不被列出来。

mod support;

use std::fs;
use std::path::Path;
use std::rc::Rc;

use dsh_core::error::ErrorCode;
use dsh_core::session::{SessionId, SessionLogOffset};
use dsh_core::session_persistence::{
    SessionAccess, SessionDeletionReservation, SessionPersistence, SessionPersistenceOpenOptions,
};
use dsh_core::session_persistence_jsonl::layout::JsonlCompression;
use dsh_core::session_persistence_jsonl::{JsonlConfig, JsonlSessionPersistence};
use support::expect_error;
use support::jsonl::{expect_refused, session_header, temp_root, write_stored_session};
use support::runtime::block_on;
use support::user_event;

fn plain_backend(root: &Path) -> JsonlSessionPersistence {
    JsonlSessionPersistence::new(JsonlConfig::new(root).with_compression(JsonlCompression::None))
}

fn reserve(
    backend: &JsonlSessionPersistence,
    id: &SessionId,
) -> Result<Rc<dyn SessionDeletionReservation>, dsh_core::DshError> {
    block_on(backend.reserve_deletion(id, None))
}

/// 删除预约：claim 独占、`release` 幂等、`delete` 之后所有查找都看不见它、残渣由下一次列目录清掉。
#[test]
fn p102_b14_deletion_reservation() {
    let root = temp_root("b14");
    let keep = session_header("s-keep", Some("/work/demo"));
    let doomed = session_header("s-doomed", Some("/work/demo"));
    let events = vec![user_event(0, "m-0", "hello")];
    write_stored_session(&root, &keep, &events, JsonlCompression::None);
    let doomed_path = write_stored_session(&root, &doomed, &events, JsonlCompression::None);
    let doomed_dir = doomed_path
        .parent()
        .expect("the session directory")
        .to_path_buf();
    let backend = plain_backend(&root);

    // 能力位（§6.2 / §6.3）：这个后端支持删除预约。
    assert!(
        backend.capabilities().delete,
        "capabilities().delete is true"
    );

    // 预约拿进程内写方名额：别的写方 / 别的预约都被拒。
    let reservation = reserve(&backend, &doomed.id).expect("reserve_deletion");
    expect_refused(
        block_on(backend.open(
            &doomed.id,
            SessionAccess::Write,
            SessionPersistenceOpenOptions::default(),
        )),
        ErrorCode::PersistenceOwned,
        &["s-doomed", "in-process write handle"],
    );
    match reserve(&backend, &doomed.id) {
        Ok(_) => panic!("a second deletion reservation must be refused"),
        Err(error) => expect_error(
            &error,
            ErrorCode::PersistenceOwned,
            &["s-doomed", "in-process write handle"],
        ),
    }

    // release 只释放（幂等），**不动**会话目录：会话还在，写打开恢复。
    block_on(reservation.release()).expect("release");
    block_on(reservation.release()).expect("release is idempotent");
    assert!(
        doomed_dir.is_dir(),
        "release never touches the session directory"
    );
    let writer = block_on(backend.open(
        &doomed.id,
        SessionAccess::Write,
        SessionPersistenceOpenOptions::default(),
    ))
    .expect("the id is writable again after release");
    block_on(writer.close()).expect("close");

    // release 之后再 delete：预约已结束 → 拒（只有 release 是幂等的那个）。
    match block_on(reservation.delete()) {
        Ok(()) => panic!("delete after release must be refused"),
        Err(error) => expect_error(
            &error,
            ErrorCode::PersistenceClosed,
            &["s-doomed", "deletion reservation already ended", "released"],
        ),
    }
    assert!(doomed_dir.is_dir(), "a refused delete touched nothing");

    // 重新预约并 delete：目录被改名到一边再删 —— 所有查找都看不见它。
    let reservation = reserve(&backend, &doomed.id).expect("reserve_deletion again");
    block_on(reservation.delete()).expect("delete");
    assert!(
        !doomed_dir.exists(),
        "delete removes the session directory (renamed to residue, then removed)"
    );
    assert!(
        block_on(backend.stat(&doomed.id, None))
            .expect("stat")
            .is_none(),
        "stat no longer sees the deleted session"
    );
    let listed = block_on(backend.list(None)).expect("list");
    assert_eq!(listed.len(), 1, "list holds only the surviving session");
    assert_eq!(listed[0].header.id, keep.id);
    expect_refused(
        block_on(backend.open(
            &doomed.id,
            SessionAccess::Read,
            SessionPersistenceOpenOptions::default(),
        )),
        ErrorCode::PersistenceNotFound,
        &["s-doomed"],
    );
    // delete 之后 release 是**空操作**；再 delete 一次被拒（状态 = deleted）。
    block_on(reservation.release()).expect("release after delete is a no-op");
    match block_on(reservation.delete()) {
        Ok(()) => panic!("a finished reservation must not delete twice"),
        Err(error) => expect_error(
            &error,
            ErrorCode::PersistenceClosed,
            &["s-doomed", "deletion reservation already ended", "deleted"],
        ),
    }

    // 没有目录的会话（从未落盘）也预约得起来：只掉 claim，不动盘。
    let ghost = SessionId::new("s-ghost").expect("session id");
    let ghost_reservation =
        reserve(&backend, &ghost).expect("reserve_deletion on an id with no directory");
    block_on(ghost_reservation.delete()).expect("delete an id with no directory");
    assert!(!backend.has_writer(&ghost), "the claim is dropped");
    assert!(
        block_on(backend.stat(&ghost, None))
            .expect("stat")
            .is_none(),
        "the ghost id never becomes visible"
    );

    // 残渣（`<dir>~deleting-<token>`）：从不被列出来，下一次 `list` 把它删掉。
    let encoded = doomed_dir
        .file_name()
        .expect("the encoded session id")
        .to_string_lossy()
        .into_owned();
    let residue_dir = doomed_dir.with_file_name(format!("{encoded}~deleting-0000deadbeef"));
    fs::create_dir_all(&residue_dir).expect("a leftover deletion residue");
    fs::write(residue_dir.join("session.v4.jsonl"), b"{}\n").expect("the residue's file");
    let listed = block_on(backend.list(None)).expect("list");
    assert_eq!(listed.len(), 1, "a residue is never listed as a session");
    assert_eq!(listed[0].header.id, keep.id);
    assert!(
        !residue_dir.exists(),
        "a later list removes deletion residue"
    );
    assert!(
        backend.residue_failures().is_empty(),
        "the residue removal succeeded on a writable root"
    );

    // 锁文件随整个会话目录一起没了（删的是目录，不是锁文件单独动）。
    assert!(
        !doomed_dir.join("session.lock").exists(),
        "the lease file went with the deleted session directory"
    );
    let _ = SessionLogOffset::new(0);
    std::fs::remove_dir_all(&root).expect("clean the temp root");
}
