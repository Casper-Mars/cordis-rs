//! 作用域（方案 §4.1 / §6.5 的作用域准入真值表）：作用域键、父链、`scope_of` / `create_scope`、
//! 路由准入谓词——**无业务字段**。
//!
//! - [`ScopeKey`]：不透明的身份键（按身份比较）；父链挂在键上，一次绑定、成环即拒；
//! - [`scope_of`]：读 Context 上最近一层的作用域注解（走内核的 `Context::annotate` / `annotation`
//!   与 `ContextKey<ScopeKey>`，**不需要内核加字段**，F3 / API-20）；
//! - [`create_scope`]：铸造一个带作用域注解的子 Context（注册侧入口）；
//! - [`scope_admits`]：准入谓词（真值表见 §6.5：无标记的监听全收；打了标的只在「同键或祖先」收；
//!   下播不收；未打标的会话只有无标记的监听收）。
//!
//! **与 TS 的差异**（写进回执交 CTO）：TS 的 `createScope` 用 `ctx.plugin(scope)` 建一个可独立
//! dispose 的 fiber 并返回 `{ ctx, rawDispose, dispose }`；Rust 侧作用域注解挂在注解链上，注册仍归
//! 注册时那个 fiber 的 `ctx.effect`。本模块只落「带注解的子 Context + 父链」（`Scope` 没有自己的
//! fiber）；需要独立 disposal 的调用方在自己那层用 `ctx.effect` 管。若 P1-05 / P1-06 需要独立 fiber
//! 语义，回 CTO 确认（属方案层决定，不在卡里改口径）。
//!
//! 父链的绑定 / 成环不是 §6.7 的会话校验码：用本模块的 [`ScopeError`]（不新增 `session.*` 码，避免自造码）。

use std::cell::{Cell, RefCell};
use std::fmt;
use std::rc::Rc;

use cordis_core::{Context, ContextKey};

thread_local! {
    static NEXT_SCOPE_KEY_ID: Cell<u64> = const { Cell::new(1) };
}

/// Context 上的作用域注解键（内核按 `T` 的类型索引注解，`ContextKey` 只是类型标签）。
const SCOPE_KEY: ContextKey<ScopeKey> = ContextKey::new();

/// 作用域键（不透明的身份标识；克隆共享同一身份，按身份比较）。
#[derive(Clone)]
pub struct ScopeKey(Rc<ScopeKeyInner>);

struct ScopeKeyInner {
    id: u64,
    parent: RefCell<Option<ScopeKey>>,
}

impl ScopeKey {
    /// 铸造一个新的作用域键（无父）。
    pub fn new() -> Self {
        let id = NEXT_SCOPE_KEY_ID.with(|next| {
            let id = next.get();
            next.set(id + 1);
            id
        });
        ScopeKey(Rc::new(ScopeKeyInner {
            id,
            parent: RefCell::new(None),
        }))
    }

    /// 诊断用的序号（不参与任何等价判断）。
    pub fn id(&self) -> u64 {
        self.0.id
    }
}

impl Default for ScopeKey {
    fn default() -> Self {
        Self::new()
    }
}

impl PartialEq for ScopeKey {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for ScopeKey {}

impl fmt::Debug for ScopeKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ScopeKey").field(&self.0.id).finish()
    }
}

/// 作用域父链的错误（注册期不变式；不属于 §6.7 的会话校验码表）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeError {
    /// 这个键已经绑过父；重新绑定只能走原绑定返回的 [`ScopeParentBinding`]。
    AlreadyBound {
        /// 被绑定的键的 id。
        key: u64,
    },
    /// 这条父链会成环（沿父链走回自己）。
    Cycle {
        /// 被绑定的键的 id。
        key: u64,
        /// 想挂上去的父键的 id。
        parent: u64,
    },
}

impl fmt::Display for ScopeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ScopeError::AlreadyBound { key } => {
                write!(
                    f,
                    "scope key {key} is already bound to a parent; re-linking requires the binding returned by the original bind"
                )
            }
            ScopeError::Cycle { key, parent } => write!(
                f,
                "scope parent link would form a cycle (key {key}, parent {parent})"
            ),
        }
    }
}

impl std::error::Error for ScopeError {}

/// 某个键的父链绑定句柄：只有拿到它的人能重新链接父节点。
#[derive(Debug, Clone)]
pub struct ScopeParentBinding {
    key: ScopeKey,
}

impl ScopeParentBinding {
    /// 重新链接父节点（同一套成环检查）。
    ///
    /// # Errors
    ///
    /// [`ScopeError::Cycle`]：新父链会成环。
    pub fn rebind(&self, parent: &ScopeKey) -> Result<(), ScopeError> {
        link_scope_parent(&self.key, parent)
    }
}

fn link_scope_parent(key: &ScopeKey, parent: &ScopeKey) -> Result<(), ScopeError> {
    let mut cursor = Some(parent.clone());
    while let Some(current) = cursor {
        if current == *key {
            return Err(ScopeError::Cycle {
                key: key.id(),
                parent: parent.id(),
            });
        }
        cursor = current.0.parent.borrow().clone();
    }
    *key.0.parent.borrow_mut() = Some(parent.clone());
    Ok(())
}

/// 把 `parent` 绑成 `key` 的外层作用域（一次；已绑过即拒）。
///
/// # Errors
///
/// [`ScopeError::AlreadyBound`]（已有父）/ [`ScopeError::Cycle`]（会成环）。
pub fn bind_scope_parent(
    key: &ScopeKey,
    parent: &ScopeKey,
) -> Result<ScopeParentBinding, ScopeError> {
    if key.0.parent.borrow().is_some() {
        return Err(ScopeError::AlreadyBound { key: key.id() });
    }
    link_scope_parent(key, parent)?;
    Ok(ScopeParentBinding { key: key.clone() })
}

/// 读一个键的外层作用域（根作用域回 `None`）。
pub fn scope_parent_of(key: &ScopeKey) -> Option<ScopeKey> {
    key.0.parent.borrow().clone()
}

/// 从键到最外层祖先的链（最近优先；`None` 给空链）。
pub fn scope_chain_of(key: Option<&ScopeKey>) -> Vec<ScopeKey> {
    let mut chain = Vec::new();
    let mut cursor = key.cloned();
    while let Some(current) = cursor {
        cursor = current.0.parent.borrow().clone();
        chain.push(current);
    }
    chain
}

/// `create_scope` 的选项。
#[derive(Debug, Clone, Default)]
pub struct CreateScopeOptions {
    /// 外层作用域（先按 [`bind_scope_parent`] 绑定，句柄留在 scope 里）。
    pub parent: Option<ScopeKey>,
}

/// 铸造出来的注册作用域：带作用域注解的子 Context + 它的键（+ 可选父绑定句柄）。
#[derive(Debug, Clone)]
pub struct Scope {
    key: ScopeKey,
    ctx: Context,
    binding: Option<ScopeParentBinding>,
}

impl Scope {
    /// 作用域键。
    pub fn key(&self) -> &ScopeKey {
        &self.key
    }

    /// 走这个上下文做注册（注解沿父链可见；子上下文 `extend()` 也继承它）。
    pub fn ctx(&self) -> &Context {
        &self.ctx
    }

    /// 取出上下文。
    pub fn into_ctx(self) -> Context {
        self.ctx
    }

    /// 父链绑定句柄（有父时）。
    pub fn binding(&self) -> Option<&ScopeParentBinding> {
        self.binding.as_ref()
    }
}

/// 在 `ctx` 下铸造一个作用域：按 `options.parent` 绑父链，再把 `key` 注到子 Context 上。
///
/// # Errors
///
/// [`ScopeError::AlreadyBound`] / [`ScopeError::Cycle`]（父链绑定失败时不产出 Scope）。
pub fn create_scope(
    ctx: &Context,
    key: ScopeKey,
    options: &CreateScopeOptions,
) -> Result<Scope, ScopeError> {
    let binding = match &options.parent {
        Some(parent) => Some(bind_scope_parent(&key, parent)?),
        None => None,
    };
    let annotated = ctx.annotate(SCOPE_KEY, Rc::new(key.clone()));
    Ok(Scope {
        key,
        ctx: annotated,
        binding,
    })
}

/// 读 Context 最近一层的作用域标记（未打标回 `None`）。
pub fn scope_of(ctx: &Context) -> Option<ScopeKey> {
    ctx.annotation(SCOPE_KEY).map(|key| (*key).clone())
}

/// 路由准入谓词（§6.5 真值表）：`listener_scope` 是注册时的作用域标记，`target_scope` 是派发到的会话的作用域。
///
/// - 无标记的监听全收；
/// - 键 K 的监听：收同键、收 K 的后代（事件沿链向上走），不收祖先（不向下播）、不收别的支；
/// - 未打标的会话只有无标记的监听收。
pub fn scope_admits(listener_scope: Option<&ScopeKey>, target_scope: Option<&ScopeKey>) -> bool {
    let Some(tag) = listener_scope else {
        return true;
    };
    let mut cursor = target_scope.cloned();
    while let Some(current) = cursor {
        if current == *tag {
            return true;
        }
        cursor = current.0.parent.borrow().clone();
    }
    false
}
