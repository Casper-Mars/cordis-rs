# cordis-rs Roadmap

> 状态：v0.15 · 2026-12-25（**P1 立项（D21，负责人 2026-12-25 拍板）**：dsh 产品层·批次 1「单会话竖切」落本仓库，产品层为单 crate 多模块（`dsh-core`），`sdk-minimal` 39 行验收按拆法（本期 21 行 + timer = 22 行最小 profile，完整 39 行留批次 3 回归）；需求文档 `docs/tech/p1-single-session-requirements-v1.2.md` v1.2，14 个需求单元（一单元一 issue：#88–#101，总览 #86）。§0 / §1 / §8 / §9 / §11 / §12 补记，目标、既有里程碑与内核零特化不变；2026-12-26 补记 #89 / P1-02 的 T1–T8 进展，见 §12 第 37 条；2026-12-28 补记 #90 / P1-03 的 T1–T9 进展，见 §12 第 38 条）
> 前版状态：v0.14 · 2026-12-24（**M5 已完成（2026-12-24）**：T1–T10 十张卡全部合入项目分支 `feature/cordis-rs-4`（末张 = T9 vendored 来源，PR #76，merge `1e9e344`）—— 里程碑 M5 收口；§1 / §7 / §11 / §12 补记，目标、边界、既有 AC 与读数不变）
> 前版状态：v0.13 · 2026-12-24（M5 进展同步（已被 v0.14 的收口取代）：T1 / T2 / T3 / T4 / T5 / T7 / T8 / T10 与 T6 `doctor`（PR #75）已合入项目分支 `feature/cordis-rs-4`，T9 vendored 当时已交 PR #76、合入见 v0.14；§7 / §11 / §12 补记，目标与边界不变）
> v0.12 · 2026-12-23（**可选 B 升为目标 = 里程碑 M5**（D19，负责人 2026-12-23 指示）：插件分发与市场链路（issue #6）从「可选 B · 非目标」升为本项目目标、编号 M5，依赖 M4（已完成）；安装侧 CLI 落本仓库、命令名 `rscordis`；验收含真实 GHCR 推送；§0 / §1 / §7 / §8 / §9 / §11 / §12 v0.12 补记，dsh 产品层边界与内核零特化不变）
> 上一版：v0.11 · 2026-12-23（K-2 首轮复核已签（负责人 2026-12-23，原文「没问题啊，这点代价比 node 技术栈要好吧」）：**可接受（未触发）**；**M4 已完成（2026-12-23）**——实现与三条退出条件已具备（T10 收尾；T12 补齐 `max_instances` 上限判定与 `auto_tick` ticker 线程）、T11 资源实测与 K-2 复核材料已交并已签（`docs/tech/m4-resource-measurement.md` §7 七行签字栏，2026-12-23）；第 8 项超接受线是已知（线低于平台裸线程地板 40–60 ms，线不改、不重复触发 K-2）；§6 / §7 / §11 / §12 v0.11 补记，边界与里程碑不变）
> v0.10 · 2026-12-23（M4 的 T12 两个实现缺口：`max_instances` 上限判定已实现（§7.6）、`auto_tick = Some(interval)` 的 epoch ticker 线程已接线（§2.6 / §9.5 第 8 项）并重测第 8 项 —— 线程线过、CPU 60–70 ms 越 10 ms 接受线与 50 ms 触发线；K-2 首轮结论从「未触发（可接受）」改为「待负责人判是否可接受」（未签之前记「待签 / 未结案」，不按可接受结案）；§6 / §11 / §12 v0.10 补记，**M4 仍未签、仍不写「已完成」**，边界与里程碑不变）
> v0.9 · 2026-12-23（M4 的 T11 交付：`docs/tech/m4-resource-measurement.md` 九项实测表 + K-2 首轮复核材料**已交、等负责人签字**；§6 / §7 / §11 的 T11 状态从「待补」改成「已交、签字未落」，§11 加一行，§12 v0.9 补记；**M4 仍不写「已完成」**，边界与里程碑不变）
> v0.8 · 2026-12-23（M4 的 T10 收尾：§6 勾选八条工作项与三条退出条件的达成状态、§11 记一行（口径：**实现与三条退出条件已具备；T11 资源实测与 K-2 复核材料待补、签字未落**）、§12 v0.8 补记；边界与里程碑不变）
> v0.7 · 2026-12-22（可选扩展 A 升为里程碑 M4：§0 补 M4 的目标、§1 里程碑表、§6 标题与触发条件、§9 映射、§11 当前状态、§12 补记；可选 B 与 §8 边界不变）
> 配套文档：[technical-design.md](technical-design.md) · [parity.md](parity.md) · [parity-schema.md](parity-schema.md) · [test-baseline.md](test-baseline.md)
> v0.12 修订：**可选 B 升为目标 = 里程碑 M5**（D19，负责人 2026-12-23 指示）：§0 补 M5 目标段、「不是目标」删掉插件市场与分发治理并收窄 CLI / 外壳；§1 里程碑表「可选 B」行改 M5 行、表下注改「触发条件已满足（2026-12-23，D19）」；§7 标题改「M5 · 插件分发与市场链路」、触发条件写「已满足」、删掉「不在本项目目标内」、补 CLI 归属；§8 的 CLI / 外壳行收窄、「插件市场与分发治理（D5）」行改 M5；§9 映射改 M5；§11 加「M5 未开始」；§12 补记；dsh 产品层其余清单与内核零特化不变。
> v0.7 修订：**可选扩展 A 升为目标 = 里程碑 M4**（D18，负责人 2026-12-22 指示，原话见 §12 的 v0.7 补记）；§6 标题去掉旧限定、编号改 M4、触发条件写「已满足」、目标面与 dsh `vendor/` 七个包的关系改准；可选 B 仍不是里程碑，§0 的「不是目标」与 §8 的 dsh 产品层边界不变。
> v0.6 修订：§4 工作项全部勾上（状态见 §11）、交付物补示例装配、两条退出条件各写判据落点；§10 风险表补 YAML 解析器能力与 `ScopeCell` 可变口子两行（设计附录 B8）；§11 把 M2 标为完成并指向 M3。
> v0.5 修订：§4 工作项补 L8 / L10（静态）/ L12 三条并把组合导出单列（与 issue #3 一致）、交付物加 schema 语义对照账本（`docs/parity-schema.md`）、§5 的 group / include 改为「插件包形态」（载体在 M2）、§9 映射表相应拆行、§10 风险表与 §11 状态更新。
> v0.4 修订：§3 工作项与退出条件、§11 当前状态按 2026-12-18 的 M1 实际改写（M1 已完成）；里程碑表与 §0 / §8 边界不变。
> v0.3 修订：项目目标是**用 Rust 重写 dsh 所用的 Cordis V4**（`vendor/cordis` + `vendor/loader` + 自带插件 include / group / timer / hmr / logger-console），**不是重写 dsh**。v0.2 把 dsh 产品层（Host Ports、引擎协议 facade、session/turn、preset/profile、dsh 集成）混进了里程碑，本次全部移出。变更清单见 §12。

## 0 目标与边界

**目标**：`deepseek-harness` 的 `vendor/` 七个包所代表的能力，用 Rust 等价重建 —— 内核（Context / Service / Event / Fiber / Effect / Plugin）、loader（entry 树 / group / include / patch / 配置生命周期 / 热重读）、自带插件（include / group / timer / hmr / logger-console）。验收以 `docs/parity.md` 的 K / L / T / H / O 条目与 `docs/test-baseline.md` 的行为基线为准。

**M4 的目标面（2026-12-22 起，D18）**：Wasm Component 动态插件运行时 —— 让宿主在不重编自身的前提下运行类型化、受限的第三方插件（见 §6）。它**不在 dsh `vendor/` 七个包内**（那七个包里没有 wasm 运行时），因此**没有 dsh 基线**、不挂 parity 条目；验收按 §6 的退出条件与新增用例判。上面那条「vendor 七个包的能力等价」的验收口径不变，两部分各自按各自的判据判。

**M5 的目标面（2026-12-23 起，D19）**：插件分发与市场链路 —— 让插件能被一句命令装进来：manifest 规范、OCI 发布、安装侧 CLI（命令名 `rscordis`，落本仓库）、本地 store + lockfile、校验链、权限、升级回滚、索引、离线 / 内网；验收含真实 GHCR 推送（见 §7）。

**P1 的目标面（2026-12-25 起，D21）**：dsh 产品层第一批「单会话竖切」—— headless 跑通多轮会话（模型 / 工具 / 审批 / JSONL 落盘 / 重启恢复），`session v4` 与 TS 版双向可读；需求文档 `docs/tech/p1-single-session-requirements-v1.2.md`，14 个需求单元（issue #88–#101，总览 #86）。产品层建在 M1–M5 之上、**不改内核既有 API**（内核零特化不变）；代码落**单 crate 多模块**（`dsh-core`）。

**不是目标**（dsh 产品层里 P1 之外的部分；详见 §8）：

- dsh 产品层 P1 之外的其余：T3 交互（goal / plan / schedule / deliverable）、T4 扩展（connector / MCP / LSP / SSH / subagent 后端 / team）、T5 传输（API / Typert / SDK / ACP / Host）、T6 UI、preset / profile 组合（`agent-preset` / `persona` / bundle patch）；
- 宿主能力（Host Ports）：P1 只做最小接缝（LLM / Workspace / ToolExecutor / ApprovalPolicy / Secrets）；Telemetry / Clock 等其余不在 P1；
- 外壳协议与客户端：HTTP+WS 引擎协议 facade、事件投影（PROTO / EVT）、dsh 的 CLI、Web/移动/桌面外壳、dsh Web UI 协议兼容层（cordis 自己的插件管理 CLI `rscordis` 归本仓库、属 M5，不在本清单）；
- dsh 集成与版本对比。

**三条原则**（不变的）：

1. **确定性语义第一**：单线程逻辑内核（current_thread + LocalSet），并发靠多 Runtime / 多实例。
2. **对象能力不能丢**：Tier 1 插件能零序列化传递服务对象与回调。
3. **dsh 踩过的坑直接进设计**：生命周期重入（P8/P2）、惰性配置、volatile 是 M1/M2 的验收项。

## 1 里程碑总览

| 里程碑 | 内容 | 依赖 | 退出条件 |
| --- | --- | --- | --- |
| M0 | Parity Ledger 能力账本 | — | `docs/parity.md` / `docs/test-baseline.md` 完成，全部条目有归类与测试映射 |
| M1 | 内核：Context / Service / Event / Fiber / Effect + 单线程 runtime | M0 | 内核行为测试全绿；T-LIFE 用例与 dsh 一致；hello plugin |
| M2 | 配置系统 + Loader | M1 | 配置 schema / 惰性 / volatile / entry 树 / group / include / patch / 热重读通过验收 |
| M3 | 核心插件 + HMR | M2 | timer / logger-console / hmr 行为与 dsh 一致；组合导出可用 |
| M4 | Wasm Component 动态插件运行时（2026-12-22 升为目标，D18） | M3（已完成） | ① 动态插件走完「加载 → 激活 → 提供/消费服务 → 事件 → 卸载清理」且不泄漏资源；② 缺接口 / 版本不兼容 / 超限 / panic 明确拦截并给可读错误；③ 内核零特化 |
| M5 | 插件分发与市场链路（2026-12-23 升为目标，D19；CLI = `rscordis`，落本仓库；**已完成（2026-12-24）**：T1–T10 十张卡全部合入项目分支 `feature/cordis-rs-4`，末张 = T9 vendored 来源，PR #76 / merge `1e9e344`） | M4（已完成） | ① `plugin add <name>@<ver>` 一条命令完成拉取、校验、安装、启用 —— 已达成（验收 1 / 2 / 3 / 14 / 15 / 16 / 18，判据见 §7）；② 签名错误、digest 不符、接口不兼容、缺权限都清晰失败 —— digest 不符 / 缺接口 / 接口不兼容 / 缺能力已落（验收 4 / 6 / 7 / 8），**签名错误挂起**（验收 5，本期不做，U-M5-02）；③ `upgrade` 后可回滚、`remove` 清理干净 —— 已达成（验收 9 / 10 / 11） |
| P1 | dsh 产品层 · 批次 1：单会话竖切（2026-12-25 立项，D21；需求文档 `docs/tech/p1-single-session-requirements-v1.2.md`；14 个需求单元 #88–#101，总览 #86；crate = `dsh-core` 单 crate 多模块） | M1–M5（已完成） | 需求文档 §7 的 AC-P1-01…08（headless 多轮会话 / 重启恢复 / session v4 双向兼容 / tool-call 序列一致 / 管线语义 / 审批 / 内核零特化 / 最小 profile 可启动）；时间盒 2 周，Kill criteria 见需求文档 §10 |

> M4 的触发条件已满足（2026-12-22，D18）。可选 B 的触发条件已满足（2026-12-23，D19）→ 升为里程碑 **M5**（issue #6）；原注「没有触发条件就不做」不再适用。
> 原 M6「dsh 集成 spike」已**移出目标**（属 dsh 产品层，见 §8）。
> dsh 产品层的工作从 **P 系列**起编号（P1 起），与 M 系列分开，避免与已关闭的 M6「dsh 集成 spike」撞号；P1 立项依据为 2026-12-25 负责人拍板（D21，见 §12 第 31–35 条）。

## 2 M0 · Parity Ledger（已完成）

**目标**：把「核心能力」从口头清单变成可验收条目，避免边写边猜。

- [x] 通读 `vendor/{cordis,loader,include,group,timer,hmr,logger-console}` 源码与 `vendor/README.md` 的本地补丁日志。
- [x] 逐条登记：能力 / dsh 行为描述 / 来源文件与测试 / Rust 处置（必须 / 可改形态 / 不适用 / 不要）/ 对应里程碑。
- [x] 把生命周期、effect、配置热更新的 dsh 测试用例列入「行为基线」清单。
- [x] 标出开放问题；四个关键决策已定：D9 / D10 / D11 / D12（其中 D10 随本次边界调整**移出目标**）。

**交付物**：`docs/parity.md`、`docs/test-baseline.md`。

**退出条件**：每个条目都有明确处置；四个关键决策已确认。**已完成（2026-12-17，issue #1 关闭）**。

## 3 M1 · 内核

**目标**：一个可独立运行、语义正确的 Cordis V4 内核，不包含 loader 与业务插件。

**工作项**（2026-12-18：全部已实现，状态见 §11）
- [x] `cordis-core` 骨架：`Context`、`ServiceRegistry`、`EventBus`、`Fiber`、`Effect`、`ServiceKey`、`Plugin` trait。
- [x] 单线程执行器：tokio current_thread + LocalSet；内部状态 `!Send`（`Rc` + `RefCell`）。
- [x] Context 树：isolate（名字→label）与 intercept（按服务的配置层）语义。
- [x] 服务生命周期：provide / get / 类型化查询 / 动态字符串查询；服务退役触发依赖方收敛。
- [x] DI：`inject` 解析，缺失依赖时 Fiber 保持 Pending；依赖就绪后自动 apply；更新后重算。
- [x] Fiber 状态机：Pending / Loading / Active / Unloading / Failed / Disposed；restart / update / dispose。
- [x] Effect：generation 归属、LIFO 清理、异步清理等待、卸载期拒绝注册、重入语义（对齐 dsh P2）。
- [x] 事件：emit / parallel / serial / bail / waterfall 五种派发 + context filter + 监听归属 fiber。
- [x] 失败隔离：单插件失败不影响其他 Fiber；失败信息可观察。
- [x] 公开 API 的 rustdoc 门禁（K16）。

**已撤出 M1**（v0.2 误列，属 dsh 产品层）：Host Ports 与默认本机实现、引擎协议 facade（session / prompt / cancel / approval / 事件流）。对应 issue #2 的第 10、11 项已删。

**交付物**
- `crates/cordis-core`
- `crates/cordis-runtime`（最小执行器与调度）
- 内核行为测试套件（移植自 dsh 生命周期 / effect 用例）
- 技术方案：`docs/tech/m1-kernel-design-v1.1.md`

**退出条件**（2026-12-18：已全部达成）
- 行为基线中 M1 范围内用例全部通过（T-LIFE-01–11 + S-* + 各模块签名用例；`cargo test --workspace` 全绿，计数见设计文档附录 A）。
- 能写出一个 `hello plugin` 示例：声明依赖、提供服务、监听事件、卸载时清理（已交付）。

**Kill criteria**
- 若单线程 LocalSet 无法承载关键异步场景（如服务内需要并行阻塞调用），评估后引入显式 `spawn_blocking`，而不是把内核改成多线程。

## 4 M2 · 配置系统 + Loader

**目标**：配置与装配语义对齐 dsh 的 loader 行为（对应 parity 的 K10 / K11 / L1–L13，去掉表达式）。

**工作项**（2026-12-19：全部已实现，状态见 §11）
- [x] `Config` derive / schema：默认值、校验、序列化往返、volatile 字段标记（含 `cordis-core-macros` 与 core 的 re-export）。
- [x] 表达式：**不做**（D9，2026-12-17 人签认）；配置只放静态值，环境值走宿主注入，条件装载走 profile 组合。
- [x] 惰性配置解析：`raw config → 依赖就绪后 resolved config`；依赖替换时重解析（K10）。
- [x] volatile 更新路径：仅 volatile 字段变化时不 remount，提交引用并发出 `loader/volatile-update`（K11）。
- [x] Entry 树：id / name / config / group / disabled / inject / isolate / intercept / 未知字段保留（L1、L2、L4）。
- [x] group 嵌套子树；include 文件挂载与 subtree 生命周期（L5、L6）。
- [x] YAML 方言与源码位置：YAML 1.2 core 解析；`!!js` 只识别不求值、按解析错误报（带文件与行列）；两条写回路径的 alias 策略各自对齐（L8）。
- [x] 模块解析与项目 scope：`cordis:` 内置名、按项目 scope 缓存解析、找不到报在 name 位置（L10 的静态部分）。
- [x] Patch：按顺序应用、`insert` 边插入边索引、id 覆盖、不匹配告警跳过（L7）。
- [x] commit 回写与 schema simplify：运行时 config 反序列化成可写形状、volatile 引用落成普通值（L12）。
- [x] 配置热重读：文件变更触发差异比较与最小化重挂载（L3）。
- [x] Loader 观察：entry 初始化 / 状态 / 错误可查询；含 L11 的 8 分支自 dispose 判定（把 `disabled` 写回）。
- [x] Patch 组合算法导出：`applyEntryPatches` 等价物（带 `PatchResult`），与 L7 同一份实现（L13 的算法部分，不做 CLI）；「不启动树输出生效配置」的库级导出在 M3。

**交付物**（2026-12-19：已在仓库）
- `crates/cordis-loader`
- `crates/cordis-core::schema`（无表达式模块，D9）
- 配置与 loader 行为测试（`docs/test-baseline.md` §2 / §3 逐组列落点）
- schema 语义对照账本（`docs/parity-schema.md`；起头版先行、M2 期间边做边补）
- 示例装配 fixture + 一次性装配用例（`crates/cordis-runtime/tests/e2e.rs` + `tests/fixtures/m2-e2e/`；lib 内，不引 CLI，见 D14）

**退出条件**（2026-12-19：两条都已达成，判据组见 `docs/test-baseline.md` §3.9）
- 一份包含 group / include / patch / isolate 的示例配置可正确装配 —— 判据：`crates/cordis-runtime/tests/e2e.rs`（fixture 含 `cordis:include` 行 + `group: true` 子树 + 两条 patch 覆盖 + `isolate` 行 + `disabled` 行）。
- volatile 与惰性解析用例通过 —— 判据组：T-VOL-01–10、T-DIFF-01–11、T-LV 的 Rust 映射组（§2.3）、两段式 `config_access_*`、T-RELOAD-01–06；由 `cargo test --workspace` 全绿守。

**Kill criteria**
- （原表达式 kill criteria 已随 D9 失效）改为：若 profile 静态展开后配置行不可维护，评估构建期生成器 —— 放工具链，不把条件逻辑搬回内核。

## 5 M3 · 核心插件 + HMR

**目标**：把 dsh `vendor/` 里的自带插件补齐，形成语义完整的 cordis-v4。

**工作项**
- [x] `group`、`include` 的**插件包形态**：语义载体已在 M2 落地为 `cordis:group` / `cordis:include`，M3 只做可独立发布的插件 crate（不再重写语义）。
- [x] `timer`：timeout / interval / debounce / throttle 与释放后惰性（T1、T2）。
- [x] `logger-console` 的 ConsoleExporter（O1）；logger 服务的 exporter 注册与级别过滤（K13）。
- [x] `hmr`：文件监听 + debounce + 依赖分类 + 受影响 entry 重载；失败回滚（H1–H3）。
- [x] 组合导出：不启动树地输出生效配置（L13 的库级等价物；**不做 CLI**，那是 dsh 产品层）。M2 已交组合算法 `apply_entry_patches`（与 L7 同一份实现），这里只补库级出口。
- [x] 库内 smoke：一份装配（group / include / patch / timer / hmr）能起、能热重读。

**状态（2026-12-21，T8 收尾）**：上面**六条工作项**（与方案 §2.1 的六条一一对应）全部已落 —— 五个插件包在 `crates/cordis-plugin-{group,include,timer,logger-console,hmr}`；库级组合导出 `cordis_loader::compose::compose_entry`（API-27）；库内 smoke 在 `crates/cordis-runtime/tests/m3_smoke.rs`（AC-01 / AC-14 / AC-15：五行按名字起树 → 热重载一次只动一行 → 关停全清）；行为项门禁 `scripts/check-parity-items.sh` 已接进 CI 的 `lint` job（本期 42 条编号 / 缺项 0）。**这六条不含 runtime 的默认驱动**：`TokioTimerDriver` / `StdWatchDriver`（+ `notify`）是 T7 的活，已随 PR #40 合入（`c883e56`）；smoke 与门禁仍按手控驱动 `ManualClock` / `ManualWatchDriver` 判（真驱动面的用例另在 `crates/cordis-runtime/tests/{timer_driver,watch_driver}.rs`，见 `wiki/modules/plugins.md` 与 `docs/test-baseline.md` §4.9 / §4.10）。

**已撤出 M3**（v0.2 误列，属 dsh 产品层）：`cordis-cli` 与命令行入口、`--dump-config` CLI、示例 profile（原样来自 dsh 的 profile）。

**交付物**
- `crates/cordis-plugin-{group,include,timer,logger-console,hmr}`（issue 原文的 `plugins/*` 即这五个包）
- 插件行为测试与库内 smoke

**退出条件**
- timer / logger-console / hmr 的行为用例与 dsh 一致。
- 装配改动后只有受影响 entry 重载；退出时所有 disposer 完成，无悬挂任务。

## 6 M4 · Wasm Component 动态插件运行时

**目标**：让宿主可以在不重编自身的前提下，运行类型化、受限的第三方插件 —— 这是「Node 动态 import」在 Rust 侧的候选答案（D3 / D4）。**M4 的目标面独立于 dsh `vendor/` 七个包**：那七个包里没有 wasm 运行时，所以 M4 没有 dsh 基线、不挂 parity 条目，验收按下面的退出条件与新增用例判。

**触发条件**：已满足（2026-12-22，D18，见 §12 的 v0.7 补记）。原条件是「确认需要『运行期装第三方插件』」。

**内容**：WIT 契约 + wasmtime 宿主 + guest SDK + 权限/限额 + 热换回滚 + API 版本校验；内核零特化（移除后端仍可编译）。

**交付物**：`crates/cordis-wasm`、`cordis-plugin-sdk`、示例插件与集成测试。

**退出条件**（issue #5 的三条）：① 动态插件走完「加载 → 激活 → 提供/消费服务 → 事件 → 卸载清理」且不泄漏资源；② 缺接口 / 版本不兼容 / 超限 / panic 明确拦截并给可读错误；③ 内核零特化（移除动态后端仍可编译运行）。

**工作项状态（2026-12-23，M4 收尾；八条工作项对齐 M4 方案 v1.1 §2.1）**：

- [x] 1 宿主与插件的契约（生命周期 / 服务提供与获取 / 事件订阅与派发 / 清理 / 日志 / 定时器）—— `crates/cordis-wasm/wit/cordis-plugin.wit` + `crates/cordis-wasm/src/{contract,service,timer,event,dynamic}.rs` + `guest/cordis-plugin-sdk/`（W-M4-01–05、W-12、W-13）。
- [x] 2 宿主侧装载与实例隔离 —— `crates/cordis-wasm/src/{host,engine,resolver,factory,adapter}.rs`（W-M4-01）。
- [x] 3 权限与限额、清单缺接口加载前拒 —— `crates/cordis-wasm/src/{manifest,limits,validate,capability,fault}.rs`（W-M4-06、W-M4-07）。
- [x] 4 插件开发包 —— `guest/cordis-plugin-sdk`（四阶段 `Plugin` / `Ctx` / `effect` / `on` / `timer` / `Config` / `export_plugin!`）（W-M4-10）。
- [x] 5 事件与回调双向桥接 —— `crates/cordis-wasm/src/event.rs`（W-M4-03）。
- [x] 6 清理语义与故障隔离 —— `crates/cordis-wasm/src/{adapter,fault}.rs`（W-M4-04 / W-M4-05 / W-M4-07）。
- [x] 7 热换与回滚 —— `cordis_wasm::reload_entry_with_rollback` 复用 loader 的 `reload_entry` / `reload_entry_with` / `Entry::current_factory`（W-M4-08a · b）。
- [x] 8 版本校验 —— `crates/cordis-wasm/src/manifest.rs` 的 semver 范围 + 契约版本 `CONTRACT_VERSION`（W-M4-06b）。

**退出条件状态（2026-12-23 全部达成；判据见本文档 §3.1 的口径，M4 的判据落点是下面这几条）**：

- [x] ① 动态插件走完「加载 → 激活 → 提供/消费服务 → 事件 → 卸载清理」且不泄漏资源 —— W-M4-01–05、W-M4-02、W-M4-13（判据：`cargo test -p cordis-wasm` 的 `crates/cordis-wasm/tests/{adapter,services,dynamic,events,timers}.rs`；卸载残留 0 见 `w_m4_05_unloading_leaves_no_kernel_registrations_and_releases_the_instance`）。
- [x] ② 缺接口 / 版本不兼容 / 超限 / panic 明确拦截并给可读错误 —— W-M4-06a–d、W-M4-07（`crates/cordis-wasm/tests/failures.rs`；四类失败后宿主仍可装载 / 卸载）。
- [x] ③ 内核零特化（移除动态后端仍可编译运行）—— W-M4-09 / AC-09：`bash scripts/check-ac09-kernel-zero-specialization.sh`（移掉 `cordis-wasm` 后 `cordis-core` / `cordis-loader` 的构建与既有测试仍绿；`cargo tree -p cordis-core` 无 wasmtime）。
- [x] 语义对拍：W-01–W-17 十七行全部有具名用例（缺项 0）—— `bash scripts/check-wasm-parity-items.sh`；W-M4-11 的 14 条原生 / 动态对拍用例在 `crates/cordis-wasm/tests/parity.rs`。
- [x] 第一个使用场景照 §9.3 九步走通（含热换那一幕）—— `crates/cordis-runtime/examples/wasm_host.rs` + `crates/cordis-runtime/tests/wasm_smoke.rs`（终端出现 `helloworld`；第 9 步计数为 0）。
- [x] 候选 A（Kill criteria）复核：K-1 / K-3 判据表见 M4 方案 v1.1 §11.3；本里程碑没有触发 K-1 / K-3（W 表里 W-01 / W-04 / W-05 / W-06 / W-10 / W-15 六条核心行没有「不可表达」；内核只加了加性面）。

**剩余项已签（2026-12-23）—— K-2 首轮复核已签：可接受（未触发）；M4 已完成（2026-12-23）**：资源实测九项 + 首轮 K-2 复核材料已交并已签 —— `docs/tech/m4-resource-measurement.md`（2026-12-23：九项两轮实测 + 轮 3 / 轮 4 复核、逐项过 / 超判定、未执行项；**§7 七行签字栏已填，签字日期 2026-12-23**：接受线与「建议触发复核线」按 §9.5 两列建议值采纳，本轮 K-2 结论 = **可接受（未触发）**（负责人 2026-12-23，原文「没问题啊，这点代价比 node 技术栈要好吧」），第 3 项超线按 §2 注 2 的下一步即可（不要求先 strip），第 8 项 **可接受（不触发）**，`max_instances` = 接受 64，`MAX_EVENT_DRAIN` = 接受 64；可复跑程序 `scripts/measure-resources.sh`）；**T12 补齐两处实现缺口并重测第 8 项**：`max_instances` 上限判定已实现（`crates/cordis-wasm/src/adapter.rs`，§7.6；阈值已签 = 64）、`auto_tick = Some(interval)` 的 epoch ticker 线程已接线（`crates/cordis-wasm/src/host.rs`，§2.6 / §9.5 第 8 项），第 8 项读数 = `None` 线程 1 / CPU 0.0 ms（不变）、`Some(5ms)` 线程 2 / CPU 60–70 ms —— **线程线过、CPU 越 10 ms 接受线与 50 ms 触发线**（`docs/test-baseline.md` §4.20）；按 §11.3 的 K-2 判据，越触发复核线只是触发条件的一半，**负责人 2026-12-23 已判「可接受」⇒ 本轮 K-2 记「已签：可接受（未触发）」，不触发复核**。**已知**：第 8 项超接受线（≤ 10 ms）是因为该线低于平台裸线程地板（40–60 ms）—— **线不改**，后续复测仍会显示超接受线，但**不重复触发 K-2**（见 `docs/tech/m4-resource-measurement.md` §7 的已知说明）。M4 的状态一律写「**已完成（2026-12-23）**（K-2 首轮复核已签（2026-12-23）：可接受（未触发）；实现与三条退出条件已具备（2026-12-23，T10；T12 补齐 `max_instances` 上限判定与 `auto_tick` ticker 线程）；T11 资源实测与 K-2 复核材料已交并已签）」。

**Kill criteria**：WIT 契约表达不了核心服务 / effect 语义，或资源开销不可接受 → 回退「仅原生插件」，或评估子进程 RPC 并记录结论（K-1 / K-2 / K-3 的判定表见 M4 方案 v1.1 §11.3；K-2 的资源实测与首轮复核材料已交（`docs/tech/m4-resource-measurement.md`，2026-12-23），**负责人已签（2026-12-23，可接受（未触发））**；K-1 / K-3 未触发）。

## 7 M5 · 插件分发与市场链路

**触发条件**：已满足（2026-12-23，D19）—— 原条件「确认需要插件市场，且 M4 已可用」：M4 已完成（2026-12-23），「确认需要插件市场」由负责人 2026-12-23 指示视为满足。CLI 归属：cordis 自己的插件管理 CLI 落本仓库、命令名 `rscordis`；dsh 的 CLI 归 dsh 仓库（负责人 2026-12-23 原话「dsh的cli是dsh的，cordis也可以有自己的cli啊，叫rscordis」）。方案见 [plugin-distribution.md](plugin-distribution.md)（M5 的现行口径：home 布局 / 包格式与载荷摘要 / 命令面与退出码 / 索引 / 发布侧）与 [docs/tech/m5-plugin-distribution-design-v1.2.md](tech/m5-plugin-distribution-design-v1.2.md)（技术方案）。

**当前状态（2026-12-24，v0.14）**：**已完成（2026-12-24）**。**T1–T10 十张卡全部合入项目分支 `feature/cordis-rs-4`**（末张 = **T9** vendored 来源，PR #76，merge `1e9e3442e75a7f2d2a3ba723308c11a9c3d16c22`）—— **T1** store 数据层（`cordis-plugin-store`）/ **T2** 命令面骨架与 `wkg` 适配器 / **T3** 宿主接线（`rscordis` 无子命令起宿主）/ **T4** 本地生命周期（`add` / `remove` / `enable` / `disable` / `list`）/ **T5** 升级与回滚 / **T6** `doctor`（PR #75）/ **T7** registry 来源 / **T8** 索引与检索（`search` / `info` / `index add|remove|list`）/ **T9** vendored 来源（`vendor.lock` + `add --vendor` / `--offline`，PR #76）/ **T10** 发布侧（`pack` / `publish` + 真实 GHCR 端到端）。

**退出条件达成情况（2026-12-24，按 issue #6 三条逐条判；判据落点见 `docs/test-baseline.md` §4.21）**：

- [x] ① `plugin add <name>@<ver>` 一条命令完成拉取、校验、安装、启用 —— 已达成：验收 1（`crates/rscordis/tests/local_install.rs`）/ 2（`crates/rscordis/tests/e2e_ghcr.rs`，`#[ignore]` + `CORDIS_E2E_GHCR=1`）/ 3（确认前不落盘、拒绝与非 TTY）/ 14（离线）/ 15（私有 registry）/ 16（vendored）/ 18（索引 + `search` / `info`）。
- [ ] ② 签名错误、digest 不符、接口不兼容、缺权限都清晰失败 —— **部分达成**：digest 不符（验收 4）/ 缺接口（验收 6）/ 接口不兼容（验收 7）/ 缺能力（验收 8）已落；**签名错误这一条挂起**（验收 5，`docs/test-baseline.md` §4.21 记「挂起」；本期不做签名，U-M5-02，补回形态见 U-M5-08）。
- [x] ③ `upgrade` 后可回滚、`remove` 清理干净 —— 已达成：验收 9（升级到起不来的 v2）/ 10（回滚）/ 11（`remove` 三处清干净）。
- [x] 验收含真实 GHCR 推送（2026-12-23，D19）：`crates/rscordis/tests/e2e_ghcr.rs` → `ghcr_publish_then_clean_home_install_and_host_boot`（真跑一次的读数记在 T10 的任务 PR）。

**内容**：manifest 规范、OCI 发布、安装侧 CLI（`rscordis`）、store + lockfile、校验链、权限、升级回滚、索引、离线 / 内网。

**退出条件**（issue #6 三条）：① `plugin add <name>@<ver>` 一条命令完成拉取、校验、安装、启用；② 签名错误、digest 不符、接口不兼容、缺权限都清晰失败；③ `upgrade` 后可回滚、`remove` 清理干净。

**验收**：含真实 GHCR 推送（2026-12-23，D19）；GHCR 物料另开工单（见 `wiki/decisions.md` D19）。

**Kill criteria**：市场 / 第三方分发不是实际需求 → 只保留本地文件安装，停止建设索引与治理层。

## 8 不在本项目范围（dsh 产品层）

以下能力曾出现在 v0.2 的里程碑 / 契约里（`docs/embedding-contract.md`、`docs/embedding-compatibility.md` 的相应段落已标后置），**不属于「重写 cordis-v4」**，默认不在本仓库承诺（下表三行标的例外按括号注明；P1 的三维边界见 §0 与本段末）：① D5 的插件市场与分发治理一行已按 D19 于 2026-12-23 升为 M5，该行保留在此只为记录原边界与变更点；② CLI / 外壳行按 D19 收窄 —— cordis 自己的插件管理 CLI（`rscordis`）归本仓库、属 M5，dsh 的 CLI 归 dsh 仓库，Web / 移动 / 桌面外壳仍不在范围；③ **dsh 产品层·批次 1「单会话竖切」已按 2026-12-25 的 D21 立项为 P1**（`dsh-core` 单 crate 多模块，建在 M1–M5 之上、不改内核既有 API）——表中 agent 循环 / Host Ports / preset-profile 三行的归属已随之改写）：

| 项 | 为什么不在范围 | 归属 |
| --- | --- | --- |
| agent 循环 / session / prompt / turn / approval / tool | 是 dsh 的产品逻辑，`vendor/cordis` 里没有 | **P1 承接批次 1**（2026-12-25，D21）；后续批次见需求文档 |
| Host Ports（LLM / Storage / Workspace / ToolExecutor / ApprovalPolicy / Secrets / Telemetry / Clock） | 宿主能力注入；cordis 内核是纯逻辑，不认这些概念 | **P1 只做最小接缝**（LLM / Workspace / ToolExecutor / ApprovalPolicy / Secrets）；其余不在 P1 |
| 引擎协议 facade（HTTP+WS、PROTO / EVT、事件投影、断线续传） | 外壳协议；cordis-v4 没有协议概念 | 产品层 |
| preset / profile 组合、bundle patch | dsh 层（`packages/preset` / `packages/bundle`），不在 `vendor/` | 批次 2 再议（不在 P1） |
| dsh 的 CLI 归 dsh 仓库；cordis 自己的插件管理 CLI（`rscordis`）归本仓库、属 M5；Web / 移动 / 桌面外壳不在范围 | 只是内核的宿主形态（CLI 归属按 2026-12-23，D19 收窄） | dsh 仓库（dsh 的 CLI）/ 本仓库 M5（`rscordis`）/ 本仓库 P1（产品层最小 headless driver，属 P1-14） / 各外壳仓库（Web / 移动 / 桌面） |
| dsh Web UI / dsh-go 协议兼容层（D13） | 无协议面，问题不成立 | 不做 |
| 插件市场与分发治理（D5） | 原结论「不是 cordis-v4 的能力」按 2026-12-23 的 D19 变更 —— 已升为里程碑 M5（不再属「不在范围」） | M5 |

边界原则：**内核只认 Cordis 的对象（Context / Service / Event / Fiber / Effect / Plugin / Loader / Entry），不认 dsh 的名词（agent / session / preset / tool / LLM）。**

P1 之后的边界口径（2026-12-25，D21）：dsh 名词只允许出现在**产品层 crate `dsh-core`**（及后续产品层 crate）里；`cordis-core` / `cordis-loader` / `cordis-runtime` 三个内核 crate 的既有 API 不得因产品层需求而改（AC-P1-07 / 不变式 4）。

## 9 能力 → 里程碑映射

| 核心能力 | 里程碑 |
| --- | --- |
| Context 树 / isolate / intercept | M1 |
| 依赖注入与收敛 | M1 |
| Fiber 生命周期 | M1 |
| 可逆 Effect（generation / 重入） | M1 |
| 事件五种派发 + 过滤 | M1 |
| 配置 schema / 惰性 / volatile（不做表达式，D9） | M2 |
| Loader entry 树 / group / include / patch | M2 |
| 组合导出（L13 的算法） | M2 |
| group / include 的载体（`cordis:group` / `cordis:include`） | M2 |
| timer / logger-console 插件 | M3 |
| HMR | M3 |
| Wasm Component 动态插件运行时 | M4 |
| 插件 manifest / OCI 发布 / 安装 / lockfile / 升级回滚 | M5 |
| dsh 产品层 · 批次 1（单会话竖切，14 单元） | P1 |
| ~~preset / profile 分层~~ | **移出**（dsh 产品层；批次 2 再议） |

## 10 风险与缓解

| 风险 | 影响 | 缓解 |
| --- | --- | --- |
| 表达式：已定不做（D9） | dsh 现有 profile 不能原样复用，要重写 | 接受重写；环境值改走宿主注入 / 默认值，条件装载改走 profile 组合 |
| Schemastery 语义对齐不全 | 配置行为偏差 | parity 条目逐项测试；volatile / 默认值单独用例；逐符号对照见 `docs/parity-schema.md`（v0.1 起头，M2 施工时补齐，2026-12-18 负责人定「起头 + 边做边补」） |
| 生命周期重入遗漏 | 清理泄漏 / 挂起 | 直接移植 dsh P2 场景为测试（T-LIFE-01–11） |
| WIT 契约覆盖不了对象 / Effect 语义 | 动态插件能力受限 | M4 的 spike 先验；必要时补 resource / 回调协议或回退子进程 |
| 范围再膨胀 | 里程碑目标被稀释 | 本文件 §0 / §8 是边界；新工作项先过边界，不进里程碑 |
| 宿主语言（已定，D12） | 不再有摇摆 | Rust 内核 + wasmtime；Go 路线不在范围内 |
| YAML 解析器的位置 / alias 能力不满足 L8 | 源码位置或两条写回路径的 alias 策略落不下来 | 判据写进设计 §9.1（四条）+ spike 先行（`yaml-rust2` 0.13.2 过 ①②③，④ 由 loader 自建 emitter 满足）+ 能力断言成用例（S-YML-01–04，`crates/cordis-loader/tests/{yaml,emit}.rs`） |
| `ScopeCell` 给上下文开了可变口子 | 后人不小心把别的节点也改活 | 只挂 entry 节点、整表替换、父链与祖先覆盖链不可变（设计 §5.3 / D-M2-15）；入口只有 `loader/patch-context` 一处，换表对已存在的子上下文立即可见由 `crates/cordis-loader/tests/isolation.rs` 钉住 |
| 多一个传输 crate 的装配点（端口在 `dsh-core`、ureq 实现在 `crates/dsh-transport-ureq`，D22） | 装配层（P1-14 的 driver / 用例）要同时认识端口与实现；两个新成员要进成员表、clippy 集与发布排除 | 端口 / 实现分层（D22）；成员数 / 依赖面 / `CLIPPY_*` 并集由门禁守（成员 15、`check-deps.sh` 第 19 / 20 条）；装配只在组合根一处；两个新 crate 都 `publish = false` |

## 11 当前状态与下一步

- [x] 技术方案 v0.1 完成（`docs/technical-design.md`）；v0.2 已按本次边界调整。
- [x] M0 完成（2026-12-17，issue #1 关闭）：`docs/parity.md`、`docs/test-baseline.md`。
- [x] 路线图 v0.3（本文件）：目标收回到 cordis-v4，里程碑与 issue 重审（§12）。
- [x] 路线图 v0.4（本文件，2026-12-18）：M1 完成状态同步（§3 / §11）；里程碑与边界不变。
- [x] M1（issue #2）：对象模型 / 事件 / 服务表 / 执行器 / hello 示例与全量回归全部实现；技术方案 v1.3 已与实现对齐（`docs/tech/m1-kernel-design-v1.1.md`）。拆解见 `docs/plans/m1-tasks.md` v2。
- [x] M2（issue #3）：配置系统（`Config` derive / schema / 两段式惰性 / volatile 提交）+ `cordis-loader`（entry 树 / group / include / patch / YAML 方言与位置 / 模块解析与 scope / commit 回写 / 热重读 / Loader 观察与 8 分支自 dispose）全部实现；技术方案 v1.0 与实现对齐（`docs/tech/m2-config-loader-design-v1.0.md`）；两个退出条件各有可复现判据（示例装配 `crates/cordis-runtime/tests/e2e.rs`；volatile 与惰性解析用例组见 `docs/test-baseline.md` §3.9），文档同步（附录 B 的 B1–B8、`docs/test-baseline.md` 全表状态、契约 v1.4、`wiki/decisions.md` D17）已同批落盘。
- [x] M3（issue #4）：五条插件包（group / include 薄壳、timer、logger-console、hmr）+ 组合导出的库级出口 + 库内 smoke（`crates/cordis-runtime/tests/m3_smoke.rs`）+ 行为项门禁 `scripts/check-parity-items.sh`（42 条行为项缺项 0，见 `docs/parity.md` §9 / `docs/test-baseline.md` §4.10）+ runtime 的默认驱动 `TokioTimerDriver` / `StdWatchDriver` 与 `notify` 依赖（T7 / API-32，PR #40 已合入 = `c883e56`，真驱动面用例见 `docs/test-baseline.md` §4.9；smoke 与门禁按手控驱动判）。
- [x] M4（issue #5）：Wasm Component 动态插件运行时 —— **已完成（2026-12-23）：K-2 首轮复核已签（2026-12-23）：可接受（未触发）**（实现与三条退出条件已具备（2026-12-23，T10 收尾；T12 补齐 `max_instances` 上限判定与 `auto_tick` ticker 线程）；T11 资源实测与 K-2 复核材料已交并已签（`docs/tech/m4-resource-measurement.md` §7，七行签字栏 2026-12-23））：`crates/cordis-wasm`（宿主侧：契约 / 解析 / 引擎 / 适配器 / 类型化服务 / 动态服务桥 / 事件双向桥 / 四类失败与限额 / 热换回滚 / 实例账本与 `wasm` 服务）+ `guest/` 独立 workspace（`cordis-plugin-sdk` + 19 份组件夹具）+ 语义对拍账本 W-01–W-17（缺项 0，门禁 `scripts/check-wasm-parity-items.sh` 已接 CI）+ AC-09 零特化判据（`scripts/check-ac09-kernel-zero-specialization.sh` 已接 CI）+ §9.3 九步示例宿主与 `wasm_smoke`；§6 的工作项与退出条件已逐条勾选（判据落点见 §6）。测试汇总见 `docs/test-baseline.md` §4.18；**T11 资源实测 + K-2 首轮复核材料已交并已签**（`docs/tech/m4-resource-measurement.md`，2026-12-23）—— 见 §6 的「剩余项已签」与 §12 第 18 / 19 / 21 条。
- [x] M4 资源实测（T11，issue #5）：九项实测表与 K-2 首轮复核材料**已交并已签（2026-12-23）** —— `docs/tech/m4-resource-measurement.md`（2026-12-23；可复跑程序 `scripts/measure-resources.sh`，实测用程序与 guest 在 `scripts/resource-measure/`）；**K-2 首轮复核已签：可接受（未触发）**（负责人 2026-12-23，原文「没问题啊，这点代价比 node 技术栈要好吧」）；**T12 重测第 8 项**（ticker 已接线）：`auto_tick = None` 线程 1 / CPU 0.0 ms、`Some(5ms)` 线程 2 / CPU 60–70 ms —— 线程线过、CPU 越 10 ms 接受线与 50 ms 触发线，**负责人已判可接受（不触发复核）**；第 3 项产物增量 +15.87 MiB（合入 T10 的交付态轮 4 为 +16.15 MiB）超建议接受线（≤ 8 MiB）、未越触发复核线（> 20 MiB），**处置已签：按 §2 注 2 的下一步即可（不要求先 strip）**；`max_instances` 上限判定已实现（T12）、阈值已签 = **64**；`MAX_EVENT_DRAIN` 已签 = **64**（§7 七行签字栏，2026-12-23）。第 8 项超接受线是已知（该线低于平台裸线程地板 40–60 ms，**线不改**、后续复测仍会显示超接受线，**不重复触发 K-2**）。
- [x] M5（issue #6）：插件分发与市场链路 —— **已完成（2026-12-24）**（2026-12-23 由「可选 B」升为目标，D19；CLI = `rscordis`，落本仓库；验收含真实 GHCR 推送；退出条件见 §7）。**T1–T10 十张卡全部合入项目分支 `feature/cordis-rs-4`**（末张 = T9 vendored 来源，PR #76，merge `1e9e344`）：T1 `cordis-plugin-store` 数据层 / T2 命令面与 `wkg` 适配器 / T3 宿主接线 / T4 本地生命周期（`add` / `remove` / `enable` / `disable` / `list`）/ T5 升级与回滚 / T6 `doctor`（PR #75）/ T7 registry 来源 / T8 索引与检索（`search` / `info` / `index add|remove|list`）/ T9 vendored 来源（`vendor.lock` + `--vendor` / `--offline`）/ T10 发布侧（`pack` / `publish` + 真推 GHCR 并在干净 home 上装一遍起宿主 + 文档收口）；用例落点与计数见 `docs/test-baseline.md` §4.21。**退出条件**：① / ③ 已达成，② 的 digest / 缺接口 / 接口不兼容 / 缺能力四条已落、**签名（验收 5）仍挂起**（U-M5-02，本期不做）—— 「已完成」按十张卡全部合入项目分支记，验收 5 挂起这条不写成已达成。
- [ ] **P1（总览 #86，单元 #88–#101）**：dsh 产品层 · 批次 1「单会话竖切」—— 2026-12-25 立项（D21）；需求文档 `docs/tech/p1-single-session-requirements-v1.2.md`（v1.2，PR #87）；crate = `dsh-core`（单 crate 多模块）；14 个单元一单元一 issue，**进行中（第一个单元已交付，整条 P1 未完成，仍不勾）**：**#88（P1-01 会话数据模型与事件日志）** 的 T1（`crates/dsh-core` 骨架 + 会话定义层：66 词表 / 事件信封 / 校验器 / 表面折叠与单事件派生）/ T2（内存会话语义运行时：`session_data` / `session_store` / `ctx.sessions` / 四个 `session/*` 事件）/ T2-rework（A1 断言口径返工）已合入项目分支 `feature/cordis-rs-6`，T3（行为账本 `docs/parity-p1.md` §9 的 P101 组 29 行 + 差集门 `scripts/check-p1-parity-items.sh` 接进 CI `lint` job / `make check-p1-parity` + wiki / AGENTS / roadmap 文档同步）交付；**#89（P1-02 会话持久化 v4 JSONL）** 的 T1–T8 八张卡已合入项目分支 `feature/cordis-rs-7`（T1 接缝 + 取消原语 + 8 个新码 29 → 37 / T2 不压缩档读回 + 关系账本全量 / T3 zstd 档 / T4 写租约·删除预约·会话面 / T5 写入面 + 持久 SessionData / T6 fork 与 `parentSource` / T7 投影接缝 + 检查点策略 / T8 收口：3 份 v4 样本 + 2 份 Rust 期望输出 + `manifest.json` + `ts-verdict.json` + 离线 TS 对拍脚本 `scripts/p1/ts-exchange/` + sha 门 `scripts/check-p1-02-fixtures.sh` 接进 CI `gates` / `make check-p1-02-fixtures` + 账本 P102 组 22 行（`EXPECTED_TOTAL` 29 → 51）+ wiki / AGENTS / roadmap 收口）；**AC7（世代与迁移）本轮无卡（未覆盖，迁移另立卡；账本 P102-B10–B12 随迁移卡）**；**#90（P1-03 LLM 接口契约与 DeepSeek 适配器）** 的 T1–T9 九张卡已合入项目分支 `feature/cordis-rs-8`（词汇与契约面 / 流装配三个 API / 传输端口 + `crates/dsh-transport-ureq` / DeepSeek 适配器 / api-key provider + 样例 `crates/dsh-provider-echo` / 重试 / 计量 / 样本与联网用例 / T9 收口：账本 P103 组 39 行 + 三条 wiki 新页）；**#91（P1-04 系统提示词装配）**、**#92（P1-05 工具注册与执行管线）**、**#93（P1-06 Agent 契约与 agent loop）** 与 **#94（P1-07 执行世界：文件系统与沙箱策略）** 已交付（各自的行为账本组 P104 组 29 行 / P105 组 33 行 / P106 组 33 行 / P107 组 72 行在 `docs/parity-p1.md` §9，合计 **257 行**；§10 例外区 **87 行**（各单元的 E 编号各自独立））；其余 7 个单元（#95–#101）未开工；P1 整条仍未完成，本行不勾。时间盒 2 周，Kill criteria 见需求文档 §10。详见 §12 第 31–35 / 36 / 37 / 38 / 39 条。

## 12 本次重审记录（2026-12-17）

从 v0.2 改了什么、为什么：

1. **目标收回到 cordis-v4**：用户重申项目目标是重写 dsh 的 Cordis V4，不是整个 dsh。§0 写明目标（vendor 七个包）与不是目标（dsh 产品层），新增 §8 边界表。
2. **M1 去掉 Host Ports 与引擎协议 facade**（issue #2 第 10、11 项）：它们连带把 Storage/SQLite、session / turn / approval、PROTO / EVT 带进了 M1，而 `vendor/cordis` 里没有这些对象。M1 现为 9 项内核工作项 + 文档门禁。
3. **M2 去掉配置表达式**（issue #3 的「受限 AST + 宿主函数」）**与表达式模块**：D9 已定不做（2026-12-17），issue #3 的正文当时没跟上，本次一并改掉。
4. **M3 去掉 CLI、`--dump-config` CLI 与 dsh 示例 profile**：它们是 dsh 的 `packages/boot/cmdline` / `app-boot`，不在 `vendor/`；保留 loader 的库级组合导出（L13 的算法部分）。
5. **M4 / M5 降为可选 A / B**：Wasm 运行时与分发链路不是 cordis-v4 的必需件（D3 / D4 / D5 仍成立，但不再是里程碑承诺）。
6. **M6「dsh 集成 spike」移出目标**（issue #7 关闭）：preset / profile / agent 场景属 dsh 产品层。
7. **去掉各里程碑的「粗估」**：里程碑只承诺顺序、依赖与退出条件。
8. **配套文档同步**：`docs/embedding-contract.md`（v1.1，只保留内核库 API）、`docs/embedding-compatibility.md`（后置背景）、`docs/technical-design.md`（v0.2 边界）、`docs/plugin-distribution.md`（后置）、`wiki/decisions.md`（D14 边界）。

### v0.5 补记（2026-12-18）

9. **§4 工作项与 issue #3 对齐**：issue 正文已补 L8（YAML 方言与源码位置）、L10 的静态部分（模块解析与项目 scope）、L12（commit 回写与 schema simplify），并把「Loader 观察」与「组合导出」拆成两条；本文件 §4 同步补齐，交付物加 schema 语义对照账本（`docs/parity-schema.md`）。
10. **group / include 的归属改准**（负责人 2026-12-18 拍板）：M2 的退出条件（示例配置要能装配 group / include）与 L10 的 `cordis:` 内置名都要求它们在 M2 就有载体 —— M2 交载体（`cordis:group` / `cordis:include`），M3 只做插件包形态。§5 与 §9 同步改。
11. **Loader 观察按 dsh 语义写全**（2026-12-18）：L11 不只是查询面，还包含 8 分支自 dispose 判定（把 `disabled` 写回）；§4 工作项已按两半写。

### v0.6 补记（2026-12-19）

12. **M2 完成**：§4 的 13 条工作项全部处置完（其中「表达式」是 D9 的**不做**决定，其余 12 条都已落地：`crates/cordis-core` 的 schema / 两段式、`cordis-core-macros`、`cordis-loader` 的 entry 树 / group / include / patch / YAML / 解析 / 观察 / 文件注入、`cordis-runtime` 的 `StdFileStore`），实现层选择记在设计 §7.4 的 D-M2-01–28。§4 / §11 同步改，边界与里程碑不变。
13. **两个退出条件各有可复现判据**：① 示例装配（`crates/cordis-runtime/tests/e2e.rs` + `tests/fixtures/m2-e2e/`，库内 fixture，不引 CLI）；② volatile 与惰性解析用例组（`docs/test-baseline.md` §3.9 列组与命令）。清单全表状态同步（`docs/test-baseline.md` 的 T-USERP / T-DUMP 两组补齐处置、无遗留「待移植」M2 项）。
14. **§10 补两行风险**（设计附录 B8）：YAML 解析器的位置 / alias 能力、`ScopeCell` 给上下文开的可变口子 —— 两行都写了已落的缓解与对应用例。

### v0.7 补记（2026-12-22）

15. **可选扩展 A 升为里程碑 M4**（D18）：负责人 2026-12-22 指示「之前定的时候是写着"非目标"，但是现在是目标了」—— Wasm Component 动态插件运行时（issue #5）从可选扩展升为本项目目标，编号 **M4**、依赖 M3（已完成）。§0 补 M4 的目标段（不在 dsh `vendor/` 七个包内、没有 dsh 基线、验收按 §6 的退出条件与新增用例）；§1 里程碑表的「可选 A」行改成 M4 行（三条退出条件取 issue #5），表下注改成「M4 的触发条件已满足（2026-12-22，D18）；可选 B 仍不是本项目的里程碑」；§6 标题去掉旧限定、触发条件写「已满足」，原「不是 cordis-v4 重写的必需件」半句改准为「M4 的目标面独立于 dsh `vendor/` 七个包」；§7 的触发条件（「且可选 A 已落地」）随改成「且 M4 已落地」；§9 的 Wasm 行改 M4；§10 的 WIT 风险缓解改指 M4 的 spike；§11 加「M4 未开始」。
16. **不变的部分**：可选 B（插件分发与市场链路，issue #6）仍不是本项目的里程碑（§7 与 §9 的 B 行不动，§8 的 dsh 产品层边界不动）；§0 的「不是目标」不动。第 5 条（v0.3「M4 / M5 降为可选 A / B」）作为历史记录保留不改 —— 其中 M4 已由本条升回，M5 仍是可选 B。

### v0.8 补记（2026-12-23）

17. **M4 的 T10 收尾**：§6 补「工作项状态」八条与「退出条件状态」六条（全部勾上，每条写判据落点：W-M4 用例 / `scripts/check-wasm-parity-items.sh` / `scripts/check-ac09-kernel-zero-specialization.sh` / §9.3 九步的 `wasm_host` 与 `wasm_smoke`）；§11 的 M4 一行从「未开始」改成「**实现与三条退出条件已具备（2026-12-23，T10 收尾）；T11 资源实测与 K-2 复核材料待补、负责人签字未落（未签前按 §9.5 的建议线）**」并写清交付物与判据；§6 的 Kill criteria 补 K-1 / K-2 / K-3 的判定表指针。**M4 不写成「已完成」**（T11 未做，见第 18 条）。**边界与里程碑不变**：可选 B 仍是候选（§7 的触发条件未满足），§8 的 dsh 产品层边界不动，M0–M3 已完成的状态不动。

18. **M4 的剩余项（T11，未做）**：资源实测九项 + 首轮 K-2 复核材料（`docs/tech/m4-resource-measurement.md` 填表，交负责人签字）还没做 —— 所以 §6 / §11 与各页的 M4 状态口径统一写「**实现与三条退出条件已具备（2026-12-23，T10）；T11 资源实测与 K-2 复核材料待补、签字未落（未签前按 §9.5 的建议线）**」；未签前的阈值按建议线判（`max_instances` 与 `MAX_EVENT_DRAIN` 两条记给 T11 + 负责人，见 `docs/test-baseline.md` §4.16.1）。T11 落盘并签字之后才把 M4 写成「已完成」。可选 B 仍是候选（§7 的触发条件未满足）；§8 的 dsh 产品层边界不动。

### v0.10 补记（2026-12-23）

20. **M4 的 T12 两个实现缺口**（`m4_t12_gaps`，用户直接交办）：① `max_instances` 上限判定（方案 §7.6）：`WasmPlugin::activate` 在 `spawn` / 建 `Store` 之前按 `live_count()` 卡上限，到上限拒成 `wasm.trap` + message 说明宿主实例数上限（不新增码、被拒不占名额），默认 64 不动、阈值仍待签；② `auto_tick = Some(interval)` 的 epoch ticker 线程（§2.6 / §9.5 第 8 项）：只碰 `Engine` 的 `wasm-epoch` 线程，`None` 不起线程、宿主 drop 时线程停止，`advance_epoch` 手动路径不变；ticker **不是**延后 restart 的可运行点（§4.16.1 第 2 条改准）。第 8 项重测（commit `2f91ac4…`，2026-12-23T06:54Z，同环境）：`None` 线程 1 / CPU 0.0 ms（不变）、`Some(5ms)` 线程 2 / CPU 60–70 ms（6 / 7 / 6 ticks，裸 5 ms 唤醒对照 40–60 ms）—— **CPU 越 10 ms 接受线与 50 ms 触发线**，K-2 首轮结论由「未触发（可接受）」改为「第 8 项越触发线，是否可接受待负责人判」。文档：`docs/test-baseline.md` §4.20（新增）+ §4.16 / §4.16.1 改准、`docs/tech/m4-resource-measurement.md` v1.3、`docs/embedding-contract.md` v1.17（API-35 / 36 / 38 行）、`wiki/modules/wasm.md` 第 6 条。**口径不变**：M4 仍未签、不写「已完成」；§5.2 / §7.5 等方案的偏差仍归 CTO；边界与里程碑不动。

### v0.9 补记（2026-12-23）

19. **M4 的 T11 材料交付**（`docs/tech/m4-resource-measurement.md`，2026-12-23）：方案 §9.5 九项实测填表（两轮表值 + 轮 3 复核 + 合入 T10 后交付态 `4836597` 的轮 4 复测；环境 = aarch64 容器 12 vCPU / 7.66 GiB / Debian 12 / rustc 1.100.1 / wasmtime 52.0.0 / commit `4922218` → 交付态 `4836597`）+ 逐项「过 / 超」判定与超线下一步 + 未执行项（`cargo bloat`、跨平台 / 真机、第 9 项计时点在宿主侧）+ **K-2 首轮复核一页**（结论 = 未触发（可接受），负责人签字留白；未签之前按 §9.5 的建议线走 —— U-M4-02 的默认）；`max_instances` 与 `MAX_EVENT_DRAIN` 两条池级上限的阈值随表交负责人（`docs/tech/m4-resource-measurement.md` §7.1；事实源仍是 `docs/test-baseline.md` §4.16.1）。**口径不变**：M4 仍不写「已完成」—— 等负责人签字；§6 / §7 / §11 的 T11 状态从「待补」改成「已交、签字未落」；`docs/parity.md` 的 17 行判定列不动；边界与里程碑不变。

### v0.11 补记（2026-12-23）

21. **K-2 首轮复核已签 / M4 完成**（负责人 2026-12-23 签字，原文「没问题啊，这点代价比 node 技术栈要好吧」）：`docs/tech/m4-resource-measurement.md` §7 的七行签字栏已填、签字日期 **2026-12-23**：① 接受线按 §9.5 两列建议值**采纳**；② 「建议触发复核线」**采纳**；③ 本轮 K-2 结论 = **可接受（未触发）**；④ 第 3 项超线的处置 = 按 §2 注 2 的下一步即可（不要求先 strip）；⑤ 第 8 项（`auto_tick = Some(5ms)` 的 10 s CPU 50–70 ms）**可接受（不触发）**；⑥ `max_instances` = **接受 64**；⑦ `MAX_EVENT_DRAIN` = **接受 64**。**M4 口径改为「已完成（2026-12-23）」**：§6 的「剩余一项」段改成已签、Kill criteria 段改「已签（2026-12-23，可接受）」、§7 的触发条件改准、§11 的 M4 与 T11 两行勾上；各页（`AGENTS.md` / `README.md` / `docs/parity.md` / `docs/technical-design.md` / `docs/test-baseline.md` §4.18–§4.20 / `wiki/index.md` / `wiki/concepts/kernel-runtime.md` / `wiki/ops/roadmap.md`）的「未签层」口径同步改成「已签」口径。**已知**：第 8 项超接受线（≤ 10 ms）是因为该线低于平台裸线程地板（40–60 ms）—— **线不改**，后续复测仍会显示超接受线，但**不重复触发 K-2**（`docs/tech/m4-resource-measurement.md` §7 的已知说明）。**不变**：AC、阈值、九项读数、历史结论与 v0.10 及之前的补记原文一字不动；可选 B 仍是候选；§8 的 dsh 产品层边界与里程碑不动。

### v0.12 补记（2026-12-23）

22. **可选 B 升为里程碑 M5**（D19）：负责人 2026-12-23 指示「现在这个是目标了，而且全量做」「dsh的cli是dsh的，cordis也可以有自己的cli啊，叫rscordis」「要真的推到GHCR验证」—— 插件分发与市场链路（issue #6）从「可选 B · 非目标」升为本项目目标、编号 **M5**，依赖 M4（已完成）、全量做。§0 补 M5 的目标段（manifest 规范 / OCI 发布 / 安装侧 CLI `rscordis` / store + lockfile / 校验链 / 权限 / 升级回滚 / 索引 / 离线 / 内网；验收含真实 GHCR 推送）；§0 的「不是目标」删掉「插件市场与分发治理」、把 dsh 的 CLI 与外壳收窄（cordis 自己的插件管理 CLI `rscordis` 归本仓库、属 M5）；§1 里程碑表的「可选 B」行改成 M5 行（依赖 M4、退出条件取 issue #6 三条），表下注改成「可选 B 的触发条件已满足（2026-12-23，D19）」并写明原注「没有触发条件就不做」不再适用；§7 标题改成「M5 · 插件分发与市场链路」、触发条件写「已满足（2026-12-23，D19）」、删掉「不在本项目目标内」、补 CLI 归属与原话；§8 的「CLI / Web / 移动 / 桌面外壳」行收窄、「插件市场与分发治理（D5）」行改 M5 并写明 D5 原结论按 D19 变更；§9 映射改 M5；§11 加「M5 未开始」。
23. **不变的部分**：dsh 产品层其余清单（agent / session / preset / Host Ports / 引擎协议 facade / dsh Web UI 兼容层）不动；内核零特化（不变式 4）不动；D9 不做配置表达式、D1 不兼容 JS 插件、D2 单线程逻辑运行时不动；M0–M4 的已完成状态与既有 AC / 阈值 / 读数不动。第 5 条（v0.3「M4 / M5 降为可选 A / B」）、第 16 / 17 / 18 / 21 条里的「可选 B 仍是候选 / 仍不是里程碑」是历史记录，保留原文不改 —— 其中 M4 已由 v0.7 升回，M5 已由本条升回。

### v0.13 补记（2026-12-24）

24. **M5 进展同步（2026-12-24，v0.13 时点；本里程碑的收口见 v0.14 第 27–30 条）**：M5 的十张卡里 **T1 / T2 / T3 / T4 / T5 / T7 / T8 / T10 已合入项目分支 `feature/cordis-rs-4`** —— T1 `cordis-plugin-store`（home 布局 / `cordis.lock` / `plugins.yaml` / `cordis.manifest` 段与载荷摘要 / 结构检查 / 索引数据面）、T2 `rscordis` 骨架与 `wkg` 适配器（`Transport` / §7.3 转译表 / §7.1 来源解析）、T3 宿主接线（无子命令起宿主 + `StoreResolver`）、T4 本地生命周期（`add` / `remove` / `enable` / `disable` / `list`）、T5 升级与回滚、T7 registry 来源（`wkg oci pull`）、T8 索引与检索（`search` / `info` / `index add|remove|list`）、T10 发布侧（`pack` / `publish` + 真推 GHCR 并在干净 home 上装一遍起宿主 + 文档收口）。**T6** `doctor` 已合入（PR #75）；**T9** vendored 来源（`vendor.lock`）当时已交 PR #76、其合入见 v0.14（`1e9e344`）。当时按「十张卡全部合入项目分支才勾 §11 那条」的规则没有勾；v0.14 已随之勾掉并改写成完成口径。
25. **`wkg` 版本线（按 §9.1 的对齐，不是口径变更）**：M5 方案 §9.1 写的是「`wkg` 1.x 线」并写明「实施时把实际版本写进 `docs/plugin-distribution.md` 与 `doctor` 的输出；版本不符在验收前对齐」——真实工具线是 0.x（T10 实测 `wkg 0.16.3`），所以 `SUPPORTED_VERSION_LINE` 对齐到 `0.16.x`（判定看 `major = 0` 且 `minor = 16`），`docs/plugin-distribution.md` §5.7 / §5.8 / §5.10 写实际版本；方案 v1.2 的「1.x」由 CTO 在下一版改口径。
26. **不变的部分**：M0–M4 的已完成状态与既有 AC / 阈值 / 读数不动；内核零特化（不变式 4）不动；D1 / D2 / D9 / D19 的口径不动；签名 / 验签仍不在本期（验收 5 挂起）；索引登记仍是发布者的事（`publish` 只打印 `index_entry`）。

### v0.14 补记（2026-12-24）

27. **M5 收口（T9 合入）**：T9 vendored 来源的 PR #76 已合入 `feature/cordis-rs-4`（merge `1e9e3442e75a7f2d2a3ba723308c11a9c3d16c22`）—— **M5 十张卡 T1–T10 全部合入项目分支**，按「十张卡全进项目分支才算 M5 完成」的规则，**M5 已完成（2026-12-24）**。本卡改的地方：状态行升 **v0.14**；§1 里程碑表 M5 行改已完成（依赖 M4 已完成，退出条件取 issue #6 三条的现状说明）；§7 的当前状态与退出条件达成情况；§11 的 M5 一行勾上并写清十张卡；`docs/test-baseline.md` §4.21 的落点表与用例计数改成收口口径；`wiki/ops/roadmap.md`、`wiki/index.md`、`wiki/ops/plugin-distribution.md`、`wiki/modules/plugin-store.md` 与 `docs/plugins/hello.md`、`wiki/decisions.md`（未决 5）的 M5 状态口径。README 由 CTO 的工单另行处理，本卡不动。
28. **依据**：`feature/cordis-rs-4` 的合入历史（T1–T10 十张卡各自的 PR，末张 = #76 / `1e9e344`）与 `docs/test-baseline.md` §4.21 的落点表（验收 1–18 与 U01–U16 逐行可判，用例面已含 T9 的 `tests/offline.rs` 9 条与 `cordis-plugin-store/tests/vendor.rs` 9 条、T6 的 `tests/doctor.rs` 21 条）。
29. **退出条件达成情况（issue #6 三条的现状）**：① `plugin add <name>@<ver>` 一条命令完成拉取、校验、安装、启用 —— 已达成（验收 1 / 2 / 3 / 14 / 15 / 16 / 18）；② 签名错误、digest 不符、接口不兼容、缺权限都清晰失败 —— digest 不符 / 缺接口 / 接口不兼容 / 缺能力已落（验收 4 / 6 / 7 / 8），**签名错误这一条挂起**（验收 5，本期不做签名，U-M5-02；补回形态见 U-M5-08）；③ `upgrade` 后可回滚、`remove` 清理干净 —— 已达成（验收 9 / 10 / 11）。写「已完成」是按十张卡全部合入与三条退出条件的现状记的，验收 5 挂起这条**不写成已达成**。
30. **不变的部分**：M0–M4 的已完成状态与既有 AC / 阈值 / 读数不动；内核零特化（不变式 4）不动；D1 / D2 / D9 / D19 的口径不动；§7 的 Kill criteria 不动；签名 / 验签仍不在本期、索引登记仍是发布者的事（`publish` 只打印 `index_entry`）；v0.13 及更早的补记保留为历史记录 —— 其中「M5 尚未收口」的说法以本条为准。

### v0.15 补记（2026-12-25）

31. **P1 立项（D21，负责人 2026-12-25 拍板）**：dsh 产品层 · 批次 1「单会话竖切」落本仓库，编号 **P1**（P 系列与 M 系列分开，避免与已关闭的 M6「dsh 集成 spike」撞号）。依据：《deepseek-harness 插件全景与 Rust 重写优先级》§14 批次 1；需求文档 `docs/tech/p1-single-session-requirements-v1.2.md`（v1.2）；14 个需求单元 issue #88–#101，总览 #86。§0 补 P1 目标面、§1 里程碑表加 P1 行、§8 改边界与归属、§9 映射加 P1、§11 加 P1 一行。
32. **边界调整（不是放弃内核零特化）**：§0 的「不是目标」从「dsh 产品层全部」收窄为「P1 之外的部分」；§8 三行（agent 循环 / Host Ports / preset-profile）的归属改为 P1 / P1 最小接缝 / 批次 2 再议；新增边界口径——dsh 名词只出现在产品层 crate（`dsh-core` 起），`cordis-core` / `cordis-loader` / `cordis-runtime` 既有 API 不得因产品层需求而改（AC-P1-07 / 不变式 4）。
33. **验收口径（D21 第 2 条）**：接受需求文档 §5.4 的拆法 —— `sdk-minimal` 39 行里本期覆盖 21 行 + framework 已有 `timer` 1 行 = 22 行最小 profile；另 9 行属批次 2、8 行属批次 3（含 `sdk-app-startup` / `sdk-jsonrpc-server`）。P1 验收以「headless 最小 driver 跑通 S1–S7」+「22 行最小 profile 可启动」为准；完整 39 行回归用例在 P1 就写好但 skip，批次 3 完成后回归（AC-P1-08）。
34. **crate 形态（D21 第 3 条）**：产品层用**单 crate 多模块**（`dsh-core`），不按 T0 12 个包拆 crate；契约稳定后再评估拆分。`Cargo.toml` 工作区新增成员时按此建。
35. **不变的部分**：M0–M5 的已完成状态、既有 AC / 阈值 / 读数不动；内核零特化（不变式 4）不动；D1 / D2 / D9 / D19 的口径不动；需求文档 §9.3 的五条实现口径（行为对齐不移植 JS 求值器 / 不搬 JS 异步模型 / UI 与协议外壳留 TS / PTC 只留接口 / 不打包 Node）为准；v0.14 及更早的补记保留为历史记录。
36. **P1 进展同步（2026-12-25，P1-01 / T3；只补进展，不改第 31–35 条与 P1 边界）**：**#88（P1-01 会话数据模型与事件日志）已交付** —— T1（`crates/dsh-core` 作为第 13 个 workspace 成员 + 会话定义层：66 词表 / 事件信封 / 校验器 / 表面折叠与单事件派生）、T2（内存会话语义运行时：`session_data` / `session_store` / `ctx.sessions` 与 `ctx.sessionData` / 四个 `session/*` 事件）、T2-rework（A1 断言口径返工）已合入项目分支 `feature/cordis-rs-6`（`04b1a9f` / `9e71e7e` / `ae4098b`）；T3 落行为账本 `docs/parity-p1.md`（§9 的 P101 组 29 行 + §10 例外区，与 `docs/parity.md` 的范围分工不动）、差集门 `scripts/check-p1-parity-items.sh`（29 行 / 缺项 0；接进 CI 的 `lint` job 与 `make check-p1-parity`）、wiki 新页 `wiki/modules/session-event-log.md` + `wiki/index.md` 登记、`AGENTS.md` 目录表与两处滞后（check-deps PASS 15 → 23、roadmap 版本 v0.13 → v0.15）。依赖边界门 `scripts/check-deps.sh` PASS 23 / FAIL 0（T1 的 +2 条已落）；内核四 crate（core / loader / runtime / wasm）零改动。**其余 13 个单元（#89–#101）未开工；P1 整条仍未完成，§11 的 P1 行不勾。**
37. **P1 进展同步（2026-12-26，#89 / P1-02 的 T1–T8；只补进展，不改第 31–35 条与 P1 边界）**：**#89（P1-02 会话持久化 v4 JSONL）** 的八张卡（T1–T8）已合入项目分支 `feature/cordis-rs-7`（基线 `8438071`）。产物：`session_persistence` 接缝 + `cancel` + 8 个新码（`error.ALL` 37）/ `session_persistence_jsonl`（行型与 RLE / 路径布局 / 两档扫描与 zstd 帧 / 世代拒绝序 / 关系账本 / 租约 / 删除 / 会话面 / 写入面 / live 路由）/ `session_data_persisted`（持久 SessionData + fork）/ `session_projection`（服务端注册表，零内置定义）/ `session_checkpoint_policy`（三个边界 + fail-closed）。**收口（T8）**：3 份 v4 黄金样本（不压缩 / zstd / 审批）+ 2 份 Rust 期望输出 + `manifest.json` + `ts-verdict.json`（离线 TS 判官：解码 / 行准入 / 关系账本 / sha 全过）+ 离线对拍脚本 `scripts/p1/ts-exchange/`（pin `e018ed8` 的 codec + `node:zlib` zstd，不进 CI）+ sha 门 `scripts/check-p1-02-fixtures.sh`（接进 CI `gates` 与 `make check-p1-02-fixtures`）；行为账本 `docs/parity-p1.md` §9 加 **P102 组 22 行**（B1–B9、B13–B25），`EXPECTED_TOTAL` 29 → **51**（P101 29 + P102 22），§10 例外区登记实现手段差异与已拍板的不做；wiki 新页 `wiki/modules/session-persistence.md` + `wiki/index.md` 登记、`AGENTS.md` 与依赖门 / 覆盖守卫文案同步（`gates` 16 步、`dsh-core` 新测试目标进 `TABLE_TEST` 与 matrix）。**未覆盖**：AC-P1-02-AC7（世代与迁移）本轮无卡 —— 迁移另立卡，账本 P102-B10–B12 与样本 S4 / S5 随它；P1 整条仍未完成，§11 的 P1 行不勾。**依赖边界门 `scripts/check-deps.sh` 当前 PASS 24 / FAIL 0**（第 36 条写的 23 是 2026-12-25 的数，T3 加了压缩依赖面那 1 条后是 24）。

38. **P1 进展同步（2026-12-28，#90 / P1-03 的 T1–T9；只补进展，不改第 31–35 条与 P1 边界）**：**#90（P1-03 LLM 接口契约与 DeepSeek 适配器）** 的九张卡（T1–T9）已合入项目分支 `feature/cordis-rs-8`（基线 `645d71d`）。产物：`llm`（Provider 中立的值 / 纯算法 / 端口 / `LlmRuntime` 服务：7 种 chunk、`LlmFailure` + 24 码、重试策略、`LlmAdapter` 与 prepared call、传输端口 `llm::transport`、`BlockAssembler`、`assistant_stream`）/ `llm_checkpoint`（请求前闸门适配器，调 P1-02 的 `before_model_request`）/ `llm_deepseek`（wire / SSE / 翻译 / 序列化 / replay / 失败归一 / 静态目录）/ `llm_deepseek_api_key` / `llm_retry`（`plan_retry` 与 `RetryState`）/ `token_meter`（固定启发式 + measurement 投影 + 表面折价 + 基线三分支 + `TokenMeter` 服务）；两个**新 workspace 成员**（`crates/dsh-provider-echo` = 第 14 个、`crates/dsh-transport-ureq` = 第 15 个，成员数 **13 → 15**，两个都是 `publish = false` 且都不被内核四 crate 与 `dsh-core` 依赖）。**收口（T9）**：行为账本 `docs/parity-p1.md` §9 加 **P103 组 39 行**（B1–B39，零豁免），`EXPECTED_TOTAL` 51 → **90**（P101 29 + P102 22 + P103 39），§2 / §3 / 页头计数与 §10 例外区（**26 行** = 既有 15 + P1-03 的 11 条）同步；差集门 `scripts/check-p1-parity-items.sh` 常数 51 → 90；`AGENTS.md`（成员 15 + 两个新 crate 两行 + `dsh-core` 模块表补 6 个模块、`check-deps.sh` PASS 26）；wiki 三新页 `wiki/modules/llm.md` / `llm-deepseek.md` / `token-meter.md` + `wiki/index.md` 登记；三处文档注释对齐（`llm_retry` 的 `policyKey` 口径、`llm` 的模块清单、`crate` 根的服务名清单补 `tokenMeter`）。**未覆盖**：G1（`LlmFailure` 同名两份）尚未拍板 —— 未写 §10 行；联网用例只有一条且 `#[ignore]`（CI 不跑）；P1 整条仍未完成，§11 的 P1 行不勾。**依赖边界门 `scripts/check-deps.sh` 当前 PASS 26 / FAIL 0**（第 37 条写的 24 是 P1-02 收口时的数，P1-03 的 G3 / G4 各加一条后是 26）；`check-test-shards.sh check` 的 `TABLE_TEST` 已含 P1-03 的 16 个新目标（`dsh-core` 9 + `dsh-transport-ureq` 4 + `dsh-provider-echo` 3），`ci.yml` 的 matrix 逐字等于 `emit-matrix test`；clippy 两个 job 的 `-p` 并集 == 成员 15 个。

39. **P1 进展同步（2027-01-01，#94 / P1-07 的 T1–T8 + 追加任务 T9（AC5 真跑）；只补进展，不改第 31–35 条与 P1 边界）**：**#94（P1-07 执行世界：文件系统与沙箱策略）** 的 T1–T8 已合入项目分支 `feature/cordis-rs-14`（基线 `a7c92b60`）。产物：七个新模块 `fs`（接缝：21 方法 trait + 四条产品层钩子链 + 16 个 `FS_*` 码）/ `fs_patch`（补丁纯算法）/ `fs_local`（本地后端 + 插件 `fs-local`）/ `fs_sandbox`（写围栏装饰器 + 插件 `fs-sandbox`）/ `sandbox`（沙箱接缝 + roots + 诊断 + 升级词汇 + bwrap profile）/ `sandbox_local`（平台后端 `[bwrap]` / `[seatbelt]` / 空链，只认 `std::env::consts::OS` 拼写）/ `sandbox_policy`（策略服务 `ctx.sandboxPolicy`：四级优先序 + 会话目录来源 + 两个注册口 effect 归调用方 + `sandbox/mode` 事件与 `sandboxMode` 投影 + `sandbox:policy` 上下文段）。**收口（T7）**：AC 契约用例目标 `p1_07_ac`（AC1–AC5 五条契约用例；AC5 按 §9.4 断言 argv / profile / 方言 + **Linux bwrap 真跑**（探测 `bwrap --version` → 建 mount namespace 试探 → 真 spawn：写 workspace 内落地且内容对、写 workspace 外 `/var/tmp` 被拒且 stderr 含 `read-only file system`、宿主侧无残留；环境不满足打印「未执行（原因）」不 fail，`DSH_AC5_REQUIRE_REAL_RUN=1` 时任何 skip 变 panic；**AC5 的 Linux bwrap 真跑已在 CI 上执行**（PR #171；GitHub Actions `ubuntu-latest`，`DSH_AC5_REQUIRE_REAL_RUN=1`，`bwrap --version` = `bubblewrap 0.11.1`；CI 20/20 绿；本地容器默认 exec 仍走 skip 分支），不伪造真跑）；行为账本 `docs/parity-p1.md` §9.7 加 **P107 组 72 行**（B1–B62 按 v1.0 附录 A + **B41 按 v1.4 §3 / B45 的可观察结果按 v1.6 §4 / B59 与 B60 按 v1.7 §4**，B63–B72 按 v1.1 附录 A′）与 §10 的 **P1-07 二十六条例外（E1–E26；E1 / E12 按 v1.1 §10、E16 按 v1.9 §6 改写、E18 按 v1.5 §4、E19 / E20 按 v1.7 §6、E21–E26 按 v1.9 §1 / §2 / §4 / §5）**，`EXPECTED_TOTAL` 185 → **257**、§10 例外区 61 → **87** 行、`EXPECTED_EXEMPT` 保持 0；门禁 `scripts/check-p1-parity-items.sh` 常数与头注释同步，`TABLE_TEST` 只加本卡的 `test:dsh-core/p1_07_ac` 行并用 `emit-matrix test` 对齐 `ci.yml` 的 test 矩阵（其余 7 个 `p107_*` 目标的表行由实现卡自带）；`wiki/modules/{fs,sandbox,sandbox-policy}.md` 三新页 + `wiki/index.md` 三行 + `AGENTS.md`（`crates/dsh-core` 行补七个模块与 8 个新测试目标（`dsh-core` 测试目标 **105**）、`docs/parity-p1.md` 行补 P107 组 72 行 / 合计 257 行 / 例外 87 行、`check-p1-parity-items.sh` 行与命令段同步）+ `crates/dsh-core/src/lib.rs` 的 crate 顶部模块表补 7 行。**未覆盖**：AC5 的 macOS Seatbelt 真跑未执行（无 macOS 环境，记「未执行」，不伪造）；实现卡回执里点名要 T7 登记的 6 组差异已由 **CTO v1.9 修订页**裁定：E21–E26 落进 §10（E1–E26 / 26 行；E16 按 v1.9 §6 改写）、B21 / B30 / B35 三行「可观察结果」补改、取消检查点五处按「实现与上游一致」改表不算例外、staging 名去 pid、§4.4 ⑩ 允许 `sandbox_policy` 三处 `warn`（账本 P107 组仍 72 行、`EXPECTED_TOTAL` 仍 257）；**未覆盖项（新增一行）**：`move` 的提交点取消检查（`mutate.rs:307`）无用例覆盖（行为按 §7.6 的「提交点之后不再读令牌」，本单元不补用例）；**观察项**：`override_of` 的 warn 在坏载荷持续时按调用频次刷屏（P1-13 观察，不做去重）；P1 整条仍未完成，§11 的 P1 行不勾。**依赖边界门 `scripts/check-deps.sh` 当前 PASS 26 / FAIL 0**；`bash scripts/check-test-shards.sh check` 绿（`dsh-core` 目标 **105**）。
