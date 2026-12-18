# 11 读码路线图、术语表与下一步

> 最后一章，干三件事：给一条**从哪个文件开始读**的路线；给一份**术语表**（读到不认识的词就来查）；
> 给一份「读完自查」的问题清单，答得出来就说明你确实读通了。

## 11.1 先看模块图

`cordis-core` 的 `crates/cordis-core/src/` 里一共 **13 个文件**：12 个模块 + `lib.rs`（模块图只画
那 12 个模块，`lib.rs` 是目录页）。它们不是平铺的，谁用谁大致是这样：

```text
                 error.rs（错误码与 CordisError，谁都能用，不依赖别人）
                    ▲
  config.rs  inject.rs  plugin.rs        （三个小文件：配置 / 依赖声明 / 插件 trait）
                    ▲        ▲
                 logger.rs（四级日志 + sink；只依赖 error、kernel）
                    ▲
                 kernel.rs（内核状态：编号、runtimes、services、events、Signal、LocalSpawner）
                    ▲
   ┌────────────┬───┴────┬───────────────┬──────────────┐
 context.rs   effect.rs  event.rs   service.rs      internal.rs
   └────────────┴─────────┴───────────────┘
                    ▲
                 fiber.rs（FiberCell：六态、effect 列表、committed、转移循环）
```

读法（重要）：**`kernel.rs` 是「大家都往里放东西」的那个中心**——服务表、事件总线都在它身上；
`fiber.rs` 是最大的那个文件（1500 多行），因为它把「状态机 + 依赖 + effect + 转移」都串起来了。
`context.rs` 是入口（宿主只拿得到 Context）。

## 11.2 建议读码顺序（照着走一遍）

| 步 | 读什么 | 读到什么程度 | 跳过什么 |
| --- | --- | --- | --- |
| 1 | `crates/cordis-core/src/lib.rs` 第 1–124 行 | 看三个文档测试例子，知道 API 长什么样 | 第 126–159 行的门禁与 re-export 只扫一眼 |
| 2 | `error.rs` 全文（151 行） | `ErrorCode` 十支、`CordisError` 三个字段 | — |
| 3 | `inject.rs` + `config.rs` + `plugin.rs`（约 190 行） | 三个小 trait：`Inject` / `Config` / `Plugin` | — |
| 4 | `context.rs` 的前 220 行 | `ContextNode` 六个字段、`resolve_label`、`extend` / `isolate` / `intercept` | `intercept_layers` 先记结论 |
| 5 | `effect.rs`：`Disposer` 三态 → `register_effect_sync` → `trigger_effect_cleanup` | 「先入表后 setup」「LIFO」「只跑一次」 | `catch_unwind` 的每处细节 |
| 6 | `fiber.rs`：`FiberState` → `derived_state` → `next_step` → `drive_transitions` → `settled` | 六态判定、转移五步、谁在驱动 | `inertia_inline` / `claimed` / `retrigger` 这几个并发细节先跳过 |
| 7 | `event.rs`：`Event` → `Hook` → `select` → 五种 `dispatch_*` | 三形态、四步派发、`EventScope` | 异步入口（`parallel` 等）只记形状 |
| 8 | `service.rs` 全文 | `by_label` / `root_labels`、`provide`、`resolve`、`retire_provision` | `settle_dependents` 的边界先看注释 |
| 9 | `kernel.rs`：`KernelState` → `notify_service` → `Signal` → `guard_result` | KernelState 有哪些表、notify 怎么挑目标、Signal 的 waker | 编号分配器（`next_*`）扫一眼 |
| 10 | `logger.rs` + `internal.rs` | 四级日志、十个内置事件与 payload | — |
| 11 | `crates/cordis-runtime/src/config.rs` + `log.rs`（约 120 行） | `RuntimeConfig` 只有一个字段；`threshold_sink` 的 `<=` | — |
| 12 | `crates/cordis-runtime/src/runtime.rs` | `Core` / `TokioSpawner` / `submit_checked` / `RuntimeHandle` / `Shutdown` | `Shutdown` 的三条路记住结论就行 |
| 13 | `crates/cordis-runtime/examples/hello.rs` | 五张卡连起来走一遍（第 10 章） | — |

**每一站都配一份测试**。测试比实现短、比注释硬：读实现卡住了，就去看用例「它必须是什么样」。
对应关系（都在 `crates/cordis-core/tests/` 与 `crates/cordis-runtime/tests/`）：

| 主题 | 测试文件 | 挑一条看 |
| --- | --- | --- |
| Context 树与作用域 | `scope.rs` | `s_scope_01_extend_does_not_mutate_parent`（第 21 行） |
| Effect 生命周期 | `effect_lifecycle.rs` | `t_life_01_…`（第 25 行）、`t_life_04_…`（第 190 行） |
| 卸载期注册 / 重入 | `reentrant.rs` | `s_reentrant_01_…`（第 18 行） |
| Fiber 六态 | `fiber_state.rs` | `s_state_01_six_state_transition_matrix`（第 62 行） |
| 事件与五种派发 | `events.rs` | `s_evt_01_five_dispatch_modes`（第 57 行） |
| 十个内置事件 | `internal_events.rs` | `ten_internal_events_are_dispatchable`（第 45 行） |
| 服务与依赖收敛 | `services.rs` | `s_svc_03_retirement_waits_for_dependents`（第 114 行） |
| 失败隔离 | `failure_isolation.rs` | `s_fail_01_…`（第 27 行）、`s_fail_04_…`（第 103 行） |
| 等待与驱动 | `waits.rs`、`liveness.rs` | `waits_are_woken_when_the_inertia_signal_fires`（`waits.rs:37`） |
| 句柄与所有权（不成环） | `ownership.rs` | `dropping_handles_releases_a_parked_transition`（第 101 行） |
| 执行器 | `exec.rs`、`logging.rs` | `s_exec_01_…`（`exec.rs:29`）、`log_level_threshold_…`（`logging.rs:50`） |
| API 签名 | `api_signatures.rs`（两个 crate 都有） | 只看「签名编译得过」那类断言 |

## 11.3 读这份代码的三个习惯

1. **先读模块注释（文件顶部的 `//!`）**。本仓库的模块注释就是「为什么这么定」的地方，比
   函数注释更值得读。比如 `fiber.rs:1-9` 那段把「状态判定顺序」和「epoch 与 config_revision
   为什么要分开」都写了。
2. **再读 `pub` 面**（`pub fn` / `pub struct` / `pub enum`），把对外接口抄下来。私有字段与
   `pub(crate)` 的方法先当黑盒。
3. **最后读测试**。看到一条用例名（比如 `s_svc_03_retirement_waits_for_dependents`），先猜它
   要证明什么，再读它怎么证——这是最快建立「语义直觉」的办法。

另外一个实用工具：`cargo doc --workspace --no-deps --open` 会把注释渲染成网页文档，
读接口比在源文件里翻快得多。

## 11.4 术语表

| 术语 | 白话 | 落点 |
| --- | --- | --- |
| 内核 kernel | `cordis-core`：只管对象与语义，不带执行器、不碰 I/O | `crates/cordis-core/src/lib.rs` |
| Context | 「你现在站在哪儿」的句柄：属于某个 fiber、带作用域覆写 | `context.rs:95` |
| 作用域覆盖链 scope | 名字 → 隔离标签 的一条链（沿 Context 树往上找） | `context.rs:46` |
| 隔离标签 Label | 「同 label 即同作用域」的那个编号 | `context.rs:29` |
| intercept（构造） | 按名字给子树加一层配置（顺序即优先级） | `context.rs:211` |
| intercept 取层 | 把这个子树里某名字的配置层按优先级取出来 | `context.rs:265` |
| Fiber | 一次插件激活的运行时身份（六态、依赖、effect 列表） | `fiber.rs:1094` / `:118` |
| Fiber 六态 | Pending / Loading / Active / Failed / Unloading / Disposed | `fiber.rs:40` |
| epoch | 「依赖是否就绪」的判定值（Inactive 或 Active{revision, deps}） | `fiber.rs:106` |
| revision | `restart()` 递增的轮次（进 epoch） | `fiber.rs:1150` |
| config_revision | `update()` 递增的配置轮次（不进 epoch） | `fiber.rs:1155` |
| committed | 本轮激活占用的依赖（「用户名单」） | `fiber.rs:138` |
| provisions | 本 fiber 提供出去的服务实现 | `fiber.rs:134` |
| inertia | 当前在跑的那一轮转移的「信号」（谁在驱动） | `fiber.rs:157` |
| Effect | 「注册了就负责撤销」的登记 | `effect.rs:307` |
| Disposer | 撤销句柄（幂等，只跑一次） | `effect.rs:36` |
| 注册门 | 卸载期 / 已 dispose 后拒绝注册 effect 的那道检查 | `fiber.rs:288` |
| EffectScope | 显式的嵌套作用域（子 effect 归父 effect） | `effect.rs:396` |
| generation / seq | effect 的「哪一代 / 第几个」 | `effect.rs:446` |
| inject | 依赖声明（服务名列表） | `inject.rs:10` |
| Plugin | 插件 trait（`name` / `inject` / `apply`） | `plugin.rs:19` |
| 运行记录 PluginRuntime | 同插件多个 fiber 共用的一份（名字 + fiber 弱引用列表） | `fiber.rs:68` |
| Config | 插件配置 trait（`validate` / `to_raw`） | `config.rs:10` |
| EventBus | 事件总线（每个内核一份） | `event.rs:453` |
| Event<T> | 类型化事件描述符（名字 + 载荷类型） | `event.rs:47` |
| Hook | 一条监听（三形态：plain / query / waterfall） | `event.rs:195` |
| EventScope | 派发时的显式作用域（Unfiltered / Filtered{ctx}） | `event.rs:286` |
| 五种派发 | emit / parallel / serial / bail / waterfall | `event.rs:911` 起 |
| internal/* | 十个内置事件（事件契约） | `internal.rs:300` 起 |
| ServiceRegistry | 服务表（标签 → 实现 + 名字 → 默认标签） | `service.rs:225` |
| ServiceKey<T> | 「服务名 + 值类型」的键 | `service.rs:67` |
| 严格查询 | 只有提供方 Active 才返回的查询 | `service.rs:361` |
| dependents | 「谁在依赖我的服务」名单 | `service.rs:120` |
| 退役 retire | 摘表 → 通知 → 等依赖方清完 → 移除 | `service.rs:376` |
| 可用性谓词 check | 「这个服务现在可用吗」（只影响依赖就绪） | `context.rs:318` |
| LocalSpawner | 内核唯一的执行器接缝（单方法 trait） | `kernel.rs:43` |
| Signal | 一次性信号（带 waker 注册） | `kernel.rs:271` |
| Runtime | 单线程执行器（tokio current_thread + LocalSet） | `runtime.rs:146` |
| RuntimeHandle | `Send` 的纯数据句柄（编号 + 线程 id） | `runtime.rs:302` |
| RuntimeConfig | 宿主配置（M1 只有 `log_level`） | `crates/cordis-runtime/src/config.rs:21` |
| Logger 门面 | 四级日志 + 一个 sink（不按级别过滤） | `logger.rs:64` |
| threshold_sink | runtime 那层的阈值包装 | `crates/cordis-runtime/src/log.rs:63` |

## 11.5 常见疑问

**Q：为什么 `get` 返回 `Rc<T>` 而不是 `&T`？**
A：服务表在 `RefCell` 里，借用跨不过回调重入；而且返回值句柄可以避免「持有借用再注册服务」的
自锁（设计决定 D-M1-01，`context.rs:329-339` 的文档）。

**Q：为什么 `Fiber::error()` 返回的是克隆值？**
A：同一个原因（状态在 `RefCell` 里，借用跨不过重入），设计决定 D-M1-09（`fiber.rs:1115-1118`）。

**Q：为什么 `effect_async` 返回 `Result` 而设计示意是直接 `Disposer`？**
A：注册门被拒必须是调用方能看见的错误；返回一个「成功的 `Disposer`」等于门不存在
（设计决定 D-M1-10，`context.rs:385-399` 的文档）。

**Q：本仓库为什么到处是 `Weak`？**
A：内核里凡是「双向」的关系（fiber ↔ effect、fiber ↔ 服务实现、内核 ↔ 执行器）都必须有一侧
用弱引用，否则就成环、内存永远不还。见第 03 章 3.5 与 `kernel.rs:71-76` 的注释。

**Q：`internal/get` / `internal/set` / `internal/listener` 写好了为什么没人用？**
A：M1 只「建派发点」（名字、payload、形态先定下来，那是契约）；触发点留给 M2 的 loader
（`internal.rs:16-17`）。

**Q：为什么没有 `spawn_blocking` / 多线程支持？**
A：M1 明确不做（设计 §11.1 的假设被推翻时才加，M3 首见）；要并行就开多个 `Runtime`。

**Q：读到「评审 2 / 评审 3 / R13 / Z-b / X1」这些字眼是什么？**
A：那是 PR 评审时的编号（每条评审意见都有编号，答案写在注释里）。它们不是 API，读的时候当
「这里踩过坑」的标记就行。

## 11.6 读完自查（十问）

能不看文档答出来，就出师了：

1. 内核六件是什么？各在哪一个文件？
2. `extend` / `isolate` / `intercept` 三者有什么区别？为什么都不会改父？
3. 六态的判定顺序是什么？为什么转移中态要「显式置」？
4. `epoch` 与 `config_revision` 为什么不合并成一个计数？
5. Effect 为什么「先入表后 setup」？`Disposer` 为什么「只跑一次」？
6. 五种派发分别用什么形态的 hook？`waterfall` 里不调 `next` 是什么意思？
7. 为什么服务表的键是隔离标签而不是名字？「严格查询」严在哪？
8. 提供方退役时，为什么必须先等依赖方清完？
9. 没有执行器时，fiber 的转移是谁在 poll？为什么不怕成环？
10. `RuntimeHandle` 为什么能 `Send`，而 `Context` 不行？错线程调用会得到什么？

## 11.7 下一步去哪

- **读设计**：`docs/tech/m1-kernel-design-v1.1.md` 的 §6（数据模型）/ §7（接口契约）/
  §8（关键流程）——现在你应该能读懂它了，而且会发现本文的好多说法就是从这里翻译来的。
- **读能力账本**：`docs/parity.md` 的 K1–K16，看每一项「必须 / 可改形态 / 不要」是怎么定的。
- **读行为基线**：`docs/test-baseline.md`，找到本文提过的那些条目（T-LIFE-*、S-*）。
- **看后续阶段**：`docs/roadmap.md` 里 M2（配置 + Loader）、M3（核心插件 + HMR）要做什么。
- **继续学 Rust**：`cargo doc` 读标准库（`Option` / `Result` / `Rc` / `RefCell` / `Future` 的
  文档每个都值得看一遍）；遇到看不懂的语法就回 02–04 章；本仓库的 `tests/` 本身就是很好的
  Rust 阅读材料。

## 11.8 动手练

1. 照 11.2 的 13 步走一遍，每走到一站就在纸上写一句「这一步解决什么问题」。走完对一下各章的
   「小结」，看有没有理解偏的地方。
2. 不看文档答 11.6 的十问；答不出来的那几题，回到对应章节（每问在 11.4 的术语表里都指了落点）。
3. 挑一条你还没读过的测试（从 11.2 的表里选），先读名字猜它证明什么，再读实现，最后去读它测的
   那段源码。
4. 找一个 `grep` 能答的问题（比如「哪些地方发过 `internal/service`」），答完把命令记下来，
   以后读别人的仓库也这么干。

## 11.9 小结

- 模块图：`kernel.rs` 是中心，`fiber.rs` 是最大的那个，`context.rs` 是入口。
- 13 步读码顺序（11.2 表）+ 每站配一份测试。
- 三个习惯：先读模块注释（为什么）→ 再读 `pub` 面（接口）→ 最后读测试（行为）。
- 术语表：读到不认识的词就查 11.4；常见疑问见 11.5；十问自查见 11.6。

回到 [README](README.md) 看目录，或从 [第 05 章](05-card1-context-and-effects.md) 重新开始读真代码。
