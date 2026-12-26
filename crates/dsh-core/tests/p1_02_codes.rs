//! P1-02 / T1：码表自检（ALL 29 → 37）与 8 个新码各一条负例（方案 §6.6 的「消息必须含」）。
//!
//! 负例打的是 `session_persistence::errors` 的构造函数（本卡没有后端实现，拒绝面文案在这里定形，
//! T2 起的后端只调它们）；每条断言 = 码 + 消息里的路径 / id / 规则 / 期望值片段。

mod support;

use std::path::Path;

use dsh_core::cancel::CancelReason;
use dsh_core::error::ErrorCode;
use dsh_core::session::SessionId;
use dsh_core::session_persistence::errors;
use support::expect_error;

fn id(value: &str) -> SessionId {
    SessionId::new(value).expect("session id")
}

/// 码表自检：`ALL` 37 个、字符串两两不同、8 个新码的稳定字符串逐字对齐 §6.6。
#[test]
fn p1_02_error_code_table_has_37_codes() {
    assert_eq!(ErrorCode::ALL.len(), 37, "P1-01 的 29 个 + P1-02 的 8 个");
    let mut names: Vec<&str> = ErrorCode::ALL.iter().map(|code| code.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), 37, "every code has a distinct stable string");
    let new_codes = [
        (
            ErrorCode::PersistenceNotFound,
            "session.persistence_not_found",
        ),
        (ErrorCode::PersistenceOwned, "session.persistence_owned"),
        (ErrorCode::PersistenceClosed, "session.persistence_closed"),
        (ErrorCode::PersistenceIo, "session.persistence_io"),
        (ErrorCode::FormatUnsupported, "session.format_unsupported"),
        (ErrorCode::Cancelled, "session.cancelled"),
        (
            ErrorCode::MigrationSourceChanged,
            "session.migration_source_changed",
        ),
        (ErrorCode::MigrationConflict, "session.migration_conflict"),
    ];
    for (code, expected) in new_codes {
        assert_eq!(code.as_str(), expected, "stable string of {expected}");
        assert_eq!(code.to_string(), expected, "Display of {expected}");
        assert!(
            ErrorCode::ALL.contains(&code),
            "{expected} is listed in ALL"
        );
    }
}

/// `session.persistence_not_found`：id + 根目录 + 「只认规范世代文件名」+ 期望的文件名。
#[test]
fn p1_02_code_persistence_not_found() {
    let root = Path::new("/var/lib/dsh/sessions");
    let err = errors::persistence_not_found(&id("s-missing"), root);
    expect_error(
        &err,
        ErrorCode::PersistenceNotFound,
        &[
            "s-missing",
            "/var/lib/dsh/sessions",
            "expected a canonical generation file",
            "session.v4.jsonl",
            "only recognises canonical generation file names",
        ],
    );
}

/// `session.persistence_owned`：进程内写句柄那一支（id + 谁的锁）；跨进程 `session.lock` 那一支（id + 锁路径）。
#[test]
fn p1_02_code_persistence_owned() {
    let err = errors::persistence_owned_in_process(&id("s-owned"));
    expect_error(
        &err,
        ErrorCode::PersistenceOwned,
        &[
            "s-owned",
            "in-process write handle",
            "expected at most one write handle per session id",
        ],
    );
    let lock = Path::new("/var/lib/dsh/sessions/--p--/s-owned/session.lock");
    let err = errors::persistence_owned_by_lock(&id("s-owned"), lock);
    expect_error(
        &err,
        ErrorCode::PersistenceOwned,
        &[
            "s-owned",
            "session.lock",
            "/var/lib/dsh/sessions/--p--/s-owned/session.lock",
            "held by another writer",
            "expected an unlocked lease",
        ],
    );
}

/// `session.persistence_closed`：id + 操作名 + 「关闭后不许」。
#[test]
fn p1_02_code_persistence_closed() {
    let err = errors::persistence_closed(&id("s-closed"), "append");
    expect_error(
        &err,
        ErrorCode::PersistenceClosed,
        &[
            "s-closed",
            "append is not allowed after close",
            "expected an open handle",
            "close itself is idempotent",
        ],
    );
}

/// `session.persistence_io`：操作名 + 路径 + 原错。
#[test]
fn p1_02_code_persistence_io() {
    let path = Path::new("/var/lib/dsh/sessions/--p--/s-io/session.v4.jsonl");
    let err = errors::persistence_io("append", path, "No space left on device (os error 28)");
    expect_error(
        &err,
        ErrorCode::PersistenceIo,
        &[
            "append",
            "/var/lib/dsh/sessions/--p--/s-io/session.v4.jsonl",
            "No space left on device (os error 28)",
        ],
    );
}

/// `session.format_unsupported`：路径 + 版本或编码 + 方向。
#[test]
fn p1_02_code_format_unsupported() {
    let path = Path::new("/var/lib/dsh/sessions/--p--/s-fmt/session.v5.jsonl");
    let err = errors::format_unsupported(
        path,
        "version 5 (this build reads up to v4)",
        "upgrade only: refuse to downgrade",
    );
    expect_error(
        &err,
        ErrorCode::FormatUnsupported,
        &[
            "/var/lib/dsh/sessions/--p--/s-fmt/session.v5.jsonl",
            "version 5",
            "upgrade only: refuse to downgrade",
        ],
    );
    // 迁移段拒（另一条方向）
    let err = errors::format_unsupported(
        path,
        "retired shape: request/header.reason == \"fallback\"",
        "migration segment v2 -> v3 rejected",
    );
    expect_error(
        &err,
        ErrorCode::FormatUnsupported,
        &[
            "request/header.reason",
            "migration segment v2 -> v3 rejected",
        ],
    );
}

/// `session.cancelled`：操作名 + id + reason，reason 同时进 context。
#[test]
fn p1_02_code_cancelled() {
    let err = errors::cancelled("open", &id("s-cancelled"), &CancelReason::Caller);
    expect_error(
        &err,
        ErrorCode::Cancelled,
        &[
            "s-cancelled",
            "open was not started",
            "reason: caller",
            "no storage access was made",
        ],
    );
    let context = err.context().expect("reason is carried in context");
    assert_eq!(context.code(), ErrorCode::Cancelled);
    assert!(
        context.message().contains("caller"),
        "context must carry the reason, got: {}",
        context.message()
    );
}

/// `session.migration_source_changed`：id + 源路径 + 哪个子会话 / 哪种变化。
#[test]
fn p1_02_code_migration_source_changed() {
    let source = Path::new("/var/lib/dsh/sessions/--p--/s-parent/session.v3.jsonl");
    let err = errors::migration_source_changed(
        &id("s-parent"),
        source,
        "child session \"s-child-2\" appeared in the parent's child set",
    );
    expect_error(
        &err,
        ErrorCode::MigrationSourceChanged,
        &[
            "s-parent",
            "/var/lib/dsh/sessions/--p--/s-parent/session.v3.jsonl",
            "s-child-2",
            "appeared in the parent's child set",
            "nothing was published",
        ],
    );
}

/// `session.migration_conflict`：id + 目标路径 + 「另一个进程先发布」。
#[test]
fn p1_02_code_migration_conflict() {
    let target = Path::new("/var/lib/dsh/sessions/--p--/s-mig/session.v4.jsonl");
    let err = errors::migration_conflict(&id("s-mig"), target);
    expect_error(
        &err,
        ErrorCode::MigrationConflict,
        &[
            "s-mig",
            "/var/lib/dsh/sessions/--p--/s-mig/session.v4.jsonl",
            "already exists",
            "another writer published it first",
        ],
    );
}
