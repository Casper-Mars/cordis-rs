# 概念页：内核运行时

## 一句话

**单线程逻辑内核 + 两级插件模型**：确定性顺序、可逆 effect、类型化对象服务。

## 单线程逻辑运行时

- 采用 `tokio` current_thread + `LocalSet`；Context / Fiber / Registry 状态 `!Send`（`Rc` + `RefCell`），只有 I/O 异步。
- 为什么：对齐 Cordis 在 JS 中的确定性语义；dsh 补丁 #6 的重入/顺序竞态在单线程下天然消解；插件作者无需处理 `Send` 和线程本地会话。
- 需要并行时：开多个 Runtime（多 realm），跨 realm 走消息；**不要把内核改成共享并发**（`docs/technical-design.md#单线程逻辑运行时`）。

## 两级插件模型

- **Tier 1 原生 Rust 插件**：`Plugin` trait（Config + Input + inject + apply）；服务存 `Rc<dyn Any>`，对象/回调/闭包零序列化传递。loader / timer / logger / hmr 都在这一级。
- **Tier 2 动态插件（里程碑 M4，**已完成（2026-12-23）**：**K-2 首轮复核已签（2026-12-23）：可接受（未触发）**；实现与三条退出条件已具备（T10 收尾；T12 补齐 `max_instances` 上限判定与 `auto_tick` ticker 线程）；T11 资源实测与 K-2 复核材料已交并已签）**：**内核只依赖 `Plugin`，动态后端在 `cordis-wasm`** —— WIT 契约（`cordis:plugin@0.1.0`）+ wasmtime 宿主 + guest SDK（`guest/cordis-plugin-sdk`，独立 workspace，`wasm32-wasip2`）；受信任内部插件的 cdylib 句柄 ABI 仍是候选（未落）；不采用 JSON 边界（`docs/technical-design.md#两级插件模型`；落地页 `wiki/modules/wasm.md`）。

## 不变式（别碰）

1. **Effect 归属**：每个 effect 属于一个 generation；卸载先关闭注册门 → 逆序清理（同一个 effect 内先按逆序清子 effect、最后 own disposer）→ 等异步清理；卸载期注册直接失败（`docs/technical-design.md#可逆 Effect`）。
2. **配置两段式**：`raw config AST →（inject 就绪后）resolved config`；volatile 字段单独提交不 remount。
3. **Patch 语义**：按序应用；`insert` 立即建索引、后续可覆盖；未命中告警跳过。
4. **动态后端隔离**：内核零特化；移除 Tier 2 仍可编译运行 —— 判据是 AC-09（`scripts/check-ac09-kernel-zero-specialization.sh`：移掉 `cordis-wasm` 后 `cordis-core` / `cordis-loader` 的构建与既有测试仍绿、`cargo tree -p cordis-core` 无 wasmtime）。
5. **不逐行翻译 JS**：不实现 Proxy/GC/`this`/模块缓存（`docs/technical-design.md#不逐行复刻 JS 实现细节`）。

## M1 设计落地

- 模块、状态字段、接口与流程：`docs/tech/m1-kernel-design-v1.1.md#Fiber`（v1.3，与 M1 实现对齐）；状态判定顺序见 `docs/tech/m1-kernel-design-v1.1.md#状态判定`；实现层决定 D-M1-01–D-M1-50 见 `docs/tech/m1-kernel-design-v1.1.md#实现层决定`。
- 边界（M1 只做内核，Host Ports 与协议 facade 不在 M1）：`docs/tech/m1-kernel-design-v1.1.md#范围修正`；回滚见 `docs/tech/m1-kernel-design-v1.1.md#回滚路径`。
- 已落地的 crate 切分：`cordis-core`（对象模型 + 服务表 + 事件总线：Context / Fiber / Effect / ServiceRegistry / EventBus / 十个 `internal/*` 事件 / Logger 门面）与 `cordis-runtime`（tokio current_thread + LocalSet 的执行器、`Runtime` / `RuntimeHandle`、Logger sink 接线与阈值）；依赖方向单向 `runtime → core`，**core 不依赖 tokio**（D-M1-41）。
- 执行器：`Context::root_with_spawner` 是执行器注入点，内核只持 `Weak` 执行器，没有执行器时转移由等待点驱动；`RuntimeHandle` 是 `Send + Sync + Clone + Copy` 的纯数据句柄（错线程回 `lifecycle.wrong_thread`、`Runtime` 丢掉后回 `internal`、嵌套 `block_on` 回 `internal`）；`shutdown` 是手写 Future，错线程静默 no-op、`shutdown_timeout` 到点返回但不关执行器（D-M1-42 – D-M1-45）。
- 事件：hook 全同步（异步入口保留）、`EventScope` 公开两形态且无谓词、签名冲突永久记账；`internal/status` 只在真实转移点报、`internal/config` 的触发点按 K10 改准（激活路径与已挂依赖的 `Fiber::update` 候选解析；未激活 update 只落 raw、不触发解析，D-M1-28 2026-12-18 修订）、`internal/get` / `set` / `listener` 仍只留派发点（D-M1-21 – D-M1-31）。
- 服务表：`Impl` 只持提供方 fiber 的 `Weak`、`provide_with_check` 的可用性谓词只在依赖就绪判断里被问（`get` / `service` 不看它）、`notify` 是同步级联、A↔B 交叉依赖无环检测（D-M1-32 – D-M1-40）。
- 状态与 effect：`Loading` 从激活转移排好起算（含已排队未驱动）；`Fiber::error()` 返回克隆值、`effect_async` 返回 `Result`、`Config` 带 `Clone + to_raw`；Context 的 `filter` 字段不建（过滤走 `EventScope`），`scope` 查不到回落 `root_labels` 已落地，`Fiber::name()` 的祖先推导仍未做（§6.2 / §6.4 已注明）。
- hello plugin 示例（`crates/cordis-runtime/examples/hello.rs` + `crates/cordis-runtime/tests/hello.rs`，3 条用例）把「声明依赖 / 提供服务 / 监听事件 / 卸载清理」端到端走通；M1 全量回归计数见设计文档附录 A。

## crate 现状

已落地：`cordis-core` · `cordis-core-macros` · `cordis-loader` · `cordis-runtime` · 五个插件包（`cordis-plugin-{group,include,timer,logger-console,hmr}`）· `cordis-wasm` + `guest/cordis-plugin-sdk`（M4 **已完成（2026-12-23）**：K-2 首轮复核已签（2026-12-23）：可接受（未触发）；实现与三条退出条件已具备（2026-12-23，T10 收尾；T12 补齐 `max_instances` 上限判定与 `auto_tick` ticker 线程）；T11 资源实测与 K-2 复核材料已交并已签（`docs/tech/m4-resource-measurement.md` §7））。仍是候选（未落）：`cordis-cdylib`（受信任动态库，句柄 ABI）。
