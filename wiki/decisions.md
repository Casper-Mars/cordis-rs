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

## D9–D13 M0 决策（2026-12-17）

> 只有 **D9 已由人签认**（2026-12-17）；D10–D13 是并行写入的记录，仍待签认——签认前按未决看待（见下面 Open 区）。

- **D9 配置表达式（已签认，2026-12-17）**：**不做配置表达式**。内核不实现 `!!js`，也不实现等价的受限表达式；不提供 `!!js` 转换器。环境相关的值改走 Host 服务 / Port（platform、cwd、home、env、Clock），服务相关的值走 `inject` 与 `intercept`，条件装载走 profile 组合（每形态一份 patch），用户开关用静态 `disabled`。**接受 profile 重写**，不兼容 dsh 现有配置。
  - 依据：shipped bundle 里 92 处 `!!js`——49 处在 `disabled` 上、65 处读环境、32 处读 `ctx.*`（其中 22 处是 `ctx.get('profileContext')`）；三类需求分别有替代机制，不需要一门配置语言；Tier 1 插件静态链接后「避免 import」这条理由也不成立。
  - 代价：同形态的配置行变多（base 拆成每形态 patch）；失去算式表达力；dsh profile 要重写。
  - 可逆度：中——若日后必须原样运行 dsh profile，需另立转换器或在工具链侧展开，内核仍不动。退出条件：出现「必须原样运行现有 dsh profile 且无法重写」的硬需求。
- **D10 preset 归属（已签认，2026-12-17）**：preset 留在 **loader / profile 层**，内核不感知 agent / preset。preset 就是 profile 里的一条普通 Loader 行 + 一棵内存 entry 树 + 会话侧记录；内核只提供 scope 这一层底座（`inject` / `intercept` / service 查询），不为 preset 增加语义。
  - 依据：dsh 现在的实现就是这个形状——`@deepseek-ai/dsh-agent-preset` 行声明（`config.plugins` 是子插件 entry 列表），`agentPresets` 服务把每份定义挂成内存 entry 树并按 revision 保留，会话头 `agentPreset` 与日志 `agent-preset/selected` 只是记录；内核（Context / Fiber / Effect / Event）没有 preset 概念。
  - 代价：preset 的「revision 绑定到会话、旧会话保留旧版本」依赖 session / agent 层的 scope；没有这一层就只能降级成一次性配置组合。
  - 可逆度：低——把 preset 提进内核会让 agent 概念污染内核的通用性。退出条件：出现「非 agent 场景也必须复用 preset 语义」的硬需求。
- **D11 Tier 2（待签认）**：保留，官方格式 Wasm Component；cdylib 仅受信任可选。
- **D12 宿主/插件格式（待签认）**：Rust 内核 + wasmtime；Go 方案作为备选不入仓。
- **D13 协议兼容（待签认）**：第一阶段不做 dsh Web UI `/api` 兼容层；预留可选 facade。

## 未决问题（Open）

> 第 2 条已由 D9 结掉；第 1、3–5 条与 D10–D13 是同一批问题，签认前按未决看待。

1. 宿主语言/插件格式最终选型（Rust+wasmtime vs Go+wasmtime-go/子进程 RPC）。
2. ~~表达式方案（受限 AST vs 可选内嵌 JS）~~ —— 已决（D9）：不做配置表达式。
3. ~~preset 层归属~~ —— 已决（D10）：留在 loader / profile 层。
4. 市场是否在范围内（决定 M4/M5）。
5. 是否做 dsh Web UI 协议兼容层。
6. iOS Wasm 解释器选择（Pulley vs wasmi）。
7. 是否以 Rust 引擎替换 dsh-go 内置 Node 引擎（移植成本待评估）。
8. 旧 JS 插件生态放弃或保留兼容层（当前倾向放弃）。
