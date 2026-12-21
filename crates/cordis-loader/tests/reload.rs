//! 装载层的重装入口（API-26；M3 方案 §7.1 / §7.4 的 D-M3-07 与 D-M3-17 / §8.4）：按 entry id 用
//! **当前选项**重挂一条、只动这一条、绕过「没变就返回」的差异比较、复用既有重挂路径；
//! `Entry::current_factory()` 读回当前实例用的那个工厂（回滚装回旧插件拿的就是它）。
//!
//! 用例落点（`docs/test-baseline.md` §4.7）：
//!
//! | 判据 | 用例 |
//! | --- | --- |
//! | 只动这一条 | `reload_entry_remounts_only_the_named_entry` |
//! | 选项没变也重装一次（既有「没变就返回」不变） | `reload_entry_remounts_even_when_the_options_did_not_change` |
//! | 重新解析名字 → 解析器的新结果 + `current_factory()` 对印证 | `reload_entry_resolves_the_name_again_and_reads_the_factory_back` |
//! | 显式指定工厂重装 | `reload_entry_with_installs_the_given_factory_and_current_factory_reads_it_back` |
//! | 回滚装回旧工厂（§8.4 路径 B 的机制面） | `reload_entry_with_restores_the_factory_read_before_a_failed_reload` |
//! | 取产物失败不碰旧 fiber（§8.4 路径 A） | `reload_entry_keeps_the_old_instance_when_the_artifact_cannot_be_resolved` |
//! | entry 不存在 → `TreeError`、树不动 | `reload_entry_reports_a_missing_entry_as_a_tree_error` |
//! | 停用的行 → `to = Disabled`（不是错误） | `reload_entry_skips_a_disabled_entry`、`reload_entry_skips_an_entry_disabled_along_the_parent_chain` |
//! | spawn 失败 → `current` 带错误、不留半卸载 | `reload_entry_records_a_spawn_failure_without_leaving_the_tree_half_unloaded` |
//! | 子树（include）前缀 id 的重装与完整 id 记账 | `reload_entry_reports_the_full_id_of_a_subtree_entry` |
//! | 重装期间的可观察面（`loader/partial-dispose` 的 `active` + `loader/patch-context` 的顺序） | `reload_entry_emits_partial_dispose_and_patch_context` |
//! | 没卸就什么事件都不发（停用的行 / 取产物失败） | `reload_entry_emits_nothing_when_it_does_not_unload` |
//! | group 载体行重装 = 重跑载体、子项重建（契约已知边界） | `reload_entry_remounts_a_group_carrier_and_rebuilds_its_children` |

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::path::Path;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::{
    Context, CordisError, ErrorCode, Fiber, FiberState, Hook, LocalBoxFuture, Plugin,
};
use cordis_loader::entry::{Entry, EntryOptions};
use cordis_loader::events::{self, PartialDisposeEvent, PatchContextEvent};
use cordis_loader::observer::EntryPhase;
use cordis_loader::resolve::{plugin_factory, PluginFactory, StaticResolver};
use cordis_loader::tree::{
    EntryChange, EntryCommit, EntryTree, ReloadOutcome, TreeDeps, TreeError,
};
use cordis_loader::value::ConfigValue;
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

fn settle(fiber: &Fiber) {
    block_on(fiber.await_settled()).expect("fiber should settle without an error");
}

fn settle_entry(tree: &EntryTree, id: &str) {
    let entry = tree.resolve(id).expect("entry");
    settle(&entry.fiber().expect("fiber"));
}

/// 数装载次数的插件：每跑一次 `apply` 记一次（「装载次数」就是它）。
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

/// `apply` 一定失败的插件（新实例激活失败 → fiber `Failed`，§8.4 路径 B 的前一半）。
struct FailingPlugin {
    name: &'static str,
    applied: Rc<Cell<usize>>,
}

impl Plugin for FailingPlugin {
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
        Box::pin(async { Err(CordisError::new(ErrorCode::PluginInvalid, "broken apply")) })
    }
}

fn failing_factory(name: &'static str, applied: Rc<Cell<usize>>) -> Rc<dyn PluginFactory> {
    plugin_factory(move || FailingPlugin {
        name,
        applied: applied.clone(),
    })
}

/// `spawn` 直接失败的工厂（产物坏了，连 fiber 都没有）。
struct SpawnFailureFactory;

impl PluginFactory for SpawnFailureFactory {
    fn spawn(&self, _ctx: &Context, _config: Value) -> Result<Fiber, CordisError> {
        Err(CordisError::new(
            ErrorCode::PluginInvalid,
            "broken artifact on spawn",
        ))
    }
}

fn resolver() -> Rc<StaticResolver> {
    Rc::new(StaticResolver::new(|_dir: &Path| false))
}

fn tree_in(root: &Context, resolver: &Rc<StaticResolver>) -> EntryTree {
    EntryTree::new(
        root.clone(),
        TreeDeps::new(resolver.clone(), "/proj/cordis.yml"),
    )
    .expect("tree")
}

fn recording_tree(
    root: &Context,
    resolver: &Rc<StaticResolver>,
) -> (EntryTree, Rc<RefCell<Vec<EntryChange>>>) {
    let changes = Rc::new(RefCell::new(Vec::new()));
    let sink_changes = changes.clone();
    let sink: Rc<dyn EntryCommit> =
        Rc::new(move |change: &EntryChange| sink_changes.borrow_mut().push(change.clone()));
    let tree = EntryTree::with_commit(
        root.clone(),
        TreeDeps::new(resolver.clone(), "/proj/cordis.yml"),
        sink,
    )
    .expect("tree");
    (tree, changes)
}

fn create(tree: &EntryTree, value: Value) -> String {
    block_on(tree.create(opts(value), None, None)).expect("create")
}

/// 一次重装的记账（逐条断言字段）。
fn assert_outcome(
    outcome: &ReloadOutcome,
    id: &str,
    from: EntryPhase,
    to: EntryPhase,
    has_current: bool,
) {
    assert_eq!(outcome.id, id, "id 是被重装 entry 的完整 id");
    assert_eq!(outcome.from, from, "from 是重装前的观察态");
    assert_eq!(outcome.to, to, "to 是重装后的观察态");
    assert_eq!(
        outcome.current.is_some(),
        has_current,
        "current 是这次重装的错误（成功是 None）：{:?}",
        outcome.current
    );
}

// ---------- 「只动这一条」 ----------

/// 三条 entry 的树里重装第二条：只有第二条被重装（装载次数 +1），另两条的装载次数、fiber 与
/// 报告都不动。
#[test]
fn reload_entry_remounts_only_the_named_entry() {
    let root = Context::root();
    let applies: Vec<Rc<Cell<usize>>> = (0..3).map(|_| Rc::new(Cell::new(0))).collect();
    let resolver = resolver();
    for (name, counted) in ["a", "b", "c"].iter().zip(applies.iter()) {
        resolver.register(*name, counted_factory(name, counted.clone()));
    }
    let (tree, changes) = recording_tree(&root, &resolver);
    for name in ["a", "b", "c"] {
        create(&tree, json!({"id": name, "name": name}));
    }
    for name in ["a", "b", "c"] {
        settle_entry(&tree, name);
    }
    assert_eq!(applies[0].get(), 1, "create 装了一次");
    assert_eq!(applies[1].get(), 1, "create 装了一次");
    assert_eq!(applies[2].get(), 1, "create 装了一次");
    changes.borrow_mut().clear();

    let fiber_a = tree.resolve("a").expect("a").fiber().expect("a fiber");
    let fiber_c = tree.resolve("c").expect("c").fiber().expect("c fiber");

    let outcome = block_on(tree.reload_entry("b")).expect("reload b");
    assert_outcome(&outcome, "b", EntryPhase::Active, EntryPhase::Active, false);
    assert_eq!(outcome.previous, None, "没失败过就没有 previous");

    assert_eq!(applies[1].get(), 2, "重装的那一条装载次数 +1");
    assert_eq!(applies[0].get(), 1, "别的 entry 不重装");
    assert_eq!(applies[2].get(), 1, "别的 entry 不重装");
    {
        let a = tree.resolve("a").expect("a");
        let c = tree.resolve("c").expect("c");
        assert_eq!(
            a.fiber().expect("a fiber").uid(),
            fiber_a.uid(),
            "a 的 fiber 还是同一份"
        );
        assert_eq!(
            c.fiber().expect("c fiber").uid(),
            fiber_c.uid(),
            "c 的 fiber 还是同一份"
        );
    }
    assert!(
        changes.borrow().is_empty(),
        "重装不是配置变更：不发 EntryChange（{:?}）",
        changes.borrow()
    );
}

// ---------- 选项没变也重装一次 ----------

/// 选项一个字都没变也重装一次（绕过「没变就返回」的差异比较）；既有的「没变就返回」一个字不改
/// —— 普通更新路径（`force = false` 的 entry 更新与 `force = true` 的树更新）都不重挂。
#[test]
fn reload_entry_remounts_even_when_the_options_did_not_change() {
    let root = Context::root();
    let applies = Rc::new(Cell::new(0));
    let resolver = resolver();
    resolver.register("example", counted_factory("example", applies.clone()));
    let tree = tree_in(&root, &resolver);
    create(
        &tree,
        json!({"id": "a", "name": "example", "config": {"title": "hello"}}),
    );
    settle_entry(&tree, "a");
    assert_eq!(applies.get(), 1);
    let entry = tree.resolve("a").expect("a");

    // 既有语义：entry 更新（force = false）没变就返回 —— 不重挂。
    block_on(entry.update(opts(json!({"config": {"title": "hello"}})), false, false))
        .expect("no-op entry update");
    assert_eq!(applies.get(), 1, "没变就返回：entry 更新不重挂");
    // 树更新（force = true）也一样：选项没变就没有重挂 fiber 的那一步。
    block_on(tree.update("a", opts(json!({})), None, None)).expect("no-op tree update");
    assert_eq!(applies.get(), 1, "树更新也不重挂（既有语义不变）");

    // 重装入口：同一个选项，重挂一次。
    let outcome = block_on(tree.reload_entry("a")).expect("reload");
    assert_outcome(&outcome, "a", EntryPhase::Active, EntryPhase::Active, false);
    assert_eq!(applies.get(), 2, "选项没变也重装一次");
    // 再来一次：每次调用都重装一次（不是「重装过一次就记着」）。
    let outcome = block_on(tree.reload_entry("a")).expect("reload again");
    assert_eq!(outcome.to, EntryPhase::Active);
    assert_eq!(applies.get(), 3, "每次重装都重新装一次");
    assert_eq!(
        entry.options().config(),
        Some(&ConfigValue::from_json(&json!({"title": "hello"}))),
        "重装不改选项"
    );
}

// ---------- 重新解析名字 + current_factory 对印证 ----------

/// `reload_entry` 按 `name` 重新解析：装的是解析器给出的**新**结果，`current_factory()` 读回的
/// 就是这一份（与「新工厂装了一次、旧工厂不再被用」互相印证）。
#[test]
fn reload_entry_resolves_the_name_again_and_reads_the_factory_back() {
    let root = Context::root();
    let first_applies = Rc::new(Cell::new(0));
    let second_applies = Rc::new(Cell::new(0));
    let resolver = resolver();
    let first = counted_factory("example", first_applies.clone());
    resolver.register("example", first.clone());
    let tree = tree_in(&root, &resolver);
    create(&tree, json!({"id": "a", "name": "example"}));
    settle_entry(&tree, "a");

    let entry = tree.resolve("a").expect("a");
    let before = entry.current_factory().expect("current factory");
    assert!(Rc::ptr_eq(&before, &first), "装上的就是解析器给的那一份");
    assert_eq!(first_applies.get(), 1);

    // 同一个 name，解析器给出一份新产物。
    let second = counted_factory("example", second_applies.clone());
    resolver.register("example", second.clone());

    let outcome = block_on(tree.reload_entry("a")).expect("reload");
    assert_outcome(&outcome, "a", EntryPhase::Active, EntryPhase::Active, false);
    assert_eq!(first_applies.get(), 1, "旧工厂不再被用");
    assert_eq!(second_applies.get(), 1, "新工厂装了一次");
    let after = entry.current_factory().expect("current factory");
    assert!(
        Rc::ptr_eq(&after, &second),
        "current_factory 读回重装时用的那个工厂（解析器的新结果）"
    );
    assert!(!Rc::ptr_eq(&after, &first), "不是旧的那一份");
}

/// `reload_entry_with` 用显式指定的工厂重装：装的确实是指定的那一个（不查解析器），
/// `current_factory()` 读回同一份 —— 回滚（§8.4 路径 B）就是拿它装回旧插件。
#[test]
fn reload_entry_with_installs_the_given_factory_and_current_factory_reads_it_back() {
    let root = Context::root();
    let registered_applies = Rc::new(Cell::new(0));
    let explicit_applies = Rc::new(Cell::new(0));
    let resolver = resolver();
    let registered = counted_factory("example", registered_applies.clone());
    resolver.register("example", registered.clone());
    let tree = tree_in(&root, &resolver);
    create(&tree, json!({"id": "a", "name": "example"}));
    settle_entry(&tree, "a");

    // 这份工厂**不在**解析器里：装上它就说明 _with 不查名字。
    let explicit = counted_factory("example", explicit_applies.clone());
    let entry = tree.resolve("a").expect("a");
    let outcome = block_on(tree.reload_entry_with("a", explicit.clone())).expect("reload with");
    assert_outcome(&outcome, "a", EntryPhase::Active, EntryPhase::Active, false);
    assert_eq!(explicit_applies.get(), 1, "指定的那一份被装了一次");
    assert_eq!(registered_applies.get(), 1, "解析器里的那一份不再被用");
    let current = entry.current_factory().expect("current factory");
    assert!(
        Rc::ptr_eq(&current, &explicit),
        "current_factory 与 reload_entry_with 互相印证"
    );
    assert!(!Rc::ptr_eq(&current, &registered));
}

// ---------- 回滚：装回旧工厂（§8.4 路径 B 的机制面） ----------

/// 换产物前先取 `current_factory()` 记下旧工厂；新产物激活失败（`current` 带错误、`to = Failed`、
/// 树不留半卸载）之后用 `reload_entry_with(id, 旧工厂)` 装回 —— 装回的是同一份工厂、同一份选项
/// （不重新解析名字：解析器里此刻挂着的还是那个坏产物）。
#[test]
fn reload_entry_with_restores_the_factory_read_before_a_failed_reload() {
    let root = Context::root();
    let good_applies = Rc::new(Cell::new(0));
    let bad_applies = Rc::new(Cell::new(0));
    let resolver = resolver();
    let good = counted_factory("example", good_applies.clone());
    resolver.register("example", good.clone());
    let tree = tree_in(&root, &resolver);
    create(&tree, json!({"id": "a", "name": "example"}));
    settle_entry(&tree, "a");
    let entry = tree.resolve("a").expect("a");
    assert_eq!(good_applies.get(), 1);

    // 换产物前先记下旧工厂。
    let old = entry.current_factory().expect("old factory");
    assert!(Rc::ptr_eq(&old, &good));

    // 解析器给出的新产物激活失败。
    let bad = failing_factory("example", bad_applies.clone());
    resolver.register("example", bad.clone());
    let failed = block_on(tree.reload_entry("a")).expect("the failure is reported in the outcome");
    assert_outcome(&failed, "a", EntryPhase::Active, EntryPhase::Failed, true);
    let error = failed.current.expect("current carries the error");
    assert_eq!(error.code, ErrorCode::PluginInvalid, "激活失败原样上报");
    assert_eq!(failed.previous, None, "重装前没失败过");
    assert_eq!(bad_applies.get(), 1, "坏产物确实装过一次");
    assert_eq!(good_applies.get(), 1, "旧实例没有被重新装");
    // 树里不留半卸载状态：entry 有 fiber（旧句柄还挂着）+ 观察面是 Failed。
    assert!(
        entry.fiber().is_some(),
        "重挂失败后 entry 仍有 fiber 句柄（不是无 fiber 且非 disabled）"
    );
    assert_eq!(
        entry.fiber().expect("fiber").state(),
        FiberState::Failed,
        "新实例的 fiber 停在 Failed（不是半卸载）"
    );
    assert_eq!(
        entry.snapshot().phase(),
        EntryPhase::Failed,
        "观察面报 Failed（entry 侧记了错）"
    );
    assert!(entry.snapshot().error().is_some());
    assert!(
        Rc::ptr_eq(&entry.current_factory().expect("factory"), &bad),
        "新实例换上了：current_factory 跟着换（所以回滚要在重装前先取旧工厂，§8.4 路径 B）"
    );

    // 装回旧工厂：不重新解析名字。
    let restored = block_on(tree.reload_entry_with("a", old.clone())).expect("restore");
    assert_outcome(
        &restored,
        "a",
        EntryPhase::Failed,
        EntryPhase::Active,
        false,
    );
    assert!(
        restored.previous.is_some(),
        "previous 是重装前这条 entry 的失败原因"
    );
    assert_eq!(good_applies.get(), 2, "旧工厂再装一次（首次 + 装回）");
    assert_eq!(bad_applies.get(), 1, "坏产物没有被再解析一次");
    assert!(Rc::ptr_eq(&entry.current_factory().expect("factory"), &old));
    assert_eq!(
        entry.fiber().expect("fiber").state(),
        FiberState::Active,
        "旧插件重新在跑"
    );
}

// ---------- 取产物失败（§8.4 路径 A） ----------

/// `name` 解析不到（取产物失败）：**不碰旧 fiber** —— 旧实例仍 Active、装载次数不变、不记错、
/// 不换工厂记录，错误只填进 `ReloadOutcome.current`。
#[test]
fn reload_entry_keeps_the_old_instance_when_the_artifact_cannot_be_resolved() {
    let root = Context::root();
    let applies = Rc::new(Cell::new(0));
    let resolver = resolver();
    let factory = counted_factory("example", applies.clone());
    resolver.register("example", factory.clone());
    let tree = tree_in(&root, &resolver);
    create(&tree, json!({"id": "a", "name": "example"}));
    settle_entry(&tree, "a");
    let entry = tree.resolve("a").expect("a");
    let fiber = entry.fiber().expect("fiber");
    let uid = fiber.uid();

    // 产物没了（解析器给不出这个 name）。
    resolver.unregister("example");
    let outcome = block_on(tree.reload_entry("a")).expect("outcome");
    assert_outcome(&outcome, "a", EntryPhase::Active, EntryPhase::Active, true);
    let error = outcome.current.expect("current carries the error");
    assert_eq!(error.code, ErrorCode::LoaderModuleNotFound);
    assert_eq!(applies.get(), 1, "旧实例从未被卸载、也没有重新装");
    assert_eq!(entry.fiber().expect("fiber").uid(), uid, "还是同一份 fiber");
    assert_eq!(entry.fiber().expect("fiber").state(), FiberState::Active);
    assert!(
        entry.last_error().is_none(),
        "取产物失败不往 entry 上记错（观察面仍是 Active）"
    );
    assert_eq!(entry.snapshot().phase(), EntryPhase::Active);
    assert!(
        Rc::ptr_eq(&entry.current_factory().expect("factory"), &factory),
        "工厂记录不变"
    );
}

// ---------- entry 不存在 ----------

/// entry 不存在 → `Err(TreeError::NotFound)`（既有错误族），不 panic、不改树。
#[test]
fn reload_entry_reports_a_missing_entry_as_a_tree_error() {
    let root = Context::root();
    let applies = Rc::new(Cell::new(0));
    let resolver = resolver();
    resolver.register("example", counted_factory("example", applies.clone()));
    let tree = tree_in(&root, &resolver);
    create(&tree, json!({"id": "a", "name": "example"}));
    settle_entry(&tree, "a");

    let error = block_on(tree.reload_entry("nope")).expect_err("missing entry must fail");
    match error {
        TreeError::NotFound { id } => assert_eq!(id, "nope"),
        other => panic!("expected NotFound, got {other:?}"),
    }
    let error =
        block_on(tree.reload_entry_with("nope", counted_factory("example", applies.clone())))
            .expect_err("missing entry must fail");
    assert!(matches!(error, TreeError::NotFound { .. }));

    // 树不动。
    assert_eq!(tree.entries().len(), 1, "树里的 entry 一条不多一条不少");
    assert_eq!(applies.get(), 1, "别的 entry 没被重装");
    assert_eq!(
        tree.resolve("a").expect("a").snapshot().phase(),
        EntryPhase::Active
    );
}

// ---------- 停用的行 ----------

/// 停用的行重装 → 不重挂、不解析产物、不建 fiber，`ReloadOutcome` 记 `to = Disabled`（不是错误）。
#[test]
fn reload_entry_skips_a_disabled_entry() {
    let root = Context::root();
    let applies = Rc::new(Cell::new(0));
    let resolver = resolver();
    resolver.register("example", counted_factory("example", applies.clone()));
    let tree = tree_in(&root, &resolver);
    create(
        &tree,
        json!({"id": "a", "name": "example", "disabled": true}),
    );
    let entry = tree.resolve("a").expect("a");
    assert!(entry.fiber().is_none(), "停用的行不建 fiber");
    assert_eq!(applies.get(), 0);

    // 解析器里有能装的工厂：停用的行照样不装。
    let outcome = block_on(tree.reload_entry("a")).expect("disabled reload is not an error");
    assert_outcome(
        &outcome,
        "a",
        EntryPhase::Disabled,
        EntryPhase::Disabled,
        false,
    );
    assert_eq!(applies.get(), 0, "停用的行不重挂");
    assert!(entry.fiber().is_none(), "也不给它建 fiber");
    assert!(entry.last_error().is_none(), "不是错误");
    assert!(
        entry.current_factory().is_none(),
        "从没装上过：current_factory 是 None"
    );

    // 指定工厂那条入口一样跳过。
    let outcome =
        block_on(tree.reload_entry_with("a", counted_factory("example", applies.clone())))
            .expect("disabled reload with is not an error");
    assert_outcome(
        &outcome,
        "a",
        EntryPhase::Disabled,
        EntryPhase::Disabled,
        false,
    );
    assert_eq!(applies.get(), 0);
}

/// `disabled` 沿父链判定：父组停用 → 子项重装同样记 `to = Disabled`（子项自己没写 `disabled`）。
#[test]
fn reload_entry_skips_an_entry_disabled_along_the_parent_chain() {
    let root = Context::root();
    let applies = Rc::new(Cell::new(0));
    let resolver = resolver();
    resolver.register("example", counted_factory("example", applies.clone()));
    let tree = tree_in(&root, &resolver);
    create(
        &tree,
        json!({
            "id": "g",
            "name": "cordis:group",
            "group": true,
            "disabled": true,
            "config": [{"id": "c", "name": "example"}]
        }),
    );
    settle_entry(&tree, "g");
    let child = tree.resolve("c").expect("child");
    assert!(!child.options().disabled(), "子项自己没写 disabled");
    assert!(child.disabled(), "父链 disabled 沿上来");
    assert!(child.fiber().is_none());

    let outcome = block_on(tree.reload_entry("c")).expect("disabled reload is not an error");
    assert_outcome(
        &outcome,
        "c",
        EntryPhase::Disabled,
        EntryPhase::Disabled,
        false,
    );
    assert_eq!(applies.get(), 0, "父链停用的子项不重挂");
    assert!(child.fiber().is_none());
}

// ---------- spawn 失败 ----------

/// 新产物连 spawn 都失败：错误进 `current`、`to = Failed`，entry 仍有 fiber 句柄（不留半卸载），
/// 而且还能用 `reload_entry_with` 装回去。
#[test]
fn reload_entry_records_a_spawn_failure_without_leaving_the_tree_half_unloaded() {
    let root = Context::root();
    let applies = Rc::new(Cell::new(0));
    let resolver = resolver();
    let good = counted_factory("example", applies.clone());
    resolver.register("example", good.clone());
    let tree = tree_in(&root, &resolver);
    create(&tree, json!({"id": "a", "name": "example"}));
    settle_entry(&tree, "a");
    let entry = tree.resolve("a").expect("a");

    let outcome = block_on(tree.reload_entry_with("a", Rc::new(SpawnFailureFactory)))
        .expect("spawn failure is reported in the outcome");
    assert_outcome(&outcome, "a", EntryPhase::Active, EntryPhase::Failed, true);
    let error = outcome.current.expect("current carries the error");
    assert_eq!(error.code, ErrorCode::PluginInvalid);
    assert!(
        error.message.contains("broken artifact on spawn"),
        "错误是 spawn 给的那一条：{}",
        error.message
    );
    assert!(
        entry.fiber().is_some(),
        "entry 有 fiber（旧句柄还挂着）——不会出现「无 fiber 且非 disabled」"
    );
    assert_eq!(entry.snapshot().phase(), EntryPhase::Failed);
    assert!(entry.snapshot().error().is_some());
    assert!(
        Rc::ptr_eq(&entry.current_factory().expect("factory"), &good),
        "spawn 失败不更新工厂记录"
    );

    // 旧工厂装得回去（回滚口径）。
    let restored = block_on(tree.reload_entry_with("a", good.clone())).expect("restore");
    assert_outcome(
        &restored,
        "a",
        EntryPhase::Failed,
        EntryPhase::Active,
        false,
    );
    assert_eq!(applies.get(), 2, "旧工厂再装一次（首次 + 装回）");
    assert_eq!(entry.fiber().expect("fiber").state(), FiberState::Active);
}

// ---------- 子树（include）里的 entry ----------

/// 子树（include 文件树）里的 entry 用带前缀的完整 id 重装：`resolve` 的既有解析照旧，
/// `ReloadOutcome.id` 记的是完整 id（`Entry::id`）。
#[test]
fn reload_entry_reports_the_full_id_of_a_subtree_entry() {
    let root = Context::root();
    let applies = Rc::new(Cell::new(0));
    let resolver = resolver();
    resolver.register("example", counted_factory("example", applies.clone()));
    let parent = tree_in(&root, &resolver);
    create(&parent, json!({"id": "inner", "name": "example"}));
    settle_entry(&parent, "inner");
    assert_eq!(applies.get(), 1);

    let owner = parent.resolve("inner").expect("owner entry");
    let subtree = EntryTree::new(
        owner.ctx(),
        TreeDeps::new(resolver.clone(), "/proj/rows.yml"),
    )
    .expect("subtree");
    create(&subtree, json!({"id": "row", "name": "example"}));
    let row = subtree.resolve("row").expect("row");
    settle(&row.fiber().expect("fiber"));
    assert_eq!(applies.get(), 2, "owner 与子树里的行各装一次");

    let outcome = block_on(subtree.reload_entry("row")).expect("reload a subtree entry");
    assert_outcome(
        &outcome,
        "inner:row",
        EntryPhase::Active,
        EntryPhase::Active,
        false,
    );
    assert_eq!(applies.get(), 3, "只有子树里的那一行被重装");
    assert_eq!(
        parent.resolve("inner").expect("owner").snapshot().phase(),
        EntryPhase::Active
    );
}

// ---------- 重装期间的可观察面（M1 的回归网） ----------

/// 一次 `loader/partial-dispose` 的记账：`(entry id, active, legacy 的 config)`。
type PartialRecord = (String, bool, Option<Value>);

/// 重装的可观察面：`loader/partial-dispose`（`active = true`、`legacy` = 当前选项）与
/// `loader/patch-context` 各发一次、顺序是「先部分释放、再上下文补丁」，然后旧实例真被卸、新实例装
/// 一次。`PartialDisposeEvent::active` 是「重挂前」的唯一取值口（`PatchContextEvent` 只带 entry；
/// `alive = false` 是 `init` 那条路径内部给 `patch_context` 的参数）。
#[test]
fn reload_entry_emits_partial_dispose_and_patch_context() {
    let root = Context::root();
    let applies = Rc::new(Cell::new(0));
    let resolver = resolver();
    resolver.register("example", counted_factory("example", applies.clone()));
    let tree = tree_in(&root, &resolver);
    create(
        &tree,
        json!({"id": "a", "name": "example", "config": {"title": "hello"}}),
    );
    settle_entry(&tree, "a");
    assert_eq!(applies.get(), 1);

    // 事件顺序：把命中记进同一个表，再逐项断言。
    let order: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let partials: Rc<RefCell<Vec<PartialRecord>>> = Rc::new(RefCell::new(Vec::new()));
    let order_in = order.clone();
    let partials_in = partials.clone();
    root.on(
        events::partial_dispose(),
        Hook::plain(move |event: &PartialDisposeEvent| {
            order_in.borrow_mut().push("partial-dispose".to_owned());
            partials_in.borrow_mut().push((
                event.entry().id(),
                event.active(),
                event.legacy().config().map(|config| config.to_json()),
            ));
            Ok(())
        }),
    )
    .expect("partial-dispose listener");
    let order_in = order.clone();
    root.on(
        events::patch_context(),
        Hook::waterfall::<(), _>(move |_event: &PatchContextEvent, next| {
            order_in.borrow_mut().push("patch-context".to_owned());
            next.call()
        }),
    )
    .expect("patch-context listener");

    let outcome = block_on(tree.reload_entry("a")).expect("reload");
    assert_outcome(&outcome, "a", EntryPhase::Active, EntryPhase::Active, false);
    assert_eq!(applies.get(), 2, "旧实例真被卸、新实例装了一次");
    assert_eq!(
        *order.borrow(),
        vec!["partial-dispose".to_owned(), "patch-context".to_owned()],
        "先部分释放、再上下文补丁（顺序即行为）"
    );
    let partials = partials.borrow();
    assert_eq!(partials.len(), 1, "重装只发一次 partial-dispose");
    assert_eq!(partials[0].0, "a", "载荷是这一条 entry");
    assert!(partials[0].1, "重挂前的部分释放：active = true");
    assert_eq!(
        partials[0].2,
        Some(json!({"title": "hello"})),
        "legacy 是变更前的选项快照（重装不改选项）"
    );
}

/// 什么都没卸的那三条路（停用的行 / 取产物失败 / **重装前就没有存活 fiber** 的行）**什么事件都不发**
/// —— `partial-dispose` 的 `active = true` 与 `Entry::update` 第 6 步是同一个条件（那条 entry 眼下
/// 真有存活 fiber），监听者在 `active = true` 上读 `fiber()` 时一定读得到那个正在被卸的实例。
#[test]
fn reload_entry_emits_nothing_when_it_does_not_unload() {
    let root = Context::root();
    let applies = Rc::new(Cell::new(0));
    let resolver = resolver();
    let factory = counted_factory("example", applies.clone());
    resolver.register("example", factory.clone());
    let tree = tree_in(&root, &resolver);
    create(&tree, json!({"id": "live", "name": "example"}));
    settle_entry(&tree, "live");
    create(
        &tree,
        json!({"id": "off", "name": "example", "disabled": true}),
    );

    let hits = Rc::new(Cell::new(0usize));
    let hits_in = hits.clone();
    root.on(
        events::partial_dispose(),
        Hook::plain(move |_event: &PartialDisposeEvent| {
            hits_in.set(hits_in.get() + 1);
            Ok(())
        }),
    )
    .expect("partial-dispose listener");

    // 停用的行：什么都不做，也不发事件。
    let outcome = block_on(tree.reload_entry("off")).expect("disabled reload");
    assert_outcome(
        &outcome,
        "off",
        EntryPhase::Disabled,
        EntryPhase::Disabled,
        false,
    );
    assert_eq!(hits.get(), 0, "停用的行不重挂、也不发 partial-dispose");
    assert_eq!(applies.get(), 1, "只有 live 那一条装过");

    // 取产物失败：旧实例还活着，不该收到「部分释放」。
    resolver.unregister("example");
    let outcome = block_on(tree.reload_entry("live")).expect("artifact failure outcome");
    assert_eq!(
        outcome.current.map(|error| error.code),
        Some(ErrorCode::LoaderModuleNotFound)
    );
    assert_eq!(
        hits.get(),
        0,
        "取产物失败不碰旧 fiber，也不发 partial-dispose"
    );
    assert_eq!(applies.get(), 1, "旧实例没被卸也没被重装");
    assert_eq!(
        tree.resolve("live").expect("live").snapshot().phase(),
        EntryPhase::Active,
        "旧实例仍 Active"
    );

    // 重装前就没有存活 fiber 的行（上次 import 就失败、entry 建出来了但没 fiber）：什么都没卸，
    // 同样不发 partial-dispose —— 但这次解析器给得出产物，重装把它装了起来。
    create(&tree, json!({"id": "orphan", "name": "later"}));
    let orphan = tree.resolve("orphan").expect("orphan");
    assert!(
        orphan.fiber().is_none(),
        "import 失败的行没有 fiber（这条路径的入口条件）"
    );
    assert_eq!(orphan.snapshot().phase(), EntryPhase::Failed);
    resolver.register("later", counted_factory("later", applies.clone()));
    let outcome = block_on(tree.reload_entry("orphan")).expect("reload a fiberless entry");
    assert_outcome(
        &outcome,
        "orphan",
        EntryPhase::Failed,
        EntryPhase::Active,
        false,
    );
    assert!(
        outcome.previous.is_some(),
        "previous 是重装前那条失败的导入错误"
    );
    assert_eq!(
        hits.get(),
        0,
        "重装前没有存活 fiber ⇒ 没卸任何东西 ⇒ 不发 partial-dispose"
    );
    assert_eq!(applies.get(), 2, "重装把这条装了起来（live 那一次 + 这次）");
    assert_eq!(
        orphan.fiber().expect("fiber").state(),
        FiberState::Active,
        "原本没 fiber 的行重装后 Active"
    );
}

// ---------- group 载体行（契约 §2.7 的已知边界） ----------

/// `group: true` 的载体行重装 = **重跑 group 载体插件**：`cordis:group/stop` 把子项逐个反注册 + dispose
/// （子项发 `loader/partial-dispose(active = false)`），新 fiber 的 `apply` 再按 `config` 重建子项（子项
/// 再发 `loader/entry-init`、句柄换新、装载次数各 +1）。**不是**停用 / 启用那一趟（那趟子项 `Entry`
/// 保留、只停 / 起 fiber）。
#[test]
fn reload_entry_remounts_a_group_carrier_and_rebuilds_its_children() {
    let root = Context::root();
    let applies = Rc::new(Cell::new(0));
    let resolver = resolver();
    resolver.register("example", counted_factory("example", applies.clone()));
    let tree = tree_in(&root, &resolver);
    create(
        &tree,
        json!({
            "id": "g",
            "name": "cordis:group",
            "group": true,
            "config": [{"id": "c1", "name": "example"}, {"id": "c2", "name": "example"}]
        }),
    );
    settle_entry(&tree, "g");
    settle_entry(&tree, "c1");
    settle_entry(&tree, "c2");
    assert_eq!(applies.get(), 2, "两个子项各装一次");
    let c1_before = tree.resolve("c1").expect("c1");
    let c1_uid = c1_before.fiber().expect("c1 fiber").uid();

    // 重装期间的事件：子项的 partial-dispose(active = false) 与 entry-init。
    let child_partials = Rc::new(RefCell::new(Vec::new()));
    let child_partials_in = child_partials.clone();
    root.on(
        events::partial_dispose(),
        Hook::plain(move |event: &PartialDisposeEvent| {
            if !event.active() {
                child_partials_in.borrow_mut().push(event.entry().id());
            }
            Ok(())
        }),
    )
    .expect("partial-dispose listener");
    // `loader/entry-init` 的载荷在构造那一刻还没有选项（`id()` 是空串），所以只数条数。
    let inits = Rc::new(Cell::new(0usize));
    let inits_in = inits.clone();
    root.on(
        events::entry_init(),
        Hook::plain(move |_entry: &Rc<Entry>| {
            inits_in.set(inits_in.get() + 1);
            Ok(())
        }),
    )
    .expect("entry-init listener");

    let outcome = block_on(tree.reload_entry("g")).expect("reload the group carrier");
    assert_outcome(&outcome, "g", EntryPhase::Active, EntryPhase::Active, false);
    // 新载体 fiber 的 apply 重建了子项（还没收敛）：逐条 settle 后都回到 Active。
    settle_entry(&tree, "c1");
    settle_entry(&tree, "c2");
    assert_eq!(applies.get(), 4, "两个子项各自重挂一次（各 +1）");
    assert_eq!(tree.entries().len(), 3, "树里的行数不变（g + 两个子项）");
    {
        let c1 = tree.resolve("c1").expect("c1");
        let c2 = tree.resolve("c2").expect("c2");
        assert!(
            c1.fiber().expect("c1 fiber").uid().is_some(),
            "子项也有新 fiber"
        );
        assert_ne!(c1.fiber().expect("c1 fiber").uid(), c1_uid, "子项句柄换新");
        assert_eq!(c1.snapshot().phase(), EntryPhase::Active);
        assert_eq!(c2.snapshot().phase(), EntryPhase::Active);
        assert!(!c1.disabled());
    }
    {
        let partials = child_partials.borrow();
        assert_eq!(
            *partials,
            vec!["c1".to_owned(), "c2".to_owned()],
            "子项逐个反注册 + dispose：partial-dispose(active = false)"
        );
    }
    assert!(
        !Rc::ptr_eq(&c1_before, &tree.resolve("c1").expect("c1")),
        "子项是重建的 Entry（旧句柄失效）"
    );
    assert!(
        inits.get() >= 2,
        "子项被重建：loader/entry-init 至少再发两次（实际 {}）",
        inits.get()
    );
}
