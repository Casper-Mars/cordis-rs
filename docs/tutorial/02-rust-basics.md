# 02 Rust 基础（上）：语法、类型、错误处理、模块、测试

> 本章目标：把读懂本仓库 M1 代码要用的**语法层**知识一次讲完。
> 偏「内存怎么管」的所有权、借用、`Rc` / `RefCell`、trait / 泛型、闭包在
> [03 章](03-ownership-and-traits.md)；异步在 [04 章](04-async-and-futures.md)。

本章每个概念都配一个**能跑的最小例子**（完整程序，放进 `src/main.rs` 就能 `cargo run`），
再告诉你这个写法在本仓库里长在哪。

## 2.1 变量、类型、可变性

Rust 里的变量默认**不能改**。要改就加 `mut`（mutable 的缩写）。

```rust
fn main() {
    let count = 3;              // 不改的变量：类型由 3 推断成 i32
    let mut total = 0;          // 要改：必须写 mut
    total += count;             // 现在可以改了
    let name: &str = "cordis";  // 显式写类型：&str 是「借来的字符串」
    let owned: String = String::from("cordis"); // String 是自己拥有的字符串
    println!("{name} {owned} {total}"); // 花括号里写变量名就是插值
}
```

（**可直接运行**）。

三件事要记住：

- **类型大多能推断，但以显式为准**。本仓库的公开函数几乎都写全了类型（`pub fn isolate(&self,
  name: ServiceName, label: Option<Label>) -> Context`），你读接口就靠这些类型。
- **`&str` 和 `String` 不一样**：`&str` 是「借用的一段文本」，`String` 是「自己拥有的、可以
  改长的文本」。本仓库里服务名是 `Rc<str>`（`crates/cordis-core/src/context.rs:25`），
  日志消息是 `String`（`LogRecord.message`，`crates/cordis-core/src/logger.rs:49`）。
- **改一个东西就要它是「可变借」**：后面 03 章会说清 `&mut`。

本仓库会碰到的几个基础类型：

| 写法 | 意思 | 仓库里的例子 |
| --- | --- | --- |
| `u64` | 64 位无符号整数 | fiber 的 `uid`、effect 的 `seq` |
| `u32` | 32 位无符号整数 | hello 里 `Greeter.greeted` |
| `usize` | 「长度」用的整数 | `Vec::len()`、`event_hook_count()` |
| `bool` | 真 / 假 | `HookOptions.is_global()` |
| `Option<T>` | 可能有、可能没有 | `Context::get` 返回 `Option<Rc<T>>` |
| `Result<T, E>` | 成功有值 / 失败有因 | `Context::effect` 返回 `Result<Disposer, CordisError>` |
| `Vec<T>` | 可增长的数组 | 事件总线的 hook 列表 |
| `HashMap<K, V>` | 键值表 | 服务表 `by_label: HashMap<Label, Rc<Impl>>` |

表里 `Option<T>` / `Result<T, E>` / `Vec<T>` / `HashMap<K, V>` 的**尖括号里是类型占位**：
`T`、`E`、`K`、`V` 现在还不是具体类型，等你去用的时候再填（比如 `Option<u32>`）。这种「先留个
占位」的写法叫**泛型**，03 章 3.7 节会细讲；现在你只要会把 `Option<u32>` 读成「装着 `u32`
的 Option」就行。

## 2.2 函数：参数、返回值、最后一行的值

```rust
fn add(a: i32, b: i32) -> i32 {
    a + b          // 没有分号：这一行的值就是函数的返回值
}

fn shout(n: i32) -> i32 {
    let doubled = add(n, n);  // 有分号：这是一条语句，不是返回值
    doubled * 2               // 最后一行没分号，才是返回值
}

fn main() {
    println!("{} {}", add(1, 2), shout(3));  // "3 12"
}
```

（**可直接运行**）。

Rust 没有 `return` 关键字也照样能返回：**函数体最后一行没有分号，它的值就是返回值**。
也可以显式写 `return x;`（提前返回时用得多）。

本仓库里到处都是这种写法，比如：

- `crates/cordis-core/src/context.rs:195`：`pub fn extend(&self) -> Context { self.child(None, None) }`
  就是把 `child(...)` 的结果直接当返回值。
- `crates/cordis-core/src/kernel.rs:112`：`spawner(&self)` 的最后一行
  `self.spawner.as_ref().and_then(Weak::upgrade)` 就是返回值。

## 2.3 struct：把几个字段捆成一个东西

`struct` 是「自定义的复合类型」。两种写法都要认识：

```rust
/// 元组结构体：只有一个字段，字段没有名字（真实代码里的 `Label` 就是 `struct Label(u64)`）
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Label(u64);

/// 带命名字段的结构体
struct Formatter {
    prefix: String,
}

impl Formatter {
    /// 关联函数：没有 self，用 Formatter::new(...) 调
    fn new(prefix: &str) -> Self {
        Self { prefix: prefix.to_owned() }
    }

    /// 方法：第一个参数是 &self（只读借用自己），用 f.greet(...) 调
    fn greet(&self, who: &str) -> String {
        format!("{} {who}", self.prefix)
    }
}

fn main() {
    let label = Label(7);
    println!("{}", label.0);                  // 元组结构体用 .0 取字段
    let f = Formatter::new("hello");
    println!("{}", f.greet("world"));         // "hello world"
}
```

（**可直接运行**）。

要点：

- `#[derive(...)]`：让编译器自动生成一些实现。`Clone`（可复制一份）、`Copy`（赋值时直接
  复制而不是「转移所有权」）、`Debug`（`:?}` 打印）、`PartialEq` / `Eq`（能 `==` 比较）、
  `Hash`（能当 `HashMap` 的键来查）。本仓库的 `Label` 就带这一行
  （`crates/cordis-core/src/context.rs:28-29`）。
- `impl X { ... }`：给类型 X 加函数。第一个参数是 `self` / `&self` / `&mut self` 的叫**方法**，
  否则叫**关联函数**。
- `Self`：在 `impl` 块里指「正在实现的这个类型」。
- `prefix.to_owned()`：把 `&str` 复制成自己拥有的 `String`（`Formatter` 的字段是 `String`，
  直接存借来的 `prefix` 活不过函数，所以要复制一份）。
- `Formatter` 那段就是 `crates/cordis-runtime/examples/hello.rs` 里 `Formatter` 的简化版
  （真实文件第 54–71 行）。

## 2.4 enum 与 match：六种状态怎么表达

`enum` 是「只能是这几种之一」的类型。它比别的语言的枚举强：**每一支都能带自己的数据**。

```rust
/// 本仓库 fiber 的六态（简化自 cordis-core/src/fiber.rs:40-55）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FiberState {
    Pending,
    Loading,
    Active,
    Failed,
    Unloading,
    Disposed,
}

fn describe(state: FiberState) -> &'static str {
    match state {
        FiberState::Pending => "等依赖",
        FiberState::Loading => "正在激活",
        FiberState::Active => "已激活",
        FiberState::Failed => "失败",
        FiberState::Unloading => "正在卸载",
        FiberState::Disposed => "已销毁",
    }
}

fn main() {
    println!("{}", describe(FiberState::Pending));
}
```

（**可直接运行**）。

`match` 是 Rust 的「分支选择」，规则比 `if` 严：

- **必须穷尽**：`FiberState` 有 6 支，你就得写 6 条，或者用 `_` 兜底。少写一支编译器就报错。
  这正是本仓库敢用枚举表达状态机的原因——「漏了一个状态」编译期就发现。
- **可以解构带数据的枚举**。真实的 `Epoch` 有一支带数据（`crates/cordis-core/src/fiber.rs:106`）：

```rust
enum Epoch {
    Inactive,                       // 没有就绪
    Active { revision: u64, deps: Vec<u64> },  // 就绪：带两个字段
}

fn is_active(epoch: &Epoch) -> bool {
    match epoch {
        Epoch::Active { .. } => true,   // `..` = 这两个字段我不关心
        Epoch::Inactive => false,
    }
}
```

（**只是片段**：`Epoch` 在真实代码里是 `pub(crate)` 的，你不能从外面用它；这里只演示语法。）

真实的同义写法在 `crates/cordis-core/src/fiber.rs:111-115`：`Epoch::is_active` 用
`matches!(self, Epoch::Active { .. })`——`matches!` 是只判真假的 `match` 缩写。

### 一个必须知道的细节：#[non_exhaustive]

`crates/cordis-core/src/error.rs:12` 的 `ErrorCode` 上有一行 `#[non_exhaustive]`。意思是
「这个枚举以后可能会加新值」。外面的人匹配它时**必须留一个 `_` 分支**（不能穷尽），这样以后
加了新错误码，别人的旧代码不会突然编不过。仓库根 `AGENTS.md` 里也写了这条约定。

## 2.5 Option、Result 与 `?`

Rust 没有 `null`。可能没有的东西就用 `Option<T>`：`Some(值)` 或 `None`。
会失败的操作就用 `Result<T, E>`：`Ok(值)` 或 `Err(错误)`。

```rust
/// 找得到就返回 Some，找不到返回 None
fn find(present: bool) -> Option<u32> {
    if present { Some(7) } else { None }
}

fn main() {
    match find(true) {
        Some(v) => println!("找到 {v}"),
        None => println!("没有"),
    }
    // 只有「我确定它在」时才用的两个简写：
    let value = find(true).unwrap();          // 没有就 panic（程序崩）
    let fallback = find(false).unwrap_or(0);  // 没有就给个默认值
    println!("{value} {fallback}");
}
```

（**可直接运行**）。

处理 `Result` 最常用的两招：

```rust
use std::num::ParseIntError;

fn parse(raw: &str) -> Result<u32, ParseIntError> {
    raw.parse::<u32>()
}

/// `?`：如果上一步是 Err，就把 Err 直接返回出去（早退）；是 Ok 就取出里面的值
fn doubled(raw: &str) -> Result<u32, ParseIntError> {
    let n = parse(raw)?;
    Ok(n * 2)
}

fn main() {
    assert_eq!(doubled("21"), Ok(42));
    assert!(doubled("x").is_err());
    println!("ok");
}
```

（**可直接运行**）。

顺手认识一个写法：`raw.parse::<u32>()` 里的 **`::<u32>`** 叫 **turbofish**——在**调用点**
把泛型参数指定出来。`parse` 本身要返回「某种类型」，靠这个 `::<u32>` 告诉编译器「就要 `u32`」。
本仓库里同类的写法有 `.downcast::<T>()`、`Hook::query::<R, _>(...)`、`TypeId::of::<P>()`；
尖括号里的 `_` 是「这个让编译器推」。2.10 的速查表里也记了这一行。

两个关键点：

- **`?` 会自动把错误类型转成当前函数的错误类型**，前提是存在一个 `From` 转换。本仓库就有：
  `crates/cordis-core/src/error.rs:131` 给 `CordisError` 实现了 `From<ConfigError>`，所以
  `Config::validate` 返回的 `ConfigError` 可以 `?` 进 `Result<_, CordisError>` 的函数。
- `?` 用在 `Option` 上也行（失败就是 `None` 早退）。真实的例子：`crates/cordis-core/src/context.rs:341`
  里 `let impl_ = service::resolve(self, key.name())?;`——`get` 返回 `Option`，这一行 `?` 掉了。

### 别把 `unwrap` 当默认写法

本仓库只在「**不可能失败**，失败就是代码有 bug」的地方 `expect`（带消息的 `unwrap`），比如
`crates/cordis-core/src/lib.rs:45` 的文档测试里 `root.on(ping, ...).expect("注册监听")`。库代码里
几乎不用 `unwrap`：会失败的路径都返回 `Result`，让调用方决定。

## 2.6 本仓库的错误模型：`ErrorCode` + `CordisError`

这是 02 章最重要的一节：以后读代码时你会在每个 `Err` 上看到它。

```rust
/// 错误码（真实代码：crates/cordis-core/src/error.rs:13-34，有 10 支）
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
enum ErrorCode {
    LifecycleInactiveEffect,
    LifecycleInactiveContext,
    LifecycleServiceConflict,
    LifecycleEventSignatureConflict,
    LifecycleEventSignatureMismatch,
    LifecycleWrongThread,
    PluginInvalid,
    PluginPanicked,
    ConfigInvalid,
    Internal,
}

/// 统一错误类型（真实代码：error.rs:68-75）
#[derive(Clone, Debug, PartialEq, Eq)]
struct CordisError {
    code: ErrorCode,       // 稳定可机读
    message: String,       // 给人读
    details: Vec<String>,  // 补充信息
}
```

（**只是片段**：真实类型是 `pub` 的、带 `#[non_exhaustive]`，字段也是公开的。）

它有两层：

1. **`code` 是给程序看的**。`ErrorCode::as_str()`（`error.rs:38-51`）把每一支变成一个稳定的字符串：
   `"lifecycle.inactive_effect"`、`"plugin.panicked"`…… 这些字符串是**契约**（设计 §7.3），
   外部按它判断「哪一类错」，不要按 `message` 的文案猜。
2. **`message` 与 `details` 是给人看的**。`CordisError::with_detail()`（`error.rs:89`）可以追加细节。

三个配套实现看着像魔法，其实各管一件事：

| 实现 | 在哪 | 作用 |
| --- | --- | --- |
| `impl fmt::Display for CordisError` | `error.rs:95` | 决定 `println!("{err}")` 打出来的样子：`code: message (detail…)` |
| `impl std::error::Error for CordisError` | `error.rs:105` | 「这是一个标准错误」，可进各种错误处理工具 |
| `impl From<ConfigError> for CordisError` | `error.rs:131` | 让 `?` 能把 `ConfigError` 自动转成 `CordisError`（码变 `config.invalid`） |

看个真实用法（`crates/cordis-core/src/fiber.rs:1270-1276`）：

```rust
// 只是片段：从 Fiber::update 里截的
let Some(builder) = cell.builder.clone() else {
    return Err(CordisError::new(
        ErrorCode::Internal,
        "fiber has no plugin configuration to update",
    ));
};
```

读法：`let Some(x) = ... else { ... }` 是「取不到就进 else 早退」的写法；返回的错必须是
`Result<_, CordisError>`，因为 `update` 的返回类型写了它。

## 2.7 迭代器：`.iter()` / `.map()` / `.any()` / `.collect()`

迭代器就是「一串东西，可以流水线处理」。本仓库到处都是它，看两个真实的：

```rust
// 只是片段：crates/cordis-core/src/inject.rs:46-48
pub fn names(&self) -> impl Iterator<Item = &str> + '_ {
    self.names.iter().map(|name| &**name)
}
```

（`+ '_` 是**生命周期占位**的写法，白话 =「返回的这个迭代器是借着 `self` 的数据的，`self` 活着
它才能用」。现在你只要认得它、知道别删它就行。）

```rust
// 只是片段：crates/cordis-core/src/inject.rs:51-53
pub fn contains(&self, name: &str) -> bool {
    self.names.iter().any(|item| &**item == name)
}
```

- `iter()`：把 `Vec<Rc<str>>` 变成「一串 `&Rc<str>`」。
- `.map(|x| ...)`：逐个变换。里面的 `|name| ...` 是**闭包**（没有名字的小函数，03 章细讲），
  `&**name` 是「解两层引用，借出 `&str`」。
- `.any(|x| 条件)`：有没有一个满足条件 → `bool`。
- `.collect()`：把一串收成集合（`Vec` / `HashMap` 等）。真实的例子：`crates/cordis-core/src/fiber.rs:422`
  `let names: Vec<ServiceName> = self.inject.borrow().names().map(Rc::from).collect();`
- `.filter(|x| 条件)`、`.filter_map(|x| -> Option<_>)`、`.rev()`（逆序）、`.len()`：
  都在本仓库出现过，遇到时现在你认得出来是「流水线的一步」。

一个能跑的小例子：

```rust
fn main() {
    let names = vec!["a", "b", "a"];
    let has_b = names.iter().any(|item| *item == "b");
    let upper: Vec<String> = names.iter().map(|item| item.to_uppercase()).collect();
    println!("{has_b} {upper:?}");   // true ["A", "B", "A"]
}
```

（**可直接运行**）。

## 2.8 模块与 `pub`：lib.rs 就是目录页

一个 crate 里可以有多个模块（文件）。`crates/cordis-core/src/lib.rs` 干的就这么几件事：

```rust
// 只是片段：crates/cordis-core/src/lib.rs:132-159
mod config;        // 声明：有个模块在 config.rs（不 pub = 外面看不见）
mod context;
mod effect;
mod error;
mod event;
mod fiber;
mod inject;
mod kernel;
mod logger;
mod plugin;
mod service;

pub mod internal;  // 这个模块对外公开（所以是 cordis_core::internal::xxx）

pub use config::Config;              // 把模块里的类型「搬」到 crate 根上，
pub use context::{Context, ...};     // 这样外面写 use cordis_core::Context 而不是 cordis_core::context::Context
pub use error::{ConfigError, CordisError, ErrorCode};
pub use fiber::{Fiber, FiberState};
// ...（还有 effect / event / inject / kernel / logger / plugin / service 的 re-export）
```

要点：

- `mod xxx;` = 「这个 crate 有个模块 `xxx`，去 `xxx.rs` 找」。**`pub` 决定外面看不看得见**。
- `pub use` = 「转手公开」：模块本身可能是私有的，但把里面的好东西摆到门口给人用。
  `Context` 在私有模块 `context` 里，靠 `pub use` 才变成 `cordis_core::Context`。
- `pub(crate)` = 「只有本 crate 内能用」。本仓库的内部类型几乎都是它，比如
  `crates/cordis-core/src/context.rs:84` 的 `pub(crate) struct ContextNode`、`fiber.rs:118` 的
  `pub(crate) struct FiberCell`。**你看到 `pub(crate)` 就知道这是内部实现，不是对外 API**。
- 用的时候写 `use cordis_core::Context;`（把名字引进来），然后直接用 `Context`。

### 文档注释也是一种约束

`lib.rs:126-130` 有这几行：

```rust
// 只是片段：crates/cordis-core/src/lib.rs:126-130（删掉一行原有注释、补了四条说明注释）
#![deny(missing_docs)]                       // 公开的东西没写文档就编译不过
#![deny(missing_debug_implementations)]      // 公开类型没实现 Debug 就编译不过
#![deny(rustdoc::broken_intra_doc_links)]    // 文档里的链接断链就编译不过
#![forbid(unsafe_code)]                      // 整个 crate 不许出现 unsafe
```

所以本仓库里每个 `pub fn` 上面那些 `/// ...` 注释**不是装饰**，是编译门禁的一部分。读它们
最划算：本仓库的模块注释写得特别细，很多「为什么这么定」就在那。

## 2.9 测试怎么写

Rust 的测试就两种位置，都要会看：

**（1）`tests/` 目录 = 集成测试**，像外人一样从 crate 外面调你的库。每个 `.rs` 文件是一个独立
程序。比如 `crates/cordis-core/tests/effect_lifecycle.rs:25` 的第一个用例：

```rust
// 只是片段：crates/cordis-core/tests/effect_lifecycle.rs 里的一条用例
#[test]
fn t_life_01_effect_is_visible_to_reentrant_owner_restart_and_awaited() {
    // ...
}
```

读法是：**`#[test]` 标记它；函数名就是「它钉住的规则」**。`t_life_01` 对应
`docs/test-baseline.md` 的 T-LIFE-01。

**（2）`src/` 里的 `#[cfg(test)] mod tests` = 单元测试**，能看私有字段。比如
`crates/cordis-core/src/service.rs:440` 那个：

```rust
// 只是片段：crates/cordis-core/src/service.rs:440-443
#[cfg(test)]
mod tests {
    //! crate 内单测：只用来钉**表里的内部不变量**（公开 API 看不到 root_labels）。
    //! 行为面都在 `tests/services.rs`。

    use super::*;
    // ...
}
```

`#[cfg(test)]` 的意思是「只有跑测试时才编译这段」。这也是为什么模块注释里常说「行为面在
`tests/services.rs`」——测试分两处，各有分工。

常用的断言（都能在仓库里看到）：

| 断言 | 意思 |
| --- | --- |
| `assert_eq!(a, b)` | 相等，不等就失败 |
| `assert!(cond)` | 条件为真，否则失败 |
| `assert!(cond, "消息")` | 同上，失败时打这条消息 |
| `.expect("...") / .unwrap()` | 在测试里「这里必须成功」，失败就失败 |
| `.expect_err("...")` | 「这里必须失败」 |

测试里还常看到 `block_on` / `drive` 这类小工具：它们的作用是「把异步跑完」，04 章会专门讲。

## 2.10 本仓库语法速查表

| 你会看到 | 读法 | 例子位置 |
| --- | --- | --- |
| `let Some(x) = ... else { return Err(..) }` | 取不到就早退 | `fiber.rs:1270` |
| `x.ok_or_else(\|\| CordisError::new(...))?` | `Option` 变 `Result`，失败就早退 | `crates/cordis-runtime/examples/hello.rs:141` |
| `matches!(x, Enum::Variant)` | 只判真假的 `match` | `fiber.rs:113` |
| `Rc::ptr_eq(a, b)` | 两个 `Rc` 是不是指向同一个对象 | `service.rs:188` |
| `Default::default()` / `#[derive(Default)]` | 「全默认值」的构造 | `inject.rs:9`、`RuntimeConfig` |
| `impl Into<String>` | 「能变成 String 的任意类型」当参数 | `CordisError::new`（`error.rs:79`） |
| `-> impl Iterator<Item = &str> + '_` | 返回一个迭代器（不泄露具体类型）；`'_` = 借用的生命周期占位（见 2.7） | `inject.rs:46` |
| `#[must_use]` | 「这个返回值别丢」编译会提醒你 | `HookOptions::prepend`（`event.rs:124`） |
| `#[allow(clippy::too_many_arguments)]` | 对这条 clippy 警告放行 | `fiber.rs:178` |
| `let _ = ...;` | 故意不要这个值 | `fiber.rs:615` |
| `f::<T>(...)` / `.parse::<u32>()` | turbofish：在调用点指定泛型参数（`_` = 让编译器推） | `parse::<u32>`（2.5 节）、`.downcast::<T>()`（`context.rs:342`） |

## 2.11 动手练

1. 把 2.1–2.5 的例子挨个放进一个 `cargo new` 出来的工程 `src/main.rs`，`cargo run` 看输出；
   故意删掉 `match` 里的一支，看编译器报什么错（体会「必须穷尽」）。
2. 在 `crates/cordis-core/src/error.rs` 里数一数 `ErrorCode` 有几支、`as_str()` 给出哪些字符串。
   然后 `grep -rn "ErrorCode::PluginPanicked" crates/cordis-core/src`，看它被哪些路径用到。
3. 打开 `crates/cordis-core/src/lib.rs`，只看第 132–159 行，写下「哪些类型是对外公开的」。
   再看 `crates/cordis-core/src/context.rs:84` 的 `ContextNode` 为什么是 `pub(crate)`。
4. 打开 `crates/cordis-core/tests/effect_lifecycle.rs:25` 那条用例，先别读懂细节，只回答：
   它 `use` 了哪些东西？它断言了几次？

## 2.12 小结

- `let` 默认不可变，要改加 `mut`；`&str` 是借来的文本，`String` 是自己的文本。
- 函数最后一行的值就是返回值；`struct` 捆字段，`impl` 加方法。
- `enum` + `match` 是状态机的写法：**必须穷尽**，所以漏状态会编译报错。
- `Option` 表达「可能没有」，`Result` 表达「可能失败」，`?` 失败就早退并自动转错误类型。
- 本仓库错误 = `ErrorCode`（机读）+ `CordisError`（人读），码表见 `docs/tech/m1-kernel-design-v1.1.md` §7.3。
- `lib.rs` 是模块目录页；`pub` / `pub(crate)` / `pub use` 决定谁能看见什么；`#![deny(missing_docs)]` 让文档成了门禁。
- 测试在 `tests/`（集成）与 `#[cfg(test)] mod tests`（单元）两处，名字带编号。

下一章：[03 Rust 基础（下）](03-ownership-and-traits.md) —— 所有权、`Rc` / `RefCell`、闭包、trait 与泛型。
