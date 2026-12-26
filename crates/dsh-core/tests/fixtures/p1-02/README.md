# P1-02 黄金样本（v4 JSONL，三向交换）

上游基线：deepseek-harness `e018ed8`。这些文件是 P1-02 的「双向可读」判据的**字节底本**：
一旦入仓就由 sha 看住（`scripts/check-p1-02-fixtures.sh`，CI `gates`），改样本必须重跑 TS 判官并一起
重写 `ts-verdict.json`（清单变而判定不变 → 评审驳回）。

| 样本 | 文件 | 编码 | 谁造的 | 覆盖 |
| --- | --- | --- | --- | --- |
| `ts-v4-plain` | `ts-v4-plain/session.v4.jsonl` | 不压缩 | 上游夹具原件（`packages/experimental/webworker-runtime/tests/fixtures/vfs-example/home/sessions/--dsh-workspace--/preview-showcase/session.v4.jsonl`，212 行 = header + 211 事件） | turn/step/user/assistant/tool_call/tool_result/todo/subagent-catalog/title；无 approval、无 image/offload |
| `ts-v4-zstd` | `ts-v4-zstd/session.v4.jsonl.zstd` | zstd | TS codec（pin 的 `releasedV4SessionFormatCodec` 往返逐字节相等）+ `node:zlib` 压帧 | 与 S1 同一批 211 事件（header 首帧 + 每条事件一个帧，每帧带内容校验和） |
| `ts-approval` | `ts-approval/session.v4.jsonl` | 不压缩 | TS codec 编的全合成样本（pin 里带 approval 的 v4 文件都在 snapshots/** 下：是模板替换过（{{session:1}} / {{cwd}} 等占位）的 e2e 归一化快照、行里没有 seq / time，不是落盘形状，不适合做字节底本） | `approval/asked` / `approval/decided` / `tool/call` / `tool/result` / `request/header` 等 11 条 |
| `rust-v4-plain` | `rust-v4-plain/session.v4.jsonl` | 不压缩 | Rust 写面（`open(Write)` + `append` + `flush`）在 S1 之后追加 2 条（`turn/start` 第 30 轮 + 一条 `user/message`） | 213 条；TS 的 211 行字节原样保留在前缀 |
| `rust-v4-zstd` | `rust-v4-zstd/session.v4.jsonl.zstd` | zstd | Rust 写面在 S2 的 212 个帧之后追加 1 个批次帧（同 2 条） | 213 事件 / 213 帧 |

- `manifest.json`：清单（`sha256` / `bytes` / `events` / `headerId` / `encoding` / `provenance` / `source`）——
  `scripts/check-p1-02-fixtures.sh` 的唯一判据。
- `ts-verdict.json`：离线 TS 判官（`scripts/p1/ts-exchange/verify.mjs`）对**全部 5 份**的读回判定
  （解码 / V4 行准入 / 关系账本 / sha）。CI 不跑 node；判官结论固化在这份文件里。

## 防静默改写三层

1. **sha 门**（CI `gates`，不依赖 cargo）：`bash scripts/check-p1-02-fixtures.sh` —— 样本缺失 / 多出 /
   sha 不符 / 后缀与 encoding 不符 / verdict 缺失或判官没过都红；
2. **Rust 用例核清单字段**（`cargo test -p dsh-core`）：`p1_02_ac5_golden_sample_manifest` —— 清单 ↔ 文件
   逐字段、清单 ↔ verdict 逐字段、sha256 自己算一遍（测试里的一份小实现，不引依赖）；
3. **四种坏样本负例**：`p1_02_ac5_bad_samples_are_refused` —— 删行 → `session.seq_gap`；header
   `version` 4 → 5 → `session.format_unsupported`（升级方向）；截尾 → 更短前缀且不报错；
   改名（明文挂 `.jsonl.zstd` / zstd 帧挂 `.jsonl`）→ 按后缀的读法给 `session.log_corrupt`。

## 怎么重产

- S1 / S2 / S3：`bash scripts/p1/ts-exchange/run.sh`（离线；需要 node 24，第一次要取 pin 快照，
  之后 `.p1-ts-snapshot/` 就位即离线）。它会重写三份 TS 样本与 `ts-verdict.json`，把新 sha 抄进
  `manifest.json` 再跑 sha 门。
- R1 / R2：`P1_02_FREEZE=1 cargo test -p dsh-core --test p1_02_ac2_ts_write_rust_read_append`
  （该用例把重算出来的字节落回本目录；不设 `P1_02_FREEZE` 时只比对、不写）。
- 所有样本都是合成内容（上游夹具也是合成演示数据）；入仓前过
  `grep -Ei 'sk-|api[_-]?key|token[^s]|@[a-z0-9.-]+\.[a-z]{2,}'` → 0 命中。
