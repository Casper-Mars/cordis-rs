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
//! 为什么「唤醒」要在这里做：内核的 check 只在依赖 epoch 重算时被问（服务表变化 / 依赖方 restart），
//! 谓词本身变成 `true` 不会自动通知（dsh 由 `Entry.init` 在任务清空后 `ctx.reflect.notify(['loader'])`）；
//! M2 没有公开的 notify 面，因此 check 把「因任务未清而被挡住」的依赖方记下来，由 `await_ready` 在任务
//! 清空后对仍停在 `Pending` 的它们各做一次 `restart()`（重算 epoch；只重校验、不重挂已 Active 的 fiber）。

use std::cell::RefCell;
use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::rc::Rc;

use cordis_core::{
    CheckContext, Context, CordisError, ErrorCode, Fiber, FiberState, Inject, InterceptValue,
    LocalBoxFuture, Plugin, ServiceKey,
};
use serde_json::Value;

use crate::entry::base_url_of;
use crate::fs::FileStore;
use crate::observer::{EntryId, EntrySnapshot};
use crate::resolve::{Builtins, PluginResolver};
use crate::tree::{EntryTree, TreeDeps};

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
    /// 文件访问接缝（API-21；Include 卡接线用）。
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
            Ok(())
        })
    }
}

/// `loader` 服务的可用性谓词（L11 的 await 拦截；对齐 dsh 的 `[Service.check]`）。
///
/// 依赖方没声明 `await: true` → 就绪（`true`）。声明了：`tasks()` 非空 → 不入就绪，并把这条
/// 依赖方记进 `waiters`（等 [`Loader::await_ready`] 任务清空后唤醒它重校验）；空 → 就绪。
fn loader_check(
    loader: &Loader,
    check: CheckContext<'_>,
    waiters: &Rc<RefCell<Vec<Fiber>>>,
) -> bool {
    let intercept = LoaderIntercept::from_intercept(check.intercept());
    if !intercept.r#await {
        return true;
    }
    if loader.tasks().is_empty() {
        return true;
    }
    record_waiter(waiters, check.ctx());
    false
}

/// 记下一个被任务挡住的依赖方（按 fiber uid 去重；顺手清掉已经 dispose 的）。
fn record_waiter(waiters: &Rc<RefCell<Vec<Fiber>>>, ctx: &Context) {
    let fiber = ctx.fiber();
    let uid = fiber.uid();
    let mut list = waiters.borrow_mut();
    list.retain(|item| item.uid().is_some());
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

    /// 宿主注入的文件访问接缝（API-21；Include 卡 / 宿主读配置走它）。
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
