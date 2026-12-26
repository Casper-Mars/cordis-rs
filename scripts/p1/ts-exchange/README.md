# P1-02 三向交换：离线 TS 对拍脚本

上游 pin：deepseek-harness `e018ed8b99eca2bef24dcd5299146e4e9ab002c4`（TS 侧的
`@deepseek-ai/dsh-session-format-v3-to-v4#releasedV4SessionFormatCodec`）。
**不进 CI**：CI 只跑 Rust 用例 + sha 门（`scripts/check-p1-02-fixtures.sh`）；这里的脚本用来产出
`crates/dsh-core/tests/fixtures/p1-02/` 的样本与 `ts-verdict.json`（TS 判官的读回结论固化成文件）。

| 文件 | 做什么 |
| --- | --- |
| `fetch-pin.sh` | 按 pin 取上游 7 个 workspace 包 + 上游真实 v4 夹具到 `.p1-ts-snapshot/`，并装 2 个纯 JS npm 包（`@js-temporal/polyfill` / `rrule`，`util-time` 的依赖）。`P1_TS_UPSTREAM` 给本地 checkout 可全程离线；snapshot 就位后直接跳过 |
| `hook.mjs` | node `registerHooks` 的解析钩子：把 `@deepseek-ai/dsh-*` 指到 snapshot 的源码（不装 pnpm）；`@deepseek-ai/dsh-llm` 指向下面的 shim |
| `llm-shim.ts` | `dsh-llm` 保形 shim：v1→v2 迁移模块加载期 import 的 `AssistantStreamAccumulator` / `BlockAssembler` / `expandAssistantStream`。v4 编解码从不调用；真被调到就抛错 |
| `lib.mjs` | 行拆 / 解码 / 编码、zstd 帧（`node:zlib`，`ZSTD_c_checksumFlag = 1`）与帧结构扫描、行准入、关系账本、sha256 |
| `generate.mjs` | 生成 S1（上游夹具原件）/ S2（codec 往返 + zstd 帧）/ S3（审批，全合成）三份样本；自证 codec 往返逐字节相等、zstd 解回明文等于 S1 |
| `verify.mjs` | TS 判官：按 `manifest.json` 逐份核 sha / 字节数 / 后缀、解 header + 事件、逐条 V4 行准入、V4 关系账本；`--write-verdict` 写 `ts-verdict.json` |
| `run.sh` | 一串三：`fetch-pin.sh` → `generate.mjs` → `verify.mjs --write-verdict` |

## 跑法

```bash
bash scripts/p1/ts-exchange/run.sh
# 之后把 generate / verify 打印的 sha256 / bytes 抄进 fixtures 的 manifest.json，再跑：
bash scripts/check-p1-02-fixtures.sh
```

node 24（`--experimental-transform-types` + `node:module` 的 `registerHooks` + `node:zlib` 的 zstd）。
`.p1-ts-snapshot/` 与其中的 `node_modules/` **不进仓库**（`.gitignore` 已忽略）。

## 退化条件（方案 §9.6，写死）

node 24 的 type stripping / `registerHooks` / `node:zlib` zstd 任一不可用、或 npm 包取不到 → 走手写对拍：
在 `docs/parity-p1.md` §10 记「TS 读回未执行」，AC2 / AC3 的 TS 半边写「未执行」，**不得**把没跑过的
判官说成跑过了（`ts-verdict.json` 里的结论必须来自一次真跑）。
