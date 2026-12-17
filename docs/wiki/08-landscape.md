# 08 · 竞品与相关项目

> 更新：2026-12-17 · 来源为调研时的 GitHub/公开资料，会变化

## Cordis Rust 实现

| 项目 | 做法 | 与 cordis-rs 关系 |
| --- | --- | --- |
| `dshbox/cordis-rs` | 静态类型 Rust 移植，插件编译期进宿主；无动态加载；配置/loader 简化 | 可参考其类型化接口/测试设计；不满足「运行期装插件」 |
| `eavae/cordis-rs` | cdylib + C ABI 动态加载；JSON 边界；ABI 严格相等；HMR 产物回滚；未发 crates.io、无 LICENSE 文件 | 借鉴动态加载/HMR 思路；不采用其 JSON 对象模型 |
| `cordis-rs`（本项目） | 单线程逻辑内核 + 原生 Tier1 + Wasm Component Tier2 + OCI 分发市场 + 多外壳嵌入 | 目标：Cordis V4 核心能力完整 + 插件市场 + 可嵌入 |

## Harness SDK 品类（2026）

- **Claude Agent SDK**：Claude Code 的 harness 做库（工具/权限/hooks/subagents/skills/sessions）；绑 Claude。
- **Strands Harness SDK**（`strands-agents/harness-sdk`）：`createHarness()`，工具/subagents/skills/上下文管理/hooks/MCP/plugins；Python/TS + **Rust developer preview**；模型广、in-process、sandbox 可选。
- **LangChain Deep Agents**：batteries-included harness（planning/subagents/filesystem/sandbox 可插拔）。
- **OpenAI Agents SDK**：2026 起加 sandbox，向 harness 演化。
- **Pi**：极简模型无关 TS harness。
- **Telnyx Agent Harness SDK**：harness + runtime ports 分层，架构与 Host Ports 最接近。
- **Vercel AI SDK Harnesses**：harness 抽象/适配层（HarnessAgent + Claude Code/Codex/Pi adapters）。
- **OpenHands software-agent-sdk**、**Kimi Agent SDK**、**OpenCode**：coding agent harness SDK。
- **OpenClaw**：自身有 experimental 的 harness 插件接口（低层 executor 替换）。

## 我们的差异点

1. Cordis 级插件生命周期模型（Context/Service/DI/Effect/Fiber，可逆 effect、依赖收敛）。
2. Wasm Component 插件 + OCI 分发 + `plugin add`/lockfile/权限——插件市场是一等公民。
3. Rust 原生内核 + 多形态外壳嵌入（Rust API / HTTP+WS / C ABI）+ Host Ports。
4. 兼容标准：MCP（工具）、ACP/AG-UI（客户端/UI）、A2A（agent 间）。

## 尚无明显竞品组合

「Rust + Cordis 插件内核 + Wasm 插件市场 + 多外壳嵌入」目前未见到完整组合；差异化在插件模型与分发治理，而非「agent 能跑」。
