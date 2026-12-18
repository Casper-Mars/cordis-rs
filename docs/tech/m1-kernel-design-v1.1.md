# M1 内核技术方案：cordis-core + cordis-runtime（Cordis V4 内核重写）v1.3

- 状态：已与 M1 卡 1–5 实现对齐（v1.3，2026-12-18）
- 文件名：沿用 `m1-kernel-design-v1.1.md` 以免断链（内容为 v1.3；wiki 锚点与多处链接指向该路径）
- 作者：CTO
- 日期：2026-12-17（v1.2：2026-12-18；v1.3：2026-12-18）
- 输入：cordis-rs issue #2 工作项 1–9；`docs/roadmap.md` §3 @ `d1a5a3c`；`docs/parity.md` v1.0；`docs/test-baseline.md`；上游 deepseek-harness @ `d87fa15`
- 版本说明：**v1.0 把 issue #2 的第 10、11 项（Host Ports、引擎协议 facade）一起做进了 M1**，随之带进来 Storage/SQLite、session/turn/approval、PROTO/EVT。那是错的——M1 是重写 Cordis V4 内核，不是重写 dsh；宿主能力与外壳协议属于 embedding 层，内核语义稳了再谈。v1.1 撤出这两项（§1.2），并去掉它们带出来的数据模型、接口与流程。
- 版本变更：**v1.3（2026-12-18）与 M1 卡 2–5 实现对齐**——§4 / §5.2 / §5.3 / §6.1 / §6.2 / §6.3 / §6.6 / §7.1 / §7.2 / §7.3 / §7.4（续编 D-M1-21–D-M1-50）/ §8.1 / §8.2 / §8.4 / §9.1 / §9.2 / §9.3 / §10.1 / §10.2 / §11.1 / §11.4 按 `task/m1_dev_events`（PR #11）、`task/m1_dev_service`（PR #12）、`task/m1_dev_runtime`（PR #13）与 hello 示例（卡 5，PR #14）的实际实现改准；文末新增附录 A（M1 全量回归计数）；验收定义不变。
- v1.2（2026-12-18）与 M1 卡 1 实现对齐：§6.2 / §6.3 / §6.4 / §6.5 / §7.1 / §7.3 / §7.4 / §8.1 / §8.4 按 `task/m1_dev_core` 的实际实现改准；§2.1 / §3 的 DI 用例归属按 Leader 裁决改为「卡 3 的 DI 收敛用例归 S-SVC 组」（不再引用 S-STATE-04/05）。

## 1 结论

**M1 只做一件事：把 Cordis V4 的内核语义用 Rust 重写到位** —— Context、ServiceRegistry、EventBus、Fiber、Effect、Plugin + inject 六件，配一个单线程执行器（tokio current_thread + LocalSet），用 dsh 的 11 条生命周期/effect 用例做行为基线，收在一个 hello plugin 上。

三条口径先定死：

1. **内核只认 Cordis 语义**。Context 树、服务表、事件总线、Fiber 六态、effect 归属、插件与 inject。不出现 dsh 的 agent 概念（session / turn / approval / tool），也不出现宿主能力（Storage / LLM / Workspace / Telemetry / Clock）。
2. **内核不依赖 tokio**。`cordis-core` 只有 `Rc`/`RefCell` 逻辑 + 一个单方法 `LocalSpawner` 抽象；tokio current_thread + LocalSet 落在 `cordis-runtime`（D2）。
3. **状态语义照 dsh 的判定顺序，不照它的实现形态**。六态、epoch、committed、effect 注册门、五种派发逐条对齐 K2–K9、K12；Proxy、`this` 绑定、模块缓存不搬（K15 不要）。

改动范围：2 个 crate（`cordis-core`、`cordis-runtime`）+ 行为基线测试 + hello plugin 示例；10 条库 API；无数据库、无协议、无 Port。最需要盯的假设：§11.1 A-1（行为基线是否真代表 dsh 的语义）与 A-2（单线程模型能否等价表达 dsh 的时序）。

### 1.1 选项对照

| 选项 | 做什么 | 代价 | 结论 |
| --- | --- | --- | --- |
| 维持现状 | 不写内核，M2–M6 全部空转 | 无进展；11 条生命周期基线没有执行体，`parity.md` 的语义无从验证 | 否 |
| 最小改动 | 只做 Cordis 六件 + 执行器，不写基线移植、不写 hello plugin | 省掉测试与示例那部分；但 M1 的两个退出条件（基线用例全绿、hello plugin）就没了判据，语义对错说不清 | 否，留作回退档（§9.4） |
| v1.0（已撤） | 内核 + 8 个 Host Port（含 SQLite 默认实现）+ HTTP/WS 协议 facade（session.prompt / watch / approve / 11 条事件） | 范围翻倍；把 embedding 层的概念带进一个以「语义正确」为目标的里程碑；这些接口在 M1 阶段没有真实消费者（loader 在 M2、外壳在 M6），形状只能靠猜 | 否 |
| 推荐（本方案） | 内核 + 执行器 + T-LIFE 基线移植 + hello plugin | 只有内核本身的工作量；验收判据明确 | 是 |

一句话说不做会怎样：没有内核，M2 的 loader、M3 的插件、M4 的动态后端都没有可挂的语义基座。

### 1.2 范围修正（issue #2 与 roadmap §3 的越界项）

事实是：issue #2 的正文第 10、11 项确实写着「Host Ports 骨架……的 trait 与默认本机实现」「引擎协议 facade 最小版：HTTP+WS 的 session.prompt / watch / approve 与结构化事件」，roadmap §3 同一处也写着；SQLite 来自 `docs/embedding-contract.md` §4 的 PORT-2 默认实现，session/turn 来自同文件 §3 的 PROTO/EVT。所以 v1.0 不是凭空加的。

但这三项（issue 两项 + 契约的 M1 映射）本身越界了：dsh 的 `vendor/cordis` 里没有 Port、没有协议、没有 session——它们是 embedding 层的东西，被 M0 的契约顺手标成了 M1，v1.0 又照抄了一遍。按「M1 = Cordis V4 内核」这个前提，v1.1 撤出：

- Host Ports（8 个 trait 与默认本机实现）、Storage/SQLite、LLM 适配器；
- 引擎协议 facade、PROTO-1–8、EVT-1–11、session / turn / approval / tool 这些内置插件；
- 契约里随之作废的 API-12、API-13、API-14，以及 API-11 的数据目录类字段（已按契约 v1.1 移出；`RuntimeConfig` 在 M1 只剩 `log_level`，见 §7.4 D-M1-03）。

**文档与 issue 已同步（2026-12-17，D14 记录边界）**：`docs/roadmap.md` v0.3（§0 / §8 / §12 重写，M4 / M5 降为可选扩展、M6 关闭）；issue #2–#7 按新边界重审；`docs/embedding-contract.md` v1.1 只留内核库 API（API-1–API-11、API-15 / API-16、API-17），PROTO / EVT / PORT 与 session / turn / approval 移出；`docs/embedding-compatibility.md` 与 `docs/plugin-distribution.md` 标后置；`docs/technical-design.md` v0.2。

## 2 目标与非目标

目标（issue #2 工作项 1–9，逐项落点见 §2.1）：

1. `cordis-core` 骨架：Context、ServiceRegistry、EventBus、Fiber、Effect、ServiceKey、Plugin trait。
2. 单线程执行器：tokio current_thread + LocalSet；内部状态 `!Send`（`Rc` + `RefCell`）。
3. Context 树：isolate 与 intercept 语义。
4. 服务生命周期：provide / get / 类型化查询 / 动态字符串查询 / 退役收敛。
5. DI：inject 解析、缺依赖 Pending、就绪自动 apply、更新后重算。
6. Fiber 状态机：六态、restart / update / dispose。
7. Effect：generation 归属、LIFO、异步清理等待、卸载期拒绝注册、重入（对齐 dsh P2）。
8. 事件：五种派发 + context filter + 监听归属 fiber。
9. 失败隔离与可观察。

再加两条收尾项（M0 账本/契约里带出来，属内核范围）：公开 API 文档门禁（K16，M1）、行为基线测试套件（T-LIFE-01–11 移植）。

非目标（明确不做 + 原因）：

- Host Ports 与默认本机实现（Storage / SQLite、LLM、Workspace、ToolExecutor、ApprovalPolicy、Secrets、Telemetry、Clock）：embedding 层，M1 不做（§1.2）。
- 引擎协议 facade、PROTO/EVT、session / turn / approval / tool：同上。
- loader / entry 树 / patch / include / group / 热重读（L1–L7、L11–L13）：M2。Context 的 `base_url` 等 entry 元数据也留到 M2（§7.4 D-M1-04）。
- 配置两段式与 volatile（K10、K11）：M2。M1 只有「激活时校验一次」的最小 Config。
- 配置表达式（L9）：D9 不做，内核不认 `!!js`。
- timer / logger-console / hmr（T1、T2、H1–H3、O1）：M3。logger 只做内核门面（无 exporter 多路注册与级别过滤）。
- wasm / cdylib 动态后端（D-10）：M4。内核只留插件身份这一层，不定义 `PluginLoader` trait。
- preset / profile（D10）：M6。
- `cordis-sdk`（derive 宏）：M1 不交付，插件作者手写 trait impl。
- 多 Runtime 的进程模型与调度：M1 只保证「一个 Runtime = 一个内核线程」，多实例由宿主自己起。

### 2.1 9 项对齐表（issue #2 → 契约 → parity）

| issue #2 工项 | 承载 crate | 契约条目 | parity | 验证 |
| --- | --- | --- | --- | --- |
| 1 `cordis-core` 骨架 | core | API-1–API-6、API-17 | K1–K9、K12 | AC1 |
| 2 单线程执行器 | runtime | API-9、API-10 | K4 | S-EXEC-01–03 |
| 3 Context 树 isolate / intercept | core | API-1 | K1、K2、K12 | S-SCOPE-01–05 |
| 4 服务生命周期与退役收敛 | core | API-2 | K2 | S-SVC-01–06 |
| 5 DI 解析与收敛 | core | API-3、API-6 | K3、K7 | T-LIFE-07/08、卡 3 的 DI 收敛用例（归 S-SVC 组） |
| 6 Fiber 状态机 | core | API-6 | K4 | S-STATE-01–06 |
| 7 Effect | core | API-4 | K5、K6 | T-LIFE-01–11 |
| 8 事件 | core | API-5 | K8、K9 | S-EVT-01–08 |
| 9 失败隔离与可观察 | core | API-8、API-17 | K7、K13 | S-FAIL-01–04 |
| 附带：公开 API 文档门禁 | 两个 crate | — | K16（M1） | 构建期 `missing_docs` 拒绝 |
| 附带：行为基线测试套件 | tests | — | K2–K9 | T-LIFE-01–11 全绿 |

契约里标着 M1、但不在上面 9 项里的条目（API-12、API-13、API-14、API-11 的数据目录字段，以及全部 PORT/PROTO/EVT）：已随 Host Ports 与协议 facade 一起移出（契约 v1.1，§1.2）。

## 3 AC 覆盖表

| AC | 来源 | 模块 | 接口 | 数据（状态） | 验证方式 |
| --- | --- | --- | --- | --- | --- |
| AC1 内核六件可用 | issue#2 / roadmap | core | API-1–API-6 | §6.2–§6.6 | `cargo test -p cordis-core` |
| AC2 六态与转移等价 | K4 / roadmap | core | API-6 | §6.4 状态转移表 | S-STATE-01–06 |
| AC3 effect 归属 / LIFO / 异步等待 / 注册门 / 重入 | K5、K6 / T-LIFE | core | API-4 | §6.5 | T-LIFE-01–11 |
| AC4 五种派发 + filter + 归属 | K8、K9 | core | API-5 | §6.6 | S-EVT-01–08 |
| AC5 DI 收敛 | K3 | core | API-3、API-6 | §6.4 inject/epoch | T-LIFE-07/08、卡 3 的 DI 收敛用例（归 S-SVC 组） |
| AC6 单线程执行器与优雅关闭 | API-9、API-10 | runtime | API-9、API-10 | §5.3 | S-EXEC-01–03 |
| AC7 失败隔离与可观察 | K7、K13 | core | API-8、API-17 | §6.4 error | S-FAIL-01–04 |
| AC8 M1 行为基线全绿 | roadmap 退出条件 | tests | — | — | T-LIFE-01–11 |
| AC9 hello plugin 示例（声明依赖、提供服务、监听事件、卸载清理） | roadmap 退出条件 | example | API-1–API-6、API-8 | — | 示例测试 |
| AC10 内核不依赖 tokio 与宿主能力 | 本方案不变式 | core | — | — | `cordis-core` 依赖检查 |
| AC11 方案不写排期、不写实现代码 | 本卡 | — | — | — | 本文档自查 |

验证方式里的 S-、T- 编号在 §10.1 定义；T- 编号与 `docs/test-baseline.md` 一致。

## 4 现状与改动点

现状（v1.3）：M1 卡 1–5 已把本章的交付物合入 `feature/cordis-rs-2`（`crates/cordis-core`、`crates/cordis-runtime`、T-LIFE 移植 + S-* 测试、hello 示例与全量回归；文件落点见 §10.1 的归属表）。本章保留方案期的 crate 级切分，不改成文件级改动清单。

| 新增 crate | 内容 | 依赖 | 谁用 |
| --- | --- | --- | --- |
| `crates/cordis-core` | Context / ServiceRegistry / EventBus / Fiber / Effect / Plugin / ServiceKey / 错误 / 事件描述符 / `LocalSpawner` trait / Logger 门面 | std、futures（只要 trait）、serde_json（配置原文） | 插件作者、runtime |
| `crates/cordis-runtime` | 单线程执行器（tokio current_thread + LocalSet）、Runtime / RuntimeHandle、默认 Logger sink | core、tokio | 宿主 |
| 行为基线测试 | T-LIFE-01–11 移植 + S-* 新写 | core、runtime | 验收 |
| `hello plugin` 示例 | 声明依赖、提供服务、监听事件、卸载清理 | core、runtime | M1 退出条件的判据 |

依赖方向（单向）：`runtime → core`；core 不反向依赖任何执行器或宿主能力。

本次不改：`docs/` 里原有的 7 份文档（其范围修正已由 D14 与 roadmap v0.3 单独完成，见 §1.2）；wiki 只加导航指针。

## 5 总体设计

### 5.1 组件与依赖

```text
宿主线程
  └─ cordis-runtime：Runtime（tokio current_thread + LocalSet）
       ├─ RuntimeHandle：spawn_local / run_on_reactor / block_on / shutdown
       └─ cordis-core（!Send：Rc + RefCell）
            Context · ServiceRegistry · EventBus · Fiber · Effect · Logger 门面
```

| 组件 | 职责 | 同步 / 异步 | 失败后的行为 |
| --- | --- | --- | --- |
| core 状态机 | Context 树、服务表、事件总线、Fiber 转移、effect 栈 | 状态转移同步；apply 与清理异步等待 | 失败进 `Failed` + logger + `internal/status`；不自动重试 |
| 执行器 | 驱动转移、`spawn_local`、`block_on` | 异步 | 任务内 panic 在 fiber 边界被捕获，转 `Failed` |
| Logger 门面 | 四级日志，交给已装的 sink | 同步 | sink 失败只丢这一条，不影响内核 |

### 5.2 crate 边界（每条都能检查）

1. M1 的 workspace 只有两个 crate：`crates/cordis-core`（内核语义：Context / ServiceRegistry / EventBus / Fiber / Effect / Plugin / Logger 门面）与 `crates/cordis-runtime`（单线程执行器 + Logger sink 接线）；依赖方向单向 `runtime → core`（§9.1、D-M1-41）。
2. `cordis-core` 的依赖里没有 tokio、没有异步运行时、没有 HTTP/文件/进程（构建期可查：`cargo tree -p cordis-core -e normal` 只有 `futures-util` + `serde_json`）。tokio 只进 `cordis-runtime`，features 只有 `rt` / `sync` / `time`（不装 io 驱动、无多线程）。
3. 内核状态 `!Send`：`Context`、`Fiber`、`KernelState`、`EventBus` 都是 `Rc`/`RefCell`；能给别的线程的只有纯数据（配置原文、错误值、`RuntimeHandle` 的编号 + 内核线程 id，D-M1-42）。
4. 内核不认识 agent 概念（session / turn / approval / tool），也不认识宿主能力（Storage / LLM / …）。M1 的内核只有 Cordis 的那几类对象。
5. 内核不认识动态后端：只保留「插件身份」一个概念，`PluginLoader` 在 M4 定。

### 5.3 线程模型

- 一个 Runtime = 一个 tokio `current_thread` 运行时 + 一个 `LocalSet`；`block_on` 跑一个 `LocalSet` 任务（同时驱动逻辑环）。**内核线程 = 建 `Runtime` 的那个线程**（`Context` 是 `!Send`，D-M1-41）。
- `RuntimeHandle` 是 `Send + Sync + Clone + Copy` 的纯数据句柄（Runtime 编号 + 内核线程 id），真实状态在线程本地登记表（`Weak<Core>`）里按编号找；条目由 `Core::drop` 自摘（D-M1-42）。
- API-10 的三个入口（`spawn_local` / `run_on_reactor` / `block_on`）都要求在内核线程上调用：错线程返回 `lifecycle.wrong_thread`，不 panic；`Runtime` 已经被丢掉时回 `internal`（D-M1-42 / D-M1-43）。跨线程搬活由宿主自己搭消息通道（M1 不提供跨线程入口）。
- 嵌套 `block_on` 的判据是 tokio 自己的上下文判定 `Handle::try_current()`：在同一个 Runtime 的 `block_on` 里再调一次、在 A 的 `block_on` 里调 B 的、或宿主在自己的 tokio 运行时里调，一律回 `internal`，不 panic（D-M1-43）。
- `spawn_local` / `run_on_reactor` 是「投出去 ≠ 立刻跑」：任务排在 `LocalSet` 里，等下一次驱动环（`block_on(yield_now())` 是最小的一轮，D-M1-43）；执行器关闭后回 `internal`（D-M1-45）。
- `shutdown` 的未来只在**建 Runtime 的那个线程**上驱动才有意义：别的线程上创建 / poll 它静默 no-op（第一次 poll 就完成、一条 effect 都不清、不报错）；与这个 Runtime 无关的 tokio 上下文里 poll 没有兜底（D-M1-44）。
- 需要并行就开多个 Runtime（多 realm），不把内核改成共享并发（D2）。
- 没有协议线程、没有 storage 工作线程、没有事件订阅通道：M1 的内核线程就是全部。

## 6 数据模型

内核状态全在内存，不落盘、没有数据库；本章写清状态对象的字段、约束与生命周期。

### 6.1 状态对象总览

```text
KernelState（root 唯一，Rc；内部用 RefCell / Cell）
  ├─ services: ServiceRegistry      （by_label / root_labels / next_impl_uid，§6.3）
  ├─ runtimes: HashMap<PluginKey, PluginRuntime>（插件运行记录，K7；只增不删）
  ├─ events: EventBus               （§6.6）
  ├─ log_sink: Option<Rc<dyn LogSink>>（M1 只有一个，D-M1-08）
  └─ 编号分配器：next_ctx_id / next_label / next_fiber_uid / next_effect_generation / next_effect_seq
Context 节点（不可变，写时复制）
  ├─ parent / fiber / scope 覆盖链 / intercept 覆盖链（没有 filter 字段，见 §6.2）
Fiber（Rc<RefCell>）
  ├─ state / error / inject / epoch / committed / provisions
  ├─ config_revision / applied_config_revision / config_raw / config_effective
  └─ effects（栈）→ Disposer（一次性清理句柄）
EventBus（Rc<RefCell>）
  ├─ hooks: Vec<HookEntry>（名字 + 参数/返回签名、三形态回调、归属 fiber uid、prepend/global/removed）
  └─ signatures: 事件名 → 参数类型（签名冲突的永久记账，D-M1-27）
```

### 6.2 Context 与作用域（K1、K2、K12；API-1）

| 字段 | 类型 | 可空 | 默认 | 含义 / 约束 |
| --- | --- | --- | --- | --- |
| id | u64 | 否 | 递增 | 诊断用节点序号，不参与任何等价判断 |
| parent | `Option<Rc<ContextNode>>` | 是 | 根为无 | 父上下文；extend / isolate / intercept 只造子，绝不改父（K1 边界） |
| fiber | `Rc<FiberCell>` | 否 | 根 fiber | 事件与 effect 的归属就等价于归它 |
| scope | `Rc<ScopeOverlay>` | 否 | 空链 | 名字 → Label 的覆盖；查不到回落根作用域表 `KernelState.services.root_labels`（等价于 dsh 的根 isolate 表） |
| intercept | `Rc<InterceptOverlay>` | 否 | 空链 | 名字 → intercept 值（`Rc<dyn Any>`）；合并顺序见约束 |
| filter | — | — | — | **M1 未建**：事件过滤改用派发时的 `EventScope`（按归属 fiber uid 比对，见 §6.6 / §7.2），Context 节点不带谓词 |

约束：
- 三个构造入口：`extend()` = 同一 fiber、同一 scope/intercept 的新节点（M1 不带 meta）；`isolate(name, label)` = 只改一个名字的覆盖，`label` 不给就新分配；`intercept(name, cfg)` = 只加一个名字的覆盖。
- 隔离不回退（K2 的测试「does not inherit the injected view across an isolation boundary」）：新 label 没有 provider 时，读这个服务是「没有实现」，不回落到父作用域的已注入视图。
- intercept 合并优先级（K12）：注入处元数据最低，然后是祖先 intercept（离根近的在前），由服务自己的合并函数合并；合并顺序即优先级，不按名字覆盖。
- M1 的 Context 不含 `base_url` 等 entry 元数据（§7.4 D-M1-04）。
- **M1 的 ContextNode 只有 id / parent / fiber / scope / intercept（+ 内核引用）**：表里的 `filter` 字段没建也不建（过滤走派发时的 `EventScope`，§7.2）；`scope` 查不到时回落 `root_labels` 已在卡 3 落地（`context::resolve_label`，§6.3）。

### 6.3 服务注册表（K2、K3；API-2）

| 字段 | 类型 | 可空 | 默认 | 含义 / 约束 |
| --- | --- | --- | --- | --- |
| by_label | `HashMap<Label, Rc<Impl>>` | — | 空 | 键是隔离标签不是名字（同 label 即同作用域） |
| root_labels | `HashMap<ServiceName, Label>` | — | 空 | 根作用域表；provide 时缺失就分配默认 label |
| props | `HashMap<ServiceName, PropertyKind>` | — | 空 | **M1 未建**：只有 service、没有 accessor，建了也没人读（D-M1-36，随 accessor 留给后续卡） |
| next_impl_uid（在 `ServiceRegistry`）/ next_label、next_fiber_uid（在 `KernelState`） | u64 | 否 | 1 | 恒等分配；`next_impl_uid` 单调递增不复用（D-M1-39） |
| runtimes | `HashMap<PluginKey, Rc<PluginRuntime>>` | — | 空 | 插件运行记录（K7）；按插件身份 intern、只增不删（D-M1-39） |

Impl（一次 provide 的产物）：

| 字段 | 类型 | 可空 | 默认 | 含义 / 约束 |
| --- | --- | --- | --- | --- |
| uid | u64 | 否 | 递增 | 进依赖 epoch 计算（K3） |
| name | ServiceName | 否 | — | 服务名 |
| provider | `Weak<FiberCell>` | 否 | — | 提供方 fiber（**只持 `Weak`**：存强 `Context` 会凑成 `fiber.provisions → Impl → ctx → fiber` 的强环，D-M1-32）；原设计的 `ctx` 字段不建 |
| value | `Rc<dyn Any>` | 否 | — | 服务本体（类型化查询由 ServiceKey downcast） |
| check | `Option<Rc<dyn Fn(&dyn Any) -> bool>>` | 是 | 无 | 可用性谓词；逐个校验（K3） |
| isolate | Label | 否 | — | 提供时钉住的标签；blocked move 后可能与 ctx 当前标签不同（K2 边界） |
| dependents | `Vec<Weak<FiberCell>>` | — | 空 | 退役要等它们清完（K2/K3） |
| generation | u64 | 否 | 0 | 退役代际：退役后不再接新依赖方 |
| release | — | — | — | **没有单独的 signal**：等待退役的调用方直接 join 依赖方的 `settled()`，依赖方收敛就把它唤醒；无执行器时这里就是依赖方卸载的驱动点（D-M1-33） |

约束：
- 同 label 重复 provide → `lifecycle.service_conflict`，不改表（K2 边界）；provide 的默认标签分配放在 effect setup 里，注册门先拒就不往 `root_labels` 写空条目（D-M1-40）。
- 严格查询只在提供方 fiber `Active` 时返回（K2 的 strict get）。**`get` / `service` 不看可用性谓词**（`check`），只在依赖就绪判断（`compute_epoch`）里被问——对齐 dsh 的 `_getImpl` / `_checkImpl`（D-M1-35）。
- 可用性谓词来自额外 API `Context::provide_with_check`（D-M1-34）；谓词返回 `false` 时依赖方停在 `Pending`，谓词 panic 收口成「不可用」并记一条 `plugin.panicked` 日志。
- provide 的 disposer 是异步清理：先从 store 摘掉并 notify → 等 dependents 归零（依赖方 teardown 期间仍能读服务）→ 再从 `provisions` 移除；等待用 `settle_dependents`：只打断「一轮走完快照没变」的无进展忙等（记 warn 放行），「清理永不 settle」不设默认超时（D-M1-38）。
- 服务退役要触发依赖方收敛：notify 按注入声明与作用域过滤，逐个校验 + 重算 epoch，同一批还要发 `internal/service`（按作用域过滤，payload 只有 `name`；走 crate 内部的 `DispatchScope::OwnedBy`，D-M1-22 / D-M1-28）。notify 是**同步级联**：`notify_status → notify_service → refresh → schedule → note_loading → set_transient → notify_status`，调用栈随原本 Active 的提供方链线性增长（现测 5 级，D-M1-37）。
- 动态交叉依赖成环（A↔B）**无环检测**，退役会互等 dependents（与 dsh 同口径，D-M1-38）。
- `runtimes` 只增不删：按插件身份 intern，同一插件多个 fiber 共用一条；M1 不做运行记录回收（fiber 全部走光后记录仍在表里）。**销毁后的服务表状态**：`by_label` 的实现由 provide 的 disposer 摘掉；`root_labels`、`runtimes`、`next_impl_uid` 都不回收，同名下一次 provide 复用同一个默认标签（D-M1-39）。

### 6.4 Fiber（K3、K4、K7；API-3、API-6）

| 字段 | 类型 | 可空 | 默认 | 含义 / 约束 |
| --- | --- | --- | --- | --- |
| uid | `Option<u64>` | 是 | Some | 身份；dispose 后为 None（状态判定的第一条） |
| parent | Context | 否 | — | 父上下文 |
| ctx | Context | 否 | — | `parent.extend + 绑定 fiber` 的子上下文 |
| state | FiberState | 否 | Pending | 六态；`Loading` 从「激活转移排好」到「apply 收尾」都算（含已排队、尚未被驱动那一段）；`Loading` / `Unloading` 是转移中态，由转移代码显式设置并优先于推导值 |
| error | `Option<CordisError>` | 是 | 无 | 激活失败原因；只有 `update()` 清（K4 边界） |
| config_raw | Value | 是 | null | 原始配置；M1 不求值、不惰性解析 |
| config_effective | `Option<Value>` | 是 | 无 | 最近一次激活或保留实例的更新实际用的配置（K10 的字段在 M1 先保留写入点） |
| inject | `Vec<InjectEntry>` | 否 | 空 | 依赖声明；`internal/plugin` 可以追加（T-LIFE-07） |
| runtime | `Option<Rc<PluginRuntime>>` | 是 | 根 fiber 无 | 插件运行记录 |
| revision | u64 | 否 | 0 | restart 递增，进 epoch |
| config_revision | u64 | 否 | 0 | update 递增，用于「被取代的更新不覆盖缓存」 |
| epoch | `Epoch`（Inactive 或 Active{revision, 每个依赖的 impl uid}） | 否 | Inactive | 「依赖是否就绪且未变」的判定值（K3） |
| committed | `Option<Map<Name, Rc<Impl>>>` | 是 | 无 | 本轮激活占用的依赖；保活到对方清完 |
| provisions | `Vec<Rc<Impl>>` | — | 空 | 本 fiber 提供的实现 |
| effects | Effect 栈（§6.5） | — | 空 | 注册序 |
| inertia | `Option<Inertia>` | 是 | 无 | 正在跑的转移；等待者挂在它上面 |
| hooks | `Map<EventName, Vec<HookHandle>>` | — | 空 | per-fiber 的 `internal/update` 链（K9） |
| name | `Rc<str>` | 否 | "root" | M1 就是插件名（`ctx.inject` 的匿名插件是 `anonymous`）；根 fiber 是 `root`。K4 的「取自最近的有名祖先」要等 §6.2 的 Context 有 name 字段（M1 没有），留给后续卡 |

**状态判定（顺序不能换，K4）**：1) uid 为 None → `Disposed`；2) error 有值 → `Failed`；3) epoch 非 Inactive → `Active`；4) 否则 → `Pending`。转移中态（`Loading` / `Unloading`）由转移代码显式设置，不由上式推导，且**优先于推导值**（`state()` = 转移中态，否则按上式推导）；只有「Active ↔ 非 Active」的翻转才会 notify 自己提供的服务（K4）。

**转移表**：

| 从 | 到 | 触发 | 约束 |
| --- | --- | --- | --- |
| Pending | Loading | 依赖全就绪（epoch 从 Inactive 变 Active）且没有在跑的转移 | 先记 committed 与 dependents |
| Loading | Active | apply 成功且 epoch 仍是本轮 | 回写 state 前校验 generation |
| Loading | Failed | apply 返回 Err 或 panic 且 epoch 仍是本轮 | 记 error；不自动重试 |
| Loading | Unloading | apply 期间 epoch 变了（依赖被换 / 被撤） | 被取代的激活也要清理，但不覆盖新目标（K4 边界） |
| Active | Unloading | epoch 变回 Inactive 或变成新 epoch | 先 notify 依赖方，再等它们清完 |
| Unloading | Pending 或 Loading | 清理结束，按当前 epoch 重算 | 就没绪就 Pending，就绪就 Loading |
| Failed | Loading | 只有 `update()` 清 error 后重算 | `restart()` 不清 error（K3 边界）：Failed 的 fiber 调 `restart()` 途中仍报 `Failed`，不进 `Loading` |
| 任意（含 Failed / Pending） | Unloading | 清理入口 `run_unload` **有清理要跑**（`has_cleanup_work()`）时置转移中态 | 转移中态由转移代码显式设置、优先于推导值；所以 Failed 的 fiber 在真的卸载本轮 effect 时短暂报 `Unloading`；没有清理要跑时直接早退、不置 |
| 任意 | Disposed | `dispose()`：uid = None | 之后 restart / update / effect 全部拒绝 |

约束：
- `inertia` 串行化：同一时刻只有一条转移在跑；新 epoch 先记下，等当前转移结束再决定下一步（K4）。
- 转移中态优先于推导值；`Loading` 的起点在 `schedule()` 的 `note_loading`：`uid` 非空、`error` 为 None 且这一轮 `needs_load`（epoch 或配置轮次变了）时置，不等 `run_load`。所以解挂轮次（epoch 从 Active 翻成 Inactive）也会先置 `Loading`，有清理要跑时再由 `run_unload` 改成 `Unloading`（没清理则在收尾时清掉）；`dispose()` 先清 `uid`，不置 `Loading`（§7.4 D-M1-18）。
- `await()` 等当前 inertia 链结束并把 error 重抛；`restart()` = revision+1 → 重算 epoch → await；根 fiber 的 `dispose()` 等于 `restart()`（K4）。
- apply 里的 panic 在 fiber 边界被捕获，转 `Failed` + `plugin.panicked`，不能把 panic 传到内核线程。
- 子 fiber 的 disposer 由父 fiber 的 effect 拥有；`internal/plugin` 发布后才解析 inject（K7、K4）。

### 6.5 Effect 与 Disposer（K5、K6；API-4）

| 字段 | 类型 | 可空 | 默认 | 含义 / 约束 |
| --- | --- | --- | --- | --- |
| id | `(generation, seq)` | 否 | 递增 | generation = 该 fiber 本轮激活的代际；seq = 注册序 |
| label | `Rc<str>` | 否 | "anonymous" | `getEffects()` 诊断树（K5） |
| parent | `Option<EffectId>` | 是 | 无 | 嵌套 effect（经显式 `EffectScope`，§7.1） |
| setup | `Pending / Done / Failed` | 否 | Pending | setup 屏障：卸载要等它 |
| disposables | `Vec<Rc<Disposer>>` | — | 空 | 本 effect setup 产出的清理，按逆序调用 |
| state | `Live / Disposing(join) / Done` | 否 | Live | 单次调用 + 可 join |

Disposer 语义（K5、K6）：
- 只跑一次；第二次调用返回同一次的结果（join），不重跑（T-LIFE-04）。
- 先入表后跑 setup：注册进栈在 setup 之前完成，好让重入的卸载能 join setup 与已收集的清理（K6/P2，T-LIFE-01、T-LIFE-10）。
- 注册门：`uid` 非空且 state 不是 `Unloading`，否则 `lifecycle.inactive_effect`（T-LIFE-05）；`Pending`/`Loading` 期间注册合法（T-LIFE-06）。
- 清理顺序：同一个 effect 内**先按逆注册序清子 effect，最后跑自己的 disposer**（「子逆序 → own」，§7.4 D-M1-11）；fiber 卸载时各顶层 effect 并发（K5 边界）。
- 失败回滚：setup 立即失败 → 逆序回滚已收集的清理并把错误上抛（调用方可以 `?` 变成 fiber Failed，T-LIFE-02）；setup 是未来且失败 → 回滚 + logger.error，不改 fiber 状态（T-LIFE-03）。
- disposer 里再注册 effect 必然失败（state 已是 Unloading）——这是「重入语义」的落点，不另加判断（K6 边界）。

### 6.6 EventBus 与 Hook（K8、K9；API-5）

| 字段 | 类型 | 可空 | 默认 | 含义 / 约束 |
| --- | --- | --- | --- | --- |
| name + arg/ret 签名 | 事件名 `&'static str` + 参数类型 `TypeId` + 返回类型 `TypeId` | 否 | — | 注册时记签名，派发时按签名筛选（§7.2） |
| owner_uid | `Option<u64>` | 是 | `None` | 归属 fiber 的 uid（**只记 uid、不持 Context**；`None` = 登记时归属的 fiber 已 dispose，过滤时谁都匹配不上，D-M1-21） |
| callback | 类型擦除回调（plain / query / waterfall 三种形态；M1 全是同步 Fn，D-M1-23） | 否 | — | 见 §7.2 |
| prepend | bool | 否 | false | 插到同名 hook 最前 |
| global | bool | 否 | false | 绕过作用域过滤 |
| removed | bool | 否 | false | 派发快照里跳过；waterfall 里改调 next（K8/U4） |

约束：
- 注册即 effect（监听归 fiber，卸载自动摘；T-LIFE 系列的基础）；注册期查签名冲突，同一个事件名已注册成不同参数类型 → `lifecycle.event_signature_conflict`。
- 派发先算快照再逐个调用；删除过的跳过（K8/U4）；`once` 在并发派发里也只跑一次。
- `waterfall` 的 `next` 只能调一次，二次调用回 `internal` 且不重跑下游（D-M1-24）。
- `internal/*` 事件不触发 `internal/dispatch`；`internal/update` 的 fiber 级 hook 链由内置监听组织（K9）。
- 签名冲突是**永久记账**（事件名 → 参数类型只增不删、无上限无淘汰，表长最多等于内核里出现过的不同事件名数）：hook 全部摘掉之后同名换参数类型仍算冲突；派发期签名不匹配的 hook 跳过并记 `lifecycle.event_signature_mismatch` 告警，不阻断本次派发（D-M1-27）。
- 归属只记 fiber uid：同一 fiber 上挂在隔离 ctx 与挂在根 ctx 的监听分不开（要按监听处 ctx 过滤就得让 hook 记 `Context`，M1 不做，D-M1-21）。
- hook 回调在 M1 全同步；「监听返回的未来被拒绝时走它自己的 logger」在 M1 没有落点（D-M1-23）。

### 6.7 生命周期与不落盘

内核状态全在内存：进程退出即丢，没有数据库、没有快照。M1 不做持久化，也不为将来的 loader 预建任何表（M2 的配置不走数据库）。

## 7 接口契约

### 7.1 库 API（M1 的 API 集）

| 编号 | 接口要点 | crate | parity | 形态差异 |
| --- | --- | --- | --- | --- |
| API-1 | `Context::root / root_with_spawner / extend / isolate / intercept` | core | K1、K2、K12 | `extend()` 不带任意 meta（D-M1-04）；`root_with_spawner` 是执行器注入点（D-M1-15） |
| API-2 | `ServiceKey<T>`、`provide`、`get`、`service(name)` | core | K2 | `get` 返回 `Rc<T>` 不是 `&T`（D-M1-01）；额外 API `provide_with_check`（K3 的 `impl.check`，D-M1-34）；`get` / `service` 不看可用性谓词（D-M1-35） |
| API-3 | `Plugin` trait、`ctx.plugin`、`ctx.inject` | core | K3、K7 | 关联 Config 的插件 trait + 注册时擦除为运行记录；不提供类/对象插件形态 |
| API-4 | `ctx.effect`、`ctx.effect_async`、`Disposer` | core | K5、K6 | 增加 `effect_async` 与显式 `EffectScope`（D-M1-05）；`effect_async` 返回 `Result<Disposer, CordisError>`（D-M1-10） |
| API-5 | `on / once / on_with / emit / parallel / serial / bail / waterfall / waterfall_async` | core | K8、K9 | 事件用类型化描述符、注册成三种形态之一（D-M1-06）；过滤用显式 `EventScope`（两形态、无谓词，D-M1-07 / D-M1-22）；M1 的 hook 全同步（D-M1-23）；`serial` / `bail` 返回 `Option<R>`（D-M1-24）；`on_with` 与 `waterfall_async` 是额外公开面（D-M1-19） |
| API-6 | `Fiber` 的 `state / error / await_settled / restart / update / dispose` | core | K3、K4 | `await()` 改名 `await_settled()` 以免与关键字冲突；`error()` 返回 `Option<CordisError>` 克隆值（D-M1-09） |
| API-7 | `Config` trait（校验 + `to_raw`） | core | K10 | `Sized + Clone + 'static`，加 `to_raw(&self) -> Value`（默认 `Value::Null`，D-M1-13）；M1 只有校验；无 schema / volatile（M2） |
| API-8 | `ctx.logger(name) -> Logger` | core | K13 | 门面 + 单个 sink；exporter 注册 = M3（D-M1-08）；阈值由 `cordis-runtime` 在装 sink 那一层接（`Runtime::install_log_sink` + `threshold_sink`，D-M1-47） |
| API-9 | `Runtime::builder / handle / root_context / shutdown`（+ `Runtime::shutdown_timeout` / `install_log_sink`、`RuntimeHandle::shutdown_timeout`） | runtime | K4、K5 | 补 `root_context()`，否则宿主拿不到 Context 来用 API-1（D-M1-02）；`RuntimeHandle` 是 `Send + Sync + Clone + Copy` 的纯数据句柄（D-M1-42）；`shutdown` 是手写 Future，三条驱动路径见 D-M1-44；`shutdown_timeout` 是额外 API（D-M1-46） |
| API-10 | `spawn_local / run_on_reactor / block_on`（+ `cordis_runtime::yield_now`） | runtime | K4 | 三个入口都要求在内核线程调用，错线程返回 `lifecycle.wrong_thread`；`Runtime` 丢掉后回 `internal`；嵌套 `block_on` 回 `internal`（D-M1-43）；`yield_now` 是额外 API（D-M1-46） |
| API-11 | `RuntimeConfig` | runtime | — | M1 只剩 `log_level`（`Default = info`，`new` / `with_log_level`，D-M1-46）；`data_dir` / `workspace_dir` / `plugin_dirs` 随 ports 与 loader 后移（D-M1-03）；阈值只在 `Runtime::install_log_sink` 生效（D-M1-47） |
| API-17 | `CordisError`、`ErrorCode` | core | K4 | 码表见 §7.3 |
| API-12 / 13 / 14 | 订阅投影事件、会话、审批与工具 | — | — | **不属 M1**（随协议 facade 后移，§1.2） |
| API-15 / 16 | Loader entry 面的宿主入口、配置热重读 | — | L1、L2、L3 | **M2** |

关键签名（示意，不是实现）：

```rust
// API-1 Context 树（+ 执行器注入点）
impl Context {
    fn root() -> Context;
    fn root_with_spawner(spawner: Rc<dyn LocalSpawner>) -> Context;
    fn extend(&self) -> Context;
    fn isolate(&self, name: ServiceName, label: Option<Label>) -> Context;
    fn intercept(&self, name: ServiceName, cfg: InterceptValue) -> Context;
}

// 执行器接缝（D-M1-15）：core 只声明这一个单方法 trait；内核只持 Weak<dyn LocalSpawner>，
// 强引用归宿主，宿主丢了 Rc 就退回「等待点驱动」
trait LocalSpawner {
    fn spawn_local(&self, task: LocalBoxFuture<'static, ()>) -> Result<(), CordisError>;
}

// API-2 服务
struct ServiceKey<T> { name: &'static str, .. }
impl Context {
    fn provide<T: 'static>(&self, key: ServiceKey<T>, value: Rc<T>) -> Result<Disposer, CordisError>;
    fn get<T: 'static>(&self, key: &ServiceKey<T>) -> Option<Rc<T>>;
    fn service(&self, name: &str) -> Option<Rc<dyn Any>>;
}

// API-3 插件
trait Plugin: Sized + 'static {
    type Config: Config;
    fn name(&self) -> &str;
    fn inject(&self) -> Inject;
    fn apply(self: Rc<Self>, ctx: Context, config: Self::Config)
        -> LocalBoxFuture<'static, Result<(), CordisError>>;
}
impl Context {
    fn plugin<P: Plugin>(&self, plugin: P, config: P::Config) -> Result<Fiber, CordisError>;
    fn inject<F>(&self, deps: Inject, apply: F) -> Result<Fiber, CordisError>;
}

// API-7 Config（D-M1-13：Clone 供重挂时把配置重新交给 apply；to_raw 写 config_effective）
trait Config: Sized + Clone + 'static {
    fn validate(raw: &Value) -> Result<Self, ConfigError>;
    fn to_raw(&self) -> Value {
        Value::Null
    }
}

// API-4 Effect（同步入口可 `?`；异步入口注册先于 setup）
impl Context {
    fn effect(&self, label: &str, init: impl FnOnce(&EffectScope) -> Result<Disposer, CordisError>)
        -> Result<Disposer, CordisError>;
    fn effect_async(&self, label: &str, init: impl Future<Output = Result<Disposer, CordisError>> + 'static)
        -> Result<Disposer, CordisError>; // 注册门被拒可观察（D-M1-10）
}

// API-6 Fiber
impl Fiber {
    fn state(&self) -> FiberState;
    fn error(&self) -> Option<CordisError>; // 克隆值（D-M1-09）
    fn await_settled(&self) -> impl Future<Output = Result<(), CordisError>>;
    fn restart(&self) -> impl Future<Output = Result<(), CordisError>>;
    fn update(&self, config: Value) -> impl Future<Output = Result<(), CordisError>>;
    fn dispose(&self) -> impl Future<Output = ()>;
}

// API-5 事件（M1 的实现形态；D-M1-21 – D-M1-27）
struct Event<T> { name: &'static str, .. }                 // Copy 轻量句柄；同一名字换参数类型 = 永久冲突
enum EventScope { Unfiltered, Filtered { ctx: Context } }  // 公开两形态、无谓词；内部 pub(crate) DispatchScope 多一种 OwnedBy{fiber_uids}
impl<T: 'static> Hook<T> {
    fn plain<F: Fn(&T) -> Result<(), CordisError> + 'static>(f: F) -> Self;
    fn query<R: 'static, F: Fn(&T) -> Result<Option<R>, CordisError> + 'static>(f: F) -> Self;
    fn waterfall<R: 'static, F: Fn(&T, Next<R>) -> Result<R, CordisError> + 'static>(f: F) -> Self;
}
impl Context {
    fn on<T: 'static>(&self, event: Event<T>, hook: Hook<T>) -> Result<Disposer, CordisError>;
    fn once<T: 'static>(&self, event: Event<T>, hook: Hook<T>) -> Result<Disposer, CordisError>;
    fn on_with<T: 'static>(&self, event: Event<T>, hook: Hook<T>, options: HookOptions) -> Result<Disposer, CordisError>;
    fn emit<T: 'static>(&self, event: &Event<T>, payload: T, scope: EventScope) -> Result<(), EmitError>;
    fn parallel<T: 'static>(&self, event: &Event<T>, payload: T, scope: EventScope)
        -> impl Future<Output = Result<(), EmitError>> + 'static;
    fn serial<T: 'static, R: 'static>(&self, event: &Event<T>, payload: T, scope: EventScope)
        -> impl Future<Output = Result<Option<R>, EmitError>> + 'static;
    fn bail<T: 'static, R: 'static>(&self, event: &Event<T>, payload: T, scope: EventScope)
        -> Result<Option<R>, EmitError>;
    fn waterfall<T: 'static, R: 'static>(&self, event: &Event<T>, payload: T, scope: EventScope,
        terminal: impl FnOnce() -> R + 'static) -> Result<R, CordisError>;
    fn waterfall_async<T: 'static, R: 'static>(&self, event: &Event<T>, payload: T, scope: EventScope,
        terminal: impl FnOnce() -> R + 'static) -> impl Future<Output = Result<R, CordisError>> + 'static;
}
struct EmitError { event: &'static str, errors: Vec<CordisError> }   // From<EmitError> for CordisError：internal 码，details 每条 `<code>: <message>`

// API-9 / API-10 Runtime（D-M1-41 – D-M1-48）
impl Runtime {
    fn builder(config: RuntimeConfig) -> RuntimeBuilder;
    fn handle(&self) -> RuntimeHandle;          // Send + Sync + Clone + Copy 的纯数据句柄
    fn root_context(&self) -> Context;          // 由 RuntimeBuilder::build 建（带执行器注入点，D-M1-48）
    fn config(&self) -> RuntimeConfig;
    fn install_log_sink(&self, sink: Rc<dyn LogSink>); // 阈值包在 sink 外（D-M1-47）
    fn shutdown(&self) -> impl Future<Output = ()> + 'static;
    fn shutdown_timeout(&self, timeout: Duration) -> impl Future<Output = ()> + 'static; // 额外 API
}
impl RuntimeBuilder { fn config(self, config: RuntimeConfig) -> Self; fn build(self) -> Result<Runtime, CordisError>; }
impl RuntimeHandle {
    fn spawn_local<F: Future<Output = ()> + 'static>(&self, fut: F) -> Result<(), CordisError>;
    fn run_on_reactor<F: FnOnce() + 'static>(&self, f: F) -> Result<(), CordisError>;
    fn block_on<F: Future>(&self, fut: F) -> Result<F::Output, CordisError>;
    fn shutdown(&self) -> impl Future<Output = ()> + 'static;
    fn shutdown_timeout(&self, timeout: Duration) -> impl Future<Output = ()> + 'static; // 额外 API
}
// 额外公开函数（D-M1-46）：yield_now() -> impl Future<Output = ()>；threshold_sink(LogLevel, Rc<dyn LogSink>) -> Rc<dyn LogSink>

// API-11 配置（D-M1-03）
struct RuntimeConfig { pub log_level: LogLevel }   // 只有这一个字段；Default = info
impl RuntimeConfig { fn new() -> Self; fn with_log_level(self, log_level: LogLevel) -> Self; }
```

补充约定：
- 插件身份（`PluginId`）：按「类型身份（`TypeId` + 名字）」复用运行记录，同一插件多个 fiber 共用名字与 Config（K7）。
- `ctx.plugin` 在已 dispose 的 fiber 上调用 → `lifecycle.inactive_context`（K7 边界）；M1 的校验是「调用方 fiber 的 `uid` 非空」，不是「Active」（Loading 期间装子插件合法，T-LIFE-06）。
- `Fiber` 是 `Clone` 的句柄（内部 `Rc`），不是值对象。
- 执行器接缝（D-M1-15）：core 只声明 `LocalSpawner`（单方法 `spawn_local`），`Context::root_with_spawner` 是注入点；`Context::root()` 不带执行器，转移由等待点（`await_settled` / `restart` / `update` / `dispose` 的 poll）驱动。内核只持 `Weak<dyn LocalSpawner>`，强引用归宿主；宿主丢了 `Rc` 就退回等待点驱动（记一条 `warn`）。
- 三个签名口径（D-M1-09 / D-M1-10 / D-M1-13）：`Fiber::error()` 返回克隆值；`effect_async` 返回 `Result<Disposer, CordisError>`；`Config: Sized + Clone + 'static` 并带 `to_raw(&self) -> Value`。
- 事件返回值口径（D-M1-24 / D-M1-26）：`emit` / `parallel` 回 `Result<(), EmitError>`；`serial` / `bail` 回 `Result<Option<R>, EmitError>`（`Some` 即 bail 值）；`waterfall` / `waterfall_async` 回 `Result<R, CordisError>`；`EmitError` 转 `CordisError` 用 `internal` 码、`details` 每条 `<code>: <message>`。
- M1 的 hook 全同步（D-M1-23）：`parallel` / `serial` / `waterfall_async` 保留异步入口，await 的是一段立即就绪的工作；§7.2 里「监听返回的未来被拒绝时走它自己的 logger」这一格在 M1 没有落点。
- `internal/*` 的 payload 与触发器在 `cordis_core::internal`；`internal/service` 的 payload 只有 `name`（D-M1-28）。

### 7.2 事件与派发（API-5；K8、K9）

形态约定：
- 事件用类型化描述符寻址：`Event<T>`（名字是 `&'static str`，`Copy` 轻量句柄）。同一名字注册成不同参数类型 → 注册期报 `lifecycle.event_signature_conflict`；这条记账是**永久**的（hook 全部摘掉后同名换参数类型仍算冲突，D-M1-27）。
- 同一个 hook 列表服务全部派发方式；hook 注册时分三种形态：`plain`（无返回，给 emit/parallel）、`query`（有返回值 `Option<R>`，给 serial/bail）、`waterfall`（收 `next`）。派发时按「名字 + 参数类型 + 返回类型」筛出匹配的 hook；不匹配的跳过并记一次 `lifecycle.event_signature_mismatch` 告警（不阻断本次派发）。
- 没有 JS 的 `thisArg`：派发带一个显式 `EventScope`，公开只有 `Unfiltered` 与 `Filtered { ctx }` 两形态（按归属 fiber 过滤，`global` 绕过），**没有谓词**——原设计的 `Filtered{ctx, 谓词}` 未实现，Leader 决定记偏离、不补（D-M1-22）；只用于过滤与归属，不作为监听者参数。内核另有一个 `pub(crate)` 的 `DispatchScope`（多一种 `OwnedBy { fiber_uids }`，`internal/service` 专用），不公开。
- M1 的 hook 回调全是同步的：`plain: Fn(&T) -> Result<(), CordisError>`、`query: Fn(&T) -> Result<Option<R>, CordisError>`、`waterfall: Fn(&T, Next<R>) -> Result<R, CordisError>`。`parallel` / `serial` / `waterfall_async` 保留异步入口（await 的是一段立即就绪的工作；将来 hook 支持异步时签名不变，D-M1-23）。
- `waterfall` 有两个入口：同步 `waterfall` 与 `waterfall_async`，都带调用方给的 `terminal: impl FnOnce() -> R`（链的末端）；语义相同（不调 `next` 即否决，`next` 只能调一次，二次调用回 `internal` 且不重跑下游，D-M1-24）。
- 瀑布链顺序：注册序在**前**的是**外层**（它的 `next()` 返回后面全部 hook + 终端的结果，D-M1-25）。
- bail 判据 = `Option::Some`（dsh 的 `isBailed()` 由 hook 自己给）：`serial` / `bail` 返回 `Option<R>`。

派发语义（K8）：

| 方式 | 行为 | 错误处理 |
| --- | --- | --- |
| emit | 同步跑完所有监听 | 把所有同步错误聚成一个 `EmitError` 后抛出；**M1 没有异步 hook**，「监听返回的未来被拒绝时走它自己的 logger」这一格没有落点（D-M1-23）；单个监听失败不阻断其它监听 |
| parallel | 并发 await 全部 | 同上聚合 |
| serial | 顺序 await，直到某个监听给出 bail 值（`Some`） | 首个 bail 值返回；某个监听报错即中止这条链（`EmitError`） |
| bail | serial 的同步版 | 同上 |
| waterfall | 监听包住 `next` 串成链（末端是调用方给的 `terminal`） | 链上任一 hook / 终端错误即中止（**不聚合**）；`next` 二次调用报 `internal`、不重跑下游 |

错误聚合口径（D-M1-26）：`EmitError { event, errors }` 转 `CordisError` 用 `internal` 码，`details` 每条是 `<code>: <message>`（机读码在最前）；`From<EmitError> for CordisError` 是这条转换的唯一入口。

内置事件（K9，全部 M1 提供派发点，且全部是内核自己的）：`internal/plugin`、`internal/status`、`internal/service`、`internal/update`（waterfall，跳过 next 表示保留实例）、`internal/commit`、`internal/config`（waterfall，解析并校验）、`internal/get`、`internal/set`、`internal/listener`（bail，可替换注册）、`internal/dispatch`（只对非 internal 事件触发）。

M1 的触发点与作用域（D-M1-28）：`internal/plugin`（发布与 teardown 两个视图）、`internal/status`、`internal/update`、`internal/commit`、`internal/config`、`internal/dispatch` 已接；`internal/service` 由卡 3 的服务表在 provide / notify 时触发；`internal/get` / `internal/set` / `internal/listener` 仍**只留派发点**（M2 的 loader 才接）。作用域口径：`internal/update` 用 `Filtered { ctx: fiber }`（per-fiber hook 链）；`internal/config` 与 `internal/commit` 用 `Unfiltered`（跨 fiber 生效是期望行为）；`internal/service` 走内部 `DispatchScope::OwnedBy`（按隔离标签在 notify 时算好的归属 fiber 集合）。`internal/service` 的 payload 只有 `name`（上游 JS 还带 `value`；M1 的观察面只用名字）。

- `ctx.on('internal/update')` 的 hook 进所属 fiber 的 hook 链（§6.4 的 hooks），派发时由内置监听把链组织成 chain，已移除的 hook 以 `next()` 让过（K9 的 events-removal 用例）。
- `internal/status` 的新状态由调用点显式传「刚到达的状态」（**不取派生式 `state()`**），只在真实转移点报；终态（`Disposed`）之后不再上报新状态（瞬态照置，保住清理期间 `state()` 读 `Unloading`）；`notify_status` 的 `debug_assert_eq!(state(), new_state)` 只在 debug 生效（D-M1-29）。
- M1 不提供「运行时拼出来的事件名」；M2/M3 的事件名都是常量，不受影响。
- 面向外壳的投影事件（EVT-*）不在 M1（§1.2）。

### 7.3 错误模型与错误码（API-17）

`CordisError { code, message, details[] }`，`code` 稳定可机读。M1 只有内核侧分类（`lifecycle.*` / `plugin.*` / `config.*` / `internal`）；`port.*` 与 `protocol.*` 随 embedding 层后移。

| code | 触发 | 实现生产点（M1 卡 1–4） |
| --- | --- | --- |
| `lifecycle.inactive_effect` | 卸载期或已 dispose 后注册 effect / provide / on | `fiber.rs` 注册门（`error::inactive_effect` 构造，`error.rs:138`） |
| `lifecycle.inactive_context` | 在已 dispose 的 fiber 上 plugin / update / restart | `fiber.rs:301` / `:1235` / `:1268` |
| `lifecycle.service_conflict` | 同 label 重复 provide | `service.rs:320` |
| `lifecycle.event_signature_conflict` | 同名字不同参数类型注册（永久记账） | `event.rs:482` |
| `lifecycle.event_signature_mismatch` | 派发时 hook 签名不匹配（跳过 + 告警） | `event.rs:578` |
| `lifecycle.wrong_thread` | API-10 的入口在错线程调用 | `runtime.rs:544`，由 `RuntimeHandle` 三个入口经 `Core::core()`（`runtime.rs:311`）产出 |
| `plugin.invalid` | 插件形态非法 | `fiber.rs:1505` |
| `plugin.panicked` | apply / 清理 / 监听 / 谓词 panic | `effect.rs:383` / `:672` / `:709`、`event.rs:611`、`fiber.rs:1006`、`kernel.rs:397`、`service.rs:171` |
| `config.invalid` | Config 校验失败 | `error.rs:133`（`From<ConfigError>`） |
| `internal` | 未分类内部错误 | `EmitError` 聚合（`event.rs:380`）、`Next` 二次调用（`second_call()`，`event.rs:810`）、根 fiber 的 `update()`（`fiber.rs:1274`）、执行器拒绝：`spawn_on` 记错误码（`kernel.rs:122`–`:136`；错误码由执行器实现给）与 `spawn` 的 `SpawnOutcome::Rejected`（`kernel.rs:159`）——`kernel.rs:151` 是「注入的执行器被丢 → 退回等待点」的 `warn` 日志，不是拒绝点；Runtime 侧：执行器已关闭（`runtime.rs:114`）、tokio 运行时建不起来（`:253`）、`Runtime` 已丢弃（`:317`）、嵌套 `block_on`（`:564`） |

实现里的两处错误码选择（根 fiber 的 `update()` 用 `internal`；执行器拒绝接收任务时上抛执行器给的错误）见 §7.4 的 D-M1-14 / D-M1-15。`lifecycle.wrong_thread` 只在 `cordis-runtime` 生产：`shutdown` 的签名是 `-> impl Future<Output = ()>`、没有错误通道，错线程的 `shutdown` 是静默 no-op（D-M1-44），不产生这个码。

### 7.4 实现层决定（本方案已定，评审可否决）

下面 D-M1-01–D-M1-08 是方案期「契约示意签名与本方案形态不一致」的地方（已同步到 `docs/embedding-contract.md` v1.1）；D-M1-09–D-M1-20 是 M1 卡 1（`task/m1_dev_core`）落地时按实际实现续编的实现层决定；**D-M1-21–D-M1-31 是卡 2（`task/m1_dev_events`，PR #11）、D-M1-32–D-M1-40 是卡 3（`task/m1_dev_service`，PR #12）、D-M1-41–D-M1-49 是卡 4（`task/m1_dev_runtime`，PR #13）、D-M1-50 是卡 5（`task/m1_dev_hello`，PR #14）** 落地时按实际实现续编。按「只涉及实现层选择 → 直接进设计、不为走流程补 ADR」的规则，**本方案直接定下**；评审如不同意，改这里和契约的对应行即可，不影响其他章节。

| 编号 | 决定 | 为什么这么定 | 落点 |
| --- | --- | --- | --- |
| D-M1-01 | `ctx.get` 返回 `Rc<T>`，不返回 `&T` | 服务表在 `RefCell` 里，回调重入时借用跨不过去；返回句柄也避免「持有借用再注册服务」的自锁 | API-2 |
| D-M1-02 | Runtime 暴露 `root_context()` | 宿主只有拿到 Context 才能用 API-1；不给这个入口，库 API 用不起来 | API-9 |
| D-M1-03 | `RuntimeConfig` 在 M1 只有 `log_level` | 其余字段（data_dir / workspace_dir / plugin_dirs）的消费者在 port 与 loader，M1 没有 | API-11 |
| D-M1-04 | Context 元数据（`base_url` 等）留到 M2 | entry 级 isolate / intercept 是 M2 的事，M1 没有消费者 | API-1 |
| D-M1-05 | 嵌套 effect 用显式 `EffectScope`，不做动态栈 | Rust 没有动态作用域；跨 await 的隐式栈在单线程下也会被任务交错打破 | API-4 |
| D-M1-06 | 事件用类型化描述符（`Event<T>`），注册分 plain / query / waterfall 三形态 | 免掉派发期 downcast；同一 hook 列表仍服务五种派发（K8） | API-5 |
| D-M1-07 | 过滤用显式 `EventScope`，没有 `thisArg` | `thisArg` 在 Rust 只剩「过滤 + 归属」两件事，显式传比隐式约定清楚 | API-5 |
| D-M1-08 | Logger 门面在 M1 只有一个 sink，无 exporter 多路注册与级别过滤 | 那是 K13 的 M3 部分；M1 只要「失败能观察」 | API-8 |
| D-M1-09 | `Fiber::error()` 返回 `Option<CordisError>`（克隆值），不是 §7.1 示意的 `Option<&CordisError>` | 状态在 `RefCell` 里，借用跨不过回调重入（同 D-M1-01） | API-6 |
| D-M1-10 | `Context::effect_async` / `EffectScope::effect_async` 返回 `Result<Disposer, CordisError>`（§7.1 示意是 `-> Disposer`） | 注册门被拒（`lifecycle.inactive_effect`）必须是调用方能观察到的错误；返回与成功同形的 `Disposer` 等于门没有 | API-4 |
| D-M1-11 | 同一个 effect 内的清理次序：先按逆注册序清子 effect，最后跑 own disposer（「子逆序 → own」） | 设计未定义；与 dsh「父 wrapper 先入表、整体逆序清」等价 | §6.5 / API-4 |
| D-M1-12 | `epoch` 与 `config_revision` 分开：`epoch = Active{revision, 依赖 impl uid}`，`config_revision` 独立并配 `applied_config_revision`；`update()` 清 error 后显式排一轮；被取代判定看 `(epoch, config_revision)` 两者 | 配置更新不是依赖变化；混在一条里，Failed 上 epoch 不变就不会重挂 | §6.4 / API-6 |
| D-M1-13 | `Config: Sized + Clone + 'static`，并加 `fn to_raw(&self) -> Value`（默认 `Value::Null`） | `Clone` 让重挂时把配置重新交给 `apply`；`to_raw` 是 `Fiber::config_effective` 的写入点 | API-7 |
| D-M1-14 | 根 fiber 的 `update()` 用 `ErrorCode::Internal` | 根 fiber 没有插件体也没有可校验配置；`plugin.invalid` 是「插件形态非法」，语义不对 | §7.3 |
| D-M1-15 | 执行器接缝：core 只声明 `LocalSpawner` + 注入点 `Context::root_with_spawner`；内核只持 `Weak<dyn LocalSpawner>`；没装执行器时转移由等待点驱动（「谁驱动谁持有」）。执行器拒绝（`spawn_local` 回 `Err`）时把这一轮当场收敛成 `Failed` 并上抛执行器给的错误（等待方 `await_settled` 拿到同一条）；错误码由执行器实现给，测试用的拒绝型实现返回 `internal` | 断掉 `ctx → ContextNode → kernel → spawner → 队列 → 任务 → ctx` 强环；没有执行器时等待点就是唯一驱动者 | API-1 / API-9 / §7.1 / §7.3 |
| D-M1-16 | panic 收口三处：apply / 异步 effect setup 用 `guard_result` → `Err(plugin.panicked)`；同步 / 异步清理与 effect 清理 future 用 `catch_unwind` + panic hook（记 `plugin.panicked` 后照常收尾）；转移任务用 `guard_unit`（记日志 + 记 Failed + 清 inertia 与转移中态）。apply 失败 / panic 先卸载本轮注册的 effect 再置 `Failed` | unwind 不穿到内核线程或等待方，也不能把状态留在半成品 | §5.1 / §8.4 |
| D-M1-17 | 取消语义与三条驱动不变量：一轮有且只有一个驱动者；交接必带 wake（`Signal` 注册 waker）；等待方与执行器队列两支的 Drop 收口对称。无执行器丢等待方 = 中止在飞一轮 + 重排，`apply` 可能重跑一次（半注册 effect 先清）；有执行器时不重跑 | 单线程下「谁在驱动这一轮」必须唯一，否则等待方永久 Pending 或 apply 重跑 | §8.4 / API-6 |
| D-M1-18 | `Loading` 的起点：`schedule()` 的 `note_loading` 在 `uid` 非空、`error` 为 None 且这一轮 `needs_load`（epoch 或配置轮次变了）时置，不再等 `run_load`；`dispose()` 先清 `uid` 不置，解挂轮次会先置 `Loading` 再由 `run_unload` 改成 `Unloading` | 否则排队期间 `state()` 会由 epoch 推导成 `Active`（还没 apply 过） | §6.4 |
| D-M1-19 | 额外公开 API 超出契约最小集（诊断 / 测试 / 作者面需要）；完整清单以 rustdoc 为准 | 不改变契约里的最小签名；宿主与插件作者需要诊断（`config_effective` / `effects` / `scope_label` / `intercept_layers` 等） | API-1–API-8 / API-17 |
| D-M1-20 | 仓库级约定：`#[non_exhaustive]` 只加在 `ErrorCode` / `CordisError`；`#![forbid(unsafe_code)]`、`#![deny(missing_docs)]`、`#![deny(missing_debug_implementations)]`；`rust-toolchain.toml` 1.100.1（clippy + rustfmt）、workspace `rust-version = 1.100`；CI 与 Makefile 门禁（fmt / clippy / doc / build / test / lint-wiki） | 错误码表会扩、外部不该穷尽匹配；工具链与门禁所有卡共用 | §9.1 / 仓库根 |
| D-M1-21 | EventBus 的 hook 只记归属 fiber 的 `owner_uid: Option<u64>`，不持 `Context` | 过滤只用到「归属哪个 fiber」；存强 `Context` 会把 `fiber → hooks → ctx → fiber` 成环，也让「按监听处 ctx 过滤」变成一个 M1 做不了的口径（同一 fiber 上挂在隔离 ctx 与根 ctx 的监听分不开） | §6.6 / §7.2 / API-5 |
| D-M1-22 | 公开 `EventScope` 只两形态（`Unfiltered` / `Filtered { ctx }`，**无谓词**）；内核另设 `pub(crate)` 的 `DispatchScope`（`Unfiltered` / `Filtered { ctx }` / `OwnedBy { fiber_uids }`），`internal/service` 用 `OwnedBy` | `internal/service` 要按隔离标签挑监听者，而 hook 只记 uid；把 `OwnedBy` 暴露到公开面等于把内核的 fiber uid 泄给宿主。原设计的 `Filtered{ctx, 谓词}` 未实现，Leader 决定记偏离、不补（谓词 = 归属 fiber 相同） | §7.2 / API-5 |
| D-M1-23 | 事件层在 M1 的 hook 全同步（plain / query / waterfall 回调都是同步 `Fn`）；`parallel` / `serial` / `waterfall_async` 保留异步入口，await 的是一段立即就绪的工作 | 同步 hook 足以覆盖 K8/K9 的全部用例；保留异步入口让将来支持异步 hook 时签名不变。§7.2「监听返回未来被拒绝时走它自己的 logger」这一格在 M1 没有落点 | §7.2 / API-5 |
| D-M1-24 | bail 判据 = `Option::Some`；`serial` / `bail` 返回 `Option<R>`；`Next<R>` 不得逃出本次派发；`next` 二次调用回 `internal` 且**不重跑下游** | dsh 的 `isBailed()` 由 hook 自己给，`Some` 是最直接的对应；`Next` 是 `Rc` 链，跨派发重跑下游没有语义保证（文档写明） | §7.2 / API-5 |
| D-M1-25 | waterfall 注册序在**前**的是**外层**；两个入口都带调用方给的 `terminal: impl FnOnce() -> R`；链上任一错误即中止这条链（不聚合） | 与 dsh 的链顺序一致（在前的 hook 拿到 `next` 并包住后面全部）；终端由调用方给，内核不预设默认值 | §7.2 / API-5 |
| D-M1-26 | `EmitError` → `CordisError` 用 `internal` 码，`details` 每条 `<code>: <message>`（机读码在最前，自身补充细节跟在其后的括号里）；单个监听失败不阻断其它监听 | 聚合错误没有更细的稳定码；把每条错误码放最前，调用方按前缀就能判别 | §7.2 / §7.3 / API-5 |
| D-M1-27 | 事件签名冲突**永久记账**（事件名 → 参数类型只增不删、无上限无淘汰）；派发时签名不匹配的 hook 跳过并记 `lifecycle.event_signature_mismatch` 告警，不阻断本次派发 | 事件名是插件 ABI 的一部分（K9）：hook 全摘掉之后同名换参数类型仍算冲突；表长最多等于内核里出现过的不同事件名数 | §6.6 / §7.2 / §7.3 |
| D-M1-28 | internal 事件的作用域与触发口径：`internal/update` 用 `Filtered { ctx: fiber }`；`internal/config` 与 `internal/commit` 用 `Unfiltered`；`internal/service` 走内部 `DispatchScope::OwnedBy`；**`internal/config` 只进 `Fiber::update`、不进激活路径**；`internal/get` / `internal/set` / `internal/listener` 只留派发点（M2 的 loader 才接）；`internal/service` payload 只有 `name` | M1 没有 loader、`Config::to_raw` 默认 `Value::Null`，激活路径再校验会把合法配置打回 `config.invalid`（Leader 已接受，§8.1 第 4 步注记）；`internal/get` / `set` / `listener` 的触发点在 loader；payload 要 `value` 得改卡 2 的事件 payload 契约，本卡没动 | §7.2 / §8.1 |
| D-M1-29 | `internal/status` 的新状态由调用点显式传「刚到达的状态」（**不取派生式 `state()`**），只在真实转移点报；终态之后不再上报（瞬态照置）；`notify_status` 的 `debug_assert_eq!(state(), new_state)` 只在 debug 生效 | 派生式 `state()` 会在「已排好转移、还没驱动」的窗口报出错的 `Active`（幻影状态）；瞬态照置是为了保住清理期间 `state()` 读 `Unloading`（S-STATE-01 步骤④）。debug / release 的语义差异（debug 下不变量被破坏会收口成 `plugin.panicked`，release 下静默发出错状态）当前没有路径可达 | §6.4 / §7.2 / §8.4 |
| D-M1-30 | `Fiber::update` 的失败口径与 `UpdateDecision::Retain`：`internal/config` / `internal/commit` / `internal/update` 三条链任一观察者报错 → 整个更新失败、一个字段都不写；`Retain` = 不重挂、不清 error、不推进 `config_revision`、不写 `config_effective`（`config` / `config_raw` 已按 commit 落过） | 配置更新要么整份生效要么整份不生效，不能留「config 新值、config_effective 旧值」的半截状态；保留实例是 K9 的 veto 语义 | §6.4 / §8.2 / API-6 |
| D-M1-31 | 监听闭包 / effect 清理闭包强持自己的 `Context` / `Fiber` 会成强环（内核 → 总线 / effect → 闭包 → 内核）；**无环检测**，只在 `Context::on` 与 `Context::effect` 的 rustdoc 写明「存 `Weak` 或短命句柄」 | 与卡 1 的 X6 同一口径；Rust 没有弱回调约定，检测环的代价高于收益 | §6.5 / §6.6 / API-5 |
| D-M1-32 | `Impl.ctx` 实现为 `provider: Weak<FiberCell>` + `isolate: Label`（不存强 `Context`） | 用到的只有「提供方 fiber 的状态 / 身份 / 作用域标签」；存强 `Context` 会凑成 `fiber.provisions → Impl → ctx → fiber` 的强环（同卡 1 X6） | §6.3 / API-2 |
| D-M1-33 | `Impl.release`（退役唤醒信号）不建：等待方直接 join 依赖方的 `settled()` | 依赖方收敛就把它唤醒；**无执行器时这里就是依赖方卸载的驱动点**，省掉一套独立信号与唤醒契约 | §6.3 / API-2 |
| D-M1-34 | 额外 API `Context::provide_with_check(key, value, check)`（K3 的 `impl.check`）；谓词 panic 收口成「不可用」并记一条 `plugin.panicked` 日志 | 不落它，§6.3 的 `check` 字段就是死字段；谓词是外部代码，panic 不能穿到内核线程 | API-2 / §6.3 |
| D-M1-35 | `get` / `service` **不看**可用性谓词（只看提供方 fiber 是否 `Active`）；谓词只在依赖就绪判断（`compute_epoch`）里被问 | 对齐 dsh：`_getImpl` 只看提供方状态、`_checkImpl` 才问谓词；提供方自己读自己的服务不该被谓词挡住 | API-2 / §6.3 |
| D-M1-36 | `props`（名字 → 属性种类）不建 | M1 只有 service、没有 accessor，建了也没人读；随 accessor 一起留给后续卡（`service.rs` 模块注释） | §6.1 / §6.3 |
| D-M1-37 | `notify` 是**同步级联**（`notify_status → notify_service → refresh → schedule → note_loading → set_transient → notify_status`），调用栈随「原本 Active 的提供方链」线性增长；不改工作队列 | 级联语义要的是同步收敛；现测 5 级依赖链（补了用例）。层数极深的插件树有栈深与时序放大风险，记账不做事 | §6.3 / §8.2 |
| D-M1-38 | 动态交叉依赖成环（A↔B）**无环检测**，退役会互等 dependents（与 dsh 同口径，设计未定义）；`settle_dependents` 只打断「一轮走完快照没变」的无进展忙等（记一条 warn 放行），「清理永不 settle」的等待不设默认超时 | 环检测要额外记账且 dsh 也没有；无进展守卫只处理「通知漏发」的 bug 路径，不把内核线程挂死在 await 上；超时语义归宿主的 `shutdown_timeout`（§8.4） | §6.3 / §8.4 |
| D-M1-39 | 销毁后的服务表状态：provide 的 disposer 摘掉 `by_label` 里那份实现并等 dependents 归零；`root_labels`（名字 → 默认标签）、`runtimes` 运行记录与 `next_impl_uid` 都不回收（只增）；同名下一次 provide 复用同一个默认标签 | 标签是名字的身份而不是某次 provide 的产物；回收反而要处理「同名重新分配导致旧 ctx 标签失效」 | §6.3 / §8.3 |
| D-M1-40 | provide 的默认标签分配放在 effect setup 里（注册门先拒 → 不往 `root_labels` 写一枚指向空实现的标签）；已 dispose 的 fiber 上 provide 被注册门拒绝（`lifecycle.inactive_effect`） | 失败路径不留半截状态（评审 3）；`root_labels` 不在公开 API 上，用 crate 内单测钉住 | §6.3 / §8.2 |
| D-M1-41 | 执行器落在 `crates/cordis-runtime`：tokio `current_thread` + `LocalSet`，tokio features 只有 `rt` / `sync` / `time`（不装 io 驱动、无多线程）；`cordis-core` 仍不依赖 tokio | `cargo tree -p cordis-core -e normal` 里没有 tokio；tokio 只拉 `pin-project-lite`（本来就在 lock 里） | §5.2 / §9.1 |
| D-M1-42 | `RuntimeHandle` 是 `Send + Sync + Clone + Copy` 的纯数据句柄（编号 + 内核线程 id）；真实状态在线程本地登记表（`Weak<Core>`）里按编号找，条目由 `Core::drop` 自摘；`Runtime` 丢掉后句柄回 `internal` | `!Send` 的句柄搬不到别的线程，「错线程回 `lifecycle.wrong_thread`」这条 AC 就验不了；用 `Weak` 保证句柄不延长 Runtime 的寿命、也不复活半死的执行器 | §5.3 / API-9 / API-10 |
| D-M1-43 | 嵌套 `block_on` 的守卫用 tokio 自己的上下文判定 `Handle::try_current()`（不是本 Runtime 的计数器）：同一 Runtime 里再调一次、A 的 `block_on` 里调 B 的、宿主在自己的 tokio 运行时里调，一律回 `internal` 不 panic；`spawn_local` / `run_on_reactor` 是「投出去 ≠ 立刻跑」（`yield_now()` 是最小的一轮） | tokio 的 `block_on` 在异步上下文里会 panic，守卫要挡的是「已有任何 tokio 上下文」；`LocalSet::run_until` 在被包的未来立刻 Ready 时不 tick 本地队列 | §5.3 / API-10 |
| D-M1-44 | `shutdown` 是手写的 `Future`（不是 async 块），按驱动者分三条路：① `handle.block_on(handle.shutdown())`（推荐）；② 内核线程上别处 poll → `LocalSet::block_on` 自己把环推到清理完成，总超时也在那一轮里生效；③ 别的线程创建 / poll → **静默 no-op**（第一次 poll 就完成、一条 effect 都不清、内核不动、不报错）。与这个 Runtime 无关的 tokio 上下文里 poll **没有兜底**（既不能就地 `block_on`，也没人驱动 `LocalSet`，清理不推进） | 契约 §7.1 的签名 `-> impl Future<Output = ()>` 没有错误通道，错线程只能靠 rustdoc 写清可观察后果（Leader 裁决签名不改，并用用例钉住）；第 ② 条是评审 blocked 项——不然这条路永远 Pending、超时被静默丢掉；第 ③ 条与「无关 tokio 上下文」只写进文档 | §5.3 / §8.4 / API-9 |
| D-M1-45 | `shutdown` 语义 = 根 fiber 的 `dispose()`（K4：根 fiber 的 `dispose()` 等于 `restart()`）→ 逆序卸载 effect → 等全部清理完成 → 置「已关闭」；**只有清理真的跑完才置关闭位**；`shutdown_timeout` 到点返回但**不关执行器**（根 fiber 停在 `Unloading`，`spawn_local` 仍可用，可用同一句柄再调 `shutdown` / `shutdown_timeout` 接着等）；关闭之后 `spawn_local` / `run_on_reactor` 与内核提交都回 `internal`、任务被丢掉 | 「超时即终止」会把「宿主还能接着等」的路堵死；关闭位提前置位与 §8.4「清理不返回 → 停在 `Unloading`」矛盾 | §8.4 / §9.3 / API-9 |
| D-M1-46 | 额外公开 API（D-M1-19 口径）：`RuntimeHandle::shutdown_timeout` / `Runtime::shutdown_timeout`、`cordis_runtime::yield_now`、`cordis_runtime::threshold_sink`、`RuntimeConfig::new` / `with_log_level` / `Default`、`Runtime::config` | §9.3 的「宿主可给总超时」要有入口；crate 文档示例与宿主都不必自己依赖 tokio（`yield_now`）；绕过 Runtime 直接装 sink 时也要能套阈值（`threshold_sink`） | API-9 / API-10 / API-11 |
| D-M1-47 | 日志阈值只在 `Runtime::install_log_sink` 那一层生效：门面 → `threshold_sink(log_level, sink)` → 宿主 sink；宿主直接 `Context::install_log_sink` 装的 sink 没有阈值；级别序 `error < warn < info < debug`，阈值表示「这条及更重要的都收」（默认 `info` 吞 `debug`） | core 的 `Logger` 门面不按级别过滤（D-M1-08），阈值是宿主配置，接在 Runtime 装 sink 的那一层最自然，也不必改 core | §9.2 / §10.2 / API-8 / API-11 |
| D-M1-48 | 启动顺序合成一步：root context 由 `RuntimeBuilder::build` 建（带执行器注入点 `Context::root_with_spawner`），宿主用 `runtime.root_context()` 拿；内核只持 `Weak<dyn LocalSpawner>`，强引用在 `Core` 上活到 Runtime 结束 | 注入点要求建上下文时就拿到执行器，「先建 root 再建 Runtime」在本 crate 里做不到；§9.3 的 1)、2) 步因此是同一动作 | §9.3 / §5.1 / API-9 |
| D-M1-49 | 执行器关闭或拒绝提交时 `spawn_local` 回 `internal`；内核侧把这一轮当场收敛成 `Failed` 并向等待方上抛同一条错误 | 关闭之后不该再有一段半跑的激活；错误码由执行器实现给，Runtime 给 `internal`（沿用 D-M1-15） | §8.4 / §7.3 |
| D-M1-50 | hello plugin 示例（卡 5，PR #14 已合入）落在 `crates/cordis-runtime/examples/hello.rs`；`crates/cordis-runtime/tests/hello.rs` 用 `#[path]` 收示例进来（示例与测试共用同一份插件定义），四件事各有独立断言（3 条用例：声明依赖 / 提供服务 + 监听事件合在一条但断言分开 / 卸载清理） | 示例本身就是 M1 退出条件的判据；`#[path]` 复用让「示例走不通」与「断言挂红」不会分叉（示例文件名或位置一改，测试的路径要同步改，编译期报错不静默） | §10.1 / 附录 A |

D-M1-19 的完整清单以 rustdoc 为准，不逐一列在表里；卡 1 落地时的快照（PR #9 §4 第 11 条）包括 `Context::id / parent / fiber / scope_label / intercept_layers / install_log_sink / root_with_spawner`、`Fiber::uid / name / revision / config_revision / config_raw / config_effective / effects / ctx`、`Disposer::from_fn / from_future / noop / is_disposed`、`DisposerFuture`、`Label::id`、`Inject::none / of / push / with / names / contains / is_empty`、`EffectId::generation / seq`、`EffectSnapshot::id / parent / label / children`、`LogLevel::as_str`、`LogRecord` 的 6 个 pub 字段、`CordisError` 的 3 个 pub 字段、`ConfigError::new / message`、`EffectScope` / `LogSink` / `LocalSpawner` 类型本身。卡 2–4 的增量额外公开面：`on_with` / `waterfall_async` / `HookOptions` / `HookForm` / `EmitError`（`event` / `errors` 访问器）/ `Context::event_hook_count` / `event_hook_count_of`（卡 2）；`provide_with_check`（卡 3）；`shutdown_timeout` / `yield_now` / `threshold_sink` / `Runtime::config` / `RuntimeConfig::new` / `with_log_level`（卡 4，D-M1-46）；`cordis_core::internal` 的十个事件描述符与 payload。

## 8 关键流程

> 范围注记（v1.3）：§8 描述的事件发射点、服务表与依赖收敛、执行器都已按 M1 卡 1–4 落地并在本版改准（实现层决定见 §7.4）；卡 5 的 hello 示例把「装载 → 补依赖 → 触发事件 → 卸载 → 关 Runtime」端到端走了一遍（卡 5，PR #14 已合并；§10.1 / 附录 A）。

### 8.1 装载与激活（K3、K4、K7）

1. `ctx.plugin(plugin, config)`：先校验调用方 fiber 的 `uid` 非空（否则 `lifecycle.inactive_context`；Loading 期间装子插件是常态，T-LIFE-06 的落点，不要求 Active）；解析插件身份与运行记录（同插件复用 Config 与名字）；分配 fiber uid；建子上下文；把 disposer 挂到父 fiber 的 effect（父子所有权）。
2. 发布 `internal/plugin`（此时子 fiber 仍是 Pending 视图）；发布同步失败 → 立即 dispose 子 fiber 并把错误抛出（T-LIFE-08）。
3. 解析 inject（含 `internal/plugin` 期间追加的依赖，T-LIFE-07）；逐个校验依赖；重算 epoch。
4. epoch 就绪 → `Loading`：记 committed 与 dependents → 校验配置 → 调 `apply`。

   > 注记（卡 2，Leader 已接受，D-M1-28）：`internal/config` 在 M1 **只接进 `Fiber::update`**（配置解析入口），**不进激活路径**——激活用的是已经校验过的配置；本步括号里原写的「`internal/config` waterfall」在 M1 不成立。

5. 成功且 epoch 仍是本轮 → `Active`；失败/panic 且 epoch 仍是本轮 → `Failed` + 记 error。
6. epoch 在 apply 期间变了 → `Unloading`：清理被取代的激活，但**不覆盖**新目标（K4 边界）。

### 8.2 依赖变化与收敛（K2、K3）

1. `provide` 是一次 effect：检查冲突 → 分配/取默认 label → 写 store → 若提供方 Active 就 notify。
2. `notify`：遍历运行记录与 fiber；对「inject 含该名字且作用域匹配」的 fiber 校验依赖 + 重算 epoch；然后按作用域发 `internal/service`。
3. 依赖被撤：依赖方 epoch 变成 Inactive → `Unloading`；提供方的 disposer 要等 dependents 归零才真正摘掉 impl（依赖方清理期间还能读服务）。
4. 服务替换（impl uid 变）→ epoch 变 → 整棵依赖方重挂（K3 边界）。
5. 失败过的 fiber 不会因为依赖恢复而自动重试，要 `update()`（K3 边界）。
6. `notify` 是同步级联（D-M1-37）；退役 / 卸载等依赖方收敛用 `settle_dependents`（只打断无进展忙等，D-M1-38）；`get` / `service` 不按可用性谓词过滤（D-M1-35）；销毁后的表状态见 D-M1-39。

### 8.3 卸载与 effect 清理（K5、K6）

1. `dispose()`：uid = None → 发 `internal/plugin`（disposed 视图，单个观察者失败不影响所有者清理，T-LIFE-09）→ 从运行记录移除 fiber（最后一条则删运行记录）→ epoch 变 Inactive → 若 Pending 且已有预激活 effect，直接进 `Unloading`。
2. `Unloading`：先等 `provisions` 的 dependents 归零 → 逆序取出顶层 effect 并发清理 → 每个 effect 内逆序串行。
3. 重入（T-LIFE-01、T-LIFE-10）：effect 已先入表，所以重入的卸载能 join 正在跑的 setup 与已收集清理。
4. 失败隔离：单个 disposer 失败只记 logger，不阻断其它清理（K6）。
5. 清理完 → 按当前 epoch 重算（就绪就 `Loading`，否则 `Pending`）。

### 8.4 事件派发（K8）

1. 取快照 → 按 EventScope 过滤（global 绕过）→ 按签名筛 hook。
2. 逐个调用；`removed` 的跳过（waterfall 里改调 next）；`once` 先摘自己再跑。
3. 按 §7.2 的表处理返回与错误。

**异常路径表**

| 场景 | 检测方式 | 处理 | 最终状态 |
| --- | --- | --- | --- |
| apply 失败或 panic | 返回 Err / 边界捕获 | 先卸载本轮注册的 effect（失败回滚），再记 error + logger + `internal/status`；不自动重试 | `Failed`，要 `update()` 才恢复 |
| 依赖被撤 | notify | 依赖方卸载；提供方等 dependents 归零再摘 impl | 依赖方 `Pending` |
| 卸载期注册 effect | 注册门 | 返回 `lifecycle.inactive_effect` | 拒绝，不改状态 |
| disposer 二次调用 | Disposer 状态 | 返回第一次的 join 任务 | 幂等 |
| effect setup 立即失败 | 同步返回错误 | 逆序回滚已收集清理 + 上抛 | 由调用方决定：`?` 变 `Failed`，否则记录 |
| 清理不返回（永不 settle） | 卸载等待 | 内核不设默认超时（与 dsh 一致）；`shutdown()` 由宿主给总超时 | 停在 `Unloading`（宿主可继续调 dispose 等待） |
| 服务重复 provide | store 检查 | 立即返回错误 | 不变 |
| 监听注册期签名冲突 | 注册检查 | 立即返回错误 | 不变 |
| 执行器拒绝接收任务（`spawn_local` 回 `Err`） | 提交时的 `Rejected` | 当场把这一轮收敛成 `Failed`（写 error、清转移中态）+ 记日志；等待方拿到同一条错误 | `Failed`（`internal` / 执行器给的码）；这一轮没有 `apply` 过 |
| 丢弃等待方（future 被 drop） | `InertiaDriver` 的 Drop 收口 | 中止在飞一轮 + 立刻重排一轮；下一个等待点先 `run_unload` 清半注册 effect 再重来 | 无执行器时 `apply` 可能重跑一次（半注册 effect 先清）；有执行器时不重跑、不影响队列里的这一轮 |
| 执行器被丢（宿主丢了 `Rc<dyn LocalSpawner>`） | `Weak::upgrade` 失败 | 在飞一轮由 `InertiaDriver` 的 Drop 收口；之后的轮次退回等待点驱动，并记一条 `warn`（只有注入过才记） | 等待方继续驱动、照常收敛 |
| 事件监听返回错误（`emit` / `parallel`） | 逐个调用并收集 | 聚成 `EmitError` → `CordisError(internal)`，`details` 每条 `<code>: <message>`；单个监听失败不阻断其它监听 | 本次派发报错，内核状态不变 |
| `waterfall` 的 `next` 二次调用 | `Next` 的一次性守卫 | 回 `internal`，不重跑下游；这条链中止 | 本次派发报错 |
| 派发期 hook 签名不匹配 | 签名筛选 | 跳过该 hook，记一条 `lifecycle.event_signature_mismatch` 告警 | 本次派发继续 |
| `shutdown_timeout` 到点未清完 | 时间轮 | 正常返回、**不置关闭位**；根 fiber 停在 `Unloading`，`spawn_local` 仍可用，可再调 `shutdown` / `shutdown_timeout` 接着等（D-M1-45） | 停在 `Unloading`（宿主可继续等） |
| 错线程 poll `shutdown()` | `Shutdown::poll` 的线程判定 | 静默 no-op：第一次 poll 就完成、一条 effect 都不清、不报错；要关闭只能在建 Runtime 的线程上驱动（D-M1-44） | 内核不动 |
| 在无关的 tokio 上下文里 poll `shutdown()` | 无检测（只写进文档） | **没有兜底**：既不能就地 `block_on`（tokio 会 panic），也没人驱动这个 `LocalSet`，清理不推进 | 停在 `Unloading` |
| `Runtime` 已被丢弃后用手柄 | 登记表 `Weak::upgrade` 失败 | `spawn_local` / `run_on_reactor` / `block_on` 回 `internal`；`shutdown` / `shutdown_timeout` 的未来立即完成（没有东西要关） | 无副作用 |
| 执行器关闭后再提交 | `closed` 位 | `spawn_local` / `run_on_reactor` 回 `internal`、任务被丢掉；内核侧按 D-M1-49 收敛成 `Failed` | 拒绝 |
| 嵌套 `block_on` | `Handle::try_current()` | 回 `internal`，不 panic（同 Runtime / 另一 Runtime / 宿主自己的 tokio 运行时，D-M1-43） | 拒绝 |

## 9 部署与配置

### 9.1 构建与依赖

| 依赖 | 用在 | 说明 |
| --- | --- | --- |
| tokio（`rt`、`sync`、`time`） | runtime | 只在那里；core 不依赖（`cargo tree -p cordis-core -e normal` 里没有 tokio，D-M1-41）。不装 io 驱动、无多线程；不启用 `macros` |
| futures-util（`alloc`，无默认特性） | core | 只要 trait 与 `LocalBoxFuture` / `join_all`；runtime 不直接依赖它 |
| serde_json | core（dev：runtime） | 配置原文（Value）；runtime 只在测试里用 |

没有 http 客户端、没有数据库、没有 tracing（日志由宿主装 sink；内核只管门面）。

### 9.2 配置项

| 配置 | 默认 | 必填 | 作用 |
| --- | --- | --- | --- |
| `RuntimeConfig.log_level` | `info` | 否 | Logger 门面的阈值（`error < warn < info < debug`，收「阈值及更重要的」；落在 `Runtime::install_log_sink` 那一层的 `threshold_sink`，D-M1-47） |

M1 只有这一个字段；`data_dir` / `workspace_dir` / `plugin_dirs` 随 ports 与 loader 后移（§7.4 D-M1-03）。内核不读环境变量。`RuntimeConfig::new` / `with_log_level` / `Default`（默认 `info`）是额外公开面（D-M1-46）；宿主绕过 Runtime 直接 `Context::install_log_sink` 装的 sink 没有阈值过滤（D-M1-47）。

### 9.3 启动与关闭顺序（前置条件，不是排期）

启动：1) 建 Runtime（`RuntimeBuilder::build` 内部同时建带执行器注入点的 root context，1)、2) 两步合成一步，D-M1-48）→ 2) `Runtime::install_log_sink` 装 Logger sink（阈值包在 sink 外，D-M1-47）→ 3) 宿主用 `root_context()` 装自己的插件。

关闭：`handle.block_on(handle.shutdown())`（要在建 Runtime 的那个线程上驱动，D-M1-44）→ 根 fiber 的 `dispose()` 逆序卸载 effect → 等所有 effect 清理完成 → 置关闭位、执行器不再收任务。宿主可以给总超时（`shutdown_timeout`；到点返回但不关执行器，见 §8.4 / D-M1-45）。

### 9.4 回滚路径

| 档 | 触发 | 动作 | 数据 |
| --- | --- | --- | --- |
| 一档：执行器 | LocalSet 或 `RuntimeHandle` 行为有问题 | 宿主改用自己实现 `LocalSpawner` 的 `LocalPool` 驱动内核；core 不动 | 无（内核不落盘） |
| 二档：门面 | Logger 或事件观察有问题 | 不装 sink / 只用 `internal/*` 事件观察 | 无 |
| 三档：退回最小改动版 | 测试与示例拖住交付 | 只交 core + 执行器（§1.1 的第二行） | 无 |
| 语义分歧（core 自身） | T-LIFE-01–11 或 S-STATE 挂红 | 不靠 feature 摘，按 K4/K5 的判定顺序逐条修；不降验收标准 | 无 |

## 10 可观测性

### 10.1 行为基线测试（验收面）

- 移植（来源 `docs/test-baseline.md` §1）：T-LIFE-01–T-LIFE-11 全量；每条一个 Rust 测试，测试名保留行为描述。
- 新写（dsh 没有直接用例，或语义在 Rust 侧要自己定）：

| 组 | 覆盖 | 内容 |
| --- | --- | --- |
| S-STATE-01–06 | K4、K3 | 六态转移矩阵；被取代的激活；Failed 只能 update 恢复；restart/dispose 语义；根 fiber 的 dispose==restart；await 重抛 |
| S-SVC-01–06 | K2 | 重复 provide 报错；strict 的非 Active 不返回；退役等 dependents；服务替换触发重挂；动态字符串查询 + 类型化查询并存；隔离不回退 |
| S-SCOPE-01–05 | K1、K2、K12 | extend 不改父；isolate 只改一个名字；同 label 合并作用域；intercept 合并顺序（注入处最低）；祖先链隔离边界 |
| S-EVT-01–08 | K8、K9 | 五种派发；错误聚合；派发中途移除的跳过；once 只跑一次；waterfall next 二次调用报错；internal/update 链让过已移除 hook；签名不匹配跳过；filter 与 global |
| S-FAIL-01–04 | K7、K13 | 单插件失败不影响其它 fiber；失败可观察（logger + internal/status）；清理失败被隔离（T-LIFE-09）；panic 转 Failed |
| S-EXEC-01–03 | API-9、API-10 | 关闭的逆序清理；`spawn_local` / `run_on_reactor` / `block_on` 的线程约束；两个 Runtime 互不干扰 |
| S-REENTRANT-01–02 | K6 | disposer 里注册 effect 被拒；重入卸载 join 正在跑的 setup |
| S-API-01 | 契约面 | 公开 API 面与契约 API-1–API-11、API-17 的签名一致性（编译期用例） |

**归属与测试落点（卡 1–5，已定；只改归属说明，不改断言目标）**

| 用例组 | 归属卡 | 测试落点 |
| --- | --- | --- |
| T-LIFE-01–06、10；S-STATE-01–06；S-SCOPE-01–05；S-REENTRANT-01–02；S-FAIL-01/04 | 卡 1 对象模型 | `crates/cordis-core/tests/` 的 `effect_lifecycle` / `fiber_state` / `scope` / `reentrant` / `failure_isolation`（另有 `liveness` / `ownership` / `waits` 的驱动不变量与句柄释放用例） |
| S-EVT-01–08；T-LIFE-07/08/09/11；internal 事件序列（status / config / commit / update / dispatch） | 卡 2 事件 | `crates/cordis-core/tests/` 的 `events` / `plugin_events` / `internal_events` |
| S-SVC-01–06 + DI 收敛端到端 | 卡 3 服务表 | `crates/cordis-core/tests/services.rs` |
| S-EXEC-01–03；S-FAIL-02 | 卡 4 执行器 | `crates/cordis-runtime/tests/` 的 `exec` / `logging` |
| API 签名用例（API-1–API-11、API-17 各自的项） | 每卡自测 | `crates/cordis-core/tests/api_signatures.rs`（5 条）+ `crates/cordis-runtime/tests/api_signatures.rs`（3 条） |
| hello plugin 示例（AC9，四件事各有独立断言，3 条用例） | 卡 5 | `crates/cordis-runtime/tests/hello.rs`（3 条；`#[path]` 复用 `crates/cordis-runtime/examples/hello.rs`） |

**M1 全量回归计数**：见文末附录 A（`#[test]` 与 doctest 的逐二进制计数）。

### 10.2 日志与观察面

日志字段：`ts, level, name, message, fiber_uid, event, error_code`。示例：`{"ts":"…","level":"error","name":"cordis.fiber","message":"plugin failed","fiber_uid":12,"event":"internal/status","error_code":"plugin.panicked"}`。

M1 的观察面只有三样（宿主可读，不引入端口或协议）：
- Logger 门面（API-8，单个 sink，四级）：core 的 `Logger` 只造记录交给已装 sink，**不按级别过滤**；阈值由 `cordis-runtime` 在装 sink 那一层接——`Runtime::install_log_sink` 装的是 `threshold_sink(RuntimeConfig.log_level, sink)`（默认 `info`；`error < warn < info < debug`，收「阈值及更重要的」）。宿主绕过 Runtime 直接 `Context::install_log_sink` 时没有阈值过滤；`threshold_sink` 也公开，可单独套（D-M1-47）。
- `internal/*` 事件（`internal/status` 带 fiber 与旧状态、只在真实转移点报；`internal/plugin`；`internal/service` 的 payload 只有 `name`）。
- `Fiber::state()` / `Fiber::error()` 的直接查询；`Context::event_hook_count()` / `event_hook_count_of(uid)` 是监听泄漏判据的直接 API 落点（卡 2）。

判据（内核是库，没有心跳告警；下面给测试断言与宿主可接的诊断）：
- M1 验收：除失败路径用例以外，不得出现 `Failed` fiber。
- 卸载收敛：`dispose()` 返回后，该 fiber 的 `state` 必须是 `Disposed`，且它的所有 effect 已完成清理（S-REENTRANT 与 T-LIFE 覆盖）。
- 监听泄漏：fiber dispose 后，`EventBus` 里属于它的 hook 数必须为 0（S-EVT 覆盖）。
- 指标导出（`cordis_*` 计数器等）不在 M1：那要宿主能力（Telemetry），属 embedding 层。

## 11 假设、风险与未决

> 口径：**风险 = 有不确定性的东西**（结论依赖的假设可能不成立，或外部会变）；**难点 = 没有不确定性、只是要写对**。上一版把 4 条难点写成了「风险」，这一版分开。

### 11.1 结论成立所依赖的假设（可能不成立，可证伪）

| 编号 | 假设 | 不成立时怎么发现 | 影响 | 现在能怎么验 |
| --- | --- | --- | --- | --- |
| A-1 | dsh 的行为基线（T-LIFE-01–11、K2–K9 的判定顺序）就是 Cordis V4 的语义 | 实现某条用例时，断言与 dsh 真实行为对不上 | M1 验收的对象本身偏了 | parity 只做了静态源码分析、没跑过 dsh 测试（parity §7 第 5 条）；M1 内抽 2–3 条 T-LIFE 在 dsh 上实跑比对（需要 node 环境）。**到 v1.3 仍是静态对齐，M1 内未实跑 dsh 比对** |
| A-2 | 单线程逻辑 + `Rc`/`RefCell` + 显式调度能等价表达 dsh 的生命周期时序（微任务顺序、disposer join 正在跑的清理、setup 屏障） | 某条语义在这个模型下表达不出来，或只能靠线程/锁复现顺序 | 内核模型要重做（D2） | 实现时逐条对 T-LIFE；kill criteria：2 条以上不能等价 → 停下重议。**M1 已按此模型落地**：T-LIFE-01–11 与 S-* 全绿（附录 A），没有出现不能等价的用例，kill criteria 未触发 |
| A-3 | 单线程执行器足以承载这类插件的负载（M1 没有真实 I/O 插件，timer / hmr 到 M3 才加压） | 出现并行阻塞 I/O，卡住内核线程 | 要引入 `spawn_blocking` | M1 验不到，M3 首见；退路已定（roadmap kill criteria） |

### 11.2 外部风险

| 风险 | 触发信号 | 影响 | 缓解 | 回滚 |
| --- | --- | --- | --- | --- |
| 上游基线漂移：`d87fa15` 之后 dsh 继续改生命周期 / loader 行为 | 升级 vendor 时 parity 出现差异 | 我们复刻的是旧行为（可能含旧 bug） | 基线 commit 写进 parity / test-baseline；升级时重跑差异 | 不升级即可；跟随策略是项目级未决项（`wiki/decisions.md` Open） |

### 11.3 已知难点与既定对策（不是风险）

| 编号 | 难点 | 为什么不叫风险 | 对策 | 写错了怎么退 |
| --- | --- | --- | --- | --- |
| D-1 | RefCell 重入借用 → 运行期 panic | 触发条件清楚、对策明确，缺的是纪律不是信息 | 对外回调（监听、disposer、apply 的 await 点）前先 drop 借用；review 清单 + S-REENTRANT 用例 | 把该处状态按字段拆 Cell / 局部小队列 |
| D-2 | 事件类型擦除，派发期按签名筛 hook | 设计已定（§7.2 / D-M1-06） | 注册期查冲突、派发期查签名并告警；S-EVT 覆盖 | 收紧为「一个事件一个签名」的注册期拒绝 |
| D-3 | 六态转移与 effect 注册门的实现细节多 | 判定顺序已从 K4 / K5 抄定，逐条可查 | 按 §6.4 转移表实现，不自行简化；T-LIFE + S-STATE 覆盖 | 修实现，不改验收 |


### 11.4 未决项

**无。** 需要外部拍板的那一条（撤出的 Host Ports 与协议 facade 的里程碑归属与文档同步）已随 D14 结案（2026-12-17）；其余 50 条是实现层选择，已在 §7.4 由本方案直接定下（D-M1-01 – D-M1-50；卡 2–5 的 D-M1-21–D-M1-50 见 v1.3），评审可否决，不是未决项。

另有一条**不是设计问题**、只是平台侧的遗留：平台项目上下文（`cordis-rs-2` 的 context_md）还写着旧的 11 项映射，本会话没有编辑入口，需要人工在平台上改。它不影响本方案的范围与验收。

**不属 M1、也不挡 M1 验收的项目级未决项**（记在 `wiki/decisions.md` 的 Open 区，别挂在 M1 名下）：上游基线跟随策略、Schemastery / cosmokit 的 schema 对照账本（M2 的地基）、撤出项的去向、内核的消费者（M3 之后）、可选 A / B 的触发条件。

### 11.5 退出条件（本方案的 kill criteria）

- 若单线程 LocalSet 无法承载关键异步场景 → 引入 `spawn_blocking`，不改多线程内核（roadmap 原 kill criteria）。
- 若 T-LIFE-01–11 在本方案的状态模型下有 2 条以上无法等价表达 → 停下回到 K4/K5 的语义本身，不靠「改验收」过去。
- 若新工作项里再次出现 Port / 协议 / session 这类 embedding 层概念 → 按 D14 / roadmap §8 判断，不往 M1 里塞。
- 本方案不含排期与人日；顺序与前置条件见 §9.3，任务拆分见后续 breakdown 卡（方案确认后才拆）。

## 附录 A M1 全量回归计数（合并后仓库实际）

计数口径：源码里的 `#[test]`（`grep -rn '#\[test\]' crates | wc -l` = 116）+ 两个 crate 的 doctest；与本仓库 `cargo test --workspace` 的 test result 逐项对得上（core 14 个测试目标 / runtime 5 个 / 2 个 doctest 目标）。当前仓库 = `feature/cordis-rs-2` 合入 M1 卡 1–5 之后（含 PR #14 的 hello 示例，`7456a01`）：

| 测试目标 | `#[test]` |
| --- | --- |
| core 单元（`crates/cordis-core/src/service.rs` 的 `mod tests`，2 条） | 2 |
| core `api_signatures` | 5 |
| core `effect_lifecycle` | 11 |
| core `events` | 11 |
| core `failure_isolation` | 5 |
| core `fiber_state` | 7 |
| core `internal_events` | 12 |
| core `liveness` | 6 |
| core `ownership` | 7 |
| core `plugin_events` | 4 |
| core `reentrant` | 2 |
| core `scope` | 5 |
| core `services` | 14 |
| core `waits` | 3 |
| **core 小计** | **94** |
| runtime 单元（`src/lib.rs`） | 0 |
| runtime `api_signatures` | 3 |
| runtime `exec` | 11 |
| runtime `logging` | 5 |
| runtime `hello`（卡 5，PR #14） | 3 |
| **runtime 小计** | **22** |
| **`#[test]` 合计** | **116** |
| doctest（`cordis_core` 4 / `cordis_runtime` 5） | 9 |
| **总数** | **125** |

卡 5（`task/m1_dev_hello` / PR #14，已合入）新增 `crates/cordis-runtime/tests/hello.rs` 的 3 条 `#[test]`（示例与测试共用同一份插件定义）：core 94 + runtime 22 = `#[test]` 116，加 doctest 9 共 125。平台 breakdown 卡的卡片说明（不在本仓库内）写「111 条」，与合入卡 5 之前的实测基线 113 差 2；以实测为准（未删任何既有用例）。
