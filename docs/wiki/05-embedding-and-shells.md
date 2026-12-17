# 05 · 嵌入与外壳兼容性

> 详情：[../embedding-compatibility.md](../embedding-compatibility.md)

## 一句话

`cordis-rs` 是**可嵌入 agent 内核（harness SDK）**，不是自带 UI 的应用。兼容性 = headless + 宿主能力注入 + 稳定引擎契约。

## 三层架构

```
交互外壳（Web / 桌面 / 移动 / 服务 / CLI / IM）
        │ ① 引擎契约：Rust 库 API / HTTP+WS 协议 / C ABI
Rust 内核（Context/Fiber/Effect · Agent loop · Session · Preset · Tool · Skill · Wasm 插件 · 事件投影）
        │ ② Host Ports（trait / capability）
Host ports（LLM · Storage · Workspace · ToolExecutor/Sandbox · Approval · Secrets · Telemetry）
```

## 三种对外形态

| 形态 | 消费者 | 说明 |
| --- | --- | --- |
| Rust 库 API | Tauri / Axum / CLI / TUI | 同进程零序列化；create_runtime / session / prompt / watch / approve / register_tool / load_plugin |
| 引擎协议（HTTP+WS / JSON-RPC） | Web 前端、Flutter、Electron、IM | 命令 session.prompt/control/watch、approval.decide、plugin.*；事件 turn/流式/tool/approval/projection；带版本 |
| C ABI（可选） | Swift / Kotlin / C# / Flutter FFI | 不透明句柄 + 回调 |

- 事件是**结构化投影**，不是 HTML 或某个 UI 状态。
- 复用现有 dsh Web UI / dsh-go 客户端：需实现协议兼容 facade（`/api` + `/api/remote.mux` + `/dsh-go/v1/*`），不绑进内核。

## Host Ports

`LlmProvider` · `Storage` · `Workspace` · `ToolExecutor`（本机进程/容器/远程/受限） · `ApprovalPolicy`（UI/自动规则/异步/拒绝） · `Secrets` · `Telemetry` · `Clock`。

默认实现提供本机体验；云服务 / 移动 / 嵌入场景替换对应实现。

## 外壳矩阵

| 形态 | 推荐集成 | 约束 |
| --- | --- | --- |
| Web App | Axum / `dshd` 后端 + HTTP+WS/SSE | 浏览器不能跑内核；纯前端不可行 |
| 服务 / SaaS | 同进程库或独立 worker | 多租户/鉴权/限流/sandbox/计费/审计由外壳补齐 |
| 桌面 | Tauri 直链接内核；Electron sidecar/FFI；原生 C ABI/sidecar | Tauri 最顺；macOS App Store 沙箱下 fork/exec 受限 |
| 移动 | Android JNI / iOS xcframework / OHOS NAPI；同进程 | iOS 不能起子进程、不能 JIT → Wasm 解释器；Flutter 可走 HTTP/WS 客户端 |
| CLI / TUI | 直链接内核或本机 socket | 最简单 |
| IM Bot | 服务 + 消息↔session/事件桥 | 与 Web 服务同构 |

## 多运行时

- 一个进程可创建多个 kernel runtime（独立 Context/plugin/services），session 路由到 runtime。
- 单内核是单线程 reactor：适合「每租户/每 session 一个隔离实例」，吞吐靠多实例/多 worker。

## 验证计划

最小契约（M0/M1）→ 三个外壳共用同一内核 spike：**Tauri 桌面 / Axum Web 服务 / CLI**。
