# wiki 索引

设计知识层。回答三件事：**改哪儿、别碰哪儿、为什么**。
事实源：当前为 `docs/` 中的权威设计文档；代码落地后以代码为准。历史在 git log。
锚点写「路径 + # + 符号」，不写行号；`make lint-wiki` 校验锚点存活与索引一致。

## 模型与机制

| 页面 | 一句话 | 主锚点 |
|---|---|---|
| [concepts/kernel-runtime](concepts/kernel-runtime.md) | 单线程逻辑内核 + 两级插件模型；确定性顺序与可逆 effect | `docs/technical-design.md#单线程逻辑运行时` |
| [concepts/capabilities-parity](concepts/capabilities-parity.md) | 必须保留的 11 类 Cordis 能力；dsh 补丁 #6/#15/#22 是设计前提 | `docs/technical-design.md#必须保留的核心能力` |
| [modules/loader-config](modules/loader-config.md) | 配置两段式（惰性求值 + volatile）+ entry/patch 语义 | `docs/technical-design.md#惰性求值` |
| [modules/plugins](modules/plugins.md) | 五个核心插件包（group / include / timer / logger-console / hmr）+ 宿主接线九步 + 库内 smoke 与行为项差集门禁 | `crates/cordis-runtime/tests/m3_smoke.rs#ac_01_five_plugin_rows_are_active_without_module_not_found` |
| [modules/session-event-log](modules/session-event-log.md) | **P1 产品层**：会话与事件日志（`dsh-core` 的 `session` / `session_data` / `session_store`）—— 改哪儿 / 别碰哪儿 / 为什么；29 条 P101 行为项 + 差集门 | `docs/parity-p1.md#行为项` |
| [modules/session-persistence](modules/session-persistence.md) | **P1 产品层**：会话持久化 v4 JSONL（`session_persistence` 接缝 + JSONL 后端 + 持久 SessionData + 投影 / 检查点接缝）—— 改哪儿 / 别碰哪儿 / 为什么；22 条 P102 行为项 + 黄金样本 sha 门 | `docs/parity-p1.md#行为项`；`crates/dsh-core/src/session_persistence_jsonl/scan.rs#scan_plain_log` |
| [modules/llm](modules/llm.md) | **P1 产品层**：LLM 接口契约面（`llm` 的中立值 / 端口 / 服务 + `llm_checkpoint` 闸门 + `llm_retry` 决策）—— 改哪儿 / 别碰哪儿 / 为什么；P103 组 39 行里 B1–B17 / B29–B31 / B38–B39 | `docs/parity-p1.md#行为项`；`crates/dsh-core/src/llm/service.rs#LlmRuntime` |
| [modules/llm-deepseek](modules/llm-deepseek.md) | **P1 产品层**：DeepSeek 适配器（wire / SSE / 翻译 / 序列化 / replay / 失败归一）+ api-key provider + 传输实现 `dsh-transport-ureq` + 扩展点样例 `dsh-provider-echo`；P103 组里 B6 / B18–B28 / B32–B33 / B38–B39 | `crates/dsh-core/src/llm_deepseek/adapter.rs#DeepSeekAdapter`；`docs/parity-p1.md#例外与差异` |
| [modules/token-meter](modules/token-meter.md) | **P1 产品层**：可重放计量（固定启发式 / measurement 投影 / 表面折价 / 基线三分支 / `TokenMeter` 服务，只做 `measure` 那一面）；P103 组里 B34–B37 | `crates/dsh-core/src/token_meter/mod.rs#TokenMeter` |
| [modules/tools](modules/tools.md) | **P1 产品层**：工具注册与执行管线（`tools` 的值 / 纯算法 / 端口 / 服务四层 + `tool_registry_native` 原生根 + `tool_registry_ptc` 接口面）—— 改哪儿 / 别碰哪儿 / 为什么；五个事件的产品层钩子链 + 三阶段管线 + 审批闸门缝 + 超时 / 批 / 检查点接线；33 条 P105 行为项 + 差集门 | `docs/parity-p1.md#行为项`；`crates/dsh-core/src/tools/service.rs#ToolsService` |
| [modules/system-prompt](modules/system-prompt.md) | **P1 产品层**：系统提示词装配（`dsh-core` 的 `system_prompt` 一个模块、13 个文件：值 / 纯算法 / 注册表面 / 服务 / `systemSections` 投影 / 工具桥）—— 改哪儿 / 别碰哪儿 / 为什么；29 条 P104 行为项 + 差集门 + §10 的 E1–E11 例外 | `docs/parity-p1.md#行为项`；`crates/dsh-core/src/system_prompt/service.rs#SystemPrompt` |
| [modules/agent](modules/agent.md) | **P1 产品层**：Agent 契约面（`dsh-core` 的 `agent` 一个模块、8 个文件：值 / 事件链 / 契约面 trait / 注册表与句柄 / 模型选择 / 两个投影定义 / 消耗工作）—— 改哪儿 / 别碰哪儿 / 为什么；P106 组里 B1–B9、B21、B22 与 B33；§10 的 E1–E11 例外 | `docs/parity-p1.md#行为项`；`crates/dsh-core/src/agent/registry.rs#AgentRegistry` |
| [modules/agent-loop](modules/agent-loop.md) | **P1 产品层**：agent loop（`dsh-core` 的 `agent_loop` 模块 + 部署默认模型 `agent_default_model`）—— 改哪儿 / 别碰哪儿 / 为什么；唤醒面（宿主必须注入 `AgentSpawner`）与 turn·step 主循环 + inbox 投影与命令面 + 重试 / 取消 / 失败补结果；P106 组里 B10–B20、B23–B32 | `docs/parity-p1.md#行为项`；`crates/dsh-core/src/agent_loop/wake.rs#LoopControl` |
| [modules/fs](modules/fs.md) | **P1 产品层**：文件系统接缝（`dsh-core` 的 `fs` 接缝 + `fs_patch` 纯算法 + 本地后端 `fs_local` + 写围栏 `fs_sandbox`）—— 改哪儿 / 别碰哪儿 / 为什么；`fs` 的 use 面四处（含 `error::DshError`）、四条钩子链的注册签名（`ctx: &Context` + `Result<Disposer, CordisError>`）与 `FsHookChain` 归属 P1-13；72 条 P107 行为项（本页 fs 四模块覆盖 B1–B33、B63–B72；其中 `fs` 接缝 + `fs_patch` 覆盖 B1–B6、B69–B71） | `docs/parity-p1.md#行为项`；`crates/dsh-core/src/fs/provider.rs#FileSystem` |
| [modules/sandbox](modules/sandbox.md) | **P1 产品层**：沙箱接缝 `sandbox` + 平台后端 `sandbox_local`（模式 / runner 闭集、`SandboxProvider`、roots 三个函数、三个诊断函数、升级词汇、bwrap / Seatbelt profile；只认 `std::env::consts::OS` 拼写、单候选不探针、fail-closed）—— 改哪儿 / 别碰哪儿 / 为什么；P107 组里 B34–B53 | `docs/parity-p1.md#行为项`；`crates/dsh-core/src/sandbox/provider.rs#SandboxProvider` |
| [modules/sandbox-policy](modules/sandbox-policy.md) | **P1 产品层**：策略服务 `sandbox_policy`（`ctx.sandboxPolicy`：config 三字段、`resolve` 四级优先序、会话目录来源、两个注册口 `ctx` 归调用方、`sandbox/mode` 事件 + `sandboxMode` 投影 + `sandbox:policy` 上下文段）—— 改哪儿 / 别碰哪儿 / 为什么；P107 组里 B54–B62 | `docs/parity-p1.md#行为项`；`crates/dsh-core/src/sandbox_policy/mod.rs#SandboxPolicyService` |
| [modules/agent-preset](modules/agent-preset.md) | **后置**：preset 是 dsh 层的 Loader 行 + 注册服务 + 会话记录；已随 D14 移出目标 | `wiki/decisions.md#D10 preset 归属` |
| [modules/wasm-plugin-runtime](modules/wasm-plugin-runtime.md) | WIT 契约 + wasmtime 加载 + 权限/限额/热换（发布链路视角；落地页见 modules/wasm） | `docs/plugin-distribution.md#Component::from_file` |
| [modules/wasm](modules/wasm.md) | **M4 已完成（2026-12-23）：K-2 首轮复核已签（2026-12-23）：可接受（未触发）**（实现与三条退出条件已具备（T10 收尾；T12 补齐 `max_instances` 上限判定与 `auto_tick` ticker 线程）、T11 资源实测与 K-2 复核材料已交并已签）：Wasm Component 动态插件后端（改哪儿 / 别碰哪儿 / 为什么）—— WIT 契约 + wasmtime 宿主 + guest SDK + 热换回滚 + 内核零特化 | `docs/parity.md#10. Tier 2（Wasm）语义对拍` |
| [concepts/landscape](concepts/landscape.md) | 其他 cordis-rs 实现与 harness SDK 竞品；差异在插件模型与分发 | `docs/technical-design.md#背景与问题` |

## 交付与运维

| 页面 | 一句话 | 主锚点 |
|---|---|---|
| [modules/plugin-store](modules/plugin-store.md) | 插件分发数据层与 CLI（**M5 已完成（2026-12-24）**：T1–T10 十张卡全部合入项目分支 `feature/cordis-rs-4`，末张 = T9 vendored，merge `1e9e344`）：home 布局、`cordis.lock` 字段、解析器链、`cordis.manifest` 段与载荷摘要、doctor 检查表 | `crates/cordis-plugin-store/src/package.rs#embed_manifest` |
| [ops/plugin-distribution](ops/plugin-distribution.md) | M5 现行口径：构建 wasm32-wasip2、`pack` / `publish` + `wkg`（版本线 0.16.x）发布、`rscordis` 安装与 lockfile | `docs/plugin-distribution.md#wkg oci push` |
| [ops/embedding-shells](ops/embedding-shells.md) | **后置**：外壳-协议-内核三层；Host Ports；Web/桌面/移动/服务矩阵 | `docs/embedding-compatibility.md#Host Ports（原清单，后置）` |
| [../docs/embedding-contract.md](../docs/embedding-contract.md) | 内核库 API 最小契约（只含 cordis-v4；协议 / Host Ports 已移出） | `docs/embedding-contract.md#后置清单` |
| [../docs/tech/m1-kernel-design-v1.1.md](../docs/tech/m1-kernel-design-v1.1.md) | M1 内核技术方案 v1.3：Cordis V4 内核（Context/Service/Event/Fiber/Effect）+ 单线程执行器的模块、状态、接口与验收（与 M1 实现对齐） | `docs/tech/m1-kernel-design-v1.1.md#Fiber` |
| [ops/wrapup-checklist](ops/wrapup-checklist.md) | 卡收尾清单：验收后清 `/target` 的陈旧指纹目录与 `incremental`；PR 正文与账本数字（门禁 `PASS <n>` / 缺项 / 用例数）一致性检查 | `AGENTS.md#bash scripts/lint-wiki.sh` |
| [ops/roadmap](ops/roadmap.md) | M0–M5 里程碑（M0–M3 已完成；**M4 已完成（2026-12-23）**：K-2 首轮复核已签（2026-12-23）：可接受（未触发）；实现与三条退出条件已具备（T10 收尾 + T12 补齐 max_instances 上限判定与 auto_tick ticker 线程）、T11 资源实测与 K-2 复核材料已交并已签）+ **M5 已完成（2026-12-24）**（2026-12-23 由「可选 B」升为目标，D19；T1–T10 十张卡全部合入项目分支 feature/cordis-rs-4，末张 = T9，merge 1e9e344；退出条件 ① ③ 已达成、② 的签名错误挂起（验收 5））；issues #1–#7、退出条件与 kill criteria | `docs/roadmap.md#M0` |
| [decisions](decisions.md) | 已定决策 D1–D19 与未决问题；决策正文在 git log | `wiki/decisions.md#D14 项目边界` |

## 陷阱

| 页面 | 一句话 | 主锚点 |
|---|---|---|
| [pitfalls/porting-cordis](pitfalls/porting-cordis.md) | 不逐行翻译 JS；不让 JSON/.so 做主干；移动端 JIT/子进程限制 | `docs/technical-design.md#不逐行复刻 JS 实现细节` |

## 与历史的关系

`docs/` 是当前权威设计文档；本目录是导航与摘要，与 `docs/` 冲突时以 `docs/` 为准，然后回来改这里。
代码落地后，锚点从设计文档章节切换到代码符号（路径 + # + 符号），事实源切到代码。
