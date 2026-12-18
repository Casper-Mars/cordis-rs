# 05 卡 1（上）：内核六件、Context 树、Effect 与日志

> 这一章开始读真代码。M1 卡 1 的活是：**把 Cordis V4 的对象模型用 Rust 重写到位**——Context 树、
> Fiber 六态、Effect 与 inject、Plugin 与 Config、错误模型、日志门面。
> 本章讲前半：内核到底由哪几件东西组成、Context 为什么要长成一棵树、Effect 为什么能保证
> 「注册了就一定清得掉」。Fiber 六态与 Plugin / inject 在 [06 章](06-card1-fiber-and-plugin.md)。

## 5.1 卡 1 解决什么问题

M1 的目标是「把 Cordis V4 的内核语义用 Rust 重写到位」。卡 1 是地基：**先定义清楚内核里有
哪几种对象，它们彼此怎么管**。这一张卡不碰服务表（卡 3）、不碰事件派发（卡 2）、不碰执行器
（卡 4），只做对象模型与最基础的语义。

卡 1 的验收面（出自 `docs/plans/m1-tasks.md` §1 第 1 行）：
API-1（Context 树）、API-3（Plugin）、API-4（Effect）、API-6（Fiber）、API-7（Config）、
API-8（Logger 门面）、API-17（错误），对应 parity 的 K1–K7、K12、K13（门面）、K16。
行为基线条目是 T-LIFE-01–06、10 与 S-STATE / S-SCOPE / S-REENTRANT / S-FAIL 各组。

> 读代码前先把三种编号认下来：**API-n** 是 `docs/embedding-contract.md` 里的「库 API 最小契约」
> 条目；**K1–K16** 是 `docs/parity.md` 的能力账本条目（对着 JS 版 Cordis 逐项说「必须 / 可改形态 /
> 不要」）；**D-M1-nn** 是设计文档 §7.4 的「实现层决定」（每条都写了「为什么这么定」）。
> 代码注释里会反复出现它们，看到就按这三个索引去查。

## 5.2 内核六件

先把全局图贴出来。**Cordis 的内核只有这几类对象**（设计 §6.1 有同样的图）：

| 件 | 一句话 | 落点 | 你会在哪一章细读 |
| --- | --- | --- | --- |
| **Context** | 「你现在站在哪儿」：属于哪个 fiber、带着哪些作用域覆写 | `crates/cordis-core/src/context.rs:95` | 本章 5.3–5.4 |
| **Fiber** | 一次插件激活的运行时身份（六态、依赖、effect 列表） | `crates/cordis-core/src/fiber.rs:1094`（句柄）/ `:118`（内部 `FiberCell`） | 第 06 章 |
| **Effect** | 「注册了就负责撤销」的登记；产物是 `Disposer` | `crates/cordis-core/src/effect.rs:307`（节点）/ `:36`（句柄） | 本章 5.5–5.6 |
| **Plugin + inject** | 插件是什么形状（`trait Plugin`）、它声明要哪些服务 | `crates/cordis-core/src/plugin.rs:19`、`inject.rs:10` | 第 06 章 |
| **ServiceRegistry** | 服务表：名字 / 隔离标签 → 服务实现 | `crates/cordis-core/src/service.rs:225` | 第 08 章 |
| **EventBus** | 事件总线：事件名 → 一组 hook | `crates/cordis-core/src/event.rs:453` | 第 07 章 |

六件以外还有两个「不是对象、但是语义」的东西：

- **KernelState**（`crates/cordis-core/src/kernel.rs:63`）：每个根上下文唯一的一份内核状态，
  装着上面那些表 + 一堆编号分配器（`next_fiber_uid` 等）与「执行器接缝」。
- **Logger 门面**（`crates/cordis-core/src/logger.rs:64`）：四级日志 + 一个 sink。

读代码时你会发现一件有趣的事：**所有状态都用 `Rc` / `RefCell` 存，整个内核 `!Send、单线程**。
这是 M1 最重要的一条设计不变式（`AGENTS.md` §4 第 1 条）：要并行就多开几个 Runtime，
不把内核改成共享并发。所以你在代码里看不到 `Mutex`、看不到 `Arc`（除了 tokio 相关的极少数
地方）。

## 5.3 Context：一张不可改的「身份证」

`Context` 定义在 `crates/cordis-core/src/context.rs:94-97`：

```rust
// 只是片段：crates/cordis-core/src/context.rs:94-97
#[derive(Clone)]
pub struct Context {
    pub(crate) node: Rc<ContextNode>,
}
```

就一个字段。`node` 是内部节点（`context.rs:84`），字段如下：

| 字段 | 类型 | 是什么 |
| --- | --- | --- |
| `id` | `u64` | 节点序号，**只用于诊断**，不参与任何「两个 Context 等不等价」的判断 |
| `parent` | `Option<Rc<ContextNode>>` | 父节点（根没有） |
| `fiber` | `Rc<FiberCell>` | 这个 Context 属于哪个 fiber——**事件与 effect 的归属，本质就是「归它的 fiber」** |
| `scope` | `Option<Rc<ScopeOverlay>>` | 隔离标签的覆盖链（5.4 节） |
| `intercept` | `Option<Rc<InterceptOverlay>>` | intercept 配置的覆盖链（5.4 节） |
| `kernel` | `Rc<KernelState>` | 背后那份内核状态 |

两个重要的读法：

1. **Context 是「写时复制」的不可变节点**。它没有任何 `set_*` 方法——你不能改一个 Context。
   所谓「给子上下文加一层设置」都是**造一个新节点**（`context.rs:175-192` 的 `child`）。
2. **它很便宜**。`Context` 是 `Clone` 的，克隆只是 `Rc` 多一张票；把它传来传去的开销几乎为零。
   插件的 `apply` 拿到的就是它（`crates/cordis-core/src/plugin.rs:32-36`）。

### 三个构造入口（API-1）

| 方法 | 在哪 | 干什么 | 例子 |
| --- | --- | --- | --- |
| `Context::root()` | `context.rs:119` | 造根上下文（**不带执行器**） | 测试与 doc 例子都这么造 |
| `Context::root_with_spawner(spawner)` | `context.rs:131` | 造根上下文并注入执行器 | 第 09 章的 `Runtime` 用它 |
| `extend()` | `context.rs:195` | 同 fiber、同覆盖链的新子节点 | 「换个身份用同一个作用域」 |
| `isolate(name, label)` | `context.rs:200` | 只给**一个服务名**换隔离标签 | 让这个子树看到另一份「同名服务」 |
| `intercept(name, cfg)` | `context.rs:211` | 只给**一个服务名**加一层 intercept 配置 | 给这个子树换个配置 |

> 卡片上写的「Context 树与为什么（extend / isolate / intercept）」就是这里：三个入口都只
> **造子节点**，绝不改父（`context.rs:3-5` 的模块注释叫它「K1 边界」）。

## 5.4 为什么 Context 要成树

一句话：**让「同一个服务名，在不同的子树里可以是不同的东西」，而不需要改任何人的代码。**

举个具体的需求：一个插件树里有两块功能，它们都想要一个叫 `"logger"` 的服务，但一块想要
「写到文件」、另一块想要「打到终端」。如果服务表是一张全局平表，你只能二选一。Cordis 的办法
是给「**名字 → 标签**」加一层覆盖链：

- 根作用域表（`ServiceRegistry.root_labels`，`service.rs:227`）：每个服务名有一个默认标签。
- `ctx.isolate("logger", None)` 给这个名字**新分配一个标签**，只在这个子树里生效。

这样「`"logger"` 在这个子树里解析到哪个标签」是要**沿着树往上找**的：

```rust
// 只是片段：crates/cordis-core/src/context.rs:66-74（resolve_label）
pub(crate) fn resolve_label(
    scope: Option<&Rc<ScopeOverlay>>,
    services: &ServiceRegistry,
    name: &str,
) -> Option<Label> {
    scope
        .and_then(|overlay| overlay.lookup(name))   // 先沿覆盖链往上找，最近的一层赢
        .or_else(|| services.root_label(name))       // 查不到再回落根作用域表
}
```

**这条解析顺序是「K2」的全部含义**：查得到用最近的，查不到才回落根表；而回落**只落在标签表
上**，不会「继承父作用域里已经注入进来的那个视图」（`context.rs:254-260` 的注释专门写了）。
换个说法：**隔离边界是一堵墙，不是一个滤镜**。

一个可直接跑的例子（仓库的文档测试，`crates/cordis-core/src/lib.rs:63-75`，`cargo test` 会真跑）：

```rust
use cordis_core::Context;

let root = Context::root();
let scoped = root.isolate("metrics".into(), None);

// isolate 只造子节点，父上下文永不被改写（K1）
assert!(scoped.scope_label("metrics").is_some());
assert!(root.scope_label("metrics").is_none());

// 日志门面：四级 + 单个 sink（M1）
root.logger("demo").info("hello");
```

（**可直接运行**：这段在 `lib.rs` 的模块注释里，属于**文档测试**——`cargo test` 会整段跑它；它不是
独立程序（没有 `fn main`、还用到 crate 依赖），别单独抄进 `src/main.rs`。）

读法：`root.isolate("metrics".into(), None)` 返回一个**新** Context；`scoped` 上查
`"metrics"` 有标签，`root` 上查不到。注意 `label` 传 `None` 让内核自己分配一个（`context.rs:201`）。

### intercept：又一个「只加一层」

`intercept(name, cfg)` 只给**一个名字**加一层配置值（`InterceptValue = Rc<dyn Any>`，
`context.rs:43`）。它的合并规则和 isolate 不一样：**「顺序即优先级」，不按名字覆盖**。

```rust
// 只是片段：crates/cordis-core/src/context.rs:265-283（intercept_layers）
pub fn intercept_layers(
    &self,
    name: &str,
    injected: Option<InterceptValue>,
) -> Vec<InterceptValue> {
    let mut layers: Vec<InterceptValue> = Vec::new();
    let mut cursor = self.node.intercept.clone();
    while let Some(overlay) = cursor {          // 从自己往上走
        if &*overlay.name == name {
            layers.push(overlay.value.clone());
        }
        cursor = overlay.parent.clone();
    }
    layers.reverse();                            // 反过来：离根近的在前
    if let Some(value) = injected {
        layers.insert(0, value);                 // 注入处给的元数据优先级最低
    }
    layers
}
```

排序是「注入处元数据 → 离根近的祖先层 → … → 最近的（自己）」。至于这些层怎么合成一个值，
**内核不管**：它只负责排优先级，合并函数归服务自己（`context.rs:264` 的注释：
「合并本身由服务自己的合并函数做」）。这一条在 M1 里只是把接口搭好，真正用它的是后续的
配置卡（K12 的 M1 部分）。

> 读到这你可能问：intercept 有什么用？典型用法是「同一个服务、同一份实现，给这个子树换个
> 参数」。M1 只搭了层与顺序的框架，没有消费者；你把「能取出一串按优先级排好的配置层」记住就行。

## 5.5 Effect：注册了就一定清得掉

Effect 是这套内核里**机制最讲究**的一件。先给白话：

> 一个插件干活时会「占用」一些东西：提供一个服务、挂一个事件监听、挂一个定时器、启动一个
> 子插件。这些都是**要还的**。Effect 就是「还」这件事的登记：你注册一条 effect，同时交一个
> **清理函数**（`Disposer`）；将来 fiber 卸载时，内核按登记的反序把它们全清掉。

对应的 API 是 `Context::effect`（`context.rs:378`）与 `Context::effect_async`（`context.rs:394`）：

```rust
// 只是片段：签名出自 crates/cordis-core/src/context.rs:378-383
pub fn effect<F>(&self, label: &str, init: F) -> Result<Disposer, CordisError>
where
    F: FnOnce(&EffectScope) -> Result<Disposer, CordisError>,
```

读法：你给一个 `label`（诊断用）和一个 `init` 函数；`init` 在作用域里做完「申请资源」的事，
然后**交回一个 `Disposer`**（怎么撤销）。注册本身可能失败（返回 `Result`）——为什么必须返回
错误而不是「总是成功」？看 5.5.3 的「注册门」。

实际用法（仓库文档测试 `lib.rs:83-124` 里 `Greeter` 的 `apply`，这里截了函数体，行号 98-103）：

```rust
// 只是片段：crates/cordis-core/src/lib.rs:98-103
fn apply(self: Rc<Self>, ctx: Context, _config: Value) -> LocalBoxFuture<'static, Result<(), CordisError>> {
    Box::pin(async move {
        ctx.effect("greet", |_scope| Ok(Disposer::noop()))?;
        Ok(())
    })
}
```

`Disposer::noop()` 是「不用清什么」的占位（`effect.rs:74`）。真实的清理长这样（hello 示例，
`crates/cordis-runtime/examples/hello.rs:152-156`）：

```rust
// 只是片段：crates/cordis-runtime/examples/hello.rs:151-156
let cleanup_logger = logger.clone();
ctx.effect("hello/transcript", move |_scope| {
    Ok(Disposer::from_fn(move || {
        cleanup_logger.info("effect hello/transcript cleaned");
    }))
})?;
```

### 5.5.1 先入表、后跑 setup（为什么）

顺序很反直觉：**effect 的节点先进归属列表，然后才跑你的 `init`**。为的是「重入的卸载」。

设想：`init` 还没跑完，另一个等待点（比如 fiber 的卸载）已经开始清理这个 fiber 的 effect 了。
如果节点还没在表里，卸载就看不到它——它会**永远等不到**这条 effect 的清理完成。
所以先把节点入表、再跑 setup（`effect.rs:1-7` 的模块注释，第 1 条）。用例：
`crates/cordis-core/tests/effect_lifecycle.rs` 的 T-LIFE-01、T-LIFE-10。

### 5.5.2 生命周期与 LIFO

卸载的顺序是「**注册序的反序**」（LIFO）。在 `run_unload` 里能看到（`fiber.rs:924-949`）：

```rust
// 只是片段：crates/cordis-core/src/fiber.rs:940-948
let effects: Vec<Rc<EffectNode>> = std::mem::take(&mut *cell.effects.borrow_mut());
let pending: Vec<Rc<EffectNode>> = std::mem::take(&mut *cell.pending_cleanups.borrow_mut());
effects
    .into_iter()
    .rev()                                   // ← 逆序：后注册的先清
    .chain(pending)
    .map(|node| Box::pin(EffectCleanupWait { node }) as LocalBoxFuture<'static, ()>)
    .collect()
```

注意 `mem::take`：把列表**取空**（用空列表替换原字段），这样清理过程里再发生注册/摘下不会打架。

单个 effect 内部也有次序（设计层决定 D-M1-11）：**先按逆注册序清子 effect，最后跑自己的
`disposer`**。看 `effect.rs:567-612` 的 `trigger_effect_cleanup`：

```rust
// 只是片段：crates/cordis-core/src/effect.rs:585-609
let future: LocalBoxFuture<'static, ()> = Box::pin(async move {
    // 1) 等 setup 屏障
    let setup_signal = ...;
    setup_signal.wait().await;
    // 2) 逆序清子 effect
    for child in children.into_iter().rev() {
        EffectCleanupWait { node: child }.await;
    }
    // 3) 自己的 disposer
    if let Some(disposer) = own {
        disposer.dispose().await;
    }
});
```

「先清子、再清自己」保证**用完了再拆**。这就是 hello 示例里那句注释的意思：
「清理 effect 先注册，卸载时按 LIFO 它**最后**跑（那时服务与监听都已经退了）」
（`hello.rs:132`）。

### 5.5.3 注册门：卸载期不许再注册

`FiberCell::assert_can_register_effect`（`fiber.rs:288-296`）是注册门：

```rust
// 只是片段：crates/cordis-core/src/fiber.rs:288-296
pub(crate) fn assert_can_register_effect(&self) -> Result<(), CordisError> {
    if self.uid.get().is_none() {
        return Err(inactive_effect("fiber is disposed"));
    }
    if self.state() == FiberState::Unloading {
        return Err(inactive_effect("fiber is unloading"));
    }
    Ok(())
}
```

「门」的意思是：**正在卸载的 fiber 不许再挂新东西**，否则你刚挂上就要被清掉（而且卸载已经不
跑回头路）。拒绝必须让调用方看得见，所以 `ctx.effect` 返回 `Result`——这也是
`effect_async` 的返回类型跟设计示意不同（`Result<Disposer, CordisError>`，设计决定 D-M1-10）
的原因。

有一个反直觉但建议你记住的结论（设计 §6.5 的「重入语义」）：**在 disposer 里再注册 effect
必然失败**，因为那一刻 fiber 的状态已经是 `Unloading`。仓库没有为此加额外判断——门已经挡住了。

### 5.5.4 Disposer 只跑一次

`Disposer`（`effect.rs:36`）内部是一个三态状态机（`effect.rs:51-55`）：

```rust
// 只是片段：crates/cordis-core/src/effect.rs:51-55（注释是本文加的）
enum DisposerState {
    Live,                     // 还没清过
    Running(Rc<Signal<()>>),  // 正在清：别人来了就等这个信号
    Done,                     // 清完了
}
```

调 `dispose()`（`effect.rs:104`）：第一次把状态从 `Live` 变 `Running` 并把清理跑起来；
第二次调用拿到的是**同一次清理**的结果（join 同一个信号），**不会跑第二遍**。
用例：`crates/cordis-core/tests/effect_lifecycle.rs` 的 T-LIFE-04（名字里就有
`public_disposer_runs_once`）。

还有一个容易混的点：**丢掉 `Disposer` 不会撤销**。`Disposer` 没有实现 `Drop`
（hello 示例 `hello.rs:158-160` 的注释专门说明），所以「不调用它」=「不管它」，清理会在
fiber 卸载时照常发生。想现在就撤，就调 `d.dispose().await`。

### 5.5.5 失败回滚

setup 失败（返回 `Err` 或者 **panic**）时要回滚已收集的东西。同步版在
`register_effect_sync`（`effect.rs:684-733`）里就地做：

```rust
// 只是片段：crates/cordis-core/src/effect.rs:725-731（去掉原文第 727 行那条注释、补了行内注释）
Err(error) => {
    node.finish_setup(SetupState::Failed);
    detach_effect(ctx, &node);                 // 从归属列表摘掉
    rollback_effect(&node, &cell);             // 逆序回滚已收集的清理
    Err(error)
}
```

`rollback_effect`（`effect.rs:806`）先触发清理、就地跑一次；如果里面有异步清理没跑完，
就登记到 `pending_cleanups` 让 fiber 卸载时 join 它（不会「悄悄漏掉一条异步清理」）。

异步 setup 的失败路径在 `effect.rs:773-788`：回滚 + 写一条 `logger.error`，**但不改 fiber
状态**（一条 effect 的 setup 失败不等于整个插件失败）。

> panic 的收口到处都一样：`catch_unwind` 把 unwind 变成「失败」，记一条 `plugin.panicked`。
> 你在 `effect.rs`、`event.rs`、`kernel.rs` 都会看到 `catch_unwind(AssertUnwindSafe(...))`
> 和旁边那段「为什么 AssertUnwindSafe 可靠」的注释——那是这个仓库的固定写法。

### 5.5.6 显式嵌套：EffectScope

「子 effect」不是靠动态作用域隐式叠的（Rust 也没有），而是**显式给一个 `EffectScope`**
（设计决定 D-M1-05）。`init` 收到的 `&EffectScope` 就是那个作用域（`effect.rs:396`），
它自己有 `effect` / `effect_async` 方法（`effect.rs:423`、`:436`），注册的子 effect 归父 effect 拥有。

诊断树用 `Fiber::effects()`（`fiber.rs:1170`）看：返回一串 `EffectSnapshot`（`effect.rs:465`），
每项有 `id` / `label` / `parent` / `children`。

## 5.6 日志门面（API-8）

M1 的日志非常克制：**四级 + 一个 sink**（设计决定 D-M1-08）。

- `ctx.logger(name)`（`context.rs:354`）造一个 `Logger`（`logger.rs:64`）。
- 四级方法：`error` / `warn` / `info` / `debug`（`logger.rs:95-112`），还有一个按级别写的 `log`。
- 每条记录是 `LogRecord`（`logger.rs:40-54`）：`ts_millis` / `level` / `name` / `message` /
  `fiber_uid` / `error_code` 六个公开字段。
- `install_log_sink(sink)`（`context.rs:363`）装宿主的 sink（`trait LogSink`，`logger.rs:57`），
  M1 只有一个，再装就换掉。

两个细节值得注意：

1. **门面自己不按级别过滤**（`logger.rs:1-4` 的注释）。过滤在 `cordis-runtime` 装进去的那层
   sink 上（`crates/cordis-runtime/src/log.rs:63` 的 `threshold_sink`），用的是
   `RuntimeConfig.log_level`（`crates/cordis-runtime/src/config.rs:26`）。
   **所以 core 里 debug 也会真的走到 sink。**
2. **sink 失败只丢这一条**：`Logger::emit`（`logger.rs:129-146`）用 `catch_unwind` 包住
   `sink.log(&record)`，panic 被吃掉，内核不受影响。

想自己看一条日志走到 sink，最省事是读 hello 示例的 `RecordingSink`
（`crates/cordis-runtime/examples/hello.rs:197`）与它的断言
（`crates/cordis-runtime/tests/hello.rs`，第 10 章）。

## 5.7 错误模型与「失败隔离」

错误模型在 [02 章 2.6](02-rust-basics.md) 讲过：`ErrorCode`（机读）+ `CordisError`（人读）。
这里补一条它在架构上的用处：**失败隔离要能看见**。

内核里所有「失败路径」都做两件事（设计 §8.4 的异常路径表）：

1. 记一条日志（`Logger::log_error_code`，`logger.rs:120`，带 `error_code` 字段）。
2. 让状态变化可观察（发 `internal/status`，在第 07 章讲）。

这就是为什么 `LogRecord` 上有 `error_code` 这个字段，以及为什么 fiber 的失败路径会打
`logger.error` 而不是 `println!`——内核不打印，它把可观察性交给宿主装的 sink。

## 5.8 动手练

1. 打开 `crates/cordis-core/src/context.rs`，只看三个构造入口（`extend` / `isolate` /
   `intercept`，195–218 行）。用一句话回答：为什么它们都不会改到父上下文？
2. 在 `crates/cordis-core/src/effect.rs` 里找 `DisposerState` 的三态与 `start()`（`:164-204`），
   说出「第二次调 `dispose()` 为什么不会重跑清理」。
3. 跑 `grep -rn "assert_can_register_effect" crates/cordis-core/src`，看注册门被哪几处调用。
4. 读 `crates/cordis-core/tests/effect_lifecycle.rs:190` 那条 `t_life_04` 用例，
   找出它怎么证明「Disposer 只跑一次」。

## 5.9 小结

- 内核六件：Context / Fiber / Effect / Plugin+inject / ServiceRegistry / EventBus；外加
  KernelState（状态与编号）与 Logger 门面。**全部 `Rc` / `RefCell`、单线程。**
- `Context` 是 `Rc<ContextNode>` 的薄壳，**不可变**；`extend` / `isolate` / `intercept` 都只造子节点（K1）。
- 作用域查询「最近一层赢、查不到回落根表」，且隔离边界不回退（K2）。
- `intercept` 的层按「注入处 → 离根近 → 自己」排优先级，合并函数归服务自己（K12）。
- Effect：先入表后 setup、LIFO、注册门拒绝卸载期注册、setup 失败回滚、`Disposer` 只跑一次。
- Logger：四级 + 单个 sink；门面不过滤，阈值在 runtime 那层；sink 失败只丢一条。

下一章：[06 卡 1（下）：inject、Plugin、Fiber 六态](06-card1-fiber-and-plugin.md)。
