//! entry 树的 create / update / remove / 跨树移动 / 报告 / id / disabled / inject 合并
//! （S-LD-01–04、S-LD-07、S-LD-08；上游 cordis-entry-commit 与 cordis-include-journal 的跨树移动）。

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::path::Path;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::{
    Context, CordisError, Disposer, Fiber, FiberState, LocalBoxFuture, LogRecord, LogSink, Plugin,
    ServiceKey,
};
use cordis_loader::entry::{EntryOptions, Issue};
use cordis_loader::resolve::{plugin_factory, BuiltinKind, PluginFactory, StaticResolver};
use cordis_loader::tree::{
    EntryChange, EntryCommit, EntryGroup, EntryTree, TargetGroup, TreeDeps, TreeError,
};
use cordis_loader::yaml::PathSeg;
use serde_json::{json, Value};

fn opts(value: Value) -> EntryOptions {
    EntryOptions::from_json(&value)
}

fn block_on<F: Future>(future: F) -> F::Output {
    let waker = Waker::noop();
    let mut task = TaskContext::from_waker(waker);
    let mut future = pin!(future);
    for _ in 0..100_000 {
        if let Poll::Ready(value) = future.as_mut().poll(&mut task) {
            return value;
        }
    }
    panic!("future did not settle within 100000 polls");
}

fn settle(fiber: &Fiber) {
    block_on(fiber.await_settled()).expect("fiber should settle without an error");
}

struct CountedPlugin {
    name: &'static str,
    applied: Rc<Cell<usize>>,
}

impl Plugin for CountedPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        self.name
    }

    fn apply(
        self: Rc<Self>,
        _ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        self.applied.set(self.applied.get() + 1);
        Box::pin(async { Ok(()) })
    }
}

fn counted_factory(name: &'static str, applied: Rc<Cell<usize>>) -> Rc<dyn PluginFactory> {
    plugin_factory(move || CountedPlugin {
        name,
        applied: applied.clone(),
    })
}

fn example_resolver(applied: Rc<Cell<usize>>) -> Rc<StaticResolver> {
    let resolver = Rc::new(StaticResolver::new(|_dir: &Path| false));
    resolver.register("example", counted_factory("example", applied));
    resolver
}

fn tree_from(resolver: &Rc<StaticResolver>) -> EntryTree {
    EntryTree::new(
        Context::root(),
        TreeDeps::new(resolver.clone(), "/proj/cordis.yml"),
    )
    .expect("tree")
}

fn recording_tree(resolver: &Rc<StaticResolver>) -> (EntryTree, Rc<RefCell<Vec<EntryChange>>>) {
    let changes = Rc::new(RefCell::new(Vec::new()));
    let sink_changes = changes.clone();
    let sink: Rc<dyn EntryCommit> =
        Rc::new(move |change: &EntryChange| sink_changes.borrow_mut().push(change.clone()));
    let tree = EntryTree::with_commit(
        Context::root(),
        TreeDeps::new(resolver.clone(), "/proj/cordis.yml"),
        sink,
    )
    .expect("tree");
    (tree, changes)
}

/// 在父树的 entry 上下文上建一棵子树（Include 构造形状：回填 owner 的 subtree / 根组为 owner 的 subgroup）。
fn subtree_of(
    parent: &EntryTree,
    owner_id: &str,
    resolver: &Rc<StaticResolver>,
) -> (EntryTree, Rc<RefCell<Vec<EntryChange>>>) {
    let owner = parent.resolve(owner_id).expect("owner entry");
    let changes = Rc::new(RefCell::new(Vec::new()));
    let sink_changes = changes.clone();
    let sink: Rc<dyn EntryCommit> =
        Rc::new(move |change: &EntryChange| sink_changes.borrow_mut().push(change.clone()));
    let tree = EntryTree::with_commit(
        owner.ctx(),
        TreeDeps::new(resolver.clone(), "/proj/rows.yml"),
        sink,
    )
    .expect("subtree");
    (tree, changes)
}

fn key(name: &str) -> PathSeg {
    PathSeg::Key(Rc::from(name))
}

fn issue(message: &str, path: Vec<PathSeg>) -> Issue {
    Issue {
        message: message.to_owned(),
        path,
    }
}

#[test]
fn create_assigns_ids_reports_the_change_and_starts_the_fiber() {
    let applied = Rc::new(Cell::new(0));
    let resolver = example_resolver(applied.clone());
    let (tree, changes) = recording_tree(&resolver);

    let id = block_on(tree.create(
        opts(json!({"name": "example", "config": {"value": 1}})),
        None,
        None,
    ))
    .expect("create");
    assert_eq!(id.len(), 8, "generated id must be 8 hex digits: {id}");
    assert!(id.chars().all(|character| character.is_ascii_hexdigit()));

    let entry = tree.resolve(&id).expect("resolve created entry");
    {
        let changes = changes.borrow();
        assert_eq!(changes.len(), 1);
        let change = &changes[0];
        assert_eq!(change.id, id);
        assert_eq!(change.group, tree.root());
        assert_eq!(change.from, None);
        assert_eq!(change.legacy, None);
        assert_eq!(change.options, Some(entry.options()));
    }
    assert_eq!(tree.root().data(), vec![entry.options()]);

    let fiber = entry.fiber().expect("fiber spawned");
    settle(&fiber);
    assert_eq!(fiber.state(), FiberState::Active);
    assert_eq!(applied.get(), 1);
    assert_eq!(
        entry.options().config().map(|config| config.to_json()),
        Some(json!({"value": 1}))
    );
    assert_eq!(entry.options().id(), Some(id.as_str()));
}

#[test]
fn explicit_ids_with_the_separator_are_stored_but_not_nested_paths() {
    let applied = Rc::new(Cell::new(0));
    let resolver = example_resolver(applied.clone());
    let (tree, changes) = recording_tree(&resolver);

    let id = block_on(tree.create(opts(json!({"id": "a:b", "name": "example"})), None, None))
        .expect("create");
    assert_eq!(id, "a:b");

    // P11：含 ':' 的显式 id 能读入 / 存进 store，但 resolve 仍按 ':' 切分 → 寻址不到。
    let error = tree.resolve("a:b").unwrap_err();
    match &error {
        TreeError::NotFound { id } => assert_eq!(id, "a:b"),
        other => panic!("expected NotFound, got {other:?}"),
    }
    assert_eq!(error.to_string(), "cannot resolve entry a:b");

    let entry = tree.entries().into_iter().next().expect("entry");
    assert_eq!(entry.id(), "a:b");
    let fiber = entry.fiber().expect("fiber");
    settle(&fiber);
    assert_eq!(fiber.state(), FiberState::Active);

    let changes = changes.borrow();
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].id, "a:b");
    assert_eq!(changes[0].group, tree.root());
    assert_eq!(changes[0].options, Some(entry.options()));
}

#[test]
fn reports_update_move_and_remove_with_applied_options_and_legacy() {
    let applied = Rc::new(Cell::new(0));
    let resolver = example_resolver(applied.clone());
    let (tree, changes) = recording_tree(&resolver);

    let id = block_on(tree.create(
        opts(json!({"name": "example", "config": {"value": 1}})),
        None,
        None,
    ))
    .expect("create entry");
    let g_id = block_on(tree.create(
        opts(json!({"id": "g", "name": "example", "group": true, "config": []})),
        None,
        None,
    ))
    .expect("create group");
    assert_eq!(g_id, "g");
    let g_entry = tree.resolve("g").expect("group entry");
    let group = EntryGroup::new(g_entry.ctx(), &tree);
    assert_eq!(tree.resolve_group(Some("g")).expect("group"), group);
    assert_eq!(tree.resolve_group(None).expect("root"), tree.root());
    changes.borrow_mut().clear();

    // 同树移动 + 改配置：一条报告，带 from 与 legacy。
    block_on(tree.update(
        &id,
        opts(json!({"config": {"value": 2}})),
        Some(TargetGroup::Entry("g")),
        None,
    ))
    .expect("move into group");
    let entry = tree.resolve(&id).expect("moved entry");
    {
        let changes = changes.borrow();
        assert_eq!(changes.len(), 1);
        let change = &changes[0];
        assert_eq!(change.id, id);
        assert_eq!(change.group, group);
        assert_eq!(change.from, Some(tree.root()));
        assert_eq!(change.options, Some(entry.options()));
        assert_eq!(
            change.legacy.as_ref().and_then(|old| old.config()),
            Some(&cordis_loader::value::ConfigValue::from_json(
                &json!({"value": 1})
            ))
        );
        assert_eq!(
            change
                .options
                .as_ref()
                .and_then(|new| new.config())
                .map(|config| config.to_json()),
            Some(json!({"value": 2}))
        );
    }
    assert_eq!(entry.parent(), group);
    // 换父组走 ScopeCell 的父覆盖：entry 上下文的有效父就是新组的上下文。
    assert_eq!(
        entry.ctx().parent().map(|ctx| ctx.id()),
        Some(group.ctx().id())
    );
    assert_eq!(group.data(), vec![entry.options()]);
    assert_eq!(
        tree.root()
            .data()
            .iter()
            .map(|row| row.id().map(str::to_owned))
            .collect::<Vec<_>>(),
        vec![Some("g".to_owned())]
    );

    // 原地改选项：一条报告，没有 from；id / name 不参与局部更新。
    changes.borrow_mut().clear();
    block_on(tree.update(
        &id,
        opts(json!({"config": {"value": 3}, "id": "other", "name": "bad"})),
        None,
        None,
    ))
    .expect("update config");
    {
        let changes = changes.borrow();
        assert_eq!(changes.len(), 1);
        let change = &changes[0];
        assert_eq!(change.from, None);
        assert_eq!(change.group, group);
        assert_eq!(change.id, id);
        assert_eq!(
            change.options.as_ref().and_then(|new| new.id()),
            Some(id.as_str())
        );
        assert_eq!(
            change.options.as_ref().and_then(|new| new.name()),
            Some("example")
        );
        assert_eq!(
            change
                .options
                .as_ref()
                .and_then(|new| new.config())
                .map(|config| config.to_json()),
            Some(json!({"value": 3}))
        );
        assert_eq!(
            change
                .legacy
                .as_ref()
                .and_then(|old| old.config())
                .map(|config| config.to_json()),
            Some(json!({"value": 2}))
        );
    }
    let entry = tree.resolve(&id).expect("entry");
    assert_eq!(entry.parent(), group);
    assert_eq!(group.data(), vec![entry.options()]);

    // remove：一条报告（无 options、带 legacy），store 里不再有。
    changes.borrow_mut().clear();
    let legacy = entry.options();
    block_on(tree.remove(&id)).expect("remove");
    {
        let changes = changes.borrow();
        assert_eq!(changes.len(), 1);
        assert_eq!(
            changes[0],
            EntryChange {
                id: id.clone(),
                group: group.clone(),
                from: None,
                options: None,
                legacy: Some(legacy.clone()),
            }
        );
    }
    assert!(matches!(tree.resolve(&id), Err(TreeError::NotFound { .. })));
    assert!(group.data().is_empty());
    assert!(!legacy.disabled());
    assert_eq!(legacy.get("disabled"), None);
}

#[test]
fn invalid_options_are_rejected_before_any_tree_change() {
    let applied = Rc::new(Cell::new(0));
    let resolver = example_resolver(applied.clone());
    let (tree, changes) = recording_tree(&resolver);

    // 上游 cordis-loader-rc9: rejects invalid options before a tree changes。
    let error = block_on(tree.create(
        opts(json!({
            "name": "example",
            "disabled": "yes",
            "isolate": {"svc": 1}
        })),
        None,
        None,
    ))
    .unwrap_err();
    match &error {
        TreeError::InvalidOptions(validation) => assert_eq!(
            validation.issues,
            vec![
                issue("disabled must be a boolean", vec![key("disabled")]),
                issue(
                    "isolate.svc must be true or a string",
                    vec![key("isolate"), key("svc")]
                ),
            ]
        ),
        other => panic!("expected InvalidOptions, got {other:?}"),
    }
    assert_eq!(tree.root().data(), Vec::new());
    assert!(tree.entries().is_empty());
    assert!(changes.borrow().is_empty());

    let error = block_on(tree.create(opts(json!({"name": "example", "group": true})), None, None))
        .unwrap_err();
    assert!(error.to_string().contains("config is required"));
    assert_eq!(tree.root().data(), Vec::new());
    assert!(tree.entries().is_empty());
    assert!(changes.borrow().is_empty());

    // update 同样先校验：非法补丁不改选项、不动组列表、不上报。
    let id = block_on(tree.create(
        opts(json!({"id": "x", "name": "example", "config": {"value": 1}})),
        None,
        None,
    ))
    .expect("create valid entry");
    settle(&tree.resolve(&id).expect("entry").fiber().expect("fiber"));
    changes.borrow_mut().clear();
    let before = tree.resolve(&id).expect("entry").options();
    let error = block_on(tree.update(
        &id,
        opts(json!({"disabled": "yes"})),
        Some(TargetGroup::Root),
        None,
    ))
    .unwrap_err();
    assert!(error.to_string().contains("disabled must be a boolean"));
    assert_eq!(tree.resolve(&id).expect("entry").options(), before);
    assert_eq!(tree.root().data(), vec![before]);
    assert!(changes.borrow().is_empty());
}

#[test]
fn resolve_group_reports_missing_and_non_group_entries() {
    let applied = Rc::new(Cell::new(0));
    let resolver = example_resolver(applied.clone());
    let tree = tree_from(&resolver);
    block_on(tree.create(opts(json!({"id": "x", "name": "example"})), None, None)).expect("create");
    assert_eq!(tree.resolve_group(None).expect("root"), tree.root());

    let error = tree.resolve_group(Some("x")).unwrap_err();
    match &error {
        TreeError::NotAGroup { id } => assert_eq!(id, "x"),
        other => panic!("expected NotAGroup, got {other:?}"),
    }
    assert_eq!(error.to_string(), "entry x is not a group");

    let error = tree.resolve_group(Some("nope")).unwrap_err();
    match &error {
        TreeError::NotFound { id } => assert_eq!(id, "nope"),
        other => panic!("expected NotFound, got {other:?}"),
    }
    assert_eq!(error.to_string(), "cannot resolve entry nope");
}

#[test]
fn cross_tree_move_reports_twice_and_transfers_store_and_parent() {
    let applied = Rc::new(Cell::new(0));
    let resolver = example_resolver(applied.clone());
    let (tree, tree_changes) = recording_tree(&resolver);
    block_on(tree.create(opts(json!({"id": "inner", "name": "example"})), None, None))
        .expect("include entry");
    let inner = tree.resolve("inner").expect("include entry");
    let (subtree, subtree_changes) = subtree_of(&tree, "inner", &resolver);
    assert_eq!(inner.subtree(), Some(subtree.clone()));

    let g_id = block_on(subtree.create(
        opts(json!({"id": "g", "name": "example", "group": true, "config": []})),
        None,
        None,
    ))
    .expect("group in subtree");
    assert_eq!(g_id, "inner:g");
    let g_entry = subtree.resolve("g").expect("group entry");
    let target_group = EntryGroup::new(g_entry.ctx(), &subtree);
    assert_eq!(
        subtree.resolve_group(Some("g")).expect("group"),
        target_group
    );
    assert_eq!(
        tree.resolve_group(Some("inner:g")).expect("nested group"),
        target_group
    );

    block_on(tree.create(
        opts(json!({"id": "x", "name": "example", "config": {"value": 1}})),
        None,
        None,
    ))
    .expect("entry to move");
    let entry = tree.resolve("x").expect("entry");
    tree_changes.borrow_mut().clear();
    subtree_changes.borrow_mut().clear();

    // 跨树移动（根树 → 子树的 group）：源树一条 remove（无 options）+ 目标树一条 create（无 legacy）。
    block_on(tree.update(
        "x",
        opts(json!({"config": {"value": 2}})),
        Some(TargetGroup::Entry("inner:g")),
        None,
    ))
    .expect("cross-tree move");

    {
        let changes = tree_changes.borrow();
        assert_eq!(changes.len(), 1);
        let change = &changes[0];
        assert_eq!(change.id, "x");
        assert_eq!(change.group, tree.root());
        assert_eq!(change.from, None);
        assert_eq!(change.options, None);
        assert_eq!(
            change
                .legacy
                .as_ref()
                .and_then(|old| old.config())
                .map(|config| config.to_json()),
            Some(json!({"value": 1}))
        );
    }
    {
        let changes = subtree_changes.borrow();
        assert_eq!(changes.len(), 1);
        let change = &changes[0];
        assert_eq!(change.id, "x");
        assert_eq!(change.group, target_group);
        assert_eq!(change.from, None);
        assert_eq!(change.legacy, None);
        assert_eq!(
            change
                .options
                .as_ref()
                .and_then(|new| new.config())
                .map(|config| config.to_json()),
            Some(json!({"value": 2}))
        );
        assert_eq!(change.options.as_ref().and_then(|new| new.id()), Some("x"));
    }

    assert!(matches!(tree.resolve("x"), Err(TreeError::NotFound { .. })));
    let moved = subtree.resolve("x").expect("moved entry");
    assert!(Rc::ptr_eq(&entry, &moved));
    assert!(Rc::ptr_eq(
        &tree
            .resolve("inner:x")
            .expect("nested path from parent tree"),
        &entry
    ));
    assert_eq!(entry.parent(), target_group);
    assert_eq!(
        entry.ctx().parent().map(|ctx| ctx.id()),
        Some(target_group.ctx().id())
    );
    // base 沿父链换成子树的那份（entry 上下文不自己存 base，跟组走）。
    assert_eq!(
        cordis_loader::entry::base_url_of(&entry.ctx()).map(|base| base.as_path().to_path_buf()),
        Some(std::path::PathBuf::from("/proj/rows.yml"))
    );
    assert_eq!(target_group.data(), vec![entry.options()]);
    assert_eq!(
        tree.root()
            .data()
            .iter()
            .map(|row| row.id().map(str::to_owned))
            .collect::<Vec<_>>(),
        vec![Some("inner".to_owned())]
    );
    assert_eq!(
        entry.options().config().map(|config| config.to_json()),
        Some(json!({"value": 2}))
    );
    assert_eq!(entry.id(), "inner:x");
    let fiber = entry.fiber().expect("fiber stays attached");
    settle(&fiber);
    assert_eq!(fiber.state(), FiberState::Active);
    assert_eq!(applied.get(), 1);

    // entries() 递归含子树：inner、子树里的 g / x（完整 id 带 inner: 前缀）。
    let ids: Vec<String> = tree.entries().into_iter().map(|found| found.id()).collect();
    assert!(ids.contains(&"inner".to_owned()));
    assert!(ids.contains(&"inner:g".to_owned()));
    assert!(ids.contains(&"inner:x".to_owned()));
}

#[test]
fn moving_a_group_transfers_its_members_and_subgroup_tree() {
    let applied = Rc::new(Cell::new(0));
    let resolver = example_resolver(applied.clone());
    let (tree, tree_changes) = recording_tree(&resolver);
    block_on(tree.create(opts(json!({"id": "inner", "name": "example"})), None, None))
        .expect("include entry");
    let (subtree, subtree_changes) = subtree_of(&tree, "inner", &resolver);

    block_on(tree.create(
        opts(json!({"id": "outer", "name": "example", "group": true, "config": []})),
        None,
        None,
    ))
    .expect("outer group");
    let outer = tree.resolve("outer").expect("outer entry");
    let outer_group = EntryGroup::new(outer.ctx(), &tree);
    let member_id = block_on(tree.create(
        opts(json!({"id": "m", "name": "example", "config": {"value": 1}})),
        Some("outer"),
        None,
    ))
    .expect("member");
    assert_eq!(member_id, "m");
    let member = tree.resolve("m").expect("member entry");
    assert_eq!(member.parent(), outer_group);
    assert_eq!(outer_group.data(), vec![member.options()]);
    assert_eq!(outer.subgroup(), Some(outer_group.clone()));

    tree_changes.borrow_mut().clear();
    subtree_changes.borrow_mut().clear();
    // 把组移到子树根组（target "inner" 解析到 inner 的 subgroup = 子树根组）。
    block_on(tree.update(
        "outer",
        opts(json!({})),
        Some(TargetGroup::Entry("inner")),
        None,
    ))
    .expect("move group");

    // 只有被移动的组本身上报：成员跟着走但不单独报告。
    {
        let changes = subtree_changes.borrow();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].id, "outer");
        assert_eq!(changes[0].group, subtree.root());
        assert_eq!(changes[0].legacy, None);
        assert_eq!(
            changes[0].options.as_ref().map(|new| new.group()),
            Some(true)
        );
    }
    {
        let changes = tree_changes.borrow();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].id, "outer");
        assert_eq!(changes[0].group, tree.root());
        assert_eq!(changes[0].options, None);
        assert_eq!(
            changes[0].legacy.as_ref().map(|old| old.group()),
            Some(true)
        );
    }

    assert!(Rc::ptr_eq(
        &subtree.resolve("outer").expect("outer"),
        &outer
    ));
    assert!(Rc::ptr_eq(&subtree.resolve("m").expect("member"), &member));
    assert!(tree.resolve("outer").is_err());
    assert!(tree.resolve("m").is_err());
    // 成员的 store 登记与 subgroup.tree 一起转移。
    assert_eq!(outer_group.tree(), Some(subtree.clone()));
    assert_eq!(outer.subgroup(), Some(outer_group.clone()));
    assert_eq!(member.parent(), outer_group);
    assert_eq!(outer.id(), "inner:outer");
    assert_eq!(member.id(), "inner:m");
    assert_eq!(subtree.root().data(), vec![outer.options()]);
    assert_eq!(outer_group.data(), vec![member.options()]);

    let ids: Vec<String> = tree.entries().into_iter().map(|found| found.id()).collect();
    assert!(ids.contains(&"inner:outer".to_owned()));
    assert!(ids.contains(&"inner:m".to_owned()));

    // 成员 fiber 没被移动重挂（这里不做配置重挂）：仍绑在原来的 entry 上。
    assert!(outer.fiber().is_some());
    assert!(member.fiber().is_some());
}

#[test]
fn cross_tree_move_onto_an_occupied_id_leaves_both_trees_unchanged() {
    let applied = Rc::new(Cell::new(0));
    let resolver = example_resolver(applied.clone());
    let (tree, tree_changes) = recording_tree(&resolver);
    block_on(tree.create(opts(json!({"id": "inner", "name": "example"})), None, None))
        .expect("include entry");
    let (subtree, subtree_changes) = subtree_of(&tree, "inner", &resolver);

    block_on(tree.create(
        opts(json!({"id": "x", "name": "example", "config": {"value": 2}})),
        None,
        None,
    ))
    .expect("source x");
    block_on(subtree.create(
        opts(json!({"id": "x", "name": "example", "config": {"value": 1}})),
        None,
        None,
    ))
    .expect("target x");
    let source_entry = tree.resolve("x").expect("source entry");
    let target_entry = subtree.resolve("x").expect("target entry");
    let source_data = tree.root().data();
    let target_data = subtree.root().data();
    tree_changes.borrow_mut().clear();
    subtree_changes.borrow_mut().clear();

    let error = block_on(tree.update(
        "x",
        opts(json!({})),
        Some(TargetGroup::Entry("inner")),
        None,
    ))
    .unwrap_err();
    match &error {
        TreeError::AlreadyExists { id } => assert_eq!(id, "x"),
        other => panic!("expected AlreadyExists, got {other:?}"),
    }
    assert_eq!(
        error.to_string(),
        "entry x already exists in the target tree"
    );

    // 两棵树都不变：store / 组列表 / 报告 / parent 都没动。
    assert!(Rc::ptr_eq(
        &tree.resolve("x").expect("source"),
        &source_entry
    ));
    assert!(Rc::ptr_eq(
        &subtree.resolve("x").expect("target"),
        &target_entry
    ));
    assert_eq!(tree.root().data(), source_data);
    assert_eq!(subtree.root().data(), target_data);
    assert!(tree_changes.borrow().is_empty());
    assert!(subtree_changes.borrow().is_empty());
    assert_eq!(source_entry.parent(), tree.root());
    assert_eq!(target_entry.parent(), subtree.root());
    assert_eq!(
        source_entry
            .options()
            .config()
            .map(|config| config.to_json()),
        Some(json!({"value": 2}))
    );
    assert_eq!(
        target_entry
            .options()
            .config()
            .map(|config| config.to_json()),
        Some(json!({"value": 1}))
    );

    // 两边的 fiber 都还在且没被重挂。
    let inner_fiber = tree
        .resolve("inner")
        .expect("inner")
        .fiber()
        .expect("inner fiber");
    let source_fiber = source_entry.fiber().expect("source fiber");
    let target_fiber = target_entry.fiber().expect("target fiber");
    settle(&inner_fiber);
    settle(&source_fiber);
    settle(&target_fiber);
    assert_eq!(inner_fiber.state(), FiberState::Active);
    assert_eq!(source_fiber.state(), FiberState::Active);
    assert_eq!(target_fiber.state(), FiberState::Active);
    assert_eq!(applied.get(), 3);
}

#[test]
fn disabled_propagates_up_the_chain_and_groups_stay_enabled() {
    let applied = Rc::new(Cell::new(0));
    let resolver = example_resolver(applied.clone());
    let tree = tree_from(&resolver);

    block_on(tree.create(
        opts(json!({
            "id": "g1",
            "name": "example",
            "group": true,
            "config": [],
            "disabled": true
        })),
        None,
        None,
    ))
    .expect("disabled group");
    let g1 = tree.resolve("g1").expect("g1 entry");
    // group 自身恒不 disabled（它自己的 fiber 照常启动）。
    assert!(!g1.disabled());
    let g1_fiber = g1.fiber().expect("group fiber starts");
    settle(&g1_fiber);
    assert_eq!(g1_fiber.state(), FiberState::Active);
    let group1 = EntryGroup::new(g1.ctx(), &tree);

    block_on(tree.create(
        opts(json!({"id": "c1", "name": "example"})),
        Some("g1"),
        None,
    ))
    .expect("child under disabled group");
    let child = tree.resolve("c1").expect("child");
    assert!(child.disabled());
    assert!(child.fiber().is_none(), "child must not start");

    // 嵌套组：g2 自己没 disabled → 它自己不 disabled、自己的 fiber 启动；它的子项沿父链被 g1 禁用。
    block_on(tree.create(
        opts(json!({"id": "g2", "name": "example", "group": true, "config": []})),
        Some("g1"),
        None,
    ))
    .expect("nested group");
    let g2 = tree.resolve("g2").expect("g2 entry");
    assert!(!g2.disabled());
    let g2_fiber = g2.fiber().expect("nested group fiber starts");
    settle(&g2_fiber);
    assert_eq!(g2_fiber.state(), FiberState::Active);
    let group2 = EntryGroup::new(g2.ctx(), &tree);
    block_on(tree.create(
        opts(json!({"id": "c2", "name": "example"})),
        Some("g2"),
        None,
    ))
    .expect("grandchild");
    let grandchild = tree.resolve("c2").expect("grandchild");
    assert!(grandchild.disabled());
    assert!(grandchild.fiber().is_none());

    assert!(group1.data().iter().any(|row| row.id() == Some("g2")));
    assert_eq!(group2.data(), vec![grandchild.options()]);
    // 只有两个 group 的 fiber 真的跑过 apply；两个被父链禁用的子项没有。
    assert_eq!(applied.get(), 2);

    // 非 group 的顶层 disabled 条目：自身 disabled 且不启动。
    block_on(tree.create(
        opts(json!({"id": "d", "name": "example", "disabled": true})),
        None,
        None,
    ))
    .expect("disabled plain entry");
    let disabled = tree.resolve("d").expect("disabled entry");
    assert!(disabled.disabled());
    assert!(disabled.fiber().is_none());
    assert_eq!(applied.get(), 2);
}

#[test]
fn disabling_disposes_the_fiber_and_reenabling_starts_a_new_one() {
    let applied = Rc::new(Cell::new(0));
    let resolver = example_resolver(applied.clone());
    let (tree, changes) = recording_tree(&resolver);

    block_on(tree.create(
        opts(json!({"id": "x", "name": "example", "config": {}})),
        None,
        None,
    ))
    .expect("create");
    let entry = tree.resolve("x").expect("entry");
    let first = entry.fiber().expect("fiber");
    settle(&first);
    assert_eq!(first.state(), FiberState::Active);
    assert_eq!(applied.get(), 1);

    changes.borrow_mut().clear();
    block_on(tree.update("x", opts(json!({"disabled": true})), None, None)).expect("disable");
    assert!(entry.disabled());
    assert_eq!(first.state(), FiberState::Disposed);
    assert!(tree.resolve("x").is_ok(), "disabled entry stays registered");
    {
        let changes = changes.borrow();
        assert_eq!(changes.len(), 1);
        assert_eq!(
            changes[0].options.as_ref().map(|new| new.disabled()),
            Some(true)
        );
        assert_eq!(
            changes[0].legacy.as_ref().map(|old| old.disabled()),
            Some(false)
        );
        assert_eq!(changes[0].from, None);
    }
    assert!(tree.root().data()[0].disabled());

    changes.borrow_mut().clear();
    block_on(tree.update("x", opts(json!({"disabled": false})), None, None)).expect("re-enable");
    assert!(!entry.disabled());
    let second = entry.fiber().expect("new fiber");
    assert!(second.uid().is_some(), "re-enabled entry gets a live fiber");
    settle(&second);
    assert_eq!(second.state(), FiberState::Active);
    assert_eq!(applied.get(), 2);
    {
        let changes = changes.borrow();
        assert_eq!(changes.len(), 1);
        assert_eq!(
            changes[0].options.as_ref().map(|new| new.disabled()),
            Some(false)
        );
        assert_eq!(
            changes[0].legacy.as_ref().map(|old| old.disabled()),
            Some(true)
        );
    }
}

#[test]
fn entry_inject_is_merged_into_the_fiber_dependency_table() {
    let applied = Rc::new(Cell::new(0));
    let resolver = example_resolver(applied.clone());
    let tree = tree_from(&resolver);

    // 数组形态：服务名进依赖表；缺服务时 fiber 停在未激活态。
    block_on(tree.create(
        opts(json!({
            "id": "x",
            "name": "example",
            "inject": ["needed"],
            "config": {}
        })),
        None,
        None,
    ))
    .expect("create");
    let entry = tree.resolve("x").expect("entry");
    let fiber = entry.fiber().expect("fiber");
    assert!(fiber.inject().contains("needed"));
    assert_ne!(fiber.state(), FiberState::Active);
    let _service = tree
        .ctx()
        .provide(ServiceKey::<u32>::new("needed"), Rc::new(7u32))
        .expect("provide needed");
    settle(&fiber);
    assert_eq!(fiber.state(), FiberState::Active);
    assert_eq!(applied.get(), 1);

    // 对象形态：只合并服务名（{ await: true } 的等待语义归后续 Loader 的实现）。
    block_on(tree.create(
        opts(json!({
            "id": "y",
            "name": "example",
            "inject": {"needed": {"await": true}},
            "config": {}
        })),
        None,
        None,
    ))
    .expect("create object inject");
    let fiber = tree.resolve("y").expect("entry").fiber().expect("fiber");
    assert!(fiber.inject().contains("needed"));
    settle(&fiber);
    assert_eq!(fiber.state(), FiberState::Active);

    // 对象形态里没提供的服务名同样进依赖表并让 fiber 保持未激活。
    block_on(tree.create(
        opts(json!({
            "id": "z",
            "name": "example",
            "inject": {"loader": {"await": true}},
            "config": {}
        })),
        None,
        None,
    ))
    .expect("create pending inject");
    let fiber = tree.resolve("z").expect("entry").fiber().expect("fiber");
    assert!(fiber.inject().contains("loader"));
    assert_ne!(fiber.state(), FiberState::Active);
}

struct ProbePlugin {
    tree: EntryTree,
    target: String,
    seen: Rc<RefCell<Vec<bool>>>,
}

impl Plugin for ProbePlugin {
    type Config = Value;

    fn name(&self) -> &str {
        "probe"
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        let tree = self.tree.clone();
        let target = self.target.clone();
        let seen = self.seen.clone();
        Box::pin(async move {
            let _ = ctx.effect("probe", move |_| {
                let tree = tree.clone();
                let target = target.clone();
                let seen = seen.clone();
                Ok(Disposer::from_fn(move || {
                    // 清理时看 store：先反注册再 dispose ⇒ 这时 id 已经不在 store 里。
                    seen.borrow_mut().push(tree.resolve(&target).is_ok());
                }))
            });
            Ok(())
        })
    }
}

#[test]
fn remove_unregisters_from_the_store_before_disposing_the_fiber() {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let resolver = Rc::new(StaticResolver::new(|_dir: &Path| false));
    let (tree, changes) = recording_tree(&resolver);
    let probe_tree = tree.clone();
    let probe_seen = seen.clone();
    resolver.register(
        "probe",
        plugin_factory(move || ProbePlugin {
            tree: probe_tree.clone(),
            target: "x".to_owned(),
            seen: probe_seen.clone(),
        }),
    );
    block_on(tree.create(opts(json!({"id": "x", "name": "probe"})), None, None))
        .expect("create probe");
    let entry = tree.resolve("x").expect("entry");
    let fiber = entry.fiber().expect("fiber");
    settle(&fiber);
    assert_eq!(fiber.state(), FiberState::Active);
    assert!(seen.borrow().is_empty(), "cleanup must not have run yet");
    changes.borrow_mut().clear();

    block_on(tree.remove("x")).expect("remove");
    // dispose 时 entry 已不在 store（反过来会是 true）。
    assert_eq!(&*seen.borrow(), &[false]);
    assert_eq!(fiber.state(), FiberState::Disposed);
    assert!(tree.resolve("x").is_err());
    assert_eq!(changes.borrow().len(), 1);
}

struct RecordingSink {
    messages: Rc<RefCell<Vec<String>>>,
}

impl LogSink for RecordingSink {
    fn log(&self, record: &LogRecord) {
        self.messages
            .borrow_mut()
            .push(format!("{}: {}", record.name, record.message));
    }
}

#[test]
fn group_update_reconciles_by_id_and_logs_invalid_rows_without_reports() {
    let applied = Rc::new(Cell::new(0));
    let resolver = example_resolver(applied.clone());
    let (tree, changes) = recording_tree(&resolver);
    let logs = Rc::new(RefCell::new(Vec::new()));
    tree.ctx().install_log_sink(Rc::new(RecordingSink {
        messages: logs.clone(),
    }));

    let root = tree.root();
    block_on(root.update(vec![
        opts(json!({"id": "a", "name": "example", "config": {"value": 1}})),
        opts(json!({"id": "b", "name": "example", "config": {"value": 1}})),
    ]));
    assert_eq!(root.data().len(), 2);
    assert!(tree.resolve("a").is_ok());
    assert!(tree.resolve("b").is_ok());
    // 文件驱动的组内对账不产报告（L2 边界）。
    assert!(changes.borrow().is_empty());

    block_on(root.update(vec![
        opts(json!({"id": "b", "name": "example", "config": {"value": 2}})),
        opts(json!({"id": "bad", "name": "example", "disabled": "yes"})),
        opts(json!({"id": "c", "name": "example"})),
    ]));
    assert!(tree.resolve("a").is_err(), "removed row is gone");
    assert!(
        tree.resolve("bad").is_err(),
        "invalid row is not registered"
    );
    assert!(tree.resolve("b").is_ok());
    assert!(tree.resolve("c").is_ok());
    assert_eq!(
        tree.resolve("b")
            .expect("b")
            .options()
            .config()
            .map(|config| config.to_json()),
        Some(json!({"value": 2}))
    );
    // 组列表是文件数据本身（坏行保留），store 里没有坏行的 entry。
    assert_eq!(root.data().len(), 3);
    assert!(root.data().iter().any(|row| row.id() == Some("bad")));
    // 失败只记 error 日志、同级继续；仍然不产报告。
    assert!(changes.borrow().is_empty());
    assert!(logs
        .borrow()
        .iter()
        .any(|message| message.contains("disabled must be a boolean")));
}

#[test]
fn group_stop_removes_every_child_and_keeps_the_data_rows() {
    let applied = Rc::new(Cell::new(0));
    let resolver = example_resolver(applied.clone());
    let tree = tree_from(&resolver);
    block_on(tree.create(
        opts(json!({"id": "g", "name": "example", "group": true, "config": []})),
        None,
        None,
    ))
    .expect("group");
    let group_entry = tree.resolve("g").expect("g");
    let group = EntryGroup::new(group_entry.ctx(), &tree);
    block_on(tree.create(opts(json!({"id": "a", "name": "example"})), Some("g"), None)).expect("a");
    block_on(tree.create(opts(json!({"id": "b", "name": "example"})), Some("g"), None)).expect("b");
    let entry_a = tree.resolve("a").expect("a");
    let fiber_a = entry_a.fiber().expect("fiber a");
    settle(&fiber_a);
    assert_eq!(fiber_a.state(), FiberState::Active);

    block_on(group.stop());
    assert!(tree.resolve("a").is_err());
    assert!(tree.resolve("b").is_err());
    assert_eq!(fiber_a.state(), FiberState::Disposed);
    // stop 不摘 data 行（对齐 dsh 的 isDispose 语义）。
    assert_eq!(group.data().len(), 2);
    // 组本身还在 store 里。
    assert!(tree.resolve("g").is_ok());
}

#[test]
fn builtin_names_use_registered_carriers_and_report_missing_ones() {
    let applied = Rc::new(Cell::new(0));
    let resolver = Rc::new(StaticResolver::new(|_dir: &Path| false));
    let tree = tree_from(&resolver);

    // cordis:group 走 Builtins::preinstalled() 的内置名，树构造时默认登记了真实载体（GroupCarrier）。
    let id = block_on(tree.create(
        opts(json!({"id": "g", "name": "cordis:group", "group": true, "config": []})),
        None,
        None,
    ))
    .expect("builtin entry");
    let entry = tree.resolve(&id).expect("entry");
    let fiber = entry.fiber().expect("carrier fiber");
    settle(&fiber);
    assert_eq!(fiber.state(), FiberState::Active);
    assert_eq!(fiber.name(), "cordis:group");

    // 工厂注册接缝：register_builtin 换掉默认载体，返回被替换掉的那个工厂。
    let previous = tree.register_builtin(
        BuiltinKind::Group,
        counted_factory("carrier", applied.clone()),
    );
    assert!(previous.is_some(), "树默认登记了 cordis:group 的载体");
    let id = block_on(tree.create(
        opts(json!({"id": "h", "name": "cordis:group", "group": true, "config": []})),
        None,
        None,
    ))
    .expect("overridden carrier entry");
    let entry = tree.resolve(&id).expect("entry");
    let fiber = entry.fiber().expect("carrier fiber");
    settle(&fiber);
    assert_eq!(fiber.state(), FiberState::Active);
    assert_eq!(fiber.name(), "carrier");
    assert_eq!(applied.get(), 1);

    // cordis:include 在内置表里但没登记载体：导入失败记错、不建 fiber，create 本身仍成功。
    let id = block_on(tree.create(
        opts(json!({"id": "inc", "name": "cordis:include"})),
        None,
        None,
    ))
    .expect("entry with missing carrier");
    let entry = tree.resolve(&id).expect("entry");
    assert!(entry.fiber().is_none());
    assert!(entry
        .error()
        .expect("import error recorded")
        .contains("no plugin carrier"));

    // 不存在的 name：ModuleNotFound 记在 entry 上，其余 entry 继续。
    let id = block_on(tree.create(opts(json!({"id": "missing", "name": "nope"})), None, None))
        .expect("entry with missing module");
    let entry = tree.resolve(&id).expect("entry");
    assert!(entry.fiber().is_none());
    assert!(entry
        .error()
        .expect("import error recorded")
        .contains("module not found"));
}
