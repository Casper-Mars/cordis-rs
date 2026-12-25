# 运维页：路线图与 Issues

> 2026-12-25 立项（roadmap v0.15，D21）：**dsh 产品层·批次 1「单会话竖切」落本仓库，编号 P1**（产品层单 crate 多模块，crate 名 dsh-core；sdk-minimal 39 行验收按拆法——本期 21 行 + timer = 22 行最小 profile，完整 39 行留批次 3 回归）；14 个需求单元一单元一 issue（#88–#101，总览 #86），**未开工**；需求文档 `docs/tech/p1-single-session-requirements-v1.2.md`。见 `docs/roadmap.md#0 目标与边界` 与 `wiki/decisions.md#D21 dsh 产品层落入本仓库：批次 1「单会话竖切」立项为 P1`。
> 2026-12-24 状态同步（roadmap v0.14；**M5 已完成（2026-12-24）**；退出条件按 issue #6 三条的现状记）：**T1–T10 十张卡全部合入项目分支 `feature/cordis-rs-4`**（末张 = **T9** vendored 来源，PR 76，merge `1e9e344`）—— 里程碑 M5 收口。现状：① `plugin add <name>@<ver>` 一条命令装起来与 ③ `upgrade` 可回滚 / `remove` 清干净已达成；② 的 digest 不符 / 缺接口 / 接口不兼容 / 缺能力已落、**签名错误（验收 5）仍挂起**（U-M5-02，本期不做）。另：`wkg` 的支持版本线按 M5 方案 §9.1 的对齐写成 **0.16.x**（实测 `wkg 0.16.3`；方案 v1.2 的「1.x」由 CTO 在下一版改口径）。见 `docs/roadmap.md#7 M5 · 插件分发与市场链路` 与 `docs/roadmap.md#12 本次重审记录（2026-12-17）` 的 v0.14 补记。
> 2026-12-24 状态同步（roadmap v0.13，**已被上一条 v0.14 取代**；当时记的是 M5 尚未收口）：M5 的十张卡里 T1 / T2 / T3 / T4 / T5 / T7 / T8 / T10 已合入项目分支 `feature/cordis-rs-4`（T10 = 发布侧 `pack` / `publish` + 真推 GHCR 并在干净 home 上装一遍起宿主 + 文档收口），T6 `doctor` 已合入（PR 75），T9 vendored 当时已交 PR 76、合入见上一条 v0.14。另：`wkg` 的支持版本线按 M5 方案 §9.1 的对齐写成 **0.16.x**（实测 `wkg 0.16.3`；方案 v1.2 的「1.x」由 CTO 在下一版改口径）。见 `docs/roadmap.md#7 M5 · 插件分发与市场链路` 与 `docs/roadmap.md#12 本次重审记录（2026-12-17）` 的 v0.13 补记。
> 2026-12-23 状态同步（roadmap v0.12，D19；**M5 那半已被上一条取代**）：**可选 B 升为目标 = 里程碑 M5**（插件分发与市场链路，issue #6；依赖 M4（已完成）；CLI 落本仓库、命令名 `rscordis`；验收含真实 GHCR 推送；**未开始**）。边界：dsh 产品层其余清单与内核零特化不变；里程碑表「可选 B」行改 M5 行；见 `docs/roadmap.md#7 M5 · 插件分发与市场链路` 与 `wiki/decisions.md#D19 可选扩展 B 升为目标`。
> 2026-12-23 状态同步（roadmap v0.11，**已被上一条 v0.12 取代**）：**M4 已完成（2026-12-23）** —— **K-2 首轮复核已签（2026-12-23）：可接受（未触发）**（负责人 2026-12-23 原文「没问题啊，这点代价比 node 技术栈要好吧」）；T11 资源实测（九项）与 K-2 首轮复核材料已交并已签（`docs/tech/m4-resource-measurement.md` §7 七行签字栏，2026-12-23：接受线与「建议触发复核线」按 §9.5 两列建议值采纳、第 3 项按 §2 注 2 的下一步、第 8 项可接受（不触发）、`max_instances` = 64、`MAX_EVENT_DRAIN` = 64）；实现与三条退出条件已具备（T10 收尾；T12 补齐 `max_instances` 上限判定与 `auto_tick` ticker 线程）；第 8 项 `Some(5ms)` CPU 50–70 ms 超 10 ms 接受线是**已知**（该线低于平台裸线程地板 40–60 ms，线不改、不重复触发 K-2）。可选 B 仍是候选。
> 2026-12-23 状态同步（roadmap v0.10，**已被上一条 v0.11 取代**）：**M4 的实现与三条退出条件已具备**（T10 收尾；T12 补齐 `max_instances` 上限判定与 `auto_tick` ticker 线程；**不是「已完成」**）；**T11 资源实测（九项）与 K-2 首轮复核材料已交、负责人签字未落**（未签前按 §9.5 的建议线）；**T12 重测第 8 项后 K-2 记「待签 / 未结案」**（第 8 项 `Some(5ms)` CPU 50–70 ms，越 10 ms 接受线、50 ms 触发线附近 / 之上；按 §11.3 需负责人判是否不可接受）—— 不写「K-2 可接受」。可选 B 仍是候选。
> 2026-12-23 状态同步（roadmap v0.8，**已被上一条 v0.10 取代**）：**M4 的实现与三条退出条件已具备（T10 收尾；不是「已完成」）** —— Wasm Component 动态插件运行时：`cordis-wasm` + guest SDK + 17 行 W 账本缺项 0 + AC-09 零特化判据 + §9.3 九步 smoke；§6 的工作项与三条退出条件已逐条勾选（`docs/roadmap.md#6 M4 · Wasm Component 动态插件运行时`）。**T11 资源实测（九项）与 K-2 首轮复核材料当时待补、负责人签字未落（现已交，见上一条 v0.10；未签前按 §9.5 的建议线）**，所以 M4 不写成「已完成」。可选 B 仍是候选。
> 2026-12-22 重审（roadmap v0.7）：**可选扩展 A 升为里程碑 M4**（依赖 M3；M3 已完成，issue #4 关闭），依据 `wiki/decisions.md#D18 可选扩展 A 升为目标` 与 `docs/roadmap.md#6 M4 · Wasm Component 动态插件运行时`；可选 B 仍不是本项目的里程碑，§0 / §8 的边界不变。
> 2026-12-17 重审（roadmap v0.3）：目标收回到 **cordis-v4**（dsh `vendor/` 七个包），dsh 产品层移出（`wiki/decisions.md#D14 项目边界`）。
> 2026-12-18 状态同步（roadmap v0.4）：M1 完成，里程碑与边界不变；见下「当前状态」。
> 2026-12-20 状态同步（M2 完成）：配置系统 + `cordis-loader` 已落地（详见 `docs/roadmap.md#11 当前状态与下一步`）；M3 未开始。
> 2026-12-18 状态同步（roadmap v0.5）：M2 工作项与 issue #3 对齐（补 L8 / L10 静态 / L12，Loader 观察按 dsh 语义含 8 分支自 dispose 判定）；group / include 的载体归 M2、M3 只做插件包形态（见 `wiki/decisions.md#D16 M2 的范围归属`）；schema 语义对照账本入库（`docs/parity-schema.md`，v0.2 含 Rust 落法）；里程碑与边界不变。

> 以上 v0.11 及更早状态同步里的「可选 B 仍是候选 / 不是里程碑 / 触发条件未满足」均为当时口径；2026-12-23 已由 D19 变更 —— 插件分发与市场链路升为里程碑 M5（见最上一条）。

## 里程碑

| 里程碑 | 内容 | Issue |
|---|---|---|
| M0 | Parity Ledger 能力账本 | #1（已关闭） |
| M1 | 内核：Context / Service / Event / Fiber / Effect + 单线程 runtime（**已完成**） | #2 |
| M2 | 配置系统 + Loader（**已完成**） | #3 |
| M3 | 核心插件（group / include 的插件包形态 + timer / logger-console）+ HMR（**已完成**） | #4 |
| M4 | Wasm Component 动态插件运行时（2026-12-22 由「可选扩展 A」升为目标，D18；**已完成（2026-12-23）：K-2 首轮复核已签（2026-12-23）：可接受（未触发）**；实现与三条退出条件已具备（T10 收尾；T12 补齐 `max_instances` 上限判定与 `auto_tick` ticker 线程）；T11 资源实测与 K-2 复核材料已交并已签（`docs/tech/m4-resource-measurement.md` §7）；见 roadmap §6 / §11） | #5 |
| M5 | 插件分发与市场链路（2026-12-23 由「可选 B」升为目标，D19；CLI = `rscordis`，落本仓库；依赖 M4（已完成）；**已完成（2026-12-24）**：T1–T10 十张卡全部合入 `feature/cordis-rs-4`（末张 = T9 vendored，PR 76 / merge `1e9e344`）；退出条件 ① ③ 已达成、② 的签名错误挂起（验收 5）；退出条件与 Kill criteria 见 roadmap §7） | #6 |
| ~~M6~~ | ~~dsh 集成 spike~~ **移出目标** | #7（关闭） |
| P1 | dsh 产品层·批次 1：单会话竖切（2026-12-25 立项，D21；crate `dsh-core` 单 crate 多模块；14 个需求单元 **未开工**；需求文档 `docs/tech/p1-single-session-requirements-v1.2.md`；见 roadmap §0 / §1 / §12 第 31–35 条） | 总览 #86；单元 #88–#101 |

目标与边界：`docs/roadmap.md#0 目标与边界`；不在范围清单：`docs/roadmap.md#8 不在本项目范围（dsh 产品层）`。

## 关键退出条件

- **M0**：`docs/parity.md` 完成、无待定；关键决策已确认（D9 表达式不做、D11 动态插件按门槛、D12 宿主 Rust）。
- **M1**：内核行为测试全绿；T-LIFE-01–11 通过；hello plugin 服务/事件/effect 清理。
- **M2**：示例配置含 group/include/patch/isolate 可装配；volatile / 惰性解析通过。
- **M3**：timer / logger-console / hmr 行为与 dsh 一致；装配热重读最小化；无悬挂任务。
- **M4**（issue #5 三条）：① 动态插件走完「加载 → 激活 → 提供/消费服务 → 事件 → 卸载清理」且不泄漏资源；② 缺接口 / 版本不兼容 / 超限 / panic 明确拦截并给可读错误；③ 内核零特化（移除后端仍可编译运行）。没有 dsh 基线，验收按这三条 + 新增用例判。
- **M5**（issue #6 三条）：① `plugin add <name>@<ver>` 一条命令完成拉取、校验、安装、启用；② 签名错误、digest 不符、接口不兼容、缺权限都清晰失败；③ `upgrade` 后可回滚、`remove` 清理干净。验收含真实 GHCR 推送（D19）。

## Kill criteria 摘要

M0 语义不可等价 → 暂停重评；M1 LocalSet 扛不住 → `spawn_blocking` 而非多线程内核；M2 profile 静态展开后不可维护 → 构建期生成器（工具链）；M4 WIT 不够表达核心服务 / effect 语义或资源开销不可接受 → 回退「仅原生插件」或子进程 RPC；M5 市场非真需求 → 只保留本地安装（2026-12-23 按 D19 由「可选 B」改准；原文「可选 B 市场非真需求 → 只保留本地安装」）。

## 当前状态

M0 已完成（2026-12-17，issue #1 关闭）。M1 已完成（2026-12-18）：对象模型 / 事件 / 服务表 / 执行器 / hello 示例与全量回归全部实现，退出条件（全量回归全绿 + hello plugin 示例）达成；技术方案 v1.3 已与实现对齐（`docs/tech/m1-kernel-design-v1.1.md`）。拆解见 `docs/plans/m1-tasks.md` v2。范围修正与文档同步见 `docs/roadmap.md#12 本次重审记录（2026-12-17）`。M2 已完成（2026-12-20）：配置系统（`Config` derive / schema / 两段式惰性 / volatile 提交）+ `cordis-loader`（entry 树 / group / include / patch / YAML 方言与位置 / 解析与 scope / 回写 / 热重读 / 观察与 8 分支自 dispose）全部实现；退出条件各有判据（示例装配 `crates/cordis-runtime/tests/e2e.rs`；volatile 与惰性解析用例组见 `docs/test-baseline.md` §3.9）；技术方案 v1.0 与实现对齐（`docs/tech/m2-config-loader-design-v1.0.md`）。M3 已完成（2026-12-22，issue 4 关闭）：五个插件包（group / include 薄壳、timer、logger-console、hmr）+ 组合导出的库级出口 + 库内 smoke + 行为项差集门禁（42 条编号 / 缺项 0；M3 的 40 条 + 2026-12-25 M5 / T2 追加的 2 条）+ runtime 的两个默认驱动（`TokioTimerDriver` / `StdWatchDriver`，API-32）。M4 **已完成（2026-12-23）**：**K-2 首轮复核已签（2026-12-23）：可接受（未触发）**（负责人原文「没问题啊，这点代价比 node 技术栈要好吧」）；实现与三条退出条件已具备（2026-12-23，T10 收尾；T12 补齐 `max_instances` 上限判定与 `auto_tick` ticker 线程）：`crates/cordis-wasm`（契约 / WasmResolver / 适配器 / 类型化服务 / 动态服务桥 / 事件双向桥 / 四类失败与限额 / 热换回滚 / 实例账本与 `wasm` 服务）+ `guest/` 独立 workspace（`cordis-plugin-sdk` + 19 份组件夹具）+ 语义对拍 17 行缺项 0（`scripts/check-wasm-parity-items.sh`）+ AC-09 零特化判据（`scripts/check-ac09-kernel-zero-specialization.sh`）+ §9.3 九步示例宿主与 `wasm_smoke`；目标、八条工作项与三条退出条件见 `docs/roadmap.md#6 M4 · Wasm Component 动态插件运行时`（§11 有汇总），决策见 `wiki/decisions.md#D18 可选扩展 A 升为目标`。**T11 资源实测与 K-2 首轮复核材料已交并已签**（`docs/tech/m4-resource-measurement.md` §7 七行签字栏，2026-12-23：接受线 / 触发复核线采纳 §9.5 建议值、第 3 项按 §2 注 2 的下一步、第 8 项可接受（不触发）、`max_instances` = 64、`MAX_EVENT_DRAIN` = 64）；**T12 补齐两个实现缺口并重测第 8 项** —— `max_instances` 上限判定已实现（§7.6；阈值已签 = 64）、`auto_tick = Some(interval)` 的 epoch ticker 线程已接线（§2.6 / §9.5 第 8 项），第 8 项读数 `None` 线程 1 / CPU 0.0 ms、`Some(5ms)` 线程 2 / CPU **50–70 ms**（5–7 ticks，USER_HZ=100 的 10 ms 粒度；本卡 6/7/6 = 60/70/60 ms，Tester 独立复跑 5/7/6 = 50/70/60 ms，一次正好 50 ms 踩线）—— 越 10 ms 接受线、50 ms 触发线附近 / 之上；按 §11.3 的 K-2 判据，「越触发线」这一半成立、第二半由负责人判 —— **负责人 2026-12-23 已判「可接受」⇒ K-2 已签：可接受（未触发），不触发复核**；第 8 项超接受线是已知（该线低于平台裸线程地板 40–60 ms，线不改、不重复触发 K-2）。详细口径以 `docs/roadmap.md`（v0.14）与 `docs/test-baseline.md` §4.19 / §4.20 为准。**M5 已完成（2026-12-24）**：2026-12-23 由「可选 B」升为目标，D19；CLI = `rscordis`，落本仓库；验收含真实 GHCR 推送；退出条件见 `docs/roadmap.md#7 M5 · 插件分发与市场链路`。**T1–T10 十张卡全部合入项目分支 `feature/cordis-rs-4`**（末张 = **T9** vendored 来源，PR 76，merge `1e9e344`）：T1 `cordis-plugin-store` 数据层 / T2 命令面与 `wkg` 适配器 / T3 宿主接线 / T4 本地生命周期 / T5 升级与回滚 / T6 `doctor`（PR 75）/ T7 registry 来源 / T8 索引与检索 / T9 vendored（`vendor.lock` + `--vendor` / `--offline`）/ T10 发布侧（`pack` / `publish` + 真推 GHCR 端到端）；用例落点与计数见 `docs/test-baseline.md` §4.21。**退出条件现状**：① ③ 已达成，② 的 digest 不符 / 缺接口 / 接口不兼容 / 缺能力已落、**签名错误（验收 5）仍挂起**（U-M5-02，本期不做）。