//! P1-02 / T5 · P102-B21：持久 SessionData（方案 §6.4 / §7.3）——`create`（句柄绑定、未落盘后缀 flush）、
//! `open(Write)`（句柄绑定 + 写回）、`open(Read)`（只读快照，没有句柄）、`flush`（未落盘后缀，幂等）、
//! `close`（先 flush 再关句柄，幂等；放掉写所有权）。

mod support;

use dsh_core::error::ErrorCode;
use dsh_core::session::{ConstructionMode, SessionHeaderMeta, SessionId, UnixMillis};
use dsh_core::session_data::OpenMode;
use dsh_core::session_persistence_jsonl::layout::JsonlCompression;
use support::expect_error;
use support::jsonl::temp_root;
use support::persistence::user_message_event;
use support::runtime::{block_on, user_input};
use support::t5::{artifact_path, line_count, mount_jsonl};
use support::TIME;

fn meta() -> SessionHeaderMeta {
    SessionHeaderMeta {
        cwd: Some("/work/demo".to_string()),
        created_at: Some(UnixMillis::new(TIME)),
        ..SessionHeaderMeta::default()
    }
}

/// 持久 SessionData 的整条生命周期。
#[test]
fn p102_b21_persisted_data_lifecycle() {
    let root = temp_root("b21");
    let stack = mount_jsonl(&root, JsonlCompression::None);
    let id = SessionId::new("s-persisted").expect("session id");
    let path = artifact_path(
        &root,
        &dsh_core::session::build_session_header(&id, &meta()).expect("header"),
        JsonlCompression::None,
    );

    // ---- create：句柄绑在数据里，磁盘上还没有字节 ----
    let data = block_on(stack.data.create(&id, Some(meta()))).expect("create data");
    assert_eq!(data.seq().get(), 0, "a fresh create starts empty");
    assert!(
        stack.backend.has_writer(&id),
        "create owns the write handle"
    );
    assert!(!path.exists(), "create materializes nothing");

    // ---- flush：未落盘后缀 / 空会话的 header 行（幂等） ----
    block_on(data.flush()).expect("flush a fresh data");
    assert_eq!(
        line_count(&path),
        1,
        "flushing an empty session materializes the header line"
    );
    block_on(data.flush()).expect("flush is idempotent");
    assert_eq!(line_count(&path), 1, "a second flush appends nothing");

    // ---- 进表：live 事件由后端的 session/event 监听经同一个句柄写 ----
    let session = stack
        .sessions
        .prepare(data.clone(), ConstructionMode::Create)
        .expect("prepare");
    let entered = stack.sessions.enter(session.clone()).expect("enter");
    stack.sessions.announce(&session).expect("announce");
    session.append(user_input("m-0", "hello")).expect("append");
    session.append(user_input("m-1", "again")).expect("append");
    assert_eq!(line_count(&path), 3, "header + 2 live events");
    // 数据层的 flush 与 live 路由撞在一起：未落盘后缀是已写的那两条 → 幂等跳过（不重复写）。
    block_on(data.flush()).expect("flush after live writes is idempotent");
    assert_eq!(line_count(&path), 3, "no duplicate lines");

    // ---- close：先 flush 再关句柄（幂等），放掉写所有权 ----
    block_on(data.close()).expect("close");
    assert!(
        !stack.backend.has_writer(&id),
        "close releases the write ownership"
    );
    assert_eq!(line_count(&path), 3, "close writes nothing new");
    block_on(data.close()).expect("close is idempotent");
    entered.detach();

    // ---- open(Write)：句柄重新绑上，flush 把新事件写下去 ----
    let write = block_on(stack.data.open(&id, OpenMode::Write)).expect("open(Write)");
    assert_eq!(write.seq().get(), 2, "the stored log is read back");
    write
        .append(&[user_message_event(2, "third")])
        .expect("append to the in-memory log");
    assert_eq!(line_count(&path), 3, "data.append alone touches no storage");
    block_on(write.flush()).expect("flush the unstored suffix");
    assert_eq!(line_count(&path), 4, "flush stores the unstored suffix");
    block_on(write.flush()).expect("flush is idempotent");
    assert_eq!(line_count(&path), 4, "a second flush stores nothing");
    block_on(write.close()).expect("close the write data");
    assert!(
        !stack.backend.has_writer(&id),
        "close releases the write ownership again"
    );

    // ---- open(Read)：只读快照（没有句柄、拒绝 append、flush / close 空操作） ----
    let read = block_on(stack.data.open(&id, OpenMode::Read)).expect("open(Read)");
    assert_eq!(read.seq().get(), 3, "the read open sees every stored event");
    let error = read.append(&[]).expect_err("a read open refuses appends");
    expect_error(
        &error,
        ErrorCode::DataReadonly,
        &["s-persisted", "read-only"],
    );
    block_on(read.flush()).expect("a read data has no handle: flush is a no-op");
    block_on(read.close()).expect("a read data has no handle: close is a no-op");
    assert_eq!(line_count(&path), 4, "read opens never write");

    stack.unload();
    std::fs::remove_dir_all(&root).expect("clean the temp root");
}
