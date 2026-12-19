//! 「只差 volatile」比较器（K11、T-DIFF-01–11）：`equal_except_volatile`。
//!
//! 对应 dsh 的 `vendor/loader/src/config/diff.ts`：按 schema 元数据递归比较两份**原始**配置，
//! 把 schema 声明的 volatile 字段一律视为相等；不执行 schema 回调、不校验、不改输入（T-DIFF-01）。
//! 没有 schema 时严格按 raw 值比较。
//!
//! Rust 的 `SchemaNode` 是值树（递归只能经 `Lazy`，而 `Lazy` 在比较里按非 object 保守退回
//! raw 严格比较），没有 dsh 的 schema 环，所以 dsh 的 `ancestors` 守卫在这里不需要（T-DIFF-06）。

use serde_json::{Map, Value};

use super::node::{SchemaKind, SchemaNode};

/// 比较两份原始配置是否「只差 volatile 字段」（K11 的比较器）。
///
/// - `schema.meta.volatile` 的节点一律视为相等；
/// - `object` 节点逐键比较，缺键按节点默认值补；
/// - 其它形状（或 `schema` 为 `None`）退回 `serde_json::Value` 的严格深比较；
/// - 形如 `{"__jsExpr": "..."}` 的对象是父表达式标记，不当记录看待、按 raw 严格比较（T-DIFF-08）。
pub fn equal_except_volatile(previous: &Value, next: &Value, schema: Option<&SchemaNode>) -> bool {
    equal_node(previous, next, schema)
}

fn equal_node(previous: &Value, next: &Value, schema: Option<&SchemaNode>) -> bool {
    let Some(schema) = schema else {
        return previous == next;
    };
    if schema.meta.volatile {
        return true;
    }
    let SchemaKind::Object(fields) = &schema.kind else {
        return previous == next;
    };
    // dsh: `const left = a ?? schema.meta?.default`：空值按节点的默认值补。
    let left = if previous.is_null() {
        schema.meta.default.clone().unwrap_or(Value::Null)
    } else {
        previous.clone()
    };
    let right = if next.is_null() {
        schema.meta.default.clone().unwrap_or(Value::Null)
    } else {
        next.clone()
    };
    let (Some(left_map), Some(right_map)) = (as_record(&left), as_record(&right)) else {
        return left == right;
    };
    let mut keys: Vec<&String> = left_map.keys().collect();
    for key in right_map.keys() {
        if !left_map.contains_key(key) {
            keys.push(key);
        }
    }
    keys.into_iter().all(|key| {
        let left_item = left_map.get(key).cloned().unwrap_or(Value::Null);
        let right_item = right_map.get(key).cloned().unwrap_or(Value::Null);
        let field = fields
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, child)| child);
        equal_node(&left_item, &right_item, field)
    })
}

/// `isRecord`：普通对象；`{"__jsExpr": "..."}` 这种父表达式标记不算（T-DIFF-08）。
fn as_record(value: &Value) -> Option<&Map<String, Value>> {
    match value {
        Value::Object(map) if !is_js_expr(map) => Some(map),
        _ => None,
    }
}

/// `isJsExpr`：`{"__jsExpr": "<字符串>"}` 是 loader 的父表达式标记。
fn is_js_expr(map: &Map<String, Value>) -> bool {
    matches!(map.get("__jsExpr"), Some(Value::String(_)))
}
