# 概念页：竞品与定位

## 其他 cordis-rs 实现

- `dshbox/cordis-rs`：静态类型移植，插件编译期进宿主，无动态加载；配置/loader 简化。可参考类型化接口；不满足运行期装插件。
- `eavae/cordis-rs`：cdylib + C ABI 动态加载；JSON 边界；ABI 严格相等；实验性质。借鉴动态加载/HMR，不采用 JSON 对象模型。
- 本项目 `cordis-rs`：单线程内核 + 原生 Tier1 + Wasm Component Tier2 + OCI 分发市场 + 多外壳嵌入。

## Harness SDK 品类（2026）

Claude Agent SDK（Claude Code harness 做库）· Strands Harness SDK（`createHarness()`，Python/TS + Rust preview）· LangChain Deep Agents（batteries-included）· OpenAI Agents SDK（2026 加 sandbox）· Pi（极简 TS）· Telnyx Agent Harness SDK（harness + runtime ports 分层）· Vercel AI SDK Harnesses（adapter 抽象层）· OpenHands software-agent-sdk / Kimi Agent SDK / OpenCode。
注意区分 **Agent SDK**（写 agent 逻辑的库）与 **Harness SDK**（完整 agent 执行框架做成可嵌入 SDK）。

## 差异点与空白

1. Cordis 级插件生命周期模型（Context/Service/DI/Effect/Fiber，可逆 effect、依赖收敛）。
2. Wasm Component 插件 + OCI 分发 + `plugin add`/lockfile/权限，市场一等公民。
3. Rust 原生内核 + 多形态外壳嵌入（Rust API / HTTP+WS / C ABI）+ Host Ports。
4. 兼容标准：MCP（工具）、ACP/AG-UI（客户端/UI）、A2A（agent 间）。
目前未见「Rust + Cordis 插件内核 + Wasm 插件市场 + 多外壳嵌入」的完整组合；差异化在插件模型与分发治理（`docs/technical-design.md#背景与问题`）。
