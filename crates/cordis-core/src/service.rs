//! 服务注册表（API-2；K2、K3）：`ServiceKey<T>`、provide / get / service、隔离作用域表、退役与
//! 依赖收敛。
//!
//! ## 表在哪儿、按什么键
//!
//! 表挂在根（`KernelState.services`），两张索引（§6.3）：
//! - `by_label`：隔离标签 → 实现（**键是标签不是名字**，同 label 即同作用域）；
//! - `root_labels`：名字 → 默认标签（根作用域表；provide 时缺失就分配一个）。
//!
//! 查询解析顺序（`Context::label_for`）：上下文覆盖链里最近的一层赢，查不到回落根作用域表。
//! **回落只落在「标签表」上，不落在「已注入的视图」上**：隔离边界换了一个新标签，那个标签上没有
//! 提供方，读它就是「没有实现」（K2 的「does not inherit the injected view across an isolation
//! boundary」）。
//!
//! ## 与设计 §6.3 的两处实现层差异
//!
//! 1. `Impl.ctx`（提供方上下文）在这里是 `provider: Weak<FiberCell>` + `isolate: Label`：用到它的
//!    只有「提供方 fiber 的状态 / 身份 / 作用域标签」三件事，存强 `Context` 会凑成
//!    `fiber.provisions → Impl → ctx → 提供方 fiber` 的强环（同 D-M1-31 的口径：清理闭包不许
//!    强持自己的句柄）。
//! 2. `Impl.release`（最后一个 dependent 走时唤醒退役等待）不需要单独的信号：等待方直接 join
//!    依赖方的 `settled()`，依赖方卸载收敛就把它唤醒（见 `wait_dependents`）。
//!
//! `props`（名字 → 属性种类）随 accessor 一起留待后续里程碑：M1 只有 service，没有访问器可声明。
//!
//! ## 一个 provide 的完整生命周期（§8.2）
//!
//! 1. provide 是一次 effect：检查冲突 → 取/分配标签 → 写 store → 提供方 Active 就 notify；
//! 2. notify（`KernelState::notify_service`）：按注入声明与作用域挑出要收敛的 fiber，逐个重算
//!    epoch，再按作用域发 `internal/service`；
//! 3. disposer：摘 store → notify → 等 dependents 归零（依赖方 teardown 期间仍能读服务：它
//!    `committed` 的那份还在自己手里）→ 从提供方的 `provisions` 移除。

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt;
use std::marker::PhantomData;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::{Rc, Weak};

use futures_util::future::join_all;

use crate::context::{Context, InterceptValue, Label, ServiceName};
use crate::effect::Disposer;
use crate::error::{CordisError, ErrorCode};
use crate::fiber::{FiberCell, FiberState};
use crate::kernel::{panic_message, KernelState};
use crate::logger::LogLevel;

/// 服务句柄（API-2）：把「服务名」与「值的类型」绑在一起。
///
/// 名字是 `&'static str`（常量，不必分配）；值本身是类型擦除存放的，`Context::get` 按 `T` 取回。
/// 与字符串动态查询（`Context::service`）并存：同一个实现，一个带类型、一个不带（K2）。
///
/// ```
/// use cordis_core::{Context, ServiceKey};
/// use std::rc::Rc;
///
/// let root = Context::root();
/// let clock: ServiceKey<u32> = ServiceKey::new("clock");
/// let disposer = root.provide(clock, Rc::new(7u32)).expect("provide");
/// assert_eq!(root.get(&clock).map(|value| *value), Some(7));
/// assert!(root.service("clock").is_some(), "动态查询也读得到同一个实现");
/// drop(disposer);
/// ```
pub struct ServiceKey<T> {
    name: &'static str,
    marker: PhantomData<fn() -> T>,
}

impl<T: 'static> ServiceKey<T> {
    /// 按服务名造一个键（API-2）。
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            marker: PhantomData,
        }
    }
}

impl<T> ServiceKey<T> {
    /// 服务名。
    pub fn name(&self) -> &'static str {
        self.name
    }
}

impl<T> Clone for ServiceKey<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for ServiceKey<T> {}

impl<T> fmt::Debug for ServiceKey<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServiceKey")
            .field("name", &self.name)
            .finish()
    }
}

/// 可用性谓词的上下文（K3 / M2 的 loader 拦截）：**谁**在依赖这个服务（依赖方上下文）以及它
/// 在 `Inject` 里为这个服务声明的 intercept 配置。
///
/// 对齐 dsh 的 `[Service.check]`：谓词以「依赖方」为 this 调，所以服务能按依赖方声明的配置
/// 决定「现在算不算就绪」（loader 的 `{ loader: { await: true } }` 就是这一支）。
#[derive(Clone, Copy)]
pub struct CheckContext<'a> {
    intercept: Option<&'a InterceptValue>,
    ctx: &'a Context,
}

impl<'a> CheckContext<'a> {
    pub(crate) fn new(intercept: Option<&'a InterceptValue>, ctx: &'a Context) -> Self {
        Self { intercept, ctx }
    }

    /// 依赖方为这个服务声明的 intercept 配置（`Inject::with_intercept` / entry 的 `inject` 对象值）；
    /// 没声明时是 `None`。解释权归服务自己（内核只把声明原样递过来）。
    pub fn intercept(&self) -> Option<&InterceptValue> {
        self.intercept
    }

    /// 依赖方的上下文（`Fiber::ctx()`）：可以读它的状态 / 作用域。
    pub fn ctx(&self) -> &Context {
        self.ctx
    }
}

impl fmt::Debug for CheckContext<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CheckContext")
            .field("has_intercept", &self.intercept.is_some())
            .field("ctx", &self.ctx.id())
            .finish()
    }
}

/// 可用性谓词（K3）：拿到服务本体（类型擦除）与依赖方给的 [`CheckContext`] 判断「现在可用吗」。
pub(crate) type CheckFn = Rc<dyn Fn(&dyn Any, CheckContext<'_>) -> bool>;

/// 一次 provide 的产物（§6.3）：服务实现 + 它的依赖方与退役代际。
pub(crate) struct Impl {
    uid: u64,
    name: ServiceName,
    /// 提供方 fiber（**只持 `Weak`**，理由见模块注释）。
    provider: Weak<FiberCell>,
    value: Rc<dyn Any>,
    /// 可用性谓词：依赖方装载前逐个校验（K3 的 `_checkImpl`）。
    check: Option<CheckFn>,
    /// 提供时钉住的隔离标签。
    isolate: Label,
    /// 保活这份实现的 fiber（**只持 `Weak`**：依赖方 → committed → Impl → dependents 不能成环）。
    dependents: RefCell<Vec<Weak<FiberCell>>>,
    /// 退役代际：退役后不再接新依赖方（K2）。
    generation: Cell<u64>,
}

impl Impl {
    /// 进依赖 epoch 的身份（K3：uid 变了就是「服务被换了」）。
    pub(crate) fn uid(&self) -> u64 {
        self.uid
    }

    /// 服务名。
    pub(crate) fn name(&self) -> &ServiceName {
        &self.name
    }

    /// 提供时钉住的标签（退役等待与 `internal/service` 的作用域过滤按它比）。
    pub(crate) fn isolate(&self) -> Label {
        self.isolate
    }

    /// 服务本体（类型化查询由 `ServiceKey<T>` downcast）。
    pub(crate) fn value(&self) -> &Rc<dyn Any> {
        &self.value
    }

    /// 提供方 fiber 的当前状态；提供方已经没人持有时是 `None`（不算 Active）。
    pub(crate) fn provider_state(&self) -> Option<FiberState> {
        self.provider.upgrade().map(|cell| cell.state())
    }

    /// 提供方的名字（冲突报错用）。
    fn provider_name(&self) -> String {
        match self.provider.upgrade() {
            Some(cell) => cell.name().to_string(),
            None => String::from("unknown"),
        }
    }

    /// 可用性谓词（K3）：没有谓词就算可用；谓词 panic 收口成「不可用」并记日志。
    ///
    /// `ctx` 是依赖方给的上下文（谁在依赖 + 它声明的 intercept 配置，见 [`CheckContext`]）。
    pub(crate) fn check_ok(&self, kernel: &Rc<KernelState>, ctx: CheckContext<'_>) -> bool {
        let Some(check) = &self.check else {
            return true;
        };
        // 为什么 AssertUnwindSafe 可靠：谓词是纯判断，unwind 之后我们只记一条日志并把它当成
        // 「不可用」，不会接着用任何可能半写的东西。
        match catch_unwind(AssertUnwindSafe(|| check(&*self.value, ctx))) {
            Ok(ok) => ok,
            Err(payload) => {
                kernel.logger("cordis.services").log_error_code(
                    LogLevel::Warn,
                    ErrorCode::PluginPanicked,
                    format!(
                        "availability check of service {name} panicked: {message}",
                        name = self.name,
                        message = panic_message(&*payload)
                    ),
                );
                false
            }
        }
    }

    /// 登记一个依赖方（K3 的 `_reload`）：退役后不再接新的、自己提供给自己不算依赖。
    pub(crate) fn add_dependent(&self, cell: &Rc<FiberCell>) {
        if self.generation.get() > 0 {
            return;
        }
        if matches!(self.provider.upgrade(), Some(owner) if Rc::ptr_eq(&owner, cell)) {
            return;
        }
        let mut dependents = self.dependents.borrow_mut();
        if dependents
            .iter()
            .filter_map(Weak::upgrade)
            .any(|item| Rc::ptr_eq(&item, cell))
        {
            return;
        }
        dependents.push(Rc::downgrade(cell));
    }

    /// 摘掉一个依赖方（卸载收尾；K6 的 `_unload` 末段）。
    pub(crate) fn remove_dependent(&self, cell: &Rc<FiberCell>) {
        self.dependents
            .borrow_mut()
            .retain(|weak| !matches!(weak.upgrade(), Some(item) if Rc::ptr_eq(&item, cell)));
    }

    /// 当前还活着的依赖方（已没人持有的条目顺手滤掉）。
    pub(crate) fn dependents_snapshot(&self) -> Vec<Rc<FiberCell>> {
        self.dependents
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .collect()
    }

    /// 退役：disposer 一开始就调用，之后不再接新依赖方（K2 边界）。
    fn retire(&self) {
        self.generation.set(self.generation.get() + 1);
    }
}

/// 服务注册表（§6.3）：隔离标签 → 实现，与根作用域表。
pub(crate) struct ServiceRegistry {
    by_label: RefCell<HashMap<Label, Rc<Impl>>>,
    root_labels: RefCell<HashMap<ServiceName, Label>>,
    next_impl_uid: Cell<u64>,
}

impl ServiceRegistry {
    pub(crate) fn new() -> Self {
        Self {
            by_label: RefCell::new(HashMap::new()),
            root_labels: RefCell::new(HashMap::new()),
            next_impl_uid: Cell::new(1),
        }
    }

    fn next_uid(&self) -> u64 {
        let uid = self.next_impl_uid.get();
        self.next_impl_uid.set(uid + 1);
        uid
    }

    /// 名字在根作用域表上的默认标签（`None` = 这个名字还没在任何作用域里被提供过）。
    pub(crate) fn root_label(&self, name: &str) -> Option<Label> {
        self.root_labels.borrow().get(name).copied()
    }

    /// 取/分配名字的默认标签（K2 的「provide 时分配默认 label」）。
    fn root_label_or_allocate(&self, kernel: &Rc<KernelState>, name: &ServiceName) -> Label {
        if let Some(label) = self.root_label(name) {
            return label;
        }
        let label = kernel.next_label();
        self.root_labels.borrow_mut().insert(name.clone(), label);
        label
    }

    /// 某个标签上的实现（不判提供方状态：严格与否由调用方决定）。
    pub(crate) fn store_get(&self, label: Label) -> Option<Rc<Impl>> {
        self.by_label.borrow().get(&label).cloned()
    }

    fn insert(&self, label: Label, impl_: Rc<Impl>) {
        self.by_label.borrow_mut().insert(label, impl_);
    }

    /// 摘掉某个标签上的实现；**只有还是 `uid` 这一份才摘**（被换过就不动别人的）。
    fn remove_if_uid(&self, label: Label, uid: u64) -> bool {
        let mut store = self.by_label.borrow_mut();
        let ours = store.get(&label).is_some_and(|item| item.uid() == uid);
        if ours {
            store.remove(&label);
        }
        ours
    }
}

/// 提供一个服务（`Context::provide` / `provide_with_check` / `provide_with_intercept_check` 的实现）。
///
/// 注册是一次 effect（K2：provide 的 disposer 归 fiber 的 effect 树拥有），所以它也要过注册门。
///
/// # Errors
///
/// - `lifecycle.inactive_effect`：fiber 正在卸载或已 dispose（注册门）。
/// - `lifecycle.service_conflict`：同一个隔离标签上已经有人提供（**不改表**）。
pub(crate) fn provide(
    ctx: &Context,
    name: &ServiceName,
    value: Rc<dyn Any>,
    check: Option<CheckFn>,
) -> Result<Disposer, CordisError> {
    let cell = ctx.fiber_cell();
    let kernel = cell.kernel.clone();
    let provider = Rc::downgrade(&cell);
    let label_text = format!("ctx.provide({name:?})");
    // 闭包拿走自己那份 Rc：装配完还要用外面的 cell / kernel 决定「提供方已经 Active 就 notify」。
    let setup_cell = cell.clone();
    let setup_kernel = kernel.clone();
    let setup_ctx = ctx;
    // setup 里算出来的标签要带回外面做 notify（effect 注册成功就一定有值）。
    let chosen_label: Rc<Cell<Option<Label>>> = Rc::new(Cell::new(None));
    let chosen_in = chosen_label.clone();
    let disposer = ctx.effect(&label_text, move |_scope| {
        // 标签：上下文覆盖链里有就用它，否则取/分配根作用域表的默认标签（§8.2 第 1 步）。
        // **分配放在 setup 里**：注册门（已 dispose / Unloading）在 setup 之前就拒绝了，
        // 那时不该在根表里留下一枚指向空实现的标签。
        let label = match setup_ctx.label_for(name) {
            Some(label) => label,
            None => setup_kernel
                .services
                .root_label_or_allocate(&setup_kernel, name),
        };
        chosen_in.set(Some(label));
        if let Some(existing) = setup_kernel.services.store_get(label) {
            // 同 label 重复 provide：报错且不改表（K2 边界）。
            return Err(CordisError::new(
                ErrorCode::LifecycleServiceConflict,
                format!(
                    "service {name} has been registered at <{provider}>",
                    name = name,
                    provider = existing.provider_name()
                ),
            ));
        }
        let impl_ = Rc::new(Impl {
            uid: setup_kernel.services.next_uid(),
            name: name.clone(),
            provider,
            value,
            check,
            isolate: label,
            dependents: RefCell::new(Vec::new()),
            generation: Cell::new(0),
        });
        setup_kernel.services.insert(label, impl_.clone());
        setup_cell.add_provision(impl_.clone());
        let cleanup_kernel = setup_kernel.clone();
        let cleanup_provider = Rc::downgrade(&setup_cell);
        Ok(Disposer::from_future(async move {
            retire_provision(&cleanup_kernel, label, &impl_, cleanup_provider).await;
        }))
    })?;
    // 写表之后才 notify：提供方已经 Active 就唤醒依赖方（§8.2 第 1 步）。
    // 标签只有 setup 跑过才有（注册成功就有）：拿不到就是注册门拒了，这里已返回 Err。
    if let Some(label) = chosen_label.get() {
        if cell.state() == FiberState::Active {
            kernel.notify_service(name, label);
        }
    }
    Ok(disposer)
}

/// 查询一个服务（`Context::get` / `Context::service` 的实现）。
///
/// **严格查询**：只有提供方 fiber 是 `Active` 时才返回（K2 的 strict get）。查不着的第二步是
/// 「本 fiber 本轮激活 `committed` 的那份」——依赖方 teardown 期间仍能读服务（K6）；作用域
/// 不同就不退（隔离不回退，K2）。
pub(crate) fn resolve(ctx: &Context, name: &str) -> Option<Rc<Impl>> {
    let label = ctx.label_for(name)?;
    let cell = ctx.fiber_cell();
    if let Some(impl_) = cell.kernel.services.store_get(label) {
        if impl_.provider_state() == Some(FiberState::Active) {
            return Some(impl_);
        }
    }
    cell.committed_impl(name, label)
}

/// 退役一次 provide（disposer 的清理体，§6.3 / §8.2 第 3 步）。
///
/// 四步：退役（不再接新依赖方）→ 摘 store 并 notify → 等 dependents 归零 → 从提供方的
/// `provisions` 移除。
async fn retire_provision(
    kernel: &Rc<KernelState>,
    label: Label,
    impl_: &Rc<Impl>,
    provider: Weak<FiberCell>,
) {
    impl_.retire();
    if kernel.services.remove_if_uid(label, impl_.uid()) {
        kernel.notify_service(impl_.name(), label);
    }
    settle_dependents(kernel, &format!("service {}", impl_.name()), || {
        impl_.dependents_snapshot()
    })
    .await;
    if let Some(cell) = provider.upgrade() {
        cell.remove_provision(impl_);
    }
}

/// 等一批依赖方收敛（K6）——提供方卸载、provide 的 disposer 共用这一份。
///
/// `pending` 每轮给出「此刻还挂在 dependents 里的 fiber」。等待方直接 join 它们的 `settled()`：
/// **没有执行器时这里就是依赖方卸载的驱动点**（有执行器时只是等它们的信号）。依赖方的卸载
/// 之所以已经排上，是因为提供方的状态已经翻出 `Active`（见 `FiberCell::notify_status`）。
///
/// 能力边界：
/// - 它只打断「依赖方 `settled()` 立即就绪、但一个都没从 dependents 里掉」的忙等：那样一轮
///   走完快照没变，说明有通知漏发（bug 路径），记一条 warn 之后放行，不空转；
/// - 「清理永不 settle」的等待**不设默认超时**（§8.4 的异常路径表），这里照样等下去。
pub(crate) async fn settle_dependents(
    kernel: &Rc<KernelState>,
    what: &str,
    pending: impl Fn() -> Vec<Rc<FiberCell>>,
) {
    loop {
        let current = pending();
        if current.is_empty() {
            return;
        }
        // 借用先收起来：settled() 会在没执行器时驱动依赖方的转移（可能重入注册表）。
        join_all(current.iter().map(|cell| cell.settled())).await;
        let after = pending();
        if after.is_empty() {
            return;
        }
        // 一轮走完快照没变（同一批、没少一个）：没有任何依赖方因为这次等待而收敛 = 无进展。
        if same_dependents(&current, &after) {
            kernel.logger("cordis.services").log_error_code(
                LogLevel::Warn,
                ErrorCode::Internal,
                format!(
                    "{what}: dependents did not settle in a round (a notification was missed?); giving up the wait"
                ),
            );
            return;
        }
    }
}

/// 两批依赖方是不是同一批（按指针比，顺序也含在内）。
fn same_dependents(left: &[Rc<FiberCell>], right: &[Rc<FiberCell>]) -> bool {
    left.len() == right.len() && left.iter().zip(right).all(|(a, b)| Rc::ptr_eq(a, b))
}

#[cfg(test)]
mod tests {
    //! crate 内单测：只用来钉**表里的内部不变量**（公开 API 看不到 root_labels）。
    //! 行为面都在 `tests/services.rs`。

    use super::*;
    use crate::plugin::Plugin;
    use crate::LocalBoxFuture;
    use serde_json::Value;

    struct Noop;

    impl Plugin for Noop {
        type Config = Value;

        fn name(&self) -> &str {
            "noop"
        }

        fn apply(
            self: Rc<Self>,
            _ctx: Context,
            _config: Value,
        ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
            Box::pin(async { Ok(()) })
        }
    }

    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        use std::task::{Context as TaskContext, Poll, Waker};

        // 没有执行器、也不等唤醒：反复 poll 到完成为止（std 的空 waker 就够）。
        let mut cx = TaskContext::from_waker(Waker::noop());
        let mut fut = Box::pin(fut);
        for _ in 0..10_000 {
            if let Poll::Ready(value) = fut.as_mut().poll(&mut cx) {
                return value;
            }
        }
        panic!("block_on: 未来在 10000 次轮询内没有完成");
    }

    /// 注册门拒绝的 provide 不该在根作用域表里留下半截条目。
    #[test]
    fn a_rejected_provide_does_not_allocate_a_default_label() {
        let root = Context::root();
        let fiber = root.plugin(Noop, Value::Null).expect("装载");
        block_on(fiber.dispose());
        assert_eq!(fiber.state(), FiberState::Disposed);

        let key: ServiceKey<u32> = ServiceKey::new("ghost");
        let error = fiber
            .ctx()
            .provide(key, Rc::new(1u32))
            .expect_err("已 dispose 的 fiber 上 provide 要被注册门拒绝");
        assert_eq!(error.code, ErrorCode::LifecycleInactiveEffect);
        assert_eq!(
            root.fiber_cell().kernel.services.root_label("ghost"),
            None,
            "被注册门拒绝时不该在根作用域表里留下指向空标签的条目"
        );
        assert!(root.service("ghost").is_none(), "表里也没有条目");
    }

    /// 对照面：注册成功的 provide 才分配默认标签，且同名字第二次拿的是同一个标签。
    #[test]
    fn a_successful_provide_allocates_one_default_label() {
        let root = Context::root();
        let key: ServiceKey<u32> = ServiceKey::new("labeled");
        let disposer = root.provide(key, Rc::new(1u32)).expect("provide");
        let label = root.fiber_cell().kernel.services.root_label("labeled");
        assert!(label.is_some(), "提供成功才在根表里落一条");

        let conflict = root.provide(key, Rc::new(2u32)).expect_err("同 label 冲突");
        assert_eq!(conflict.code, ErrorCode::LifecycleServiceConflict);
        assert_eq!(
            root.fiber_cell().kernel.services.root_label("labeled"),
            label,
            "冲突路径不改根表（还是同一条）"
        );
        drop(disposer);
    }
}
