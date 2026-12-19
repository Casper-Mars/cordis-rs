//! 模块解析与项目 scope（API-22；L10 静态部分；设计 §6.6 / §8.8 / D-M2-17）。
//!
//! 两个注入接缝 + 一份内置名数据契约：
//!
//! - [`PluginResolver`]：宿主注入的解析器（`scope_of(base)` + `resolve(scope, name)`）；本模块给一个
//!   静态注册表实现 [`StaticResolver`]（按项目 scope 缓存解析结果，**失败不缓存**）。
//! - [`PluginFactory`]：对象安全的「造插件并装到上下文」工厂。`Plugin` 是 `Sized` 的
//!   （`apply(self: Rc<Self>, ..)` 需要具体类型），`Rc<dyn Plugin>` 写不出来；[`plugin_factory`]
//!   把任意 `Plugin` 包成它（选型与代价见该 trait 的文档）。
//! - [`Builtins`]：`cordis:` 内置名是数据契约（M2 预置 `cordis:group` / `cordis:include`），
//!   不是宿主的注册项。
//!
//! [`resolve_name`] 是 L10 的优先级入口（`cordis:` 内置名 → 相对路径按 base 解析成绝对路径 →
//! 其它 name 交给宿主解析器）；entry 树落地后 `EntryTree::import` 直接走它。
//!
//! ## 边界
//!
//! - **不碰文件系统**（不变式 6）：scope 的「向上找项目标记」由宿主给的 [`ScopeMarkers`] 回答；
//!   本模块只拼路径（词法归一，不查目录是否存在）。
//! - **不复刻 Node 解析器**（D-M2-17）：不读 `package.json`、不写 `.cordis/resolve.mjs`、不做
//!   rename 重试；静态注册表意味着同一 scope 的 name → 工厂在 M2 运行期内是常量，缓存只是备忘。
//! - **不做动态后端**（M4）：`PluginFactory` 只造 Tier 1 的静态插件。
//!
//! ## 例子：内置名、注册名与 scope 缓存
//!
//! ```
//! use std::path::Path;
//! use std::rc::Rc;
//!
//! use cordis_core::{Context, CordisError, LocalBoxFuture, Plugin};
//! use cordis_loader::resolve::{
//!     BuiltinKind, Builtins, PluginResolver, ResolveError, ResolvedModule, ScopeKey, ScopeMarkers,
//!     StaticResolver, plugin_factory, resolve_name,
//! };
//! use serde_json::Value;
//!
//! struct Demo;
//! impl Plugin for Demo {
//!     type Config = Value;
//!     fn name(&self) -> &str { "demo" }
//!     fn apply(self: Rc<Self>, _ctx: Context, _config: Value)
//!         -> LocalBoxFuture<'static, Result<(), CordisError>> { Box::pin(async { Ok(()) }) }
//! }
//!
//! // 项目标记由宿主答（这里只把 `/proj` 标成项目根）；loader 不碰文件系统。
//! struct Markers;
//! impl ScopeMarkers for Markers {
//!     fn has_marker(&self, dir: &Path) -> bool { dir == Path::new("/proj") }
//! }
//!
//! let resolver = StaticResolver::new(Markers);
//! let factory = plugin_factory(|| Demo);
//! resolver.register("demo", factory);
//!
//! let builtins = Builtins::preinstalled();
//! let base = Path::new("/proj/src/cordis.yml");
//!
//! // 1. `cordis:` 内置名：数据契约里的两个名字直接命中，不查解析器。
//! assert!(matches!(
//!     resolve_name("cordis:include", base, &builtins, &resolver),
//!     Ok(ResolvedModule::Builtin(BuiltinKind::Include)),
//! ));
//!
//! // 2. 注册名：按 base 所在的项目 scope 命中；同一 scope 换个 base 也命中缓存。
//! let first = resolve_name("demo", base, &builtins, &resolver).expect("注册名");
//! let second = resolve_name("demo", Path::new("/proj/other/cordis.yml"), &builtins, &resolver)
//!     .expect("同一 scope 再解析");
//! assert_eq!(first, second);
//! assert_eq!(resolver.lookups(), 1, "第二次命中 scope 缓存，不再查表");
//!
//! // 3. 找不到：`ModuleNotFound`，name 是 entry 的 specifier。
//! assert_eq!(
//!     resolve_name("nope", base, &builtins, &resolver),
//!     Err(ResolveError::ModuleNotFound { name: "nope".into() }),
//! );
//!
//! // 4. 解析结果能造出插件：spawn 进上下文，拿回 Fiber 句柄。
//! let ctx = Context::root();
//! let ResolvedModule::Plugin(factory) = first else { unreachable!() };
//! let fiber = factory.spawn(&ctx, Value::Null).expect("spawn");
//! assert_eq!(fiber.name(), "demo");
//!
//! // scope 键就是项目根：`scope_of` 从 base 目录向上找项目标记。
//! assert_eq!(resolver.scope_of(base), ScopeKey::new("/proj"));
//! ```

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use cordis_core::{Config, Context, CordisError, Fiber, Plugin};
use serde_json::Value;

/// `cordis:` 内置名：group 嵌套子树的载体（M2 的载体插件本体由后续卡落地）。
pub const CORDIS_GROUP: &str = "cordis:group";

/// `cordis:` 内置名：include 文件挂载的载体。
pub const CORDIS_INCLUDE: &str = "cordis:include";

/// 默认项目标记名（设计 §6.6）：[`StaticResolver::scope_of`] 向上找的就是它们；「目录里有没有标记」
/// 由宿主给的 [`ScopeMarkers`] 回答（loader 不碰文件系统）。
pub const DEFAULT_SCOPE_MARKERS: [&str; 2] = [".cordis", "cordis.toml"];

/// `cordis:` 内置载体种类（M2 只有两个；M3 的插件包形态复用同一内置名）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuiltinKind {
    /// `cordis:group`。
    Group,
    /// `cordis:include`。
    Include,
}

/// `cordis:` 内置名表：名字是数据契约（profile 里就写 `cordis:include`），不是宿主的注册项。
///
/// 键是**完整 specifier**（`cordis:group` / `cordis:include`），**不是去前缀的 suffix**（不是
/// `group` / `include`）——内置名是数据契约，profile 里写的就是完整名字；口径以契约 API-22 为准
/// （设计 §8.8 的 `loader.builtins[name[7..]]` 是 Node 侧的写法，已加差异注记）。
/// [`Builtins::preinstalled`] 是 M2 预置的两个；`Loader::builtins()`（Loader 卡）返回的就是这张表。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Builtins {
    entries: BTreeMap<String, BuiltinKind>,
}

impl Builtins {
    /// 空表（宿主完全接管内置名时用）。
    pub fn empty() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }

    /// M2 预置的内置名表：`cordis:group` / `cordis:include`。
    pub fn preinstalled() -> Self {
        let mut builtins = Self::empty();
        builtins.insert(CORDIS_GROUP, BuiltinKind::Group);
        builtins.insert(CORDIS_INCLUDE, BuiltinKind::Include);
        builtins
    }

    /// 加 / 换一个内置名；返回被替换掉的旧值。
    pub fn insert(&mut self, name: impl Into<String>, kind: BuiltinKind) -> Option<BuiltinKind> {
        self.entries.insert(name.into(), kind)
    }

    /// 按完整 specifier 查内置名。
    pub fn get(&self, name: &str) -> Option<BuiltinKind> {
        self.entries.get(name).copied()
    }

    /// 是否有这个内置名。
    pub fn contains(&self, name: &str) -> bool {
        self.entries.contains_key(name)
    }

    /// 表里所有内置名（按字典序）。
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }
}

/// 解析失败（`ResolveError`，设计 §6.6）。
///
/// **归属判定**（§8.8）：只有「这个 name 本身找不到」才是 [`ResolveError::ModuleNotFound`]；
/// 其它失败（宿主解析器内部错、相对路径算不出 UTF-8 名字等）走 [`ResolveError::Other`]，
/// 不给 entry 的 `name` 乱扣「找不到」的帽子。
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ResolveError {
    /// 这个 `name` 本身解析不到（报告位置是 entry 的 `name`）。
    ModuleNotFound {
        /// 解析失败的 specifier（相对路径找不到时是**原 specifier**，不是绝对路径）。
        name: String,
    },
    /// 其它失败（不是「name 本身找不到」）。
    Other(String),
}

impl fmt::Display for ResolveError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ModuleNotFound { name } => write!(formatter, "module not found: {name}"),
            Self::Other(reason) => formatter.write_str(reason),
        }
    }
}

impl std::error::Error for ResolveError {}

/// 项目 scope 的键：项目根目录。**缓存键**（设计 §6.6）。
///
/// 由 [`PluginResolver::scope_of`] 从 base 目录向上找项目标记得出（[`StaticResolver::scope_of`]
/// 是默认口径）。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ScopeKey {
    root: PathBuf,
}

impl ScopeKey {
    /// 用项目根目录造一个 scope 键。
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// 项目根目录。
    pub fn root(&self) -> &Path {
        &self.root
    }
}

/// 项目标记探测接缝：scope 的「向上找项目标记」要问「这个目录是不是项目根」，
/// 而 loader 不碰文件系统（不变式 6），所以由宿主回答。
///
/// 默认标记名见 [`DEFAULT_SCOPE_MARKERS`]（`.cordis/` 或 `cordis.toml`）；宿主用闭包时
/// `|dir: &Path| DEFAULT_SCOPE_MARKERS.iter().any(|m| dir.join(m).exists())` 即可。
pub trait ScopeMarkers {
    /// `dir` 自身是否带项目标记。
    fn has_marker(&self, dir: &Path) -> bool;
}

impl<F> ScopeMarkers for F
where
    F: Fn(&Path) -> bool,
{
    fn has_marker(&self, dir: &Path) -> bool {
        self(dir)
    }
}

/// 注册表里的插件标识（静态注册名）。
///
/// 键就是交给解析器的 name：项目内注册名（如 `fixture-dep`），或已按 base 解析成绝对路径的
/// 相对路径产物（如 `/proj/src/plugin.js`）。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PluginId(String);

impl PluginId {
    /// 用注册名造一个标识。
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    /// 注册名字符串。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PluginId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl From<&str> for PluginId {
    fn from(name: &str) -> Self {
        Self::new(name)
    }
}

impl From<String> for PluginId {
    fn from(name: String) -> Self {
        Self(name)
    }
}

/// 静态注册的插件产物（Tier 1）的对象安全工厂（设计 §6.6）。
///
/// `Plugin` 是 `Sized` 的（`apply(self: Rc<Self>, ctx, config)` 需要具体类型，`Config` 还是
/// 关联类型），`Rc<dyn Plugin>` 写不出来，所以工厂把「造实例 + 装到上下文」压成一个对象安全的
/// 方法 [`PluginFactory::spawn`]：每次 `spawn` 造一个新实例、把 `Value` 配置按该插件的
/// `Plugin::Config::validate` 校验后 `ctx.plugin(..)`，返回 `Fiber` 句柄。
///
/// 代价（选型说明）：拿不到 `Rc<dyn Plugin>` 本体（插件类型不可擦除后的再取用；要观察 / 驱动一律
/// 走返回的 `Fiber`）；配置统一以 `Value` 进门（entry 的原始配置值就是这个形状）。
pub trait PluginFactory {
    /// 造一个本插件实例并装到 `ctx` 上；`config` 是 entry 的原始配置值。
    ///
    /// # Errors
    ///
    /// `config` 通不过 `Plugin::Config::validate` 时回 `config.invalid`；
    /// `ctx.plugin` 的上下文错误原样返回。
    fn spawn(&self, ctx: &Context, config: Value) -> Result<Fiber, CordisError>;
}

struct PluginFnFactory<P, F> {
    make: F,
    _plugin: PhantomData<fn() -> P>,
}

impl<P, F> PluginFactory for PluginFnFactory<P, F>
where
    P: Plugin,
    F: Fn() -> P,
{
    fn spawn(&self, ctx: &Context, config: Value) -> Result<Fiber, CordisError> {
        let plugin = (self.make)();
        let typed = P::Config::validate(&config).map_err(|error| {
            // entry 驱动的那一路（`Entry::init` 把 entry 自己的 ctx 交进来）能指回源文件：配置值
            // 校验失败经 `Entry::trace_validation` 补上 `file:line:col`（设计 §8.1「resolve 带
            // trace_validation」；对齐 dsh 里 `internal/config` 的 trace 钩子）。没有 entry 注解的
            // 调用方（宿主直接 `spawn` / 测试）原样拿到 `invalid config:` 列表。
            let error = match crate::entry::entry_of(ctx) {
                Some(entry) => entry.trace_validation(&error),
                None => error,
            };
            CordisError::from(error)
        })?;
        ctx.plugin(plugin, typed)
    }
}

/// 把一个 `Plugin` 类型包成对象安全的 [`PluginFactory`]：每次 `spawn` 用 `make` 造一个新实例。
///
/// ```
/// use cordis_core::{Context, CordisError, LocalBoxFuture, Plugin};
/// use cordis_loader::resolve::plugin_factory;
/// use serde_json::Value;
///
/// struct Echo;
/// impl Plugin for Echo {
///     type Config = Value;
///     fn name(&self) -> &str { "echo" }
///     fn apply(self: std::rc::Rc<Self>, _ctx: Context, _config: Value)
///         -> LocalBoxFuture<'static, Result<(), CordisError>> { Box::pin(async { Ok(()) }) }
/// }
///
/// let factory = plugin_factory(|| Echo);
/// let ctx = Context::root();
/// let fiber = factory.spawn(&ctx, Value::Null).expect("spawn");
/// assert_eq!(fiber.name(), "echo");
/// ```
pub fn plugin_factory<P, F>(make: F) -> Rc<dyn PluginFactory>
where
    P: Plugin,
    F: Fn() -> P + 'static,
{
    Rc::new(PluginFnFactory {
        make,
        _plugin: PhantomData,
    })
}

/// 一次 name 解析的产物（[`resolve_name`] 的返回）。
///
/// `PartialEq` 按身份比：`Builtin` 比种类，`Plugin` 比工厂的 `Rc` 指针（同一工厂才算相等）。
#[derive(Clone)]
pub enum ResolvedModule {
    /// `cordis:` 内置名（载体插件由 Loader 挂；M2 只有 group / include）。
    Builtin(BuiltinKind),
    /// 宿主解析器给的插件工厂。
    Plugin(Rc<dyn PluginFactory>),
}

impl ResolvedModule {
    /// 命中内置名时给出种类。
    pub fn builtin(&self) -> Option<BuiltinKind> {
        match self {
            Self::Builtin(kind) => Some(*kind),
            Self::Plugin(_) => None,
        }
    }

    /// 命中宿主解析器时给出工厂。
    pub fn factory(&self) -> Option<&Rc<dyn PluginFactory>> {
        match self {
            Self::Builtin(_) => None,
            Self::Plugin(factory) => Some(factory),
        }
    }
}

impl PartialEq for ResolvedModule {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Builtin(left), Self::Builtin(right)) => left == right,
            (Self::Plugin(left), Self::Plugin(right)) => Rc::ptr_eq(left, right),
            _ => false,
        }
    }
}

impl Eq for ResolvedModule {}

impl fmt::Debug for ResolvedModule {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Builtin(kind) => write!(formatter, "Builtin({kind:?})"),
            Self::Plugin(_) => formatter.write_str("Plugin(<factory>)"),
        }
    }
}

/// 宿主注入的模块解析器（API-22）：按项目 scope 把 name 解析成插件工厂。
pub trait PluginResolver {
    /// 由 base 位置得项目 scope 键。
    ///
    /// `base` 是配置文件路径（base_url 的文件系统形态）；实现取它的父目录向上找项目标记得出
    /// scope 键。
    fn scope_of(&self, base: &Path) -> ScopeKey;

    /// 在 `scope` 里把 `name` 解析成插件工厂。
    ///
    /// # Errors
    ///
    /// 「这个 name 本身解析不到」回 [`ResolveError::ModuleNotFound`]（`name` 用传进来的那个）；
    /// 其它失败回 [`ResolveError::Other`]。
    fn resolve(&self, scope: &ScopeKey, name: &str) -> Result<Rc<dyn PluginFactory>, ResolveError>;
}

/// 静态注册表实现：注册名 → 工厂，按 `(scope, name)` 缓存解析结果。
///
/// - **失败不缓存**：解析不到时不留缓存项，下一轮（登记之后）重试能成功（对齐 dsh 的「写失败删
///   缓存项」语义，D-M2-17）。
/// - **注册表变更失效**：`register` / `unregister` 会把该 name 的缓存项清掉，改完立即生效。
/// - **可观察**：[`StaticResolver::lookups`] 是查表次数、[`StaticResolver::cache_hits`] 是命中
///   缓存的次数 —— 缓存只是备忘，命中时不再查表。
#[derive(Debug)]
pub struct StaticResolver {
    markers: Rc<dyn ScopeMarkers>,
    registry: RefCell<BTreeMap<PluginId, Rc<dyn PluginFactory>>>,
    cache: RefCell<BTreeMap<(ScopeKey, String), Rc<dyn PluginFactory>>>,
    lookups: Cell<usize>,
    cache_hits: Cell<usize>,
}

impl fmt::Debug for dyn ScopeMarkers {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("<scope markers>")
    }
}

impl fmt::Debug for dyn PluginFactory {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("<plugin factory>")
    }
}

impl StaticResolver {
    /// 用宿主给的项目标记探测建一个空注册表。
    pub fn new(markers: impl ScopeMarkers + 'static) -> Self {
        Self {
            markers: Rc::new(markers),
            registry: RefCell::new(BTreeMap::new()),
            cache: RefCell::new(BTreeMap::new()),
            lookups: Cell::new(0),
            cache_hits: Cell::new(0),
        }
    }

    /// 登记一个 name → 工厂（同 id 再登记会替换）；返回被替换掉的旧工厂。
    ///
    /// 该 name 的缓存项一起失效（注册表变了，缓存不能留着旧答案）。
    pub fn register(
        &self,
        id: impl Into<PluginId>,
        factory: Rc<dyn PluginFactory>,
    ) -> Option<Rc<dyn PluginFactory>> {
        let id = id.into();
        self.cache
            .borrow_mut()
            .retain(|(_, name), _| name != id.as_str());
        self.registry.borrow_mut().insert(id, factory)
    }

    /// 注销一个 name；返回被删掉的工厂。该 name 的缓存项一起失效。
    pub fn unregister(&self, name: &str) -> Option<Rc<dyn PluginFactory>> {
        self.cache
            .borrow_mut()
            .retain(|(_, cached), _| cached != name);
        self.registry.borrow_mut().remove(&PluginId::new(name))
    }

    /// 当前登记的全部 name（按字典序）。
    pub fn registered(&self) -> Vec<PluginId> {
        self.registry.borrow().keys().cloned().collect()
    }

    /// 查表次数（缓存命中不算）。
    pub fn lookups(&self) -> usize {
        self.lookups.get()
    }

    /// 命中 scope 缓存的次数。
    pub fn cache_hits(&self) -> usize {
        self.cache_hits.get()
    }

    /// 丢掉全部缓存项（注册表不动；下一次解析重新查表）。
    pub fn clear_cache(&self) {
        self.cache.borrow_mut().clear();
    }
}

impl PluginResolver for StaticResolver {
    /// 从 base 目录向上找最近一个带项目标记的祖先，作为 scope 根。
    ///
    /// **没有标记时**（最保守的一档）：scope 根就是 base 目录自身 —— 不与祖先 / 兄弟目录共享缓存，
    /// 也不退到文件系统根（那会让互不相关的配置共用一个 scope）。
    fn scope_of(&self, base: &Path) -> ScopeKey {
        let dir = base_dir(base);
        let mut cursor = dir.as_path();
        loop {
            if self.markers.has_marker(cursor) {
                return ScopeKey::new(cursor.to_path_buf());
            }
            match cursor.parent() {
                Some(parent) if !parent.as_os_str().is_empty() => cursor = parent,
                _ => break,
            }
        }
        ScopeKey::new(dir)
    }

    fn resolve(&self, scope: &ScopeKey, name: &str) -> Result<Rc<dyn PluginFactory>, ResolveError> {
        let key = (scope.clone(), name.to_owned());
        let cached = self.cache.borrow().get(&key).cloned();
        if let Some(factory) = cached {
            self.cache_hits.set(self.cache_hits.get() + 1);
            return Ok(factory);
        }
        self.lookups.set(self.lookups.get() + 1);
        let found = self.registry.borrow().get(&PluginId::new(name)).cloned();
        match found {
            Some(factory) => {
                self.cache.borrow_mut().insert(key, factory.clone());
                Ok(factory)
            }
            // 失败不缓存：下次还能再查（登记之后就能成功）。
            None => Err(ResolveError::ModuleNotFound {
                name: name.to_owned(),
            }),
        }
    }
}

/// 相对 specifier 的判定：`./` 或 `../` 前缀（设计 §8.8 的两种）。
///
/// 其它形态（`node:` 内建模块、URL、Windows 盘符、裸包名）都不在这里处理，原样交给宿主解析器。
pub fn is_relative_specifier(name: &str) -> bool {
    name.starts_with("./") || name.starts_with("../")
}

/// 把相对 specifier 按 base 解析成路径：相对 base 所在目录，词法归一（不查文件系统）。
///
/// base 是绝对路径时产物是绝对路径；base 是相对路径时产物按字面归一（不取当前目录）；没有目录
/// 成分的 base（如 `cordis.yml`）按当前目录形态（`.`）算。
///
/// **不钳制越出项目根的路径**：`../../../etc/x.yml` 按词法归一后原样交宿主解析器；包含性检查归
/// 宿主解析器（这里不是安全边界）。
pub fn resolve_relative(base: &Path, name: &str) -> PathBuf {
    normalize_path(&base_dir(base).join(name))
}

/// 按 L10 的优先级解析一个 entry 的 `name`（设计 §8.8）：
///
/// 1. `cordis:` 前缀 → [`Builtins`]（命中回 [`ResolvedModule::Builtin`]；不在表里 →
///    [`ResolveError::ModuleNotFound`]）；
/// 2. 相对路径（`./`、`../`）→ 按 `base` 解析成绝对路径，交给宿主解析器；
/// 3. 其它 name → 宿主解析器按 name 解析。
///
/// 只有「这个 name 本身找不到」（[`ResolveError::ModuleNotFound`]）才是找不到，其它错误原样走
/// [`ResolveError::Other`]。相对路径找不到时 `ModuleNotFound.name` 用**原 specifier**（entry 报在
/// `name` 位置，§8.8 第 4 条）。相对路径只做词法归一、不钳制越出项目根；包含性检查归宿主解析器。
///
/// `base` 是配置文件路径（base_url 的文件系统形态），`resolve_name` 会调
/// [`PluginResolver::scope_of`] 得 scope；内置名命中时不查解析器。
///
/// # Errors
///
/// 见上：内置名缺失 / 解析器回 `ModuleNotFound` → `ModuleNotFound`；其它 → `Other`。
pub fn resolve_name(
    name: &str,
    base: &Path,
    builtins: &Builtins,
    resolver: &dyn PluginResolver,
) -> Result<ResolvedModule, ResolveError> {
    if name.starts_with("cordis:") {
        return builtins
            .get(name)
            .map(ResolvedModule::Builtin)
            .ok_or_else(|| ResolveError::ModuleNotFound {
                name: name.to_owned(),
            });
    }
    let scope = resolver.scope_of(base);
    if is_relative_specifier(name) {
        let absolute = resolve_relative(base, name);
        let Some(specifier) = absolute.to_str() else {
            return Err(ResolveError::Other(format!(
                "relative path is not valid UTF-8: {}",
                absolute.display()
            )));
        };
        return resolver
            .resolve(&scope, specifier)
            .map(ResolvedModule::Plugin)
            .map_err(|error| match error {
                ResolveError::ModuleNotFound { .. } => ResolveError::ModuleNotFound {
                    name: name.to_owned(),
                },
                other => other,
            });
    }
    resolver.resolve(&scope, name).map(ResolvedModule::Plugin)
}

/// base 的目录：base 是配置文件路径，目录取它的父目录（设计 §6.6）。
///
/// 没有目录成分的相对 base（如 `cordis.yml`）按当前目录形态 `.` 算，而不是把文件自身当目录；
/// 绝对路径到根（`/cordis.yml`）时父目录就是 `/`。
fn base_dir(base: &Path) -> PathBuf {
    let normalized = normalize_path(base);
    match normalized.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        Some(_) => PathBuf::from("."),
        None => normalized,
    }
}

/// 词法归一：去 `.`、折叠 `..`（不查文件系统、不取当前目录）。
fn normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() && !out.is_absolute() {
                    out.push("..");
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}
