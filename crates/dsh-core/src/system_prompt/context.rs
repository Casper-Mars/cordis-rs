//! 装配上下文与归属标签（方案 §4.1 / §4.4 ④ / §6.1；账本 §10 例外 E5）。
//!
//! - [`AssembleContext`]：一次装配的输入（可选的会话 / 作用域 / 取消令牌 + `TypeId` 扩展袋）。
//!   上游靠 `declare module` 合并（`agent` / `modelSelection` / `toolStep`）；Rust 用
//!   `Vec<(TypeId, Rc<dyn Any>)>`，**P1-06 / P1-11 只填不改**（`new().with_session(..).with_scope(..)`
//!   `.with_cancel(..).with_extension(..)`）。`cancel` 只给 provider 读：同步装配没有中断点；
//! - [`PromptKind`] / [`PromptOwner`]：插值报错与文案里的归属标签（`section` / `context` + 名字）。
//!
//! 本文件是值层：不 `use` 服务 / 注册表面；`Session` 句柄经模块根转一手（`use crate::system_prompt::Session`）。

use std::any::{Any, TypeId};
use std::fmt;
use std::rc::Rc;

use crate::cancel::CancelToken;
use crate::scope::ScopeKey;
use crate::system_prompt::Session;

/// 一次装配的上下文（上游 `AssembleContext`）：会话 / 作用域 / 取消令牌 + 扩展袋。
///
/// `Debug` 手写（`dyn Any` 不能 `Debug`）：只打印字段「有没有」与扩展个数，不打印值。
#[derive(Clone, Default)]
pub struct AssembleContext {
    session: Option<Rc<Session>>,
    scope: Option<ScopeKey>,
    cancel: Option<CancelToken>,
    extensions: Vec<(TypeId, Rc<dyn Any>)>,
}

impl AssembleContext {
    /// 空上下文（全局 provider 参与、无会话、无作用域、无取消令牌、无扩展）。
    pub fn new() -> Self {
        AssembleContext::default()
    }

    /// 带上接收系统更新的会话（缺省 = 只要注册面呈现：`rendered` 为空、`session: None`）。
    pub fn with_session(mut self, session: Rc<Session>) -> Self {
        self.session = Some(session);
        self
    }

    /// 带上参与本次装配的作用域（缺省 = 只有全局 provider 参与）。
    pub fn with_scope(mut self, scope: ScopeKey) -> Self {
        self.scope = Some(scope);
        self
    }

    /// 带上本次装配请求的取消令牌（**只给 provider 读**：同步装配没有中断点，见 E5）。
    pub fn with_cancel(mut self, cancel: CancelToken) -> Self {
        self.cancel = Some(cancel);
        self
    }

    /// 塞一个扩展（同 `TypeId` 后写覆盖）。P1-06 的 `Rc<ModelSelection>` / P1-05 的
    /// `Rc<StepDeclarations>`、P1-11 的事实类型都走这条（**只填不改**）。
    pub fn with_extension<T: Any>(mut self, value: Rc<T>) -> Self {
        let id = TypeId::of::<T>();
        match self
            .extensions
            .iter_mut()
            .find(|(existing, _)| *existing == id)
        {
            Some(slot) => slot.1 = value,
            None => self.extensions.push((id, value)),
        }
        self
    }

    /// 会话句柄（`None` = 不做准入、不写系统消息）。
    pub fn session(&self) -> Option<&Rc<Session>> {
        self.session.as_ref()
    }

    /// 作用域键（`None` = 只有全局 provider / 无主体的监听者参与）。
    pub fn scope(&self) -> Option<&ScopeKey> {
        self.scope.as_ref()
    }

    /// 取消令牌。
    pub fn cancel(&self) -> Option<&CancelToken> {
        self.cancel.as_ref()
    }

    /// 取一个扩展（没塞过 ⇒ `None`）。
    pub fn extension<T: Any>(&self) -> Option<Rc<T>> {
        let id = TypeId::of::<T>();
        self.extensions
            .iter()
            .find(|(existing, _)| *existing == id)
            .and_then(|(_, value)| Rc::clone(value).downcast::<T>().ok())
    }

    /// 已塞的扩展个数（诊断 / 断言用）。
    pub fn extension_count(&self) -> usize {
        self.extensions.len()
    }
}

impl fmt::Debug for AssembleContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AssembleContext")
            .field("session", &self.session.is_some())
            .field("scope", &self.scope.is_some())
            .field("cancel", &self.cancel.is_some())
            .field("extensions", &self.extensions.len())
            .finish()
    }
}

/// 被插值 / 被归属的输入种类：段（`section`）或运行上下文（`context`）。
///
/// 报错文案里的 `{kind}` 就是它（[`PromptKind::as_str`] 给 `"section"` / `"context"`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PromptKind {
    /// 系统提示段（`render_prompt` 的输入）。
    Section,
    /// 运行时上下文快照的贡献（`render_context_sections` 的输入）。
    Context,
}

impl PromptKind {
    /// 文案里的 `{kind}`（`"section"` / `"context"`）。
    pub const fn as_str(self) -> &'static str {
        match self {
            PromptKind::Section => "section",
            PromptKind::Context => "context",
        }
    }
}

impl fmt::Display for PromptKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 插值归属：种类 + 名字（上游 `interpolate(input, variables, kind)` 的两个归属字段）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptOwner {
    kind: PromptKind,
    name: String,
}

impl PromptOwner {
    /// 由种类与名字构造。
    pub fn new(kind: PromptKind, name: impl Into<String>) -> Self {
        PromptOwner {
            kind,
            name: name.into(),
        }
    }

    /// 段的归属。
    pub fn section(name: impl Into<String>) -> Self {
        PromptOwner::new(PromptKind::Section, name)
    }

    /// context 的归属。
    pub fn context(name: impl Into<String>) -> Self {
        PromptOwner::new(PromptKind::Context, name)
    }

    /// 种类。
    pub fn kind(&self) -> PromptKind {
        self.kind
    }

    /// 名字。
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl fmt::Display for PromptOwner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} \"{}\"", self.kind, self.name)
    }
}
