# 插件格式与分发：构建、安装与升级

本文记录 [M5](roadmap.md) 的候选实现与本地验证方式。与 [Issue #6](https://github.com/Casper-Mars/cordis-rs/issues/6) 的差异包括直接访问 OCI、内置 Ed25519 验签和显式授权账本。当前实现未接入 wkg/cosign，未验证带认证的私有仓库，也未发布 GHCR 示例。

## 1. 构建与入口

插件使用上游 M4 的 WIT/guest SDK，产物是跨平台 WebAssembly Component，不是 core module、原生动态库或 Wasmtime 缓存。可用 `cargo build --target wasm32-wasip2 --release` 构建 guest；安装既有产物不需要 Rust 工具链。宿主通过上游 Wasmtime 接入（`Component::from_file` 是其加载概念），不是另建运行时。

主命令为 `rscordis`，`cordis` 是兼容别名。源码工作区内可用 `cargo run -p cordis-plugin-host --` 启动主命令。示例使用调用方指定的 `--store ./plugin-store`；全局选项放在 `plugin` 前（`--index` 也可随子命令）。

## 2. 包格式

### 2.1 manifest 建议字段

现行运行时 `manifest.yaml` 是严格九字段，未知字段、旧版 `provides/requires` 不接收：

```yaml
manifest: 1
name: demo
version: 1.0.0
runtime: wasm-component
api: ">=0.1.0 <0.2.0"
entry: plugin.wasm
subscribe: []
emit: []
capabilities: [log]
```

同目录必须有 `cordis-package.yaml`：`name`、`version` 与运行时清单相同，`digest` 是实际 Wasm 的 `sha256:<64 hex>`；可选 `config_schema`、`signature` 也在这里。插件版本、清单 API 范围、宿主实际插件 API（默认 `0.1.0`）分别独立。OCI 包把运行时清单、侧车和 Wasm 放在三个 layer 中。

## 3. OCI 与市场

`oci://` 默认 HTTPS；`--registry-ca <PEM>` 指定隔离环境的 CA。明文 `oci+http://` 和本地包 `plugin push` 都只面向本地或隔离 registry。当前没有 registry 凭证 / Bearer challenge 工作流；不要把回环 HTTPS 验收当成 GHCR 或私有认证 registry 支持。

`wkg oci push` 和 cosign 属于 M5 要求，当前实现尚未接入。市场在本分支只是 schema v1 本地 JSON 文件，可以搜索、查看和选版本；仓库存储和市场索引彼此独立。索引中的名称、选定版本和产物摘要必须与实际拉取的包一致；索引不提供信任根。

## 4. 命令与行为

### 4.1 安装流程

```sh
rscordis --store ./plugin-store plugin add ./package-dir
rscordis --store ./plugin-store --trust-root ./trusted-keys.json --registry-ca ./registry-ca.pem plugin add oci://localhost:5443/demo/plugin:1.0.0
rscordis --store ./plugin-store --trust-root ./trusted-keys.json --registry-ca ./registry-ca.pem plugin add demo@1.0.0 --index ./index.json
rscordis --store ./plugin-store --trust-root ./trusted-keys.json --registry-ca ./registry-ca.pem plugin upgrade demo@1.1.0 --index ./index.json
rscordis --store ./plugin-store --trust-root ./trusted-keys.json --registry-ca ./registry-ca.pem plugin upgrade demo --from oci://localhost:5443/demo/plugin:1.1.0
rscordis --store ./plugin-store --trust-root ./trusted-keys.json plugin rollback demo
```

- 本地目录或直接 OCI 的 `plugin add` 只安装，不启用、不执行。索引 `add` 额外尝试启动；缺授权时保留已装包、返回 `plugin.grant_required`，先 `plugin grant demo log`（按实际请求）再 `plugin enable demo`，无需重装。`upgrade` 也可用 `--from <本地包目录>`。
- `enabled` 是持久化意图；`active` 是本次宿主会话中核实的实例状态。CLI 一次性操作结束会关停会话，不启动常驻服务。`status` 检查已启用项时可在当前会话启动它们，不能据此断言另一个进程仍在运行。
- OCI 安装、升级、验证默认要求签名。将可信公钥文件作为 `--trust-root <FILE>` 明确传入；以后重新激活、升级、回滚或 doctor 已验签的包也传入该文件。宿主验证已装的清单、侧车及产物，不把 lock 中的验签标志当作本次重验。
- `--require-signature` 可要求本地运行时拒绝无签名包；`--allow-unsigned` 仅为显式测试选项，不让坏签名或未知公钥通过，也不能降级已验签的包。`plugin verify <OCI_REF>` 只查包，不写 store，核对包摘要、组件结构和宿主 API。

### 4.2 本地布局与 lockfile

`<store>/<name>/<version>/{manifest.yaml,cordis-package.yaml,*.wasm}` 保存包；`<store>/cordis.lock` 持久化当前版本、上一版本及启用意图；`<store>/grants.json` 保存明确授权/拒绝。store 按单写者使用，不承诺跨进程加锁。

### 4.3 升级与回滚

本地、直接 OCI、索引升级走同一宿主事务：先准备目标包、核对字节与授权，准备虚拟文件；运行中实例经上游执行热换，并核对实际实例；目标被接受后才发布锁文件。失败不提交本次版本变更，恢复之前的虚拟文件快照，并报告账本里的真实活实例或恢复失败，而不是生成假的 active。显式回滚也重新检查目标版本及其授权。

### 4.4 权限模型

运行时只支持 `log/timer/effect/event`。清单能力是请求；`plugin grant`、`deny`、`revoke` 和 `grants` 管理授权账本。未知、未授权或明确拒绝的能力默认拒绝；`net/fs` 不是本分支可授的运行时能力。升级新增能力需要显式授权，卸载会清理本插件授权记录。

## 5. 复验

在仓库根目录运行以下命令。若要覆盖本地 HTTPS 往返，请先启动仅监听回环地址的临时 OCI Registry，并把 `CORDIS_TEST_REGISTRY_TLS` 设为其 HTTPS 地址，`CORDIS_TEST_CA` 设为对应的测试 CA 证书路径。测试会向该实例写入临时插件，请勿指定生产仓库。

```sh
cargo test --locked -p cordis-plugin-manager -p cordis-plugin-distribution -p cordis-plugin-host --no-fail-fast -- --nocapture
bash scripts/check-deps.sh
bash scripts/check-ac09-kernel-zero-specialization.sh
```

若未设置 HTTPS 测试环境变量，部分用例会提前返回。验收时请检查输出中的 `skip:`，并单独记录实际运行的网络测试。
