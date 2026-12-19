# M2 技术方案：配置系统（schema / 惰性 / volatile）+ cordis-loader（entry 树 / group / include / patch / 热重读）v1.0

- 状态：已确认 · 2026-12-18（负责人确认；M1 行为改准一处获同意）
- 作者：CTO
- 输入：issue #3（2026-12-18 正文，13 条工作项 + 交付物 + 退出条件 + kill criteria）· `docs/roadmap.md` §4 / §10 · `docs/parity.md` K10 / K11 / L1–L13（L9 不做）· `docs/technical-design.md` §6 / §7 · `AGENTS.md` §3 / §4 · 拍板与前置约定 v0.1（两处 CTO 约定）· schema 语义对照账本 v0.1
- 事实基线：cordis-rs `main` @ `f963419`（`git rev-parse HEAD` 复核）；上游 deepseek-harness @ `d87fa15`（vendor 行号指 `vendor/schemastery/src/index.ts`、`vendor/loader/src/**`、`vendor/include/src/**`、`vendor/cordis/src/**`）
- 落点：本文件 `docs/tech/m2-config-loader-design-v1.0.md`（正文）；`docs/parity-schema.md`（附录 A 的账本 v0.2）；文档同步改法见附录 B（连同交付段落地）
- 拍板记录（2026-12-18，负责人）：U-1 L11 两半都在 M2（按 dsh 语义）；U-2 group / include 的载体在 M2、M3 只做插件包形态；U-3 契约 v1.4 由 CTO 出草案；M1 的 `Fiber::update` 惰性改准获同意。
- 口径：编号 `D-M2-xx` 是本方案的实现层决定（§7.4），不另立 ADR；两处 CTO 约定（derive 落 `cordis-core-macros`、loader 走注入的文件访问接口）已在拍板单里记过，这里补接口、代价与退出条件（§1.3）。全文不写排期与人日、不写实现代码；顺序只表达「谁先谁后、依赖什么、前置条件是什么」。

## 1 结论

**M2 只做一件事：让「一份配置文件」能把 Cordis 内核装配起来，并且在配置改动时按 dsh 的语义决定「提交引用 / 最小重挂 / 重读文件」。**

五句判断：

1. **配置是两段式**。entry 的 `config` 是原始值（不求值、不校验，保留到下次激活）；fiber 在 `inject` 就绪后才解析成有效配置；解析是纯函数；只有「激活」与「首次成功更新」两个发布点（K10）。
2. **volatile 是固定对象路径上的一个稳定引用**。只有 volatile 值变化时不重挂：先逐个提交引用，再发一次 `loader/volatile-update`；普通值也变了就退回普通更新路径（K11）。
3. **entry 树是数据骨架**。字段是 `id / name / config / group / disabled / inject / isolate / intercept`，未知字段原样保留；patch 按顺序叠加、`insert` 立刻建索引；include 是「文件即数据」的那一层，**冲突时文件赢**（L1、L2、L4、L5、L6、L7）。
4. **文件读写与模块解析都是注入接口**。loader 不碰 `std::fs`（不变式 6 不新增例外）；YAML 走 YAML 1.2 core + 源码位置；`!!js` 只识别、不求值、按解析错误报（带文件与行列，D9）。
5. **schema 语义用一份账本钉住**。v0.2 起头版随 M2 落进 `docs/parity-schema.md`（附录 A），施工时发现差异就地加行，不留「以后再说」。

改动面：`cordis-core` 新增 `schema` 模块与两段式解析（**不新增运行时依赖方向的边**：core 仍不依赖执行器 / fs / HTTP）；新增 `cordis-core-macros`（proc-macro）与 `cordis-loader`（entry 树 / patch / include / YAML / 解析 / 观察）；`cordis-runtime` 只多一个默认 `FileStore` 实现。最需要盯的假设是 §11.1 的 A-1（YAML 解析器能否给出节点位置与 tag/anchor 事件）与 A-2（共享值模型能否让 alias 写回对齐）。

### 1.1 选项对照（必须给「不做」）

| 选项 | 做什么 | 代价 | 结论 |
| --- | --- | --- | --- |
| 维持现状 | 不写 loader：宿主手写 Rust 逐个装插件（今天就是这样） | 无进展。issue #3 的 13 条工作项全部没有落点；`docs/roadmap.md` §4 的两个退出条件（示例配置装配、volatile 与惰性用例）没有判据；M3 的 group/include/timer/hmr 没有可挂的树 | 否 |
| 最小改动 | 只做 core 的 schema + 两段式 + volatile，loader 只做「读一份 JSON、按 name 装插件」 | 省掉 entry 树 / patch / include / 回写 / 热重读。**但 M2 自己的退出条件就不成立**：示例配置要 group / include / patch / isolate；K11 的验收要 loader 的 diff 与引用提交；L1–L13 里有 9 条没有落点 | 否，留作回退档（§9.4） |
| 把 profile 语义一并搬回（表达式 + CLI + HMR） | 配置表达式、`--dump-config` 命令行、文件监听 | D9 / D14 已否；还会把 M3 的插件与 HMR 提前拉进 M2（范围膨胀） | 否 |
| 推荐（本方案） | core 加 `schema` 模块 + 两段式 / volatile 提交；新 crate `cordis-loader`（entry 树 / patch / include / YAML / 解析 / 观察 / 文件注入）；新 crate `cordis-core-macros`（Config derive）；runtime 给默认 `FileStore` | workspace 从 2 个 crate 变 4 个；新增 YAML 依赖与共享值模型两处设计负担 | 是 |

一句话说不做会怎样：没有 schema 与 loader，内核只能被手写代码装配，`docs/roadmap.md` §4 的退出条件无处验收；M3 再补就得把「树 / 补丁 / 持久化」三件事同时做，成本比现在拆开做高。

### 1.2 边界：本里程碑不做的

已撤出（**别再拉回来**）：配置表达式与 `!!js` 求值（D9）；CLI 与 `--dump-config` 命令行（D14）；文件监听与 HMR（M3）；动态插件运行时（可选 A）；插件分发（可选 B）。

再加四条本方案明确不做：

- `cordis-sdk`（插件作者 API 包）：M3；M2 只有 `cordis-core-macros` 被 core re-export。
- `cordis:group` / `cordis:include` 的**插件包**形态（`plugins/group`、`plugins/include`）：M3 的薄壳；M2 只交树载体实现（见 §11.3 U-2）。
- L13 里「不启动树就输出生效配置」的库级接口：M3；M2 只交与 L7 同一份实现的组合算法导出（`apply_entry_patches`）。
- L10 的动态解析（按包解析到 Wasm / cdylib）：可选 A；M2 只做静态解析。
- `exit` 事件（Node 的进程信号钩子）：不适用（Rust 宿主自己决定退出），事件名不进 kernel 契约。

### 1.3 两处 CTO 约定：接口、代价、退出条件

#### 1.3.1 Config derive 落 `cordis-core-macros`，core 的 schema 模块 re-export

- **接口**：用户侧只写 `#[derive(Config)]`（`use cordis_core::schema::Config;` 或 `cordis_core::Config` 的 re-export）。生成两件事：`impl cordis_core::schema::Schema`（给出该类型的 `SchemaNode` 描述）与 `impl cordis_core::Config`（`schema()` / `validate()` / `to_raw()`：`validate` 走 `schema::resolve` + serde 反序列化、`to_raw` 走 serde 序列化；`volatile_refs()` 只在含 `Volatile<T>` 字段时生成（否则走 trait 默认的空列表）；`simplify()` 走 trait 的默认实现 = `schema::simplify(&Self::schema(), &self.to_raw())`）。trait 没有 `DeserializeOwned` 约束（M1 手写 impl 与 `Value` 不改也要编），所以 `Config::validate` 的默认实现只能返回「未实现」错误，真正的校验由 derive 或手写 impl 给出（返工改准，见 `docs/parity-schema.md` S25）。proc-macro crate 只依赖 `syn` / `quote` / `proc-macro2`，**不依赖 core**（生成代码写 `::cordis_core::…` 路径，与 serde derive 同形），因此 `core → core-macros` 不成环。
- **代价**：workspace 多一个成员；`cordis-core` 的依赖表增加 `cordis-core-macros` 与 `serde`（`derive`），`docs/technical-design.md` §6 与 `AGENTS.md` §3 的依赖边界要改（附录 B）；`cordis-sdk` 推迟到 M3，插件作者面在 M2 只能通过 `cordis-core` 用到 derive。
- **退出条件**：M3 的 `cordis-sdk` 若要把 derive 与插件作者 API 合并发布 → 把 `cordis-core-macros` 收进 `cordis-sdk`，只改 re-export 路径与包名，不改 API 语义。若「schema 描述数据化」被证明表达不了真实配置（A-3 失败）→ 退路是让 `impl Schema` 手写成为一等公民（现在就是设计前提：`Schema` 是公开 trait，derive 只是糖），不引入运行时类型注册表。

#### 1.3.2 loader 不直接调 `std::fs`：文件读写走注入的文件访问接口

- **接口**（`cordis_loader::fs`）：`trait FileStore` 两个方法 —— 读整文件（`read(path) -> Result<String, FileError>`，不存在回 `FileError::NotFound`）、写整文件（`write(path, content, expected: Option<&str>) -> Result<WriteOutcome, FileError>`）。`expected = Some(text)` 表示「仅当磁盘内容仍等于 text 才写」（原子比较并写），返回 `WriteOutcome::{Written, Stale}`。**原子替换与临时文件策略由宿主实现在 `write` 内部保证**（默认实现 `cordis_runtime::StdFileStore` 用「同目录临时文件 + rename + 有限重试」，重试策略不进接口）。宿主构造 `Loader` 插件时注入 `Rc<dyn FileStore>`；测试用 `cordis_loader::fs::MemoryFileStore`。
- **为什么写要带 `expected`**：L6 的可观察契约是「文件赢 + 冲突上报」。不带预条件的写会静默覆盖外部编辑，冲突就无法被观察。这不是「长大」，是把 dsh 的「预检查 + rename」压成一次原子操作（对齐 `StaleWriteError` 那一支）。
- **M2 只做拉取式**：读（`Include` 装载 / `refresh()`）、写（回写 / flush）、上层触发的 `refresh()`。**不定义 watcher trait**：给 M3 的扩展位就是 `Include::refresh()`（幂等、可重入、返回可等待的 flush 结果），M3 的 hmr 只需在文件变更时调它。`refresh()` 之外不加监听接口，避免为将来先定一个猜出来的形状。
- **代价**：loader 多一个 trait 与一个注入点；测试要一个内存实现；`AGENTS.md` §4 不变式 6 补一句「loader 取文件走注入接口」（附录 B）；`cordis-runtime` 多一个 `loader` 依赖边（`runtime → loader → core`，仍是单向树）。
- **退出条件**（沿用拍板单，并写死判据）：接口如果被迫长出大量 fs 细节 —— 判据是 **`FileStore` 的方法数 > 2，或参数里出现重试 / 权限 / 锁 / 临时文件策略** —— 说明它只是 `std::fs` 的复述，那时改成 loader 内 `std::fs` + feature 开关，并在不变式 6 里写明例外与代价。第二条退出条件：host 给不出原子比较并写（`expected` 无法实现）→ 退到「loader 侧先 read 比较再 write」的两次调用（接受 TOCTOU 窗口），并在 L6 的边界里记一条差异。

## 2 目标与非目标

**目标**：把 issue #3 的 13 条工作项落到可施工的模块、数据、接口、流程、观测与回滚；每条能指到 `docs/parity.md` 的条目号与参照用例。

### 2.1 13 项对齐表（issue #3 → 承载 → parity → 参照用例 → 本方案落点）

| # | issue 工作项 | 承载 crate / 模块 | parity | 参照用例（`docs/test-baseline.md` 编号 + 上游 spec） | 落点 |
| --- | --- | --- | --- | --- | --- |
| 1 | `Config` derive / schema：默认值、校验、序列化往返、volatile 标记 | `cordis-core::schema`、`cordis-core-macros` | K10（schema 语义 S1–S12，附录 A） | T-VOL-01–10；`scripts/volatile-config.spec.ts` 10 条；`scripts/cordis-config-access.spec.ts` 4 条 | §6.1、§7.1、附录 A |
| 2 | 惰性配置解析：raw → 依赖就绪后 resolved；依赖替换时重解析 | `cordis-core`（Fiber） | K10；区间 P7 | T-VOL-06；`cordis-config-access.spec.ts` 4 条 | §8.1 |
| 3 | volatile 更新路径：仅 volatile 变化不 remount，提交引用并发出 `loader/volatile-update` | `cordis-core`（Volatile）+ `cordis-loader::entry` + `diff` | K11；P8 | T-VOL-01–10、T-DIFF-01–11、T-LV-01–20（重点 T-LV-02/03/04/13） | §6.2、§8.2 |
| 4 | Entry 树：id / name / config / group / disabled / inject / isolate / intercept / 未知字段保留 | `cordis-loader::{entry,tree,group,isolate}` | L1、L2、L4；P11、U1 | `cordis-loader-rc9.spec.ts`「rejects invalid options before a tree changes」；`cordis-entry-commit.spec.ts`；`cordis-include-journal.spec.ts`「rejects a cross-tree move…」「transfers the members of a group…」 | §6.3、§8.4 |
| 5 | group 嵌套子树；include 文件挂载与 subtree 生命周期 | `cordis-loader::{group,include}` | L5、L6；P6 | T-RELOAD-01–06、T-LV-10；`cordis-include-journal.spec.ts` 10 条 | §6.4、§8.4 |
| 6 | YAML 方言与源码位置：YAML 1.2 core；`!!js` 只识别不求值、按解析错误报（带文件与行列）；两条写回路径的 alias 策略各自对齐 | `cordis-loader::{yaml,value}` | L8；U2 | `cordis-entry-yaml.spec.ts` 6 条；`cordis-loader-rc9.spec.ts`「parses YAML 1.2 core scalars and locates syntax errors」「locates an unresolved alias as a parse error」 | §6.7、§8.7 |
| 7 | 模块解析与项目 scope：`cordis:` 内置名、按项目 scope 缓存、找不到报在 name 位置 | `cordis-loader::resolve` | L10（静态部分）；P13 | `cordis-loader-resolve.spec.ts` 5 条 | §6.6、§8.8 |
| 8 | Patch：按顺序应用、`insert` 边插入边索引、id 覆盖、不匹配告警跳过 | `cordis-loader::patch` | L7；P5 | `cordis-entry-commit.spec.ts`「detaches file entries even with no patches」「clones inserted groups and lets later patches address their descendants」；T-RELOAD-03/04 | §6.5、§8.5 |
| 9 | commit 回写与 schema simplify：运行时 config 反序列化成可写形状、volatile 引用落成普通值 | `cordis-loader::loader` + `cordis-core::schema::simplify` | L12；P8 | T-LV-09、T-LV-10；`cordis-entry-commit.spec.ts`「reports explicit Fiber saves and self-disposal but ignores child disposal」 | §8.2、§8.5 |
| 10 | 配置热重读：文件变更触发差异比较与最小化重挂载 | `cordis-loader::include` + `entry` | L3；P10 | T-RELOAD-01/02/05、T-LV-12 | §8.3 |
| 11 | Loader 观察：entry 初始化 / 状态 / 错误可查询；**并含 L11 的 8 分支自 dispose 判定** | `cordis-loader::{loader,observer}` | L11 | `cordis-entry-commit.spec.ts`「reports explicit Fiber saves and self-disposal but ignores child disposal」「keeps adopted entries and does not report file-driven removal or owner teardown」 | §6.4、§8.9 |
| 12 | Patch 组合算法导出：`applyEntryPatches` 等价物（带 `PatchResult`），与 L7 同一份实现 | `cordis-loader::patch`（一处实现 + 一个再导出） | L13（算法部分）；P5 | `cordis-entry-commit.spec.ts`；T-RELOAD-03 | §6.5、§8.5 |
| 13 | schema 语义对照账本：v0.1 起头版落进 `docs/`，写明「施工时补齐」口径 | `docs/parity-schema.md` | K10 / K11 / L1 / L3 / L12 里的 schema 语义 | —（它是判据本身） | 附录 A |

### 2.2 非目标（明确不做 + 原因）

- **配置表达式 / `!!js` 求值**：D9。内核只接受静态值；YAML 层识别 `!!js` 并按解析错误报（L8 的处置）。环境值走宿主注入，服务值走 `inject` / `intercept`，条件装载走 profile 组合。
- **CLI / `--dump-config`**：D14。M2 不提供任何命令行入口，验收全走库内测试。
- **文件监听 / HMR / timer / logger-console**：M3（H1–H3、T1、T2、O1）。M2 只给 `Include::refresh()` 这个外部触发点。
- **动态插件运行时**：可选 A（L10 的动态部分、WIT、wasmtime）。
- **插件分发与安装**：可选 B。
- **dsh 产品层**（agent / session / preset / profile / Host Ports / 协议 facade）：roadmap §8、D14。
- **`cordis-sdk`**：M3。
- **`exit` 事件 / 进程信号**：Node 宿主能力，不适用；加载器只暴露 `Loader::tasks()` 与 `await()` 这类库内可观察面。
- **strict schema 开关**：不引入（S19 的口径：strict 只在 intersect / transform 内部与 resolve 入口参数上出现）。

## 3 AC 覆盖表（方案级）

| AC | 来源 | 判定方式 | 落点 |
| --- | --- | --- | --- |
| AC1 13 条工作项逐条有落点，且指得到 parity 条目号与参照用例 | 本卡验收第 2 条 | §2.1 表逐行核对 | §2.1 |
| AC2 模块 / 数据 / 接口 / 流程 / 部署与接线 / 观测 / 回滚写全，工程师能照做 | 本卡验收第 1 条 | §5–§10 各章齐备；每条接口有形状，每条流程有失败路径 | §5–§10 |
| AC3 两处 CTO 约定各给接口、代价、退出条件 | 本卡验收第 3 条 | §1.3 两条各三节齐全；退出条件可判定 | §1.3 |
| AC4 至少给「维持现状 / 最小改动」对照 | 本卡验收第 4 条 | §1.1 四行对照，含不做会怎样 | §1.1 |
| AC5 四处要同步的文档都给出改法 | 本卡验收第 5 条 | 附录 B 逐条给替换后的文字 | 附录 B |
| AC6 不写排期与人日；不写实现代码 | 本卡验收第 6、7 条 | 全文自查：只有顺序、依赖、前置条件；接口是签名与语义，不是函数体 | 全文 |
| AC7 账本起头版落进 `docs/`，写清「施工时补齐」口径 | issue 工作项 13 | 附录 A 给落点、列结构、口径与待补四条 | 附录 A、§11.3 |
| AC8 每条工作项有可指认的参照用例 | 本卡验收第 2 条 | §2.1 用例列 + §10.1 用例表（T-* / S-CFG-* / S-LD-*） | §10.1 |
| AC9 边界不含 M3 / 可选 A / 分发 / dsh 产品层 | D9 / D14 / roadmap §8 | §2.2 逐条列明不做项 | §2.2 |
| AC10 方案不改 M1 已定契约（单线程、Context 不可变、event 名） | D2 / K1 / K9 | §5.3、§6.2、§7.2：新增都是加性的；唯一例外是 entry 节点上的可变覆盖板（`ScopeCell`），写清范围与代价 | §5.3、§6.2 |

## 4 现状与改动点

**现状（`main` @ `f963419`）**：workspace 两个成员 `crates/cordis-core`（12 个模块）与 `crates/cordis-runtime`（3 个模块 + `lib.rs`）。`Config` trait 只有 `validate(&Value) / to_raw()`（`crates/cordis-core/src/config.rs`，注释已写明「schema / volatile 是 M2」）；`Fiber::update` 在本轮就解析并校验（`fiber.rs` 的 update：internal/config waterfall → 校验 → internal/commit → internal/update → 落字段）；`Context` 的 `scope` / `intercept` 是**不可变覆盖链**（写时复制，Node 里存 `Rc<ScopeOverlay>` / `Rc<InterceptOverlay>`），没有「按 entry 换覆盖表」的接缝；`Label` 的铸造只有 `isolate(name, None)` 与根标签分配两处入口；`internal/listener` 只有派发点。仓库里**没有** schema、loader、YAML、fs 注入的任何代码。

**改动点（按 crate）**

| 位置 | 改什么 | 性质 |
| --- | --- | --- |
| `cordis-core/src/schema/` | 新增模块：`SchemaNode` / `SchemaMeta` / `resolve` / `simplify` / `ValidationError` / `Volatile<T>` / `VolatileHandle` / `ConfigPath`；re-export `cordis_core_macros::Config` 与 `ConfigOps`（类型擦除接缝，定义在 `config.rs`，见 §5.4） | 新增 |
| `cordis-core/src/config.rs` | `Config` trait 扩 `schema()` / `simplify()` / `volatile_refs()`（**都有默认实现**，M1 的 `Value` 与手写 impl 不改也能编）；新增 `ConfigOps`（类型擦除接缝：`schema` / `resolve` / `export` / `simplify` / `volatile_refs`；**放这里而不是 `schema/`**：`ConfigOps` 委托 `Config` trait，而 `schema` 模块不反向依赖 `Config`（单层依赖），由 `schema` 模块 re-export） | 加性改 |
| `cordis-core/src/fiber.rs` | 两段式：raw 保留、未激活 fiber 的 `update` 只落 raw（惰性）、激活时解析、`resolve_config` 纯函数、`config_effective` 是有效值的可序列化形状（volatile 字段落快照值，引用由 `ConfigOps::volatile_refs` 枚举）、发布点唯一；fiber 创建时构造 `ConfigOps` | 语义改（K10） |
| `cordis-core/src/context.rs` | 上下文注解（`ContextKey<T>`）+ entry 节点的可变覆盖板（`ScopeCell`）+ `mint_label()` | 新增 |
| `cordis-core/src/error.rs` | `ErrorCode` 新增 loader 族错误码（§7.3）；`ConfigError` 兼容保留 | 加性 |
| `cordis-core-macros/` | 新 crate：`#[derive(Config)]` | 新增 |
| `cordis-loader/` | 新 crate：`Loader`（服务/插件）、`EntryOptions` / `Entry` / `EntryGroup` / `EntryTree`、`diff`、`patch`、`journal`、`include`、`yaml`、`value`、`resolve`、`fs`、`observer` | 新增 |
| `cordis-runtime/src/` | 新增 `StdFileStore`（唯一碰 `std::fs` 的地方，feature `std-fs` 默认开）与接线辅助 | 新增 |
| `crates/*/tests/` | 新增 M2 行为用例（§10.1）；M1 用例不改断言（A-4：已静态核对 `crates/cordis-core/tests/*.rs` 没有对 pending fiber 断言「立即校验失败」的用例） | 新增 |
| `docs/` | 本方案、账本、roadmap §4、technical-design §6、AGENTS §3/§4、契约 API-15/16/7（附录 B） | 文档同步 |
| `wiki/` | `modules/loader-config.md` 改写（现在第一行写着「代码未落地」）、`concepts/capabilities-parity.md` 补 M2 状态、`decisions.md` 加一条 M2 落地记录（AGENTS §5 要求） | 文档同步 |

**不改的**：`cordis-core` 不依赖执行器 / tokio / fs / HTTP（B1：`cargo tree -p cordis-core -e normal` 只应出现 `futures-util` / `serde_json` / `serde` / `cordis-core-macros` 与传递的 `syn/quote/proc-macro2`）；fiber 六态与 effect / 事件语义不变；事件名不变（五个 `loader/*` 是新增，不是改名）。

## 5 总体设计

### 5.1 组件与依赖

```
宿主（应用 / 外壳）
  │ 注入 FileStore / PluginResolver；构造 Runtime
  ▼
cordis-runtime      Runtime / RuntimeHandle / RuntimeConfig（M1）＋ StdFileStore（M2，唯一 std::fs）
  │ 依赖
  ▼
cordis-loader       Loader(service/plugin) · EntryTree/Entry/EntryGroup · Include · patch/journal · yaml/value
                    · resolve(PluginResolver) · fs(FileStore 接口) · observer
  │ 依赖（解析 schema、两段式配置、事件）
  ▼
cordis-core         schema（SchemaNode / resolve / simplify / ValidationError / Volatile）· Config · Fiber · Context/ScopeCell · Event
  ▲
cordis-core-macros  #[derive(Config)]（proc-macro，core re-export）
```

**依赖方向（可检查）**：`core-macros` 无运行时依赖；`core → core-macros`；`loader → core`；`runtime → loader → core`。三条 CI 断言写进 §9.1：`cargo tree -p cordis-core -e normal`（无 tokio / HTTP / fs）、`cargo tree -p cordis-loader -e normal`（**无 tokio、无 fs crate**；`std` 不算）、`cargo tree -p cordis-core-macros -e normal`（只有 syn / quote / proc-macro2）。

### 5.2 crate 边界（每条都能检查）

| 边界 | 内容 | 怎么验 |
| --- | --- | --- |
| 内核不认宿主能力 | `cordis-core` 不出现 `std::fs` / `std::process` / 网络；不认 Storage / LLM / Clock 之类概念（不变式 6） | `cargo tree`（§9.1）+ 代码评审；`grep -r 'std::fs' crates/cordis-core` 为空 |
| loader 不碰 fs | `cordis-loader` 只经 `FileStore`；测试只装 `MemoryFileStore` | `grep -r 'std::fs' crates/cordis-loader/src` 为空；`StdFileStore` 只在 `cordis-runtime` |
| loader 不认插件类型 | loader 与插件之间只有 `PluginFactory` / `PluginResolver`；不 import 任何具体插件 crate | `cargo tree -p cordis-loader` 的依赖里没有 plugins/* |
| 宏 crate 只有编译期 | `cordis-core-macros` 不出现在任何运行时的 `Cargo.toml` 的 `[dependencies]` 之外的传递树里；生成代码只引用 `::cordis_core::` | `cargo tree -p cordis-core-macros -e normal` |
| 插件作者不依赖 loader | `cordis-core` 的公开面（schema / Config / Fiber / Context）就能写插件；loader 是宿主侧装配工具 | 代码评审 + 一个「只用 core 写插件并激活」的用例（M1 的 hello 示例即此形态，不改） |

### 5.3 线程模型与作用域模型（不变式 1 的收口）

- **单线程不变**（D2）：`Loader` / `EntryTree` / `ScopeCell` / `Volatile` 全部 `!Send`（`Rc` + `RefCell`），与外层 Runtime 同一线程；文件 I/O 是同步 trait，宿主决定在环上同步做还是包成 future。
- **Context 不可变性的唯一例外**：`ScopeCell`（§6.2）。祖先的覆盖链仍不可变（K1 的「绝不改父」不变）；可变的东西只有三样、全落在**某个 entry 自己的那一个节点**上、且整表替换（不是逐项累加）：isolate 覆盖表、intercept 覆盖表、以及该节点的父指针（`replace_parent`，只在 entry 换组时用）。供 `loader/patch-context` 使用 —— 对齐 dsh 里「换 entry ctx 原型上的表与原型」这一步，但把它收成一个显式的、可枚举的接缝。
- **entry 的 ctx 身份稳定**：entry 的 `Context` 在 entry 生命周期内不重建（`Rc` 句柄不变；fiber 的父节点仍指向 entry 的 ctx 节点），所以 `loader/patch-context` 不需要重新装配已存在的 fiber 的上下文；换组时改的是 entry ctx 的父指针，下游全部跟着看见。

### 5.4 类型擦除接缝：`ConfigOps`

M1 已经有 `ConfigBuilder` / `ConfigExporter` 两个类型擦除函数（`fiber.rs`）。M2 把它们收成一份 `ConfigOps`（`Rc<ConfigOps>`，在 `spawn_plugin` 时由 `P::Config` 构造），fiber 与 loader 都只经它做 schema 驱动的操作：

| 操作 | 签名（按实现） | 谁用 |
| --- | --- | --- |
| `schema()` | `fn schema(&self) -> &SchemaNode`（每实例 `OnceCell` 缓存，首次访问时由 `C::schema` 构造） | loader 的 diff / 回写 / 追溯 |
| `resolve(raw, opts)` | `fn resolve(&self, raw: &Value, options: &ResolveOptions) -> Result<Rc<dyn Any>, ValidationError>`（经 `C::validate` 得类型化配置；`options` 只经 `resolve_resolved` 进 schema 侧指纹，`C::validate` 不带选项，D-M2-03） | fiber 激活与更新；loader 的纯候选解析 |
| `export(typed)` | `fn export(&self, typed: &Rc<dyn Any>) -> Value`（`C::to_raw`） | `config_effective`、回写 |
| `simplify(typed)` | `fn simplify(&self, typed: &Rc<dyn Any>) -> Value`（`C::simplify`） | L12 回写 |
| `volatile_refs(typed)` | `fn volatile_refs(&self, typed: &Rc<dyn Any>) -> Vec<(ConfigPath, VolatileHandle)>`（`C::volatile_refs`） | K11 引用提交、T-LV 的按路径比较 |

`ConfigOps` 定义在 `cordis-core/src/config.rs`（`cordis_core::ConfigOps` 与 `cordis_core::schema::ConfigOps` 两处可用）：它委托 `Config` trait 的五个方法，而 `schema` 模块不反向依赖 `Config`（单层依赖），所以不放 `schema/`、只由 `schema` re-export；`ConfigOps::new::<C>()` 在 `spawn_plugin` 时构造一次、由 fiber 持有（`Fiber::config_ops()` 可读）。类型擦除后的类型化配置是 `Rc<dyn Any>`（`ResolvedConfig::typed_any()` 给句柄）。

**为什么不让 loader 直接拿着 `P::Config`**：loader 不认识插件类型（边界 3），fiber 的配置也是类型擦除存的（M1 的 `Rc<dyn Any>`）。这份接缝是 M2 唯一能同时满足「schema 驱动」与「类型擦除」的接口，代价是配置类型要多实现 `Schema`（derive 生成）与 `Serialize / Deserialize`。

## 6 数据模型

### 6.1 schema：描述数据 + 解析器

**`SchemaNode`（`cordis_core::schema`）**：把 dsh 的 `Schema` 对象图落成 Rust 的**数据**（不是 trait object），derive、校验、diff、simplify 共用同一份数据。

| 变体 | 对应 dsh | 说明 |
| --- | --- | --- |
| `Any` | `any` | 原样返回 |
| `Never` | `never` | 只接受 null（Rust 侧对应「不允许任何值」） |
| `Const(Value)` | `const` | 深比较相等才通过 |
| `String` / `Number` / `Boolean` | 同名 | 基础校验 + 元数据约束（min/max/step/pattern） |
| `Object(Map<String, SchemaNode>)` | `object(dict)` | 非 strict 时把未声明键并回（S5） |
| `Dict { inner, key }` | `dict(inner, sKey)` | key 也过一遍校验（S6） |
| `Array(Box<SchemaNode>)` / `Tuple(Vec<SchemaNode>)` | 同名 | tuple 多出来的元素保留（S5） |
| `Union(Vec<SchemaNode>)` / `Intersect(Vec<SchemaNode>)` | 同名 | 按序试 / 逐支 strict（S7、S8） |
| `Transform { inner, callback, preserve }` | `transform` | 回调是 `Rc<dyn Fn(&Value) -> Result<Value, ValidationError>>`；不在配置里可序列化，故不参与写回 |
| `Lazy { build: Rc<dyn Fn() -> SchemaNode>, cell: OnceCell<Rc<SchemaNode>> }` | `lazy` | 延迟构造 + 记忆化（S12） |

**保留的元数据（`SchemaMeta`，S16 的答案）**：`default: Option<Value>`、`required: bool`、`volatile: bool`、`loose: bool`、`min / max / step`、`pattern: Option<String>`、`description / link / comment`、`hidden: bool`、`deprecated: bool`、`experimental: bool`、`role: Option<String>`。**不做**：`i18n`（D14 无 UI）、`collapse`（表单 UI）、`extra`（任意扩展无消费者）、`badges`（用 deprecated / experimental 两个布尔够用）。加字段不改结构，后补不破坏 api。

**不做（S14 的答案）**：`date / regExp / arrayBuffer / bitset / natural / percent / function / is`。理由：这些在 dsh 里是「JS 值形态 / 表单角色」的糖，Rust 侧的类型系统 + serde 已经覆盖「解析成什么类型」；配置值只来自 YAML / JSON 数据，没有 JS 函数与类实例；需要这些语义的插件自己用 `Transform` 或手写 `Schema`（§7.4 D-M2-08）。

**`Schema::extend` 不支持（S15 的答案）**：Rust 没有全局 `type: string` 分派表，运行时注册自定义类型会引入全局可变状态。自定义类型走 `impl Schema for MyType`（编译期），比运行期注册表更强。

**开关交互矩阵（S17）**

| loose | autofix | 属性 / 节点解析失败时 | 备注 |
| --- | --- | --- | --- |
| 关 | 关 | 抛 `ValidationError`（带路径） | candidate 整体失败：更新不落字段（K10 的「候选失败不污染 running 值」），激活 → `Failed` |
| 关 | 开 | **属性**：删该键、用默认值顶上（volatile 字段顶的是**新引用**，S4）；**节点**：抛 | 只对 object / array 的元素生效（`property()` 的位置） |
| 开 | 关 | 该节点返回它的默认值（不抛），父层继续 | `loose` 是节点级开关 |
| 开 | 开 | 先走 autofix 的属性路径；autofix 兜不住的错由 loose 顶默认值；volatile 内层 loose 兜底后**仍包成引用** | 顺序：先属性级 autofix，再节点级 loose |

补充两条固定的交互（写进账本 S17 行）：`required` 命中「输入为空」时**先于**默认值抛 `missing required value`（默认值不救）；默认值与 simplify 的交互是「等于默认的字段不落盘」（S10）。

**`strict` 的触发面（S19）**：`ResolveOptions.strict` 默认 `false`（保留未知字段）；`Intersect` 的每一支强制 `true`（dsh 行为）；`Transform` 的 `inner` 强制 `true`；`Dict` 的 `strict` 只决定「非法键跳过还是抛」（S6）；`Tuple` 的 `strict` 决定「多余元素是否保留」（S5）。**没有 schema 级 strict 开关，也没有`strict()` 构造器**。

**错误文案（S13 的口径）**：消息主体保持 dsh 的英文原文（`expected string but got …`、`missing required value`、`expected <A|B> but got …`、`missing required value` 等），不翻译 —— 账本按同一句话逐条对照，翻译会失去对账能力；路径前缀由 `ValidationError` 的 `Display` 统一加（`$.` / `[i]` / `[<key>]`）。**与 JS 的已知差异**：值的打印用 `serde_json::to_string`，数字 / 字符串转义与 JS `JSON.stringify` 在极端情况下不同（如 `1.0` vs `1`、某些 Unicode 转义）；这条差异记进账本 S13，不追求字节一致。

### 6.2 解析结果、volatile 引用与两段式

| 数据 | 形状 | 说明 |
| --- | --- | --- |
| `ConfigPath` | `Vec<PathSeg>`；`PathSeg = Key(String) \| Index(usize)` | volatile 路径、diff 路径、来自 `loader/volatile-update` 的 paths |
| `ResolveOptions` | `{ path: ConfigPath, loose: bool, autofix: bool, strict: bool }` | 对应 dsh 的 `Options`；`ignore` 回调不进 M2（无消费者） |
| `ValidationError` | `{ issues: Vec<Issue{ message, path }> }`；`Display` 打 `invalid config:` 列表 | 对应 S2；与 `EntryValidationError` 两套形状（S18，见 §7.3） |
| `Volatile<T>` | `{ slot: Rc<RefCell<Rc<T>>> }`；`T: Clone + Serialize + DeserializeOwned + 'static` | 稳定引用：`get() -> Rc<T>` 给不可变快照；内容只能由内核经 `VolatileHandle::assign` 换；`Clone` 共享同一 slot |
| `VolatileHandle` | 类型擦除句柄：`path()` / `plain_value() -> Value` / `same_value(&self, other) -> bool` / `assign(&self, other)` | loader 只经它做提交与比较，不碰 `T` |
| `ResolvedConfig`（fiber 内部） | `{ typed: Rc<dyn Any>, ordinary: Value, refs: Vec<(ConfigPath, VolatileHandle)>, effective_raw: Value }` | `ordinary` 是「volatile 路径换成固定哨兵」的有效值指纹，用来判「普通有效值是否变了」（K11 的 `deepEqual(effective, candidate)`） |

**解析（`schema::resolve`）的判定顺序**（对齐 dsh `Schema.resolve`）：

1. **volatile 路径校验（首次进入）**：`validate_volatile_schema(schema, path, blocked)` —— `volatile` 只能出现在**固定对象路径**上；祖先为 volatile、union / tuple 成员、数组内（`*`）、字典值（`*`）、字典键（`<key>`）下都不许再出现 volatile（S11）。违规抛 `ValidationError`（文案 `volatile fields require a fixed object path without an enclosing volatile field`）。
2. **volatile 包装**：剥掉 volatile 标志解析内层，成功后把值包成 `Volatile` 引用；包不上（值不是可快照的数据）按 `ValidationError` 报（S11）。
3. **输入为空（null）**：`required` 抛 `missing required value`；否则取默认值（`Intersect` 自身没默认值时沿 `list[0]` 找）；都没有就原样返回 null（S1）。
4. **按类型解析**：见 S5–S9（object 并回未知键、dict 键校验、tuple 保留多余元素、union 按序试、intersect strict 逐支、transform 双输出）。
5. **loose 兜底**：解析器抛错且本节点 `loose` → 返回默认值（S3）。

**两段式（K10）**：fiber 存 `raw`（原始输入，来自 entry 的 `options.config`）与 `effective`（最近一次激活或保留实例的更新实际用的解析结果）。解析在**激活时**做（此刻 inject 就绪）；未激活 fiber 上的 `update` 只落 raw、不解析。`Fiber::resolve_config(candidate)` 是纯函数：走 `internal/config` waterfall → 解析 → 返回 `ResolvedConfig`，**不发布、不换 raw、不提交 volatile 引用**。发布点只有两个：激活成功、更新成功且落到「重挂」分支。

### 6.3 Entry 选项与 entry 树

**`EntryOptions`**（字段与 dsh 的 `EntryOptions` 一一对应，全部可缺省；未知字段原样保留）：

| 字段 | 类型 | 约束（L1 的 `validate_options`） |
| --- | --- | --- |
| `id` | `Option<String>` | 字符串；显式 id 可含分隔符 `:`（P11）；缺省由 `ensure_id` 分配（8 位十六进制、树内唯一） |
| `name` | `String` | **必填**字符串 |
| `config` | `ConfigValue`（§6.7） | 插件配置原文；`group: true` 时必须是数组（组员的 entry 列表） |
| `group` | `bool` | 布尔；`true` 时 `config` 必填且为数组 |
| `disabled` | `bool` | **只认布尔**；`!!js` 在 YAML 层就报错（D9 / L8），不进到选项层 |
| `inject` | `InjectSpec = Array(Vec<String>) \| Map<ServiceName, Value>` | 数组或对象；数组元素必须是字符串 |
| `isolate` | `Map<ServiceName, IsolateLabel>` | `true`（entry 私有 realm）或字符串（共享 label） |
| `intercept` | `Map<ServiceName, Value>` | 对象 |
| `extra` | `Map<String, ConfigValue>`（保序） | 未知字段原样保留，写回时按 key 字典序排在 `id` / `name` 之后、`config` 之前（对应 dsh `sortKeys`） |

**`validate_options(deep)`**：返回 `Vec<Issue>`（不是抛错）；`deep` 时递归校验 `group: true` 的子条目（路径前缀 `config, <i>`）。**校验必须先于任何树变更**（失败无副作用）；组创建失败时先反注册已建的 entry 再抛（L1 / L2 的边界）。

**树与节点的数据**

| 结构 | 形状 | 说明 |
| --- | --- | --- |
| `EntryTree` | `{ ctx: Context, root: EntryGroup, store: Map<id, Rc<Entry>>, sep: ':' }` | `resolve(id)` 按 `:` 切分走嵌套子树；`entries()` 递归枚举含子树；`commit(EntryChange)` 由子类实现（根树 = 空实现，对齐 L11 边界） |
| `EntryGroup` | `{ ctx, tree, data: Vec<EntryOptions> }` | `create / remove / unlink / update / stop`；`create` 的校验失败走 `_reject`（先反注册再 dispose 再发 `loader/partial-dispose`） |
| `Entry` | `{ loader, ctx, fiber: Option<Fiber>, options, parent, subgroup, subtree, module, init_task }` | `disabled` 沿父链向上判定（group 自身恒 `false`）；`id` = 父树路径 + `sep` + 局部 id；`update(options, create, force)` 是 L3 的唯一入口 |
| `EntryChange` | `{ id, group, from: Option<EntryGroup>, options: Option<EntryOptions>, legacy: Option<EntryOptions> }` | 只在树侧变更时同步上报；**文件驱动的组内对账不产报告**（L2 边界）；跨树移动报两次（源树 remove + 目标树 create，U1） |

**跨树移动（U1）的顺序**：`members(entry)` 收集同组同树成员 → 查目标树 `store` 是否已占这些 id（占用**直接抛错，两棵树都不变**）→ 源树 `unlink` → 目标树 `splice` → 成员的 `store` 登记与 `subgroup.tree` 一起转移 → 等 entry.update 的返回。

**`label` 与 realm（L4）**：`LocalRealm`（suffix `#<entry id>`，entry 私有）、`GlobalRealm`（suffix `@<label>`，跨 entry 共享，按「还有没有其他 entry 引用」回收）。两者都靠 `ScopeCell` 写入 entry 节点；`label` 的铸造走 `Context::mint_label()`（新增 API，§7.1）。`loader/patch-context` 里做「生成新 isolate 表 → 算实现差异 → 换表 → next() → 搬运实现 → notify → 清不再需要的 delimiter」这六步（L4 的 dsh 行为）；M2 的实现等价物是「按 (旧 label, 新 label) 对每次服务实现做一次搬运判定」，delimiter 用一个 per-entry 的版本号代数替代（同一个名字的实现只有在「同一代」才搬运）。

### 6.4 Entry 状态与错误（L11 的观察面）

| 枚举 | 值 | 判定 |
| --- | --- | --- |
| `EntryPhase` | `Disabled` / `Mounting` / `Pending` / `Active` / `Failed` | `Disabled`：自身或父链 `disabled`（group 自身恒不 disabled，但父链 disabled 让子项不启动）；`Mounting`：import / init 在飞（`init_task` 非空）；`Pending`：fiber 在 `Pending`（缺依赖）；`Active`：fiber `Active`；`Failed`：import 失败、options 校验失败、配置校验失败、激活失败之一 |
| `EntrySnapshot` | `{ id, name, group, phase, error: Option<String>, source: Option<SourceLocation>, fiber: Option<FiberState> }` | `Loader::snapshot()` 的只读快照；`error` 是最后一次失败的原因（不抹掉旧值，直到成功） |

**错误三类**（观测面里都要能看见，且都能指到源位置）：import（`ModuleNotFound`，报在 `name`）、options 校验（`EntryValidationError`，报路径 + 位置）、配置校验（`ValidationError` 经 `trace_validation` 改写成 `invalid config:` + 位置）。

### 6.5 Patch 的索引与结果

| 结构 | 形状 | 说明 |
| --- | --- | --- |
| `PatchOptions` | `{ id: Option<String>, insert: Option<Vec<EntryOptions>>, name: Option<String>, config, group, disabled, inject, intercept, isolate, extra }` | 与 entry 选项同名同义；`insert` 是「插入若干条目」 |
| `EntryOwner` | `File \| Patch{index} \| Embedded{index, key: insert\|config}` | 一个条目（或某个 key）来自文件、来自某个 patch 的覆盖、还是来自 patch 里的 `insert` / `config` 内嵌 |
| `PatchIndex` | `{ owners: Map<id, Owner>, keys: Map<id, Map<key, patchIndex>> }` | `entry(id)` / `key(id, key)` / `file_owned(id, key)` |
| `PatchResult` | `{ data: Vec<EntryOptions>, index: PatchIndex }` | **组合算法的唯一产出**（L13 要带的就是它） |
| `Warn` | `Rc<dyn Fn(&str, &[&str])>`（结构化参数：message + 字段） | 默认空实现；include 接 `logger("loader").warn` |

**`apply_patches(data, patches, warn) -> PatchResult`**：克隆 data（保共享，§6.7）→ `mount(data, File)` → 逐 patch（顺序敏感）：
- `insert`：给了 `id` 但目标不存在 → 告警跳过；目标是 non-group → 告警跳过；否则把 `insert` 克隆后追加到目标组的 `config`（或根列表），**并立即 `mount(clone, Embedded{index, insert})`** —— 同一 patch 列表的后续项可寻址它（「边插入边索引」）；id 覆盖时把旧的 key 归属清掉（earlier overrides 是给被替换掉的那条条目的）。
- 非 `insert`：缺 `id` → 告警跳过；目标缺失 → 告警跳过；给了 `name` 且与目标不符 → 告警跳过（L7 的「不匹配告警跳过」）；替换 group 的 `config` 前先 `unmount` 旧子项（被替换掉的组子条目不再能被后续 patch 命中）；写回每个覆盖键并记 owner；`config` 覆盖后给新条目 `ensure_ids`（id 落在 patch 自身）→ 克隆 → `mount(Embedded{index, config})`。

**`route_journal`**：把 journal 的记录按 owner 分流到 `data` 与 `patches`（两者都就地改），返回「是否改了 patch」。改完要重新 `apply_patches` 重建索引（条目的新增 / 移动 / 删除会改后面记录的 owner）。

**`apply_entry_patches`**（L13 的算法部分）：**就是 `apply_patches` 的一个再导出**，不写第二份实现；带同一个 `PatchResult`。M3 的「不启动树输出生效配置」直接调它，因此「dump 与 mount 漂移」在结构上不可能。

### 6.6 文件访问与模块解析

**`FileStore`**（§1.3.2 的接口）：`read` / `write(expected: Option<&str>)`；`FileError` 是 `{ NotFound, PermissionDenied, Other(String) }`（枚举 + 一段宿主可读的原因，不暴露 `std::io::Error` 的形态）；`WriteOutcome = Written \| Stale`。默认实现 `cordis_runtime::StdFileStore`：同目录临时文件 + `rename` + 有限重试（Windows 上 `EACCES/EPERM/EBUSY` 的瞬态失败），`expected` 在 rename 前复核 —— 与 dsh 的 `_writeText` / `StaleWriteError` 同一策略。测试用 `MemoryFileStore`（可配置「下一次写失败 / 内容被外部改 / 只读」）。

**`PluginResolver`**（L10 静态部分）：

| 概念 | 形状 | 说明 |
| --- | --- | --- |
| `ScopeKey` | `{ root: PathBuf }`（由 config 的 base 目录向上找项目标记决定） | 项目 scope 的键；**缓存键**。标记由宿主给（默认：最近祖先里的 `.cordis/` 或 `cordis.toml`）；M2 不做 Node 的 `.cordis/resolve.mjs` 生成与 rename 重试（那是 Node 解析器的落地方式，不是语义） |
| `PluginId` / `PluginFactory` | 对象安全的工厂：`PluginFactory::spawn(&Context, Value) -> Result<Fiber, CordisError>`（`plugin_factory(|| P)` 适配任意 `Plugin`） | 静态注册的插件产物（Tier 1）；M2 不引入动态后端。`Plugin` 是 `Sized` 的（`apply(self: Rc<Self>, ..)`、关联 `Config`），`Rc<dyn Plugin>` 写不出来，于是把「造实例 + 校验配置 + `ctx.plugin`」压成一个对象安全方法；代价：拿不到 `Rc<dyn Plugin>` 本体、配置统一以 `Value` 进门（2026-12-18 按契约 API-22 改准） |
| `PluginResolver` trait | `scope_of(base: &Path) -> ScopeKey`；`resolve(scope: &ScopeKey, name: &str) -> Result<Rc<dyn PluginFactory>, ResolveError>` | 宿主注入（`base` 是配置文件路径，即 base_url 的文件系统形态；全仓不引入 `BaseLocation` / URL 类型，2026-12-18 按契约 API-22 改准）；`StaticResolver` 提供注册表实现 + 按 scope 缓存的解析结果（失败不缓存，可重试） |
| `ResolveError` | `ModuleNotFound { name }` / `Other(String)` | `ModuleNotFound` 报在 `name` 位置（§8.8） |

**`EntryTree::import(name)` 的优先级**（L10）：`cordis:` 前缀 → loader 的 builtins（M2 预置 `cordis:group` / `cordis:include`，其余报 `ModuleNotFound`）→ 相对路径（`./`、`../`，以 `base_url` 解析成绝对路径后交给宿主解析器）→ 宿主解析器按 name 解析。**只有「这个 name 本身找不到」才包成 `ModuleNotFound`**（插件内部缺依赖不误报成 entry 的 name 找不到；Rust 侧表现为 `ResolveError` 的归属判定）。

### 6.7 配置值、源码位置与 YAML

**`ConfigValue`（`cordis_loader::value`）**：与 JSON 同构的配置值，但**节点可共享**（`Rc`）：

```
ConfigValue = Null | Bool | Int | Float | Str(Rc<str>) | Array(Rc<Vec<ConfigValue>>) | Object(Rc<IndexMap<String, ConfigValue>>)
```

- **为什么不用 `serde_json::Value` 一个类型通吃**：L8 的两条写回路径策略不同 —— `stringify_entries` 永远不输出 alias（重复结构写全），`Include::dump` 要保留 alias 输出。dsh 靠 JS 对象身份（`structuredClone` 保共享）做到；Rust 侧只有保留共享节点才能做到，纯 `Value` 会把 alias 展开成两份、写回时再也认不出来。
- **边界**：`ConfigValue` 只活在 loader 的文件模型（解析 / patch / journal / 写回）里；交给插件与 schema 的地方显式转成 `serde_json::Value`（`to_json()`）；整数 / 浮点分开存（`Int(i64) / Float(f64)`），避免 `1` 与 `1.0` 在往返中互相改变（JS 只有一个 number；这是有意的差异，写进账本）。
- **未知字段保留**（S5）在 `Object` 上是「键不在 schema 里就原样并回」，顺序：schema 声明的键在前，未声明键按输入序。

**`SourceLocation`**：`{ filename, line: u32, column: u32 }`，**1 基**，列按 **UTF-16 code units** 计（对齐 dsh 的列号口径；Rust 侧实现时按 `char` 累加 `len_utf16()`）。`Locate = Fn(&[PathSeg]) -> Option<SourceLocation>` 把「选项路径」映射到源位置；`format_location` 打 `file:line:column`（L8 / L1 的 `formatIssue` / `formatIssues` 形状保留）。

**YAML 层的职责**（L8）：用 YAML 1.2 core 的解析器 + **节点位置**与**事件**（tag / anchor / alias）；`.json` 与 `.yaml/.yml` 走**同一条解析**（JSON 是 YAML 1.2 的子集，位置与标签口径统一）。`parse_entry_yaml` 的失败判定沿用 dsh 的顺序：**第一条 error / warning / 未解析 alias** 即抛（未知 tag 在解析器里只是 warning，这里当致命错误 —— dsh 的边界）；空文档返回「空」。`!!js`（`tag:yaml.org,2002:js`）是**认识的 tag**，M2 不产生表达式节点：直接抛「配置表达式不支持（D9）+ 源位置」，让用户先改配置（L8 / L9 的处置）。**未解析 alias**：`Unresolved alias: *x` 或 `Alias *x must follow its anchor`，带位置（U2）。

**两条写回路径（各自对齐，L8 的边界）**：

| 路径 | 谁用 | alias 策略 | 其它格式 |
| --- | --- | --- | --- |
| `stringify_entries` | entry 列表 / patch 片段（M3 的 dump 与工具链） | **不输出 alias**：重复结构写全（对应 `aliasDuplicateObjects:false`） | 单引号字符串、`lineWidth = 80`（可覆盖，`-1` 关闭折叠） |
| `Include::dump` | include 文件写回 | **保留共享**：同一 `Rc` 节点第二次出现时输出 `&anchor`/`*alias` | 单引号字符串；`lineWidth` 默认 80 |

两条路径共用同一个 serializer 骨架，**差别只有 alias 策略一个开关**（D-M2-19）；不要各写一份，否则「写回形状」会漂移。

## 7 接口契约

### 7.1 库 API（M2 新增 / 改版的接口）

#### 7.1.1 插件作者面（`cordis-core`）

| 编号 | 接口（最小签名，示意） | 语义 | 来源 | 最小里程碑 |
| --- | --- | --- | --- | --- |
| API-7（改） | `trait Config: Sized + Clone + 'static { fn schema() -> SchemaNode; fn validate(raw: &Value) -> Result<Self, ValidationError>; fn to_raw(&self) -> Value; fn simplify(&self) -> Value; fn volatile_refs(&self) -> Vec<(ConfigPath, VolatileHandle)> }` | 配置的 schema 与两段式入口。**五个方法都有默认实现**（`schema()` 缺省 `Any`、`simplify()` 缺省 = `simplify(&schema(), &to_raw())`、`volatile_refs()` 缺省空）⇒ M1 的 `impl Config for Value` 与手写 impl 不改也能编 | K10、K11、L12 | M1（最小）/ M2（schema） |
| API-18 | `schema::{SchemaNode, SchemaMeta, ResolveOptions, resolve, simplify, ValidationError, Issue, Volatile<T>, VolatileHandle, ConfigPath, ResolvedConfig}`；`pub use cordis_core_macros::Config`（derive） | schema 的数据模型、解析、简化、错误与引用类型；`#[derive(Config)]` 生成 `Schema` 与 `Config` 实现 | K10、K11、L1、L3、L12（S1–S12） | M2 |
| API-19 | `Fiber::resolve_config(&self, candidate: &Value) -> Result<ResolvedConfig, ValidationError>`（纯函数）、`Fiber::config_effective(&self) -> Option<Value>`（已存在，M1 里的 `config_effective`；M2 语义：**有效值的可序列化形状**，volatile 字段是当时快照的内容值；引用本身在 fiber 内部，由 `ConfigOps::volatile_refs` 枚举，比较不走它）、`Fiber::config_raw(&self) -> Value`（已存在）、`Fiber::config_ops(&self) -> Option<Rc<ConfigOps>>`（M2 新增；§5.4 的接缝）、`Fiber::update(config)`（M2 语义：未激活只落 raw） | 两段式：raw 保留 / 候选解析纯 / 发布点唯一 / 惰性解析；loader 靠 `resolve_config` 做 volatile 提交与 diff | K10 | M1（面）/ M2（两段式） |
| API-20 | `ContextKey<T>`、`ctx.annotate(key, value) -> Context`、`ctx.annotation(key) -> Option<Rc<T>>`；`ScopeCell`（`replace_isolate / replace_intercept / replace_parent`）、`ctx.with_scope_cell(cell) -> Context`、`Context::mint_label() -> Label` | entry 标记与 `base_url` 的承载（注解）；entry 节点上唯一可变的覆盖板与父指针（L4）；祖先覆盖链仍不可变；loader 铸造 realm label | K1、K2、K12、L4 | M2 |

说明（API-19 的语义，逐条对齐 K10 的落点）：

- `raw`：`config_raw()` 是原始输入（不求值不校验）；`internal/commit` 落它（落原始输入，不是 `internal/config` waterfall 的输出）。
- `candidate` 解析：`resolve_config` 走 `internal/config` waterfall、解析、校验；**纯**（不发布结果、不换 raw、不提交 volatile 引用）；失败时一个字段都不改。
- `effective`：`config_effective()` 是**最近一次激活实际用的值**（保留实例的更新不写它）；值是有效值的可序列化形状（`to_raw()` 导出），volatile 字段是当时快照的内容值；引用本身在 fiber 内部，由 `ConfigOps::volatile_refs` 枚举，比较不走它。
- 发布点：激活成功、更新成功且走「重挂」分支（`Retain` 分支不写 effective，**M1 的语义保留**；**这是对 dsh K10 的有意分歧**：上游 `fiber.ts` 的 publish 在 veto / 保留实例分支也发布 `_effectiveConfig`，本实现按 M1 语义不写，用例 `tests/events.rs` 的 `s_evt_06_internal_update_chain_continues_past_a_removed_hook` 钉着）。
- 惰性：`update` 在未激活 fiber 上只写 raw + `config_revision`（仍派发 `internal/commit`：观察者报错则整次更新失败、一个字段都不写；**不走** `internal/update` waterfall），解析推迟到激活（此刻 inject 就绪）；**这是对 M1 行为的改准**，理由与兼容性见 §11.1 A-4。
- 依赖替换后重解析：`loader/patch-context` 里先刷依赖（`check impl`）再 `update(config, no_save)`，于是新的 `internal/plugin` 注入与新的 provider 参与解析（P10 的语义）。

#### 7.1.2 装配面（`cordis-loader`）

| 编号 | 接口（最小签名，示意） | 语义 | 来源 | 最小里程碑 |
| --- | --- | --- | --- | --- |
| API-15（改准） | `Loader::entry_tree() -> &EntryTree`、`EntryTree::{create, update, remove}`、`EntryTree::{resolve, resolve_group, ensure_id, entries}`、`EntryGroup::{create, remove, update, stop}`、`Include::refresh() / flush() / stop()` | entry 树的宿主入口：**按 entry 的 id / 选项 / 位置操作**，不是「按插件对象装一个」（契约 v1.3 的 `handle.load_plugin(PluginSource, Value)` 与 entry 树模型不符，见 §11.3 U-3） | K7、L1、L2、L5、L6 | M2 |
| API-16（改准） | `Loader::snapshot() -> Vec<EntrySnapshot>`、`Loader::entry(id) -> Option<EntrySnapshot>`、`Loader::locate(fiber) -> Option<EntryId>`、`Loader::tasks() -> Vec<TaskHandle>`、`Loader::await_ready()`；变更观察用既有事件面 `ctx.on(loader::*) ` | 配置热重读的触发点是 `Include::refresh()`（拉取式）；entry 的初始化 / 状态 / 错误可查询；变更以五个事件通知（§7.2） | L3、L6、L11 | M2 |
| API-21 | `fs::FileStore`、`fs::WriteOutcome`、`fs::FileError`、`fs::MemoryFileStore` | 文件访问注入（§1.3.2）；loader 唯一碰文件的方式 | L6、L8（读）/ L12 | M2 |
| API-22 | `resolve::{PluginResolver, ScopeKey, PluginFactory, PluginId, ResolveError}`、`Loader::builtins()`（`cordis:group` / `cordis:include` 预置） | 模块解析与项目 scope（静态）；`cordis:` 内置名是数据契约 | L10（静态） | M2 |
| API-23 | `patch::{PatchOptions, PatchResult, PatchIndex, EntryOwner, apply_patches, route_journal, ensure_ids, ensure_insert_ids}` + `patch::apply_entry_patches`（`apply_patches` 的再导出） | patch 组合算法唯一一份实现；L13 的算法部分 | L7、L13 | M2 |

#### 7.1.3 宿主面（`cordis-runtime` 增补）

| 编号 | 接口（最小签名，示意） | 语义 | 来源 | 最小里程碑 |
| --- | --- | --- | --- | --- |
| API-24 | `cordis_runtime::StdFileStore`（`impl FileStore`，feature `std-fs` 默认开） | 默认文件实现（临时文件 + rename + 有限重试 + 原子比较并写）；**本仓库唯一直接调 `std::fs` 的库位置** | 不变式 6 | M2 |

**Loader 的构造形状**（依赖注入走插件值，不塞进配置 —— 配置必须能从文件来）：

- `LoaderPlugin { store: Rc<dyn FileStore>, resolver: Rc<dyn PluginResolver>, builtins: BuiltinMap }`，`type Config = LoaderOptions { base_url: Option<String> }`；`ctx.plugin(LoaderPlugin{..}, json!({"base_url": "..."}))` 后提供 `loader` 服务（`ServiceKey<Loader>`，名字 `loader`）。
- `loader` 服务带 `await` 拦截（L11）：`inject: { loader: { await: true } }` 的依赖方在「树里还有未完成的 import / 生命周期任务」时保持 `Pending`。M2 提供该 check（`Loader::tasks()` 非空即不就绪），拦截配置由依赖方在 `inject` 里声明 `{ "loader": { "await": true } }`，解析成 `LoaderIntercept { await: bool }`。
- `Group` / `Include` 作为 `cordis:group` / `cordis:include` 两个内置载体：`Group` 是 `EntryGroup` 的插件壳（init 时挂 stop disposer + `update(config)`，`internal/update` 上按新配置重排）；`Include` 是 `EntryTree` 的插件壳（持久化 + 文件树）。M3 的 `plugins/group`、`plugins/include` 只是同一实现的插件包形态（§11.3 U-2）。

### 7.2 事件（`loader/*` 五个，新增不是改名）

| 事件 | 形态 | 参数 | 派发范围 | M2 触发点 |
| --- | --- | --- | --- | --- |
| `loader/entry-init` | emit | `Entry` | 全上下文 | `Entry` 构造（entry 上下文建好、fiber 未建）→ isolate 插件在这里给 entry ctx 加自己的覆盖层 |
| `loader/patch-context` | waterfall | `(entry, next)` | 全上下文 | `Entry::_patch_context` 包住「换覆盖表 + 需要时 `fiber.update(config, no_save)`」 |
| `loader/partial-dispose` | emit | `(entry, legacy, active)` | 全上下文 | entry 被 `update` 重挂前（`active = true`）、`remove` / `_reject` 时（`active = false`） |
| `loader/config-update` | emit | 无 | 全上下文 | `Include::commit`（树侧变更进入文件 journal 前） |
| `loader/volatile-update` | emit | `paths: Vec<ConfigPath>` | **只投给所属 fiber**（`EventScope::Filtered`） | `Entry::_commit_volatile` 提交完所有引用之后，**一次** |

不实现：`exit`（Node 进程信号钩子，不适用）。`loader/entry-init` 的事件对象要能被监听者拿到 entry 的上下文（isolate 插件需要），因此 `Entry` 必须携带可读的 `ctx`；M2 不要求监听者能改 entry 的选项（改选项走 `EntryTree::update`）。

**`loader/volatile-update` 的三条硬规则**（K11）：① 所有引用先提交、再发一次事件（监听者读到的是新值）；② 值没变不通知（路径列表只含真的变了的 path）；③ 监听者抛错**不得**让这次 entry 更新失败（只 `warn`），因为值已经提交。

### 7.3 错误模型与错误码

`CordisError` 仍是统一错误（带稳定 `code`）。`ErrorCode` 加 5 个 loader 族码（`#[non_exhaustive]` 已开，加变体不破契约）：

| code | 触发 | 是否可继续运行 | 附加信息 |
| --- | --- | --- | --- |
| `loader.module_not_found` | entry 的 `name` 解析不到（含 `cordis:` 内置名缺失） | 是：该 entry 记 `Failed`，其余 entry 继续（T-RELOAD-02 的语义） | `specifier` + 源位置（报在 `name`） |
| `loader.entry_invalid` | entry 选项校验失败（`EntryValidationError`） | 是：**树不变**（校验先于变更） | `issues: Vec<Issue{message, path}>` + `Locate` 给的位置 |
| `loader.config_file` | 配置文件读 / 解析 / 形状失败（`ConfigFileError`：stage = read / parse / validate） | 是：保留上一份好树并 warn（读 / 解析失败）；写失败保留 journal | `stage`、`path`、`issues: Vec<{message, location}>` |
| `config.expression_unsupported` | YAML 里出现 `!!js`（D9） | 是：整份文件拒绝，保留上一份好树 | 源位置 + 「请改成静态值」 |
| `loader.persistence` | `flush()` 时 journal 非空（写失败 / 只读 / 缺文件 / Stale 重试后仍失败） | 是：journal 留在内存，下次触发再试 | `path`、`pending: usize`、原因 |

**两套校验形状并存（S18 的合并口径）**：

| | `ValidationError`（值校验） | `EntryValidationError`（选项校验） |
| --- | --- | --- |
| 谁产生 | `schema::resolve`（K10、L12 的回写也用它） | `validate_options`（L1） |
| 路径形态 | 值路径：`key` / `[i]` / `[<key>]`；`Display` 以 `$` 起头 | 选项路径：`PropertyKey` 序列；消息里以点分打印 |
| 位置 | 默认没有；`Entry::trace_validation` 加上 `file:line:col`（`invalid config:` 标题） | `formatIssues` + `Locate`（`invalid entry options` 标题） |
| 边界 | 配置**值**不合法（激活 / 更新失败） | 配置**行**的选项不合法（不改树） |

两者**不合并**：合并会让「树没改」与「fiber 配置没换」这两种失败分不开（L1 的「失败无副作用」需要前者，K10 的「候选失败不污染」需要后者）。

### 7.4 实现层决定（D-M2-xx，本方案已定，可再议）

| 编号 | 决定 | 代价 / 备选 |
| --- | --- | --- |
| D-M2-01 | schema 描述**数据化**（`SchemaNode`），derive 生成数据；resolve / diff / simplify 共用同一份数据 | 比 trait object 多一层间接；换来 derive 与手写并存、可打印可对账 |
| D-M2-02 | derive 只生成 `Schema` + `Config`；`Serialize / Deserialize` 由用户自己 `#[derive]`（serde 是 core 的依赖，但不是 derive 的隐藏生成） | 用户写两行 derive；换来宏不替用户选类型映射 |
| D-M2-03 | `Config` 的五个方法都有默认实现，M1 类型不改也能编；`Value` 的 `validate` 语义不变。缺省 `validate` 报「未实现」（trait 没有 `DeserializeOwned` 约束，通用校验写不出），真正的 `validate` / `to_raw` 由 `#[derive(Config)]`（`resolve` + serde）或手写 impl 给出（返工改准，账本 S25） | 默认实现让「忘写 schema」悄悄变成 `Any`；用 rustdoc 与 `#[deny(missing_docs)]` 提醒 + 用例覆盖 |
| D-M2-04 | volatile 用 `Volatile<T>` 类型（快照不可变）+ `VolatileHandle` 类型擦除句柄；重复包在类型层写不出，运行期由 schema 校验兜底 | 字段类型从 `X` 变 `Volatile<X>`；插件侧读值走 `get()` |
| D-M2-05 | 等值口径：volatile 内容按「序列化后的 JSON 值」比较；普通值按 `serde_json::Value` 深比较（对象键序无关、数组有序）；volatile 引用在「有效值比较」里一律视为相等（对齐 `deepEqual` 的 strict 语义） | JSON 比较对 Map 顺序不敏感；对 NaN / -0.0 等特殊数值按 serde_json 口径（与 JS 不同，记入账本） |
| D-M2-06 | `simplify` 用 `Option<Value>` 表达「不落盘」（`None`），**不用 null**：null 是合法配置值 | 写回层要区分「键不存在」与「键为 null」；换来不用哨兵值 |
| D-M2-07 | `Lazy` schema 用 `OnceCell` 记忆化；volatile 路径校验对 `Lazy` 只在内层已构造时深入（S12 的例外），首次解析时补一次校验 | 递归 schema 的校验时机偏晚一步；换来递归类型能构造 |
| D-M2-08 | schema 类型集与元数据取舍：**不做** `date/regExp/buffer/bitset/natural/percent/function/is`（S14）；**保留** default/required/volatile/loose/min/max/step/pattern/description/link/comment/hidden/deprecated/experimental/role（S16）；**不做** `i18n/collapse/extra/badges` | 少了一部分 JS 侧的糖；需要时用 `Transform` 或手写 `Schema` |
| D-M2-09 | 不支持 `Schema.extend`（S15）；自定义类型走 `impl Schema` | 没有运行期类型注册表；换来无全局可变状态、类型可检查 |
| D-M2-10 | strict 的触发面固定：`ResolveOptions.strict` 默认 false；`Intersect` / `Transform.inner` 强制 true（S19） | 与 dsh 的内部调用一致，不新增构造器 |
| D-M2-11 | 两套校验形状并存，不合并（§7.3） | 调用方要按「选项 vs 值」分两路；换来两类失败可区分 |
| D-M2-12 | `Fiber::update` 在**未激活** fiber 上只落 raw（惰性）；`resolve_config` 纯函数；发布点唯一 | 与 M1「update 立即校验」不同；兼容性见 §11.1 A-4 |
| D-M2-13 | 配置适配器 `ConfigOps` 在 `spawn_plugin` 时由 `P::Config` 构造（替掉 M1 的 `ConfigBuilder` / `ConfigExporter` 两个散函数） | 类型擦除只有一个入口；换掉的两个内部类型不属公开契约 |
| D-M2-14 | entry 的上下文标记走 `ContextKey<T>` 注解（`ENTRY`、`BASE_URL`）；不改 `Context` 的不可变模型 | 注解表是每个节点一份小 map；换来 loader 不需要「类 Proxy」的隐式属性 |
| D-M2-15 | `ScopeCell` 只挂在 entry 那一个节点上，整表替换；父链与祖先覆盖链仍不可变；查找顺序「本节点不可变覆盖 → 本节点 cell → 父节点」 | 这是不变式 6 之外的**唯一**可变上下文接缝但不是文件 / 进程能力；换来 `loader/patch-context` 的原地换表 |
| D-M2-16 | `FileStore` 两个方法（read / write with `expected`），默认实现 `StdFileStore` 在 runtime；只拉取式，不定义 watcher trait | 见 §1.3.2 的代价与退出条件 |
| D-M2-17 | `PluginResolver` 按 `ScopeKey` 缓存、失败不缓存；`cordis:` 前缀与相对路径在 loader 内先处理 | Node 的 `.cordis/resolve.mjs` 生成与 rename 重试不复刻（那是 Node 解析器的落地方式） |
| D-M2-18 | YAML 解析器必须给节点位置与 tag/anchor 事件；`.json` 也走同一条解析 | 多一个 crate 依赖；换来位置口径统一（L8 的 A-1） |
| D-M2-19 | 配置值用共享节点类型 `ConfigValue`（`Rc`）；到 schema / 插件边界显式转 `Value`；整数与浮点分开存 | 多一层类型与两次转换；换来 alias 写回能对齐（A-2） |
| D-M2-20 | 两条写回路径共用一个 serializer，差别只有 alias 开关；列号按 UTF-16 code units 报（对齐 dsh） | 列号要多算一次 `len_utf16()` |
| D-M2-21 | patch 组合算法唯一一份：`apply_patches`；`apply_entry_patches` 是再导出；`PatchResult` 是唯一产出形状 | 名字多一个；换来 L13 与 L7 不漂移 |
| D-M2-22 | include 的冲突策略是「文件赢」：冲突键从 journal 删掉、记一条 error 日志、journal 项空了就整条删 | 与「内存优先」相反；这是 dsh 的既有契约（L6 边界） |
| D-M2-23 | journal 的写失败处理：保留批、恢复 journal、下轮重试；`flush()` 抛 `loader.persistence`；只读 / 缺文件只 warn | 失败不立刻上抛（除 flush）；换来「改动不丢」 |
| D-M2-24 | 自 dispose 的 8 分支**按 dsh 的顺序照搬**（顺序即行为），每条写成显式条件（§8.9）；根树的 `commit` 空实现 | 顺序不能重排（后面章节拿它当契约） |
| D-M2-25 | 观察面只读（`snapshot` / `entry` / `locate` / `tasks`），不提供「让某 entry 变成某状态」的 API | 写入口仍是 `EntryTree` / `Include` 两个 |
| D-M2-26 | `cordis:group` / `cordis:include` 两个内置载体随 loader 落地；M3 只做插件包形态 | 见 §11.3 U-2；换来 M2 退出条件与 L10 的内置名同时成立 |
| D-M2-27 | 日志文案沿用 dsh 的英文句式 + 结构化字段（`entry_id` / `name` / `path` / `file`）；走 `ctx.logger("loader")` | 英文文案便于对账与用例断言；不翻译 |
| D-M2-28 | M2 不接 `internal/listener` 的注册替换（没有 M2 消费者；M1 已建派发点） | 该事件仍是「只有派发点」；M3 的 plugin 层若要 veto 监听注册再补 |

## 8 关键流程

### 8.1 装载与惰性解析（K10、L1、L2）

**create 一条 entry**（成功路径）：

1. `resolve_group(parent)` → 校验 `validate_options(options, deep=true)`；有 issue → `EntryValidationError`，**树不动**。
2. `ensure_id`（缺 id 时分配，树内唯一）→ 父组 `data` splice 到指定位置 → `commit(EntryChange{id, group, options})`（根树 = no-op；include = 记 journal）。
3. `EntryGroup::create`：`store[id] ??= Entry`（可能是从别组挪来的，重设 `parent`）→ `Entry::update(options, create=true, force=true)`。
4. `Entry::update`：`options` 整份替换（create）或 merge（update，nullish 删键）；`disabled` → 停掉已有 fiber 并返回。
5. 有 fiber 时：`changes` = 键集合里 `!deepEqual(new, legacy, key==config 用 loose)` 的那些（L3）；走 §8.2 的 volatile 判定与重挂分支。
6. 没有 fiber 时：`init()` → `import(name)` → 失败：`_report_import`（`ModuleNotFound` 补 name 位置）后返回（entry 记 `Failed`）；成功：`_patch_context([])` → `registry.plugin(plugin, options.config)` 建 fiber。
7. 建 fiber 时注入 `options.inject`（`Internal/plugin(Pending)` 里 merge，L11）并挂 `fiber.entry`。

**惰性解析（K10 的落点）**：

- fiber 建好时 `config_raw = options.config`，`config_effective = None`；**此时不解析**。
- 激活时（inject 就绪，`internal/config` 可读依赖）：走 waterfall → `resolve`（带 `trace_validation`，把 `ValidationError` 的位置补进源文件）→ 成功：写 `config`（类型化）/ `config_effective`（值）/ 引用表；失败：fiber 记错（`ConfigInvalid`）、状态 `Failed`，**旧值不变**。
- `update` 落在一个未激活的 fiber 上：只写 `config_raw` + `config_revision`，不解析、不报错（除非 fiber 已 dispose → `lifecycle.inactive_context`）。**仍会派发 `internal/commit`**（落原始输入；观察者报错 → 整次更新失败、一个字段都不写——写回监听挂它，所以 pending fiber 也会收到），**不走 `internal/update` waterfall**（没有实例可保留；与上游 `fiber.ts` 的 `update` 一致；挂 update 的 reload 日志不会在 pending 更新上触发）。
- `resolve_config(candidate)` 永远不写任何字段：loader 的 volatile 提交与 diff 都建立在它上面（T-VOL-06、T-LV-12）。
- **依赖替换后的重解析**：provider 退役 / 替换 → 依赖方 fiber 收敛 → `loader/patch-context` 的 `next()` 里 `check_impl` 刷依赖 + `fiber.update(config, no_save)` → 新 `config_raw` 在同一份 `options.config` 上重新解析（P10）。

**失败路径**：见 §8.6。

### 8.2 更新、volatile 提交与回写（K11、L3、L12）

**`Entry::update(options, create, force)` 的判定顺序**（顺序即行为，不能重排）：

1. 记 `legacy = options` 快照；create 则整份替换，否则 merge + 排序键。
2. `disabled`（沿父链）→ `fiber.dispose()` 并返回。
3. 有 fiber 且 `uid` 在：算 `changes`；**`volatile_only` = changes 恰好是 `["config"]` 且 fiber 状态是 `Active` 且 entry ctx 的父节点没换过（`ScopeCell` 的 parent override 未设） 且 `equal_except_volatile(legacy.config, new.config, schema)`**。
4. `volatile_only` → 记 `fiber.raw_config = new.config`（**不动 effective**），调 `_commit_volatile()`：
   - 没有引用（`refs` 空）→ 返回「已处理」；
   - `fiber.resolve_config(raw)` 抛错 → 两条 warn（`volatile config update failed for <id>` + 错误本身）→ 返回「已处理」（**保留旧引用**，raw 留下来等下次激活）；
   - `ordinary` 指纹不等（普通有效值变了）→ 返回「未处理」（走普通重挂路径；日志 `ordinary config values of <id> changed with its volatile values`）；
   - 逐条按 path 找候选引用：内容相等跳过；不等则 `handle.assign(candidate_handle)` 并记 path；
   - 路径非空 → 发**一次** `loader/volatile-update(paths)`（只投所属 fiber）；监听者抛错只 warn（值已提交）；
   - 返回「已处理」。
5. `pending = (volatile_only && commit 成功) ? [] : changes`；`pending` 空且 `!force` → 直接返回。
6. 否则 `loader/partial-dispose(entry, legacy, active=true)` → `_patch_context(pending)`（waterfall：把 entry ctx 的父指针指向新的父组（`replace_parent`）、换 `ScopeCell` 的 isolate / intercept、`next()` 里按需 `check_impl` + `fiber.update(config, no_save)`）。
7. 没有 fiber → `init()`（§8.1）。

**`equal_except_volatile(prev, next, schema)`（K11 的比较器）**：按 schema 递归 ——`schema.meta.volatile` 的节点一律视为相等；`object` 节点逐键比较（缺键按默认值补）；不是 `object` 或 schema 缺失/不是本 schema 时退回 `deepEqual(prev, next, strict)`。**不执行 schema 回调、不校验、不改输入**（T-DIFF-01 的硬要求）。递归 schema 用「按路径访问共享节点」的保守比较（T-DIFF-06）。

**回写（L12）**：`internal/commit` 监听（loader 侧）→ 取 fiber 的 `ConfigOps` → `entry.options.config = simplify(typed)`（volatile 引用落成普通值，等于默认的字段不落盘）→ `entry.parent.tree.commit(EntryChange{id, group, options, legacy})`。**回写值来自运行时 config 的反序列化，不是原始 inputs**（L12 边界）；`internal/update` 只在 entry 根 fiber 上打一条 reload 日志（`show_log`）。

**为什么回写要 simplify**：文件里的形状必须能被下一轮解析回同一语义（T-LV-09「真实 YAML 重载并持久化普通值」）。volatile 字段在文件里必须是普通值（不能写引用）；等于默认值的字段不写（否则一次保存会把整份默认值灌进文件）。

### 8.3 配置热重读（L3、L6）

**触发**：唯一外部入口 `Include::refresh()`（M2 拉取式；M3 的 hmr 在文件变更时调它）→ 置 `dirty_read` → 跑 drain → 返回 `flush()` 的结果（可等待）。

**读路径（`_read`）**：

1. `FileStore::read(filename)`；失败 → `loader.config_file{stage=read}`（读失败）；内容与 `cache.content` 相同 → 直接返回（no-op）。
2. 解析：`.yaml/.yml` 走 YAML 1.2 core；`.json` 也走同一条解析（位置统一）。**第一条 error / warning / 未解析 alias** 即抛（`stage=parse`，带位置）；`!!js` 命中 → `config.expression_unsupported`（带位置）。
3. 形状校验：顶层必须是数组（否则 `stage=validate`）；每个条目必须是对象（否则逐条报位置）。空文件 / 截断文件「不是数组」就落这一支（编辑中途的半文件只 warn + 保留上一份好树）。
4. `_assign_ids`：给匿名条目分配 id；**上次分配过的条目「形状相同 + 同父」时复用旧 id**（这样改邻居不会把它重挂）；新 id 只在内存，直到下次写盘。
5. 与 `cache` 对账：`apply_patches` 拿索引 → `reconcile(journal, 旧扁平表, 新扁平表, file_owned)`：**冲突一律文件赢**（冲突项从 journal 删掉，记 `config conflict in <file>: entry <id> …; file wins` 的 error 日志）。
6. `cache = Snapshot{content, data, syntax}` → `_schedule_apply()`（见下）→ journal 非空则置 `dirty_write`（文件改了而内存还有未落盘的改动 → 要写合并后的结果）。

**应用（`_schedule_apply` → 最小化重挂）**：`apply_patches(cache.data, patches)` → `apply_journal(data, journal)` → `root.update(tree)`。**只保留最新一份 pending tree**（旧的跳过）。`EntryGroup::update` 按 id 做增 / 改 / 删（`Promise.all` 语义 = 并行发起，单条失败只 `error` 日志，同级继续）；**只有 id 与选项真的变了的条目才会重挂** —— 判据就是 `Entry::update` 的 `changes` 与 `volatile_only`（§8.2）。

**写路径（`_write`）**：

1. 没有 cache 或 journal 空 → no-op。
2. 先读一次当前文件：缺失 → warn（`config file <f> is missing, <n> pending change(s) kept in memory`）并保留 journal；内容与 `cache.content` 不同 → **别人改了文件**：置 `dirty_read` + `dirty_write` 重来一轮（下一轮先 reconcile）。
3. 取批（`batch = journal`，置空；之后的新改动归下一轮）；`restore()` = 把批合回 journal（合并靠 `merge_records`：后到的覆盖先到的，创建后立即删的条目不留痕）。
4. 克隆 `cache.data` 与 `patches` → `route_journal(batch, data, patches, warn)`：返回 true 表示 patch 被改了 → 更新本 include 的 `config.patches` 并通过 `fiber.update` 让父 entry 持久化（不 await；drain 循环不等 fiber）；没有父 entry（内存树）→ warn「运行时改了 patch 但无法持久化」。
5. 文件内容没变（只有 patch 变了 / 只补了匿名 id）→ `_schedule_apply` 返回。
6. `dump(data)`（YAML / JSON）；`FileStore::write(path, text, expected = cache.content)`：`Stale` → 置 `dirty_read` + `dirty_write` 重试；`PermissionDenied` → `restore()` + warn 保留 journal；其它失败 → `restore()` + 上抛。
7. 成功 → `cache = Snapshot{content: text, data}` → `_schedule_apply`。

**drain 的单飞与循环**：`dirty_read` / `dirty_write` 两个标志，单飞（一个 `_loop`）；读失败只 warn（半写文件是常态），写失败保留 `persistence_error` 并 `restore()`。`flush()`：等 drain 与 apply 都空，journal 非空 → 抛 `persistence_error` 或「`config file <f> has <n> unsaved change(s)`」；成功后清 `persistence_error`。`stop()`：置 `disposed` → journal 非空则最后一次 flush → `root.stop()`（停子树，逐个 `remove(..., is_dispose=true)`）。

**退出 / 关停**：`Include` 的 fiber 释放 → `stop()` 末尾 flush → 子树 entry 全部 dispose。M2 不承诺「退出时还没落盘的改动」——它们留在日志里（flush 报错）。

### 8.4 group 嵌套与 include 子树生命周期（L5、L6）

**Group（树载体）**：`group: true` 的 entry 的 `config` 是它的**子 entry 列表**；`Group` 插件在 init 时：先 `yield` 一个 `stop()` 的 disposer，再 `update(config)`（按 id 增 / 改 / 删）；`internal/update` 上按新配置重排 children。**group 自身恒 enabled**（`disabled` 语义与普通 entry 不同：父链任意 entry disabled 让子项不启动，但 group 自己不因此「disabled」）。树载体的子行配置归子 entry 所有，内核不做插值（D9：没有表达式这回事）。

**Include（文件树）**：`path` 相对 `base_url` 解析成 `filename`（只认 `.json` / `.yaml` / `.yml`，其它扩展名在构造时报错）；`base_url` 改成 include 文件所在目录；构造时 `ensure_insert_ids`（patch 的 insert 条目必须带 id，否则运行时改动无法路由回报）；`initial` 只在「文件不存在」时用：写入 `dump(initial)` 再读一次（T-RELOAD-01）；`stop()` 见 §8.3；`refresh()` = `dirty_read + flush()`。

**子树生命周期**：`Entry` 的 `subtree` / `subgroup` 由构造回填（`EntryTree` 构造时把自己的 `entry.subtree` 填上，`EntryGroup` 填 `entry.subgroup`）；`EntryGroup::remove` 先反注册（`store` 删）再 dispose（**这个顺序是 L11 区分「移除」与「自 dispose」的判据**），再发 `loader/partial-dispose(entry, options, active=false)`。跨树移动见 §6.3（先检查目标树冲突，再动两棵树）。

### 8.5 patch 应用与组合算法（L7、L13）

§6.5 已给算法。补三条**行为契约**（写进用例）：① 顺序敏感（同 id 后者覆盖前者）；② `insert` 的条目**同一 patch 列表**的后续项就能命中（边插入边索引）；③ 被替换掉的 group 子条目不再能被后续 patch 命中（`unmount` 在替换前做）；④ **patch 不跨 include 边界**。

**L13 的组合导出**：`apply_entry_patches` = `apply_patches` 的再导出；M3 的「不启动树输出生效配置」调用同一个函数拿 `PatchResult{data, index}`。**M2 不实现「输出生效配置」本身**（那是 M3 的库级接口），只交算法与索引。

### 8.6 失败路径（逐条给行为，不只写 happy path）

| 场景 | 行为 | 判据 |
| --- | --- | --- |
| YAML 语法错 / 未知 tag | 整份文件拒绝（`loader.config_file{stage=parse}` + 位置），**保留上一份好树**，warn；随后有效编辑能生效 | T-RELOAD-02 |
| `!!js` | `config.expression_unsupported` + 位置（文件名 / 行 / 列）；不求值（D9） | L8 的处置、L9 不做 |
| 未解析 alias | `Unresolved alias: *x` 或 `Alias *x must follow its anchor` + 位置 | U2 |
| 顶层不是数组 / 条目不是对象 | `stage=validate` + 位置；保留上一份好树 | L6 |
| 文件缺失（include） | 有 `initial` → 写盘后重读；没有 → 明确报错拒绝启动（`config file not found`） | T-RELOAD-01 |
| `name` 解析不到 | `loader.module_not_found`，报在 `name` 位置；该 entry `Failed`，其余继续 | L10、`cordis-loader-resolve` |
| options 非法 | `loader.entry_invalid`（路径 + 位置）；**先反注册已建的 entry 再抛**，树不变 | L1 边界 |
| 配置值校验失败 | 保留**旧 fiber 配置**（candidate 失败不污染）；fiber 记错；源位置追加上（`invalid config:`）；再改对文件 → 重试成功 | T-RELOAD-05 |
| volatile 候选非法 | 两条 warn；**保留旧引用**；raw 保留到下次激活；不影响其它 entry | T-LV-03 / T-LV-13 |
| 写失败（只读 / 缺文件 / Stale） | journal 保留、批还原、下轮重试；`flush()` 抛 `loader.persistence`；只读与缺文件只 warn | L6、T-VOL 侧的「保留未落盘改动」 |
| 冲突（文件与内存都改了同一键） | **文件赢**：journal 删键、error 日志报冲突；父 / 移动冲突同理 | L6 边界 |
| 文件被外部改（写前发现） | 置 `dirty_read + dirty_write` 重来一轮（先对账） | L6 |
| 监听者抛错（`loader/volatile-update`） | 只 warn，不影响 entry 更新（值已提交） | T-LV-19 |

### 8.7 YAML 方言与源码位置（L8）

**解析器判据**（§9.1 的选型判据，四条都要满足）：YAML 1.2 core schema；给每个节点的起始位置（行 / 列）与错误位置；能给 tag / anchor / alias 事件（或节点元数据）；`!!js` 作为「认识的 tag」能拿到与未知 tag 区分开的信号。`.json` 也走同一解析（JSON 是 YAML 1.2 的子集）⇒ 位置与形状校验只有一套。

**位置链**：解析 → `Syntax{document, line_counter}` → `seek(path)` 找节点范围（取最深的已存在祖先）→ `line_pos(offset)` 得 1 基行 / 列（列按 UTF-16）。`Entry::get_location(path)` 按 `(id, path)` 走三支：patch 覆盖（转到父 entry 的 `config.patches[i]`）、patch 内嵌（`insert` / `config` 的路径前缀）、文件本身（`seek`）。**「运行时改过但还没写盘」的值没有位置**（journal 里记的改动一律无位置）—— 这条与 dsh 的 `getLocation` 一致，写进账本。

**两条写回路径**见 §6.7。**alias 的两条策略各自对齐**：`stringify_entries` 关闭 alias 输出；`Include::dump` 保留共享节点 → 输出 anchor / alias。**不做** `!!js` 的输出（D9；写回时不可能出现表达式节点）。

**实现口径与差异（m2_dev_yaml 实测，2026-12-18；落点 `crates/cordis-loader/src/yaml.rs` / `emit.rs` / `locate.rs`）**：

- **位置口径（唯一正文；其余各处只指到这里）**：对齐 dsh 的 `seek`——`vendor/include/src/index.ts:216` 的注释「A collection is represented by the key that holds it」、`:220` 循环头 `if (isAlias(node)) node = node.resolve(document)`、`:235` 收尾 `isScalar(node) ? node.range : anchor`。给一条选项路径，返回的位置按下面四条算：
  1. **标量**节点取它自己的起点（带 tag 的标量取「值」的起点：`!!int 16` 落到 `16` 那一列）。
  2. **非标量**节点（集合，或**路径停在别名上**时的别名节点——收尾 `isScalar(node)` 对 Alias 为假）不取自己的起点，取 `anchor`，也就是**持有它的位置**：被映射键持有 ⇒ 那个键的起点（`config:\n  value: 1` 的 `config` 集合是 `config` 那一列，不是集合体首行，`:225`）；序列项 ⇒ 该项的起点（`:230`）；根 ⇒ 根节点自己的 range（根集合走第 4 条、根标量走第 1 条）。
  3. **别名**只在**循环头**解析一次（`:220` 的 `node = node.resolve(document)`），路径末段不再解：**路径停在别名上**（`config: *ref1` 就是问 `config`）⇒ 按第 2 条取持有它的位置——映射值取持有它的键、序列项 / 根取别名自己；**路径穿过别名**（`config: *ref1` 再问 `config.value`）⇒ 改在**锚点定义里**继续走，落到定义里的那个节点（别名链一路穿过去）。**跳过去之后下一段取不到**时回退到跳转**前**的持有位置（dsh 的 `anchor` 只在成功下降时更新，`:223` / `:235`）：`scoped: *shared` 再问 `scoped.missing` 落回 `scoped` 键那一列，不是锚点定义里的 `shared`；序列项上的集合别名缺段时落回 `*alias` 自己（`:230`）；只有跳过去那个定义节点自己是标量时才取那个标量的位置。**键上的锚点**（`&a key: 1` 后 `other: *a` 再问 `other.x`）在模型里没有键的节点路径：实现直接返回那个键的位置，结果与 dsh 一致（dsh 解析出来的是键那个标量，`:235` 返回它的 range）。
  4. 集合节点自己的起点：块映射按**首个键**（yaml-rust2 的 `MappingStart` marker 落在首个键之后的冒号上，所以 `Builder` 记首个键位置、不直接用 marker）、块序列取首个 `-`、flow 集合取 `[` / `{`；根块映射因此起于首个键。
  三支位置映射（文件 / patch 覆盖 / patch 内嵌）只是前缀不同，都落到 `Document::locate` 的同一个 `seek`；`Locator::runtime`（运行时改过、还没落盘）恒 `None`。**别名不复制子树**：`Builder` 只记「别名路径 → 锚点定义」，`Document::locate` 边走边跳（每步线性扫 `nodes` 与 `alias_sites`，成本 O(路径长 × (节点数 + 别名数))，跳数上限 `MAX_ALIAS_HOPS`），别名炸弹（链式锚点 / N 键 × N 别名）不会放大 `nodes`。实现：`yaml.rs` 的 `Builder::push_value` / `start_key` / `alias` + `Document::locate` + `locate.rs` 的 `Locator`；对照用例：`tests/locate.rs` 的 `collection_positions_follow_the_dsh_seek_rule` / `aliases_follow_the_dsh_seek_rules` / `aliases_in_sequence_items_point_at_the_alias` / `cross_line_anchors_resolve_through_the_alias` / `chained_aliases_resolve_to_the_final_definition` / `root_block_mapping_starts_at_its_first_key` / `alias_bombs_do_not_expand_nodes`。
- **带 tag 的节点取「值」的起点**：`!!int 16` 落到 `16` 那一列、`!!js foo: bar` 也落到 `foo` 那一列（dsh 的 tag 起点与这里差几列，报错读起来仍指到那个值上）。**键位与值位走同一份 tag 校验**：`!!js foo: bar`、`!custom key: v` 都报错带位置，不会因为「它是个键」漏过去；键名取原文（`!!int 0x10: v` 的键是 `"0x10"`）。**键上的锚点登记的是 core 解出来的值**（`&a 1: v` 之后 `other: *a` 是数字 `1`，值位不丢类型，与 dsh 一致；`&a key: 1` 之后是字符串 `"key"`）。
- **别名作键**：显式键写法（`? *a` + `: v`）可用，指向标量的别名拿它的文本当键名——文本按 **JS 的 `String()`** 口径（`1.0` → `"1"`、`NaN` → `"NaN"`、`Infinity` → `"Infinity"`、`-0.0` → `"0"`；有限值只在 `1e-6 ≤ |x| < 1e21` 与 JS 一致——`|x| ≥ 1e21` 或 `0 < |x| < 1e-6` 时这里是十进制全写、JS 给指数写法（`1e21` / `1e-7`），这一档是残余差异），指向集合的别名当键报 `NonScalarKey`（模型里键只有字符串）。**隐式写法 `*a: v` 被 yaml-rust2 的 scanner 拦下**（上游 YAML 库接受这一写法）：前面没有同名锚点时报 `Unresolved alias: *a:`（注意扫出来的名字带冒号）、定义过锚点时报 `Syntax`（`simple key expect ':'`）——用例 `tests/yaml.rs::implicit_alias_keys_are_a_parser_limitation` 钉住这两种真实结果。
- **core tag 打在不相搭的集合上**（`!!seq {…}` / `!!str [...]`）报 `InvalidTagValue`（「Cannot resolve a collection with tag …」），不是 `UnknownTag`——tag 是认识的，只是解不出值。
- **超大整数**：十进制溢出 `i64` 落成 `Float`（JS 只有一个 number），连 `i128` 都放不下的整数由 `core_plain` 落到 `core_float`（纯数字串是合法浮点字法），同样是 `Float`。
- **形状错各报一条（带位置、取第一条）**：重复键（`Map keys must be unique: <key>`）、非标量键（`Map keys must be scalars`）、多文档（`Source contains multiple documents`）、自引用 / 循环 alias（`Alias refers to an anchor that has not finished parsing`）——上游 YAML 库同样拒这几类。
- **写回形状**：字符串一律单引号（键也是），含控制字符（换行 / 制表符）的走双引号加转义；dsh 的 js-yaml 只在必要时加引号 ⇒ 写回字节不保证与 dsh 一致，读回语义一致（L8 的处置是「可改形态」）。浮点写成能往返的最短形态（`1.0` 不写 `1`，否则读回会变 `Int`）。

### 8.8 模块解析与项目 scope（L10 静态）

1. `cordis:` 前缀 → `loader.builtins[name[7..]]`（M2 预置 `cordis:group`、`cordis:include`）；没有 → `ModuleNotFound`。**差异注记（2026-12-18，m2_dev_seams）**：Rust 实现 `resolve::Builtins` 的键是**完整 specifier**（`cordis:group` / `cordis:include`），不是 `name[7..]` 的 suffix —— 以 `docs/embedding-contract.md` API-22 为准；理由：内置名是数据契约，profile 里写的就是 `cordis:include`，键与配置字面量一致。
2. 相对路径（`./`、`../`）→ 以 `ctx.base_url` 解析成绝对路径，交给宿主解析器的 `resolve`（静态注册表按「路径 → 工厂」查）。**差异注记（2026-12-18，m2_dev_seams）**：loader 不钳制越出项目根的相对路径（`resolve_relative` / `normalize_path` 是纯词法归一，`../../../etc/x.yml` 原样交宿主）；包含性检查归宿主解析器。
3. 其它 name → `PluginResolver::resolve(scope_of(base_url), name)`。
4. **找不到时**：只有「这个 name 本身解析不到」才包成 `loader.module_not_found`；拿到 `ModuleNotFound` 后由 entry 补上 `(at name, file:line:col)` + 外层 frames（`_report_import` / `relocate`），**报在 `name` 位置**（L10 的落点）。
5. **scope 缓存**：`scope_of(base_url)` → 最近祖先里的项目标记 → `ScopeKey{root}`；解析结果按 scope 缓存，**失败不缓存**（下一轮可重试，对应 dsh 的「写失败删缓存项」语义）；静态注册表意味着同一 scope 的 name → 工厂在 M2 运行期内是常量，缓存只是备忘。

### 8.9 Loader 观察与自 dispose 判定（L11）

**事件与观察**：§7.2 的五个事件 + §7.1.2 的 `snapshot / entry / locate / tasks / await_ready`。`show_log`：只在 `entry.options.group == false` 且树的 `enable_logs` 为真时打 `apply` / `reload` / `unload` 日志（对齐 dsh 的 `showLog` 条件）。

**自 dispose 的 8 分支**（`internal/plugin` 的 teardown 视图里执行；**顺序即行为**）：

| # | 条件（Rust 侧怎么写） | 含义 | 命中后 |
| --- | --- | --- | --- |
| 1 | `fiber.uid().is_some()` | 这是「创建」视图不是「teardown」视图 | 返回（不看） |
| 2 | `entry` 为空（fiber 不被 loader 跟踪） | 不是 entry 的 fiber | 返回 |
| 3 | `fiber.parent 的 entry == 本 entry` | 是 entry 的子插件 fiber，不是 entry 的根 fiber | 返回 |
| 4 | 插件身份已从内核的运行记录里注销 | 插件被删（hmr / 动态后端）导致，非用户手动 | 返回 |
| 5 | entry 所属树的 `ctx.fiber().uid().is_none()` | 树正在被销毁 | 返回 |
| 6 | 父 fiber 状态是 `Unloading` | 父正在卸载，把子一起带走 | 返回 |
| 7 | `store[entry.options.id] != entry`（已不在树里） | loader 的 `remove` 走这条（先反注册再 dispose） | 返回 |
| 8 | `entry.disabled` 为真（沿父链） | loader 行为导致的 dispose（依赖检查、文件更新、祖先 group 被禁） | 返回 |

**全不命中** → 写 `entry.options.disabled = true` 并把 `EntryChange{id, group, parent, options, legacy}` 交给 `tree.commit`（即把这个 entry 的禁用写回文件）。**根树（Loader）的 `commit` 是空实现**（内存树不落盘）。这 8 条是「用户手动 dispose 一个插件会不会被写成 disabled」的全部判据，缺一条就会误写或漏写（L11 的边界）。

## 9 部署与接线（顺序、依赖、前置条件，不是排期）

### 9.1 构建、依赖与门禁

**workspace 成员（M2 之后）**：`crates/cordis-core`、`crates/cordis-core-macros`、`crates/cordis-loader`、`crates/cordis-runtime`。

| crate | M2 新增依赖 | 明确不要 | 门禁（沿用 M1） |
| --- | --- | --- | --- |
| `cordis-core` | `cordis-core-macros`（path）、`serde`（`derive`；已有 `serde_json`） | tokio / 异步运行时 / HTTP / fs / process | `#![deny(missing_docs, missing_debug_implementations)]`、`#![forbid(unsafe_code)]`、`cargo doc` 断链；`cargo tree -p cordis-core -e normal` 断言 |
| `cordis-core-macros` | `syn` / `quote` / `proc-macro2` | 任何运行时 crate（**不依赖 core**） | 同上（`missing_docs` 对公开导出项） |
| `cordis-loader` | `cordis-core`、`serde_json`、YAML 1.2 解析 / 序列化 crate（判据见下） | tokio / HTTP / 直接 `std::fs` | 同上；`cargo tree -p cordis-loader -e normal` 无 tokio / fs crate |
| `cordis-runtime` | `cordis-loader`（实现 `FileStore`）、feature `std-fs`（默认开） | 把 loader 的语义搬进 runtime | 同上；`grep -r 'std::fs' crates/` 只命中 `cordis-runtime` |

**YAML 依赖的选型判据（四条都要满足，缺一条就换或自建薄解析层）**：① YAML 1.2 core；② 节点起始位置（行 / 列）与错误位置；③ tag / anchor / alias 可观察（区分 `!!js` 与未知 tag）；④ 序列化支持「关闭 alias 输出」与「保留共享节点输出 alias」两种模式。**候选**：`saphyr` / `saphyr-parser` 一族（YAML 1.2、事件带 marker）。M2 的第一步前置就是用它跑一个最小解析 spike 验证 ①–④（§11.1 A-1），不过就按 §11.4 的退出条件处置。

**选型已定（2026-12-18，m2_dev_yaml 的 spike）**：`yaml-rust2` **0.13.2**（只取解析面，MIT OR Apache-2.0，纯 Rust）。四条判据的实测：① **通过**——YAML 1.2 事件解析器（plain 标量原样给文本，core schema 由 loader 自己按 1.2 core 解：`yes` 是字符串、`0123` 是十进制 123、`0o17` = 15、`0x1F` = 31、`0b101` 是字符串）；② **通过**——`parser::MarkedEventReceiver` 给每个事件的 `Marker`（字符下标 + 行 / 列），`ScanError::marker()` 给错误位置（`- id: a\n  name: [\n` 报 3:0 → 1 基 `$file:3:1`）；列按 UTF-16 由 `yaml::LineMap` 从字符下标换算；③ **通过（且是选它的理由）**——`Event` 带 `Tag { handle, suffix }` 区分 `!!js` / `!!binary` / `!custom`，`scanner::Token` 额外给 `Anchor(名字)` / `Alias(名字)`：`saphyr-parser` 只给 anchor 编号、scanner 不公开，`Alias *x must follow its anchor` 与 `Unresolved alias: *x` 这两条文案就只能靠扫源码猜；④ **不通过**——两个候选的 `YamlEmitter` 都不输出 anchor / alias（`Yaml::Alias(_) => Ok(())` 静默丢掉；`saphyr` 只有双引号开关、没有行宽）。④ **已由 loader 自建的 emitter 满足**（m2_dev_yaml 第二段，2026-12-18 落地）：`crates/cordis-loader/src/emit.rs` 的 `stringify(value, options, policy)` 一个骨架，`AliasPolicy::Expand`（`stringify_entries`）**不输出 alias**、`AliasPolicy::Preserve`（`dump_include`）对共享节点输出 `&ref1` / `*ref1`，`lineWidth` 默认 80、`-1` 关折叠；④ 的可观察性由 `crates/cordis-loader/tests/emit.rs` 的 6 条断言守住（S-YML-04）。为什么自建而不是换 crate：D-M2-19 的 alias 策略依赖 `ConfigValue` 的 `Rc` 身份，第三方 emitter 的值模型装不下共享节点——解析侧一门标准（YAML 1.2 事件语法）交给 crate，写回侧 ~200 行的引号 / 折行 / alias 开关是我们自己的；`.json` 走同一条解析。

**CI 增加**：`cargo test -p cordis-loader`（新；已被 `cargo test --workspace` 覆盖）、`cargo tree` 三条断言、`make lint-wiki` 仍跑。**门禁已落（2026-12-18，PR #23 合进 feature 时带的）**：`cargo tree` 三条断言（含 `cargo tree -p cordis-loader -e normal` 无 tokio / 无 fs crate）外加 §9.1 的代码面 grep 一条，都由 `scripts/check-deps.sh` 落；跑 `bash scripts/check-deps.sh` 即可（`m2_dev_yaml` 的 `yaml-rust2 0.13.2` 在允许面内）。

### 9.2 宿主接线顺序（只写顺序与前置条件）

1. **建 Runtime（M1 已交付）**：`Runtime::builder(RuntimeConfig).build()` → `root_context()`。
2. **准备注入物**：`Rc<StdFileStore>`（或宿主自己的 `FileStore`）、`Rc<StaticResolver>`（注册项目内插件；`cordis:group` / `cordis:include` 由 loader 内置，不需注册）。**前置条件**：`base_url` 已知（它决定相对路径与 scope）。
3. **装 Loader 插件**：`ctx.plugin(LoaderPlugin{store, resolver}, {"base_url": "..."})` → `loader` 服务就绪（有 `await` 拦截时依赖方等 `tasks()` 空）。**前置条件**：上一步的注入物都在，且 root ctx 还活着。
4. **装配**：两条路任选 —— ① 在 loader 的树上 `create / update` entry（程序化装配）；② 挂一条 `cordis:include` 的 entry（文件装配，M2 退出条件走这条：一份含 group / include / patch / isolate 的配置）。
5. **运行期**：更新靠 `EntryTree::update`（程序化）或 `Include::refresh`（拉取式）；观察靠 `Loader::snapshot()` + 五个事件。
6. **关停顺序**：`Include::stop`（最后一次 flush，未落盘的改动在这里报错）→ Loader 插件卸载（树释放、子 fiber dispose）→ 根 fiber 卸载 → `Runtime::shutdown`。**前置条件**：关停期间不要并发 `refresh()`（`stop` 置 `disposed` 后 `refresh` 是 no-op，但调用方不该依赖它）。

**M2 退出条件的装配样例**（只列形状，不写文件内容以外的规范）：一份 `cordis.yaml`，含 `cordis:include` 行 + `group: true` 的子树 + 两条 `applyEntryPatches` 覆盖（一条 `insert`、一条按 id 覆盖）+ 一条 `isolate: {"demo.svc": true}` 的行 + 一条 `disabled: true` 的行；装配后断言 tree / fiber 状态 / 生效配置（T-RELOAD-01–06、T-LV-10 覆盖）。
    **落地形态（2026-12-19，`m2_dev_e2e`）**：fixture 在 `crates/cordis-runtime/tests/fixtures/m2-e2e/`、用例在 `crates/cordis-runtime/tests/e2e.rs`；`isolate` 那一行落成**共享 label** 形态 `{"demo.svc": "demo-shared"}`（不是 `true`）——退出条件的判据要断言 `Realms` 台账，而只有共享 label 进表（entry 私有的 `Local` realm 走 `Context::scope_label` 读），理由与判据组见 `docs/test-baseline.md` §3.9；两条 patch 按样例的「一条 `insert` + 一条按 id 覆盖已有行」落，所以 T-RELOAD-04 的层叠形状（后一层命中前一层 `insert` 的行）仍由 `crates/cordis-loader/tests/include.rs` 覆盖（见 `docs/test-baseline.md` §3.9 的 ① 行）。

### 9.3 配置项与默认值

| 配置 | 字段 | 默认 | 校验 |
| --- | --- | --- | --- |
| `LoaderOptions`（`loader` 的 Config） | `base_url: Option<String>` | 无（ctx 的 `base_url` 注解） | 字符串；相对路径按当前目录 |
| `Include` 的 Config | `path: String`、`initial: Option<Vec<EntryOptions>>`、`patches: Option<Vec<PatchOptions>>`、`enable_logs: Option<bool>` | `initial` 无、`patches` 无、`enable_logs` 继承父树 | `path` 必填、扩展名限 `.json/.yaml/.yml`；`initial` 必须是数组（只在文件缺失时用） |
| `loader` 的拦截配置（`inject: { loader: { await: true } }`） | `await: bool` | `false` | 对象 |

### 9.4 回滚路径

- **功能开关**：不装 `LoaderPlugin` 就没有 loader（M1 形态的装配继续可用）；`cordis-core` 的 `schema` / `ConfigOps` / 两段式不依赖 loader —— 只回退 loader 时内核照常跑（M1 用例 + hello 示例必须仍绿）。
- **语义回退**：`Config` 的五个方法都有默认实现 ⇒ 把某个插件的 `#[derive(Config)]` 去掉、回到 M1 的 `validate / to_raw` 手写，内核照常工作（只是没有 schema 驱动的 diff / simplify，loader 对这类插件的 volatile 判定退化为 `deepEqual` 全量比较，即「普通重挂」）。这是 M2 的降级档。
- **档位回退**（§1.1 的「最小改动」）：只留 core 的 schema + 两段式，loader 退成「读一份 JSON、按 name 装插件」的最薄实现；代价是 L1–L13 里 9 条无落点，需要重新排里程碑（由负责人决定，不由实现者决定）。
- **接口回退**（§1.3.2 第二条退出条件）：`FileStore` 长出大量细节 → 改成 loader 内 `std::fs` + feature 开关，并在 `AGENTS.md` §4 不变式 6 写明例外与代价；`expected` 无法实现 → 退成 loader 侧 read-compare-write，并在 L6 边界记差异。
- **文档回退**：本方案与账本都在 `docs/`，git 可回退；`docs/roadmap.md` / `technical-design.md` / `AGENTS.md` 的同步与代码同批提交（附录 B），一起回退。
- **数据面无破坏性操作**：M2 只读写配置文件与内存树；没有数据库 / 迁移。

## 10 可观测性

### 10.1 行为基线（验收面）

**移植既有基线（`docs/test-baseline.md`）**：

| 用例组 | 来源 | 数量 | 落点 | 验收判据 |
| --- | --- | --- | --- | --- |
| T-VOL-01–10 | `scripts/volatile-config.spec.ts` | 10 | `cordis-core` 的 schema / volatile 用例 | 引用、快照、重复包装、路径约束、序列化往返 |
| T-DIFF-01–11 | `scripts/loader-config-diff.spec.ts` | 11 | `cordis-loader` 的 diff 用例 | 不执行回调、volatile 视为相等、未知字段、循环 schema 的保守比较 |
| T-LV-01–20 | `scripts/loader-volatile-update.spec.ts` | 20 | `cordis-loader` 的更新路径用例 | 引用先提交后一次事件、非法候选保留旧引用、混合更新重挂、Group/Include 下的子项 |
| T-RELOAD-01–06 | `packages/boot/app-boot/tests/config-reload.spec.ts` | 6 | `cordis-loader` 的 include 用例 | 缺文件 → 写 initial；非法文件保留好树；patch 重放；层叠 patch；schema 拒绝后保留旧配置；共享 isolate realm |

**新增用例（本方案定的验收项，编号由 M2 的实现 PR 落到对应测试文件）**：

| 编号 | 行为断言 |
| --- | --- |
| S-SCH-01 | 默认值填充：缺键 / null / required / intersect 沿 list[0] 找默认 |
| S-SCH-02 | 解析错误路径与文案：`$.` / `[i]` / `[<key>]`，消息主体与账本 S2 一致 |
| S-SCH-03 | object 非 strict 并回未知键、tuple 保留多余元素、dict 键校验 |
| S-SCH-04 | union 按序试、intersect 严格支 + 非 strict 并回、transform 的 preserve 双输出 |
| S-SCH-05 | `simplify`：等于默认不落盘、volatile 取快照值、dict / object / array / union 的递归口径 |
| S-SCH-06 | `loose` × `autofix` × `required` × 默认值的矩阵（§6.1 的表逐行一例） |
| S-SCH-07 | volatile 路径约束：祖先 volatile / 数组 / 字典值 / 字典键 / union / tuple 下的 volatile 都报错 |
| S-SCH-08 | derive 往返：`validate(raw) → to_raw()` 等于简化后的 raw；未知字段不被吞掉 |
| S-LD-01 | `validate_options` 逐条约束 + `deep` 递归 + 路径前缀；失败后树不变 |
| S-LD-02 | id 分配与复用：匿名条目形状相同 + 同父时复用旧 id（改邻居不重挂） |
| S-LD-03 | 跨树移动：目标树已占 id → 两棵树都不变；移动成功的 store / subgroup.tree 转移 |
| S-LD-04 | 树变更报告形状（U1）：create / update / move / remove 四次上报，跨树报两次 |
| S-LD-05 | 自 dispose 的 8 分支：逐个构造命中条件，断言「写 disabled」与「不写」各 4 组 |
| S-LD-06 | 观察面：`snapshot` 的 phase / error / source 在 import 失败、校验失败、激活失败、恢复后的取值 |
| S-LD-07 | `disabled` 语义：沿父链传播、group 自身恒不 disabled、父链 disabled 让子项不启动 |
| S-LD-08 | 注入合并：entry 的 `inject` 进入 fiber 的依赖（含 `{ loader: { await: true } }` 的等待语义） |
| S-LD-09 | isolate / intercept：entry 级表生效、换表后实现搬运、无引用 realm 回收、找不到实现的 warn |
| S-LD-10 | 最小重挂：只改一条 entry 的 config → 只有它的 fiber 重挂；只改 neighbors → 不重挂 |
| S-PATCH-01 | patch 顺序覆盖、`insert` 边插入边索引（后续 patch 命中 inserted 的子项）、name 不匹配跳过 |
| S-PATCH-02 | 替换 group 的 config 会 unmount 旧子项（后续 patch 命中不到）；patch 不跨 include |
| S-PATCH-03 | `apply_entry_patches` 与 `apply_patches` 结果一致（同一实现）；`PatchResult` 的 index 归属（file / patch / embedded） |
| S-PATCH-04 | `route_journal`：file 归属改 data、patch 归属改 patches、改完的索引重算 |
| S-YML-01 | YAML 1.2 core 标量（`yes` 不当布尔、`0123` 不按八进制当数字的口径按 1.2 core）与位置 |
| S-YML-02 | 语法错 / 未知 tag 报第一处错（带行 / 列）；空文档返回空；`!!js` 报不支持（带位置，`config.expression_unsupported`） |
| S-YML-03 | 未解析 alias 与「alias 在锚点前」各报一条带位置 |
| S-YML-04 | 两条写回路径的 alias 策略：`stringify_entries` 不输出 alias；`Include::dump` 对共享节点输出 anchor / alias |
| S-YML-05 | 位置映射：文件 / patch 覆盖 / patch 内嵌三支的 `get_location`；运行时改过（journal 内）的值无位置 |
| S-RES-01 | `cordis:` 内置名命中与缺失；相对路径按 `base_url` 解析；找不到报 `loader.module_not_found` 且在 `name` 位置 |
| S-RES-02 | scope：同 scope 复用解析、失败不缓存、`scope_of` 向上找项目标记 |
| S-FS-01 | `MemoryFileStore`：读 / 写 / 不存在 / 只读 / Stale 各分支；`flush()` 的 persistence 错误 |
| S-FS-02 | journal：批合并、恢复、冲突（文件赢）、「创建后立即删不留痕」、移动冲突 |
| S-FS-03 | 写前发现文件被外部改 → 重读对账再写（不覆盖别人的改动） |
| S-FS-04 | stop() 的 flush 与子树 stop；disposed 后 refresh 是 no-op |

**验收判定（M2 两个退出条件）**：① 一份含 group / include / patch / isolate 的示例配置正确装配 → 由 §9.2 的样例 + S-LD-09 / S-PATCH-01 / T-RELOAD-03 覆盖；② volatile 与惰性解析用例通过 → T-VOL / T-DIFF / T-LV 全绿 + S-SCH 全绿。

### 10.2 日志

- 走 `ctx.logger("loader")`（M1 门面），**不新增 sink**；M3 的 exporter 不管这一层。
- 文案沿用 dsh 英文句式，结构化字段单独给：`entry_id` / `name` / `path` / `file` / `pending`（例：`volatile config update failed for <id>`、`config conflict in <file>: entry <id> <reason>; file wins`、`config file <file> is read-only, <n> pending change(s) kept in memory`、`failed to write config file <file>, <n> pending change(s) kept in memory`、`config file <file> has <n> unsaved change(s)`）。
- 级别口径：读 / 解析失败 warn；冲突与写失败 error；volatile 非法候选 warn（两条：标题 + 错误）；成功的 apply / reload / unload 是 info（受 `enable_logs` 管）。

### 10.3 观测面（宿主能拿到什么）

| 面 | 形态 | 说明 |
| --- | --- | --- |
| entry 快照 | `Loader::snapshot() -> Vec<EntrySnapshot>` | id / name / group / phase / error / source / fiber 状态 |
| 单个 entry | `Loader::entry(id)` | 同上，找不到 `None` |
| fiber → entry | `Loader::locate(fiber) -> Option<EntryId>` | 沿 fiber 的父链找 entry 标记（对齐 dsh `locate`） |
| 未完成任务 | `Loader::tasks()` / `Loader::await_ready()` | import 与生命周期任务（`await` 拦截与关停前等待用） |
| 变更事件 | `loader/entry-init`、`loader/config-update`、`loader/partial-dispose`、`loader/volatile-update`、`loader/patch-context` | 见 §7.2 |
| 配置结果 | `Fiber::config_raw()`、`Fiber::config_effective()`、`Fiber::config_revision()` | 两段式的两个值与轮次（M1 已有三处，M2 语义收紧） |
| 错误 | `Fiber::error()` + `ErrorCode`（§7.3） | 五类失败都能在快照与错误里对上 |

**不做**：指标 / metrics 名字、trace span、exporter（M3 与 K13 的 exporter 一起谈）。M2 的「可观测」= 快照 + 事件 + 错误码 + 日志四件。

### 10.4 回滚观测量

回滚不需要额外指标，四个可见信号够判断：① `Include::flush()` 是否抛 `loader.persistence`（写没落盘）；② entry 快照里 `Failed` 的数量（配置 / 模块失败）；③ `loader/partial-dispose` 的频率（谁在重挂）；④ `loader/volatile-update` 是否在「只改 volatile」时出现（K11 有没有生效）。任何一条异常都能对回 §8 的具体分支。

## 11 假设、风险与未决

### 11.1 结论成立所依赖的假设（可能不成立，可证伪）

| # | 假设 | 验法 | 不成立时 |
| --- | --- | --- | --- |
| A-1 | 存在满足 §9.1 四条判据的 YAML 1.2 解析 / 序列化 crate | M2 第一步跑最小解析 spike（解析 + 位置 + tag + alias 四件事） | 换 crate；仍不行 → 自建薄解析层，或按 §11.4 把 L8 的位置降级为「文件 + 行」并记差异 |
| A-2 | 共享配置值（`ConfigValue`）能让两条写回路径的 alias 策略对齐，且不会把 entry 树 API 拖复杂 | 先实现 parse → dump 的往返（含 alias），量一下类型转换的触点 | 退到「统一展开、不输出 alias」，在 parity L8 标「改形态」并写差异 |
| A-3 | schema 数据化（`SchemaNode`）能表达真实插件配置（含递归 schema、transform） | 用 3 个真实配置形状写 derive 走通（含 `Volatile<T>` 与 `Lazy` 递归） | 加逃生口 `Schema::Custom(Rc<dyn Fn(&Value, &ResolveOptions) -> Result<Value, ValidationError>>)`；derive 仍生成数据，自定义类型走手写 |
| A-4 | `Fiber::update` 改成惰性不破坏 M1 用例（没有用例断言 pending 期立即校验失败） | 已静态核对 `crates/cordis-core/tests/*.rs`：无此类断言；实现时由全量回归守 | 若有用例依赖旧行为 → 按 K10 改断言（这是语义改准，不是放宽验收），并在 PR 里列明 |

### 11.2 风险与缓解

| 风险 | 影响 | 缓解 |
| --- | --- | --- |
| 两套校验形状（值 vs 选项）容易被调用方混用 | 报错位置 / 行为对不上 | §7.3 的口径表 + 各自一个用例组（S-SCH-02 / S-LD-01）；`ErrorCode` 分开 |
| `ScopeCell` 开了「上下文可变」的口子 | 后人不小心把别的节点也改活 | 只允许挂 entry 节点、整表替换、祖先覆盖链不可变（不变式写进 §5.3）；`Context` 的注解 API 不做可变写入；`replace_parent` 只有 `loader/patch-context` 一个调用点 |
| `volatile` 引用 + 类型擦除的复杂度 | 提交 / 比较路径出 bug 就变成「配置改了没生效」或「该重挂不重挂」 | T-LV-01–20 全移植；提交先于事件、混合更新回退两条硬规则各有用例 |
| patch / journal / 写回三处都会改同一份数据 | 漂移（写出来的文件与运行中的树不一致） | 组合算法只有一份（D-M2-21）；写前先对账（§8.3）；T-RELOAD-03 重放验收 |
| 新增 YAML 依赖与它的版本节奏 | 位置 / alias 能力随版本变化 | 判据写进 §9.1；spike 先行；把能力断言写成用例（S-YML-01–04） |
| `cordis-runtime` 多一条到 loader 的依赖 | 宿主不想用 loader 也得编它 | 两个选项：feature 关掉 `std-fs` 就不依赖 loader（runtime 的 Cargo 里 optional dep）；默认开，宿主可裁 |
| M1 文档里「update 立即校验」的表述与新语义冲突 | 读文档的人按旧语义写代码 | 附录 B 同步：契约 API-7 / API-19（§7.1）+ M1 设计文档的 update 注释 —— 归入交付段的文档同步 |
| L11 措辞与 group/include 归属在 issue / roadmap 里对不齐 | 验收时会各认一半 | §11.3 U-1 / U-2 一句确认即可；本方案按「都在 M2」的默认走 |

### 11.3 未决项（谁定、缺什么、默认怎么走）

| # | 未决 | 谁定 / 缺什么 | 默认（方案已按此写） |
| --- | --- | --- | --- |
| U-1 | issue 第 11 条只写「Loader 观察：entry 初始化 / 状态 / 错误可查询」，parity L11 的另一半是「8 分支自 dispose 判定（写回 disabled）」——两半是否都算 M2 | **已决（负责人 2026-12-18）：按 dsh 语义，两半都在 M2**；issue 第 11 条的措辞补一句即可（对外动作另批） | 已在 roadmap v0.5 §4 按两半写 |
| U-2 | `group` / `include` 的载体在 M2 落、插件包在 M3；roadmap §5 写的「group、include 插件」与 M2 工作项 5 有重叠 | **已决（负责人 2026-12-18）：归属 M2，M3 只做插件包形态**；roadmap v0.5 §5 / §9 已改 | 已落 roadmap v0.5 与 wiki D16 |
| U-3 | 契约里 API-15 / API-16 的签名（`handle.load_plugin(PluginSource, Value)`）与 loader 的 entry 树模型对不上 | CTO 在契约 v1.4 里定稿 | 改用本方案 §7.1.2 的 entry 树面；建议措辞见附录 B 第 5 条 |
| U-4 | 账本待补 S13–S19：本方案已把 S14 / S15 / S16 定掉（§6.1），**S13 / S17 / S18 / S19 要随实现补齐** | 实现者：`docs/parity-schema.md` 就地加行，且**必须与实现同批提交**（缺行不算完成） | 施工时补齐；已定的四条先落 v0.2 的行 |
| U-5 | YAML crate 的具体选型（名字 + 版本） | **已决（实现者，2026-12-18，m2_dev_yaml 的 spike）：`yaml-rust2` 0.13.2，只取解析面**；①②③ 实测通过；④ 两个候选的 emitter 都不过（不输出 anchor / alias），改由 loader 自建的 emitter 满足——本段（m2_dev_yaml 第二段，2026-12-18）已落地并实测可观察：`crates/cordis-loader/src/emit.rs` 的 `AliasPolicy` 一个开关，`tests/emit.rs` 6 条；四条判据的实测结论见 §9.1 | 判据写死；选型进 PR 描述与账本 |

### 11.4 退出条件（方案级 kill criteria）

- **issue 的 kill criteria 沿用**：若 profile 静态展开后配置行不可维护 → 评估构建期生成器（放工具链，不把条件逻辑搬回内核）。
- **若 A-1 不成立**（找不到满足四条判据的 YAML 解析器）：把 L8 的源码位置降级为「文件 + 行」（无列），在 `docs/parity.md` L8 标「改形态」并写明代价；不要为此把解析器写成半成品。
- **若 A-2 不成立**（共享值模型过重）：两条写回路径都改成「展开、不输出 alias」，L8 的 alias 策略降级为「不适用」并记差异 —— 这是可接受的语义损失（写出来的文件仍能读回同语义），但要显式记进 parity，不许默认。
- **若 `ScopeCell` 无法在不变式 1 / K1 下无痛加入**（要动父链或要重造 fiber）：退到「entry 的 isolate / intercept 变化一律走重挂」，代价是 L4 的「原地换表不改 fiber 身份」不成立 —— 此时必须重开一次设计，不硬上。
- **若两处 CTO 约定被现实推翻**（derive 合并进 sdk / FileStore 长出 fs 细节）：按 §1.3 各自的退出条件切档，并在 `AGENTS.md` §4 写清例外与代价。

## 附录 A · schema 语义对照账本 v0.2（落 `docs/parity-schema.md`）

**落点与形状**：`docs/parity-schema.md`（v0.1 起头版已在库里；v0.2 由本方案补齐「Rust 落法」列与 7 条待补的处置）。v0.1 的 12 行**逐行保留**（只加列，不改原记录），新增一列「Rust 落法」，并把 v0.1 的 7 条「待补」变成一张「待补（施工时补齐）」子表 + 三条 Rust 侧约束行。

**使用口径（写进文件头，三条）**：

1. parity 的 K10 / K11 / L1 / L3 / L12 五条里出现的 schema 语义，都必须在本表有一行；缺行说明漏了一条语义。
2. **施工时发现新差异，就地加一行**（编号往下续），不另开文档、不攒到最后。
3. 「待补」不是「以后再说」：S14 / S15 / S16 本方案已定（写进 v0.2），S13 / S17 / S18 / S19 必须随实现同批提交；缺行不算该工作项完成。

**v0.2 起头版（12 条已知语义 + Rust 落法）**

| # | 语义 | dsh 行为（要点） | 来源 | 参照用例 | 挂到哪条 | Rust 落法 |
| --- | --- | --- | --- | --- | --- | --- |
| S1 | 默认值填充 | 输入为空：required 抛 missing required value；否则取 meta.default 克隆后继续解析；intersect 自身没默认值时沿 list[0] 找；都没有就保留空值原样返回。 | index.ts:533-543 | volatile-config.spec.ts；loader-config-diff.spec.ts | K10 | `schema::resolve` 的第 3 步；默认值存 `SchemaMeta.default: Option<Value>`；「空」是 `Value::Null`（Rust 没有 undefined；缺键与 null 的区别靠 object 解析的「键在不在」判定，S5） |
| S2 | 校验失败报错 | 路径前缀 $ 起头，字段 .key、索引 [i]、符号 [Symbol()]；消息主体如 expected array but got ...。 | index.ts:218-234 | cordis-config-access.spec.ts（4 条） | K10 | `ValidationError{issues: Vec<Issue{message,path}>}`；路径元素 `Key(String) / Index(usize)`；`Display` 拼 `$.` / `[i]`；字典键路径用 `[<key>]` 替代 symbol 形态（Rust 没有 Symbol） |
| S3 | loose | schema 级开关：解析器抛错时返回 meta.default 而不是抛。 | index.ts:548-553 | loader-config-diff.spec.ts | L1 | `SchemaMeta.loose`；`resolve` 第 5 步的兜底；loose 是**节点级**，不继承 |
| S4 | autofix | 只在调用方传 autofix 时生效：属性解析失败就删掉该键、用默认值顶上（volatile 字段顶的是引用）。 | index.ts:758-771 | volatile-config.spec.ts | K11 / L3 | `ResolveOptions.autofix`；只在 object / array 的属性位置生效；volatile 字段补的是一个**新 `Volatile` 引用**（包默认值），不是普通值 |
| S5 | 未知字段保留 | object 非 strict 时把 schema 没声明的键并回结果；tuple 多出来的元素保留。 | index.ts:805-823、797-803 | cordis-loader-rc9.spec.ts | L1 / L2 | object 解析产出「声明键在前 + 未声明键按输入序」；未声明值存 `ConfigValue`（§6.7）；tuple 尾部多余元素原样保留 |
| S6 | 字典键解析 | dict 的键也过一遍 sKey 校验；strict 时跳过非法键，否则抛。 | index.ts:779-795 | — | L2 | `SchemaNode::Dict{inner,key}`；键解析走同一个 `resolve`（path 段 `<key>`）；strict 来源 = `ResolveOptions.strict` |
| S7 | union | 按 list 顺序试，第一个成功的返回；全失败抛 expected <A\|B> but got <json>，各分支错误收进 messages。 | index.ts:825-835 | — | K10 | 顺序试、首个成功即返；全失败抛 `expected <A\|B> but got <json>`；各分支错误**只进内部诊断**（debug 日志），不进 issues（对齐 dsh 不暴露 messages） |
| S8 | intersect | 每项按 strict 解析；对象 merge、标量不等报错；非 strict 时把输入里的额外键并回来。 | index.ts:837-855 | — | K10 | 各支强制 `strict=true`；object merge 是「先到先得」（已有键不被后支覆盖）；标量不等报错；非 strict 时把输入额外键并回结果 |
| S9 | transform | 先 strict 解析内层；preserve 为真只回调结果，否则同时回调「结果」和「适配后值」——后者才是回写形状。 | index.ts:857-873 | loader-volatile-update.spec.ts | L12 | `SchemaNode::Transform{inner, callback, preserve}`；callback 是 `Rc<dyn Fn(&Value) -> Result<Value, ValidationError>>`；**回写形状** = 解析产出里「可序列化值」那一份（`ordinary` 的另一路），不参与 volatile 比较 |
| S10 | simplify（回写形状） | volatile 先 .get() 解引用；与默认值 deepEqual 返回 null（等于默认的字段不落盘）；object/dict 递归且丢空值；array/tuple 逐项；intersect 各支合并；union 取第一个能解析的分支递归。 | index.ts:422-458 | loader-volatile-update.spec.ts | L12 | `schema::simplify(schema, value) -> Option<Value>`（`None` 表示不落盘，**不用 null 哨兵**，D-M2-06）；volatile 节点先取快照值再按普通字段简化；dict 的默认比较用「缺键等价于 null」的口径（对齐 dsh 的 non-strict deepEqual） |
| S11 | volatile 标记与路径约束 | volatile() 只能包一层（重复包抛 TypeError）；解析时先剥标志解析、成功再包成引用；validateVolatileSchema 要求 volatile 字段在固定对象路径上——祖先 volatile、union/tuple 成员、数组（*）、字典值（*）、字典键（<key>）下都不许再出现 volatile。 | index.ts:480-483、521-530、488-509 | volatile-config.spec.ts（10 条） | K11 | `Volatile<T>` 类型（`T: Clone+Serialize+DeserializeOwned`）；重复包在类型层写不出（`Volatile<Volatile<T>>` 编译不过），运行期仍由 `validate_volatile_schema` 兜底；路径约束逐条照搬（报错文案照抄）；包不上时按 `ValidationError`（S11 的 TypeError 对应）报 |
| S12 | schema 级 lazy | type:'lazy' 解析时走 schema.inner（延迟构造）；volatile 路径校验对 lazy 有例外，只有内层带 kSchema 才深入。 | index.ts:640-647、501 | — | K10（与「惰性配置解析」不是一回事，别混） | `SchemaNode::Lazy{build, cell: OnceCell}`；首次解析时构造并补一次 volatile 路径校验；Rust 的「惰性配置解析」（K10）是 fiber 层的行为，两者不要混称 |

**待补（施工时补齐，就地加行）——v0.2 的处置**

| # | 待补项 | v0.2 处置 |
| --- | --- | --- |
| S13 | 错误消息全文（S2 只记了路径格式） | 施工时补齐：把 `resolve` 每个失败点的消息逐条抄进表（含 `expected … but got …` / `missing required value` / `expected <A\|B> …` / `volatile fields require …`）；**另加一行记「与 JS 的差异」**：值打印用 serde_json（数字 / 转义口径不同，§6.1） |
| S14 | 内建类型取舍：date / regexp / buffer / bitset / natural / percent / function / is | **已定（§6.1）**：不做。理由：这些是 JS 值形态与表单角色的糖；配置值只来自 YAML / JSON；需要时用 `Transform` 或手写 `Schema` |
| S15 | `Schema.extend` 自定义类型支不支持 | **已定（§6.1）**：不支持；自定义类型走 `impl Schema`（编译期，无全局可变状态） |
| S16 | 元数据字段去留：hidden / collapse / role / description / deprecated / experimental / i18n / pattern / link / comment | **已定（§6.1）**：保留 default/required/volatile/loose/min/max/step/pattern/description/link/comment/hidden/deprecated/experimental/role；不做 i18n / collapse / extra / badges（M2 与 M3 都没有消费者） |
| S17 | 开关交互矩阵：loose × autofix × required × 默认值 | **已定口径（§6.1 的矩阵表）**；施工时按矩阵逐格补一行行为断言（对应 S-SCH-06） |
| S18 | 与选项校验的合并口径：`validateOptions` 的 EntryValidationError / formatIssues / formatLocation（L1）与本表的 ValidationError 是两套形状 | **已定口径（§7.3 的表）**；施工时把「两套形状不合并」的理由与两条用例（S-SCH-02 / S-LD-01）补进行 |
| S19 | strict 的触发面：谁传、什么时候为真 | **已定口径（§6.1）**：resolve 入口参数默认 false；intersect / transform.inner 强制 true；dict / tuple 的 strict 只决定「跳过还是抛 / 保留多余元素」；无 schema 级 strict 开关。施工时逐条补行 |

**v0.2 新增的 Rust 侧行（不是 dsh 语义，是本实现的约束）**

| # | 语义 | 说明 | 来源 | 挂到哪条 |
| --- | --- | --- | --- | --- |
| S20 | `Volatile<T>` 的约束 | `T: Clone + Serialize + DeserializeOwned + 'static`；快照 `Rc<T>` 不可变；只能由内核经 `VolatileHandle::assign` 换；等值按序列化后的 JSON 值比较（D-M2-05） | 本方案 §6.2 | K11 |
| S21 | `ConfigValue` 的共享语义 | `Rc` 共享保留 alias 身份；整数 / 浮点分开存（`1` 与 `1.0` 不互变，与 JS 的 number 不同）；到 schema / 插件的边界显式转 `serde_json::Value` | 本方案 §6.7 | L8、L12 |
| S22 | `simplify` 的「不落盘」表达 | `Option<Value>::None` 表示不写进文件（不是 null）；写回层据此删键 | 本方案 §6.2、D-M2-06 | L12 |

## 附录 B · 要同步的文档与改法

> 2026-12-18 已落地：B1（roadmap §4 / §5 / §9 / §11，v0.5）、B7 的 wiki 模块页与 `docs/decisions.md`（D16）（路径与编号已在 2026-12-19 收口里更正为 `wiki/decisions.md` / D17，见下）；其余按本方案分配给对应实现任务同批落地。
>
> **2026-12-19 收口**：B1–B8 全部已落，逐条对账见本节末的「B1–B8 对账（2026-12-19，m2_dev_e2e 收口）」。两处改正：① B7 说的「D16」在 `wiki/decisions.md` 已被 2026-12-18 的「M2 的范围归属」占用，M2 落地那条记为 **D17**；② 决策档案的文件是 `wiki/decisions.md`（`docs/decisions.md` 不存在）。

> 原则：改设计与路线图时同步改 `docs/*.md` 与 `wiki/`（`AGENTS.md` §5）；一个提交只做一件事（`AGENTS.md` §6）。下面每条给「改哪一句 → 改成什么」。

**B1 `docs/roadmap.md` §4（工作项缺 L8 / L10 静态 / L12，与 issue 已不一致）**

- 工作项清单按 issue #3 的 13 条顺序补齐，**新增三条**：
  - 在「group 嵌套子树…」之后加：「- [ ] YAML 方言与源码位置：YAML 1.2 core 解析；`!!js` 只识别不求值、按解析错误报（带文件与行列）；两条写回路径的 alias 策略各自对齐（L8）。」
  - 在 Patch 之前加：「- [ ] 模块解析与项目 scope：`cordis:` 内置名、按项目 scope 缓存、找不到报在 name 位置（L10 的静态部分）。」
  - 在 Loader 观察之后加：「- [ ] commit 回写与 schema simplify：运行时 config 反序列化成可写形状、volatile 引用落成普通值（L12）。」
- 第 9 条（原来把「Loader 观察」与「组合导出」写在一条）**拆成两条**：「Loader 观察：entry 初始化 / 状态 / 错误可查询（L11；含 8 分支自 dispose 判定）」与「Patch 组合算法导出：`applyEntryPatches` 等价物（带 `PatchResult`），与 L7 同一份实现（L13 的算法部分，不做 CLI）；『不启动树输出生效配置』的库级导出在 M3」。
- 交付物加一行：「schema 语义对照账本（`docs/parity-schema.md`，起头版先行、M2 期间边做边补）」。
- §5（M3）的组合导出一条补注：「（M2 已交算法 `apply_entry_patches`；M3 只做库级出口）」。
- §11 当前状态：M1 那行结尾「下一个里程碑 M2 未开始」→「M2 已立项（issue #3），技术方案 v1.0 见 `docs/tech/m2-config-loader-design-v1.0.md`」。
- 目标行「对应 parity 的 K10 / K11 / L1–L13（去掉表达式）」不用改（L9 仍未做）。

**B2 `docs/technical-design.md` §6（crate 表）**

- 表里加一行：「`cordis-core-macros` — `Config` derive（M2 只此一个宏）与（M3）`Plugin` derive；进程内 proc-macro，由 `cordis-core` re-export；不依赖任何运行时 crate。」
- `cordis-sdk` 那行改成：「`cordis-sdk` — 插件作者 API 包（**M3**；M2 的 `Config` derive 暂落 `cordis-core-macros`，插件作者 API 到 M3 才出现）。」
- `cordis-loader` 那行补：「（含 YAML 方言与源码位置、patch 组合算法导出、注入的 `FileStore` / `PluginResolver`）」。

**B3 `AGENTS.md` §3（core 的依赖边界）**

- 「`cargo tree -p cordis-core -e normal`（依赖边界：只有 std + futures trait + serde_json，无 tokio / 异步运行时 / HTTP）」→「`cargo tree -p cordis-core -e normal`（依赖边界：std + futures trait + serde / serde_json + `cordis-core-macros`；无 tokio / 异步运行时 / HTTP / fs）」。
- 工作区那句「成员为 `crates/cordis-core` 与 `crates/cordis-runtime`（依赖方向单向：runtime → core）」→「成员为 `crates/cordis-core`、`crates/cordis-core-macros`、`crates/cordis-loader`、`crates/cordis-runtime`（方向单向：`runtime → loader → core`，`core → core-macros`，`core-macros` 无运行时依赖）」。
- 常用命令加两条：「`cargo test -p cordis-loader`」「`cargo tree -p cordis-loader -e normal`（loader 不得依赖 tokio 或 fs crate）」。
- 目录结构表加两行（`crates/cordis-core-macros/`、`crates/cordis-loader/`）与 `docs/parity-schema.md`、`docs/tech/m2-config-loader-design-v1.0.md`。

**B4 `AGENTS.md` §4 不变式 6（loader 取文件的方式）**

- 原句：「内核与内核插件不得直接调 `std::fs` / `std::process` / HTTP。」→ 追加：「loader 取文件走注入的 `FileStore` 接口（默认实现 `cordis-runtime::StdFileStore`，测试用内存实现）；`cordis-loader` 里不出现 `std::fs`，本不变式不新增例外。」
- 同条补一句「配置值不进内核」？不需要 —— 保持不变式其余部分。

**B5（本方案补的同步点）`docs/embedding-contract.md` §2.3 与 §2.1**

- API-7 改签名为 §7.1.1 的五方法形态（v1.4）。
- API-15 / API-16 改成 entry 树面与观察面（§7.1.2），措辞建议：「API-15：`Loader`（`loader` 服务）+ `EntryTree` / `EntryGroup` / `Include` 的 entry 树操作；API-16：`Loader::snapshot / entry / locate / tasks / await_ready` + `loader/*` 事件 + `Include::refresh()`」。
- §2 表里补 API-18（schema）、API-21（FileStore）、API-22（PluginResolver）、API-23（patch 导出）、API-24（StdFileStore），并把「最小里程碑」列填 M2。
- 变更记录加 v1.4 一条（对应本方案的 §7.1）。

**B6（本方案补的同步点）`docs/test-baseline.md`**

- §2 / §3 的「状态」列从「待移植」改成「已移植（M2）」并写落点（`crates/cordis-loader/tests/*`、`crates/cordis-core/tests/*`）；§10.1 的 S-* 编号加进清单（先改清单再改实现，`docs/test-baseline.md` §6 的规则 3）。

**B7（本方案补的同步点）`wiki/`**

- `wiki/modules/loader-config.md`：删掉「代码未落地」这一行，改成实际落点（`crates/cordis-loader` 的模块划分 + `cordis-core::schema`），把 volatile 的「提交引用先于一次事件」与「文件赢」两条红线写进页面。
- `wiki/concepts/capabilities-parity.md`：M2 条目状态从「规划」改「已落地」。
- `wiki/decisions.md`：加一条「D16 M2 落地（2026-12-18）：实现层选择记 `docs/tech/m2-config-loader-design-v1.0.md` §7.4 的 D-M2-01–28；两处 CTO 约定按拍板单；可逆度：高（除 `FileStore` / `ScopeCell` 两条要按 §1.3 / §11.4 的退出条件走）」。
- `wiki/index.md` 若新增页面则登记（本方案不新增 wiki 页，只改现有页）。

**B8（可选）`docs/roadmap.md` §10 风险表**

- 补两行：「YAML 解析器的位置 / alias 能力不满足 L8」→ 缓解：判据 + spike 先行 + S-YML 用例；「`ScopeCell` 给上下文开了可变口子」→ 缓解：只挂 entry 节点、整表替换、父链不可变（§5.3）。

**B1–B8 对账（2026-12-19，m2_dev_e2e 收口；逐条给「已落 + 落点」）**

| 条 | 状态 | 落点 |
| --- | --- | --- |
| B1 `docs/roadmap.md` §4 / §5 / §9 / §11 | 已落 | `docs/roadmap.md`：§4 补了 L8 / L10（静态）/ L12 三条、把「Loader 观察」与「组合导出」拆成两条、交付物加 `docs/parity-schema.md`；§5 组合导出有补注；§11 状态行（v0.5 写「M2 已立项」，v0.6 已改为「M2 完成」并给两条退出条件各自的判据落点）；本卡另按 B8 补 §10 两行 |
| B2 `docs/technical-design.md` §6 crate 表 | 已落 | `docs/technical-design.md` §6：`cordis-core-macros` 一行（`Config` derive，不依赖运行时 crate）、`cordis-sdk` 行改 M3、`cordis-loader` 行补「YAML 方言与源码位置、patch 组合导出、注入的 FileStore / PluginResolver」（`cordis-runtime` 行另有 M2 的 `StdFileStore`） |
| B3 `AGENTS.md` §3 依赖边界与目录表 | 已落 | `AGENTS.md`：§3 工作区一句写全四个成员与方向（`runtime → loader → core`、`core → core-macros`）；常用命令有 `cargo test -p cordis-loader`、`cargo tree -p cordis-loader -e normal`、`bash scripts/lint-wiki.sh`（本卡加；容器里没有 make）；§2 目录表有 `crates/cordis-core-macros/`、`crates/cordis-loader/`、`docs/parity-schema.md`、`docs/tech/m2-config-loader-design-v1.0.md`，本卡把 `crates/cordis-loader/` 行与 `crates/cordis-runtime/` 行从「2 个模块 / 后续卡落地」改准成实际落地面，并加 e2e 行 |
| B4 `AGENTS.md` §4 不变式 6 | 已落 | `AGENTS.md` §4 第 6 条已含「loader 取文件走注入的 `FileStore` 接口（默认实现 `cordis-runtime::StdFileStore`，测试用内存实现）；`cordis-loader` 里不出现 `std::fs`；本不变式不为 loader 新增例外」 |
| B5 `docs/embedding-contract.md` v1.4 | 已落 | 契约 v1.4：API-7 五方法、API-15 / API-16 改准为 entry 树面与观察面、§2 表补 API-18–API-24（最小里程碑 M2）、变更记录 v1.4 多条；本卡复核 API-1–API-24 与实现签名（补了一条收口记录） |
| B6 `docs/test-baseline.md` | 已落 | `docs/test-baseline.md`：§2 / §3 的每组都有「已移植 / 不适用 / 部分映射」状态与落点，§10.1 的 S-* 编号都在清单里；本卡补齐 T-USERP / T-DUMP 两组的逐条处置，新增 §3.9（两个退出条件的判据组），并清掉「待移植」的遗留 |
| B7 `wiki/` | 已落 | `wiki/modules/loader-config.md`（实际落点、volatile 的「引用先提交后一次事件」与「文件赢」两条红线、验收落点）、`wiki/concepts/capabilities-parity.md`（M1 / M2 已落地状态）、`wiki/decisions.md` 的 **D17**（实现层选择记 D-M2-01–28、两处 CTO 约定、可逆度）、`wiki/index.md` 的决策行改 D1–D17；没有新增 wiki 页 |
| B8 `docs/roadmap.md` §10 风险表 | 已落 | `docs/roadmap.md` §10 补两行：YAML 解析器的位置 / alias 能力（缓解：判据写进 §9.1 + spike 先行 + S-YML-01–04 用例）、`ScopeCell` 给上下文开的可变口子（缓解：只挂 entry 节点、整表替换、父链不可变，用例钉住换表可见性） |

**编号更正（B7）**：B7 原文写「加一条 D16 M2 落地（2026-12-18）」，但 `wiki/decisions.md` 的 D16 已被同日的「M2 的范围归属（负责人拍板）」占用；本卡按 **D17** 落，内容即 B7 要求的那条（实现层选择记 §7.4 的 D-M2-01–28、两处 CTO 约定按拍板单、可逆度）。

## 附录 C · 交付物清单与落点

| 交付物 | 落点 | 谁交 |
| --- | --- | --- |
| M2 技术方案（本文件） | `docs/tech/m2-config-loader-design-v1.0.md` | 本卡（设计） |
| schema 语义对照账本 v0.2 | `docs/parity-schema.md` | 本卡给全文（附录 A）；交付段落盘并随实现补 S13 / S17 / S18 / S19 |
| `crates/cordis-loader`（entry 树 / patch / include / YAML / 解析 / 观察 / 文件注入） | 仓库 | 实施段 |
| `crates/cordis-core` 的 `schema` 模块 + 两段式 + `ScopeCell` / 注解 | 仓库 | 实施段 |
| `crates/cordis-core-macros`（`#[derive(Config)]`） | 仓库 | 实施段 |
| 配置与 loader 行为测试（T-VOL / T-DIFF / T-LV / T-RELOAD + S-SCH / S-LD / S-PATCH / S-YML / S-RES / S-FS） | `crates/cordis-loader/tests/`、`crates/cordis-core/tests/` | 实施段 |
| 文档同步（附录 B 的 B1–B8） | `docs/`、`AGENTS.md`、`wiki/` | 实施段（与实现同批提交） |

## 附录 D · 一页决策简报

**结论**：M2 做两件事 —— ① 配置系统：`Config` derive + schema（默认值 / 校验 / 往返 / volatile 标记）、两段式解析（raw → 依赖就绪后 resolved，依赖替换重解析）、volatile 只提交引用不重挂；② `cordis-loader`：entry 树（含 group / include / isolate / intercept / 未知字段保留）、patch（顺序 + 边插入边索引 + 组合算法唯一一份）、YAML 1.2 core + 源码位置、`cordis:` 内置名与按 scope 缓存解析、commit 回写（simplify）、拉取式热重读与最小重挂、entry 初始化 / 状态 / 错误可查询。不做：表达式与 `!!js` 求值（D9）、CLI / `--dump-config`（D14）、HMR（M3）、动态插件（可选 A）、插件分发。

**取舍**：crate 从 2 个变 4 个（加 `cordis-core-macros`、`cordis-loader`）；schema 做成数据（derive 生成数据，而非 trait object）；volatile 用 `Volatile<T>` 类型 + 类型擦除句柄；entry 节点开一块可变的 `ScopeCell`（父链仍不可变）；配置文件值用可共享的 `ConfigValue` 以对齐 alias 写回；文件读写走注入的 `FileStore`（写带 `expected` 的原子比较并写）。

**拍板点**：① issue 第 11 条是否承认「8 分支自 dispose 判定」也在 M2（默认：在）；② group / include 的载体在 M2、插件包在 M3 的归属说法（默认：如此）；③ 契约 API-15 / 16 / 7 改签名（默认：按方案 §7.1，契约 v1.4）；④ YAML crate 按四条判据选型（默认：spike 后由实现者定）。

**风险**：YAML 解析器的位置 / alias 能力（A-1，spike 先行）；共享值模型过重（A-2，退到都展开不输出 alias 并记差异）；schema 数据化表达力不足（A-3，留 `Schema::Custom` 逃生口）；两套校验形状并存易混（§7.3 已定口径）；`ScopeCell` 打开上下文可变口子（只挂 entry 节点、整表替换）。

**回退**：① 不装 Loader 插件 → 回到 M1 形态的装配，内核照常跑；② 去掉某插件的 derive → 退回 `validate / to_raw` 手写，loader 对该插件退化为全量比较（普通重挂）；③ `FileStore` 长出 fs 细节（判据：方法数 > 2 或出现重试 / 权限 / 锁 / 临时文件策略）→ 改 loader 内 `std::fs` + feature，并在不变式 6 写例外与代价；④ `ScopeCell` 无痛加入失败 → 退到「entry 的 isolate / intercept 变化一律重挂」，并重开一次设计。
