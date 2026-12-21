//! H3 行为项（方案 §10.1 的 H3 表）与 AC-09 / AC-10 的判定用例：失败回滚的两条路与构建错误展示。
//!
//! | 用例 | 判据 |
//! | --- | --- |
//! | h3_b1_artifact_failure_leaves_the_old_instance_alone | AC-09 一半：取产物失败 → 旧行装载次数不变、仍是 Active（旧实例从未被卸载） |
//! | h3_b2_missing_artifact_reports_and_keeps_old | 缺产物 → `Failed` + `hmr.artifact` 记账，旧实例不动、身份保持旧值 |
//! | h3_b3_activation_failure_restores_the_prior_plugin | AC-09 另一半：激活失败 → 装回旧插件后同名同配置的实例处于 Active（RolledBack） |
//! | h3_b3_restore_failure_reports_the_original_error | AC-10：装回也失败 → 报第一次的（`hmr.reload`）、第二次只 warn（`warnings` 一条）、entry 停在 Failed |
//! | h3_b4_location_is_reported_without_a_code_frame | 有 location 写进 `CordisError.details`（`file:line:col`）；没有就只 warn |

mod support;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use cordis_core::{ErrorCode, FiberState};
use cordis_loader::observer::EntryPhase;
use cordis_loader::tree::EntrySourceLocate;
use cordis_loader::yaml::SourceLocation;
use cordis_plugin_hmr::{ArtifactOwner, HmrConfig, ReloadStatus};
use serde_json::json;

use support::*;

const B_JS: &str = "/proj/rows/b.js";

/// H3-B1（**AC-09** 的一半）：取产物失败 → 旧行装载次数不变、仍是已激活（旧实例从未被卸载）。
#[test]
fn h3_b1_artifact_failure_leaves_the_old_instance_alone() {
    let base = Base::new();
    let _timer = base.install_timer();
    let (_loader_fiber, _loader, tree) = base.install_loader(Base::store());
    let good = Rc::new(Cell::new(0usize));
    base.resolver
        .register("row-b", counted_factory("row-b", good.clone()));
    base.create(&tree, json!({"id": "row-b", "name": "row-b"}));
    base.settle_entry(&tree, "row-b");
    let entry = tree.resolve("row-b").expect("row-b");
    let uid = entry.fiber().expect("fiber").uid();
    base.index
        .add(B_JS, ArtifactOwner::new("row-b", "v2", true));
    let _hmr = base.install_hmr(HmrConfig::default());

    // 取产物失败：解析器给不出这个 name（旧实例一个字段不动）。
    base.resolver.unregister("row-b");
    base.watch.emit_changed(B_JS);
    base.tick(100);

    assert_eq!(good.get(), 1, "旧实例从未被卸、也没有重装");
    assert_eq!(entry.fiber().expect("fiber").uid(), uid, "还是同一份 fiber");
    assert_eq!(entry.fiber().expect("fiber").state(), FiberState::Active);
    assert_eq!(entry.snapshot().phase(), EntryPhase::Active);
    let records = base.events.last_batch();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].outcome, ReloadStatus::Failed);
    let error = records[0].error.clone().expect("error");
    assert_eq!(error.code, ErrorCode::HmrArtifact);
    assert!(
        error.details.iter().any(|detail| detail.contains("row-b")),
        "hmr.artifact 带 name：{:?}",
        error.details
    );
    assert!(
        error.details.iter().any(|detail| detail.contains("v2")),
        "hmr.artifact 带产物 id：{:?}",
        error.details
    );
    assert!(records[0].warnings.is_empty());
    assert_eq!(
        records[0].artifact.as_str(),
        "v2",
        "没有更早的成功身份，记尝试的那一个"
    );
    assert_eq!(base.hmr_errors().len(), 1, "失败记一条 error");
}

/// H3-B2：缺产物 → `hmr.artifact` + `Failed` 记账，旧实例不动（身份保持上一次成功的那个）。
#[test]
fn h3_b2_missing_artifact_reports_and_keeps_old() {
    let base = Base::new();
    let _timer = base.install_timer();
    let (_loader_fiber, _loader, tree) = base.install_loader(Base::store());
    let good = Rc::new(Cell::new(0usize));
    base.resolver
        .register("row-b", counted_factory("row-b", good.clone()));
    base.create(&tree, json!({"id": "row-b", "name": "row-b"}));
    base.settle_entry(&tree, "row-b");
    base.index
        .add(B_JS, ArtifactOwner::new("row-b", "v1", true));
    let _hmr = base.install_hmr(HmrConfig::default());

    // 先成功应用 v1，记下此时的身份与实例。
    base.watch.emit_changed(B_JS);
    base.tick(100);
    assert_eq!(base.events.records().len(), 1);
    assert_eq!(base.events.records()[0].outcome, ReloadStatus::Applied);
    assert_eq!(good.get(), 2);
    let entry = tree.resolve("row-b").expect("row-b");
    let uid = entry.fiber().expect("fiber").uid();

    // v2 取不到产物：Failed + hmr.artifact，旧实例不动，身份保持 v1。
    base.index
        .set(B_JS, vec![ArtifactOwner::new("row-b", "v2", true)]);
    base.resolver.unregister("row-b");
    base.watch.emit_changed(B_JS);
    base.tick(100);
    let records = base.events.records();
    assert_eq!(records.len(), 2);
    let record = &records[1];
    assert_eq!(record.outcome, ReloadStatus::Failed);
    let error = record.error.clone().expect("error");
    assert_eq!(error.code, ErrorCode::HmrArtifact);
    assert_eq!(record.artifact.as_str(), "v1", "身份保持上一次成功的值");
    assert_eq!(good.get(), 2, "旧实例没被卸也没被重装");
    assert_eq!(entry.fiber().expect("fiber").uid(), uid, "还是同一份 fiber");
    assert_eq!(entry.fiber().expect("fiber").state(), FiberState::Active);
    assert_eq!(entry.snapshot().phase(), EntryPhase::Active);
    assert!(base
        .hmr_errors()
        .iter()
        .any(|text| text.contains("hmr.artifact")));
}

/// H3-B3（**AC-09** 的另一半）：激活失败 → 卸新 → 装回旧；同名同配置的实例处于 Active。
#[test]
fn h3_b3_activation_failure_restores_the_prior_plugin() {
    let base = Base::new();
    let _timer = base.install_timer();
    let (_loader_fiber, _loader, tree) = base.install_loader(Base::store());
    let good = Rc::new(Cell::new(0usize));
    let seen: Rc<RefCell<Vec<serde_json::Value>>> = Rc::new(RefCell::new(Vec::new()));
    base.resolver.register(
        "row-b",
        counted_seen_factory("row-b", good.clone(), seen.clone()),
    );
    base.create(
        &tree,
        json!({"id": "row-b", "name": "row-b", "config": {"title": "hello"}}),
    );
    base.settle_entry(&tree, "row-b");
    base.index
        .add(B_JS, ArtifactOwner::new("row-b", "v2", true));
    let _hmr = base.install_hmr(HmrConfig::default());

    // v2 成功应用一次（这是「上一次成功应用的产物」）。
    base.watch.emit_changed(B_JS);
    base.tick(100);
    assert_eq!(good.get(), 2, "v2 成功应用一次");
    assert_eq!(base.events.records()[0].outcome, ReloadStatus::Applied);
    assert_eq!(base.events.records()[0].artifact.as_str(), "v2");

    // v3：新产物激活失败 → 装回旧插件（用换产物前记下的旧工厂，不重新解析名字）。
    let bad = Rc::new(Cell::new(0usize));
    base.resolver.register(
        "row-b",
        failing_factory("row-b", bad.clone(), "activation broke"),
    );
    base.index
        .set(B_JS, vec![ArtifactOwner::new("row-b", "v3", true)]);
    base.watch.emit_changed(B_JS);
    base.tick(100);

    let records = base.events.records();
    assert_eq!(records.len(), 2);
    let record = &records[1];
    assert_eq!(record.outcome, ReloadStatus::RolledBack);
    let error = record.error.clone().expect("error");
    assert_eq!(
        error.code,
        ErrorCode::HmrReload,
        "第一次失败的原因是 hmr.reload"
    );
    assert!(
        error.details.iter().any(|detail| detail.contains("row-b")),
        "hmr.reload 带 entry id 与 name：{:?}",
        error.details
    );
    assert!(record.warnings.is_empty(), "装回成功：warnings 空");
    assert_eq!(record.artifact.as_str(), "v2", "失败的替换不更新身份");
    assert_eq!(bad.get(), 1, "坏产物装过一次");
    assert_eq!(good.get(), 3, "旧工厂装回一次（不重新解析名字）");

    // 树里不留半卸载状态：同名同配置的实例处于 Active。
    let entry = tree.resolve("row-b").expect("row-b");
    assert_eq!(entry.options().name(), Some("row-b"));
    assert_eq!(
        entry.options().config().map(|config| config.to_json()),
        Some(json!({"title": "hello"})),
        "装回的是同一份 config"
    );
    assert!(entry.fiber().is_some(), "树里不留半卸载状态");
    assert_eq!(entry.fiber().expect("fiber").state(), FiberState::Active);
    assert_eq!(entry.snapshot().phase(), EntryPhase::Active);
    assert_eq!(
        seen.borrow().last(),
        Some(&json!({"title": "hello"})),
        "装回的实例拿到的是同一份 config"
    );
}

/// H3-B3（**AC-10**）：装回也失败 → 报第一次的（`hmr.reload`）、第二次只 warn（`warnings` 一条）、entry 停在 Failed。
#[test]
fn h3_b3_restore_failure_reports_the_original_error() {
    let base = Base::new();
    let _timer = base.install_timer();
    let (_loader_fiber, _loader, tree) = base.install_loader(Base::store());
    let old = Rc::new(Cell::new(0usize));
    let bad = Rc::new(Cell::new(0usize));
    // 初始装配用「只成功一次」的旧工厂：第一次装得上，装回时失败。
    base.resolver.register(
        "row-b",
        flaky_factory("row-b", old.clone(), "old restore exploded"),
    );
    base.create(&tree, json!({"id": "row-b", "name": "row-b"}));
    base.settle_entry(&tree, "row-b");
    assert_eq!(old.get(), 1, "旧工厂第一次装上了");
    // 换产物：新产物激活失败（第一次失败）；装回旧工厂也失败（第二次失败）。
    base.resolver.register(
        "row-b",
        failing_factory("row-b", bad.clone(), "first failure"),
    );
    base.index
        .add(B_JS, ArtifactOwner::new("row-b", "v2", true));
    let _hmr = base.install_hmr(HmrConfig::default());
    base.watch.emit_changed(B_JS);
    base.tick(100);

    let records = base.events.records();
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record.outcome, ReloadStatus::RestoreFailed);
    let error = record.error.clone().expect("error");
    assert_eq!(
        error.code,
        ErrorCode::HmrReload,
        "报告的错误是第一次的（hmr.reload）"
    );
    let rendered = error.to_string();
    assert!(
        rendered.contains("first failure"),
        "第一次失败的原因：{rendered}"
    );
    assert!(
        !rendered.contains("old restore exploded"),
        "第二次失败不进 error：{rendered}"
    );
    assert_eq!(record.warnings.len(), 1, "第二次失败只作为告警一条");
    assert!(
        record.warnings[0].contains("old restore exploded"),
        "告警带二次失败的原因：{:?}",
        record.warnings
    );
    assert_eq!(bad.get(), 1);
    assert_eq!(old.get(), 2, "装回旧工厂失败的那一次");
    // 该 entry 停在 Failed（树里不留半卸载状态）。
    let entry = tree.resolve("row-b").expect("row-b");
    assert_eq!(entry.snapshot().phase(), EntryPhase::Failed);
    assert!(entry.fiber().is_some(), "树里不留半卸载状态");
    assert_eq!(entry.fiber().expect("fiber").state(), FiberState::Failed);
    assert_eq!(
        record.artifact.as_str(),
        "v2",
        "失败身份不更新（没有更早的成功身份，记尝试的那一个）"
    );
}

/// H3-B4：错误有 location 就写进 `CordisError.details`（`file:line:col`），没有就只 warn（不引 esbuild / 码框）。
#[test]
fn h3_b4_location_is_reported_without_a_code_frame() {
    let base = Base::new();
    let _timer = base.install_timer();
    let (_loader_fiber, _loader, tree) = base.install_loader(Base::store());
    // entry 源位置接缝：只有 with-loc 这条有位置。
    let locate: EntrySourceLocate = Rc::new(|id: &str| {
        if id == "with-loc" {
            Some(SourceLocation {
                filename: "/proj/cordis.yaml".to_owned(),
                line: 7,
                column: 3,
            })
        } else {
            None
        }
    });
    tree.set_entry_source(Some(locate));
    let good_a = Rc::new(Cell::new(0usize));
    let good_b = Rc::new(Cell::new(0usize));
    base.resolver
        .register("row-a", counted_factory("row-a", good_a.clone()));
    base.resolver
        .register("row-b", counted_factory("row-b", good_b.clone()));
    base.create(&tree, json!({"id": "with-loc", "name": "row-a"}));
    base.create(&tree, json!({"id": "no-loc", "name": "row-b"}));
    base.settle_entry(&tree, "with-loc");
    base.settle_entry(&tree, "no-loc");
    base.index
        .add("/proj/rows/a.js", ArtifactOwner::new("row-a", "v2", true));
    base.index
        .add("/proj/rows/b.js", ArtifactOwner::new("row-b", "v2", true));
    let _hmr = base.install_hmr(HmrConfig::default());
    // 换产物：两条都激活失败（装回旧的成功）。
    base.resolver.register(
        "row-a",
        failing_factory("row-a", Rc::new(Cell::new(0)), "new a broke"),
    );
    base.resolver.register(
        "row-b",
        failing_factory("row-b", Rc::new(Cell::new(0)), "new b broke"),
    );

    // 有位置的那条：details 含 file:line:col。
    base.watch.emit_changed("/proj/rows/a.js");
    base.tick(100);
    let records = base.events.records();
    let record = records.last().expect("record");
    assert_eq!(record.outcome, ReloadStatus::RolledBack);
    let error = record.error.clone().expect("error");
    assert!(
        error
            .details
            .iter()
            .any(|detail| detail.contains("/proj/cordis.yaml:7:3")),
        "details 含 file:line:col：{:?}",
        error.details
    );

    // 没位置的那条：details 里没有 location，只 warn。
    base.watch.emit_changed("/proj/rows/b.js");
    base.tick(100);
    let records = base.events.records();
    let record = records.last().expect("record");
    assert_eq!(record.outcome, ReloadStatus::RolledBack);
    let error = record.error.clone().expect("error");
    assert!(
        !error
            .details
            .iter()
            .any(|detail| detail.contains("location=")),
        "没有位置就不写 location：{:?}",
        error.details
    );
    assert!(
        base.hmr_warns()
            .iter()
            .any(|text| text.contains("no source location")),
        "只 warn：{:?}",
        base.hmr_warns()
    );
}

/// M1 的回归（§6.5 / §8.4）：**重装前该 entry 已是 `Failed`** 时取不到产物仍走路径 A —— `Failed` +
/// `hmr.artifact`，不是 `hmr.reload` + `RestoreFailed`（也不多一条 `restore failed` 告警）。
///
/// 两条前置状态各判一次：① 首装就失败的行（没 fiber、观察态 `Failed`）；② `RestoreFailed` 之后
/// （装回也失败、观察态 `Failed`）。
#[test]
fn h3_artifact_failure_on_a_failed_entry_reports_hmr_artifact() {
    // ① 首装就失败的行：解析器里没有这个 name，entry 建出来了但没 fiber。
    let base = Base::new();
    let _timer = base.install_timer();
    let (_loader_fiber, _loader, tree) = base.install_loader(Base::store());
    base.create(&tree, json!({"id": "orphan", "name": "row-x"}));
    let orphan = tree.resolve("orphan").expect("orphan");
    assert!(orphan.fiber().is_none(), "首装失败的行没有 fiber");
    assert_eq!(orphan.snapshot().phase(), EntryPhase::Failed);
    base.index
        .add("/proj/rows/x.js", ArtifactOwner::new("row-x", "v2", true));
    let _hmr = base.install_hmr(HmrConfig::default());
    base.watch.emit_changed("/proj/rows/x.js");
    base.tick(100);

    let records = base.events.records();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].outcome, ReloadStatus::Failed);
    let error = records[0].error.clone().expect("error");
    assert_eq!(
        error.code,
        ErrorCode::HmrArtifact,
        "取不到产物走路径 A（不是 hmr.reload + RestoreFailed）"
    );
    assert!(records[0].warnings.is_empty(), "不试装回：没有二次失败告警");
    assert_eq!(
        records[0].artifact.as_str(),
        "v2",
        "没有更早的成功身份时记尝试的那一个"
    );
    assert!(
        base.hmr_warns()
            .iter()
            .all(|text| !text.contains("restore failed")),
        "首装失败的行不再多一条 restore failed 告警：{:?}",
        base.hmr_warns()
    );
    assert_eq!(orphan.snapshot().phase(), EntryPhase::Failed);
    assert!(orphan.fiber().is_none(), "旧现场一个字段都没动");

    // ② RestoreFailed 之后：entry 也是 Failed，这时再取不到产物仍走路径 A。
    let base = Base::new();
    let _timer = base.install_timer();
    let (_loader_fiber, _loader, tree) = base.install_loader(Base::store());
    let old = Rc::new(Cell::new(0usize));
    let bad = Rc::new(Cell::new(0usize));
    base.resolver.register(
        "row-b",
        flaky_factory("row-b", old.clone(), "old restore exploded"),
    );
    base.create(&tree, json!({"id": "row-b", "name": "row-b"}));
    base.settle_entry(&tree, "row-b");
    base.resolver.register(
        "row-b",
        failing_factory("row-b", bad.clone(), "first failure"),
    );
    base.index
        .add(B_JS, ArtifactOwner::new("row-b", "v2", true));
    let _hmr = base.install_hmr(HmrConfig::default());
    base.watch.emit_changed(B_JS);
    base.tick(100);
    assert_eq!(
        base.events.records()[0].outcome,
        ReloadStatus::RestoreFailed
    );
    let restore_warns = base
        .hmr_warns()
        .iter()
        .filter(|text| text.contains("restore failed"))
        .count();
    assert_eq!(restore_warns, 1, "装回失败告警只有第一条那次");
    let entry = tree.resolve("row-b").expect("row-b");
    assert_eq!(entry.snapshot().phase(), EntryPhase::Failed);

    // 产物再也取不到（解析器里没这个 name）：路径 A。
    base.resolver.unregister("row-b");
    base.index
        .set(B_JS, vec![ArtifactOwner::new("row-b", "v3", true)]);
    base.watch.emit_changed(B_JS);
    base.tick(100);
    let records = base.events.records();
    assert_eq!(records.len(), 2);
    let record = &records[1];
    assert_eq!(record.outcome, ReloadStatus::Failed);
    let error = record.error.clone().expect("error");
    assert_eq!(error.code, ErrorCode::HmrArtifact, "仍是 hmr.artifact");
    assert!(record.warnings.is_empty(), "不再试装回（没有第二次失败）");
    assert_eq!(
        record.artifact.as_str(),
        "v3",
        "没有更早的成功身份时记尝试的那一个"
    );
    assert_eq!(
        base.hmr_warns()
            .iter()
            .filter(|text| text.contains("restore failed"))
            .count(),
        1,
        "没有多出 restore failed 告警：{:?}",
        base.hmr_warns()
    );
    assert_eq!(entry.snapshot().phase(), EntryPhase::Failed);
}

/// N1 的回归：产物探测用 **entry 自己所属的那棵树**（include 子树里的行按自己的 base 解析相对 /
/// 作用域敏感的名字）。这里子树 row 的 name 是相对 specifier，只登记了按子树 base 解析出的绝对名；
/// 拿根树探会得到 `ModuleNotFound` 而误走路径 A（永不重载 + 假 `hmr.artifact`）。
#[test]
fn include_subtree_entry_resolves_its_artifact_against_its_own_tree() {
    const ROWS_YAML: &str = "- id: row\n  name: ./local-plugin\n  config:\n    value: 1\n";
    const ROWS_JS: &str = "/proj/sub/rows.js";

    let base = Base::new();
    let _timer = base.install_timer();
    let store = Base::store();
    store.set_file("/proj/sub/rows.yaml", ROWS_YAML);
    let applies = Rc::new(Cell::new(0usize));
    // 只登记按 **子树 base（/proj/sub/rows.yaml）** 解析出的绝对名；根 base 解析出的
    // /proj/local-plugin 故意不登记 —— 用根树探的话这一行会被判成取不到产物。
    base.resolver.register(
        "/proj/sub/local-plugin",
        counted_factory("./local-plugin", applies.clone()),
    );
    let (_loader_fiber, _loader, tree) = base.install_loader(store);
    base.create(
        &tree,
        json!({"id": "main", "name": "cordis:include", "config": {"path": "./sub/rows.yaml"}}),
    );
    base.settle_entry(&tree, "main");
    base.settle_entry(&tree, "main:row");
    assert_eq!(applies.get(), 1, "include 子树里的行按自己的 base 装了一次");
    let entry = tree.resolve("main:row").expect("main:row");
    assert_eq!(entry.options().name(), Some("./local-plugin"));
    assert_eq!(entry.snapshot().name(), "./local-plugin");

    base.index
        .add(ROWS_JS, ArtifactOwner::new("./local-plugin", "v2", true));
    let _hmr = base.install_hmr(HmrConfig::default());
    base.watch.emit_changed(ROWS_JS);
    base.tick(100);

    assert_eq!(
        applies.get(),
        2,
        "子树里的行照常重载（不是误走路径 A 的 0 次）"
    );
    let records = base.events.last_batch();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].entry_id, "main:row");
    assert_eq!(records[0].name, "./local-plugin");
    assert_eq!(records[0].outcome, ReloadStatus::Applied);
    assert_eq!(records[0].artifact.as_str(), "v2");
    assert_eq!(
        tree.resolve("main:row")
            .expect("main:row")
            .snapshot()
            .phase(),
        EntryPhase::Active
    );
    assert!(
        base.hmr_errors().is_empty(),
        "没有假的 hmr.artifact / hmr.reload：{:?}",
        base.hmr_errors()
    );
}
