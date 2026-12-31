//! 两个事件的钩子链（方案 §4.1 / §6.4；账本 P104-B18 / B19；账本 §10 例外 E8 / E9）。
//!
//! 事件名逐字同上游，**不走内核事件总线**（D-P1-04-11 / E8；P1-05 的 E1 同一条）：
//!
//! | 事件 | 常量 | 模式 | 过滤 |
//! |---|---|---|---|
//! | `system-prompt/assemble` | [`ASSEMBLE_EVENT`] | 同步 waterfall（[`AssembleListener`]） | **按作用域**：`scope_admits`；近作用域先、全局最后、同层注册序 |
//! | `system-prompt/change` | [`CHANGE_EVENT`] | emit（[`ChangeListener`]） | **不过滤**（全局变化影响每个作用域） |
//!
//! `assemble` 的语义（方案 §6.4）：
//!
//! 1. **注册序 + 作用域近者在前**：按 `scope_chain_of(context.scope())` 的顺序（本作用域 → 父链），
//!    全局层的监听者最后；同层按注册顺序；
//! 2. **作用域准入**：监听者注册时的 `Option<ScopeKey>` 与 `context.scope()` 过 `scope_admits`，
//!    不通过就整条跳过；别的作用域（兄弟 / 后代）的监听者**不跑**；
//! 3. **`next` 委托**：[AssembleNext::call] 把（可能改过的）呈现面交给后面的链并把结果回传；
//! 4. **短路**：监听者不调 `next` 直接回自己的 [`PromptPresentation`]；
//! 5. **`next` 调两次**：同一个 [`AssembleNext`] 的第二次调用回 [`PromptFault::Invariant`]，消息逐字
//!    `system-prompt/assemble next was called more than once`；
//! 6. **快照**：派发前对监听者表做快照（监听里再注册 / 释放**本次看不到**，方案 §6.11）。
//!
//! `change` 的语义（方案 §6.2 第 4 条 / §6.4 / E9）：注册 / 释放各发一次、**不过滤**；监听者 panic
//! 被兜住、只记一条 warn（`system-prompt` 日志门面）、**不回滚**那次贡献；监听里再挂监听只记一条
//! warn、不观察嵌套注册（照 P1-05 `tools/change` 的同型做法）。监听者 **返回 Err** 的
//! `assemble` 失败按瀑布语义原样上抛（水落石出，不吞）。

use std::cell::{Cell, RefCell};
use std::fmt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;

use cordis_core::Logger;

use crate::scope::{scope_admits, scope_chain_of, ScopeKey};
use crate::system_prompt::context::AssembleContext;
use crate::system_prompt::fault::PromptFault;
use crate::system_prompt::values::PromptPresentation;

/// 事件名：`system-prompt/assemble`（waterfall；同步、按作用域过滤）。
pub const ASSEMBLE_EVENT: &str = "system-prompt/assemble";
/// 事件名：`system-prompt/change`（emit；无载荷、不过滤）。
pub const CHANGE_EVENT: &str = "system-prompt/change";

/// `next` 被调两次时的 `Invariant` 消息（方案 §5.6 / §6.4；`{event} next was called more than once`）。
pub fn next_called_twice_message(event: &str) -> String {
    format!("{event} next was called more than once")
}

/// `system-prompt/assemble` 监听者（方案 §6.4）：拿当前呈现面与本次 `context`；调 `next` 走后面的链
/// （把改过的呈现面交给下一位），不调 `next` 直接回自己的呈现面就是短路。
pub trait AssembleListener {
    /// 一次装配瀑布的一环。
    fn on_assemble(
        &self,
        presentation: PromptPresentation,
        context: &AssembleContext,
        next: AssembleNext,
    ) -> Result<PromptPresentation, PromptFault>;
}

/// `system-prompt/change` 监听者（方案 §6.4）：注册 / 释放各发一次、不过滤；panic 被收成一条 warn。
pub trait ChangeListener {
    /// 一次变化通知（没有载荷；上游 `system-prompt/change` 是空载荷 emit）。
    fn on_change(&self);
}

/// `system-prompt/assemble` 的「下一环」句柄（每个监听者一份；同一个句柄调两次 ⇒ `Invariant`）。
///
/// `call(presentation)` 把呈现面交给后面的链并把结果回传（走到表尾 = 原样返回收到的呈现面）。
#[derive(Clone)]
pub struct AssembleNext {
    called: Rc<Cell<bool>>,
    run: Rc<dyn Fn(PromptPresentation) -> Result<PromptPresentation, PromptFault>>,
}

impl AssembleNext {
    fn new(run: Rc<dyn Fn(PromptPresentation) -> Result<PromptPresentation, PromptFault>>) -> Self {
        Self {
            called: Rc::new(Cell::new(false)),
            run,
        }
    }

    /// 走后面的链（把 `presentation` 交给下一位监听者）；同一个 `next` 只能调一次，
    /// 第二次回 [PromptFault::Invariant]（消息逐字 `system-prompt/assemble next was called more than once`）。
    pub fn call(
        &self,
        presentation: PromptPresentation,
    ) -> Result<PromptPresentation, PromptFault> {
        if self.called.replace(true) {
            return Err(PromptFault::invariant(next_called_twice_message(
                ASSEMBLE_EVENT,
            )));
        }
        (self.run)(presentation)
    }
}

impl fmt::Debug for AssembleNext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AssembleNext")
            .field("called", &self.called.get())
            .finish()
    }
}

/// 一条注册过的监听者（`id` 用于摘掉自己那一条；`scope` 是注册时的作用域标记）。
struct ListenerSlot<L: ?Sized> {
    id: u64,
    scope: Option<ScopeKey>,
    listener: Rc<L>,
}

/// 两个事件（`system-prompt/assemble` / `system-prompt/change`）的钩子链（方案 §6.4）。
pub struct PromptHookChain {
    logger: Logger,
    assemble: RefCell<Vec<ListenerSlot<dyn AssembleListener>>>,
    change: RefCell<Vec<ListenerSlot<dyn ChangeListener>>>,
    next_id: Cell<u64>,
    emitting: Cell<bool>,
}

impl fmt::Debug for PromptHookChain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PromptHookChain")
            .field("assemble_listeners", &self.assemble.borrow().len())
            .field("change_listeners", &self.change.borrow().len())
            .finish()
    }
}

impl PromptHookChain {
    /// 造一条空链（`logger` 是 `system-prompt` 日志门面，`change` 的监听失败 / 嵌套注册记 warn 用它）。
    pub fn new(logger: Logger) -> Self {
        Self {
            logger,
            assemble: RefCell::new(Vec::new()),
            change: RefCell::new(Vec::new()),
            next_id: Cell::new(1),
            emitting: Cell::new(false),
        }
    }

    fn mint_id(&self) -> u64 {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        id
    }

    /// 挂一个 `system-prompt/assemble` 监听者（`scope` = 注册时的作用域标记；`None` = 全局层）。
    pub fn add_assemble_listener(
        &self,
        scope: Option<&ScopeKey>,
        listener: Rc<dyn AssembleListener>,
    ) -> u64 {
        let id = self.mint_id();
        self.assemble.borrow_mut().push(ListenerSlot {
            id,
            scope: scope.cloned(),
            listener,
        });
        id
    }

    /// 摘掉一个 `system-prompt/assemble` 监听者（摘两次无副作用）。
    pub fn remove_assemble_listener(&self, id: u64) {
        self.assemble.borrow_mut().retain(|entry| entry.id != id);
    }

    /// 挂一个 `system-prompt/change` 监听者（`scope` 只是记录；`change` 派发**不过滤**）。
    pub fn add_change_listener(
        &self,
        scope: Option<&ScopeKey>,
        listener: Rc<dyn ChangeListener>,
    ) -> u64 {
        if self.emitting.get() {
            self.logger.warn(
                "system-prompt/change listener registered another listener; nesting is not observed",
            );
        }
        let id = self.mint_id();
        self.change.borrow_mut().push(ListenerSlot {
            id,
            scope: scope.cloned(),
            listener,
        });
        id
    }

    /// 摘掉一个 `system-prompt/change` 监听者（摘两次无副作用）。
    pub fn remove_change_listener(&self, id: u64) {
        self.change.borrow_mut().retain(|entry| entry.id != id);
    }

    /// `system-prompt/assemble` 的监听者条数（`diagnostics().assemble_listeners`）。
    pub fn assemble_listeners(&self) -> usize {
        self.assemble.borrow().len()
    }

    /// `system-prompt/change` 的监听者条数（`diagnostics().change_listeners`）。
    pub fn change_listeners(&self) -> usize {
        self.change.borrow().len()
    }

    /// 跑一次 `system-prompt/assemble` waterfall（同步）。
    ///
    /// 监听者表在派发前做快照（监听里再注册 / 释放本次看不到）；准入顺序 = 近作用域先、全局最后、
    /// 同层注册序；第一个监听者拿到的 `context` 就是调用方的那个引用（后续环拿内容相同的克隆）。
    ///
    /// # Errors
    ///
    /// 监听者回的任何 [PromptFault]（含 `next` 调两次的 `Invariant`）原样上抛。
    pub fn assemble(
        &self,
        presentation: PromptPresentation,
        context: &AssembleContext,
    ) -> Result<PromptPresentation, PromptFault> {
        let listeners: Rc<Vec<Rc<dyn AssembleListener>>> =
            Rc::new(admitted(&self.assemble.borrow(), context.scope()));
        assemble_step(listeners, 0, presentation, context)
    }

    /// 发一次 `system-prompt/change`（**不过滤**：每个监听者都收到，顺序 = 注册序）。
    ///
    /// 监听者 panic 被兜住、只记一条 warn、**不回滚**贡献（E9）；派发途中再发一次（监听里注册了
    /// 东西）只记一条 warn、不嵌套派发。
    pub fn change(&self) {
        if self.emitting.get() {
            self.logger
                .warn("system-prompt/change emitted while dispatching; nesting is not observed");
            return;
        }
        self.emitting.set(true);
        let _guard = EmittingGuard {
            flag: &self.emitting,
        };
        let listeners: Vec<Rc<dyn ChangeListener>> = self
            .change
            .borrow()
            .iter()
            .map(|entry| entry.listener.clone())
            .collect();
        for listener in listeners {
            let outcome = catch_unwind(AssertUnwindSafe(|| listener.on_change()));
            if let Err(payload) = outcome {
                self.logger.warn(format!(
                    "{CHANGE_EVENT} listener failed: {}; the contribution stays registered",
                    panic_message(payload.as_ref())
                ));
            }
        }
    }
}

/// `emitting` 的 RAII 守卫：离开作用域时复位（派发中途 panic 也不留脏状态）。
struct EmittingGuard<'a> {
    flag: &'a Cell<bool>,
}

impl Drop for EmittingGuard<'_> {
    fn drop(&mut self) {
        self.flag.set(false);
    }
}

/// 某次落 `system-prompt/assemble` 应当经过的监听者：作用域近者在前（本作用域 → 父链），全局层
/// 最后；同层按注册顺序；作用域准入不通过的整条跳过（方案 §6.4 第 1 / 2 条）。
fn admitted(
    entries: &[ListenerSlot<dyn AssembleListener>],
    target: Option<&ScopeKey>,
) -> Vec<Rc<dyn AssembleListener>> {
    let chain = scope_chain_of(target);
    let mut ordered: Vec<Rc<dyn AssembleListener>> = Vec::new();
    for key in &chain {
        for entry in entries {
            if entry.scope.as_ref() == Some(key) && scope_admits(entry.scope.as_ref(), target) {
                ordered.push(entry.listener.clone());
            }
        }
    }
    for entry in entries {
        if entry.scope.is_none() {
            ordered.push(entry.listener.clone());
        }
    }
    ordered
}

/// `system-prompt/assemble` 链的一步：走到表尾就把呈现面原样回传。
fn assemble_step(
    listeners: Rc<Vec<Rc<dyn AssembleListener>>>,
    index: usize,
    presentation: PromptPresentation,
    context: &AssembleContext,
) -> Result<PromptPresentation, PromptFault> {
    let Some(listener) = listeners.get(index).cloned() else {
        return Ok(presentation);
    };
    let next = {
        let listeners = listeners.clone();
        let context = context.clone();
        AssembleNext::new(Rc::new(move |presentation| {
            assemble_step(listeners.clone(), index + 1, presentation, &context)
        }))
    };
    listener.on_assemble(presentation, context, next)
}

/// 从 panic 载荷里取消息文本（不带栈 / 路径）。
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "listener panicked".to_string())
}
