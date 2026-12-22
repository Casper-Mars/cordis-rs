# cordis-rs

Rust 重写 **Cordis V4**（deepseek-harness 的 `vendor/` 七个包：`cordis` + `loader` + `include` / `group` / `timer` / `hmr` / `logger-console`）的全部核心能力。

> 不追求逐行一比一翻译 JS 实现；按 Rust 的机制重建等价能力。
> **不是重写 dsh**：agent / session / preset / Host Ports / 引擎协议 / 外壳都不在本项目范围（见 [docs/roadmap.md](docs/roadmap.md) §8）。

## 核心思路

**单线程逻辑内核 + 两级插件模型**

- **内核**：`tokio` 单线程运行时（current_thread + LocalSet），Context / Fiber / Registry 状态 `!Send`，对齐 Cordis 在 JS 中的确定性语义。
- **Tier 1 原生插件**：进程内 Rust crate，`Rc<dyn Any>` 类型化服务对象，零序列化；loader / timer / logger / hmr 等核心插件都在这一层。
- **Tier 2 动态插件（里程碑 M4，2026-12-22 由可选扩展 A 升为目标，D18）**：Wasm Component Model（wasmtime + WIT）。

## 必须保留的核心能力

Context 树（isolate / intercept）· 依赖注入与收敛 · Fiber 生命周期 · 可逆 Effect（generation 拥有、LIFO、异步清理、卸载期拒绝注册）· 五种事件派发 + context 过滤 · 配置 schema / 惰性 / volatile 更新（不做表达式，D9）· Loader entry 树 / group / include / patch · 核心插件（timer / logger-console / include / group）· HMR · 可观测性。

## 规划阶段

| 阶段 | 内容 |
| --- | --- |
| M0 | 能力账本：dsh cordis + loader 语义与本地补丁逐项对照（已完成） |
| M1 | 内核：Context / Service / Event / Fiber / Effect + 单线程 runtime |
| M2 | 配置 + Loader：schema、惰性、volatile、entry 树 / group / include / patch / 热重读 |
| M3 | 核心插件 + HMR：group / include / timer / logger-console / hmr |
| M4 | Wasm Component 动态插件运行时（依赖 M3；2026-12-22 升为目标，D18；退出条件见 roadmap §6） |
| 可选 B | 插件分发与市场链路（触发条件见 roadmap §7；不是里程碑） |

## 文档

- 路线图：[docs/roadmap.md](docs/roadmap.md)（v0.7）
- 技术方案：[docs/technical-design.md](docs/technical-design.md)（v0.3）
- 能力账本：[docs/parity.md](docs/parity.md) · 行为基线：[docs/test-baseline.md](docs/test-baseline.md)
- 内核库 API 最小契约：[docs/embedding-contract.md](docs/embedding-contract.md)（v1.9）
- M1 内核技术方案：[docs/tech/m1-kernel-design-v1.1.md](docs/tech/m1-kernel-design-v1.1.md)
- 后置背景（不在目标）：[docs/embedding-compatibility.md](docs/embedding-compatibility.md)、[docs/plugin-distribution.md](docs/plugin-distribution.md)
- 知识层（wiki）：[wiki/index.md](wiki/index.md)
- 飞书镜像（旧版）：https://www.feishu.cn/docx/POsfdPTyno2ICtxrNMBcji8pn9g
