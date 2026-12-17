# cordis-rs Roadmap

> 状态：草案 v0.2 · 2026-12-17
> 配套文档：[technical-design.md](technical-design.md) · [plugin-distribution.md](plugin-distribution.md)
> v0.2 修订：插件分发/市场从「动态后端的附属能力」提升为独立里程碑；M4/M5 从可选项改为候选主路径（待最终选型确认）。

## 0. 路线原则

1. **插件框架价值 = 容易使用**：插件易写不是瓶颈（AI + 流水线），**安装/升级/治理/分发**才是衡量标准。
2. **确定性语义第一**：单线程逻辑内核，不引入强制并发约束；并发靠多 Runtime/多实例。
3. **对象能力不能丢**：Tier 1 插件必须能零序列化传递服务对象与回调。
4. **动态插件统一格式**：候选主路径为 Wasm Component（WIT 契约 + 单文件跨平台产物 + wasmtime 加载）；宿主固定 Rust（D12）。
5. **dsh 踩过的坑直接进设计**：生命周期重入（#6）、惰性配置（#15）、volatile（#22）是 M1/M2 的验收项。
6. **每阶段有 kill criteria**：前提不成立就停，不硬推。

## 1. 里程碑总览

| 里程碑 | 内容 | 粗估 | 依赖 | 退出条件 |
| --- | --- | --- | --- | --- |
| M0 | Parity Ledger 能力账本 | 1–2 天 | — | `docs/parity.md` 完成，全部条目有归类与测试映射 |
| M1 | 内核：Context / Service / Event / Fiber / Effect + 单线程 runtime | 2–3 周 | M0 | 内核测试全绿；关键生命周期用例与 dsh 行为一致 |
| M2 | 配置系统 + Loader | 2–3 周 | M1 | 配置 schema/惰性/volatile 与 entry 树/patch 行为通过验收 |
| M3 | 核心插件 + HMR + CLI | 2 周 | M2 | 一份真实 profile 可启动、可热重读；`--dump-config` 可用 |
| M4 | Wasm Component 插件运行时 | 2 周 | M3 | 插件可加载/提供服务/消费服务/事件/effect/卸载/热换；权限与限额生效 |
| M5 | 插件分发与市场链路 | 2 周 | M4 | `plugin add/upgrade/remove` 闭环；OCI 发布、签名校验、lockfile、权限授权可用 |
| M6 | dsh 集成 spike | 1–2 周 | M2/M3 | preset/agent 模型接入，端到端链路可跑 |

> 粗估以一名熟悉 Rust 异步与系统设计的工程师计；未含需求澄清与返工。
> **M4/M5 仅在确认需要「运行期装插件 / 插件市场」时执行**；若只做内置静态插件，可直接进入 M6。

## 2. M0 · Parity Ledger（能力账本）

**目标**：把「核心能力」从口头清单变成可验收条目，避免边写边猜。

**工作项**
- [ ] 通读 `deepseek-harness/vendor/{cordis,loader,include,hmr,group,timer,logger-console}` 源码与 `vendor/README.md` 的 22 条本地补丁。
- [ ] 逐条登记：能力 / dsh 行为描述 / 来源文件与测试 / Rust 处置（必须 / 可改形态 / 不适用 / 不要）/ 对应里程碑。
- [ ] 把所有涉及生命周期、effect、配置热更新的 dsh 测试用例列入「行为基线」清单。
- [x] 标出开放问题（表达式、preset 归属、动态插件、宿主语言）——四条均已定：D9 / D10 / 按 M4-M5 门槛（D11）/ D12。
- [ ] 定义最小 Embedding 契约：Rust 库 API 最小集 + 引擎协议命令/事件 + Host Ports 列表（见 [embedding-compatibility.md](embedding-compatibility.md)）。

**交付物**
- `docs/parity.md`
- `docs/test-baseline.md`（待移植的 dsh 行为用例清单）

**退出条件**
- 每个条目都有明确处置，不存在「待定」。
- 至少确认四个关键决策：表达式（D9：不做）、preset 归属（D10：loader / profile 层）、动态插件/市场（按 M4/M5 门槛，D11）、宿主语言/插件格式（Rust，D12）。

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
- [ ] Host Ports 骨架：LlmProvider / Storage / Workspace / ToolExecutor / ApprovalPolicy / Secrets / Telemetry 的 trait 与默认本机实现。
- [ ] 引擎协议 facade 最小版：HTTP+WS 的 session.prompt / watch / approve 与结构化事件（供 Web/移动外壳）。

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
- [x] 表达式：**不做**（D9，2026-12-17 人签认）；配置只放静态值，环境值走 Host 服务，条件装载走 profile 组合。
- [ ] 惰性配置解析：`raw config → 依赖就绪后 resolved config`；依赖替换时重解析（对齐 dsh #15）。
- [ ] volatile 更新路径：仅 volatile 字段变化时不 remount，提交引用并发出 `loader/volatile-update`（对齐 dsh #22）。
- [ ] Entry 树：id / name / config / group / disabled / inject / isolate / intercept / 未知字段保留。
- [ ] group 嵌套子树；include 文件挂载与 subtree 生命周期。
- [ ] Patch：按顺序应用、`insert` 边插入边索引、id 覆盖、不匹配告警跳过；profile 多层 patch 叠加。
- [ ] 配置热重读：文件变更触发差异比较与最小化重挂载。
- [ ] Loader 观察：entry 初始化/状态/错误可查询。

**交付物**
- `crates/cordis-loader`
- `crates/cordis-core::schema`（无表达式模块，D9）
- 配置与 loader 行为测试

**退出条件**
- 一份包含 group / include / patch / isolate 的示例配置可正确装配。
- volatile 与惰性解析用例通过。

**Kill criteria**
- （原表达式 kill criteria 已随 D9 失效）改为：若 profile 静态展开后配置行不可维护，评估构建期生成器 —— 放工具链，不把条件逻辑搬回内核。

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

## 6. M4 · Wasm Component 插件运行时

**目标**：让宿主可以在不重编自身的前提下，运行类型化、受限的第三方插件。

**工作项**
- [ ] 定义宿主插件契约（WIT world）：插件生命周期（init/configure/start/stop）、service 提供/获取、event 订阅/派发、effect/disposer、logger、timer；对象能力用 `resource` 表达。
- [ ] 宿主侧 wasmtime 集成：`Engine`/`Component::from_file`、`Linker`、`bindgen!` 类型化绑定、每实例 `Store`。
- [ ] 权限与限额：按 manifest 注入 imports/WASI 能力；fuel/epoch、内存上限；缺失 import 在实例化前拒绝。
- [ ] 插件 SDK（guest crate）：`wit-bindgen` 封装 + 常用 helper（自动 effect 登记、配置解析）。
- [ ] 事件/回调方向：宿主事件 -> 插件回调、插件事件 -> 宿主总线的桥接。
- [ ] Effect 语义映射：插件注册的清理回调在卸载时按序执行；插件 panic/陷阱转 fiber 失败。
- [ ] 热换与回滚：新 component 实例化成功后再切换；失败保留旧实例。
- [ ] API 版本校验：manifest `api` 范围与宿主 WIT 版本比对。

**交付物**
- `crates/cordis-wasm`（宿主侧）与 `cordis-plugin-sdk`（guest 侧）
- 示例插件 + 集成测试（加载/服务/事件/effect/卸载/热换）

**退出条件**
- 动态插件可完成「加载 → 激活 → 提供服务/消费服务 → 事件 → 卸载清理」全流程且不泄漏资源。
- 缺失接口、版本不兼容、超限、panic 均被明确拦截并给出可读错误。
- 内核零特化：移除动态后端时内核仍可编译运行。

**Kill criteria**
- 若 WIT 契约无法表达核心服务/effect 语义，或资源开销不可接受，回退为「仅原生插件」或评估子进程 RPC 方案并记录结论。

## 7. M5 · 插件分发与市场链路

**目标**：让使用插件像 `dsh plugin add` 一样，一句命令完成安装/升级/回滚。

**工作项**
- [ ] Manifest 规范：name / version / runtime / api / entry / capabilities / config_schema / digest / signature。
- [ ] 发布侧：`cordis plugin publish` / CI 脚本，调用 `wkg` 或 OCI 客户端把 `.wasm` 推送到 OCI registry（GHCR 等）。
- [ ] 安装侧 CLI：`plugin add / remove / upgrade / list / enable / disable / doctor`。
- [ ] 本地 store + `cordis.lock`：版本、来源、digest、api、capabilities。
- [ ] 校验链：sha256 + 签名（cosign/sigstore）+ 组件接口检查（exports/imports）+ API 兼容范围。
- [ ] 权限：manifest 请求 → 用户授权（`grants.json`）→ 实例化时最小授权；升级新增权限重新确认。
- [ ] 升级/回滚：版本并存目录、切换指针、失败回滚；可选预编译缓存（`.cwasm`）。
- [ ] 市场索引最小实现：搜索/元数据/版本列表（可为静态 JSON 或轻量服务）。
- [ ] 离线/内网：本地文件安装、私有 registry、vendored 包。

**交付物**
- `cordis-cli` 插件管理子命令
- `docs/plugin-distribution.md`
- 发布到 GHCR 的示例插件 + 安装/升级/回滚端到端测试

**退出条件**
- `cordis plugin add <name>@<ver>` 一条命令完成拉取、校验、安装、启用。
- 签名错误、digest 不符、接口不兼容、缺权限均能清晰失败。
- `upgrade` 后可回滚；`remove` 清理干净。

**Kill criteria**
- 若市场/第三方分发不是实际需求，仅保留本地文件安装，停止建设索引与治理层。

## 8. M6 · dsh 集成 spike

**目标**：验证这套 Rust 内核能承接 dsh 的关键模型。

**工作项**
- [ ] preset 模型：角色/工具面/权限作为 loader/profile 层的组合（D10 已定：不进内核概念）。
- [ ] profile 分层：bundle patch + user patch 叠加行为与 dsh 一致。
- [ ] 最小 dsh 场景跑通：一个角色 preset 装配工具服务、接收事件、产出结果。
- [ ] 语义对比报告：与 dsh TS 版在关键用例上的行为差异清单。

**交付物**
- 集成示例与差异报告

**退出条件**
- 端到端链路可运行；差异清单中不存在「未解释」的行为不一致。

## 9. 能力 → 里程碑映射

| 核心能力 | 里程碑 |
| --- | --- |
| Context 树 / isolate / intercept | M1 |
| 依赖注入与收敛 | M1 |
| Fiber 生命周期 | M1 |
| 可逆 Effect（generation / 重入） | M1 |
| 事件五种派发 + 过滤 | M1 |
| 配置 schema / 惰性 / volatile（不做表达式，D9） | M2 |
| Loader entry 树 / group / include / patch | M2 |
| timer / logger / include / group 插件 | M3 |
| HMR | M3 |
| CLI / dump-config | M3 |
| Wasm Component 插件运行时（WIT/wasmtime/权限/热换） | M4 |
| 插件 manifest / OCI 发布 / 命令安装 / lockfile / 升级回滚 | M5 |
| preset / profile 分层 | M6 |

## 10. 风险与缓解

| 风险 | 影响 | 缓解 |
| --- | --- | --- |
| 表达式：已定不做（D9） | dsh 现有 profile 不能原样复用，要重写 | 接受重写；环境值改走 Host 服务 / 默认值，条件装载改走 profile 组合 |
| Schemastery 语义对齐不全 | 配置行为偏差 | parity 条目逐项测试；volatile/默认值单独用例 |
| 生命周期重入遗漏 | 清理泄漏/挂起 | 直接移植 dsh #6 场景为测试 |
| WIT 契约覆盖不了对象/Effect 语义 | 动态插件能力受限 | M4 spike 先验；必要时补 resource/回调协议或回退子进程 |
| 市场治理过度设计 | 拖慢核心 | M5 以 `add/upgrade/remove` 闭环为准，索引先静态 JSON |
| 宿主语言（已定，D12） | 不再有摇摆 | Rust 内核 + wasmtime；Go 路线不在范围内 |
| 范围蔓延 | 内核复杂度失控 | 严格执行 kill criteria 与里程碑门禁 |

## 11. 当前状态与下一步

- [x] 技术方案 v0.1 完成（`docs/technical-design.md`）
- [x] 插件分发方案 v0.1 完成（`docs/plugin-distribution.md`）
- [x] Roadmap v0.2 完成（本文件）
- [x] M0 完成（2026-12-17）：`docs/parity.md`、`docs/test-baseline.md`、`docs/embedding-contract.md`（issue #1 已关闭）
- M0 的四个关键决策已全部确认（D9–D13）；剩余开放项见 `wiki/decisions.md`（iOS 解释器、是否替换 dsh-go 引擎、旧 JS 插件生态），均不阻塞 M0
