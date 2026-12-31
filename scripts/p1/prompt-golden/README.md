# P1-04 黄金对照：离线 TS 对拍脚本

上游 pin：deepseek-harness `e018ed8b99eca2bef24dcd5299146e4e9ab002c4`（`packages/core/system-prompt/src/` 的
`index.ts` / `admission.ts` / `projection.ts`；6 个纯函数：`renderPrompt` / `renderContextSections` /
`joinContextSections` / `assembleSystemAdmission`（含 `assertDistinctSections`）/ `orderTools` / `validateToolOrder`）。
**不进 CI**：CI 只跑 Rust 对拍用例（`crates/dsh-core/tests/p1_04_ac4_golden.rs`）+ sha 门
（`scripts/check-p1-04-fixtures.sh`）；这里的脚本用来产出 `crates/dsh-core/tests/fixtures/p1-04/` 的样本、
`manifest.json` 与 `ts-verdict.json`。

| 文件 | 做什么 |
| --- | --- |
| `shim/cordis.ts` | `@deepseek-ai/cordis` 的保形壳：`Service`（`static init` 符号 + 构造签名）、`Context`；**不构造 `SystemPrompt`**，只为 `index.ts` 能加载（类定义期的 `extends Service` 与 `[Service.init]` 要求它们存在） |
| `shim/schemastery.ts` | `@deepseek-ai/schemastery` 的保形壳：`z.object / array / string / boolean / number` + `.default()` / `.volatile()` / `.description()` 链（`static Config` 在类定义期求值） |
| `shim/dsh-scope.ts` | `@deepseek-ai/dsh-scope` 的空壳：`ScopedLayers` / `NamedEntries` / `AnonymousEntries` / `scopeTarget`（类字段初始化要用） |
| `shim/dsh-llm.ts` | `@deepseek-ai/dsh-llm` 的保形壳：`createMessage({role, content, source}) => ({ ...input, id: 固定值 })`（对拍时两侧都先剥 `id`，见夹具 README） |
| `shim/zod.ts` | `zod` 的空壳：`z.object / array / string / number / boolean`（`projection.ts` 的 `stateSchema` 只为加载） |
| `hook.mjs` | `node:module` 的 `registerHooks`：3 个 `@deepseek-ai/*` 外部模块 + `zod` → `shim/*.ts`（共 5 个 shim）；相对导入（`./admission.ts` / `./projection.ts`）照 `.p1-ts-snapshot/` 里的副本走 |
| `lib.mjs` | 公用件：pin 三个源文件的 sha256 常量、`GOLDEN_FUNCTIONS`（已知函数集合，拼错不安静变成 error 样本）、`ensureSnapshot()`（按 pin 取 + **校验 sha256 后才追加一行导出** + 拷进 `.p1-ts-snapshot/`；marker 记原始 sha 与追加导出之后的 `snapshotSha256`，**复用路径重算字节**）、`runTs(fn, input)`（6 个纯函数的 TS 调用 + 结果归一化，消息剥 `id`）、`sha256` / 深比较 |
| `generate.mjs` | 57 份用例表（`render-prompt` / `context-snapshot` / `admission` / `tool-order` 四族；先校验 `function` 都在已知集合内，不在就 exit 1）→ 逐份跑 TS → 写样本 + 重写 `manifest.json`（每份 `sha256` / `bytes` / `encoding` / `function` + pin 三个源文件的 sha 与追加的导出行） |
| `verify.mjs` | TS 判官：按 `manifest.json` 逐份核 sha / 字节数 / 后缀与 `encoding` / 已知函数名、重跑 TS 并与样本的 `expect` 逐字段比；`--write-verdict` 写 `ts-verdict.json`（`result: pass` + 每份 sha） |
| `run.sh` | 一串三：快照（`ensureSnapshot`：按 pin 取三个源文件 + 校验 sha256，快照就位且字节对得上即跳过）→ `generate.mjs` → `verify.mjs --write-verdict` |

## 跑法（在 agent 容器；项目开发容器里没有 node）

```bash
# 首次：给本地上游 git checkout（含 pin e018ed8）。按 git show <pin>:<path> 取三个源文件并校验 sha256。
P1_TS_UPSTREAM=/workspace/.upstream/deepseek-harness bash scripts/p1/prompt-golden/run.sh

# 之后 `.p1-ts-snapshot/` 就位即离线复跑（不需要 P1_TS_UPSTREAM、不联网、不装 npm）：
bash scripts/p1/prompt-golden/run.sh

# 收尾：
bash scripts/check-p1-04-fixtures.sh             # sha 门（bash + python3，不依赖 cargo / node）
cargo test -p dsh-core --test p1_04_ac4_golden   # Rust 侧逐份对拍（项目容器）
```

node 24：type stripping（节点原生剥类型，不需要 `ts-node` / `tsx`）+ `node:module` 的 `registerHooks`。
`.p1-ts-snapshot/`（pin 的三个源文件副本 + 追加的导出行 + `.sources.json`）**不进仓库**（`.gitignore` 已忽略），
依赖一个本地 checkout 或已就位的快照目录。

## 追加到 `index.ts` 的那一行导出

`orderTools` / `validateToolOrder` 在上游是`index.ts`里的模块内私有函数，没有 `export`。`ensureSnapshot()` 在
**校验完 pin 的 sha256 之后**才把下面这行追加到副本末尾（快照目录里改，不改上游、不改 sha 校验）：

```ts
export { orderTools, validateToolOrder };
```

## 退化条件（方案 §9.4，写死）

node 24 的 type stripping / `registerHooks` / 任一 shim 加载失败、或取不到 pin 的三个源文件 ⇒ 走**手写对拍**：
把上游 spec 的期望值抄成样本，在 `crates/dsh-core/tests/fixtures/p1-04/README.md` 标「手写，未由 TS 侧跑出」，
并在 `docs/parity-p1.md` §10 记「**TS 侧未执行**」（由 T7 记）；`ts-verdict.json` 的结论必须来自一次真跑 ——
没跑过就**不写该文件**，sha 门对着缺 verdict 判红（与 P1-02 同一条口径）。本次真跑过：
node `v24.24.0`，`verify.mjs` exit 0，57 份 verdict 全 `pass`。
