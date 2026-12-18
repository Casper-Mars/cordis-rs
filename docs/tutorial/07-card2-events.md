# 07 卡 2：事件总线与 internal/* 事件

> 卡 2 解决的是一件事：卡 1 的 fiber 已经会「激活 / 失败 / 卸载」了，可**没人能知道**。
> 这一章讲事件总线（`EventBus`）、五种派发、三形态 hook、`EventScope`，以及十个内置事件
> `internal/*`。
> 读完你能回答：为什么事件要用 `Event<T>` 这样的类型化描述符？为什么同一个 hook 列表能服务
> 五种派发方式？为什么 `internal/*` 是个「契约」而不是实现细节？

## 7.1 卡 2 解决什么问题

按 `docs/plans/m1-tasks.md` §1 第 2 行：卡 2 做 `EventBus` 与 internal 事件契约，并把内核的
**发射点接上**（`internal/plugin` / `internal/status` 在 fiber 里发、`internal/update` /
`internal/config` 接进配置更新、`internal/dispatch` 在派发时发）。

卡 2 的接口面是 API-5（`on / once / emit / parallel / serial / bail / waterfall`），
parity 是 K8（五种派发、filter、监听归属）与 K9（内置事件契约与移除语义）。
验收用例是 `S-EVT-01–08` 与 `T-LIFE-07 / 08 / 09 / 11`（见 `docs/test-baseline.md`）。

为什么它重要？因为 Cordis 里几乎所有的「扩展点」都是事件：

- 想知道每个插件的装载与卸载？监听 `internal/plugin`。
- 想给某个 fiber 的配置更新插一脚（甚至否决）？监听 `internal/update`。
- 想知道某个服务表变了？监听 `internal/service`。
- 想全局观察 fiber 状态？监听 `internal/status`。

## 7.2 白话：事件、监听、派发

- **事件（event）**：一个「发生了什么事」的通知，带一份载荷（payload）。
- **监听（hook / listener）**：你说「这事发生了我来干点什么」——就是注册一个回调。本仓库的
  中文注释里有时叫它 **hook**，有时叫**监听**，是一个东西。
- **派发（dispatch / emit）**：把事件交给所有监听者。**五种派发方式**的区别只在「怎么调这些
  监听者」。

为什么要一个「总线」而不是直接在你身上挂一堆回调？因为 Cordis 的规矩是**监听归 fiber**：
注册监听本身就是一条 effect。fiber 卸载时它的监听自动被摘掉，不会泄露。下面 7.8 节会看到这条
怎么实现。

## 7.3 事件描述符：`Event<T>`

`Event<T>`（`crates/cordis-core/src/event.rs:47-51`）是「事件的名字 + 载荷类型」：

```rust
// 只是片段：crates/cordis-core/src/event.rs:47-51
pub struct Event<T> {
    name: &'static str,                  // 事件名（常量字符串）
    arg: TypeId,                         // 载荷类型的身份
    payload: PhantomData<fn(&T)>,        // 只是「记着我关心 T」，不占内存
}
```

造它只要写名字：`Event::new("demo/ping")`（`event.rs:55`）——类型 `T` 由调用方的类型标注推断
（`let ping: Event<Ping> = Event::new("demo/ping");`）。它是 `Copy` 的轻量句柄
（`event.rs:80`），用的时候现造一个就行。内置事件就长这样（`internal.rs:300-302`）：

```rust
// 只是片段：crates/cordis-core/src/internal.rs:300-302
pub fn plugin() -> Event<PluginEvent> {
    Event::new("internal/plugin")
}
```

**为什么要记类型**？因为发事件与收事件的**两侧类型必须一致**。`EventBus::register`
（`event.rs:476-504`）会检查：同一个事件名注册成不同参数类型 → 直接报错
`lifecycle.event_signature_conflict`。而且这条记账**永久有效**——即使 hook 全摘了，名字与
类型的对应也不许改（`event.rs:455-463` 的注释：事件名是插件 ABI 的一部分，K9）。

> **ABI** 是「二进制接口」的缩写，白话就是「**插件之间约定好的对外契约**」：名字、参数形状、
> 返回形状一旦改了，别的插件就对不上。本仓库里事件名、服务名都是这种契约。

## 7.4 三形态 hook

`Hook<T>`（`event.rs:195`）是「一条监听」。它的形态有三：

| 形态 | 怎么造 | 回调长什么样 | 给谁用 |
| --- | --- | --- | --- |
| `Plain` | `Hook::plain(...)` | `Fn(&T) -> Result<(), CordisError>` | `emit` / `parallel` |
| `Query` | `Hook::query::<R, _>(...)` | `Fn(&T) -> Result<Option<R>, CordisError>`，`Some` 表示「我要中止」 | `serial` / `bail` |
| `Waterfall` | `Hook::waterfall::<R, _>(...)` | `Fn(&T, Next<R>) -> Result<R, CordisError>`，可以包住下游 | `waterfall` / `waterfall_async` |

三个构造方法分别在 `event.rs:216`（`plain`）、`:236`（`query`）、`:258`（`waterfall`）。
表里 `::<R, _>` 是 **turbofish**（在调用点指定泛型参数，`_` = 让编译器推，见 02 章 2.5）：
`query` / `waterfall` 的返回类型写不出一个统一的，得由调用方给出 `R`。

三种形态共用一个 hook 列表（`EventBus.hooks`），派发时按「名字 + 参数类型 + **返回类型** + 形态」
筛出匹配的（`select`，`event.rs:540-590`）。**不匹配的跳过并记一条 warn**
（`lifecycle.event_signature_mismatch`），不阻断这次派发。

### waterfall 的 `next` 只能调一次

`Next<R>`（`event.rs:157-160`）里有个 `used: Rc<Cell<bool>>`：

```rust
// 只是片段：crates/cordis-core/src/event.rs:169-174
pub fn call(&self) -> Result<R, CordisError> {
    if self.used.replace(true) {
        return Err(second_call());          // 第二次调用 → internal 错误
    }
    (self.inner)()
}
```

**不调 `next` 就等于「否决」**：链在你这里断了，下游与终端都跑不到。这个语义在内核里被大量
使用——比如 `internal/update` 的「不调 `next` 就是保留实例、不重挂」（`internal.rs:123-130`
的 `UpdateDecision`）。

## 7.5 五种派发

| 方式 | 方法在哪 | 行为 | 错误怎么处理 |
| --- | --- | --- | --- |
| `emit` | `Context::emit`（`event.rs:911`） | **同步**跑完所有 plain 监听 | 把每个监听的错误聚合进 `EmitError` 抛出；**单个失败不阻断其它** |
| `parallel` | `Context::parallel`（`event.rs:928`） | 并发 await 所有 plain 监听 | 同上聚合 |
| `serial` | `Context::serial`（`event.rs:945`） | 顺序跑 query 监听，直到某个返回 `Some` | 首个错误或首个 `Some` 就停 |
| `bail` | `Context::bail`（`event.rs:964`） | `serial` 的同步版 | 同上 |
| `waterfall` | `Context::waterfall`（`event.rs:984`） | 监听包住 `next` 串成链 | **不聚合**：一出错就中止这条链 |
| `waterfall_async` | `Context::waterfall_async`（`event.rs:1005`） | `waterfall` 的异步入口 | 同 `waterfall` |

**M1 的所有 hook 回调都是同步的**（`event.rs:17-19` 的注释）：`parallel` / `serial` /
`waterfall_async` 这些异步入口只是**保留了形状**，将来 hook 支持异步时签名不用改。所以你读
`dispatch_parallel`（`event.rs:672`）会发现它 await 的都是「立刻就能就绪」的小任务。

`EmitError`（`event.rs:328`）是「一次派发里所有失败的聚合」：它记着事件名与每条
`CordisError`，还能转成一个 `CordisError`（`event.rs:372`，码 `internal`，每条详情以
`<code>: <message>` 的格式放进 `details`，方便外部按前缀判断）。

## 7.6 一次派发的四步

设计 §8.4 的四步，代码里是一行行对得上的：

1. **取快照**（`EventBus::snapshot`，`event.rs:515`）：把当前这个名字的 hook 抄一份出来。
   这样派发过程中有人注册/摘除不会影响这一轮。
2. **按 `EventScope` 过滤**（`select`，`event.rs:540`）：见 7.7。
3. **按签名筛 hook**：不匹配的跳过并记 warn（`event.rs:575-586`）。
4. **逐个调用**：调用前先 `begin`（`event.rs:593-601`）——`removed` 的跳过（waterfall 里改调
   `next`），`once` 的**先摘自己再跑**。

`once` 的语义是「并发派发里也只跑一次」（`begin` 里先摘）。这一条在 `S-EVT` 的用例里钉着。

## 7.7 EventScope：显式的作用域，没有 `thisArg`

JS 版 Cordis 的监听器能拿到 `thisArg`（「谁在监听」）。Rust 版不搬这个（parity 的 K15 明确
「不要」），而是给派发时一个**显式**的 `EventScope`（`event.rs:285-294`）：

```rust
// 只是片段：crates/cordis-core/src/event.rs:286-294
pub enum EventScope {
    Unfiltered,                  // 不过滤：名字与签名匹配的都参与
    Filtered { ctx: Context },   // 只让「归属与这个 ctx 同一个 fiber」的监听参与
}
```

规则很简单：

- `Unfiltered`：所有匹配的 hook 都跑。
- `Filtered { ctx }`：只跑「归属 fiber 与 `ctx` 的 fiber 相同」的 hook；注册时带
  `HookOptions::global()` 的 hook **绕过**过滤（`event.rs:563-567`）。
- 目标 fiber 已经 dispose（`uid` 是 `None`）时，除 `global` 之外谁都匹配不上
  （`event.rs:547-548` 的注释）。

`EventScope` 只用来**过滤与归属**，它不会作为参数交给监听者——监听者只拿到 payload。

内核自己还有第三种过滤方式 `DispatchScope::OwnedBy { fiber_uids }`（`event.rs:302-315`），
**不对外公开**：它用于按隔离标签挑监听者（`internal/service`），公开的 `EventScope` 就保持
两种形态（设计决定 D-M1-07）。

## 7.8 注册监听：注册即一条 effect

`Context::on`（`event.rs:842`）、`Context::once`（`event.rs:851`）、
`Context::on_with`（`event.rs:864`）都走同一个 `register_hook`（`event.rs:873-904`）：

```rust
// 只是片段：crates/cordis-core/src/event.rs:886-903
self.effect(&label, move |_scope| {
    let entry = Rc::new(HookEntry { name, arg, ret, form, call, owner_uid, .. });
    kernel.events.register(entry.clone())?;         // 进总线
    let bus = kernel.clone();
    let registered = entry.clone();
    Ok(Disposer::from_fn(move || bus.events.remove(&registered)))  // 清理 = 从总线摘掉
})
```

请你仔细看一眼这三件事，它们合起来就是「监听归 fiber」：

- **`self.effect(...)`**：注册监听本身就是一条 effect。所以它走**注册门**——卸载期的 fiber
  注册监听会被拒（`lifecycle.inactive_effect`）。
- **`owner_uid`**：注册时记下归属 fiber 的 uid，用于 `EventScope::Filtered` 过滤。
- **Disposer 的清理 = `bus.events.remove(&registered)`**：所以 fiber 一卸载，它的监听自动从
  总线摘掉，不需要谁手动清。

观察「监听有没有漏」的两个诊断方法：`Context::event_hook_count`（`event.rs:1021`，总线里
hook 总数）与 `event_hook_count_of(uid)`（`event.rs:1026`，某个 fiber 名下还有几个）。
hello 示例就是用后者证明「卸载之后这个 fiber 名下 hook 数是 0」（第 10 章）。

> 一条实践警告（`event.rs:834-836` 的文档）：**监听闭包别强持自己的 `Context` / `Fiber`**。
> 内核 → 总线 → hook → 闭包 → 内核就成环了。要回指就用 `Weak` 或短命句柄。

## 7.9 十个 `internal/*` 事件

它们是内核的**对外契约**（K9）：名字、payload 形状、派发形态都是 ABI，改名等于改契约。
完整表在 `crates/cordis-core/src/internal.rs:1-17`。这里复制一遍并补上「M1 接没接上」：

| 事件 | 形态 | payload 类型 | M1 触发点 |
| --- | --- | --- | --- |
| `internal/plugin` | plain | `PluginEvent`（fiber + `PluginPhase` + config） | 已接：子 fiber 激活前（`Pending`）、teardown（`Disposed`） |
| `internal/status` | plain | `StatusEvent`（fiber + 旧状态） | 已接：fiber 状态变化 |
| `internal/service` | plain | `ServiceEvent`（服务名） | 已接：服务表变化后的 notify |
| `internal/update` | waterfall | `UpdateEvent`（fiber + 候选配置） | 已接：`Fiber::update` 的 per-fiber hook 链 |
| `internal/commit` | plain | `CommitEvent`（fiber + 原始值） | 已接：`update` 落原始值之前 |
| `internal/config` | waterfall | `ConfigEvent`（fiber + 候选） | 已接：`update` 的候选解析 |
| `internal/get` | waterfall | `GetEvent`（名字） | **只建派发点**（M2 的 loader 才接） |
| `internal/set` | waterfall | `SetEvent`（名字） | **只建派发点** |
| `internal/listener` | bail | `ListenerEvent`（事件名/形态/once/global） | **只建派发点** |
| `internal/dispatch` | plain | `DispatchEvent`（被派发的事件名） | 已接：每次**非 internal** 事件派发之前 |

三条读法：

1. **`internal/*` 不触发 `internal/dispatch`**：`note_dispatch`（`event.rs:632-649`）开头就
   `if name.starts_with("internal/") { return; }`。否则会无限递归。
2. `internal/status` 的 payload **只带旧状态**，新状态由观察者读 `fiber.state()`
   （`internal.rs:81` 的文档）。这样「事件里的新状态」与「此刻读到的状态」不会打架。
3. 那**三个**「只建派发点」的事件（`internal/get` / `internal/set` / `internal/listener`）不是
   摆设：它们有名字、有 payload 类型、有形态，只是**没有人发**。M2 的 loader 会接上。

   > 口径提醒：`crates/cordis-core/src/internal.rs:16` 的模块注释把这块写成「四个」，但它**自己的
   > 表**（`internal.rs:5-14`）只标了三条；`grep -n "internal::" crates/cordis-core/src/*.rs` 实测命中
   > 12 行、**8 处派发调用**，覆盖 **7 种事件**（plugin / status / service / update / commit / config /
   > dispatch；其中 `internal/plugin` 有两处：装载前与 teardown）。**以表与代码为准 = 3 条**。
   > 那句注释与它自己的表不符是源文档的口径问题——本文不改代码，只在交付回执里回报。

## 7.10 事件与状态：internal/status 为什么要「报真实到达的状态」

这是卡 2 里最容易写错的一处，值得专门看一眼。`FiberCell::notify_status`（`fiber.rs:366-412`）：

```rust
// 只是片段：crates/cordis-core/src/fiber.rs:366-404（节选：删去空行与注释，日志参数用 … 代替）
fn notify_status(self: &Rc<Self>, new_state: FiberState) {
    debug_assert_eq!(self.state(), new_state, "…");
    let previous = self.last_status.get();
    if previous == Some(new_state) {
        return;
    }
    self.last_status.set(Some(new_state));
    let Some(previous) = previous else { return; };
    let payload = StatusEvent::new(Fiber { cell: self.clone() }, previous);
    if let Err(error) = dispatch_emit(&self.kernel, &internal::status(), payload, &DispatchScope::Unfiltered) {
        fiber_logger(self).log_error_code(LogLevel::Warn, ErrorCode::Internal, …);
    }
    if (previous == FiberState::Active) != (new_state == FiberState::Active) {
        for impl_ in self.provision_impls() {
            self.kernel.notify_service(impl_.name(), impl_.isolate());
        }
    }
}
```

四个要点：

1. **新状态由调用点显式给**，不是现推的。为什么？推导式在半途会推出幻影的 `Active`
   （见 6.5 节），报出来就成了「`Active` 闪了一下又消失」。用例：`internal_events.rs:280` 那条
   「失败激活不产生幻影 Active」。
2. **`last_status` 去重**：同一状态连报两次只发一条。
3. **`debug_assert_eq!`** 是一条内网：传进来的状态必须等于此刻 `state()` 报的，否则 debug 构建
   下当场炸——防止「事件里的新状态与读到的状态不一致」。
4. **只有「`Active ↔ 非 Active`」的翻转才 notify 自己提供的服务**（K4 边界）。依赖方靠这条
   通知重算 epoch，进而卸载自己。

观察者失败**只记日志**：状态已经改了，通知失败不能让 fiber 卡在半成品（设计 §8.4 的失败隔离）。

## 7.11 一个可以直接跑的完整例子

`crates/cordis-core/src/lib.rs:30-59` 的文档测试（`cargo test` 会真的跑它）：

```rust
use cordis_core::{Context, Event, EventScope, Hook, Next};

#[derive(Clone, Debug, PartialEq)]
struct Ping {
    n: i32,
}

let root = Context::root();
let ping: Event<Ping> = Event::new("demo/ping");

// plain：给 emit / parallel
root.on(ping, Hook::plain(|payload: &Ping| {
    assert_eq!(payload.n, 1);
    Ok(())
})).expect("注册监听");
root.emit(&ping, Ping { n: 1 }, EventScope::Unfiltered).expect("同步派发");

// waterfall：监听包住 next，不调 next 即否决
let pipe: Event<Ping> = Event::new("demo/pipe");
root.on(pipe, Hook::waterfall::<i32, _>(|_payload: &Ping, next: Next<i32>| Ok(next.call()? + 1)))
    .expect("注册 waterfall 监听");
let out = root
    .waterfall(&pipe, Ping { n: 0 }, EventScope::Unfiltered, || 41)
    .expect("waterfall 派发");
assert_eq!(out, 42);

// 监听归 fiber：dispose 之后总线里不留它（event_hook_count 是判据）
assert_eq!(root.event_hook_count_of(0), 2);
```

（**可直接运行**：这是 `lib.rs` 里的**文档测试**——`cargo test` 会整段跑它；不是独立程序，别单独
抄进 `src/main.rs`。）

注意最后一行：两条监听挂在**根 fiber**（uid 0）名下，所以 `event_hook_count_of(0)` 是 2。

## 7.12 动手练

1. 跑 `cargo test -p cordis-core events`，看 `tests/events.rs` 里 `s_evt_01_five_dispatch_modes`
   （第 57 行）怎么用一个小事件把五种派发一次走完。
2. 读 `crates/cordis-core/src/event.rs:540-590` 的 `select`，回答：一个 `query` 形态的 hook
   为什么会在一场 `emit` 里被跳过？它被跳过时做了什么？
3. 读 `crates/cordis-core/src/internal.rs:1-17` 的表，把「M1 只建派发点」的**三个**事件抄下来
   （表里只有 3 条；第 16 行注释写「四个」，以表与代码为准——顺手把这条口径不一致报给仓库 owner）。
4. 用 `grep -n "internal/status" crates/cordis-core/src/fiber.rs` 找出谁在发这个事件，
   再回答：为什么新状态不放进 payload？

## 7.13 小结

- 事件是 `Event<T>`（名字 + 载荷类型）；同名不同参数类型注册直接报错（事件名是契约）。
- 三条 hook 形态（`plain` / `query` / `waterfall`）共用一个列表，派发时按名字 + 类型 + 返回
  类型 + 形态筛。
- 五种派发：`emit`（同步聚合）/ `parallel`（并发聚合）/ `serial` / `bail`（query，首个 `Some`
  即停）/ `waterfall`（包住 `next`，不调 next 即否决）。
- 派发四步：快照 → `EventScope` 过滤 → 签名筛 → `begin`（`removed` 跳过、`once` 先摘）。
- `EventScope` 只有 `Unfiltered` / `Filtered { ctx }` 两种；`global` 绕过；没有 `thisArg`。
- **监听归 fiber**：`on` 就是 `effect`，清理就是「从总线摘掉」。
- 十个 `internal/*` 是内核契约；`internal/dispatch` 不因 internal 事件触发；
  `internal/status` 只报「真实到达」的状态，并去重。

下一章：[08 卡 3：服务表与依赖注入](08-card3-services.md)。
