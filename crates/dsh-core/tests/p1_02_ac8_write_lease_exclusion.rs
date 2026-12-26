//! P1-02 / AC8 真跨进程半边：写租约的**跨进程独占**（方案 §5.9 / §6.2）。
//!
//! 第二进程（真子进程）持着 `session.lock` 时：
//! - `open(Write)` 拒 `session.persistence_owned`（消息带 id + 锁文件路径）；
//! - `open(Read)` 仍然可以（读句柄不取得写所有权，照读已提交的事件）；
//! - `stat` 仍然可以（会话面不碰锁）。
//!
//! 第二进程退出后租约放掉，本进程的写打开恢复；被拒的那一次不留下进程内名额。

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
use support::jsonl::{
    expect_refused, handoff_dir, handoff_root, session_header, spawn_child, temp_root,
    write_stored_session,
};
use support::runtime::block_on;
use support::user_event;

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

/// AC8：第二进程持锁 → `open(Write)` 拒（`persistence_owned`）、`open(Read)` 与 `stat` 仍可。
#[test]
fn p1_02_ac8_write_lease_exclusion() {
    // 手递手目录下的 `root` 就是会话根：子进程按同一个约定打开同一个根。
    let handoff = temp_root("ac8-lease");
    let root = handoff_root(&handoff);
    let header = session_header("s-excl", Some("/work/demo"));
    let events = vec![user_event(0, "m-0", "hello")];
    let path = write_stored_session(&root, &header, &events, JsonlCompression::None);
    let lock = path
        .parent()
        .expect("the session directory")
        .join("session.lock");
    let id = header.id.clone();
    let backend = plain_backend(&root);
    // 子进程也用不压缩档（读面按配置选编码：配置与盘上编码不一致会被拒，§5.8）。
    support::jsonl::write_atomic(&handoff.join("compression"), "none");

    let mut child = spawn_child("p1_02_ac8_child_holds_lease", &handoff);
    assert_eq!(
        child.await_ready(Duration::from_secs(20)),
        "lease-held",
        "the second process holds session.lock"
    );
    assert!(lock.exists(), "the second process's lease file is on disk");

    // 写打开：被另一个进程的 session.lock 拒。
    expect_refused(
        open(&backend, &id, SessionAccess::Write),
        ErrorCode::PersistenceOwned,
        &[
            "s-excl",
            "session.lock",
            "held by another writer",
            lock.to_str().expect("utf-8 lock path"),
        ],
    );
    assert!(
        !backend.has_writer(&id),
        "a refused write open leaves no in-process write ownership behind"
    );

    // 读打开：不受租约影响。
    let reader = open(&backend, &id, SessionAccess::Read).expect("open(Read) is not excluded");
    assert_eq!(reader.access(), SessionAccess::Read);
    let read = block_on(reader.read(SessionLogOffset::new(0), None, None)).expect("read");
    assert_eq!(read.len(), 1, "the reader sees the committed event");
    assert_eq!(read[0].seq.get(), 0);
    block_on(reader.close()).expect("close");

    // 会话面也不受租约影响：stat 照样报得出这份会话。
    let snapshot = block_on(backend.stat(&id, None))
        .expect("stat")
        .expect("the session is listed while another process holds the lease");
    assert_eq!(snapshot.header.id, id);

    // 第二进程正常退出 → 租约放掉 → 本进程取得写所有权（也是「进程退出即释放」的证据）。
    let report = child.finish(Duration::from_secs(20));
    assert_eq!(report, "", "the child reports nothing unexpected");
    let writer = open(&backend, &id, SessionAccess::Write)
        .expect("the lease is free once the second process exits");
    assert_eq!(writer.access(), SessionAccess::Write);
    assert!(lock.exists(), "the lease file stays after the writer exits");
    block_on(writer.close()).expect("close");
    assert!(
        !backend.has_writer(&id),
        "close releases the write ownership"
    );

    std::fs::remove_dir_all(&handoff).expect("clean the temp root");
}

/// 子进程角色：`open(Write)` 持着锁等父进程放行，然后正常返回（进程退出释放内核锁）。
///
/// 正常收集执行（没设 `DSH_P1_02_T4_HANDOFF`）时什么都不做。
#[test]
fn p1_02_ac8_child_holds_lease() {
    let Some(handoff) = handoff_dir() else {
        return;
    };
    support::jsonl::child_hold_lease(&handoff, "s-excl", false);
}
