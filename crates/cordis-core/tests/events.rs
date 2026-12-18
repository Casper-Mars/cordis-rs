//! S-EVT-01–08：EventBus 与派发语义（K8、K9；设计 §6.6 / §7.2 / §8.4 / §10.1）。
//!
//! 每条用例名带 ID，行为断言见 docs/test-baseline.md 与设计 §10.1 的 S-EVT 组。
//! 另外补了四条不在 ID 表里的断言（监听归 fiber、prepend、注册门、签名冲突），
//! 都点明它们是哪条设计约束的落点。

mod support;

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::rc::Rc;
use std::task::Poll;

use cordis_core::internal::{self, UpdateDecision, UpdateEvent};
use cordis_core::{
    Context, CordisError, Disposer, ErrorCode, Event, EventScope, FiberState, Hook, HookOptions,
    Next,
};
use serde_json::{json, Value};
use support::{flag_waker, poll_once, RecordingSink, TestDriver, TestPlugin};

/// 测试事件的参数类型（同名字不同参数类型 = 签名冲突）。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Ping {
    n: i32,
}

/// plain 形态用的事件（`emit` / `parallel`）。
fn ping() -> Event<Ping> {
    Event::new("test/ping")
}

/// query 形态用的事件（`serial` / `bail`，返回 `i32`）。
fn ask() -> Event<Ping> {
    Event::new("test/ask")
}

/// waterfall 形态用的事件（返回 `i32`）。
fn pipe() -> Event<Ping> {
    Event::new("test/pipe")
}

/// 把一段未来驱动到完成（这些未来都不依赖执行器队列）。
fn drive<F: Future>(fut: F) -> F::Output {
    let (waker, _) = flag_waker();
    let mut fut = Box::pin(fut);
    for _ in 0..1000 {
        if let Poll::Ready(value) = poll_once(&mut fut, &waker) {
            return value;
        }
    }
    panic!("drive: 未来在 1000 次 poll 内没有完成");
}

/// S-EVT-01 · K8：五种派发（emit / parallel / serial / bail / waterfall）各走一遍。
#[test]
fn s_evt_01_five_dispatch_modes() {
    let root = Context::root();
    let log: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));

    // plain 形态：emit 与 parallel 都跑完所有监听（注册序）
    for tag in ["a", "b"] {
        let log = log.clone();
        root.on(
            ping(),
            Hook::plain(move |payload: &Ping| {
                log.borrow_mut().push(format!("plain-{tag}:{}", payload.n));
                Ok(())
            }),
        )
        .unwrap();
    }
    root.emit(&ping(), Ping { n: 1 }, EventScope::Unfiltered)
        .unwrap();
    assert_eq!(log.borrow().as_slice(), ["plain-a:1", "plain-b:1"]);
    drive(root.parallel(&ping(), Ping { n: 2 }, EventScope::Unfiltered)).unwrap();
    assert_eq!(
        log.borrow().as_slice(),
        ["plain-a:1", "plain-b:1", "plain-a:2", "plain-b:2"]
    );

    // query 形态：serial / bail 顺序跑，首个 `Some` 值即停（isBailed 的 Rust 形态）
    let third_ran = Rc::new(Cell::new(false));
    root.on(ask(), Hook::query::<i32, _>(|_: &Ping| Ok(None)))
        .unwrap();
    // 只有 n > 0 才 bail：n <= 0 时让过，好验「没人 bail 就返回 None」那一支
    root.on(
        ask(),
        Hook::query::<i32, _>(|payload: &Ping| {
            Ok(if payload.n > 0 {
                Some(payload.n * 10)
            } else {
                None
            })
        }),
    )
    .unwrap();
    {
        let third_ran = third_ran.clone();
        root.on(
            ask(),
            Hook::query::<i32, _>(move |_: &Ping| {
                third_ran.set(true);
                Ok(None)
            }),
        )
        .unwrap();
    }
    let bailed: Option<i32> = root
        .bail(&ask(), Ping { n: 3 }, EventScope::Unfiltered)
        .unwrap();
    assert_eq!(bailed, Some(30));
    assert!(!third_ran.get(), "首个 bail 值之后的监听不再执行");
    let serial: Option<i32> =
        drive(root.serial(&ask(), Ping { n: 4 }, EventScope::Unfiltered)).unwrap();
    assert_eq!(
        serial,
        Some(40),
        "serial 与 bail 同一语义（入口一个异步一个同步）"
    );
    // 没人 bail：全部跑完，返回 None
    let bailed: Option<i32> = root
        .bail(&ask(), Ping { n: 0 }, EventScope::Unfiltered)
        .unwrap();
    assert_eq!(bailed, None, "没人 bail 时返回 None");
    assert!(third_ran.get(), "前面的监听让过之后，后面的监听才跑");

    // waterfall 形态：注册序在前的是外层，它的 next 返回后面全部 hook + 终端的结果
    root.on(
        pipe(),
        Hook::waterfall::<i32, _>(|_payload: &Ping, next: Next<i32>| {
            let value = next.call()?;
            Ok(value + 1)
        }),
    )
    .unwrap();
    root.on(
        pipe(),
        Hook::waterfall::<i32, _>(|_payload: &Ping, next: Next<i32>| next.call()),
    )
    .unwrap();
    let out = root
        .waterfall(&pipe(), Ping { n: 0 }, EventScope::Unfiltered, || 41)
        .unwrap();
    assert_eq!(out, 42, "外层 +1、内层让过、终端给 41");
    let out =
        drive(root.waterfall_async(&pipe(), Ping { n: 0 }, EventScope::Unfiltered, || 41)).unwrap();
    assert_eq!(out, 42, "waterfall_async 同一语义");

    // 不调 next 即否决（K8）
    let veto = Context::root();
    veto.on(
        pipe(),
        Hook::waterfall::<i32, _>(|_payload: &Ping, _next: Next<i32>| Ok(-1)),
    )
    .unwrap();
    let out = veto
        .waterfall(&pipe(), Ping { n: 0 }, EventScope::Unfiltered, || 41)
        .unwrap();
    assert_eq!(out, -1, "不调 next 即否决：终端没跑");
}

/// S-EVT-02 · K8：emit / parallel 把同步错误聚成一个 EmitError，且失败不阻断其它监听。
#[test]
fn s_evt_02_emitted_errors_are_aggregated() {
    let root = Context::root();
    let sink = RecordingSink::new();
    root.install_log_sink(Rc::new(sink));
    let calls = Rc::new(Cell::new(0));
    for tag in ["fail", "panic", "ok"] {
        let calls = calls.clone();
        root.on(
            ping(),
            Hook::plain(move |_: &Ping| {
                calls.set(calls.get() + 1);
                match tag {
                    "fail" => Err(CordisError::new(
                        ErrorCode::PluginInvalid,
                        "listener rejected the event",
                    )),
                    "panic" => panic!("listener blew up"),
                    _ => Ok(()),
                }
            }),
        )
        .unwrap();
    }
    let error = root
        .emit(&ping(), Ping { n: 0 }, EventScope::Unfiltered)
        .unwrap_err();
    assert_eq!(error.event(), "test/ping");
    assert_eq!(error.errors().len(), 2, "一条返回错误 + 一条 panic");
    assert_eq!(error.errors()[0].code, ErrorCode::PluginInvalid);
    assert_eq!(
        error.errors()[1].code,
        ErrorCode::PluginPanicked,
        "hook 里的 panic 收口成 plugin.panicked"
    );
    assert_eq!(calls.get(), 3, "失败不阻断其它监听");
    // 聚合成一条 CordisError：internal 码 + 每条 listener 错误进 details
    let aggregated: CordisError = error.into();
    assert_eq!(aggregated.code, ErrorCode::Internal);
    assert_eq!(aggregated.details.len(), 2);

    // parallel 同一条聚合口径
    let error = drive(root.parallel(&ping(), Ping { n: 0 }, EventScope::Unfiltered)).unwrap_err();
    assert_eq!(error.errors().len(), 2);
}

/// S-EVT-03 · K8/U4：派发中途被移除的监听不再执行（快照里还有它，但已 removed）。
#[test]
fn s_evt_03_removed_during_dispatch_is_skipped() {
    let root = Context::root();
    let called: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));
    let later: Rc<RefCell<Option<Disposer>>> = Rc::new(RefCell::new(None));
    {
        let called = called.clone();
        let later = later.clone();
        root.on(
            ping(),
            Hook::plain(move |_: &Ping| {
                called.borrow_mut().push("a");
                // 派发中途把 B 摘掉：快照里还有它，但 removed 的要跳过
                let disposer = later.borrow().clone();
                if let Some(disposer) = disposer {
                    drive(disposer.dispose());
                }
                Ok(())
            }),
        )
        .unwrap();
    }
    {
        let called = called.clone();
        let disposer = root
            .on(
                ping(),
                Hook::plain(move |_: &Ping| {
                    called.borrow_mut().push("b");
                    Ok(())
                }),
            )
            .unwrap();
        *later.borrow_mut() = Some(disposer);
    }
    root.emit(&ping(), Ping { n: 0 }, EventScope::Unfiltered)
        .unwrap();
    assert_eq!(
        called.borrow().as_slice(),
        ["a"],
        "派发中途移除的监听跳过（K8/U4）"
    );
    assert_eq!(root.event_hook_count(), 1, "被摘掉的 hook 不在总线里了");
}

/// S-EVT-04 · K8：once 只跑一次（嵌套派发里也不重跑：先摘自己再跑）。
#[test]
fn s_evt_04_once_runs_exactly_once() {
    let root = Context::root();
    let calls = Rc::new(Cell::new(0));
    let nested = Rc::new(Cell::new(false));
    {
        let calls = calls.clone();
        let nested = nested.clone();
        let root_for_nested = root.clone();
        root.once(
            ping(),
            Hook::plain(move |_: &Ping| {
                calls.set(calls.get() + 1);
                if !nested.replace(true) {
                    // 嵌套派发：once 已经先摘了自己，这里不该再跑一次
                    root_for_nested
                        .emit(&ping(), Ping { n: 0 }, EventScope::Unfiltered)
                        .unwrap();
                }
                Ok(())
            }),
        )
        .unwrap();
    }
    root.emit(&ping(), Ping { n: 0 }, EventScope::Unfiltered)
        .unwrap();
    root.emit(&ping(), Ping { n: 0 }, EventScope::Unfiltered)
        .unwrap();
    assert_eq!(calls.get(), 1, "once 只跑一次（含嵌套派发）");
    assert_eq!(root.event_hook_count(), 0, "跑完之后总线里不留它");
}

/// S-EVT-05 · K8：waterfall 的 next 二次调用报错（同一份 next 与克隆都算）。
#[test]
fn s_evt_05_next_called_twice_is_an_error() {
    let root = Context::root();
    let seen: Rc<RefCell<Vec<Option<ErrorCode>>>> = Rc::new(RefCell::new(Vec::new()));
    let inner_calls = Rc::new(Cell::new(0));
    {
        let seen = seen.clone();
        root.on(
            pipe(),
            Hook::waterfall::<i32, _>(move |_payload: &Ping, next: Next<i32>| {
                let first = next.call()?;
                // 二次调用（克隆一份也一样：共享「调过了」标记）
                let second = next.clone().call();
                seen.borrow_mut().push(second.err().map(|error| error.code));
                Ok(first)
            }),
        )
        .unwrap();
    }
    {
        // 链上更里层的 hook：数它被调了几次。二次 next 只该报错，**不该把下游再跑一遍**
        // （错误码与终端 take-once 是同一个 `internal`，所以只看错误码分辨不出这件事）。
        let inner_calls = inner_calls.clone();
        root.on(
            pipe(),
            Hook::waterfall::<i32, _>(move |_payload: &Ping, next: Next<i32>| {
                inner_calls.set(inner_calls.get() + 1);
                next.call()
            }),
        )
        .unwrap();
    }
    let out = root
        .waterfall(&pipe(), Ping { n: 0 }, EventScope::Unfiltered, || 41)
        .unwrap();
    assert_eq!(out, 41);
    assert_eq!(
        seen.borrow().as_slice(),
        [Some(ErrorCode::Internal)],
        "next 二次调用返回 internal 错误"
    );
    assert_eq!(
        inner_calls.get(),
        1,
        "二次 next 只报错：下游 hook 没有因为这次调用再跑一遍"
    );
}

/// S-EVT-06 · K9：internal/update 的 per-fiber hook 链让过已移除的 hook，链继续到终端。
#[test]
fn s_evt_06_internal_update_chain_continues_past_a_removed_hook() {
    let driver = TestDriver::new();
    let root = driver.context();
    let log: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));
    let veto_slot: Rc<RefCell<Option<Disposer>>> = Rc::new(RefCell::new(None));
    let removed_once = Rc::new(Cell::new(false));
    let plugin = {
        let log = log.clone();
        let veto_slot = veto_slot.clone();
        let removed_once = removed_once.clone();
        TestPlugin::new("chain", move |ctx: Context| {
            let log = log.clone();
            let veto_slot = veto_slot.clone();
            let removed_once = removed_once.clone();
            Box::pin(async move {
                // 先注册的在链的外层：它把内层的 hook 摘掉，然后让过。
                ctx.on(
                    internal::update(),
                    Hook::waterfall({
                        let log = log.clone();
                        let veto_slot = veto_slot.clone();
                        move |_event: &UpdateEvent, next: Next<UpdateDecision>| {
                            log.borrow_mut().push("outer");
                            if !removed_once.replace(true) {
                                let inner = veto_slot.borrow().clone();
                                if let Some(disposer) = inner {
                                    drive(disposer.dispose());
                                }
                            }
                            next.call()
                        }
                    }),
                )?;
                // 后注册的在链的内层：不调 next（保留实例）。
                let veto = ctx.on(
                    internal::update(),
                    Hook::waterfall::<UpdateDecision, _>(
                        |_event: &UpdateEvent, _next: Next<UpdateDecision>| {
                            Ok(UpdateDecision::Retain)
                        },
                    ),
                )?;
                *veto_slot.borrow_mut() = Some(veto);
                Ok(())
            })
        })
    };
    let fiber = root.plugin(plugin, Value::Null).unwrap();
    driver.block_on(fiber.await_settled()).unwrap();
    assert_eq!(fiber.state(), FiberState::Active);

    // 第一次更新：内层 hook 在派发中途被摘掉 → 让过 → 链走到终端 → 更新真的生效
    driver.block_on(fiber.update(json!({ "n": 1 }))).unwrap();
    assert_eq!(log.borrow().as_slice(), ["outer"]);
    assert_eq!(fiber.config_effective(), Some(json!({ "n": 1 })));
    assert_eq!(fiber.config_revision(), 1);

    // 第二次更新：内层 hook 没被摘掉 → 它不调 next（保留实例）
    driver.block_on(fiber.update(json!({ "n": 2 }))).unwrap();
    assert_eq!(log.borrow().as_slice(), ["outer", "outer"]);
    assert_eq!(
        fiber.config_effective(),
        Some(json!({ "n": 1 })),
        "保留实例：不重挂、effective 不变"
    );
    assert_eq!(fiber.config_revision(), 1, "保留实例不推进配置轮次");
    assert_eq!(
        fiber.config_raw(),
        json!({ "n": 2 }),
        "原始值照落（internal/commit 已经过）"
    );
}

/// S-EVT-07 · K8：派发时签名不匹配的 hook 跳过并记一次告警，不阻断本次派发。
#[test]
fn s_evt_07_signature_mismatch_is_skipped_and_logged() {
    let root = Context::root();
    let sink = RecordingSink::new();
    root.install_log_sink(Rc::new(sink.clone()));
    let plain_calls = Rc::new(Cell::new(0));
    let plain_disposer = {
        let plain_calls = plain_calls.clone();
        root.on(
            ask(),
            Hook::plain(move |_: &Ping| {
                plain_calls.set(plain_calls.get() + 1);
                Ok(())
            }),
        )
        .unwrap()
    };
    let query_disposer = root
        .on(ask(), Hook::query::<i32, _>(|_: &Ping| Ok(Some(7))))
        .unwrap();

    // bail 只跑 query 形态：plain hook 被跳过 + 记一次告警
    let bailed: Option<i32> = root
        .bail(&ask(), Ping { n: 0 }, EventScope::Unfiltered)
        .unwrap();
    assert_eq!(bailed, Some(7), "签名匹配的 hook 照常跑");
    assert_eq!(plain_calls.get(), 0, "签名不匹配的 hook 跳过");
    assert_eq!(
        sink.count_code(ErrorCode::LifecycleEventSignatureMismatch),
        1,
        "跳过时记一次 lifecycle.event_signature_mismatch 告警"
    );

    // emit 只跑 plain 形态：query hook 被跳过（再记一次告警），派发不被阻断
    root.emit(&ask(), Ping { n: 0 }, EventScope::Unfiltered)
        .unwrap();
    assert_eq!(plain_calls.get(), 1);
    assert_eq!(
        sink.count_code(ErrorCode::LifecycleEventSignatureMismatch),
        2
    );

    // 同名注册成不同参数类型：注册期就报签名冲突（§7.2）
    let error = root
        .on(Event::<i64>::new("test/ask"), Hook::plain(|_: &i64| Ok(())))
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::LifecycleEventSignatureConflict);
    assert_eq!(root.event_hook_count(), 2, "被拒的注册不留条目");

    // 签名记账是**永久**的（K9 的事件名是 ABI）：把同名的 hook 全摘掉之后，换成另一种参数类型
    // 注册仍然要报冲突——不能靠「摘干净了就换含义」绕过 §7.2。
    drive(plain_disposer.dispose());
    drive(query_disposer.dispose());
    assert_eq!(root.event_hook_count(), 0, "同名的 hook 已经摘干净");
    let error = root
        .on(Event::<i64>::new("test/ask"), Hook::plain(|_: &i64| Ok(())))
        .unwrap_err();
    assert_eq!(
        error.code,
        ErrorCode::LifecycleEventSignatureConflict,
        "同名换参数类型：hook 摘光了也照样冲突"
    );
    // 同名换回原参数类型：照常注册（记账只拦「改含义」，不拦「重新注册」）
    root.on(ask(), Hook::plain(|_: &Ping| Ok(()))).unwrap();
    assert_eq!(root.event_hook_count(), 1);
}

/// S-EVT-08 · K8：filter 与 global——Filtered 作用域只投给所属 fiber 的 hook，global 绕过。
///
/// 判别点：**global hook 挂在另一条 fiber（root）上**。要是它跟被过滤的那条 fiber 同属一个
/// 归属，「global 绕过过滤」与「同 fiber 命中」就分不开——把 `select()` 里 global 的豁免去掉
/// 也照样绿。
#[test]
fn s_evt_08_filter_and_global() {
    let driver = TestDriver::new();
    let root = driver.context();
    let inside = Rc::new(Cell::new(0));
    let global = Rc::new(Cell::new(0));
    let outside = Rc::new(Cell::new(0));
    let plugin = {
        let inside = inside.clone();
        TestPlugin::new("scoped", move |ctx: Context| {
            let inside = inside.clone();
            Box::pin(async move {
                // 作用域内的听众：与被过滤的 ctx 同属这条 fiber
                ctx.on(
                    ping(),
                    Hook::plain(move |_: &Ping| {
                        inside.set(inside.get() + 1);
                        Ok(())
                    }),
                )?;
                Ok(())
            })
        })
    };
    let fiber = root.plugin(plugin, Value::Null).unwrap();
    driver.block_on(fiber.await_settled()).unwrap();
    let scoped_uid = fiber.uid().expect("还在");
    {
        // 作用域外的 global 听众：挂在 root 的 fiber 上（不是被过滤的那条）
        let global = global.clone();
        root.on_with(
            ping(),
            Hook::plain(move |_: &Ping| {
                global.set(global.get() + 1);
                Ok(())
            }),
            HookOptions::new().global(),
        )
        .unwrap();
    }
    {
        // 作用域外的普通听众：同样挂在 root 上，但没有 global——它不该被 Filtered 叫到
        let outside = outside.clone();
        root.on(
            ping(),
            Hook::plain(move |_: &Ping| {
                outside.set(outside.get() + 1);
                Ok(())
            }),
        )
        .unwrap();
    }
    assert_ne!(
        scoped_uid, 0,
        "root 的 fiber uid 是 0：global 听众确实挂在另一条 fiber 上"
    );

    // Filtered：只投给这个 fiber 的 hook；挂在别的 fiber 上的 global 绕过过滤
    root.emit(
        &ping(),
        Ping { n: 0 },
        EventScope::Filtered { ctx: fiber.ctx() },
    )
    .unwrap();
    assert_eq!(inside.get(), 1, "作用域内（同 fiber）的 hook 跑");
    assert_eq!(
        global.get(),
        1,
        "global 的 hook 绕过作用域过滤：它挂在另一条 fiber 上，不是靠「同 fiber 命中」"
    );
    assert_eq!(outside.get(), 0, "作用域外（别的 fiber）的普通 hook 不跑");

    // Unfiltered：全都跑
    root.emit(&ping(), Ping { n: 0 }, EventScope::Unfiltered)
        .unwrap();
    assert_eq!(inside.get(), 2);
    assert_eq!(global.get(), 2);
    assert_eq!(outside.get(), 1);
}

/// §10.2 的监听泄漏判据 · K8：监听归 fiber，fiber dispose 之后属于它的 hook 数为 0。
#[test]
fn listeners_belong_to_the_fiber_and_are_gone_after_dispose() {
    let driver = TestDriver::new();
    let root = driver.context();
    let baseline = root.event_hook_count();
    let fiber = root
        .plugin(
            TestPlugin::new("listener-owner", |ctx: Context| {
                Box::pin(async move {
                    ctx.on(ping(), Hook::plain(|_: &Ping| Ok(())))?;
                    ctx.once(ask(), Hook::query::<i32, _>(|_: &Ping| Ok(None)))?;
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();
    driver.block_on(fiber.await_settled()).unwrap();
    let uid = fiber.uid().expect("还在");
    assert_eq!(
        root.event_hook_count_of(uid),
        2,
        "监听归 fiber（注册即 effect）"
    );
    assert_eq!(root.event_hook_count(), baseline + 2);

    driver.block_on(fiber.dispose());
    assert_eq!(fiber.state(), FiberState::Disposed);
    assert_eq!(
        root.event_hook_count_of(uid),
        0,
        "§10.2：fiber dispose 后属于它的 hook 数为 0"
    );
    assert_eq!(root.event_hook_count(), baseline);
}

/// §6.6 的 prepend · K8：prepend 插到同名 hook 的最前（不改别的名字的顺序）。
#[test]
fn prepend_puts_a_hook_in_front_of_its_event() {
    let root = Context::root();
    let order = Rc::new(RefCell::new(Vec::new()));
    for tag in ["first", "second"] {
        let order = order.clone();
        root.on(
            ping(),
            Hook::plain(move |_: &Ping| {
                order.borrow_mut().push(tag);
                Ok(())
            }),
        )
        .unwrap();
    }
    {
        let order = order.clone();
        root.on_with(
            ping(),
            Hook::plain(move |_: &Ping| {
                order.borrow_mut().push("prepended");
                Ok(())
            }),
            HookOptions::new().prepend(),
        )
        .unwrap();
    }
    root.emit(&ping(), Ping { n: 0 }, EventScope::Unfiltered)
        .unwrap();
    assert_eq!(
        order.borrow().as_slice(),
        ["prepended", "first", "second"],
        "prepend 插到同名 hook 的最前"
    );
}

/// 注册门 · K5：fiber dispose 之后不能再注册监听（返回 lifecycle.inactive_effect）。
#[test]
fn registering_a_listener_after_dispose_is_rejected() {
    let driver = TestDriver::new();
    let root = driver.context();
    let fiber = root
        .plugin(
            TestPlugin::new("gate", |_: Context| Box::pin(async { Ok(()) })),
            Value::Null,
        )
        .unwrap();
    driver.block_on(fiber.await_settled()).unwrap();
    let ctx = fiber.ctx();
    driver.block_on(fiber.dispose());
    let error = ctx.on(ping(), Hook::plain(|_: &Ping| Ok(()))).unwrap_err();
    assert_eq!(error.code, ErrorCode::LifecycleInactiveEffect);
    assert!(ctx.once(ping(), Hook::plain(|_: &Ping| Ok(()))).is_err());
}
