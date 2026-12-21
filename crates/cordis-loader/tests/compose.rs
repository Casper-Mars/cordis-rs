//! 组合导出（API-27；L13 / AC-12 / AC-13；方案 §1.3.2 / §6.1 / §6.5 / §8.5；D-M3-12 / D-M3-13）。
//!
//! 覆盖：
//!
//! - **L13-B1**（`l13_b1_compose_reuses_the_single_patch_algorithm`）：组合导出走 M2 已交付的同一批
//!   函数（解析 / 校验 / `apply_patches` / id 分配），不出现第二份 patch 层叠实现；
//! - **L13-B2 / AC-12**（`l13_b2_composition_matches_the_mounted_tree`）：同一份根配置，一边
//!   `compose_entry`、一边真装配（`tree.create` → `tree.entries()`），按 id 建表逐项比
//!   `(id, name, config, disabled)`；三种形状各在表里：patch 插入的行、include 里的行、group 子行；
//! - **L13-B3 / AC-13**（`l13_b3_expression_is_rejected_with_a_location`）：`!!js` 返回 `Err`
//!   （`config.expression_unsupported` + 文件与 1 基行列），**不返回** `Composition`；
//! - 环（`loader.compose_cycle`）、只读（只调 `FileStore::read`）、幂等、失败路径表与输出形状。

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::{Context, CordisError, ErrorCode, LocalBoxFuture, Plugin};
use cordis_loader::compose::{compose_entry, Composition, EmbedKey, EntryOrigin};
use cordis_loader::entry::EntryOptions;
use cordis_loader::fs::{FileError, FileStore, MemoryFileStore, WriteOutcome};
use cordis_loader::loader::{LoaderPlugin, LOADER_KEY};
use cordis_loader::resolve::{plugin_factory, PluginFactory, StaticResolver};
use cordis_loader::tree::EntryTree;
use cordis_loader::value::ConfigValue;
use serde_json::{json, Value};

/// 根配置文件（根 include 行解析到的文件）。
const ROOT_FILE: &str = "/proj/cordis.yml";
/// 被嵌套 include 的文件。
const SUB_FILE: &str = "/proj/sub.yml";
/// 被一条 **disabled 的 include 行**指着的文件（挂载侧不读它、导出也不读它）。
const OFF_FILE: &str = "/proj/off.yml";

/// 根配置文件的内容：一条插件行（带 isolate）、一个 group（两条子行，一条 disabled）、一个
/// **被 disable 的 group**（一条子行：沿父链算 disabled 那一支）、一条嵌套 include 行（带两行
/// patch：覆盖 + 往 group 里插一行）。
fn root_file() -> String {
    [
        "- id: demo",
        "  name: ./demo-plugin",
        "  config:",
        "    value: 1",
        "  isolate:",
        "    demoRealm: true",
        "- id: grp",
        "  name: cordis:group",
        "  group: true",
        "  config:",
        "    - id: inner",
        "      name: ./demo-plugin",
        "      config:",
        "        value: 2",
        "    - id: off",
        "      name: ./demo-plugin",
        "      disabled: true",
        "      config:",
        "        value: 3",
        "- id: offgrp",
        "  name: cordis:group",
        "  group: true",
        "  disabled: true",
        "  config:",
        "    - id: offchild",
        "      name: ./demo-plugin",
        "      config:",
        "        value: 4",
        "- id: offinc",
        "  name: cordis:include",
        "  disabled: true",
        "  config:",
        "    path: ./off.yml",
        "    patches:",
        "      - id: ghost-in-off",
        "        config:",
        "          value: 99",
        "- id: child",
        "  name: cordis:include",
        "  config:",
        "    path: ./sub.yml",
        "    patches:",
        "      - id: sub-a",
        "        config:",
        "          value: 20",
        "      - id: sub-grp",
        "        insert:",
        "          - id: added",
        "            name: ./demo-plugin",
        "            config:",
        "              value: 30",
        "",
    ]
    .join("\n")
}

/// 嵌套 include 的文件：一行插件 + 一个 group（一条子行）。
fn sub_file() -> String {
    [
        "- id: sub-a",
        "  name: ./demo-plugin",
        "  config:",
        "    value: 10",
        "- id: sub-grp",
        "  name: cordis:group",
        "  group: true",
        "  config:",
        "    - id: sub-inner",
        "      name: ./demo-plugin",
        "      config:",
        "        value: 11",
        "",
    ]
    .join("\n")
}

/// disabled 的 include 行指着的文件：挂载侧不读它（载体插件不被装配），导出也不该读。
fn off_file() -> String {
    [
        "- id: off-leaf",
        "  name: ./demo-plugin",
        "  config:",
        "    value: 5",
        "- id: off-grp",
        "  name: cordis:group",
        "  group: true",
        "  config:",
        "    - id: off-grp-inner",
        "      name: ./demo-plugin",
        "",
    ]
    .join("\n")
}

/// 根 entry 的选项：一条 `cordis:include` 行 + 两行 patch（覆盖 `demo` 的 `config`、往
/// `grp` 里插一行）。
fn root_options() -> Value {
    json!({
        "id": "loader",
        "name": "cordis:include",
        "config": {
            "path": "./cordis.yml",
            "patches": [
                {"id": "demo", "config": {"value": 100}},
                {
                    "id": "grp",
                    "insert": [
                        {"id": "added-top", "name": "./demo-plugin", "config": {"value": 40}}
                    ]
                }
            ]
        }
    })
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

/// 名字就是它自己的空插件（挂载侧只要 fiber 起得来）。
struct EchoPlugin {
    name: &'static str,
}

impl Plugin for EchoPlugin {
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

fn echo() -> Rc<dyn PluginFactory> {
    plugin_factory(|| EchoPlugin { name: "echo" })
}

/// 真装配用的最小宿主：只有 Loader 插件 + 注入的 store / resolver（**不**碰 compose）。
struct Fixture {
    ctx: Context,
    store: Rc<MemoryFileStore>,
    resolver: Rc<StaticResolver>,
}

impl Fixture {
    fn new(base_url: &str) -> Self {
        let ctx = Context::root();
        let store = Rc::new(MemoryFileStore::new());
        let resolver = Rc::new(StaticResolver::new(|_dir: &Path| false));
        let fiber = ctx
            .plugin(
                LoaderPlugin::new(store.clone(), resolver.clone()),
                json!({"base_url": base_url}),
            )
            .expect("mount the loader");
        block_on(fiber.await_settled()).expect("loader should be active");
        Self {
            ctx,
            store,
            resolver,
        }
    }

    fn file(&self, path: &str, content: &str) {
        self.store.set_file(PathBuf::from(path), content);
    }

    fn register(&self, name: &str) {
        self.resolver.register(name, echo());
    }

    /// 挂载根 entry 并推到稳定态，返回树。
    fn mount(&self, options: &Value) -> EntryTree {
        let loader = self.ctx.get(&LOADER_KEY).expect("loader service");
        let tree = loader.entry_tree().clone();
        block_on(tree.create(EntryOptions::from_json(options), None, None))
            .expect("create the root entry");
        for entry in tree.entries() {
            if let Some(fiber) = entry.fiber() {
                block_on(fiber.await_settled()).expect("every mounted fiber settles");
            }
        }
        block_on(loader.await_ready());
        tree
    }
}

/// 一个把 `read` / `write` 都记下来的 store：断言组合导出「只读、只读文件、不写」。
struct RecordingStore {
    inner: MemoryFileStore,
    reads: RefCell<Vec<PathBuf>>,
    writes: Cell<usize>,
}

impl RecordingStore {
    fn new() -> Self {
        Self {
            inner: MemoryFileStore::new(),
            reads: RefCell::new(Vec::new()),
            writes: Cell::new(0),
        }
    }

    fn file(&self, path: &str, content: &str) {
        self.inner.set_file(PathBuf::from(path), content);
    }
}

impl FileStore for RecordingStore {
    fn read(&self, path: &Path) -> Result<String, FileError> {
        self.reads.borrow_mut().push(path.to_path_buf());
        self.inner.read(path)
    }

    fn write(
        &self,
        path: &Path,
        content: &str,
        expected: Option<&str>,
    ) -> Result<WriteOutcome, FileError> {
        self.writes.set(self.writes.get() + 1);
        self.inner.write(path, content, expected)
    }
}

fn with_fixture_files(store: &MemoryFileStore) {
    store.set_file(PathBuf::from(ROOT_FILE), root_file());
    store.set_file(PathBuf::from(SUB_FILE), sub_file());
    store.set_file(PathBuf::from(OFF_FILE), off_file());
}

fn compose_fixture() -> (MemoryFileStore, Composition) {
    let store = MemoryFileStore::new();
    with_fixture_files(&store);
    let composition = compose_entry(
        &store,
        Path::new(ROOT_FILE),
        &EntryOptions::from_json(&root_options()),
    )
    .expect("compose");
    (store, composition)
}

fn row<'a>(composition: &'a Composition, id: &str) -> &'a cordis_loader::compose::ComposedEntry {
    composition
        .entries
        .iter()
        .find(|entry| entry.id == id)
        .unwrap_or_else(|| panic!("no composed row with id {id}"))
}

fn config<'a>(composition: &'a Composition, id: &str) -> &'a ConfigValue {
    row(composition, id)
        .config
        .as_ref()
        .unwrap_or_else(|| panic!("row {id} has no config"))
}

// ---------------------------------------------------------------------------
// L13-B1：组合算法只有一份（复用 M2 的函数，不写第二份 patch 层叠）
// ---------------------------------------------------------------------------

const COMPOSE_SOURCE: &str = include_str!("../src/compose.rs");
const PATCH_SOURCE: &str = include_str!("../src/patch.rs");
const INCLUDE_SOURCE: &str = include_str!("../src/include.rs");

/// L13-B1（方案 §10.1 的 `l13_b1_compose_reuses_the_single_patch_algorithm`）：组合导出走 M2 已交付的
/// 同一批函数 —— 解析（`parse_entry_file`，与 Include 读链共用一份外壳）/ 校验（`validate_options`）/
/// patch 层叠（`apply_patches`）/ id 分配（`ensure_ids` / `ensure_insert_ids`），
/// **没有第二份 patch 层叠实现**。
#[test]
fn l13_b1_compose_reuses_the_single_patch_algorithm() {
    // 1. 调用面：compose 调的是 M2 那四个函数（不是自己的实现）。
    for needle in [
        "apply_patches(&data, &mut patches, &warn)",
        "parse_entry_file(&filename, &content)",
        "validate_options(row, true)",
        "ensure_insert_ids(&mut patches",
        "ensure_ids(&mut data",
        "group_children(",
        "IncludeConfig::validate(",
    ] {
        assert!(
            COMPOSE_SOURCE.contains(needle),
            "compose.rs 应复用 M2 的 {needle}"
        );
    }
    // 2. 一处实现：compose 里没有任何 patch 层叠的定义，只有调用。
    assert!(
        !COMPOSE_SOURCE.contains("fn apply_patches"),
        "compose.rs 不得出现第二份 apply_patches"
    );
    assert!(
        !COMPOSE_SOURCE.contains("fn apply_entry_patches"),
        "compose.rs 不得出现第二份 apply_entry_patches"
    );
    assert_eq!(
        PATCH_SOURCE.matches("pub fn apply_patches").count(),
        1,
        "patch.rs 只能有一处 apply_patches 定义"
    );
    assert!(
        PATCH_SOURCE.contains("pub use apply_patches as apply_entry_patches"),
        "L13 的再导出仍是同一份实现（D-M2-21）"
    );
    // 3. 「读一份配置」的外壳也只有一份：Include 的 parse_content 委派给 parse_entry_file。
    assert_eq!(
        INCLUDE_SOURCE
            .matches("pub(crate) fn parse_entry_file")
            .count(),
        1,
        "parse_entry_file 只有一处定义"
    );
    assert!(
        INCLUDE_SOURCE.contains("parse_entry_file(filename, content)"),
        "Include::parse_content 必须走同一份外壳"
    );

    // 4. 行为面：compose 的 config 就是 apply_patches 的产出（同一份层叠，逐值相等）。
    let store = MemoryFileStore::new();
    with_fixture_files(&store);
    let root = EntryOptions::from_json(&root_options());
    let composition = compose_entry(&store, Path::new(ROOT_FILE), &root).expect("compose");
    assert_eq!(
        config(&composition, "loader:demo").to_json(),
        json!({"value": 100}),
        "根 include 行的 patch 覆盖了 demo.config"
    );
    assert_eq!(
        config(&composition, "loader:child:sub-a").to_json(),
        json!({"value": 20}),
        "嵌套 include 行的 patch 覆盖了 sub-a.config"
    );
    // 手工跑一遍同一份函数（parse_entry_yaml → PatchOptions → ensure_ids → apply_patches），
    // 逐值相等（漂移会在这里红）。
    let mut patches: Vec<cordis_loader::patch::PatchOptions> =
        match root.config().and_then(|config| config.get("patches")) {
            Some(ConfigValue::Array(items)) => items
                .iter()
                .cloned()
                .map(cordis_loader::patch::PatchOptions::from_value)
                .collect(),
            other => panic!("unexpected patches: {other:?}"),
        };
    let document = cordis_loader::yaml::parse_entry_yaml(ROOT_FILE, &root_file())
        .expect("parse")
        .expect("document");
    let mut data: Vec<EntryOptions> = match document.value() {
        ConfigValue::Array(items) => items
            .iter()
            .cloned()
            .map(EntryOptions::from_value)
            .collect(),
        other => panic!("not an array: {other:?}"),
    };
    cordis_loader::patch::ensure_insert_ids(&mut patches, &|_| false);
    cordis_loader::patch::ensure_ids(&mut data, &|_| false);
    let manual =
        cordis_loader::patch::apply_patches(&data, &mut patches, &cordis_loader::patch::no_warn());
    let manual_demo = manual
        .data
        .iter()
        .find(|row| row.id() == Some("demo"))
        .expect("demo row");
    assert_eq!(
        manual_demo.config(),
        row(&composition, "loader:demo").config.as_ref()
    );
    let manual_grp = manual
        .data
        .iter()
        .find(|row| row.id() == Some("grp"))
        .expect("grp row");
    assert_eq!(
        manual_grp.config(),
        row(&composition, "loader:grp").config.as_ref()
    );
}

// ---------------------------------------------------------------------------
// L13-B2 / AC-12：与真装配对拍
// ---------------------------------------------------------------------------

/// L13-B2 / AC-12：同一份根配置，一边 `compose_entry`、一边真装配（`tree.create` →
/// `tree.entries()`），按 id 建表后比 `(id, name, config, disabled)` 四列逐项相等。
///
/// fixture 里三种形状都在表上：patch 插入的行（`loader:added-top` / `loader:child:added`）、
/// include 里的行（`loader:child:sub-a` 等）、group 子行（`loader:inner` / `loader:child:sub-inner`）。
#[test]
fn l13_b2_composition_matches_the_mounted_tree() {
    let fx = Fixture::new(ROOT_FILE);
    fx.register("/proj/demo-plugin");
    fx.file(ROOT_FILE, &root_file());
    fx.file(SUB_FILE, &sub_file());
    fx.file(OFF_FILE, &off_file());
    let root = EntryOptions::from_json(&root_options());

    // 一边：库级组合导出（不建 Context、不建树）
    let composition = compose_entry(&*fx.store, Path::new(ROOT_FILE), &root).expect("compose");
    let composed: BTreeMap<String, (String, Option<ConfigValue>, bool)> = composition
        .entries
        .iter()
        .map(|row| {
            (
                row.id.clone(),
                (row.name.clone(), row.config.clone(), row.disabled),
            )
        })
        .collect();

    // 另一边：真装配 tree.create → tree.entries()（按 id 建表）
    let tree = fx.mount(&root_options());
    let mounted: BTreeMap<String, (String, Option<ConfigValue>, bool)> = tree
        .entries()
        .iter()
        .map(|entry| {
            let options = entry.options();
            (
                entry.id(),
                (
                    options.name().unwrap_or_default().to_owned(),
                    options.config().cloned(),
                    entry.disabled(),
                ),
            )
        })
        .collect();

    // 表的 id 集合必须一致（多一行 / 少一行都算漂移）。
    let composed_ids: BTreeSet<&String> = composed.keys().collect();
    let mounted_ids: BTreeSet<&String> = mounted.keys().collect();
    assert_eq!(
        composed_ids, mounted_ids,
        "id 集合必须一致：{composed_ids:?} vs {mounted_ids:?}"
    );
    // 四列逐项相等。
    for (id, row) in &composed {
        assert_eq!(
            mounted.get(id),
            Some(row),
            "row {id} 的 (name, config, disabled) 与挂载树漂移"
        );
    }
    // 三种形状确实都在表里（不是空比较）。
    for id in [
        "loader",
        "loader:demo",
        "loader:grp",
        "loader:inner",
        "loader:off",
        "loader:added-top",
        "loader:offgrp",
        "loader:offchild",
        "loader:offinc",
        "loader:child",
        "loader:child:sub-a",
        "loader:child:sub-grp",
        "loader:child:sub-inner",
        "loader:child:added",
    ] {
        assert!(composed.contains_key(id), "表里应有 {id}");
    }
    // 生效 disabled 的 include 行不展开（第 3 轮 Tester 打回的那一条形状）：两侧都没有它文件里的行。
    assert!(
        !composed.keys().any(|id| id.starts_with("loader:offinc:")),
        "disabled 的 include 行走文件里的行不该在表里：{composed_ids:?}"
    );
    assert!(
        tree.resolve("loader:offinc:off-leaf").is_err(),
        "挂载侧也没建那棵子树（载体不被装配）"
    );
    assert!(
        !composition
            .files
            .iter()
            .any(|path| path == Path::new(OFF_FILE)),
        "那个文件两侧都没被读：{:?}",
        composition.files
    );
    assert!(
        mounted.len() == tree.entries().len(),
        "tree.entries() 没有重复 id（{} 行 vs {} 个键），BTreeMap 比较不折叠",
        tree.entries().len(),
        mounted.len()
    );
    // 挂载侧不是空转：没被 disable 的行真的起了 fiber（名称解析得到、插件 apply 过）。
    for id in [
        "loader:demo",
        "loader:inner",
        "loader:added-top",
        "loader:child:sub-a",
        "loader:child:sub-inner",
        "loader:child:added",
    ] {
        let entry = tree
            .resolve(id)
            .unwrap_or_else(|error| panic!("no mounted {id}: {error}"));
        assert!(entry.fiber().is_some(), "{id} 应该起了 fiber");
        assert!(entry.error().is_none(), "{id} 不该有启动错误");
    }
    for id in ["loader:off", "loader:offchild", "loader:offinc"] {
        let disabled = tree.resolve(id).expect("disabled row is mounted");
        assert!(disabled.fiber().is_none(), "{id} 不起 fiber");
        assert!(disabled.disabled(), "{id} 在挂载树上也判 disabled");
        assert!(
            composed.get(id).is_some_and(|row| row.2),
            "{id} 在组合导出里也判 disabled（沿父链）"
        );
    }
    // 匿名行不进这张比较（D-M3-13）：fixture 全用显式 id，所以一条「导出期分配」告警都没有。
    assert!(
        !composition
            .warnings
            .iter()
            .any(|warning| warning.message.contains("assigned at export time")),
        "fixture 全用显式 id：{:?}",
        composition.warnings
    );
}

// ---------------------------------------------------------------------------
// L13-B3 / AC-13：!!js 带位置报错，不返回 Composition
// ---------------------------------------------------------------------------

/// L13-B3 / AC-13：配置里写 `!!js` → 返回 `Err`（`config.expression_unsupported` + `path` +
/// `location` 1 基行列），**不返回** `Composition`。
#[test]
fn l13_b3_expression_is_rejected_with_a_location() {
    let store = MemoryFileStore::new();
    // 第 4 行的 `value` 是 `!!js`：表达式文本从第 17 列起。
    store.set_file(
        ROOT_FILE,
        "- id: app\n  name: ./demo-plugin\n  config:\n    value: !!js env.PORT\n",
    );
    let root = EntryOptions::from_json(&root_options());
    let error = compose_entry(&store, Path::new(ROOT_FILE), &root)
        .expect_err("!!js 必须返回 Err（不返回 Composition）");

    assert_eq!(
        error.code,
        ErrorCode::ConfigExpressionUnsupported,
        "AC-13 的错误码"
    );
    assert_eq!(error.code.as_str(), "config.expression_unsupported");
    assert_eq!(error.path, ROOT_FILE, "path 是写 !!js 的那个文件");
    let location = error.location.clone().expect("AC-13 要求带位置");
    assert_eq!(
        (location.filename.as_str(), location.line, location.column),
        (ROOT_FILE, 4, 17),
        "1 基行列（与 M2 的 L8 口径一致）"
    );
    assert!(
        error.issues[0].contains("not supported"),
        "文案沿用 M2：{:?}",
        error.issues
    );
    assert!(
        error.to_string().contains("cordis.yml:4:17"),
        "Display 里带文件与行列：{error}"
    );
    // 「不求值」：错误消息里只是表达式原文，没有算出值。
    assert!(error.issues[0].contains("env.PORT"), "{:?}", error.issues);
}

// ---------------------------------------------------------------------------
// 环：loader.compose_cycle
// ---------------------------------------------------------------------------

/// include 递归成环 → `Err`，**加性**错误码 `loader.compose_cycle`，`issues` 带环上的路径链。
#[test]
fn compose_cycle_reports_the_additive_error_code_with_the_path_chain() {
    let store = MemoryFileStore::new();
    store.set_file(
        "/proj/cordis.yml",
        "- id: b\n  name: cordis:include\n  config:\n    path: ./b.yml\n",
    );
    store.set_file(
        "/proj/b.yml",
        "- id: c\n  name: cordis:include\n  config:\n    path: ./cordis.yml\n",
    );
    let error =
        compose_entry(&store, Path::new(ROOT_FILE), &plain_root()).expect_err("成环必须 Err");

    assert_eq!(error.code, ErrorCode::LoaderComposeCycle);
    assert_eq!(error.code.as_str(), "loader.compose_cycle", "加性错误码");
    assert_eq!(error.path, "/proj/cordis.yml", "path 是闭合环的那个文件");
    assert!(
        error.issues[0].contains("compose cycle:"),
        "issues 带环：{:?}",
        error.issues
    );
    let chain = &error.issues[0];
    assert!(
        chain.contains("/proj/cordis.yml -> /proj/b.yml -> /proj/cordis.yml"),
        "环上的路径链：{chain}"
    );
    assert!(error.location.is_none(), "成环没有行列");

    // 同一个文件被两个兄弟 include 行各读一次**不是**环（不是祖先 → 子孙的关系）。
    let shared = MemoryFileStore::new();
    shared.set_file(
        "/proj/cordis.yml",
        "- id: one\n  name: cordis:include\n  config:\n    path: ./sub.yml\n- id: two\n  name: cordis:include\n  config:\n    path: ./sub.yml\n",
    );
    shared.set_file("/proj/sub.yml", "- id: leaf\n  name: ./demo-plugin\n");
    let composition = compose_entry(&shared, Path::new(ROOT_FILE), &plain_root())
        .expect("兄弟 include 读同一份文件不是环");
    assert_eq!(
        composition.files,
        vec![
            PathBuf::from("/proj/cordis.yml"),
            PathBuf::from("/proj/sub.yml")
        ],
        "重复读同一份文件只记一次"
    );
    assert!(row(&composition, "loader:one:leaf").parent.as_deref() == Some("loader:one"));
    assert!(row(&composition, "loader:two:leaf").parent.as_deref() == Some("loader:two"));
}

// ---------------------------------------------------------------------------
// 只读：只调 FileStore::read，不写、不建 Context、不调 PluginResolver
// ---------------------------------------------------------------------------

/// 整个调用只调 `FileStore::read`：写次数 0、读的正是 include 链上的文件；名字一律原样留在
/// `Composition` 里（不解析 → 一个没注册的 name 也照样回来）。
#[test]
fn compose_only_reads_through_the_file_store_and_resolves_nothing() {
    let store = RecordingStore::new();
    store.file(
        ROOT_FILE,
        "- id: app\n  name: ./never-registered-anywhere\n  config:\n    value: 1\n- id: child\n  name: cordis:include\n  config:\n    path: ./sub.yml\n",
    );
    store.file(SUB_FILE, "- id: leaf\n  name: ./also-never-registered\n");
    let composition = compose_entry(&store, Path::new(ROOT_FILE), &plain_root()).expect("compose");

    assert_eq!(store.writes.get(), 0, "组合导出不写文件（一次也不写）");
    assert_eq!(
        store.reads.borrow().as_slice(),
        [PathBuf::from(ROOT_FILE), PathBuf::from(SUB_FILE)],
        "读的只有 include 链上的文件（前序，各读一次）"
    );
    // 名字不解析：没有 PluginResolver 参与，name 原样。
    assert_eq!(
        row(&composition, "loader:app").name,
        "./never-registered-anywhere"
    );
    assert_eq!(
        row(&composition, "loader:child:leaf").name,
        "./also-never-registered"
    );

    // 缺文件不补写 `initial`（不写盘）：读失败就是 Err。
    let missing = RecordingStore::new();
    let error = compose_entry(&missing, Path::new(ROOT_FILE), &plain_root())
        .expect_err("根 include 文件不存在");
    assert_eq!(error.code, ErrorCode::LoaderConfigFile);
    assert_eq!(error.path, ROOT_FILE);
    assert!(error.location.is_none(), "读失败没有行列");
    assert!(
        error.issues[0].contains("failed to read config file"),
        "{:?}",
        error.issues
    );
    assert_eq!(missing.writes.get(), 0, "缺文件也不写盘");
}

// ---------------------------------------------------------------------------
// 幂等
// ---------------------------------------------------------------------------

/// 同一份输入调两次：除匿名 id 之外结果一致（显式 id 的 fixture 两次完全相同；带匿名行的 fixture
/// 只有那个 id 不同，并且两次都在 warnings 里标着「导出期分配」）。
#[test]
fn compose_is_idempotent_apart_from_anonymous_ids() {
    let store = MemoryFileStore::new();
    with_fixture_files(&store);
    let root = EntryOptions::from_json(&root_options());
    let first = compose_entry(&store, Path::new(ROOT_FILE), &root).expect("compose #1");
    let second = compose_entry(&store, Path::new(ROOT_FILE), &root).expect("compose #2");
    assert_eq!(first, second, "显式 id 的 fixture：两次结果完全相同");

    // 带一条匿名行：id 由导出期分配（可能不同），其余逐项相同。
    let anonymous = MemoryFileStore::new();
    anonymous.set_file(
        ROOT_FILE,
        "- id: app\n  name: ./demo-plugin\n  config:\n    value: 1\n- name: ./demo-plugin\n  config:\n    value: 2\n",
    );
    let once = compose_entry(&anonymous, Path::new(ROOT_FILE), &root).expect("compose #1");
    let twice = compose_entry(&anonymous, Path::new(ROOT_FILE), &root).expect("compose #2");
    assert_eq!(once.entries.len(), twice.entries.len());
    for (left, right) in once.entries.iter().zip(twice.entries.iter()) {
        assert_eq!(left.parent, right.parent);
        assert_eq!(left.name, right.name);
        assert_eq!(left.config, right.config);
        assert_eq!(left.disabled, right.disabled);
        assert_eq!(left.group, right.group);
        assert_eq!(left.origin, right.origin);
    }
    for composition in [&once, &twice] {
        let assigned = composition
            .entries
            .iter()
            .find(|row| row.id != "loader" && row.id != "loader:app")
            .expect("anonymous row");
        assert!(
            composition.warnings.iter().any(|warning| {
                warning.id.as_deref() == Some(assigned.id.as_str())
                    && warning.message.contains("assigned at export time")
            }),
            "匿名行要在 warnings 里标出导出期分配：{:?}",
            composition.warnings
        );
    }
}

// ---------------------------------------------------------------------------
// 失败路径（§8.5 的表）
// ---------------------------------------------------------------------------

/// 不带 patch 的根 include 行（失败路径用：patch 不能「修好」那一行，错误才看得见）。
fn plain_root_json() -> Value {
    json!({
        "id": "loader",
        "name": "cordis:include",
        "config": {"path": "./cordis.yml"}
    })
}

fn plain_root() -> EntryOptions {
    EntryOptions::from_json(&plain_root_json())
}

fn compose_error(store: &MemoryFileStore) -> cordis_loader::compose::ComposeError {
    compose_entry(store, Path::new(ROOT_FILE), &plain_root()).expect_err("must fail")
}

/// 失败路径按 §8.5 的表：顶层不是数组 / 条目不是对象、选项非法、include 文件不存在、YAML 错。
#[test]
fn compose_failure_paths_follow_the_table() {
    // 1. 顶层不是数组 → loader.config_file（stage = validate），带位置。
    let store = MemoryFileStore::new();
    store.set_file(ROOT_FILE, "id: app\nname: ./demo-plugin\n");
    let error = compose_error(&store);
    assert_eq!(error.code, ErrorCode::LoaderConfigFile);
    assert_eq!(error.path, ROOT_FILE);
    assert!(error.location.is_some(), "形状失败要带位置");
    assert!(
        error.issues[0].contains("config file must be a top-level array"),
        "{:?}",
        error.issues
    );
    assert!(
        error.issues[0].starts_with("stage=validate:"),
        "形状失败走 validate 支：{:?}",
        error.issues
    );

    // 2. 条目不是对象 → 同一支，带位置。
    let store = MemoryFileStore::new();
    store.set_file(ROOT_FILE, "- id: app\n  name: ./demo-plugin\n- 42\n");
    let error = compose_error(&store);
    assert_eq!(error.code, ErrorCode::LoaderConfigFile);
    assert!(
        error.issues[0].contains("entry must be an object"),
        "{:?}",
        error.issues
    );
    let location = error.location.clone().expect("位置");
    assert_eq!(location.line, 3, "第 3 行是那个非法条目");

    // 3. 选项非法（disabled: 'yes'）→ loader.entry_invalid + issues（与挂载同一批消息）。
    let store = MemoryFileStore::new();
    store.set_file(
        ROOT_FILE,
        "- id: app\n  name: ./demo-plugin\n  disabled: 'yes'\n",
    );
    let error = compose_error(&store);
    assert_eq!(error.code, ErrorCode::LoaderEntryInvalid);
    assert_eq!(error.code.as_str(), "loader.entry_invalid");
    assert_eq!(error.path, ROOT_FILE);
    assert!(
        error.issues[0].contains("disabled must be a boolean"),
        "{:?}",
        error.issues
    );
    assert!(
        error.issues[0].contains("at disabled"),
        "issue 文案带选项路径：{:?}",
        error.issues
    );
    let location = error.location.clone().expect("选项校验失败也给位置");
    assert_eq!((location.filename.as_str(), location.line), (ROOT_FILE, 3));

    // 4. group: true 但 config 不是数组 → 同一支。
    let store = MemoryFileStore::new();
    store.set_file(
        ROOT_FILE,
        "- id: grp\n  name: cordis:group\n  group: true\n  config: 5\n",
    );
    let error = compose_error(&store);
    assert_eq!(error.code, ErrorCode::LoaderEntryInvalid);
    assert!(
        error.issues[0].contains("config must be an array"),
        "{:?}",
        error.issues
    );

    // 5. 根选项非法（还没读任何文件）→ loader.entry_invalid，path 是 base。
    let store = MemoryFileStore::new();
    let error = compose_entry(
        &store,
        Path::new(ROOT_FILE),
        &EntryOptions::from_json(&json!({"id": "loader", "disabled": "yes"})),
    )
    .expect_err("根选项非法");
    assert_eq!(error.code, ErrorCode::LoaderEntryInvalid);
    assert_eq!(error.path, ROOT_FILE);
    assert!(
        error
            .issues
            .iter()
            .any(|issue| issue.contains("name is required")),
        "{:?}",
        error.issues
    );
    assert!(error
        .issues
        .iter()
        .any(|issue| issue.contains("disabled must be a boolean")));

    // 6. YAML 错 / 未解析别名 → loader.config_file 的 parse 支，带位置。
    let store = MemoryFileStore::new();
    store.set_file(ROOT_FILE, "- id: app\n  name: *missing\n");
    let error = compose_error(&store);
    assert_eq!(error.code, ErrorCode::LoaderConfigFile);
    let location = error.location.clone().expect("YAML 错带位置");
    assert_eq!((location.filename.as_str(), location.line), (ROOT_FILE, 2));
    assert!(
        error.issues[0].contains("Unresolved alias"),
        "{:?}",
        error.issues
    );
    assert!(
        error.issues[0].starts_with("stage=parse:"),
        "解析失败走 parse 支：{:?}",
        error.issues
    );

    // 7. include 文件不存在 → loader.config_file 的 read 支：issues 带机读的 stage=read、path 是那个
    //    文件、没有位置（与解析 / 形状失败靠 issues 前缀 + location 分开）。
    let store = MemoryFileStore::new();
    store.set_file(
        ROOT_FILE,
        "- id: child\n  name: cordis:include\n  config:\n    path: ./nope.yml\n",
    );
    let error = compose_error(&store);
    assert_eq!(error.code, ErrorCode::LoaderConfigFile);
    assert_eq!(error.path, "/proj/nope.yml");
    assert!(
        error.issues[0].contains("failed to read config file"),
        "{:?}",
        error.issues
    );
    assert!(
        error.issues[0].contains("/proj/nope.yml"),
        "{:?}",
        error.issues
    );
    assert!(
        error.issues[0].starts_with("stage=read:"),
        "读失败在 ComposeError 里可判（issues[0] 的 stage=read 前缀）：{:?}",
        error.issues
    );
    assert!(
        error.location.is_none(),
        "读失败没有行列（与 parse / validate 两支分开）"
    );

    // 8. include 行的 config 非法（缺 path）→ loader.entry_invalid（不静默跳过）。
    let store = MemoryFileStore::new();
    store.set_file(
        ROOT_FILE,
        "- id: child\n  name: cordis:include\n  config: {}\n",
    );
    let error = compose_error(&store);
    assert_eq!(error.code, ErrorCode::LoaderEntryInvalid);
    assert_eq!(error.path, ROOT_FILE, "path 是写出那一行的文件");
    assert!(
        error.issues[0].contains("path is required"),
        "{:?}",
        error.issues
    );
}

// ---------------------------------------------------------------------------
// 输出形状（§6.1）与 §8.5 的两条「不是错误」
// ---------------------------------------------------------------------------

/// 输出形状按 §6.1：前序打平的 entries、files 前序且去重、origin 三支、parent / group / isolate /
/// intercept 原样、disabled 沿父链算；patch 未命中与匿名行都进 warnings（不是错误）。
#[test]
fn compose_output_shape_matches_the_model() {
    let (_store, composition) = compose_fixture();

    // entries 前序（父在子前）：include 行 → 它文件里的行 → group → 它的子行 → 嵌套 include …
    let order: Vec<&str> = composition
        .entries
        .iter()
        .map(|row| row.id.as_str())
        .collect();
    assert_eq!(
        order,
        vec![
            "loader",
            "loader:demo",
            "loader:grp",
            "loader:inner",
            "loader:off",
            "loader:added-top",
            "loader:offgrp",
            "loader:offchild",
            "loader:offinc",
            "loader:child",
            "loader:child:sub-a",
            "loader:child:sub-grp",
            "loader:child:sub-inner",
            "loader:child:added",
        ],
        "前序：父在子前"
    );
    // root 与 files（前序、去重）。
    assert_eq!(composition.root, PathBuf::from(ROOT_FILE));
    assert_eq!(
        composition.files,
        vec![PathBuf::from(ROOT_FILE), PathBuf::from(SUB_FILE)]
    );

    // parent：根为 None；include 文件里的顶层行挂在 include 行下；group 子行挂在 group 行下。
    assert_eq!(row(&composition, "loader").parent, None);
    assert_eq!(
        row(&composition, "loader:demo").parent.as_deref(),
        Some("loader")
    );
    assert_eq!(
        row(&composition, "loader:grp").parent.as_deref(),
        Some("loader")
    );
    assert_eq!(
        row(&composition, "loader:inner").parent.as_deref(),
        Some("loader:grp")
    );
    assert_eq!(
        row(&composition, "loader:offchild").parent.as_deref(),
        Some("loader:offgrp")
    );
    assert_eq!(
        row(&composition, "loader:offinc").parent.as_deref(),
        Some("loader")
    );
    assert_eq!(
        row(&composition, "loader:added-top").parent.as_deref(),
        Some("loader:grp")
    );
    assert_eq!(
        row(&composition, "loader:child:sub-a").parent.as_deref(),
        Some("loader:child")
    );
    assert_eq!(
        row(&composition, "loader:child:sub-inner")
            .parent
            .as_deref(),
        Some("loader:child:sub-grp")
    );
    assert_eq!(
        row(&composition, "loader:child:added").parent.as_deref(),
        Some("loader:child:sub-grp")
    );

    // 生效配置（patch 层已经叠完）。
    assert_eq!(
        config(&composition, "loader:demo").to_json(),
        json!({"value": 100})
    );
    assert_eq!(
        config(&composition, "loader:inner").to_json(),
        json!({"value": 2})
    );
    assert_eq!(
        config(&composition, "loader:added-top").to_json(),
        json!({"value": 40})
    );
    assert_eq!(
        config(&composition, "loader:child:sub-a").to_json(),
        json!({"value": 20})
    );
    assert_eq!(
        config(&composition, "loader:child:added").to_json(),
        json!({"value": 30})
    );
    // 根 include 行的 config 是它自己的（path + patches），不化简。
    assert_eq!(
        config(&composition, "loader").to_json(),
        root_options()["config"].clone()
    );

    // disabled：沿父链求或；group 行恒 false。
    assert!(!row(&composition, "loader:grp").disabled, "group 行恒不满");
    assert!(!row(&composition, "loader:inner").disabled);
    assert!(
        row(&composition, "loader:off").disabled,
        "自己的 disabled: true"
    );
    assert!(
        !row(&composition, "loader:offgrp").disabled,
        "被 disable 的 group 行自己仍不满（group 行恒 false）"
    );
    assert!(
        row(&composition, "loader:offchild").disabled,
        "group 的子行沿父链算成 disabled"
    );
    assert!(
        row(&composition, "loader:offinc").disabled,
        "disabled 的 include 行自己进表（disabled = true）"
    );
    assert!(
        !composition
            .entries
            .iter()
            .any(|row| row.id.starts_with("loader:offinc:")),
        "但它的文件不展开（挂载侧载体不被装配）"
    );
    assert!(
        !composition
            .warnings
            .iter()
            .any(|warning| warning.message.contains("ghost-in-off")),
        "它的 patch 也不跑（没读文件 → 不会有 patch 未命中的告警）：{:?}",
        composition.warnings
    );
    assert!(!row(&composition, "loader:child:sub-a").disabled);

    // group / isolate / intercept 原样。
    assert!(row(&composition, "loader:grp").group);
    assert!(!row(&composition, "loader:demo").group);
    assert_eq!(
        row(&composition, "loader:demo")
            .isolate
            .as_ref()
            .map(|labels| labels.get("demoRealm").cloned()),
        Some(Some(ConfigValue::Bool(true))),
        "isolate 原样（导出不做 realm 解析）"
    );
    assert!(row(&composition, "loader:demo").intercept.is_none());

    // origin 三支：文件 / patch 覆盖 / patch 内嵌。
    assert_eq!(
        row(&composition, "loader:demo").origin,
        EntryOrigin::Patch { index: 0 }
    );
    assert_eq!(
        row(&composition, "loader:added-top").origin,
        EntryOrigin::Embedded {
            index: 1,
            key: EmbedKey::Insert
        }
    );
    assert_eq!(row(&composition, "loader:grp").origin, EntryOrigin::File);
    assert_eq!(
        row(&composition, "loader:child:sub-a").origin,
        EntryOrigin::Patch { index: 0 }
    );
    assert_eq!(
        row(&composition, "loader:child:added").origin,
        EntryOrigin::Embedded {
            index: 1,
            key: EmbedKey::Insert
        }
    );

    // origin 的第四支：patch 的 config（组子项列表）内嵌进来的行。
    assert_eq!(
        EntryOrigin::from(cordis_loader::patch::EntryOwner::Embedded {
            index: 2,
            key: cordis_loader::patch::EmbeddedSlot::Config,
        }),
        EntryOrigin::Embedded {
            index: 2,
            key: EmbedKey::Config,
        },
        "Embedded 的 key 两支（insert / config）都映射得出来"
    );

    // §8.5 的两条「不是错误」：patch 未命中与匿名行都进 warnings。
    let store = MemoryFileStore::new();
    store.set_file(
        ROOT_FILE,
        "- id: app\n  name: ./demo-plugin\n  config:\n    value: 1\n- name: ./demo-plugin\n",
    );
    let composition = compose_entry(
        &store,
        Path::new(ROOT_FILE),
        &EntryOptions::from_json(&json!({
            "id": "loader",
            "name": "cordis:include",
            "config": {
                "path": "./cordis.yml",
                "patches": [{"id": "ghost", "config": {"value": 9}}]
            }
        })),
    )
    .expect("patch 未命中不是错误");
    assert!(
        composition
            .warnings
            .iter()
            .any(|warning| warning.message.contains("ghost")
                && warning.message.contains("not found")),
        "patch 未命中进 warnings：{:?}",
        composition.warnings
    );
    let anonymous = composition
        .entries
        .iter()
        .find(|row| row.id != "loader" && row.id != "loader:app")
        .expect("anonymous row");
    assert!(
        composition.warnings.iter().any(|warning| {
            warning.id.as_deref() == Some(anonymous.id.as_str())
                && warning.message.contains("assigned at export time")
        }),
        "匿名行进 warnings：{:?}",
        composition.warnings
    );
    assert_eq!(anonymous.name, "./demo-plugin");
}

/// 一行的局部 id 撞上自己的祖先 group 行：树侧拒绝（`is_own_ancestor` → `AlreadyExists`），导出期
/// 同样拒（不安静产出一张挂载拒收的表）。
#[test]
fn compose_rejects_a_row_whose_id_is_its_own_ancestor() {
    let source = "- id: grp\n  name: cordis:group\n  group: true\n  config:\n    - id: grp\n      name: ./demo-plugin\n      config:\n        value: 1\n";
    let store = MemoryFileStore::new();
    store.set_file(ROOT_FILE, source);
    let error = compose_entry(&store, Path::new(ROOT_FILE), &plain_root())
        .expect_err("祖先 id 冲突要报错，不产出表");
    assert_eq!(error.code, ErrorCode::LoaderEntryInvalid);
    assert_eq!(error.path, ROOT_FILE);
    assert!(
        error.issues[0].contains("its own ancestor"),
        "issues 说清是哪一条拒绝条件：{:?}",
        error.issues
    );
    assert!(error.issues[0].contains("grp"), "{:?}", error.issues);

    // 挂载侧同一份文件：树拒收那一行（create 报 AlreadyExists，只记一条 loader error 日志），
    // 表里只有那个 group —— 导出期报错与挂载侧拒收是同一件事。
    let fx = Fixture::new(ROOT_FILE);
    fx.register("/proj/demo-plugin");
    fx.file(ROOT_FILE, source);
    let tree = fx.mount(&plain_root_json());
    let ids: Vec<String> = tree.entries().iter().map(|entry| entry.id()).collect();
    assert_eq!(
        ids,
        vec!["loader".to_owned(), "loader:grp".to_owned()],
        "那一行不进表（没有第二条 loader:grp）"
    );
    assert!(
        tree.resolve("loader:grp")
            .expect("group entry")
            .options()
            .group(),
        "表里的 loader:grp 还是那个 group 行"
    );
}

/// **生效 disabled 的 `cordis:include` 行不递归**：挂载侧那条 entry 的载体插件不被装配
/// （\`Entry::init\` 先看 \`disabled()\`），于是它不读文件、不建子树；导出也照样不读、不展开——
/// 这一行自己仍在表里（\`disabled = true\`），它文件里的行一行都不在表里，\`files\` 也不记那个文件。
///
/// 「生效」两字包括沿父链：include 行挂在一个被 disable 的 group 下面同样算。
/// 两条支路都断言与挂载侧的行表逐项相等（AC-12 的那一条形状）。
#[test]
fn compose_does_not_expand_a_disabled_include_row() {
    let source = [
        "- id: off-inc",
        "  name: cordis:include",
        "  disabled: true",
        "  config:",
        "    path: ./sub.yml",
        "- id: off-grp",
        "  name: cordis:group",
        "  group: true",
        "  disabled: true",
        "  config:",
        "    - id: off-inc-in-grp",
        "      name: cordis:include",
        "      config:",
        "        path: ./sub.yml",
        "",
    ]
    .join("\n");
    let store = MemoryFileStore::new();
    store.set_file(ROOT_FILE, &source);
    store.set_file(SUB_FILE, sub_file());
    let composition = compose_entry(&store, Path::new(ROOT_FILE), &plain_root()).expect("compose");

    let ids: Vec<&str> = composition
        .entries
        .iter()
        .map(|row| row.id.as_str())
        .collect();
    assert_eq!(
        ids,
        vec![
            "loader",
            "loader:off-inc",
            "loader:off-grp",
            "loader:off-inc-in-grp"
        ],
        "两条 disabled 的 include 行都不展开（文件里的行一行都不在表里）"
    );
    assert!(row(&composition, "loader:off-inc").disabled);
    assert!(
        row(&composition, "loader:off-inc-in-grp").disabled,
        "沿父链（被 disable 的 group）也算生效 disabled"
    );
    assert_eq!(
        composition.files,
        vec![PathBuf::from(ROOT_FILE)],
        "两条 include 行都不读文件：sub.yml 一次都没被读"
    );

    // 挂载侧的表一致：只有那四行，两棵子树根本没建。
    let fx = Fixture::new(ROOT_FILE);
    fx.register("/proj/demo-plugin");
    fx.file(ROOT_FILE, &source);
    fx.file(SUB_FILE, &sub_file());
    let tree = fx.mount(&plain_root_json());
    let mut mounted: Vec<String> = tree.entries().iter().map(|entry| entry.id()).collect();
    mounted.sort();
    let mut composed: Vec<String> = ids.iter().map(|id| (*id).to_owned()).collect();
    composed.sort();
    assert_eq!(composed, mounted, "挂载侧的行表就是这四行");
    assert!(
        tree.resolve("loader:off-inc:sub-a").is_err(),
        "子树没建（载体不被装配）"
    );
    assert!(
        tree.resolve("loader:off-inc-in-grp:sub-a").is_err(),
        "沿父链 disabled 的那条也一样"
    );
}

/// 根 entry 不是 include 行时：它自身就是唯一一行（不读任何文件）；匿名根行也进 warnings。
#[test]
fn compose_passes_a_plain_root_row_through_without_reading_a_file() {
    let store = RecordingStore::new();
    let root = EntryOptions::from_json(&json!({
        "id": "app",
        "name": "./demo-plugin",
        "config": {"value": 7},
        "disabled": true
    }));
    let composition = compose_entry(&store, Path::new(ROOT_FILE), &root).expect("compose");
    assert_eq!(composition.entries.len(), 1);
    let only = &composition.entries[0];
    assert_eq!(only.id, "app");
    assert_eq!(only.parent, None);
    assert_eq!(only.name, "./demo-plugin");
    assert_eq!(
        only.config.as_ref().map(ConfigValue::to_json),
        Some(json!({"value": 7}))
    );
    assert!(only.disabled);
    assert_eq!(only.origin, EntryOrigin::File);
    assert_eq!(
        composition.root,
        PathBuf::from(ROOT_FILE),
        "root 是 base 本身"
    );
    assert!(composition.files.is_empty(), "没读任何文件");
    assert!(
        store.reads.borrow().is_empty(),
        "一个 FileStore::read 都没调"
    );
    assert!(composition.warnings.is_empty());

    // 匿名根行：导出期分配 id 并进 warnings。
    let anonymous = MemoryFileStore::new();
    let root = EntryOptions::from_json(&json!({"name": "./demo-plugin"}));
    let composition = compose_entry(&anonymous, Path::new(ROOT_FILE), &root).expect("compose");
    let assigned = composition.entries[0].id.clone();
    assert_eq!(assigned.len(), 8, "导出期分配的 8 位十六进制 id");
    assert!(
        composition
            .warnings
            .iter()
            .any(|warning| warning.id.as_deref() == Some(assigned.as_str())
                && warning.message.contains("assigned at export time")),
        "{:?}",
        composition.warnings
    );
}
