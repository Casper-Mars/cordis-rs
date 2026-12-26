//! P1-02 / T1：取消原语（方案 §6.1）——`CancelToken` 真值表 + `check()` 的 reason 进 context +
//! 「已取消不碰存储」（spy 接缝零调用）。

mod support;

use std::rc::Rc;

use dsh_core::cancel::{CancelReason, CancelToken};
use dsh_core::error::ErrorCode;
use dsh_core::session::SessionId;
use dsh_core::session_data::{
    OpenMode, SessionDataCreateOptions, SessionDataOpenOptions, SessionDataService,
};
use dsh_core::session_persistence::check_cancel;
use support::expect_error;
use support::persistence::SpyPersistence;
use support::runtime::block_on;

/// 真值表：未触发 / 触发 / 首个 reason 生效 / clone 共享槽 / `check()` 的码与 context。
#[test]
fn p1_02_cancel_token_truth_table() {
    let token = CancelToken::new();
    assert!(!token.is_cancelled(), "a fresh token is not cancelled");
    assert_eq!(token.reason(), None, "a fresh token has no reason");
    assert!(token.check().is_ok(), "check on a fresh token is Ok");
    assert!(!CancelToken::default().is_cancelled(), "Default == new");

    token.cancel(CancelReason::Caller);
    assert!(token.is_cancelled());
    assert_eq!(token.reason(), Some(CancelReason::Caller));
    let err = token.check().expect_err("check refuses after cancel");
    assert_eq!(err.code(), ErrorCode::Cancelled, "{err}");
    assert!(
        err.message().contains("caller"),
        "message names the reason, got: {}",
        err.message()
    );
    let context = err.context().expect("reason is carried in context");
    assert_eq!(context.code(), ErrorCode::Cancelled);
    assert!(
        context.message().contains("cancel reason: caller"),
        "context carries the reason, got: {}",
        context.message()
    );

    // 首个 reason 生效：之后再 cancel 不改写（AbortController 同款）。
    token.cancel(CancelReason::Timeout);
    assert_eq!(token.reason(), Some(CancelReason::Caller));

    // clone 共享同一个取消槽：任一份触发，所有份都看见。
    let clone = token.clone();
    assert!(clone.is_cancelled());
    assert_eq!(clone.reason(), Some(CancelReason::Caller));
    let fresh = CancelToken::new();
    let shared = fresh.clone();
    assert!(!shared.is_cancelled());
    shared.cancel(CancelReason::Other("epoch closed".to_string()));
    assert_eq!(
        fresh.reason(),
        Some(CancelReason::Other("epoch closed".to_string())),
        "cancelling through a clone reaches the original"
    );
    let err = fresh.check().expect_err("the shared token is cancelled");
    assert!(
        err.message().contains("other(epoch closed)"),
        "free-form reasons keep their text, got: {}",
        err.message()
    );

    // 理由的稳定短名与 Debug 面。
    assert_eq!(CancelReason::Caller.as_str(), "caller");
    assert_eq!(CancelReason::Disposed.as_str(), "disposed");
    assert_eq!(CancelReason::Unload.as_str(), "unload");
    assert_eq!(CancelReason::Timeout.as_str(), "timeout");
    assert_eq!(CancelReason::Other("x".to_string()).as_str(), "other");
    assert_eq!(CancelReason::Timeout.to_string(), "timeout");
    assert_eq!(CancelReason::Other("x".to_string()).to_string(), "other(x)");
    let debug = format!("{token:?}");
    assert!(
        debug.contains("reason: Some(Caller)"),
        "Debug shows the reason: {debug}"
    );
}

/// `check_cancel`（接缝的取消边界函数）：`None` / 未触发放行，已触发回 `session.cancelled`（带 id + 操作名）。
#[test]
fn p1_02_check_cancel_boundary() {
    let id = SessionId::new("s-boundary").expect("id");
    assert!(
        check_cancel(None, "open", &id).is_ok(),
        "no token never cancels"
    );
    let token = CancelToken::new();
    assert!(
        check_cancel(Some(&token), "open", &id).is_ok(),
        "an untriggered token never cancels"
    );
    token.cancel(CancelReason::Disposed);
    let err = check_cancel(Some(&token), "append", &id).expect_err("a triggered token refuses");
    expect_error(
        &err,
        ErrorCode::Cancelled,
        &["s-boundary", "append was not started", "reason: disposed"],
    );

    // 两条构造路径共用**同一句正文**（§6.1）：带操作名 + id 的这条与 `check()` 的最小形态
    // 只差开头那一截 `session "<id>" <operation>` / `the cancelled operation`。
    let shared = "was not started: the cancel token was already triggered (reason: disposed); no storage access was made";
    let minimal = token.check().expect_err("the token itself refuses too");
    assert_eq!(
        err.code(),
        minimal.code(),
        "both paths return session.cancelled"
    );
    assert_eq!(minimal.code(), ErrorCode::Cancelled);
    assert!(
        err.message()
            .contains(&format!("session \"{id}\" append {shared}")),
        "the boundary form names the operation and the id in front of the shared sentence: {}",
        err.message()
    );
    assert!(
        minimal.message().contains(shared),
        "the minimal form carries the very same sentence: {}",
        minimal.message()
    );
    assert!(
        !minimal.message().contains(&id.to_string()),
        "the minimal form has no session id in it: {}",
        minimal.message()
    );
}

/// 已取消的 `create` 不碰存储：spy 接缝一次调用都没有，回 `session.cancelled`（id + 操作名 + reason）。
#[test]
fn p1_02_cancelled_create_does_not_touch_storage() {
    let spy = Rc::new(SpyPersistence::new());
    let service = SessionDataService::new().with_persistence(spy.clone());
    let id = SessionId::new("s-cancel-create").expect("id");
    let token = CancelToken::new();
    token.cancel(CancelReason::Caller);
    let err = block_on(service.create_with_options(
        &id,
        None,
        SessionDataCreateOptions {
            cancel: Some(token),
            ..SessionDataCreateOptions::default()
        },
    ))
    .expect_err("a cancelled create must not reach the backend");
    expect_error(
        &err,
        ErrorCode::Cancelled,
        &[
            "s-cancel-create",
            "create was not started",
            "reason: caller",
            "no storage access was made",
        ],
    );
    assert_eq!(
        spy.total_calls(),
        0,
        "a cancelled create makes zero calls on the persistence seam"
    );
}

/// 已取消的 `open` 不碰存储（两种模式都算）：spy 接缝一次调用都没有。
#[test]
fn p1_02_cancelled_open_does_not_touch_storage() {
    let spy = Rc::new(SpyPersistence::new());
    let service = SessionDataService::new().with_persistence(spy.clone());
    let id = SessionId::new("s-cancel-open").expect("id");
    for mode in [OpenMode::Read, OpenMode::Write] {
        let token = CancelToken::new();
        token.cancel(CancelReason::Caller);
        let err = block_on(service.open_with_options(
            &id,
            SessionDataOpenOptions {
                mode,
                cancel: Some(token),
            },
        ))
        .expect_err("a cancelled open must not reach the backend");
        expect_error(
            &err,
            ErrorCode::Cancelled,
            &[
                "s-cancel-open",
                "open was not started",
                "reason: caller",
                "no storage access was made",
            ],
        );
    }
    assert_eq!(
        spy.total_calls(),
        0,
        "cancelled opens make zero calls on the persistence seam"
    );
    assert!(spy.open_calls().is_empty());
}
