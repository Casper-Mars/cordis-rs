# 决策档案（ADR 摘要）

正文与讨论在 git log / 飞书；这里只留「决定了什么、能不能退」。

## D1 目标为 Rust 重写 Cordis V4 核心能力 + loader

- 2026-12-17 确认；不逐行翻译 JS，不兼容 JS 插件。
- 可逆度：目标层可调整，但文档/路线图按此推进。

## D2 单线程逻辑运行时

- tokio current_thread + LocalSet；状态 `!Send`；并发靠多 Runtime。
- 可逆度：低——内核语义/测试围绕它建立；改并发需重做 effect/lifecycle 模型（`docs/technical-design.md#单线程逻辑运行时`）。

## D3 两级插件模型

- Tier 1 原生 Rust；Tier 2 动态插件由 `PluginLoader` 抽象。
- 可逆度：中；Tier 2 可删除，Tier 1 保留。

## D4 动态插件候选主路径 Wasm Component

- WIT + wasmtime；CDYLIB 仅受信任可选；不用 JSON/.so 主干。
- 可逆度：中（M4 前未落地）；需 M4 spike 验证 WIT 表达能力。

## D5 分发走 OCI（wkg）/ npm；安装由宿主 CLI

- `plugin add`、lockfile、权限授权；标准只到分发层，安装语义自建。
- 可逆度：中；更换 registry 影响 CLI 适配层。

## D6 三级嵌入架构（外壳-协议-内核 + Host Ports）

- headless、三种契约、Host Ports 注入；事件是投影不是 UI 状态（`docs/embedding-compatibility.md#Host Ports`）。
- 可逆度：低——是产品兼容性边界。

## D7 路线图 v0.2

- M4 拆分 Wasm 运行时与分发市场，M6 为 dsh 集成（`docs/roadmap.md#M4`）。
- 可逆度：高（流程文档）。

## D8 仓库定名 `cordis-rs`

- 旧 fork 删除；private 仓库；本地 `~/project/opc/cordis-rs`。

## D9–D13 M0 决策（2026-12-17，CTO）

- **D9 表达式**：受限表达式 AST + 宿主函数；不内嵌任意 JS；`!!js` 用转换器，不承诺任意语义。
- **D10 preset 归属**：loader/profile 层，内核不感知 agent/preset。
- **D11 Tier 2**：保留，官方格式 Wasm Component；cdylib 仅受信任可选。
- **D12 宿主/插件格式**：Rust 内核 + wasmtime；Go 方案作为备选不入仓。
- **D13 协议兼容**：第一阶段不做 dsh Web UI `/api` 兼容层；预留可选 facade。

## 未决问题（Open）

1. 宿主语言/插件格式最终选型（Rust+wasmtime vs Go+wasmtime-go/子进程 RPC）。
2. 表达式方案（受限 AST vs 可选内嵌 JS）。
3. preset 层归属（建议 loader/profile 层）。
4. 市场是否在范围内（决定 M4/M5）。
5. 是否做 dsh Web UI 协议兼容层。
6. iOS Wasm 解释器选择（Pulley vs wasmi）。
7. 是否以 Rust 引擎替换 dsh-go 内置 Node 引擎（移植成本待评估）。
8. 旧 JS 插件生态放弃或保留兼容层（当前倾向放弃）。
