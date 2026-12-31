# 模块页：会话持久化 v4 JSONL（P1 · dsh-core）

> P1-02 / T8（2026-12-26）：dsh 产品层 · 批次 1「单会话竖切」的第二个单元（issue #89）落成 **v4 JSONL 持久化**
> （`session_persistence` 接缝 + `session_persistence_jsonl` 后端 + `session_data_persisted` + 投影 / 检查点接缝），
> 建在 P1-01 的会话定义层之上、**不改内核既有 API**（D21）。行为项账本在 [docs/parity-p1.md](../../docs/parity-p1.md)
> 的 **P102 组 22 行**（B1–B9、B13–B25；B10–B12 随迁移卡），差集门 `scripts/check-p1-parity-items.sh`，
> 逐条断言在 `crates/dsh-core/tests/`。

## 改哪儿

| 要改的东西 | 落点 |
| --- | --- |
| 持久化接缝（`create` / `open` / `flush` / `stat` / `list` / `capabilities` / `reserve_deletion`）、`SessionHandle`、选项（带取消）与 8 个新码的拒绝面 | `crates/dsh-core/src/session_persistence/`（`mod.rs` / `handle.rs` / `options.rs` / `errors.rs`） |
| 取消原语（`CancelToken` / `CancelReason`，全 crate 唯一一份） | `crates/dsh-core/src/cancel/mod.rs` |
| 文件访问注入接缝与两档编码的字节 | `crates/dsh-core/src/session_persistence_jsonl/mod.rs`（`JsonlFileStore`；`StdJsonlFileStore` 是唯一 `std::fs` 实现）、`write.rs`、`row.rs` |
| 行扫描（撕裂尾 / 中段损坏 / 继承切点）、zstd 帧扫描与撕裂帧恢复 | `crates/dsh-core/src/session_persistence_jsonl/scan.rs#scan_plain_log`、`crates/dsh-core/src/session_persistence_jsonl/zstd.rs#scan_zstd_frames` |
| 关系账本（v4 全量状态机；逐类违例 `session.log_corrupt` + `v4 relationship ledger:` 前缀） | `crates/dsh-core/src/session_persistence_jsonl/relationships.rs#assert_released_v4_relationships` |
| 路径布局 / 世代拒绝序（两后缀互斥、> 4 拒、< 4 照拒「迁移待另立」） | `crates/dsh-core/src/session_persistence_jsonl/layout.rs`、`crates/dsh-core/src/session_persistence_jsonl/generation.rs` |
| 写租约（`session.lock`）与删除预约（`~deleting-` 残渣） | `crates/dsh-core/src/session_persistence_jsonl/lease.rs#SessionWriteLease`、`crates/dsh-core/src/session_persistence_jsonl/deletion.rs` |
| 写入面（惰性落盘 / 首次物化 `hard_link` 发布 / 追加 / 回滚 / fsync / 失败闩）与 live 路由三监听 | `crates/dsh-core/src/session_persistence_jsonl/write.rs#materialize`、`crates/dsh-core/src/session_persistence_jsonl/backend.rs`、`crates/dsh-core/src/session_persistence_jsonl/plugin.rs` |
| 持久 SessionData 与 fork（`parentSource`：父前缀 + 表面回放先于落字节） | `crates/dsh-core/src/session_data_persisted/`（`data.rs` / `crates/dsh-core/src/session_data_persisted/fork.rs#prepare_fork_create` / `closers.rs` / `plugin.rs`） |
| 投影接缝（服务端注册表，**零内置定义**；`wire` / `summary` 只保形不消费）与检查点策略（三边界 + fail-closed） | `crates/dsh-core/src/session_projection/registry.rs#SessionProjectionRegistry`、`crates/dsh-core/src/session_checkpoint_policy/mod.rs#before_model_request` |
| 行为项账本（编号 → dsh 行为 → 处置 → Rust 侧可观察结果 → 用例 → 判法 → `e018ed8` 来源） | `docs/parity-p1.md#行为项`（P102 组 22 行；例外在 `docs/parity-p1.md#例外与差异`） |
| 黄金样本与离线 TS 判官（S1 不压缩 / S2 zstd / S3 审批 / R1 R2 Rust 期望输出 + `manifest.json` + `ts-verdict.json`） | `crates/dsh-core/tests/fixtures/p1-02/`（README 说明来源与重产）；生成与判定脚本在 `scripts/p1/ts-exchange/`（**不进 CI**） |
| sha 门（样本缺失 / 多出 / sha 不符 / verdict 缺失都红；不依赖 cargo） | `scripts/check-p1-02-fixtures.sh`（CI 的 `gates` job 与 `make check-p1-02-fixtures` 都跑它） |

## 别碰哪儿

- **内核四 crate 一行不动**：`cordis-core` / `cordis-loader` / `cordis-runtime` / `cordis-wasm` 不改 API、不加 dsh 概念（`scripts/check-deps.sh` 断言内核四棵依赖树里没有 `dsh-core`）。
- **`dsh-core` 的依赖面**：只到 `cordis-core` + `serde` / `serde_json` / `zstd`（压缩档；依赖门断言「正向含 zstd、其余禁项不变」）；不引 tokio / wasmtime / notify / HTTP / 别的 fs crate。
- **`std::fs` 只在 `session_persistence_jsonl/`**（唯一实现 `StdJsonlFileStore`）；`std::process` 只在 `crates/dsh-core/tests/`（真跨进程用例）；`std::net` 在 dsh-core 里全禁（依赖门的代码面 grep）。
- **黄金样本一旦入仓不许手改**：sha 由 `crates/dsh-core/tests/fixtures/p1-02/manifest.json` 钉住；改样本必须重跑 `scripts/p1/ts-exchange/run.sh` 重写 `ts-verdict.json`（manifest 变而 verdict 不变 → 评审驳回）；R1 / R2 由 `P1_02_FREEZE=1 cargo test -p dsh-core --test p1_02_ac2_ts_write_rust_read_append` 冻结。
- **历史世代照拒、迁移链另立卡**：遇到 v0–v3 给 `format_status = migration-required`、打开给 `session.format_unsupported`（消息点明「迁移待另立」）；不写、不发布、不删历史世代。AC-P1-02-AC7 无卡（未覆盖），别在这一轮补 `migration.ts`。
- **不做客户端 `wire` / `summary`**（评审定：没有消费者，协议单元补）；投影注册表**零内置定义**。
- **不要绕过注入接缝碰文件系统**：后端的所有读写走 `JsonlFileStore`（测试用替身记调用 / 注入失败）；`Path::is_dir` 会绕开接缝，用 `store.is_dir`。

## 为什么

- **字节由 sha 看住、语义由 TS 判官看住**：`session v4` 的「双向可读」不能只靠 Rust 自己的编码器 —— 三份样本里 S1 是上游 pin 的真实文件原件、S2 / S3 由 pin 的 `releasedV4SessionFormatCodec` + `node:zlib` zstd 编出；`ts-verdict.json` 是离线 TS 判官对**全部 5 份**的读回判定（解码 / V4 行准入 / 关系账本 / sha）。CI 不跑 node，判官结论固化在文件里，字节由 `scripts/check-p1-02-fixtures.sh` 盯住。
- **两档共用一份读规则**：zstd 档逐帧解码后的明文喂同一套行扫描器（`scan_plain_log`）—— seq 连续 / 撕裂尾 / 中段损坏 / 继承切点 / 关系账本只有一份实现，两档不会漂。
- **写面是追加**：Rust 的期望输出（R1 / R2）= TS 样本的原始字节 + 追加的 2 条；样本前缀一个字节都不重编（重编会换成 Rust 的键序）。
- **计数口径**：账本 `EXPECTED_TOTAL=152` = P101 组 29 + P102 组 22 + P103 组 39 + P104 组 29 + P105 组 33（P102 的迁移三行仍不在账本里）；`check-deps.sh` PASS 26（T1 改口径、T3 +1 条、P1-03 的 G3 / G4 各 +1 条）；`check-test-shards.sh check` 在 agent 容器 PASS 22（PATH 无 cargo，跳过 cargo metadata 那一项）、项目容器 PASS 23。
- **门禁在 CI 的 `gates` job**：fmt / lint-wiki / check-deps / 覆盖守卫 / 行为项 / P1 账本 / **P1-02 样本 sha 门** / **P1-04 样本 sha 门** / 账本引用 / W 编号 / AC-09（gates 17 步）；新增 `tests/*.rs` 要进 `scripts/check-test-shards.sh` 的 `TABLE_TEST` 并用 `emit-matrix test` 重出 `ci.yml` 的 include 行。

## 例外（不在 §9 编号里）

P1-02 的实现手段差异与已拍板的不做逐条记在 `docs/parity-p1.md#例外与差异`：客户端 `wire` / `summary` 不做；worker / win32 / Promise 队列为实现手段差异；数据层父前缀用服务级 flush（TS 是 per-session `settleWriter`）；fork 路径校验 / 回放做两遍；投影「同键活注册即拒」（TS 多注册共享 refs）；`ServiceKey<Rc<...>>` 外层多一层 `Rc`；`INVALID_BOUNDARY` 复用 `session.inherited_cut`；header `delegationDepth` 读写不对称；关系账本两处口径；zstd 坏行归类；pass-through 断言口径；shards PASS 口径；历史世代照拒 / 迁移链不在本轮。

## 相关

- [决策 D21：dsh 产品层落入本仓库（批次 1 立项为 P1）](../decisions.md)
- [上一单元的模块页：会话与事件日志](session-event-log.md)
- [P1 需求文档](../../docs/tech/p1-single-session-requirements-v1.2.md)
- 技术方案：`cordis-rs-issue89-P1-02-会话持久化v4-JSONL-技术方案-v1.1.md`（§5 数据模型 / §6 接口契约 / §9 三向交换 / §10.2 门禁 / 附录 A 账本）
- 门禁命令：`bash scripts/check-p1-02-fixtures.sh`、`bash scripts/check-p1-parity-items.sh`、`bash scripts/check-deps.sh`、`cargo test -p dsh-core`
