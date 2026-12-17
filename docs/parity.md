# dsh Cordis V4 + Loader Parity Ledger

> M0 交付物 · 2026-12-17
> 行为基线来源：`deepseek-harness/vendor`（cordis 4.0.0-rc.7 @ `56b3d4f`、loader 1.0.0-rc.5、include 1.0.4、group 1.0.0、timer 1.1.2、hmr 1.0.15、logger-console 1.0.0、schemastery 3.18.0、cosmokit 1.8.1）及 `vendor/README.md` 的 22 条本地修改。
> 用法：本表是 Rust 实现的验收底稿；每项都有明确处置，无「待定」。

## 0. M0 结论决策（2026-12-17，CTO 决策）

| 编号 | 决策 | 依据 |
| --- | --- | --- |
| D9 | **表达式方案**：使用受限表达式 AST（`!expr` 风格）+ 宿主函数（`env` / `platform` / `base_url` 等）；**不内嵌任意 JS 引擎**。dsh 的 `!!js` 配置需经转换器迁到新语法；转换器只覆盖常见表达式，不承诺任意 JS 语义 | 安全面/依赖面可控；Cordis 核心能力是「配置可表达式求值 + 惰性 + volatile」，不是 JS 语法兼容 |
| D10 | **preset 归属**：preset（角色/工具面/权限/persona）留在 **loader/profile 层**，内核不感知 agent/preset 概念 | 内核保持通用；dsh 层模型只需配置组合即可表达 |
| D11 | **保留 Tier 2 动态插件**，官方格式为 **Wasm Component**（WIT + wasmtime）；受信任 cdylib 仅作可选内部后端；按 M4/M5 推进 | 插件市场/分发是产品价值；Wasm Component 是唯一跨平台+沙箱+类型化产物 |
| D12 | **宿主/语言/插件格式**：Rust 内核（单线程逻辑运行时）+ wasmtime；Go 方案调研作为备选不进入本仓库 | 仓库已定名 cordis-rs；需求聚焦插件框架与分发 |
| D13 | **协议兼容策略**：第一阶段不实现 dsh Web UI 的 `/api` + `/api/remote.mux` 兼容层；以自定义稳定引擎协议为准，兼容层留作可选 facade | 避免内核被旧协议绑死；新外壳可直接用稳定协议 |

仍开放但不阻塞 M0 的问题（记录在 `wiki/decisions.md`）：iOS Wasm 解释器选型（Pulley / wasmi）、是否替换 dsh-go 内置 Node 引擎、dsh Web UI 兼容 facade 是否实际需要。

## 1. 核心能力台账（处置：必须 / 可改形态 / 不适用 / 不要）

| ID | 能力 | dsh (Cordis V4) 行为要点 | 来源 | 行为基线 | Rust 处置 | 里程碑 |
| --- | --- | --- | --- | --- | --- | --- |
| C01 | Context 树 | root / child / `extend(meta)` 原型继承；`ctx.fiber`；`root` 共享；traceable 代理 | `cordis/src/context.ts` | T-LIFE-*、T-BOOT-* | **必须**（Rust 用显式 `Context` handle + 作用域树，不做 Proxy） | M1 |
| C02 | 服务注册/查找 | `reflect.provide/get/set`、服务名 + `check` 谓词、context 代理读服务、`internal/get/set` 拦截 | `cordis/src/reflect.ts`, `service.ts` | T-BOOT-* | **必须**（名字+类型化 `ServiceKey`；动态字符串查询保留） | M1 |
| C03 | isolate | 服务名 → realm label（LocalRealm `true` 或全局 label），跨 isolate 读写互不可见；entry 级 `isolate` 选项 | `cordis/src/context.ts`, `loader/src/config/isolate.ts` | T-RELOAD-06 | **必须**（context isolate map + loader realm 语义） | M1/M2 |
| C04 | intercept | 服务名 → 配置层；祖先层先合并；服务可用 `Config.merge` 或浅合并 | `cordis/src/context.ts`, `service.ts` | T-BOOT-* | **必须**（配置层合并规则保留） | M1 |
| C05 | 插件形态 | function / class（含 `Service.init` / init hooks）/ object `apply`；`Config` 校验；`inject` / `provide` / `intercept` 元数据；同 callback 共享 runtime、多 fiber | `cordis/src/registry.ts`, `service.ts` | T-LIFE-01..11 | **可改形态**（Rust `Plugin` trait + SDK；保留 runtime 多 fiber 概念） | M1 |
| C06 | 依赖注入与收敛 | `inject` 数组/对象/类继承解析；缺服务 Pending；服务上线/替换触发 refresh；`await` 选项在 loader 未完成时保持 Pending | `cordis/src/registry.ts`, `fiber.ts`, `loader/src/index.ts` | T-LIFE-07..09 | **必须**（依赖图 + Pending/Active 收敛；不做 Sort 顺序启动） | M1 |
| C07 | Fiber 生命周期 | PENDING / LOADING / ACTIVE / FAILED / DISPOSED / UNLOADING；`internal/status`；`await()` / `restart()` / `update()` / `dispose()`；失败记录但不抛到无关方 | `cordis/src/fiber.ts` | T-LIFE-*、T-USERP-12 | **必须**（状态机与同语义；单线程 reactor 实现） | M1 |
| C08 | Effect（可逆） | `ctx.effect()` 接受函数/Promise/Iterable/AsyncIterable；LIFO 清理；异步清理等待；owner 先注册再执行；同步 setup 失败回滚；unloading 拒绝新 effect；public disposer 单次 | `cordis/src/fiber.ts`（#6） | T-LIFE-01..11 | **必须**（generation 拥有 + 重入语义，逐条用例验收） | M1 |
| C09 | 惰性配置解析 | fiber 激活且 inject 服务就绪后，`internal/config` waterfall 求值 raw config；provider 替换重算；pending 更新保留 raw | `cordis/src/events.ts`, `fiber.ts`, `loader/src/config/entry.ts`, `include`（#15） | T-LDR-VOL-*、T-USERP-03.. | **必须**（配置两段式） | M2 |
| C10 | 配置更新钩子 | `internal/update` waterfall（可 veto）；`noSave` 不写回；Loader 保存经 `Config.simplify` 把运行时值写回 raw | `cordis/src/fiber.ts`, `loader/src/index.ts` | T-LDR-VOL-* | **必须**（waterfall + noSave + simplify 写回语义） | M2 |
| C11 | 事件系统 | `emit`（同步不等待）、`parallel`（聚合错误）、`serial`（顺序 await，bail 提前停）、`bail`（同步 bail 值）、`waterfall`（next 链/veto）；指定 `this` 与 `Context.filter`；`internal/listener` 可替换注册；监听归属 fiber | `cordis/src/events.ts` | T-LIFE、T-HMR 事件相关 | **必须**（五种模式 + filter + disposer） | M1 |
| C12 | Logger | `ctx.logger(name)`；exporter 注册/移除；格式化占位符（`%C` 等）；日志等级；exporter 释放按 id 精确（#21） | `cordis/src/logger.ts`, `logger-console/*` | T-BOOT-* | **可改形态**（保留服务 API/格式/导出语义，底层接 tracing/slog） | M1/M3 |
| C13 | Schema/配置校验 | Schemastery：默认值、校验错误聚合、lazy/default/union/dict、volatile 引用、serialize/`simplify` 元数据；Standard Schema 兼容 | `schemastery/src/index.ts`, `cosmokit`（#22） | T-VOL-01..10、T-LDR-DIFF-* | **可改形态**（自研 `Config` derive：默认/校验/volatile/simplify；放弃 Standard Schema 包装） | M2 |
| C14 | Loader entry 树 | EntryTree/EntryGroup：create/remove/update/resolve/resolveGroup/import/await/write；嵌套 id `:`；未知字段保留；entry 生命周期事件 `loader/entry-init` / `partial-dispose` | `loader/src/config/tree.ts`, `group.ts`, `loader/src/index.ts` | T-RELOAD-*、T-DUMP-* | **可改形态**（Rust 结构等价；插件解析器替代 Node import） | M2 |
| C15 | Entry 配置与 patch | EntryOptions（id/name/config/group/disabled/inject + loader isolate/intercept）；patch 列表：`insert`、id 覆盖、name 断言、未命中 warn、**边插边索引**（#11）；entry 列表深拷贝 | `loader/src/config/entry.ts`, `include/src/index.ts` | T-RELOAD-01..03、T-USERP-01.. | **必须**（patch planner 保留所有语义） | M2 |
| C16 | Include 文件树 | yaml/json 挂载；`initial` 仅 ENOENT 使用；非法文件保持 last good tree；refresh 重放 patches；读写回 `!!js` 原文；debounced/原子写+重试+teardown flush（#8/#14） | `include/src/index.ts`, `loader/src/config/utils.ts` | T-RELOAD-01..07、T-LOADERCOMP-06 | **可改形态**（文件语义保留；用 Rust 原子写/重试/队列；不依赖 Node fs） | M2/M3 |
| C17 | Group | 嵌套 entry 组；`internal/update` 调用 update；`Service.init` 挂载并 yield stop；`EntryGroup.key` 树载体标记 | `loader/src/config/group.ts`, `group/src/index.ts` | T-RELOAD-* | **必须**（作为内置插件） | M2/M3 |
| C18 | disabled 表达式 | entry `disabled` 支持 `!!js`，每次 mount 求值，raw 保留供写回；group 永远 enabled | `loader/src/config/entry.ts`（#18） | T-USERP-04..06 | **必须**（表达式求值 + raw 保留） | M2 |
| C19 | 模块加载解析 | `cordis:` builtin、相对/绝对/包名 import；`unwrapExports`（default/ESM interop）；ModuleLoader internal v1/v2 检测（#19） | `loader/src/index.ts`, `config/tree.ts`, `internal.ts` | T-BOOT、T-LOADER-SHAPE | **不适用/可改形态**：Node ESM 内部 loader 检测不移植；Rust 用 `PluginResolver` 静态注册 + 可选动态后端 | M2 |
| C20 | HMR（配置/模块） | chokidar 监听；模块依赖图分类 accepted/declined；外部模块触发 full reload；清除模块缓存重新 import；失败恢复旧模块；配置精确路径监听 | `hmr/src/index.ts`（#9/#20） | T-HMR-MOD-*、T-HMR-WATCH-* | **可改形态**：配置热重读 + Wasm 产物热换；**原生 Rust 代码热重载不做**（重建发布） | M3 |
| C21 | Timer | `timeout` / `interval`（callback 或 Promise/AsyncIterable）/ `throttle` / `debounce` / `sleep`；全部注册为 effect 自动清理 | `timer/src/index.ts` | T-TIMER-*（新增） | **必须**（作为内置插件，语义对齐） | M3 |
| C22 | Console logger exporter | 颜色/时间/标签宽度/levels/maxLength/showDiff；`%o/%O` inspect；注册为 exporter | `logger-console/*` | T-LOG-*（新增） | **可改形态**（保留字段与输出结构，格式化细节可 Rust 化） | M3 |
| C23 | Cosmokit 工具 | `deepEqual`（严格/循环/URL/稀疏数组）、Time、valueMap、volatile 引用（`get/update/copy/freeze`） | `cosmokit/src/*`（#22） | T-VOL-*、T-LDR-DIFF-* | **可改形态**（Rust 自研比较/时间/引用工具，语义保留） | M1/M2 |
| C24 | dsh preset/profile | dsh 层：preset 工具面组合、profile 分层 patch；loader 之上的业务装配 | `vendor` 外 dsh 包 | T-BOOT-PROFILE / T-PROFILE | **可改形态**（M6 集成；保持 loader/profile 层，不进内核） | M6 |

> 处置结论：核心生命周期/事件/effect/配置两段式/loader 语义全部 **必须**；Node 专属（module loader internals、npm 打包、tsconfig、i18n YAML hook）**不适用**或**不要**；日志/schema/文件写/模块解析 **可改形态**。

## 2. dsh 22 条本地补丁逐条账本

| # | 补丁 | 行为 | 处置 | 里程碑/说明 |
| --- | --- | --- | --- | --- |
| 1 | hmr 去掉 i18n YAML 与 locales | 避免依赖 `@cordisjs/unyaml` 运行时 | **不适用** | Rust 配置描述不做 YAML i18n；M3 |
| 2 | 所有 package.json 重生成 | scoped 名、发布元数据、exports、workspace 引用 | **不适用** | 无 npm 包；Rust crate 发布另行设计 |
| 3 | 所有 tsconfig 重生成 | `lib/types`、项目引用 | **不适用** | TS 构建设施 |
| 4 | 源码内部 specifier 改 `.ts` | NodeNext 安全输出 | **不适用** | TS 编译细节 |
| 5 | tsdown 配置 | 双 ESM+CJS 输出 | **不适用** | TS 构建细节 |
| 6 | `cordis/src/fiber.ts` 生命周期加固 | effect owner 先注册再执行、setup 失败回滚、异步清理可 join、unloading 拒绝 effect、子 fiber 注册顺序/失败隔离、重入作废 load epoch | **必须** | M1；对应 T-LIFE-01..11，全部移植 |
| 7 | Cordis/Loader JSDoc 增补 | 文档生成用，仅注释 | **不要** | Rust 文档自写；无行为 |
| 8 | include 容错刷新与 patch 重放 | 顶层数组校验、非法文件保留旧树、重放 patches、Include 配置更新、ENOENT 才用 initial | **必须** | M2；T-RELOAD-01..07 |
| 9 | hmr watcher readiness 与真实路径 | realpath base、先挂监听再报 ready、Windows 短路径/别名一致性、ignoreInitial | **可改形态** | M3；Rust 用 notify/canonicalize；保留语义 |
| 10 | Vendored Node 兼容 TS | 擦除 import、ESM/CJS 入口 | **不适用** | TS/Node 细节 |
| 11 | include patch 语义导出 + 边插边索引 | `applyEntryPatches` 纯函数；insert 立即可被后续 patch 覆盖；不跨 include 边界；warn 跳过 | **必须** | M2；T-RELOAD-02/03、T-DUMP-01..06 |
| 12 | loader entry activation observer | detached `Entry.init()` 处理成功/失败；fiber 保留 activation error 供审计 | **必须** | M2；失败可观察；T-BOOT audit |
| 13 | include `writeTask` 类型放宽 | 仅类型 | **不适用** | TS 类型细节 |
| 14 | include 持久化防抖写与重试 | 串行写队列、EACCES/EBUSY/EPERM 退避重试、await 定时器拒绝、teardown 前后 flush、terminal failure 重抛 | **可改形态** | M2/M3；T-LOADERCOMP-06 |
| 15 | 惰性 Loader 配置解析 | raw config 保留；inject 就绪后 `internal/config` 解析；provider 替换重解析；entry root 才解析；树载体（Group/Include）保持字面量；pending 更新保留 raw；HMR 转移 raw | **必须** | M2；T-USERP-02..03、T-LDR-VOL-* |
| 16 | cordis package 发布 src | npm 打包字段 | **不适用** | 无 npm |
| 17 | `@deepseek-ai` rescope | 全部包名/依赖改 scope | **不适用** | 无 npm |
| 18 | entry `disabled` 表达式 | `disabled: !!js` 每次 mount 求值；raw 保留；仅该元数据插值 | **必须** | M2；T-USERP-04..06 |
| 19 | loader internal 运行时形态检测 | 按 `getOrCreateModuleJob`/`getModuleJobForImport` 判别 Node loader v1/v2 | **不适用** | 无 Node ESM loader；Rust `PluginResolver` |
| 20 | loader entry fiber 身份 | 保留原始 fiber 而非 PromiseLike wrapper；配置更新/服务通知作用在同一生命周期状态 | **必须** | M1/M2；fiber identity 单一真相 |
| 21 | logger exporter 释放 | disposer 带注册 id；移除早先 exporter 不会误删后续 exporter | **必须** | M1/M3；T-LOG-* |
| 22 | volatile config 全链路 | cosmokit 不可变引用/严格比较/volatile 枚举与提交；schemastery `.volatile()`/默认值/序列化/校验；cordis 类型导出；loader `equalExceptVolatile`、`Entry._commitVolatile`、本地 `loader/volatile-update` 事件 | **必须**（可改形态：自研 schema/比较/引用） | M2；T-VOL-01..10、T-LDR-DIFF-*、T-LDR-VOL-* |

## 3. Node/JS 专属能力处置

| 项 | 处置 | 理由 |
| --- | --- | --- |
| 动态 `import()` / Node ESM loadCache / internal module jobs | **可改形态**：`PluginResolver` + 可选 Wasm/cdylib | 动态加载是宿主能力；接口改为 Resolver |
| npm workspaces/scoped package 发布/tsconfig/tsdown | **不要** | Rust crate/OCI 分发另行设计 |
| JS `!!js` 任意表达式 | **可改形态**：受限 AST + 宿主函数，`!!js` 转换器 | D9 |
| Proxy 动态 `ctx[name]` | **可改形态**：类型化服务键 + 字符串动态查找 | 不做 Proxy |
| GC / WeakMap / 循环引用 | **不适用**：Rust 所有权/arena/句柄表 | 对象生命周期由 effect/句柄管理 |
| Node 定时器/fs/路径/URL 细节 | **可改形态**：tokio time、std::fs、url crate；保留语义 | M1–M3 |
| 浏览器/build 相关（logger-console browser、hmr build） | **不要**（除非明确需要） | 首版只做 Node/原生宿主行为 |

## 4. 验收与后续

- 本账本所有条目处置已定；实现时每条至少有一个 Rust 测试或明确「不适用」记录。
- 行为用例移植清单见 [test-baseline.md](test-baseline.md)。
- 最小 Embedding 契约见 [embedding-contract.md](embedding-contract.md)。
- 变更规则：新增 dsh 补丁/升级 vendor 时，先更新本表与 test-baseline，再动代码。
