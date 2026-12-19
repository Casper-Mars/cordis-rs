//! Include 的 journal 数据模型与三向对账（S-FS-02；设计 §8.3 第 5 步 / §10.1；L3 / L6）。
//!
//! 上游 vendor/include/src/journal.ts 的 record / mergeRecords / merge / restore / reconcile /
//! applyJournal / diffOptions 与 scripts/cordis-include-journal.spec.ts 的映射：
//!
//! - it.each(['refresh-first', 'update-first']) merges independent file and runtime edits →
//!   本段覆盖数据面：merge_records 后到覆盖先到、reconcile 对「文件与内存改了不同键」不冲突并保留
//!   （tests: merge_records_*、reconcile_keeps_edits_the_file_left_alone_or_agrees_with）；refresh /
//!   update 的编排与 flush 归第 3 段；
//! - lets the file win a conflicting config edit and reports the conflict → reconcile 的键冲突 +
//!   report_conflicts 的 error 日志（reconcile_lets_the_file_win_a_conflicting_key_and_reports_it）；
//! - retains unsaved edits across a missing or invalid file and clears failure after recovery →
//!   写失败保留 / flush 归第 3 段；本段覆盖 restore 的批合回数据面（restore_*）；
//! - routes patch-owned fields and inserted rows into the parent file → route_journal 归 patch 卡
//!   （S-PATCH-04 已覆）；本段覆盖 apply_journal 叠加面与它和 route_journal 的等价性，写回归第 3 段；
//! - retains read-only file changes until a writable retry succeeds → 写回 / 重试归第 3 段；
//! - preserves file text on file-driven removal and drains runtime edits before shutdown →
//!   文件删条目的对账面由 reconcile 的 Remove 分支覆盖（reconcile_remove_records_follow_the_file）；
//!   preserve 文件文本 / stop / drain 归第 3 段；
//! - keeps persisted runtime edits when the Include config changes → 第 3 段；
//! - keeps generated ids and fibers for anonymous file and inserted rows across updates → 匿名 id
//!   复用归第 1 段（tests/include.rs 已覆）；写回 / flush 归第 3 段；
//! - persists a row moved into the Include from another tree as a complete creation → 跨树移动的
//!   记录形状（created: true + 整份 changes）由 record 的 create 分支覆盖（record_*）；跨树移动本身
//!   归 entry tree 卡（S-LD-03 已覆）；
//! - rejects a cross-tree move onto an id the destination already holds → entry tree 卡已做
//!   （tests/tree.rs::cross_tree_move_onto_an_occupied_id_leaves_both_trees_unchanged）；
//! - transfers the members of a group moved into the Include → entry tree 卡已做
//!   （tests/tree.rs 的跨树移动用例）。

use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::pin::pin;
use std::rc::Rc;
use std::task::{Context as TaskContext, Poll, Waker};

use cordis_core::{Context, CordisError, LocalBoxFuture, LogLevel, LogRecord, LogSink, Plugin};
use cordis_loader::entry::EntryOptions;
use cordis_loader::include::journal::{
    apply_journal, conflict_message, diff_options, merge, merge_records, reconcile, record,
    report_conflicts, restore, Conflict,
};
use cordis_loader::patch::{
    flatten_meta, no_warn, route_journal, EntryParent, FlatMeta, Journal, JournalChanges,
    JournalRecord, PatchOptions, Warn,
};
use cordis_loader::resolve::{plugin_factory, StaticResolver};
use cordis_loader::tree::{EntryChange, EntryCommit, EntryGroup, EntryTree, TargetGroup, TreeDeps};
use cordis_loader::value::ConfigValue;
use serde_json::{json, Value};

fn opts(value: Value) -> EntryOptions {
    EntryOptions::from_json(&value)
}

fn entries(value: Value) -> Vec<EntryOptions> {
    value
        .as_array()
        .expect("entry list")
        .iter()
        .map(EntryOptions::from_json)
        .collect()
}

fn rows(data: &[EntryOptions]) -> Value {
    Value::Array(
        data.iter()
            .map(|entry| entry.value().to_json())
            .collect::<Vec<_>>(),
    )
}

fn block_on<F: Future>(future: F) -> F::Output {
    let waker = Waker::noop();
    let mut task = TaskContext::from_waker(waker);
    let mut future = pin!(future);
    for _ in 0..200_000 {
        if let Poll::Ready(value) = future.as_mut().poll(&mut task) {
            return value;
        }
    }
    panic!("future did not settle within 200000 polls");
}

struct ExamplePlugin;

impl Plugin for ExamplePlugin {
    type Config = Value;

    fn name(&self) -> &str {
        "example"
    }

    fn apply(
        self: Rc<Self>,
        _ctx: Context,
        _config: Value,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async { Ok(()) })
    }
}

fn resolver() -> Rc<StaticResolver> {
    let resolver = Rc::new(StaticResolver::new(|_dir: &Path| false));
    resolver.register("example", plugin_factory(|| ExamplePlugin));
    resolver
}

fn recording_tree() -> (EntryTree, Rc<RefCell<Vec<EntryChange>>>) {
    let changes = Rc::new(RefCell::new(Vec::new()));
    let sink_changes = changes.clone();
    let sink: Rc<dyn EntryCommit> =
        Rc::new(move |change: &EntryChange| sink_changes.borrow_mut().push(change.clone()));
    let tree = EntryTree::with_commit(
        Context::root(),
        TreeDeps::new(resolver(), "/proj/cordis.json"),
        sink,
    )
    .expect("tree");
    (tree, changes)
}

/// 变更后的组归属（根组是 EntryParent::Root，其它是那个 group 条目的 id；对齐上游 commit 的
/// parent = change.group === root ? null : entry.options.id）。
fn parent_of(tree: &EntryTree, change: &EntryChange) -> EntryParent {
    if change.group == tree.root() {
        EntryParent::Root
    } else {
        EntryParent::Group(
            change
                .group
                .owner_entry()
                .expect("group owner")
                .options()
                .id()
                .expect("group id")
                .to_owned(),
        )
    }
}

fn value(number: i64) -> ConfigValue {
    ConfigValue::from_json(&json!({"value": number}))
}

type Warnings = Rc<RefCell<Vec<(String, Vec<String>)>>>;

fn recorder(records: Warnings) -> Warn {
    Rc::new(move |message: &str, fields: &[&str]| {
        records.borrow_mut().push((
            message.to_owned(),
            fields.iter().map(|field| (*field).to_owned()).collect(),
        ));
    })
}

struct RecordingSink {
    records: Rc<RefCell<Vec<LogRecord>>>,
}

impl LogSink for RecordingSink {
    fn log(&self, record: &LogRecord) {
        self.records.borrow_mut().push(record.clone());
    }
}

/// 从真实的树侧变更喂进 journal（上游 Include.commit 的 record(journal, change, parent)）：
/// 新建 / 更新 / 搬父组 / 删除的形态与 created 语义；创建后立即删不留痕。
#[test]
fn record_turns_tree_changes_into_creates_updates_moves_and_removes() {
    let (tree, changes) = recording_tree();
    let mut journal = Journal::new();

    // 新建（根）：created=true + 整份快照（去掉 id），parent=Root，position=0。
    let id = block_on(tree.create(
        opts(json!({"id": "a", "name": "example", "config": {"value": 1}})),
        None,
        None,
    ))
    .expect("create a");
    assert_eq!(id, "a");
    let change = changes.borrow()[0].clone();
    assert_eq!(change.legacy, None);
    record(&mut journal, &change, parent_of(&tree, &change));
    assert_eq!(
        journal.get("a"),
        Some(&JournalRecord::Upsert {
            created: true,
            parent: Some(EntryParent::Root),
            position: 0,
            changes: vec![
                ("config".to_owned(), Some(value(1))),
                ("name".to_owned(), Some(ConfigValue::str("example"))),
            ],
        })
    );

    // 原地改配置：同 id 合并 —— created 沿用 true，parent 沿用 Root（这次没搬），changes 覆盖。
    changes.borrow_mut().clear();
    block_on(tree.update("a", opts(json!({"config": {"value": 2}})), None, None))
        .expect("update a");
    let change = changes.borrow()[0].clone();
    assert_eq!(change.from, None);
    record(&mut journal, &change, parent_of(&tree, &change));
    assert_eq!(
        journal.get("a"),
        Some(&JournalRecord::Upsert {
            created: true,
            parent: Some(EntryParent::Root),
            position: 0,
            changes: vec![
                ("config".to_owned(), Some(value(2))),
                ("name".to_owned(), Some(ConfigValue::str("example"))),
            ],
        })
    );

    // 建一个组：journal 按首次插入序追加在 a 后面。
    changes.borrow_mut().clear();
    block_on(tree.create(
        opts(json!({"id": "g", "name": "example", "group": true, "config": []})),
        None,
        None,
    ))
    .expect("create g");
    let change = changes.borrow()[0].clone();
    record(&mut journal, &change, parent_of(&tree, &change));
    assert!(matches!(
        journal.get("g"),
        Some(JournalRecord::Upsert {
            created: true,
            parent: Some(EntryParent::Root),
            position: 1,
            ..
        })
    ));
    assert_eq!(
        journal.iter().map(|(id, _)| id).collect::<Vec<_>>(),
        vec!["a", "g"]
    );

    // 同树搬进组 + 改配置：parent 取新的（Some(Group("g"))），position 是新组里的下标。
    // 组句柄按 dsh Group 载体的挂载点建（EntryGroup::new 把 subgroup 挂到 g 上）。
    let g_entry = tree.resolve("g").expect("group entry");
    let _group = EntryGroup::new(g_entry.ctx(), &tree);
    changes.borrow_mut().clear();
    block_on(tree.update(
        "a",
        opts(json!({"config": {"value": 3}})),
        Some(TargetGroup::Entry("g")),
        None,
    ))
    .expect("move a into g");
    let change = changes.borrow()[0].clone();
    assert_eq!(change.from.as_ref(), Some(&tree.root()));
    record(&mut journal, &change, parent_of(&tree, &change));
    assert_eq!(
        journal.get("a"),
        Some(&JournalRecord::Upsert {
            created: true,
            parent: Some(EntryParent::Group("g".to_owned())),
            position: 0,
            changes: vec![
                ("config".to_owned(), Some(value(3))),
                ("name".to_owned(), Some(ConfigValue::str("example"))),
            ],
        })
    );

    // 创建后立即删（还没落盘）：create + remove 抵消，journal 里不留痕。
    changes.borrow_mut().clear();
    block_on(tree.remove("a")).expect("remove a");
    let change = changes.borrow()[0].clone();
    assert_eq!(change.options, None);
    record(&mut journal, &change, parent_of(&tree, &change));
    assert!(journal.get("a").is_none());
    assert_eq!(
        journal.iter().map(|(id, _)| id).collect::<Vec<_>>(),
        vec!["g"]
    );

    // 再建再删也一样不留痕（哪怕 id 已经分到过）。
    changes.borrow_mut().clear();
    block_on(tree.create(opts(json!({"id": "b", "name": "example"})), None, None))
        .expect("create b");
    let change = changes.borrow()[0].clone();
    record(&mut journal, &change, parent_of(&tree, &change));
    assert!(journal.get("b").is_some());
    changes.borrow_mut().clear();
    block_on(tree.remove("b")).expect("remove b");
    let change = changes.borrow()[0].clone();
    record(&mut journal, &change, parent_of(&tree, &change));
    assert!(journal.get("b").is_none());
    assert_eq!(journal.len(), 1);
}

/// 已有条目（legacy 有、journal 里还没记录）的更新是 created=false 的逐键 delta，删除进 journal
/// 是 Remove（只有 created 的 upsert 才会被 remove 抵消）。
#[test]
fn record_marks_updates_of_existing_entries_as_not_created_and_keeps_removes() {
    let (tree, changes) = recording_tree();
    block_on(tree.create(
        opts(json!({"id": "h", "name": "example", "config": {"value": 1}, "disabled": true})),
        None,
        None,
    ))
    .expect("create h");

    let mut journal = Journal::new();
    changes.borrow_mut().clear();
    block_on(tree.update("h", opts(json!({"config": {"value": 2}})), None, None))
        .expect("update h");
    let change = changes.borrow()[0].clone();
    record(&mut journal, &change, parent_of(&tree, &change));
    // 只记改过的键（config）；name 没变不进 changes。
    assert_eq!(
        journal.get("h"),
        Some(&JournalRecord::Upsert {
            created: false,
            parent: None,
            position: 0,
            changes: vec![("config".to_owned(), Some(value(2)))],
        })
    );

    changes.borrow_mut().clear();
    block_on(tree.remove("h")).expect("remove h");
    let change = changes.borrow()[0].clone();
    record(&mut journal, &change, parent_of(&tree, &change));
    assert_eq!(journal.get("h"), Some(&JournalRecord::Remove));
}

/// diffOptions：跳过 id、值没变的键不记、旧有而新无的键记成删键（None）。
#[test]
fn diff_options_skips_id_and_unchanged_keys_and_marks_removed_keys() {
    let legacy = opts(json!({
        "id": "a",
        "name": "example",
        "config": {"value": 1},
        "disabled": true,
        "keep": 1,
    }));
    let options = opts(json!({
        "id": "a",
        "name": "example",
        "config": {"value": 2},
        "extra": "new",
    }));
    assert_eq!(
        diff_options(&legacy, &options),
        vec![
            ("config".to_owned(), Some(value(2))),
            ("disabled".to_owned(), None),
            ("keep".to_owned(), None),
            ("extra".to_owned(), Some(ConfigValue::str("new"))),
        ]
    );
}

fn upsert(
    created: bool,
    parent: Option<EntryParent>,
    position: usize,
    changes: JournalChanges,
) -> JournalRecord {
    JournalRecord::Upsert {
        created,
        parent,
        position,
        changes,
    }
}

/// mergeRecords：后到的覆盖先到的；created 沿用旧的；parent / position 只有新记录带 parent 时
/// 取新值；changes 逐键覆盖（None 也覆盖）；键序旧的在前、新的追加。
#[test]
fn merge_records_later_wins_and_keeps_created_and_relocation_rules() {
    let older = upsert(
        true,
        Some(EntryParent::Group("g".to_owned())),
        2,
        vec![
            ("config".to_owned(), Some(value(1))),
            ("disabled".to_owned(), Some(ConfigValue::Bool(true))),
        ],
    );

    // 没有旧记录 → 直接用新的。
    let fresh = upsert(
        true,
        Some(EntryParent::Root),
        0,
        vec![("name".to_owned(), Some(ConfigValue::str("example")))],
    );
    assert_eq!(merge_records(None, fresh.clone()), Some(fresh));

    // 两条 upsert、新记录没带 parent：created / parent / position 沿用旧的，changes 逐键覆盖。
    let newer = upsert(
        false,
        None,
        9,
        vec![
            ("config".to_owned(), Some(value(2))),
            ("name".to_owned(), Some(ConfigValue::str("example"))),
        ],
    );
    assert_eq!(
        merge_records(Some(&older), newer),
        Some(upsert(
            true,
            Some(EntryParent::Group("g".to_owned())),
            2,
            vec![
                ("config".to_owned(), Some(value(2))),
                ("disabled".to_owned(), Some(ConfigValue::Bool(true))),
                ("name".to_owned(), Some(ConfigValue::str("example"))),
            ],
        ))
    );

    // 新记录带 parent（树搬了它）：parent / position 取新的；删键（None）覆盖旧值。
    let relocated = upsert(
        false,
        Some(EntryParent::Root),
        0,
        vec![("disabled".to_owned(), None)],
    );
    assert_eq!(
        merge_records(Some(&older), relocated),
        Some(upsert(
            true,
            Some(EntryParent::Root),
            0,
            vec![
                ("config".to_owned(), Some(value(1))),
                ("disabled".to_owned(), None),
            ],
        ))
    );
}

/// 创建后立即删的条目不留痕；已存在的条目（created=false）被删就是 Remove；先删后建 created=false。
#[test]
fn merge_records_cancels_created_then_removed_and_downgrades_rebuilt_entries() {
    let created = upsert(
        true,
        Some(EntryParent::Root),
        0,
        vec![("name".to_owned(), Some(ConfigValue::str("example")))],
    );
    // created 的 upsert + remove → 抵消（None），journal 里不出现这条。
    assert_eq!(merge_records(Some(&created), JournalRecord::Remove), None);

    // 已存在的条目（created=false）被删 → Remove。
    let updated = upsert(false, None, 0, vec![]);
    assert_eq!(
        merge_records(Some(&updated), JournalRecord::Remove),
        Some(JournalRecord::Remove)
    );
    // 两次 Remove 还是 Remove。
    assert_eq!(
        merge_records(Some(&JournalRecord::Remove), JournalRecord::Remove),
        Some(JournalRecord::Remove)
    );
    // 先删后建：新记录内容保留，created 一律 false。
    let rebuilt = upsert(
        true,
        Some(EntryParent::Root),
        1,
        vec![("name".to_owned(), Some(ConfigValue::str("example")))],
    );
    assert_eq!(
        merge_records(Some(&JournalRecord::Remove), rebuilt.clone()),
        Some(upsert(
            false,
            Some(EntryParent::Root),
            1,
            vec![("name".to_owned(), Some(ConfigValue::str("example")))],
        ))
    );

    // merge 走同一套规则：同 id 一条、空结果整条删、位置保留。
    let mut journal = Journal::new();
    merge(&mut journal, "a", created.clone());
    merge(&mut journal, "b", JournalRecord::Remove);
    assert_eq!(
        journal.iter().map(|(id, _)| id).collect::<Vec<_>>(),
        vec!["a", "b"]
    );
    // create + remove 抵消：不进 journal。
    let mut cancelled = Journal::new();
    merge(&mut cancelled, "x", created.clone());
    merge(&mut cancelled, "x", JournalRecord::Remove);
    assert!(cancelled.is_empty());
    // 原位替换保留首次插入序。
    merge(
        &mut journal,
        "a",
        upsert(false, None, 3, vec![("config".to_owned(), Some(value(5)))]),
    );
    assert_eq!(
        journal.iter().map(|(id, _)| id).collect::<Vec<_>>(),
        vec!["a", "b"]
    );
    assert_eq!(
        journal.get("a"),
        Some(&upsert(
            true,
            Some(EntryParent::Root),
            0,
            vec![
                ("name".to_owned(), Some(ConfigValue::str("example"))),
                ("config".to_owned(), Some(value(5))),
            ],
        ))
    );
}

/// restore：取出的批（旧）与新到的改动（新）合回 journal —— 后到的赢、批的次序在前、批与新改动
/// 都不丢、create + remove 照样抵消。
#[test]
fn restore_merges_new_changes_into_the_taken_batch_without_losing_edits() {
    let mut batch = Journal::new();
    merge(
        &mut batch,
        "a",
        upsert(
            true,
            Some(EntryParent::Root),
            0,
            vec![("config".to_owned(), Some(value(1)))],
        ),
    );
    merge(&mut batch, "b", JournalRecord::Remove);
    merge(
        &mut batch,
        "c",
        upsert(
            true,
            Some(EntryParent::Root),
            2,
            vec![("name".to_owned(), Some(ConfigValue::str("example")))],
        ),
    );

    // 取批之后新到的改动：a 又改了 config 与 disabled；c 被删掉；d 新建。
    let mut journal = Journal::new();
    merge(
        &mut journal,
        "a",
        upsert(
            false,
            None,
            1,
            vec![
                ("config".to_owned(), Some(value(2))),
                ("disabled".to_owned(), Some(ConfigValue::Bool(true))),
            ],
        ),
    );
    merge(&mut journal, "c", JournalRecord::Remove);
    merge(
        &mut journal,
        "d",
        upsert(
            true,
            Some(EntryParent::Root),
            0,
            vec![("name".to_owned(), Some(ConfigValue::str("example")))],
        ),
    );

    restore(&mut journal, batch);

    // 批的次序在前（c 被抵消），新到的 d 追加在后；批与新改动都还在。
    assert_eq!(
        journal.iter().map(|(id, _)| id).collect::<Vec<_>>(),
        vec!["a", "b", "d"]
    );
    assert_eq!(
        journal.get("a"),
        Some(&upsert(
            true,
            Some(EntryParent::Root),
            0,
            vec![
                ("config".to_owned(), Some(value(2))),
                ("disabled".to_owned(), Some(ConfigValue::Bool(true))),
            ],
        ))
    );
    assert_eq!(journal.get("b"), Some(&JournalRecord::Remove));
    assert!(journal.get("c").is_none());
    assert!(matches!(
        journal.get("d"),
        Some(JournalRecord::Upsert {
            created: true,
            parent: Some(EntryParent::Root),
            ..
        })
    ));
}

/// reconcile 的键冲突：文件赢 —— 冲突键从 journal 删掉、其余改动保留；每个冲突记一条
/// config conflict in <file>: entry <id> <reason>; file wins 的 loader error 日志。
#[test]
fn reconcile_lets_the_file_win_a_conflicting_key_and_reports_it() {
    let mut journal = Journal::new();
    merge(
        &mut journal,
        "a",
        upsert(
            false,
            None,
            0,
            vec![
                ("config".to_owned(), Some(value(2))),
                ("disabled".to_owned(), Some(ConfigValue::Bool(true))),
            ],
        ),
    );
    let base = flatten_meta(&entries(json!([
        {"id": "a", "name": "example", "config": {"value": 1}}
    ])));
    let theirs = flatten_meta(&entries(json!([
        {"id": "a", "name": "example", "config": {"value": 3}}
    ])));

    let conflicts = reconcile(&mut journal, &base, &theirs, &|_, _| true);
    assert_eq!(
        conflicts,
        vec![Conflict {
            id: "a".to_owned(),
            reason: "key \"config\" modified both in file and at runtime".to_owned(),
        }]
    );
    // 冲突键从 journal 删掉；没冲突的改动保留。
    assert_eq!(
        journal.get("a"),
        Some(&upsert(
            false,
            None,
            0,
            vec![("disabled".to_owned(), Some(ConfigValue::Bool(true)))],
        ))
    );

    // error 日志文案（loader 门面；结构化字段 file / entry 渲染进文案）。
    let ctx = Context::root();
    let records = Rc::new(RefCell::new(Vec::new()));
    ctx.install_log_sink(Rc::new(RecordingSink {
        records: records.clone(),
    }));
    report_conflicts(&ctx, "/proj/root.json", &conflicts);
    let records = records.borrow();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].level, LogLevel::Error);
    assert_eq!(records[0].name, "loader");
    assert_eq!(
        records[0].message,
        "config conflict in /proj/root.json: entry a key \"config\" modified both in file and at runtime; file wins"
    );
    assert_eq!(
        conflict_message("/proj/root.json", &conflicts[0]),
        records[0].message
    );
}

/// 冲突项空了就整条删（journal 项空了就整条删，D-M2-22）。
#[test]
fn reconcile_drops_a_record_whose_last_change_conflicts() {
    let mut journal = Journal::new();
    merge(
        &mut journal,
        "a",
        upsert(false, None, 0, vec![("config".to_owned(), Some(value(2)))]),
    );
    let base = flatten_meta(&entries(json!([
        {"id": "a", "name": "example", "config": {"value": 1}}
    ])));
    let theirs = flatten_meta(&entries(json!([
        {"id": "a", "name": "example", "config": {"value": 3}}
    ])));
    let conflicts = reconcile(&mut journal, &base, &theirs, &|_, _| true);
    assert_eq!(conflicts.len(), 1);
    assert!(journal.is_empty());
}

/// 没冲突的 journal 改动保留：文件没动这个键、或文件改成了和内存一样的值。
#[test]
fn reconcile_keeps_edits_the_file_left_alone_or_agrees_with() {
    let base = flatten_meta(&entries(json!([
        {"id": "a", "name": "example", "config": {"value": 1}, "disabled": false},
        {"id": "b", "name": "example", "config": {"value": 1}}
    ])));
    let theirs = flatten_meta(&entries(json!([
        {"id": "a", "name": "example", "config": {"value": 2}, "disabled": false},
        {"id": "b", "name": "example", "config": {"value": 5}}
    ])));
    let mut journal = Journal::new();
    merge(
        &mut journal,
        "a",
        upsert(
            false,
            None,
            0,
            vec![
                // 文件改成了同一个值 → 不冲突、保留。
                ("config".to_owned(), Some(value(2))),
                // 文件没动这个键 → 保留。
                ("disabled".to_owned(), Some(ConfigValue::Bool(true))),
            ],
        ),
    );
    merge(
        &mut journal,
        "b",
        upsert(
            false,
            None,
            1,
            vec![("disabled".to_owned(), Some(ConfigValue::Bool(true)))],
        ),
    );
    let conflicts = reconcile(&mut journal, &base, &theirs, &|_, _| true);
    assert!(conflicts.is_empty());
    assert_eq!(
        journal.get("a"),
        Some(&upsert(
            false,
            None,
            0,
            vec![
                ("config".to_owned(), Some(value(2))),
                ("disabled".to_owned(), Some(ConfigValue::Bool(true))),
            ],
        ))
    );
    assert!(matches!(
        journal.get("b"),
        Some(JournalRecord::Upsert { changes, .. }) if changes.len() == 1
    ));
}

/// file_owned 限定只对账文件能表达的东西：patch 拥有的键 / patch 内嵌条目跳过、原样保留。
#[test]
fn reconcile_only_checks_file_owned_entries_and_keys() {
    let mut journal = Journal::new();
    merge(
        &mut journal,
        "a",
        upsert(false, None, 0, vec![("config".to_owned(), Some(value(2)))]),
    );
    merge(
        &mut journal,
        "b",
        upsert(
            false,
            None,
            1,
            vec![("disabled".to_owned(), Some(ConfigValue::Bool(true)))],
        ),
    );
    let base = flatten_meta(&entries(json!([
        {"id": "a", "name": "example", "config": {"value": 1}},
        {"id": "b", "name": "example"}
    ])));
    let theirs = flatten_meta(&entries(json!([
        {"id": "a", "name": "example", "config": {"value": 3}},
        {"id": "b", "name": "example", "disabled": true}
    ])));
    let file_owned = |id: &str, key: Option<&str>| match (id, key) {
        ("a", None) => true,
        ("a", Some("config")) => false,
        ("b", None) => false,
        _ => true,
    };
    let conflicts = reconcile(&mut journal, &base, &theirs, &file_owned);
    assert!(conflicts.is_empty());
    assert!(matches!(
        journal.get("a"),
        Some(JournalRecord::Upsert { changes, .. }) if changes.len() == 1
    ));
    assert!(journal.get("b").is_some());
}

/// Remove 记录的四支：文件也删了（整条删、无冲突）、文件没变（保留）、文件改了（冲突）、
/// 文件里新加同 id（冲突）。
#[test]
fn reconcile_remove_records_follow_the_file() {
    let untouched = entries(json!([{"id": "a", "name": "example", "config": {"value": 1}}]));
    let added = entries(json!([{"id": "b", "name": "example"}]));

    // 1) 新文件里也没有 → 无冲突、整条删。
    let mut journal = Journal::new();
    merge(&mut journal, "a", JournalRecord::Remove);
    let conflicts = reconcile(
        &mut journal,
        &flatten_meta(&untouched),
        &HashMap::new(),
        &|_, _| true,
    );
    assert!(conflicts.is_empty());
    assert!(journal.is_empty());

    // 1b) 旧文件里本来没有、新文件里也没有 → 无冲突、整条删（文件里没有这个 id）。
    let mut journal = Journal::new();
    merge(&mut journal, "ghost", JournalRecord::Remove);
    let conflicts = reconcile(&mut journal, &HashMap::new(), &HashMap::new(), &|_, _| true);
    assert!(conflicts.is_empty());
    assert!(journal.is_empty());

    // 2) 新文件里还在且没变 → 保留（下一轮写盘再删，不覆盖用户没改的文件）。
    let mut journal = Journal::new();
    merge(&mut journal, "a", JournalRecord::Remove);
    let conflicts = reconcile(
        &mut journal,
        &flatten_meta(&untouched),
        &flatten_meta(&untouched),
        &|_, _| true,
    );
    assert!(conflicts.is_empty());
    assert_eq!(journal.get("a"), Some(&JournalRecord::Remove));

    // 3) 新文件里还在但改过 → 冲突 modified in file, removed at runtime、整条删。
    let mut journal = Journal::new();
    merge(&mut journal, "a", JournalRecord::Remove);
    let edited = flatten_meta(&entries(json!([
        {"id": "a", "name": "example", "config": {"value": 2}}
    ])));
    let conflicts = reconcile(&mut journal, &flatten_meta(&untouched), &edited, &|_, _| {
        true
    });
    assert_eq!(
        conflicts,
        vec![Conflict {
            id: "a".to_owned(),
            reason: "modified in file, removed at runtime".to_owned(),
        }]
    );
    assert!(journal.is_empty());

    // 4) 旧文件里没有、新文件里加了同 id → 冲突 added in file, removed at runtime、整条删。
    let mut journal = Journal::new();
    merge(&mut journal, "b", JournalRecord::Remove);
    let conflicts = reconcile(
        &mut journal,
        &HashMap::new(),
        &flatten_meta(&added),
        &|_, _| true,
    );
    assert_eq!(
        conflicts,
        vec![Conflict {
            id: "b".to_owned(),
            reason: "added in file, removed at runtime".to_owned(),
        }]
    );
    assert!(journal.is_empty());
}

/// upsert 与文件删除 / 文件里已存在（created 清零）的对账面。
#[test]
fn reconcile_upserts_follow_file_removals_and_creations() {
    // 1) 新文件删了条目、旧文件里有 → 冲突 removed in file, modified at runtime、整条删。
    let base = flatten_meta(&entries(json!([{"id": "a", "name": "example"}])));
    let mut journal = Journal::new();
    merge(
        &mut journal,
        "a",
        upsert(
            false,
            None,
            0,
            vec![("disabled".to_owned(), Some(ConfigValue::Bool(true)))],
        ),
    );
    let conflicts = reconcile(&mut journal, &base, &HashMap::new(), &|_, _| true);
    assert_eq!(
        conflicts,
        vec![Conflict {
            id: "a".to_owned(),
            reason: "removed in file, modified at runtime".to_owned(),
        }]
    );
    assert!(journal.is_empty());

    // 2) 运行时新建（created=true）、文件里没有、旧文件里也没有 → 保留、created 不动。
    let mut journal = Journal::new();
    merge(
        &mut journal,
        "x",
        upsert(
            true,
            Some(EntryParent::Root),
            0,
            vec![("name".to_owned(), Some(ConfigValue::str("example")))],
        ),
    );
    let conflicts = reconcile(&mut journal, &HashMap::new(), &HashMap::new(), &|_, _| true);
    assert!(conflicts.is_empty());
    assert_eq!(
        journal.get("x"),
        Some(&upsert(
            true,
            Some(EntryParent::Root),
            0,
            vec![("name".to_owned(), Some(ConfigValue::str("example")))],
        ))
    );

    // 3) 文件里有同 id 的条目 → created 清零；之后按普通逐键冲突判定。
    let their = flatten_meta(&entries(json!([{"id": "x", "name": "example"}])));
    let mut journal = Journal::new();
    merge(
        &mut journal,
        "x",
        upsert(
            true,
            Some(EntryParent::Root),
            0,
            vec![
                ("name".to_owned(), Some(ConfigValue::str("example"))),
                ("disabled".to_owned(), Some(ConfigValue::Bool(true))),
            ],
        ),
    );
    let conflicts = reconcile(&mut journal, &HashMap::new(), &their, &|_, _| true);
    assert!(conflicts.is_empty());
    assert_eq!(
        journal.get("x"),
        Some(&upsert(
            false,
            Some(EntryParent::Root),
            0,
            vec![
                ("name".to_owned(), Some(ConfigValue::str("example"))),
                ("disabled".to_owned(), Some(ConfigValue::Bool(true))),
            ],
        ))
    );
}

/// 移动冲突：文件与内存搬到不同父组 → 冲突、parent 清空、记录空了整条删；文件没搬 → 保留；文件
/// 搬到同一目标 → 不冲突、收尾时整条删（文件赢）。
#[test]
fn reconcile_move_conflicts_clear_the_parent_and_drop_empty_records() {
    let base: HashMap<String, FlatMeta> = flatten_meta(&entries(json!([
        {"id": "a", "name": "example"},
        {"id": "g1", "name": "example", "group": true, "config": []},
        {"id": "g2", "name": "example", "group": true, "config": []}
    ])));
    let theirs = flatten_meta(&entries(json!([
        {"id": "g1", "name": "example", "group": true, "config": [{"id": "a", "name": "example"}]},
        {"id": "g2", "name": "example", "group": true, "config": []}
    ])));

    // 文件搬进 g1、内存搬进 g2 → 冲突 moved both in file and at runtime，parent 清空后整条删。
    let mut journal = Journal::new();
    merge(
        &mut journal,
        "a",
        upsert(false, Some(EntryParent::Group("g2".to_owned())), 0, vec![]),
    );
    let conflicts = reconcile(&mut journal, &base, &theirs, &|_, _| true);
    assert_eq!(
        conflicts,
        vec![Conflict {
            id: "a".to_owned(),
            reason: "moved both in file and at runtime".to_owned(),
        }]
    );
    assert!(journal.is_empty());

    // 文件没搬（旧新文件同形）：内存的移动保留，即使 changes 空。
    let mut journal = Journal::new();
    merge(
        &mut journal,
        "a",
        upsert(false, Some(EntryParent::Group("g2".to_owned())), 0, vec![]),
    );
    let conflicts = reconcile(&mut journal, &base, &base, &|_, _| true);
    assert!(conflicts.is_empty());
    assert_eq!(
        journal.get("a"),
        Some(&upsert(
            false,
            Some(EntryParent::Group("g2".to_owned())),
            0,
            vec![],
        ))
    );

    // 文件搬到同一个目标：不冲突；父组已经不是要搬的状态、changes 也空 → 整条删。
    let mut journal = Journal::new();
    merge(
        &mut journal,
        "a",
        upsert(false, Some(EntryParent::Group("g1".to_owned())), 0, vec![]),
    );
    let conflicts = reconcile(&mut journal, &base, &theirs, &|_, _| true);
    assert!(conflicts.is_empty());
    assert!(journal.is_empty());
}

/// applyJournal：删除、新增（根 / 组内 position）、改键（写 / 删）、搬父组都应用到 data 上。
#[test]
fn apply_journal_applies_removes_creates_key_changes_and_moves() {
    let mut data = entries(json!([
        {"id": "a", "name": "example", "config": {"value": 1}},
        {"id": "b", "name": "example"},
        {"id": "g", "name": "example", "group": true, "config": [
            {"id": "c", "name": "example"},
            {"id": "d", "name": "example"}
        ]}
    ]));
    let mut journal = Journal::new();
    merge(&mut journal, "b", JournalRecord::Remove);
    merge(
        &mut journal,
        "a",
        upsert(
            false,
            None,
            0,
            vec![
                ("config".to_owned(), Some(value(2))),
                ("disabled".to_owned(), Some(ConfigValue::Bool(true))),
            ],
        ),
    );
    merge(
        &mut journal,
        "e",
        upsert(
            true,
            Some(EntryParent::Group("g".to_owned())),
            0,
            vec![
                ("name".to_owned(), Some(ConfigValue::str("example"))),
                ("config".to_owned(), Some(value(9))),
            ],
        ),
    );
    merge(
        &mut journal,
        "c",
        upsert(false, Some(EntryParent::Root), 0, vec![]),
    );
    merge(
        &mut journal,
        "d",
        upsert(false, None, 0, vec![("name".to_owned(), None)]),
    );

    let warnings: Warnings = Rc::new(RefCell::new(Vec::new()));
    apply_journal(&mut data, &journal, &recorder(warnings.clone()));
    assert!(warnings.borrow().is_empty());
    assert_eq!(
        rows(&data),
        json!([
            {"id": "c", "name": "example"},
            {"id": "a", "name": "example", "config": {"value": 2}, "disabled": true},
            {"id": "g", "name": "example", "group": true, "config": [
                {"id": "e", "name": "example", "config": {"value": 9}},
                {"id": "d"}
            ]}
        ])
    );
}

/// applyJournal 的告警：新增 / 搬父组找不到目标组时告警（父组名按 id 或 null 报），新增不进列表、
/// 移动放回原来的父组与下标（changes 已生效，对齐上游）。
#[test]
fn apply_journal_warns_and_keeps_entries_when_the_target_group_is_missing() {
    let mut data = entries(json!([
        {"id": "a", "name": "example", "config": {"value": 1}},
        {"id": "b", "name": "example"}
    ]));
    let mut journal = Journal::new();
    merge(
        &mut journal,
        "x",
        upsert(
            true,
            Some(EntryParent::Group("nope".to_owned())),
            0,
            vec![("name".to_owned(), Some(ConfigValue::str("example")))],
        ),
    );
    merge(
        &mut journal,
        "b",
        upsert(
            false,
            Some(EntryParent::Group("nope".to_owned())),
            0,
            vec![("config".to_owned(), Some(value(7)))],
        ),
    );
    let warnings: Warnings = Rc::new(RefCell::new(Vec::new()));
    apply_journal(&mut data, &journal, &recorder(warnings.clone()));

    let warnings = warnings.borrow();
    assert_eq!(warnings.len(), 2);
    assert_eq!(
        warnings[0],
        (
            "cannot place entry %C: group %C not found".to_owned(),
            vec!["x".to_owned(), "nope".to_owned()],
        )
    );
    assert_eq!(
        warnings[1],
        (
            "cannot move entry %C: group %C not found".to_owned(),
            vec!["b".to_owned(), "nope".to_owned()],
        )
    );
    assert_eq!(
        rows(&data),
        json!([
            {"id": "a", "name": "example", "config": {"value": 1}},
            {"id": "b", "name": "example", "config": {"value": 7}}
        ])
    );
}

/// apply_journal 与 route_journal 在 file 归属的记录上是同一份语义（route_journal 多一层
/// patch 归属的分流，是写盘路径用的）。
#[test]
fn apply_journal_matches_route_journal_for_file_owned_records() {
    let initial = entries(json!([
        {"id": "a", "name": "example", "config": {"value": 1}},
        {"id": "b", "name": "example"},
        {"id": "g", "name": "example", "group": true, "config": [
            {"id": "c", "name": "example"}
        ]}
    ]));
    let mut journal = Journal::new();
    merge(&mut journal, "b", JournalRecord::Remove);
    merge(
        &mut journal,
        "a",
        upsert(false, None, 0, vec![("config".to_owned(), Some(value(2)))]),
    );
    merge(
        &mut journal,
        "e",
        upsert(
            true,
            Some(EntryParent::Root),
            1,
            vec![("name".to_owned(), Some(ConfigValue::str("example")))],
        ),
    );
    merge(
        &mut journal,
        "c",
        upsert(false, Some(EntryParent::Root), 0, vec![]),
    );
    merge(
        &mut journal,
        "g",
        upsert(
            false,
            None,
            0,
            vec![("disabled".to_owned(), Some(ConfigValue::Bool(true)))],
        ),
    );

    let mut applied = initial.clone();
    apply_journal(&mut applied, &journal, &no_warn());

    let mut routed = initial.clone();
    let mut patches: Vec<PatchOptions> = Vec::new();
    let patched = route_journal(&journal, &mut routed, &mut patches, &no_warn());
    assert!(!patched);
    assert!(patches.is_empty());
    assert_eq!(rows(&applied), rows(&routed));
}
