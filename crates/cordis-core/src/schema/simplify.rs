//! 回写形状：`schema::simplify`（S10、S22、D-M2-06）。
//!
//! 对应 dsh 的 `Schema.prototype.simplify`：等于默认值的字段不落盘（Rust 用 `None` 表示，
//! 不用 null 哨兵）；volatile 节点取快照值（Rust 侧传入的 `value` 已经是可序列化内容，
//! 引用在类型层）；object / dict / array / tuple / intersect / union 的递归口径照搬 dsh。
//!
//! **dict 的默认比较用 strict**（按 dsh 源码 `deepEqual(value, default, type === 'dict')`）：
//! 缺键 ≠ null（`{"a":"x"}` 与 `{"a":"x","b":null}` 不相等）；其它节点按非 strict 口径
//! （缺键 ≡ null）。账本 S10 已同步改准（2026-12-18）。
//!
//! **不落盘的两层含义**：
//! - 顶层（`Option<Value>::None`）＝该节点等于默认值，写回层据此删键（S22）；
//! - 容器内部的「等于默认」按 dsh 的写法落成 `null`：object 丢键，dict / array / tuple 保留
//!   `null`（回读时 `null` 会再次触发默认值，语义不变）。

use serde_json::{Map, Value};

use super::node::{SchemaKind, SchemaNode};
use super::resolve::{resolve, ResolveOptions};

/// 把校验后的值简化成可写回形状；`None` 表示这个节点等于默认值、不落盘（S10、S22）。
///
/// `value` 是可序列化形状（volatile 路径上是快照内容值，由 `Config::to_raw` 给出）。
pub fn simplify(schema: &SchemaNode, value: &Value) -> Option<Value> {
    simplify_node(schema, value)
}

fn simplify_node(schema: &SchemaNode, value: &Value) -> Option<Value> {
    let default = schema.meta.default.clone().unwrap_or(Value::Null);
    // dsh：deepEqual(value, default, type === 'dict') —— 只有 dict 节点用 strict。
    let strict = matches!(schema.kind, SchemaKind::Dict { .. });
    if json_eq(value, &default, strict) {
        return None;
    }
    if value.is_null() {
        return Some(Value::Null);
    }
    match &schema.kind {
        SchemaKind::Object(fields) => {
            let Some(map) = value.as_object() else {
                return Some(value.clone());
            };
            let mut result = Map::new();
            for (key, item) in map {
                // 未声明的键在 dsh 里 `schema` 为空 → `item` 是 null（空值）→ 丢弃。
                let field = fields
                    .iter()
                    .find(|(name, _)| name == key)
                    .map(|(_, child)| child);
                let Some(item) = field.and_then(|field| simplify_node(field, item)) else {
                    continue;
                };
                if !item.is_null() {
                    result.insert(key.clone(), item);
                }
            }
            let result = Value::Object(result);
            if json_eq(&result, &default, false) {
                return None;
            }
            Some(result)
        }
        SchemaKind::Dict { inner, .. } => {
            let Some(map) = value.as_object() else {
                return Some(value.clone());
            };
            let mut result = Map::new();
            for (key, item) in map {
                // dsh 的 dict 不丢键：等于默认的值落成 null，回读时仍落到默认值。
                let simplified = simplify_node(inner, item).unwrap_or(Value::Null);
                result.insert(key.clone(), simplified);
            }
            let result = Value::Object(result);
            if json_eq(&result, &default, true) {
                return None;
            }
            Some(result)
        }
        SchemaKind::Array(inner) => {
            let Some(list) = value.as_array() else {
                return Some(value.clone());
            };
            Some(Value::Array(
                list.iter()
                    .map(|item| simplify_node(inner, item).unwrap_or(Value::Null))
                    .collect(),
            ))
        }
        SchemaKind::Tuple(list_schema) => {
            let Some(list) = value.as_array() else {
                return Some(value.clone());
            };
            Some(Value::Array(
                list.iter()
                    .enumerate()
                    .map(|(index, item)| match list_schema.get(index) {
                        Some(inner) => simplify_node(inner, item).unwrap_or(Value::Null),
                        None => item.clone(),
                    })
                    .collect(),
            ))
        }
        SchemaKind::Intersect(list_schema) => {
            // 各支合并：后支覆盖先支（对应 `Object.assign(result, item.simplify(value))`）。
            let mut result = Map::new();
            for branch in list_schema {
                if let Some(Value::Object(map)) = simplify_node(branch, value) {
                    for (key, item) in map {
                        result.insert(key, item);
                    }
                }
            }
            Some(Value::Object(result))
        }
        SchemaKind::Union(list_schema) => {
            // 取第一个能解析的分支递归；全不行就原样返回。
            for branch in list_schema {
                if resolve(branch, value, &ResolveOptions::default()).is_ok() {
                    return simplify_node(branch, value);
                }
            }
            Some(value.clone())
        }
        SchemaKind::Any
        | SchemaKind::Never
        | SchemaKind::Const(_)
        | SchemaKind::String
        | SchemaKind::Number
        | SchemaKind::Boolean
        | SchemaKind::Transform { .. }
        | SchemaKind::Lazy { .. } => Some(value.clone()),
    }
}

/// 深比较（dsh `deepEqual(a, b, strict)` 的口径）：对象键序无关、数组有序、标量按值相等。
///
/// `strict = false`：缺键等价于 null；`strict = true`：缺键 ≠ null（键集合必须一致）。
fn json_eq(left: &Value, right: &Value, strict: bool) -> bool {
    if left == right {
        return true;
    }
    match (left, right) {
        (Value::Object(left_map), Value::Object(right_map)) => {
            if strict {
                if left_map.len() != right_map.len() {
                    return false;
                }
                return left_map.iter().all(|(key, left_item)| {
                    right_map
                        .get(key)
                        .is_some_and(|right_item| json_eq(left_item, right_item, true))
                });
            }
            left_map
                .keys()
                .chain(right_map.keys().filter(|key| !left_map.contains_key(*key)))
                .all(|key| {
                    let left_item = left_map.get(key).cloned().unwrap_or(Value::Null);
                    let right_item = right_map.get(key).cloned().unwrap_or(Value::Null);
                    json_eq(&left_item, &right_item, false)
                })
        }
        (Value::Array(left_list), Value::Array(right_list)) => {
            left_list.len() == right_list.len()
                && left_list
                    .iter()
                    .zip(right_list.iter())
                    .all(|(left_item, right_item)| json_eq(left_item, right_item, strict))
        }
        _ => false,
    }
}
