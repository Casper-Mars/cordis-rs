//! 依赖声明（K3）：插件声明「要哪些服务」，缺依赖时 fiber 停在 Pending。
//!
//! M2 起每条依赖可以带一份**按服务的 intercept 配置**（[dsh 的 `inject: { svc: { … } }`]）：
//! 服务提供方注册的可用性谓词（`provide_with_intercept_check`，K3 的 `impl.check`）能读到
//! 「依赖方声明的这份配置」（例如 loader 的 `{ loader: { await: true } }`）。没有声明的服务读到的
//! 是 `None`。解析与合并归服务自己（内核只把声明原样交过去）。
//!
//! 加性：M1 的 `names` / `push` / `of` / `with` / `contains` / `is_empty` 面不变；
//! 新增 `with_intercept` / `set_intercept` / `intercept`。

use std::fmt;
use std::rc::Rc;

use crate::context::InterceptValue;

/// 一个 fiber 的依赖声明（K3）。顺序即声明序。
///
/// `intercepts` 与 `names` 平行：一条服务名一条 intercept 配置（同一条依赖只有一份，后写覆盖先写）。
#[derive(Clone, Default)]
pub struct Inject {
    names: Vec<Rc<str>>,
    intercepts: Vec<(Rc<str>, InterceptValue)>,
}

impl fmt::Debug for Inject {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Inject")
            .field("names", &self.names)
            .field(
                "intercepts",
                &self
                    .intercepts
                    .iter()
                    .map(|(name, _)| &**name)
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl PartialEq for Inject {
    /// 等值口径：服务名按序相同，intercept 配置按**指针身份**比较（`Rc<dyn Any>` 没有通用等值）。
    fn eq(&self, other: &Self) -> bool {
        self.names == other.names
            && self.intercepts.len() == other.intercepts.len()
            && self.intercepts.iter().zip(&other.intercepts).all(
                |((left_name, left_value), (right_name, right_value))| {
                    left_name == right_name && Rc::ptr_eq(left_value, right_value)
                },
            )
    }
}

impl Eq for Inject {}

impl Inject {
    /// 空声明：没有依赖的 fiber 直接就绪。
    pub fn none() -> Self {
        Self {
            names: Vec::new(),
            intercepts: Vec::new(),
        }
    }

    /// 按服务名列表造一个声明；同名只留第一条。
    pub fn of(names: &[&str]) -> Self {
        let mut inject = Self::none();
        for name in names {
            inject.push(name);
        }
        inject
    }

    /// 追加一个依赖（`internal/plugin` 期间追加依赖的接缝，T-LIFE-07）。
    pub fn push(&mut self, name: &str) {
        if !self.contains(name) {
            self.names.push(Rc::from(name));
        }
    }

    /// 链表式追加，便于一处写完。
    #[must_use]
    pub fn with(mut self, name: &str) -> Self {
        self.push(name);
        self
    }

    /// 记下某个依赖的 intercept 配置（服务提供方的 check 读它；`{ loader: { await: true } }`）。
    ///
    /// 服务名不在依赖表里时一并加进去（声明了配置就是声明了依赖）；已有配置就替换。
    pub fn set_intercept(&mut self, name: &str, value: InterceptValue) {
        if let Some((_, current)) = self.intercepts.iter_mut().find(|(key, _)| &**key == name) {
            *current = value;
            return;
        }
        self.push(name);
        self.intercepts.push((Rc::from(name), value));
    }

    /// 链表式记一条 intercept 配置。
    #[must_use]
    pub fn with_intercept(mut self, name: &str, value: InterceptValue) -> Self {
        self.set_intercept(name, value);
        self
    }

    /// 某个依赖声明的 intercept 配置（依赖方没声明就是 `None`）。
    pub fn intercept(&self, name: &str) -> Option<InterceptValue> {
        self.intercepts
            .iter()
            .find(|(key, _)| &**key == name)
            .map(|(_, value)| value.clone())
    }

    /// 某条依赖是否声明了 intercept 配置（诊断用）。
    pub fn has_intercept(&self, name: &str) -> bool {
        self.intercepts.iter().any(|(key, _)| &**key == name)
    }

    /// 声明的服务名（声明序）。
    ///
    /// 给的是 `&str` 迭代器而不是 `&[Rc<str>]`：调用方只想读名字，不该为了读一个名字去搬 `Rc`。
    pub fn names(&self) -> impl Iterator<Item = &str> + '_ {
        self.names.iter().map(|name| &**name)
    }

    /// 是否声明了某个服务。
    pub fn contains(&self, name: &str) -> bool {
        self.names.iter().any(|item| &**item == name)
    }

    /// 是否没有任何依赖。
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }
}

impl From<&[&str]> for Inject {
    fn from(names: &[&str]) -> Self {
        Inject::of(names)
    }
}

impl From<Vec<&str>> for Inject {
    fn from(names: Vec<&str>) -> Self {
        Inject::of(&names)
    }
}
