# 02 · 内核架构

> 详情：[../technical-design.md](../technical-design.md) §4–§7

## 一句话

**单线程逻辑内核 + 两级插件模型**；一切环境相关能力通过 Host Ports 注入。

```
应用 / dsh 层（profile · preset · 业务插件）
        │
   cordis-loader   LoadPlan · Entry 树 · group/include · patch
        │
   cordis-core     Context · ServiceRegistry · EventBus · Fiber · Effect · Schema · Expr
        │          （单线程：tokio current_thread + LocalSet）
   ┌────┴────────┐
Tier 1 原生 Rust 插件    Tier 2 动态插件（可选）：Wasm Component / cdylib
（Rc<dyn Any> 对象服务）  （WIT resources / 句柄表）
```

## 关键决策

### 单线程逻辑运行时
- `tokio` current_thread + `LocalSet`；Context / Fiber / Registry 状态 `!Send`（`Rc` + `RefCell`）；只有 I/O 异步。
- 理由：对齐 Cordis 的确定性顺序；dsh 22 条本地补丁中不少在修重入/顺序竞态，单线程天然消解；插件作者无需处理 `Send` 与线程本地会话。
- 需要并行时：多 Runtime / 多实例（realm），不是把内核改成共享并发。

### Tier 1：原生 Rust 插件
- `Plugin` trait：`Config` + `Input`（prepare 后）+ `inject()` + `apply(ctx, &input)`。
- `Service` = 名字 + Rust 类型，`Rc<dyn Any>` 类型擦除表；插件直接拿 `Rc<S>`，对象/回调/闭包零序列化传递。
- 内置插件（loader/timer/logger/hmr）都在这一级。

### Tier 2：动态插件（可选）
- 抽象为 `PluginLoader` trait，内核不感知后端。
- 默认推荐：**Wasm Component**（wasmtime + WIT；类型化、沙箱、跨平台单产物）。
- 受信任内部插件可评估 **cdylib + 句柄/vtable ABI**（非 JSON 边界）；不用 eavae 的 JSON 路线。
- 不推荐：内嵌完整 JS 引擎（除非明确要复用 JS 插件生态）。

## crate 划分（规划）

```
cordis-core     Context / ServiceRegistry / EventBus / Fiber / Effect / Schema / Expr
cordis-loader   Plan、Entry 树、Group/Include、Patch、Resolver、热重读
cordis-runtime  单线程执行器、调度、观察/日志导出
cordis-sdk      插件作者 API、derive 宏（Config、Plugin）
cordis-wasm     可选：WIT 接口 + wasmtime 宿主 + guest SDK
cordis-cdylib   可选：受信任动态库（句柄 ABI）
plugins/        group, include, timer, logger-console, hmr
```

## 设计红线

1. **确定性优先**：逻辑状态单线程；不在内核引入 `Send` 约束。
2. **Effect 归属**：每个 effect 属于一个 generation；卸载先关闭注册门 → 逆序清理 → 等异步清理；卸载期注册直接失败。
3. **配置两段式**：`raw config AST →（inject 就绪后）resolved config`；volatile 字段单独提交并发 `loader/volatile-update`，不触发重挂载。
4. **Patch 语义**：按序应用；`insert` 立即建索引、后续项可覆盖；未命中告警跳过。
5. **性能不做成目标函数**：不为绕过类型系统牺牲对象能力与可预测性。
6. **动态后端隔离**：内核只依赖 `PluginLoader`；Tier 2 可替换/删除。

## 嵌入边界（一句话）

内核 headless；对外三种形态（Rust 库 API / HTTP+WS 引擎协议 / C ABI）；宿主能力全部走 Host Ports。详见 [05-embedding-and-shells.md](05-embedding-and-shells.md)。
