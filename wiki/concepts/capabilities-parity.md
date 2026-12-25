# 概念页：核心能力与 dsh Parity

## 必须保留的 11 类能力

Context 树（isolate / intercept）· 依赖注入与收敛 · Fiber 生命周期 · 可逆 Effect · 五种事件派发 + filter · 配置 schema/惰性/volatile（不做表达式，D9）· Loader（entry 树/group/include/patch）· 核心插件（timer/logger/include/group/hmr）· HMR · 可观测性（`docs/technical-design.md#必须保留的核心能力`）。

> **preset 与 profile 分层不属本项目目标**（dsh 产品层，2026-12-17 随 D14 移出）。

## dsh 本地补丁的红线项

- **#6 生命周期重入加固**：effect owner 先注册再执行、unloading 拒绝新 effect、子 fiber 注册顺序/失败隔离 → M1 必须验收（`docs/technical-design.md#dsh 本地补丁`）。
- **#15 惰性配置解析**：fiber 激活且 inject 就绪后解析 internal/config。
- **#22 volatile 配置**：只变 volatile 字段不 remount，发 `loader/volatile-update`。
- **#11 patch 索引**：`applyEntryPatches` 边插边索引。
- 其余（#8 include 容错/持久化、#18 disabled 表达式、#20 fiber 身份、#21 logger 释放）按 M0 账本逐条归类；Node 专属补丁换形态或不适用。
- 编号口径：当前上游改按 B（构建）/ U（上游合入）/ P（本地补丁）三类编号，共 33 条（B1–B8、U1–U6、P1–P19；基线 dsh e018ed8）；本页的 #6/#15/#22 是老编号，按内容对应 P2/P7/P8（`docs/parity.md#本地修改日志`）。

## M0 的产出（issue #1）

- `docs/parity.md`（已产出）：能力/补丁 → 行为描述 → 来源与测试 → Rust 处置（必须/可改形态/不适用/不要）→ 里程碑；41 条能力、四类处置口径与基线标记见 `docs/parity.md#处置四类`。
- `docs/test-baseline.md`：dsh 行为用例清单（取数范围是 `docs/parity.md#行为基线` 的三组）；M2 范围内每组都有「已移植 / 不适用 / 部分映射」的状态与落点（没有遗留的「待移植」M2 项）。
- 确认：表达式（D9：不做）、动态插件/市场（D11 按 roadmap 走：动态插件运行时 = M4，已完成（2026-12-23）；分发与市场 = M5（2026-12-23 升为目标，D19））、宿主语言/插件格式（Rust，D12）；preset 归属（D10）随 D14 移出目标（`docs/roadmap.md#M0`）。

## 里程碑落地状态

- **M1 已落地（2026-12-18）**：内核（Context / Service / Event / Fiber / Effect / Plugin）+ 单线程执行器；用例 T-LIFE-01–11 与 S-* 全绿（`docs/test-baseline.md` §1）。
- **M2 已落地（2026-12-19）**：配置系统（schema / 两段式惰性 / volatile 提交）+ `cordis-loader`（entry 树 / group / include / patch / YAML 方言与位置 / 解析 / 回写 / 热重读 / 观察与 8 分支自 dispose）。两条退出条件的判据：示例装配在 `crates/cordis-runtime/tests/e2e.rs`；volatile 与惰性解析的用例组见 `docs/test-baseline.md` §3.9。
- **M3 未开始**：核心插件（timer / logger-console / hmr）的插件包形态 + 组合导出的库级出口（`docs/roadmap.md` §5）。

## 表达式（已定：不做）

dsh 用 `!!js`（如 `process.platform === 'win32'`）。2026-12-17 人签认 D9：**不做配置表达式**，也不做 `!!js` 转换器，dsh profile 接受重写。替代：环境值走 Host 服务 / Port，服务值走 `inject` / `intercept`，条件装载走 profile 组合（`docs/technical-design.md#!!js`）。
