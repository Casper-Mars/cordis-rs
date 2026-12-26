//! P1-02 / T5 · P102-B15：写入面（方案 §7.2 / §5.7 / §7.4）——惰性落盘、首次物化取锁、追加两档（不 fsync）、
//! fsync 只在 flush、撕裂尾写前截断、失败回滚 + 事件保留 + 失败闩 + 下次显式 flush 报 `persistence_io`、
//! 恢复后成功、空会话的 flush 物化 header、被丢弃的句柄不占写方名额。

mod support;

use std::rc::Rc;

use dsh_core::error::ErrorCode;
use dsh_core::session::SessionLogOffset;
use dsh_core::session_persistence::{
    SessionAccess, SessionPersistence, SessionPersistenceCreateOptions,
    SessionPersistenceOpenOptions,
};
use dsh_core::session_persistence_jsonl::layout::JsonlCompression;
use dsh_core::session_persistence_jsonl::zstd::compress_frame;
use dsh_core::session_persistence_jsonl::{JsonlConfig, JsonlFileStore, JsonlSessionPersistence};
use support::expect_error;
use support::jsonl::{log_path, temp_root, write_stored_session};
use support::p102::{event_lines_from, fixed_header, header_line};
use support::persistence::user_message_event;
use support::runtime::block_on;
use support::t5::{artifact_path, frame_count, ignorable_envelope, line_count, T5Store};
use support::user_event;

/// 写面：惰性落盘 / 物化取锁 / 追加不 fsync / flush fsync / 撕裂尾截断 / 失败回滚与失败闩 / 恢复。
#[test]
fn p102_b15_write_path() {
    let root = temp_root("b15");
    let store = Rc::new(T5Store::new());
    let backend = JsonlSessionPersistence::with_store(
        JsonlConfig::new(&root).with_compression(JsonlCompression::None),
        Rc::clone(&store) as Rc<dyn JsonlFileStore>,
    );
    // 日志门面：写失败 / flush 重试失败的那两条 warn 要能观察到。
    let log_ctx = cordis_core::Context::root();
    backend.attach_logger(log_ctx.logger("p102_b15"));

    // ---- 1. 惰性落盘：create 不建目录、不取锁、不写 header ----
    let header = fixed_header("s-write", Some("/work/demo"), false);
    let id = header.id.clone();
    let path = log_path(&root, &header, JsonlCompression::None);
    let dir = path.parent().expect("the session directory").to_path_buf();
    let lock = dir.join("session.lock");
    let handle =
        block_on(backend.create(header.clone(), SessionPersistenceCreateOptions::default()))
            .expect("create");
    assert!(
        backend.is_pending(&id),
        "a created session is pending until first write"
    );
    assert!(backend.has_writer(&id), "create owns the id");
    assert!(
        !dir.exists(),
        "create writes nothing: no session directory yet"
    );
    assert!(!lock.exists(), "create takes no write lease");
    assert_eq!(store.count("write_all"), 0, "create writes no bytes");
    assert_eq!(store.count("open_lock"), 0, "create takes no lock");

    // ---- 2. 首次写：物化（mkdir + 取锁 + header 行 + 发布 + 目录 fsync），追加不 fsync ----
    block_on(handle.append(vec![user_message_event(0, "hello")], None))
        .expect("the first append materializes the session");
    assert!(
        !backend.is_pending(&id),
        "a materialized session is no longer pending"
    );
    assert!(
        dir.exists(),
        "materialization creates the session directory"
    );
    assert!(lock.exists(), "the first write takes session.lock");
    assert_eq!(line_count(&path), 2, "header line + 1 event line");
    assert_eq!(
        store.count("sync"),
        5,
        "materialize fsyncs the parent dirs (root parent / root / project), its temp file and the session directory"
    );

    // ---- 3. 已物化的追加：行数 +1，不 fsync（D-P1-02-12：逐事件 live 写） ----
    block_on(handle.append(vec![user_message_event(1, "again")], None)).expect("append");
    assert_eq!(line_count(&path), 3, "one more event line");
    assert_eq!(store.count("sync"), 5, "append does not fsync");
    let read = block_on(handle.read(SessionLogOffset::new(0), None, None)).expect("read");
    assert_eq!(read.len(), 2, "the handle serves its own accepted log");
    assert_eq!(read[1].seq.get(), 1);

    // ---- 4. flush = 排空 + fsync；空载 flush 安全 ----
    block_on(handle.flush(None)).expect("flush");
    assert_eq!(store.count("sync"), 6, "flush fsyncs the artifact");
    block_on(handle.flush(None)).expect("an idle flush is safe");
    assert_eq!(store.count("sync"), 7, "every explicit flush fsyncs again");

    // ---- 4b. flush 的 fsync 失败：warn + 上抛（minor m1），恢复后成功 ----
    store.set_fail_sync(true);
    let error = block_on(handle.flush(None)).expect_err("a failed fsync fails the flush");
    expect_error(&error, ErrorCode::PersistenceIo, &["fsync"]);
    let logs = log_ctx.logger_service().history(100);
    assert!(
        logs.iter()
            .filter(|message| message.content.contains("flush retry failed"))
            .count()
            >= 1,
        "a failed fsync is logged like any other flush failure: {:?}",
        logs.iter()
            .map(|message| &message.content)
            .collect::<Vec<_>>()
    );
    store.set_fail_sync(false);
    block_on(handle.flush(None)).expect("flush succeeds once the fsync works again");

    // ---- 5. 撕裂尾：写打开之后的第一条新事件之前先截断撕裂尾 ----
    let torn_header = fixed_header("s-torn", Some("/work/demo"), false);
    let torn_path = write_stored_session(
        &root,
        &torn_header,
        &[user_event(0, "m-0", "hello")],
        JsonlCompression::None,
    );
    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&torn_path)
            .expect("open the artifact for the torn tail");
        file.write_all(b"{\"type\":\"user/message\",\"seq\":1,")
            .expect("write a torn tail");
    }
    let torn_id = torn_header.id.clone();
    let truncated_before = store.count("truncate");
    let torn = block_on(backend.open(
        &torn_id,
        SessionAccess::Write,
        SessionPersistenceOpenOptions::default(),
    ))
    .expect("open(Write) on a torn tail");
    block_on(torn.append(vec![user_message_event(1, "after")], None))
        .expect("the first append truncates the torn tail and appends");
    assert_eq!(
        store.count("truncate"),
        truncated_before + 1,
        "the torn tail is truncated before the first new append"
    );
    assert_eq!(line_count(&torn_path), 3, "header + 2 complete event lines");
    let reader = block_on(backend.open(
        &torn_id,
        SessionAccess::Read,
        SessionPersistenceOpenOptions::default(),
    ))
    .expect("open(Read) after the repair");
    let reread = block_on(reader.read(SessionLogOffset::new(0), None, None)).expect("read");
    assert_eq!(
        reread.len(),
        2,
        "the repaired log holds both committed events"
    );
    assert_eq!(reread[1].seq.get(), 1);
    block_on(reader.close()).expect("close the reader");
    block_on(torn.close()).expect("close the writer");

    // ---- 5b. zstd 档的撕裂帧：写打开 → 截到 torn_start → 重写恢复出的记录 → 追加新事件 ----
    let zstd_header = fixed_header("s-torn-zstd", Some("/work/demo"), false);
    let zstd_path = artifact_path(&root, &zstd_header, JsonlCompression::Zstd);
    {
        // 一份「大记录跨两个块」的撕裂帧（与 T3 的 p1_02_ac6_torn_frame_repair 同形）：
        // 事件 0/1 在完整帧里，事件 2 在撕裂帧的第一块里（可恢复），事件 3 跨块没写完。
        let rows = [
            user_event(0, "m-0", "hello"),
            ignorable_envelope(
                "plugin:demo/record",
                1,
                serde_json::json!({ "note": "small" }),
            ),
            ignorable_envelope(
                "plugin:demo/record",
                2,
                serde_json::json!({ "blob": "x".repeat(200_000) }),
            ),
            ignorable_envelope(
                "plugin:demo/record",
                3,
                serde_json::json!({ "note": "tail" }),
            ),
        ];
        let header_frame =
            compress_frame(header_line(&zstd_header).as_bytes()).expect("header frame");
        let first_frame =
            compress_frame(event_lines_from(&rows[..1], 0).as_bytes()).expect("batch");
        let long_frame =
            compress_frame(event_lines_from(&rows[1..3], 1).as_bytes()).expect("long batch");
        let torn_frame = &long_frame[..long_frame.len() - 5];
        std::fs::create_dir_all(zstd_path.parent().expect("session dir")).expect("mkdir");
        let mut bytes = header_frame;
        bytes.extend_from_slice(&first_frame);
        bytes.extend_from_slice(torn_frame);
        std::fs::write(&zstd_path, bytes).expect("write the torn zstd log");
    }
    let zstd_id = zstd_header.id.clone();
    let truncated_before_zstd = store.count("truncate");
    // zstd 档的会话由配置 zstd 的后端来开（读面按配置的编码选世代：目录里有另一个编码的任一
    // 规范世代就拒，§5.8；这一次的目录里只有 zstd 那个文件，所以配置要跟着它）。
    let zstd_backend = JsonlSessionPersistence::with_store(
        JsonlConfig::new(&root).with_compression(JsonlCompression::Zstd),
        Rc::clone(&store) as Rc<dyn JsonlFileStore>,
    );
    zstd_backend.attach_logger(log_ctx.logger("p102_b15-zstd"));
    let zstd = block_on(zstd_backend.open(
        &zstd_id,
        SessionAccess::Write,
        SessionPersistenceOpenOptions::default(),
    ))
    .expect("open(Write) on a torn zstd frame");
    let loaded = block_on(zstd.read(SessionLogOffset::new(0), None, None)).expect("read");
    assert_eq!(
        loaded.len(),
        2,
        "the complete frames plus one recovered record"
    );
    let next = dsh_core::session::SessionEvent::from_json(
        &ignorable_envelope(
            "plugin:demo/record",
            2,
            serde_json::json!({ "note": "after" }),
        ),
        2,
    )
    .expect("a valid ignorable record");
    block_on(zstd.append(vec![Rc::new(next)], None)).expect("append after the torn frame");
    assert_eq!(
        store.count("truncate"),
        truncated_before_zstd + 1,
        "the torn frame is truncated before the first new append"
    );
    assert_eq!(
        frame_count(&zstd_path),
        4,
        "header frame + complete frame + recovered-record frame + new-event frame"
    );
    let zstd_reader = block_on(zstd_backend.open(
        &zstd_id,
        SessionAccess::Read,
        SessionPersistenceOpenOptions::default(),
    ))
    .expect("open(Read) after the repair");
    let reread_zstd =
        block_on(zstd_reader.read(SessionLogOffset::new(0), None, None)).expect("read");
    assert_eq!(
        reread_zstd.len(),
        3,
        "two committed events plus the new one"
    );
    assert_eq!(reread_zstd[2].seq.get(), 2);
    let logs = log_ctx.logger_service().history(100);
    assert!(
        logs.iter()
            .any(|message| message.content.contains("truncated")),
        "the torn tail truncation is logged"
    );
    assert!(
        logs.iter().any(|message| message
            .content
            .contains("recovered 1 records from a torn zstd frame")),
        "the recovered record is logged (minor (f)): {:?}",
        logs.iter()
            .map(|message| &message.content)
            .collect::<Vec<_>>()
    );
    block_on(zstd_reader.close()).expect("close the reader");
    block_on(zstd.close()).expect("close the writer");
    // ---- 6. 写失败：回滚到写入前的长度、事件留在 pending、下次显式 flush 报 persistence_io ----
    let fail_header = fixed_header("s-fail", Some("/work/demo"), false);
    let fail_id = fail_header.id.clone();
    let fail_path = log_path(&root, &fail_header, JsonlCompression::None);
    let failing = block_on(backend.create(fail_header, SessionPersistenceCreateOptions::default()))
        .expect("create");
    block_on(failing.append(vec![user_message_event(0, "one")], None)).expect("append");
    let before = std::fs::read(&fail_path).expect("read the artifact");
    store.set_fail_append(true);
    let error = block_on(failing.append(vec![user_message_event(1, "two")], None))
        .expect_err("the injected append failure propagates");
    expect_error(&error, ErrorCode::PersistenceIo, &["append", "s-fail"]);
    assert_eq!(
        std::fs::read(&fail_path).expect("read the artifact"),
        before,
        "a failed write rolls back to the pre-write length"
    );
    let error =
        block_on(failing.flush(None)).expect_err("the next explicit flush retries and reports");
    expect_error(&error, ErrorCode::PersistenceIo, &["append"]);
    assert_eq!(
        std::fs::read(&fail_path).expect("read the artifact"),
        before,
        "a failed flush changes no bytes"
    );
    let logs = log_ctx.logger_service().history(50);
    assert!(
        logs.iter()
            .any(|message| message.content.contains("flush retry failed")),
        "a failed flush is logged with the retry wording: {:?}",
        logs.iter()
            .map(|message| &message.content)
            .collect::<Vec<_>>()
    );
    // 恢复：同一批事件重试成功、文件回到连续日志。
    store.set_fail_append(false);
    block_on(failing.flush(None)).expect("flush succeeds after the store recovers");
    assert_eq!(
        line_count(&fail_path),
        3,
        "header + 2 event lines after recovery"
    );
    let verify = block_on(backend.open(
        &fail_id,
        SessionAccess::Read,
        SessionPersistenceOpenOptions::default(),
    ))
    .expect("open(Read)");
    let events = block_on(verify.read(SessionLogOffset::new(0), None, None)).expect("read");
    assert_eq!(
        events.len(),
        2,
        "the retained event reached the artifact once"
    );
    assert_eq!(events[1].seq.get(), 1);
    block_on(verify.close()).expect("close");

    // ---- 7. 空会话的显式 flush：物化 header 行（空会话也活过这个进程） ----
    let empty_header = fixed_header("s-empty", Some("/work/demo"), false);
    let empty_id = empty_header.id.clone();
    let empty_path = log_path(&root, &empty_header, JsonlCompression::None);
    let empty = block_on(backend.create(empty_header, SessionPersistenceCreateOptions::default()))
        .expect("create");
    block_on(empty.flush(None)).expect("flush materializes the header");
    assert_eq!(line_count(&empty_path), 1, "the header-only artifact");
    assert!(!backend.is_pending(&empty_id));

    // ---- 8. close = 排空 + 放锁（幂等） ----
    block_on(failing.append(vec![user_message_event(2, "three")], None)).expect("append");
    block_on(failing.close()).expect("close drains and releases");
    assert_eq!(line_count(&fail_path), 4, "close drains the pending event");
    assert!(
        !backend.has_writer(&fail_id),
        "close drops the write ownership"
    );
    block_on(failing.close()).expect("close is idempotent");
    assert_eq!(line_count(&fail_path), 4, "a second close changes nothing");

    // ---- 9. 句柄被丢弃（没走 close）：进程内记账不留残渣 ----
    let dropped_header = fixed_header("s-dropped", Some("/work/demo"), false);
    let dropped_id = dropped_header.id.clone();
    let dropped =
        block_on(backend.create(dropped_header, SessionPersistenceCreateOptions::default()))
            .expect("create");
    assert!(backend.has_writer(&dropped_id));
    drop(dropped);
    assert!(
        !backend.has_writer(&dropped_id),
        "a dropped handle must not wedge the id behind a dead claim"
    );
    assert!(
        !backend.is_pending(&dropped_id),
        "the pending entry goes with it"
    );
    let again_header = fixed_header("s-dropped", Some("/work/demo"), false);
    let again = block_on(backend.create(again_header, SessionPersistenceCreateOptions::default()))
        .expect("the id is free again");
    block_on(again.close()).expect("close");

    // 收尾：临时根删掉。
    std::fs::remove_dir_all(&root).expect("clean the temp root");
}

/// T4 转来的 minor (c)：`is_dir` 不跟随符号链接 —— 指向会话目录的链接不算一个会话（`list` 跳过它）。
#[test]
#[cfg(unix)]
fn p102_b15_symlinked_session_dir_is_not_listed() {
    let root = temp_root("b15-symlink");
    let real = fixed_header("s-real", Some("/work/demo"), false);
    write_stored_session(
        &root,
        &real,
        &[user_event(0, "m-0", "hello")],
        JsonlCompression::None,
    );
    let project =
        dsh_core::session_persistence_jsonl::layout::project_dir(&root, Some("/work/demo"))
            .expect("project dir");
    let real_dir = dsh_core::session_persistence_jsonl::layout::session_dir(
        &root,
        Some("/work/demo"),
        &real.id,
    )
    .expect("session dir");
    let link = project.join("s-link");
    std::os::unix::fs::symlink(&real_dir, &link).expect("create a symlinked session directory");
    let backend = JsonlSessionPersistence::new(
        JsonlConfig::new(&root).with_compression(JsonlCompression::None),
    );
    let listed = block_on(backend.list(None)).expect("list");
    assert_eq!(
        listed.len(),
        1,
        "a symlinked session directory is not a session (is_dir does not follow symlinks)"
    );
    assert_eq!(listed[0].header.id, real.id);
    std::fs::remove_dir_all(&root).expect("clean the temp root");
}

/// 一份带撕裂帧的 zstd 日志（与 T3 的 `p1_02_ac6_torn_frame_repair` 同形）：`header 帧` + 完整帧（事件 0）
/// + 撕裂帧（事件 1 在它第一块里、可恢复；事件 2 跨块没写完）。
fn write_torn_zstd_log(root: &std::path::Path, header: &dsh_core::session::SessionHeader) {
    let path = artifact_path(root, header, JsonlCompression::Zstd);
    let rows = [
        user_event(0, "m-0", "hello"),
        ignorable_envelope(
            "plugin:demo/record",
            1,
            serde_json::json!({ "note": "small" }),
        ),
        ignorable_envelope(
            "plugin:demo/record",
            2,
            serde_json::json!({ "blob": "x".repeat(200_000) }),
        ),
    ];
    let header_frame = compress_frame(header_line(header).as_bytes()).expect("header frame");
    let first_frame = compress_frame(event_lines_from(&rows[..1], 0).as_bytes()).expect("batch");
    let long_frame =
        compress_frame(event_lines_from(&rows[1..3], 1).as_bytes()).expect("long batch");
    let torn_frame = &long_frame[..long_frame.len() - 5];
    std::fs::create_dir_all(path.parent().expect("session dir")).expect("mkdir");
    let mut bytes = header_frame;
    bytes.extend_from_slice(&first_frame);
    bytes.extend_from_slice(torn_frame);
    std::fs::write(&path, bytes).expect("write the torn zstd log");
}

/// M1：撕裂帧恢复出来的记录在**首次重写失败**时不能丢 —— 重试之后日志仍连续、内存视图与盘上一致。
#[test]
fn p102_b15_torn_frame_recovery_survives_failed_rewrite() {
    let root = temp_root("b15-m1");
    let store = Rc::new(T5Store::new());
    let backend = JsonlSessionPersistence::with_store(
        JsonlConfig::new(&root).with_compression(JsonlCompression::Zstd),
        Rc::clone(&store) as Rc<dyn JsonlFileStore>,
    );
    let log_ctx = cordis_core::Context::root();
    backend.attach_logger(log_ctx.logger("p102_b15_m1"));
    let header = fixed_header("s-m1", Some("/work/demo"), false);
    write_torn_zstd_log(&root, &header);
    let path = artifact_path(&root, &header, JsonlCompression::Zstd);
    let id = header.id.clone();

    // 写打开：读到事件 0 + 从撕裂帧恢复出来的事件 1（`recovered_tail` = [事件 1]）。
    let handle = block_on(backend.open(
        &id,
        SessionAccess::Write,
        SessionPersistenceOpenOptions::default(),
    ))
    .expect("open(Write) on a torn zstd frame");
    let loaded = block_on(handle.read(SessionLogOffset::new(0), None, None)).expect("read");
    assert_eq!(loaded.len(), 2, "event 0 plus the recovered event 1");

    // 首次重写失败：恢复出来的事件**不能丢**（M1）。
    store.set_fail_append(true);
    let next = dsh_core::session::SessionEvent::from_json(
        &ignorable_envelope(
            "plugin:demo/record",
            2,
            serde_json::json!({ "note": "after" }),
        ),
        2,
    )
    .expect("a valid ignorable record");
    let error = block_on(handle.append(vec![Rc::new(next)], None))
        .expect_err("the injected append failure propagates");
    expect_error(&error, ErrorCode::PersistenceIo, &["append"]);
    // 盘上此刻只有完整帧里的那一条（撕裂帧已截掉、恢复记录还没写）；恢复记录仍在句柄里等着重写。
    let probe = block_on(backend.open(
        &id,
        SessionAccess::Read,
        SessionPersistenceOpenOptions::default(),
    ))
    .expect("open(Read) after the failed rewrite");
    let on_disk = block_on(probe.read(SessionLogOffset::new(0), None, None)).expect("read");
    assert_eq!(
        on_disk.len(),
        1,
        "only the complete frame is on disk so far"
    );
    block_on(probe.close()).expect("close the probe");

    // 恢复后重试：截断已经做过（幂等），恢复记录与新事件一起落盘，seq 连续。
    store.set_fail_append(false);
    block_on(handle.flush(None)).expect("the retry succeeds after the store recovers");
    let reader = block_on(backend.open(
        &id,
        SessionAccess::Read,
        SessionPersistenceOpenOptions::default(),
    ))
    .expect("open(Read) after the retry");
    let disk = block_on(reader.read(SessionLogOffset::new(0), None, None)).expect("read");
    assert_eq!(
        disk.len(),
        3,
        "events 0 / 1 (recovered) / 2 are all durable"
    );
    for (index, event) in disk.iter().enumerate() {
        assert_eq!(event.seq.get(), index as u64, "the log stays contiguous");
    }
    let memory: Vec<serde_json::Value> =
        block_on(handle.read(SessionLogOffset::new(0), None, None))
            .expect("read the memory view")
            .iter()
            .map(|event| event.to_json())
            .collect();
    let durable: Vec<serde_json::Value> = disk.iter().map(|event| event.to_json()).collect();
    assert_eq!(
        memory, durable,
        "the in-memory view and the durable log agree after the retry"
    );
    assert_eq!(
        frame_count(&path),
        4,
        "header frame + event 0 + recovered + new"
    );
    let logs = log_ctx.logger_service().history(100);
    assert!(
        logs.iter().any(|message| message
            .content
            .contains("recovered 1 records from a torn zstd frame")),
        "the recovered record is logged once the rewrite lands"
    );
    block_on(reader.close()).expect("close the reader");
    block_on(handle.close()).expect("close");
    std::fs::remove_dir_all(&root).expect("clean the temp root");
}

/// m6：物化已发布、只有会话目录 fsync 失败 → 不算「物化失败」，重试不撞 `store_duplicate_id`。
#[test]
fn p102_b15_published_without_dir_fsync_is_retryable() {
    let root = temp_root("b15-m6");
    let store = Rc::new(T5Store::new());
    let backend = JsonlSessionPersistence::with_store(
        JsonlConfig::new(&root).with_compression(JsonlCompression::None),
        Rc::clone(&store) as Rc<dyn JsonlFileStore>,
    );
    let log_ctx = cordis_core::Context::root();
    backend.attach_logger(log_ctx.logger("p102_b15_m6"));
    let header = fixed_header("s-m6", Some("/work/demo"), false);
    let path = log_path(&root, &header, JsonlCompression::None);
    let id = header.id.clone();
    let handle = block_on(backend.create(header, SessionPersistenceCreateOptions::default()))
        .expect("create");
    // 物化的 sync 次序：root 的父目录 / root / project / 临时文件 / 会话目录 —— 让**第 5 次**失败一次。
    store.fail_sync_at(5);
    let error = block_on(handle.append(vec![user_message_event(0, "hello")], None))
        .expect_err("the session directory fsync failure is reported");
    expect_error(&error, ErrorCode::PersistenceIo, &["fsync"]);
    assert_eq!(
        store.count("hard_link"),
        1,
        "the artifact was published once (no re-materialization)"
    );
    assert_eq!(
        line_count(&path),
        2,
        "the published artifact holds header + event"
    );
    assert!(
        !backend.is_pending(&id),
        "a published artifact is no longer pending"
    );
    // 重试：不重新物化（不会撞 store_duplicate_id），先补目录 fsync 再 fsync 文件。
    block_on(handle.flush(None)).expect("the retry settles the directory fsync and flushes");
    assert_eq!(line_count(&path), 2, "the event was not written twice");
    block_on(handle.append(vec![user_message_event(1, "again")], None))
        .expect("appends continue after the settled materialization");
    block_on(handle.flush(None)).expect("flush");
    assert_eq!(line_count(&path), 3, "header + 2 events, no duplicates");
    let reader = block_on(backend.open(
        &id,
        SessionAccess::Read,
        SessionPersistenceOpenOptions::default(),
    ))
    .expect("open(Read)");
    let events = block_on(reader.read(SessionLogOffset::new(0), None, None)).expect("read");
    assert_eq!(events.len(), 2, "a contiguous two-event log");
    assert_eq!(events[1].seq.get(), 1);
    block_on(reader.close()).expect("close the reader");
    block_on(handle.close()).expect("close");
    std::fs::remove_dir_all(&root).expect("clean the temp root");
}
/// 回滚自己也失败：**原错仍是主错**（`session.persistence_io`，码与消息不变），回滚错挂进 `context`，
/// 并记一次 warn（带路径 + 原错 + 回滚错）—— 落盘面不能因为「收拾残局也失败」把「为什么写失败」盖掉。
#[test]
fn p102_b15_rollback_failure_keeps_the_original_error() {
    let root = temp_root("b15-rollback");
    let store = Rc::new(T5Store::new());
    let backend = JsonlSessionPersistence::with_store(
        JsonlConfig::new(&root).with_compression(JsonlCompression::None),
        Rc::clone(&store) as Rc<dyn JsonlFileStore>,
    );
    let log_ctx = cordis_core::Context::root();
    backend.attach_logger(log_ctx.logger("p102_b15_rollback"));
    let header = fixed_header("s-rollback", Some("/work/demo"), false);
    let path = log_path(&root, &header, JsonlCompression::None);
    let handle = block_on(backend.create(header, SessionPersistenceCreateOptions::default()))
        .expect("create");
    block_on(handle.append(vec![user_message_event(0, "hello")], None))
        .expect("the first append materializes the session");
    assert_eq!(line_count(&path), 2, "header line + 1 event line");
    // 正例不空转：成功的追加不记回滚 warn。
    assert_eq!(
        log_ctx
            .logger_service()
            .history(100)
            .iter()
            .filter(|message| message
                .content
                .contains("rollback after a failed append also failed"))
            .count(),
        0,
        "a successful append logs no rollback warning"
    );

    // 追加失败 + 回滚（截断）也失败。
    store.set_fail_append(true);
    store.set_fail_truncate(true);
    let error = block_on(handle.append(vec![user_message_event(1, "again")], None))
        .expect_err("the injected append failure propagates");
    expect_error(
        &error,
        ErrorCode::PersistenceIo,
        &["\"append\" failed", "injected store failure"],
    );
    assert!(
        !error.message().contains("truncate"),
        "the original error stays the headline: {}",
        error.message()
    );
    let context = error
        .context()
        .expect("the rollback failure rides along as context");
    assert_eq!(
        context.code(),
        ErrorCode::PersistenceIo,
        "the rollback error keeps the same code"
    );
    assert!(
        context.message().contains("\"truncate\" failed")
            && context.message().contains(&path.display().to_string()),
        "the context names the rollback operation and the path: {}",
        context.message()
    );
    assert_eq!(
        store.count("truncate"),
        1,
        "the rollback was attempted once"
    );

    // 一次 warn：路径 + 原错 + 回滚错。
    let logs = log_ctx.logger_service().history(100);
    let warning = logs
        .iter()
        .find(|message| {
            message
                .content
                .contains("rollback after a failed append also failed")
        })
        .expect("the rollback failure is warned about");
    assert!(
        warning.content.contains(&path.display().to_string()),
        "the warning names the path: {}",
        warning.content
    );
    assert!(
        warning.content.contains("injected store failure"),
        "the warning carries the original error: {}",
        warning.content
    );
    assert!(
        warning.content.contains("\"truncate\" failed"),
        "the warning carries the rollback error: {}",
        warning.content
    );

    // 恢复之后重试照常：半批字节被截回去了（正例不空转）。
    store.set_fail_append(false);
    store.set_fail_truncate(false);
    block_on(handle.flush(None)).expect("the retry succeeds once the store recovers");
    assert_eq!(
        line_count(&path),
        3,
        "header line + 2 event lines after the retry"
    );
    block_on(handle.close()).expect("close");
    std::fs::remove_dir_all(&root).expect("clean the temp root");
}
