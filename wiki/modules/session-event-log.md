# 模块页：会话与事件日志（P1 · dsh-core）

> P1-01 / T3（2026-12-25）：dsh 产品层 · 批次 1「单会话竖切」的第一个单元（issue #88）落成 **会话定义层 + 内存会话语义运行时**（单 crate 多模块 `crates/dsh-core`，建在 M1–M5 之上、不改内核既有 API，D21）。行为项账本在 [docs/parity-p1.md](../../docs/parity-p1.md)，差集门 `scripts/check-p1-parity-items.sh`，逐条断言在 `crates/dsh-core/tests/`。

## 改哪儿

| 要改的东西 | 落点 |
| --- | --- |
| 词表（66 个已知事件名）/ retired 的 4 个仅日志类型 | `crates/dsh-core/src/session/vocabulary.rs`（基线 = 上游 `e018ed8` 的 `known-event-types.ts` / `retired-events.ts`） |
| 事件信封、`seq == 下标`、无损 JSON、表面元数据、五类消息形状与各类型校验 | `crates/dsh-core/src/session/validation.rs` 与 `crates/dsh-core/src/session/event.rs` |
| 表面折叠（`fold_surface`：append / replace / 投影三态与两代计数）与单事件派生（`derive_event_message`） | `crates/dsh-core/src/session/surface.rs` |
| 值类型（`Message` / `ContentBlock` / `MessageSource` / `ToolSchema` / `TokenUsage` / `CallConfig` / `EpochHeader` / `AssistantStreamRecord`） | `crates/dsh-core/src/values/mod.rs`（P1-03 re-export） |
| 作用域键、父链、路由准入谓词（四个 `session/*` 事件的监听准入） | `crates/dsh-core/src/scope/mod.rs` |
| 只读可写数据视图 / 数组实现 / 内存 provider / 状态表 | `crates/dsh-core/src/session_data/` |
| `Session` 的 append / derive / request_header / request_context / tool_history、`ctx.sessions` 与 `ctx.sessionData`、生命周期（prepare → enter → announce → detach → disposed → flush）与四个 `session/*` 事件分派 | `crates/dsh-core/src/session_store/` |
| 错误码表（`session.*`，29 个，dsh-core 自有、不进内核 `ErrorCode`） | `crates/dsh-core/src/error.rs`（新增码要回 CTO，不在卡里自造） |
| 行为项账本（编号 → dsh 行为 → 处置 → Rust 侧可观察结果 → 用例 → 判法 → `e018ed8` 来源） | `docs/parity-p1.md` §9（本单元 P101 组 29 行；P1-02 的 P102 组 22 行见 [session-persistence](session-persistence.md)；例外在 §10） |
| 差集门（账本编号 ↔ `crates/` 的具名用例） | `scripts/check-p1-parity-items.sh`（CI 的 `gates` job 与 `make check-p1-parity` 都跑它） |

## 别碰哪儿

- **内核四 crate 一行不动**：`crates/cordis-core`、`crates/cordis-loader`、`crates/cordis-runtime`、`crates/cordis-wasm` 不改 API、不加 dsh 概念（AC-P1-07 原文只点名 `cordis-core` / `cordis-loader` / `cordis-runtime` 三个 crate，本页把 `cordis-wasm` 一并纳入；不变式 4；`scripts/check-deps.sh` 断言内核四棵依赖树里没有 `dsh-core`）。dsh 名词只允许出现在产品层 crate。
- **`docs/parity.md` 不动**：它的范围声明写明只取 `vendor/` 七个包、不登记产品层；P1 的行为账本在 `docs/parity-p1.md`，两页不交叉登记。
- **用例名不改**：差集门按「组小写 + `_b<n>_`」前缀抽用例（`P101-B4` → `p101_b4_`），账本行引用的是 T1 / T2 落好的具名用例（如 `crates/dsh-core/tests/p101_b16_b22.rs#p101_b16_derived_cache_equivalence`）。名字对不上就红，**不许靠改名把门变绿**。
- **差集门判据不放宽**：豁免只有一条路 —— 处置列写「不适用」且用例列是 `—`（当前 P101 29 行 + P102 22 行 + P103 39 行 + P105 33 行 = 123 行，豁免 0 行）；带 test 属性的函数抽不到具名函数、§9 抽不到编号、`crates/` 抽不到用例名都显式失败，不静默跳过。
- **不新增错误码、不改 issue #88 的 AC1–AC5、不改 D21**：与方案有出入先回 CTO 改方案，不在卡里改口径。
- **不要往内核事件总线里塞四个 `session/*` 事件**：`session/created` / `session/event` / `session/flush` / `session/disposed` 由 dsh-core 自持分派（D-P1-01-02），作用域准入 + 监听失败隔离 + 参与计数都在 dsh-core 里。
- **依赖面**：`dsh-core` 正常依赖只到 `cordis-core` + `serde` / `serde_json` / `zstd`（`zstd` 是 P1-02 / T3 的压缩档依赖，见 [session-persistence](session-persistence.md)；`scripts/check-deps.sh` 断言），不引 tokio / wasmtime / notify / HTTP / fs crate。

## 为什么

- **「模型可见 = 已落日志」**：可见面（`derive_messages()` 的消息集合）必须是已落日志可投影事件的子集、无重复、顺序即表面顺序；被拒的 append 不改可见面；只写日志的事件不进可见面；replace 只遮挡不删日志。这五条断言（A1–A5）由测试 support 在每次 append / replace 之后自动跑（`crates/dsh-core/tests/p101_b23_b29.rs#p101_b26_visible_subset_of_logged` 的固定种子 200 步性质用例是回归保护）。
- **记账按行为项收口**：dsh 上游 `e018ed8` 的 `packages/core/scope` / `session` / `session-data` / `session-store` 45 个 spec 文件 / 433 个用例不逐条移植；账本把行为收成 29 条 P101 行为项，TS 用例只作「来源证据」。
- **门禁在 CI 的 `gates` job**：`docs/parity-p1.md` §9 的 `P1xx-B<n>` 编号 ↔ `crates/` 里 test 函数名的差集；按表头定位「编号 / 处置 / 用例 / 判法」四列，两条判据都过才算命中（编号覆盖 + 用例列逐字等于 `crates/` 里真实存在的 test 函数名且以该编号 prefix 开头）；豁免只给「处置不适用 + 用例列 `—`」且豁免行判法列必填（当前豁免 0）；`EXPECTED_TOTAL=123` / `EXPECTED_EXEMPT=0` 硬断言；映射不白名单组名，后续 `P104` … 组按同一规则追加即进判定。当前结果：P101 组 29 行 + P102 组 22 行 + P103 组 39 行 + P105 组 33 行 = 123 行 / 有具名用例 123 / 豁免 0 / 缺项 0 / 用例列名字不符 0。

## 例外（不在 §9 编号里）

- 未知 `ignorable` 事件的表面元数据**不保真**（丢 `surfaceOp` / `sourceEventSeqs`，与 TS 读入语义一致；P1-02 不要求保真）—— 记在 `docs/parity-p1.md` §10 的例外区（`docs/parity-p1.md#例外与差异`）。P1-02 的实现手段差异与已拍板的不做也登记在同一节（见 [session-persistence](session-persistence.md)）。

## 相关

- [决策 D21：dsh 产品层落入本仓库（批次 1 立项为 P1）](../decisions.md)
- [P1 需求文档](../../docs/tech/p1-single-session-requirements-v1.2.md)
- 技术方案：`cordis-rs-issue88-P1-01-会话数据模型与事件日志-技术方案-v1.0.md`（§5 数据模型 / §6 接口契约 / §8 不变式 / §9.3 门禁 / 附录 A–E）
- 门禁命令：`bash scripts/check-p1-parity-items.sh`、`bash scripts/check-deps.sh`、`cargo test -p dsh-core`
