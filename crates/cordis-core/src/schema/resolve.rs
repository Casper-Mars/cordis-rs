//! 配置解析（K10、L1、L3、L12）：`schema::resolve`。
//!
//! 判定顺序（对齐 dsh 的 `Schema.resolve`，设计 §6.2）：
//! 1. volatile 路径校验（首次进入）：volatile 只能出现在固定对象路径上（S11）；
//! 2. volatile 包装：剥掉 volatile 标志解析内层，成功后按路径记录成引用（S11）；
//! 3. 输入为空：`required` 抛 `missing required value`；否则取默认值（`intersect` 沿 `list[0]` 找）；
//! 4. 按类型解析（S5–S9）；
//! 5. `loose` 兜底：解析器抛错且本节点 loose / 调用方放行 loose → 返回默认值（S3）。
//!
//! **与 dsh 的已知差异**（S13）：
//! - 值的打印用 `serde_json`（`expected string but got "x"` / `expected string but got 1`）；
//!   dsh 的 `${data}` 对字符串不加引号、对对象打印 `[object Object]`；
//! - `SchemaMeta::pattern` 只保留元数据：`cordis-core` 的依赖边界里没有正则引擎
//!   （AGENTS.md §3：std + futures + serde / serde_json），M2 不执行正则匹配；
//! - `Value` 一定是普通 JSON（没有 class 实例 / 环 / 函数），所以 dsh 里「volatile 包不上」
//!   的几类值在 Rust 类型层写不出；对应的失败形态只剩「内层校验不通过」，按 `ValidationError`
//!   带路径报（见 `T-VOL-10`）；
//! - 对象字段的输出顺序按 `serde_json` 的默认键序（字典序）；dsh 的「声明键在前 + 未声明键按输入序」
//!   由 loader 的 `ConfigValue`（§6.7）承担；
//! - 数组元素的 autofix 在 Rust 侧用默认值占位（JSON 数组没有空槽）。

use std::collections::HashSet;
use std::rc::Rc;

use serde_json::{Map, Value};

use super::error::{ConfigPath, PathSeg, ValidationError};
use super::node::{SchemaKind, SchemaMeta, SchemaNode};

/// 解析选项（对应 dsh 的 `Options`；`ignore` 回调不进 M2，没有消费者）。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResolveOptions {
    /// 错误路径的起点（缺省根路径 `$`）。
    pub path: ConfigPath,
    /// 调用方放行的宽松兜底：为真时每个节点都按 `loose` 处理（缺省 false）。
    ///
    /// schema 节点自带的 `meta.loose` 才是 dsh 的节点级开关（不继承）；这个选项是宿主
    /// 显式放行的一层，缺省关闭时语义与 dsh 完全一致。
    pub loose: bool,
    /// 属性位置解析失败时删键并用默认值顶上（S4）；只对 object / array / tuple / dict 的
    /// 属性位置生效，节点级失败不受它影响。
    pub autofix: bool,
    /// 保留未知字段 / 元组尾部元素 / 字典非法键的处理方式（S19）。
    ///
    /// 缺省 false；`Intersect` 的各支与 `Transform` 的内层强制 true。没有 schema 级 strict 开关。
    pub strict: bool,
}

/// `resolve_detailed` 的产出（解析结果 + 普通值指纹 + volatile 路径 + 回写形状）。
#[derive(Clone, Debug, PartialEq)]
pub struct Resolved {
    /// 校验后的值；volatile 路径上是快照内容值（类型层由 `Volatile<T>` 包成引用）。
    pub value: Value,
    /// 普通值指纹：volatile 路径替换成固定哨兵，用来判「普通有效值是否变了」（K11）。
    pub ordinary: Value,
    /// volatile 节点路径（含声明了 volatile 但输入缺省、值为 null 的节点），按遍历顺序。
    pub volatile: Vec<ConfigPath>,
    /// 回写形状：非 `preserve` 的 `Transform` 改写后的输入；`None` 表示输入没有被改写。
    pub adapted: Option<Value>,
}

/// 解析一份原始配置（设计 §6.2 的五步；S1–S12）。
///
/// 返回校验后的可序列化值：volatile 节点上是快照内容值（值包成引用发生在类型层：
/// `Volatile<T>` 的字段由 `#[derive(Config)]` 从解析结果构造）。
///
/// # Errors
///
/// 校验失败时返回 `ValidationError`：路径按 `$.` / `[i]` / `[<key>]` 拼，
/// 消息主体保持 dsh 的英文原文（S13）。
pub fn resolve(
    schema: &SchemaNode,
    raw: &Value,
    options: &ResolveOptions,
) -> Result<Value, ValidationError> {
    resolve_detailed(schema, raw, options).map(|resolved| resolved.value)
}

/// 同 `resolve`，另外给出普通值指纹、volatile 路径与回写形状（fiber / loader 用）。
///
/// # Errors
///
/// 同 `resolve`。
pub fn resolve_detailed(
    schema: &SchemaNode,
    raw: &Value,
    options: &ResolveOptions,
) -> Result<Resolved, ValidationError> {
    let base = &options.path;
    validate_volatile_schema(schema, base)?;
    let mut paths = Vec::new();
    let out = resolve_node(schema, raw, base, options, options.strict, &mut paths)?;
    Ok(Resolved {
        value: out.value,
        ordinary: out.ordinary,
        volatile: paths,
        adapted: out.adapted,
    })
}

/// 一次解析的产出：值、普通值指纹、回写形状。
struct Out {
    value: Value,
    ordinary: Value,
    adapted: Option<Value>,
}

impl Out {
    fn plain(value: &Value) -> Out {
        Out {
            value: value.clone(),
            ordinary: value.clone(),
            adapted: None,
        }
    }
}

/// volatile 路径上普通值指纹用的固定哨兵（取值本身不重要：同一 schema 下两侧都会替换成它）。
fn volatile_sentinel() -> Value {
    Value::String("\u{0}<volatile>".to_string())
}

fn is_nullish(value: &Option<Value>) -> bool {
    matches!(value, None | Some(Value::Null))
}

fn error_at(path: &ConfigPath, message: impl Into<String>) -> ValidationError {
    ValidationError::at(path, message)
}

/// 解析期间共享的上下文：选项 + volatile 路径累积器。
struct Accum<'a> {
    options: &'a ResolveOptions,
    paths: &'a mut Vec<ConfigPath>,
}

impl Accum<'_> {
    fn resolve(
        &mut self,
        schema: &SchemaNode,
        data: &Value,
        path: &ConfigPath,
        strict: bool,
    ) -> Result<Out, ValidationError> {
        resolve_node(schema, data, path, self.options, strict, self.paths)
    }

    /// 属性位置（object 字段 / 数组元素 / 元组元素 / 字典值）：解析失败时按 `autofix`
    /// 删键并用默认值顶上（S4）。返回 `(产出, 是否走了 autofix)`。
    fn property(
        &mut self,
        schema: &SchemaNode,
        data: &Value,
        path: &ConfigPath,
    ) -> Result<(Out, bool), ValidationError> {
        match self.resolve(schema, data, path, false) {
            Ok(out) => Ok((out, false)),
            Err(error) => {
                if !self.options.autofix {
                    return Err(error);
                }
                let default = schema.meta.default.clone().unwrap_or(Value::Null);
                if schema.meta.volatile {
                    // S4：volatile 字段顶上来的是一个引用（包默认值）。Rust 侧值层只出现
                    // 默认值本身，引用槽由类型层的 `Volatile<T>` 在反序列化 / 构造时新建。
                    self.paths.push(path.clone());
                    Ok((
                        Out {
                            value: default,
                            ordinary: volatile_sentinel(),
                            adapted: None,
                        },
                        true,
                    ))
                } else {
                    Ok((
                        Out {
                            value: default.clone(),
                            ordinary: default,
                            adapted: None,
                        },
                        true,
                    ))
                }
            }
        }
    }
}

fn resolve_node(
    schema: &SchemaNode,
    data: &Value,
    path: &ConfigPath,
    options: &ResolveOptions,
    strict: bool,
    paths: &mut Vec<ConfigPath>,
) -> Result<Out, ValidationError> {
    // 第 2 步：volatile 包装 —— 剥掉 volatile 标志解析内层，成功后按路径记录成引用。
    if schema.meta.volatile {
        let inner = schema.without_volatile();
        let out = resolve_node(&inner, data, path, options, strict, paths)?;
        paths.push(path.clone());
        return Ok(Out {
            value: out.value,
            ordinary: volatile_sentinel(),
            adapted: out.adapted,
        });
    }

    // 第 3 步：输入为空（Value::Null 同时代表 JS 的 null 与 undefined）。
    let data = if data.is_null() && !matches!(schema.kind, SchemaKind::Lazy { .. }) {
        if schema.meta.required {
            return Err(error_at(path, "missing required value"));
        }
        match default_with_intersect_chain(schema) {
            Some(value) if !value.is_null() => value,
            _ => {
                return Ok(Out {
                    value: Value::Null,
                    ordinary: Value::Null,
                    adapted: None,
                })
            }
        }
    } else {
        data.clone()
    };

    // 第 4 步：按类型解析；第 5 步：loose 兜底。
    let mut accum = Accum { options, paths };
    let mark = accum.paths.len();
    match resolve_kind(schema, &data, path, strict, &mut accum) {
        Ok(out) => Ok(out),
        Err(error) => {
            accum.paths.truncate(mark);
            if schema.meta.loose || options.loose {
                let default = schema.meta.default.clone().unwrap_or(Value::Null);
                Ok(Out {
                    value: default.clone(),
                    ordinary: default,
                    adapted: None,
                })
            } else {
                Err(error)
            }
        }
    }
}

/// 空输入时的默认值：`intersect` 自己没有默认值（或默认值为空）时沿 `list[0]` 找（S1）。
fn default_with_intersect_chain(schema: &SchemaNode) -> Option<Value> {
    let mut current = schema;
    let mut fallback = schema.meta.default.clone();
    while is_nullish(&fallback) {
        let SchemaKind::Intersect(list) = &current.kind else {
            break;
        };
        let Some(first) = list.first() else {
            break;
        };
        current = first;
        fallback = current.meta.default.clone();
    }
    fallback
}

fn resolve_kind(
    schema: &SchemaNode,
    data: &Value,
    path: &ConfigPath,
    strict: bool,
    accum: &mut Accum<'_>,
) -> Result<Out, ValidationError> {
    let meta = &schema.meta;
    match &schema.kind {
        SchemaKind::Any => Ok(Out::plain(data)),
        SchemaKind::Never => Err(error_at(path, format!("expected nullable but got {data}"))),
        SchemaKind::Const(expected) => {
            if data == expected {
                Ok(Out::plain(expected))
            } else {
                Err(error_at(
                    path,
                    format!("expected {expected} but got {data}"),
                ))
            }
        }
        SchemaKind::String => {
            let Some(text) = data.as_str() else {
                return Err(error_at(path, format!("expected string but got {data}")));
            };
            // JS 的 string.length 是 UTF-16 code units；pattern 只保留元数据（见模块文档）。
            let length = text.encode_utf16().count() as f64;
            check_range(length, meta, "string length", path, false)?;
            Ok(Out::plain(data))
        }
        SchemaKind::Number => {
            let Some(number) = data.as_f64() else {
                return Err(error_at(path, format!("expected number but got {data}")));
            };
            check_range(number, meta, "number", path, false)?;
            if let Some(step) = meta.step {
                if step != 0.0 && !is_multiple_of(number, meta.min.unwrap_or(0.0), step) {
                    return Err(error_at(
                        path,
                        format!("expected number multiple of {step} but got {data}"),
                    ));
                }
            }
            Ok(Out::plain(data))
        }
        SchemaKind::Boolean => {
            if data.is_boolean() {
                Ok(Out::plain(data))
            } else {
                Err(error_at(path, format!("expected boolean but got {data}")))
            }
        }
        SchemaKind::Object(fields) => resolve_object(fields, data, path, strict, accum),
        SchemaKind::Dict { inner, key } => resolve_dict(inner, key, data, path, strict, accum),
        SchemaKind::Array(inner) => resolve_array(inner, meta, data, path, accum),
        SchemaKind::Tuple(list) => resolve_tuple(list, data, path, strict, accum),
        SchemaKind::Union(list) => resolve_union(schema, list, data, path, strict, accum),
        SchemaKind::Intersect(list) => resolve_intersect(schema, list, data, path, strict, accum),
        SchemaKind::Transform {
            inner,
            callback,
            preserve,
        } => resolve_transform(inner, callback, *preserve, data, path, accum),
        SchemaKind::Lazy { build, cell } => {
            resolve_lazy(build, cell, schema, data, path, strict, accum)
        }
    }
}

fn resolve_object(
    fields: &[(String, SchemaNode)],
    data: &Value,
    path: &ConfigPath,
    strict: bool,
    accum: &mut Accum<'_>,
) -> Result<Out, ValidationError> {
    let Some(map) = data.as_object() else {
        return Err(error_at(path, format!("expected object but got {data}")));
    };
    // 复制一份输入：autofix 删键、transform 写回适配值都发生在这一份上，不改调用方的输入。
    let mut work: Map<String, Value> = map.clone();
    let mut values = Map::new();
    let mut ordinary = Map::new();
    for (key, field) in fields {
        let child_path = path.with(PathSeg::Key(key.clone()));
        let child_data = work.get(key).cloned().unwrap_or(Value::Null);
        let (out, autofixed) = accum.property(field, &child_data, &child_path)?;
        if let Some(adapted) = &out.adapted {
            work.insert(key.clone(), adapted.clone());
        }
        if autofixed {
            work.remove(key);
        }
        // dsh 的 volatile 节点产出的是引用（永不为 null），所以永远出现在结果里；
        // Rust 的值层用「该字段 schema 带 volatile」保留同一口径（缺省时为 null 占位）。
        if !out.value.is_null() || work.contains_key(key) || field.meta.volatile {
            values.insert(key.clone(), out.value);
            ordinary.insert(key.clone(), out.ordinary);
        }
    }
    if !strict {
        merge_missing(&mut values, &work);
        merge_missing(&mut ordinary, &work);
    }
    Ok(Out {
        value: Value::Object(values),
        ordinary: Value::Object(ordinary),
        adapted: None,
    })
}

fn resolve_dict(
    inner: &SchemaNode,
    key_schema: &SchemaNode,
    data: &Value,
    path: &ConfigPath,
    strict: bool,
    accum: &mut Accum<'_>,
) -> Result<Out, ValidationError> {
    let Some(map) = data.as_object() else {
        return Err(error_at(path, format!("expected object but got {data}")));
    };
    let mut values = Map::new();
    let mut ordinary = Map::new();
    for (key, child_data) in map {
        // S6：键走同一个 resolve（路径段 `[<key>]`）；strict 时跳过非法键，否则抛。
        let key_path = path.with(PathSeg::DictKey);
        let key_out = match accum.resolve(key_schema, &Value::String(key.clone()), &key_path, false)
        {
            Ok(out) => out,
            Err(error) => {
                if strict {
                    continue;
                }
                return Err(error);
            }
        };
        let renamed = match key_out.value {
            Value::String(text) => text,
            other => {
                return Err(error_at(
                    &key_path,
                    format!("expected string but got {other}"),
                ))
            }
        };
        let child_path = path.with(PathSeg::Key(key.clone()));
        let (out, _) = accum.property(inner, child_data, &child_path)?;
        values.insert(renamed.clone(), out.value);
        ordinary.insert(renamed, out.ordinary);
    }
    Ok(Out {
        value: Value::Object(values),
        ordinary: Value::Object(ordinary),
        adapted: None,
    })
}

fn resolve_array(
    inner: &SchemaNode,
    meta: &SchemaMeta,
    data: &Value,
    path: &ConfigPath,
    accum: &mut Accum<'_>,
) -> Result<Out, ValidationError> {
    let Some(list) = data.as_array() else {
        return Err(error_at(path, format!("expected array but got {data}")));
    };
    // dsh：inner 有非空默认值时跳过下界检查（数组下界是「必需的项数」的语义）。
    let skip_min = !is_nullish(&inner.meta.default);
    check_range(list.len() as f64, meta, "array length", path, skip_min)?;
    let mut values = Vec::with_capacity(list.len());
    let mut ordinary = Vec::with_capacity(list.len());
    for (index, item) in list.iter().enumerate() {
        let child_path = path.with(PathSeg::Index(index));
        let (out, _) = accum.property(inner, item, &child_path)?;
        values.push(out.value);
        ordinary.push(out.ordinary);
    }
    Ok(Out {
        value: Value::Array(values),
        ordinary: Value::Array(ordinary),
        adapted: None,
    })
}

fn resolve_tuple(
    list_schema: &[SchemaNode],
    data: &Value,
    path: &ConfigPath,
    strict: bool,
    accum: &mut Accum<'_>,
) -> Result<Out, ValidationError> {
    let Some(list) = data.as_array() else {
        return Err(error_at(path, format!("expected array but got {data}")));
    };
    let mut values = Vec::new();
    let mut ordinary = Vec::new();
    for (index, inner) in list_schema.iter().enumerate() {
        let child_path = path.with(PathSeg::Index(index));
        let child_data = list.get(index).cloned().unwrap_or(Value::Null);
        let (out, _) = accum.property(inner, &child_data, &child_path)?;
        values.push(out.value);
        ordinary.push(out.ordinary);
    }
    if !strict {
        // S5：元组尾部多余元素原样保留。
        for item in list.iter().skip(list_schema.len()) {
            values.push(item.clone());
            ordinary.push(item.clone());
        }
    }
    Ok(Out {
        value: Value::Array(values),
        ordinary: Value::Array(ordinary),
        adapted: None,
    })
}

fn resolve_union(
    schema: &SchemaNode,
    list: &[SchemaNode],
    data: &Value,
    path: &ConfigPath,
    strict: bool,
    accum: &mut Accum<'_>,
) -> Result<Out, ValidationError> {
    // S7：按 list 顺序试，第一个成功的返回；各分支的错误只进内部诊断（不进 issues）。
    for branch in list {
        if let Ok(out) = accum.resolve(branch, data, path, strict) {
            return Ok(out);
        }
    }
    Err(error_at(
        path,
        format!("expected {} but got {data}", schema.type_string(false)),
    ))
}

fn resolve_intersect(
    schema: &SchemaNode,
    list: &[SchemaNode],
    data: &Value,
    path: &ConfigPath,
    strict: bool,
    accum: &mut Accum<'_>,
) -> Result<Out, ValidationError> {
    // S8：各支强制 strict；对象合并先到先得；标量不等报错；非 strict 时把输入额外键并回。
    if list.is_empty() {
        return Ok(Out::plain(data));
    }
    let type_string = schema.type_string(false);
    let mut value_acc: Option<Value> = None;
    let mut ordinary_acc: Option<Value> = None;
    for branch in list {
        let out = accum.resolve(branch, data, path, true)?;
        if out.value.is_null() {
            continue;
        }
        let Out {
            value, ordinary, ..
        } = out;
        match &mut value_acc {
            None => {
                value_acc = Some(value);
                ordinary_acc = Some(ordinary);
            }
            Some(current) => {
                let current_type = js_typeof(current);
                if current_type != js_typeof(&value) {
                    return Err(error_at(
                        path,
                        format!("expected {type_string} but got {data}"),
                    ));
                }
                if current_type == "object" {
                    merge_first_wins(current, &value);
                    if let Some(acc) = &mut ordinary_acc {
                        merge_first_wins(acc, &ordinary);
                    }
                } else if current != &value {
                    return Err(error_at(
                        path,
                        format!("expected {type_string} but got {data}"),
                    ));
                }
            }
        }
    }
    if !strict && is_plain_record(data) {
        if value_acc.is_none() {
            value_acc = Some(Value::Object(Map::new()));
            ordinary_acc = Some(Value::Object(Map::new()));
        }
        if let Some(acc) = &mut value_acc {
            merge_first_wins(acc, data);
        }
        if let Some(acc) = &mut ordinary_acc {
            merge_first_wins(acc, data);
        }
    }
    Ok(Out {
        value: value_acc.unwrap_or(Value::Null),
        ordinary: ordinary_acc.unwrap_or(Value::Null),
        adapted: None,
    })
}

fn resolve_transform(
    inner: &SchemaNode,
    callback: &Rc<super::node::TransformCallback>,
    preserve: bool,
    data: &Value,
    path: &ConfigPath,
    accum: &mut Accum<'_>,
) -> Result<Out, ValidationError> {
    // S9：先 strict 解析内层；preserve 为真只回调结果，否则同时回调结果与适配后值。
    let inner_out = accum.resolve(inner, data, path, true)?;
    let adapted_input = inner_out.adapted.unwrap_or_else(|| data.clone());
    let value = callback(&inner_out.value).map_err(|error| error.attach_path(path))?;
    if preserve {
        Ok(Out {
            value: value.clone(),
            ordinary: value,
            adapted: None,
        })
    } else {
        let adapted = callback(&adapted_input).map_err(|error| error.attach_path(path))?;
        Ok(Out {
            value: value.clone(),
            ordinary: value,
            adapted: Some(adapted),
        })
    }
}

fn resolve_lazy(
    build: &Rc<super::node::LazyBuilder>,
    cell: &std::cell::OnceCell<Rc<SchemaNode>>,
    schema: &SchemaNode,
    data: &Value,
    path: &ConfigPath,
    strict: bool,
    accum: &mut Accum<'_>,
) -> Result<Out, ValidationError> {
    // S12：首次解析时构造并补一次 volatile 路径校验（blocked = true，路径是当前路径）。
    let inner = match cell.get() {
        Some(inner) => inner.clone(),
        None => {
            let built = build();
            let merged = SchemaNode {
                meta: built.meta.merged_with(&schema.meta),
                kind: built.kind,
            };
            let inner = Rc::new(merged);
            validate_volatile_at(&inner, path, true, &mut HashSet::new())?;
            let _ = cell.set(inner.clone());
            inner
        }
    };
    accum.resolve(&inner, data, path, strict)
}

/// `checkWithinRange`（dsh 的名字）：`min` 含下界、`max` 含上界。
fn check_range(
    value: f64,
    meta: &SchemaMeta,
    description: &str,
    path: &ConfigPath,
    skip_min: bool,
) -> Result<(), ValidationError> {
    if let Some(max) = meta.max {
        if value > max {
            return Err(error_at(
                path,
                format!("expected {description} <= {max} but got {value}"),
            ));
        }
    }
    if let Some(min) = meta.min {
        if value < min && !skip_min {
            return Err(error_at(
                path,
                format!("expected {description} >= {min} but got {value}"),
            ));
        }
    }
    Ok(())
}

/// JS 的 `typeof`（null 也是 `"object"`，但空值在 intersect 里已被跳过）。
fn js_typeof(value: &Value) -> &'static str {
    match value {
        Value::Null => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) | Value::Object(_) => "object",
    }
}

/// `isPlainObject`：对象（JSON 对象即普通对象；数组不算）。
fn is_plain_record(value: &Value) -> bool {
    value.is_object()
}

/// dsh 的 `merge(result, data)`：已有键不被覆盖（先到先得）。
fn merge_first_wins(target: &mut Value, source: &Value) {
    let Value::Object(target_map) = target else {
        return;
    };
    match source {
        Value::Object(source_map) => {
            for (key, value) in source_map {
                if !target_map.contains_key(key) {
                    target_map.insert(key.clone(), value.clone());
                }
            }
        }
        Value::Array(items) => {
            for (index, value) in items.iter().enumerate() {
                let key = index.to_string();
                if !target_map.contains_key(&key) {
                    target_map.insert(key, value.clone());
                }
            }
        }
        _ => {}
    }
}

/// 把 `source` 里 `target` 没有的键并进 `target`（object 非 strict 时并回未知字段）。
fn merge_missing(target: &mut Map<String, Value>, source: &Map<String, Value>) {
    for (key, value) in source {
        if !target.contains_key(key) {
            target.insert(key.clone(), value.clone());
        }
    }
}

/// 校验 volatile 只能出现在固定对象路径上（S11、设计 §6.2 第 1 步）。
///
/// 祖先 volatile、union / tuple / 数组（`*`）、字典值（`*`）、字典键（`<key>`）、
/// `Transform` 内层（`*`）、已构造的 `Lazy` 内层（`*`）之下都不许再出现 volatile。
fn validate_volatile_schema(schema: &SchemaNode, base: &ConfigPath) -> Result<(), ValidationError> {
    let mut seen = HashSet::new();
    validate_volatile_at(schema, base, false, &mut seen)
}

fn validate_volatile_at(
    schema: &SchemaNode,
    path: &ConfigPath,
    blocked: bool,
    seen: &mut HashSet<(usize, bool)>,
) -> Result<(), ValidationError> {
    // dsh 用 `seen: Map<Schema, Set<boolean>>` 记住「节点 + blocked」组合，防递归 schema 死循环。
    // Rust 的节点是值树（递归只能经 `Lazy` 的 `Rc` 单元），按节点地址记账同样够用。
    let address = std::ptr::from_ref(schema) as usize;
    if !seen.insert((address, blocked)) {
        return Ok(());
    }
    if schema.meta.volatile && blocked {
        return Err(error_at(
            path,
            "volatile fields require a fixed object path without an enclosing volatile field",
        ));
    }
    let nested = blocked || schema.meta.volatile;
    match &schema.kind {
        SchemaKind::Object(fields) => {
            for (key, child) in fields {
                validate_volatile_at(child, &path.with(PathSeg::Key(key.clone())), nested, seen)?;
            }
        }
        SchemaKind::Dict { inner, key } => {
            validate_volatile_at(key, &path.with(PathSeg::DictKey), true, seen)?;
            validate_volatile_at(inner, &path.with(PathSeg::Wildcard), true, seen)?;
        }
        SchemaKind::Array(inner) => {
            validate_volatile_at(inner, &path.with(PathSeg::Wildcard), true, seen)?;
        }
        SchemaKind::Tuple(list) | SchemaKind::Union(list) | SchemaKind::Intersect(list) => {
            for (index, child) in list.iter().enumerate() {
                validate_volatile_at(child, &path.with(PathSeg::Index(index)), true, seen)?;
            }
        }
        SchemaKind::Transform { inner, .. } => {
            validate_volatile_at(inner, &path.with(PathSeg::Wildcard), true, seen)?;
        }
        SchemaKind::Lazy { cell, .. } => {
            if let Some(inner) = cell.get() {
                validate_volatile_at(inner, &path.with(PathSeg::Wildcard), true, seen)?;
            }
        }
        SchemaKind::Any
        | SchemaKind::Never
        | SchemaKind::Const(_)
        | SchemaKind::String
        | SchemaKind::Number
        | SchemaKind::Boolean => {}
    }
    Ok(())
}

/// dsh 的 `isMultipleOf`（按小数字符串移位，避开浮点余数的口径差）。
fn is_multiple_of(data: f64, min: f64, step: f64) -> bool {
    let step = step.abs();
    let text = format!("{step}");
    let is_decimal = text.split_once('.').is_some_and(|(integer, fraction)| {
        !integer.is_empty()
            && integer.bytes().all(|byte| byte.is_ascii_digit())
            && !fraction.is_empty()
            && fraction.bytes().all(|byte| byte.is_ascii_digit())
    });
    if !is_decimal {
        return (data - min) % step == 0.0;
    }
    let digits = text
        .split_once('.')
        .map_or(0, |(_, fraction)| fraction.len());
    let shift = |value: f64| decimal_shift(value, digits);
    (shift(data) - shift(min)) % shift(step) == 0.0
}

fn decimal_shift(data: f64, digits: usize) -> f64 {
    let text = format!("{data}");
    if text.contains('e') {
        return data * 10f64.powi(digits as i32);
    }
    let Some(index) = text.find('.') else {
        return data * 10f64.powi(digits as i32);
    };
    let integer = &text[..index];
    let fraction = &text[index + 1..];
    let shifted = if fraction.len() <= digits {
        format!("{integer}{fraction:0<digits$}")
    } else {
        format!("{integer}{}.{}", &fraction[..digits], &fraction[digits..])
    };
    shifted.parse().unwrap_or(data * 10f64.powi(digits as i32))
}
