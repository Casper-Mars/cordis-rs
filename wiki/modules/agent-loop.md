# 模块页：agent loop（默认 driver 的耐久面）（P1 · dsh-core）

> P1-06（issue #93）：dsh 产品层 · 批次 1「单会话竖切」的第六个单元落成 **Agent 契约与 agent loop**
> —— 本页是 `dsh-core` 的 `agent_loop` 模块（**10 个文件 + `driver/` 子目录**：值 / inbox 投影与
> 命令面 / 唤醒面 / 默认驱动 / runtime-context / assistant-stream / 硬化服务 / 监听者位置 / 重试 /
> 失败补结果），外带第三个模块 `agent_default_model`（部署默认模型，只读）。
> 行为项账本在 [docs/parity-p1.md](../../docs/parity-p1.md) 的 **P106 组 33 行**（B1–B33；本页覆盖
> 驱动层与默认模型的行），差集门 `scripts/check-p1-parity-items.sh`（`EXPECTED_TOTAL=185`）。
> 契约层（注册表 / 句柄 / 事件链 / 模型选择）见 [agent](agent.md)。

## 改哪儿

| 要改的东西 | 落点 |
| --- | --- |
| 值层：`InboxSplice`（命令面归一化 + 落盘严格读回两套口径）、`InboxState`（`queues` + `claim`）、`Phase`、`PreparedStep`、`cancel_reason_of` / `aborted_turn_end_reason` | `crates/dsh-core/src/agent_loop/values.rs#InboxState` |
| `inbox` 投影（键 `inbox` / v3）的纯 fold（四个分支）+ 定义 + wire 视图 + 命令面 `LoopInbox`（`AgentInbox` 的实现：splice / 认领 / 归还 / 恢复 / 三个 live 通知） | `crates/dsh-core/src/agent_loop/inbox.rs#LoopInbox` |
| 唤醒面 `LoopControl`：唤醒位 + 提交给 `AgentSpawner` + latch 重放 + `when_idle` 的 inline 兜底 + 维护期 + 取消 + `send` 的目标重分类 | `crates/dsh-core/src/agent_loop/wake.rs#LoopControl` |
| 默认驱动 `ReactLoopAgent` + 工厂 `ReactLoopFactory`：turn / step 主循环（pre-step、准入序、请求构造、推流、工具批、`turn/end` 的取值） | `crates/dsh-core/src/agent_loop/driver/mod.rs#ReactLoopAgent` |
| runtime-context 快照（链尾默认的 `user/message`）：`<system-reminder>` 包裹 + 两段 intro + 清空文案 + 闭合标签转义 + `retained` 三态（无变化不写；**一律 append**） | `crates/dsh-core/src/agent_loop/runtime_context.rs#project` |
| 一次模型流尝试的帧与结算（`AttemptSink`：同一串 chunk 同时喂 `BlockAssembler` 与 `AssistantStreamAccumulator`） | `crates/dsh-core/src/agent_loop/assistant_stream.rs#AttemptSink` |
| 硬化面 `AgentLoop` 服务 + 插件：四个投影注册、挂工厂、`{{provider}}` / `{{model}}` 变量、两个**现读**端口（时钟 / 执行器） | `crates/dsh-core/src/agent_loop/hardening.rs#AgentLoop`（服务键 `crates/dsh-core/src/agent_loop/hardening.rs#AGENT_LOOP`；端口键 `AGENT_LOOP_CLOCK`） |
| 内建监听者的位置约定：① 模型切换通知（T3）+ ② 重试决策（T4） | `crates/dsh-core/src/agent_loop/listeners.rs#retry_listener` |
| 重试面：`RetryWait` 端口 + `RetryEngine` + 内置监听者 `retry_listener`（`llm/retry` / `llm/retry-started` 的落盘与等待） | `crates/dsh-core/src/agent_loop/retry.rs#RetryWait` |
| 失败补 tool result：`recover_step_tool_results`（复用 P1-02 的 `ToolCallRecovery`）+ `aggregate_failure` | `crates/dsh-core/src/agent_loop/recovery.rs#recover_step_tool_results` |
| 部署默认模型（只读）：`AgentDefaultModelConfig` / `AgentDefaultModel` / `AgentDefaultModelPlugin` + 服务键 `agent_default_model` | `crates/dsh-core/src/agent_default_model.rs#AgentDefaultModel`（服务键 `crates/dsh-core/src/agent_default_model.rs#AGENT_DEFAULT_MODEL`） |
| 行为项账本与例外 | `docs/parity-p1.md#行为项`（§9.6 的 P106 组 33 行）、`docs/parity-p1.md#例外与差异`（E1–E11） |

## 别碰哪儿

- **宿主必须注入 `AgentSpawner`**（P1-14 包 `RuntimeHandle::spawn_local` 提供实现；端口键 `AGENT_SPAWNER`，**提交时现读**）：不注入不会报错，但会**退化到 `when_idle()` 的 inline 驱动** —— **不丢活**（唤醒位成 latch，I15），但**没有「发起即跑」**（`followup` 之后 driver 不会立刻被提交）。`spawn_local` 的实现**接受即返回 `Ok(())`、不得内联 poll 提交的任务**（`dsh-core` 不引运行时依赖，只能写成契约）。
- **`when_idle()` 只等收敛、不发起执行**：等当前活动并跟着替换工作走（`activity` 换了就接着等新的）；只有 latch 还挂着且队列有活时才**兜底 inline 驱动一次**（I15）。拆解路径要先 `end_lifetime()` 再 `when_idle()`（只等不取消会永久等；只取消不等会与在跑的写入交错）。
- **`agent/*` 收不到 `cordis-core` 的 `on`**：所有 `agent/*` 事件走 `agent` 模块的产品层钩子链（`AgentEventChain`），**不走内核事件总线**（D-P1-06-02）；写监听者时经 `AgentEventChain` 的 `on_*` 注册，不要往 `ctx.on` 上挂。
- **`inbox` 键与 `stateVersion 3` 不改**（D-P1-06-08）；失败不新增 `ErrorCode`（`error.rs` 一行不改）。
- **认领只在失败 / 取消路径归还**（errata E-24）：正常结束的 turn、`blocked` 与首步空批次都**不归还**；`turn/end` 的 fold 是**结算 claim**（interrupted 用 pending 覆盖，非 interrupted 清空，两 claim 都空才原样返回）。
- **`developer/message` 只在有基线请求头且本次写了请求头时落**（errata E-19，`source.kind = "tool-registry"`）；首轮没有基线头 ⇒ 不写。
- **runtime-context 一律 `append`**（errata E-17，不就地替换）；**`revision` 逐帧分配**（errata E-18，整生命期严格递增）。
- **`RetryWait` 缺省不等**（`ImmediateRetryWait` + warn，errata E-28）：宿主（P1-14）**必须**挂 `AgentLoop::set_retry_wait`，否则 `always` 下无节流重试；端口挂晚也生效。
- **`max_parallel_tool_calls` 不进 `execute_batch`**（账本 §10 例外 E10，errata E-22）：配置只在装配期读 + 校验，`AgentLoop::max_parallel_tool_calls()` 可读；透传归 P1-05 / P1-13 follow-up。
- **整数温度落盘成 `1.0`**（账本 §10 例外 E11，errata E-25）：驱动在 `prepare_call` 前做形状校正；字节级一致归 P1-03（另开小卡）。
- **`save_selection` 是空操作**（账本 §10 例外 E3）：默认模型不能回写配置（本期无 `settings` / `configEditor`）。
- **模块依赖单向**：`agent_loop` 单向依赖 `agent`；`agent` 不引 `agent_loop`；值层（`agent_loop::values`）不查服务、不引 `Session` / `Context` / `AgentRegistry`。

## 为什么

- **发起与收敛分开**：唯一发起入口是 `wake_driver`（空闲时立刻把 driver 任务提交给 `AgentSpawner`）；`when_idle()` 只等收敛 —— 所以「提交失败 / 端口缺席」不会变成 panic 或丢活（记一条 warn + latch，`when_idle()` 兜底 inline）。
- **latch 的五种情形逐条照上游**：活动正在跑（不重复起 driver）、维护任务在跑（置 `wake_requested`，结算后回 `idle` 立刻重放）、活动已取消未收敛（置位，收敛后重放；唤醒输入归 `next-turn`）、取消原因 `disposed`（不置位不重放）、端口缺席 / 提交失败（idle latch，`when_idle()` 兜底）。
- **令牌每 turn 换一次**：`begin_next_turn` 是唯一换令牌的地方；驱动体在每个 turn 开头重读 `activity_token`，不缓存 —— 取消原因的两份面（`turn/end` 取活动里记着的 `AgentCancelCause`，`CancelToken` 只服务 `check`）因此不会分叉。
- **收敛由控制面做**：驱动体返回后由 `LoopControl` 置 `idle` 并按 latch 重放；替身与真 driver 都不可能漏。
- **默认模型只读**：配置由部署装配（插件 config）注入，不读 env、不建全局单例、不挂 `settings`；`current_selection()` 构造时映射并缓存（配置不可变）。
- **口径**：账本 `EXPECTED_TOTAL=185`（零豁免）；`check-deps.sh` PASS 26；`check-test-shards.sh check` 绿（`dsh-core` 测试目标 97，P1-06 新增 6 个）；`cargo test -p dsh-core` 现为 **368 passed / 0 failed**（取数口径：逐条 `test result:` 行的 passed 求和，命令 `cargo test -p dsh-core 2>&1 | grep '^test result:'`；P1-06 的六个新目标已含在内）。

## 例外（不在 §9 编号里）

P1-06 的十一条（E1–E11）逐条记在 `docs/parity-p1.md#例外与差异`；本页直接相关的是 E1（执行器端口：宿主注入 `AgentSpawner`，端口缺席退化到 inline）、E3（`save_selection` 空操作）、E9（`agent.ctx` 没有自己的 fiber）、E10（`max_parallel_tool_calls` 不进 `execute_batch`）、E11（整数温度落成 `1.0`）。**E9–E11 与 errata 的 E-9…（带连字符）不是同一套编号**；**P1-05 的 E1–E13 / P1-04 的 E1–E11 是别的单元的编号**，引用时看单元。

## 相关

- [决策 D21：dsh 产品层落入本仓库（批次 1 立项为 P1）](../decisions.md)
- [契约层的模块页：Agent 契约面](agent.md)（注册表 / 句柄 / 事件链 / 模型选择在那一侧）
- [工具注册与执行管线 tools](tools.md)（工具批的 `execute_batch` 在那一侧）、[系统提示词装配 system-prompt](system-prompt.md)（装配与 `systemUpdates` 在那一侧）
- [会话持久化 v4 JSONL](session-persistence.md)（四个投影的注册面在那一侧）
- 技术方案：`cordis-rs-issue93-P1-06-Agent契约与agent-loop-技术方案-v1.6.md`（§6.4 / §6.7–§6.9 / §6.11–§6.13 接口契约 / §7 关键流程 / §8 不变式 / §9 用例与判据 / 附录 A 账本 33 行 / 附录 D 例外 11 条）
- 门禁命令：`bash scripts/check-p1-parity-items.sh`、`bash scripts/check-deps.sh`、`bash scripts/lint-wiki.sh`、`cargo test -p dsh-core --test p1_06_ac`
