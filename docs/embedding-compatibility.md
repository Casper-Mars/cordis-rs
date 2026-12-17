# 背景（后置）：外壳 - 协议 - 内核三层与 Host Ports

> 状态：**后置背景，不在本项目目标内** · 2026-12-17（随 [roadmap.md](roadmap.md) v0.3 收口）
> 关联：[roadmap.md](roadmap.md) §8（不在范围）· [embedding-contract.md](embedding-contract.md)（内核库 API 最小契约）· [wiki/decisions.md](../wiki/decisions.md)（D6、D14）
> 本文件原来的三层架构与 Host Ports 清单是「把 cordis-rs 做成 agent 产品」时的设想。**项目目标已收回到重写 dsh 的 Cordis V4**，本文件保留为将来产品化时的背景输入，不代表任何里程碑承诺；原文在 git 历史里。

## 1 一句话

cordis-rs 交付的是一个**可嵌入的 Rust 内核库**（Context / Service / Event / Fiber / Effect + loader）。「外壳 / 协议 / Host Ports」是把它做成产品时才会出现的层，不是 cordis-v4 的组成部分。

## 2 三层的关系（产品化视角，后置）

```text
外壳（Web / 桌面 / CLI / 服务）           ← 不在本项目
  │ 引擎协议（HTTP+WS / PROTO / EVT）      ← 不在本项目
cordis-v4 内核（本仓库交付）               ← 目标
  │ Host Ports（LLM / Storage / …）        ← 不在本项目
宿主环境                                    ← 不在本项目
```

- **本项目只交付中间那层**：一个 Rust 库。它不假设有 UI、不假设有网络、不含协议、不含数据库。
- 内核是纯逻辑 + loader：输入是 `Context` 树与配置，输出是服务、事件、fiber 状态与 error。日志走门面（宿主装 sink）。
- 「可嵌入」的含义是**库可嵌入**（同进程链接），不是「内建一套协议给多语言外壳用」。

## 3 Host Ports（原清单，后置）

| 原条目 | 作用 | 现状 |
| --- | --- | --- |
| `LlmProvider` | 模型调用 | 不在目标 |
| `Storage` | 会话 / 事件持久化 | 不在目标（cordis-v4 不落盘） |
| `Workspace` | 文件系统抽象 | 不在目标 |
| `ToolExecutor` | 工具执行与沙箱 | 不在目标 |
| `ApprovalPolicy` | 审批策略 | 不在目标 |
| `Secrets` | 密钥 | 不在目标 |
| `Telemetry` | 日志 / 指标 / 追踪 | 不在目标（内核只做 logger 门面，见 API-8） |
| `Clock` | 时间 | 不在目标 |

规则不变：**内核与内核插件不得直接调 `std::fs` / `std::process` / HTTP**。这条与 Host Ports 无关，是内核纪律（M1 就成立）。

## 4 不同外壳形态（后置矩阵）

| 外壳形态 | 将来怎么接 | 现状 |
| --- | --- | --- |
| Web / 服务 / SaaS | Rust 服务链接内核库 + 自定义协议 | 不在目标 |
| 桌面（Tauri 等） | 同进程链接内核库 | 不在目标 |
| 移动（Android / iOS） | 原生库 + 自建桥接 | 不在目标 |
| CLI / TUI | 同进程链接 | 不在目标 |
| IM Bot | 独立服务 + 内核库 | 不在目标 |

## 5 多运行时

一个进程可创建多个 Runtime（各自 Context / 服务 / 事件），session 路由、租户隔离、鉴权限流都在产品层。内核只保证「一个 Runtime = 一个单线程逻辑执行器」，多实例由宿主自己起。

## 6 与决策的关系

- **D6（三级嵌入架构 + Host Ports）**：后置，不再是里程碑；内核仍是可嵌入的 Rust 库。
- **D14（项目边界）**：项目目标 = 重写 dsh 的 Cordis V4；dsh 产品层不在本项目。
- **D13（协议兼容层）**：随协议面移出，问题不成立。
