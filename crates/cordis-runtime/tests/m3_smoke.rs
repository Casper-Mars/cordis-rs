//! M3 库内 smoke（方案 §8.6；AC-01 / AC-14 / AC-15）：五个插件按名字起树 → 热重载一次 → 关停全清。
//!
//! 形态：**库内装配用例**（不是 CLI、不是示例 profile）。接线按方案 §9.2 的九步走；下面第 1 条是与
//! 方案文字的口径差异，第 2 条是方案 §9.2 第 6 / 7 步补正后的正式口径（方案 §0 勘误 4）：
//!
//! 1. **第 3 步的两个注入物**用手控驱动 `ManualClock` / `ManualWatchDriver`（外加静态归属表
//!    `StaticArtifactIndex`）—— T7 的真驱动 `TokioTimerDriver` / `StdWatchDriver` 已随 PR #40 合入
//!    （真驱动面的用例在 `tests/timer_driver.rs` / `tests/watch_driver.rs`，`docs/test-baseline.md` §4.9）；
//!    smoke 按任务口径走手控驱动，判的是确定性面；
//! 2. **第 6 / 7 步的三个插件由配置行按规范名装起来，不是宿主再 `ctx.plugin` 一次**（方案 §9.2 第 6 / 7 步
//!    已按这个互斥写法补正，见方案 §0 勘误 4：宿主再 `ctx.plugin(ConsoleExporter…)` /
//!    `ctx.plugin(TimerPlugin…)` / `ctx.plugin(HmrPlugin…)` 一遍是**互斥的备选**，与**第 4 步的注册名 +
//!    AC-01 的五行按名字引用**并用必撞）—— 配置行要能按 `timer` 引用，就必然再装一遍 `TimerPlugin`，
//!    同一个 `timer` 服务重复 provide 会撞 `lifecycle.service_conflict`（hmr 也不能有第二份）。所以宿主把
//!    `LogWriter` / 时间驱动 / 监听驱动 / 归属表放进第 4 步注册的那三个工厂里；**注入面与方案一致**：
//!    输出目的地、时间与文件监听都是宿主给的（不碰 stdout、不碰真时钟、不碰真文件系统）。
//!
//! ## 两条白盒精确值（将来要复核，不是永久承诺）
//!
//! 1. hmr 的 effect 列表**精确相等**（`[timer.debounce, hmr.batch, hmr.watch]`，AC-01 用例里）——它依赖
//!    注册顺序（`HmrPlugin::apply` 里 debounce → worker → watch 的固定次序）；
//! 2. `TimerLedger.pending == 2`（AC-15 用例里：hmr 的 debounce 槽 + ticker 的 5s timeout）——它依赖
//!    「debounce 注册即占一个 slot（`arm = false` 也算 pending）」这条实现口径。
//!
//! 两条都是现有实现下稳定的可观察面，但属于**白盒口径**：接 T7 真驱动（`TokioTimerDriver`）或 hmr /
//! timer 增删 effect 节点 / 调度槽时要复核（复核 = 按行为判据重算数值并同步本用例，不是放宽 AC 判定）。
//!
//! | 用例 | AC | 判据 |
//! | --- | --- | --- |
//! | `ac_01_five_plugin_rows_are_active_without_module_not_found` | AC-01 | 五行按规范名引用 → 五个 entry 都 `Active`、`loader.module_not_found` 零条；装的确实是那五个插件 |
//! | `ac_14_hot_change_reloads_only_the_affected_entry` | AC-14 | 起树成功 → 投一次改动 → 只有被改的那一行装载次数 +1、其它行不动 |
//! | `ac_15_shutdown_clears_timers_and_closes_the_watcher` | AC-15 | 关停（§9.4：移除 hmr entry → `include.flush()` → `shutdown()`）→ 定时任务计数归零、监听关闭、清理记录齐全 |
//!
//! fixture 在 `tests/fixtures/m3-smoke/`：`cordis.yaml`（五行规范名 + 一条 include 行带 patch 层 +
//! `group: true` 子树 + 一行 `disabled: true`）与 `worker.yaml`（三行被测插件），都用 `include_str!`
//! 读进内存 `MemoryFileStore`（loader 的测试不碰 `std::fs`）。
//!
//! 整文件带 `#![cfg(all(feature = "std-fs", feature = "std-watch"))]`：本 smoke 要 `cordis-loader`
//! （optional，默认 feature `std-fs` 打开）与 `cordis-plugin-hmr`（optional，默认 feature `std-watch`
//! 打开）两个都在；关掉任一个时本文件整个不编（`tests/file_store.rs` 的 `#![cfg(feature = "std-fs")]`
//! 与 `tests/watch_driver.rs` 的 `#![cfg(feature = "std-watch")]` 是同口径的单 feature 版）。

#![cfg(all(feature = "std-fs", feature = "std-watch"))]

mod support;

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use cordis_core::{
    Context, CordisError, Disposer, ErrorCode, Fiber, FiberState, Hook, Inject, LocalBoxFuture,
    Plugin,
};
use cordis_loader::entry::{Entry, EntryOptions};
use cordis_loader::fs::MemoryFileStore;
use cordis_loader::include::Include;
use cordis_loader::loader::{Loader, LoaderPlugin, LOADER_KEY};
use cordis_loader::observer::EntryPhase;
use cordis_loader::resolve::{plugin_factory, PluginFactory, StaticResolver};
use cordis_loader::tree::EntryTree;
use cordis_loader::value::ConfigValue;
use cordis_plugin_hmr::{
    change_event, reload_event, ArtifactIndex, ArtifactOwner, HmrPlugin, ManualWatchDriver,
    ReloadRecord, ReloadStatus, StaticArtifactIndex, WatchDriver,
};
use cordis_plugin_logger_console::{ConsoleExporter, LogWriter};
use cordis_plugin_timer::{ManualClock, TimerDriver, TimerPlugin, TIMER_KEY};
use cordis_runtime::{yield_now, Runtime, RuntimeConfig, RuntimeHandle};
use serde_json::{json, Value};

// 驱动辅助（`drive` / `drive_to_rest` / `entry` / `uid`）在 `tests/support/mod.rs`：与 `tests/e2e.rs`
// 里那份本地同名辅助的关系见那个文件的模块文档（e2e 不动，新用例用 support 这一份）。
use support::drive;

const CORDIS_YAML: &str = include_str!("fixtures/m3-smoke/cordis.yaml");
const WORKER_YAML: &str = include_str!("fixtures/m3-smoke/worker.yaml");
/// `base_url`：树的根，也是 `./cordis.yaml` 与 `./worker.yaml` 的解析基准。
const BASE_URL: &str = "/proj/cordis.yaml";
/// `include` 行的 `path` 相对 `base_url` 解析出来的文件（`store` 里的键）。
const WORKER_FILE: &str = "/proj/worker.yaml";
/// 被改的那一行产物（`ArtifactIndex` 只给 row-b 这一行）—— 改一次只让它重载。
const ARTIFACT_PATH: &str = "/proj/artifacts/row-b.js";
/// ticker 在 timer 服务上排的 5s timeout：手控时钟走不到它，关停前它一直是「活着的定时任务」。
const TICKER_DELAY_MS: u64 = 5_000;

/// 记下每一行的 writer（宿主注入的日志输出口：logger-console 不碰 stdout）。
#[derive(Clone, Default)]
struct Buffer {
    lines: Rc<RefCell<Vec<String>>>,
}

impl Buffer {
    fn new() -> Self {
        Self::default()
    }

    fn lines(&self) -> Vec<String> {
        self.lines.borrow().clone()
    }
}

impl LogWriter for Buffer {
    fn write_line(&self, line: &str) {
        self.lines.borrow_mut().push(line.to_owned());
    }
}

/// 被测插件（smoke 自己的夹具）：每次 `apply` 记一次装载次数、记下拿到的配置，并注册一条清理
/// 记录（fiber 释放时写 `cleanup:<name>`）。`schedule_timeout` 为真时在 timer 服务上排一个
/// 5s 的一次性调度（「活着的定时任务」那一笔）。
struct WorkerPlugin {
    name: &'static str,
    applies: Rc<Cell<usize>>,
    seen: Option<Rc<RefCell<Vec<Value>>>>,
    cleanup: Rc<RefCell<Vec<String>>>,
    schedule_timeout: bool,
}

impl Plugin for WorkerPlugin {
    type Config = Value;

    fn name(&self) -> &str {
        self.name
    }

    /// 用 timer 能力的那一行声明 `timer` 依赖（缺服务就停在 Pending，靠 M1 的注入收敛）。
    fn inject(&self) -> Inject {
        if self.schedule_timeout {
            Inject::of(&["timer"])
        } else {
            Inject::none()
        }
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        self.applies.set(self.applies.get() + 1);
        if let Some(seen) = &self.seen {
            seen.borrow_mut().push(config);
        }
        let name = self.name;
        let cleanup = self.cleanup.clone();
        let registered = ctx
            .effect("smoke.cleanup", move |_scope| {
                Ok(Disposer::from_fn(move || {
                    cleanup.borrow_mut().push(format!("cleanup:{name}"));
                }))
            })
            .and_then(|_disposer| {
                if !self.schedule_timeout {
                    return Ok(());
                }
                let timer = ctx.get(&TIMER_KEY).ok_or_else(|| {
                    CordisError::new(ErrorCode::Internal, "ticker requires the timer service")
                })?;
                // 排一个走不到的 5s timeout：注册即 effect（挂在 ticker 的 fiber 上），
                // 关停时随 fiber / timer 插件一起收干净。
                timer.timeout(&ctx, || {}, TICKER_DELAY_MS)?;
                Ok(())
            });
        Box::pin(async move { registered })
    }
}

/// 六行夹具插件的装载次数（`row-off` 是 `disabled: true` 的那一行，一次都不该起）。
struct Counters {
    row_a: Rc<Cell<usize>>,
    row_b: Rc<Cell<usize>>,
    row_c: Rc<Cell<usize>>,
    row_extra: Rc<Cell<usize>>,
    ticker: Rc<Cell<usize>>,
    row_off: Rc<Cell<usize>>,
}

impl Counters {
    fn new() -> Self {
        let fresh = || Rc::new(Cell::new(0usize));
        Self {
            row_a: fresh(),
            row_b: fresh(),
            row_c: fresh(),
            row_extra: fresh(),
            ticker: fresh(),
            row_off: fresh(),
        }
    }
}

/// 一次完整的装配现场（按 §9.2 的九步装起来）。
struct Smoke {
    /// 持有 Runtime：丢掉它执行器就跟着没了（`Runtime::handle` 拿到的是纯数据句柄）。
    runtime: Runtime,
    handle: RuntimeHandle,
    root: Context,
    tree: EntryTree,
    loader: Rc<Loader>,
    loader_fiber: Fiber,
    clock: Rc<ManualClock>,
    watcher: Rc<ManualWatchDriver>,
    writer: Buffer,
    counters: Counters,
    seen: Rc<RefCell<Vec<Value>>>,
    cleanup: Rc<RefCell<Vec<String>>>,
    changes: Rc<RefCell<Vec<PathBuf>>>,
    reloads: Rc<RefCell<Vec<Vec<ReloadRecord>>>>,
}

impl Smoke {
    /// §9.2 的接线：1 建 Runtime → 2 M2 注入物（`FileStore` / `StaticResolver`）→ 3 M3 注入物（手控
    /// 驱动）与宿主的输出口 → 4 五个名字注册进解析器 → 5 LoaderPlugin → 6 / 7 ConsoleExporter /
    /// TimerPlugin / HmrPlugin 由配置行按名字装起来（宿主把 writer / 驱动 / 归属表放进工厂）→
    /// 8 一条 `cordis:include` entry 指向根配置。
    fn build() -> Self {
        // 1. 建 Runtime 与根上下文。
        let runtime = Runtime::builder(RuntimeConfig::default())
            .build()
            .expect("建 Runtime");
        let handle = runtime.handle();
        let root = runtime.root_context();

        // 事件监听（装插件之前挂好，免得漏掉第一批）：hmr/change 与 hmr/reload。
        let changes: Rc<RefCell<Vec<PathBuf>>> = Rc::new(RefCell::new(Vec::new()));
        let reloads: Rc<RefCell<Vec<Vec<ReloadRecord>>>> = Rc::new(RefCell::new(Vec::new()));
        let change_sink = changes.clone();
        root.on(
            change_event(),
            Hook::plain(move |path: &PathBuf| {
                change_sink.borrow_mut().push(path.clone());
                Ok(())
            }),
        )
        .expect("hmr/change 监听");
        let reload_sink = reloads.clone();
        root.on(
            reload_event(),
            Hook::plain(move |records: &Vec<ReloadRecord>| {
                reload_sink.borrow_mut().push(records.clone());
                Ok(())
            }),
        )
        .expect("hmr/reload 监听");

        // 2. M2 的注入物：内存 FileStore（两份 fixture）+ 静态解析表（本项目里没有项目标记）。
        let store = Rc::new(MemoryFileStore::new());
        store.set_file(BASE_URL, CORDIS_YAML);
        store.set_file(WORKER_FILE, WORKER_YAML);
        let resolver = Rc::new(StaticResolver::new(|_: &Path| false));

        // 3. M3 的三个注入物（手控驱动）与宿主自己的日志输出口。
        let clock = Rc::new(ManualClock::new());
        let watcher = Rc::new(ManualWatchDriver::new());
        let index = Rc::new(StaticArtifactIndex::new());
        let writer = Buffer::new();

        // 4. 五个规范名字注册进解析器（§9.2 第 4 步）：group / include 两个薄壳直接转发，
        //    timer / logger-console / hmr 的工厂闭包着宿主注入的驱动与输出目的地。
        resolver.register(cordis_plugin_group::NAME, cordis_plugin_group::factory());
        resolver.register(
            cordis_plugin_include::NAME,
            cordis_plugin_include::factory(),
        );
        let timer_driver: Rc<dyn TimerDriver> = clock.clone();
        resolver.register(
            cordis_plugin_timer::NAME,
            plugin_factory(move || TimerPlugin::new(timer_driver.clone())),
        );
        let log_writer: Rc<dyn LogWriter> = Rc::new(writer.clone());
        resolver.register(
            cordis_plugin_logger_console::NAME,
            plugin_factory(move || ConsoleExporter::new(log_writer.clone())),
        );
        let watch_driver: Rc<dyn WatchDriver> = watcher.clone();
        let artifacts: Rc<dyn ArtifactIndex> = index.clone();
        resolver.register(
            cordis_plugin_hmr::NAME,
            plugin_factory(move || HmrPlugin::new(watch_driver.clone(), artifacts.clone())),
        );

        // 夹具插件的名字（被测的行）。
        let counters = Counters::new();
        let seen: Rc<RefCell<Vec<Value>>> = Rc::new(RefCell::new(Vec::new()));
        let cleanup: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let cleanup_slot = cleanup.clone();
        let seen_slot = seen.clone();
        let make = move |name: &'static str,
                         applies: Rc<Cell<usize>>,
                         record: bool,
                         schedule_timeout: bool|
              -> Rc<dyn PluginFactory> {
            let seen = seen_slot.clone();
            let cleanup = cleanup_slot.clone();
            plugin_factory(move || WorkerPlugin {
                name,
                applies: applies.clone(),
                seen: if record { Some(seen.clone()) } else { None },
                cleanup: cleanup.clone(),
                schedule_timeout,
            })
        };
        resolver.register("row-a", make("row-a", counters.row_a.clone(), true, false));
        resolver.register("row-b", make("row-b", counters.row_b.clone(), true, false));
        resolver.register("row-c", make("row-c", counters.row_c.clone(), true, false));
        resolver.register(
            "row-extra",
            make("row-extra", counters.row_extra.clone(), true, false),
        );
        resolver.register(
            "row-off",
            make("row-off", counters.row_off.clone(), true, false),
        );
        resolver.register(
            "ticker",
            make("ticker", counters.ticker.clone(), false, true),
        );

        // 5. LoaderPlugin：装上之后 loader 服务可用，base_url 决定树的根。
        let loader_fiber = root
            .plugin(
                LoaderPlugin::new(store.clone(), resolver.clone()),
                json!({ "base_url": BASE_URL }),
            )
            .expect("装 LoaderPlugin");
        drive(&handle, loader_fiber.await_settled()).expect("LoaderPlugin 激活");
        let loader = root.get(&LOADER_KEY).expect("loader 服务");
        let tree = loader.entry_tree().clone();

        // 产物归属表：只登记 row-b 的一行产物（改它一次只该重载 row-b）。
        index.add(ARTIFACT_PATH, ArtifactOwner::new("row-b", "v2", true));

        // 8. 一条 cordis:include entry 指向根配置（文件里的五行由此装起来）。
        let id = drive(
            &handle,
            tree.create(
                EntryOptions::from_json(&json!({
                    "id": "main",
                    "name": "cordis:include",
                    "config": { "path": "./cordis.yaml" }
                })),
                None,
                None,
            ),
        )
        .expect("挂根 include entry");
        assert_eq!(id, "main");

        let smoke = Self {
            runtime,
            handle,
            root,
            tree,
            loader,
            loader_fiber,
            clock,
            watcher,
            writer,
            counters,
            seen,
            cleanup,
            changes,
            reloads,
        };
        smoke.drive_to_rest();
        smoke
    }

    /// 把整棵树（含嵌套子树）推到稳定态：共用实现在 `tests/support/mod.rs`（`drive_to_rest`）。
    /// 这里跑 4 轮是为了让「依赖后到位」的行（ticker 等 timer 服务）完成激活 —— 轮数与 e2e 那份
    /// 单轮写法的差别与原因见 support 的模块文档。
    fn drive_to_rest(&self) {
        support::drive_to_rest(&self.handle, &self.tree, &self.loader, 4);
    }

    /// 按 id 解析一条 entry（共用实现在 `support::entry`）。
    fn entry(&self, id: &str) -> Rc<Entry> {
        support::entry(&self.tree, id)
    }

    /// 某条 entry 的根 fiber 身份（没起来就是 `None`；共用实现在 `support::uid`）。
    fn uid(&self, id: &str) -> Option<u64> {
        support::uid(&self.tree, id)
    }

    /// 把判定「批次已经发过 `hmr/reload`」之前的时间推到完成（时钟已经推进过，这里只驱动环）。
    fn drive_until_reloads(&self, expected: usize) {
        for _ in 0..64 {
            if self.reloads.borrow().len() >= expected {
                return;
            }
            drive(&self.handle, yield_now());
        }
        panic!("hmr 批次在 64 轮 yield 之内没有发出 hmr/reload");
    }
}

/// AC-01：配置里按名字引用 `group` / `include` / `timer` / `logger-console` / `hmr` 五行 →
/// 五个 entry 都进入已激活、没有任何一行报「找不到模块」（`loader.module_not_found` 零条）。
#[test]
fn ac_01_five_plugin_rows_are_active_without_module_not_found() {
    let fx = Smoke::build();

    for id in [
        "main:group",
        "main:include",
        "main:timer",
        "main:logger-console",
        "main:hmr",
    ] {
        let entry = fx.entry(id);
        let fiber = entry
            .fiber()
            .unwrap_or_else(|| panic!("{id} 应当起了 fiber"));
        assert_eq!(fiber.state(), FiberState::Active, "{id} 的 fiber 是 Active");
        assert_eq!(entry.phase(), EntryPhase::Active, "{id} 的观察态是 Active");
        assert!(
            entry.snapshot().error().is_none(),
            "{id} 不该有失败原因：{:?}",
            entry.snapshot().error()
        );
    }

    // 装的确实是那五个插件（不是「名字解析到了空壳」）：各自的观察面都出来了。
    assert!(
        fx.entry("main:group").subgroup().is_some(),
        "group 行自己建了子组（group 载体装上了）"
    );
    let include_tree = fx
        .entry("main:include")
        .subtree()
        .expect("include 行有自己的文件树");
    assert!(
        Include::from_tree(&include_tree).is_some(),
        "include 行有 include 句柄（include 载体装上了）"
    );
    assert!(
        fx.root.get(&TIMER_KEY).is_some(),
        "timer 行把 timer 服务提供出来了"
    );
    assert_eq!(
        fx.root.logger_service().exporters_count(),
        1,
        "logger-console 行注册了一个 exporter"
    );
    let hmr_effects: Vec<String> = fx
        .entry("main:hmr")
        .fiber()
        .expect("hmr fiber")
        .effects()
        .iter()
        .map(|effect| effect.label().to_owned())
        .collect();
    assert_eq!(
        hmr_effects,
        [
            "timer.debounce".to_owned(),
            "hmr.batch".to_owned(),
            "hmr.watch".to_owned()
        ],
        "hmr 行装的是 HmrPlugin（debounce + 批次 worker + 监听）"
    );

    // 没有任何一行报「找不到模块」：entry 快照与日志历史两处都查。
    for entry in fx.tree.entries() {
        let snapshot = entry.snapshot();
        if let Some(error) = snapshot.error() {
            assert!(
                !error.contains("loader.module_not_found"),
                "{} 报了找不到模块：{error}",
                snapshot.id()
            );
        }
    }
    let missing: Vec<String> = fx
        .root
        .logger_service()
        .history(1000)
        .into_iter()
        .filter(|message| {
            message.error_code == Some(ErrorCode::LoaderModuleNotFound)
                || message.content.contains("loader.module_not_found")
        })
        .map(|message| message.content)
        .collect();
    assert!(
        missing.is_empty(),
        "loader.module_not_found 应当零条：{missing:?}"
    );

    // 装配的其余形状：disabled 行不启动；group 子项（ticker）起在组里。
    let napping = fx.entry("main:napping");
    assert_eq!(
        napping.phase(),
        EntryPhase::Disabled,
        "disabled 行停在 Disabled"
    );
    assert!(napping.fiber().is_none(), "disabled 行不启动：没有 fiber");
    assert_eq!(
        fx.counters.row_off.get(),
        0,
        "disabled 行的插件一次都没 apply"
    );
    let ticker = fx.entry("main:ticker");
    assert_eq!(
        ticker.phase(),
        EntryPhase::Active,
        "group 子项 ticker 已激活"
    );
    assert_eq!(
        ticker.parent(),
        fx.entry("main:group").subgroup().expect("group 子组"),
        "ticker 是 group 子树的子项"
    );

    // logger-console 的输出目的地由宿主注入（不碰 stdout）：宿主的 LogWriter 收到了日志行。
    fx.root.logger("smoke").info("m3 smoke ready");
    let lines = fx.writer.lines();
    assert!(
        lines.iter().any(|line| line.contains("m3 smoke ready")),
        "宿主注入的 LogWriter 应当收到日志行：{lines:?}"
    );
}

/// AC-14：一份含 group / include / patch / timer / hmr 的装配 → 起树成功 → 触发一次改动让
/// 受影响 entry 重载 → 重载只影响那一个 entry（被改那行装载次数 +1、其它行不变）。
#[test]
fn ac_14_hot_change_reloads_only_the_affected_entry() {
    let fx = Smoke::build();

    // 起树成功：夹具行各 apply 一次（disabled 行 0 次）。
    assert_eq!(
        (
            fx.counters.row_a.get(),
            fx.counters.row_b.get(),
            fx.counters.row_c.get(),
            fx.counters.row_extra.get(),
            fx.counters.ticker.get(),
            fx.counters.row_off.get(),
        ),
        (1, 1, 1, 1, 1, 0),
        "起树后各夹具行各装一次，disabled 行不启动"
    );
    for id in [
        "main:include:row-a",
        "main:include:row-b",
        "main:include:row-c",
        "main:include:extra",
    ] {
        assert_eq!(fx.entry(id).phase(), EntryPhase::Active, "{id} 应当 Active");
    }

    // patch 层叠生效：按 id 覆盖的行拿到 patched，insert 的行起来了，被覆盖的 base 值没进过插件。
    assert_eq!(
        fx.entry("main:include:row-b")
            .options()
            .config()
            .map(ConfigValue::to_json),
        Some(json!({ "value": "patched" })),
        "按 id 覆盖的 patch 生效（文件里本来是 base）"
    );
    assert_eq!(
        fx.entry("main:include:extra")
            .options()
            .config()
            .map(ConfigValue::to_json),
        Some(json!({ "value": 100 })),
        "patch 的 insert 行配置生效"
    );
    assert_eq!(
        fx.entry("main:include:row-a")
            .options()
            .config()
            .map(ConfigValue::to_json),
        Some(json!({ "value": 1 })),
        "没被 patch 命中的行保持文件值"
    );
    let seen = fx.seen.borrow().clone();
    assert!(seen.contains(&json!({ "value": "patched" })));
    assert!(seen.contains(&json!({ "value": 100 })));
    assert!(
        !seen.contains(&json!({ "value": "base" })),
        "被 patch 覆盖掉的 base 值没有进过插件"
    );
    assert!(
        !seen.contains(&json!({ "value": 4 })),
        "disabled 行的配置没有进过插件"
    );

    // 改动之前：没有重载记录；记下其余行的 fiber 身份。
    assert_eq!(fx.reloads.borrow().len(), 0, "启动后不动文件时重载次数为 0");
    let untouched = [
        "main:include:row-a",
        "main:include:row-c",
        "main:include:extra",
        "main:ticker",
        "main:timer",
    ];
    let before: Vec<Option<u64>> = untouched.iter().map(|id| fx.uid(id)).collect();
    let row_b_uid = fx.uid("main:include:row-b").expect("row-b 的 fiber");

    // 投一次改动（只命中 row-b 的一行产物），走完 debounce 窗口（100ms）与批次。
    assert!(
        fx.watcher.emit_changed(ARTIFACT_PATH),
        "监听活着，事件应当投递进 hmr"
    );
    fx.clock.advance(100);
    fx.drive_until_reloads(1);

    // 装载次数：被改的那一行 +1，其它行不变。
    assert_eq!(fx.counters.row_b.get(), 2, "被改的 row-b 重装一次");
    assert_eq!(
        (
            fx.counters.row_a.get(),
            fx.counters.row_c.get(),
            fx.counters.row_extra.get(),
            fx.counters.ticker.get(),
            fx.counters.row_off.get(),
        ),
        (1, 1, 1, 1, 0),
        "其它行的装载次数不变"
    );
    let after: Vec<Option<u64>> = untouched.iter().map(|id| fx.uid(id)).collect();
    assert_eq!(after, before, "其它行的 fiber 身份不变（一个都没被重挂）");
    assert_ne!(
        fx.uid("main:include:row-b"),
        Some(row_b_uid),
        "被改的那一行换了新 fiber（真的重装了）"
    );

    // 批次记录：一个批次、一条 Applied 记录，指向 row-b 的那条 entry。
    assert_eq!(fx.reloads.borrow().len(), 1, "一个批次只发一次 hmr/reload");
    let records = fx.reloads.borrow()[0].clone();
    assert_eq!(records.len(), 1, "重载只影响那一个 entry（记录也只有一条）");
    assert_eq!(records[0].entry_id, "main:include:row-b");
    assert_eq!(records[0].name, "row-b");
    assert_eq!(records[0].outcome, ReloadStatus::Applied);
    assert_eq!(records[0].artifact.as_str(), "v2");
    assert!(records[0].error.is_none(), "Applied 的批次没有错误");
    assert!(records[0].warnings.is_empty(), "Applied 的批次没有告警");
    assert_eq!(
        fx.changes.borrow().as_slice(),
        [PathBuf::from(ARTIFACT_PATH)],
        "hmr/change 照发（载荷是那条被改的路径）"
    );

    // 重载之后树还活着：row-b 仍是 Active，patch 后的配置还在。
    let row_b = fx.entry("main:include:row-b");
    assert_eq!(row_b.phase(), EntryPhase::Active);
    assert_eq!(
        row_b.options().config().map(ConfigValue::to_json),
        Some(json!({ "value": "patched" })),
        "重装用当前选项（patch 后的值）"
    );
    assert_eq!(
        row_b
            .fiber()
            .expect("row-b 的新 fiber")
            .config_effective()
            .as_ref()
            .and_then(Value::as_object)
            .and_then(|map| map.get("value")),
        Some(&Value::String("patched".to_owned())),
        "新实例拿到的还是 patch 后的配置"
    );
}

/// AC-15：装配里有活着的定时任务与文件监听 → 关停宿主 → 所有清理回调都跑完、定时任务计数归零
/// （`TimerLedger.pending == 0`）、文件监听已关闭（`WatchHandle::closed()` 为真）；断言清理记录
/// 与残留计数。关停顺序按 §9.4：移除 hmr 那条 entry → `include.flush()` → `shutdown()`。
#[test]
fn ac_15_shutdown_clears_timers_and_closes_the_watcher() {
    let fx = Smoke::build();

    // 关停前：有活着的定时任务、有开着的文件监听。
    let timer = fx.root.get(&TIMER_KEY).expect("timer 服务");
    assert_eq!(
        timer.ledger().pending,
        2,
        "两笔活着的调度：hmr 的 debounce 槽 + ticker 的 5s timeout"
    );
    assert!(fx.watcher.request().is_some(), "hmr 已经起了监听");
    assert!(!fx.watcher.closed(), "监听还开着");

    // ① 移除 hmr 那条 entry（服务释放 → watcher 关）。
    let hmr_fiber = fx.entry("main:hmr").fiber().expect("hmr fiber");
    drive(&fx.handle, fx.tree.remove("main:hmr")).expect("移除 hmr 那条 entry");
    assert_eq!(
        hmr_fiber.state(),
        FiberState::Disposed,
        "hmr 那条 entry 的 fiber 已 dispose"
    );
    assert!(
        fx.watcher.closed(),
        "文件监听已关闭（WatchHandle::closed() 为真）"
    );
    assert!(
        !fx.watcher.emit_changed(ARTIFACT_PATH),
        "监听关了之后事件不再投递"
    );
    assert_eq!(
        timer.ledger().pending,
        1,
        "hmr 的 debounce 槽随 hmr 释放被摘；ticker 的 timeout 还活着"
    );

    // ② Include::flush()：关停前把没落盘的配置改动处理完。
    let include = Include::from_tree(
        &fx.entry("main")
            .subtree()
            .expect("根 include entry 有文件树"),
    )
    .expect("include 句柄");
    drive(&fx.handle, include.flush()).expect("include flush");

    // ③ handle.block_on(handle.shutdown())：根 fiber 逆序卸载，等清理全部完成。
    drive(&fx.handle, fx.handle.shutdown());

    // 定时任务计数归零（服务账本 + 驱动侧两处）。
    assert_eq!(timer.ledger().pending, 0, "TimerLedger.pending == 0");
    assert_eq!(fx.clock.pending(), 0, "驱动侧没有残留的排期");
    // 监听关闭。
    assert!(fx.watcher.closed(), "关停后监听仍是关闭的");
    // 各 fiber 已 Disposed；根 fiber 不留 effect；服务退出服务表。
    for entry in fx.tree.entries() {
        if let Some(fiber) = entry.fiber() {
            assert_eq!(
                fiber.state(),
                FiberState::Disposed,
                "{} 的 fiber 应当 Disposed",
                entry.id()
            );
        }
    }
    assert!(
        fx.root.fiber().effects().is_empty(),
        "根 fiber 不留 effect 条目：{:?}",
        fx.root.fiber().effects()
    );
    assert!(
        fx.root.get(&TIMER_KEY).is_none(),
        "timer 服务随 timer 行卸载退出服务表"
    );
    assert_eq!(
        fx.root.logger_service().exporters_count(),
        0,
        "logger-console 的 exporter 随 entry 释放摘表"
    );

    // 清理记录齐全：每次 apply 都有一条对应的 cleanup 记录（disabled 行一次都没有）。
    let mut cleanup = fx.cleanup.borrow().clone();
    cleanup.sort();
    assert_eq!(
        cleanup,
        [
            "cleanup:row-a".to_owned(),
            "cleanup:row-b".to_owned(),
            "cleanup:row-c".to_owned(),
            "cleanup:row-extra".to_owned(),
            "cleanup:ticker".to_owned(),
        ],
        "五条 cleanup 记录（每个起过的夹具行各一条）"
    );

    // 关停后 Loader 插件已 dispose，Runtime 释放了执行器。
    assert_eq!(
        fx.loader_fiber.state(),
        FiberState::Disposed,
        "LoaderPlugin 的 fiber 随根 fiber 卸载 dispose"
    );
    assert_eq!(
        fx.runtime
            .handle()
            .spawn_local(async {})
            .expect_err("关闭之后执行器不再收任务")
            .code,
        ErrorCode::Internal,
        "Runtime::shutdown 释放执行器"
    );
}
