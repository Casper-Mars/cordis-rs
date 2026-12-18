# 模块页：配置与 Loader

> 代码未落地；本页描述规划中的 `cordis-loader` 与 `cordis-core::schema`。

## 配置两段式

1. **原始配置**：保留用户原文（支持回写）；**不放表达式**（D9）。
2. **解析后配置**：fiber 的 `inject` 全部就绪后才求值（`docs/technical-design.md#惰性求值`）。
3. **volatile**：仅 volatile 字段变化时提交引用并发出 `loader/volatile-update`，不触发 remount（对齐 dsh #22）。

## Loader 结构

- Entry 树字段：`id / name / config / group / disabled / inject / isolate / intercept`，未知字段保留。
- `group` 嵌套子树；`include` 挂载 yaml/json 子树。两者的**载体**在 M2 落地（`cordis:group` / `cordis:include`），M3 只做插件包形态。
- **Patch**：按顺序应用；`insert` 条目立即建索引，同一 patch 列表后续项可覆盖；未命中告警跳过（`docs/technical-design.md#边插入边索引`）。
- 配置热重读：diff → 最小化重挂载；观察 entry 初始化/状态/错误。

## YAML 方言与源码位置 / alias 两条策略

- **方言**：YAML 1.2 core（`yes` / `on` 是字符串、`0123` 是十进制 123）；`.json` 与 `.yaml` / `.yml` 走**同一条解析**。`!!js` 是认识的 tag 但**不求值**（D9）：报 `config.expression_unsupported` 并带源位置。位置 1 基行、列按 UTF-16 code units。入口 `crates/cordis-loader/src/yaml.rs#parse_entry_yaml`，位置与报错形状是 `crates/cordis-loader/src/yaml.rs#SourceLocation` 与 `crates/cordis-loader/src/yaml.rs#format_location`（`file:line:column`）。
- **两条写回路径只差一个 alias 开关**（D-M2-19）：`stringify_entries`（entry 列表 / patch 片段）**不输出 alias**，重复结构写全；`Include::dump` 的序列化面**保留共享**，同一 `Rc` 节点第二次出现写 `*alias`、首次带 `&anchor`。两条都走同一个骨架 `crates/cordis-loader/src/emit.rs#stringify`，策略是 `crates/cordis-loader/src/emit.rs#AliasPolicy`——不各写一份，否则写回形状会漂移。序列化自建：YAML crate 的 emitter 不输出 anchor / alias（选型见 `docs/tech/m2-config-loader-design-v1.0.md#§9.1`）。
- **位置链三支**（`Entry::get_location` 的数据层，entry 树那张卡接上）：文件本身 `crates/cordis-loader/src/locate.rs#Locator::file`、patch 覆盖（父 entry 的 `config.patches[i]`）`crates/cordis-loader/src/locate.rs#Locator::patch_override`、patch 内嵌（`insert` / `config` 前缀）`crates/cordis-loader/src/locate.rs#Locator::patch_embedded`；**运行时改过、还没落盘的值没有位置**（`crates/cordis-loader/src/locate.rs#Locator::runtime`）。
- **别碰**：写回不产出 `!!js`（D9）；整数与浮点分开存（`crates/cordis-loader/src/value.rs#ConfigValue` 的 `Int` / `Float` 不互变，账本 S21）；`cordis-loader` 不出现 `std::fs`（不变式 6）。位置口径对齐 dsh 的 `seek`（标量取自己的起点、非标量取「持有它的位置」；别名只在循环头解析——路径停在别名上取持有它的位置，穿过去才落到锚点定义里，且是惰性改写不复制子树），规则正文只在 `docs/tech/m2-config-loader-design-v1.0.md#位置口径` 一处，这里不重抄；别名作键只支持显式键写法（`? *a`），隐式 `*a: v` 被 yaml-rust2 的 scanner 拦下（与上游的方言差异，用例 `crates/cordis-loader/tests/yaml.rs#implicit_alias_keys_are_a_parser_limitation` 钉着）。

## 验收（M2，issue #3）

- 含 group/include/patch/isolate 的示例配置正确装配。
- volatile 与惰性解析用例通过。
- 表达式已定不做（D9）；若 profile 静态展开后不可维护，评估构建期生成器（工具链侧，`docs/roadmap.md#M2`）。
