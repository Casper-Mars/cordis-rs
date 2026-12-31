# 模块页：系统提示词装配（P1 · dsh-core）

> P1-04（issue #91）：dsh 产品层 · 批次 1「单会话竖切」的第四个单元落成**系统提示词装配**
> —— `dsh-core` 的一个模块 `system_prompt`（**13 个文件**，五层：值 / 纯算法 / 注册表面 / 服务 / 工具桥），
> 建在 P1-01 / P1-02 / P1-03 / P1-05 之上、**不改内核既有 API**（D21；不新建 crate、不加依赖、
> 不改 `error.rs` 的 37 条码表）。
> 行为项账本在 [docs/parity-p1.md](../../docs/parity-p1.md) 的 **P104 组 29 行**（B1–B29；本页覆盖全组），
> 差集门 `scripts/check-p1-parity-items.sh`（`EXPECTED_TOTAL=152`），逐条断言在 `crates/dsh-core/tests/` 的十二个新目标里（账本行落在七个：`p104_sections` / `p104_context_vars` / `p104_tools_order` / `p104_assemble` / `p104_admission` / `p104_projection` / `p104_config`）。

## 改哪儿

| 要改的东西 | 落点 |
| --- | --- |
| 服务面 `ctx.systemPrompt`：**11 个服务入口**对应上游的 11 个方法（`section` / `context` / `suppress_runtime_context` / `tools` / `variable` / `assemble` / `refresh_context` / `system_updates`；`getSectionOrder` / `getContextOrder` 挪成 `order` 的模块级纯函数，私有 `toolOrder` 变成配置载体 `update_config` / `config`），另加 `new` / `new_with_config` / `on_assemble` / `on_change` / `forget_session` / `diagnostics` 的加法入口 | `crates/dsh-core/src/system_prompt/service.rs#SystemPrompt`（服务键 `crates/dsh-core/src/system_prompt/service.rs#SYSTEM_PROMPT`，类型是 `ServiceKey<SystemPrompt>`；插件 `crates/dsh-core/src/system_prompt/service.rs#SystemPromptPlugin`） |
| 段 / context / 装配面 / `source.sections` 记录 / 投影状态的值 | `crates/dsh-core/src/system_prompt/values.rs#PromptSection`、`crates/dsh-core/src/system_prompt/values.rs#SectionState` |
| 错误面 `PromptFault`（19 变体、`non_exhaustive` 属性、逐条文案常量） | `crates/dsh-core/src/system_prompt/fault.rs#PromptFault` |
| 段序表（33）与 context 序表（8）+ UTF-16 码元名序 | `crates/dsh-core/src/system_prompt/order.rs#PromptSectionOrder`、`crates/dsh-core/src/system_prompt/order.rs#compare_names` |
| `AssembleContext`（session / scope / cancel + `TypeId` 扩展袋） | `crates/dsh-core/src/system_prompt/context.rs#AssembleContext` |
| 严格插值与四个渲染函数 | `crates/dsh-core/src/system_prompt/render.rs#interpolate`、`crates/dsh-core/src/system_prompt/render.rs#render_prompt` |
| `toolOrder` 形状校验与排序（`<unlisted-tools>` rest） | `crates/dsh-core/src/system_prompt/tool_order.rs#validate_tool_order`、`crates/dsh-core/src/system_prompt/tool_order.rs#order_tools` |
| 准入纯决策（append / replace / rebuild 的判定表）、通知文案、`source.sections` 读写 | `crates/dsh-core/src/system_prompt/admission.rs#assemble_system_admission` |
| `systemSections` 投影（`stateVersion: 4`、两条事件 fold） | `crates/dsh-core/src/system_prompt/projection.rs#section_admissions_definition` |
| 作用域层表与每会话保留表 | `crates/dsh-core/src/system_prompt/layers.rs#PromptLayers`、`crates/dsh-core/src/system_prompt/layers.rs#RetainedSources` |
| 两个事件的产品层钩子链（`system-prompt/assemble` / `system-prompt/change`） | `crates/dsh-core/src/system_prompt/hooks.rs#PromptHookChain`、`crates/dsh-core/src/system_prompt/hooks.rs#AssembleNext` |
| 工具桥（**唯一** `use crate::tools` 的文件）：schema provider + `guidance` 段派生 | `crates/dsh-core/src/system_prompt/tools_bridge.rs#builtin_provider`、`crates/dsh-core/src/system_prompt/tools_bridge.rs#guidance_sections` |
| 行为项账本与例外 | `docs/parity-p1.md#行为项`（§9.5 的 P104 组 29 行）、`docs/parity-p1.md#例外与差异`（E1–E11） |
| 黄金对拍的样本与 sha 门 | `crates/dsh-core/tests/fixtures/p1-04/manifest.json`、`scripts/check-p1-04-fixtures.sh` |

## 别碰哪儿

- **内核四 crate 与 `error.rs` 的 37 条码表零改动**：`PromptFault` 是模块自己的 `non_exhaustive` 枚举（不进 `session.*` 码表，例外 E11）；投影里的畸形记录沿用 `session.log_corrupt`。
- **依赖方向不能反向**：`crates/dsh-core/src/tools/` 里不出现 `system_prompt`（P1-05 的 E11 就在这条上）；值层四个文件（`values` / `context` / `fault` / `order`）不 `use` 服务与注册表面；纯算法 `render` / `tool_order` / `admission` 的公开函数不收 `Context`、不读 `RefCell`（`p104_bridge_scope` 的源码断言守着）。
- **`guidance` 段是装配时派生的、不是注册**（例外 E3）：可见工具集合为空 ⇒ **不派生该段（段不存在）**（不是「段存在而文本为空」）；显式同名 `section()` 赢（上游是最新注册赢）；`text` 只支持静态串；派生段不进 `PromptLayers`。
- **两个 `system-prompt/*` 事件不走内核事件总线**（例外 E8）：挂在 `system_prompt::hooks` 的钩子链上；`AssembleNext::call(presentation)` **带参**（上游 `next()` 无参、靠就地改 `assembly`，Rust 值语义下是必要的形态替换）；事件名逐字保留。
- **监听者失败不回滚贡献**（例外 E9）：`system-prompt/change` 的监听者 panic 只记一条 warn、**没有计数字段**、那次贡献仍在；`system-prompt/assemble` 的监听者回 `Err` **原样上抛**（那一次装配失败），`next` 两次 ⇒ `Invariant`。
- **配置是自建可更新载体**（例外 E7）：五字段每次装配读当前值、更新不重挂载；`update_config` 是**局部补丁**（只给要改的键；`toolOrder: null` 清空顺序），`update_config(Value::Null)` 是 no-op 但仍计 `config_updates`；非法 `toolOrder` 更新只 warn 一次并沿用上次有效值（`tool_order_warnings`）；初始非法值让插件加载失败（`plugin.invalid`）。
- **`fingerprint` 两处正文相同 —— 必须同步改**（例外 E10）：`crates/dsh-core/src/system_prompt/admission.rs#fingerprint` 与 `crates/dsh-core/src/llm/assembler.rs#fingerprint` 的 FNV-1a 64 逐行相同（`MessageId` 由内容 + 来源派生 `system-{:016x}`，上游是 `randomUUID`）；改一处不改另一处，同一段内容在两个模块里会算出不同 id。
- **`session_tables` 是保留表的会话张数**（例外 E6）：不是段名条数；`forget_session` 与插件卸载 ⇒ 0；**detach 后再装配仍是 1**（装配第 1 步清掉条目、第 3 步又把本次可见段记回来）。
- **`retirements` 只数写出去的**：`system_updates` 返回消息的 `source.sections` 里的 `retired` 记录（rebuild 不带通知、不计）；**以服务方法返回为准**（不是已落日志条数），调用方不写又重算会重复累加。
- **不注册任何内建变量**：`{{provider}}` / `{{model}}` 由 P1-06 的 loop 注册；`AssembleContext` 只填不改（`toolStep.agent === scope` 的配对归 P1-06）；同步装配没有中断点，`cancel` 只给 provider 读（例外 E5）。
- **保留表进程本地**（例外 E6）：不在日志里，重启即丢（上游 README 的 Known Limitations 同一条）。
- **`assemble` 的捕获面**（例外 E1）：`PromptAssembly` 携带 `session` 与 `rendered`、**不携带投影句柄**；带会话装配而句柄没挂（服务不经插件直接构造）⇒ `PromptFault::Session(session.data_unavailable)` 且不计入 `assemblies`（例外 E11）。

## 为什么

- **一个模块 13 个文件、五层分开**：值层只有数据、纯算法值进值出、注册表面管层表与释放生命周期、服务是门面（不写判定规则）、`tools_bridge` 是唯一认 `tools` 的文件 —— 所以 `tools → system_prompt` 那条反向边不存在（方案 §4.2；这也是 `guidance` 选「装配时派生」而不是改 `tools.register` 的原因）。
- **服务只在 `systemSections` 投影注册成功之后才 `provide`**：插件 `apply` 的顺序是 `from_value` → `new_with_config` → 注册投影 → `provide` → 注册内置 tool provider（仅当 `TOOLS` 可解析）；上游「projection 没就绪时 `ctx.systemPrompt` 不可见」那条照搬。
- **三个内建段在 `new_with_config` 里注册**（`harness:identity` / `deployment:persona-prefix` / `deployment:persona-suffix`）：归属服务自身的 fiber，卸载一起走；`new` 是最小构造（无配置、不注册内建段）。
- **`system_updates` 改成服务方法**（例外 E1）：同步 waterfall 下比较不做成闭包，改由服务方法按「提交时读状态」做；空 head 预留看的是**全部表面节点**（`surface.nodes` 为空），不是 `system_nodes`。
- **`tool_names` 是 P1-05 的唯一加法**（例外 E2）：`toolOrder` 的「已知但被限制」判据靠它 —— `known` 里有、`schemas` 里没有的名字不报错也不出现。
- **`TOOLS` 的解析时机是残余风险**：`SystemPromptPlugin` 的 `apply` 只在**挂载那一刻**解析一次 `TOOLS` 并注册内置 provider（抓一个 `Rc<ToolsService>` 的 `builtin_provider`），而 `guidance_sections` 每次装配现取 `ctx.get(&TOOLS)` —— **`system-prompt` 早于 `tools` 挂载就会静默空工具集**（provider 没注册，装配出空工具集、不报错）。装配顺序由 P1-06 的 loop 保证（`tools` 先挂），本模块不改。
- **口径**：账本 `EXPECTED_TOTAL=152`（P101 29 + P102 22 + P103 39 + P104 29 + P105 33，零豁免）；`check-deps.sh` PASS 26（依赖面没动、一条不改）；`check-test-shards.sh check` 的 `dsh-core` 测试目标 **91**（P1-04 新增 12 个）；`check-p1-04-fixtures.sh` 核 57 份黄金样本（sha256 + 字节数 + `ts-verdict.json`）。

## 例外（不在 §9 编号里）

P1-04 的十一条（E1–E11）逐条记在 `docs/parity-p1.md#例外与差异`：`assemble` 同步化 + `systemUpdates` 改服务方法（E1）、`ToolsService::tool_names` 只读访问器（E2）、`guidance` 段落装配时派生（E3）、退役通知取最后一次装配观察到的有效定义（E4）、`AssembleContext` 用 `TypeId` 扩展袋且 `cancel` 无中断点（E5）、每会话保留表按 `SessionId` 且进程本地（E6）、配置自建可更新载体（E7）、两个事件走产品层钩子链且 `AssembleNext::call` 带参（E8）、监听者失败不回滚且 `change` 没有计数（E9）、`MessageId` 派生且 `fingerprint` 两处同步改（E10）、`PromptFault` 不进 `session.*` 码表并补 `assemble` 无投影句柄一条（E11）。**P1-05 的 E1–E13 是另一个单元的编号**，引用时看单元。

## 相关

- [决策 D21：dsh 产品层落入本仓库（批次 1 立项为 P1）](../decisions.md)
- [上一单元的模块页：工具注册与执行管线 tools](tools.md)（`guidance` 字段与 `tool_names` 在那一侧）、[token-meter](token-meter.md)、[llm](llm.md)（`fingerprint` 的另一处）
- [会话持久化 v4 JSONL](session-persistence.md)（`systemSections` 投影接缝在那一侧）
- 技术方案：`cordis-rs-issue91-P1-04-系统提示词装配-技术方案-v1.0.md`（§4 分层 / §5 数据模型 / §6 接口契约 / §9 用例与判据 / §10.2 门禁 / 附录 A 账本 29 行 / 附录 D 例外 11 条）
- 门禁命令：`bash scripts/check-p1-parity-items.sh`、`bash scripts/check-p1-04-fixtures.sh`、`bash scripts/check-deps.sh`、`bash scripts/lint-wiki.sh`、`cargo test -p dsh-core`
