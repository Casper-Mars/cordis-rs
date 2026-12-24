# 插件格式与分发：构建 - 发布 - 安装

> 状态：草案 v0.1 · 2026-12-17（**M5 的前置设计**：2026-12-23 起为当前目标，D19；技术方案见 [docs/tech/m5-plugin-distribution-design-v1.2.md](tech/m5-plugin-distribution-design-v1.2.md)）
> 关联：[technical-design.md](technical-design.md) · [roadmap.md](roadmap.md)

> **M5 的前置设计** · 2026-12-23：本文档描述的是插件分发与市场链路的设计（Wasm 动态插件 + 分发链路），2026-12-23 起属 [roadmap.md](roadmap.md) §7 的**里程碑 M5**（D19；2026-12-17 的「后置 / 可选 B」是当时口径）。技术方案见 [docs/tech/m5-plugin-distribution-design-v1.2.md](tech/m5-plugin-distribution-design-v1.2.md)；CLI 命令面细节以该方案为准，本页按负责人 2026-12-23 定的名称写成 `rscordis`。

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

M5 起发布入口是 `rscordis plugin pack` / `publish`（见 5.10）：**先把清单嵌进组件**（`cordis.manifest` 段）再 `wkg oci push`。上面这两条手工命令仍可用，但手工 `wkg oci push` 不会替你嵌清单段——装的时候会因「不是 cordis 插件包（缺清单段）」被拒（`plugin.package_invalid`，退出 4）。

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

### 5.1 安装流程（现行：本地来源）

`rscordis plugin add <spec>` 的现行口径（M5 / T4；registry 来源见 5.8，vendored 来源见 5.12）：

1. **解析 `<spec>`**：本地路径 → `file:<path>` → `--vendor` → `--source <ref|path>` → OCI ref → `<name>@<ver>` + 索引 → `<name>@<ver>` + `--registry` / `host.yaml` 的默认 registry → `<name>` + 索引；解析不到给 `plugin.version_required` / `plugin.source_unresolved`（退出 2）。清单名字撞保留名（`group` / `include` / `timer` / `logger-console` / `hmr` 与任何 `cordis:` 前缀）→ `plugin.name_reserved`（退出 4）。
2. **取锁 + 暂存**：取 `<home>/.lock` 排他锁（被占 → `plugin.state_conflict`，退出 7），清掉 `<home>/.tmp/add/` 并建新的暂存目录。
3. **取包 / 读包**：本地目录读 `manifest.yaml` + `entry:` 指的组件；单个 `.wasm` 读 `cordis.manifest` 段（恰好一个，否则 `plugin.package_invalid`；清单缺 `digest` 也按包非法，目录来源可缺）。
4. **载荷摘要**：`sha256(去掉 cordis.manifest 段后的字节)` 与清单 `digest` 比（不等 → `plugin.digest_mismatch`，退出 4）；目录来源缺 `digest` 时算并记进锁。
5. **静态校验**：用与宿主同一份 `WasmResolver` / 契约 / 限额加载暂存目录（编译 + api 范围 / 事件表 / 宿主接口 / 能力）——失败原样透出 `wasm.*`（退出 4）。
6. **幂等**：同 `name@version` 已装且摘要相同 → 退出 0、`already installed`、不写任何文件；摘要不同 → `plugin.digest_conflict`（退出 7）。
7. **确认**：静态校验之后、落盘之前向 stderr 打印 name / version / source / digest（完整 64 位）/ api / capabilities 并读一行 stdin：只接受 `y` / `yes`（大小写不敏感），其余 = 拒绝 → 删 `.tmp/add/`、打印 `cancelled`、退出 1；**非 TTY 且没给 `--yes`** → 不落盘、退出 2、提示「非交互环境请加 --yes」；`--yes` 跳过确认。
8. **提交**：暂存目录（`manifest.yaml` + 组件）rename 到 `<home>/plugins/<name>/<version>/`，写 `cordis.lock` 的 `installed`（提交点 1）。
9. **探针**：对**落盘后**的目录起一次最小宿主（与宿主逐字段相同的契约 / 限额 / `WasmResolver`）跑一遍 `start`，30 s 不收敛 → `plugin.probe_timeout`（退出 6）；`--no-probe` 跳过探针（仍做静态校验，输出标 `probe: skipped`）。
10. **登记**：成功 → 写 `active` 与 `plugins.yaml` 行 `disabled: false`（退出 0）；探针失败 → `last_failure` 入锁、不写 `active` 与 entry 行（已装未启用）、`plugin.activation_failed` + `cause`（退出 6）。

确认前不落盘的判据：`<home>/plugins/`、`<home>/cordis.lock`、`<home>/plugins.yaml` 与确认前逐字节相同；唯一的写入是 `<home>/.tmp/add/`，拒绝时整目录删除。**探针会真实执行插件代码**（只跑 `start`，不授 WASI / 网络 / 事件，无外部副作用）——这是方案 §1.3.3 的代价。store 里存的是**原始组件**（单文件来源保留 `cordis.manifest` 段）+ 抽出的 `manifest.yaml`（与 M4 的目录形态一致）。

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

全局开关（写在 `plugin` 之前或任意位置都认）：`--home <dir>`、`--json`、`--offline`、`--verbose`、`--version`、`--insecure-http`（T8：放行 `http://` 索引源，内网用，见 5.9）。

| 命令 | 现行口径（M5 / T4 本地来源） |
| --- | --- |
| `rscordis plugin add <spec> [--source <ref\|path>] [--registry <host>] [--vendor] [--yes] [--no-probe]` | 装 + 静态校验 + 落盘 + 探针 + 启用（5.1）；本地目录 / 单文件来源；`--yes` 跳过确认；`--no-probe` 跳过探针（输出 `probe: skipped`）；registry 来源见 5.8；vendored 来源见 5.12（`--vendor` + `<home>/vendor/vendor.lock`） |
| `rscordis plugin remove <name>[@<version>] [--force]` | `remove <name>`：删 `plugins/<name>/` 整目录 + 锁里的 `name` 条目 + `plugins.yaml` 对应行（三处 residue = 0）；`remove <name>@<version>`：版本不是 `active` 才允许，是 `active` 且没 `--force` → `plugin.state_conflict`（退出 7）；`--force` 时 `active` 退到 `previous`（或清空），entry 行不动。`--force` 只用于带版本的 remove（`remove <name> --force` → `plugin.usage`，退出 2） |
| `rscordis plugin list` | 只读：锁 + `plugins.yaml` + `plugins/` 目录；不写文件、不持锁、不出网 |
| `rscordis plugin enable <name>` | 插件已装；**先探针**（没有 `--no-probe`），通过 → 写 `active`（需要时；没有 `active` 取 `installed` 里最新）与行 `disabled: false`；失败 → 退出 6、`last_failure` 入锁、行保持停用 |
| `rscordis plugin disable <name>` | 把行 `disabled` 置 `true`（没有行补一行）；不改锁、不动 `active`；已停用再调退出 0 |
| `rscordis plugin pack <dir> -o <file>` | 发布侧（5.10）：读目录 → 载荷摘要 → 静态校验 → 清单段末尾纯追加 → 单个 `.wasm`；输出 `path / size / payload_digest / manifest{name,version,digest}` |
| `rscordis plugin publish <dir\|file> --ref <ref>` | 发布侧（5.10）：目录先 pack 到临时文件 → `wkg oci push <ref> <file>` → 打印 `ref / digest（工具报的 manifest digest）/ payload_digest / index_entry`；**不上传索引**、没有 `--sign` |

命令名 `rscordis` 是负责人 2026-12-23 定的；命令面以 M5 技术方案 §7.1 / §7.2 为准（doctor 归 M5 的 T6；索引与检索见 5.9；发布侧见 5.10）。

**确认环节**（`add`；验收 3）：在静态校验通过之后、落盘之前，向 **stderr** 打印下面这段并读一行 stdin：

```text
about to install:
  name:      helloworld
  version:   0.1.0
  source:    /abs/path/helloworld (local)
  digest:    sha256:9f2c…（完整 64 位）
  api:       >=0.1.0 <0.2.0
  capabilities: log, effect
proceed? [y/N]
```

只接受 `y` / `yes`（大小写不敏感）；其余一律算拒绝（删 `.tmp/add/`、打印 `cancelled`、退出 1）。非 TTY 且没有 `--yes` → 不落盘、退出 2、提示「非交互环境请加 --yes」。`--yes` 跳过确认。确认前 `plugins/`、`cordis.lock`、`plugins.yaml` 与确认前逐字节相同（只有 `.tmp/<op>/` 被写，退出即删）。

**`list` 输出（人读，stderr）**：按 `name` 升序：

```text
NAME        ACTIVE  INSTALLED      ENTRY    SIGNATURE   STATE
helloworld  0.1.0   0.1.0, 0.2.0   enabled  unverified  enabled (v0.2.0 failed: wasm.trap)
```

列含义：`NAME` / `ACTIVE`（锁里的 `active`，没有写 `-`）/ `INSTALLED`（已装版本，升序）/ `ENTRY`（`enabled` / `disabled` / `-` 无行）/ `SIGNATURE`（本期恒为 `unverified`）/ `STATE`：判定顺序 `broken`（锁里有且 `active` 指向的目录缺 / 清单坏）→ `enabled`（有行且未停用）→ `disabled`（有行且停用）→ `inactive`（无行）；有 `last_failure` 时以括注显示版本与码。

**`--json`（所有命令同一外壳，schema 1）**：

```json
{"schema":1,"command":"add","ok":true,"data":{},"findings":[],"errors":[]}
```

`ok` = 退出码为 0；机器面只走 stdout，日志与确认提示走 stderr。`data`：`add` → `name / version / state(enabled|inactive) / source{kind,ref,path,vendor} / digest / api / capabilities[] / entry{id,enabled} / probe(ok|skipped|failed)`（失败时也带 `state / probe / last_failure`）；`remove` → `name / removed_versions[] / entry_removed`；`list` → `home / plugins[]{name, active, installed[], entry{id,enabled}, source, signature, state, last_failure}`；`enable` / `disable` → `name / enabled(bool) / probe`。`errors` 一条 `{code,message}`（§7.3 的码表）。

**退出码**（固定，§7.3）：0 成功（含幂等 `already installed` / 已停用再 `disable`）；1 用户拒绝确认（`cancelled`）/ 内部错误；2 用法错（参数、`version_required`、`source_unresolved`、非交互缺 `--yes`）；3 未安装（`plugin.not_installed` / `plugin.version_not_installed`）；4 校验不通过（`plugin.digest_mismatch` / `plugin.package_invalid` / `plugin.name_reserved` / `wasm.*`）；5 来源不可达或工具不可用；6 已落盘但启用失败（`plugin.activation_failed` / `plugin.probe_timeout`）；7 状态冲突（锁被占 / `plugin.digest_conflict` / 文件解析不了）；8 `doctor` 发现不一致 / `add --vendor` 的 `plugin.vendor_mismatch`（缺 `vendor.lock`、整文件摘要不符、`vendor.lock` 与 `vendor/` 对不上，见 5.12）。

**store 里存什么**：`<home>/plugins/<name>/<version>/` 两个文件 —— `manifest.yaml`（目录来源原样拷入 / 单文件来源 = 抽出来的 `cordis.manifest` 段）与清单 `entry:` 指定的组件（原始字节；单文件来源保留清单段）。`cordis.lock` 记 `installed[]`（`version / source / digest（载荷摘要）/ manifest_sha256 / api / capabilities / installed_at`）、`active` / `previous`、`last_failure`；`plugins.yaml` 一行 `{ id: <name>, name: <name>, disabled: <bool> }`（写回只改 `disabled`，其余键原样保留）。

**生效时机**：改配置 / 装 / 卸 / 启停都在**下一次宿主启动**生效；`remove` 不查也不杀正在跑的宿主进程（没有跨进程协议，不做 pid 文件）。

### 5.4 升级与回滚

`rscordis plugin upgrade <name>[@<version>] [--source <ref|path>] [--yes] [--no-probe]` 与
`rscordis plugin upgrade <name> --rollback` 的现行口径（M5 / T5，方案 §8.2 / §6.6）。本构建只做**本地来源**的
upgrade（目录 / 单个 `.wasm`）；解析落到 registry / vendored 来源时给 `plugin.usage`（退出 2，T7 / T9 两条来源入口都在 `add` 上，见 5.8 / 5.12）。

**`upgrade <name>[@<version>]`**：

1. **装目标版本**：按 5.1 的 1–8 步走（解析本地来源 → 取 `.lock` 排他锁与暂存 → 读包 / 摘要 / 静态校验 →
   同 `name@version` 已装时的幂等判断 → 确认 → 提交）；**旧版本目录一律不动**，也不重写它的锁记录。
   位置参数写 `<name>[@<version>]` 时名字与版本必须与来源清单一致（不一致 → `plugin.usage`，退出 2）；
   位置参数写成本地路径（目录 / `.wasm` / `file:<path>`）时名字与版本从清单读。
2. **版本并存**：新版本落盘到 `<home>/plugins/<name>/<version>/`（与 5.1 第 8 步同一个提交点，写
   `cordis.lock` 的 `installed`）；`plugins/<name>/` 下可以同时有多份版本目录，`active` 只有一个。
   **不做自动清理**（上一版是回滚凭据；只有 `remove <name>` 才全清）。
3. **确认**：与 5.1 第 7 步同一段提示、同一口径（`y/N`、`--yes` 跳过、非 TTY 无 `--yes` → 退出 2）；
   `--no-probe` 跳过探针（仍做静态校验，输出标 `probe: skipped`）。
4. **探针新版本**：对**落盘后**的目录起一次最小宿主（与 5.1 第 9 步同一份探针 / 契约 / 限额）。
5. **成功** → `active = 新版本`、`previous = 旧 active`、`last_failure` **清掉**、entry 行写回
   `disabled: false`（原本停用的行会被重新启用；§6.6 的 `enabled` 进入条件含 `upgrade`）；退出 0。
6. **失败**（探针失败 / 30 s 未收敛）→ `active` **不动**（仍旧版）、`previous` **不动**、
   `last_failure = 新版本`（`version` / `code` / `message` / `at`）、entry 行保持原状态；退出 6，消息含
   `cause`（`wasm.*` 等根因码）与「旧版仍在服务」。

**同 `name@version` 已装**（5.1 第 6 步的口径延伸）：摘要不同 → `plugin.digest_conflict`（退出 7）；摘要相同
且目标版本已经是 `active`、entry 行启用 → **幂等**（退出 0、不写任何文件、`already installed`）；摘要相同但
目标版本不是 `active`（换到已装的另一版、允许降级）→ 不重装、走同一个探针 + 切指针。

**`upgrade <name> --rollback`**：

1. 读 `previous`；没有 → `plugin.state_conflict`（退出 7，消息写「没有可回滚的版本」）；插件没装 →
   `plugin.not_installed`（退出 3）。`--rollback` 不收 `<name>@<version>`，也不收 `--source` / `--registry` /
   `--vendor`（给了 → `plugin.usage`，退出 2）。
2. **探针对 `previous` 的目录**（防止「上一版本身也坏了」）；`--no-probe` 跳过探针（仍做静态校验）。
3. **成功** → **交换** `active` 与 `previous`（`previous` 记回刚才那一版，所以还能再切回去）、entry 行
   写回 `disabled: false`（原本停用的行会被重新启用）、退出 0。
4. **失败** → **不动**（不写锁、不写条目，也不记 `last_failure`），退出 6。

回滚**不加确认环节**（只切指针、不落盘；`--yes` 接受但无副作用）。

**不加 `rollback` 子命令**：「换成上一版」是 `upgrade` 的一种目标版本选择；加子命令会把命令面从 7 条变成
8 条（§7.1 的七条必需子命令不变）。

**`--json` 的 `data`**（`add` / `upgrade` 共用形状 + 两个指针）：`name` / `version`（这次切到的版本）/
`state`（`enabled` / `disabled` / `inactive`）/ `source{kind,ref,path,vendor}` / `digest` / `api` /
`capabilities[]` / `entry{id,enabled}` / `probe`（`ok` / `skipped` / `failed`）/ `active` / `previous`；
回滚带 `"rollback": true`、换到已装的另一版带 `"already_installed": true`；升级探针失败时再带
`last_failure{version,code,message,at}`。

**退出码**：成功 / 幂等 0；用户拒绝确认 1；用法错（名字 / 版本与来源不符、`--rollback` 收版本或来源开关、
非交互缺 `--yes`、registry 来源）2；目标插件没装 3；校验不通过（`wasm.*` / `plugin.digest_mismatch`）4；
探针失败 / 超时 6；`plugin.digest_conflict` / 没有可回滚的版本 / 锁被占 / 锁与条目解析不了 7。

**生效时机**：指针切换在**下一次宿主启动**生效；正在跑的宿主不会因为这个命令换版本（`--rollback` 也一样）。
`list` 的 `active` / `installed[]` / `last_failure` 随 `upgrade` / `--rollback` 更新（`list` 仍只读）。

### 5.5 权限模型

- **不做能力授权**（需求方 2026-12-23 决定）：清单 `capabilities` 声明即授权，缺声明在装载前拒（M4 的 `wasm.capability_denied`）；没有 `grants.json`，也没有授权 / 拒绝 / 撤销这类命令。
- 升级不重新确认权限：新版本按自己的清单声明重跑同一套装载前校验；能力词只有四个：`log` / `timer` / `effect` / `event`。
- **WASI 一个能力都不授**：按 `wasm32-wasip2` 编出来的 `wasi:*` import 放行但不绑定，真调用即 `wasm.trap`（M4 / D-M4-11）。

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

**为什么只有 `wkg`**：v1.1 改成「单个 wasm component + `cordis.manifest` 段」（5.6）之后，`wkg` 一个工具就能推 / 拉（`wkg oci push` / `wkg oci pull`）；签名 / 验签推到后期（本期不做），所以本期**没有** `oras` / `cosign`。适配器（`Transport`）是给「以后换工具 / 加签名」留的口子：只换实现，命令面、包格式、锁与验收口径都不变。本仓库只接它下面三条命令，**不实现 OCI 协议**、**不下载、不捆绑工具**（装 `wkg` 是使用者的前置条件）。

**支持的版本线 = `0.16.x`（实测版本 `wkg 0.16.3`）**：M5 方案 §9.1 原文写的是「1.x 线」，同时写明「实施时把实际版本写进 `docs/plugin-distribution.md` 与 `doctor` 的输出；版本不符在验收前对齐」——真实工具线是 **0.x**（本卡实测 `wkg --version` → `wkg 0.16.3`），所以按那一句对齐到 0.16.x：`SUPPORTED_VERSION_LINE = "0.16.x"`，判定看 `major = 0` 且 `minor = 16`（`SUPPORTED_MAJOR = 0` / `SUPPORTED_MINOR = 16`），patch 不限。方案 v1.2 的「1.x」由 CTO 在下一版改口径；`doctor` 的 `tools{wkg}` 报实际版本（T6）。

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
| `wkg` 不在（`CORDIS_WKG` 不合法 / `PATH` 上找不到） | spawn `NotFound` | `plugin.tool_missing` | 5 | 工具名 `wkg` + 需要的版本线（`0.16.x`）+ `CORDIS_WKG` 提示 + 离线入口 |
| `wkg --version` 不在支持的线 | 版本不在 `0.16.x`（含 `major` / `minor` 对不上）/ 输出解析不出 | `plugin.tool_version` | 5 | 实际版本 + 期望线（`0.16.x`） |
| `wkg oci pull` 非 0 | exit ≠ 0 | `plugin.source_unreachable` | 5 | ref + stderr 前 3 行 + 离线入口提示（本地单文件 / vendored） |
| `wkg oci pull` 超时 | 超过 120 s 被终止 | `plugin.source_unreachable` | 5 | ref + 超时秒数 + 离线入口提示 |
| `wkg oci pull` 落成 0 或 ≥2 个 `.wasm` | 文件断言失败 | `plugin.package_invalid` | 4 | 期望「恰好一个 `.wasm`」+ 找到的文件名 |
| `wkg oci push` 非 0 | exit ≠ 0 | `plugin.tool_failed` | 5 | 工具名 + 退出码 + stderr 前 3 行 |
| `wkg oci push` 超时 | 超过 120 s 被终止 | `plugin.tool_failed` | 5 | 工具名 + 超时秒数 |
| `wkg --version` 非 0 | exit ≠ 0 | `plugin.tool_failed` | 5 | 工具名 + 退出码 + stderr 前 3 行 |

- 超时按退出码 5 归口：`pull` 超时算「来源不可达」（`plugin.source_unreachable`），`push` / 版本检查超时算「工具失败」（`plugin.tool_failed`），两处消息都写清超时秒数。
- 摘要 / 清单 / api / 接口 / 能力的转译（`plugin.digest_mismatch`、`wasm.*` 那几行）在 5.6 与 M4 的加载前校验里，不在本节。

### 5.8 注册来源（registry：`add <name>@<ver>` → ref → `wkg oci pull` → 校验落盘）

`rscordis plugin add` 的来源解析顺序与 ref 拼法按 M5 技术方案 §7.1 的 1–10 行（实现只有 `resolve` 一份）：

| 顺序 | 形态 | 判据 | 来源 kind |
| --- | --- | --- | --- |
| 4 | `--source <ref\|path>` | ref 形态（含 `/` 且含 `:`，或以 `@sha256:` 结尾）→ registry；其余按本地路径 | 按 ref / path |
| 5 | OCI ref 形态（`<spec>` 本身） | 同上 | `registry` |
| 6 | `<name>@<ver>` + 索引命中 | 用条目的 `source` 作 ref（`file:` 前缀按本地） | `registry` |
| 7 | `<name>@<ver>` + `--registry <host>` / `host.yaml` 的 `registry.default` | 按 `ref_template` 拼 ref；`--registry` 覆盖 `host.yaml` | `registry` |
| 8 | `<name>`（无版本）+ 索引 | 取最新稳定版本（跳过预发布），用条目的 `source` | `registry` |
| 9 | `<name>`（无版本）但没索引 | — | `plugin.version_required`（退出 2） |
| 10 | `<name>@<ver>` 但没索引也没 `--registry` / `--source` | — | `plugin.source_unresolved`（退出 2，三条来源入口各一行） |

- **ref 拼法**：`host.yaml` 的 `registry.ref_template`（缺省 `{registry}/{name}:{version}`），三个占位符 `{registry}` / `{name}` / `{version}`；`--registry <host>` 覆盖 `registry.default`。`host.yaml` 的 `registry` 段解析不了 / 类型不对 → `plugin.usage`（退出 2）。
- **索引**（T8 收口，详见 5.9）：`add` 的 6 / 8 两行经同一条索引读取管线（`rscordis` 的 `load_indexes`；数据面在 `cordis-plugin-store::index`，不另开一份）—— 没 `--offline` 时先抓（https / file / 本地路径，超时 10 s、重试 1 次，抓成功写缓存），抓失败退缓存标 `stale`（超过 7 天报 warning）；**坏 `index-sources.yaml` / 坏缓存 / 抓到的整份内容不合法 → `plugin.index_invalid`（退出 5）**，索引里没命中**且有源没读到** → `plugin.index_unreachable`（退出 5，带 url + 原因 + 仍可用的源），不再静默当空索引、也不再一律报 `plugin.source_unresolved`。索引条目的 `digest` **只做预检**：拉回包后与包内清单不一致 → `plugin.digest_mismatch`（退出 4，消息写明「索引声明 X，包内清单 Y」），权威是包内清单。**缺缓存不挡住安装**，坏索引也不挡住本地来源（本地路径 / `file:` / `--source` / `--vendor` / OCI ref 形态不读索引）。

**拉包与校验（§8.1 步 3 / 4 / 5 的 registry 分支）**：

1. `wkg oci pull <ref> -o <home>/.tmp/add/<name>.wasm`（T2 的 `Transport` / `WkgTransport` 适配器；只用参数数组、不经 shell）；拉之前跑一次 `wkg --version`，版本不在 `0.16.x` → `plugin.tool_version`（退出 5）。
2. 拉完断言目录里**恰好一个** `.wasm`（0 或 ≥2 → `plugin.package_invalid`，退出 4）；拉下来的临时文件不留在 store 里。
3. 读组件：找**恰好一个** `cordis.manifest` 段（缺 / 多 → `plugin.package_invalid`，退出 4）→ 抽出清单 → 载荷摘要 `sha256(剥掉清单段后的字节)` 与清单 `digest` 比（不等 → `plugin.digest_mismatch`，退出 4）→ M4 清单校验（`wasm.manifest`）→ `WasmResolver::load(<暂存目录>)` 静态校验（`wasm.*`，退出 4）。
4. 之后的确认 / 提交 / 探针 / 启用与本地来源**同一份实现**（5.1 的 9 / 10 步）：确认提示里 `source:` 写 `<ref> (registry)`。

**`wkg` 的失败转译（§7.3）**：

| 来源 | 原始表现 | CLI 码 | 退出 | 用户看到的关键信息 |
| --- | --- | --- | --- | --- |
| `wkg` 不在（`CORDIS_WKG` 不合法 / `PATH` 上找不到） | spawn `NotFound` | `plugin.tool_missing` | 5 | 工具名 `wkg` + 需要的版本线（`0.16.x`）+ `CORDIS_WKG` 提示 + 离线入口 |
| `wkg --version` 不在 `0.16.x` | 版本不符 | `plugin.tool_version` | 5 | 实际版本 + 期望线（`0.16.x`） |
| `wkg oci pull` 非 0 | exit ≠ 0 | `plugin.source_unreachable` | 5 | ref + stderr 前 3 行 + 离线入口提示（完整 stderr 只在 `--verbose`） |
| `wkg oci pull` 超时（120 s） | 超时被终止 | `plugin.source_unreachable` | 5 | ref + 超时秒数 + 离线入口提示 |
| `wkg oci pull` 落了 0 / ≥2 个 `.wasm` | 文件断言失败 | `plugin.package_invalid` | 4 | 期望「恰好一个 `.wasm`」+ 找到的文件名 |

**`--offline`（全局开关）**：registry 来源（`--registry` / `--source <ref>` / 索引命中 / OCI ref 形态）在解析阶段直接给 `plugin.source_unreachable`（退出 5），消息带「已开启 `--offline`」提示与离线入口，**不调 `wkg`**、不建 home。

**私有 registry 与凭据**：`--registry <host>`、`--source <ref>` 或 `host.yaml` 的默认 registry 都可以指向私有 registry；凭据由 `wkg` 自己读它的配置（`wkg config` / docker config），**`rscordis` 不读、不存、不打印**任何凭据。锁里记 `source.kind: registry` + `source.ref: <ref>`（原样，`--registry` 走 `ref_template` 拼出来的 ref 也原样记），供验收 15 / `doctor` / `list` 用。

**不在本节**：vendored 来源与 `vendor.lock` 见 5.12；发布侧（`pack` / `publish`）见 5.10；索引抓取与 `search` / `info` / `index` 见 5.9。

### 5.9 索引与检索（`search` / `info` / `index add|remove|list`；M5：T8）

索引是**静态 JSON v1**（M5 方案 §6.4），是第三方内容：只做格式校验，**任何字段都不参与安全判定**（5.7）。读取入口只有命令面（没有 Web 外壳）。

**`index.json` v1**（§6.4）：

```json
{
  "index_version": 1,
  "name": "casper-mars",
  "plugins": [
    {
      "name": "helloworld",
      "description": "示例插件：启动时打一行 helloworld",
      "versions": [
        {
          "version": "0.1.0",
          "source": "ghcr.io/casper-mars/helloworld:0.1.0",
          "digest": "sha256:<64 hex>",
          "api": ">=0.1.0 <0.2.0",
          "capabilities": ["log", "effect"],
          "published_at": "2026-12-23T00:00:00Z"
        }
      ]
    }
  ]
}
```

- **必填**：`index_version`（`1`）、`plugins[].name`（合法插件名）、`versions[].version`（semver、同插件内唯一）、`versions[].source`（OCI ref 或 `file:` 路径）；其余可选。
- **容错**（数据面只有一份实现，在 `cordis-plugin-store::index`：`parse_index` / `parse_index_sources` / `load_cached_index` / `render_index_sources` / `write_index_sources` / `write_cached_index` / `cached_index_age_seconds`；`rscordis` 只消费）：未知字段忽略并记 warning（向前兼容）；单条插件或版本不合法 → 跳过该条并记 warning（不整份失败）；同插件里重复的版本只留第一条。
- **整份拒**（`plugin.index_invalid`，退出 5）：整份解析不了 / 顶层不是对象 / 缺 `index_version` 或 `plugins` / `index_version` 不支持 / 大小超过 **8 MiB** / 插件条目超过 **10 000**。消息带文件（或索引 url）+ 原因。
- **`digest` 的含义**：与清单同口径（载荷摘要，5.6）；**只做预检**，权威是包内清单。

**`index-sources.yaml`**（§6.4）：

```yaml
sources:
  - id: casper-mars
    url: https://example.com/cordis/index.json
    added_at: 2026-12-23T00:00:00Z
```

- **`id`**：`--name <id>` 或从 URL 派生（host + 路径 slug：小写、末段去扩展名、截到 64，例 `https://example.com/cordis/index.json` → `example.com-cordis-index`、`file:///tmp/x/index.json` → `tmp-x-index`）；必须表内唯一、只含 `[A-Za-z0-9._-]`（缓存文件名的路径段）。
- **缓存**：`<home>/cache/indexes/<id>.json`（抓到的原文；`index add` 写、每次抓取成功也刷新）。
- **读写只有一份实现**在 `cordis-plugin-store::index`：落盘走 store 的原子写（临时文件 + fsync + rename）；写出的 YAML 走 loader 的同一个 emitter，能原样读回（空表写 `sources: []`）。
- 坏 `index-sources.yaml` / 坏缓存 → `plugin.index_invalid`（退出 5，带路径 + 原因），**不再静默当空索引**。

**抓取**（`rscordis` 的 `index_fetch`；`ureq` + rustls 只进 `rscordis`，依赖门见 §9.2 第 4 条）：支持 `https://`、`file://` 与本地路径；**`http://` 默认拒绝**，要全局开关 `--insecure-http`（内网用）——拒绝发生在发请求之前。单次抓取超时 **10 s**、失败**重试 1 次**（最多抓两次；只有传输失败才重试，超 8 MiB / 非 UTF-8 是内容问题不重试）。抓到的整份内容不合法 → `plugin.index_invalid`（带 url + 原因），**不退缓存**；抓不到（传输 / 读盘失败）才退缓存。

**缓存与陈旧**：读不到源（或 `--offline`）时用 `<home>/cache/indexes/<id>.json`，标 `stale`（抓取失败退回缓存 / 缓存超过 7 天）；超过 7 天另报一条 warning（不影响退出码）。缓存也没有 = 这个源这次**没法用**。

**命令**（§8.7；人读走 stderr、`--json` 走 stdout 的 schema 1 外壳，§7.2）：

| 命令 | 做什么 |
| --- | --- |
| `index add <url> [--name <id>]` | 写 `index-sources.yaml`（id 已存在 / id 不合法 → `plugin.usage` 退出 2；`http://` 没带 `--insecure-http` → `plugin.usage` 退出 2，不写配置、不发请求）。不在 `--offline` 时**顺手抓一次填缓存**：抓取失败**只告警**（人读写 stderr、`--json` 进 `data.warnings`），命令仍退出 0；`--offline` 下只登记不抓取。`--json` 的 `data`：`sources[]{id,url,added_at,cache{path,age_seconds,stale}}` / `warnings[]`。 |
| `index remove <id>` | 删条目与 `cache/indexes/<id>.json`；id 不存在 → `plugin.usage`（退出 2，带用法一行）。`--json` 的 `data` 同上（删后的剩余源）。 |
| `index list` | 只读（不持锁、不抓取、不解析缓存内容）：列源与缓存年龄。`--json` 的 `data.sources[]{id,url,added_at,cache{path,age_seconds,stale}}`（没缓存时 `age_seconds` 是 `null`、`stale` 是 `false`；`stale` 只看年龄是否超过 7 天）。 |
| `search <query>` | 抓取（或读缓存）所有索引源，按 `name` 与 `description` 做**大小写不敏感子串匹配**，输出结果与每条的版本列表（同名插件跨源合并成一条，版本按源顺序、`index` 标来源）。`--json` 的 `data`：`query` / `results[]{name, description, versions[]{version, source, digest, api, capabilities, published_at, index}}` / `indexes[]`（每源这次读取的状态）/ `warnings[]`。**抓取失败**：有缓存 → 用缓存标 `stale`、退出 0；**有源没法用**（抓取失败且无缓存，或 `--offline` 下无缓存）→ 退出 5 `plugin.index_unreachable`，消息带 url + 原因并列出**仍可用的源**（`data.results` 给仍可用源的部分结果、`data.unavailable[]` 给没法用的源）。 |
| `info <name>[@<ver>]` | **先看已装**（`cordis.lock` + `plugins.yaml`），再看索引：输出已装版本、`active`、entry 状态、索引里的版本列表 / 来源 / 兼容范围 / 能力 / 描述。`--json` 的 `data`：`name` / `installed`（bool）/ `active` / `index_versions[]`（同 `search` 的版本条目）/ `source{kind,ref,path,vendor}` / `api` / `capabilities` / `description`，另有 `installed_versions[]` / `entry{id,enabled}` / `indexes[]` / `warnings[]`。`source` / `api` / `capabilities`：已装从锁里取（权威），没装取索引里指定版本或最新稳定版；`description` 只来自索引。**坏的索引内容不拒已装插件**（索引错误降级成 warning），没装的才把索引错误报出去；名字既没装也不在任何索引源里 → `plugin.not_installed`（退出 3）。 |

**`--offline`（全局开关）**：索引**一律不抓**，只读 `<home>/cache/indexes/` —— `search` / `info` / 依赖索引的 `add`（`<name>[@<ver>]` 的 6 / 8 两行）都只用缓存；`index add` 只登记不抓取。`--offline` 下需要网络的来源解析仍给 `plugin.source_unreachable`（见 5.8）。

**索引字段不参与安全判定**（§5.7）：

- `source` 只用于定位（`file:` 前缀按本地，其余按 registry ref）；
- 索引条目的 `digest` **只做预检**：`add` 拉回包后，包内清单的 `digest` 与索引不一致 → 直接拒，码仍是 `plugin.digest_mismatch`（退出 4），消息写明「索引声明 X，包内清单 Y」，权威是包内清单；索引条目没写 `digest` 就不预检；索引与包一致时照常走 4 / 7 的流程；
- 索引里没有签名（本期不做签名 / 验签，验收 5 挂起）；索引不提供信任根；
- 坏索引不挡住本地来源：本地路径 / `file:` / `--source` / `--vendor` / OCI ref 形态的解析**不读** `index-sources.yaml` 与缓存。

**报码**（§7.3）：`plugin.index_invalid`（退出 5：整份解析不了 / 版本不支持 / 超限 / 坏 `index-sources.yaml` / 坏缓存）、`plugin.index_unreachable`（退出 5：抓取失败且无缓存 / `--offline` 下无缓存）、`plugin.digest_mismatch`（退出 4：索引预检不符）、`plugin.usage`（退出 2：`index add` / `index remove` 的参数问题）、`plugin.not_installed`（退出 3：`info` 既没装也不在索引里）。

**不在本节**：`pack` / `publish` 见 5.10；vendored 来源与 `vendor.lock` 见 5.12；`doctor` 的索引检查（D12）见 5.11；签名 / 验签本期不做；索引没有 Web 外壳，也没有评分 / 评论 / 推荐。

### 5.10 发布侧（`pack` / `publish`；M5：T10）

**`rscordis plugin pack <dir> -o <file>`**（§8.8 ①–⑦，逐条落地）：

| 步 | 做什么 |
| --- | --- |
| ① | 读 `<dir>/manifest.yaml` + 清单 `entry:` 指的组件（与目录安装**同一份**读取规则：清单走 M4 的解析器，组件走 `Package::open`） |
| ② | 算**载荷摘要**：目录形态没有清单段，等价于 `sha256(组件)`（5.6） |
| ③ | 清单**缺** `digest` → 把算出来的值写进**包内**清单（源目录的 `manifest.yaml` **不改**；常规是追加一行 `digest: <载荷摘要>`，追加后回读校验，不成立就退回「解析成值 → 插 `digest` → 用 loader 的 emitter 整份重写」）；清单**有**但与载荷不符 → `plugin.digest_mismatch`（退出 4） |
| ④ | `WasmResolver::load(<暂存目录>)` 做静态校验（编译 + api / 事件表 / 接口 / 能力）——打包前就拦住坏包（`wasm.*`，退出 4） |
| ⑤ | `wasm-encoder` 在组件**末尾纯追加** `cordis.manifest` 自定义段（payload = 包内清单的 UTF-8 字节）；**前面字节一个不动**；嵌入之后再按读包规则算回来，载荷摘要必须还是那个值 |
| ⑥ | 写 `-o` 指定的单个 `.wasm`（原子写：同目录临时文件 → `fsync` → `rename`；父目录缺就建）；两处 `-o` 守卫都是 `plugin.usage`（退出 2）：指到已存在的目录、或**落在源目录里**（`-o <dir>/<entry>` 会盖掉源组件，之后该目录再 pack 会因「组件已有 `cordis.manifest` 段」被拒 4；比较前两边按当前目录词法归一） |
| ⑦ | 输出 `path` / `size` / 载荷摘要（`payload_digest`）/ `manifest{name,version,digest}`（`--json` 的 `data` 同形状；人读写 stderr） |

**两次 pack 逐字节一致**：整条链上没有时间戳、没有临时路径进字节、没有重编码——同一份目录读两次得到同一份字节（`crates/rscordis/tests/pack_publish.rs` 断言：不同输出路径各跑一次、同一路径连跑两次）。

**`rscordis plugin publish <dir|file> --ref <ref>`**（§8.8）：

1. **目录** → 先 `pack` 到临时文件（`<home>/.tmp/publish/out/package.wasm`）；**单文件** → 直接用那一个文件（推的就是它，不是副本）；
2. 按收包规则读一遍（`cordis.manifest` 段恰好一个、清单必须声明 `digest`、载荷摘要相等）——坏包在**调工具之前**就拒（`plugin.package_invalid` / `plugin.digest_mismatch`，退出 4），`wkg` 一次都不调；
3. `wkg oci push <ref> <file.wasm>`（T2 的 `Transport::push`；推之前先跑一次 `wkg --version`，不在 `0.16.x` → `plugin.tool_version`，退出 5）；
4. 输出：`ref`、**载荷摘要**（`payload_digest`）、**工具报的 manifest digest**（`digest`：`wkg oci push` 打的那行 `digest: sha256:…` 是 **artifact** digest，与载荷摘要不是一回事，两个字段分开给）、以及一段**可直接贴进索引的 JSON**（`index_entry`，形状见下）。
5. **`--ref` 与清单不一致只提示**（不改退出码）：ref 末段的仓库名与清单 `name` 不一致、或 `:tag` 与清单 `version` 不一致，各给一条 warning（人读写 stderr，`--json` 进 `data.warnings`）；照常推——装的时候认的是**包内清单**（名 / 版本 / 摘要），ref 只定位。按 `@sha256:…` 固定的 ref 没有 tag，跳过 tag 那条。

`index_entry`（§6.4 的 `plugins[]` 一条；`digest` 与清单同口径 = **载荷**摘要）：

```json
{
  "name": "helloworld",
  "versions": [
    {
      "version": "0.1.0",
      "source": "ghcr.io/casper-mars/helloworld:0.1.0",
      "digest": "sha256:<64 hex>",
      "api": ">=0.1.0 <0.2.0",
      "capabilities": ["log", "effect"],
      "published_at": "2026-12-24T10:00:00Z"
    }
  ]
}
```

**索引登记是发布者的事**：`publish` 只打印条目，**不**替发布者上传 / 改写任何 `index.json`（写进他们自己的索引并托管，5.9 的索引源由使用者 `index add`）。

**错误与退出码**（§7.3）：`wkg` 缺失 → `plugin.tool_missing`（5）；版本不在线 → `plugin.tool_version`（5）；`oci push` 非 0 / 超时 → `plugin.tool_failed`（5，消息带 ref + 退出码 + stderr 前 3 行）；`--offline` 下要网络 → `plugin.source_unreachable`（5，**不调** `wkg`）；`--ref` 是空白串 → `plugin.usage`（2）。**没有 `--sign`**（签名本期不做）。**凭证**由 `wkg` 自己读它的配置，本仓库不读、不存、不打印。

**真实 GHCR 端到端（验收 2）**：`crates/rscordis/tests/e2e_ghcr.rs`（`#[ignore]` + `CORDIS_E2E_GHCR=1`；附录 D 的 M5-AC02）——pack → `publish --ref ghcr.io/casper-mars/helloworld:0.1.0` → 干净 home 上 `plugin add helloworld@0.1.0 --registry ghcr.io/casper-mars --yes` → 锁里 `source.kind=registry` + `source.ref` → 起宿主出现 `hello: helloworld` → SIGTERM 退出 0。**工具本身的正确性只由这一条（真 `wkg`）证明**，假 `wkg` 只模拟退出码与输出文本。

**home 要求（读什么 / 写什么）**：`pack` / `publish` 都要**可解析的 home**（`--home` > `CORDIS_HOME` > `$HOME/.cordis`）——静态校验读 `<home>/host.yaml` 的 `wasm` 限额、暂存走 `<home>/.tmp/<op>/`、写的时候持 `<home>/.lock`（§7.6）。所以两条命令**会写** `<home>/`、`<home>/.tmp/<op>/`（退出即删）与 `<home>/.lock`（排他锁 + 本进程 pid）——同一 home 上再跑一条写命令会撞锁 → `plugin.state_conflict`（退出 7）；**不写**的是 home 里的状态文件（`cordis.lock` / `plugins.yaml` / `plugins/` / `cordis.yaml` / `index-sources.yaml` / `cache/`，`host.yaml` 也只读），发布不改任何已装插件 / 条目 / 索引。

**不在本节**：签名 / 验签（后期，5.7）；索引抓取与 `search` / `info` / `index`（5.9）；vendored（5.12）；`doctor`（5.11）。

### 5.11 doctor（只读自查：D1–D16；M5：T6）

**`rscordis plugin doctor [--fast]`**：对照 `cordis.lock` 与宿主 home 做一遍全量自查（方案 §8.6 / §10.3；验收 13）。
**只报不改**：不写任何文件（不建 home、不写 `.lock` / `.tmp` / 缓存 / 锁 / 条目）、不持锁、不自动修复、不抓索引
（D12 只读缓存）、**不启动插件**（D6 只做静态编译 + 加载前校验，不是激活）。跑前跑后整个 home（`cordis.lock` /
`plugins.yaml` / `plugins/` / `.tmp/` / `.lock`）逐字节一致。

**判据（D1–D16；级别与码照 §8.6）**：

| # | 检查 | 码 | 级别 |
| --- | --- | --- | --- |
| D1 | `cordis.lock` 能解析、`lock_version` 支持、数组写法合法 | `plugin.lock_broken` | 错误 |
| D2 | 每个 `installed` 版本都有 `plugins/<name>/<version>/` 目录，且清单与 `entry` 组件都在 | `plugin.store_missing` | 错误 |
| D3 | `sha256(载荷) == lock.digest` | `plugin.digest_mismatch` | 错误 |
| D4 | `sha256(manifest.yaml) == lock.manifest_sha256` | `plugin.manifest_mismatch` | 错误 |
| D5 | 清单可解析，`name` / `version` 与锁一致，`api` / `capabilities` 与锁一致 | `plugin.manifest_mismatch` | 错误 |
| D6 | `WasmResolver::load(dir)` 通过（编译 + api + 接口 + 能力，按当前宿主；宿主同一个 `host::build_wasm_stack` / `host::wasm_config`） | `wasm.*` | 错误（`--fast` 跳过） |
| D7 | `active` / `previous` 指向 `installed` 内 | `plugin.lock_broken` | 错误 |
| D8 | `plugins.yaml` 能解析、每行 `name` 是已装插件、同名不重复、`id` 不冲突 | `plugin.entries_broken` / `plugin.entry_broken` | 错误 |
| D9 | 已装版本没有 entry 行（`inactive`） | `entry.inactive` | 信息（提示 `enable`） |
| D10 | `plugins/` 下有锁里没有的版本目录 | `plugin.store_orphan` | 警告 |
| D11 | `cordis.yaml` 里指向路径 / 指向未装名的 entry（手工装法） | `entry.unmanaged` | 信息 |
| D12 | 索引缓存可解析；超过 7 天标 `stale` | `index.stale`（信息）/ `index.cache_invalid`、`index.sources_invalid`（警告） | 信息 / 警告 |
| D13 | `vendor.lock` 与 `vendor/` 一致 | `plugin.vendor_mismatch` | 警告 |
| D14 | `wkg` 存在性 + 版本线 | `plugin.tool_missing` / `plugin.tool_version` | 警告（本地形态不需要工具） |
| D15 | `.tmp/` 有残留 | `tmp.residue` | 信息 |
| D16 | `host.yaml` 能解析（含 wasm 配置过得了宿主限额校验；宿主同一份 `host::wasm_config` / `host::wasm_config_error`） | `plugin.usage` | 错误 |

- **信息 / 警告项的 code 不是 `plugin.*` 码**（不进 §7.3 的码表、不影响退出码）：`entry.inactive` / `entry.unmanaged` /
  `entry.invalid`（D11 的坏 `cordis.yaml`）/ `index.stale` / `index.cache_invalid` / `index.sources_invalid` / `tmp.residue`。
  `--json` 的 `findings[].code` 要稳定标识，这几个是固定的名字。
- **判据落在哪**：D1–D4 / D7 / D8 / D10 由数据层 `cordis-plugin-store::check_structure` 出（唯一实现）；D2 的「目录 /
  清单 / `entry` 组件在不在」与宿主解析期 `StoreResolver` 共用同一份 `locate_version` + `VersionFiles::component`。
  D5 / D6 逐插件（`name` 升序）× 逐已装版本（semver 升序）；D6 与宿主 / 探针同一份接线（`host::build_wasm_stack`，
  内部调的就是 `host::wasm_config`：空事件表、无服务绑定、`dynamic_services = false`、限额与 `auto_tick` 取
  `host.yaml`），只调 `WasmResolver::load`（D6 的候选直接用 store 的 `VersionFiles::component` 判组件在不在，不另写
  一份路径归一）。**`WasmConfig` 只有一份正文**（`host::wasm_config`）：D6 建栈与 D16 的 `WasmConfig::validate` 判的
  是同一份配置——`--fast` 跳过 D6 不建栈，也照样校验这一份，不会漏判。D2 缺件 / D5 不过 / `host.yaml` 不过的版本
  **不跑 D6**（不重复报，也不拿默认设置假装能校验）；D5 比较 `api` / `capabilities` 时按值比（能力词顺序不算不一致）。
- **D9**：`cordis.lock` 有已装版本、`plugins.yaml` 没有对应行 → 信息一行，提示 `rscordis plugin enable <name>`。
- **D11**：`cordis.yaml` 里 `name` 是路径（含 `/` / `\` / 以 `.` 开头 / 绝对路径）或裸名不在锁里（`cordis:` 内置名与原生名
  `group` / `include` / `timer` / `logger-console` / `hmr` 除外）→ 信息 `entry.unmanaged`；`cordis.yaml` 读不了 / 不是 entry
  数组 / 某行没有 `name` → 警告 `entry.invalid`。
- **D12**（消费 T8 的索引数据面：`load_index_sources` / `load_cached_index` / `cached_index_age_seconds`；不抓取）：
  坏 `index-sources.yaml` → 警告 `index.sources_invalid`；某个源的缓存解析不了 → 警告 `index.cache_invalid`；缓存超过 7 天
  （`CACHE_STALE_AFTER_SECONDS`）→ 信息 `index.stale`；没缓存不报。
- **D13**：`vendor.lock`（`vendor_version: 1` + `packages[]{name, version, file, digest}`）与 `vendor/` 比：文件缺 / 整文件
  摘要不符 / 锁本身不合法 → 警告 `plugin.vendor_mismatch`（消息带两个摘要或原因）；没有 `vendor.lock` 不报。解析与整文件校验走
  `cordis_plugin_store::vendor`（与 `add --vendor` 同一份实现，5.12）；只检查，不做 vendored 安装。
- **D14**：工具查找走 `CORDIS_WKG`（绝对路径）否则 `PATH`（T2 的 `ToolLocator` / `WkgTransport`，版本线取现行常量）；
  找不到 → 警告 `plugin.tool_missing`；版本不在线 / `wkg --version` 跑不起来 → 警告 `plugin.tool_version`。`wkg --version`
  是本地子进程（不出网），`--offline` 不影响这一条；**本地形态不需要工具**，所以只是警告、不改退出码。
- **D15**：`.tmp/` 下每一条残留一行信息（`tmp.residue`）；doctor 不删它（空 `.tmp/` 不算）。
- **D16**：`host.yaml` 解析不了（YAML / 字段类型 / 未知键）或 wasm 配置过不了宿主限额校验 → 错误 `plugin.usage`（与
  `add` / 宿主启动同一档；消息折成单行进人读）。限额校验判的是 `host::wasm_config` 那一份、消息复用
  `host::wasm_config_error` 的格式化——与宿主启动报的 wasm config 错误**逐字相同**（`--fast` 下也照查）。

**输出（人读走 stderr）**：

1. 每条 finding 一行：`severity code plugin version path message`（缺的字段写 `-`；`message` 折成单行）；
2. `lock_version: <n|->`（锁解析不了写 `-`）；
3. `tools: wkg=<首行原文|实际版本|missing|error>`；
4. `findings: N (error E, warning W, info I)`；
5. 空数据（没有任何插件 / entry / store 目录 / 索引源 / `vendor.lock` / `.tmp` 残留）**且没有任何 finding** 时再加一行
   `nothing to check (无可检查项): no plugins are installed`（空 home 但有坏 `host.yaml` / 缺 `wkg` 这类带 finding 的情况
   不打，免得与 error / warning 行自相矛盾）。

输出顺序固定：`check_structure` 的 finding（D1–D4 / D7 / D8 / D10，按它的 push 序）→ D5 → D6 → D9 → D11 → D12 →
D13 → D14 → D15 → D16。

**`--json`（stdout，schema 1；§7.2）**：外壳同所有命令（`schema` / `command: "doctor"` / `ok` / `data` / `findings` /
`errors`）；**`ok` = 退出码为 0**（有错误级 finding 时 `ok: false`）。`data`：

| 字段 | 内容 |
| --- | --- |
| `home` | home 绝对路径 |
| `findings[]` | 每条：`severity`（`error` / `warning` / `info`）、`code`、`plugin`、`version`、`path`、`message`（没有的写 `null`）；`message` **可能多行**（D16 带宿主那份 `usage:` 行；人读折成单行） |
| `tools` | `{ wkg }`：`wkg --version` 的首行原文（版本在线）/ 实际版本（版本不在线）/ `null`（缺失或跑不起来） |
| `lock_version` | 锁版本（解析得了或没有锁文件 = `1`；锁坏了 = `null`） |
| `message` | 只有「无可检查项」时出现（没有可查内容**且** findings 为空）：「无可检查项」的说明 |

外壳的 `findings[]` 与 `data.findings` 是同一份（§7.2：`findings` 只在 `doctor` 用）；`errors[]` 为空；`--json` 不写 stderr。

**`--fast`**：跳过 D6（不建宿主栈、不逐个编译组件），只做结构、摘要与条目检查（D1–D5 / D7–D16 照做）；适合快速看一眼
home 对不对得上。与 `--json` 可以同用。

**退出码**（§7.3）：有**错误**级 finding → **8**；只有警告 / 信息 → **0**；空数据 → **0**（报「无可检查项」）。
严重度与退出码精确对应：警告 / 信息（D9 / D10 / D11 / D12 / D13 / D14 / D15）一律 0，只有 D1–D8 / D16 这类错误级才 8。
**doctor 的退出码只看 finding 的 `severity`**（错误 → 8，警告 / 信息 → 0），**不走 §7.3 的「码 → 退出码」映射**：同一个码在
别的命令上可能是另一个退出码（`plugin.usage` 在 `add` 是 2、在 doctor 的 D16 是 8；`plugin.lock_broken` 在 `list` 是 7、
在 doctor 的 D1 / D7 是 8）——脚本别拿 `error::exit_code_for` 那一张表去套 doctor 的 finding。

**验收 13 的复现**（临时 home，夹具 `crates/cordis-wasm/tests/fixtures/hello`）：先 `plugin add <hello 目录> --yes` 装一个
健康 home，然后分别：① 删 `plugins/hello/0.1.0/`；② 改 `cordis.lock` 里的 `digest`（或 `manifest_sha256`）；③ 改
`plugins/hello/0.1.0/hello.wasm`；④ 往 `plugins.yaml` 加一条指向未装插件的行——每次 `plugin doctor` 各报一条、退出 8；
跑 doctor 前后整个 home 文件哈希一致。

**不在本节**：自动修复（doctor 只报不改）；vendored 安装（5.12）；`pack` / `publish`（T10）；签名 / 验签本期不做。

### 5.12 离线三形态（本地文件 / vendored / `--offline` 全链路；M5：T9）

方案 §5.7 的三条离线形态，逐条落地：

| 形态 | 入口（§7.1 的判定顺序） | 走什么 | 锁里 `source.kind` |
| --- | --- | --- | --- |
| **本地文件 / 目录** | 第 1 行 `add <路径>`（按当前目录解析后存在）、第 2 行 `add file:<路径>` | 本仓库读文件 / 目录 + 本地算**载荷**摘要；不出网 | `local`（`source.path` 记原路径） |
| **vendored** | 第 3 行 `add <name>@<ver> --vendor` | 读 `<home>/vendor/<name>-<ver>.wasm` + `<home>/vendor/vendor.lock`：**先校整文件 sha256、再校包内清单的载荷摘要**；不出网 | `vendor`（`source.vendor` 记文件名） |
| **registry** | 第 4 / 5 / 6 / 7 / 8 行（`--source <ref>` / OCI ref / 索引命中 / `--registry`） | `wkg oci pull`（5.8）；**需要网络** | `registry`（`source.ref`） |

前两条（1 / 2 / 3 行）**不读** `index-sources.yaml` 与 `cache/indexes/`——坏索引 / 坏缓存不挡本地与 vendored 来源（判据只有一份：`rscordis::resolve` 的 `route` + `index_needed`，5.9 末尾那条）。

**`vendor.lock`**（§6.5，分发者给、CLI 只读）：

```yaml
vendor_version: 1
packages:
  - name: helloworld
    version: 0.1.0
    file: helloworld-0.1.0.wasm
    digest: sha256:<整个 .wasm 文件的摘要>
```

- **解析只有一份实现**在 `cordis-plugin-store::vendor`：`parse_vendor_lock` / `load_vendor_lock` / `verify_vendor_package`（`add --vendor` 与 `doctor` 共用；`rscordis` 只消费，不另写一份）；
- **四个字段都必填**：`name`（合法插件名）、`version`（semver）、`file`、`digest`；
- **`file` 越界校验**：必须是 `<home>/vendor/` 下的**裸文件名**（不含 `/` / `\`、不是 `.` / `..`）——分发者给的是第三方内容，不许它指到 `vendor/` 之外；
- **严格、不向前兼容**：未知顶层键（只认 `vendor_version` / `packages`）、未知条目键（只认 `name` / `version` / `file` / `digest`）、`vendor_version` 不是 `1`、同 `name@version` 重复列两条 → 一律 `plugin.vendor_mismatch`；
- 空文件 / 缺 `packages` = 空表（与 `cordis.lock` 同一口径）；**不写** `vendor.lock`（分发者的文件）。

**`add <name>@<ver> --vendor`**（§8.1 的 3 / 4 / 5 步在这一支上的形态）：

| 步 | 做什么 | 失败 → 码（退出码） |
| --- | --- | --- |
| 1 | 第 1 步解析：`--vendor` 命中 §7.1 第 3 行，取件路径 = `<home>/vendor/<name>-<ver>.wasm`（`<name>@<ver>` 必须带版本，没版本 → `plugin.version_required`） | `plugin.version_required`（2） |
| 2 | 读 `<home>/vendor/vendor.lock`（缺文件 / 解析不了 / `file` 越界） | `plugin.vendor_mismatch`（8） |
| 3 | 按 `name@version` 找那条记录，且它的 `file` 必须就是 `<name>-<ver>.wasm` | `plugin.vendor_mismatch`（8） |
| 4 | **整文件**校验：按 `digest` 重算 `sha256(vendor/<file> 整份字节)`（缺文件 / 摘要不符） | `plugin.vendor_mismatch`（8） |
| 5 | 读包：找**恰好一个** `cordis.manifest` 段、抽清单；清单的 `name` / `version` 必须就是第 1 步那个 `name@version` | `plugin.package_invalid`（4）/ `plugin.vendor_mismatch`（8） |
| 6 | **载荷**校验：剥掉清单段后算 sha256 与清单 `digest` 比（§8.1 步 5，与单文件 / registry 来源同一份实现） | `plugin.digest_mismatch`（4） |
| 7 | 静态校验（`WasmResolver::load`：编译 + api / 事件表 / 接口 / 能力） | `wasm.*`（4） |
| 8 | 幂等 / 确认 / 提交 / 探针 / 启用——与本地来源**同一套**（§8.1 的 8–12 步） | `plugin.digest_conflict`（7）/ 退出 6 |

- **两侧摘要都要过**：`vendor.lock` 的 `digest` 是**整文件**（`.wasm` 全部字节，含清单段），锁里 `installed[].digest` 与清单声明的是**载荷**（剥掉清单段）——两个口径不混用；改一个字节就整文件摘要不符，改清单里的 `digest` 就载荷不符；
- **退出码口径（结构评审已确认：review-m5-t9，PR #76）**：§7.3 的码表把 `plugin.vendor_mismatch` 标成「8（`doctor`）」。`add --vendor` 的缺文件 / 整文件摘要不符**沿用同一码与同一退出码 8**——一个码只对应一个退出码，不为 `add` 另开一档；T6 的 `doctor` 用同一条校验、同一个码；5.3 的退出码总表已把这一档补全；
- 1→7 步之间**不写** store / 锁 / 条目（唯一被写的是 `<home>/.tmp/add/`，被拒即删）；被拒的 vendored 安装三处零写入（`crates/rscordis/tests/offline.rs` 断言）；
- **不出网**：这一支一次 `wkg` 不调、一次索引不抓（`--offline` 与否都一样）。

**`--offline`（全局开关，§5.7 末段）的禁止面**：

| 动作 | `--offline` 下 |
| --- | --- |
| `wkg oci pull`（`add` / `upgrade` 的 registry 来源）、`wkg oci push`（`publish`） | **不调**；解析落到需要网络的来源直接 `plugin.source_unreachable`（退出 5），消息含「已开启 `--offline`」+ 离线入口（本地单文件 / vendored） |
| 抓索引（`search` / `info` / 依赖索引的 `add` / `index add` 的顺手抓取） | **不抓**；只读 `<home>/cache/indexes/`。有缓存 → 照常出结果并标 `used_cache`；**无缓存** → `plugin.index_unreachable`（退出 5）；`index add` 只登记不抓取 |
| 本地文件 / 目录、vendored 来源（§7.1 的 1 / 2 / 3 行） | **照常装成功**（这三行本来就不碰网络） |

**三条离线形态的端到端用例**（`crates/rscordis/tests/offline.rs`，9 条；夹具 = 仓库里已有的 `crates/cordis-wasm/tests/fixtures/hello`）：

| 场景 | 用例 | 断言要点 |
| --- | --- | --- |
| ① 本地单文件 / 目录（验收 14） | `offline_directory_install_succeeds_and_host_logs_helloworld`、`offline_single_file_install_succeeds_and_host_logs_helloworld` | `--offline add <路径> --yes` → 退出 0、`list` 启用、起宿主日志出现 `helloworld`、锁里 `source.kind=local` |
| ② vendored 装成功且不出网（验收 16） | `vendored_install_lands_in_lock_with_vendor_source_and_never_touches_the_network`、`vendored_install_without_offline_flag_still_makes_no_network_call` | 退出 0、锁里 `source.kind=vendor` + `source.vendor=hello-0.1.0.wasm`、`list` 启用、起宿主日志出现 `helloworld`、**载荷**摘要 ≠ `vendor.lock` 的整文件摘要 |
| ③ 改一个字节的 vendored 包被拒（验收 16 负向） | `a_single_changed_byte_in_a_vendored_component_is_vendor_mismatch_exit_8`、`a_vendored_package_with_a_wrong_payload_digest_is_digest_mismatch_exit_4`、`vendored_install_requires_a_vendor_lock_that_matches_the_vendor_directory` | 整文件摘要不符 → `plugin.vendor_mismatch`（退出 8，消息带名字 + 期望 + 实际）；载荷摘要不符 → `plugin.digest_mismatch`（退出 4）；store / 锁 / 条目**零写入**、`.tmp/add` 清干净；缺 `vendor.lock` / 没列该 `name@version` / `file` 对不上 / 文件缺 → 同一码 |
| ④ 索引读缓存 + registry 被挡 | `offline_index_forms_read_only_the_cache_and_never_fetch`、`offline_blocks_registry_sources_without_invoking_wkg` | `--offline` 下 `search` / `info` / 依赖索引的 `add` 只读缓存；无缓存 → `plugin.index_unreachable`（5）；`--registry` / OCI ref / `--source <ref>` → `plugin.source_unreachable`（5）+「已开启 `--offline`」，**不调 `wkg`** |

**「不出网」怎么证**（用例里的两条独立证据）：自起的 127.0.0.1 索引 server **请求计数 0**；假 `wkg`（`CORDIS_WKG` 指到 `tests/support/bin/wkg`）的 **trace 文件为空**（一次调用都没发生）。registry 的对照组（去掉 `--offline`）会真的抓到索引 / 真的调 `wkg oci pull`——证明「计数 0」不是被别的原因挡住的。

**数据层用例**（`crates/cordis-plugin-store/tests/vendor.rs`，8 条，M5-U15）：`vendor.lock` 四字段解析、空表口径、整份 / 条目形态错、`file` 越界（`../` / 绝对路径 / 子目录 / 反斜杠）、整文件摘要校验（对 / 改一个字节 / 缺文件）、`load_vendor_lock` 缺文件。

**不在本节**：`doctor` 对 `vendor.lock` 与 `vendor/` 的一致性检查（D13，5.11）；`pack` / `publish`（5.10）；registry 与 `wkg` 适配器（5.7 / 5.8）；索引与 `search` / `info` / `index`（5.9）；签名 / 验签本期不做；`--offline` 不做网络代理、不做包缓存（方案 §7 明确不做）。
## 6. 设计边界与未决问题

1. **标准缺口**：Wasm 生态只有分发标准（OCI artifact），没有标准安装语义（lockfile/权限/升级策略）；`rscordis plugin add` 需要自建 npm-like 层。
2. **接口演进**：WIT world 需采用版本号 + 兼容窗口；新增宿主能力要发新版 WIT，旧插件按旧 world 继续运行。
3. **资源语义**：宿主对象以 resource 暴露；需定义对象生命周期、引用语义与错误映射（详见 M4）。
4. **跨重启状态**：插件持久化状态归属（插件目录 / 宿主 stateDir）需在 manifest 中声明。
5. **依赖解析**：manifest 可声明插件依赖；服务依赖仍由运行时 `inject` 解决，二者不要混淆。
6. **多宿主语言**：wasm component 与宿主语言解耦；Rust 宿主直接用 wasmtime 原生，Go 宿主需评估 wasmtime-go（CGo）或自定义 core-wasm ABI（wazero 目前无 Component Model）。
