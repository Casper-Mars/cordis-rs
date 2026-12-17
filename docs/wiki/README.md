# cordis-rs LLM Wiki

> 面向 LLM / 新成员的检索入口。**先读这页，再按问题跳转。**
> 更新：2026-12-17 · 状态：草案 v0.1

## 30 秒概览

- **是什么**：用 Rust 重写 deepseek-harness 所用 **Cordis V4 + loader** 的全部核心能力的可嵌入 agent 内核（harness SDK）。
- **不是什么**：不是逐行翻译 JS Cordis；不是自带 UI 的 dsh 应用；不兼容现有 JS 插件。
- **核心架构**：单线程逻辑内核（tokio current_thread + LocalSet）+ 两级插件模型（Tier 1 原生 Rust 插件 / Tier 2 可选 Wasm Component 动态插件）。
- **使用方式**：外壳 - 协议 - 内核三层——Web / 服务 / 桌面 / 移动 / CLI 都可以套自己的壳；宿主能力通过 Host Ports 注入。
- **插件分发（候选主路径）**：WIT 契约 → `wasm32-wasip2` 单个 `.wasm` → OCI Registry（`wkg`）→ 宿主 CLI `plugin add` 安装（lockfile + 权限）。
- **当前阶段**：方案设计完成；M0 Parity Ledger 尚未开工。仓库 private：`Casper-Mars/cordis-rs`。

## 按问题找页面

| 你想知道 | 读这篇 |
| --- | --- |
| 项目目标、边界、当前状态 | [01-overview.md](01-overview.md) |
| 内核长什么样、crate 怎么分、设计红线 | [02-core-architecture.md](02-core-architecture.md) |
| 要保留 Cordis V4 的哪些能力、dsh 补丁怎么回事 | [03-capabilities-parity.md](03-capabilities-parity.md) |
| 插件格式、构建/发布/安装、插件市场 | [04-plugins-and-market.md](04-plugins-and-market.md) |
| 怎么嵌进 Web/桌面/移动/服务、Host Ports | [05-embedding-and-shells.md](05-embedding-and-shells.md) |
| 里程碑、依赖、退出条件、GitHub issues | [06-roadmap-and-issues.md](06-roadmap-and-issues.md) |
| 已定的决策与未决问题 | [07-decisions-open-questions.md](07-decisions-open-questions.md) |
| 与其它 cordis-rs / harness SDK 的差异 | [08-landscape.md](08-landscape.md) |
| 术语表（Cordis / WIT / Wasm / OCI / Host Ports…） | [09-glossary.md](09-glossary.md) |

## 权威文档（Source of Truth）

Wiki 是导航与摘要；细节以这些文档为准：

- 技术方案：[../technical-design.md](../technical-design.md)
- 插件构建-发布-安装：[../plugin-distribution.md](../plugin-distribution.md)
- 嵌入与兼容性：[../embedding-compatibility.md](../embedding-compatibility.md)
- 路线图（v0.2）：[../roadmap.md](../roadmap.md)
- GitHub issues（M0–M6）：<https://github.com/Casper-Mars/cordis-rs/issues>
- 机器可读入口：[../../llms.txt](../../llms.txt)

## 维护规则

1. 改设计/路线图/分发方案时，同步更新对应 `docs/*.md` 与本 wiki 相关页面。
2. 新页面必须在 `README.md` 的「按问题找页面」加一行。
3. 决策被确认后，从 `07-decisions-open-questions.md` 的 Open 移到 Decisions，并写日期与出处。
4. 不要让 wiki 成为第二份完整文档：摘要 + 链接，细节留在权威文档。
