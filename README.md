# cordis-rs

Rust 重写 **Cordis V4**（deepseek-harness 框架层）全部核心能力的技术方案与实现。

> 不追求逐行一比一翻译 JS 实现；按 Rust 的机制重建等价能力。

## 核心思路

**单线程逻辑内核 + 两级插件模型**

- **内核**：`tokio` 单线程运行时（current_thread + LocalSet），Context / Fiber / Registry 状态 `!Send`，对齐 Cordis 在 JS 中的确定性语义。
- **Tier 1 原生插件**：进程内 Rust crate，`Rc<dyn Any>` 类型化服务对象，零序列化；loader / timer / logger / hmr 等核心插件都在这一层。
- **Tier 2 动态插件（可选）**：默认 Wasm Component Model（wasmtime + WIT）；受信任内部插件可用 cdylib + 句柄/vtable ABI（非 JSON 边界）。

## 必须保留的核心能力

Context 树（isolate / intercept）· 依赖注入与收敛 · Fiber 生命周期 · 可逆 Effect（generation 拥有、LIFO、异步清理、卸载期拒绝注册）· 五种事件派发 + context 过滤 · 配置 schema / 惰性表达式 / volatile 更新 · Loader entry 树 / group / include / patch · HMR · 可观测性 · preset 与 profile 分层。

## 规划阶段

| 阶段 | 内容 |
| --- | --- |
| Phase 0 | 能力账本：dsh cordis + loader 语义与 22 条本地补丁逐项对照 |
| Phase 1 | 内核：Context / Service / Event / Fiber / Effect + 单线程 runtime |
| Phase 2 | 配置 + Loader：schema、惰性表达式、volatile、entry 树 / patch / include |
| Phase 3 | 核心插件 + HMR + CLI（含 `--dump-config` 等价物） |
| Phase 4 | 动态后端：WIT/wasm spike；cdylib 按需 |
| Phase 5 | dsh 集成 spike：preset / agent 模型 |

## 文档

- M0 能力账本：[docs/parity.md](docs/parity.md) · 行为基线：[docs/test-baseline.md](docs/test-baseline.md) · 最小 Embedding 契约：[docs/embedding-contract.md](docs/embedding-contract.md)

- 知识层（wiki）：[wiki/index.md](wiki/index.md)

- 技术方案：[docs/technical-design.md](docs/technical-design.md)（飞书镜像：https://www.feishu.cn/docx/POsfdPTyno2ICtxrNMBcji8pn9g）
- 路线图：[docs/roadmap.md](docs/roadmap.md)
- 插件构建/发布/安装：[docs/plugin-distribution.md](docs/plugin-distribution.md)
- 嵌入与兼容性（外壳-协议-内核）：[docs/embedding-compatibility.md](docs/embedding-compatibility.md)
