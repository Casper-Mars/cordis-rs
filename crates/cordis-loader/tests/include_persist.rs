//! `cordis:include` 的 journal 接线与持久化（L6 / L3；设计 §8.3 / §8.4 / §10.1；S-FS-03 / S-FS-04；
//! `scripts/cordis-include-journal.spec.ts` 的未覆盖条目、T-LV-09 / T-LV-10 / T-LV-12 的 include 面）。
//!
//! ## 覆盖哪些上游用例
//!
//! - `merges independent file and runtime edits with refresh-first / update-first ordering`：
//!   `independent_file_and_runtime_edits_merge_in_either_order`；
//! - `lets the file win a conflicting config edit and reports the conflict`：
//!   `the_file_wins_a_conflicting_config_edit_and_reports_the_conflict`（S-FS-02 的接线面）；
//! - `retains unsaved edits across a missing or invalid file and clears failure after recovery`：
//!   `unsaved_edits_survive_a_missing_or_invalid_file_and_clear_after_recovery`；
//! - `routes patch-owned fields and inserted rows into the parent file`：
//!   `routes_patch_owned_fields_and_inserted_rows_into_the_parent_file`；
//! - `retains read-only file changes until a writable retry succeeds`：
//!   `read_only_file_changes_survive_until_a_writable_retry_succeeds`；
//! - `preserves file text on file-driven removal and drains runtime edits before shutdown`：
//!   `file_driven_removal_keeps_file_text_and_stop_drains_runtime_edits`（S-FS-04）；
//! - `keeps persisted runtime edits when the Include config changes`：
//!   `include_config_changes_keep_persisted_runtime_edits`；
//! - `keeps generated ids and fibers for anonymous file and inserted rows across updates`：
//!   `include_config_updates_keep_generated_ids_and_fibers`；
//! - `persists a row moved into the Include from another tree as a complete creation`：
//!   `a_row_moved_into_the_include_is_persisted_as_a_complete_creation`；
//! - 上游 `rejects a cross-tree move onto an id the destination already holds` 与
//!   `transfers the members of a group moved into the Include` 的数据层已由 entry tree 卡覆盖
//!   （`tests/tree.rs` 的 `cross_tree_move_onto_an_occupied_id_leaves_both_trees_unchanged` /
//!   `moving_a_group_transfers_its_members_and_subgroup_tree`），这里不重复；
//! - T-LV-09 / T-LV-10 / T-LV-12 的 include 面：
//!   `t_lv_09_include_reloads_real_yaml_and_persists_plain_values`、
//!   `t_lv_10_include_patch_update_commits_volatile_children_without_remounting`、
//!   `t_lv_12_include_file_volatile_update_parses_through_the_config_hook_only`；
//! - 约定面：`loader/config-update` 在树侧变更进入 journal 之前的发点
//!   （`loader_config_update_fires_before_the_include_journal_records_the_change`）；
//!   S-FS-03 的 Stale 分支（`a_stale_write_rereads_and_merges_instead_of_overwriting`）。

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::internal::{self, ConfigEvent, UpdateDecision, UpdateEvent};
use cordis_core::schema::{ConfigPath, Volatile};
use cordis_core::{
    Config, Context, CordisError, ErrorCode, FiberState, Hook, LocalBoxFuture, LogLevel, LogRecord,
    LogSink, Plugin,
};
use cordis_loader::entry::{Entry, EntryOptions};
use cordis_loader::events;
use cordis_loader::fs::{FileError, FileStore, MemoryFileStore, WriteOutcome};
use cordis_loader::include::Include;
use cordis_loader::loader::{Loader, LoaderPlugin, LOADER_KEY};
use cordis_loader::resolve::{plugin_factory, PluginFactory, StaticResolver};
use cordis_loader::tree::{EntryTree, TargetGroup};
use cordis_loader::value::ConfigValue;
use serde_json::{json, Value};

// ---------- 夹具 ----------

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

fn settle_entry(entry: &Rc<Entry>) {
    if let Some(fiber) = entry.fiber() {
        block_on(fiber.await_settled()).expect("fiber should settle without an error");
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
        let store = Rc::new(MemoryFileStore::new());
        Self::with_store(store.clone(), store, base_url)
    }

    /// 换一份 `FileStore`（Stale 竞态用包装 store），内存句柄仍是同一个。
    fn with_store(
        file_store: Rc<dyn FileStore>,
        store: Rc<MemoryFileStore>,
        base_url: &str,
    ) -> Self {
        let ctx = Context::root();
        let resolver = Rc::new(StaticResolver::new(|_dir: &Path| false));
        let logs = Rc::new(RefCell::new(Vec::new()));
        ctx.install_log_sink(Rc::new(RecordingSink {
            records: logs.clone(),
        }));
        let fiber = ctx
            .plugin(
                LoaderPlugin::new(file_store, resolver.clone()),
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

    fn json(&self, path: &str) -> Value {
        serde_json::from_str(&self.content(path).expect("file exists")).expect("valid json")
    }

    fn create_include(&self, options: Value) -> Rc<Entry> {
        let tree = self.loader.entry_tree().clone();
        let id = block_on(tree.create(EntryOptions::from_json(&options), None, None))
            .expect("create the include entry");
        let entry = tree.resolve(&id).expect("include entry");
        settle_entry(&entry);
        block_on(self.loader.await_ready());
        entry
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

    fn update_child(&self, tree: &EntryTree, id: &str, options: Value) {
        block_on(tree.update(id, EntryOptions::from_json(&options), None, None))
            .expect("update child entry");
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

fn row(id: &str, value: i64) -> Value {
    json!({"id": id, "name": "example", "config": {"value": value}})
}

fn rows(rows: &[Value]) -> String {
    serde_json::to_string(rows).expect("serialize rows")
}

/// 普通 `Value` 配置的示例插件：只记 apply 次数。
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

// ---------- volatile 配置夹具（T-LV-09 / 10 / 12 的 include 面） ----------

/// 混合普通 / volatile 字段的配置（与 `tests/volatile_update.rs` 的 `LiveConfig` 同形）。
#[derive(Clone, Debug, Config)]
struct LiveConfig {
    #[config(default = json!("fixed"))]
    fixed: String,
    #[config(default = json!("hello"))]
    title: Volatile<String>,
    #[config(default = json!(1), min = 0)]
    count: Volatile<u32>,
}

/// 记录配置 / apply 次数 / config hook / update hook / volatile-update 通知的 live 插件。
struct LiveProbe {
    configs: Rc<RefCell<Vec<LiveConfig>>>,
    applies: Rc<Cell<usize>>,
    resolves: Rc<Cell<usize>>,
    updates: Rc<Cell<usize>>,
    notified: Rc<RefCell<Vec<Vec<ConfigPath>>>>,
    trace: Rc<RefCell<Vec<&'static str>>>,
}

impl Plugin for LiveProbe {
    type Config = LiveConfig;

    fn name(&self) -> &str {
        "live"
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        config: LiveConfig,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        self.applies.set(self.applies.get() + 1);
        self.configs.borrow_mut().push(config);
        let resolves = self.resolves.clone();
        let updates = self.updates.clone();
        let notified = self.notified.clone();
        let trace = self.trace.clone();
        let trace_notify = self.trace.clone();
        Box::pin(async move {
            ctx.on(
                internal::config(),
                Hook::waterfall::<Value, _>(move |_event: &ConfigEvent, next| {
                    resolves.set(resolves.get() + 1);
                    trace.borrow_mut().push("resolve");
                    next.call()
                }),
            )?;
            ctx.on(
                internal::update(),
                Hook::waterfall::<UpdateDecision, _>(move |_event: &UpdateEvent, next| {
                    updates.set(updates.get() + 1);
                    next.call()
                }),
            )?;
            ctx.on(
                events::volatile_update(),
                Hook::plain(move |paths: &Vec<ConfigPath>| {
                    notified.borrow_mut().push(paths.clone());
                    trace_notify.borrow_mut().push("notify");
                    Ok(())
                }),
            )?;
            Ok(())
        })
    }
}

struct LiveProbeState {
    configs: Rc<RefCell<Vec<LiveConfig>>>,
    applies: Rc<Cell<usize>>,
    resolves: Rc<Cell<usize>>,
    updates: Rc<Cell<usize>>,
    notified: Rc<RefCell<Vec<Vec<ConfigPath>>>>,
    trace: Rc<RefCell<Vec<&'static str>>>,
}

impl LiveProbeState {
    fn new() -> Self {
        Self {
            configs: Rc::new(RefCell::new(Vec::new())),
            applies: Rc::new(Cell::new(0)),
            resolves: Rc::new(Cell::new(0)),
            updates: Rc::new(Cell::new(0)),
            notified: Rc::new(RefCell::new(Vec::new())),
            trace: Rc::new(RefCell::new(Vec::new())),
        }
    }

    fn factory(&self) -> Rc<dyn PluginFactory> {
        let configs = self.configs.clone();
        let applies = self.applies.clone();
        let resolves = self.resolves.clone();
        let updates = self.updates.clone();
        let notified = self.notified.clone();
        let trace = self.trace.clone();
        plugin_factory(move || LiveProbe {
            configs: configs.clone(),
            applies: applies.clone(),
            resolves: resolves.clone(),
            updates: updates.clone(),
            notified: notified.clone(),
            trace: trace.clone(),
        })
    }
}

fn config_path(key: &str) -> ConfigPath {
    ConfigPath::from_segments([cordis_core::schema::PathSeg::Key(key.to_owned())])
}

// ---------- 用例 ----------

/// 上游 `merges independent file and runtime edits with refresh-first / update-first ordering`：
/// 文件改 b、运行时改 a，两种顺序都合并成 [a=2, b=3]。
#[test]
fn independent_file_and_runtime_edits_merge_in_either_order() {
    for refresh_first in [true, false] {
        let fx = Fixture::new("/proj/cordis.yml");
        fx.register("example", counted("example").1);
        fx.file("/proj/root.json", &rows(&[row("a", 1), row("b", 1)]));
        let entry = fx.create_include(json!({
            "id": "incl",
            "name": "cordis:include",
            "config": {"path": "./root.json"}
        }));
        let include = fx.include(&entry);
        let tree = include.tree().expect("subtree");

        fx.file("/proj/root.json", &rows(&[row("a", 1), row("b", 3)]));
        if refresh_first {
            block_on(include.refresh()).expect("refresh");
            fx.update_child(&tree, "a", json!({"config": {"value": 2}}));
        } else {
            fx.update_child(&tree, "a", json!({"config": {"value": 2}}));
            block_on(include.refresh()).expect("refresh");
        }
        block_on(include.flush()).expect("flush");

        assert_eq!(
            fx.child("incl", "a")
                .fiber()
                .expect("a fiber")
                .config_effective(),
            Some(json!({"value": 2})),
            "refresh_first={refresh_first}"
        );
        assert_eq!(
            fx.child("incl", "b")
                .fiber()
                .expect("b fiber")
                .config_effective(),
            Some(json!({"value": 3})),
            "refresh_first={refresh_first}"
        );
        assert_eq!(
            fx.json("/proj/root.json"),
            json!([row("a", 2), row("b", 3)]),
            "refresh_first={refresh_first}"
        );
    }
}

/// 上游 `lets the file win a conflicting config edit and reports the conflict`：文件与内存改了
/// 同一键 → 文件赢、journal 冲突键删掉、记 `config conflict in <file>: entry <id> …; file wins`。
#[test]
fn the_file_wins_a_conflicting_config_edit_and_reports_the_conflict() {
    let fx = Fixture::new("/proj/cordis.yml");
    fx.register("example", counted("example").1);
    fx.file("/proj/root.json", &rows(&[row("a", 1)]));
    let entry = fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {"path": "./root.json"}
    }));
    let include = fx.include(&entry);
    let tree = include.tree().expect("subtree");

    fx.file("/proj/root.json", &rows(&[row("a", 3)]));
    fx.update_child(&tree, "a", json!({"config": {"value": 2}}));
    block_on(include.flush()).expect("flush");

    assert_eq!(
        fx.child("incl", "a")
            .fiber()
            .expect("a fiber")
            .config_effective(),
        Some(json!({"value": 3})),
        "文件的值生效"
    );
    assert_eq!(fx.json("/proj/root.json"), json!([row("a", 3)]));
    let errors = fx.errors();
    assert!(
        errors.iter().any(|line| {
            line == "config conflict in /proj/root.json: entry a key \"config\" modified both in file and at runtime; file wins"
        }),
        "unexpected errors: {errors:?}"
    );
}

/// 上游 `retains unsaved edits across a missing or invalid file and clears failure after recovery`：
/// 缺文件 / 非法文件下 journal 不丢、flush 报错；文件恢复后重读 + 写回合并结果并清掉失败。
#[test]
fn unsaved_edits_survive_a_missing_or_invalid_file_and_clear_after_recovery() {
    let fx = Fixture::new("/proj/cordis.yml");
    fx.register("example", counted("example").1);
    fx.file("/proj/root.json", &rows(&[row("a", 1)]));
    let entry = fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {"path": "./root.json"}
    }));
    let include = fx.include(&entry);
    let tree = include.tree().expect("subtree");

    // 缺文件：写回预读 NotFound → 只 warn、保留 journal；flush 报「还有 1 条未落盘改动」。
    fx.update_child(&tree, "a", json!({"config": {"value": 2}}));
    fx.store.fail_next_read(FileError::NotFound);
    let error = block_on(include.flush()).expect_err("flush should report unsaved changes");
    assert_eq!(error.code, ErrorCode::LoaderPersistence);
    assert!(
        error.message.contains("unsaved change"),
        "unexpected message: {}",
        error.message
    );
    assert!(
        fx.warnings().iter().any(|line| line
            == "config file /proj/root.json is missing, 1 pending change(s) kept in memory"),
        "unexpected warnings: {:?}",
        fx.warnings()
    );
    assert_eq!(
        fx.child("incl", "a")
            .fiber()
            .expect("a fiber")
            .config_effective(),
        Some(json!({"value": 2})),
        "内存里的运行时改动仍在"
    );

    // 非法文件：refresh 报 parse 失败（保留上一份好树），文件不被覆盖。
    fx.file("/proj/root.json", "{");
    let error = block_on(include.refresh()).expect_err("refresh should surface the parse failure");
    assert_eq!(error.code, ErrorCode::LoaderConfigFile);
    assert!(
        error
            .message
            .contains("failed to parse config file /proj/root.json"),
        "unexpected message: {}",
        error.message
    );
    assert_eq!(fx.content("/proj/root.json").as_deref(), Some("{"));

    // 恢复成有效文件（含另一条编辑）：重读对账、写回合并结果、flush 成功并清错。
    fx.file("/proj/root.json", &rows(&[row("a", 1), row("b", 1)]));
    block_on(include.refresh()).expect("refresh after recovery");
    block_on(include.flush()).expect("flush after recovery");
    block_on(fx.loader.await_ready());
    assert_eq!(
        fx.json("/proj/root.json"),
        json!([row("a", 2), row("b", 1)]),
        "恢复后写回合并结果"
    );
    assert_eq!(
        fx.child("incl", "a")
            .fiber()
            .expect("a fiber")
            .config_effective(),
        Some(json!({"value": 2}))
    );
    assert_eq!(
        fx.child("incl", "b")
            .fiber()
            .expect("b fiber")
            .config_effective(),
        Some(json!({"value": 1}))
    );
}

/// 上游 `routes patch-owned fields and inserted rows into the parent file`：嵌套 include 的
/// patch 归属字段（a 的 disabled）与 insert 行（b 的 config）路由回**父 include 的**配置文件，
/// 子文件字节不动。
#[test]
fn routes_patch_owned_fields_and_inserted_rows_into_the_parent_file() {
    let fx = Fixture::new("/proj/cordis.yml");
    let (applies, factory) = counted("example");
    fx.register("example", factory);
    fx.file("/proj/root.json", "[]");
    let inner = rows(&[row("a", 1)]);
    fx.file("/proj/inner.json", &inner);
    let entry = fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {"path": "./root.json"}
    }));
    let outer = fx.include(&entry);
    let outer_tree = outer.tree().expect("outer subtree");
    let nested_id = block_on(outer_tree.create(
        EntryOptions::from_json(&json!({
            "id": "child",
            "name": "cordis:include",
            "config": {
                "path": "./inner.json",
                "patches": [
                    {"id": "a", "disabled": true},
                    {"insert": [row("b", 1)]}
                ]
            }
        })),
        None,
        None,
    ))
    .expect("create nested include");
    assert_eq!(nested_id, "incl:child");
    settle_entry(&outer_tree.resolve("child").expect("nested entry"));
    block_on(fx.loader.await_ready());
    let nested_entry = outer_tree.resolve("child").expect("nested entry");
    let child = Include::from_tree(&nested_entry.subtree().expect("nested subtree"))
        .expect("nested include handle");
    let child_tree = child.tree().expect("child tree");
    assert_eq!(
        applies.get(),
        1,
        "a 被 patch 禁用（不 apply）、insert 的 b apply 一次"
    );

    fx.update_child(&child_tree, "a", json!({"disabled": false}));
    fx.update_child(&child_tree, "b", json!({"config": {"value": 2}}));
    block_on(child.flush()).expect("child flush");
    block_on(outer.flush()).expect("outer flush");
    block_on(fx.loader.await_ready());
    block_on(child.flush()).expect("child flush after config update");
    block_on(fx.loader.await_ready());

    assert_eq!(
        fx.content("/proj/inner.json").as_deref(),
        Some(inner.as_str()),
        "patch 归属的改动不写子文件"
    );
    assert_eq!(
        fx.json("/proj/root.json"),
        json!([{
            "id": "child",
            "name": "cordis:include",
            "config": {
                "path": "./inner.json",
                "patches": [
                    {"id": "a", "disabled": false},
                    {"insert": [row("b", 2)]}
                ]
            }
        }]),
        "patch 改动写回父 include 的配置文件"
    );
    assert_eq!(
        fx.child("incl:child", "a")
            .fiber()
            .expect("a fiber")
            .config_effective(),
        Some(json!({"value": 1})),
        "a 仍是子文件里的值"
    );
    assert_eq!(
        fx.child("incl:child", "b")
            .fiber()
            .expect("b fiber")
            .config_effective(),
        Some(json!({"value": 2}))
    );
}

/// 上游 `retains read-only file changes until a writable retry succeeds`：只读 → restore +
/// warn、journal 保留、flush 报 unsaved；恢复可写后下一次 flush 写成功。
#[test]
fn read_only_file_changes_survive_until_a_writable_retry_succeeds() {
    let fx = Fixture::new("/proj/cordis.yml");
    fx.register("example", counted("example").1);
    fx.file("/proj/root.json", &rows(&[row("a", 1)]));
    let entry = fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {"path": "./root.json"}
    }));
    let include = fx.include(&entry);
    let tree = include.tree().expect("subtree");

    fx.store.set_read_only("/proj/root.json", true);
    fx.update_child(&tree, "a", json!({"config": {"value": 2}}));
    let error = block_on(include.flush()).expect_err("flush should report unsaved changes");
    assert_eq!(error.code, ErrorCode::LoaderPersistence);
    assert!(
        error.message.contains("unsaved change"),
        "unexpected message: {}",
        error.message
    );
    assert!(
        fx.warnings().iter().any(|line| line
            == "config file /proj/root.json is read-only, 1 pending change(s) kept in memory"),
        "unexpected warnings: {:?}",
        fx.warnings()
    );
    assert_eq!(
        fx.json("/proj/root.json"),
        json!([row("a", 1)]),
        "文件没被写"
    );
    assert_eq!(
        fx.child("incl", "a")
            .fiber()
            .expect("a fiber")
            .config_effective(),
        Some(json!({"value": 2}))
    );

    fx.store.set_read_only("/proj/root.json", false);
    block_on(include.flush()).expect("flush after writable");
    assert_eq!(fx.json("/proj/root.json"), json!([row("a", 2)]));
}

/// 上游 `preserves file text on file-driven removal and drains runtime edits before shutdown`：
/// 文件驱动的移除不重写文件（保留原文本）；`stop()` 先把运行时改动写盘再停子树；停完 refresh 是
/// no-op（S-FS-04）。
#[test]
fn file_driven_removal_keeps_file_text_and_stop_drains_runtime_edits() {
    let fx = Fixture::new("/proj/cordis.yml");
    let (applies, factory) = counted("example");
    fx.register("example", factory);
    fx.file("/proj/root.json", &rows(&[row("a", 1), row("b", 1)]));
    let entry = fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {"path": "./root.json"}
    }));
    let include = fx.include(&entry);
    let tree = include.tree().expect("subtree");
    assert_eq!(applies.get(), 2);

    let edited = "[\n    {\n        \"id\": \"a\",\n        \"name\": \"example\",\n        \"config\": {\n            \"value\": 1\n        }\n    }\n]\n";
    fx.file("/proj/root.json", edited);
    block_on(include.refresh()).expect("refresh");
    assert!(tree.resolve("b").is_err(), "文件驱动的移除把 b 从树里摘掉");
    assert_eq!(
        fx.content("/proj/root.json").as_deref(),
        Some(edited),
        "只读不写：文件文本原样保留"
    );

    // 运行时改 a，stop() 最后一次 flush 把它写盘，然后停子树。
    fx.update_child(&tree, "a", json!({"config": {"value": 2}}));
    block_on(include.stop());
    assert_eq!(
        fx.json("/proj/root.json"),
        json!([row("a", 2)]),
        "stop 前的运行时改动写盘"
    );
    assert!(
        include.tree().expect("subtree").entries().is_empty(),
        "stop 停掉子树 entry"
    );
    assert!(fx.child_fiber_inactive("incl", "a"));

    // disposed 之后 refresh 是 no-op：不读文件（放了读失败陷阱）、不再跑 apply。
    fx.file("/proj/root.json", &rows(&[row("a", 5), row("c", 1)]));
    fx.store.fail_next_read(FileError::Other(
        "refresh after stop must be a no-op".into(),
    ));
    let warnings_before = fx.warnings().len();
    block_on(include.refresh()).expect("refresh after stop");
    assert_eq!(
        fx.warnings().len(),
        warnings_before,
        "disposed 后 refresh 不读也不 warn"
    );
    assert_eq!(
        fx.content("/proj/root.json").as_deref(),
        Some(rows(&[row("a", 5), row("c", 1)]).as_str()),
        "disposed 后 refresh 不写文件"
    );
}

impl Fixture {
    fn child_fiber_inactive(&self, include_id: &str, id: &str) -> bool {
        let Ok(child) = self
            .loader
            .entry_tree()
            .resolve(&format!("{include_id}:{id}"))
        else {
            return true;
        };
        match child.fiber() {
            None => true,
            Some(fiber) => fiber.uid().is_none() || fiber.state() != FiberState::Active,
        }
    }
}

/// 上游 `keeps persisted runtime edits when the Include config changes`：已写盘的运行时改动
/// （a disabled）在 Include 自己的配置更新（enable_logs）后仍在（树与文件都保留）。
#[test]
fn include_config_changes_keep_persisted_runtime_edits() {
    let fx = Fixture::new("/proj/cordis.yml");
    fx.register("example", counted("example").1);
    fx.file("/proj/root.json", &rows(&[row("a", 1)]));
    let entry = fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {"path": "./root.json"}
    }));
    let include = fx.include(&entry);
    let tree = include.tree().expect("subtree");

    fx.update_child(&tree, "a", json!({"disabled": true}));
    block_on(include.flush()).expect("flush");
    let expected = json!([{
        "id": "a",
        "name": "example",
        "config": {"value": 1},
        "disabled": true
    }]);
    assert_eq!(fx.json("/proj/root.json"), expected);

    // Include 配置变化（同一个 path，只加 enable_logs）：hook 换配置 + 排应用并 Retain。
    let loader_tree = fx.loader.entry_tree().clone();
    block_on(loader_tree.update(
        "incl",
        EntryOptions::from_json(&json!({
            "config": {"path": "./root.json", "enable_logs": true}
        })),
        None,
        None,
    ))
    .expect("update include config");
    block_on(include.flush()).expect("flush after config change");

    let child = fx.child("incl", "a");
    let state = child.fiber().map(|fiber| fiber.state());
    assert_ne!(
        state,
        Some(FiberState::Active),
        "已持久化的 disabled 保留：a 的 fiber 没被激活"
    );
    assert_eq!(fx.json("/proj/root.json"), expected, "文件没丢已写盘的改动");
    let config = entry.options().config().map(ConfigValue::to_json);
    assert_eq!(
        config.as_ref().and_then(|value| value
            .get("enable_logs")
            .or_else(|| value.get("enableLogs"))
            .cloned()),
        Some(json!(true)),
        "新的 Include 配置进了 entry 选项"
    );
}

/// 上游 `keeps generated ids and fibers for anonymous file and inserted rows across updates`：
/// 匿名文件行与匿名 insert 行的 id / fiber 在 Include 配置更新与 refresh 后不变。
#[test]
fn include_config_updates_keep_generated_ids_and_fibers() {
    let fx = Fixture::new("/proj/cordis.yml");
    fx.register("example", counted("example").1);
    fx.file(
        "/proj/root.json",
        r#"[{"name": "example", "config": {"value": 1}}]"#,
    );
    let entry = fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {"path": "./root.json"}
    }));
    let loader_tree = fx.loader.entry_tree().clone();
    block_on(loader_tree.update(
        "incl",
        EntryOptions::from_json(&json!({
            "config": {
                "path": "./root.json",
                "patches": [{"insert": [{"name": "example", "config": {"value": 2}}]}]
            }
        })),
        None,
        None,
    ))
    .expect("update include config with insert");
    let subtree = entry.subtree().expect("subtree");
    let include = Include::from_tree(&subtree).expect("include handle");
    block_on(include.flush()).expect("flush");
    let fibers = |tree: &EntryTree| -> Vec<(String, Option<u64>)> {
        tree.entries()
            .into_iter()
            .map(|entry| {
                (
                    entry.options().id().unwrap_or_default().to_owned(),
                    entry.fiber().and_then(|fiber| fiber.uid()),
                )
            })
            .collect()
    };
    let before = fibers(&subtree);
    assert_eq!(before.len(), 2, "匿名文件行 + insert 行各一条");
    assert!(before
        .iter()
        .all(|(id, uid)| !id.is_empty() && uid.is_some()));

    // 再改一次 Include 配置（保留当前 patches 里的生成 id），再 refresh：id 与 fiber 不变。
    let mut current = entry
        .options()
        .config()
        .map(ConfigValue::to_json)
        .expect("include config");
    current["enable_logs"] = json!(true);
    block_on(loader_tree.update(
        "incl",
        EntryOptions::from_json(&json!({"config": current})),
        None,
        None,
    ))
    .expect("update include config again");
    block_on(include.flush()).expect("flush after config update");
    block_on(include.refresh()).expect("refresh");
    let after = fibers(&subtree);
    assert_eq!(after, before, "生成的 id / fiber 跨配置更新与 refresh 保持");
}

/// 上游 `persists a row moved into the Include from another tree as a complete creation`：跨树移入
/// include 的行按「完整创建」写进 include 文件（组内的位置也在）。
#[test]
fn a_row_moved_into_the_include_is_persisted_as_a_complete_creation() {
    let fx = Fixture::new("/proj/cordis.yml");
    let (applies, factory) = counted("example");
    fx.register("example", factory);
    fx.file(
        "/proj/root.json",
        r#"[{"id": "g", "name": "cordis:group", "group": true, "config": []}]"#,
    );
    fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {"path": "./root.json"}
    }));
    let loader_tree = fx.loader.entry_tree().clone();
    let moved_id = block_on(loader_tree.create(
        EntryOptions::from_json(&json!({"name": "example", "config": {"value": 1}})),
        None,
        None,
    ))
    .expect("create movable entry");
    let entry = loader_tree.resolve(&moved_id).expect("movable entry");
    settle_entry(&entry);
    assert_eq!(applies.get(), 1);

    block_on(loader_tree.update(
        &moved_id,
        EntryOptions::from_json(&json!({"config": {"value": 2}})),
        Some(TargetGroup::Entry("incl:g")),
        None,
    ))
    .expect("cross-tree move into include");
    let include = fx.include(&loader_tree.resolve("incl").expect("include entry"));
    block_on(include.flush()).expect("flush");

    let subtree = include.tree().expect("subtree");
    assert!(
        Rc::ptr_eq(&subtree.resolve(&moved_id).expect("moved entry"), &entry),
        "移入的是同一条 entry（identity 保住）"
    );
    assert!(loader_tree.resolve(&moved_id).is_err(), "源树里已移除");
    assert_eq!(applies.get(), 2, "跨树移动后按新配置重挂一次");
    assert_eq!(entry.fiber().expect("fiber").state(), FiberState::Active);
    assert_eq!(
        fx.json("/proj/root.json"),
        json!([{
            "id": "g",
            "name": "cordis:group",
            "group": true,
            "config": [{
                "id": moved_id,
                "name": "example",
                "config": {"value": 2}
            }]
        }]),
        "移入的行按完整创建写进 include 文件（组内位置也在）"
    );
}

/// `loader/config-update` 在树侧变更进入 include 的 journal 之前发
/// （`EntryTree::with_commit` 的发点；Include 作为接收方记 journal 并置 `dirty_write`）。
#[test]
fn loader_config_update_fires_before_the_include_journal_records_the_change() {
    let fx = Fixture::new("/proj/cordis.yml");
    fx.register("example", counted("example").1);
    fx.file("/proj/root.json", "[]");
    let entry = fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {"path": "./root.json"}
    }));
    let include = fx.include(&entry);
    let hits = Rc::new(Cell::new(0usize));
    let hits_in = hits.clone();
    fx.ctx
        .on(
            events::config_update(),
            Hook::plain(move |_event: &()| {
                hits_in.set(hits_in.get() + 1);
                Ok(())
            }),
        )
        .expect("listen config-update");
    hits.set(0);

    let tree = include.tree().expect("subtree");
    block_on(tree.create(EntryOptions::from_json(&row("a", 1)), None, None))
        .expect("create child entry");
    assert_eq!(hits.get(), 1, "include 子树的树侧变更发一次 config-update");
    assert_eq!(
        fx.content("/proj/root.json").as_deref(),
        Some("[]"),
        "commit 只记 journal（置 dirty_write），没刷新 / flush 前不写盘"
    );

    block_on(include.flush()).expect("flush");
    assert_eq!(
        fx.json("/proj/root.json"),
        json!([row("a", 1)]),
        "journal 里的创建由 flush 写回文件"
    );
}

/// S-FS-03 的 Stale 分支：预读通过、写时文件已被外部改（`WriteOutcome::Stale`）→ 退回
/// `dirty_read + dirty_write` 重读对账再写，不覆盖别人的改动。
#[test]
fn a_stale_write_rereads_and_merges_instead_of_overwriting() {
    let memory = Rc::new(MemoryFileStore::new());
    let race = Rc::new(RaceStore {
        inner: memory.clone(),
        armed: Cell::new(true),
        external: RefCell::new(Some((
            PathBuf::from("/proj/root.json"),
            rows(&[row("a", 1), row("b", 5)]),
        ))),
    });
    let fx = Fixture::with_store(race, memory.clone(), "/proj/cordis.yml");
    fx.register("example", counted("example").1);
    fx.file("/proj/root.json", &rows(&[row("a", 1), row("b", 1)]));
    let entry = fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {"path": "./root.json"}
    }));
    let include = fx.include(&entry);
    let tree = include.tree().expect("subtree");

    fx.update_child(&tree, "a", json!({"config": {"value": 2}}));
    block_on(include.flush()).expect("flush with a concurrent external edit");
    assert_eq!(
        fx.json("/proj/root.json"),
        json!([row("a", 2), row("b", 5)]),
        "重读对账后再写：别人的 b=5 保留、运行时的 a=2 合并进去"
    );
    assert_eq!(
        fx.child("incl", "b")
            .fiber()
            .expect("b fiber")
            .config_effective(),
        Some(json!({"value": 5})),
        "外部改的 b 也进了树"
    );
}

/// 预读通过、写入时发现内容不符 → `WriteOutcome::Stale`；先改文件再委托给内层 store，
/// 让 `expected` 原子比较失败一次。
struct RaceStore {
    inner: Rc<MemoryFileStore>,
    armed: Cell<bool>,
    external: RefCell<Option<(PathBuf, String)>>,
}

impl FileStore for RaceStore {
    fn read(&self, path: &Path) -> Result<String, FileError> {
        self.inner.read(path)
    }

    fn write(
        &self,
        path: &Path,
        content: &str,
        expected: Option<&str>,
    ) -> Result<WriteOutcome, FileError> {
        if expected.is_some() && self.armed.replace(false) {
            if let Some((external_path, text)) = self.external.borrow_mut().take() {
                self.inner.set_file(external_path, text);
            }
        }
        self.inner.write(path, content, expected)
    }
}

/// T-LV-09 的 include 面：真实 YAML 文件重载（只改 volatile 字段不重挂）后，运行时
/// `Fiber::update` 的普通值经 `internal/commit` 回写并随 `Include::flush` 落到 YAML；
/// 与自定义 `internal/update` hook 无关（hook 只是观察者）。
#[test]
fn t_lv_09_include_reloads_real_yaml_and_persists_plain_values() {
    let fx = Fixture::new("/proj/cordis.yml");
    let probe = LiveProbeState::new();
    fx.register("live", probe.factory());
    fx.file(
        "/proj/root.yml",
        "- id: group\n  name: cordis:group\n  group: true\n  config:\n    - id: consumer\n      name: live\n      config:\n        title: initial\n",
    );
    fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {"path": "./root.yml"}
    }));
    assert_eq!(probe.applies.get(), 1);
    assert_eq!(*probe.configs.borrow()[0].title.get(), "initial");
    let group = fx.child("incl", "group");
    let group_uid = group.fiber().expect("group fiber").uid();
    let consumer = fx.child("incl", "consumer");
    let configs = probe.configs.clone();

    // 文件驱动：只改 volatile 字段 → 引用提交、不重挂。
    fx.file(
        "/proj/root.yml",
        "- id: group\n  name: cordis:group\n  group: true\n  config:\n    - id: consumer\n      name: live\n      config:\n        title: file-update\n",
    );
    let include = fx.include(&fx.loader.entry_tree().resolve("incl").expect("incl"));
    block_on(include.refresh()).expect("refresh");
    block_on(fx.loader.await_ready());
    assert_eq!(probe.applies.get(), 1, "文件重载只改 volatile：不重挂");
    assert_eq!(*configs.borrow()[0].title.get(), "file-update");
    assert_eq!(group.fiber().expect("group fiber").uid(), group_uid);

    // 运行时 Fiber::update：普通值经 internal/commit 回写 options，Include::flush 后落 YAML。
    block_on(
        consumer
            .fiber()
            .expect("consumer fiber")
            .update(json!({"title": "program-update", "fixed": "changed"})),
    )
    .expect("direct fiber update");
    let saved = fx.content("/proj/root.yml").expect("yaml file");
    assert!(
        !saved.contains("program-update"),
        "fiber.update 只回写内存（journal），还没有落盘: {saved}"
    );
    block_on(include.flush()).expect("flush");
    let saved = fx.content("/proj/root.yml").expect("yaml file");
    assert!(saved.contains("program-update"), "普通值落盘: {saved}");
    assert!(saved.contains("changed"), "普通字段落盘: {saved}");
    assert!(!saved.contains("get:"), "volatile 引用不落盘: {saved}");
    assert!(probe.updates.get() >= 1, "自定义 update hook 仍被调用");

    // noSave 的直接更新不写回（没有 internal/commit），不落盘。
    block_on(
        consumer
            .fiber()
            .expect("consumer fiber")
            .update_no_save(json!({"title": "ephemeral", "fixed": "changed"})),
    )
    .expect("no-save fiber update");
    block_on(include.flush()).expect("flush after no-save");
    let saved = fx.content("/proj/root.yml").expect("yaml file");
    assert!(!saved.contains("ephemeral"), "noSave 的更新不落盘: {saved}");
}

/// T-LV-10 的 include 面：直接更新 Include 自己的 fiber 配置（改为 patch 覆盖消费者字段）→
/// include hook `Retain` 不重启 Include；`flush` 应用 patch 后子项 volatile 引用就地提交、
/// 不重挂，fiber 身份全部不变。
#[test]
fn t_lv_10_include_patch_update_commits_volatile_children_without_remounting() {
    let fx = Fixture::new("/proj/cordis.yml");
    let probe = LiveProbeState::new();
    fx.register("live", probe.factory());
    fx.file(
        "/proj/root.json",
        &serde_json::to_string(&json!([{
            "id": "group",
            "name": "cordis:group",
            "group": true,
            "config": [{"id": "consumer", "name": "live", "config": {"title": "initial"}}]
        }]))
        .expect("json"),
    );
    let include_entry = fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {"path": "./root.json"}
    }));
    let include = fx.include(&include_entry);
    let configs = probe.configs.clone();
    let original = configs.borrow()[0].clone();
    let include_uid = include_entry.fiber().expect("include fiber").uid();
    let group = fx.child("incl", "group");
    let consumer = fx.child("incl", "consumer");
    let group_uid = group.fiber().expect("group fiber").uid();
    let consumer_uid = consumer.fiber().expect("consumer fiber").uid();
    assert_eq!(probe.applies.get(), 1);

    block_on(include_entry.fiber().expect("include fiber").update(json!({
        "path": "./root.json",
        "patches": [{"id": "consumer", "config": {"title": "include-update"}}]
    })))
    .expect("update the include entry fiber config");
    block_on(include.flush()).expect("flush");

    assert_eq!(
        *original.title.get(),
        "include-update",
        "patch 覆盖的 volatile 子项就地提交引用"
    );
    assert_eq!(probe.applies.get(), 1, "子项不重挂");
    assert_eq!(configs.borrow().len(), 1, "同一份配置实例");
    assert_eq!(
        probe.notified.borrow().len(),
        1,
        "一次 loader/volatile-update 通知"
    );
    assert_eq!(
        probe.notified.borrow()[0],
        vec![config_path("title")],
        "通知的路径是变了的 volatile path"
    );
    assert_eq!(
        consumer.options().config().map(ConfigValue::to_json),
        Some(json!({"title": "include-update"})),
        "patch 覆盖后的 options.config 是 patch 的 config"
    );
    assert_eq!(
        include_entry.fiber().expect("include fiber").uid(),
        include_uid
    );
    assert_eq!(group.fiber().expect("group fiber").uid(), group_uid);
    assert_eq!(
        consumer.fiber().expect("consumer fiber").uid(),
        consumer_uid
    );
}

/// T-LV-12 的 include 面：文件重载只改 volatile 字段 → 经 `internal/config` hook 解析一次并提交
/// 引用（[resolve, notify]），不走 `internal/update`、不重挂子项。
#[test]
fn t_lv_12_include_file_volatile_update_parses_through_the_config_hook_only() {
    let fx = Fixture::new("/proj/cordis.yml");
    let probe = LiveProbeState::new();
    fx.register("live", probe.factory());
    fx.file(
        "/proj/root.json",
        &serde_json::to_string(
            &json!([{"id": "consumer", "name": "live", "config": {"title": "initial"}}]),
        )
        .expect("json"),
    );
    fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {"path": "./root.json"}
    }));
    assert_eq!(probe.applies.get(), 1);
    probe.resolves.set(0);
    probe.updates.set(0);
    probe.trace.borrow_mut().clear();
    probe.notified.borrow_mut().clear();

    fx.file(
        "/proj/root.json",
        &serde_json::to_string(
            &json!([{"id": "consumer", "name": "live", "config": {"title": "file-update"}}]),
        )
        .expect("json"),
    );
    let include = fx.include(&fx.loader.entry_tree().resolve("incl").expect("incl"));
    block_on(include.refresh()).expect("refresh");
    block_on(fx.loader.await_ready());

    assert_eq!(probe.applies.get(), 1, "只改 volatile：不重挂");
    assert_eq!(*probe.configs.borrow()[0].title.get(), "file-update");
    assert_eq!(probe.resolves.get(), 1, "只经 config hook 解析一次");
    assert_eq!(probe.updates.get(), 0, "不走 internal/update");
    assert_eq!(
        probe.trace.borrow().as_slice(),
        ["resolve", "notify"],
        "先解析 / 提交引用，再通知"
    );
    assert_eq!(probe.notified.borrow().len(), 1);
}

/// 干净状态下 `flush()` 是 no-op（无 journal、无 warn、不写盘）。
#[test]
fn clean_flush_is_a_no_op_without_warnings() {
    let fx = Fixture::new("/proj/cordis.yml");
    fx.register("example", counted("example").1);
    fx.file("/proj/root.json", &rows(&[row("a", 1)]));
    let entry = fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {"path": "./root.json"}
    }));
    let include = fx.include(&entry);
    let warnings_before = fx.warnings().len();
    block_on(include.flush()).expect("clean flush");
    block_on(include.refresh()).expect("unchanged refresh");
    assert_eq!(fx.warnings().len(), warnings_before);
    assert_eq!(
        fx.content("/proj/root.json").as_deref(),
        Some(rows(&[row("a", 1)]).as_str()),
        "无改动不写盘"
    );
}

/// 读 / 解析失败但 journal 为空：只 warn，`flush()` 返回 Ok 并清掉 `persistence_error`
/// （读失败不阻塞树的其余部分；保留上一份好树）。
#[test]
fn a_bad_file_without_pending_changes_only_warns() {
    let fx = Fixture::new("/proj/cordis.yml");
    fx.register("example", counted("example").1);
    fx.file("/proj/root.json", &rows(&[row("a", 1)]));
    let entry = fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {"path": "./root.json"}
    }));
    let include = fx.include(&entry);

    fx.file("/proj/root.json", "{");
    block_on(include.refresh()).expect("read failure with an empty journal resolves");
    assert!(
        fx.warnings()
            .iter()
            .any(|line| line.contains("failed to parse config file /proj/root.json")),
        "unexpected warnings: {:?}",
        fx.warnings()
    );
    assert_eq!(
        fx.child("incl", "a")
            .fiber()
            .expect("a fiber")
            .config_effective(),
        Some(json!({"value": 1})),
        "保留上一份好树"
    );
    assert_eq!(
        fx.content("/proj/root.json").as_deref(),
        Some("{"),
        "读失败不写文件"
    );
    // 失败已被成功的 flush 清掉：下一次 flush 是 Ok（不重复抛旧错）。
    block_on(include.flush()).expect("flush after a clean read failure");
}

/// 写失败（非只读 / 非 Stale）：`restore()` 保留批 + warn + error 日志，`flush()` 抛
/// `loader.persistence`；下一次 flush 重试成功并清错。
#[test]
fn other_write_failures_restore_the_batch_and_throw_persistence_errors() {
    let fx = Fixture::new("/proj/cordis.yml");
    fx.register("example", counted("example").1);
    fx.file("/proj/root.json", &rows(&[row("a", 1)]));
    let entry = fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {"path": "./root.json"}
    }));
    let include = fx.include(&entry);
    let tree = include.tree().expect("subtree");

    fx.update_child(&tree, "a", json!({"config": {"value": 2}}));
    fx.store
        .fail_next_write(FileError::Other("disk full".into()));
    let error = block_on(include.flush()).expect_err("flush should surface the write failure");
    assert_eq!(error.code, ErrorCode::LoaderPersistence);
    assert!(
        error
            .message
            .contains("failed to write config file /proj/root.json"),
        "unexpected message: {}",
        error.message
    );
    assert!(
        fx.warnings().iter().any(|line| line
            == "failed to write config file /proj/root.json, 1 pending change(s) kept in memory"),
        "unexpected warnings: {:?}",
        fx.warnings()
    );
    assert!(
        fx.errors()
            .iter()
            .any(|line| line.contains("failed to write config file /proj/root.json")),
        "写失败还记一条 error 日志: {:?}",
        fx.errors()
    );
    assert_eq!(
        fx.json("/proj/root.json"),
        json!([row("a", 1)]),
        "失败时目标文件保持原内容"
    );

    // 批已 restore 回 journal：下一次 flush 重试成功，成功后清掉 persistence_error。
    block_on(include.flush()).expect("retry succeeds");
    assert_eq!(fx.json("/proj/root.json"), json!([row("a", 2)]));
    block_on(include.flush()).expect("flush is clean after success");
}

/// Include 的 fiber 释放（载体所在 entry 被移除）→ effect 的异步清理跑 `stop()`：先把运行时
/// 改动写盘，再停子树（子 entry 全部 dispose）。
#[test]
fn releasing_the_include_entry_drains_runtime_edits_and_disposes_the_subtree() {
    let fx = Fixture::new("/proj/cordis.yml");
    fx.register("example", counted("example").1);
    fx.file("/proj/root.json", &rows(&[row("a", 1)]));
    let entry = fx.create_include(json!({
        "id": "incl",
        "name": "cordis:include",
        "config": {"path": "./root.json"}
    }));
    let include = fx.include(&entry);
    let tree = include.tree().expect("subtree");
    let child = fx.child("incl", "a");
    let child_uid = child.fiber().expect("child fiber").uid();
    fx.update_child(&tree, "a", json!({"config": {"value": 2}}));

    let loader_tree = fx.loader.entry_tree().clone();
    block_on(loader_tree.remove("incl")).expect("remove the include entry");
    assert_eq!(
        fx.json("/proj/root.json"),
        json!([row("a", 2)]),
        "fiber 释放时 stop() 的最后一次 flush 把运行时改动写盘"
    );
    assert!(
        include.tree().expect("subtree").entries().is_empty(),
        "stop() 停掉子树 entry"
    );
    assert_ne!(
        child.fiber().and_then(|fiber| fiber.uid()),
        child_uid,
        "子 entry 的 fiber 被 dispose"
    );
}
