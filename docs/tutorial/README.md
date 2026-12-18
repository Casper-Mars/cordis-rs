# 从零读懂 cordis-rs（M1 教学文档）

> 面向**完全没写过 Rust** 的读者：从「怎么开终端、怎么装 Rust」一路读到能看懂 `crates/cordis-core` 与
> `crates/cordis-runtime` 的代码，同时把 **Cordis 的设计精髓**讲清楚。
>
> 组织线索是 M1 这一期的五张卡（M1 卡 1 → 卡 5）。每一章讲的都是这一段变更**真实做过**的事，
> 引用的每一个函数都能在仓库里 `grep` 到。

## 一、读完能做到什么

读完这份文档，你应该能做到下面五件事（做不到就回头补对应章节）：

1. 看得懂一个 Rust 工程：知道 `Cargo.toml` / `src/` / `tests/` / `examples/` 各自是什么，能跑
   `cargo test`、`cargo run`，能读 `fn`、`struct`、`enum`、`match`、`Result`、`?` 这些基本写法。
2. 说得清 `crates/cordis-core` 里那**六件东西**是什么、为什么这样分：Context、ServiceRegistry、
   EventBus、Fiber、Effect、Plugin（+ inject）。
3. 说得清三个容易糊的关键机制：**Context 为什么要成树**（extend / isolate / intercept）、
   **Fiber 六态怎么转**（epoch / committed / restart / update / dispose）、
   **Effect 为什么能保证「注册了就一定清得掉」**（先入表后 setup / LIFO / 注册门 / setup 回滚）。
4. 说得清**谁在驱动异步**：`LocalSpawner` 这个单方法 trait、`Runtime`（tokio current_thread +
   LocalSet）怎么把它接上、没有执行器时为什么「等待的人自己驱动」。
5. 能顺着 `crates/cordis-runtime/examples/hello.rs` 走完一遍「声明依赖 → 提供服务 → 监听事件 →
   卸载清理」，并知道每一步在代码里落在哪一行。

## 二、两条阅读路径

**路径 A：只想懂 Cordis 的设计（时间紧）**

```text
README（本页）
  → 05 卡 1 上：Context 树与 Effect（设计原理最多的一章）
  → 06 卡 1 下：Fiber 六态与 Plugin / inject
  → 07 卡 2：事件总线
  → 08 卡 3：服务表与依赖注入
  → 09 卡 4：执行器与「谁驱动谁持有」
  → 10 卡 5：hello plugin 端到端
```

Rust 的语法概念可以先不求甚解：05 章之后每章遇到语法都有一句白话解释，读不懂再回 02–04 章。

**路径 B：零基础，从头学（推荐给真的想写 Rust 的人）**

```text
01 环境：装 Rust、开终端、建工程、跑本仓库的测试
02 Rust 基础（上）：fn / 变量 / 类型 / struct / enum / match / Option / Result / ? / 迭代器 / 模块 / 测试
03 Rust 基础（下）：所有权与借用 / Rc 与 RefCell / 闭包 / trait 与泛型 / 类型擦除
04 异步：Future 与 poll / async / LocalBoxFuture / Box::pin / 谁在驱动
05 → 06 → 07 → 08 → 09 → 10（按卡走，每章都有「动手练」）
11 读码路线图 + 术语表 + 下一步
```

## 三、目录

| 章 | 文件 | 讲什么 | 对应 M1 卡 |
| --- | --- | --- | --- |
| 导览 | 本页 | 怎么读、读完能做什么、约定 | — |
| 01 | [从装 Rust 到跑通第一个程序](01-install-and-first-run.md) | 终端、rustup、cargo 工程、`cargo run/test`、本仓库目录 | 前置 |
| 02 | [Rust 基础（上）](02-rust-basics.md) | 语法、类型、错误处理 `Result` / `?`、模块、测试 | 前置 |
| 03 | [Rust 基础（下）](03-ownership-and-traits.md) | 所有权、`Rc` / `RefCell` / `Weak`、闭包、trait、类型擦除 | 前置 |
| 04 | [异步与「谁在驱动」](04-async-and-futures.md) | `Future` / `poll` / waker、`async`、`LocalBoxFuture`、`Box::pin` | 前置 |
| 05 | [卡 1（上）：内核六件、Context 树、Effect 与日志](05-card1-context-and-effects.md) | 内核是什么、extend / isolate / intercept、Effect 归属 | 卡 1 |
| 06 | [卡 1（下）：inject、Plugin、Fiber 六态](06-card1-fiber-and-plugin.md) | 依赖声明、插件身份、六态判定、epoch / committed、三个转移入口 | 卡 1 |
| 07 | [卡 2：事件总线与 internal/* 事件](07-card2-events.md) | 五种派发、三形态 hook、EventScope、十个内置事件 | 卡 2 |
| 08 | [卡 3：服务表与依赖注入](08-card3-services.md) | `ServiceKey`、provide / get、隔离标签、依赖收敛、退役 | 卡 3 |
| 09 | [卡 4：单线程执行器与日志接线](09-card4-runtime.md) | `LocalSpawner`、`Runtime` / `RuntimeHandle`、LocalSet、`shutdown`、阈值 sink | 卡 4 |
| 10 | [卡 5：hello plugin 端到端](10-card5-hello.md) | 四件事一条线走完、观察面与断言 | 卡 5 |
| 11 | [读码路线图、术语表与下一步](11-reading-map-and-glossary.md) | 从哪个文件读起、模块依赖图、术语表 | — |

## 四、代码块约定

每段代码都标了它是什么，别混：

| 标注 | 含义 |
| --- | --- |
| **可直接运行** | 完整可编译的程序，复制到 `src/main.rs` 就能 `cargo run`；或仓库里已经存在的文档测试（`cargo test` 会真的跑它）。 |
| **只是片段** | 从真实代码里截的一段，省略了上下文，**单独编译不过**。看懂它在讲什么就行，别抄走编译。 |

「可直接运行」有两种，别混：

1. **完整程序**（01–04 章那些带 `fn main` 的块）：复制进一个工程的 `src/main.rs` 就能 `cargo run`。
2. **仓库里的文档测试**（05–09 章那些标了 `文件:行` 的块）：它们住在源码的 `///` 注释里，
   `cargo test` 会整段跑它们（`cargo test --doc`）；但它们**不是独立程序**——里面有顶层 `let`、
   用到 crate 依赖、也没有 `fn main`，单独抄进 `src/main.rs` 编不过。

每个「指到真实代码」的地方都给 `路径:行号`，形如
`crates/cordis-core/src/context.rs:200`（`isolate` 的定义）。行号取自 M1 卡 1–4 的合并点
`aee49aa`；后续提交可能让行号漂移，**函数名不会变**，按函数名 `grep` 更稳。

两条口径：**单行引用**（`文件:行`）指那个函数 / 语句的起始行；**区间引用**（`文件:起-止`）指
这段代码的首尾行。个别区间可能与人眼数的行数差 ±5 行以内（含不含首尾注释、空行的问题），
对不上时以函数名 `grep` 的落点为准。

## 五、这份文档和别的文档是什么关系

仓库里已经有一套「说给实现者听」的权威文档。教学文档不复述它们，只负责把术语翻译成人话：

| 权威源 | 它管什么 | 教学文档里怎么用 |
| --- | --- | --- |
| `docs/tech/m1-kernel-design-v1.1.md` | M1 内核技术方案（§6 数据模型、§7 接口契约、§8 关键流程） | 设计意图的「标准答案」；本文说「设计 §6.4」就是它 |
| `docs/parity.md` | 能力账本 K1–K16（对着 JS 版 Cordis 逐项对齐） | 本文说「K4」就是它 |
| `docs/test-baseline.md` | 行为基线用例（T-LIFE-* / S-*） | 说「这个行为有哪条用例钉着」时引用 |
| `docs/embedding-contract.md` | 库 API 最小契约（API-1–API-11、API-17） | 本文说「API-4」就是它 |
| `crates/cordis-core/src/*.rs` 的模块注释 | 实现层为什么这么定（很详细） | 每章「指到真实代码」的落点 |

> 一句话：**设计与语义以 `docs/` 为准，已经落地的接口与行为以代码 + 测试为准。**
> 本文两者都引：讲「为什么」引设计，讲「长什么样」引代码。

## 六、阅读前必须知道的两个时间点

1. 本文引用的 `crates/cordis-core` 与 `crates/cordis-runtime` 代码，取自项目分支
   `feature/cordis-rs-2` 上 M1 卡 1–4 的合并点 `aee49aa`；卡 5 的 hello 示例
   （`crates/cordis-runtime/examples/hello.rs` 与 `tests/hello.rs`）随 PR #14 合入（`4c65ce9` 那笔），
   本文写它的时候已把它同步进来。
2. 设计文档 `docs/tech/m1-kernel-design-v1.1.md` 在本文写作时是 v1.2；PR #15 会把它更新到 v1.3
   （内容与 M1 卡 2–5 的实现对齐）。**两份内容在本文提到的地方不冲突**：本文讲的语义以代码 + 测试为准，
   引设计的段落都能在 v1.3 里找到对应。如果你的仓库里那份文件已经写着 v1.3，按 v1.3 读即可。

## 七、术语速查（第一次见到就来查）

只列最常出现的十个，完整的表在 [11 章](11-reading-map-and-glossary.md)。

| 词 | 一句话解释 |
| --- | --- |
| 内核 kernel | `cordis-core`：只管对象与语义，不带执行器、不碰 I/O |
| Context | 「你现在站在哪儿」的句柄：它属于某个 fiber，事件与 effect 都挂在它名下 |
| fiber | 一次「插件激活」的运行时身份（约等于插件的「实例」） |
| effect | 一条「注册了就负责撤销」的登记（服务、事件监听、子插件都是一条 effect） |
| Disposer | 撤销句柄：调它的 `dispose()` 就把这条 effect 清掉，且只清一次 |
| service / 服务 | 一个按名字存进服务表的值（类型化方式：`ServiceKey<T>`） |
| inject | 插件声明「我需要哪些服务」，缺依赖就不激活 |
| epoch | fiber 的「依赖是否就绪」判定值，变了才需要重新激活 |
| 派发 dispatch | 把一个事件交给所有监听者（有五种方式） |
| 执行器 executor | 真正去 poll 那些 `!Send` 任务的引擎（M1 里是 tokio current_thread + LocalSet） |

## 八、怎么核对本文没写错

本文每个「指到真实代码」的地方都能用 `grep` 核对。例：

```bash
grep -n "pub fn isolate" crates/cordis-core/src/context.rs
grep -n "fn notify_status" crates/cordis-core/src/fiber.rs
```

如果某个 API 名字在代码里搜不到，那就是本文写错了——按代码为准，并把这个错记下来。

> 本目录只放教学文档，不改任何代码、测试或其它文档。和教学无关的仓库规则见根目录
> `AGENTS.md`，工程门禁见 `Makefile`。
>
> 入口提醒：`AGENTS.md` 的目录表目前**还没有**登记 `docs/tutorial/`（教学文档这一卡只允许改
> `docs/tutorial/` 下的文件，登记留给后续文档卡）。在它补上之前，这份教材的入口就是本页
> `docs/tutorial/README.md`。
