# 01 · 项目概览

> 更新：2026-12-17

## 一句话

用 Rust 重写 **deepseek-harness 所用 Cordis V4 + loader** 的全部核心能力，做成**可嵌入的 agent 内核（harness SDK）**，让任意交互外壳（Web / 服务 / 桌面 / 移动 / CLI / IM）复用同一内核。

## 背景

- deepseek-harness（dsh）的框架层是 vendored 的 Cordis V4（TypeScript / Node）。
- JS 版本的插件化依赖 Node 引擎能力：动态 `import`、任意对象自由传递、GC、单事件循环。
- 评估过两个 Rust 实现：
  - `dshbox/cordis-rs`：静态链接插件，加插件需重编宿主；配置/loader 能力远少于 dsh。
  - `eavae/cordis-rs`：cdylib 动态加载，但只有 JSON 边界、无对象服务、ABI 严格相等、缺 dsh 语义补丁，实验性质。
- 结论：**不能一比一翻译，但可用 Rust 机制重建等价能力**。

## 目标

1. 覆盖 dsh Cordis V4 + loader 的核心能力（见 [03-capabilities-parity.md](03-capabilities-parity.md)）。
2. 保持语义资产：确定性顺序、可逆 effect、依赖驱动收敛、作用域隔离。
3. 核心路径全 Rust、类型化、无 GC 停顿；插件作者不需要处理线程约束。
4. 为「运行期装插件 / 插件市场」留清晰边界，不污染内核。

## 非目标

- 不逐行复刻 JS 实现（Proxy、`this` 绑定、GC、模块缓存）。
- 不兼容/复用现有 JS 插件代码。
- 第一版不做原生 Rust 代码热重载（HMR 仅配置与动态插件产物）。
- 不把 JSON 或 `.so` C ABI 作为主干对象模型。

## 关键定位（2026-12-17 讨论结论）

- 评判标准：**插件容易使用（安装/分发/市场）**，不是接近 JS 语义；AI 写代码、流水线打包发布，作者编写不再是瓶颈。
- 目标品类是 **Harness SDK**（完整 agent 执行框架做成可嵌入 SDK），不是 "Agent SDK"（写 agent 逻辑的库）。
- Rust 栈中尚无「Cordis 级插件内核 + Wasm 插件市场 + 多形态外壳嵌入」的组合（见 [08-landscape.md](08-landscape.md)）。

## 当前状态

| 项 | 状态 |
| --- | --- |
| 技术方案 v0.1 | 完成（`docs/technical-design.md`） |
| 插件分发方案 v0.1 | 完成（`docs/plugin-distribution.md`） |
| 嵌入兼容性 v0.1 | 完成（`docs/embedding-compatibility.md`） |
| 路线图 v0.2 + M0–M6 issues | 完成 |
| 代码实现 | 未开始 |
| M0 Parity Ledger | 未开工（issue #1） |

## 仓库信息

- GitHub：`Casper-Mars/cordis-rs`（private）· 本地：`~/project/opc/cordis-rs`
- 文档更新流程：见 [README.md](README.md) 维护规则
