# P1 行为账本：dsh 产品层 · 批次 1「单会话竖切」

> 状态：v1.0（2026-12-25，P1-01 / T3 建页）
>
> 口径头：**P1 产品层行为账本** · **上游基线 `e018ed8`**（deepseek-harness `e018ed8b99eca2bef24dcd5299146e4e9ab002c4`，dsh v0.4.0-alpha.1，2026-12-23）· 与 `docs/parity.md` 的**范围分工**：`docs/parity.md` 的取数范围是 dsh `vendor/` 的七个包（cordis / loader / include / group / timer / hmr / logger-console），它的范围声明写明**不登记产品层**；本页只登记 dsh 产品层（P1）的行为项，两页互不替代、不交叉登记。`docs/parity.md` 的既有内容与范围声明本页建页时**不动**。
>
> 关联：技术方案 `cordis-rs-issue88-P1-01-会话数据模型与事件日志-技术方案-v1.0.md` §9.3（门禁更新）/ 附录 D（本页 §9 的 29 行初稿）/ 附录 E（上游对照基线）· 需求 `docs/tech/p1-single-session-requirements-v1.2.md` · [roadmap.md](roadmap.md) §12 第 31–35 条（D21，P1 立项）· `scripts/check-p1-parity-items.sh`

## 1. 与 docs/parity.md 的分工

| 页 | 取数范围 | 门禁 |
| --- | --- | --- |
| `docs/parity.md` | dsh `vendor/` 七个包（内核与核心插件层）；范围声明写明不登记 dsh 产品层 | `scripts/check-parity-items.sh`（42 条编号） |
| `docs/parity-p1.md`（本页） | dsh 产品层 · 批次 1「单会话竖切」（P1，issue #86 总览；一单元一 issue #88–#101），组号 `P101` 起 | `scripts/check-p1-parity-items.sh`（P101 组 29 行） |

**已知差异（老门 vs 本页门）**：老门 `scripts/check-parity-items.sh`（M 侧 42 条编号）**没有** `EXPECTED_TOTAL` 硬断言（删一行账本它不会红）；本次不动老门 —— 它是 M1–M5 已结单的验收面，改它要单独核对那 42 条里的 2 条豁免（`O1-B5` / `O1-B6`）。本页的 `scripts/check-p1-parity-items.sh` 已有 `EXPECTED_TOTAL=29` / `EXPECTED_EXEMPT=0` 两个硬断言（技术方案 §12.3 第 2 行）。

本页的组是「一个需求单元一组」：`P101` = issue #88「会话数据模型与事件日志」（P1-01，技术方案附录 D 的 29 行）；后续单元（`P102` …）各自往本页 §9 加一节，编号规则与判据不变。

## 2. 口径

- **编号**：`P1xx-B<n>`（组号 + `-B` + 序号）。一组一条一行、一行一个处置。
- **列序**与 `docs/parity.md` §9 一致：编号 / 账本里的 dsh 行为 / 处置 / Rust 侧的可观察结果 / 用例 / 判法；末尾另加一列 **来源（`e018ed8`）**，标上游的文件与符号（不写行号）。
- **处置**三类：**落地** = Rust 侧给出同语义的可观察结果；**形态替换** = 语义保留、机制不同（行里写清替换成什么）；**不适用** = JS / Node / 构建期细节（行里写清原因）。
- **用例映射**：编号 → 用例名前缀 = **组小写 + `_b<n>_`**（`P101-B4` → `p101_b4_`；一个编号两条用例算命中，同编号多行按一个编号算）。另有**用例列逐字判据**（口径补记 3）：用例列反引号里的每个名字必须**逐字等于** `crates/` 里真实存在的 `#[test]` 函数名（不是前缀匹配）**且以该编号的前缀开头**（归属同一编号，不许张冠李戴）；两条都过才算命中，红时分清「编号没覆盖」与「用例列的名字不存在」。
- **豁免规则**（按行内容判，不按编号硬编码）：只有**处置列写「不适用」且用例列是 `—`** 的行才没有用例、不算缺项；豁免行的**判法列必须非空**（写明为什么不适用），空则红。当前 P101 组**豁免 0 行**（29 行全部落地，全部有具名用例），由 `EXPECTED_EXEMPT=0` 盯着（想豁免一行就要同时改常数，在 PR diff 里显形）。
- **门禁**：`bash scripts/check-p1-parity-items.sh`（已接进 CI 的 `lint` job 与 `make check-p1-parity`）：读本页 §9 的 `P1xx-B<n>` 表格行 ↔ `crates/` 里 `#[test]` 函数的用例名，差集非空即红；另加两道期望条数硬断言 `EXPECTED_TOTAL=29` / `EXPECTED_EXEMPT=0`（`-eq` 比较，不符即红并打印期望 vs 实际）。抽取范围（只读 §9 的表格行、`#[test]` 后抽不到 `fn` 显式失败、空集显式失败）与当前条数（29 行 / 缺项 0 / 豁免 0）写在脚本头注释；账本增删行时要同步脚本顶部常数与本页「当前结果」。

## 3. 上游对照基线（`e018ed8`，技术方案附录 E 的口径）

| 包 | 测试文件（`*.spec.ts`） | 用例数（`it(` / `test(` 计数，`each` 展开前） |
| --- | --- | --- |
| `packages/core/scope` | 2 | 21 |
| `packages/core/session` | 4 | 61 |
| `packages/core/session-data` | 3 | 47 |
| `packages/core/session-store` | 20 | 304 |
| 合计 | 29 | 433 |

口径（技术方案附录 E，口径补记 3）：**文件数只数 `*.spec.ts`**（`git ls-tree -r --name-only e018ed8 -- packages/core/<pkg>/tests` 过滤），**不含 `*.type-test.ts`、`tests/support/` 与 fixtures**；用例按行首 `it(` / `test(` 计数、`each` 展开前，合计 433（`git show` 拼接后 `grep -cE '^\s*(it|test)(\.each\([^)]*\))?\('`）；**另有 2 个 `*.type-test.ts`**（session / session-store 各 1）是类型测试，不进用例数。**不要求逐条移植**：账本按行为项收口（§9 下表 = 技术方案附录 D），TS 用例是「这条行为项的来源证据」。

## 9. 行为项：P101 · 会话数据模型与事件日志（29 行）

| 编号 | 账本里的 dsh 行为 | 处置 | Rust 侧的可观察结果 | 用例 | 判法 | 来源（`e018ed8`） |
| --- | --- | --- | --- | --- | --- | --- |
| P101-B1 | 信封键白名单、`seq == 下标`、有无损 JSON 要求 | 落地 | `dsh_core::session` 的信封校验：键白名单（`seq` / `type` / `data` / 可选 `ignorable`），`seq` 必须等于日志下标，`data` 必须无损 JSON（非有限数 / 非对象根 / 非字符串键 → `session.not_json`）；违反信封规则 → `session.event_envelope` | `p101_b1_envelope_and_seq` | 断言 `ErrorCode::EventEnvelope` 与 `ErrorCode::NotJson` 的码 + 消息里的类型与 seq | `packages/core/session/src/validation.ts#assertSessionEventEnvelope` / `#validateSeedEvent`；`packages/core/session-store/tests/canonical-envelopes.spec.ts` |
| P101-B2 | 表面类型必带 `surfaceOp`、非表面类型不得带 | 落地 | `validate_surface_metadata`：表面类型（`user/message` / `assistant/message` / `system/message` / `developer/message` / `tool/result`）的 `data.surfaceOp` 必须存在且是 `append` / `replace` 两种合法形态；非表面类型带 `surfaceOp` 即拒；码 `session.surface_metadata` | `p101_b2_surface_metadata_rules` | 逐类表面类型与非表面类型各造正反例，断言码 + 事件类型与 seq | `packages/core/session/src/surface.ts#surfaceOpOf` |
| P101-B3 | replace 的两端都要在表面上、源引用要覆盖全部被遮蔽节点 | 落地 | `session.surface_replace`：replace 的 `startSeq` / `endSeq` 都必须是当前表面节点、`startSeq <= endSeq`，`sourceEventSeqs` 必须覆盖被遮蔽的全部节点（少一个 / 多一个 / 不在范围都拒）；折叠当场算出 `shadowed_seqs` | `p101_b3_surface_replace_range` | 合法替换断言折叠结果（`nodes` / `shadowed_seqs`）；越界、非节点、覆盖不全各一条负例断言 `SurfaceReplace` | `packages/core/session-store/src/surface.ts#replacementRange` / `#assertSourceEventReferences` |
| P101-B4 | 节点 0 的系统消息只能被 `system/message` 单节点覆盖 | 落地 | 节点 0 是 `system/message` 时，覆盖它的 replace 自身必须是 `system/message` 且只覆盖节点 0 这一个节点，否则 `session.surface_head`；折叠后节点表按 replace 结果更新 | `p101_b4_surface_head_protection` | 三条负例（非 system/message 覆盖 / 覆盖多个节点 / 范围不含 0）各断言 `SurfaceHead`，正例断言节点表 | `packages/core/session-store/src/surface.ts#assertSystemHeadRewrite` |
| P101-B5 | `tool/result` 替换只许改 `content` | 落地 | 覆盖 `tool/result` 节点的 replace 只许动 `message.content`，`toolCallId` / `isError` 等其余字段与源节点不一致即拒（`session.tool_result_rewrite`）；只改 `content` 的替换放行 | `p101_b5_tool_result_rewrite_only_content` | 改 `content` 的替换绿；改 `toolCallId` / `isError` 各一条负例断言 `ToolResultRewrite` | `packages/core/session-store/src/surface.ts#assertToolResultRewrite` |
| P101-B6 | 消息必须有 id、role 与事件类型相符、`source` 合法、`toolCallId` 与 `source.callId` 一致 | 落地 | `assert_message_event_shape`：`message.id` 非空、`role` 与事件类型相符（`user/message` → user，`assistant/message` → assistant，`system/message` → system，`developer/message` → developer，`tool/result` → tool）、`source` 取词表里的合法形态、`toolCallId` 与 `source.callId` 一致；码 `session.message_shape` | `p101_b6_message_shape_rules` | 缺 id、role 错配、source 非法、toolCallId 不一致各一条负例，断言 `MessageShape` + 事件类型与 seq | `packages/core/session/src/validation.ts#assertMessageEventShape` |
| P101-B7 | `developer/message` 与 developer role 同进同出；`headerSeq` 与工具新增互为充要；`toolName` 非空；无内联定义；`headerSeq` 指向更早的 `request/header` 且每个 `tool-addition` 恰好命中一个完整定义；`deferLoading` 必须为 true | 落地 | `session.developer_header`：`developer/message` ↔ `role == developer` 同进同出；`headerSeq` 存在 ⇔ `tool-addition.content` 非空；`toolName` 非空、不得内联定义；`headerSeq` 必须指向日志里更早的 `request/header`，每个工具新增恰好命中一个完整定义；`deferLoading` 只许 `true` | `p101_b7_developer_header_seq` | 每条规则一条负例（本用例内 17 处 `DeveloperHeader` 断言；整文件 24 处），正例互反组绿 | `packages/core/session/src/surface.ts#validateSessionEventData` |
| P101-B8 | `request/header` 不许带 `system`、不许空 `tools` / 空 `adapterDefaults`、`startsSeries` 只能是 true | 落地 | `session.request_header`：`request/header` 的 `system` 只能是空缺省、`tools` / `adapterDefaults` 不许空、`startsSeries` 只许 `true`（缺省按 true 判） | `p101_b8_request_header_shape` | 四条负例各断言 `RequestHeader`，正例（合法 header）绿 | `packages/core/session/src/surface.ts#validateSessionEventData` |
| P101-B9 | `tool/result` 带 `error` 时 `message.isError` 必须为 true | 落地 | `session.tool_result_error`：`tool/result` 载荷带 `error` 字段时 `data.message.isError` 必须为 `true`；不带 error 时不受限 | `p101_b9_tool_result_error_flag` | 带 error + isError=false 断言 `ToolResultError`；带 error + isError=true 与不带 error 两条正例绿 | `packages/core/session/src/surface.ts#validateSessionEventData` |
| P101-B10 | 已知事件集 = 66 个名字 | 落地 | `dsh_core::session` 的词表常量（`KNOWN_EVENT_TYPES` 等）逐项等于技术方案附录 A 的 66 个名字，多一个少一个都红；`is_known_event_type` 对 66 个名字全真、词表外全假 | `p101_b10_vocabulary_matches_ledger` | 66 个名字逐项比对（集合相等）+ 词表外抽样为假 | `packages/core/session/src/known-event-types.ts#KNOWN_SESSION_EVENT_TYPES` |
| P101-B11 | 14 个核心 payload 的 wire 往返无损 | 落地 | 14 个核心 payload 的 Rust 类型经 `serde_json` 序列化 → 反序列化 → 再序列化，前后 `Value` 相等（字段名 / 可选缺省 / 嵌套结构都无损） | `p101_b11_core_payload_roundtrip` | 每个 payload 两条断言：往返后值相等 + 二次序列化字节一致 | `packages/core/session/src/types.ts`；`packages/core/session-store/tests/session-log.spec.ts` |
| P101-B12 | 未知类型没有 `ignorable` 即拒，有则保留并跳过 | 落地 | 未知事件类型：无 `ignorable` → `session.unknown_event_type` 拒；`ignorable: true` → 保留进日志并跳过重放（不进可见面、不投影）；已知类型带 `ignorable` 仍允许（只是保真标志） | `p101_b12_unknown_type_ignorable` | 无 ignorable 断言 `UnknownEventType`；有 ignorable 断言解析成功且 `ignorable == true`，派生跳过 | `packages/core/session/src/known-event-types.ts` 注释 + `packages/core/session/src/surface.ts#surfaceOpOf` |
| P101-B13 | 4 个 retired 类型识别为仅日志 | 落地 | 4 个 retired 类型（`tool-workflow/run-start` / `agent-start` / `agent-end` / `run-end`）识别为「仅日志」：可解析进日志、不重放、不进可见面；`is_retired_event_type` 对 4 个名字为真、对词表其余为假 | `p101_b13_retired_types_retained` | 4 个名字逐项断言 + 派生跳过 + 非 retired 抽样为假 | `packages/core/session/src/retired-events.ts`（4 个 `@deprecated` 类型） |
| P101-B14 | 单事件投影的五类型规则 + 空内容不出消息 | 落地 | `derive_event_message`：五类可投影事件（user / assistant / system / developer message 与 `tool/result`）各自派生一条消息；`assistant/attempt` 等非投影事件不出消息；内容为空（如空字符串 content）不出消息 | `p101_b14_derive_event_message` | 五类各一条正例断言消息字段，非投影类型与空内容断言返回 `None` | `packages/core/session/src/surface.ts#deriveEventMessage` |
| P101-B15 | 全日志折叠：append / replace / 投影三态与两代计数 | 落地 | `fold_surface`：只有 append 时节点按事件顺序、两代计数 0；replace 把节点表换成本节点、`replace_generation` 与 `content_generation` 各 +1、被遮蔽节点仍在日志里（`shadowed_seqs` 当场算出）；投影只改消息不改节点（各投影一条 `projected_messages`） | `p101_b15_fold_surface` | 三段（append 段 / replace 段 / 投影段）断言 `nodes` / `replacements` / 两代计数 / `projected_messages` | `packages/core/session-store/src/surface.ts#foldSurface`；`packages/core/session-store/tests/surface.spec.ts` |
| P101-B16 | 增量派生 == 从头重放 | 落地 | `session.derive_messages()` 的增量缓存结果与「丢掉缓存从头重放全日志」逐条消息指纹相等；尾部 replace 让 `content_generation` 变化后缓存整清重算仍相等；带投影定义重放同样相等；连续两次 derive 结果稳定 | `p101_b16_derived_cache_equivalence` | 每步 append 之后跑 `assert_derived_cache_matches_scratch`（增量 vs 从头重放），覆盖 append / replace / 投影 / 仅日志事件四类 | `packages/core/session-store/tests/derived-cache.spec.ts` |
| P101-B17 | 请求头重建取最新快照并规范化，比较按字段 | 落地 | `session.request_header()` 取最新 `request/header` 快照并规范化（`canonicalHeader` 同口径：tools / adapterDefaults 归一）；比较按字段相等（`headerEquals` 同口径），字段顺序不影响判定 | `p101_b17_request_header_reconstruct` | 多条 header 依次 append 断言重建取最新；字段级比较正反例各一条 | `packages/core/session-store/src/request-header.ts#canonicalHeader` / `#headerEquals`；`packages/core/session-store/tests/request-header.spec.ts` |
| P101-B18 | request series 的边界规则 | 落地 | `session.request_context()` / request series 的边界：`startsSeries` 决定新系列起点，系列内按 `request/header` 与工具历史分段；边界点上取到的请求上下文与 TS 的 `tool-history.ts` 规则一致 | `p101_b18_request_series_boundaries` | 构造跨 `startsSeries` / 工具增删 / 回退的多段日志，逐边界点断言请求上下文内容 | `packages/core/session-store/src/tool-history.ts`；`packages/core/agent-loop/tests/request-reconstruction.spec.ts` |
| P101-B19 | 工具历史折叠（池、链、基线重置、add/remove、回退形态） | 落地 | `session.tool_history()` 折叠工具历史：工具池、`tool-addition` / `tool-removal` 增减、基线重置、回退（回滚）形态各按 TS `tool-history.ts` 的规则产出 | `p101_b19_tool_history_fold` | 池 / 链 / 基线重置 / add / remove / 回退各造日志段，断言折叠后的工具历史逐项相等 | `packages/core/session-store/src/tool-history.ts`；`packages/core/session-store/tests/tool-history.spec.ts` |
| P101-B20 | 批 append 原子性（观察者见完整一批） | 落地 | `session.append_batch` 落日志 + 通知观察者是一个原子批次：`session/event` 监听在回调里读到的日志已含整批（不是逐条）；批中任一条被拒时整批不落（可见面与日志都不变） | `p101_b20_batch_append_atomic` | 监听里断言当前日志长度等于批后总长；批中一条非法 → 断言拒绝码且日志 / 可见面不变 | `packages/core/session-store/tests/append.spec.ts` |
| P101-B21 | store 成员：重复 id、未 enter / 未公告 / 已 detach 各自的行为 | 落地 | `ctx.sessions` 的成员判定：重复 id（prepare 与 enter 各查一次 → `session.store_duplicate_id`）、未 enter 就 announce、未公告就 append（`session.not_announced`）、已 detach / 已 disposed 之后 append（`session.not_live`）各自给对的码 | `p101_b21_store_membership_duplicate` | 重复 id / 未 enter / 未公告 / 已 detach / 已 disposed 各一条负例断言码，正路径对照 | `packages/core/session-store/tests/store-membership.spec.ts` |
| P101-B22 | `session/created` 同步否决 → 回滚 + paired disposal | 落地 | `session/created` 监听同步否决（抛错 / 拒绝）时 `announce` 失败：成员的公告状态回滚，配合调用方 detach 成对释放（paired disposal）不泄漏；驳回的码与监听给的一致 | `p101_b22_announce_veto_rollback` | 否决监听 → 断言 announce 错误码 / 消息；之后 detach 并断言成员表与监听计数归零（无泄漏） | `packages/core/session-store/src/index.ts#announce` |
| P101-B23 | `session/flush` 返回参与数、失败传播 | 落地 | `ctx.sessions.flush(&session)`：没有监听时返回 `false`（0 参与）；有监听时全部结算后返回 `true`；某个监听失败时第一个失败上抛（码 / 消息原样），其余监听仍被结算 | `p101_b23_flush_participation` | 0 监听 → false；2 监听 → true 且计数 2；加入一个失败监听 → 上抛原码且成功监听仍各结算一次 | `packages/core/session-store/src/index.ts#flush` |
| P101-B24 | 监听失败隔离（append 仍成功） | 落地 | 四个 `session/*` 事件的监听抛错被隔离：附录里记 warn、其余监听照常、`append` 仍返回成功且日志已落；不让一个坏监听打断发布 | `p101_b24_listener_containment` | 挂一个必抛错的监听 + 一个记数监听，断言 append 成功、好监听被调到、诊断计数里失败被记下 | `packages/core/session-store/src/index.ts#invokeContainedSessionObservers` |
| P101-B25 | 作用域准入真值表（同键 / 祖先 / 下播不收 / 未打标全收） | 落地 | 四个 `session/*` 事件的监听按作用域准入：同键收、监听挂在祖先收、事件挂在祖先而监听挂在子键不收（下播不收）、未打标的监听全收 | `p101_b25_scope_admission_truth_table` | 真值表六行逐行断言（同键 / 祖先 / 下播不收 / 未打标全收 / 兄弟不收 / 跨键不收） | `packages/core/scope/src/index.ts#scopeTarget`；`packages/core/scope/tests/` |
| P101-B26 | 可见面 ⊆ 已落日志（性质 + 固定种子随机序列） | 落地 | 不变式 A1：`derive_messages()` 的消息集合 ⊆ 已落日志可投影的事件集合（无重复、顺序即表面顺序）；固定种子随机序列跑 200 步：每次 append 之后自动跑 A1–A4 + 派生等价，replace 步单独跑 A5（`assert_replacement_hides_but_keeps_log`） | `p101_b26_visible_subset_of_logged` | 200 步固定种子随机 append / replace，每步跑 support 的 `check_invariants`（`crates/dsh-core/tests/support/runtime.rs`，内部五条断言 A1–A4 + 派生等价 `assert_derived_cache_matches_scratch`；A5 由 replace 步单独调 `assert_replacement_hides_but_keeps_log`），任一失败即红 | `packages/core/session-store/tests/properties.spec.ts` |
| P101-B27 | 被拒的 append 不改可见面 | 落地 | 不变式 A3：被拒的 append（信封 / 元数据 / 表面替换等任一校验失败）不改可见面、不改节点表、不增派生消息；诊断计数增加而日志 / 表面 / 派生结果三项与拒绝前相同 | `p101_b27_rejected_append_leaves_surface` | 拒前拒后各取一次派生结果与日志长度断言相等 + 断言拒绝码 | `packages/core/session-store/tests/append.spec.ts` 的拒绝段 |
| P101-B28 | 消息投影缝：缺投影即拒、投影改内容不改节点、卸载后拒读 | 落地 | 消息投影缝（`SessionMessageProjection`）：日志里有投影事件而没注册投影 → `session.projection_missing` 拒；投影只改消息内容不改节点表；注册被卸载之后读派生 → `session.projection_removed`；重复注册同 id → `session.projection_duplicate` | `p101_b28_message_projection_seam` | 缺投影 / 卸载后 / 重复注册各一条负例断言码；投影改内容段断言节点表不动、消息内容按投影变 | `packages/core/session-store/tests/message-projections.spec.ts` |
| P101-B29 | 状态表生命周期 + 转移失败停在原位（每键一次 warn） | 落地 | 状态表（`session_data` 的 state map）：`register_state` 注册进 effect、卸载即摘；转移函数抛错时键停在原状态并记 warn（每键一次），错误不打断后续键；未注册读 → `session.state_unregistered`，类型不符 → `session.state_type_mismatch`，版本冲突 → `session.state_version_conflict` | `p101_b29_state_map_lifecycle` | 注册 / 推进 / 卸载各一段断言状态值；转移失败断言停在原位 + 码；未注册 / 类型 / 版本三条负例各断言码 | `packages/core/session-data/tests/state.spec.ts` / `packages/core/session-data/tests/state-map.spec.ts` |

**当前结果**：29 行 / 落地 29 / 不适用豁免 0 / 缺项 0（`bash scripts/check-p1-parity-items.sh` 输出「29 行 / 缺项 0」并 exit 0；`EXPECTED_TOTAL=29` / `EXPECTED_EXEMPT=0` 硬断言与用例列逐字判据同在该脚本；已接进 CI 的 `lint` job 与 `make check-p1-parity`）。

## 10. 例外与差异（§9 之外）

不在行为项编号里、但需要记账的一处口径差异（技术方案 §12.1 口径补记 1；P1-02 不要求修）：

| 例外 | 口径 | 依据 |
| --- | --- | --- |
| 未知 `ignorable` 事件的表面元数据不保真 | 未知类型且带 `ignorable` 的事件保留进日志并跳过重放；但它的表面元数据**不保真**（丢 `surfaceOp` / `sourceEventSeqs`），与 TS 读入语义一致；P1-02 不要求保真 | 技术方案 §12.1（口径补记 1）/ P1-02 |
