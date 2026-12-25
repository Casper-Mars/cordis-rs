# AGENTS.md — cordis-rs

> 面向在本仓库工作的 AI 编码代理与开发者。**先读这一份**，再翻设计文档与 wiki。
> 事实源：内核语义以 `docs/` 为准，接口与行为以 `crates/cordis-core` 与
> `crates/cordis-runtime` 的代码 + 测试为准。

## 1. 这是什么

用 Rust 重写 **deepseek-harness 所用 Cordis V4**（`vendor/cordis` + `vendor/loader` + 自带插件 include / group / timer / hmr / logger-console）的全部核心能力。**不是重写 dsh**（D14）。

- 不是逐行翻译 JS Cordis，不兼容现有 JS 插件。
- 单线程逻辑内核（tokio current_thread + LocalSet）+ 两级插件模型（Tier 1 原生 Rust / Tier 2 可选 Wasm Component）。
- 交付形态是一个可嵌入的 Rust 内核库；**内核不含** dsh 产品层概念。dsh 产品层第一批（批次 1：单会话竖切）已于 2026-12-25 立项为 **P1**（D21，见 `docs/roadmap.md` §0 / §1；需求文档 `docs/tech/p1-single-session-requirements-v1.2.md`，14 个需求单元 issue #88–#101，总览 #86），落**单 crate 多模块 `dsh-core`**，建在 M1–M5 之上、**不改内核既有 API**；P1 之外的 dsh 产品层仍不在范围（见 `docs/roadmap.md` §8）。
- 动态插件运行时 = **里程碑 M4**（2026-12-22 由「可选扩展 A」升为目标，D18；依赖 M3，M3 已完成）—— **M4 已完成（2026-12-23）**：**K-2 首轮复核已签（2026-12-23）：可接受（未触发）**；实现与三条退出条件已具备（2026-12-23，T10 收尾；T12 补齐 `max_instances` 上限判定与 `auto_tick` ticker 线程）：`crates/cordis-wasm` + `guest/` 独立 workspace + 17 行 W 账本缺项 0 + AC-09 零特化判据；T11 资源实测与 K-2 复核材料已交并已签（`docs/tech/m4-resource-measurement.md` §7，2026-12-23）—— 见 `docs/roadmap.md` §6 / §11 与 `wiki/modules/wasm.md`）；**插件分发与市场链路 = 里程碑 M5**（2026-12-23 升为目标，D19；CLI = `rscordis`，落本仓库；**进行中（未完成）**：已合入 `feature/cordis-rs-4` 的卡 = T1 数据层 / T2 命令面与 `wkg` 适配器 / T3 宿主接线 / T4 本地生命周期 / T5 升级回滚 / T7 registry 来源 / T8 索引与检索 / T10 发布侧（`pack` / `publish` + 真实 GHCR 端到端），**未合入** = T6 `doctor`、T9 vendored 来源——见 `docs/roadmap.md` §7）。

## 2. 目录结构

| 路径 | 职责 |
|---|---|
| `docs/technical-design.md` | 技术方案（17 章） |
| `docs/plugin-distribution.md` | 插件构建-发布-安装（Wasm Component） |
| `docs/plugins/hello.md` | Wasm 插件入门（使用示例）：写一个 helloworld 插件 → 编成组件 → 装（M4 交付态：放目录 + 配一行，没有安装器；安装器属 M5）→ 跑起来；含错误码表、权限 / 限额、热换与「不做什么」 |
| `docs/embedding-contract.md` | 内核库 API 最小契约（v1.19，只含 cordis-v4；M4 面收口到 API-50） |
| `docs/migration.md` | 迁移说明：会让既有 Rust 使用方改代码 / 改配置的变更（每条「今天 / 改后 / 使用方要做什么 / 依据」；M5 服务名口径 U5 / P19 / U6） |
| `docs/embedding-compatibility.md` | 后置背景：外壳-协议-内核 + Host Ports（不在目标） |
| `docs/roadmap.md` | 路线图 v0.13：M0–M5（目标 = cordis-v4；M1 / M2 / M3 已完成；**M4 已完成（2026-12-23）**：**K-2 首轮复核已签（2026-12-23）：可接受（未触发）**，实现与三条退出条件已具备（2026-12-23，T10 收尾；T12 补齐 `max_instances` 上限判定与 `auto_tick` ticker 线程）、T11 资源实测与 K-2 复核材料已交并已签（见 §6 / §11）；**M5 进行中（未完成）**：插件分发与市场链路 2026-12-23 由可选 B 升为目标，D19；CLI = `rscordis`，落本仓库；已合入 T1 / T2 / T3 / T4 / T5 / T7 / T8 / T10，未合入 T6 `doctor` 与 T9 vendored） |
| `docs/parity-schema.md` | schema 语义对照账本（M2，v0.2）：S1–S34 的 dsh 行为 → Rust 落法；施工时就地加行 |
| `docs/tech/m2-config-loader-design-v1.0.md` | M2 技术方案 v1.0：配置系统（schema / 两段式 / volatile）+ `cordis-loader`（§1.3 两处 CTO 约定、§6.1 schema、§7.1 契约面、附录 A 账本 / B 文档同步） |
| `docs/tech/m5-plugin-distribution-requirements-v1.6.md` | M5 需求文档 v1.6：范围、场景、18 条验收（本期 17 条，验收 5 挂起）、指标与依赖 |
| `docs/tech/p1-single-session-requirements-v1.2.md` | P1（dsh 产品层·批次 1 单会话竖切）需求文档 v1.2：§6 14 个需求单元（一单元一 issue #88–#101）、§5.4 `sdk-minimal` 39 行覆盖对照、§7 整体验收 AC-P1-01…08、§11 已拍板 |
| `docs/tech/m5-plugin-distribution-design-v1.2.md` | M5 技术方案 v1.2：插件分发与市场链路（`rscordis` 宿主 home / 包格式与载荷摘要 / 命令面与退出码 / 探针 / 索引 / 离线；验收本期 17 条） |
| `wiki/` | 知识层：改哪儿 / 别碰哪儿 / 为什么。入口 `wiki/index.md`；锚点 `路径#符号`，`make lint-wiki` 校验 |
| `scripts/lint-wiki.sh` | wiki 自检脚本 |
| `scripts/check-parity-items.sh` | 行为项差集门（方案 §9.1 / U1 口径）：从 `docs/parity.md` §9（行为项节）各组的 `K13-B<n>` / `O1-B<n>` / `T1-B<n>` / `T2-B<n>` / `H1-B<n>` / `H2-B<n>` / `H3-B<n>` / `L13-B<n>` / `K2-B<n>` / `L4-B<n>` 行抽出全部编号，与 `crates/` 里的 `#[test]` 用例名做差集（映射「组小写 + `_b<n>_` 前缀」，一个编号两条用例算命中）；差集非空即红（exit 非 0）。豁免规则按行内容判：处置「不适用」且用例列为 `—` 的行（O1-B5 / O1-B6）没有用例，不算缺项。本期 42 条编号 / 40 条有具名用例 / 2 条豁免 / 缺项 0；已接进 CI 的 `lint` job |
| `scripts/check-parity-refs.py` | 账本上游引用核对门（`docs/parity.md` ↔ pin 住的上游快照）：① 账本里的 `vendor/<路径>.ts#<符号>` 引用在快照里**文件存在**且**符号能找到**（符号按 `.` 切段、**剥掉 `//` 与 `/* */` 注释之后**按段级词法匹配、每段以单词边界出现；不要求第 2 段起是 `.member` 形态；缺文件报「文件缺失」、缺符号报「符号找不到」，都带那条完整引用；局限：成员改名后旧词仍出现在同文件别处会漏报，这是词法匹配不是符号解析）；② `vendor/README.md#<补丁 ID>` 引用在上游本地修改日志里有条目；③ 补丁 ID **双向**对齐：账本 §5 表格首列 ID ↔ 上游 `vendor/README.md` 的 `**<ID> ·` 条目，两个方向差集都报；④ **期望条数硬断言**：四个集合的条数必须等于脚本顶部常数 `EXPECTED_SRC_REFS` / `EXPECTED_README_REFS` / `EXPECTED_PARITY_PATCH_IDS` / `EXPECTED_UPSTREAM_PATCH_IDS`（当前 172 / 32 / 33 / 33，是这组数字在仓内的唯一判据；账本增删引用 / 补丁时要同步改常数；空集或偏离 → `FAIL 期望条数不符`、exit 1）。含 `..` / 绝对路径的引用直接判红不读。pin 的**唯一来源**是账本头部「上游基线：deepseek-harness `<40 位 commit>`」（解析不到 / 非 40 位就红，**不读** `.github/dsh-upstream-state.json`）；上游快照：没有本地快照时按 pin 从 raw.githubusercontent.com 取被引用的文件到临时目录（跑完即清；**429 / 5xx / 网络错误最多尝试 4 次，退避 2 / 6 / 15 秒**，404 不重试、仍按「文件缺失」判红；开跑先探 `vendor/README.md`，连它都 404 就报「pin 快照取不到（pin 错或上游不可达）」；凭据沿用 `GH_TOKEN` / `GITHUB_TOKEN` 约定，CI 的 lint step 带 `secrets.GITHUB_TOKEN`），设 `CORDIS_DSH_SNAPSHOT_DIR`（或 `--snapshot-dir`）指本地快照目录可离线跑——是 git checkout 时 HEAD 必须等于账本 pin（不一致就红并写明两个 commit），不是 git 目录只打印「未校验 pin（CI 以 pin 为准）」不误红；**按 pin 缓存离线快照**：设 `CORDIS_DSH_SNAPSHOT_CACHE_DIR`（或 `--snapshot-cache-dir`）给缓存根，`<root>/<pin>` 命中（元数据 pin / 格式版本对得上且本次要核的文件齐全）即打印「快照来自缓存（pin = …）」**离线**跑，miss 按 pin 取、成功后把取到的文件写回（只覆盖带本脚本 `.cordis-dsh-snapshot.json` 的旧快照，不删别的目录；缓存根落在仓库内直接红），CI 用 `actions/cache`（key 含 `--print-pin` + `--print-refs-digest` 的 pin / 被引用文件摘要 + 快照格式版本 v1），缓存绝不进仓库；取不到上游就红不静默跳过。只读仓库（跑完 `git status` 干净）、不依赖 cargo；已接进 CI 的 `lint` job 与 `make check-parity-refs` |
| `scripts/check-wasm-parity-items.sh` | M4 的 W 编号差集门（方案 §10.1 的语义对拍账本）：从 `docs/parity.md` §10 的 17 行（W-01–W-17）判定列抽 W-M4 编号，与 `crates/` 里的 `#[test]` 具名用例做差集（W-M4-<nn> → `w_m4_<nn>_` 前缀；边界行 W-16 / W-17 按 `w_16_` / `w_17_`）；行数必须 17、`#[ignore]` / `#[cfg]` 包住的用例不算命中；缺项非空即红。本期 17 行 / 有具名用例 17 / 缺项 0；已接进 CI 的 `lint` job 与 `make check-wasm-parity` |
| `scripts/check-ac09-kernel-zero-specialization.sh` | AC-09 / W-M4-09 判据（内核零特化）：原 workspace 的 `cargo tree -p cordis-core` / `-p cordis-loader`（含开发依赖）里没有 wasmtime / cordis-wasm；再在 `mktemp -d` 的临时副本里把 `crates/cordis-wasm` 整个移掉（runtime 的 `wasm` feature / 可选依赖 / 示例面一并去掉）后跑 `cargo test -p cordis-core -p cordis-loader`，仍绿；可复跑（不写仓库、不改 Cargo.lock）；已接进 CI 的 `lint` job 与 `make check-ac09` |
| `scripts/check-deps.sh` | 依赖边界门：§5.2 三条 tree 断言（core / cordis-core-macros / loader 的正常依赖无 tokio / 异步运行时 / HTTP / fs crate；macros 只有 syn / quote / proc-macro2 / unicode-ident）+ M3 的插件包 tree 断言（`cordis-plugin-timer` 与 `cordis-plugin-logger-console` 同口径；timer：时间只从注入的 `TimerDriver` 来，不变式 6 的 Clock 条款；`cordis-plugin-group` / `cordis-plugin-include` 两个薄壳只到 `cordis-loader`，且 loader 不得反向依赖它们；`cordis-plugin-hmr` 只到 `cordis-core` / `cordis-loader` / `cordis-plugin-timer` / `serde_json`，监听走注入的 `WatchDriver`、不碰文件系统）+ §9.1 的 grep 一条（`std::fs` / `std::process` / `std::net` 只命中 `crates/cordis-runtime/`）+ §9.1 的 **`notify` 反向断言**一条（T7 / API-32：`cargo tree -i notify -e normal,dev` 只列出 `cordis-runtime`，另外 8 个成员的正常与**开发**依赖树里都不出现 `notify`）+ M4 §9.1 的 **`wasmtime` 两条**（反向只到 `cordis-wasm` 以及开了 `wasm` feature 的 `cordis-runtime`；`cordis-core` / `cordis-loader` 的依赖树含开发依赖里没有它；脚本实际 PASS **15** 条） |
| `crates/cordis-core/` | 内核 crate（对象模型 + 服务表 + 事件总线 + `schema` 引擎）：`src/` 13 个模块（含 `schema/`）+ `tests/` **20 个用例文件**（api_signatures / config_diff / context_seam / derive_config / effect_lifecycle / events / failure_isolation / fiber_state / inject_intercept / internal_events / liveness / logger_exporter / ownership / plugin_events / reentrant / schema / scope / services / volatile_config / waits）+ `tests/support/` 测试驱动（实现 `LocalSpawner`）：行为基线 T-LIFE-* / T-VOL-* / T-DIFF-* / S-SCH-* / S-*、签名用例、句柄释放与驱动不变量 |
| `crates/cordis-core-macros/` | `#[derive(Config)]` 派生宏（proc-macro；只依赖 syn / quote / proc-macro2，不依赖 core）：生成 `impl Schema` + `impl Config`（schema / validate / to_raw / volatile_refs）；由 `cordis-core` 的 crate 根与 `schema` 模块 re-export；crate 根同样 `#![deny(missing_docs)]` / `#![deny(missing_debug_implementations)]` / `#![forbid(unsafe_code)]` |
| `crates/cordis-loader/` | 装载层 crate（M2，已全部落地）：`src/` 17 个模块 + `lib.rs`（`fs` / `resolve` / `value` / `yaml` / `emit` / `locate` / `isolation` / `group` / `include`（其下的 `journal` 子模块）/ `entry` / `tree` / `events` / `observer` / `loader` / `patch` / `compose` + `util`）+ `tests/` 21 个用例文件（树 / 组 / include 与 journal / patch / YAML / emit / locate / entry / 错误码 / isolate / 观察面 / 自 dispose / volatile 更新 / value / fs / resolve / 组合导出 / 重装入口）：`FileStore` 注入接缝（API-21）、`PluginResolver` / `StaticResolver` / `cordis:` 内置名（API-22）、entry 树与 8 分支自 dispose（API-15 / API-16）、`cordis:group` / `cordis:include` 载体、YAML 1.2 core 与源码位置、patch 组合算法与归属索引（API-23，`cargo tree -p cordis-loader -e normal` 无异步运行时 / fs crate）、**库级组合导出** `compose_entry`（API-27，不启动树就把生效配置打平出来：include 递归 + patch 层叠 + `disabled` 沿父链，`!!js` 带位置报错、成环报加性码 `loader.compose_cycle`）、**重装入口** `EntryTree::reload_entry` / `reload_entry_with` 与 `Entry::current_factory`（API-26：按 entry id 用当前选项重挂一条、只动这一条；取产物 → 发 `loader/partial-dispose(active = true)`（与 `Entry::update` 第 6 步同条件：重装前真有存活 fiber 才发）→ 先摘根 fiber 句柄再停旧实例 → 走 `Entry::update` 第 7 步那同一个 `Entry::init` 装新实例（没有存活 fiber ⇒ 差异比较不成立，选项没变也重装一次）→ 等新实例收敛；`loader/patch-context` 照发、**不落 `unload` 日志**（句柄已摘，`self_dispose` 第 3 条提前返回）；`ReloadOutcome` 记 `from` / `to` / `previous` / `current`，停用的行记 `to = Disabled`、装不上的错误在 `current`） |
| `crates/cordis-plugin-logger-console/` | logger-console 插件包（M3，API-30，`publish = false`）：`NAME = "logger-console"` / `ConsoleExporter`（`Exporter` + `Plugin` 两种用法）/ `ConsoleConfig` / `LabelConfig` / `LogWriter`（输出走注入的 writer，不碰 stdout）；`render` / `render_with_previous` 是纯函数（`show_diff` 的上一时间显式传入、记账在 `export`）（O1-B1–B4 的用例在 `tests/console.rs`；内核那半的 K13-B1–B7 在 `crates/cordis-core/tests/logger_exporter.rs`） |
| `crates/cordis-plugin-group/` | group 插件包（M3，API-31，`publish = false`，薄壳只依赖 `cordis-loader`）：`NAME = "group"` / `factory() -> Rc<dyn PluginFactory>` 转发 `cordis_loader::group::group_factory()`（与内置名 `cordis:group` 同一份实现，不另写装配逻辑，D-M3-02）；`cordis:group` 内置名继续可用；名字等价用例 `tests/names.rs`（按注册名 `group` 与按内置名装上，树形状 / 配置生效值 / 子项装载次数逐项相等 + 源码断言转发） |
| `crates/cordis-plugin-include/` | include 插件包（M3，API-31，`publish = false`，薄壳只依赖 `cordis-loader`）：`NAME = "include"` / `factory() -> Rc<dyn PluginFactory>` 转发 `cordis_loader::include::include_factory()`（与内置名 `cordis:include` 同一份实现，D-M3-02）；`cordis:include` 内置名继续可用；名字等价用例 `tests/names.rs`（注册名与内置名读同一份文件，树形状 / 配置生效值 / 子项装载次数逐项相等 + 源码断言转发） |
| `crates/cordis-runtime/tests/e2e.rs` + `tests/fixtures/m2-e2e/` | **M2 退出条件 ① 的示例装配**：一份 `cordis.yaml`（`cordis:include` 行 + `group: true` 子树 + 两条 patch 覆盖 + `isolate` 行 + `disabled` 行）+ 它引用的 `demo-plugin.yaml`，按 §9.2 的宿主接线顺序在 `Runtime` 上装配，断言树形状 / fiber 状态 / 生效配置，再走一次 `Include::refresh()` 与 §9.2 第 6 步的关停顺序（库内 fixture，不引 CLI） |
| `crates/cordis-runtime/` | 执行器 crate（`src/` 6 个模块 + `lib.rs`）：`Runtime` / `RuntimeBuilder` / `RuntimeHandle`（API-9、API-10）、`RuntimeConfig`（API-11）、Logger 门面的 sink 接线与 `log_level` 阈值、`StdFileStore`（API-24，feature `std-fs`，本仓库唯一依赖 tokio 与唯一直接碰 `std::fs` 的地方）、**两个宿主能力的默认驱动**（API-32，M3 / T7，都靠注入交给插件）：`TokioTimerDriver`（`impl cordis_plugin_timer::TimerDriver`，真时钟：单调毫秒 + tokio `time` 的到点任务投到内核线程；只用已有 feature `rt` / `sync` / `time`）与 `StdWatchDriver`（`impl cordis_plugin_hmr::WatchDriver`，真文件系统事件：`notify` 后台线程 → `tokio::sync::mpsc` 搬回内核线程再调 sink，忽略规则复用 hmr 的 `matches_ignore_rules`；feature `std-watch` 默认开，关掉后整块不编、`notify` 也不再是依赖）；两个驱动没有 `RuntimeHandle`（构造入口 `::new()`），内核执行器从「正在驱动」的上下文取得（查不到就回错，不 panic）；驱动记的执行器是 **`Weak<LocalSet>`**（强引用会与到点任务成环、Drop 掉 Runtime 后永不释放）；`tests/` **11 个用例文件**（api_signatures / e2e / exec / file_store / hello / log_level_exporter / logging / timer_driver / watch_driver / **m3_smoke** / **wasm_smoke**）+ `examples/wasm_host.rs`（M4 §9.3 九步的最小示例宿主，`required-features = ["wasm", "std-fs"]`）+ `src/timer_driver.rs` 2 条单测（引用不成环 / cancel 会 abort）+ `tests/support/` + `tests/fixtures/{m2-e2e,m3-smoke}/`；`m3_smoke.rs` 是 **M3 库内 smoke**（方案 §8.6 / §9.2 / §9.4）：五个插件包按规范名 `group` / `include` / `timer` / `logger-console` / `hmr` 从配置行装起来（宿主把手控 `ManualClock` / `ManualWatchDriver` 与 `LogWriter` 放进解析器登记的工厂），覆盖 AC-01（五行 Active、`loader.module_not_found` 零条）/ AC-14（改一次只重载 `row-b` 那一行）/ AC-15（`TimerLedger.pending == 0`、`WatchHandle::closed()` 为真、清理记录齐全）；e2e / file_store / m3_smoke 按 `std-fs`、watch_driver 按 `std-watch` 门起来；`wasm_smoke.rs` 是 **M4 / T10 的 §9.3 九步 smoke**（按 `wasm` + `std-fs` 门起来、默认不编；两条 entry 收敛 → 热换 0.2.0 → 0.3.0 trap 装回 → 关停四类登记为 0；跑法 `cargo test -p cordis-runtime --features wasm --test wasm_smoke`） |
| `crates/cordis-plugin-timer/` | timer 插件包（M3，API-28，`publish = false`，只依赖 `cordis-core`）：`NAME = "timer"` / `TIMER_KEY` / `TimerPlugin::new(driver)` / `TimerService`（`timeout_once` / `timeout` / `interval` / `interval_callback` / `debounce` / `throttle` / `ledger`；调度挂在调用方给的 `Context` 的 fiber 上，注册即 effect）/ `Scheduled`（`is_disposed` / `dispose` / `trigger`）/ `Interval`（`next` / `close`）/ `TimerLedger`（`pending` / `fired` / `disposed_reads`）/ `TimerDriver`（`now` / `schedule` / `cancel` / `set_sink`）/ `ManualClock`（`advance` / `pending` / `scheduled_at`）；释放顺序「先置 disposed 再取消」、回调先摘表再执行、回调 panic 兜住记 `timer` warn 并继续排 tick；`src/` 5 个模块（lib / driver / read / service / plugin）+ `tests/` **2 个用例文件**（timer 27 条：T1 / T2 十条编号 + AC-02/03/04 + §8.1 失败路径 + 结构评审第 3 / 4 轮的 8 条回归用例；realtime 1 条真时钟等价用例）；时间源不进内核（不变式 6），真时钟驱动本体在 `cordis-runtime`（T7） |
| `crates/cordis-plugin-hmr/` | hmr 插件包（M3，API-29，`publish = false`，正常依赖只到 `cordis-core` / `cordis-loader` / `cordis-plugin-timer` / `serde_json`）：`NAME = "hmr"` / `HmrPlugin::new(watch, artifacts)`（`inject = [loader, timer]`）/ `HmrConfig`（`root` / `debounce_ms` / `ignored`，默认 `["."]` / `100` / `["**/node_modules", "**/.git"]`）/ `WatchDriver` / `WatchHandle` / `WatchRequest` / `WatchEvent` / `WatchError` / `ManualWatchDriver` / `ArtifactIndex` / `ArtifactOwner` / `ArtifactId` / `StaticArtifactIndex` / `ReloadRecord` / `ReloadStatus` / `change_event` / `reload_event`；链路：监听（注入的 `WatchDriver`）→ timer 的 debounce 收敛 → 两条通道分类（配置改动走现成的 `Include::refresh()` 不产生记录；产物改动 → `ArtifactIndex::owners` → `loader.snapshot()` 映射 entry → `tree.reload_entry`）→ 一次 `hmr/reload`；失败回滚两条路（取产物失败不碰旧实例；激活失败用换产物前记下的 `entry.current_factory()` 走 `reload_entry_with` 装回，装回也失败只告警）与 `hmr.watch` / `hmr.artifact` / `hmr.reload` 三个加性错误码（`cordis-core/src/error.rs`）；`src/` 6 个文件（lib / config / watch / artifact / record / plugin）+ `tests/` **3 个用例文件**（h1 7 条 / h2 7 条 / h3 7 条 = 21 条：H1–H3 的 16 条编号用例 + AC-11 / 配置通道 / 批次 panic 收口 / 路径 A 的 `Failed` 前置 / 子树产物探测各 1 条；`src/watch.rs` 另有 2 条忽略规则匹配单测）+ `tests/support/` 最小执行器与测试插件；批次是一条常驻 worker effect（`hmr.batch`，节点数恒为 1，panic 只丢一批）、路径 A/B 先按 `EntryTree::import` 探产物再走 `reload_entry`） |
| `crates/cordis-runtime/examples/hello.rs` | **hello plugin 示例**：一份 hello plugin 定义（声明依赖 `hello.formatter` / 提供 `hello.greeter` 服务 / 监听 `hello/ping` 事件 / 卸载清理 effect）+ `run()` 走完「建 Runtime → 装载 → 补依赖 → 触发事件 → 卸载 → 关 Runtime」；`cargo run -p cordis-runtime --example hello` 打印观察面；`tests/hello.rs` 用 `#[path]` 收它进来做断言（卸载后监听 0 条、effect 清空、服务退出表、清理闭包写了日志） |
| `crates/cordis-wasm/` | Wasm Component 动态插件后端（M4，`publish = false`，wasmtime 唯一的引入方）：`src/` 18 个模块（`adapter`（`WasmPlugin`：四阶段 / 宿主 import 绑定 / 清理 1:1 / 故障）/ `engine`（`Engine` + 每实例 `Store` + `Linker` + limiter 常量）/ `config` / `limits` / `fault` / `manifest` / `validate` / `capability` / `contract` / `event` / `timer` / `registry`（实例账本 + `wasm` 服务）/ `host` / `resolver`（`WasmResolver`）/ `factory`（`WasmPluginFactory`）/ `artifact` / `host_plugin` / `lib`）+ `wit/cordis-plugin.wit`（契约包 `cordis:plugin@0.1.0`）+ `build.rs`（fixture 目录常量 `CORDIS_WASM_FIXTURE_PATH`，默认 `tests/fixtures/`，CI 用 `CORDIS_WASM_FIXTURE_DIR` 覆盖）+ `tests/` **10 个集成用例文件**（`adapter.rs` = AC-01 / AC-04 / AC-10 / AC-12 与 W-03 的垂直切片；`services.rs` = W-M4-02 类型化服务；`dynamic.rs` = W-M4-13 动态服务桥与 W-15–W-17；`events.rs` = W-M4-03 事件双向桥；`failures.rs` = W-M4-06 / W-M4-07 四类失败与隔离；`timers.rs` = W-M4-05；`reload.rs` = W-M4-08a · b 热换回滚；`parity.rs` = **W-M4-11 的 14 条原生 / 动态对拍用例**（W-01–W-14，六条成对跑）；`host.rs` / `resolver.rs` = 宿主骨架与解析）+ `tests/fixtures/` **19 份**提交的最小组件目录（`hello` / `fail-configure` / `early-dispose` / `greeter-{provider,consumer}` / `timer-guest` / `dyn-*` 八份 / `event-{guest,listener}` / `fail-guest` / `reload-{provider,trap}`）；WIT 的 guest world 与导出胶水由 `guest/cordis-plugin-sdk` 的 `build.rs` 按清单生成 |
| `guest/` | **guest 侧独立 workspace**（M4 方案 §9.2 / D-M4-09；**不进宿主 workspace 的 members**）：`cordis-plugin-sdk/`（四阶段 `Plugin` trait、`Ctx`（`log` / `effect` / `on` / `emit` / `timer`）、`Config::parse`、`export_plugin!`、`build::generate_world` 的 world + 胶水生成；只依赖 `wit-bindgen` / `serde` / `serde_json`）+ **19 份组件夹具**（`hello`（AC-12 底本）/ `fail_configure`（W-03）/ `early_dispose`（提前注销 + 激活失败回滚）/ `greeter_{provider,consumer}`（W-M4-02）/ `timer_guest`（W-M4-05）/ `dyn_{definition,provider,consumer,provider_alt,consumer_alt,alpha,value_provider,value_consumer}` + `wit/` 三份动态接口（W-M4-13）/ `event_{guest,listener}`（W-M4-03）/ `fail_guest`（四类失败）/ `reload_{provider,trap}`（热换 0.2.0 / 0.3.0）），**每份都只依赖 `cordis-plugin-sdk`**（AC-10）；按 `wasm32-wasip2` 编（`cargo build --release --target wasm32-wasip2`），产物由 `scripts/build-guest-fixtures.sh` 落成 `crates/cordis-wasm/tests/fixtures/`（19 个插件目录） |
| `crates/cordis-plugin-store/` | 插件分发**数据层**（M5，`publish = false`，只依赖 `cordis-loader` / `sha2` / `wasmparser` / `wasm-encoder` / `semver` / `serde_json`；不含 tokio / wasmtime / HTTP / 子进程）：`src/` 9 个模块（`home`（`--home` > `CORDIS_HOME` > `$HOME/.cordis` 与 home 布局）/ `lock`（`cordis.lock`：`active` / `previous` / `installed` / `last_failure`，原子重写、键序固定）/ `entries`（托管 entry 树 `plugins.yaml`，写回只改 `disabled`）/ `package`（`cordis.manifest` 自定义段的读 `Package` 与写 `embed_manifest`、**载荷摘要** `sha256(去掉该段后其余字节)`、尺寸上限）/ `check`（结构检查 D1–D10，只报不改）/ `index`（`index.json` v1 容错解析、`index-sources.yaml` 与缓存读写）/ `error`（`plugin.*` 码）/ `storage`（`write_atomic`：临时文件 + fsync + rename）/ `lib`）+ `tests/` 6 个用例文件（`home` / `lock` / `entries` / `package`（M5-U02 清单段往返与两次 pack 字节一致 / M5-U03 缺段多段超大非 UTF-8）/ `check` / `index`（M5-U07 容错））；**读写只有这一份实现**，`rscordis` 只消费 |
| `crates/rscordis/` | 插件分发 CLI + 宿主二进制（M5，`src/main.rs` 是 `[[bin]] rscordis`，`src/lib.rs` 给测试用）：`src/` 15 个模块 / 文件（`cli`（§7.1 命令面与全局开关 `--home` / `--json` / `--offline` / `--verbose` / `--version` / `--insecure-http`）/ `commands`（**唯一一张**命令分发表 `COMMAND_TABLE` + `dispatch`）/ `error`（§7.3 的 `plugin.*` 码表与退出码映射）/ `output`（`--json` 外壳 schema 1）/ `host`（`rscordis` 无子命令起宿主：两条 `cordis:include` 根 + `StoreResolver` 按名解析 + 契约面 + 信号关停）/ `probe`（启用前的最小宿主探针）/ `resolve`（§7.1 的 `<spec>` 解析顺序与 `host.yaml`）/ `lifecycle`（`add` / `remove` / `enable` / `disable` / `list` / `upgrade` / `upgrade --rollback`）/ `index` / `index_fetch` / `index_cli`（`search` / `info` / `index add\|remove\|list`）/ `tools`（`wkg` 适配器：`Transport` / `WkgTransport` / 超时 120 s / §7.3 转译；版本线 `0.16.x`）/ `publish`（`pack` 嵌清单段 + 载荷摘要，`publish` = `wkg oci push` + 打印 `index_entry`））+ `tests/` 15 个用例文件（`cli` / `error_codes` / `host` / `host_contract` / `host_signals` / `local_install` / `registry_install` / `verify` / `upgrade` / `resolve` / `tool` / `tool_env` / `index_search` / `pack_publish` / `e2e_ghcr`（`#[ignore]` + `CORDIS_E2E_GHCR=1`，真推 GHCR 再装一遍））+ `tests/support/`（临门夹具与假 `wkg` 脚本） |
| `Makefile` / `rust-toolchain.toml` / `.github/workflows/ci.yml` | 人用的 make 入口、工具链 pin、CI（lint / test / wasm 三个 job；lint 里有 rustfmt / clippy / doc / lint-wiki / check-deps / check-parity-items / check-parity-refs / check-wasm-parity-items / check-ac09-kernel-zero-specialization；wasm job 里有 guest 构建、`cargo test -p cordis-wasm`、`wasm_smoke` 与 `wasm_host` 示例运行） |
| `AGENTS.md` | 本文件：Agent/贡献者导航与规则 |

## 3. 常用命令

**agent 直接跑 cargo**（在仓库根执行即可，不需要 `make`）：

```bash
cargo fmt --all -- --check                              # 风格门：rustfmt 默认风格（仓库不放 rustfmt.toml）
cargo clippy --workspace --all-targets -- -D warnings   # lint 门：warning 也当红
cargo doc --workspace --no-deps                         # 文档门：rustdoc 断链会红
cargo build --workspace                                 # 构建各 workspace 成员的 lib 单元（拒绝项：`missing_docs` / `missing_debug_implementations` / `forbid(unsafe_code)`，见本文件 §3 末尾）；示例与测试不在这条里编
cargo build --workspace --all-targets                   # 连示例与测试一起编译（hello 示例的编译面就是这条；`cargo test --workspace` 也会编它）
cargo test -p cordis-core                               # 行为基线（T-LIFE-* / S-*）、签名用例（API-*）、句柄释放（ownership）与驱动不变量（liveness）
cargo test -p cordis-runtime                            # 执行器（S-EXEC / S-FAIL-02）、签名用例、hello 示例与 M2 退出条件 ① 的示例装配（tests/e2e.rs）
cargo test --workspace                                  # 全量回归：core + core-macros + loader + plugin-* + runtime 的用例与 doctest
cargo run -p cordis-runtime --example hello             # hello plugin 示例：装载 → 触发事件 → 卸载 → 打印清理观察面
bash scripts/check-deps.sh                              # 依赖边界门（实际 PASS 15 条）：core / core-macros / loader 与 M3 插件包（timer / logger-console 只到 core；group / include 薄壳只到 loader；hmr 只到 core / loader / timer / serde_json）的正常依赖无 tokio / 异步运行时 / HTTP / fs crate，std::fs / std::process / std::net 只命中 crates/cordis-runtime/，notify 只出现在 cordis-runtime 的依赖树里（反向断言连开发依赖一起看：`-e normal,dev`），wasmtime 只出现在 cordis-wasm 的树里（核心 / 装载层含开发依赖里没有）（§5.2 三条 tree + M3 插件包 tree 八条 + §9.1 的 grep 一条 + notify 反向断言一条 + M4 §9.1 的 wasmtime 两条；需要 cargo）
cargo test -p cordis-plugin-store -p rscordis           # M5：数据层（home / 锁 / 条目 / 包段与载荷摘要 / 结构检查 / 索引）与 CLI + 宿主的用例（默认不含 `#[ignore]` 的 e2e）
cargo test -p rscordis --test e2e_ghcr -- --ignored     # M5 / 验收 2：真推 GHCR 再干净 home 装一遍（需 CORDIS_E2E_GHCR=1 + wkg 0.16.x + ghcr.io 凭据，见 docs/plugin-distribution.md §5.10）
cargo test -p cordis-wasm                               # M4：cordis-wasm 的集成用例（真组件；fixture 默认 crates/cordis-wasm/tests/fixtures/，CI 用 CORDIS_WASM_FIXTURE_DIR 指到刚构建的产物）
cargo test -p cordis-wasm --test parity                 # M4 / T10：W-M4-11 的 14 条原生 / 动态对拍用例（W-01–W-14，六条成对跑）
bash scripts/build-guest-fixtures.sh                    # guest 独立 workspace 按 wasm32-wasip2 编组件并落成 fixture（前置：rustup target add wasm32-wasip2）
cd guest && cargo build --release --target wasm32-wasip2   # guest 侧构建（独立 workspace，不在宿主 members 里）
cd guest && cargo test -p cordis-plugin-sdk             # guest SDK 的宿主侧单测
cargo test -p cordis-runtime --features wasm --test wasm_smoke   # §9.3 九步的库内 smoke（两条 entry → 热换成功 / 失败装回 → 关停四类登记为 0）
cargo run -p cordis-runtime --features wasm --example wasm_host  # §9.3 九步的示例宿主（终端出现 helloworld；热换 0.2.0 / 0.3.0 trap 装回；第 9 步计数行）；干净 checkout 要先跑上面那条 `bash scripts/build-guest-fixtures.sh` 预置 `guest/hello/hello.wasm`（`guest/.gitignore` 的构建产物，不进仓库）
bash scripts/check-wasm-parity-items.sh                 # M4 的 W 编号差集门：docs/parity.md §10 的 17 行 ↔ crates/ 里的 W-M4 具名用例（本期 17 行 / 缺项 0）
bash scripts/check-ac09-kernel-zero-specialization.sh   # AC-09 / W-M4-09 判据：移掉 cordis-wasm 后 cordis-core / cordis-loader 的构建与既有测试仍绿、cargo tree 无 wasmtime
cargo test -p cordis-loader                             # loader：entry 树 / patch / include / YAML / 解析 / 观察
cargo tree -p cordis-loader -e normal                   # 依赖边界：loader 不得依赖 tokio / 异步运行时 / HTTP / fs crate
cargo test -p cordis-plugin-timer                       # timer 插件包：T1 / T2 十条行为项用例 + AC-02/03/04 + §8.1 失败路径（手控时钟）
cargo test -p cordis-plugin-group                       # group 插件包：按注册名 group 与按内置名 cordis:group 的名字等价（tests/names.rs）
cargo test -p cordis-plugin-include                     # include 插件包：按注册名 include 与按内置名 cordis:include 的名字等价（tests/names.rs）
cargo test -p cordis-plugin-hmr                       # hmr 插件包：H1–H3 十六条编号用例 + AC-08/09/10/11 与配置通道（手控时钟 / 手控监听；tests/{h1,h2,h3}.rs）
cargo tree -p cordis-plugin-hmr -e normal             # 依赖边界：hmr 插件包只到 core / loader / timer / serde_json，不得依赖 tokio / notify / 异步运行时 / HTTP / fs crate
cargo tree -p cordis-plugin-timer -e normal             # 依赖边界：timer 插件包只到 core，不得依赖 tokio / 异步运行时 / HTTP / fs crate
bash scripts/check-parity-items.sh                       # 行为项差集门：docs/parity.md §9 的行为项编号 ↔ crates/ 里的编号用例（组小写 + _b<n>_ 前缀）；差集非空即红；本期 42 条编号 / 缺项 0
python3 scripts/check-parity-refs.py                    # 账本上游引用核对门：docs/parity.md 的 vendor/...#符号 引用与 §5 补丁 ID ↔ pin 住的上游快照（期望条数见脚本顶部常数 EXPECTED_SRC_REFS / EXPECTED_README_REFS / EXPECTED_PARITY_PATCH_IDS / EXPECTED_UPSTREAM_PATCH_IDS，当前 172 / 32 / 33 / 33，不符即红）；没有本地快照时按 pin（账本头部「上游基线」）从上游取（429 / 5xx / 网络错误重试 4 次、退避 2 / 6 / 15 秒；404 不重试仍判文件缺失；取不到上游仍 exit 非 0，判据不放宽），离线加 CORDIS_DSH_SNAPSHOT_DIR=<本地快照目录>（是 git checkout 时校验 HEAD==pin），或加 CORDIS_DSH_SNAPSHOT_CACHE_DIR=<缓存根> 走按 pin 缓存（<root>/<pin> 命中即离线跑，miss 取完写回，缓存不进仓库）；不需要 cargo
cargo test -p cordis-runtime --test m3_smoke            # M3 库内 smoke：五行按名字起树（AC-01）→ 改一次只重载一行（AC-14）→ 关停全清（AC-15）
cargo run -p rscordis -- --home <dir>                   # M5 / T3：`rscordis` 无子命令起宿主（§5.5 的十步：两条 `cordis:include` 根 `user` / `managed` + `StoreResolver` 按名解析 + 契约面空事件表 / 无服务绑定 / `dynamic_services = false`）；SIGINT / SIGTERM → `shutdown_timeout(5s)` → 退出 0；`<dir>` 是 home（`cordis.yaml` / `plugins.yaml` / `cordis.lock` / `plugins/<name>/<version>/`），用例在 `crates/rscordis/tests/host*.rs`
make lint-wiki                                          # 仓库根 wiki/ 与 wiki/index.md 锚点存活（不需要 toolchain）
bash scripts/lint-wiki.sh                               # 同上，容器里没有 make 时直接跑脚本
git log --oneline -10
```

工具链：`rust-toolchain.toml` 固定 channel 与 clippy / rustfmt 组件，MSRV 记在
`[workspace.package].rust-version`。CI 在 `.github/workflows/ci.yml`（`lint` job：rustfmt /
clippy / doc / `make lint-wiki` / `bash scripts/check-deps.sh` / `bash scripts/check-parity-items.sh` /
`python3 scripts/check-parity-refs.py` / `bash scripts/check-wasm-parity-items.sh` / `bash scripts/check-ac09-kernel-zero-specialization.sh`；
`test` job：build / test；`wasm` job：装 `wasm32-wasip2` → `scripts/build-guest-fixtures.sh` → `guest` 的 SDK 单测 → `cargo test -p cordis-wasm`（`CORDIS_WASM_FIXTURE_DIR` 指到刚构建的产物）→ `wasm_smoke` → `examples/wasm_host` 跑一遍，缺 target 时按 §9.2 跳过并记 warning），在 push 到 main 与 pull_request 上触发，
工具链由 `rust-toolchain.toml` 驱动（workflow 里不写版本号）。

**`Makefile` 是给人用的**（`make build` / `test` / `fmt` / `fmt-check` / `clippy` / `doc` /
`lint` / `ci` / `lint-wiki` / `check-deps` / `check-parity` / `check-parity-refs` / `check-wasm-parity` / `check-ac09`；`lint` = wiki + fmt-check + clippy + doc，
`ci` = lint + check-deps + check-parity + check-parity-refs + check-wasm-parity + check-ac09 再串 build + test，与 `.github/workflows/ci.yml` 的 `lint` job 同一组门），
需要一个有 cargo 的环境；agent 不用它（直接跑上面的命令）。

工作区：仓库根 `Cargo.toml` 是 workspace，成员为 `crates/cordis-core`、`crates/cordis-core-macros`、`crates/cordis-loader`、`crates/cordis-runtime`、`crates/cordis-plugin-group`、`crates/cordis-plugin-include`、`crates/cordis-plugin-logger-console`、`crates/cordis-plugin-timer`、`crates/cordis-plugin-hmr`、`crates/cordis-plugin-store` 与 `crates/rscordis`（共 11 个；M5 的两个新成员只向下到 loader / 已有的 crate，store 的依赖树里没有 tokio / wasmtime / HTTP / 子进程；方向单向：`runtime → loader → core`，`core → core-macros`，group / include 两个薄壳 `→ loader`，timer / logger-console 两个插件包 `→ core`，hmr 插件包 `→ core + loader + timer`（三个下层都不反向依赖它），`runtime` 另出两条单向边 `→ cordis-plugin-timer`（始终）与 `→ cordis-plugin-hmr`（feature `std-watch` 打开时才编，D-M3-05 / D-M3-06）；`cordis-core-macros` 不依赖任何运行时 crate；只有 `cordis-runtime` 依赖 `notify`）。crate 根开
`#![deny(missing_docs)]`、`#![deny(missing_debug_implementations)]` 与 `#![forbid(unsafe_code)]`；
公开的错误类型（`ErrorCode` / `CordisError`）带 `#[non_exhaustive]`，外部按 `_` 分支匹配、
用 `CordisError::new` 构造。

执行器：`cordis-core` 只声明 `LocalSpawner` 这一个单方法 trait，不带执行器也不带驱动入口；
任务由注入的执行器驱动（`Context::root_with_spawner`）。测试侧的最小驱动在
`crates/cordis-core/tests/support`（实现 `LocalSpawner`），`cordis-runtime` 接 tokio current_thread + LocalSet。

## 4. 设计不变式（别碰）

1. **单线程逻辑运行时**：Context/Fiber/Registry 状态 `!Send`；并行靠多 Runtime，不改共享并发。
2. **Effect 归属**：按 generation 拥有；卸载先关闭注册门 → LIFO 清理 → 等异步清理；卸载期注册失败。
3. **配置两段式**：惰性求值（inject 就绪后）+ volatile 不 remount。
4. **动态后端隔离**：内核只依赖 `Plugin`（动态后端在 `cordis-wasm`，内核不感知它）；移除 Tier 2 仍可编译运行 —— 判据是 AC-09（`scripts/check-ac09-kernel-zero-specialization.sh`：移掉 `cordis-wasm` 后 `cordis-core` / `cordis-loader` 的构建与既有测试仍绿、`cargo tree -p cordis-core` 无 wasmtime）。
5. **不逐行翻译 JS**：不实现 Proxy/GC/`this`/模块缓存；不让 JSON/.so 做主干。
6. **内核不认宿主能力**：LLM / Storage / Workspace / ToolExecutor / ApprovalPolicy / Secrets / Telemetry / Clock 都不进内核（Host Ports 属 dsh 产品层，已后置）；内核与内核插件不得直接调 `std::fs` / `std::process` / HTTP。loader 取文件走**注入的 `FileStore` 接口**（默认实现 `cordis-runtime::StdFileStore`，测试用内存实现），`cordis-loader` 里不出现 `std::fs`；本不变式不为 loader 新增例外。

## 5. 工作方式与约定

- 未决问题见 `wiki/decisions.md`（Open 区）；未确认前不要按猜测写实现。
- 改设计/路线图/分发方案时：同步改 `docs/*.md`，再改 `wiki/` 对应页；新 wiki 页必须登记到 `wiki/index.md`。
- 决策确认后从 Open 移到 Decisions（写日期 + 出处）。
- 本仓库 wiki 规则：`wiki/` 小写、`wiki/index.md` 双向索引、锚点用符号不用行号、`make lint-wiki` 门禁。

## 6. 提交

- Conventional Commits，正文中文：`docs: ...` / `feat: ...` / `fix: ...`
- 一个提交只做一件事；删除旧文档与新增替代文档可同一提交说明清楚。

## 7. 相关链接

- Feishu 技术方案：https://www.feishu.cn/docx/POsfdPTyno2ICtxrNMBcji8pn9g
- GitHub：https://github.com/Casper-Mars/cordis-rs （private）
