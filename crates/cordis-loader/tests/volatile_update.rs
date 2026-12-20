//! Entry 更新判定（§8.2 第 1–7 步）、volatile 提交（K11；T-LV-01–20 的 Rust 映射）、回写（L12）、
//! reload 日志（§8.9 的 show_log）与 `trace_validation`（§7.3 / §8.1）。
//!
//! ## T-LV-01–20 的落点（`scripts/loader-volatile-update.spec.ts`；行为基线 `docs/test-baseline.md` §2.3）
//!
//! | 编号 | 落点 |
//! | --- | --- |
//! | T-LV-01 | `t_lv_01_updates_a_whole_config_reference_and_reports_the_root_path`（根 volatile 引用 + 空路径） |
//! | T-LV-02 | `t_lv_02_commits_all_references_before_one_local_event_without_remounting` |
//! | T-LV-03 | `t_lv_03_keeps_references_on_invalid_updates_and_replaces_them_on_mixed_updates` |
//! | T-LV-04 | `t_lv_04_bypasses_custom_update_hooks_for_volatile_changes_and_retains_them_for_mixed_changes` |
//! | T-LV-05 | `t_lv_05_compares_ordinary_values_and_keeps_non_volatile_remount_behavior` |
//! | T-LV-06 | `t_lv_06_resolves_pending_updates_and_creates_fresh_references_after_dependency_replacement` |
//! | T-LV-07 | 不适用：Rust 配置是 JSON 数据，没有「类实例 / 循环普通配置」的 transform 产物（上游靠 URL / 循环对象的类身份判重挂；对应的「普通值变了 → 重挂」由 T-LV-03 / T-LV-05 覆盖） |
//! | T-LV-08 | 不适用：Rust 的配置值只有 `null`、没有 JS 的 `undefined`（`ConfigValue` / `serde_json::Value` 无 undefined；账本 S21 / D-M2-19 口径） |
//! | T-LV-09 | 归 Include 的实现（真实 YAML 重载 + 普通值持久化；本实现的回写形状经 `EntryChange` 与 `entry.options` 断言） |
//! | T-LV-10 | `t_lv_10_group_reconcile_commits_volatile_children_without_remounting` 覆盖 Group 子项部分；Include 子项部分归 Include 的实现 |
//! | T-LV-11 | `t_lv_11_commits_volatile_edits_in_place_and_retains_direct_fiber_updates` |
//! | T-LV-12 | `t_lv_12_volatile_only_update_parses_through_the_config_hook_without_patching_the_entry_context` |
//! | T-LV-13 | `t_lv_13_logs_an_invalid_candidate_and_keeps_references_while_other_entries_commit` |
//! | T-LV-14 | 不适用：表达式求值不做（D9；「表达式解析到不同普通值 → 重挂」） |
//! | T-LV-15 | 不适用：表达式求值不做（D9；普通值按值比较的「普通值变了 → 重挂」由 T-LV-05 与 ordinary 指纹用例覆盖） |
//! | T-LV-16 | 不适用：表达式求值不做（D9；普通父表达式移除引用路径） |
//! | T-LV-17 | `t_lv_17_keeps_an_ordinary_plugin_mounted_when_an_absent_object_becomes_its_explicit_default` |
//! | T-LV-18 | `t_lv_18_keeps_a_no_save_volatile_value_as_the_pending_raw_across_a_noop_entry_update` |
//! | T-LV-19 | `t_lv_19_isolates_a_failing_notification_listener_and_dispatches_to_the_owning_fiber` |
//! | T-LV-20 | 不适用：同 T-LV-07（没有类实例身份；普通字段解析出不同值 → 普通指纹不等 → 重挂，由 ordinary 指纹用例覆盖） |
//!
//! 其余用例名自解释：判定顺序（没变就返回 / disabled 沿父链 / volatile-only 四个条件 / patch-context
//! 被否决 / 混更顺序）、回写（`internal/commit` → `entry.options.config` → `tree.commit`；简化结果
//! 与现状相同的幂等跳过见 `write_back_skips_when_the_simplified_config_is_unchanged`，账本 S29）、
//! reload 日志（`internal/update` + show_log）、`trace_validation` 的 `file:line:col`。

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::path::Path;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::internal::{self, ConfigEvent, UpdateDecision, UpdateEvent};
use cordis_core::schema::{
    resolve, ConfigPath, PathSeg as ValuePathSeg, ResolveOptions, SchemaNode, ValidationError,
    Volatile, VolatileHandle,
};
use cordis_core::{
    Config, Context, CordisError, ErrorCode, FiberState, Hook, HookOptions, Inject, LocalBoxFuture,
    LogLevel, LogRecord, LogSink, Next, Plugin, ServiceKey,
};
use cordis_loader::entry::{Entry, EntryOptions};
use cordis_loader::events::{self, PartialDisposeEvent, PatchContextEvent};
use cordis_loader::fs::MemoryFileStore;
use cordis_loader::loader::{LoaderPlugin, LOADER_KEY};
use cordis_loader::resolve::{plugin_factory, PluginFactory, StaticResolver};
use cordis_loader::tree::{EntryChange, EntryCommit, EntryTree, TargetGroup, TreeDeps, TreeError};
use cordis_loader::value::ConfigValue;
use cordis_loader::yaml::SourceLocation;
use serde_json::{json, Value};

// ---------- 配置夹具 ----------

/// 混合普通 / volatile 字段的配置（上游 `scripts/volatile-config.fixture.ts` 的 Rust 形状）。
///
/// 含 `Volatile<T>` 字段的配置不需要（也不能）derive `Serialize / Deserialize`：非 volatile 字段
/// 由 derive 按字段调 serde，见 `cordis-core-macros` 的文档。
#[derive(Clone, Debug, Config)]
struct LiveConfig {
    #[config(default = json!("fixed"))]
    fixed: String,
    #[config(default = json!("hello"))]
    title: Volatile<String>,
    #[config(default = json!(1), min = 0)]
    count: Volatile<u32>,
}

/// 普通值（`date` / 数组 `list`）与 volatile（`live`）混在一起的配置（T-LV-05）。
#[derive(Clone, Debug, Config)]
struct OrdinaryConfig {
    #[config(default = json!("a"))]
    live: Volatile<String>,
    #[config(default = json!("2026-01-01"))]
    date: String,
    #[config(default = json!(["a"]))]
    list: Vec<String>,
}

/// 整份配置就是一个 volatile 引用（T-LV-01 的根路径）。
#[derive(Clone, Debug)]
struct RootConfig(Volatile<Value>);

impl Config for RootConfig {
    fn schema() -> SchemaNode {
        SchemaNode::object([("title", SchemaNode::string())]).volatile()
    }

    fn validate(raw: &Value) -> Result<Self, ValidationError> {
        let resolved = resolve(&Self::schema(), raw, &ResolveOptions::default())?;
        Ok(Self(Volatile::new(resolved)))
    }

    fn to_raw(&self) -> Value {
        self.0.get().as_ref().clone()
    }

    fn volatile_refs(&self) -> Vec<(ConfigPath, VolatileHandle)> {
        vec![(ConfigPath::new(), self.0.handle(ConfigPath::new()))]
    }
}

/// 缺省对象变成显式默认值（T-LV-17）：`nested` 是普通对象字段（默认 `{fixed: "default"}`），
/// `live` 是 volatile 字段（让这个插件同时有引用表）。
#[derive(Clone, Debug)]
struct DefaultedConfig {
    live: Volatile<String>,
    nested: Value,
}

impl Config for DefaultedConfig {
    fn schema() -> SchemaNode {
        SchemaNode::object([
            (
                "live",
                SchemaNode::string()
                    .default_value(json!("hello"))
                    .volatile(),
            ),
            (
                "nested",
                SchemaNode::object([("fixed", SchemaNode::string())])
                    .default_value(json!({"fixed": "default"})),
            ),
        ])
    }

    fn validate(raw: &Value) -> Result<Self, ValidationError> {
        let resolved = resolve(&Self::schema(), raw, &ResolveOptions::default())?;
        let live = resolved
            .get("live")
            .and_then(Value::as_str)
            .unwrap_or_default();
        Ok(Self {
            live: Volatile::new(live.to_owned()),
            nested: resolved.get("nested").cloned().unwrap_or(Value::Null),
        })
    }

    fn to_raw(&self) -> Value {
        json!({"live": self.live.get().as_ref().clone(), "nested": self.nested.clone()})
    }

    fn volatile_refs(&self) -> Vec<(ConfigPath, VolatileHandle)> {
        let path = config_path("live");
        vec![(path.clone(), self.live.handle(path))]
    }
}

// ---------- 小工具 ----------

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

fn config_path(key: &str) -> ConfigPath {
    ConfigPath::from_segments([ValuePathSeg::Key(key.to_owned())])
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

fn create(tree: &EntryTree, value: Value) -> String {
    block_on(tree.create(opts(value), None, None)).expect("create")
}

fn settle_entry(entry: &Entry) {
    let fiber = entry.fiber().expect("fiber");
    block_on(fiber.await_settled()).expect("fiber should settle without an error");
}

fn entry_patch(entry: &Rc<Entry>, patch: Value) -> Result<(), TreeError> {
    block_on(entry.update(opts(patch), false, false))
}

fn entry_update(entry: &Rc<Entry>, config: Value) -> Result<(), TreeError> {
    entry_patch(entry, json!({"config": config}))
}

#[derive(Default)]
struct RecordingSink {
    records: Rc<RefCell<Vec<LogRecord>>>,
}

impl LogSink for RecordingSink {
    fn log(&self, record: &LogRecord) {
        self.records.borrow_mut().push(record.clone());
    }
}

fn install_sink(ctx: &Context) -> Rc<RefCell<Vec<LogRecord>>> {
    let records = Rc::new(RefCell::new(Vec::new()));
    ctx.install_log_sink(Rc::new(RecordingSink {
        records: records.clone(),
    }));
    records
}

fn messages(records: &[LogRecord], level: LogLevel) -> Vec<String> {
    records
        .iter()
        .filter(|record| record.level == level)
        .map(|record| record.message.clone())
        .collect()
}

// ---------- 插件壳 ----------

/// 记录每次 `apply` 拿到的配置（新引用）与 apply 次数（`C = Value / LiveConfig / OrdinaryConfig`）。
struct CapturePlugin<C: Config> {
    name: &'static str,
    configs: Rc<RefCell<Vec<C>>>,
    applies: Rc<Cell<usize>>,
}

impl<C: Config> Plugin for CapturePlugin<C> {
    type Config = C;

    fn name(&self) -> &str {
        self.name
    }

    fn apply(
        self: Rc<Self>,
        _ctx: Context,
        config: C,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        self.applies.set(self.applies.get() + 1);
        self.configs.borrow_mut().push(config);
        Box::pin(async { Ok(()) })
    }
}

fn capture_factory<C: Config>(
    name: &'static str,
    configs: Rc<RefCell<Vec<C>>>,
    applies: Rc<Cell<usize>>,
) -> Rc<dyn PluginFactory> {
    plugin_factory(move || CapturePlugin {
        name,
        configs: configs.clone(),
        applies: applies.clone(),
    })
}

/// 观测提交：`apply` 里挂 `loader/volatile-update` 监听，记下 `(paths, 提交后的 title, count)`。
type Observed = Rc<RefCell<Vec<(Vec<ConfigPath>, String, u32)>>>;

struct ListenPlugin {
    name: &'static str,
    configs: Rc<RefCell<Vec<LiveConfig>>>,
    applies: Rc<Cell<usize>>,
    observed: Observed,
}

impl Plugin for ListenPlugin {
    type Config = LiveConfig;

    fn name(&self) -> &str {
        self.name
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        config: LiveConfig,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        self.applies.set(self.applies.get() + 1);
        let title = config.title.clone();
        let count = config.count.clone();
        let observed = self.observed.clone();
        self.configs.borrow_mut().push(config);
        Box::pin(async move {
            ctx.on(
                events::volatile_update(),
                Hook::plain(move |paths: &Vec<ConfigPath>| {
                    observed.borrow_mut().push((
                        paths.clone(),
                        title.get().as_ref().clone(),
                        *count.get(),
                    ));
                    Ok(())
                }),
            )?;
            Ok(())
        })
    }
}

fn listen_factory(
    name: &'static str,
    configs: Rc<RefCell<Vec<LiveConfig>>>,
    applies: Rc<Cell<usize>>,
    observed: Observed,
) -> Rc<dyn PluginFactory> {
    plugin_factory(move || ListenPlugin {
        name,
        configs: configs.clone(),
        applies: applies.clone(),
        observed: observed.clone(),
    })
}

/// `apply` 里挂一条**会报错**的 `loader/volatile-update` 监听（T-LV-19），记下命中次数与所属 fiber。
struct FailingListenerPlugin {
    name: &'static str,
    configs: Rc<RefCell<Vec<LiveConfig>>>,
    hits: Rc<Cell<usize>>,
}

impl Plugin for FailingListenerPlugin {
    type Config = LiveConfig;

    fn name(&self) -> &str {
        self.name
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        config: LiveConfig,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        let hits = self.hits.clone();
        self.configs.borrow_mut().push(config);
        Box::pin(async move {
            ctx.on(
                events::volatile_update(),
                Hook::plain(move |_paths: &Vec<ConfigPath>| {
                    hits.set(hits.get() + 1);
                    Err(CordisError::new(ErrorCode::Internal, "listener boom"))
                }),
            )?;
            Ok(())
        })
    }
}

fn failing_listener_factory(
    name: &'static str,
    configs: Rc<RefCell<Vec<LiveConfig>>>,
    hits: Rc<Cell<usize>>,
) -> Rc<dyn PluginFactory> {
    plugin_factory(move || FailingListenerPlugin {
        name,
        configs: configs.clone(),
        hits: hits.clone(),
    })
}

/// `apply` 里挂一条**自己 fiber 的** `internal/update` hook（记下候选原文的 `title`；T-LV-04）。
struct HookPlugin {
    name: &'static str,
    configs: Rc<RefCell<Vec<LiveConfig>>>,
    applies: Rc<Cell<usize>>,
    hooks: Rc<RefCell<Vec<String>>>,
}

impl Plugin for HookPlugin {
    type Config = LiveConfig;

    fn name(&self) -> &str {
        self.name
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        config: LiveConfig,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        self.applies.set(self.applies.get() + 1);
        self.configs.borrow_mut().push(config);
        let hooks = self.hooks.clone();
        Box::pin(async move {
            ctx.on(
                internal::update(),
                Hook::waterfall::<UpdateDecision, _>(move |event: &UpdateEvent, next| {
                    let title = event
                        .config()
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    hooks.borrow_mut().push(title);
                    next.call()
                }),
            )?;
            Ok(())
        })
    }
}

fn hook_factory(
    name: &'static str,
    configs: Rc<RefCell<Vec<LiveConfig>>>,
    applies: Rc<Cell<usize>>,
    hooks: Rc<RefCell<Vec<String>>>,
) -> Rc<dyn PluginFactory> {
    plugin_factory(move || HookPlugin {
        name,
        configs: configs.clone(),
        applies: applies.clone(),
        hooks: hooks.clone(),
    })
}

/// 依赖 `volatile-test-provider`、记录每次 `apply` 的配置（T-LV-06 的 consumer）。
struct ConsumerPlugin {
    name: &'static str,
    configs: Rc<RefCell<Vec<LiveConfig>>>,
    applies: Rc<Cell<usize>>,
}

impl Plugin for ConsumerPlugin {
    type Config = LiveConfig;

    fn name(&self) -> &str {
        self.name
    }

    fn inject(&self) -> Inject {
        Inject::of(&["volatile-test-provider"])
    }

    fn apply(
        self: Rc<Self>,
        _ctx: Context,
        config: LiveConfig,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        self.applies.set(self.applies.get() + 1);
        self.configs.borrow_mut().push(config);
        Box::pin(async { Ok(()) })
    }
}

fn consumer_factory(
    name: &'static str,
    configs: Rc<RefCell<Vec<LiveConfig>>>,
    applies: Rc<Cell<usize>>,
) -> Rc<dyn PluginFactory> {
    plugin_factory(move || ConsumerPlugin {
        name,
        configs: configs.clone(),
        applies: applies.clone(),
    })
}

/// 提供 `volatile-test-provider` 的 provider（T-LV-06 的依赖）。
struct ProviderPlugin;

impl Plugin for ProviderPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        "provider"
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let key = ServiceKey::<u32>::new("volatile-test-provider");
            let _service = ctx.provide(key, Rc::new(7u32))?;
            Ok(())
        })
    }
}

// ---------- T-LV-01–08（volatile 提交） ----------

/// T-LV-01：整份配置就是一个 volatile 引用；只改它的值 → 引用被提交（不重挂），事件报根路径（空路径）。
#[test]
fn t_lv_01_updates_a_whole_config_reference_and_reports_the_root_path() {
    let root = Context::root();
    let configs: Rc<RefCell<Vec<RootConfig>>> = Rc::new(RefCell::new(Vec::new()));
    let applies = Rc::new(Cell::new(0usize));
    let notified: Rc<RefCell<Vec<Vec<ConfigPath>>>> = Rc::new(RefCell::new(Vec::new()));
    let resolver = resolver();
    let (notified_in, configs_in, applies_in) =
        (notified.clone(), configs.clone(), applies.clone());
    resolver.register(
        "root-live",
        plugin_factory(move || RootPlugin {
            configs: configs_in.clone(),
            applies: applies_in.clone(),
            notified: notified_in.clone(),
        }),
    );
    let tree = tree_in(&root, &resolver);
    create(
        &tree,
        json!({"id": "a", "name": "root-live", "config": {"title": "first"}}),
    );
    let entry = tree.resolve("a").expect("a");
    settle_entry(&entry);
    let reference = configs.borrow()[0].clone();
    assert_eq!(*reference.0.get(), json!({"title": "first"}));

    entry_update(&entry, json!({"title": "second"})).expect("volatile update");
    assert_eq!(applies.get(), 1, "只改 volatile 不重挂");
    assert_eq!(*reference.0.get(), json!({"title": "second"}), "引用被提交");
    let seen = notified.borrow();
    assert_eq!(seen.len(), 1, "恰好一次事件");
    assert_eq!(seen[0], vec![ConfigPath::new()], "根路径（空路径）");
    assert!(seen[0][0].is_empty());
}

struct RootPlugin {
    configs: Rc<RefCell<Vec<RootConfig>>>,
    applies: Rc<Cell<usize>>,
    notified: Rc<RefCell<Vec<Vec<ConfigPath>>>>,
}

impl Plugin for RootPlugin {
    type Config = RootConfig;

    fn name(&self) -> &str {
        "root-live"
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        config: RootConfig,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        self.applies.set(self.applies.get() + 1);
        self.configs.borrow_mut().push(config);
        let notified = self.notified.clone();
        Box::pin(async move {
            ctx.on(
                events::volatile_update(),
                Hook::plain(move |paths: &Vec<ConfigPath>| {
                    notified.borrow_mut().push(paths.clone());
                    Ok(())
                }),
            )?;
            Ok(())
        })
    }
}

/// T-LV-02：所有引用先提交再发一次本地事件、不重挂；值没变不通知、只含真的变了的 path；
/// 监听者读到的是提交后的新值。
#[test]
fn t_lv_02_commits_all_references_before_one_local_event_without_remounting() {
    let root = Context::root();
    let configs: Rc<RefCell<Vec<LiveConfig>>> = Rc::new(RefCell::new(Vec::new()));
    let applies = Rc::new(Cell::new(0usize));
    let observed: Observed = Rc::new(RefCell::new(Vec::new()));
    let resolver = resolver();
    resolver.register(
        "live",
        listen_factory("live", configs.clone(), applies.clone(), observed.clone()),
    );
    let tree = tree_in(&root, &resolver);
    create(&tree, json!({"id": "first", "name": "live", "config": {}}));
    create(&tree, json!({"id": "second", "name": "live", "config": {}}));
    let first = tree.resolve("first").expect("first");
    settle_entry(&first);
    settle_entry(&tree.resolve("second").expect("second"));
    assert_eq!(applies.get(), 2);

    // 缺省（hello）→ 显式写 hello：值没变 → 不通知、不重挂（规则 ②）。
    entry_update(&first, json!({"title": "hello"})).expect("same as default");
    assert!(observed.borrow().is_empty(), "值没变不通知");
    assert_eq!(applies.get(), 2, "不重挂");

    // 改两个 volatile 字段：一次事件，监听者读到的是提交后的新值（规则 ①）。
    entry_update(&first, json!({"title": "next", "count": 2})).expect("volatile update");
    assert_eq!(applies.get(), 2, "还是不重挂");
    assert_eq!(*configs.borrow()[0].title.get(), "next");
    assert_eq!(*configs.borrow()[0].count.get(), 2);
    assert_eq!(
        *configs.borrow()[1].title.get(),
        "hello",
        "别的 entry 的引用不动"
    );
    {
        let observed = observed.borrow();
        assert_eq!(observed.len(), 1, "恰好一次事件");
        let (paths, title, count) = &observed[0];
        assert_eq!(
            paths,
            &vec![config_path("title"), config_path("count")],
            "只含真的变了的 path（声明序）"
        );
        assert_eq!(title, "next", "监听者读到新值（先提交再发事件）");
        assert_eq!(*count, 2);
    }

    // 同样的值再更新一次：不通知。
    entry_update(&first, json!({"title": "next", "count": 2})).expect("same again");
    assert_eq!(observed.borrow().len(), 1, "值没变不通知");
    assert_eq!(applies.get(), 2);
}

/// T-LV-03：非法候选保留旧引用（只 warn、不上抛）；混合更新走重挂路径并换新引用；混合更新不发事件。
#[test]
fn t_lv_03_keeps_references_on_invalid_updates_and_replaces_them_on_mixed_updates() {
    let root = Context::root();
    let configs: Rc<RefCell<Vec<LiveConfig>>> = Rc::new(RefCell::new(Vec::new()));
    let applies = Rc::new(Cell::new(0usize));
    let observed: Observed = Rc::new(RefCell::new(Vec::new()));
    let resolver = resolver();
    resolver.register(
        "live",
        listen_factory("live", configs.clone(), applies.clone(), observed.clone()),
    );
    let tree = tree_in(&root, &resolver);
    create(&tree, json!({"id": "a", "name": "live", "config": {}}));
    let entry = tree.resolve("a").expect("a");
    settle_entry(&entry);

    // 非法候选（count < 0）：旧引用保留、不通知、不重挂；raw 留下来等下次激活。
    entry_update(&entry, json!({"title": "invalid candidate", "count": -1}))
        .expect("invalid candidate is logged, not raised");
    assert_eq!(*configs.borrow()[0].title.get(), "hello", "旧引用不动");
    assert_eq!(*configs.borrow()[0].count.get(), 1);
    assert!(observed.borrow().is_empty(), "非法候选不通知");
    assert_eq!(applies.get(), 1, "非法候选不重挂");
    assert_eq!(
        entry.fiber().expect("fiber").config_raw(),
        json!({"title": "invalid candidate", "count": -1}),
        "raw 留下来等下次激活"
    );

    // 混合更新（volatile + 普通字段）：重挂 + 新引用；不发 volatile-update。
    entry_update(&entry, json!({"title": "new", "fixed": "restart"})).expect("mixed update");
    assert_eq!(applies.get(), 2, "混合更新重挂");
    assert_eq!(
        *configs.borrow()[0].title.get(),
        "hello",
        "旧引用不再被提交"
    );
    let replacement = configs.borrow()[1].clone();
    assert_eq!(*replacement.title.get(), "new");
    assert_eq!(replacement.fixed, "restart");
    assert!(observed.borrow().is_empty(), "混合更新不发 volatile-update");

    // 新引用是新的槽：之后的 volatile-only 提交只动新引用，旧引用不动。
    entry_update(&entry, json!({"title": "newer", "fixed": "restart"}))
        .expect("volatile on new refs");
    assert_eq!(applies.get(), 2);
    assert_eq!(*replacement.title.get(), "newer");
    assert_eq!(*configs.borrow()[0].title.get(), "hello");
    assert_eq!(observed.borrow().len(), 1);
}

/// T-LV-04：volatile 变更绕过自定义 `internal/update` hook；混合变更保留 hook（每次候选走一遍）。
#[test]
fn t_lv_04_bypasses_custom_update_hooks_for_volatile_changes_and_retains_them_for_mixed_changes() {
    let root = Context::root();
    let configs: Rc<RefCell<Vec<LiveConfig>>> = Rc::new(RefCell::new(Vec::new()));
    let applies = Rc::new(Cell::new(0usize));
    let hooks: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    // global hook（根上注册、global 选项绕过 Filtered）：每次内部更新都跑一遍。
    let global_calls: Rc<Cell<usize>> = Rc::new(Cell::new(0usize));
    let global_in = global_calls.clone();
    root.on_with(
        internal::update(),
        Hook::waterfall::<UpdateDecision, _>(move |_event: &UpdateEvent, next| {
            global_in.set(global_in.get() + 1);
            next.call()
        }),
        HookOptions::new().global(),
    )
    .expect("global update hook");
    let resolver = resolver();
    resolver.register(
        "live",
        hook_factory("live", configs.clone(), applies.clone(), hooks.clone()),
    );
    let tree = tree_in(&root, &resolver);
    create(&tree, json!({"id": "a", "name": "live", "config": {}}));
    let entry = tree.resolve("a").expect("a");
    settle_entry(&entry);
    let initial = configs.borrow()[0].clone();

    entry_update(&entry, json!({"title": "accepted"})).expect("volatile update");
    assert_eq!(applies.get(), 1);
    assert_eq!(*initial.title.get(), "accepted", "引用被提交，不重挂");
    entry_update(&entry, json!({"title": "accepted"})).expect("same value update");
    assert!(
        hooks.borrow().is_empty(),
        "volatile-only 不走 internal/update hook"
    );
    assert_eq!(global_calls.get(), 0, "global hook 也没被调用");

    entry_update(&entry, json!({"title": "custom", "fixed": "changed"})).expect("mixed update");
    assert_eq!(hooks.borrow().as_slice(), ["custom"], "混合更新保留 hook");
    assert_eq!(global_calls.get(), 1);
    assert_eq!(
        *initial.title.get(),
        "accepted",
        "混合更新换新引用，旧引用不动"
    );
    assert_eq!(applies.get(), 2);
}

/// T-LV-05：普通值（日期字符串 / 数组）按值比较、变了重挂；非 volatile 的重挂行为保留。
#[test]
fn t_lv_05_compares_ordinary_values_and_keeps_non_volatile_remount_behavior() {
    let root = Context::root();
    let configs: Rc<RefCell<Vec<OrdinaryConfig>>> = Rc::new(RefCell::new(Vec::new()));
    let applies = Rc::new(Cell::new(0usize));
    let resolver = resolver();
    resolver.register(
        "ordinary",
        capture_factory("ordinary", configs.clone(), applies.clone()),
    );
    let tree = tree_in(&root, &resolver);
    create(
        &tree,
        json!({
            "id": "a",
            "name": "ordinary",
            "config": {"live": "a", "date": "2026-01-01", "list": ["a"]}
        }),
    );
    let entry = tree.resolve("a").expect("a");
    settle_entry(&entry);
    assert_eq!(applies.get(), 1);

    // 只改 volatile → 不重挂，引用被提交。
    entry_update(
        &entry,
        json!({"live": "b", "date": "2026-01-01", "list": ["a"]}),
    )
    .expect("volatile only");
    assert_eq!(applies.get(), 1, "只改 volatile：不重挂");
    assert_eq!(*configs.borrow()[0].live.get(), "b");

    // 普通值（date）变了 → 重挂。
    entry_update(
        &entry,
        json!({"live": "c", "date": "2026-01-02", "list": ["a"]}),
    )
    .expect("ordinary date changed");
    assert_eq!(applies.get(), 2, "普通值变了：重挂");

    // 普通数组变了 → 重挂。
    entry_update(
        &entry,
        json!({"live": "d", "date": "2026-01-02", "list": ["b"]}),
    )
    .expect("ordinary list changed");
    assert_eq!(applies.get(), 3, "普通数组变了：重挂");

    // 直接 `Fiber::update` 的同值更新也照样重挂（配置更新入口的既有语义）。
    let fiber = entry.fiber().expect("fiber");
    block_on(fiber.update(json!({"live": "d", "date": "2026-01-02", "list": ["b"]})))
        .expect("direct fiber update");
    assert_eq!(applies.get(), 4, "直接 fiber.update 一律重挂");
}

/// T-LV-06：pending fiber 上的更新只落 raw（不解析）；依赖就绪后按新 raw 激活；
/// 依赖替换后按 pending raw 建新引用（旧引用不动）。
#[test]
fn t_lv_06_resolves_pending_updates_and_creates_fresh_references_after_dependency_replacement() {
    let root = Context::root();
    let configs: Rc<RefCell<Vec<LiveConfig>>> = Rc::new(RefCell::new(Vec::new()));
    let applies = Rc::new(Cell::new(0usize));
    let resolver = resolver();
    resolver.register(
        "consumer",
        consumer_factory("consumer", configs.clone(), applies.clone()),
    );
    resolver.register("provider", plugin_factory(|| ProviderPlugin));
    let tree = tree_in(&root, &resolver);
    create(
        &tree,
        json!({"id": "consumer", "name": "consumer", "config": {}}),
    );
    let entry = tree.resolve("consumer").expect("consumer entry");
    let fiber = entry.fiber().expect("fiber");
    assert_eq!(fiber.state(), FiberState::Pending, "缺依赖：停在 Pending");

    // pending 更新：只落 raw（不解析、不重挂），等依赖就绪后按新 raw 激活。
    entry_update(&entry, json!({"title": "pending"})).expect("pending update");
    assert_eq!(applies.get(), 0, "还没激活：不 apply");
    assert_eq!(fiber.config_raw(), json!({"title": "pending"}));

    // 提供依赖 → 激活，读到 pending 的 raw。
    create(&tree, json!({"id": "p", "name": "provider"}));
    let provider = tree.resolve("p").expect("provider entry");
    settle_entry(&provider);
    settle_entry(&entry);
    assert_eq!(configs.borrow().len(), 1);
    assert_eq!(*configs.borrow()[0].title.get(), "pending");

    // live 的 volatile 更新：提交引用（不重挂）。
    entry_update(&entry, json!({"title": "live"})).expect("live update");
    assert_eq!(applies.get(), 1);
    assert_eq!(*configs.borrow()[0].title.get(), "live");

    // 依赖替换：删 provider → fiber 卸载；再建一个 → 按 pending raw 重挂并建新引用。
    block_on(tree.remove("p")).expect("remove provider");
    settle_entry(&entry);
    assert_ne!(fiber.state(), FiberState::Active, "依赖没了");
    let before = configs.borrow()[0].title.clone();
    create(&tree, json!({"id": "p2", "name": "provider"}));
    let provider2 = tree.resolve("p2").expect("provider entry");
    settle_entry(&provider2);
    settle_entry(&entry);
    assert_eq!(configs.borrow().len(), 2, "依赖替换重挂一次");
    assert_eq!(*configs.borrow()[1].title.get(), "live");

    // 新引用不是旧引用：再提交只动新引用。
    entry_update(&entry, json!({"title": "after"})).expect("volatile on fresh refs");
    assert_eq!(*configs.borrow()[1].title.get(), "after");
    assert_eq!(*before.get(), "live", "旧引用没被新提交动过");
}

/// T-LV-10（Group 子项部分；Include 子项部分归 Include 的实现）：组 entry 的 options 更新按 id 对账
/// 子项 —— 只改 volatile 值的子项原地提交引用（不重挂、组行与子项同步）；普通字段变了才重挂。
#[test]
fn t_lv_10_group_reconcile_commits_volatile_children_without_remounting() {
    let root = Context::root();
    let configs: Rc<RefCell<Vec<LiveConfig>>> = Rc::new(RefCell::new(Vec::new()));
    let applies = Rc::new(Cell::new(0usize));
    let observed: Observed = Rc::new(RefCell::new(Vec::new()));
    let resolver = resolver();
    resolver.register(
        "live",
        listen_factory("live", configs.clone(), applies.clone(), observed.clone()),
    );
    let tree = tree_in(&root, &resolver);
    create(
        &tree,
        json!({
            "id": "g",
            "name": "cordis:group",
            "group": true,
            "config": [{"id": "c", "name": "live", "config": {"title": "hello"}}]
        }),
    );
    let group = tree.resolve("g").expect("g");
    settle_entry(&group);
    let child = tree.resolve("c").expect("c");
    settle_entry(&child);
    assert_eq!(applies.get(), 1);

    // 组按新 options 对账 children：只有子项的 volatile 值变了。
    block_on(tree.update(
        "g",
        opts(json!({"config": [{
            "id": "c",
            "name": "live",
            "config": {"title": "group-update"}
        }]})),
        None,
        None,
    ))
    .expect("update group options");
    assert_eq!(applies.get(), 1, "子项只改 volatile：不重挂");
    assert_eq!(
        *configs.borrow()[0].title.get(),
        "group-update",
        "引用被提交"
    );
    {
        let observed = observed.borrow();
        assert_eq!(observed.len(), 1);
        assert_eq!(observed[0].0, vec![config_path("title")]);
        assert_eq!(observed[0].1, "group-update");
    }
    assert_eq!(
        child.options().config().map(ConfigValue::to_json),
        Some(json!({"title": "group-update"})),
        "组行与子项同步"
    );

    // 再改普通字段：子项按普通路径重挂。
    block_on(tree.update(
        "g",
        opts(json!({"config": [{
            "id": "c",
            "name": "live",
            "config": {"title": "group-update", "fixed": "changed"}
        }]})),
        None,
        None,
    ))
    .expect("mixed child update");
    assert_eq!(applies.get(), 2, "普通字段变了：子项重挂");
}

// ---------- T-LV-11–20 ----------

/// T-LV-11：volatile 编辑就地提交；直接 `Fiber::update` 仍走 `internal/update`、重挂并回写
/// `entry.options.config`（回写值来自 typed 的 simplify，不是 raw inputs）。
#[test]
fn t_lv_11_commits_volatile_edits_in_place_and_retains_direct_fiber_updates() {
    let root = Context::root();
    let configs: Rc<RefCell<Vec<LiveConfig>>> = Rc::new(RefCell::new(Vec::new()));
    let applies = Rc::new(Cell::new(0usize));
    let observed: Observed = Rc::new(RefCell::new(Vec::new()));
    let resolver = resolver();
    resolver.register(
        "live",
        listen_factory("live", configs.clone(), applies.clone(), observed.clone()),
    );
    let loader_fiber = root
        .plugin(
            LoaderPlugin::new(Rc::new(MemoryFileStore::new()), resolver.clone()),
            json!({"base_url": "/proj/cordis.yml"}),
        )
        .expect("mount loader");
    block_on(loader_fiber.await_settled()).expect("loader active");
    let loader = root.get(&LOADER_KEY).expect("loader service");
    let tree = loader.entry_tree().clone();
    create(&tree, json!({"id": "a", "name": "live", "config": {}}));
    let entry = tree.resolve("a").expect("a");
    settle_entry(&entry);

    let original = configs.borrow()[0].clone();
    entry_update(&entry, json!({"title": "enabled"})).expect("volatile edit in place");
    assert_eq!(applies.get(), 1);
    assert_eq!(*original.title.get(), "enabled");
    assert_eq!(observed.borrow().len(), 1);

    // 非法候选：引用保留。
    entry_update(&entry, json!({"title": "invalid", "count": -1})).expect("invalid candidate");
    assert_eq!(*original.title.get(), "enabled");

    // 混合更新：重挂、换新引用；旧引用不动、不发事件。
    entry_update(&entry, json!({"title": "mixed", "fixed": "changed"})).expect("mixed");
    assert_eq!(applies.get(), 2);
    assert_eq!(*original.title.get(), "enabled");
    let current = configs.borrow()[1].clone();
    assert_eq!(*current.title.get(), "mixed");
    assert_eq!(observed.borrow().len(), 1);

    // 直接 Fiber::update：走 internal/update hook、重挂、并回写 entry.options.config。
    let hook_calls = Rc::new(Cell::new(0usize));
    let hook_in = hook_calls.clone();
    let fiber = entry.fiber().expect("fiber");
    fiber
        .ctx()
        .on(
            internal::update(),
            Hook::waterfall::<UpdateDecision, _>(move |_event: &UpdateEvent, next| {
                hook_in.set(hook_in.get() + 1);
                next.call()
            }),
        )
        .expect("fiber update hook");
    block_on(fiber.update(json!({"title": "direct"}))).expect("direct fiber update");
    assert_eq!(hook_calls.get(), 1);
    assert_eq!(applies.get(), 3);
    assert_eq!(*current.title.get(), "mixed", "旧有效配置不动");
    assert_eq!(*configs.borrow()[2].title.get(), "direct");
    assert_eq!(observed.borrow().len(), 1, "直接更新不发 volatile-update");
    assert_eq!(
        entry.options().config().map(ConfigValue::to_json),
        Some(json!({"title": "direct"})),
        "回写形状：volatile 落成普通值、等于默认的字段不落盘"
    );
}

/// T-LV-12：volatile-only 更新只经 `internal/config` 解析一次，不 patch entry context；
/// raw 留下来；先解析（提交引用）再通知。
#[test]
fn t_lv_12_volatile_only_update_parses_through_the_config_hook_without_patching_the_entry_context()
{
    let root = Context::root();
    let configs: Rc<RefCell<Vec<LiveConfig>>> = Rc::new(RefCell::new(Vec::new()));
    let applies = Rc::new(Cell::new(0usize));
    let trace: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));
    let resolver = resolver();
    let (trace_in, configs_in, applies_in) = (trace.clone(), configs.clone(), applies.clone());
    resolver.register(
        "live",
        plugin_factory(move || TracePlugin {
            configs: configs_in.clone(),
            applies: applies_in.clone(),
            trace: trace_in.clone(),
        }),
    );
    let tree = tree_in(&root, &resolver);
    create(&tree, json!({"id": "a", "name": "live", "config": {}}));
    let entry = tree.resolve("a").expect("a");
    settle_entry(&entry);

    let resolve_calls = Rc::new(Cell::new(0usize));
    let resolve_in = resolve_calls.clone();
    let trace_config = trace.clone();
    entry
        .fiber()
        .expect("fiber")
        .ctx()
        .on(
            internal::config(),
            Hook::waterfall::<Value, _>(move |_event: &ConfigEvent, next| {
                resolve_in.set(resolve_in.get() + 1);
                trace_config.borrow_mut().push("resolve");
                next.call()
            }),
        )
        .expect("config hook");
    let patch_calls = Rc::new(Cell::new(0usize));
    let patch_in = patch_calls.clone();
    root.on(
        events::patch_context(),
        Hook::waterfall::<(), _>(move |_event: &PatchContextEvent, next| {
            patch_in.set(patch_in.get() + 1);
            next.call()
        }),
    )
    .expect("patch-context hook");

    let raw = json!({"title": "changed"});
    entry_update(&entry, raw.clone()).expect("volatile update");
    assert_eq!(
        patch_calls.get(),
        0,
        "只改 volatile：不 patch entry context"
    );
    assert_eq!(resolve_calls.get(), 1, "只经 config hook 解析一次");
    assert_eq!(
        trace.borrow().as_slice(),
        ["resolve", "notify"],
        "先解析 / 提交引用，再通知"
    );
    assert_eq!(
        entry.fiber().expect("fiber").config_raw(),
        raw,
        "raw 留下来"
    );
    assert_eq!(*configs.borrow()[0].title.get(), "changed");
    assert_eq!(applies.get(), 1, "不重挂");
}

struct TracePlugin {
    configs: Rc<RefCell<Vec<LiveConfig>>>,
    applies: Rc<Cell<usize>>,
    trace: Rc<RefCell<Vec<&'static str>>>,
}

impl Plugin for TracePlugin {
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
        let trace = self.trace.clone();
        Box::pin(async move {
            ctx.on(
                events::volatile_update(),
                Hook::plain(move |_paths: &Vec<ConfigPath>| {
                    trace.borrow_mut().push("notify");
                    Ok(())
                }),
            )?;
            Ok(())
        })
    }
}

/// T-LV-13：非法候选记两条 warn 并保留引用；其它 entry 照常提交、事件只报真变了的 path。
#[test]
fn t_lv_13_logs_an_invalid_candidate_and_keeps_references_while_other_entries_commit() {
    let root = Context::root();
    let records = install_sink(&root);
    let configs: Rc<RefCell<Vec<LiveConfig>>> = Rc::new(RefCell::new(Vec::new()));
    let applies = Rc::new(Cell::new(0usize));
    let observed: Observed = Rc::new(RefCell::new(Vec::new()));
    let resolver = resolver();
    resolver.register(
        "live",
        listen_factory("live", configs.clone(), applies.clone(), observed.clone()),
    );
    let tree = tree_in(&root, &resolver);
    create(
        &tree,
        json!({"id": "invalid", "name": "live", "config": {}}),
    );
    create(
        &tree,
        json!({"id": "healthy", "name": "live", "config": {}}),
    );
    let invalid = tree.resolve("invalid").expect("invalid entry");
    let healthy = tree.resolve("healthy").expect("healthy entry");
    settle_entry(&invalid);
    settle_entry(&healthy);

    entry_update(&invalid, json!({"title": "invalid", "count": -1}))
        .expect("invalid candidate is logged, not raised");
    entry_update(&healthy, json!({"title": "healthy"})).expect("healthy commits");

    let records = records.borrow();
    let warnings = messages(&records, LogLevel::Warn);
    assert_eq!(warnings.len(), 2, "两条 warn：{warnings:?}");
    assert!(
        warnings
            .iter()
            .any(|line| line == "volatile config update failed for invalid"),
        "标题行带 entry id：{warnings:?}"
    );
    assert!(
        warnings
            .iter()
            .any(|line| line.contains("invalid config:") && line.contains("$.count")),
        "第二条是错误本身：{warnings:?}"
    );

    assert_eq!(
        *configs.borrow()[0].title.get(),
        "hello",
        "非法候选保留旧引用"
    );
    assert_eq!(
        invalid.fiber().expect("fiber").config_raw(),
        json!({"title": "invalid", "count": -1}),
        "raw 留下来"
    );
    assert_eq!(
        *configs.borrow()[1].title.get(),
        "healthy",
        "别的 entry 照常提交"
    );
    {
        let observed = observed.borrow();
        assert_eq!(observed.len(), 1, "只发 healthy 那一次事件");
        assert_eq!(observed[0].0, vec![config_path("title")]);
    }
}

/// T-LV-17：缺省对象变成显式默认值 → 只差 volatile（其实没有普通字段变化）→ 不重挂；
/// 换成真正的普通值 → 重挂。
#[test]
fn t_lv_17_keeps_an_ordinary_plugin_mounted_when_an_absent_object_becomes_its_explicit_default() {
    let root = Context::root();
    let applies = Rc::new(Cell::new(0usize));
    let resolver = resolver();
    let applies_in = applies.clone();
    resolver.register(
        "defaulted",
        plugin_factory(move || DefaultedPlugin {
            applies: applies_in.clone(),
        }),
    );
    let tree = tree_in(&root, &resolver);
    create(&tree, json!({"id": "a", "name": "defaulted", "config": {}}));
    let entry = tree.resolve("a").expect("a");
    settle_entry(&entry);
    assert_eq!(applies.get(), 1);

    entry_update(&entry, json!({"nested": {"fixed": "default"}})).expect("explicit default");
    assert_eq!(applies.get(), 1, "缺省对象变成显式默认值：不重挂");
    assert_eq!(
        entry.fiber().expect("fiber").config_effective(),
        Some(json!({"live": "hello", "nested": {"fixed": "default"}}))
    );

    entry_update(&entry, json!({"nested": {"fixed": "changed"}})).expect("changed");
    assert_eq!(applies.get(), 2, "普通值真的变了：重挂");
    assert_eq!(
        entry.fiber().expect("fiber").config_effective(),
        Some(json!({"live": "hello", "nested": {"fixed": "changed"}}))
    );
}

struct DefaultedPlugin {
    applies: Rc<Cell<usize>>,
}

impl Plugin for DefaultedPlugin {
    type Config = DefaultedConfig;

    fn name(&self) -> &str {
        "defaulted"
    }

    fn apply(
        self: Rc<Self>,
        _ctx: Context,
        _config: DefaultedConfig,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        self.applies.set(self.applies.get() + 1);
        Box::pin(async { Ok(()) })
    }
}

/// T-LV-18：noSave 的 volatile 值作为 pending raw 留下来 —— 之后的 no-op entry 更新不碰 raw、
/// 不重挂；`entry.options.config` 也没被 noSave 那次改动（没有回写）。
#[test]
fn t_lv_18_keeps_a_no_save_volatile_value_as_the_pending_raw_across_a_noop_entry_update() {
    let root = Context::root();
    let configs: Rc<RefCell<Vec<LiveConfig>>> = Rc::new(RefCell::new(Vec::new()));
    let applies = Rc::new(Cell::new(0usize));
    let resolver = resolver();
    resolver.register(
        "live",
        capture_factory("live", configs.clone(), applies.clone()),
    );
    let loader_fiber = root
        .plugin(
            LoaderPlugin::new(Rc::new(MemoryFileStore::new()), resolver.clone()),
            json!({"base_url": "/proj/cordis.yml"}),
        )
        .expect("mount loader");
    block_on(loader_fiber.await_settled()).expect("loader active");
    let loader = root.get(&LOADER_KEY).expect("loader service");
    let tree = loader.entry_tree().clone();
    create(
        &tree,
        json!({"id": "a", "name": "live", "config": {"title": "saved"}}),
    );
    let entry = tree.resolve("a").expect("a");
    settle_entry(&entry);
    let fiber = entry.fiber().expect("fiber");

    block_on(fiber.update_no_save(json!({"title": "ephemeral"}))).expect("no-save update");
    assert_eq!(
        *configs.borrow().last().expect("config").title.get(),
        "ephemeral",
        "noSave 也真的重挂（只是不落盘）"
    );
    assert_eq!(
        entry.options().config().map(ConfigValue::to_json),
        Some(json!({"title": "saved"})),
        "noSave 不触发回写"
    );

    // no-op entry 更新（config 与 options 一样）：提前返回，不碰 raw。
    entry_update(&entry, json!({"title": "saved"})).expect("noop entry update");
    assert_eq!(
        fiber.config_raw(),
        json!({"title": "ephemeral"}),
        "noSave 的 raw 作为 pending raw 留下来"
    );
    assert_eq!(
        *configs.borrow().last().expect("config").title.get(),
        "ephemeral"
    );
}

/// T-LV-19：抛错的 `loader/volatile-update` 监听者被隔离（只 warn、值已提交、更新不失败），
/// 事件按 Context / 所属 fiber 过滤派发（其它 entry 与根上下文上的监听收不到）。
#[test]
fn t_lv_19_isolates_a_failing_notification_listener_and_dispatches_to_the_owning_fiber() {
    let root = Context::root();
    let records = install_sink(&root);
    let configs_a: Rc<RefCell<Vec<LiveConfig>>> = Rc::new(RefCell::new(Vec::new()));
    let configs_b: Rc<RefCell<Vec<LiveConfig>>> = Rc::new(RefCell::new(Vec::new()));
    let hits_a = Rc::new(Cell::new(0usize));
    let hits_b = Rc::new(Cell::new(0usize));
    let resolver = resolver();
    resolver.register(
        "failing-a",
        failing_listener_factory("failing-a", configs_a.clone(), hits_a.clone()),
    );
    resolver.register(
        "failing-b",
        failing_listener_factory("failing-b", configs_b.clone(), hits_b.clone()),
    );
    let tree = tree_in(&root, &resolver);
    create(&tree, json!({"id": "a", "name": "failing-a", "config": {}}));
    create(&tree, json!({"id": "b", "name": "failing-b", "config": {}}));
    let a = tree.resolve("a").expect("a");
    let b = tree.resolve("b").expect("b");
    settle_entry(&a);
    settle_entry(&b);

    // 根上下文上的监听：Filtered 派发收不到。
    let root_hits = Rc::new(Cell::new(0usize));
    let root_hits_in = root_hits.clone();
    root.on(
        events::volatile_update(),
        Hook::plain(move |_paths: &Vec<ConfigPath>| {
            root_hits_in.set(root_hits_in.get() + 1);
            Ok(())
        }),
    )
    .expect("root listener");

    // 监听者抛错不让这次 entry 更新失败（只 warn）；值已经提交。
    entry_update(&a, json!({"title": "committed"})).expect("entry update must not fail");
    assert_eq!(hits_a.get(), 1, "所属 fiber 的监听收到一次");
    assert_eq!(hits_b.get(), 0, "别的 entry 的 fiber 收不到");
    assert_eq!(root_hits.get(), 0, "根上下文上的监听收不到");
    assert_eq!(*configs_a.borrow()[0].title.get(), "committed", "值已提交");
    {
        let records = records.borrow();
        let warnings = messages(&records, LogLevel::Warn);
        assert!(
            warnings
                .iter()
                .any(|line| line.contains("loader/volatile-update listeners failed")),
            "监听者失败只 warn：{warnings:?}"
        );
    }

    // 另一条 entry 不受影响。
    entry_update(&b, json!({"title": "unaffected"})).expect("other entry updates");
    assert_eq!(*configs_b.borrow()[0].title.get(), "unaffected");
    assert_eq!(hits_b.get(), 1);
    assert_eq!(hits_a.get(), 1);
}

// ---------- 判定顺序（§8.2 第 1–7 步） ----------

/// 第 5 步：没变（`pending` 空且 `!force`）就返回 —— 不发 `partial-dispose`、不 patch entry context、
/// 不通知、不重挂。
#[test]
fn update_decision_order_returns_early_when_an_update_changes_nothing() {
    let root = Context::root();
    let configs: Rc<RefCell<Vec<LiveConfig>>> = Rc::new(RefCell::new(Vec::new()));
    let applies = Rc::new(Cell::new(0usize));
    let observed: Observed = Rc::new(RefCell::new(Vec::new()));
    let resolver = resolver();
    resolver.register(
        "live",
        listen_factory("live", configs.clone(), applies.clone(), observed.clone()),
    );
    let tree = tree_in(&root, &resolver);
    create(
        &tree,
        json!({"id": "a", "name": "live", "config": {"title": "hello"}}),
    );
    let entry = tree.resolve("a").expect("a");
    settle_entry(&entry);

    let partial = Rc::new(Cell::new(0usize));
    let partial_in = partial.clone();
    root.on(
        events::partial_dispose(),
        Hook::plain(move |_event: &PartialDisposeEvent| {
            partial_in.set(partial_in.get() + 1);
            Ok(())
        }),
    )
    .expect("partial-dispose");
    let patch = Rc::new(Cell::new(0usize));
    let patch_in = patch.clone();
    root.on(
        events::patch_context(),
        Hook::waterfall::<(), _>(move |_event: &PatchContextEvent, next| {
            patch_in.set(patch_in.get() + 1);
            next.call()
        }),
    )
    .expect("patch-context");

    entry_update(&entry, json!({"title": "hello"})).expect("no-op update");
    assert_eq!(partial.get(), 0, "没变就返回：不发 partial-dispose");
    assert_eq!(patch.get(), 0, "没变就返回：不 patch entry context");
    assert_eq!(applies.get(), 1, "没变就返回：不重挂");
    assert!(observed.borrow().is_empty(), "没变就返回：不通知");
}

/// 第 2 步：`disabled`（沿父链）就 `fiber.dispose()` 并返回 —— 不换覆盖表、不发
/// `partial-dispose`、不重挂。
#[test]
fn update_decision_order_disposes_the_fiber_when_disabled_along_the_parent_chain() {
    let root = Context::root();
    let configs: Rc<RefCell<Vec<LiveConfig>>> = Rc::new(RefCell::new(Vec::new()));
    let applies = Rc::new(Cell::new(0usize));
    let resolver = resolver();
    resolver.register(
        "live",
        capture_factory("live", configs.clone(), applies.clone()),
    );
    let tree = tree_in(&root, &resolver);
    create(
        &tree,
        json!({
            "id": "g",
            "name": "cordis:group",
            "group": true,
            "config": [{"id": "c", "name": "live", "config": {"title": "hello"}}]
        }),
    );
    let group = tree.resolve("g").expect("group");
    settle_entry(&group);
    let child = tree.resolve("c").expect("child");
    settle_entry(&child);
    let child_fiber = child.fiber().expect("child fiber");
    assert_eq!(child_fiber.state(), FiberState::Active);

    // 父组停用 → 子项一起停（组自己恒 enabled）。
    block_on(tree.update("g", opts(json!({"disabled": true})), None, None)).expect("disable group");
    assert_eq!(child_fiber.state(), FiberState::Disposed);
    assert_eq!(
        group.fiber().expect("group fiber").state(),
        FiberState::Active,
        "group 自身恒 enabled"
    );

    // 再直接更新这个子项：disabled 沿父链命中 → dispose 并返回（不发 partial-dispose / 不 patch）。
    let partial = Rc::new(Cell::new(0usize));
    let partial_in = partial.clone();
    root.on(
        events::partial_dispose(),
        Hook::plain(move |_event: &PartialDisposeEvent| {
            partial_in.set(partial_in.get() + 1);
            Ok(())
        }),
    )
    .expect("partial-dispose");
    let patch = Rc::new(Cell::new(0usize));
    let patch_in = patch.clone();
    root.on(
        events::patch_context(),
        Hook::waterfall::<(), _>(move |_event: &PatchContextEvent, next| {
            patch_in.set(patch_in.get() + 1);
            next.call()
        }),
    )
    .expect("patch-context");
    entry_update(&child, json!({"title": "nope"})).expect("update disabled child");
    assert_eq!(child.fiber().expect("fiber").state(), FiberState::Disposed);
    assert!(child.disabled());
    assert_eq!(partial.get(), 0, "disabled 分支在 partial-dispose 之前返回");
    assert_eq!(patch.get(), 0, "disabled 分支不 patch entry context");
    assert_eq!(configs.borrow().len(), 1, "子项没有再 apply");
}

/// 第 3 步的四个条件各缺一条就不算 volatile-only：条件一是 changes 恰为 `["config"]`（多一个键
/// 就不算）；条件二是 fiber 是 `Active`；条件三是 entry ctx 的父指针没换过（移动过 → 先重挂一遍，
/// 之后才恢复可提交）；条件四是 `equal_except_volatile` 成立。
#[test]
fn volatile_only_requires_only_config_changed_an_active_fiber_a_synced_parent_and_only_volatile_diffs(
) {
    // 1) 多一个键（isolate 也变了）：不算 volatile-only → 重挂。
    let root = Context::root();
    let configs: Rc<RefCell<Vec<LiveConfig>>> = Rc::new(RefCell::new(Vec::new()));
    let applies = Rc::new(Cell::new(0usize));
    let observed: Observed = Rc::new(RefCell::new(Vec::new()));
    let resolver = resolver();
    resolver.register(
        "live",
        listen_factory("live", configs.clone(), applies.clone(), observed.clone()),
    );
    let tree = tree_in(&root, &resolver);
    create(&tree, json!({"id": "a", "name": "live", "config": {}}));
    let entry = tree.resolve("a").expect("a");
    settle_entry(&entry);
    entry_patch(
        &entry,
        json!({"config": {"title": "x"}, "isolate": {"demo": "shared"}}),
    )
    .expect("config + isolate");
    assert_eq!(applies.get(), 2, "changes 不止 [config]：走普通重挂");
    assert_eq!(*configs.borrow()[0].title.get(), "hello", "没有提交旧引用");
    assert_eq!(*configs.borrow()[1].title.get(), "x");
    assert!(observed.borrow().is_empty(), "重挂路径不发 volatile-update");
    assert!(
        entry.ctx().scope_label("demo").is_some(),
        "换表在 patch-context 的终端里做了"
    );

    // 3) 换过父组（ctx 父指针还没指到新组）：先走重挂，之后父指针同步了才恢复可提交。
    let moved = create(&tree, json!({"id": "m", "name": "live", "config": {}}));
    assert_eq!(moved, "m");
    let moved_entry = tree.resolve("m").expect("m");
    settle_entry(&moved_entry);
    let group_id = create(
        &tree,
        json!({"id": "g", "name": "cordis:group", "group": true, "config": []}),
    );
    assert_eq!(group_id, "g");
    settle_entry(&tree.resolve("g").expect("g"));
    let before_move_applies = applies.get();
    block_on(tree.update(
        "m",
        opts(json!({"config": {"title": "moved"}})),
        Some(TargetGroup::Entry("g")),
        None,
    ))
    .expect("move into group");
    assert_eq!(applies.get(), before_move_applies + 1, "换父组：走重挂");
    // 父指针同步了：再只改 volatile → 提交、不重挂。
    entry_update(&moved_entry, json!({"title": "after-move"})).expect("volatile after move");
    assert_eq!(
        applies.get(),
        before_move_applies + 1,
        "父指针同步后：只提交不重挂"
    );

    // 4) `equal_except_volatile` 不成立（普通字段真的变了）：重挂。见 T-LV-03 / T-LV-05。
    entry_update(
        &moved_entry,
        json!({"title": "after-move", "fixed": "changed"}),
    )
    .expect("ordinary changed");
    assert_eq!(applies.get(), before_move_applies + 2, "普通字段变了：重挂");
}

/// 普通值指纹不等（`equal_except_volatile` 却成立）：不提交引用、走普通重挂，并记一条 debug 日志。
///
/// 现场：直接 `Fiber::update` 换过运行中的普通值（entry 的 options 还是旧的），之后 entry 驱动的
/// 更新只差 volatile 字段 → 候选的普通指纹与运行中的不等 → `_commit_volatile` 返回「未处理」。
#[test]
fn ordinary_fingerprint_mismatch_falls_back_to_the_ordinary_remount_and_logs() {
    let root = Context::root();
    let records = install_sink(&root);
    let configs: Rc<RefCell<Vec<LiveConfig>>> = Rc::new(RefCell::new(Vec::new()));
    let applies = Rc::new(Cell::new(0usize));
    let resolver = resolver();
    resolver.register(
        "live",
        capture_factory("live", configs.clone(), applies.clone()),
    );
    let tree = tree_in(&root, &resolver);
    create(
        &tree,
        json!({"id": "a", "name": "live", "config": {"title": "a", "fixed": "fixed"}}),
    );
    let entry = tree.resolve("a").expect("a");
    settle_entry(&entry);
    assert_eq!(applies.get(), 1);

    // 直接 Fiber::update：运行中的普通值变成 changed（entry.options 还是 fixed —— 树没装 Loader，
    // 没有回写监听）。
    let fiber = entry.fiber().expect("fiber");
    block_on(fiber.update(json!({"title": "a", "fixed": "changed"}))).expect("direct update");
    assert_eq!(applies.get(), 2);
    assert_eq!(
        entry.options().config().map(ConfigValue::to_json),
        Some(json!({"title": "a", "fixed": "fixed"})),
        "没有回写监听时 entry.options 不变"
    );

    // entry 驱动的更新：options 的 config 只差 volatile 字段（title a→b，fixed 都是 fixed）→
    // equal_except_volatile 成立，但候选的普通指纹（fixed=fixed）与运行中的（fixed=changed）不等。
    entry_update(&entry, json!({"title": "b", "fixed": "fixed"})).expect("ordinary mismatch");
    assert_eq!(applies.get(), 3, "普通指纹不等：走普通重挂");
    assert_eq!(*configs.borrow()[1].title.get(), "a", "旧引用没被提交");
    assert_eq!(*configs.borrow()[2].title.get(), "b");
    assert_eq!(configs.borrow()[2].fixed, "fixed");
    assert!(
        messages(&records.borrow(), LogLevel::Debug)
            .iter()
            .any(|line| line
                == "ordinary config values of a changed with its volatile values; applying the ordinary update"),
        "记一条 debug 日志解释为什么不提交"
    );
}

/// 混合更新：`partial-dispose(active=true)` → `loader/patch-context` waterfall（默认终端换父指针 +
/// 换覆盖表 + 刷依赖）→ `fiber.update(config, no_save)` 重挂（apply 再跑一次）。
#[test]
fn mixed_update_runs_partial_dispose_then_patch_context_then_the_fiber_update() {
    let root = Context::root();
    let order: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));
    let order_applies: Rc<RefCell<Vec<&'static str>>> = order.clone();
    let applies = Rc::new(Cell::new(0usize));
    let applies_in = applies.clone();
    let resolver = resolver();
    resolver.register(
        "live",
        plugin_factory(move || OrderPlugin {
            applies: applies_in.clone(),
            order: order_applies.clone(),
        }),
    );
    let tree = tree_in(&root, &resolver);
    create(&tree, json!({"id": "a", "name": "live", "config": {}}));
    let entry = tree.resolve("a").expect("a");
    settle_entry(&entry);
    order.borrow_mut().clear();

    let order_partial = order.clone();
    root.on(
        events::partial_dispose(),
        Hook::plain(move |event: &PartialDisposeEvent| {
            assert!(event.active(), "重挂前 active = true");
            order_partial.borrow_mut().push("partial-dispose");
            Ok(())
        }),
    )
    .expect("partial-dispose");
    let order_patch = order.clone();
    root.on(
        events::patch_context(),
        Hook::waterfall::<(), _>(move |_event: &PatchContextEvent, next| {
            order_patch.borrow_mut().push("patch-context");
            next.call()
        }),
    )
    .expect("patch-context");

    entry_patch(
        &entry,
        json!({"config": {"title": "x", "fixed": "changed"}, "isolate": {"demo": "shared"}}),
    )
    .expect("mixed update");
    assert_eq!(
        order.borrow().as_slice(),
        ["partial-dispose", "patch-context", "apply"],
        "emit → waterfall（换父指针 / 换表 / 刷依赖）→ fiber.update(config, no_save) 重挂"
    );
    assert_eq!(applies.get(), 2, "apply 再跑一次");
    assert!(
        entry.ctx().scope_label("demo").is_some(),
        "换表在 waterfall 的默认终端里做了"
    );
    assert_eq!(
        entry.fiber().expect("fiber").config_raw(),
        json!({"title": "x", "fixed": "changed"}),
        "重挂后 fiber 的 raw 是新配置"
    );
}

struct OrderPlugin {
    applies: Rc<Cell<usize>>,
    order: Rc<RefCell<Vec<&'static str>>>,
}

impl Plugin for OrderPlugin {
    type Config = LiveConfig;

    fn name(&self) -> &str {
        "live"
    }

    fn apply(
        self: Rc<Self>,
        _ctx: Context,
        _config: LiveConfig,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        self.applies.set(self.applies.get() + 1);
        self.order.borrow_mut().push("apply");
        Box::pin(async { Ok(()) })
    }
}

/// `loader/patch-context` 被 hook 否决（不调 `next`）：换父指针 / 换表 / `fiber.update` 都不跑；
/// `partial-dispose` 已经在 waterfall 之前发过。
#[test]
fn patch_context_veto_skips_the_swap_and_the_fiber_update() {
    let root = Context::root();
    let configs: Rc<RefCell<Vec<LiveConfig>>> = Rc::new(RefCell::new(Vec::new()));
    let applies = Rc::new(Cell::new(0usize));
    let observed: Observed = Rc::new(RefCell::new(Vec::new()));
    let resolver = resolver();
    resolver.register(
        "live",
        listen_factory("live", configs.clone(), applies.clone(), observed.clone()),
    );
    let tree = tree_in(&root, &resolver);
    create(&tree, json!({"id": "a", "name": "live", "config": {}}));
    let entry = tree.resolve("a").expect("a");
    settle_entry(&entry);

    let partial = Rc::new(Cell::new(0usize));
    let partial_in = partial.clone();
    root.on(
        events::partial_dispose(),
        Hook::plain(move |_event: &PartialDisposeEvent| {
            partial_in.set(partial_in.get() + 1);
            Ok(())
        }),
    )
    .expect("partial-dispose");
    root.on(
        events::patch_context(),
        Hook::waterfall::<(), _>(|_event: &PatchContextEvent, _next: Next<()>| Ok(())),
    )
    .expect("vetoing patch-context hook");

    entry_patch(
        &entry,
        json!({"config": {"title": "x", "fixed": "changed"}, "isolate": {"demo": "shared"}}),
    )
    .expect("vetoed update");
    assert_eq!(partial.get(), 1, "partial-dispose 在 waterfall 之前发过");
    assert_eq!(applies.get(), 1, "被否决：不重挂 fiber");
    assert!(
        entry.ctx().scope_label("demo").is_none(),
        "被否决：换表没跑"
    );
    assert_eq!(
        entry.fiber().expect("fiber").config_raw(),
        Value::Null,
        "被否决：fiber 的 raw 没换"
    );
}

// ---------- 回写（L12）+ reload 日志（§8.9 的 show_log） ----------

/// 回写：`internal/commit` 监听（Loader 侧）→ 取 fiber 的 `ConfigOps` → `entry.options.config =
/// simplify(typed)` → `entry.parent.tree.commit(EntryChange{...})`。
///
/// 用一个带提交接收方的树（`EntryTree::with_commit`，同一 kernel 里 Loader 的回写监听收得到所有
/// fiber 的 commit）来观察 `tree.commit` 的报文；回写值来自 typed 的反序列化（volatile 落成普通值、
/// 等于默认的字段不落盘），**不是 raw inputs**（raw 里带着默认值）。
#[test]
fn commit_writeback_simplifies_the_runtime_config_and_reports_the_change() {
    let root = Context::root();
    let configs: Rc<RefCell<Vec<LiveConfig>>> = Rc::new(RefCell::new(Vec::new()));
    let applies = Rc::new(Cell::new(0usize));
    let resolver = resolver();
    resolver.register(
        "live",
        capture_factory("live", configs.clone(), applies.clone()),
    );
    // Loader 装上 → 注册 internal/commit（回写）与 internal/update（reload 日志）监听。
    let loader_fiber = root
        .plugin(
            LoaderPlugin::new(Rc::new(MemoryFileStore::new()), resolver.clone()),
            json!({"base_url": "/proj/loader.yml"}),
        )
        .expect("mount loader");
    block_on(loader_fiber.await_settled()).expect("loader active");

    // 带提交接收方的树（同一 kernel）：观察回写走到 `tree.commit` 的报文。
    let changes: Rc<RefCell<Vec<EntryChange>>> = Rc::new(RefCell::new(Vec::new()));
    let changes_in = changes.clone();
    let sink: Rc<dyn EntryCommit> = Rc::new(move |change: &EntryChange| {
        changes_in.borrow_mut().push(change.clone());
    });
    let tree = EntryTree::with_commit(
        root.clone(),
        TreeDeps::new(resolver.clone(), "/proj/cordis.yml"),
        sink,
    )
    .expect("tree");
    create(&tree, json!({"id": "a", "name": "live", "config": {}}));
    let entry = tree.resolve("a").expect("a");
    settle_entry(&entry);
    changes.borrow_mut().clear();

    // 直接 Fiber::update：raw 带着默认值（fixed: fixed / count: 1），typed 里它们等于默认。
    let fiber = entry.fiber().expect("fiber");
    block_on(fiber.update(json!({"title": "direct", "fixed": "fixed", "count": 1})))
        .expect("direct fiber update");
    assert_eq!(applies.get(), 2);
    assert_eq!(
        entry.options().config().map(ConfigValue::to_json),
        Some(json!({"title": "direct"})),
        "回写形状 = simplify(typed)：等于默认的字段不落盘、volatile 落成普通值"
    );
    assert_eq!(
        entry.parent().data()[0].config().map(ConfigValue::to_json),
        Some(json!({"title": "direct"})),
        "父组 data 的对应行一起更新"
    );
    {
        let changes = changes.borrow();
        assert_eq!(changes.len(), 1, "回写上报一条树侧变更");
        let change = &changes[0];
        assert_eq!(change.id, "a");
        assert_eq!(change.from, None);
        assert_eq!(
            change.options.as_ref().and_then(|new| new.config()),
            Some(&ConfigValue::from_json(&json!({"title": "direct"}))),
            "报文里的 options 带回写后的 config"
        );
        assert_eq!(
            change
                .legacy
                .as_ref()
                .and_then(|old| old.config())
                .map(ConfigValue::to_json),
            Some(json!({})),
            "legacy 是回写前的 options"
        );
    }
}

/// 回写幂等（S29）：简化后的 config 与 `entry.options.config` 相同 → 不重写、不 `commit`
/// （多个 Loader 同时挂着时也只落一次）。
#[test]
fn write_back_skips_when_the_simplified_config_is_unchanged() {
    let root = Context::root();
    let configs: Rc<RefCell<Vec<LiveConfig>>> = Rc::new(RefCell::new(Vec::new()));
    let applies = Rc::new(Cell::new(0usize));
    let resolver = resolver();
    resolver.register(
        "live",
        capture_factory("live", configs.clone(), applies.clone()),
    );
    let loader_fiber = root
        .plugin(
            LoaderPlugin::new(Rc::new(MemoryFileStore::new()), resolver.clone()),
            json!({"base_url": "/proj/loader.yml"}),
        )
        .expect("mount loader");
    block_on(loader_fiber.await_settled()).expect("loader active");
    // 两个带提交接收方的树都挂在同一个 kernel 上：回写监听只有一份，但落盘形状要保持幂等。
    let changes: Rc<RefCell<Vec<EntryChange>>> = Rc::new(RefCell::new(Vec::new()));
    let changes_in = changes.clone();
    let sink: Rc<dyn EntryCommit> = Rc::new(move |change: &EntryChange| {
        changes_in.borrow_mut().push(change.clone());
    });
    let tree = EntryTree::with_commit(
        root.clone(),
        TreeDeps::new(resolver.clone(), "/proj/cordis.yml"),
        sink,
    )
    .expect("tree");
    create(&tree, json!({"id": "a", "name": "live", "config": {}}));
    let entry = tree.resolve("a").expect("a");
    settle_entry(&entry);
    changes.borrow_mut().clear();

    // 第一份会改回写形状的配置：简化成 {"title": "direct"} 并报一条。
    let fiber = entry.fiber().expect("fiber");
    block_on(fiber.update(json!({"title": "direct", "fixed": "fixed", "count": 1})))
        .expect("fiber update");
    assert_eq!(
        entry.options().config().map(ConfigValue::to_json),
        Some(json!({"title": "direct"})),
        "简化结果写进 entry.options.config"
    );
    assert_eq!(changes.borrow().len(), 1, "值变了才报一条");
    changes.borrow_mut().clear();

    // 再更新一份【简化后与现状相同】的配置：不重写、不产报告（幂等跳过）。
    block_on(fiber.update(json!({"title": "direct"}))).expect("fiber update");
    assert_eq!(
        entry.options().config().map(ConfigValue::to_json),
        Some(json!({"title": "direct"})),
        "options 照旧"
    );
    assert!(
        changes.borrow().is_empty(),
        "简化结果与现状相同：不重写、不产报告（S29 的幂等跳过）"
    );
}

/// reload 日志（`internal/update` + show_log）：只在 entry 根 fiber 上打、只在非 group entry 且树
/// `enable_logs` 为真时打（`apply` 日志同一条件，在 `init` 里）。
#[test]
fn reload_log_fires_only_for_the_entry_root_fiber_when_logs_are_enabled() {
    let root = Context::root();
    let records = install_sink(&root);
    let configs: Rc<RefCell<Vec<LiveConfig>>> = Rc::new(RefCell::new(Vec::new()));
    let applies = Rc::new(Cell::new(0usize));
    let resolver = resolver();
    resolver.register(
        "live",
        capture_factory("live", configs.clone(), applies.clone()),
    );
    let loader_fiber = root
        .plugin(
            LoaderPlugin::new(Rc::new(MemoryFileStore::new()), resolver.clone()),
            json!({"base_url": "/proj/cordis.yml"}),
        )
        .expect("mount loader");
    block_on(loader_fiber.await_settled()).expect("loader active");
    let loader = root.get(&LOADER_KEY).expect("loader service");
    let tree = loader.entry_tree().clone();
    assert!(!tree.enable_logs(), "默认关");

    // 默认关：apply / reload 都不打日志。
    create(&tree, json!({"id": "off", "name": "live", "config": {}}));
    let off = tree.resolve("off").expect("off");
    settle_entry(&off);
    block_on(
        off.fiber()
            .expect("fiber")
            .update(json!({"title": "quiet"})),
    )
    .expect("direct update");
    assert!(
        messages(&records.borrow(), LogLevel::Info).is_empty(),
        "enable_logs 关：不打 apply / reload 日志"
    );

    // 打开树级日志开关：apply 打一条、直接 Fiber::update 打一条 reload。
    tree.set_enable_logs(true);
    records.borrow_mut().clear();
    create(&tree, json!({"id": "on", "name": "live", "config": {}}));
    let on = tree.resolve("on").expect("on");
    settle_entry(&on);
    assert_eq!(
        messages(&records.borrow(), LogLevel::Info),
        vec!["apply plugin live".to_owned()],
        "init 打 apply 日志"
    );
    records.borrow_mut().clear();
    block_on(
        on.fiber()
            .expect("fiber")
            .update(json!({"title": "reloaded"})),
    )
    .expect("direct update");
    assert_eq!(
        messages(&records.borrow(), LogLevel::Info),
        vec!["reload plugin live".to_owned()],
        "internal/update 只打在 entry 根 fiber 上"
    );

    // group entry 不打 reload（show_log 的 group 条件）。
    records.borrow_mut().clear();
    create(
        &tree,
        json!({"id": "g", "name": "cordis:group", "group": true, "config": []}),
    );
    let group = tree.resolve("g").expect("g");
    settle_entry(&group);
    records.borrow_mut().clear();
    block_on(group.fiber().expect("fiber").update(json!([
        {"id": "kid", "name": "live", "config": {"title": "kid"}}
    ])))
    .expect("group fiber update");
    assert!(
        !messages(&records.borrow(), LogLevel::Info)
            .iter()
            .any(|line| line.starts_with("reload plugin")),
        "group entry 不打 reload 日志"
    );
}

// ---------- trace_validation（§7.3 / §8.1） ----------

/// `trace_validation`：位置经 entry 的 `Locate`（`set_entry_source` 接缝）补上 `file:line:col`，
/// 标题 `invalid config:`；没有源位置时不变（运行时改过、还没写盘的值没有位置）。
#[test]
fn trace_validation_adds_the_entry_source_location_and_keeps_the_error_without_a_source() {
    let root = Context::root();
    let configs: Rc<RefCell<Vec<LiveConfig>>> = Rc::new(RefCell::new(Vec::new()));
    let applies = Rc::new(Cell::new(0usize));
    let resolver = resolver();
    resolver.register(
        "live",
        capture_factory("live", configs.clone(), applies.clone()),
    );
    let tree = tree_in(&root, &resolver);
    // "a" / "bad" 有源位置；"b" / "bad2" 没有。
    tree.set_entry_source(Some(Rc::new(|id: &str| {
        (id != "b" && id != "bad2").then(|| SourceLocation {
            filename: "cordis.yml".to_owned(),
            line: 3,
            column: 5,
        })
    })));
    create(&tree, json!({"id": "a", "name": "live", "config": {}}));
    create(&tree, json!({"id": "b", "name": "live", "config": {}}));
    let with_source = tree.resolve("a").expect("a");
    let without_source = tree.resolve("b").expect("b");

    let error = LiveConfig::validate(&json!({"count": -1})).expect_err("count < 0");
    assert_eq!(
        error.to_string(),
        "invalid config:\n  - $.count expected number >= 0 but got -1",
        "默认（没有位置）的形状"
    );
    let traced = with_source.trace_validation(&error);
    assert_eq!(
        traced.to_string(),
        "invalid config:\n  - expected number >= 0 but got -1 (at count, cordis.yml:3:5)",
        "有源位置：每条 (at 点分路径, file:line:col)"
    );
    assert_eq!(
        without_source.trace_validation(&error).to_string(),
        error.to_string(),
        "没有源位置时原样返回"
    );

    // 激活（spawn 时校验）那一路也带位置：`Entry::init` 把 entry 自己的 ctx 交给工厂。
    let rejected = block_on(tree.create(
        opts(json!({"id": "bad", "name": "live", "config": {"count": -1}})),
        None,
        None,
    ))
    .expect_err("invalid config");
    let message = rejected.to_string();
    assert!(
        message.contains("invalid config:") && message.contains("(at count, cordis.yml:3:5)"),
        "spawn 校验失败带源位置：{message}"
    );
    assert_eq!(rejected.code(), ErrorCode::ConfigInvalid);

    // 同样非法、但没有源位置的 entry：原样（不带位置）。
    let plain = block_on(tree.create(
        opts(json!({"id": "bad2", "name": "live", "config": {"count": -1}})),
        None,
        None,
    ))
    .expect_err("invalid config");
    let message = plain.to_string();
    assert!(
        message.contains("$.count expected number >= 0 but got -1"),
        "没有源位置：保持默认形状：{message}"
    );
    assert!(!message.contains("cordis.yml"), "不带位置：{message}");

    // 重挂路径上的配置校验失败（普通字段也变了 → 走 fiber.update(config, no_save)）：有源位置时
    // 错误同样带位置，没有时保持默认形状。
    let remount_error = entry_update(&with_source, json!({"count": -1, "fixed": "changed"}))
        .expect_err("remount with invalid config");
    let message = remount_error.to_string();
    assert_eq!(remount_error.code(), ErrorCode::ConfigInvalid);
    assert!(
        message.contains("invalid config:") && message.contains("(at count, cordis.yml:3:5)"),
        "重挂失败也带源位置：{message}"
    );
    let plain_error = entry_update(&without_source, json!({"count": -1, "fixed": "changed"}))
        .expect_err("remount with invalid config");
    let message = plain_error.to_string();
    assert!(
        message.contains("$.count expected number >= 0 but got -1"),
        "没有源位置：保持默认形状：{message}"
    );
    assert!(!message.contains("cordis.yml"), "不带位置：{message}");
}
