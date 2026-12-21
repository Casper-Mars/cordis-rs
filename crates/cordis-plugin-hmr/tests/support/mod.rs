//! hmr 用例的测试骨架：最小单线程执行器（实现 `LocalSpawner`）、计数 / 失败 / 只成功一次的插件工厂，
//! 以及把「timer + loader + hmr + 手控时钟 + 手控监听 + 静态归属表 + 事件监听」装起来的一组辅助。
//!
//! 为什么要有自己的执行器：hmr 的批次经 `ctx.effect_async` 起异步任务（要 await `Include::refresh()`
//! 与 `tree.reload_entry()`），没有执行器的裸 `Context::root()` 上这批任务停在 effect 节点上不推进。
//! 这里与 `crates/cordis-core/tests/support` 同一个写法：收内核提交的任务、把队列 poll 到停滞。
#![allow(dead_code)]

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll, Wake, Waker};

use cordis_core::{
    Context, CordisError, ErrorCode, Fiber, Hook, LocalBoxFuture, LocalSpawner, LogLevel, Plugin,
};
use cordis_loader::entry::EntryOptions;
use cordis_loader::fs::MemoryFileStore;
use cordis_loader::loader::{Loader, LoaderPlugin, LOADER_KEY};
use cordis_loader::resolve::{plugin_factory, PluginFactory, StaticResolver};
use cordis_loader::tree::EntryTree;
use cordis_plugin_hmr::{
    change_event, reload_event, ArtifactIndex, HmrConfig, HmrPlugin, ManualWatchDriver,
    ReloadRecord, StaticArtifactIndex, WatchDriver,
};
use cordis_plugin_timer::{ManualClock, TimerDriver, TimerPlugin};
use serde_json::Value;

/// 默认的 `base_url`（树的根 = 根配置文件路径；`root = ["."]` 相对它解析成 `/proj`）。
pub const BASE_URL: &str = "/proj/cordis.yml";

// ---- 最小执行器 ----

struct FlagWake {
    woken: Arc<AtomicBool>,
}

impl Wake for FlagWake {
    fn wake(self: Arc<Self>) {
        self.woken.store(true, Ordering::SeqCst);
    }
}

fn flag_waker() -> (Waker, Arc<AtomicBool>) {
    let woken = Arc::new(AtomicBool::new(false));
    let waker = Waker::from(Arc::new(FlagWake {
        woken: woken.clone(),
    }));
    (waker, woken)
}

struct QueueSpawner {
    queue: Rc<RefCell<Vec<LocalBoxFuture<'static, ()>>>>,
}

impl LocalSpawner for QueueSpawner {
    fn spawn_local(&self, task: LocalBoxFuture<'static, ()>) -> Result<(), CordisError> {
        self.queue.borrow_mut().push(task);
        Ok(())
    }
}

/// 最小单线程执行器（与 core / loader 的测试驱动同一写法）。
#[derive(Clone)]
pub struct TestDriver {
    queue: Rc<RefCell<Vec<LocalBoxFuture<'static, ()>>>>,
    spawner: Rc<dyn LocalSpawner>,
}

impl TestDriver {
    /// 造一个驱动。
    pub fn new() -> Self {
        let queue: Rc<RefCell<Vec<LocalBoxFuture<'static, ()>>>> =
            Rc::new(RefCell::new(Vec::new()));
        let spawner: Rc<dyn LocalSpawner> = Rc::new(QueueSpawner {
            queue: queue.clone(),
        });
        Self { queue, spawner }
    }

    /// 用这个驱动的根上下文（执行器注入点）。
    pub fn context(&self) -> Context {
        Context::root_with_spawner(self.spawner.clone())
    }

    /// 把队列 poll 到停滞（一轮里没有任务完成、没有新任务入队、也没被 wake 就停）。
    pub fn run_until_stalled(&self) {
        let (waker, woken) = flag_waker();
        for _ in 0..100_000 {
            let batch = std::mem::take(&mut *self.queue.borrow_mut());
            if batch.is_empty() {
                return;
            }
            woken.store(false, Ordering::SeqCst);
            let mut cx = TaskContext::from_waker(&waker);
            let mut pending: Vec<LocalBoxFuture<'static, ()>> = Vec::new();
            let mut progressed = false;
            for mut task in batch {
                match task.as_mut().poll(&mut cx) {
                    Poll::Ready(()) => progressed = true,
                    Poll::Pending => pending.push(task),
                }
            }
            let woken_any = woken.load(Ordering::SeqCst);
            let newly_spawned = !self.queue.borrow().is_empty();
            let fresh = std::mem::take(&mut *self.queue.borrow_mut());
            pending.extend(fresh);
            *self.queue.borrow_mut() = pending;
            if !progressed && !newly_spawned && !woken_any {
                return;
            }
        }
        panic!("run_until_stalled: 队列在 100000 轮里没有停滞");
    }

    /// 驱动队列 + 把一个未来 poll 到完成。
    pub fn block_on<F: Future>(&self, future: F) -> F::Output {
        let (waker, _) = flag_waker();
        let mut cx = TaskContext::from_waker(&waker);
        let mut future = Box::pin(future);
        for _ in 0..100_000 {
            if let Poll::Ready(value) = future.as_mut().poll(&mut cx) {
                return value;
            }
            self.run_until_stalled();
        }
        panic!("block_on: 未来在 100000 轮内没有完成");
    }

    /// 等一条 fiber 收敛（顺便把队列驱动起来）。
    pub fn settle(&self, fiber: &Fiber) -> Result<(), CordisError> {
        self.block_on(fiber.await_settled())
    }
}

impl Default for TestDriver {
    fn default() -> Self {
        Self::new()
    }
}

// ---- 测试插件与工厂 ----

/// 每跑一次 apply 记一次装载次数（「装载次数」就是它）；可选记下每次拿到的配置。
pub struct CountedPlugin {
    name: &'static str,
    applies: Rc<Cell<usize>>,
    seen: Option<Rc<RefCell<Vec<Value>>>>,
}

impl Plugin for CountedPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        self.name
    }

    fn apply(
        self: Rc<Self>,
        _ctx: Context,
        config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        self.applies.set(self.applies.get() + 1);
        if let Some(seen) = &self.seen {
            seen.borrow_mut().push(config);
        }
        Box::pin(async { Ok(()) })
    }
}

/// 计数插件工厂（apply 恒成功）。
pub fn counted_factory(name: &'static str, applies: Rc<Cell<usize>>) -> Rc<dyn PluginFactory> {
    plugin_factory(move || CountedPlugin {
        name,
        applies: applies.clone(),
        seen: None,
    })
}

/// 计数 + 记配置的插件工厂（回滚后断言「同一份 config」用）。
pub fn counted_seen_factory(
    name: &'static str,
    applies: Rc<Cell<usize>>,
    seen: Rc<RefCell<Vec<Value>>>,
) -> Rc<dyn PluginFactory> {
    plugin_factory(move || CountedPlugin {
        name,
        applies: applies.clone(),
        seen: Some(seen.clone()),
    })
}

/// apply 一定失败的插件（激活失败）。
pub struct FailingPlugin {
    name: &'static str,
    applies: Rc<Cell<usize>>,
    reason: &'static str,
}

impl Plugin for FailingPlugin {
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
        let reason = self.reason;
        Box::pin(async move {
            Err(CordisError::new(
                ErrorCode::PluginInvalid,
                format!("{} failed to activate: {reason}", self.name),
            ))
        })
    }
}

/// 恒失败的插件工厂（`reason` 进错误消息，方便区分第一次失败与二次失败）。
pub fn failing_factory(
    name: &'static str,
    applies: Rc<Cell<usize>>,
    reason: &'static str,
) -> Rc<dyn PluginFactory> {
    plugin_factory(move || FailingPlugin {
        name,
        applies: applies.clone(),
        reason,
    })
}

/// 第一次 apply 成功、之后都失败的插件（造「装回旧插件也失败」那条路）。
pub struct FlakyPlugin {
    name: &'static str,
    applies: Rc<Cell<usize>>,
    reason: &'static str,
}

impl Plugin for FlakyPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        self.name
    }

    fn apply(
        self: Rc<Self>,
        _ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        let attempt = self.applies.get() + 1;
        self.applies.set(attempt);
        let reason = self.reason;
        Box::pin(async move {
            if attempt == 1 {
                Ok(())
            } else {
                Err(CordisError::new(
                    ErrorCode::PluginInvalid,
                    format!("{} failed to activate: {reason}", self.name),
                ))
            }
        })
    }
}

/// 只成功一次的插件工厂（第一次 apply 成功，之后再装都失败）。
pub fn flaky_factory(
    name: &'static str,
    applies: Rc<Cell<usize>>,
    reason: &'static str,
) -> Rc<dyn PluginFactory> {
    plugin_factory(move || FlakyPlugin {
        name,
        applies: applies.clone(),
        reason,
    })
}

// ---- 事件监听 ----

/// 把 `hmr/change` 与 `hmr/reload` 都收进来（外加一个「谁先谁后」的顺序表）。
pub struct Fire {
    /// 每次 `hmr/change` 的路径（按到达顺序）。
    pub changes: Rc<RefCell<Vec<std::path::PathBuf>>>,
    /// 每次 `hmr/reload` 的载荷（一个批次一条）。
    pub reloads: Rc<RefCell<Vec<Vec<ReloadRecord>>>>,
    /// 顺序表：`change:<path>` / `reload:<条数>`。
    pub order: Rc<RefCell<Vec<String>>>,
}

impl Fire {
    /// 在 `root` 上挂两个监听（要在 hmr 之前挂好，免得漏掉第一批）。
    pub fn listen(root: &Context) -> Self {
        let changes: Rc<RefCell<Vec<std::path::PathBuf>>> = Rc::new(RefCell::new(Vec::new()));
        let reloads: Rc<RefCell<Vec<Vec<ReloadRecord>>>> = Rc::new(RefCell::new(Vec::new()));
        let order: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let change_sink = changes.clone();
        let change_order = order.clone();
        root.on(
            change_event(),
            Hook::plain(move |path: &std::path::PathBuf| {
                change_sink.borrow_mut().push(path.clone());
                change_order
                    .borrow_mut()
                    .push(format!("change:{}", path.display()));
                Ok(())
            }),
        )
        .expect("hmr/change listener");
        let reload_sink = reloads.clone();
        let reload_order = order.clone();
        root.on(
            reload_event(),
            Hook::plain(move |records: &Vec<ReloadRecord>| {
                reload_sink.borrow_mut().push(records.clone());
                reload_order
                    .borrow_mut()
                    .push(format!("reload:{}", records.len()));
                Ok(())
            }),
        )
        .expect("hmr/reload listener");
        Self {
            changes,
            reloads,
            order,
        }
    }

    /// 到目前为止收到的全部重载记录（按到达顺序打平）。
    pub fn records(&self) -> Vec<ReloadRecord> {
        self.reloads
            .borrow()
            .iter()
            .flat_map(|batch| batch.iter().cloned())
            .collect()
    }

    /// 最近一次 `hmr/reload` 的载荷（还没收到是空表）。
    pub fn last_batch(&self) -> Vec<ReloadRecord> {
        self.reloads.borrow().last().cloned().unwrap_or_default()
    }
}

// ---- 装配现场 ----

/// 一套装配现场：执行器 + 根上下文 + 手控时钟 / 监听 / 归属表 + 解析器 + 两个事件监听。
pub struct Base {
    pub driver: TestDriver,
    pub root: Context,
    pub clock: Rc<ManualClock>,
    pub watch: Rc<ManualWatchDriver>,
    pub index: Rc<StaticArtifactIndex>,
    pub resolver: Rc<StaticResolver>,
    pub events: Fire,
}

impl Base {
    /// 起一个现场（还没装任何插件；事件监听已挂好）。
    pub fn new() -> Self {
        let driver = TestDriver::new();
        let root = driver.context();
        let events = Fire::listen(&root);
        Self {
            driver,
            root,
            clock: Rc::new(ManualClock::new()),
            watch: Rc::new(ManualWatchDriver::new()),
            index: Rc::new(StaticArtifactIndex::new()),
            resolver: Rc::new(StaticResolver::new(|_dir: &Path| false)),
            events,
        }
    }

    /// 装 timer 插件（手控时钟）。
    pub fn install_timer(&self) -> Fiber {
        let driver: Rc<dyn TimerDriver> = self.clock.clone();
        let fiber = self
            .root
            .plugin(TimerPlugin::new(driver), Value::Null)
            .expect("装 timer 插件");
        self.driver.settle(&fiber).expect("timer 插件激活");
        fiber
    }

    /// 装 loader 插件（内存 FileStore + 静态解析表），返回 (fiber, loader 服务, 树)。
    pub fn install_loader(&self, store: Rc<MemoryFileStore>) -> (Fiber, Rc<Loader>, EntryTree) {
        let fiber = self
            .root
            .plugin(
                LoaderPlugin::new(store, self.resolver.clone()),
                serde_json::json!({ "base_url": BASE_URL }),
            )
            .expect("装 loader 插件");
        self.driver.settle(&fiber).expect("loader 插件激活");
        let loader = self.root.get(&LOADER_KEY).expect("loader 服务");
        let tree = loader.entry_tree().clone();
        (fiber, loader, tree)
    }

    /// 装一个内存 store（空）。
    pub fn store() -> Rc<MemoryFileStore> {
        Rc::new(MemoryFileStore::new())
    }

    /// 只装 hmr 插件（不等激活：H1-B1 要看它停在 Pending）。
    pub fn spawn_hmr(&self, config: HmrConfig) -> Fiber {
        let watch: Rc<dyn WatchDriver> = self.watch.clone();
        let index: Rc<dyn ArtifactIndex> = self.index.clone();
        self.root
            .plugin(HmrPlugin::new(watch, index), config)
            .expect("装 hmr 插件")
    }

    /// 装 hmr 插件并等它激活。
    pub fn install_hmr(&self, config: HmrConfig) -> Fiber {
        let fiber = self.spawn_hmr(config);
        self.driver.settle(&fiber).expect("hmr 插件激活");
        fiber
    }

    /// 在树上建一条 entry（选项给 JSON）。
    pub fn create(&self, tree: &EntryTree, value: Value) -> String {
        let options = EntryOptions::from_json(&value);
        self.driver
            .block_on(tree.create(options, None, None))
            .expect("create entry")
    }

    /// 等一条 entry 的 fiber 收敛。
    pub fn settle_entry(&self, tree: &EntryTree, id: &str) {
        let entry = tree.resolve(id).expect("entry");
        if let Some(fiber) = entry.fiber() {
            self.driver.settle(&fiber).expect("entry fiber 收敛");
        }
    }

    /// 把时钟推进 `ms` 毫秒并把队列跑到停滞（频率收敛结束 + 批次完成）。
    pub fn tick(&self, ms: u64) {
        self.clock.advance(ms);
        self.driver.run_until_stalled();
    }

    /// `hmr` 门面的 warn 日志文本（按发生顺序）。
    pub fn hmr_warns(&self) -> Vec<String> {
        self.root
            .logger_service()
            .history(1000)
            .into_iter()
            .filter(|message| message.name.as_ref() == "hmr" && message.level == LogLevel::Warn)
            .map(|message| message.content)
            .collect()
    }

    /// `hmr` 门面的 error 日志文本（按发生顺序）。
    pub fn hmr_errors(&self) -> Vec<String> {
        self.root
            .logger_service()
            .history(1000)
            .into_iter()
            .filter(|message| message.name.as_ref() == "hmr" && message.level == LogLevel::Error)
            .map(|message| message.content)
            .collect()
    }
}

impl Default for Base {
    fn default() -> Self {
        Self::new()
    }
}
