# 内核库 API 最小契约（cordis-v4）v1.4

> 状态：v1.4 · 2026-12-18（**M2 面已定稿**：API-7 扩成五方法、API-15 / API-16 改准为 entry 树面与观察面、新增 API-18–API-24；语义见 `docs/tech/m2-config-loader-design-v1.0.md` §7.1。v1.3 的「与 M1 实现对齐」不变：`docs/tech/m1-kernel-design-v1.1.md` v1.3 §7.4 的 D-M1-21–D-M1-50 + v1.2 的 D-M1-09–D-M1-20；v1.1 的「只给内核库 API，协议与 Host Ports 移出」不变）
> 关联：[roadmap.md](roadmap.md)（目标与里程碑）· [parity.md](parity.md)（语义来源）· [technical-design.md](technical-design.md) · [test-baseline.md](test-baseline.md) · [wiki/decisions.md](../wiki/decisions.md)（D14）
> 定位：本文件是「内核对外接口最小集合」的唯一出处。**只覆盖 cordis-v4（core + loader + 自带插件）**。

## 0 结论

- 项目目标是重写 dsh 所用的 Cordis V4，**不是重写 dsh**。因此对外契约只保留一类：**Rust 内核库 API**（插件作者面 + 宿主面 + loader 面）。
- v1.0 里的三类东西 —— 引擎协议（PROTO / EVT）、Host Ports（LLM / Storage / …）、会话 / 回合 / 审批 —— 属 dsh 产品层，**已移出**（§3），不再标任何里程碑。
- 内核库 API 的最小集是 API-1–API-11 与 API-17（M1）+ API-15 / API-16 与 API-18–API-24（M2：schema 面 / loader 面 / 注入接缝）；每条都标最小里程碑与 parity 来源。

## 1 范围与不变式

1. **只承诺内核语义**：库 API 与 dsh 的 Cordis V4 行为等价（parity 的 K / L / T / H / O 条目）；不承诺任何 dsh 产品行为。
2. **线程模型不进契约**：一个进程可以有多个 Runtime，一个 Runtime 一个单线程逻辑执行器；契约只承诺「宿主能把 !Send 的工作投到环上」（API-10），不承诺线程数。
3. **版本只有一件**：crate 的语义化版本。协议版本与事件 schema 随 PROTO / EVT 一起移出，不再维护。
4. **错误模型统一**：库 API 用 `Result<T, CordisError>`（`CordisError` 带稳定 `code`）；码表见 `docs/tech/m1-kernel-design-v1.1.md` §7.3。
5. **配置里不出现表达式（D9）**：配置只放静态值与默认值。
6. **不进契约的东西**：数据库、文件布局、HTTP、UI 状态、租户治理、限流 —— 都不是 cordis-v4 的能力。

## 2 内核库 API 最小集

### 2.1 插件作者面

| 编号 | 接口（最小签名，示意） | 语义 | 语义来源 | 最小里程碑 |
| --- | --- | --- | --- | --- |
| API-1 | `Context::root()`、`ctx.extend()`、`ctx.isolate(name, label)`、`ctx.intercept(name, cfg)` | 作用域树：子上下文、隔离作用域、按服务的配置层 | K1、K2、K12 | M1 |
| API-2 | `ServiceKey<T>`、`ctx.provide(key, impl) -> Disposer`、`ctx.get(key) -> Option<Rc<T>>`、`ctx.service(name)`；可用性谓词入口 `ctx.provide_with_check(key, impl, check: impl Fn(&T) -> bool)` 与 `ctx.provide_with_intercept_check(key, impl, check: impl Fn(&T, CheckContext<'_>) -> bool)`、`CheckContext`（`intercept() -> Option<&InterceptValue>` / `ctx() -> &Context`） | 服务注册、类型化查询与字符串动态查询；**可用性谓词**（K3 的 `impl.check`）：返回 false 时依赖方停在 `Pending`、panic 收口成「不可用」；谓词 panic / false 都不拦 `get` / `service`。`provide_with_intercept_check` 的谓词**多拿一份 `CheckContext`**（依赖方上下文 + 依赖方在 `Inject` 里为该服务声明的 intercept 配置；对齐 dsh 的 `[Service.check]` 以依赖方为 this 调），loader 的 `{ loader: { await: true } }` 拦截走它；`provide_with_check` 的签名不变（M1 面） | K2、K3 | M1（面）/ M2（`CheckContext` 与 `provide_with_intercept_check`） |
| API-3 | `trait Plugin { type Config; fn inject(&self) -> Inject; fn apply(self: Rc<Self>, ctx, config) -> LocalBoxFuture<'static, Result<(), CordisError>>; }`、`ctx.plugin(plugin, config) -> Fiber`、`ctx.inject(deps, apply)`；`Inject::{none, of, push, with, names, contains, is_empty}` + **M2 加性面** `Inject::{with_intercept, set_intercept, intercept, has_intercept}`（per-service 的 intercept 配置：`InterceptValue = Rc<dyn Any>`，写配置同时把服务名加进依赖表）；`Fiber::add_inject / add_inject_intercept`（`internal/plugin` 的 Pending 接缝，entry 的 `inject` 对象形态经它落到 fiber 依赖上） | 插件声明与装载；缺依赖保持 Pending；单插件失败不影响他人。`Inject` 的一条依赖 = 服务名 + 可选的 intercept 配置（`{ loader: { await: true } }`）：提供方的 check 经 `CheckContext::intercept()` 读到它、按服务自己的语义解释（内核不解释）；`Inject` 的 M1 面（`names` / `push` / `of` / `with`）行为不变 | K3、K7 | M1（面）/ M2（per-service intercept 元数据） |
| API-4 | `ctx.effect(label, init) -> Result<Disposer, CordisError>`、`ctx.effect_async(label, init) -> Result<Disposer, CordisError>`（M1：注册门被拒可观察）、`Disposer`（可异步清理） | 可逆 effect：注册即副作用、LIFO 清理、卸载期拒绝注册 | K5、K6 | M1 |
| API-5 | `ctx.on / once / emit / parallel / serial / bail / waterfall`（+ 额外入口 `on_with` / `waterfall_async`）、`Event<T>`、`EventScope`（`Unfiltered` / `Filtered{ctx}` 两形态，没有谓词）、`Hook`（`plain` / `query` / `waterfall`）、`EmitError` | 五种派发、context 过滤、监听归属 fiber；**M1 的 hook 全同步**（`parallel` / `serial` / `waterfall_async` 保留异步入口，await 立即就绪的工作）；`serial` / `bail` 返回 `Option<R>`（`Some` 即 bail 值）；`emit` / `parallel` 的错误聚成 `EmitError`，转 `CordisError` 用 `internal` 码、`details` 每条 `<code>: <message>` | K8、K9 | M1 |
| API-6 | `Fiber::state() / error() -> Option<CordisError>`（克隆值）、`await_settled() / restart() / update(config) / dispose()`；**M2 加性**：`Fiber::same_fiber(&Fiber) -> bool`（两个句柄是不是同一条 fiber，`Rc` 指针相等）、`Fiber::plugin_registered() -> bool`（这条 fiber 的插件身份还在不在内核的运行记录里，K7） | 六态与转移；配置更新入口；失败原因可查询。两个加性方法是 loader 的「自 dispose 判定」第 3 / 4 条的判据（设计 §8.9）：第 3 条靠 `same_fiber` 区分 entry 记的根 fiber 与子插件 fiber（上下文父指针是弱引用、沿父链找父 fiber 不可靠），第 4 条靠 `plugin_registered` 区分「插件被删」与「用户手动 dispose」——**M2 没有删除插件身份的入口（hmr / 动态后端删除在 M3），它今天恒为 `true`** | K3、K4、K7、K10 | M1（面）/ M2（两个加性方法） |
| API-7 | `trait Config: Sized + Clone + 'static { fn schema() -> SchemaNode; fn validate(raw: &Value) -> Result<Self, ValidationError>; fn to_raw(&self) -> Value; fn simplify(&self) -> Value; fn volatile_refs(&self) -> Vec<(ConfigPath, VolatileHandle)> }`（五个方法都有默认实现：M1 的 `validate / to_raw` 手写 impl 不改也能编） | 配置的 schema、校验、序列化往返、回写形状与 volatile 引用枚举（两段式解析见 API-19）；`Clone` 供重挂时重新交给 `apply`，`to_raw` 写 `config_effective` | K10、K11、L12 | M1（最小校验）/ M2（schema） |
| API-8 | `ctx.logger(name) -> Logger`（error / warn / info / debug） | 日志门面（失败可观察） | K13 | M1（门面）；exporter 与级别过滤 = M3 |

### 2.2 宿主面

| 编号 | 接口（最小签名，示意） | 语义 | 语义来源 | 最小里程碑 |
| --- | --- | --- | --- | --- |
| API-9 | `Runtime::builder(RuntimeConfig).build()`、`runtime.handle()`、`runtime.root_context()`、`handle.shutdown()`；执行器经 `Context::root_with_spawner(spawner)` 注入；**额外 API**：`Runtime::shutdown` / `shutdown_timeout(Duration)` / `install_log_sink(Rc<dyn LogSink>)` / `config()`、`RuntimeHandle::shutdown_timeout(Duration)` | Runtime 生命周期与优雅关闭；执行器接缝（内核只持 `Weak<dyn LocalSpawner>`，`Rc` 归宿主，宿主丢了执行器就退回等待点驱动）；`RuntimeHandle` 是 `Send + Sync + Clone + Copy` 的纯数据句柄（编号 + 内核线程 id），`Runtime` 丢掉后回 `internal`；`shutdown` 返回手写 Future：`block_on` 驱动、或内核线程上别处 poll 时自驱动，**别的线程创建 / poll 是静默 no-op**（签名 `-> impl Future<Output = ()>` 没有错误码）；`shutdown_timeout` 到点返回但**不关执行器**（根 fiber 停在 `Unloading`，可再调 `shutdown` 接着等） | K4、K5 | M1 |
| API-10 | `handle.spawn_local(fut)`、`handle.run_on_reactor(closure)`、`handle.block_on(fut)`；**额外 API**：`cordis_runtime::yield_now()`（驱动一轮逻辑环） | 宿主把 !Send 的工作投到逻辑环上；三个入口要求在建 `Runtime` 的那个线程（内核线程）上调用：错线程回 `lifecycle.wrong_thread`、`Runtime` 丢掉后回 `internal`、嵌套 `block_on`（任何已有 tokio 上下文）回 `internal` 不 panic；`spawn_local` / `run_on_reactor` 是「投出去 ≠ 立刻跑」 | K4 | M1 |
| API-11 | `RuntimeConfig { log_level }`（`Default = info`；`new` / `with_log_level` 为额外入口）；**额外 API**：`cordis_runtime::threshold_sink(threshold, sink)` | 宿主配置（M1 只有一个字段；其余随 loader / 产品层后移）；阈值只在 `Runtime::install_log_sink` 那一层生效（门面 → `threshold_sink` → 宿主 sink；级别序 `error < warn < info < debug`，收「阈值及更重要的」）；宿主直接 `Context::install_log_sink` 时没有阈值过滤 | — | M1 |
| API-17 | `CordisError`、`ErrorCode`（lifecycle / plugin / config / loader 分类 + `internal`，`code` 稳定可机读；loader 族五码：`loader.module_not_found` / `loader.entry_invalid` / `loader.config_file` / `config.expression_unsupported` / `loader.persistence`，`as_str()` 同步） | 统一错误类型；loader 族码的触发与「能否继续运行」见设计 §7.3 | K4 | M1（内核码）/ M2（loader 族） |

### 2.3 Loader 面（M2）

| 编号 | 接口（最小签名，示意） | 语义 | 语义来源 | 最小里程碑 |
| --- | --- | --- | --- | --- |
| API-15 | `Loader`（`loader` 服务，归 Loader 卡）+ entry 树操作：`EntryTree::{new, with_commit, create, update, remove, resolve, resolve_group, ensure_id, entries, ctx, base, root, realms, import, register_builtin, commit}`、`EntryGroup::{new, create, remove, unlink, update, stop, data}`、`Entry::{ctx, options, id, parent, fiber, subgroup, subtree, error, last_error, error_code, disabled, update}`、`EntryTree::SEP`、`entry::{EntryOptions, validate_options, EntryValidationError, Issue, InjectSpec, ENTRY_KEY, BASE_URL_KEY, entry_of, base_url_of, format_issues, format_issue, format_option_path}`、`isolation::{Realms（shared_label / shared_count）, RealmSlot, RealmKind}`、`group::{GroupCarrier, group_factory, group_children}`、`tree::{EntryChange, EntryCommit, TargetGroup, TreeDeps, TreeError, AnonymousIds, EntrySourceLocate}`（`TreeError::code()` + `From<TreeError> for CordisError`；`EntryTree::{builtins, set_entry_source, entry_source}` 是 M2 的小接缝）、`loader::{Loader, LoaderPlugin, LoaderOptions, LoaderIntercept, LOADER_KEY, TaskHandle, TaskKind}`（`LoaderPlugin::{new, with_builtins}`、`LoaderPlugin::Config = serde_json::Value`：`{"base_url": "…"}` 由 `LoaderOptions::validate` 解析）、`Loader::{entry_tree, store, builtins}`、`Entry::{phase, snapshot, source, notify_volatile_update}`、`events::{entry_init, patch_context, partial_dispose, config_update, volatile_update, PatchContextEvent, PartialDisposeEvent, emit_entry_init, emit_partial_dispose, emit_config_update, emit_volatile_update}`；`Include::{refresh, flush, stop}` 归 Include 卡 | Loader entry 面的宿主入口（**按 entry 的 id / 选项 / 位置操作**；v1.3 的 `handle.load_plugin(PluginSource, Value)` 与 entry 树模型不符，已改准）；`cordis:group` 的载体随树构造默认登记（`register_builtin` 可换），entry 的 `isolate` / `intercept` 写 `ScopeCell`；`tree::AnonymousIds`（S-LD-02 的匿名 id 分配器，Include 的 `_assignIds` 接缝）与 `ENTRY_KEY` / `BASE_URL_KEY` / `entry_of` / `base_url_of`（注解键与取用函数）是**后续卡接缝**；`Entry::update(.., force)`：`force` 为真时即使 `pending` 空也重跑 `loader/patch-context`（§8.2 第 5 步，L3 卡落地）；**`Loader` 是插件 + 服务**：`LoaderPlugin { store, resolver, builtins }` 经 `ctx.plugin(plugin, {"base_url": "…"})` 装上后提供 `loader` 服务（`LOADER_KEY`：`ServiceKey<Loader>`、名字 `loader`），`base_url` 决定新建树的根（缺省取父上下文的 `BASE_URL_KEY` 注解，再退回当前目录 `.`），`builtins` 默认 `Builtins::preinstalled()`；**观察面只读**（D-M2-25：`snapshot` / `entry` / `locate` / `tasks` / `await_ready`，不提供「让某 entry 变成某状态」的 API；写入口仍是 `EntryTree` / `Include`） | K7、L1、L2、L4、L5、L6 | M2 |
| API-16 | `Loader::{snapshot, entry, locate, tasks, await_ready}`（`observer::{EntrySnapshot, EntryPhase, EntryId}`、`loader::{TaskHandle, TaskKind}`：`EntrySnapshot::{id, name, group, phase, error, source, fiber}`，`EntryPhase` 五态 `Disabled / Mounting / Pending / Active / Failed`，`error` 是最后一次失败原因且**不抹旧值直到成功**，`source` 是源位置（树装 `set_entry_source` 的 `Locate` 时）；`Loader::locate(fiber) -> Option<EntryId>` 沿 fiber 父链找 entry 标记；`Loader::tasks() -> Vec<TaskHandle>` 是在飞的 entry 生命周期任务（`Loading` / `Unloading`），`await_ready()` 等它们清空并唤醒因 await 拦截停在 `Pending` 的依赖方）；变更观察走 **`loader/*` 五个事件**（`ctx.on` + `events::{entry_init, patch_context, partial_dispose, config_update, volatile_update}`：`loader/entry-init` emit `Rc<Entry>`（Entry 构造、fiber 未建、全上下文）、`loader/patch-context` waterfall `PatchContextEvent`（包住换覆盖表 + 需要时 `fiber.update`、全上下文；重挂路径在 `loader/partial-dispose` 之后，新建路径在 `Entry::init` 的 import **成功之后**、spawn 之前——import 失败不发事件、不换表，对齐设计 §8.1 第 6 步 / 上游 `_init`）、`loader/partial-dispose` emit `PartialDisposeEvent { entry, legacy, active }`（重挂前 `active=true`、remove / `_reject` 时 `active=false`、全上下文）、`loader/config-update` emit 无参（带接收方的 `EntryTree::with_commit` 在变更进入接收方之前发；根树不发）、`loader/volatile-update` emit `Vec<ConfigPath>`（**只投所属 fiber**：`EventScope::Filtered`；值提交后一次、空列表不发、监听者抛错只 warn）；上游 `vendor/loader/src/index.ts` 也只有这 5 个，`exit` 不实现）；**await 拦截**：`inject: { loader: { await: true } }`（或 `Inject::with_intercept("loader", Rc::new(LoaderIntercept::new(true)))` → `LoaderIntercept { await: bool }`）的依赖方在 `Loader::tasks()` 非空时保持 `Pending`、`await_ready()` 等空后收敛，不声明 / `await: false` 的依赖方不等；热重读的唯一触发点是 `Include::refresh()`（归 Include 卡）；**L11 的另一半是 8 分支自 dispose 判定**：`internal/plugin` 的 teardown 视图里按设计 §8.9 的顺序逐条判（顺序即行为），全不命中才写 `entry.options.disabled = true` 并按 `EntryChange` 交给 `EntryTree::commit`（根树的 commit 是空实现），命中任一即不写；`unload` 日志打在第 5 条「树在销毁」之后、第 6 条之前（`show_log` 条件同 apply / reload）。**这一判定与 `inject` 合并（`internal/plugin` 的 Pending 视图）由树构造时注册的监听做**（`docs/tech/m2-config-loader-design-v1.0.md` §8.1 第 7 步 / §8.9）；只建树不装 Loader 也拿得到 | entry 的初始化 / 状态 / 错误可查询；配置热重读（拉取式，不做文件监听）；loader 的 await 拦截语义与 8 分支自 dispose 判定（L11） | L3、L6、L11 | M2 |

### 2.4 M2 新增：schema 面与注入接缝

| 编号 | 接口（最小签名，示意） | 语义 | 语义来源 | 最小里程碑 |
| --- | --- | --- | --- | --- |
| API-18 | `schema::{SchemaNode, SchemaMeta, SchemaKind, PathSeg, ResolveOptions, Resolved, resolve, resolve_detailed, simplify, equal_except_volatile, Schema, ValidationError, Issue, Volatile<T>, VolatileHandle, ConfigPath, ResolvedConfig}`；`#[derive(Config)]`（core re-export：`cordis_core::Config` 与 `cordis_core::schema::Config` 两个路径都可用）；`Schema` trait（手写 `impl Schema` 是一等公民，derive 只是糖） | schema 的数据模型、解析、简化、只差 volatile 的比较器、错误与 volatile 引用类型（`PathSeg` / `ConfigPath` 供手写 `volatile_refs` 构造路径；`resolve_detailed` / `Resolved` 供两段式拿普通值指纹） | K10、K11、L1、L3、L12 | M2 |
| API-19 | `Fiber::resolve_config(&Value) -> Result<ResolvedConfig, ValidationError>`（纯函数）；`Fiber::config_raw()`、`Fiber::config_effective()`、`Fiber::config_ops() -> Option<Rc<ConfigOps>>`、`Fiber::update(config)` 的两段式语义；`ConfigOps::{schema, resolve, export, simplify, volatile_refs}`（D-M2-13 的类型擦除接缝，`cordis_core::ConfigOps` 与 `cordis_core::schema::ConfigOps` 两处可用；`ResolvedConfig::typed_any()` 给类型擦除句柄）；**M2 加性五方法**（loader 的 volatile 提交 / 重挂接缝）：`Fiber::config_ordinary() -> Option<Value>`（运行中配置的普通值指纹）、`Fiber::config_refs() -> Vec<(ConfigPath, VolatileHandle)>`（运行中的 volatile 引用）、`Fiber::set_config_raw(raw)`（只落 raw + 推进 `config_revision`，不解析、不改有效值 / error、不发事件）、`Fiber::update_no_save(config) -> impl Future<Output = Result<(), CordisError>>`（与 `update` 同语义但不落 `internal/commit`；两者共用一份内部实现）、`Fiber::refresh_dependencies() -> bool`（重算依赖 epoch / 刷依赖，dsh 的 `_checkImpl`） | 配置两段式：raw 保留 / 候选解析纯 / 发布点唯一 / 惰性解析；`ConfigOps` 是 fiber 与 loader 唯一做 schema 驱动操作的入口。五个加性方法是 `Entry::update` 的 volatile-only 判定与 `_commit_volatile` / `loader/patch-context` 终端刷依赖的读写口（差异见 `docs/parity-schema.md` S30） | K10、K11、L12 | M1（面）/ M2（两段式 + 加性五方法） |
| API-20 | `ContextKey<T>`（键的身份就是类型 `T`）、`ctx.annotate(key: ContextKey<T>, value: Rc<T>) -> Context`、`ctx.annotation(key) -> Option<Rc<T>>`；`ScopeCell`（`new`；`replace_isolate(&self, HashMap<ServiceName, Label>)`、`replace_intercept(&self, HashMap<ServiceName, InterceptValue>)`、`replace_parent(&self, Option<Context>)`，都是整表替换）；`ctx.with_scope_cell(cell: ScopeCell) -> Context`（挂在调用方节点上，返回同一节点）；`Context::mint_label() -> Label`；读面：`ctx.scope_label(name) -> Option<Label>`、`ctx.intercept_layers(name, Option<InterceptValue>) -> Vec<InterceptValue>`、`Label::id() -> u64` | entry 标记与 base 地址的承载（注解；键按类型，沿父链最近一层赢）；entry 节点上唯一可变的覆盖板（整表替换；查找顺序「本节点不可变覆盖 → 本节点 cell → 父节点」，换表对已存在的子上下文 / fiber 立即可见；祖先覆盖链仍不可变）；loader 的 entry 级 isolate / intercept 就是这块板子的两个调用方 | K1、K2、K12、L4 | M2 |
| API-21 | `fs::FileStore::{read(&Path) -> Result<String, FileError>, write(&Path, &str, Option<&str>) -> Result<WriteOutcome, FileError>}`、`fs::WriteOutcome::{Written, Stale}`、`fs::FileError::{NotFound, PermissionDenied, Other(String)}`、`fs::MemoryFileStore` | 文件访问注入；loader 唯一碰文件的方式（不变式 6 不开口子）；`expected = Some(text)` 是原子比较并写 | L6、L8、L12 | M2 |
| API-22 | `resolve::{PluginResolver（scope_of(&Path) -> ScopeKey；resolve(&ScopeKey, &str) -> Result<Rc<dyn PluginFactory>, ResolveError>）, ScopeKey, PluginFactory（对象安全：spawn(&Context, Value) -> Result<Fiber, CordisError>；`Plugin` 是 `Sized` 的，写不出 `Rc<dyn Plugin>`）, plugin_factory, PluginId, ResolveError::{ModuleNotFound{name}, Other(String)}, StaticResolver, Builtins / BuiltinKind, ScopeMarkers, resolve_name}`、`Loader::builtins()`（预置 `cordis:group` / `cordis:include`；`Loader::builtins()` 本体属 Loader 卡，数据出处是 `resolve::Builtins::preinstalled`） | 静态模块解析、项目 scope 缓存（失败不缓存）与内置名（数据契约）；`resolve_name` 是「内置名 → 相对路径按 base 解析成绝对路径 → 宿主解析器」的优先级入口。**`Builtins` 的键是完整 specifier（`cordis:group` / `cordis:include`），不是去前缀的 suffix**（内置名是数据契约，profile 里就写 `cordis:include`；设计 §8.8 的 `name[7..]` 是 Node 侧写法）。相对路径只做词法归一、**不钳制越出项目根的路径**（`../../../etc/x.yml` 原样交宿主）；包含性检查归宿主解析器 | L10（静态） | M2 |
| API-23 | `patch::{PatchOptions, PatchResult, PatchIndex, EntryOwner, EmbeddedSlot, EntryParent, Journal, JournalRecord, JournalChanges, Warn, no_warn, apply_patches, route_journal, ensure_ids, ensure_insert_ids}` + `apply_entry_patches`（`apply_patches` 的再导出）；落地签名：`apply_patches(data: &[EntryOptions], patches: &mut [PatchOptions], warn: &Warn) -> PatchResult`、`Warn = Rc<dyn Fn(&str, &[&str])>`（结构化 message + 字段，默认空实现 `no_warn()`）、`PatchIndex::{entry(&self, id: &str) -> EntryOwner, key(&self, id: &str, key: &str) -> EntryOwner, file_owned(&self, id: &str, key: Option<&str>) -> bool}`、`route_journal(journal: &Journal, data: &mut Vec<EntryOptions>, patches: &mut [PatchOptions], warn: &Warn) -> bool`、`ensure_ids(entries: &mut [EntryOptions], used: &dyn Fn(&str) -> bool)`、`ensure_insert_ids(patches: &mut [PatchOptions], used: &dyn Fn(&str) -> bool)`；`PatchOptions` 与 `EntryOptions` 同形（原始对象：`id` / `name` / `config` / `group` / `disabled` / `inject` / `isolate` / `intercept` / `extra` + `insert`）；`EntryOwner::{File, Patch{index}, Embedded{index, key: EmbeddedSlot}}`；`Journal` 是保序唯一表（同 id `insert` 原位替换内容、保留首次插入序；`Journal::{new, insert, get, get_mut, remove, iter, len, is_empty}`；合并规则如 created 后即删 / remove+upsert → created=false 仍归 Include 卡），`JournalRecord` / `JournalChanges` / `EntryParent` 与它一起是 Include 卡接同一份的最小形状 | patch 组合算法唯一一份实现（`apply_patches`）；`apply_entry_patches` 是它的再导出，`PatchResult{data, index}` 是唯一产出；顺序敏感、边插入边索引、替换 group 的 `config` 前先 unmount、patch 不跨 include 边界；`route_journal` 按归属分流改 `data` / `patches` 并返回是否改了 patch（改完由调用方重新 `apply_patches` 重建索引） | L7、L13（算法部分） | M2 |
| API-24 | `cordis_runtime::StdFileStore`（`impl FileStore`，feature `std-fs` 默认开；`--no-default-features` 仍能编） | 默认文件实现（临时文件 + 替换 + 有限重试 + 原子比较并写）；本仓库唯一直接调 `std::fs` 的库位置 | 不变式 6 | M2 |

## 3 v1.0 移出的条目（dsh 产品层，不在目标）

| 原编号 | 原内容 | 为什么移出 | 归属 |
| --- | --- | --- | --- |
| API-12 | `handle.subscribe(EventFilter)` 交付结构化 Event | 事件投影是产品层（cordis 只给 EventBus / 监听） | 将来做外壳时再定 |
| API-13 | `session_create / session_prompt / session_cancel / session_snapshot` | session / turn 是 dsh 的 agent 概念 | 将来接 dsh 时另立项目 |
| API-14 | `approval_decide / register_tool` | 审批与工具是 dsh 产品层 | 同上 |
| PROTO-1 – PROTO-11 | 引擎协议命令（hello / 建会话 / prompt / cancel / 快照 / 事件流 / 审批 / 关闭 / 列表 / 配置） | 协议 facade 不是 cordis-v4 的能力 | 产品层 |
| EVT-1 – EVT-12 | 结构化事件投影 | 同上 | 产品层 |
| PORT-1 – PORT-8 | Host Ports（LLM / Storage / Workspace / ToolExecutor / ApprovalPolicy / Secrets / Telemetry / Clock） | 宿主能力注入；内核是纯逻辑，不认这些概念 | 产品层 |
| —— | preset / profile 组合（原 D-4） | dsh 层（`packages/preset` / `packages/bundle`） | 将来接 dsh 时另立项目 |

边界一句话：**内核只认 Cordis 的对象（Context / Service / Event / Fiber / Effect / Plugin / Loader / Entry），不认 dsh 的名词（agent / session / preset / tool / LLM）。**

## 4 M1 交付物 → 契约条目映射

| M1 工项（issue #2，9 项） | 契约条目 | 语义来源 | 缺口 |
| --- | --- | --- | --- |
| cordis-core 骨架 | API-1 – API-6、API-17 | K1–K9 | 无 |
| 单线程执行器 | API-9、API-10 | K4 | 无 |
| Context 树：isolate / intercept | API-1 | K1、K2、K12 | 无 |
| 服务生命周期与退役收敛 | API-2 | K2 | 无 |
| DI：inject 解析与收敛 | API-3、API-6 | K3、K7 | 无 |
| Fiber 状态机 | API-6 | K4 | 无 |
| Effect | API-4 | K5、K6 | 无 |
| 事件：五种派发 + filter + 归属 | API-5 | K8、K9 | 无 |
| 失败隔离与可观察 | API-8、API-17 | K7、K13 | 日志 exporter 与级别过滤在 M3 |

## 5 后置清单

| 项 | 最早时点 | 契约里现在怎么表述 |
| --- | --- | --- |
| 动态插件后端（`PluginLoader` / WIT / cdylib ABI） | 可选 A（触发条件见 roadmap §6） | 库 API 不暴露；内核只留插件身份 |
| 插件分发与安装 | 可选 B（roadmap §7） | 不进契约 |
| agent 循环 / session / preset / profile | 不在本项目 | 不进契约（§3） |
| 引擎协议 / Host Ports | 不在本项目 | 不进契约（§3） |
| 配置表达式 | 不做（D9） | 配置只放静态值 |

## 6 变更记录

- **v1.4（2026-12-19，补修三处文档不一致）**：API-16 不再解释事件个数——`docs/tech/m2-config-loader-design-v1.0.md` §7.2 已按实际改准为**五个** `loader/*` 事件（并删掉表里的重复行），其余文档的免责说明一并清掉；本页历史条目里「`Entry::update` 的 `force` 本卡忽略」的旧句删净（`force` 已在 API-15 正文写准：为真时 `pending` 空也重跑 `loader/patch-context`）。语义不变。

- **v1.4（2026-12-19，结构评审返工）**：API-15 的 semantics 删掉「`force` 入参本卡忽略」的旧句（本卡已实现 force：`pending` 空也重跑 `patch-context`，§8.2 第 5 步），改成按落地写；API-16 的 L11 语义补上 `loader/patch-context` 的发点顺序（`Entry::init` 里 import 成功之后、spawn 之前，import 失败不发事件、不换表）。

- **v1.4（2026-12-19，8 分支自 dispose 落地写准）**：API-19 补 B 段落的加性五方法（`Fiber::{config_ordinary, config_refs, set_config_raw, update_no_save, refresh_dependencies}`，diff 记 `docs/parity-schema.md` S30）；API-6 补两个加性句柄方法 `Fiber::same_fiber`（第 3 条的判据）与 `Fiber::plugin_registered`（第 4 条的判据，M2 恒 `true`）；API-16 的 L11 语义补上「8 分支自 dispose 判定（写回 `disabled` 并 `commit`）+ `unload` 日志，监听由树构造注册（`internal/plugin` 的 Pending / Disposed 两个视图）」。语义见 `docs/tech/m2-config-loader-design-v1.0.md` §8.9；行为用例见 `crates/cordis-loader/tests/self_dispose.rs` 与 `crates/cordis-loader/tests/loader.rs`。

- **v1.4（2026-12-19，loader 服务 / 观察面 / 5 个 `loader/*` 事件与 await 拦截落地写准）**：API-2 补可用性谓词的依赖方上下文面——新增 `Context::provide_with_intercept_check(key, impl, check: impl Fn(&T, CheckContext<'_>) -> bool)` 与 `CheckContext`（`intercept()` / `ctx()`；`provide_with_check` 签名不变）；API-3 补 `Inject` 的 per-service intercept 面（`with_intercept` / `set_intercept` / `intercept` / `has_intercept`，加性：`names` / `push` / `of` / `with` 不变）与 `Fiber::add_inject_intercept`，说明 check 如何读到「依赖方声明的该服务配置」（对齐 dsh 的 `[Service.check]` 以依赖方为 this 调）；API-15 补 `loader::{Loader, LoaderPlugin, LoaderOptions, LoaderIntercept, LOADER_KEY, TaskHandle, TaskKind}`（`LoaderPlugin::Config = serde_json::Value`，`{"base_url": "…"}` 解析成 `LoaderOptions`——设计 §7.1.2 的 `type Config = LoaderOptions` 只是示意签名：Rust 侧 `ctx.plugin` 的配置入参是插件关联类型，配置文件进来自带 JSON 形状，故取 `Value`；`base_url` 决定树的根、缺省取父上下文 `BASE_URL_KEY` 注解再退回 `.`、`builtins` 默认 `Builtins::preinstalled()`）、`Entry::{phase, snapshot, source, notify_volatile_update}`、`EntryTree::{builtins, set_entry_source, entry_source, EntrySourceLocate}` 与 `events` 的 5 个描述符 / 发射接缝；API-16 落观察面 `Loader::{snapshot, entry, locate, tasks, await_ready}`（`EntrySnapshot` / `EntryPhase` 五态 / `error` 不抹旧值直到成功 / `source` 有 `Locate` 时 / `locate` 沿 fiber 父链找 entry 标记）与 **5 个** `loader/*` 事件的发点（表里就是这 5 个；上游也只有这 5 个，`exit` 不实现）；`loader/config-update` 发在带接收方的 `EntryTree::with_commit`（进入 journal 之前），根树（`EntryTree::new`）不发——对齐 dsh 的 `Loader.commit` 空实现；`loader/volatile-update` 的 `EventScope::Filtered` / 空列表不发 / 监听者抛错只 warn 三条由 `Entry::notify_volatile_update` 与 `events::emit_volatile_update` 固定。API-7（`Config`）无改动：配置 trait 的五方法面没有变，Loader 插件的配置走 `Value` + `LoaderOptions::validate`。语义见 `docs/tech/m2-config-loader-design-v1.0.md` §7.1.2 / §7.2 / §6.4；行为用例见 `crates/cordis-loader/tests/{loader,loader_events}.rs` 与 `crates/cordis-core/tests/inject_intercept.rs`。

- **v1.4（2026-12-19，loader 族错误码、entry 树落地面与 API-23 patch 面写准）**：API-17 的 `ErrorCode` 分类补 `loader` 族（5 个码，`as_str()` 同步）；API-15 按落地签名补全 entry 树 / 组 / 载体 / realm 面（`EntryTree::{with_commit, ctx, base, root, realms, import, register_builtin, commit}`、`EntryTree::SEP`、`Entry::{options, ctx, id, parent, fiber, subgroup, subtree, error, last_error, error_code, disabled, update}`、`entry::{*, InjectSpec, ENTRY_KEY, BASE_URL_KEY, entry_of, base_url_of}` 导出、`isolation::{Realms, RealmSlot, RealmKind}`、`group::{GroupCarrier, group_factory, group_children}`、`tree::{EntryChange, EntryCommit, TargetGroup, TreeDeps, TreeError, AnonymousIds}` 与 `TreeError::code()` / `From<TreeError> for CordisError`；`AnonymousIds` 与注解键是后续卡接缝）；API-20 补读面 `Context::scope_label` / `Context::intercept_layers` 与 `Label::id`（loader 的 isolate / intercept 接线读它们）。API-23 补 `EmbeddedSlot` / `EntryParent` / `Journal` / `JournalRecord` / `JournalChanges` / `Warn` / `no_warn`，并写出 `apply_patches` / `PatchIndex` / `route_journal` / `ensure_ids` / `ensure_insert_ids` 的落地签名与 `PatchOptions` 的对象形状（与 `EntryOptions` 同形 + `insert`）；`apply_entry_patches` 是 `apply_patches` 的再导出（D-M2-21）；`Journal` 是**保序唯一表**（同 id `insert` 原位替换、保留首次插入序，`Journal::{new, insert, get, get_mut, remove, iter, len, is_empty}`），合并规则仍归 Include 卡，`JournalRecord` / `JournalChanges` / `EntryParent` 与它一起是 Include 卡接同一份的最小形状。语义不变，行为用例见 `crates/cordis-loader/tests/{isolation,group,errors,patch}.rs（patch 见 `docs/test-baseline.md` §3.8）`。

- **v1.4（2026-12-18，API-20 签名写准）**：API-20 落实现后把签名补全到可编译的精度——`ContextKey<T>` 按类型作键；`annotate` 的 value 是 `Rc<T>`；`ScopeCell` 的表参数是 `HashMap`，`replace_parent` 收 `Option<Context>`（`None` 恢复原父节点）；`with_scope_cell` 挂在调用方节点上、返回同一节点（`id()` 不变）；补「整表替换、查找顺序 本节点不可变覆盖 → 本节点 cell → 父节点、换表对已存在的子上下文 / fiber 立即可见」的口径。语义不变，只补签名与口径。行为用例见 `crates/cordis-core/tests/context_seam.rs`。

- **v1.4（2026-12-18，条目名补充）**：API-18 的条目名补 `Schema` trait、`equal_except_volatile`、`PathSeg`、`SchemaKind`、`resolve_detailed`、`Resolved`（只补条目名，不改既有条目签名）；`#[derive(Config)]` 注明两处可导入路径。

- **v1.4（2026-12-18，API-19 按实现改准）**：API-19 的 `effective_config()` 按实现是 `config_effective()`（M1 起的既有方法名）；补 `Fiber::config_ops() -> Option<Rc<ConfigOps>>`、`ConfigOps` 五操作与 `ResolvedConfig::typed_any()`（D-M2-13 的类型擦除接缝，语义见 `docs/tech/m2-config-loader-design-v1.0.md` §5.4 / §7.1.1）。

- **v1.4（2026-12-18）**：M2 面定稿。API-7 扩成五方法（schema / validate / to_raw / simplify / volatile_refs，均有默认实现）；API-15 / API-16 从「按插件对象装一个」改准为 entry 树面与观察面（签名级改动）；新增 §2.4 的 API-18–API-24（schema、两段式、Context 接缝、FileStore、PluginResolver、patch 导出、StdFileStore）。语义见 `docs/tech/m2-config-loader-design-v1.0.md` §7.1。

- **v1.3（2026-12-18）**：与 M1 实现对齐。API-5 补全事件面实际形态（`EventScope` 两形态无谓词、M1 同步 hook、`serial` / `bail` 返回 `Option<R>`、`EmitError` 聚合口径、`on_with` / `waterfall_async` 额外入口）；API-9 / API-10 / API-11 按 `cordis-runtime` 的实际形态改写（`RuntimeHandle` 纯数据句柄、`shutdown` 的三条驱动路径与错线程静默 no-op、`shutdown_timeout` / `yield_now` / `threshold_sink` 额外 API 备注、阈值落点）。语义见 `docs/tech/m1-kernel-design-v1.1.md` §7.4 的 D-M1-21–D-M1-50。
- **v1.2（2026-12-18）**：与 M1 实现对齐。API-4 `effect_async` 返回 `Result<Disposer, CordisError>`（注册门被拒可观察）；API-6 补 `error()` 返回克隆值 `Option<CordisError>`；API-7 `Config` 加 `Clone + to_raw`；API-9 补 `Context::root_with_spawner` 注入点与「内核只持 `Weak` 执行器」。语义见 `docs/tech/m1-kernel-design-v1.1.md` §7.4 的 D-M1-09–D-M1-20。
- **v1.1（2026-12-17）**：目标收回到 cordis-v4 后重写。删掉协议（PROTO / EVT）、Host Ports（PORT）、session / turn / approval、事件投影与 preset / profile；只留内核库 API（API-1–11、API-15 / API-16、API-17）。新增 §3 说明移出项与理由；API-2 的 `get` 签名按 M1 方案 D-M1-01 写成 `Option<Rc<T>>`。
- **v1.0（2026-12-17）**：M0 交付；当时按「可嵌入 agent 内核（harness SDK）」的口径写了库 API + 协议 + Host Ports 三类清单（此口径已作废，见 D14）。

## 7 变更规则

- 新增或修改内核库 API 条目要同时改本文件与 `docs/technical-design.md` 的指针。
- 里程碑调整要同时改 `docs/roadmap.md` 与对应 issue。
- 产品层的接口（协议 / Host Ports / session）要进本契约，必须先改 D14 的目标边界 —— 本项目不接。
