# 04 异步与「谁在驱动」

> 本章目标：把 Rust 异步里最容易糊的三件事讲清楚——`Future` 是什么、`async` 编译成了什么、
> `Box::pin` 为什么离不开。
> 更重要的是，讲清本仓库里那个反复出现的问句：**这一轮异步，谁在驱动它？**
> 读到第 9 章你会看到执行器怎么接上；但「谁在驱动」这条线索从第 6 章的 Fiber 转移就开始了。

## 4.1 白话：Future 是一张「提货单」

Rust 的异步不是「开个线程跑」，而是两个角色分工：

- **`Future`（未来）= 一张提货单**：它知道「东西还没好，好了怎么取」，但**自己不会主动去跑**。
- **执行器（executor）= 跑腿的人**：它一遍遍问你「好了没？」（这叫 **poll**）。你说
  `Poll::Pending`（还没好），它就先去干别的；你说 `Poll::Ready(结果)`，这一件事就结了。

所以 Rust 异步的核心规则就一句：**没人 poll，`Future` 一步都不会走**。这与 JS 里「`await` 一下
就有人自动调度」很不一样——JS 的执行器藏在运行时里，Rust 把它显式拿出来了。

### 最小例子：手写一个 Future，自己 poll 它

```rust
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

/// 数到 0 就完成。每被 poll 一次减 1。
struct Countdown {
    n: u32,
}

impl Future for Countdown {
    type Output = &'static str;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<&'static str> {
        if self.n == 0 {
            return Poll::Ready("done");        // 好了：交出结果
        }
        self.n -= 1;
        cx.waker().wake_by_ref();              // 告诉执行器：还得再 poll 我一次
        Poll::Pending                          // 还没好
    }
}

fn main() {
    // 最小的「执行器」：反复 poll 到它完成（不用任何第三方库）
    let mut cx = Context::from_waker(Waker::noop());   // Waker::noop() 给的就是 &'static Waker
    let mut fut = Box::pin(Countdown { n: 3 });
    loop {
        if let Poll::Ready(value) = fut.as_mut().poll(&mut cx) {
            println!("{value}");
            break;
        }
    }
}
```

（**可直接运行**）。

三个词从此要认得：

| 词 | 含义 |
| --- | --- |
| `poll` | 「好了没」这一次询问。返回 `Poll::Pending` 或 `Poll::Ready(值)` |
| `Waker`（唤醒器） | 一张「回头叫我」的电话号码。`Pending` 前把 `cx.waker()` 存起来，事情办好了就 `wake()` |
| `Pin` / `Box::pin` | 「把这个 Future 钉在内存里别搬走」（4.4 节讲为什么） |

本仓库的等待原语就是这么做的：`crates/cordis-core/src/kernel.rs:271-326` 的 `Signal` 是一个
「一次性信号」——`fire()` 一次，`wait()` 可以很多人等；`poll_ready` 在没就绪时把当前 waker
（`cx.waker()`）存进列表，`fire()` 时逐个 `wake()`。**这就是「交接必带 wake」**：不注册 waker
的话，真实执行器永远不会再来 poll 你。

## 4.2 async / await：编译器帮你写状态机

`async fn` 或 `async { }` 块里的代码，会被编译器变成一个实现了 `Future` 的类型。
里面的 `await` 就是「这里还没好就 `Pending`」，**它本身不会启动任何东西**。

```rust
async fn add_async(a: u32, b: u32) -> u32 {
    a + b                    // 没有真正的 await，但类型仍然是 Future
}

fn main() {
    let fut = add_async(1, 2);        // 只是「造了一张提货单」，还没跑
    let value = futures_block_on(fut); // 得有人 poll 它才真的算
    println!("{value}");
}

/// 最小 block_on：反复 poll 到完成（和 4.1 手写的那个循环一样）
fn futures_block_on<F: std::future::Future>(fut: F) -> F::Output {
    use std::task::{Context, Poll, Waker};
    let mut cx = Context::from_waker(Waker::noop());   // Waker::noop() 给的就是 &'static Waker
    let mut fut = Box::pin(fut);
    loop {
        if let Poll::Ready(value) = fut.as_mut().poll(&mut cx) {
            return value;
        }
    }
}
```

（**可直接运行**）。

异步函数**调用的两条规矩**：

- **`async fn` 的返回值是 `Future`**，你拿到的是「未来」，要 `await` 或交给执行器才拿到值。
- **`await` 只能写在 `async` 里**。所以你会看到「谁想 await，谁自己就得是 async」。

本仓库把这条做进了接口：`Fiber::await_settled()`（`crates/cordis-core/src/fiber.rs:1210`）
返回的是 `impl Future<Output = Result<(), CordisError>> + 'static`，`Fiber::dispose()`（`fiber.rs:1350`）
返回 `impl Future<Output = ()> + 'static`。这不是「函数拖时间」，而是要调用方**决定谁来驱动**。

## 4.3 `async move` 与「搬进未来里的东西」

`async move { ... }` 会把用到的变量**搬进**这个未来里。这样未来才能活得比当前作用域久
（要有 `'static`）。

```rust
use std::future::Future;
use std::task::{Context, Poll, Waker};

fn spawn_like(text: String) -> impl Future<Output = String> + 'static {
    async move { text.to_uppercase() }      // 把 text 搬进未来
}

fn main() {
    // 只造了「提货单」：这时候什么都还没跑
    let mut fut = Box::pin(spawn_like(String::from("cordis")));
    // 得有人 poll 它——这里 main 自己来。这个未来没有 await 点，第一次 poll 就 Ready
    let mut cx = Context::from_waker(Waker::noop());
    match fut.as_mut().poll(&mut cx) {
        Poll::Ready(value) => println!("{value}"),   // CORDIS
        Poll::Pending => unreachable!("这个未来没有 await 点，第一次 poll 就该是 Ready"),
    }
}
```

（**可直接运行**：`main` 自己 poll 了一次，输出 `CORDIS`。顺带说一个坑：`impl Future` **不实现
`Debug`**，所以「造完就 `println!("{:?}", fut)`」编译不过——这也正好说明「未来」不是值，poll 过
才有值。）

本仓库对应的写法是「先把要用的 `Rc` / `Signal` 克隆出来，再 `async move` 搬进去」：

```rust
// 只是片段：crates/cordis-core/src/fiber.rs:1438-1443（与源文件逐行一致）
let owned = {
    let handle = child.clone();
    Disposer::from_future(async move {
        handle.dispose().await;
    })
};
```

（`child` 是上两行 `fiber.rs:1436` 造出来的子 fiber 句柄（1437 是那行注释、片段从 1438 起）；把
`child.clone()` 克隆一份搬进 `async move`，是因为 `child` 在后面还要再用——见 `fiber.rs:1454`。）

## 4.4 `Box::pin` 为什么离不开

两个原因，记住结论就够：

**（1）`Future` 需要「固定地址」。** 编译器生成的 Future 内部可能**自己指着自己**（跨 `await`
的局部变量），所以 poll 之前必须钉住（`Pin`）。把 Future 放进 `Box` 再钉（`Box::pin(fut)`），
它就有了稳定的地址。

**（2）统一类型。** `async` 块产生的类型是编译器的匿名类型——**每写一个 `async` 块，类型都不同**。
如果函数要在不同分支返回不同的 Future，就得把它们装进同一个类型：`Box<dyn Future>`。
本仓库的叫法是 **`LocalBoxFuture`**。

```rust
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

/// 相当于 futures_util 的 LocalBoxFuture<'static, T>（本仓库用的那份，见下面说明）
type LocalBoxFuture<T> = Pin<Box<dyn Future<Output = T>>>;

fn choose(flag: bool) -> LocalBoxFuture<u32> {
    if flag {
        Box::pin(async { 1 })            // 每个 async 块类型都不同
    } else {
        Box::pin(async { 2 + 2 })        // 靠 Box::pin 统一成 LocalBoxFuture
    }
}

fn main() {
    let mut cx = Context::from_waker(Waker::noop());   // Waker::noop() 给的就是 &'static Waker
    let mut fut = choose(true);
    if let Poll::Ready(v) = fut.as_mut().poll(&mut cx) {
        println!("{v}");
    }
}
```

（**可直接运行**）。

本仓库用的是现成的：`crates/cordis-core/src/lib.rs:159` 把
`futures_util::future::LocalBoxFuture` 转手公开成 `cordis_core::LocalBoxFuture`。
`cordis-core` 依赖 `futures-util` **只为了 trait 与这个别名**（`crates/cordis-core/Cargo.toml:10`），
**不带任何异步运行时**。

读代码时见到这两处就明白为什么：

- `crates/cordis-core/src/plugin.rs:32-36`：`Plugin::apply` 返回
  `LocalBoxFuture<'static, Result<(), CordisError>>`——插件作者写 `Box::pin(async move { ... })`。
- `crates/cordis-core/src/fiber.rs:58-59`：内核把每个插件的 `apply` 擦成同一种类型
  （`Rc<dyn Fn(Context, Rc<dyn Any>) -> LocalBoxFuture<'static, Result<(), CordisError>>>`），
  这样内核不需要知道插件的具体类型。

## 4.5 本仓库的异步长什么样：三个真实位置

**（1）插件的激活是异步的**——`apply` 返回未来，内核在 fiber 的 `Loading` 期间把它 `await`：

```rust
// 只是片段：crates/cordis-core/src/fiber.rs:826
let outcome = guard_result(apply(ctx, config.clone())).await;
```

`guard_result`（`kernel.rs:384`）包一层 `catch_unwind`：插件 `apply` 里 panic 不许穿到内核，
而是变成一个 `Err(plugin.panicked)`。

**（2）异步 effect 的 setup 也是异步的**——`ctx.effect_async` 接一个未来
（`crates/cordis-core/src/context.rs:394`），它的 setup 任务被 `Box::pin` 成
`LocalBoxFuture<'static, ()>`（`effect.rs:758-791`）。

**（3）Fiber 的转移是一段 async**——`drive_transitions`（`fiber.rs:727`）是一个
`async fn`，里面 `await` 卸载与激活；它由 `inertia_task`（`fiber.rs:992`）`Box::pin` 起来。

## 4.6 关键一问：谁在驱动它？

这是本仓库最核心的一条设计，值得单独一节。

**问题**：`cordis-core` 里到处是「`await` 一下队列里的任务」。但 core 不依赖 tokio，也不带任何
运行时——**这些 future 是谁在 poll？**

**答案（设计决定 D-M1-15）**：内核只声明一个单方法 trait，把「驱动」这件事外包出去：

```rust
// 只是片段：crates/cordis-core/src/kernel.rs:43-50
pub trait LocalSpawner {
    fn spawn_local(&self, task: LocalBoxFuture<'static, ()>) -> Result<(), CordisError>;
}
```

宿主（或者测试）实现它、注入进去（`Context::root_with_spawner`，`context.rs:131`）。
**注意注入的是 `Rc<dyn LocalSpawner>`，内核只留 `Weak`**（`kernel.rs:76`）：宿主把 `Rc`
丢了，内核就退回「没有执行器」。

于是「谁在驱动」有三种情形，代码里都写着：

| 情形 | 谁 poll 这一轮 | 在哪能看到 |
| --- | --- | --- |
| 装了执行器 | 执行器队列里的任务（`cordis-runtime` 的 LocalSet） | `fiber.rs:562-590` 的 `schedule` |
| 没装执行器 | **等待的人自己**：`await_settled` / `restart` / `update` / `dispose` 里那个等待点 | `fiber.rs:661-707` 的 `settled` |
| 测试里 | 测试自己的小驱动（`crates/cordis-core/tests/support/mod.rs` 的 `TestDriver`） | 测试文件里的 `drive` / `block_on` |

第二行是初读最反直觉的地方，所以本仓库在 `crates/cordis-core/src/lib.rs:106-117` 专门写了
`block_on` 的原型。这段在仓库的文档测试里，**可由 cargo test 直接运行**：

```rust
// 只是片段：按 crates/cordis-core/src/lib.rs:106-117 改写（把模块路径写全，便于单独看）
fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    struct Noop;
    impl std::task::Wake for Noop {
        fn wake(self: std::sync::Arc<Self>) {}
    }
    let waker: std::task::Waker = std::sync::Arc::new(Noop).into();
    let mut cx = std::task::Context::from_waker(&waker);
    let mut fut = Box::pin(fut);
    // 上限 + panic：语义一变要报错，而不是把 doctest 挂死。
    for _ in 0..10_000 {
        if let std::task::Poll::Ready(value) = fut.as_mut().poll(&mut cx) {
            return value;
        }
    }
    panic!("block_on: 未来在 10000 次轮询内没有完成");
}
```

测试侧的小驱动更「真」：`crates/cordis-core/tests/support/mod.rs:63` 的 `poll_until_woken`
**只在被 wake 时才复 poll**——用它就是为了防止「该 wake 却没 wake」的 bug 被无条件重试掩盖。
这也是为什么本仓库的每个等待原语都得老老实实注册 waker。

### 「谁驱动谁持有」——理解所有权就通了

- 有执行器时：这一轮的 future **交给执行器队列**，任务归队列所有。所以 `schedule` 里只
  构造 `InertiaDriver` 就 `spawn_on` 出去，不往 fiber 里存（`fiber.rs:549-596`）。
- 没有执行器时：**等待方拿着**那个 future 自己 poll（`fiber.rs:661-707` 的 `settled` 里
  `driver = Some(InertiaDriver::new(...))`）。

两边都不能把 future 存进 fiber 自己身上——否则就是第 03 章说的强环。本仓库的注释把这条反复写：
「没有任何长期对象存它」（`fiber.rs:992` 上面那段注释）。

## 4.7 两个容易误解的点

1. **`await` 不是「等待时间过去」**。它只是「这个东西还没好，我先让出，等 wake 了再来」。
   本仓库几乎所有 `await` 都是等一个 `Signal`（`Signal::wait` 返回一个 Future，见
   `kernel.rs:310-340`）。
2. **`impl Future` 返回的东西不一定是异步工作**。比如 `Fiber::await_settled` 返回的未来，
   在没有执行器时它自己会去「驱动」转移——**它的 poll 里会发生很多同步的事**
   （`fiber.rs:664-705` 那个 `poll_fn` 循环）。所以「调用它」与「poll 它」是两件事。

## 4.8 动手练

1. 跑一遍 4.1 的 `Countdown`。把 `cx.waker().wake_by_ref();` 删掉再跑：在这个最小执行器里
   仍然能跑完（因为它无条件循环再 poll），但说出为什么在真实执行器里会挂住。
2. 跑一遍 4.4 的 `choose`。把 `Box::pin` 去掉试试，看编译器怎么骂（体会「匿名类型各不相同」）。
3. 打开 `crates/cordis-core/src/kernel.rs:271-327` 的 `Signal`，指着代码说：哪个字段是 waker 表？
   `fire` 为什么在借用之外才 `wake()`？
4. 打开 `crates/cordis-core/src/fiber.rs:661`，读 `settled` 的注释，用自己的话回答：
   「没有执行器时，谁在 poll 这一轮转移？」

## 4.9 小结

- `Future` 不会自己跑，必须有人 `poll`；`Pending` + `Waker` 是「还没好、好了叫我」。
- `async` / `await` 是语法糖：`async` 造 Future，`await` 在没好时让出。
- `Box::pin` 两用：钉住地址 + 统一类型；本仓库的别名是 `LocalBoxFuture`。
- 本仓库把所有「谁来驱动」外包给 `LocalSpawner`（一个单方法 trait）：有执行器交给它，
  没有就由等待点自己驱动；两份都由「谁持有那一段 future」决定，避免强环。
- 本仓库的 waker 注册在 `Signal` 里（`kernel.rs:317`），`fire` 时逐个唤醒。

下一章：[05 卡 1（上）：内核六件、Context 树、Effect 与日志](05-card1-context-and-effects.md) —— 开始读真代码。