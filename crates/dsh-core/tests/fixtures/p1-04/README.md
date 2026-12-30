# P1-04 黄金样本（AC4：与 TS 版同输入 → 同文本）

上游基线：deepseek-harness `e018ed8b99eca2bef24dcd5299146e4e9ab002c4`（只读第 9.4 节的 6 个纯函数：
`packages/core/system-prompt/src/` 的 `renderPrompt` / `renderContextSections` / `joinContextSections` /
`assembleSystemAdmission`（含 `assertDistinctSections`）/ `orderTools` / `validateToolOrder`）。

- **样本 + `manifest.json`** 由 `scripts/p1/prompt-golden/generate.mjs` 从 pin 的 TS 源跑出来
  （`expect` 全部来自 TS 侧，不手写）；**`ts-verdict.json`** 由 `verify.mjs` 重跑后写出
  （node `v24.24.0`；TS 侧真跑过，`verify.mjs` exit 0）。
- 改样本必须重跑 `scripts/p1/prompt-golden/run.sh`（generate + verify 一起重写 `manifest.json` 与
  `ts-verdict.json`）；只改 `manifest.json` 不改 `ts-verdict.json` ⇒ sha 门红（`scripts/check-p1-04-fixtures.sh`）。
- 这份目录的 sha 门进 CI（`gates` job + `make check-p1-04-fixtures`，只要 bash + python3，**不依赖 cargo / node**）；
  Rust 侧对拍用例是 `crates/dsh-core/tests/p1_04_ac4_golden.rs`（`cargo test -p dsh-core --test p1_04_ac4_golden`）。

## 样本形状

每份样本一个 JSON 文件（UTF-8，2 空格缩进 + 末尾换行）：

```json
{
  "schema": "p1-04-golden-v1",
  "function": "renderPrompt",
  "name": "<族>/<用例>",
  "description": "…",
  "input": { "…": "中性 JSON 形态（见下）" },
  "expect": { "ok": "…" } 或 { "error": { "message": "…" } }
}
```

- `input` 的中性形态：装配面 `{sections, contexts, variables}`，其中 `variables` 是
  `[{"name": "...", "value": "<串>" | null}]`（`null` = 上游的 `undefined`，即「注册了但本次无值」）；
  admission 的 `sections` 是 `RenderedSection`（`{"kind":"active", name, order, text, replacement?, complete}` /
  `{"kind":"retired", name, order, notice, complete}`）；`state` 是投影状态
  `{sections: [{name, order, text}], complete, needsRebuild}`；tool-order 用
  `{schemas: [{name, description, parameters}], order: [...] | null, knownNames: [...]}`。
- 四个族目录：`render-prompt/`（14 份）、`context-snapshot/`（7 份）、`admission/`（20 份）、
  `tool-order/`（16 份），共 **57 份**。

## 对拍口径（写死，Rust 用例与 TS 侧同一份）

1. **`Message.id` 不参与比对**：TS 是 `randomUUID`，Rust 是内容 + 来源派生的
   `system-{:016x}`（D-P1-04-13）—— 两侧都先剥掉 `id`（消息只比 `role` / `content` / `source` 等其余字段）。
2. **字符串比较是整串相等**（不是子串）；错误样本比整条 `error.message`（TS `Error.message` 与 Rust
   `PromptFault` 的 `Display` 逐字一致，文案常量单点在 `system_prompt/fault.rs` / `admission.rs`）。
3. **段名 / 工具名的排序按 UTF-16 码元序**（D-P1-04-10）：`tool-order/lexicographic-utf16.json` 与
   `tool-order/rest-with-utf16-names.json` 放了一个**补充平面**名字 `𝔘`（U+1D518，UTF-16 是代理对
   `0xD835 0xDD18`）与一个 **U+E000–U+FFFF** 的名字（`U+E000` 私用区 + `U+FF21` 全角 Ａ）：UTF-16 码元序里
   `𝔘` 排在 `U+E000` 之前，UTF-8 / 标量值序会把它排到后面 —— 这一对钉住这条差异。
4. **夹具不含 `U+FEFF` / `U+0085`**（T1 评审留的口径：Rust `str::trim` 与 JS `trim` 在这两个字符上不等价，
   样本只用 ASCII 空白，避免把 trim 的实现差异混进黄金对照；Rust 侧的 `trim` 口径由 T1 用例自己守）。
5. 期望是 TS 算出来的：`generate.mjs` 每份样本跑一次 TS 并把它落成 `expect`；`verify.mjs` 再重跑一次，
   结果必须逐字段等于 `expect`（不是重新写一份 `expect`）。

## 追加到 `index.ts` 的那一行导出（与理由）

`orderTools` / `validateToolOrder` 在上游 `index.ts` 里是**模块内私有函数**（`function validateToolOrder` /
`function orderTools`，没有 `export`）。harness 在**校验 pin 的 sha256 之后**把下面这行追加到
`.p1-ts-snapshot/index.ts` 副本的末尾，让两个函数成为可导入的导出（不改上游仓、不改 sha 校验；快照目录不进仓库）：

```ts
export { orderTools, validateToolOrder };
```

（`manifest.json` 的 `upstream.sources[0].appendedExport` 记了同一行；`.p1-ts-snapshot/` 由 `.gitignore` 忽略。）

## 覆盖表（6 个纯函数 ↔ 样本）

| 函数 | 族 | 样本 | 覆盖 |
| --- | --- | --- | --- |
| `renderPrompt` | `render-prompt/` | `basic-trim-join` · `interpolate` · `interpolate-false` · `retire-excluded` · `empty-all` · `lone-open-braces` · `value-not-rescanned` | trim / 插值 / 丢空 / `\n\n` 连接 / `interpolate:false` / retire 过滤 / 孤立 `{{` / 替换值不二次扫描 |
| | | `error-malformed-group` · `error-malformed-slice` · `error-invalid-name-empty` · `error-invalid-name-spaces` · `error-unknown-variable` · `error-unknown-prototype-name` · `error-no-value` | 四类插值报错：不成组（含 16 UTF-16 码元截断）/ 名字不合正则（`{{}}`、`{{ model }}`）/ 未注册（含 `{{constructor}}` 与 `(none)` 清单）/ 注册但无值 |
| `renderContextSections` | `context-snapshot/` | `render-sections-basic` · `render-sections-all-empty` · `render-sections-error` | 归因（name + text）/ 空文本过滤 / 不 trim / `interpolate:false` / context 归属的报错 |
| `joinContextSections` | `context-snapshot/` | `join-basic` · `join-single` · `join-empty-list` · `join-one-empty-text` | 快照头逐字 + 两个换行 + 段间两个换行 / 全空（空列表、唯一段空文本）⇒ `''` |
| `assembleSystemAdmission` | `admission/` | `append-first` · `empty-head` · `new-empty-text-not-written` · `unchanged` | 8 组状态序列：首段追加 / 空 head（无贡献 ⇒ 空消息列表）/ 新空文本不写 / 未变 ⇒ 空 updates |
| | | `delta-text-change` · `delta-custom-replacement` · `delta-blank-replacement` · `delta-text-emptied` · `delta-order-only` · `delta-mixed` · `retire-committed` · `retire-uncommitted-ignored` | delta：默认 replacement / 自定义 replacement（trim）/ 空 replacement 不带通知 / 文本变空 ⇒ retirement 文案 / 只改 order 无通知 / 混合写序与下标 / retired 记录（noticeIndex、无 contentIndex）/ 未提交的退役不写 |
| | | `complete-enter` · `complete-enter-no-instructions` · `complete-exit` · `rebuild` · `rebuild-complete` | complete 进出（`complete` 进出、reset:true、`complete:true` 只在 complete 时写、三条 supersession 文案）/ rebuild（`needsRebuild`、只写有效指令、无通知、complete 下空文本也写） |
| `assertDistinctSections` | `admission/` | `distinct-ok` · `distinct-empty-name` · `distinct-duplicate` | 合法 / 空段名 / 同名两段 |
| `orderTools` | `tool-order/` | `lexicographic-utf16` · `configured-order` · `rest-first` · `rest-with-utf16-names` | 无配置字典序（UTF-16 名序）/ 配置序 / rest 插入位置（中间、最前、末尾）/ rest 内按名排序 |
| | | `unknown-single` · `unknown-multiple` · `unknown-none-known` · `known-but-absent` · `reserved-name` · `duplicate-names-stable` · `duplicate-names-configured` | 未知名报错（单数 / 复数 / `(none)`）/ 已知但被限制 ⇒ 不报错且不出现 / 保留名 `<unlisted-tools>` / 同名工具稳定保序（收集序） |
| `validateToolOrder` | `tool-order/` | `validate-ok` · `validate-duplicate` · `validate-missing-rest` · `validate-empty` · `validate-null` | 合法 / 重复名 / 缺 rest（两项与空数组）/ `null` ⇒ 未配置 |

## 怎么重产

```bash
# 在 agent 容器（有 node 24；项目容器里没有 node）。首次需要本地 deepseek-harness checkout（含 pin e018ed8）：
P1_TS_UPSTREAM=/workspace/.upstream/deepseek-harness bash scripts/p1/prompt-golden/run.sh
# 之后 .p1-ts-snapshot/ 就位即离线复跑（不需要 P1_TS_UPSTREAM）：
bash scripts/p1/prompt-golden/run.sh
bash scripts/check-p1-04-fixtures.sh          # sha 门（bash + python3）
cargo test -p dsh-core --test p1_04_ac4_golden # Rust 侧逐份对拍
```

## 退化条件（写死）

node 24 的 type stripping / `node:module` 的 `registerHooks` / 任一 shim 加载失败、或取不到 pin 的三个源文件
⇒ 走**手写对拍**：把上游 spec 的期望值抄成样本，并在本文件标「**手写，未由 TS 侧跑出**」、`docs/parity-p1.md` §10
记「TS 侧未执行」；**没跑过就不写 `ts-verdict.json`**（sha 门对着缺 verdict 判红，与 P1-02 同一条口径）。

本次状态：**TS 侧真跑过**（node `v24.24.0`，`scripts/p1/prompt-golden/verify.mjs --write-verdict` exit 0，
57 份样本 verdict 全 `pass`）。
