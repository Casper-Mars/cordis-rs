# 模块页：Agent 契约面（P1 · dsh-core）

> P1-06（issue #93）：dsh 产品层 · 批次 1「单会话竖切」的第六个单元落成 **Agent 契约与 agent loop**
> —— 本页是 `dsh-core` 的 `agent` 模块（**8 个文件**：值 / 事件链 / 契约面 trait / 注册表与句柄 /
> 模型选择 / 两个投影定义 / 消耗工作）。建在 P1-01 之上、**不改内核既有 API**（D21；不新建 crate、
> 不加依赖、不改 `error.rs` 的 37 条码表）。
> 行为项账本在 [docs/parity-p1.md](../../docs/parity-p1.md) 的 **P106 组 33 行**（B1–B33；本页覆盖
> B1–B9、B21、B22 与 B33），差集门 `scripts/check-p1-parity-items.sh`（`EXPECTED_TOTAL=185`），
> 逐条断言在 `crates/dsh-core/tests/` 的六个新目标里（本模块的行落在 `p106_registry` 与 `p106_step`）。
> 驱动层（turn / step / inbox / 唤醒）见 [agent-loop](agent-loop.md)。

## 改哪儿

| 要改的东西 | 落点 |
| --- | --- |
| 值层：`AgentOptions` / `LiveOptions` / `ModelSelection` / `AgentStatus` / `PreStepDecision` / `RequestFinishAction` + `RequestFinishPayload` / `AssistantStreamFrame` / `AgentCancelCause` / `AgentFailure` / 两个投影的值形态 / `AgentInbox` / 执行器端口 `AgentSpawner` + 端口键 `AGENT_SPAWNER` | `crates/dsh-core/src/agent/values.rs#ModelSelection`（端口键 `crates/dsh-core/src/agent/values.rs#AGENT_SPAWNER`） |
| 事件链：`agent/*` 的产品层钩子链 `AgentEventChain`（三个派发模式 + 9 条注册面，加性补 `on_assistant_stream`）、事件载荷与名字常量、融合派发器 `agent_events`、提示词装配入口 `assemble_context_for` | `crates/dsh-core/src/agent/events.rs#AgentEventChain` |
| 契约面 trait（15 个方法）+ `Agent` = `Rc<dyn AgentFace>` + `agents_same` | `crates/dsh-core/src/agent/face.rs#AgentFace` |
| 服务键 `agents` 与注册表（`create` / `resume` / `create_from_data` / `get` / `list` / `enter` / `announce` / `set_factory` / `track_handle` / `status_of` / `set_agent_status` / `turn_boundary_of`）、`AgentHandle`（幂等 `dispose`）、`AgentFactory` + `AgentStartRequest`、`AgentStatusCell` | `crates/dsh-core/src/agent/registry.rs#AgentRegistry`（服务键 `crates/dsh-core/src/agent/registry.rs#AGENTS`；句柄 `crates/dsh-core/src/agent/registry.rs#AgentHandle`；工厂 `crates/dsh-core/src/agent/registry.rs#AgentFactory`） |
| 模型选择：`AgentModel`（`current` / `select`）、`modelSelection` v3 投影定义、`model_switch_notice` | `crates/dsh-core/src/agent/model_selection.rs#AgentModel` |
| 投影定义：`turnBoundary` v2 与纯 fold（只定义、不注册） | `crates/dsh-core/src/agent/projection.rs#turn_boundary_projection` |
| 消耗工作的账 | `crates/dsh-core/src/agent/consumed_work.rs#fold_consumed_work` |
| 行为项账本与例外 | `docs/parity-p1.md#行为项`（§9.6 的 P106 组 33 行）、`docs/parity-p1.md#例外与差异`（E1–E11） |

## 别碰哪儿

- **`agent` 不 `use` 驱动层模块**：`agent` 是契约层（值 + 事件链 + 注册表 / 句柄 / 生命周期 + 模型选择），turn / step / inbox 在 `agent_loop`；`inbox()` 回契约层的 `AgentInbox`（`LoopInbox` 实现它）。源码断言在 `crates/dsh-core/tests/p106_registry.rs#p106_b1_registry_create_get_list` 里。
- **不新增 `ErrorCode`**：`error.rs` 的 37 条 `session.*` 码表一行不改，失败沿用 P1-01 的码（映射表在 `values` 的模块文档）。
- **投影只定义、不注册**（方案 §4.6 末两行）：`turnBoundary` / `modelSelection` 的注册归驱动层的硬化模块 `crates/dsh-core/src/agent_loop/hardening.rs#AgentLoop`。
- **`agent/*` 走产品层钩子链，不走内核事件总线**（D-P1-06-02）：`cordis-core` 的 `ctx.on` **收不到** `agent/*`，监听者一律经 `AgentEventChain` 的 `on_*` 注册（走 `ctx.effect`、按 `ScopeKey` 准入）。
- **契约面是 trait（可替换）**：`Agent` 是 `Rc<dyn AgentFace>`，默认驱动（`ReactLoopAgent`）只是它的一个实现；换 driver = 换 `AgentFactory`（`AgentRegistry::set_factory`，账本 B33）。
- **`agent.ctx` 没有自己的 fiber**（账本 §10 例外 E9，errata E-8）：`create_scope` 只给作用域注解、不造 fiber；拿它注册的监听者 / 注册项随**注册方**的 fiber 摘、不随 `AgentHandle.dispose` 摘；要随 dispose 摘的消费者**自持 `Disposer`**。
- **工厂卸载序与 `track_handle`**（账本 B33，errata E-9）：`set_factory` 的清理挂在调用方 `ctx` 的 fiber 上，卸载时**先停全部活句柄、逐个等收敛、再摘工厂槽**；没调 `track_handle` 的条目走 detach 分支（只摘条目不拆句柄）。
- **`list()` 保注册序**（账本 B1）：条目表用 `Vec` 按进场序存，不按 `SessionId` 排序。
- **监听者生命期**：事件链的每个 `on_*` 与 `set_factory` 都走 `ctx.effect` 挂注册方 fiber，卸载 / HMR 重载自动摘除。
- **真生产序不在本模块**：B5 / B7 / B9 的契约面用例用替身活动体（`tests/support/diy_driver.rs`），生产序断言并进 `crates/dsh-core/tests/p1_06_ac.rs#p1_06_ac1_turn_step_inbox` 与 `p1_06_ac5_mock_llm_full_turn`（账本判法列的两段式写法）。

## 为什么

- **契约层与驱动层分开**：`agent` 只引值、不引 `agent_loop`；`agent_loop` 单向依赖 `agent` —— 没有类型环，也才有「换一个 driver 不改契约」（B33）。
- **三段生命周期**（`enter` → `announce` → 摘除）：`agent/created` 是 `serial` 派发（按注册序等完、第一个 `Err` 上抛并跳过后面的监听者）；`announce` 期间到达的摘除请求延后到派发结算后执行；配对按「已开始公告」算（`agent/disposed` 该补就补）。
- **`AgentHandle.dispose` 幂等、等同一份收敛、失败上抛**（B2）：消费者唯一能拆的句柄是 `{agent, dispose}`，工厂不另造拆法。
- **服务键 `agents` + 端口键 `agentSpawner`**：执行器端口由宿主注入、**提交时现读**（不在 `inject` 里），所以宿主在 agent-loop 之后才 `provide` 也生效；端口缺席不报错，唤醒位成 latch、`when_idle()` 兜底 inline（见 [agent-loop](agent-loop.md) 与账本 §10 E1）。
- **口径**：账本 `EXPECTED_TOTAL=185`（P101 29 + P102 22 + P103 39 + P104 29 + P105 33 + P106 33，零豁免）；`check-deps.sh` PASS 26（依赖面没动）；`dsh-core` 的测试目标 97（P1-06 新增 6 个：`p106_registry` / `p106_inbox` / `p106_step` / `p106_turn` / `p106_flow` / `p1_06_ac`）。

## 例外（不在 §9 编号里）

P1-06 的十一条（E1–E11）逐条记在 `docs/parity-p1.md#例外与差异`：执行器端口由宿主提供的 `AgentSpawner` 提交（E1）、取消不换令牌不做 `AbortSignal.any`（E2）、`save_selection` 空操作（E3）、initiator 作用域不搬（E4）、typert 协议面不做（E5）、`workspace/session-activity` / `session-stop` 不做（E6）、`agent/paused` / `agent/resumed` 不产（E7）、`SessionStartSource` 只产 `startup` / `resume`（E8）、`agent.ctx` 没有自己的 fiber（E9）、`max_parallel_tool_calls` 不进 `execute_batch`（E10）、整数温度落成 `1.0`（E11）。**E9–E11 与 errata 的 E-9…（带连字符）不是同一套编号**；**P1-05 的 E1–E13 / P1-04 的 E1–E11 是别的单元的编号**，引用时看单元。

## 相关

- [决策 D21：dsh 产品层落入本仓库（批次 1 立项为 P1）](../decisions.md)
- [驱动层的模块页：agent loop](agent-loop.md)（turn / step / inbox / 唤醒面在那一侧）
- [系统提示词装配 system-prompt](system-prompt.md)（`{{provider}}` / `{{model}}` 变量由 loop 注册；`AssembleContext` 的扩展袋由本单元填）
- 技术方案：`cordis-rs-issue93-P1-06-Agent契约与agent-loop-技术方案-v1.6.md`（§4 分层 / §5 数据模型 / §6.1–§6.14 接口契约 / §9 用例与判据 / §10.2 门禁 / 附录 A 账本 33 行 / 附录 D 例外 11 条）
- 门禁命令：`bash scripts/check-p1-parity-items.sh`、`bash scripts/check-deps.sh`、`bash scripts/lint-wiki.sh`、`cargo test -p dsh-core --test p106_registry`
