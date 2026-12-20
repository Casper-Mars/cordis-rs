//! T-LIFE-07 / 08 / 09 / 11：`internal/plugin` 与 fiber 转移/卸载的接缝（K3、K7、K9、§8.1 / §8.3）。
//!
//! 这四条是行为基线 docs/test-baseline.md `1 里跟事件层直接相关的那几条：
//! - T-LIFE-07：`internal/plugin` 在子激活前追加的 inject 依赖被解析；
//! - T-LIFE-08：`internal/plugin` 发布同步抛错时回滚 parent 与 runtime 所有权；
//! - T-LIFE-09：teardown 通知失败被隔离，不阻断所有权清理与其它观察者；
//! - T-LIFE-11：`internal/plugin` 期间父 dispose 等待未发布子 fiber 到达静默。

mod support;

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;

use cordis_core::internal::{self, PluginEvent, PluginPhase};
use cordis_core::{
    Context, CordisError, Disposer, ErrorCode, Event, Fiber, FiberState, Hook, LogLevel,
};
use serde_json::Value;
use support::{flag_waker, poll_once, RecordingSink, TestDriver, TestPlugin};

/// 一次只 poll 过一遍、留着后面驱动到完成的 dispose future。
type PendingDispose = Pin<Box<dyn Future<Output = ()>>>;

/// 本文件用的非 internal 事件（验「监听归 fiber」）。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Ping {
    n: i32,
}

fn ping() -> Event<Ping> {
    Event::new("test/ping")
}

/// 把一段未来驱动到完成（这些未来都不依赖执行器队列）。
fn drive<F: Future>(fut: F) -> F::Output {
    let (waker, _) = flag_waker();
    let mut fut = Box::pin(fut);
    for _ in 0..1000 {
        if let std::task::Poll::Ready(value) = poll_once(&mut fut, &waker) {
            return value;
        }
    }
    panic!("drive: 未来在 1000 次 poll 内没有完成");
}

/// T-LIFE-07 · §8.1 第 2–3 步：`internal/plugin` 在子激活前追加的 inject 依赖被解析。
#[test]
fn t_life_07_inject_added_during_internal_plugin_is_resolved() {
    let driver = TestDriver::new();
    let root = driver.context();
    let seen: Rc<RefCell<Vec<FiberState>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let seen = seen.clone();
        root.on(
            internal::plugin(),
            Hook::plain(move |event: &PluginEvent| {
                if event.phase() == PluginPhase::Pending {
                    seen.borrow_mut().push(event.fiber().state());
                    // 子 fiber 还没激活：监听者给它追加一个依赖（T-LIFE-07 的接缝）
                    event.fiber().add_inject("db");
                }
                Ok(())
            }),
        )
        .unwrap();
    }
    let activated = Rc::new(Cell::new(false));
    let fiber = root
        .plugin(
            TestPlugin::new("needs-db", {
                let activated = activated.clone();
                move |_: Context| {
                    let activated = activated.clone();
                    Box::pin(async move {
                        activated.set(true);
                        Ok(())
                    })
                }
            }),
            Value::Null,
        )
        .unwrap();

    assert_eq!(
        seen.borrow().as_slice(),
        [FiberState::Pending],
        "internal/plugin 发布时子 fiber 是 PENDING 视图（还没激活）"
    );
    assert!(
        fiber.inject().contains("db"),
        "监听者追加的依赖进了子 fiber 的 inject 声明"
    );
    // 依赖没有提供方：fiber 停在 Pending，apply 一次都没跑
    driver.block_on(fiber.await_settled()).unwrap();
    assert_eq!(fiber.state(), FiberState::Pending);
    assert!(!activated.get(), "依赖没就绪：apply 不该跑");
}

/// T-LIFE-08 · §8.1 第 2 步：`internal/plugin` 发布同步抛错时回滚 parent 与 runtime 所有权。
#[test]
fn t_life_08_publish_failure_rolls_back_parent_and_runtime_ownership() {
    let driver = TestDriver::new();
    let root = driver.context();
    let activated = Rc::new(Cell::new(false));
    let rejecting = root
        .on(
            internal::plugin(),
            Hook::plain(|event: &PluginEvent| {
                if event.phase() == PluginPhase::Pending {
                    return Err(CordisError::new(
                        ErrorCode::PluginInvalid,
                        "listener rejected the plugin",
                    ));
                }
                Ok(())
            }),
        )
        .unwrap();
    let before = root.fiber().effects().len();
    let plugin = || {
        TestPlugin::new("rolled-back", {
            let activated = activated.clone();
            move |_: Context| {
                let activated = activated.clone();
                Box::pin(async move {
                    activated.set(true);
                    Ok(())
                })
            }
        })
    };

    let error = root.plugin(plugin(), Value::Null).unwrap_err();
    assert_eq!(error.code, ErrorCode::Internal, "聚合后的错误码");
    assert!(
        error
            .details
            .iter()
            .any(|d| d.starts_with("plugin.invalid: ")),
        "监听者的错误按 <code>: <message> 进 details（机读码在最前，不靠文案子串）：{error}"
    );
    // 回滚：父子所有权那条 effect 不在父 fiber 的 effect 表里，子 fiber 也从未激活
    let effects = root.fiber().effects();
    assert_eq!(
        effects.len(),
        before,
        "父 fiber 的 effect 表回到发布之前（没有留下 plugin:* 条目）"
    );
    assert!(effects
        .iter()
        .all(|effect| !effect.label().starts_with("plugin:")));
    assert!(!activated.get(), "发布失败：子 fiber 从未激活");
    // 运行记录与所有权都收干净了：撤掉失败的监听者之后，同一个插件能重新装载
    drive(rejecting.dispose());
    let fiber = root.plugin(plugin(), Value::Null).unwrap();
    driver.block_on(fiber.await_settled()).unwrap();
    assert_eq!(fiber.state(), FiberState::Active);
    assert!(activated.get());
}

/// T-LIFE-09 · §8.3 第 1 步：teardown 通知失败被隔离，不阻断所有权清理与其它观察者。
#[test]
fn t_life_09_teardown_notification_failure_is_isolated() {
    let driver = TestDriver::new();
    let root = driver.context();
    let sink = RecordingSink::new();
    root.install_log_sink(Rc::new(sink.clone()));
    let notified = Rc::new(Cell::new(0));
    {
        // 第一个观察者：teardown 时同步失败
        root.on(
            internal::plugin(),
            Hook::plain(|event: &PluginEvent| {
                if event.phase() == PluginPhase::Disposed {
                    return Err(CordisError::new(
                        ErrorCode::PluginInvalid,
                        "teardown observer failed",
                    ));
                }
                Ok(())
            }),
        )
        .unwrap();
    }
    {
        // 第二个观察者：照常收到
        let notified = notified.clone();
        root.on(
            internal::plugin(),
            Hook::plain(move |event: &PluginEvent| {
                if event.phase() == PluginPhase::Disposed {
                    notified.set(notified.get() + 1);
                }
                Ok(())
            }),
        )
        .unwrap();
    }
    let cleaned = Rc::new(Cell::new(false));
    let fiber = root
        .plugin(
            TestPlugin::new("teardown", {
                let cleaned = cleaned.clone();
                move |ctx: Context| {
                    let cleaned = cleaned.clone();
                    Box::pin(async move {
                        ctx.effect("cleanup", |_| {
                            Ok(Disposer::from_fn(move || cleaned.set(true)))
                        })?;
                        ctx.on(ping(), Hook::plain(|_: &Ping| Ok(())))?;
                        Ok(())
                    })
                }
            }),
            Value::Null,
        )
        .unwrap();
    driver.block_on(fiber.await_settled()).unwrap();
    let uid = fiber.uid().expect("还在");
    assert_eq!(root.event_hook_count_of(uid), 1);

    driver.block_on(fiber.dispose());
    assert_eq!(fiber.state(), FiberState::Disposed);
    assert!(cleaned.get(), "所有权清理不受失败的通知影响");
    assert_eq!(notified.get(), 1, "其它观察者照常收到 teardown 通知");
    assert_eq!(
        root.event_hook_count_of(uid),
        0,
        "监听归 fiber：dispose 后属于它的 hook 数为 0"
    );
    assert!(
        sink.records()
            .iter()
            .any(|record| record.level == LogLevel::Warn
                && record.message.contains("teardown observers failed")),
        "teardown 通知失败被记进 logger（可观察）"
    );
}

/// T-LIFE-11 · §8.1 第 2 步：`internal/plugin` 期间父 dispose，未发布的子 fiber 到达静默。
#[test]
fn t_life_11_parent_dispose_during_internal_plugin_leaves_no_unpublished_child() {
    let driver = TestDriver::new();
    let root = driver.context();
    let parent_handle: Rc<RefCell<Option<Fiber>>> = Rc::new(RefCell::new(None));
    let child_seen: Rc<RefCell<Option<Fiber>>> = Rc::new(RefCell::new(None));
    let parent_dispose: Rc<RefCell<Option<PendingDispose>>> = Rc::new(RefCell::new(None));
    // 第一次 poll 是不是 Pending 也要记到闭包外断言：hook 里的 panic 会被收口成 plugin.panicked。
    let dispose_was_pending: Rc<RefCell<Option<bool>>> = Rc::new(RefCell::new(None));
    {
        let parent_handle = parent_handle.clone();
        let child_seen = child_seen.clone();
        let parent_dispose = parent_dispose.clone();
        let dispose_was_pending = dispose_was_pending.clone();
        root.on(
            internal::plugin(),
            Hook::plain(move |event: &PluginEvent| {
                if event.phase() != PluginPhase::Pending {
                    return Ok(());
                }
                *child_seen.borrow_mut() = Some(event.fiber());
                let parent = parent_handle.borrow().clone();
                if let Some(parent) = parent {
                    // 正在发布子 fiber 的过程中把父 fiber dispose：只 poll 一次——dispose 的同步
                    // 部分（uid 清空、teardown 通知、排卸载）就位，卸载收敛留给后面驱动。
                    let mut pending = Box::pin(parent.dispose());
                    let (waker, _) = flag_waker();
                    let first = poll_once(&mut pending, &waker);
                    *dispose_was_pending.borrow_mut() = Some(first.is_pending());
                    *parent_dispose.borrow_mut() = Some(pending as PendingDispose);
                }
                Ok(())
            }),
        )
        .unwrap();
    }

    let child_error: Rc<RefCell<Option<ErrorCode>>> = Rc::new(RefCell::new(None));
    let parent = {
        let parent_handle = parent_handle.clone();
        let child_error = child_error.clone();
        root.plugin(
            TestPlugin::new("parent", move |ctx: Context| {
                let parent_handle = parent_handle.clone();
                let child_error = child_error.clone();
                Box::pin(async move {
                    *parent_handle.borrow_mut() = Some(ctx.fiber());
                    let child = ctx.plugin(
                        TestPlugin::new("child", |_: Context| Box::pin(async { Ok(()) })),
                        Value::Null,
                    );
                    *child_error.borrow_mut() = child.err().map(|error| error.code);
                    // 子 fiber 建不出来不算父的错：父照常收尾
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap()
    };
    driver.block_on(parent.await_settled()).unwrap();

    assert_eq!(
        *dispose_was_pending.borrow(),
        Some(true),
        "发布期间 poll 的那一下 dispose 还是 Pending：父的卸载要等这一轮收口"
    );
    // 父：被 dispose 了，而且卸载收敛了
    assert_eq!(
        parent.state(),
        FiberState::Disposed,
        "父 fiber 已经 dispose"
    );
    let parent_effects = parent.effects();
    assert!(
        parent_effects
            .iter()
            .all(|effect| !effect.label().starts_with("plugin:")),
        "父子所有权那条 effect 已回滚：{parent_effects:?}"
    );
    // 子：发布期间父没了 → 建不出来，而且没留下未发布的半成品
    assert_eq!(
        child_error.borrow().as_ref().copied(),
        Some(ErrorCode::LifecycleInactiveContext),
        "在已 dispose 的 fiber 上装子 fiber 报 lifecycle.inactive_context（K7 边界）"
    );
    let child = child_seen
        .borrow()
        .clone()
        .expect("internal/plugin 见过子 fiber");
    assert_eq!(child.uid(), None, "未发布的子 fiber 收敛成 Disposed");
    assert_eq!(child.state(), FiberState::Disposed);
    assert!(
        child.effects().is_empty(),
        "未发布的子 fiber 没有留下 effect"
    );

    // 之前只 poll 了一次的那次 dispose：现在驱动到完成（卸载已经收敛，立刻 Ready）
    let pending = parent_dispose.borrow_mut().take();
    if let Some(pending) = pending {
        driver.block_on(pending);
    }
    assert_eq!(parent.state(), FiberState::Disposed);
}
/// 插件身份是否还在内核的运行记录里（`Fiber::plugin_registered` —— loader 的「自 dispose
/// 判定」第 4 支的判据，设计 §8.9 / 模块树 `tree.rs#self_dispose`）。
///
/// M2 没有删除插件身份的入口（hmr / 动态后端删除在 M3），所以：
/// - 根 fiber（没有插件体）与普通插件 fiber 都返回 `true`；
/// - teardown 通知发在 `runtime.detach` 之前、运行记录本身也没被摘，所以在
///   `internal/plugin` 的 Disposed 视图里读到的还是 `true`；
/// - fiber 已经 dispose 之后仍然是 `true`（`detach` 只把 fiber 从运行记录里摘掉，
///   插件身份还在 `runtimes` 表里）。
///
/// 这一条钉住的是「判据在 M2 恒不命中（不误写）」，不是「删除路径已通」。
#[test]
fn plugin_registered_stays_true_without_a_removal_path() {
    let driver = TestDriver::new();
    let root = driver.context();
    assert!(
        root.fiber().plugin_registered(),
        "根 fiber 没有插件体，不当作「插件被删」"
    );
    let teardown: Rc<RefCell<Vec<bool>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let teardown = teardown.clone();
        root.on(
            internal::plugin(),
            Hook::plain(move |event: &PluginEvent| {
                if event.phase() == PluginPhase::Disposed {
                    teardown
                        .borrow_mut()
                        .push(event.fiber().plugin_registered());
                }
                Ok(())
            }),
        )
        .unwrap();
    }
    let fiber = root
        .plugin(
            TestPlugin::new("tracked", |_: Context| Box::pin(async { Ok(()) })),
            Value::Null,
        )
        .unwrap();
    driver.block_on(fiber.await_settled()).unwrap();
    assert_eq!(fiber.state(), FiberState::Active);
    assert!(
        fiber.plugin_registered(),
        "活着的插件 fiber 的插件身份在运行记录里"
    );
    driver.block_on(fiber.dispose());
    assert_eq!(fiber.state(), FiberState::Disposed, "fiber 已经 dispose");
    assert_eq!(
        teardown.borrow().as_slice(),
        [true],
        "teardown 视图里插件身份还在（loader 的第 4 支不命中）"
    );
    assert!(
        fiber.plugin_registered(),
        "dispose 之后插件身份仍登记着（M2 不删运行记录）"
    );
}
