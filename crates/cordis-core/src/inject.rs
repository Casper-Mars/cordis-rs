//! 依赖声明（K3）：插件声明「要哪些服务」，缺依赖时 fiber 停在 Pending。
//!
//! M1 只保留「需要哪些服务名」（解析与 epoch 在 fiber 的依赖收敛里，服务表见 `service` 模块）；
//! intercept 元数据仍留待后续里程碑。

use std::rc::Rc;

/// 一个 fiber 的依赖声明（K3）。顺序即声明序。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Inject {
    names: Vec<Rc<str>>,
}

impl Inject {
    /// 空声明：没有依赖的 fiber 直接就绪。
    pub fn none() -> Self {
        Self { names: Vec::new() }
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
