# 10 卡 5：hello plugin 端到端

> 前四张卡建好了地基。卡 5 是**验收那一刀**：写一个 `hello` 插件，把「声明依赖、提供服务、
> 监听事件、卸载清理」四件事用一条线走完；再把 M1 的全部测试跑一遍。
> 这一章带你逐行读 `crates/cordis-runtime/examples/hello.rs`，把前面各章的概念都对上号。

> **版本说明**：`examples/hello.rs` 与 `tests/hello.rs` 是 M1 卡 5 的产物，随 PR #14 合入
> （分支 `task/m1_dev_hello`，提交 `4c65ce9`）。本章的行号取自那一笔；后续提交可能让行号微移，
> **函数名不会变**，按函数名 `grep` 更稳。

## 10.1 卡 5 解决什么问题

按 `docs/plans/m1-tasks.md` §1 第 5 行与 §3 的退出条件：M1 的退出条件是两句话——

1. 行为基线 T-LIFE-01–11 全绿；
2. **能写出一个 hello plugin 示例：声明依赖、提供服务、监听事件、卸载清理。**

这两条是「判据」，不能靠「代码看起来对」交差。所以卡 5 交付两样东西：

| 文件 | 是什么 | 怎么看 |
| --- | --- | --- |
| `crates/cordis-runtime/examples/hello.rs` | 示例本体：一个 `HelloPlugin` + 一次「装载 → 触发 → 卸载 → 观察」的 `run()` | `cargo run -p cordis-runtime --example hello` |
| `crates/cordis-runtime/tests/hello.rs` | 断言：**只写测试里**，示例只走流程 + 打印 | `cargo test -p cordis-runtime --test hello` |

测试用 `#[path = "../examples/hello.rs"] mod hello;` 把示例当模块收进来（`tests/hello.rs:19-21`），
于是**示例与它的测试共用同一份 `HelloPlugin` 定义**，不会各写一遍、各错一处。

## 10.2 四件事各自落在哪一行

`examples/hello.rs:6-11` 有一张表，抄在这里并补上代码位置：

| 四件事 | 落在哪 | 怎么观察 |
| --- | --- | --- |
| **声明依赖** | `HelloPlugin::inject`（`hello.rs:126-128`）返回 `Inject::of(&["hello.formatter"])` | 依赖没到位 → fiber 停在 `Pending`；宿主补上依赖 → 自动收敛到 `Active` |
| **提供服务** | `apply` 里的 `ctx.provide(GREETER, greeter.clone())?`（`hello.rs:165`） | 宿主 `root.get(&GREETER)` 读得到；卸载后读不到 |
| **监听事件** | `apply` 里的 `ctx.on(hello_ping(), Hook::plain(...))`（`hello.rs:170`） | `emit` 之后 greeter 计数 +1；卸载后 `event_hook_count_of(uid) == 0` |
| **卸载清理** | `apply` 里的 `ctx.effect("hello/transcript", ..)`（`hello.rs:152-156`）；另外 `provide` 自己也是一条 effect | 卸载后 `fiber.effects()` 清空、清理闭包写下日志 |

> 本章的代码块都是从 `hello.rs` 里截的片段；**整份 `examples/hello.rs` 本身是一个可以直接
> 运行的程序**：`cargo run -p cordis-runtime --example hello`（见 10.7）。

## 10.3 先看三样「东西」

示例里定义了三个可以被别的插件依赖的东西（`hello.rs:52-110`）：

```rust
// 只是片段：crates/cordis-runtime/examples/hello.rs:73 / :98 / :108-110
pub const FORMATTER: ServiceKey<Formatter> = ServiceKey::new("hello.formatter");
pub const GREETER: ServiceKey<Greeter> = ServiceKey::new("hello.greeter");
pub fn hello_ping() -> Event<Ping> {
    Event::new("hello/ping")
}
```

- `Formatter`：**宿主**提供的格式化服务（`hello.rs:54-71`）——hello 声明依赖的就是它。
- `Greeter`：**hello 插件**提供的服务（`hello.rs:77-95`）——它借宿主的 `Formatter` 干活，
  并用一个 `Cell<u32>` 记问候次数（看看第 03 章的 `Cell` 用在哪了）。
- `hello_ping()`：事件描述符（看看第 07 章的 `Event<T>` 用在哪了），载荷是 `Ping { who: String }`。

注意 `ServiceKey` 与 `Event` 都写成 `pub const` / `pub fn`：**名字是插件 ABI 的一部分**，
两个插件要共享同一个名字，就得共享同一个常量。

## 10.4 插件本体：apply 的顺序是有意的

```rust
// 只是片段：crates/cordis-runtime/examples/hello.rs:117-128（前两段）
impl Plugin for HelloPlugin {
    type Config = Value;
    fn name(&self) -> &str { "hello" }
    fn inject(&self) -> Inject {
        Inject::of(&["hello.formatter"])
    }
    // apply 见下
}
```

`apply`（`hello.rs:133-182`）分四步，**顺序是设计过的**：

```rust
// 只是片段：crates/cordis-runtime/examples/hello.rs:138-181
// 片段里的 ①②③④ 是**按执行顺序**重排的（取依赖 → 注册清理 → 提供服务 → 监听事件）；
// 源文件按「四件事」编号：②提供服务 `hello.rs:158`、③监听事件 `hello.rs:167`、④卸载清理 `hello.rs:149`。
// 除编号与删掉的空行 / 长注释外，代码与源文件一致。
Box::pin(async move {
    // ① 取依赖。依赖不到位根本不会走到 apply（epoch 没就绪）；取不到说明声明的依赖与实际不符
    let formatter = ctx.get(&FORMATTER).ok_or_else(|| {
        CordisError::new(ErrorCode::Internal, "hello: 声明的依赖 hello.formatter 在激活期取不到")
    })?;
    let logger = ctx.logger("hello");

    // ② 注册清理 effect：它最先注册 → 卸载时按 LIFO 它最后跑（那时服务与监听都已退）
    let cleanup_logger = logger.clone();
    ctx.effect("hello/transcript", move |_scope| {
        Ok(Disposer::from_fn(move || {
            cleanup_logger.info("effect hello/transcript cleaned");
        }))
    })?;

    // ③ 提供服务（provide 自己是一条 effect）
    let greeter = Rc::new(Greeter { formatter, greeted: Cell::new(0) });
    ctx.provide(GREETER, greeter.clone())?;

    // ④ 监听事件（on 自己是一条 effect）
    let listener_logger = logger.clone();
    let listener_greeter = greeter.clone();
    ctx.on(hello_ping(), Hook::plain(move |payload: &Ping| {
        let line = listener_greeter.greet(&payload.who);
        listener_logger.info(format!("event hello/ping -> {line}"));
        Ok(())
    }))?;

    logger.info("hello plugin applied");
    Ok(())
})
```

对一下前面几章：

- 第 ① 步用的是第 08 章的 `ctx.get`（严格查询：提供方 `Active` 才给）。
- 第 ②③④ 步里**三条都是 effect**（`ctx.effect` / `ctx.provide` / `ctx.on`）——所以「激活期
  effect 3 条」这个断言值（`tests/hello.rs:48-51`）不是巧合，是这三条。
- 三条的**注册顺序**决定了卸载顺序（LIFO）：监听先退、服务再退、清理 effect 最后跑
  （它打的那条日志正好能证明「清理在事件之后」）。
- 清理闭包**只强持 `Logger`，不是 `Context` / `Fiber`**（`hello.rs:150` 的注释）——这是
  第 03 章讲的「别把句柄塞进闭包凑成环」。

## 10.5 宿主侧：run() 的六步

`run()`（`hello.rs:261-339`）就是一张时间线。我们按它走（对应 `hello.rs:13-40` 的注释）：

**第 1 步 建 Runtime**（`hello.rs:262-267`）：

```rust
// 只是片段
let runtime = Runtime::builder(RuntimeConfig::default()).build()?;
let handle = runtime.handle();
let root = runtime.root_context();
let sink = RecordingSink::new();
runtime.install_log_sink(sink.clone());
```

（第 09 章：`root_context()` 已经带着执行器；`install_log_sink` 前面有一道 `log_level` 阈值。）

**第 2 步 装 hello 插件**（`hello.rs:269-274`）：

```rust
// 只是片段
let hello = root.plugin(HelloPlugin, Value::Null)?;
handle.block_on(hello.await_settled())??;
let state_before_dependency = hello.state();     // 应为 Pending
```

注意那两个 `??`（`hello.rs:271-272` 的注释）：外层是「驱动失败」（错线程 / Runtime 没了），
内层是「这次激活自己失败」（`await_settled` 会重抛 fiber 的 `error`）。依赖 `hello.formatter`
此刻还没人提供，所以收敛到 `Pending`。

**第 3 步 宿主补上依赖**（`hello.rs:276-283`）：

```rust
// 只是片段
let formatter = Rc::new(Formatter::new("hello"));
let _ = root.provide(FORMATTER, formatter.clone())?;
handle.block_on(hello.await_settled())??;
let state_after_dependency = hello.state();      // 应为 Active
```

这行 `root.provide` 就是**卡 3 的依赖收敛**在动：写表 → `notify_service` → hello 的 epoch
由 `Inactive` 变 `Active` → 排一轮激活 → `await_settled` 等它收敛。**没有谁去「手动唤醒」
hello**——它是自己收敛的。

**第 4 步 触发一次事件**（`hello.rs:285-310`）= 先记观察面、再 `emit`：

```rust
// 只是片段
let Some(uid) = hello.uid() else { /* … */ };   // uid 要在卸载前记下来
let effects_while_active = hello.effects().len();   // 3
let hooks_while_active = root.event_hook_count_of(uid);  // 1
let greeter = root.get(&GREETER).ok_or_else(/* … */)?;
root.emit(&hello_ping(), Ping { who: "world".to_owned() }, EventScope::Unfiltered)?;
let greeted_after_emit = greeter.greeted();      // 1
```

「`uid` 要在卸载前记下来」——因为 `Fiber::uid()` 在 `dispose` 之后就是 `None`（六态判定第一条，
第 06 章）。

**第 5 步 卸载**（`hello.rs:312-318`）：

```rust
// 只是片段
handle.block_on(hello.dispose())?;
let state_after_dispose = hello.state();              // Disposed
let hooks_after_dispose = root.event_hook_count_of(uid);  // 0
let effects_after_dispose = hello.effects().len();    // 0
let formatter_after_dispose = root.get(&FORMATTER).is_some();  // true（宿主的不动）
let greeter_after_dispose = root.get(&GREETER).is_some();      // false（provide 的退掉了）
```

`dispose()` 是异步清理，所以要 `block_on` 等它跑完（第 06 章的 `run_unload`）。

**第 6 步 关 Runtime**（`hello.rs:320-323`）：

```rust
// 只是片段
handle.block_on(handle.shutdown())?;
let formatter_after_shutdown = root.get(&FORMATTER).is_some();  // false
```

宿主自己的 `hello.formatter` 是根 fiber 的一条 effect，`shutdown` 逆序卸根 fiber 的 effect 时
一起被撤（第 09 章）。

## 10.6 断言面：每条都落在「可观察的量」上

`tests/hello.rs`（`4c65ce9`）把上面那些观察值断言了。三条测试各自钉什么：

| 测试 | 在哪 | 钉住什么 |
| --- | --- | --- |
| `hello_plugin_declares_its_dependency` | `tests/hello.rs:29` | 依赖没到位 `Pending`、补上 `Active` |
| `hello_plugin_provides_a_service_and_listens_to_events` | `tests/hello.rs:45` | 激活期 effect 3 条、hook 1 条、`emit` 后计数 1、日志里有那两行 |
| `hello_plugin_cleans_up_everything_on_unload` | `tests/hello.rs:81` | 卸载后 `Disposed` / hook 0 / effect 树空 / 服务退表 / 清理真的跑过 |

最后一条有个细节值得学（`tests/hello.rs:106-120`）：它不只断言「effect 树空了」，还断言
**清理闭包真的写下了 `"effect hello/transcript cleaned"` 那条日志**，并且那条日志**在事件日志
之后**（`emit_at < cleanup_at`）。理由写在测试注释里（`tests/hello.rs:16-17`）：

> 每条断言都落在**可观察的量**上：fiber 状态、事件总线里该 fiber 名下的 hook 数、effect 诊断
> 树条数、服务表查询结果、日志 sink 收下的消息与它们的先后顺序。

翻译成一句话：**「树空了」只证明条目被摘了，不证明清理函数跑过**。要证明「清理真的执行了」，
就得让清理函数留下可观察的痕迹。这个「怎么算证过了」的思路，比代码本身更值得学。

## 10.7 怎么跑

```bash
cargo run -p cordis-runtime --example hello
cargo test -p cordis-runtime --test hello
cargo test --workspace
```

第一条会把观察面打印出来（`hello.rs:341-368` 的 `main`）：依赖到位前后的状态、激活期的
effect / 监听数、问候次数、卸载后的状态、`hello.formatter` 还在不在、以及日志 sink 收到几条
消息。三条测试全绿，就说明 10.2 节那四件事都真的成立。

**全量回归**（M1 的退出条件）：`cargo test --workspace` 会跑

- `cordis-core` 的 13 个集成测试文件 + 文档测试（`crates/cordis-core/src/lib.rs` 里那些例子）；
- `cordis-runtime` 的 3 个测试文件 + 示例测试 `hello` + 文档测试。

其中包括行为基线 `T-LIFE-01–11`（在 `effect_lifecycle.rs` / `plugin_events.rs` /
`failure_isolation.rs` 等文件里按编号分布）。

## 10.8 动手练：自己写一个插件

在仓库里加一个你自己的示例（不要提交，练手就行）：一个 `Timer` 插件——

1. `inject` 声明一个服务（比如 `"clock"`），缺它就不激活；
2. `apply` 里 `ctx.effect` 注册一条清理（打一条日志），再 `ctx.provide` 一个自己提供的服务，
   再 `ctx.on` 监听一个自己定义的事件；
3. 用 `Runtime::builder(RuntimeConfig::default()).build()` 建 runtime，`root.provide` 补上
   `"clock"`，`handle.block_on(fiber.await_settled())??` 等它 `Active`；
4. `emit` 一次，验证监听跑了；
5. `handle.block_on(fiber.dispose())`，然后检查：`event_hook_count_of(uid) == 0`、
   `fiber.effects().is_empty()`、`root.get(&YOUR_KEY).is_none()`。

如果这五步都对，说明你已经把第 05–09 章的五张卡都读通了。

## 10.9 小结

- 卡 5 = hello 示例 + 全量回归；M1 的退出条件是「T-LIFE-01–11 全绿」+「hello 四件事」。
- 示例与测试共用同一份 `HelloPlugin`（`#[path]` 收模块）；**断言只写测试里**。
- 四件事：`inject` 声明依赖、`ctx.provide` 提供服务、`ctx.on` 监听事件、`ctx.effect` 卸载清理
  （`provide` 与 `on` 自己也是 effect）。
- 一条时间线：建 Runtime → 装插件（`Pending`）→ 补依赖（`Active`）→ `emit` → `dispose` →
  `shutdown`；每一步的观察值都能读出来。
- 「怎么算证过了」：断言要落在可观察的量上，且要能证明「清理真的跑过」。

下一章（最后一章）：[11 读码路线图与术语表](11-reading-map-and-glossary.md)。
