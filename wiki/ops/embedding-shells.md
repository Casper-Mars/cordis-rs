# 运维页：嵌入与外壳兼容

> **后置（不在本项目目标内）**：外壳-协议-内核三层与 Host Ports 属 dsh 产品层；2026-12-17 边界划定后不属本项目（`wiki/decisions.md#D14 项目边界`）。内核仍是可嵌入的 Rust 库，见 `docs/embedding-contract.md#内核库 API 最小集`。

## 三层架构

```
交互外壳（Web/桌面/移动/服务/CLI/IM）
  │ 引擎契约：Rust 库 API / HTTP+WS 协议 / C ABI
Rust 内核（headless）
  │ Host Ports（trait / capability）
宿主实现（LLM/Storage/Workspace/ToolExecutor/Approval/Secrets/Telemetry）
```

## 契约三形态

- **Rust 库 API**：Tauri/Axum/CLI 同进程零序列化；最小集见 `docs/embedding-contract.md#内核库 API 最小集`（API-1 – API-11、API-15 / API-16、API-17）。
- **引擎协议**：HTTP+WS 或 JSON-RPC；命令 session.prompt/control/watch、approval.decide、plugin.*；事件 turn/流式/tool/approval/projection，带版本。
- **C ABI**：Swift/Kotlin/C#/Flutter FFI，不透明句柄 + 回调。
- 事件是**结构化投影**，不是 HTML 或某个 UI 状态（`docs/embedding-compatibility.md#Host Ports`）。

## Host Ports

`LlmProvider` · `Storage` · `Workspace` · `ToolExecutor` · `ApprovalPolicy` · `Secrets` · `Telemetry` · `Clock`。
默认本机实现；Web 服务/移动/嵌入场景替换实现。headless 服务必须能无 UI 审批（自动规则/异步回调/拒绝）。

## 外壳矩阵

Web = 后端服务 + HTTP/WS（浏览器不能跑内核）；SaaS = 同进程/worker + 多租户治理；桌面 = Tauri 直链/Electron sidecar/原生 C ABI；移动 = 同进程原生库（Android JNI / iOS xcframework / OHOS NAPI）；CLI = 直链；IM = 服务 + 消息桥。

## 陷阱

- iOS 不能起子进程、不能 JIT → Wasm 插件走解释器（`docs/embedding-compatibility.md#不同外壳形态（后置矩阵）`）。
- macOS App Store 沙箱下 fork/exec 受限，工具执行需降级/受控 sandbox。
- 复用现有 dsh Web UI / dsh-go 客户端需协议兼容 facade，不绑进内核。

## 验收

最小契约（M0/M1）→ Tauri / Axum / CLI 三个外壳共用同一内核 spike（`docs/roadmap.md#M1`）。
