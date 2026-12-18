# 08 卡 3：服务表与依赖注入

> 卡 1 里的 `inject` 已经会「缺依赖就停在 `Pending`」，但那时 `find_dependency` 恒为
> `None`——也就是说**依赖永远解析不出来**。卡 3 把服务表建起来：`ServiceKey<T>`、`provide` /
> `get` / `service`、隔离标签表、依赖收敛与退役。
> 读完你能回答：为什么服务表的键是「隔离标签」而不是「名字」？提供方退役时为什么要等依赖方
> 清完？「严格查询」的「严格」到底严在哪？

## 8.1 卡 3 解决什么问题

按 `docs/plans/m1-tasks.md` §1 第 3 行：卡 3 做 `ServiceRegistry` 与依赖收敛（DI 端到端）。
接口面是 API-2（`ServiceKey<T>`、`provide`、`get`、`service`），parity 是 K2（服务注册与隔离
作用域）与 K3（依赖注入与收敛），验收用例是 `S-SVC-01–06`。

卡 1 已经有的地基：`Inject`（依赖声明）、`FiberCell::epoch`（依赖是否就绪的判定值）、
`committed`（本轮占用的依赖）。卡 3 要做的是**让这些字段真的有内容**——写表、查表、通知
依赖方重算、退役时等清完。

## 8.2 白话：依赖注入是什么

「依赖注入」听着玄，其实就是：**你不要自己 new 一个对象，而是按名字向内核要**。
好处是「谁提供、提供什么实现、给哪个子树用哪一份」都能换，而用的人不用改代码。

Cordis 里就三个动作：

| 动作 | API | 在哪 | 一句话 |
| --- | --- | --- | --- |
| 提供 | `ctx.provide(key, value)` | `context.rs:298` | 「这个服务我提供了」 |
| 取 | `ctx.get(&key)` | `context.rs:340` | 按类型取回 `Option<Rc<T>>` |
| 取（不带类型） | `ctx.service("name")` | `context.rs:349` | 按名字取回 `Option<Rc<dyn Any>>` |

前两个用 `ServiceKey<T>` 把「名字」与「值的类型」绑在一起（`crates/cordis-core/src/service.rs:67-70`）：

```rust
// 只是片段：crates/cordis-core/src/service.rs:67-70
pub struct ServiceKey<T> {
    name: &'static str,
    marker: PhantomData<fn() -> T>,
}
```

`ServiceKey::new("clock")` 是个 `const fn`（`service.rs:74`），所以你能写成常量：

```rust
// 只是片段：crates/cordis-runtime/examples/hello.rs:73 / :98
pub const FORMATTER: ServiceKey<Formatter> = ServiceKey::new("hello.formatter");
pub const GREETER: ServiceKey<Greeter> = ServiceKey::new("hello.greeter");
```

`ServiceKey<T>` 是 `Copy` 的（`service.rs:95`），所以传它不用 `clone`。

### 最小可运行例子：提供、取回、动态查询

仓库里 `crates/cordis-core/src/service.rs:56-66` 的文档测试就是最小的一遍（`cargo test` 会跑；
围栏在第 56 / 66 行，代码在第 57–65 行）：

```rust
use cordis_core::{Context, ServiceKey};
use std::rc::Rc;

let root = Context::root();
let clock: ServiceKey<u32> = ServiceKey::new("clock");
let disposer = root.provide(clock, Rc::new(7u32)).expect("provide");
assert_eq!(root.get(&clock).map(|value| *value), Some(7));
assert!(root.service("clock").is_some(), "动态查询也读得到同一个实现");
drop(disposer);
```

（**可直接运行**：这是 `service.rs` 里的**文档测试**——`cargo test` 会整段跑它；不是独立程序，
别单独抄进 `src/main.rs`。）

最后一行 `drop(disposer)` 值得停一下：**丢掉 `Disposer` 不会触发退役**（第 05 章 5.5.4 说过）。
这里只是为了让 doc 测试别留一个没用的变量；真正的退役要 `disposer.dispose().await` 或者
fiber 卸载。

## 8.3 表在哪、按什么键

`ServiceRegistry`（`crates/cordis-core/src/service.rs:225-229`）：

```rust
// 只是片段：crates/cordis-core/src/service.rs:225-229
pub(crate) struct ServiceRegistry {
    by_label: RefCell<HashMap<Label, Rc<Impl>>>,     // 隔离标签 → 实现
    root_labels: RefCell<HashMap<ServiceName, Label>>, // 名字 → 默认标签
    next_impl_uid: Cell<u64>,
}
```

**关键在第二行注释**：这种表是「**标签 → 实现**」，不是「名字 → 实现」。为什么这么绕？

因为一个服务名可以有好几个实现，靠**隔离标签**区分（见 05 章 5.4）。名字到标签的解析是
「沿 Context 树找最近一层，查不到回落根表」（`resolve_label`，`context.rs:66`）。
所以：

- `root_labels` 是根作用域表：一个名字在这里有默认标签（第一次 `provide` 时分配）。
- `by_label` 才是实现存放处：**同一个标签就是同一个作用域**（S-SCOPE-03 的「same label merges scope」）。

那句「查不到回落根表」在 `label_for`（`context.rs:258`）里：

```rust
// 只是片段：crates/cordis-core/src/context.rs:258-260
pub(crate) fn label_for(&self, name: &str) -> Option<Label> {
    resolve_label(self.node.scope.as_ref(), &self.node.kernel.services, name)
}
```

注意 `Context::label_for` 与 `FiberCell::label_for` **共用 `resolve_label` 这一份实现**
（`fiber.rs:438-440`）：不然「provide 落在哪个标签上」与「依赖方解析到哪个标签」会分叉，
那就出现「提供了却永远拿不到」的鬼故事（`context.rs:62-65` 的注释叫它「评审 2」）。

## 8.4 一个 provide 的完整生命周期

从 `ctx.provide` 进去：`Context::provide`（`context.rs:298`）→ `service::provide`
（`service.rs:289-354`）。后者把整个 provide 包成**一条 effect**：

```rust
// 只是片段：crates/cordis-core/src/service.rs:306-345（结构）
let disposer = ctx.effect(&label_text, move |_scope| {
    // 1) 算标签：上下文覆盖链里有就用它，否则取/分配根表的默认标签
    let label = match setup_ctx.label_for(name) {
        Some(label) => label,
        None => setup_kernel.services.root_label_or_allocate(&setup_kernel, name),
    };
    // 2) 同标签重复 provide → 报错，不改表（K2 边界）
    if let Some(existing) = setup_kernel.services.store_get(label) {
        return Err(CordisError::new(ErrorCode::LifecycleServiceConflict, …));
    }
    // 3) 造实现、写表、登记到提供方的 provisions
    let impl_ = Rc::new(Impl { uid: …, name, provider, value, check, isolate: label, … });
    setup_kernel.services.insert(label, impl_.clone());
    setup_cell.add_provision(impl_.clone());
    // 4) 清理（disposer）= 退役：摘表 → 通知 → 等依赖方清完 → 从 provisions 移除
    Ok(Disposer::from_future(async move {
        retire_provision(&cleanup_kernel, label, &impl_, cleanup_provider).await;
    }))
})?;
// 5) 写表之后才 notify（提供方已经 Active 就唤醒依赖方）
if let Some(label) = chosen_label.get() {
    if cell.state() == FiberState::Active {
        kernel.notify_service(name, label);
    }
}
```

四件事值得单独记：

1. **provide 自己是一条 effect**。所以它走注册门（卸载期会被拒），也享受「fiber 卸载自动退役」
   的待遇（hello 示例就靠这个：`ctx.provide` 返回的 `Disposer` 直接丢掉，卸载时照样退）。
2. **标签的分配放在 setup 里**（`service.rs:307-309` 的注释）。为什么？注册门在 setup 之前就
   可能拒绝，那时不该在根表里留下一条指向空实现的标签（有一条 crate 内单测专门钉这个：
   `service.rs:484` 的 `a_rejected_provide_does_not_allocate_a_default_label`）。
3. **同标签重复 provide 会报错且不改表**（`lifecycle.service_conflict`）。
4. **写表之后才 notify**：否则可能「一边通知一边读不到」。

顺带说：M1 的 `get` / `provide` **不走 `internal/get` / `internal/set`**（那两个派发点留给
M2 的 loader）。这一点在 `context.rs:289` 的注释里写得很明确。

## 8.5 严格查询：「严格」严在哪

`Context::get`（`context.rs:340-343`）→ `service::resolve`（`service.rs:361-370`）：

```rust
// 只是片段：crates/cordis-core/src/service.rs:361-370
pub(crate) fn resolve(ctx: &Context, name: &str) -> Option<Rc<Impl>> {
    let label = ctx.label_for(name)?;
    let cell = ctx.fiber_cell();
    if let Some(impl_) = cell.kernel.services.store_get(label) {
        if impl_.provider_state() == Some(FiberState::Active) {
            return Some(impl_);
        }
    }
    cell.committed_impl(name, label)        // 兜底：本轮激活 committed 的那份
}
```

**「严格」= 只有提供方 fiber 是 `Active` 时才给**（K2 的 strict get）。所以：

- 没提供 → `None`
- 提供方还没激活（`Pending` / `Loading`）→ `None`
- 提供方在卸载（`Unloading` / `Failed` / `Disposed`）→ `None`
- 隔离作用域里没有提供方 → `None`（**不会回退到父作用域的已注入视图**，K2）

第二条分支是「兜底」：**本 fiber 本轮激活 `committed` 的那份实现**还在自己手里时，仍能读到
（依赖方 teardown 期间还能用服务，K6）。但它只在这个标签上退（`committed_impl` 里
`if impl_.isolate() != label { return None; }`，`fiber.rs:486-493`）。

还有一个容易搞混的点（`context.rs:338-339` 的文档）：**`get` 不看可用性谓词**（下面 8.9 节的
`check`）。谓词只回答「依赖方能不能装载」，不回答「这个值还能不能读」——与 dsh 的 `_getImpl`
同一条口径（**dsh** = deepseek-harness，这套内核要对齐的上游 JS 实现，见 `docs/parity.md` 的表头；
`_getImpl` 是它那边的同名取值函数）。提供方自己读自己的服务也不该被谓词挡住。

## 8.6 Impl：一次 provide 的产物

`Impl`（`service.rs:109-123`）字段看着多，读的时候按「谁用它」分三组：

| 字段 | 谁用 |
| --- | --- |
| `uid` | 进依赖 epoch：**实现换了 uid 就变** → 依赖方整棵树重挂（`service.rs:127`） |
| `name` / `value: Rc<dyn Any>` / `isolate: Label` | 查询与 downcast（`context.rs:341-342`） |
| `provider: Weak<FiberCell>` | 判「提供方是否 Active」；**只持 Weak**，避免成环（`service.rs:113`） |
| `check: Option<CheckFn>` | 可用性谓词（8.9 节） |
| `dependents: RefCell<Vec<Weak<FiberCell>>>` | 「还有谁在用它」——退役要等它们清完 |
| `generation: Cell<u64>` | 退役代际：**退役后不再接新依赖方** |

`add_dependent`（`service.rs:184-200`）有两条门：`generation > 0`（已退役）就直接不收；
「自己提供给自己」也不算依赖。`remove_dependent`（`service.rs:203`）在依赖方卸载收尾时调用。

## 8.7 依赖收敛：服务表一变，谁要重算

服务表变化（provide 写表、退役摘表）之后调 `KernelState::notify_service`（`kernel.rs:207-254`）。
它做两件事，**同一批目标**：

1. **逐个 fiber 重算 epoch**：只看「`inject` 里含这个服务名」且「本 fiber 在该名字上的标签
   等于这次 notify 的标签」的 fiber（`kernel.rs:218-229`），然后 `cell.refresh()`。
   重算 epoch 一变就会排一轮转移（第 06 章的 `schedule`）——依赖撤了它就去卸载。
2. **按作用域发 `internal/service`**：能收到这个事件的 hook 是「归属 fiber 的标签相同」的那些，
   外加 `global`。这里用的是 crate 内部的 `DispatchScope::OwnedBy { fiber_uids }`（`kernel.rs:238-243`），
   不是公开的 `EventScope`（公开面只有两种形态，D-M1-07）。

两个细节在代码里写着：

- **目标先收集齐、借用先收起来再 `refresh`**（`kernel.rs:205-206` 的注释）：重算 epoch 会驱动
  转移、发 `internal/status`，监听者可能反过来重入注册表。`RefCell` 的借用跨不过重入。
- **根 fiber 也要进 owners**（`kernel.rs:230-233`）：它不进运行记录（`runtimes`），但监听挂在根
  上下文上是常态（uid 0）。

观察者失败只记日志（`kernel.rs:244-253`）：服务表已经改了，通知失败不能把收敛卡住。

## 8.8 依赖被撤 → 依赖方自己卸载

这条链要会背（设计 §8.2 第 3 步）：

1. 提供方退役 → 摘表 → `notify_service`。
2. 依赖方的 `refresh` 重算 epoch：那个依赖解析不到了 → `Epoch::Inactive`。
3. `needs_load` 为真、epoch 又不可用 → 转移里走 `Step::Deactivate` → `run_unload`。
4. 依赖方卸载收尾 `release_committed`（`fiber.rs:476-483`）→ 从 `dependents` 里摘掉自己。
5. 提供方的退役处理器等的就是这一步（`settle_dependents`）。

「服务被换了」（impl uid 变）也一样触发 epoch 变化 → 依赖方**整棵树重挂**（设计 §8.2 第 4 条）。

## 8.9 退役：先摘表，再等它们清完

`retire_provision`（`service.rs:376-393`）四步：

```rust
// 只是片段：crates/cordis-core/src/service.rs:382-392
impl_.retire();                                              // 1) 退役代际 +1：不再接新依赖方
if kernel.services.remove_if_uid(label, impl_.uid()) {       // 2) 摘表（只有还是这一份才摘）
    kernel.notify_service(impl_.name(), label);              //    → 通知依赖方重算
}
settle_dependents(kernel, &format!("service {}", impl_.name()), || {
    impl_.dependents_snapshot()                              // 3) 等依赖方清完
}).await;
if let Some(cell) = provider.upgrade() {
    cell.remove_provision(impl_);                            // 4) 从提供方 provisions 移除
}
```

**为什么「等依赖方清完」是必须的**？因为依赖方 teardown 期间仍然要读服务（8.5 节那个
`committed_impl` 兜底）。如果提供方先把 effect 全清了（比如把内部数据结构销毁了），依赖方
清理时读到的就是「半死」的东西。所以顺序是：**先摘表（别再接新人）→ 通知 → 等旧人清完 →
才真正放手**。

`settle_dependents`（`service.rs:405-433`）是个循环：每轮取一次还挂着的 dependents，join 它们
的 `settled()`，再看少了没有。**没有执行器时这里就是依赖方卸载的驱动点**（join 会驱动对方的
转移，`service.rs:397-399` 的注释）。

它有一个能力边界写得很清楚（`service.rs:401-404`）：

- 如果一轮走完快照没变（「一个人都没少」），说明有通知漏发（bug 路径）——记一条 warn 之后
  **放行**，不空转；
- **「清理永不 settle」的等待不设默认超时**（设计 §8.4 的异常路径表）；要总超时是宿主的事
  （第 09 章的 `shutdown_timeout`）。

## 8.10 可用性谓词：provide_with_check

`Context::provide_with_check`（`context.rs:318-327`）多传一个谓词，用来回答「这个服务现在可用吗」：

```rust
// 只是片段：crates/cordis-core/src/context.rs:318-326
pub fn provide_with_check<T: 'static>(
    &self,
    key: ServiceKey<T>,
    value: Rc<T>,
    check: impl Fn(&T) -> bool + 'static,
) -> Result<Disposer, CordisError> {
    let predicate: CheckFn =
        Rc::new(move |value: &dyn Any| value.downcast_ref::<T>().is_some_and(&check));
    service::provide(self, &Rc::from(key.name()), value, Some(predicate))
}
```

语义（`context.rs:306-317` 的文档）：

- 谓词返回 `false` → **依赖方**把它当「这个服务还没有」：epoch 停在 `Inactive`（`Pending`）。
- 谓词 panic → 收口成「不可用」并记一条 `plugin.panicked` 日志（`service.rs:160-181` 的
  `check_ok`）。
- **谓词不拦 `get` / `service`**：它只管依赖是否就绪。

它也不拦「提供方自己读自己的服务」（`context.rs:313` 的注释）。

## 8.11 动手练

1. 跑 `cargo test -p cordis-core services`。挑 `tests/services.rs` 的
   `s_svc_01_duplicate_provide_is_rejected_and_leaves_the_table_untouched`（第 33 行）读一遍：
   它怎么证明「冲突时表没被改」？
2. 读 `crates/cordis-core/tests/services.rs:114` 的 `s_svc_03_retirement_waits_for_dependents`，
   把它证明的顺序写成一句话：谁等谁？
3. 打开 `crates/cordis-core/src/service.rs:405` 的 `settle_dependents`，回答：为什么它「不设
   默认超时」？
4. 用 `grep -n "committed_impl" crates/cordis-core/src` 找出「兜底读服务」在哪被用到；
   再回答：它为什么只在这个标签上退？

## 8.12 小结

- 三个动作：`provide`（自己是一条 effect）、`get(&key)`（类型化）、`service(name)`（无类型）。
- 服务表是「**标签 → 实现**」+「**名字 → 默认标签**」：一个名字可以有多个实现，靠隔离标签分。
- 严格查询：只有提供方 `Active` 才给；另外允许「本 fiber `committed` 的那份」在 teardown 期间兜底。
- `provide` 的步骤：算标签 → 冲突检查 → 写表 → 登记 provisions → 返回退役 disposer →（提供方
  Active 时）notify。
- `notify_service`：按「inject 含此名 + 标签相同」重算 epoch，并按作用域发 `internal/service`。
- 退役四步：退役 → 摘表 + 通知 → 等 dependents 清完 → 从 provisions 移除。
- `provide_with_check` 的谓词只影响「依赖方是否就绪」，不拦 `get`。

下一章：[09 卡 4：单线程执行器与日志接线](09-card4-runtime.md)。
