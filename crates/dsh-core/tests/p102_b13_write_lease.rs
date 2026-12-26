//! P1-02 / T4 · P102-B13：写租约（方案 §5.9 / AC8）——`session.lock` 的独占文件锁、同进程写句柄表、
//! 关闭即放、**进程死由内核释放**、锁文件从不删除。
//!
//! 两半分开判：**同进程**靠写句柄表（`open(Write)` 第二个写方被拒，消息点明「进程内写句柄」）、
//! **跨进程**靠 `session.lock`（另一个进程 / 另一个后端实例持锁时被拒，消息点明锁文件路径）。
//! 「进程死释放」用真子进程：子进程拿着锁被 `kill()` 掉（来不及跑任何收尾），父进程随后取得锁。

mod support;

use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use dsh_core::error::ErrorCode;
use dsh_core::session::{SessionId, SessionLogOffset};
use dsh_core::session_persistence::{
    SessionAccess, SessionHandle, SessionPersistence, SessionPersistenceOpenOptions,
};
use dsh_core::session_persistence_jsonl::layout::JsonlCompression;
use dsh_core::session_persistence_jsonl::{JsonlConfig, JsonlSessionPersistence};
use support::expect_error;
use support::jsonl::expect_refused;
use support::jsonl::{
    handoff_dir, handoff_root, session_header, spawn_child, temp_root, write_stored_session,
};
use support::runtime::block_on;
use support::user_event;

/// 不压缩档的后端（读的是 `.jsonl`；配置只管写哪一档，§6.3）。
fn plain_backend(root: &Path) -> JsonlSessionPersistence {
    JsonlSessionPersistence::new(JsonlConfig::new(root).with_compression(JsonlCompression::None))
}

fn open(
    backend: &JsonlSessionPersistence,
    id: &SessionId,
    access: SessionAccess,
) -> Result<Rc<dyn SessionHandle>, dsh_core::DshError> {
    block_on(backend.open(id, access, SessionPersistenceOpenOptions::default()))
}

/// 写租约：文件锁 + 同进程写句柄表 + 关闭即放 + 进程死释放 + 锁文件从不删除。
#[test]
fn p102_b13_write_lease() {
    let root = temp_root("b13");
    let header = session_header("s-lease", Some("/work/demo"));
    let events = vec![user_event(0, "m-0", "hello")];
    let path = write_stored_session(&root, &header, &events, JsonlCompression::None);
    let dir = path.parent().expect("the session directory").to_path_buf();
    let lock = dir.join("session.lock");
    let id = header.id.clone();
    assert!(!lock.exists(), "no lease file before anyone writes");

    let backend = plain_backend(&root);

    // 写打开即取租约：锁文件落进会话目录、句柄持着它。
    let writer = open(&backend, &id, SessionAccess::Write).expect("open(Write) takes the lease");
    assert_eq!(writer.access(), SessionAccess::Write);
    assert_eq!(writer.header().id, id);
    assert!(lock.exists(), "open(Write) creates session.lock");
    assert!(
        std::fs::read(&lock)
            .expect("read the lease file")
            .is_empty(),
        "the lease file is empty: it only carries the kernel lock"
    );
    assert!(backend.has_writer(&id), "the write handle owns the id");

    // 同 id 第二个写句柄：同进程写句柄表拒（**不靠**文件锁）。
    expect_refused(
        open(&backend, &id, SessionAccess::Write),
        ErrorCode::PersistenceOwned,
        &["s-lease", "in-process write handle"],
    );

    // 复制出来的后端实例（同一份根）看不出进程内写句柄表，但会被 session.lock 拦住：
    // 跨进程那一支的文案点名锁文件。
    let other_instance = plain_backend(&root);
    expect_refused(
        open(&other_instance, &id, SessionAccess::Write),
        ErrorCode::PersistenceOwned,
        &["s-lease", "session.lock", "held by another writer"],
    );

    // 读句柄不受租约影响：同 id 两个读句柄都开得起来，都读得到已提交的事件。
    let reader = open(&backend, &id, SessionAccess::Read)
        .expect("open(Read) while a writer holds the lease");
    let second_reader = open(&backend, &id, SessionAccess::Read).expect("a second read handle");
    assert_eq!(reader.access(), SessionAccess::Read);
    assert_eq!(second_reader.access(), SessionAccess::Read);
    let read = block_on(reader.read(SessionLogOffset::new(0), None, None)).expect("read");
    assert_eq!(read.len(), 1, "the reader sees the committed event");
    block_on(reader.close()).expect("close a read handle");
    block_on(second_reader.close()).expect("close the second read handle");

    // close 放租约（幂等）：之后写打开又能取到；锁文件仍在（**从不删除**）。
    block_on(writer.close()).expect("close");
    assert!(!backend.has_writer(&id), "close drops the write ownership");
    let error = block_on(writer.read(SessionLogOffset::new(0), None, None))
        .expect_err("a closed handle refuses reads");
    expect_error(&error, ErrorCode::PersistenceClosed, &["s-lease", "read"]);
    block_on(writer.close()).expect("close is idempotent");
    assert!(lock.exists(), "the lease file is never removed");

    let again = open(&backend, &id, SessionAccess::Write).expect("the lease is free after close");
    block_on(again.close()).expect("close");
    assert!(
        lock.exists(),
        "the lease file survives every open/close cycle"
    );

    // 进程死释放：真子进程持锁 → 被 kill（来不及跑收尾）→ 父进程取得锁。
    let handoff = root.join("handoff");
    let child_root = handoff_root(&handoff);
    let child_header = session_header("s-dead", Some("/work/demo"));
    write_stored_session(&child_root, &child_header, &events, JsonlCompression::None);
    // 子进程也用不压缩档（读面按配置选编码：配置与盘上编码不一致会被拒，§5.8）。
    support::jsonl::write_atomic(&handoff.join("compression"), "none");
    let child_backend = plain_backend(&child_root);
    let child_id = child_header.id.clone();
    let mut child = spawn_child("p102_b13_child_holds_lease", &handoff);
    assert_eq!(
        child.await_ready(Duration::from_secs(20)),
        "lease-held",
        "the child process holds the write lease"
    );
    expect_refused(
        open(&child_backend, &child_id, SessionAccess::Write),
        ErrorCode::PersistenceOwned,
        &["s-dead", "session.lock"],
    );
    child.kill();
    let after_death = open(&child_backend, &child_id, SessionAccess::Write)
        .expect("the kernel released the dead process's lease");
    block_on(after_death.close()).expect("close");

    // 收尾：临时根（含子进程的手递手目录）删掉。
    std::fs::remove_dir_all(&root).expect("clean the temp root");
}

/// 子进程角色：手递手目录里持着写租约，等父进程放行（父进程这一条用例直接 kill 它 —— 进程死释放）。
///
/// 正常收集执行（没设 `DSH_P1_02_T4_HANDOFF`）时什么都不做。
#[test]
fn p102_b13_child_holds_lease() {
    let Some(handoff) = handoff_dir() else {
        return;
    };
    support::jsonl::child_hold_lease(&handoff, "s-dead", true);
}
