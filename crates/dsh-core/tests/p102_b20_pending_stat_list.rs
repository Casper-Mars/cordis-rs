//! P1-02 / T4 · P102-B20：pending 可见性 + 会话面四字段（方案 §6.2 / §5.8 / §5.9）。
//!
//! - **pending**：`create` 出来还没物化的会话，本进程的 `stat` / `list` / `open(Read)` 看得见它（进程内的
//!   `memory:` revision、没有产物）；句柄一关或**进程一退**就没有了 —— 盘上一个字节都没写过（真子进程判）。
//! - **会话面四字段**：`revision`（同一实例内可比）、`formatStatus`（只看 header + 文件名）、`sizeBytes`、
//!   `location`；`eventCount` 这一档恒 `None`（§6.2 的字段级保守）。

mod support;

use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use dsh_core::cancel::{CancelReason, CancelToken};
use dsh_core::error::ErrorCode;
use dsh_core::session::{SessionHeader, SessionId, SessionLogOffset};
use dsh_core::session_persistence::{
    FormatStatus, SessionAccess, SessionHandle, SessionLocation, SessionPersistence,
    SessionPersistenceCreateOptions, SessionPersistenceOpenOptions,
};
use dsh_core::session_persistence_jsonl::layout::{session_dir, JsonlCompression};
use dsh_core::session_persistence_jsonl::zstd::compress_frame;
use dsh_core::session_persistence_jsonl::{JsonlConfig, JsonlSessionPersistence};
use support::expect_error;
use support::jsonl::{
    child_report, expect_refused, handoff_dir, handoff_root, session_header, spawn_child,
    temp_root, write_raw, write_stored_session,
};
use support::p102::{event_lines_from, header_line};
use support::runtime::block_on;
use support::user_event;

fn plain_backend(root: &Path) -> JsonlSessionPersistence {
    JsonlSessionPersistence::new(JsonlConfig::new(root).with_compression(JsonlCompression::None))
}

fn create(
    backend: &JsonlSessionPersistence,
    header: SessionHeader,
) -> Result<Rc<dyn SessionHandle>, dsh_core::DshError> {
    block_on(backend.create(header, SessionPersistenceCreateOptions::default()))
}

/// pending：进程内 stat / list / open(Read) 都看得见，盘上一个字节没有，进程退出即不存在。
#[test]
fn p102_b20_pending_stat_list() {
    // 手递手目录下的 `root` 就是会话根：子进程按同一个约定打开同一个根。
    let handoff = temp_root("b20-pending");
    let root = handoff_root(&handoff);
    let backend = plain_backend(&root);
    let header = session_header("s-pending", Some("/work/demo"));
    let id = header.id.clone();
    let dir = session_dir(&root, header.cwd.as_deref(), &id).expect("the session directory");

    // 已取消的 create 不碰存储（一次存储访问都不发生、也不留 pending 名额）。
    let cancelled = CancelToken::new();
    cancelled.cancel(CancelReason::Caller);
    match block_on(backend.create(
        header.clone(),
        SessionPersistenceCreateOptions {
            cancel: Some(cancelled),
            ..SessionPersistenceCreateOptions::default()
        },
    )) {
        Ok(_) => panic!("a cancelled create must be refused"),
        Err(error) => expect_error(&error, ErrorCode::Cancelled, &["s-pending", "create"]),
    }
    assert!(
        !backend.is_pending(&id),
        "a refused create registers nothing"
    );

    // create 登记 pending：写句柄拿着名额、没有物化、也不取锁（§5.9：新会话只在第一次写时取锁）。
    let pending = create(&backend, header.clone()).expect("create");
    assert_eq!(pending.access(), SessionAccess::Write);
    assert_eq!(pending.inherited_event_count().get(), 0);
    assert!(backend.is_pending(&id));
    assert!(!dir.exists(), "a pending session writes nothing to disk");

    // stat 看得见它：只有 header 与内存 revision，其余四个字段都是 None。
    let snapshot = block_on(backend.stat(&id, None))
        .expect("stat")
        .expect("a pending session is visible to stat");
    assert_eq!(snapshot.header, header);
    assert_eq!(snapshot.format_status, None, "no versioned artifact yet");
    assert_eq!(snapshot.event_count, None);
    assert_eq!(snapshot.size_bytes, None, "no artifact, no size");
    assert_eq!(snapshot.location, None, "no artifact, no location");
    assert!(
        snapshot.revision.as_str().starts_with("memory:jsonl:"),
        "a pending session carries an in-memory revision, got \"{}\"",
        snapshot.revision
    );

    // list 也看得见它（同一条）。
    let listed = block_on(backend.list(None)).expect("list");
    assert_eq!(listed.len(), 1, "list holds the pending session");
    assert_eq!(listed[0].revision, snapshot.revision);

    // 同进程的读句柄看得见它（0 条事件）。
    let reader = block_on(backend.open(
        &id,
        SessionAccess::Read,
        SessionPersistenceOpenOptions::default(),
    ))
    .expect("open(Read) on a pending session");
    assert_eq!(
        block_on(reader.read(SessionLogOffset::new(0), None, None))
            .expect("read")
            .len(),
        0,
        "a pending session has no events"
    );
    block_on(reader.close()).expect("close the read handle");

    // 同 id 再 create 一次 → store_duplicate_id；同 id 写打开 → 进程内写方被拒。
    expect_refused(
        create(&backend, header.clone()),
        ErrorCode::StoreDuplicateId,
        &["s-pending"],
    );
    expect_refused(
        block_on(backend.open(
            &id,
            SessionAccess::Write,
            SessionPersistenceOpenOptions::default(),
        )),
        ErrorCode::PersistenceOwned,
        &["s-pending", "in-process write handle"],
    );

    // 换一个后端实例（全新的进程内记账）看不见它：pending 只活在这个实例里。
    let fresh = plain_backend(&root);
    assert!(block_on(fresh.stat(&id, None)).expect("stat").is_none());
    assert!(block_on(fresh.list(None)).expect("list").is_empty());

    // 关掉创建句柄：没物化 → 会话从没存在过（名额与 pending 都掉）。
    block_on(pending.close()).expect("close");
    assert!(!backend.is_pending(&id));
    assert!(!backend.has_writer(&id));
    assert!(block_on(backend.stat(&id, None)).expect("stat").is_none());
    assert!(block_on(backend.list(None)).expect("list").is_empty());

    // 进程退出即不存在：子进程 create 一条 pending、自己在进程内看得见，退出后父进程什么都看不到。
    let child = spawn_child("p102_b20_child_pending_session", &handoff);
    let report = child.finish(Duration::from_secs(20));
    assert_eq!(
        report, "stat=true list=1 disk=false",
        "the child saw its own pending session and left no artifact"
    );
    let child_id = SessionId::new("s-child-pending").expect("session id");
    assert!(
        block_on(backend.stat(&child_id, None))
            .expect("stat")
            .is_none(),
        "a pending session vanishes with the process that created it"
    );
    assert!(
        block_on(backend.list(None)).expect("list").is_empty(),
        "nothing was ever materialised for the child's session"
    );
    assert!(
        !root.exists(),
        "the root directory itself was never created by a pending session"
    );
    std::fs::remove_dir_all(&handoff).expect("clean the temp root");
}

/// 会话面四字段：revision 同实例可比、formatStatus 只看 header + 文件名、sizeBytes、location。
#[test]
fn p102_b20_stat_list_four_fields() {
    let root = temp_root("b20-fields");
    let header = session_header("s-fields", Some("/work/demo"));
    let events = vec![user_event(0, "m-0", "hello")];
    let path = write_stored_session(&root, &header, &events, JsonlCompression::None);
    let size = std::fs::metadata(&path).expect("the artifact").len();
    let backend = plain_backend(&root);

    let first = block_on(backend.stat(&header.id, None))
        .expect("stat")
        .expect("the stored session");
    assert_eq!(first.header.id, header.id);
    assert_eq!(first.header.cwd, header.cwd);
    assert_eq!(first.header.created_at, header.created_at);
    assert_eq!(
        first.format_status,
        Some(FormatStatus::Current),
        "a v4 filename with a v4 header is Current"
    );
    assert_eq!(
        first.event_count, None,
        "eventCount is None for this backend (reading the log is not cheap, §6.2)"
    );
    assert_eq!(
        first.size_bytes,
        Some(size),
        "sizeBytes is the artifact size"
    );
    assert_eq!(
        first.location,
        Some(SessionLocation {
            kind: "jsonl".to_string(),
            path: path.clone(),
        }),
        "location is the selected generation file"
    );

    // revision 在同一实例内可比：同一个没动过的文件 → 相等；文件变了 → 不等。
    let again = block_on(backend.stat(&header.id, None))
        .expect("stat")
        .expect("the stored session");
    assert_eq!(
        again.revision, first.revision,
        "an unchanged artifact keeps its revision"
    );
    let mut bytes = std::fs::read(&path).expect("read the artifact");
    let extra = event_lines_from(&[user_event(1, "m-1", "again")], 1);
    bytes.extend_from_slice(extra.as_bytes());
    std::fs::write(&path, &bytes).expect("append one committed event line");
    let grown = block_on(backend.stat(&header.id, None))
        .expect("stat")
        .expect("the stored session");
    assert_ne!(
        grown.revision, first.revision,
        "a grown artifact gets a different revision"
    );
    assert_eq!(
        grown.size_bytes,
        Some(size + extra.len() as u64),
        "sizeBytes follows the artifact"
    );

    // formatStatus 只看 header + 文件名：**体**坏掉的日志照样 stat 出 Current（open 会报 log_corrupt）。
    let broken = session_header("s-broken", Some("/work/demo"));
    let mut broken_bytes = header_line(&broken).into_bytes();
    broken_bytes.extend_from_slice(b"not a json row at all\n");
    broken_bytes.extend_from_slice(b"{\"type\":\"turn/end\",\"seq\":1,\"time\":0,\"data\":{}}\n");
    let broken_path = write_raw(
        &root,
        "s-broken",
        Some("/work/demo"),
        "session.v4.jsonl",
        &broken_bytes,
    );
    let broken_snapshot = block_on(backend.stat(&broken.id, None))
        .expect("stat does not decode the event body")
        .expect("the broken session is still a listed session");
    assert_eq!(broken_snapshot.format_status, Some(FormatStatus::Current));
    assert_eq!(broken_snapshot.header.id, broken.id);
    assert_eq!(
        broken_snapshot.size_bytes,
        Some(std::fs::metadata(&broken_path).expect("artifact").len())
    );
    expect_refused(
        block_on(backend.open(
            &broken.id,
            SessionAccess::Read,
            SessionPersistenceOpenOptions::default(),
        )),
        ErrorCode::LogCorrupt,
        &["s-broken"],
    );

    // zstd 档同理：header 读自第一帧，撕裂的尾帧不影响 stat。读面按配置的物理编码选世代（§5.8）：
    // 一个根里混两种编码会被拒，所以 zstd 那一份放到独立的根、用配置 zstd 的后端来看。
    let zstd_root = temp_root("b20-fields-zstd");
    let zstd_backend = JsonlSessionPersistence::new(JsonlConfig::new(&zstd_root));
    let framed = session_header("s-framed", Some("/work/demo"));
    let mut framed_bytes = compress_frame(header_line(&framed).as_bytes()).expect("header frame");
    let batch = compress_frame(event_lines_from(&events, 0).as_bytes()).expect("event frame");
    framed_bytes.extend_from_slice(&batch[..batch.len() - 6]);
    let framed_path = write_raw(
        &zstd_root,
        "s-framed",
        Some("/work/demo"),
        "session.v4.jsonl.zstd",
        &framed_bytes,
    );
    let framed_snapshot = block_on(zstd_backend.stat(&framed.id, None))
        .expect("stat reads only the header frame")
        .expect("the torn-tail zstd session is a listed session");
    assert_eq!(framed_snapshot.format_status, Some(FormatStatus::Current));
    assert_eq!(framed_snapshot.header.id, framed.id);
    assert_eq!(
        framed_snapshot.size_bytes,
        Some(std::fs::metadata(&framed_path).expect("artifact").len())
    );
    // list 与 stat 同一套四字段（zstd 根里只有这一条）。
    let framed_listed = block_on(zstd_backend.list(None)).expect("list the zstd root");
    assert_eq!(framed_listed.len(), 1, "the only session in the zstd root");
    assert_eq!(framed_listed[0].header.id, framed.id);
    assert_eq!(framed_listed[0].size_bytes, framed_snapshot.size_bytes);
    assert_eq!(framed_listed[0].revision, framed_snapshot.revision);
    std::fs::remove_dir_all(&zstd_root).expect("clean the zstd temp root");

    // list 与 stat 同一套四字段；再加上一条 pending（进程内那一条没有四字段）。
    let pending_header = session_header("s-listed-pending", Some("/work/demo"));
    let pending = create(&backend, pending_header.clone()).expect("create");
    let listed = block_on(backend.list(None)).expect("list");
    assert_eq!(listed.len(), 3, "two artifacts + one pending session");
    let stored: Vec<_> = listed
        .iter()
        .filter(|row| row.format_status.is_some())
        .collect();
    assert_eq!(stored.len(), 2);
    let fields = stored
        .iter()
        .find(|row| row.header.id == header.id)
        .expect("the growing session is listed");
    assert_eq!(
        fields.revision, grown.revision,
        "list and stat agree on revision"
    );
    assert_eq!(fields.size_bytes, grown.size_bytes);
    assert_eq!(fields.location, grown.location);
    let pending_row = listed
        .iter()
        .find(|row| row.header.id == pending_header.id)
        .expect("the pending session is listed too");
    assert_eq!(pending_row.format_status, None);
    assert_eq!(pending_row.size_bytes, None);
    assert_eq!(pending_row.location, None);
    block_on(pending.close()).expect("close the pending creator");
    std::fs::remove_dir_all(&root).expect("clean the temp root");
}

/// 历史世代：`stat` / `list` 报 `formatStatus = migration-required`（header 的 `version` 保留文件自己的
/// 世代号）；`open` 照拒（消息点明「迁移待另立」）。
#[test]
fn p102_b20_historical_format_status() {
    let root = temp_root("b20-old");
    let legacy = std::fs::read_to_string(
        write_raw(
            &root,
            "s-old",
            Some("/work/demo"),
            "session.v3.jsonl",
            b"{\"type\":\"session\",\"version\":3,\"id\":\"s-old\",\"createdAt\":1766534400000,\"cwd\":\"/work/demo\",\"isSeeded\":false,\"sandboxMode\":\"workspace-write\"}\n",
        ),
    )
    .expect("the historical artifact");
    assert!(legacy.contains("\"version\":3"));
    let backend = plain_backend(&root);
    let id = SessionId::new("s-old").expect("session id");

    let snapshot = block_on(backend.stat(&id, None))
        .expect("stat")
        .expect("a historical generation is still listed");
    assert_eq!(
        snapshot.format_status,
        Some(FormatStatus::MigrationRequired),
        "the filename says v3: formatStatus comes from the filename + header version"
    );
    assert_eq!(snapshot.header.id, id);
    assert_eq!(
        snapshot.header.version, 3,
        "the snapshot header keeps the file's own generation"
    );
    assert!(
        snapshot.header.extra.contains_key("sandboxMode"),
        "retired header fields are kept in extra rather than refused"
    );
    assert!(snapshot.size_bytes.is_some());
    assert!(snapshot.location.is_some());

    let listed = block_on(backend.list(None)).expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(
        listed[0].format_status,
        Some(FormatStatus::MigrationRequired)
    );

    expect_refused(
        block_on(backend.open(
            &id,
            SessionAccess::Read,
            SessionPersistenceOpenOptions::default(),
        )),
        ErrorCode::FormatUnsupported,
        &["s-old", "迁移待另立"],
    );
    std::fs::remove_dir_all(&root).expect("clean the temp root");
}

/// 子进程角色：在本进程里 create 一条 pending、自己看得见它，然后退出（不留任何字节）。
///
/// 正常收集执行（没设 `DSH_P1_02_T4_HANDOFF`）时什么都不做。
#[test]
fn p102_b20_child_pending_session() {
    let Some(handoff) = handoff_dir() else {
        return;
    };
    let root = handoff_root(&handoff);
    let backend = plain_backend(&root);
    let header = session_header("s-child-pending", Some("/work/demo"));
    let handle = match create(&backend, header.clone()) {
        Ok(handle) => handle,
        Err(error) => {
            child_report(&handoff, &format!("create failed: {error}"));
            return;
        }
    };
    let stat_sees = matches!(block_on(backend.stat(&header.id, None)), Ok(Some(_)));
    let list_sees = block_on(backend.list(None)).map_or(0, |rows| rows.len());
    let on_disk = session_dir(&root, header.cwd.as_deref(), &header.id)
        .map(|dir| dir.exists())
        .unwrap_or(true);
    child_report(
        &handoff,
        &format!("stat={stat_sees} list={list_sees} disk={on_disk}"),
    );
    std::mem::forget(handle);
}
