//! API-22 的测试面：`resolve` 的 S-RES-01 / S-RES-02（设计 §6.6 / §8.8 / §10.1）。
//!
//! 上游 `scripts/cordis-loader-resolve.spec.ts` 5 条与本文件的映射见 `docs/test-baseline.md`
//! 「解析与项目 scope」小节：
//!
//! 1. 包解析（`node_modules` / `package.json` 的 `imports` / `exports` / self-reference）**不适用**：
//!    Rust 侧是静态注册表，不读 `package.json`、不生成 `.cordis/resolve.mjs`（D-M2-17）；
//!    可映射部分是「项目内注册名在 base 的 scope 里解析」与「缺模块报 `ModuleNotFound`」。
//! 2. 「scope 独立 + 同 scope 共享」→ S-RES-02（并发不适用：解析是单线程同步的）。
//! 3. 「相对 / URL / 内置 specifier 不改身份」→ S-RES-01（URL 与 Node 内建模块不适用）。
//! 4. 「helper 写失败后回退原生 import、之后再重试」**不适用**（D-M2-17：不写 helper、不重试 rename）；
//!    「失败之后下一轮能成功」映射到 S-RES-02 的失败不缓存。
//! 5. 「没有文件型 package scope 时仍可原生 import」**不适用**（Rust API 的 base 就是文件系统路径）；
//!    可映射口径：没有项目标记时 scope 退到 base 目录自身（最保守一档）。

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::{
    Config, Context, CordisError, ErrorCode, FiberState, LocalBoxFuture, Plugin, ValidationError,
};
use cordis_loader::resolve::{
    is_relative_specifier, plugin_factory, resolve_name, resolve_relative, BuiltinKind, Builtins,
    PluginFactory, PluginId, PluginResolver, ResolveError, ResolvedModule, ScopeKey, ScopeMarkers,
    StaticResolver, CORDIS_GROUP, CORDIS_INCLUDE, DEFAULT_SCOPE_MARKERS,
};
use serde_json::{json, Value};

// ---------- 测试替身 ----------

/// 项目标记探测替身：只把列出来的目录当项目根（loader 自己不碰文件系统）。
struct MarkedDirs {
    dirs: BTreeSet<PathBuf>,
}

impl MarkedDirs {
    fn new(dirs: &[&str]) -> Self {
        Self {
            dirs: dirs.iter().map(PathBuf::from).collect(),
        }
    }
}

impl ScopeMarkers for MarkedDirs {
    fn has_marker(&self, dir: &Path) -> bool {
        self.dirs.contains(dir)
    }
}

struct Demo;

impl Plugin for Demo {
    type Config = Value;

    fn name(&self) -> &str {
        "demo"
    }

    fn apply(
        self: Rc<Self>,
        _ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async { Ok(()) })
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Tagged {
    tag: String,
}

impl Config for Tagged {
    fn validate(raw: &Value) -> Result<Self, ValidationError> {
        let tag = raw
            .get("tag")
            .and_then(Value::as_str)
            .ok_or_else(|| ValidationError::new("tag must be a string"))?;
        Ok(Self {
            tag: tag.to_owned(),
        })
    }
}

struct TagPlugin;

impl Plugin for TagPlugin {
    type Config = Tagged;

    fn name(&self) -> &str {
        "tagged"
    }

    fn apply(
        self: Rc<Self>,
        _ctx: Context,
        _config: Tagged,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async { Ok(()) })
    }
}

/// 内置名命中时不该碰到的解析器：碰了就 panic。
struct UnreachableResolver;

impl PluginResolver for UnreachableResolver {
    fn scope_of(&self, _base: &Path) -> ScopeKey {
        unreachable!("内置名不该问 scope_of");
    }

    fn resolve(
        &self,
        _scope: &ScopeKey,
        _name: &str,
    ) -> Result<Rc<dyn PluginFactory>, ResolveError> {
        unreachable!("内置名不该问 resolve");
    }
}

/// 记录交过来的 name，并按预设结果回答（验证「相对路径按 base 解析成绝对路径后交宿主解析器」）。
struct RecordingResolver {
    scope: ScopeKey,
    answer: Result<Rc<dyn PluginFactory>, ResolveError>,
    seen: RefCell<Vec<(ScopeKey, String)>>,
}

impl RecordingResolver {
    fn new(scope: &str, answer: Result<Rc<dyn PluginFactory>, ResolveError>) -> Self {
        Self {
            scope: ScopeKey::new(scope),
            answer,
            seen: RefCell::new(Vec::new()),
        }
    }

    fn seen(&self) -> Vec<(ScopeKey, String)> {
        self.seen.borrow().clone()
    }
}

impl PluginResolver for RecordingResolver {
    fn scope_of(&self, _base: &Path) -> ScopeKey {
        self.scope.clone()
    }

    fn resolve(&self, scope: &ScopeKey, name: &str) -> Result<Rc<dyn PluginFactory>, ResolveError> {
        self.seen
            .borrow_mut()
            .push((scope.clone(), name.to_owned()));
        self.answer.clone()
    }
}

/// 断言解析结果带着的就是这份工厂（`PluginFactory` 没有 `PartialEq`，比 `Rc` 指针）。
fn assert_same_factory(resolved: &ResolvedModule, expected: &Rc<dyn PluginFactory>) {
    let actual = resolved.factory().expect("应命中宿主解析器");
    assert!(Rc::ptr_eq(actual, expected), "工厂应是同一份 Rc");
}

/// 最小单线程驱动（与 cordis-core 的 doctest 同形）：反复 poll 一个未来直到完成。
fn block_on<F: Future>(future: F) -> F::Output {
    let mut context = TaskContext::from_waker(Waker::noop());
    let mut future = Box::pin(future);
    for _ in 0..10_000 {
        if let Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
    }
    panic!("block_on：未来在 10000 次轮询内没有完成");
}

// ---------- API-22 形状（编译期） ----------

#[test]
fn exposes_resolve_api_shapes() {
    // 两个 trait 都是对象安全的：`Rc<dyn ..>` 写得出来（`Plugin` 是 `Sized` 的，写不出 `Rc<dyn Plugin>`）。
    let resolver: Rc<dyn PluginResolver> = Rc::new(StaticResolver::new(MarkedDirs::new(&[])));
    let _factory: Rc<dyn PluginFactory> = plugin_factory(|| Demo);
    let _id: PluginId = PluginId::new("demo");
    let _: fn(&str, &Path, &Builtins, &dyn PluginResolver) -> Result<ResolvedModule, ResolveError> =
        resolve_name;
    let _: fn(&Path, &str) -> PathBuf = resolve_relative;
    let _: fn(&str) -> bool = is_relative_specifier;
    let _: fn(&StaticResolver, &Path) -> ScopeKey = <StaticResolver as PluginResolver>::scope_of;
    assert_eq!(
        resolver.scope_of(Path::new("/unmarked/cordis.yml")),
        ScopeKey::new("/unmarked")
    );
    assert_eq!(ScopeKey::new("/proj").root(), Path::new("/proj"));
}

// ---------- S-RES-01：内置名 / 相对路径 / 注册名 / 找不到 ----------

#[test]
fn builtin_names_resolve_from_the_data_contract_without_consulting_the_resolver() {
    // 设计 §8.8 第 1 条 / API-22：内置名是数据契约（profile 里就写 cordis:include）。
    let builtins = Builtins::preinstalled();
    assert_eq!(
        builtins.names().collect::<Vec<_>>(),
        vec![CORDIS_GROUP, CORDIS_INCLUDE]
    );
    // 键是完整 specifier（cordis:group / cordis:include），不是去前缀的 suffix（契约 API-22）。
    assert!(builtins.contains(CORDIS_GROUP));
    assert!(builtins.contains(CORDIS_INCLUDE));
    assert!(!builtins.contains("group"));
    assert!(!builtins.contains("include"));
    assert_eq!(builtins.get("group"), None);
    let base = Path::new("/proj/src/cordis.yml");
    let resolver = UnreachableResolver;

    assert_eq!(
        resolve_name("cordis:group", base, &builtins, &resolver),
        Ok(ResolvedModule::Builtin(BuiltinKind::Group))
    );
    assert_eq!(
        resolve_name("cordis:include", base, &builtins, &resolver),
        Ok(ResolvedModule::Builtin(BuiltinKind::Include))
    );
    // 解析结果的两种取值方式。
    let resolved = resolve_name("cordis:group", base, &builtins, &resolver).expect("内置名");
    assert_eq!(resolved.builtin(), Some(BuiltinKind::Group));
    assert!(resolved.factory().is_none());
    // 宿主可以换内置名表（空表时两个预置名也解析不到）。
    let empty = Builtins::empty();
    assert_eq!(
        resolve_name("cordis:group", base, &empty, &resolver),
        Err(ResolveError::ModuleNotFound {
            name: "cordis:group".into()
        })
    );
}

#[test]
fn unknown_cordis_builtin_is_module_not_found_and_never_reaches_the_resolver() {
    // `cordis:` 前缀但不在内置表里 → ModuleNotFound（不落到宿主解析器）。
    let builtins = Builtins::preinstalled();
    let base = Path::new("/proj/src/cordis.yml");
    let resolver = UnreachableResolver;

    assert_eq!(
        resolve_name("cordis:missing", base, &builtins, &resolver),
        Err(ResolveError::ModuleNotFound {
            name: "cordis:missing".into()
        })
    );
    assert_eq!(
        resolve_name("cordis:", base, &builtins, &resolver),
        Err(ResolveError::ModuleNotFound {
            name: "cordis:".into()
        })
    );
    assert_eq!(
        ResolveError::ModuleNotFound {
            name: "cordis:missing".into()
        }
        .to_string(),
        "module not found: cordis:missing"
    );
}

#[test]
fn relative_path_is_resolved_against_the_base_and_handed_to_the_resolver_as_an_absolute_path() {
    // 设计 §8.8 第 2 条：相对路径按 base 解析成绝对路径，再交给宿主解析器。
    let factory: Rc<dyn PluginFactory> = plugin_factory(|| Demo);
    let resolver = RecordingResolver::new("/proj", Ok(factory.clone()));
    let builtins = Builtins::preinstalled();
    let base = Path::new("/proj/src/cordis.yml");

    let resolved = resolve_name("./plugin.js", base, &builtins, &resolver).expect("相对路径");
    assert_same_factory(&resolved, &factory);
    assert!(resolved.builtin().is_none());

    let _ = resolve_name("../shared.js", base, &builtins, &resolver).expect("父目录相对路径");
    assert_eq!(
        resolver.seen(),
        vec![
            (ScopeKey::new("/proj"), "/proj/src/plugin.js".to_owned()),
            (ScopeKey::new("/proj"), "/proj/shared.js".to_owned()),
        ]
    );

    // 词法归一：`.` 与 `..` 不出现在交出去的路径里。
    assert_eq!(
        resolve_relative(base, "./sub/../plugin.js"),
        PathBuf::from("/proj/src/plugin.js")
    );
    // 不钳制越出项目根的路径：纯词法归一的产物原样交宿主解析器（包含性检查归宿主）。
    assert_eq!(
        resolve_relative(base, "../../../etc/x.yml"),
        PathBuf::from("/etc/x.yml")
    );
    assert!(is_relative_specifier("./plugin.js"));
    assert!(is_relative_specifier("../plugin.js"));
    assert!(!is_relative_specifier("cordis:group"));
    assert!(!is_relative_specifier("fixture-dep"));
    assert!(!is_relative_specifier("/abs/plugin.js"));
}

#[test]
fn relative_path_not_found_reports_the_entry_specifier_not_the_absolute_path() {
    // 「找不到报在 name 位置」（§8.8 第 4 条）：ModuleNotFound.name 用原 specifier。
    let resolver = RecordingResolver::new(
        "/proj",
        Err(ResolveError::ModuleNotFound {
            name: "/proj/src/missing.js".into(),
        }),
    );
    let builtins = Builtins::preinstalled();

    assert_eq!(
        resolve_name(
            "./missing.js",
            Path::new("/proj/src/cordis.yml"),
            &builtins,
            &resolver
        ),
        Err(ResolveError::ModuleNotFound {
            name: "./missing.js".into()
        })
    );
    // 交出去的仍是绝对路径（解析过的产物），只是错误里的 name 换回 specifier。
    assert_eq!(
        resolver.seen(),
        vec![(ScopeKey::new("/proj"), "/proj/src/missing.js".to_owned())]
    );
}

#[test]
fn registered_name_resolves_from_the_static_registry_within_the_projects_scope() {
    let resolver = StaticResolver::new(MarkedDirs::new(&["/proj"]));
    let builtins = Builtins::preinstalled();
    let base = Path::new("/proj/src/cordis.yml");
    let factory: Rc<dyn PluginFactory> = plugin_factory(|| Demo);

    // 项目内注册名（裸名）与按绝对路径注册的相对路径产物都能命中。
    resolver.register("fixture-dep", factory.clone());
    resolver.register("/proj/src/plugin.js", factory.clone());

    let resolved = resolve_name("fixture-dep", base, &builtins, &resolver).expect("注册名");
    assert_same_factory(&resolved, &factory);
    let resolved = resolve_name("./plugin.js", base, &builtins, &resolver).expect("相对路径产物");
    assert_same_factory(&resolved, &factory);
}

#[test]
fn missing_name_and_missing_relative_path_are_module_not_found_at_the_entry_name() {
    let resolver = StaticResolver::new(MarkedDirs::new(&["/proj"]));
    let builtins = Builtins::preinstalled();
    let base = Path::new("/proj/src/cordis.yml");

    assert_eq!(
        resolve_name("fixture-dep/missing", base, &builtins, &resolver),
        Err(ResolveError::ModuleNotFound {
            name: "fixture-dep/missing".into()
        })
    );
    assert_eq!(
        resolve_name("./missing.js", base, &builtins, &resolver),
        Err(ResolveError::ModuleNotFound {
            name: "./missing.js".into()
        })
    );
    // 两次都查了表、都没缓存（失败不缓存）。
    assert_eq!(resolver.lookups(), 2);
    assert_eq!(resolver.cache_hits(), 0);
}

#[test]
fn other_errors_propagate_without_being_wrapped_as_module_not_found() {
    // 归属判定（§8.8）：只有「这个 name 本身找不到」才是 ModuleNotFound，其它错误走 Other。
    let payload = Err(ResolveError::Other("resolver exploded".into()));
    let resolver = RecordingResolver::new("/proj", payload.clone());
    let builtins = Builtins::preinstalled();
    let base = Path::new("/proj/src/cordis.yml");

    assert_eq!(
        resolve_name("fixture-dep", base, &builtins, &resolver),
        Err(ResolveError::Other("resolver exploded".into()))
    );
    // 相对路径的 Other 也原样走，不换成 ModuleNotFound、不改 name。
    assert_eq!(
        resolve_name("./plugin.js", base, &builtins, &resolver),
        Err(ResolveError::Other("resolver exploded".into()))
    );
    assert_eq!(
        ResolveError::Other("resolver exploded".into()).to_string(),
        "resolver exploded"
    );
}

// ---------- S-RES-02：scope / 缓存 / 重试 ----------

#[test]
fn scope_of_walks_up_to_the_nearest_project_marker() {
    // 设计 §6.6：「最近祖先里的 .cordis/ 或 cordis.toml」；探测由宿主答。
    assert_eq!(DEFAULT_SCOPE_MARKERS, [".cordis", "cordis.toml"]);

    let resolver = StaticResolver::new(MarkedDirs::new(&["/proj"]));
    let scope = ScopeKey::new("/proj");
    assert_eq!(
        resolver.scope_of(Path::new("/proj/src/deep/cordis.yml")),
        scope
    );
    assert_eq!(resolver.scope_of(Path::new("/proj/cordis.yml")), scope);
    // 另一个项目的 base 不会串到 /proj。
    assert_eq!(
        resolver.scope_of(Path::new("/other/src/cordis.yml")),
        ScopeKey::new("/other/src")
    );

    // 最近的祖先优先：内层 marker 比外层更近。
    let nested = StaticResolver::new(MarkedDirs::new(&["/proj", "/proj/nested"]));
    assert_eq!(
        nested.scope_of(Path::new("/proj/nested/src/cordis.yml")),
        ScopeKey::new("/proj/nested")
    );
    assert_eq!(
        nested.scope_of(Path::new("/proj/src/cordis.yml")),
        ScopeKey::new("/proj")
    );

    // 宿主的探测也可以是闭包（默认标记名的现成写法）。
    let closure = StaticResolver::new(|dir: &Path| dir == Path::new("/by-closure"));
    assert_eq!(
        closure.scope_of(Path::new("/by-closure/src/cordis.yml")),
        ScopeKey::new("/by-closure")
    );
}

#[test]
fn relative_base_without_a_directory_component_resolves_against_dot() {
    // 没有目录成分的相对 base（如 `cordis.yml`）按当前目录形态 `.` 算，不把文件自身当目录。
    assert_eq!(
        resolve_relative(Path::new("cordis.yml"), "./p.js"),
        PathBuf::from("p.js")
    );
    assert_eq!(
        resolve_relative(Path::new("src/cordis.yml"), "./p.js"),
        PathBuf::from("src/p.js")
    );
    let resolver = StaticResolver::new(MarkedDirs::new(&[]));
    assert_eq!(
        resolver.scope_of(Path::new("cordis.yml")),
        ScopeKey::new(".")
    );
}

#[test]
fn scope_of_falls_back_to_the_base_directory_when_no_marker_exists() {
    // 没有标记时取最保守的一档：base 目录自身成一 scope（不向上共享、也不退到文件系统根）。
    let resolver = StaticResolver::new(MarkedDirs::new(&[]));
    assert_eq!(
        resolver.scope_of(Path::new("/loose/src/cordis.yml")),
        ScopeKey::new("/loose/src")
    );
    assert_eq!(
        resolver.scope_of(Path::new("/loose/src/sub/cordis.yml")),
        ScopeKey::new("/loose/src/sub")
    );
    assert_ne!(
        resolver.scope_of(Path::new("/loose/src/cordis.yml")).root(),
        Path::new("/")
    );
    // base 在文件系统根时退到根目录本身。
    assert_eq!(
        resolver.scope_of(Path::new("/cordis.yml")),
        ScopeKey::new("/")
    );
}

#[test]
fn same_scope_reuses_the_cached_factory_and_skips_the_registry() {
    // 上游第 2 条（「同 scope 共享解析」）：同一 scope 下换个 base 文件也命中同一缓存项。
    let resolver = StaticResolver::new(MarkedDirs::new(&["/proj"]));
    let builtins = Builtins::preinstalled();
    let factory: Rc<dyn PluginFactory> = plugin_factory(|| Demo);
    resolver.register("fixture-dep", factory.clone());

    let first = resolve_name(
        "fixture-dep",
        Path::new("/proj/src/cordis.yml"),
        &builtins,
        &resolver,
    )
    .expect("第一次解析");
    let second = resolve_name(
        "fixture-dep",
        Path::new("/proj/other/cordis.yml"),
        &builtins,
        &resolver,
    )
    .expect("同 scope 再解析");

    // 同一工厂（Rc 同一份）且第二次不再查表。
    assert_eq!(first, second);
    assert_same_factory(&first, &factory);
    assert_eq!(resolver.lookups(), 1);
    assert_eq!(resolver.cache_hits(), 1);

    // 直接经 PluginResolver 再解一次也是缓存命中。
    let scope = ScopeKey::new("/proj");
    let again = resolver.resolve(&scope, "fixture-dep").expect("直接调用");
    assert!(Rc::ptr_eq(&again, &factory));
    assert_eq!(resolver.lookups(), 1);
    assert_eq!(resolver.cache_hits(), 2);
}

#[test]
fn different_scopes_keep_independent_cache_entries() {
    // 上游第 2 条（「项目 scope 互相独立」）：不同 scope 各自查表、不共享缓存项。
    let resolver = StaticResolver::new(MarkedDirs::new(&["/one", "/two"]));
    let builtins = Builtins::preinstalled();
    let factory: Rc<dyn PluginFactory> = plugin_factory(|| Demo);
    resolver.register("fixture-dep", factory.clone());

    let one = resolve_name(
        "fixture-dep",
        Path::new("/one/src/cordis.yml"),
        &builtins,
        &resolver,
    )
    .expect("scope one");
    let two = resolve_name(
        "fixture-dep",
        Path::new("/two/src/cordis.yml"),
        &builtins,
        &resolver,
    )
    .expect("scope two");

    assert_eq!(one, two);
    assert_eq!(resolver.lookups(), 2);
    assert_eq!(resolver.cache_hits(), 0);

    // 两个 scope 的缓存项都在：再解各自一次都命中。
    let _ = resolve_name(
        "fixture-dep",
        Path::new("/one/src/cordis.yml"),
        &builtins,
        &resolver,
    );
    let _ = resolve_name(
        "fixture-dep",
        Path::new("/two/other/cordis.yml"),
        &builtins,
        &resolver,
    );
    assert_eq!(resolver.lookups(), 2);
    assert_eq!(resolver.cache_hits(), 2);
}

#[test]
fn failed_resolution_is_not_cached_and_retrying_after_register_succeeds() {
    // 失败不缓存（D-M2-17 / §8.8 第 5 条）：解析失败之后登记，下一轮能成功。
    let resolver = StaticResolver::new(MarkedDirs::new(&["/proj"]));
    let builtins = Builtins::preinstalled();
    let base = Path::new("/proj/src/cordis.yml");

    assert_eq!(
        resolve_name("fixture-dep", base, &builtins, &resolver),
        Err(ResolveError::ModuleNotFound {
            name: "fixture-dep".into()
        })
    );
    assert_eq!(resolver.lookups(), 1);
    assert_eq!(resolver.cache_hits(), 0);

    let factory: Rc<dyn PluginFactory> = plugin_factory(|| Demo);
    resolver.register("fixture-dep", factory.clone());

    let retried = resolve_name("fixture-dep", base, &builtins, &resolver).expect("重试成功");
    assert_same_factory(&retried, &factory);
    assert_eq!(resolver.lookups(), 2);
    assert_eq!(resolver.cache_hits(), 0);

    // 成功后进缓存：再解一次不再查表。
    let _ = resolve_name("fixture-dep", base, &builtins, &resolver).expect("命中缓存");
    assert_eq!(resolver.lookups(), 2);
    assert_eq!(resolver.cache_hits(), 1);
}

#[test]
fn registering_or_unregistering_a_name_invalidates_only_its_cache_entries() {
    let resolver = StaticResolver::new(MarkedDirs::new(&["/proj"]));
    let builtins = Builtins::preinstalled();
    let base = Path::new("/proj/src/cordis.yml");
    let first: Rc<dyn PluginFactory> = plugin_factory(|| Demo);
    let second: Rc<dyn PluginFactory> = plugin_factory(|| Demo);

    resolver.register("demo", first.clone());
    resolver.register("other", first.clone());
    resolver.register("demo", second.clone());
    assert_eq!(
        resolver.registered(),
        vec![PluginId::new("demo"), PluginId::new("other")]
    );

    // 换掉 demo 的工厂后，原来缓存的 demo（如果有）要失效；other 的缓存保留。
    let _ = resolve_name("other", base, &builtins, &resolver).expect("other");
    let _ = resolve_name("demo", base, &builtins, &resolver).expect("demo");
    assert_eq!(resolver.lookups(), 2);
    resolver.register("demo", first.clone());
    let after = resolve_name("demo", base, &builtins, &resolver).expect("重新登记后");
    assert_same_factory(&after, &first);
    assert_eq!(resolver.lookups(), 3, "demo 的缓存被失效，重新查表");
    let _ = resolve_name("other", base, &builtins, &resolver).expect("other 仍命中");
    assert_eq!(resolver.lookups(), 3, "other 的缓存没被动");
    assert_eq!(resolver.cache_hits(), 1);

    // 注销后同名再解析回 ModuleNotFound，缓存项一起失效。
    assert!(resolver.unregister("demo").is_some());
    assert_eq!(
        resolve_name("demo", base, &builtins, &resolver),
        Err(ResolveError::ModuleNotFound {
            name: "demo".into()
        })
    );
    assert_eq!(resolver.lookups(), 4);
    assert!(resolver.unregister("absent").is_none());
}

// ---------- PluginFactory：造插件 + 配置校验 ----------

#[test]
fn plugin_factory_spawns_the_plugin_into_the_context_and_validates_the_value_config() {
    let root = Context::root();

    // `Config = Value` 的插件：原样进门。
    let demo = plugin_factory(|| Demo);
    let fiber = demo.spawn(&root, json!({})).expect("spawn demo");
    assert_eq!(fiber.name(), "demo");
    assert_eq!(block_on(fiber.await_settled()), Ok(()));
    assert_eq!(fiber.state(), FiberState::Active);

    // 带自定义 Config 的插件：Value 先按 `Plugin::Config::validate` 校验再 `ctx.plugin`。
    let tagged = plugin_factory(|| TagPlugin);
    let fiber = tagged
        .spawn(&root, json!({"tag": "x"}))
        .expect("spawn tagged");
    assert_eq!(fiber.name(), "tagged");
    assert_eq!(block_on(fiber.await_settled()), Ok(()));
    assert_eq!(fiber.state(), FiberState::Active);

    let error = tagged
        .spawn(&root, json!({}))
        .expect_err("缺 tag 要校验失败");
    assert_eq!(error.code, ErrorCode::ConfigInvalid);
    assert!(error.message.contains("tag"), "{}", error.message);
}
