//! 配置 diff 比较器用例：T-DIFF-01–11（docs/test-baseline.md §2.2，
//! 来源 scripts/loader-config-diff.spec.ts）。
//!
//! 语义来源：docs/parity-schema.md §1 的 S11 / D-M2-05；设计 §8.2 的 equal_except_volatile。
//! 比较器只读 schema 元数据：不执行 Transform 回调、不校验、不改输入。

use std::cell::Cell;
use std::rc::Rc;

use cordis_core::schema::{equal_except_volatile, SchemaNode, TransformCallback, ValidationError};
use serde_json::{json, Map, Value};

fn callback<F>(run: F) -> Rc<TransformCallback>
where
    F: Fn(&Value) -> Result<Value, ValidationError> + 'static,
{
    Rc::new(run)
}

// ---------- T-DIFF-01 ----------

#[test]
fn t_diff_01_ignores_volatile_fields_in_raw_inputs_without_running_callbacks() {
    let calls = Rc::new(Cell::new(0usize));
    let counter = calls.clone();
    let validate = callback(move |value| {
        counter.set(counter.get() + 1);
        Ok(json!(value.as_str().unwrap_or_default().trim()))
    });
    let schema = SchemaNode::object([
        (
            "title",
            SchemaNode::transform(SchemaNode::string(), validate).volatile(),
        ),
        ("fixed", SchemaNode::string()),
    ]);
    let previous = json!({"title": "old", "fixed": "same"});
    let next = json!({"title": "new", "fixed": "same"});
    assert!(equal_except_volatile(&previous, &next, Some(&schema)));
    assert!(equal_except_volatile(&previous, &next, Some(&schema)));
    assert_eq!(calls.get(), 0, "比较不执行 schema 回调");
    assert_eq!(previous["title"], json!("old"), "输入没有被改");
    assert_eq!(next["title"], json!("new"), "输入没有被改");

    // 会抛错的回调在比较里也不跑
    let bomb = callback(|_| Err(ValidationError::new("must not run")));
    let bomb_schema = SchemaNode::object([(
        "title",
        SchemaNode::transform(SchemaNode::string(), bomb).volatile(),
    )]);
    assert!(equal_except_volatile(
        &json!({"title": "a"}),
        &json!({"title": "b"}),
        Some(&bomb_schema)
    ));
}

// ---------- T-DIFF-02 ----------

#[test]
fn t_diff_02_ignores_absent_nested_and_whole_container_volatile_fields() {
    let schema = SchemaNode::object([
        (
            "nested",
            SchemaNode::object([("value", SchemaNode::string().volatile())]),
        ),
        (
            "block",
            SchemaNode::object([("title", SchemaNode::string())]).volatile(),
        ),
        ("list", SchemaNode::array(SchemaNode::string()).volatile()),
        (
            "choice",
            SchemaNode::union(vec![SchemaNode::string(), SchemaNode::number()]).volatile(),
        ),
    ]);
    let next = json!({
        "nested": {"value": "new"},
        "block": {"title": "new"},
        "list": ["new"],
        "choice": 1,
    });
    assert!(equal_except_volatile(&json!({}), &next, Some(&schema)));
    assert!(equal_except_volatile(&next, &json!({}), Some(&schema)));
    assert!(equal_except_volatile(
        &json!("old"),
        &json!("new"),
        Some(&SchemaNode::string().volatile())
    ));
    // 序列化往返后的 schema 同样成立
    let restored = SchemaNode::from_json(&schema.to_json()).expect("schema 往返");
    assert!(equal_except_volatile(&json!({}), &next, Some(&restored)));
}

// ---------- T-DIFF-03 ----------

#[test]
fn t_diff_03_preserves_ordinary_unknown_fields_object_defaults_and_parent_expressions() {
    let schema = SchemaNode::object([(
        "nested",
        SchemaNode::object([
            ("live", SchemaNode::string().volatile()),
            ("fixed", SchemaNode::string()),
        ])
        .default_value(json!({"fixed": "default"})),
    )]);
    assert!(equal_except_volatile(
        &json!({}),
        &json!({"nested": {"live": "new", "fixed": "default"}}),
        Some(&schema)
    ));
    assert!(!equal_except_volatile(
        &json!({}),
        &json!({"nested": {"live": "new"}}),
        Some(&schema)
    ));
    assert!(!equal_except_volatile(
        &json!({}),
        &json!({"unknown": "new"}),
        Some(&schema)
    ));
    // 父表达式标记（__jsExpr）按 raw 严格比较（不被当作记录）
    assert!(!equal_except_volatile(
        &json!({"nested": {"__jsExpr": "source.a"}}),
        &json!({"nested": {"__jsExpr": "source.b"}}),
        Some(&schema)
    ));
    // 一边是记录、一边不是：退回 raw 严格比较
    assert!(!equal_except_volatile(
        &json!({"nested": "invalid"}),
        &json!({"nested": {"live": "new"}}),
        Some(&schema)
    ));
    // dsh 的 Date 在 Rust 侧是数字；不同值仍被检出
    assert!(!equal_except_volatile(
        &json!({"nested": 0}),
        &json!({"nested": 1}),
        Some(&schema)
    ));
    assert!(!equal_except_volatile(
        &json!({"nested": []}),
        &json!({"nested": ["new"]}),
        Some(&schema)
    ));
}

// ---------- T-DIFF-04 ----------

#[test]
fn t_diff_04_keeps_ordinary_raw_changes_even_if_validation_would_normalize() {
    let calls = Rc::new(Cell::new(0usize));
    let counter = calls.clone();
    let normalize = callback(move |_| {
        counter.set(counter.get() + 1);
        Ok(json!("same"))
    });
    let schema = SchemaNode::object([
        (
            "fixed",
            SchemaNode::transform(SchemaNode::string(), normalize),
        ),
        ("live", SchemaNode::string().volatile()),
    ]);
    assert!(!equal_except_volatile(
        &json!({"fixed": "first"}),
        &json!({"fixed": "second"}),
        Some(&schema)
    ));
    assert_eq!(calls.get(), 0, "比较不执行归一化回调");

    // 没有 schema（dsh 的「不是本 schema」形状）按 raw 严格比较；非 object 的 schema 同样退回 raw
    assert!(!equal_except_volatile(
        &json!("first"),
        &json!("second"),
        None
    ));
    assert!(!equal_except_volatile(
        &json!("first"),
        &json!("second"),
        Some(&SchemaNode::string())
    ));
    assert!(!equal_except_volatile(
        &json!("first"),
        &json!("second"),
        Some(&SchemaNode::any())
    ));
}

// ---------- T-DIFF-05 ----------

#[test]
fn t_diff_05_compares_raw_values_strictly_without_a_schema() {
    // dsh 的 undefined 在 Rust 没有；对应的是 null 与缺失键 / 缺元素的严格区分
    assert!(!equal_except_volatile(&json!([null]), &json!([]), None));
    assert!(!equal_except_volatile(
        &json!({"a": null}),
        &json!({}),
        None
    ));
    assert!(!equal_except_volatile(&json!(null), &json!(0), None));
    assert!(equal_except_volatile(
        &json!({"fixed": "same"}),
        &json!({"fixed": "same"}),
        None
    ));
    assert!(!equal_except_volatile(
        &json!({"list": [null]}),
        &json!({"list": ["new"]}),
        None
    ));
}

// ---------- T-DIFF-06 ----------

fn recursive_schema() -> SchemaNode {
    SchemaNode::object([
        ("value", SchemaNode::string()),
        ("child", SchemaNode::lazy(Rc::new(recursive_schema))),
    ])
}

#[test]
fn t_diff_06_compares_recursive_schemas_conservatively_and_shared_nodes_per_path() {
    // 递归 schema（经 Lazy）：Lazy 按非 object 保守退回 raw 严格比较
    assert!(!equal_except_volatile(
        &json!({"value": "old"}),
        &json!({"value": "new"}),
        Some(&recursive_schema())
    ));
    assert!(equal_except_volatile(
        &json!({"value": "same"}),
        &json!({"value": "same"}),
        Some(&recursive_schema())
    ));

    // 共享的 schema 节点按路径各自访问（同一份 schema 用在两个字段上）
    let shared = SchemaNode::object([("value", SchemaNode::string().volatile())]);
    let schema = SchemaNode::object([("first", shared.clone()), ("second", shared)]);
    assert!(equal_except_volatile(
        &json!({}),
        &json!({"first": {"value": "one"}, "second": {"value": "two"}}),
        Some(&schema)
    ));

    // 共享节点里的普通字段仍参与比较（两个路径各自判）
    let shared_fixed = SchemaNode::object([
        ("value", SchemaNode::string().volatile()),
        ("fixed", SchemaNode::string()),
    ]);
    let schema = SchemaNode::object([("first", shared_fixed.clone()), ("second", shared_fixed)]);
    assert!(!equal_except_volatile(
        &json!({"first": {"fixed": "a"}, "second": {"fixed": "same"}}),
        &json!({"first": {"fixed": "b"}, "second": {"fixed": "same"}}),
        Some(&schema)
    ));
    assert!(equal_except_volatile(
        &json!({"first": {"fixed": "same"}, "second": {"fixed": "same"}}),
        &json!({"first": {"fixed": "same"}, "second": {"fixed": "same"}}),
        Some(&schema)
    ));
    // 共享节点缺省时按节点默认值补（object 默认 {}），两个路径互不影响
    assert!(!equal_except_volatile(
        &json!({"first": {"fixed": "same"}}),
        &json!({"first": {"fixed": "same"}, "second": {"fixed": "changed"}}),
        Some(&schema)
    ));
}

// ---------- T-DIFF-07 ----------

#[test]
fn t_diff_07_equates_absent_objects_with_defaults_while_preserving_ordinary_differences() {
    let schema = SchemaNode::object([(
        "nested",
        SchemaNode::object([("fixed", SchemaNode::string())])
            .default_value(json!({"fixed": "default"})),
    )]);
    assert!(equal_except_volatile(
        &Value::Null,
        &json!({}),
        Some(&schema)
    ));
    assert!(equal_except_volatile(
        &json!({}),
        &Value::Null,
        Some(&schema)
    ));
    assert!(equal_except_volatile(
        &json!({"nested": null}),
        &json!({"nested": {"fixed": "default"}}),
        Some(&schema)
    ));
    assert!(!equal_except_volatile(
        &json!({}),
        &json!({"nested": {"fixed": "changed"}}),
        Some(&schema)
    ));
    assert!(!equal_except_volatile(
        &json!({}),
        &json!({"nested": {}}),
        Some(&schema)
    ));
}

// ---------- T-DIFF-08 ----------

#[test]
fn t_diff_08_preserves_parent_expression_edits() {
    let schema = SchemaNode::object([("__jsExpr", SchemaNode::string().volatile())]);
    assert!(!equal_except_volatile(
        &json!({"__jsExpr": "first"}),
        &json!({"__jsExpr": "second"}),
        Some(&schema)
    ));
    assert!(equal_except_volatile(
        &json!({"__jsExpr": "first"}),
        &json!({"__jsExpr": "first"}),
        Some(&schema)
    ));
    // 嵌在普通对象里的 __jsExpr 标记同样按 raw 严格比较
    let nested = SchemaNode::object([(
        "nested",
        SchemaNode::object([("live", SchemaNode::string().volatile())]),
    )]);
    assert!(!equal_except_volatile(
        &json!({"nested": {"__jsExpr": "a"}}),
        &json!({"nested": {"__jsExpr": "b"}}),
        Some(&nested)
    ));
    assert!(equal_except_volatile(
        &json!({"nested": {"__jsExpr": "a"}}),
        &json!({"nested": {"__jsExpr": "a"}}),
        Some(&nested)
    ));
}

// ---------- T-DIFF-09 ----------

#[test]
fn t_diff_09_detects_ordinary_array_edits_in_both_directions() {
    let schema = SchemaNode::object([
        ("list", SchemaNode::array(SchemaNode::string())),
        ("live", SchemaNode::string().volatile()),
    ]);
    let before = json!({"list": [null], "live": "before"});
    let after = json!({"list": ["new"], "live": "after"});
    assert!(!equal_except_volatile(&before, &after, Some(&schema)));
    assert!(!equal_except_volatile(&after, &before, Some(&schema)));
    // 空槽 vs 缺元素（长度不同）两个方向都检出
    let empty = json!({"list": [], "live": "before"});
    assert!(!equal_except_volatile(&before, &empty, Some(&schema)));
    assert!(!equal_except_volatile(&empty, &before, Some(&schema)));
    // 只有 volatile 变 → 相等
    assert!(equal_except_volatile(
        &before,
        &json!({"list": [null], "live": "after"}),
        Some(&schema)
    ));
}

// ---------- T-DIFF-10 ----------

#[test]
fn t_diff_10_compares_unknown_fields_matching_prototype_names() {
    let schema = SchemaNode::object([("live", SchemaNode::string().volatile())]);
    // Rust 的 Map 没有 Object 原型链：这三个名字就是普通未知字段，按 raw 严格比较。
    for name in ["constructor", "toString", "__proto__"] {
        let previous = Value::Object(Map::from_iter([
            (name.to_string(), json!("first")),
            ("live".to_string(), json!("old")),
        ]));
        let next = Value::Object(Map::from_iter([
            (name.to_string(), json!("second")),
            ("live".to_string(), json!("new")),
        ]));
        assert!(
            !equal_except_volatile(&previous, &next, Some(&schema)),
            "{name} 的普通改动要能被检出"
        );
        let same = Value::Object(Map::from_iter([
            (name.to_string(), json!("first")),
            ("live".to_string(), json!("new")),
        ]));
        assert!(
            equal_except_volatile(&previous, &same, Some(&schema)),
            "{name} 相同、只有 volatile 变 → 相等"
        );
    }
}

// ---------- T-DIFF-11 ----------

#[test]
fn t_diff_11_compares_metadata_free_serialized_schema_nodes() {
    let schema = SchemaNode::from_json(&json!({
        "type": "object",
        "dict": {
            "nested": {
                "type": "object",
                "dict": {"enabled": {"type": "boolean"}}
            }
        }
    }))
    .expect("无元数据 schema");
    assert!(!equal_except_volatile(
        &json!({"nested": {"enabled": true}}),
        &json!({"nested": {"enabled": false}}),
        Some(&schema)
    ));
    assert!(equal_except_volatile(
        &json!({"nested": {"enabled": true}}),
        &json!({"nested": {"enabled": true}}),
        Some(&schema)
    ));
}
