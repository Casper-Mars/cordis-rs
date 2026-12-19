//! `cordis:group` 载体与 group 子树（L5、S-LD-07；设计 §8.4 / D-M2-26）：载体从 `Builtins::preinstalled`
//! 的 `cordis:group` 解析、组 entry 的 `config` 是子 entry 列表、`Entry::update` 上按新配置重排
//! children、父组停用时子项一起停、组自身恒 enabled、移除组时子树一起收。

use std::cell::Cell;
use std::future::Future;
use std::path::Path;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::{
    Context, CordisError, Fiber, FiberState, LocalBoxFuture, LogRecord, LogSink, Plugin,
};
use cordis_loader::entry::{Entry, EntryOptions};
use cordis_loader::resolve::{plugin_factory, PluginFactory, StaticResolver};
use cordis_loader::tree::{EntryTree, TreeDeps, TreeError};
use cordis_loader::value::ConfigValue;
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

fn settle_entry(entry: &Rc<Entry>) {
    if let Some(fiber) = entry.fiber() {
        settle(&fiber);
    }
}

struct CountedPlugin {
    applied: Rc<Cell<usize>>,
}

impl Plugin for CountedPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        "example"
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

fn example_resolver(applied: Rc<Cell<usize>>) -> Rc<StaticResolver> {
    let resolver = Rc::new(StaticResolver::new(|_dir: &Path| false));
    let factory: Rc<dyn PluginFactory> = plugin_factory(move || CountedPlugin {
        applied: applied.clone(),
    });
    resolver.register("example", factory);
    resolver
}

fn tree_from(resolver: &Rc<StaticResolver>) -> EntryTree {
    EntryTree::new(
        Context::root(),
        TreeDeps::new(resolver.clone(), "/proj/cordis.yml"),
    )
    .expect("tree")
}

fn group_options(config: Value) -> EntryOptions {
    opts(json!({"id": "g", "name": "cordis:group", "group": true, "config": config}))
}

/// `config` 数组里的子行 id（不是数组给空）。
fn child_ids(options: &EntryOptions) -> Vec<String> {
    match options.config() {
        Some(ConfigValue::Array(items)) => items
            .iter()
            .map(|item| EntryOptions::from_value(item.clone()))
            .filter_map(|row| row.id().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    }
}

/// 某条组行（按 `outer_id` 找）的 `config` 里那些子行的 id。
fn nested_child_ids(options: &EntryOptions, outer_id: &str) -> Vec<String> {
    let Some(ConfigValue::Array(rows)) = options.config() else {
        return Vec::new();
    };
    rows.iter()
        .map(|item| EntryOptions::from_value(item.clone()))
        .filter(|row| row.id() == Some(outer_id))
        .flat_map(|row| child_ids(&row))
        .collect()
}

/// L5 / S-LD-07：`cordis:group` 从内置名表解析到默认登记的载体；组 entry 的 `config` 是子 entry
/// 列表，载体在 `apply` 里按 config 建子项（顺序保持、各自起 fiber）。
#[test]
fn group_carrier_is_the_default_cordis_group_builtin_and_creates_children() {
    let applied = Rc::new(Cell::new(0));
    let resolver = example_resolver(applied.clone());
    let tree = tree_from(&resolver);

    let id = block_on(tree.create(
        group_options(json!([
            {"id": "a", "name": "example", "config": {"value": 1}},
            {"id": "b", "name": "example"}
        ])),
        None,
        None,
    ))
    .expect("group");
    let group = tree.resolve(&id).expect("group entry");
    let fiber = group.fiber().expect("group carrier fiber");
    settle(&fiber);
    assert_eq!(fiber.state(), FiberState::Active);
    assert_eq!(
        fiber.name(),
        "cordis:group",
        "载体走 Builtins::preinstalled 的内置名"
    );

    let subgroup = group.subgroup().expect("载体回填了组 entry 的 subgroup");
    let ids: Vec<String> = subgroup
        .data()
        .iter()
        .map(|row| row.id().expect("id 已分配").to_owned())
        .collect();
    assert_eq!(
        ids,
        vec!["a".to_owned(), "b".to_owned()],
        "子项顺序跟 config 一致"
    );

    let a = tree.resolve("a").expect("a");
    let b = tree.resolve("b").expect("b");
    assert_eq!(a.parent(), subgroup);
    assert_eq!(b.parent(), subgroup);
    assert_eq!(
        a.options().config().map(ConfigValue::to_json),
        Some(json!({"value": 1}))
    );
    let fa = a.fiber().expect("a fiber");
    let fb = b.fiber().expect("b fiber");
    settle(&fa);
    settle(&fb);
    assert_eq!(fa.state(), FiberState::Active);
    assert_eq!(fb.state(), FiberState::Active);
    assert_eq!(applied.get(), 2, "两个子项各 apply 一次");
    assert_eq!(
        tree.resolve_group(Some("g")).expect("resolve group"),
        subgroup
    );
}

/// L5：组 entry 的选项变了（`Entry::update`，dsh 的 `internal/update` 等价物）就按新配置重排
/// children —— 按 id 增 / 改 / 删，组的 fiber 不重启；组 entry 的 `options.config` 与组行保持镜像。
#[test]
fn group_update_reconciles_children_by_id_through_the_carrier() {
    let applied = Rc::new(Cell::new(0));
    let resolver = example_resolver(applied.clone());
    let tree = tree_from(&resolver);
    let id = block_on(tree.create(
        group_options(json!([
            {"id": "a", "name": "example", "config": {"value": 1}},
            {"id": "b", "name": "example"}
        ])),
        None,
        None,
    ))
    .expect("group");
    let group = tree.resolve(&id).expect("group entry");
    let group_fiber = group.fiber().expect("group carrier fiber");
    settle(&group_fiber);
    let group_uid = group_fiber.uid();
    let a_fiber = tree.resolve("a").expect("a").fiber().expect("a fiber");
    settle(&a_fiber);
    let b_fiber = tree.resolve("b").expect("b").fiber().expect("b fiber");
    settle(&b_fiber);

    block_on(tree.update(
        "g",
        opts(json!({"config": [
            {"id": "b", "name": "example", "config": {"value": 2}},
            {"id": "c", "name": "example"}
        ]})),
        None,
        None,
    ))
    .expect("update group config");

    assert!(tree.resolve("a").is_err(), "a 从子项里删掉");
    assert_eq!(a_fiber.state(), FiberState::Disposed);
    let b = tree.resolve("b").expect("b");
    assert_eq!(
        b.options().config().map(ConfigValue::to_json),
        Some(json!({"value": 2})),
        "b 原地改配置（本卡不重挂 fiber）"
    );
    assert_eq!(
        b.fiber().expect("b fiber").uid(),
        b_fiber.uid(),
        "b 的 fiber 没重挂"
    );
    let c = tree.resolve("c").expect("c");
    let c_fiber = c.fiber().expect("c fiber");
    settle(&c_fiber);
    assert_eq!(c_fiber.state(), FiberState::Active);
    assert_eq!(
        group.fiber().expect("group fiber").uid(),
        group_uid,
        "组的 fiber 不重启"
    );

    // 组行顺序 = 新配置顺序；组 entry 的 options.config 镜像同一份行。
    let subgroup = group.subgroup().expect("subgroup");
    let ids: Vec<String> = subgroup
        .data()
        .iter()
        .map(|row| row.id().expect("id").to_owned())
        .collect();
    assert_eq!(ids, vec!["b".to_owned(), "c".to_owned()]);
    assert_eq!(
        group.options().config().map(ConfigValue::to_json),
        Some(json!([
            {"id": "b", "name": "example", "config": {"value": 2}},
            {"id": "c", "name": "example"}
        ])),
        "组行与组 entry 的 options.config 是同一份内容（dsh 里是同一个数组对象）"
    );
}

/// L5 / S-LD-07：父组停用时子项一起停（组自己恒 enabled、它的 fiber 不 dispose）；重新启用时
/// 子项各自重新起 fiber。
#[test]
fn disabling_a_group_stops_its_children_and_reenabling_starts_them() {
    let applied = Rc::new(Cell::new(0));
    let resolver = example_resolver(applied.clone());
    let tree = tree_from(&resolver);
    let id = block_on(tree.create(
        group_options(json!([
            {"id": "a", "name": "example"},
            {"id": "b", "name": "example"}
        ])),
        None,
        None,
    ))
    .expect("group");
    let group = tree.resolve(&id).expect("group entry");
    let group_fiber = group.fiber().expect("group carrier fiber");
    settle(&group_fiber);
    let group_uid = group_fiber.uid();
    let a_fiber = tree.resolve("a").expect("a").fiber().expect("a fiber");
    settle(&a_fiber);
    let a_uid = a_fiber.uid();
    let b_fiber = tree.resolve("b").expect("b").fiber().expect("b fiber");
    settle(&b_fiber);
    assert_eq!(a_fiber.state(), FiberState::Active);

    block_on(tree.update("g", opts(json!({"disabled": true})), None, None)).expect("disable");
    assert!(!group.disabled(), "group 自身恒不 disabled");
    assert_eq!(
        group.fiber().expect("group fiber").uid(),
        group_uid,
        "组的 fiber 不因 disabled 被 dispose"
    );
    assert_eq!(group_fiber.state(), FiberState::Active);
    assert_eq!(
        a_fiber.state(),
        FiberState::Disposed,
        "父组停用 → 子项一起停"
    );
    assert_eq!(b_fiber.state(), FiberState::Disposed);
    assert!(tree.resolve("a").is_ok(), "组行没删，子项的 entry 还在");

    block_on(tree.update("g", opts(json!({"disabled": false})), None, None)).expect("enable");
    let a = tree.resolve("a").expect("a");
    let restarted = a.fiber().expect("new fiber");
    settle(&restarted);
    assert_eq!(restarted.state(), FiberState::Active);
    assert_ne!(restarted.uid(), a_uid, "重新启用起的是新 fiber");
    let b_restarted = tree.resolve("b").expect("b").fiber().expect("new fiber");
    settle(&b_restarted);
    assert_eq!(b_restarted.state(), FiberState::Active);
}

/// L5：移除组 entry 时载体的 disposer 把子树一起收（先反注册再 dispose）。
#[test]
fn removing_a_group_entry_stops_the_subtree() {
    let applied = Rc::new(Cell::new(0));
    let resolver = example_resolver(applied.clone());
    let tree = tree_from(&resolver);
    let id = block_on(tree.create(
        group_options(json!([
            {"id": "a", "name": "example"},
            {"id": "b", "name": "example"}
        ])),
        None,
        None,
    ))
    .expect("group");
    let group = tree.resolve(&id).expect("group entry");
    settle_entry(&group);
    let a_fiber = tree.resolve("a").expect("a").fiber().expect("a fiber");
    settle(&a_fiber);
    let b_fiber = tree.resolve("b").expect("b").fiber().expect("b fiber");
    settle(&b_fiber);

    block_on(tree.remove("g")).expect("remove group");
    assert!(tree.resolve("g").is_err());
    assert!(tree.resolve("a").is_err(), "子项从 store 反注册");
    assert!(tree.resolve("b").is_err());
    assert_eq!(a_fiber.state(), FiberState::Disposed);
    assert_eq!(b_fiber.state(), FiberState::Disposed);
    assert!(tree.entries().is_empty());
}

/// L5：组可以嵌套 —— 外层组按新配置重排时，被改到的内层组再按自己的新配置重排它的 children。
#[test]
fn nested_groups_reconcile_the_whole_subtree() {
    let applied = Rc::new(Cell::new(0));
    let resolver = example_resolver(applied.clone());
    let tree = tree_from(&resolver);
    let id = block_on(tree.create(
        group_options(json!([{
            "id": "inner",
            "name": "cordis:group",
            "group": true,
            "config": [{"id": "x", "name": "example"}]
        }])),
        None,
        None,
    ))
    .expect("outer group");
    let outer = tree.resolve(&id).expect("outer");
    settle_entry(&outer);
    let inner = tree.resolve("inner").expect("inner");
    settle_entry(&inner);
    let x = tree.resolve("x").expect("x");
    settle_entry(&x);
    assert_eq!(inner.subgroup().expect("inner subgroup").data().len(), 1);

    block_on(tree.update(
        "g",
        opts(json!({"config": [{
            "id": "inner",
            "name": "cordis:group",
            "group": true,
            "config": [{"id": "y", "name": "example"}]
        }]})),
        None,
        None,
    ))
    .expect("update nested config");
    assert!(tree.resolve("x").is_err(), "内层组的旧子项被删");
    let y = tree.resolve("y").expect("y");
    settle_entry(&y);
    assert_eq!(y.parent(), inner.subgroup().expect("inner subgroup"));
}

/// L5：「`internal/update` 上按新配置重排 children」的等价物 —— 直接更新组载体的 fiber 配置
/// （`Fiber::update`）也按新配置重排子项（M1 的 hook 链同步，走 fiber 重启 + `apply` 重排）。
#[test]
fn updating_the_group_fiber_config_reorders_children() {
    let applied = Rc::new(Cell::new(0));
    let resolver = example_resolver(applied.clone());
    let tree = tree_from(&resolver);
    let id = block_on(tree.create(
        group_options(json!([{"id": "a", "name": "example"}])),
        None,
        None,
    ))
    .expect("group");
    let group = tree.resolve(&id).expect("group entry");
    let fiber = group.fiber().expect("group carrier fiber");
    settle(&fiber);
    let a_fiber = tree.resolve("a").expect("a").fiber().expect("a fiber");
    settle(&a_fiber);

    block_on(fiber.update(json!([{"id": "b", "name": "example"}]))).expect("update carrier config");
    assert!(tree.resolve("a").is_err(), "旧子项随重排收掉");
    assert_eq!(a_fiber.state(), FiberState::Disposed);
    let b = tree.resolve("b").expect("b");
    settle_entry(&b);
    let subgroup = group.subgroup().expect("subgroup");
    let ids: Vec<String> = subgroup
        .data()
        .iter()
        .map(|row| row.id().expect("id").to_owned())
        .collect();
    assert_eq!(ids, vec!["b".to_owned()]);
}

/// L5 / S-LD-02：嵌套组 + **匿名**孙项 —— 组行 ↔ `options.config` 的镜像逐层向上带（含匿名子行
/// 分到的 id），所以外层组下一次重排（改配置 / 停用再启用）不会给孙项重新 `ensure_id`：孙项的
/// entry 与它的 fiber 都不该被换掉（「改邻居不重挂」）。
#[test]
fn nested_groups_keep_anonymous_grandchild_ids_across_outer_reconciles() {
    let applied = Rc::new(Cell::new(0));
    let resolver = example_resolver(applied.clone());
    let tree = tree_from(&resolver);
    let id = block_on(tree.create(
        group_options(json!([
            {"id": "inner", "name": "cordis:group", "group": true, "config": [{"name": "example"}]},
            {"id": "side", "name": "example"}
        ])),
        None,
        None,
    ))
    .expect("outer group");
    let outer = tree.resolve(&id).expect("outer");
    settle_entry(&outer);
    let inner = tree.resolve("inner").expect("inner");
    settle_entry(&inner);
    let inner_group = inner.subgroup().expect("inner subgroup");
    let grandchild_id = inner_group.data()[0].id().expect("孙项 id").to_owned();
    let grandchild = tree.resolve(&grandchild_id).expect("grandchild");
    let grandchild_fiber = grandchild.fiber().expect("grandchild fiber");
    settle(&grandchild_fiber);
    let grandchild_uid = grandchild_fiber.uid();

    // 镜像逐层向上：内层组那行（外层组的 data + 外层组 entry 的 options.config）带着孙项的 id。
    let outer_group = outer.subgroup().expect("outer subgroup");
    assert_eq!(
        child_ids(&outer_group.data()[0]),
        vec![grandchild_id.clone()],
        "外层组 data 里的内层组行带上孙项 id"
    );
    assert_eq!(
        nested_child_ids(&outer.options(), "inner"),
        vec![grandchild_id.clone()],
        "外层组 entry 的 options.config 同样带上孙项 id"
    );

    // 改外层 config（改邻居：side 的值变了，inner 一行照抄现在这份带 id 的配置）→ 孙项不重挂。
    let mut rows = outer
        .options()
        .config()
        .expect("config")
        .to_json()
        .as_array()
        .cloned()
        .expect("config array");
    for row in rows.iter_mut() {
        if row.get("id").and_then(Value::as_str) == Some("side") {
            *row = json!({"id": "side", "name": "example", "config": {"value": 9}});
        }
    }
    block_on(tree.update("g", opts(json!({"config": rows})), None, None))
        .expect("update outer config");
    let after = tree.resolve(&grandchild_id).expect("same grandchild entry");
    assert!(Rc::ptr_eq(&after, &grandchild), "孙项 entry 没被换掉");
    assert_eq!(
        after.fiber().expect("grandchild fiber").uid(),
        grandchild_uid,
        "改邻居不重挂：孙项的 fiber 还是原来那条"
    );
    assert_eq!(inner_group.data().len(), 1);
    assert_eq!(
        inner_group.data()[0].id().expect("孙项 id"),
        grandchild_id,
        "孙项 id 不变（没重新 ensure_id）"
    );
    assert_eq!(
        tree.resolve("side")
            .expect("side")
            .options()
            .config()
            .map(ConfigValue::to_json),
        Some(json!({"value": 9}))
    );

    // 停用外层组：孙项 entry 不换（id 仍是同一个），孙项的 fiber 跟着停；内层组自身恒 enabled。
    block_on(tree.update("g", opts(json!({"disabled": true})), None, None)).expect("disable");
    let same = tree.resolve(&grandchild_id).expect("same grandchild entry");
    assert!(Rc::ptr_eq(&same, &grandchild), "停用外层组不换孙项 entry");
    assert_eq!(
        grandchild_fiber.state(),
        FiberState::Disposed,
        "父组停用 → 孙项 fiber 一起停"
    );
    assert_eq!(
        inner.fiber().expect("inner fiber").state(),
        FiberState::Active,
        "内层组自身恒 enabled（fiber 不 dispose）"
    );
    assert_eq!(
        inner_group.data()[0].id().expect("孙项 id"),
        grandchild_id,
        "停用期间孙项 id 不变"
    );

    // 重新启用：孙项还是同一个 entry / 同一个 id，重新起一条 fiber。
    block_on(tree.update("g", opts(json!({"disabled": false})), None, None)).expect("enable");
    let restarted = tree.resolve(&grandchild_id).expect("same grandchild entry");
    assert!(Rc::ptr_eq(&restarted, &grandchild));
    let new_fiber = restarted.fiber().expect("new fiber");
    settle(&new_fiber);
    assert_eq!(new_fiber.state(), FiberState::Active);
    assert_ne!(new_fiber.uid(), grandchild_uid, "重新启用起的是新 fiber");
}

struct RecordingSink {
    messages: Rc<std::cell::RefCell<Vec<String>>>,
}

impl LogSink for RecordingSink {
    fn log(&self, record: &LogRecord) {
        self.messages
            .borrow_mut()
            .push(format!("{}: {}", record.name, record.message));
    }
}

/// L5：组自己的 `config` 里出现「id 等于该组自身（或祖先）的 entry」的行 —— 入口拒绝
/// （`AlreadyExists`），不把 parent 链弄成环：`sync_owner_config` 的逐层回写 / `Entry::disabled`
/// 的父链判定 / `members()` 的递归收集都会在成环的 parent 链上转不出来（这里是无限递归 / 栈溢出）。
#[test]
fn self_referencing_group_rows_are_rejected_without_recursion() {
    let applied = Rc::new(Cell::new(0));
    let resolver = example_resolver(applied.clone());
    let tree = tree_from(&resolver);
    let logs = Rc::new(std::cell::RefCell::new(Vec::new()));
    tree.ctx().install_log_sink(Rc::new(RecordingSink {
        messages: logs.clone(),
    }));

    // 组 g 的 config 里有一行 id 也是 g（自引用）：载体重排 children 时那一行被拒。
    let id = block_on(tree.create(
        group_options(json!([{"id": "g", "name": "example"}])),
        None,
        None,
    ))
    .expect("outer group");
    assert_eq!(id, "g");
    let group = tree.resolve("g").expect("group entry");
    let fiber = group.fiber().expect("group carrier fiber");
    settle(&fiber);
    assert_eq!(fiber.state(), FiberState::Active, "载体没被自引用行拖死");
    assert!(Rc::ptr_eq(&tree.resolve("g").expect("group entry"), &group));
    assert_eq!(
        group.parent(),
        tree.root(),
        "组的 parent 没被改成自己的子组"
    );
    assert_eq!(tree.entries().len(), 1, "自引用行没被收成子项");
    assert!(
        logs.borrow()
            .iter()
            .any(|line| line.contains("already exists")),
        "自引用行记一条 error 日志：{:?}",
        logs.borrow()
    );

    // parent 链没成环：常规操作照常 —— 改组的 config 加一个正常子项。
    block_on(tree.update(
        "g",
        opts(json!({"config": [{"id": "a", "name": "example"}]})),
        None,
        None,
    ))
    .expect("update group config");
    let a = tree.resolve("a").expect("a");
    settle_entry(&a);
    assert_eq!(a.parent(), group.subgroup().expect("subgroup"));

    // 直接往组里建一条 id 等于组自身的行：动树之前就拒绝（不把 parent 指到自己、行也不进 data）。
    let error = block_on(tree.create(opts(json!({"id": "g", "name": "example"})), Some("g"), None))
        .expect_err("self referencing row");
    assert!(matches!(error, TreeError::AlreadyExists { id } if id == "g"));
    assert_eq!(
        group.parent(),
        tree.root(),
        "拒绝发生在动树之前：parent 没变"
    );
    assert_eq!(
        tree.resolve_group(Some("g")).expect("group").data().len(),
        1,
        "被拒的自引用行没有进组 data"
    );
}
