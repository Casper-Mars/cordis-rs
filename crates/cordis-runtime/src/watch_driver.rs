//! 真文件系统监听驱动 [StdWatchDriver]（API-32）：`cordis_plugin_hmr::WatchDriver` 的默认实现。
//!
//! ## 是什么、不是什么
//!
//! - **默认实现靠注入交出去**：hmr 不碰文件系统（不变式 6），`WatchDriver` 这个 trait 在
//!   `cordis-plugin-hmr`，本 crate 只提供「真文件系统事件」那一份实现（D-M3-06）；宿主按
//!   `Rc::new(StdWatchDriver::new())` 造一个、交给 `HmrPlugin::new(watch, artifacts)`（§9.2 第 3 步）。
//! - **`notify` 只出现在本 crate 的依赖树里**（`scripts/check-deps.sh` 有反向断言）；关掉 feature
//!   `std-watch` 本模块整块不编，宿主自备 `WatchDriver` 即可（方案 §1.3.3 的退路）。
//! - **不做轮询兜底**：事件来自平台后端（Linux 上是 inotify），不是定时扫目录。
//!
//! ## 硬约束：sink 只能在内核线程上被调用
//!
//! `WatchEvent` 由 notify 自己的后台线程产出（跨线程），而 `sink` 是 `Rc<dyn Fn(WatchEvent)>`（`!Send`）。
//! 这里用一条 `tokio::sync::mpsc` 无界通道把事件**搬回内核线程**：notify 的回调只做「分类 + 过忽略
//! 规则 + `send`」，内核线程上的一条本地任务（`LocalSet::spawn_local`）收到之后再调 `sink`。
//! 因此：
//!
//! - `sink` 一定在内核线程上被调用（用例里断言线程 id 与建 Runtime 的线程一致）；
//! - 投递顺序与 notify 的回调顺序一致（单通道 FIFO），不做去重与收敛（那是 hmr 的 debounce）；
//! - `watch()` 必须在**执行器正在驱动**的时候调用（hmr 的 `apply` 就是）；查不到执行器时回
//!   [WatchError]（HmrPlugin 把它包成 `hmr.watch` 上抛，H1-B3 那条「就绪前按错误」），不 panic。
//!
//! ## 忽略规则与 `ignore_initial`（U-M3-02 / AC-11）
//!
//! - **忽略规则只调一份实现**：[WatchRequest::ignored] 的匹配交给 `cordis_plugin_hmr::matches_ignore_rules`
//!   （与 `ManualWatchDriver` 同一个函数）。本模块不写第二份匹配正文。
//! - **`ignore_initial = true`**：挂监听前的既有文件不当成变更 —— notify / inotify 本来就不重放既有
//!   文件，所以这个标志在这里是**天然成立**的（不是靠过滤补出来的）。
//! - **`ignore_initial = false`**：反过来把根下**当时已经存在的文件**各补投一次 `Added`（与
//!   `ManualWatchDriver::seed_existing` 同口径），让这个标志在真驱动上也有可观察的差异。
//!   hmr 交过来的请求恒为 `true`（AC-11）。
//!
//! ## 为什么通道是**无界**的（m4 的取舍）
//!
//! 发端是 notify 的后台线程、收端是内核线程上的一条本地任务，中间一条 `tokio::sync::mpsc` 无界通道。
//! 无界是有意的：
//!
//! - **丢事件比堆内存更坏**：有界 + 满了丢（无论丢新还是丢旧）会让一次真实改动的通知凭空消失，hmr 因此
//!   少一次重载，而且宿主看不出来 —— `WatchDriver` 的失败面只有 `watch()` 的返回值，事件通道
//!   里丢了东西没有任何报错通道；
//! - **峰值是有限的**：收端是一条**廉价同步回调**（hmr 的 sink 只把路径塞进当前收敛窗口、再 `trigger()`
//!   一次 `timer.debounce`，不 await、不干重活），执行器一被驱动就把队里的事件全消费掉；发端一条平台
//!   事件最多投 `paths.len()` 条。所以峰值 = 「内核线程被一条长任务占住那段时间里、真实发生的文件
//!   事件条数」，不是无限增长；
//! - **收敛归 hmr**：同一路径在窗口内的多次事件由 hmr 的 debounce 合并（D-M3-10 / §8.3 第 3 步），驱动不
//!   做去重（做了反而会和 hmr 的口径漂移）。
//!
//! ## 事件映射
//!
//! `Create` 类 → `Added`、`Modify` 类 → `Changed`、`Remove` 类 → `Removed`；`Access`（读 / 打开 / 关闭）
//! 与 `Any` / 其它一律不投（读一个文件不该触发重载）。一次 notify 事件带多个路径时逐个投。
//! 后端报错（通知回调里的 `Err`）只丢掉那一条：`WatchDriver` 的失败面只有 `watch()` 的返回值。

use std::cell::{Cell, RefCell};
use std::fmt;
use std::path::PathBuf;
use std::rc::Rc;

use cordis_plugin_hmr::{
    matches_ignore_rules, WatchDriver, WatchError, WatchEvent, WatchEventKind, WatchHandle,
    WatchRequest,
};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::runtime::driving_local;

/// 内核执行器不在时 `watch()` 的错误文本（HmrPlugin 把它包成 `hmr.watch`）。
const NO_EXECUTOR: &str = "the std watch driver needs the kernel executor: call watch() while the cordis-runtime Runtime is being driven by block_on (HmrPlugin::apply does)";

/// 真文件系统监听驱动（API-32）：`notify` 后端 + 一条 `tokio::sync::mpsc` 通道把事件搬回内核线程。
///
/// 本身不带状态（每次 [WatchDriver::watch] 各起一份监听与句柄），所以可以 `Rc<StdWatchDriver>` 多处共用、
/// 也可以同时起多条监听。
///
/// ## 例子
///
/// ```no_run
/// use std::rc::Rc;
///
/// use cordis_plugin_hmr::{HmrPlugin, StaticArtifactIndex};
/// use cordis_runtime::StdWatchDriver;
///
/// // 宿主注入默认驱动（§9.2 第 3 步）；真正起监听由 hmr 的 apply 调 WatchDriver::watch 完成
/// let watch = Rc::new(StdWatchDriver::new());
/// let artifacts = Rc::new(StaticArtifactIndex::new());
/// let _plugin = HmrPlugin::new(watch, artifacts);
/// ```
#[derive(Clone, Copy, Debug, Default)]
pub struct StdWatchDriver;

impl StdWatchDriver {
    /// 造一个真文件系统监听驱动（无状态；每次 `watch` 自起一份监听）。
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

/// 内核线程上投递的那条通道里的消息：一个事件，或「关掉了」这条哨兵。
enum Message {
    /// 过了忽略规则的一个变更事件。
    Event(WatchEvent),
    /// 句柄关掉了：投递任务立刻收尾退出。
    Closed,
}

/// 一次监听的句柄：`close` 置位、丢掉 notify 后端、再给投递任务发一条 `Closed` 让它立刻收尾。
struct StdWatchHandle {
    closed: Rc<Cell<bool>>,
    /// notify 的后端 watcher：`close` 时取出来丢掉（停后台线程、卸监听，连带丢掉回调里的发送端）。
    watcher: RefCell<Option<RecommendedWatcher>>,
    /// 往内核线程那条通道发哨兵用（`close` 之后投递任务收到它就退出）。
    inbox: UnboundedSender<Message>,
}

impl fmt::Debug for StdWatchHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StdWatchHandle")
            .field("closed", &self.closed.get())
            .field("watching", &self.watcher.borrow().is_some())
            .finish()
    }
}

impl WatchHandle for StdWatchHandle {
    fn close(self: Rc<Self>) {
        // 幂等：已经关过就直接返回。
        if self.closed.replace(true) {
            return;
        }
        // 先丢后端（不再有新的回调），再发哨兵：还排在通道里的事件不会交给 sink（投递任务先看 closed）。
        self.watcher.borrow_mut().take();
        let _ = self.inbox.send(Message::Closed);
    }

    fn closed(&self) -> bool {
        self.closed.get()
    }
}

impl WatchDriver for StdWatchDriver {
    fn watch(
        &self,
        request: WatchRequest,
        sink: Rc<dyn Fn(WatchEvent)>,
    ) -> Result<Rc<dyn WatchHandle>, WatchError> {
        if request.roots.is_empty() {
            return Err(WatchError::new("the watch request has no roots"));
        }
        // sink 是 !Send，只能在内核线程上被调用；投递任务要投到**本 Runtime 的** LocalSet 上。
        // 查不到执行器就按「就绪前失败」回错（hmr 包成 hmr.watch），不 panic。
        let local = driving_local().ok_or_else(|| WatchError::new(NO_EXECUTOR))?;

        let (inbox, outbox) = tokio::sync::mpsc::unbounded_channel::<Message>();
        // notify 的后台线程 → 内核线程：回调里只做「分类 + 忽略规则 + 投递」，绝不碰 sink。
        let notify_inbox = inbox.clone();
        let notify_ignored = request.ignored.clone();
        let mut watcher =
            notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
                let Ok(event) = result else {
                    // 后端报错只丢这一条：WatchDriver 的失败面只有 watch() 的返回值。
                    return;
                };
                let Some(kind) = classify(event.kind) else {
                    return;
                };
                for path in event.paths {
                    if matches_ignore_rules(&path, &notify_ignored) {
                        continue;
                    }
                    // 接收端跟着内核线程走：它没了（Runtime 关了）就停止投递。
                    if notify_inbox
                        .send(Message::Event(WatchEvent::new(kind, path)))
                        .is_err()
                    {
                        return;
                    }
                }
            })
            .map_err(|error| WatchError::new(format!("notify backend is unavailable: {error}")))?;

        for root in &request.roots {
            // 目录按递归看（含子目录里的变更）；文件根 notify 忽略这个模式，只盯它自己。
            let mode = if root.is_dir() {
                RecursiveMode::Recursive
            } else {
                RecursiveMode::NonRecursive
            };
            watcher.watch(root, mode).map_err(|error| {
                WatchError::new(format!("failed to watch {}: {error}", root.display()))
            })?;
        }

        // ignore_initial = false 时把根下已经存在的文件各补投一次 Added（true 就不投：notify 本来
        // 也不重放既有文件）。两种情形走同一条通道，顺序与后面的事件一致。
        if !request.ignore_initial {
            for path in existing_files(&request.roots) {
                if matches_ignore_rules(&path, &request.ignored) {
                    continue;
                }
                let _ = inbox.send(Message::Event(WatchEvent::added(path)));
            }
        }

        let closed = Rc::new(Cell::new(false));
        // 内核线程上的那一条本地任务：收到事件就交给 sink（sink 只在这里被调用）。
        let pump_closed = closed.clone();
        drop(local.spawn_local(pump(outbox, sink, pump_closed)));
        Ok(Rc::new(StdWatchHandle {
            closed,
            watcher: RefCell::new(Some(watcher)),
            inbox,
        }))
    }
}

/// 内核线程上的投递任务：把通道里的事件交给 sink，收到 `Closed` 或已关就收尾退出。
async fn pump(
    mut outbox: UnboundedReceiver<Message>,
    sink: Rc<dyn Fn(WatchEvent)>,
    closed: Rc<Cell<bool>>,
) {
    while let Some(message) = outbox.recv().await {
        match message {
            Message::Closed => break,
            Message::Event(event) => {
                // 关掉之后（含「已经排在通道里但还没投」的那些）一律不再交给 sink。
                if closed.get() {
                    break;
                }
                sink(event);
            }
        }
    }
}

/// notify 的事件种类 → 驱动的三种事件；`Access`（读 / 打开 / 关闭）与 `Any` / 其它不投。
fn classify(kind: EventKind) -> Option<WatchEventKind> {
    match kind {
        EventKind::Create(_) => Some(WatchEventKind::Added),
        EventKind::Modify(_) => Some(WatchEventKind::Changed),
        EventKind::Remove(_) => Some(WatchEventKind::Removed),
        _ => None,
    }
}

/// 根下**当时已经存在**的文件（`ignore_initial = false` 时补投 Added 用）。
///
/// 根是文件就只收它自己；根是目录就递归收文件（目录不进清单：`WatchEvent` 只有文件增 / 改 / 删三种
/// 语义，hmr 也只按文件分类）。读不动的目录静默跳过 —— 这是「挂监听时的一次性对账」，不是错误面。
fn existing_files(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for root in roots {
        if root.is_file() {
            files.push(root.clone());
            continue;
        }
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                match entry.file_type() {
                    Ok(kind) if kind.is_dir() => stack.push(path),
                    Ok(_) => files.push(path),
                    Err(_) => {}
                }
            }
        }
    }
    files.sort();
    files
}
