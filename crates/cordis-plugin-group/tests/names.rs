//! 名字等价（group）：按注册名 `group` 装上与按内置名 `cordis:group` 装上，同一份配置得到同一棵树。
//!
//! 判定三项逐项相等（M3 方案 §2.1 工作项 1 / §5.4 / D-M3-02）：
//! - 树形状（entry 集合、父子关系、group / disabled、fiber 名字与状态）；
//! - 配置生效值（entry 的 `options.config` 与 fiber 的 `config_effective`）；
//! - 子项装载次数（`child` 插件 apply 的次数）。
//!
//! 另有一条源码断言：薄壳的 `factory()` 转发 `cordis_loader::group::group_factory()`（同一份实现）。

use std::cell::Cell;
use std::future::Future;
use std::path::Path;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::{Context, CordisError, LocalBoxFuture, Plugin};
use cordis_loader::entry::EntryOptions;
use cordis_loader::resolve::{plugin_factory, PluginFactory, StaticResolver};
use cordis_loader::tree::{EntryTree, TreeDeps};
use cordis_loader::value::ConfigValue;
use serde_json::{json, Value};

use cordis_plugin_group::{factory, NAME};

const CHILD: &str = "child";
const BUILTIN: &str = "cordis:group";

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

/// 计数的子插件：每次 `apply` 记一次装载。
struct Counted {
    applies: Rc<Cell<usize>>,
}

impl Plugin for Counted {
    type Config = Value;

    fn name(&self) -> &str {
        CHILD
    }

    fn apply(
        self: Rc<Self>,
        _ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        self.applies.set(self.applies.get() + 1);
        Box::pin(async { Ok(()) })
    }
}

/// 一条 entry 的可比形状（不含 fiber uid 这种每次运行都不同的身份）。
#[derive(Debug, PartialEq)]
struct Row {
    id: String,
    name: String,
    group: bool,
    disabled: bool,
    parent: Option<String>,
    options_config: Option<Value>,
    effective_config: Option<Value>,
    fiber_name: Option<String>,
    fiber_state: Option<String>,
    error: Option<String>,
}

/// 两份树共用的一份配置：只有最外层 entry 的 `name` 换成要测的那个名字；内层组固定写内置名，
/// 这样两份树的 `config` 逐字相同（比较的是「装法」，不是「配置」）。
fn config_for(carrier: &str) -> Value {
    json!({
        "id": "root",
        "name": carrier,
        "group": true,
        "config": [
            {"id": "a", "name": CHILD, "config": {"value": 1}},
            {"id": "b", "name": CHILD, "config": {"value": 2}},
            {
                "id": "nested",
                "name": BUILTIN,
                "group": true,
                "config": [{"id": "c", "name": CHILD, "config": {"value": 3}}]
            }
        ]
    })
}

fn settle_all(tree: &EntryTree) {
    for _ in 0..4 {
        for entry in tree.entries() {
            if let Some(fiber) = entry.fiber() {
                block_on(fiber.await_settled())
                    .unwrap_or_else(|error| panic!("entry {} failed: {error}", entry.id()));
            }
        }
    }
}

fn snapshot(tree: &EntryTree) -> Vec<Row> {
    tree.entries()
        .into_iter()
        .map(|entry| {
            let options = entry.options();
            let raw_name = options.name().unwrap_or_default().to_owned();
            // 注册名在快照里归一到内置名：正是要证明「同一个载体」。
            let name = if raw_name == NAME {
                BUILTIN.to_owned()
            } else {
                raw_name
            };
            let fiber = entry.fiber();
            Row {
                id: entry.id(),
                name,
                group: options.group(),
                disabled: entry.disabled(),
                parent: entry.parent().owner_entry().map(|owner| owner.id()),
                options_config: options.config().map(ConfigValue::to_json),
                effective_config: fiber.as_ref().and_then(|fiber| fiber.config_effective()),
                fiber_name: fiber.as_ref().map(|fiber| fiber.name().to_owned()),
                fiber_state: fiber.as_ref().map(|fiber| format!("{:?}", fiber.state())),
                error: entry.error(),
            }
        })
        .collect()
}

/// 按 `carrier` 这个名字装一棵树（`group` 走宿主解析器注册、`cordis:group` 走内置名），
/// 返回可比形状与子项装载次数。
fn build(carrier: &str) -> (Vec<Row>, usize) {
    let applied = Rc::new(Cell::new(0));
    let resolver = Rc::new(StaticResolver::new(|_dir: &Path| false));
    let slot = applied.clone();
    let child_factory: Rc<dyn PluginFactory> = plugin_factory(move || Counted {
        applies: slot.clone(),
    });
    resolver.register(CHILD, child_factory);
    if carrier == NAME {
        resolver.register(NAME, factory());
    }
    let tree = EntryTree::new(Context::root(), TreeDeps::new(resolver, "/proj/cordis.yml"))
        .expect("entry tree");
    let id = block_on(tree.create(EntryOptions::from_json(&config_for(carrier)), None, None))
        .expect("create the group entry");
    assert_eq!(id, "root");
    settle_all(&tree);
    (snapshot(&tree), applied.get())
}

/// 名字等价（group）：注册名 `group` 与内置名 `cordis:group` 在树形状 / 配置生效值 /
/// 子项装载次数三项上逐项相等。
#[test]
fn group_registered_name_matches_the_cordis_group_builtin() {
    let (registered_rows, registered_applies) = build(NAME);
    let (builtin_rows, builtin_applies) = build(BUILTIN);

    assert_eq!(registered_rows.len(), 5, "root / a / b / nested / c");
    assert_eq!(registered_applies, 3, "三个子项各 apply 一次（a / b / c）");
    assert_eq!(builtin_applies, registered_applies, "子项装载次数逐项相等");
    assert_eq!(
        registered_rows, builtin_rows,
        "树形状 / 配置生效值 / fiber 状态逐项相等"
    );

    let root = registered_rows
        .iter()
        .find(|row| row.id == "root")
        .expect("root row");
    assert_eq!(root.name, BUILTIN, "注册名在快照里归一到内置名");
    assert_eq!(
        root.fiber_name.as_deref(),
        Some(BUILTIN),
        "按注册名装上的载体就是内置名那个载体"
    );
    assert_eq!(root.fiber_state.as_deref(), Some("Active"));
    assert_eq!(
        root.options_config,
        Some(json!([
            {"id": "a", "name": CHILD, "config": {"value": 1}},
            {"id": "b", "name": CHILD, "config": {"value": 2}},
            {
                "id": "nested",
                "name": BUILTIN,
                "group": true,
                "config": [{"id": "c", "name": CHILD, "config": {"value": 3}}]
            }
        ])),
        "配置生效值"
    );
}

/// 同一份实现：薄壳只转发 loader 的既有工厂，不另写装配逻辑。
#[test]
fn group_factory_forwards_the_loader_factory() {
    assert_eq!(NAME, "group");
    let source = include_str!("../src/lib.rs");
    // 只看 `fn factory` 之后的实现体：doc 注释里出现带括号的转发路径也不算数。
    let after_factory = source
        .split_once("fn factory")
        .map(|(_, body)| body)
        .expect("lib.rs 里应有 fn factory 定义");
    assert!(
        after_factory.contains("cordis_loader::group::group_factory()"),
        "factory() 必须转发 cordis_loader::group::group_factory()（同一份实现，不另写装配逻辑）"
    );
}
