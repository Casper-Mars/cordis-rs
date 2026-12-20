//! 自 dispose 的 8 分支判定（设计 §8.9 / D-M2-24；S-LD-05）与上游两条映射用例。
//!
//! 源：`scripts/cordis-entry-commit.spec.ts`「reports explicit Fiber saves and self-disposal
//! but ignores child disposal」「keeps adopted entries and does not report file-driven removal or
//! owner teardown」；行为断言 S-LD-05「8 分支逐个构造命中条件，断言『写 disabled』与『不写』」。
//!
//! 落点：`crates/cordis-loader/src/tree.rs#register_entry_plugin_hook`（`internal/plugin`
//! 的 teardown 视图）与 `#self_dispose`（8 条，**顺序即行为**）。
//!
//! ## 逐条（顺序与 §8.9 的表一致）
//!
//! | # | 命中条件 | 构造方式 | 用例 |
//! | --- | --- | --- | --- |
//! | 1 | `fiber.uid().is_some()`（这是创建视图） | 建 entry 时 `internal/plugin` 的 Pending 视图 | `creation_view_does_not_write_disabled` |
//! | 2 | entry 为空（fiber 不被 loader 跟踪） | 直接挂在 root ctx 上的插件 | `a_plugin_outside_any_entry_is_ignored` |
//! | 3 | 父 fiber 的 entry 就是本 entry（子插件 fiber） | entry 的插件 `apply` 里再装一个子插件 | `child_plugin_disposal_is_not_reported_and_does_not_write` |
//! | 4 | 插件身份已从内核运行记录里注销 | **M2 无触发路径**（没有删除插件身份的入口，hmr / 动态后端在 M3） | 判据在 `crates/cordis-core/tests/plugin_events.rs` 的 `plugin_registered_stays_true_without_a_removal_path` |
//! | 5 | entry 所属树的 `ctx.fiber().uid().is_none()`（树在销毁） | 树挂在一个插件 fiber 的上下文上，dispose 那个 fiber | `tree_teardown_does_not_write_disabled` |
//! | 6 | 父 fiber 状态 `Unloading` | 移除组 entry：组的载体 fiber 卸载时把子项一起带走 | `unloading_parent_takes_the_child_without_writing_disabled` |
//! | 7 | `store[id]` 已经不是本 entry（先反注册再 dispose） | `EntryTree::remove` / 文件驱动的对账 | `loader_removal_unregisters_before_disposing_so_nothing_is_written` |
//! | 8 | `entry.disabled()` 沿父链为真（loader 行为导致的 dispose） | 直接 `Entry::update(disabled)` / 祖先组被禁 | `loader_driven_disable_is_not_written_back`、`disabling_an_ancestor_group_does_not_write_its_children` |
//!
//! **全不命中**（用户手动 dispose 一个未被停用的 entry 的根 fiber）→ 写 `disabled = true` 并
//! `commit` 一条 `EntryChange`：四组用例
//! `user_disposal_writes_disabled_and_reports_the_change`、
//! `user_disposal_inside_a_group_reports_to_that_group`、
//! `user_disposal_of_a_pending_fiber_is_still_written`、
//! `unload_logs_sit_between_the_tree_check_and_the_loader_branches`（写 disabled 的同时记一条
//! `unload` 日志）。

use std::cell::RefCell;
use std::future::Future;
use std::path::Path;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::{
    Context, CordisError, Fiber, FiberState, Inject, LocalBoxFuture, LogLevel, LogRecord, LogSink,
    Plugin,
};
use cordis_loader::entry::{Entry, EntryOptions};
use cordis_loader::fs::MemoryFileStore;
use cordis_loader::loader::LoaderPlugin;
use cordis_loader::observer::EntryPhase;
use cordis_loader::resolve::{plugin_factory, PluginFactory, StaticResolver};
use cordis_loader::tree::{EntryChange, EntryCommit, EntryTree, TargetGroup, TreeDeps};
use cordis_loader::value::ConfigValue;
use serde_json::{json, Value};

// ---------- 小工具 ----------

/// 树侧变更的报告缓冲（`EntryTree::commit` 的每条报告都进这里）。
type Changes = Rc<RefCell<Vec<EntryChange>>>;

/// `TreeHost` 把建好的树与报告缓冲交回测试线程的那一格。
type TreeHostSlot = Rc<RefCell<Option<(EntryTree, Changes)>>>;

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

fn resolver() -> Rc<StaticResolver> {
    Rc::new(StaticResolver::new(|_dir: &Path| false))
}

/// 带提交接收方的树（根上下文上）：`EntryTree::commit` 的每一条报告都进 `changes`。
fn tree_with_commit(root: &Context, resolver: &Rc<StaticResolver>) -> (EntryTree, Changes) {
    let changes: Changes = Rc::new(RefCell::new(Vec::new()));
    let sink = commit_sink(&changes);
    let tree = EntryTree::with_commit(
        root.clone(),
        TreeDeps::new(resolver.clone(), "/proj/cordis.yml"),
        sink,
    )
    .expect("tree");
    (tree, changes)
}

fn commit_sink(changes: &Changes) -> Rc<dyn EntryCommit> {
    let changes = changes.clone();
    Rc::new(move |change: &EntryChange| {
        changes.borrow_mut().push(change.clone());
    })
}

fn create(tree: &EntryTree, value: Value) -> String {
    block_on(tree.create(opts(value), None, None)).expect("create")
}

fn settle(entry: &Entry) {
    let fiber = entry.fiber().expect("fiber");
    block_on(fiber.await_settled()).expect("fiber should settle without an error");
}

fn settle_all(tree: &EntryTree) {
    for entry in tree.entries() {
        if entry.fiber().is_some() {
            settle(&entry);
        }
    }
}

/// 每条报告里的 `options.disabled`（没有 options 的移除报告给 `None`）。
fn reported_disabled(changes: &[EntryChange]) -> Vec<Option<bool>> {
    changes
        .iter()
        .map(|change| change.options.as_ref().map(EntryOptions::disabled))
        .collect()
}

// ---------- 插件壳 ----------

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

/// 依赖一个没人提供的服务（`missing`）：entry 的 fiber 停在 `Pending`。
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

/// `apply` 里再装一个子插件（上游「ignores child disposal」的入口）。
struct ParentPlugin {
    child: Rc<RefCell<Option<Fiber>>>,
}

impl Plugin for ParentPlugin {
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
            *self.child.borrow_mut() = Some(child);
            Ok(())
        })
    }
}

fn parent_factory(child: Rc<RefCell<Option<Fiber>>>) -> Rc<dyn PluginFactory> {
    plugin_factory(move || ParentPlugin {
        child: child.clone(),
    })
}

/// 把一棵带提交接收方的树挂在自己的插件上下文上：dispose 这个 fiber = 树在销毁（第 5 条）。
struct TreeHost {
    resolver: Rc<StaticResolver>,
    slot: TreeHostSlot,
}

impl Plugin for TreeHost {
    type Config = Value;

    fn name(&self) -> &str {
        "tree-host"
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let changes: Changes = Rc::new(RefCell::new(Vec::new()));
            let tree = EntryTree::with_commit(
                ctx.clone(),
                TreeDeps::new(self.resolver.clone(), "/proj/cordis.yml"),
                commit_sink(&changes),
            )?;
            *self.slot.borrow_mut() = Some((tree, changes));
            Ok(())
        })
    }
}

#[derive(Default)]
struct RecordingSink {
    records: Rc<RefCell<Vec<LogRecord>>>,
}

impl LogSink for RecordingSink {
    fn log(&self, record: &LogRecord) {
        self.records.borrow_mut().push(record.clone());
    }
}

fn install_sink(ctx: &Context) -> Rc<RefCell<Vec<LogRecord>>> {
    let records = Rc::new(RefCell::new(Vec::new()));
    ctx.install_log_sink(Rc::new(RecordingSink {
        records: records.clone(),
    }));
    records
}

fn info_messages(records: &[LogRecord]) -> Vec<String> {
    records
        .iter()
        .filter(|record| record.level == LogLevel::Info)
        .map(|record| record.message.clone())
        .collect()
}

// ---------- 「不写」：命中 8 条之一 ----------

/// 第 1 条（创建视图）：建 entry 时 `internal/plugin` 的 Pending 视图不写 disabled。
#[test]
fn creation_view_does_not_write_disabled() {
    let root = Context::root();
    let resolver = resolver();
    resolver.register("example", noop_factory("example"));
    let (tree, changes) = tree_with_commit(&root, &resolver);
    let id = create(&tree, json!({"id": "a", "name": "example"}));
    assert_eq!(id, "a");
    let entry = tree.resolve("a").expect("entry");
    settle(&entry);
    assert!(!entry.options().disabled(), "创建视图不写 disabled");
    let changes = changes.borrow();
    assert_eq!(
        reported_disabled(&changes),
        vec![Some(false)],
        "只有 create 那一条报告，且 options 里没有 disabled = true"
    );
}

/// 第 2 条：fiber 不被 loader 跟踪（直接挂在 root ctx 上的插件）→ dispose 不产报告。
#[test]
fn a_plugin_outside_any_entry_is_ignored() {
    let root = Context::root();
    let resolver = resolver();
    let (tree, changes) = tree_with_commit(&root, &resolver);
    let fiber = root
        .plugin(NoopPlugin { name: "loose" }, Value::Null)
        .expect("spawn");
    block_on(fiber.await_settled()).expect("active");
    block_on(fiber.dispose());
    assert!(
        changes.borrow().is_empty(),
        "不被 loader 跟踪的 fiber 不产报告"
    );
    assert!(tree.entries().is_empty(), "树里没有 entry 被改");
}

/// 第 3 条：entry 的子插件 fiber（不是 entry 的根 fiber）dispose 不写 disabled、不产报告。
#[test]
fn child_plugin_disposal_is_not_reported_and_does_not_write() {
    let root = Context::root();
    let child: Rc<RefCell<Option<Fiber>>> = Rc::new(RefCell::new(None));
    let resolver = resolver();
    resolver.register("parent", parent_factory(child.clone()));
    let (tree, changes) = tree_with_commit(&root, &resolver);
    create(&tree, json!({"id": "p", "name": "parent"}));
    let entry = tree.resolve("p").expect("p");
    settle(&entry);
    let child = child.borrow().clone().expect("child fiber");
    block_on(child.await_settled()).expect("child");
    changes.borrow_mut().clear();
    block_on(child.dispose());
    assert!(changes.borrow().is_empty(), "子插件 dispose 不产报告");
    assert!(!entry.options().disabled(), "子插件 dispose 不写 disabled");
    assert_eq!(
        entry.fiber().expect("fiber").state(),
        FiberState::Active,
        "entry 的根 fiber 还活着"
    );
}

/// 第 5 条：树正在被销毁（树的上下文所属 fiber 已经 dispose）→ 不写 disabled。
#[test]
fn tree_teardown_does_not_write_disabled() {
    let root = Context::root();
    let resolver = resolver();
    resolver.register("example", noop_factory("example"));
    let slot: TreeHostSlot = Rc::new(RefCell::new(None));
    let host = root
        .plugin(
            TreeHost {
                resolver: resolver.clone(),
                slot: slot.clone(),
            },
            Value::Null,
        )
        .expect("tree host");
    block_on(host.await_settled()).expect("host active");
    let (tree, changes) = slot.borrow().clone().expect("tree");
    create(&tree, json!({"id": "a", "name": "example"}));
    let entry = tree.resolve("a").expect("a");
    settle(&entry);
    changes.borrow_mut().clear();
    block_on(host.dispose());
    assert!(
        changes.borrow().is_empty(),
        "树被销毁时 entry 的 dispose 不写 disabled、不产报告"
    );
    assert!(
        !entry.options().disabled(),
        "树正在销毁，entry 不写 disabled"
    );
}

/// 第 6 条：父 fiber 状态是 `Unloading`（组的载体卸载把子项一起带走）→ 不写 disabled。
#[test]
fn unloading_parent_takes_the_child_without_writing_disabled() {
    let root = Context::root();
    let resolver = resolver();
    resolver.register("example", noop_factory("example"));
    let (tree, changes) = tree_with_commit(&root, &resolver);
    create(
        &tree,
        json!({
            "id": "g",
            "name": "cordis:group",
            "group": true,
            "config": [{"id": "x", "name": "example"}],
        }),
    );
    let group = tree.resolve("g").expect("g");
    settle(&group);
    let x = tree.resolve("x").expect("x");
    settle(&x);
    changes.borrow_mut().clear();
    block_on(tree.remove("g")).expect("remove group");
    assert_eq!(
        reported_disabled(&changes.borrow()),
        vec![None],
        "只剩组自己的 remove 报告（没有 options）"
    );
    assert!(!group.options().disabled(), "组 entry 不写 disabled");
    assert!(!x.options().disabled(), "被父一起带走的子项不写 disabled");
    assert!(tree.resolve("x").is_err(), "子项已从树里反注册");
}

/// 第 7 条：`store` 里那个 id 已经不是本 entry（`EntryTree::remove` 先反注册再 dispose）。
#[test]
fn loader_removal_unregisters_before_disposing_so_nothing_is_written() {
    let root = Context::root();
    let resolver = resolver();
    resolver.register("example", noop_factory("example"));
    let (tree, changes) = tree_with_commit(&root, &resolver);
    create(&tree, json!({"id": "a", "name": "example"}));
    let entry = tree.resolve("a").expect("a");
    settle(&entry);
    changes.borrow_mut().clear();
    block_on(tree.remove("a")).expect("remove");
    let changes = changes.borrow();
    assert_eq!(
        reported_disabled(&changes),
        vec![None],
        "只有一条 remove 报告"
    );
    assert_eq!(changes[0].id, "a");
    assert_eq!(
        changes[0].legacy.as_ref().map(EntryOptions::disabled),
        Some(false)
    );
    assert!(
        changes[0]
            .legacy
            .as_ref()
            .is_some_and(|legacy| legacy.get("disabled").is_none()),
        "legacy 里没有 disabled 键（移除不是停用）"
    );
    assert!(
        !entry.options().disabled(),
        "loader 的 remove 不写 disabled"
    );
}

/// 第 8 条：`entry.disabled()` 沿父链为真（loader 行为导致的 dispose）→ 不产报告。
#[test]
fn loader_driven_disable_is_not_written_back() {
    let root = Context::root();
    let resolver = resolver();
    resolver.register("example", noop_factory("example"));
    let (tree, changes) = tree_with_commit(&root, &resolver);
    create(&tree, json!({"id": "a", "name": "example"}));
    let entry = tree.resolve("a").expect("a");
    settle(&entry);
    changes.borrow_mut().clear();
    block_on(entry.update(opts(json!({"disabled": true})), false, true)).expect("disable");
    assert_eq!(
        entry.fiber().expect("fiber").state(),
        FiberState::Disposed,
        "停用把 fiber dispose 掉"
    );
    assert!(entry.options().disabled(), "disabled 是 update 写的");
    assert!(
        changes.borrow().is_empty(),
        "loader 行为导致的 dispose 不产报告"
    );
}

/// 第 8 条的父链形态：祖先 group 被禁 → 子项 fiber 被 dispose，子项自己不写 disabled。
#[test]
fn disabling_an_ancestor_group_does_not_write_its_children() {
    let root = Context::root();
    let resolver = resolver();
    resolver.register("example", noop_factory("example"));
    let (tree, changes) = tree_with_commit(&root, &resolver);
    create(
        &tree,
        json!({
            "id": "g",
            "name": "cordis:group",
            "group": true,
            "config": [{"id": "x", "name": "example"}],
        }),
    );
    let group = tree.resolve("g").expect("g");
    settle(&group);
    let x = tree.resolve("x").expect("x");
    settle(&x);
    changes.borrow_mut().clear();
    block_on(group.update(opts(json!({"disabled": true})), false, true)).expect("disable group");
    assert_eq!(
        x.fiber().expect("x fiber").state(),
        FiberState::Disposed,
        "父链 disabled 让子项停"
    );
    assert!(
        !x.options().disabled(),
        "子项的选项里没有 disabled：它是沿父链停的"
    );
    assert!(
        changes.borrow().is_empty(),
        "父链停用导致的 dispose 不产报告"
    );
}

// ---------- 「写」：8 条全不命中（用户手动 dispose 根 fiber） ----------

/// 用户手动 dispose entry 的根 fiber → 写 `disabled = true` 并 commit 一条变更（根树的 commit
/// 是空实现；这里是带接收方的树，报文形状照 `EntryChange`）。
#[test]
fn user_disposal_writes_disabled_and_reports_the_change() {
    let root = Context::root();
    let resolver = resolver();
    resolver.register("example", noop_factory("example"));
    let (tree, changes) = tree_with_commit(&root, &resolver);
    create(
        &tree,
        json!({"id": "a", "name": "example", "config": {"value": 1}}),
    );
    let entry = tree.resolve("a").expect("a");
    settle(&entry);
    changes.borrow_mut().clear();
    block_on(entry.fiber().expect("fiber").dispose());

    assert!(
        entry.options().disabled(),
        "用户手动 dispose → 写 disabled = true"
    );
    assert!(
        entry.parent().data()[0].disabled(),
        "父组 data 的那一行一起写"
    );
    let changes = changes.borrow();
    assert_eq!(changes.len(), 1, "一条变更报告");
    let change = &changes[0];
    assert_eq!(change.id, "a");
    assert_eq!(change.group, tree.root(), "group 是所属组");
    assert_eq!(change.from, None, "不是移动");
    assert_eq!(
        change.options.as_ref().map(EntryOptions::disabled),
        Some(true),
        "报文里的 options 带着新写的 disabled"
    );
    assert_eq!(
        change
            .options
            .as_ref()
            .and_then(|options| options.config().map(ConfigValue::to_json)),
        Some(json!({"value": 1})),
        "其余选项照旧"
    );
    assert_eq!(
        change.legacy.as_ref().map(EntryOptions::disabled),
        Some(false),
        "legacy 是写之前的 options"
    );
    assert!(
        change
            .legacy
            .as_ref()
            .is_some_and(|legacy| legacy.get("disabled").is_none()),
        "legacy 里没有 disabled 键"
    );
    assert_eq!(entry.phase(), EntryPhase::Disabled, "快照转 Disabled");
}

/// 组里的子项被用户手动 dispose → 报告算到子项所在的组，组的 `options.config` 那一行一起写。
#[test]
fn user_disposal_inside_a_group_reports_to_that_group() {
    let root = Context::root();
    let resolver = resolver();
    resolver.register("example", noop_factory("example"));
    let (tree, changes) = tree_with_commit(&root, &resolver);
    create(
        &tree,
        json!({
            "id": "g",
            "name": "cordis:group",
            "group": true,
            "config": [{"id": "x", "name": "example"}],
        }),
    );
    let group = tree.resolve("g").expect("g");
    settle(&group);
    let x = tree.resolve("x").expect("x");
    settle(&x);
    changes.borrow_mut().clear();
    block_on(x.fiber().expect("fiber").dispose());

    let target = tree.resolve_group(Some("g")).expect("subgroup");
    let changes = changes.borrow();
    assert_eq!(changes.len(), 1, "一条变更报告");
    assert_eq!(changes[0].id, "x");
    assert_eq!(changes[0].group, target, "group 是子项所在的组");
    assert_eq!(
        changes[0].options.as_ref().map(EntryOptions::disabled),
        Some(true)
    );
    assert!(x.options().disabled(), "子项自己的 options 也写了");
    let rows = match group.options().config() {
        Some(ConfigValue::Array(items)) => items.clone(),
        other => panic!("组的 config 应该是数组：{other:?}"),
    };
    assert_eq!(rows.len(), 1);
    assert!(
        EntryOptions::from_value(rows[0].clone()).disabled(),
        "组的 options.config 里那一行镜像着 disabled = true"
    );
}

/// 用户手动 dispose 一个停在 `Pending`（缺依赖）的 entry 的根 fiber：8 条仍全不命中 → 照样写。
#[test]
fn user_disposal_of_a_pending_fiber_is_still_written() {
    let root = Context::root();
    let resolver = resolver();
    resolver.register("needs-missing", plugin_factory(|| MissingDepPlugin));
    let (tree, changes) = tree_with_commit(&root, &resolver);
    create(&tree, json!({"id": "a", "name": "needs-missing"}));
    let entry = tree.resolve("a").expect("a");
    let fiber = entry.fiber().expect("fiber");
    assert_eq!(fiber.state(), FiberState::Pending, "缺依赖停在 Pending");
    changes.borrow_mut().clear();
    block_on(fiber.dispose());
    assert!(
        entry.options().disabled(),
        "Pending 的 fiber 被手动 dispose 也写 disabled"
    );
    let changes = changes.borrow();
    assert_eq!(reported_disabled(&changes), vec![Some(true)]);
    assert_eq!(entry.phase(), EntryPhase::Disabled);
}

/// `unload` 日志（`show_log`）打在**第 5 条之后、第 6 条之前**：树还活着时的手动 dispose 与
/// loader remove 都记一条；`enable_logs` 关、group entry 不记（对齐上游 `showLog` 的位置）。
#[test]
fn unload_logs_sit_between_the_tree_check_and_the_loader_branches() {
    let root = Context::root();
    let records = install_sink(&root);
    let resolver = resolver();
    resolver.register("example", noop_factory("example"));
    let (tree, _changes) = tree_with_commit(&root, &resolver);

    // enable_logs 关（默认）：手动 dispose 写 disabled，但不记 unload 日志
    create(&tree, json!({"id": "a", "name": "example"}));
    let a = tree.resolve("a").expect("a");
    settle(&a);
    records.borrow_mut().clear();
    block_on(a.fiber().expect("fiber").dispose());
    assert!(a.options().disabled());
    assert!(
        !info_messages(&records.borrow())
            .iter()
            .any(|line| line == "unload plugin example"),
        "enable_logs 关：不记 unload"
    );

    // 开日志：手动 dispose 记一条 unload
    tree.set_enable_logs(true);
    create(&tree, json!({"id": "b", "name": "example"}));
    let b = tree.resolve("b").expect("b");
    settle(&b);
    records.borrow_mut().clear();
    block_on(b.fiber().expect("fiber").dispose());
    assert_eq!(
        info_messages(&records.borrow()),
        vec!["unload plugin example".to_owned()],
        "手动 dispose 在写 disabled 之前先记一条 unload"
    );

    // loader remove（第 7 条）：同样先记 unload（show_log 在第 6 / 7 条之前）
    create(&tree, json!({"id": "c", "name": "example"}));
    let c = tree.resolve("c").expect("c");
    settle(&c);
    records.borrow_mut().clear();
    block_on(tree.remove("c")).expect("remove");
    assert_eq!(
        info_messages(&records.borrow()),
        vec!["unload plugin example".to_owned()],
        "remove 驱动的 dispose 也记 unload"
    );

    // group entry：show_log 条件（非 group）不满足 → 不记
    create(
        &tree,
        json!({"id": "g", "name": "cordis:group", "group": true, "config": []}),
    );
    let g = tree.resolve("g").expect("g");
    settle(&g);
    records.borrow_mut().clear();
    block_on(tree.remove("g")).expect("remove group");
    assert!(
        info_messages(&records.borrow()).is_empty(),
        "group entry 不打 unload 日志"
    );
}

// ---------- 上游两条映射 ----------

/// `scripts/cordis-entry-commit.spec.ts`「reports explicit Fiber saves and self-disposal but
/// ignores child disposal」：显式 `fiber.update` 报一条（回写），子插件 dispose 不报，手动
/// `fiber.dispose()` 报一条 `disabled = true`（`legacy` 里没有 disabled）。
#[test]
fn upstream_reports_explicit_fiber_saves_and_self_disposal_but_ignores_child_disposal() {
    let root = Context::root();
    let child: Rc<RefCell<Option<Fiber>>> = Rc::new(RefCell::new(None));
    let resolver = resolver();
    resolver.register("parent", parent_factory(child.clone()));
    // 上游 fixture 装的是 Loader：显式 Fiber 保存的报告来自 Loader 注册的 internal/commit 回写
    // （只建树不装 Loader 就没有回写，见 crate::loader 的说明）。
    let loader_fiber = root
        .plugin(
            LoaderPlugin::new(Rc::new(MemoryFileStore::new()), resolver.clone()),
            json!({"base_url": "/proj/loader.yml"}),
        )
        .expect("mount loader");
    block_on(loader_fiber.await_settled()).expect("loader active");
    let (tree, changes) = tree_with_commit(&root, &resolver);
    create(
        &tree,
        json!({"id": "a", "name": "parent", "config": {"value": 1}}),
    );
    let entry = tree.resolve("a").expect("a");
    settle(&entry);
    let fiber = entry.fiber().expect("fiber");
    let child = child.borrow().clone().expect("child fiber");
    block_on(child.await_settled()).expect("child");

    // 显式 Fiber 保存：回写一条（legacy 是旧 config，options 是新 config）
    changes.borrow_mut().clear();
    block_on(fiber.update(json!({"value": 2}))).expect("fiber update");
    {
        let changes = changes.borrow();
        assert_eq!(changes.len(), 1, "显式 Fiber 保存报一条");
        let change = &changes[0];
        assert_eq!(
            change
                .legacy
                .as_ref()
                .and_then(|legacy| legacy.config().map(ConfigValue::to_json)),
            Some(json!({"value": 1})),
            "legacy 是旧配置"
        );
        assert_eq!(
            change
                .options
                .as_ref()
                .and_then(|options| options.config().map(ConfigValue::to_json)),
            Some(json!({"value": 2})),
            "options 是新配置"
        );
        assert_eq!(
            change.options.as_ref().map(EntryOptions::disabled),
            Some(false),
            "回写不写 disabled"
        );
    }

    // 子插件 dispose：不报
    changes.borrow_mut().clear();
    block_on(child.dispose());
    assert!(changes.borrow().is_empty(), "子插件 dispose 不报");

    // 手动 dispose entry 的根 fiber：报一条 disabled = true，legacy 里没有 disabled
    changes.borrow_mut().clear();
    block_on(fiber.dispose());
    let changes = changes.borrow();
    assert_eq!(changes.len(), 1, "自 dispose 报一条");
    let change = &changes[0];
    assert_eq!(change.id, "a");
    assert_eq!(
        change.options.as_ref().map(EntryOptions::disabled),
        Some(true),
        "options.disabled = true"
    );
    assert_eq!(
        change.legacy.as_ref().map(EntryOptions::disabled),
        Some(false),
        "legacy.disabled 是 undefined（没有 disabled 键）"
    );
    assert!(change
        .legacy
        .as_ref()
        .is_some_and(|legacy| legacy.get("disabled").is_none()));
}

/// `scripts/cordis-entry-commit.spec.ts`「keeps adopted entries and does not report
/// file-driven removal or owner teardown」：被收养（挪进另一个组的 data）的条目保留，文件驱动的
/// 移除与 owner 拆除都不产报告。
#[test]
fn upstream_keeps_adopted_entries_and_does_not_report_file_driven_removal_or_owner_teardown() {
    let root = Context::root();
    let resolver = resolver();
    resolver.register("example", noop_factory("example"));
    let (tree, changes) = tree_with_commit(&root, &resolver);
    // 文件驱动（组 `update`）：不产报告
    block_on(tree.root().update(vec![
        opts(json!({"id": "g", "name": "cordis:group", "group": true, "config": []})),
        opts(json!({"id": "x", "name": "example"})),
    ]));
    settle_all(&tree);
    assert!(changes.borrow().is_empty(), "文件驱动的对账不产报告");

    // 收养：把 x 挪进 g 的 data（`EntryGroup::create` 对已登记的 entry 只重设 parent，不重挂
    // fiber）
    let target = tree.resolve_group(Some("g")).expect("subgroup");
    block_on(tree.update("x", opts(json!({})), Some(TargetGroup::Entry("g")), None))
        .expect("move into the group");
    let x = tree.resolve("x").expect("x");
    settle(&x);
    changes.borrow_mut().clear();
    // root 的 remove 对「已经不在本组」的条目是空操作：保留、fiber 还 Active、不报
    block_on(tree.root().remove("x"));
    assert_eq!(x.parent(), target, "x 留在 g 的组里");
    assert_eq!(
        x.fiber().expect("fiber").state(),
        FiberState::Active,
        "收养的条目照常跑"
    );
    assert!(changes.borrow().is_empty(), "root 的 remove 不产报告");

    // 文件驱动的移除（组 `update` 把行删掉）：先反注册再 dispose，不报、不写 disabled
    block_on(target.update(Vec::new()));
    assert!(tree.resolve("x").is_err(), "store 里 x 没了");
    assert!(!x.options().disabled(), "文件驱动的移除不写 disabled");
    assert!(changes.borrow().is_empty(), "文件驱动的移除不产报告");

    // owner 拆除（根 fiber 的 dispose = 把整棵树的 entry 一起带走）：不产报告
    block_on(root.fiber().dispose());
    assert!(changes.borrow().is_empty(), "owner 拆除不产报告");
}
