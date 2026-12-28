//! JSON Schema 闭环关键字表与值校验（纯算法层；方案 §5.2 / D-P1-05-07；账本 P105-B4 / B5）。
//!
//! 闭集 = **8 个约束 + 4 个注解**（上游 `CONSTRAINT_KEYWORDS` / `ANNOTATION_KEYWORDS` 逐项照搬）：
//! 约束 `type` / `oneOf` / `properties` / `required` / `additionalProperties` / `items` /
//! `enum` / `const`，注解 `description` / `title` / `default` / `examples`。
//!
//! 两个纯函数：
//!
//! - [`assert_supported_schema`]：**注册时**调（`try_define_tool` 里）。多余关键字、`oneOf` 与
//!   `properties` / `required` / `additionalProperties` / `items` / `enum` / `const` 同级同现、
//!   `type` 不在 7 种里，都是违规；每条违规带 `路径.关键字`（根路径是 `schema`），全部给出（不在第一条停）。
//! - [`validate_value`]：**结算时**调（`create_success_result` 里）。违规按**遍历顺序**给出：先父后子、
//!   先键序后数组下标；顺序本身是契约（上游 `violations` 的顺序）。一个对象节点的确切次序是：
//!   `required` 缺项（按 `required` 的列表序）→ **子节点**（按 `properties` 的键序，只走值里出现的键）→
//!   `additionalProperties` 的未声明键（按值里的键序）→ 无损 JSON 兜底（只在前面都无违规时看）；
//!   数组按**下标升序**；`oneOf` 只报「恰好一支（matched N）」这一条，分支内的违规不外泄；标量先判
//!   `type`（`number` 的有限性 / `integer` 的整数值），再判 `enum`，再判 `const`。
//!
//! 两个函数都不读时钟、不查服务、不写状态。Rust 侧的对象键序是 `serde_json` 的按键字典序（没有
//! `preserve_order` feature），所以「先键序」就是字典序；数组按下标升序。
//!
//! 「无损 JSON」在 Rust 侧只有一处可观测差别：`-0.0`（`serde_json` 的 `Value` 装不下 NaN / 无穷）。
//! [`is_lossless_json`] 沿用上游口径（有限数、非负零）。

use serde_json::{Map as JsonMap, Number, Value as JsonValue};

/// 8 个约束关键字（顺序 = 方案 §5.2 的表；闭集）。
pub const CONSTRAINT_KEYWORDS: [&str; 8] = [
    "type",
    "oneOf",
    "properties",
    "required",
    "additionalProperties",
    "items",
    "enum",
    "const",
];

/// 4 个注解关键字（不参与校验；只许无损 JSON）。
pub const ANNOTATION_KEYWORDS: [&str; 4] = ["description", "title", "default", "examples"];

/// 7 种 `type` 字面量（`integer` 只收整数值）。
pub const SCHEMA_TYPES: [&str; 7] = [
    "object", "array", "string", "number", "integer", "boolean", "null",
];

/// 与 `oneOf` 同级同现即拒的 6 个关键字（方案 §5.2）。
const ONE_OF_SIBLING_KEYWORDS: [&str; 6] = [
    "properties",
    "required",
    "additionalProperties",
    "items",
    "enum",
    "const",
];

/// 关键字闭集的宣告面（断言用例读它）：`路径.关键字` 里多出来的键一律违规。
const UNKNOWN_KEYWORD_HINT: &str =
    "is not a supported keyword (subset: type/oneOf/properties/required/additionalProperties/items/enum/const + annotations)";

/// 注册时校验：把任意原始 schema 送进闭集。`Ok(())` 或全部违规（按遍历序，每条带 `路径.关键字`）。
pub fn assert_supported_schema(schema: &JsonValue) -> Result<(), Vec<String>> {
    let mut violations = Vec::new();
    check_schema_node(schema, "schema", &mut violations);
    if violations.is_empty() {
        Ok(())
    } else {
        Err(violations)
    }
}

fn check_schema_node(node: &JsonValue, path: &str, violations: &mut Vec<String>) {
    let Some(object) = node.as_object() else {
        violations.push(format!("{path} must be a schema object"));
        return;
    };
    for (key, value) in object {
        if CONSTRAINT_KEYWORDS.contains(&key.as_str()) {
            continue;
        }
        if ANNOTATION_KEYWORDS.contains(&key.as_str()) {
            if !is_lossless_json(value) {
                violations.push(format!(
                    "{path}.{key} annotation must be lossless JSON data"
                ));
            }
            continue;
        }
        violations.push(format!("{path}.{key} {UNKNOWN_KEYWORD_HINT}"));
    }
    if object.contains_key("description") && !object["description"].is_string() {
        violations.push(format!("{path}.description must be a string"));
    }
    if object.contains_key("title") && !object["title"].is_string() {
        violations.push(format!("{path}.title must be a string"));
    }
    let has_type = object.contains_key("type");
    let has_one_of = object.contains_key("oneOf");
    if has_type && has_one_of {
        violations.push(format!("{path} cannot declare both type and oneOf"));
        return;
    }
    if !has_type && !has_one_of {
        for key in ONE_OF_SIBLING_KEYWORDS {
            if object.contains_key(key) {
                violations.push(format!("{path}.{key} requires type or oneOf"));
            }
        }
        return;
    }
    if has_one_of {
        let branches = object["oneOf"].as_array();
        if !matches!(branches, Some(branches) if branches.len() >= 2) {
            violations.push(format!(
                "{path}.oneOf must be an array of at least two schemas"
            ));
        }
        if let Some(branches) = branches {
            for (index, branch) in branches.iter().enumerate() {
                check_schema_node(branch, &format!("{path}.oneOf[{index}]"), violations);
            }
        }
        for key in ONE_OF_SIBLING_KEYWORDS {
            if object.contains_key(key) {
                violations.push(format!("{path}.{key} is not supported beside oneOf"));
            }
        }
        return;
    }
    let type_value = &object["type"];
    let Some(schema_type) = type_value.as_str() else {
        if type_value.is_array() {
            violations.push(format!(
                "{path}.type must be a single type string (type arrays are not supported)"
            ));
        } else {
            violations.push(format!(
                "{path}.type must be one of {}",
                SCHEMA_TYPES.join("/")
            ));
        }
        return;
    };
    if !SCHEMA_TYPES.contains(&schema_type) {
        violations.push(format!(
            "{path}.type must be one of {}",
            SCHEMA_TYPES.join("/")
        ));
        return;
    }
    let allowed_for: [(&str, &[&str]); 6] = [
        ("properties", &["object"]),
        ("required", &["object"]),
        ("additionalProperties", &["object"]),
        ("items", &["array"]),
        ("enum", &["string", "number", "integer", "boolean", "null"]),
        ("const", &["string", "number", "integer", "boolean", "null"]),
    ];
    for (key, allowed_types) in allowed_for {
        if object.contains_key(key) && !allowed_types.contains(&schema_type) {
            violations.push(format!(
                "{path}.{key} is not supported on type \"{schema_type}\""
            ));
        }
    }
    match schema_type {
        "object" => {
            let properties = object.get("properties");
            if let Some(properties_value) = properties {
                match properties_value.as_object() {
                    Some(properties) => {
                        for (key, child) in properties {
                            check_schema_node(
                                child,
                                &format!("{path}.properties.{key}"),
                                violations,
                            );
                        }
                    }
                    None => {
                        violations.push(format!("{path}.properties must be an object of schemas"))
                    }
                }
            }
            if let Some(required) = object.get("required") {
                match required.as_array() {
                    Some(entries) if entries.iter().all(JsonValue::is_string) => {
                        let declared = properties.and_then(JsonValue::as_object);
                        for entry in entries {
                            let key = entry.as_str().unwrap_or_default();
                            if !declared.is_some_and(|map| map.contains_key(key)) {
                                violations.push(format!(
                                    "{path}.required names \"{key}\" which is not in properties"
                                ));
                            }
                        }
                    }
                    _ => violations.push(format!("{path}.required must be an array of strings")),
                }
            }
            if let Some(additional) = object.get("additionalProperties") {
                if !additional.is_boolean() {
                    violations.push(format!("{path}.additionalProperties must be a boolean"));
                }
            }
        }
        "array" => {
            if let Some(items) = object.get("items") {
                check_schema_node(items, &format!("{path}.items"), violations);
            }
        }
        scalar => {
            let has_enum = object.contains_key("enum");
            let allowed = object.get("enum").and_then(JsonValue::as_array);
            let enum_valid = allowed.is_some_and(|entries| {
                !entries.is_empty() && entries.iter().all(|entry| scalar_matches(scalar, entry))
            });
            if has_enum && !enum_valid {
                violations.push(format!(
                    "{path}.enum must be a non-empty array of {scalar} values"
                ));
            }
            if let Some(const_value) = object.get("const") {
                if !scalar_matches(scalar, const_value) {
                    violations.push(format!("{path}.const must be a {scalar} value"));
                } else if enum_valid
                    && !allowed.is_some_and(|entries| {
                        entries
                            .iter()
                            .any(|candidate| json_scalar_eq(candidate, const_value))
                    })
                {
                    violations.push(format!(
                        "{path}.const must be one of {path}.enum when both are declared"
                    ));
                }
            }
        }
    }
}

/// 结算时校验（§5.2 / P105-B5）：返回全部违规（按遍历序：先父后子、先键序后数组下标）；空 = 合法。
///
/// `root` 是根路径标签（成功值用 `"value"`，工具参数用 `"arguments"`）；空根在诊断里一律写作
/// `arguments`（上游 `diagnosticPath` 的同款兜底）。
pub fn validate_value(schema: &JsonValue, value: &JsonValue, root: &str) -> Vec<String> {
    check_value(schema, value, root)
}

fn diagnostic_path(path: &str) -> &str {
    if path.is_empty() {
        "arguments"
    } else {
        path
    }
}

fn property_path(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_string()
    } else {
        format!("{path}.{key}")
    }
}

fn lossless_value_violation(path: &str) -> String {
    format!(
        "\"{}\" must be a lossless JSON value",
        diagnostic_path(path)
    )
}

fn check_value(schema: &JsonValue, value: &JsonValue, path: &str) -> Vec<String> {
    let Some(object) = schema.as_object() else {
        return Vec::new();
    };
    if let Some(branches) = object.get("oneOf").and_then(JsonValue::as_array) {
        let matches = branches
            .iter()
            .filter(|branch| check_value(branch, value, path).is_empty())
            .count();
        if matches == 1 {
            return Vec::new();
        }
        return vec![format!(
            "\"{}\" must match exactly one oneOf branch (matched {matches})",
            diagnostic_path(path)
        )];
    }
    let Some(type_name) = object.get("type").and_then(JsonValue::as_str) else {
        return if is_lossless_json(value) {
            Vec::new()
        } else {
            vec![lossless_value_violation(path)]
        };
    };
    match type_name {
        "object" => check_object(object, value, path),
        "array" => check_array(object, value, path),
        "string" => match value {
            JsonValue::String(_) => check_scalar_value(object, value, path),
            _ => vec![format!("\"{}\" must be a string", diagnostic_path(path))],
        },
        "number" => match value {
            JsonValue::Number(number) if is_lossless_number(number) => {
                check_scalar_value(object, value, path)
            }
            JsonValue::Number(_) => vec![format!(
                "\"{}\" must be a finite JSON number",
                diagnostic_path(path)
            )],
            _ => vec![format!("\"{}\" must be a number", diagnostic_path(path))],
        },
        "integer" => {
            if !integer_matches(value) {
                return vec![format!("\"{}\" must be an integer", diagnostic_path(path))];
            }
            check_scalar_value(object, value, path)
        }
        "boolean" => match value {
            JsonValue::Bool(_) => check_scalar_value(object, value, path),
            _ => vec![format!("\"{}\" must be a boolean", diagnostic_path(path))],
        },
        "null" => match value {
            JsonValue::Null => check_scalar_value(object, value, path),
            _ => vec![format!("\"{}\" must be null", diagnostic_path(path))],
        },
        _ => Vec::new(),
    }
}

fn check_object(object: &JsonMap<String, JsonValue>, value: &JsonValue, path: &str) -> Vec<String> {
    let Some(map) = value.as_object() else {
        return vec![format!("\"{}\" must be an object", diagnostic_path(path))];
    };
    let mut violations = Vec::new();
    let properties = object.get("properties").and_then(JsonValue::as_object);
    if let Some(required) = object.get("required").and_then(JsonValue::as_array) {
        for key in required.iter().filter_map(JsonValue::as_str) {
            if !map.contains_key(key) {
                violations.push(format!(
                    "missing required property \"{}\"",
                    property_path(path, key)
                ));
            }
        }
    }
    if let Some(properties) = properties {
        for (key, child_schema) in properties {
            if let Some(child_value) = map.get(key) {
                violations.extend(check_value(
                    child_schema,
                    child_value,
                    &property_path(path, key),
                ));
            }
        }
    }
    if matches!(
        object.get("additionalProperties"),
        Some(JsonValue::Bool(false))
    ) {
        for key in map.keys() {
            if !properties.is_some_and(|declared| declared.contains_key(key)) {
                violations.push(format!(
                    "\"{}\" is not a declared property (additionalProperties: false)",
                    property_path(path, key)
                ));
            }
        }
    }
    if violations.is_empty() && !is_lossless_json(value) {
        violations.push(format!(
            "\"{}\" must be a lossless JSON object",
            diagnostic_path(path)
        ));
    }
    violations
}

fn check_array(object: &JsonMap<String, JsonValue>, value: &JsonValue, path: &str) -> Vec<String> {
    let Some(items) = value.as_array() else {
        return vec![format!("\"{}\" must be an array", diagnostic_path(path))];
    };
    let mut violations = Vec::new();
    if let Some(item_schema) = object.get("items") {
        for (index, item) in items.iter().enumerate() {
            violations.extend(check_value(item_schema, item, &format!("{path}[{index}]")));
        }
    }
    if violations.is_empty() && !is_lossless_json(value) {
        violations.push(format!(
            "\"{}\" must be a dense lossless JSON array",
            diagnostic_path(path)
        ));
    }
    violations
}

fn check_scalar_value(
    object: &JsonMap<String, JsonValue>,
    value: &JsonValue,
    path: &str,
) -> Vec<String> {
    if let Some(allowed) = object.get("enum").and_then(JsonValue::as_array) {
        if !allowed
            .iter()
            .any(|candidate| json_scalar_eq(candidate, value))
        {
            return vec![format!(
                "\"{}\" must be one of {}",
                diagnostic_path(path),
                serde_json::to_string(allowed).unwrap_or_default()
            )];
        }
    }
    if let Some(const_value) = object.get("const") {
        if !json_scalar_eq(const_value, value) {
            return vec![format!(
                "\"{}\" must be {}",
                diagnostic_path(path),
                serde_json::to_string(const_value).unwrap_or_default()
            )];
        }
    }
    Vec::new()
}

/// 值是否无损 JSON（有限数、不是负零；`serde_json::Value` 装不下 NaN / 无穷）。
pub fn is_lossless_json(value: &JsonValue) -> bool {
    match value {
        JsonValue::Number(number) => is_lossless_number(number),
        JsonValue::Array(items) => items.iter().all(is_lossless_json),
        JsonValue::Object(map) => map.values().all(is_lossless_json),
        JsonValue::Null | JsonValue::Bool(_) | JsonValue::String(_) => true,
    }
}

fn is_lossless_number(number: &Number) -> bool {
    number
        .as_f64()
        .is_some_and(|value| value.is_finite() && !(value == 0.0 && value.is_sign_negative()))
}

fn integer_matches(value: &JsonValue) -> bool {
    let JsonValue::Number(number) = value else {
        return false;
    };
    is_lossless_number(number) && number.as_f64().is_some_and(|value| value.fract() == 0.0)
}

fn scalar_matches(schema_type: &str, value: &JsonValue) -> bool {
    match schema_type {
        "string" => value.is_string(),
        "number" => matches!(value, JsonValue::Number(number) if is_lossless_number(number)),
        "integer" => integer_matches(value),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        _ => false,
    }
}

/// 字面量比较（上游 JS 的 `===` / `includes`）：数字按数值比（`1` 与 `1.0` 相等），其余按值相等。
fn json_scalar_eq(left: &JsonValue, right: &JsonValue) -> bool {
    match (left, right) {
        (JsonValue::Number(left), JsonValue::Number(right)) => {
            match (left.as_f64(), right.as_f64()) {
                (Some(left), Some(right)) => left == right,
                _ => left == right,
            }
        }
        _ => left == right,
    }
}
