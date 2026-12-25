//! 消息投影注册表（§6.6）：注册表本身是共享的 `Rc`，会话与表面管理器借用同一份，
//! 所以注册 / 卸载对已存在的会话立刻生效（卸载后缓存过它的派生读拒读，码 `session.projection_removed`）。
//!
//! 本单元**零个内置定义**（D-P1-01-06）。

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use crate::session::SessionMessageProjection;

/// 服务与所有会话共享的投影定义表（插入顺序；按 `type_name` 查）。
pub(crate) struct ProjectionRegistry {
    entries: RefCell<Vec<Rc<dyn SessionMessageProjection>>>,
}

impl fmt::Debug for ProjectionRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<String> = self
            .entries
            .borrow()
            .iter()
            .map(|projection| projection.type_name().to_string())
            .collect();
        f.debug_struct("ProjectionRegistry")
            .field("types", &names)
            .finish()
    }
}

impl ProjectionRegistry {
    pub(crate) fn new() -> Rc<Self> {
        Rc::new(Self {
            entries: RefCell::new(Vec::new()),
        })
    }

    /// 借用快照（按注册顺序）。
    pub(crate) fn snapshot(&self) -> Vec<Rc<dyn SessionMessageProjection>> {
        self.entries.borrow().clone()
    }

    /// 按事件类型名找一个定义（首个匹配）。
    pub(crate) fn find(&self, type_name: &str) -> Option<Rc<dyn SessionMessageProjection>> {
        self.entries
            .borrow()
            .iter()
            .find(|projection| projection.type_name() == type_name)
            .cloned()
    }

    /// 这个定义（按身份）是否还在表里。
    pub(crate) fn contains(&self, candidate: &Rc<dyn SessionMessageProjection>) -> bool {
        self.entries
            .borrow()
            .iter()
            .any(|projection| Rc::ptr_eq(projection, candidate))
    }

    /// 追加一份定义（重复类型由服务面先拦）。
    pub(crate) fn push(&self, projection: Rc<dyn SessionMessageProjection>) {
        self.entries.borrow_mut().push(projection);
    }

    /// 按身份摘掉一份定义（卸载）。
    pub(crate) fn remove(&self, candidate: &Rc<dyn SessionMessageProjection>) {
        self.entries
            .borrow_mut()
            .retain(|projection| !Rc::ptr_eq(projection, candidate));
    }
}
