//! Loader 服务与插件（API-15 / API-16；设计 §7.1.2 / §9.2 / §10.3；D-M2-25）。
//!
//! `Loader` 是**插件 + 服务**：宿主装 `LoaderPlugin { store, resolver, builtins }`（配置
//! `{"base_url": "…"}`，解析成 [`LoaderOptions`]），apply 里建树（[`Loader::entry_tree`]）并把自身
//! 注册成 `loader` 服务（[`LOADER_KEY`]，`ServiceKey<Loader>`、名字 `loader`）。
//!
//! - **`base_url` 决定新建树的根**：给了就用它（相对路径原样按当前目录）；没给取父上下文上的
//!   `BASE_URL_KEY` 注解（子树继承父树）；都没有退回当前目录 `.`。
//! - **`builtins` 默认 [`Builtins::preinstalled`]**（`cordis:group` / `cordis:include`）；
//!   [`Loader::builtins`] 读的是树当前的内置名表。
//! - **观察面只读**（D-M2-25）：[`Loader::snapshot`] / [`Loader::entry`] / [`Loader::locate`] /
//!   [`Loader::tasks`] / [`Loader::await_ready`]。写入口仍是 [`Loader::entry_tree`]（`EntryTree`）与 Include。
//!
//! ## await 拦截（L11 / S-LD-08；对齐 dsh `[Service.check]`）
//!
//! 依赖方在 `Inject` 里声明 `{ loader: { await: true } }`（entry 选项的 `inject` 对象值，或
//! `Inject::with_intercept("loader", Rc::new(LoaderIntercept::new(true)))`；解析成 [`LoaderIntercept`]）。
//! `loader` 服务的可用性谓词（`Context::provide_with_intercept_check`）在这些情况下返回 `false`：
//!
//! 1. 依赖方声明了 `await = true`；
//! 2. [`Loader::tasks`] 非空（树里还有在飞的导入 / 生命周期任务）。
//!
//! 于是依赖方停在 `Pending`；[`Loader::await_ready`] 把任务等空后**唤醒**这些依赖方（重新校验一次），
//! 它们收敛到 `Active`。不声明 `await` / `await: false` 的依赖方不等。
//!
//! ## 装 Loader 时注册的两组监听（§8.2 的回写条 / §8.9 的 show_log）
//!
//! - **`internal/commit` → 回写**（`write_back`，L12）：只认 entry 根 fiber；取 fiber 的 `ConfigOps`，
//!   把运行时配置 `simplify` 成可写形状（volatile 引用落成普通值、等于默认的不落盘）写进
//!   `entry.options.config`（连父组 `data` 的对应行），再 `tree.commit(EntryChange{id, group,
//!   options, legacy})`。回写值来自类型化配置的反序列化（`ConfigOps::resolve` → `simplify`），
//!   **不是原始 inputs**；简化结果与现状相同时不重写 / 不 commit。
//! - **`internal/update` → `reload` 日志**（`reload_log`）：只在 entry 根 fiber 上、按 `show_log`
//!   条件（非 group entry 且树 `enable_logs` 为真）打一条 `reload plugin <name>`；这条事件按所属
//!   fiber 过滤派发，所以监听带 `global`。`apply` 日志在 [`crate::entry::Entry`] 的 `init` 里打，
//!   `unload` 日志在树构造时注册的 `internal/plugin` teardown 监听里（[`crate::tree`] 的
//!   `self_dispose`：第 5 条「树在销毁」之后、第 6 / 7 / 8 条之前）。
//!
//! 为什么「唤醒」要在这里做：内核的 check 只在依赖 epoch 重算时被问（服务表变化 / 依赖方 restart），
//! 谓词本身变成 `true` 不会自动通知（dsh 由 `Entry.init` 在任务清空后 `ctx.reflect.notify(['loader'])`）；
//! M2 没有公开的 notify 面，因此 check 把「因任务未清而被挡住」的依赖方记下来，由 `await_ready` 在任务
//! 清空后对仍停在 `Pending` 的它们各做一次 `restart()`（重算 epoch；只重校验、不重挂已 Active 的 fiber）。

use std::cell::RefCell;
use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::rc::Rc;

use cordis_core::internal::{self, CommitEvent, UpdateDecision, UpdateEvent};
use cordis_core::schema::ResolveOptions;
use cordis_core::{
    CheckContext, Context, CordisError, ErrorCode, Fiber, FiberState, Hook, HookOptions, Inject,
    InterceptValue, LocalBoxFuture, Plugin, ServiceKey,
};
use serde_json::Value;

use crate::entry::{base_url_of, direct_entry_of, show_log};
use crate::fs::FileStore;
use crate::include::include_factory;
use crate::observer::{EntryId, EntrySnapshot};
use crate::resolve::{BuiltinKind, Builtins, PluginResolver};
use crate::tree::{EntryChange, EntryTree, TreeDeps};
use crate::value::ConfigValue;

/// `loader` 服务的键（API-2 / API-15：`ServiceKey<Loader>`，名字 `loader`）。
pub const LOADER_KEY: ServiceKey<Loader> = ServiceKey::new("loader");

/// Loader 插件的配置形状（设计 §7.1.2 / §9.3）：`base_url` 决定新建树的根。
///
/// 插件配置值本身是 `serde_json::Value`（与其它 M2 插件一样，配置文件进来自带 JSON 形状）；
/// [`LoaderOptions::validate`] 把它解析成这个类型（认 `{"base_url": "…"}` 与空对象 / `null`）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoaderOptions {
    /// 树根 / 相对路径与项目 scope 的锚点（`base_url`）；缺省取父上下文上的 `BASE_URL_KEY` 注解。
    pub base_url: Option<String>,
}

impl LoaderOptions {
    /// 用 `base_url` 造配置。
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: Some(base_url.into()),
        }
    }

    /// 从配置值解析出 `LoaderOptions`（`null` / `{}` → 全缺省；`base_url` 不是字符串即报错）。
    ///
    /// # Errors
    ///
    /// 配置不是对象 / `base_url` 不是字符串时返回 `ValidationError`（消息对齐配置校验的英文口径）。
    pub fn validate(raw: &Value) -> Result<Self, cordis_core::ValidationError> {
        match raw {
            Value::Null => Ok(Self::default()),
            Value::Object(object) => match object.get("base_url") {
                None | Some(Value::Null) => Ok(Self::default()),
                Some(Value::String(text)) => Ok(Self {
                    base_url: Some(text.clone()),
                }),
                Some(_) => Err(cordis_core::ValidationError::new(
                    "base_url must be a string",
                )),
            },
            _ => Err(cordis_core::ValidationError::new(
                "loader config must be an object",
            )),
        }
    }

    /// 配置的可序列化形状（`{"base_url": "…"}`；没有 `base_url` 时是 `{}`）。
    pub fn to_json(&self) -> Value {
        let mut object = serde_json::Map::new();
        if let Some(base_url) = &self.base_url {
            object.insert("base_url".into(), Value::String(base_url.clone()));
        }
        Value::Object(object)
    }
}

/// `loader` 的拦截配置（设计 §7.1.2 / §9.3）：依赖方在 `inject` 里声明 `{ loader: { await: true } }`，
/// 解析成这个类型。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LoaderIntercept {
    /// 依赖方等 loader 的任务清空后再就绪（`tasks()` 非空时保持 `Pending`）。
    pub r#await: bool,
}

impl LoaderIntercept {
    /// 造一份拦截配置。
    pub fn new(r#await: bool) -> Self {
        Self { r#await }
    }

    /// 从依赖方声明的 intercept 配置解析出 `LoaderIntercept`。
    ///
    /// 认两种形态（都来自 `Inject::with_intercept` 的那份值）：
    /// - [`LoaderIntercept`] 本体（程序化声明 `Inject::with_intercept("loader", Rc::new(LoaderIntercept::new(true)))`）；
    /// - `serde_json::Value`（entry 选项 `inject` 对象值 `{ "loader": { "await": true } }` 经树合并进来的
    ///   那份 JSON；`await` 只认布尔，缺省 / 非布尔按 `false`）。
    ///
    /// 没有声明 / 其它形状按默认（`await = false`，即「不等」）。
    pub fn from_intercept(value: Option<&InterceptValue>) -> Self {
        let Some(value) = value else {
            return Self::default();
        };
        if let Some(typed) = value.downcast_ref::<Self>() {
            return *typed;
        }
        if let Some(json) = value.downcast_ref::<Value>() {
            return Self {
                r#await: json.get("await").and_then(Value::as_bool).unwrap_or(false),
            };
        }
        Self::default()
    }
}

/// Loader 的插件壳（设计 §7.1.2「Loader 的构造形状」）：注入物走插件值，不塞进配置
/// （配置必须能从文件来）。
///
/// 配置类型是 `serde_json::Value`（`{"base_url": "…"}`，解析成 [`LoaderOptions`]）；[`LoaderPlugin::new`]
/// 的 `builtins` 默认 [`Builtins::preinstalled`]。
pub struct LoaderPlugin {
    /// 文件访问接缝（API-21；Include 的实现接线用）。
    pub store: Rc<dyn FileStore>,
    /// 模块解析接缝（API-22）。
    pub resolver: Rc<dyn PluginResolver>,
    /// `cordis:` 内置名表；默认 [`Builtins::preinstalled`]。
    pub builtins: Builtins,
}

impl LoaderPlugin {
    /// 用注入物造插件（`builtins` 取 [`Builtins::preinstalled`]）。
    pub fn new(store: Rc<dyn FileStore>, resolver: Rc<dyn PluginResolver>) -> Self {
        Self {
            store,
            resolver,
            builtins: Builtins::preinstalled(),
        }
    }

    /// 换内置名表。
    #[must_use]
    pub fn with_builtins(mut self, builtins: Builtins) -> Self {
        self.builtins = builtins;
        self
    }
}

impl fmt::Debug for LoaderPlugin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LoaderPlugin")
            .field("store", &"<file store>")
            .field("resolver", &"<plugin resolver>")
            .field("builtins", &self.builtins)
            .finish()
    }
}

impl Plugin for LoaderPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        "loader"
    }

    fn inject(&self) -> Inject {
        Inject::none()
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let options = LoaderOptions::validate(&config).map_err(|error| {
                CordisError::new(
                    ErrorCode::ConfigInvalid,
                    format!("invalid loader config: {error}"),
                )
            })?;
            // base_url 决定新建树的根；没给就继承父上下文上的 BASE_URL_KEY 注解，再没有退回当前目录。
            let base = options
                .base_url
                .map(PathBuf::from)
                .or_else(|| base_url_of(&ctx).map(|path| (*path).clone()))
                .unwrap_or_else(|| PathBuf::from("."));
            let deps = TreeDeps {
                resolver: self.resolver.clone(),
                builtins: self.builtins.clone(),
                base,
            };
            let tree = EntryTree::new(ctx.clone(), deps)?;
            // `cordis:include` 的载体随 Loader 登记（它要 `loader` 服务与注入的 FileStore；只建树不装
            // Loader 的调用方没有这两样，内置名仍按「缺载体接线」报）；`register_builtin` 可换。
            let _ = tree.register_builtin(BuiltinKind::Include, include_factory());
            let waiters: Rc<RefCell<Vec<Fiber>>> = Rc::new(RefCell::new(Vec::new()));
            let loader = Rc::new(Loader {
                tree,
                store: self.store.clone(),
                waiters: waiters.clone(),
            });
            let check_waiters = waiters;
            ctx.provide_with_intercept_check(
                LOADER_KEY,
                loader,
                move |loader: &Loader, check: CheckContext<'_>| {
                    loader_check(loader, check, &check_waiters)
                },
            )?;
            register_loader_hooks(&ctx)?;
            Ok(())
        })
    }
}

/// Loader 侧的监听（对齐 dsh 的 `Loader` 构造注册的两组；L12 / §8.2）：都挂在 Loader 插件的
/// 上下文上（随插件 fiber 卸载自动摘）。
///
/// - `internal/commit`：`write_back`（回写：运行时 config 的 simplify 形状 → `entry.options.config`
///   → `tree.commit`）。派发不过滤（`DispatchScope::Unfiltered`），所以普通监听就能收到。
/// - `internal/update`：entry 根 fiber 上按 show_log 条件打一条 `reload` 日志（`reload_log`）。
///   这条事件按所属 fiber 过滤派发（`EventScope::Filtered`），所以监听要带 `global` 选项。
///
/// 两件都**不住在** `Entry` / `EntryTree` 里：只建树不装 Loader 的调用方（程序化装配 / 树的单测）
/// 不触发回写与 reload 日志 —— 与 dsh 里「监听挂在 Loader 上、`EntryTree` 本身不注册」同形。
fn register_loader_hooks(ctx: &Context) -> Result<(), CordisError> {
    ctx.on(
        internal::commit(),
        Hook::plain(|event: &CommitEvent| write_back(&event.fiber(), event.raw())),
    )?;
    ctx.on_with(
        internal::update(),
        Hook::waterfall::<UpdateDecision, _>(|event: &UpdateEvent, next| {
            reload_log(&event.fiber());
            next.call()
        }),
        HookOptions::new().global(),
    )?;
    Ok(())
}

/// `internal/commit` 的回写（L12；§8.2 回写条）：只认 **entry 的根 fiber**（它的父上下文上直接
/// 挂着这条 entry；子插件 fiber 与不被 loader 跟踪的 fiber 跳过）。
///
/// 回写值 = 运行时配置的 **simplify 形状**：先经 `ConfigOps::resolve` 把候选解析回类型化配置，再
/// 经 `ConfigOps::simplify` 导出（volatile 引用落成普通值、等于默认的字段不落盘）。**不是原始
/// inputs**（L12 的边界）。写进 `entry.options.config`（连父组 `data` 的对应行），再
/// `tree.commit(EntryChange{id, group, options, legacy})`。
///
/// 候选解析失败（pending fiber 上直接 `fiber.update` 一份非法配置）：整次更新失败、一个字段都不写
/// （错误码 `config.invalid` 原样上抛，`internal/commit` 的聚合把这次更新挡在落字段之前）。
/// 简化后的 config 与现有的一样时不重写 / 不 commit（幂等：多个 Loader 同时挂着也只落一次）。
pub(crate) fn write_back(fiber: &Fiber, raw: &Value) -> Result<(), CordisError> {
    let Some(parent) = fiber.ctx().parent() else {
        return Ok(());
    };
    let Some(entry) = direct_entry_of(&parent) else {
        return Ok(());
    };
    let Some(ops) = fiber.config_ops() else {
        return Ok(());
    };
    // 候选 → 类型化配置只走配置类型自己的 `validate`（`ConfigOps::resolve`）：不重跑
    // `internal/config` 的 hook（上游 `schema.simplify(config)` 也是直接过 schema；commit 事件
    // 给的就是 update 的原始入参，不是 waterfall 之后的候选）。
    let typed = match ops.resolve(raw, &ResolveOptions::default()) {
        Ok(typed) => typed,
        Err(error) => return Err(CordisError::from(error)),
    };
    let simplified = ops.simplify(&typed);
    let config = ConfigValue::from_json(&simplified);
    let mut options = entry.options();
    if options.config() == Some(&config) {
        return Ok(());
    }
    let legacy = entry.options();
    options.set_key("config", config);
    let id = options.id().unwrap_or_default().to_owned();
    entry.set_options(options.clone());
    entry.parent().replace_options(&id, &options);
    if let Some(tree) = entry.tree() {
        tree.commit(EntryChange {
            id,
            group: entry.parent(),
            from: None,
            options: Some(options),
            legacy: Some(legacy),
        });
    }
    Ok(())
}

/// `internal/update` 的 reload 日志（§8.9 的 show_log）：只有 **entry 根 fiber** 打（entry 的子插件
/// fiber 跳过），并且受 `entry.options.group` 与所属树 `enable_logs` 管（`show_log`）。
fn reload_log(fiber: &Fiber) {
    let Some(parent) = fiber.ctx().parent() else {
        return;
    };
    let Some(entry) = direct_entry_of(&parent) else {
        return;
    };
    show_log(&entry, "reload");
}

/// `loader` 服务的可用性谓词（L11 的 await 拦截；对齐 dsh 的 `[Service.check]`）。
///
/// 依赖方没声明 `await: true` → 就绪（`true`）。声明了：树里还有在飞任务 → 不入就绪，并把这条
/// 依赖方记进 `waiters`（等 [`Loader::await_ready`] 任务清空后唤醒它重校验）；没有 → 就绪。
///
/// 这里只问「有没有任务」（[`Loader::has_tasks`]：命中第一条就返回、**不分配** `TaskHandle`
/// 列表）：本函数在**每次依赖 epoch 重算**里被问，别按 `tasks()` 那样遍历整棵树再分配。
fn loader_check(
    loader: &Loader,
    check: CheckContext<'_>,
    waiters: &Rc<RefCell<Vec<Fiber>>>,
) -> bool {
    let intercept = LoaderIntercept::from_intercept(check.intercept());
    if !intercept.r#await {
        return true;
    }
    if !loader.has_tasks() {
        return true;
    }
    record_waiter(waiters, check.ctx());
    false
}

/// 丢掉已经 dispose 的等待者（`uid` 为空）。
///
/// 等待名单里存的是 `Fiber` 强句柄：被 dispose 的依赖方不该一直由 loader 强持。`tasks()`
/// （`await_ready` 的循环也走它）与 `record_waiter` 都先清一遍，所以不靠「下一次 check」。
fn prune_waiters(waiters: &Rc<RefCell<Vec<Fiber>>>) {
    let mut list = waiters.borrow_mut();
    if list.is_empty() {
        return;
    }
    list.retain(|item| item.uid().is_some());
}

/// 记下一个被任务挡住的依赖方（按 fiber uid 去重；顺手清掉已经 dispose 的）。
fn record_waiter(waiters: &Rc<RefCell<Vec<Fiber>>>, ctx: &Context) {
    let fiber = ctx.fiber();
    let uid = fiber.uid();
    prune_waiters(waiters);
    let mut list = waiters.borrow_mut();
    if list.iter().any(|item| item.uid() == uid) {
        return;
    }
    list.push(fiber);
}

/// `Loader` 服务本体（API-15 / API-16）：一个 entry 树 + 注入物 + await 拦截的等待名单。
///
/// 树的操作走 [`Loader::entry_tree`]（`EntryTree::create` / `update` / `remove` / `resolve` …）；
/// 观察面只读（[`Loader::snapshot`] / [`Loader::entry`] / [`Loader::locate`] / [`Loader::tasks`] /
/// [`Loader::await_ready`]）。
pub struct Loader {
    tree: EntryTree,
    store: Rc<dyn FileStore>,
    waiters: Rc<RefCell<Vec<Fiber>>>,
}

impl fmt::Debug for Loader {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Loader")
            .field("base", &self.tree.base())
            .field("entries", &self.tree.entries().len())
            .field("tasks", &self.tasks().len())
            .finish()
    }
}

impl Loader {
    /// entry 树的宿主入口（API-15：`create` / `update` / `remove` / `resolve` / `entries` …）。
    pub fn entry_tree(&self) -> &EntryTree {
        &self.tree
    }

    /// 宿主注入的文件访问接缝（API-21；Include 的实现 / 宿主读配置走它）。
    pub fn store(&self) -> &Rc<dyn FileStore> {
        &self.store
    }

    /// 树当前的内置名表（API-22：`cordis:group` / `cordis:include` 预置；`register_builtin` 可换载体）。
    pub fn builtins(&self) -> &Builtins {
        self.tree.builtins()
    }

    /// 全部 entry 的只读快照（递归含子树；顺序同 [`EntryTree::entries`]）。
    pub fn snapshot(&self) -> Vec<EntrySnapshot> {
        self.tree
            .entries()
            .iter()
            .map(|entry| EntrySnapshot::of(entry))
            .collect()
    }

    /// 单个 entry 的快照（`id` 的解析口径同 [`EntryTree::resolve`]：可带嵌套子树前缀）；找不到是 `None`。
    pub fn entry(&self, id: &str) -> Option<EntrySnapshot> {
        self.tree
            .resolve(id)
            .ok()
            .map(|entry| EntrySnapshot::of(&entry))
    }

    /// fiber → entry：沿 fiber 的父链找最近的 entry 标记（对齐 dsh 的 `locate`）；找不到是 `None`。
    ///
    /// 父链走的是上下文的父链（entry 的 `ENTRY_KEY` 注解沿父链最近的赢；entry 的子插件 fiber 与
    /// entry 自己的 fiber 都落回同一条 entry）。
    pub fn locate(&self, fiber: &Fiber) -> Option<EntryId> {
        crate::entry::entry_of(&fiber.ctx()).map(|entry| entry.id())
    }

    /// 未完成任务（设计 §10.3：import 与生命周期任务；await 拦截与关停前等待用）。
    ///
    /// M2 的 import / init 是同步的，任务只有一种：entry 的 fiber 生命周期转移在飞
    /// （`Loading` / `Unloading`；没有执行器且没人驱动时 `Loading` 会一直停着，这正是「还没就绪」）。
    /// 已经 dispose 的 fiber 不算任务。
    pub fn tasks(&self) -> Vec<TaskHandle> {
        // 顺手清掉已经 dispose 的等待者：它们的句柄不该一直由 loader 强持。
        prune_waiters(&self.waiters);
        let mut tasks = Vec::new();
        for entry in self.tree.entries() {
            let Some(fiber) = entry.fiber() else {
                continue;
            };
            if fiber.uid().is_none() {
                continue;
            }
            if !matches!(fiber.state(), FiberState::Loading | FiberState::Unloading) {
                continue;
            }
            tasks.push(TaskHandle {
                entry: entry.id(),
                kind: TaskKind::Lifecycle,
                fiber: Some(fiber),
            });
        }
        tasks
    }

    /// 树里有没有在飞的生命周期任务（await 拦截的快路径）。
    ///
    /// 与 [`Loader::tasks`] 同一判据（entry 的 fiber `uid` 在、状态是 `Loading` / `Unloading`），
    /// 但**命中第一条就返回**、不分配 `TaskHandle` 列表：`loader_check` 在每次依赖 epoch 重算里
    /// 都问它，不该按 [`Loader::tasks`] 那样遍历整棵树再分配。
    fn has_tasks(&self) -> bool {
        self.tree.any_entry(|entry| {
            entry.fiber().is_some_and(|fiber| {
                fiber.uid().is_some()
                    && matches!(fiber.state(), FiberState::Loading | FiberState::Unloading)
            })
        })
    }

    /// 等到树里没有未完成任务（[`Loader::tasks`] 空），并**唤醒**因 await 拦截停在 `Pending` 的依赖方。
    ///
    /// 循环：有任务就逐个等它们收敛（驱动 entry 的 fiber 转移）；任务清空后对记下的等待者里仍停在
    /// `Pending` 的做一次 `restart()`（重算依赖 epoch，让 `loader` 的 check 再判一次）；若重启
    /// 又带出新的任务就接着等，直到任务清空。
    pub async fn await_ready(&self) {
        loop {
            let tasks = self.tasks();
            if tasks.is_empty() {
                self.wake_waiters().await;
                if self.tasks().is_empty() {
                    return;
                }
                continue;
            }
            for task in tasks {
                task.wait().await;
            }
        }
    }

    async fn wake_waiters(&self) {
        let waiters = std::mem::take(&mut *self.waiters.borrow_mut());
        for fiber in waiters {
            if fiber.uid().is_some() && fiber.state() == FiberState::Pending {
                let _ = fiber.restart().await;
            }
        }
    }
}

/// 未完成任务的种类（[`Loader::tasks`] 的句柄带上它）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TaskKind {
    /// 导入 / 初始化任务（M2 的 import / init 同步，暂不产生这一支；Include / 异步导入的接缝）。
    Import,
    /// entry 的 fiber 生命周期转移在飞（`Loading` / `Unloading`）。
    Lifecycle,
}

/// 一个未完成任务的句柄（[`Loader::tasks`] 的元素；[`TaskHandle::wait`] 等它收敛）。
#[derive(Clone, Debug)]
pub struct TaskHandle {
    entry: EntryId,
    kind: TaskKind,
    fiber: Option<Fiber>,
}

impl TaskHandle {
    /// 任务所属 entry 的完整 id（`Entry::id()`）。
    pub fn entry(&self) -> &str {
        &self.entry
    }

    /// 任务种类。
    pub fn kind(&self) -> TaskKind {
        self.kind
    }

    /// 等这个任务收敛（驱动对应 fiber 的转移；失败也算收敛——只等，不上抛错误）。
    pub fn wait(&self) -> impl Future<Output = ()> + 'static {
        let fiber = self.fiber.clone();
        async move {
            if let Some(fiber) = fiber {
                let _ = fiber.await_settled().await;
            }
        }
    }
}
