# 运维页：路线图与 Issues

## 里程碑

| 里程碑 | 内容 | Issue |
|---|---|---|
| M0 | Parity Ledger 能力账本 | #1 |
| M1 | 内核 + Host Ports 骨架 + 引擎协议 facade 最小版 | #2 |
| M2 | 配置系统 + Loader | #3 |
| M3 | 核心插件 + HMR + CLI | #4 |
| M4 | Wasm Component 插件运行时 | #5 |
| M5 | 插件分发与市场链路 | #6 |
| M6 | dsh 集成 spike | #7 |

M4/M5 仅在确认需要运行期装插件/插件市场时执行；否则直接进入 M6（`docs/roadmap.md#M0`）。

## 关键退出条件

- **M0**：`docs/parity.md` 完成、无待定；确认表达式（已定 D9：不做）/preset（已定 D10：loader / profile 层）/动态插件/宿主语言与插件格式；定义最小 Embedding 契约。
- **M1**：内核行为测试全绿；hello plugin 服务/事件/effect 清理；Host Ports 7 trait + 默认实现；协议 facade 最小版。
- **M2**：示例配置含 group/include/patch/isolate 可装配；volatile/惰性解析通过。
- **M3**：真实 profile 启动、热重读最小化；`--dump-config` 可用；无悬挂任务。
- **M4**：动态插件全流程+热换；缺接口/版本/超限/panic 可读失败；内核零特化（`docs/roadmap.md#M4`）。
- **M5**：`plugin add <name>@<ver>` 一条命令闭环；错误清晰；upgrade 可回滚（`docs/roadmap.md#M5`）。
- **M6**：preset/profile 分层跑通；与 dsh TS 差异有解释。

## Kill criteria 摘要

M0 语义不可等价 → 暂停重评；M1 LocalSet 扛不住 → `spawn_blocking` 而非多线程内核；M2 profile 静态展开后不可维护 → 构建期生成器（工具链）；M4 WIT 不够表达 → 回退原生或子进程 RPC；M5 市场非真需求 → 只保留本地安装。

## 当前状态

方案文档已齐；M0 已完成（2026-12-17，issue #1 关闭），下一步 M1（`docs/roadmap.md#M0`）。
