# 概念页：内核运行时

## 一句话

**单线程逻辑内核 + 两级插件模型**：确定性顺序、可逆 effect、类型化对象服务。

## 单线程逻辑运行时

- 采用 `tokio` current_thread + `LocalSet`；Context / Fiber / Registry 状态 `!Send`（`Rc` + `RefCell`），只有 I/O 异步。
- 为什么：对齐 Cordis 在 JS 中的确定性语义；dsh 补丁 #6 的重入/顺序竞态在单线程下天然消解；插件作者无需处理 `Send` 和线程本地会话。
- 需要并行时：开多个 Runtime（多 realm），跨 realm 走消息；**不要把内核改成共享并发**（`docs/technical-design.md#单线程逻辑运行时`）。

## 两级插件模型

- **Tier 1 原生 Rust 插件**：`Plugin` trait（Config + Input + inject + apply）；服务存 `Rc<dyn Any>`，对象/回调/闭包零序列化传递。loader / timer / logger / hmr 都在这一级。
- **Tier 2 动态插件（可选）**：内核只认 `PluginLoader` trait。候选主路径 Wasm Component（WIT + wasmtime）；受信任内部插件可评估 cdylib 句柄 ABI；不采用 JSON 边界（`docs/technical-design.md#两级插件模型`）。

## 不变式（别碰）

1. **Effect 归属**：每个 effect 属于一个 generation；卸载先关闭注册门 → 逆序清理（同一个 effect 内先按逆序清子 effect、最后 own disposer）→ 等异步清理；卸载期注册直接失败（`docs/technical-design.md#可逆 Effect`）。
2. **配置两段式**：`raw config AST →（inject 就绪后）resolved config`；volatile 字段单独提交不 remount。
3. **Patch 语义**：按序应用；`insert` 立即建索引、后续可覆盖；未命中告警跳过。
4. **动态后端隔离**：内核零特化；移除 Tier 2 仍可编译运行。
5. **不逐行翻译 JS**：不实现 Proxy/GC/`this`/模块缓存（`docs/technical-design.md#不逐行复刻 JS 实现细节`）。

## M1 设计落地

- 模块、状态字段、接口与流程：`docs/tech/m1-kernel-design-v1.1.md#Fiber`（v1.2，与 M1 卡 1 实现对齐）；状态判定顺序见 `docs/tech/m1-kernel-design-v1.1.md#状态判定`；实现层决定 D-M1-09–D-M1-20 见 `docs/tech/m1-kernel-design-v1.1.md#实现层决定`。
- 边界（M1 只做内核，Host Ports 与协议 facade 不在 M1）：`docs/tech/m1-kernel-design-v1.1.md#范围修正`；回滚见 `docs/tech/m1-kernel-design-v1.1.md#回滚路径`。
- 卡 1 已落地的口径（`cordis-core` 对象模型）：`Context::root_with_spawner` 是执行器注入点，内核只持 `Weak` 执行器，没有执行器时转移由等待点驱动；`Loading` 从激活转移排好起算（含已排队未驱动）；`Fiber::error()` 返回克隆值、`effect_async` 返回 `Result`、`Config` 带 `Clone + to_raw`。Context 的 `filter` / `root_labels` 回落与 `Fiber::name()` 的祖先推导还没到 M1（§6.2 / §6.4 已注明）。

## 规划 crate

`cordis-core` · `cordis-loader` · `cordis-runtime` · `cordis-sdk` · `cordis-wasm`（可选） · `cordis-cdylib`（可选） · `plugins/`。
