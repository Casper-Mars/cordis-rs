//! 名字等价（include）：按注册名 `include` 与按内置名 `cordis:include` 读同一份文件，得到同一棵树。
//!
//! 判定三项逐项相等（M3 方案 §2.1 工作项 1 / §5.4 / D-M3-02）：
//! - 树形状（entry 集合、父子关系、group / disabled、fiber 名字与状态）；
//! - 配置生效值（entry 的 `options.config` 与 fiber 的 `config_effective`）；
//! - 子项装载次数（`child` 插件 apply 的次数）。
//!
//! 两个 fixture 的 `base_url`、主文件与嵌套 include 文件逐字相同，只有最外层 entry 的 `name`
//! 换成要测的那个名字。另有一条源码断言：薄壳的 `factory()` 转发
//! `cordis_loader::include::include_factory()`（同一份实现）。

use std::cell::Cell;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::{Context, CordisError, LocalBoxFuture, Plugin};
use cordis_loader::entry::EntryOptions;
use cordis_loader::fs::MemoryFileStore;
use cordis_loader::loader::{Loader, LoaderPlugin, LOADER_KEY};
use cordis_loader::resolve::{plugin_factory, PluginFactory, StaticResolver};
use cordis_loader::tree::EntryTree;
use cordis_loader::value::ConfigValue;
use serde_json::{json, Value};

use cordis_plugin_include::{factory, NAME};

const CHILD: &str = "child";
const BUILTIN: &str = "cordis:include";

/// 主 include 文件（两个 fixture 读到的是逐字相同的这一份）。
const MAIN: &str = "\
- id: a
  name: child
  config:
    value: 1
- id: b
  name: child
  config:
    value: 2
- id: nested
  name: cordis:include
  config:
    path: ./nested.yaml
";

/// 嵌套 include 读的文件（路径相对嵌套 include 文件自身）。
const NESTED: &str = "\
- id: c
  name: child
  config:
    value: 3
";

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

/// 一份装好 Loader 的 fixture：`register_include` 决定要不要把 `include` 注册进宿主解析器。
struct Fixture {
    _ctx: Context,
    store: Rc<MemoryFileStore>,
    loader: Rc<Loader>,
}

impl Fixture {
    fn new(register_include: bool, applied: Rc<Cell<usize>>) -> Self {
        let ctx = Context::root();
        let store = Rc::new(MemoryFileStore::new());
        let resolver = Rc::new(StaticResolver::new(|_dir: &Path| false));
        let slot = applied;
        let child_factory: Rc<dyn PluginFactory> = plugin_factory(move || Counted {
            applies: slot.clone(),
        });
        resolver.register(CHILD, child_factory);
        if register_include {
            resolver.register(NAME, factory());
        }
        let fiber = ctx
            .plugin(
                LoaderPlugin::new(store.clone(), resolver),
                json!({"base_url": "/proj/cordis.yml"}),
            )
            .expect("mount the loader");
        block_on(fiber.await_settled()).expect("loader should be active");
        let loader = ctx.get(&LOADER_KEY).expect("loader service");
        Self {
            _ctx: ctx,
            store,
            loader,
        }
    }

    fn file(&self, path: &str, content: &str) {
        self.store.set_file(PathBuf::from(path), content);
    }

    /// 建一条最外层 include entry（`name` 走 `carrier`）、推到稳定态，返回可比形状。
    fn create_and_snapshot(&self, carrier: &str) -> Vec<Row> {
        let tree = self.loader.entry_tree().clone();
        let id = block_on(tree.create(
            EntryOptions::from_json(&json!({
                "id": "incl",
                "name": carrier,
                "config": {"path": "./main.yaml"}
            })),
            None,
            None,
        ))
        .expect("create the include entry");
        assert_eq!(id, "incl");
        for _ in 0..6 {
            for entry in tree.entries() {
                if let Some(fiber) = entry.fiber() {
                    block_on(fiber.await_settled())
                        .unwrap_or_else(|error| panic!("entry {} failed: {error}", entry.id()));
                }
            }
            block_on(self.loader.await_ready());
        }
        snapshot(&tree)
    }
}

/// 名字等价（include）：注册名 `include` 与内置名 `cordis:include` 读同一份文件，在树形状 /
/// 配置生效值 / 子项装载次数三项上逐项相等。
#[test]
fn include_registered_name_matches_the_cordis_include_builtin() {
    let registered_applies = Rc::new(Cell::new(0));
    let registered = Fixture::new(true, registered_applies.clone());
    registered.file("/proj/main.yaml", MAIN);
    registered.file("/proj/nested.yaml", NESTED);
    let registered_rows = registered.create_and_snapshot(NAME);

    let builtin_applies = Rc::new(Cell::new(0));
    let builtin = Fixture::new(false, builtin_applies.clone());
    builtin.file("/proj/main.yaml", MAIN);
    builtin.file("/proj/nested.yaml", NESTED);
    let builtin_rows = builtin.create_and_snapshot(BUILTIN);

    assert_eq!(registered_rows.len(), 5, "incl / a / b / nested / c");
    assert_eq!(
        registered_applies.get(),
        3,
        "三个子项各 apply 一次（a / b / c）"
    );
    assert_eq!(
        builtin_applies.get(),
        registered_applies.get(),
        "子项装载次数逐项相等"
    );
    assert_eq!(
        registered_rows, builtin_rows,
        "树形状 / 配置生效值 / fiber 状态逐项相等"
    );

    let root = registered_rows
        .iter()
        .find(|row| row.id == "incl")
        .expect("root row");
    assert_eq!(root.name, BUILTIN, "注册名在快照里归一到内置名");
    assert_eq!(
        root.fiber_name.as_deref(),
        Some(BUILTIN),
        "按注册名装上的载体就是内置名那个载体"
    );
    assert_eq!(root.fiber_state.as_deref(), Some("Active"));
    assert_eq!(root.options_config, Some(json!({"path": "./main.yaml"})));

    let child = registered_rows
        .iter()
        .find(|row| row.id == "incl:nested:c")
        .expect("nested child row");
    assert_eq!(child.parent.as_deref(), Some("incl:nested"));
    assert_eq!(child.options_config, Some(json!({"value": 3})));
    assert_eq!(child.effective_config, Some(json!({"value": 3})));
}

/// 同一份实现：薄壳只转发 loader 的既有工厂，不另写装配逻辑。
#[test]
fn include_factory_forwards_the_loader_factory() {
    assert_eq!(NAME, "include");
    let source = include_str!("../src/lib.rs");
    // 只看 `fn factory` 之后的实现体：doc 注释里出现带括号的转发路径也不算数。
    let after_factory = source
        .split_once("fn factory")
        .map(|(_, body)| body)
        .expect("lib.rs 里应有 fn factory 定义");
    assert!(
        after_factory.contains("cordis_loader::include::include_factory()"),
        "factory() 必须转发 cordis_loader::include::include_factory()（同一份实现，不另写装配逻辑）"
    );
}
