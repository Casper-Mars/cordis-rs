# 最小 Embedding 契约（v1.0）

> 状态：v1.0（M0 交付物）· 2026-12-17
> 关联：[embedding-compatibility.md](embedding-compatibility.md)（背景与外壳矩阵）· [parity.md](parity.md)（语义来源）· [roadmap.md](roadmap.md)（里程碑）· [technical-design.md](technical-design.md)
> 定位：**本文件是「最小集合」的唯一出处**。embedding-compatibility.md 的 §3.2 / §4 是背景清单，两者冲突时以本文件为准（核对结论见 §7）。

## 0. 结论

- 三类接口各一张最小清单：**Rust 库 API 17 条**（插件作者面 API-1–API-8、宿主面 API-9–API-17）、**引擎协议 11 条命令 + 12 条事件**（PROTO-1–11、EVT-1–12）、**Host Ports 8 个**（PORT-1–8）。每条都标了最小里程碑（M1–M6）与语义来源（parity 条目号）。
- 与 roadmap §3 的 11 项 M1 交付物逐项对得上（§5），**没有「要交付却没有接口来源」的项**；反过来，M1 里也没有把 M2+ 的东西提前塞进契约。
- **后置 11 项**（§6），每项给理由与最早里程碑；后置不是「忘了」，是「现在不做、接口先不开口子」。
- 协议最小集在 M1 只承诺 8 条命令（hello / 建会话 / prompt / cancel / 读快照 / 事件流 / 审批 / 关闭），其余协议命令都在 §6。

## 1. 范围与不变式

1. **同一内核、三种形态**：库 API 与协议共享同一套内核语义；协议是 facade，内核内部状态（Context / Fiber / Effect）不进协议。
2. **线程模型不进契约**：一个进程可以有多个 Runtime，一个 Runtime 一个单线程逻辑执行器；契约只承诺「宿主能把 !Send 的工作投到环上」（API-10），不承诺线程数。
3. **版本三件独立**：库 API（crate 语义化版本）、协议（`X-Cordis-Protocol`）、事件 schema（hello 里回 `event_schema`）。任一不兼容变更只升自己那一件。
4. **错误模型统一**：库 API 用 `Result<T, CordisError>`（`CordisError` 带稳定 `code`）；协议用 `{ "code", "message", "details" }`，HTTP 状态码与 `code` 分离（400 参数、404 不存在、409 状态冲突、5xx 内部）。
5. **事件是数据**：结构化投影，不是 HTML、不是某个 UI 的状态；渲染由外壳决定。
6. **不进契约的东西**：SQL、文件布局、模型 SDK、UI 状态、租户治理、证书与限流 —— 要么在 Port 后面，要么在部署层（§4.2、§6）。
7. **配置里不出现表达式（D9）**：配置只放静态值与默认值；运行时相关的值由 Host 服务 / Port 提供，或由 `inject` / `intercept` 传到插件代码里。

## 2. Rust 库 API 最小集

分两个使用面：**插件作者面**（`cordis-core` 与 `cordis-sdk`，写插件用）和**宿主面**（`cordis-runtime`，嵌内核用）。M1 两面的最小集都要能编译、能跑。

### 2.1 插件作者面

| 编号 | 接口（最小签名，示意） | 语义 | 语义来源 | 最小里程碑 |
| --- | --- | --- | --- | --- |
| API-1 | `Context::root()`、`ctx.extend()`、`ctx.isolate(name, label)`、`ctx.intercept(name, cfg)` | 作用域树：子上下文、隔离作用域、按服务的配置层 | K1、K2、K12 | M1 |
| API-2 | `ServiceKey<T>`、`ctx.provide(key, impl) -> Disposer`、`ctx.get(key) -> Option<&T>`、`ctx.service(name) -> Option<&dyn Any>` | 服务注册、类型化查询与字符串动态查询 | K2 | M1 |
| API-3 | `trait Plugin { type Config; fn inject(&self) -> Inject; fn apply(&self, ctx: Context, config: Self::Config) -> Result<(), CordisError>; }`、`ctx.plugin(plugin, config) -> Fiber`、`ctx.inject(deps, apply)` | 插件声明与装载；缺依赖保持 Pending；单插件失败不影响他人 | K3、K7 | M1 |
| API-4 | `ctx.effect(init: impl FnOnce() -> Disposer)`、`Disposer`（可异步清理） | 可逆 effect：注册即副作用、LIFO 清理、卸载期拒绝注册 | K5、K6 | M1 |
| API-5 | `ctx.on / once / emit / parallel / serial / bail / waterfall`，`EventOptions { prepend, global }`，`Capture` | 五种派发、context 过滤、监听归属 fiber | K8、K9 | M1 |
| API-6 | `Fiber::state() -> FiberState`、`await()`、`restart()`、`update(config)`、`dispose()` | 六态与转移；配置更新入口 | K3、K4、K10 | M1 |
| API-7 | `trait Config { fn validate(raw: &Value) -> Result<Self, ConfigError>; }` | 配置校验与默认值（volatile 标记另算，M2；配置里不放表达式，D9） | K10 | M1（最小校验）；schema / volatile = M2 |
| API-8 | `ctx.logger(name) -> Logger`（error / warn / info / debug） | 日志门面（失败可观察） | K13 | M1（门面）；exporter 注册与级别过滤 = M3 |

### 2.2 宿主面

| 编号 | 接口（最小签名，示意） | 语义 | 语义来源 | 最小里程碑 |
| --- | --- | --- | --- | --- |
| API-9 | `Runtime::builder(RuntimeConfig).build() -> Result<Runtime, CordisError>`、`runtime.handle() -> RuntimeHandle`、`handle.shutdown() -> impl Future` | Runtime 生命周期与优雅关闭（逆序清理后静默） | K4、K5 | M1 |
| API-10 | `handle.spawn_local(fut)`、`handle.run_on_reactor(closure)`、`handle.block_on(fut)` | 宿主把 !Send 的工作投到逻辑环上 | K4 | M1 |
| API-11 | `RuntimeConfig { data_dir, workspace_dir?, log_level, plugin_dirs }` | 宿主配置；其余能力走 Ports（含时钟，PORT-8） | — | M1 |
| API-12 | `handle.subscribe(EventFilter) -> EventSubscription`（交付结构化 `Event`） | 宿主侧观察投影事件（与协议同源） | K8 | M1 |
| API-13 | `handle.session_create(SessionOptions) -> SessionId`、`session_prompt(SessionId, UserInput) -> TurnId`、`session_cancel(SessionId, TurnId)`、`session_snapshot(SessionId)` | 最小会话内核（M1 只有 probe / echo agent，业务循环 M6） | — | M1 |
| API-14 | `handle.approval_decide(ApprovalId, ApprovalDecision)`、`handle.register_tool(ToolSpec, ToolHandler)` | 审批往返与工具注册入口 | — | M1 |
| API-15 | `handle.load_plugin(PluginSource, Value) -> PluginId`、`unload_plugin(PluginId)`、`list_entries()` | Loader entry 面的宿主入口 | K7、L1、L2 | M2（静态）/ M4（动态后端） |
| API-16 | `handle.reload_config()`、`handle.subscribe_entry_changes()` | 配置热重读与 entry 变更观察 | L3、L6、L11 | M2 |
| API-17 | `CordisError`、`ErrorCode`（config / lifecycle / plugin / port / protocol 分类，`code` 稳定、可机读） | 统一错误类型；协议错误由它映射 | K4 | M1 |

`RuntimeConfig` 的字段取舍：只放「宿主自己产生、内核消费」的东西；模型、存储、文件、执行、审批、密钥、遥测、时钟一律走 Ports（§4），不塞进 Config。

## 3. 引擎协议最小集

### 3.1 传输、握手与鉴权

- 传输：HTTP/1.1 或 HTTP/2；控制面 `POST /v1/...`（JSON），事件流 `GET /v1/events`（WebSocket）。SSE 只留作服务端调试，不在最小集。
- 握手：`GET /v1/hello` 返回 `{ kernel_version, protocol_version, event_schema, runtime_id, capabilities[] }`；`capabilities` 列出本 runtime 已启用的命令组，外壳据此降级，而不是猜版本号。
- 鉴权（最小）：`Authorization: Bearer <token>`。本机默认 loopback 可不开 token；对非 loopback 暴露必须开。真实鉴权 / 限流 / 审计由外壳或网关做（§6 D-11）。
- 版本头：`X-Cordis-Protocol: 1.0`；不兼容变更升主版本，新增命令或事件升次版本。
- 错误信封：`{ "code": "...", "message": "...", "details": [...] }`，与 HTTP 状态码分开（见 §1 第 4 条）。

### 3.2 命令（上行）

| 编号 | 方法与路径 | 请求体（要点） | 响应 | 最小里程碑 |
| --- | --- | --- | --- | --- |
| PROTO-1 | `GET /v1/hello` | — | 握手结果与 `capabilities` | M1 |
| PROTO-2 | `POST /v1/sessions` | `{ cwd?, title?, preset? }`（M1 的 `preset` 只接受空值，M6 才生效） | `{ session_id }` | M1 |
| PROTO-3 | `POST /v1/sessions/{id}/prompt` | `{ text, attachments?, client_turn_id? }` | `{ turn_id }`（流式结果走事件） | M1 |
| PROTO-4 | `POST /v1/sessions/{id}/cancel` | `{ turn_id }` | 202 | M1 |
| PROTO-5 | `GET /v1/sessions/{id}` | — | 会话投影快照（标题、状态、usage、错误） | M1 |
| PROTO-6 | `GET /v1/events?session_id=&last_seq=`（WebSocket） | — | 结构化事件流（见 §3.3） | M1 |
| PROTO-7 | `POST /v1/approvals/{approval_id}` | `{ decision: "allow" \| "deny" \| "allow_for_session", reason? }` | 200 | M1 |
| PROTO-8 | `POST /v1/shutdown` | `{}` | 202（外壳关闭用途，可配置禁用） | M1 |
| PROTO-9 | `GET /v1/sessions` | — | 会话列表（分页） | M2 |
| PROTO-10 | `GET /v1/config` | — | entry 树与生效配置（密钥类脱敏） | M2 |
| PROTO-11 | `POST /v1/config/reload` | `{ dry_run? }`（`dry_run` 即 `--dump-config` 等价物；输出静态组合，不求值表达式） | 生效配置或差异 | M2 |

### 3.3 事件（下行）

信封统一为 `{ "type", "seq", "session_id", "turn_id", "ts", "payload" }`；`seq` 每会话单调，断线重连带 `last_seq` 续传（M1 只在同 runtime 生命周期内、内存缓冲有效）。

| 编号 | type | 要点 | 最小里程碑 |
| --- | --- | --- | --- |
| EVT-1 | `session.updated` | 会话投影变更（标题、状态、usage、错误） | M1 |
| EVT-2 | `turn.started` | 一个回合开始，带 `turn_id` | M1 |
| EVT-3 | `turn.delta` | 文本或推理增量（`payload.channel` 区分） | M1 |
| EVT-4 | `turn.completed` | 回合完成，带结束原因 | M1 |
| EVT-5 | `turn.failed` | 回合失败，带 `code` 与消息 | M1 |
| EVT-6 | `tool.call` | 工具名、参数摘要、`tool_call_id` | M1 |
| EVT-7 | `tool.result` | 成功或失败、摘要（内核侧执行结果） | M1 |
| EVT-8 | `approval.requested` | 审批请求：`approval_id`、工具、风险摘要 | M1 |
| EVT-9 | `approval.resolved` | 决策与原因；超时按 `reason: timeout` 走同一事件 | M1 |
| EVT-10 | `runtime.error` | 协议或内部错误，非致命 | M1 |
| EVT-11 | `fiber.status` | 内核 fiber 状态与错误（无 entry 概念） | M1 |
| EVT-12 | `entry.status` | Loader entry 的初始化 / 状态 / 错误 | M2 |

### 3.4 事件规则

- 事件是数据，不是 UI 状态；外壳自行渲染。
- `seq` 断点续传：协议字段 M1 就定，持久化行为在 M2（§6 D-7）。
- 事件里不出现内核类型名（`Context`、`Fiber`、`Effect`）；需要暴露状态时用 `fiber.status` 这类投影。
- 新增事件类型是次版本变更；改已有字段语义是主版本变更。

## 4. Host Ports 最小集

### 4.1 八个 Port

| 编号 | Port | 最小方法（语义） | 默认实现（M1） | 最小里程碑 | 后置的方法与实现 |
| --- | --- | --- | --- | --- | --- |
| PORT-1 | `LlmProvider` | `stream(ChatRequest, CancelToken) -> Stream<ModelEvent>`、`models()` | 一个 OpenAI 兼容 HTTP 适配器（base_url 配置，key 经 Secrets） | M1 | 多供应商原生 SDK、embeddings、多模态、工具选择协议细节、重试与限流策略（M6） |
| PORT-2 | `Storage` | session / message / event 的 `put / get / delete`、`list_sessions`、`transaction` | 本地 SQLite（`data_dir`）；测试用内存实现 | M1 | schema 迁移版本化（M2）、Postgres 与对象存储（M5+） |
| PORT-3 | `Workspace` | `read / write / stat / list / resolve`，根目录约束、越界拒绝 | 本地目录 | M1 | 附件与产物 blob、watch（M3）、对象存储（M5+） |
| PORT-4 | `ToolExecutor` | `execute(ToolCall, CancelToken) -> ToolResult` | 本机子进程（可配置禁用） | M1 | 容器或远程沙箱（部署层）、流式输出（M6） |
| PORT-5 | `ApprovalPolicy` | `request(ApprovalRequest) -> Decision`（可异步、带超时） | 可配置 always-allow 或拒绝；需要 UI 时由外壳实现 | M1 | 策略 DSL、风险分级（M6） |
| PORT-6 | `Secrets` | `get(name) -> Option<Secret>` | 环境变量 | M1 | 钥匙串或 Vault 适配（外壳）、轮转与审计（部署层） |
| PORT-7 | `Telemetry` | `log(LogRecord)`、`span(name)`、`metric(name, value)` | tracing 输出 | M1 | OTLP 导出、采样与保留策略（部署层） |
| PORT-8 | `Clock` | `now() -> SystemTime` | 系统时钟；测试用可控时钟 | M1 | sleep 与调度（timer 插件 M3） |

规则：内核与内核插件不得直接调用 `std::fs` / `std::process` / HTTP 客户端（除默认实现模块）；环境能力一律经 Port 注入。

### 4.2 不进 Host Ports 的边界

| 项 | 为什么不是 Port | 归属 |
| --- | --- | --- |
| `PluginLoader`（内核到动态后端的 trait） | 它不是「宿主环境能力」，是内核对动态后端的抽象（design 红线 4） | 内核内部；接口随 M4（§6 D-10） |
| 内核 EventBus 与 logger 输出 | 内核 API（API-5 / API-8），不是注入点 | 内核 |
| UI contributions（中性 schema） | 需要外壳渲染契约，且内核不假设 DOM | M6（§6 D-9） |
| 认证 / 限流 / 审计 / 计费 | 属于部署与外壳治理，各部署差异极大 | 部署层（§6 D-11） |
| 租户与多会话控制面 | 内核只提供多 Runtime，路由与隔离是部署职责 | M2（列表）/ 部署层 |
| preset / profile 组合 | 是 loader / profile 层的配置数据（D10，已签认），不是宿主能力 | M6（§6 D-4） |

## 5. M1 交付物 → 契约条目映射

roadmap §3 的 11 项 M1 工项逐项落点（「语义来源」用 parity 条目号）：

| roadmap M1 工项 | 契约条目 | 语义来源 | 缺口 |
| --- | --- | --- | --- |
| cordis-core 骨架（Context / ServiceRegistry / EventBus / Fiber / Effect / ServiceKey / Plugin trait） | API-1 – API-6、API-17 | K1–K9 | 无 |
| 单线程执行器（current_thread + LocalSet，状态 !Send） | API-9、API-10 | K4 | 无 |
| Context 树：isolate / intercept | API-1 | K1、K2、K12 | 无 |
| 服务生命周期：provide / get / 类型化查询 / 动态字符串查询 / 退役收敛 | API-2 | K2 | 无 |
| DI：inject 解析、Pending、就绪自动 apply、重算 | API-3、API-6 | K3、K7 | 无 |
| Fiber 状态机：六态、restart / update / dispose | API-6 | K4 | 无 |
| Effect：generation 归属、LIFO、异步等待、卸载期拒绝、重入 | API-4 | K5、K6 | 无 |
| 事件：五种派发 + context filter + 监听归属 | API-5 | K8、K9 | 无 |
| 失败隔离与可观察 | API-8、API-17、EVT-10、EVT-11 | K7、K13 | 日志 exporter 与级别过滤在 M3（API-8 只做门面） |
| Host Ports 骨架（roadmap 写 7 个，这里 8 个） | PORT-1 – PORT-8 | — | 多出的 PORT-8 Clock：内核与日志的时间戳、测试要可控时间；新增成本是一个方法 |
| 引擎协议 facade 最小版（HTTP+WS 的 session.prompt / watch / approve + 结构化事件） | PROTO-1、PROTO-3、PROTO-4、PROTO-6、PROTO-7、PROTO-8、EVT-1 – EVT-11 | K8、K4 | 建会话、取消、读快照、关闭是「prompt 能跑起来」的最小配套 |

对照的结论：11 项全部有接口来源，**没有 M1 要交付却无契约落点的能力**。反过来，标为 M1 的契约条目也都在这 11 项里能找到出处（API-12 是「结构化事件」的宿主侧镜像，API-13 / API-14 是协议 facade 的库侧镜像）。

## 6. 后置清单（明确不做，或晚于 M1）

| 编号 | 项 | 最早里程碑 | 为什么后置 | 契约里现在怎么表述 |
| --- | --- | --- | --- | --- |
| D-1 | C ABI（第三种形态） | M6 之后 | 只在 Swift / Kotlin / C# 外壳真实出现时才需要；ABI 冻结与跨语言内存模型成本高；M6 的三个外壳 spike 用 Rust 库 + HTTP 已覆盖 | 保留为可选形态（embedding-compatibility §3.1），本契约不定义 |
| D-2 | dsh Web UI / dsh-go 协议兼容 facade（`/api`、`/api/remote.mux`、`/dsh-go/v1/*`） | M6 之后，按复用需求 | 会把内核绑到旧协议；D13 已记第一阶段不做 | 协议只保证自有稳定契约，兼容层当可选 facade |
| D-3 | `plugin.*` 协议命令（安装 / 启用 / 配置） | M4 / M5 | 依赖动态后端与分发链路；命令行契约在 plugin-distribution.md，协议不重复同一套语义 | 协议里不出现这些命令 |
| D-4 | preset 管理命令 | M6 | preset 在 loader / profile 层（D10，已签认），内核不感知 | PROTO-2 的 `preset` 字段先占位，M1 只接受空值 |
| D-5 | `session.control` 的插话 / 继续（steer / continue） | M6 | 语义依赖 agent loop 的 turn 队列 | M1 只有 `cancel`（PROTO-4） |
| D-6 | `tool.result` 客户端回填（外部工具） | M6 | 需要双向工具协议；M1 的工具只在内核侧执行（PORT-4） | 事件有 EVT-6 / EVT-7（内核侧），命令后置 |
| D-7 | 断线续传的持久化（`last_seq` 落盘） | M2 | M1 只有内存缓冲；持久化要等 Storage schema 版本化 | 协议字段 `last_seq` M1 就定，行为限同 runtime 生命周期 |
| D-8 | 多会话列表与多租户控制面 | M2（列表）/ 部署层（租户） | 内核只提供多 Runtime，路由与治理是部署职责 | API-13 只做单会话最小；PROTO-9 在 M2 |
| D-9 | UI contributions（中性 schema 的界面贡献） | M6 | 需要外壳渲染契约，内核不假设 DOM | 不进契约 |
| D-10 | 动态后端接口（`PluginLoader`、WIT bindings、cdylib ABI） | M4 | 内核只留边界（design 红线 4），接口形态随 wasm 运行时定 | 库 API 不暴露；内核只依赖 `PluginLoader` trait |
| D-11 | 内核级认证 / 限流 / 审计 / 计费 | 部署层 | 属于外壳与运维，各部署差异极大 | 协议只保留 Bearer token 这一层最小鉴权 |
| D-12 | 配置表达式（`!!js`）与它的转换器 | 不做 | 人已签认 D9：不做配置表达式、接受 profile 重写，转换器因此没有用途 | 配置只放静态值；环境走 Host 服务 / Port，服务走 `inject` / `intercept`，条件装载走 profile 组合 |

后置的两条原则：**能力后置不接口开口子**（不在 M1 的签名里放一个「以后填充」的字段，除非字段的数据形状已经稳定，例如 `preset`、`last_seq`）；**部署层的事不进内核**（认证、租户、限流一旦进 Port，所有外壳都要为它背实现）。

## 7. 对既有清单（§3.2 / §4）的核对

| 项 | 结论 | 处理 |
| --- | --- | --- |
| §3.2 命令清单 | 混了 M1 与 M4–M6：`plugin.*`、配置与 preset 管理、`session.control` 的插话 / 继续都不是 M1 | 本契约拆开：M1 / M2 进本文件 §3.2，其余进 §6 |
| §3.2 的 `session.watch` 与 `session.events` | 同一件事的两个名字 | 收敛为 `GET /v1/events`（PROTO-6） |
| §3.2 的事件命名（`approval_requested/decided`、`tool call / tool result`） | 与命令的 dot-case 不一致 | 统一 dot-case（EVT-6 – EVT-9） |
| §3.2 缺的项 | 版本握手、错误信封、`seq` 与续传、`approval` 的决策枚举与超时、`cancel` 的 turn 粒度 | 补进 §3.1 – §3.4 |
| §4 的 8 个 Port | 够用；roadmap M1 只列 7 个（无 Clock） | 保留 Clock（PORT-8），理由见 §5；余 7 个与 roadmap 一致 |
| §4 未列的边界 | `PluginLoader`、UI contributions、认证与租户常被误当成 Port | 写进 §4.2 |
| §3.1 的三种形态 | C ABI 列在第 3 位却没有里程碑 | 进 §6 D-1，形态保留、本契约不定义 |
| §3.2 没有字段级内容 | 只有名字：没有请求 / 响应字段、错误模型、版本握手、序号与续传 | 本契约 §3 补齐；§3.2 降为背景清单 |

## 8. 验收与变更规则

- **M0**：本文件定稿；三类清单每条有里程碑与语义来源；§5 无缺口；§6 每项有理由。
- **M1**：`/v1/hello` 握手可用；同一内核的库 API 与 HTTP+WS facade 都能跑通 `session.prompt` 的流式事件与一次 `approval` 往返；移除任一 Port 实现后内核仍能编译（design 红线 6）。
- **三个外壳 spike**（Tauri / Axum / CLI）只依赖本契约，任一外壳不需要改内核代码。
- **变更规则**：新增命令或事件要同时改本文件与 embedding-compatibility.md 的指针；改已有字段语义升协议主版本；Port 方法只增不改（新增必须带默认语义或标为必需）。
- **与决策的关系**：**D9 已由人签认（2026-12-17）：不做配置表达式、接受 profile 重写**（wiki/decisions.md）；契约因此不含任何表达式能力（§6 D-12），环境值走 Host 服务 / Port、服务值走 `inject` / `intercept`、条件装载走 profile 组合。**D10 已由人签认（2026-12-17）：preset 留在 loader / profile 层**——内核 API 里不出现 preset 概念，preset 的管理命令仍在 §6 D-4（M6），§4.2 把它列进「不进 Host Ports 的边界」。**D11 不是独立决策**：动态插件与市场按 roadmap M4 / M5 的门槛走（D-3 / D-10 随之，需要时才做）；**D12 宿主已定 Rust**；**D13 暂时不做 dsh Web UI 协议兼容层**（D-2 保持后置）。
