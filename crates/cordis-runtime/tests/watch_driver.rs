//! API-32 的真文件系统监听驱动（`StdWatchDriver`）用例：真临时目录 + 真 `notify` 后端。
//!
//! 覆盖：
//!
//! - 改一个文件能收到一次变更事件，且 **sink 在内核线程上被调用**（notify 的后台线程 → `tokio::sync::mpsc` →
//!   内核线程），新建文件收到 `Added`；
//! - 句柄 `close` 之后 `closed()` 为真，且此后不再回调；
//! - `ignore_initial = true`：挂监听前的既有文件不当成变更（配一个 `false` 的对照：补投一次 `Added`）；
//! - `WatchRequest` 的 `roots` / `ignored` 参数面（H1-B2 的真驱动用例，见文件末尾那条）。
//!
//! 手控驱动（`ManualWatchDriver`）的确定性判定仍在 `crates/cordis-plugin-hmr/tests/`（H1–H3 的 21 条）。
//! 这里的临时目录由用例自己建、自己删（`$TMPDIR/cordis-watch-*`），不依赖仓库里的 fixture。

#![cfg(feature = "std-watch")]

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::ThreadId;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use cordis_plugin_hmr::{WatchDriver, WatchEvent, WatchEventKind, WatchRequest};
use cordis_runtime::{yield_now, Runtime, RuntimeConfig, RuntimeHandle, StdWatchDriver};

/// 收到的事件（含各自是在哪个线程上被交付的）。
type Inbox = Rc<RefCell<Vec<(WatchEvent, ThreadId)>>>;

/// 一次监听的现场：Runtime + 驱动 + 收到的事件。
struct Watched {
    runtime: Runtime,
    handle: RuntimeHandle,
    driver: Rc<StdWatchDriver>,
    inbox: Inbox,
}

impl Watched {
    fn build() -> Self {
        // 临时目录 + Runtime：Runtime 建在**这个线程**上，它就是内核线程。
        let runtime = Runtime::builder(RuntimeConfig::default())
            .build()
            .expect("建 Runtime");
        let handle = runtime.handle();
        Self {
            runtime,
            handle,
            driver: Rc::new(StdWatchDriver::new()),
            inbox: Rc::new(RefCell::new(Vec::new())),
        }
    }

    /// 起监听（`watch()` 要求执行器正在驱动，所以包在 `block_on` 里）。
    fn watch(&self, request: WatchRequest) -> Rc<dyn cordis_plugin_hmr::WatchHandle> {
        let inbox = self.inbox.clone();
        let sink = Rc::new(move |event: WatchEvent| {
            inbox
                .borrow_mut()
                .push((event, std::thread::current().id()));
        });
        let driver = self.driver.clone();
        self.handle
            .block_on(async move { driver.watch(request, sink) })
            .expect("驱动逻辑环")
            .expect("起监听")
    }

    /// 内核线程上驱动几轮，直到条件成立或超时（真事件要走 notify 的后台线程，所以要真等一会儿）。
    fn wait_until(&self, budget: Duration, mut done: impl FnMut() -> bool) -> bool {
        let start = Instant::now();
        loop {
            self.handle.block_on(yield_now()).expect("驱动逻辑环");
            if done() {
                return true;
            }
            if start.elapsed() >= budget {
                return false;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// 事件清单（只取事件，不带线程 id）。
    fn events(&self) -> Vec<WatchEvent> {
        self.inbox
            .borrow()
            .iter()
            .map(|(event, _)| event.clone())
            .collect()
    }

    fn has(&self, kind: WatchEventKind, path: &Path) -> bool {
        self.events()
            .iter()
            .any(|event| event.kind == kind && event.path == path)
    }

    fn shutdown(self) {
        self.handle
            .block_on(self.handle.shutdown())
            .expect("驱动关闭");
        drop(self.runtime);
    }
}

/// 用例自己的临时目录：建在 `$TMPDIR` 下，用例结束（或 panic 展开）时自己删掉。
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "cordis-watch-{label}-{nanos}-{}",
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("建临时目录");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// 一个临时目录里改动文件：收到一次变更事件（在内核线程上交付）、新建文件收到 Added；关掉之后
/// `closed()` 为真且不再回调。
#[test]
fn a_change_is_delivered_on_the_kernel_thread_and_close_stops_further_events() {
    let dir = TempDir::new("change");
    let file = dir.join("a.txt");
    std::fs::write(&file, "one").expect("写既有文件");

    let watched = Watched::build();
    let watcher = watched.watch(WatchRequest {
        roots: vec![dir.path().to_path_buf()],
        ignored: Vec::new(),
        ignore_initial: true,
    });
    assert!(!watcher.closed(), "刚起的监听还没关");

    // 改既有文件 → 到点收到一次变更事件（不判时刻，只判收到）。
    std::fs::write(&file, "two").expect("改既有文件");
    assert!(
        watched.wait_until(Duration::from_secs(5), || {
            watched.has(WatchEventKind::Changed, &file)
        }),
        "5 秒内没有收到改动文件的 Changed 事件：{:?}",
        watched.events()
    );
    let delivered = watched.inbox.borrow().clone();
    assert!(
        delivered
            .iter()
            .all(|(event, _)| event.path == file && event.kind == WatchEventKind::Changed),
        "改动只报这个文件、只报 Changed：{:?}",
        watched.events()
    );
    let kernel_thread = std::thread::current().id();
    assert!(
        delivered.iter().all(|(_, thread)| *thread == kernel_thread),
        "sink 必须在内核线程（建 Runtime 的那个线程）上被调用：{delivered:?}"
    );

    // 新建文件 → Added。
    let added = dir.join("b.txt");
    std::fs::write(&added, "new").expect("新建文件");
    assert!(
        watched.wait_until(Duration::from_secs(5), || {
            watched.has(WatchEventKind::Added, &added)
        }),
        "新建文件没有收到 Added 事件：{:?}",
        watched.events()
    );

    // 关掉：closed() 为真，此后不再回调（清空清单、再改一次文件、驱动几轮）。
    let watching = watcher.clone();
    watcher.close();
    assert!(watching.closed(), "close 之后 closed() 为真");
    watched.inbox.borrow_mut().clear();
    std::fs::write(&file, "three").expect("关掉之后再改文件");
    let got_more = watched.wait_until(Duration::from_millis(200), || {
        !watched.inbox.borrow().is_empty()
    });
    assert!(
        !got_more && watched.events().is_empty(),
        "关掉之后不再回调：{:?}",
        watched.events()
    );
    // close 幂等：再关一次不炸、句柄仍然关着。
    watching.clone().close();
    assert!(watching.closed());

    watched.shutdown();
}

/// `ignore_initial`：挂监听前的既有文件不当作变更（true），反过来补投一次 Added（false）。
#[test]
fn pre_existing_files_are_ignored_only_when_ignore_initial_is_set() {
    let dir = TempDir::new("initial");
    let file = dir.join("old.txt");
    std::fs::write(&file, "one").expect("写既有文件");
    let request = |ignore_initial: bool| WatchRequest {
        roots: vec![dir.path().to_path_buf()],
        ignored: Vec::new(),
        ignore_initial,
    };

    // 1. ignore_initial = true：既有文件不投（inotify 本来也不重放既有文件）。
    let watched = Watched::build();
    let watcher = watched.watch(request(true));
    let got_initial = watched.wait_until(Duration::from_millis(150), || {
        !watched.inbox.borrow().is_empty()
    });
    assert!(
        !got_initial && watched.events().is_empty(),
        "ignore_initial = true 时不把既有文件当变更：{:?}",
        watched.events()
    );
    // 监听确实起着（上面那次空不是「什么都没监」）：改它一次就有 Changed。
    std::fs::write(&file, "two").expect("改既有文件");
    assert!(
        watched.wait_until(Duration::from_secs(5), || {
            watched.has(WatchEventKind::Changed, &file)
        }),
        "监听没起来：改动既有文件也没收到事件：{:?}",
        watched.events()
    );
    watcher.close();
    watched.shutdown();

    // 2. 对照组 ignore_initial = false：既有文件各补投一次 Added。
    let watched = Watched::build();
    let watcher = watched.watch(request(false));
    assert!(
        watched.wait_until(Duration::from_secs(5), || {
            watched.has(WatchEventKind::Added, &file)
        }),
        "ignore_initial = false 时既有文件要补投一次 Added：{:?}",
        watched.events()
    );
    watcher.close();
    watched.shutdown();
}

/// H1-B2 的真驱动面：`WatchRequest` 的 `roots` / `ignored` / `ignore_initial` 三个参数在真
/// 驱动上都成立 —— 只监听 roots、忽略规则命中的路径不投、既有文件不投。
///
/// （姓名沿用 `h1_b2_` 前缀，但没和 `cordis-plugin-hmr/tests/h1.rs` 的
/// `h1_b2_events_are_debounced_through_the_timer` 撞名；时序收敛仍由那条手控用例判定。）
#[test]
fn h1_b2_std_watch_driver_honours_roots_ignored_and_ignore_initial() {
    let watched_dir = TempDir::new("roots");
    let other_dir = TempDir::new("other-root");
    std::fs::create_dir_all(watched_dir.join("node_modules")).expect("建被忽略的目录");
    let app = watched_dir.join("app.js");
    let ignored_file = watched_dir.join("node_modules/pkg.js");
    let outside = other_dir.join("app.js");
    std::fs::write(&app, "// app").expect("写根下的既有文件");
    std::fs::write(&ignored_file, "// dep").expect("写被忽略的既有文件");
    std::fs::write(&outside, "// outside").expect("写另一个目录的文件");

    let watched = Watched::build();
    let watcher = watched.watch(WatchRequest {
        roots: vec![watched_dir.path().to_path_buf()],
        ignored: vec!["**/node_modules".to_owned()],
        ignore_initial: true,
    });

    // 1. 忽略规则命中的路径：不投。
    std::fs::write(&ignored_file, "// dep 2").expect("改被忽略的文件");
    // 2. 不在 roots 里的目录：不投（监听压根没注册到那儿）。
    std::fs::write(&outside, "// outside 2").expect("改 roots 之外的文件");
    let got_noise = watched.wait_until(Duration::from_millis(200), || {
        !watched.inbox.borrow().is_empty()
    });
    assert!(
        !got_noise && watched.events().is_empty(),
        "ignored 命中与 roots 之外的改动都不该投：{:?}",
        watched.events()
    );

    // 3. 根下没被忽略的文件：投（证明监听确实起着，上面那次空不是「什么都没监」）。
    std::fs::write(&app, "// app 2").expect("改根下的文件");
    assert!(
        watched.wait_until(Duration::from_secs(5), || {
            watched.has(WatchEventKind::Changed, &app)
        }),
        "roots 里的改动没有收到事件：{:?}",
        watched.events()
    );
    let events = watched.events();
    assert!(
        events.iter().all(|event| event.path == app),
        "只有 roots 里没被忽略的那个文件：{events:?}"
    );

    watcher.close();
    watched.shutdown();
}
