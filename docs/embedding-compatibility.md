# 嵌入与兼容性：外壳 - 协议 - 内核三层架构

> 状态：草案 v0.1 · 2026-12-17
> 关联：[technical-design.md](technical-design.md) · [plugin-distribution.md](plugin-distribution.md) · [roadmap.md](roadmap.md)

## 1. 结论

`cordis-rs` 的目标不是「一个自带 UI 的 dsh」，而是**可嵌入的 agent 内核（agent harness SDK）**：任意形态的交互外壳（Web、服务、桌面、移动、CLI、IM Bot）都能套自己的壳，内核复用。

兼容性取决于三件事，而非「能否编译进某种外壳」：

1. **headless**：内核不假设有 DOM、窗口或人点按钮。
2. **宿主能力全部通过接口注入**：模型、存储、工具执行、审批、密钥、日志由外壳/部署提供，内核不硬编码「本地桌面路径 + 本机 bash」。
3. **对外只有一个稳定的引擎契约**：事件、投影、session API、审批，任何语言的外壳都能接。

## 2. 三层架构

```
┌────────────────────────────────────────────┐
│ 交互外壳 (可替换)                            │
│ Web 前端 / 桌面 Tauri·Electron·原生 /          │
│ 移动 Flutter / 服务 API / CLI·TUI / IM Bot    │
└───────────────┬────────────────────────────┘
                │  ① 同一套引擎协议（HTTP+WS / 进程内 Rust API / C ABI）
┌───────────────▼────────────────────────────┐
│ Rust dsh 内核（cordis-rs）                    │
│ Context/Fiber/Effect · Agent loop · Session · │
│ Preset · Tool · Skill · 插件(Wasm) · 事件投影   │
└───────────────┬────────────────────────────┘
                │  ② 宿主能力接口（trait / capability）
┌───────────────▼────────────────────────────┐
│ Host ports（每个部署自己实现）                  │
│ LLM Provider · Storage · Workspace/FS ·       │
│ Tool Executor/Sandbox · Approval/Policy ·      │
│ Secrets · Telemetry · UI contributions         │
└────────────────────────────────────────────┘
```

- **内核层**：Cordis 内核 + agent 引擎（loop、session、preset、tool/skill、插件、事件投影）。
- **适配层（facade）**：同一内核暴露多种接口形态——Rust 库 API、引擎协议、C ABI（可选）。
- **外壳层**：只消费契约，不读内核内部状态，不依赖特定语言运行时。

## 3. 引擎契约（Kernel Contract）

### 3.1 三种对外形态

| 形态 | 消费者 | 说明 |
| --- | --- | --- |
| **Rust 库 API** | Rust 宿主：Tauri、Axum 服务、CLI、TUI | 最小集是 `docs/embedding-contract.md` 的 API-1 – API-17（插件作者面 + 宿主面）；同进程，零序列化 |
| **引擎协议（Wire Protocol）** | 任意语言外壳：Web 前端、Flutter、Electron、IM Bot | HTTP + WebSocket（或 JSON-RPC 2.0）；命令、事件、投影带版本号 |
| **C ABI（可选）** | Swift / Kotlin / C# / Flutter FFI | 不透明句柄 + 回调；适合不方便走 HTTP 的嵌入式场景 |

三种形态底层是同一套内核语义；协议不是内核本身，而是稳定边界。

### 3.2 协议最小集

> 最小集、优先级与命名以 [`docs/embedding-contract.md`](embedding-contract.md) 第 3 节为准（命令 PROTO-1–11、事件 EVT-1–12）。本节保留为背景：下面列的是「协议要覆盖什么」，不是 M1 就要实现的清单。

**命令（上行）**
- `session.create` / `session.prompt` / `session.control`（取消、插话、继续）
- `session.watch` / `session.events`（订阅事件流）
- `approval.decide` / `tool.result`
- `plugin.*`（安装/启用/配置，见 plugin-distribution.md）
- 配置与 preset 管理

**事件（下行，结构化投影）**
- turn 生命周期、流式文本/推理、tool call / tool result、approval_requested/decided
- session projection（标题、状态、usage、错误）
- 插件/fiber 状态与错误

**原则**
- 事件是**结构化数据**，不是 HTML 或某个 UI 的状态。
- 版本化：协议版本 + 事件 schema 版本；外壳与内核可独立升级。
- 想复用现有 dsh Web UI 或 dsh-go 客户端时，做一个**协议兼容层**（实现其 `/api` + `/api/remote.mux` + `/dsh-go/v1/*`），作为可选 facade，不绑进内核。

### 3.3 事件投影与 UI 分离

内核只产出事件与投影；每个外壳自行决定渲染（Web 组件、桌面窗口、移动 Flutter、IM 消息卡片）。UI 插件贡献使用中性 schema（如 JSON 声明），由各外壳各自渲染，不假设存在 DOM。

## 4. Host Ports（宿主能力接口）

> 最小方法与里程碑以 [`docs/embedding-contract.md`](embedding-contract.md) 第 4 节为准（PORT-1–PORT-8）；本表是背景与典型实现。

| Port | 作用 | 典型实现 |
| --- | --- | --- |
| `LlmProvider` | 模型调用（chat/completion/stream） | OpenAI/Anthropic/DeepSeek/自建/本地 |
| `Storage` | 会话、事件、记忆、投影持久化 | SQLite（桌面/移动）、Postgres（服务）、内存（测试） |
| `Workspace` | 文件系统/工作区抽象 | 本地目录、容器卷、对象存储 |
| `ToolExecutor` | 工具执行与沙箱 | 本机进程、容器、远程执行器、受限/禁用（Web 服务） |
| `ApprovalPolicy` | 工具审批 | UI 弹窗、自动规则、异步审批服务、拒绝；headless 服务必须不依赖 UI |
| `Secrets` | 密钥与凭据 | 系统钥匙串、环境变量、Vault |
| `Telemetry` | 日志/指标/追踪 | tracing、OTLP |
| `Clock` | 时间与调度 | 系统时钟、测试时钟 |

**默认实现**提供桌面/本机体验；云服务、移动端、嵌入场景替换对应实现即可。内核不得直接依赖具体实现。

## 5. 不同外壳形态的兼容矩阵

| 外壳形态 | 推荐集成方式 | 关键约束 |
| --- | --- | --- |
| **Web App** | Rust 后端服务（Axum/独立 `dshd`）；浏览器通过 HTTP+WS/SSE | 浏览器不能直接跑内核（tokio/FS/exec）；必须有后端；可复用现有 dsh Web UI（需协议兼容层） |
| **后端服务 / SaaS** | 同进程 Rust 库 或 独立 worker 服务 | 多租户隔离、鉴权、限流、每租户 sandbox、计费、审计由部署/外壳补齐 |
| **桌面 App** | **Tauri**（直接链接内核 crate）；**Electron**（Rust sidecar 或 napi-rs FFI）；原生 Swift/C#/Qt（C ABI 或 sidecar） | Tauri 最顺；macOS App Store 沙箱下 fork/exec 受限，工具执行需降级/受控 sandbox |
| **移动 App** | 同进程原生库（Android JNI / iOS xcframework / OHOS NAPI）；Linux/Android 可 sidecar | iOS 不能起子进程、不能 JIT：Wasm 插件用解释器；Flutter 侧走现有 HTTP/WS 客户端 |
| **CLI / TUI** | 直接链接内核 crate 或本机 socket | 最简单；适合开发与 CI |
| **IM Bot** | 独立服务 + 内核库；IM 适配器做消息 ↔ session/事件桥 | 与 Web 服务同构 |

**纯前端（无后端）不可行**：工具执行、文件系统、插件运行需要宿主环境；浏览器最多跑 UI + 连接远程引擎。

## 6. 多运行时、多租户与扩展

- 一个进程可创建多个 kernel runtime（各自 Context/plugin/services），session 路由到 runtime。
- 单内核是单线程逻辑 reactor：适合作「每租户/每 session 一个隔离实例」，吞吐靠多实例/多 worker，不把内核改成共享并发。
- 第三方插件统一 Wasm Component：Web/桌面/移动同一份产物；权限由宿主按 manifest 授权。
- 原生插件只用于核心内置或受信任平台专用；UI 插件贡献走中性 schema。
- 三个版本都要管：引擎协议、事件 schema、Wasm 插件 API（语义化版本 + 兼容窗口）。

## 7. 成本与非目标

必须正视的成本：

1. 现有 dsh 的 JS 插件与 Web UI 不会自动兼容；复用它们需要兼容协议层或 Port 适配。
2. 工具执行环境差异大（桌面本机 bash / 云容器 sandbox / 移动受限）：`ToolExecutor` 必须最早抽象。
3. 审批流：有 UI 的平台交互审批；服务/IM 场景需要策略审批（allowlist/自动拒绝/异步回调）。
4. 存储：会话、附件、记忆需可外置（SQLite 只适合单机），云服务要 Postgres/对象存储适配。

## 8. 验证计划

1. 定义最小契约：Rust API 最小 feature 集 + 协议命令/事件清单 + Host ports trait 列表。
2. 三个最小外壳 spike，共用同一内核：
   - **Tauri 桌面**（Rust 库 API）
   - **Axum Web 服务**（HTTP + WS 协议）
   - **CLI**（Rust 库 API）
3. 验证项：启动/停止、session prompt + 流式事件、工具审批、Wasm 插件加载、配置热重读。

对应里程碑：契约定义放 M0/M1 前置；三个外壳 spike 放 M6 之前（M3 完成后即可做最小版）。
