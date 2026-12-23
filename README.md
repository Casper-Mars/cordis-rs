# cordis-rs

Rust 重写 **Cordis V4**（deepseek-harness 的 `vendor/` 七个包：`cordis` + `loader` + `include` / `group` / `timer` / `hmr` / `logger-console`）的全部核心能力。

> 不追求逐行一比一翻译 JS 实现；按 Rust 的机制重建等价能力。
> **不是重写 dsh**：agent / session / preset / Host Ports / 引擎协议 / 外壳都不在本项目范围（见 [docs/roadmap.md](docs/roadmap.md) §8）。

## 核心思路

**单线程逻辑内核 + 两级插件模型**

- **内核**：`tokio` 单线程运行时（current_thread + LocalSet），Context / Fiber / Registry 状态 `!Send`，对齐 Cordis 在 JS 中的确定性语义。
- **Tier 1 原生插件**：进程内 Rust crate，`Rc<dyn Any>` 类型化服务对象，零序列化；loader / timer / logger / hmr 等核心插件都在这一层。
- **Tier 2 动态插件（里程碑 M4，2026-12-22 由可选扩展 A 升为目标，D18；**已完成（2026-12-23）**：K-2 首轮复核已签（2026-12-23）：可接受（未触发）；实现与三条退出条件已具备（2026-12-23，T10 收尾；T12 补齐 `max_instances` 上限判定与 `auto_tick` ticker 线程）、T11 资源实测与 K-2 复核材料已交并已签）**：Wasm Component Model（wasmtime + WIT）—— 宿主不重编自身即可装 / 卸 / 热换第三方插件，内核零特化（移掉 `cordis-wasm` 后内核与既有测试仍绿）。

## 必须保留的核心能力

Context 树（isolate / intercept）· 依赖注入与收敛 · Fiber 生命周期 · 可逆 Effect（generation 拥有、LIFO、异步清理、卸载期拒绝注册）· 五种事件派发 + context 过滤 · 配置 schema / 惰性 / volatile 更新（不做表达式，D9）· Loader entry 树 / group / include / patch · 核心插件（timer / logger-console / include / group）· HMR · 可观测性。

## 里程碑状态

| 阶段 | 内容 |
| --- | --- |
| M0 | 能力账本：dsh cordis + loader 语义与本地补丁逐项对照（已完成） |
| M1 | 内核：Context / Service / Event / Fiber / Effect + 单线程 runtime（已完成） |
| M2 | 配置 + Loader：schema、惰性、volatile、entry 树 / group / include / patch / 热重读（已完成） |
| M3 | 核心插件 + HMR：group / include / timer / logger-console / hmr（已完成） |
| M4 | Wasm Component 动态插件运行时（依赖 M3；2026-12-22 升为目标，D18；**已完成（2026-12-23）**：**K-2 首轮复核已签（2026-12-23）：可接受（未触发）**；实现与三条退出条件已具备（2026-12-23，T10 收尾；T12 补齐 `max_instances` 上限判定与 `auto_tick` ticker 线程）；T11 资源实测与 K-2 复核材料已交并已签（`docs/tech/m4-resource-measurement.md` §7）**：`cordis-wasm` + guest SDK + 17 行语义对拍缺项 0 + AC-09 零特化判据；退出条件与判据见 roadmap §6 / §11） |
| 可选 B | 插件分发与市场链路（仍是候选，不是里程碑；触发条件见 roadmap §7） |

## 文档

- 路线图：[docs/roadmap.md](docs/roadmap.md)（v0.11）
- 技术方案：[docs/technical-design.md](docs/technical-design.md)（v0.4）
- 能力账本：[docs/parity.md](docs/parity.md)（§10 = Tier 2 语义对拍账本）· 行为基线：[docs/test-baseline.md](docs/test-baseline.md)（§4.18 = M4 汇总）
- 内核库 API 最小契约：[docs/embedding-contract.md](docs/embedding-contract.md)（v1.19）
- M4 技术方案：Wasm Component 动态插件运行时 v1.1（issue #5，方案正文在 issue / 任务文档，仓库内落点见 roadmap §6 / parity §10 / test-baseline §4.11–§4.18）
- Wasm 插件入门（helloworld 使用示例：写插件 → 编成组件 → 装 → 跑起来）：[docs/plugins/hello.md](docs/plugins/hello.md)
- M1 内核技术方案：[docs/tech/m1-kernel-design-v1.1.md](docs/tech/m1-kernel-design-v1.1.md)
- 后置背景（不在目标）：[docs/embedding-compatibility.md](docs/embedding-compatibility.md)、[docs/plugin-distribution.md](docs/plugin-distribution.md)
- 知识层（wiki）：[wiki/index.md](wiki/index.md)
- 飞书镜像（旧版）：https://www.feishu.cn/docx/POsfdPTyno2ICtxrNMBcji8pn9g
