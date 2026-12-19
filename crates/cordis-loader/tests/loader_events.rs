//! `loader/*` 的 5 个事件：描述符名字与发点（设计 §7.2 / §7.3；API-16；L11）。
//!
//! 5 个是全部（设计 §7.2 标题的「六个」是计数口误：表里第 6 行是「同上，不重复计」，上游也只有
//! 这 5 个；`exit` 不实现）。这里逐条钉发点与范围：
//! - `loader/entry-init`：Entry 构造、fiber 未建时 emit，全上下文；
//! - `loader/patch-context`：waterfall，包住「换覆盖表（+ 需要时 fiber.update）」，全上下文；
//! - `loader/partial-dispose`：emit(entry, legacy, active)，重挂前 active=true / remove / 拒绝时 active=false；
//! - `loader/config-update`：emit 无参，全上下文，树侧变更进入接收方（journal）之前；根树不发；
//! - `loader/volatile-update`：emit(paths)，只投所属 fiber（`EventScope::Filtered`），监听者抛错只 warn。

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::future::Future;
use std::path::Path;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::schema::PathSeg;
use cordis_core::{
    ConfigPath, Context, CordisError, ErrorCode, FiberState, Hook, LocalBoxFuture, Next, Plugin,
};
use cordis_loader::entry::{entry_of, Entry, EntryOptions};
use cordis_loader::events::{self, PartialDisposeEvent, PatchContextEvent};
use cordis_loader::observer::EntryPhase;
use cordis_loader::resolve::{plugin_factory, PluginFactory, StaticResolver};
use cordis_loader::tree::{EntryChange, EntryCommit, EntryTree, TreeDeps, TreeError};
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

/// apply 里监听 `loader/volatile-update` 的插件（监听归 entry 的根 fiber）。
struct ListenPlugin {
    name: &'static str,
    received: Rc<RefCell<Vec<Vec<ConfigPath>>>>,
    fail: bool,
}

impl Plugin for ListenPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        self.name
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        let received = self.received.clone();
        let fail = self.fail;
        Box::pin(async move {
            ctx.on(
                events::volatile_update(),
                Hook::plain(move |paths: &Vec<ConfigPath>| {
                    received.borrow_mut().push(paths.clone());
                    if fail {
                        Err(CordisError::new(
                            ErrorCode::Internal,
                            "volatile listener failed",
                        ))
                    } else {
                        Ok(())
                    }
                }),
            )?;
            Ok(())
        })
    }
}

fn listen_factory(
    name: &'static str,
    received: Rc<RefCell<Vec<Vec<ConfigPath>>>>,
    fail: bool,
) -> Rc<dyn PluginFactory> {
    plugin_factory(move || ListenPlugin {
        name,
        received: received.clone(),
        fail,
    })
}

/// `partial-dispose` 的记录：`(active, entry id, legacy id, legacy name, legacy 有没有 config)`。
type PartialDisposeLog = Rc<RefCell<Vec<(bool, String, Option<String>, Option<String>, bool)>>>;

fn resolver_with(plugins: &[(&'static str, Rc<dyn PluginFactory>)]) -> Rc<StaticResolver> {
    let resolver = Rc::new(StaticResolver::new(|_dir: &Path| false));
    for (name, factory) in plugins {
        resolver.register(*name, factory.clone());
    }
    resolver
}

fn tree_from(resolver: &Rc<StaticResolver>) -> EntryTree {
    EntryTree::new(
        Context::root(),
        TreeDeps::new(resolver.clone(), "/proj/cordis.yml"),
    )
    .expect("tree")
}

fn settle_all(tree: &EntryTree) {
    for entry in tree.entries() {
        if let Some(fiber) = entry.fiber() {
            if fiber.uid().is_some() {
                let _ = block_on(fiber.await_settled());
            }
        }
    }
}

#[test]
fn five_loader_event_descriptors_are_declared_with_stable_names() {
    let names = [
        events::entry_init().name(),
        events::patch_context().name(),
        events::partial_dispose().name(),
        events::config_update().name(),
        events::volatile_update().name(),
    ];
    assert_eq!(
        names,
        [
            "loader/entry-init",
            "loader/patch-context",
            "loader/partial-dispose",
            "loader/config-update",
            "loader/volatile-update",
        ]
    );
    let unique: HashSet<&str> = names.into_iter().collect();
    assert_eq!(unique.len(), 5, "5 个不同的名字（不是 6 个）");

    // 同一描述符两次现造出来是同一个名字与类型
    assert_eq!(events::entry_init().name(), events::entry_init().name());
    assert_eq!(
        events::patch_context().name(),
        events::patch_context().name()
    );
}

#[test]
fn entry_init_fires_when_the_entry_is_constructed_before_any_fiber() {
    let root = Context::root();
    let resolver = resolver_with(&[("example", noop_factory("example"))]);
    let tree = EntryTree::new(
        root.clone(),
        TreeDeps::new(resolver.clone(), "/proj/cordis.yml"),
    )
    .expect("tree");

    // (fiber 是否已建, 拿不拿得到 entry 自己的上下文, 名字是否已写入选项)
    let seen: Rc<RefCell<Vec<(bool, bool, bool)>>> = Rc::new(RefCell::new(Vec::new()));
    let seen_in = seen.clone();
    root.on(
        events::entry_init(),
        Hook::plain(move |entry: &Rc<Entry>| {
            seen_in.borrow_mut().push((
                entry.fiber().is_some(),
                entry_of(&entry.ctx()).is_some(),
                entry.options().name().is_some(),
            ));
            Ok(())
        }),
    )
    .expect("监听 entry-init");

    block_on(tree.create(opts(json!({"id": "a", "name": "example"})), None, None)).expect("create");
    {
        let seen = seen.borrow();
        assert_eq!(seen.len(), 1, "构造一条 entry 发一次 entry-init");
        assert!(!seen[0].0, "emit 时 fiber 还没建");
        assert!(
            seen[0].1,
            "监听者拿得到 entry 自己的上下文（ENTRY_KEY 注解）"
        );
        assert!(
            !seen[0].2,
            "Entry 构造时选项还没有写入（与 dsh 的构造函数同序）"
        );
    }
    let entry = tree.resolve("a").expect("entry");
    assert!(entry.fiber().is_some(), "create 之后 fiber 才建出来");
}

#[test]
fn patch_context_wraps_the_scope_table_swap() {
    // scope_label 是「只看作用域链」的读面：换表前读不到 isolate 覆盖，换表后读得到。
    let root = Context::root();
    let resolver = resolver_with(&[("example", noop_factory("example"))]);
    let tree = EntryTree::new(
        root.clone(),
        TreeDeps::new(resolver.clone(), "/proj/cordis.yml"),
    )
    .expect("tree");

    let seen: Rc<RefCell<Vec<(String, bool, bool)>>> = Rc::new(RefCell::new(Vec::new()));
    let seen_in = seen.clone();
    root.on(
        events::patch_context(),
        Hook::waterfall::<(), _>(move |event: &PatchContextEvent, next: Next<()>| {
            let id = event.entry().id();
            let before = event.entry().ctx().scope_label("demo").is_some();
            let result = next.call();
            let after = event.entry().ctx().scope_label("demo").is_some();
            seen_in.borrow_mut().push((id, before, after));
            result
        }),
    )
    .expect("监听 patch-context");

    // create：`Entry::init` 里 import 成功之后走一次 `_patch_context([])`（换表 → apply 日志 →
    // spawn；设计 §8.1 第 6 步 / 上游 `_init`）。import 失败时不走，见下一条用例。
    block_on(tree.create(
        opts(json!({"id": "iso", "name": "example", "isolate": {"demo": true}})),
        None,
        None,
    ))
    .expect("create");
    {
        let seen = seen.borrow();
        assert_eq!(seen.len(), 1, "新建 entry 走一次 patch-context");
        assert_eq!(seen[0].0, "iso");
        assert!(!seen[0].1, "换表前读不到 isolate 覆盖");
        assert!(seen[0].2, "换表在 waterfall 的默认终端里做");
    }
    settle_all(&tree);

    // update（fiber 存活）：重挂路径也走 patch-context
    block_on(tree.update("iso", opts(json!({"isolate": {"demo": true}})), None, None))
        .expect("update");
    assert_eq!(seen.borrow().len(), 2, "update 也走 patch-context");
    assert!(seen.borrow()[1].2, "update 之后覆盖表仍在");
}

/// 设计 §8.1 第 6 步 / 上游 `entry.ts` 的 `_init`：**import 失败时不发 `loader/patch-context`、
/// 不换 isolate / intercept 表**（`patch-context` 在 import 成功之后、spawn 之前）。
#[test]
fn patch_context_is_skipped_when_the_import_fails() {
    let root = Context::root();
    let resolver = resolver_with(&[("example", noop_factory("example"))]);
    let tree = EntryTree::new(
        root.clone(),
        TreeDeps::new(resolver.clone(), "/proj/cordis.yml"),
    )
    .expect("tree");

    let fired: Rc<Cell<usize>> = Rc::new(Cell::new(0));
    let fired_in = fired.clone();
    root.on(
        events::patch_context(),
        Hook::waterfall::<(), _>(move |_event: &PatchContextEvent, next: Next<()>| {
            fired_in.set(fired_in.get() + 1);
            next.call()
        }),
    )
    .expect("监听 patch-context");

    // name 解析不到：entry 记 Failed（loader.module_not_found），但事件不发、表不换
    block_on(tree.create(
        opts(json!({"id": "iso", "name": "nope", "isolate": {"demo": true}})),
        None,
        None,
    ))
    .expect("create 本身不报错（entry 记 Failed，其余 entry 继续）");
    let entry = tree.resolve("iso").expect("iso");
    assert_eq!(entry.phase(), EntryPhase::Failed);
    assert!(
        entry
            .error()
            .is_some_and(|error| error.contains("loader.module_not_found")),
        "import 失败记在 entry 上：{:?}",
        entry.error()
    );
    assert_eq!(fired.get(), 0, "import 失败：不发 loader/patch-context");
    assert!(
        entry.ctx().scope_label("demo").is_none(),
        "import 失败：isolate 覆盖表不换（上游此时直接 _report_import 返回）"
    );

    // 换成能解析的 name 重试：这时才走 patch-context、换表、建 fiber
    block_on(entry.update(opts(json!({"name": "example"})), false, true)).expect("fix name");
    settle_all(&tree);
    assert_eq!(fired.get(), 1, "import 成功之后才走 patch-context");
    assert!(
        entry.ctx().scope_label("demo").is_some(),
        "import 成功之后才把 isolate 覆盖表换上去"
    );
    assert_eq!(
        entry.fiber().expect("fiber").state(),
        FiberState::Active,
        "fiber 建出来并激活"
    );
}

#[test]
fn partial_dispose_reports_active_true_on_remount_and_false_on_remove_and_reject() {
    let root = Context::root();
    let resolver = resolver_with(&[("example", noop_factory("example"))]);
    let tree = EntryTree::new(
        root.clone(),
        TreeDeps::new(resolver.clone(), "/proj/cordis.yml"),
    )
    .expect("tree");

    // (active, entry 完整 id, legacy 的 id, legacy 的 name, legacy 有没有 config)
    let seen: PartialDisposeLog = Rc::new(RefCell::new(Vec::new()));
    let seen_in = seen.clone();
    root.on(
        events::partial_dispose(),
        Hook::plain(move |event: &PartialDisposeEvent| {
            seen_in.borrow_mut().push((
                event.active(),
                event.entry().id(),
                event.legacy().id().map(str::to_owned),
                event.legacy().name().map(str::to_owned),
                event.legacy().config().is_some(),
            ));
            Ok(())
        }),
    )
    .expect("监听 partial-dispose");

    block_on(tree.create(opts(json!({"id": "a", "name": "example"})), None, None)).expect("create");
    settle_all(&tree);
    assert!(seen.borrow().is_empty(), "create 不发 partial-dispose");

    // update（fiber 存活）→ 重挂前 active = true，legacy 是变更前的选项（还没有 config）
    block_on(tree.update("a", opts(json!({"config": {"x": 1}})), None, None)).expect("update");
    {
        let seen = seen.borrow();
        assert_eq!(seen.len(), 1);
        assert!(seen[0].0, "重挂前 active = true");
        assert_eq!(seen[0].1, "a");
        assert_eq!(seen[0].2.as_deref(), Some("a"));
        assert_eq!(seen[0].3.as_deref(), Some("example"));
        assert!(!seen[0].4, "legacy 是变更前的选项（当时没有 config）");
    }

    // remove → active = false，legacy 是移除前的选项
    block_on(tree.remove("a")).expect("remove");
    assert!(tree.resolve("a").is_err(), "remove 之后 store 里没有它");
    {
        let seen = seen.borrow();
        assert_eq!(seen.len(), 2);
        assert!(!seen[1].0, "remove 时 active = false");
        assert_eq!(seen[1].1, "a");
        assert_eq!(seen[1].2.as_deref(), Some("a"));
        assert!(seen[1].4, "legacy 是移除前的选项（带 config）");
    }

    // _reject：选项校验失败且 id 指向已登记的 entry → 先反注册 + dispose，再发 active = false
    block_on(tree.create(opts(json!({"id": "b", "name": "example"})), None, None))
        .expect("create b");
    settle_all(&tree);
    let rejected = block_on(tree.root().create(opts(json!({"id": "b", "name": 42}))));
    assert!(
        matches!(rejected, Err(TreeError::InvalidOptions(_))),
        "非法选项要被拒：{rejected:?}"
    );
    assert!(tree.resolve("b").is_err(), "被拒的 id 已经反注册");
    {
        let seen = seen.borrow();
        assert_eq!(seen.len(), 3);
        assert!(!seen[2].0, "拒绝时 active = false");
        assert_eq!(seen[2].1, "b");
        assert_eq!(seen[2].2.as_deref(), Some("b"));
    }
}

#[test]
fn config_update_fires_before_the_tree_change_reaches_the_commit_sink_only_on_persisted_trees() {
    let root = Context::root();
    let resolver = resolver_with(&[("example", noop_factory("example"))]);
    let order: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));
    let changes: Rc<RefCell<Vec<EntryChange>>> = Rc::new(RefCell::new(Vec::new()));
    let sink: Rc<dyn EntryCommit> = {
        let order = order.clone();
        let changes = changes.clone();
        Rc::new(move |change: &EntryChange| {
            order.borrow_mut().push("commit");
            changes.borrow_mut().push(change.clone());
        })
    };
    let tree = EntryTree::with_commit(
        root.clone(),
        TreeDeps::new(resolver.clone(), "/proj/cordis.yml"),
        sink,
    )
    .expect("tree");
    let order_in = order.clone();
    root.on(
        events::config_update(),
        Hook::plain(move |_event: &()| {
            order_in.borrow_mut().push("config-update");
            Ok(())
        }),
    )
    .expect("监听 config-update");

    block_on(tree.create(opts(json!({"id": "a", "name": "example"})), None, None)).expect("create");
    assert_eq!(
        &*order.borrow(),
        &["config-update", "commit"],
        "config-update 在树侧变更进入接收方（journal）之前"
    );
    assert_eq!(changes.borrow().len(), 1, "接收方照样收到变更");

    // 根树（内存树，commit 空实现）：不发 config-update（对齐 dsh 的 Loader.commit 空实现）
    let counts = Rc::new(Cell::new(0usize));
    let counts_in = counts.clone();
    let bare_root = Context::root();
    let bare = EntryTree::new(
        bare_root.clone(),
        TreeDeps::new(resolver.clone(), "/proj/cordis.yml"),
    )
    .expect("bare tree");
    bare_root
        .on(
            events::config_update(),
            Hook::plain(move |_event: &()| {
                counts_in.set(counts_in.get() + 1);
                Ok(())
            }),
        )
        .expect("监听 config-update");
    block_on(bare.create(opts(json!({"id": "a", "name": "example"})), None, None)).expect("create");
    assert_eq!(counts.get(), 0, "根树不发 config-update");
}

#[test]
fn volatile_update_is_delivered_only_to_the_owning_fiber_and_swallows_listener_failures() {
    let root = Context::root();
    let owner_hits: Rc<RefCell<Vec<Vec<ConfigPath>>>> = Rc::new(RefCell::new(Vec::new()));
    let other_hits: Rc<RefCell<Vec<Vec<ConfigPath>>>> = Rc::new(RefCell::new(Vec::new()));
    let noisy_hits: Rc<RefCell<Vec<Vec<ConfigPath>>>> = Rc::new(RefCell::new(Vec::new()));
    let resolver = resolver_with(&[
        ("owner", listen_factory("owner", owner_hits.clone(), false)),
        ("other", listen_factory("other", other_hits.clone(), false)),
        ("noisy", listen_factory("noisy", noisy_hits.clone(), true)),
        ("silent", noop_factory("silent")),
    ]);
    let tree = tree_from(&resolver);

    // 根上下文上的监听（归属根 fiber）：收不到 Filtered 的派发
    let root_hits = Rc::new(Cell::new(0usize));
    let root_hits_in = root_hits.clone();
    root.on(
        events::volatile_update(),
        Hook::plain(move |_paths: &Vec<ConfigPath>| {
            root_hits_in.set(root_hits_in.get() + 1);
            Ok(())
        }),
    )
    .expect("监听 volatile-update");

    for (id, name) in [
        ("owner", "owner"),
        ("other", "other"),
        ("noisy", "noisy"),
        ("silent", "silent"),
    ] {
        block_on(tree.create(opts(json!({"id": id, "name": name})), None, None)).expect("create");
    }
    settle_all(&tree);

    let path = ConfigPath::from_segments([PathSeg::Key("timeout".to_owned())]);
    let owner = tree.resolve("owner").expect("owner entry");
    owner.notify_volatile_update(vec![path.clone()]);
    assert_eq!(owner_hits.borrow().len(), 1, "所属 fiber 的监听收到一次");
    assert_eq!(owner_hits.borrow()[0], vec![path.clone()]);
    assert!(other_hits.borrow().is_empty(), "别的 entry 的 fiber 收不到");
    assert_eq!(root_hits.get(), 0, "根 fiber 的监听收不到（Filtered）");

    // 空路径列表不发（规则 ②：值没变不通知）
    owner.notify_volatile_update(Vec::new());
    assert_eq!(owner_hits.borrow().len(), 1, "空列表不发事件");

    // 监听者抛错只 warn，不上抛、不影响 entry（规则 ③）；事件照样算发过
    let noisy = tree.resolve("noisy").expect("noisy entry");
    noisy.notify_volatile_update(vec![path.clone(), ConfigPath::new()]);
    assert_eq!(noisy_hits.borrow().len(), 1, "抛错的监听也收到了");
    assert_eq!(
        noisy.fiber().expect("fiber").state(),
        FiberState::Active,
        "entry 的 fiber 没被带倒"
    );
    let snapshot = owner.snapshot();
    assert_eq!(
        snapshot.phase(),
        cordis_loader::observer::EntryPhase::Active
    );

    // 没有 fiber 的 entry（如 disabled）：notify 是 no-op
    block_on(tree.create(
        opts(json!({"id": "off", "name": "silent", "disabled": true})),
        None,
        None,
    ))
    .expect("create off");
    let off = tree.resolve("off").expect("off entry");
    assert!(off.fiber().is_none());
    off.notify_volatile_update(vec![path]);
    // 空 no-op 也没把其他人的计数带起来
    assert_eq!(owner_hits.borrow().len(), 1);
    assert_eq!(other_hits.borrow().len(), 0);
}
