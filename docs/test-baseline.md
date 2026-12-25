# 行为基线测试清单

> M0 交付物 · 2026-12-17
> 范围：deepseek-harness 中覆盖 Cordis 生命周期、effect、配置解析/热更新、loader/patch/include、HMR 的测试用例。
> 状态图例：`待移植`（Rust 侧尚未实现）、`已移植`。移植目标为「同行为断言」，不要求同代码结构。
> **范围说明（2026-12-17 定稿）**：本项目目标 = 重写 dsh 的 Cordis V4，M1 只做 §1（T-LIFE-01–11）。§3.2 的 profile / bootstrap 用例与 `packages/boot/*` 来源（user patches、config-dump、profile reconciliation）属 dsh 产品层，**不属本项目目标**（见 roadmap §8）；§2 的表达式相关用例已随 D9 作废（见 parity §7 第 6 条）。
> 来源路径均在 `deepseek-harness/`（vendor 基线 commit 见 `vendor/README.md`）。
> **M2 状态（2026-12-19）**：M2 范围内的 §2、§3 每组都有「已移植 / 不适用 / 部分映射」状态与落点，没有遗留的「待移植」M2 项；M2 两个退出条件的判据组见 §3.9。§4（HMR）与 §5（CLI / app-boot 辅助）仍是 M3 与 dsh 层（已移出目标，见 `docs/roadmap.md` §8）的清单。

## 1. 生命周期与 Effect（最高优先级，M1）

来源：`packages/extensions/tool-cordis/tests/cordis-lifecycle.spec.ts`（11 个用例）

| ID | 用例（行为断言） | 目标 |
| --- | --- | --- |
| T-LIFE-01 | effect 对重入 owner restart 可见，并等待 setup 与 cleanup 全部完成 | M1 |
| T-LIFE-02 | 同步 setup 抛出时回滚已收集 cleanup 与 owner-list 条目 | M1 |
| T-LIFE-03 | 同步 setup 失败后，重入 owner restart 等待异步 rollback | M1 |
| T-LIFE-04 | 普通 teardown 同步；public disposer 单次执行 | M1 |
| T-LIFE-05 | unloading 期间拒绝新 effect 注册 | M1 |
| T-LIFE-06 | 子 fiber PENDING/LOADING 期间 effect 注册仍合法 | M1 |
| T-LIFE-07 | `internal/plugin` 在子激活前添加的 inject 依赖被解析 | M1 |
| T-LIFE-08 | `internal/plugin` 发布同步抛错时回滚 parent 与 runtime 所有权 | M1 |
| T-LIFE-09 | teardown 通知失败被隔离，不阻断所有权清理与其它观察者 | M1 |
| T-LIFE-10 | LOADING 父 fiber join 在 unload 快照前启动的子清理 | M1 |
| T-LIFE-11 | `internal/plugin` 期间父 dispose 等待未发布子 fiber 到达静默 | M1 |

**状态（2026-12-18）**：T-LIFE-01–11 已全部移植并通过（M1）：T-LIFE-01–06、10 在 `crates/cordis-core/tests/effect_lifecycle.rs`，T-LIFE-07/08/09/11 在 `crates/cordis-core/tests/plugin_events.rs`；实现与断言对照见 `docs/tech/m1-kernel-design-v1.1.md` §10.1 与附录 A。

补充：`cordis/src/fiber.ts` 的 `FiberState` 迁移、`internal/status`、`await/restart/update/dispose`、`_getState`、失败记录（`_error`）；没有独立单测文件，要求由 M1 翻译上述用例 + 新增状态机矩阵测试覆盖。

## 2. volatile 配置与配置 diff（M2）

### 2.1 来源：`scripts/volatile-config.spec.ts`（10 个用例）

| ID | 用例 | 目标 |
| --- | --- | --- |
| T-VOL-01 | volatile schema 解析引用（有默认值/缺省值），保留 schema 元数据 | M2 |
| T-VOL-02 | 快照复制并冻结数据，不冻结输入 | M2 |
| T-VOL-03 | 拒绝重复包装；支持整个数组或 union 作为 volatile 值 | M2 |
| T-VOL-04 | 序列化 schema 保留普通字段与 secret 遍历 | M2 |
| T-VOL-05 | 接受无元数据序列化节点，并检查嵌套 volatile 声明 | M2 |
| T-VOL-06 | 递归 lazy schema 只对提供的数据解析 | M2 |
| T-VOL-07 | 比较忽略引用内容但保留普通差异 | M2 |
| T-VOL-08 | 通过共享配置容器枚举引用，不进入快照/循环 | M2 |
| T-VOL-09 | 稀疏数组空槽双向按 undefined 比较 | M2 |
| T-VOL-10 | 不支持的 volatile 值以带路径的校验 issue 报告 | M2 |

**状态（2026-12-18）**：T-VOL-01–10 已移植并通过（M2）：落点 `crates/cordis-core/tests/volatile_config.rs`（`t_vol_01_*` – `t_vol_10_*`）；实现 `crates/cordis-core/src/schema/{volatile.rs,resolve.rs,simplify.rs,node.rs}`；重复包装的类型层拒绝见 `crates/cordis-core/src/schema/volatile.rs` 的 `compile_fail` doctest（S11）。与 JS 的形态差异（普通 JSON 没有 class 实例 / 环 / undefined）在各条用例里写明。

### 2.2 来源：`scripts/loader-config-diff.spec.ts`（11 个用例）

| ID | 用例 | 目标 |
| --- | --- | --- |
| T-DIFF-01 | 冻结 raw 输入下忽略 volatile 字段，不执行 schema 回调 | M2 |
| T-DIFF-02 | 忽略缺省/嵌套/整对象/数组/union 的 volatile 字段 | M2 |
| T-DIFF-03 | 保留普通字段、未知字段、对象默认值与父表达式 | M2 |
| T-DIFF-04 | 普通 raw 变化即使校验归一化后相等仍视为变化 | M2 |
| T-DIFF-05 | 无 schema 时严格按 raw 值比较 | M2 |
| T-DIFF-06 | 递归 schema 保守比较，按路径访问共享 schema 节点 | M2 |
| T-DIFF-07 | 缺省对象等价于默认值，同时保留普通字段差异 | M2 |
| T-DIFF-08 | 父表达式编辑保留，即使标记名匹配 volatile 字段 | M2 |
| T-DIFF-09 | 稀疏数组普通编辑双向可检出 | M2 |
| T-DIFF-10 | 名称匹配 Object 原型属性的未知字段也参与比较 | M2 |
| T-DIFF-11 | 无元数据序列化 schema 节点比较 | M2 |

**状态（2026-12-18）**：T-DIFF-01–11 已移植并通过（M2）：落点 `crates/cordis-core/tests/config_diff.rs`（`t_diff_01_*` – `t_diff_11_*`）；实现 `crates/cordis-core/src/schema/diff.rs`（`equal_except_volatile`：不执行回调、不校验、不改输入）。

### 2.3 来源：`scripts/loader-volatile-update.spec.ts`（20 个用例）

| ID | 用例 | 目标 |
| --- | --- | --- |
| T-LV-01 | 更新整配置引用并报告根路径 | M2 |
| T-LV-02 | 在一个本地事件前提交全部引用且不 remount | M2 |
| T-LV-03 | 无效更新保留引用；混合更新替换引用 | M2 |
| T-LV-04 | volatile 变更绕过自定义 update hooks；混合变更保留 hook | M2 |
| T-LV-05 | 比较普通 Date/数组；保留非 volatile 的 restart 行为 | M2 |
| T-LV-06 | 依赖替换后解析 pending 更新并创建新引用 | M2 |
| T-LV-07 | 修改的类实例与循环普通配置触发 remount | M2 |
| T-LV-08 | volatile 数组内 undefined 与 null 区分 | M2 |
| T-LV-09 | 真实 YAML 重载；普通值持久化独立于自定义 update hooks | M2 |
| T-LV-10 | 经 Group/Include 更新 volatile 子项并保存普通配置 | M2 |
| T-LV-11 | 就地提交 volatile 编辑并保留直接 Fiber 更新 | M2 |
| T-LV-12 | 仅 volatile 更新通过 config hook 解析，不 patch entry context | M2 |
| T-LV-13 | 无效候选记日志并保留引用；其它 entry 仍提交 | M2 |
| T-LV-14 | 表达式解析到不同普通值时 remount | M2 |
| T-LV-15 | 普通 URL transform 按值比较；表达式结果变化时 remount | M2 |
| T-LV-16 | 普通父表达式移除活跃引用路径时 remount | M2 |
| T-LV-17 | 缺省对象变为显式默认值时保持普通插件挂载 | M2 |
| T-LV-18 | noSave volatile 值在 no-op entry update 中作为 pending raw 保留 | M2 |
| T-LV-19 | 失败的通知监听者被隔离，并按 Context receiver 派发 | M2 |
| T-LV-20 | 普通字段解析成新类实例时 remount 而非提交 | M2 |

> 注：文件共 20 个 `it`（上表按行为索引；以源文件为准）。

**状态（2026-12-19，loader 与 Include 的写回路径落地）**：14 条已移植、6 条不适用。Rust 落点集中在 `crates/cordis-loader/tests/volatile_update.rs`（行 8–26 的模块表逐条列着用例名）与 Include 面（`crates/cordis-loader/tests/include_persist.rs`：`t_lv_09_include_reloads_real_yaml_and_persists_plain_values` / `t_lv_10_include_patch_update_commits_volatile_children_without_remounting` / `t_lv_12_include_file_volatile_update_parses_through_the_config_hook_only`）；实现是 `crates/cordis-loader/src/entry.rs#Entry::update` 的判定顺序（§8.2 第 1–7 步）与 `Entry::commit_volatile`（K11 三条硬规则）、`crates/cordis-loader/src/loader.rs#write_back`（`internal/commit` 回写）与 `reload_log`、`crates/cordis-loader/src/include.rs#Include` 的 journal 接线（读 → 对账 → 应用 → 写回 / drain），以及 `crates/cordis-core/src/fiber.rs` 的加性五方法（`config_ordinary` / `config_refs` / `set_config_raw` / `update_no_save` / `refresh_dependencies`）。判据与差异见 `docs/parity-schema.md` 的 S27–S30 / S33–S34。

| ID | 状态 | 落点 / 不适用理由 |
| --- | --- | --- |
| T-LV-01 | 已移植 | `t_lv_01_updates_a_whole_config_reference_and_reports_the_root_path`（根 volatile 引用 + 空路径） |
| T-LV-02 | 已移植 | `t_lv_02_commits_all_references_before_one_local_event_without_remounting` |
| T-LV-03 | 已移植 | `t_lv_03_keeps_references_on_invalid_updates_and_replaces_them_on_mixed_updates` |
| T-LV-04 | 已移植 | `t_lv_04_bypasses_custom_update_hooks_for_volatile_changes_and_retains_them_for_mixed_changes` |
| T-LV-05 | 已移植 | `t_lv_05_compares_ordinary_values_and_keeps_non_volatile_remount_behavior` |
| T-LV-06 | 已移植 | `t_lv_06_resolves_pending_updates_and_creates_fresh_references_after_dependency_replacement` |
| T-LV-07 | **不适用** | 「修改的类实例与循环普通配置」不成立：Rust 的配置值是 `serde_json::Value` / `ConfigValue`（没有 class 实例、没有循环引用，整数与浮点分开存，账本 S21）。可映射的那半（普通值变了就走普通重挂）由 T-LV-05 与 `ordinary_fingerprint_mismatch_falls_back_to_the_ordinary_remount_and_logs` 钉住 |
| T-LV-08 | **不适用** | 「volatile 数组里的 undefined 与 null」不成立：Rust 没有 undefined（缺键与 null 的区分见账本 S1 / S24，数组元素没有空洞）；缺键 / null 的比较口径由 T-VOL-09 与 T-DIFF-09 覆盖 |
| T-LV-09 | 已移植（2026-12-19，Include 面本次补齐） | `crates/cordis-loader/tests/include_persist.rs`：`t_lv_09_include_reloads_real_yaml_and_persists_plain_values`（真实 YAML 文件重载只改 volatile → 引用提交不重挂；`Fiber::update` 的普通值经 `internal/commit` 回写 + `Include::flush` 落 YAML；`update_no_save` 不落盘；自定义 `internal/update` hook 只是观察者）；`crates/cordis-loader/tests/volatile_update.rs`：`commit_writeback_simplifies_the_runtime_config_and_reports_the_change`（回写形状 = `ConfigOps::simplify(typed)`）与 `t_lv_04_*`（volatile 变更绕过自定义 update hooks） |
| T-LV-10 | 已移植（2026-12-19，Group 面在 loader、Include 面本次补齐） | Group 面：`crates/cordis-loader/tests/volatile_update.rs` 的 `t_lv_10_group_reconcile_commits_volatile_children_without_remounting`；Include 面：`crates/cordis-loader/tests/include_persist.rs` 的 `t_lv_10_include_patch_update_commits_volatile_children_without_remounting`（直接更新 Include 的 fiber 配置加 patch → include 的 `internal/update` hook `Retain` 不重启 Include，`flush` 后子项 volatile 引用就地提交、`loader/volatile-update` 只发一次、include / group / consumer 的 fiber 身份不变） |
| T-LV-11 | 已移植 | `t_lv_11_commits_volatile_edits_in_place_and_retains_direct_fiber_updates` |
| T-LV-12 | 已移植（Include 面本次补齐） | `t_lv_12_volatile_only_update_parses_through_the_config_hook_without_patching_the_entry_context`（entry 直更面）；Include 面：`crates/cordis-loader/tests/include_persist.rs` 的 `t_lv_12_include_file_volatile_update_parses_through_the_config_hook_only`（文件重载只改 volatile → 经 `internal/config` hook 解析一次并提交引用 `[resolve, notify]`，不走 `internal/update`、不重挂） |
| T-LV-13 | 已移植 | `t_lv_13_logs_an_invalid_candidate_and_keeps_references_while_other_entries_commit` |
| T-LV-14 | **不适用** | 配置表达式（D9 不做）：`!!js` 在 YAML 层按 `config.expression_unsupported` 拒掉，没有「表达式解析」这一步；「解析出的普通值变了就重挂」那半由 T-LV-05 与 `ordinary_fingerprint_mismatch_falls_back_to_the_ordinary_remount_and_logs` 覆盖 |
| T-LV-15 | **不适用** | 同上（URL 与 transform 里的表达式都不做；URL 是普通字符串）。可映射的那半「普通字段按值比较」在 `t_lv_05_*`（`date` / `list` 普通值比较） |
| T-LV-16 | **不适用** | 「普通父表达式移除活跃引用路径」需要表达式（D9）；活跃引用路径上的 volatile 变更由 T-LV-02 / T-LV-03 覆盖 |
| T-LV-17 | 已移植 | `t_lv_17_keeps_an_ordinary_plugin_mounted_when_an_absent_object_becomes_its_explicit_default` |
| T-LV-18 | 已移植 | `t_lv_18_keeps_a_no_save_volatile_value_as_the_pending_raw_across_a_noop_entry_update` |
| T-LV-19 | 已移植 | `t_lv_19_isolates_a_failing_notification_listener_and_dispatches_to_the_owning_fiber` |
| T-LV-20 | **不适用** | 「普通字段解析成新类实例」不成立（Rust 没有 class 实例）；「不是提交而是重挂」这半由 `ordinary_fingerprint_mismatch_falls_back_to_the_ordinary_remount_and_logs` 钉住 |

### 2.4 新增：schema 语义用例（S-SCH-01–08，M2；方案 §10.1）

来源：`docs/tech/m2-config-loader-design-v1.0.md` §10.1 的「新增用例（本方案定的验收项）」；行为断言以 `docs/parity-schema.md` §1 为准。

| ID | 行为断言 | 状态（2026-12-18） | 落点 |
| --- | --- | --- | --- |
| S-SCH-01 | 默认值填充：缺键 / null / required / intersect 沿 list[0] 找默认 | 已移植 | `crates/cordis-core/tests/schema.rs` `s_sch_01_*` |
| S-SCH-02 | 解析错误路径与文案：`$.` / `[i]` / `[<key>]`，消息主体与账本 S2 / S13 一致 | 已移植 | `crates/cordis-core/tests/schema.rs` `s_sch_02_*` |
| S-SCH-03 | object 非 strict 并回未知键、tuple 保留多余元素、dict 键校验 | 已移植 | `crates/cordis-core/tests/schema.rs` `s_sch_03_*` |
| S-SCH-04 | union 按序试、intersect 严格支 + 非 strict 并回、transform 的 preserve 双输出 | 已移植 | `crates/cordis-core/tests/schema.rs` `s_sch_04_*` |
| S-SCH-05 | `simplify`：等于默认不落盘、volatile 取快照值、dict / object / array / union 的递归口径（dict 默认比较用 strict，S10） | 已移植 | `crates/cordis-core/tests/schema.rs` `s_sch_05_*` |
| S-SCH-06 | `loose` × `autofix` × `required` × 默认值的矩阵（方案 §6.1 的表逐行一例） | 已移植 | `crates/cordis-core/tests/schema.rs` `s_sch_06_*` |
| S-SCH-07 | volatile 路径约束：祖先 volatile / 数组 / 字典值 / 字典键 / union / tuple 下的 volatile 都报错 | 已移植 | `crates/cordis-core/tests/schema.rs` `s_sch_07_*` |
| S-SCH-08 | derive 往返：`validate(raw) → to_raw()` 等于简化后的 raw；未知字段不被吞掉 | 已移植 | `crates/cordis-core/tests/schema.rs` `s_sch_08_*`（手写 impl 的往返与未知字段）+ `crates/cordis-core/tests/derive_config.rs`（`#[derive(Config)]` 的往返 / 元数据 / volatile / lazy 递归 / 手写 `impl Schema` / 两条导入路径 / `#[serde(flatten)]` 保留未知字段） |

### 2.5 配置访问与两段式（K10 / API-19）：`scripts/cordis-config-access.spec.ts` 4 条 + T-VOL-06 / T-LV-12 面

**状态（2026-12-18）**：上游 4 条逐条处置如下（不适用的一面写明原因）；实现 `crates/cordis-core/src/fiber.rs`（两段式）与 `crates/cordis-core/src/config.rs`（`ConfigOps` 类型擦除接缝）。判据：`docs/tech/m2-config-loader-design-v1.0.md` §6.2 / §7.1.1（API-19）/ §8.1；parity K10 / P7。

| 上游用例（`scripts/cordis-config-access.spec.ts`） | 处置 | 原因 / Rust 落点 |
| --- | --- | --- |
| `keeps raw and running references unchanged while resolving valid or invalid candidates` | 已映射 | `crates/cordis-core/tests/fiber_state.rs` `config_access_raw_and_running_references_survive_candidate_resolution`：候选解析不发布、不换 raw、不改运行中的 volatile 引用（候选与运行中的引用是两个槽）；非法候选带 `$.value` 路径报 `ValidationError`；`apply` 只跑一次 |
| `uses the canonical fiber through registry wrappers and retains raw input without updating` | 部分映射 + 不适用的一面 | 不适用：Rust 没有 registry wrapper（`Fiber` 的 `Clone` 共享同一个 canonical cell）与不带重挂的 `rawConfig` 写口（raw 只经 `Fiber::update` 进来；`rawConfig = …` 的等价写口归 loader 的 entry 更新路径）。可映射的两面：`config_access_pending_raw_update_is_retained_until_injection`（raw 更新不写有效值；`resolve_config` 走 `internal/config` 钩子）与 `config_access_resolve_config_runs_only_the_config_hook`（`resolve_config` 不发布任何字段） |
| `publishes updates through registry wrappers to the canonical fiber` | 已映射 | `config_access_update_publishes_through_the_canonical_fiber`：`update` 经同一个 fiber 句柄发布新 raw / effective，重挂后的 `apply` 收到新配置 |
| `retains a pending raw update until its injection is available` | 已映射 | `config_access_pending_raw_update_is_retained_until_injection`：Pending 上的 `update` 只落 raw（不解析、无有效值），inject 就绪激活后发布 |

| 基线面 | 状态（2026-12-18） | 落点 / 说明 |
| --- | --- | --- |
| T-VOL-06（递归 lazy schema 只对提供的数据解析） | 已移植（既有，schema 面） | `crates/cordis-core/tests/volatile_config.rs` `t_vol_06_recursive_lazy_schemas_resolve_only_supplied_data`；本实现的惰性解析在 fiber 层另由 `config_access_pending_updates_do_not_resolve_and_activation_resolves_once` 钉（未激活更新 0 次 `validate`、激活 1 次） |
| T-LV-12 的「只经配置钩子解析、不 patch entry 上下文」面 | 配置钩子面已落；volatile 提交与 entry 上下文面归后续 loader | `config_access_resolve_config_runs_only_the_config_hook`：`resolve_config` 只走 `internal/config` waterfall，不走 `internal/update`、不发布任何字段（对照：真实 `update` 会走 `internal/update`）。T-LV-12 的另一半（`loader/volatile-update`、引用替换、`loader/patch-context`）属于 loader 的实现 |
| 新增（本实现）：未激活更新不解析、激活后只解析一次 | 已落 | `config_access_pending_updates_do_not_resolve_and_activation_resolves_once`（`validate` 计数）、`config_access_pending_raw_update_is_retained_until_injection` |
| 新增（本实现）：激活时非法配置 → `Failed` + `config.invalid`，旧有效值不被污染 | 已落 | `config_access_invalid_config_at_activation_fails_with_config_invalid`、`config_access_failed_activation_keeps_the_old_effective_value` |
| 新增（本实现）：依赖被替换后重挂时按新依赖重新解析 | 已落 | `config_access_dependency_replacement_resolves_against_the_new_provider`（inject 依赖替换 → 收敛 → 重解析） |
| 新增（本实现）：`ConfigOps` 五操作（schema / resolve / export / simplify / volatile_refs） | 已落 | `crates/cordis-core/tests/fiber_state.rs` `config_ops_exposes_the_five_schema_driven_operations`；实现 `crates/cordis-core/src/config.rs#ConfigOps`，`spawn_plugin` 时由 `P::Config` 构造 |
| 保留实例分支不写有效值（M1 语义保留） | 既有用例继续绿 | `crates/cordis-core/tests/events.rs` `s_evt_06_internal_update_chain_continues_past_a_removed_hook`（Retain：effective 不变、config_revision 不推进、raw 照落） |
| 新增（修订 #1）：配置解析失败被 dispose / 新 update 取代时不得写 error / 报 Failed | 已落 | `crates/cordis-core/tests/fiber_state.rs` `config_access_config_failure_superseded_by_dispose_reports_no_failed` / `config_access_config_failure_superseded_by_a_new_update_reports_no_failed`（清理挂起期间目标被取代；断言不 panic、不写 error、不发 Failed、状态正确） |

## 3. Loader / Include / Patch（M2）

### 3.1 `packages/boot/app-boot/tests/config-reload.spec.ts`（6 个用例）

| ID | 用例 | 目标 |
| --- | --- | --- |
| T-RELOAD-01 | include 文件缺失时写入并激活 initial entries | M2 |
| T-RELOAD-02 | 非法文件保留上一份好树并记录 warning，随后有效编辑生效 | M2 |
| T-RELOAD-03 | 每次重读重放 overlay patches 与 inserted entries（与初始加载一致） | M2 |
| T-RELOAD-04 | 同一基座上的层叠 patch：后一 patch 可配置/禁用前一 patch 插入的行 | M2 |
| T-RELOAD-05 | schema 拒绝后保留上一 fiber 配置；再次有效编辑可重试 | M2 |
| T-RELOAD-06 | 启动后组合共享同一 isolate realm 的一组行 | M2 |

**状态（2026-12-19，Include 的读链 / 对账与写回路径）**：T-RELOAD-01–06 已移植，落点 `crates/cordis-loader/src/include.rs#Include`（读链 / 对账 / 写回 / drain）与 `crates/cordis-loader/tests/include.rs` / `crates/cordis-loader/tests/include_persist.rs`。逐条：

| ID | 状态 | 落点 |
| --- | --- | --- |
| T-RELOAD-01 | 已移植（读链与对账） | `tests/include.rs`：`a_missing_include_file_writes_and_activates_the_initial_entries`（缺文件 → 写 `initial` 再读）、`an_existing_include_file_ignores_initial`（文件存在时不写 `initial`） |
| T-RELOAD-02 | 已移植（读链与对账） | `tests/include.rs`：`an_invalid_edit_keeps_the_last_good_tree_warns_and_the_next_valid_edit_applies`（非法文件只 warn 保留好树，随后有效编辑生效）；`include_persist.rs` 的 `a_bad_file_without_pending_changes_only_warns` 钉「无未落盘改动时读失败只 warn」 |
| T-RELOAD-03 | 已移植（读链与对账） | `tests/include.rs`：`patches_are_replayed_on_every_read_so_a_reload_matches_the_initial_load` |
| T-RELOAD-04 | 已移植（读链与对账） | `tests/include.rs`：`a_later_patch_layer_can_configure_or_disable_a_row_an_earlier_layer_inserted` |
| T-RELOAD-05 | 已移植（读链与对账） | `tests/include.rs`：`a_schema_rejection_keeps_the_previous_fiber_config_and_a_valid_edit_retries` |
| T-RELOAD-06 | 已移植（读链与对账） | `tests/include.rs`：`a_group_in_the_included_file_shares_one_isolate_realm_between_its_rows` |
| S-LD-10 | 已移植（读链与对账） | `tests/include.rs`：`changing_one_entry_config_remounts_only_that_fiber`（只改一条 entry 的 config → 只有它的 fiber 重挂；邻居不重挂）与 `anonymous_entries_reuse_ids_by_shape_and_parent_and_ids_stay_out_of_the_file` / `anonymous_group_children_reuse_ids_within_the_same_parent`（改邻居不重挂）；程序化树那边在 `tests/entry.rs` |

**口径**：T-RELOAD 的 include 读链只认 `.json` / `.yaml` / `.yml`，`.json` 与 YAML 走同一条解析（位置统一）；匿名 id「先只在内存，直到下次写盘」（`AnonymousIds` 跨轮复用「形状相同 + 同父」的旧 id，新 id 先写进内存行，下一次因运行时改动写盘时随文件行写出；见 `docs/parity-schema.md` S34 与设计 §8.3 第 4 步）。文件驱动的移除不写盘（只读不写，文件文本原样保留：`tests/include_persist.rs` 的 `file_driven_removal_keeps_file_text_and_stop_drains_runtime_edits`）。

### 3.2 `packages/boot/app-boot/tests/user-patches.spec.ts`（19 个用例）

| ID | 用例 | 目标 |
| --- | --- | --- |
| T-USERP-01 | 无 patch 文件返回 undefined；patch 列表解析并保留 `!!js` 表达式节点 | M2 |
| T-USERP-02 | 插入相对插件锚定到 patch 文件；断言名保持字面量 | M2 |
| T-USERP-03 | 读失败/YAML 非法/非顶层数组/条目非对象 → fail loud | M2 |
| T-USERP-04 | Include 配置保持字面量：嵌套行 `!!js` 属于该行 fiber | M2 |
| T-USERP-05 | 等行 inject 就绪后再解析 `!!js`；provider 替换后重解析 | M2 |
| T-USERP-06 | `disabled: !!js` 对照 loader context 求值；raw 保留供写回；update 后重算 | M2 |
| T-USERP-07 | profile reconciliation 保持未变 import 诊断 | M2 |
| T-USERP-08 | 无 launcher root Include 的 context 被拒绝 | M2 |
| T-USERP-09 | 移除曾失败 entry 不报告旧 activation error | M2 |
| T-USERP-10 | 未变失败 entry 报 warning；变更配置同失败则拒绝 | M2 |
| T-USERP-11 | entry 移除期间 settle 的 activation failure 被报告 | M2 |
| T-USERP-12 | 等待移除插件释放资源 | M2 |
| T-USERP-13 | boot with user patches：id 覆盖、insert、环境变量 `!!js` 插值 | M2 |
| T-USERP-14 | 缺省/空用户 patch 层不挂载 | M2 |
| T-USERP-15 | （profile 相关）与 app-boot reconciliation 同上 | M2 |

> 源文件共 19 个 `it`；上表列出直接覆盖 loader/patch/表达式/失败恢复的核心用例，其余 profile/bootstrap 用例归 M6。

**状态（2026-12-19）**：T-USERP 组是 dsh `packages/boot/app-boot` 的 **user patch 层**（profile / launcher 的层叠 patch 文件，属 dsh 产品层 → D14 / `docs/roadmap.md` §8 移出目标）；其中与 loader / patch / 两段式有对应关系的那半逐条处置如下，**本组没有待移植项**。

| ID | 状态 | 落点 / 不适用理由 |
| --- | --- | --- |
| T-USERP-01 | **不适用** | 「保留 `!!js` 表达式节点」随 D9 作废（`docs/parity.md` §7 第 6 条）；user patch 文件层属 dsh profile（D14）。patch 列表在 Rust 侧住在 include 行的 `config.patches` 上，由 S-PATCH-01–03 覆盖 |
| T-USERP-02 | 部分映射 | 「插入的相对名锚定在 patch 所属文件」= include 子树的 base 换成 include 文件自身：`crates/cordis-loader/tests/include.rs` 的 `include_resolves_path_against_base_url_and_rebases_children_on_the_include_directory`；「断言名保持字面量」= patch 的 `name` 不符跳过：`crates/cordis-loader/tests/patch.rs` 的 `a_matching_name_still_applies_the_patch` / `skipped_patches_warn_structured_messages_and_leave_no_keys` |
| T-USERP-03 | 已映射 | 读失败 / 非法 YAML / 非顶层数组 / 条目非对象都带 `stage` 与位置报出来：`crates/cordis-loader/tests/include.rs` 的 `initial_load_reports_read_parse_and_validate_failures_with_stages_and_locations`（`loader.config_file{stage=read\|parse\|validate}`） |
| T-USERP-04 | **不适用** | 「嵌套行 `!!js` 属于该行 fiber」随 D9 作废；`!!js` 在 YAML 层按 `config.expression_unsupported` 拒掉：`crates/cordis-loader/tests/yaml.rs` 的 `expression_tag_is_recognized_but_never_evaluated` |
| T-USERP-05 | 部分映射 | 「等 inject 就绪后再解析」= 两段式惰性解析：`crates/cordis-core/tests/fiber_state.rs` 的 `config_access_pending_updates_do_not_resolve_and_activation_resolves_once`、`config_access_dependency_replacement_resolves_against_the_new_provider`；`!!js` 重解析不适用（D9） |
| T-USERP-06 | **不适用** | `disabled` 只认布尔（`crates/cordis-loader/tests/entry.rs` 的 `validate_options_reports_every_rejected_field`），`!!js` 在 YAML 层就拒（D9）；「update 后重算」那半由 `crates/cordis-loader/tests/tree.rs` 的 `disabling_disposes_the_fiber_and_reenabling_starts_a_new_one` 覆盖 |
| T-USERP-07 | **不适用** | profile reconciliation 属 dsh 的 profile 层（D14 / `docs/roadmap.md` §8） |
| T-USERP-08 | **不适用** | 「无 launcher root Include 的 context」是 dsh launcher 的 profile 形态（D14） |
| T-USERP-09 | 部分映射 | 观察面的 `error` 口径（不抹旧值直到成功、恢复后清掉）：`crates/cordis-loader/tests/loader.rs` 的 `snapshot_reports_phase_error_source_and_fiber`；`remove` 对已不在本组的条目是空操作：`crates/cordis-loader/tests/self_dispose.rs` 的 `upstream_keeps_adopted_entries_and_does_not_report_file_driven_removal_or_owner_teardown` |
| T-USERP-10 | 部分映射 | 「配置被拒保留旧配置、有效编辑可重试」= T-RELOAD-05：`crates/cordis-loader/tests/include.rs` 的 `a_schema_rejection_keeps_the_previous_fiber_config_and_a_valid_edit_retries`；「未变失败 entry 报 warning」属 dsh boot 层（D14） |
| T-USERP-11 | **不适用** | 「entry 移除期间 settle 的 activation failure 上报」是 dsh boot 层的 entry 生命周期编排（D14）；可映射的那半（被取代的失败不写 error）在 `crates/cordis-core/tests/fiber_state.rs` 的 `config_access_config_failure_superseded_by_dispose_reports_no_failed` |
| T-USERP-12 | **不适用** | 「等待移除插件释放资源」需要删除插件身份的入口（hmr / 动态后端，M3）；M2 的 `Fiber::plugin_registered` 恒为 `true`：`crates/cordis-core/tests/plugin_events.rs` 的 `plugin_registered_stays_true_without_a_removal_path` |
| T-USERP-13 | 部分映射 | 「id 覆盖 + insert」= S-PATCH-01 / S-PATCH-02 与 `crates/cordis-runtime/tests/e2e.rs`（两条 patch 叠加的示例装配，见 §3.9）；「环境变量 `!!js` 插值」不适用（D9） |
| T-USERP-14 | **不适用** | 用户 patch 层属 dsh profile（D14）；空 patch 列表的零效果在 `crates/cordis-loader/tests/patch.rs` 的 `file_entries_are_deep_cloned_and_detached_even_with_no_patches` |
| T-USERP-15 | **不适用** | profile 相关（D14） |

### 3.3 `packages/boot/app-boot/tests/config-dump.spec.ts`（6 个用例）

| ID | 用例 | 目标 |
| --- | --- | --- |
| T-DUMP-01 | 按序组合 overlay 层，原样打印 `!!js`，标注来源与 patches | M2 |
| T-DUMP-02 | 相同 origin+patches 的连续行合并到同一段 | M2 |
| T-DUMP-03 | 所有层组合为单一扁平 patch 列表，与 boot() 一致 | M2 |
| T-DUMP-04 | 目标行缺失的 patch 通过 warn 报告层标签并继续组合 | M2 |
| T-DUMP-05 | 默认 warn sink 为每跳过 patch 一行 stderr | M2 |
| T-DUMP-06 | 缺失/不可解析/非数组 base config → fail loud | M2 |

**状态（2026-12-19）**：T-DUMP 组是 dsh 的 `--dump-config`（CLI，D14 不做；「不启动树输出生效配置」的库级出口在 M3）。算法那半（同一套 patch 组合）已在 M2 落地并复用，打印 / 分层那半随 CLI 一起移出。**本组没有待移植项**。

| ID | 状态 | 落点 / 不适用理由 |
| --- | --- | --- |
| T-DUMP-01 | 部分映射 | 「按序组合 + 标注来源与 patches」= API-23 的 `PatchResult` / `PatchIndex`：`crates/cordis-loader/tests/patch.rs` 的 `patches_override_in_order_and_the_later_patch_owns_the_key`、`index_owners_cover_file_patch_and_embedded_slots`；「打印」属 CLI / 库级出口（D14 / M3）；「原样打印 `!!js`」不适用（D9，`docs/parity.md` L13 已记账） |
| T-DUMP-02 | **不适用** | 行合并是 dump 打印层的分段口径，随 CLI 一起移出（D14）；库级出口在 M3 |
| T-DUMP-03 | 部分映射 | 「所有层组合为单一扁平 patch 列表」= 组合算法只有一份（D-M2-21）：`crates/cordis-loader/tests/patch.rs` 的 `apply_entry_patches_is_the_same_implementation_as_apply_patches` + `flatten_meta`；boot 与出口在 M3 |
| T-DUMP-04 | 部分映射 | 「目标行缺失的 patch 告警并继续组合」= `crates/cordis-loader/tests/patch.rs` 的 `skipped_patches_warn_structured_messages_and_leave_no_keys`；「层标签」是 dsh profile 的层概念（D14） |
| T-DUMP-05 | **不适用** | 默认 warn sink 每跳过一行打 stderr 是 CLI 形态（D14）；Rust 侧 `Warn` 的默认实现是空操作 `no_warn()`，loader 的日志走 `ctx.logger("loader")`（M1 门面） |
| T-DUMP-06 | 已映射 | 缺文件 / 不可解析 / 非数组 base config 都 fail loud 带 `stage`：`crates/cordis-loader/tests/include.rs` 的 `initial_load_reports_read_parse_and_validate_failures_with_stages_and_locations` |

**M3 落点（2026-12-21，T3 / API-27）**：**库级出口**已落地 —— `cordis_loader::compose::compose_entry(store, base, root)`（`crates/cordis-loader/tests/compose.rs` 11 条用例），「不启动树就拿到生效配置」这一半有了；**命令行与打印层仍不移植**（D14）。逐条：

| ID | M3 落点（库级） | 命令行 / 打印层 |
| --- | --- | --- |
| T-DUMP-01 | 「按序组合 + 标注来源」= `ComposedEntry.origin`（`EntryOrigin::{File, Patch{index}, Embedded{index, key}}`）与打平后的生效配置：`compose_output_shape_matches_the_model`、`l13_b2_composition_matches_the_mounted_tree`（与 `tree.create` → `tree.entries()` 按 id 建表逐项相等，AC-12）；「原样打印 `!!js`」→ D9 不适用，反证是 `l13_b3_expression_is_rejected_with_a_location`（AC-13：返回 `Err` + 文件与 1 基行列，不产出结果） | 不移植（D14） |
| T-DUMP-02 | 不适用（行合并是打印层的分段口径；库级出口给的是打平表，不分组） | 不移植（D14） |
| T-DUMP-03 | 「所有层组合为单一扁平 patch 列表，与 boot 一致」= 组合算法只有一份：`l13_b1_compose_reuses_the_single_patch_algorithm`（源码断言 + 与手工跑一遍 `apply_patches` 逐值相等） | 不移植（D14） |
| T-DUMP-04 | 「目标行缺失的 patch 告警并继续组合」= patch 未命中进 `Composition.warnings`、不是错误：`compose_output_shape_matches_the_model` | 「层标签」是 dsh profile 的层概念（D14） |
| T-DUMP-05 | 不适用（默认告警 sink 仍是 `no_warn()`；组合导出的告警在 `Composition.warnings` 里，不走 stderr） | 不移植（D14） |
| T-DUMP-06 | 已映射（M2 的 `include.rs` 用例）+ M3 侧的同一批失败路径：`compose_failure_paths_follow_the_table`（顶层不是数组 / 条目不是对象 → `loader.config_file` 带位置、选项非法 → `loader.entry_invalid` + `issues`、include 文件读不到 → `loader.config_file` 且 `issues[0]` 以 `stage=read:` 开头、没有 `location`）、一行的 id 撞上自己的祖先 group 行 → `loader.entry_invalid`（`compose_rejects_a_row_whose_id_is_its_own_ancestor`）、成环 → `loader.compose_cycle`（`compose_cycle_reports_the_additive_error_code_with_the_path_chain`） | 不移植（D14） |

> 已知边界（D-M3-13）：匿名行的 id 是**导出期分配**的（与挂载期的 `AnonymousIds` 复用表不保证相同），这类行进 `Composition.warnings`；对拍的 fixture 只用显式 id 的行。
>
> 对拍 fixture 覆盖的形状（AC-12）：patch 插入的行、include 里的行、group 子行、沿父链 disabled 的行，以及**生效 disabled 的 include 行**（挂载侧载体不被装配 → 两侧都不读它的文件、都不展开它的子表：`compose_does_not_expand_a_disabled_include_row` + `l13_b2_composition_matches_the_mounted_tree`）。


### 3.4 Include 持久化与 patch 写出

**状态（2026-12-19）**：这两条上游来源都在 dsh 的宿主插件包（`packages/host/directory-picker-auto` / `packages/boot/plugin-manager`，属 dsh 产品层 → D14）；可映射的那半在 M2 的 Include / patch 面上逐条处置如下，**没有待移植项**。

| 上游用例 | 状态 | 落点 / 不适用理由 |
| --- | --- | --- |
| `T-LOADERCOMP-06`（terminal debounced-write failure 在 teardown owner 处重新抛出） | 部分映射 | 「写失败在收尾处报出来」= `Include::flush()` / `stop()` 抛 `loader.persistence` 且保留未落盘改动：`crates/cordis-loader/tests/include_persist.rs` 的 `other_write_failures_restore_the_batch_and_throw_persistence_errors`、`unsaved_edits_survive_a_missing_or_invalid_file_and_clear_after_recovery`、`read_only_file_changes_survive_until_a_writable_retry_succeeds`（S-FS-01 / S-FS-04）；debounce 是 M3 的 hmr 面 |
| `patch.spec.ts`（保留注释 / 表达式 / 无关配置 / 最后覆盖；缺失 patch 文件创建并追加在 insert 后；name 断言覆盖；读失败不把目录覆盖成配置；最后匹配 named override 更新） | 部分映射 | 「无关配置保留 + 最后覆盖 + name 断言」= S-PATCH-01（`crates/cordis-loader/tests/patch.rs` 的 `patches_override_in_order_and_the_later_patch_owns_the_key`、`a_matching_name_still_applies_the_patch`、`patch_options_accessors_mirror_entry_options_and_keep_extra`）；「读失败不覆盖」= T-RELOAD-02（`crates/cordis-loader/tests/include.rs` 的 `an_invalid_edit_keeps_the_last_good_tree_warns_and_the_next_valid_edit_applies`）；「保留注释」**不适用**（写回是结构化 dump，`ConfigValue` 不带注释，见 `crates/cordis-loader/src/emit.rs#stringify`）；「表达式」不适用（D9）；「缺失 patch 文件创建并追加在 insert 后」与「最后匹配 named override 更新」是 dsh plugin-manager 的目录布局（D14） |

**状态（2026-12-19，Include 的 journal 数据层与写回路径）**：`scripts/cordis-include-journal.spec.ts` 的 10 条里，数据层的两条由 entry 树的实现覆盖（`crates/cordis-loader/tests/tree.rs`），其余由本次的 Include 接线覆盖（`crates/cordis-loader/tests/include_persist.rs`）；`Include` 的 journal 规则在 `crates/cordis-loader/src/include/journal.rs`（数据层，`tests/include_journal.rs`），读写循环 / 写回 / `flush` / `stop` 在 `crates/cordis-loader/src/include.rs#Include`。

| 上游用例（`scripts/cordis-include-journal.spec.ts`） | 状态 | 本仓库落点 |
| --- | --- | --- |
| `merges independent file and runtime edits with refresh-first ordering` / `… update-first ordering` | 已移植 | `tests/include_persist.rs`：`independent_file_and_runtime_edits_merge_in_either_order`（同一用例跑两种顺序：文件改 b、运行时改 a，最终文件与树都是 [a=2, b=3]） |
| `lets the file win a conflicting config edit and reports the conflict` | 已移植 | `tests/include_persist.rs`：`the_file_wins_a_conflicting_config_edit_and_reports_the_conflict`（文件值生效、冲突键从 journal 删掉、`config conflict in /proj/root.json: entry a key "config" modified both in file and at runtime; file wins` 进 loader error 日志）；数据层在 `tests/include_journal.rs` 的 `reconcile_lets_the_file_win_a_conflicting_key_and_reports_it` 等 |
| `retains unsaved edits across a missing or invalid file and clears failure after recovery` | 已移植 | `tests/include_persist.rs`：`unsaved_edits_survive_a_missing_or_invalid_file_and_clear_after_recovery`（缺文件只 warn 保留 journal、flush 报 `loader.persistence` + unsaved；非法文件 refresh 报 parse 失败且不覆盖文件；恢复后重读对账、写回 [a=2, b=1]、flush 成功） |
| `routes patch-owned fields and inserted rows into the parent file` | 已移植 | `tests/include_persist.rs`：`routes_patch_owned_fields_and_inserted_rows_into_the_parent_file`（嵌套 include：a 的 disabled 与 insert 行 b 的 config 路由回父 include 的配置文件，子文件字节不动） |
| `retains read-only file changes until a writable retry succeeds` | 已移植 | `tests/include_persist.rs`：`read_only_file_changes_survive_until_a_writable_retry_succeeds`（只读 → restore + warn、flush 报 unsaved；可写后重试成功） |
| `preserves file text on file-driven removal and drains runtime edits before shutdown` | 已移植 | `tests/include_persist.rs`：`file_driven_removal_keeps_file_text_and_stop_drains_runtime_edits`（文件驱动的移除不重写文件；`stop()` 最后 flush 写运行时改动再停子树；disposed 后 refresh 不读不写不 warn）；fiber 释放路径：`releasing_the_include_entry_drains_runtime_edits_and_disposes_the_subtree` |
| `keeps persisted runtime edits when the Include config changes` | 已移植 | `tests/include_persist.rs`：`include_config_changes_keep_persisted_runtime_edits`（已写盘的 a disabled 在 Include 配置加 enable_logs 后仍在，树与文件都保留） |
| `keeps generated ids and fibers for anonymous file and inserted rows across updates` | 已移植 | `tests/include_persist.rs`：`include_config_updates_keep_generated_ids_and_fibers`（匿名文件行与匿名 insert 行的 id / fiber 跨配置更新与 refresh 不变）；匿名 id 复用数据层在 `tests/include.rs` 的 `anonymous_entries_reuse_ids_by_shape_and_parent_and_ids_stay_out_of_the_file` / `patch_inserts_get_ids_at_construction_so_anonymous_inserted_rows_keep_their_fiber` |
| `persists a row moved into the Include from another tree as a complete creation` | 已移植 | `tests/include_persist.rs`：`a_row_moved_into_the_include_is_persisted_as_a_complete_creation`（移入的 entry identity 保住、源树移除、按完整创建写进 include 文件且组内位置保留） |
| `rejects a cross-tree move onto an id the destination already holds` | 已移植（数据层，entry 树的实现） | `tests/tree.rs`：`cross_tree_move_onto_an_occupied_id_leaves_both_trees_unchanged`（写盘部分随本次接线：被拒的移动不产生 journal / 文件写入） |
| `transfers the members of a group moved into the Include` | 已移植（数据层，entry 树的实现 + group 的实现） | `tests/tree.rs`：`moving_a_group_transfers_its_members_and_subgroup_tree`、`tests/group.rs`：`group_carrier_is_the_default_cordis_group_builtin_and_creates_children`；本次补「移入的行按完整创建写盘」见上一条 |

**S-FS 行为基线状态（设计 §10.1）**：

| 编号 | 状态 | 落点 |
| --- | --- | --- |
| S-FS-01 | 已移植（2026-12-19，本次补齐 flush 的 `loader.persistence`） | FileStore 分支在 `tests/fs.rs` / `crates/cordis-runtime/tests/file_store.rs`；flush 的三支（未落盘 → `loader.persistence` + `config file <f> has <n> unsaved change(s)`、只读 / 缺文件只 warn 保留 journal、其它写失败 restore + 上抛）在 `tests/include_persist.rs` 的 `read_only_file_changes_survive_until_a_writable_retry_succeeds` / `other_write_failures_restore_the_batch_and_throw_persistence_errors` / `unsaved_edits_survive_a_missing_or_invalid_file_and_clear_after_recovery` |
| S-FS-02 | 已移植（journal 数据层 + Include 写回接线） | 数据层：`tests/include_journal.rs`（批合并 `restore_merges_new_changes_into_the_taken_batch_without_losing_edits`、恢复、冲突文件赢、创建后即删不留痕 `merge_records_cancels_created_then_removed_and_downgrades_rebuilt_entries`、移动冲突 `reconcile_move_conflicts_clear_the_parent_and_drop_empty_records`）；接线：`tests/include_persist.rs` 的 `the_file_wins_a_conflicting_config_edit_and_reports_the_conflict` |
| S-FS-03 | 已移植（本次） | `tests/include_persist.rs`：`a_stale_write_rereads_and_merges_instead_of_overwriting`（写时 `WriteOutcome::Stale` → 退回 `dirty_read + dirty_write` 重读对账再写，外部改的 b=5 保留）；写前预读发现外部改动在 `the_file_wins_a_conflicting_config_edit_and_reports_the_conflict` / `independent_file_and_runtime_edits_merge_in_either_order` 也走到同一支 |
| S-FS-04 | 已移植（本次） | `tests/include_persist.rs`：`file_driven_removal_keeps_file_text_and_stop_drains_runtime_edits`（stop 的 flush 与子树 stop、disposed 后 refresh 是 no-op：不读不写不 warn）、`releasing_the_include_entry_drains_runtime_edits_and_disposes_the_subtree`（fiber 释放时 effect 清理调 `stop()`） |

### 3.5 解析与项目 scope（L10 静态；`scripts/cordis-loader-resolve.spec.ts` 5 条）

**状态（2026-12-18；2026-12-19 随 Include 的写回路径补 S-FS-01 的 flush 面）**：S-RES-01 / S-RES-02 已移植，落点 `crates/cordis-loader/src/resolve.rs` + `crates/cordis-loader/tests/resolve.rs`；S-FS-01 的 FileStore 分支在 `crates/cordis-loader/tests/fs.rs`（`MemoryFileStore`）+ `crates/cordis-runtime/tests/file_store.rs`（`StdFileStore`），`flush()` 的 `loader.persistence` 错误已在本实现落地（`crates/cordis-loader/tests/include_persist.rs`，见 §3.4 的 S-FS 表）。

**口径（D-M2-17）**：不复刻 Node 解析器的 `.cordis/resolve.mjs` 生成与 rename 重试；Rust 无 Node 内建模块（`node:path`）、无 `package.json` 的 `imports` / `exports` / self-reference 解析。上游 5 条逐条处置：

| 上游用例（`scripts/cordis-loader-resolve.spec.ts`） | 处置 | 原因 / Rust 落点 |
| --- | --- | --- |
| loads import-only dependencies, subpaths and package mappings from the config project | 不适用（包解析）+ 可映射部分已落 | 不读 `package.json`、不扫 `node_modules`、不生成 `.cordis/resolve.mjs`（D-M2-17）；可映射的「项目内注册名在 base 的 scope 里解析 + 缺模块报 `ModuleNotFound`」落 `registered_name_resolves_from_the_static_registry_within_the_projects_scope` / `missing_name_and_missing_relative_path_are_module_not_found_at_the_entry_name` |
| keeps project scopes independent and shares concurrent resolution within one scope | 已映射（S-RES-02） | `scope_of` 从 base 目录向上找项目标记得 `ScopeKey`；同 scope 命中缓存、不同 scope 各自缓存（`same_scope_reuses_the_cached_factory_and_skips_the_registry` / `different_scopes_keep_independent_cache_entries`）；并发不适用：解析是单线程同步的 |
| imports relative, URL and builtin specifiers without changing their identity | 已映射（S-RES-01） | 相对路径按 base 解析成绝对路径后交宿主解析器（`relative_path_is_resolved_against_the_base_and_handed_to_the_resolver_as_an_absolute_path`）；`cordis:group` / `cordis:include` 走内置名表（`builtin_names_resolve_from_the_data_contract_without_consulting_the_resolver`）；URL 与 Node 内建模块（`node:path`）不适用（无 URL / 无 Node 内建；非相对非 `cordis:` 的 name 原样交宿主解析器） |
| retains native import while helper creation is denied and retries it later | 不适用 | D-M2-17：不写 `.cordis/resolve.mjs`、不做 rename 重试；「失败之后下一轮能成功」映射到失败不缓存（`failed_resolution_is_not_cached_and_retrying_after_register_succeeds`） |
| retains native import without a file-backed package scope | 不适用 | Rust API 的 base 就是文件系统路径（没有 URL / 缺省 base 形态；base 缺省由 EntryTree 定）；可映射口径：没有项目标记时 scope 退到 base 目录自身（最保守一档，`scope_of_falls_back_to_the_base_directory_when_no_marker_exists`） |

| ID | 状态 | 落点 |
| --- | --- | --- |
| S-RES-01 | 已移植（2026-12-18） | `crates/cordis-loader/tests/resolve.rs`：内置名命中与缺失、相对路径按 base 解析成绝对路径、项目内注册名、找不到报 `ModuleNotFound` 且 `name` 是 entry 的 specifier、其它错误走 `Other` |
| S-RES-02 | 已移植（2026-12-18） | 同文件：同 scope 命中缓存（`lookups` / `cache_hits` 可观察）、不同 scope 不共享、失败不缓存且登记后重试成功、`scope_of` 向上找项目标记（无标记退 base 目录）、`Builtins` 键是完整 specifier（不是 suffix）的断言、无目录成分的相对 base 按 `.` 算（`relative_base_without_a_directory_component_resolves_against_dot`） |
| S-FS-01 | 已移植（2026-12-19，本次补齐 `flush()` 的 `loader.persistence`） | `crates/cordis-loader/tests/fs.rs`（读 / 写 / 不存在 / 只读 / Stale，`MemoryFileStore`；另有 `fail_next_read` 一次性读失败与「Stale 先于只读」优先序）与 `crates/cordis-runtime/tests/file_store.rs`（`StdFileStore` 同一套断言 + 「Stale 先于只读」）；`flush()` 的 persistence 错误与写失败三支在 `crates/cordis-loader/tests/include_persist.rs`（`unsaved_edits_survive_a_missing_or_invalid_file_and_clear_after_recovery` / `read_only_file_changes_survive_until_a_writable_retry_succeeds` / `other_write_failures_restore_the_batch_and_throw_persistence_errors`） |

### 3.6 YAML 方言与源码位置（`scripts/cordis-entry-yaml.spec.ts` 6 条 + `scripts/cordis-loader-rc9.spec.ts` 2 条）

`scripts/cordis-entry-yaml.spec.ts`（6 条，parity L8 / L9）：

| # | 上游用例（行为） | 本仓库落点 | 状态 |
| --- | --- | --- | --- |
| 1 | `reads scalars under the YAML 1.2 core schema`：`0b101` 是字符串、`0o17` = 15、`0x1F` = 31、`yes` 是字符串、日期是字符串、空文档是 undefined | `crates/cordis-loader/tests/yaml.rs`：`core_scalars_follow_yaml_1_2_core`、`yaml_1_1_booleans_and_octal_are_not_applied`、`empty_document_is_not_a_value` | 已移植（空文档 → `Ok(None)`，对应 dsh 的 undefined） |
| 2 | `rejects unknown tags`：`!!binary` / `!custom` | `unknown_tag_reports_the_first_problem_with_position` | 已移植（dsh 那边是 warning，这里按设计边界当致命错、取第一条） |
| 3 | `locates parse errors`：语法错 / 未解析 alias / alias 在锚点之前，各带行列 | `syntax_error_reports_the_first_problem_with_position`、`unresolved_alias_reports_position`、`alias_before_its_anchor_reports_its_own_message` | 已移植（1 基行 + UTF-16 列；错因文案照搬 dsh） |
| 4 | `reads and writes !!js scalars as expression nodes` | — | **不适用**（D9 不做配置表达式）：读侧 `!!js` 按 `config.expression_unsupported` 报错并给位置（`expression_tag_is_recognized_but_never_evaluated`）；写侧没有表达式节点可输出 |
| 5 | 重复引用全写（`aliasDuplicateObjects: false`，写回不出 alias） | `crates/cordis-loader/tests/emit.rs`：`stringify_entries_never_outputs_aliases`、`dump_include_keeps_shared_nodes_as_anchor_and_alias` | 已移植（两条策略各一例，见 S-YML-04） |
| 6 | 折行（`lineWidth` 默认 80、`-1` 关折叠） | `line_width_folds_long_strings_and_minus_one_disables_it` | 已移植（折完读回来仍是同一份值） |

`scripts/cordis-loader-rc9.spec.ts` 的 2 条 YAML 用例：

| 上游用例 | 本仓库落点 | 状态 |
| --- | --- | --- |
| `parses YAML 1.2 core scalars and locates syntax errors` | `syntax_error_reports_the_first_problem_with_position`（`0x10` → 16，语法错报 `{ line: 3 }`） | 已移植（列是 1 基 UTF-16，上游那条只断言行） |
| `locates an unresolved alias as a parse error` | `unresolved_alias_reports_position` 第二段（行 3 列 11，`stage = parse`） | 已移植 |

**S-YML 状态与落点**（设计 §10.1）：

| 编号 | 状态 | 落点 |
| --- | --- | --- |
| S-YML-01 | 已移植 | `crates/cordis-loader/tests/yaml.rs`：`core_scalars_follow_yaml_1_2_core`、`yaml_1_1_booleans_and_octal_are_not_applied`、`floats_and_string_styles_are_distinguished`、`scalar_positions_are_one_based_with_utf16_columns` |
| S-YML-02 | 已移植 | 同文件：`syntax_error_reports_the_first_problem_with_position`、`unknown_tag_reports_the_first_problem_with_position`、`expression_tag_is_recognized_but_never_evaluated`、`empty_document_is_not_a_value`、`tagged_keys_are_validated_like_values`（`!!js` 与未知 tag 的**键**同样报错带位置）、`core_tags_on_mismatched_collections_are_value_errors`；`crates/cordis-loader/src/yaml.rs` 内单测 `the_unknown_anchor_wording_is_pinned`（钉住 yaml-rust2 的 alias 错文案，判据收成一处常量） |
| S-YML-03 | 已移植 | 同文件：`unresolved_alias_reports_position`、`alias_before_its_anchor_reports_its_own_message`、`anchors_and_aliases_work_on_keys`（键上的锚点登记 core 解出来的值：`&a 1: v` 之后 `other: *a` 是数字 1）、`alias_key_text_follows_js_string_rules`（别名键文本按 JS `String()`）、`implicit_alias_keys_are_a_parser_limitation`（隐式 `*a: v` 被 yaml-rust2 的 scanner 拦下：`Unresolved alias: *a:` / `Syntax`） |
| S-YML-04 | 已移植 | `crates/cordis-loader/tests/emit.rs`：`stringify_entries_never_outputs_aliases`（不输出 alias）、`dump_include_keeps_shared_nodes_as_anchor_and_alias`（`&anchor` / `*alias` 且读回同一共享身份）、`both_paths_share_one_serializer_and_differ_only_in_the_alias_switch`（D-M2-19：差别只有 alias 开关） |
| S-YML-05 | 已移植（数据层） | `crates/cordis-loader/tests/locate.rs`：`file_branch_seeks_into_the_document`、`patch_override_branch_maps_to_the_parent_patches_entry`、`patch_embedded_branch_uses_the_insert_or_config_prefix`、`runtime_edits_have_no_location`（运行时改过、还没落盘的值没有位置）、`format_location_is_file_line_column`、`collection_positions_follow_the_dsh_seek_rule`（位置口径对齐 dsh 的 `seek`：被键持有的集合取持有它的键的起点）、`aliases_follow_the_dsh_seek_rules`（路径停在别名上取持有它的键、穿过别名落到锚点定义）、`aliases_in_sequence_items_point_at_the_alias`（序列项上的别名取别名自己）、`cross_line_anchors_resolve_through_the_alias`、`chained_aliases_resolve_to_the_final_definition`（链式别名）、`root_block_mapping_starts_at_its_first_key`、`alias_bombs_do_not_expand_nodes`（别名炸弹不放大 `nodes`）；**`Entry::get_location` 本体随 entry 树的实现**，这里给的是它能直接接上的数据层映射 |

### 3.7 entry 树 / group / isolate（S-LD-01–04、S-LD-07、S-LD-08、S-LD-09；上游 4 条 + 1 条间接）

**状态（2026-12-19）**：entry 树组已落齐 —— S-LD-01–04 / S-LD-07 / S-LD-08 在 `55eff74` 那一批落地，S-LD-09（isolate / intercept）在本次落地；本次另落 `cordis:group` 载体、loader 族错误码（`loader.entry_invalid` / `loader.module_not_found` 等，设计 §7.3）。同组的 S-LD-05（8 分支自 dispose）与 S-LD-06（观察面）在 loader 的实现落地（2026-12-19，见下表与 `docs/tech/m2-config-loader-design-v1.0.md` §8.9）；S-LD-10（最小重挂）仍归 L3 的实现，这里不记。

上游用例逐条处置：

| 上游用例 | 本仓库落点 | 状态 |
| --- | --- | --- |
| `scripts/cordis-loader-rc9.spec.ts`「rejects invalid options before a tree changes」 | `crates/cordis-loader/tests/entry.rs`（`validate_options_reports_every_rejected_field`、`deep_validation_walks_group_children_with_config_paths`）+ `crates/cordis-loader/tests/tree.rs`（`invalid_options_are_rejected_before_any_tree_change`）+ `crates/cordis-loader/tests/errors.rs`（`entry_validation_failures_map_to_loader_entry_invalid`） | 已移植（`disabled: 'yes'` 与 `isolate: { svc: 1 }` 两条 issue、顺序与路径逐条对齐；校验失败后 `root.data` 仍空；`group: true` 缺 `config` 报 `config is required`；对外错误码 `loader.entry_invalid` 带 issues 与路径） |
| `scripts/cordis-entry-commit.spec.ts`「reports assigned ids and applied options for create, update, move and remove」 | `crates/cordis-loader/tests/tree.rs`（`create_assigns_ids_reports_the_change_and_starts_the_fiber`、`reports_update_move_and_remove_with_applied_options_and_legacy`） | 已移植（报告形状：create 无 `legacy`、同树移动带 `from`、remove 只有 `legacy`；`options` 与 `resolve(id).options` 是同一份内容） |
| `scripts/cordis-include-journal.spec.ts`「rejects a cross-tree move onto an id the destination already holds」 | `crates/cordis-loader/tests/tree.rs`（`cross_tree_move_onto_an_occupied_id_leaves_both_trees_unchanged`） | 已移植数据层（占用直接抛错、两棵树都不变）；**文件写入部分不适用**（journal 归 Include 的实现） |
| `scripts/cordis-include-journal.spec.ts`「transfers the members of a group moved into the Include」 | `crates/cordis-loader/tests/tree.rs`（`moving_a_group_transfers_its_members_and_subgroup_tree`）+ `crates/cordis-loader/tests/group.rs`（`group_carrier_is_the_default_cordis_group_builtin_and_creates_children`） | 已移植数据层（成员的 `store` 登记 / `subgroup.tree` / `parent` 一起转移）；**文件写入部分不适用**（Include 落盘归 Include 的实现） |
| `scripts/cordis-entry-commit.spec.ts`「reports explicit Fiber saves and self-disposal but ignores child disposal」 | `crates/cordis-loader/tests/self_dispose.rs`（`upstream_reports_explicit_fiber_saves_and_self_disposal_but_ignores_child_disposal`）+ `crates/cordis-loader/tests/volatile_update.rs`（`commit_writeback_simplifies_the_runtime_config_and_reports_the_change`） | 已移植（显式 `fiber.update` 由 Loader 的 `internal/commit` 回写报一条、子插件 dispose 不报、手动 `fiber.dispose()` 报一条 `disabled = true` 且 `legacy` 里没有 disabled；回写那一面另有一份不带自 dispose 的用例） |
| `scripts/cordis-entry-commit.spec.ts`「keeps adopted entries and does not report file-driven removal or owner teardown」 | `crates/cordis-loader/tests/self_dispose.rs`（`upstream_keeps_adopted_entries_and_does_not_report_file_driven_removal_or_owner_teardown`） | 已移植（被收养的条目留组里、`root.remove` 对已不在本组的条目是空操作；文件驱动的移除走「先反注册再 dispose」不报；owner 拆除不报） |
| `packages/boot/app-boot/tests/config-reload.spec.ts`「lets a booted composition share one isolate realm across a group of rows」（L4 的间接用例） | `crates/cordis-loader/tests/isolation.rs`（`isolate_label_shares_one_realm_across_entries_and_recycles_it`） | 已映射到 entry 树数据层（同 label 的 entry 拿同一枚 `Label`、互相看得见对方的实现）；boot 全链路（Include 重读）归 Include 的实现 |

**行为断言状态与落点**（设计 §10.1）：

| 编号 | 状态 | 落点 |
| --- | --- | --- |
| S-LD-01 | 已移植（`55eff74`；错误码本次补齐） | `crates/cordis-loader/tests/entry.rs`（`validate_options_reports_every_rejected_field`、`deep_validation_walks_group_children_with_config_paths`、`format_issues_matches_the_dsh_shape_with_and_without_locate`）+ `crates/cordis-loader/tests/tree.rs`（`invalid_options_are_rejected_before_any_tree_change`）+ `crates/cordis-loader/tests/errors.rs`（`entry_validation_failures_map_to_loader_entry_invalid`、`validation_locations_reach_the_error_details`） |
| S-LD-02 | 已移植（`55eff74`） | `crates/cordis-loader/tests/entry.rs`（`anonymous_ids_are_eight_hex_unique_and_reused_by_shape_and_parent`、`anonymous_ids_respect_the_used_callback_and_group_parents`）+ `crates/cordis-loader/tests/tree.rs`（`create_assigns_ids_reports_the_change_and_starts_the_fiber`）+ `crates/cordis-loader/tests/group.rs`（`nested_groups_keep_anonymous_grandchild_ids_across_outer_reconciles`：嵌套组 + 匿名孙项的 id 在外层重排 / 停用再启用前后不变）+ `EntryTree::ensure_id` |
| S-LD-03 | 已移植（`55eff74`） | `crates/cordis-loader/tests/tree.rs`（`cross_tree_move_onto_an_occupied_id_leaves_both_trees_unchanged`、`cross_tree_move_reports_twice_and_transfers_store_and_parent`、`moving_a_group_transfers_its_members_and_subgroup_tree`）；本次补组 `data` ↔ 组 entry `options.config` 的镜像（同一行为在 dsh 里靠同一个数组对象） |
| S-LD-04 | 已移植（`55eff74`） | `crates/cordis-loader/tests/tree.rs`（`reports_update_move_and_remove_with_applied_options_and_legacy`、`cross_tree_move_reports_twice_and_transfers_store_and_parent`、`group_update_reconciles_by_id_and_logs_invalid_rows_without_reports` 的「文件驱动对账不产报告」） |
| S-LD-07 | 已移植（`55eff74` + group 载体） | `crates/cordis-loader/tests/tree.rs`（`disabled_propagates_up_the_chain_and_groups_stay_enabled`、`disabling_disposes_the_fiber_and_reenabling_starts_a_new_one`）+ `crates/cordis-loader/tests/group.rs`（`disabling_a_group_stops_its_children_and_reenabling_starts_them`、`removing_a_group_entry_stops_the_subtree`、`nested_groups_reconcile_the_whole_subtree`、`nested_groups_keep_anonymous_grandchild_ids_across_outer_reconciles`、`updating_the_group_fiber_config_reorders_children`） |
| S-LD-08 | 已移植（`55eff74`；`{ loader: { await: true } }` 的等待语义归 Loader 的实现） | `crates/cordis-loader/tests/tree.rs`（`entry_inject_is_merged_into_the_fiber_dependency_table`） |
| S-LD-05 | 已移植（2026-12-19，loader 的自 dispose 判定） | `crates/cordis-loader/tests/self_dispose.rs` 14 条：8 分支逐条（1 创建视图 `creation_view_does_not_write_disabled`、2 `a_plugin_outside_any_entry_is_ignored`、3 `child_plugin_disposal_is_not_reported_and_does_not_write`、5 `tree_teardown_does_not_write_disabled`、6 `unloading_parent_takes_the_child_without_writing_disabled`、7 `loader_removal_unregisters_before_disposing_so_nothing_is_written`、8 `loader_driven_disable_is_not_written_back` + `disabling_an_ancestor_group_does_not_write_its_children`）+ 「写」四组（`user_disposal_writes_disabled_and_reports_the_change`、`user_disposal_inside_a_group_reports_to_that_group`、`user_disposal_of_a_pending_fiber_is_still_written`、`unload_logs_sit_between_the_tree_check_and_the_loader_branches`）+ 上游两条映射。**第 4 条（插件身份已注销）在 M2 没有触发路径**（没有删除插件身份的入口，hmr / 动态后端在 M3）：判据是加性 `Fiber::plugin_registered`，由 `crates/cordis-core/tests/plugin_events.rs`（`plugin_registered_stays_true_without_a_removal_path`）钉住「恒不命中、不误写」 |
| S-LD-06 | 已移植（2026-12-19，loader 的观察面） | `crates/cordis-loader/tests/loader.rs`：`snapshot_reports_phase_error_source_and_fiber`（import 失败 `loader.module_not_found`、激活失败 `plugin.invalid`、恢复后错误清掉 / 不抹旧值、source 走 `Locate`）与 `snapshot_reports_validation_config_and_panic_failures`（options 校验失败 `loader.entry_invalid` 且树 / 快照不变、配置校验失败 `config.invalid` 带 `invalid config:` 与 `file:line:col`、激活 panic 收口成 `plugin.panicked`、恢复后 phase 回 Active） |
| S-LD-09 | 已移植（2026-12-19） | `crates/cordis-loader/tests/isolation.rs`（`isolate_true_gives_the_entry_a_private_realm`、`isolate_label_shares_one_realm_across_entries_and_recycles_it`、`changing_the_label_releases_the_old_realm`、`intercept_table_is_a_layered_config_on_the_entry_node`、`swapping_isolate_tables_is_visible_to_existing_fibers`、`rebinding_a_label_without_any_implementation_does_not_warn`、`rebinding_a_label_with_a_live_implementation_warns`、`moving_an_entry_across_trees_keeps_its_shared_realm`） |

**口径（D-M2-15 / 设计 §6.3 的 M2 等价物）**：两张表都写 entry 节点的 `ScopeCell`（换表后已存在的子上下文 / fiber 立刻看见，不重挂 fiber）；`true` 是 entry 私有 `Label`、字符串是 `(label 文本, 服务名)` 的共享 `Label`（引用归零回收、旧 `Label` 不再被解析到）；`intercept` 层的值是 `Rc<serde_json::Value>`。**差异**：core 的实现在 `provide` 时钉住标签（K2），没有换键的接缝，所以 dsh 的「搬运实现」在 M2 只落成「搬运判定 + `expected service <name> to be implemented` 的 warn」，判据按上游 `isolate.ts:110-117` 收窄成**旧覆盖标签上确有实现、且换表后标签变了**（上游是「符号在 store 里有实现但 impl 的 fiber 缺失」，Rust 没有 fiber 缺失这一态）；**没人 provide 过的服务不告警**、**首次建表不告警**、没有旧覆盖（原本落在根回落标签）不算搬运。共享 realm 登记表按树共享（子树继承父树），独立构造的两棵树之间不共享；跨树移动时归属随 entry 转到目标树的登记表（父树 ↔ 子树本就是同一张表，是空操作，用例钉住共享关系与引用回收）；group 的 `data` ↔ 组 entry `options.config` 镜像逐层向上走（嵌套组的匿名子行 id 不丢，S-LD-02 在嵌套组下同样成立）。


### 3.8 patch 组合算法与归属索引（S-PATCH-01–04；上游 2 条直接映射）

**状态（2026-12-19）**：S-PATCH-01–04 已落齐，落点 `crates/cordis-loader/src/patch.rs`（API-23）与 `crates/cordis-loader/tests/patch.rs`（24 条）。`apply_entry_patches` 是 `apply_patches` 的再导出（D-M2-21，不写第二份实现）；include 本体 / 文件持久化 / 观察面归后续实现，这里只交算法与索引。

上游 Include patch data ownership 两条（`scripts/cordis-entry-commit.spec.ts`）：

| 上游用例 | 本仓库落点 | 状态 |
| --- | --- | --- |
| `detaches file entries even with no patches` | `crates/cordis-loader/tests/patch.rs`：`file_entries_are_deep_cloned_and_detached_even_with_no_patches` | 已移植（Rust 值不可原地改，断言换成：结果与输入的 `ConfigValue` 节点身份不同、克隆内部保共享、改结果不影响输入 `data`） |
| `clones inserted groups and lets later patches address their descendants` | 同文件：`inserted_groups_are_cloned_and_later_patches_reach_their_descendants`（另配 `insert_into_an_existing_group_is_addressable_by_the_next_patch`） | 已移植（插入组子项被深克隆；后续 patch 命中被插入组的后代；`patch.insert` 原文不被改；无告警） |

**行为断言状态与落点**（设计 §10.1；账本 L7、L13、P5）：

| 编号 | 状态 | 落点 |
| --- | --- | --- |
| S-PATCH-01 | 已移植 | `crates/cordis-loader/tests/patch.rs`：`patches_override_in_order_and_the_later_patch_owns_the_key`（顺序覆盖 + owner 跟到后者）、`insert_into_an_existing_group_is_addressable_by_the_next_patch`、`inserted_groups_are_cloned_and_later_patches_reach_their_descendants`、`later_patch_reaches_a_grandchild_of_an_inserted_group`（边插入边索引，含被插入组的后代与孙项）、`skipped_patches_warn_structured_messages_and_leave_no_keys`（insert 目标不存在 / 非 group、非 insert 缺 id / 目标缺失 / name 不符 → 告警跳过且不落键；没命中的 patch 不拥有条目）、`a_matching_name_still_applies_the_patch` |
| S-PATCH-02 | 已移植 | 同文件：`replacing_group_config_unmounts_old_children_before_later_patches`（先 unmount 旧子项，后续 patch 命中不到）、`replacing_group_config_drops_the_old_childs_key_overrides`（旧子项的逐键归属随 unmount 清掉）、`patches_do_not_cross_include_boundaries`（patch 不跨 include 边界：include 不是 group，其子树里的条目不在索引里） |
| S-PATCH-03 | 已移植 | 同文件：`index_owners_cover_file_patch_and_embedded_slots`（File / Patch{index} / Embedded{index, config} / Embedded{index, insert} 各一例 + `entry` / `key` / `file_owned`）、`apply_entry_patches_is_the_same_implementation_as_apply_patches`（同一实现、结果一致）、`ensure_ids_assigns_nested_ids_and_lands_them_on_the_patch_config`、`ensure_ids_keeps_explicit_ids_and_respects_the_used_callback`、`ensure_ids_uses_a_fresh_sequence_for_each_independent_call`（种子混入调用计数 + 切片地址，独立调用不共用一串 id）、`ensure_insert_ids_gives_every_insert_entry_an_id`、`patch_options_accessors_mirror_entry_options_and_keep_extra` |
| S-PATCH-04 | 已移植 | 同文件：`route_journal_routes_file_owned_changes_to_data_and_patch_owned_keys_to_patches`（file 归属改 data、patch 归属改 patches，返回 true；改完重跑 `apply_patches` 重建索引）、`route_journal_returns_false_when_only_file_owned_keys_change`、`route_journal_mutates_embedded_entries_in_patches`、`route_journal_removes_file_owned_entries_from_data_and_embedded_entries_from_patches`、`route_journal_moves_a_file_entry_between_groups_in_data`（记录带 parent 时把条目搬到 data 里的组）、`route_journal_needs_a_fresh_apply_patches_to_rebuild_the_index`（钉住「改完的索引重算」）、`journal_keeps_one_record_per_id_and_preserves_first_position`（Journal newtype 唯一性：同 id `insert` 原位替换、保首次序、`get` / `get_mut` 就地改 / `remove` / `len`） |

**Rust 侧口径**（API-23 的落地形状，详见 `docs/embedding-contract.md`）：`PatchOptions` 与 `EntryOptions` 一样以原始对象形状承载（`id` / `name` / `config` / `group` / `disabled` / `inject` / `isolate` / `intercept` / `extra` + `insert`）；`Warn = Rc<dyn Fn(&str, &[&str])>`（结构化 message + 字段，默认空实现 `no_warn()`）；`apply_patches` 不修改输入 `data`，但 `config` 覆盖时 `ensure_ids` 生成的 id 落在 `patches` 自身（对齐上游）；`PatchIndex::file_owned(id, Option<&str>)` 的 `None` 对应上游的 `null` key（条目整体）。`Journal` 是**保序唯一表 newtype**（内部有序 Vec，`insert` 同 id 原位替换内容、保留首次插入序；`get` / `get_mut`（就地改一条记录：对账删冲突键、改 `parent` / `created` 用）/ `remove` / `iter` / `len` / `is_empty`；合并规则 `mergeRecords` 仍归 Include 的实现），`JournalRecord` / `JournalChanges` / `EntryParent` 与它一起在 `cordis_loader::patch` 里只有一份，Include 的实现接同一份（本次不写 journal 的文件读写）。上游 `flatten` 的等价物 `pub(crate) flatten_meta` / `FlatMeta`（`parent` / `options` / `path`，`path` 最后一段是所属列表里的位置）也留在 patch 模块，供 Include 的 record / merge / reconcile 复用，不另写一份。`ensure_ids` / `ensure_insert_ids` 的种子混入进程内调用计数与本切片地址（独立调用不得到同一串 id）；`next_random` 放进 crate 内部 `util` 模块，由 entry 树与 patch 共用（匿名 id 随机源只有一份）。


### 3.9 示例装配（M2 退出条件 ①）与退出条件 ② 的用例组

**状态（2026-12-19）**：M2 的**两个退出条件**（设计 §10.1 的验收判定 / roadmap §4 的退出条件）各有一条可复现的判据：

| 退出条件 | 判据 | 落点 |
| --- | --- | --- |
| ① 一份含 group / include / patch / isolate 的示例配置正确装配 | 示例 fixture + 一次性装配用例，走 §9.2 的宿主接线顺序：`Runtime::builder(RuntimeConfig).build()` → `root_context()` → 注入 `Rc<MemoryFileStore>` / `Rc<StaticResolver>` → `ctx.plugin(LoaderPlugin, {"base_url": "…"})` → 挂一条 `cordis:include` entry 走文件装配。断言三类：**树形状**（include 行 / `group: true` 子树 / 两条 patch 的 insert 行与按 id 覆盖后的选项 / disabled 行）、**fiber 状态**（普通行 `Active`、disabled 行不启动且观察态 `Disabled`、`cordis:group` 与 `cordis:include` 载体 `Active`）、**生效配置**（patch 覆盖生效、include 文件的值被读进来、`isolate` 行的共享 label 进 `Realms` 台账）；再走一次 `Include::refresh()`（只改文件里一条）断言只有那条重跑 apply、patch 被重放、共享 realm 与其它 fiber 身份不变（T-RELOAD-03 / 06 的组合场景）；**T-RELOAD-04（后一层 patch 命中前一层 `insert` 的行）在 fixture 的「一条 `insert` + 一条按 id 覆盖已有行」两 patch 形状下叠不出来**，仍由既有用例覆盖（本文件 §3.1 的 T-RELOAD-04 行；`crates/cordis-loader/tests/include.rs` 的 `a_later_patch_layer_can_configure_or_disable_a_row_an_earlier_layer_inserted`）；最后按 §9.2 第 6 步的关停顺序收掉（`Include::stop` → Loader 插件卸载 → 根 fiber 卸载 → `Runtime::shutdown`） | fixture：`crates/cordis-runtime/tests/fixtures/m2-e2e/cordis.yaml`（主文件）与 `demo-plugin.yaml`（include 行引用的文件）；用例：`crates/cordis-runtime/tests/e2e.rs`（`the_sample_configuration_assembles_with_the_expected_tree_fiber_states_and_effective_config`、`refreshing_the_included_file_remounts_only_the_edited_row_and_replays_the_patches`、`shutdown_follows_the_inline_order_from_include_stop_to_runtime_shutdown`） |
| ② volatile 与惰性解析用例通过 | 六组全绿：T-VOL-01–10（§2.1）、T-DIFF-01–11（§2.2）、T-LV 的 Rust 映射组（§2.3：14 条已移植 / 6 条不适用，逐条有落点）、两段式惰性解析 `config_access_*`（§2.5）、T-RELOAD-01–06（§3.1）、**S-SCH-01–08**（§2.4；设计 §10.1 的判定 ② 点名了「T-VOL / T-DIFF / T-LV 全绿 + S-SCH 全绿」）；判据命令 = `cargo test --workspace` 全绿（这六组所在文件都在其中） | `crates/cordis-core/tests/{volatile_config,config_diff,fiber_state,schema,derive_config}.rs`、`crates/cordis-loader/tests/{volatile_update,include,include_persist}.rs` |

**为什么示例装配落在 `cordis-runtime` 的 tests 里**：§9.2 的接缝是宿主侧的（建 `Runtime`、注入 `FileStore` / `PluginResolver`、装 `LoaderPlugin`），用例需要同时拿到 `cordis_runtime` 与 `cordis_loader`；依赖方向是 `runtime → loader → core`，`cordis-loader` 的 dev-dependency 不能反向依赖 `cordis-runtime`（会绕成环），所以 fixture 与用例落在 `crates/cordis-runtime/tests/`。fixture 用 `include_str!` 读进内存 `MemoryFileStore`（测试不碰 `std::fs`，不变式 6 不开口子）；`isolate` 行用共享 label 形态（`{"demo.svc": "demo-shared"}`）而不是 `true`：验收要求断言的是 **`Realms` 台账**，`Realms::{shared_label, shared_count}` 是台账读面，而**只有共享 label 进这张表** —— entry 私有的 `Local` realm 照样可从 `Context::scope_label` 读出来（`crates/cordis-runtime/tests/e2e.rs` 就是用它对比 isolate 行与根作用域），只是不登记在 `Realms` 里。

## 4. HMR 与配置监听（M3）

### 4.1 `packages/boot/hmr/tests/modules.spec.ts`（16 个用例）

| ID | 行为 | 目标 |
| --- | --- | --- |
| T-HMR-MOD-01 | in-place 配置更新后 code HMR 替换 volatile 引用 | M3（配置/动态产物等价） |
| T-HMR-MOD-02 | provider 与 consumer 配置同时变更后重新激活 consumer | M3 |
| T-HMR-MOD-03 | 替换 import 失败时恢复缓存模块并保留旧插件 | M3 |
| T-HMR-MOD-04 | 依赖未变的插件不替换 | M3 |
| T-HMR-MOD-05 | 链接依赖变更替换插件（排除框架模块） | M3 |
| T-HMR-MOD-06 | 依赖环分类；排除 builtins 与未变叶子模块 | M3 |
| T-HMR-MOD-07 | 替换激活失败 → 回滚先前插件 | M3 |
| T-HMR-MOD-08 | 已 dispose 子实例交给替换父处理 | M3 |
| T-HMR-MOD-09 | disabled 模块失效但不激活 | M3 |
| T-HMR-MOD-10 | 早先替换失败不扰动未变 runtime | M3 |
| T-HMR-MOD-11 | replacement 不导出插件 → 恢复旧插件 | M3 |
| T-HMR-MOD-12 | 缺 entry base URL 报错但不变更运行模块 | M3 |
| T-HMR-MOD-13 | 忽略框架 entry 并报告未解析 entry 模块 | M3 |
| T-HMR-MOD-14 | ESM 替换 import 失败时恢复 CJS 缓存 | **不适用**（无 Node 模块缓存；Rust 用动态后端产物替换） |
| T-HMR-MOD-15 | 可替换早先激活失败的插件 | M3 |
| T-HMR-MOD-16 | 原替换失败且恢复也失败时报告原错误 | M3 |

### 4.2 `packages/boot/hmr/tests/watch-config.spec.ts`（10 个用例）

| ID | 行为 | 目标 |
| --- | --- | --- |
| T-HMR-WATCH-01 | 注册精确监听前折叠文件系统别名 | M3 |
| T-HMR-WATCH-02 | 观察 module roots 外 add/change/unlink | M3 |
| T-HMR-WATCH-03 | 配置父目录注册时不存在也能观察到创建 | M3 |
| T-HMR-WATCH-04 | 处理事务期间注册 watcher 的原生事件 | M3 |
| T-HMR-WATCH-05 | 串行化 refresh，dispose 时等待 | M3 |
| T-HMR-WATCH-06 | 观察上一次配置应用后的连续写入 | M3 |
| T-HMR-WATCH-07 | patch 路径父级是普通文件时拒绝 | M3 |
| T-HMR-WATCH-08 | 文件系统根不可读时停止搜索 | M3（可适配权限错误） |
| T-HMR-WATCH-09 | ready watcher 在 context 已 dispose 时关闭 | M3 |
| T-HMR-WATCH-10 | 报告不可访问配置路径与缺失根 | M3 |

### 4.3 `packages/boot/hmr/tests/coordination.spec.ts`（12 个用例）

- 串行化变更、禁止嵌套、失败后队列可用（T-HMR-COORD-01）
- 配置处理器排在配置变更之后（02）
- 无关 lockfile 通知不触发 reload（03）
- HMR 可在自己的事务中 dispose 而不等自己（04）
- 通过队列刷新 Include 且跳过已注册精确路径（05）
- 缓存模块替换排在配置变更之后、失败恢复（06）
- 框架文件请求 host full-reload hook（07）
- 精确 watcher 可在运行事务中关闭（08）
- 无 Node internals 时启动前拒绝（**不适用**，Rust 无 Node internals；改为 resolver 就绪检查）
- watcher 启动失败拒绝并记录后续错误（10）
- 无 process entry module 时仍可启动（11）
- 重载内 provider 被重配置时重新绑定配置处理器（12）

### 4.4 `packages/boot/hmr/tests/profile.spec.ts`（9 个用例）

覆盖应用 readiness、profile/home/manifest 变更、package writer lock、依赖变更忽略、bundle 列表变更重载、启动中断取消队列、不可读输入恢复、未变 inactive entry 日志、boot 解析后 watcher 注册前编辑 patch。归入 M6（profile 层）与 M3（watcher 层）的交叉验收。

### 4.5 K13 / O1 的 Rust 落点（M3 行为项，编号用例）

这两组没有可直接移植的 dsh spec（parity §7 的缺口），按 U1 口径在 Rust 侧写具名用例（方案 §10.1）；行为项表在 `docs/parity.md` §9。

| 行为项 | 用例名 | 落点 |
| --- | --- | --- |
| K13-B1 | `k13_b1_logger_auto_uses_fiber_name` | `crates/cordis-core/tests/logger_exporter.rs` |
| K13-B2 | `k13_b2_message_carries_fiber_uid` | 同上 |
| K13-B3 | `k13_b3_named_level_beats_exporter_default` | 同上 |
| K13-B4 | `k13_b4_content_is_truncated_per_line`、`k13_b4_error_body_carries_causes` | 同上 |
| K13-B5 | `k13_b5_exporter_registration_is_an_effect`、`exporter_registration_is_rejected_after_dispose`（AC-05 的同一判定 + 卸载期注册被拒） | 同上 |
| K13-B6 | `k13_b6_history_keeps_the_last_1000_messages` | 同上 |
| K13-B7 | `k13_b7_error_body_follows_the_source_chain` | 同上 |
| O1-B1 | `o1_b1_console_exporter_registers_itself` | `crates/cordis-plugin-logger-console/tests/console.rs` |
| O1-B2 | `o1_b2_render_pivots_prefix_time_and_label`、`o1_b2_continuation_lines_are_indented` | 同上 |
| O1-B3 | `o1_b3_show_diff_renders_the_gap` | 同上 |
| O1-B4 | `o1_b4_config_switches_each_asserted`（并入 O1-B2 / B3 的三条用例） | 同上 |
| O1-B5 / O1-B6 | —（不适用，原因见 parity §9 的 O1 表） | — |

- 契约 API-25 / 方案 §6.2「`RuntimeConfig.log_level` 落到全局阈值门」（runtime 侧回归用例，D-2 补）：`runtime_config_log_level_reaches_the_exporter_and_history`（debug / error 两档断言 exporter 与历史环各自收到什么，`crates/cordis-runtime/tests/log_level_exporter.rs`）与 `install_log_sink_does_not_reset_a_host_level_override`（装 sink 不重置宿主调过的 `set_level`）；
- AC-05：`k13_b5_exporter_registration_is_an_effect`（计数减一 + 卸载后收不到）；失败路径（方案 §8.2）：`exporter_registration_is_rejected_after_dispose`（已 dispose 的 fiber 上注册 → `lifecycle.inactive_effect`，`exporters_count` 不变）；
- AC-06：`ac_06_debug_is_dropped_by_the_global_level_for_every_exporter`（`crates/cordis-core/tests/logger_exporter.rs`）；
- AC-07：`ac_07_console_render_has_prefix_time_label_and_aligned_continuation`（`crates/cordis-plugin-logger-console/tests/console.rs`）；
- panic 兜底：`exporter_panic_is_contained_and_other_exporters_still_receive`（core）、`writer_panic_is_contained_and_other_exporters_still_receive`（logger-console）。

### 4.6 T1 / T2（timer）的 Rust 落点（M3 行为项，编号用例）

timer 组有上游的直接用例（`scripts/cordis-timer.spec.ts` 的 4 条），但按 U1 口径仍拆成行为项、每条一个编号用例（方案 §10.1）；行为项表在 `docs/parity.md` §9，实现在 `crates/cordis-plugin-timer`。

| 行为项 | 用例名 | 落点 |
| --- | --- | --- |
| T1-B1 | `t1_b1_service_surface_and_no_deprecated_aliases`（方法面 + 别名不移植，D-M3-11） | `crates/cordis-plugin-timer/tests/timer.rs` |
| T1-B2 | `t1_b2_timeout_once_rejects_on_owner_disposal`、`t1_b2_timeout_handle_cancels` | 同上 |
| T1-B3 | `t1_b3_interval_callback_stops_after_dispose` | 同上 |
| T1-B4 | `t1_b4_interval_completes_one_read_per_tick`（**AC-03**） | 同上 |
| T1-B5 | `t1_b5_close_settles_pending_reads`、`owner_release_settles_interval_reads_with_timer_disposed` | 同上 |
| T2-B1 | `t2_b1_disposal_flag_is_set_before_cancel`（顺序：先置 disposed 再取消） | 同上 |
| T2-B2 | `t2_b2_wrappers_are_inert_after_owner_disposal`（**AC-04**） | 同上 |
| T2-B3 | `t2_b3_throttle_drops_the_trailing_call_when_asked` | 同上 |
| T2-B4 | `t2_b4_debounce_restarts_the_window` | 同上 |
| T2-B5 | `t2_b5_scheduled_does_not_forward_callback_outputs` | 同上 |
| 真时钟等价面 | `realtime_driver_fires_timeout_and_interval_without_a_manual_clock`（只判结果不判时刻；测试内自建一个 std 时钟驱动，只用 std） | `crates/cordis-plugin-timer/tests/realtime.rs` |
| 真时钟等价面（真驱动，T7 / API-32） | `t1_b2_tokio_driver_fires_timeouts_and_honours_cancellation`（**T1-B2 的真时钟面**：注入 `TokioTimerDriver` 走真路径；timeout_once 到点 `Ok`、timeout 回调一次、dispose 后不再触发、interval 至少一次 tick） | `crates/cordis-runtime/tests/timer_driver.rs`（见 §4.9） |

- AC-02：`t1_b2_timeout_once_rejects_on_owner_disposal` + `owner_release_settles_interval_reads_with_timer_disposed`（挂着的 timeout_once / `interval.next()` 读以 `timer.disposed` 完成、message 含 `context has been disposed`、账本 pending 归零、未到期的驱动调度被取消）；
- AC-03：`t1_b4_interval_completes_one_read_per_tick`（两个并发读 + 三个 tick：两个读各完成一次，第三个 tick 不补发）；
- AC-04：`t2_b2_wrappers_are_inert_after_owner_disposal`（释放后 debounce / throttle 的包装再调用：回调 0 次、无错误、不查驱动）；
- §8.1 的失败路径（逐行有具名用例）：`schedule_failure_is_returned_as_is_without_a_table_entry`、`callbacks_for_unknown_or_cancelled_ids_are_dropped_silently`、`a_panicking_callback_is_contained_and_the_interval_keeps_ticking`、`registration_after_unload_raises_inactive_effect`、`a_passed_deadline_fires_once_without_catch_up`；另有 `a_callback_can_dispose_its_own_handle_without_double_firing`（先摘表再执行）与 `unloading_the_timer_plugin_settles_everything_and_closes_the_service`（插件卸载的清理）。
- 时间全部用手控时钟（`ManualClock`），不靠真实 sleep；正常依赖树里没有 tokio 与异步运行时（`scripts/check-deps.sh` 有 `cordis-plugin-timer` 的正向 tree 断言）。
- 结构评审（第 3 轮）补的回归用例（不改上面十条编号用例的判定）：`a_driver_that_reenters_the_service_during_cancel_and_schedule_does_not_panic`（驱动在 cancel / schedule 里同步回调进服务的重入：不撞借用、不提前触发）、`a_dispose_with_a_reentrant_driver_cancel_does_not_panic`、`a_fired_one_shot_releases_its_effect`（到点摘 effect 节点）、`a_dropped_read_is_skipped_by_the_next_tick`（丢弃的读不占 tick）、`huge_delays_saturate_instead_of_overflowing`（饱和算术）；第 4 轮复审再补 `a_driver_that_fires_before_schedule_returns_loses_that_tick_without_leaving_an_orphan`（违约驱动在 `schedule` 返回前同步 fire：那 tick 丢、arming 被拒、不留孤儿）、`disposed_reads_counts_only_reads_that_were_still_awaited`（`disposed_reads` 只计还活着的读）、`a_throttle_callback_that_retriggers_itself_does_not_count_a_fired_that_was_not_called`（重入那次不记 fired）。


### 4.7 API-26 重载入口的 Rust 落点（M3 行为项，编号用例）

重载单元与旧工厂读法是 HMR 回滚的机制面（方案 §7.1 的 API-26 / §7.4 的 D-M3-07 与 D-M3-17 / §8.4 的路径 A 与 B；parity §9 的 H1 / H2 / H3 行由各自的卡片记账，本节只登记 loader 侧的落点）。实现在 `crates/cordis-loader`：`tree.rs` 的 `EntryTree::reload_entry` / `EntryTree::reload_entry_with` / `ReloadOutcome`，`entry.rs` 的 `Entry::current_factory` / `Entry::reload`（`pub(crate)`，转发既有 `Entry::update` 的 `force = true` 路径）；用例全在 `crates/cordis-loader/tests/reload.rs`（用例名不占用 `h2_b2_*` 编号名，那属于 H2 的账本行）。

| 判据（方案 §7.1 / §8.4） | 用例名 | 落点 |
| --- | --- | --- |
| 重载单元 = entry、只动这一条（装载次数 +1，另两条不变；不发 `EntryChange`） | `reload_entry_remounts_only_the_named_entry` | `crates/cordis-loader/tests/reload.rs` |
| 选项没变也重装一次（绕过「没变就返回」；既有更新路径语义不改） | `reload_entry_remounts_even_when_the_options_did_not_change` | 同上 |
| 按 `name` 重新解析 + `current_factory()` 互相印证 | `reload_entry_resolves_the_name_again_and_reads_the_factory_back` | 同上 |
| 显式指定工厂重装（不查解析器） | `reload_entry_with_installs_the_given_factory_and_current_factory_reads_it_back` | 同上 |
| 回滚装回旧工厂（§8.4 路径 B 的机制面：失败后 `to = Failed`、树不留半卸载、`reload_entry_with` 装回） | `reload_entry_with_restores_the_factory_read_before_a_failed_reload` | 同上 |
| 取产物失败不碰旧 fiber（§8.4 路径 A：旧实例仍 `Active`、不记错、不换工厂） | `reload_entry_keeps_the_old_instance_when_the_artifact_cannot_be_resolved` | 同上 |
| entry 不存在 → `TreeError::NotFound`、不 panic、树不动 | `reload_entry_reports_a_missing_entry_as_a_tree_error` | 同上 |
| 停用的行 → `ReloadOutcome.to = Disabled`（不是错误；自身停用与父链停用各一条） | `reload_entry_skips_a_disabled_entry`、`reload_entry_skips_an_entry_disabled_along_the_parent_chain` | 同上 |
| `spawn` 失败 → `current` 带错误、entry 仍有 fiber 句柄（不留半卸载） | `reload_entry_records_a_spawn_failure_without_leaving_the_tree_half_unloaded` | 同上 |
| 子树（include）里的行：带前缀的完整 id 记账 | `reload_entry_reports_the_full_id_of_a_subtree_entry` | 同上 |
| 重装的可观察面：`loader/partial-dispose`（`active = true`、`legacy` = 当前选项）与 `loader/patch-context` 各一次、顺序「先部分释放再上下文补丁」 | `reload_entry_emits_partial_dispose_and_patch_context` | 同上 |
| 没卸旧实例就什么事件都不发（停用的行 / 取产物失败 / 重装前就没有存活 fiber 的行——三条路，`partial-dispose` 的 `active = true` 与 `Entry::update` 第 6 步同条件） | `reload_entry_emits_nothing_when_it_does_not_unload` | 同上 |
| group 载体行重装 = 重跑载体、子项重建（子项 `loader/partial-dispose(active = false)` + 再发 `loader/entry-init` + 句柄换新 + 各 +1） | `reload_entry_remounts_a_group_carrier_and_rebuilds_its_children` | 同上 |

- 三条「没变就返回 / 既有语义不变」的判据在 `reload_entry_remounts_even_when_the_options_did_not_change` 里就地断言（`force = false` 的 entry 更新与 `force = true` 的树更新都不重挂 fiber）；M2 的既有用例（`tests/volatile_update.rs` 的判定顺序组、`tests/tree.rs`、`tests/self_dispose.rs`）一个字未改，全绿。
- 观察面判据照 API-16：失败态与「entry 有 fiber」用 `EntrySnapshot::phase()` 与 `entry.fiber().is_some()` 确认（`crates/cordis-loader/src/observer.rs`）；`ReloadOutcome.previous` 与 `EntrySnapshot::error` 同口径。
- 重装的 `loader/*` 事件网（评审 M1 的回归保护）：`reload_entry_emits_partial_dispose_and_patch_context` 钉住 `loader/partial-dispose(active = true)` → `loader/patch-context` 的顺序与载荷，`reload_entry_emits_nothing_when_it_does_not_unload` 钉住「没卸就不发」（三条路：停用、取产物失败、重装前无存活 fiber；最后一条顺带钉住「原本没 fiber 的行重装后被装起来」），`reload_entry_remounts_a_group_carrier_and_rebuilds_its_children` 钉住 group 载体行重装的子项 observable（`partial-dispose(active = false)` + 再发 `loader/entry-init`）。**已知偏差**：重装不落 `unload` 日志（摘句柄后 `self_dispose` 第 3 条提前返回），契约 §2.7 已明写；`Unload` 日志相关的 M2 用例（`tests/self_dispose.rs` 的 `unload_logs_sit_between_the_tree_check_and_the_loader_branches`）断言一个字未改。

### 4.8 H1 / H2 / H3（hmr）的 Rust 落点（M3 行为项，编号用例）

hmr 组的上游用例在 `packages/boot/hmr/tests/modules.spec.ts`（16 条），按 U1 口径拆成行为项（方案 §10.1 的 H1–H3 表）；行为项表在 `docs/parity.md` §9，实现在 `crates/cordis-plugin-hmr`（API-29）。用例全部走手控驱动（`ManualWatchDriver` + `ManualClock`），不靠真实 sleep / 真实文件系统；装配的执行器是测试侧的最小单线程驱动（`tests/support/mod.rs`，实现 `LocalSpawner`）。

| 行为项 | 用例名 | 落点 |
| --- | --- | --- |
| H1-B1 | `h1_b1_hmr_stays_pending_without_loader`（缺 loader / 缺 timer 各判一次，补上后自动激活） | `crates/cordis-plugin-hmr/tests/h1.rs` |
| H1-B2 | `h1_b2_events_are_debounced_through_the_timer`（`WatchRequest` 三字段 + 窗口内三次事件只处理一次） | 同上 |
| H1-B3 | `h1_b3_errors_before_ready_fail_and_after_warn`（就绪前 `hmr.watch` 上抛；就绪后只 warn） | 同上 |
| H1-B4 | `h1_b4_failed_reload_keeps_the_last_artifact`（失败的替换不更新上一次成功的产物身份） | 同上 |
| H1-B5 | `h1_b5_release_closes_the_watcher_first`、`h1_b5_default_config_matches` | 同上 |
| AC-11 | `ac11_initial_files_are_not_treated_as_changes`（`ignore_initial = true`：启动期 0 次重载；驱动在 `false` 时补投 Added 作对照） | 同上 |
| H2-B1 | `h2_b1_artifacts_map_a_path_to_affected_names`（**AC-08**：三行只有一行重载；启动 0 次重载） | `crates/cordis-plugin-hmr/tests/h2.rs` |
| H2-B2 | `h2_b2_reload_unit_is_the_entry`（一条 name 命中两条 entry，逐条重载） | 同上 |
| H2-B3 | `h2_b3_externals_ask_the_host_to_restart`（`replaceable = false` 只 warn 提示宿主重启、不重载、不产生记录） | 同上 |
| H2-B4 | `h2_b4_batch_emits_one_reload_event`（一批只发一次 `hmr/reload`；`hmr/change` 先于它） | 同上 |
| H2-B5 | `h2_b5_unmanaged_and_non_replaceable_changes_only_warn`（未归属 / 不可替换 / entry 已停用：各一条 warn、重载 0 次） | 同上 |
| 配置通道（D-M3-10） | `config_changes_refresh_the_include_and_produce_no_reload_record`（走 `Include::refresh()`，不产生 `ReloadRecord`） | 同上 |
| H3-B1 | `h3_b1_artifact_failure_leaves_the_old_instance_alone`（**AC-09** 的一半：旧实例从未被卸载） | `crates/cordis-plugin-hmr/tests/h3.rs` |
| H3-B2 | `h3_b2_missing_artifact_reports_and_keeps_old`（`hmr.artifact` + `Failed`，旧实例不动、身份保持旧值） | 同上 |
| H3-B3 | `h3_b3_activation_failure_restores_the_prior_plugin`（**AC-09** 的另一半：装回后同名同配置的实例 `Active`）、`h3_b3_restore_failure_reports_the_original_error`（**AC-10**：报第一次的、第二次只 warn、entry 停在 `Failed`） | 同上 |
| H3-B4 | `h3_b4_location_is_reported_without_a_code_frame`（有源位置写进 `details` 的 `location=file:line:col`，没有就只 warn） | 同上 |
| 路径 A/B（M1） | `h3_artifact_failure_on_a_failed_entry_reports_hmr_artifact`（重装前已 `Failed` 的行取不到产物仍走 `hmr.artifact`） | 同上 |
| 批次 worker（m1 / m2） | `a_panicking_batch_is_contained_and_the_next_window_still_reloads`（panic 只丢一批、节点数不涨、下一窗口照常重载） | `crates/cordis-plugin-hmr/tests/h2.rs` |

- 用例计数：`tests/h1.rs` 7 条、`tests/h2.rs` 7 条、`tests/h3.rs` 7 条，共 **21 条**（14 个行为项编号里的 16 条编号用例 + AC-11 判定 1 条 + 配置通道 1 条 + 批次 worker 回归 1 条 + 路径 A 的 Failed 前置回归 1 条 + 子树产物探测（N1）回归 1 条）；`crates/cordis-plugin-hmr/src/watch.rs` 另有 **2 条单测**（忽略规则匹配语义 + 病态通配不回溯）；`crates/cordis-core/src/error.rs` 另加 1 条单测（`hmr_error_codes_use_the_design_strings`，三个加性码的 `as_str` / `Display`）。
- 结构评审第 2 轮补的回归用例（不改上面十六条编号用例的判定）：

| 场景 | 期望 | 用例 |
| --- | --- | --- |
| 重装前该 entry 已是 `Failed`（首装就失败的行 / `RestoreFailed` 之后）时取不到产物 | 仍走路径 A：`Failed` + `hmr.artifact`、不试装回、不多一条 `restore failed` 告警（M1） | `h3_artifact_failure_on_a_failed_entry_reports_hmr_artifact`（`tests/h3.rs`） |
| 批次里 panic（归属表 `owners` 抛 panic） | 只丢那一批并记一条 `hmr` error；worker 继续消费下一窗口；批次数不增加 effect 节点（`hmr` 的 effect 列表恒为 `timer.debounce` / `hmr.batch` / `hmr.watch`）（m1 / m2） | `a_panicking_batch_is_contained_and_the_next_window_still_reloads`（`tests/h2.rs`） |
| 忽略规则匹配（`**` 跨段 / `*` 段内 / `?` 单字符 / 目录前缀）与病态通配 | 语义正确；回溯式会指数爆炸的模式在 DP 下立刻返回（m5） | `watch.rs` 的 `ignore_rules_match_nested_directories_and_wildcards`、`pathological_wildcards_do_not_backtrack_exponentially` |
| include 子树里用相对 name 的行（N1） | 产物探测用 `entry.tree()`（同一入口 + 同一棵树），只登记子树 base 解析出的绝对名时仍照常 `Applied`、无假 `hmr.artifact` | `include_subtree_entry_resolves_its_artifact_against_its_own_tree`（`tests/h3.rs`） |

- AC-08 = `h2_b1_artifacts_map_a_path_to_affected_names`；AC-09 = `h3_b1_artifact_failure_leaves_the_old_instance_alone` + `h3_b3_activation_failure_restores_the_prior_plugin`；AC-10 = `h3_b3_restore_failure_reports_the_original_error`；AC-11 = `ac11_initial_files_are_not_treated_as_changes`。
- 时间 / 监听全部走手控驱动（`ManualClock` / `ManualWatchDriver`），同 A-3 的口径；真实监听驱动（`StdWatchDriver`）由 T7 落地，真驱动面的用例见 §4.9（其中 `h1_b2_std_watch_driver_honours_roots_ignored_and_ignore_initial` 是 H1-B2 的真驱动面）。
- 依赖边界：`scripts/check-deps.sh` 有 `cordis-plugin-hmr` 的正向 tree 断言 + 直接依赖只到 `cordis-core` / `cordis-loader` / `cordis-plugin-timer` / `serde_json` 的范围断言，且 `std::fs` / `std::process` / `std::net` 不命中 hmr。

### 4.9 API-32 两个默认驱动的真驱动用例（M3 / T7）

两个宿主能力的默认实现（`TokioTimerDriver` / `StdWatchDriver`，API-32）都在 `crates/cordis-runtime`，用例也落在那里：走「宿主注入驱动 → 插件 → 服务」这条真路径，**真时钟 / 真文件系统**，只判结果不判时刻（A-3 的缓解口径）。手控驱动的确定性判定仍是 §4.6 / §4.8 那批。

| 面 | 用例名 | 落点 |
| --- | --- | --- |
| 真时钟（**T1-B2 的真时钟面**） | `t1_b2_tokio_driver_fires_timeouts_and_honours_cancellation`（`timeout_once` 到点 `Ok`、`timeout` 回调用一次、`dispose` 之后不再触发、`interval` 至少一次 tick） | `crates/cordis-runtime/tests/timer_driver.rs` |
| 真时钟（驱动的拒绝面） | `a_driver_without_a_kernel_executor_reports_an_error_instead_of_panicking`（没有内核执行器时 `schedule` 回 `internal` 不 panic；`cancel` 幂等）、`now_advances_on_the_real_clock`（单调毫秒） | 同上 |
| 真监听（基本链路） | `a_change_is_delivered_on_the_kernel_thread_and_close_stops_further_events`（改文件收到 `Changed` 且 **sink 在内核线程上被调用**、新建文件收到 `Added`、`close` 后 `closed()` 为真且不再回调） | `crates/cordis-runtime/tests/watch_driver.rs` |
| 真监听（`ignore_initial`） | `pre_existing_files_are_ignored_only_when_ignore_initial_is_set`（true：既有文件不投且监听确实起着；false 对照组：既有文件补投一次 `Added`） | 同上 |
| 真监听（**H1-B2 的真驱动面**） | `h1_b2_std_watch_driver_honours_roots_ignored_and_ignore_initial`（`roots` 之外的改动不投、`ignored` 命中的不投、根下没被忽略的照常投、既有文件不投） | 同上 |
| 真时钟（内部回归，结构评审第 2 轮 M1 / m1） | `dropping_the_runtime_releases_the_executor_with_pending_sleeps`（驱动的执行器是 `Weak<LocalSet>`：有没跑完的 sleep 任务时 Drop 掉 Runtime，执行器仍被释放，升级失败走「没有执行器」）、`cancelling_aborts_the_sleeping_task_so_it_stops_holding_the_driver`（`cancel` 是真取消：abort 那条到点任务，它不再占到原到期时刻、也不再持着 `Rc<Inner>`） | `crates/cordis-runtime/src/timer_driver.rs` 的 `#[cfg(test)] mod tests`（2 条单测） |

- 用例计数：`tests/timer_driver.rs` 3 条 + `src/timer_driver.rs` 的 2 条单测（引用不成环、cancel 会 abort）、`tests/watch_driver.rs` 3 条（后者整份按 feature `std-watch` 门起来：关掉后 `cargo test -p cordis-runtime --no-default-features` 跑 0 条并通过）；临时目录由用例自己建、自己删（`$TMPDIR/cordis-watch-*`，带 `Drop` 清理），不依赖仓库里的 fixture。
- 命令：`cargo test -p cordis-runtime`（默认 feature）/ `cargo test -p cordis-runtime --no-default-features`（关掉 `std-fs` 与 `std-watch`：真监听与 `StdFileStore` 两面的用例文件不编，其余照跑）；依赖边界门 `bash scripts/check-deps.sh` 有 `notify` 的反向断言（只允许 `cordis-runtime` 依赖它，且连开发依赖一起看：`-e normal,dev`）。
- 这两条编号用例的真驱动面不改手控用例的判定：T1-B2 的确定性判定仍在 `t1_b2_timeout_once_rejects_on_owner_disposal` / `t1_b2_timeout_handle_cancels`（§4.6），H1-B2 的收敛判定仍在 `h1_b2_events_are_debounced_through_the_timer`（§4.8）；这里补的是「真实现上也成立」。
### 4.10 行为项总表（42 条编号 → 用例名）与库内 smoke

parity §9 的 42 条行为项（M3 的 40 条：K13 7 + O1 6 + T1 5 + T2 5 + H1 5 + H2 5 + H3 4 + L13 3；另加 M5 的 2 条：K2-B1 / L4-B1，见 §4.22）逐条对到具名用例；缺项判定由 `scripts/check-parity-items.sh` 做（已接进 CI 的 `lint` job）：

- **编号 → 用例名的映射**：组小写 + `_b<n>_` 前缀（K13-B4 → `k13_b4_`）；一个编号下可以有两条用例（**表内登记**按实测补齐，见 §4.5–4.8 的分组表）。**门禁只判「前缀命中 ≥1 条」** —— 一个编号的第二条用例改名 / 删除不会让门禁变红（K13-B3 / H1-B5 / H3-B3 都是这种），第二条靠表与评审守，不靠脚本。同编号多行（T1-B1 与「T1-B1（子项）」）按一个编号算。
- **豁免规则（按行内容判，不按编号硬编码）**：parity §9 里处置列写「不适用」**且**用例列是「—」的行没有用例，不算缺项 —— 当前就是 O1-B5 / O1-B6 两行（原因写在 parity 的行里）。这条规则同时写在 `scripts/check-parity-items.sh` 的头部注释与本节。
- **跑起来**：`bash scripts/check-parity-items.sh` → 42 条编号 / 40 条有具名用例 / 2 条不适用豁免 / 缺项 0，exit 0；差集非空即红（exit 1）。
- **已核**：脚本的「差集非空会红」有一条可复核的对照（临时副本里把 T2-B4 的编号用例改名 → `MISS T2-B4` / 缺项 1 / exit 1；未改的同一副本 exit 0）。

| 行为项 | 用例名 | 落点 |
| --- | --- | --- |
| K13-B1 | `k13_b1_logger_auto_uses_fiber_name` | `crates/cordis-core/tests/logger_exporter.rs` |
| K13-B2 | `k13_b2_message_carries_fiber_uid` | 同上 |
| K13-B3 | `k13_b3_named_level_beats_exporter_default`、`runtime_config_log_level_reaches_the_exporter_and_history` | 前者同上；后者 `crates/cordis-runtime/tests/log_level_exporter.rs` |
| K13-B4 | `k13_b4_content_is_truncated_per_line`、`k13_b4_error_body_carries_causes` | `crates/cordis-core/tests/logger_exporter.rs` |
| K13-B5 | `k13_b5_exporter_registration_is_an_effect`、`exporter_registration_is_rejected_after_dispose` | 同上 |
| K13-B6 | `k13_b6_history_keeps_the_last_1000_messages` | 同上 |
| K13-B7 | `k13_b7_error_body_follows_the_source_chain` | 同上 |
| O1-B1 | `o1_b1_console_exporter_registers_itself` | `crates/cordis-plugin-logger-console/tests/console.rs` |
| O1-B2 | `o1_b2_render_pivots_prefix_time_and_label`、`o1_b2_continuation_lines_are_indented` | 同上 |
| O1-B3 | `o1_b3_show_diff_renders_the_gap` | 同上 |
| O1-B4 | `o1_b4_config_switches_each_asserted`（并入 O1-B2 / B3 的三条用例） | 同上 |
| O1-B5 | —（不适用，原因见 parity §9 的 O1 表；豁免） | — |
| O1-B6 | —（不适用，原因见 parity §9 的 O1 表；豁免） | — |
| T1-B1 | `t1_b1_service_surface_and_no_deprecated_aliases` | `crates/cordis-plugin-timer/tests/timer.rs` |
| T1-B2 | `t1_b2_timeout_once_rejects_on_owner_disposal`、`t1_b2_timeout_handle_cancels` | 同上 |
| T1-B3 | `t1_b3_interval_callback_stops_after_dispose` | 同上 |
| T1-B4 | `t1_b4_interval_completes_one_read_per_tick`（**AC-03**） | 同上 |
| T1-B5 | `t1_b5_close_settles_pending_reads`、`owner_release_settles_interval_reads_with_timer_disposed` | 同上 |
| T2-B1 | `t2_b1_disposal_flag_is_set_before_cancel` | 同上 |
| T2-B2 | `t2_b2_wrappers_are_inert_after_owner_disposal`（**AC-04**） | 同上 |
| T2-B3 | `t2_b3_throttle_drops_the_trailing_call_when_asked` | 同上 |
| T2-B4 | `t2_b4_debounce_restarts_the_window` | 同上 |
| T2-B5 | `t2_b5_scheduled_does_not_forward_callback_outputs` | 同上 |
| H1-B1 | `h1_b1_hmr_stays_pending_without_loader` | `crates/cordis-plugin-hmr/tests/h1.rs` |
| H1-B2 | `h1_b2_events_are_debounced_through_the_timer` | 同上 |
| H1-B3 | `h1_b3_errors_before_ready_fail_and_after_warn` | 同上 |
| H1-B4 | `h1_b4_failed_reload_keeps_the_last_artifact` | 同上 |
| H1-B5 | `h1_b5_release_closes_the_watcher_first`、`h1_b5_default_config_matches` | 同上 |
| H2-B1 | `h2_b1_artifacts_map_a_path_to_affected_names`（**AC-08**） | `crates/cordis-plugin-hmr/tests/h2.rs` |
| H2-B2 | `h2_b2_reload_unit_is_the_entry` | 同上 |
| H2-B3 | `h2_b3_externals_ask_the_host_to_restart` | 同上 |
| H2-B4 | `h2_b4_batch_emits_one_reload_event` | 同上 |
| H2-B5 | `h2_b5_unmanaged_and_non_replaceable_changes_only_warn` | 同上 |
| H3-B1 | `h3_b1_artifact_failure_leaves_the_old_instance_alone` | `crates/cordis-plugin-hmr/tests/h3.rs` |
| H3-B2 | `h3_b2_missing_artifact_reports_and_keeps_old` | 同上 |
| H3-B3 | `h3_b3_activation_failure_restores_the_prior_plugin`（**AC-09**）、`h3_b3_restore_failure_reports_the_original_error`（**AC-10**） | 同上 |
| H3-B4 | `h3_b4_location_is_reported_without_a_code_frame` | 同上 |
| L13-B1 | `l13_b1_compose_reuses_the_single_patch_algorithm` | `crates/cordis-loader/tests/compose.rs` |
| L13-B2 | `l13_b2_composition_matches_the_mounted_tree`、`compose_only_reads_through_the_file_store_and_resolves_nothing`、`compose_is_idempotent_apart_from_anonymous_ids`、`compose_output_shape_matches_the_model`、`compose_rejects_a_row_whose_id_is_its_own_ancestor`、`compose_does_not_expand_a_disabled_include_row` | 同上 |
| L13-B3 | `l13_b3_expression_is_rejected_with_a_location` | 同上 |
| K2-B1 | `k2_b1_service_names_are_compared_literally` | `crates/cordis-core/tests/service_names.rs`（M5 · 服务名口径） |
| L4-B1 | `l4_b1_entry_scope_keys_are_compared_literally` | `crates/cordis-loader/tests/scope_keys.rs`（M5 · 服务名口径） |

- 计数：42 条编号里 **40 条有具名用例**，2 条（O1-B5 / O1-B6）判「不适用」且用例列是「—」（豁免，原因在 parity 行里）；M5 的两条（K2-B1 / L4-B1）都是「落地」，各有一条具名用例。

**库内 smoke（方案 §8.6；AC-01 / AC-14 / AC-15）**：`crates/cordis-runtime/tests/m3_smoke.rs` + `crates/cordis-runtime/tests/fixtures/m3-smoke/`（`cordis.yaml` + `worker.yaml`，全 `include_str!` 进 `MemoryFileStore`）。装配按 §9.2 的九步写，驱动用手控的 `ManualClock` / `ManualWatchDriver`（T7 的真驱动 `TokioTimerDriver` / `StdWatchDriver` 已随 PR #40 合入，真驱动面的用例见 §4.9；smoke 按任务口径走手控驱动，判的是确定性面），五个插件行按规范名 `group` / `include` / `timer` / `logger-console` / `hmr` 引用，宿主把 `LogWriter` 与两个驱动放进注册进解析器的工厂里；关停按 §9.4（移除 hmr entry → `Include::flush()` → `shutdown()`）。方案 §9.2 第 6 / 7 步的正式口径（方案 §0 勘误 4：要按名字引用就不对三个插件 `ctx.plugin` 一次，宿主注入物经第 4 步注册名字时的工厂闭包给 —— 并装会重复 provide `timer` 服务、撞 `lifecycle.service_conflict`）与两条白盒精确值（hmr 的 effect 列表、`TimerLedger.pending == 2`，接 T7 真驱动或 hmr / timer 增删 effect / slot 时要复核）都写在 `crates/cordis-runtime/tests/m3_smoke.rs` 的模块头与 `wiki/modules/plugins.md`。

| AC | 用例（`cargo test -p cordis-runtime --test m3_smoke`） | 判据 |
| --- | --- | --- |
| AC-01 | `ac_01_five_plugin_rows_are_active_without_module_not_found` | 五行按名字引用 → 五个 entry 都 `Active`、`loader.module_not_found` 零条；五个插件各自的观察面（子组 / include 句柄 / timer 服务 / exporter 数 / hmr 的三条 effect）；宿主注入的 `LogWriter` 收到日志行（不碰 stdout） |
| AC-14 | `ac_14_hot_change_reloads_only_the_affected_entry` | 起树成功（含 patch 层叠：按 id 覆盖 + insert，被覆盖的 base 值没进过插件）→ 投一次改动 → 只有被改那一行装载次数 +1、其它行装载次数与 fiber 身份都不变；批次只有一条 `Applied` 记录、`entry_id = main:include:row-b` |
| AC-15 | `ac_15_shutdown_clears_timers_and_closes_the_watcher` | 关停前 `TimerLedger.pending == 2`（hmr 的 debounce 槽 + ticker 的 5s timeout）、监听开着 → 按 §9.4 关停 → `pending == 0`、`clock.pending() == 0`、`WatchHandle::closed()` 为真（驱动侧的 `ManualWatchDriver::closed()` 读的是同一枚标志）、各 fiber `Disposed`、根 fiber effect 清空、timer 服务退表、exporter 摘表、五条 cleanup 记录齐全 |

### 4.11 M4 / T3 的 Rust 落点（`cordis-wasm` 宿主骨架与契约；无 W 编号）

M4 的语义对拍编号 W-01–W-17 由 T1 落账本（`docs/parity.md`）、T10 判缺项；本卡的用例**不占用** `w_m4_<nn>_` / `w_16_` / `w_17_` 前缀（那是 T10 的 W 行对拍用例），也不产生 W 行。用例落在 `crates/cordis-wasm`：单测在 `src/*.rs` 的 `#[cfg(test)]`，集成在 `tests/resolver.rs` 与 `tests/host.rs`。组件字节用 WAT 文本（`Component::new` 在 wasmtime 的 `wat` feature 下直接吃文本），不需要已编好的 `.wasm`，也不碰文件系统（清单与组件字节都进 `MemoryFileStore`）。

- 命令：`cargo test -p cordis-wasm`（本卡计数：36 条单测 + 7 条 `tests/host.rs` + 15 条 `tests/resolver.rs` + 2 条 doctest = 60 条，全绿）；`cargo test --workspace`（既有断言一条未改，exit 0）。
- 依赖边界门：`bash scripts/check-deps.sh` → `PASS 15 / FAIL 0`（T1 落的两条 wasmtime 断言此刻真咬：wasmtime 只在 `cordis-wasm` 的树里，`cordis-core` / `cordis-loader` 的树含开发依赖都没有它）。

| 判定项（卡片 AC） | 用例 / 落点 | 判据 |
| --- | --- | --- |
| AC1 新 crate 与骨架 | `engine::tests::{engine_config_sets_fuel_epoch_stack_and_component_model_explicitly, build_store_applies_fuel_handles_and_epoch_budgets, reset_budgets_restores_fuel_and_clears_the_denial_mark, host_limiter_denies_memory_growth_and_records_the_mark, build_engine_rejects_zero_stack_limit}`、`limits::tests::*`、`config::tests::*`（`crates/cordis-wasm/src/{engine,limits,config}.rs`）；`wasm_host_keeps_limits_and_config_and_can_advance_epoch`（`crates/cordis-wasm/tests/host.rs`） | `crates/cordis-wasm` 是 workspace 成员（`Cargo.toml` 的 members + `cargo metadata`）；Engine / 每实例 Store / Linker 建得起来；`consume_fuel` / `epoch_interruption` / `max_wasm_stack` 显式设（`Engine` 的 getter 断言）、`set_fuel` 成功证明 fuel 真开、`set_max_component_handles` 与 `set_epoch_deadline` 显式设、`limiter` 五个上限显式设；`WasmConfig { limits, auto_tick, label, dynamic_services }` 与 `WasmLimits` 七个默认值逐条对 §6.3 / §7.3；**不开 async**：`wasmtime` 的 `async` / `component-model-async` 不在 `crates/cordis-wasm/Cargo.toml` 的 feature 表里（`cargo tree -e features -p cordis-wasm` 只见 `component-model` / `cranelift` / `std` / `runtime` / `wat`） |
| AC2 加载前校验（五类拒绝） | `manifest::tests::{missing_fields_are_rejected_with_the_field_name, unknown_fields_are_rejected_by_name, entry_escape_and_suffix_are_rejected, wrong_runtime_is_rejected_with_the_expected_value, manifest_format_version_is_closed_to_one, field_types_and_values_are_validated, malformed_yaml_and_empty_documents_are_manifest_errors, api_range_accepts_both_separator_styles_and_detects_non_overlap}`（`crates/cordis-wasm/src/manifest.rs`）；`tests/resolver.rs` 的 `manifest_problems_are_wasm_manifest`（`wasm.manifest`）、`api_range_not_covering_the_host_contract_is_wasm_api_version`（`wasm.api_version`）、`unknown_host_interface_is_wasm_interface_missing`（`wasm.interface_missing`）、`host_import_not_covered_by_capabilities_is_wasm_capability_denied`（`wasm.capability_denied`）、`invalid_component_bytes_are_wasm_artifact`（`wasm.artifact`）、`service_interface_with_resource_is_wasm_interface_unsupported` 与 `service_function_without_string_error_channel_is_wasm_interface_unsupported`（`wasm.interface_unsupported`）、`subscribe_and_emit_require_the_matching_component_interfaces_and_known_events`、`dynamic_service_interfaces_pass_by_default_and_are_rejected_when_dynamic_services_is_off`、`wasi_imports_are_interface_missing_not_dynamic_path_unsupported`、`manifest_entry_with_curdir_prefix_is_read_from_the_normalized_path` | 缺字段 / 未知字段（含 v1.1 删除的 `provides` / `requires`）/ `entry` 越界（`..` / 绝对路径 / 非 `.wasm`）/ `runtime` 写错 各报 `wasm.manifest`；`api` 不覆盖 `CONTRACT_VERSION` 报 `wasm.api_version`（消息给插件范围 + 宿主版本）；组件 import 不认识的宿主接口（`cordis:plugin/nope@0.1.0`）报 `wasm.interface_missing`；`logs` import 没被 `capabilities` 覆盖报 `wasm.capability_denied`（消息指出接口与要加的 capability）；非法组件字节 / 组件字节读不到报 `wasm.artifact`；含 `resource` 或函数返回不是 `result<_, string>` 的动态服务接口报 `wasm.interface_unsupported`；解析期错是 `ResolveError::Other("<code>: …")`；`wasi:*` 的 import → `wasm.interface_missing`（message 写 WASI is not granted，不归动态路径）；清单 `entry: ./hello.wasm` 归一后读 `<dir>/hello.wasm`（错误消息里的路径也不带 `/./`） |
| AC3 故障分类与账本 | `fault::tests::{classify_maps_traps_and_limiter_denials_to_the_four_faults, limiter_denial_takes_precedence_over_trap, faults_map_to_the_stable_error_codes, classify_error_reads_the_trap_out_of_a_wasmtime_error}`（`crates/cordis-wasm/src/fault.rs`）；`registry::tests::{spawn_starts_in_loading_with_all_fields_present, activation_path_walks_the_four_phases_and_clears_error, failure_is_reachable_from_every_running_phase, unloading_path_is_active_to_stopping_to_stopped, illegal_transitions_are_rejected_without_touching_the_ledger, any_phase_can_be_disposed_and_history_is_retained, call_and_trap_stats_are_recorded}`（`crates/cordis-wasm/src/registry.rs`）；`wasm_service_plugin_provides_the_registry_snapshot`（`crates/cordis-wasm/tests/host.rs`） | 构造的 trap 与 limiter 拒绝各归四类（纯函数级：`Trap::OutOfFuel` → `limit_fuel`、`Trap::Interrupt` → `limit_time`、`Denied::Memory` → `limit_memory`、其余 → `trap`；limiter 标记优先于 trap）；表超限（`table_growing` 被拒）与内存超限一样置标记归 `limit_memory`（`host_limiter_denies_table_growth_and_records_the_same_mark`）；句柄超限与实例化期 trap 归 `trap`（`classify` 注释的两个边界）；`InstanceSnapshot` 十一字段逐条对 §6.2（无时间戳）；状态机与 §6.2 的表一致（`Loading → Configuring → Starting → Active`、`Loading`/`Configuring`/`Starting`/`Active → Failed`、`Active → Stopping → Stopped`、任意 → `Disposed`，其余拒且不改账本；`Active` 清空 `error`）；`snapshot` / `find`（最新一代）/ `count`（含旧代）/ `live_count` / `get` 可用；`wasm` 服务查到的是同一份账本 |
| AC4 宿主接口表与 WIT | `capability::tests::capabilities_map_to_the_wit_interfaces`、`contract::tests::{event_table_indexes_bound_events_by_name, host_interface_table_is_built_in}`；`bind_event_macro_and_timer_port_are_part_of_the_contract`、`wit_package_has_the_documented_shape`、`wit_package_parses_with_wit_parser`（`wit-parser` dev-dependency 真解析，语法错即红）、`wasm_service_plugin_provides_the_registry_snapshot`（`crates/cordis-wasm/tests/host.rs`）；`resolve_reads_manifest_and_component_bytes_and_returns_a_factory`、`resolve_asks_the_inner_resolver_first_and_keeps_module_not_found_for_bare_names`、`host_factory_wraps_manifest_and_component_without_byte_fingerprint`（`crates/cordis-wasm/tests/resolver.rs`） | `bind_event!` 宏 + `Contract` 事件表 + `TimerPort`（`after` / `every` / `cancel`）落库；能力表四行（log / timer / effect / event）与宿主接口表四个全名一一对应；WIT 包 `crates/cordis-wasm/wit/cordis-plugin.wit` 含五个宿主给插件的接口（`logs` / `timers` / `effects` / `events-in` / `event-types`）+ 三个插件给宿主的接口（`lifecycle` / `callbacks` / `on-events`），服务接口不在包里；`WasmResolver` 经 `FileStore::read` 读清单、`read_bytes` 读组件字节、编译、做加载前校验并给出工厂（`artifact()` = 字节指纹）；**没有 `Plugin` 适配器**：`PluginFactory::spawn` 显式回 `internal`（消息指出适配器在 T4），不装进内核 |
| AC5 依赖边界与构建面 | `guest_is_a_separate_workspace_skeleton`、`runtime_wasm_feature_is_off_by_default`（`crates/cordis-wasm/tests/host.rs`）；命令：`cargo tree -p cordis-wasm`（wasmtime 在）vs `-p cordis-core` / `-p cordis-loader` / 五个 `-p cordis-plugin-*` / `-p cordis-runtime`（默认）均无 wasmtime（0 处）；`bash scripts/check-deps.sh`（exit 0，PASS 15 / FAIL 0）；`cargo check -p cordis-runtime --features wasm`（exit 0）；`cargo test -p cordis-runtime --no-default-features`（exit 0）；`cargo check --manifest-path guest/Cargo.toml --workspace`（exit 0，独立 workspace 能编） | wasmtime 只在 `cordis-wasm`；`cordis-runtime` 的 `wasm` feature 默认关（默认 feature 表 = `std-fs` + `std-watch`）；`guest/` 独立 workspace（members `cordis-plugin-sdk` + `hello`）不进宿主 workspace、不依赖任何宿主 crate；门禁脚本未改（仍是 15 条） |
| AC6 文档同批 + 回归 | `docs/embedding-contract.md` §2.12 的 API-35 – API-39（只追加、编号接续 API-34，标题 v1.11 与状态行同步）与本节；`cargo test --workspace`（exit 0） | 五条 API 段覆盖 `WasmHost` / `WasmResolver` / `WasmRegistry` / `WasmLimits` / `WasmConfig` 与引擎 / 校验 / 故障面；既有断言一条未改（`git diff` 只在 `Cargo.toml` / `Cargo.lock` / `crates/cordis-runtime/{Cargo.toml,src/lib.rs,src/wasm.rs}` / `crates/cordis-wasm/` / `guest/` / 两份文档之内） |

**评审收口（2026-12-22，minor 1–5）的固定用例**：minor 1 `host_limiter_denies_table_growth_and_records_the_same_mark`（表超限也置 `Denied::Memory` → `wasm.limit_memory`，不再落 `wasm.trap`）；minor 2 `wasi_imports_are_interface_missing_not_dynamic_path_unsupported`（`wasi:*` → `wasm.interface_missing`，message 写 `WASI is not granted`，且不含 `dynamic path`；**T4 已改名为 `wasi_imports_are_accepted_but_never_granted`** —— `wasi:*` 的 import 放宽成「放行但一个都不授」，判据见 §4.12.1 ①）；minor 3 `manifest_entry_with_curdir_prefix_is_read_from_the_normalized_path`（`entry: ./hello.wasm` 读归一后的 `/plugins/hello/hello.wasm`，错误消息里也不带 `/./`）；minor 4 `wit_package_parses_with_wit_parser`（`wit-parser` 解析 `crates/cordis-wasm/wit/cordis-plugin.wit`：包名版本 / 八接口 / `after`、`every` 返回 `own<scheduled>` / `cancel` 接 `borrow<scheduled>` / `event-payload` 两分支 / `emit`、`configure`、`start` 的 `result<_, string>` / `on-event` 收 `event-payload`）；minor 5 `classify` 的注释写明两个边界，`classify_maps_traps_and_limiter_denials_to_the_four_faults` 补 `Trap::CannotEnterComponent`（实例化期 trap → `wasm.trap`）断言。minor 6（`subscribe` / `emit` 事件名不在宿主事件表 → `wasm.interface_missing`）Leader 定不改、只记账（§7.5 未钉，请 CTO 回填）。

### 4.12 M4 / T4 的 Rust 落点（最小语义垂直切片；W-M4-01 / 04 / 10 / 12 与 W-03）

M4 的语义对拍编号 W-01–W-17 的缺项由 `scripts/check-wasm-parity-items.sh` 判；本卡落 `w_m4_01_` /
`w_m4_04_` / `w_m4_10_` / `w_m4_12_` 四个前缀（**不占** `w_16_` / `w_17_`，那是 T10 的边界行；也不造别的
W-M4 编号）。用例落点：`crates/cordis-wasm/tests/adapter.rs`（集成，跑真组件）+ `crates/cordis-wasm/src/*.rs` 的
`#[cfg(test)]`（单测）+ `guest/cordis-plugin-sdk/src/build.rs` 的 6 条 SDK 宿主侧单测。

**被测件是真组件**：`guest/hello`、`guest/fail_configure`、`guest/early_dispose`（评审返工加的夹具）按
`--target wasm32-wasip2` 编出来的 wasm。fixture 默认取仓库内
`crates/cordis-wasm/tests/fixtures/{hello,fail-configure,early-dispose}/`（提交进仓库的最小组件，
`scripts/build-guest-fixtures.sh` 重生成；体积 hello 100517 B / fail_configure 63642 B / early_dispose 69081 B）；
CI 用 `CORDIS_WASM_FIXTURE_DIR` 指到刚构建的产物。测试**不做运行期
文件系统调用**：fixture 经本 crate 的 `build.rs` 定成一个常量路径，再用 `include_bytes!` / `include_str!` 编译期
进二进制（不变式 6：`std::fs` 只在 `crates/cordis-runtime/`，依赖边界门会扫 `crates/` 下的源码）。

- 命令：`cargo test -p cordis-wasm`（计数：36 条单测 + **11** 条 `tests/adapter.rs` + 7 条 `tests/host.rs` +
  15 条 `tests/resolver.rs` + 2 条 doctest = **71** 条，全绿；其中 6 条 `adapter.rs` 是本卡主判据、5 条是评审
  返工 / 复验补的）；`cargo test -p cordis-plugin-sdk`（在 `guest/` 里，6 条）；
  `cargo run -p cordis-runtime --features wasm --example wasm_host`（终端出现 `helloworld`）。
- 缺项门：`bash scripts/check-wasm-parity-items.sh` → 本卡前「缺项 17」，本卡后「缺项 16」（W-14 的
  `w_m4_12_` 齐了；W-01 / W-03 / W-10 还要 `w_m4_11_` 那组 T10 的共享集用例，故仍缺）。
- 既有断言一条未改：`cordis-core` / `cordis-loader` / 五个插件包的断言、脚本与 `Makefile` 一字未动；
  `cargo test --workspace` exit 0；`bash scripts/check-deps.sh` PASS 15 / FAIL 0。

| 判定项（卡片 AC） | 用例 / 落点 | 判据 |
| --- | --- | --- |
| AC1 装配与四阶段（AC-01 / W-M4-01） | `w_m4_01_hello_runs_the_four_lifecycle_phases_once`（`crates/cordis-wasm/tests/adapter.rs`） | hello 经 `WasmResolver::load` → `WasmPluginFactory::spawn` → `ctx.plugin(WasmPlugin)` 进 entry 树；guest 在四个阶段各写一条记录，激活期依次是 `hello: phase init` / `phase configure` / `phase start`（各 1 条、按阶段序），卸载后补 `phase stop` 1 条；账本 `InstanceSnapshot.phase` 激活后 `Active`、`error` 清空，卸载后 `Disposed` |
| AC2 清理（AC-04 / W-M4-04） | `w_m4_04_guest_cleanups_fire_once_in_reverse_order` | guest 登记 a / b / c 三条清理 → 内核里 1:1 三条 effect（`fiber.effects()` 的 label 序列是 `wasm:instance` / `hello/a` / `hello/b` / `hello/c` / `wasm:stop`，两条端点的注册时机与 D-M4-05 一致：`wasm:instance` 最早、`wasm:stop` 最晚）；卸载后三条清理各执行 1 次、顺序是**逆注册序**（`cleanup c` → `cleanup b` → `cleanup a`）；再卸一次不重复跑、fiber 名下 effect 清零 |
| AC3 SDK 与 guest 构建（AC-10 / W-M4-10） | `w_m4_10_hello_only_depends_on_the_sdk_and_the_component_runs`；`guest/cordis-plugin-sdk/src/build.rs` 的 6 条单测（`manifest_lists_are_parsed` / `non_inline_lists_are_rejected` / `world_imports_follow_the_capabilities` / `glue_only_implements_the_declared_bridge_methods` / `unsupported_capabilities_and_event_fields_are_rejected` / `generate_world_writes_both_files`） | `guest/hello/Cargo.toml` 的 `[dependencies]` 只有 `cordis-plugin-sdk`（`[build-dependencies]` 也是同一个 SDK，不是第三个 crate），文本里不出现任何宿主 crate；`guest/` 是独立 workspace（自己声明 `[workspace]` 与 members），宿主 `Cargo.toml` 的 members 里没有 `guest`；该组件跑通 AC-01（三条阶段记录 + 卸载一条 stop）与 AC-04（三条清理各一次）；SDK 落了四阶段 trait / `Ctx` / `Config::parse` / `export_plugin!` / `build::generate_world`（按清单 capabilities 生成 world 与胶水，直接跑 `wit_bindgen::generate!`） |
| AC4 日志与示例宿主（AC-12 / W-M4-12） | `w_m4_12_guest_logs_go_through_the_kernel_logger`；`crates/cordis-runtime/examples/wasm_host.rs` | helloworld 走内核 `Logger` 门面（内存 sink 收到 `hello: helloworld`，门面名 `wasm:hello`）、只出现一次；组件 import 里有 `cordis:plugin/logs@0.1.0` 与 `cordis:plugin/effects@0.1.0`（日志走宿主接口，不是 stdout）；阈值生效（走 exporter 扇出那条真路径：默认 `info` 收到，抬到 `warn` 后收不到）。示例宿主：`cargo run -p cordis-runtime --features wasm --example wasm_host` 建 Runtime → 装 `LogSink`（写 stdout）→ `WasmHost` → `wasm` 服务插件 → `WasmResolver` + `LoaderPlugin` → 一条 `name: ./guest/hello` 的 entry → 等收敛 → 关停，终端依次打出 `phase init` / `phase configure` / `phase start` / `helloworld` / `phase stop` / `cleanup c` / `cleanup b` / `cleanup a`；**换插件不重编宿主**：重编 guest、换一个插件目录跑同一条命令，`examples/wasm_host` 的产物 `sha256` 前后一致（`01960b8bf95b12755a5701265943cc90dc3481e8e2820fc9d5d4499ca5c96124`），宿主 crate 的 `git status` 干净 |
| AC5 失败路径（W-03 + 最小失败插件） | `configure_error_lands_in_fiber_failed_with_a_readable_error`、`capability_and_api_version_minimal_failures_report_readable_codes` | `guest/fail_configure` 的 `configure` 返回 `Err` → `fiber.state() == Failed`、`fiber.error()` 可读（`config.invalid`，消息里有插件名与 guest 给的那句话）；账本里 `phase == Failed` 且 `error` 与 fiber 的同一个（码与消息都相等）；阶段记录停在 `init` / `configure`（`start` 不再调）；最小失败插件另两条在**加载前**被拒：清单缺 `effect` 能力 → `wasm.capability_denied`（消息指出 `cordis:plugin/effects@0.1.0` 与要加的 capability），`api` 范围不覆盖宿主 → `wasm.api_version`（消息给插件范围与宿主版本） |
| AC6 构建面与 CI | `.github/workflows/ci.yml` 的 `wasm` job；`scripts/build-guest-fixtures.sh`；`crates/cordis-wasm/build.rs` | CI 新增 `wasm` job（与 `lint` / `test` 并列，**既有两个 job 一字未动**）：`rustup target add wasm32-wasip2` → `scripts/build-guest-fixtures.sh "$RUNNER_TEMP/wasm-fixtures"` → `cd guest && cargo test -p cordis-plugin-sdk` → `CORDIS_WASM_FIXTURE_DIR=${{ runner.temp }}/wasm-fixtures cargo test -p cordis-wasm` → 示例宿主跑一遍并 `grep -q helloworld`；**装不上 target 时退成「跳过并记录」**（那几步按 `target` 输出门起来 + 一条 `::warning`，不让 CI 常红）。方案 §9.2 第 1 条守住：`cargo test --workspace` 不装 wasm target、没有 guest 产物也过——集成用例读的是提交进仓库的 fixture（`crates/cordis-wasm/tests/fixtures/`），`build.rs` 默认指向它 |
| AC7 文档同批 + 回归 | 本节 + `docs/embedding-contract.md` §2.13（API-40 – API-43）+ `AGENTS.md` §2 的两行（`crates/cordis-wasm/` 与 `guest/`） | `cargo test --workspace` exit 0；`bash scripts/check-deps.sh` PASS 15 / FAIL 0；`bash scripts/check-wasm-parity-items.sh` 缺项由 17 降到 16；`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo doc --workspace --no-deps` 全过（既有断言一条未改） |

#### 4.12.1 两处口径变更（T4 落地真组件时发现；请 Leader / CTO 回填方案措辞）

**① `wasi:*` import：从「加载前拒」改成「放行 import、但一个都不授」**（D-M4-11 的落点从 import 层挪到能力层）

- 事实：guest 按 `--target wasm32-wasip2` 编，那套 std 在链接期**必然**带进 16 个 `wasi:*` import
  （`cli/stdout`、`cli/environment`、`cli/exit`、`io/poll`、`io/streams`、`io/error`、`clocks/*`、
  `cli/terminal-*`）——哪怕插件一行 WASI 都不调。T3 的 `validate` 把 `wasi:*` 按「不认识的 import」拒
  （`wasm.interface_missing`），于是**任何 wasm32-wasip2 插件都装不上**，与 §8.7 / §9.2 直接冲突。
- 改法（`crates/cordis-wasm/src/validate.rs` 的 ③′ 分支）：`wasi:*` 的 import 放行、不进动态服务接口的
  检查、不要求清单声明能力；「不授 WASI」的判据落在**宿主侧**——一个 `wasi:*` 都不绑，
  `Linker::define_unknown_imports_as_traps` 兜住，所以插件真去调 `wasi:cli/stdout::write` 只会拿到一次
  `wasm.trap`。`WasmPlugin::inject()` 的服务依赖推导也排除 `wasi:`（否则 fiber 会停在 `Pending` 等一个
  永远不会来的服务）。
- 受影响的既有用例（都在本卡的 crate 里）：`tests/resolver.rs` 的
  `wasi_imports_are_interface_missing_not_dynamic_path_unsupported` 改名为
  `wasi_imports_are_accepted_but_never_granted`（判「放行 + 不进动态路径 + 不要求能力」）；
  `tests/adapter.rs` 的 `w_m4_12_` 不再断言「组件不 import wasi」（改判「日志走宿主接口」）；
  「不授 WASI」的正面判据由`wasi_calls_trap_and_unbound_host_imports_are_rejected_before_instantiate` 的最小 WAT
  组件钉住（调 `wasi:cli/exit` → `wasm.trap`）。
- 需要回填的方案措辞：§7.5 的 `wasm.interface_missing` 那一行里「组件 import 了某个宿主接口」的 wasi 说法、
  D-M4-11 的实现口径。

**② limiter 的 `table_elements` / `tables` / `memories` / `instances`：从「各 1」放宽到 1024 / 4 / 2 / 8**

- 事实：T3 按 §5.3 的表把这四项设成各 1。T4 实测一个真组件**实例化就过不去**：hello 组件要
  `table_elements ≥ 14`（表里是函数引用）、`tables ≥ 2`（guest 模块 + component 的 shim）、
  `instances ≥ 2`（报错原文 `table minimum size of 14 elements exceeds table limits` /
  `instance count too high at 2` / `table count too high at 2`）。`memories = 1` 实测够用。
- 改法（`crates/cordis-wasm/src/engine.rs`）：新增四个常量 `TABLE_ELEMENTS = 1024` / `TABLES = 4` /
  `MEMORIES = 2` / `INSTANCES = 8`（都有实测依据与余量说明）；`HostLimits::new` 用它们。
- 受影响的既有用例：`host_limiter_denies_memory_growth_and_records_the_mark` 与
  `host_limiter_denies_table_growth_and_records_the_same_mark` 的常量断言跟着改（断言的**性质**不变：
  显式设、刚好等于上限放行、超限拒绝并置 limiter 标记、归 `wasm.limit_memory`）。
- 需要回填的方案措辞：§5.3 的 limiter 那一行（`table_elements / tables / memories / instances 各 1`）。

**③ 另外三处 T3 用例的措辞更新**（不是口径变更，只是 T3 的「还没有适配器」证据被 T4 取代）：
`tests/resolver.rs` 的 `resolve_reads_manifest_and_component_bytes_and_returns_a_factory` /
`resolve_asks_the_inner_resolver_first_and_keeps_module_not_found_for_bare_names` /
`host_factory_wraps_manifest_and_component_without_byte_fingerprint` 原本断言
`PluginFactory::spawn` 回 `internal`（「T3 还没有适配器」）；现在 `spawn` 装的是真适配器
（`WasmPlugin`），断言改成「返回 `Ok(Fiber)`、fiber 名 = 清单名」，缺 `lifecycle` 导出的 fixture 落到
fiber `Failed` + `wasm.interface_missing`。

#### 4.12.2 八处实现口径（方案没写死，本卡定的，请评审看）

1. **guest 自己报的错**：`configure` 返回 `Err` 归 `config.invalid`（配置非法，内核既有码），`start` 返回
   `Err` 归 `wasm.trap`；两者消息里都带插件名与 guest 给的那句话（W-03 的「错误可读」）。
2. **激活失败后账本停在 `Failed`**（不随后续回滚转 `Disposed`）：§8.1 第 6 步要求
   「`fiber.error()` 与注册表里都是这个错」，所以 `wasm:instance` 的 disposer 丢 `Store` 时若发现账本
   已经 `Failed` 就不覆盖（正常卸载仍是 `Active → Stopping → Stopped → Disposed`）。
3. **宿主 import 只绑 `logs` 与 `effects`**（`timers` / `events-in` 是 T5 / T7；**T5 起 `timers` 已绑上，这条「未绑宿主 import」的最小失败用例改指 `events-in`，见 §4.13.1 ①**）：`instantiate` **之前**先预检
   组件 import（`adapter::check_unbound_imports`）—— 只放行绑了的两个与 `wasi:*`，其余（本期就是 `timers` /
   `events-in`）当场拒成 `wasm.interface_missing`（消息指出接口全名）。**只有 `wasi:*`** 走
   `Linker::define_unknown_imports_as_traps` 的 trap stub，所以「没绑的宿主 import 会如实失败」这条成立
   （评审 minor 1：改之前 trap stub 兜了所有未绑 import，等于把漏绑藏起来）。上游注记：`define_unknown_imports_as_traps`
   是**调试用途**的 API（`Val` API 重、未优化时开销大），且**接 `own<T>` 的 import 会泄漏**（值到 `Store`
   丢掉才析构）——T5 / T7 给 `timers` / `events-in` 真绑定时**别**拿它兜底。本期 SDK 的 build 助手对 `timer`
   能力与非空 `subscribe` / `emit` 直接报错，不生成装不上的 world。
4. **`wasi:*` 调用的判据**：宿主一个 wasi 接口都不绑（只给 trap stub），所以真调用即 `wasm.trap`。这条有最小
   WAT 组件断言（`wasi_calls_trap_and_unbound_host_imports_are_rejected_before_instantiate`：组件在 `start` 里
   调 `wasi:cli/exit` → fiber `Failed` + `wasm.trap`），不是「本期不可测」。
5. **提前注销（`effects::dispose`）的语义**：把那条内核 effect 的 disposer **推到完成**（noop waker poll
   `DisposerFuture` 到 `Ready`，与 `cordis-plugin-timer` 的 `drive_disposer` / `cordis-loader` 的 `poll_now`
   同套路）→ effect 从内核 effect 树摘掉、guest 清理**真的跑一次**、卸载不再重复、重复调用空操作。
   这次 `run-effect` 若发生在一次 guest 调用里（`Store` 已借出、同一实例不许重入），挂起到那次调用返回后
   再跑（`InstanceSlot` 的 `pending_run_effects`，按挂起逆序 drain），不丢也不重入。
6. **转移日志（§10.2 / API-38）**：账本每个转移在调 `transition` 的同一处打一条
   `name=<插件> instance=<id> phase=<阶段>`（卸载那条多带 `effects=<清了几条 guest 清理>`，口径是**登记成功过几条**：
   每条登记成功的清理恰好跑一次，早注销的在 dispose 时跑、其余卸载时跑，登记被拒的那次不计数）；装载成功一条
   `name= version= artifact= api= limits=…`（**打 limits、不打 capabilities**）；装载 / 激活失败一条
   `name= phase= code= message=`（`phase` 是**失败时停在哪一步**：`Loading` / `Configuring` / `Starting`，不是
   `Failed` —— 相位在 `registry.fail` 之前拍下）。全部走内核 `Logger` 门面（label = `<WasmConfig.label>:<插件名>`），
   不直接写 stdout。
7. **账本的统计字段本期恒 0**（评审 minor 2 / 第二意见）：`InstanceSnapshot` 里的 `calls` / `traps` /
   `fuel_used` / `memory_bytes` 只有 `registry.rs` 自己的单测在调 `record_call` / `record_trap`，适配器一条都
   没记 —— 所以跑真组件时这四个字段是 0。**这是 T8 的活**（限额与故障那条路要把每次调用的 fuel / 内存记账接
   上），本卡的 AC（AC-01 / 04 / 10 / 12 与 W-03）不以这四个字段为判据；验收时别拿它们当「跑过多少次」的证据。
8. **服务接口的 `inject()` 有正面用例**（第二意见 minor 5）：组件 import 一个服务接口（`example:svc/greeter@0.1.0`）
   → `WasmPlugin::inject()` 里出现那个接口全名、`spawn` 出的 fiber 因缺依赖停在 `Pending`；`wasi:*` 与前缀
   `cordis:plugin/` 的宿主接口**不进** `inject` 推导。用例
   `service_imports_show_up_in_inject_and_keep_the_fiber_pending`（`crates/cordis-wasm/tests/adapter.rs`）。
   注：`WasmPlugin::new` 是 `pub(crate)`，测试这边读的是 `fiber.inject()`（它就是 `service_imports` 的出口），
   不是 `service_imports()` 本体。

#### 4.12.3 评审返工（第 2 轮）的固定用例

三条 major 各有一条**能变红**的用例（把对应修复临时退回、跑这条会红；恢复后绿 —— 逐条实测过）：

| 条目 | 用例 | 修复前会怎么红 |
| --- | --- | --- |
| major 1 `effects::dispose` 空操作 | `effects_dispose_runs_the_guest_cleanup_once` | 退回成 `drop(disposer.dispose())` 后：`cleanup early/b` 一条都没有（`left: []` vs `["early-dispose: cleanup early/b"]`），`early/b` 那条 effect 仍挂在这个 fiber 上 |
| major 2 激活失败提前丢 `Store` | `activation_failure_rolls_back_guest_cleanups` | 把 `apply` 失败分支里的 `slot.drop_store()` 加回去后：`cleanup early/configure` 一条都没有（`left: []`），内核回滚对 guest 清理空跑 |
| major 3 转移日志一条没打 | `lifecycle_transitions_log_every_phase_and_the_load_and_unload_lines` | 把 `log_transition` 的日志去掉后：`name=hello` 的行只剩 1 条（装载成功），断言 `left: 1` vs `right: 4` |
| minor 1 + minor 3 wasi/未绑 import | `wasi_calls_trap_and_unbound_host_imports_are_rejected_before_instantiate` | ① 调 `wasi:cli/exit` → `wasm.trap`；② import `timers`（宿主认识但没绑）→ 在 `instantiate` 之前被拒成 `wasm.interface_missing`（trap stub 兜全的时候这条会变成「调用才 trap」） |

其余 minor 的落点：minor 2 四个 limiter 常量已 `pub use`（`cordis_wasm::{TABLE_ELEMENTS, TABLES, MEMORIES, INSTANCES}`）；
minor 4 见 §4.11 那一行的注；minor 5 写进 SDK 的 crate 文档与 `build.rs` 的 `rerun-if-changed`（契约正文也登记了）；
minor 6 在 `InstanceSlot::drop_store` 里解环（`HostState.adapter = None` + 清 guest 清理表的 `Disposer`；**已知边界**：
`Runtime` 未 `shutdown` 直接 drop 时内核 effect 一个都不跑，那条激活期强引用环会把实例留住 —— 与 hmr 的 worker 环
同口径）；minor 7 写进 `WasmRegistry::live_count` 的注释（`Failed` 的实例 `Store` 已丢却仍算「活着」，T8 做
`max_instances` 时别直接拿它当资源占用数）；minor 8 示例宿主的字段改名 `instances_after_shutdown`（取值与标签同名）。

### 4.13 M4 / T5 的 Rust 落点（类型化服务与定时器；W-M4-02 / W-M4-05）

M4 的语义对拍编号 W-01–W-17 的缺项由 `scripts/check-wasm-parity-items.sh` 判；本卡落 `w_m4_02_` 与
`w_m4_05_` 两个前缀（**不占** `w_16_` / `w_17_`（T10 的边界行），也不造 `w_m4_03_` / `w_m4_07_` /
`w_m4_11_` / `w_m4_13_` 等别的卡的编号）。用例落点：`crates/cordis-wasm/tests/services.rs`（类型化服务：
AC-02 第一条路径 + W-02 / W-04 / W-05 / W-12）与 `crates/cordis-wasm/tests/timers.rs`（定时器：W-13 /
W-M4-05）；`crates/cordis-wasm/src/{service,contract,timer}.rs` 的 `#[cfg(test)]` 不新增（契约表的行为面
在 `tests/services.rs` 的 `typed_service_binding_table_is_part_of_the_contract` 里钉）；`guest/cordis-plugin-sdk` 的
build 单测由 6 条涨到 8 条（加 `service_packages_are_nested_and_wired_into_the_world` 与
`service_functions_without_string_error_channel_are_rejected`）。

**被测件是真组件**：`guest/greeter_provider`（export `cordis:plugin-services/greeter@0.1.0`）、
`guest/greeter_consumer`（import 同一个接口，`start` 里调 `greet` / `calls`）、`guest/timer_guest`
（`capabilities: [log, timer]`，`Ctx::timer()` 的 after / every / cancel），按 `--target wasm32-wasip2` 编出来
的 wasm；fixture 取 `crates/cordis-wasm/tests/fixtures/{greeter-provider,greeter-consumer,timer-guest}/`
（`scripts/build-guest-fixtures.sh` 重生成；体积 greeter_provider 102700 B / greeter_consumer 102366 B /
timer_guest 106552 B；hello / fail_configure / early_dispose 因 SDK 改版同批重生成：102325 / 65988 / 70970 B；
`timer_guest` 支持可选配置 `{"trap_every": true}`（只排一条回调里 panic 的周期定时器，给评审 major 1 的用例用））。
测试不做运行期文件系统调用（fixture 仍经本 crate 的 `build.rs` 定成一个常量路径 + `include_bytes!`）。

- 命令：`cargo test -p cordis-wasm`（计数：36 条单测 + **11** 条 `tests/adapter.rs` + 7 条 `tests/host.rs` +
  15 条 `tests/resolver.rs` + **7** 条 `tests/services.rs` + **3** 条 `tests/timers.rs` + 2 条 doctest
  = **81** 条全过；2 条 doctest 是示例代码块（`ignore`），既有 2 条 doctest 照过）；
  `cd guest && cargo test -p cordis-plugin-sdk` → **9** 条全过（8 条 build 单测 + 1 条 `tests::trapped_timer_callback_is_not_put_back_in_the_table`）；
  `cargo run -p cordis-runtime --features wasm
  --example wasm_host` → 终端出现 `helloworld` / `phase stop` / `cleanup c/b/a`，退出 0（示例宿主按 §6.4
  装上 `TimerPlugin`（`TokioTimerDriver`）并把 `TimerServicePort` 注入 `Contract`）。
- 缺项门：`bash scripts/check-wasm-parity-items.sh` → 本卡前「缺项 16」，本卡后「**缺项 14**」
  （`PASS W-12 → w_m4_02_*`、`PASS W-13 → w_m4_05_*`；W-02 / W-04 / W-05 的 `w_m4_02_` 前缀已命中，
  仍缺 T10 的 `w_m4_11_` / `w_m4_07_` / `w_m4_13_` 共享集用例）。
- `cargo test --workspace` exit 0；`bash scripts/check-deps.sh` → PASS 15 / FAIL 0（`cordis-wasm` 新增
  `cordis-plugin-timer` 正常依赖，不影响任何一条断言；wasmtime 仍只在 `cordis-wasm` 树里）；
  `cargo fmt --all -- --check` exit 0；`cargo clippy --workspace --all-targets -- -D warnings` exit 0；
  `cargo doc --workspace --no-deps` exit 0（只剩 T3 起就有的 `globals` 私有文档链接 warn）。

| 判定项（卡片 AC） | 用例 / 落点 | 判据 |
| --- | --- | --- |
| AC1 类型化服务两条消费者路径（AC-02 第一条 / W-M4-02 第一半） | `w_m4_02_typed_service_reaches_native_and_guest_consumers`（`crates/cordis-wasm/tests/services.rs`） | 宿主绑定表（`bind_service!` 生成 `GREETER_BINDING`）在契约里；提供方 `start` 成功后 `ctx.provide` 登记类型化代理 `GreeterProxy`。**原生消费者**：`root.get(&ServiceKey::<GreeterProxy>::new(GreeterProxy::SERVICE_NAME))` 拿到代理，`greet("host")` → `Ok("hello host")`、`calls()` → `Ok(1)`，再调一次 → `Ok("hello host2")` / `Ok(2)`；**另一个 guest 消费者**（`greeter_consumer` 用 import）`start` 里调通，日志 `consumer greet=hello guest` / `consumer calls=3`；两侧共享同一份提供方状态（提供方日志 `greet #1 host` / `#2 host2` / `#3 guest`）；卸载提供方后 `root.get` 为 `None` |
| AC2 依赖推导与收敛（W-02 / W-05） | `w_m4_02_service_imports_drive_inject_and_converge_on_provider_unload` | 先装消费方：组件 import 的服务接口进 `consumer.inject().names()`（`["cordis:plugin-services/greeter@0.1.0"]`，清单没写 requires）→ fiber `Pending`（`start` 没跑）；装提供方后**不重新 spawn** 消费方自动激活（`Active`，日志 `consumer greet=hello guest`）；卸掉提供方 → 消费方收敛回 `Pending`、`effects()` 清空、`root.service(接口全名)` 为 `None`；重新装提供方（新实例）→ 消费方重激活、`start` 再跑一次（第二条 `consumer greet=hello guest`）、服务调用照常且计数从新实例的 1 开始 |
| AC3 同名冲突（W-04） | `w_m4_02_duplicate_provide_reports_service_conflict` | 第二个提供方 export 同一个接口 → 激活期 `ctx.provide` 冲突 → fiber `Failed`，`fiber.error().code == "lifecycle.service_conflict"`、消息含接口全名；第一个提供方与它的代理不受影响（`greet("still")` → `Ok("hello still")`、`calls()` → `Ok(1)`） |
| AC4 定时器（W-13 / W-M4-05） | `w_m4_05_guest_timer_fires_on_the_clock_and_cancel_is_idempotent`、`w_m4_05_unloading_the_guest_leaves_zero_pending_timers`、`w_m4_05_trapped_timer_callback_is_dropped_and_cancelled`（`crates/cordis-wasm/tests/timers.rs`） | 宿主装 `TimerPlugin` + **手控时钟** `ManualClock`，把 `TimerServicePort`（用 M3 的 `TimerService` 实现 `TimerPort`）注入 `Contract`。`timer_guest` 排四条：`after(100)` 到点（`clock.advance(100)`）触发 guest `callbacks::on-timer` → 日志 `timer-guest: timer fired after100` **恰好一次**；`every(200)` 在 200ms / 400ms 各 tick 一次；`after(50)` 连续 `cancel()` 两次（幂等）后到点**不**触发（`clock.pending()` 激活后是 3：100 + 200 周期 + 10_000）；卸载后 `TimerService::ledger().pending == 0`、`TimerServicePort::pending() == 0`、`ManualClock::pending() == 0`，再推进 20_000ms 没有任何回调（没有 `timer tick` / `long timer fired`）。**故障路径（评审 major 1）**：`{"trap_every": true}` 让周期回调 trap 一次 → 宿主记一条 `name=timer-guest timer=0 code=wasm.trap` 的 error、把 handle 摘表 + 取消调度（`clock.pending() == 0`、`ledger().pending == 0`、`port.pending() == 0`），再推进 1000ms 也只有那一条 error（不再每周期重打） |
| AC5 形态替换（W-12）与边界 | `typed_service_binding_table_is_part_of_the_contract`、`unknown_service_export_and_import_are_rejected_as_interface_missing`、`service_import_outside_binding_table_stays_pending_without_provider`、`service_provided_by_non_proxy_value_is_wasm_interface_mismatch`；`guest/cordis-plugin-sdk/src/build.rs` 的 `service_functions_without_string_error_channel_are_rejected` | `Contract::service_binding(接口全名)` 查到那一行、未知接口回 `None`、空契约 0 行；`guest/wit/greeter.wit` 用 `wit-parser` 真解析：包 `cordis:plugin-services@0.1.0`、接口 `greeter` 两个函数 `greet` / `calls`，**每个函数的返回都是 `result<_, string>`**（错误通道 string）；SDK 侧生成期同一个约定（没有 `result<_, string>` 的签名在 `ServiceSet` 校验里直接拒）；宿主不认识的服务接口不在本卡（T6 的动态桥）：不在绑定表里的 service export 在 `start` 后登记时拒 `wasm.interface_missing`（消息含接口全名与「T6」）；不在表里的 service import **无提供方时停在 `Pending` 且 `fiber.error()` 为 `None`**（与原生 `inject` 同口径），**有人按那个接口全名提供了值（非代理）才在 `instantiate` 前预检拒 `wasm.interface_missing`**；绑定表认识、但同名服务的值不是绑定表认识的代理 → 激活期反向 downcast 失败 `wasm.interface_mismatch` |
| AC6 文档同批与账本 | 本节；`docs/embedding-contract.md` §2.14（API-44 – API-46，含 `TimerPort` 的宿主实现 `TimerServicePort` 一行）；`docs/embedding-contract.md` §0 只追加一条；§6 变更记录 v1.13 | W-M4-02 / W-M4-05 的用例落点在本节；`TimerPort` 一行已追加（只追加、不重排既有条目）；缺项门 16 → 14；用例名只落 `w_m4_02_` / `w_m4_05_` |
| AC7 回归与门禁 | `cargo test --workspace`、`cargo test -p cordis-wasm`、`cd guest && cargo test -p cordis-plugin-sdk`、`bash scripts/check-deps.sh`、`cargo fmt --check` / `clippy` / `doc` | 退出码全 0（`check-deps.sh` PASS 15 / FAIL 0）；既有断言只改 §4.13.1 登记的两处口径（`adapter.rs` 的未绑 import 示例 `timers` → `events-in`、SDK build 单测「timer 不支持」→「timer 支持」），其余一字未改；第 2 轮评审返工只加用例 / 改文档 / 加防御（不动既有断言），见 §4.13.3 |

#### 4.13.1 两处口径变更（T5 落地时由 AC 直接要求；请 Leader / CTO 确认）

**① T4 的「宿主认识但本期没绑」最小失败用例从 `timers` 改指 `events-in`**

- 事实：T4 的 `wasi_calls_trap_and_unbound_host_imports_are_rejected_before_instantiate` 拿
  `cordis:plugin/timers@0.1.0` 当「宿主认识但没绑」的例子（T4 的注释自己写着「`timers`，T5 才绑」）。
  T5 的 AC4 要求把 `timers` 真绑上（`TimerPort` + `scheduled` resource），这条的最小 WAT 组件就不再是
  「没绑的 import」了。
- 改法（`crates/cordis-wasm/tests/adapter.rs`）：`TIMERS_COMPONENT` / `TIMERS_MANIFEST` 改名为
  `UNBOUND_COMPONENT` / `UNBOUND_MANIFEST`，import 换成仍然没绑的 `cordis:plugin/events-in@0.1.0`（T7），
  清单 `capabilities: [event]`。**断言的性质不变**：未绑的宿主 import 在 `instantiate` 之前被预检拒成
  `wasm.interface_missing`、消息指出接口全名（现在断言 `cordis:plugin/events-in@0.1.0`）。
- 受影响的既有用例：只有这一条（测试名不变）。

**② guest SDK 的 `timer` 能力从「不支持」改成「支持」（T5 的 AC4 要求）**

- 事实：T4 的 `guest/cordis-plugin-sdk/src/build.rs` 把清单里的 `timer` 当不支持能力报错
  （`the 'timer' capability is not supported in this milestone (timers land in T5)`）。
- 改法：`timer` 现在生成 `import timers;` + 胶水桥方法（`timer_after` / `timer_every` / `timer_cancel`）；
  SDK 加 `Ctx::timer() -> Timer`（`after` / `every` / `cancel`）与 `callbacks::on-timer` 的分派
  （`__guest_on_timer` 跑 guest 回调表里第 `handle` 条）。受影响的既有用例：SDK build 单测
  `unsupported_capabilities_and_event_fields_are_rejected` 里「timer 要报错」那半改成「timer 通过」，
  事件（`event` / 非空 `subscribe` / `emit`）仍然报错；`glue_only_implements_the_declared_bridge_methods`
  与 `world_imports_follow_the_capabilities` 各补 timer 的正面断言。
- 同一批：SDK 生成胶水的 `generate!` 选项补了 `generate_all`（服务接口是**别的包**的 import，
  wit-bindgen 默认只给「world 所在包」的 import 生成绑定；不加这个选项 `cordis::plugin_services` 不生成）。
- 需要回填的方案措辞：§7.4 / §5.6 的「timers 是 T5 的事」已成立，无口径分歧。

#### 4.13.2 九处实现口径（方案没写死，本卡定的，请评审看）

1. **服务接口绑定表是 `Contract` 的一部分**（`ServiceBinding { name, provide, bind_import, accepts }`，
   `ContractBuilder::service(s)` 登记，`Contract::service_binding(name)` 查）：表在宿主构建期由
   `bind_service!` 宏生成（一次展开生成代理类型 `<X>Proxy`、trait impl、绑定常量）。**类型化路径的提供走
   `ctx.provide(ServiceKey::<Proxy>::new(接口全名), Rc<Proxy>)`**（W-04 的「类型化代理走 `ctx.provide`」）；
   原生消费者用 `ctx.get(&ServiceKey::<Proxy>::new(Proxy::SERVICE_NAME))` 拿 `Rc<Proxy>` 按 trait 调。
2. **`bind_import` 生成的 `func_wrap` 闭包不捕获代理**：wasmtime 的 host 函数要求 `Send + Sync + 'static`，
   而代理持 `Rc<GuestCall>`（`!Send`）。所以消费方实例把 `ctx.service(接口全名)` 取到的值放进该 `Store` 的
   `HostState.services` 表（`AdapterCtx.services`），闭包按接口全名从 `store.data()` 取代理再转发。
3. **反向 downcast 在激活期做**：`bind_service_imports` 先过绑定表的 `accepts`（`value.is::<Proxy>()`），
   取到的值不是该绑定认识的类型化代理就 `wasm.interface_mismatch`（不是拖到调用才 trap）。
4. **服务登记/消费的时机**：提供方在 `start` 成功后登记（注册在 `wasm:stop` 之前、guest 清理之后，所以卸载
   LIFO 是 `wasm:stop` → 服务下线（依赖方收敛）→ guest 清理 → 丢 `Store`，与 §8.4 的 2–5 步同序；hello 无服务
   时 effect 序列不变，`w_m4_04` 照旧）；消费方在建 `Linker` 时绑（`inject` 已保证有提供方）。
5. **代理调用的错误通道**：`GuestCall::call` 把一切失败（提供方没了 / trap / 重入被拒）变成 `Err(String)`
   （消息含提供方插件名），代理方法原样返回给调用方 —— 消费方只拿 `err`，不级联失败（D-M4-26 的类型化侧）。
   重入（A→B→A）由 `InstanceSlot::call` 的借出逻辑挡成 `wasm.stopped`（W-17 的边界同口径）。
6. **`on-timer` 的 handle 约定（评审 major 2：失败模式已写明）**：`callbacks::on-timer(handle: u32)` 的
   `handle` = **本实例内 `after` / `every` 的调用序号**（从 0 起）。WIT 的 `timers::after` 只返回不透明
   `scheduled`（§7.1 不许加参数），所以宿主与 SDK 各记一份同序计数器（宿主 `AdapterCtx.next_timer`、guest
   `NEXT_TIMER`），按同一调用序对齐；`scheduled` resource 的宿主 rep 就是那个 handle，`cancel` / own 句柄
   dtor 按它查回 `TimerPort` 的 job id 并取消。`TimerPort` 的 job id 是 `TimerServicePort` 自己发的 `u64`
   （与 `TimerService` 内部槽号无关）。**这条约定没有校验面（两边各记各的计数器）**：排定时器**必须经
   `Ctx::timer()`**（`after` / `every`）；**直调生成的契约函数**（`cordis::plugin::timers::after` / `every`）
   会让宿主计数器 +1 而 SDK 计数器不动 —— 之后**所有定时器回调静默错投或丢失**（不报错、不 trap，也不会有
   任何一侧发现）。所以直调不是正路（服务绑定函数可以直调，定时器的契约函数不行）；T8 / T10 写用例时别把
   直调当正路。同一措辞写进了 `docs/embedding-contract.md` API-45 与 SDK `Timer` 的文档
   （`guest/cordis-plugin-sdk/src/lib.rs`）。
7. **宿主不认识的 service export / import 在本卡一律拒**（`wasm.interface_missing`，消息指向 T6 的动态桥；口径与失败时机按评审 major 3 写准，见第 9 条）：
   `dynamic_services` 开关只对**表里没有**的服务接口 import 生效（T4 的 `dynamic_service_interfaces_pass_by_default_*`
  用例的默认空绑定表下行为不变）；表里有的类型化接口不受这个开关影响（`validate.rs` 的 ⑤ 分支改了判定条件）。
   `cordis-wasm` 新增 `cordis-plugin-timer` 正常依赖（`TimerServicePort` 用它实现 `TimerPort`；timer 包只依赖
   `cordis-core`，无环；`check-deps.sh` 15 条断言仍全绿）。
8. **故障口径：服务调用 / `on-timer` 的 trap 现状 = 只记日志、provider 不转 `Failed`（评审 major 1 的 ①）**：
   方案 §8.8 写的是「运行期回调 trap → 实例 Failed」，**本卡没接这一条** —— `cordis-wasm` 里服务调用的 trap
   变成那次调用的 `Err(String)`（消费方只拿 `err`、不级联），`on-timer` 的 trap 记一条
   `name=… timer=… code=… message=…` 的 error，**提供方 fiber 不转 `Failed`**；故障落 `Failed` 的路径由
   T8 接 §8.5。**最小防御（评审 major 1 的 ②）**：`fire_timer` 遇非 `wasm.stopped` 的错误（`wasm.trap` /
   `wasm.limit_*`）时把该 handle 从本实例的定时器表摘掉并取消 `TimerPort` 上的调度（`AdapterCtx::cancel_timer`，
   幂等；可在定时器自己的回调里调 —— TimerService 在回调返回后会看表项还在不在，被 dispose 掉就不排下一 tick），
   不再每个周期往一个已经故障的实例里再打进去（`every` 的周期回调 trap 一次之后宿主要自己停掉它）；guest SDK 侧
   `__guest_on_timer` 在调用**之前**就 `take` 表项，trap 走不到「放回」那一步 —— 该 handle 不再留在回调表里
   （同口径，评审 major 1 的 ④）。用例：`w_m4_05_trapped_timer_callback_is_dropped_and_cancelled` 与 SDK 单测
   `trapped_timer_callback_is_not_put_back_in_the_table`（见 §4.13.3）。
9. **不在绑定表的 service import 的口径（评审 major 3，Leader 裁定 (a)：写准口径、不动 `validate`、不提前收紧 T6）**：
   - 表里没有的服务接口 **import**、**无提供方**时：按缺失依赖停在 `Pending`（`fiber.error()` 为 `None`），
     与原生 `inject` 同口径 —— `wasm.interface_missing` 这时候一次都不会出现，这是主路径
     （用例 `service_import_outside_binding_table_stays_pending_without_provider`）；
   - **有提供方但不是绑定表认识的代理**（有人按这个接口全名 `provide_named` 了值）时：激活期预检拒
     `wasm.interface_missing`（消息指向 T6；用例 `unknown_service_export_and_import_are_rejected_as_interface_missing`）；
   - 表里**有**这个类型化接口、内核里同名服务的值却不是该绑定认识的代理 → 激活期反向 downcast 失败
     `wasm.interface_mismatch`（用例 `service_provided_by_non_proxy_value_is_wasm_interface_mismatch`，此前仓库里
     一条都没有）；
   - 表里没有的 service **export**：激活期（`start` 成功后登记服务时）拒 `wasm.interface_missing`；**后果记账
     （评审 minor 6）**：`start` 的副作用已跑过、`wasm:stop` 还没登记所以 guest 的 `stop` **不跑**（回滚跑的是
     `wasm:instance` 与 `start` 里已登记过的 guest 清理）。

#### 4.13.3 评审返工（第 2 轮：3 条 major + 7 条 minor）的固定改动

用例 / 文档都在同一张卡的同一个 PR（第 2 个 commit）；既有断言一条未改（只加用例、加防御、改文档与错误消息措辞）。

| 条目 | 改动落点 | 修前会怎样红 / 怎么自证 |
| --- | --- | --- |
| major 1 ① 故障口径记账 | `docs/test-baseline.md` §4.13.2 第 8 条；`docs/embedding-contract.md` API-44 / API-45 的 trap 现状句；`adapter.rs` 的 `fire_timer` 文档注释 | 文档写明「服务调用 / `on-timer` 的 trap 现状 = 只记日志、provider 不转 `Failed`；§8.8 的 `Failed` 由 T8 接 §8.5」 |
| major 1 ② 最小防御（`fire_timer` 摘表 + 取消调度） | `crates/cordis-wasm/src/adapter.rs` 的 `fire_timer`（非 `wasm.stopped` 的错误 → `adapter.cancel_timer(handle)`）+ `schedule_timer` 改持 `Weak<AdapterCtx>` | 用例 `w_m4_05_trapped_timer_callback_is_dropped_and_cancelled`：`{"trap_every": true}` 的 `timer_guest` 周期回调 trap 一次后 `clock.pending() == 0` / `ledger().pending == 0` / `port.pending() == 0`、再推进 1000ms 只有一条 `timer=0` error。**实测修前会红**：把 `fire_timer` 里那行 `adapter.cancel_timer(handle)` 临时注释掉，单跑这条 → `FAILED`，`assertion left == right failed: handle 摘表 + 调度取消：不再有挂着的周期 … left: 1, right: 0`；恢复后绿 |
| major 1 ④ SDK 侧表项 | `guest/cordis-plugin-sdk/src/lib.rs` 的 `__guest_on_timer`（`take` 在调用前；`once` 跑完调 `bridge().timer_cancel(handle)` 把胶水表里的 `scheduled` 与宿主句柄一并收掉）+ 单测 `tests::trapped_timer_callback_is_not_put_back_in_the_table` | 周期回调 panic 被 `catch_unwind` 抓住后 `TIMERS[0]` 为空、再调 `__guest_on_timer(0)` 只记一条 `on-timer(0)` warn。**准确口径**：a631c4e 的「调用前 `take`」写法本来就满足 trap 后不放回（所以这条在改前也是绿的）—— 本条是**回归守卫**（有人改成「跑完统一放回」时表项还在，断言红）；本轮新增的是 `once` 到点后调 `timer_cancel` 收句柄、trap 后不放回的文档与这条守卫 |
| major 2 handle 计数器约定写明 | `docs/embedding-contract.md` API-45；`docs/test-baseline.md` §4.13.2 第 6 条；`guest/cordis-plugin-sdk/src/lib.rs` `Timer` 的文档；PR 未覆盖项 | 三处都写明：排定时器必须经 `Ctx::timer()`；直调 `cordis::plugin::timers::after` / `every` 会让宿主计数器 +1 而 SDK 计数器不动 → 之后所有定时器回调静默错投或丢失（无校验面）；提醒 T8 / T10 别把直调当正路 |
| major 3 口径写准 + 用例 | `docs/embedding-contract.md` API-44；`docs/test-baseline.md` §4.13.2 第 9 条 + AC5 行；`tests/services.rs` 的 `service_import_outside_binding_table_stays_pending_without_provider` 与 `service_provided_by_non_proxy_value_is_wasm_interface_mismatch` | 无提供方 → `Pending` + `fiber.error() == None`（`wasm.interface_missing` 不出现）；有非代理提供方且表里没有 → `wasm.interface_missing`；表里有但值不是代理 → `wasm.interface_mismatch`（此前没有的用例）。`validate` 未动 |
| minor 1 反引号配对 | `docs/embedding-contract.md` API-45 | 把 `TimerPort` 那一格的加粗与反引号改成配对写法（旧文反引号多了一个，不成对） |
| minor 2 `unsupported` 消息 | `crates/cordis-wasm/src/validate.rs` 的 `unsupported` + `check_dynamic_interface` 文档 + 模块表 ⑤ | 消息改成「violates the service function convention（`result<_, string>`、无 `resource`；typed 与 dynamic 两条路径都要求）」；不再说「走不通动态路径」 |
| minor 3 表单调增长 | `crates/cordis-wasm/src/timer.rs`（`prune_disposed`：`pending()` 与每次 `after` / `every` 清掉已 disposed 的 job）；`guest/cordis-plugin-sdk/src/build.rs`（胶水 `timer_cancel` 把 `Scheduled` 从表里 `take` 掉，drop 触发 own 句柄释放） | `TimerServicePort::pending()` 改成长度 = 未 disposed 条数；单次 `after` 到点 / 卸载之后表项被清 |
| minor 4 句柄计数器顺序 | `crates/cordis-wasm/src/adapter.rs` 的 `schedule_timer` | `next_timer` 加一挪到端口排期成功之后；注释写明端口失败时 guest 已占一号但那次调用会 trap（实例 `Failed`），不会带着错位计数器继续跑 |
| minor 5 T4 账本行 | `docs/test-baseline.md` §4.12.2 第 3 条 | 补「T5 起改指 `events-in`，见 §4.13.1 ①」 |
| minor 6 `register_services` 失败后果 | `crates/cordis-wasm/src/adapter.rs` 的 `register_services` 文档注释 + §4.13.2 第 9 条 | 写明 `start` 副作用已跑、`wasm:stop` 未登记所以 guest `stop` 不跑（回滚跑 `wasm:instance` 与已登记的 guest 清理） |
| minor 7 build 单测位置 | `guest/cordis-plugin-sdk/src/build.rs` 的 `mod tests` 顶部注释 | 写明 8 条 build 单测靠 `pub mod build` 才真会跑；挪成 crate 根 `build.rs` 会变空账 |

### 4.14 M4 / T7 的 Rust 落点（事件双向桥；W-M4-03 / W-06 / W-07 / W-08 / W-09）

M4 的语义对拍编号 W-01–W-17 的缺项由 `scripts/check-wasm-parity-items.sh` 判；本卡落 `w_m4_03_` **一个前缀**（W-06 / W-07 / W-09 三行都只等它）。W-08 的**判定用例**是 `w_m4_11_`（共享集，T10 的）——本卡**不造** `w_m4_11_`，也不占 `w_16_` / `w_17_` 或别的卡的编号；本卡落的是 W-08 的**行为**（`pending_events` 的 FIFO 队列）与它的边界用例（同样挂 `w_m4_03_` 前缀）。用例落点：`crates/cordis-wasm/tests/events.rs`（**13** 条集成用例，跑真组件）、`crates/cordis-wasm/src/event.rs` 的 5 条单测（事件表行 / 载荷双向转换 / plain hook / 绑错分支）、`crates/cordis-wasm/src/contract.rs` 的 1 条新单测（变体歧义）、`guest/cordis-plugin-sdk/src/lib.rs` 的 1 条单测（事件面：激活期订阅、运行期拒、按分支分派、`emit` 走桥）；SDK build 单测仍是 8 条（其中 1 条改名并改准事件面，见 §4.14.1 ②）。`docs/parity.md` 的 W-06 / W-07 / W-09 三行判定列补「（已落）」标记；W-08 的判定列写「行为已落（T7 的 `w_m4_03_` 边界用例）+ 判定用例 W-M4-11（`w_m4_11_`）在 T10」（只动这四行；判定列的 W-M4 编号不动）。

**被测件是真组件**：`guest/event_guest`（`subscribe: [hello/ping]`、`emit: [hello/pong]`、`capabilities: [log, event]`：`start` 里登记 `Ctx::on::<HelloPing>`，可按配置 `reply` / `runtime_subscribe` / `emit_on_start` / `tag` 驱动各条用例）与 `guest/event_listener`（`subscribe: [hello/ping, hello/pong]`、`emit: []`、`capabilities: [log]`：只订阅不发事件，是「另一个 guest 监听者」），按 `--target wasm32-wasip2` 编出来的 wasm；fixture 取 `crates/cordis-wasm/tests/fixtures/{event-guest,event-listener}/`（`scripts/build-guest-fixtures.sh` 重生成；两次构建 sha256 逐字节一致：event_guest `ef7bee6a…`、event_listener `95ceea66…`；体积 event_guest 85650 B / event_listener 85533 B）。**六份既有 fixture 因 SDK 改版同批重生成**（hello 104384 B / fail_configure 77291 B / early_dispose 82175 B / greeter_provider 104773 B / greeter_consumer 104440 B / timer_guest 108609 B；同样可复现）。测试不做运行期文件系统调用（fixture 仍经 `CORDIS_WASM_FIXTURE_PATH` + `include_bytes!` / `include_str!`）。

- 命令与计数：`cargo test -p cordis-wasm`（42 条单测 + **11** 条 `tests/adapter.rs` + **13** 条 `tests/events.rs` + 7 条 `tests/host.rs` + 15 条 `tests/resolver.rs` + 7 条 `tests/services.rs` + 3 条 `tests/timers.rs` + 2 条 doctest = **100** 条全过；另 2 条 doctest 是 `ignore` 的示意块）；**合并 T6 后**（2026-12-22，`origin/feature/cordis-rs-2` = `7231fd3`）：再加 `tests/dynamic.rs` 11 条 → **111 条全过**（42 单测 + 11 adapter + 11 dynamic + 13 events + 7 host + 15 resolver + 7 services + 3 timers + 2 doctest），16 份 `.wasm` 夹具按合并后的 guest SDK 重落、连编两次 sha256 全同（16/16），`bash scripts/check-wasm-parity-items.sh` 缺项 11 → **8**（T7 的 W-06 / W-07 / W-09 与 T6 的 W-15 / W-16 / W-17 并存）；
  `cd guest && cargo test -p cordis-plugin-sdk` → **10** 条全过（8 条 build 单测 + 2 条 `tests`）；
  `cargo test --workspace` exit 0；`cargo fmt --all -- --check` exit 0；`cargo clippy --workspace --all-targets -- -D warnings` exit 0（0 warning）；`cargo doc --workspace --no-deps` exit 0（只剩 T3 / M2 起就有的两条私有链接 warn：`cordis-core` 的 `ConfigOps::resolve_resolved` 与 `cordis-wasm` 的 `engine`）；
  `bash scripts/check-deps.sh` → **PASS 15 / FAIL 0**（本卡不引新依赖；wasmtime 仍只在 `cordis-wasm` 树里）；
  `bash scripts/check-parity-items.sh` → 40 / 38 / 2 / **缺项 0**。
- 缺项门：`bash scripts/check-wasm-parity-items.sh` → 本卡前「缺项 **14**」，本卡后「**缺项 11**」（`PASS W-06 / W-07 / W-09 → w_m4_03_*`；W-08 的判定仍是 T10 的 `w_m4_11_`，另缺 W-01–W-05 / W-10–W-11 / W-13–W-17 的共享集与边界用例）。

| 判定项（卡片 AC） | 用例 / 落点 | 判据 |
| --- | --- | --- |
| AC1 两个方向（AC-03 / W-06 / W-07 / W-09） | `w_m4_03_host_event_reaches_guests_in_registration_order_and_guest_emit_reaches_host_and_another_guest`、`w_m4_03_guest_listeners_are_plain_and_do_not_join_serial_bail_or_waterfall`（`crates/cordis-wasm/tests/events.rs`） | 宿主 `emit(hello/ping 7)` → 两条宿主监听者（注册在前 / 在 guest 之后）与两个 guest 监听者按**注册序**各收到一次：`host ping 7 (first)` → `event-guest: ping 7 [A]` → `host pong reply-7`（A 收到 ping 后 `Ctx::emit::<HelloPong>` 回发）→ `event-listener: pong reply-7 [B]` → `event-guest: replied 7 [A]` → `event-listener: ping 7 [B]` → `host ping 7 (last)`（**同步**：`emit` 返回时全在）；「各收到一条」逐条计数 = 1；卸载 A / B 后再 `emit(8)` 只剩宿主两条（事件 hook 随 LIFO 摘掉，§8.4 第 3 步）。**plain 边界**：`bail` / `serial` 回 `None`、`waterfall` 回终端值 42，三者都**不**把事件送进 guest（3 次派发后 guest 的 ping 记录仍只有 `emit` 那 1 条）；再 `emit` 一次照常送达 → 固定「guest 不参与 `serial` / `bail` / `waterfall` 的返回值协商」（W-07），不是 bug。载荷类型（W-09）：`hello/ping` ↔ `u32`、`hello/pong` ↔ `String` 经 `EventPayload` 双向 |
| AC2 装载前校验（同口径沿用 + 补用例） | `w_m4_03_manifest_and_component_checks_reject_before_load`（`tests/events.rs`）；既有 `subscribe_and_emit_require_the_matching_component_interfaces_and_known_events`（`tests/resolver.rs`，一字未改） | 订阅名不在事件表（`hello/nope`）→ `load` 期 `wasm.interface_missing`（消息含事件名）；事件表为空 → 契约名 `hello/ping` 也拒（消息含 `host event table`）；`subscribe` 非空但组件没导出 `on-events`（hello 组件 + 带 subscribe 的清单）→ 拒（消息含 `cordis:plugin/on-events@0.1.0`）；`emit` 非空但组件没 import `events-in`（hello 组件 + `capabilities: [log, effect, event]`）→ 拒（消息含 `cordis:plugin/events-in@0.1.0`）；两份事件夹具正面对照都能装 + 激活；既有 resolver.rs 那条三条拒绝对照仍绿（本卡未改它） |
| AC3 运行期订阅（不做动态订阅） | `w_m4_03_runtime_subscription_is_rejected_with_a_reactivation_error`（`tests/events.rs`）；SDK 单测 `event_handlers_dispatch_by_variant_and_runtime_subscribe_is_rejected`（`guest/cordis-plugin-sdk/src/lib.rs`） | guest 在事件回调（运行期）里调 `Ctx::on::<HelloPing>` → 返回错误串（`cordis-plugin-sdk: subscribing to <事件名> at runtime is not supported (static subscription only): add it to the manifest subscribe list and reactivate the plugin`，实现里 <事件名> 换成清单写的事件名如 hello/ping），guest 把它写进日志（日志含 `reactivate the plugin` 与 `hello/ping`）；「被受理」的记录 0 条；再 `emit(8)` 原 handler 仍只跑一次（被拒的订阅没进回调表）、每次收到事件都会再被拒一次。SDK 单测同时固定：激活窗口（`__guest_init`）里订阅受理、窗口外（含 `__guest_init` 返回之后）拒、分支不匹配不触发 handler、`Ctx::emit` 走 `Bridge::event_emit` |
| AC4 同实例重入（W-08 / D-M4-04） | `w_m4_03_same_instance_reentry_is_queued_fifo_and_drained_before_the_outermost_bridge_returns`（`tests/events.rs`） | 宿主监听者（hello/pong）在收到 `reply-7` 时回头再发两条 hello/ping（8 → 9），目标 guest 此刻正在 `on-event` 调用里 → 不嵌套、不重入：期望序列 `ping 7 [A]` → `host pong reply-7` → `replied 7 [A]`（ping 7 的 on-event 跑完）→ `ping 8 [A]` → `host pong reply-8` → `replied 8 [A]` → `ping 9 [A]` → `host pong reply-9` → `replied 9 [A]`；**FIFO**（8 在 9 前）+ **最外层桥接返回前 drain**（宿主 `emit(7)` 返回时 8 / 9 都跑完，断言就在返回后）；三条 ping 各投一次 |
| AC5 事件表（§6.4 / §7.1） | `w_m4_03_event_table_binds_the_two_example_events_with_payload_types`、`w_m4_03_guest_emit_errors_are_returned_to_the_guest`（`tests/events.rs`）；`src/event.rs` 的 4 条单测 + doctest | `bind_event!(HELLO_PING: "hello/ping" => "hello-ping": u32)` / `bind_event!(HELLO_PONG: "hello/pong" => "hello-pong": String)`：`contract.event(name).variant` 对得上、`contract.event_by_variant(variant).name` 对得上、未知分支回 `None`、`EventPayload::variant()` 两个分支名对、`u32` ↔ `HelloPing` ↔ `hello-ping` 与 `String` ↔ `HelloPong` ↔ `hello-pong` 互转双射且分支对不上回 `None`；行身份 = name + variant（旧两参 `bind_event!` 行仍可编、可按名字查）；**没带载荷类型的行**：加载前校验只看名字（能过 `load`），订阅时（激活期）拒 `wasm.interface_missing`（消息含 `hello/ping` 与 `payload`，fiber `Failed`），从 guest `emit` 过来时错误串回给 guest（含 `wasm.interface_missing` / 事件名 / `payload`）；变体分支不在事件表（名字在表里、分支对不上）→ guest 拿到「`hello-pong` … `not in the host event table`」。W-M4-03 用例绿 |
| AC6 文档同批与账本 | 本节；`docs/parity.md` 的 W-06–W-09 四行（判定列补「（已落）」，只动这四行）；`docs/embedding-contract.md` 新增 §2.16（API-48 – API-49；合并 T6 后顺延一位，见 v1.15）＋§0 追加一条＋§6 变更记录 v1.14＋标题 / 状态行 v1.14 | W-M4-03 与 W-06–W-09 的用例落点在本节；`parity.md` 四行已落标记；`embedding-contract.md` 只追加、不重排既有条目；缺项门 14 → **11**；用例名只落 `w_m4_03_`（不造 `w_m4_11_` / `w_16_` / `w_17_`） |
| AC7 回归与门禁 | `cargo test --workspace`、`cargo test -p cordis-wasm`、`cd guest && cargo test -p cordis-plugin-sdk`、`bash scripts/check-deps.sh`、`bash scripts/check-parity-items.sh`、`cargo fmt --check` / `clippy` / `doc` | 退出码全 0（`check-deps.sh` PASS 15 / FAIL 0；`check-parity-items.sh` 40 / 38 / 2 / 缺项 0）；既有断言只改 §4.14.1 登记的两处口径（`adapter.rs` 的未绑 import 示例改回「没注入 `TimerPort` 的 `timers`」、SDK build 单测把 `event` / `subscribe` / `emit` 从「不支持报错」改准成「支持」并改名），其余一字未改 |

#### 4.14.1 两处口径变更（T7 落地时由 AC 直接要求；请 Leader / CTO 确认）

**① 「宿主认识但这一次没绑」的最小失败用例第三次改指向：`events-in` → 「没注入 `TimerPort` 的 `timers`」**

- 事实：T4 写 `wasi_calls_trap_and_unbound_host_imports_are_rejected_before_instantiate` 时拿 `timers` 当「宿主认识但没绑」的例子（注释写着「`timers` T5 才绑」）；T5 把 `timers` 真绑上（`TimerPort` + `scheduled` resource）后改指仍然没绑的 `events-in`（「T7 才绑」，§4.13.1 ①）；T7 把四个宿主接口（`logs` / `timers` / `effects` / `events-in`）**全绑上**（`BOUND_HOST_INTERFACES` 从 3 项变 4 项），`events-in` 不再是「没绑」的例子 —— 实测改前那条用例以 `wasm.trap`（绑定存在但 `emit` 的入参类型对不上）失败，而不是 `wasm.interface_missing`。
- 改法（`crates/cordis-wasm/tests/adapter.rs`）：`UNBOUND_COMPONENT` 改回 import `cordis:plugin/timers@0.1.0`、`UNBOUND_MANIFEST` 的 `capabilities` 改回 `[timer]`（`Harness` 的契约没有注入 `TimerPort`，`check_unbound_imports` 里「`timers` 在绑定表里但宿主没注入 `TimerPort`」那条分支把它在 `instantiate` 之前拒成 `wasm.interface_missing`、消息含接口全名）。**断言的性质不变**（未绑的宿主 import 在 `instantiate` 之前被预检拒、消息指出接口全名、不是被 trap stub 兜成「调用才 trap」）；**测试名不变**；文件与行只改了这一处（组件 WAT、清单、注释与消息断言）。
- 受影响的既有用例：只有这一条。

**② guest SDK 的 `event` 能力与 `subscribe` / `emit` 从「不支持（T7 才做）」改成「支持」**

- 事实：T4 起的 `guest/cordis-plugin-sdk/src/build.rs` 把清单里的 `event` 能力与非空 `subscribe` / `emit` 当不支持报错（消息里写「the event bridge lands in T7」）；T7 落地事件双向桥，这三样都要生成对应的 world 与胶水。
- 改法：`validate_inputs` 受理 `event` 能力与 `subscribe` / `emit`；唯一一条组合约束是 **`emit` 非空必须声明 `event` 能力**（发事件要 world import `events-in`，而宿主侧加载前校验要求 import 被 `capabilities` 覆盖；生成期提前报，消息指出缺 `event` 能力与 `hello/pong`）——`subscribe` 非空不要求 `event` 能力（只导出 `on-events`，不 import `events-in`）。world：`event` 能力 → `import events-in;`、`subscribe` 非空 → `export on-events;`；胶水：`event_emit` 桥方法（`cordis::plugin::events_in::emit(&__cordis_event_to_wit(event))`，注意 wit-bindgen 的 `emit` 收入参的**引用**）、`on-events` 的导出实现（`__guest_on_event(__cordis_event_from_wit(payload))`）、WIT `event-payload` ↔ SDK `Event` 的互转。受影响的既有用例：`unsupported_capabilities_and_event_fields_are_rejected` 改名 `unsupported_capabilities_are_rejected_and_event_fields_are_generated`（`timer` 照旧通过、`event` / `subscribe` / `emit` 改成正面断言、`emit` 无 `event` 能力拒、不认识的能力仍拒）；`world_imports_follow_the_capabilities` 与 `glue_only_implements_the_declared_bridge_methods` 各补事件的正向断言（既有断言未改）。
- 同一批：`guest/Cargo.toml` 的 members 加 `event_guest` / `event_listener`；`scripts/build-guest-fixtures.sh` 多落两个插件目录；六份既有 fixture 因 SDK 改版同批重生成（见本节开头）。
- 需要回填的方案措辞：§7.4 的 `Ctx::on` / `Ctx::emit` 签名按实现写明（见 `docs/embedding-contract.md` API-49：`Ctx::on::<E>(handler) -> Result<(), String>`、`Ctx::emit::<E>(payload) -> Result<(), String>`、`Event` / `HostEvent` / `HelloPing` / `HelloPong`；运行期订阅返回错误串而非静默）。

#### 4.14.2 十三处实现口径（方案没写死，本卡定的，请评审看）

1. **事件表行的身份 = 事件名 + 变体分支**（`HostEvent` 的 `PartialEq` / `Eq` / `Hash` 手写只比 `name` / `variant`；载荷转换是一对 fn 指针、不进身份）。为什么：函数指针的相等比较不稳（`unpredictable_function_pointer_comparisons`，clippy `-D warnings` 会红），而且同名同分支本来就是同一行（`ContractBuilder` 同名后者覆盖）。`bind_event!` 两参写法（`HostEvent::new`）保留可编、可按名字查（T3 / T4 / T5 的既有断言照过），但那一行**没接桥**：订阅（激活期）/ guest `emit` 时以 `wasm.interface_missing` 拒，消息指出该用带载荷类型的写法（`bind_event!(NAME: "事件名" => "分支名": 载荷类型)` / `HostEvent::bind::<T>`）；不静默丢事件。载荷类型 → 变体分支是 1:1 的（`HostPayload::VARIANT`，见第 12 条）。
2. **类型接口 `cordis:plugin/event-types@0.1.0` 在加载前校验与激活前预检里放行**（`EVENT_TYPES_INTERFACE` 常量，crate 根导出）：只要组件 import / export 了 `events-in` / `on-events`，类型要跨接口共享，wit-bindgen 就会让组件顺带 import 它（实测 `event_guest` / `event_listener` 的组件 import 里都有它）；它是 §7.1 的 `event-payload` 变体所在接口，**没有函数、不是能力接口**——不要求清单 `capabilities` 声明、不绑进 `Linker`（wasmtime 对「只导出类型的实例 import」在 `matching::instance` 里跳过 `TypeDef::Interface` 导出，`Linker` 里没有它也过）。`HOST_INTERFACES` 仍是四行（`host_interface_table_is_built_in` 断言 4 照旧）。
3. **hook 的注册时机与卸载顺序**：`register_event_hooks` 在 `start` 成功、`register_services` 之后、`wasm:stop` 之前 —— 卸载 LIFO 是 `wasm:stop`（停实例）→ 事件 hook（内核摘 hook，§8.4 第 3 步）→ 服务下线（第 4 步）→ guest 清理（第 5 步）→ 丢 `Store`（第 6 步）。每条 hook 经 `ctx.on`（label `event:<事件名>`，hook 归 fiber）；返回的 `Disposer` 直接丢掉（不提前摘，卸载由内核 LIFO 做）。`subscribe` 为空的插件（hello）effect 序列不变 → `w_m4_04` 照旧。
4. **同实例重入的 FIFO 队列（W-08 / D-M4-04）**：`InstanceSlot` 加 `pending_events: VecDeque<EventPayload>` 与 `draining: Cell<bool>`。事件 hook 调 `deliver_event`：`Store` 已借出而实例还在（= 正在 guest 调用里）→ `push_back` + 立即 `Ok(())`（受理了，不嵌套）；否则直接 `call_event`（`on-events::on-event`）。`InstanceSlot::call` 收尾：先把这次调用期间挂起的清理回调（`effects::dispose` 那条路）按既有口径（逆序）跑完，再在 **`draining` 为假**（最外层调用）时调 `drain_pending_events` 按 **FIFO** 逐条投递到队列空（每条投递又是一次 `call`，`draining` 为真所以不重入这条循环；一条投递期间新排进来的事件也在同一个循环里按到达顺序接着投）。`wasm.stopped` 静默丢（队列里剩下的投递已经是给停掉的实例的）；其它错误记一条 `name=… event=on-event code=… message=…` 的 error 并继续投后面的（与清理回调「记错并继续」同口径）。`drop_store` 清空队列。**上限（评审 major 2）**：`MAX_EVENT_DRAIN = 64`（crate 根导出）既是「一次最外层 drain 最多投几条排队事件」（那一条直接投递的不算），也是「待投队列最长几条」：队列满时新事件丢弃 + 记一条 `queue_limit=64` 的 error（不把持续自发的 guest 算成一次 emit 失败）；一次 drain 投满 64 条后队列里还有剩余的，整批丢弃 + 记一条 `drain_limit=64 dropped=N` 的 error + 停止 drain。**guest 自触发的事件环（没有上限时）不终止**——每次投递都 `reset_budgets` 重设 fuel（§5.3「预算按一次调用算」），limiter 也抓不到；方案没有这条的判定码，本卡只把它变成有限的不新增错误码，**上限值与错误码口径待 T8（限额触发）/ T10（账本）定**。用例 `w_m4_03_event_drain_stops_at_the_limit_and_drops_the_rest`（修前不返回，见 §4.14.3；起止 ping 值按 `7 + MAX_EVENT_DRAIN` 算，常量改口径不脱节）与队列满那条路径的用例 `w_m4_03_event_queue_full_drops_new_events_with_one_error`（宿主监听者一次回发 `MAX_EVENT_DRAIN + 1` 条 `hello/ping`：前 64 条排队、第 65 条丢弃并**只记一条** `queue_limit=64` 的 error，宿主 `emit` 返回 `Ok`，guest 收到 1 + 64 条 ping、被丢的那条没进 guest）。
5. **只支持 plain 监听（W-07 的边界）**：guest 的 hook 是 `Hook::plain`，不参与 `serial` / `bail` / `waterfall` 的返回值协商——那三种派发按形态筛 hook（`select` 比 `HookForm`），这条 plain hook 被跳过并记一条 `lifecycle.event_signature_mismatch` 告警，事件不会送进 guest；`emit` 才是 guest 的入口。用例 `w_m4_03_guest_listeners_are_plain_and_do_not_join_serial_bail_or_waterfall` 把这条边界固定住（别把它当 bug）。
6. **失败时机（与 `register_services` 同一口径）**：事件表配错（行没带载荷类型 / 名字不在表里）在 `start` 成功后、`register_event_hooks` 里拒 → `apply` 失败、fiber `Failed`、账本 `Failed`；这时 `start` 的副作用已跑过、`wasm:stop` 还没登记所以 guest 的 `stop` **不跑**（回滚跑 `wasm:instance` 与 `start` 里已登记的 guest 清理）。**加载前校验只看名字**（②），不看载荷转换：旧两参 `bind_event!` 行能过 `load`，在激活期才拒（用例 `w_m4_03_event_table_binds_the_two_example_events_with_payload_types` 固定）。
7. **运行期回调 trap 的现状**（同 T5 的 `on-timer` / 服务调用口径）：`on-event` 的 trap 经 `EmitError` 回给派发方（宿主 `emit` 的 `Err`；从 guest 的 `events-in::emit` 进来时聚成字符串回给 guest），**实例 fiber 不转 `Failed`**（§8.8 的「运行期回调 trap → Failed」由 T8 接 §8.5）。drain 路径上的 trap 只记一条 `name=… event=on-event code=… message=…` 的 error 并继续。
8. **运行期订阅的错误串与激活窗口（SDK）**：`Ctx::on` 返回 `Result<(), String>`；激活窗口 = `init` / `configure` / `start` 各开一层（`ActivationGuard` 深度计数，panic 也 −1，离开即关），窗口为 0 时返回 `Err("cordis-plugin-sdk: subscribing to <事件名> at runtime is not supported (static subscription only): add it to the manifest subscribe list and reactivate the plugin")`（实现里 <事件名> 是清单写的事件名，如 hello/ping）（不 panic、不静默丢）；`stop` 与事件 / 定时器 / 清理回调里调都被拒。回调表 `EVENT_HANDLERS` 存 `Rc<dyn Fn(&Event)>`，`__guest_on_event` 调用期间不持表借用（回调里可以再发事件 / 打日志 / 改表）；分支不匹配不触发；没注册回调时静默。
9. **guest → 宿主的方向**：`events-in::emit(payload)` 的宿主闭包：取 `adapter.contract.event_by_variant(payload.variant())` → 解成宿主载荷 → `ctx.emit(Event<T>, value, EventScope::Unfiltered)`（W-07 的「形态替换」：无协商、无过滤）。错误一律是 `Err(String)`：事件表没有这一行（消息含变体名与「`bind_event!` 要带载荷类型」）/ 行的载荷类型与分支对不上（宿主把事件表配错了）/ 某个监听者 trap 的 `EmitError`（`<code>: <message>` 聚合串）；`func_wrap` 本身出错（不在激活实例里 / 类型对不上）才走 trap 通道。**变体歧义（评审 minor 1）**：`Contract::event_by_variant` 只在**唯一**绑定时回 `Some`（两行及以上绑同一分支回 `None`，不再静默取字典序第一行）；`Contract::events_for_variant(variant) -> Vec<HostEvent>` 给全部候选（按事件名字典序）；`events-in::emit` 分三档：0 行 → `wasm.interface_missing`（不在事件表）、1 行 → 正常派发、>1 行 → 歧义错误串（列出候选事件名，`each event-payload branch must be bound by exactly one row`；前缀 `internal: ` 由 `ErrorCode::Internal.as_str()` 拼出、不写字面量 —— 复审 minor 3）。注意：两张行绑同一分支的表在正常 `load` 路径上已被 ①′ 拒（见第 12 条），这条歧义串只在绕过校验的入口（`WasmHost::factory`）可达（`w_m4_03_ambiguous_variant_in_event_table_is_reported_to_the_guest` 走的就是 factory）。
10. **SDK 事件面与 build 助手的形状**：`Event { HelloPing(u32), HelloPong(String) }` + `HostEvent` trait（`const NAME` / `type Payload` / `from_event` / `to_event`）+ 标记类型 `HelloPing` / `HelloPong`（`Ctx::on::<HelloPing>(|v: u32| …)` / `Ctx::emit::<HelloPong>("…".into())`）；`Bridge::event_emit` 默认实现 = 缺 `event` 能力时明确 panic（→ 宿主 `wasm.trap`，与既有能力缺口的报错口径一致）。build 助手：`event` 能力 → `import events-in;` + 胶水 `event_emit`；`subscribe` 非空 → `export on-events;` + 导出胶水；WIT ↔ SDK 的互转函数（`__cordis_event_to_wit` / `__cordis_event_from_wit`）按契约的两个分支写死在胶水模板里（`hello-ping` / `hello-pong`，与 `crates/cordis-wasm/wit/cordis-plugin.wit` 同源；新增事件时这两处 + 宿主 `EventPayload` + `HostPayload` 一起改）。wit-bindgen 生成的 `events_in::emit` 收入参的**引用**（`emit(&payload)`）。
11. **新 fixture 与重生成**：`guest/event_guest` / `guest/event_listener` 只依赖 `cordis-plugin-sdk`（配置用 `Config::raw()` 的朴素字符串读法，不引 `serde`）；`guest/.gitignore` 不改（组件只以 fixture 形态进仓库）；`scripts/build-guest-fixtures.sh` 多落两个目录，六份既有 fixture 同批重生成（见本节开头）。
12. **载荷类型 → 变体分支是 1:1（评审 major 1）**：`HostPayload` 加 `const VARIANT: &'static str`（`u32` → `hello-ping`、`String` → `hello-pong`）；`HostEvent::bind::<T>` 把 `Some(T::VARIANT)` 存进行里（`payload_variant`），`new` 造的行没有载荷类型（`None`）；**整张事件表**在加载前校验 ①′ 逐行查「行声明的 `variant` == 载荷类型的 `VARIANT`」，错配 → `wasm.interface_missing`（消息给事件名、声明的分支、载荷类型实际编出的分支），**不看清单引用没引用那一行**（宿主把表配错就该响）；绕过校验的入口（`WasmHost::factory`）在挂 hook（`subscribe_hook`）与 guest emit（`emit_host`）也当场拒（同一个码与同一个消息形状）。**整表变体唯一（复审 minor 1）**：①′ 还对每行再查 `contract.events_for_variant(event.variant).len() == 1` —— 两行**各自自洽**却绑同一分支时，guest → 宿主会被 emit 那一刻的歧义串拦住，但宿主 → guest 仍会静默把那个分支投进 guest（两行挂的 hook 接的是同一个 `Event<T>`），所以加载前就拒 `wasm.interface_missing`（消息列出绑这个分支的所有事件名与分支名）；用例 `w_m4_03_duplicate_variant_rows_are_rejected_before_load`。为什么不在 `bind::<T>` 里 `const` 断言：`const` 里比 `&str` 没有可读消息、也没法写「把 u32 绑到别的分支 → 拒」这种会跑的用例；装载前 + 桥入口各拦一次一样是「响」的，还能断言两个分支名。**扩展口径（五处，缺一处就有校验拦住）**：契约 `event-payload` 加分支 + 新载荷类型 `impl HostPayload`（含 `VARIANT`）+ 事件表一行（`bind_event!`）+ guest 胶水两处（`__cordis_event_to_wit` / `__cordis_event_from_wit`）+ 重编宿主与 guest（模块文档 `src/event.rs` 同口径）。
13. **清单 `subscribe` / `emit` 去重（评审 minor 2）**：加载前校验 ②′ 对两个字段逐项查重复 → `wasm.manifest`（消息给字段名、事件名、`more than once`）；`register_event_hooks` 里再防御性去重一次（绕过校验的入口也不会挂两条 hook、guest 的 `on-event` 只调一次）。

#### 4.14.3 评审返工（第 2 轮：2 major + 4 minor）的固定改动

用例 / 文档 / 源码都在同一张卡的同一个 PR（第 2 个 commit）；既有断言一条未改（只加用例、加校验、改文档）。夹具本轮**未重生成**（guest SDK 的非测试代码未改，8 份 wasm 与 78b6da7 逐字节一致）。

| 条目 | 改动落点 | 修前会怎样红 / 怎么自证 |
| --- | --- | --- |
| major 1 载荷类型 → 变体全局映射静默错投 | `src/event.rs`（`HostPayload::VARIANT` + `payload_variant` + `misbound_branch` / `misbound_error` + `subscribe_hook` / `emit_host` 的检查 + 模块文档的扩展口径）、`src/validate.rs` ①′（整表逐行查）、`tests/events.rs` 的 `w_m4_03_misbound_event_table_row_is_rejected_before_load`、`src/event.rs` 单测 `a_payload_type_bound_to_a_foreign_variant_is_rejected_not_silently_delivered` | 修前：`bind_event!(ZAP: "hello/zap" => "hello-zap": u32)` 能编过、`load` 成功、`subscribe_hook` 成功，`u32::encode` 永远回 `EventPayload::HelloPing`（宿主 → guest 静默投到 `hello-ping`）。**实测修前会红**：把 validate ①′ 的 `misbound_branch()` 过滤成 `None`（等于没有这道校验）→ `cargo test -p cordis-wasm --test events w_m4_03_misbound` → `FAILED`（`expect_err("事件表里有绑错分支的行要拒") ` 拿到 `Ok`）；恢复后绿 |
| major 2 drain 环不终止、无上限 | `src/adapter.rs`（`MAX_EVENT_DRAIN = 64` + `drain_pending_events` 的投递上限 + `deliver_event` 的队列上限 + 注释）、`src/lib.rs` 导出、`docs/embedding-contract.md` API-48、本节 §4.14.2 ④、`tests/events.rs` 的 `w_m4_03_event_drain_stops_at_the_limit_and_drops_the_rest` | 修前：`event_guest`（`reply: true`）+ 无条件回发 `hello/ping` 的宿主 `hello/pong` 监听者 → 环不终止（每次投递 `reset_budgets` 重设 fuel，limiter 抓不到），用例**不返回**。**实测修前会红**：把 `if delivered >= MAX_EVENT_DRAIN` 改成 `if delivered >= usize::MAX`（等于没有上限）→ `timeout 25 cargo test -p cordis-wasm --test events w_m4_03_event_drain_stops` → `TEST_EXIT=124`（25s 到点被杀，一条断言都没跑到）；恢复后绿（1 + 64 条 ping、一条 `drain_limit=64 dropped=1` 的 error、ping 72 不投递） |
| minor 1 两行绑同一变体静默取字典序第一 | `src/contract.rs`（`event_by_variant` 只在唯一绑定时回 `Some` + `events_for_variant`）、`src/adapter.rs` 的 `events-in::emit` 三档（0 / 1 / >1 行）、`tests/events.rs` 的 `w_m4_03_ambiguous_variant_in_event_table_is_reported_to_the_guest`、`src/contract.rs` 单测 `duplicate_variants_are_not_silently_resolved` | 修前：`event_by_variant("hello-pong")` 回字典序第一行 `hello/pong`，事件被悄悄派给那一行；guest 的 `emit` 照常回 `Ok(())`。**实测修前会红**：把 `event_by_variant` 改回 `.values().find(...)` → 两条用例都 `FAILED`；恢复后绿（`event_by_variant` 回 `None`、`events_for_variant` 回两行、guest 拿到 `internal: … ambiguous …` 错误串） |
| minor 2 `subscribe` 重复项挂两条 hook | `src/validate.rs` ②′（`wasm.manifest`，重复项拒）、`src/adapter.rs` 的 `register_event_hooks` 防御性去重、`tests/events.rs` 的 `w_m4_03_duplicate_manifest_events_are_rejected_as_manifest_error` | 修前：`subscribe: [hello/ping, hello/ping]` 过 `load`、挂两条 hook、guest 的 `on-event` 被调两次。**实测修前会红**：把 validate ②′ 的 `seen.contains` 判成 `false`（等于没有这道校验）→ `cargo test -p cordis-wasm --test events w_m4_03_duplicate` → `FAILED`（`expect_err` 拿到 `Ok`）；恢复后绿（`wasm.manifest` + `more than once`；`emit` 的重复项同样拒） |
| minor 3 W-08 的「已落」与门禁缺项并存 | `docs/parity.md` W-08 行的判定列改成不含糊的措辞（「行为已落（本卡 `w_m4_03_` 边界用例）；判定用例 `W-M4-11`（`w_m4_11_`）在 T10（共享集不含嵌套断言）」；W-06 / W-07 / W-09 三行不动） | 文字改动；`check-wasm-parity-items.sh` 仍从判定列抽到 `W-M4-11`（缺项仍是 11，不因措辞变化改口径） |
| minor 4 API-48 缺「注册序、不按宿主 / guest 分组」 | `docs/embedding-contract.md` API-48 加一句「同一次派发里宿主监听者与 guest 监听者按**注册序**跑、不按宿主 / guest 分组（W-06 的判据，用例 `w_m4_03_host_event_reaches_guests_in_registration_order_…`）」 | 文字改动（契约本体补足 W-06 的判据） |

#### 4.14.4 复审 comment（第 2 轮复审的 4 条 minor，无 major）的收口

同一个 PR 的第 3 个 commit（a0f5c40 之上）；既有断言一条未改（只加用例、加校验、改文档），夹具未重生成（guest SDK 未改，8 份 wasm 逐字节一致）。用例计数：`tests/events.rs` 11 → **13**（+2），`cargo test -p cordis-wasm` 98 → **100**。

| 条目 | 改动落点 | 修前会怎样红 / 怎么自证 |
| --- | --- | --- |
| minor 1 两行自洽绑同一变体 → 宿主 → guest 静默投到同一分支 | `src/validate.rs` ①′（每行再查 `events_for_variant(event.variant).len() == 1`，不唯一拒 `wasm.interface_missing`，消息列事件名与分支名）+ 模块文档 ①′；`tests/events.rs` 的 `w_m4_03_duplicate_variant_rows_are_rejected_before_load`；既有 `w_m4_03_ambiguous_variant_in_event_table_is_reported_to_the_guest` 改成「走 `load` 被 ①′ 拒 + 走 `WasmHost::factory` 仍能看到歧义错误串」 | 修前：`hello/pong`（String）与 `hello/pong2`（String）两行各自自洽、绑同一个 `hello-pong` → `load` 成功，宿主 → guest 把 `hello-pong` 静默投进 guest。**实测修前会红**：把 ①′ 的 `same_variant.len() > 1` 判成假（等于没有唯一性校验）→ `cargo test -p cordis-wasm --test events w_m4_03_duplicate_variant_rows` → `FAILED`（`expect_err` 拿到 `Ok`）；恢复后绿 |
| minor 2 `queue_limit` 路径无用例 + drain 用例硬编码 | `tests/events.rs` 新增 `w_m4_03_event_queue_full_drops_new_events_with_one_error`（宿主监听者一次回发 `MAX_EVENT_DRAIN + 1` 条：只记一条 `queue_limit=64` error、guest 收到 1 + 64 条、`emit` 返回 `Ok`、无 `drain_limit` / `emit failed`）；`w_m4_03_event_drain_stops_…` 的 `ping 71` / `ping 72` 改成 `7 + MAX_EVENT_DRAIN` / `+ 1` 计算 | 用例新增；`grep queue_limit tests/` 由 0 命中变成有断言；常量改口径时 drain 用例不再脱节 |
| minor 3 `"internal:"` 字面量 | `src/adapter.rs` 的 `events-in::emit` 歧义串改成 `format!("{}: plugin …", ErrorCode::Internal.as_str(), …)`；`docs/test-baseline.md` §4.14.2 ⑨ 点明前缀来自 `ErrorCode::Internal`；`w_m4_03_ambiguous_variant_in_event_table_is_reported_to_the_guest` 断言 `internal: ` 前缀 | 与仓库别处同一拼法（`format!("{}: {}", error.code.as_str(), …)`）；不再有裸字面量 |
| minor 4 §4.14 开头的「四行补（已落）」与 W-08 新措辞不一致 | `docs/test-baseline.md` §4.14 开头改成「W-06 / W-07 / W-09 三行补（已落）；W-08 的判定列写『行为已落 + 判定用例在 T10』」 | 文字改动，与 `docs/parity.md` 的 W-08 行一致 |

### 4.15 M4 / T6 的 Rust 落点（动态服务桥；W-M4-13 与 W-15 / W-16 / W-17）

**范围**：宿主**不认识**的服务接口走方案 §8.2 的第二条路径（动态桥）：组件 export 的接口不在宿主绑定表 →
`ctx.provide_named(接口全名, WasmService 句柄)`；组件 import 的接口不在表里 → 激活期拿两边组件自带的类型做
**结构比对**（不一致 `wasm.interface_mismatch`，消息给接口全名与两边类型摘要）→ 一致就为 import 的每个函数建
`LinkerInstance::func_new` 转发、`Func::call(&[Val])` 把 `Val` 转给提供方的 export；provider trap 在桥接层
接住 → consumer 那次调用得到 `err`（消息带提供方名、不级联）；同步回调链 A→B→A 返回 `err`；动态接口统一
`result<_, string>`（含 resource / 返回不是 result → 加载前 `wasm.interface_unsupported`）；
`WasmConfig.dynamic_services` 默认开、关掉退回「宿主认识所有服务接口」。`WasmService::call` 在进 guest **之前**
按提供方 export 的函数签名校 `Val` 形状（错形状回 `Err`、不落 `Failed`、不投毒 `Store`）。`cordis-core` /
`cordis-loader` / 五个插件包的可观察面与既有断言一字未改；`docs/parity.md` 只动 W-15–W-17 三行的判定列
（补「已落」标记）。**评审 minor 1 / 2 / 9 的行为修正**见本节与 §4.15.1 第 3、4、6 条。

- 实现落点：`crates/cordis-wasm/src/dynamic.rs`（新：`WasmService` / `interface_functions` /
  `validate_params` / `validate_val` / `describe_val`（进 guest 前的 `Val` 形状校验，评审 minor 1）/
  `compare_interface_types` / `summarize_interface` / `describe_type` / `write_error_result`）、
  `src/adapter.rs`（`bind_service_imports` 的两条路径 + 句柄接口名核对（评审 minor 9）、
  `bind_dynamic_import_functions`（`func_new`）、`register_services` 的 `provide_named`、
  `InstanceSlot::call_dynamic` / `mark_failed` / `SlotPhase::Failed`（`Failed` 单独一档错误文案，评审
  minor 2）、`check_unbound_imports` 的 `dynamic_services`）、`src/engine.rs`（`HostState::dynamic_service`）、
  `src/lib.rs`（`WasmService` 与 `Val` 加性导出）。**没有新依赖**（根 `Cargo.toml` / `Cargo.lock` 一字未改；
  wasmtime 仍是 T3 的 `=52.0.0` + 同一 feature 表）。
- guest 夹具（`guest/` 独立 workspace，全部只依赖 `cordis-plugin-sdk`）：`dyn_definition`（定义包 A：只带
  `guest/wit/dynamic.wit` 的包正文）、`dyn_provider`（实现包 B：export `counter`；配置 `{"trap":true}` 时
  `bump` trap）、`dyn_consumer`（消费包 C：import `counter`，`start` 调 `bump(1)` / `bump(2)` / `calls()`，
  结果（ok / err）写日志、不因 err 失败）、`dyn_provider_alt` / `dyn_consumer_alt`（用
  `guest/wit/dynamic-changed.wit` 改了签名：`bump` 参数 `u32` → `u64`）、`dyn_alpha`（W-17 的 A：export
  `alpha` / import `counter`）、`dyn_value_provider` / `dyn_value_consumer`（评审 minor 6 的**复合 `Val`** 夹具：
  `guest/wit/dynamic-value.wit` 的 `shapes` 接口——`sum`（`list<point>` → `record point`）与 `describe`
  （`list<point>` + `variant mark` + `option<string>` → `tuple<u32, string>`））。fixture 落
  `crates/cordis-wasm/tests/fixtures/{dyn-definition,dyn-provider,dyn-consumer,dyn-provider-alt,dyn-consumer-alt,dyn-alpha,dyn-value-provider,dyn-value-consumer}/`；
  `scripts/build-guest-fixtures.sh` 同步（新增 8 个目录的拷贝）。**可复现**：容器内 `CARGO_TARGET_DIR=/target/guest
  CARGO_INCREMENTAL=0 bash scripts/build-guest-fixtures.sh` 连跑两遍，14 份 `.wasm` 的 sha256 全同（14/14）。
- 命令与结果（2026-12-22，容器 `dsh-cordis-rs-dev`，`CARGO_TARGET_DIR=/target`、`CARGO_INCREMENTAL=0`）：
  - `cargo test -p cordis-wasm` exit 0：36 单测 + 11 `tests/adapter.rs` + 7 `tests/host.rs` + 15
    `tests/resolver.rs` + 7 `tests/services.rs` + 3 `tests/timers.rs` + **11** `tests/dynamic.rs` + 2 doctest
    = **92** 条全过（**合并 T7 后**：再加 `tests/events.rs` 13 条、单测 42 条 → **111** 条全过，见 §4.14；缺项门 11 → **8**）；
  - `cargo test --workspace` exit 0；`cd guest && cargo test -p cordis-plugin-sdk` exit 0（9 条）；
  - `bash scripts/check-deps.sh` exit 0（PASS 15 / FAIL 0；没有新依赖）；
  - `bash scripts/check-parity-items.sh` exit 0（40 条编号 / 38 条有具名用例 / 2 条豁免 / 缺项 0）；
  - `bash scripts/check-wasm-parity-items.sh`：**本卡前「缺项 14」→ 本卡后「缺项 11」**（PASS W-15 →
    `w_m4_13_*`、PASS W-16 → `w_16_*`、PASS W-17 → `w_17_*`；W-04 / W-05 仍缺 T10 的 `w_m4_11_` /
    `w_m4_07_` 共享集用例，故整个门禁仍红 —— 符合 T6 的预期，缺项 0 归 T10）；
  - `cargo fmt --all -- --check` exit 0；`cargo clippy --workspace --all-targets -- -D warnings` exit 0；
    `cargo doc --workspace --no-deps` exit 0。

| 判定项（卡片 AC） | 用例 / 落点 | 判据 |
| --- | --- | --- |
| AC1 动态桥端到端（W-M4-13 / W-15） | `w_m4_13_dynamic_bridge_connects_plugin_defined_interface_without_host_binding`、`w_m4_13_dynamic_service_dependencies_converge_on_provider_unload`、`w_m4_13_dynamic_import_provided_by_a_non_handle_value_is_mismatch`（`crates/cordis-wasm/tests/dynamic.rs`） | 宿主绑定表**空**（`Contract::service_bindings().count() == 0`、`service_binding(COUNTER) == None`）；A（`dyn-definition`）定义接口包并 `Active`；B（`dyn-provider`）export 的 `counter` 不在表里 → `ctx.provide_named(接口全名, WasmService)` 登记（内核里 `root.service(COUNTER)` 能 downcast 到 `WasmService`、`plugin() == "dyn-provider"`）；C（`dyn-consumer`）import 的接口不在表里 → 激活期类型比对通过 → `func_new` 转发：日志 `consumer bump1=ok 1` / `bump2=ok 3` / `calls=ok 2`（返回值与调用计数）、提供方 `bump #1 steps=1 total=1` / `#2 steps=2 total=3` / `calls -> 2`；宿主直接拿动态句柄按 `Val` 再调 `bump(1)` → 累计 4；同名再 provide 撞 `lifecycle.service_conflict`（消息含接口全名）且第一个提供方不受影响；依赖面：C 先装 → `Pending`（`inject().names() == [接口全名]`）、B 就绪自动激活、卸 B → 收敛回 `Pending` + 服务退表、重搭 B → 重激活（新实例计数归零）。绑定日志 `iface=… provider=dyn-provider consumer=dyn-consumer ok=true` 一条。值不是动态句柄（`provide_named` 塞 `u32`）→ 激活期反向 downcast 失败 `wasm.interface_mismatch` |
| AC2 类型比对（W-15） | `w_m4_13_dynamic_interface_type_mismatch_is_wasm_interface_mismatch_and_old_instances_stay`、`w_m4_13_changed_provider_signature_breaks_the_unmodified_consumer` | 用改了签名的接口包（`bump` 参数 `u32` → `u64`）编出的 C′ 对上一个没改的 B → C′ 装不上、`fiber.error().code == wasm.interface_mismatch`、消息含接口全名 + 提供方插件名 + 两边类型摘要（`func(steps: u32) -> result<u32, string>` 与 `func(steps: u64) -> result<u32, string>`）+ 失配说明；**旧实例不动**：B 与 C 仍 `Active`、B 的 `bump #` 日志条数不变、C′ 的 `phase start` 没打、旧实例再调 `bump(1)` → 4；反向（换改了签名的提供方 B′：`dyn-provider-alt`，`bump(u64)`）：原消费方 C（`bump(u32)`）同样 `wasm.interface_mismatch`，B′ 自己仍 `Active` |
| AC3 不可表达边界（W-16 + W-17） | `w_16_dynamic_service_interface_violations_are_unsupported_before_load`、`w_17_synchronous_callback_chain_a_b_a_returns_err_and_does_not_cascade` | W-16：含 `(type (sub resource))` 的接口与返回不是 `result<_, string>`（`(result u32)`）的接口，宿主绑定表为空时在 **`resolver.load`（加载前）** 就拒成 `wasm.interface_unsupported`，消息含接口全名与触发点（`scheduled` / `greet`），`host.registry().count() == 0`（没 spawn 任何实例）；W-17：宿主调 A（`dyn-alpha`）的 `ping` → 动态桥进 B（`dyn-provider`）的 `bump` → B 的日志回调（测试 sink）同步再调 A 的 `ping`（A→B→A）→ 内层拿到 `Err(String)`（含 `reentrant`、`dyn-alpha`、接口全名、`ping`）、外层照常返回 `alpha ping total=1`；A / B 仍 `Active`、账本 `traps == 0`（重入是拒绝不是 trap）、提供方的 `bump #1` 照常跑完、A 的 `alpha ping done` 一条；再调一次照常成功（累计 2，不投毒、不级联） |
| AC4 provider 陷阱隔离 | `w_m4_13_dynamic_provider_trap_becomes_err_and_provider_fails_in_the_ledger` | B 配 `{"trap": true}` 在 `bump` 里 panic → C 那次调用拿到 `err`（日志 `consumer bump1=err wasm.trap: plugin `dyn-provider` at `bump`: …`，含提供方名与 `wasm.trap`）、之后两次调用仍是 `err`（`bump2=err` / `calls=err` 含 `dyn-provider` 与 `failed earlier`、三次都无 `=ok`）、B 的**实例账本**落 `InstancePhase::Failed`（`error.code == wasm.trap`、`traps == 1`、一条 `name=dyn-provider instance=… code=wasm.trap call=bump message=…` 故障日志，只此一条）、C 仍 `Active`（账本与 fiber 都是）；宿主再调动态句柄仍是 `err`failed earlier``、`traps` 不涨（不级联、不重复 trap）。**提供方 fiber 保持 `Active`**（沿用 §4.13.2 第 8 条：fiber 级 `Failed` 走 §8.5 的 `restart` + `apply`，归 T8；见 §4.15.1 第 3 条） |
| AC5 回退开关 | `w_m4_13_dynamic_services_off_falls_back_to_host_knows_all_service_interfaces` | `WasmConfig::default().dynamic_services == true`（默认值不改）；`dynamic_services: false` 时同一批插件装不上：C 在**加载前**（`validate` ⑤）拒 `wasm.interface_missing`（消息含接口全名与 `dynamic_services`）；B 的 `resolve` 能过（只查 import）、激活期登记服务时拒 `wasm.interface_missing`（同样带接口全名与 `dynamic_services`），且 `root.service(COUNTER)` 为 `None`（不留半条登记）。用默认开关跑这套插件的 `w_m4_13_*` 在关掉时按预期红（这就是开关的作用） |
| AC6 文档同批与账本 | 本节；`docs/embedding-contract.md` §2.15（API-47）与 §0 / §6；`docs/parity.md` 的 W-15–W-17 | W-M4-13 与 W-15 / W-16 / W-17 的用例落点在本节；`embedding-contract` 追加 `dynamic_services` 与动态桥一行（API-47；旧 API-35 行的 `dynamic_services` 句只挂指针）；`parity.md` 只动 W-15–W-17 三行的判定列（补「已落」）；`bash scripts/check-wasm-parity-items.sh` 缺项 **14 → 11**（W-15 / W-16 / W-17 三行被满足）；用例名只落 `w_m4_13_` / `w_16_` / `w_17_` |
| 评审补充（minor 1 / 6） | `w_m4_13_dynamic_handle_wrong_val_shape_is_err_without_failing_provider`、`w_m4_13_dynamic_bridge_carries_composite_values`（`crates/cordis-wasm/tests/dynamic.rs`） | **minor 1**：宿主传错 `Val` 形状（`bump` 参数给 `Val::String`）→ 进 guest **之前**按提供方 export 的签名校掉、这次调用 `Err`（消息含 `dyn-provider` 与「期望 `u32`、实得 string」），提供方账本仍 `Active`、`traps == 0`、不打 `call=bump` 故障日志、之后正确的 `bump(2)` 照常调通（`bump #1 steps=2 total=2`）。改前会红：`call_dynamic` 按 `error.code == wasm.trap` 判 `mark_failed`，账本变 `Failed` / `traps == 1` / 再调回 `failed earlier`（且那次 `Func::call` 把提供方 `Store` 置毒）。**minor 6**：`dyn-value-provider` + `dyn-value-consumer` 过 `shapes` 接口——消费方日志 `value sum=ok (4, 6)` / `value describe=ok 10 l:text(t)` / `value describe2=ok 10 none:number(7)`，提供方入参日志 `sum -> (4, 6)` / `describe -> (10, l:text(t))` / `describe -> (10, none:number(7))`（record / list / option / variant / tuple 都过桥） |
| AC7 回归与门禁 | `cargo test --workspace`、`cargo test -p cordis-wasm`、`cd guest && cargo test -p cordis-plugin-sdk`、`bash scripts/check-deps.sh`、`bash scripts/check-parity-items.sh`、`cargo fmt --check` / `clippy` / `doc` | 退出码全 0（`check-deps.sh` PASS 15 / FAIL 0；`check-parity-items.sh` 缺项 0）；既有断言只改 §4.15.1 第 1 条登记的那一条 T5 边界用例（开关显式关掉，断言性质不变），其余一字未改 |

#### 4.15.1 口径变更与实现口径（T6 落地时定的，请 Leader / CTO 确认）

1. **T5 的边界用例 `unknown_service_export_and_import_are_rejected_as_interface_missing` 改成「`dynamic_services = false`」口径**（`crates/cordis-wasm/tests/services.rs`）：T5 写它时用默认开关（`true`）并断言「表里没有的服务接口一律拒」；T6 的动态桥正好把默认口径改成「表里没有就走动态桥」（AC1 要求），所以这条改成显式关掉开关（`Harness::without_bindings_and_dynamic_off`）验回退行为：export 仍在激活期登记服务时拒 `wasm.interface_missing`、import 仍在加载前拒 `wasm.interface_missing`，消息由「指向 T6」改为「带接口全名与 `dynamic_services`」。断言的性质不变；**这是本卡唯一改动的既有用例**（其余既有断言一字未改）。
2. **结构比对按 component-model 的实例子类型口径**（`dynamic.rs` 的 `compare_interface_types`）：组件类型里 consumer 的 import 接口只列**它真用到的函数**（wit-bindgen 把没调用的函数裁掉；例如 W-17 的 `dyn-alpha` 只 import `counter::bump` 一条），provider 的 export 接口是完整实现。所以比对规则是：consumer **要求的**每个导出必须在 provider 里且函数签名（参数类型按序 / 返回类型按序）与类型导出结构一致；**provider 多出来的导出不算失配**（consumer 没要求它）。参数名不比（canonical ABI 只认类型）。**命名类型按名对齐（评审 minor 5）**：consumer 导出的 `type X = …` 必须在 provider 的 export 里**同名**存在再比结构（`Type` 的结构等值），名字不同 / 缺一个都算失配。consumer 要求的缺一个 / 签名不对 → `wasm.interface_mismatch`（消息给接口全名 + 两边类型摘要 + 一句失配说明）。
3. **provider trap 的 `Failed` 落在实例账本、fiber 保持 `Active`**：一次动态服务调用里提供方**自己出错**（`Func::call` 回来的 trap / 进 guest 失败 / limiter 拒绝；评审 minor 1 的宿主错 `Val` 形状在 `WasmService::call` 进 guest 之前就校掉了，见第 8 条）→ `InstanceSlot::mark_failed` 把槽置 `SlotPhase::Failed`、账本 `registry.fail`（`InstancePhase::Failed`、`error` = 那个 `wasm.trap`）、`record_trap`（`traps += 1`）、打一条 §10.2 的故障日志（`name=… instance=… code=… call=… message=…`），之后这个实例的动态调用一律走 `SlotPhase::Failed` 回 `err("… failed earlier …")`（不重复 trap、不级联）。**提供方 fiber 不转 `Failed`**（沿用 T5 §4.13.2 第 8 条的现状口径：fiber 级失败走 §8.5 的 `restart` + `apply` 返回错，归 T8）——这也是 AC4 的「consumer 仍 `Active`」能成立的前提（提供方 fiber 真下线会触发依赖方收敛回 `Pending`）。这一条请在 T8 接 §8.5 时一起收：fault 位粘住、`restart` 后仍 `Failed`。
4. **W-17 的 A→B→A 触发形状**：两个 guest 互相 import 会在内核 `inject` 上成环（两边都等对方先提供、都停在 `Pending`），所以 W-17 的用例用**宿主日志回调**当同步回调面：宿主调 A（`dyn-alpha`）的 `ping` → 动态桥进 B（`dyn-provider`）的 `bump` → B 的日志经测试 sink 同步再调 A 的 `ping` → 被 `InstanceSlot` 的槽借用检查（`Store` 还在外层调用里）挡成 `wasm.stopped` + 消息写 `reentrant`（带 A 的插件名与接口 / 函数），不级联（A / B 仍 `Active`、账本 `traps == 0`）。**实际拦截点是 `InstanceSlot` 的槽借用检查（评审 minor 7）**：`reentrant` 在 wasmtime 自己的组件重入检查**之前**就挡下了（`Store` 借在外层调用里），不是 wasmtime 那一层；重入入口来自宿主日志 sink 同步再调 A，不是 B 的 wasm 栈亲自回叫 A。W-17 的「账本登记」= `docs/parity.md` §10 的 W-17 行（本卡补「已落」）。
5. **新增的公开面（加性）**：`cordis_wasm::WasmService`（`plugin()` / `interface()` / `call(&self, func: &str, params: &[Val]) -> Result<Vec<Val>, String>`；动态句柄，不是给原生消费者 downcast 的）与 `cordis_wasm::Val`（wasmtime 组件模型值的再加性导出）；消费方激活期每次类型比对打一条 §10.2 的「动态服务绑定」日志 `iface=… provider=… consumer=… ok=true|false`（消费方 logger 门面）。
6. **槽失败对同一实例的所有入口生效（评审 minor 2）**：`mark_failed` 置的是实例槽的 `SlotPhase::Failed`——`call_export`（类型化服务）/ `call_timer` 走 `call(false)`，在 `Failed` 下被挡回 `wasm.stopped`（`call()` 给 `Failed` 单独一档文案：`plugin …: the wasm instance failed earlier (…); entry into the guest is rejected`）；`call_run_effect` 是 `teardown = true` 仍放行。所以**同一个组件若同时 export 类型化接口与动态接口，一次动态 trap 会连带冻结它的类型化调用与定时器回调**——T6 的已知边界（不是只影响动态路径）；记给 T8 / T9 一并收。
7. **运行期动态 trap 后被卸载的账本条目收口（评审 minor 4，记给 T8）**：`registry.fail` 已把条目置 `Failed`；之后 provider 被卸载时，`wasm:stop` / `wasm:instance` 的 `Stopping` / `Stopped` 转移被状态机 `can_transition` 拒、`if !failed` 又跳过 `Disposed` 的转移日志（§10.2 的「卸载」行也不打）——条目**永远停在 `Failed`**、`live_count` 一直计它。本卡不改状态机（`cordis-core` 不许动）；与第 3 条的 fiber 级失败一起由 T8 收（fault 位粘住、`restart` 后仍 `Failed`、账本收口与 `live_count` 口径）。
8. **`Val` 形状在进 guest 之前校（评审 minor 1）**：`WasmService` 构造时从 export 类型摘出每个函数的参数签名（`FunctionSpec`），`WasmService::call` 先按签名递归校 `Val` 结构（基本类型 / list / map / record / tuple / variant / enum / option / result / flags / fixed-length list）：形状不对或函数名不存在 → 直接回 `Err`（消息写 `wasm.interface_mismatch` 之外的普通宿主错文案、带提供方插件名与期望/实得类型），**不调 `Func::call`**——wasmtime 对任何一次失败的 `Func::call` 会把那个 `Store` 置毒（之后再进是 `cannot enter component instance`），所以这一步是「不落 `Failed`、不涨 `traps`、不打故障日志、之后还能照常调」的前提。真进到 `Func::call` 之后回来的错（guest trap / wasi trap stub / limiter 拒绝 / 进 guest 失败）一律算提供方故障，走第 3 条。
9. **句柄接口名核对（评审 minor 9）**：`bind_service_imports` 从 `ctx.service(接口全名)` downcast 出 `WasmService` 后先核 `service.interface() == name`（宿主把句柄登记到别的名字下时不能让句柄自带的接口类型去比）——不一致 → `wasm.interface_mismatch`，消息带两个接口全名与提供方插件名。

### 4.16 M4 / T8 的 Rust 落点（四类失败、限额与隔离；W-M4-06 / W-M4-07 与 W-M4-05 的卸载残留）

**落点**：`crates/cordis-wasm/tests/failures.rs`（**18 条**用例，本卡新建；第 2 轮追加 2 条、第 3 轮追加 2 条、T12 追加 2 条 —— `max_instances_limit_…` / `auto_tick_…`，见 §4.20）、
`crates/cordis-wasm/src/adapter.rs`（§8.5 的故障路径 + 账本统计）、`src/engine.rs`（limiter 记线性内存字节数）、
`src/registry.rs`（`live_count` 按「Store 还在不在」算）、`src/host.rs`（`advance_epoch` 兼作可运行点）；
新夹具 `guest/fail_guest`（订阅两个示例事件、能发 `hello/pong`、trap-event 模式下另排一条 `every`）与
`guest/greeter_provider` 的 `{"trap": true}` 开关（配置形状严格校验）；17 份 fixture 重落 —— 第 3 轮把构建目录
前缀重映射进 `scripts/build-guest-fixtures.sh`（见本节末「夹具可复现」），那一次动了 3 份
（`fail_guest.wasm` / `greeter_provider.wasm` / `timer_guest.wasm`），其余 14 份字节一致。

| 用例 | 判定项 | 判据 |
| --- | --- | --- |
| `w_m4_06_missing_interface_is_rejected_before_load` | AC1（W-M4-06a 缺接口，加载前拒） | 两种形状：① 组件 import 的服务接口宿主不认识（`dynamic_services = false`）→ `resolver.load` 拒 `wasm.interface_missing`，消息含插件名 `greeter-consumer` 、接口全名与 `dynamic_services`；② 清单 `subscribe: [hello/nope]`（事件表里没有）→ `wasm.interface_missing`，消息含插件名、事件名与 `host event table` |
| `w_m4_06_api_version_is_rejected_before_load` | AC1（W-M4-06b 版本不兼容，加载前拒） | `api: ">=0.2.0 <0.3.0"` 不覆盖宿主 `CONTRACT_VERSION = 0.1.0` → `wasm.api_version`，消息含插件名、插件要求的范围与宿主契约版本；同一份组件 + 原 api 范围能装（正面对照） |
| `w_m4_06_fuel_exhaustion_is_wasm_limit_fuel` | AC1（W-M4-06c-1 燃料） | `fail-guest` 配 `{"spin": 100000}` + `fuel = 300_000`（`time_ms = 0`，不设墙钟）→ `wasm.limit_fuel`，fiber `Failed`、`fiber.error()` 可读（含插件名与入口），账本同一个错；`traps >= 1` / `calls >= 1` / `memory_bytes > 0` … |
| `w_m4_06_epoch_deadline_is_wasm_limit_time_with_a_manual_tick` | AC1（W-M4-06c-2 epoch）+ AC2 | `time_ms = 5` / `tick_ms = 5`（ticks = 1）+ `auto_tick = None`：**没有真实 sleep**，日志 sink 看到 guest 的 `spin i=` 就调一次 `WasmHost::advance_epoch()`（断言 `epoch_advances == 1`）→ `wasm.limit_time`，消息含插件名，账本 `Failed` |
| `w_m4_06_memory_limit_is_wasm_limit_memory` | AC1（W-M4-06c-3 内存） | `memory_bytes = 4 MiB` + `{"alloc": 64 MiB}` → limiter 拒绝 → `wasm.limit_memory`；账本的 `memory_bytes <= 限额` |
| `w_m4_06_trap_in_start_is_wasm_trap` | AC1（W-M4-06d 崩溃） | `{"trap": "start"}`：`start` 里 panic → `wasm.trap`，消息含 `plugin `fail-guest` at `start``，账本 `Failed` + `traps >= 1` |
| `w_m4_06_on_timer_trap_lands_the_fiber_in_failed` | AC3 + AC6①（T5 记给 T8 的口径） | `{"trap": "timer"}`：手控时钟推到 100ms → 周期回调 panic → **fiber `Failed`**、`fiber.error()` 是 `wasm.trap`（消息含插件名与 `on-timer`）、账本同一个错、一条 `timer=0` 的故障日志（含 `name=fail-guest` 与 `code=wasm.trap`） |
| `w_m4_06_on_event_trap_lands_the_fiber_in_failed` | AC3 + AC6①（T7 记给 T8 的口径） | `{"trap": "event"}`：宿主 `emit(hello/ping 7)` → guest 的 `on-event` panic → 派发方拿到 `EmitError`、**fiber `Failed`**、`fiber.error()` 含插件名与 `on-event`、账本 `Failed`、一条 `event=on-event` 的故障日志 |
| `w_m4_06_service_call_trap_lands_the_fiber_in_failed` | AC3 + AC6①（T5 记给 T8 的口径） | `greeter-provider` 配 `{"trap": true}`：原生消费者 `proxy.greet("x")` 拿到 `Err`（消息含提供方插件名与 `greet`，不级联）→ 提供方 **fiber `Failed`**、`fiber.error()` 是 `wasm.trap`（含 `greeter-provider` 与 `greet`）、账本 `Failed` |
| `w_m4_06_fault_bit_is_sticky_across_restart_and_update` | AC3（故障位粘住） | 故障之后：① `restart()` 返回错、fiber 仍 `Failed` 且同一条错、**不新增账本条目**；② `update(Value::Null)`（唯一清 error 的入口）之后重跑 `apply` 也被故障位挡回同一条错：fiber 仍 `Failed`、账本条目数不变、`fiber.effects()` 为空（**一条 effect 都没登记**） |
| `w_m4_06_a_fault_inside_a_nested_guest_event_dispatch_lands_when_the_emitting_guest_returns` | 第 2 轮 major 1（判据**过宽**那一半） | 宿主 → guest A（`{"emit":"pong"}`：收到 ping 就回发 pong）→ **在 A 的 guest 调用栈上**派发 pong → guest B（`{"trap":"event"}`，另排一条 `every(100)`）在 `on-event` 里 trap：B 的账本当场 `Failed`、槽 `Failed`，延后的 `fiber.restart()` 在 **A 的 guest 调用返回那一刻**（下一个可运行点）推完 → **B 的 fiber `Failed`**、`fiber.error()` 是 `wasm.trap`（含 `fail-guest-b` 与 `on-event`）；B 的 `every(100)` **被取消**（`clock.pending() == 0` / `port.pending() == 0` / `service.ledger().pending == 0`）；只记一条 `event=on-event` 故障日志，再投递**不重复 trap**（`traps` 不涨）、不重复记日志；发事件的 A 仍 `Active`（fiber 与账本都是） |
| `w_m4_06_a_fault_during_a_native_dependents_apply_is_deferred_logged_and_lands_later` | 第 2 轮 major 1（判据**过窄**那一半）+ major 2 | 测试里写的**原生**插件 `NativeCaller`（`inject` 了 `cordis:plugin-services/greeter@0.1.0`）**在它自己的 `apply` 里**调 trap 的 wasm 提供方（`{"trap": true}`）：那次 `greet` 是 `Err`（消息含提供方插件名与 `greet`）；当场记账（账本 `Failed` + `call=greet` 故障日志）；驱动的 restart 在 `settle_dependents` 上停住（原生那一轮转移在 cordis-wasm 里观察不到）→ **记一条 `restart=deferred` 的 error（不静默丢）**并把 restart 挂回延后队列；**挂起期间 `live_count() == 1`**（账本 `Failed` 但 `Store` 还在 → 仍占位）；随后 `WasmHost::advance_epoch()`（下一个可运行点）把 restart 推完 → 提供方 fiber `Failed`（`fiber.error()` 是 `wasm.trap`）、`live_count() == 0`、`restart=deferred` 仍只一条、原生插件的 `apply` 没被重跑 |
| `w_m4_06_an_activation_failure_before_the_store_exists_does_not_keep_occupying` | 第 3 轮 major（`store_live` 置位/放位不对称） | 建 `Store` **之前**就失败的两条路：① `timer-guest` 配一份没有 `TimerPort` 的契约 → `check_unbound_imports` 在 `build_store` 之前拒成 `wasm.interface_missing`（槽里根本没有 `Store`）；② `memory_bytes = 1 KiB` → `linker.instantiate` 期 limiter 拒绝。两条都断言：fiber 与账本 `Failed`、**`live_count() == 0`**（一条从未建过 `Store` 的死条目不能永久占位）；正面对照：装得起来的实例 `live_count() == 1`、卸掉之后归 0。修前（`drop_store` 里 `if dropped` 才 `release_store`）两条都读到 1 |
| `w_m4_06_a_malformed_guest_config_is_reported_as_config_invalid` | 第 3 轮 minor 4（配置形状校验的负向） | `greeter-provider` 配 `{"trap": true, "bogus": 1}` → guest 的 `configure` 回 `Err` → fiber `Failed`、`fiber.error().code == config.invalid`（消息带插件名与 `unexpected config`）、账本 `Failed`、`live_count() == 0`；正面对照 `{"trap": false}` 是合法形状、照常激活且 `greet` 正常 |
| `w_m4_07_other_plugins_and_the_host_keep_working_after_each_failure_class` | AC4（W-M4-07 隔离） | 先把健康插件装上（`greeter-provider` + `fail-guest` 健康模式：服务 + 事件 + 清理 + 定时器），四类失败**各跑一遍**（缺接口 / 版本不兼容 … 见下），**每跑一遍之后**都验：原生 `proxy.greet("ok") == Ok("hello ok")`、宿主 `emit(hello/ping 7)` 让健康 guest 多打一条 `event hello/ping 7`、宿主还能再装一个 `fail-guest` 并卸掉一次；四类 = ① 缺接口（`subscribe: [hello/nope]`，加载前 `wasm.interface_missing`）② 版本（`>=0.2.0 <0.3.0`，`wasm.api_version`）③ 超限（`{"spin": 100000}`，落到三类限额码之一）④ 崩溃（`{"trap": "start"}`，`wasm.trap`） |
| `w_m4_05_unloading_leaves_no_kernel_registrations_and_releases_the_instance` | AC5（W-M4-05 残留 0） | 装上 `greeter-provider` + `fail-guest`（健康），卸载前四类登记都在（`root.service(GREETER)` / `event_hook_count_of(uid) >= 1` / `clock.pending() > 基线` / 两 fiber 的 `effects()` 非空）；`dispose` 两条 fiber 之后：`root.service(GREETER)` 为 `None`、`event_hook_count_of(uid) == 0`、总 `event_hook_count()` 回到装卸之前的基线、`clock.pending()` / `port.pending()` / `service.ledger().pending` 全 0、两条 fiber 的 `effects()` 空、账本条目 `Disposed`、`live_count() == 0`；**`Weak` 探到实例数据已释放**：卸载前拿到的类型化代理再调 → `Err` 含 `the provider instance is gone`；另在卸载前断言账本统计记真（`calls >= 3`、`fuel_used > 0`、`memory_bytes > 0`） |
| `max_instances_limit_rejects_the_third_instance_and_frees_the_slot_after_unload` | T12 / AC1（§7.6） | `max_instances = 2`：前两个装得上（`live_count() == 2`）；第 3 个 `spawn` → fiber `Failed`、`fiber.error().code == wasm.trap`、message 含插件名 + `host instance limit` + `max_instances = 2`；被拒后 `live_count()` / `count()` 仍为 2、账本里没有它（**检查在 `spawn` / 建 `Store` 之前**，不占名额）；`dispose` 一个后 `live_count() == 1` → 同一份工厂装得上（`live_count() == 2`）；全卸归 0 |
| `auto_tick_interrupts_a_spinning_guest_without_a_manual_advance` | T12 / AC2（§2.6 / §9.5 第 8 项） | `auto_tick = Some(5ms)` + `time_ms = 20` / `tick_ms = 5`（ticks = 4）+ `fuel = 1_000_000_000`：不 arm 手动推进（`epoch_advances() == 0`）→ `fail-guest` 的 `{"spin": 100000}` 被 ticker 线程推的 epoch 打断 → fiber `Failed`、`wasm.limit_time`、消息含 `fail-guest`、账本 `Failed`；与 `w_m4_06_epoch_deadline_is_wasm_limit_time_with_a_manual_tick`（`auto_tick = None`、手动推、`epoch_advances == 1`）成对 |

**统计字段（AC6②，T4 起恒 0 的那条；第 2 轮按评审 minor 1 / 2 写准）**：

- `calls` = **真进过 guest** 的次数：`InstanceSlot::call` 在 `f` 返回后记，但只在 `fuel_used > 0` 时记 ——
  `reset_budgets` 刚把燃料设回限额，一次真进去的调用至少烧掉入口那几条指令的燃料；缺导出（`typed_export` 失败）、
  `Store` 已置毒（`cannot enter component instance`）、`reset_budgets` 自己失败这几种都没进 guest → **不算一次
  调用**（`w_m4_05_…` 断言 `calls == 3`，恰好是 `init / configure / start`）。
- `fuel_used` = 上一次**真进过 guest** 的调用烧掉的燃料（`limits.fuel - 剩余`）。没进 guest 的尝试不覆写它 ——
  所以故障之后那次进不去的 `wasm:stop` / `stop` 不会把读数冲成 0（`w_m4_06_fuel_…` 断言
  `0 < fuel_used <= TIGHT_FUEL`）。
- `memory_bytes` = `HostLimits::memory_growing` 被放行时的 `desired`（wasmtime 没有「这个 `Store` 现在多少线性
  内存」的查询面）。回调不带「哪一块内存」的标识、limiter 允许 `MEMORIES = 2` 块，所以这个字段是**最近一次增长的那一块**
  的字节数、**不是各块之和**；实测组件只有 1 块线性内存，所以与「当前线性内存字节数」一致（口径写在 `registry.rs` 的
  字段文档与 `engine.rs` 的 `HostLimits::memory_bytes` 文档）。
- `traps` = 每次 guest 陷阱 / limiter 拒绝（含实例化期与激活期；`InstanceSlot::trap_error` 与 instantiate 的错误
  路径各记一次）。

**门禁（本卡实测，第 3 轮返工后复跑）**：`cargo test --workspace` exit 0（90 个 `test result: ok` 行、
ok=732 / failed=0）；`cargo test -p cordis-wasm` exit 0（**128 条**：43 单测 + 11 adapter + 11 dynamic + 13 events +
16 failures + 7 host + 15 resolver + 7 services + 3 timers + 2 doctest；T7 时 111 条、第 1 轮 123 条、第 2 轮 126 条）；
`cd guest && cargo test -p cordis-plugin-sdk` exit 0（10 passed / 2 ignored）；`bash scripts/check-deps.sh` exit 0
（PASS 15 / FAIL 0）；`bash scripts/check-parity-items.sh` exit 0（40/38/2/缺项 0）；
`bash scripts/check-wasm-parity-items.sh` **缺项 8 → 6**（仍 6：W-05 与 W-11 两行被满足，缺项 0 归 T10）；
`cargo fmt --all -- --check` exit 0；`cargo clippy --workspace --all-targets -- -D warnings` exit 0；
`cargo doc --workspace --no-deps` exit 0（2 条既有 warn：`cordis_wasm` 的 `engine` 私有 intra-doc 链接、
`cordis-core` 的 `ConfigOps::resolve_resolved`，本卡未新增）。

**既有断言**：一条未改（`tests/*.rs` 里除本卡新建的 `failures.rs` 之外没有改动；T5 / T6 / T7 的单测与
集成断言字面一致 —— 例如 T6 的 `w_m4_13_dynamic_provider_trap_becomes_err_and_provider_fails_in_the_ledger` 里
`provider.state() == Active` 这条仍然成立：T6 那种故障发生在 guest → guest 的调用栈上，延后的 restart 由下一个
可运行点兑现（§4.16.1 第 2 条）；`docs/parity.md` 仍只有 W-11 行的「已落」）。

#### 4.16.1 口径变更与实现口径（T8 落地时定的，请 Leader / CTO 确认）

1. **§8.5 的故障路径照方案落（第 1–4 步）**：故障位（`WasmPlugin` 与 `InstanceSlot` 共享的
   `Rc<RefCell<Option<CordisError>>>`，粘到换一个 `WasmPlugin` 为止）→ `registry.fail` → §10.2 的故障
   日志 → `fiber.restart()`（noop waker 推到完成，与 `drive_disposer` 同一个套路）→ `apply` 一进来
   （`WasmPlugin::activate` 第二行）看到故障位就立刻返回那条错 → 内核把 fiber 落到 `Failed`、
   `fiber.error()` 就是那条错。**没加内核 API、没改内核失败语义**（`cordis-core` / `cordis-loader` / 五个
   插件包一字未改）。四条运行期入口（类型化服务调用 / 动态服务调用 / 事件回调 / 定时器回调）统一走
   `InstanceSlot::call` 的 `EntryMode::Runtime` 那条路；激活期（`Activation`）仍由 `apply` 返回错落
   `Failed`（T4 口径不变）；清理回调（`Teardown`）的 trap 只记日志并继续（§8.8 那一行）。
   **这收口了 T5（§4.13.2 第 8 条）、T6（§4.15.1 第 3 条）、T7（§4.14.2 第 7 条）记给 T8 的「trap 只记日志、
   实例仍算 Active」**。
2. **§8.5 第 4 步的判据与延后机制（第 2 轮按评审 major 1 重做；上一版用 `GUEST_DEPTH == 0` 当代理判据，既过宽又过窄）**：
   要躲的是「本线程上有一轮 fiber 转移正握着它的 driver（`claimed`）」—— 那时驱动的 `run_unload` 会停在
   `wait_for_provision_dependents` → `settle_dependents` 上等依赖方，而依赖方那一轮正被我们自己堵住
   （同步驱动零进展：白 poll 一轮、abort 掉那一轮）。**cordis-core 没有「谁的转移在飞」这条查询面、本卡也不许
   改内核**，所以判据 `transitions_quiescent()` 只认 cordis-wasm 能确认的两件事：
   `GUEST_DEPTH == 0`（没有别的实例的 guest 调用在栈上）+ `APPLY_DEPTH == 0`（本 crate 的 `apply` 不在栈上，
   它在栈上就一定有一轮转移在跑）。两个深度由守卫自己翻转（`GuestCallGuard` / `ApplyGuard`，`Drop` 时 −1）。
   - **能确认没有转移 → 当场驱动**（`InstanceSlot::schedule_restart`）：定时器到点、宿主 `emit`、原生消费者
     调类型化代理、宿主调动态句柄 —— 四条运行期用例走这一路。
   - **确认不了 → 挂进延后队列**（`PENDING_RESTARTS`，按 `Fiber::same_fiber` 去重）：故障位 + 槽 `Failed` +
     账本 `Failed` + 故障日志**当场**生效（所以后续入口一律 `wasm.stopped`、不重复 trap），restart 由
     **下一个可运行点**推 —— `pump_pending_restarts()` 的调用点：`InstanceSlot::call` 的**进 / 出各一次**（进出
     guest 时若两个深度都回到 0）与 `WasmHost::advance_epoch`；只在 `transitions_quiescent()` 时动手，带
     重入守卫 `PUMPING`。
     ⇒ 这修掉了「过宽」那一半：宿主 → guest A → A 的 `events-in::emit` → guest B 的 `on-event` trap 以前**永远**
     落不了地（A 的 guest 调用还在栈上），现在在 **A 的 guest 调用返回那一刻**被推完（用例
     `w_m4_06_a_fault_inside_a_nested_guest_event_dispatch_lands_when_the_emitting_guest_returns`）。
   - **驱动没在预算内收敛 → 不静默丢**：`drive_or_warn` 记一条 `restart=deferred` 的 error（**同一次故障只记
     一条**，`PendingRestart::warned`），并把这次 restart 挂回队列。最典型的一路是**原生**插件的 `apply` 里
     调 wasm 服务（那一轮转移 cordis-wasm 观察不到 —— `APPLY_DEPTH` 只数本 crate 的 `apply`）：第一次驱动会
     在 `settle_dependents` 上停住、预算耗尽后 abort（`InertiaDriver::drop` 把那一轮重排，effect 还没被
     `run_unload` 取走所以**没有泄漏**），然后下一个可运行点把它落到 `Failed`（用例
     `w_m4_06_a_fault_during_a_native_dependents_apply_is_deferred_logged_and_lands_later`）。
     ⇒ 这修掉了「过窄」那一半：以前 `drive_now` 的 `None` 被直接丢掉，fiber 停在转移中态 `Loading`、
     `error()` 仍 `None`、没人知道。
   - **判据的适用范围（第 3 轮评审 minor 3 写准）**：`transitions_quiescent()` 只看得见两种迹象 —— 本 crate 的
     `apply` 在栈上、别的实例的 guest 调用在栈上。**任何别的 fiber 的一轮转移在飞、而它既不是本 crate 的
     `apply` 也不是一次 guest 调用时，这条判据看不见**，已知三类：① **原生插件**的 `apply`（在它里面调 wasm
     服务）；② **原生插件**的 unload（它卸载时调 wasm 服务 / 事件）；③ **本 crate 自己的卸载期** —— `wasm:stop` 的
     disposer 与 `run-effect` 那两个 `EntryMode::Teardown` 入口进出 guest 前后两个深度都是 0，而驱动它们的
     那一轮卸载正握着 driver；所以 `call()` 对 `Teardown` 的进出一律**不 pump**（第 12 条）。
     ①② 落到同一条兜底：先白驱动一次（记一条 core `warn` 的「dependents did not settle in a round」+ 一条
     `restart=deferred`），到下一个可运行点才落到 `Failed`；两次之间 fiber 的 `state()` 是转移中态
     `Loading`（`error()` 到落地才有值）、账本已经 `Failed`、**Store 还在并且仍然占位**（见第 3 条）。
     要当场落地只能改内核（把别人的 driver 让出来），撞「不改内核语义」，记给 T9 / T10 复核；`run_unload` 是
     **先**等依赖方、**后**取 effect，停在那一步时一个 effect 都还没被拿走（不会泄漏）。
     **生产形态下的可运行点仍是「下一次进 guest / 手动 `advance_epoch`」**（T12 已把 `auto_tick = Some(interval)` 的 epoch ticker 线程接上，但 ticker **只碰 `Engine`** —— §2.6 的唯一跨线程许可 —— 不碰 `pump_pending_restarts()` 的延后队列 / 内核状态，**它不是可运行点**；见 §4.20 与 `adapter.rs` / `host.rs` 的注释）：`pump_pending_restarts()` 的调用点只有 `InstanceSlot::call` 的进出与 `WasmHost::advance_epoch()`（**手动** API），所以生产宿主（无论 `auto_tick` 开没开）要么自己周期性 `advance_epoch`、要么靠后续的 wasm 调用 —— 若这次故障
     （原生 `apply` / `unload` 里触发的 wasm 故障）之后**没有任何 wasm 调用**，那条 fiber 会一直停在转移中态
     `Loading` 且**仍然占位**（`live_count` 计它，见第 3 条）；此时 **`restart=deferred` 是唯一可见信号**。
   - `restart()` 落到 `Failed` 之后：`restart()` 与 `update()` 都还是同一条错（故障位粘住；`update`
     的重跑会被 `activate` 开头挡回），要清掉它得换一个 `WasmPlugin`（重新解析 / 重装 = 新对象）。
3. **`live_count` 按「`Store` 还在不在」算占位，不按相位（第 2 轮按评审 major 2 重做）**：上一版把 `Failed`
   与 `Disposed` 一起排除，依据是「落 `Failed` 之后 `Store` 就被丢了」—— 那条依据在**延后失败**的路上不成立：
   `restart` 还没被驱动时 `Store` 还在槽里、服务 / 事件 hook / 定时器都还挂着，`max_instances` 按
   `live_count` 卡上限会放超。现在是账本内部一条 `store_live` 标记：`spawn` 置 true、适配器丢 `Store`
   （`InstanceSlot::drop_store` → `WasmRegistry::release_store`，`pub(crate)`）置 false、转 `Disposed` 也
   置 false；`fail()` **不动它**。`count()` 仍是「账本里有多少条」（含历史条目）。`InstanceSnapshot` 的
   字段没变（`store_live` 只在账本内部；要对外就等 T11 定）。**第 3 轮评审 major（置位/放位不对称）**：`spawn` 一调就置
   `store_live: true`，而 `wasm:instance` 的 disposer 在 `run_activation` 开头就登记，`check_unbound_imports` /
   `build_store` / `linker.instantiate` / `slot.install` 都在它之后 —— 那几步失败时槽里根本没有 `Store`，
   `drop_store` 取不到 → 原来只有 `if dropped` 才 `release_store` → 死条目的 `store_live` 永远为真（账本相位按
   T4 契约停 `Failed` 不转 `Disposed`）。现在 `drop_store` **无条件** `release_store`（这个 disposer 跑过 =
   这条实例的 `Store` 生命期结束；幂等，也不影响延后失败 —— 那时 disposer 还没跑）。用例
   `w_m4_06_an_activation_failure_before_the_store_exists_does_not_keep_occupying`（修前 `live_count() == 1`）。用例：新加的
   `a_failed_entry_keeps_occupying_until_its_store_is_released`（`registry.rs` 单测）与
   `w_m4_06_a_fault_during_a_native_dependents_apply_is_deferred_logged_and_lands_later`（延后失败 → `live_count() == 1`，
   落 `Failed` 之后 `live_count() == 0`）。账本条目停在 `Failed` 不转 `Disposed` 是**有意保留**（错误可见）。
   **已实现（T12，见 §4.20）**：`max_instances` 上限判定在 `WasmPlugin::activate` 里 **`spawn` / 建 `Store` 之前**按 `live_count()` 卡（超限拒成 `wasm.trap` + message 说明宿主实例数上限，不新增码、被拒不占名额）；默认 64 与阈值**负责人 2026-12-23 已签：接受 64**（本卡不调）。
4. **`MAX_EVENT_DRAIN` 的口径定案（AC6④，T7 记给 T8）**：`64` **保持不变**（不调参：阈值与复核归 T11 + 负责人；**负责人 2026-12-23 已签：接受 64**）、**不新增错误码** —— 超限只记一条 error（`drain_limit=64 dropped=N` / `queue_limit=64`）。理由：
   这是宿主保护插件失控的**池级上限**（与 `max_instances` 同一类，§7.6：池级上限不新增码），不是插件的错；
   方案 §7.5 的十四个 `wasm.*` 码表里没有「事件太多」这一项。口径写进 `crates/cordis-wasm/src/adapter.rs` 的
   `MAX_EVENT_DRAIN` 文档与两条日志消息（T7 的两条既有断言不受影响：`drain_limit=64` / `queue_limit=64` /
   `dropped=1` / `name=event-guest` / `hello-ping` 这些字段都还在）。第 2 轮按 Leader 授权改了
   `docs/embedding-contract.md` API-48 里那**一句**（「待 T8 / T10 定」→「已由 T8 定案：`MAX_EVENT_DRAIN = 64` 保持
   不变、不新增 `wasm.*` 码」），该文件其余一字未动；**仍未覆盖**：同一行的「运行期回调 trap 的现状：… 实例 fiber
   **不**转 `Failed`（§8.8 的 `Failed` 由 T8 接 §8.5）」这句现在已经过时（T8 已接），但不在本轮「只改那一句」的
   授权里 —— 请 Leader / CTO 回填。
5. **夹具 `guest/fail_guest`（只依赖 `cordis-plugin-sdk`）**：配置（`Config::raw()` 的朴素字符串读法，
   与 `timer_guest` / `dyn_provider` 同一个写法）选行为：空 → 健康（一条清理 + 订阅两个示例事件 + 一条 60s
   定时器）、`{"trap": "start"| "timer"|"event"}` → 在三处 panic（`trap: "event"` 那一档**另排一条 `every(100)`**：
   「故障之后那个 every 有没有被取消」要靠它）、`{"emit": "pong"}` → 收到 `hello/ping` 就回发一条 `hello/pong`
   （guest → guest 嵌套派发那一发）、`{"spin": N}` → `start` 里打 N 条 `spin i=<序号>` 日志（燃料 / epoch 两种
   超限的载荷）、`{"alloc": N}` → `start` 里分配 N 字节（线性内存超限）。清单改准成
   `subscribe: [hello/ping, hello/pong]` + `emit: [hello/pong]` + `capabilities: [log, timer, effect, event]`
   （第 2 轮：嵌套派发需要它在 A 的 `on-event` 里发一次事件）。
6. **`guest/greeter_provider` 的 `{"trap": true}` 开关 + 配置形状严格校验（评审 minor 3）**：`greet` 一进来就
   panic —— 运行期「类型化服务调用」故障的夹具。配置形状只有 `null` / `{}` / `{"trap": true|false}` 三种；
   别的形状（例如 `{"trap":true,"bogus":1}`）在 `configure` 里回 `Err`（宿主落 `config.invalid`）。上一版
   在 `{"trap": true}` 时跳过了 `config.parse::<()>()`，配置形状因此不再被校验 —— 现在按形状逐条认。
   重生成后这份 `greeter_provider.wasm` 与 `fail_guest.wasm` 字节变了（其余 15 份一致）。
7. **`drive_now`（noop waker 推 future 到完成）复用 `drive_disposer` 的套路**，上限同为 10_000 次轮询；
   推不完回 `None`（`InertiaDriver` 的 `Drop` 会 abort 并重排那一轮，不会静默卡住）—— 返回值**必须**经过
   `drive_or_warn`（记 `restart=deferred` 并挂回延后队列），第 2 条写了判据与两条调用路。
8. **故障日志的形状**（§10.2 的故障一行，一处打）：`name=<插件> instance=<账本 id> code=<码> <定位字段> message=<插件名 + 入口 + trap 原文>`，
   定位字段按入口不同：`call=<函数名>`（类型化 / 动态服务调用）、`timer=<handle>`（定时器回调）、
   `event=on-event`（事件回调）。`fire_timer` 只在**不是**故障四类、也不是 `wasm.stopped`（例如组件没
   export `on-timer` → `wasm.interface_missing`）时才自己记一条 error，避免一条故障两行日志；**任何错都摘表 +
   取消 `TimerPort` 上的调度**（第 2 轮评审 major 1 ③：槽 `Failed` 之后回调只会拿到 `wasm.stopped`，
   不取消的话 `every` 会往一个进不去的实例上每周期空转）。
9. **运行时入口的槽 `Failed` 统一在一处置（评审 major 1）**：四条运行期入口（类型化服务调用 / 动态服务调用 /
   `on-event` / `on-timer`）都经 `InstanceSlot::call` 的 `EntryMode::Runtime` 那条路到
   `InstanceSlot::raise_fault`（第 1–3 步），失败时把**实例槽**也置 `SlotPhase::Failed` —— 上一版只有
   `call_dynamic` 那条路（`mark_failed`）置过，所以 `on-event` / `call_export` / `call_timer` 的故障之后
   槽还是 `Live`：每次投递都会再进那口已经毒化的 `Store` 再 trap 一次（`traps` 涨、故障日志却因为故障位
   早退不再记）。现在 `mark_failed` 删掉、统一在 `raise_fault` 里置（幂等），槽 `Failed` 之后同一实例的
   **所有**运行期入口一律 `wasm.stopped`（消息写明 `failed earlier`）。`call_run_effect` 是 `Teardown` 入口仍放行
   （T6 的 §4.14.1 第 6 条那条已知边界仍成立：一次故障会冻住同一实例的所有运行期入口）。
10. **账本统计的口径（评审 minor 1 / 2）**：见本节的「统计字段」段（`calls` 只在真进过 guest 时 +1、没进 guest 的
    尝试不覆写 `fuel_used` / `memory_bytes`；`memory_bytes` 是最近一次增长的那一块线性内存的字节数、不是
    各块之和 —— 说明写在 `registry.rs` 的字段文档与 `engine.rs` 的 `HostLimits::memory_bytes` 文档里）。
11. **故障位粘在哪（评审 minor 4 的注释改准）**：粘到**这个 `WasmPlugin` 实例** —— `WasmPluginFactory::spawn` 每次
    都 `WasmPlugin::new` 建一个新的，所以同一条 fiber 上的 `restart()` / `update()` 重跑 `apply` 都还是这条错，
    要清掉得重新解析 / 重新 spawn（新工厂 → 新 `WasmPlugin`）。注释里的「重新解析 / 重装 = 新对象」已改准。

12. **同一次故障只驱动一次（第 3 轮评审 minor 2）**：`schedule_restart` 返回「本次是否已尝试驱动」，`call()` 的收尾
    在已尝试过时**跳过**紧接着的那次 `pump_pending_restarts` —— 以前原生 `apply` 那条路会被驱动两遍（`schedule_restart`
    白 poll 10_000 次 + 收尾的 pump 又把刚挂回去的再 poll 10_000 次、各 abort 一轮、各一条 core `warn`），而
    `restart=deferred` 因 `warned` 只记一条所以用例看不出来。同时 `EntryMode::Teardown` 的进出**不 pump**
    （那一段调用栈就在一轮卸载里，判据看不到那一轮，见第 2 条）。
13. **`greeter_provider` 的配置形状校验与空白（第 3 轮评审 minor 4）**：只认 `null` / 空对象 / `{"trap": true|false}` 三种
    字面形状，别的一律 `configure` 回 `Err`（宿主 `config.invalid`）；比对前把空格 / 制表符 / **换行**都剔掉
    （上一版只 `replace(' ', "")`，带换行的合法 JSON 会被误拒）。负向用例
    `w_m4_06_a_malformed_guest_config_is_reported_as_config_invalid`（`{"trap": true, "bogus": 1}` → `config.invalid`，
    正面对照 `{"trap": false}` 照常激活）。口径写在 `guest/greeter_provider/src/lib.rs` 的 `read_config` 文档。

**夹具可复现（第 3 轮评审 minor 5）**：

- **命令**：`bash scripts/build-guest-fixtures.sh`（在容器里：`CARGO_TARGET_DIR=/target/guest bash scripts/build-guest-fixtures.sh`）；
  脚本把 17 个插件目录（组件 + `manifest.yaml`）落进 `crates/cordis-wasm/tests/fixtures/`，并顺带把 `hello.wasm` 放进
  `guest/hello/`（`.gitignore` 的）。
- **工具链**：`rust-toolchain.toml` 钉的 `1.100.1`（容器里实测 `cargo 1.100.1 (3acc79c0c 2026-11-05)` /
  `rustc 1.100.1 (20ddd017c 2026-11-25)`，`aarch64-unknown-linux-gnu` 宿主 + `wasm32-wasip2` 目标）；依赖按
  `guest/Cargo.lock` 锁定；发布档按 `guest/Cargo.toml` 的 `[profile.release]`（`opt-level = "z"` / `lto = true` /
  `codegen-units = 1` / `panic = "abort"` / `strip = true`）。
- **为什么以前换一个 target 目录字节就变**：`export_plugin!` 的 `include!` 把 `$OUT_DIR/cordis_plugin_glue.rs` 编进来，
  那个**绝对路径**会留在组件里（panic 位置 / `file!()`）—— 实测这是组件里**唯一**一条绝对路径（`strings -a … | grep -E "^/(work|target)"`
  只出一条）。所以脚本现在加了一行 `export RUSTFLAGS="… --remap-path-prefix=<CARGO_TARGET_DIR>=/cordis-guest-build"`，
  把它重映射成固定串。
- **验证（两次干净重编）**：`CARGO_TARGET_DIR=/target/guest-clean bash scripts/build-guest-fixtures.sh /tmp/fix-a` 与
  `CARGO_TARGET_DIR=/target/guest-clean2 bash scripts/build-guest-fixtures.sh /tmp/fix-b`（两个目录都先 `rm -rf`，
  无增量缓存）→ 17 个 `.wasm` + 17 个 `manifest.yaml` 的 `sha256` **逐字节一致**，且与提交进仓库的那 17 份一致。
- **第 3 轮重落**：只有 3 份变了（`fail-guest/fail_guest.wasm`、`greeter-provider/greeter_provider.wasm`、
  `timer-guest/timer_guest.wasm`）—— 前两份是路径重映射 + `greeter_provider` 第 3 轮的配置校验改动，`timer_guest` 只是
  路径重映射；其余 14 份字节一致。`greeter_provider.wasm` 比 `greeter_consumer.wasm` 小 ~23 KB 的原因是它现在
  不再用 `Config::parse::<()>()`（去掉 serde_json 的反序列化路径，第 2 轮的不安全改动已改掉），不是没按 release
  档编。

**17 份夹具的 `sha256`（`*.wasm`，第 3 轮提交值）**：

```
bf2df805d3fa2348f6e67a54de265e14195a45c470190e3343f95e09e4b6e269  dyn-alpha/dyn_alpha.wasm
57a6495675d13fc116518b259db56319cf9dbd6f14faf93344c59ad7f96c5872  dyn-consumer-alt/dyn_consumer_alt.wasm
71e86e7c148ac9cd228a003698bf044c5750df6101e0b16f3deb3cf64cb7966d  dyn-consumer/dyn_consumer.wasm
099ea686f7d85f2c400258fc29e76afcda5c9b507b95af5fc58a1e9048af7eaa  dyn-definition/dyn_definition.wasm
f323098d33fadab3c541d417d29635e0ab5d5940038b4ef32eb7ca5bd3f4b41b  dyn-provider-alt/dyn_provider_alt.wasm
f8a0597b2631c6e17b0615340943e9366b1cebc2916304068b9d22c942a9fbaa  dyn-provider/dyn_provider.wasm
f8aa6ab2836dc7e43b96c57a46d31f13cf51db9cdb5b33ea44572f11313ba79c  dyn-value-consumer/dyn_value_consumer.wasm
62a5c260a2debf435c5d65d961c74760e5c10365d01d828e7d1f2bf246fc0d60  dyn-value-provider/dyn_value_provider.wasm
68b52329ffb4b9a1ff9a4627970259a03caebbd150a99315ac394d733932de37  early-dispose/early_dispose.wasm
ef7bee6afbda38c06f84fa93a737c8ce573c85814c18ef0e3da68d8740610458  event-guest/event_guest.wasm
95ceea66922b7214661306c1f6bfc422697cc3c4d5ef4d76b065b784076c838e  event-listener/event_listener.wasm
18ccc0dcb1af3d90f375b318e65c60b3f0901aa5452afd66aedeccbb21ee965b  fail-configure/fail_configure.wasm
39b468110bd093c236de3e7d1176d8635e2c934873c3478f9052f749cfb90ea7  fail-guest/fail_guest.wasm
8812ff2028f9ba19d944c1930ec994c90e0e85d9a906255b94d94d41032401b9  greeter-consumer/greeter_consumer.wasm
18420292110ccf29f0870a9503bb48c815f8e3f4cd9a8c2a6647d0c9af5740f6  greeter-provider/greeter_provider.wasm
7c83059e02bf2c49ef26737fabedca6f569eccdfa59dbf8b392ab317f9158ca8  hello/hello.wasm
e0c055b553bbf80c0f90fd24fde30ec8075feae09cfb08e88a2ff7c0b97e0de7  timer-guest/timer_guest.wasm
```

### 4.17 M4 / T9 的 Rust 落点（热换与回滚；W-M4-08a · b / AC-08）

M4 的语义对拍编号 W-01–W-17 的缺项由 `scripts/check-wasm-parity-items.sh` 判；**热换没有新 W 行**（本卡不造 `w_m4_11_` / `w_16_` / `w_17_`），缺项**仍为 6**（全在 W-M4-11，归 T10）。本卡只落 `w_m4_08a_` / `w_m4_08b_` 两个前缀。用例落点：`crates/cordis-wasm/tests/reload.rs`（**6** 条集成用例，跑真组件：`w_m4_08a_` ×1、`w_m4_08b_` ×5 —— 评审返工又加了 2 条边角用例，见 §4.17.1 第 13 / 14 条）+ `crates/cordis-wasm/src/reload.rs` 的 1 条单测（`current_entry_phase_mirrors_the_tree_and_falls_back_to_failed`）；实现落点：`crates/cordis-wasm/src/reload.rs`（`reload_entry_with_rollback` / `ReloadReport`，crate 根导出）；新夹具：`guest/reload_provider` 与 `guest/reload_trap`（见第 11 条）。`cd guest && cargo test -p cordis-plugin-sdk` 仍是 10 条（2 ignored）。

**热换的做法（§8.6 / D-M4-07）**：不新造 swap —— 机制面全是 M3 的既有入口（`EntryTree::reload_entry` / `EntryTree::reload_entry_with` / `Entry::current_factory`，API-26）。`cordis-wasm` 只加一个宿主侧编排函数 `reload_entry_with_rollback(&EntryTree, id)`（`src/reload.rs`），把 §8.6 的第 1–6 步串起来：记旧工厂（`current_factory`）→ `reload_entry`（读清单 / 读字节 / 编译 / 加载前校验全在碰旧实例之前）→ 新版本激活失败（`to = Failed`）时用旧工厂 `reload_entry_with` 装回（不重新解析名字；工厂里钉着旧字节）→ 错误面 `wasm.reload` + §10.2「热换」日志一行。**`crates/cordis-loader`、`crates/cordis-plugin-hmr`、`WasmResolver`、`WasmPluginFactory` 零改动**；没有新的 swap 入口。

| 用例 | 判定（AC / W 行） | 判据 |
| --- | --- | --- |
| `w_m4_08a_hot_swap_switches_to_the_new_version_and_disposes_the_old_instance` | AC1（W-M4-08a） | 换 `version` 变了的新版本（0.1.0 → 0.2.0，新组件字节）→ 之后：服务由**新版**提供（`greet` 回应带 `from 0.2.0`；`calls()` 从 0 起 = 新实例）、账本旧条目 `Disposed`（0.1.0）与新条目 `Active`（0.2.0）、`artifact` 指纹变、旧实例清理记录（`phase=Disposed` 的卸载日志，§10.2「卸载」一行）**恰好 1 条**、热换日志一行 `name=greeter-provider from=active to=active ok=true restored=false`（info）、新 fiber 的 uid 与旧的不同 |
| `w_m4_08b_activation_failure_restores_the_old_version_and_reports_wasm_reload` | AC2（W-M4-08b） | 新版 `start` 里 trap（0.3.0）→ 旧版本继续服务（`greet` 回应仍是旧版格式 `hello host`、`calls()` 从 0 起 = 装回的旧版本新实例）、错误可见（`error.code == wasm.reload`、消息含 `wasm.trap` 与 `restored=true`、`details` 带 `root: wasm.trap` / `restored: true`）、`phase=Disposed` 清理记录**不多一条**（仍 1 条，是旧实例那一次；失败的新版停在 `Failed` 不落 `Disposed`，装回的旧版实例 `Active` 且没有它的卸载记录）、账本 3 条（旧 `Disposed` 0.1.0 / 陷阱版 `Failed` 0.3.0 带 `wasm.trap` 错误 / 装回版 `Active` 0.1.0）、热换日志 `ok=false restored=true`（info）、没有 `reload restore failed` 行 |
| `w_m4_08b_resolve_failures_leave_the_old_instance_untouched` | AC3 | 解析期就失败，三种形状各跑一遍：① 版本不兼容（`api: ">=0.2.0 <0.3.0"`）→ `wasm.api_version`；② 字节坏（清单合法、组件字节是垃圾）→ `wasm.artifact`；③ 缺接口（`dynamic_services = false` + `dyn-consumer` 的组件 import 宿主绑定表不认识的服务接口）→ `wasm.interface_missing`。每次都判旧实例**一个字段没动**：同一份工厂（`Rc::ptr_eq`；旧清单钉在工厂里）、同一条 fiber（`same_fiber` + 同一 uid）、fiber 名下 effect 清单不变、账本 `snapshot()` 逐字段相等（不多条目、统计不动）、`phase=Disposed` 与装载成功日志都不多一条；多出来的只有一条热换 warn 行 `name=greeter-provider from=active to=active ok=false restored=false`；错误是解析器的 `internal` 根因（消息里带 `wasm.*` 码）且 `details` 带 `entry: reload` / `stage: resolve`（评审 minor 2）；事后 `greet` 仍可用且 `calls()` 接着累加（还是同一个旧实例，状态没被重置） |
| `w_m4_08b_a_failed_restore_only_warns_and_leaves_an_observable_failed_entry` | AC4 | 装回也失败（确定性造法见第 8 条）→ 只告警：热换那行 warn `name=greeter-provider from=active to=failed ok=false restored=false` + 一条 warn `reload restore failed: entry reload (greeter-provider): internal: old restore exploded`；不 panic；不半卸载 / 明确停在可观察状态：entry `Failed`、树上失败可见、fiber 句柄仍挂着（loader 的「重装前有 fiber ⇒ 句柄放回原处」，状态 `Disposed`）、`greeter` 服务不在表里、账本 3 条（原实例 `Disposed` / 换过工厂的旧版 `Disposed` / 陷阱版 `Failed`）且不多第四条；`error` 仍是第一次的根因（`wasm.reload` + `wasm.trap` + `restored=false`，第二次失败不进 `error`） |
| `w_m4_08b_an_entry_without_a_prior_factory_reports_wasm_reload_without_trying_to_restore` | AC3 / AC4 的边角（评审 minor 5） | 没有旧工厂的行（首装就在解析期失败 → entry 是 `Failed` 残行、无 fiber、`current_factory() == None`）**不试装回**：照常报 `wasm.reload`（根因 `wasm.trap` + `restored=false`）、打热换 warn 行（`name` 退回 entry 的 `name` 选项 = `./greeter-provider`）、**不**产生 `reload restore failed` 告警、不 panic；账本只多新版那一条 `Failed`（0.3.0） |
| `w_m4_08b_a_failed_entry_with_a_resolve_failure_reports_a_neutral_wasm_reload` | AC3 的边界（评审 minor 1） | `Failed` 残行（有旧工厂）上再撞解析期失败：loader 的 `to` 仍是 `Failed` → 走一次装回（装回也失败）；错误面是 `wasm.reload` 但措辞**中性**（`failed: `，不写 `failed to activate`），根因码 `wasm.api_version` 在消息里、`details` 带 `entry: reload` / `root: internal` / `restored: false`；热换 warn 行 `name=greeter-provider from=failed to=failed ok=false restored=false` + 一条 `reload restore failed` warn（装回那次的根因 `wasm.trap`）；账本 3 条（原实例 `Disposed` / 残行那版 `Failed` / 装回又装的陷阱版 `Failed`） |

#### 4.17.1 口径（T9 落地时定的，请 Leader / CTO 确认）

1. **`wasm.reload` 的触发面与措辞**（§7.5 码表；`ErrorCode::WasmReload` 在 T2 基线就有，本卡是它的第一个触发点；评审 minor 1）：错误消息**中性** —— `reload of entry {id} ({name}) failed: {根因码}: {根因消息}; restored={true|false}`（**不写死 `failed to activate`**：走这条路的不只有激活失败，还有「重装前 entry 已是 `Failed` 残行」时的解析期失败，见第 3 条），`details` 三行 `entry: {id}` / `root: {根因码}` / `restored: {true|false}`。根因就是第一次那条 `CordisError`（例如 `wasm.trap`）。修前措辞是写死的 `failed to activate`：边界用例 `w_m4_08b_a_failed_entry_with_a_resolve_failure_reports_a_neutral_wasm_reload` 的「措辞中性」断言因此会红（实测 panic 行：`措辞中性（failed:）：reload of entry reload (greeter-provider) failed to activate: internal: failed to import plugin module …`），改后绿。
2. **解析期失败（旧实例在跑时）不包 `wasm.reload`，错误追加两行可机读 `details`**（评审 minor 2）：错误是 loader 的既有映射（`import_failure`：`ResolveError::Other` → `internal`），消息里是 `failed to import plugin module <name>: wasm.<根因码>: <消息>`；本模块再追加 `details` 两行 `entry: <id>` / `stage: resolve`（与激活失败那条 `wasm.reload` 的三行形状对称）；`restored = false`（没卸旧实例，没有可装回的）。三种解析期形状的用例都断言了这两行 `details`。
3. **「装不上」的判据 = loader 的 `ReloadOutcome::to == EntryPhase::Failed`**（取产物失败时旧实例原样在跑、`to` 保持原样；激活 / spawn 失败 `to = Failed`）。**已知边界**：重装前 entry 本身就是 `Failed` 的残行时，解析期失败也会是 `to = Failed` → 会拿旧工厂试一次装回（有旧工厂时），这一路也包成 `wasm.reload`（措辞中性 `failed:`，`details` 的 `root:` 是 `internal`、消息里带解析器的 `wasm.<根因码>`）；装不上照常报错、不 panic、不留半卸载。边界用例 `w_m4_08b_a_failed_entry_with_a_resolve_failure_reports_a_neutral_wasm_reload` 钉住这一路的 `to` / `error` 形状与日志（`from=failed to=failed` + 一条 `reload restore failed` warn）。
4. **「旧实例清理记录」的口径** = `wasm` 门面里带 `phase=Disposed` 的卸载日志（§10.2「卸载」一行，格式 `name=… instance=… phase=Disposed effects=…`）。AC1 成功热换恰好 1 条（旧实例）；AC2 失败 + 装回**不多一条**（仍 1 条）：失败的新版停在 `Failed` 不落 `Disposed` 日志（T8 口径），装回的旧版实例 `Active`、没有它的卸载记录（用例还判它没有出现在任何 `phase=Disposed` 行里）；AC4 装回也失败时是 2 条（原实例 + 换工厂那次卸掉的旧版），陷阱版失败不多。
5. **`ok` / `restored` / `from` / `to` 与日志**：`ok` = 新版本激活成功；`restored` = 走了一次装回且装回回到 `Active`；`from` / `to` 是 `EntryPhase`（不另立枚举）。§10.2 的热换那行 `name=… from=… to=… ok=… restored=…` 走 `entry.ctx().logger("wasm")`（label 固定 `wasm`，不带 `:<插件>` 后缀）；`ok || restored` 打 **info**，其余打 **warn**（§8.6 第 6 步「只告警」）。`name` 取重装前 fiber 的 `Fiber::name()`（= 旧清单名），没有 fiber 时退回 entry 的 `name` 选项。`ReloadReport::id` 是 `Entry::id()` 的完整 id。
6. **停用的行 / `Err`**：`disabled` 的行不重挂（`ok=false restored=false error=None`，不动树、不打热换日志）；`reload_entry` 自己回 `Err`（id 不存在 / 树已释放）原样上抛 `CordisError`、不打日志（树上就已经做不了）。
7. **`reload_entry` 之前先记旧工厂**：装回用的是重装**前**的 `entry.current_factory()`（工厂里钉着旧字节与旧清单，磁盘上已经换文件也装得回，§8.1 第 3 步）；不重新解析名字（重新解析只会又拿到坏产物）。
8. **「装回也失败」的确定性造法**：与 M3 HMR 的 `h3_b3_restore_failure_reports_the_original_error` 同一手法 —— 测试先把 entry 的当前工厂换成「只成功一次」的包装 `FlakyFactory`（第一次 `spawn` 委派给真旧工厂、旧版本真的在跑，之后回错 `internal: old restore exploded`），于是装回那一次必失败；第二次失败只进 warn、`error` 仍是第一次的根因（M3 口径）。旧的 wasm 工厂字节仍钉在包装里的真工厂上，不是假造「装回成功」。
9. **热换的失败路径不依赖 T8 的延后 restart**：新版激活失败走 `apply` 返回错（T4 口径）、装回是另一次 `apply`，都不是 §8.5 的运行期故障（那条才需要 `fiber.restart()` 与可运行点）。所以 `auto_tick = None` 下热换不需要 `advance_epoch()`，T8 记的「延后 restart 只有下一次进 guest 才兑现」在换版场景上不构成依赖（用例全程不推 epoch）。
10. **新公开面未进 `docs/embedding-contract.md`**：`cordis_wasm::reload_entry_with_rollback` 与 `ReloadReport` 是 `cordis-wasm` 的加性导出，但本卡卡片范围不含 `docs/embedding-contract.md`，没有补 API 行 —— 请 Leader / CTO 定是否回填（T10 收尾可一并做）。它不引入新的 swap 入口：机制面全是 loader 的既有重载入口，`cordis-loader` / `cordis-plugin-hmr` `git diff` 为空。
11. **新夹具（2 个，只依赖 `cordis-plugin-sdk`）**：`guest/reload_provider`（清单名 `greeter-provider`、`version: 0.2.0`、export 同一个 `greeter` 接口、`greet` 回应 `hello <name> from 0.2.0` —— 「服务由新版提供」能从服务返回值读出来）与 `guest/reload_trap`（清单名 `greeter-provider`、`version: 0.3.0`、`start` 里 panic，且在 trap **之前不登记任何 guest 清理** —— 失败实例不产生清理记录，AC2 的「清理记录不多一条」才不含混）。`guest/Cargo.toml` 的 members 与 `scripts/build-guest-fixtures.sh` 各加这两份；`crates/cordis-wasm/tests/fixtures/` 现在 19 份：**既有 17 份逐字节未变**，新的两份 `sha256` 是 `fa00582e765c035f678218d2c12e816d27ce4ddbb5c79a5a3b083163c0f8a6ba  reload-provider/reload_provider.wasm` 与 `dac8a191d67de9332afe8a62a46d503c91042807855ede0a6853e450112243e3  reload-trap/reload_trap.wasm`（重跑 `CARGO_TARGET_DIR=/target/guest bash scripts/build-guest-fixtures.sh` 后哈希不变；`manifest.yaml` 与 `guest/` 源码逐字一致）。
12. **§9.3 第 8 步的示例宿主热换未落，给 T10**：`crates/cordis-runtime/examples/wasm_host.rs` 本卡未改（卡片允许但非必需；T10 的卡本来就写「示例宿主按 §9.3 补到九步（含热换那一幕）」）。第 8 步的行为由 `tests/reload.rs` 按同一接线顺序（`WasmHost` → `WasmResolver` + `LoaderPlugin` → 一条 `name: ./greeter-provider` 的 entry → 换产物 → 热换）判；示例宿主补那一幕时直接调 `reload_entry_with_rollback` 即可。
13. **装回的成功判据是「回到 `Active`」**（评审 minor 4）：`reload_entry_with` 回来要 `current.is_none() && to == Active` —— `Disabled` / `Pending` 不算装回成功（装回是「旧版本继续服务」，停用 / 缺依赖都不算）。这比 HMR `crates/cordis-plugin-hmr/src/plugin.rs` 的 `current.is_none() && !matches!(to, Failed | Disabled)` 更严（它只排 `Failed` / `Disabled`，`Pending` 算装回成功）；按 M4 口径取更严的这一档，**两处判据的分叉记给 T10**（收口时若把判据收进 loader 一处，以 loader 为准）。装回的实例没回到 `Active` 时按「装回失败」处理：`restored = false` + 一条 `reload restore failed` warn（原因写 `the prior plugin did not come back (entry phase = …)`）。
14. **边角与相位重读（评审 minor 5）**：① 装回那趟 `reload_entry_with` 自己回 `Err`（entry 不在 / 树释放）时，树没被这趟动过，报告的 `to` 取**重新读到的树的相位**（`current_entry_phase`，不再写死 `Failed`；单测 `current_entry_phase_mirrors_the_tree_and_falls_back_to_failed` 钉住「停用行给 `Disabled`、id 不在树上才兜底 `Failed`」—— 把 helper 改回常量 `Failed` 该单测即红）；② **没有旧工厂**的行（首装就在解析期失败 → `Failed` 残行、无 fiber、`current_factory() == None`）**不试装回**：照常报 `wasm.reload`（`restored=false`）、打热换 warn 行（`name` 退回 entry 的 `name` 选项），不产生 `reload restore failed` 告警 —— 用例 `w_m4_08b_an_entry_without_a_prior_factory_reports_wasm_reload_without_trying_to_restore` 钉住；③ `reload_entry_with` 真回 `Err` 的集成路径在本层不可达（要 entry 在两次调用之间消失），只有单测钉住相位重读这一半，记在 PR 未覆盖项。
15. **解析期失败也打一条热换 warn 行**（评审 minor 6，Leader 认可现状、只记账）：方案 §10.2 的「热换」那行写「§8.6 第 4 / 5 / 6 步」，而解析期失败（第 2–3 步）本模块也打 `ok=false restored=false` 一行 —— 属纯加性的可观测性，不改；待 T10 回填方案 §10.2 措辞时写准（改成「§8.6 第 2–6 步」或等价说法）。

**既存断言**：一条未改（`crates/cordis-wasm/tests/` 里除本卡新建的 `reload.rs` 之外没有改动；T4–T8 的单测与集成断言字面一致）。

**门禁（本卡实测；评审返工后复跑）**：`cargo test --workspace` exit 0（**91** 个 `test result: ok` 行、ok=**739** / failed=0；返工前 736，T8 时 732）；`cargo test -p cordis-wasm` exit 0（**135 条**：44 单测 + 11 adapter + 11 dynamic + 13 events + 16 failures + 7 host + **6 reload** + 15 resolver + 7 services + 3 timers + 2 doctest；返工前 132，T8 时 128）；`cargo test -p cordis-wasm --test reload` exit 0（6 passed）；`cd guest && cargo test -p cordis-plugin-sdk` exit 0（10 passed / 2 ignored）；`bash scripts/check-deps.sh` exit 0（PASS 15 / FAIL 0）；`bash scripts/check-parity-items.sh` exit 0（40 / 38 / 2 / 缺项 0）；`bash scripts/check-wasm-parity-items.sh` **缺项 6**（= T8 时的 6，本卡未增未减；缺项 0 归 T10）；`cargo fmt --all -- --check` exit 0；`cargo clippy --workspace --all-targets -- -D warnings` exit 0；`cargo doc --workspace --no-deps` exit 0（2 条既有 warn：`cordis_wasm` 的 `engine` 私有 intra-doc 链接、`cordis-core` 的 `ConfigOps::resolve_resolved`，本卡未新增）。

### 4.18 M4 汇总（W-M4-01–13 的落点与计数；T10 收尾）

M4（issue #5）的用例面与门禁一页看清（逐卡明细见 §4.11–§4.17 与 `crates/cordis-wasm/tests/`）：

| W-M4 | 判定面 | 用例落点（文件 → 用例名） |
| --- | --- | --- |
| W-M4-01 | 四阶段 / 生命周期（AC-01） | `tests/adapter.rs` → `w_m4_01_hello_runs_the_four_lifecycle_phases_once`；`tests/parity.rs` → `w_m4_11_01_lifecycle_activation_and_reactivation_match_native` |
| W-M4-02 | 类型化服务两条消费者路径（AC-02 第一条） | `tests/services.rs` → `w_m4_02_typed_service_reaches_native_and_guest_consumers` / `w_m4_02_service_imports_drive_inject_and_converge_on_provider_unload` / `w_m4_02_duplicate_provide_reports_service_conflict`；`tests/parity.rs` → `w_m4_11_04_service_provide_and_duplicate_conflict` / `w_m4_11_05_service_consume_and_convergence` / `w_m4_11_12_typed_service_needs_the_host_table` |
| W-M4-03 | 事件双向桥（AC-03） | `tests/events.rs` 的 13 条 `w_m4_03_*`；`tests/parity.rs` → `w_m4_11_06_host_event_to_plugin_registration_order_matches_native` / `w_m4_11_07_plugin_event_to_host_is_a_form_replacement` / `w_m4_11_08_same_instance_reentry_is_a_form_replacement` / `w_m4_11_09_event_payload_types_are_a_form_replacement` |
| W-M4-04 | 清理按序各一次（AC-04） | `tests/adapter.rs` → `w_m4_04_guest_cleanups_fire_once_in_reverse_order`；`tests/parity.rs` → `w_m4_11_10_cleanup_order_lifo_each_once_matches_native` |
| W-M4-05 | 卸载残留 0（AC-05） | `tests/timers.rs` 的 3 条 `w_m4_05_*`；`tests/failures.rs` → `w_m4_05_unloading_leaves_no_kernel_registrations_and_releases_the_instance` |
| W-M4-06a–d | 四类失败 + 可读错误（AC-06） | `tests/failures.rs` 的 `w_m4_06_*`（16 条）；`tests/parity.rs` → `w_m4_11_03_activation_failure_error_semantics_match_native` |
| W-M4-07 | 失败后宿主仍能装 / 卸、健康插件照常（AC-07） | `tests/failures.rs` → `w_m4_07_other_plugins_and_the_host_keep_working_after_each_failure_class`；`tests/parity.rs` → `w_m4_11_11_failure_isolation_matches_native` |
| W-M4-08a · b | 热换成功 / 起不来装回（AC-08） | `tests/reload.rs` 的 6 条 `w_m4_08a_*` / `w_m4_08b_*`；`crates/cordis-runtime/tests/wasm_smoke.rs` 与 `examples/wasm_host.rs` 第 8 步 |
| W-M4-09 | 内核零特化（AC-09） | `scripts/check-ac09-kernel-zero-specialization.sh`（6 PASS；移掉 `cordis-wasm` 后的临时副本里 `cargo test -p cordis-core -p cordis-loader` 48 个 test result 行、ok=480 / failed=0） |
| W-M4-10 | guest 只依赖 SDK、组件能跑（AC-10） | `tests/adapter.rs` → `w_m4_10_hello_only_depends_on_the_sdk_and_the_component_runs`；`guest/cordis-plugin-sdk` 宿主侧单测 |
| W-M4-11 | 同一组行为原生 / 动态一致（AC-11） | `tests/parity.rs` 的 14 条 `w_m4_11_*`（W-01–W-14 各一条；六条成对跑：W-01 / W-04 / W-05 / W-06 / W-10 / W-11；W-07 / W-08 / W-09 / W-12 按账本断形态替换；W-02 / W-03 / W-13 / W-14 同「同」行逐条比对） |
| W-M4-12 | 第一个使用场景（AC-12） | `tests/adapter.rs` → `w_m4_12_guest_logs_go_through_the_kernel_logger`；`examples/wasm_host.rs` + `tests/wasm_smoke.rs`（§9.3 九步） |
| W-M4-13 | 宿主不认识的服务接口（动态桥，v1.1；AC-02 第二条） | `tests/dynamic.rs` 的 9 条 `w_m4_13_*` |
| W-16 / W-17 | 两条「不可表达」边界行 | `tests/dynamic.rs` → `w_16_dynamic_service_interface_violations_are_unsupported_before_load` / `w_17_synchronous_callback_chain_a_b_a_returns_err_and_does_not_cascade` |

**W 账本 17 行 ↔ 具名用例（T10 收尾）**：`bash scripts/check-wasm-parity-items.sh` → `W 行 17 / 有具名用例 17 / 缺项 0`（缺项 6 → 0；接进 CI 的 `lint` job 与 `make check-wasm-parity`）；`docs/parity.md` §10 的 17 行「判定列」不动（只补 `w_m4_11_` 那组用例）。

**T10 门禁实测（2026-12-23；计数见下，命令与退出码记在任务 PR）**：

- `cargo test --workspace` exit 0；`cargo test -p cordis-wasm` exit 0（**149 条** = 44 单测 + 11 adapter + 11 dynamic + 13 events + 16 failures + 7 host + **14 parity** + 6 reload + 15 resolver + 7 services + 3 timers + 2 doctest）；
- `cargo test -p cordis-runtime --features wasm --test wasm_smoke` exit 0（1 passed：§9.3 九步）；`cargo run -p cordis-runtime --features wasm --example wasm_host` 输出含 `helloworld`、第 7 步 `entry phase = active`、第 8 步两次热换与第 9 步计数行（`Active 实例 = 0 / wasm 服务 = 0 / event hooks = 0 / timer pending = 0 / root effects = 0`）；
- `cd guest && cargo build --release --target wasm32-wasip2` exit 0；`cd guest && cargo test -p cordis-plugin-sdk` exit 0；
- `bash scripts/check-deps.sh` exit 0（PASS 15 / FAIL 0）；`bash scripts/check-parity-items.sh` exit 0（40 / 38 / 2 / 缺项 0）；`bash scripts/check-wasm-parity-items.sh` exit 0（17 / 17 / 缺项 0）；`bash scripts/check-ac09-kernel-zero-specialization.sh` exit 0（PASS 6 / FAIL 0）；`bash scripts/lint-wiki.sh` exit 0；
- `cargo fmt --all -- --check` exit 0；`cargo clippy --workspace --all-targets -- -D warnings` exit 0；`cargo doc --workspace --no-deps` exit 0。

**剩余项（T11，未做 —— M4 不写成「已完成」）**（**T10 交付时点 · 历史记录**）：M4 的**实现与三条退出条件已具备**（2026-12-23，T10 收尾），但资源实测九项 + K-2 首轮复核材料（`docs/tech/m4-resource-measurement.md`，交负责人签字）**还没做**；未签前按 §9.5 的建议线走 —— 阈值判定里 `max_instances`（§4.16.1）与 `MAX_EVENT_DRAIN`（§4.14.2 ④ / §4.16.1 ④）两条仍记给 T11 + 负责人（**该归属已随 2026-12-23 的签字改准**：本文件 §4.16.1 第 3 条 `max_instances` = **已签接受 64**、第 4 条 `MAX_EVENT_DRAIN` = **已签接受 64**；本段是 T10 交付时点的记录，**除段末括注的引用校正外，本段原文保留**）。

> **后续（2026-12-23）**：T11 材料已交、负责人已签（`docs/tech/m4-resource-measurement.md` §7 七行签字栏，签字日期 2026-12-23：本轮 K-2 = **可接受（未触发）**；`max_instances` = **接受 64**、`MAX_EVENT_DRAIN` = **接受 64**），T12 补齐 `max_instances` 上限判定与 `auto_tick` ticker 线程并重测第 8 项（§4.20），**M4 已完成（2026-12-23）**。本段保留为 T10 交付时点的记录。

**T10 两条口径（记在 §4.18，供复核）**：

1. **W-M4-11 的 14 条对拍用例在 `crates/cordis-wasm/tests/parity.rs`**：每条都是「原生 fixture（同文件里的 `FnPlugin` 闭包插件，用 `cordis-core` 直接写）+ guest 实现（真组件）」两份，逐条比可观察轨迹（状态序列 / 事件顺序 / 清理顺序 / 错误语义）。报文比对前剥掉 guest SDK 拼的 `<target>: ` 前缀（两侧正文逐条可比；W-14 的门面名 `wasm:hello` 另行断言）—— 不是放宽断言：前缀不进账本口径。
2. **W-11 的失败实例清理回滚用 `early-dispose`（`start` 回 `Err`）而不是 `fail-guest` 的 `trap`**：`trap` 会把 wasm 实例毒化（之后的 `run-effect` 也拿 `wasm.trap: cannot enter component instance`），guest 清理跑不了 —— 这是 T8 已知口径（`reload_trap` 在 trap 前不登记清理）。「失败实例的资源按归属清」在两条实现上可比的形态是 `apply` 回 `Err` 的内核回滚（原生 effect disposer ↔ guest `run-effect` 各一次）。

### 4.19 M4 / T11 的资源实测（不是用例；无编号 W 行）

T11 不加行为用例、不动库代码：交付物是 `docs/tech/m4-resource-measurement.md`（方案 §9.5 九项实测表 + K-2 首轮复核材料；T11 交付时点签字处留白，**负责人 2026-12-23 已签**）+ 可复跑的驱动 `scripts/measure-resources.sh`（第 1–3 项直调 cargo / size / nm；第 4–9 项走独立 workspace `scripts/resource-measure`，实测用 guest 在 `scripts/resource-measure/guest/`，不进 `guest/` 的 workspace、不动 `tests/fixtures/` 的 19 份夹具）。复跑：`CARGO_TARGET_DIR=/target bash scripts/measure-resources.sh`（容器里；需要 `wasm32-wasip2` target）。本卡**不改** `docs/parity.md` 的 17 行判定列、不改 M4 的完成口径（T11 交付时点；**负责人 2026-12-23 已签，见下与 §4.20**）。

> §4.18 末尾那句「剩余项（T11，未做…）」是 T10 交付时点的记录；**T11 材料已于 2026-12-23 交**。**K-2 结论要带时点**：T11 时点的结论 = 未触发（可接受）；**T12 重测第 8 项后结论已变**（`auto_tick = Some(5ms)` 的 10 s CPU = 60–70 ms，越 10 ms 接受线与 50 ms 触发线）—— 见 §4.20 与 `docs/tech/m4-resource-measurement.md` v1.3 §7：按建议线时第 8 项的机械条件（越触发复核线）已满足、判据第二半（负责人判「不可接受」）没有默认值，**当时未签（K-2 未结案）**；**负责人 2026-12-23 已签：本轮 K-2 = 可接受（未触发）**（原文「没问题啊，这点代价比 node 技术栈要好吧」）⇒ **K-2 已签：可接受（未触发），不触发复核**；`max_instances` 的上限判定已由 T12 实现、阈值**已签 = 64**；`MAX_EVENT_DRAIN` **已签 = 64**（`docs/tech/m4-resource-measurement.md` §7 七行签字栏，2026-12-23）；第 8 项超 10 ms 接受线是已知（该线低于平台裸线程地板 40–60 ms，线不改、不重复触发 K-2）；**M4 已完成（2026-12-23）**。本文件 §4.16.1 的阈值归属仍是事实源、不改（**已随 2026-12-23 的签字改准**：§4.16.1 第 3 条 `max_instances` = **已签接受 64**、第 4 条 `MAX_EVENT_DRAIN` = **已签接受 64**，不再有「阈值归 T11 + 负责人」的未签读法）。

### 4.20 M4 / T12 的两个实现缺口（`max_instances` 上限判定与 `auto_tick` ticker 线程；无 W 行编号）

T12（`m4_t12_gaps`，用户直接交办）补 M4 方案 **§7.6** 与 **§2.6 / §9.5 第 8 项**两处实现缺口 —— 就是 T8 / T11 记在 §4.16.1 第 2 / 3 条与 `docs/tech/m4-resource-measurement.md` 的「上限本体没做 / ticker 未接线」：

- **① `max_instances` 上限判定（§7.6）**：`crates/cordis-wasm/src/adapter.rs` 的 `WasmPlugin::activate` 在 `registry.spawn` / `build_store` **之前**按 `WasmRegistry::live_count()`（T8 的占位口径：`Store` 还在就占位，延后失败也算）判上限；`live_count() >= max_instances` → **拒绝装载**，错误码 **`wasm.trap`**（不新增第 15 个 `wasm.*` 码），message 说明是宿主实例数上限（`plugin …: host instance limit reached (max_instances = N, live instances = M)`）。检查在 `spawn` 之前 ⇒ 被拒的这次**不落账本条目、不占名额**；卸一个（`Store` 释放 → `live_count` 下降）名额立刻归还。默认 `max_instances = 64` 不动。
- **② `auto_tick` ticker 线程（§2.6 / §9.5 第 8 项）**：`crates/cordis-wasm/src/host.rs` 的 `EpochTicker`：`WasmConfig.auto_tick = Some(interval)` 时 `WasmHost::try_new` 起**一个**线程（`std::thread::Builder::name("wasm-epoch")`），周期用 `mpsc::recv_timeout(interval)`，到点只调 `Engine::increment_epoch()` —— **只碰 `Engine`**（`Send` / `Sync`），不碰内核 / adapter 的 `!Send` 状态（§5.2 唯一许可的跨线程用途）；`None` 时**不起线程**（行为与既有 `auto_tick = None` + 手动 `advance_epoch()` 口径一致，既有断言一条未改）；`WasmHost::advance_epoch()` 手动路径保持可用（仍 `increment_epoch` + `pump_pending_restarts()`）；宿主 drop → `EpochTicker::drop` 发停止信号并 join，线程不泄漏、不残留。观察面新增加性 getter `WasmHost::auto_tick_running() -> bool`（只报宿主是否持有 ticker，不读线程数）。
- **口径（评审 minor 1 / 2 / 5，T12 返工补）**：① `WasmLimits::validate` 拦 **`max_instances == 0` → `config.invalid`**（不采用「0 = 一个都不许装」：否则 `live_count() >= 0` 恒真，一切装载都被拒成插件侧的 `wasm.trap`，且与 `time_ms == 0` = 不设上限的语义相反；单测 `validate_rejects_zero_max_instances`，`adapter.rs` 注释同口径）；② `tick_ms` 只算 deadline（`set_epoch_deadline(ceil(time_ms / tick_ms))`），真正的推进周期是 `WasmConfig.auto_tick` 的 `interval` —— `time_ms` 的墙钟语义以 `auto_tick == Some(tick_ms)` 为前提，否则实际到期 ≈ `ticks × interval`（`Some(50ms)` + 默认 `tick_ms = 5` + `time_ms = 250` ≈ 2.5 s；`Some(1ms)` 偏紧 5×）；③ `auto_tick` 只拦零、不拦极小值（`Some(1ns)` 会退化成忙等）：选值口径写进 `config.rs`（建议 `≥ 1 ms` 并与 `tick_ms` 对齐），要收紧成 `validate` 归方案 / CTO，本卡不做。
- **AC3（被影响的口径，不夸大）**：T8 说「延后 restart 的可运行点 = 下一次进 guest / 手动 `advance_epoch`」。T12 的 ticker **没有**多出一个可运行点 —— 它只碰 `Engine`，不能跨线程碰 adapter 的 `PENDING_RESTARTS` / 内核状态（`!Send`）；所以生产宿主（无论 `auto_tick` 开没开）仍要自己周期性 `advance_epoch` 或靠后续 wasm 调用来兑现延后 restart。已改准 §4.16.1 第 2 条与 `adapter.rs` / `host.rs` / `lib.rs` / `config.rs` 的注释。
- **新用例**（`crates/cordis-wasm/tests/failures.rs`，普通命名、**不造 W 行编号**）：`max_instances_limit_rejects_the_third_instance_and_frees_the_slot_after_unload`、`auto_tick_interrupts_a_spinning_guest_without_a_manual_advance`（判据见 §4.16 表末两行）；线程可观察在 `crates/cordis-runtime/tests/wasm_smoke.rs` 的 `auto_tick_starts_one_ticker_thread_and_stops_it_when_the_host_is_dropped`（Linux 读 `/proc/self/task/<tid>/comm` 里名为 `wasm-epoch` 的线程：`auto_tick = None` 0 条、`Some(5ms)` 多 1 条、drop 后回基线；`std::fs` 只在 `crates/cordis-runtime/`，不碰 `check-deps.sh` 第 6 条）。
- **资源实测第 8 项重测**（细节与读数在 `docs/tech/m4-resource-measurement.md` §2 注 1 / 注 4、§4 末段、§7）：commit `2f91ac4…`、2026-12-23T06:54Z、同容器 / 同环境、三次复跑：`auto_tick = None` 线程 1 / 1、CPU 0.0 ms（不变）；`Some(5ms)` 线程 2 / 2（主线程 + `wasm-epoch`）、CPU **6 / 7 / 6 ticks = 60 / 70 / 60 ms** —— 线程线过、**CPU 越 10 ms 接受线与 50 ms 触发线**（裸 5 ms 唤醒线程对照 40–60 ms）：按 §11.3 K-2 判据，是否可接受归负责人判 —— **负责人 2026-12-23 已签：可接受（不触发复核）**；**M4 已完成（2026-12-23）**。第 8 项超 10 ms 接受线是已知（该线低于平台裸线程地板 40–60 ms，线不变、后续复测仍会显示超接受线，**不重复触发 K-2**）。
- **门禁（本卡实测；容器内 `-j 1` / `CARGO_INCREMENTAL=0`）**：`cargo test --workspace` exit 0（93 个 `test result: ok` 行、passed=756 / failed=0 / ignored=3）；`cargo test -p cordis-wasm` exit 0（152 条 = 45 单测 + 11 adapter + 11 dynamic + 13 events + 18 failures + 7 host + 14 parity + 6 reload + 15 resolver + 7 services + 3 timers + 2 doctest；返工新增 `limits::tests::validate_rejects_zero_max_instances`）；`cargo test -p cordis-runtime --features wasm --test wasm_smoke` exit 0（2 passed）；`cd guest && cargo build --target wasm32-wasip2` exit 0；`cd guest && cargo test -p cordis-plugin-sdk` exit 0（10 passed / 2 ignored）；`bash scripts/check-deps.sh` exit 0（PASS 15 / FAIL 0）；`bash scripts/check-parity-items.sh` exit 0（40 / 38 / 2 / 缺项 0）；`bash scripts/check-wasm-parity-items.sh` exit 0（W 行 17 / 有具名用例 17 / 缺项 0）；`bash scripts/lint-wiki.sh` exit 0（PASS 216 / FAIL 0）；`cargo fmt --all -- --check` exit 0；`cargo clippy --workspace --all-targets -- -D warnings` exit 0；`cargo clippy -p cordis-runtime --features wasm --all-targets -- -D warnings` exit 0；`cargo doc --workspace --no-deps` exit 0（既有 2 条 warn：`cordis_wasm` 的 `engine` 私有链接、`cordis-core` 的 `ConfigOps::resolve_resolved`；本卡新增的 2 条 `EpochTicker` 私有链接 warn 已改掉）。
- **边界**：默认值不动（`max_instances = 64`、`auto_tick = None`）；不新增 `wasm.*` 码；不改 `cordis-core` / `cordis-loader` / 五个插件包语义与既有断言；不改五个门禁脚本的判定逻辑；不授 WASI；不动 `docs/parity.md` 的 17 行判定列；不造 `w_m4_11_` 用例编号（缺项门仍 0）。`crates/cordis-wasm/Cargo.toml` / 根 `Cargo.toml` / `Cargo.lock` 未动（ticker 只用 `std::thread` 与 `std::sync::mpsc`）。

### 4.21 M5 的 Rust 落点（插件分发与市场链路：`cordis-plugin-store` + `rscordis`；附录 D 的 ID → 文件）

M5（issue #6）的用例面按 M5 技术方案**附录 D** 的 ID 记账（验收 17 条 + 支撑面）。**收口口径（2026-12-24）**：T1–T10 十张卡全部合入项目分支 `feature/cordis-rs-4`（末张 = T9 vendored 来源，PR #76，merge `1e9e344`），下表已无「归某卡 / 未落」的行 —— 每行都是仓库现行文件与现行用例名。**文件列以本仓库实际文件为准**：附录 D 写的是计划名，落地时几个文件按卡拆成了现行名字（下表注明）。`doctor` 相关（T6，PR #75）在 `crates/rscordis/tests/doctor.rs`（21 条）；**vendored 相关（T9）** 在 `crates/rscordis/tests/offline.rs`（9 条：离线三形态端到端 + 验收 14 / 16 正负向）与 `crates/cordis-plugin-store/tests/vendor.rs`（9 条：`vendor.lock` 解析 / `file` 越界 / 整文件摘要 / 超大组件，M5-U15）——`tests/offline.rs` 就是附录 D 记的那个文件名。

| ID（附录 D） | 判定面 | 实际落点（文件 → 关键用例） |
| --- | --- | --- |
| M5-AC01 | 验收 1：本地目录一条命令装起来 | `crates/rscordis/tests/local_install.rs` → `local_directory_install_enables_plugin_and_host_logs_helloworld`、`add_json_output_carries_the_section_7_2_fields` |
| M5-AC02 | 验收 2：真实 GHCR（`#[ignore]` + `CORDIS_E2E_GHCR=1`） | `crates/rscordis/tests/e2e_ghcr.rs` → `ghcr_publish_then_clean_home_install_and_host_boot`（pack → `publish --ref ghcr.io/casper-mars/helloworld:0.1.0` → 干净 home `plugin add helloworld@0.1.0 --registry ghcr.io/casper-mars --yes` → 锁 `source.kind=registry` + `source.ref` → 起宿主出现 `hello: helloworld` → SIGTERM 退出 0） |
| M5-AC03 | 验收 3：确认前不落盘；拒绝 / 非 TTY | `tests/local_install.rs` → `add_without_yes_in_non_interactive_mode_exits_2_and_writes_nothing`、`add_confirmation_rejects_with_cancelled_and_leaves_no_residue`、`add_confirmation_accepts_yes_case_insensitively` |
| M5-AC04 | 验收 4：载荷摘要不符被拒 | `tests/verify.rs` → `payload_digest_mismatch_is_plugin_digest_mismatch_exit_4`、`packaged_file_with_wrong_digest_is_digest_mismatch_exit_4`；发布侧 `tests/pack_publish.rs` → `pack_rejects_a_manifest_digest_that_does_not_match_the_payload` |
| —（挂起） | 验收 5：签名（本期不做） | — |
| M5-AC06 | 验收 6：缺接口、宿主仍能起 | `tests/verify.rs` → `missing_interface_is_wasm_interface_missing_exit_4_and_host_still_starts`；`tests/host.rs` / `tests/host_contract.rs`（宿主接线与坏 entry 隔离） |
| M5-AC07 | 验收 7：api 不兼容 | `tests/verify.rs` → `api_version_mismatch_is_wasm_api_version_exit_4`；发布侧 `tests/pack_publish.rs` → `pack_static_check_rejects_an_api_incompatible_plugin` |
| M5-AC08 | 验收 8：缺能力 | `tests/verify.rs` → `missing_capability_is_wasm_capability_denied_exit_4` |
| M5-AC09 | 验收 9：升级到起不来的 v2 | `tests/upgrade.rs` → `upgrade_to_trapping_version_exits_6_and_keeps_old_version_active` |
| M5-AC10 | 验收 10：回滚 | `tests/upgrade.rs` → `rollback_swaps_pointers_and_host_loads_the_previous_version`、`rollback_without_previous_exits_7_and_changes_nothing` |
| M5-AC11 | 验收 11：`remove` 三处清干净 | `tests/local_install.rs` → `remove_cleans_store_lock_and_entry_row`、`remove_version_requires_force_for_active_and_falls_back_to_previous` |
| M5-AC12 | 验收 12：`disable` / `enable` | `tests/local_install.rs` → `disable_and_enable_gate_the_host_and_keep_the_lock_untouched`、`enable_probe_failure_exits_6_and_keeps_the_row_disabled` |
| M5-AC13 | 验收 13：`doctor` 报不一致、不改文件 | `crates/rscordis/tests/doctor.rs` → 四种不一致各退出 8：`deleting_a_version_directory_is_store_missing_exit_8`、`tampering_the_lock_digests_is_digest_or_manifest_mismatch_exit_8`、`tampering_the_component_is_digest_mismatch_exit_8`、`an_entry_pointing_at_an_uninstalled_plugin_is_entry_broken_exit_8`；只读 `doctor_is_read_only_over_the_whole_home`（T6） |
| M5-AC14 | 验收 14：离线本地文件；载荷摘要不符被拒 | 本地单文件形态已落 `tests/local_install.rs` → `single_file_package_installs_and_keeps_the_original_component`；`--offline` 的 registry 拒绝在 `tests/registry_install.rs`（T7）；**离线本地单文件 / 目录**在 `tests/offline.rs`（T9）→ `offline_directory_install_succeeds_and_host_logs_helloworld`、`offline_single_file_install_succeeds_and_host_logs_helloworld`、`offline_index_forms_read_only_the_cache_and_never_fetch`（缓存 / 无缓存的索引形态）、`offline_blocks_registry_sources_without_invoking_wkg`；载荷摘要不符被拒见 `tests/verify.rs` → `payload_digest_mismatch_is_plugin_digest_mismatch_exit_4`、`packaged_file_with_wrong_digest_is_digest_mismatch_exit_4` 与 `tests/offline.rs` → `a_vendored_package_with_a_wrong_payload_digest_is_digest_mismatch_exit_4` |
| M5-AC15 | 验收 15：私有 registry 来源入锁（假 `wkg`） | `tests/registry_install.rs` → `private_registry_install_with_flag_lands_in_store_and_lock` 等 12 条（含工具缺失 / 版本不符 / 非 0 / 超时 / 落成 0 或 2 个文件的转译） |
| M5-AC16 | 验收 16：vendored | `crates/rscordis/tests/offline.rs`（T9）→ `vendored_install_lands_in_lock_with_vendor_source_and_never_touches_the_network`（`add hello@0.1.0 --vendor --offline --yes` → 锁 `source.kind=vendor` + `source.vendor=hello-0.1.0.wasm` + 起宿主日志 `helloworld` + 不调 `wkg` / 不抓索引）、`vendored_install_without_offline_flag_still_makes_no_network_call`、`a_single_changed_byte_in_a_vendored_component_is_vendor_mismatch_exit_8`（整文件摘要不符 → 退出 8、三处零写入）、`vendored_install_requires_a_vendor_lock_that_matches_the_vendor_directory`（缺锁 / 没列该版本 / `file` 对不上 / 缺文件） |
| M5-AC17 | 验收 17：两份 home | `tests/local_install.rs` → `two_homes_are_isolated` |
| M5-AC18 | 验收 18：索引 + `search` / `info` | `tests/index_search.rs`（15 条） |
| M5-U01 | 七条子命令 smoke（`--json` / 退出码） | `tests/cli.rs`（8 条：命令表对账 15 行、用法错 / 未知子命令的 `plugin.usage`、`--help` / `--version`、全局开关与 `--json` 错误外壳）；各命令自己的用例在各自文件（`local_install` / `upgrade` / `doctor` / `index_search` / `pack_publish`） |
| M5-U02 | 清单段往返：pack → 读回 → 载荷摘要一致；两次 pack 字节相同 | `crates/cordis-plugin-store/tests/package.rs` → `embed_round_trip_keeps_payload_digest_and_is_deterministic`；CLI 侧 `crates/rscordis/tests/pack_publish.rs` → `pack_writes_one_wasm_and_reports_path_size_digest_and_manifest`、`packing_twice_produces_identical_bytes` |
| M5-U03 | 清单段异常：缺段 / 多段 / 超大 / 非 UTF-8 | `crates/cordis-plugin-store/tests/package.rs` → `read_requires_exactly_one_manifest_section`、`oversized_manifest_is_rejected`、`oversized_component_is_rejected`、`non_utf8_manifest_is_rejected`、`embed_rejects_non_components_and_already_embedded_components`；CLI 侧 `tests/verify.rs` → `broken_single_file_packages_are_package_invalid_exit_4` |
| M5-U04 | 保留名拒装 | `tests/verify.rs` → `reserved_names_are_rejected_with_name_reserved_exit_4` |
| M5-U05 | 锁往返、版本校验、指针约束 | `crates/cordis-plugin-store/tests/lock.rs`（9 条） |
| M5-U06 | 条目文件保留 `config`、只改 `disabled` | `crates/cordis-plugin-store/tests/entries.rs`（7 条） |
| M5-U07 | 索引容错 | `crates/cordis-plugin-store/tests/index.rs`（11 条） |
| M5-U08 | 工具适配器：缺失 / 版本 / 非 0 / 超时的转译 | `tests/tool.rs`（16 条，假 `wkg`）+ `tests/tool_env.rs`（1 条）；发布侧 `tests/pack_publish.rs` → `publish_translates_tool_failures_per_the_code_table` |
| M5-U09 | 崩溃残留只报不修 | `tests/doctor.rs` → `tmp_residue_is_an_info_item_and_doctor_leaves_it_alone`（`.tmp` 残留只报信息、doctor 不清理）+ `doctor_is_read_only_over_the_whole_home`（残留文件仍在、整树快照一致）（T6） |
| M5-U10 | 并发写：第二个进程拿不到锁 | `tests/local_install.rs` → `concurrent_write_is_state_conflict_with_the_lock_holder_pid` |
| M5-U11 | 幂等 `add`（同摘要 0、异摘要冲突） | `tests/local_install.rs` → `idempotent_add_same_digest_exits_0_without_writing`；`tests/verify.rs` → `same_version_with_different_payload_is_digest_conflict_exit_7` |
| M5-U12 | 坏 entry 不拖垮宿主 | `tests/host.rs`（7 条）；`tests/host_signals.rs`（4 条） |
| M5-U13 | `doctor` 只读 | `tests/doctor.rs` → `doctor_is_read_only_over_the_whole_home`、`empty_home_reports_nothing_to_check_exits_0_and_is_not_created`（不建 home）、`findings_suppress_the_nothing_to_check_line`（T6） |
| M5-U14 | 索引缓存 / 陈旧 / `--offline` | `tests/index_search.rs`（15 条） |
| M5-U15 | `vendor.lock` 校验 | `crates/cordis-plugin-store/tests/vendor.rs`（9 条，T9）→ `valid_vendor_lock_parses_into_four_fields`、`empty_and_packages_missing_are_an_empty_table`、`malformed_documents_are_vendor_mismatch`、`malformed_packages_are_vendor_mismatch`、`files_outside_the_vendor_directory_are_rejected`、`verify_vendor_package_checks_the_whole_file_digest`、`verify_vendor_package_rejects_a_file_outside_vendor_dir`、`verify_vendor_package_rejects_an_oversized_component_before_reading_it`、`load_vendor_lock_reads_the_file_and_reports_a_missing_one`；CLI 面 `crates/rscordis/tests/offline.rs`（上）与 `tests/doctor.rs` → `vendor_lock_matches_the_vendor_directory_or_warns`、`d13_uses_the_shared_vendor_lock_rules`（D13，与 `add --vendor` 同一份实现） |
| M5-U16 | 手工装法仍可跑 + `doctor` 标未托管 | 手工装法（路径 entry）已落 `tests/host.rs` → `manual_path_entry_in_cordis_yaml_still_works`；`doctor` 的未托管项落 `tests/doctor.rs` → `manual_cordis_yaml_entries_are_info_entry_unmanaged_and_never_errors`（T6） |

**用例计数（M5 收口态，2026-12-24，commit `1e9e344`；`cargo test` 默认不含 `#[ignore]`）**：`cordis-plugin-store` 7 个文件 **68 passed / 0 failed**（check 15 / entries 7 / home 8 / index 11 / lock 9 / package 9 / **vendor 9**）；`rscordis` 17 个用例文件 + `src/` 的 5 条单测 = **192 passed / 0 failed / 1 ignored**（cli 8 / doctor **21** / e2e_ghcr **1 条 ignored** / error_codes 10 / host 8 / host_contract 3 / host_signals 4 / index_search 15 / local_install 19 / **offline 9** / pack_publish 17 / registry_install 12 / resolve 18 / tool 16 / tool_env 1 / upgrade 15 / verify 11）。`cargo test --workspace` 全绿（122 个 `test result: ok` 行、FAILED 0 行）。**真跑一次的 GHCR 端到端** = `CORDIS_E2E_GHCR=1 cargo test -p rscordis --test e2e_ghcr -- --ignored --nocapture`（1 passed；命令与退出码记在任务 PR）。

**doctor（T6 / §8.6 / §10.3）的落点**：`crates/rscordis/src/doctor.rs`（D1–D16 全量、只报不改、不启动插件；D1–D4 / D7 / D8 / D10 走 store 的 `check_structure`，D2 判据与宿主解析期共用 `locate_version` + `VersionFiles::component`；D16 与宿主共用 `host::wasm_config` / `host::wasm_config_error`）；用例 `crates/rscordis/tests/doctor.rs`（21 条：四种不一致各退出 8 / 只读整树快照 / `--json` 字段 / `--fast` 跳 D6 / 健康与空 home / D5·D9·D10·D11·D12·D13·D14·D15·D16·D1·D7 / 「无可检查项」与 finding 互斥）；文档见 `docs/plugin-distribution.md` §5.11。

**发布侧（T10 / §8.8）的落点**：`crates/rscordis/src/publish.rs`（`pack` = 读目录 → 载荷摘要 → 静态校验 → 末尾纯追加 `cordis.manifest` 段 → 单个 `.wasm`；`publish` = `wkg oci push` + 打印 `index_entry`）；用例 `crates/rscordis/tests/pack_publish.rs`（happy path / 两次一致 / 清单已有 digest 不重复 / 摘要不符 / 静态校验拦坏包 / 非目录输入与目录输出 / 人读输出 / 目录与文件两种 publish / 坏包不调工具 / 工具三类失败转译 / `--offline` / 空 ref / `index_entry` 形状；条数以上面计数行的 `pack_publish 17` 为准）。

**`wkg` 版本线**：支持的线 = `0.16.x`（实测 `wkg 0.16.3`；`SUPPORTED_VERSION_LINE = "0.16.x"` / `SUPPORTED_MAJOR = 0` / `SUPPORTED_MINOR = 16`）——按 M5 方案 §9.1 的「实施时把实际版本写进 `docs/plugin-distribution.md` 与 `doctor` 的输出；版本不符在验收前对齐」对齐，`plugin.tool_version` 的负向用例（假 `wkg` 报不在线的版本）随之改到新线。

### 4.22 M5 服务名口径的映射（U5 / P19 / U6 + 上游 2 个 spec / 8 条用例 + 5 个既有 spec 的核对，其中 3 个改名）

M5 技术方案写的是 §4.19，但本清单的 §4.19 已被「M4 / T11 的资源实测」、§4.21 已是「M5 的 Rust 落点」，所以本次落在下一个空闲节号 **§4.22**；内容与方案 §6.7 逐条对应。口径来源：`docs/parity.md` §5 的 U5 / U6 / P19 三行与 §9 的「M5 · 服务名口径」（K2-B1 / L4-B1）；迁移说明见 `docs/migration.md`；契约条款见 `docs/embedding-contract.md` §1 第 7 条。

**U5 / P19 / U6 的落点**

| 项 | 落点 / 理由 |
| --- | --- |
| U5（上游 #383：关联名分隔符改冒号） | **不适用**：Rust 的服务名是整串字面量，没有「关联名」概念 —— 内核不拆冒号、不拼 a:b，也不从 a 推导 a:b（契约 §1 第 7 条）。若服务键沿用上游的关联名写法，改写约定见 `docs/migration.md`（迁移说明 U5 行），内核没有可测的行为面 |
| U6（`on` / `once` 去 boolean 简写） | **不适用**：Rust 的监听入口只收 `HookOptions`（`on` / `once` / `on_with`），没有 boolean 第三参；行为由既有用例 `prepend_puts_a_hook_in_front_of_its_event`（`crates/cordis-core/tests/events.rs`，prepend 只经 `HookOptions`）与 `s_evt_04_once_runs_exactly_once`（`crates/cordis-core/tests/events.rs`，once 语义）覆盖 |
| P19（点号到冒号的归一垫片） | **反向**：由两条新用例钉「不归一」—— `k2_b1_service_names_are_compared_literally`（`crates/cordis-core/tests/service_names.rs`）与 `l4_b1_entry_scope_keys_are_compared_literally`（`crates/cordis-loader/tests/scope_keys.rs`），期望与上游相反：旧写法不解析到新名（AC-08 的断言入口；AC-09 的 loader 影响） |

**上游新增 spec 一**：`scripts/cordis-associate.spec.ts`（6 条，d87fa15 不存在）

| # | 上游用例标题 | 映射 | 落点 / 理由 |
| --- | --- | --- | --- |
| 1 | resolves colon-separated associated services on get, set, and def site | 不适用 | Rust 没有 associate / tracker：服务名是整串，没有父子关联解析（契约 §1 第 7 条） |
| 2 | governs associated service access by the def site rather than the caller | 不适用 | 同上；「方法调用看到哪个 ctx」的语义已在 K15 判「不要 Proxy / this」里收住 |
| 3 | supports mixin targets using colon-separated associated names | 不适用 | Rust 没有 mixin 机制 |
| 4 | silently normalizes legacy dot-separated service keys across Core APIs (P19) | **反向**：由 `k2_b1_service_names_are_compared_literally` 钉「不归一」 | 期望与上游相反：旧写法不解析到新名（AC-08 的断言入口） |
| 5 | normalizes the composed key of a hand-written dotted tracker (P19) | 不适用（Rust 无 tracker 组合键）；「两边拼出同名才解析」由 `k2_b1_…` 覆盖 | — |
| 6 | normalizes legacy dot keys in Loader entry inject, isolate, and intercept (P19) | **反向**：由 `l4_b1_entry_scope_keys_are_compared_literally` 钉 | loader 的 isolate / intercept 键按字面（AC-09 的 loader 影响） |

**上游新增 spec 二**：`scripts/cordis-core-event-options.spec.ts`（2 条）

| # | 上游用例标题 | 映射 | 落点 / 理由 |
| --- | --- | --- | --- |
| 7 | prepends only through the EventOptions object | 不适用（形态本来就不同：Rust 的 `on_with` 只收 `HookOptions`） | 既有用例 `prepend_puts_a_hook_in_front_of_its_event` 覆盖行为 |
| 8 | treats a boolean third argument to once() as ordinary listener options | 不适用（Rust 的 `once` 没有 boolean 第三参） | 既有用例 `s_evt_04_once_runs_exactly_once` 覆盖 once 行为 |

**5 个既有 spec 的核对（其中 3 个改了服务名；标题未变、映射不动 —— 在 e018ed8 上逐条核对，结论按实测写）**

| spec | 改了什么（e018ed8 实测） | 用例数（d87fa15 → e018ed8） | 映射影响 |
| --- | --- | --- | --- |
| packages/boot/app-boot/tests/app-boot.spec.ts | **无服务名改动**；只有一行无关改动（`auditStartupEntries` 的 `requiredIds` 加 `'credentials'`，dsh 产品层，不进 M3 / M4 账本） | 未变（标题集合前后一致） | 无 |
| packages/boot/hmr/tests/modules.spec.ts | 服务名：`test.revision` → `test:revision`（点号 → 冒号，改用例体里的 provide / inject / get） | 未变（标题集合前后一致） | 无 |
| packages/boot/hmr/tests/profile.spec.ts | **零改动**（d87fa15 → e018ed8 无 diff） | 未变（标题集合前后一致） | 无 |
| packages/extensions/tool-cordis/tests/cordis-lifecycle.spec.ts | 服务名：`late-inject` → `lateInject`（连字符 → 驼峰；`ctx.provide` 与 `internal/plugin` 里写的 `fiber.inject` 键一起改） | 未变（标题集合前后一致） | 无 |
| scripts/loader-volatile-update.spec.ts | 服务名：连字符 → 驼峰（`volatile-test-provider` → `volatileTestProvider`、`volatile-isolated-service` → `volatileIsolatedService`、`volatile-expression-source` → `volatileExpressionSource` 等，含 `isolate` 表键与 `__jsExpr` 里的 `ctx.get(...)`） | 未变（标题集合前后一致） | 无 |

判断依据（在 `/workspace/.upstream/deepseek-harness` 上跑 `git diff --stat d87fa15 e018ed8 -- <5 个 spec>` 与 `git show <commit>:<spec>`）：① 5 个文件的 `it(...)` 标题集合前后逐条一致（排序后哈希相同），**标题一条未变**；② diff 里只有服务名文本（或与本次无关的一行）变化，没有新增 / 删除用例；③ 把账本 / 本清单里引用到的英文用例标题在 e018ed8 上逐条找，命中的都在。所以这 5 个 spec 只记「改名核对：标题未变，映射不变」，**不改已有的映射**。**与方案 §6.7 的差异（按实测更正）**：方案把 5 个都写成「服务名：点号 → 冒号 / 驼峰」，实测只有 3 个改了服务名（`modules` / `cordis-lifecycle` / `loader-volatile-update`，且是点号→冒号或连字符→驼峰两种，`loader-volatile-update` 是连字符→驼峰）；`profile.spec.ts` 零改动、`app-boot.spec.ts` 只有一行无关改动。映射结论不变（都是「无」）。

- **计数同步**：`bash scripts/check-parity-items.sh` 从本卡起是 **42 条编号 / 40 条有具名用例 / 2 条豁免 / 缺项 0**（§4.10 的计数同批改）。

## 5. Schema / CLI / App-Boot 辅助基线（参考）

- `scripts/test-invariants.spec.ts`：无效配置在延迟 invariant readiness 后 dispose；pending target 不等 companion readiness 就 dispose（M1/M2 可参考）。
- `packages/boot/app-boot/tests/app-boot.spec.ts`：启动审计（auditStartupEntries）、fail-loud、env 分层、失败条目聚合——大部分属 dsh 层（M6），其中 `auditStartupEntries` 的「忽略 active/disabled/缺席」「可选 import/apply/dependency 失败只 warn 一次」纳入 M2 loader 可观察性。
- `packages/boot/cmdline/tests/cmdline.spec.ts`：命令解析/只读快照/stdin EOF 退出——dsh 层，M3 CLI 可参考（不要求逐条移植）。
- `packages/boot/app-boot/tests/config-schema.spec.ts`：配置 schema 发现/序列化/Include 展开/cycle 检测——M2 的 Config schema 发现能力参考。

## 6. 移植规则

1. 每个 T-* 至少对应一个 Rust 测试（单元或集成），测试名保留行为描述（可中文注释引用来源）。
2. 标记「不适用」的用例必须在 parity 表说明原因，不静默丢弃。
3. 新增/修改行为时先改本清单，再改实现。
4. 基线文件位置与 commit 记录在 `vendor/README.md`；升级 vendor 时重跑差异。
