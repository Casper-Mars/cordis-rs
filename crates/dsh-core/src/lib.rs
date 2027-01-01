//! # dsh-core
//!
//! dsh 产品层（P1，D21）的会话定义层：单 crate 多模块，建在 M1–M5 的内核之上、**不改内核既有 API**
//! （P1-01 方案 §4.1 / §4.4 / §5 / §6.7 附录 A·B·C.1·C.2；P1-02 方案 §4.1 / §6）。
//!
//! | 模块 | 职责 |
//! |---|---|
//! | [`error`] | 统一错误类型 [`DshError`] 与 `session.<reason>` 错误码表（§6.7 全表，37 个码） |
//! | [`values`] | 值类型：`Message` / `ContentBlock` / `MessageSource` / `ToolSchema` / `TokenUsage` / `CallConfig` / `EpochHeader` / `AssistantStreamRecord` |
//! | [`scope`] | 作用域键与父链、`scope_of` / `create_scope`、路由准入谓词（无业务字段） |
//! | [`session`] | 会话的纯定义：66 词表、`SessionId` / `SessionSeq` / `SessionLogOffset`、会话头与继承切点、事件信封、14 个核心 payload、校验器、表面折叠（`fold_surface`）与单事件派生（`derive_event_message`）、消息投影缝 |
//! | [`session_data`] | 只读 / 可写数据视图、状态表、`ctx.sessionData` 的内存 provider（P1-02 的 `with_persistence` 与选项 / 取消是加性入口） |
//! | [`session_store`] | `Session` 的 append / derive / request_header / request_context / tool_history、`ctx.sessions` 与生命周期 + 四个 `session/*` 事件 |
//! | [`cancel`] | 取消原语：`CancelToken` / `CancelReason`（P1-02 §6.1；全 crate 唯一的一份） |
//! | [`session_persistence`] | 持久化接缝（P1-02 §6.2）：`sessionPersistence` 服务键、`SessionPersistence` / `SessionHandle` / `SessionDeletionReservation` 全接口面、选项（带取消）与 8 个新码的拒绝面构造 |
//! | [`session_persistence_jsonl`] | JSONL 后端（P1-02 T2–T6）：文件访问注入接缝 `JsonlFileStore`（`StdJsonlFileStore` 是全 crate 唯一直接碰文件系统的实现）、行型与 RLE、路径布局与世代拒绝序、不压缩 / zstd 两档扫描与帧结构、关系账本、写租约与删除预约、会话面（`stat` / `list` / pending）、写入面（惰性落盘 / 追加 / 失败回滚与失败闩 / fsync）与 live 路由插件；历史世代照拒（迁移另立卡） |
//! | [`session_data_persisted`] | 持久 SessionData（P1-02 T5 / T6）：`create` / `open(Read)` 与 `open(Write)` / `flush` / `close` 句柄绑定、live 收尾的 closers 与 fork（`parentSource` 的前缀读取 + 表面回放先于落字节） |
//! | [`session_projection`] | 投影接缝（P1-02 T7）：服务端注册表 `sessionProjections`（注册挂 effect、一致快照读 `as_of_seq` + 每键 `StateMeta`、卸载后读拒、**零内置定义**；`wire` / `summary` 只保形不消费） |
//! | [`session_checkpoint_policy`] | 检查点策略（P1-02 T7）：三个边界入口 `before_model_request` / `before_tool_dispatch` / `before_step`（= 取消检查 → `ctx.sessions.flush` → 取消复查 → 计数，fail-closed）与服务 `sessionCheckpointPolicy`；三处接线点留给 P1-03 / P1-05 / P1-06 |
//! | [`llm`] | LLM 契约面（P1-03 T1）：Provider 中立的值（7 种 chunk / finish reason / `LlmFailure` + 24 码 / 重试策略 / 请求与模型元数据）、端口（`LlmAdapter` / `ChunkSink` / `StreamGate`）与 `llm` 服务（`LlmRuntime`：路由注册表 + 请求前闸门链 + `prepare_call` + 失败归一） |
//! | [`llm_checkpoint`] | 请求前闸门的适配器（P1-03 T1）：`CheckpointGate` 实现 `llm::StreamGate`、调 P1-02 的 `before_model_request`（fail-closed，同步驱动是模块内私有函数）；插件把闸门挂进 `ctx.llm` |
//! | [`llm_deepseek`] | DeepSeek 适配器（P1-03 T4）：Messages API 的 wire 形状与端点根、连接事实与端点安全（`allow_insecure_http`）、两个内置模型与 `resolve_model` 的能力字段、回放信封 `deepseek-messages` v1 的造与读、字节级 SSE 分帧、事件 → 7 种 chunk 的状态机、请求序列化、HTTP 与 in-band 失败归一（含 `Retry-After` 与响应身份）与 `DeepSeekAdapter`；**不含凭据实现**（在 `llm_deepseek_api_key`）与重试循环（在 `llm_retry`） |
//! | [`llm_deepseek_api_key`] | 凭据与连接事实（P1-03 T5）：环境变量取 key、注入 `x-api-key`、没设 → `MISSING_CREDENTIAL` / 空值 → `INVALID_CREDENTIAL`（消息含变量名与 provider、**不含 key 值**）、连接端点的选项与 `DeepSeekApiKeyProvider` / `DeepSeekApiKeyPlugin` |
//! | [`llm_retry`] | 按 provider 路由的重试（P1-03 T6）：`llm/retry` 与 `llm/retry-started` 的持久载荷形状（两种 `mode` 的 union、`RetryId`、严格读回）、`policy_key` 转发 `llm::retry_policy` 的 `ResolvedRetryPolicy::policy_key`（整数值退避写整数字面量，跨语言键串相等）、`plan_retry` 纯决策（可重试码 / 次数上界 / `providerRetryAfterMs` 优先与上界 / 指数退避 + 对称抖动 / 注入随机与 `RetryId`）、`RetryState` 状态账与 `apply_llm_retry_event`（按 `(provider, policyKey)` 计次、`step/start` 与 `turn/end` 清零、重放幂等；投影键 `llmRetry` / `stateVersion 1`）；等待与事件 append 归 P1-06，不碰网络 / timer / 投影注册 |
//! | [`token_meter`] | 可重放计量（P1-03 T7）：固定启发式（4 字符/token、块开销 4、角色开销 4、文本按 **UTF-16 码元**计长）、`tokenMeasurement` 投影单位（`stateVersion 2`）、表面折价、基线三分支（usage 锚 / 估算 / none）与 `TokenMeter` 服务（`measure` / `estimate_message`）；只做上游 `measure` 那一面（分项 / 上下文压力 / 路由定价不做） |
//! | [`tool_registry_native`] | 原生工具根注册表（P1-05 T2）：`NativeRegistryConfig`（`allow` 名单：省略 = 全给 / 空列表 = 一个不给，`Some([]) ≠ None`）与 `NativeToolRegistryPlugin`（插件名 `native-tool-registry`、`inject = ["tools"]`；把 `NativeToolRegistry` 按 `allow` 名单装进 `ctx.tools.set_root`，卸载 ⇒ 根卸载且槽留在根表里） |
//! | [`tool_registry_ptc`] | PTC 注册表接口面（P1-05 T5 / AC5，**只接口**）：`RUN_CODE_NAME`（`pub use` 转出 `tools` 的同一条常量）、`PtcConfig`（缺省 1024 / 10）、`PtcToolRegistryOptions` / `PtcToolRegistry`（可构造，`program_entry()` 恒 `Err(PtcNotImplemented)`）、`PtcProgramRuntime` 端口、`PtcDispatchStartEventData` / `PtcDispatchEventData` 两个 dispatch 载荷与 `PTC_DISPATCH_LOG_EVENT`、`CodeRunErrorCode`、`PtcNotImplemented`（`into_tool_failure()` ⇒ `CODE_RUN_UNAVAILABLE`）、`json_schema_to_ts` / `render_tools_sdk`（恒 `Err`）；PTC 运行时 / 绑定条目 / `tools/ptc-dispatch-log` 的派发全留批次 2（账本 §10 例外 E9） |
//! | [`tools`] | 工具注册与执行管线（P1-05 T1–T4）：[`tools::definition`]（`ToolDefinition` / `ToolOutputDefinition` / `ToolGuidance` / `define_tool` / `try_define_tool` / `project_tool_schema`，纯构造、不装插件）、[`tools::json_schema`]（8 约束 + 4 注解的闭环关键字表、`assert_supported_schema` / `validate_value` / `is_lossless_json`）、[`tools::result`]（结果与失败形状、六个规范结果构造、成功值的归一、`ToolErrorCode` 14 码 + `ToolFault` / `CompositionFault`）、[`tools::execution`]（`ToolCallContext` / `ToolExecution` / `ToolRunContext` / `StepDeclarations`、四类决策枚举、`shape_arguments` / `validate_arguments`）、[`tools::layers`]（可见性模型：`ToolLayers` / `ToolLayer` / `ToolRestriction` / `compile_restriction` / `RUN_CODE_NAME`）、[`tools::registry`]（`ToolRegistry` 端口 + `NativeToolRegistry`）、[`tools::service`]（`ToolsService` 门面：`register` / `include` / `restrict` / `guard` / `set_root` / `on_change` / `get` / `get_all` / `diagnostics` / `execute_call` / `execute_batch` 与 `ToolsPlugin`，服务键 `tools`、五个事件常量 `HOOK_*`）、[`tools::hooks`]（三个 waterfall 与一个 emit 的产品层钩子链：`PreToolHook` / `ExecuteHook` / `PostToolHook` / `ToolResultObserver`）、[`tools::approval`]（`APPROVAL` 服务键 + `ApprovalPort` 审批闸门缝，只留缝）、[`tools::pipeline`]（`ToolExecutionSource` 端口 + `ToolExecutionPipeline` 的三阶段 `prepare` / `dispatch` / `complete`）、[`tools::clock`]（`ToolClock` / `SystemToolClock` / `ToolDeadline` / `deadline_for`）、[`tools::batch`]（顺序 `execute_batch` 批结算与 `tool/call`·`tool/result` 落日志，只认 `CallExecutor` 端口）、[`tools::checkpoint`]（`ToolsCheckpointPlugin`：`tools/execute` 包裹层接 P1-02 的 `before_tool_dispatch`，fail-closed）；根注册表的插件在 `tool_registry_native`、PTC 接口面在 `tool_registry_ptc`；`error.rs` 的 37 条码表一行不改（工具侧是第三个错误族） |
//! | [`system_prompt`] | **系统提示词装配**（P1-04）：本卡（T1）先落值层与纯算法层——值（段 / context / 装配面 / 渲染面 `RenderedSection` / `source.sections` 记录 `SectionState` / 投影状态 `SectionAdmissions` / 有序变量表 `PromptVariables`）、`PromptFault`（19 变体 + 逐条文案）、段序常量表（33）/ context 序常量表（8）+ UTF-16 码元名序 `compare_names`、严格插值 `interpolate`（四类报错）、三个渲染函数（`render_prompt` / `render_context_sections` / `join_context_sections` / `render_context_snapshot`）、工具序纯决策（`validate_tool_order` / `order_tools` / `TOOL_ORDER_REST`）与准入纯决策（`assemble_system_admission` / `assert_distinct_sections` / `SystemPromptSource` 读写）；注册表面、服务与装配管线、工具桥、投影归后续卡（方案 §4.1 / §10.3） |
//! | [`agent`] | **Agent 契约面**（P1-06 T1 / P1-06 AC1 的契约面）：值（`AgentOptions` / `LiveOptions` / `ModelSelection` / `AgentStatus` / `PreStepDecision` / `RequestFinishAction` + `RequestFinishPayload` / `AssistantStreamFrame` / `AgentCancelCause` / `AgentFailure` / `AgentInbox` / 执行器端口 `AgentSpawner` + `AGENT_SPAWNER`）、`agent/*` 的产品层钩子链 `AgentEventChain`（不走内核事件总线）、契约面 trait `AgentFace` / `Agent` / `agents_same`、服务键 `AGENTS`（`agents`）与 `AgentRegistry`（`create` / `resume` / `create_from_data` / `get` / `list` / `enter` / `announce` / `set_factory` / `track_handle`）/ `AgentHandle`（幂等 `dispose`）/ `AgentFactory`、`AgentModel` + `modelSelection` v3 投影、`turnBoundary` v2 投影、`fold_consumed_work`；`src/agent/` **8 个文件**；账本 P106-B1…B9 / B21 / B22 / B33，例外见 §10 的 E1–E11（本模块相关：E1 / E4 / E9） |
//! | [`agent_loop`] | **默认 driver 的耐久面**（P1-06 T2–T5）：值（`InboxSplice` / `InboxState` / `Phase` / `PreparedStep`）、`inbox` 投影（键 `inbox` / v3）的纯 fold + 定义 + 命令面 `LoopInbox`、唤醒面 `LoopControl`（唤醒位 + 提交给 `AgentSpawner` + latch 重放 + `when_idle` 的 inline 兜底 + 维护期）、默认驱动 `ReactLoopAgent` / `ReactLoopFactory`（turn / step 主循环）、runtime-context 快照（一律 append）、assistant-stream 帧与结算、硬化面 `AgentLoop` 服务 + 插件（四个投影注册 / `{{provider}}` / `{{model}}` 变量 / 时钟与执行器两个现读端口；服务键 `AGENT_LOOP`）、内建监听者（模型切换通知 / 重试 `retry_listener`）、`RetryWait` 端口 + `RetryEngine`、失败补 tool result；`src/agent_loop/` **10 个文件 + `driver/`**；账本 P106-B10…B20 / B23…B32，例外 §10 的 E1 / E2 / E4 / E7 / E10 / E11 |
//! | [`agent_default_model`] | **部署默认模型**（P1-06 T5，只读）：`AgentDefaultModelConfig`（`provider` / `model` 必填非空、`reasoning_effort` 可缺省）、`AgentDefaultModel`（`current_selection()` 构造时映射并缓存、`save_selection()` 空操作，例外 E3）、`AgentDefaultModelPlugin` 与服务键 `AGENT_DEFAULT_MODEL`（`agent_default_model`）；配置由部署装配注入，不读 env、无全局单例；账本 P106-B30 |
//! | [`fs`] | 文件系统接缝（P1-07 T1）：值（`FsTarget` / `FsVersion` / `FsObservation` / `FsInfo` / `FsPathInfo` / `FsDirEntry` / `FsWriteIntent` / `FsWriteOutcome` / `FsEditOutcome` / `FsDeleteOutcome` / `FsMoveOutcome` / `FsRegularRead`）+ 16 个 `FS_*` 码与 `FsFault` + `FileSystem` trait（**21 个方法 = 16 必须实现 + 5 默认实现**；`watch` 走默认拒绝）+ 四条产品层钩子链（`fs/write-intent` / `fs/edit-intent` / `fs/delete-intent` / `fs/observed`；注册签名 `ctx: &Context` + `Result<Disposer, CordisError>`，label 形如 `fs.onWriteIntent()`）+ errno 归类 + 服务键 `FS`（`fs`）；`use` 面四处：`cancel::CancelToken` / `sandbox::{SandboxMode, SandboxExecutionPolicy}` / `fs_patch::PatchHunk` / `error::DshError`，不 `use` 任何服务模块；`FsHookChain` 的实例归属 **P1-13 定**（P1-07 的 `fs_local` / `fs_sandbox` 都不查询也不发射这四条链） |
//! | [`fs_patch`] | 补丁纯算法（P1-07 T8）：统一 diff 文本 → `PatchOperation` / `PatchHunk`（`parse_patch`）、`PatchHunk` → 新文本（`apply_hunks`）与 `HunkApplyFailure` / `ApplyHunksResult`；不碰盘、不 `use` 任何服务模块（I17） |
//! | [`fs_local`] | 本地后端（P1-07 T2）+ 插件 `fs-local`：目标解析（realpath 身份 + 缺失后缀 + `~` 展开）、读面（`read_text` / `stream_text` / `read_bytes` / `read_byte_range`）、`stat` / `lstat` / `list_dir`、写 / 改 / 删 / 移动 / 补丁（守卫先于动作 + 原子发布：同目录 staging + `rename` / `hard_link`）、版本令牌（`dev:ino:size:mtime_ns:ctime_ns`）、行尾归一、diff basis、取消检查点、配置两字段（`cwd` / `diffBasisMaxBytes`）；`watch` 走 trait 默认拒绝（E1） |
//! | [`fs_sandbox`] | 写围栏装饰器（P1-07 T5）+ 插件 `fs-sandbox`（`inject = sandboxPolicy`）：包一个 `LocalFileSystem`，六个变更入口先 `checked_target`（`danger-full-access` 直通 / `read-only` 拒 / `workspace-write` fresh 重解析后按 `writable_roots` 判包含）；`sandbox_mode()` = 部署默认模式；`is_path_under`（词法快路径 + `(dev, ino)` 身份回溯）；读面直通（I5）；被拒 ⇒ `FS_SANDBOX_DENIED` + `cannot write "<display>": file access denied under <mode> mode` |
//! | [`sandbox`] | 沙箱接缝（P1-07 T3）：`SandboxMode` 3 值 / `ConfinedSandboxMode` 2 值 / `SANDBOX_RUNNERS` 4 值闭集、`SandboxProvider` trait（`confine` / `describe`；P1 的两个方法都不读 `cancel`，E18）、`SandboxExecutionPolicy` / `SandboxPolicy` / `ConfinedArgv` / 四种错误类型、roots 三个函数（`canonical_path` / `workspace_writable_roots` / `writable_roots`）、三个诊断函数、升级词汇（`WIDER_MODES` / `validate_escalation_args` / 三条模型可见文案 / `ESCALATION_SCHEMA_FIELDS` / 4 码）、`bwrap_profile_args`；值 + trait + 纯函数，除 `crate::session::SessionId`（值类型，I2 例外）外不 `use` 任何 session 项、不 `use` 任何服务模块 |
//! | [`sandbox_local`] | 平台后端（P1-07 T4）+ 插件 `sandbox-local`：平台链（`linux` ⇒ `[bwrap]`、`macos` ⇒ `[seatbelt]`、其余 ⇒ 空；只认 `std::env::consts::OS` 的拼写，不做 `darwin` / `win32` 别名、不建 `sandbox::platform`）、单候选链**不探针**且选择只缓存一次、`confine` 返回 argv（runner + profile + `--` + 调用方 argv）+ enforcement + 方言 + 失败规则、`describe`、Seatbelt profile、config 三字段校验（`runnerCommand` / `runnerFailureSignatures` / `probeTimeoutMs`）、`runnerCommand` 覆写；不引进程 API（P1 不 spawn，I8） |
//! | [`sandbox_policy`] | 策略服务（P1-07 T6）+ 插件 `sandbox-policy`：`SandboxPolicyService`（服务键 `sandboxPolicy`）的 config 三字段（`mode` / `workspaceRoot` / `additionalWritableRoots`）、`resolve` 四级优先序（显式 mode > 执行令牌 > 会话最后一条 `sandbox/mode` > 部署默认）、会话目录来源（端口 `SANDBOX_WORKSPACE_ROOT` → 头 `cwd` → 配置 root）、`register_writable_root(ctx, session, dir)` / `register_execution_mode(ctx, token, mode)`（`ctx: &Context` 是**调用方**、`effect` 挂调用方 fiber；`ExecutionModeToken` / `RegisterWritableRootError`）、`set_sandbox_mode`（`sandbox/mode` 恰一条、非表面）+ `sandboxMode` 投影（v1）+ `sandbox:policy` 上下文段（order 110） |
//!
//! ## 边界
//!
//! - **依赖方向**：只向上依赖 `cordis-core`（+ `serde` / `serde_json` / `zstd`）；不含 `cordis-loader` /
//!   `cordis-runtime` / `cordis-wasm` / tokio / wasmtime / notify（`scripts/check-deps.sh` 断言）。
//! - **本单元不落**：世代与迁移链（v0→v4，另立卡：历史世代照拒 `session.format_unsupported`）、
//!   消息投影的内置定义（批次 2）、客户端 `wire` / `summary`（评审定不做）。
//! - **服务名**：`sessions` / `sessionData` / `sessionPersistence` / `sessionProjections` /
//!   `sessionCheckpointPolicy` / `llm` / `tokenMeter` 七个服务键分别在 `session_store` / `session_data` /
//!   `session_persistence` / `session_projection` / `session_checkpoint_policy` / `llm`（`service.rs` 的
//!   `LLM`）/ `token_meter`（`TOKEN_METER`）定形（§6.1 / §6.2 / §6.5 / §6.6）；之后的单元各自加键：
//!   P1-04 的 `systemPrompt`（`SYSTEM_PROMPT`）、P1-05 的 `tools`（`TOOLS`）、P1-06 的 `agents`（`AGENTS`；
//!   另有端口键 `agentSpawner`）、`agent_loop`（`AGENT_LOOP`；时钟端口键 `agentLoopClock`）与
//!   `agent_default_model`（`AGENT_DEFAULT_MODEL`）。
//! - 模块与骨架由 P1-01 / T1 定形（D-P1-01-14）：后来者只加模块、不改已有模块的对外导出。

#![deny(missing_docs)]
#![deny(missing_debug_implementations)]
#![deny(rustdoc::broken_intra_doc_links)]
#![forbid(unsafe_code)]

pub mod agent;
pub mod agent_default_model;
pub mod agent_loop;
pub mod cancel;
pub mod error;
pub mod fs;
pub mod fs_local;
pub mod fs_patch;
pub mod fs_sandbox;
pub mod llm;
pub mod llm_checkpoint;
pub mod llm_deepseek;
pub mod llm_deepseek_api_key;
pub mod llm_retry;
pub mod sandbox;
pub mod sandbox_local;
pub mod sandbox_policy;
pub mod scope;
pub mod session;
pub mod session_checkpoint_policy;
pub mod session_data;
pub mod session_data_persisted;
pub mod session_persistence;
pub mod session_persistence_jsonl;
pub mod session_projection;
pub mod session_store;
pub mod system_prompt;
pub mod token_meter;
pub mod tool_registry_native;
pub mod tool_registry_ptc;
pub mod tools;
pub mod values;

pub use error::{DshError, ErrorCode};
