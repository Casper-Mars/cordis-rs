//! Loader 服务 / 插件 / await 拦截 / 观察面（API-15 / API-16；S-LD-06、S-LD-08；L11 的观察面）。
//!
//! 覆盖：
//! - `LoaderPlugin` 装上后 `loader` 服务可用（`ServiceKey<Loader>`、名字 `loader`），`base_url` 决定树的根、
//!   `builtins` 默认 `Builtins::preinstalled()`；
//! - 观察面 `snapshot` / `entry` / `locate` / `tasks` / `await_ready`：`EntryPhase` 五态、`EntrySnapshot` 的
//!   `error`（不抹旧值直到成功）与 `source`（有 `Locate` 时）；
//! - await 拦截：`inject: { loader: { await: true } }` 的依赖方在 `tasks()` 非空时保持 `Pending`、
//!   `tasks()` 空后收敛；不声明 / `await: false` 的依赖方不等。

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::path::Path;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::{Context, CordisError, Fiber, FiberState, Inject, LocalBoxFuture, Plugin};
use cordis_loader::entry::EntryOptions;
use cordis_loader::fs::MemoryFileStore;
use cordis_loader::loader::{
    Loader, LoaderIntercept, LoaderOptions, LoaderPlugin, TaskKind, LOADER_KEY,
};
use cordis_loader::observer::EntryPhase;
use cordis_loader::resolve::{plugin_factory, Builtins, PluginFactory, StaticResolver};
use cordis_loader::yaml::SourceLocation;
use serde_json::{json, Value};

fn opts(value: Value) -> EntryOptions {
    EntryOptions::from_json(&value)
}

fn block_on<F: Future>(future: F) -> F::Output {
    let waker = Waker::noop();
    let mut task = TaskContext::from_waker(waker);
    let mut future = pin!(future);
    for _ in 0..200_000 {
        if let Poll::Ready(value) = future.as_mut().poll(&mut task) {
            return value;
        }
    }
    panic!("future did not settle within 200000 polls");
}

/// 什么都不做的插件（用来把 entry 的 fiber 停在 Loading / Active / Pending）。
struct NoopPlugin {
    name: &'static str,
}

impl Plugin for NoopPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        self.name
    }

    fn apply(
        self: Rc<Self>,
        _ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async { Ok(()) })
    }
}

fn noop_factory(name: &'static str) -> Rc<dyn PluginFactory> {
    plugin_factory(move || NoopPlugin { name })
}

/// 依赖一个没人提供的服务（`missing`）的插件：entry 的 fiber 停在 Pending。
struct MissingDepPlugin;

impl Plugin for MissingDepPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        "needs-missing"
    }

    fn inject(&self) -> Inject {
        Inject::of(&["missing"])
    }

    fn apply(
        self: Rc<Self>,
        _ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async { Ok(()) })
    }
}

/// apply 里再装一个子插件（给 `locate` 的「子插件 fiber 沿父链落回 entry」用）。
struct SpawnChildPlugin {
    slot: Rc<RefCell<Option<Fiber>>>,
}

impl Plugin for SpawnChildPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        "parent"
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let child = ctx.plugin(NoopPlugin { name: "child" }, Value::Null)?;
            *self.slot.borrow_mut() = Some(child);
            Ok(())
        })
    }
}

/// 第一次激活失败、之后成功的插件（给「快照的 error 不抹旧值直到成功」用）。
struct FlakyPlugin {
    fail: Rc<Cell<bool>>,
}

impl Plugin for FlakyPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        "flaky"
    }

    fn apply(
        self: Rc<Self>,
        _ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        let fail = self.fail.replace(false);
        Box::pin(async move {
            if fail {
                Err(CordisError::new(
                    cordis_core::ErrorCode::PluginInvalid,
                    "first activation failed",
                ))
            } else {
                Ok(())
            }
        })
    }
}

fn spawn_child_factory(slot: Rc<RefCell<Option<Fiber>>>) -> Rc<dyn PluginFactory> {
    plugin_factory(move || SpawnChildPlugin { slot: slot.clone() })
}

fn resolver_with(plugins: &[(&'static str, Rc<dyn PluginFactory>)]) -> Rc<StaticResolver> {
    let resolver = Rc::new(StaticResolver::new(|_dir: &Path| false));
    for (name, factory) in plugins {
        resolver.register(*name, factory.clone());
    }
    resolver
}

/// 装一个 Loader 插件（`LoaderPlugin::new`：`builtins` 取预置表），等它激活后取回服务句柄。
fn mount_loader(
    ctx: &Context,
    resolver: &Rc<StaticResolver>,
    config: Value,
) -> (Rc<Loader>, Fiber) {
    let store = Rc::new(MemoryFileStore::new());
    let fiber = ctx
        .plugin(LoaderPlugin::new(store, resolver.clone()), config)
        .expect("装载 LoaderPlugin");
    block_on(fiber.await_settled()).expect("loader 插件应激活");
    assert_eq!(
        fiber.state(),
        FiberState::Active,
        "loader 插件 fiber 应 Active"
    );
    let loader = ctx.get(&LOADER_KEY).expect("loader 服务应可用");
    (loader, fiber)
}

#[test]
fn loader_plugin_registers_the_loader_service_with_base_url_and_default_builtins() {
    let root = Context::root();
    let resolver = resolver_with(&[("example", noop_factory("example"))]);
    let (loader, fiber) = mount_loader(&root, &resolver, json!({"base_url": "/proj/cordis.yml"}));

    assert_eq!(fiber.name(), "loader");
    assert_eq!(
        loader.entry_tree().base(),
        Path::new("/proj/cordis.yml"),
        "base_url 决定新建树的根"
    );
    assert_eq!(loader.builtins(), &Builtins::preinstalled());
    assert!(loader.builtins().contains("cordis:group"));
    assert!(loader.builtins().contains("cordis:include"));
    assert!(loader.snapshot().is_empty(), "新树没有 entry");
    assert!(loader.tasks().is_empty());

    // 字符串动态查询读到的就是同一个 Loader（ServiceKey<Loader> + 名字 loader）
    let service: Rc<dyn std::any::Any> = root.service("loader").expect("loader 服务");
    assert!(service.downcast_ref::<Loader>().is_some());
    assert_eq!(LOADER_KEY.name(), "loader");
}

#[test]
fn loader_base_url_falls_back_to_the_current_directory_and_builtins_can_be_replaced() {
    let root = Context::root();
    let resolver = resolver_with(&[]);
    let store = Rc::new(MemoryFileStore::new());
    // 结构体字面量形态（三个注入物都是 pub 字段；builtins 可以换掉）
    let plugin = LoaderPlugin {
        store,
        resolver,
        builtins: Builtins::empty(),
    };
    let fiber = root.plugin(plugin, json!({})).expect("装载");
    block_on(fiber.await_settled()).expect("settle");
    let loader = root.get(&LOADER_KEY).expect("loader 服务");
    assert_eq!(
        loader.entry_tree().base(),
        Path::new("."),
        "没给 base_url：退回当前目录"
    );
    assert_eq!(
        loader.builtins().names().count(),
        0,
        "with_builtins 换掉了预置表"
    );

    // LoaderOptions 的解析口径
    assert!(LoaderOptions::validate(&json!({"base_url": 3})).is_err());
    assert_eq!(
        LoaderOptions::validate(&json!({"base_url": "/a"})).expect("解析"),
        LoaderOptions::new("/a")
    );
    assert_eq!(
        LoaderOptions::validate(&Value::Null).expect("空配置"),
        LoaderOptions::default()
    );
    assert_eq!(
        LoaderOptions::new("/a").to_json(),
        json!({"base_url": "/a"})
    );
    assert_eq!(
        LoaderIntercept::from_intercept(None),
        LoaderIntercept::new(false)
    );
}

#[test]
fn tasks_track_entry_lifecycle_and_await_ready_drains_them() {
    let root = Context::root();
    let resolver = resolver_with(&[("example", noop_factory("example"))]);
    let (loader, _fiber) = mount_loader(&root, &resolver, json!({"base_url": "/proj/cordis.yml"}));
    let tree = loader.entry_tree().clone();

    block_on(tree.create(opts(json!({"id": "a", "name": "example"})), None, None)).expect("create");
    let tasks = loader.tasks();
    assert_eq!(
        tasks.len(),
        1,
        "entry 的 fiber 还在 Loading（没人驱动）：一条生命周期任务"
    );
    assert_eq!(tasks[0].entry(), "a");
    assert_eq!(tasks[0].kind(), TaskKind::Lifecycle);
    assert_eq!(
        loader.entry("a").expect("snapshot").phase(),
        EntryPhase::Mounting,
        "fibre 转移在飞 → Mounting"
    );

    // wait() 驱动转移，任务就没了
    block_on(tasks[0].wait());
    assert!(loader.tasks().is_empty(), "wait 驱动了转移");
    let snapshot = loader.entry("a").expect("snapshot");
    assert_eq!(snapshot.phase(), EntryPhase::Active);
    assert_eq!(snapshot.fiber(), Some(FiberState::Active));

    // 再建一条，这次交给 await_ready 等空
    block_on(tree.create(opts(json!({"id": "b", "name": "example"})), None, None)).expect("create");
    assert_eq!(loader.tasks().len(), 1);
    block_on(loader.await_ready());
    assert!(loader.tasks().is_empty(), "await_ready 把任务等空");
    assert_eq!(loader.entry("b").expect("b").phase(), EntryPhase::Active);

    // 任务全无时 await_ready 直接返回（不挂）
    block_on(loader.await_ready());
}

#[test]
fn await_intercept_keeps_dependents_pending_until_loader_tasks_drain() {
    let root = Context::root();
    let resolver = resolver_with(&[("example", noop_factory("example"))]);
    let (loader, _fiber) = mount_loader(&root, &resolver, json!({"base_url": "/proj/cordis.yml"}));
    let tree = loader.entry_tree().clone();

    // 一条还没被驱动的 entry：loader.tasks() 非空
    block_on(tree.create(opts(json!({"id": "busy", "name": "example"})), None, None))
        .expect("create");
    assert_eq!(loader.tasks().len(), 1);

    // await: true 的依赖方：停在 Pending
    let waiting = root
        .inject(
            Inject::of(&["loader"]).with_intercept("loader", Rc::new(LoaderIntercept::new(true))),
            |_ctx| Box::pin(async { Ok(()) }),
        )
        .expect("装载等 loader 的依赖方");
    assert_eq!(
        waiting.state(),
        FiberState::Pending,
        "tasks 非空 → 声明 await 的依赖方不入就绪"
    );

    // 不声明 await 的依赖方不等
    let control = root
        .inject(Inject::of(&["loader"]), |_ctx| Box::pin(async { Ok(()) }))
        .expect("装载不等的依赖方");
    block_on(control.await_settled()).expect("不等 loader 的依赖方应直接激活");
    assert_eq!(
        control.state(),
        FiberState::Active,
        "不声明 await 的依赖方不等"
    );
    assert_eq!(loader.tasks().len(), 1, "control 激活不影响 loader 任务");

    // await: false 的依赖方也不等
    let no_await = root
        .inject(
            Inject::of(&["loader"]).with_intercept("loader", Rc::new(LoaderIntercept::new(false))),
            |_ctx| Box::pin(async { Ok(()) }),
        )
        .expect("装载 await=false 的依赖方");
    block_on(no_await.await_settled()).expect("await=false 不等");
    assert_eq!(no_await.state(), FiberState::Active, "await: false 也不等");

    // 任务清空后收敛
    block_on(loader.await_ready());
    assert!(loader.tasks().is_empty());
    assert_eq!(waiting.state(), FiberState::Active, "tasks 空后唤醒并收敛");
}

#[test]
fn entry_inject_object_declares_the_await_intercept_for_its_fiber() {
    let root = Context::root();
    let resolver = resolver_with(&[
        ("example", noop_factory("example")),
        ("needs-loader", noop_factory("needs-loader")),
    ]);
    let (loader, _fiber) = mount_loader(&root, &resolver, json!({"base_url": "/proj/cordis.yml"}));
    let tree = loader.entry_tree().clone();

    block_on(tree.create(opts(json!({"id": "busy", "name": "example"})), None, None))
        .expect("create busy");
    assert_eq!(loader.tasks().len(), 1);

    // entry 的 inject 对象形态：{ loader: { await: true } }（树把名字 + intercept 配置合并进 fiber）
    block_on(tree.create(
        opts(json!({
            "id": "waiter",
            "name": "needs-loader",
            "inject": { "loader": { "await": true } }
        })),
        None,
        None,
    ))
    .expect("create waiter");
    let waiter = tree.resolve("waiter").expect("waiter entry");
    let fiber = waiter.fiber().expect("waiter fiber");
    assert_eq!(
        fiber.state(),
        FiberState::Pending,
        "inject 对象里的 await:true 让它等 loader 任务"
    );
    assert!(fiber.inject().contains("loader"), "对象键也进依赖表");
    assert!(
        fiber.inject().has_intercept("loader"),
        "对象值作为这条依赖的 intercept 配置留在声明上"
    );
    assert_eq!(
        loader.entry("waiter").expect("snapshot").phase(),
        EntryPhase::Pending
    );
    assert_eq!(loader.tasks().len(), 1, "busy 那条任务还在");

    block_on(loader.await_ready());
    assert!(loader.tasks().is_empty());
    assert_eq!(
        fiber.state(),
        FiberState::Active,
        "tasks 空后 entry 的 fiber 收敛"
    );
    assert_eq!(
        loader.entry("waiter").expect("snapshot").phase(),
        EntryPhase::Active
    );
}

#[test]
fn locate_walks_the_fiber_parent_chain_to_the_entry() {
    let root = Context::root();
    let child_slot: Rc<RefCell<Option<Fiber>>> = Rc::new(RefCell::new(None));
    let resolver = resolver_with(&[
        ("parent", spawn_child_factory(child_slot.clone())),
        ("child", noop_factory("child")),
    ]);
    let (loader, _fiber) = mount_loader(&root, &resolver, json!({"base_url": "/proj/cordis.yml"}));
    let tree = loader.entry_tree().clone();

    block_on(tree.create(opts(json!({"id": "p", "name": "parent"})), None, None)).expect("create");
    block_on(loader.await_ready());
    let entry_fiber = tree
        .resolve("p")
        .expect("p entry")
        .fiber()
        .expect("entry fiber");
    let child = child_slot.borrow().clone().expect("子插件 fiber");
    block_on(child.await_settled()).expect("child settle");

    assert_eq!(
        loader.locate(&entry_fiber),
        Some("p".to_owned()),
        "entry 自己的 fiber 落回这个 entry"
    );
    assert_eq!(
        loader.locate(&child),
        Some("p".to_owned()),
        "子插件的 fiber 沿父链落回同一个 entry"
    );
    assert_eq!(
        loader.locate(&root.fiber()),
        None,
        "根 fiber 不在任何 entry 下"
    );
}

#[test]
fn snapshot_reports_phase_error_source_and_fiber() {
    let root = Context::root();
    let fail = Rc::new(Cell::new(true));
    let fail_in = fail.clone();
    let resolver = resolver_with(&[
        ("example", noop_factory("example")),
        ("needs-missing", plugin_factory(|| MissingDepPlugin)),
        (
            "flaky",
            plugin_factory(move || FlakyPlugin {
                fail: fail_in.clone(),
            }),
        ),
    ]);
    let (loader, _fiber) = mount_loader(&root, &resolver, json!({"base_url": "/proj/cordis.yml"}));
    let tree = loader.entry_tree().clone();

    // Active
    block_on(tree.create(opts(json!({"id": "active", "name": "example"})), None, None))
        .expect("create active");
    block_on(loader.await_ready());
    let active = loader.entry("active").expect("snapshot");
    assert_eq!(active.id(), "active");
    assert_eq!(active.name(), "example");
    assert!(!active.group());
    assert_eq!(active.phase(), EntryPhase::Active);
    assert!(active.error().is_none());
    assert!(active.source().is_none(), "没装 Locate：source 是 None");
    assert_eq!(active.fiber(), Some(FiberState::Active));
    assert_eq!(loader.snapshot().len(), 1);
    assert!(loader.entry("nope").is_none(), "找不到的 entry 给 None");

    // Pending（缺依赖）
    block_on(tree.create(
        opts(json!({"id": "pending", "name": "needs-missing"})),
        None,
        None,
    ))
    .expect("create pending");
    let pending = loader.entry("pending").expect("snapshot");
    assert_eq!(pending.phase(), EntryPhase::Pending);
    assert_eq!(pending.fiber(), Some(FiberState::Pending));
    assert!(pending.error().is_none());

    // Disabled（自身 disabled：不启动）
    block_on(tree.create(
        opts(json!({"id": "off", "name": "example", "disabled": true})),
        None,
        None,
    ))
    .expect("create off");
    let off = loader.entry("off").expect("snapshot");
    assert_eq!(off.phase(), EntryPhase::Disabled);
    assert_eq!(off.fiber(), None);

    // Failed（import 失败）：error 带 loader.module_not_found，且不抹旧值直到成功
    block_on(tree.create(opts(json!({"id": "bad", "name": "nope"})), None, None))
        .expect("create bad");
    let bad = loader.entry("bad").expect("snapshot");
    assert_eq!(bad.phase(), EntryPhase::Failed);
    assert_eq!(bad.fiber(), None);
    let error = bad.error().expect("导入失败要留错误").to_owned();
    assert!(
        error.contains("loader.module_not_found"),
        "错误码要在快照里：{error}"
    );
    assert!(
        error.contains("module not found: nope"),
        "原因要在快照里：{error}"
    );

    // 改成能解析的 name 重试成功后，旧错误才清掉
    let entry = tree.resolve("bad").expect("bad entry");
    block_on(entry.update(opts(json!({"name": "example"})), false, true)).expect("修复 name");
    block_on(loader.await_ready());
    let recovered = loader.entry("bad").expect("snapshot");
    assert_eq!(recovered.phase(), EntryPhase::Active);
    assert!(recovered.error().is_none(), "成功之后旧错误清掉");
    assert_eq!(recovered.name(), "example");

    // Failed（激活失败）→ update 成功后恢复；错误在失败期间保留
    block_on(tree.create(opts(json!({"id": "flaky", "name": "flaky"})), None, None))
        .expect("create flaky");
    block_on(loader.await_ready());
    let flaky = tree.resolve("flaky").expect("flaky entry");
    let flaky_fiber = flaky.fiber().expect("flaky fiber");
    assert_eq!(flaky_fiber.state(), FiberState::Failed, "第一次激活失败");
    let snapshot = loader.entry("flaky").expect("snapshot");
    assert_eq!(snapshot.phase(), EntryPhase::Failed);
    assert!(
        snapshot
            .error()
            .is_some_and(|error| error.contains("first activation failed")),
        "fiber 的失败原因进快照：{:?}",
        snapshot.error()
    );
    // 再读一次：旧错误还在
    assert!(loader.entry("flaky").expect("snapshot").error().is_some());
    // update 清错误并重挂；第二次激活成功 → 错误清空、状态 Active
    block_on(flaky_fiber.update(json!({"attempt": 2}))).expect("重试激活");
    let snapshot = loader.entry("flaky").expect("snapshot");
    assert_eq!(snapshot.phase(), EntryPhase::Active);
    assert!(snapshot.error().is_none(), "成功之后旧错误清掉");

    // group 条目：group = true，phase 由 group 载体的 fiber 给出
    block_on(tree.create(
        opts(json!({"id": "grp", "name": "cordis:group", "group": true, "config": []})),
        None,
        None,
    ))
    .expect("create group");
    block_on(loader.await_ready());
    let group = loader.entry("grp").expect("snapshot");
    assert!(group.group());
    assert_eq!(group.name(), "cordis:group");
    assert_eq!(group.phase(), EntryPhase::Active);

    // source：装了 Locate 之后，能查到的 entry 带上源位置
    tree.set_entry_source(Some(Rc::new(move |id: &str| {
        (id == "active").then(|| SourceLocation {
            filename: "cordis.yml".to_owned(),
            line: 3,
            column: 5,
        })
    })));
    let active = loader.entry("active").expect("snapshot");
    assert_eq!(
        active.source(),
        Some(&SourceLocation {
            filename: "cordis.yml".to_owned(),
            line: 3,
            column: 5,
        })
    );
    assert!(loader
        .entry("pending")
        .expect("snapshot")
        .source()
        .is_none());
}
