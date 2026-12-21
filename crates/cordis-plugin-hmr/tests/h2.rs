//! H2 行为项（方案 §10.1 的 H2 表）+ AC-08 + 配置通道的判定用例：模块分类与受影响 entry 重载。
//!
//! | 用例 | 判据 |
//! | --- | --- |
//! | h2_b1_artifacts_map_a_path_to_affected_names | AC-08：三行装配投一次事件 → 只有受影响那一行 +1；启动 0 次重载 |
//! | h2_b2_reload_unit_is_the_entry | 重载单元 = entry；一条 name 命中多条 entry 时逐条重载 |
//! | h2_b3_externals_ask_the_host_to_restart | `replaceable = false`（externals 等价物）只 warn 提示宿主重启、不重载、不产生记录 |
//! | h2_b4_batch_emits_one_reload_event | 一个批次只发一次 `hmr/reload`；`hmr/change` 在收敛结束后分类之前发 |
//! | h2_b5_unmanaged_and_non_replaceable_changes_only_warn | 未归属 / 不可替换 / entry 已停用 → 各一条 warn、重载 0 次、无记录 |
//! | config_changes_refresh_the_include_and_produce_no_reload_record | 配置通道走 `Include::refresh()`，不产生 ReloadRecord（D-M3-10） |

mod support;

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;

use cordis_loader::observer::EntryPhase;
use cordis_plugin_hmr::{ArtifactOwner, HmrConfig, ReloadStatus};
use serde_json::json;

use support::*;

const A_JS: &str = "/proj/rows/a.js";
const B_JS: &str = "/proj/rows/b.js";
const DUP_JS: &str = "/proj/rows/dup.js";
const OFF_JS: &str = "/proj/rows/off.js";

const CORDIS_YAML_V1: &str = "- id: a\n  name: row-a\n  config:\n    value: 1\n";
const CORDIS_YAML_V2: &str = "- id: a\n  name: row-a\n  config:\n    value: 2\n";

/// H2-B1（**AC-08**）：三行装配里投一次事件 → 只有受影响那一行的装载次数加一、另两行不动；
/// 启动后不动文件时重载次数为 0（`ignore_initial = true`）。
#[test]
fn h2_b1_artifacts_map_a_path_to_affected_names() {
    let base = Base::new();
    let _timer = base.install_timer();
    let (_loader_fiber, _loader, tree) = base.install_loader(Base::store());
    let applies: Vec<Rc<Cell<usize>>> = (0..3).map(|_| Rc::new(Cell::new(0))).collect();
    for (index, name) in ["row-a", "row-b", "row-c"].iter().enumerate() {
        let name = *name;
        base.resolver
            .register(name, counted_factory(name, applies[index].clone()));
        base.create(&tree, json!({"id": name, "name": name}));
        base.settle_entry(&tree, name);
    }
    assert_eq!(
        (applies[0].get(), applies[1].get(), applies[2].get()),
        (1, 1, 1),
        "三条行各装了一次"
    );
    base.index
        .add(B_JS, ArtifactOwner::new("row-b", "v2", true));
    let _hmr = base.install_hmr(HmrConfig::default());
    // AC-11 的同一句话：启动后不动文件时重载次数为 0。
    assert_eq!(base.events.reloads.borrow().len(), 0, "启动后不重载");
    assert_eq!(
        (applies[0].get(), applies[1].get(), applies[2].get()),
        (1, 1, 1)
    );

    assert!(base.watch.emit_changed(B_JS));
    base.tick(100);

    assert_eq!(applies[0].get(), 1, "row-a 不动");
    assert_eq!(applies[1].get(), 2, "只有受影响的那一行 +1");
    assert_eq!(applies[2].get(), 1, "row-c 不动");
    assert_eq!(
        base.events.reloads.borrow().len(),
        1,
        "一个批次一次 hmr/reload"
    );
    let records = base.events.last_batch();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].entry_id, "row-b");
    assert_eq!(records[0].name, "row-b");
    assert_eq!(records[0].outcome, ReloadStatus::Applied);
    assert_eq!(records[0].artifact.as_str(), "v2");
    assert_eq!(records[0].error, None);
    assert!(records[0].warnings.is_empty());
    assert_eq!(
        base.events.changes.borrow().as_slice(),
        [PathBuf::from(B_JS)]
    );
    assert_eq!(
        base.events.order.borrow().as_slice(),
        [format!("change:{B_JS}"), "reload:1".to_owned()]
    );
    assert_eq!(
        tree.resolve("row-b").expect("row-b").snapshot().phase(),
        EntryPhase::Active
    );
}

/// H2-B2：重载单元 = entry —— 一条 name 命中多条 entry 时逐条重载。
#[test]
fn h2_b2_reload_unit_is_the_entry() {
    let base = Base::new();
    let _timer = base.install_timer();
    let (_loader_fiber, _loader, tree) = base.install_loader(Base::store());
    let applies = Rc::new(Cell::new(0usize));
    base.resolver
        .register("row-dup", counted_factory("row-dup", applies.clone()));
    base.create(&tree, json!({"id": "d1", "name": "row-dup"}));
    base.create(&tree, json!({"id": "d2", "name": "row-dup"}));
    base.settle_entry(&tree, "d1");
    base.settle_entry(&tree, "d2");
    assert_eq!(applies.get(), 2, "两条同 name 的 entry 各装一次");
    base.index
        .add(DUP_JS, ArtifactOwner::new("row-dup", "v2", true));
    let _hmr = base.install_hmr(HmrConfig::default());

    base.watch.emit_changed(DUP_JS);
    base.tick(100);
    assert_eq!(applies.get(), 4, "两条同 name 的 entry 各自重装一次");
    let records = base.events.last_batch();
    assert_eq!(records.len(), 2, "两条 entry 各一条记录");
    let mut ids: Vec<&str> = records
        .iter()
        .map(|record| record.entry_id.as_str())
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, vec!["d1", "d2"], "重载单元 = entry（逐条重载）");
    for record in &records {
        assert_eq!(record.name, "row-dup");
        assert_eq!(record.outcome, ReloadStatus::Applied);
    }
    assert_eq!(
        tree.resolve("d1").expect("d1").snapshot().phase(),
        EntryPhase::Active
    );
    assert_eq!(
        tree.resolve("d2").expect("d2").snapshot().phase(),
        EntryPhase::Active
    );
}

/// H2-B3：命中 `replaceable = false`（`externals` 的等价物）→ 只 warn（提示宿主重启）、不重载、不产生记录。
#[test]
fn h2_b3_externals_ask_the_host_to_restart() {
    let base = Base::new();
    let _timer = base.install_timer();
    let (_loader_fiber, _loader, tree) = base.install_loader(Base::store());
    let applies = Rc::new(Cell::new(0usize));
    base.resolver
        .register("row-b", counted_factory("row-b", applies.clone()));
    base.create(&tree, json!({"id": "row-b", "name": "row-b"}));
    base.settle_entry(&tree, "row-b");
    base.index
        .add(B_JS, ArtifactOwner::new("row-b", "v2", false));
    let hmr = base.install_hmr(HmrConfig::default());

    assert!(base.watch.emit_changed(B_JS));
    base.tick(100);
    assert_eq!(applies.get(), 1, "不可替换的产物不重载");
    assert!(
        base.events.last_batch().is_empty(),
        "不产生重载记录（§8.4 的表）"
    );
    let warns = base.hmr_warns();
    assert!(
        warns
            .iter()
            .any(|text| text.contains("restart") && text.contains("row-b")),
        "warn 提示需要宿主重启：{warns:?}"
    );
    assert_eq!(
        hmr.state(),
        cordis_core::FiberState::Active,
        "不自退进程（宿主决定退出）"
    );
    assert_eq!(
        base.events.changes.borrow().len(),
        1,
        "hmr/change 在分类之前照发"
    );
    assert_eq!(
        tree.resolve("row-b").expect("row-b").snapshot().phase(),
        EntryPhase::Active
    );
}

/// H2-B4：一个批次只发一次 `hmr/reload`（载荷 `Vec<ReloadRecord>`）；`hmr/change` 在收敛结束后分类之前发。
#[test]
fn h2_b4_batch_emits_one_reload_event() {
    let base = Base::new();
    let _timer = base.install_timer();
    let (_loader_fiber, _loader, tree) = base.install_loader(Base::store());
    let a = Rc::new(Cell::new(0usize));
    let b = Rc::new(Cell::new(0usize));
    base.resolver
        .register("row-a", counted_factory("row-a", a.clone()));
    base.resolver
        .register("row-b", counted_factory("row-b", b.clone()));
    base.create(&tree, json!({"id": "row-a", "name": "row-a"}));
    base.create(&tree, json!({"id": "row-b", "name": "row-b"}));
    base.settle_entry(&tree, "row-a");
    base.settle_entry(&tree, "row-b");
    base.index
        .add(A_JS, ArtifactOwner::new("row-a", "v2", true));
    base.index
        .add(B_JS, ArtifactOwner::new("row-b", "v2", true));
    let _hmr = base.install_hmr(HmrConfig::default());

    // 同一个窗口里的两条路径：收敛成一批。
    assert!(base.watch.emit_changed(A_JS));
    assert!(base.watch.emit_changed(B_JS));
    base.tick(100);

    assert_eq!(
        base.events.changes.borrow().as_slice(),
        [PathBuf::from(A_JS), PathBuf::from(B_JS)],
        "hmr/change 逐条发（载荷 PathBuf）"
    );
    assert_eq!(
        base.events.reloads.borrow().len(),
        1,
        "一个批次只发一次 hmr/reload"
    );
    assert_eq!(
        base.events.last_batch().len(),
        2,
        "载荷条数 = 这一批的重载结果数"
    );
    assert_eq!(
        base.events.order.borrow().as_slice(),
        [
            format!("change:{A_JS}"),
            format!("change:{B_JS}"),
            "reload:2".to_owned(),
        ],
        "hmr/change 在收敛结束后分类之前发，hmr/reload 在批次结束发"
    );
    assert_eq!(a.get(), 2);
    assert_eq!(b.get(), 2);
}

/// H2-B5：未归属变更 / 不可替换 / entry 已停用（disposed）→ 各只 warn、重载 0 次、不产生记录。
#[test]
fn h2_b5_unmanaged_and_non_replaceable_changes_only_warn() {
    let base = Base::new();
    let _timer = base.install_timer();
    let (_loader_fiber, _loader, tree) = base.install_loader(Base::store());
    let a = Rc::new(Cell::new(0usize));
    let off = Rc::new(Cell::new(0usize));
    base.resolver
        .register("row-a", counted_factory("row-a", a.clone()));
    base.resolver
        .register("row-off", counted_factory("row-off", off.clone()));
    base.create(&tree, json!({"id": "row-a", "name": "row-a"}));
    base.create(
        &tree,
        json!({"id": "off", "name": "row-off", "disabled": true}),
    );
    base.settle_entry(&tree, "row-a");
    assert_eq!((a.get(), off.get()), (1, 0), "停用的行不启动");
    base.index
        .add(A_JS, ArtifactOwner::new("row-a", "v2", false));
    base.index
        .add(OFF_JS, ArtifactOwner::new("row-off", "v2", true));
    let _hmr = base.install_hmr(HmrConfig::default());

    // 1) 未归属的变更：warn 忽略。
    assert!(base.watch.emit_changed("/proj/other.js"));
    base.tick(100);
    assert_eq!(base.hmr_warns().len(), 1, "未归属：一条 warn");
    assert!(base.hmr_warns()[0].contains("unowned"));
    assert_eq!(base.events.last_batch().len(), 0);

    // 2) 不可替换（D-M3-09）：warn，不重载、不产生记录。
    assert!(base.watch.emit_changed(A_JS));
    base.tick(100);
    assert_eq!(a.get(), 1, "不可替换不重载");
    assert_eq!(base.hmr_warns().len(), 2, "不可替换：再一条 warn");
    assert!(base.hmr_warns()[1].contains("not replaceable"));
    assert_eq!(base.events.last_batch().len(), 0);

    // 3) entry 已停用（disposed）：warn 跳过，重载 0 次。
    assert!(base.watch.emit_changed(OFF_JS));
    base.tick(100);
    assert_eq!(off.get(), 0, "停用的行不重载");
    assert_eq!(base.hmr_warns().len(), 3, "停用行：再一条 warn");
    assert!(
        base.hmr_warns()[2].contains("disabled") && base.hmr_warns()[2].contains("off"),
        "warn 带 entry 与原因：{:?}",
        base.hmr_warns()
    );
    assert_eq!(base.events.last_batch().len(), 0);

    // 三个批次各发一次 hmr/reload（都空载荷），一共 0 条记录。
    assert_eq!(base.events.reloads.borrow().len(), 3);
    assert!(base.events.records().is_empty(), "重载 0 次");
}

/// 配置通道：配置文件改动走现成的 `Include::refresh()` 热重读，不产生重载记录（D-M3-10）。
#[test]
fn config_changes_refresh_the_include_and_produce_no_reload_record() {
    let base = Base::new();
    let _timer = base.install_timer();
    let store = Base::store();
    store.set_file("/proj/cordis.yaml", CORDIS_YAML_V1);
    let applies = Rc::new(Cell::new(0usize));
    base.resolver
        .register("row-a", counted_factory("row-a", applies.clone()));
    let (_loader_fiber, _loader, tree) = base.install_loader(store.clone());
    base.create(
        &tree,
        json!({"id": "main", "name": "cordis:include", "config": {"path": "./cordis.yaml"}}),
    );
    base.settle_entry(&tree, "main");
    base.settle_entry(&tree, "main:a");
    assert_eq!(applies.get(), 1, "include 里的行装了一次");
    let _hmr = base.install_hmr(HmrConfig::default());

    // 改配置文件：走配置通道。
    store.set_file("/proj/cordis.yaml", CORDIS_YAML_V2);
    assert!(base.watch.emit_changed("/proj/cordis.yaml"));
    base.tick(100);

    assert_eq!(
        base.events.changes.borrow().as_slice(),
        [PathBuf::from("/proj/cordis.yaml")],
        "hmr/change 照发（收敛结束后、分类之前）"
    );
    assert!(
        base.events.records().is_empty(),
        "配置通道不产生 ReloadRecord（D-M3-10）"
    );
    assert_eq!(base.events.reloads.borrow().len(), 1);
    assert!(base.events.last_batch().is_empty());
    assert_eq!(
        applies.get(),
        2,
        "Include::refresh() 重挂了改的那一条（M2 的语义）"
    );
    let entry = tree.resolve("main:a").expect("row");
    assert_eq!(entry.snapshot().phase(), EntryPhase::Active);
    assert_eq!(
        entry.options().config().map(|config| config.to_json()),
        Some(json!({"value": 2}))
    );
}

/// m2 的回归：批次里 panic（这里是归属表 `owners` 抛 panic）只丢那一批、记一条 `hmr` error，
/// worker 继续消费后面的窗口 —— 不会「表面 Active 却永久不重载」。
#[test]
fn a_panicking_batch_is_contained_and_the_next_window_still_reloads() {
    use cordis_plugin_hmr::{ArtifactIndex, HmrPlugin, WatchDriver};

    struct PanicOnceIndex {
        inner: Rc<cordis_plugin_hmr::StaticArtifactIndex>,
        panicked: Cell<bool>,
    }

    impl ArtifactIndex for PanicOnceIndex {
        fn owners(&self, path: &std::path::Path) -> Vec<ArtifactOwner> {
            if !self.panicked.replace(true) {
                panic!("artifact index exploded");
            }
            self.inner.owners(path)
        }
    }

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

    // 用会 panic 一次的归属表装 hmr。
    let panic_index: Rc<dyn ArtifactIndex> = Rc::new(PanicOnceIndex {
        inner: base.index.clone(),
        panicked: Cell::new(false),
    });
    let watch: Rc<dyn WatchDriver> = base.watch.clone();
    let hmr = base
        .root
        .plugin(HmrPlugin::new(watch, panic_index), HmrConfig::default())
        .expect("装 hmr 插件");
    base.driver.settle(&hmr).expect("hmr 插件激活");
    // 节点数恒为常数：debounce + worker + watch（批次**不**新建 effect 节点）。
    let labels: Vec<String> = hmr
        .effects()
        .iter()
        .map(|effect| effect.label().to_owned())
        .collect();
    assert_eq!(
        labels,
        vec![
            "timer.debounce".to_owned(),
            "hmr.batch".to_owned(),
            "hmr.watch".to_owned()
        ],
        "一条常驻 worker effect + debounce + watch"
    );

    // 第一批：owners 抛 panic → 只丢这一批（change 已发，reload 没发、没重载）。
    base.watch.emit_changed(B_JS);
    base.tick(100);
    assert_eq!(
        hmr.state(),
        cordis_core::FiberState::Active,
        "hmr 自己照常 Active"
    );
    assert_eq!(applies.get(), 1, "那一批没有重载");
    assert_eq!(
        base.events.changes.borrow().len(),
        1,
        "panic 之前已发 hmr/change"
    );
    assert_eq!(
        base.events.reloads.borrow().len(),
        0,
        "那一批死在发 hmr/reload 之前"
    );
    assert!(
        base.hmr_errors()
            .iter()
            .any(|text| text.contains("panicked")),
        "panic 收成一条 hmr error：{:?}",
        base.hmr_errors()
    );

    // 下一批：worker 还活着，照常重载（不是永久卡住）。
    base.watch.emit_changed(B_JS);
    base.tick(100);
    assert_eq!(applies.get(), 2, "下一个窗口照常重载");
    assert_eq!(base.events.reloads.borrow().len(), 1);
    let records = base.events.last_batch();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].outcome, ReloadStatus::Applied);
    assert_eq!(records[0].artifact.as_str(), "v2");
    assert_eq!(hmr.state(), cordis_core::FiberState::Active);
    // 跑了两批之后 effect 列表不变（节点数不随批次数增长）。
    let labels_after: Vec<String> = hmr
        .effects()
        .iter()
        .map(|effect| effect.label().to_owned())
        .collect();
    assert_eq!(
        labels_after, labels,
        "批次数不增加 effect 节点（m1 的回归）"
    );
}
