//! 共享配置值 [`ConfigValue`] 的语义断言：账本 S21、设计 §6.7 / D-M2-19、A-2。

use std::rc::Rc;

use cordis_loader::value::{ConfigObject, ConfigValue};
use serde_json::json;

/// 整数与浮点分开存：`1` 与 `1.0` 不互变（这是与 JS 的有意差异，账本 S21）。
#[test]
fn integer_and_float_are_distinct_values() {
    let one = ConfigValue::Int(1);
    let one_point_zero = ConfigValue::Float(1.0);
    assert_ne!(one, one_point_zero);
    // 到 JSON 边界也不互变：序列化形态一个是 1、一个是 1.0。
    assert_eq!(one.to_json().to_string(), "1");
    assert_eq!(one_point_zero.to_json().to_string(), "1.0");
}

/// 共享身份可观察：同一个 `Rc` 节点被两处引用时 identity 相同，各造一份则不同。
#[test]
fn shared_nodes_share_identity() {
    let shared = ConfigValue::object(ConfigObject::from_iter([(
        Rc::from("value"),
        ConfigValue::Int(1),
    )]));
    let document = ConfigValue::array(vec![
        shared.clone(),
        shared.clone(),
        ConfigValue::object(ConfigObject::new()),
    ]);
    let items = match &document {
        ConfigValue::Array(items) => items,
        other => panic!("expected array, got {other:?}"),
    };
    assert_eq!(items[0].identity(), items[1].identity());
    assert!(items[0].identity().is_some());
    assert_ne!(items[0].identity(), items[2].identity());
    // 标量没有可共享的节点。
    assert_eq!(ConfigValue::Int(1).identity(), None);
    assert_eq!(ConfigValue::Null.identity(), None);
}

/// 对象的插入序：已存在的键原位替换（顺序不变），新键追加；等值按「键序无关」比。
#[test]
fn object_preserves_insertion_order() {
    let mut object = ConfigObject::new();
    assert!(object.insert("b", ConfigValue::Int(1)).is_none());
    assert!(object.insert("a", ConfigValue::Int(2)).is_none());
    assert_eq!(
        object.insert("b", ConfigValue::Int(3)),
        Some(ConfigValue::Int(1))
    );
    assert_eq!(object.keys().collect::<Vec<_>>(), ["b", "a"]);
    assert_eq!(object.get("b"), Some(&ConfigValue::Int(3)));
    assert!(object.contains_key("a"));
    assert!(!object.contains_key("c"));
    assert_eq!(object.len(), 2);

    let same_other_order = ConfigObject::from_iter([
        (Rc::from("a"), ConfigValue::Int(2)),
        (Rc::from("b"), ConfigValue::Int(3)),
    ]);
    assert_eq!(object, same_other_order);
    let different = ConfigObject::from_iter([
        (Rc::from("a"), ConfigValue::Int(2)),
        (Rc::from("b"), ConfigValue::Int(4)),
    ]);
    assert_ne!(object, different);
}

/// 到 `serde_json::Value` 的边界转换显式（`to_json` / `from_json`），往返不改变值。
#[test]
fn json_boundary_is_explicit() {
    let mut nested = ConfigObject::new();
    nested.insert(
        "list",
        ConfigValue::array(vec![
            ConfigValue::Int(1),
            ConfigValue::Float(2.5),
            ConfigValue::Bool(true),
        ]),
    );
    nested.insert("text", ConfigValue::str("x"));
    nested.insert("none", ConfigValue::Null);
    let value = ConfigValue::object(nested);
    let json = value.to_json();
    assert_eq!(
        json,
        json!({"list": [1, 2.5, true], "text": "x", "none": null})
    );
    assert_eq!(ConfigValue::from_json(&json), value);
    // 非对象 / 非数组取键取下标都返回 None。
    assert_eq!(value.get("text"), Some(&ConfigValue::str("x")));
    assert_eq!(value.get("missing"), None);
    assert_eq!(value.index(0), None);
    assert_eq!(
        ConfigValue::array(vec![ConfigValue::Int(7)]).index(0),
        Some(&ConfigValue::Int(7))
    );
}

/// JSON 里没有 `inf` / `nan`：非有限浮点落成 null（与 JS 的 `JSON.stringify` 一致，账本 D-M2-05）。
#[test]
fn non_finite_floats_become_null_across_the_boundary() {
    assert_eq!(
        ConfigValue::Float(f64::INFINITY).to_json(),
        serde_json::Value::Null
    );
    assert_eq!(
        ConfigValue::Float(f64::NAN).to_json(),
        serde_json::Value::Null
    );
    // 反过来：JSON 的整数还是 Int、小数还是 Float。
    assert_eq!(ConfigValue::from_json(&json!(1)), ConfigValue::Int(1));
    assert_eq!(ConfigValue::from_json(&json!(1.5)), ConfigValue::Float(1.5));
}
