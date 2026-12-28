# P1-03 回放样本（DeepSeek Messages SSE 脚本）

上游基线：deepseek-harness `e018ed8`（`@deepseek-ai/dsh-llm-deepseek` 的 `tests/stream.spec.ts` / `tests/helpers.ts`）。
这些文件是 P1-03 AC5 的**离线回放资产**：把上游测试里的内联 SSE 事件脚本固化成纯 `data:` 行（可选 `event:` 行，
带上就顺带验「事件名与 `data.type` 必须一致」）。**不录真实模型响应** —— 脚本判的是「SSE → 词汇」的翻译契约，
与模型版本无关；真实响应归 P1-14 的 S7 样本。

| 脚本 | 上游来源（stream.spec.ts 用例） | 事件数 | 期望 |
| --- | --- | --- | --- |
| `text-basic.sse` | helpers.ts#textEvents（多个用例共用） | 6 | `ok:stop` |
| `text-with-initial.sse` | streams text already present in the starting block | 5 | `ok:stop` |
| `thinking-tool-use.sse` | emits first-seen blocks, raw tool JSON and cumulative disjoint usage before finish | 13 | `ok:tool-calls` |
| `refusal.sse` | reports billed usage, then fails a refused response with CONTENT_REFUSED | 6 | `error:CONTENT_REFUSED` |
| `max-tokens-truncated.sse` | preserves signature-only thinking and prunes truncated tools with their replay entries | 9 | `ok:max-tokens` |
| `tool-args-invalid.sse` | fails completed non-object tool JSON %s as INVALID_TOOL_ARGUMENTS without repairing it（`'[]'`） | 6 | `error:INVALID_TOOL_ARGUMENTS` |
| `malformed-order.sse` | rejects malformed event ordering or fields %#（`[start, start]`） | 2 | `error:MALFORMED_RESPONSE` |
| `malformed-bad-json.sse` | rejects malformed SSE %#（`data: not-json`） | 1 | `error:MALFORMED_RESPONSE` |
| `malformed-event-mismatch.sse` | rejects malformed SSE %#（`event: ping` + `type: other`） | 1 | `error:MALFORMED_RESPONSE` |
| `malformed-unterminated.sse` | does not flush an unterminated terminal event | 6 | `error:STREAM_CLOSED` |
| `error-in-band.sse` | normalizes in-band overloads | 1 | `error:SERVER` |
| `empty-response.sse` | refuses unsupported response content, empty responses and premature EOF | 3 | `error:EMPTY_RESPONSE` |

`manifest.json` 是唯一清单：每份写 `name` / 上游来源（spec 用例名）/ 事件数（= 文件里的 `data:` 行数）/ `expect` /
一句话说明。**清单一致性由一条测试守**（`cargo test -p dsh-core --test p1_03_ac5_replay_offline`：
`p1_03_ac5_fixture_manifest_matches_directory` 双向核目录 ↔ 清单并数 `data:` 行；不新增门禁脚本）。

改脚本时必须同步改 `manifest.json` 的 `events` / `expect` 与 `crates/dsh-core/tests/p1_03_ac5_replay_offline.rs`
里对应该脚本的期望；改完跑：

```bash
cargo test -p dsh-core --test p1_03_ac5_replay_offline
```
