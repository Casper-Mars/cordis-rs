//! `fs` 的四条产品层钩子链（方案 §6.3 + v1.1 §6；账本 P107-B3 / B4 / B5 / B71 的断言面）。
//!
//! **不是内核事件总线**（与 `tools` / `system-prompt` / `agent/*` 同一条先例）：事件名逐字同上游
//! `packages/fs/fs/src/index.ts` 的声明，载体是本文件的 [`FsHookChain`]。
//!
//! | 链 | 常量 | 模式 | 语义 |
//! |---|---|---|---|
//! | `fs/write-intent` | [`WRITE_INTENT_EVENT`] | 单槽 waterfall | 按注册序问，**第一个返回 `Some` 的赢**（`register_write_intent` / `write_intent`） |
//! | `fs/edit-intent` | [`EDIT_INTENT_EVENT`] | 单槽 waterfall | 同上，返回版本守卫（`register_edit_intent` / `edit_intent`） |
//! | `fs/delete-intent` | [`DELETE_INTENT_EVENT`] | 单槽 waterfall | 与 `edit-intent` **同形**，返回版本守卫（`register_delete_intent` / `delete_intent`） |
//! | `fs/observed` | [`OBSERVED_EVENT`] | 同步 emit | 按注册序同步跑，**第一个 `Err` 立即返回**（`register_observed` / `emit_observed`） |
//!
//! 写死的口径：
//!
//! 1. **单槽（首个 `Some` 赢）**：`None` 继续问下一位；赢家之后的人**不再被问**；全 `None` ⇒ `None`
//!    （= 无守卫写 / 无守卫编辑，**不是第三档**）。`fs/write-intent` 的赢家决定这一次写的守卫
//!    （`createIfAbsent` / `replaceIfVersion`）；`fs/edit-intent` 与 `fs/delete-intent` 的赢家给出这一次
//!    的版本守卫。
//! 2. **不暴露 `next()` 闭包**（例外 E12）：上游的 `next()` 委托形态在 Rust 里等价于「按序问、首个
//!    `Some` 赢」，P1 没有链内组合需求（批次 2 的 `fs-observation-policy` 是**独占式**监听者 —— 上游
//!    自己也写「occupy the single decision slot — do NOT call next()」）。批次 2 真要「委托下游再加工」
//!    就再加一个 `Next` 参数（加性）。
//! 3. **`observed` 是同步 emit**：监听者是同步记录器，`Err` **让调用失败**（上游：监听者抛错让调用
//!    失败），返回值没有异步通道 —— 注册签名不接受 Future。第一个 `Err` 之后就返回，后面的人不跑。
//! 4. **`actor` 是不透明的 `Option<&Rc<dyn Any>>`**（D-P1-07-06）：上游是 `object | undefined`；
//!    P1 无监听者，P1-13 传 `ToolCallContext`。
//! 5. **零内建监听者**（不变式 I14）：四条链建出来都是空的，无人返回 `Some` 时调用方拿到 `None`。
//! 6. **注册挂到注册方的 fiber 上**（`ctx.effect`，D-P1-07-05；照 `tools` / `system_prompt` 的同形先例）：
//!    注册方 fiber 卸载 / HMR 重载时监听者自动摘除，返回的 `Disposer` 也能提前摘。注册在已 dispose /
//!    正在卸载的 `ctx` 上被拒（`lifecycle.inactive_effect`），且**不会进表**（`add` 在 `ctx.effect` 的
//!    init 闭包里）。
//! 7. **派发前对监听者表做快照**：监听者在派发里再注册 / 释放**本次看不到**（同 `system_prompt`），
//!    也不会有 `RefCell` 重入问题。
//! 8. **监听者 panic 不兜**：`observed` 的失败通道就是 `Err`（不是日志）；panic 是缺陷，照常上抛。

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::fmt;
use std::rc::Rc;

use cordis_core::{Context, CordisError, Disposer};

use crate::error::DshError;
use crate::fs::values::{FsObservation, FsTarget, FsVersion, FsWriteIntent};

/// 事件名：`fs/write-intent`（单槽 waterfall；首个 `Some(FsWriteIntent)` 赢）。
pub const WRITE_INTENT_EVENT: &str = "fs/write-intent";
/// 事件名：`fs/edit-intent`（单槽 waterfall；首个 `Some(FsVersion)` 赢）。
pub const EDIT_INTENT_EVENT: &str = "fs/edit-intent";
/// 事件名：`fs/delete-intent`（单槽 waterfall；与 `fs/edit-intent` 同形）。
pub const DELETE_INTENT_EVENT: &str = "fs/delete-intent";
/// 事件名：`fs/observed`（同步 emit；首个 `Err` 短路并上抛）。
pub const OBSERVED_EVENT: &str = "fs/observed";

/// `fs/write-intent` 的监听者：按目标与不透明 `actor` 决定这一次写的守卫（`None` = 不归我决定）。
type WriteIntentListener = dyn Fn(&FsTarget, Option<&Rc<dyn Any>>) -> Option<FsWriteIntent>;
/// `fs/edit-intent` / `fs/delete-intent` 的监听者：决定这一次的版本守卫（`None` = 不归我决定）。
type VersionIntentListener = dyn Fn(&FsTarget, Option<&Rc<dyn Any>>) -> Option<FsVersion>;
/// `fs/observed` 的监听者：同步记录一次观察；`Err` 让调用失败。
type ObservedListener =
    dyn Fn(&FsTarget, &FsObservation, Option<&Rc<dyn Any>>) -> Result<(), DshError>;

/// 一条注册过的监听者（`id` 用于摘掉自己那一条）。
struct ListenerSlot<L: ?Sized> {
    id: u64,
    listener: Rc<L>,
}

/// 四条产品层钩子链（`fs/write-intent` / `fs/edit-intent` / `fs/delete-intent` / `fs/observed`）。
///
/// 链本身是纯值容器（四条空的 `Vec` + 一个计数器）：**没有内建监听者**（I14），也不持有 `Context`。
/// 注册走 `register_*`（挂到调用方 `ctx` 的 fiber 上，回 `Disposer`）；查询 / 派发走
/// `write_intent` / `edit_intent` / `delete_intent` / `emit_observed`。
/// 后端（`fs_local` / `fs_sandbox`）拿着它做守卫与观察，不要自己再造一张表。
pub struct FsHookChain {
    write_intent: Rc<RefCell<Vec<ListenerSlot<WriteIntentListener>>>>,
    edit_intent: Rc<RefCell<Vec<ListenerSlot<VersionIntentListener>>>>,
    delete_intent: Rc<RefCell<Vec<ListenerSlot<VersionIntentListener>>>>,
    observed: Rc<RefCell<Vec<ListenerSlot<ObservedListener>>>>,
    next_id: Cell<u64>,
}

impl FsHookChain {
    /// 造一组空链（四条都空 —— 零内建监听者）。
    pub fn new() -> Self {
        FsHookChain {
            write_intent: Rc::new(RefCell::new(Vec::new())),
            edit_intent: Rc::new(RefCell::new(Vec::new())),
            delete_intent: Rc::new(RefCell::new(Vec::new())),
            observed: Rc::new(RefCell::new(Vec::new())),
            next_id: Cell::new(1),
        }
    }

    fn mint_id(&self) -> u64 {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        id
    }

    /// 把一条监听者挂进某条链（`ctx.effect`，卸载即摘；回可提前摘的 `Disposer`）。
    fn add_listener<L: ?Sized + 'static>(
        &self,
        ctx: &Context,
        label: &str,
        chain: &Rc<RefCell<Vec<ListenerSlot<L>>>>,
        listener: Rc<L>,
    ) -> Result<Disposer, CordisError> {
        let id = self.mint_id();
        let chain = Rc::clone(chain);
        ctx.effect(label, move |_scope| {
            chain.borrow_mut().push(ListenerSlot { id, listener });
            let chain = Rc::clone(&chain);
            Ok(Disposer::from_fn(move || {
                chain.borrow_mut().retain(|entry| entry.id != id);
            }))
        })
    }

    /// 挂一个 `fs/write-intent` 监听者（单槽；注册序即询问序）。
    ///
    /// 注册挂到 `ctx` 的 fiber 上（`ctx.effect`，label = `fs.onWriteIntent()`）：注册方卸载 / HMR 重载时
    /// 自动摘除。
    ///
    /// # Errors
    ///
    /// `cordis_core::CordisError`：`lifecycle.inactive_effect`（fiber 正在卸载 / 已 dispose）。
    pub fn register_write_intent(
        &self,
        ctx: &Context,
        listener: impl Fn(&FsTarget, Option<&Rc<dyn Any>>) -> Option<FsWriteIntent> + 'static,
    ) -> Result<Disposer, CordisError> {
        let listener: Rc<WriteIntentListener> = Rc::new(listener);
        let chain = Rc::clone(&self.write_intent);
        self.add_listener(ctx, "fs.onWriteIntent()", &chain, listener)
    }

    /// 挂一个 `fs/edit-intent` 监听者（单槽；注册序即询问序）。
    ///
    /// # Errors
    ///
    /// 同 [`FsHookChain::register_write_intent`]。
    pub fn register_edit_intent(
        &self,
        ctx: &Context,
        listener: impl Fn(&FsTarget, Option<&Rc<dyn Any>>) -> Option<FsVersion> + 'static,
    ) -> Result<Disposer, CordisError> {
        let listener: Rc<VersionIntentListener> = Rc::new(listener);
        let chain = Rc::clone(&self.edit_intent);
        self.add_listener(ctx, "fs.onEditIntent()", &chain, listener)
    }

    /// 挂一个 `fs/delete-intent` 监听者（单槽；与 `fs/edit-intent` 同形：返回版本守卫）。
    ///
    /// # Errors
    ///
    /// 同 [`FsHookChain::register_write_intent`]。
    pub fn register_delete_intent(
        &self,
        ctx: &Context,
        listener: impl Fn(&FsTarget, Option<&Rc<dyn Any>>) -> Option<FsVersion> + 'static,
    ) -> Result<Disposer, CordisError> {
        let listener: Rc<VersionIntentListener> = Rc::new(listener);
        let chain = Rc::clone(&self.delete_intent);
        self.add_listener(ctx, "fs.onDeleteIntent()", &chain, listener)
    }

    /// 挂一个 `fs/observed` 监听者（同步 emit；监听者返回 `Err` 让调用失败）。
    ///
    /// # Errors
    ///
    /// 同 [`FsHookChain::register_write_intent`]。
    pub fn register_observed(
        &self,
        ctx: &Context,
        listener: impl Fn(&FsTarget, &FsObservation, Option<&Rc<dyn Any>>) -> Result<(), DshError>
            + 'static,
    ) -> Result<Disposer, CordisError> {
        let listener: Rc<ObservedListener> = Rc::new(listener);
        let chain = Rc::clone(&self.observed);
        self.add_listener(ctx, "fs.onObserved()", &chain, listener)
    }

    /// 问这一次写该用的守卫：**首个返回 `Some` 的赢**，后面的不再问；都 `None` ⇒ `None`。
    pub fn write_intent(
        &self,
        target: &FsTarget,
        actor: Option<&Rc<dyn Any>>,
    ) -> Option<FsWriteIntent> {
        let listeners: Vec<Rc<WriteIntentListener>> = self
            .write_intent
            .borrow()
            .iter()
            .map(|entry| Rc::clone(&entry.listener))
            .collect();
        listeners
            .iter()
            .find_map(|listener| listener(target, actor))
    }

    /// 问这一次编辑该用的版本守卫：**首个返回 `Some` 的赢**，后面的不再问；都 `None` ⇒ `None`。
    pub fn edit_intent(&self, target: &FsTarget, actor: Option<&Rc<dyn Any>>) -> Option<FsVersion> {
        let listeners: Vec<Rc<VersionIntentListener>> = self
            .edit_intent
            .borrow()
            .iter()
            .map(|entry| Rc::clone(&entry.listener))
            .collect();
        listeners
            .iter()
            .find_map(|listener| listener(target, actor))
    }

    /// 问这一次删除该用的版本守卫：**首个返回 `Some` 的赢**，后面的不再问；都 `None` ⇒ `None`。
    pub fn delete_intent(
        &self,
        target: &FsTarget,
        actor: Option<&Rc<dyn Any>>,
    ) -> Option<FsVersion> {
        let listeners: Vec<Rc<VersionIntentListener>> = self
            .delete_intent
            .borrow()
            .iter()
            .map(|entry| Rc::clone(&entry.listener))
            .collect();
        listeners
            .iter()
            .find_map(|listener| listener(target, actor))
    }

    /// 同步派发一次观察：按注册序逐个跑，**第一个 `Err` 立即返回**（后面的人不跑），全 `Ok` ⇒ `Ok`。
    pub fn emit_observed(
        &self,
        target: &FsTarget,
        observation: &FsObservation,
        actor: Option<&Rc<dyn Any>>,
    ) -> Result<(), DshError> {
        let listeners: Vec<Rc<ObservedListener>> = self
            .observed
            .borrow()
            .iter()
            .map(|entry| Rc::clone(&entry.listener))
            .collect();
        for listener in listeners {
            listener(target, observation, actor)?;
        }
        Ok(())
    }

    /// 四条链各自的监听者条数（`[write-intent, edit-intent, delete-intent, observed]`；诊断用）。
    pub fn listener_counts(&self) -> [usize; 4] {
        [
            self.write_intent.borrow().len(),
            self.edit_intent.borrow().len(),
            self.delete_intent.borrow().len(),
            self.observed.borrow().len(),
        ]
    }
}

impl Default for FsHookChain {
    fn default() -> Self {
        FsHookChain::new()
    }
}

impl fmt::Debug for FsHookChain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let counts = self.listener_counts();
        f.debug_struct("FsHookChain")
            .field("write_intent", &counts[0])
            .field("edit_intent", &counts[1])
            .field("delete_intent", &counts[2])
            .field("observed", &counts[3])
            .finish()
    }
}
