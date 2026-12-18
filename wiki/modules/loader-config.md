# 模块页：配置与 Loader

> 本页描述 `cordis-loader` 与 `cordis-core::schema`：`cordis-loader` 已落地 `fs`（文件注入，API-21）与 `resolve`（模块解析 / 项目 scope，API-22）两面，entry 树 / patch / include / YAML / 观察仍在规划中。

## 配置两段式

1. **原始配置**：保留用户原文（支持回写）；**不放表达式**（D9）。
2. **解析后配置**：fiber 的 `inject` 全部就绪后才求值（`docs/technical-design.md#惰性求值`）。
3. **volatile**：仅 volatile 字段变化时提交引用并发出 `loader/volatile-update`，不触发 remount（对齐 dsh #22）。

## Loader 结构

- Entry 树字段：`id / name / config / group / disabled / inject / isolate / intercept`，未知字段保留。
- `group` 嵌套子树；`include` 挂载 yaml/json 子树。两者的**载体**在 M2 落地（`cordis:group` / `cordis:include`），M3 只做插件包形态。
- **Patch**：按顺序应用；`insert` 条目立即建索引，同一 patch 列表后续项可覆盖；未命中告警跳过（`docs/technical-design.md#边插入边索引`）。
- 配置热重读：diff → 最小化重挂载；观察 entry 初始化/状态/错误。

## 文件读写与模块解析：注入接口、错误位置指到 name

- **文件读写走注入接口**：loader 不调 `std::fs`（不变式 6）。读 / 写整文件走 `FileStore`（`crates/cordis-loader/src/fs.rs#FileStore`）；默认实现 `StdFileStore` 在 `cordis-runtime`（`crates/cordis-runtime/src/file_store.rs#StdFileStore`），测试用 `MemoryFileStore`（`crates/cordis-loader/src/fs.rs#MemoryFileStore`）。写整文件带 `expected` 是「文件赢 + 冲突上报」的原子比较并写（`crates/cordis-loader/src/fs.rs#WriteOutcome`）。
- **模块解析走注入接口**：`PluginResolver`（`crates/cordis-loader/src/resolve.rs#PluginResolver`）由宿主注入，`scope_of` 从 base 目录向上找项目标记得 `ScopeKey`；`StaticResolver`（`crates/cordis-loader/src/resolve.rs#StaticResolver`）是静态注册表实现，按 scope 缓存解析结果、**失败不缓存**。`cordis:group` / `cordis:include` 两个内置名是数据契约（`crates/cordis-loader/src/resolve.rs#Builtins`），其余 `cordis:*` 报 `ModuleNotFound`。
- **错误位置指到 name**：只有「这个 name 本身找不到」才是 `ModuleNotFound`（`crates/cordis-loader/src/resolve.rs#ResolveError`），entry 把它报在 `name` 位置；相对路径找不到时错误里的 `name` 仍是原 specifier，不是解析出来的绝对路径。其它错误走 `Other`，不扣「找不到」的帽子。

## 验收（M2，issue #3）

- 含 group/include/patch/isolate 的示例配置正确装配。
- volatile 与惰性解析用例通过。
- 表达式已定不做（D9）；若 profile 静态展开后不可维护，评估构建期生成器（工具链侧，`docs/roadmap.md#M2`）。
