//! `cordis:include` 载体的文件读链（L6 / L3；设计 §8.3 / §8.4 / §9.3；T-RELOAD-01–06、S-LD-10、
//! S-LD-02）：
//!
//! - 构造：`path` 相对 `base_url` 解析、扩展名只认 `.json` / `.yaml` / `.yml`、
//!   `base_url` 改成 include 文件自身、`ensure_insert_ids` 给 patch 的 `insert` 条目补 id；
//! - 缺文件 → 用 `initial` 写盘再读（文件存在时不写）；
//! - 读 → 解析 → 形状校验的错误码与位置：`loader.config_file{stage=read|parse|validate}`、
//!   `!!js` → `config.expression_unsupported`；非法文件保留上一份好树 + warn，随后有效编辑生效；
//! - 匿名 id 分配与「形状相同 + 同父」复用（新 id 只在内存）；每次切树都重放 patch；
//! - 最小重挂（只改一条 config → 只有它的 fiber 重挂）、schema 拒绝保留旧 fiber 配置、共享 isolate realm；
//! - `refresh()` 是唯一外部触发；内容不变是 no-op。

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::schema::ValidationError;
use cordis_core::{
    Config, Context, CordisError, ErrorCode, Fiber, Inject, LocalBoxFuture, LogLevel, LogRecord,
    LogSink, Plugin, ServiceKey,
};
use cordis_loader::entry::{Entry, EntryOptions};
use cordis_loader::fs::{FileError, MemoryFileStore};
use cordis_loader::include::Include;
use cordis_loader::loader::{Loader, LoaderPlugin, LOADER_KEY};
use cordis_loader::resolve::{plugin_factory, PluginFactory, StaticResolver};
use cordis_loader::tree::EntryTree;
use cordis_loader::value::ConfigValue;
use serde_json::{json, Value};

const VALIDATED_KEY: ServiceKey<u32> = ServiceKey::new("validated.value");
const REALM_KEY: ServiceKey<u32> = ServiceKey::new("demoRealmSvc");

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

fn settle_entry(entry: &Rc<Entry>) {
    if let Some(fiber) = entry.fiber() {
        settle(&fiber);
    }
}

fn config_of(entry: &Entry) -> Option<Value> {
    entry.options().config().map(ConfigValue::to_json)
}

fn find_by_name(tree: &EntryTree, name: &str) -> Option<Rc<Entry>> {
    tree.entries()
        .into_iter()
        .find(|entry| entry.options().name() == Some(name))
}

struct CountedPlugin {
    name: &'static str,
    applies: Rc<Cell<usize>>,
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
        self.applies.set(self.applies.get() + 1);
        Box::pin(async { Ok(()) })
    }
}

fn counted(name: &'static str) -> (Rc<Cell<usize>>, Rc<dyn PluginFactory>) {
    let applies = Rc::new(Cell::new(0));
    let slot = applies.clone();
    let factory = plugin_factory(move || CountedPlugin {
        name,
        applies: slot.clone(),
    });
    (applies, factory)
}

/// 数值配置：`value` 必须是数字（schema 拒绝非数字的那一支）。
#[derive(Clone, Debug)]
struct NumberConfig {
    value: u64,
}

impl Config for NumberConfig {
    fn validate(raw: &Value) -> Result<Self, ValidationError> {
        match raw.get("value").and_then(Value::as_u64) {
            Some(value) => Ok(Self { value }),
            None => Err(ValidationError::new("expected a number at value")),
        }
    }

    fn to_raw(&self) -> Value {
        json!({"value": self.value})
    }
}

struct ValidatedPlugin;

impl Plugin for ValidatedPlugin {
    type Config = NumberConfig;

    fn name(&self) -> &str {
        "validated"
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        config: NumberConfig,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            ctx.provide(VALIDATED_KEY, Rc::new(config.value as u32))?;
            Ok(())
        })
    }
}

struct RealmProvider;

impl Plugin for RealmProvider {
    type Config = Value;

    fn name(&self) -> &str {
        "realm-provider"
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let value = config.as_u64().unwrap_or_default() as u32;
            ctx.provide(REALM_KEY, Rc::new(value))?;
            Ok(())
        })
    }
}

struct RealmConsumer {
    seen: Rc<RefCell<Option<u32>>>,
}

impl Plugin for RealmConsumer {
    type Config = Value;

    fn name(&self) -> &str {
        "realm-consumer"
    }

    fn inject(&self) -> Inject {
        Inject::of(&["demoRealmSvc"])
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            *self.seen.borrow_mut() = ctx.get(&REALM_KEY).map(|value| *value);
            Ok(())
        })
    }
}

struct RecordingSink {
    records: Rc<RefCell<Vec<LogRecord>>>,
}

impl LogSink for RecordingSink {
    fn log(&self, record: &LogRecord) {
        self.records.borrow_mut().push(record.clone());
    }
}

struct Fixture {
    ctx: Context,
    store: Rc<MemoryFileStore>,
    resolver: Rc<StaticResolver>,
    loader: Rc<Loader>,
    logs: Rc<RefCell<Vec<LogRecord>>>,
}

impl Fixture {
    fn new(base_url: &str) -> Self {
        let ctx = Context::root();
        let store = Rc::new(MemoryFileStore::new());
        let resolver = Rc::new(StaticResolver::new(|_dir: &Path| false));
        let logs = Rc::new(RefCell::new(Vec::new()));
        ctx.install_log_sink(Rc::new(RecordingSink {
            records: logs.clone(),
        }));
        let fiber = ctx
            .plugin(
                LoaderPlugin::new(store.clone(), resolver.clone()),
                json!({"base_url": base_url}),
            )
            .expect("mount the loader");
        block_on(fiber.await_settled()).expect("loader should be active");
        let loader = ctx.get(&LOADER_KEY).expect("loader service");
        Self {
            ctx,
            store,
            resolver,
            loader,
            logs,
        }
    }

    fn register(&self, name: &str, factory: Rc<dyn PluginFactory>) {
        self.resolver.register(name, factory);
    }

    fn file(&self, path: &str, content: &str) {
        self.store.set_file(PathBuf::from(path), content);
    }

    fn content(&self, path: &str) -> Option<String> {
        self.store.snapshot(Path::new(path))
    }

    /// 建一条 include entry 并把它（以及子项）推到稳定态。
    fn create_include(&self, options: Value) -> Rc<Entry> {
        let tree = self.loader.entry_tree().clone();
        let id = block_on(tree.create(EntryOptions::from_json(&options), None, None))
            .expect("create the include entry");
        let entry = tree.resolve(&id).expect("include entry");
        settle_entry(&entry);
        block_on(self.loader.await_ready());
        entry
    }

    /// 建一条 include entry，驱动到载体激活失败并返回 fiber 的错误。
    fn create_include_failure(&self, options: Value) -> CordisError {
        let tree = self.loader.entry_tree().clone();
        let id = block_on(tree.create(EntryOptions::from_json(&options), None, None))
            .expect("create the include entry");
        let entry = tree.resolve(&id).expect("include entry");
        let fiber = entry.fiber().expect("include carrier fiber");
        block_on(fiber.await_settled()).expect_err("include activation should fail")
    }

    fn include(&self, entry: &Rc<Entry>) -> Rc<Include> {
        let subtree = entry.subtree().expect("include subtree");
        Include::from_tree(&subtree).expect("include handle")
    }

    fn child(&self, include_id: &str, id: &str) -> Rc<Entry> {
        self.loader
            .entry_tree()
            .resolve(&format!("{include_id}:{id}"))
            .expect("child entry")
    }

    fn warnings(&self) -> Vec<String> {
        self.logs
            .borrow()
            .iter()
            .filter(|record| record.level == LogLevel::Warn && record.name == "loader")
            .map(|record| record.message.clone())
            .collect()
    }

    fn errors(&self) -> Vec<String> {
        self.logs
            .borrow()
            .iter()
            .filter(|record| record.level == LogLevel::Error && record.name == "loader")
            .map(|record| record.message.clone())
            .collect()
    }
}

/// 构造：`path` 相对 `base_url` 解析；`base_url` 换成 include 文件所在的目录（相对插件名
/// 从 include 文件所在目录解析）；扩展名只认 `.json` / `.yaml` / `.yml`。
#[test]
fn include_resolves_path_against_base_url_and_rebases_children_on_the_include_directory() {
    let fx = Fixture::new("/proj/cordis.yml");
    let (sub_applies, sub_factory) = counted("sub-plugin");
    let (parent_applies, parent_factory) = counted("parent-plugin");
    fx.register("/proj/sub/sub-plugin", sub_factory);
    fx.register("/proj/sub-plugin", parent_factory);
    fx.file(
        "/proj/sub/base.yml",
        "- id: child\n  name: ./sub-plugin\n  config:\n    value: 1\n",
    );
    let entry = fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {"path": "./sub/base.yml"}
    }));
    let include = fx.include(&entry);
    assert_eq!(include.filename(), Path::new("/proj/sub/base.yml"));
    assert_eq!(
        include.tree().expect("subtree").base(),
        Path::new("/proj/sub/base.yml"),
        "include 子树的 base 换成 include 文件自身"
    );
    let child = fx.child("incl", "child");
    settle_entry(&child);
    assert_eq!(sub_applies.get(), 1, "相对名以 include 文件所在目录为 base");
    assert_eq!(parent_applies.get(), 0, "没有按父树的 base 解析");
    assert_eq!(config_of(&child), Some(json!({"value": 1})));
}

/// 构造：其它扩展名 / 缺 `path` 在构造时报错（fiber 激活失败）。
#[test]
fn include_rejects_unsupported_extensions_and_missing_paths() {
    let fx = Fixture::new("/proj/cordis.yml");
    let error = fx.create_include_failure(json!({
        "id": "bad-ext",
        "name": "cordis:include",
        "config": {"path": "./base.txt"}
    }));
    assert_eq!(error.code, ErrorCode::ConfigInvalid);
    assert!(
        error.message.contains("extension \".txt\" not supported"),
        "unexpected message: {}",
        error.message
    );
    let error = fx.create_include_failure(json!({
        "id": "no-path",
        "name": "cordis:include",
        "config": {}
    }));
    assert_eq!(error.code, ErrorCode::ConfigInvalid);
    assert!(
        error.message.contains("path is required"),
        "unexpected message: {}",
        error.message
    );
}

/// T-RELOAD-01：缺文件 → 用 `initial` 写盘再读；写入在 `MemoryFileStore` 上可见，initial 条目被激活。
#[test]
fn a_missing_include_file_writes_and_activates_the_initial_entries() {
    let fx = Fixture::new("/proj/cordis.yml");
    let (applies, factory) = counted("noop");
    fx.register("noop", factory);
    let entry = fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {
            "path": "./created.yml",
            "initial": [{"id": "noop", "name": "noop", "config": {"value": "initial"}}]
        }
    }));
    let written = fx
        .content("/proj/created.yml")
        .expect("initial 应写到 include 文件");
    assert!(written.contains("noop"), "dumped content: {written}");
    assert!(written.contains("initial"), "dumped content: {written}");
    assert_eq!(
        config_of(&fx.child("incl", "noop")),
        Some(json!({"value": "initial"}))
    );
    assert_eq!(applies.get(), 1);
    assert!(fx.include(&entry).tree().is_some());
}

/// T-RELOAD-01（反向）：文件存在时不写 `initial`，以文件内容为准。
#[test]
fn an_existing_include_file_ignores_initial() {
    let fx = Fixture::new("/proj/cordis.yml");
    let (applies, factory) = counted("noop");
    fx.register("noop", factory);
    let original = "- id: noop\n  name: noop\n  config:\n    value: file\n";
    fx.file("/proj/base.yml", original);
    fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {
            "path": "./base.yml",
            "initial": [{"id": "noop", "name": "noop", "config": {"value": "initial"}}]
        }
    }));
    assert_eq!(
        fx.content("/proj/base.yml").as_deref(),
        Some(original),
        "文件存在时 initial 不写盘"
    );
    assert_eq!(
        config_of(&fx.child("incl", "noop")),
        Some(json!({"value": "file"}))
    );
    assert_eq!(applies.get(), 1);
}

/// 初始装载的读 / 解析 / 形状错误：`loader.config_file` 的 stage 与位置、`!!js` 的错误码。
#[test]
fn initial_load_reports_read_parse_and_validate_failures_with_stages_and_locations() {
    let fx = Fixture::new("/proj/cordis.yml");
    fx.register("noop", counted("noop").1);

    // 读失败：文件缺失、没有 initial → config file not found（stage=read）
    let error = fx.create_include_failure(json!({
        "id": "missing",
        "name": "cordis:include",
        "config": {"path": "./missing.yml"}
    }));
    assert_eq!(error.code, ErrorCode::LoaderConfigFile);
    assert!(
        error.details.iter().any(|detail| detail == "stage=read"),
        "details: {:?}",
        error.details
    );
    assert!(
        error.message.contains("config file not found"),
        "message: {}",
        error.message
    );

    // 读失败：FileStore 的读写错误（stage=read）
    fx.file("/proj/blocked.yml", "- id: noop\n  name: noop\n");
    fx.store.fail_next_read(FileError::PermissionDenied);
    let error = fx.create_include_failure(json!({
        "id": "blocked",
        "name": "cordis:include",
        "config": {"path": "./blocked.yml"}
    }));
    assert_eq!(error.code, ErrorCode::LoaderConfigFile);
    assert!(error.details.iter().any(|detail| detail == "stage=read"));
    assert!(
        error.message.contains("permission denied"),
        "message: {}",
        error.message
    );

    // 解析失败：语法错（stage=parse，带位置）
    fx.file("/proj/syntax.yml", "- id: noop\n  name: [\n");
    let error = fx.create_include_failure(json!({
        "id": "syntax",
        "name": "cordis:include",
        "config": {"path": "./syntax.yml"}
    }));
    assert_eq!(error.code, ErrorCode::LoaderConfigFile);
    assert!(error.details.iter().any(|detail| detail == "stage=parse"));
    assert!(
        error
            .details
            .iter()
            .any(|detail| detail.contains("at /proj/syntax.yml:")),
        "details: {:?}",
        error.details
    );
    assert!(
        error.message.contains("\n  - "),
        "issue 另起一行（真换行，不是字面量 \\n）: {:?}",
        error.message
    );
    assert!(
        !error.message.contains("\\n  - "),
        "不能输出字面量反斜杠 n: {:?}",
        error.message
    );

    // 解析失败：未知 tag（stage=parse）
    fx.file("/proj/tag.yml", "- id: noop\n  name: !!binary aGVsbG8=\n");
    let error = fx.create_include_failure(json!({
        "id": "tag",
        "name": "cordis:include",
        "config": {"path": "./tag.yml"}
    }));
    assert_eq!(error.code, ErrorCode::LoaderConfigFile);
    assert!(error.details.iter().any(|detail| detail == "stage=parse"));
    assert!(
        error
            .details
            .iter()
            .any(|detail| detail.contains("at /proj/tag.yml:")),
        "details: {:?}",
        error.details
    );

    // 解析失败：未解析 alias（stage=parse，带位置）
    fx.file(
        "/proj/alias.yml",
        "- id: noop\n  name: noop\n  config: *missing\n",
    );
    let error = fx.create_include_failure(json!({
        "id": "alias",
        "name": "cordis:include",
        "config": {"path": "./alias.yml"}
    }));
    assert_eq!(error.code, ErrorCode::LoaderConfigFile);
    assert!(error.details.iter().any(|detail| detail == "stage=parse"));
    assert!(
        error.details.iter().any(|detail| {
            detail.contains("Unresolved alias: *missing") && detail.contains("at /proj/alias.yml:")
        }),
        "details: {:?}",
        error.details
    );

    // 解析失败：alias 在锚点前（stage=parse）
    fx.file(
        "/proj/order.yml",
        "- id: noop\n  config: *later\n- id: other\n  config: &later {}\n",
    );
    let error = fx.create_include_failure(json!({
        "id": "order",
        "name": "cordis:include",
        "config": {"path": "./order.yml"}
    }));
    assert_eq!(error.code, ErrorCode::LoaderConfigFile);
    assert!(error.details.iter().any(|detail| detail == "stage=parse"));
    assert!(
        error.details.iter().any(|detail| {
            detail.contains("Alias *later must follow its anchor")
                && detail.contains("at /proj/order.yml:")
        }),
        "details: {:?}",
        error.details
    );

    // !!js：config.expression_unsupported（带位置，stage=parse）
    fx.file(
        "/proj/expr.yml",
        "- id: noop\n  name: noop\n  config: !!js process.env.X\n",
    );
    let error = fx.create_include_failure(json!({
        "id": "expr",
        "name": "cordis:include",
        "config": {"path": "./expr.yml"}
    }));
    assert_eq!(error.code, ErrorCode::ConfigExpressionUnsupported);
    assert!(error.details.iter().any(|detail| detail == "stage=parse"));
    assert!(
        error
            .details
            .iter()
            .any(|detail| detail.contains("at /proj/expr.yml:")),
        "details: {:?}",
        error.details
    );

    // 形状校验：顶层不是数组（stage=validate）
    fx.file("/proj/top.yml", "value: 1\n");
    let error = fx.create_include_failure(json!({
        "id": "top",
        "name": "cordis:include",
        "config": {"path": "./top.yml"}
    }));
    assert_eq!(error.code, ErrorCode::LoaderConfigFile);
    assert!(error
        .details
        .iter()
        .any(|detail| detail == "stage=validate"));
    assert!(
        error.details.iter().any(
            |detail| detail.contains("config file must be a top-level array")
                && detail.contains("at /proj/top.yml:")
        ),
        "details: {:?}",
        error.details
    );

    // 形状校验：空文件也是「不是数组」（stage=validate）
    fx.file("/proj/empty.yml", "");
    let error = fx.create_include_failure(json!({
        "id": "empty",
        "name": "cordis:include",
        "config": {"path": "./empty.yml"}
    }));
    assert_eq!(error.code, ErrorCode::LoaderConfigFile);
    assert!(error
        .details
        .iter()
        .any(|detail| detail == "stage=validate"));
    assert!(error
        .details
        .iter()
        .any(|detail| detail.contains("config file must be a top-level array")));

    // 形状校验：条目不是对象（逐条带位置）
    fx.file("/proj/items.yml", "- 1\n- id: noop\n  name: noop\n- 2\n");
    let error = fx.create_include_failure(json!({
        "id": "items",
        "name": "cordis:include",
        "config": {"path": "./items.yml"}
    }));
    assert_eq!(error.code, ErrorCode::LoaderConfigFile);
    assert!(error
        .details
        .iter()
        .any(|detail| detail == "stage=validate"));
    let entry_issues: Vec<&String> = error
        .details
        .iter()
        .filter(|detail| detail.starts_with("entry must be an object"))
        .collect();
    assert_eq!(
        entry_issues.len(),
        2,
        "两条非对象条目各报一条: {:?}",
        error.details
    );
    assert!(
        entry_issues
            .iter()
            .all(|detail| detail.contains("at /proj/items.yml:")),
        "逐条带位置: {:?}",
        entry_issues
    );

    // 形状校验：group: true 的 config 里的子条目也要是对象
    fx.file(
        "/proj/nested.yml",
        "- id: g\n  name: cordis:group\n  group: true\n  config:\n    - 7\n",
    );
    let error = fx.create_include_failure(json!({
        "id": "nested",
        "name": "cordis:include",
        "config": {"path": "./nested.yml"}
    }));
    assert_eq!(error.code, ErrorCode::LoaderConfigFile);
    assert!(error
        .details
        .iter()
        .any(|detail| detail == "stage=validate"));
    assert!(
        error.details.iter().any(|detail| {
            detail.starts_with("entry must be an object")
                && detail.contains("at /proj/nested.yml:5:")
        }),
        "details: {:?}",
        error.details
    );
}

/// T-RELOAD-02：非法文件保留上一份好树 + warn（空文件同罪），随后有效编辑生效。
#[test]
fn an_invalid_edit_keeps_the_last_good_tree_warns_and_the_next_valid_edit_applies() {
    let fx = Fixture::new("/proj/cordis.yml");
    let (applies, factory) = counted("noop");
    fx.register("noop", factory);
    fx.file(
        "/proj/base.yml",
        "- id: noop\n  name: noop\n  config:\n    value: 1\n",
    );
    let entry = fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {"path": "./base.yml"}
    }));
    let include = fx.include(&entry);
    let fiber_uid = fx.child("incl", "noop").fiber().expect("fiber").uid();
    assert_eq!(
        config_of(&fx.child("incl", "noop")),
        Some(json!({"value": 1}))
    );
    assert_eq!(applies.get(), 1);

    // 非法 YAML：refresh 不抛（只 warn），树保持上一份
    fx.file("/proj/base.yml", "invalid: [unclosed\n");
    block_on(include.refresh()).expect("refresh resolves on a bad file");
    assert_eq!(
        config_of(&fx.child("incl", "noop")),
        Some(json!({"value": 1}))
    );
    assert_eq!(
        fx.child("incl", "noop").fiber().expect("fiber").uid(),
        fiber_uid
    );
    assert_eq!(applies.get(), 1);
    assert_eq!(include.tree().expect("subtree").entries().len(), 1);
    assert!(
        fx.warnings().iter().any(|message| {
            message.contains("failed to parse config file") && message.contains("/proj/base.yml")
        }),
        "warnings: {:?}",
        fx.warnings()
    );

    // 空文件：按「不是数组」走 validate，同样保留上一份
    fx.file("/proj/base.yml", "");
    block_on(include.refresh()).expect("refresh resolves on an empty file");
    assert_eq!(
        config_of(&fx.child("incl", "noop")),
        Some(json!({"value": 1}))
    );
    assert_eq!(applies.get(), 1);
    assert!(
        fx.warnings()
            .iter()
            .any(|message| message.contains("failed to validate config file")),
        "warnings: {:?}",
        fx.warnings()
    );

    // 有效编辑：下一轮 refresh 生效
    fx.file(
        "/proj/base.yml",
        "- id: noop\n  name: noop\n  config:\n    value: 2\n",
    );
    block_on(include.refresh()).expect("refresh the valid edit");
    block_on(fx.loader.await_ready());
    assert_eq!(
        config_of(&fx.child("incl", "noop")),
        Some(json!({"value": 2}))
    );
    assert_eq!(applies.get(), 2);
}

/// T-RELOAD-03：每次切树都重放 patch —— 重读以后 patch 覆盖与 insert 行都在（与初始加载一致）。
#[test]
fn patches_are_replayed_on_every_read_so_a_reload_matches_the_initial_load() {
    let fx = Fixture::new("/proj/cordis.yml");
    let (applies, factory) = counted("noop");
    fx.register("noop", factory);
    fx.file(
        "/proj/base.yml",
        "- id: noop\n  name: noop\n  config:\n    value: base\n",
    );
    let entry = fx.create_include(json!({
        "id": "base",
        "name": "cordis:include",
        "config": {
            "path": "./base.yml",
            "patches": [
                {"id": "noop", "name": "noop", "config": {"value": "patched"}},
                {"insert": [{"id": "extra", "name": "noop"}]}
            ]
        }
    }));
    let include = fx.include(&entry);
    assert_eq!(
        config_of(&fx.child("base", "noop")),
        Some(json!({"value": "patched"}))
    );
    let extra_uid = fx
        .child("base", "extra")
        .fiber()
        .expect("inserted fiber")
        .uid();
    assert_eq!(applies.get(), 2, "noop + extra 各 apply 一次");

    fx.file(
        "/proj/base.yml",
        "- id: noop\n  name: noop\n  config:\n    value: edited\n",
    );
    block_on(include.refresh()).expect("refresh");
    block_on(fx.loader.await_ready());
    assert_eq!(
        config_of(&fx.child("base", "noop")),
        Some(json!({"value": "patched"})),
        "重读后 patch 覆盖仍在（patch 被重放）"
    );
    assert_eq!(
        fx.child("base", "extra")
            .fiber()
            .expect("inserted fiber")
            .uid(),
        extra_uid,
        "insert 行保留、不重挂"
    );
    assert_eq!(applies.get(), 2, "重读后的结果与初始加载一致：没有再 apply");
}

/// T-RELOAD-04：同一基座上层叠 patch —— 后一 patch 能配置或禁用前一 patch 插入的行。
#[test]
fn a_later_patch_layer_can_configure_or_disable_a_row_an_earlier_layer_inserted() {
    let fx = Fixture::new("/proj/cordis.yml");
    let (applies, factory) = counted("noop");
    fx.register("noop", factory);
    fx.file(
        "/proj/base.yml",
        "- id: shared\n  name: noop\n  config:\n    value: base\n",
    );
    fx.create_include(json!({
        "id": "base",
        "name": "cordis:include",
        "config": {
            "path": "./base.yml",
            "patches": [
                {"id": "shared", "config": {"value": "bundle"}},
                {"insert": [
                    {"id": "bundle-kept", "name": "noop", "config": {"value": "bundle-default"}},
                    {"id": "bundle-dropped", "name": "noop"}
                ]},
                {"id": "bundle-kept", "config": {"value": "user"}},
                {"id": "bundle-dropped", "disabled": true}
            ]
        }
    }));
    assert_eq!(
        config_of(&fx.child("base", "shared")),
        Some(json!({"value": "bundle"}))
    );
    assert_eq!(
        config_of(&fx.child("base", "bundle-kept")),
        Some(json!({"value": "user"}))
    );
    let dropped = fx.child("base", "bundle-dropped");
    assert!(dropped.options().disabled());
    assert!(dropped.fiber().is_none(), "被后一层禁用的行不启动 fiber");
    assert_eq!(applies.get(), 2, "shared + bundle-kept 各 apply 一次");
}

/// S-LD-02：匿名条目按「形状相同 + 同父」复用旧 id（改邻居不重挂）；改形状的拿新 id；新 id 只在内存。
#[test]
fn anonymous_entries_reuse_ids_by_shape_and_parent_and_ids_stay_out_of_the_file() {
    let fx = Fixture::new("/proj/cordis.yml");
    let (a_applies, a_factory) = counted("counted-a");
    let (b_applies, b_factory) = counted("counted-b");
    fx.register("counted-a", a_factory);
    fx.register("counted-b", b_factory);
    let first =
        "- name: counted-a\n  config:\n    value: 1\n- name: counted-b\n  config:\n    value: 2\n";
    fx.file("/proj/base.yml", first);
    let entry = fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {"path": "./base.yml"}
    }));
    let include = fx.include(&entry);
    let subtree = include.tree().expect("subtree");
    let a = find_by_name(&subtree, "counted-a").expect("a");
    let b = find_by_name(&subtree, "counted-b").expect("b");
    let a_id = a.options().id().expect("a id").to_owned();
    let b_id = b.options().id().expect("b id").to_owned();
    assert_ne!(a_id, b_id);
    assert_eq!(a_id.len(), 8, "8 位十六进制 id");
    let a_fiber = a.fiber().expect("a fiber");
    assert_eq!(
        fx.content("/proj/base.yml").as_deref(),
        Some(first),
        "分配的 id 只在内存，不写回文件"
    );

    // 改邻居 b 的形状：b 换新 id（旧 fiber 停掉）；a 复用旧 id（不重挂）。
    let second =
        "- name: counted-a\n  config:\n    value: 1\n- name: counted-b\n  config:\n    value: 3\n";
    fx.file("/proj/base.yml", second);
    block_on(include.refresh()).expect("refresh");
    block_on(fx.loader.await_ready());
    let subtree = include.tree().expect("subtree");
    let a_after = find_by_name(&subtree, "counted-a").expect("a after");
    let b_after = find_by_name(&subtree, "counted-b").expect("b after");
    assert_eq!(
        a_after.options().id(),
        Some(a_id.as_str()),
        "形状相同 + 同父的匿名条目复用旧 id"
    );
    assert_eq!(
        a_after.fiber().expect("a fiber").uid(),
        a_fiber.uid(),
        "改邻居不重挂 a"
    );
    assert_eq!(a_applies.get(), 1);
    assert_ne!(
        b_after.options().id(),
        Some(b_id.as_str()),
        "形状变了的匿名条目拿新 id"
    );
    assert_eq!(b_applies.get(), 2, "b 换 id 之后重挂（旧 b 停、新 b 起）");
    assert_eq!(config_of(&a_after), Some(json!({"value": 1})));
    assert_eq!(config_of(&b_after), Some(json!({"value": 3})));
    assert_eq!(
        fx.content("/proj/base.yml").as_deref(),
        Some(second),
        "新 id 同样只在内存"
    );
}

/// S-LD-02（同父）：group 里的匿名子条目也按「形状相同 + 同父」复用；改一个子项不重挂兄弟。
#[test]
fn anonymous_group_children_reuse_ids_within_the_same_parent() {
    let fx = Fixture::new("/proj/cordis.yml");
    let (a_applies, a_factory) = counted("counted-a");
    let (b_applies, b_factory) = counted("counted-b");
    fx.register("counted-a", a_factory);
    fx.register("counted-b", b_factory);
    let first = "- id: g\n  name: cordis:group\n  group: true\n  config:\n    - name: counted-a\n      config:\n        value: 1\n    - name: counted-b\n      config:\n        value: 2\n";
    fx.file("/proj/base.yml", first);
    let entry = fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {"path": "./base.yml"}
    }));
    let include = fx.include(&entry);
    let subtree = include.tree().expect("subtree");
    let a = find_by_name(&subtree, "counted-a").expect("a");
    let a_id = a.options().id().expect("a id").to_owned();
    let a_fiber = a.fiber().expect("a fiber");
    assert_eq!(a_applies.get(), 1);

    let second = "- id: g\n  name: cordis:group\n  group: true\n  config:\n    - name: counted-a\n      config:\n        value: 1\n    - name: counted-b\n      config:\n        value: 5\n";
    fx.file("/proj/base.yml", second);
    block_on(include.refresh()).expect("refresh");
    block_on(fx.loader.await_ready());
    let subtree = include.tree().expect("subtree");
    let a_after = find_by_name(&subtree, "counted-a").expect("a after");
    assert_eq!(
        a_after.options().id(),
        Some(a_id.as_str()),
        "同父同形状复用旧 id"
    );
    assert_eq!(
        a_after.fiber().expect("a fiber").uid(),
        a_fiber.uid(),
        "改兄弟不重挂"
    );
    assert_eq!(a_applies.get(), 1);
    assert_eq!(b_applies.get(), 2);
}

/// S-LD-10：只改一条 entry 的 config → 只有它的 fiber 重挂；邻居不重挂。
#[test]
fn changing_one_entry_config_remounts_only_that_fiber() {
    let fx = Fixture::new("/proj/cordis.yml");
    let (a_applies, a_factory) = counted("counted-a");
    let (b_applies, b_factory) = counted("counted-b");
    fx.register("counted-a", a_factory);
    fx.register("counted-b", b_factory);
    fx.file(
        "/proj/base.yml",
        "- id: a\n  name: counted-a\n  config:\n    value: 1\n- id: b\n  name: counted-b\n  config:\n    value: 1\n",
    );
    let entry = fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {"path": "./base.yml"}
    }));
    let include = fx.include(&entry);
    let b_fiber = fx.child("incl", "b").fiber().expect("b fiber");
    let b_revision = b_fiber.revision();
    assert_eq!((a_applies.get(), b_applies.get()), (1, 1));

    fx.file(
        "/proj/base.yml",
        "- id: a\n  name: counted-a\n  config:\n    value: 2\n- id: b\n  name: counted-b\n  config:\n    value: 1\n",
    );
    block_on(include.refresh()).expect("refresh");
    block_on(fx.loader.await_ready());
    assert_eq!(a_applies.get(), 2, "只有改了 config 的 a 重挂");
    assert_eq!(b_applies.get(), 1, "邻居不改就不重挂");
    assert_eq!(
        fx.child("incl", "b").fiber().expect("b fiber").revision(),
        b_revision,
        "b 的 fiber 轮次没动"
    );
    assert_eq!(config_of(&fx.child("incl", "a")), Some(json!({"value": 2})));
}

/// T-RELOAD-05：配置被 schema 拒绝后保留上一份 fiber 配置（options 记被拒的值），随后有效编辑可重试。
#[test]
fn a_schema_rejection_keeps_the_previous_fiber_config_and_a_valid_edit_retries() {
    let fx = Fixture::new("/proj/cordis.yml");
    fx.register("validated", plugin_factory(|| ValidatedPlugin));
    fx.file(
        "/proj/base.yml",
        "- id: web\n  name: validated\n  config:\n    value: 1\n",
    );
    let entry = fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {"path": "./base.yml"}
    }));
    let include = fx.include(&entry);
    let web = fx.child("incl", "web");
    assert_eq!(
        web.fiber().expect("web fiber").config_effective(),
        Some(json!({"value": 1}))
    );
    assert_eq!(fx.ctx.get(&VALIDATED_KEY).map(|value| *value), Some(1));

    // 被 schema 拒绝的编辑：options 记新值、旧 fiber 配置与服务值都保留
    fx.file(
        "/proj/base.yml",
        "- id: web\n  name: validated\n  config:\n    value: invalid\n",
    );
    block_on(include.refresh()).expect("refresh resolves");
    block_on(fx.loader.await_ready());
    let web = fx.child("incl", "web");
    assert_eq!(
        config_of(&web),
        Some(json!({"value": "invalid"})),
        "options 记着被拒的值"
    );
    assert_eq!(
        web.fiber().expect("web fiber").config_effective(),
        Some(json!({"value": 1})),
        "旧 fiber 配置保留"
    );
    assert_eq!(
        fx.ctx.get(&VALIDATED_KEY).map(|value| *value),
        Some(1),
        "旧服务值保留"
    );
    assert!(
        fx.errors().iter().any(|message| {
            message.contains("invalid config:") && message.contains("/proj/base.yml")
        }),
        "拒绝的 error 带配置位置: {:?}",
        fx.errors()
    );

    // 有效编辑重试成功
    fx.file(
        "/proj/base.yml",
        "- id: web\n  name: validated\n  config:\n    value: 2\n",
    );
    block_on(include.refresh()).expect("refresh");
    block_on(fx.loader.await_ready());
    let web = fx.child("incl", "web");
    assert_eq!(
        web.fiber().expect("web fiber").config_effective(),
        Some(json!({"value": 2}))
    );
    assert_eq!(fx.ctx.get(&VALIDATED_KEY).map(|value| *value), Some(2));
}

/// T-RELOAD-06：启动后组合里共享同一 isolate label 的一组行落在同一个 realm。
#[test]
fn a_group_in_the_included_file_shares_one_isolate_realm_between_its_rows() {
    let fx = Fixture::new("/proj/cordis.yml");
    let seen = Rc::new(RefCell::new(None));
    fx.register("realm-provider", plugin_factory(|| RealmProvider));
    let consumer_slot = seen.clone();
    fx.register(
        "realm-consumer",
        plugin_factory(move || RealmConsumer {
            seen: consumer_slot.clone(),
        }),
    );
    fx.file(
        "/proj/base.yml",
        "- id: realm\n  name: cordis:group\n  isolate:\n    demoRealmSvc: true\n  config:\n    - id: provider\n      name: realm-provider\n      config: 7\n    - id: consumer\n      name: realm-consumer\n",
    );
    fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {"path": "./base.yml"}
    }));
    let provider = fx.child("incl", "provider");
    let consumer = fx.child("incl", "consumer");
    settle_entry(&provider);
    settle_entry(&consumer);
    assert_eq!(
        *seen.borrow(),
        Some(7),
        "consumer 在同一个 realm 里看到 provider 的服务"
    );
    let label = provider
        .ctx()
        .scope_label("demoRealmSvc")
        .expect("group 的 isolate 表落到 ctx 链上");
    assert_eq!(consumer.ctx().scope_label("demoRealmSvc"), Some(label));
    assert!(fx.ctx.get(&REALM_KEY).is_none(), "服务不在根 realm 里");
}

/// refresh 是唯一外部触发；内容没变是 no-op（不重挂、不重新 apply）。
#[test]
fn refresh_is_the_only_trigger_and_an_unchanged_file_is_a_no_op() {
    let fx = Fixture::new("/proj/cordis.yml");
    let (applies, factory) = counted("noop");
    fx.register("noop", factory);
    fx.file(
        "/proj/base.yml",
        "- id: noop\n  name: noop\n  config:\n    value: 1\n",
    );
    let entry = fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {"path": "./base.yml"}
    }));
    let include = fx.include(&entry);
    assert_eq!(applies.get(), 1);

    // 改了文件但不调 refresh：没有文件监听，树保持原样
    fx.file(
        "/proj/base.yml",
        "- id: noop\n  name: noop\n  config:\n    value: 2\n",
    );
    assert_eq!(
        config_of(&fx.child("incl", "noop")),
        Some(json!({"value": 1})),
        "不做文件监听：refresh 之前不生效"
    );
    assert_eq!(applies.get(), 1);

    block_on(include.refresh()).expect("refresh");
    block_on(fx.loader.await_ready());
    assert_eq!(
        config_of(&fx.child("incl", "noop")),
        Some(json!({"value": 2}))
    );
    assert_eq!(applies.get(), 2);

    // 内容相同再 refresh：no-op
    block_on(include.refresh()).expect("refresh again");
    block_on(fx.loader.await_ready());
    assert_eq!(applies.get(), 2, "内容没变：不重挂、不重新 apply");
}

/// 构造时 `ensure_insert_ids`：patch 的 `insert` 匿名条目拿到 id，重读时复用同一 id / fiber。
#[test]
fn patch_inserts_get_ids_at_construction_so_anonymous_inserted_rows_keep_their_fiber() {
    let fx = Fixture::new("/proj/cordis.yml");
    let (inserted_applies, inserted_factory) = counted("inserted");
    let (base_applies, base_factory) = counted("base");
    fx.register("inserted", inserted_factory);
    fx.register("base", base_factory);
    fx.file(
        "/proj/base.yml",
        "- id: base-row\n  name: base\n  config:\n    value: 1\n",
    );
    let entry = fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {
            "path": "./base.yml",
            "patches": [{"insert": [{"name": "inserted", "config": {"value": "row"}}]}]
        }
    }));
    let include = fx.include(&entry);
    let subtree = include.tree().expect("subtree");
    let inserted = find_by_name(&subtree, "inserted").expect("inserted row");
    let inserted_id = inserted
        .options()
        .id()
        .expect("insert id assigned")
        .to_owned();
    assert_eq!(inserted_id.len(), 8, "8 位十六进制 id");
    let inserted_uid = inserted.fiber().expect("inserted fiber").uid();
    assert_eq!(inserted_applies.get(), 1);

    fx.file(
        "/proj/base.yml",
        "- id: base-row\n  name: base\n  config:\n    value: 2\n",
    );
    block_on(include.refresh()).expect("refresh");
    block_on(fx.loader.await_ready());
    let subtree = include.tree().expect("subtree");
    let inserted_after = find_by_name(&subtree, "inserted").expect("inserted row after");
    assert_eq!(
        inserted_after.options().id(),
        Some(inserted_id.as_str()),
        "insert 行的 id 在构造时定下、跨轮稳定"
    );
    assert_eq!(
        inserted_after.fiber().expect("inserted fiber").uid(),
        inserted_uid,
        "insert 行不重挂"
    );
    assert_eq!(inserted_applies.get(), 1);
    assert_eq!(base_applies.get(), 2, "只有 file 行变了才重挂");
}

/// `.json` 文件走同一条解析（位置与形状校验口径一致）。
#[test]
fn json_include_files_go_through_the_same_parse_chain() {
    let fx = Fixture::new("/proj/cordis.yml");
    let (applies, factory) = counted("noop");
    fx.register("noop", factory);
    fx.file(
        "/proj/base.json",
        r#"[{"id": "noop", "name": "noop", "config": {"value": 1}}]"#,
    );
    fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {"path": "./base.json"}
    }));
    assert_eq!(
        config_of(&fx.child("incl", "noop")),
        Some(json!({"value": 1}))
    );
    assert_eq!(applies.get(), 1);
}
