# M4 资源实测：方案 §9.5 九项实测表 + K-2 首轮复核材料 v1.0

- 状态：**已签（2026-12-23）**——负责人 2026-12-23 已签 §7 的七行签字栏：本轮 K-2 结论 = **可接受（未触发）**（原文「没问题啊，这点代价比 node 技术栈要好吧」）；**M4 已完成（2026-12-23）**。**T12 重测第 8 项**：`auto_tick` 的 ticker 线程已接线（`Some(5ms)` 实测 2 线程 / 10 s CPU **50–70 ms**（5–7 ticks，USER_HZ=100 的 10 ms 粒度；Tester 独立复跑一次 50 ms 踩在触发线上），**越 10 ms 接受线、50 ms 触发线附近 / 之上**，见注 1 / 注 4 与 §7）——**已签：可接受（不触发复核）**；第 8 项超接受线是**已知**（该接受线低于平台裸线程地板 40–60 ms，线不改、后续复测仍会显示超接受线、**不重复触发 K-2**，见 §7 的已知说明）
- 作者：dev（T11，M4 拆解计划第 11 项）
- 输入：M4 技术方案 v1.1 **§9.5**（九项测法与阈值建议）· **§11.3 的 K-2**（资源开销 Kill criteria）· **§11.1 的 A-6**（宿主体积 / 内存代价的假设）· §11.4 的 U-M4-02（阈值与「不可接受」的判定线，按默认结案、首轮实测后签字）· `docs/roadmap.md` §6（M4 目标与退出条件）· 拆解计划 T11 条目
- 事实基线：cordis-rs `task/m4_t11_measurement`（基线 = `origin/feature/cordis-rs-2`）。**轮 1–3** 跑在 T9 基线 `4922218b08b03436cf057f76fea9615031a5b301` 上（库代码逐字节一致；本卡只新增 `scripts/` 与 docs）；**轮 4** 跑在交付态 `4836597b43c3604c33b48179020add314a37aa8c`（合入 T10 后：库源码 `crates/*/src`、`guest/`、根 `Cargo.lock` 与 `4922218` 逐字节一致；T10 只加 tests / `examples/wasm_host.rs` / docs / CI / wiki，第 3 项的示例宿主被 T10 改过，所以轮 4 重测）。本卡不改库代码、不调限额默认值、不改方案的建议线；**T12（本卡，`m4_t12_gaps`）**在交付态 `2f91ac470527aa331ae5ff17d48a5b71722639e9` 上只重测第 8 项（ticker 已接线，见 §1 的「T12 第 8 项重测」行），其余八项沿用轮 1–4 的数
- 可复跑的程序：`scripts/measure-resources.sh`（驱动，九项一次跑完）→ 第 1–3 项直接调 cargo / size / nm；第 4–9 项调独立 workspace `scripts/resource-measure`（`m4-resource-measure` 程序，配 `scripts/resource-measure/guest/` 里的两个实测用组件）
- 本文只做三件事：**填数、对照建议线判「过 / 超」、给 K-2 首轮结论**。不改建议线、不做性能优化、不拿「合理 / 还行」替数字。

## 1 环境（四次复跑都是这一份；同一张表不混两个环境）

| 项 | 值 |
| --- | --- |
| 机器规格 | 宿主机 = macOS（Apple Silicon，aarch64）上的 Docker Desktop 虚拟机；**容器可见** 12 核、内存 `8,025,084 KiB`（≈ 7.66 GiB，VM 限额）、aarch64。CPU 型号在容器内**读不到**（`/proc/cpuinfo` 无 `model name`；`CPU implementer=0x61`（ARM）、`CPU part=0x000`）—— 如实写「不可读」，不编型号 |
| 磁盘 | `/target` 卷 59G 总量、开测前 **8.0G 余量**（86% 已用）；驱动的临时目录（`<CARGO_TARGET_DIR>/m4_t11_scratch`）每轮测完即清 |
| OS / 内核 | Debian GNU/Linux 12 (bookworm) / `Linux 6.10.14-linuxkit aarch64` |
| 工具链 | `rust-toolchain.toml` 的 channel = **`1.100.1`**（`rustc 1.100.1 (20ddd0171 2026-11-25)` / `cargo 1.100.1 (3acc79c0c 2026-11-05)`）；已装 target `wasm32-wasip2`（第 4–9 项的 guest 夹具用） |
| `wasmtime` 版本 | **52.0.0**（`crates/cordis-wasm/Cargo.toml` pin `=52.0.0`）；同树 `wasmtime-internal-cranelift 52.0.0`、`cranelift-codegen 0.139.0`、`regalloc2 0.15.4`、`serde_json 1.0.157`、`wit-parser 0.264.0` |
| profile | `release`（`cargo build --release`；根 workspace 未改 `[profile.release]`，即 `debug=0`、`strip=none`） |
| commit | 轮 1–3：**`4922218b08b03436cf057f76fea9615031a5b301`**（T9 基线；`env.commit` 记的是**库代码基线** —— 轮 3 的 worktree = `9842f58` 的树，它在 `4922218` 之上只多了 `docs/` 与 `scripts/`，`crates/*/src`、`guest/`、根 `Cargo.lock` 逐字节未动，所以轮 3 与轮 1/2 同库）；轮 4（交付态）：**`4836597b43c3604c33b48179020add314a37aa8c`**（合入 T10 / PR #55 的合并提交；库源码未变、`examples/wasm_host.rs` 变过，见 §4） |
| 日期 | 2026-12-23（UTC）；轮 1 = `04:51:19Z`，轮 2 = `04:53:36Z`，轮 3（最终代码状态）= `05:01:49Z`，轮 4（合入 T10 后的交付态）= `05:06:25Z` |
| 命令 | 容器内（dev 容器 `dsh-cordis-rs-dev`，worktree `/work/.worktrees/cordis-rs-m4_t11_measurement`）：`CARGO_TARGET_DIR=/target bash scripts/measure-resources.sh`（宿主侧 `docker exec -e CARGO_TARGET_DIR=/target -e CARGO_INCREMENTAL=0 -e M4_MEASURE_COMMIT=4922218b08b03436cf057f76fea9615031a5b301 -w /work/.worktrees/cordis-rs-m4_t11_measurement dsh-cordis-rs-dev bash -c "bash scripts/measure-resources.sh"`）；轮 4 的 `M4_MEASURE_COMMIT` 换成 `4836597b43c3604c33b48179020add314a37aa8c` |
| lock 指纹 | 根 `Cargo.lock` = `9a471585…`；`scripts/resource-measure/Cargo.lock` = `37b75c75…`（与根本地锁逐包对齐：两边共有的外部依赖版本差集 = **空**；测量程序那侧只少了根 workspace 成员用到的 tokio / notify 等包）；`scripts/resource-measure/guest/Cargo.lock` = `7ee08b0b…` |
| T12 第 8 项重测（2026-12-23） | 环境**同本表上列**（同一容器 / 同一 aarch64 VM / 同一工具链与 wasmtime）；commit = **`2f91ac470527aa331ae5ff17d48a5b71722639e9`**（`task/m4_t12_gaps`，`auto_tick` ticker 已接线）；日期 = `2026-12-23T06:54:05Z`–`06:54:32Z`（第 3 次复跑；同会话前两次见注 4）；命令（容器内、worktree 根）= `cargo build --release -j 1 --manifest-path scripts/resource-measure/Cargo.toml --locked` 后 `/target/release/m4-resource-measure idle --hello-wasm crates/cordis-wasm/tests/fixtures/hello/hello.wasm --hello-manifest crates/cordis-wasm/tests/fixtures/hello/manifest.yaml`（= `scripts/measure-resources.sh` 第 8 项那一条的动作，本卡只单独跑第 8 项；**其余八项未重测**、沿用轮 1–4 的数）；`git rev-parse HEAD` = `2f91ac470527aa331ae5ff17d48a5b71722639e9`（= 上列 commit）；`rustc -V` = `rustc 1.100.1 (20ddd0171 2026-11-25)`；`cargo --version` = `cargo 1.100.1 (3acc79c0c 2026-11-05)` |

> 口径提醒：数字只在这个 arm64 容器环境内可比（虚拟化 VM、12 vCPU）；换机器 / 换 wasmtime 版本要重跑（`env.lock_*_sha256` 与 `env.wasmtime` 行是各轮复跑同环境的凭据）。

## 2 九项实测表（轮 1 / 轮 2；轮 3、轮 4 的复核见 §4 末；同一环境）

| # | 测什么 | 轮 1（`04:51:19Z`） | 轮 2（`04:53:36Z`） | 建议接受线 | 建议触发复核线 | 对接受线 | 对触发复核线 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | 宿主冷构建时间增量 | **37.26 s**（对照 5.70 s、含 cordis-wasm 42.96 s，两次冷构建之差） | **37.71 s**（5.60 s / 43.31 s） | ≤ 60 s | > 180 s | **过** | 未越线 |
| 2 | 依赖数增量 | `cargo tree -p cordis-wasm` **294 行**，`-p cordis-runtime` **73 行**，差 **+221** | 同左（294 / 73 / +221） | 只记录，不设线 | 同左 | —（不设线） | — |
| 3 | 宿主 release 产物增量 | `hello` 1,566,912 B → `wasm_host` 18,212,592 B，差 **+16,645,680 B（15.87 MiB）** | 同左（**同会话内**逐字节相同；**跨会话重编 ≤300 B 差**，见注 5）。**合入 T10 后（轮 4）**：`wasm_host` 18,506,264 B（T10 改了示例宿主），差 **+16,939,352 B（16.15 MiB）** | ≤ 8 MiB | > 20 MiB | **超** | 未越线 |
| 4 | 组件冷编译 | p50 **74.39 ms** / p95 **76.24 ms**（组件 104,384 B；20 次） | p50 **75.03 ms** / p95 **79.17 ms** | ≤ 150 ms | > 500 ms（先看缓存） | **过** | 未越线 |
| 5 | 实例化 + 激活 | p50 **0.045 ms** / p95 0.058 ms（20 次） | p50 **0.054 ms** / p95 0.066 ms | ≤ 5 ms | > 20 ms | **过** | 未越线 |
| 6 | 单实例常驻内存 | **66.7 KiB / 实例**（50 实例 VmRSS 15,872 → 19,208 KiB，+3,336 KiB）；静态估算 `resources_required` = 1 memory / 17 页 = **1,088 KiB** / 2 tables | **66.7 KiB / 实例**（15,884 → 19,220 KiB，+3,336 KiB）；静态同左 | ≤ 2 MiB | > 8 MiB | **过**（注 6：读数波动 66.7–69.6 KiB/实例） | 未越线 |
| 7 | 无操作调用延迟 | p50 **0.209 µs** / p99 **0.250 µs**（1000 次） | p50 **0.208 µs** / p99 **0.250 µs** | p99 ≤ 200 µs | p99 > 1 ms | **过** | 未越线 |
| 8 | 空闲开销 | 线程 **1**（= 仅主线程，额外 0；两种模式相同）；10 s CPU **0.0 ms**（两种模式；0 ticks）【T11 未接线时】 | 同左（线程 1 / 1，CPU 0.0 ms / 0.0 ms）【T11 未接线时】 | 线程 0（无 ticker）/ 1（开 ticker）；CPU ≤ 10 ms | 线程「不适用（超了就是 bug）」；CPU > 50 ms | **T12 重测（ticker 已接线）**：`auto_tick = None` 线程 1 / CPU **0.0 ms**（不变，过）；`Some(5ms)` 线程 **2**（主线程 + ticker；归属见 §4.20）/ CPU **50–70 ms**（5–7 ticks，USER_HZ=100 的 10 ms 粒度；本卡 3 次 6/7/6 = 60/70/60 ms，Tester 独立复跑 5/7/6 = 50/70/60 ms，一次踩在 50 ms 触发线上）→ **超**（注 1） | **越 10 ms 接受线；50 ms 触发线附近 / 之上**（Tester 一次正好 50 ms 踩线，本卡 60–70 ms 越线；**已签（2026-12-23）：可接受（不触发复核）**，见注 1 / 注 4 与 §7） |
| 9 | 动态服务调用延迟 | 类型化 p50 **0.500 µs** / p99 **0.542 µs**；动态桥 p50 **0.667 µs** / p99 **0.875 µs**；比值 p50 **1.33×** / p99 **1.61×** | 类型化 p50 **0.500 µs** / p99 **0.542 µs**；动态桥 p50 **0.625 µs** / p99 **0.833 µs**；比值 p50 **1.25×** / p99 **1.54×** | 方案表**没有第九项独立的线** → 按第 7 项的「无操作调用延迟 p99 ≤ 200 µs」判；比值只记录（不设线） | 同左（p99 > 1 ms） | **过** | 未越线 |

**注 1（第 8 项 ticker 那一格；T12 重测：已接线）**：方案的建议线写「线程 0（`auto_tick = None`）/ 1（开 ticker）」。T11 时 `WasmConfig.auto_tick` 只是配置位、没有推进线程（两种模式都 1 线程 / 0.0 ms，判「未接线」）；**T12（`m4_t12_gaps`，commit `2f91ac4…`）把 `auto_tick = Some(interval)` 的 epoch ticker 线程接上了**（`crates/cordis-wasm/src/host.rs` 的 `EpochTicker`：只调 `Engine::increment_epoch()`、不碰内核 / adapter 的 `!Send` 状态；`None` 不起线程、宿主 drop 时线程停止）。容器内重测第 8 项（2026-12-23T06:54:05Z–06:54:32Z，环境同 §1，同会话三次复跑）：

- `auto_tick = None`：线程 **1 / 1**（读前 / 读后，仅主线程），10 s CPU **0 ticks = 0.0 ms** —— 与 T11 那一格相同（**不变**）；
- `auto_tick = Some(5ms)`：线程 **2 / 2**（主线程 + ticker 线程 = 额外 1 条，对方案「开 ticker 1 条」的线程线；名字归属见 §4.20 的线程观察用例）；10 s CPU **5–7 ticks = 50–70 ms**（本卡三次 6 / 7 / 6 ticks = 60 / 70 / 60 ms；Tester 独立复跑 5 / 7 / 6 ticks = 50 / 70 / 60 ms，一次正好踩在 50 ms 触发线上；`USER_HZ = 100` 的 10 ms 粒度）。

**判定（按 §9.5 的建议线）**：线程数一格对（`None` 额外 0、`Some(5ms)` 额外 1）；**CPU 一格越线** —— 50–70 ms 超「≤ 10 ms 建议接受线」；对「> 50 ms 建议触发复核线」在附近 / 之上（本卡 60–70 ms 越线，Tester 独立复跑一次 50 ms 踩线）—— **负责人 2026-12-23 已签：可接受（不触发复核）**。按 §11.3 的 K-2 判据（「任一项越过触发复核线，**且**负责人判不可接受」），越线之后的「是否可接受」这一步归负责人判（**已签：可接受**，原文「没问题啊，这点代价比 node 技术栈要好吧」）；**线不改、不调间隔**。**读数不是实现低效**：同容器里裸 5 ms 唤醒线程的对照（`sleep` / `park_timeout` / `mpsc::recv_timeout` 三种写法、10 s 各 2 次）也是 **4–6 ticks（40–60 ms）**（注 4）—— 5 ms 唤醒本身在这个 Docker Desktop aarch64 VM 上就要这个量级。要压到 ≤ 10 ms 只能改 `auto_tick` 间隔或改验收线（**已签：线不改**）。**已知**：该接受线（≤ 10 ms）低于平台裸线程地板（40–60 ms），后续复测仍会显示超接受线，**不重复触发 K-2**。**注：这里的 `Threads` 只读 `/proc/self/status` 的线程总数、不读线程名**；「多出来的那条叫 `wasm-epoch`」这个归属由 `docs/test-baseline.md` §4.20 的线程观察用例证（读 `/proc/self/task/<tid>/comm`），本测量程序不读名字。

**注 2（第 3 项超线的下一步，按 §9.5 的退路顺序）**：§9.5 的退路是「关调试信息 → 加缓存 → 降默认实例上限」。对「产物增量」这一项能落地的是第一条：本构建 `strip=none` + 无 DWARF（release 默认），可省的只有**符号表** —— `size` 量到的 `.text` 是 11,750,726 B（11.21 MiB；合入 T10 后轮 4 是 11,922,889 B = 11.37 MiB，data 0.29 MiB），即 `strip = true` 后仍高于 8 MiB 接受线；「加缓存」是冷编译 / 装入耗时项的事，与产物体积无关；「降实例上限」与体积无关。**本卡不改实现**；这条超线**没有越过触发复核线（20 MiB）**，按 §7 的 K-2 判据不触发 K-2；**负责人 2026-12-23 已签：处置 = 按 §2 注 2 的下一步即可（不要求先 strip 再复测）**。

**注 3（第 3 项的顺带观察，只记录、不动）**：`wasm_host` 那个示例里 `wast` 解析器（`wasmprinter` / `wast::core::expr::Instruction`）也进了产物 top 10 —— 因为 `cordis-wasm/Cargo.toml` 给 `wasmtime` 开了 `wat` feature（`wat` 在依赖 feature 上是叠加的，宿主一并链接）。这是现状的数字来源之一，记在这里供负责人读第 3 项时参考；**不改 Cargo.toml、不改实现**。

**注 4（第 8 项 CPU 的测量粒度与 T12 的越线读数）**：`/proc/self/stat` 的 utime+stime 是 `USER_HZ = 100` 的整数 tick，所以「10 秒 CPU」只能量到 **0 / 10 / 20 ms** 这个粒度 —— 方案给的接受线（≤ 10 ms）正好落在粒度上。T11 四轮（ticker 未接）都是 0 tick（0.0 ms）；**T12 重测（2026-12-23T06:54Z，commit `2f91ac4…`，环境同 §1，三次复跑）**：`auto_tick = None` 0 ticks（0.0 ms）；`auto_tick = Some(5ms)` **5–7 ticks（50–70 ms）** —— 本卡三次 6 / 7 / 6 ticks（60 / 70 / 60 ms）；Tester 独立复跑 5 / 7 / 6 ticks（50 / 70 / 60 ms，一次正好 50 ms 踩在触发线上）；约 0.5–0.7% 单核（2000 次 5 ms 唤醒 / 10 s；`USER_HZ = 100` 的 10 ms 粒度）。**对照（裸线程基线，T12 同容器实测）**：用 `rustc -O` 编一个只含「5 ms 唤醒一次」的线程，`sleep` / `park_timeout` / `mpsc::recv_timeout` 三种写法各跑 2 次 10 s，读到 **4–6 ticks（40–60 ms）**：5 ms 唤醒本身在这个 VM / 容器上就要这个量级，与 `Engine::increment_epoch()` / 库实现无关（原始输出 6 行：sleep 5 / park 5 / mpsc 6，复跑 sleep 4 / park 5 / mpsc 5）。**已知（负责人 2026-12-23 已签）**：按现行建议线，`Some(5ms)` 的 50–70 ms 在 50 ms 触发复核线附近 / 之上（本卡 60–70 ms 越线，Tester 一次 50 ms 踩线）—— **已签：可接受（不触发复核）**（见 §7）；该接受线（≤ 10 ms）低于平台裸线程地板（40–60 ms），**线不改**、后续复测仍会显示超接受线、**不重复触发 K-2**；要更高分辨率得换测量手段（`clock_gettime` / cgroup 记账，不在本卡范围）；本卡不放开 `auto_tick` 间隔、不改线。

**注 5（跨会话重编的差异 —— 独立验收复核，2026-12-23）**：第 3 项那两个字节数在**同一个会话 / 同一份 target 缓存**内是逐字节可复现的（轮 1 / 轮 2 / 轮 3 相同）；**跨会话重编有 ≤ 300 B 量级差异**：Tester 在独立环境重编同一 commit 的 `wasm_host` 示例得 **18,506,560 B**（文档记 18,506,264 B，差 **+296 B**）、`size` 的 `.text` **11,922,761 B**（文档 11,922,889 B，差 **−128 B**）—— 是路径 / 元数据 / 代码布局的细微差别，不是源码差异。按 Tester 的那两个数重算第 3 项增量 = 18,506,560 − 1,566,912 = **16,939,648 B = 16.15 MiB**（直接换算），**判定不变：超 8 MiB 建议接受线、未越 20 MiB 建议触发复核线**。复跑方对齐时看「同会话内两次一致」与「跨会话 ≤300 B」这两条，别期望跨会话逐字节相等；要逐字节比对请用同一 target、同一会话。

**注 6（第 6 项的读数波动 —— 独立验收复核，2026-12-23）**：文档记录的四轮是 **66.7 KiB / 实例**（50 实例 VmRSS +3,336 KiB）；Tester 在独立环境测到 **69.6 KiB / 实例**（+3,480 KiB），本卡评审收口轮（v1.1）的冒烟重跑也是 **69.6 KiB（+3,480 KiB）** —— 即读数在 **66.7–69.6 KiB / 实例** 之间（差 2.9 KiB / 实例），来源是进程 VmRSS 的页粒度与启动时的运行时分配波动，不是实例本身变重。两者同量级，**离 2 MiB 建议接受线极远（约 30 倍余量）、离 8 MiB 触发复核线更远**，判定不变（过）。

## 3 怎么复跑（命令与每项的测法）

前置：容器里装了 `wasm32-wasip2` target、依赖已 fetch（`--locked`）。一条命令跑完九项并**在结束时清掉自己的 scratch 目录**（`M4_MEASURE_KEEP=1` 可保留）：

```bash
# 容器里、仓库根（worktree）
CARGO_TARGET_DIR=/target bash scripts/measure-resources.sh
```

输出的每行是 `key=value`（`env.*` = 环境；`item<N>.*` = 第 N 项）。下表是每项在脚本 / 程序里的实际命令（都可单独复跑）：

| # | 命令（脚本内的实际动作） | 记什么 |
| --- | --- | --- |
| 1 | 干净 target 两次 release 构建：`CARGO_TARGET_DIR=<scratch>/cold_control cargo build --release --workspace --exclude cordis-wasm --locked` 与 `CARGO_TARGET_DIR=<scratch>/cold_with cargo build --release --workspace --timings --locked`；每次都从零目录起，用 `date +%s%N` 量 wall time；再从 `<cold_with>/cargo-timings/cargo-timing.html` 的 `UNIT_DATA` 里按 `name` 前缀 `wasmtime*` / `cranelift*` 求和 | 两次 wall time（`item1.cold_control_wall_ms` / `item1.cold_with_cordis_wasm_wall_ms`）、增量（`item1.increment_wall_ms`）、`--timings` 的 `wasmtime*` / `cranelift*` 累计（43 个 unit）与 top 10 crate |
| 2 | `cargo tree -p cordis-wasm --locked \| wc -l` 与 `cargo tree -p cordis-runtime --locked \| wc -l` | 两个行数与差值（`item2.cordis_wasm_lines` / `item2.cordis_runtime_lines` / `item2.delta`） |
| 3 | 在第 1 项那份 target 里：`cargo build --release -p cordis-runtime --example hello --locked` 与 `cargo build --release -p cordis-runtime --features wasm --example wasm_host --locked`；`stat -c %s`、`size`、`nm -S --size-sort --radix=d <wasm_host>` | 两个字节数与增量（`item3.hello_example_bytes` / `…wasm_host_example_bytes` / `item3.increment_bytes`）、`size` 的 text / data、top 10 符号与占 `.text` 比例（`item3.top_symbol_1..10`） |
| 4 | `m4-resource-measure component-compile --hello-wasm crates/cordis-wasm/tests/fixtures/hello/hello.wasm`：同一个 `hello.wasm` 连做 20 次 `Component::new`，每次 `Instant` 记 | `item4.component_bytes`、`item4.p50_ms` / `p95_ms`（及 min / max / mean） |
| 5 | `m4-resource-measure activate --hello-wasm … --hello-manifest …`：组件只编译一次并复用，20 次 `WasmPluginFactory::spawn` 到收敛（= `build_store` + 实例化 + `init` / `configure` / `start`）+ `dispose`，每次记 `spawn → settled` | `item5.p50_ms` / `p95_ms` |
| 6 | `m4-resource-measure memory --hello-wasm … --hello-manifest …`：`max_instances` 用默认 64（程序 assert 校验），空插件 `hello` 起 50 个实例，`/proc/self/status` 的 `VmRSS` 前后差 ÷ 50；同时记 `Component::resources_required()` | `item6.per_instance_kib`、`item6.rss_before_kib` / `rss_after_kib` / `rss_delta_kib`、`item6.static.*`（静态估算）、`item6.registry_count`（= 50 的对照） |
| 7 | `m4-resource-measure call-latency --fixtures <dir>`：宿主（原生消费者）经类型化代理调提供方 guest 的 `noop`（`cordis:measure-typed/noop@0.1.0`，返回固定 `Ok(1)`、不打日志）1000 次，每次 `Instant` 记；先预热 50 次 | `item7.p50_us` / `p99_us`（及 min / max / mean） |
| 8 | `m4-resource-measure idle --hello-wasm … --hello-manifest …`：两个模式各 10 秒 —— `auto_tick = None` 与 `Some(5 ms)`；每个模式装一个 `hello` 实例后睡着，读 `/proc/self/status` 的 `Threads` 与 `/proc/self/stat` 的 utime+stime（`USER_HZ = 100` → 1 tick = 10 ms）增量 | `item8.<mode>.threads_before` / `threads_after`、`item8.<mode>.cpu_ticks` / `cpu_ms`、`wall_ms` |
| 9 | `m4-resource-measure dynamic-bridge --fixtures <dir>`：两个实测用组件（`measure_provider` 提供两条 `noop`、`measure_consumer` import 两条 `noop` 并 export 两条 `probe`），B 的 `probe.once()` 1000 次 × 两条路径（类型化 = 宿主绑定表 + `func_wrap` 代理；动态 = 宿主绑定表为空、`func_new` + `Val` 转发）；同一个循环、同一份组件、形状逐项对称；先预热 50 次 | 两条路径的 `item9.typed.*` / `item9.dynamic.*`（p50 / p99 / min / max / mean）、`item9.p50_ratio` / `p99_ratio`、`item9.provider_bytes` / `consumer_bytes` |

**第 4–9 项**在独立 workspace `scripts/resource-measure` 里，它**不进根 workspace**（根 Cargo.lock、成员清单不动），有自己的 `Cargo.lock`（`--locked`）；`scripts/resource-measure/guest/` 是实测用 guest 组件（只依赖 `guest/cordis-plugin-sdk`，不进 `guest/` 的 workspace、不动 19 份 fixture）。为什么放 `scripts/` 而不是 `crates/cordis-wasm/examples/`：第 6 / 8 项要读 `/proc`，而 `scripts/check-deps.sh` 的代码面断言要求「`std::fs` / `std::process` / `std::net` 只命中 `crates/cordis-runtime/`」；放 `scripts/` 不碰那条门禁，也不碰库代码。

### 3.1 第 1 项 `--timings` 的结果（两次复跑）

| 轮次 | 排序（`wasmtime*` / `cranelift*` 累计秒；43 个 unit 的总和） |
| --- | --- |
| 轮 1 | 合计 **76.75 s**（`wasmtime*` 25.59 s + `cranelift*` 51.16 s）：cranelift-codegen 37.77 / wasmtime-environ 8.24 / wasmtime 7.52 / cranelift-assembler-x64 7.15 / wasmtime-internal-cranelift 5.55 / wasmtime-internal-component-macro 1.92 / cranelift-codegen-meta 1.57 / cranelift-isle 1.55 / cranelift-assembler-x64-meta 1.12 / cranelift-frontend 1.09 |
| 轮 2 | 合计 **76.92 s**（`wasmtime*` 25.35 s + `cranelift*` 51.57 s）：cranelift-codegen 38.22 / wasmtime-environ 7.82 / wasmtime 7.54 / cranelift-assembler-x64 6.94 / wasmtime-internal-cranelift 5.56 / wasmtime-internal-component-macro 1.93 / cranelift-isle 1.71 / cranelift-codegen-meta 1.58 / cranelift-assembler-x64-meta 1.16 / cranelift-frontend 1.05 |

（`cranelift*` 不含 `wasmtime-internal-cranelift`（按名字前缀归类，它记在 `wasmtime*` 里）；两列相加 = 合计。）

### 3.2 第 3 项的 top 10 符号（轮 1 / 轮 2 同会话内逐字节相同；轮 4 的 10 个符号字节数与名称也相同；**跨会话重编 ≤300 B 差见 §2 注 5**）

分母 = `wasm_host` 的 `.text`（轮 1 / 轮 2：11,750,726 B；合入 T10 后的轮 4：11,922,889 B；Tester 独立重编：11,922,761 B，差 −128 B，见 §2 注 5 —— 差别是 T10 改过的示例宿主自身，10 个 top 符号的字节数没变，所以百分比在轮 4 略降，见括号）；符号名是 `nm` 输出的 rustc legacy mangling（未 demangle）。`hello` 对照的 `.text` 是 996,925 B、data 26,200 B；`wasm_host` 的 data 303,608 B（轮 4：308,784 B）。

| # | 字节 | 占 `.text` | 符号（原始 mangled 名） |
| --- | --- | --- | --- |
| 1 | 407,312 | 3.47%（轮 4：3.42%） | `_RINvNtNtCs9qsy9gxW9eX_17cranelift_codegen4opts14generated_code20constructor_simplify…` |
| 2 | 56,860 | 0.48%（轮 4：0.48%） | `_RINvNtNtNtNtNtCs9qsy9gxW9eX_17cranelift_codegen3isa7aarch645lower4isle14generated_code17constructor_lower…` |
| 3 | 39,864 | 0.34%（轮 4：0.33%） | `_RNvMs2_Csiz1fbA5bsZa_11wasmprinterNtB5_7Printer14print_contents` |
| 4 | 36,484 | 0.31%（轮 4：0.31%） | `_RNCNvXsJ_NtNtCs8ub1dZLU8Im_4wast4core4exprNtB7_11InstructionNtNtBb_6parser5Parse5parse…` |
| 5 | 34,880 | 0.30%（轮 4：0.29%） | `_RINvNtNtCsj9469WJtZQC_27wasmtime_internal_cranelift9translate15code_translator18translate_operator…` |
| 6 | 28,304 | 0.24%（轮 4：0.24%） | `_RNvMs2_NtNtNtCs9qsy9gxW9eX_17cranelift_codegen3isa7aarch644inst…MInst16print_with_state` |
| 7 | 28,200 | 0.24%（轮 4：0.24%） | `_RNvMs3_NtCs9qsy9gxW9eX_17cranelift_codegen6egraphNtB5_10EgraphPass3run` |
| 8 | 27,088 | 0.23%（轮 4：0.23%） | `_RNvMNtCsoofO3q0Vw4_9regalloc23ion…3run` |
| 9 | 25,812 | 0.22%（轮 4：0.22%） | `_RINvXNvNtCs8yrkN7e1FMR_16wasmtime_environ8tunables…OperatorCost…Serialize…` |
| 10 | 24,716 | 0.21%（轮 4：0.21%） | `_RNvMs0_NtCs6wxgTa90KMz_6object5writeNtB5_6Object4emit` |

（表里过长的符号名截断成「前缀…」；完整原始名在驱动输出的 `item3.top_symbol_*=` 行里，两次复跑 `diff` 为空。单个最大符号只占 `.text` 的 3.47%，top 10 合计 ≈ 6.0% —— 体积是「很多小函数」而不是一两个巨物。）

## 4 复跑的差异与解释（AC3）

| # | 轮 1 → 轮 2 | 差 | 解释 |
| --- | --- | --- | --- |
| 1 | 37.26 s → 37.71 s（对照 5.70 → 5.60 s；含 cordis-wasm 42.96 → 43.31 s） | +1.2% | 两次都是干净 target 的冷构建，12 vCPU 并行调度 + VM 抖动带来 ±1–2%；`--timings` 的累计秒 76.75 → 76.92（+0.2%）更稳。同量级、不影响「≤ 60 s 过」的判定 |
| 2 | 294 / 73 / +221 → 同左 | 0 | 确定性（同一份 lock） |
| 3 | **同会话内**字节数、`size`、top 10 符号完全一致 | 0（同会话） | 同一份 lock、同一份源码、`debug=0` 下**同会话内**可复现；**跨会话重编有 ≤300 B 量级差**（独立验收：`wasm_host` 18,506,560 vs 18,506,264 B、`.text` 11,922,761 vs 11,922,889，见 §2 注 5）；轮 4 的 +0.28 MiB（+293,672 B）是 T10 改示例宿主，已对账 |
| 4 | p50 74.39 → 75.03 ms（+0.9%）；p95 76.24 → 79.17 | < 1 ms（p50） | 每次编译都重新跑 cranelift，受调度抖动影响 |
| 5 | p50 0.045 → 0.054 ms（+9 µs） | 微秒级 | 45 µs 量级的样本对调度抖动敏感（首条含惰性初始化，max 0.147 / 0.180 就是它）；两轮都低于建议线 5 ms 两个数量级以上 |
| 6 | 66.7 → 66.7 KiB（delta 都 3,336 KiB）；独立验收 / v1.1 冒烟 69.6 KiB（+3,480 KiB） | 0（同会话）；跨会话读数 66.7–69.6 KiB/实例 | 50 个同形实例，RSS 是页粒度量（见 §2 注 6） |
| 7 | p50 0.209 → 0.208 µs；p99 0.250 → 0.250 µs | < 1 ns | 1000 个样本的 p50 / p99 稳定 |
| 8 | 都 1 线程 / 0.0 ms CPU | 0 | 没有 ticker 线程可动，空转 CPU 为 0（`wall_ms` 10.01 s / 10.01 s） |
| 9 | 类型化 p50 0.500 → 0.500；动态桥 p50 0.667 → 0.625；比值 1.33× → 1.25×（p99 比值 1.61× → 1.54×） | 亚微秒级 | 动态桥比类型化多出的就是 `Val` 转发与 `func_new` 一跳，比值 1.2–1.6× 是两轮都复现的量级；单个离群点（max 9.7 / 6.4 µs）不影响 p99（n = 1000，p99 取第 990 个样本） |

**轮 3（最终代码状态，`05:01:49Z`；清掉一个无副作用的语句后重跑，用于确认「提交里的程序 = 产出数字的程序」）**：item1 增量 38.11 s（对照 5.63 s / 含 cordis-wasm 43.74 s，timings 合计 78.51 s）、item2 294 / 73 / +221、item3 字节与 top 符号（同会话内）逐字节相同、item4 p50 74.46 ms / p95 76.84 ms、item5 p50 0.045 ms / p95 0.056 ms、item6 66.7 KiB/实例、item7 p50 0.250 µs / p99 0.291 µs、item8 线程 1/1 与 CPU 0.0 ms / 0.0 ms、item9 类型化 p50 0.500 / p99 0.542 µs、动态桥 p50 0.667 / p99 0.750 µs（比值 1.33× / 1.38×）—— 与前两轮同量级、无一项跨线。

**轮 4（合入 T10 / PR #55 后的交付态 `4836597b43c3604c33b48179020add314a37aa8c`，`05:06:25Z`）**：item1 增量 37.86 s（对照 5.70 s / 含 cordis-wasm 43.56 s，timings 合计 75.85 s）、item2 294 / 73 / +221、**item3 变成 +16,939,352 B（16.15 MiB）** —— 唯一有变化的一项是第 3 项：T10 改过 `crates/cordis-runtime/examples/wasm_host.rs`（示例宿主补完 §9.3 的九步），`wasm_host` 从 18,212,592 B 变 18,506,264 B（+293,672 B = +286.8 KiB），`hello` 不变（1,566,912 B）；库源码 / `guest/` / 根 `Cargo.lock` 都没变，所以其余八项与轮 1–3 同量级：item4 p50 74.53 ms / p95 80.97 ms、item5 p50 0.045 / p95 0.056 ms、item6 66.7 KiB/实例、item7 p50 0.208 / p99 0.250 µs、item8 线程 1/1 与 CPU 0.0 / 0.0 ms、item9 类型化 p50 0.458 / p99 0.500 µs、动态桥 p50 0.666 / p99 0.875 µs（比值 1.45× / 1.75×）。**第 3 项仍超建议接受线（16.15 MiB > 8 MiB）且仍低于触发复核线（20 MiB）**，下一步同 §2 注 2 —— 交付态按 16.15 MiB 记。

结论：四次复跑的差异都在**可解释范围**，逐项口径：**第 1 项 ±1–3%**（37.26 / 37.71 / 38.11 / 37.86 s）；**第 2 / 8 项计数 / 线程 / CPU 为 0**；**第 3 项同会话内字节数为 0**（跨会话重编 ≤300 B 差见 §2 注 5；+0.28 MiB = +293,672 B = +286.8 KiB 是 T10 改示例宿主造成的，已对账）；**第 6 项同会话内 66.7 KiB 稳定**（跨会话读数 66.7–69.6 KiB/实例，见 §2 注 6）；**第 4 项 ±1–3%**（p50 74.39 / 75.03 / 74.46 / 74.53 ms）；**第 5 项 p50 0.045–0.054 ms（微秒级样本，轮 2 比轮 1 +9 µs = +20%，仍在 5 ms 线两个数量级以下）**；**第 7 项 p50/p99 差 < 1 ns**（0.208–0.250 µs）；**第 9 项亚微秒级**（类型化 p50 0.458–0.500 µs、动态桥 p50 0.625–0.667 µs；p99 0.833–0.875 µs；单个离群 max 6.4 / 9.7 µs 不影响 p99）。没有一项因复跑跨越建议线（**指 T11 的轮 1–4，当时 ticker 未接线**）。

**T12 第 8 项重测（commit `2f91ac470527aa331ae5ff17d48a5b71722639e9`，2026-12-23T06:54:05Z–06:54:32Z；只跑第 8 项、环境同 §1，其余八项未重测）**：`auto_tick = None` 线程 1 / 1、CPU 0.0 ms（0 ticks，与 T11 相同）；`auto_tick = Some(5ms)` 线程 2 / 2、CPU **5–7 ticks = 50–70 ms**（本卡三次 6 / 7 / 6 ticks = 60 / 70 / 60 ms；Tester 独立复跑 5 / 7 / 6 ticks = 50 / 70 / 60 ms，一次 50 ms 踩线）。**线程线过、CPU 线越**（50–70 ms 超 10 ms 接受线；50 ms 触发线附近 / 之上）；判定与处置见注 1 / 注 4 与 §7。

## 5 九项与方案 §9.5 测法的对应与偏差（诚实记账）

| # | 方案 §9.5 的测法 | 实际测法 | 偏差 |
| --- | --- | --- | --- |
| 1 | `cargo build --release -p cordis-wasm --timings`；对照 = 同一 commit 不带 cordis-wasm 的 release 构建 | 对照 = `--workspace --exclude cordis-wasm`；实验组 = `--workspace --timings`（**整 workspace** 而不是 `-p cordis-wasm` 单包） | 口径差异：增量取「整个 workspace 含 cordis-wasm」减「整个 workspace 不含 cordis-wasm」，比「-p cordis-wasm 单包 vs 不带」更贴近「每个开发为这个后端多付多少」（方案 §9.5 的原意）；两组的公共部分（core / loader / 插件包）互相抵消。**flag 不对称**：实验组多带 `--timings`（写一份 HTML 报告），它只加一份很小的报告开销 —— 实测 `--timings` 的 43 个 unit 里 wasmtime*/cranelift* 的累计 75.85–76.92 s 远大于这层开销，wall time 的差在 ±1–3% 抖动之内（对照组 5.60–5.70 s、实验组 42.96–43.56 s，四次一致），**对「≤ 60 s 过」的判定无影响**；不改判定、也不为它多跑一次构建 |
| 2 | 同方案 | 同方案（`cargo tree -p cordis-wasm` vs `-p cordis-runtime`） | 无 |
| 3 | `--example wasm_host` vs `--example hello`；`size` / `cargo bloat --release -n 20` | 同方案的两个 example + `size` + `nm -S --size-sort --radix=d` 取 top 10 | **`cargo bloat` 未执行**（容器没装、本卡不加工具 / 依赖）：用 `size`（text / data）与 `nm`（top 10 符号 + 占 `.text` 比例）给等价信息；`nm` 名未 demangle |
| 4 | 20 次 `Component::new`，p50 / p95；记组件字节数 | 同方案 | 无 |
| 5 | 20 次 `instantiate` + `init` + `configure` + `start`，p50 / p95 | 组件只编译一次并复用，20 次 `WasmPluginFactory::spawn` 到收敛（`build_store` + 实例化 + 四阶段）再 `dispose`，p50 / p95 | 用公开入口 `spawn` 测完整 `apply`（含 `Store` / `Linker` 建与四阶段），不是把裸 `instantiate` 从库里拆出来单测；`dispose` 不在计时内 |
| 6 | 空插件 50 实例（`max_instances` 64），`VmRSS` 前后差 ÷ 50；`Component::resources_required()` 静态估算 | 同方案（`hello` 当空插件；默认 `max_instances` 就是 64，程序 assert） | 无（静态估算 1,088 KiB 按整页算，实测 RSS 只算碰过的页，且共享基线记在 before 里 —— 两者的差就是这两点，不是矛盾） |
| 7 | 1000 次无操作服务调用，p50 / p99（µs） | 宿主（原生消费者）经类型化代理调提供方 guest 的 `noop` 1000 次（跨边界一次；预热 50 次） | 无实质偏差（调用方是原生消费者，跨一次边界） |
| 8 | `auto_tick = None` vs `Some(5 ms)` 各 10 s；`Threads` 与 utime+stime 增量 | 同方案（`/proc/self/status` 的 `Threads`、`/proc/self/stat` 的 utime+stime，`USER_HZ=100` → ×10 ms）；T12 只重跑第 8 项（命令与 commit 见 §1 的 T12 行） | 无；结果见注 1 / 注 4（T11 未接线时两模式都是 0 额外线程；**T12 已接线**：`None` 0 额外线程 / 0.0 ms，`Some(5ms)` 1 条 ticker 线程（名字归属见 §4.20）/ 50–70 ms） |
| 9 | 两个插件（A 提供、B 消费），B 调 A 的 `noop` 1000 次，`Instant` 记每次；与类型化路径的同一条 `noop` 对照 | 宿主调 B 的 `probe.once()` 1000 次，每次 `Instant` 记；B 在 guest 里调一次它 import 的 A 的 `noop`；两条路径（类型化 `func_wrap` / 动态 `func_new + Val`）用**同一份**两个组件、同形状接口、同一循环 | **计时点挪到宿主侧**：guest 里没有时钟（不授 WASI，`std::time` 在 guest 里不可用），所以每次计时是「宿主 → B → 过桥 → A」两跳，而不是方案原文的「B 自己 loop 1000 次、每次记」；两跳是两条路径各自都要付的同一段宿主↔guest 边，所以逐项对称、比值可比；方案原文的「B 调 A 的那一跳」就是这里的中段。测法记在本表，请负责人知道差异 |

## 6 未执行 / 替代（不编数字）

| 项 | 状态 | 原因与替代 |
| --- | --- | --- |
| 第 3 项的 `cargo bloat --release -n 20` | **未执行** | 容器里没有 `cargo-bloat`，本卡不加依赖 / 工具（约束：不加新依赖）。替代证据 = `size` 的 text / data 字节数 + `nm -S --size-sort --radix=d` 的 top 10 符号及占 `.text` 比例（§3.2；命令 + 原始输出行都在 §3 与驱动输出里） |
| 真机 / 跨平台（Windows / macOS 宿主、x86_64、真机 CPU） | **未执行** | 九项的两次复跑都只在**一个** arm64 容器（Docker Desktop VM，12 vCPU）里；方案 §9.5 的「同一张表不混两个环境」要求本表只报这一个环境。换平台 / 真机要另起一张表重跑（`scripts/measure-resources.sh` 可直接复用） |
| 第 8 项的「开 ticker = 1 线程」那一格 | **已接线并重测（T12）** | T11 时未接线（两模式都只有主线程、判「未接线」）；T12 把 `auto_tick = Some(interval)` 的 epoch ticker 线程接上并重测：`None` 线程 1 / CPU 0.0 ms、`Some(5ms)` 线程 2 / CPU 50–70 ms（超 10 ms 接受线；50 ms 触发线附近 / 之上——本卡 60–70 ms 越线，Tester 一次 50 ms 踩线；**已签（2026-12-23）：可接受（不触发复核）**，见 §2 注 1 / 注 4 与 §7） |
| 第 9 项「B 在 guest 里自己 loop 1000 次」 | **未执行（测法替换）** | guest 无时钟（不授 WASI）；改为宿主侧调 `probe.once()` 1000 次、每次在宿主 `Instant`（见 §5 第 9 行）。数字是「宿主 → B → A」两跳的每跳耗时，不是「B 内循环 1000 次的逐跳手写计时」 |

## 7 K-2 首轮复核结论（一页；已签（2026-12-23）：可接受（未触发））

**K-2 的判据**（方案 §11.3）：§9.5 的实测表里有**任一项越过「建议触发复核线」**，且负责人判「不可接受」→ 触发复核（复核时点：首轮实测后、以及每次 wasmtime 升级后；判者：项目负责人（CTO 出表）；收的顺序：关调试信息 → 加缓存 → 降默认实例上限，仍不可接受 → 回退仅原生插件）。

**本表的数字事实**（§2；第 1–7 / 9 项为 T11 两次复跑一致，第 8 项为 T12 重测）：

1. **T12 重测后有一项到达 / 越过「建议触发复核线」**：**第 8 项 `auto_tick = Some(5ms)` 的 10 s CPU = 50–70 ms**（5–7 ticks，`USER_HZ = 100` 的 10 ms 粒度；本卡 6 / 7 / 6 ticks = 60 / 70 / 60 ms，Tester 独立复跑 5 / 7 / 6 ticks = 50 / 70 / 60 ms，一次正好 50 ms 踩在触发线上；commit `2f91ac4…`，2026-12-23T06:54Z），且 `auto_tick = None` 那格不变（0 ticks）。裸 5 ms 唤醒线程对照 40–60 ms（注 4）说明来源是 5 ms 唤醒本身、不是实现低效。按 §11.3 的 K-2 判据（「越过触发复核线，**且**负责人判不可接受」），「是否可接受」归负责人判 —— 本卡不替负责人拍板；**负责人 2026-12-23 已判「可接受」⇒ 本轮 K-2 结论 = 可接受（未触发）（已签）**。其余项：第 1 项（37.3–37.7 s vs > 180 s）、第 4 项（74–75 ms vs > 500 ms）、第 9 项动态桥 p99（0.83–0.88 µs vs > 1 ms）都离触发线有数量级余量。
2. **越过「建议接受线」的有两项**：① **第 3 项 宿主 release 产物增量 = +15.87 MiB（T9 基线）/ +16.15 MiB（合入 T10 的交付态）**（> 8 MiB 接受线，< 20 MiB 触发复核线）；下一步按 §9.5 的退路顺序写死在 §2 注 2：先关调试信息（本构建已无 DWARF；剩下可省的只有符号表，`.text` 11.21 / 11.37 MiB 说明 strip 后仍高于 8 MiB）→ 加缓存（与体积无关）→ 降实例上限（与体积无关）。② **第 8 项 `Some(5ms)` CPU 50–70 ms**（> 10 ms 接受线；50 ms 触发线附近 / 之上，见第 1 条与注 1 / 注 4）。**本卡不改实现、不改限额、不改方案的建议线。**
3. 其余项：第 4 / 5 / 6 / 7 / 9 项在建议接受线内；第 2 项只记录不设线；**第 8 项线程数一格对**（`auto_tick = None` 额外 0 / `Some(5ms)` 额外 1 条 ticker 线程；T12 已接线，不再是「未接线 / 待负责人」）。`Threads` 只数总数，额外那条的 `wasm-epoch` 归属由 `docs/test-baseline.md` §4.20 的线程观察用例证。

**结论（已签，2026-12-23）：本轮 K-2 = 可接受（未触发），不触发复核。** 理由：按 §11.3 的 K-2 判据，越过触发复核线只是触发条件的一半，另一半是负责人判「不可接受」—— **负责人 2026-12-23 已签：可接受**（原文「没问题啊，这点代价比 node 技术栈要好吧」），所以首轮 K-2 结案为「可接受（未触发）」。机械判定照旧如实记：**第 8 项越触发复核线这一半已经满足**（50–70 ms；独立复跑一次 50 ms 踩线），第二半由签字给出的是**否**（不判不可接受）。其余判定不变：九项里除第 8 项 CPU 外没有越过触发复核线的项；第 3 项仍超接受线（交付态 16.15 MiB > 8 MiB）但低于 20 MiB 触发线（余量 3.8 MiB），**处置已签 = 按 §2 注 2 的下一步即可（不要求先 strip）**。**已签口径**：阈值按 §9.5 的建议线走（U-M4-02 的默认；负责人已采纳「接受线」与「建议触发复核线」两列）；`max_instances` = **接受 64**、`MAX_EVENT_DRAIN` = **接受 64**；**M4 已完成（2026-12-23）**。

**已知（不重复触发 K-2）**：第 8 项超接受线（≤ 10 ms）是**已知**现象 —— 该接受线低于平台裸线程地板（5 ms 唤醒线程实测 40–60 ms，注 4），**线不改**（阈值仍按 §9.5 的建议值，已签），**后续复测仍会显示超接受线，但不重复触发 K-2**。

**签字栏（已签，2026-12-23）**

| 签字项 | 内容 | 签字 / 日期 |
| --- | --- | --- |
| 接受线（§9.5 两列建议值）是否采纳 | **采纳**（按 §9.5 两列建议值） | 负责人 ／ 2026-12-23 |
| 「建议触发复核线」是否采纳（K-2 的触发判据） | **采纳**（按 §9.5 两列建议值） | 负责人 ／ 2026-12-23 |
| 本轮 K-2 结论 | **可接受（未触发）** | 负责人 ／ 2026-12-23 |
| 对第 3 项超线的处置 | **按 §2 注 2 的下一步即可**（不要求先 strip 或加缓存再复测） | 负责人 ／ 2026-12-23 |
| 第 8 项 ticker 已接线后的 CPU 读数（50–70 ms / 10 s，越 10 ms 接受线；50 ms 触发线附近 / 之上）是否判「不可接受」→ 触发 K-2 复核 | **可接受（不触发）** | 负责人 ／ 2026-12-23 |
| `max_instances` 阈值（默认 64，池级上限） | **接受 64** | 负责人 ／ 2026-12-23 |
| `MAX_EVENT_DRAIN` 阈值（64，池级上限） | **接受 64** | 负责人 ／ 2026-12-23 |

> 负责人答复原文（human 单 `w_f23a2949`，2026-12-23，done）：「没问题啊，这点代价比 node 技术栈要好吧」。

### 7.1 两条池级上限（T10 留给 T11 + 负责人；**已签 2026-12-23：`max_instances` = 64、`MAX_EVENT_DRAIN` = 64**，事实源见 `docs/test-baseline.md` §4.16.1）

| 阈值 | 现状（已签 2026-12-23；本卡当时不调） | 本次实测里能对上的数据 | 负责人签字 |
| --- | --- | --- | --- |
| `WasmLimits.max_instances`（池级上限，默认 **64**） | `crates/cordis-wasm/src/limits.rs` 的 `DEFAULT_MAX_INSTANCES = 64`；**上限判定已实现（本卡 T12，见 test-baseline §4.20）：`WasmPlugin::activate` 在 `spawn` / 建 `Store` 之前按 `live_count()` 卡上限，超限拒成 `wasm.trap` + message 说明宿主实例数上限（被拒不占名额）**；**阈值已签 = 64（2026-12-23）**（原「阈值归 T11 + 负责人」，见 test-baseline §4.16.1）；它同时是「一个宿主同时活着的实例数」的池级保护（失败实例延到 `Store` 释放才放位，§4.16.1） | 第 6 项：50 个空插件实例、`max_instances` 用默认 64，每实例 **66.7 KiB** 常驻（50 个共 +3,336 KiB；按这个量级 64 个满额 ≈ 4.2 MiB 常驻，仅作量级参考，不是线性外推承诺）；未发现有实例数相关的问题 | **接受 64**（2026-12-23） |
| `MAX_EVENT_DRAIN`（池级上限，**64**，crate 根导出） | 64 保持不变、不新增 `wasm.*` 码（T7 / T8 口径，test-baseline §4.14.2 ④；「阈值与复核归 T11 + 负责人」；**负责人 2026-12-23 已签：接受 64**）：一次最外层 drain 最多投 64 条、待投队列最长 64 条 | **不属于 §9.5 的九项** → 本次**未测**（不编数字）；它是事件排队 / drain 的防失控上限，与第 8 项的空闲开销不是同一件事 | **接受 64**（2026-12-23） |

> **已签（2026-12-23）**：阈值按 §9.5 的建议线走（U-M4-02 的默认；负责人已采纳接受线与触发复核线两列建议值）；本轮 K-2 = **可接受（未触发）**；**M4 已完成（2026-12-23）**（M4 的状态口径以 `docs/roadmap.md` §6 / §11 为准，§7 的签字是它的依据）。

## 8 修订记录

- **v1.6（2026-12-23，签字落定后的口径回填；不改读数、不改线、不改判定）**：① 负责人 2026-12-23 已签 §7 七行签字栏：接受线与「建议触发复核线」按 §9.5 两列建议值**采纳**、本轮 K-2 结论 = **可接受（未触发）**（原文「没问题啊，这点代价比 node 技术栈要好吧」）、第 3 项按 §2 注 2 的下一步即可、第 8 项 **可接受（不触发）**、`max_instances` = **接受 64**、`MAX_EVENT_DRAIN` = **接受 64**；② 状态行、§7 标题 / 第 1 条 / 结论 / 签字栏、§7.1 的现状列与表下注、§2 第 8 项判定列、注 1 / 注 2 / 注 4、§6 第 3 行，从「未签层」口径改成「已签」口径；③ §7 增**已知**说明：第 8 项超接受线（≤ 10 ms）因该接受线低于平台裸线程地板（40–60 ms），**线不改**、后续复测仍会显示超接受线、**不重复触发 K-2**；④ **不变**：九项读数、§9.5 建议线与两列阈值、§2 注 2 的下一步、历史版本（v1.0–v1.5）的记录原文；**M4 已完成（2026-12-23）**。
- **v1.5（2026-12-23，T12 独立验收后的 2 条文档 minor；不改程序、不改线、不改判定）**：① 第 8 项 CPU 读数区间按 Tester 独立复跑写准：**50–70 ms（5–7 ticks，`USER_HZ = 100` 的 10 ms 粒度）** —— 本卡三次 6 / 7 / 6 ticks = 60 / 70 / 60 ms，Tester 独立复跑 5 / 7 / 6 ticks = 50 / 70 / 60 ms（一次正好踩在 50 ms 触发线上）；同步 §2 第 8 项行、注 1 / 注 4、§4 末段、§5 第 8 行、§6 第 3 行、§7 第 1–2 条与结论、签字栏第 5 行；判定不变（越 10 ms 接受线；50 ms 触发线附近 / 之上；K-2 待负责人判、未签前记「待签 / 未结案」）。② `wiki/ops/roadmap.md` 的 T11「未做」旧口径同步到 roadmap v0.10（T11 已交、T12 两个缺口 + 第 8 项重测、K-2 记「待签 / 未结案」；不写 K-2 可接受）。③ 本轮只动本文件与 `wiki/ops/roadmap.md`。
- **v1.4（2026-12-23，T12 评审返工；不改读数、不改判定）**：① 注 1 与 §7 第 3 条补「`Threads` 只数总数、不读线程名；`wasm-epoch` 归属由 `docs/test-baseline.md` §4.20 的线程观察用例证」（评审 minor 4）；② §1 的 T12 行补 `git rev-parse HEAD` = `2f91ac470527aa331ae5ff17d48a5b71722639e9` 与 `rustc -V` / `cargo --version` 的实际输出（评审 minor 6）；③ §7 结论补「按建议线时第 8 项的机械条件（越触发复核线）已满足、判据第二半（负责人判不可接受）没有默认值 ⇒ 未签之前 K-2 记『待签 / 未结案』，不按可接受结案」（评审口径确认）。
- **v1.3（2026-12-23，T12 重测第 8 项；不改程序、不改线、不调间隔、只改本文件）**：① **第 8 项重测**（`auto_tick` ticker 已接线，commit `2f91ac470527aa331ae5ff17d48a5b71722639e9`，2026-12-23T06:54:05Z–06:54:32Z，环境同 §1，三次复跑）：`auto_tick = None` 线程 1 / 1、CPU 0.0 ms（同 T11 不变）；`auto_tick = Some(5ms)` 线程 2 / 2（主线程 + `wasm-epoch`）、CPU 6 / 7 / 6 ticks = 60 / 70 / 60 ms —— **线程线过、CPU 越 10 ms 接受线与 50 ms 触发线**。② 同步改：注 1（未接线 → 已接线 + 读数 + 判定）、注 4（补 T12 读数与裸 5 ms 唤醒线程 40–60 ms 的对照）、§2 第 8 项行、§4 末段（T12 重测段）、§5 第 8 行、§6 第 3 行、§7 第 1–3 条与结论（K-2 从「未触发（可接受）」改为「第 8 项越触发线，是否可接受待负责人判」）、签字栏第 5 行（「对第 8 项 ticker 线程未接线的处置」作废 → 改为第 8 项 CPU 读数是否可接受的签字项）、§1 补 T12 环境/commit/命令行。③ §7.1 的 `max_instances` 行注明「上限判定已实现（本卡 T12），阈值仍待签」。④ 其余八项未重测、沿用轮 1–4 的数；**M4 仍未签、仍不写「已完成」**。
- **v1.2（2026-12-23，T11 独立验收后的 3 条 minor 措辞；不改程序、不改数字、不改判定）**：① 「构建 / 产物逐字节可复现」的表述改准 —— 同会话内两次一致、**跨会话重编 ≤300 B 差**（Tester 独立重编 `wasm_host` 18,506,560 B vs 文档 18,506,264 B、`.text` 11,922,761 vs 11,922,889），新增 §2 注 5 并同步 §2 第 3 项 / §3.2 / §4 的第 3 项行；重算增量 16,939,648 B = 16.15 MiB，判定不变（超 8 MiB 接受线、未越 20 MiB 复核线）。② 第 6 项补读数波动区间（文档四轮 66.7 KiB/实例、Tester 与本卡 v1.1 冒烟 69.6 KiB/实例），新增 §2 注 6 并同步 §2 第 6 项判定列 / §4 第 6 项行；判定不变（过，离 2 MiB 线极远）。③ 本轮只动本文件与 PR 正文（程序、脚本、`roadmap` / `test-baseline` 均未动）。
- **v1.1（2026-12-23，T11 评审 minor 收口；判定不变）**：① 派生数字改**直接换算**（原写法混了两种取整法）：交付态第 3 项 `+16,939,352 B` = **16.15 MiB**（原写 16.16 MiB 是「两边各自四舍五入再相减」；15.87 MiB 那处是直接换算）、`wasm_host` 从 18,212,592 变 18,506,264 B = **+293,672 B（+286.8 KiB）**（原写 +285.0 KiB 是算错）、T10 带来的增量 **+0.28 MiB**（原写 +0.29 MiB）；`docs/roadmap.md` §11 的同一数字一并对齐；判定不变（超 8 MiB 接受线、未越 20 MiB 复核线）。② 第 8 项「对接受线」列由「**过**（注 1）」改「**未接线 / 待负责人**（注 1）」—— 两种模式实测 0 额外线程是因为 `auto_tick` 线程未接（不是测到「1 线程 = 过」），签字人别有「实测通过」的误读；§7 的「其余项」条目同步改。③ §1 commit 行补：轮 3 的 worktree = `9842f58` 的树（`env.commit` 记的是库代码基线 `4922218`），复跑方据此对齐。④ §4 汇总句改成逐项口径（第 1 / 4 项 ±1–3%；第 5 项 p50 0.045–0.054 ms、轮 2 比轮 1 +9 µs；第 7 项 < 1 ns；第 9 项亚微秒、单个离群 6.4 / 9.7 µs；第 2 / 3 / 6 / 8 项为 0）。⑤ §5 第 1 行补 flag 不对称说明（实验组多带 `--timings`，开销 <1%，落在抖动内，不改「≤ 60 s 过」判定）。⑥ `scripts/resource-measure/src/main.rs` 三处 panic 面收紧：`percentile` 空样本显式 assert、`/proc/self/stat` 用 `.get()` 取第 11 / 12 字段、RSS 下降由 `saturating_sub` 改为显形 panic；`scripts/measure-resources.sh` 在第 1 项两次构建上方加同口径注释（行为不变）。**九项数字一个没变（判定也不变）**：本轮不重跑九项大测量，只跑最小门禁（`bash -n` / fmt 两个 workspace / 测量 crate 的 clippy + release 构建 + 三项冒烟 / `lint-wiki`）。
- **v1.0（2026-12-23，T11）**：首轮九项填表（轮 1 `04:51:19Z`、轮 2 `04:53:36Z`；轮 3 = 最终代码状态 `05:01:49Z`；轮 4 = 合入 T10 / PR #55 后的交付态 `4836597b`、`05:06:25Z`，第 3 项按交付态记 16.15 MiB，见 §4）+ K-2 首轮复核一页（结论 = 未触发（可接受），待签字）+ §7.1 两条池级上限随表交负责人；新增可复跑驱动 `scripts/measure-resources.sh`、第 4–9 项程序 `scripts/resource-measure/` 与实测用 guest 组件 `scripts/resource-measure/guest/`；同步 `docs/roadmap.md` §6 / §7 / §11 / §12（v0.9 补记一条，不改 M4 口径）与 `docs/test-baseline.md` §4.19 的交叉引用。
