# 06 卡 1（下）：inject、Plugin、Fiber 六态

> 这一章讲卡 1 的后半：插件是什么形状（`Plugin` / `Config`）、它怎么声明依赖（`inject`）、
> 以及最重要的那件——**Fiber 的六态与转移**（`epoch` / `committed` / `restart` / `update` / `dispose`）。
> 读完你能回答：凭什么说「插件激活失败要调 `update()` 才能恢复」？凭什么说「依赖一撤，
> 依赖方自己会卸载」？

## 6.1 inject：先把「我要什么」说出来

`Inject`（`crates/cordis-core/src/inject.rs:10`）就是一个名字列表：

```rust
// 只是片段：crates/cordis-core/src/inject.rs:9-12
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Inject {
    names: Vec<Rc<str>>,
}
```

API 很小，读一遍就够：

| 方法 | 在哪 | 干什么 |
| --- | --- | --- |
| `Inject::none()` | `inject.rs:16` | 空声明（没有依赖，直接就绪） |
| `Inject::of(&["a", "b"])` | `inject.rs:21` | 按名字列表造；**同名只留第一条** |
| `push(&mut self, name)` | `inject.rs:30` | 追加一个（已存在就不加） |
| `.with(name)` | `inject.rs:38` | 链式追加 |
| `names()` | `inject.rs:46` | 返回名字的迭代器（声明序） |
| `contains(name)` | `inject.rs:51` | 是否声明了某个服务 |
| `is_empty()` | `inject.rs:56` | 有没有依赖 |

依赖声明的作用只有一句：**缺一个依赖，这个 fiber 就停在 `Pending`，一个都不缺才去激活**。
判断在 `FiberCell::compute_epoch`（`fiber.rs:419-435`）里：遍历自己声明的名字，每个名字都要
解析到一个「提供方 Active 且可用」的实现，否则整个 epoch 就是 `Inactive`。

`Inject` 还有一条「接线」值得知道：**依赖可以在 `internal/plugin` 事件里被追加**
（`Fiber::add_inject`，`fiber.rs:1145`）。所以「注册期追加的依赖也会进本轮解析」
（用例 T-LIFE-07，见 `crates/cordis-core/tests/plugin_events.rs:50`）。M1 里跑通它的是
`add_inject` 那几行 + epoch 重算，不需要「重挂整个 fiber」的额外机制。

## 6.2 Plugin 与插件身份

`Plugin`（`crates/cordis-core/src/plugin.rs:19-37`，第 03 章已经见过）要求三件事：

```rust
// 只是片段：crates/cordis-core/src/plugin.rs:19-37（注释按本文口吻改写）
pub trait Plugin: Sized + 'static {
    type Config: Config;                                   // 见 6.3
    fn name(&self) -> &str;                                // 插件名
    fn inject(&self) -> Inject { Inject::none() }           // 默认：没有依赖
    fn apply(
        self: Rc<Self>,
        ctx: Context,
        config: Self::Config,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>>;  // 激活：异步
}
```

**插件身份 = 类型 + 名字**。落点是 `kernel.rs:34` 的类型别名：

```rust
// 只是片段：crates/cordis-core/src/kernel.rs:34
pub(crate) type PluginKey = (std::any::TypeId, Rc<str>);
```

`TypeId::of::<P>()` 是「这个 Rust 类型」的身份。所以「同一个插件装两次」与「两个不同插件同名」
是两种不同的东西：前者共用同一条**运行记录**（`PluginRuntime`，`fiber.rs:68`），后者不共用。
运行记录里存的是名字与挂在它下面的 fiber 弱引用列表（`fiber.rs:68-100`），这样「服务通知要
遍历某个插件下的所有 fiber」时能找到它们（`kernel.rs:207-229` 的 `notify_service`）。

`ctx.plugin(plugin, config)`（`context.rs:407`）怎么落到 fiber，看 6.10。


### 一个可直接跑的插件例子

下面这段是 `crates/cordis-core/src/lib.rs:83-124` 的文档测试（`cargo test -p cordis-core` 会真的跑它）。
它把这一章要讲的东西都用上了：`Plugin` 三件套（`name` / `inject` / `apply`）、`ctx.effect`，
以及「插件装下去只是排好一轮转移，得有人驱动」（第 04 章那个 `block_on`）。

```rust
use cordis_core::{
    Config, Context, CordisError, Disposer, FiberState, Inject, LocalBoxFuture, Plugin,
};
use serde_json::Value;
use std::rc::Rc;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll, Wake, Waker};

struct Greeter;

impl Plugin for Greeter {
    type Config = Value;
    fn name(&self) -> &str { "greeter" }
    fn inject(&self) -> Inject { Inject::none() }
    fn apply(self: Rc<Self>, ctx: Context, _config: Value) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            ctx.effect("greet", |_scope| Ok(Disposer::noop()))?;
            Ok(())
        })
    }
}

fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    struct Noop;
    impl Wake for Noop { fn wake(self: Arc<Self>) {} }
    let waker: Waker = Arc::new(Noop).into();
    let mut cx = TaskContext::from_waker(&waker);
    let mut fut = Box::pin(fut);
    for _ in 0..10_000 {
        if let Poll::Ready(value) = fut.as_mut().poll(&mut cx) { return value; }
    }
    panic!("block_on: 未来在 10000 次轮询内没有完成");
}

let root = Context::root();
let fiber = root.plugin(Greeter, Value::Null).unwrap();
assert!(block_on(fiber.await_settled()).is_ok());
assert_eq!(fiber.state(), FiberState::Active);
assert_eq!(fiber.effects().len(), 1);
```

（**可直接运行**：仓库的文档测试会跑它；这里为节省篇幅删掉了原文里的注释。）

读法：`root.plugin(Greeter, Value::Null)` 返回 `Fiber` 句柄并排好一轮转移；
`block_on(fiber.await_settled())` 里的 `block_on` 就是「谁在驱动」的那个驱动者（没有执行器的
时候，等待方自己驱动）；收敛之后状态是 `Active`、effect 诊断树里 1 条。注意 `Greeter` 的
`inject` 是 `Inject::none()`（没有依赖，所以直接就绪）——等 `inject` 里有了依赖，就轮到 6.6
的 `epoch` 说话了。

## 6.3 Config：M1 只要「校验一次」

`Config`（`crates/cordis-core/src/config.rs:10`）就两个方法：

```rust
// 只是片段：crates/cordis-core/src/config.rs:10-25
pub trait Config: Sized + Clone + 'static {
    fn validate(raw: &Value) -> Result<Self, ConfigError>;
    fn to_raw(&self) -> Value { Value::Null }   // 默认：导不出原文
}
```

两个方法各对应设计里的一个字段（§6.4）：

- `validate`：把**配置原文**（`serde_json::Value`，就是 JSON 值）校验并变成类型化的配置。
  不合法就返回 `ConfigError`，调用方用 `?` 转成 `CordisError`（码 `config.invalid`）。
- `to_raw`：把类型化配置导回原文，写到 `Fiber::config_effective`（设计决定 D-M1-13）。

M1 只做到「激活时校验一次」（`config.rs:1` 的模块注释）：schema、惰性求值、volatile 都是
M2。`serde_json::Value` 自己也实现了 `Config`（`config.rs:28`），所以最简单的一类插件
`type Config = Value;` 直接照收原文（hello 示例就是这么写的）。

顺带一提 `Config: Clone` 的理由（`config.rs:9` 的注释）：同一 fiber 每次激活都要把配置交给
`apply`（`restart()` 和依赖收敛会重跑），所以要能复制。

## 6.4 Fiber：一个句柄，一个状态机

`Fiber`（`crates/cordis-core/src/fiber.rs:1094-1096`）是你手里的句柄：

```rust
// 只是片段：crates/cordis-core/src/fiber.rs:1093-1096
#[derive(Clone)]
pub struct Fiber {
    pub(crate) cell: Rc<FiberCell>,
}
```

真正的状态在 `FiberCell`（`fiber.rs:118-171`），字段很多，初读只需要认识这些：

| 字段 | 在哪 | 是什么 |
| --- | --- | --- |
| `uid: Cell<Option<u64>>` | `fiber.rs:119` | 身份。**`None` = 已 dispose** |
| `name` | `fiber.rs:122` | 名字（M1 就是插件名；根是 `"root"`） |
| `effects: RefCell<Vec<Rc<EffectNode>>>` | `fiber.rs:128` | 顶层 effect 列表（注册序） |
| `provisions` | `fiber.rs:134` | 这个 fiber 提供出去的服务实现 |
| `committed: RefCell<Option<HashMap<..>>>` | `fiber.rs:138` | **本轮激活占用的依赖**（6.7 节） |
| `inject: RefCell<Inject>` | `fiber.rs:139` | 依赖声明 |
| `revision` / `config_revision` | `fiber.rs:147-148` | 两个独立的轮次计数（6.6 节） |
| `epoch` / `applied_epoch` | `fiber.rs:149-150` | 「依赖是否就绪」的判定值 / 上一轮已经处理过的值 |
| `transient: Cell<Option<FiberState>>` | `fiber.rs:154` | 转移中态（`Loading` / `Unloading`） |
| `error: RefCell<Option<CordisError>>` | `fiber.rs:155` | 激活失败的原因 |
| `inertia` | `fiber.rs:157` | 当前在跑的那一轮转移的「信号」 |
| `effect_generation` | `fiber.rs:165` | 本代 effect 的代际（每次激活 +1） |

句柄上是读面与动作，都好认：

**读**：`state()`（`:1111`）、`error()`（`:1119`）、`uid()`（`:1124`）、`name()`（`:1132`）、
`inject()`（`:1137`）、`revision()`（`:1150`）、`config_revision()`（`:1155`）、
`config_raw()`（`:1160`）、`config_effective()`（`:1165`）、`effects()`（`:1170`）、`ctx()`（`:1180`）。

**动作**（都是异步的，要有人驱动——04 章）：

| 动作 | 在哪 | 干什么 | 会不会清 `error` |
| --- | --- | --- | --- |
| `await_settled()` | `:1210` | 等当前这一轮转移收敛；有错就重抛 | 不清 |
| `restart()` | `:1231` | `revision + 1` → 重算 epoch → 等收敛 | **不清**（K3 边界） |
| `update(config)` | `:1264` | 校验新配置 → 落字段 → `config_revision + 1` → 等收敛 | **唯一清 `error` 的入口**（K4 边界） |
| `dispose()` | `:1350` | 置 `uid = None` → 卸载 effect → 收敛到 `Disposed` | — |

## 6.5 六态与判定顺序

```rust
// 只是片段：crates/cordis-core/src/fiber.rs:40-55
pub enum FiberState {
    Pending,    // 依赖未就绪，等收敛
    Loading,    // 正在激活（含「已排队、还没被驱动」那一段）
    Active,     // 已激活
    Failed,     // 激活失败（只有 update() 能救）
    Unloading,  // 正在卸载（注册门关闭）
    Disposed,   // 已 dispose（uid 为 None，之后全拒）
}
```

**判定顺序不能换**（`fiber.rs:3-5` 的模块注释 + 设计 §6.4）：

1. `uid` 是 `None` → `Disposed`
2. 有 `error` → `Failed`
3. `epoch` 是 `Active` → `Active`
4. 否则 → `Pending`

代码就是 `derived_state`（`fiber.rs:318-329`），四行 if，顺序一目了然：

```rust
// 只是片段：crates/cordis-core/src/fiber.rs:318-329
fn derived_state(&self) -> FiberState {
    if self.uid.get().is_none() {
        return FiberState::Disposed;
    }
    if self.error.borrow().is_some() {
        return FiberState::Failed;
    }
    if self.epoch.borrow().is_active() {
        return FiberState::Active;
    }
    FiberState::Pending
}
```

**转移中态（`Loading` / `Unloading`）是「显式置」的**，不由上面的推导决定，而且**优先于
推导值**：`state()` 先看 `transient`，有值就用它（`fiber.rs:314-316`）。为什么要这样？

因为推导值会在转移的**半途**给出一个没真正发生过的状态：比如 epoch 已经就绪、但 `apply`
还没跑，推导会得到 `Active`——可实际上你还在激活中。所以 `schedule()` 排好轮次的时候
（`note_loading`，`fiber.rs:633`）就把 `Loading` 置上了（设计决定 D-M1-18）。

### 转移表（读源码时的地图）

| 从 | 到 | 什么时候 |
| --- | --- | --- |
| Pending | Loading | 依赖全就绪 + 排好一轮激活 |
| Loading | Active | `apply` 成功，且这一轮没被取代 |
| Loading | Failed | `apply` 返回 `Err` 或 panic |
| Loading | Unloading | `apply` 期间依赖变了（**被取代的激活**） |
| Active | Unloading | 依赖被撤 / 变成新的一轮 |
| Unloading | Pending / Loading | 清理完，按当时的 epoch 重算 |
| Failed | Loading | **只有 `update()` 清掉 error** 之后重算 |
| 任意 | Disposed | `dispose()` 把 `uid` 置 `None` |

更详细的版本在设计 §6.4 的表里；上面这张是你能在代码里逐条对上的简版。

## 6.6 epoch：这一轮「依赖是否就绪」的判定值

`epoch` 是一个小枚举（`fiber.rs:106-109`）：

```rust
// 只是片段：crates/cordis-core/src/fiber.rs:106-109
pub(crate) enum Epoch {
    Inactive,
    Active { revision: u64, deps: Vec<u64> },
}
```

算它的方法 `compute_epoch`（`fiber.rs:419-435`）：

- `revision` 是「`restart()` 调到第几轮」（`Fiber::restart` 会 +1）。
- `deps` 是「每个依赖现在解析到的实现 uid」。**实现换了一个，uid 就变**，于是 epoch 变
  ——这正是「服务被替换 → 依赖方整棵树重挂」的实现（设计 §8.2 第 4 条）。
- 任何一个依赖解析不到 → 整个 epoch 返回 `Inactive`。

为什么要算出一个「值」而不是一个 bool？因为 **`epoch` 变没变**是「要不要重挂」的唯一判据。
`needs_load`（`fiber.rs:710-714`）就两行：

```rust
// 只是片段：crates/cordis-core/src/fiber.rs:710-714
fn needs_load(&self, epoch: &Epoch) -> bool {
    epoch != &*self.applied_epoch.borrow()
        || (epoch.is_active()
            && self.config_revision.get() != self.applied_config_revision.get())
}
```

注意那个 `||`：**除了依赖变了，配置轮次变了也要重挂**。这就是设计决定 D-M1-12——把
`config_revision`（`update()` 递增）与 `epoch` 分开：

- `epoch` 管「依赖是否就绪且未变」；
- `config_revision` 管「配置被更新过」；
- `applied_epoch` 与 `applied_config_revision` 记「上一轮已经处理到哪儿」；
- 两者任一变化 → 重挂（`run_load` 里 `accept_activation` 把两者都记上，`fiber.rs:716-719`）。

为什么要分开？如果只有一个计数，Failed 的 fiber 上 `update()` 清 error 后 epoch 没变，就
不会重挂——救不回来（`fiber.rs:7-9` 的模块注释）。

## 6.7 committed：本轮占用的依赖

`committed` 是「**这一轮激活到底用了哪几个服务实现**」的记录。写它在
`commit_dependencies`（`fiber.rs:462-473`），放开它在 `release_committed`（`fiber.rs:476-483`）。

它的两个用处：

1. **提供方退役要等依赖方清完**。登记依赖方是在 `commit_dependencies` 里做的：
   `impl_.add_dependent(self)`（`service.rs:184`）。之后提供方退役时就等这批 `dependents`
   归零（`service.rs:376-393` 的 `retire_provision`）。
2. **依赖方自己的 teardown 期间还能读服务**。`Context::get` 查不到「提供方 Active 的实现」时，
   还会退一步看 `committed_impl`（`fiber.rs:486-493`）——只在这个标签上退（隔离不回退）。
   这就是为什么「卸载顺序」是「先等依赖方清完，再清提供方自己的 effect」。

> 白话说：**谁用了我的服务，我得等他用完再走**。`committed` 就是那份「用户名单」的存档。

## 6.8 转移怎么跑：一个 async 循环

一轮转移是一个 `async fn`：`drive_transitions`（`fiber.rs:727-782`）。它的结构是
「问下一步做什么 → 做 → 再问」：

```rust
// 只是片段：crates/cordis-core/src/fiber.rs:727-775 的骨架
async fn drive_transitions(weak: Weak<FiberCell>) {
    loop {
        let Some(cell) = weak.upgrade() else { return };
        let step = cell.next_step();
        drop(cell);                       // 强引用只在短作用域里用，不跨 await
        match step {
            Step::Settled => break,
            Step::Dispose => { run_unload(&weak).await; /* .. */ break; }
            Step::FailedCleanup { .. } => { run_unload(&weak).await; /* .. */ break; }
            Step::Deactivate => { run_unload(&weak).await; /* .. */ }
            Step::Activate { epoch, config_revision } => {
                run_unload(&weak).await;   // 先清上一代
                Self::run_load(&weak, epoch, config_revision).await;
            }
        }
    }
    // 收尾：清转移中态 → 报一个「真实落点」的状态
}
```

`next_step`（`fiber.rs:881-904`）的判定顺序也照六态来：

```rust
// 只是片段：crates/cordis-core/src/fiber.rs:881-904
fn next_step(&self) -> Step {
    if self.uid.get().is_none() && !self.is_root {
        return Step::Dispose;
    }
    let epoch = self.epoch.borrow().clone();
    let config_revision = self.config_revision.get();
    if self.error.borrow().is_some() {
        return Step::FailedCleanup { epoch, config_revision };
    }
    if !self.needs_load(&epoch) {
        return Step::Settled;
    }
    if !epoch.is_active() {
        return Step::Deactivate;
    }
    Step::Activate { epoch, config_revision }
}
```

两个「步骤」的实现：

- **`run_load`**（`fiber.rs:785-878`）：置 `Loading` → 新一代 effect 代际 → `commit_dependencies` →
  `apply`（`guard_result` 包住 panic）→ 成功就 `accept_activation`；失败就回滚 + 记 `error` +
  报 `Failed`；**如果 `apply` 期间 epoch 变了** → 置 `Unloading`、清被取代的那一代，
  **但不覆盖新目标**（这段在 `fiber.rs:831-842`，用例 S-STATE-02）。
- **`run_unload`**（`fiber.rs:924-969`）：先 `wait_for_provision_dependents`（等用我服务的人
  清完）→ 取空 effect 列表逆序 join → 清转移中态 → `release_committed`。

读这两段时注意一件事：**它们全程只持 `Weak<FiberCell>`**，需要时 `upgrade()` 出来做同步
判断就丢（`fiber.rs:721-726` 的注释讲了为什么）：否则「这一轮转移的 future」就持着它驱动的
fiber，成了强环。

## 6.9 卸载与 dispose

`Fiber::dispose()`（`fiber.rs:1350-1398`）的顺序是有讲究的（设计 §8.3 第 1 步）：

1. 根 fiber 的 `dispose()` **等于 `restart()`**（`fiber.rs:1353-1356`，K4 的边界）。
2. 非根：置 `uid = None`（**一清就是 `Disposed`**，不可逆）→ 清转移中态 → 发
   `internal/plugin`（`Disposed` 视图）→ 从运行记录摘掉 → epoch 置 `Inactive` →
   报 `Disposed` → 排一轮转移去清洗 → 等收敛。
3. 「丢弃这个 future 不等于卸载完成」——**卸载还要靠驱动**（`fiber.rs:1345-1349` 的
   Cancel safety 小节）。有执行器时它在队列里跑；没有时下一个 `dispose()` / `await_settled()`
   会接着驱动。

**Cancel safety** 是这几个异步方法都有的一节文档：把等待方 drop 掉会发生什么。三种口径：

- `await_settled`：没有执行器时你 drop 掉它就中止在飞那一轮并立刻重排，下一个等待点会先
  `run_unload` 清半注册的 effect 再重来（所以 `apply` 可能重跑一次）；有执行器时不影响那一轮。
- `restart`：`revision` 已经 +1 的部分不回滚。
- `update`：配置已经写进去的不回滚（且校验失败时「一个字段都不写」）。
- `dispose`：`uid` 一清就是 `Disposed`，但卸载仍要靠驱动。

这些行为有专门的用例钉着：`crates/cordis-core/tests/liveness.rs` 里
`dropping_a_waiter_with_an_executor_does_not_replay_apply`（`:235`）与
`a_waiter_after_an_aborted_round_is_woken_and_converges`（`:108`）。

## 6.10 装载一个插件：ctx.plugin 的全过程

`Context::plugin(P, config)`（`context.rs:407`）→ `spawn_plugin`（`fiber.rs:1490-1530`）→
`create_plugin_fiber`（`fiber.rs:1405-1472`）。`spawn_plugin` 干的事就是把一个具体的
`Plugin` 类型擦成内核能用的四件东西（`fiber.rs:1494-1519`）：名字、`inject`、`apply` 函数、
配置的 builder / exporter，外加插件身份 `PluginKey`。

`create_plugin_fiber` 的顺序（读码时照着看）：

1. **校验调用方**：调 `assert_can_attach_plugin`（`fiber.rs:299`）——已 dispose 的 fiber 上
   不能装插件（`lifecycle.inactive_context`）。
2. **复用运行记录**：`kernel.intern_runtime(key, name)`（`kernel.rs:257`）——同插件多 fiber 共用。
3. **建子 fiber**：分配 `uid` 与 `ctx_id`，造 `FiberCell`。
4. **所有权**：子 fiber 的「销毁」被包成一个 `Disposer` 挂到父 fiber 的 effect 上
   （`fiber.rs:1438-1445`）——**父卸载，子跟着卸载**。
5. **发布 `internal/plugin`（`Pending` 视图）**（`fiber.rs:1451-1456`）：此时子 fiber 还没激活，
   监听者可以在这时候追加依赖（T-LIFE-07）。发布失败 → 回滚（`rollback_unpublished`，
   `fiber.rs:1478`）。
6. 发布期间父被 dispose / 进入卸载 → 同样回滚（T-LIFE-11）。
7. **`cell.refresh()`**（`fiber.rs:1470`）：重算 epoch，若就绪就排一轮激活——从这一刻起就是
   6.8 节的转移循环在跑。

## 6.11 谁在驱动这一轮（回指第 04 章）

转移不是自己跑的。看 `FiberCell::schedule`（`fiber.rs:549-596`）与 `settled`（`fiber.rs:661-707`）：

- `schedule` 先造一个 `Signal`（`inertia`），然后**有执行器就把 `InertiaDriver` 交给执行器**
  （`kernel.spawn_on`），**没有执行器就只留信号**，等某个等待点来认领。
- `settled` 是等待方用的 `poll_fn` 循环：认领这一轮（`claimed`）、poll 手里的 driver、
  跑完再复检（可能又排了新的一轮）。

这解释了「为什么 `root.plugin(...)` 之后还要 `await_settled()`」：
**装插件只是「排好一轮」，真正推着它跑的是你的 `await` 或执行器**。在测试里，那个
「推着跑」的动作就是测试文件里 `drive` / `block_on` 干的事（`crates/cordis-core/tests/fiber_state.rs` 等）。

## 6.12 动手练

1. 打开 `crates/cordis-core/src/fiber.rs:318` 的 `derived_state` 与 `:342` 的 `set_transient`，
   回答：一个刚 `schedule` 完、还没被 poll 的 fiber，`state()` 报什么？为什么？
2. 读 `crates/cordis-core/tests/fiber_state.rs:62` 的 `s_state_01_six_state_transition_matrix`，
   看它怎么「一次走完六态」。把六态按它的顺序抄一遍。
3. 在 `crates/cordis-core/src/fiber.rs` 里找 `needs_load`，说出「只改配置、不换服务」时是哪一项
   让 `needs_load` 返回 `true` 的。
4. 用 `grep -n "update(" crates/cordis-core/tests/fiber_state.rs` 找到 S-STATE-03 那条用例，
   看它怎么证明「Failed 只能靠 `update()` 恢复」。

## 6.13 小结

- `Inject` 就是名字列表；缺依赖就不激活（epoch `Inactive`）。
- `Plugin`：`name` / `inject`（默认空）/ `apply`（返回未来）；插件身份 = `TypeId` + 名字，
  同插件多 fiber 共用运行记录。
- `Config`：M1 只校验一次（`validate`）+ 导出原文（`to_raw`）；`Value` 直接实现它。
- 六态判定顺序：`uid` → `error` → `epoch` → `Pending`；转移中态显式置且优先。
- `epoch` 管依赖就绪、`config_revision` 管配置轮次，两者任一变化才重挂（D-M1-12）。
- `committed` 是本轮用到的服务实现，「谁用了我的服务」靠它等依赖方清完。
- 转移是一个 `async` 循环（`drive_transitions`）：询问 `next_step` → 执行 → 再问。
- `restart` 不清 error；`update` 是唯一清 error 的入口；根 fiber 的 `dispose` 等于 `restart`。
- 装插件 = 校验 + 共用运行记录 + 建子 fiber + 父 effect 拥有 + 发布事件 + 排一轮转移。

下一章：[07 卡 2：事件总线与 internal/* 事件](07-card2-events.md)。
