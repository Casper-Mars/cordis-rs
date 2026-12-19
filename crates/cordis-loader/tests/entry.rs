//! entry 选项校验与匿名 id 分配（S-LD-01、S-LD-02；上游 cordis-loader-rc9 的
//! 「rejects invalid options before a tree changes」的校验面）。
//!
//! 逐条对齐 dsh 的 validateOptions / formatIssues / EntryValidationError 形状；树侧「失败零副作用」
//! 在 tests/tree.rs 里断言。

use std::rc::Rc;

use cordis_loader::entry::{
    format_issue, format_issues, format_option_path, validate_options, EntryOptions,
    EntryValidationError, Issue,
};
use cordis_loader::locate::Locate;
use cordis_loader::tree::AnonymousIds;
use cordis_loader::value::ConfigValue;
use cordis_loader::yaml::{PathSeg, SourceLocation};
use serde_json::{json, Value};

fn opts(value: Value) -> EntryOptions {
    EntryOptions::from_json(&value)
}

fn key(name: &str) -> PathSeg {
    PathSeg::Key(Rc::from(name))
}

fn index(value: usize) -> PathSeg {
    PathSeg::Index(value)
}

fn issue(message: &str, path: Vec<PathSeg>) -> Issue {
    Issue {
        message: message.to_owned(),
        path,
    }
}

#[test]
fn validate_options_reports_every_rejected_field() {
    // 合法形状：全部字段给一遍（含显式 id 含 ':'，P11；inject 对象形态与 isolate 两种标签）。
    let valid = opts(json!({
        "id": "pkg:row",
        "name": "demo",
        "config": {"value": 1},
        "group": false,
        "disabled": false,
        "inject": ["a", "b"],
        "isolate": {"svc": true, "other": "label"},
        "intercept": {},
        "custom": 1
    }));
    assert_eq!(validate_options(&valid, true), Vec::new());
    let valid_object_inject = opts(json!({
        "name": "demo",
        "inject": {"loader": {"await": true}}
    }));
    assert_eq!(validate_options(&valid_object_inject, true), Vec::new());

    // 上游 rc9 的非法形状：issues 的顺序、消息与路径逐条对齐。
    let invalid = opts(json!({
        "name": "demo",
        "disabled": "yes",
        "isolate": {"svc": 1}
    }));
    assert_eq!(
        validate_options(&invalid, true),
        vec![
            issue("disabled must be a boolean", vec![key("disabled")]),
            issue(
                "isolate.svc must be true or a string",
                vec![key("isolate"), key("svc")]
            ),
        ]
    );

    // name 必填且必须是字符串。
    assert_eq!(
        validate_options(&opts(json!({"config": {}})), false),
        vec![issue("name is required", vec![key("name")])]
    );
    assert_eq!(
        validate_options(&opts(json!({"name": 1})), false),
        vec![issue("name must be a string", vec![key("name")])]
    );

    // id 给了必须是字符串（不校验分隔符；P11 放行含 ':' 的显式 id）。
    assert_eq!(
        validate_options(&opts(json!({"name": "x", "id": 5})), false),
        vec![issue("id must be a string", vec![key("id")])]
    );

    // group 布尔；true 时 config 必填且为数组。
    assert_eq!(
        validate_options(&opts(json!({"name": "x", "group": "yes"})), false),
        vec![issue("group must be a boolean", vec![key("group")])]
    );
    assert_eq!(
        validate_options(&opts(json!({"name": "x", "group": true})), false),
        vec![issue("config is required", vec![key("config")])]
    );
    assert_eq!(
        validate_options(
            &opts(json!({"name": "x", "group": true, "config": {}})),
            false
        ),
        vec![issue("config must be an array", vec![key("config")])]
    );
    assert_eq!(
        validate_options(&opts(json!({"name": "x", "group": false})), false),
        Vec::new()
    );

    // inject：数组元素必须是字符串，或对象。
    assert_eq!(
        validate_options(&opts(json!({"name": "x", "inject": "a"})), false),
        vec![issue(
            "inject must be an array or an object",
            vec![key("inject")]
        )]
    );
    assert_eq!(
        validate_options(&opts(json!({"name": "x", "inject": ["ok", 2]})), false),
        vec![issue(
            "inject.1 must be a string",
            vec![key("inject"), index(1)]
        )]
    );

    // intercept 必须是对象；isolate 必须是对象且值只认 true 或字符串。
    assert_eq!(
        validate_options(&opts(json!({"name": "x", "intercept": []})), false),
        vec![issue("intercept must be an object", vec![key("intercept")])]
    );
    assert_eq!(
        validate_options(&opts(json!({"name": "x", "isolate": "svc"})), false),
        vec![issue("isolate must be an object", vec![key("isolate")])]
    );
    assert_eq!(
        validate_options(
            &opts(json!({"name": "x", "isolate": {"a": false, "b": 2, "c": "ok", "d": true}})),
            false
        ),
        vec![
            issue(
                "isolate.a must be true or a string",
                vec![key("isolate"), key("a")]
            ),
            issue(
                "isolate.b must be true or a string",
                vec![key("isolate"), key("b")]
            ),
        ]
    );

    // 不是对象：一条根路径 issue。
    assert_eq!(
        validate_options(&opts(json!([1, 2])), true),
        vec![issue("entry must be an object", Vec::new())]
    );
}

#[test]
fn deep_validation_walks_group_children_with_config_paths() {
    let group = opts(json!({
        "name": "g",
        "group": true,
        "config": [
            {"name": "ok"},
            {"name": "bad", "disabled": "yes", "inject": [1]},
            {"name": "nested", "group": true, "config": [{"name": "leaf", "group": true}]}
        ]
    }));

    // deep = false：只看这一行（config 是数组就过），不下钻。
    assert_eq!(validate_options(&group, false), Vec::new());

    // deep = true：子条目逐条校验，路径前缀 config, <i>；嵌套 group 继续下钻。
    assert_eq!(
        validate_options(&group, true),
        vec![
            issue(
                "disabled must be a boolean",
                vec![key("config"), index(1), key("disabled")]
            ),
            issue(
                "inject.0 must be a string",
                vec![key("config"), index(1), key("inject"), index(0)]
            ),
            issue(
                "config is required",
                vec![
                    key("config"),
                    index(2),
                    key("config"),
                    index(0),
                    key("config")
                ]
            ),
        ]
    );

    // group 子条目不是对象同样按位置报。
    let bad_child = opts(json!({"name": "g", "group": true, "config": ["row"]}));
    assert_eq!(
        validate_options(&bad_child, true),
        vec![issue(
            "entry must be an object",
            vec![key("config"), index(0)]
        )]
    );
}

#[test]
fn format_issues_matches_the_dsh_shape_with_and_without_locate() {
    let issues = vec![
        issue("disabled must be a boolean", vec![key("disabled")]),
        issue(
            "isolate.svc must be true or a string",
            vec![key("isolate"), key("svc")],
        ),
        issue(
            "name is required",
            vec![key("config"), index(0), key("name")],
        ),
    ];

    // 无 Locate：路径点分打印（数组下标也点分，对齐 dsh 的 path.map(String).join('.')）。
    assert_eq!(format_option_path(&issues[2].path), "config.0.name");
    assert_eq!(
        format_issues("invalid entry options", &issues, None),
        "invalid entry options:\n  - disabled must be a boolean (at disabled)\n  - isolate.svc must be true or a string (at isolate.svc)\n  - name is required (at config.0.name)"
    );

    // 有 Locate：路径 + file:line:column；查不到位置的 issue 只打路径。
    let locate = |path: &[PathSeg]| -> Option<SourceLocation> {
        match path {
            [segment] if segment == &key("disabled") => Some(SourceLocation {
                filename: "rows.yml".to_owned(),
                line: 3,
                column: 13,
            }),
            [first, second] if first == &key("isolate") && second == &key("svc") => {
                Some(SourceLocation {
                    filename: "rows.yml".to_owned(),
                    line: 4,
                    column: 11,
                })
            }
            _ => None,
        }
    };
    let locate_ref: &Locate<'_> = &locate;
    let error = EntryValidationError::new(issues.clone());
    assert_eq!(
        error.format(Some(locate_ref)),
        "invalid entry options:\n  - disabled must be a boolean (at disabled, rows.yml:3:13)\n  - isolate.svc must be true or a string (at isolate.svc, rows.yml:4:11)\n  - name is required (at config.0.name)"
    );

    // Display 就是无 Locate 的 formatIssues 形状；根路径的 issue 没有 (at ...) 后缀。
    assert_eq!(error.to_string(), error.format(None));
    assert_eq!(
        format_issue("entry must be an object", None, None),
        "  - entry must be an object"
    );
}

#[test]
fn options_merge_deletes_nulls_and_sort_keys_orders_like_dsh() {
    let mut options = opts(json!({
        "name": "x",
        "config": {"a": 1},
        "disabled": true,
        "zeta": 1,
        "alpha": 2
    }));
    let patch = opts(json!({
        "disabled": null,
        "config": {"a": 2},
        "name": "ignored-by-merge",
        "new": 3
    }));
    options.merge(&patch);
    assert!(!options.disabled());
    assert_eq!(options.get("disabled"), None);
    assert_eq!(options.name(), Some("ignored-by-merge"));
    assert_eq!(options.get("new"), Some(&ConfigValue::Int(3)));
    assert_eq!(
        options.config().map(ConfigValue::to_json),
        Some(json!({"a": 2}))
    );

    options.set_id("id1");
    assert_eq!(options.id(), Some("id1"));
    options.sort_keys();
    let keys: Vec<&str> = options
        .as_object()
        .expect("object")
        .keys()
        .collect::<Vec<_>>();
    assert_eq!(keys, vec!["id", "name", "alpha", "new", "zeta", "config"]);

    // 未知字段原样保留、保序（extra 只挑已知键以外的）。
    let extra = options.extra();
    assert_eq!(
        extra.keys().collect::<Vec<_>>(),
        vec!["alpha", "new", "zeta"]
    );

    // strip_keys：update 的局部选项不参与 id / name。
    let mut patch = opts(json!({"id": "other", "name": "bad", "disabled": true}));
    patch.strip_keys(&["id", "name"]);
    assert_eq!(patch.id(), None);
    assert_eq!(patch.name(), None);
    assert!(patch.disabled());
}

fn id_of(value: &ConfigValue) -> String {
    match value {
        ConfigValue::Str(text) => text.to_string(),
        other => panic!("expected a string id, got {other:?}"),
    }
}

fn is_eight_hex(id: &str) -> bool {
    id.len() == 8 && id.chars().all(|character| character.is_ascii_hexdigit())
}

#[test]
fn anonymous_ids_are_eight_hex_unique_and_reused_by_shape_and_parent() {
    let mut ids = AnonymousIds::new();
    let mut first = vec![
        opts(json!({"name": "a", "config": {"v": 1}})),
        opts(json!({"name": "b"})),
    ];
    ids.assign(&mut first, None, &|_| false);
    let a_id = first[0].id().expect("assigned id").to_owned();
    let b_id = first[1].id().expect("assigned id").to_owned();
    assert!(is_eight_hex(&a_id), "id {a_id} should be eight hex digits");
    assert!(is_eight_hex(&b_id), "id {b_id} should be eight hex digits");
    assert_ne!(a_id, b_id);

    // 改邻居 + 同形状同父：旧 id 复用（改邻居不会把它重挂）；新邻居拿新 id。
    let mut second = vec![
        opts(json!({"name": "neighbor", "config": {"v": 9}})),
        opts(json!({"name": "a", "config": {"v": 1}})),
    ];
    ids.assign(&mut second, None, &|_| false);
    assert_eq!(second[1].id(), Some(a_id.as_str()));
    let neighbor_id = second[0].id().expect("assigned id").to_owned();
    assert!(is_eight_hex(&neighbor_id));
    assert_ne!(neighbor_id, a_id);
    assert_ne!(neighbor_id, b_id);

    // 形状变了（config 不同）：不复用。
    let mut third = vec![opts(json!({"name": "a", "config": {"v": 2}}))];
    ids.assign(&mut third, None, &|_| false);
    let changed_id = third[0].id().expect("assigned id").to_owned();
    assert_ne!(changed_id, a_id);

    // 显式 id 不动；不会占用已显式给出的 id。
    let mut explicit = vec![
        opts(json!({"id": "fixed", "name": "a", "config": {"v": 1}})),
        opts(json!({"name": "a", "config": {"v": 1}})),
    ];
    ids.assign(&mut explicit, None, &|_| false);
    assert_eq!(explicit[0].id(), Some("fixed"));
    let fresh = explicit[1].id().expect("assigned id").to_owned();
    assert_ne!(fresh, "fixed");
    assert!(is_eight_hex(&fresh));
}

#[test]
fn anonymous_ids_respect_the_used_callback_and_group_parents() {
    // used 回调说「这个 id 已被外部占用」时，不复用旧 id（也不分配同一个）。
    let mut ids = AnonymousIds::new();
    let mut one = vec![opts(json!({"name": "same", "config": {"v": 1}}))];
    ids.assign(&mut one, None, &|_| false);
    let first_id = one[0].id().expect("assigned id").to_owned();
    let mut again = vec![opts(json!({"name": "same", "config": {"v": 1}}))];
    ids.assign(&mut again, None, &|candidate| candidate == first_id);
    let second_id = again[0].id().expect("assigned id").to_owned();
    assert_ne!(second_id, first_id);
    assert!(is_eight_hex(&second_id));

    // group 子条目：父组 id 不同即使形状相同也不复用；同父同形状下一轮复用。
    let mut ids = AnonymousIds::new();
    let mut nested = vec![
        opts(json!({"name": "g", "group": true, "config": [{"name": "child"}]})),
        opts(json!({"name": "child"})),
    ];
    ids.assign(&mut nested, None, &|_| false);
    let group_id = nested[0].id().expect("assigned id").to_owned();
    let child_id = id_of(
        nested[0]
            .get("config")
            .and_then(|config| config.index(0))
            .and_then(|child| child.get("id"))
            .expect("child id"),
    );
    let top_child_id = nested[1].id().expect("assigned id").to_owned();
    assert!(is_eight_hex(&group_id));
    assert!(is_eight_hex(&child_id));
    assert_ne!(child_id, top_child_id, "不同父（group vs 根）不复用");

    // 第二轮：同父同形状 → 组 id 与子 id 都复用；新增的顶层匿名条目拿新 id。
    let mut nested_again = vec![
        opts(json!({"name": "g", "group": true, "config": [{"name": "child"}]})),
        opts(json!({"name": "fresh", "config": {"v": 1}})),
    ];
    ids.assign(&mut nested_again, None, &|_| false);
    assert_eq!(nested_again[0].id(), Some(group_id.as_str()));
    assert_eq!(
        id_of(
            nested_again[0]
                .get("config")
                .and_then(|config| config.index(0))
                .and_then(|child| child.get("id"))
                .expect("child id")
        ),
        child_id
    );
    let fresh = nested_again[1].id().expect("assigned id").to_owned();
    assert!(is_eight_hex(&fresh));
    assert_ne!(fresh, group_id);
    assert_ne!(fresh, top_child_id);
}
