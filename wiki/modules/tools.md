# 模块页：工具注册与执行管线（P1 · dsh-core）

> P1-05（issue #92）：dsh 产品层 · 批次 1「单会话竖切」的第五个单元落成**工具注册与执行管线**
> （`dsh-core` 的 `tools` 值 / 纯算法 / 端口 / 服务四层 + `tool_registry_native` 原生根注册表 +
> `tool_registry_ptc` 接口面），建在 P1-01 / P1-02 / P1-03 之上、**不改内核既有 API**（D21）。
> 行为项账本在 [docs/parity-p1.md](../../docs/parity-p1.md) 的 **P105 组 33 行**（B1–B33；本页覆盖全组），
> 差集门 `scripts/check-p1-parity-items.sh`（`EXPECTED_TOTAL=123`），逐条断言在 `crates/dsh-core/tests/`。

## 改哪儿

| 要改的东西 | 落点 |
| --- | --- |
| 工具定义（7 个字段、`define_tool` 链式构造、输出声明 `{ schema, render }`、模型可见投影 `project_tool_schema`） | `crates/dsh-core/src/tools/definition.rs#ToolDefinition`、`crates/dsh-core/src/tools/definition.rs#define_tool` |
| JSON Schema 闭环关键字表（8 约束 + 4 注解）与值校验（违规按遍历序） | `crates/dsh-core/src/tools/json_schema.rs#assert_supported_schema` |
| 结果与失败形状（六个规范结果构造、成功值归一、`ToolErrorCode` 14 码 + `ToolFault` / `CompositionFault`） | `crates/dsh-core/src/tools/result.rs#ToolOutcome` |
| 执行上下文 / 决策枚举 / 步声明 / 参数整形 | `crates/dsh-core/src/tools/execution.rs#ToolCallContext` |
| 可见性模型（近者遮蔽、限制求交、本层豁免、`RUN_CODE_NAME` 保留名） | `crates/dsh-core/src/tools/layers.rs#ToolLayers`、`crates/dsh-core/src/tools/layers.rs#RUN_CODE_NAME` |
| 注册表端口与原生实现（替换契约 5 条） | `crates/dsh-core/src/tools/registry.rs#NativeToolRegistry` |
| 服务面 `ctx.tools`（`register` / `include` / `restrict` / `guard` / `set_root` / `on_change` / `get` / `get_all` / `diagnostics` / `execute_call` / `execute_batch`、五个事件常量） | `crates/dsh-core/src/tools/service.rs#ToolsService`（服务键 `tools`：`crates/dsh-core/src/tools/service.rs#TOOLS`） |
| 五个事件的产品层钩子链（注册序 + 按 `ScopeKey` 准入 + `next()` 委托 + 观察者失败隔离） | `crates/dsh-core/src/tools/hooks.rs#HookChain` |
| 三阶段管线（`prepare` / `dispatch` / `complete`，只认 `ToolExecutionSource` 端口） | `crates/dsh-core/src/tools/pipeline.rs#ToolExecutionPipeline`、`crates/dsh-core/src/tools/pipeline.rs#ToolExecutionSource` |
| 审批闸门缝（`APPROVAL` 服务键 + `ApprovalPort`，只留缝不实现） | `crates/dsh-core/src/tools/approval.rs#ApprovalPort` |
| 超时（注入时钟 + 死亡线 + `deadline_for`） | `crates/dsh-core/src/tools/clock.rs#ToolClock` |
| 批结算（顺序 `execute_batch`、`tool/call`·`tool/result` 落日志、只认 `CallExecutor`） | `crates/dsh-core/src/tools/batch.rs#execute_batch` |
| 检查点接线（`tools/execute` 包裹层 → P1-02 的 `before_tool_dispatch`，fail-closed） | `crates/dsh-core/src/tools/checkpoint.rs#ToolsCheckpointPlugin` |
| 原生根注册表（`allow` 名单：省略 = 全给 / 空列表 = 一个不给） | `crates/dsh-core/src/tool_registry_native/mod.rs#NativeToolRegistryPlugin` |
| PTC 接口面（只接口：`PtcToolRegistry` / `RUN_CODE_NAME` / `PtcNotImplemented`） | `crates/dsh-core/src/tool_registry_ptc/mod.rs#PtcToolRegistry` |
| 行为项账本与例外 | `docs/parity-p1.md#行为项`（§9.4 的 P105 组 33 行）、`docs/parity-p1.md#例外与差异`（E1–E13） |

## 别碰哪儿

- **五个事件名不走内核事件总线**（账本 §10 例外 E1）：`tools/pre-execute` / `tools/execute` / `tools/post-execute` / `tools/result` / `tools/change` 挂在 `tools` 自己的钩子链上；内核 `Context::waterfall` 是同步的、`EventScope` 按 fiber 归属，搬到内核要改 `cordis-core`（AC-P1-07 不许）。
- **值层四文件不认服务**：`definition` / `result` / `execution` / `json_schema` 不 `use` `tools::service` / `pipeline` / `hooks` / `session_store`（`Session` 句柄只在 `tools` 模块根转一手；源码断言用例会红）。
- **取消令牌不被包裹层替换**（账本 §10 例外 E10）：`tools/execute` 的 `Next` 没有换 `CancelToken` 的入口，只有加性的 `with_deadline`（取更紧的两条 deadline 必须同源时钟）；调用方取消永不被摘掉。
- **判定顺序固定「取消 → 死亡线」**（账本 §10 例外 E3）：取消已触发就完全不看死亡线；体抛的失败原样保留，只有成功结果才改判 `ABORTED` / `ABORTED_BEFORE_DISPATCH`。
- **超时不建独立策略包**（账本 §10 例外 E2）：`timeout_ms` 在工具定义上，时间源是注入的 `ToolClock`，到点由管线在协作点判定；读 `timeout_ms` 的地方只有 `deadline_for` 与 `project_tool_schema` 的剔除。
- **批顺序执行、只认 `CallExecutor`**（账本 §10 例外 E7 / E13）：不并行、不分组；批级 `Err` 只有两种（缺会话 / 落日志失败，都是 `Invariant`），失败丢已完成调用的结果（无 `partial`）。
- **两层失败不混**：注册表面只回 `CompositionFault`；服务面一律 `ToolFault`（`ToolFault::Composition(f)` 把组合失败原样带下去）；没有活根回 `ToolFault::RegistryUnavailable`，根卸载后**不落到别的根**（例外 `NotComposable`）。
- **`error.rs` 的 37 条 `session.*` 码表一行不改**：工具侧是第三个错误族（`ToolErrorCode` 14 码，大写词）；不改 session v4 形状与 66 词表。
- **依赖面不动**：`dsh-core` 仍只依赖 `cordis-core` + `serde` / `serde_json` / `zstd`（`scripts/check-deps.sh` PASS 26，一条不改）；不新建 crate、不加依赖。
- **`restrict` 的文案与上游不同**（账本 §10 例外 E12）：只点名未知名字、不列已知继承工具清单；保留名报文写 `tool name "run_code" is reserved and cannot be allowed`；行为一致（构造期 `Err`）。

## 为什么

- **四层分开（值 / 纯算法 / 端口 / 服务）**：值层只有数据与 `derive`、纯算法不读时钟不查服务、端口是管线唯一的对外依赖（`ToolExecutionSource` 六方法），所以 `pipeline` 不认 `service` 也没有环（方案 §4.2 规则 ① / D-P1-05-19）。
- **服务是门面**（D-P1-05-21）：`ToolsService` 不写判定规则，可见性 / 限制 / 根解析都在 `layers` 与 `registry`；`tools` 的 `include` 读源的活视图，名字与层的先后是契约（`get_all` 注册序在前、被包含条目的包含序在后）。
- **审批只留缝**（P1-09 提供 `ApprovalPort`）：没有审批服务时 `ask` 按 `Unavailable` 拒绝（`APPROVAL_UNAVAILABLE`），fail-closed 而不是静默放行；审批服务从 `tools` 自己的 `ctx` 解析，提供方要挂在 `tools` 能解析到的层。
- **检查点是独立插件**（D-P1-05-10）：不挂在 `tools` 服务上 —— 没装 P1-02 的插件时不能把所有工具调用都拒掉；顶层调用（有会话、无父执行）才在体落地前 flush，失败 / 取消都体零调用。
- **PTC 只落接口**（账本 §10 例外 E9）：`run_code` 入口与两个 dispatch 载荷、两个 ts 生成函数都只在接口期（恒 `Err(PtcNotImplemented)`），字段 / 派发 / `reject` 全留批次 2。
- **口径**：账本 `EXPECTED_TOTAL=123`（P101 29 + P102 22 + P103 39 + P105 33，零豁免）；`check-deps.sh` PASS 26；`check-test-shards.sh check` 的 `dsh-core` 测试目标 79（P1-05 新增 9 个：`p105_definition` / `p105_registry` / `p105_pipeline` / `p105_timeout_batch` / `p105_ptc_interface` + `p1_05_ac1_waterfall` / `p1_05_ac2_failure_result` / `p1_05_ac3_cancel_timeout` / `p1_05_ac4_visibility`）。

## 例外（不在 §9 编号里）

P1-05 的十三条（E1–E13）逐条记在 `docs/parity-p1.md#例外与差异`：工具事件不走内核事件总线（E1）、超时语义在管线内建（E2）、取消先于超时（E3）、工具定义直吃原始 JSON Schema（E4）、定义侧的呈现与内容钩子不做（E5）、执行宿主不在本期（E6）、批内并行不做（E7）、`tools/change` 的监听失败不回滚贡献（E8）、PTC 的三处留口同一格（E9）、取消令牌不被包裹层替换（E10）、`guidance` 的段注册随 P1-04（E11）、`restrict` 的两条报文措辞不同（E12）、批级失败丢 `partial` 结果（E13）。

## 相关

- [决策 D21：dsh 产品层落入本仓库（批次 1 立项为 P1）](../decisions.md)
- [上一单元的模块页：可重放计量 token-meter](token-meter.md)、[LLM 接口契约面](llm.md)
- [会话持久化 v4 JSONL](session-persistence.md)（检查点接线的 `before_tool_dispatch` 在那一侧）
- 技术方案：`cordis-rs-issue92-P1-05-工具注册与执行管线-技术方案-v1.8.md`（§4 分层 / §5 数据模型 / §6 接口契约 / §10.2 门禁 / 附录 A 账本 / 附录 D 例外）
- 门禁命令：`bash scripts/check-p1-parity-items.sh`、`bash scripts/check-deps.sh`、`bash scripts/lint-wiki.sh`、`cargo test -p dsh-core`
