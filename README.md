# cordis-rs

Rust 重写 **Cordis V4**（deepseek-harness 的 `vendor/` 七个包：`cordis` + `loader` + `include` / `group` / `timer` / `hmr` / `logger-console`）的全部核心能力。

> 不追求逐行一比一翻译 JS 实现；按 Rust 的机制重建等价能力。
> **不是重写 dsh**：agent / session / preset / Host Ports / 引擎协议 / 外壳都不在本项目范围（见 [docs/roadmap.md](docs/roadmap.md) §8）。

## 核心思路

**单线程逻辑内核 + 两级插件模型**

- **内核**：`tokio` 单线程运行时（current_thread + LocalSet），Context / Fiber / Registry 状态 `!Send`，对齐 Cordis 在 JS 中的确定性语义。
- **Tier 1 原生插件**：进程内 Rust crate，`Rc<dyn Any>` 类型化服务对象，零序列化；loader / timer / logger / hmr 等核心插件都在这一层。
- **Tier 2 动态插件（里程碑 M4，2026-12-22 由可选扩展 A 升为目标，D18；**已完成（2026-12-23）**：K-2 首轮复核已签（2026-12-23）：可接受（未触发）；实现与三条退出条件已具备（2026-12-23，T10 收尾；T12 补齐 `max_instances` 上限判定与 `auto_tick` ticker 线程）、T11 资源实测与 K-2 复核材料已交并已签）**：Wasm Component Model（wasmtime + WIT）—— 宿主不重编自身即可装 / 卸 / 热换第三方插件，内核零特化（移掉 `cordis-wasm` 后内核与既有测试仍绿）。

## Quickstart

最短可跑路径（所有命令都在**仓库根**执行）：

```bash
rustup target add wasm32-wasip2      # 编 guest 组件要这个 target
bash scripts/build-guest-fixtures.sh # 干净 checkout 先跑它：hello.wasm 是 guest/.gitignore 里的构建产物
cargo run -p cordis-runtime --features wasm --example wasm_host
```

终端预期输出（节选；**完整输出逐字见 [docs/plugins/hello.md](docs/plugins/hello.md) §6**，命令与输出以该节为事实源，两处需同步改）：`helloworld` 出现一次，四阶段 `phase init` → `phase configure` → `phase start`，关停时 `phase stop` 与逆注册序的 `cleanup c` / `cleanup b` / `cleanup a`，末尾 `== 关停完成 ==`：

```text
== wasm_host 示例（方案 §9.3 的九步；hello 插件目录：guest/hello；热换夹具根：crates/cordis-wasm/tests/fixtures） ==
[info] wasm:hello hello: phase init
[info] wasm:hello hello: phase configure
[info] wasm:hello hello: phase start
[info] wasm:hello hello: helloworld
(……省略：中间的实例账本转移日志、greeter 热换两幕……)
[info] wasm:hello hello: phase stop
[info] wasm:hello hello: cleanup c
[info] wasm:hello hello: cleanup b
[info] wasm:hello hello: cleanup a
[info] wasm:hello name=hello instance=1 phase=Disposed effects=3
(……省略：尾部四行 `== 第 N 步 ==` 观察面……)
== 关停完成 ==
```

- 第一次编宿主会拉 wasmtime 的依赖树（几分钟，冷编译属预期）。
- 干净 checkout 里还没有 `guest/hello/hello.wasm`：它是 `guest/.gitignore` 里的构建产物（根 `.gitignore` 没有 wasm 条目），不先跑 `bash scripts/build-guest-fixtures.sh` 会在装插件时报 `wasm.artifact`。
- 示例宿主默认读 `guest/hello`、热换夹具根 `crates/cordis-wasm/tests/fixtures`；也可显式传：`cargo run -p cordis-runtime --features wasm --example wasm_host -- guest/hello crates/cordis-wasm/tests/fixtures`。

```bash
# 装好插件再起宿主（M5：`rscordis`，命令面见 docs/plugin-distribution.md §5.3）
cargo build -p rscordis                 # 产物：target/debug/rscordis（`cargo run -p rscordis -- …` 等价）
mkdir -p /tmp/cordis-home
target/debug/rscordis --home /tmp/cordis-home plugin add guest/hello --yes   # 本地目录来源：校验 + 落盘 + 探针 + 启用
target/debug/rscordis --home /tmp/cordis-home                              # 无子命令 = 起宿主；Ctrl-C（SIGINT）干净退出
# registry 来源（真 GHCR）：add <name>@<version> --registry <host>，例：
#   target/debug/rscordis --home /tmp/cordis-home plugin add helloworld@0.1.0 --registry ghcr.io/casper-mars --yes
# 发布侧（打包 + 推组件）：也要一个 home（同样 `--home`；静态校验要 host.yaml 的限额、暂存走 <home>/.tmp/）
target/debug/rscordis --home /tmp/cordis-home plugin pack guest/hello -o /tmp/hello-0.1.0.wasm
target/debug/rscordis --home /tmp/cordis-home plugin publish /tmp/hello-0.1.0.wasm --ref ghcr.io/casper-mars/hello:0.1.0
```

`pack` / `publish` 需要**可解析的 home**（`--home` > `CORDIS_HOME` > `~/.cordis`），会建 `<home>/`、`<home>/.lock`、`<home>/.tmp/`（同一 home 上并行跑会撞排他锁 → `plugin.state_conflict`，退出 7）；它们**不写** home 里的状态文件（`cordis.lock` / `plugins.yaml` / `plugins/`）。`pack` 的 `-o` 不能落在源目录里（会盖掉源组件 → `plugin.usage`，退出 2），`--ref` 的仓库名 / tag 与清单不一致只打 warning、不改退出码。细节见 [docs/plugin-distribution.md](docs/plugin-distribution.md) §5.10。

宿主的全部可变状态都在 `--home` 那个目录里（`cordis.yaml` / `plugins.yaml` / `cordis.lock` / `plugins/<name>/<version>/`），两个 home 之间不共享任何文件；`rscordis plugin list` 看已装与启停，`plugin remove` 三处清干净。各子命令与退出码见 [docs/plugin-distribution.md](docs/plugin-distribution.md) §5.3。

**完整教程：写插件 → 编成组件 → 装（放目录 + 配一行；M4 交付时没有安装器，安装器属 M5 = issue #6，现已落地 `rscordis plugin add`，手工装法仍可用）→ 跑起来 → [docs/plugins/hello.md](docs/plugins/hello.md)**（helloworld 使用示例：清单字段、能力与限额、错误码、怎么把插件接进自己的宿主）。

## 必须保留的核心能力

Context 树（isolate / intercept）· 依赖注入与收敛 · Fiber 生命周期 · 可逆 Effect（generation 拥有、LIFO、异步清理、卸载期拒绝注册）· 五种事件派发 + context 过滤 · 配置 schema / 惰性 / volatile 更新（不做表达式，D9）· Loader entry 树 / group / include / patch · 核心插件（timer / logger-console / include / group）· HMR · 可观测性。

## 里程碑状态

| 阶段 | 内容 |
| --- | --- |
| M0 | 能力账本：dsh cordis + loader 语义与本地补丁逐项对照（已完成） |
| M1 | 内核：Context / Service / Event / Fiber / Effect + 单线程 runtime（已完成） |
| M2 | 配置 + Loader：schema、惰性、volatile、entry 树 / group / include / patch / 热重读（已完成） |
| M3 | 核心插件 + HMR：group / include / timer / logger-console / hmr（已完成） |
| M4 | Wasm Component 动态插件运行时（依赖 M3；2026-12-22 升为目标，D18；**已完成（2026-12-23）**：**K-2 首轮复核已签（2026-12-23）：可接受（未触发）**；实现与三条退出条件已具备（2026-12-23，T10 收尾；T12 补齐 `max_instances` 上限判定与 `auto_tick` ticker 线程）；T11 资源实测与 K-2 复核材料已交并已签（`docs/tech/m4-resource-measurement.md` §7）**：`cordis-wasm` + guest SDK + 17 行语义对拍缺项 0 + AC-09 零特化判据；退出条件与判据见 roadmap §6 / §11） |
| M5 | 插件分发与市场链路（依赖 M4（已完成）；2026-12-23 由「可选 B」升为目标，D19；CLI = `rscordis`，落本仓库；**进行中（未完成）**：已合入 `feature/cordis-rs-4` 的卡 = T1 store 数据层 / T2 命令面与 `wkg` 适配器 / T3 宿主接线 / T4 本地生命周期 / T5 升级回滚 / T7 registry 来源 / T8 索引与检索 / T10 发布侧（`pack` / `publish` + 真实 GHCR 端到端，本卡）；T6 `doctor` 已合入 `feature/cordis-rs-4`（PR #75）；T9 vendored 来源已交（PR #76，待合入）——所以 M5 尚未完成；退出条件见 roadmap §7；验收含真实 GHCR 推送） |

## 文档

- 路线图：[docs/roadmap.md](docs/roadmap.md)（v0.13）
- 技术方案：[docs/technical-design.md](docs/technical-design.md)（v0.4）
- 能力账本：[docs/parity.md](docs/parity.md)（§10 = Tier 2 语义对拍账本）· 行为基线：[docs/test-baseline.md](docs/test-baseline.md)（§4.18 = M4 汇总）
- 内核库 API 最小契约：[docs/embedding-contract.md](docs/embedding-contract.md)（v1.19）
- M4 技术方案：Wasm Component 动态插件运行时 v1.1：[docs/tech/m4-wasm-runtime-design-v1.1.md](docs/tech/m4-wasm-runtime-design-v1.1.md)（v1.1 方案；输入 = issue #5 2026-12-17 正文，issue 未改；含 2026-12-23 §0 七条落地回填勘误；v1.1 相对 v1.0 在 U-M4-06 上改过一次方向；退出条件与判据见 roadmap §6 / parity §10 / test-baseline §4.11–§4.18）
- Wasm 插件入门（helloworld 使用示例：写插件 → 编成组件 → 装 → 跑起来）：[docs/plugins/hello.md](docs/plugins/hello.md)
- M1 内核技术方案：[docs/tech/m1-kernel-design-v1.1.md](docs/tech/m1-kernel-design-v1.1.md)
- 后置背景（不在目标）：[docs/embedding-compatibility.md](docs/embedding-compatibility.md)
- 插件分发与安装（M5 现行口径：home 布局 / 包格式与载荷摘要 / 命令面与退出码 / 索引 / 发布侧 `pack` `publish` / `wkg` 0.16.x）：[docs/plugin-distribution.md](docs/plugin-distribution.md)（技术方案：[docs/tech/m5-plugin-distribution-design-v1.2.md](docs/tech/m5-plugin-distribution-design-v1.2.md)）
- 知识层（wiki）：[wiki/index.md](wiki/index.md)
