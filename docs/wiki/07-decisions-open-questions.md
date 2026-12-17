# 07 · 决策与未决问题

> 更新：2026-12-17 · 决策需记录日期与出处

## 已定决策（Decisions）

| # | 决策 | 日期 | 出处/备注 |
| --- | --- | --- | --- |
| D1 | 目标为 Rust 重写 Cordis V4 核心能力 + loader，不逐行翻译 JS | 2026-12-17 | 技术方案 §1–§2 |
| D2 | 内核采用单线程逻辑运行时（tokio current_thread + LocalSet），状态 `!Send` | 2026-12-17 | 技术方案 §4.1 |
| D3 | 插件分两级：Tier 1 原生 Rust 进程内；Tier 2 动态插件用 `PluginLoader` 抽象 | 2026-12-17 | 技术方案 §4.2–4.3 |
| D4 | 动态插件候选主路径为 Wasm Component（WIT + wasmtime），不用 JSON/.so 作主干 | 2026-12-17 | 技术方案 §4.3；plugin-distribution |
| D5 | 分发走 OCI Registry（`wkg`）/ npm 包；安装由宿主 CLI 负责（lockfile + 权限） | 2026-12-17 | plugin-distribution §3–§5 |
| D6 | 定位为可嵌入 harness SDK；兼容性采用「外壳-协议-内核」三层 + Host Ports | 2026-12-17 | embedding-compatibility |
| D7 | 路线图 v0.2：M4 拆为 M4 运行时 + M5 分发市场，M6 = dsh 集成 | 2026-12-17 | roadmap；issues #5/#6/#7 |
| D8 | 旧 fork 删除；项目仓库定名 `Casper-Mars/cordis-rs`（private） | 2026-12-17 | 用户决定 |

## 未决问题（Open）

1. **宿主语言 / 插件格式最终选型**：Rust+wasmtime 原生 vs Go+wasmtime-go / 子进程 RPC。当前文档按 Rust 方案推进，但 Go 方案已调研尚未定论。
2. **表达式方案**：dsh 的 `!!js` 如何承接？受限表达式 AST（`!expr`）还是可选内嵌 JS 仅用于表达式？
3. **preset 层归属**：preset（角色/工具面/权限）放 loader/profile 层还是内核层？建议留在 loader 层。
4. **市场是否在范围内**：是否真的需要 `plugin add` + 插件市场（决定 M4/M5 是否执行）。
5. **dsh Web UI 协议兼容**：是否需要实现 `/api` + `/api/remote.mux` 兼容层以复用现有 dsh Web UI / dsh-go 客户端？
6. **移动端 Wasm 解释器**：iOS 用 Wasmtime Pulley 还是 wasmi？性能/兼容性待 spike。
7. **dsh-go 集成策略**：是否以 Rust 引擎替换 dsh-go 内置 Node 引擎？需先评估现有 JS bridge/插件移植成本（见 08-landscape / embedding）。
8. **现有 JS 插件生态**：完全放弃还是保留 Node 兼容层？（当前倾向放弃，另建 Wasm 生态。）

## 决策记录规则

- 新决策：追加到上表，写日期与依据。
- 未决问题解决后：从 Open 移到 Decisions，并在相关文档/Wiki 页面同步。
