//! 十个 internal 事件的派发点与接线（K9；设计 §7.2 / §8.1 / §8.3 / §10.2）。
//!
//! 本文件覆盖四件事：
//! - 十个描述符都在、都能按各自的形态派发（S-EVT 之外的结构面）；
//! - `internal/config` 与 `internal/commit` 接进了配置解析（`Fiber::update`）；
//! - `internal/status` 带 fiber 与旧状态；
//! - `internal/*` 不触发 `internal/dispatch`，非 internal 事件才触发。

mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use cordis_core::internal::{
    self, CommitEvent, ConfigEvent, DispatchEvent, GetEvent, ListenerEvent, PluginEvent,
    PluginPhase, ServiceEvent, SetEvent, StatusEvent, UpdateDecision, UpdateEvent,
};
use cordis_core::{Context, Event, EventScope, FiberState, Hook, HookForm, Next};
use serde_json::{json, Value};
use support::{RecordingSink, TestDriver, TestPlugin};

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

    let service_calls = Rc::new(Cell::new(0));
    {
        let service_calls = service_calls.clone();
        root.on(
            internal::service(),
            Hook::plain(move |event: &ServiceEvent| {
                assert_eq!(event.name(), "db");
                service_calls.set(service_calls.get() + 1);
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

    let commit_calls = Rc::new(Cell::new(0));
    {
        let commit_calls = commit_calls.clone();
        root.on(
            internal::commit(),
            Hook::plain(move |event: &CommitEvent| {
                assert_eq!(event.raw(), &json!({ "n": 1 }));
                commit_calls.set(commit_calls.get() + 1);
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

    let dispatch_calls = Rc::new(Cell::new(0));
    {
        let dispatch_calls = dispatch_calls.clone();
        root.on(
            internal::dispatch(),
            Hook::plain(move |event: &DispatchEvent| {
                assert_eq!(event.name(), "test/x");
                dispatch_calls.set(dispatch_calls.get() + 1);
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
    assert_eq!(service_calls.get(), 1);
    assert_eq!(commit_calls.get(), 1);
    assert_eq!(dispatch_calls.get(), 1);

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

    root.on(
        internal::config(),
        Hook::waterfall::<Value, _>(|event: &ConfigEvent, next: Next<Value>| {
            let mut raw = next.call()?;
            assert_eq!(event.raw(), &json!({ "a": 1 }));
            raw["resolved"] = json!(true);
            Ok(raw)
        }),
    )
    .unwrap();
    let resolved = root
        .waterfall(
            &internal::config(),
            ConfigEvent::new(fiber.clone(), json!({ "a": 1 })),
            EventScope::Unfiltered,
            || json!({ "a": 1 }),
        )
        .unwrap();
    assert_eq!(resolved, json!({ "a": 1, "resolved": true }));

    root.on(
        internal::get(),
        Hook::waterfall::<(), _>(|event: &GetEvent, _next: Next<()>| {
            assert_eq!(event.name(), "db");
            Ok(())
        }),
    )
    .unwrap();
    // 返回值形状在 M1 留白（R = ()）：这里是「派发点存在且能按 waterfall 走一遍」。
    root.waterfall(
        &internal::get(),
        GetEvent::new(Rc::from("db")),
        EventScope::Unfiltered,
        || (),
    )
    .unwrap();

    root.on(
        internal::set(),
        Hook::waterfall::<(), _>(|event: &SetEvent, _next: Next<()>| {
            assert_eq!(event.name(), "db");
            Ok(())
        }),
    )
    .unwrap();
    root.waterfall(
        &internal::set(),
        SetEvent::new(Rc::from("db")),
        EventScope::Unfiltered,
        || (),
    )
    .unwrap();

    // ---- bail 形态：listener ----
    root.on(
        internal::listener(),
        Hook::query::<(), _>(|event: &ListenerEvent| {
            assert_eq!(event.name(), "test/x");
            assert_eq!(event.form(), HookForm::Plain);
            assert!(!event.once() && !event.global());
            Ok(Some(()))
        }),
    )
    .unwrap();
    let replaced: Option<()> = root
        .bail(
            &internal::listener(),
            ListenerEvent::new("test/x", HookForm::Plain, false, false),
            EventScope::Unfiltered,
        )
        .unwrap();
    assert_eq!(replaced, Some(()), "bail 值即「有人接管了这次注册」");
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
    assert_eq!(fiber.config_raw(), json!({ "v": 1, "resolved": true }));
    assert_eq!(committed.borrow().len(), 1);
    assert_eq!(committed.borrow()[0], json!({ "v": 1, "resolved": true }));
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
