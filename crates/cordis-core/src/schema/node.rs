//! schema 节点的数据模型与 JSON 往返（D-M2-01、S1、S5–S9、S11、S12、S16）。
//!
//! 语义来源：`docs/parity-schema.md` §1（S1–S12）与 §2.1（S20–S22）；
//! 设计 `docs/tech/m2-config-loader-design-v1.0.md` §6.1 / §6.2。

use std::cell::OnceCell;
use std::fmt;
use std::rc::Rc;

use serde_json::{Map, Value};

use super::error::ValidationError;

/// `Transform` 节点的回调：接收内层解析结果，返回新值。
pub type TransformCallback = dyn Fn(&Value) -> Result<Value, ValidationError>;

/// `Lazy` 节点的构造回调：首次解析 / 校验 / 序列化时调用。
pub type LazyBuilder = dyn Fn() -> SchemaNode;

/// `to_json` 的构造深度上限（子节点与 `Lazy` 展开都计一层）：到上限的节点写成
/// `{"type": "any"}` 占位（递归 schema 没有有限的完整 JSON 表示）。
const TO_JSON_MAX_DEPTH: usize = 64;

/// 深度上限处的占位节点：`{"type": "any"}`（`from_json` 能读回，语义退化成 any）。
fn placeholder_any() -> Value {
    let mut object = Map::new();
    object.insert("type".into(), Value::String("any".into()));
    Value::Object(object)
}

/// schema 节点：元数据 + 节点形状（D-M2-01：把 dsh 的 schema 对象图落成数据）。
#[derive(Clone)]
pub struct SchemaNode {
    /// 节点元数据（默认值、required、volatile、loose 与约束 / 文档字段）。
    pub meta: SchemaMeta,
    /// 节点形状。
    pub kind: SchemaKind,
}

impl fmt::Debug for SchemaNode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SchemaNode")
            .field("meta", &self.meta)
            .field("kind", &self.kind)
            .finish()
    }
}

/// schema 节点的形状（S1–S12 的 Rust 数据形态）。
#[derive(Clone)]
pub enum SchemaKind {
    /// 原样返回（对应 dsh `any`）。
    Any,
    /// 只接受空值（对应 dsh `never`）。
    Never,
    /// 深比较相等才通过（对应 dsh `const`）。
    Const(Value),
    /// 字符串（元数据 `min` / `max` 限制 UTF-16 长度）。
    String,
    /// 数字（元数据 `min` / `max` / `step`）。
    Number,
    /// 布尔。
    Boolean,
    /// 对象：字段按声明顺序；非 strict 时把未声明键并回（S5）。
    Object(Vec<(String, SchemaNode)>),
    /// 字典：`inner` 解析值，`key` 解析键（S6）；键解析的路径段是 `[<key>]`。
    Dict {
        /// 值 schema。
        inner: Box<SchemaNode>,
        /// 键 schema。
        key: Box<SchemaNode>,
    },
    /// 数组（S5 / S10）。
    Array(Box<SchemaNode>),
    /// 元组：多余的尾部元素在非 strict 时原样保留（S5）。
    Tuple(Vec<SchemaNode>),
    /// 联合：按序试，第一个成功的返回（S7）。
    Union(Vec<SchemaNode>),
    /// 交集：各支强制 strict，对象合并先到先得，标量不等报错（S8）。
    Intersect(Vec<SchemaNode>),
    /// 变换：先 strict 解析内层，再回调；`preserve` 为真只回调结果（S9）。
    Transform {
        /// 内层 schema（按 strict 解析）。
        inner: Box<SchemaNode>,
        /// 变换回调。
        callback: Rc<TransformCallback>,
        /// 为真时只回调结果，不再回调「适配后值」（回写形状）。
        preserve: bool,
    },
    /// 延迟构造的递归 schema：`cell` 记忆化第一次构造的节点（S12、D-M2-07）。
    Lazy {
        /// 构造回调。
        build: Rc<LazyBuilder>,
        /// 记忆化单元：首次解析时写入。
        cell: OnceCell<Rc<SchemaNode>>,
    },
}

impl fmt::Debug for SchemaKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SchemaKind::Any => f.write_str("Any"),
            SchemaKind::Never => f.write_str("Never"),
            SchemaKind::Const(value) => f.debug_tuple("Const").field(value).finish(),
            SchemaKind::String => f.write_str("String"),
            SchemaKind::Number => f.write_str("Number"),
            SchemaKind::Boolean => f.write_str("Boolean"),
            SchemaKind::Object(fields) => f.debug_tuple("Object").field(fields).finish(),
            SchemaKind::Dict { inner, key } => f
                .debug_struct("Dict")
                .field("inner", inner)
                .field("key", key)
                .finish(),
            SchemaKind::Array(inner) => f.debug_tuple("Array").field(inner).finish(),
            SchemaKind::Tuple(list) => f.debug_tuple("Tuple").field(list).finish(),
            SchemaKind::Union(list) => f.debug_tuple("Union").field(list).finish(),
            SchemaKind::Intersect(list) => f.debug_tuple("Intersect").field(list).finish(),
            SchemaKind::Transform {
                inner, preserve, ..
            } => f
                .debug_struct("Transform")
                .field("inner", inner)
                .field("callback", &"<fn>")
                .field("preserve", preserve)
                .finish(),
            SchemaKind::Lazy { cell, .. } => f
                .debug_struct("Lazy")
                .field("built", &cell.get().is_some())
                .finish(),
        }
    }
}

/// schema 元数据（S16 的保留集；不做 `i18n` / `collapse` / `extra` / `badges`）。
///
/// 字段都是具体的值：`Option::None` / `false` 表示「未设置」。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SchemaMeta {
    /// 输入为空时的默认值；`None` 表示没有默认值。
    pub default: Option<Value>,
    /// 输入为空时报 `missing required value`（先于默认值）。
    pub required: bool,
    /// 固定对象路径上的稳定配置引用（S11）。
    pub volatile: bool,
    /// 解析器抛错时返回默认值而不抛（S3，节点级、不继承）。
    pub loose: bool,
    /// 数值 / 长度的下界（含）。
    pub min: Option<f64>,
    /// 数值 / 长度的上界（含）。
    pub max: Option<f64>,
    /// 数字的步长约束。
    pub step: Option<f64>,
    /// 字符串的正则约束（**M2 只保留元数据，见 `resolve` 的说明**）。
    pub pattern: Option<String>,
    /// 文档字段：说明。
    pub description: Option<String>,
    /// 文档字段：外部链接。
    pub link: Option<String>,
    /// 文档字段：备注。
    pub comment: Option<String>,
    /// 文档字段：表单隐藏。
    pub hidden: bool,
    /// 文档字段：已弃用。
    pub deprecated: bool,
    /// 文档字段：实验性。
    pub experimental: bool,
    /// 文档字段：渲染角色（例如 `secret`）。
    pub role: Option<String>,
}

impl SchemaMeta {
    /// 把外层（例如 `Lazy` 节点）的元数据与内层合并：内层已设置的字段优先。
    ///
    /// 对应 dsh 的 `{...outer.meta, ...inner.meta}`；Rust 的元数据字段都是具体值，
    /// 因此把 `None` / `false` 当作「未设置」。
    pub(crate) fn merged_with(&self, outer: &SchemaMeta) -> SchemaMeta {
        SchemaMeta {
            default: self.default.clone().or_else(|| outer.default.clone()),
            required: self.required || outer.required,
            volatile: self.volatile || outer.volatile,
            loose: self.loose || outer.loose,
            min: self.min.or(outer.min),
            max: self.max.or(outer.max),
            step: self.step.or(outer.step),
            pattern: self.pattern.clone().or_else(|| outer.pattern.clone()),
            description: self
                .description
                .clone()
                .or_else(|| outer.description.clone()),
            link: self.link.clone().or_else(|| outer.link.clone()),
            comment: self.comment.clone().or_else(|| outer.comment.clone()),
            hidden: self.hidden || outer.hidden,
            deprecated: self.deprecated || outer.deprecated,
            experimental: self.experimental || outer.experimental,
            role: self.role.clone().or_else(|| outer.role.clone()),
        }
    }

    fn is_empty(&self) -> bool {
        self.default.is_none()
            && !self.required
            && !self.volatile
            && !self.loose
            && self.min.is_none()
            && self.max.is_none()
            && self.step.is_none()
            && self.pattern.is_none()
            && self.description.is_none()
            && self.link.is_none()
            && self.comment.is_none()
            && !self.hidden
            && !self.deprecated
            && !self.experimental
            && self.role.is_none()
    }

    fn to_json(&self) -> Value {
        let mut object = Map::new();
        if let Some(default) = &self.default {
            object.insert("default".into(), default.clone());
        }
        if self.required {
            object.insert("required".into(), Value::Bool(true));
        }
        if self.volatile {
            object.insert("volatile".into(), Value::Bool(true));
        }
        if self.loose {
            object.insert("loose".into(), Value::Bool(true));
        }
        for (key, value) in [("min", self.min), ("max", self.max), ("step", self.step)] {
            if let Some(value) = value {
                object.insert(key.into(), Value::from(value));
            }
        }
        if self.hidden {
            object.insert("hidden".into(), Value::Bool(true));
        }
        if self.deprecated {
            object.insert("deprecated".into(), Value::Bool(true));
        }
        if self.experimental {
            object.insert("experimental".into(), Value::Bool(true));
        }
        for (key, value) in [
            ("pattern", &self.pattern),
            ("description", &self.description),
            ("link", &self.link),
            ("comment", &self.comment),
            ("role", &self.role),
        ] {
            if let Some(value) = value {
                object.insert(key.into(), Value::String(value.clone()));
            }
        }
        Value::Object(object)
    }

    fn from_json(object: &Map<String, Value>) -> Result<SchemaMeta, ValidationError> {
        let boolean = |key: &str| -> Result<bool, ValidationError> {
            match object.get(key) {
                None => Ok(false),
                Some(Value::Bool(value)) => Ok(*value),
                Some(_) => Err(ValidationError::new(format!(
                    "schema meta \"{key}\" must be a boolean"
                ))),
            }
        };
        let number = |key: &str| -> Result<Option<f64>, ValidationError> {
            match object.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(value) => value.as_f64().map(Some).ok_or_else(|| {
                    ValidationError::new(format!("schema meta \"{key}\" must be a number"))
                }),
            }
        };
        let text = |key: &str| -> Result<Option<String>, ValidationError> {
            match object.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(value)) => Ok(Some(value.clone())),
                Some(_) => Err(ValidationError::new(format!(
                    "schema meta \"{key}\" must be a string"
                ))),
            }
        };
        Ok(SchemaMeta {
            default: object.get("default").cloned(),
            required: boolean("required")?,
            volatile: boolean("volatile")?,
            loose: boolean("loose")?,
            min: number("min")?,
            max: number("max")?,
            step: number("step")?,
            pattern: text("pattern")?,
            description: text("description")?,
            link: text("link")?,
            comment: text("comment")?,
            hidden: boolean("hidden")?,
            deprecated: boolean("deprecated")?,
            experimental: boolean("experimental")?,
            role: text("role")?,
        })
    }
}

impl SchemaNode {
    fn bare(kind: SchemaKind, default: Option<Value>) -> SchemaNode {
        SchemaNode {
            meta: SchemaMeta {
                default,
                ..SchemaMeta::default()
            },
            kind,
        }
    }

    /// `any`：原样返回。
    pub fn any() -> SchemaNode {
        Self::bare(SchemaKind::Any, None)
    }

    /// `never`：只接受空值。
    pub fn never() -> SchemaNode {
        Self::bare(SchemaKind::Never, None)
    }

    /// `const`：深比较相等才通过。
    pub fn const_value(value: Value) -> SchemaNode {
        Self::bare(SchemaKind::Const(value), None)
    }

    /// 字符串节点。
    pub fn string() -> SchemaNode {
        Self::bare(SchemaKind::String, None)
    }

    /// 数字节点。
    pub fn number() -> SchemaNode {
        Self::bare(SchemaKind::Number, None)
    }

    /// 布尔节点。
    pub fn boolean() -> SchemaNode {
        Self::bare(SchemaKind::Boolean, None)
    }

    /// 对象节点（默认值 `{}`，对应 dsh `z.object` 自动带的默认值）。
    pub fn object<K: Into<String>>(
        fields: impl IntoIterator<Item = (K, SchemaNode)>,
    ) -> SchemaNode {
        let fields = fields
            .into_iter()
            .map(|(key, child)| (key.into(), child))
            .collect();
        Self::bare(SchemaKind::Object(fields), Some(Value::Object(Map::new())))
    }

    /// 字典节点（默认值 `{}`）。
    pub fn dict(inner: SchemaNode, key: SchemaNode) -> SchemaNode {
        Self::bare(
            SchemaKind::Dict {
                inner: Box::new(inner),
                key: Box::new(key),
            },
            Some(Value::Object(Map::new())),
        )
    }

    /// 数组节点（默认值 `[]`）。
    pub fn array(inner: SchemaNode) -> SchemaNode {
        Self::bare(
            SchemaKind::Array(Box::new(inner)),
            Some(Value::Array(Vec::new())),
        )
    }

    /// 元组节点（默认值 `[]`）。
    pub fn tuple(list: Vec<SchemaNode>) -> SchemaNode {
        Self::bare(SchemaKind::Tuple(list), Some(Value::Array(Vec::new())))
    }

    /// 联合节点。
    pub fn union(list: Vec<SchemaNode>) -> SchemaNode {
        Self::bare(SchemaKind::Union(list), None)
    }

    /// 交集节点。
    pub fn intersect(list: Vec<SchemaNode>) -> SchemaNode {
        Self::bare(SchemaKind::Intersect(list), None)
    }

    /// 变换节点（`preserve = false`：同时回调结果与适配后值）。
    pub fn transform(inner: SchemaNode, callback: Rc<TransformCallback>) -> SchemaNode {
        Self::transform_preserve(inner, callback, false)
    }

    /// 变换节点（`preserve` 为真时只回调结果）。
    pub fn transform_preserve(
        inner: SchemaNode,
        callback: Rc<TransformCallback>,
        preserve: bool,
    ) -> SchemaNode {
        Self::bare(
            SchemaKind::Transform {
                inner: Box::new(inner),
                callback,
                preserve,
            },
            None,
        )
    }

    /// 延迟构造节点（递归 schema 用；首次解析时构造并记忆化）。
    pub fn lazy(build: Rc<LazyBuilder>) -> SchemaNode {
        Self::bare(
            SchemaKind::Lazy {
                build,
                cell: OnceCell::new(),
            },
            None,
        )
    }

    /// 设默认值（空输入时取它；与 simplify 的「等于默认不落盘」共用）。
    #[must_use]
    pub fn default_value(mut self, value: Value) -> SchemaNode {
        self.meta.default = Some(value);
        self
    }

    /// 标记 required：空输入报 `missing required value`（先于默认值）。
    #[must_use]
    pub fn required(mut self) -> SchemaNode {
        self.meta.required = true;
        self
    }

    /// 标记 volatile：固定对象路径上的稳定配置引用（S11）。
    ///
    /// 重复标记在 Rust 侧是幂等的：dsh 的 `volatile()` 对已标记的节点抛 TypeError，
    /// 而 Rust 的「重复包装」由类型层拒绝（`Volatile<Volatile<T>>` 编译不过，见 `Volatile`）。
    #[must_use]
    pub fn volatile(mut self) -> SchemaNode {
        self.meta.volatile = true;
        self
    }

    /// 标记 loose：本节点解析失败时返回默认值（S3，节点级、不继承）。
    #[must_use]
    pub fn loose(mut self) -> SchemaNode {
        self.meta.loose = true;
        self
    }

    /// 设 `min` 约束。
    #[must_use]
    pub fn min(mut self, value: f64) -> SchemaNode {
        self.meta.min = Some(value);
        self
    }

    /// 设 `max` 约束。
    #[must_use]
    pub fn max(mut self, value: f64) -> SchemaNode {
        self.meta.max = Some(value);
        self
    }

    /// 设 `step` 约束。
    #[must_use]
    pub fn step(mut self, value: f64) -> SchemaNode {
        self.meta.step = Some(value);
        self
    }

    /// 设 `pattern`（只保留元数据；M2 不执行匹配，见 `resolve`）。
    #[must_use]
    pub fn pattern(mut self, value: impl Into<String>) -> SchemaNode {
        self.meta.pattern = Some(value.into());
        self
    }

    /// 设 `description`。
    #[must_use]
    pub fn description(mut self, value: impl Into<String>) -> SchemaNode {
        self.meta.description = Some(value.into());
        self
    }

    /// 设 `link`。
    #[must_use]
    pub fn link(mut self, value: impl Into<String>) -> SchemaNode {
        self.meta.link = Some(value.into());
        self
    }

    /// 设 `comment`。
    #[must_use]
    pub fn comment(mut self, value: impl Into<String>) -> SchemaNode {
        self.meta.comment = Some(value.into());
        self
    }

    /// 设 `hidden`。
    #[must_use]
    pub fn hidden(mut self) -> SchemaNode {
        self.meta.hidden = true;
        self
    }

    /// 设 `deprecated`。
    #[must_use]
    pub fn deprecated(mut self) -> SchemaNode {
        self.meta.deprecated = true;
        self
    }

    /// 设 `experimental`。
    #[must_use]
    pub fn experimental(mut self) -> SchemaNode {
        self.meta.experimental = true;
        self
    }

    /// 设 `role`（例如 `secret`；遍历 / 脱敏属产品层，本 crate 只保留元数据）。
    #[must_use]
    pub fn role(mut self, value: impl Into<String>) -> SchemaNode {
        self.meta.role = Some(value.into());
        self
    }

    /// 取对象节点的声明字段 schema（非对象节点返回 `None`）。
    pub fn field(&self, name: &str) -> Option<&SchemaNode> {
        match &self.kind {
            SchemaKind::Object(fields) => fields
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, child)| child),
            _ => None,
        }
    }

    /// 复制一份并剥掉 volatile 标志（解析时先剥标志解析内层，成功后再按 volatile 记录路径）。
    pub fn without_volatile(&self) -> SchemaNode {
        let mut node = self.clone();
        node.meta.volatile = false;
        node
    }

    /// 节点形状的类型名（`any` / `string` / … / `lazy`），与 dsh 的 `schema.type` 同名。
    pub fn type_name(&self) -> &'static str {
        match &self.kind {
            SchemaKind::Any => "any",
            SchemaKind::Never => "never",
            SchemaKind::Const(_) => "const",
            SchemaKind::String => "string",
            SchemaKind::Number => "number",
            SchemaKind::Boolean => "boolean",
            SchemaKind::Object(_) => "object",
            SchemaKind::Dict { .. } => "dict",
            SchemaKind::Array(_) => "array",
            SchemaKind::Tuple(_) => "tuple",
            SchemaKind::Union(_) => "union",
            SchemaKind::Intersect(_) => "intersect",
            SchemaKind::Transform { .. } => "transform",
            SchemaKind::Lazy { .. } => "lazy",
        }
    }

    /// 类型串（对齐 dsh 的 `schema.toString()`；union / intersect 的错误文案用它）。
    pub fn type_string(&self, inline: bool) -> String {
        match &self.kind {
            SchemaKind::Any => "any".to_string(),
            SchemaKind::Never => "never".to_string(),
            SchemaKind::Const(value) => match value {
                Value::String(text) => Value::String(text.clone()).to_string(),
                other => other.to_string(),
            },
            SchemaKind::String => "string".to_string(),
            SchemaKind::Number => "number".to_string(),
            SchemaKind::Boolean => "boolean".to_string(),
            SchemaKind::Object(fields) => {
                if fields.is_empty() {
                    "{}".to_string()
                } else {
                    let parts: Vec<String> = fields
                        .iter()
                        .map(|(key, child)| {
                            format!(
                                "{key}{}: {}",
                                if child.meta.required { "" } else { "?" },
                                child.type_string(false)
                            )
                        })
                        .collect();
                    format!("{{ {} }}", parts.join(", "))
                }
            }
            SchemaKind::Dict { inner, key } => {
                format!(
                    "{{ [key: {}]: {} }}",
                    key.type_string(false),
                    inner.type_string(false)
                )
            }
            SchemaKind::Array(inner) => format!("{}[]", inner.type_string(true)),
            SchemaKind::Tuple(list) => {
                let parts: Vec<String> =
                    list.iter().map(|child| child.type_string(false)).collect();
                format!("[{}]", parts.join(", "))
            }
            SchemaKind::Union(list) => {
                let parts: Vec<String> =
                    list.iter().map(|child| child.type_string(false)).collect();
                let joined = parts.join(" | ");
                if inline {
                    format!("({joined})")
                } else {
                    joined
                }
            }
            SchemaKind::Intersect(list) => {
                let parts: Vec<String> = list.iter().map(|child| child.type_string(true)).collect();
                parts.join(" & ")
            }
            SchemaKind::Transform { inner, .. } => inner.type_string(inline),
            SchemaKind::Lazy { .. } => "Schema<lazy>".to_string(),
        }
    }

    /// 把 schema 序列化成 JSON（对齐 dsh `schema.toJSON()` / `JSON.stringify(schema)` 的形状，
    /// 字段名沿用 `type` / `dict` / `inner` / `sKey` / `list` / `value` / `preserve` / `meta`）。
    ///
    /// `Transform` 的回调与 `Lazy` 的构造器不是数据，不会被序列化：`Transform` 只写出
    /// `type` / `inner` / `preserve`；`Lazy` 写出它构造出的内层节点（未构造时现构造一次，
    /// 但不记忆化、也不做 volatile 路径校验）。因此序列化产物里不会出现回调。
    ///
    /// # 递归 schema 与深度上限
    ///
    /// 递归 schema（例如 `#[config(lazy)] children: Vec<Self>`）在 JSON 里没有有限的完整表示：
    /// `Lazy` 每次构造都是新节点、没有稳定的 `Rc` 身份可去重，展开会无界递归。`to_json` 因此带
    /// **构造深度上限**（64 层）：到达上限的节点写成
    /// `{"type": "any"}` 占位，不会栈溢出。占位不是完整 schema——`from_json` 回读后递归处变成
    /// `any`（非递归字段照常往返）；需要完整语义时用 `#[derive(Config)]` / 手写 `Schema` 的类型
    /// 而不是序列化产物。
    pub fn to_json(&self) -> Value {
        self.to_json_at(0)
    }

    fn to_json_at(&self, depth: usize) -> Value {
        if depth >= TO_JSON_MAX_DEPTH {
            return placeholder_any();
        }
        let mut object = Map::new();
        object.insert("type".into(), Value::String(self.type_name().into()));
        match &self.kind {
            SchemaKind::Const(value) => {
                object.insert("value".into(), value.clone());
            }
            SchemaKind::Object(fields) => {
                let mut dict = Map::new();
                for (key, child) in fields {
                    dict.insert(key.clone(), child.to_json_at(depth + 1));
                }
                object.insert("dict".into(), Value::Object(dict));
            }
            SchemaKind::Dict { inner, key } => {
                object.insert("inner".into(), inner.to_json_at(depth + 1));
                object.insert("sKey".into(), key.to_json_at(depth + 1));
            }
            SchemaKind::Array(inner) => {
                object.insert("inner".into(), inner.to_json_at(depth + 1));
            }
            SchemaKind::Tuple(list) | SchemaKind::Union(list) | SchemaKind::Intersect(list) => {
                object.insert(
                    "list".into(),
                    Value::Array(
                        list.iter()
                            .map(|child| child.to_json_at(depth + 1))
                            .collect(),
                    ),
                );
            }
            SchemaKind::Transform {
                inner, preserve, ..
            } => {
                object.insert("inner".into(), inner.to_json_at(depth + 1));
                if *preserve {
                    object.insert("preserve".into(), Value::Bool(true));
                }
            }
            SchemaKind::Lazy { build, cell } => {
                let built = match cell.get() {
                    Some(inner) => (**inner).clone(),
                    None => build(),
                };
                let mut merged = built;
                merged.meta = merged.meta.merged_with(&self.meta);
                return merged.to_json_at(depth + 1);
            }
            SchemaKind::Any
            | SchemaKind::Never
            | SchemaKind::String
            | SchemaKind::Number
            | SchemaKind::Boolean => {}
        }
        if !self.meta.is_empty() {
            object.insert("meta".into(), self.meta.to_json());
        }
        Value::Object(object)
    }

    /// 从 JSON 还原 schema（`to_json` 的逆；无元数据的节点也接受，元数据按缺省补齐）。
    ///
    /// 元数据缺省时**不补** `object` / `array` 的自动默认值：那与 dsh 的
    /// `new Schema(JSON.parse(...))` 一致（反序列化不走工厂方法）。
    ///
    /// # Errors
    ///
    /// 形状不合法，或类型是 `transform` / `lazy`（回调与构造器不是数据，还原不出来）时返回
    /// `ValidationError`。
    pub fn from_json(value: &Value) -> Result<SchemaNode, ValidationError> {
        let object = value
            .as_object()
            .ok_or_else(|| ValidationError::new("schema node must be an object"))?;
        let type_name = object
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| ValidationError::new("schema node is missing \"type\""))?;
        let meta = match object.get("meta") {
            None | Some(Value::Null) => SchemaMeta::default(),
            Some(Value::Object(map)) => SchemaMeta::from_json(map)?,
            Some(_) => {
                return Err(ValidationError::new(
                    "schema node \"meta\" must be an object",
                ))
            }
        };
        let child = |key: &str| -> Result<SchemaNode, ValidationError> {
            let value = object.get(key).ok_or_else(|| {
                ValidationError::new(format!("schema node \"{type_name}\" is missing \"{key}\""))
            })?;
            SchemaNode::from_json(value)
        };
        let list = || -> Result<Vec<SchemaNode>, ValidationError> {
            let value = object
                .get("list")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    ValidationError::new(format!("schema node \"{type_name}\" is missing \"list\""))
                })?;
            value.iter().map(SchemaNode::from_json).collect()
        };
        let kind = match type_name {
            "any" => SchemaKind::Any,
            "never" => SchemaKind::Never,
            "string" => SchemaKind::String,
            "number" => SchemaKind::Number,
            "boolean" => SchemaKind::Boolean,
            "const" => SchemaKind::Const(object.get("value").cloned().ok_or_else(|| {
                ValidationError::new("schema node \"const\" is missing \"value\"")
            })?),
            "object" => {
                let dict = object
                    .get("dict")
                    .and_then(Value::as_object)
                    .ok_or_else(|| {
                        ValidationError::new("schema node \"object\" is missing \"dict\"")
                    })?;
                let mut fields = Vec::with_capacity(dict.len());
                for (key, child_value) in dict {
                    fields.push((key.clone(), SchemaNode::from_json(child_value)?));
                }
                SchemaKind::Object(fields)
            }
            "dict" => {
                let inner = child("inner")?;
                let key = match object.get("sKey") {
                    Some(key) => SchemaNode::from_json(key)?,
                    None => SchemaNode::string(),
                };
                SchemaKind::Dict {
                    inner: Box::new(inner),
                    key: Box::new(key),
                }
            }
            "array" => SchemaKind::Array(Box::new(child("inner")?)),
            "tuple" => SchemaKind::Tuple(list()?),
            "union" => SchemaKind::Union(list()?),
            "intersect" => SchemaKind::Intersect(list()?),
            other => {
                return Err(ValidationError::new(format!(
                    "unsupported serialized schema type \"{other}\""
                )))
            }
        };
        Ok(SchemaNode { meta, kind })
    }
}
