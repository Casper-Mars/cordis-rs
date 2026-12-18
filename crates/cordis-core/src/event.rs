//! EventBus 与 Hook（API-5；K8、K9）。
//!
//! 形态（D-M1-06、D-M1-07，设计 §7.2）：
//! - 事件用**类型化描述符**寻址：`Event<T>`（名字是 `&'static str`，参数类型进签名比对）。
//! - 同一个 hook 列表服务全部派发方式；hook 注册时分三种形态：`plain`（给 `emit` / `parallel`）、
//!   `query`（有返回值，给 `serial` / `bail`）、`waterfall`（收 `next`）。
//! - 派发带一个**显式** `EventScope`（`Unfiltered` 或 `Filtered { ctx }`）：只用于过滤与归属，
//!   不作为监听者参数（没有 JS 的 thisArg）。**公开的 `EventScope` 只有这两种形态**（D-M1-07）；
//!   内核自己按「归属 fiber uid 集合」过滤时用 crate 内部的 `DispatchScope`（K2 的
//!   `internal/service` 要按隔离标签挑监听者），那不是公开面。
//! - 监听**归 fiber**：注册即一个 effect，fiber 卸载自动摘（§10.2 的监听泄漏判据）。
//!
//! 派发语义（§8.4 的四步）：取快照 → 按 `EventScope` 过滤（`global` 绕过）→ 按签名筛 hook
//! （不匹配的跳过并记一次 `lifecycle.event_signature_mismatch` 告警）→ 逐个调用：`removed` 的跳过
//! （waterfall 里改调 next）、`once` 先摘自己再跑、同步错误聚合成 `EmitError`。
//!
//! **M1 的 hook 回调是同步的**（三种形态都立即返回结果）：`parallel` / `serial` /
//! `waterfall_async` 保留异步入口（与 §7.2 的表与契约 API-5 对齐），将来 hook 支持异步时
//! 签名不变。

use std::any::{Any, TypeId};
use std::cell::{Cell, RefCell};
use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;

use futures_util::future::join_all;

use crate::context::Context;
use crate::effect::Disposer;
use crate::error::{CordisError, ErrorCode};
use crate::kernel::{panic_message, KernelState};
use crate::logger::LogLevel;
use crate::LocalBoxFuture;

type ErasedPlain = Rc<dyn Fn(&dyn Any) -> Result<(), CordisError>>;
type ErasedQuery = Rc<dyn Fn(&dyn Any) -> Result<Option<Box<dyn Any>>, CordisError>>;
type ErasedWaterfall = Rc<dyn Fn(&dyn Any, &dyn Any) -> Result<Box<dyn Any>, CordisError>>;
type ChainFn<R> = Rc<dyn Fn() -> Result<R, CordisError>>;

/// 事件描述符（D-M1-06）：名字 + 参数类型。
///
/// 轻量 `Copy` 句柄：需要哪个事件就现造一个（内置事件由 `cordis_core::internal` 给出）。
/// 同名字注册成不同参数类型 → 注册期报 `lifecycle.event_signature_conflict`（§7.2）。
pub struct Event<T> {
    name: &'static str,
    arg: TypeId,
    payload: PhantomData<fn(&T)>,
}

impl<T: 'static> Event<T> {
    /// 按名字与参数类型造一个事件描述符。
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            arg: TypeId::of::<T>(),
            payload: PhantomData,
        }
    }

    /// 事件名（K9：事件名是插件 ABI 的一部分，改名等于改契约）。
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// 参数类型身份（注册期冲突检查与派发期筛选用）。
    pub(crate) fn arg_type(&self) -> TypeId {
        self.arg
    }
}

impl<T> Clone for Event<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Event<T> {}

impl<T> fmt::Debug for Event<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Event").field("name", &self.name).finish()
    }
}

/// hook 的三种形态（D-M1-06）。同一个 hook 列表服务全部派发方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookForm {
    /// 无返回：给 `emit` / `parallel`。
    Plain,
    /// 有返回（`Option<R>`）：给 `serial` / `bail`，`Some` 即 bail 值。
    Query,
    /// 收 `next`：给 `waterfall`（不调 `next` 即否决）。
    Waterfall,
}

impl HookForm {
    /// 形态名（`plain` / `query` / `waterfall`，进日志与 `internal::ListenerEvent`）。
    pub fn as_str(self) -> &'static str {
        match self {
            HookForm::Plain => "plain",
            HookForm::Query => "query",
            HookForm::Waterfall => "waterfall",
        }
    }
}

/// 注册选项（§6.6 的 `prepend` / `global`）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HookOptions {
    prepend: bool,
    global: bool,
}

impl HookOptions {
    /// 默认选项：追加到同名 hook 的末尾、参与作用域过滤。
    pub fn new() -> Self {
        Self::default()
    }

    /// 插到同名 hook 的最前（§6.6 的 `prepend`）。
    #[must_use]
    pub fn prepend(mut self) -> Self {
        self.prepend = true;
        self
    }

    /// 绕过 `EventScope` 过滤（§6.6 的 `global`）。
    #[must_use]
    pub fn global(mut self) -> Self {
        self.global = true;
        self
    }

    /// 是否 prepend。
    pub fn is_prepend(&self) -> bool {
        self.prepend
    }

    /// 是否 global。
    pub fn is_global(&self) -> bool {
        self.global
    }
}

/// `waterfall` 的 `next`：继续往下走。
///
/// **只能调一次**：第二次调用返回 `internal` 错误（K8）。`Clone` 共享同一个「调过了」标记，
/// 复制一份再调也一样报错。
///
/// **不得逃出这次派发**：`Next<R>` 是 `'static`（链是 `Rc`），把 `next` 存起来在派发结束后
/// 再调会重跑下游链——终端有 take-once 兜底、已移除的 hook 有 `begin` 挡着，所以不是「二次
/// 终端」，但「重跑」本身没有语义保证。要跨派发保留就得给 `Next` 加生命周期参数，那一层等
/// 真有消费者时再说（M1 没有）。
pub struct Next<R> {
    inner: ChainFn<R>,
    used: Rc<Cell<bool>>,
}

impl<R> Next<R> {
    /// 继续派发（把控制权交给链上的下一个 hook；末端是调用方给的终端）。
    ///
    /// # Errors
    ///
    /// - `internal`：`next` 被调用了第二次。
    /// - 其余错误原样上抛链上后续 hook / 终端的错误。
    pub fn call(&self) -> Result<R, CordisError> {
        if self.used.replace(true) {
            return Err(second_call());
        }
        (self.inner)()
    }
}

impl<R> Clone for Next<R> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            used: self.used.clone(),
        }
    }
}

impl<R> fmt::Debug for Next<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Next")
            .field("called", &self.used.get())
            .finish()
    }
}

/// 一份监听（API-5）：由 `Hook::plain` / `Hook::query` / `Hook::waterfall` 造出。
pub struct Hook<T> {
    form: HookForm,
    ret: TypeId,
    call: Invoke,
    payload: PhantomData<fn(&T)>,
}

enum Invoke {
    Plain(ErasedPlain),
    Query(ErasedQuery),
    Waterfall(ErasedWaterfall),
}

impl<T> fmt::Debug for Hook<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Hook").field("form", &self.form).finish()
    }
}

impl<T: 'static> Hook<T> {
    /// plain 形态：无返回值，给 `emit` / `parallel`。
    pub fn plain<F>(callback: F) -> Self
    where
        F: Fn(&T) -> Result<(), CordisError> + 'static,
    {
        let call: ErasedPlain =
            Rc::new(move |payload: &dyn Any| match payload.downcast_ref::<T>() {
                Some(payload) => callback(payload),
                None => Err(payload_mismatch()),
            });
        Self {
            form: HookForm::Plain,
            ret: TypeId::of::<()>(),
            call: Invoke::Plain(call),
            payload: PhantomData,
        }
    }

    /// query 形态：返回 `Option<R>`，`Some` 即 bail 值，给 `serial` / `bail`。
    ///
    /// dsh 的 `isBailed()`（非 null / false / undefined 即停）在这里就是 `Some`：判据归 hook 自己。
    pub fn query<R: 'static, F>(callback: F) -> Self
    where
        F: Fn(&T) -> Result<Option<R>, CordisError> + 'static,
    {
        let call: ErasedQuery =
            Rc::new(move |payload: &dyn Any| match payload.downcast_ref::<T>() {
                Some(payload) => {
                    Ok(callback(payload)?.map(|value| Box::new(value) as Box<dyn Any>))
                }
                None => Err(payload_mismatch()),
            });
        Self {
            form: HookForm::Query,
            ret: TypeId::of::<R>(),
            call: Invoke::Query(call),
            payload: PhantomData,
        }
    }

    /// waterfall 形态：包住 `next` 串成链，给 `waterfall` / `waterfall_async`。
    ///
    /// 不调 `next` 就是否决（K8）；调两次，第二次报 `internal`。
    pub fn waterfall<R: 'static, F>(callback: F) -> Self
    where
        F: Fn(&T, Next<R>) -> Result<R, CordisError> + 'static,
    {
        let call: ErasedWaterfall = Rc::new(move |payload: &dyn Any, next: &dyn Any| {
            let Some(payload) = payload.downcast_ref::<T>() else {
                return Err(payload_mismatch());
            };
            let Some(next) = next.downcast_ref::<Next<R>>().cloned() else {
                return Err(payload_mismatch());
            };
            Ok(Box::new(callback(payload, next)?) as Box<dyn Any>)
        });
        Self {
            form: HookForm::Waterfall,
            ret: TypeId::of::<R>(),
            call: Invoke::Waterfall(call),
            payload: PhantomData,
        }
    }

    fn into_parts(self) -> (HookForm, TypeId, Invoke) {
        (self.form, self.ret, self.call)
    }
}

/// 派发作用域（D-M1-07）：只用于过滤与归属，**不作为监听者参数**（没有 JS 的 `thisArg`）。
#[derive(Clone, Debug)]
pub enum EventScope {
    /// 不过滤：名字与签名匹配的 hook 全部参与。
    Unfiltered,
    /// 只让「归属与这个上下文同一个 fiber」的 hook 参与；`global` 的 hook 绕过过滤。
    Filtered {
        /// 过滤用的上下文：取它所属的 fiber 作为「谁可以听」。
        ctx: Context,
    },
}

/// 内核派发用的作用域（crate 内部形状）：公开的 `EventScope` 之外，多一种「按归属 fiber uid
/// 的集合过滤」。
///
/// 用在按隔离标签挑监听者的内部事件上（K2 的 `internal/service`）：hook 只记归属 fiber 的 uid
/// （§6.6），所以集合由服务注册表在 notify 时算好传进来。**不公开**——公开的 `EventScope` 保持
/// `Unfiltered` / `Filtered { ctx }` 两形态，不把内核的 fiber uid 暴露出去（D-M1-07）。
pub(crate) enum DispatchScope {
    /// 不过滤。
    Unfiltered,
    /// 只让「归属与这个上下文同一个 fiber」的 hook 参与。
    Filtered {
        /// 过滤用的上下文。
        ctx: Context,
    },
    /// 只让「归属 fiber 在这个集合里」的 hook 参与（`global` 绕过）。
    OwnedBy {
        /// 可以收到这次派发的归属 fiber uid（`uid` 为 `None` 的 hook 不在其中）。
        fiber_uids: Vec<u64>,
    },
}

impl From<EventScope> for DispatchScope {
    fn from(scope: EventScope) -> Self {
        match scope {
            EventScope::Unfiltered => DispatchScope::Unfiltered,
            EventScope::Filtered { ctx } => DispatchScope::Filtered { ctx },
        }
    }
}

/// 一次派发里所有失败的聚合（K8：`emit` / `parallel` 把同步错误聚成一个错误上抛）。
#[derive(Clone, Debug)]
pub struct EmitError {
    event: &'static str,
    errors: Vec<CordisError>,
}

impl EmitError {
    /// 出事的事件名。
    pub fn event(&self) -> &'static str {
        self.event
    }

    /// 聚起来的错误（按监听者的调用顺序）。
    pub fn errors(&self) -> &[CordisError] {
        &self.errors
    }

    /// 聚了几条。
    pub fn len(&self) -> usize {
        self.errors.len()
    }

    /// 一条都没聚到（构造上不会出现：空的时候返回 `Ok`）。
    pub fn is_empty(&self) -> bool {
        self.errors.is_empty()
    }
}

impl fmt::Display for EmitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "event {name}: {count} listener(s) failed",
            name = self.event,
            count = self.errors.len()
        )?;
        for error in &self.errors {
            write!(f, "; {error}")?;
        }
        Ok(())
    }
}

impl std::error::Error for EmitError {}

impl From<EmitError> for CordisError {
    /// 聚合成一条 `internal` 错误。
    ///
    /// 每条 listener 错误进 `details`，格式是 `<code>: <message>`（机读码在最前，外部按
    /// `starts_with("plugin.invalid: ")` 这类前缀就能判别，不必去猜文案；listener 自己的
    /// 补充细节跟在括号里）。
    fn from(value: EmitError) -> Self {
        let mut error = CordisError::new(
            ErrorCode::Internal,
            format!(
                "event {name}: {count} listener(s) failed",
                name = value.event,
                count = value.errors.len()
            ),
        );
        for detail in &value.errors {
            error = error.with_detail(detail_text(detail));
        }
        error
    }
}

/// 一条 listener 错误的可读 + 可机读文本：`<code>: <message>`（外加它自己的补充细节）。
fn detail_text(error: &CordisError) -> String {
    let mut text = format!(
        "{code}: {message}",
        code = error.code,
        message = error.message
    );
    for extra in &error.details {
        text.push_str(&format!(" ({extra})"));
    }
    text
}

/// 总线里的一条 hook（注册期记下签名与归属）。
pub(crate) struct HookEntry {
    name: &'static str,
    arg: TypeId,
    ret: TypeId,
    form: HookForm,
    call: Invoke,
    /// 归属 fiber（`None` = 登记时归属的 fiber 已经 dispose，过滤时就谁都匹配不上）。
    owner_uid: Option<u64>,
    prepend: bool,
    global: bool,
    once: bool,
    /// 已摘掉（派发快照里跳过；waterfall 里改调 next，K8/U4）。
    removed: Cell<bool>,
}

impl HookEntry {
    fn call_plain(&self, payload: &dyn Any) -> Result<(), CordisError> {
        match &self.call {
            Invoke::Plain(call) => call(payload),
            _ => Err(form_mismatch(self.name)),
        }
    }

    fn call_query(&self, payload: &dyn Any) -> Result<Option<Box<dyn Any>>, CordisError> {
        match &self.call {
            Invoke::Query(call) => call(payload),
            _ => Err(form_mismatch(self.name)),
        }
    }

    fn call_waterfall(
        &self,
        payload: &dyn Any,
        next: &dyn Any,
    ) -> Result<Box<dyn Any>, CordisError> {
        match &self.call {
            Invoke::Waterfall(call) => call(payload, next),
            _ => Err(form_mismatch(self.name)),
        }
    }
}

/// 事件总线（每个内核一份，挂在 `KernelState` 上）。
///
/// 顺序即调用顺序：默认追加在末尾，`prepend` 插到同名 hook 的最前。
pub(crate) struct EventBus {
    hooks: RefCell<Vec<Rc<HookEntry>>>,
    /// 事件名 → 参数类型的**永久**记账（§7.2 的签名冲突判定）。
    ///
    /// 不跟着 hook 的来去走：同名 hook 被全部摘掉之后再注册成另一种参数类型，仍然要报
    /// `lifecycle.event_signature_conflict`——事件名是插件 ABI 的一部分（K9），一个内核里
    /// 不应该先后有两种含义的同名事件。
    ///
    /// **容量**：只增不删、没有上限也没有回收（一条记录 32 字节左右），表长最多等于这个内核
    /// 里注册过的**不同事件名**数——M1 的事件名都是 `&'static str` 常量（十个 internal + 插件
    /// 自己定义的那几个），不会无界增长，所以不做容量上限与淘汰。
    signatures: RefCell<Vec<(&'static str, TypeId)>>,
}

impl EventBus {
    pub(crate) fn new() -> Self {
        Self {
            hooks: RefCell::new(Vec::new()),
            signatures: RefCell::new(Vec::new()),
        }
    }

    /// 注册一条 hook；同名不同参数类型 → `lifecycle.event_signature_conflict`（§7.2）。
    pub(crate) fn register(&self, entry: Rc<HookEntry>) -> Result<(), CordisError> {
        {
            let mut signatures = self.signatures.borrow_mut();
            match signatures.iter().find(|(name, _)| *name == entry.name) {
                Some((_, arg)) if *arg != entry.arg => {
                    return Err(CordisError::new(
                        ErrorCode::LifecycleEventSignatureConflict,
                        format!(
                            "event {name}: already registered with a different payload type",
                            name = entry.name
                        ),
                    ));
                }
                Some(_) => {}
                None => signatures.push((entry.name, entry.arg)),
            }
        }
        let mut hooks = self.hooks.borrow_mut();
        let position = if entry.prepend {
            hooks
                .iter()
                .position(|item| item.name == entry.name)
                .unwrap_or(hooks.len())
        } else {
            hooks.len()
        };
        hooks.insert(position, entry);
        Ok(())
    }

    /// 摘掉一条 hook（幂等）：置 `removed` 标记 + 从列表移除。
    pub(crate) fn remove(&self, entry: &Rc<HookEntry>) {
        entry.removed.set(true);
        self.hooks
            .borrow_mut()
            .retain(|item| !Rc::ptr_eq(item, entry));
    }

    /// 某个名字的 hook 快照（派发开始前取；之后按 `removed` 跳过）。
    fn snapshot(&self, name: &str) -> Vec<Rc<HookEntry>> {
        self.hooks
            .borrow()
            .iter()
            .filter(|item| item.name == name)
            .cloned()
            .collect()
    }

    pub(crate) fn hook_count(&self) -> usize {
        self.hooks.borrow().len()
    }

    pub(crate) fn hook_count_of(&self, fiber_uid: u64) -> usize {
        self.hooks
            .borrow()
            .iter()
            .filter(|item| item.owner_uid == Some(fiber_uid))
            .count()
    }
}

// ---------- 派发 ----------

/// 取快照 → 按作用域过滤（`global` 绕过）→ 按签名筛 hook（不匹配跳过 + 告警）。
fn select<T: 'static>(
    kernel: &Rc<KernelState>,
    event: &Event<T>,
    scope: &DispatchScope,
    form: HookForm,
    ret: TypeId,
) -> Vec<Rc<HookEntry>> {
    // 作用域过滤：`Filtered` 按归属 fiber 比（取一次目标 uid，`None` = 目标 fiber 已 dispose，
    // 这时除 `global` 之外谁都匹配不上）；`OwnedBy` 按给定的 uid 集合比。
    enum ScopeFilter {
        None,
        Owner(Option<u64>),
        Owners(Vec<u64>),
    }
    let filter = match scope {
        DispatchScope::Unfiltered => ScopeFilter::None,
        DispatchScope::Filtered { ctx } => ScopeFilter::Owner(ctx.fiber().uid()),
        DispatchScope::OwnedBy { fiber_uids } => ScopeFilter::Owners(fiber_uids.clone()),
    };
    let mut selected = Vec::new();
    for entry in kernel.events.snapshot(event.name()) {
        match &filter {
            ScopeFilter::None => {}
            ScopeFilter::Owner(owner) => {
                if !entry.global && (owner.is_none() || entry.owner_uid != *owner) {
                    continue;
                }
            }
            ScopeFilter::Owners(owners) => {
                let allowed = entry.owner_uid.is_some_and(|uid| owners.contains(&uid));
                if !entry.global && !allowed {
                    continue;
                }
            }
        }
        if entry.arg != event.arg_type() || entry.form != form || entry.ret != ret {
            kernel.logger("cordis.events").log_error_code(
                LogLevel::Warn,
                ErrorCode::LifecycleEventSignatureMismatch,
                format!(
                    "event {name}: a {kind} hook with a different payload or return type was skipped",
                    name = event.name(),
                    kind = entry.form.as_str(),
                ),
            );
            continue;
        }
        selected.push(entry);
    }
    selected
}

/// 调用前收口：派发快照里已移除的跳过；`once` 先摘自己再跑（K8：并发派发里也只跑一次）。
fn begin(kernel: &Rc<KernelState>, entry: &Rc<HookEntry>) -> bool {
    if entry.removed.get() {
        return false;
    }
    if entry.once {
        kernel.events.remove(entry);
    }
    true
}

/// 把一次 hook 调用的 panic 收口成 `plugin.panicked`（不穿透派发）。
fn guard<T>(
    name: &'static str,
    call: impl FnOnce() -> Result<T, CordisError>,
) -> Result<T, CordisError> {
    match catch_unwind(AssertUnwindSafe(call)) {
        Ok(result) => result,
        Err(payload) => Err(CordisError::new(
            ErrorCode::PluginPanicked,
            format!(
                "a listener of event {name} panicked: {message}",
                message = panic_message(&*payload)
            ),
        )),
    }
}

fn finish(name: &'static str, errors: Vec<CordisError>) -> Result<(), EmitError> {
    if errors.is_empty() {
        Ok(())
    } else {
        Err(EmitError {
            event: name,
            errors,
        })
    }
}

/// 非 `internal/*` 事件的派发通知（K9：`internal/*` 不触发 `internal/dispatch`）。
fn note_dispatch(kernel: &Rc<KernelState>, name: &'static str) {
    if name.starts_with("internal/") {
        return;
    }
    let event = crate::internal::dispatch();
    let payload = crate::internal::DispatchEvent::new(name);
    if let Err(error) = dispatch_emit(kernel, &event, payload, &DispatchScope::Unfiltered) {
        // 观察者失败只记日志：它不该阻断被观察的那次派发。
        kernel.logger("cordis.events").log_error_code(
            LogLevel::Warn,
            ErrorCode::Internal,
            format!(
                "internal/dispatch observers failed: {error}",
                error = CordisError::from(error)
            ),
        );
    }
}

/// `emit` 的内核侧实现：同步跑完所有 plain 监听，聚合错误。
pub(crate) fn dispatch_emit<T: 'static>(
    kernel: &Rc<KernelState>,
    event: &Event<T>,
    payload: T,
    scope: &DispatchScope,
) -> Result<(), EmitError> {
    note_dispatch(kernel, event.name());
    let mut errors = Vec::new();
    for entry in select::<T>(kernel, event, scope, HookForm::Plain, TypeId::of::<()>()) {
        if !begin(kernel, &entry) {
            continue;
        }
        if let Err(error) = guard(event.name(), || entry.call_plain(&payload)) {
            errors.push(error);
        }
    }
    finish(event.name(), errors)
}

/// `parallel` 的内核侧实现：并发 await 所有 plain 监听，错误同样聚合。
pub(crate) async fn dispatch_parallel<T: 'static>(
    kernel: &Rc<KernelState>,
    event: &Event<T>,
    payload: T,
    scope: &DispatchScope,
) -> Result<(), EmitError> {
    note_dispatch(kernel, event.name());
    let payload = Rc::new(payload);
    let mut tasks: Vec<LocalBoxFuture<'static, Result<(), CordisError>>> = Vec::new();
    for entry in select::<T>(kernel, event, scope, HookForm::Plain, TypeId::of::<()>()) {
        if !begin(kernel, &entry) {
            continue;
        }
        let payload = payload.clone();
        let name = event.name();
        tasks.push(Box::pin(async move {
            guard(name, move || entry.call_plain(&*payload))
        }));
    }
    let errors = join_all(tasks)
        .await
        .into_iter()
        .filter_map(Result::err)
        .collect();
    finish(event.name(), errors)
}

/// `bail` 的内核侧实现：顺序跑 query 监听，首个 `Some` 值即停。
pub(crate) fn dispatch_bail<T: 'static, R: 'static>(
    kernel: &Rc<KernelState>,
    event: &Event<T>,
    payload: T,
    scope: &DispatchScope,
) -> Result<Option<R>, EmitError> {
    note_dispatch(kernel, event.name());
    for entry in select::<T>(kernel, event, scope, HookForm::Query, TypeId::of::<R>()) {
        if !begin(kernel, &entry) {
            continue;
        }
        match guard(event.name(), || entry.call_query(&payload)) {
            Ok(None) => continue,
            Ok(Some(value)) => return bailed(event.name(), value),
            Err(error) => {
                return Err(EmitError {
                    event: event.name(),
                    errors: vec![error],
                })
            }
        }
    }
    Ok(None)
}

/// `serial` 的内核侧实现。M1 的 query hook 是同步的：与 `bail` 同一条实现，只差入口形态。
pub(crate) async fn dispatch_serial<T: 'static, R: 'static>(
    kernel: &Rc<KernelState>,
    event: &Event<T>,
    payload: T,
    scope: &DispatchScope,
) -> Result<Option<R>, EmitError> {
    dispatch_bail::<T, R>(kernel, event, payload, scope)
}

fn bailed<R: 'static>(name: &'static str, value: Box<dyn Any>) -> Result<Option<R>, EmitError> {
    match value.downcast::<R>() {
        Ok(value) => Ok(Some(*value)),
        Err(_) => Err(EmitError {
            event: name,
            errors: vec![CordisError::new(
                ErrorCode::Internal,
                format!("event {name}: a query hook returned a value of the wrong type"),
            )],
        }),
    }
}

/// `waterfall` 的内核侧实现：监听包住 `next` 串成链，末端是调用方给的终端。
pub(crate) fn dispatch_waterfall<T: 'static, R: 'static>(
    kernel: &Rc<KernelState>,
    event: &Event<T>,
    payload: T,
    scope: &DispatchScope,
    terminal: impl FnOnce() -> R + 'static,
) -> Result<R, CordisError> {
    note_dispatch(kernel, event.name());
    let entries = select::<T>(kernel, event, scope, HookForm::Waterfall, TypeId::of::<R>());
    let payload = Rc::new(payload);
    let name = event.name();
    // 终端 next：只能调一次（与 hook 的 next 同一条口径）。
    let slot = RefCell::new(Some(terminal));
    let mut chain: ChainFn<R> = Rc::new(move || match slot.borrow_mut().take() {
        Some(terminal) => Ok(terminal()),
        None => Err(second_call()),
    });
    // 由内向外串链：注册顺序在前的是外层（它的 `next` 返回后面全部 hook + 终端的结果）。
    for entry in entries.into_iter().rev() {
        let inner = chain.clone();
        let payload = payload.clone();
        let kernel = kernel.clone();
        chain = Rc::new(move || {
            if !begin(&kernel, &entry) {
                // 已移除的 hook：让过（waterfall 里改调 next，K8/U4）。
                return inner();
            }
            let next = Next {
                inner: inner.clone(),
                used: Rc::new(Cell::new(false)),
            };
            match guard(name, || entry.call_waterfall(&*payload, &next)) {
                Ok(value) => match value.downcast::<R>() {
                    Ok(value) => Ok(*value),
                    Err(_) => Err(CordisError::new(
                        ErrorCode::Internal,
                        format!(
                            "event {name}: a waterfall hook returned a value of the wrong type"
                        ),
                    )),
                },
                Err(error) => Err(error),
            }
        });
    }
    chain()
}

/// `waterfall_async` 的内核侧实现。M1 的 hook 与终端都是同步的：与 `waterfall` 同一条实现。
pub(crate) async fn dispatch_waterfall_async<T: 'static, R: 'static>(
    kernel: &Rc<KernelState>,
    event: &Event<T>,
    payload: T,
    scope: &DispatchScope,
    terminal: impl FnOnce() -> R + 'static,
) -> Result<R, CordisError> {
    dispatch_waterfall(kernel, event, payload, scope, terminal)
}

fn second_call() -> CordisError {
    CordisError::new(
        ErrorCode::Internal,
        "waterfall next was called more than once",
    )
}

fn payload_mismatch() -> CordisError {
    CordisError::new(
        ErrorCode::Internal,
        "event payload type mismatch (the signature check should have skipped this hook)",
    )
}

fn form_mismatch(name: &'static str) -> CordisError {
    CordisError::new(
        ErrorCode::Internal,
        format!("event {name}: hook was invoked in a form it was not registered as"),
    )
}

// ---------- API-5：Context 上的注册与派发 ----------

impl Context {
    /// 注册监听（API-5；K8）：**监听归 fiber**——注册即一个 effect，fiber 卸载自动摘。
    ///
    /// **监听闭包不要强持自己的 `Context` / `Fiber` 句柄**：内核 → 事件总线 → hook → 闭包 → 内核
    /// 就成环，句柄丢光也不释放（与 `Context::effect` 的清理闭包同一条口径）。要在监听里回指
    /// 自己的 fiber 就存 `Weak` 或短命的临时句柄。
    ///
    /// # Errors
    ///
    /// - `lifecycle.inactive_effect`：注册门关闭（fiber 正在卸载或已 dispose）。
    /// - `lifecycle.event_signature_conflict`：同名字已经注册成不同的参数类型（§7.2）。
    pub fn on<T: 'static>(&self, event: Event<T>, hook: Hook<T>) -> Result<Disposer, CordisError> {
        self.register_hook(event, hook, HookOptions::new(), false)
    }

    /// 注册一次性监听：跑过一次就摘掉自己（并发派发里也只跑一次，K8）。
    ///
    /// # Errors
    ///
    /// 同 `Context::on`。
    pub fn once<T: 'static>(
        &self,
        event: Event<T>,
        hook: Hook<T>,
    ) -> Result<Disposer, CordisError> {
        self.register_hook(event, hook, HookOptions::new(), true)
    }

    /// 带选项注册（`prepend` / `global`，§6.6）。
    ///
    /// # Errors
    ///
    /// 同 `Context::on`。
    pub fn on_with<T: 'static>(
        &self,
        event: Event<T>,
        hook: Hook<T>,
        options: HookOptions,
    ) -> Result<Disposer, CordisError> {
        self.register_hook(event, hook, options, false)
    }

    fn register_hook<T: 'static>(
        &self,
        event: Event<T>,
        hook: Hook<T>,
        options: HookOptions,
        once: bool,
    ) -> Result<Disposer, CordisError> {
        let kernel = self.node.kernel.clone();
        let owner_uid = self.node.fiber.uid();
        let name = event.name();
        let arg = event.arg_type();
        let (form, ret, call) = hook.into_parts();
        let label = format!("event:{name}");
        self.effect(&label, move |_scope| {
            let entry = Rc::new(HookEntry {
                name,
                arg,
                ret,
                form,
                call,
                owner_uid,
                prepend: options.is_prepend(),
                global: options.is_global(),
                once,
                removed: Cell::new(false),
            });
            kernel.events.register(entry.clone())?;
            let bus = kernel.clone();
            let registered = entry.clone();
            Ok(Disposer::from_fn(move || bus.events.remove(&registered)))
        })
    }

    /// 同步派发（K8）：跑完所有 plain 监听，把同步错误聚成一个 `EmitError`。
    ///
    /// # Errors
    ///
    /// 监听返回的错误（聚合后按调用顺序给出）；单个监听失败不阻断其它监听。
    pub fn emit<T: 'static>(
        &self,
        event: &Event<T>,
        payload: T,
        scope: EventScope,
    ) -> Result<(), EmitError> {
        dispatch_emit(
            &self.node.kernel,
            event,
            payload,
            &DispatchScope::from(scope),
        )
    }

    /// 并发派发（K8）：await 所有 plain 监听，错误同样聚合。
    ///
    /// M1 的 plain hook 是同步的：这里 await 的是一段立即就绪的工作（形态与 §7.2 的表对齐）。
    pub fn parallel<T: 'static>(
        &self,
        event: &Event<T>,
        payload: T,
        scope: EventScope,
    ) -> impl Future<Output = Result<(), EmitError>> + 'static {
        let kernel = self.node.kernel.clone();
        let event = *event;
        async move {
            let scope = DispatchScope::from(scope);
            dispatch_parallel(&kernel, &event, payload, &scope).await
        }
    }

    /// 顺序派发（K8）：逐个等到某个 query 监听给出 bail 值（`Some`）即停。
    ///
    /// M1 的 query hook 是同步的：与 `Context::bail` 同一条实现，只差入口形态。
    pub fn serial<T: 'static, R: 'static>(
        &self,
        event: &Event<T>,
        payload: T,
        scope: EventScope,
    ) -> impl Future<Output = Result<Option<R>, EmitError>> + 'static {
        let kernel = self.node.kernel.clone();
        let event = *event;
        async move {
            let scope = DispatchScope::from(scope);
            dispatch_serial::<T, R>(&kernel, &event, payload, &scope).await
        }
    }

    /// `Context::serial` 的同步版（K8）。
    ///
    /// # Errors
    ///
    /// 首个失败的 query 监听（聚合后）——失败即中止这条链。
    pub fn bail<T: 'static, R: 'static>(
        &self,
        event: &Event<T>,
        payload: T,
        scope: EventScope,
    ) -> Result<Option<R>, EmitError> {
        dispatch_bail::<T, R>(
            &self.node.kernel,
            event,
            payload,
            &DispatchScope::from(scope),
        )
    }

    /// 串成链派发（K8）：监听包住 `next`，不调 `next` 即否决；末端是 `terminal`。
    ///
    /// # Errors
    ///
    /// 链上任一 hook / 终端的错误（waterfall **不聚合**：出错即中止这条链）；
    /// `next` 二次调用返回 `internal`。
    pub fn waterfall<T: 'static, R: 'static>(
        &self,
        event: &Event<T>,
        payload: T,
        scope: EventScope,
        terminal: impl FnOnce() -> R + 'static,
    ) -> Result<R, CordisError> {
        dispatch_waterfall(
            &self.node.kernel,
            event,
            payload,
            &DispatchScope::from(scope),
            terminal,
        )
    }

    /// `Context::waterfall` 的异步入口（§7.2）。M1 的 hook 与终端都是同步的。
    ///
    /// # Errors
    ///
    /// 同 `Context::waterfall`。
    pub fn waterfall_async<T: 'static, R: 'static>(
        &self,
        event: &Event<T>,
        payload: T,
        scope: EventScope,
        terminal: impl FnOnce() -> R + 'static,
    ) -> impl Future<Output = Result<R, CordisError>> + 'static {
        let kernel = self.node.kernel.clone();
        let event = *event;
        async move {
            let scope = DispatchScope::from(scope);
            dispatch_waterfall_async(&kernel, &event, payload, &scope, terminal).await
        }
    }

    /// 事件总线里当前的 hook 总数（诊断；§10.2 的监听泄漏判据）。
    pub fn event_hook_count(&self) -> usize {
        self.node.kernel.events.hook_count()
    }

    /// 某个 fiber 名下的 hook 数（fiber dispose 之后应为 0，S-EVT 的监听泄漏判据）。
    pub fn event_hook_count_of(&self, fiber_uid: u64) -> usize {
        self.node.kernel.events.hook_count_of(fiber_uid)
    }
}
