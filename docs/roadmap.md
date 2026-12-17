# cordis-rust Roadmap

> 状态：草案 v0.1 · 2026-12-17
> 配套文档：[technical-design.md](technical-design.md)
> 原则：能力优先于形态；先内核后动态；每个里程碑有可验证退出条件。

## 0. 路线原则

1. **确定性语义第一**：单线程逻辑内核，不引入 `Send` 约束；并发靠多 Runtime。
2. **对象能力不能丢**：Tier 1 插件必须能零序列化传递服务对象与回调。
3. **动态加载延后**：内核对动态后端只暴露 `PluginLoader` trait，M4 之前不写实现。
4. **dsh 踩过的坑直接进设计**：补丁 #6（生命周期重入）、#15（惰性配置）、#22（volatile 配置）是 M1/M2 的验收项，不是优化项。
5. **每阶段有 kill criteria**：发现前提不成立就停下，不硬推。

## 1. 里程碑总览

| 里程碑 | 内容 | 粗估 | 依赖 | 退出条件 |
| --- | --- | --- | --- | --- |
| M0 | Parity Ledger 能力账本 | 1–2 天 | — | `docs/parity.md` 完成，全部条目有归类与测试映射 |
| M1 | 内核：Context / Service / Event / Fiber / Effect + 单线程 runtime | 2–3 周 | M0 | 内核测试全绿；关键生命周期用例与 dsh 行为一致 |
| M2 | 配置系统 + Loader | 2–3 周 | M1 | 配置 schema/惰性/volatile 与 entry 树/patch 行为通过验收 |
| M3 | 核心插件 + HMR + CLI | 2 周 | M2 | 一份真实 profile 可启动、可热重读；`--dump-config` 可用 |
| M4 | 动态插件后端（可选） | 2–3 周 | M3 | wasm 插件可加载/卸载/配 config；cdylib 按需 |
| M5 | dsh 集成 spike | 1–2 周 | M2/M3 | preset/agent 模型接入，端到端链路可跑 |

> 粗估以一名熟悉 Rust 异步与系统设计的工程师计；未含需求澄清与返工。

## 2. M0 · Parity Ledger（能力账本）

**目标**：把「核心能力」从口头清单变成可验收条目，避免边写边猜。

**工作项**
- [ ] 通读 `deepseek-harness/vendor/{cordis,loader,include,hmr,group,timer,logger-console}` 源码与 `vendor/README.md` 的 22 条本地补丁。
- [ ] 逐条登记：能力 / dsh 行为描述 / 来源文件与测试 / Rust 处置（必须 / 可改形态 / 不适用 / 不要）/ 对应里程碑。
- [ ] 把所有涉及生命周期、effect、配置热更新的 dsh 测试用例列入「行为基线」清单。
- [ ] 标出开放问题（表达式语法、preset 层归属、动态插件需求是否成立）。

**交付物**
- `docs/parity.md`
- `docs/test-baseline.md`（待移植的 dsh 行为用例清单）

**退出条件**
- 每个条目都有明确处置，不存在「待定」。
- 至少确认三个关键决策：表达式方案、preset 归属、是否保留 Tier 2。

**Kill criteria**
- 若发现 dsh 核心能力高度依赖 JS 特有语义且无法用 Rust 等价表达，暂停并重新评估目标。

## 3. M1 · 内核

**目标**：一个可独立运行、语义正确的 Cordis 内核，不包含 loader 与业务插件。

**工作项**
- [ ] `cordis-core` 骨架：`Context`、`ServiceRegistry`、`EventBus`、`Fiber`、`Effect`、`ServiceKey`、`Plugin` trait。
- [ ] 单线程执行器：tokio current_thread + LocalSet；内部状态 `!Send`（`Rc` + `RefCell`）。
- [ ] Context 树：isolate（名字→label）与 intercept（按服务的配置层）语义。
- [ ] 服务生命周期：provide / get / 类型化查询 / 动态字符串查询；服务退役触发依赖方收敛。
- [ ] DI：`inject` 解析，缺失依赖时 Fiber 保持 Pending；依赖就绪后自动 apply；更新后重算。
- [ ] Fiber 状态机：Pending / Loading / Active / Unloading / Failed / Disposed；restart / update / dispose。
- [ ] Effect：generation 归属、LIFO 清理、异步清理等待、卸载期拒绝注册、重入语义（对齐 dsh #6）。
- [ ] 事件：emit / parallel / serial / bail / waterfall 五种派发 + context filter + 监听归属 fiber。
- [ ] 失败隔离：单插件失败不影响其他 Fiber；失败信息可观察。

**交付物**
- `crates/cordis-core`
- `crates/cordis-runtime`（最小执行器与调度）
- 内核行为测试套件（移植自 dsh 生命周期/effect 用例）

**退出条件**
- 行为基线中 M1 范围内用例全部通过。
- 能写出一个 `hello plugin` 示例：声明依赖、提供服务、监听事件、卸载时清理。

**Kill criteria**
- 若单线程 LocalSet 无法承载关键异步场景（如服务内需要并行阻塞调用），评估后引入显式 `spawn_blocking`，而不是把内核改成多线程。

## 4. M2 · 配置系统 + Loader

**目标**：配置与装配语义对齐 dsh 核心行为。

**工作项**
- [ ] `Config` derive / schema：默认值、校验、序列化往返、volatile 字段标记。
- [ ] 表达式：受限 AST + 宿主函数（`env` / `platform` / `base_url` 等）；原样保留 AST 以支持回写。
- [ ] 惰性配置解析：`raw config → 依赖就绪后 resolved config`；依赖替换时重解析（对齐 dsh #15）。
- [ ] volatile 更新路径：仅 volatile 字段变化时不 remount，提交引用并发出 `loader/volatile-update`（对齐 dsh #22）。
- [ ] Entry 树：id / name / config / group / disabled / inject / isolate / intercept / 未知字段保留。
- [ ] group 嵌套子树；include 文件挂载与 subtree 生命周期。
- [ ] Patch：按顺序应用、`insert` 边插入边索引、id 覆盖、不匹配告警跳过；profile 多层 patch 叠加。
- [ ] 配置热重读：文件变更触发差异比较与最小化重挂载。
- [ ] Loader 观察：entry 初始化/状态/错误可查询。

**交付物**
- `crates/cordis-loader`
- `crates/cordis-core::schema` 与表达式模块
- 配置与 loader 行为测试

**退出条件**
- 一份包含 group / include / patch / isolate / 表达式的示例配置可正确装配。
- volatile 与惰性解析用例通过。

**Kill criteria**
- 若受限表达式无法覆盖 dsh 配置的绝大多数场景，评估「兼容转换器」或「可选内嵌 JS 仅用于表达式」两个方案，二选一，不中途混用。

## 5. M3 · 核心插件 + HMR + CLI

**目标**：把 dsh 的内置插件集合补齐，形成可用运行时。

**工作项**
- [ ] `group`、`include`、`timer`、`logger-console` 插件。
- [ ] `hmr`：文件监听 + debounce + 依赖分类 + 受影响 entry 重载；失败回滚。
- [ ] Logger / exporter：结构化日志导出与释放。
- [ ] CLI：配置入口、plugins 目录、优雅退出（SIGINT/SIGTERM）。
- [ ] `--dump-config` 等价物：不启动树地组合并输出生效配置。
- [ ] 一份示例 profile 与端到端 smoke 测试。

**交付物**
- `plugins/*`
- `crates/cordis-cli`
- 示例 profile 与 smoke 测试

**退出条件**
- 示例 profile 启动成功，修改配置后只有受影响 entry 重载。
- 退出时所有 disposer 完成，无悬挂任务。

## 6. M4 · 动态插件后端（可选）

**目标**：验证「运行期加载插件」能力，但保持与内核解耦。

**前置**：M0 已确认存在第三方/动态插件需求；否则本里程碑保持关闭。

**工作项**
- [ ] `PluginLoader` trait 与内核对动态后端的抽象接口。
- [ ] wasm 后端 spike：WIT world 定义（service/event/effect/config/log）、wasmtime 宿主、guest SDK。
- [ ] 验证插件：加载、提供服务、消费服务、监听事件、注册 effect、卸载清理、配置更新。
- [ ] 版本/兼容策略：WIT world 演进规则与兼容测试。
- [ ] （按需）cdylib 后端：句柄 + vtable ABI、对象表、追加式布局、ABI 版本校验。

**交付物**
- `crates/cordis-wasm`（+ `cordis-cdylib` 可选）
- 动态插件示例与测试

**退出条件**
- 动态插件可完成「加载 → 激活 → 配置更新 → 卸载」全流程且不泄漏资源。
- 内核代码零特化：移除动态后端时内核仍可编译运行。

**Kill criteria**
- wasm/wasmtime 引入的成本（体积、构建链、调试体验）超过收益时，停止并记录结论，不继续扩面。

## 7. M5 · dsh 集成 spike

**目标**：验证这套 Rust 内核能承接 dsh 的关键模型。

**工作项**
- [ ] preset 模型：角色/工具面/权限作为 loader/profile 层的组合（不进内核概念）。
- [ ] profile 分层：bundle patch + user patch 叠加行为与 dsh 一致。
- [ ] 最小 dsh 场景跑通：一个角色 preset 装配工具服务、接收事件、产出结果。
- [ ] 语义对比报告：与 dsh TS 版在关键用例上的行为差异清单。

**交付物**
- 集成示例与差异报告

**退出条件**
- 端到端链路可运行；差异清单中不存在「未解释」的行为不一致。

## 8. 能力 → 里程碑映射

| 核心能力 | 里程碑 |
| --- | --- |
| Context 树 / isolate / intercept | M1 |
| 依赖注入与收敛 | M1 |
| Fiber 生命周期 | M1 |
| 可逆 Effect（generation / 重入） | M1 |
| 事件五种派发 + 过滤 | M1 |
| 配置 schema / 表达式 / 惰性 / volatile | M2 |
| Loader entry 树 / group / include / patch | M2 |
| timer / logger / include / group 插件 | M3 |
| HMR | M3 |
| CLI / dump-config | M3 |
| 动态插件（wasm / cdylib） | M4 |
| preset / profile 分层 | M5 |

## 9. 风险与缓解

| 风险 | 影响 | 缓解 |
| --- | --- | --- |
| 表达式语法与 dsh `!!js` 不兼容 | 现有 profile 无法复用 | M0 定方案；必要时提供转换器 |
| Schemastery 语义对齐不全 | 配置行为偏差 | parity 条目逐项测试；volatile/默认值单独用例 |
| 生命周期重入遗漏 | 清理泄漏/挂起 | 直接移植 dsh #6 场景为测试 |
| 动态 ABI 演进失控 | 旧插件失效 | WIT 版本策略；cdylib 追加式布局纪律 |
| 范围蔓延（提前做动态/并行） | 内核复杂度失控 | 严格执行 kill criteria 与里程碑门禁 |

## 10. 当前状态与下一步

- [x] 技术方案 v0.1 完成（`docs/technical-design.md`）
- [x] Roadmap v0.1 完成（本文件）
- [ ] M0 开工：产出 `docs/parity.md` 与 `docs/test-baseline.md`
- 未决事项：表达式方案、preset 归属确认、Tier 2 是否保留（M0 结束前定）
