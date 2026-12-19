//! volatile 引用（S11、S20、D-M2-04 / D-M2-05）：`Volatile<T>` 与 `VolatileHandle`。
//!
//! - `Volatile<T>`：固定对象路径上的**稳定引用**。`get()` 给不可变快照（`Rc<T>`），
//!   内容只能由内核经 `VolatileHandle::assign` 换；`Clone` 共享同一个槽。
//! - `VolatileHandle`：类型擦除句柄（loader 只经它做提交与比较，不碰 `T`）：
//!   `path()` / `plain_value()` / `same_value()` / `assign()`。
//!
//! **重复包装在类型层写不出**：`Volatile<T>` 要求 `T: Serialize + DeserializeOwned`，而
//! `Volatile` 自己不实现这两个 trait，所以 `Volatile<Volatile<T>>` 编译不过（S11 的 Rust 落法）。
//! 运行期仍有 volatile 路径校验兜底（`resolve` 的第 1 步）。
//!
//! **等值口径**（S20 / D-M2-05）：`same_value` 比较的是序列化后的 JSON 值
//! （`serde_json::to_value` 的结果深比较）；整数与浮点分开（`1` 与 `1.0` 不相等，S21）。
//! **序列化失败不判等**：`same_value` 在任一侧 `Serialize` 失败（不能比较）时返回 `false`；
//! `plain_value` 的 `Value::Null` 退化只用于展示 / 回写，不参与相等判定。

use std::any::Any;
use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;

use super::error::{ConfigPath, ValidationError};

/// 类型擦除槽：`VolatileHandle` 只经它读写内容。
trait VolatileSlot {
    fn as_any(&self) -> &dyn Any;
    /// 内容序列化成 JSON；序列化失败回 `None`（不能比较，**不当成相等**）。
    fn try_plain_value(&self) -> Option<Value>;
    /// 展示 / 回写口径：序列化失败退回 `Value::Null`。
    fn plain_value(&self) -> Value {
        self.try_plain_value().unwrap_or(Value::Null)
    }
    fn assign_from(&self, source: &dyn VolatileSlot) -> bool;
}

struct Slot<T> {
    current: RefCell<Rc<T>>,
}

impl<T> VolatileSlot for Slot<T>
where
    T: Clone + Serialize + DeserializeOwned + 'static,
{
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn try_plain_value(&self) -> Option<Value> {
        let current = self.current.borrow().clone();
        serde_json::to_value(&*current).ok()
    }

    fn assign_from(&self, source: &dyn VolatileSlot) -> bool {
        let Some(other) = source.as_any().downcast_ref::<Slot<T>>() else {
            return false;
        };
        let next = other.current.borrow().clone();
        *self.current.borrow_mut() = next;
        true
    }
}

/// 固定对象路径上的稳定配置引用（S11、S20、D-M2-04）。
///
/// `T` 必须可克隆且能落到 JSON（`Serialize + DeserializeOwned`）：快照按值持有
/// （`Rc<T>` 不可变），换值只经 `VolatileHandle::assign`。
///
/// `Clone` 共享同一槽：克隆出来的引用看见同一份内容、同一次提交。
///
/// # 例子：稳定引用与快照
///
/// ```
/// use cordis_core::schema::Volatile;
/// use serde_json::json;
///
/// let reference = Volatile::<serde_json::Value>::new(json!({"list": ["a"]}));
/// let snapshot = reference.get();
/// assert_eq!(snapshot["list"][0], "a");
/// // 克隆共享同一个槽（这里用句柄提交来验证）
/// let handle = cordis_core::schema::VolatileHandle::new(Default::default(), &reference);
/// let other = Volatile::<serde_json::Value>::new(json!({"list": ["b"]}));
/// let other_handle = cordis_core::schema::VolatileHandle::new(Default::default(), &other);
/// assert!(handle.assign(&other_handle));
/// assert_eq!(reference.get()["list"][0], "b");
/// ```
///
/// # 例子：重复包装写不出（T-VOL-03）
///
/// ```compile_fail
/// use cordis_core::schema::Volatile;
///
/// // `Volatile<T>` 自己不实现 `Serialize` / `DeserializeOwned`，所以套两层编译不过：
/// let nested: Volatile<Volatile<String>> = Volatile::new(Volatile::new("x".into()));
/// ```
pub struct Volatile<T>
where
    T: Clone + Serialize + DeserializeOwned + 'static,
{
    slot: Rc<Slot<T>>,
}

impl<T> Clone for Volatile<T>
where
    T: Clone + Serialize + DeserializeOwned + 'static,
{
    fn clone(&self) -> Self {
        Volatile {
            slot: self.slot.clone(),
        }
    }
}

impl<T> fmt::Debug for Volatile<T>
where
    T: Clone + Serialize + DeserializeOwned + 'static,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Volatile")
            .field("value", &self.slot.plain_value())
            .finish()
    }
}

impl<T> Volatile<T>
where
    T: Clone + Serialize + DeserializeOwned + 'static,
{
    /// 用一份快照值造引用（值按值持有，调用方之后的修改不影响这份快照）。
    pub fn new(value: T) -> Volatile<T> {
        Volatile {
            slot: Rc::new(Slot {
                current: RefCell::new(Rc::new(value)),
            }),
        }
    }

    /// 从 JSON 值造引用（`T` 反序列化失败时报 `ValidationError`；类型化配置构造用）。
    ///
    /// # Errors
    ///
    /// 值不是 `T` 能反序列化的形状时返回 `ValidationError`。
    pub fn from_value(value: Value) -> Result<Volatile<T>, ValidationError> {
        let typed: T = serde_json::from_value(value)
            .map_err(|error| ValidationError::new(format!("volatile value: {error}")))?;
        Ok(Volatile::new(typed))
    }

    /// 当前不可变快照。
    pub fn get(&self) -> Rc<T> {
        self.slot.current.borrow().clone()
    }

    /// 造一个挂在 `path` 上的类型擦除句柄（clone 共享同一个槽）。
    pub fn handle(&self, path: ConfigPath) -> VolatileHandle {
        VolatileHandle::new(path, self)
    }
}

/// volatile 引用的类型擦除句柄（loader 只经它做提交与比较，不碰 `T`）。
#[derive(Clone)]
pub struct VolatileHandle {
    path: ConfigPath,
    slot: Rc<dyn VolatileSlot>,
}

impl fmt::Debug for VolatileHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VolatileHandle")
            .field("path", &self.path.to_string())
            .field("value", &self.plain_value())
            .finish()
    }
}

impl VolatileHandle {
    /// 给一份 `Volatile<T>` 造句柄，路径是它在配置里的位置（根引用是空路径）。
    pub fn new<T>(path: ConfigPath, volatile: &Volatile<T>) -> VolatileHandle
    where
        T: Clone + Serialize + DeserializeOwned + 'static,
    {
        VolatileHandle {
            path,
            slot: volatile.slot.clone(),
        }
    }

    /// 引用在配置里的路径（根引用是空路径，显示为 `$`）。
    pub fn path(&self) -> &ConfigPath {
        &self.path
    }

    /// 内容的可序列化形状（快照的 JSON 值）。
    ///
    /// **退化口径**：`T` 的 `Serialize` 失败时（例如非字符串键的 map）退回 `Value::Null`——
    /// 本方法只用于展示 / 回写。比较路径用 [`VolatileHandle::same_value`]，它不把序列化失败
    /// 当成相等。
    pub fn plain_value(&self) -> Value {
        self.slot.plain_value()
    }

    /// 内容是否相等（按序列化后的 JSON 值比较，D-M2-05 / S20）。
    ///
    /// **序列化失败（不能比较）时返回 `false`**：不把「两边都序列化失败、都退回 null」当成
    /// 相等，否则真变更会被提交判定漏掉（loader 的 volatile 提交靠它判「内容变了没」）。
    pub fn same_value(&self, other: &VolatileHandle) -> bool {
        match (self.slot.try_plain_value(), other.slot.try_plain_value()) {
            (Some(left), Some(right)) => left == right,
            _ => false,
        }
    }

    /// 把 `source` 的快照换进本引用（提交引用；类型不同则不提交并返回 false）。
    pub fn assign(&self, source: &VolatileHandle) -> bool {
        self.slot.assign_from(&*source.slot)
    }
}
