# 最小 Embedding 契约（v0.1）

> M0 交付物 · 2026-12-17
> 关联：[embedding-compatibility.md](embedding-compatibility.md) · [roadmap.md](roadmap.md)
> 目的：固定「内核对外最小接口」，让 Web / 服务 / 桌面 / 移动 / CLI 外壳可以共用同一内核；M1 实现以此为骨架，不提前扩面。

## 1. Rust 库 API 最小集

原则：内核实例无全局状态；所有调用投递到单线程逻辑运行时；错误显式返回；事件通过订阅流交付。

```rust
// 创建与生命周期
Runtime::builder(RuntimeConfig::default()).build() -> Result<Runtime, Error>
Runtime::handle() -> RuntimeHandle            // clone 安全的消息句柄
RuntimeHandle::shutdown() -> impl Future<Output = ()>  // 触发 fiber 逆序清理，等待静默

// 会话（M1 最小：单会话可用；M2+ 多会话/预设）
RuntimeHandle::session_create(SessionOptions) -> Result<SessionId, Error>
RuntimeHandle::session_prompt(SessionId, UserInput) -> Result<TurnId, Error>
RuntimeHandle::session_cancel(SessionId, TurnId) -> Result<(), Error>

// 事件订阅
RuntimeHandle::subscribe(EventFilter) -> Result<EventSubscription, Error>
// EventSubscription: 流式交付结构化 Event（见 §2.2），由订阅方负责消费与背压

// 审批与工具结果
RuntimeHandle::approval_decide(ApprovalId, ApprovalDecision) -> Result<(), Error>
RuntimeHandle::register_tool(ToolSpec, ToolHandler) -> Result<ToolId, Error>

// 插件（Loader 之后的最小入口）
RuntimeHandle::load_plugin(PluginSource, serde_json::Value) -> Result<PluginId, Error>
RuntimeHandle::unload_plugin(PluginId) -> Result<(), Error>
```

最小 `RuntimeConfig` 字段（其余走 Host Ports）：`data_dir`、`workspace_dir`（若默认 Workspace 实现）、`log_level`、`plugin_dirs`。

不放进最小集的（后续里程碑）：多 agent/preset API、插件市场 CLI 协议、持久化迁移、远程/多租户控制面。

## 2. 引擎协议最小版（HTTP + WS / JSON）

### 2.1 传输与握手

- HTTP/1.1 或 HTTP/2；控制命令用 `POST /v1/...`（JSON），事件流用 `GET /v1/events`（WebSocket；可选 SSE 仅用于服务端调试）。
- 鉴权：`Authorization: Bearer <token>`（本机默认 loopback + 可选 token；服务版由外壳接入真实鉴权）。
- 版本：`X-Cordis-Protocol: 0.1`；`GET /v1/hello` 返回宿主版本、协议版本、可用能力列表。
- 错误统一：`{ "code": "...", "message": "...", "details": [...] }`。

### 2.2 命令（上行，最小集）

| 命令 | 请求体（要点） | 响应 |
| --- | --- | --- |
| `POST /v1/sessions` | `{ preset?, cwd?, title? }` | `{ session_id }` |
| `POST /v1/sessions/{id}/prompt` | `{ text, attachments?, client_turn_id? }` | `{ turn_id }`（流式结果走事件） |
| `POST /v1/sessions/{id}/cancel` | `{ turn_id }` | `202` |
| `POST /v1/approvals/{approval_id}` | `{ decision: "allow"|"deny"|"allow_for_session", reason? }` | `200` |
| `POST /v1/tools/result` | `{ tool_call_id, ok, output?, error? }`（外部工具回填可选） | `200` |
| `GET /v1/sessions/{id}` | — | 会话投影快照 |
| `POST /v1/shutdown` | `{}` | `202`（外壳关闭用途；可禁用） |

插件/市场命令（M4/M5）不纳入 0.1 最小协议，遵循 `plugin-distribution.md` 的 CLI 契约。

### 2.3 事件（下行，结构化投影）

WebSocket 消息统一信封：

```json
{ "type": "turn.delta", "seq": 42, "session_id": "s1", "turn_id": "t1", "ts": "2026-12-17T08:00:00Z", "payload": { } }
```

最小事件类型：

- `session.updated`：会话摘要/状态/usage/错误（投影）
- `turn.started` / `turn.delta`（文本或推理增量）/ `turn.completed` / `turn.failed`
- `tool.call`（工具名、参数摘要、call_id）/ `tool.result`（成功/失败、摘要）
- `approval.requested` / `approval.resolved`
- `runtime.error`（协议/内部错误，非致命）

规则：

- 所有事件带 `seq`，同一会话单调；断线重连可带 `last_seq` 续传（M1 可实现为内存缓冲；持久化后续里程碑）。
- 事件是数据，不是 HTML/UI 状态；不同外壳自行渲染。
- 不兼容变更升 `X-Cordis-Protocol` 主版本；新增事件类型为次版本。

## 3. Host Ports 最小列表

| Port | 最小方法（语义） | 默认实现（M1） | 备注 |
| --- | --- | --- | --- |
| `LlmProvider` | `stream(ChatRequest) -> Stream<ModelEvent>`；`models()` | 适配 OpenAI/DeepSeek HTTP（配置驱动） | 不把模型 SDK 编进内核；超时/取消透传 |
| `Storage` | 打开/读写 session、message、event；事务 | SQLite（data_dir） | 服务版换 Postgres；接口不暴露 SQL |
| `Workspace` | `read/write/list/resolve/stat`（带根目录约束） | 本地目录 | 服务/移动换成容器卷/受限目录 |
| `ToolExecutor` | `execute(ToolCall, CancelToken) -> ToolResult` | 本机子进程（可禁用） | 容器/远程/无 shell 场景由宿主替换 |
| `ApprovalPolicy` | `request(ApprovalRequest) -> Decision`（可异步） | 自动允许（可配置）或回调宿主 UI | headless 服务不得硬依赖 UI |
| `Secrets` | `get(name) -> Option<Secret>` | 环境变量 | 桌面可接钥匙串 |
| `Telemetry` | `log/metric/span` | tracing/slog 输出 | 导出器可替换 |
| `Clock` | `now()`（必要时的 sleep） | 系统时钟 | 测试用可控时钟 |

规则：内核不直接调用 `std::fs`/`std::process`/`reqwest`（除默认实现模块）；所有环境能力经 Port 注入，保证 Web 服务/移动/桌面可替换。

## 4. 验收（M0/M1）

- M0：契约定稿（本文件）；proto 命令/事件字段评审通过。
- M1：同一内核暴露 `RuntimeHandle` + 本地 HTTP/WS facade；能跑通 `session.prompt` 的流式事件与一次 `approval` 往返；`hello` 版本握手可用。
- 三个外壳 spike（Tauri / Axum / CLI）都只依赖本契约；任一外壳不需要改内核代码。
