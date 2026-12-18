# 01 从装 Rust 到跑通第一个程序

> 本章目标：你手上什么都没有 → 你能在终端里建一个 Rust 工程、跑起来、跑测试，并知道本仓库
> `cordis-rs` 的目录长什么样。
> 读完你会明白：Rust 工程是什么、`cargo` 是什么、`cargo run` 和 `cargo test` 有什么区别。

## 1.1 白话概念：终端、编译器、cargo

- **终端（terminal）**：一个你打字、电脑立刻回字窗口。macOS 叫「终端」，Windows 叫
  「PowerShell」或「Windows Terminal」。本教程所有命令都在终端里敲。
- **Rust 编译器（`rustc`）**：把 `.rs` 源码变成可执行文件的程序。你几乎不会直接调它，
  都是让它背后的工具代劳。
- **`cargo`**：Rust 的「工程管家」。它知道怎么建工程、下载依赖、编译、跑测试、跑示例、
  格式化代码、做静态检查。你 99% 的时间都在用 `cargo` 而不是 `rustc`。
- **crate（包）**：Rust 的「一个可编译单元」。一个 crate 可以是一个程序（`main.rs`），
  也可以是一个库（`lib.rs`，给别人用的代码）。**本仓库有两个库 crate**：
  `crates/cordis-core` 与 `crates/cordis-runtime`。
- **workspace（工作区）**：把多个 crate 放进一个目录一起管理。本仓库根目录的
  `Cargo.toml` 就是 workspace 的清单，`members` 列出两个成员。

## 1.2 装 Rust（三分钟）

打开终端，粘贴下面这一行（macOS / Linux / WSL）：

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

它会装一个叫 **rustup** 的工具：Rust 版本管理器。按提示回车选默认（stable）就行。
Windows：去 <https://rustup.rs> 下 `rustup-init.exe` 双击。

装完之后**关掉终端重新开一个**（让 `PATH` 生效），然后检查：

```bash
rustc --version
cargo --version
```

两行都打出形如 `cargo 1.xx.y (…)` 的版本号，就装好了。

> 三个词分清楚：**rustc** 是编译器，**cargo** 是工程管家，**rustup** 是版本管理器。
> 它们装在一起，各有各的活。

### 关于本仓库钉死的版本

本仓库根目录有一份 `rust-toolchain.toml`：

```toml
[toolchain]
channel = "1.100.1"
components = ["clippy", "rustfmt"]
```

这是「工具链固定」：任何人进这个仓库，**rustup 会自动按这个文件装对应版本的 Rust**
（顺带装 clippy 与 rustfmt 两个组件）。你什么都不用做——第一次在仓库里跑 `cargo` 时它可能
花一两分钟下载那个版本，之后就快了。这也是为什么本仓库文档里不写「用哪个版本」，写的是
`rust-toolchain.toml`。

## 1.3 第一个 Rust 程序

```bash
cargo new hello-rust        # 建一个叫 hello-rust 的新工程目录
cd hello-rust
cargo run                   # 编译并运行
```

你会看到终端打出 `Hello, world!`。`cargo new` 帮你建了这些：

```text
hello-rust/
├── Cargo.toml        # 工程的清单：名字、版本、依赖
└── src/
    └── main.rs       # 程序入口（有 fn main() 的文件）
```

`src/main.rs` 里生成的就是下面这样（`cargo new` 写进文件的**只有 `fn main` 那三行**；第一行 `//`
注释是本文加的标注——**可直接运行**）：

```rust
// 可直接运行：完整的 src/main.rs（这行注释是本文标注，实际文件里没有）
fn main() {
    println!("Hello, world!");
}
```

三句话解释它：

- `fn main()`：定义一个**函数**。`main` 是特殊名字——程序从它开始执行。
- `println!(...)`：**宏**（带感叹号的东西就是宏），作用是「往标准输出打印一行」。Rust 的
  宏和函数长得像，但宏能在编译期展开成别的代码；这里你只要记住 `println!` 是打印就行。
- 行尾的 `;`：语句结束符。Rust 里大部分语句都要分号。

把 `"Hello, world!"` 改成 `"你好，cordis"` 再 `cargo run`，就是你的第一个改动。

## 1.4 cargo 的常用命令

在**任何有 `Cargo.toml` 的目录**里：

| 命令 | 干什么 |
| --- | --- |
| `cargo run` | 编译 + 运行本工程的可执行程序（`src/main.rs`） |
| `cargo build` | 只编译，不运行 |
| `cargo test` | 编译 + 跑本工程的所有测试（`tests/` 目录 + 代码里的 `#[test]` + 文档测试） |
| `cargo fmt` | 按 rustfmt 的默认风格**就地**格式化代码（加 `-- --check` 只检查不改） |
| `cargo clippy` | 静态检查（除了编译错误，还会挑不地道的写法） |
| `cargo doc --no-deps` | 从代码注释生成 HTML 文档 |
| `cargo tree -p cordis-core` | 打印一个 crate 依赖了哪些别的包 |

工程里还有「`-p` 选哪个 crate」的写法：`cargo test -p cordis-core` 只跑 `cordis-core`
这一个 crate 的测试（在 workspace 里很有用）。

> **本仓库的工程门禁**（`Makefile` 里也是这几条）：`cargo fmt --all -- --check`、
> `cargo clippy --workspace --all-targets -- -D warnings`、`cargo doc --workspace --no-deps`、
> `cargo test --workspace`。`-D warnings` 的意思是「把警告当错误」：连一个警告都不许有。

## 1.5 测试长什么样

`cargo new` 建出来的 bin 工程（有 `src/main.rs` 的那种）**不带测试文件**——想看它自带的测试
骨架，得建一个库工程：`cargo new --lib demo-lib`，它会在 `src/lib.rs` 末尾放一段
`#[cfg(test)] mod tests { ... }`。你现在不用懂那段骨架，只要记住**Rust 的测试就是普通函数加
一个 `#[test]` 标签**，自己往 `src/main.rs` 里加一个就行：

```rust
fn add(a: i32, b: i32) -> i32 {
    a + b
}

#[test]
fn add_works() {
    assert_eq!(add(2, 3), 5);   // 断言：不相等就 panic（让测试失败）
}
```

（**可直接运行**：把这两段加进任意 `src/main.rs`——**原来的 `fn main` 留着别删**——`cargo test` 就会跑它。`i32` 是 32 位整数，后面 02 章会讲类型。）

## 1.6 本仓库长什么样

现在 `cd` 进本仓库根目录（有 `Cargo.toml` 和 `crates/` 的那一层），`ls` 看一眼：

```text
Cargo.toml            workspace 清单：两个成员 crate
crates/
  cordis-core/        内核对象模型（M1 卡 1–3）：Context / Fiber / Effect / Event / Service / Logger
    Cargo.toml
    src/              lib.rs、context.rs、fiber.rs、effect.rs、event.rs、service.rs、kernel.rs、...
    tests/            13 个用例文件：api_signatures / effect_lifecycle / events / failure_isolation /
                      fiber_state / internal_events / liveness / ownership / plugin_events /
                      reentrant / scope / services / waits（外加 tests/support/ 测试驱动）
  cordis-runtime/     单线程执行器（M1 卡 4）：Runtime / RuntimeHandle / 日志 sink 接线
    src/              lib.rs、runtime.rs、config.rs、log.rs
    tests/            api_signatures.rs、exec.rs、hello.rs、logging.rs
    examples/         hello.rs（M1 卡 5，见第 10 章）
docs/                 设计、契约、基线、路线图（权威文档）
wiki/                 知识层：改哪儿 / 别碰哪儿 / 为什么
rust-toolchain.toml   工具链钉死在这里
Makefile              给人用的命令入口
```

一个 **crate 的标准布局**看着要记住：

| 位置 | 放什么 |
| --- | --- |
| `src/lib.rs` | 库的「目录页」：`mod` 声明有哪些模块，`pub use` 决定外面能看到什么 |
| `src/xxx.rs` | 一个模块（比如 `context.rs` 就是 Context 那个模块） |
| `tests/xxx.rs` | **集成测试**：从外面像用户一样调用你的库。每个文件是一个独立程序 |
| `examples/xxx.rs` | **示例**：`cargo run -p 包名 --example xxx` 就能跑 |
| `Cargo.toml` | 依赖清单 |

## 1.7 第一次跑本仓库的测试

在仓库根目录：

```bash
cargo test -p cordis-core
```

第一次会慢（在编译 + 下载依赖）。跑完你会看到很多行 `test result: ok.`，每行后面跟着
`N passed; 0 failed`。再试试：

```bash
cargo test -p cordis-runtime
cargo build --workspace
```

**看到测试名字的写法**：本仓库的测试名都是「编号型」的，比如
`t_life_01_effect_is_visible_to_reentrant_owner_restart_and_awaited`（在
`crates/cordis-core/tests/effect_lifecycle.rs` 里）。编号对应 `docs/test-baseline.md` 的
行为基线条目：`t_life_*` 是生命周期 / effect 类，`s_*`（如 `s_svc_01_*`、`s_evt_01_*`）是
服务 / 事件 / 状态矩阵类。**读测试是读懂这块代码最快的路**——每一条用例都在说「这里必须
是这样」。

> 小提示：本仓库是给 AI 编码 agent 也用的一份工程，`AGENTS.md` 里让 agent 在开发容器里跑
> `cargo`。你自己在机器上读、跑，直接 `cargo test` 就行，不用管容器那套。

## 1.8 动手练

1. 用 `cargo new` 建一个工程，把 `main.rs` 改成打印两行话（两次 `println!`），`cargo run`。
2. 在那个工程里加一个函数 `fn twice(n: i32) -> i32 { n * 2 }`，再写一个 `#[test]` 断言
   `twice(3) == 6`，跑 `cargo test` 看它变绿。
3. 到本仓库根目录跑 `cargo test -p cordis-core`。把测试输出里 `t_life_01` 那条的完整名字抄下来，
   然后 `grep -n "t_life_01" crates/cordis-core/tests/effect_lifecycle.rs` 找到它的定义位置并打开看。
4. 跑 `grep -n "pub fn isolate" crates/cordis-core/src/context.rs`，确认你能定位到一个函数（第 05
   章会讲它）。

## 1.9 小结

- `rustup` 管版本，`cargo` 管工程，`rustc` 是编译器；本仓库用 `rust-toolchain.toml` 钉死
  1.100.1。
- 一个 crate = `Cargo.toml` + `src/lib.rs`（或 `main.rs`）+ `tests/` + `examples/`。
- `cargo run` 跑程序，`cargo test` 跑测试，`cargo fmt` / `cargo clippy` / `cargo doc` 是门禁。
- 本仓库两个 crate：`cordis-core`（内核，不带执行器）与 `cordis-runtime`（执行器，接 tokio）。
- 测试名自带编号（`t_life_*` / `s_*`），对应 `docs/test-baseline.md`。

下一章：[02 Rust 基础（上）](02-rust-basics.md) —— 把读懂本仓库要用的语法一次讲完。
