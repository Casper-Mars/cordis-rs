//! patch 组合算法与归属索引（S-PATCH-01–04；上游 cordis-entry-commit 的 Include patch data
//! ownership 两条 + vendor/include/src/patch.ts 的行为）。

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use cordis_loader::entry::EntryOptions;
use cordis_loader::group::group_children;
use cordis_loader::patch::{
    apply_entry_patches, apply_patches, ensure_ids, ensure_insert_ids, no_warn, route_journal,
    EmbeddedSlot, EntryOwner, EntryParent, Journal, JournalRecord, PatchOptions, PatchResult, Warn,
};
use cordis_loader::value::ConfigValue;
use serde_json::{json, Value};

fn entries(value: Value) -> Vec<EntryOptions> {
    value
        .as_array()
        .expect("entry array")
        .iter()
        .map(EntryOptions::from_json)
        .collect()
}

fn patches(value: Value) -> Vec<PatchOptions> {
    value
        .as_array()
        .expect("patch array")
        .iter()
        .map(PatchOptions::from_json)
        .collect()
}

type Warning = (String, Vec<String>);

fn recorder() -> (Warn, Rc<RefCell<Vec<Warning>>>) {
    let log = Rc::new(RefCell::new(Vec::new()));
    let sink = log.clone();
    let warn: Warn = Rc::new(move |message, fields| {
        sink.borrow_mut().push((
            message.to_owned(),
            fields.iter().map(|field| (*field).to_owned()).collect(),
        ));
    });
    (warn, log)
}

fn children(entry: &EntryOptions) -> Vec<EntryOptions> {
    group_children(entry.config())
}

fn is_hex8(id: &str) -> bool {
    id.len() == 8 && id.chars().all(|ch| ch.is_ascii_hexdigit())
}

#[test]
fn patches_override_in_order_and_the_later_patch_owns_the_key() {
    let data = entries(json!([
        {"id": "x", "name": "example", "config": {"a": 1}}
    ]));
    let mut patches_list = patches(json!([
        {"id": "x", "disabled": true, "config": {"a": 2}},
        {"id": "x", "disabled": false, "config": {"a": 3}}
    ]));
    let result = apply_patches(&data, &mut patches_list, &no_warn());

    assert!(!result.data[0].disabled());
    assert_eq!(result.data[0].config().unwrap().to_json(), json!({"a": 3}));
    // 后到的 patch 覆盖先到的：owner 跟着变成下标 1 的 patch。
    assert_eq!(
        result.index.key("x", "disabled"),
        EntryOwner::Patch { index: 1 }
    );
    assert_eq!(
        result.index.key("x", "config"),
        EntryOwner::Patch { index: 1 }
    );
    // 条目本身仍来自文件；没被覆盖的键回落到条目归属（文件）。
    assert_eq!(result.index.entry("x"), EntryOwner::File);
    assert!(result.index.file_owned("x", None));
    assert!(!result.index.file_owned("x", Some("disabled")));
    assert!(result.index.file_owned("x", Some("name")));
    // 输入 data 不被改：组合结果在深克隆上。
    assert_eq!(data[0].config().unwrap().to_json(), json!({"a": 1}));
    assert!(!data[0].disabled());
}

#[test]
fn insert_into_an_existing_group_is_addressable_by_the_next_patch() {
    let data = entries(json!([
        {"id": "g", "name": "group", "group": true, "config": []}
    ]));
    let mut patches_list = patches(json!([
        {"insert": [{"id": "y", "name": "example", "config": {"v": 1}}], "id": "g"},
        {"id": "y", "config": {"v": 2}}
    ]));
    let result = apply_patches(&data, &mut patches_list, &no_warn());

    let group = &result.data[0];
    let group_children = children(group);
    assert_eq!(group_children.len(), 1);
    assert_eq!(group_children[0].id(), Some("y"));
    assert_eq!(
        group_children[0].config().unwrap().to_json(),
        json!({"v": 2})
    );
    assert_eq!(
        result.index.entry("y"),
        EntryOwner::Embedded {
            index: 0,
            key: EmbeddedSlot::Insert
        }
    );
    assert_eq!(
        result.index.key("y", "config"),
        EntryOwner::Patch { index: 1 }
    );
    // insert 条目先克隆进组合结果，patch 原文不被后续 patch 改动。
    let original_insert = patches_list[0].insert().expect("insert entries");
    assert_eq!(
        original_insert[0].config().unwrap().to_json(),
        json!({"v": 1})
    );
}

#[test]
fn inserted_groups_are_cloned_and_later_patches_reach_their_descendants() {
    // 上游 cordis-entry-commit.spec.ts 的 "clones inserted groups and lets later
    // patches address their descendants"（L7）。
    let data: Vec<EntryOptions> = Vec::new();
    let mut patches_list = patches(json!([
        {
            "insert": [{
                "id": "g", "name": "group", "group": true,
                "config": [{"id": "x", "name": "example", "config": {"value": 1}}]
            }]
        },
        {"id": "x", "disabled": true}
    ]));
    let (warn, warnings) = recorder();
    let result = apply_patches(&data, &mut patches_list, &warn);

    assert!(warnings.borrow().is_empty());
    let group = &result.data[0];
    assert_eq!(group.id(), Some("g"));
    let group_children = children(group);
    assert_eq!(group_children.len(), 1);
    assert!(group_children[0].disabled());
    assert_eq!(
        group_children[0].config().unwrap().to_json(),
        json!({"value": 1})
    );

    // 插入项被深克隆：结果里子项的 config 与 patch.insert 里的是不同的节点。
    let original_insert = patches_list[0].insert().expect("insert entries");
    let original_group = &original_insert[0];
    let original_child = children(original_group).pop().expect("child");
    assert_ne!(
        group_children[0].config().unwrap().identity(),
        original_child.config().unwrap().identity()
    );
    assert!(!original_child.disabled());
    assert_eq!(
        result.index.entry("g"),
        EntryOwner::Embedded {
            index: 0,
            key: EmbeddedSlot::Insert
        }
    );
    assert_eq!(
        result.index.entry("x"),
        EntryOwner::Embedded {
            index: 0,
            key: EmbeddedSlot::Insert
        }
    );
    assert_eq!(
        result.index.key("x", "disabled"),
        EntryOwner::Patch { index: 1 }
    );
}

#[test]
fn file_entries_are_deep_cloned_and_detached_even_with_no_patches() {
    // 上游 cordis-entry-commit.spec.ts 的 "detaches file entries even with no patches"
    // （Rust 版用节点身份断言深克隆；改结果不会改到输入 data）。
    let shared = ConfigValue::from_json(&json!({"value": 1}));
    let original_identity = shared.identity().expect("shared object has identity");
    let options_with_shared = |id: &str| {
        let mut options = EntryOptions::empty();
        options.set_id(id);
        options.set_key("name", ConfigValue::str("example"));
        options.set_key("config", shared.clone());
        options
    };
    let data = vec![options_with_shared("a"), options_with_shared("b")];
    let mut no_patches: Vec<PatchOptions> = Vec::new();
    let result = apply_patches(&data, &mut no_patches, &no_warn());

    let first_identity = result.data[0]
        .config()
        .unwrap()
        .identity()
        .expect("cloned config has identity");
    let second_identity = result.data[1]
        .config()
        .unwrap()
        .identity()
        .expect("cloned config has identity");
    // 克隆内部保共享：两处仍指向同一个新节点（不是输入那个节点）。
    assert_eq!(first_identity, second_identity);
    assert_ne!(first_identity, original_identity);
    assert_eq!(
        data[0].config().unwrap().identity(),
        Some(original_identity)
    );
    // 改组合结果不影响输入。
    let mut first = result.data[0].clone();
    first.set_key("disabled", ConfigValue::Bool(true));
    assert!(first.disabled());
    assert!(!data[0].disabled());
    assert!(!result.data[1].disabled());
}

#[test]
fn skipped_patches_warn_structured_messages_and_leave_no_keys() {
    let data = entries(json!([
        {"id": "x", "name": "example", "config": {"v": 1}},
        {"id": "g", "name": "group", "group": true, "config": []}
    ]));
    let mut patches_list = patches(json!([
        {"insert": [{"id": "i1", "name": "example"}], "id": "missing"},
        {"insert": [{"id": "i2", "name": "example"}], "id": "x"},
        {"name": "example"},
        {"id": "missing", "disabled": true},
        {"id": "x", "name": "other", "disabled": true}
    ]));
    let (warn, warnings) = recorder();
    let result = apply_patches(&data, &mut patches_list, &warn);

    let warnings = warnings.borrow();
    assert_eq!(
        *warnings,
        vec![
            (
                "patch insert: entry %C not found".to_owned(),
                vec!["missing".to_owned()]
            ),
            (
                "patch insert: entry %C is not a group".to_owned(),
                vec!["x".to_owned()]
            ),
            (
                "patch: id is required for non-insert patches".to_owned(),
                Vec::new()
            ),
            (
                "patch: entry %C not found".to_owned(),
                vec!["missing".to_owned()]
            ),
            (
                "patch: name mismatch for %C (expected %C, got %C), skipping".to_owned(),
                vec!["x".to_owned(), "example".to_owned(), "other".to_owned()]
            ),
        ]
    );
    // 没命中的 patch 不落任何键：data 与组合结果一致，没被 disable，也没插进任何条目。
    assert_eq!(result.data, data);
    assert!(!result.data[0].disabled());
    assert_eq!(children(&result.data[1]).len(), 0);
    // 没命中的 patch 不拥有任何条目（索引里仍按文件回落）。
    assert_eq!(result.index.entry("i1"), EntryOwner::File);
    assert_eq!(result.index.entry("i2"), EntryOwner::File);
    assert_eq!(result.index.entry("x"), EntryOwner::File);
    assert!(result.index.file_owned("x", Some("disabled")));
    assert!(result.index.file_owned("missing", None));
}

#[test]
fn a_matching_name_still_applies_the_patch() {
    let data = entries(json!([
        {"id": "x", "name": "example", "config": {"v": 1}}
    ]));
    let mut patches_list = patches(json!([
        {"id": "x", "name": "example", "disabled": true}
    ]));
    let (warn, warnings) = recorder();
    let result = apply_patches(&data, &mut patches_list, &warn);
    assert!(warnings.borrow().is_empty());
    assert!(result.data[0].disabled());
}

#[test]
fn replacing_group_config_unmounts_old_children_before_later_patches() {
    // S-PATCH-02 前半：替换 group 的 config 前先 unmount 旧子项，旧子项不再被后续 patch 命中。
    let data = entries(json!([
        {
            "id": "g", "name": "group", "group": true,
            "config": [{"id": "old", "name": "example", "config": {"v": 1}}]
        }
    ]));
    let mut patches_list = patches(json!([
        {"id": "g", "config": [{"id": "new", "name": "example", "config": {"v": 2}}]},
        {"id": "old", "disabled": true}
    ]));
    let (warn, warnings) = recorder();
    let result = apply_patches(&data, &mut patches_list, &warn);

    assert_eq!(
        *warnings.borrow(),
        vec![(
            "patch: entry %C not found".to_owned(),
            vec!["old".to_owned()]
        )]
    );
    let group_children = children(&result.data[0]);
    assert_eq!(group_children.len(), 1);
    assert_eq!(group_children[0].id(), Some("new"));
    assert_eq!(
        result.index.entry("new"),
        EntryOwner::Embedded {
            index: 0,
            key: EmbeddedSlot::Config
        }
    );
    assert_eq!(
        result.index.key("new", "disabled"),
        EntryOwner::Embedded {
            index: 0,
            key: EmbeddedSlot::Config
        }
    );
    // old 已 unmount：不属于任何 patch，也不在索引里。
    assert_eq!(result.index.entry("old"), EntryOwner::File);
    assert!(result.index.file_owned("old", None));
}

#[test]
fn replacing_group_config_drops_the_old_childs_key_overrides() {
    let data = entries(json!([
        {
            "id": "g", "name": "group", "group": true,
            "config": [{"id": "old", "name": "example"}]
        }
    ]));
    let mut patches_list = patches(json!([
        {"id": "old", "disabled": true},
        {"id": "g", "config": []}
    ]));
    let result = apply_patches(&data, &mut patches_list, &no_warn());

    assert_eq!(children(&result.data[0]).len(), 0);
    // 旧子项的按键归属随 unmount 一起清掉（keys.delete(old)）。
    assert_eq!(result.index.entry("old"), EntryOwner::File);
    assert_eq!(result.index.key("old", "disabled"), EntryOwner::File);
    assert!(result.index.file_owned("old", Some("disabled")));
}

#[test]
fn index_owners_cover_file_patch_and_embedded_slots() {
    // S-PATCH-03：索引归属三种（File / Patch{index} / Embedded{index, insert|config}）各一例。
    let data = entries(json!([
        {"id": "file", "name": "example", "config": {"v": 1}},
        {"id": "g", "name": "group", "group": true, "config": []}
    ]));
    let mut patches_list = patches(json!([
        {"id": "file", "disabled": true},
        {"id": "g", "config": [{"id": "child", "name": "example"}]},
        {"insert": [{"id": "inserted", "name": "example"}]},
        {"id": "inserted", "config": {"v": 2}}
    ]));
    let result = apply_patches(&data, &mut patches_list, &no_warn());

    // File：条目与普通键都属于文件。
    assert_eq!(result.index.entry("file"), EntryOwner::File);
    assert_eq!(result.index.key("file", "name"), EntryOwner::File);
    assert!(result.index.file_owned("file", None));
    assert!(result.index.file_owned("file", Some("name")));
    // Patch：被 patch 覆盖的键。
    assert_eq!(
        result.index.key("file", "disabled"),
        EntryOwner::Patch { index: 0 }
    );
    assert!(!result.index.file_owned("file", Some("disabled")));
    // Embedded{config}：patch 的 group config 写出来的子条目。
    assert_eq!(
        result.index.entry("child"),
        EntryOwner::Embedded {
            index: 1,
            key: EmbeddedSlot::Config
        }
    );
    assert_eq!(
        result.index.key("child", "name"),
        EntryOwner::Embedded {
            index: 1,
            key: EmbeddedSlot::Config
        }
    );
    assert!(!result.index.file_owned("child", None));
    assert!(!result.index.file_owned("child", Some("name")));
    // Embedded{insert}：patch 的 insert 条目；它被后续 patch 覆盖的键归后续 patch。
    assert_eq!(
        result.index.entry("inserted"),
        EntryOwner::Embedded {
            index: 2,
            key: EmbeddedSlot::Insert
        }
    );
    assert_eq!(
        result.index.key("inserted", "config"),
        EntryOwner::Patch { index: 3 }
    );
    assert_eq!(
        result.index.key("inserted", "name"),
        EntryOwner::Embedded {
            index: 2,
            key: EmbeddedSlot::Insert
        }
    );
    assert!(!result.index.file_owned("inserted", None));
    assert!(!result.index.file_owned("inserted", Some("name")));
    assert!(!result.index.file_owned("inserted", Some("config")));

    let group_children = children(&result.data[1]);
    assert_eq!(group_children[0].id(), Some("child"));
    assert_eq!(result.data[2].id(), Some("inserted"));
    assert_eq!(result.data[2].config().unwrap().to_json(), json!({"v": 2}));
}

fn patch_fixture() -> (Vec<EntryOptions>, Vec<PatchOptions>) {
    let data = entries(json!([
        {
            "id": "g", "name": "group", "group": true,
            "config": [{"id": "file_child", "name": "example", "config": {"v": 1}}]
        },
        {"id": "x", "name": "example", "config": {"v": 1}}
    ]));
    let patches_list = patches(json!([
        {"insert": [{"name": "example"}], "id": "g"},
        {"id": "g", "config": [{"id": "patched", "name": "example"}]},
        {"id": "x", "disabled": true}
    ]));
    (data, patches_list)
}

#[test]
fn apply_entry_patches_is_the_same_implementation_as_apply_patches() {
    // S-PATCH-03：再导出的名字是同一份实现——两份独立输入的结果与 patches 副作用一致，
    // 静态上两个 fn 指针也指向同一个函数（不是第二份实现）。
    let (data, mut patches_direct) = patch_fixture();
    let (_, mut patches_alias) = patch_fixture();
    let direct: PatchResult = apply_patches(&data, &mut patches_direct, &no_warn());
    let alias: PatchResult = apply_entry_patches(&data, &mut patches_alias, &no_warn());
    assert_eq!(direct, alias);
    assert_eq!(patches_direct, patches_alias);
    let direct_fn: fn(&[EntryOptions], &mut [PatchOptions], &Warn) -> PatchResult = apply_patches;
    let alias_fn: fn(&[EntryOptions], &mut [PatchOptions], &Warn) -> PatchResult =
        apply_entry_patches;
    assert_eq!(direct_fn as usize, alias_fn as usize);
}

#[test]
fn ensure_ids_assigns_nested_ids_and_lands_them_on_the_patch_config() {
    let data = entries(json!([
        {"id": "g", "name": "group", "group": true, "config": []}
    ]));
    let mut patches_list = patches(json!([
        {
            "id": "g",
            "config": [
                {"name": "example", "config": {"v": 1}},
                {"name": "group", "group": true, "config": [{"name": "example"}]}
            ]
        }
    ]));
    let result = apply_patches(&data, &mut patches_list, &no_warn());

    let patch_children = patch_config_children(&patches_list[0]);
    assert_eq!(patch_children.len(), 2);
    let first_id = patch_children[0]
        .id()
        .expect("id assigned to patch child")
        .to_owned();
    let group_id = patch_children[1]
        .id()
        .expect("id assigned to patch group")
        .to_owned();
    let nested_id = children(&patch_children[1])[0]
        .id()
        .expect("id assigned to nested patch child")
        .to_owned();
    for id in [&first_id, &group_id, &nested_id] {
        assert!(is_hex8(id), "id {id} should be 8 hex digits");
    }
    assert_eq!(
        [first_id.as_str(), group_id.as_str(), nested_id.as_str()]
            .into_iter()
            .collect::<HashSet<_>>()
            .len(),
        3
    );

    // id 落在 patch 自身，组合结果里的同一条目拿到同一个 id。
    let result_children = children(&result.data[0]);
    assert_eq!(result_children[0].id(), Some(first_id.as_str()));
    assert_eq!(result_children[1].id(), Some(group_id.as_str()));
    assert_eq!(
        children(&result_children[1])[0].id(),
        Some(nested_id.as_str())
    );
    // 匿名子项的归属是 patch 的 config 内嵌。
    assert_eq!(
        result.index.entry(&first_id),
        EntryOwner::Embedded {
            index: 0,
            key: EmbeddedSlot::Config
        }
    );
    assert_eq!(
        result.index.entry(&group_id),
        EntryOwner::Embedded {
            index: 0,
            key: EmbeddedSlot::Config
        }
    );
    assert_eq!(
        result.index.entry(&nested_id),
        EntryOwner::Embedded {
            index: 0,
            key: EmbeddedSlot::Config
        }
    );
}

fn patch_config_children(patch: &PatchOptions) -> Vec<EntryOptions> {
    group_children(patch.config())
}

#[test]
fn ensure_ids_keeps_explicit_ids_and_respects_the_used_callback() {
    let mut entries = entries(json!([
        {"id": "kept", "name": "example"},
        {"name": "example"},
        {"name": "group", "group": true, "config": [{"name": "example"}]}
    ]));
    let used: HashSet<String> = ["11111111".to_owned()].into_iter().collect();
    let callback = |id: &str| used.contains(id);
    ensure_ids(&mut entries, &callback);

    assert_eq!(entries[0].id(), Some("kept"));
    let assigned: Vec<String> = entries
        .iter()
        .map(|entry| entry.id().expect("id assigned").to_owned())
        .collect();
    assert!(is_hex8(&assigned[1]));
    assert!(is_hex8(&assigned[2]));
    assert_ne!(assigned[1], assigned[2]);
    assert_ne!(assigned[1], "kept");
    let nested = children(&entries[2]);
    let nested_id = nested[0].id().expect("nested id assigned");
    assert!(is_hex8(nested_id));
    assert_ne!(nested_id, assigned[1]);
    assert_ne!(nested_id, assigned[2]);
}

#[test]
fn ensure_insert_ids_gives_every_insert_entry_an_id() {
    let mut patches_list = patches(json!([
        {
            "insert": [
                {"name": "example"},
                {"name": "group", "group": true, "config": [{"name": "example"}]}
            ]
        },
        {"insert": [{"name": "example", "id": "explicit"}]}
    ]));
    ensure_insert_ids(&mut patches_list, &|_| false);

    let first = patches_list[0].insert().expect("insert entries");
    let second = patches_list[1].insert().expect("insert entries");
    let first_id = first[0].id().expect("anonymous insert got id").to_owned();
    let group_id = first[1]
        .id()
        .expect("anonymous insert group got id")
        .to_owned();
    let nested_id = children(&first[1])[0]
        .id()
        .expect("nested insert child got id")
        .to_owned();
    assert_eq!(second[0].id(), Some("explicit"));
    let mut ids = HashSet::new();
    for id in [
        first_id.as_str(),
        group_id.as_str(),
        nested_id.as_str(),
        "explicit",
    ] {
        if id != "explicit" {
            assert!(is_hex8(id), "id {id} should be 8 hex digits");
        }
        assert!(ids.insert(id), "duplicate id {id}");
    }
    // 其它字段原样保留。
    assert_eq!(first[0].name(), Some("example"));
    assert!(first[1].group());
    assert_eq!(children(&first[1]).len(), 1);
}

#[test]
fn patch_options_accessors_mirror_entry_options_and_keep_extra() {
    let patch = PatchOptions::from_json(&json!({
        "id": "p",
        "name": "plugin",
        "config": {"a": 1},
        "group": true,
        "disabled": true,
        "inject": ["svc"],
        "isolate": {"svc": "label"},
        "intercept": {"svc": {"x": 1}},
        "extra_key": {"z": 2},
        "insert": [{"id": "i", "name": "example"}]
    }));
    assert_eq!(patch.id(), Some("p"));
    assert_eq!(patch.name(), Some("plugin"));
    assert_eq!(patch.config().unwrap().to_json(), json!({"a": 1}));
    assert!(patch.group());
    assert!(patch.disabled());
    assert_eq!(patch.inject().unwrap().names(), vec!["svc"]);
    assert_eq!(
        patch.isolate().unwrap().get("svc"),
        Some(&ConfigValue::str("label"))
    );
    assert!(patch.intercept().unwrap().contains_key("svc"));
    let extra = patch.extra();
    assert!(extra.contains_key("extra_key"));
    assert!(!extra.contains_key("insert"));
    assert!(!extra.contains_key("id"));
    let insert = patch.insert().expect("insert entries");
    assert_eq!(insert.len(), 1);
    assert_eq!(insert[0].id(), Some("i"));
}

#[test]
fn route_journal_routes_file_owned_changes_to_data_and_patch_owned_keys_to_patches() {
    let mut data = entries(json!([
        {"id": "x", "name": "example", "config": {"v": 1}}
    ]));
    let mut patches_list = patches(json!([
        {"id": "x", "disabled": true}
    ]));
    let journal = Journal::from_iter(vec![(
        "x".to_owned(),
        JournalRecord::Upsert {
            created: false,
            parent: None,
            position: 0,
            changes: vec![
                ("disabled".to_owned(), Some(ConfigValue::Bool(false))),
                (
                    "config".to_owned(),
                    Some(ConfigValue::from_json(&json!({"v": 2}))),
                ),
            ],
        },
    )]);
    let patched = route_journal(&journal, &mut data, &mut patches_list, &no_warn());

    assert!(patched);
    // file 归属的 config 改动写进 data。
    assert_eq!(data[0].config().unwrap().to_json(), json!({"v": 2}));
    // patch 归属的 disabled 改动写进 patches（patch 上该键变成 false）。
    assert_eq!(
        patches_list[0].get("disabled"),
        Some(&ConfigValue::Bool(false))
    );
    // data 上的 disabled 没被写（它属于 patch，不归文件）。
    assert!(!data[0].disabled());
    // 改完重跑 apply_patches 重建的索引仍然指向下标 0 的 patch。
    let mut refreshed_patches = patches_list;
    let refreshed = apply_patches(&data, &mut refreshed_patches, &no_warn());
    assert_eq!(
        refreshed.index.key("x", "disabled"),
        EntryOwner::Patch { index: 0 }
    );
    assert!(!refreshed.data[0].disabled());
    assert_eq!(
        refreshed.data[0].config().unwrap().to_json(),
        json!({"v": 2})
    );
}

#[test]
fn route_journal_returns_false_when_only_file_owned_keys_change() {
    let mut data = entries(json!([
        {"id": "x", "name": "example", "config": {"v": 1}}
    ]));
    let mut patches_list = patches(json!([
        {"id": "x", "disabled": true}
    ]));
    let patches_before = patches_list.clone();
    let journal = Journal::from_iter(vec![(
        "x".to_owned(),
        JournalRecord::Upsert {
            created: false,
            parent: None,
            position: 0,
            changes: vec![(
                "config".to_owned(),
                Some(ConfigValue::from_json(&json!({"v": 2}))),
            )],
        },
    )]);
    let patched = route_journal(&journal, &mut data, &mut patches_list, &no_warn());
    assert!(!patched);
    assert_eq!(data[0].config().unwrap().to_json(), json!({"v": 2}));
    assert_eq!(patches_list, patches_before);
}

#[test]
fn route_journal_mutates_embedded_entries_in_patches() {
    let mut data: Vec<EntryOptions> = Vec::new();
    let mut patches_list = patches(json!([
        {"insert": [{"id": "y", "name": "example", "config": {"v": 1}}]}
    ]));
    let journal = Journal::from_iter(vec![(
        "y".to_owned(),
        JournalRecord::Upsert {
            created: false,
            parent: None,
            position: 0,
            changes: vec![(
                "config".to_owned(),
                Some(ConfigValue::from_json(&json!({"v": 2}))),
            )],
        },
    )]);
    let patched = route_journal(&journal, &mut data, &mut patches_list, &no_warn());

    assert!(patched);
    assert!(data.is_empty());
    let insert = patches_list[0].insert().expect("insert entries");
    assert_eq!(insert[0].config().unwrap().to_json(), json!({"v": 2}));
    let refreshed = apply_patches(&data, &mut patches_list, &no_warn());
    assert_eq!(children(&refreshed.data[0]).len(), 0);
    assert_eq!(
        refreshed.data[0].config().unwrap().to_json(),
        json!({"v": 2})
    );
}

#[test]
fn route_journal_removes_file_owned_entries_from_data_and_embedded_entries_from_patches() {
    let mut data = entries(json!([
        {"id": "x", "name": "example"}
    ]));
    let mut patches_list = patches(json!([
        {"insert": [{"id": "y", "name": "example"}]}
    ]));
    let journal = Journal::from_iter(vec![
        ("x".to_owned(), JournalRecord::Remove),
        ("y".to_owned(), JournalRecord::Remove),
    ]);
    let patched = route_journal(&journal, &mut data, &mut patches_list, &no_warn());

    assert!(patched);
    assert!(data.is_empty());
    assert_eq!(patches_list[0].insert().expect("insert entries").len(), 0);
    let refreshed = apply_patches(&data, &mut patches_list, &no_warn());
    assert!(refreshed.data.is_empty());
}

#[test]
fn route_journal_needs_a_fresh_apply_patches_to_rebuild_the_index() {
    // S-PATCH-04：route_journal 把新条目放进 patch 供给的 group 子列表后，旧的索引已经过期；
    // 调用方重新 apply_patches 才能看到新条目的归属变成 Embedded{insert}。
    let mut data: Vec<EntryOptions> = Vec::new();
    let mut patches_list = patches(json!([
        {"insert": [{"id": "g", "name": "group", "group": true, "config": []}]}
    ]));
    let before = apply_patches(&data, &mut patches_list, &no_warn());
    assert_eq!(
        before.index.entry("g"),
        EntryOwner::Embedded {
            index: 0,
            key: EmbeddedSlot::Insert
        }
    );
    assert_eq!(before.index.entry("x"), EntryOwner::File);

    let journal = Journal::from_iter(vec![(
        "x".to_owned(),
        JournalRecord::Upsert {
            created: true,
            parent: Some(EntryParent::Group("g".to_owned())),
            position: 0,
            changes: vec![("name".to_owned(), Some(ConfigValue::str("example")))],
        },
    )]);
    let patched = route_journal(&journal, &mut data, &mut patches_list, &no_warn());
    assert!(patched);
    assert!(data.is_empty());
    let insert = patches_list[0].insert().expect("insert entries");
    let group_children = children(&insert[0]);
    assert_eq!(group_children.len(), 1);
    assert_eq!(group_children[0].id(), Some("x"));
    assert_eq!(group_children[0].name(), Some("example"));

    // 处理之前的索引是旧的（x 还按文件回落）；调用方重跑 apply_patches 后索引才更新。
    assert_eq!(before.index.entry("x"), EntryOwner::File);
    let refreshed = apply_patches(&data, &mut patches_list, &no_warn());
    assert_eq!(
        refreshed.index.entry("x"),
        EntryOwner::Embedded {
            index: 0,
            key: EmbeddedSlot::Insert
        }
    );
    assert_eq!(
        refreshed.index.key("x", "name"),
        EntryOwner::Embedded {
            index: 0,
            key: EmbeddedSlot::Insert
        }
    );
    let refreshed_children = children(&refreshed.data[0]);
    assert_eq!(refreshed_children.len(), 1);
    assert_eq!(refreshed_children[0].id(), Some("x"));
}

#[test]
fn patches_do_not_cross_include_boundaries() {
    // include 条目不是 group：其子树里的条目不在 patch 索引里，后续 patch 命不中。
    let data = entries(json!([
        {
            "id": "inc", "name": "cordis:include",
            "config": {"entries": [{"id": "inner", "name": "example"}]}
        }
    ]));
    let mut patches_list = patches(json!([
        {"id": "inner", "disabled": true}
    ]));
    let (warn, warnings) = recorder();
    let result = apply_patches(&data, &mut patches_list, &warn);

    assert_eq!(
        *warnings.borrow(),
        vec![(
            "patch: entry %C not found".to_owned(),
            vec!["inner".to_owned()]
        )]
    );
    assert_eq!(result.data, data);
    assert_eq!(result.index.entry("inner"), EntryOwner::File);
    assert!(result.index.file_owned("inner", None));
}

#[test]
fn later_patch_reaches_a_grandchild_of_an_inserted_group() {
    let data: Vec<EntryOptions> = Vec::new();
    let mut patches_list = patches(json!([
        {
            "insert": [{
                "id": "g", "name": "group", "group": true,
                "config": [{
                    "id": "inner", "name": "group", "group": true,
                    "config": [{"id": "leaf", "name": "example", "config": {"v": 1}}]
                }]
            }]
        },
        {"id": "leaf", "config": {"v": 2}}
    ]));
    let result = apply_patches(&data, &mut patches_list, &no_warn());

    let inner = children(&result.data[0]).pop().expect("inner group");
    let leaf = children(&inner).pop().expect("leaf");
    assert_eq!(leaf.id(), Some("leaf"));
    assert_eq!(leaf.config().unwrap().to_json(), json!({"v": 2}));
    assert_eq!(
        result.index.entry("leaf"),
        EntryOwner::Embedded {
            index: 0,
            key: EmbeddedSlot::Insert
        }
    );
    assert_eq!(
        result.index.key("leaf", "config"),
        EntryOwner::Patch { index: 1 }
    );
}

#[test]
fn route_journal_moves_a_file_entry_between_groups_in_data() {
    let mut data = entries(json!([
        {"id": "x", "name": "example"},
        {"id": "g", "name": "group", "group": true, "config": []}
    ]));
    let mut patches_list: Vec<PatchOptions> = Vec::new();
    let journal = Journal::from_iter(vec![(
        "x".to_owned(),
        JournalRecord::Upsert {
            created: false,
            parent: Some(EntryParent::Group("g".to_owned())),
            position: 0,
            changes: vec![("disabled".to_owned(), Some(ConfigValue::Bool(true)))],
        },
    )]);
    let patched = route_journal(&journal, &mut data, &mut patches_list, &no_warn());

    assert!(!patched);
    assert_eq!(data.len(), 1);
    assert_eq!(data[0].id(), Some("g"));
    let moved = children(&data[0]).pop().expect("moved entry");
    assert_eq!(moved.id(), Some("x"));
    assert!(moved.disabled());
    assert!(patches_list.is_empty());
    let refreshed = apply_patches(&data, &mut patches_list, &no_warn());
    assert_eq!(refreshed.index.entry("x"), EntryOwner::File);
    assert_eq!(children(&refreshed.data[0])[0].id(), Some("x"));
}

#[test]
fn journal_keeps_one_record_per_id_and_preserves_first_position() {
    let mut journal = Journal::new();
    assert!(journal.is_empty());
    journal.insert("a", JournalRecord::Remove);
    journal.insert("b", JournalRecord::Remove);
    journal.insert(
        "a",
        JournalRecord::Upsert {
            created: false,
            parent: None,
            position: 1,
            changes: vec![("disabled".to_owned(), Some(ConfigValue::Bool(true)))],
        },
    );
    // 同 id 只有一条：后写替换内容，位置保留（a 仍在 b 前面）。
    assert_eq!(journal.len(), 2);
    let ids: Vec<&str> = journal.iter().map(|(id, _)| id).collect();
    assert_eq!(ids, vec!["a", "b"]);
    assert!(matches!(
        journal.get("a"),
        Some(JournalRecord::Upsert { position: 1, .. })
    ));
    assert!(matches!(journal.get("b"), Some(JournalRecord::Remove)));
    // get_mut 就地改同一条记录（对账删冲突键 / 合并改 parent / created 走这里）。
    if let Some(JournalRecord::Upsert { changes, .. }) = journal.get_mut("a") {
        changes.push(("name".to_owned(), Some(ConfigValue::str("example"))));
    }
    assert_eq!(
        match journal.get("a") {
            Some(JournalRecord::Upsert { changes, .. }) => changes.len(),
            _ => 0,
        },
        2
    );
    assert!(matches!(
        journal.remove("a"),
        Some(JournalRecord::Upsert { .. })
    ));
    assert!(journal.get("a").is_none());
    assert_eq!(journal.len(), 1);
}

#[test]
fn ensure_ids_uses_a_fresh_sequence_for_each_independent_call() {
    let mut first = entries(json!([{"name": "example"}]));
    let mut second = entries(json!([{"name": "example"}]));
    ensure_ids(&mut first, &|_| false);
    ensure_ids(&mut second, &|_| false);
    let first_id = first[0].id().expect("id assigned by first call");
    let second_id = second[0].id().expect("id assigned by second call");
    assert!(is_hex8(first_id));
    assert!(is_hex8(second_id));
    // 两次独立调用不共用同一串 id（种子混入调用计数与本切片地址）。
    assert_ne!(first_id, second_id);
}
