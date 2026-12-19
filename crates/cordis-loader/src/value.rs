//! 共享配置值 [`ConfigValue`]：与 JSON 同构、节点可共享（`Rc`）。
//!
//! 语义来源：设计 `docs/tech/m2-config-loader-design-v1.0.md` §6.7、D-M2-19；账本
//! `docs/parity-schema.md` S21；行为断言 S-YML-01（取值）与 A-2（共享身份）。
//!
//! 这个类型长成这样，是被 L8 的两条写回路径逼出来的：
//!
//! - **共享节点**：`stringify_entries` 永远不输出 alias（重复结构写全），`Include::dump` 要保留
//!   alias 输出。dsh 靠 JS 对象身份（`structuredClone` 保共享）做到；Rust 侧只有保留共享节点
//!   才能做到——纯 `serde_json::Value` 会把 alias 展开成两份，写回时再也认不出来。
//!   [`ConfigValue::identity`] 就是给写回层看的节点身份。
//! - **整数与浮点分开存**：YAML 1.2 core 的 `1` 与 `1.0` 是两个值（JS 只有一个 number）。这是
//!   有意的差异，写进账本 S21；[`ConfigValue`] 的 `PartialEq` 里 `Int(1) != Float(1.0)`。
//! - **对象保序**：schema 声明的键在前、未知键按输入序（账本 S5）——所以对象是插入序的表
//!   （[crate::value::ConfigObject]），不是 `BTreeMap`；也没有为它引入 `indexmap`（§9.1 的依赖
//!   面只允许 `serde_json` 与 YAML crate）。
//! - **边界显式**：交给 schema / 插件的地方一律走 [`ConfigValue::to_json`]，不自动转换。

use std::rc::Rc;

use serde_json::{Map, Number, Value};

/// 与 JSON 同构的配置值，节点可共享（`Rc`）。
///
/// 容器（`Str` / `Array` / `Object`）的内部是 `Rc`：`clone()` 共享同一节点而不是拷一份，
/// 这样「同一个值在两处出现」的身份能被写回层看出来（[`ConfigValue::identity`]）。
///
/// 等值口径（与账本 S21、D-M2-05 的 JSON 口径一致）：深比较，**对象键序无关**、数组有序；
/// `Int(1)` 与 `Float(1.0)` **不相等**；`Float(NaN)` 与自身不相等（IEEE 口径）。
#[derive(Clone, Debug)]
pub enum ConfigValue {
    /// YAML / JSON 的 `null`（也是 YAML 1.2 core 的 `~` 与空值）。
    Null,
    /// 布尔。
    Bool(bool),
    /// 整数（`i64`）：YAML 1.2 core 的十进制 / `0o` / `0x`。
    Int(i64),
    /// 浮点（`f64`）：YAML 1.2 core 的小数 / 指数 / `.inf` / `.nan`。
    Float(f64),
    /// 字符串（`Rc<str>`，克隆即共享）。
    Str(Rc<str>),
    /// 数组（`Rc<Vec<_>>`）。
    Array(Rc<Vec<ConfigValue>>),
    /// 对象（`Rc` 里头是插入序的表，见 [`ConfigObject`]）。
    Object(Rc<ConfigObject>),
}

impl ConfigValue {
    /// 便捷构造：字符串。
    pub fn str(text: impl Into<Rc<str>>) -> Self {
        Self::Str(text.into())
    }

    /// 便捷构造：数组（把 `Vec` 包进 `Rc`）。
    pub fn array(items: Vec<ConfigValue>) -> Self {
        Self::Array(Rc::new(items))
    }

    /// 便捷构造：对象（把 [`ConfigObject`] 包进 `Rc`）。
    pub fn object(object: ConfigObject) -> Self {
        Self::Object(Rc::new(object))
    }

    /// 对象取键；非对象返回 `None`。
    pub fn get(&self, key: &str) -> Option<&ConfigValue> {
        match self {
            Self::Object(object) => object.get(key),
            _ => None,
        }
    }

    /// 数组取下标；非数组或越界返回 `None`。
    pub fn index(&self, index: usize) -> Option<&ConfigValue> {
        match self {
            Self::Array(items) => items.get(index),
            _ => None,
        }
    }

    /// 共享节点的身份：同一 `Rc` 节点被多处引用时返回同一个值，**写回层据此决定是否输出
    /// `&anchor` / `*alias`**（设计 §6.7、D-M2-19）。
    ///
    /// 只有容器（`Str` / `Array` / `Object`）有身份：`Null` / `Bool` / `Int` / `Float` 是栈上值，
    /// 没有可共享的节点，返回 `None`。
    ///
    /// 说明：`Str` 的身份取字符串数据的地址（`str::as_ptr`）。空串在 Rust 里没有自己的分配，
    /// 两个不同来源的空 `Rc<str>` 可能拿到同一个地址——写回层最多因此多写一个 alias 或少写一个，
    /// 读回的值不变（账本 S21 的共享语义只在「同一节点」上有意义）。
    pub fn identity(&self) -> Option<usize> {
        match self {
            Self::Str(text) => Some(text.as_ptr() as usize),
            Self::Array(items) => Some(Rc::as_ptr(items) as usize),
            Self::Object(object) => Some(Rc::as_ptr(object) as usize),
            _ => None,
        }
    }

    /// 到 `serde_json::Value` 的**显式**边界转换（交给 schema / 插件用；D-M2-19）。
    ///
    /// - 对象转成 `serde_json::Map`（本仓库没开 `preserve_order`，键序在边界上按字母序，
    ///   值相等性不受影响）；
    /// - `Float` 的非有限值（`.inf` / `.nan`）在 JSON 里没有表示，落成 `null`——与 JS 的
    ///   `JSON.stringify` 一致，差异记在账本（D-M2-05 已登记 NaN 口径）。
    pub fn to_json(&self) -> Value {
        match self {
            Self::Null => Value::Null,
            Self::Bool(flag) => Value::Bool(*flag),
            Self::Int(number) => Value::Number(Number::from(*number)),
            Self::Float(number) => match Number::from_f64(*number) {
                Some(number) => Value::Number(number),
                None => Value::Null,
            },
            Self::Str(text) => Value::String(text.to_string()),
            Self::Array(items) => Value::Array(items.iter().map(ConfigValue::to_json).collect()),
            Self::Object(object) => Value::Object(
                object
                    .iter()
                    .map(|(key, value)| (key.to_owned(), value.to_json()))
                    .collect::<Map<String, Value>>(),
            ),
        }
    }

    /// 从 `serde_json::Value` 转进来（JSON 是 YAML 1.2 的子集，但 JSON 侧的值可能来自
    /// schema / 插件，往返时走这一步）。
    ///
    /// 无符号整数超出 `i64` 时落成 `Float`（`ConfigValue::Int` 只有一个 `i64` 口径）。
    pub fn from_json(value: &Value) -> Self {
        match value {
            Value::Null => Self::Null,
            Value::Bool(flag) => Self::Bool(*flag),
            Value::Number(number) => {
                if let Some(int) = number.as_i64() {
                    Self::Int(int)
                } else if let Some(found) = number.as_f64() {
                    Self::Float(found)
                } else {
                    // `as_f64` 对 JSON 数值总是 Some；这一支只为把类型收敛，不留 panic。
                    Self::Null
                }
            }
            Value::String(text) => Self::str(text.as_str()),
            Value::Array(items) => Self::array(items.iter().map(ConfigValue::from_json).collect()),
            Value::Object(object) => {
                let mut result = ConfigObject::new();
                for (key, value) in object {
                    result.insert(key.as_str(), ConfigValue::from_json(value));
                }
                Self::object(result)
            }
        }
    }
}

impl PartialEq for ConfigValue {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Null, Self::Null) => true,
            (Self::Bool(left), Self::Bool(right)) => left == right,
            (Self::Int(left), Self::Int(right)) => left == right,
            (Self::Float(left), Self::Float(right)) => left == right,
            (Self::Str(left), Self::Str(right)) => left == right,
            (Self::Array(left), Self::Array(right)) => left == right,
            (Self::Object(left), Self::Object(right)) => left == right,
            _ => false,
        }
    }
}

/// 插入序的对象：`String → ConfigValue` 的键值表（设计 §6.7 的 `IndexMap` 口径）。
///
/// 为什么不是 `BTreeMap`：schema 声称的键在前、未知键按输入序（账本 S5）。为什么不是 `indexmap`：
/// §9.1 的依赖面只允许 `serde_json` 与 YAML crate。配置文件的对象都很小，线性查键足够。
///
/// `insert` 对已存在的键**原位替换**（保持首次出现的顺序），对齐 JS 对象的赋值语义。
/// 等值按「键序无关」比较（与 `serde_json::Value` 的深比较口径一致）。
#[derive(Clone, Debug, Default)]
pub struct ConfigObject {
    entries: Vec<(Rc<str>, ConfigValue)>,
}

impl ConfigObject {
    /// 空对象。
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// 键的个数。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 是否空对象。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 查键。
    pub fn get(&self, key: &str) -> Option<&ConfigValue> {
        self.entries
            .iter()
            .find(|(name, _)| name.as_ref() == key)
            .map(|(_, value)| value)
    }

    /// 这个键在不在。
    pub fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// 写键：已存在则原位替换并返回旧值（保持首次出现的顺序），否则追加并返回 `None`。
    pub fn insert(&mut self, key: impl Into<Rc<str>>, value: ConfigValue) -> Option<ConfigValue> {
        let key = key.into();
        match self.entries.iter_mut().find(|(name, _)| *name == key) {
            Some((_, slot)) => Some(std::mem::replace(slot, value)),
            None => {
                self.entries.push((key, value));
                None
            }
        }
    }

    /// 按键值对迭代（插入序）。
    pub fn iter(&self) -> impl Iterator<Item = (&str, &ConfigValue)> + '_ {
        self.entries
            .iter()
            .map(|(key, value)| (key.as_ref(), value))
    }

    /// 按插入序迭代键。
    pub fn keys(&self) -> impl Iterator<Item = &str> + '_ {
        self.entries.iter().map(|(key, _)| key.as_ref())
    }
}

impl PartialEq for ConfigObject {
    fn eq(&self, other: &Self) -> bool {
        self.entries.len() == other.entries.len()
            && self
                .entries
                .iter()
                .all(|(key, value)| other.get(key).is_some_and(|found| found == value))
    }
}

impl FromIterator<(Rc<str>, ConfigValue)> for ConfigObject {
    fn from_iter<T: IntoIterator<Item = (Rc<str>, ConfigValue)>>(iter: T) -> Self {
        let mut object = Self::new();
        for (key, value) in iter {
            object.insert(key, value);
        }
        object
    }
}
