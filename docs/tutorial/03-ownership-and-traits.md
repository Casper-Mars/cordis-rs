# 03 Rust 基础（下）：所有权、Rc / RefCell、闭包、trait、类型擦除

> 本章目标：讲清 Rust 最「不像别的语言」的几件事。读完你能看懂本仓库里那些看起来吓人的
> 写法：`Rc<RefCell<Vec<Rc<EffectNode>>>>`、`Rc<dyn Fn(&T) -> Result<(), CordisError>>`、
> `Weak<dyn LocalSpawner>`、`downcast::<T>()`。
> 这些不是炫技，每一条都为了一个具体的目的：**这个内核是单线程的、共享状态的、还要能保证
> 「注册了就一定清得掉」**。

## 3.1 所有权：一个值只有一个主人

Rust 不用垃圾回收（GC），它靠「所有权」在编译期管内存。三条规则：

1. 每个值有**且只有一个**主人（一个变量）。
2. 主人离开作用域（比如函数结束），值就被释放。
3. 把值赋给别人 = **所有权转移**（move），原主人就不能再用了。

```rust
fn main() {
    let owned = String::from("cordis");
    let moved = owned;                 // 所有权从 owned 转给了 moved
    // println!("{owned}");            // ← 打开这行会编译报错：owned 已经被搬走了
    println!("{moved}");               // 现在只有 moved 能用

    let text = String::from("scoped");
    let copy = text.clone();           // .clone() = 深复制一份，两个都能用
    println!("{text} {copy}");
}
```

（**可直接运行**）。

有两类类型「赋值不搬走」：

- `Copy` 类型：整数、`bool`、`&T` 这类「复制一份没成本」的。本仓库的 `Label(u64)`、
  `FiberState`、`ErrorCode` 都 `#[derive(Copy)]`，所以处处能直接写
  `root.provide(key, ...)` 而不用 `key.clone()`（`ServiceKey<T>` 也是 `Copy`，
  `crates/cordis-core/src/service.rs:95`）。
- `Rc<T>` 这类「共享所有权」的（3.3 节）：`.clone()` 不复制内容，只是把**共用同一个值的人
  数 +1**。

## 3.2 借用：`&` 与 `&mut`

不把值搬走，只想「看一眼」或「改一下」，就用**借用**：

```rust
fn length(text: &String) -> usize {     // & = 只要看，不拿走
    text.len()
}

fn push_char(text: &mut String) {       // &mut = 可改，但同样不拿走
    text.push('!');
}

fn main() {
    let mut text = String::from("cordis");
    println!("{}", length(&text));      // 借出去看
    push_char(&mut text);               // 借出去改
    println!("{text}");                 // cordis!
}
```

（**可直接运行**）。

借用检查器（编译器的一部分）盯两条：

- **同一时刻，要么多个只读借用，要么一个可写借用**（不能在改的时候还让别人看）。
- **借的东西不能比借的用户活得短**。

这两条读代码时你会经常遇到「为什么这里要 `.clone()`」。答案通常是：借用还没结束，就得用值了。

**一个真实例子**：`crates/cordis-core/src/fiber.rs:420-422` 有一句注释：

```text
先把名字克隆出来再循环：dependency → check_ok 会调用户的可用性谓词，不能在 inject 借用里跑对外回调
（设计 §11.3 D-1；谓词重入 Fiber::add_inject 会 RefCell panic）。
```

翻译：代码正在「借用」`inject` 这个字段的时候，不能去调可能反过来改 `inject` 的代码。
解决办法是把要用的名字**先克隆一份**再循环。所以那一行是：

```rust
// 只是片段：crates/cordis-core/src/fiber.rs:422
let names: Vec<ServiceName> = self.inject.borrow().names().map(Rc::from).collect();
```

## 3.3 Rc：多人共用同一个主人

`Rc<T>`（reference counting，引用计数）解决的问题是：**一个值不止一个人要**。
`Rc::clone(&x)` 得到的是「同一个值」的又一张票；引用计数变成 0 才释放。

```rust
use std::rc::Rc;

fn main() {
    let shared: Rc<u32> = Rc::new(42);
    let ticket = Rc::clone(&shared);     // 不是复制 42，是「多一个人持有」
    assert_eq!(*shared, *ticket);        // 解引用看里面的值
    println!("{}", Rc::strong_count(&shared));   // 2：两个人拿着
}
```

（**可直接运行**）。

本仓库几乎所有共享的东西都是 `Rc`：`Context` 是 `Rc<ContextNode>` 的薄壳
（`crates/cordis-core/src/context.rs:95-97`）、`Fiber` 是 `Rc<FiberCell>` 的壳
（`fiber.rs:1094-1096`）、内核状态 `KernelState` 也是 `Rc`（`kernel.rs:86`）。
`Context` 与 `Fiber` 都 `#[derive(Clone)]`——克隆它们只是多一张票，不是复制状态。

### `!Send`：Rc 只许在单线程里用

`Rc` 的计数不是线程安全的，所以它（以及本仓库所有状态）都是 **`!Send`**（不能跨线程发送）。
这是设计有意选的：**整个内核只在一个线程上跑**，需要并行就多开几个 Runtime。看
`crates/cordis-core/src/lib.rs:10-15` 的模块注释，那里把这个决定写得很明白。

## 3.4 RefCell 与 Cell：运行时可变的内部状态

`Rc<T>` 只能给你**只读**的共享（因为多个只读借用同时存在是允许的）。要改怎么办？
Rust 给了一个「把借用检查推迟到运行时」的容器：

- `RefCell<T>`：`borrow()` 拿只读借用，`borrow_mut()` 拿可写借用。**违反规则不会编译报错，
  而是运行时 panic**（"already borrowed"）。
- `Cell<T>`：不用借用的读写容器。**`get()` 要求 `T: Copy`**（本仓库拿它存 `u64`、`bool`、
  `Option<u64>` 这类小值）；`set()` 对任意 `T` 都能用。

```rust
use std::cell::RefCell;
use std::rc::Rc;

fn main() {
    let counter = Rc::new(RefCell::new(0u32));
    let other = Rc::clone(&counter);
    *counter.borrow_mut() += 1;             // 改
    *other.borrow_mut() += 1;               // 另一个持有者也能改
    println!("{}", other.borrow());         // 2
    // let a = counter.borrow();            // ← 打开这两行会 panic：
    // let b = counter.borrow_mut();        //    「借一次又借一次」
}
```

（**可直接运行**，panic 那两行注释掉了）。

本仓库的组合基本是 `Rc<RefCell<...>>`：

| 真实字段 | 在哪 | 意思 |
| --- | --- | --- |
| `log_sink: RefCell<Option<Rc<dyn LogSink>>>` | `kernel.rs:77` | 内核持有的 sink，可以随时换（`install_log_sink` 会 `borrow_mut()`） |
| `hooks: RefCell<Vec<Rc<HookEntry>>>` | `event.rs:454` | 事件总线里的勾子表 |
| `effects: RefCell<Vec<Rc<EffectNode>>>` | `fiber.rs:128` | 一个 fiber 的顶层 effect 列表 |
| `committed` / `epoch` / `inject` | `fiber.rs:138-149` | fiber 的依赖与状态 |
| `uid: StdCell<Option<u64>>` | `fiber.rs:119` | 用 `Cell` 存一个小值（`StdCell` 只是 `std::cell::Cell` 的别名，见 `fiber.rs:12`） |

两条读码经验：

1. **看到 `x.borrow()` 就知道「这里在借用内部状态」**。如果这一段里还要调会重入你自己的
   方法，就要像 3.2 节说的那样「先借用完 / 先克隆，再回调」。
2. **看到 `borrow_mut()` 之后就 `drop()` 或限定作用域**，是仓库的常见写法。比如
   `crates/cordis-core/src/service.rs:166-181` 的 `check_ok`：先 `catch_unwind` 跑谓词，再记日志。

## 3.5 Weak：打断「你指我、我指你」的环

`Rc` 是**强引用**：只要有人拿着，值就不释放。如果 A 强持 B、B 又强持 A，两边永远到不了 0
——内存泄漏。所以还有**弱引用** `Weak<T>`：它**不增加**计数，要用的时候 `upgrade()` 一下
（主人没了就拿到 `None`）。

本仓库为了避开环，做了很多设计，值得专门看一眼：

- **内核只持 `Weak<dyn LocalSpawner>`**（`kernel.rs:71-76`）。注释里写清了为什么：如果内核强持
  执行器，而执行器队列里正好排着一条「带着 `Context` 的任务」，就凑成
  `ctx → ContextNode → kernel → spawner → 队列 → 任务 → ctx` 的环，**整棵树谁都放不掉**。
- **fiber 在多个地方被 `Weak` 持有**：`Impl.provider: Weak<FiberCell>`（`service.rs:113`）、
  `EffectNode.owner: Weak<FiberCell>`（`effect.rs:311`）、`PluginRuntime.fibers:
  Vec<Weak<FiberCell>>`（`fiber.rs:70`）。
- **根上下文用 `Rc::new_cyclic` 造**（`context.rs:140`）：根节点里要放一个「指向自己」的
  fiber，构造时先用一个占位的 `Weak` 顶替，造完再填上。

小例子：

```rust
use std::rc::{Rc, Weak};
use std::cell::RefCell;

struct Child {
    parent: Weak<RefCell<Option<String>>>,   // 弱引用：不延长父的寿命
}

fn main() {
    let parent = Rc::new(RefCell::new(Some(String::from("root"))));
    let child = Child { parent: Rc::downgrade(&parent) };
    assert_eq!(child.parent.upgrade().unwrap().borrow().as_deref(), Some("root"));

    drop(parent);                                  // 主人没了
    assert!(child.parent.upgrade().is_none());     // 弱引用跟着失效
}
```

（**可直接运行**）。`Rc::downgrade(&x)` 造弱引用，`weak.upgrade()` 试着升级回 `Rc`，
`Option<Rc<...>>` 形式——这就是 `kernel.spawner()` 里 `self.spawner.as_ref().and_then(Weak::upgrade)`
那一行的来历（`kernel.rs:112-114`）。

## 3.6 闭包：临时造的小函数

闭包 = 能「捕获」周围变量的匿名函数，写法是 `|参数| 表达式`。

```rust
fn main() {
    let prefix = String::from("hi");
    // move：把 prefix 的所有权搬进闭包里（闭包活得比这个作用域久时就必需）
    let greet = move |who: &str| format!("{prefix} {who}");
    println!("{}", greet("cordis"));

    // 闭包可以当参数传
    apply(3, |n| println!("收到 {n}"));
}

fn apply(n: u32, f: impl Fn(u32)) {
    f(n);
}
```

（**可直接运行**）。

闭包按「它怎么用捕获的东西」分三种，写参数时看到的三个 trait：

| 写法 | 含义 | 仓库里的例子 |
| --- | --- | --- |
| `impl Fn(&T) -> ...` | 只读用，能调多次 | `Hook::plain` 的回调约束（`event.rs:218`） |
| `impl FnOnce(&EffectScope) -> ...` | 只保证能调**一次**（可能把东西搬走） | `Context::effect` 的 `init`（`context.rs:380`） |
| `impl FnOnce() + 'static` | 无参、调一次、活得够久 | `Disposer::from_fn` 的清理闭包（`effect.rs:64`） |

`+ 'static` 的意思是「这个闭包里借不到短命的东西」——它捕获的所有东西要么是 `move` 进来的，
要么是 `'static` 的常量。所以你会看到这样的写法（`crates/cordis-core/src/fiber.rs:1438-1443`）：

```rust
// 只是片段：crates/cordis-core/src/fiber.rs:1438-1443（与源文件逐行一致，未加注释）
let owned = {
    let handle = child.clone();
    Disposer::from_future(async move {
        handle.dispose().await;
    })
};
```

读法：`child` 是上面造出来的子 fiber 句柄（`fiber.rs:1436` 的 `let child = Fiber { cell:
cell.clone() };`）。第 1439 行的 `let handle = child.clone();` 把句柄克隆一份交给 `async move`
——`child` 在后面发布 `internal/plugin` 时还要再用（`fiber.rs:1454` 的 `child.clone()`），所以
不能把它整个搬进闭包，得多克隆一张票（`Rc::clone` 不复制内容，只是引用计数 +1——就是 3.3 节讲的那件事）。

## 3.7 trait：接口、默认方法、关联类型

`trait` 就是「类型必须会做的事」的清单。它接近别的语言的 interface。

```rust
/// 契约定在这里（简化自 cordis-core/src/logger.rs:57-60）
trait LogSink {
    fn log(&self, record: &str);
}

/// 任何一个类型实现它（简化自 hello 示例里的 RecordingSink）
struct Collect {
    messages: std::cell::RefCell<Vec<String>>,
}

impl LogSink for Collect {
    fn log(&self, record: &str) {
        self.messages.borrow_mut().push(record.to_string());
    }
}

fn main() {
    let sink = Collect { messages: Default::default() };
    sink.log("hi");
    println!("{:?}", sink.messages.borrow());
}
```

（**可直接运行**）。

本仓库四个最重要的 trait，读代码必须认得：

| trait | 在哪 | 谁会实现它 |
| --- | --- | --- |
| `Plugin` | `crates/cordis-core/src/plugin.rs:19` | 每个插件（`HelloPlugin`、文档里的 `Greeter`） |
| `Config` | `crates/cordis-core/src/config.rs:10` | 插件的配置类型（`serde_json::Value` 也实现了，见 `config.rs:28`） |
| `LogSink` | `crates/cordis-core/src/logger.rs:57` | 宿主的日志消费端 |
| `LocalSpawner` | `crates/cordis-core/src/kernel.rs:43` | 执行器（`cordis-runtime` 的 `TokioSpawner`：`runtime.rs:93`） |

`Plugin` 特别值得看一眼，因为它**带关联类型**和**默认方法**：

```rust
// 只是片段：crates/cordis-core/src/plugin.rs:19-37
pub trait Plugin: Sized + 'static {
    type Config: Config;                       // 关联类型：每个插件自己指定配置类型

    fn name(&self) -> &str;                    // 必须实现

    fn inject(&self) -> Inject {               // 默认方法：不写就用这个（= 没有依赖）
        Inject::none()
    }

    fn apply(
        self: Rc<Self>,                        // 注意不是 &self：内核共享着同一个 Rc
        ctx: Context,
        config: Self::Config,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>>;  // 返回异步（04 章讲）
}
```

`self: Rc<Self>` 这种写法叫「任意 self 类型」：`apply` 需要「别人还在共享我」的同时把我的能力
用掉，所以内核传进来的是 `Rc<Self>`。第一次见会觉得怪，读成「收到一份自己的 Rc 句柄」就行。

### 泛型：`<T>` 是「先留个占位」

```rust
// 真实的类型长这样：cordis-core/src/service.rs:67-70
pub struct ServiceKey<T> {
    name: &'static str,
    marker: std::marker::PhantomData<fn() -> T>,   // 只是「记着我关心 T」的占位，不占内存
}

fn main() {
    let clock: ServiceKey<u32> = ServiceKey { name: "clock", marker: std::marker::PhantomData };
    println!("{}", clock.name);
}
```

（**只是片段**：真实代码里 `ServiceKey::new("clock")` 是 `const fn`，字段也是私有的。）

`PhantomData` 只在「我在类型上写了 `T` 但字段里没有 `T` 的时候」用一下，让编译器知道这个类型
和 `T` 有关。读代码时忽略它就行。

## 3.8 类型擦除：`dyn Trait` 与 `downcast`

内核要能**同时装下各种类型的服务**（`u32`、`String`、`Formatter`……），而「装异类」的容器
需要擦掉具体类型：

- `Rc<dyn Any>`：「装着某个类型的东西，类型名被擦掉了」。它只有一个本事：`downcast::<T>()`
  试着把它变回 `T`（变不回来就返回 `Err`）。
- `Rc<dyn LogSink>`：「一个实现了 LogSink 的东西」，调 `log` 时按 trait 分派。

```rust
use std::any::Any;
use std::rc::Rc;

fn main() {
    let erased: Rc<dyn Any> = Rc::new(7u32);       // 擦掉类型存进去
    assert!(erased.downcast_ref::<u32>() == Some(&7));
    assert!(erased.downcast_ref::<String>().is_none());  // 类型不对就是 None

    let erased2: Rc<dyn Any> = Rc::new(String::from("s"));
    match erased2.downcast::<String>() {           // 拿走所有权地拆
        Ok(value) => println!("{}", *value),
        Err(_) => println!("不是 String"),
    }
}
```

（**可直接运行**）。

（`downcast_ref::<u32>()` / `downcast::<String>()` 里那对尖括号是 **turbofish**：在调用点把泛型
参数写出来，见 02 章 2.5 与 2.10 的速查表。）

本仓库里的三处用法，认一下就好：

| 用法 | 在哪 | 干什么 |
| --- | --- | --- |
| `Context::get` 的最后一步 `.downcast::<T>().ok()` | `context.rs:342` | 把服务表里存的值变回你请求的类型 `T` |
| `InterceptValue = Rc<dyn Any>` | `context.rs:43` | intercept 配置值是任意类型，由服务自己解释 |
| `apply: Option<ApplyFn>`（`Rc<dyn Fn(Context, Rc<dyn Any>) -> ...>`） | `fiber.rs:58-59` | 插件体被擦掉，内核只按「一个函数」调用它 |

最后那个要注意：`Rc<dyn Fn(...) -> ...>` 里的 `Fn` 也是 trait（闭包 trait），所以这是一个
「装着某个闭包的对象」。`crates/cordis-core/src/fiber.rs:1499-1510` 就是用它把 `Plugin` 的
`apply` 擦成内核认识的形状。

## 3.9 动手练

1. 写一个 `Rc<RefCell<Vec<String>>>` 的小程序：两个持有者各自往里 `push` 一条，最后打印。
   再故意在 `borrow()` 还没 `drop` 时 `borrow_mut()`，看 panic 消息长什么样。
2. 写一个 `Weak` 的例子：`parent` 被 `drop` 后，`weak.upgrade()` 变 `None`。
3. 给一个自己的结构体实现 `LogSink`（照 3.7 的例子），然后读 `crates/cordis-core/src/logger.rs:129-146`
   的 `emit`：说说为什么 `Logger` 会把 sink 先 `clone` 出来再调（提示：`borrow` 与回调）。
4. 打开 `crates/cordis-core/src/kernel.rs:63-83` 的 `KernelState`，数一数它有几个 `Rc` /
   `RefCell` / `Weak` 字段，并说出 `spawner` 为什么必须是 `Weak`。

## 3.10 小结

- 所有权：值只有一个主人，赋给别的变量就搬走；想「不搬走只看 / 只改」用 `&` / `&mut`。
- `Rc<T>`：多人共享同一个值（单线程，克隆不加副本）；`Weak<T>`：不延长寿命的弱引用，
  用来打断环。内核里「环」是最常被注释解释的东西。
- `RefCell<T>`：运行时借用检查的可变容器，配 `Rc` 成了本仓库的标准状态写法
  （`Rc<RefCell<...>>`）；`Cell<T>` 用来放小值。
- 闭包 = 能捕获环境的小函数，`move` 把捕获物搬进去；参数约束常见 `impl Fn` / `impl FnOnce` + `'static`。
- trait = 接口；带默认方法（`Plugin::inject`）与关联类型（`Plugin::Config`）。
- `Rc<dyn Any>` + `downcast` 是内核「装异类」的办法；`Rc<dyn LogSink>` 之类是按 trait 分派。

下一章：[04 异步与「谁在驱动」](04-async-and-futures.md) —— 讲清 `Future`、`poll`、`async`、
`LocalBoxFuture`，以及「谁在驱动它」这个问题。
