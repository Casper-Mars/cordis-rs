//! 十个 internal 事件的派发点与接线（K9；设计 §7.2 / §8.1 / §8.3 / §10.2）。
//!
//! 本文件覆盖四件事：
//! - 十个描述符都在、都能按各自的形态派发（S-EVT 之外的结构面）；
//! - `internal/config` 与 `internal/commit` 接进了配置解析（激活路径与已挂上依赖的 `Fiber::update`：
//!   `internal/config` 走 waterfall 得候选、`internal/commit` 落原始输入）；
//! - `internal/status` 带 fiber 与旧状态；
//! - `internal/*` 不触发 `internal/dispatch`，非 internal 事件才触发。

mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use std::future::Future;
use std::pin::Pin;

use cordis_core::internal::{
    self, CommitEvent, ConfigEvent, DispatchEvent, GetEvent, ListenerEvent, PluginEvent,
    PluginPhase, ServiceEvent, SetEvent, StatusEvent, UpdateDecision, UpdateEvent,
};
use cordis_core::{
    Context, CordisError, Disposer, ErrorCode, Event, EventScope, FiberState, Hook, HookForm, Next,
};
use serde_json::{json, Value};
use support::{flag_waker, poll_once, RecordingSink, TestDriver, TestPlugin};

/// 一次只 poll 过一遍、留着后面驱动到完成的 dispose future。
type PendingDispose = Pin<Box<dyn Future<Output = ()>>>;

/// `internal/listener` 的 payload 形状：(事件名, 形态, once, global)。
type ListenerShape = (&'static str, HookForm, bool, bool);

/// 本文件用的非 internal 事件（验 internal/dispatch 的触发条件）。
#[derive(Clone, Debug, PartialEq, Eq)]
struct Ping {
    n: i32,
}

fn ping() -> Event<Ping> {
    Event::new("test/ping")
}

/// 十个内置事件的描述符都在，且各自能按声明的形态派发（plain / query / waterfall）。
#[test]
fn ten_internal_events_are_dispatchable() {
    let root = Context::root();
    let fiber = root
        .plugin(
            TestPlugin::new("probe", |_: Context| Box::pin(async { Ok(()) })),
            Value::Null,
        )
        .unwrap();

    // ---- plain 形态：emit ----
    let plain_calls = Rc::new(Cell::new(0));
    {
        let plain_calls = plain_calls.clone();
        root.on(
            internal::plugin(),
            Hook::plain(move |event: &PluginEvent| {
                plain_calls.set(plain_calls.get() + 1);
                let _ = (event.fiber(), event.phase(), event.config());
                Ok(())
            }),
        )
        .unwrap();
    }
    root.emit(
        &internal::plugin(),
        PluginEvent::new(fiber.clone(), PluginPhase::Pending, Value::Null),
        EventScope::Unfiltered,
    )
    .unwrap();

    let status_calls = Rc::new(Cell::new(0));
    {
        let status_calls = status_calls.clone();
        root.on(
            internal::status(),
            Hook::plain(move |event: &StatusEvent| {
                status_calls.set(status_calls.get() + 1);
                let _ = (event.fiber(), event.old_state());
                Ok(())
            }),
        )
        .unwrap();
    }
    root.emit(
        &internal::status(),
        StatusEvent::new(fiber.clone(), FiberState::Pending),
        EventScope::Unfiltered,
    )
    .unwrap();

    let service_names: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    {
        // 断言一律放闭包外（hook 里的 panic 会被收口成 plugin.panicked，定位性差）。
        let service_names = service_names.clone();
        root.on(
            internal::service(),
            Hook::plain(move |event: &ServiceEvent| {
                service_names.borrow_mut().push(event.name().to_string());
                Ok(())
            }),
        )
        .unwrap();
    }
    root.emit(
        &internal::service(),
        ServiceEvent::new(Rc::from("db")),
        EventScope::Unfiltered,
    )
    .unwrap();

    let commit_raws: Rc<RefCell<Vec<Value>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let commit_raws = commit_raws.clone();
        root.on(
            internal::commit(),
            Hook::plain(move |event: &CommitEvent| {
                commit_raws.borrow_mut().push(event.raw().clone());
                Ok(())
            }),
        )
        .unwrap();
    }
    root.emit(
        &internal::commit(),
        CommitEvent::new(fiber.clone(), json!({ "n": 1 })),
        EventScope::Unfiltered,
    )
    .unwrap();

    let dispatch_names: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let dispatch_names = dispatch_names.clone();
        root.on(
            internal::dispatch(),
            Hook::plain(move |event: &DispatchEvent| {
                dispatch_names.borrow_mut().push(event.name());
                Ok(())
            }),
        )
        .unwrap();
    }
    root.emit(
        &internal::dispatch(),
        DispatchEvent::new("test/x"),
        EventScope::Unfiltered,
    )
    .unwrap();

    assert_eq!(plain_calls.get(), 1);
    assert_eq!(status_calls.get(), 1);
    assert_eq!(service_names.borrow().as_slice(), ["db"]);
    assert_eq!(commit_raws.borrow().as_slice(), [json!({ "n": 1 })]);
    assert_eq!(dispatch_names.borrow().as_slice(), ["test/x"]);

    // ---- waterfall 形态：update / config / get / set ----
    root.on(
        internal::update(),
        Hook::waterfall::<UpdateDecision, _>(|_event: &UpdateEvent, next: Next<UpdateDecision>| {
            next.call()
        }),
    )
    .unwrap();
    let decision = root
        .waterfall(
            &internal::update(),
            UpdateEvent::new(fiber.clone(), json!({})),
            EventScope::Unfiltered,
            || UpdateDecision::Apply,
        )
        .unwrap();
    assert_eq!(decision, UpdateDecision::Apply);

    let config_raws: Rc<RefCell<Vec<Value>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let config_raws = config_raws.clone();
        root.on(
            internal::config(),
            Hook::waterfall::<Value, _>(move |event: &ConfigEvent, next: Next<Value>| {
                config_raws.borrow_mut().push(event.raw().clone());
                let mut raw = next.call()?;
                raw["resolved"] = json!(true);
                Ok(raw)
            }),
        )
        .unwrap();
    }
    let resolved = root
        .waterfall(
            &internal::config(),
            ConfigEvent::new(fiber.clone(), json!({ "a": 1 })),
            EventScope::Unfiltered,
            || json!({ "a": 1 }),
        )
        .unwrap();
    assert_eq!(resolved, json!({ "a": 1, "resolved": true }));
    assert_eq!(config_raws.borrow().as_slice(), [json!({ "a": 1 })]);

    let get_names: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let get_names = get_names.clone();
        root.on(
            internal::get(),
            Hook::waterfall::<(), _>(move |event: &GetEvent, _next: Next<()>| {
                get_names.borrow_mut().push(event.name().to_string());
                Ok(())
            }),
        )
        .unwrap();
    }
    // 返回值形状在 M1 留白（R = ()）：这里是「派发点存在且能按 waterfall 走一遍」。
    root.waterfall(
        &internal::get(),
        GetEvent::new(Rc::from("db")),
        EventScope::Unfiltered,
        || (),
    )
    .unwrap();

    assert_eq!(get_names.borrow().as_slice(), ["db"]);
    let set_names: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let set_names = set_names.clone();
        root.on(
            internal::set(),
            Hook::waterfall::<(), _>(move |event: &SetEvent, _next: Next<()>| {
                set_names.borrow_mut().push(event.name().to_string());
                Ok(())
            }),
        )
        .unwrap();
    }
    root.waterfall(
        &internal::set(),
        SetEvent::new(Rc::from("db")),
        EventScope::Unfiltered,
        || (),
    )
    .unwrap();

    assert_eq!(set_names.borrow().as_slice(), ["db"]);

    // ---- bail 形态：listener ----
    let listener_shape: Rc<RefCell<Vec<ListenerShape>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let listener_shape = listener_shape.clone();
        root.on(
            internal::listener(),
            Hook::query::<(), _>(move |event: &ListenerEvent| {
                listener_shape.borrow_mut().push((
                    event.name(),
                    event.form(),
                    event.once(),
                    event.global(),
                ));
                Ok(Some(()))
            }),
        )
        .unwrap();
    }
    let replaced: Option<()> = root
        .bail(
            &internal::listener(),
            ListenerEvent::new("test/x", HookForm::Plain, false, false),
            EventScope::Unfiltered,
        )
        .unwrap();
    assert_eq!(replaced, Some(()), "bail 值即「有人接管了这次注册」");
    assert_eq!(
        listener_shape.borrow().as_slice(),
        [("test/x", HookForm::Plain, false, false)]
    );
}

/// 失败路径（Major 1 的回归网）· §8.4 的异常路径表：apply 失败时的 status 序列里没有幻影 Active。
#[test]
fn internal_status_reports_a_failed_activation_without_a_phantom_active() {
    let driver = TestDriver::new();
    let root = driver.context();
    let transitions = status_recorder(&root);
    let fiber = root
        .plugin(
            TestPlugin::new("failing", |ctx: Context| {
                Box::pin(async move {
                    // 先注册一个 effect：卸载那一刻是要清理东西的，最容易漏出幻影状态
                    ctx.effect("doomed", |_| Ok(Disposer::noop()))?;
                    Err(CordisError::new(ErrorCode::PluginInvalid, "apply rejected"))
                })
            }),
            Value::Null,
        )
        .unwrap();
    let _ = driver.block_on(fiber.await_settled());
    assert_eq!(fiber.state(), FiberState::Failed);
    assert_eq!(
        transitions.borrow().as_slice(),
        [
            (FiberState::Pending, FiberState::Loading),
            (FiberState::Loading, FiberState::Unloading),
            (FiberState::Unloading, FiberState::Failed),
        ],
        "失败链路是 Pending → Loading → Unloading → Failed；卸载收口不报一个从未到达的 Active"
    );
}

/// 失败路径的回归网 · §8.4：apply 失败且**没有任何清理工作**时，最终 Failed 照样上报一次。
///
/// 这条是上一版漏掉的那支：`run_unload` 在没有清理工作时早退、不清转移中态，于是
/// 「报 Failed」那一刻观察者读到的还是 `Unloading`（自转），而收口处的去重会把真正的 Failed
/// 吃掉——最终一条 Failed 事件都发不出去。
#[test]
fn internal_status_reports_a_failed_activation_without_any_cleanup_work() {
    let driver = TestDriver::new();
    let root = driver.context();
    let transitions = status_recorder(&root);
    let fiber = root
        .plugin(
            // apply 什么都不注册就直接失败：has_cleanup_work() 为假，run_unload 会早退
            TestPlugin::new("failing-without-effects", |_: Context| {
                Box::pin(async {
                    Err(CordisError::new(
                        ErrorCode::PluginInvalid,
                        "apply rejected before registering anything",
                    ))
                })
            }),
            Value::Null,
        )
        .unwrap();
    let _ = driver.block_on(fiber.await_settled());
    assert_eq!(fiber.state(), FiberState::Failed);
    assert_eq!(
        transitions.borrow().as_slice(),
        [
            (FiberState::Pending, FiberState::Loading),
            (FiberState::Loading, FiberState::Unloading),
            (FiberState::Unloading, FiberState::Failed),
        ],
        "无清理工作的失败路径也必须以 Failed 收尾（不自转、不丢最后一条）"
    );
    // 没有自转：任何一次上报的旧状态都不等于新状态
    assert!(
        transitions.borrow().iter().all(|(old, new)| old != new),
        "status 上报里不该有 (X, X) 的自转：{:?}",
        transitions.borrow()
    );
}

/// §6.4 判定顺序第一条（Minor 1 的回归断言）：apply 在飞时被 dispose，`internal/status` 不在终态
/// 之后再报一条瞬态（不会出现 `Disposed → Unloading` 这种「终态复活」）。
#[test]
fn internal_status_never_reports_a_transient_after_the_fiber_is_disposed() {
    let driver = TestDriver::new();
    let root = driver.context();
    let transitions = status_recorder(&root);
    let dispose_handle: Rc<RefCell<Option<PendingDispose>>> = Rc::new(RefCell::new(None));
    let fiber = root
        .plugin(
            TestPlugin::new("self-disposing", {
                let dispose_handle = dispose_handle.clone();
                move |ctx: Context| {
                    let dispose_handle = dispose_handle.clone();
                    Box::pin(async move {
                        // 激活还在飞的时候把自己 dispose 掉：只 poll 一次（同步部分就位——
                        // `uid` 清空、teardown 通知、排卸载），收敛留给后面的驱动。
                        let mut pending = Box::pin(ctx.fiber().dispose());
                        let (waker, _) = flag_waker();
                        let _ = poll_once(&mut pending, &waker);
                        *dispose_handle.borrow_mut() = Some(pending as PendingDispose);
                        Ok(())
                    })
                }
            }),
            Value::Null,
        )
        .unwrap();
    let _ = driver.block_on(fiber.await_settled());
    assert_eq!(fiber.state(), FiberState::Disposed, "终态正确");
    let pending = dispose_handle.borrow_mut().take();
    if let Some(pending) = pending {
        driver.block_on(pending);
    }
    assert_eq!(fiber.state(), FiberState::Disposed);

    assert_eq!(
        transitions.borrow().as_slice(),
        [
            (FiberState::Pending, FiberState::Loading),
            (FiberState::Loading, FiberState::Disposed),
        ],
        "uid 清空之后就是 Disposed：被取代的激活 / 卸载收口都不再报 Loading 或 Unloading"
    );
    assert!(
        transitions
            .borrow()
            .iter()
            .all(|(old, _)| *old != FiberState::Disposed),
        "终态之后不再上报新状态（§6.4 判定顺序第一条：uid 为 None → Disposed）：{:?}",
        transitions.borrow()
    );
}

/// 救回路径（Major 1 的回归网）· K4：Failed → update() 的 status 序列是 Failed → Loading → Active，
/// 中间没有「Failed → Active」的幻影（清 error 之后要重挂，先去 Loading）。
#[test]
fn internal_status_reports_a_recovery_through_loading_without_a_phantom_active() {
    let driver = TestDriver::new();
    let root = driver.context();
    let transitions = status_recorder(&root);
    let attempts = Rc::new(Cell::new(0usize));
    let fiber = root
        .plugin(
            TestPlugin::new("flaky", {
                let attempts = attempts.clone();
                move |ctx: Context| {
                    let attempts = attempts.clone();
                    Box::pin(async move {
                        let round = attempts.get();
                        attempts.set(round + 1);
                        ctx.effect("doomed", |_| Ok(Disposer::noop()))?;
                        if round == 0 {
                            return Err(CordisError::new(
                                ErrorCode::PluginInvalid,
                                "first activation fails",
                            ));
                        }
                        Ok(())
                    })
                }
            }),
            Value::Null,
        )
        .unwrap();
    let _ = driver.block_on(fiber.await_settled());
    assert_eq!(fiber.state(), FiberState::Failed, "第一次激活失败");
    assert_eq!(attempts.get(), 1);
    transitions.borrow_mut().clear();

    // update() 是唯一清 error 的入口（K4）：清掉之后重挂，这一次 apply 过
    driver
        .block_on(fiber.update(json!({ "v": 1 })))
        .expect("update 救回成功");
    assert_eq!(fiber.state(), FiberState::Active);
    assert_eq!(attempts.get(), 2);
    assert_eq!(
        transitions.borrow().as_slice(),
        [
            (FiberState::Failed, FiberState::Loading),
            (FiberState::Loading, FiberState::Active),
        ],
        "救回路径是 Failed → Loading → Active：不报 Failed → Active 的幻影"
    );
}

/// Major 2 的回归网 · K10：`internal/update` 的 hook 返回 Err 时，`update()` 一个字段都不改
/// （连续两次失败也不漂）。
#[test]
fn a_failing_update_hook_leaves_every_field_untouched() {
    let driver = TestDriver::new();
    let root = driver.context();
    let fiber = root
        .plugin(
            TestPlugin::new("rejecting-update", |ctx: Context| {
                Box::pin(async move {
                    // hook 归这条 fiber（internal/update 的作用域只及自己），
                    // 配置里带 `boom` 就拒绝这次更新。
                    ctx.on(
                        internal::update(),
                        Hook::waterfall::<UpdateDecision, _>(
                            |event: &UpdateEvent, next: Next<UpdateDecision>| {
                                let boom = event
                                    .config()
                                    .get("boom")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false);
                                if boom {
                                    return Err(CordisError::new(
                                        ErrorCode::PluginInvalid,
                                        "update hook rejected the config",
                                    ));
                                }
                                next.call()
                            },
                        ),
                    )?;
                    Ok(())
                })
            }),
            Value::Null,
        )
        .unwrap();
    driver.block_on(fiber.await_settled()).unwrap();

    // 先成功更新一次，拿到非空基线
    driver.block_on(fiber.update(json!({ "v": 1 }))).unwrap();
    let raw_before = fiber.config_raw();
    let effective_before = fiber.config_effective();
    let revision_before = fiber.config_revision();
    assert_eq!(raw_before, json!({ "v": 1 }));
    assert_eq!(effective_before, Some(json!({ "v": 1 })));
    assert_eq!(revision_before, 1);

    // 连续两次失败：四个字段一个都不动（不出现「raw 是新值、effective 还是旧值」的半截状态）
    for payload in [
        json!({ "boom": true, "n": 1 }),
        json!({ "boom": true, "n": 2 }),
    ] {
        let error = driver
            .block_on(fiber.update(payload))
            .expect_err("hook 拒绝这次更新");
        assert_eq!(error.code, ErrorCode::PluginInvalid);
        assert_eq!(fiber.config_raw(), raw_before, "config_raw 不动");
        assert_eq!(
            fiber.config_effective(),
            effective_before,
            "config_effective 不动"
        );
        assert_eq!(
            fiber.config_revision(),
            revision_before,
            "config_revision 不动"
        );
        assert_eq!(fiber.state(), FiberState::Active, "fiber 还是 Active");
    }

    // 失败没有留下污染：下一次合法更新照常生效（轮次只涨一次）
    driver.block_on(fiber.update(json!({ "v": 3 }))).unwrap();
    assert_eq!(fiber.config_effective(), Some(json!({ "v": 3 })));
    assert_eq!(fiber.config_revision(), revision_before + 1);
}

/// D-M1-30：`internal/commit` 的观察者失败 → 这次更新整体中止，
/// `config` / `config_raw` / `config_effective` / `config_revision` **一个字段都不写**。
#[test]
fn a_failing_commit_observer_aborts_the_update_without_touching_any_field() {
    let driver = TestDriver::new();
    let root = driver.context();
    let reject = Rc::new(Cell::new(false));
    {
        let reject = reject.clone();
        root.on(
            internal::commit(),
            Hook::plain(move |_event: &CommitEvent| {
                if reject.get() {
                    return Err(CordisError::new(
                        ErrorCode::PluginInvalid,
                        "commit observer rejected the config",
                    ));
                }
                Ok(())
            }),
        )
        .unwrap();
    }
    let fiber = root
        .plugin(
            TestPlugin::new("commit-gate", |_: Context| Box::pin(async { Ok(()) })),
            Value::Null,
        )
        .unwrap();
    driver.block_on(fiber.await_settled()).unwrap();

    // 先成功更新一次，拿到非空基线
    driver.block_on(fiber.update(json!({ "v": 1 }))).unwrap();
    let raw_before = fiber.config_raw();
    let effective_before = fiber.config_effective();
    let revision_before = fiber.config_revision();
    assert_eq!(raw_before, json!({ "v": 1 }));
    assert_eq!(effective_before, Some(json!({ "v": 1 })));
    assert_eq!(revision_before, 1);

    // 拒绝接下来的两次提交：整次更新中止，四个字段都不动（连续失败也不漂）
    reject.set(true);
    for payload in [json!({ "v": 2 }), json!({ "v": 3 })] {
        let error = driver
            .block_on(fiber.update(payload))
            .expect_err("commit 观察者拒绝这次更新");
        assert_eq!(error.code, ErrorCode::Internal, "聚合后的错误码");
        assert!(
            error
                .details
                .iter()
                .any(|detail| detail.starts_with("plugin.invalid: ")),
            "观察者的错误按 <code>: <message> 进 details：{error}"
        );
        assert_eq!(fiber.config_raw(), raw_before, "config_raw 不动");
        assert_eq!(
            fiber.config_effective(),
            effective_before,
            "config_effective 不动"
        );
        assert_eq!(
            fiber.config_revision(),
            revision_before,
            "config_revision 不动（没重挂）"
        );
        assert_eq!(fiber.state(), FiberState::Active, "fiber 还是 Active");
    }

    // 失败没有污染：放开之后合法更新照常生效，轮次只涨一次
    reject.set(false);
    driver.block_on(fiber.update(json!({ "v": 4 }))).unwrap();
    assert_eq!(fiber.config_effective(), Some(json!({ "v": 4 })));
    assert_eq!(fiber.config_revision(), revision_before + 1);
}

/// 作用域口径（Minor 4 的断言 · 决定 9）：`internal/update` 只投给被更新 fiber 自己的 hook 链；
/// `internal/config` 与 `internal/commit` 是全局的（loader 级的解析 / 提交观察者）。
#[test]
fn update_hooks_are_per_fiber_while_config_and_commit_hooks_are_global() {
    let driver = TestDriver::new();
    let root = driver.context();
    let update_hits = Rc::new(Cell::new(0));
    let config_hits = Rc::new(Cell::new(0));
    let commit_hits = Rc::new(Cell::new(0));
    {
        let update_hits = update_hits.clone();
        root.on(
            internal::update(),
            Hook::waterfall::<UpdateDecision, _>(
                move |_event: &UpdateEvent, next: Next<UpdateDecision>| {
                    update_hits.set(update_hits.get() + 1);
                    next.call()
                },
            ),
        )
        .unwrap();
    }
    {
        let config_hits = config_hits.clone();
        root.on(
            internal::config(),
            Hook::waterfall::<Value, _>(move |_event: &ConfigEvent, next: Next<Value>| {
                config_hits.set(config_hits.get() + 1);
                next.call()
            }),
        )
        .unwrap();
    }
    {
        let commit_hits = commit_hits.clone();
        root.on(
            internal::commit(),
            Hook::plain(move |_event: &CommitEvent| {
                commit_hits.set(commit_hits.get() + 1);
                Ok(())
            }),
        )
        .unwrap();
    }
    let fiber = root
        .plugin(
            TestPlugin::new("scoped-update", |_: Context| Box::pin(async { Ok(()) })),
            Value::Null,
        )
        .unwrap();
    driver.block_on(fiber.await_settled()).unwrap();
    driver.block_on(fiber.update(json!({ "v": 1 }))).unwrap();

    assert_eq!(
        config_hits.get(),
        2,
        "internal/config 是全局的：root 上注册的解析 hook 参与子 fiber 的候选解析——\
         活跃 fiber 的 update 先解析候选一次，随后重挂的激活按 raw 再解析一次（K10 两段式：\
         每次激活都解析）"
    );
    assert_eq!(
        commit_hits.get(),
        1,
        "internal/commit 是全局的：root 上注册的提交观察者收到子 fiber 的提交"
    );
    assert_eq!(
        update_hits.get(),
        0,
        "internal/update 只投给这条 fiber 自己的链（Filtered）：root 上的 hook 不参与"
    );
}

/// 次序（Minor 5 的断言 · §8.3 第 1 步）：`internal/plugin(disposed)` 先发，`internal/status(Disposed)` 后发。
#[test]
fn dispose_notifies_plugin_before_status() {
    let driver = TestDriver::new();
    let root = driver.context();
    let order: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let order = order.clone();
        root.on(
            internal::plugin(),
            Hook::plain(move |event: &PluginEvent| {
                if event.phase() == PluginPhase::Disposed {
                    let uid_cleared = event.fiber().uid().is_none();
                    order.borrow_mut().push(if uid_cleared {
                        "plugin:disposed(uid=none)"
                    } else {
                        "plugin:disposed(uid=some)"
                    });
                }
                Ok(())
            }),
        )
        .unwrap();
    }
    {
        let order = order.clone();
        root.on(
            internal::status(),
            Hook::plain(move |event: &StatusEvent| {
                if event.fiber().state() == FiberState::Disposed {
                    order.borrow_mut().push("status:disposed");
                }
                Ok(())
            }),
        )
        .unwrap();
    }
    let fiber = root
        .plugin(
            TestPlugin::new("order", |_: Context| Box::pin(async { Ok(()) })),
            Value::Null,
        )
        .unwrap();
    driver.block_on(fiber.await_settled()).unwrap();
    order.borrow_mut().clear();

    driver.block_on(fiber.dispose());
    assert_eq!(
        order.borrow().as_slice(),
        ["plugin:disposed(uid=none)", "status:disposed"],
        "§8.3 第 1 步的次序：uid 清空 → internal/plugin(disposed) → … → internal/status(Disposed)"
    );
}

/// 观测点助手：把 internal/status 的 (旧状态, 新状态) 记下来。
fn status_recorder(root: &Context) -> Rc<RefCell<Vec<(FiberState, FiberState)>>> {
    let transitions: Rc<RefCell<Vec<(FiberState, FiberState)>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = transitions.clone();
    root.on(
        internal::status(),
        Hook::plain(move |event: &StatusEvent| {
            sink.borrow_mut()
                .push((event.old_state(), event.fiber().state()));
            Ok(())
        }),
    )
    .unwrap();
    transitions
}

/// §8.1 第 4 步 / K10：`internal/config` 与 `internal/commit` 接进配置解析。
#[test]
fn internal_config_and_commit_are_wired_into_config_resolution() {
    let driver = TestDriver::new();
    let root = driver.context();
    let committed: Rc<RefCell<Vec<Value>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let committed = committed.clone();
        root.on(
            internal::commit(),
            Hook::plain(move |event: &CommitEvent| {
                committed.borrow_mut().push(event.raw().clone());
                Ok(())
            }),
        )
        .unwrap();
    }
    {
        // internal/config 的返回值就是解析后的候选：add 一个字段，再看它有没有真的进落地值
        root.on(
            internal::config(),
            Hook::waterfall::<Value, _>(|_event: &ConfigEvent, next: Next<Value>| {
                let mut raw = next.call()?;
                raw["resolved"] = json!(true);
                Ok(raw)
            }),
        )
        .unwrap();
    }
    let fiber = root
        .plugin(
            TestPlugin::new("cfg", |_: Context| Box::pin(async { Ok(()) })),
            Value::Null,
        )
        .unwrap();
    driver.block_on(fiber.await_settled()).unwrap();
    driver
        .block_on(fiber.update(json!({ "v": 1 })))
        .expect("解析后的候选是合法配置");

    assert_eq!(
        fiber.config_effective(),
        Some(json!({ "v": 1, "resolved": true })),
        "internal/config 的返回进了有效配置"
    );
    // K10 的 raw 保留：config_raw 与 internal/commit 落的是**原始输入**（不是 waterfall 的输出）；
    // waterfall 的输出只进解析结果（config_effective / 类型化配置）。
    assert_eq!(
        fiber.config_raw(),
        json!({ "v": 1 }),
        "config_raw 是原始输入，internal/config 不改它"
    );
    assert_eq!(committed.borrow().len(), 1);
    assert_eq!(
        committed.borrow()[0],
        json!({ "v": 1 }),
        "internal/commit 收到的是原始输入"
    );
}

/// §8.1 / §10.2：`internal/status` 带 fiber 与旧状态。
#[test]
fn internal_status_reports_the_old_state_on_every_transition() {
    let driver = TestDriver::new();
    let root = driver.context();
    let transitions: Rc<RefCell<Vec<(FiberState, FiberState)>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let transitions = transitions.clone();
        root.on(
            internal::status(),
            Hook::plain(move |event: &StatusEvent| {
                transitions
                    .borrow_mut()
                    .push((event.old_state(), event.fiber().state()));
                Ok(())
            }),
        )
        .unwrap();
    }
    let sink = RecordingSink::new();
    root.install_log_sink(Rc::new(sink));
    let fiber = root
        .plugin(
            TestPlugin::new("status-probe", |_: Context| Box::pin(async { Ok(()) })),
            Value::Null,
        )
        .unwrap();
    driver.block_on(fiber.await_settled()).unwrap();
    assert_eq!(
        transitions.borrow().as_slice(),
        [
            (FiberState::Pending, FiberState::Loading),
            (FiberState::Loading, FiberState::Active),
        ],
        "激活的两步转移都发了 internal/status（旧状态 → 新状态）"
    );
    driver.block_on(fiber.dispose());
    assert_eq!(
        transitions.borrow().last().copied(),
        Some((FiberState::Active, FiberState::Disposed)),
        "dispose 也发 internal/status"
    );
}

/// K9：`internal/*` 不触发 `internal/dispatch`；非 internal 事件才触发。
#[test]
fn internal_events_do_not_emit_internal_dispatch() {
    let root = Context::root();
    let observed: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));
    {
        let observed = observed.clone();
        root.on(
            internal::dispatch(),
            Hook::plain(move |event: &DispatchEvent| {
                observed.borrow_mut().push(event.name());
                Ok(())
            }),
        )
        .unwrap();
    }

    // 非 internal 事件：派发前发一次 internal/dispatch
    root.emit(&ping(), Ping { n: 0 }, EventScope::Unfiltered)
        .unwrap();
    assert_eq!(observed.borrow().as_slice(), ["test/ping"]);
    // bail / waterfall 两种入口也一样
    let bailed: Option<i32> = root
        .bail(&ping_query(), Ping { n: 0 }, EventScope::Unfiltered)
        .unwrap();
    assert_eq!(bailed, None);
    assert_eq!(observed.borrow().as_slice(), ["test/ping", "test/query"]);
    let out = root
        .waterfall(&ping_pipe(), Ping { n: 0 }, EventScope::Unfiltered, || 7)
        .unwrap();
    assert_eq!(out, 7);
    assert_eq!(
        observed.borrow().as_slice(),
        ["test/ping", "test/query", "test/pipe"]
    );

    // internal/* 事件：一个都不触发（不论哪个形态）
    root.emit(
        &internal::service(),
        ServiceEvent::new(Rc::from("db")),
        EventScope::Unfiltered,
    )
    .unwrap();
    let _: Option<()> = root
        .bail(
            &internal::listener(),
            ListenerEvent::new("test/ping", HookForm::Plain, false, false),
            EventScope::Unfiltered,
        )
        .unwrap();
    let _ = root
        .waterfall(
            &internal::config(),
            ConfigEvent::new(
                root.plugin(
                    TestPlugin::new("no-dispatch", |_: Context| Box::pin(async { Ok(()) })),
                    Value::Null,
                )
                .unwrap(),
                json!({}),
            ),
            EventScope::Unfiltered,
            || json!({}),
        )
        .unwrap();
    assert_eq!(
        observed.borrow().as_slice(),
        ["test/ping", "test/query", "test/pipe"],
        "internal/* 不触发 internal/dispatch（K9）"
    );
}

fn ping_query() -> Event<Ping> {
    Event::new("test/query")
}

fn ping_pipe() -> Event<Ping> {
    Event::new("test/pipe")
}
