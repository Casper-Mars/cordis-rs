# 06 · 路线图与 Issues

> 详情：[../roadmap.md](../roadmap.md)（v0.2）
> Issues：<https://github.com/Casper-Mars/cordis-rs/issues>

## 里程碑

| 里程碑 | 内容 | 粗估 | 依赖 | Issue |
| --- | --- | --- | --- | --- |
| M0 | Parity Ledger 能力账本 | 1–2 天 | — | [#1](https://github.com/Casper-Mars/cordis-rs/issues/1) |
| M1 | 内核：Context / Service / Event / Fiber / Effect + 单线程 runtime + Host Ports 骨架 | 2–3 周 | M0 | [#2](https://github.com/Casper-Mars/cordis-rs/issues/2) |
| M2 | 配置系统 + Loader | 2–3 周 | M1 | [#3](https://github.com/Casper-Mars/cordis-rs/issues/3) |
| M3 | 核心插件 + HMR + CLI | 2 周 | M2 | [#4](https://github.com/Casper-Mars/cordis-rs/issues/4) |
| M4 | Wasm Component 插件运行时 | 2 周 | M3 | [#5](https://github.com/Casper-Mars/cordis-rs/issues/5) |
| M5 | 插件分发与市场链路（OCI 发布 / plugin add / lockfile / 权限） | 2 周 | M4 | [#6](https://github.com/Casper-Mars/cordis-rs/issues/6) |
| M6 | dsh 集成 spike | 1–2 周 | M2/M3 | [#7](https://github.com/Casper-Mars/cordis-rs/issues/7) |

> M4/M5 仅在确认需要「运行期装插件 / 插件市场」时执行；否则可直接进入 M6。

## 各阶段退出条件（摘要）

- **M0**：`docs/parity.md` 完成，每个条目有归类；确认表达式方案、preset 归属、动态插件/市场、宿主语言/插件格式；定义最小 Embedding 契约。
- **M1**：内核行为测试全绿；hello plugin 可声明依赖/提供服务/监听事件/卸载清理；Host Ports 7 个 trait + 默认本机实现；引擎协议 facade 最小版。
- **M2**：含 group/include/patch/isolate/表达式的示例配置可正确装配；volatile 与惰性解析用例通过。
- **M3**：真实 profile 启动、配置热重读最小化；`--dump-config` 可用；退出无悬挂任务。
- **M4**：动态插件加载→服务/事件/effect→卸载/热换；缺接口/版本/超限/panic 可读失败；内核零特化。
- **M5**：`plugin add <name>@<ver>` 一条命令拉取/校验/安装/启用；签名/digest/接口/权限错误清晰；upgrade 可回滚。
- **M6**：preset/profile 分层跑通；与 dsh TS 版差异清单有解释。

## Kill criteria（摘要）

- M0：若核心能力高度依赖 JS 特有语义且无法等价表达 → 暂停重评。
- M1：单线程 LocalSet 扛不住关键异步场景 → 引入 `spawn_blocking`，不改成多线程内核。
- M2：受限表达式覆盖不了 dsh 配置 → 二选一（兼容转换器 / 可选内嵌 JS 仅表达式），不混用。
- M4：WIT 表达不了核心服务/effect → 回退原生插件或评估子进程 RPC。
- M5：市场/第三方分发不是真需求 → 只保留本地文件安装。

## 当前状态

- [x] 方案文档、插件分发文档、嵌入兼容性文档、Roadmap v0.2
- [ ] M0 开工：`docs/parity.md` + `docs/test-baseline.md`
