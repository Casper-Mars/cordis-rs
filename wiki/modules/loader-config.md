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

## 验收（M2，issue #3）

- 含 group/include/patch/isolate 的示例配置正确装配。
- volatile 与惰性解析用例通过。
- 表达式已定不做（D9）；若 profile 静态展开后不可维护，评估构建期生成器（工具链侧，`docs/roadmap.md#M2`）。
