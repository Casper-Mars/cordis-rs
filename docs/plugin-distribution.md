# 插件格式与分发：构建 - 发布 - 安装

> 状态：草案 v0.1 · 2026-12-17（**M5 的前置设计**：2026-12-23 起为当前目标，D19；方案待技术方案评审）
> 关联：[technical-design.md](technical-design.md) · [roadmap.md](roadmap.md)

> **M5 的前置设计** · 2026-12-23：本文档描述的是插件分发与市场链路的设计（Wasm 动态插件 + 分发链路），2026-12-23 起属 [roadmap.md](roadmap.md) §7 的**里程碑 M5**（D19；2026-12-17 的「后置 / 可选 B」是当时口径）。方案待 M5 技术方案评审；CLI 命令面细节以 M5 技术方案为准，本页按负责人 2026-12-23 定的名称写成 `rscordis`。

[宿主候选实现与本地验证](plugin-host.md) 列出了当前 CLI 行为及其与 M5 方案的差异。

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

### 5.2 本地布局与 lockfile

```text
~/.cordis/
├── plugins/
│   └── pricing/0.1.0/{plugin.wasm, manifest.yaml}
├── cache/
│   └── wasmtime-43-x86_64/pricing-0.1.0.cwasm   # 可选预编译缓存
├── grants.json
└── cordis.lock
```

```yaml
# cordis.lock
plugins:
  - name: pricing
    version: 0.1.0
    source: oci://ghcr.io/casper-mars/cordis-plugin-pricing:0.1.0
    digest: sha256:9f2c...
    api: ">=0.2 <0.3"
    capabilities: [logger, timer]
```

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

## 6. 设计边界与未决问题

1. **标准缺口**：Wasm 生态只有分发标准（OCI artifact），没有标准安装语义（lockfile/权限/升级策略）；`rscordis plugin add` 需要自建 npm-like 层。
2. **接口演进**：WIT world 需采用版本号 + 兼容窗口；新增宿主能力要发新版 WIT，旧插件按旧 world 继续运行。
3. **资源语义**：宿主对象以 resource 暴露；需定义对象生命周期、引用语义与错误映射（详见 M4）。
4. **跨重启状态**：插件持久化状态归属（插件目录 / 宿主 stateDir）需在 manifest 中声明。
5. **依赖解析**：manifest 可声明插件依赖；服务依赖仍由运行时 `inject` 解决，二者不要混淆。
6. **多宿主语言**：wasm component 与宿主语言解耦；Rust 宿主直接用 wasmtime 原生，Go 宿主需评估 wasmtime-go（CGo）或自定义 core-wasm ABI（wazero 目前无 Component Model）。
