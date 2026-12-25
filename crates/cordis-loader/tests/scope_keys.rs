//! M5 / L4-B1：Loader entry 的 isolate / intercept 键按字面（契约 §1 第 7 条；`docs/parity.md` §9「M5 · 服务名口径」）。
//!
//! 用例名 `l4_b1_entry_scope_keys_are_compared_literally` 由编号门按前缀 `l4_b1_` 认领。
//! 两条 entry 各提供一份服务（a.b / a:b）：带 `isolate: { "a.b": true }` 的 entry 只 scope 自己那一份
//! a.b，a:b 照旧按根标签解析；`intercept` 表的键同样按字面（a.b 的层不掺到 a:b 上）；共享 label 的
//! realm 表也按字面挂在原样键名下。

use std::cell::RefCell;
use std::future::Future;
use std::path::Path;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::{Context, CordisError, LocalBoxFuture, Plugin, ServiceKey};
use cordis_loader::entry::{Entry, EntryOptions};
use cordis_loader::resolve::{plugin_factory, StaticResolver};
use cordis_loader::tree::{EntryTree, TreeDeps};
use serde_json::{json, Value};

const DOTTED: ServiceKey<u32> = ServiceKey::new("a.b");
const COLON: ServiceKey<u32> = ServiceKey::new("a:b");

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

/// 把一条 entry 自己的 fiber 推到稳定态。
fn settle_entry(entry: &Rc<Entry>) {
    if let Some(fiber) = entry.fiber() {
        block_on(fiber.await_settled()).expect("fiber should settle without an error");
    }
}

/// 提供一个固定名字的服务：值取 entry 的 `config`（数字）。
struct Provider {
    key: &'static str,
}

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
            let value = config.as_u64().expect("fixture config 必须是数字") as u32;
            let key: ServiceKey<u32> = ServiceKey::new(self.key);
            ctx.provide(key, Rc::new(value))?;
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

struct Fixture {
    tree: EntryTree,
    slot: Rc<RefCell<Option<Context>>>,
}

impl Fixture {
    fn new() -> Self {
        let slot = Rc::new(RefCell::new(None));
        let resolver = Rc::new(StaticResolver::new(|_dir: &Path| false));
        resolver.register("provider-dot", plugin_factory(|| Provider { key: "a.b" }));
        resolver.register("provider-colon", plugin_factory(|| Provider { key: "a:b" }));
        let slot_in = slot.clone();
        resolver.register(
            "probe",
            plugin_factory(move || Probe {
                slot: slot_in.clone(),
            }),
        );
        let tree = EntryTree::new(Context::root(), TreeDeps::new(resolver, "/proj/cordis.yml"))
            .expect("tree");
        Self { tree, slot }
    }

    /// 建一条 entry 并把它自己的 fiber 推到稳定态。
    fn create(&self, value: Value) -> Rc<Entry> {
        let id = block_on(self.tree.create(opts(value), None, None)).expect("create");
        let entry = self.tree.resolve(&id).expect("entry");
        settle_entry(&entry);
        entry
    }

    /// 最近一条 probe entry 的上下文。
    fn probe_ctx(&self) -> Context {
        self.slot.borrow().clone().expect("probe ctx")
    }
}

#[test]
fn l4_b1_entry_scope_keys_are_compared_literally() {
    let fx = Fixture::new();

    // 两条 entry 各提供一份服务：a.b 在 entry 私有的 isolate 上，a:b 在根标签上。
    let dotted = fx.create(json!({
        "id": "pd",
        "name": "provider-dot",
        "config": 1,
        "isolate": {"a.b": true}
    }));
    let dot_label = dotted
        .ctx()
        .scope_label("a.b")
        .expect("a.b 有 entry 私有标签");
    assert_eq!(
        dotted.ctx().scope_label("a:b"),
        None,
        "isolate 表的键按字面：a.b 的表项不覆盖 a:b"
    );
    assert_eq!(
        fx.tree.realms().shared_count(),
        0,
        "私有 realm 不登记在共享表里"
    );

    let colon = fx.create(json!({
        "id": "pc",
        "name": "provider-colon",
        "config": 2
    }));
    assert_eq!(
        colon.ctx().scope_label("a:b"),
        None,
        "没写 isolate 表就没有标签"
    );

    // probe：自己的 a.b 私有 realm + 一条只给 a.b 的 intercept 层。
    let _probe = fx.create(json!({
        "id": "pr",
        "name": "probe",
        "isolate": {"a.b": true},
        "intercept": {"a.b": {"mode": "dot"}}
    }));
    let probe_ctx = fx.probe_ctx();
    let probe_label = probe_ctx.scope_label("a.b").expect("probe 自己的 a.b 标签");
    assert_ne!(
        probe_label, dot_label,
        "两条 entry 的 a.b 私有 realm 不共享"
    );
    assert_eq!(
        probe_ctx.scope_label("a:b"),
        None,
        "a.b 的 isolate 表项不覆盖 a:b"
    );
    assert_eq!(
        probe_ctx.get(&DOTTED).map(|value| *value),
        None,
        "a.b 在 probe 的私有 realm 上没人提供（看不到 provider-dot 那份）"
    );
    assert_eq!(
        probe_ctx.get(&COLON).map(|value| *value),
        Some(2),
        "a:b 照旧按根标签解析到 provider-colon 那一份"
    );

    let layers = probe_ctx.intercept_layers("a.b", None);
    assert_eq!(layers.len(), 1);
    assert_eq!(
        layers[0].downcast_ref::<Value>(),
        Some(&json!({"mode": "dot"})),
        "intercept 层按原样键名挂上"
    );
    assert!(
        probe_ctx.intercept_layers("a:b", None).is_empty(),
        "a.b 的 intercept 层不掺到 a:b 上"
    );

    // 反方向：isolate 表的键写 a:b 时只 scope a:b，不碰 a.b。
    let _colon_scoped = fx.create(json!({
        "id": "cs",
        "name": "probe",
        "isolate": {"a:b": true}
    }));
    let scoped_ctx = fx.probe_ctx();
    assert!(
        scoped_ctx.scope_label("a:b").is_some(),
        "a:b 有自己的私有标签"
    );
    assert_eq!(scoped_ctx.scope_label("a.b"), None, "a:b 的表项不覆盖 a.b");
    assert_eq!(
        scoped_ctx.get(&COLON).map(|value| *value),
        None,
        "a:b 换了标签：看不见根标签上的实现"
    );
    assert_eq!(scoped_ctx.get(&DOTTED).map(|value| *value), None);

    // 共享 label 的 realm 表也按字面：a.b 的条目挂在 a.b 名下，不在 a:b 名下。
    let _shared = fx.create(json!({
        "id": "sh",
        "name": "probe",
        "isolate": {"a.b": "shared"}
    }));
    let shared_ctx = fx.probe_ctx();
    let shared = shared_ctx.scope_label("a.b").expect("shared 标签");
    assert_eq!(fx.tree.realms().shared_label("shared", "a.b"), Some(shared));
    assert_eq!(
        fx.tree.realms().shared_label("shared", "a:b"),
        None,
        "共享表也按字面：a.b 的条目不在 a:b 名下"
    );
}
