# 模块页：Wasm Component 动态插件后端（M4）

## 一句话

宿主**不重编自身**即可装 / 卸 / 热换第三方插件：WIT 契约（`cordis:plugin@0.1.0`）+ wasmtime 宿主（`cordis-wasm`）+ guest SDK（`cordis-plugin-sdk`，独立 workspace，编到 `wasm32-wasip2`）；**内核零特化** —— 移掉 `cordis-wasm` 后内核与既有测试仍绿（AC-09）。

## 改哪儿

| 要做的事 | 改哪儿 |
| --- | --- |
| 契约（interface / record / resource / 事件变体） | `crates/cordis-wasm/wit/cordis-plugin.wit`（**唯一正文**；guest SDK 的 `build.rs` 直接 `include_str!` 它） |
| 宿主侧解析（读清单 → 读字节 → 编译 → 加载前校验） | `crates/cordis-wasm/src/resolver.rs`（`WasmResolver`）、`manifest.rs`、`validate.rs`、`artifact.rs` |
| 引擎 / 每实例 Store / Linker / 限额 | `crates/cordis-wasm/src/engine.rs`、`limits.rs`、`fault.rs` |
| 适配器（四阶段 / 宿主 import 绑定 / 清理 1:1 / 故障） | `crates/cordis-wasm/src/adapter.rs`（`WasmPlugin`） |
| 服务（类型化代理 / 定时器 / 动态服务桥） | `service.rs`、`timer.rs`、`dynamic.rs`、`host.rs` |
| 事件双向桥（宿主事件表 → plain hook；guest emit → 宿主总线） | `event.rs`、`contract.rs` |
| 实例账本与 `wasm` 服务（观察面） | `crates/cordis-wasm/src/registry.rs`（`WasmRegistry`） |
| 热换与回滚 | `crates/cordis-wasm/src/reload.rs`（`reload_entry_with_rollback` / `ReloadReport`；复用 loader 的 `reload_entry` / `reload_entry_with` / `Entry::current_factory`，不新造 swap） |
| guest 侧（SDK / 四阶段 / `Ctx` / `export_plugin!` / world 生成） | `guest/cordis-plugin-sdk/src/{lib.rs,build.rs}`；示例与夹具在 `guest/<name>/` |
| 组件夹具（提交进仓库的 19 份） | `crates/cordis-wasm/tests/fixtures/`；重生成：`bash scripts/build-guest-fixtures.sh`（前置 `rustup target add wasm32-wasip2`） |
| 用例 | `crates/cordis-wasm/tests/{adapter,host,resolver,services,timers,dynamic,events,failures,reload,parity}.rs`；§9.3 九步在 `crates/cordis-runtime/tests/wasm_smoke.rs` 与 `crates/cordis-runtime/examples/wasm_host.rs` |
| 判据 / 门禁 | `scripts/check-wasm-parity-items.sh`（W 行缺项 0）、`scripts/check-ac09-kernel-zero-specialization.sh`（内核零特化）、`scripts/check-deps.sh` 的 wasmtime 两条（15 条之一） |

## 别碰哪儿

1. **`cordis-core` / `cordis-loader` / 五个插件包的语义**：M4 只给内核加了三个加性面（`Context::provide_named`、`FileStore::read_bytes`、14 个 `wasm.*` 错误码），既有断言一字不改 —— AC-09 就是验它们不动（`scripts/check-ac09-kernel-zero-specialization.sh`：移掉 `cordis-wasm` 后 `cargo test -p cordis-core -p cordis-loader` 仍绿；`cargo tree` 无 wasmtime）。别为了适配器往内核加 hook / pre-dispose / 插件形态判断（K-3 的判据）。
2. **`guest/` 不能进宿主 workspace 的 members**：`guest/Cargo.toml` 的 `[workspace]` 是独立的一份（编到 `wasm32-wasip2`；宿主 `cargo test --workspace` 不编它）。AC-10 的「示例只依赖 SDK」靠这个结构性保证。
3. **不授 WASI**（D-M4-11）：`wasi:*` import 放行但**一个都不绑**（调用即 `wasm.trap`）；日志走宿主 `logs` 接口（`ctx.log("hello").info("helloworld")`）。
4. **热换不为 `cordis-loader` / `cordis-plugin-hmr` / `WasmResolver` / `WasmPluginFactory` 加接口**：机制面全是 loader 的既有重载入口，`reload_entry_with_rollback` 只串 §8.6 的第 2–6 步；判据在 `crates/cordis-wasm/tests/reload.rs`。
5. **17 行 W 账本的判定列不要动**：`docs/parity.md` §10 是差集门禁的输入（`scripts/check-wasm-parity-items.sh` 从判定列抽 `W-M4-<nn>` 编号）；改「dsh 行为」原文或判定列会直接改门禁口径（W-16 / W-17 是「不可表达」边界行，按行号前缀 `w_16_` / `w_17_` 判）。
6. **`WasmConfig.auto_tick` 默认 `None`**：`Some(interval)` 时宿主起**一个**只碰 `Engine` 的 `wasm-epoch` ticker 线程（§2.6 / §5.2 唯一许可的跨线程用途；`None` 不起线程、宿主 drop 时线程停止），测试用手动 `advance_epoch()`、示例宿主用 `Some(5ms)`；别让线程碰内核 / adapter 的 `!Send` 状态（延后 restart 仍只在「下一次进 guest / 手动 `advance_epoch`」推）。另：`max_instances` 上限判定在 `activate` 里 `spawn` / 建 `Store` 之前按 `live_count()` 卡（超限 `wasm.trap` + message 说明宿主实例数上限；见 `docs/test-baseline.md` §4.20）。
7. **被 #[ignore] / #[cfg(...)] 包住的 W 用例不算命中**：门禁按文本判（不求值 cfg 表达式），`w_m4_11_*` 这组别用跨文件 cfg 门控（门禁的已知盲区：跨文件的 mod 门控看不见）。

## 为什么

- **为什么是 Wasm Component 而不是 cdylib / JSON**：对象能力要保留（类型化代理走 `ctx.provide`、动态接口走 `ctx.provide_named`）；JSON 边界表达不了服务对象，cdylib 的 ABI 与 unsafe 成本高（D3 / D4，roadmap §6）。
- **为什么内核零特化**：内核只依赖 `Plugin`，动态后端整体在 `cordis-wasm`；回退是「关 feature / 去掉 crate」而不是删代码（§9.4）。判据是 AC-09 的脚本，不是嘴说。
- **为什么热换是「复用 loader 重载」**：U-M4-03 已结案 —— 先解析 + 校验 + 编译新版（不动旧实例）→ 卸旧 → 激活新；激活失败用记下的旧工厂装回；两阶段激活会撞 `lifecycle.service_conflict`。
- **为什么 W-01–W-14 的共享集只六条成对跑**：U-M4-04 已结案 —— 成对跑的是 W-01 / W-04 / W-05 / W-06 / W-10 / W-11；W-07 / W-08 / W-09 / W-12 是形态替换（账本行里写着差异），W-15–W-17 是 Wasm 专属行，不进共享集（`crates/cordis-wasm/tests/parity.rs` 的 14 条逐条断言）。
- **为什么动态服务桥用 `provide_named`**：服务名是运行期字符串（插件定义的接口全名），内核不为它加「wasm 服务」概念 —— 只加一个泛型入口（D-M4-22 / K-3 的加性面）。

## 相关

- 语义对拍账本：`docs/parity.md#10. Tier 2（Wasm）语义对拍`（17 行 / 缺项 0）
- 里程碑与退出条件：`docs/roadmap.md#M4 · Wasm Component 动态插件运行时`
- 契约：`docs/embedding-contract.md#API-50`（热换与回滚）、`docs/embedding-contract.md#API-33`（`provide_named`）
- 测试清单：`docs/test-baseline.md#4.18 M4 汇总`（W-M4-01–13 的落点与计数）
- 决策：`wiki/decisions.md#D18 可选扩展 A 升为目标`
