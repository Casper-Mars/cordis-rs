# M1 内核技术方案：cordis-core + cordis-runtime + Host Ports + 协议 facade 最小版 v1.0

- 状态：待评审（本卡只出方案，不下场编码）
- 作者：CTO
- 日期：2026-12-17
- 输入：cordis-rs issue #2；`docs/roadmap.md` §3 @ `d1a5a3c`；`docs/embedding-contract.md` v1.0；`docs/parity.md` v1.0；`docs/test-baseline.md`；上游 deepseek-harness @ `d87fa15`
- 口径：`docs/` 是事实源；本方案不改契约条目，只把每条落到 crate、状态字段、接口与流程；与契约示意签名的差异集中列在 §11 W 清单（需评审确认，默认按本方案执行）

## 1 结论

**按 roadmap §3 全量做 M1**：5 个 crate（`cordis-core` / `cordis-runtime` / `cordis-ports` / `cordis-ports-local` / `cordis-protocol`），一次铺齐 11 项交付物：内核六件（Context、ServiceRegistry、EventBus、Fiber、Effect、Plugin + inject）、单线程执行器、8 个 Host Port（含默认本机实现）、8 条协议命令 + 11 条事件。

三条口径先定死：

1. **内核不依赖 tokio，也不依赖任何 Port 实现**。`cordis-core` 只有 `Rc`/`RefCell` 逻辑 + 一个单方法 `LocalSpawner` 抽象；tokio current_thread + LocalSet 落在 `cordis-runtime`（D2）。移除任一 Port 实现、移除协议 facade，内核照常编译（契约 §8 的硬验收）。
2. **状态语义照 dsh 的判定顺序，不照它的实现形态**。六态、epoch、committed、effect 注册门、五种派发逐条对齐 K2–K9、K12；Proxy、`this` 绑定、模块缓存不搬（K15 不要）。
3. **会话 / 审批 / 工具都不是内核概念**。它们由 `cordis-runtime` 内置的原生插件实现，内核只给 Context / Service / Event / Effect —— 这是对内核的第一次真实使用，也是 M1 退出条件「hello plugin」的放大版。

改动范围：新增 5 个 crate、1 份默认存储模型（4 张 SQLite 表）、17 条库 API、8 条命令、11 条事件、8 个 Port。最大风险：§11 R-1（RefCell 重入借用）与 R-2（LocalSet 承载不了并行阻塞）。

### 1.1 选项对照

| 选项 | 做什么 | 代价 | 结论 |
| --- | --- | --- | --- |
| 维持现状 | 不写内核，M2–M6 全部空转 | 无进展；M0 的账本与契约没有执行体，语义漂移发现不了 | 否 |
| 最小改动 | 只做 `cordis-core` + 执行器 + 内存 Port stub；不做 8 个默认实现、不做协议 facade、不做会话/审批 | 省掉约一半工作量；但契约 §8 的 M1 验收（`/v1/hello`、prompt 流式事件、一次审批往返）无落点；embedding-contract §5 的第 10、11 项没有交付物；接口形状要等到 M2/M6 才被真实用例检验，返工更贵 | 否，留作回退档（§9.4） |
| 推荐（本方案） | 全量 M1 | 多一个 HTTP/WS 依赖、一个 SQLite 依赖；要解决协议 facade 的跨线程边界（§5.3） | 是 |

一句话说不做会怎样：没有内核，M2 的 loader、M3 的插件、M4 的动态后端都没有可挂的语义基座，`parity.md` 里 K2–K9 的 11 条行为基线（T-LIFE-01–11）没有执行体。

### 1.2 三条不变式（写进 review 清单）

- 归属：effect 归 fiber；fiber 归父 fiber 的 effect；服务实现归提供方 fiber；监听归注册它的 fiber。
- 顺序：卸载先关注册门 → 逆序清理 → 等异步清理；同一次派发的监听按注册顺序跑（prepend 反过来）。
- 单线程：内核状态只在拥有它的那一个线程被可变访问；跨线程只传数据（§5.3）。

## 2 目标与非目标

目标（roadmap §3 的 11 项，逐项落点见 §2.1）：

1. `cordis-core` 骨架：Context、ServiceRegistry、EventBus、Fiber、Effect、ServiceKey、Plugin trait。
2. 单线程执行器：tokio current_thread + LocalSet；内部状态 `!Send`（`Rc` + `RefCell`）。
3. Context 树：isolate 与 intercept 语义。
4. 服务生命周期：provide / get / 类型化查询 / 动态字符串查询 / 退役收敛。
5. DI：inject 解析、缺依赖 Pending、就绪自动 apply、更新后重算。
6. Fiber 状态机：六态、restart / update / dispose。
7. Effect：generation 归属、LIFO、异步清理等待、卸载期拒绝注册、重入（对齐 dsh P2）。
8. 事件：五种派发 + context filter + 监听归属 fiber。
9. 失败隔离与可观察。
10. Host Ports：8 个 trait + M1 默认本机实现（契约 PORT-1–8）。
11. 引擎协议 facade 最小版：8 条命令 + 11 条事件。

非目标（明确不做 + 原因）：

- loader / entry 树 / patch / include / group / 热重读（L1–L7、L11–L13）：M2。Context 的 `base_url` 等 entry 元数据也留到 M2（§11 W-7）。
- 配置两段式与 volatile（K10、K11）：M2。M1 只有「激活时校验一次」的最小 Config（API-7）。
- 配置表达式（L9）：D9 不做，内核不认 `!!js`。
- timer / logger-console / hmr（T1、T2、H1–H3、O1）：M3。API-8 只做门面（无 exporter 多路注册与级别过滤）。
- wasm / cdylib 动态后端（D-10）：M4。内核只留 `PluginId` 恒等与 `PluginLoader` 的边界位置，不定义 trait。
- C ABI、dsh Web UI / dsh-go 兼容层（D-1、D-2、D-13）：后置。
- preset / profile（D10）：M6。内核不出现 preset 概念；PROTO-2 的 `preset` 只接受空值（D-4）。
- 认证 / 限流 / 审计 / 多租户（D-11）：部署层。协议只保留 Bearer token 这一层（§7.5）。
- `cordis-sdk`（derive 宏）：M1 不交付（roadmap M1 交付物只有 core / runtime / 测试套件）；插件作者手写 trait impl，sdk 留到 M2+。
- 交互式存储事务：M1 不做（§11 W-5）。

### 2.1 11 项对齐表（roadmap → 契约 → parity）

| roadmap M1 工项 | 承载 crate | 契约条目 | parity | 验证 |
| --- | --- | --- | --- | --- |
| 1 `cordis-core` 骨架 | core | API-1–API-6、API-17 | K1–K9、K12 | §3 AC1 |
| 2 单线程执行器 | runtime | API-9、API-10 | K4 | S-EXEC-01–03 |
| 3 Context 树 isolate / intercept | core | API-1 | K1、K2、K12 | S-SCOPE-01–05 |
| 4 服务生命周期与退役收敛 | core | API-2 | K2 | S-SVC-01–06 |
| 5 DI 解析与收敛 | core | API-3、API-6 | K3、K7 | T-LIFE-07/08、S-STATE-04/05 |
| 6 Fiber 状态机 | core | API-6 | K4 | S-STATE-01–06 |
| 7 Effect | core | API-4 | K5、K6 | T-LIFE-01–11 |
| 8 事件 | core | API-5 | K8、K9 | S-EVT-01–08 |
| 9 失败隔离与可观察 | core + runtime | API-8、API-17、EVT-10、EVT-11 | K7、K13 | S-FAIL-01–04 |
| 10 Host Ports（含默认实现） | ports + ports-local | PORT-1–8 | — | S-PORT-01–08 |
| 11 协议 facade 最小版 | runtime + protocol | PROTO-1–8、EVT-1–11 | K4、K8 | S-API-01–08 |
| 附带：公开 API 文档门禁 | 全部 crate | — | K16（M1） | 构建期 `missing_docs` 拒绝 |
| 附带：行为基线测试套件 | tests | — | K2–K9 | T-LIFE-01–11 全绿 |

结论：11 项全部有契约来源，没有「要交付却没接口来源」的项；反向检查，契约里标 M1 的库 API 也都能在上表找到出处（API-12 是事件流的宿主侧镜像，API-13/14 是协议 facade 的库侧镜像，API-17 是错误模型）。

## 3 AC 覆盖表

| AC | 来源 | 模块 | 接口 | 数据（状态） | 验证方式 |
| --- | --- | --- | --- | --- | --- |
| AC1 内核六件可用 | issue#2 / roadmap | core | API-1–API-6 | §6.2–§6.5 | `cargo test -p cordis-core` |
| AC2 六态与转移等价 | K4 / roadmap | core | API-6 | §6.4 状态转移表 | S-STATE-01–06 |
| AC3 effect 归属 / LIFO / 异步等待 / 注册门 / 重入 | K5、K6 / T-LIFE | core | API-4 | §6.5 | T-LIFE-01–11 |
| AC4 五种派发 + filter + 归属 | K8、K9 | core | API-5 | §6.6 | S-EVT-01–08 |
| AC5 DI 收敛 | K3 | core | API-3、API-6 | §6.4 inject/epoch | T-LIFE-07/08、S-STATE-04/05 |
| AC6 Ports 8 个 trait + 默认实现 | PORT-1–8 | ports + ports-local | PORT-1–8 | §6.7 | S-PORT-01–08 |
| AC7 握手与 capability | PROTO-1 | protocol | PROTO-1 | §6.8 | S-API-01 |
| AC8 prompt 流式事件 + 一次审批往返 | 契约 §8 | runtime + protocol | API-13、API-14、PROTO-3/6/7 | §6.8 | S-API-03、S-API-06、S-API-07 |
| AC9 cancel / 快照 / 关闭 | PROTO-4/5/8 | runtime + protocol | API-13、PROTO-4/5/8 | §6.8 | S-API-04、S-API-05、S-API-08 |
| AC10 移除任一 Port 实现内核仍编译 | 契约 §8 | core / runtime | — | — | 构建矩阵：逐个关 §9.1 的 feature |
| AC11 失败隔离与可观察 | K7、K13 | core + runtime | API-8、API-17、EVT-10、EVT-11 | §6.4 error、§6.8 | S-FAIL-01–04 |
| AC12 M1 行为基线全绿 | roadmap 退出条件 | tests | — | — | T-LIFE-01–11 |
| AC13 hello plugin 示例 | roadmap 退出条件 | example | API-1–API-6、API-8 | — | 示例测试（声明依赖、提供服务、监听事件、卸载清理） |
| AC14 方案不写排期、不写实现代码 | 本卡 | — | — | — | 本文档自查 |

验证方式里的 S-、T- 编号在 §10 定义；T- 编号与 `docs/test-baseline.md` 一致。

## 4 现状与改动点

现状：仓库只有 `docs/` 与 `wiki/`，没有代码、没有构建（AGENTS.md §3）。所以本章只到 crate 级，不写文件级改动（无代码时的规则）。

| 新增 crate | 内容 | 依赖 | 谁用 |
| --- | --- | --- | --- |
| `crates/cordis-core` | Context / ServiceRegistry / EventBus / Fiber / Effect / Plugin / ServiceKey / 错误 / 事件描述符 / `LocalSpawner` trait / Logger 门面 | std、futures-core（只有 trait）、serde（配置原文用 Value，可不进热路径） | 插件作者、runtime |
| `crates/cordis-runtime` | 执行器（tokio current_thread + LocalSet）、Runtime / RuntimeHandle、内置插件（logger / session / agent / approval / projection）、事件投影 | core、tokio、serde_json、ports | 宿主 |
| `crates/cordis-ports` | PORT-1–8 的 trait 与数据类型、`CancelToken` | futures-core、serde；**不依赖 core** | runtime、外壳、默认实现 |
| `crates/cordis-ports-local` | 8 个默认本机实现，按端口拆 feature | ports、tokio、tracing、rusqlite（bundled）、reqwest（rustls） | runtime 的默认装配 |
| `crates/cordis-protocol` | HTTP + WS facade、鉴权、错误信封、事件续传 | runtime、axum（或 hyper + tokio-tungstenite）、serde_json | 外壳（Web / 移动 / CLI 服务） |

依赖方向（单向，可构建期检查）：`protocol → runtime → {core, ports}`，`ports-local → ports`；core 不反向依赖任何 crate 的运行时实现。

本次不改：`docs/` 现有 7 份文档（含契约与账本，本方案不修订它们；要改按 §11 W 清单走契约变更）；wiki 只加导航指针。

## 5 总体设计

### 5.1 组件与依赖

```text
外壳（Web / 桌面 / CLI / IM）
  │ HTTP + WS（PROTO-1–8 / EVT-1–11）
cordis-protocol  ── 协议线程（Send 工作面：接收、鉴权、信封、WS 帧）
  │  Send 命令通道（请求 + oneshot 回包）      ▲ Send 事件通道（有界）
cordis-runtime
  ├─ SQLite / 内存（PORT-2 默认实现）── 独立 blocking 线程
  └─ 逻辑线程：tokio current_thread + LocalSet
       ├─ 内置插件：session / agent / approval / projection / logger
       └─ cordis-core（!Send：Rc + RefCell）
            Context · ServiceRegistry · EventBus · Fiber · Effect
```

| 组件 | 职责 | 同步 / 异步 | 失败后的行为 |
| --- | --- | --- | --- |
| core 状态机 | Context 树、服务表、事件总线、Fiber 转移、effect 栈 | 状态转移同步；apply 与清理异步等待 | 失败进 `Failed` + logger + EVT-11；不自动重试 |
| 执行器 | 驱动转移、`spawn_local`、`block_on` | 异步 | 任务内 panic 在 fiber 边界被捕获，转 `Failed` |
| session / agent / approval | 会话投影、回合、审批表 | 异步 | 回合失败 → EVT-5 + session.error；审批超时 → EVT-9 |
| projection | 内核事件 → 投影事件（EVT-1–11）、对外订阅 | 异步 | 订阅通道满 → 断开订阅，客户端用 `last_seq` 重连 |
| protocol 线程 | 接收命令、鉴权、信封、WS 帧 | 异步 | 400/404/409/503 映射；不碰内核状态 |
| ports-local | 8 个本机实现 | 异步（阻塞操作走 `spawn_blocking`） | 返回 `CordisError` 的 `port.*` 码，由上层决定是否中止回合 |

### 5.2 crate 边界（每条都能检查）

1. `cordis-core` 的 `Cargo.toml` 里没有 tokio、没有 ports、没有 axum（构建期可查）。
2. 内核状态 `!Send`：`Context`、`Fiber`、`RegistryState`、`EventBus` 都是 `Rc`/`RefCell`；能给别的线程的只有 §6.7 的持久化数据、§7.4 的投影事件、§7.5 的错误信封。
3. 端口只经内核自己的服务机制进入插件：宿主把 `Rc<dyn LlmProvider>` 这类值 `provide` 到 root，由内置插件 `inject` 取用（红线 6）。
4. 内核不认识 session / turn / approval：这些名字只出现在 `cordis-runtime` 的内置插件与投影里。
5. 内核不认识 `PluginLoader` 的具体形态：M1 只保留「插件身份 = `PluginId`」这一个概念（§7.1 API-3），trait 在 M4 定。

### 5.3 线程与跨线程边界（关键决策）

- **逻辑线程**（内核线程）：一个 tokio current_thread runtime，`block_on` 一个 LocalSet 任务。所有 `!Send` 状态在这里被可变访问。API-10 的 `spawn_local` / `run_on_reactor` / `block_on` 都要求在这个线程上调用（错线程返回明确错误，不 panic，见 §7.1 API-10 注）。
- **协议线程**（可选）：独立 OS 线程 + 自己的 tokio current_thread runtime，只跑 `Send` 的未来。与内核之间两条 `Send` 通道：命令（有界 1024，带 oneshot 回包）、事件（有界 256）。
- **宿主线程**（同进程嵌入）：直接用 `RuntimeHandle`，按 API-10 投递工作；跨线程时由外壳自己按上面的模式搭消息通道（M1 不提供「跨线程 handle」）。
- **为什么不让协议 handler 直接进 LocalSet**：axum 的 handler 未来要求 `Send`（hyper 服务可以 `spawn_local`，但框架约束把 `!Send` 内核引用挡回来了）。把协议面做成「Send 消息 + 环上 actor」后，内核保持 `!Send`、协议面保持 `Send`，两边都简单；代价是多一个线程和一次序列化（§11 W-8）。
- **事件出口背压**：每会话事件缓冲（§6.8，ring 1000）是权威来源；订阅通道只是下发管道。通道满就断开订阅，客户端用 `last_seq` 重连，不丢 seq、不拖慢内核。

## 6 数据模型

内核状态全在内存，不落盘；本章写清状态对象的字段、约束与生命周期，以及 M1 默认存储的 4 张表。字段写法：类型 / 可空 / 默认 / 含义 / 约束。

### 6.1 状态对象总览

```text
RegistryState（root 唯一，Rc<RefCell>）
  ├─ by_label: Label → Impl        （服务实现，按隔离标签存，K2）
  ├─ root_labels: 名字 → Label      （根作用域表，provide 时分配默认标签）
  ├─ props: 名字 → 属性种类         （M1 只有 service）
  ├─ runtimes: PluginRuntime[]     （插件运行记录，K7）
  └─ fibers（经 PluginRuntime.fibers 可见）
Context 节点（不可变，写时复制）
  ├─ parent / fiber / scope 覆盖链 / intercept 覆盖链 / filter
Fiber（Rc<RefCell>）
  ├─ state / error / inject / epoch / committed / provisions
  └─ effects（栈）→ Disposer（一次性清理句柄）
EventBus（Rc<RefCell>）
  └─ 事件名 → Hook[]（ctx、回调、归属 fiber、prepend/global/removed）
```

### 6.2 Context 与作用域（K1、K2、K12；API-1）

| 字段 | 类型 | 可空 | 默认 | 含义 / 约束 |
| --- | --- | --- | --- | --- |
| id | u64 | 否 | 递增 | 诊断用节点序号，不参与任何等价判断 |
| parent | `Option<Rc<ContextNode>>` | 是 | 根为无 | 父上下文；extend / isolate / intercept 只造子，绝不改父（K1 边界） |
| fiber | `Rc<FiberCell>` | 否 | 根 fiber | 事件与 effect 的归属就等价于归它 |
| scope | `Rc<ScopeOverlay>` | 否 | 空链 | 名字 → Label 的覆盖；查不到回落 `RegistryState.root_labels`（等价于 dsh 的根 isolate 表） |
| intercept | `Rc<InterceptOverlay>` | 否 | 空链 | 名字 → intercept 值（`Rc<dyn Any>`）；合并顺序见约束 |
| filter | `Option<Rc<dyn Fn(&Context) -> bool>>` | 是 | 无 | 只有「按作用域派发的内部事件」与订阅会设置（§7.3 的 EventScope） |

约束：
- 三个构造入口的语义：`extend()` = 同一 fiber、同一 scope/intercept 的新节点（M1 不带 meta）；`isolate(name, label)` = 只改一个名字的覆盖，`label` 不给就新分配；`intercept(name, cfg)` = 只加一个名字的覆盖。
- 隔离不回退（K2 的测试「does not inherit the injected view across an isolation boundary」）：新 label 没有 provider 时，读这个服务是「没有实现」，不回落到父作用域的已注入视图。
- intercept 合并优先级（K12）：注入处元数据最低，然后是祖先 intercept（离根近的在前），由服务自己的合并函数合并；合并顺序即优先级，不按名字覆盖。
- M1 的 `Context` 不含 `base_url` 等 entry 元数据（§11 W-7）。

### 6.3 服务注册表（K2、K3；API-2）

| 字段 | 类型 | 可空 | 默认 | 含义 / 约束 |
| --- | --- | --- | --- | --- |
| by_label | `HashMap<Label, Rc<Impl>>` | — | 空 | 键是隔离标签不是名字（同 label 即同作用域） |
| root_labels | `HashMap<ServiceName, Label>` | — | 空 | 根作用域表；provide 时缺失就分配默认 label |
| props | `HashMap<ServiceName, PropertyKind>` | — | 空 | 声明过的属性；M1 只有 service（accessor 不做，没有代理需求） |
| next_impl_uid / next_label / next_fiber_uid | u64 | 否 | 0 | 恒等分配 |
| runtimes | `Vec<Rc<PluginRuntime>>` | — | 空 | 插件运行记录（K7） |

Impl（一次 provide 的产物）：

| 字段 | 类型 | 可空 | 默认 | 含义 / 约束 |
| --- | --- | --- | --- | --- |
| uid | u64 | 否 | 递增 | 进依赖 epoch 计算（K3） |
| name | ServiceName | 否 | — | 服务名 |
| ctx | Context | 否 | — | 提供方上下文（含它的 isolate 标签） |
| value | `Rc<dyn Any>` | 否 | — | 服务本体（类型化查询由 ServiceKey downcast） |
| check | `Option<Rc<dyn Fn(&dyn Any) -> bool>>` | 是 | 无 | 可用性谓词；`_checkImpl` 逐个校验（K3） |
| isolate | Label | 否 | — | 提供时钉住的标签；blocked move 后可能与 ctx 当前标签不同（K2 边界） |
| dependents | `Vec<Weak<FiberCell>>` | — | 空 | 退役要等它们清完（K2/K3） |
| generation | u64 | 否 | 0 | 退役代际：退役后不再接新依赖方 |
| release | `Option<Signal>` | 是 | 无 | 最后一个 dependent 走时唤醒退役等待 |

约束：
- 同 label 重复 provide → `lifecycle.service_conflict`，不改表（K2 边界）。
- 严格查询只在提供方 fiber `Active` 时返回（K2 的 strict get）。
- provide 的 disposer 是异步清理：先从 store 摘掉并 notify → 等 dependents 归零（依赖方 teardown 期间仍能读服务）→ 再从 `provisions` 移除（K2、K3）。
- 服务退役要触发依赖方收敛：notify 按注入声明与作用域过滤，逐个 `_checkImpl` + 重算 epoch，同一批还要发 `internal/service`（按作用域过滤）。

### 6.4 Fiber（K3、K4、K7；API-3、API-6）

| 字段 | 类型 | 可空 | 默认 | 含义 / 约束 |
| --- | --- | --- | --- | --- |
| uid | `Option<u64>` | 是 | Some | 身份；dispose 后为 None（§6.4 状态判定的第一条） |
| parent | Context | 否 | — | 父上下文 |
| ctx | Context | 否 | — | `parent.extend + 绑定 fiber` 的子上下文 |
| state | FiberState | 否 | Pending | 六态缓存；Loading / Unloading 是转移中态 |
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
| name | `Rc<str>` | 否 | "root" | 取自最近的有名祖先（K4 的 name 推导） |

**状态判定（顺序不能换，K4）**：1) uid 为 None → `Disposed`；2) error 有值 → `Failed`；3) epoch 非 Inactive → `Active`；4) 否则 → `Pending`。转移中态（`Loading` / `Unloading`）由转移代码显式设置，不由上式推导；且只有「Active ↔ 非 Active」的翻转才会 notify 自己提供的服务（K4）。

**转移表**：

| 从 | 到 | 触发 | 约束 |
| --- | --- | --- | --- |
| Pending | Loading | 依赖全就绪（epoch 从 Inactive 变 Active）且没有在跑的转移 | 先记 committed 与 dependents |
| Loading | Active | apply 成功且 epoch 仍是本轮 | 回写 state 前校验 generation |
| Loading | Failed | apply 返回 Err 或 panic 且 epoch 仍是本轮 | 记 error；不自动重试 |
| Loading | Unloading | apply 期间 epoch 变了（依赖被换 / 被撤） | 被取代的激活也要清理，但不覆盖新目标（K4 边界） |
| Active | Unloading | epoch 变回 Inactive 或变成新 epoch | 先 notify 依赖方，再等它们清完 |
| Unloading | Pending 或 Loading | 清理结束，按当前 epoch 重算 | 就没绪就 Pending，就绪就 Loading |
| Failed | Loading | 只有 `update()` 清 error 后重算 | `restart()` 不清 error（K3 边界） |
| 任意 | Disposed | `dispose()`：uid = None | 之后 restart / update / effect 全部拒绝 |

约束：
- `inertia` 串行化：同一时刻只有一条转移在跑；新 epoch 先记下，等当前转移结束再决定下一步（K4）。
- `await()` 等当前 inertia 链结束并把 error 重抛；`restart()` = revision+1 → 重算 epoch → await；根 fiber 的 `dispose()` 等于 `restart()`（K4）。
- apply 里的 panic 在 fiber 边界被捕获，转 `Failed` + `plugin.panicked`，不能把 panic 传到内核线程（M4 的同类要求提前到 M1）。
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
- 清理顺序：同一个 effect 内逆序串行；fiber 卸载时各顶层 effect 并发（K5 边界）。
- 失败回滚：setup 立即失败 → 逆序回滚已收集的清理并把错误上抛（调用方可以 `?` 变成 fiber Failed，T-LIFE-02）；setup 是未来且失败 → 回滚 + logger.error，不改 fiber 状态（对齐 dsh 的两条分支，T-LIFE-03）。
- disposer 里再注册 effect 必然失败（因为 state 已是 Unloading）——这是「重入语义」的落点，不另加判断（K6 边界）。

### 6.6 EventBus 与 Hook（K8、K9；API-5）

| 字段 | 类型 | 可空 | 默认 | 含义 / 约束 |
| --- | --- | --- | --- | --- |
| event | EventName + 参数类型签名 + 返回类型签名 | 否 | — | 注册时记签名，派发时按签名筛选（§7.3） |
| ctx | Context | 否 | — | 归属上下文（所有者 fiber 由它给） |
| callback | 类型擦除回调（plain / query / waterfall 三种形态） | 否 | — | 见 §7.3 |
| prepend | bool | 否 | false | 插到同类最前 |
| global | bool | 否 | false | 绕过作用域过滤 |
| removed | bool | 否 | false | 派发快照里跳过；waterfall 里改调 next（K8/U4） |

约束：
- 注册即 effect（监听归 fiber，卸载自动摘；T-LIFE 系列的基础）。
- 派发先算快照再逐个调用；删除过的跳过（K8/U4）；`once` 在并发派发里也只跑一次（K8 边界）。
- `waterfall` 的 `next` 只能调一次，二次调用报错（K8）。
- `internal/*` 事件不触发 `internal/dispatch`；`internal/update` 的 fiber 级 hook 链由内置监听组织（K9）。

### 6.7 默认 Storage 的表（PORT-2）

默认实现用本地 SQLite（`data_dir/cordis.db`）；测试用内存实现。DDL（M1 建表，无版本化，M2 才做 schema 版本化）：

```sql
create table if not exists session (
  id          text primary key,
  title       text    not null default '',
  status      text    not null default 'idle'
              check (status in ('idle','running','cancelled','failed')),
  created_at  integer not null,
  updated_at  integer not null,
  meta        text    not null default '{}');

create table if not exists turn (
  id          text primary key,
  session_id  text    not null references session(id) on delete cascade,
  status      text    not null
              check (status in ('running','completed','failed','cancelled')),
  started_at  integer not null,
  finished_at integer null,
  reason      text    null);
create index if not exists turn_session_idx on turn (session_id, started_at desc);

create table if not exists message (
  id          text primary key,
  session_id  text    not null references session(id) on delete cascade,
  turn_id     text    null,
  role        text    not null check (role in ('user','assistant','tool')),
  content     text    not null,
  created_at  integer not null);
create index if not exists message_session_idx on message (session_id, created_at);

create table if not exists event (
  session_id  text    not null,
  seq         integer not null,
  type        text    not null,
  turn_id     text    null,
  ts          integer not null,
  payload     text    not null,
  primary key (session_id, seq));
```

- 谁写：session / turn / message 由会话插件写；`event` 表在 M1 **只建表并实现契约要求的方法，不写入**（断线续传的持久化是 D-7 → M2，§11 W-9）。
- 索引对应查询：`turn_session_idx` 支撑「取会话最近回合」；`message_session_idx` 支撑「按时间列会话消息」。
- 迁移与回滚：M1 无迁移框架；建表幂等（`if not exists`）。回滚 = 删除 `cordis.db`（M1 无生产数据，会话丢失可接受）。
- 写入串行：一个 `spawn_blocking` 工作线程 + 单个连接；事务收敛为批量提交（§11 W-5）。

### 6.8 会话 / 回合 / 审批 / 事件（M1 内存 + 投影；API-12、API-13、API-14）

| 对象 | 字段 | 约束 |
| --- | --- | --- |
| Session | id（ULID 字符串）、title、status（idle/running/cancelled/failed）、turn_seq、session_seq（事件 seq）、usage、error、created_at、updated_at | 同一会话同一时刻最多一个在跑回合（M1 不做插话，D-5） |
| Turn | id、session_id、state（running/completed/failed/cancelled）、agent（echo/probe）、started_at、finished_at、reason | 状态只由回合执行推进；cancel 只能作用于 running |
| EventRecord | seq、type、session_id、turn_id、ts、payload | 每会话 ring 1000 条（可配）；seq 每会话单调；会话外事件走 runtime 级 seq（§11 W-10） |
| Approval | approval_id、session_id、turn_id、tool、summary、state（pending/resolved）、decision、reason、deadline | 只能决一次；同决定重复到达按幂等处理 |

事件信封与 11 条事件：见 §7.4。

## 7 接口契约

### 7.1 库 API（API-1–API-17）

落点与形态差异（签名是示意，不是实现）：

| 编号 | 接口要点 | crate | parity | 形态差异 |
| --- | --- | --- | --- | --- |
| API-1 | `Context::root / extend / isolate / intercept` | core | K1、K2、K12 | `extend()` 不带任意 meta（W-7） |
| API-2 | `ServiceKey<T>`、`provide`、`get`、`service(name)` | core | K2 | `get` 返回 `Rc<T>` 不是 `&T`（W-1） |
| API-3 | `Plugin` trait、`ctx.plugin`、`ctx.inject` | core | K3、K7 | 关联 Config 的插件 trait + 注册时擦除为运行记录；不提供类插件形态 |
| API-4 | `ctx.effect`、`Disposer` | core | K5、K6 | 增加 `effect_async` 与显式 `EffectScope`（W-6） |
| API-5 | `on / once / emit / parallel / serial / bail / waterfall` | core | K8、K9 | 事件用类型化描述符、注册成三种形态之一（W-2）；过滤用显式 EventScope（W-3） |
| API-6 | `Fiber` 的 `state / await / restart / update / dispose` | core | K3、K4 | `await()` 改名 `await_settled()` 以免与关键字冲突 |
| API-7 | `Config` trait（校验 + 默认值） | core | K10 | M1 只有校验；无 schema / volatile（M2） |
| API-8 | `ctx.logger(name) -> Logger` | core | K13 | 门面 + 单个 sink；多 exporter 与级别过滤 = M3 |
| API-9 | `Runtime::builder / handle / shutdown` | runtime | K4、K5 | 无 |
| API-10 | `spawn_local / run_on_reactor / block_on` | runtime | K4 | 三个入口都要求在内核线程调用，错线程返回 `lifecycle.wrong_thread` |
| API-11 | `RuntimeConfig { data_dir, workspace_dir, log_level, plugin_dirs }` | runtime | — | `plugin_dirs` 在 M1 只校验、不消费（W-11） |
| API-12 | `handle.subscribe(EventFilter) -> EventSubscription` | runtime | K8 | 交付的是 `Send` 的投影事件流（订阅通道 + ring 缓冲） |
| API-13 | `session_create / session_prompt / session_cancel / session_snapshot` | runtime | — | 由内置 `session` 插件实现，handle 只是薄封装 |
| API-14 | `approval_decide / register_tool` | runtime | — | 由内置 `approval` 插件实现 |
| API-15 / 16 | Loader entry 面的宿主入口、配置热重读 | — | L1、L2、L3 | **M1 不做**（M2） |
| API-17 | `CordisError`、`ErrorCode` | core | K4 | 码表见 §7.6 |

关键签名（示意）：

```rust
// API-1 Context 树
impl Context {
    fn root() -> Context;
    fn extend(&self) -> Context;
    fn isolate(&self, name: ServiceName, label: Option<Label>) -> Context;
    fn intercept(&self, name: ServiceName, cfg: InterceptValue) -> Context;
}

// API-2 服务（ServiceKey<T> 带名字与类型；T: ?Sized 用于 `dyn Port`）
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

// API-4 Effect（同步入口可 `?`；异步入口注册先于 setup）
impl Context {
    fn effect(&self, label: &str, init: impl FnOnce(&EffectScope) -> Result<Disposer, CordisError>)
        -> Result<Disposer, CordisError>;
    fn effect_async(&self, label: &str, init: impl Future<Output = Result<Disposer, CordisError>> + 'static)
        -> Disposer;
}

// API-6 Fiber
impl Fiber {
    fn state(&self) -> FiberState;
    fn error(&self) -> Option<&CordisError>;
    fn await_settled(&self) -> impl Future<Output = Result<(), CordisError>>;
    fn restart(&self) -> impl Future<Output = Result<(), CordisError>>;
    fn update(&self, config: Value) -> impl Future<Output = Result<(), CordisError>>;
    fn dispose(&self) -> impl Future<Output = ()>;
}
```

补充约定：
- 插件身份（`PluginId`）：注册时按「回调身份」复用运行记录，同一插件多个 fiber 共用名字与 Config（K7）。M1 用类型身份（`TypeId` + 名字）做恒等，不等同于指针地址（避免同插件两次注册被拆成两份运行时记录）。
- `ctx.plugin` 在已 dispose 的 fiber 上调用 → `lifecycle.inactive_context`（K7 边界）。
- `Fiber` 是 `Clone` 的句柄（内部 `Rc`），不是值对象。

### 7.2 Host Ports（PORT-1–PORT-8）

统一约定（W-4）：trait 方法返回 `Send` 的 `BoxFuture` / stream（端口在环外跑，内核在环上 await）；取消用 `CancelToken`（`Clone + Send + Sync`，带 `cancelled()` 未来）；错误统一 `CordisError` 的 `port.*` 码。

| 编号 | trait | 最小方法 | M1 默认实现（本机） | 测试替身 |
| --- | --- | --- | --- | --- |
| PORT-1 | `LlmProvider` | `stream(ChatRequest, CancelToken) -> ModelEvent 流`、`models()` | OpenAI 兼容 HTTP 适配器（base_url 配置，key 走 PORT-6） | 脚本流（固定分片 + 可注入错误/延迟） |
| PORT-2 | `Storage` | session / message / event 的 `put / get / delete`、`list_sessions`、`transaction(WriteBatch)` | 本地 SQLite（§6.7） | 内存实现 |
| PORT-3 | `Workspace` | `read / write / stat / list / resolve`；越界拒绝 | 本地目录（根目录约束） | 临时目录 + 越界用例 |
| PORT-4 | `ToolExecutor` | `execute(ToolCall, CancelToken) -> ToolResult` | 本机子进程（可配置禁用） | 假执行器（可挂起、可取消） |
| PORT-5 | `ApprovalPolicy` | `request(ApprovalRequest) -> Decision`（可异步、带超时） | 可配置 always-allow / always-deny；「等外部审批」由默认实现挂到会话待审批表 | 立即决策 / 挂起等待 / 超时 |
| PORT-6 | `Secrets` | `get(name) -> Option<Secret>` | 环境变量 | 静态 map |
| PORT-7 | `Telemetry` | `log(LogRecord)`、`span(name)`、`metric(name, value)` | tracing 输出 | 采集器（断言日志/指标） |
| PORT-8 | `Clock` | `now() -> SystemTime` | 系统时钟 | 可控时钟（§11 W-12 见测试说明） |

补充约定：
- 端口不假设线程：「移除任一 Port 实现内核仍能编译」通过 `cordis-ports-local` 的 feature 逐个关闭来验证（§9.1）。
- 内核与内核插件不得直接调 `std::fs` / `std::process` / HTTP（契约 §4 规则）；只有默认实现模块可以。
- `ApprovalPolicy` 的「等审批」不进 trait：默认实现持有会话待审批表的句柄，把请求挂上后 await 决策，`protocol` / API-14 决定后唤醒（PROTO-7）。trait 的返回类型仍是 `Decision`，契约不变。
- `Storage::transaction` 在 M1 收敛为「批量写入原子提交」（W-5）。

### 7.3 事件与派发（API-5；K8、K9）

形态约定（W-2、W-3）：
- 事件用类型化描述符寻址：`Event<T>`（名字是 `&'static str`）。同一名字注册成不同参数类型 → 注册期报 `lifecycle.event_signature_conflict`。
- 同一个 hook 列表服务全部派发方式；hook 注册时分三种形态：`plain`（无返回，给 emit/parallel）、`query`（有返回值，给 serial/bail）、`waterfall`（收 `next`）。派发时按「名字 + 参数类型 + 返回类型」筛出匹配的 hook；不匹配的跳过并记一次 `lifecycle.event_signature_mismatch` 告警（不阻断本次派发）。
- 没有 JS 的 `thisArg`：派发带一个显式 `EventScope`（`Unfiltered` 或 `Filtered{ctx, 谓词}`），只用于过滤与归属，不作为监听者参数（监听者要调用方信息就自己捕获 ctx）。
- `waterfall` 有两个入口：同步 `waterfall`（`next` 返回同类型的值）与 `waterfall_async`（`next` 返回未来）；语义相同（不调 `next` 即否决，`next` 只能调一次）。

派发语义（K8）：

| 方式 | 行为 | 错误处理 |
| --- | --- | --- |
| emit | 同步跑完所有监听 | 把所有同步错误聚成一个 `EmitError` 后抛出；监听返回的未来被拒绝时走它自己的 logger |
| parallel | 并发 await 全部 | 同上聚合 |
| serial | 顺序 await，直到某个返回值满足 `is_bailed` | 首个 bail 值返回 |
| bail | serial 的同步版 | 同上 |
| waterfall | 监听包住 `next` 串成链 | `next` 二次调用报错 |

内置事件（K9，全部 M1 提供派发点）：`internal/plugin`、`internal/status`、`internal/service`、`internal/update`（waterfall，跳过 next 表示保留实例）、`internal/commit`、`internal/config`（waterfall，解析并校验）、`internal/get`、`internal/set`、`internal/listener`（bail，可替换注册）、`internal/dispatch`（只对非 internal 事件触发）。

- `ctx.on('internal/update')` 的 hook 进所属 fiber 的 hook 链（§6.4 的 hooks），派发时由内置监听把链组织成 chain，已移除的 hook 以 `next()` 让过（K9 的 events-removal 用例）。
- M1 不提供「运行时拼出来的事件名」（没有动态名字路径）；M2/M3 的事件名都是常量，不受影响。

### 7.4 协议命令（PROTO-1–PROTO-8）

统一：传输 HTTP/1.1 或 HTTP/2；控制面 `POST /v1/...`；事件流 `GET /v1/events`（WebSocket）。版本头 `X-Cordis-Protocol: 1.0`；主版本不符 → 400 `protocol.unsupported_version`。鉴权 `Authorization: Bearer <token>`，loopback 默认不校验，非 loopback 绑定必须配置 token 否则启动失败。限流：内核不做（部署层，D-11）。错误信封 `{ code, message, details }`（HTTP 状态与 code 分离）。

| 编号 | 方法与路径 | 请求要点 | 响应 | 幂等 | 错误码 |
| --- | --- | --- | --- | --- | --- |
| PROTO-1 | `GET /v1/hello` | — | `{ kernel_version, protocol_version, event_schema, runtime_id, capabilities[] }` | 是 | — |
| PROTO-2 | `POST /v1/sessions` | `{ cwd?, title?, preset? }`；`preset` 只接受空值（D-4） | `{ session_id }` | 不幂等（每次新会话） | 400 `protocol.invalid_request`（含非空 preset） |
| PROTO-3 | `POST /v1/sessions/{id}/prompt` | `{ text, attachments?, client_turn_id? }` | 202 `{ turn_id }`（流式结果走事件） | `client_turn_id` 去重：同 id 重复提交返回第一次的 `turn_id` | 404 `protocol.session_not_found`；409 `protocol.conflict`（会话已有在跑回合） |
| PROTO-4 | `POST /v1/sessions/{id}/cancel` | `{ turn_id }` | 202 | 是：取消已结束的回合返回 202 且不发事件 | 404；409 `protocol.conflict`（turn 与 session 不匹配） |
| PROTO-5 | `GET /v1/sessions/{id}` | — | 会话投影快照（标题、状态、usage、错误、最近回合状态） | 是 | 404 |
| PROTO-6 | `GET /v1/events?session_id=&last_seq=`（WS） | — | 结构化事件流（§7.4 的事件表） | 是（同 last_seq 得到同续传点） | 不报错：`last_seq` 越界时按最旧可用位置续传，并在首帧注明 |
| PROTO-7 | `POST /v1/approvals/{approval_id}` | `{ decision: allow \| deny \| allow_for_session, reason? }` | 200 | 同 id 同决定重复 → 200；不同决定 → 409 `protocol.conflict` | 404 `protocol.approval_not_found` |
| PROTO-8 | `POST /v1/shutdown` | `{}` | 202 | 是 | 503 `protocol.shutting_down`（已开始关闭时重试） |

另（M1 不承诺，仅说明边界）：PROTO-9（会话列表）、PROTO-10/11（配置）在 M2；`session.control` 的插话/继续（D-5）、外部工具回填（D-6）在 M6。

事件（EVT-1–EVT-11，M1 全部发射；EVT-12 `entry.status` 属 M2）：

信封 `{ type, seq, session_id, turn_id, ts, payload }`；`seq` 每会话单调（会话外事件 `session_id` 为 null、走 runtime 级 seq，§11 W-10）；`last_seq` 续传只在同一 runtime 生命周期内有效（D-7，内存缓冲）。

| 编号 | type | 发射条件 | payload 要点 | 谁发射 |
| --- | --- | --- | --- | --- |
| EVT-1 | `session.updated` | 标题/状态/usage/错误变化 | 变化字段（增量） | session 插件 |
| EVT-2 | `turn.started` | 回合接受后 | `agent` | session/agent |
| EVT-3 | `turn.delta` | 文本或推理增量 | `channel: text \| reasoning`、`text` | agent |
| EVT-4 | `turn.completed` | 回合正常结束 | `reason` | agent |
| EVT-5 | `turn.failed` | 回合失败/取消 | `code`、`message` | agent |
| EVT-6 | `tool.call` | 发起工具调用 | `tool_call_id`、`tool`、`args_summary` | agent |
| EVT-7 | `tool.result` | 工具执行结束 | `tool_call_id`、`ok`、`summary` | agent |
| EVT-8 | `approval.requested` | 需要审批 | `approval_id`、`tool`、`risk` | approval |
| EVT-9 | `approval.resolved` | 决策或超时 | `approval_id`、`decision`、`reason`（超时写 `timeout`） | approval |
| EVT-10 | `runtime.error` | 非致命内部/协议错误 | `code`、`message`、`source` | projection |
| EVT-11 | `fiber.status` | fiber 状态变化 | `fiber_id`（不暴露内部类型名）、`state`、`error?` | projection |
| EVT-12 | `entry.status` | — | — | M2 |

规则：事件里不出现内核类型名（Context / Fiber / Effect）——需要暴露状态时用 `fiber.status` 这类投影（契约 §3.4）。

### 7.5 错误模型与错误码（API-17）

`CordisError { code, message, details[] }`，`code` 稳定可机读；协议层把`code` 与 HTTP 状态分开映射（契约 §1 第 4 条）。

| code | 触发 | 对外（协议）映射 |
| --- | --- | --- |
| `lifecycle.inactive_effect` | 卸载期或已 dispose 后注册 effect | 不出协议；进 EVT-11 |
| `lifecycle.inactive_context` | 在已 dispose 的 fiber 上 plugin / update / restart | 不出协议 |
| `lifecycle.service_conflict` | 同 label 重复 provide | 不出协议；进 EVT-11 |
| `lifecycle.event_signature_conflict` | 同名字不同参数类型注册 | 不出协议 |
| `lifecycle.event_signature_mismatch` | 派发时 hook 签名不匹配（跳过 + 告警） | 不出协议 |
| `lifecycle.wrong_thread` | API-10 的入口在错线程调用 | 不出协议 |
| `lifecycle.cleanup_stuck` | 卸载后清理 5s 不收敛（§10.2 判据） | 进 EVT-10，不阻塞关闭 |
| `plugin.invalid` | 插件形态非法 | 不出协议 |
| `plugin.panicked` | apply / 清理 panic | EVT-11 |
| `config.invalid` | Config 校验失败 | EVT-11 |
| `port.unavailable` | 端口未装配 | 500 `internal` |
| `port.timeout` / `port.cancelled` / `port.failed` | 端口调用结果 | 进 EVT-5 / EVT-10 |
| `turn.cancelled` | 回合被取消并中止（§8.6） | 进 EVT-5 |
| `protocol.invalid_request` | 参数缺失/越界（含非空 preset） | 400 |
| `protocol.unsupported_version` | 主版本不符 | 400 |
| `protocol.unauthenticated` | token 缺失/不符 | 401 |
| `protocol.session_not_found` / `protocol.turn_not_found` / `protocol.approval_not_found` | 资源不存在 | 404 |
| `protocol.conflict` | 状态不允许（会话忙、turn 归属不符、审批已决且决定不同） | 409 |
| `protocol.overloaded` | 命令通道满 | 503 |
| `protocol.shutting_down` | 正在关闭 | 503 |
| `internal` | 未分类内部错误 | 500 |

## 8 关键流程

### 8.1 装载与激活（K3、K4、K7）

1. `ctx.plugin(plugin, config)`：先校验调用方 fiber 是 Active；解析插件身份与运行记录（同插件复用 Config 与名字）；分配 fiber uid；建子上下文；把 disposer 挂到父 fiber 的 effect（父子所有权）。
2. 发布 `internal/plugin`（此时子 fiber 仍是 Pending 视图，loader 类是 M2 才用）；发布同步失败 → 立即 dispose 子 fiber 并把错误抛出（T-LIFE-08）。
3. 解析 inject（含 `internal/plugin` 期间追加的依赖，T-LIFE-07）；逐个 `_checkImpl`；重算 epoch。
4. epoch 就绪 → `Loading`：记 committed 与 dependents → 校验配置（`internal/config` waterfall）→ 调 `apply`。
5. 成功且 epoch 仍是本轮 → `Active`；失败/panic 且 epoch 仍是本轮 → `Failed` + 记 error。
6. epoch 在 apply 期间变了 → `Unloading`：清理被取代的激活，但**不覆盖**新目标（K4 边界）。

### 8.2 依赖变化与收敛（K2、K3）

1. `provide` 是一次 effect：检查冲突 → 分配/取默认 label → 写 store → 若提供方 Active 就 notify。
2. `notify`：遍历运行记录与 fiber；对「inject 含该名字且作用域匹配」的 fiber 做 `_checkImpl` + 重算 epoch；然后按作用域发 `internal/service`。
3. 依赖被撤：依赖方 epoch 变成 Inactive → `Unloading`；提供方的 disposer 要等 dependents 归零才真正摘掉 impl（依赖方清理期间还能读服务）。
4. 服务替换（impl uid 变）→ epoch 变 → 整棵依赖方重挂（K3 边界）。
5. 失败过的 fiber 不会因为依赖恢复而自动重试，要 `update()`（K3 边界）。

### 8.3 卸载与 effect 清理（K5、K6）

1. `dispose()`：uid = None → 发 `internal/plugin`（disposed 视图，单个观察者失败不影响所有者清理，T-LIFE-09）→ 从运行记录移除 fiber（最后一条则删运行记录）→ epoch 变 Inactive → 若 Pending 且已有预激活 effect，直接进 `Unloading`。
2. `Unloading`：先等 `provisions` 的 dependents 归零 → 逆序取出顶层 effect 并发清理 → 每个 effect 内逆序串行。
3. 重入（T-LIFE-01、T-LIFE-10）：effect 已先入表，所以重入的卸载能 join 正在跑的 setup 与已收集清理。
4. 失败隔离：单个 disposer 失败只记 logger，不阻断其它清理（K6）。
5. 清理完 → 按当前 epoch 重算（就绪就 `Loading`，否则 `Pending`）。

### 8.4 事件派发（K8）

1. 取快照 → 按 EventScope 过滤（global 绕过）→ 按签名筛 hook。
2. 逐个调用；`removed` 的跳过（waterfall 里改调 next）；`once` 先摘自己再跑。
3. 按 §7.3 的表处理返回与错误。

### 8.5 会话回合与审批往返（PROTO-3/6/7；EVT-2–EVT-9）

echo 路径（流式事件的最小证明）：
1. PROTO-3 → 建 Turn（running）→ EVT-2。
2. 按分片产生 EVT-3（text）；回合结束 → EVT-4，session 状态回 idle，EVT-1。

probe 路径（审批往返的最小证明）：
1. PROTO-3 → EVT-2 → 发起一次工具调用：EVT-6 → 走 PORT-5 审批。
2. 默认策略挂到待审批表 → EVT-8（`approval_id`）。
3. 外部 PROTO-7 决策 → EVT-9 → 唤醒回合 → 走 PORT-4 执行 → EVT-7 → EVT-4。
4. 超时（默认 300s，可配）→ EVT-9 `reason=timeout`，决策按 deny 走。

### 8.6 取消、关闭与续传（PROTO-4/6/8）

- 取消：PROTO-4 → 找到 turn（归属校验）→ 触发 `CancelToken` → 等回合收敛（先停流、再发 EVT-4 `reason=cancelled`；若是被强行中止则发 EVT-5 `code=turn.cancelled`）→ 释放在跑标记。取消已结束回合是幂等 202。
- 续传：订阅带 `last_seq` → 从会话 ring 取比它大的事件 → 再转入实时推送；通道满则断开订阅（客户端重连再续传）。
- 关闭：PROTO-8 / `handle.shutdown()` → 停止接受新命令（后续 503）→ 取消活动回合（等收敛，超时强制）→ 逆序卸载内置与用户插件 → 等所有清理（总超时 10s，超时记 EVT-10/runtime.error 后继续）→ 关订阅通道 → 停协议线程 → 释放执行器。

**异常路径表**

| 场景 | 检测方式 | 处理 | 最终状态 |
| --- | --- | --- | --- |
| apply 失败或 panic | 返回 Err / 边界捕获 | logger + EVT-11；不自动重试 | `Failed`，要 `update()` 才恢复 |
| 依赖被撤 | notify | 依赖方卸载；提供方等 dependents 归零再摘 impl | 依赖方 `Pending` |
| 卸载期注册 effect | 注册门 | 返回 `lifecycle.inactive_effect` | 拒绝，不改状态 |
| disposer 二次调用 | Disposer 状态 | 返回第一次的 join 任务 | 幂等 |
| effect setup 立即失败 | 同步返回错误 | 逆序回滚已收集清理 + 上抛 | 由调用方决定：`?` 变 `Failed`，否则记录 |
| 清理卡住不返回 | 卸载等待 | 内核不设默认超时（dsh 行为）；关闭路径有 10s 总超时 → 记 EVT-10 后继续 | `Disposed`（带「悬挂清理」告警计数） |
| 会话已有在跑回合 | 会话状态 | PROTO-3 直接 409 | 不变（M1 不做排队/插话） |
| 审批超时 | deadline | EVT-9 `reason=timeout`，按 deny 走 | 回合继续或失败由 agent 决定 |
| 审批决定冲突 | 审批状态 | 409 `protocol.conflict` | 不变 |
| 取消已结束回合 | turn 状态 | 202，不发事件 | 不变 |
| 事件订阅过慢 | 通道满 | 断开订阅 + 记 logger.warn | 订阅关闭，客户端 `last_seq` 重连 |
| 命令通道满 | 有界队列 | 503 `protocol.overloaded` | 客户端重试 |
| 服务重复 provide | store 检查 | 立即返回错误 | 不变 |
| 命令重复提交（prompt） | `client_turn_id` | 返回第一次的 `turn_id` | 不变 |

## 9 部署与配置

### 9.1 构建、依赖与版本

新增依赖（版本只要相容范围，不锁死具体小版本）：

| 依赖 | 用在 | 说明 |
| --- | --- | --- |
| tokio（`rt`、`sync`、`time`、`macros`） | runtime | 只在那里；core 不依赖（§5.2 第 1 条） |
| futures-core / futures-util | core、ports、runtime | 只要 trait 与 `LocalBoxFuture` |
| serde / serde_json | runtime、ports、protocol | 配置原文、投影事件、协议 JSON |
| axum + tokio-tungstenite（或 hyper 等价物） | protocol | 只在协议线程 |
| rusqlite（bundled） | ports-local（`storage-sqlite`） | 默认 Storage；C 工具链依赖，移动端交叉编译成本见 R-5 |
| reqwest（rustls，无默认特性） | ports-local（`llm-http`） | 默认 LLM 适配器 |
| tracing | ports-local、runtime | 默认 Telemetry 与日志 sink |

feature 划分（用来验证「移除任一 Port 实现仍能编译」）：`cordis-ports-local` 按端口拆 8 个 feature（`llm`、`storage-sqlite`、`workspace`、`tool-exec`、`approval`、`secrets-env`、`telemetry-tracing`、`clock`）；`cordis-protocol` 独立 crate，不装就不编译。

版本三件独立（契约 §1 第 3 条）：库 API 跟 crate 语义化版本；协议走 `X-Cordis-Protocol`；事件 schema 版本在 `/v1/hello` 的 `event_schema` 里。

### 9.2 配置项

内核不读环境变量；下面的环境变量只由示例装配读。

| 配置 | 默认 | 必填 | 作用 |
| --- | --- | --- | --- |
| `RuntimeConfig.data_dir` | 无（必填） | 是 | 默认 Storage 的库文件目录 |
| `RuntimeConfig.workspace_dir` | 当前目录 | 否 | 默认 Workspace 的根；越界拒绝 |
| `RuntimeConfig.log_level` | `info` | 否 | 日志门面阈值（M3 才有逐 exporter 过滤） |
| `RuntimeConfig.plugin_dirs` | 空 | 否 | M1 只校验、不消费（W-11） |
| `ProtocolConfig.bind` | `127.0.0.1:0` | 否 | 协议监听；非 loopback 必须配 token |
| `ProtocolConfig.token` | 无 | 非 loopback 必填 | Bearer token |
| `ProtocolConfig.event_buffer` | 1000 | 否 | 每会话事件 ring 容量 |
| `ProtocolConfig.subscription_queue` | 256 | 否 | 订阅下发通道容量（满了断订阅） |
| `ProtocolConfig.command_queue` | 1024 | 否 | 命令通道容量（满了 503） |
| `ProtocolConfig.approval_timeout` | 300s | 否 | 审批默认超时 |
| `ProtocolConfig.shutdown_timeout` | 10s | 否 | 关闭总超时 |

| 环境变量（仅示例装配） | 默认 | 必填 | 作用 |
| --- | --- | --- | --- |
| `CORDIS_DATA_DIR` | 无 | 是 | → `data_dir` |
| `CORDIS_WORKSPACE_DIR` | 当前目录 | 否 | → `workspace_dir` |
| `CORDIS_LOG_LEVEL` | `info` | 否 | → `log_level` |
| `CORDIS_PROTOCOL_BIND` | `127.0.0.1:0` | 否 | → `bind` |
| `CORDIS_PROTOCOL_TOKEN` | 无 | 非 loopback 必填 | → `token` |
| `CORDIS_LLM_BASE_URL` | 无 | 否 | 默认 LLM 适配器地址（不给则该端口未装配） |
| `CORDIS_LLM_API_KEY` | 无 | 否 | 密钥名，经 PORT-6 取 |

### 9.3 启动与关闭顺序（= 交付顺序的前置条件）

顺序即发布顺序（是前置条件，不含排期）：1) ports（按 feature 装默认实现）→ 2) 建内核线程、root context、内建服务（服务表/事件总线/注册表/日志门面）→ 3) 装内置插件（session → agent → approval → projection）→ 4) 启协议 facade（若启用）→ 5) 返回 handle 与监听地址。

关闭顺序（与启动相反）：停接命令 → 取消回合 → 逆序卸载插件 → 等清理（10s 总超时）→ 关订阅 → 停协议线程 → 释放执行器。

### 9.4 回滚路径

| 档 | 触发 | 动作 | 数据 |
| --- | --- | --- | --- |
| 一档：协议层 | 协议 facade 或 WS 有问题 | 关 `cordis-protocol`（不装这个 crate）；库 API 照用 | 无（协议不持久化） |
| 二档：默认实现 | 某个本机 Port 有问题 | 关对应 feature，换内存 / 空实现 | 无（会话数据在 SQLite，可删库） |
| 三档：退回最小版 | 内核之外的项拖住交付 | 按 §1.1 的最小改动版发：只留 core + 执行器 + 内存 Port stub | 删 `cordis.db` |
| 语义分歧（core 自身） | T-LIFE-01–11 或 S-STATE 挂红 | 不靠 feature 摘，按 K4/K5 的判定顺序逐条修；不降验收标准 | 无 |

## 10 可观测性

### 10.1 行为基线测试（验收面）

- 移植（来源 `docs/test-baseline.md` §1）：T-LIFE-01–T-LIFE-11 全量；每条一个 Rust 测试，测试名保留行为描述。
- 新写（dsh 没有直接用例，或语义在 Rust 侧要自己定）：

| 组 | 覆盖 | 内容 |
| --- | --- | --- |
| S-STATE-01–06 | K4、K3 | 六态转移矩阵；被取代的激活；Failed 只能 update 恢复；restart/dispose 语义；根 fiber 的 dispose==restart；await 重抛 |
| S-SVC-01–06 | K2 | 重复 provide 报错；strict 的非 Active 不返回；退役等 dependents；服务替换触发重挂；动态字符串查询 + 类型化查询并存；失效作用的隔离不回退 |
| S-SCOPE-01–05 | K1、K2、K12 | extend 不改父；isolate 只改一个名字；同 label 合并作用域；intercept 合并顺序（注入处最低）；祖先链隔离边界 |
| S-EVT-01–08 | K8、K9 | 五种派发；错误聚合；派发中途移除的跳过；once 只跑一次；waterfall next 二次调用报错；internal/update 链让过已移除 hook；签名不匹配跳过；filter 与 global |
| S-PORT-01–08 | PORT-1–8 | 每个默认实现过同一份契约测试：正常路径、错误路径、取消、越界（Workspace）、超时（Approval） |
| S-API-01–08 | PROTO-1–8、EVT-1–11、API-12–14 | 握手与 capability；建会话；prompt 流式事件（echo）；cancel；快照；WS 续传（含断线 last_seq）；审批往返（probe）；关闭与幂等 |
| S-FAIL-01–04 | K7、K13 | 单插件失败不影响其它 fiber；失败可观察（EVT-11 + logger）；清理失败被隔离（T-LIFE-09）；panic 转 Failed |
| S-EXEC-01–03 | API-9、API-10 | 关闭的逆序清理；`spawn_local` / `run_on_reactor` / `block_on` 的线程约束；多 Runtime 互不干扰 |
| S-REENTRANT-01–02 | K6 | disposer 里注册 effect 被拒；重入卸载 join 正在跑的 setup |

### 10.2 日志、指标、判据

日志字段：`ts, level, name, message, fiber_uid, event, error_code, session_id, turn_id`。示例：`{"ts":"…","level":"error","name":"cordis.session","message":"turn failed","fiber_uid":12,"event":"turn.failed","error_code":"port.failed","session_id":"01H…","turn_id":"01H…"}`。

指标（走 PORT-7 `metric(name, value)`）：

| 指标 | 类型 | 含义 |
| --- | --- | --- |
| `cordis_fibers{state}` | gauge | 各状态 fiber 数 |
| `cordis_fiber_transitions_total{from,to}` | counter | 转移次数（失败可观察） |
| `cordis_effects_in_flight` | gauge | 未完成清理（悬挂判据） |
| `cordis_service_provisions{name}` | gauge | 生效的服务实现数 |
| `cordis_event_listeners{event}` | gauge | 监听数（泄漏判据） |
| `cordis_subscriptions_closed_total` | counter | 订阅因背压关闭 |
| `cordis_turns_in_flight` | gauge | 在跑回合数 |
| `cordis_approvals_pending` | gauge | 待审批数 |

判据（内核是库，没有心跳告警；下面给外壳可接的判据与测试断言）：
- M1 验收：除失败路径用例以外，`cordis_fiber_transitions_total{to="failed"}` 必须为 0。
- 卸载收敛：关闭结束后 `cordis_effects_in_flight` 必须回到 0（M3 的「无悬挂任务」在 M1 先作为前置指标）。
- 清理悬挂：`cordis_effects_in_flight` 在一次卸载后 5s 不降 → 记 EVT-10 `runtime.error`（code `lifecycle.cleanup_stuck`），不阻塞关闭。
- 取消未收敛：`cordis_turns_in_flight` 在 cancel 后 2s 不降 → 记 EVT-10。
- 订阅背压：`cordis_subscriptions_closed_total` 在单次会话内持续增长 → 客户端消费慢，检查外壳。
- 监听泄漏：dispose 后 `cordis_event_listeners{event}` 不降 → 监听没归 fiber，按 K8 查。

## 11 风险与未决

### 11.1 风险

| 风险 | 触发信号 | 影响 | 缓解 | 回滚 |
| --- | --- | --- | --- | --- |
| R-1 RefCell 重入借用（回调里再可变借用同一状态） | debug 断言 / S-REENTRANT 或状态测试 panic | 内核线程 panic | 规则：任何对外回调（监听、disposer、端口 await）前必须先 drop 借用；review 清单 + S-REENTRANT 覆盖 | 把该处状态改成按字段拆的 Cell / 局部小队列，不改模型 |
| R-2 LocalSet 承载不了并行阻塞 | 真实插件出现并行阻塞 I/O | 阻塞内核线程 | 按 roadmap kill criteria 引入 `spawn_blocking`；端口本来就返回 Send 未来，可以直接下沉 | 不改多线程内核（D2 不动） |
| R-3 事件类型擦除导致派发时签名不匹配 | S-EVT 的签名不匹配用例 | 监听被静默跳过 | 注册期查冲突、派发期查签名并告警；测试覆盖 | 收紧到「一个事件一个签名」的注册期拒绝 |
| R-4 协议跨线程边界带来延迟或丢订阅 | `cordis_subscriptions_closed_total` 增长 | 客户端要重连 | ring 缓冲 + `last_seq` 续传；命令通道满载返回 503 | 调大缓冲/通道容量，或把 facade 改成进程内形态 |
| R-5 默认实现的依赖重（reqwest/rustls、rusqlite bundled） | 移动端/无网构建失败、产物体积 | 外壳装不上 | 按端口拆 feature；内核不依赖任何默认实现 | 关对应 feature，换内存/外壳实现 |
| R-6 六态与 dsh 语义偏差 | T-LIFE 或 S-STATE 挂红 | 行为漂移 | 状态判定照 K4 的判定顺序写，不自行简化；转移中态显式设置 | 修实现，不改验收 |
| R-7 契约示意签名与本方案形态不一致（W 清单） | 评审未确认就落代码 | 契约与实现漂移 | §11.2 集中列出，评审与代码走一次确认；M1 内签名改动同步到契约文档 | 按评审结论回改契约或方案 |
| R-8 关闭路径超时后留下悬挂清理 | `cordis_effects_in_flight` 不降 | 退出不干净 | 10s 总超时 + EVT-10；M3 加逐 disposer 追踪 | 按清理归属查 |

### 11.2 未决项（都给了默认动作，不阻塞）

| 编号 | 问题 | 默认动作 | 谁定 |
| --- | --- | --- | --- |
| W-1 | `ctx.get` 返回 `Rc<T>` 而不是 `&T`（内部可变 + 重入，借用跨不过 RefCell） | 按 `Rc<T>` 落；评审确认后把契约 §2.1 的示意签名改掉 | 契约所有者（评审） |
| W-2 | 事件用类型化描述符、注册成 plain/query/waterfall 三形态 | 按 §7.3 | 评审 |
| W-3 | 过滤用显式 `EventScope`，没有 `thisArg` | 按 §7.3 | 评审 |
| W-4 | Port trait 方法返回 Send 未来 + `CancelToken` | 按 §7.2 | 评审 |
| W-5 | `Storage::transaction` 收敛为 `WriteBatch` 批量提交（不做交互式事务） | 按 §7.2；交互式事务 M2 再评估 | 评审 |
| W-6 | 嵌套 effect 用显式 `EffectScope`（不做动态栈） | 按 §7.1 API-4 | 评审 |
| W-7 | Context 元数据（`base_url` 等）留到 M2 | M1 的 `extend()` 不带 meta | 评审 |
| W-8 | 协议 facade 独立线程 + Send 消息（axum handler 要 Send） | 按 §5.3 | 评审 |
| W-9 | `event` 表在 M1 建而不写（续传持久化是 D-7） | 按 §6.7 | 评审 / 产品 |
| W-10 | 会话外事件（EVT-10/EVT-11）的 `seq` 口径：`session_id=null` + runtime 级 seq | 按 §7.4 | 协议契约所有者 |
| W-11 | `RuntimeConfig.plugin_dirs` 在 M1 不消费 | 保留字段 + 非空告警 | 团队 |
| W-12 | `Clock` 只承诺 `now()`（sleep/调度是 M3 的 timer） | 测试用可控时钟；不在 M1 承诺睡眠语义 | 评审 |

### 11.3 退出条件（本方案的 kill criteria）

- 若单线程 LocalSet 无法承载关键异步场景 → 引入 `spawn_blocking`，不改多线程内核（roadmap 原 kill criteria）。
- 若 T-LIFE-01–11 在本方案的状态模型下有 2 条以上无法等价表达 → 停下回到 K4/K5 的语义本身，不靠「改验收」过去。
- 若协议 facade 的跨线程边界导致内核必须引入 `Send` → 退到一档（不交付协议 facade），内核语义优先。
- 本方案不含排期与人日；顺序与前置条件见 §9.3，任务拆分见后续 breakdown 卡（方案确认后才拆）。
