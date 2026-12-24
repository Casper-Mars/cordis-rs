# 插件格式与分发：构建 - 发布 - 安装

> 状态：草案 v0.1 · 2026-12-17（**M5 的前置设计**：2026-12-23 起为当前目标，D19；方案待技术方案评审）
> 关联：[technical-design.md](technical-design.md) · [roadmap.md](roadmap.md)

> **M5 的前置设计** · 2026-12-23：本文档描述的是插件分发与市场链路的设计（Wasm 动态插件 + 分发链路），2026-12-23 起属 [roadmap.md](roadmap.md) §7 的**里程碑 M5**（D19；2026-12-17 的「后置 / 可选 B」是当时口径）。方案待 M5 技术方案评审；CLI 命令面细节以 M5 技术方案为准，本页按负责人 2026-12-23 定的名称写成 `rscordis`。

## 1. 结论

若插件框架的价值在于「插件容易使用、可形成市场」，则动态插件统一采用 **WebAssembly Component** 格式：

- **契约**：WIT（WebAssembly Interface Types）
- **产物**：单个跨平台 `.wasm` component + manifest
- **加载**：Rust 宿主用 wasmtime 在运行时加载实例化（非 `dlopen`）
- **发布**：OCI Registry（`wkg`）或 npm/GitHub Packages 承载
- **安装**：插件管理 CLI `rscordis`（如 `rscordis plugin add`）拉取、校验、落盘、写 lockfile

核心原则：**插件安装不需要用户有 Rust/Go 工具链，不需要重编宿主，一个平台无关文件即可运行。**

## 2. 构建（Build）

### 2.1 契约：WIT

```wit
package cordis:plugin@0.2.0;

interface host {
  log: func(msg: string);
  // 宿主通过 resources 暴露对象型能力（服务/句柄）
}

interface pricing {
  quote: func(sku: string) -> u64;
}

world plugin {
  import host;
  export pricing;
}
```

- host 与插件共享同一份 WIT；接口按版本发布（如 `cordis:plugin@0.2.0`）。
- 跨边界的对象能力用 `resource` 表达（句柄 + 方法），内存不跨界共享。

### 2.2 插件侧构建

```toml
[lib]
crate-type = ["cdylib"]

[dependencies]
wit-bindgen = "0.37"
```

```rust
wit_bindgen::generate!({ world: "plugin" });

struct MyPlugin;
impl Guest for MyPlugin { /* ... */ }
export!(MyPlugin);
```

```bash
rustup target add wasm32-wasip2
cargo build --target wasm32-wasip2 --release
# → target/wasm32-wasip2/release/my_plugin.wasm
```

说明：Rust 1.82+ 原生支持 `wasm32-wasip2`（tier 2）；`cargo-component` 正逐渐废弃，直接 `cargo build --target wasm32-wasip2` 即可产出 component。

### 2.3 产物是什么

- 一个 **Component 二进制**（不是 core module、不是 ELF、不是原生动态库）：
  - 自描述类型（WIT world/interface）
  - 内嵌 core wasm 模块
  - canonical ABI lift/lower 适配器
  - 可选调试/自定义 section
- **平台无关**：同一个 `.wasm` 在 Linux/macOS/Windows、x86_64/arm64 通用。
- **无 Rust ABI 耦合**：不要求宿主同 Rust 版本/依赖版本。
- `.cwasm`（wasmtime 预编译）只作本机缓存，与 wasmtime 版本/CPU 绑定，**不是发布产物**。
- 市场分发包 = `.wasm` + `manifest.yaml`（可打成 OCI artifact / tar / npm 包）。

### 2.4 manifest 建议字段

```yaml
name: order-pricing
version: 1.2.0
runtime: wasm-component
api: ">=0.2 <0.3"          # 兼容的宿主插件 API 版本
entry: order_pricing.wasm
capabilities:               # 最小权限
  services: [logger, timer]
  net: []
  fs: []
config_schema: {...}
digest: sha256:...
signature: ...
```

## 3. 发布（Publish）

### 3.1 推荐：OCI Registry（Wasm OCI Artifact）

```bash
# 推送到任意支持 OCI Artifact 的 registry（GHCR/Harbor/Zot/…）
wkg oci push ghcr.io/casper-mars/cordis-plugin-pricing:0.1.0 pricing.wasm

# 拉取
wkg oci pull ghcr.io/casper-mars/cordis-plugin-pricing:0.1.0 -o pricing.wasm
```

- 复用容器生态：权限、digest 不可变、cosign/notation 签名、私有仓库。
- 注意 registry 必须真正支持 OCI Artifact（会剥离非镜像 manifest 的 registry 不可用）。
- 生态现状：Bytecode Alliance 的旧 Warg 参考实现已停止活跃开发，方向收敛到 OCI + `wasm-pkg-tools`（`wkg`）；wasmCloud 同样用 OCI；`wasm.directory` 提供跨 registry 元索引。

### 3.2 其他渠道

- npm / GitHub Packages：把 `.wasm` + manifest 作为包内容发布（可复用现有 dsh/GHP 渠道）。
- GitHub Releases + 自维护 JSON index：简单，但缺标准化的 digest/签名/发现体验。

### 3.3 市场 ≠ 存储

- **Market（索引/发现）**：`cordis-market` 提供搜索、版本元数据、权限审查、评分。
- **Registry（存储）**：OCI registry 存不可变 `.wasm`，内容寻址 + 签名。
- 不把两者混淆：market 可以索引多个 registry，registry 不理解市场语义。

## 4. 加载（Load，宿主侧）

```rust
use wasmtime::component::{Component, Linker};
use wasmtime::{Config, Engine, Store};

wasmtime::component::bindgen!({ path: "wit", world: "plugin" });

let mut config = Config::new();
config.async_support(true);
let engine = Engine::new(&config)?;

// 动态加载点：读文件 → 校验 → 编译
let component = Component::from_file(&engine, "plugin.wasm")?;

// 配置宿主可提供的 imports
let mut linker = Linker::new(&engine);
wasmtime_wasi::add_to_linker_sync(&mut linker, |s: &mut HostState| &mut s.wasi)?;
Plugin::add_to_linker(&mut linker, |s| s)?;

// 每个插件实例一个 Store：隔离 + 限额 + 权限
let mut store = Store::new(&engine, HostState { /* ... */ });
store.limiter(|s| &mut s.limits);
store.set_fuel(1_000_000)?;

let instance = Plugin::instantiate_async(&mut store, &component, &linker).await?;
let price = instance.call_quote(&mut store, "SKU-1").await?;
```

关键点：

- 「动态」= 运行时加载 `.wasm` 实现；**WIT 契约是编译期编进宿主的**，新增接口需同步升级宿主与 WIT。
- 权限在宿主：`Linker` 只暴露 manifest 授权的 imports；WASI FS/网络按 Store 配置。
- 卸载 = drop Store/Instance；热换 = 加载新 component 新建实例。
- 缺失 import、接口版本不匹配在实例化前就会失败。

## 5. 安装（Install，插件管理 CLI `rscordis` 负责）

Wasm Component 本身没有「安装」语义；安装由插件管理 CLI（`rscordis`，M5）完成。核心三步：**拉取 → 校验 → 登记**。

### 5.1 安装流程

```text
rscordis plugin add pricing@0.1.0
  1. 解析：market 查 pricing@0.1.0 → OCI ref
  2. 拉取：OCI pull 得到 plugin.wasm + manifest
  3. 校验：
     - sha256 digest
     - 签名（cosign/sigstore）
     - 组件导出接口（wasmparser / wasm-tools）
     - 导入是否可被宿主满足（缺接口 → 安装失败，不等到运行时）
     - manifest.api 与宿主 API 版本范围
  4. 落盘：~/.cordis/plugins/pricing/0.1.0/{plugin.wasm, manifest.yaml}
  5. 登记：写 lockfile；记录 capabilities；
     敏感权限（net/fs）提示用户授权并写入 grants.json
  6. 启用：生成/修改 profile 配置 entry（或 disabled 待手动 enable）
```

安装阶段**不执行插件代码**（可选做 wasmtime 预编译到本地缓存）。

### 5.2 宿主 home 布局与 cordis.lock

M5 的 home 布局（方案 §5.2）：`--home` > `CORDIS_HOME` > `$HOME/.cordis`（Windows `%USERPROFILE%\.cordis`）；路径规范化为绝对路径后使用，写命令顺手建缺失目录。

```text
$CORDIS_HOME (缺省 $HOME/.cordis)         谁写        说明
├── cordis.yaml                          使用者      用户 entry 树（顶层是 entry 数组）；CLI 只读
├── plugins.yaml                         rscordis    托管 entry 树（CLI 独占写；用户可改 config，排版与注释会被重写）
├── cordis.lock                          rscordis    安装记录（CLI 独占写）
├── plugins/
│   └── <name>/<version>/
│       ├── manifest.yaml                安装时从包/目录拷入
│       └── <entry: 指定的组件>           同上
├── vendor/                              分发者      随宿主分发的单文件组件（*.wasm）
│   └── vendor.lock                      分发者      名字 / 版本 / 文件 / 整文件摘要
├── index-sources.yaml                   rscordis    索引源清单（index add/remove 写）
├── host.yaml                            使用者      宿主设置（可选：默认 registry、wasm 限额）
├── cache/indexes/<source-id>.json        rscordis    索引缓存
├── .lock                                rscordis    写命令的排他锁
└── .tmp/                                rscordis    暂存（每次命令的临时目录，退出即删）
```

四条不变量（施工与测试都按这四条断）：

1. **可变状态只在 home 下**；仓库里没有任何路径被 `rscordis` 写过。
2. **宿主 = 一个 home**：两个 `--home` 之间不共享任何文件。
3. **`cordis.yaml` 永不被 CLI 改写**（用户手写内容的排版、注释都保留）；CLI 只写 `plugins.yaml`。
4. `--home` 的解析顺序：命令行 `--home` > 环境变量 `CORDIS_HOME` > `$HOME/.cordis`；规范化成绝对路径后使用；写命令顺手建缺失目录。

**为什么把托管 entry 单独放 `plugins.yaml`**：把 entry 写进用户 `cordis.yaml` 需要「读 YAML → 改一行 → 回写」，回写会重排用户文件的排版、丢注释、并且把 `!!js` 之类的写法交给一个本不该懂它的序列化器——用户手写文件与机器写文件互相踩。改成 CLI 独占一个文件，宿主启动时挂两条 `cordis:include` 根（`user` → `cordis.yaml`、`managed` → `plugins.yaml`），「entry 树里就有这一条」照样成立。代价：一个插件的 entry 有两个地方能写（用户自己在 `cordis.yaml` 里写一条也行），`doctor` 会把用户手写的同插件 entry 报成信息项。

**托管 entry 树 `plugins.yaml`**：顶层是 entry 数组，与 `cordis.yaml` 同格式（loader 直接能吃）；每行 `id` = 插件名、`name` = 插件名（裸名）。写回时**只改 `disabled`**，其余键（`config` / `group` / `isolate` / `inject` / `intercept` / 未知键）原样保留；解析不了 / 有 loader 拒绝的值时不改任何东西并给 `plugin.entries_broken`。

```yaml
# 由 rscordis 维护；注释与排版在每次写回时会被重写。config 字段可以手改，rscordis 会保留。
- id: helloworld
  name: helloworld
  disabled: false
```

**安装记录 `cordis.lock`**（YAML，`lock_version: 1`）：

```yaml
lock_version: 1
plugins:
  - name: helloworld
    active: 0.1.0            # 当前指针；缺省 = 已装但未激活
    previous: 0.0.9          # 可选：上一次的 active（--rollback 用）
    installed:
      - version: 0.1.0
        source:
          kind: registry     # registry | local | vendor
          ref: ghcr.io/casper-mars/helloworld:0.1.0
        digest: sha256:<64 hex>          # 载荷摘要（见 5.6）
        manifest_sha256: sha256:<64 hex> # 落盘那份 manifest.yaml 的 sha256
        api: ">=0.1.0 <0.2.0"
        capabilities: [log, effect]
        installed_at: 2026-12-23T12:00:00Z
    last_failure:            # 可选：最近一次失败的激活尝试
      version: 0.2.0
      code: wasm.trap
      message: "..."
      at: 2026-12-23T12:01:00Z
```

- 校验：`lock_version` 必须 `1`（别的值 → `plugin.lock_broken`）；未知顶层键 → `plugin.lock_broken`；`active` / `previous` 必须是 `installed` 里的版本（指针悬空 → `plugin.lock_broken`）；插件名 / 版本唯一、版本是 semver、`digest` 与 `manifest_sha256` 是 `sha256:` + 64 位小写 hex；`source` 的 `kind` 是闭集，按 kind 恰好写 `ref` / `path` / `vendor` 之一；空文件 / 缺文件 = 合法空表。
- 写回：整文件重写（同目录临时文件 → `fsync` → `rename`）；键序固定（按上表）；数组按 `name` / `version` 升序。
- 摘要的用法：安装时算一次 `sha256(载荷)` 与清单 `digest` 比对并把两个摘要写进锁；`doctor` 重算重验；宿主启动时不重算。

### 5.3 CLI 命令面（`rscordis`）

```text
rscordis plugin add <name>[@<version>]     # 拉取+校验+安装+登记
rscordis plugin remove <name>              # 卸载（先卸载运行实例）
rscordis plugin upgrade [<name>]           # 拉新版本，并存，切换 lockfile
rscordis plugin list                       # 已安装/已启用/权限
rscordis plugin enable|disable <name>
rscordis plugin doctor                     # 校验损坏/接口不兼容/缓存
```

命令名 `rscordis` 是负责人 2026-12-23 定的；命令面的最终拼写与子命令细节以 M5 技术方案为准（本页只做形态示例）。

### 5.4 升级与回滚

- 新版本安装到独立目录（`pricing/0.2.0/`），旧版本保留。
- 校验通过后切换 lockfile 指针 / 热换实例；失败则指回旧版本即回滚。
- 预编译缓存随 wasmtime 版本失效自动重建。

### 5.5 权限模型

- manifest 的 `capabilities` 是**请求**；宿主 `grants.json` 是**授权**。
- 实例化时只注入已授权的服务与 WASI 权限；未授权功能不可调用。
- 升级若新增权限，需要重新授权。

### 5.6 包格式与载荷摘要（M5）

**格式**：一个 wasm component 文件（`.wasm`），外加一个**自定义段** `cordis.manifest`（内容 = `manifest.yaml` 的 UTF-8 字节，原样）。分发形态只有一件；安装到 store 之后仍是两件（`manifest.yaml` + 组件）。清单格式版本仍是 `manifest: 1`，M5 补两个**可选**字段：`digest`（`^sha256:[0-9a-f]{64}$`）与 `config_schema`（任意映射，原样保留）；未知字段照旧拒收（`signature` 本期不做，出现仍按未知字段拒——这是预期的）。

```text
<component>                          <- 原来那份组件（前面的字节不变）
   sections ...
   custom section "cordis.manifest"    <- 只是追加在末尾
```

**装载规则（写与读同一条）**：

| 事 | 规则 |
| --- | --- |
| 写（`pack`） | 清单先算好 `digest`；用 `wasm-encoder` 在组件**末尾追加**一个 custom section（名字 `cordis.manifest`，payload = 清单字节）。**纯追加**，前面字节一个不动 |
| 读（`add` / `doctor`） | 用 `wasmparser` 遍历**组件顶层**的段，找名字按字节等于 `cordis.manifest` 的 custom section；**恰好一个**（没有 / 多个 → `plugin.package_invalid`）；把它抽出来当 `manifest.yaml` |
| 摘要 | `digest` = `sha256(去掉 cordis.manifest 段后其余字节)`：发布时先算后嵌、安装时先剥再算，两边同值。**目录形态**（没有段）等价于 `sha256(组件)` |
| 大小 | 组件 ≤ 128 MiB；清单 ≤ 64 KiB；清单不是合法 UTF-8；超过 / 非法 → `plugin.package_invalid` |
| 重编码 | 任何改动组件字节的工具（优化、去调试信息）都会让载荷摘要变 → 安装 / `doctor` 报 `plugin.digest_mismatch`。发布流程里 embed 是最后一步 |

**为什么摘要定在「载荷」上**：清单要写摘要、清单又在组件里，直接写「组件自己的摘要」是自指。定在「去掉清单段后的字节」上，既保留「清单自带摘要」的口径，又能让两边算出同一个值（写的时候是纯追加）。代价是这条规则本身要讲清楚——就是本节。

**目录安装（本地开发形态）**：读目录里的 `manifest.yaml` 与 `entry` 指的那个文件；不要求组件带段；清单可缺 `digest`（缺则安装时算并记进锁）。

**收包校验（任一条不过即拒绝）**：

| 检查 | 规则 |
| --- | --- |
| 段 | `cordis.manifest` 恰好一个；只认组件顶层；名字按字节比较 |
| 清单 | 解析与字段校验走 `cordis_wasm::manifest`（M4 同一份）；`entry` 越界仍按 M4 的 `wasm.manifest` 拒 |
| 摘要 | `sha256(载荷)` 必须等于清单 `digest`；不等 → `plugin.digest_mismatch` |

**兼容性后果**：带 `digest` / `config_schema` 的包在 M4 宿主（`8649201`）上会以 `wasm.manifest: unknown field` 被拒——这是预期的清晰失败（M4 的「未知字段拒收」本来就是为这个设计的）。反过来，M5 宿主读老清单（不带这两个字段）照常。

### 5.7 工具与发布（M5：`wkg` 适配器）

**为什么只有 `wkg`**：v1.1 改成「单个 wasm component + `cordis.manifest` 段」（5.6）之后，`wkg` 一个工具就能推 / 拉（`wkg oci push` / `wkg oci pull`）；签名 / 验签推到后期（本期不做），所以本期**没有** `oras` / `cosign`。适配器（`Transport`）是给「以后换工具 / 加签名」留的口子：只换实现，命令面、包格式、锁与验收口径都不变。本仓库只接它下面三条命令，**不实现 OCI 协议**、**不下载、不捆绑工具**（装 `wkg` 是使用者的前置条件；版本线 `1.x`，实际版本以 `doctor` 输出为准）。

**工具查找**：`CORDIS_WKG` 环境变量给工具的**绝对路径**（`PATH` 上没有 `wkg` 时用这个），否则在 `PATH` 上找 `wkg`。`CORDIS_WKG` 不是绝对路径 / 指向的文件不存在，按「找不到工具」处理。

**argv 形态（只用参数数组、不经 shell）**：

| 动作 | 命令 | 落盘断言 / 结论 |
| --- | --- | --- |
| 拉包 | `wkg oci pull <ref> -o <dir>/<name>.wasm` | 拉完断言 `<dir>` 里**恰好一个** `.wasm`，返回它的路径 |
| 推包 | `wkg oci push <ref> <file.wasm>` | 成功时从输出里取 manifest digest（本期不用 `--annotation`） |
| 版本检查 | `wkg --version` | 一次调用内只跑一次；结果进 `--verbose` 与 `doctor` 的 `tools{wkg}` |

- **超时**：默认 **120 s**（拉 / 推 / 版本检查同一上限），超时后终止子进程，错误消息里写清超时秒数。
- **输出**：stdout / stderr 全量捕获；进错误消息的只有 stderr 前 3 行，完整输出与目录清单只在 `--verbose` 下打。
- **凭证**：`wkg` 自己读它的配置（`wkg config` / docker config）；`rscordis` **不读、不存、不打印**任何凭据。

**转译表（工具的结论 → 用户看到的，M5 方案 §7.3）**：

| 来源 | 原始表现 | CLI 码 | 退出 | 用户看到的关键信息 |
| --- | --- | --- | --- | --- |
| `wkg` 不在（`CORDIS_WKG` 不合法 / `PATH` 上找不到） | spawn `NotFound` | `plugin.tool_missing` | 5 | 工具名 `wkg` + 需要的版本线（`1.x`）+ `CORDIS_WKG` 提示 + 离线入口 |
| `wkg --version` 不在支持的线 | 版本不在 `1.x` / 输出解析不出 | `plugin.tool_version` | 5 | 实际版本 + 期望线（`1.x`） |
| `wkg oci pull` 非 0 | exit ≠ 0 | `plugin.source_unreachable` | 5 | ref + stderr 前 3 行 + 离线入口提示（本地单文件 / vendored） |
| `wkg oci pull` 超时 | 超过 120 s 被终止 | `plugin.source_unreachable` | 5 | ref + 超时秒数 + 离线入口提示 |
| `wkg oci pull` 落成 0 或 ≥2 个 `.wasm` | 文件断言失败 | `plugin.package_invalid` | 4 | 期望「恰好一个 `.wasm`」+ 找到的文件名 |
| `wkg oci push` 非 0 | exit ≠ 0 | `plugin.tool_failed` | 5 | 工具名 + 退出码 + stderr 前 3 行 |
| `wkg oci push` 超时 | 超过 120 s 被终止 | `plugin.tool_failed` | 5 | 工具名 + 超时秒数 |
| `wkg --version` 非 0 | exit ≠ 0 | `plugin.tool_failed` | 5 | 工具名 + 退出码 + stderr 前 3 行 |

- 超时按退出码 5 归口：`pull` 超时算「来源不可达」（`plugin.source_unreachable`），`push` / 版本检查超时算「工具失败」（`plugin.tool_failed`），两处消息都写清超时秒数。
- 摘要 / 清单 / api / 接口 / 能力的转译（`plugin.digest_mismatch`、`wasm.*` 那几行）在 5.6 与 M4 的加载前校验里，不在本节。

## 6. 设计边界与未决问题

1. **标准缺口**：Wasm 生态只有分发标准（OCI artifact），没有标准安装语义（lockfile/权限/升级策略）；`rscordis plugin add` 需要自建 npm-like 层。
2. **接口演进**：WIT world 需采用版本号 + 兼容窗口；新增宿主能力要发新版 WIT，旧插件按旧 world 继续运行。
3. **资源语义**：宿主对象以 resource 暴露；需定义对象生命周期、引用语义与错误映射（详见 M4）。
4. **跨重启状态**：插件持久化状态归属（插件目录 / 宿主 stateDir）需在 manifest 中声明。
5. **依赖解析**：manifest 可声明插件依赖；服务依赖仍由运行时 `inject` 解决，二者不要混淆。
6. **多宿主语言**：wasm component 与宿主语言解耦；Rust 宿主直接用 wasmtime 原生，Go 宿主需评估 wasmtime-go（CGo）或自定义 core-wasm ABI（wazero 目前无 Component Model）。
