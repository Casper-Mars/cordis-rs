# 04 · 插件格式、构建 - 发布 - 安装

> 详情：[../plugin-distribution.md](../plugin-distribution.md)

## 结论

若插件框架价值 = 容易安装/形成市场，动态插件统一采用 **WebAssembly Component**：

- **契约**：WIT（world / interface / resource）
- **产物**：单个跨平台 `.wasm` + manifest
- **加载**：Rust 宿主 wasmtime 运行时 `Component::from_file`（非 `dlopen`）
- **发布**：OCI Registry（`wkg`）或 npm / GitHub Packages
- **安装**：宿主 CLI `cordis plugin add` 拉取 → 校验 → 落盘 → lockfile → 权限授权

核心：用户无需 Rust/Go 工具链、无需重编宿主；一个平台无关文件即可运行。

## 构建

```bash
rustup target add wasm32-wasip2
cargo build --target wasm32-wasip2 --release
# → target/wasm32-wasip2/release/xxx.wasm
```

- Rust 1.82+ 原生支持 `wasm32-wasip2`（tier 2）；`cargo-component` 正逐渐废弃。
- 插件 crate：`crate-type = ["cdylib"]` + `wit-bindgen`，实现生成的 `Guest` trait。
- 产物是 **Component**（自描述 WIT 类型 + 内嵌 core module + canonical ABI 适配器），不是 core module / ELF / 原生动态库。
- `.cwasm` 只是 wasmtime 本机预编译缓存，与引擎版本/CPU 绑定，**不是发布产物**。

## 加载（宿主侧）

```rust
let component = Component::from_file(&engine, "plugin.wasm")?;   // 动态加载点
let mut linker = Linker::new(&engine);
Plugin::add_to_linker(&mut linker, |s| s)?;                      // 注入 host imports
let mut store = Store::new(&engine, HostState { ... });          // 每实例隔离 + 限额
let instance = Plugin::instantiate_async(&mut store, &component, &linker).await?;
```

- 「动态」= 运行时加载实现；**WIT 契约编译期编进宿主**，新接口需同步升级。
- 对象能力用 `resource` 句柄；权限在宿主（`Linker` 只暴露 manifest 授权的 imports；WASI 按 Store 配）。
- 卸载 = drop Store/Instance；热换 = 加载新 component 新建实例。
- 缺失 import / API 版本不兼容在实例化前失败。

## 发布

- 推荐 OCI Artifact：
  ```bash
  wkg oci push ghcr.io/<owner>/<pkg>:<ver> plugin.wasm
  wkg oci pull  ghcr.io/<owner>/<pkg>:<ver> -o plugin.wasm
  ```
- 兼容 GHCR / Harbor / Zot 等支持 OCI Artifact 的 registry；复用 digest、cosign 签名、权限。
- 其他：npm/GHP 包（`.wasm` + manifest）、GitHub Releases + 自维护索引。
- 生态：旧 Warg 参考注册表停止活跃开发，方向收敛到 OCI + `wasm-pkg-tools`（`wkg`）。

## 安装（宿主 CLI 职责）

`cordis plugin add pricing@0.1.0`：

1. 解析：market 查版本 → OCI ref
2. 拉取：`pricing.wasm` + manifest
3. 校验：sha256 + 签名 + 组件 exports/imports + `manifest.api` 兼容范围
4. 落盘：`~/.cordis/plugins/pricing/0.1.0/{plugin.wasm, manifest.yaml}`
5. 登记：`cordis.lock`（version / source / digest / api / capabilities）
6. 启用：profile entry；敏感权限（net/fs）用户授权 → `grants.json`

- 安装阶段不执行插件代码（可选预编译 `.cwasm` 缓存）。
- 命令：`plugin add / remove / upgrade / list / enable / disable / doctor`。
- 升级：新版本并存目录 → 校验 → 切指针/热换；失败回滚旧版本；新增权限需重新授权。
- `wkg get` 只是拉取组件/WIT，不是安装插件；`cargo install` 不适用。

## 移动端注意

- iOS 不允许 JIT：Wasm 插件需解释执行（Wasmtime Pulley / wasmi 等需验证）；这对插件市场是加分项（iOS 上原生动态代码加载不允许）。

## 未决 / 边界

- 市场 ≠ 存储：Market 负责发现/元数据/权限审查；Registry 存不可变 `.wasm`。
- 标准缺口：Wasm 生态只有分发标准，无标准安装协议；`cordis plugin add` 需自建 npm-like 层。
- manifest 建议字段：`name/version/runtime/api/entry/capabilities/config_schema/digest/signature`。
