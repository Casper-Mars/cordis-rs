//! entry 级 isolate / intercept（S-LD-09；L4、D-M2-15）：`true` → entry 私有 realm（LocalRealm）、
//! 字符串 → 共享 label（GlobalRealm）、intercept 表写进 entry 节点、换表后已存在的 fiber 立刻看见、
//! 无引用 realm 回收、找不到实现的 warn。

use std::cell::RefCell;
use std::future::Future;
use std::path::Path;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::{
    Context, CordisError, Fiber, FiberState, LocalBoxFuture, LogLevel, LogRecord, LogSink, Plugin,
    ServiceKey,
};
use cordis_loader::entry::{Entry, EntryOptions};
use cordis_loader::resolve::{plugin_factory, PluginFactory, StaticResolver};
use cordis_loader::tree::{EntryTree, TargetGroup, TreeDeps};
use serde_json::{json, Value};

/// 测试用的服务名（provider 提供、probe 按当前标签解析）。
const SVC: ServiceKey<u32> = ServiceKey::new("demo.svc");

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

/// 提供 `demo.svc`：值取 entry 的 `config`（数字）。
struct Provider;

impl Plugin for Provider {
    type Config = Value;

    fn name(&self) -> &str {
        "provider"
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let value = config.as_u64().unwrap_or_default() as u32;
            ctx.provide(SVC, Rc::new(value))?;
            Ok(())
        })
    }
}

/// 探针：只把自己的上下文存下来，测试拿它查标签 / 解析服务 / 读 intercept 层。
struct Probe {
    slot: Rc<RefCell<Option<Context>>>,
}

impl Plugin for Probe {
    type Config = Value;

    fn name(&self) -> &str {
        "probe"
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            *self.slot.borrow_mut() = Some(ctx);
            Ok(())
        })
    }
}

fn probe_factory(slot: &Rc<RefCell<Option<Context>>>) -> Rc<dyn PluginFactory> {
    let slot = slot.clone();
    plugin_factory(move || Probe { slot: slot.clone() })
}

struct RecordingSink {
    records: Rc<RefCell<Vec<LogRecord>>>,
}

impl LogSink for RecordingSink {
    fn log(&self, record: &LogRecord) {
        self.records.borrow_mut().push(record.clone());
    }
}

/// 一棵树 + 两个探针槽（`probe` / `probe2`）+ 日志 + 解析器（子树要用同一份）。
struct Fixture {
    tree: EntryTree,
    resolver: Rc<StaticResolver>,
    probe: Rc<RefCell<Option<Context>>>,
    other: Rc<RefCell<Option<Context>>>,
    logs: Rc<RefCell<Vec<LogRecord>>>,
}

impl Fixture {
    fn new() -> Self {
        let probe = Rc::new(RefCell::new(None));
        let other = Rc::new(RefCell::new(None));
        let resolver = Rc::new(StaticResolver::new(|_dir: &Path| false));
        resolver.register("provider", plugin_factory(|| Provider));
        resolver.register("probe", probe_factory(&probe));
        resolver.register("probe2", probe_factory(&other));
        let tree = EntryTree::new(
            Context::root(),
            TreeDeps::new(resolver.clone(), "/proj/cordis.yml"),
        )
        .expect("tree");
        let logs = Rc::new(RefCell::new(Vec::new()));
        tree.ctx().install_log_sink(Rc::new(RecordingSink {
            records: logs.clone(),
        }));
        Self {
            tree,
            resolver,
            probe,
            other,
            logs,
        }
    }

    /// 建一条 entry 并把它自己的 fiber 推到稳定态（group 的子项要另调 `settle_entry`）。
    fn create(&self, value: Value) -> Rc<Entry> {
        let id = block_on(self.tree.create(opts(value), None, None)).expect("create");
        let entry = self.tree.resolve(&id).expect("entry");
        settle_entry(&entry);
        entry
    }

    /// `loader` 门面记下的 warn 消息（顺序）。
    fn warnings(&self) -> Vec<String> {
        self.logs
            .borrow()
            .iter()
            .filter(|record| record.level == LogLevel::Warn && record.name == "loader")
            .map(|record| record.message.clone())
            .collect()
    }
}

fn settle_entry(entry: &Rc<Entry>) {
    if let Some(fiber) = entry.fiber() {
        settle(&fiber);
    }
}

/// L4 / S-LD-09：`isolate: { svc: true }` 是 entry 私有 realm —— 组载体下的子项（provider + probe）
/// 落在同一枚私有标签上；另一个 isolate true 的组拿到的是另一枚；组外的上下文看不到它。
#[test]
fn isolate_true_gives_the_entry_a_private_realm() {
    let fx = Fixture::new();
    let group = fx.create(json!({
        "id": "g",
        "name": "cordis:group",
        "group": true,
        "isolate": {"demo.svc": true},
        "config": [
            {"id": "p", "name": "provider", "config": 7},
            {"id": "c", "name": "probe"}
        ]
    }));
    assert_eq!(
        group.fiber().map(|fiber| fiber.state()),
        Some(FiberState::Active)
    );
    let provider = fx.tree.resolve("p").expect("provider");
    settle_entry(&provider);
    let probe = fx.tree.resolve("c").expect("probe");
    settle_entry(&probe);
    let probe_ctx = fx.probe.borrow().clone().expect("probe ctx");

    let local = probe_ctx
        .scope_label("demo.svc")
        .expect("entry 的 isolate 表落到了 ctx 链上");
    assert_eq!(
        provider.ctx().scope_label("demo.svc"),
        Some(local),
        "provider 与 consumer 在同一枚私有标签上"
    );
    assert_eq!(probe_ctx.get(&SVC).map(|value| *value), Some(7));

    // 另一个 isolate true 的 entry：拿到的是另一枚标签（私有 realm 不共享）。
    let other_group = fx.create(json!({
        "id": "h",
        "name": "cordis:group",
        "group": true,
        "isolate": {"demo.svc": true},
        "config": [{"id": "hp", "name": "provider", "config": 9}]
    }));
    assert!(other_group.subgroup().is_some());
    let other_provider = fx.tree.resolve("hp").expect("hp");
    settle_entry(&other_provider);
    let second = other_provider
        .ctx()
        .scope_label("demo.svc")
        .expect("第二枚私有标签");
    assert_ne!(second, local, "私有 realm 是 entry 私有的");

    // 组外的上下文：链上没有覆盖（回落根作用域表），看不到私有标签上的实现。
    let outside = fx.create(json!({"id": "out", "name": "probe2"}));
    settle_entry(&outside);
    let outside_ctx = fx.other.borrow().clone().expect("outside ctx");
    assert_eq!(outside_ctx.scope_label("demo.svc"), None);
    assert_eq!(outside_ctx.get(&SVC).map(|value| *value), None);
    assert_eq!(
        fx.tree.realms().shared_count(),
        0,
        "私有 realm 不登记在共享表里"
    );
}

/// L4 / S-LD-09：`isolate: { svc: "label" }` 是跨 entry 共享的 realm；还有 entry 引用时留着，
/// 没人引用就回收（旧标签不再被解析到，下一个用同一 label 的 entry 拿到新标签）。
#[test]
fn isolate_label_shares_one_realm_across_entries_and_recycles_it() {
    let fx = Fixture::new();
    let provider = fx.create(json!({
        "id": "p",
        "name": "provider",
        "config": 5,
        "isolate": {"demo.svc": "shared"}
    }));
    let shared = provider.ctx().scope_label("demo.svc").expect("共享标签");
    assert_eq!(
        fx.tree.realms().shared_label("shared", "demo.svc"),
        Some(shared)
    );
    assert_eq!(fx.tree.realms().shared_count(), 1);

    // 第二个 entry 用同一个 label：同一枚标签，看得见 provider 提供的实现。
    let probe = fx.create(json!({
        "id": "c",
        "name": "probe",
        "isolate": {"demo.svc": "shared"}
    }));
    settle_entry(&probe);
    let probe_ctx = fx.probe.borrow().clone().expect("probe ctx");
    assert_eq!(probe_ctx.scope_label("demo.svc"), Some(shared));
    assert_eq!(probe_ctx.get(&SVC).map(|value| *value), Some(5));

    // 移除一个引用：还有别的引用 → 不回收。
    block_on(fx.tree.remove("c")).expect("remove c");
    assert_eq!(
        fx.tree.realms().shared_label("shared", "demo.svc"),
        Some(shared)
    );
    // 最后一个引用也没了 → 回收。
    block_on(fx.tree.remove("p")).expect("remove p");
    assert_eq!(
        fx.tree.realms().shared_label("shared", "demo.svc"),
        None,
        "没有 entry 引用 → realm 被收掉"
    );
    assert_eq!(fx.tree.realms().shared_count(), 0);

    // 再用同一 label：新铸造一枚标签，旧的标签不再被解析到。
    let again = fx.create(json!({
        "id": "e",
        "name": "provider",
        "config": 8,
        "isolate": {"demo.svc": "shared"}
    }));
    let recycled = again.ctx().scope_label("demo.svc").expect("新标签");
    assert_ne!(recycled, shared, "回收后重铸，不复用旧标签");
    assert_eq!(
        fx.tree.realms().shared_label("shared", "demo.svc"),
        Some(recycled)
    );
}

/// L4：换 label 文本时旧共享引用被放掉、新 label 另铸一枚（同一张表的换表路径）。
#[test]
fn changing_the_label_releases_the_old_realm() {
    let fx = Fixture::new();
    let provider = fx.create(json!({
        "id": "p",
        "name": "provider",
        "config": 1,
        "isolate": {"demo.svc": "first"}
    }));
    let first = provider.ctx().scope_label("demo.svc").expect("first");
    block_on(fx.tree.update(
        "p",
        opts(json!({"isolate": {"demo.svc": "second"}})),
        None,
        None,
    ))
    .expect("update label");
    let second = provider.ctx().scope_label("demo.svc").expect("second");
    assert_ne!(first, second);
    assert_eq!(fx.tree.realms().shared_label("first", "demo.svc"), None);
    assert_eq!(
        fx.tree.realms().shared_label("second", "demo.svc"),
        Some(second)
    );
    assert_eq!(fx.tree.realms().shared_count(), 1);
}

/// L4：`intercept` 表写进 entry 节点，按链叠层（离根近的在前），换表对已存在的 fiber 立刻可见。
#[test]
fn intercept_table_is_a_layered_config_on_the_entry_node() {
    let fx = Fixture::new();
    let probe = fx.create(json!({
        "id": "i",
        "name": "probe",
        "intercept": {"demo.svc": {"mode": "fast"}}
    }));
    settle_entry(&probe);
    let ctx = fx.probe.borrow().clone().expect("probe ctx");
    let layers = ctx.intercept_layers("demo.svc", None);
    assert_eq!(layers.len(), 1);
    assert_eq!(
        layers[0].downcast_ref::<Value>(),
        Some(&json!({"mode": "fast"})),
        "intercept 层是 Rc<serde_json::Value>"
    );

    // 父组的 intercept 层排在子项之前（离根近的在前），子项自己再叠一层。
    let group = fx.create(json!({
        "id": "g",
        "name": "cordis:group",
        "group": true,
        "intercept": {"demo.svc": {"from": "group"}},
        "config": [{"id": "child", "name": "probe2"}]
    }));
    settle_entry(&group);
    let child = fx.tree.resolve("child").expect("child");
    settle_entry(&child);
    let child_ctx = fx.other.borrow().clone().expect("child ctx");
    let inherited: Vec<Value> = child_ctx
        .intercept_layers("demo.svc", None)
        .iter()
        .map(|layer| layer.downcast_ref::<Value>().cloned().expect("json layer"))
        .collect();
    assert_eq!(inherited, vec![json!({"from": "group"})]);

    block_on(fx.tree.update(
        "child",
        opts(json!({"intercept": {"demo.svc": {"from": "child"}}})),
        None,
        None,
    ))
    .expect("update intercept");
    let stacked: Vec<Value> = child_ctx
        .intercept_layers("demo.svc", None)
        .iter()
        .map(|layer| layer.downcast_ref::<Value>().cloned().expect("json layer"))
        .collect();
    assert_eq!(
        stacked,
        vec![json!({"from": "group"}), json!({"from": "child"})],
        "换表后已存在的 fiber 立刻看见新层"
    );

    // 整表删掉（`intercept: null` 删键）：只剩父组那层。
    block_on(
        fx.tree
            .update("child", opts(json!({"intercept": null})), None, None),
    )
    .expect("clear intercept");
    let remaining: Vec<Value> = child_ctx
        .intercept_layers("demo.svc", None)
        .iter()
        .map(|layer| layer.downcast_ref::<Value>().cloned().expect("json layer"))
        .collect();
    assert_eq!(remaining, vec![json!({"from": "group"})]);
}

/// L4 / S-LD-09：换表后**已存在的 fiber 立刻看见**新表（ScopeCell 的能力），不重挂 fiber；
/// 旧标签上确有实现、标签被改时记一条 warn。
#[test]
fn swapping_isolate_tables_is_visible_to_existing_fibers() {
    let fx = Fixture::new();
    fx.create(json!({"id": "root_p", "name": "provider", "config": 1}));
    fx.create(json!({
        "id": "shared_p",
        "name": "provider",
        "config": 2,
        "isolate": {"demo.svc": "shared"}
    }));
    let probe = fx.create(json!({"id": "c", "name": "probe"}));
    settle_entry(&probe);
    let ctx = fx.probe.borrow().clone().expect("probe ctx");
    let uid = probe.fiber().expect("probe fiber").uid();
    assert_eq!(
        ctx.get(&SVC).map(|value| *value),
        Some(1),
        "默认看根作用域表"
    );
    assert!(fx.warnings().is_empty());

    // 换到共享 label：已存在的 fiber 立刻解析到另一个标签上的实现。
    block_on(fx.tree.update(
        "c",
        opts(json!({"isolate": {"demo.svc": "shared"}})),
        None,
        None,
    ))
    .expect("swap to shared");
    assert_eq!(
        probe.fiber().expect("probe fiber").uid(),
        uid,
        "换表不重挂 fiber"
    );
    let shared = ctx.scope_label("demo.svc").expect("shared label");
    assert_eq!(
        fx.tree.realms().shared_label("shared", "demo.svc"),
        Some(shared)
    );
    assert_eq!(
        ctx.get(&SVC).map(|value| *value),
        Some(2),
        "已存在的 fiber 立刻看见新表"
    );
    assert!(
        fx.warnings().is_empty(),
        "旧标签没有覆盖（None），搬运判定不适用于根回落标签 → 不告警"
    );

    // 再换到私有 realm：旧标签（共享 label）上确有实现、标签变了 → 看不到（隔离边界）+ 一条 warn。
    block_on(fx.tree.update(
        "c",
        opts(json!({"isolate": {"demo.svc": true}})),
        None,
        None,
    ))
    .expect("swap to local");
    let local = ctx.scope_label("demo.svc").expect("local label");
    assert_ne!(local, shared);
    assert_eq!(ctx.get(&SVC).map(|value| *value), None);
    assert_eq!(
        fx.warnings(),
        vec!["expected service demo.svc to be implemented".to_owned()]
    );
}

/// S-LD-09：**没人 provide 过的服务不告警**（上游 `isolate.ts:110-117` 在 `!impl` 时直接
/// `continue`）—— 首次建表不告警，之后把标签改到别的 label 也不告警（旧标签上压根没有实现）。
#[test]
fn rebinding_a_label_without_any_implementation_does_not_warn() {
    let fx = Fixture::new();
    let ghost = fx.create(json!({
        "id": "ghost",
        "name": "probe2",
        "isolate": {"ghost.svc": true}
    }));
    settle_entry(&ghost);
    assert!(
        fx.warnings().is_empty(),
        "首次建表不告警：entry 自己的插件紧接着在 init 里启动"
    );
    let local = ghost.ctx().scope_label("ghost.svc").expect("local label");
    block_on(fx.tree.update(
        "ghost",
        opts(json!({"isolate": {"ghost.svc": "shared-ghost"}})),
        None,
        None,
    ))
    .expect("swap label");
    let shared = ghost.ctx().scope_label("ghost.svc").expect("shared label");
    assert_ne!(shared, local, "标签确实换了（不是被「没变」跳过）");
    assert!(
        fx.warnings().is_empty(),
        "没人 provide 过 ghost.svc → 旧标签上没有实现 → 不告警"
    );
}

/// S-LD-09：**旧标签上确有实现、标签被改 → warn**（那份实现钉在旧标签上，当前实现搬不走）。
#[test]
fn rebinding_a_label_with_a_live_implementation_warns() {
    let fx = Fixture::new();
    let live = fx.create(json!({
        "id": "live",
        "name": "provider",
        "config": 4,
        "isolate": {"demo.svc": "realm-a"}
    }));
    settle_entry(&live);
    let first = live.ctx().scope_label("demo.svc").expect("realm-a label");
    assert_eq!(live.ctx().get(&SVC).map(|value| *value), Some(4));
    assert!(fx.warnings().is_empty());

    block_on(fx.tree.update(
        "live",
        opts(json!({"isolate": {"demo.svc": "realm-b"}})),
        None,
        None,
    ))
    .expect("swap label");
    let second = live.ctx().scope_label("demo.svc").expect("realm-b label");
    assert_ne!(first, second);
    assert_eq!(
        fx.warnings(),
        vec!["expected service demo.svc to be implemented".to_owned()],
        "旧标签上确有实现（钉在旧标签上搬不走）→ 一条 warn"
    );
    // 实现还在旧标签上：新标签上读不到（要它落到新标签上得等 L3 的重挂）。
    assert_eq!(live.ctx().get(&SVC).map(|value| *value), None);
}

/// L4 / S-LD-09：跨树移动（父树 → 子树）时 realm 归属跟到目标树 —— 子树与父树本来就是同一张
/// 共享 realm 登记表，标签不变、共享关系保持，移除时引用还回同一张表。
#[test]
fn moving_an_entry_across_trees_keeps_its_shared_realm() {
    let fx = Fixture::new();
    let inner = fx.create(json!({"id": "inner", "name": "probe2"}));
    let subtree = EntryTree::new(
        inner.ctx(),
        TreeDeps::new(fx.resolver.clone(), "/proj/rows.yml"),
    )
    .expect("subtree");
    assert!(
        Rc::ptr_eq(&fx.tree.realms(), &subtree.realms()),
        "子树从父树继承同一张共享 realm 登记表"
    );

    let full_id = block_on(subtree.create(
        opts(json!({
            "id": "sp",
            "name": "provider",
            "config": 3,
            "isolate": {"demo.svc": "shared"}
        })),
        None,
        None,
    ))
    .expect("create in subtree");
    assert_eq!(full_id, "inner:sp", "子树里的 entry 完整 id 带父树路径");
    let sp = subtree.resolve("sp").expect("sp");
    settle_entry(&sp);
    let shared = sp.ctx().scope_label("demo.svc").expect("shared label");
    assert_eq!(
        subtree.realms().shared_label("shared", "demo.svc"),
        Some(shared)
    );

    // 父树里的同 label entry：拿到同一枚标签，看得见子树里 provider 的实现。
    let rp = fx.create(json!({
        "id": "rp",
        "name": "probe",
        "isolate": {"demo.svc": "shared"}
    }));
    let ctx = fx.probe.borrow().clone().expect("probe ctx");
    assert_eq!(ctx.scope_label("demo.svc"), Some(shared));
    assert_eq!(ctx.get(&SVC).map(|value| *value), Some(3));

    // 把 rp 移进子树的根组（跨树移动）：归属跟到目标树，标签不变、共享关系保持。
    block_on(fx.tree.update(
        "rp",
        opts(json!({})),
        Some(TargetGroup::Entry("inner")),
        None,
    ))
    .expect("cross-tree move");
    assert!(fx.tree.resolve("rp").is_err());
    let moved = subtree.resolve("rp").expect("moved entry");
    assert!(Rc::ptr_eq(&moved, &rp));
    assert_eq!(moved.ctx().scope_label("demo.svc"), Some(shared));
    assert_eq!(
        subtree.realms().shared_label("shared", "demo.svc"),
        Some(shared)
    );
    assert_eq!(
        ctx.get(&SVC).map(|value| *value),
        Some(3),
        "搬进子树的 probe 仍看得见同 label 上的实现"
    );
    assert!(fx.warnings().is_empty(), "标签没变 → 没有搬运判定");

    // 引用跟着 entry 走：移掉一个还剩一个，最后一个移掉才回收。
    block_on(subtree.remove("rp")).expect("remove rp");
    assert_eq!(
        subtree.realms().shared_label("shared", "demo.svc"),
        Some(shared)
    );
    block_on(subtree.remove("sp")).expect("remove sp");
    assert_eq!(subtree.realms().shared_label("shared", "demo.svc"), None);
    assert_eq!(fx.tree.realms().shared_count(), 0);
}
