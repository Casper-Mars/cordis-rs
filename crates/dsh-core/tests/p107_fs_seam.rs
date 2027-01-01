//! P1-07 / T1 · `fs` 接缝面的契约用例（方案 v1.0 §9.1 的 `p107_fs_seam.rs` 行：B1–B6；v1.1 §附录 A′ 追加 B71）。
//!
//! 七条具名用例（**名字逐字**，T7 的账本 `docs/parity-p1.md` §9.7 与 `TABLE_TEST` 按它们核对）：
//!
//! | 用例 | 账本行 | 判什么 |
//! |---|---|---|
//! | `p107_b1_target_and_error_vocab` | P107-B1 | 16 个 `FS_*` 码闭集齐；值的形状与相等比较；`FsKind` 无 `Symlink`、`FsPathKind` 有 |
//! | `p107_b2_errno_classification` | P107-B2 | errno 五类归类 + 消息前缀 `cannot <verb> "<display>": ` |
//! | `p107_b3_write_intent_chain` | P107-B3 | `fs/write-intent` 单槽：首个 `Some` 赢、第二个不被问、无人返回 ⇒ `None`、两形可构造 |
//! | `p107_b4_edit_intent_chain` | P107-B4 | `fs/edit-intent` 同形（返回版本守卫） |
//! | `p107_b5_observed_emit` | P107-B5 | `fs/observed` 同步 emit：按注册序、首个 `Err` 短路且第二个不被调 |
//! | `p107_b6_read_regular` | P107-B6 | `read_regular` 四态（`stream` 不读内容）+ trait 的五个默认实现（`watch` 消息逐字） |
//! | `p107_b71_delete_intent_chain` | P107-B71 | `fs/delete-intent` 单槽：首个返回版本守卫的赢、无监听者 ⇒ `None` |
//!
//! 判据口径（方案 §9.5）：**码稳定 + 关键片段**；只有 `watch` / `write_bytes` 两条默认拒绝的消息是
//! 上游基类逐字，所以整句比。桩后端在 `tests/support/fs_stub.rs`（**不是测试目标**）。

mod support;

use std::cell::{Cell, RefCell};
use std::io;
use std::rc::Rc;

use cordis_core::ErrorCode as KernelErrorCode;
use cordis_core::{Context, Inject};
use dsh_core::error::{DshError, ErrorCode};
use dsh_core::fs::{
    from_errno, FileSystem, FsDeleteOutcome, FsDirEntry, FsEditOutcome, FsEditRequest, FsErrorCode,
    FsFault, FsHookChain, FsInfo, FsKind, FsMoveOutcome, FsMoveSourceFailure, FsObservation,
    FsPathInfo, FsPathKind, FsRegularRead, FsTarget, FsTargetKey, FsVersion, FsWriteIntent,
    FsWriteOutcome, MoveOptions, WriteOperation, DELETE_INTENT_EVENT, EDIT_INTENT_EVENT,
    OBSERVED_EVENT, WRITE_INTENT_EVENT,
};
use dsh_core::fs_patch::PatchHunk;
use support::fs_stub::StubFs;
use support::runtime::block_on;

/// 一条目标（键 + 面向人的拼写）。
fn target(key: &str, display: &str) -> FsTarget {
    FsTarget::new(FsTargetKey::new(key), display)
}

/// 一条元数据（种类 + 可选尺寸，版本固定）。
fn info(kind: FsKind, size: Option<u64>) -> FsInfo {
    FsInfo {
        version: FsVersion::new("1:2:3:4:5"),
        kind,
        size,
    }
}

/// P107-B1：值的形状 + 16 个 `FS_*` 码的闭集（长度与逐码存在、逐字同上游 `FS_ERROR_CODES`）。
#[test]
fn p107_b1_target_and_error_vocab() {
    // (1) 16 码闭集：长度 + 逐码存在 + 互不重复。
    assert_eq!(
        FsErrorCode::ALL.len(),
        16,
        "fs must expose exactly 16 codes"
    );
    let spelled: Vec<&str> = FsErrorCode::ALL.iter().map(|code| code.as_str()).collect();
    let expected = [
        "FS_NOT_FOUND",
        "FS_NOT_DIRECTORY",
        "FS_NOT_TEXT",
        "FS_NOT_REGULAR_FILE",
        "FS_TOO_LARGE",
        "FS_PERMISSION_DENIED",
        "FS_SANDBOX_DENIED",
        "FS_IO_ERROR",
        "FS_STALE_VERSION",
        "FS_NOT_OBSERVED",
        "FS_AMBIGUOUS_EDIT",
        "FS_EDIT_NOT_FOUND",
        "FS_ABORTED",
        "FS_PATCH_MISMATCH",
        "FS_SAME_TARGET",
        "FS_ALREADY_EXISTS",
    ];
    for code in expected {
        assert!(spelled.contains(&code), "missing fs code {code}");
    }
    let mut unique = spelled.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), 16, "fs codes must not repeat");
    // 码串即 Display；失败面的 Display 是 `<CODE>: <message>`。
    assert_eq!(FsErrorCode::FsAborted.to_string(), "FS_ABORTED");
    let fault = FsFault::new(FsErrorCode::FsNotFound, "cannot read \"/w/a\": not found");
    assert_eq!(
        fault.to_string(),
        "FS_NOT_FOUND: cannot read \"/w/a\": not found"
    );
    assert_eq!(fault.code, FsErrorCode::FsNotFound);
    let _: &dyn std::error::Error = &fault;

    // (2) 身份与版本：newtype 可构造可比较；同一份值相等。
    let a = target("/w/a", "/w/a");
    assert_eq!(a, target("/w/a", "/w/a"));
    assert_ne!(a, target("/w/b", "/w/b"));
    assert_eq!(a.target_key.as_str(), "/w/a");
    assert_eq!(a.display_path, "/w/a");
    let v1 = FsVersion::new("1:2:3:4:5");
    assert_eq!(v1.as_str(), "1:2:3:4:5");
    assert_ne!(v1, FsVersion::new("1:2:3:4:6"));

    // (3) `FsObservation` 两形。
    let present = FsObservation::Present {
        version: v1.clone(),
    };
    assert_ne!(present, FsObservation::Absent);
    assert_eq!(
        present,
        FsObservation::Present {
            version: FsVersion::new("1:2:3:4:5")
        }
    );

    // (4) `FsKind`（跟符号链）= 三值、**永不** `Symlink`；`FsPathKind`（不跟）= 四值、含 `Symlink`。
    assert_eq!(FsKind::ALL.len(), 3);
    let kinds: Vec<&str> = FsKind::ALL.iter().map(|kind| kind.as_str()).collect();
    assert_eq!(kinds, vec!["file", "directory", "other"]);
    assert!(!kinds.contains(&"symlink"), "FsKind never reports symlink");
    assert_eq!(FsPathKind::ALL.len(), 4);
    let path_kinds: Vec<&str> = FsPathKind::ALL.iter().map(|kind| kind.as_str()).collect();
    assert_eq!(path_kinds, vec!["file", "directory", "symlink", "other"]);

    // (5) 元数据三型：`FsInfo` / `FsPathInfo` / `FsDirEntry` 可构造可比较。
    let file_info = info(FsKind::File, Some(12));
    assert_eq!(file_info, info(FsKind::File, Some(12)));
    assert_ne!(file_info, info(FsKind::Directory, None));
    let path_info = FsPathInfo {
        version: v1.clone(),
        kind: FsPathKind::Symlink,
        size: None,
    };
    assert_eq!(path_info.kind, FsPathKind::Symlink);
    let entry = FsDirEntry {
        name: "a.txt".to_string(),
        kind: FsKind::File,
        target: a.clone(),
        version: Some(v1.clone()),
        size: Some(12),
    };
    assert_eq!(entry.name, "a.txt");
    assert_eq!(entry.target, a);

    // (6) 守卫与请求：`FsWriteIntent` 两形；`FsEditRequest` 三字段。
    let create = FsWriteIntent::CreateIfAbsent;
    let replace = FsWriteIntent::ReplaceIfVersion {
        version: v1.clone(),
    };
    assert_ne!(create, replace);
    assert_eq!(
        replace,
        FsWriteIntent::ReplaceIfVersion {
            version: FsVersion::new("1:2:3:4:5")
        }
    );
    let edit = FsEditRequest {
        old_string: "old".to_string(),
        new_string: "new".to_string(),
        replace_all: true,
    };
    assert!(edit.replace_all);

    // (7) 结果形状：写 / 改 / 删 / 移 + 操作种类 + 移的源失败面 + `MoveOptions`。
    let write = FsWriteOutcome {
        operation: WriteOperation::Create,
        version: v1.clone(),
        before: None,
        after: "hello\n".to_string(),
    };
    assert_eq!(write.operation.as_str(), "create");
    assert_eq!(WriteOperation::Update.as_str(), "update");
    assert_ne!(write.operation, WriteOperation::Update);
    let edited = FsEditOutcome {
        version: v1.clone(),
        before: "old\n".to_string(),
        after: "new\n".to_string(),
    };
    assert_eq!(edited.after, "new\n");
    let deleted = FsDeleteOutcome {
        before: Some("gone\n".to_string()),
    };
    assert_eq!(deleted.before.as_deref(), Some("gone\n"));
    let source_failure = FsMoveSourceFailure {
        code: FsErrorCode::FsPermissionDenied,
        message: "cannot delete \"/w/a\": permission denied".to_string(),
    };
    let moved = FsMoveOutcome {
        source_before: Some("src\n".to_string()),
        destination: write.clone(),
        source_deleted: false,
        source_failure: Some(source_failure.clone()),
    };
    assert!(!moved.source_deleted);
    assert_eq!(
        moved.source_failure.as_ref().map(|failure| failure.code),
        Some(FsErrorCode::FsPermissionDenied)
    );
    let options = MoveOptions {
        hunks: Some(vec![PatchHunk {
            line_number: 1,
            context: None,
            old_lines: vec!["a".to_string()],
            new_lines: vec!["b".to_string()],
            is_end_of_file: false,
        }]),
        expected_source: Some(v1.clone()),
        expected_destination: Some(FsWriteIntent::CreateIfAbsent),
    };
    assert_eq!(options.hunks.as_ref().map(Vec::len), Some(1));
    assert_eq!(options.expected_source, Some(v1));
    assert_eq!(
        options.expected_destination,
        Some(FsWriteIntent::CreateIfAbsent)
    );
    assert_eq!(
        MoveOptions::default(),
        MoveOptions {
            hunks: None,
            expected_source: None,
            expected_destination: None,
        }
    );
}

/// P107-B2：errno 归类五类各一条 + 消息前缀 `cannot <verb> "<display>": `（上游 `fsErrorFromErrno`）。
#[test]
fn p107_b2_errno_classification() {
    let display = "/w/a.txt";
    let prefix = format!("cannot read \"{display}\": ");

    // ① ENOENT / ② ENOTDIR ⇒ FS_NOT_FOUND（同一条消息）。
    let missing = from_errno("read", display, &io::Error::from_raw_os_error(2));
    assert_eq!(missing.code, FsErrorCode::FsNotFound);
    assert_eq!(missing.message, format!("{prefix}not found"));
    let not_dir = from_errno("read", display, &io::Error::from_raw_os_error(20));
    assert_eq!(not_dir.code, FsErrorCode::FsNotFound);
    assert_eq!(not_dir.message, format!("{prefix}not found"));

    // ③ EACCES / ④ EPERM ⇒ FS_PERMISSION_DENIED。
    let denied = from_errno("read", display, &io::Error::from_raw_os_error(13));
    assert_eq!(denied.code, FsErrorCode::FsPermissionDenied);
    assert_eq!(denied.message, format!("{prefix}permission denied"));
    let perm = from_errno("read", display, &io::Error::from_raw_os_error(1));
    assert_eq!(perm.code, FsErrorCode::FsPermissionDenied);
    assert_eq!(perm.message, format!("{prefix}permission denied"));

    // ⑤ EISDIR ⇒ FS_NOT_REGULAR_FILE。
    let is_dir = from_errno("read", display, &io::Error::from_raw_os_error(21));
    assert_eq!(is_dir.code, FsErrorCode::FsNotRegularFile);
    assert_eq!(is_dir.message, format!("{prefix}not a regular file"));

    // ⑥ 其它 errno（EIO）⇒ FS_IO_ERROR + 原错消息。
    let io_error = io::Error::from_raw_os_error(5);
    let other = from_errno("read", display, &io_error);
    assert_eq!(other.code, FsErrorCode::FsIoError);
    assert_eq!(other.message, format!("{prefix}{io_error}"));
    assert!(other.message.starts_with(&prefix));

    // ⑦ 没有 errno 的 `io::Error`（例如 `ErrorKind::NotFound`）⇒ 不归类，走 FS_IO_ERROR + 原错消息。
    let no_errno = io::Error::new(io::ErrorKind::NotFound, "not an errno failure");
    let unclassified = from_errno("read", display, &no_errno);
    assert_eq!(unclassified.code, FsErrorCode::FsIoError);
    assert_eq!(
        unclassified.message,
        format!("{prefix}not an errno failure")
    );

    // verb 进消息前缀（`stat` / `list` / `delete` 同形）。
    let stat = from_errno("stat", display, &io::Error::from_raw_os_error(2));
    assert_eq!(
        stat.message,
        format!("cannot stat \"{display}\": not found")
    );
    let delete = from_errno("delete", display, &io::Error::from_raw_os_error(13));
    assert_eq!(
        delete.message,
        format!("cannot delete \"{display}\": permission denied")
    );
}

/// P107-B3：`fs/write-intent` 单槽 waterfall —— 首个返回意图的赢、第二个不被问、无人返回 ⇒ 无守卫写。
#[test]
fn p107_b3_write_intent_chain() {
    assert_eq!(WRITE_INTENT_EVENT, "fs/write-intent");
    let ctx = Context::root();
    let goal = target("/w/a.txt", "/w/a.txt");

    // (1) 两个监听者：第一个回 `Some(CreateIfAbsent)` 即赢，第二个**不被问**。
    let chain = FsHookChain::new();
    assert_eq!(
        chain.listener_counts(),
        [0, 0, 0, 0],
        "zero built-in listeners"
    );
    let second_calls = Rc::new(Cell::new(0usize));
    let first = chain
        .register_write_intent(&ctx, |_target, _actor| Some(FsWriteIntent::CreateIfAbsent))
        .expect("register first write-intent listener");
    let second = chain
        .register_write_intent(&ctx, {
            let second_calls = Rc::clone(&second_calls);
            move |_target, _actor| {
                second_calls.set(second_calls.get() + 1);
                Some(FsWriteIntent::ReplaceIfVersion {
                    version: FsVersion::new("v2"),
                })
            }
        })
        .expect("register second write-intent listener");
    assert_eq!(chain.listener_counts()[0], 2);
    assert_eq!(
        chain.write_intent(&goal, None),
        Some(FsWriteIntent::CreateIfAbsent)
    );
    assert_eq!(
        second_calls.get(),
        0,
        "the second listener must not be asked"
    );

    // (2) 摘掉第一个之后，第二个才被问到（Disposer 真的摘）。
    block_on(first.dispose());
    assert_eq!(chain.listener_counts()[0], 1);
    assert_eq!(
        chain.write_intent(&goal, None),
        Some(FsWriteIntent::ReplaceIfVersion {
            version: FsVersion::new("v2")
        })
    );
    assert_eq!(second_calls.get(), 1);
    block_on(second.dispose());
    assert_eq!(chain.listener_counts()[0], 0);
    assert_eq!(
        chain.write_intent(&goal, None),
        None,
        "no listener => no guard"
    );

    // (3) 回 `None` 的那位继续问下一位（`None` 不是决定）。
    let chain = FsHookChain::new();
    let pass_through_calls = Rc::new(Cell::new(0usize));
    let _pass = chain
        .register_write_intent(&ctx, {
            let calls = Rc::clone(&pass_through_calls);
            move |_target, _actor| {
                calls.set(calls.get() + 1);
                None
            }
        })
        .expect("register pass-through listener");
    let _taker = chain
        .register_write_intent(&ctx, |_target, _actor| {
            Some(FsWriteIntent::ReplaceIfVersion {
                version: FsVersion::new("v9"),
            })
        })
        .expect("register taking listener");
    assert_eq!(
        chain.write_intent(&goal, None),
        Some(FsWriteIntent::ReplaceIfVersion {
            version: FsVersion::new("v9")
        })
    );
    assert_eq!(pass_through_calls.get(), 1);

    // (4) 全 `None` ⇒ `None`（= 无守卫写，不是第三档）；`actor` 原样透传给监听者。
    let chain = FsHookChain::new();
    let seen_actor = Rc::new(Cell::new(false));
    let actor: Rc<dyn std::any::Any> = Rc::new(7u32);
    let _ = chain
        .register_write_intent(&ctx, {
            let seen_actor = Rc::clone(&seen_actor);
            move |_target, actor| {
                seen_actor.set(actor.is_some());
                None
            }
        })
        .expect("register actor probe");
    assert_eq!(chain.write_intent(&goal, Some(&actor)), None);
    assert!(seen_actor.get(), "the actor must reach the listener");

    // (5) 已 dispose 的 ctx 上注册被拒（`lifecycle.inactive_effect`）且**不进表**（hooks.rs 口径第 6 条）。
    let disposed_ctx: Rc<RefCell<Option<Context>>> = Rc::new(RefCell::new(None));
    let slot = Rc::clone(&disposed_ctx);
    let fiber = ctx
        .inject(Inject::none(), move |ctx| {
            *slot.borrow_mut() = Some(ctx);
            Box::pin(async { Ok(()) })
        })
        .expect("inject ctx holder");
    block_on(fiber.await_settled()).expect("holder active");
    block_on(fiber.dispose());
    let dead = disposed_ctx
        .borrow()
        .clone()
        .expect("the inject closure captured its ctx");
    let chain = FsHookChain::new();
    let write_err = chain
        .register_write_intent(&dead, |_target, _actor| Some(FsWriteIntent::CreateIfAbsent))
        .expect_err("registration on a disposed ctx must fail");
    assert_eq!(
        write_err.code,
        KernelErrorCode::LifecycleInactiveEffect,
        "the rejection is the kernel's inactive-effect gate: {write_err}"
    );
    let observed_err = chain
        .register_observed(&dead, |_target, _observation, _actor| Ok(()))
        .expect_err("registration on a disposed ctx must fail");
    assert_eq!(
        observed_err.code,
        KernelErrorCode::LifecycleInactiveEffect,
        "the rejection is the kernel's inactive-effect gate: {observed_err}"
    );
    assert_eq!(
        chain.listener_counts(),
        [0, 0, 0, 0],
        "a rejected registration leaves no listener behind"
    );
}

/// P107-B4：`fs/edit-intent` 同形（返回版本守卫）—— 首个 `Some(version)` 赢、无监听者 ⇒ `None`。
#[test]
fn p107_b4_edit_intent_chain() {
    assert_eq!(EDIT_INTENT_EVENT, "fs/edit-intent");
    let ctx = Context::root();
    let goal = target("/w/a.txt", "/w/a.txt");

    // (1) 无监听者 ⇒ `None`（无守卫编辑）。
    let empty = FsHookChain::new();
    assert_eq!(empty.edit_intent(&goal, None), None);

    // (2) 两个监听者：首个 `Some(version)` 赢，第二个不被问。
    let chain = FsHookChain::new();
    let second_calls = Rc::new(Cell::new(0usize));
    let _first = chain
        .register_edit_intent(&ctx, |_target, _actor| Some(FsVersion::new("v3")))
        .expect("register first edit-intent listener");
    let _second = chain
        .register_edit_intent(&ctx, {
            let second_calls = Rc::clone(&second_calls);
            move |_target, _actor| {
                second_calls.set(second_calls.get() + 1);
                Some(FsVersion::new("v4"))
            }
        })
        .expect("register second edit-intent listener");
    assert_eq!(chain.listener_counts()[1], 2);
    assert_eq!(chain.edit_intent(&goal, None), Some(FsVersion::new("v3")));
    assert_eq!(
        second_calls.get(),
        0,
        "the second listener must not be asked"
    );

    // (3) 回 `None` 的监听者不占槽：下一位给出守卫。
    let chain = FsHookChain::new();
    let _abstain = chain
        .register_edit_intent(&ctx, |_target, _actor| None)
        .expect("register abstaining listener");
    let _taker = chain
        .register_edit_intent(&ctx, |_target, _actor| Some(FsVersion::new("v5")))
        .expect("register taking listener");
    assert_eq!(chain.edit_intent(&goal, None), Some(FsVersion::new("v5")));

    // (4) 全 `None` ⇒ `None`。
    let chain = FsHookChain::new();
    let _ = chain
        .register_edit_intent(&ctx, |_target, _actor| None)
        .expect("register lone abstaining listener");
    assert_eq!(chain.edit_intent(&goal, None), None);
}

/// P107-B5：`fs/observed` 同步 emit —— 按注册序跑；监听者失败让调用失败，首个 `Err` 短路。
#[test]
fn p107_b5_observed_emit() {
    assert_eq!(OBSERVED_EVENT, "fs/observed");
    let ctx = Context::root();
    let goal = target("/w/a.txt", "/w/a.txt");
    let present = FsObservation::Present {
        version: FsVersion::new("v1"),
    };

    // (1) 两个监听者按注册序跑、都回 `Ok` ⇒ `Ok`。
    let chain = FsHookChain::new();
    let order = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let _first = chain
        .register_observed(&ctx, {
            let order = Rc::clone(&order);
            move |_target, observation, _actor| {
                assert_eq!(
                    observation,
                    &FsObservation::Present {
                        version: FsVersion::new("v1")
                    }
                );
                order.borrow_mut().push("first");
                Ok(())
            }
        })
        .expect("register first observed listener");
    let _second = chain
        .register_observed(&ctx, {
            let order = Rc::clone(&order);
            move |_target, _observation, _actor| {
                order.borrow_mut().push("second");
                Ok(())
            }
        })
        .expect("register second observed listener");
    assert_eq!(chain.listener_counts()[3], 2);
    chain
        .emit_observed(&goal, &present, None)
        .expect("both listeners accept");
    assert_eq!(&*order.borrow(), &["first", "second"]);

    // (2) 第一个回 `Err` ⇒ 立即返回那一条、第二个**不被调**。
    let chain = FsHookChain::new();
    let second_calls = Rc::new(Cell::new(0usize));
    let _failing = chain
        .register_observed(&ctx, |_target, _observation, _actor| {
            Err(DshError::new(
                ErrorCode::Cancelled,
                "observed listener refused this observation",
            ))
        })
        .expect("register failing observed listener");
    let _never_called = chain
        .register_observed(&ctx, {
            let second_calls = Rc::clone(&second_calls);
            move |_target, _observation, _actor| {
                second_calls.set(second_calls.get() + 1);
                Ok(())
            }
        })
        .expect("register second observed listener");
    let err = chain
        .emit_observed(&goal, &FsObservation::Absent, None)
        .expect_err("the first listener's error must fail the call");
    assert_eq!(err.code(), ErrorCode::Cancelled);
    assert_eq!(err.message(), "observed listener refused this observation");
    assert_eq!(second_calls.get(), 0, "the second listener must not run");

    // (3) 没有监听者 ⇒ `Ok`（零内建监听者，不变式 I14）。
    let empty = FsHookChain::new();
    assert!(empty.emit_observed(&goal, &present, None).is_ok());
}

/// P107-B6：`read_regular` 四态（`stream` **不读内容**）+ trait 的五个默认实现（桩后端验）。
#[test]
fn p107_b6_read_regular() {
    // (1) absent：`stat` 回 `None` ⇒ `Absent`，不读内容。
    let stub = StubFs::new("/w/a.txt", "/w/a.txt");
    let absent = stub
        .read_regular("/w/a.txt", None, None, None)
        .expect("absent read");
    match absent {
        FsRegularRead::Absent { target } => assert_eq!(target.display_path, "/w/a.txt"),
        other => panic!("expected Absent, got {other:?}"),
    }
    assert_eq!(stub.resolve_calls(), 1);
    assert_eq!(stub.stat_calls(), 1);
    assert_eq!(stub.read_text_calls(), 0);

    // (2) not-file：目录（非普通文件）⇒ `NotFile`，不读内容。
    let stub = StubFs::new("/w/dir", "/w/dir");
    stub.set_info(Some(info(FsKind::Directory, None)));
    let not_file = stub
        .read_regular("/w/dir", None, None, Some(0))
        .expect("directory read");
    match not_file {
        FsRegularRead::NotFile { target, info } => {
            assert_eq!(target.display_path, "/w/dir");
            assert_eq!(info.kind, FsKind::Directory);
        }
        other => panic!("expected NotFile, got {other:?}"),
    }
    assert_eq!(stub.read_text_calls(), 0);

    // (3) stream：普通文件且 `size >= stream_min_size` ⇒ `Stream`，**不读内容**。
    let stub = StubFs::new("/w/big.txt", "/w/big.txt");
    stub.set_info(Some(info(FsKind::File, Some(100))));
    stub.set_content("never read");
    let stream = stub
        .read_regular("/w/big.txt", None, None, Some(100))
        .expect("streaming read");
    match stream {
        FsRegularRead::Stream { target, info } => {
            assert_eq!(target.display_path, "/w/big.txt");
            assert_eq!(info.size, Some(100));
        }
        other => panic!("expected Stream, got {other:?}"),
    }
    assert_eq!(
        stub.read_text_calls(),
        0,
        "stream must not read the content"
    );

    // (4) file：低于阈值（或没给阈值 / size 未知）⇒ 整读 `File`。
    let stub = StubFs::new("/w/small.txt", "/w/small.txt");
    stub.set_info(Some(info(FsKind::File, Some(10))));
    stub.set_content("hello\n");
    let file = stub
        .read_regular("/w/small.txt", None, None, Some(64))
        .expect("whole read");
    match file {
        FsRegularRead::File {
            target,
            info,
            content,
        } => {
            assert_eq!(target.display_path, "/w/small.txt");
            assert_eq!(info.kind, FsKind::File);
            assert_eq!(content, "hello\n");
        }
        other => panic!("expected File, got {other:?}"),
    }
    assert_eq!(stub.read_text_calls(), 1);
    // 没给阈值 ⇒ 永远整读。
    let stub = StubFs::new("/w/any.txt", "/w/any.txt");
    stub.set_info(Some(info(FsKind::File, Some(u64::MAX / 2))));
    stub.set_content("x");
    assert!(matches!(
        stub.read_regular("/w/any.txt", None, None, None)
            .expect("no threshold read"),
        FsRegularRead::File { .. }
    ));
    assert_eq!(stub.read_text_calls(), 1);
    // `size` 未知 ⇒ 不流式（阈值比较只在已知时成立）⇒ 整读。
    let stub = StubFs::new("/w/unknown.txt", "/w/unknown.txt");
    stub.set_info(Some(info(FsKind::File, None)));
    stub.set_content("y");
    assert!(matches!(
        stub.read_regular("/w/unknown.txt", None, None, Some(1))
            .expect("unknown size read"),
        FsRegularRead::File { .. }
    ));
    assert_eq!(stub.read_text_calls(), 1);

    // (5) 五个默认实现都走 trait 缺省（桩一个字都没覆盖）。
    let stub = StubFs::new("/w/a.txt", "/w/a.txt");
    assert_eq!(stub.process_path_from_host_path("/host/a.txt"), None);
    assert_eq!(stub.sandbox_mode(), None);
    let write_bytes = stub
        .write_bytes(
            &target("/w/a.txt", "/w/a.txt"),
            b"raw bytes",
            None,
            None,
            None,
        )
        .expect_err("the default write_bytes rejects");
    assert_eq!(write_bytes.code, FsErrorCode::FsIoError);
    assert_eq!(
        write_bytes.message,
        "This filesystem provider cannot write bytes."
    );
    let mut changed = |_fault: Option<&FsFault>| {};
    let watch = match stub.watch(&target("/w/a.txt", "/w/a.txt"), &mut changed, None) {
        Ok(_) => panic!("the default watch must reject"),
        Err(fault) => fault,
    };
    assert_eq!(watch.code, FsErrorCode::FsIoError);
    assert_eq!(
        watch.message,
        "Filesystem watching is not supported by this provider."
    );
}

/// P107-B71：`fs/delete-intent` 单槽 waterfall —— 首个返回版本守卫的监听者赢；无人返回 ⇒ 无守卫。
#[test]
fn p107_b71_delete_intent_chain() {
    assert_eq!(DELETE_INTENT_EVENT, "fs/delete-intent");
    let ctx = Context::root();
    let goal = target("/w/a.txt", "/w/a.txt");

    // (1) 两个监听者：首个 `Some(version)` 赢，第二个不被问。
    let chain = FsHookChain::new();
    let second_calls = Rc::new(Cell::new(0usize));
    let _first = chain
        .register_delete_intent(&ctx, |_target, _actor| Some(FsVersion::new("v7")))
        .expect("register first delete-intent listener");
    let _second = chain
        .register_delete_intent(&ctx, {
            let second_calls = Rc::clone(&second_calls);
            move |_target, _actor| {
                second_calls.set(second_calls.get() + 1);
                Some(FsVersion::new("v8"))
            }
        })
        .expect("register second delete-intent listener");
    assert_eq!(chain.listener_counts()[2], 2);
    assert_eq!(chain.delete_intent(&goal, None), Some(FsVersion::new("v7")));
    assert_eq!(
        second_calls.get(),
        0,
        "the second listener must not be asked"
    );

    // (2) 无监听者 ⇒ `None`（无守卫删除）。
    let empty = FsHookChain::new();
    assert_eq!(empty.delete_intent(&goal, None), None);

    // (3) 回 `None` 的监听者不占槽：下一位的版本守卫生效；全 `None` ⇒ `None`。
    let chain = FsHookChain::new();
    let _abstain = chain
        .register_delete_intent(&ctx, |_target, _actor| None)
        .expect("register abstaining listener");
    let _taker = chain
        .register_delete_intent(&ctx, |_target, _actor| Some(FsVersion::new("v9")))
        .expect("register taking listener");
    assert_eq!(chain.delete_intent(&goal, None), Some(FsVersion::new("v9")));

    let chain = FsHookChain::new();
    let _ = chain
        .register_delete_intent(&ctx, |_target, _actor| None)
        .expect("register lone abstaining listener");
    assert_eq!(chain.delete_intent(&goal, None), None);

    // (4) `fs/delete-intent` 与 `fs/edit-intent` 是两条**独立**的槽（链互不串）。
    let chain = FsHookChain::new();
    let _edit = chain
        .register_edit_intent(&ctx, |_target, _actor| Some(FsVersion::new("edit")))
        .expect("register edit-intent listener");
    assert_eq!(chain.delete_intent(&goal, None), None);
    assert_eq!(chain.edit_intent(&goal, None), Some(FsVersion::new("edit")));
}
