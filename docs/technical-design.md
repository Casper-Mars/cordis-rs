# Rust 重写 Cordis V4 技术方案

> 状态：v0.4 · 2026-12-23（**M4 收尾措辞收口**：Tier 2 不再是「可选边界」—— 动态插件运行时已随 D18 升为里程碑 M4 并落地（`cordis-wasm` + `cordis-plugin-sdk`）；§4 架构图 / §4.3 / §6 crate 划分 / §7 第 6 条红线 / §8 Phase 4 / §10 结论里的「可选」措辞按现状改准（§4.3 的「内核只依赖 `Plugin`，动态后端在 `cordis-wasm`」），§12 契约版本指针同步到 v1.16）
> v0.3 · 2026-12-18（**目标收回到 cordis-v4**；§4 / §4.1 / §6 / §12 按 M1 落地的 crate 切分改准——执行器在 `cordis-runtime`，`cordis-core` 不依赖 tokio）
> 目标：用 Rust 重写 deepseek-harness 所用的 **Cordis V4**（`vendor/cordis` + `vendor/loader` + 自带插件 include / group / timer / hmr / logger-console）的全部核心能力，不追求逐行一比一翻译。
> v0.2 变更：删去 dsh 产品层的目标与落地项（agent / session / preset / Host Ports / 引擎协议 facade / dsh 集成），见 [roadmap.md](roadmap.md) v0.3 §0 / §8 与 D14。

## 1. 背景与问题

deepseek-harness 的框架层是 vendored 的 Cordis V4（TypeScript / Node）。它的插件化依赖 Node 引擎提供的几项运行时能力：

- 动态 `import` 模块（loader 按包名加载 npm / workspace 包）
- 任意 JS 对象在插件间自由传递（服务是对象，方法可直接调用）
- GC 管理环与延迟回调
- 单事件循环带来的确定性执行顺序

我们评估过两个 Rust 实现：

- `dshbox/cordis-rs`：类型安全、接口纪律严，但插件是**编译期静态链接**，profile 加插件必须重编宿主；配置/loader 语义也远少于 dsh。
- `eavae/cordis-rs`：真动态加载（cdylib + C ABI），但跨边界只有 JSON 字符串，不能传对象服务；ABI 严格相等、社区小、缺 dsh 的 22 条本地语义补丁。

结论：**Rust 不能一比一翻译 Cordis**，因为动态导入与对象堆是引擎能力，不是语法能力。但同样的能力可以用 Rust 机制重建，只需改变形态。

## 2. 目标与非目标

### 目标

1. 覆盖 deepseek-harness Cordis V4 + loader 的全部核心能力（见 §3）。
2. 保持 Cordis 最重要的语义资产：确定性顺序、可逆 effect、依赖驱动收敛、作用域隔离。
3. 核心路径全 Rust、类型化、无 GC 停顿；插件作者不需要处理线程约束。
4. 为「运行期加载插件」留出清晰边界，但不让它污染内核。

### 非目标

- 不逐行复刻 JS 实现细节（Proxy、`this` 绑定、GC、模块缓存）。
- 不复用/兼容现有 JS 插件代码。
- 第一版不做原生 Rust 代码的热重载（HMR 仅覆盖配置与动态插件产物）。
- 不把 JSON 或 `.so` C ABI 作为主干对象模型。
- **不做 dsh 产品层**：agent 循环 / session / prompt / turn / approval / tool、preset / profile、Host Ports（LLM / Storage / Workspace / ToolExecutor / ApprovalPolicy / Secrets / Telemetry / Clock）、引擎协议 facade 与事件投影（PROTO / EVT）、dsh 的 CLI / Web / 桌面 / 移动外壳、dsh Web UI 兼容层。这些是「重写 dsh」才需要的东西，不是本项目的目标（roadmap §8）。**插件市场与分发治理** 2026-12-23 已由 D19 升为里程碑 **M5**（不再属非目标）；cordis 自己的插件管理 CLI `rscordis` 归本仓库、属 M5。

## 3. 必须保留的核心能力

从 dsh `vendor/cordis`、`vendor/loader`、`include`、`hmr` 以及 22 条本地补丁中抽取：

1. **Context 树**：按名查找服务；`isolate`（服务名→realm label）；`intercept`（按服务的配置层）
2. **依赖注入与收敛**：`inject` 声明；依赖服务全部就绪才 Active；服务退役自动 Pending/重算
3. **Fiber 生命周期**：Pending / Loading / Active / Unloading / Failed / Disposed；restart / update；失败隔离
4. **可逆 Effect**：注册即副作用；按 generation 拥有；LIFO 清理 + 异步等待；卸载期拒绝新注册
5. **事件系统**：`emit` / `parallel` / `serial` / `bail` / `waterfall` 五种派发 + context 过滤
6. **配置系统**：schema（校验/默认值/volatile 标记）、**惰性求值**（inject 就绪后）、volatile 更新不 remount（不做配置表达式，D9）
7. **Loader**：entry 树、group、include、patch（含「边插入边索引」语义）、disabled、isolate/intercept、热重读
8. **核心插件**：timer、logger-console、include、group、hmr
9. **HMR**：文件监听 → 依赖分类 → 受影响 fiber 重载 / 失败回滚
10. **可观测性**：logger / exporter、fiber 与 registry 状态观察
11. ~~**dsh 层以上**：preset 组合、profile 分层~~ —— **不属本项目**（dsh 产品层，见 roadmap §8 与 D14）

特别说明：第 4 条与第 6 条是 dsh 踩坑后补齐的（dsh 本地补丁 #6、#15、#22），重写时必须从第一天就是设计前提，不能等出 bug 再补。

## 4. 总体架构

**单一逻辑内核 + 两级插件模型。**

```
┌──────────────────────────────────────────────────────┐
│                  应用 / dsh 层                        │
│         profile · preset · 业务插件                    │
├──────────────────────────────────────────────────────┤
│                    cordis-loader                     │
│      LoadPlan · Entry 树 · group/include · patch      │
├──────────────────────────────────────────────────────┤
│                    cordis-core                       │
│  Context · ServiceRegistry · EventBus · Fiber ·      │
│  Effect · Config · Logger 门面（不依赖 tokio）          │
├──────────────────────────────────────────────────────┤
│                    cordis-runtime                    │
│      单线程执行器：tokio current_thread + LocalSet      │
├───────────────────────┬──────────────────────────────┤
│  Tier 1 原生插件       │  Tier 2 动态插件（M4，cordis-wasm） │
│  进程内 Rust crate     │  wasm component / cdylib      │
│  Rc<dyn Any> 对象服务  │  句柄表 / WIT resources       │
└───────────────────────┴──────────────────────────────┘
```

### 4.1 内核：单线程逻辑运行时（关键决策）

采用 `tokio` 当前线程运行时 + `LocalSet`，所有 Context / Fiber / Registry 状态为 `!Send`（`Rc` + `RefCell`）；只有 I/O 是异步。执行器落在独立的 `cordis-runtime` crate，**`cordis-core` 只声明 `LocalSpawner` 单方法 trait、不依赖 tokio**；tokio features 只有 `rt` / `sync` / `time`（不装 io 驱动、无多线程，设计 D-M1-15 / D-M1-41）。

理由：

- 对齐 Cordis 在 JS 中的语义基础：确定性顺序、无数据竞争、effect/disposer 顺序可预测。
- dsh 22 条本地补丁里有相当一部分在修重入与顺序竞态，单线程逻辑运行时天然消解这类问题。
- 保留 Rust 的类型、零 GC、原生性能；需要并行时开多个 Runtime（多 realm），跨 realm 走消息。
- 插件作者无需满足 `Send`，无需处理线程本地会话（eavae 实现里最容易踩的坑）。

### 4.2 Tier 1：原生 Rust 插件（核心，进程内静态链接）

- `Plugin` trait：`Config` + `Input`（prepare 后）+ `inject()` + `apply(ctx, &input)`。
- `Service` = 名字 + Rust 类型，存于 `Rc<dyn Any>` 类型擦除表；插件直接拿到 `Rc<S>`。
- 对象、回调、闭包、trait object 零序列化传递——这是 JS 对象能力在 Rust 的等价物。
- loader / timer / logger / hmr 等内置插件全部属于这一级。
- 提供 derive 宏（Config、Plugin）优化 DX，不追求「零宏」。

### 4.3 Tier 2：动态插件（里程碑 M4，**已完成（2026-12-23）**：**K-2 首轮复核已签（2026-12-23）：可接受（未触发）**；实现与三条退出条件已具备（2026-12-23，T10 收尾；T12 补齐 `max_instances` 上限判定与 `auto_tick` ticker 线程）；T11 资源实测与 K-2 复核材料已交并已签）

**内核只依赖 `Plugin`**（插件身份与四阶段），动态后端在 `cordis-wasm`：内核不感知具体后端，「移除动态后端后内核仍可编译运行」由 AC-09 判（`scripts/check-ac09-kernel-zero-specialization.sh`）。下面两条候选路径里，Wasm Component 已落成 M4（`cordis-wasm` + `guest/cordis-plugin-sdk`），cdylib 仍是候选。

**A. Wasm Component Model（默认推荐）**

- wasmtime + WIT 定义内核接口：service / event / effect / config / log。
- 类型化 records 与 resources，内存隔离、capability 模型、版本化接口。
- 适合第三方或不可信插件；跨边界对象用 resource 句柄。

**B. 受信任的 cdylib（可选）**

- 若必须支持 `.so`：**不用 JSON 边界**，改用句柄 + vtable 对象模型。
- 跨边界值类型：`Val = Null | Bool | I64 | F64 | Str(ptr,len) | Bytes | List | Map | Service(Handle) | Callback(Handle)`。
- Host 维护对象表，跨边界只传句柄；版本化 vtable、字段追加式布局、显式 ABI 版本。
- 保留对象能力，但 unsafe 与 ABI 维护成本高，仅用于受信任的内部插件。

**不推荐**：

- 全对象模型压在 JSON 上（eavae 路线）：dsh 的工具 / Session / Schema 等富对象无法表达，等于重设计协议。
- 为兼容现有 JS 插件内嵌完整 JS 引擎（除非明确要复用 JS 插件生态）。

## 5. JS 能力 → Rust 机制映射

| JS / Node 能力 | Rust 方案 |
| --- | --- |
| 动态 import 模块 | Loader `PluginResolver`（静态注册）+ wasm / cdylib 动态后端 |
| 对象 / 函数自由传递 | 进程内 `Rc<dyn Any>` / `Rc<dyn Trait>`；跨边界句柄表 / WIT resources |
| GC | `Rc` 引用计数 + arena / 句柄表 + weak 防环；必要时使用 `gc-arena` |
| Proxy 动态 `ctx[name]` | 显式 `Context` + 类型化 `ServiceKey`，同时保留字符串动态查找 |
| 单线程事件循环 | current_thread + LocalSet，插件允许 `!Send` |
| `!!js` 任意表达式 | 不做配置表达式（D9）：环境值走 Host 服务 / Port，服务值走 `inject` / `intercept`，条件装载走 profile 组合；dsh profile 接受重写 |
| Schemastery schema | 自研 `Config` derive：默认值 / 校验 / volatile 标记 / 序列化往返 |
| Node 模块缓存 HMR | plan diff → 受影响 fiber 重载；动态插件换产物；原生代码热更不支持（明确文档化） |
| patch 列表（profile 叠层） | 数据层 patch planner：保留 `insert`、`id` 覆盖、边插边索引 |
| 事件过滤 / 上下文作用域 | 同语义：context 携带 filter/scope，监听归属 fiber |

## 6. 建议的 crate 划分

```
cordis-core     Context / ServiceRegistry / EventBus / Fiber / Effect / Config / Logger 门面（不依赖 tokio）
cordis-core-macros  `Config` derive（M2 只此一个宏），由 cordis-core 的 schema 模块 re-export；进程内 proc-macro，不依赖任何运行时 crate
cordis-loader   Plan、Entry 树、Group/Include、Patch、Resolver、热重读；YAML 方言与源码位置、patch 组合导出、注入的 FileStore / PluginResolver
cordis-runtime  单线程执行器（tokio current_thread + LocalSet）、Runtime/RuntimeHandle、Logger sink 接线与阈值、StdFileStore（唯一碰 std::fs 的库位置）
cordis-sdk      插件作者 API 包（**M3**；M2 的 Config derive 暂落 cordis-core-macros，插件作者 API 到 M3 才出现）
cordis-wasm     M4 实现（M4 已完成（2026-12-23）：K-2 首轮复核已签（2026-12-23）：可接受（未触发）；实现与三条退出条件已具备：T10 收尾 + T12 补齐 max_instances 上限判定与 auto_tick ticker 线程；T11 资源实测与 K-2 复核材料已交并已签）：WIT 接口（`wit/cordis-plugin.wit`）+ wasmtime 宿主 + guest SDK（`guest/cordis-plugin-sdk`，独立 workspace）+ wasm32-wasip2 组件
cordis-cdylib   候选（未落）：受信任动态库（句柄 ABI）
plugins/        group, include, timer, logger-console, hmr
```

## 7. 关键设计红线

1. **确定性优先**：逻辑状态单线程；并发通过多 Runtime 实现，不在内核引入 `Send` 约束。
2. **Effect 归属明确**：每个 effect 属于一个 generation；卸载先关闭注册门、再逆序清理、再等待异步清理完成；卸载期间注册直接失败。
3. **配置两段式**：`raw config →（inject 就绪后）校验后的配置`；volatile 字段单独提交并发射 `loader/volatile-update`，不触发重挂载。不做配置表达式（D9）。
4. **Patch 语义**：按顺序应用；`insert` 的条目立刻建索引，允许同一 patch 列表后续项覆盖；不匹配的 patch 告警跳过。
5. **性能不做成目标函数**：不为绕过类型系统的「快」牺牲对象能力与可预测性。
6. **动态后端隔离**：内核只依赖 `Plugin`（动态后端在 `cordis-wasm`），Tier 2 可以整体替换或删除；判据是 AC-09（移掉 `cordis-wasm` 后 `cordis-core` / `cordis-loader` 的构建与既有测试仍绿）。

## 8. 落地顺序

| 阶段 | 内容 | 验收 |
| --- | --- | --- |
| Phase 0 | 能力账本：dsh cordis + loader 语义与 22 条本地补丁逐项标注「必须 / 可改形态 / 不要」 | `docs/parity.md` 完成，无未决项 |
| Phase 1 | 内核：Context / Service / Event / Fiber / Effect + 单线程 runtime | 移植 dsh 生命周期与 effect 测试，全绿 |
| Phase 2 | 配置 + Loader：schema、惰性求值、volatile、entry 树 / patch / include（无表达式） | loader 行为测试与 dsh 关键用例一致 |
| Phase 3 | 核心插件 + HMR + CLI（含 `--dump-config` 等价物） | 一份真实 profile 可启动、可热重读 |
| Phase 4（M4 已完成（2026-12-23）：K-2 首轮复核已签（2026-12-23）：可接受（未触发）；实现与三条退出条件已具备（T10 收尾 + T12 补齐 `max_instances` 上限判定与 `auto_tick` ticker 线程）；T11 资源实测与 K-2 复核材料已交并已签） | 动态后端：Wasm Component（`cordis-wasm` + guest SDK）—— 加载 / 卸载 / 服务 / 事件 / 清理 / 热换回滚；cdylib 仍是候选 | 动态插件加载、卸载、配置更新通过；内核零特化（AC-09）；W 账本缺项 0（`scripts/check-wasm-parity-items.sh`）；判据见 roadmap §6 / §11（T11 资源实测与 K-2 复核材料已交并已签（2026-12-23）：可接受（未触发）） |
| ~~Phase 5~~ | ~~dsh 集成 spike：preset / agent 模型接入~~ | **移出目标**（dsh 产品层） |

**Kill criteria**：M4 的 Kill criteria 按方案 v1.1 §11.3 的 K-1 / K-2 / K-3 判（契约表达力 / 资源开销 / 内核污染）；回退是关 feature 或去掉 `cordis-wasm`，内核与既有成员不受影响（AC-09 守）。

## 9. 风险与开放问题

1. **表达式（已决，D9）**：不做配置表达式，也不做 `!!js` 转换器；dsh 现有 profile 接受重写。代价是环境相关配置要改成 Host 服务 / 默认值，条件装载要拆成每形态一份 patch。
2. **配置 schema 语义**：Schemastery 的 volatile、默认值推断、引用语义需要逐项对齐，避免出现「配置改了但没生效」或「不必要的重挂载」。
3. **生命周期重入**：dsh 补丁 #6 的三类清理加固要转成 Rust 测试用例；单线程简化了并发，但重入（disposer 里再注册 effect 等）仍需显式拒绝。
4. **动态插件的字段演进**：WIT / ABI 必须有版本策略与兼容测试；cdylib 要强制「字段只追加在末尾」。
5. **preset 层归属（已决，D10）**：随项目边界调整**移出目标**（dsh 产品层，见 roadmap §8）；内核不感知 agent / preset。
6. **与 dsh 并行期**：在 dsh 仍跑 TS 版的阶段，两套语义需要用 parity 测试共同约束，避免长期漂移。

## 10. 结论

用 Rust 重写 Cordis V4 的核心能力可行。正确姿势：

> **单线程逻辑内核（对齐 JS 的确定性语义）+ 类型化进程内插件（对齐 JS 的对象语义）+ wasm 动态边界（M4：对齐 Node 的动态 import 能力）。**

不翻译 Proxy、GC、`this` 绑定、模块缓存等实现细节；也不让 JSON / `.so` 成为主干。

## 11. 插件构建 - 发布 - 安装（v0.1 补充）

动态插件的插件格式、构建产物、wasmtime 加载、OCI 发布与插件管理 CLI 安装流程，见独立文档：[plugin-distribution.md](plugin-distribution.md)（M5 的前置设计；2026-12-23 由 D19 升为目标，方案待技术方案评审；CLI 名 `rscordis`）。

要点：

- 插件格式：Wasm Component（WIT 契约 + 单个跨平台 `.wasm` + manifest）
- 加载：Rust 宿主用 wasmtime 在运行时 `Component::from_file` + 类型化绑定
- 发布：OCI Registry（`wkg`）或 npm/GitHub Packages
- 安装：插件管理 CLI（`rscordis`）拉取 → 校验（digest/签名/接口/API 版本）→ 落盘 → lockfile → 权限授权
- 路线图已相应调整（v0.2）：原 M4 拆分为「M4 插件运行时」与「M5 插件分发与市场链路」，原 M5 顺延为 M6，见 [roadmap.md](roadmap.md)

## 12. 嵌入方式（v0.2 修正）

`cordis-rs` 交付的是一个**可嵌入的 Rust 内核库**：同进程链接，宿主（CLI / 服务 / 桌面外壳）自己决定怎么用它。

- **只交付内核层**：Context / Service / Event / Fiber / Effect / Plugin + loader。内核 headless、不含 UI、不含协议、不含数据库。
- **日志走门面**（`ctx.logger`），宿主自己装输出；内核不依赖具体日志后端。
- 原 v0.1 的「外壳 - 协议 - 内核」三层与 Host Ports（LLM / Storage / Workspace / ToolExecutor / ApprovalPolicy / Secrets / Telemetry）、引擎协议、C ABI 属**产品层设想，已后置**（不属本项目目标，见 [roadmap.md](roadmap.md) §8 与 D14）；背景留在 [embedding-compatibility.md](embedding-compatibility.md)（标注后置）。
- 内核库对外的最小接口见 [embedding-contract.md](embedding-contract.md) v1.19（只含内核库 API；M4 的加性面收口到 API-50）。
