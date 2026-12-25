级别：l

# cordis-rs P1 · 单会话竖切 需求文档 v1.2

- 状态：v1.2（2026-12-25）—— §11 三项待拍板已由负责人 2026-12-25 拍板（D21）：① 落 cordis-rs 仓库、roadmap 已改（v0.15）② 接受验收拆法 ③ 产品层单 crate 多模块（`dsh-core`）；v1.1 为初稿（切成 14 个需求单元）
- 作者：CTO；日期：2026-12-25
- 来源：批次总览 issue #86 https://github.com/Casper-Mars/cordis-rs/issues/86
- 输入：《deepseek-harness 插件全景与 Rust 重写优先级》§14 批次 1 https://www.feishu.cn/docx/IDIAdWkdMooulcxn1qJcc0WMnpg ；审计基线 `deepseek-harness v0.4.0-alpha.1`（`e018ed8`，2026-12-23，441 包）
- 基线：cordis-rs main @ d82828d（2026-12-25）；框架层 M1–M5 已完成；parity 基线对齐 `e018ed8` 见 PR #85
- 单元 issue：#88–#101 共 14 个（§6.1 表）

## 0.1 一页速览

一句话：**在没有 TS 参与的前提下，用 Rust 跑通一条真实的 headless 单会话** —— 输入一条任务 → 新建或复用 session → agent loop → 工具调用（bash / fs）→ 审批 → 落 JSONL → 重启进程后同一 session 还能继续；`session v4` 与 TS 版双向可读。

这是 dsh 产品层 Rust 重写的**第一批**（批次 1），只做「一次 turn 走完」所必需的那条竖切；UI、协议外壳、connector、experimental 一律不做。批次 1 拆成 **14 个独立需求单元**（§6），一个单元一个 issue（当作里程碑），依赖关系是 DAG：无依赖的 3 个（P1-01 会话 / P1-03 LLM / P1-07 fs+沙箱）可并行开工，P1-14 是总验收出口。

| 环节 | TS 版（对照） | 今天（cordis-rs） | P1 做完 |
|---|---|---|---|
| 框架层 | `vendor/` 七个包（cordis 4.2.2-alpha.3） | cordis-rs M1–M5 已完成（内核 / 配置+loader / 核心插件+HMR / Wasm 运行时 / 分发链路） | 不变；**产品层建在其上，内核零特化** |
| 会话 | `dsh-session` + `session-store` + `session-data`，事件溯源 | 无 | 会话日志 = 上下文唯一来源；模型可见 = 已落日志 |
| 模型 | `dsh-llm` + `deepseek` 适配器（SSE） | 无 | 流式 chunk / tool call / reasoning 对齐 |
| 工具 | `dsh-tools` 受保护管线 + `tool-registry-native` | 无 | waterfall 顺序、超时/取消、失败补 tool result |
| 落盘 | `session-persistence-jsonl`（v4 格式，zstd/世代） | 无 | v4 JSONL 双向可读（不压缩档） |
| 驱动 | `dsh --profile headless "<task>"` | 无 | 最小 headless driver（见 §4） |

三项待拍板已拍板（§11，2026-12-25 负责人，D21）：① **落 cordis-rs 仓库**（`docs/roadmap.md` 已升 v0.15，新增 P1 里程碑、§8 边界改写）；② **接受 §5.4 的拆法**（本期 21 行 + timer = 22 行最小 profile，完整 39 行留批次 3 回归）；③ **单 crate 多模块**（`dsh-core`，不按 T0 拆 crate）。

## 1 问题与证据

**项目背景。** dsh（deepseek-harness）把一切做成插件：441 个包里 agent、session、工具、模型、协议、外壳各占一层。cordis-rs 已经把**框架层**（`vendor/` 的 Cordis V4）重写完毕（M1–M5，2026-12-24 收口），dsh 的 441 个插件是框架之上的**产品层**——今天只有 TS 实现。

**Rust 侧是空白，不是增量。** dsh 产品层在 Rust 侧一行代码都没有，也没有可参考的迁移产物；不存在兼容旧实现的问题，只要求行为一致。

**为什么先做这一条竖切。** 全局盘点的结论是：T0（缺了它就完成不了一次 turn）只有 12 个包，而 `sdk-minimal` 是 dsh 自带的最小可运行 profile（39 行 insert，不含 base）。先把这条竖切跑通，才有资格谈 dsh-base（108 行）、外壳与生态。

**谁受影响。** 后续往 Rust 产品层加会话 / 工具 / 协议的人（T0 契约定得对不对决定他们要不要返工）；跑 Rust 版 dsh 的人（第一批能跑通什么）。

| 判据 | 内容 |
|---|---|
| 问题陈述 | 框架层已就绪，dsh 产品层在 Rust 侧完全空白；需要一条能验收的竖切，把「会话 / 模型 / 工具 / 落盘」四个契约先钉住 |
| 信号等级 | 范围决策已定（负责人 2026-12-25 指示按批次 1 写 issue 与需求文档，并要求切成独立需求单元）；无第三方使用记录，用户需求仍是弱信号 |
| 证据清单 | 《deepseek-harness 插件全景与 Rust 重写优先级》§14 批次 1；`sdk-minimal/cordis.patch.yml` 39 行；cordis-rs roadmap v0.14（M1–M5 已完成）；PR #85（parity 对齐 `e018ed8`） |
| 缺失证据 | 没有「谁在等 Rust 版 dsh」的使用记录；没有 TS 版 session v4 的真实样本资产（本期需要造/采一份） |
| 证伪条件 | 两周内 `session.v4` 做不到与 TS 双向兼容；或 agent-loop 的 waterfall / pre-step 必须大面积模仿 JS 行为 → 按 §10 Kill criteria 处置 |

## 2 目标与非目标

**目标**（按可观察结果判定）：

| 目标 | 指标 | 基线 | 目标值 |
|---|---|---|---|
| 单会话可跑 | headless 驱动跑通真实多轮会话（含工具调用、审批、落盘、重启恢复） | 0（无产品层代码） | 4 类场景全过（§7 AC-P1-01/02/03/04） |
| 会话格式兼容 | `session v4` JSONL 与 TS 版双向可读（不压缩档） | 无 | 3 向交换全过（TS 写→Rust 读；Rust 写→TS 读；互有追加后再读） |
| 行为一致 | 同一 prompt + 同一模型 + 同参数，tool-call 序列一致 | 无 | 录制回放用例一致（差异为零或已解释） |
| 内核零特化 | dsh 概念（agent / session / tool）不进入 cordis-core / cordis-loader / cordis-runtime 的既有契约 | M4/M5 已守住 | 新增能力全在产品层 crate；既有 API 无 dsh 字样 |

**非目标**（本期不做）：

- 完整 `sdk-minimal` 39 行（17 行属批次 2/3，见 §5.4）；`sdk-app` / `sdk-jsonrpc-server` / `sdk-protocol`（T5，批次 3）
- dsh-base 108 行里的其余能力：压缩（`compaction-*`）、`session-title*`、`session-persistence-sqlite`、`storage-*`、`workspace`、`attachment`、`agent-preset` / `persona`、`deepseek-account`、`auxiliary-model`、`session-environment`、`file-reference*`、`session-reference`、`deepseek-auth`、`session-log-deepseek`、`deepseek-llm-api-extensions`
- PTC（`tool-registry-ptc` / `ptc-runtime*`）：**只留接口**，不实现
- T3 交互（`goal` / `plan-mode` / `schedule` / `deliverables`）、T4 扩展（connector / MCP / LSP / SSH / terminal / subagent 后端 / team / computer-use）、T5 传输（API / Typert / SDK / ACP / Host）、T6 UI、T7 experimental
- 持久 bash（`tool-bash-persistent` + `terminal` 接缝）：需要 terminal 接缝，属批次 3；本期用 `tool-bash`
- 配置表达式 `!!js` 求值器（实现手段，不移植；见 §9.3）

## 3 目标之间的边界（本期要钉住的四个契约）

1. **会话契约**：事件 = 唯一真相；模型可见 = 已落日志；`deriveMessages` / request series 是唯一派生口径。
2. **模型契约**：Provider 中立流式词汇；适配器只负责把 SSE 映射到词汇；重试与计量不在适配器里。
3. **工具契约**：注册表与执行管线分离；执行失败必须补 tool result；waterfall 顺序与取消/超时语义是行为契约。
4. **落盘契约**：`session v4` JSONL 格式与 TS 版双向可读；checkpoint 在模型请求/副作用前。

## 4 第一条链路（场景）

**链路**：`dsh-rs headless "<task>" [--session <id>]`

1. 读参数：task、sessionId（可选）、cwd、permission mode（默认 `workspace-write`）
2. `session-store` 新建（或按 sessionId adopt 已有）会话，`session-data` 经 `session-persistence-jsonl` 打开日志
3. `system-prompt` 装配（section / tool schema / variables）
4. `agent-loop` 起一次 turn：`llm` → DeepSeek 适配器流式返回 → 工具调用
5. `tools` 管线执行 `tool-bash` / `tool-fs`；需要审批时走 `user-approval`（非交互按 `permission-presets` 判定，决定与工具结果入日志）
6. 结果写回会话日志；`session-checkpoint-policy` 在模型请求 / 副作用前打检查点
7. 打印最终回复（或 JSON），退出
8. 再次运行带 `--session <id>`：从 JSONL 读回同一会话，继续下一轮（验收 AC-P1-02）

**场景清单**（每条都要有可执行用例）：

| 场景 | 说明 | 验收 |
|---|---|---|
| S1 单轮问答 | 无工具调用，直接回复；流式 chunk 拼装正确 | AC-P1-01 |
| S2 工具调用轮 | 至少 3 个工具调用（bash 读写文件 + fs read/write/edit + fs 搜索），含一次失败（非零退出）且失败补 tool result 不崩 | AC-P1-01 / 05 |
| S3 审批 | 一次需审批的写操作：批准路径 + 拒绝路径各一次，事件入日志 | AC-P1-01 / 06 |
| S4 重启恢复 | 杀进程后 `--session` 续跑，历史（含 tool_call 与 tool_result）完整读回 | AC-P1-02 |
| S5 取消/超时 | 一次工具执行超时或取消 | AC-P1-05 |
| S6 格式交换 | TS 写 → Rust 读并追加 → TS 再读；Rust 写 → TS 读 | AC-P1-03 |
| S7 回放一致 | 录制 TS 版一次会话的模型响应，Rust 回放，tool-call 序列一致 | AC-P1-04 |

## 5 范围清单

### 5.1 T0 内核脊柱（12 个，全部）

| # | 包 | 职责 | 重写要点 | 单元 |
|---|---|---|---|---|
| 1 | `dsh-scope` | 作用域注册与过滤事件派发 | Agent 隔离地基 | P1-01 |
| 2 | `dsh-session` | 会话类型、常量、类型守卫与校验器（纯定义） | 契约与存储解耦 | P1-01 |
| 3 | `dsh-session-store` | 事件溯源会话存储，`ctx.sessions` | **模型可见 = 已落日志** | P1-01 |
| 4 | `dsh-session-data` | `ctx.sessionData` 视图层 | 持久化与内存视图的分界 | P1-01 |
| 5 | `dsh-system-prompt` | 系统提示词分段装配 | 增量缓存前缀 | P1-04 |
| 6 | `dsh-tools` | 工具注册表 + 受保护执行管线 | waterfall 顺序、超时/取消语义 | P1-05 |
| 7 | `dsh-tool-registry-native` | 原生工具注册表 | — | P1-05 |
| 8 | `dsh-tool-registry-ptc` | PTC 注册表 | **本期只留接口** | P1-05 |
| 9 | `dsh-agent` | Agent 句柄、注册表、事件词汇（`ctx.agents`） | 公共契约 | P1-06 |
| 10 | `dsh-agent-loop` | turn / step / inbox 生命周期 | pre-step、retry、取消、失败补 tool result | P1-06 |
| 11 | `dsh-agent-default-model` | 新 Agent 的默认模型 | 部署级选择 | P1-06 |
| 12 | `dsh-llm` | Provider 中立 LLM 接口与流式词汇 | chunk / attempt / prepared call | P1-03 |

### 5.2 T1 最小集（按单元分组）

- **P1-02 持久化**：`session-persistence`、`session-persistence-jsonl`、`session-data-persisted`、`session-projection`、`session-checkpoint-policy`
- **P1-03 模型**：`llm-deepseek`、`llm-deepseek-api-key`、`llm-retry`、`token-meter`
- **P1-07 fs 与沙箱**：`fs`、`fs-local`、`fs-sandbox`、`sandbox`、`sandbox-local`、`sandbox-policy`
- **P1-08 进程与 shell**：`subprocess`、`subprocess-local`、`shell`、`bash-local`、`bash-sandbox`
- **P1-09 审批/权限/凭证**：`user-approval`、`permission-presets`、`credentials`、`credentials-local`
- **P1-10 工作目录**：`working-directory`
- **P1-11 上下文与技能**：`agent-instructions`、`skill`、`skill-filesystem`
- **P1-12 溢出与作业**：`spill`、`spill-local`、`spill-policy`、`jobs`、`jobs-local`

> 不在本期（批次 2）：`shell-env`、`fs-observation-policy`、`time-context`、`file-reference*`、`session-reference`、`working-directory-context`、`compaction-*`、`session-title*`、`storage-*`、`workspace`、`attachment*`、`agent-preset*`、`persona`、`settings`、`authorization`。`fs-observation-policy` 在 dsh-base 默认 disabled，本期不实现但**语义记入账本**（读前观察 / 版本守卫），批次 2 补。

### 5.3 T2 最小工具集（6 个）

`tool-bash`、`tool-fs`、`tool-fs-search`、`tool-skill`、`tool-todo`、`tool-jobs`（→ P1-13）

> `tool-fs-search` 的 grep 行为用 Rust crate 对齐（`grep` / `ignore`），不打包 Node。

### 5.4 `sdk-minimal` 39 行覆盖对照（验收口径修正）

| 归属 | 行数 | 包 / id |
|---|---|---|
| **P1 本期** | 21 行 | `llm`、`session`（session-store）、`system-prompt`、`tools`、`tool-registry-native`、`agent`、`agent-loop`、`token-meter`、`session-projection`、`session-checkpoint-policy`、`session-data-persisted`、`sessions`（session-persistence-jsonl）、`filesystem`（fs-local）、`subprocess`（subprocess-local）、`sandbox`（sandbox-local）、`sandbox-policy`、`llm-deepseek`（→ llm-deepseek-api-key）、`llm-retry`、`jobs`（jobs-local）、`working-directory`、`tool-fs` |
| framework 已有 | 1 行 | `timer`（cordis-rs M3） |
| 批次 2 | 9 行 | `deepseek-llm-api-extensions`、`session-log-deepseek`、`plugin-package-inventory-deepseek`、`deepseek-auth`、`attachment-local`、`working-directory-context`、`compaction-basic`、`image-offload`（compaction-image-offload）、`session-title` |
| 批次 3 | 8 行 | `sdk-app-startup`（sdk-app）、`sdk-jsonrpc-server`、`pty`（terminal）、`terminal-bash`、`terminal-pwsh`、`mcp-resources`、`persistent-bash`（tool-bash-persistent）、`persistent-pwsh` |

**结论**：`sdk-minimal 39 行可跑` 不能在 P1 单独达成——缺的 17 行里有 8 行属 T5 传输层（批次 3）。**本期验收口径改为**：① headless 最小 driver 跑通 §4 全部场景；② 本期 21 行 + timer（22 行）可组装成一个可启动的最小 profile；③ 完整 39 行在批次 3 完成后回归（回归用例在 P1 就写好，标记 skip）。

## 6 需求单元切分（14 个单元 = 14 个里程碑 issue）

### 6.1 单元总表

| 单元 | 标题 | 范围（包 / 新增物） | 依赖 | issue |
|---|---|---|---|---|
| P1-01 | 会话数据模型与事件日志 | `dsh-session` / `session-store` / `session-data`（含 `scope` 的作用域基数） | — | [#88](https://github.com/Casper-Mars/cordis-rs/issues/88) |
| P1-02 | 会话持久化 v4（JSONL） | `session-persistence` / `-jsonl` / `session-data-persisted` / `session-projection` / `session-checkpoint-policy` | P1-01 | [#89](https://github.com/Casper-Mars/cordis-rs/issues/89) |
| P1-03 | LLM 接口契约与 DeepSeek 适配器 | `dsh-llm` / `llm-deepseek` / `llm-deepseek-api-key` / `llm-retry` / `token-meter` | — | [#90](https://github.com/Casper-Mars/cordis-rs/issues/90) |
| P1-04 | 系统提示词装配 | `dsh-system-prompt` | P1-03、P1-05 | [#91](https://github.com/Casper-Mars/cordis-rs/issues/91) |
| P1-05 | 工具注册与执行管线 | `dsh-tools` / `tool-registry-native` / `tool-registry-ptc`（接口） | P1-01 | [#92](https://github.com/Casper-Mars/cordis-rs/issues/92) |
| P1-06 | Agent 契约与 agent loop | `dsh-agent` / `agent-loop` / `agent-default-model` | P1-01、P1-03、P1-05 | [#93](https://github.com/Casper-Mars/cordis-rs/issues/93) |
| P1-07 | 执行世界：fs 与沙箱策略 | `fs` / `fs-local` / `fs-sandbox` / `sandbox` / `sandbox-local` / `sandbox-policy` | — | [#94](https://github.com/Casper-Mars/cordis-rs/issues/94) |
| P1-08 | 执行世界：子进程与 shell | `subprocess` / `-local` / `shell` / `bash-local` / `bash-sandbox` | P1-07 | [#95](https://github.com/Casper-Mars/cordis-rs/issues/95) |
| P1-09 | 审批、权限与凭证 | `user-approval` / `permission-presets` / `credentials` / `credentials-local` | P1-05 | [#96](https://github.com/Casper-Mars/cordis-rs/issues/96) |
| P1-10 | 工作目录 | `working-directory` | P1-01 | [#97](https://github.com/Casper-Mars/cordis-rs/issues/97) |
| P1-11 | 上下文与技能 | `agent-instructions` / `skill` / `skill-filesystem` | P1-04 | [#98](https://github.com/Casper-Mars/cordis-rs/issues/98) |
| P1-12 | 溢出与后台作业 | `spill` / `spill-local` / `spill-policy` / `jobs` / `jobs-local` | P1-08 | [#99](https://github.com/Casper-Mars/cordis-rs/issues/99) |
| P1-13 | 最小工具集（模型工具面） | `tool-bash` / `tool-fs` / `tool-fs-search` / `tool-skill` / `tool-todo` / `tool-jobs` | P1-05、P1-07、P1-08、P1-11、P1-12 | [#100](https://github.com/Casper-Mars/cordis-rs/issues/100) |
| P1-14 | Headless driver 与端到端验收 | 最小 headless driver + 22 行最小 profile + S1–S7 与 AC 总验收 | P1-01…P1-13 | [#101](https://github.com/Casper-Mars/cordis-rs/issues/101) |

### 6.2 依赖图与排期

```
无依赖层：  P1-01 会话     P1-03 LLM     P1-07 fs+沙箱
              │             │  │            │
              ├→ P1-02 持久化│  │            └→ P1-08 进程/shell ─→ P1-12 spill/jobs
              ├→ P1-05 工具管线 ─┤                        │
              │      │        │  │                        │
              │      ├→ P1-09 审批/权限/凭证               │
              │      │        │  │                        │
              │      └────────┴──┴→ P1-06 agent loop       │
              │                     │                     │
              │                     └→(P1-03) P1-04 提示词 ─→ P1-11 上下文/技能
              └→ P1-10 工作目录
                                   P1-05+P1-07+P1-08+P1-11+P1-12 → P1-13 最小工具集
            全部 → P1-14 headless driver + e2e 验收
```

- **可并行的第一层**：P1-01 会话、P1-03 LLM、P1-07 fs+沙箱（三张卡互不依赖，可并行）
- **关键路径**：P1-01 → P1-05 → P1-06 → P1-14（契约链最长）；P1-07 → P1-08 → P1-12 → P1-13 为第二条长链
- **建议节奏**：第一轮 P1-01 / P1-03 / P1-07 并行；第二轮 P1-02 / P1-05 / P1-08 / P1-10；第三轮 P1-04 / P1-06 / P1-09 / P1-12；第四轮 P1-11 / P1-13；收口 P1-14。整体时间盒 2 周（§10）

### 6.3 单元验收要点（细则见各 issue）

| 单元 | 验收要点（摘要） |
|---|---|
| P1-01 | 事件 → messages / request series 与 TS 一致；「模型可见 = 已落日志」；事件词汇完整；内存 store 可跑 |
| P1-02 | 重启读回；TS↔Rust 三向交换；projection 一致；checkpoint 落点；黄金样本入仓 |
| P1-03 | 流式词汇；SSE 解析（text/reasoning/tool_call/usage/finish）；重试；token 计量可重放；录制回放用例 |
| P1-04 | section 顺序与稳定前缀；tool schema 注入；variables；同输入同文本（黄金对照） |
| P1-05 | waterfall 顺序；失败补 tool result；取消/超时；native 可见性；ptc 接口可编译 |
| P1-06 | turn/step/inbox；pre-step；retry/取消；mock LLM 跑通完整 turn |
| P1-07 | fs 接缝；三种 sandbox mode 围栏；policy 解析；越界可读报错；逐后端回归 |
| P1-08 | subprocess 接缝；bash-local 语义；bash-sandbox；进程树清理；后台作业接口留出 |
| P1-09 | 审批四态；预设联动；凭证读取；拒绝路径可观察 |
| P1-10 | 目录变更 + 通知；工具/进程使用新目录；重启后保持 |
| P1-11 | 指令加载进提示词；skill 注册表 + 文件系统 provider；缺失/冲突不崩 |
| P1-12 | 溢出落盘 + 占位引用；预算策略；jobs 五操作；与 tool-jobs / tool-bash 联动 |
| P1-13 | 6 个工具 schema 黄金对照；走对应接缝；grep 行为对齐；todo 入日志；每工具成功+失败两用例 |
| P1-14 | S1–S7 全过；AC-P1-01…08 全过；差异清单；39 行回归 skip 并标注 |

## 7 整体验收（P1-14 的出口）

| 编号 | 验收 | 判据 |
|---|---|---|
| AC-P1-01 | headless 多轮会话跑通 | §4 的 S1/S2/S3 三条场景可执行且全过；进程退出码 0 |
| AC-P1-02 | 重启恢复 | S4：杀进程后 `--session <id>` 续跑，读回完整历史（含 tool_call / tool_result / approval 事件），下一轮上下文正确 |
| AC-P1-03 | session v4 双向兼容 | S6：TS 写 → Rust 读并追加 → TS 再读成功；Rust 写 → TS 读成功；黄金样本用例入仓（脱敏） |
| AC-P1-04 | tool-call 序列一致 | S7：录制回放下 tool-call 名称 + 参数 + 顺序与 TS 版一致；差异必须写进差异清单并说明原因 |
| AC-P1-05 | 管线语义 | waterfall 顺序、tool 执行失败补 tool result（不崩、不吞）、取消语义、超时语义各至少 1 个用例；`spill` 溢出落盘与预算策略用例 |
| AC-P1-06 | 审批 | S3：批准与拒绝两条路径；拒绝后工具结果与事件入日志，模型能看到 |
| AC-P1-07 | 内核零特化 | 产品层 crate 之外不改 cordis-core / cordis-loader / cordis-runtime 的既有 API；`cargo grep` 无 dsh 字样进内核 |
| AC-P1-08 | 最小 profile 可启动 | 本期 22 行（§5.4）组装成 profile 可启动并跑完 S1；完整 39 行回归用例存在但 skip |

**验收不通过即不结单**；差异清单（与 TS 版的行为差异）是交付物之一。

## 8 指标与约束

| 项 | 目标 |
|---|---|
| 时间盒 | 2 周（从首个单元开工日起）——到点未达 AC-P1-01/02/03 即触发 §10 |
| 单元粒度 | 一个单元一个 issue；一个单元可单独结单（不要求等其它单元） |
| 依赖 | cordis-rs M1–M5 已完成；PR #85（parity 基线 `e018ed8`）需先合入 |
| 样本 | 1 份 TS 版真实 `session v4` JSONL（脱敏）；1 份录制模型响应（S7 用） |
| 环境 | 与 dsh TS 版同模型、同参数；API key 走 env（`DEEPSEEK_API_KEY`） |
| 边界 | 内核零特化；不 fork dsh 协议；不改 cordis-rs 既有里程碑的验收口径 |

## 9 依赖、风险与实现口径

### 9.1 依赖

- cordis-rs `main`（M1–M5）；issue #80 / PR #85 —— parity 账本对齐 `e018ed8`（否则 contracts 有偏差）
- dsh 仓库可读对照（`deepseek-harness@e018ed8`）
- 一份真实 session v4 样本（无现成的，需要采）

### 9.2 风险

| 风险 | 影响 | 处置 |
|---|---|---|
| `session v4` 格式细节（zstd 档、世代、独占发布）复刻不全 | AC-P1-03 不过 | 本期先做不压缩档；黄金样本 + 三向交换；Kill criteria 触发就暂停固化规范 |
| `agent-loop` 的 pre-step / retry / waterfall 语义在 TS 里是隐式约定 | 复刻偏差、返工 | 先读源码把 `agent-loop` 的行为项写进账本（复用 cordis-rs 的 parity 做法），再实现 |
| 工具管线的超时/取消语义与 JS 异步模型不同 | 行为不一致 | 语义按「行为一致」判，不按「JS 原样」判；必要时用产品层状态机显式表达 |
| 上游 dsh 仍在演进（vendor 每日 CI watch） | 契约漂 | 以 `e018ed8` 为基线；漂移由 watch 告警，不在本期追版本 |

### 9.3 已定的实现口径（不重开讨论）

1. **行为对齐，不移植实现手段**：TS 版用内嵌 `!!js` 表达式 + schemastery 表达配置组合语义；Rust 可换载体（声明式条件 / 独立配置格式），只要分层顺序、整行 `config` 替换、条件启用一致。**不移植 JS 求值器**。
2. **不搬 JS 异步模型**：单线程逻辑内核（cordis-rs 既有原则）；「await / veto / 并发 update 只发布最新有效值」按行为对齐。
3. **UI / 协议外壳留 TS**：T5 协议面与 T6 UI 不进本期，也不替代。
4. **PTC 留接口**：`tool-registry-ptc` 只定义接口，实现与 `ptc-runtime-node` 一起放批次 2/3。
5. **不打包 Node**：`tool-fs-search` 用 Rust crate；需要 Node 的地方（PTC）留后。

## 10 Kill criteria 与时间盒

| # | 条件 | 动作 |
|---|---|---|
| K1 | 批次开工起 **2 周**内 `session.v4` 无法与 TS 版双向兼容 | 暂停实现，先固化格式规范（写进 `docs/parity.md` + 样本），再重排 |
| K2 | `agent-loop` 的 waterfall / pre-step 需要大面积模仿 JS 行为 | 回退混合方案（Rust 内核 + TS loop），本期内出方案 |
| K3 | 到点只跑通 S1/S2 且没有任何落盘/恢复能力 | 降级为「S1 单轮问答可跑」重新排期 |
| K4 | 需要改 cordis-core / cordis-loader / cordis-runtime 的既有 API 才能承接 dsh 语义 | 停，回到 cordis-rs 层解决，不在产品层绕 |

## 11 已拍板（2026-12-25，负责人 D21）

| # | 议题 | 拍板结果 | 落地动作 |
|---|---|---|---|
| 1 | P1 是否落在 cordis-rs 仓库 | **落 cordis-rs 仓库** | `docs/roadmap.md` 升 v0.15：§0 补 P1 目标面并把「不是目标」收窄为 P1 之外、§1 里程碑表加 P1 行、§8 边界表三行改归属并加边界口径（dsh 名词只在产品层 crate）、§9 映射加 P1、§11 加 P1 一行、§12 第 31–35 条；候选 crate 名取 `dsh-core`（如需改名成本极低）；总览 issue #86 |
| 2 | 验收口径 | **接受 §5.4 的拆法** | P1 验收 = headless 最小 driver 跑通 S1–S7 + 本期 22 行最小 profile 可启动；完整 `sdk-minimal` 39 行留批次 3 回归（AC-P1-08 的 skip 用例） |
| 3 | 产品层 crate 形态 / 命名 | **单 crate 多模块**，名 `dsh-core` | 不按 T0 12 个包拆 crate；契约稳定后再评估拆分；`Cargo.toml` 工作区新增成员按此建 |

拍板日期：2026-12-25；记录人：CTO；原始指示见 issue #86 评论 / 本会话（负责人 2026-12-25 拍板「1、落在cordis-rs仓库，修改roadmap。2、接受拆法。3、单crate多模块」）。

## 12 变更记

- v1.2（2026-12-25，CTO）：§11 三项待拍板 → 已拍板（D21，落 cordis-rs 仓库 / 接受验收拆法 / 单 crate 多模块 `dsh-core`）；§0.1 末段同步。roadmap v0.15 已改边界与里程碑（P1）。
- v1.1（2026-12-25，CTO）：按负责人指示把批次 1 切成 **14 个独立需求单元**（§6，一单元一 issue：#88–#101），补依赖图与排期、单元验收要点；§5.1 补「单元」列；其余章节随编号顺延。
- v1.0（2026-12-25，CTO）：初稿。来源《插件全景》§14 批次 1；补 §5.4 的 `sdk-minimal` 39 行覆盖对照（发现验收口径需拆）、§11 待拍板 3 条。
