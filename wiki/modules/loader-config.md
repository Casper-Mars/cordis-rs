# 模块页：配置与 Loader

> `cordis-core::schema` 与 `derive(Config)` 派生宏已落地（M2 schema 实施段）；`cordis-loader` 已落地 `fs`（文件注入，API-21）、`resolve`（模块解析 / 项目 scope，API-22）、`value` / `yaml` / `emit` / `locate`（配置值与 YAML 方言 / 位置）、`entry` / `tree` / `group` / `isolation`（entry 树、`cordis:group` 载体、entry 级 isolate / intercept）与 `patch`（patch 组合算法 / 归属索引 / journal 路由）；include / 观察与 `Loader` 服务仍在规划中。

## 配置两段式

1. **原始配置**：保留用户原文（支持回写）；**不放表达式**（D9）。
2. **解析后配置**：fiber 的 `inject` 全部就绪后才求值（`docs/technical-design.md#惰性求值`）。
3. **volatile**：仅 volatile 字段变化时提交引用并发出 `loader/volatile-update`，不触发 remount（对齐 dsh #22）。
4. **两段式的落点（M2，K10 / API-19）**：fiber 存 raw（`crates/cordis-core/src/fiber.rs#config_raw`）与最近一次发布的有效值（`crates/cordis-core/src/fiber.rs#config_effective`）；**未激活 fiber 上的 `update` 只落 raw**（不解析、不报错），激活时（inject 就绪）才走 `internal/config` waterfall → 解析；有效值只有两个发布点——激活成功、`update` 走「重挂」分支（`Retain` 不写）。候选解析 `crates/cordis-core/src/fiber.rs#resolve_config` 是纯函数（不发布、不换 raw、不提交引用）；解析 / 导出 / 回写 / 引用枚举只经 `crates/cordis-core/src/config.rs#ConfigOps`（D-M2-13，`spawn_plugin` 时由 `P::Config` 构造）。

## schema 引擎（`cordis-core::schema` + `cordis-core-macros`）

- **一份数据四件共用**（D-M2-01）：`SchemaNode` / `SchemaMeta`（`crates/cordis-core/src/schema/node.rs#SchemaNode`）—— derive、解析、回写、比较读同一份 schema 数据。
- **描述**：`Schema` trait（`crates/cordis-core/src/schema/schema_trait.rs#Schema`，手写 `impl Schema` 是一等公民）；派生宏 `derive(Config)`（实现 `crates/cordis-core-macros/src/lib.rs#derive_config`）生成 `impl Schema` + `impl Config`，在 `cordis_core::Config` 与 `cordis_core::schema::Config` 两个路径都能用；字段属性写在 `config(...)` 里：`default = …` / `default` / `required` / `loose` / `volatile` / `min` / `max` / `step` / `pattern` / `lazy`（递归）。
- **解析**：`resolve`（`crates/cordis-core/src/schema/resolve.rs#resolve`）按 S1–S12 的判定顺序（volatile 路径校验 → volatile 包装 → 空输入默认 / `required` → 按类型 → `loose` 兜底）；失败给 `ValidationError`，路径 `$.key` / `[i]` / `[<key>]`，消息文案见账本 S13。
- **回写**：`simplify`（`crates/cordis-core/src/schema/simplify.rs#simplify`）—— 等于默认的字段不落盘（`None`，不是 null 哨兵，S22）；**dict 的默认比较用 strict：缺键 ≠ null**（S10，2026-12-18 按 dsh 源码改准）。
- **比较**：`equal_except_volatile`（`crates/cordis-core/src/schema/diff.rs#equal_except_volatile`）—— volatile 节点视为相等；不执行回调、不校验、不改输入。
- **引用**：`Volatile<T>` / `VolatileHandle`（`crates/cordis-core/src/schema/volatile.rs#Volatile`）—— 固定对象路径上的稳定引用，`Clone` 共享同一槽，换值只经类型擦除句柄；`Volatile<Volatile<T>>` 在类型层写不出（S11）。
- **元数据**：`pattern` 只存不执行（`cordis-core` 的依赖边界没有正则引擎，账本 S23）；语义账本在 `docs/parity-schema.md`，行为用例在 `crates/cordis-core/tests/schema.rs` / `volatile_config.rs` / `config_diff.rs` / `derive_config.rs`（`docs/test-baseline.md` §2）。

## Loader 结构

- **entry 字段**：`id / name / config / group / disabled / inject / isolate / intercept`，未知字段原样保留（`crates/cordis-loader/src/entry.rs#EntryOptions`）；校验在 `crates/cordis-loader/src/entry.rs#validate_options`（`deep` 时递归 group 子条目，路径前缀 `config, <i>`），**先校验后改树**、失败零副作用；`disabled` 只认布尔（`!!js` 在 YAML 层就按 `config.expression_unsupported` 拒掉，D9）。
- **树的形状**：`crates/cordis-loader/src/tree.rs#EntryTree`（根组 + `store` + 分隔符 `:`；`resolve` 按 `:` 走嵌套子树，`entries` 递归枚举）、`crates/cordis-loader/src/tree.rs#EntryGroup`（`create / remove / unlink / update / stop`；`data` 与组 entry 的 `options.config` 保持镜像 —— dsh 里它们是同一个数组对象；Rust 是 `Vec` 拷贝，所以镜像**逐层向上**走：匿名子行分到的 id 也要带进外层组 `data` 里那条「组 entry 的行」，否则外层重排会重新 `ensure_id`、「改邻居不重挂」失效）；跨树移动时成员的 realm 归属一起转到目标树的登记表、`crates/cordis-loader/src/tree.rs#EntryChange`（变更报告：create / update / move / remove，跨树移动报两次）；`disabled` 沿父链判定而 group 自身恒 enabled（`crates/cordis-loader/src/entry.rs#Entry`）。
- **`cordis:group` 载体**（`crates/cordis-loader/src/group.rs#GroupCarrier`）：`group: true` 的 entry 的 `config` 是子 entry 列表（`crates/cordis-loader/src/group.rs#group_children`）；树构造时默认登记在 `BuiltinKind::Group` 上，`crates/cordis-loader/src/tree.rs#register_builtin` 可换掉它。载体 `apply` 里先挂 `stop()` 的 disposer（先反注册再 dispose 子树）再按 id 增 / 改 / 删子项；组自己的 fiber **不重启** —— 选项变了由 `Entry::update` 用新配置重排 children（dsh 的 `internal/update` 钩子在 M1 的同步 hook 链上落不成，等价行为落在 `Entry::update` 直调 `EntryGroup::update`），父组停用时子项一起停、组自己的 fiber 不 dispose。`cordis:include` 的载体还没落（Include 卡）。
- **entry 级 isolate / intercept**（`crates/cordis-loader/src/isolation.rs#Realms`）：两张表都写 entry 节点的 `ScopeCell`（不是父链覆盖），换表后已存在的子上下文 / fiber **立刻看见**、不重挂 fiber。`isolate: { svc: true }` → entry 私有 realm（dsh 的 `LocalRealm`，suffix 是井号加 entry id）；`isolate: { svc: "label" }` → 共享 realm（`GlobalRealm`，suffix 是 @ 加 label）：同一 `(label 文本, 服务名)` 在所有引用它的 entry 之间是同一枚 `Label`，引用归零就回收（旧标签不再被解析到，下一个用同一 label 的 entry 领新标签）。`intercept` 层的值是 `Rc<serde_json::Value>`（服务自己的合并函数 downcast 后解释，K12）。
- **别按 dsh 的「搬运实现」理解**：core 的实现在 `provide` 时钉住标签（K2），Rust 侧没有换键的接缝，所以 M2 只做「搬运判定」：**旧覆盖标签上确有实现、换表后这个名字的标签变了** 才记一条 `expected service <name> to be implemented` 的 warn（对上游 `isolate.ts:110-117` 的 M2 近似——上游是「该符号在 store 里有实现但 impl 的 fiber 缺失」，Rust 没有 fiber 缺失这一态）。**没人 provide 过的服务不告警**（上游在 `!impl` 时直接 `continue`）；**首次建表也不告警**（entry 自己的插件紧接着在 `init` 里启动）；没有旧覆盖（标签原本落在根回落标签上）不算搬运。要让实现落到新标签上得等重挂（L3）。`Entry::update` 的 `force` 入参本卡忽略（`force` 语义归 L3 卡，传 `true` 不会触发重挂）。共享 realm 登记表按树共享（子树继承父树），独立构造的两棵树不共享；跨树移动（父树 ↔ 子树）把它们本来就是同一张表这件事做实（`Entry::transfer_realms` 是空操作，归属随 entry 走）。
- **错误码**（设计 §7.3）：选项校验失败走 `loader.entry_invalid`（`crates/cordis-loader/src/entry.rs#EntryValidationError`，带 issues + 选项路径 / 位置）、`name` 解析不到走 `loader.module_not_found`（`crates/cordis-loader/src/entry.rs#last_error` / `error_code`）、`!!js` 与解析失败走 `config.expression_unsupported` / `loader.config_file`（`crates/cordis-loader/src/yaml.rs#error_code`）。
- **Patch**（`crates/cordis-loader/src/patch.rs#apply_patches`，API-23）：patch 组合算法唯一一份实现，`crates/cordis-loader/src/patch.rs#apply_entry_patches` 是它的再导出（D-M2-21），产出 `crates/cordis-loader/src/patch.rs#PatchResult`（`data` + `PatchIndex`）。**顺序敏感**：同 id 的后者覆盖前者，被覆盖键的 owner 跟到后者；`insert` 追加进目标组 / 根列表后**立即**下索引（`Embedded{insert}`），同一 patch 列表的后续项可寻址它及它子树里的后代；未命中（缺 id / 目标缺失 / insert 目标非 group / name 不符）一律告警跳过、不落任何键（`crates/cordis-loader/src/patch.rs#Warn` 是 message + 字段的回调，`crates/cordis-loader/src/patch.rs#no_warn` 是空实现）；替换 group 的 `config` 前先 unmount 旧子项（旧子项不再被后续 patch 命中）；patch 不跨 include 边界（`mount` 只沿 `group: true` 且 `config` 是数组的条目向下走）。归属索引（`crates/cordis-loader/src/patch.rs#PatchIndex`）：`entry(id)` / `key(id, key)` / `file_owned(id, Option<&str>)`，三种 owner 是 `File` / `Patch{index}` / `Embedded{index, key: insert|config}`；`config` 覆盖后 `crates/cordis-loader/src/patch.rs#ensure_ids` 把匿名子项 id 写进 patch 自身（`crates/cordis-loader/src/patch.rs#ensure_insert_ids` 给 `insert` 条目补 id）。**journal 路由**（`crates/cordis-loader/src/patch.rs#route_journal`，S-PATCH-04）：按归属把记录分流——file 归属改 `data`、patch 归属改 `patches`（都就地改），返回是否改了 patch；条目新增 / 移动 / 删除会改变后面记录的归属，**改完要由调用方重新 `apply_patches` 重建索引**。`Journal` / `JournalRecord` / `JournalChanges` / `EntryParent` 的最小可测形状只在 `crates/cordis-loader/src/patch.rs#JournalRecord` 一份，Include 卡接同一份。行为用例在 `crates/cordis-loader/tests/patch.rs`（S-PATCH-01–04，见 `docs/test-baseline.md` §3.8）；include 本体 / 文件持久化 / `Loader` 服务归后续卡。
- 配置热重读：diff → 最小化重挂载；观察 entry 初始化/状态/错误。
- **文件赢**：include 文件与内存改冲突时文件赢（冲突键从 journal 删掉、记 error 日志）；**volatile 提交引用先于一次事件**（所有引用先提交、再发一次 `loader/volatile-update`，监听者抛错只 warn）。

## 文件读写与模块解析：注入接口、错误位置指到 name

- **文件读写走注入接口**：loader 不调 `std::fs`（不变式 6）。读 / 写整文件走 `FileStore`（`crates/cordis-loader/src/fs.rs#FileStore`）；默认实现 `StdFileStore` 在 `cordis-runtime`（`crates/cordis-runtime/src/file_store.rs#StdFileStore`），测试用 `MemoryFileStore`（`crates/cordis-loader/src/fs.rs#MemoryFileStore`）。写整文件带 `expected` 是「文件赢 + 冲突上报」的原子比较并写（`crates/cordis-loader/src/fs.rs#WriteOutcome`）。
- **模块解析走注入接口**：`PluginResolver`（`crates/cordis-loader/src/resolve.rs#PluginResolver`）由宿主注入，`scope_of` 从 base 目录向上找项目标记得 `ScopeKey`；`StaticResolver`（`crates/cordis-loader/src/resolve.rs#StaticResolver`）是静态注册表实现，按 scope 缓存解析结果、**失败不缓存**。`cordis:group` / `cordis:include` 两个内置名是数据契约（`crates/cordis-loader/src/resolve.rs#Builtins`），其余 `cordis:*` 报 `ModuleNotFound`。
- **错误位置指到 name**：只有「这个 name 本身找不到」才是 `ModuleNotFound`（`crates/cordis-loader/src/resolve.rs#ResolveError`），entry 把它报在 `name` 位置；相对路径找不到时错误里的 `name` 仍是原 specifier，不是解析出来的绝对路径。其它错误走 `Other`，不扣「找不到」的帽子。

## YAML 方言与源码位置 / alias 两条策略

- **方言**：YAML 1.2 core（`yes` / `on` 是字符串、`0123` 是十进制 123）；`.json` 与 `.yaml` / `.yml` 走**同一条解析**。`!!js` 是认识的 tag 但**不求值**（D9）：报 `config.expression_unsupported` 并带源位置。位置 1 基行、列按 UTF-16 code units。入口 `crates/cordis-loader/src/yaml.rs#parse_entry_yaml`，位置与报错形状是 `crates/cordis-loader/src/yaml.rs#SourceLocation` 与 `crates/cordis-loader/src/yaml.rs#format_location`（`file:line:column`）。
- **两条写回路径只差一个 alias 开关**（D-M2-19）：`stringify_entries`（entry 列表 / patch 片段）**不输出 alias**，重复结构写全；`Include::dump` 的序列化面**保留共享**，同一 `Rc` 节点第二次出现写 `*alias`、首次带 `&anchor`。两条都走同一个骨架 `crates/cordis-loader/src/emit.rs#stringify`，策略是 `crates/cordis-loader/src/emit.rs#AliasPolicy`——不各写一份，否则写回形状会漂移。序列化自建：YAML crate 的 emitter 不输出 anchor / alias（选型见 `docs/tech/m2-config-loader-design-v1.0.md#§9.1`）。
- **位置链三支**（`Entry::get_location` 的数据层，entry 树那张卡接上）：文件本身 `crates/cordis-loader/src/locate.rs#Locator::file`、patch 覆盖（父 entry 的 `config.patches[i]`）`crates/cordis-loader/src/locate.rs#Locator::patch_override`、patch 内嵌（`insert` / `config` 前缀）`crates/cordis-loader/src/locate.rs#Locator::patch_embedded`；**运行时改过、还没落盘的值没有位置**（`crates/cordis-loader/src/locate.rs#Locator::runtime`）。
- **别碰**：写回不产出 `!!js`（D9）；整数与浮点分开存（`crates/cordis-loader/src/value.rs#ConfigValue` 的 `Int` / `Float` 不互变，账本 S21）；`cordis-loader` 不出现 `std::fs`（不变式 6）。位置口径对齐 dsh 的 `seek`（标量取自己的起点、非标量取「持有它的位置」；别名只在循环头解析——路径停在别名上取持有它的位置，穿过去才落到锚点定义里，且是惰性改写不复制子树），规则正文只在 `docs/tech/m2-config-loader-design-v1.0.md#位置口径` 一处，这里不重抄；别名作键只支持显式键写法（`? *a`），隐式 `*a: v` 被 yaml-rust2 的 scanner 拦下（与上游的方言差异，用例 `crates/cordis-loader/tests/yaml.rs#implicit_alias_keys_are_a_parser_limitation` 钉着）。

## 验收（M2，issue #3）

- 含 group/include/patch/isolate 的示例配置正确装配。
- volatile 与惰性解析用例跑通。
- 表达式已定不做（D9）；若 profile 静态展开后不可维护，评估构建期生成器（工具链侧，`docs/roadmap.md#M2`）。
