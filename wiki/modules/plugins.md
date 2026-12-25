# 模块页：核心插件（五个插件包）+ 库内 smoke

> M3 收尾（2026-12-21，T8）：五个插件包 + 库级组合导出 + 库内 smoke 全部已落。行为项 42 条缺项 0（M3 的 40 条 + 2026-12-25 M5 / T2 追加的 2 条；`scripts/check-parity-items.sh`，已接进 CI 的 `lint` job）；逐条映射在 `docs/test-baseline.md` §4.10（M5 两条的映射在 §4.22），行为项表在 `docs/parity.md#行为项（编号用例）`。

## 五个插件包与规范名字（数据契约，API-31）

配置里按名字引用时用的就是这五个规范名；宿主的 `PluginResolver` 各 `register` 一次（不是 `cordis:` 内置名那一套，`cordis:group` / `cordis:include` 仍继续可用，与注册名同一份工厂）：

| 规范名 | crate | 入口 | 注入什么 |
| --- | --- | --- | --- |
| `group` | `cordis-plugin-group` | `crates/cordis-plugin-group/src/lib.rs#factory`（薄壳转发 `cordis_loader::group::group_factory`） | — |
| `include` | `cordis-plugin-include` | `crates/cordis-plugin-include/src/lib.rs#factory`（薄壳转发 `cordis_loader::include::include_factory`） | `FileStore` 走 loader |
| `timer` | `cordis-plugin-timer` | `crates/cordis-plugin-timer/src/plugin.rs#TimerPlugin`（`new(driver)`） | 时间驱动 `TimerDriver` |
| `logger-console` | `cordis-plugin-logger-console` | `crates/cordis-plugin-logger-console/src/lib.rs#ConsoleExporter`（`new(writer)`） | 输出目的地 `LogWriter` |
| `hmr` | `cordis-plugin-hmr` | `crates/cordis-plugin-hmr/src/plugin.rs#HmrPlugin`（`new(watch, artifacts)`） | `WatchDriver` + `ArtifactIndex` |

- **两个薄壳只转发**：group / include 的语义载体是 M2 的 `cordis:group` / `cordis:include`（`cordis-loader`），插件包不重写装配（D-M3-02）；依赖方向只有「插件包 → loader」，loader 不反向依赖它们（`scripts/check-deps.sh` 的 tree 断言）。
- **timer 是服务面**：`TimerPlugin` 装上后 `ctx.provide(TIMER_KEY, TimerService)`（服务名 `timer`），宿主 / 别的插件从 `ctx.get(&TIMER_KEY)` 取；账本 `crates/cordis-plugin-timer/src/service.rs#TimerLedger` 的 `pending` 就是「活着的调度数」。
- **logger-console 不碰 stdout**：输出走注入的 `crates/cordis-plugin-logger-console/src/lib.rs#LogWriter`；`render` / `render_with_previous` 是纯函数。
- **hmr 不碰文件系统、不做模块图**：监听走注入的 `crates/cordis-plugin-hmr/src/watch.rs#WatchDriver`，分类输入是宿主的 `ArtifactIndex`（D-M3-08）；配置热重读走现成的 `Include::refresh()`（不产生 `ReloadRecord`，D-M3-10）。

## 宿主接线（方案 §9.2 的九步，抄 smoke 就够）

1. `Runtime::builder(RuntimeConfig).build()` → `root_context()`；
2. 两个注入物（M2）：`FileStore`（默认 `StdFileStore`，测试 `MemoryFileStore`）+ `PluginResolver`；
3. 两个注入物（M3）：`TimerDriver` 与 `WatchDriver`（默认实现是 runtime 的 API-32 驱动 `TokioTimerDriver` / `StdWatchDriver`，T7 已合入；真驱动面用例见 `docs/test-baseline.md` §4.9；本页的 smoke 用 `ManualClock` / `ManualWatchDriver`），外加 `ArtifactIndex`；
4. 五个规范名 `register` 进解析器（timer / logger-console / hmr 的工厂闭包着第 3 步的注入物与宿主的 `LogWriter`）；
5. `ctx.plugin(LoaderPlugin::new(store, resolver), {"base_url": …})`；
6–7. 让 ConsoleExporter / TimerPlugin / HmrPlugin 真的装上：**从配置行按名字装**（配置行就是 AC-01 的「五行按名字引用」），宿主把注入物放进第 4 步的工厂。
   **方案 §9.2 第 6 / 7 步的互斥写法（§0 勘误 4）**：宿主再 `ctx.plugin(ConsoleExporter…)` / `ctx.plugin(TimerPlugin…)` / `ctx.plugin(HmrPlugin…)` 一遍是**互斥的备选** —— 它与第 4 步的注册名 + AC-01 的「五行按名字引用」并用必撞：配置行要能按 `timer` 引用，就必然再装一遍 `TimerPlugin`，同一个 `timer` 服务重复 provide 撞 `lifecycle.service_conflict`（hmr 也不能有第二份）。所以这三个插件由配置行按规范名装起来，宿主把注入物放进第 4 步注册的那三个工厂闭包；**注入面没变**（`LogWriter` / 时间驱动 / 监听驱动 / 归属表都是宿主给的）；
8. 一条 `cordis:include` entry 指向根配置（`tree.create`）；
9. 关停按 §9.4：移除 hmr 那条 entry → `Include::flush()` → `handle.block_on(handle.shutdown())`。

**不做装配 helper**（D-M3-15 / U-M3-01）：`cordis_plugins::assemble(..)` 之类会把「宿主注入什么」从宿主手里收走，不在 M3 里加。可抄的底本就是 `crates/cordis-runtime/tests/m3_smoke.rs`。

## 热重载一次只动一行（AC-14 的机制面）

- 事件 → `timer` 的 debounce 收敛 → 一个批次 → `hmr/change`（逐条，载荷 `PathBuf`）→ 分类 → `tree.reload_entry(id)`（`crates/cordis-loader/src/tree.rs#reload_entry`，**只动那一条**）→ 批次结束发一次 `hmr/reload`（载荷 `Vec<ReloadRecord>`）。
- 失败回滚两条路分开：取产物失败**不碰旧 fiber**（`hmr.artifact`）；激活失败用换产物前记下的 `entry.current_factory()` 走 `reload_entry_with` 装回（`RolledBack` / `RestoreFailed`）。错误码变体见 `crates/cordis-core/src/error.rs#HmrWatch` / `HmrArtifact` / `HmrReload`。
- 「上一次成功应用的产物身份」记在 hmr 的进程内表里（按 name）：同一身份不再重装；失败的替换不更新它、下一次仍重试。

## 关停顺序（§9.4，AC-15 的判定基础）

1. 移除 hmr 那条 entry：服务释放 → `WatchHandle::close()`（cleanup 第一件事；`crates/cordis-plugin-hmr/src/watch.rs#WatchHandle` 的 `closed()` 变真）→ 等在跑的批次收尾；
2. `Include::flush()`：把没落盘的配置改动处理完（**先** flush 再 shutdown，顺序反了 include 拿不到执行器）；
3. `handle.block_on(handle.shutdown())`：根 fiber 逆序卸载，等清理完成 —— 之后 `TimerLedger.pending == 0`、各 fiber `Disposed`、根 fiber 不留 effect、服务退表。

## 门禁（改插件 / 改行为项时先看这里）

- **库内 smoke**（`cargo test -p cordis-runtime --test m3_smoke`）：`crates/cordis-runtime/tests/m3_smoke.rs#ac_01_five_plugin_rows_are_active_without_module_not_found`（AC-01）、`ac_14_hot_change_reloads_only_the_affected_entry`（AC-14）、`ac_15_shutdown_clears_timers_and_closes_the_watcher`（AC-15）；fixture 在 `crates/cordis-runtime/tests/fixtures/m3-smoke/`（全 `include_str!` 进内存 store，不碰 `std::fs`）。
- **行为项差集**（`bash scripts/check-parity-items.sh`，CI `lint` job）：`docs/parity.md` §9 的 42 条 `<组>-B<n>` 编号 ↔ `crates/` 里以「组小写 + `_b<n>_`」开头的 test 属性用例；差集非空即红。**豁免规则**：处置「不适用」且用例列是 `—` 的行（O1-B5 / O1-B6）没有用例、不算缺项；判据按行内容，不按编号硬编码（细化说明见 `scripts/check-parity-items.sh#check-parity-items` 的头部注释与 `docs/test-baseline.md` §4.10）。
- **依赖边界**（`bash scripts/check-deps.sh`）：五个插件包各自的正向 tree 断言 + 薄壳只到 `cordis-loader` + hmr 只到 core / loader / timer / serde_json + `std::fs` / `std::process` / `std::net` 只命中 `crates/cordis-runtime/`。

## 别碰

- 不改 `cordis-core` / `cordis-loader` / 五个插件包的既有语义与既有断言来「让 smoke 过」；smoke 只断言可观察面（装载次数、fiber 状态、账本、监听关闭、清理记录）。
- 不把 `std::fs` / 真时钟 / 真监听放进内核算例：时间走 `TimerDriver`、监听走 `WatchDriver`、配置读写走 `FileStore`（不变式 6）。
- 不给 `timer` 服务重复 provide，也不在 smoke 里对 `timer` / `logger-console` / `hmr` 另装一遍 —— 配置行与注册名是同一批插件（方案 §9.2 第 6 / 7 步的互斥写法见上一节）。
- smoke 里有两条**白盒精确值**（hmr 的三条 effect label 精确相等、`TimerLedger.pending == 2`）：它们依赖 effect 注册顺序与「debounce 注册即占 slot（`arm = false` 也计 pending）」的实现口径；接 T7 真驱动或 hmr / timer 增删 effect 节点 / 调度槽时要复核（按行为判据重算数值并同步用例，不是放宽 AC）。
- 行为项改动（加 / 改 / 删 `parity.md` §9 的编号）要同步补具名用例，否则差集门禁直接红。

## 相关

- 设计：`docs/tech/m2-config-loader-design-v1.0.md`（loader 侧）；M3 方案 §8.6 / §9.2 / §9.4（外部文档）。
- 账本：`docs/parity.md#行为项（编号用例）`；测试清单：`docs/test-baseline.md` §4.10（smoke / 42 条映射）与 §4.9（T7 真驱动用例）；契约：`docs/embedding-contract.md`（API-25–API-32）。
- 相邻页：[modules/loader-config](loader-config.md)（配置两段式 / entry / patch / Include）。
