# cordis-rs

`cordis-rs` 是 Rust 重写的 **Cordis V4**：一个可嵌入的内核库（Context / Service / Event / Fiber / Effect + 单线程 runtime + loader），加一个宿主与插件管理 CLI `rscordis` —— 宿主不改代码就能装、启停、升级、回滚第三方 Wasm 插件。

- 想跑一个宿主、装个插件：看 [安装](#安装) 和 [安装插件](#安装插件)
- 想写一个插件并发布：看 [写一个插件](#写一个插件) 和 [发布](#发布)
- 想开发 / 改这个仓库：先读 [AGENTS.md](AGENTS.md)

## 文档地图

| 想干什么 | 看哪儿 |
| --- | --- |
| 写一个 helloworld 插件（清单、编译、装、跑、错误码、限额） | [docs/plugins/hello.md](docs/plugins/hello.md) |
| 插件分发与安装（home 布局、包格式、命令面、退出码、索引、离线、`doctor`） | [docs/plugin-distribution.md](docs/plugin-distribution.md) |
| M5 技术方案 / 需求 | [docs/tech/m5-plugin-distribution-design-v1.2.md](docs/tech/m5-plugin-distribution-design-v1.2.md) · [docs/tech/m5-plugin-distribution-requirements-v1.6.md](docs/tech/m5-plugin-distribution-requirements-v1.6.md) |
| P1（dsh 产品层·批次 1 单会话竖切）需求 | [docs/tech/p1-single-session-requirements-v1.2.md](docs/tech/p1-single-session-requirements-v1.2.md) |
| 内核库 API 最小契约 | [docs/embedding-contract.md](docs/embedding-contract.md) |
| 路线图与里程碑状态 | [docs/roadmap.md](docs/roadmap.md) |
| 开发向：命令表、目录结构、门禁、测试基线 | [AGENTS.md](AGENTS.md) |

## 安装

### 前置

| 需要 | 版本 / 命令 | 什么时候需要 |
| --- | --- | --- |
| Rust 工具链 | 1.100.1（`rust-toolchain.toml` 已固定） | 总是 |
| Wasm target | `rustup target add wasm32-wasip2` | 只有自己编插件时（装现成组件不需要） |
| `wkg` | 0.16.x（实测 0.16.3）；`wkg --version` 确认 | 只有 registry 来源、`pack` / `publish` 需要；本地安装不需要 |

`wkg` 不随仓库分发：从 wasm-pkg-tools 的 release 取预编译二进制，或 `cargo install wkg`；版本不在 `0.16.x` 时 `rscordis` 报 `plugin.tool_version`（退出 5）。也可以用 `CORDIS_WKG` 指到它的绝对路径。

### 从源码构建

```bash
git clone https://github.com/Casper-Mars/cordis-rs && cd cordis-rs
cargo build -p rscordis            # 产物：target/debug/rscordis
target/debug/rscordis --version
```

第一次编译会拉 wasmtime 的依赖树，冷编译几分钟属正常。也可以用 `cargo run -p rscordis -- <参数>`。

全局开关写在 `plugin` 之前或之后都认：`--home <dir>`、`--json`、`--offline`、`--verbose`、`--version`。

> M5（`rscordis`）现在在项目分支 `feature/cordis-rs-4` 上，还没并入 `main`：克隆后 `git checkout feature/cordis-rs-4`。

### 宿主 home

已装插件、锁和 entry 都落在**宿主自己的目录**里（不进仓库）：

```text
--home <dir>  >  CORDIS_HOME  >  ~/.cordis          （Windows：%USERPROFILE%\.cordis）
```

```bash
rscordis --home /tmp/cordis-home plugin list       # 看这个 home 里装了什么
```

### 起宿主

```bash
rscordis                                            # 无子命令 = 起宿主
```

宿主读 `<home>/cordis.yaml`（你自己写的 entry）与 `<home>/plugins.yaml`（`rscordis` 托管的 entry）；两个都不存在也能起（空宿主打一行提示）。加载了插件就打启动清单与每条 entry 的相位；`Ctrl-C`（SIGINT / SIGTERM）干净退出。

## 安装插件

`rscordis plugin add <spec>` 一条命令走完整条链路：取包 → 校验（清单 / api 范围 / 宿主接口 / 能力 / 摘要）→ 确认 → 落盘到 `<home>/plugins/<name>/<version>/` → 探针（起一次最小宿主跑 `start`）→ 写 `cordis.lock` 与托管 entry → 启用。

### 本地来源：目录 / 单个 `.wasm`

```bash
# 仓库里的 hello 组件是构建产物（guest/.gitignore），先编一次（要 wasm32-wasip2）
bash scripts/build-guest-fixtures.sh
rscordis plugin add ./guest/hello --yes     # 目录：manifest.yaml + 它 entry: 指的组件
rscordis plugin list                        # hello 0.1.0 ...
rscordis                                    # 起宿主：日志里出现 helloworld
```

- 单文件（`pack` 出来的 `.wasm`）同样一条命令：`rscordis plugin add /path/hello-0.1.0.wasm --yes`。
- 手工装法（M4 的「放目录 + 在 `cordis.yaml` 里写一行路径」）仍然有效；`rscordis` 起宿主时用同一个 loader 加载。

### 仓库来源：registry

```bash
# wkg 自己读凭据（docker config / wkg config）；rscordis 不读、不存、不打印
rscordis plugin add helloworld@0.1.0 --registry ghcr.io/casper-mars --yes
# 或者直接给 ref（位置参数写名字@版本，来源用 --source 指定）
rscordis plugin add helloworld@0.1.0 --source ghcr.io/casper-mars/helloworld:0.1.0 --yes
```

- `--registry <host>` 覆盖 `host.yaml` 的 `registry.default`，ref 按 `{registry}/{name}:{version}` 拼（`ref_template` 可改）。
- 加了索引源就不用 `--registry`：`add helloworld@0.1.0` 会在索引里找版本与来源（见下）。
- 失败时：`plugin.tool_missing` / `plugin.tool_version`（退出 5）、`plugin.source_unreachable`（退出 5）。
- `--offline`：不调 `wkg`、不抓索引，只允许本地 / vendored 来源与索引缓存。

### 索引（市场）

```bash
rscordis plugin index add https://example.com/cordis/index.json --name casper-mars
rscordis plugin search hello
rscordis plugin info helloworld
rscordis plugin index list
```

索引是静态 JSON（`index.json` v1），索引源由使用者自己加；索引是第三方内容，只校验格式，**不参与安全判定**（安装以包内清单为准）。索引源支持 `https://`、`file://` 与本地路径（`http://` 要全局 `--insecure-http`）。

### 确认、输出与退出码

- `add` 在静态校验之后、落盘之前打印来源 / 版本 / 摘要 / api / 能力，等你回 `y` / `yes`；`--yes` 跳过；非 TTY 又没 `--yes` 会拒绝（退出 2）。确认之前不写插件目录、`cordis.lock`、`plugins.yaml`（只有 `<home>/.tmp/` 下的暂存，退出即删）。
- 人读输出走 stderr，`--json` 走 stdout（schema 1：`{schema, command, ok, data, findings, errors}`）。
- `--no-probe` 跳过探针（仍做静态校验，输出标 `probe: skipped`）；默认跑探针。
- 退出码：`0` 成功；`1` 拒绝确认 / 内部错误；`2` 用法（含非交互缺 `--yes`）；`3` 未安装；`4` 校验不通过（摘要 / 包 / 清单 / api / 接口 / 能力）；`5` 来源不可达 / 工具不可用；`6` 已落盘但启用失败（探针失败 / 超时）；`7` 状态冲突（锁被占、摘要冲突、文件解析不了）；`8` `doctor` 发现不一致。完整表：[docs/plugin-distribution.md](docs/plugin-distribution.md) 5.3。

### 日常命令

| 命令 | 做什么 |
| --- | --- |
| `rscordis plugin list` | 已装、当前版本、启停与失败原因（只读） |
| `rscordis plugin enable <name>` / `disable <name>` | 启用（先探针）/ 停用（只改 entry 的 `disabled`，包留着） |
| `rscordis plugin upgrade <name>@<ver> --source <本地目录或 .wasm>` | 装新版 → 探针 → 切指针；失败时旧版继续 active |
| `rscordis plugin upgrade <name> --rollback` | 切回上一版（同样先探针） |
| `rscordis plugin remove <name>` | 删插件目录 + 锁条目 + entry 行（三处） |
| `rscordis plugin doctor [--fast]` | 只读自查：锁、插件目录、条目、`host.yaml`、索引缓存、`wkg` 版本对不对得上；有错误退出 8，不改任何文件；`--fast` 跳过逐个组件编译 |
| `rscordis plugin info <name>` | 已装状态 + 索引里的版本 / 来源 / 兼容范围 |

- 升级目前只支持**本地来源**（目录 / 单个 `.wasm`）或已装的另一版；registry / vendored 的 `upgrade` 这个构建会给 `plugin.usage`（退出 2）。
- 装 / 卸 / 启停 / 换版本都在**下一次宿主启动**生效；`remove` 不会去杀正在跑的宿主。
- `upgrade` 失败不切指针：新版已落盘但不启用，`list` 里带 `last_failure`（版本 + 码）。

### 离线三形态

| 形态 | 怎么装 |
| --- | --- |
| 本地文件 / 目录 | `rscordis plugin add <路径> --yes`（本来就不碰网络） |
| vendored | 把 `.wasm` 放进 `<home>/vendor/`，同目录写 `vendor.lock`（`name` / `version` / `file` / 整文件 `digest`），然后 `rscordis plugin add <name>@<ver> --vendor --yes` |
| 私有 registry | 同仓库来源，`--registry <私有 host>` 或 `--source <ref>`；凭据交给 `wkg` |

`--offline` 下三条都不出网（vendored 会同时校验整文件摘要与包内清单的载荷摘要）。

## 写一个插件

插件是**一个 wasm component**（`wasm32-wasip2`）加一份 `manifest.yaml`。最小目录（照 `guest/hello`）：

```text
my-plugin/
├── manifest.yaml
└── hello.wasm        <- 清单 entry: 指的文件名
```

清单：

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

- 未知字段拒收（清单是安全边界）；`capabilities` 只认 `log` / `timer` / `effect` / `event`。
- `api` 要覆盖宿主契约版本（当前 `0.1.0`），否则 `wasm.api_version`。
- 分发包里还可以写 `digest`（`pack` 会自动补上）：载荷摘要 = 去掉 `cordis.manifest` 段后其余字节的 sha256。
- 字段表、四阶段、能力与限额、错误码、怎么把插件接进自己的宿主：[docs/plugins/hello.md](docs/plugins/hello.md)。

写代码：照 `guest/hello`（只依赖 `cordis-plugin-sdk`）；编组件：

```bash
cd guest && cargo build --release --target wasm32-wasip2
cp target/wasm32-wasip2/release/hello.wasm hello/hello.wasm
# 或者一步：在仓库根跑 bash scripts/build-guest-fixtures.sh
```

本地先跑通：

```bash
rscordis plugin add ./my-plugin --yes
rscordis plugin list
rscordis
```

`add` 会先编译与加载前校验（api / 接口 / 能力），再起一次最小宿主跑 `start`；起不来就不启用（已装未启用，退出 6）。

## 发布

```bash
# 1) 打包：把清单嵌进组件末尾（cordis.manifest 段），算并写入载荷摘要，产出单个 .wasm
rscordis plugin pack ./my-plugin -o ./hello-0.1.0.wasm
# 2) 推 OCI registry（wkg oci push）
rscordis plugin publish ./hello-0.1.0.wasm --ref ghcr.io/casper-mars/hello:0.1.0
# 3) 在另一个干净 home 上装一遍
rscordis --home /tmp/cordis-home-2 plugin add hello@0.1.0 --registry ghcr.io/casper-mars --yes
```

- `publish` 会打印一段可贴进索引的 `index_entry`，但**不替你上传索引**——索引登记是发布者的事。
- `pack` / `publish` 要一个可解析的 home（会用到 `<home>/.lock`、`<home>/.tmp/`），但不写 home 里的状态文件（`cordis.lock` / `plugins.yaml` / `plugins/`）。
- 本期**没有签名 / 验签**（没有 `--sign`）；`digest` 只证明内容与清单一致，不证明来源。
- 细节：[docs/plugin-distribution.md](docs/plugin-distribution.md) 5.10。

## 现在能做什么

- M0–M4 已完成：内核 / loader / 核心插件 / HMR / Wasm 动态插件运行时（宿主不改代码就能装 Wasm 插件）。
- M5（插件分发与市场链路，`rscordis`）：十张卡（T1–T10）的 PR 都已合入项目分支 `feature/cordis-rs-4`，**尚未并入 `main`**；完成判定与收尾进度以 [docs/roadmap.md](docs/roadmap.md) 为准。
- 本期不做：签名 / 验签（推到后期）、能力授权 / `grants.json`、profile、`.cwasm` 缓存、Web 外壳。
