# 模块页：可重放计量 token-meter（P1 · dsh-core）

> P1-03（issue #90）：`token_meter` 做的是上游 `@deepseek-ai/dsh-token-meter` 的**只做 `measure` 那一面**
> （D-P1-03-15）：固定启发式估算、measurement 单位、表面折价、基线三分支与 `TokenMeter` 服务。
> 行为项账本 [docs/parity-p1.md](../../docs/parity-p1.md) 的 **P103 组 39 行**里本页覆盖 B34–B37。

## 改哪儿

| 要改的东西 | 落点 |
| --- | --- |
| 固定启发式（`CHARS_PER_TOKEN` / `BLOCK_OVERHEAD` / `ROLE_OVERHEAD` 与内容块 / 消息 / system / 工具 schema 的计价） | `crates/dsh-core/src/token_meter/estimate.rs#CHARS_PER_TOKEN`、`crates/dsh-core/src/token_meter/estimate.rs#estimate_message` |
| 文本计量单位（**UTF-16 码元**，与 JS `String.length` 逐码元等长） | `crates/dsh-core/src/token_meter/estimate.rs` 的 `text_units` |
| `tokenMeasurement` 投影单位（`stateVersion 2`：`headerSeq` / `stepStart` / `anchor` / `invalidSeq`） | `crates/dsh-core/src/token_meter/measurement_projection.rs#advance_measurement` |
| 表面折价（`append` / `replace` 的计划与提交、节点计价） | `crates/dsh-core/src/token_meter/surface_fold.rs`（`plan_surface_tokens` / `surface_tokens`） |
| 基线三分支（usage 锚 / 估算 / none）与 `totalTokens = max(0, baseline + delta)` | `crates/dsh-core/src/token_meter/baseline.rs#select_baseline` |
| 服务面（`measure` / `estimate_message`）与插件（注册 `tokenMeasurement` 一个单位、提供 `ctx.tokenMeter`） | `crates/dsh-core/src/token_meter/mod.rs#TokenMeter`（服务键 `tokenMeter`） |
| 行为项账本与例外 | `docs/parity-p1.md#行为项`（P103 组）、`docs/parity-p1.md#例外与差异`（第 23 行） |

## 别碰哪儿

- **确定性**（AC4 / 方案 §8 不变式 7）：`measure` 是 `(日志前缀, request_header)` 的纯函数，不读时钟 / 随机 / 环境；容器内部只有可重建的缓存（同一日志重复调 / 新实例 / 重开会话逐字段相等）。要加状态就得同时加「不一致就丢弃重算」。
- **常数与单位别「顺手换成看着等价的写法」**：`text_units` 必须是 `encode_utf16().count()`（UTF-16 码元）；`chars().count()` / `str::len()` 会让非 BMP 字符差一倍，直接改掉 `p103_b34_estimate_heuristics` 的数值（账本 §10 第 23 行）。常数是 4 字符 / token、块开销 4、角色开销 4。
- **不新增 `session.*` 码**：`measure` 读日志失败原样上抛 `session.*`；measurement 单位边界不合（`step/start` 撞上、`step/end` / `assistant/message` 没有匹配的 `step/start`）与流装不出块回 `session.log_corrupt`；`measure` 在首个失败位置重算并报**同一个错**（不换码）。
- **不做**（D-P1-03-15，批次 2）：`tokenUsage` / `contextPressure` / 上下文分项 / turn-usage / 路由定价（含图片的请求价与文件投影）；节点表只留 `{ seq, tokens }`，不带上游的 `heuristicTokens`（影价协议的输入）。
- **依赖面不动**：`token_meter` 只用 `dsh-core` 既有模块（`assemble_assistant_stream` 的装配结果、`session` 的事件与投影定义），不碰网络 / 文件系统 / 时钟。

## 为什么

- **只有一份 `measure`、没有第二套估算**：装配（`llm::assistant_stream`）算块、`token_meter` 算价与折价 —— 同一条日志两处不会算出两个数。
- **可重放是硬约束**（AC4）：上一轮会话的日志重放必须得到同一份 `TokenMeasurement`；所以缓存要能整体丢弃重算，投影不一致就当没缓存。
- **UTF-16 计长是对齐 JS 的代价**：上游的 `String.length` 是 UTF-16 码元，Rust 侧的「看起来等价」写法会改数；这条已进 `docs/parity-p1.md#例外与差异`。
- **口径**：账本 `EXPECTED_TOTAL=123`（P101 29 + P102 22 + P103 39 + P105 33，零豁免）；本模块的 4 条账本行在 `p103_b34_estimate_heuristics` / `p103_b35_measure_baseline` / `p103_b36_measure_is_replayable` / `p103_b37_measurement_projection`（`crates/dsh-core/tests/p1_03_ac4_token_meter.rs`）。

## 例外（不在 §9 编号里）

本页相关的两条在 `docs/parity-p1.md#例外与差异`：第 23 行（文本计量按 UTF-16 码元计长）与第 21 行（T1 的类型面比 TS 严，`index` 上限 `u32`）；另有计量侧「节点表少一个 `heuristicTokens`」记在技术方案 §6.6 / 附录 B.5 的差集里。

## 相关

- [同单元的另两页：LLM 接口契约面](llm.md)、[DeepSeek 适配器与传输实现](llm-deepseek.md)
- [上一单元的模块页：会话与事件日志](session-event-log.md)（投影接缝与 `StateMeta` 在那一页）
- 技术方案：`cordis-rs-issue90-P1-03-LLM接口契约与DeepSeek适配器-技术方案-v1.0.md`（§5.5 计量的状态与投影 / §6.6 token-meter）
- 门禁命令：`cargo test -p dsh-core --test p1_03_ac4_token_meter`、`bash scripts/check-p1-parity-items.sh`
