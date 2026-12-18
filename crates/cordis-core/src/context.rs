//! Context 与作用域树（API-1；K1、K2、K12）。
//!
//! 三个构造入口都只造子节点，**绝不改父**（K1 边界）：
//! `extend()` 同 fiber 同覆盖链；`isolate(name, label)` 只加一个名字的标签覆盖；
//! `intercept(name, cfg)` 只加一个名字的配置层。查询时沿覆盖链向上找：最近的一层赢，
//! 查不到再回落根作用域表（服务表在下一张卡，M1 里恒为空）。

use std::any::Any;
use std::future::Future;
use std::rc::{Rc, Weak};

use serde_json::Value;

use crate::effect::{register_effect_async, register_effect_sync, Disposer, EffectScope};
use crate::error::CordisError;
use crate::fiber::{spawn_plugin, Fiber, FiberCell};
use crate::inject::Inject;
use crate::kernel::{KernelState, LocalSpawner};
use crate::logger::{LogSink, Logger};
use crate::plugin::{InjectPlugin, Plugin};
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

/// 作用域覆盖链的一层：名字 → 标签。
pub(crate) struct ScopeOverlay {
    name: ServiceName,
    label: Label,
    parent: Option<Rc<ScopeOverlay>>,
}

/// intercept 覆盖链的一层：名字 → 配置值。
pub(crate) struct InterceptOverlay {
    name: ServiceName,
    value: InterceptValue,
    parent: Option<Rc<InterceptOverlay>>,
}

/// Context 节点（不可变，写时复制）。`id` 只用于诊断，不参与等价判断。
pub(crate) struct ContextNode {
    pub(crate) id: u64,
    pub(crate) parent: Option<Rc<ContextNode>>,
    pub(crate) fiber: Rc<FiberCell>,
    pub(crate) scope: Option<Rc<ScopeOverlay>>,
    pub(crate) intercept: Option<Rc<InterceptOverlay>>,
    pub(crate) kernel: Rc<KernelState>,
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
    /// 的强环断在 `kernel → spawner` 这一条上（见 PR §4 的所有权模型）。
    pub fn root_with_spawner(spawner: Rc<dyn LocalSpawner>) -> Context {
        // 内核只持 `Weak`：宿主 / 测试要自己留着这个 `Rc`，执行器在就等于执行器被丢了。
        Self::build_root(Some(Rc::downgrade(&spawner)))
    }

    fn build_root(spawner: Option<Weak<dyn LocalSpawner>>) -> Context {
        let kernel = KernelState::new(spawner);
        let root_ctx_id = kernel.next_ctx_id();
        let root_fiber_ctx_id = kernel.next_ctx_id();
        let node: Rc<ContextNode> = Rc::new_cyclic(|weak| {
            let cell = FiberCell::new_root(kernel.clone(), weak.clone(), root_fiber_ctx_id);
            ContextNode {
                id: root_ctx_id,
                parent: None,
                fiber: cell,
                scope: None,
                intercept: None,
                kernel: kernel.clone(),
            }
        });
        Context { node }
    }

    /// 由部件重组一个节点（`Fiber::ctx` 用）。
    pub(crate) fn from_parts(
        id: u64,
        parent: Option<Rc<ContextNode>>,
        fiber: Rc<FiberCell>,
        scope: Option<Rc<ScopeOverlay>>,
        intercept: Option<Rc<InterceptOverlay>>,
        kernel: Rc<KernelState>,
    ) -> Context {
        Context {
            node: Rc::new(ContextNode {
                id,
                parent,
                fiber,
                scope,
                intercept,
                kernel,
            }),
        }
    }

    fn child(
        &self,
        scope: Option<Rc<ScopeOverlay>>,
        intercept: Option<Rc<InterceptOverlay>>,
    ) -> Context {
        let scope = scope.or_else(|| self.node.scope.clone());
        let intercept = intercept.or_else(|| self.node.intercept.clone());
        Context {
            node: Rc::new(ContextNode {
                id: self.node.kernel.next_ctx_id(),
                parent: Some(self.node.clone()),
                fiber: self.node.fiber.clone(),
                scope,
                intercept,
                kernel: self.node.kernel.clone(),
            }),
        }
    }

    /// 子上下文：同一 fiber、同一作用域覆盖链，不改父（K1）。
    pub fn extend(&self) -> Context {
        self.child(None, None)
    }

    /// 只改一个名字的隔离标签（K2）；`label` 不给就新分配。不改父。
    pub fn isolate(&self, name: ServiceName, label: Option<Label>) -> Context {
        let label = label.unwrap_or_else(|| self.node.kernel.next_label());
        let overlay = Rc::new(ScopeOverlay {
            name,
            label,
            parent: self.node.scope.clone(),
        });
        self.child(Some(overlay), None)
    }

    /// 只加一个名字的 intercept 层（K12）。不改父。
    pub fn intercept(&self, name: ServiceName, cfg: InterceptValue) -> Context {
        let overlay = Rc::new(InterceptOverlay {
            name,
            value: cfg,
            parent: self.node.intercept.clone(),
        });
        self.child(None, Some(overlay))
    }

    /// 节点序号（诊断用，不参与任何等价判断）。
    pub fn id(&self) -> u64 {
        self.node.id
    }

    /// 父上下文；根为 `None`。
    pub fn parent(&self) -> Option<Context> {
        self.node
            .parent
            .clone()
            .map(|parent| Context { node: parent })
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

    /// 某服务名在本上下文上的隔离标签（查不到就是 `None`：不回落到父作用域的已注入视图，K2）。
    pub fn scope_label(&self, name: &str) -> Option<Label> {
        let mut cursor = self.node.scope.clone();
        while let Some(overlay) = cursor {
            if &*overlay.name == name {
                return Some(overlay.label);
            }
            cursor = overlay.parent.clone();
        }
        None
    }

    /// 某服务的 intercept 层，按合并顺序给出（K12）：注入处元数据最低，随后祖先层（离根近的在前）。
    ///
    /// 合并本身由服务自己的合并函数做（服务表在下一张卡）：**顺序即优先级，不按名字覆盖**。
    pub fn intercept_layers(
        &self,
        name: &str,
        injected: Option<InterceptValue>,
    ) -> Vec<InterceptValue> {
        let mut layers: Vec<InterceptValue> = Vec::new();
        let mut cursor = self.node.intercept.clone();
        while let Some(overlay) = cursor {
            if &*overlay.name == name {
                layers.push(overlay.value.clone());
            }
            cursor = overlay.parent.clone();
        }
        layers.reverse();
        if let Some(value) = injected {
            layers.insert(0, value);
        }
        layers
    }

    /// 日志门面（API-8）：四级 + 单个 sink（D-M1-08）。
    pub fn logger(&self, name: &str) -> Logger {
        Logger::new(
            Rc::from(name),
            self.node.fiber.uid(),
            self.node.kernel.clone(),
        )
    }

    /// 装日志 sink（M1 只有一个；宿主面在 `cordis-runtime` 卡接上）。
    pub fn install_log_sink(&self, sink: Rc<dyn LogSink>) {
        *self.node.kernel.log_sink.borrow_mut() = Some(sink);
    }

    /// 注册一个同步 effect（API-4；K5、K6）。失败时逆序回滚已收集的清理并把错误上抛。
    ///
    /// **清理闭包不要强持自己的 `Context` / `Fiber`**（克隆的 `Context` 或 `Fiber` 句柄）：清理归 fiber 的 effect 树拥有，闭包再强持回来就是
    /// `fiber → effect → disposer → 闭包 → fiber` 的强环，句柄丢光也不释放（评审 X6，本卡只写在文档里、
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
    /// （M1；与 §7.1 示意的 `-> Disposer` 不同，见 PR §4）。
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
