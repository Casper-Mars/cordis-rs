# 09 卡 4：单线程执行器与日志接线

> 第 04 章留了个问题：**这些 `await` 是谁在 poll？** 卡 4 就是答案——`cordis-runtime` 用
> tokio 的 `current_thread` + `LocalSet` 实现了 `LocalSpawner`，注入给内核，于是 fiber 的转移
> 有人推了。同时这一章讲 `Runtime` / `RuntimeBuilder` / `RuntimeHandle`、`RuntimeConfig`、
> 优雅关闭，以及 Logger sink 的阈值接线。

## 9.1 卡 4 解决什么问题

按 `docs/plans/m1-tasks.md` §1 第 4 行：卡 4 做**单线程执行器、RuntimeHandle 与日志 sink 接线**。
接口面是 API-9（`Runtime::builder / handle / shutdown`）、API-10（`spawn_local /
run_on_reactor / block_on`）、API-11（`RuntimeConfig`），parity 是 K4 与 K13，验收用例是
`S-EXEC-01–03` 与 `S-FAIL-02`。

卡 1–3 的 core 已经把 `LocalSpawner` 这个**接缝**留好了（`kernel.rs:43`），但没人实现它：
`Context::root()` 造出来的根上下文「没有执行器」，于是 fiber 的每一轮转移都得靠等待点自己
驱动。卡 4 补上实现，让宿主「装上插件就能自己跑」。

**边界**（`crates/cordis-runtime/src/lib.rs:7-18` 的模块注释）：tokio **只在这个 crate 里**；
`cordis-core` 不依赖 tokio，也不依赖任何异步运行时。

## 9.2 白话：为什么单线程，LocalSet 又是什么

- **为什么单线程**：内核状态全是 `Rc` / `RefCell`（`!Send`）。它们在哪个线程上被建出来，就
  只能在那个线程上被碰。这样「确定性」最好：没有锁、没有竞态，Cordis 在 JS 里那种「一样输入
  一样时序」的语义才能落地。**要并行就多开几个 `Runtime`**（多 realm——一个 `Runtime` 就是一个
  独立的小世界，各自的根上下文与服务表互不相通，设计 D2）。
- **`tokio current_thread` 运行时**：给这个线程一个「时间轮」（`enable_time`，用于
  `shutdown_timeout` 与将来定时器）与一个「`block_on` 入口」。注意这里**没有开 I/O**：
  `crates/cordis-runtime/Cargo.toml:12` 的 features 只有 `rt` / `sync` / `time`。
- **`LocalSet`**：一个「装 `!Send` 任务的任务集」。普通 tokio 任务要求 `Send`（可能被调度到
  别的线程），`LocalSet` 里的 `spawn_local` 允许任务 `!Send`——**因为整个 `LocalSet` 只在
  建它的那个线程上被 poll**。这就是为什么内核的 `Rc` 状态能在上面跑。

一个小类比：`current_thread` 是「这台机器只有一个工位」，`LocalSet` 是「这个工位上的待办堆」。
你把活儿放进待办堆（`spawn_local`），只有有人坐下来「处理待办」（`block_on`）时它们才动。

## 9.3 LocalSpawner：内核只用这一个接口

内核侧的契约（`crates/cordis-core/src/kernel.rs:43-50`）：

```rust
// 只是片段：crates/cordis-core/src/kernel.rs:43-50
pub trait LocalSpawner {
    fn spawn_local(&self, task: LocalBoxFuture<'static, ()>) -> Result<(), CordisError>;
}
```

runtime 侧的实现 `TokioSpawner`（`crates/cordis-runtime/src/runtime.rs:88-97`）——就一个方法，
转手调 `submit_checked`（`runtime.rs:107-120`）：

```rust
// 只是片段：crates/cordis-runtime/src/runtime.rs:107-120
fn submit_checked(
    local: &Rc<LocalSet>,
    closed: &Rc<Cell<bool>>,
    task: LocalBoxFuture<'static, ()>,
) -> Result<(), CordisError> {
    if closed.get() {
        return Err(CordisError::new(
            ErrorCode::Internal,
            "the runtime is shut down: it no longer accepts local tasks",
        ));
    }
    drop(local.spawn_local(task));
    Ok(())
}
```

「执行器还收不收任务」的判定**只写在一个地方**（内核提交与宿主提交共用 `submit_checked`），
这是刻意抽出来的：将来改「什么时候拒绝 / 拒了回什么码」只改一处（`runtime.rs:99-103` 的注释）。

注入点在 `RuntimeBuilder::build`（`runtime.rs:247-281`）：

```rust
// 只是片段：crates/cordis-runtime/src/runtime.rs:257-275
let local = Rc::new(LocalSet::new());
let closed = Rc::new(Cell::new(false));
let spawner: Rc<dyn LocalSpawner> = Rc::new(TokioSpawner {
    local: local.clone(),
    closed: closed.clone(),
});
// 内核只持 Weak（D-M1-15）：强引用下面放进 Core::_spawner，活到 Runtime 结束。
let root = Context::root_with_spawner(spawner.clone());
let core = Rc::new(Core { id, thread: thread::current().id(), config, root, local, rt, closed, _spawner: spawner });
```

**又见「谁持有谁」**（第 03 / 04 章）：`_spawner` 这个字段名前面的下划线就是说「它只负责保活」
（`runtime.rs:65-67` 的注释）。内核那份是 `Weak`，宿主这份是强引用；宿主把 `Rc` 丢了，内核就
退回「等待点驱动」并记一条 warn（`kernel.rs:142-162` 的 `spawn`）。

## 9.4 Runtime / RuntimeBuilder / RuntimeHandle

三个类型分工很干净：

| 类型 | 在哪 | 是什么 |
| --- | --- | --- |
| `Runtime` | `runtime.rs:146` | 你建出来的东西（`Rc<Core>` 的壳）：`root_context()` / `handle()` / `install_log_sink()` / `shutdown()` |
| `RuntimeBuilder` | `runtime.rs:226` | 只有配置，调 `build()` 才建出 Runtime（`:247`） |
| `RuntimeHandle` | `runtime.rs:302` | **`Send + Copy + Clone` 的纯数据**：`{ id: u64, thread: ThreadId }`——能跨线程传，但干活只能在内核线程 |

`Core`（`runtime.rs:45-68`）是真正的状态：编号、内核线程 id、配置、根上下文、`LocalSet`、
tokio 运行时、`closed` 标志、以及保活的那份 spawner。

**`RuntimeHandle` 为什么是纯数据**？需求是「别的线程也能拿着它」（`Send`），但真正能碰 `!Send`
状态的只有内核线程。所以句柄只带编号，真实状态放在**线程本地登记表**里（`REGISTRY`，
`runtime.rs:31-39` 的 `thread_local!`）：`Core` 被建出来时登记一条「编号 → `Weak<Core>`」：

```rust
// 只是片段：crates/cordis-runtime/src/runtime.rs:36-38
// 存 Weak：表本身不延长 Runtime 的寿命，Runtime 一被丢掉，
// 句柄就会得到「runtime 已经没人持有了」的错误（而不是悄悄复活一个半死的执行器）。
static REGISTRY: RefCell<HashMap<u64, Weak<Core>>> = RefCell::new(HashMap::new());
```

于是句柄的每个入口都先过一道 `core()`（`runtime.rs:309-321`）：

```rust
// 只是片段：crates/cordis-runtime/src/runtime.rs:309-321
fn core(&self, entry: &str) -> Result<Rc<Core>, CordisError> {
    if thread::current().id() != self.thread {
        return Err(wrong_thread(entry));          // lifecycle.wrong_thread，不 panic
    }
    REGISTRY
        .with(|registry| registry.borrow().get(&self.id).and_then(Weak::upgrade))
        .ok_or_else(|| CordisError::new(ErrorCode::Internal, format!("{entry}: the runtime is gone …")))
}
```

对应设计里的两条口径：

- **错线程回 `lifecycle.wrong_thread`，不 panic**（设计 §5.3）。错误码在
  `runtime.rs:542-547` 的 `wrong_thread` 里造。
- **Runtime 被丢掉之后**，句柄回 `internal`（「the runtime is gone」），不会复活一个半死的执行器。

`Core::drop`（`runtime.rs:70-85`）会把自己从登记表里摘掉——因为 `Core` 是 `!Send` 的，它的最后
一份 `Rc` 一定在内核线程上释放，所以可以直接动本线程的 thread-local。

## 9.5 三个入口：`spawn_local` / `run_on_reactor` / `block_on`

| 入口 | 在哪 | 干什么 |
| --- | --- | --- |
| `handle.spawn_local(fut)` | `runtime.rs:333` | 把一段 `!Send` 未来投到逻辑环上（**投出去 ≠ 立刻跑**） |
| `handle.run_on_reactor(f)` | `runtime.rs:349` | 把一段同步闭包投到环上（同一个队列） |
| `handle.block_on(fut)` | `runtime.rs:372` | 在当前线程把一段未来跑到完成，**同时驱动逻辑环** |

后一句特别重要：`block_on` 里的 `fut` 与「环里那些任务」是被一起推进的。所以
`handle.block_on(fiber.await_settled())` 这种写法才成立——等待方一转 Pending，环里的任务就能跑。

两个坑，仓库都用代码挡住了：

1. **嵌套 `block_on` 会 panic**（tokio 的行为）。所以 `Core::block_on`（`runtime.rs:556-569`）
   先查 `tokio::runtime::Handle::try_current()`：已经处在任何 tokio 运行时上下文里就回一条
   `internal` 错误，不 panic。这也挡住了「宿主在自己的 tokio 运行时里调 `block_on`」。
2. **环只在被包的未来「还没就绪」时才 tick**（`runtime.rs:362-364` 的说明，tokio
   `LocalSet::run_until` 的口径）。所以「我想让投进去的活跑一轮」要包一个**让出一次**的未来：

```rust
// 只是片段：crates/cordis-runtime/src/runtime.rs:597-608
pub fn yield_now() -> impl Future<Output = ()> + 'static {
    let mut yielded = false;
    std::future::poll_fn(move |cx: &mut TaskContext<'_>| {
        if yielded {
            Poll::Ready(())
        } else {
            yielded = true;
            cx.waker().wake_by_ref();      // 说自己还要被 poll 一次：这一轮 run_until 就会 tick 本地队列
            Poll::Pending
        }
    })
}
```

## 9.6 一个可以直接跑的 Runtime 例子

`crates/cordis-runtime/src/runtime.rs:581-592` 的文档测试（`cargo test -p cordis-runtime` 会跑；
围栏在第 580 / 593 行）：

```rust
use std::cell::Cell;
use std::rc::Rc;

use cordis_runtime::{yield_now, Runtime, RuntimeConfig};

let runtime = Runtime::builder(RuntimeConfig::default()).build().expect("建 Runtime");
let handle = runtime.handle();
let ran = Rc::new(Cell::new(false));
let ran_in = ran.clone();
handle.run_on_reactor(move || ran_in.set(true)).expect("投闭包");
handle.block_on(yield_now()).expect("驱动一轮");
assert!(ran.get());
```

（**可直接运行**：这是 `cordis-runtime` 的**文档测试**——`cargo test` 会整段跑它；不是独立程序，
别单独抄进 `src/main.rs`。）

读三行：

1. `build()`：建 tokio `current_thread` + `LocalSet` + 带执行器的根上下文。
2. `run_on_reactor`：把闭包投进环——**此时还没跑**。
3. `block_on(yield_now())`：驱动一轮，闭包跑了，`ran` 变 `true`。

想更完整地看「装插件 → 驱动 → 关掉」，读 `crates/cordis-runtime/src/lib.rs:32-75` 的文档测试；
想看「声明依赖 → 提供服务 → 监听事件 → 卸载清理」的完整流程，读第 10 章的 hello 示例。

## 9.7 关闭：`shutdown` 与「卸载顺序」

`handle.shutdown()`（`runtime.rs:404`）的实现是手写的 `Shutdown` 未来（`runtime.rs:431-539`），
**不是 `async` 块**——因为它要按「**谁来驱动环**」分三条路走（`runtime.rs:424-430` 的注释）：

| 情形 | 行为 |
| --- | --- |
| **推荐**：`handle.block_on(handle.shutdown())` | 外层的 `block_on` 在驱动这个 `LocalSet`，清理一路推进，返回时全部清完 |
| 内核线程上别处同步 poll | 用 `LocalSet::block_on` **自己**把环推到清理完成再返回（超时也在这一轮里生效） |
| 别的线程上创建 / poll | **什么都不做就完成**——一条 effect 都不清、内核没动、也不报错 |

第三条要特别留意（`runtime.rs:394-397`）：`RuntimeHandle` 是 `Send + Copy`，别的线程确实能把它
造出来；而契约里 `shutdown()` 的签名是 `-> impl Future<Output = ()>`，**没有错误通道**，所以
这里只能靠文档说清。**要真的关闭，就在建 `Runtime` 的那个线程上 `handle.block_on(handle.shutdown())`**。

关闭时到底做什么（`runtime.rs:467-469`）：**根 fiber 的 `dispose()`**（== `restart()`）。
于是：

- 根 fiber 的 effect 逆序卸载 → 子插件（每装一个插件 = 根 fiber 的一条 effect）**后装的先卸**；
- 每个子插件又是自己 fiber 的逆序清理（第 05 章的 LIFO）；
- 返回时「清理已经完成」：根 fiber 的 effect 空、子 fiber 是 `Disposed`。

**`shutdown_timeout`**（`runtime.rs:419`）多一个总时限（用 tokio 时间轮做 `tokio::time::timeout`，
`runtime.rs:482`）。超时真的触发时：**这个未来正常完成，但不关执行器**——根 fiber 停在
`Unloading`，`spawn_local` / `run_on_reactor` 还能用，宿主**可以用同一个句柄再调
`shutdown()` / `shutdown_timeout()` 接着等**（`runtime.rs:412-415` 的说明）。

有一条**没有兜底**的误用（`runtime.rs:399-401`）：在与本 Runtime 无关的 tokio 上下文里 poll
`shutdown`（比如在另一个 Runtime 的 `block_on` 里 `await` 它）——那种上下文里既不能就地
`block_on`（tokio 会 panic），也没人驱动这个 `LocalSet`，清理不会推进。别这么写。

## 9.8 日志接线与 `RuntimeConfig`

卡 1 有 `Logger` 门面（`ctx.logger(name)`），卡 4 负责把它接到宿主的 sink 上，并加一道**阈值**。

`RuntimeConfig`（`crates/cordis-runtime/src/config.rs:20-27`）在 M1 **只有 `log_level` 一个字段**
（设计决定 D-M1-03：`data_dir` / `workspace_dir` / `plugin_dirs` 的消费者在 Host Ports 与 loader，
后移了）：

```rust
// 只是片段：crates/cordis-runtime/src/config.rs:20-36（删掉了字段与 default 的文档注释）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuntimeConfig {
    pub log_level: LogLevel,       // 默认 Info
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self { log_level: LogLevel::Info }
    }
}
```

阈值放在**这一层**的 sink 上（`runtime.rs:202-206` 的 `install_log_sink`）：

```rust
// 只是片段：crates/cordis-runtime/src/runtime.rs:202-206
pub fn install_log_sink(&self, sink: Rc<dyn LogSink>) {
    self.core
        .root
        .install_log_sink(threshold_sink(self.core.config.log_level, sink));
}
```

`threshold_sink`（`crates/cordis-runtime/src/log.rs:63`）包出一层 `ThresholdSink`（`log.rs:15`）：

```rust
// 只是片段：crates/cordis-runtime/src/log.rs:20-27
impl LogSink for ThresholdSink {
    fn log(&self, record: &LogRecord) {
        // LogLevel 的序：Error < Warn < Info < Debug（推导的 Ord）；<= 即「阈值及更重要的」
        if record.level <= self.threshold {
            self.inner.log(record);
        }
    }
}
```

**级别的顺序是 `Error < Warn < Info < Debug`**（`crates/cordis-core/src/logger.rs:14-24` 的
`#[derive(PartialOrd, Ord)]`）。于是默认 `Info` 会收 `error / warn / info`，**`debug` 被吞掉**
（用例 `crates/cordis-runtime/tests/logging.rs:39` 就叫
`default_log_level_is_info_and_drops_debug`）。

> 顺带说清一个容易混的点：**core 的 `Logger` 不过滤级别**，它把所有级别都交给 sink；过滤是
> runtime 这层加的（设计决定 D-M1-08）。如果宿主绕过 `Runtime` 直接 `Context::install_log_sink`，
> 就没有阈值过滤。

## 9.9 动手练

1. 跑 `cargo test -p cordis-runtime`。在 `tests/exec.rs` 里找到
   `s_exec_01_shutdown_unloads_root_effects_in_reverse_and_waits_for_cleanup`（第 29 行），
   读它怎么验证「后装的先卸」。
2. 打开 `crates/cordis-runtime/src/runtime.rs:497-538` 的 `Shutdown::poll`，回答：为什么
   「别的线程 poll 它就是空操作」？
3. 用 `grep -n "wrong_thread" crates/cordis-runtime/src/runtime.rs` 找到错线程错误是哪里造的，
   再找出三个 API-10 入口分别在哪调用 `core(..)`。
4. 读 `crates/cordis-runtime/tests/logging.rs:50` 的 `log_level_threshold_filters_what_reaches_the_sink`，
   说出「`LogLevel::Debug` 的记录在默认配置下停在哪儿」。

## 9.10 小结

- `Runtime` = 一个 tokio `current_thread` 运行时 + 一个 `LocalSet`；**一个 Runtime 一个内核线程**。
- 内核只认 `LocalSpawner` 这一个单方法 trait；`TokioSpawner` 用 `LocalSet::spawn_local` 实现它；
  内核只持 `Weak`，强引用在 `Core::_spawner` 保活。
- `RuntimeHandle` 是 `Send` 的纯数据（编号 + 线程 id），真实状态在线程本地 `REGISTRY` 里；
  错线程回 `lifecycle.wrong_thread`，Runtime 没了回 `internal`。
- `block_on` 同时驱动逻辑环；嵌套 `block_on` 回错误不 panic；要让环跑一轮用 `yield_now()`。
- `shutdown`：根 fiber 逆序卸载 effect 并等清理完成；`shutdown_timeout` 超时不关执行器，可以再等。
- `RuntimeConfig` 只有 `log_level`（默认 `Info`）；阈值过滤在 runtime 装的 `threshold_sink` 里。

下一章：[10 卡 5：hello plugin 端到端](10-card5-hello.md) —— 把五张卡连起来跑一遍。
