# 模块页：LLM 接口契约面（P1 · dsh-core）

> P1-03（issue #90）：dsh 产品层 · 批次 1「单会话竖切」的第三个单元落成 **Provider 中立的 LLM 契约面**
> （`dsh-core` 的 `llm` 值 / 纯算法 / 端口 / 服务四类模块 + `llm_checkpoint` 闸门适配器 + `llm_retry` 重试决策），
> 建在 P1-01 / P1-02 之上、**不改内核既有 API**（D21）。行为项账本在 [docs/parity-p1.md](../../docs/parity-p1.md)
> 的 **P103 组 39 行**（B1–B39；本页覆盖契约面那半 —— B1–B17、B29–B31、B38–B39），差集门
> `scripts/check-p1-parity-items.sh`（`EXPECTED_TOTAL=123`），逐条断言在 `crates/dsh-core/tests/`。

## 改哪儿

| 要改的东西 | 落点 |
| --- | --- |
| 流式词汇（7 种 chunk / 4 类 finish reason / replay 信封）与 `LlmFailure` 事实 + 24 内置码 | `crates/dsh-core/src/llm/chunk.rs#StreamChunk`、`crates/dsh-core/src/llm/failure.rs#LlmFailure` |
| 失败分类（词法判定，不用正则）与唯一的文本读取器 | `crates/dsh-core/src/llm/classify.rs`、`crates/dsh-core/src/llm/content.rs` |
| 重试策略配置与解析（normal / always、缺省值、交叉字段校验、`policyKey` 规范化） | `crates/dsh-core/src/llm/retry_policy.rs#resolve_retry_policy`、`crates/dsh-core/src/llm/retry_policy.rs#policy_key` |
| 适配器接缝与 prepared call（4 个方法、3 个有缺省；一次性分派） | `crates/dsh-core/src/llm/adapter.rs#LlmAdapter`、`crates/dsh-core/src/llm/adapter.rs#PreparedCall` |
| 服务面：适配器注册表 + 请求前闸门链 + `prepare_call` + 失败归一（服务键 `llm`） | `crates/dsh-core/src/llm/service.rs#LlmRuntime` |
| 装配（按 index 累积、`block-end` 冻结、`max-tokens` 裁剪、中断前缀） | `crates/dsh-core/src/llm/assembler.rs#BlockAssembler` |
| compact record（累加器打包 / 展开 / 读取器 / 往返一致） | `crates/dsh-core/src/llm/assistant_stream.rs#expand_assistant_stream` |
| 传输端口与读循环的时间语义、端点安全（**实现不在本 crate**） | `crates/dsh-core/src/llm/transport.rs#pub trait Transport` |
| 请求前闸门的适配器（`CheckpointGate` 实现 `llm::StreamGate`、调 P1-02 的 `before_model_request`，fail-closed） | `crates/dsh-core/src/llm_checkpoint/mod.rs#CheckpointGate` |
| 重试决策与状态账（`plan_retry` / `RetryState` / `llm/retry` 载荷形状） | `crates/dsh-core/src/llm_retry/plan.rs#plan_retry`、`crates/dsh-core/src/llm_retry/state.rs#apply_llm_retry_event` |
| 行为项账本（编号 → dsh 行为 → 处置 → Rust 侧可观察结果 → 用例 → 判法 → `e018ed8` 来源） | `docs/parity-p1.md#行为项`（§9.3 的 P103 组 39 行；例外在 `docs/parity-p1.md#例外与差异`） |

## 别碰哪儿

- **`llm` 不认服务商、也不认会话运行时**：服务商字样只许留在 `llm_deepseek`；源码断言用例 `crates/dsh-core/tests/p1_03_ac1_vocabulary.rs#p103_b6_llm_stays_provider_neutral` 会红。
- **`llm` 与 session 侧的解耦**：`llm/` 里含 `crate::session` 的行只有 `llm/request.rs` 那行纯值 import（`SessionId`）；请求前闸门的实现在 `llm_checkpoint` 一侧，别把会话运行时搬进 `llm`（账本 §10 第 16 行）。
- **`LlmError` 不包 `Box`**：形状由方案 §5.3 钉死（`failure` + 可选 `cause`）；`clippy::result_large_err` 的 allow 就近关在 `llm` 模块（含子模块），不在 crate 根上关。
- **扩展点只有适配器注册表**：`dsh-core` 不为某个 provider 开口子；样例 provider 是独立 crate `crates/dsh-provider-echo/`（只依赖 `dsh-core` / `cordis-core` 的公开面），`scripts/check-deps.sh` 第 19 条正反两向断言。
- **传输实现不进 `dsh-core`**：端口在 `llm::transport`、实现在 `crates/dsh-transport-ureq/`（只依赖 `dsh-core` + `ureq`，第 20 条断言）；`dsh-core` 的依赖面仍是 `cordis-core` + `serde` / `serde_json` / `zstd`。
- **重试不在适配器里、等待与 append 不在这里**：适配器只分类、策略只声明、决策只由 `plan_retry` 产生；append `llm/retry` 与可取消等待归 P1-06。
- **`values::AssistantStreamRecord` 已收敛成强类型**（带 `Unknown` 透传臂）：别退回 `JsonValue` 别名，也别对 `Unknown` 无条件放行。

## 为什么

- **中立面在上、服务商用插件扩**：`llm` 只认「请求 / chunk / 失败 / 传输端口」，DeepSeek 的 wire 形状、SSE、序列化全在 `llm_deepseek`；换服务商不动契约面。
- **失败归一在服务层做一次**：适配器抛出的失败由 `LlmRuntime::stream` 归一成终态 `error` / `aborted` finish（`ABORTED` ⇒ `aborted`），恰好一次 —— 调用方不必各自补终态。
- **闸门是唯一的会话侧耦合点**：`before_model_request` 的同步驱动是 `llm_checkpoint` 的私有函数（不造第二个执行器）；没挂 `sessions` 服务时**拒绝**而不是静默放行（fail-closed）。
- **词法匹配代替正则**：上游 `error.ts` 的正则换成词法判定，差异记 `docs/parity-p1.md#例外与差异`；4 条上游文案各有一条断言。
- **计数口径**：账本 `EXPECTED_TOTAL=123` = P101 29 + P102 22 + P103 39 + P105 33（零豁免）；`check-deps.sh` PASS 26；`check-test-shards.sh check` 的 `TABLE_TEST` 已含 P1-03 的 16 个新目标（`dsh-core` 9 + `dsh-transport-ureq` 4 + `dsh-provider-echo` 3）。

## 例外（不在 §9 编号里）

P1-03 的十一条逐条记在 `docs/parity-p1.md#例外与差异`（第 16–26 行）：`llm` 只认纯值 `SessionId`、U-P1-03-02 的判据随机制变更作废、`delayMs` 向上取整、`message()` 的 `MessageId` 内容派生、裸 `chunk` 记录丢多余键、T1 类型面比 TS 严、传输的两阶段等待与残余代价、T7 的 UTF-16 码元计长、`llm::transport` 三个 `pub` 项、`Retry-After` 只认 IMF-fixdate、工具 `input` 多键字面量的字母序。**G1（`LlmFailure` 同名两份）尚未拍板，未写 §10 行。**

## 相关

- [决策 D21：dsh 产品层落入本仓库（批次 1 立项为 P1）](../decisions.md)
- [同单元的另两页：DeepSeek 适配器](llm-deepseek.md)、[计量（token-meter）](token-meter.md)
- [上一单元的模块页：会话持久化 v4 JSONL](session-persistence.md)
- 技术方案：`cordis-rs-issue90-P1-03-LLM接口契约与DeepSeek适配器-技术方案-v1.0.md`（§4 分层 / §5 数据模型 / §6 接口契约 / §10.1 落点 / 附录 A 账本）
- 门禁命令：`bash scripts/check-p1-parity-items.sh`、`bash scripts/check-deps.sh`、`cargo test -p dsh-core`
