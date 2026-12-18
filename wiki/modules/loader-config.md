# 模块页：配置与 Loader

> `cordis-core::schema` 与 `derive(Config)` 派生宏已落地（M2 schema 实施段）；`cordis-loader` 仍是规划中（M2 loader 实现段）。

## 配置两段式

1. **原始配置**：保留用户原文（支持回写）；**不放表达式**（D9）。
2. **解析后配置**：fiber 的 `inject` 全部就绪后才求值（`docs/technical-design.md#惰性求值`）。
3. **volatile**：仅 volatile 字段变化时提交引用并发出 `loader/volatile-update`，不触发 remount（对齐 dsh #22）。

## schema 引擎（`cordis-core::schema` + `cordis-core-macros`）

- **一份数据四件共用**（D-M2-01）：`SchemaNode` / `SchemaMeta`（`crates/cordis-core/src/schema/node.rs#SchemaNode`）—— derive、解析、回写、比较读同一份 schema 数据。
- **描述**：`Schema` trait（`crates/cordis-core/src/schema/schema_trait.rs#Schema`，手写 `impl Schema` 是一等公民）；派生宏 `derive(Config)`（实现 `crates/cordis-core-macros/src/lib.rs#derive_config`）生成 `impl Schema` + `impl Config`，在 `cordis_core::Config` 与 `cordis_core::schema::Config` 两个路径都能用；字段属性写在 `config(...)` 里：`default = …` / `default` / `required` / `loose` / `volatile` / `min` / `max` / `step` / `pattern` / `lazy`（递归）。
- **解析**：`resolve`（`crates/cordis-core/src/schema/resolve.rs#resolve`）按 S1–S12 的判定顺序（volatile 路径校验 → volatile 包装 → 空输入默认 / `required` → 按类型 → `loose` 兜底）；失败给 `ValidationError`，路径 `$.key` / `[i]` / `[<key>]`，消息文案见账本 S13。
- **回写**：`simplify`（`crates/cordis-core/src/schema/simplify.rs#simplify`）—— 等于默认的字段不落盘（`None`，不是 null 哨兵，S22）；**dict 的默认比较用 strict：缺键 ≠ null**（S10，2026-12-18 按 dsh 源码改准）。
- **比较**：`equal_except_volatile`（`crates/cordis-core/src/schema/diff.rs#equal_except_volatile`）—— volatile 节点视为相等；不执行回调、不校验、不改输入。
- **引用**：`Volatile<T>` / `VolatileHandle`（`crates/cordis-core/src/schema/volatile.rs#Volatile`）—— 固定对象路径上的稳定引用，`Clone` 共享同一槽，换值只经类型擦除句柄；`Volatile<Volatile<T>>` 在类型层写不出（S11）。
- **元数据**：`pattern` 只存不执行（`cordis-core` 的依赖边界没有正则引擎，账本 S23）；语义账本在 `docs/parity-schema.md`，行为用例在 `crates/cordis-core/tests/schema.rs` / `volatile_config.rs` / `config_diff.rs` / `derive_config.rs`（`docs/test-baseline.md` §2）。

## Loader 结构

- Entry 树字段：`id / name / config / group / disabled / inject / isolate / intercept`，未知字段保留。
- `group` 嵌套子树；`include` 挂载 yaml/json 子树。两者的**载体**在 M2 落地（`cordis:group` / `cordis:include`），M3 只做插件包形态。
- **Patch**：按顺序应用；`insert` 条目立即建索引，同一 patch 列表后续项可覆盖；未命中告警跳过（`docs/technical-design.md#边插入边索引`）。
- 配置热重读：diff → 最小化重挂载；观察 entry 初始化/状态/错误。
- **文件赢**：include 文件与内存改冲突时文件赢（冲突键从 journal 删掉、记 error 日志）；**volatile 提交引用先于一次事件**（所有引用先提交、再发一次 `loader/volatile-update`，监听者抛错只 warn）。

## 验收（M2，issue #3）

- 含 group/include/patch/isolate 的示例配置正确装配。
- volatile 与惰性解析用例跑通。
- 表达式已定不做（D9）；若 profile 静态展开后不可维护，评估构建期生成器（工具链侧，`docs/roadmap.md#M2`）。
