//! H1 行为项（方案 §10.1 的 H1 表）与 AC-11 的判定用例：文件监听、debounce 与就绪语义。
//!
//! | 用例 | 判据 |
//! | --- | --- |
//! | h1_b1_hmr_stays_pending_without_loader | 缺 loader / 缺 timer 各停在 `Pending`，依赖就绪后自动激活 |
//! | h1_b2_events_are_debounced_through_the_timer | `WatchRequest` 三字段 + timer 的 debounce：窗口内三次事件只处理一次 |
//! | h1_b3_errors_before_ready_fail_and_after_warn | 就绪前：`hmr.watch` 上抛（fiber Failed）；就绪后：只 warn、hmr 仍 Active |
//! | h1_b4_failed_reload_keeps_the_last_artifact | 失败的替换不更新「上一次成功应用的产物身份」，同一路径再变仍按旧身份重试 |
//! | h1_b5_release_closes_the_watcher_first | cleanup 第一件事是 `WatchHandle::close`（`hmr.watch` 最后注册 ⇒ 最先清理） |
//! | h1_b5_default_config_matches | `root = ["."]` / `debounce_ms = 100` / `ignored = ["**/node_modules", "**/.git"]` |
//! | ac11_initial_files_are_not_treated_as_changes | AC-11：`ignore_initial = true`，启动期 0 次重载 |

mod support;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use cordis_core::Config;
use cordis_core::{ErrorCode, FiberState};
use cordis_loader::observer::EntryPhase;
use cordis_plugin_hmr::{
    ArtifactOwner, HmrConfig, ManualWatchDriver, ReloadStatus, WatchDriver, WatchError, WatchEvent,
    WatchRequest,
};
use serde_json::json;

use support::*;

const B_JS: &str = "/proj/rows/b.js";

/// H1-B1：`inject = [loader, timer]` —— 缺任一个 fiber 停 `Pending`；依赖就绪后自动激活。
#[test]
fn h1_b1_hmr_stays_pending_without_loader() {
    // 只有 timer：缺 loader。
    let base = Base::new();
    let _timer = base.install_timer();
    let fiber = base.spawn_hmr(HmrConfig::default());
    base.driver.run_until_stalled();
    assert_eq!(
        fiber.state(),
        FiberState::Pending,
        "缺 loader ⇒ 停在 Pending"
    );
    assert!(
        base.watch.request().is_none(),
        "没就绪就不起监听（不是装上了但不工作）"
    );
    // 补上 loader：依赖就绪后自动激活。
    let (_loader_fiber, _loader, _tree) = base.install_loader(Base::store());
    base.driver
        .block_on(fiber.await_settled())
        .expect("loader 就绪后 hmr 激活");
    assert_eq!(fiber.state(), FiberState::Active);
    assert!(base.watch.request().is_some(), "激活后起了监听");

    // 只有 loader：缺 timer。
    let base = Base::new();
    let (_loader_fiber, _loader, _tree) = base.install_loader(Base::store());
    let fiber = base.spawn_hmr(HmrConfig::default());
    base.driver.run_until_stalled();
    assert_eq!(
        fiber.state(),
        FiberState::Pending,
        "缺 timer ⇒ 停在 Pending"
    );
    let _timer = base.install_timer();
    base.driver
        .block_on(fiber.await_settled())
        .expect("timer 就绪后 hmr 激活");
    assert_eq!(fiber.state(), FiberState::Active);
}

/// H1-B2：`WatchRequest { roots, ignored, ignore_initial }` + timer 的 debounce —— 窗口内三次事件只处理一次。
#[test]
fn h1_b2_events_are_debounced_through_the_timer() {
    let base = Base::new();
    let _timer = base.install_timer();
    let (_loader_fiber, _loader, tree) = base.install_loader(Base::store());
    let applies = Rc::new(Cell::new(0usize));
    base.resolver
        .register("row-b", counted_factory("row-b", applies.clone()));
    base.create(&tree, json!({"id": "row-b", "name": "row-b"}));
    base.settle_entry(&tree, "row-b");
    assert_eq!(applies.get(), 1);
    base.index
        .add(B_JS, ArtifactOwner::new("row-b", "v2", true));
    let _hmr = base.install_hmr(HmrConfig::default());

    // 请求：`root = ["."]` 相对 base_url 解析成 `/proj`；ignored 是默认两条；ignore_initial = true。
    let request = base.watch.request().expect("watch request");
    assert_eq!(
        request.roots,
        vec![PathBuf::from("/proj")],
        "root = [\".\"] 相对 base_url 解析"
    );
    assert_eq!(
        request.ignored,
        vec!["**/node_modules".to_owned(), "**/.git".to_owned()],
        "ignored 原样传给注入的驱动（U-M3-02）"
    );
    assert!(request.ignore_initial, "ignore_initial = true（AC-11）");
    assert_eq!(base.clock.pending(), 0, "注册 debounce 时不排期");

    // 窗口内三次事件：每次重排窗口，窗口结束只处理一次。
    assert!(base.watch.emit_changed(B_JS));
    assert_eq!(
        base.clock.scheduled_at(),
        vec![100],
        "默认 100ms 的 debounce 窗口"
    );
    base.clock.advance(50);
    assert!(base.watch.emit_changed(B_JS));
    assert_eq!(base.clock.scheduled_at(), vec![150], "每次事件重排窗口");
    base.clock.advance(50);
    assert!(
        base.events.changes.borrow().is_empty(),
        "窗口没结束不分类、不发事件"
    );
    assert!(base.watch.emit_changed(B_JS));
    base.clock.advance(100);
    base.driver.run_until_stalled();

    assert_eq!(base.events.reloads.borrow().len(), 1, "一个窗口只处理一次");
    assert_eq!(
        base.events.changes.borrow().len(),
        1,
        "收敛后的路径只发一次 hmr/change"
    );
    assert_eq!(applies.get(), 2, "只重载一次");
    assert_eq!(base.events.last_batch().len(), 1, "批次里只有一条重载记录");
}

/// H1-B3：就绪前的错误以 `hmr.watch` 上抛；就绪后的错误只 warn。
#[test]
fn h1_b3_errors_before_ready_fail_and_after_warn() {
    // 就绪前：watch() 返回 Err → apply 以 hmr.watch 上抛（装配可观察）。
    let base = Base::new();
    let _timer = base.install_timer();
    let (_loader_fiber, _loader, _tree) = base.install_loader(Base::store());
    base.watch
        .fail_next(WatchError::new("watch backend unavailable"));
    let fiber = base.spawn_hmr(HmrConfig::default());
    let settled = base.driver.block_on(fiber.await_settled());
    assert!(settled.is_err(), "就绪前的错误按错误上抛");
    assert_eq!(fiber.state(), FiberState::Failed);
    let error = fiber.error().expect("fiber 记了失败原因");
    assert_eq!(error.code, ErrorCode::HmrWatch);
    assert!(
        error.message.contains("watch backend unavailable"),
        "错误带驱动给的原因：{}",
        error.message
    );
    assert!(
        error.details.iter().any(|detail| detail.contains("/proj")),
        "hmr.watch 带监听根：{:?}",
        error.details
    );
    assert_eq!(
        base.events.reloads.borrow().len(),
        0,
        "没起监听就什么都没处理"
    );
    assert!(base.hmr_warns().is_empty(), "就绪前的错误不是 warn");

    // 就绪后：事件处理路径上的失败只 warn（hmr 自己不停、批次照常收尾）。
    let base = Base::new();
    let _timer = base.install_timer();
    let (_loader_fiber, _loader, _tree) = base.install_loader(Base::store());
    let hmr = base.install_hmr(HmrConfig::default());
    assert_eq!(hmr.state(), FiberState::Active);
    base.watch.emit_changed("/proj/nowhere/unowned.js");
    base.tick(100);
    assert_eq!(
        hmr.state(),
        FiberState::Active,
        "就绪后的错误不把 hmr 自己打挂"
    );
    assert!(base.hmr_errors().is_empty(), "就绪后的错误不记 error");
    let warns = base.hmr_warns();
    assert_eq!(warns.len(), 1, "就绪后的错误记一条 warn：{warns:?}");
    assert!(warns[0].contains("unowned"), "warn 说清是哪条路：{warns:?}");
    assert_eq!(
        base.events.reloads.borrow().len(),
        1,
        "批次照常收尾（空载荷）"
    );
    assert!(base.events.last_batch().is_empty());
}

/// H1-B4：失败的替换不更新「上一次成功应用的产物身份」；同一路径再变仍按旧身份判定。
#[test]
fn h1_b4_failed_reload_keeps_the_last_artifact() {
    let base = Base::new();
    let _timer = base.install_timer();
    let (_loader_fiber, _loader, tree) = base.install_loader(Base::store());
    let good = Rc::new(Cell::new(0usize));
    let bad = Rc::new(Cell::new(0usize));
    base.resolver
        .register("row-b", counted_factory("row-b", good.clone()));
    base.create(&tree, json!({"id": "row-b", "name": "row-b"}));
    base.settle_entry(&tree, "row-b");
    base.index
        .add(B_JS, ArtifactOwner::new("row-b", "v1", true));
    let _hmr = base.install_hmr(HmrConfig::default());

    // v1：成功应用，身份记成 v1。
    base.watch.emit_changed(B_JS);
    base.tick(100);
    let records = base.events.records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].outcome, ReloadStatus::Applied);
    assert_eq!(records[0].artifact.as_str(), "v1");
    assert_eq!(good.get(), 2, "初次装载 + 一次成功重载");

    // v2：新产物激活失败 → 装回旧的成功；身份保持旧值 v1。
    base.resolver.register(
        "row-b",
        failing_factory("row-b", bad.clone(), "bad artifact"),
    );
    base.index
        .set(B_JS, vec![ArtifactOwner::new("row-b", "v2", true)]);
    base.watch.emit_changed(B_JS);
    base.tick(100);
    let records = base.events.records();
    assert_eq!(records.len(), 2);
    assert_eq!(records[1].outcome, ReloadStatus::RolledBack);
    assert_eq!(
        records[1].artifact.as_str(),
        "v1",
        "失败的替换不更新「上一次成功应用的产物身份」"
    );
    assert_eq!(bad.get(), 1, "坏产物装过一次");
    assert_eq!(good.get(), 3, "旧工厂装回一次");

    // 同一路径再变：身份仍是 v1 ≠ v2 ⇒ 仍按旧身份判定「产物换了」→ 再试一次。
    base.watch.emit_changed(B_JS);
    base.tick(100);
    let records = base.events.records();
    assert_eq!(records.len(), 3, "同一路径再变仍会重试");
    assert_eq!(records[2].artifact.as_str(), "v1");
    assert_eq!(records[2].outcome, ReloadStatus::RolledBack);
    assert_eq!(bad.get(), 2, "再试一次（失败的身份没被记成 v2）");
    assert_eq!(good.get(), 4);
    assert_eq!(
        tree.resolve("row-b").expect("entry").snapshot().phase(),
        EntryPhase::Active
    );
}

/// H1-B5（一）：释放时 cleanup 第一件事是 `WatchHandle::close`。
#[test]
fn h1_b5_release_closes_the_watcher_first() {
    let base = Base::new();
    let _timer = base.install_timer();
    let (_loader_fiber, _loader, tree) = base.install_loader(Base::store());
    let applies = Rc::new(Cell::new(0usize));
    base.resolver
        .register("row-b", counted_factory("row-b", applies.clone()));
    base.create(&tree, json!({"id": "row-b", "name": "row-b"}));
    base.settle_entry(&tree, "row-b");
    base.index
        .add(B_JS, ArtifactOwner::new("row-b", "v2", true));
    let hmr = base.install_hmr(HmrConfig::default());
    assert!(!base.watch.closed(), "装好之后监听开着");

    // fiber 的 effect 按 LIFO 清理：`hmr.watch` 注册在 debounce 之后 ⇒ 它是最后一条 ⇒ 最先清理。
    let labels: Vec<String> = hmr
        .effects()
        .iter()
        .map(|effect| effect.label().to_owned())
        .collect();
    assert_eq!(
        labels.last().map(String::as_str),
        Some("hmr.watch"),
        "hmr.watch 最后注册 ⇒ 最先清理：{labels:?}"
    );

    base.driver.block_on(hmr.dispose());
    assert!(base.watch.closed(), "fiber 释放后 watcher 已关");
    assert_eq!(base.clock.pending(), 0, "debounce 的调度也跟着收干净");
    assert!(!base.watch.emit_changed(B_JS), "关了之后事件不再投递");
    base.tick(100);
    assert_eq!(applies.get(), 1, "释放后不再重载");
    assert!(base.events.reloads.borrow().is_empty());
}

/// H1-B5（二）：默认配置 `root = ["."]` / `debounce_ms = 100` / `ignored = ["**/node_modules", "**/.git"]`。
#[test]
fn h1_b5_default_config_matches() {
    let config = HmrConfig::default();
    assert_eq!(config.root, vec![".".to_owned()]);
    assert_eq!(config.debounce_ms, 100);
    assert_eq!(
        config.ignored,
        vec!["**/node_modules".to_owned(), "**/.git".to_owned()]
    );

    // Config::validate：null 当全文缺省；对象按三个键解析；未知键 / 类型不符都拒。
    assert_eq!(
        HmrConfig::validate(&serde_json::Value::Null).expect("null 是全文缺省"),
        HmrConfig::default()
    );
    let parsed = HmrConfig::validate(&json!({
        "root": ["src", "."],
        "debounce_ms": 250,
        "ignored": ["**/dist"]
    }))
    .expect("valid config");
    assert_eq!(parsed.root, vec!["src".to_owned(), ".".to_owned()]);
    assert_eq!(parsed.debounce_ms, 250);
    assert_eq!(parsed.ignored, vec!["**/dist".to_owned()]);
    assert_eq!(
        parsed.to_raw(),
        json!({"root": ["src", "."], "debounce_ms": 250, "ignored": ["**/dist"]})
    );
    assert!(
        HmrConfig::validate(&json!({"nope": 1})).is_err(),
        "未知键拒"
    );
    assert!(HmrConfig::validate(&json!({"debounce_ms": -1})).is_err());
    assert!(HmrConfig::validate(&json!({"root": "not-an-array"})).is_err());
    assert!(HmrConfig::validate(&json!(["not", "an", "object"])).is_err());
}

/// AC-11：挂上监听前的既有文件不当作变更（`ignore_initial` 语义，启动期 0 次重载）。
#[test]
fn ac11_initial_files_are_not_treated_as_changes() {
    // 手控驱动的 ignore_initial 语义：true 不投既有文件，false 补投一次 Added（证明这个标志有意义）。
    let driver = ManualWatchDriver::new();
    driver.seed_existing(B_JS);
    let seen: Rc<RefCell<Vec<WatchEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let sink_seen = seen.clone();
    let sink: Rc<dyn Fn(WatchEvent)> = Rc::new(move |event| sink_seen.borrow_mut().push(event));
    let _handle = driver
        .watch(
            WatchRequest {
                roots: vec![PathBuf::from("/proj")],
                ignored: Vec::new(),
                ignore_initial: true,
            },
            sink,
        )
        .expect("watch");
    assert!(
        seen.borrow().is_empty(),
        "ignore_initial = true：既有文件不当作变更"
    );
    let driver = ManualWatchDriver::new();
    driver.seed_existing(B_JS);
    let seen_false: Rc<RefCell<Vec<WatchEvent>>> = Rc::new(RefCell::new(Vec::new()));
    let sink_seen = seen_false.clone();
    let sink: Rc<dyn Fn(WatchEvent)> = Rc::new(move |event| sink_seen.borrow_mut().push(event));
    let _handle = driver
        .watch(
            WatchRequest {
                roots: vec![PathBuf::from("/proj")],
                ignored: Vec::new(),
                ignore_initial: false,
            },
            sink,
        )
        .expect("watch");
    assert_eq!(
        *seen_false.borrow(),
        vec![WatchEvent::added(B_JS)],
        "ignore_initial = false 时既有文件补投 Added"
    );

    // 装配：启动后不动文件，重载次数为 0。
    let base = Base::new();
    let _timer = base.install_timer();
    let (_loader_fiber, _loader, tree) = base.install_loader(Base::store());
    let applies = Rc::new(Cell::new(0usize));
    base.resolver
        .register("row-b", counted_factory("row-b", applies.clone()));
    base.create(&tree, json!({"id": "row-b", "name": "row-b"}));
    base.settle_entry(&tree, "row-b");
    base.watch.seed_existing(B_JS);
    base.index
        .add(B_JS, ArtifactOwner::new("row-b", "v2", true));
    let _hmr = base.install_hmr(HmrConfig::default());
    assert!(
        base.watch.request().expect("request").ignore_initial,
        "hmr 交出去的请求带 ignore_initial = true"
    );
    assert_eq!(base.events.reloads.borrow().len(), 0, "启动时不重载");
    assert!(base.events.changes.borrow().is_empty());
    base.tick(1000);
    assert_eq!(applies.get(), 1, "不动文件就没有重载");
    assert_eq!(base.events.reloads.borrow().len(), 0);
}
