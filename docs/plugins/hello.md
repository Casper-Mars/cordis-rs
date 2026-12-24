# 写一个 Wasm 插件：helloworld 使用示例

> 第一次写 Cordis Wasm 插件的人照着做就能跑：写一个只输出 `helloworld` 的 Wasm 插件 → 编成组件 → 装（放目录 + 配一行）→ 在终端看到输出。
> §6 的两条命令在干净 checkout 上实跑过（2026-12-23；rustc 1.100.1 / cargo 1.100.1，`wasm32-wasip2` target 已在容器内；Linux aarch64 容器 `rust:1-slim-bookworm`，`CARGO_TARGET_DIR=/target`），§6 的终端输出是那次运行的**原样拷贝**。
> 底本：`guest/hello`（插件源）、`crates/cordis-runtime/examples/wasm_host.rs`（宿主接线九步）、`scripts/build-guest-fixtures.sh`（构建）。
> 这篇是**使用示例**，不是分发方案：分发 / 市场链路是里程碑 **M5**（2026-12-23 升为目标，D19；issue #6，`docs/plugin-distribution.md`），本文不涉及。

## 1 这篇能带你走通什么

一条最小但有代表性的路径：

1. 写一个插件（四阶段，`start` 里打一条 `helloworld` 日志 + 登记三条清理）。
2. 把它编成 Wasm Component（`wasm32-wasip2`）。
3. 「装」它：**一个目录（`manifest.yaml` + 组件 `.wasm`）+ 宿主配置里一行 `name`**——M4 交付态没有安装器（安装器与分发 / 市场属 M5，issue #6）。
4. 跑起来：终端依次看到 `phase init` / `phase configure` / `phase start` / `helloworld`，关停时看到 `phase stop` 与按逆序跑的 `cleanup c` / `cleanup b` / `cleanup a`。

读完你会知道：清单每个字段什么意思、能力与限额在哪张表、错误码怎么查、怎么把插件接进自己的宿主（九步），以及本期**不做什么**。

## 2 前置

```bash
rustup target add wasm32-wasip2     # 编 guest 组件要这个 target（只编宿主不需要）
cargo --version && rustc --version  # 工具链由仓库根 rust-toolchain.toml 固定（1.100.1，含 clippy / rustfmt）
git status --short                  # 干净 checkout：应为空
```

- 所有命令都在**仓库根**执行（`guest/` 是仓库里的独立 workspace，别 `cd` 进去改宿主命令）。
- 干净 checkout 里**还没有** `guest/hello/hello.wasm`：它是 `guest/.gitignore` 里的构建产物，§4 第一条命令会生成它。
- 构建产物落点：宿主走 Cargo 默认（`target/`）；guest 由 §4 的脚本编到 `CARGO_TARGET_DIR`（不设就是 `guest/target/`）。本文实跑用了 `CARGO_TARGET_DIR=/target`（容器形态，两处都 gitignore）。
- 第一次编宿主会拉 wasmtime 的依赖树（几分钟，冷编译属预期）。

## 3 写插件

以仓库里的 `guest/hello` 为例（照它新建自己的插件也一样）。

### 3.1 目录与清单

`guest/hello/` 下四个文件：`Cargo.toml` / `build.rs` / `manifest.yaml` / `src/lib.rs`。清单：

```yaml
manifest: 1
name: hello
version: 0.1.0
runtime: wasm-component
api: ">=0.1.0 <0.2.0"
entry: hello.wasm
subscribe: []
emit: []
capabilities: [log, effect]
```

| 字段 | 必填 | 含义与约束 |
| --- | --- | --- |
| `manifest` | 是 | 清单格式版本，本期只能是 `1`（别的值 `wasm.manifest`） |
| `name` | 是 | 插件名：进 fiber 名 / 日志 label / 注册表键；非空、≤ 64 字符、`[A-Za-z0-9._-]` |
| `version` | 是 | 插件自身版本（semver）；用于观察与热换（§9），不参与兼容性判断 |
| `runtime` | 是 | 本期只能是 `wasm-component` |
| `api` | 是 | 契约版本范围（semver）；要覆盖宿主契约版本 `0.1.0`，否则 `wasm.api_version` |
| `entry` | 是 | 组件的**文件名**（相对清单所在目录，不能跳出该目录，`.wasm` 结尾）—— 宿主按它读组件字节 |
| `subscribe` | 否（`[]`） | 订阅的事件名（必须在宿主事件表里） |
| `emit` | 否（`[]`） | 会发出的事件名（必须在宿主事件表里） |
| `capabilities` | 否（`[]`） | 用到的宿主接口能力：`log` / `timer` / `effect` / `event`，缺一项就 `wasm.capability_denied`（§8） |

- **不写 `provides` / `requires`**（v1.1 起删除）：提供 / 依赖哪些服务从组件 import / export 的类型推导，清单再写一遍就是两份事实源。
- **未知字段拒收**：清单是安全边界，多写一个字段（包括旧清单里的 `provides`）报 `wasm.manifest` 并指出字段名。

### 3.2 插件本体（只依赖 `cordis-plugin-sdk`）

下面三个代码块为排版删掉了大部分注释（只保留了少数行内注释，如 `configure` 里那行 `// 宿主 entry 没写 config → JSON null → ()`）、`//!` 模块文档与 `Cargo.toml` 的 `description` 字段，**逐字底本**见 `guest/hello/`（`Cargo.toml` / `build.rs` / `src/lib.rs`）。

`guest/hello/Cargo.toml` 只有一份依赖（`[dependencies]` 与 `[build-dependencies]` 都是同一个 SDK，没有第二个第三方 crate）：

```toml
[package]
name = "hello"
version = "0.1.0"
edition = "2021"
publish = false

[lib]
crate-type = ["cdylib"]

[dependencies]
cordis-plugin-sdk = { path = "../cordis-plugin-sdk" }

[build-dependencies]
cordis-plugin-sdk = { path = "../cordis-plugin-sdk" }
```

`guest/hello/build.rs` 一行（按清单 `capabilities` 生成 world 与胶水，插件作者不手写 WIT）：

```rust
fn main() {
    let manifest = format!("{}/manifest.yaml", env!("CARGO_MANIFEST_DIR"));
    cordis_plugin_sdk::build::generate_world(manifest).expect("generate the hello guest world");
}
```

`guest/hello/src/lib.rs`：四阶段 + `helloworld` + 三条清理：

```rust
use cordis_plugin_sdk::{Config, Ctx, Plugin};

const CLEANUP_LABELS: [(&str, &str); 3] = [
    ("hello/a", "cleanup a"),
    ("hello/b", "cleanup b"),
    ("hello/c", "cleanup c"),
];

#[derive(Debug, Default)]
pub struct Hello;

impl Plugin for Hello {
    fn init(&mut self, ctx: &Ctx) {
        ctx.log("hello").info("phase init");
    }

    fn configure(&mut self, ctx: &Ctx, config: Config) -> Result<(), String> {
        let _: () = config.parse()?;          // 宿主 entry 没写 config → JSON null → ()
        ctx.log("hello").info("phase configure");
        Ok(())
    }

    fn start(&mut self, ctx: &Ctx) -> Result<(), String> {
        ctx.log("hello").info("phase start");
        ctx.log("hello").info("helloworld");
        for (label, tag) in CLEANUP_LABELS {
            let ctx = *ctx;
            ctx.effect(label, move || {
                ctx.log("hello").info(tag);
            });
        }
        Ok(())
    }

    fn stop(&mut self, ctx: &Ctx) {
        ctx.log("hello").info("phase stop");
    }
}

cordis_plugin_sdk::export_plugin!(Hello);
```

要点：

- 四个阶段 `init` / `configure` / `start` / `stop` 是 `Plugin` trait 的四个方法；`stop` 之后宿主按逆注册序跑清理（内核 LIFO）。
- 日志走宿主接口：`ctx.log("hello").info("helloworld")` → 内核 `Logger`（插件**不碰 stdout**；本期不授 WASI，见 §8）。
- `configure` 里 `config.parse::<()>()` 解析宿主 entry 的空配置；解析失败宿主管它叫 `config.invalid`（插件侧 `Failed`）。
- `ctx.effect(label, ..)` 登记清理：每条对应内核一条 effect，卸载时每条恰好跑一次。

新插件要进 `guest/Cargo.toml` 的 `members`（`guest/` 是独立 workspace，不在宿主 workspace 里）。注意 `guest/` **搬不出仓库树单独编**：SDK 的 `build.rs` 用 `include_str!` 读仓库里的契约正文 `crates/cordis-wasm/wit/cordis-plugin.wit`。

## 4 编成组件

```bash
bash scripts/build-guest-fixtures.sh
```

这一条做两件事（干净 checkout 先跑它）：

- 把 `guest/` 这个独立 workspace 按 `wasm32-wasip2 --release` 编一遍；
- 把 `hello.wasm` 放到 `guest/hello/`（与 `manifest.yaml` 同目录、文件名 = 清单 `entry:` 的值）；顺带重写 `crates/cordis-wasm/tests/fixtures/` 下的 19 份夹具（已提交进仓库，与提交版逐字节一致）。

脚本内部对 hello 做的就是下面两步（想只编 hello 可以照这个来；本次实跑走的是上面的脚本那条）：

```bash
cd guest
cargo build --release --target wasm32-wasip2
cp target/wasm32-wasip2/release/hello.wasm hello/hello.wasm
```

（设了 `CARGO_TARGET_DIR` 时产物在 `$CARGO_TARGET_DIR/wasm32-wasip2/release/hello.wasm`，自己 cp 到 `hello/hello.wasm`。）

本次实跑的产物：`104384` 字节，`sha256 = 7c83059e02bf2c49ef26737fabedca6f569eccdfa59dbf8b392ab317f9158ca8`（同源 / 同锁 / 同工具链可复现，与提交的夹具逐字节一致；换工具链可能有差——判据是 §6 的文本行，不是这个 hash）。

## 5 装（`rscordis plugin add`，或手工放目录 + 配一行）

**一条命令装完（M5 / T4 起，本地目录来源）**：

```bash
# 仓库根；home 缺省 $HOME/.cordis，用 --home <dir> 或 CORDIS_HOME 指定别的
rscordis plugin add guest/hello --yes
rscordis plugin list            # hello 0.1.0 enabled
rscordis                        # 起宿主：日志出现 phase init / configure / start / helloworld
```

`add` 做完整条链路：读目录里的 `manifest.yaml` 与 `hello.wasm` → 载荷摘要校验（目录来源清单可缺 `digest`，缺则算并记）→ 静态校验（编译 + api / 事件 / 接口 / 能力）→ 确认（`--yes` 跳过；TTY 里答 `y` / `yes`，非 TTY 没 `--yes` 退 2）→ 落盘到 `<home>/plugins/hello/0.1.0/`（`manifest.yaml` + `hello.wasm`）→ 探针（起一次最小宿主跑 `start`，30 s 超时）→ 写 `cordis.lock` 的 `active` 与 `plugins.yaml` 的 `id: hello` 行（`disabled: false`）。停用 / 启用是 `rscordis plugin disable hello` / `rscordis plugin enable hello`（`enable` 先探针），卸载是 `rscordis plugin remove hello`（清 store 目录、锁条目、entry 行三处）。确认提示、退出码与 `--json` 外壳见 `docs/plugin-distribution.md` §5.3；registry / 签名 / 索引 / 升级回滚仍归 M5 后续卡。

**手工装法仍可用**（M4 行为不变）：宿主能直接用 `rscordis` 起（不带子命令就是起宿主，M5 / T3）：启动时按两条 `cordis:include` 根挂 entry 树 —— `id: user` → `<home>/cordis.yaml`、`id: managed` → `<home>/plugins.yaml`（存在才挂；两条都不存在 = 空宿主，打一行提示、不报错）。手工「装」仍是两件事 —— 放目录 + 配一行；「配一行」有两条路：

1. **放目录**：一个目录里两个文件 —— `manifest.yaml` + 清单 `entry:` 指向的组件（本示例 `hello.wasm`）。放哪儿由宿主决定（见下面两条装载路）。
2. **配一行**（entry 树里一条 entry，`name` 指向插件目录）：
   - **托管 entry（`rscordis` 起宿主时按名加载）**：目录放 `<home>/plugins/<插件名>/<版本>/`（`<home>` 缺省 `$HOME/.cordis`，用 `--home <dir>` 或 `CORDIS_HOME` 指定），`<home>/cordis.lock` 里记一条（`name: helloworld`、`active: 0.1.0`、`installed:` 一项），托管 entry 写在 `<home>/plugins.yaml` 的一行里（`id: helloworld` / `name: helloworld` / `disabled: false`）。宿主启动时按**裸名**查锁的 `active` → 读 `<home>/plugins/<name>/<active>/`。**这三份文件现在由 `rscordis plugin add <目录> --yes` 写**（上面那条命令就是自动写它们；手工写仍然有效、宿主按同一个形状加载）；
   - **手工路径 entry（M4 行为，照旧有效）**：在 `<home>/cordis.yaml` 里写一行 `id: hello` / `name: ./hello`，`name` 是相对 `cordis.yaml` 所在目录的相对路径（loader 把它解析成绝对目录路径交给 `WasmResolver`），不需要 `cordis.lock` / `plugins.yaml`；`name` 也可以直接写指向 `manifest.yaml` 的路径；
   - 示例宿主（`examples/wasm_host.rs`）不走配置文件：它在代码里建这一行 `EntryOptions::from_json(&json!({ "id": "hello", "name": "./hello" }))`，用临时工作目录 `/tmp/cordis-wasm-host-<pid>/`，`base_url` 指向其中的 `cordis.example.yaml`（**该文件不存在也不读，只作路径基准**：`base_url` 的目录就是 `./hello` 相对解析的起点，示例宿主把插件目录的两个文件复制到临时目录下的 `hello/` 里）。

宿主**启动 / 装载时**做的事（不是安装期）：按 `name` 找到目录 → 读 `<目录>/manifest.yaml`（字段校验、未知字段拒收）→ 读 `entry:` 指向的组件字节 → 编译成 component → 加载前校验（`api` / 事件表 / 宿主接口 / 能力，§8）→ 进四阶段。**坏 entry 不拖垮宿主**：哪条解析 / 激活失败就停在 `Failed`（日志里带码与消息），其余 entry 照常 `Active`、宿主进程不退出；只有启动前置失败（`cordis.lock` 读不了、两条 yaml 都读不了）才非 0 退出。

宿主启动后会在 stderr 打两类行，字段口径如下（都带 `[info] rscordis` 前缀）：启动清单 `manifest entry=<树里的完整 entry id> name=<插件名> version=<锁里的 active> dir=<home>/plugins/<name>/<version>/` —— 托管 entry 的 id 带 `managed:` 前缀（如 `managed:helloworld`），与下面相位行的 `entry=` 同一个 id；每个 entry 一行 `entry=<完整 entry id> phase=<active|failed|disabled|…>`（失败再带 `code=<码> message=<消息>`）。

**`rscordis` 的契约面**（M5 方案 D-M5-17）：`Contract::builder().timer(TimerPort).build()` —— **空事件表**、**无服务绑定表**，四个宿主接口（`log` / `timer` / `effect` / `event`）恒在，`WasmConfig { dynamic_services: false, auto_tick: Some(5ms), limits: host.yaml 或默认, label: "wasm" }`。所以：插件 `import` 服务接口（如 `cordis:plugin-services/*`）或声明的事件名不在空表里 → `wasm.interface_missing`（装上就 `Failed`）；只用四个能力（本示例只用 `log` + `effect`）→ 正常装载。

**宿主侧要开 `cordis-runtime` 的 `wasm` feature**（默认关，不开时依赖树里没有 wasmtime）：

```bash
cargo run -p cordis-runtime --features wasm --example wasm_host
# 自己 crate 依赖：cordis-runtime = { path = "...", features = ["wasm"] }（std-fs 默认开，StdFileStore 来自它）
```

**自己宿主怎么接**：照 `crates/cordis-runtime/examples/wasm_host.rs` 的九步（`docs/tech/m4-wasm-runtime-design-v1.1.md` §9.3 的底本）：

| 步 | 做什么 | 示例里的落点 |
| --- | --- | --- |
| 1 | 建 `Runtime` + 装日志 sink（写 stdout 的 `StdoutSink`） | `Runtime::builder(RuntimeConfig::default()).build()`、`root.install_log_sink(...)` |
| 2 | 建 `WasmHost`：`WasmConfig { auto_tick: Some(5ms), ..Default::default() }` | `WasmHost::new(...)` |
| 3 | 宿主侧的表：`bind_event!`（事件）、`bind_service!`（类型化服务）、`TimerPort`（定时器注入）→ `Contract::builder()...build()` | `Contract::builder().event(..).service(..).timer(..)` |
| 4 | 装 `wasm` 服务插件（提供 `wasm` 服务与注册表观察面） | `root.plugin(host.host_plugin(), Value::Null)` |
| 5 | `StdFileStore` + `Contract` → `host.resolver(store, contract)` → 装 `LoaderPlugin`（配置 `{"base_url": ...}`） | `LoaderPlugin::new(store, resolver)` |
| 6 | 建 entry 树：一行 `name` 指向插件目录（示例还有 `./greeter` 给第 8 步热换） | `tree.create(EntryOptions::from_json(...))` |
| 7 | 等 entry 收敛，`phase = Active` → 终端出现 `helloworld` | `settle_entry` / `loader.await_ready()` |
| 8 | 热换：`reload_entry_with_rollback(&tree, id)`（§9） | 示例第 8 步 |
| 9 | 关停：`handle.shutdown()` → 断言 `Active` 实例 0、四类登记 0 | 示例第 9 步 |

hello 自己只 import 两个宿主接口（`cordis:plugin/logs@0.1.0` 与 `cordis:plugin/effects@0.1.0`，都在宿主接口表里），所以第 3 步那几张表按你要跑的插件配就行；示例宿主登记事件与服务是为了第 8 步的 greeter 那一幕。`rscordis` 起宿主时那两张表是空的（见上「契约面」）：hello 只用 `log` + `effect`，所以照样装得上；热换（§9）在 `rscordis` 里本期不接。

## 6 跑起来

```bash
# 仓库根
bash scripts/build-guest-fixtures.sh
cargo run -p cordis-runtime --features wasm --example wasm_host
```

示例宿主默认读 `guest/hello`、热换夹具根 `crates/cordis-wasm/tests/fixtures`；也可以显式传：`cargo run -p cordis-runtime --features wasm --example wasm_host -- guest/hello crates/cordis-wasm/tests/fixtures`。

终端输出（2026-12-23 实跑，**逐字**；命令退出码 `0`，前面的 cargo 编译行省略）：

```text
== wasm_host 示例（方案 §9.3 的九步；hello 插件目录：guest/hello；热换夹具根：crates/cordis-wasm/tests/fixtures） ==
[info] wasm:hello hello: phase init
[info] wasm:hello name=hello instance=1 phase=Configuring
[info] wasm:hello hello: phase configure
[info] wasm:hello name=hello instance=1 phase=Starting
[info] wasm:hello hello: phase start
[info] wasm:hello hello: helloworld
[info] wasm:hello name=hello instance=1 phase=Active
[info] wasm:hello name=hello version=0.1.0 artifact=104384-0061736d0d000100-07302e3235372e31 api=>=0.1.0 <0.2.0 limits=fuel=50000000 time_ms=250 tick_ms=5 memory_bytes=33554432 max_handles=1024 max_stack_bytes=524288 max_instances=64
[info] wasm:greeter-provider name=greeter-provider instance=2 phase=Configuring
[info] wasm:greeter-provider greeter-provider: phase configure
[info] wasm:greeter-provider name=greeter-provider instance=2 phase=Starting
[info] wasm:greeter-provider greeter-provider: phase start
[info] wasm:greeter-provider name=greeter-provider instance=2 phase=Active
[info] wasm:greeter-provider name=greeter-provider version=0.1.0 artifact=81141-0061736d0d000100-07302e3235372e31 api=>=0.1.0 <0.2.0 limits=fuel=50000000 time_ms=250 tick_ms=5 memory_bytes=33554432 max_handles=1024 max_stack_bytes=524288 max_instances=64
[info] wasm:greeter-provider greeter-provider: greet #1 host
[info] wasm:greeter-provider name=greeter-provider instance=2 phase=Stopping
[info] wasm:greeter-provider greeter-provider: phase stop
[info] wasm:greeter-provider name=greeter-provider instance=2 phase=Stopped
[info] wasm:greeter-provider name=greeter-provider instance=2 phase=Disposed effects=0
[info] wasm:greeter-provider name=greeter-provider instance=3 phase=Configuring
[info] wasm:greeter-provider reload-provider: phase configure
[info] wasm:greeter-provider name=greeter-provider instance=3 phase=Starting
[info] wasm:greeter-provider reload-provider: phase start
[info] wasm:greeter-provider name=greeter-provider instance=3 phase=Active
[info] wasm:greeter-provider name=greeter-provider version=0.2.0 artifact=104809-0061736d0d000100-07302e3235372e31 api=>=0.1.0 <0.2.0 limits=fuel=50000000 time_ms=250 tick_ms=5 memory_bytes=33554432 max_handles=1024 max_stack_bytes=524288 max_instances=64
[info] wasm name=greeter-provider from=active to=active ok=true restored=false
[info] wasm:greeter-provider reload-provider: greet #1 host
[info] wasm:greeter-provider name=greeter-provider instance=3 phase=Stopping
[info] wasm:greeter-provider reload-provider: phase stop
[info] wasm:greeter-provider name=greeter-provider instance=3 phase=Stopped
[info] wasm:greeter-provider name=greeter-provider instance=3 phase=Disposed effects=0
[info] wasm:greeter-provider name=greeter-provider instance=4 phase=Configuring
[info] wasm:greeter-provider reload-trap: phase configure
[info] wasm:greeter-provider name=greeter-provider instance=4 phase=Starting
[info] wasm:greeter-provider reload-trap: phase start
[error] wasm:greeter-provider name=greeter-provider phase=Starting code=wasm.trap message=plugin `greeter-provider` at `start`: error while executing at wasm backtrace:
    0:  0x17354 - <unknown>!<wasm function 8>
    1:   0xe4ea - <unknown>!<wasm function 288>
    2:   0xebb1 - <unknown>!<wasm function 316>
    3:   0xeb86 - <unknown>!<wasm function 315>
    4:   0xed12 - <unknown>!<wasm function 317>
    5:   0xb6fb - <unknown>!<wasm function 205>
    6:   0xb179 - <unknown>!<wasm function 202>
    7:   0xd51c - <unknown>!<wasm function 249>
    8:   0xd4af - <unknown>!<wasm function 248>
    9:   0x6901 - <unknown>!<wasm function 140>
   10:   0x15ed - <unknown>!<wasm function 45>
   11:   0x15a5 - <unknown>!<wasm function 44>
   12:   0x5a42 - <unknown>!<wasm function 111>: unknown import: `wasi:cli/environment@0.2.12#get-environment` has not been defined
[error] cordis.fiber plugin greeter-provider failed: plugin `greeter-provider` at `start`: error while executing at wasm backtrace:
    0:  0x17354 - <unknown>!<wasm function 8>
    1:   0xe4ea - <unknown>!<wasm function 288>
    2:   0xebb1 - <unknown>!<wasm function 316>
    3:   0xeb86 - <unknown>!<wasm function 315>
    4:   0xed12 - <unknown>!<wasm function 317>
    5:   0xb6fb - <unknown>!<wasm function 205>
    6:   0xb179 - <unknown>!<wasm function 202>
    7:   0xd51c - <unknown>!<wasm function 249>
    8:   0xd4af - <unknown>!<wasm function 248>
    9:   0x6901 - <unknown>!<wasm function 140>
   10:   0x15ed - <unknown>!<wasm function 45>
   11:   0x15a5 - <unknown>!<wasm function 44>
   12:   0x5a42 - <unknown>!<wasm function 111>: unknown import: `wasi:cli/environment@0.2.12#get-environment` has not been defined
[info] wasm:greeter-provider name=greeter-provider instance=5 phase=Configuring
[info] wasm:greeter-provider reload-provider: phase configure
[info] wasm:greeter-provider name=greeter-provider instance=5 phase=Starting
[info] wasm:greeter-provider reload-provider: phase start
[info] wasm:greeter-provider name=greeter-provider instance=5 phase=Active
[info] wasm:greeter-provider name=greeter-provider version=0.2.0 artifact=104809-0061736d0d000100-07302e3235372e31 api=>=0.1.0 <0.2.0 limits=fuel=50000000 time_ms=250 tick_ms=5 memory_bytes=33554432 max_handles=1024 max_stack_bytes=524288 max_instances=64
[info] wasm name=greeter-provider from=active to=active ok=false restored=true
[info] wasm:greeter-provider reload-provider: greet #1 host
[info] wasm:greeter-provider name=greeter-provider instance=5 phase=Stopping
[info] wasm:greeter-provider reload-provider: phase stop
[info] wasm:greeter-provider name=greeter-provider instance=5 phase=Stopped
[info] wasm:greeter-provider name=greeter-provider instance=5 phase=Disposed effects=0
[info] wasm:hello name=hello instance=1 phase=Stopping
[info] wasm:hello hello: phase stop
[info] wasm:hello name=hello instance=1 phase=Stopped
[info] wasm:hello hello: cleanup c
[info] wasm:hello hello: cleanup b
[info] wasm:hello hello: cleanup a
[info] wasm:hello name=hello instance=1 phase=Disposed effects=3
== 第 7 步：./hello entry phase = active；./greeter entry phase = active；服务 = hello host ==
== 第 8 步：热换 0.2.0 → ok=true restored=false；服务 = hello host from 0.2.0 ==
== 第 8 步：热换 0.3.0（start trap）→ ok=false restored=true；旧版仍在服务 = hello host from 0.2.0；错误 = wasm.reload ==
== 第 9 步：账本 5 条 / Active 实例 = 0 / wasm 服务 = 0 / event hooks = 0 / timer pending = 0 / root effects = 0 ==
== 关停完成 ==
```

怎么读这条输出（判据）：

- `[info] wasm:hello hello: helloworld`：`helloworld` 出现**一次**。每行 = `[级别] <门面名> <正文>`：`wasm:hello` 是宿主 Logger 的门面名（`<WasmConfig.label>:<插件名>`，默认 label = `wasm`），`hello: helloworld` 是正文（`ctx.log("hello")` 的日志名 + 消息）。
- 四阶段按序：`phase init` → `phase configure` → `phase start`，关停时 `phase stop`；夹在中间的 `name=hello instance=1 phase=Configuring/Starting/Active/…` 是宿主侧实例账本的转移日志（可观测性日志，不是你的代码打的）。
- 三条清理按**逆注册序**各跑一次：`cleanup c` → `cleanup b` → `cleanup a`，之后 `phase=Disposed effects=3`。
- 第 8 步那两行 `ok=true restored=false`（热换成 0.2.0）与 `ok=false restored=true`（0.3.0 在 `start` 里 trap → 装回 0.2.0，错误码 `wasm.reload`）是示例在演示热换（§9）；中间那段 `[error] ... wasm.trap ... unknown import: ...wasi:cli/environment...` 是**故意**的失败夹具（`reload-trap` 在 `start` 里 `panic!` → trap；backtrace 尾巴上是 panic 格式化路径撞到未绑定的 wasi import，§8.2），不是 hello 出错 —— 也别读成「不显式调 WASI 就不会 trap」：`panic!` 这类 std 路径也可能踩到未绑定的 wasi import。
- 最后四行 `== 第 N 步 ==` 与 `== 关停完成 ==` 是示例自己的观察面（第 9 步计数都应为 0）。

## 7 常见错误（码 → 意思 → 怎么改）

码表与 `docs/embedding-contract.md` §2.11.1 一致（十四个 `wasm.*` 码；`code` 是机读面，`message` 里带插件名与原因）。

| 码 | 意思 | 怎么改 |
| --- | --- | --- |
| `wasm.manifest` | 清单读不到 / 解析不了 / 字段非法 / 未知字段 / `entry` 越界 | 照 §3.1 的字段表改；别写 `provides` / `requires`；`entry` 只写本目录下的 `.wasm` 文件名 |
| `wasm.artifact` | 组件字节读不到 / 不是合法 component / 目标架构不支持 | 干净 checkout 先跑 `bash scripts/build-guest-fixtures.sh`（`hello.wasm` 是构建产物）；确认用 `--target wasm32-wasip2 --release` 编、文件名与 `entry:` 一致 |
| `wasm.api_version` | 清单 `api` 范围不覆盖宿主契约版本（`0.1.0`） | 把 `api` 写成覆盖 `0.1.0` 的范围，如 `">=0.1.0 <0.2.0"` |
| `wasm.capability_denied` | 组件 import 了某个宿主接口，清单 `capabilities` 没声明 | 在 `capabilities` 加对应项（`log` / `timer` / `effect` / `event`，见 §8）；`message` 会指出是哪个接口 |
| `wasm.interface_missing` | 组件 import 了宿主不认识的宿主接口；`subscribe` 非空却没导出 `on-events`；`emit` 非空却没 import `events-in`；事件名不在宿主事件表 | 核对 `capabilities` 与组件实际 import 的接口（`cordis:plugin/*@0.1.0`）；事件名要和宿主的事件表（`bind_event!` 那几行）对得上 |
| `wasm.interface_mismatch` | 服务接口在消费方 import 与提供方 export 的类型结构不一致（或提供方没提供） | 对齐两边的函数名 / 参数 / 返回类型（服务函数统一 `result<_, string>`） |
| `wasm.interface_unsupported` | 服务接口走不通动态路径：含 `resource`，或函数返回不是 `result<_, string>` | 返回类型改成 `result<_, string>`；含 `resource` 的接口要在宿主绑定表里登记（`bind_service!`） |
| `wasm.trap` | guest 陷阱：panic / unreachable / 越界 / 宿主栈 / 重入深度等；**调了不授的 WASI 也是它**；宿主 `max_instances` 超限也归它 | 看 `message` 的 trap 原文与入口（`start` / `on-event` / 服务调用名）；别调 WASI（§8.2） |
| `wasm.limit_time` | epoch 到期（每次调用的墙钟上限） | 调 `WasmLimits.time_ms`（`tick_ms` / `auto_tick` 要对齐，见 §8.3）或优化插件 |
| `wasm.limit_memory` | 内存超限（limiter 拒绝） | 调 `WasmLimits.memory_bytes` 或减小插件内存 |
| `wasm.limit_fuel` | 燃料耗尽（每次调用的燃料上限） | 调 `WasmLimits.fuel` 或缩短一次调用里的计算 |
| `wasm.stopped` | 停用（`Stopped` / `Disposed`）之后还有进入 guest 的调用 | 宿主别在卸载后再调这个插件；插件别在清理回调里再进 guest |
| `wasm.reload` | 热换时新版本激活失败（根因码在 `message` / `details` 的 `root`） | 按根因码改新版本；旧版是否装回看 `ReloadReport.restored`（§9） |
| `wasm.service_denied` | 运行期取了组件没 import 的服务 | 把要用的服务接口写进组件（import）——依赖面以组件类型为准，不看清单 |

另外两种不是 `wasm.*` 但你会撞到的：

- `config.invalid`：guest 的 `configure` 返回 `Err`（插件自己报的配置解析错，`message` 带 guest 给的话）；也是宿主 `WasmLimits::validate` 失败时的码（§8.3）。
- `lifecycle.service_conflict`：两条 entry 提供了同一个服务接口全名。

## 8 权限与限额

### 8.1 能力（清单 `capabilities`）

| 词 | 覆盖的宿主接口（组件 import 里的全名） |
| --- | --- |
| `log` | `cordis:plugin/logs@0.1.0`（日志走宿主 Logger） |
| `timer` | `cordis:plugin/timers@0.1.0`（`ctx.timer()` 的 after / every / cancel） |
| `effect` | `cordis:plugin/effects@0.1.0`（`ctx.effect(..)` 清理登记） |
| `event` | `cordis:plugin/events-in@0.1.0`（`ctx.emit`；订阅还看清单 `subscribe`） |

加载前就把硬校验做完（进四阶段之前，旧实例不受影响）。**顺序按实现走，第一个不满足的码先返回**（`crates/cordis-wasm/src/validate.rs`）：

1. 清单 `api` 范围不覆盖宿主契约版本 `0.1.0` → `wasm.api_version`；
2. 宿主事件表整表自洽（每行声明的变体 == 载荷类型编出的变体；每个变体分支只被一行绑）→ 不自洽 `wasm.interface_missing`；
3. 清单 `subscribe` / `emit`：同一事件重复出现 → `wasm.manifest`；事件名不在宿主事件表 → `wasm.interface_missing`；
4. 逐个组件 import 查过来：
   - `cordis:plugin/` 前缀的宿主接口：宿主不认识 → `wasm.interface_missing`（`cordis:plugin/event-types@0.1.0` 是类型接口，放行）；
   - 宿主接口没被清单 `capabilities` 覆盖 → `wasm.capability_denied`（`message` 指出接口与要加的 capability）；
   - 服务接口（`cordis:plugin/` 之外、包限定的）：`dynamic_services = false` 且宿主绑定表里没有 → `wasm.interface_missing`；签名不符合 `result<_, string>` 或含 `resource` → `wasm.interface_unsupported`；
   - `wasi:*` 放行（§8.2），不要求 `capabilities`；
5. `subscribe` 非空但组件没导出 `cordis:plugin/on-events@0.1.0` → `wasm.interface_missing`；`emit` 非空但组件没 import `cordis:plugin/events-in@0.1.0` → `wasm.interface_missing`。

比上面更早一步的是读清单与编译组件：清单读不到 / 字段非法 / 未知字段 → `wasm.manifest`；组件字节读不到 / 不是合法 component / 目标架构不支持 → `wasm.artifact`。

### 8.2 WASI：能装，但一个能力都不授

用 `--target wasm32-wasip2` 编出来的组件在链接期必然带进若干 `wasi:*` import（`cli/*` / `io/*` / `clocks/*` 等）。宿主对这些 import 的处置是：

- **放行 import**（所以 wasm32-wasip2 插件都装得上，不报 `wasm.interface_missing`、也不要求 `capabilities` 声明）；
- **一个都不绑**：宿主侧不给任何 WASI 能力，真去调用就拿到一次 `wasm.trap`。

所以插件不能直接写 stdout、读文件、取环境变量；要输出就走 `ctx.log(...)`（§3.2 的 `helloworld` 就是这么出来的）。

### 8.3 限额（`WasmLimits`，宿主配置给，**清单不能改**）

| 字段 | 默认值 | 含义（超了报什么码） |
| --- | --- | --- |
| `fuel` | `50_000_000` | 每次调用的燃料上限（`wasm.limit_fuel`） |
| `time_ms` | `250` | 每次调用的墙钟上限，ms；`0` = 不设，只靠 fuel（`wasm.limit_time`） |
| `tick_ms` | `5` | epoch deadline 的换算单位：`ticks = ceil(time_ms / tick_ms)`（`time_ms = 0` 时不用它） |
| `memory_bytes` | `32 MiB`（`33554432`） | 单实例线性内存上限（`wasm.limit_memory`） |
| `max_handles` | `1024` | 单实例 resource 句柄上限 |
| `max_stack_bytes` | `512 KiB`（`524288`） | wasm 栈上限 |
| `max_instances` | `64` | 一个宿主同时活着的实例数上限（超了装载被拒成 `wasm.trap`，`message` 说明「宿主实例数上限」；被拒的那次不占名额） |

怎么调：在宿主的 `WasmConfig` 里改 `limits`（限额只从宿主来）：

```rust
let host = WasmHost::new(WasmConfig {
    limits: WasmLimits {
        fuel: 10_000_000,                          // 其余字段用默认，见上表
        time_ms: 250,
        ..WasmLimits::default()
    },
    auto_tick: Some(Duration::from_millis(5)),     // epoch 自动推进的周期
    ..WasmConfig::default()
});
```

- `WasmLimits::validate()` 会把非法组合提前拦成 `config.invalid`：`max_stack_bytes == 0`、`max_instances == 0`、以及 `time_ms > 0 && tick_ms == 0`（`max_instances = 0` 不表示「一个都不许装」，是配置非法）。
- `tick_ms` 只算 deadline，**真正推进周期是 `WasmConfig.auto_tick`**：`time_ms` 的墙钟语义以 `auto_tick == Some(tick_ms)` 为前提；`auto_tick = None`（`WasmConfig::default()`）时墙钟上限不会自动到期，要靠宿主手动 `advance_epoch()`（测试口径）——示例宿主用 `Some(5ms)`。两者不相等时实际到期 ≈ `ticks × interval`（`Some(50ms)` + 默认 `tick_ms = 5` + `time_ms = 250` ≈ 2.5 s）。
- 装载成功那条日志会打出本次生效的限额便于核对：`limits=fuel=50000000 time_ms=250 tick_ms=5 memory_bytes=33554432 max_handles=1024 max_stack_bytes=524288 max_instances=64`（§6 的输出里就有）。

## 9 热换

**不重编宿主**换插件版本：

1. 把插件目录里的组件换成新版（`hello.wasm`），清单 `version` 改高（`version` 只用于观察与热换判定，不参与兼容性判断）；
2. 对那条 entry 调 `cordis_wasm::reload_entry_with_rollback(&tree, id)`，读回 `ReloadReport { id, name, from, to, ok, restored, error }`。

结束态（都可观察，照 `crates/cordis-wasm/src/reload.rs`）：

| 结果 | `ok` / `restored` / `to` | 含义 |
| --- | --- | --- |
| 新版成功 | `true` / `false` / `Active` | 新版本在服务 |
| 解析期失败（旧实例在跑） | `false` / `false` / 原样 | 清单 / 字节 / 编译 / 加载前校验就失败 —— 旧实例一个字段都不动；错误是解析器的根因错（`internal`，`details` 带 `entry:` / `stage: resolve`），不是 `wasm.reload`（**例外见下「已知边界」**：重装前 entry 已是 `Failed` 残行时会走 `wasm.reload` 那条，`to = Failed`） |
| 新版激活失败、装回成功 | `false` / `true` / `Active`，`error = wasm.reload` | 新版在 `init` / `configure` / `start` 出错 → 用旧工厂把旧版装回，旧版继续服务；根因码在 `message` / `details`（`root: <根因码>`） |
| 新版激活失败、装回也失败（或没有旧工厂） | `false` / `false` / `Failed`，`error = wasm.reload` | 旧工厂在但装回也没起来（第二次失败只进一条 warn），或者这条 entry 从没装出过 fiber、没有旧工厂可试装回 —— 都停在 `Failed`，错误带根因码与 `restored=false` |
| 停用的行（`disabled`） | `false` / `false` / `Disabled`，`error = None` | 不重挂：不动树、**不打热换日志**，直接给一份「没换成」的报告 |

- 机制：`reload_entry_with_rollback` 复用 loader 的 `reload_entry` / `reload_entry_with`（`Entry::current_factory()` 记旧工厂），**读清单 → 读字节 → 编译 → 加载前校验新版都在碰旧实例之前**；不另造 swap 入口。
- `reload_entry` 是「一次调用一次重装」，不是幂等操作，重试语义由调用方定。
- 两个边角：装回那趟 `reload_entry_with` 自己回 `Err`（entry 不在 / 树释放）时，报告的 `to` 取重新读到的树相位（不写死 `Failed`）、`restored = false`；`id` 在树上解析不到或树已释放时 `reload_entry_with_rollback` 直接回 `Err`（不打日志）。
- **已知边界**（`crates/cordis-wasm/src/reload.rs` 模块文档 / `docs/embedding-contract.md` API-50）：重装前 entry 本身就是 `Failed` 残行时，解析期失败也是 `to = Failed`，会拿旧工厂试一次装回（有旧工厂时）——这一路也包成 `wasm.reload`（措辞中性，不带 `failed to activate`；装不上就照常报错，不 panic、不留半卸载）。所以「解析期失败不是 `wasm.reload`」只对**旧实例在跑**的非 `Failed` 观察态成立。
- **示例宿主第 8 步就是这一幕**：`./greeter` 0.1.0 → 0.2.0（`ok=true restored=false`，服务 = `hello host from 0.2.0`）→ 0.3.0（`start` 里 trap，`ok=false restored=true`，错误码 `wasm.reload`，旧版仍在服务）。§6 的输出里能看到这两次（`name=greeter-provider from=active to=active ok=… restored=…` 是热换日志，`name=…` 取重装前那条 fiber 的名字）。
- 换 hello 本身也一样：重编出新的 `hello.wasm` + 改 `manifest.yaml` 的 `version`，对 `id = "hello"` 那条调 `reload_entry_with_rollback`。

## 10 不做什么

- **不授 WASI**：`wasi:*` import 放行但一个都不绑，调用即 `wasm.trap`（§8.2）。日志走宿主 `logs` 接口，不写 stdout。
- **宿主不带事件表 / 服务绑定**：`rscordis` 起宿主时事件表是空的、没有任何宿主自定义服务（D-M5-17）：插件声明事件或 `import` 服务接口一律 `wasm.interface_missing`（§5 的契约面）；只有四个宿主能力（`log` / `timer` / `effect` / `event`）恒在。
- **本地安装命令与探针已有，分发 / 管理面没收全**：`rscordis plugin add <目录|.wasm> --yes` 与启用前的探针已经落地（§5），`remove` / `enable` / `disable` / `list` / `upgrade`（本地来源，含 `--rollback`，见 `docs/plugin-distribution.md` §5.4）也有了。**真的没有**的是：registry / vendored 来源（`add name@ver` 走 `wkg` 拉包、`--vendor`）、`upgrade` 的注册来源、`doctor`、`search` / `info` / `index`、`pack` / `publish`、签名 / `grants.json` / profile / `.cwasm`、Web 外壳（方案 §7 明确不做）；这些子命令目前回 `plugin.usage`（退出 2）。手工装法（放目录 + 配一行，§5）仍然有效。
- **不兼容 JS 插件**：Cordis 的 JS 插件不能直接装进来（不逐行复刻 JS 实现）；Tier 1 原生插件是进程内 Rust crate，Tier 2 是 Wasm Component，没有 JS 这条路。
- **CLI 的命令面只接上了宿主与本地生命周期**：`rscordis` 不带子命令起宿主（§5 的契约面 / 两条 include 根 / 按名解析）；`rscordis plugin add` / `remove` / `enable` / `disable` / `list` 已可用（§5），`upgrade`（本地来源）/ `--rollback` 也已可用（`docs/plugin-distribution.md` §5.4）；`plugin doctor` / `search` / `info` / `index` / `pack` / `publish` 仍是骨架，回 `plugin.usage`（退出 2）；示例宿主也仍是一个 example。接进自己的宿主照 §5 的九步写。
- **清单不能设限额**：限额只从宿主 `WasmConfig.limits` 来（第三方清单能调上限就等于没有上限）。
- **订阅是静态的**：事件订阅靠清单 `subscribe` + 激活时挂 hook；运行期动态订阅不支持（要加就改清单再重新激活）。
- **插件目录要带清单**：宿主按 `<目录>/manifest.yaml` 读，再按 `entry:` 读一个组件文件；一个目录两个文件是本期的最小形态。
- **`guest/` 不能搬出仓库树单独编**：SDK 的 `build.rs` 直接 `include_str!` 仓库里的 WIT 契约（`crates/cordis-wasm/wit/cordis-plugin.wit`）；「独立 workspace」指不在宿主 workspace 的 members 里、有自己一份 lock，不是能整个搬走。
- **不为装插件重编宿主**：插件在 `guest/` 独立 workspace 里编到 `wasm32-wasip2`，宿主只在运行期读它的字节（`StdFileStore` → `WasmResolver`）。

## 相关

- 宿主接线与接口契约：`docs/embedding-contract.md`（§2.11.1 错误码表；API-35 – API-50 的 M4 面）
- 技术方案：`docs/tech/m4-wasm-runtime-design-v1.1.md`（§6.1 清单 / §6.3 限额 / §7.2 清单示例 / §7.5 错误码 / §8.7 第一个使用场景 / §9.3 宿主接线九步）
- 测试口径与示例宿主输出：`docs/test-baseline.md` §4.12（§4.18 是 M4 汇总）
- 示例宿主源码：`crates/cordis-runtime/examples/wasm_host.rs`；示例插件：`guest/hello/`
- 知识层（改哪儿 / 别碰哪儿）：`wiki/modules/wasm.md`
- 路线图：`docs/roadmap.md` §6（M4）与 §7（M5：分发与市场，2026-12-23 升为目标，D19；已完成（2026-12-24）—— T1–T10 十张卡全部合入 `feature/cordis-rs-4`）
