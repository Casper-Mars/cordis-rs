//! Context 与作用域树（API-1 / API-20；K1、K2、K12）。
//!
//! 构造入口都只造子节点，**绝不改父**（K1 边界）：
//! `extend()` 同 fiber 同覆盖链；`isolate(name, label)` 只加一个名字的标签覆盖；
//! `intercept(name, cfg)` 只加一个名字的配置层；`annotate(key, value)` 挂一条注解。
//! 查询时沿父链向上找：最近的一层赢，查不到再回落根作用域表（服务表：见 `service` 模块）。
//!
//! **唯一的可变接缝是 `ScopeCell`（API-20；D-M2-15）**：挂在一个节点上的覆盖板，
//! `replace_isolate` / `replace_intercept` / `replace_parent` 都是整表替换（不逐项累加）。
//! 查找顺序固定为「本节点不可变覆盖 → 本节点 cell → 有效父节点」（有效父节点 =
//! `replace_parent` 覆盖后的父节点，没覆盖就是构造时的原父节点）。子上下文 / fiber 只持
//! 父链、不复制祖先的覆盖表，所以换表后已存在的子节点立刻看见新作用域；祖先的不可变
//! 覆盖链本身仍不可变（K1 边界不动）。

use std::any::{Any, TypeId};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
use std::rc::{Rc, Weak};

use serde_json::Value;

use crate::effect::{register_effect_async, register_effect_sync, Disposer, EffectScope};
use crate::error::CordisError;
use crate::fiber::{spawn_plugin, Fiber, FiberCell};
use crate::inject::Inject;
use crate::kernel::{KernelState, LocalSpawner};
use crate::logger::{hyphenate, LogSink, Logger, LoggerService};
use crate::plugin::{InjectPlugin, Plugin};
use crate::service::{self, CheckContext, CheckFn, ServiceKey, ServiceRegistry};
use crate::LocalBoxFuture;

/// 服务名：作用域覆盖与服务注册表的键。
pub type ServiceName = Rc<str>;

/// 隔离标签（K2）：同 label 即同作用域。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Label(u64);

impl Label {
    /// 标签的恒等编号（诊断用）。
    pub fn id(self) -> u64 {
        self.0
    }

    pub(crate) fn from_raw(id: u64) -> Self {
        Self(id)
    }
}

/// intercept 层的配置值（K12）：解释权在服务自己的合并函数，内核只按优先级排好交给它。
pub type InterceptValue = Rc<dyn Any>;

/// 上下文注解的类型化键（API-20；D-M2-14）。
///
/// 键的身份就是类型参数 `T`（`TypeId::of::<T>()`）：不同 `T` 的键互不串，同一个 `T`
/// 只有一份注解（沿父链最近的一层赢）。键本身不带状态，同类型两次 `new()` 等价。
pub struct ContextKey<T: 'static> {
    marker: PhantomData<fn() -> T>,
}

impl<T: 'static> ContextKey<T> {
    /// 造一个键（常量上下文可用：可写成 `static` / `const` 键）。
    pub const fn new() -> ContextKey<T> {
        ContextKey {
            marker: PhantomData,
        }
    }
}

impl<T: 'static> Default for ContextKey<T> {
    fn default() -> Self {
        ContextKey::new()
    }
}

impl<T: 'static> Clone for ContextKey<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: 'static> Copy for ContextKey<T> {}

impl<T: 'static> fmt::Debug for ContextKey<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContextKey")
            .field("type", &std::any::type_name::<T>())
            .finish()
    }
}

/// entry 节点上唯一可变的覆盖板（API-20；D-M2-15）。
///
/// 三样东西全在板子上、全由本类型**整表替换**（不逐项累加）：`replace_isolate`（名字 → 标签）、
/// `replace_intercept`（名字 → 配置值）、`replace_parent`（该节点的父指针，只在 entry 换组时用）。
/// `Clone` 共享同一块板子（与 `Volatile` 同一条约定）：克隆句柄换表，已经挂上这块板子的
/// 节点及其子上下文 / fiber 立刻看见。
///
/// 板子只该挂在 entry 自己的节点上（`Context::with_scope_cell`）；核心不识别 entry，
/// 这条是 loader 的接线纪律。
#[derive(Clone)]
pub struct ScopeCell {
    inner: Rc<ScopeCellInner>,
}

struct ScopeCellInner {
    isolate: RefCell<HashMap<ServiceName, Label>>,
    intercept: RefCell<HashMap<ServiceName, InterceptValue>>,
    parent: RefCell<Option<OverrideParent>>,
}

/// `replace_parent` 的覆盖目标：解析链强持父 `ScopeNode`（不引用 fiber，不成环），
/// 父 `ContextNode` 只弱持（给 `Context::parent()` 用，目标释放就没有父节点）。
#[derive(Clone)]
struct OverrideParent {
    scope: Rc<ScopeNode>,
    node: Weak<ContextNode>,
}

impl fmt::Debug for ScopeCell {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScopeCell")
            .field("isolate", &self.inner.isolate.borrow().len())
            .field("intercept", &self.inner.intercept.borrow().len())
            .field("parent_override", &self.inner.parent.borrow().is_some())
            .finish()
    }
}

impl ScopeCell {
    /// 造一块空板子：两张表都空，不覆盖父指针。
    pub fn new() -> ScopeCell {
        ScopeCell {
            inner: Rc::new(ScopeCellInner {
                isolate: RefCell::new(HashMap::new()),
                intercept: RefCell::new(HashMap::new()),
                parent: RefCell::new(None),
            }),
        }
    }

    /// 整表替换 isolate 覆盖表（名字 → 标签）：旧表整个丢掉，不逐项累加。
    pub fn replace_isolate(&self, table: HashMap<ServiceName, Label>) {
        *self.inner.isolate.borrow_mut() = table;
    }

    /// 整表替换 intercept 覆盖表（名字 → 配置值）：旧表整个丢掉，不逐项累加。
    pub fn replace_intercept(&self, table: HashMap<ServiceName, InterceptValue>) {
        *self.inner.intercept.borrow_mut() = table;
    }

    /// 替换该节点的父指针；`None` 恢复构造时的原父节点。
    ///
    /// 只用于 entry 换组（D-M2-15）。覆盖期间父节点的解析链（覆盖 + 注解）由本板子强持，
    /// 传临时 `Context` 也不会失效；`Context::parent()` 只在父 `Context` 还活着时给出它
    /// （目标释放按「没有父节点」处理，不会悄悄退回原父节点）。
    pub fn replace_parent(&self, parent: Option<Context>) {
        *self.inner.parent.borrow_mut() = parent.map(|ctx| OverrideParent {
            scope: ctx.node.scope.clone(),
            node: Rc::downgrade(&ctx.node),
        });
    }
}

impl Default for ScopeCell {
    fn default() -> Self {
        ScopeCell::new()
    }
}

/// 不可变的 isolate 覆盖层：名字 → 标签（由 `isolate` 造在子节点上；每层只记一个名字）。
pub(crate) struct ScopeOverlay {
    name: ServiceName,
    label: Label,
}

/// 不可变的 intercept 覆盖层：名字 → 配置值（由 `intercept` 造在子节点上；每层只记一个名字）。
pub(crate) struct InterceptOverlay {
    name: ServiceName,
    value: InterceptValue,
}

/// 一个上下文节点的作用域解析链：本节点不可变覆盖 → 本节点 cell → 有效父节点。
///
/// 与 `ContextNode` 分开，是因为 fiber 也要持有一条只读解析链（`FiberCell::label_for`），
/// 而 fiber 不能强持父 `ContextNode`（父 fiber 的 effect 树拥有子 fiber，会成环）。这条链
/// 不引用任何 fiber；`ScopeCell` 的父覆盖强持父解析链、只弱持父 `ContextNode`，也不成环。
pub(crate) struct ScopeNode {
    scope: Option<Rc<ScopeOverlay>>,
    intercept: Option<Rc<InterceptOverlay>>,
    /// 本节点自己挂的注解（按 `TypeId` 索引）；祖先上的注解沿有效父链找。
    annotations: HashMap<TypeId, Rc<dyn Any>>,
    cell: RefCell<Option<ScopeCell>>,
    parent: Option<Rc<ScopeNode>>,
}

impl ScopeNode {
    fn bare(parent: Option<Rc<ScopeNode>>) -> ScopeNode {
        ScopeNode {
            scope: None,
            intercept: None,
            annotations: HashMap::new(),
            cell: RefCell::new(None),
            parent,
        }
    }

    /// 根节点的解析链（没有父节点、没有覆盖）。
    pub(crate) fn root() -> Rc<ScopeNode> {
        Rc::new(ScopeNode::bare(None))
    }

    /// 挂在 `parent` 下的子解析链，带本节点自己的不可变覆盖层（`None` = 本节点不加层）。
    pub(crate) fn child_of(
        parent: &Rc<ScopeNode>,
        scope: Option<Rc<ScopeOverlay>>,
        intercept: Option<Rc<InterceptOverlay>>,
    ) -> Rc<ScopeNode> {
        let mut node = ScopeNode::bare(Some(parent.clone()));
        node.scope = scope;
        node.intercept = intercept;
        Rc::new(node)
    }

    /// 挂在 `parent` 下、带一条本节点注解的子解析链（`Context::annotate`）。
    fn annotated(parent: &Rc<ScopeNode>, tag: TypeId, value: Rc<dyn Any>) -> Rc<ScopeNode> {
        let mut node = ScopeNode::bare(Some(parent.clone()));
        node.annotations.insert(tag, value);
        Rc::new(node)
    }

    /// 把覆盖板挂到本节点（`Context::with_scope_cell`）。
    pub(crate) fn attach_cell(&self, cell: ScopeCell) {
        *self.cell.borrow_mut() = Some(cell);
    }

    /// 本节点 cell 的父覆盖；`Some` 表示「设过」，`None` 表示「没设」。
    fn parent_override(&self) -> Option<OverrideParent> {
        let cell = self.cell.borrow();
        cell.as_ref()
            .and_then(|cell| cell.inner.parent.borrow().clone())
    }

    /// 有效父节点：设过父覆盖就看覆盖目标的解析链（目标没设 = 没有父节点），否则看原父节点。
    fn effective_parent(&self) -> Option<Rc<ScopeNode>> {
        if let Some(over) = self.parent_override() {
            return Some(over.scope);
        }
        self.parent.clone()
    }

    /// 某个类型在本链上的注解（本节点 → 有效父节点 → …，最近的一层赢；环提前停手）。
    fn lookup_annotation(&self, tag: TypeId) -> Option<Rc<dyn Any>> {
        let mut seen: Vec<*const ScopeNode> = Vec::new();
        self.lookup_annotation_inner(tag, &mut seen)
    }

    fn lookup_annotation_inner(
        &self,
        tag: TypeId,
        seen: &mut Vec<*const ScopeNode>,
    ) -> Option<Rc<dyn Any>> {
        let ptr = self as *const ScopeNode;
        if seen.contains(&ptr) {
            return None;
        }
        seen.push(ptr);
        if let Some(value) = self.annotations.get(&tag) {
            return Some(value.clone());
        }
        self.effective_parent()?.lookup_annotation_inner(tag, seen)
    }

    /// 某个名字在本链上解析到的标签（本节点不可变覆盖 → 本节点 cell → 父节点；最近的一层赢）。
    ///
    /// 查不到 = 这个名字在链上没有覆盖。环（误用 `replace_parent` 指回后代）只当查不到。
    pub(crate) fn lookup_label(&self, name: &str) -> Option<Label> {
        let mut seen: Vec<*const ScopeNode> = Vec::new();
        self.lookup_label_inner(name, &mut seen)
    }

    fn lookup_label_inner(&self, name: &str, seen: &mut Vec<*const ScopeNode>) -> Option<Label> {
        let ptr = self as *const ScopeNode;
        if seen.contains(&ptr) {
            return None;
        }
        seen.push(ptr);
        if let Some(overlay) = &self.scope {
            if &*overlay.name == name {
                return Some(overlay.label);
            }
        }
        let cell = self.cell.borrow().clone();
        if let Some(cell) = cell {
            let found = cell.inner.isolate.borrow().get(name).copied();
            if found.is_some() {
                return found;
            }
        }
        self.effective_parent()?.lookup_label_inner(name, seen)
    }

    /// 某个名字在链上的 intercept 层（近处先收再倒序 = 离根近的在前；同一节点上 cell 低于不可变覆盖）。
    ///
    /// 注入处元数据由调用方插到最前（最低优先级）。环（误用 `replace_parent` 指回后代）提前停手。
    pub(crate) fn intercept_layers(
        &self,
        name: &str,
        injected: Option<InterceptValue>,
    ) -> Vec<InterceptValue> {
        let mut layers = Vec::new();
        let mut seen: Vec<*const ScopeNode> = Vec::new();
        self.collect_intercepts(name, &mut layers, &mut seen);
        layers.reverse();
        if let Some(value) = injected {
            layers.insert(0, value);
        }
        layers
    }

    fn collect_intercepts(
        &self,
        name: &str,
        out: &mut Vec<InterceptValue>,
        seen: &mut Vec<*const ScopeNode>,
    ) {
        let ptr = self as *const ScopeNode;
        if seen.contains(&ptr) {
            return;
        }
        seen.push(ptr);
        if let Some(overlay) = &self.intercept {
            if &*overlay.name == name {
                out.push(overlay.value.clone());
            }
        }
        let cell = self.cell.borrow().clone();
        if let Some(cell) = cell {
            let value = cell.inner.intercept.borrow().get(name).cloned();
            if let Some(value) = value {
                out.push(value);
            }
        }
        if let Some(parent) = self.effective_parent() {
            parent.collect_intercepts(name, out, seen);
        }
    }
}

/// 解析一个服务名的隔离标签：先沿解析链（最近的一层赢），查不到回落根作用域表（§6.2 / §6.3）。
///
/// `Context::label_for` 与 `FiberCell::label_for` **共用这一份**——「provide 落在哪个标签上」与
/// 「依赖方解析到哪个标签」不能分叉。
pub(crate) fn resolve_label(
    scope: &ScopeNode,
    services: &ServiceRegistry,
    name: &str,
) -> Option<Label> {
    scope
        .lookup_label(name)
        .or_else(|| services.root_label(name))
}

/// Context 节点（不可变，写时复制）。`id` 只用于诊断，不参与等价判断。
///
/// 不可变的是覆盖层与父链；唯一可变的是挂在节点解析链上的 `ScopeCell`（见 `ScopeNode`）。
pub(crate) struct ContextNode {
    pub(crate) id: u64,
    /// 构造时的原父节点；`ScopeCell::replace_parent` 只改「有效父节点」，这里不动（可以恢复）。
    pub(crate) parent: Option<Rc<ContextNode>>,
    pub(crate) fiber: Rc<FiberCell>,
    /// 本节点的不可变覆盖 + 覆盖板 + 父链 + 注解（查找只走这一条）。
    pub(crate) scope: Rc<ScopeNode>,
    pub(crate) kernel: Rc<KernelState>,
}

impl ContextNode {
    /// 有效父节点：设过父覆盖就看覆盖目标（目标已释放 = 没有父节点），否则看原父节点。
    fn effective_parent(node: &Rc<ContextNode>) -> Option<Rc<ContextNode>> {
        if let Some(over) = node.scope.parent_override() {
            return over.node.upgrade();
        }
        node.parent.clone()
    }
}

/// Context 句柄（`Clone`、`!Send`）：事件与 effect 的归属等价于「归它的 fiber」。
#[derive(Clone)]
pub struct Context {
    pub(crate) node: Rc<ContextNode>,
}

impl std::fmt::Debug for Context {
    /// 只打节点序号：父子链与 fiber 状态树不在这里展开（免得 Debug 顺着指针把整棵树打出来）。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Context")
            .field("id", &self.node.id)
            .finish()
    }
}

impl Context {
    /// 根上下文（API-1），**不带执行器**。
    ///
    /// 内核只声明 `LocalSpawner`，任务由注入的执行器驱动（设计 §5.1：执行器属 `cordis-runtime`）。
    ///
    /// 没有执行器时，fiber 的转移**由等待点驱动**：`await_settled` / `restart` / `update` /
    /// `dispose` 会在自己 poll 的时候把这一轮转移的 future 起出来跑（future 归等待方所有，不落进
    /// fiber 或内核）；异步 effect 的 setup 停在节点上，由 `Disposer::dispose` 或 owner 的卸载推进。
    /// 所以没有任何「已入表、永不被推进」的东西：要么有人等，要么装执行器。
    /// 作用域树、同步 effect、日志门面不依赖执行器，照常可用。
    /// 宿主／测试要自动推进，就用 `root_with_spawner` 装上执行器（内核只持 `Weak`，`Rc` 归宿主）。
    pub fn root() -> Context {
        Self::build_root(None)
    }

    /// 用 `LocalSpawner` 建根上下文（执行器注入点）。
    ///
    /// `cordis-runtime` 会用 `tokio current_thread + LocalSet` 实现这个 trait 并从这里接上
    /// （宿主面的入口是 API-9 的 `Runtime::root_context()`）；测试用实现同一 trait 的最小驱动。
    ///
    /// **内核只持 `Weak`**：宿主必须自己留着这个 `Rc`（执行器一被丢，内核就退回「没有执行器」，
    /// 转移交给等待点推进）。这样 `ctx → ContextNode → kernel → spawner → 队列 → 任务 → ctx`
    /// 的强环断在 `kernel → spawner` 这一条上（见 D-M1-15 的所有权模型）。
    pub fn root_with_spawner(spawner: Rc<dyn LocalSpawner>) -> Context {
        // 内核只持 `Weak`：宿主 / 测试要自己留着这个 `Rc`，执行器在就等于执行器被丢了。
        Self::build_root(Some(Rc::downgrade(&spawner)))
    }

    fn build_root(spawner: Option<Weak<dyn LocalSpawner>>) -> Context {
        let kernel = KernelState::new(spawner);
        let root_ctx_id = kernel.next_ctx_id();
        let root_fiber_ctx_id = kernel.next_ctx_id();
        let scope = ScopeNode::root();
        let node: Rc<ContextNode> = Rc::new_cyclic(|weak| {
            let cell = FiberCell::new_root(
                kernel.clone(),
                weak.clone(),
                root_fiber_ctx_id,
                scope.clone(),
            );
            ContextNode {
                id: root_ctx_id,
                parent: None,
                fiber: cell,
                scope,
                kernel: kernel.clone(),
            }
        });
        Context { node }
    }

    /// 由部件重组一个节点（`Fiber::ctx` 用）。
    ///
    /// `scope` 是 fiber 自己那条只读解析链（父节点被丢之后仍保留祖先覆盖 / 覆盖板）。
    pub(crate) fn from_parts(
        id: u64,
        parent: Option<Rc<ContextNode>>,
        fiber: Rc<FiberCell>,
        scope: Rc<ScopeNode>,
        kernel: Rc<KernelState>,
    ) -> Context {
        Context {
            node: Rc::new(ContextNode {
                id,
                parent,
                fiber,
                scope,
                kernel,
            }),
        }
    }

    /// 造一个子节点：本节点自己的不可变覆盖（可选）+ 一条注解（可选）；父链挂到 `self` 上。
    fn child(
        &self,
        scope: Option<Rc<ScopeOverlay>>,
        intercept: Option<Rc<InterceptOverlay>>,
        annotation: Option<(TypeId, Rc<dyn Any>)>,
    ) -> Context {
        let scope = match annotation {
            Some((tag, value)) => ScopeNode::annotated(&self.node.scope, tag, value),
            None => ScopeNode::child_of(&self.node.scope, scope, intercept),
        };
        Context {
            node: Rc::new(ContextNode {
                id: self.node.kernel.next_ctx_id(),
                parent: Some(self.node.clone()),
                fiber: self.node.fiber.clone(),
                scope,
                kernel: self.node.kernel.clone(),
            }),
        }
    }

    /// 子上下文：同一 fiber、同一作用域覆盖链，不改父（K1）。
    pub fn extend(&self) -> Context {
        self.child(None, None, None)
    }

    /// 只改一个名字的隔离标签（K2）；`label` 不给就新分配。不改父。
    pub fn isolate(&self, name: ServiceName, label: Option<Label>) -> Context {
        let label = label.unwrap_or_else(|| self.node.kernel.next_label());
        let overlay = Rc::new(ScopeOverlay { name, label });
        self.child(Some(overlay), None, None)
    }

    /// 只加一个名字的 intercept 层（K12）。不改父。
    pub fn intercept(&self, name: ServiceName, cfg: InterceptValue) -> Context {
        let overlay = Rc::new(InterceptOverlay { name, value: cfg });
        self.child(None, Some(overlay), None)
    }

    /// 挂一条注解（API-20；D-M2-14）：返回带注解的**新** Context，不改原节点。
    ///
    /// 注解按 `T` 的类型索引（`ContextKey<T>` 的类型就是键）；查祖先走有效父链，
    /// 最近的一层赢（同类型注解覆盖祖先上的）。
    pub fn annotate<T: 'static>(&self, _key: ContextKey<T>, value: Rc<T>) -> Context {
        let value: Rc<dyn Any> = value;
        self.child(None, None, Some((TypeId::of::<T>(), value)))
    }

    /// 按父链找一条注解：本节点 → 有效父节点 → …，最近的一层赢。
    ///
    /// 类型不同的键互不串（`TypeId::of::<T>()`）；`replace_parent` 之后沿新父链找。
    pub fn annotation<T: 'static>(&self, _key: ContextKey<T>) -> Option<Rc<T>> {
        self.node
            .scope
            .lookup_annotation(TypeId::of::<T>())
            .and_then(|value| value.downcast::<T>().ok())
    }

    /// 把覆盖板挂到**本节点**（API-20）：返回同一节点的 Context（`id()` 不变，不改父）。
    ///
    /// 已挂在本节点链上的子上下文 / fiber 立刻看见板子上的表与父指针：查找顺序是
    /// 「本节点不可变覆盖 → 本节点 cell → 有效父节点」。板子只该挂在 entry 自己的节点上
    /// （loader 的接线纪律）；再次调用会换掉本节点上的板子。
    pub fn with_scope_cell(&self, cell: ScopeCell) -> Context {
        self.node.scope.attach_cell(cell);
        self.clone()
    }

    /// 铸造一个新标签（API-20）：根级计数器，每次调用都不同。
    ///
    /// `isolate(name, None)` 与根作用域表的默认标签走同一个计数器。
    pub fn mint_label(&self) -> Label {
        self.node.kernel.next_label()
    }

    /// 节点序号（诊断用，不参与任何等价判断）。
    pub fn id(&self) -> u64 {
        self.node.id
    }

    /// 有效父上下文（`ScopeCell` 的 `replace_parent` 覆盖后走新父节点）；根为 `None`。
    pub fn parent(&self) -> Option<Context> {
        ContextNode::effective_parent(&self.node).map(|node| Context { node })
    }

    /// 归属的 fiber 句柄。
    pub fn fiber(&self) -> Fiber {
        Fiber {
            cell: self.node.fiber.clone(),
        }
    }

    pub(crate) fn fiber_cell(&self) -> Rc<FiberCell> {
        self.node.fiber.clone()
    }

    /// 某服务名在本上下文上的隔离标签（只看链：本节点不可变覆盖 → 本节点 cell → 父节点；
    /// 查不到就是 `None`，K2）。
    ///
    /// 要「查不到就回落根作用域表」的那个解析值用 `label_for`（服务查询与依赖解析用它）。
    pub fn scope_label(&self, name: &str) -> Option<Label> {
        self.node.scope.lookup_label(name)
    }

    /// 某服务名在本上下文上解析到的标签：先看解析链，再回落根作用域表（§6.2 / §6.3）。
    ///
    /// 回落**只落在标签表上**：隔离边界换了个新标签、那个标签上没有提供方时，读这个服务就是
    /// 「没有实现」，不会回落到父作用域的已注入视图（K2）。
    pub(crate) fn label_for(&self, name: &str) -> Option<Label> {
        resolve_label(&self.node.scope, &self.node.kernel.services, name)
    }

    /// 某服务的 intercept 层，按合并顺序给出（K12）：注入处元数据最低，随后祖先层（离根近的在前）。
    ///
    /// 合并本身由服务自己的合并函数做（内核只排优先级）：**顺序即优先级，不按名字覆盖**。
    /// 每层的来源同查找顺序：本节点不可变覆盖高于本节点 cell `replace_intercept` 表。
    pub fn intercept_layers(
        &self,
        name: &str,
        injected: Option<InterceptValue>,
    ) -> Vec<InterceptValue> {
        self.node.scope.intercept_layers(name, injected)
    }

    /// 提供一个服务（API-2；K2）：注册成 effect，返回的 `Disposer` 就是它的退役句柄。
    ///
    /// 作用域标签取本上下文的覆盖链，没有就取/分配根作用域表的默认标签（同 label 即同作用域）。
    /// 提供方 fiber 已经 `Active` 时立刻唤醒依赖方；否则等它翻到 `Active` 时再通知（K4）。
    /// **走 store，不经 `internal/get` / `internal/set`**（那两个派发点留给 M2 的 loader）。
    ///
    /// 返回的 `Disposer` 跑起来是异步清理：先摘 store 并 notify → 等依赖方清完（依赖方 teardown
    /// 期间仍能读服务）→ 再从提供方的 provisions 移除（§6.3、§8.2）。
    ///
    /// # Errors
    ///
    /// - `lifecycle.inactive_effect`：fiber 正在卸载或已 dispose（注册门拒绝）。
    /// - `lifecycle.service_conflict`：同一个隔离标签上已经有人提供（**不改表**）。
    pub fn provide<T: 'static>(
        &self,
        key: ServiceKey<T>,
        value: Rc<T>,
    ) -> Result<Disposer, CordisError> {
        service::provide(self, &Rc::from(key.name()), value, None)
    }

    /// 按**运行期名字**提供服务的加性入口（M4；D-M4-22 / 方案 §1.3.1）。
    ///
    /// [`Context::provide`] 的名字从 [`ServiceKey<T>`] 来，是 `&'static str` —— 装不下装载时才知道的
    /// 名字（动态服务接口名）。这个入口只是把名字从静态生命周期放宽到 `&str`：**里面走的是
    /// [`Context::provide`] 同一条路**（同一个 `service::provide`：注册成 effect、作用域标签解析、
    /// 同 label 冲突检查、提供方 Active 就 notify、disposer 退役等待，一条不少）。
    ///
    /// 因此**同一个名字在两条入口下是同一份登记**（互斥，不并存两套）：`provide_named("x", ..)`
    /// 之后再 `provide(ServiceKey::new("x"), ..)`（或反过来）回 `lifecycle.service_conflict`。
    /// **查侧**：运行期名字只能用 [`Context::service`]（`ctx.service(name)`）查 —— 它本来就吃 `&str`；
    /// [`Context::get`] 仍限静态键（`ServiceKey::new` 收 `&'static str`，装不下运行期名字）。
    /// **名字不驻留**（没有 `Box::leak`）：退役（提供方 fiber 卸载 / dispose）之后 `ctx.service(name)` 为
    /// `None`；但「名字 → 默认标签」那枚映射在根作用域表里不随退役清理（既有 M1 行为：那张表只增不删），
    /// 所以根作用域表里还看得到这个名字（只是没有实现）。
    ///
    /// **不带可用性谓词**：要谓词的入口仍是 [`Context::provide_with_check`] 与
    /// [`Context::provide_with_intercept_check`]（它们吃静态 `ServiceKey`）；需要时再加性补。
    ///
    /// # Errors
    ///
    /// 同 [`Context::provide`]：
    ///
    /// - `lifecycle.inactive_effect`：fiber 正在卸载或已 dispose（注册门拒绝）。
    /// - `lifecycle.service_conflict`：同一个隔离标签上已经有人提供（**不改表**）。
    ///
    /// ```
    /// use cordis_core::Context;
    /// use std::rc::Rc;
    ///
    /// let root = Context::root();
    /// let disposer = root.provide_named("dyn/service", Rc::new(7u32)).expect("provide");
    /// let value = root.service("dyn/service").expect("动态查询读得到");
    /// assert_eq!(value.downcast_ref::<u32>(), Some(&7));
    /// drop(disposer);
    /// ```
    pub fn provide_named(&self, name: &str, value: Rc<dyn Any>) -> Result<Disposer, CordisError> {
        service::provide(self, &Rc::from(name), value, None)
    }

    /// 带可用性谓词的 provide（K3 的 `impl.check`，超出契约最小集，见 D-M1-19）。
    ///
    /// 谓词返回 `false` 时，**依赖方**把它当成「这个服务还没有」：epoch 停在 `Inactive`（`Pending`），
    /// 等下一次 notify 再校验。谓词 panic 收口成「不可用」并记一条 `plugin.panicked` 日志。
    ///
    /// **谓词只管依赖是否就绪，不拦 `get` / `service`**：`get` 只看「提供方是否 Active」与
    /// 实现是否存在（与 dsh 的 `_getImpl` 同一条口径——`check` 只在 `_checkImpl` 里被问）。
    /// 提供方自己读自己的服务也不该被谓词挡住。
    ///
    /// # Errors
    ///
    /// 同 [`Context::provide`]。
    pub fn provide_with_check<T: 'static>(
        &self,
        key: ServiceKey<T>,
        value: Rc<T>,
        check: impl Fn(&T) -> bool + 'static,
    ) -> Result<Disposer, CordisError> {
        let predicate: CheckFn = Rc::new(move |value: &dyn Any, _ctx: CheckContext<'_>| {
            value.downcast_ref::<T>().is_some_and(&check)
        });
        service::provide(self, &Rc::from(key.name()), value, Some(predicate))
    }

    /// 带「看得到依赖方声明」的可用性谓词的 provide（K3 的 `impl.check`；M2 的 loader 拦截，设计
    /// §7.1.2 / S-LD-08）。
    ///
    /// 与 [`Context::provide_with_check`] 同一条判定口径（谓词 false → 依赖方停在 `Pending`，
    /// panic 收口成「不可用」并记一条 `plugin.panicked` 日志），唯一的差别是谓词**多拿一份
    /// [`CheckContext`]**：依赖方的上下文 + 依赖方在 `Inject` 里为这个服务声明的 intercept 配置
    /// （`Inject::with_intercept` / entry 的 `inject` 对象值）。
    ///
    /// 对齐 dsh 的 `[Service.check]`（以依赖方 ctx 为 this 调，服务在里面
    /// `Service.resolveIntercept()` 读自己那份拦截配置）：loader 据此让声明了
    /// `{ loader: { await: true } }` 的依赖方在 `Loader::tasks()` 非空时保持 `Pending`。
    ///
    /// # Errors
    ///
    /// 同 [`Context::provide`]。
    pub fn provide_with_intercept_check<T: 'static>(
        &self,
        key: ServiceKey<T>,
        value: Rc<T>,
        check: impl Fn(&T, CheckContext<'_>) -> bool + 'static,
    ) -> Result<Disposer, CordisError> {
        let predicate: CheckFn = Rc::new(move |value: &dyn Any, ctx: CheckContext<'_>| {
            value
                .downcast_ref::<T>()
                .is_some_and(|typed| check(typed, ctx))
        });
        service::provide(self, &Rc::from(key.name()), value, Some(predicate))
    }

    /// 类型化查询（API-2；D-M1-01：返回 `Rc<T>` 而不是 `&T`）。
    ///
    /// **严格查询**：只有提供方 fiber 是 `Active` 时才返回（K2）；`None` 表示「没有实现」
    /// （没提供 / 提供方还没激活 / 提供方在卸载 / 隔离作用域里没有提供方）。`get` 不要求
    /// `inject`，也不经 `internal/get`（M1 口径）。
    ///
    /// 本 fiber 本轮激活 `committed` 的那份实现是兜底：依赖方 teardown 期间仍能读服务（K6），
    /// 但只在这个标签上退（隔离不回退，K2）。
    ///
    /// **不看可用性谓词**（`provide_with_check` 的 `check`）：那是「依赖方能不能装载」的判定，
    /// 不是「这个值还能不能读」；谓词为 `false` 时 `get` 照样给（dsh 的 `_getImpl` 同口径）。
    pub fn get<T: 'static>(&self, key: &ServiceKey<T>) -> Option<Rc<T>> {
        let impl_ = service::resolve(self, key.name())?;
        impl_.value().clone().downcast::<T>().ok()
    }

    /// 动态字符串查询（API-2）：与 `get` 读同一个实现，只是不带类型（K2）。
    ///
    /// 严格与否同 [`Context::get`]（含「不看可用性谓词」那一条）；取回 `Rc<dyn Any>` 由调用方
    /// 自己 downcast。
    pub fn service(&self, name: &str) -> Option<Rc<dyn Any>> {
        service::resolve(self, name).map(|impl_| impl_.value().clone())
    }

    /// 日志门面（API-8）：四级 + 单个 sink（D-M1-08）。
    pub fn logger(&self, name: &str) -> Logger {
        Logger::new(
            Rc::from(name),
            self.node.fiber.uid(),
            self.node.kernel.clone(),
        )
    }

    /// 日志服务（API-25）：exporter 表、全局阈值、按名级别与环形历史。
    ///
    /// 一个内核一份（`Rc<LoggerService>`）：宿主/插件用它注册 exporter
    /// （[`LoggerService::exporter`]，effect 注册）、设阈值（`set_level` / `set_named_level`）、
    /// 读历史（`history` / `capacity`）与计数（`exporters_count`）。
    pub fn logger_service(&self) -> Rc<LoggerService> {
        self.node.kernel.logger_service()
    }

    /// 无参日志门面（K13-B1 的形态替换）：名字 = 本 fiber 的 name 经 hyphenate 规则
    /// （小写 + 连字符，`MyWidget` → `my-widget`）。
    ///
    /// 有名字的形态仍是 [`Context::logger`]（`ctx.logger("x")`）；intercept 的 name 不来
    /// （Rust 没有可调用服务的 intercept 元数据）。
    pub fn logger_auto(&self) -> Logger {
        let name = hyphenate(self.node.fiber.name());
        Logger::new(
            Rc::from(name),
            self.node.fiber.uid(),
            self.node.kernel.clone(),
        )
    }

    /// 装日志 sink（M1 只有一个；宿主面在 `cordis-runtime` 接上）。
    ///
    /// 装 sink 不改全局阈值：阈值是 [`LoggerService::set_level`] 的事（宿主面由
    /// `RuntimeConfig.log_level` 落下来）。
    pub fn install_log_sink(&self, sink: Rc<dyn LogSink>) {
        *self.node.kernel.log_sink.borrow_mut() = Some(sink);
    }

    /// 注册一个同步 effect（API-4；K5、K6）。失败时逆序回滚已收集的清理并把错误上抛。
    ///
    /// **清理闭包不要强持自己的 `Context` / `Fiber`**（克隆的 `Context` 或 `Fiber` 句柄）：清理归 fiber 的 effect 树拥有，闭包再强持回来就是
    /// `fiber → effect → disposer → 闭包 → fiber` 的强环，句柄丢光也不释放（D-M1-31：只写在文档里、
    /// 不做环检测）。需要引用 fiber 时用 `Weak` 或短命的临时句柄。
    ///
    /// # Errors
    ///
    /// - `lifecycle.inactive_effect`：注册门关闭（fiber 正在卸载或已 dispose）。
    /// - `plugin.panicked`：`init` 里 panic（已回滚）。
    /// - 其余错误原样上抛 `init` 返回的错误。
    pub fn effect<F>(&self, label: &str, init: F) -> Result<Disposer, CordisError>
    where
        F: FnOnce(&EffectScope) -> Result<Disposer, CordisError>,
    {
        register_effect_sync(self, None, label, init)
    }

    /// 注册一个异步 effect（API-4）：注册先于 setup，返回的 Disposer 可以 join 正在跑的 setup。
    ///
    /// 注册门失败（卸载期 / 已 dispose）返回 `lifecycle.inactive_effect`——拒绝必须可观察
    /// （M1；与 §7.1 示意的 `-> Disposer` 不同，见 §7.4 D-M1-10）。
    ///
    /// # Errors
    ///
    /// - `lifecycle.inactive_effect`：注册门关闭（fiber 正在卸载或已 dispose）。
    /// - 执行器拒绝接收 setup 任务时原样上抛它的错误（节点已收敛成 setup 失败）。
    pub fn effect_async<F>(&self, label: &str, init: F) -> Result<Disposer, CordisError>
    where
        F: Future<Output = Result<Disposer, CordisError>> + 'static,
    {
        register_effect_async(self, None, label, init)
    }

    /// 装载插件（API-3）：校验调用方 fiber → 复用运行记录 → 建子 fiber → 父 fiber 的 effect 拥有它。
    ///
    /// # Errors
    ///
    /// - `lifecycle.inactive_context`：调用方 fiber 已 dispose。
    /// - `lifecycle.inactive_effect`：调用方正在卸载，挂不了「拥有子 fiber」的 effect。
    pub fn plugin<P: Plugin>(&self, plugin: P, config: P::Config) -> Result<Fiber, CordisError> {
        spawn_plugin(self, plugin, config)
    }

    /// 装载一个匿名插件（`{inject, apply}` 的简写，K7）。
    ///
    /// # Errors
    ///
    /// 与 `plugin` 一样：`lifecycle.inactive_context`（调用方已 dispose）/
    /// `lifecycle.inactive_effect`（调用方正在卸载）。
    pub fn inject<F>(&self, deps: Inject, apply: F) -> Result<Fiber, CordisError>
    where
        F: Fn(Context) -> LocalBoxFuture<'static, Result<(), CordisError>> + 'static,
    {
        let plugin = InjectPlugin::new(Rc::from("anonymous"), deps, apply);
        spawn_plugin(self, plugin, Value::Null)
    }
}
