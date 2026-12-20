# 运维页：路线图与 Issues

> 2026-12-17 重审（roadmap v0.3）：目标收回到 **cordis-v4**（dsh `vendor/` 七个包），dsh 产品层移出（`wiki/decisions.md#D14 项目边界`）。
> 2026-12-18 状态同步（roadmap v0.4）：M1 完成，里程碑与边界不变；见下「当前状态」。
> 2026-12-20 状态同步（M2 完成）：配置系统 + `cordis-loader` 已落地（详见 `docs/roadmap.md#11 当前状态与下一步`）；M3 未开始。
> 2026-12-18 状态同步（roadmap v0.5）：M2 工作项与 issue #3 对齐（补 L8 / L10 静态 / L12，Loader 观察按 dsh 语义含 8 分支自 dispose 判定）；group / include 的载体归 M2、M3 只做插件包形态（见 `wiki/decisions.md#D16 M2 的范围归属`）；schema 语义对照账本入库（`docs/parity-schema.md`，v0.2 含 Rust 落法）；里程碑与边界不变。

## 里程碑

| 里程碑 | 内容 | Issue |
|---|---|---|
| M0 | Parity Ledger 能力账本 | #1（已关闭） |
| M1 | 内核：Context / Service / Event / Fiber / Effect + 单线程 runtime（**已完成**） | #2 |
| M2 | 配置系统 + Loader（**已完成**） | #3 |
| M3 | 核心插件（group / include 的插件包形态 + timer / logger-console）+ HMR | #4 |
| 可选 A | Wasm Component 动态插件运行时（非目标，触发条件见 roadmap §6） | #5 |
| 可选 B | 插件分发与市场链路（非目标，同上） | #6 |
| ~~M6~~ | ~~dsh 集成 spike~~ **移出目标** | #7（关闭） |

目标与边界：`docs/roadmap.md#0 目标与边界`；不在范围清单：`docs/roadmap.md#8 不在本项目范围（dsh 产品层）`。

## 关键退出条件

- **M0**：`docs/parity.md` 完成、无待定；关键决策已确认（D9 表达式不做、D11 动态插件按门槛、D12 宿主 Rust）。
- **M1**：内核行为测试全绿；T-LIFE-01–11 通过；hello plugin 服务/事件/effect 清理。
- **M2**：示例配置含 group/include/patch/isolate 可装配；volatile / 惰性解析通过。
- **M3**：timer / logger-console / hmr 行为与 dsh 一致；装配热重读最小化；无悬挂任务。
- **可选 A**：动态插件全流程 + 热换；缺接口/版本/超限/panic 可读失败；内核零特化。
- **可选 B**：`plugin add <name>@<ver>` 一条命令闭环；upgrade 可回滚。

## Kill criteria 摘要

M0 语义不可等价 → 暂停重评；M1 LocalSet 扛不住 → `spawn_blocking` 而非多线程内核；M2 profile 静态展开后不可维护 → 构建期生成器（工具链）；可选 A WIT 不够表达 → 回退原生或子进程 RPC；可选 B 市场非真需求 → 只保留本地安装。

## 当前状态

M0 已完成（2026-12-17，issue #1 关闭）。M1 已完成（2026-12-18）：对象模型 / 事件 / 服务表 / 执行器 / hello 示例与全量回归全部实现，退出条件（全量回归全绿 + hello plugin 示例）达成；技术方案 v1.3 已与实现对齐（`docs/tech/m1-kernel-design-v1.1.md`）。拆解见 `docs/plans/m1-tasks.md` v2。范围修正与文档同步见 `docs/roadmap.md#12 本次重审记录（2026-12-17）`。M2 已完成（2026-12-20）：配置系统（`Config` derive / schema / 两段式惰性 / volatile 提交）+ `cordis-loader`（entry 树 / group / include / patch / YAML 方言与位置 / 解析与 scope / 回写 / 热重读 / 观察与 8 分支自 dispose）全部实现；退出条件各有判据（示例装配 `crates/cordis-runtime/tests/e2e.rs`；volatile 与惰性解析用例组见 `docs/test-baseline.md` §3.9）；技术方案 v1.0 与实现对齐（`docs/tech/m2-config-loader-design-v1.0.md`）。**M3 未开始**（`docs/roadmap.md#5`）。