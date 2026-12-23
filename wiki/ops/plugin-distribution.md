# 运维页：插件构建 - 发布 - 安装

> 2026-12-23 状态同步（D19）：插件分发与市场链路已升为里程碑 **M5**（此前为「可选 B / 后置」）；本页是 M5 的前置设计摘要，命令面与方案细节以 M5 技术方案为准（CLI 名 `rscordis` 由负责人 2026-12-23 定）。

[宿主与 CLI 验证步骤](../../docs/plugin-host.md) 记录了候选实现的本地用法与验收边界。

## 构建

- 契约：WIT；插件 crate `crate-type = ["cdylib"]` + `wit-bindgen`。
- `cargo build --target wasm32-wasip2 --release` → 单个跨平台 `.wasm` component。
- `.cwasm` 只是 wasmtime 本机预编译缓存，不是发布产物。

## 发布

- OCI Artifact：`wkg oci push ghcr.io/<owner>/<pkg>:<ver> plugin.wasm`（`docs/plugin-distribution.md#wkg oci push`）。
- 其他：npm/GHP 包（`.wasm` + manifest）、GitHub Releases + 自建索引。
- 生态：旧 Warg 参考实现停止活跃开发，方向为 OCI + `wasm-pkg-tools`（`wkg`）。

## 安装（插件管理 CLI `rscordis`）

`rscordis plugin add pricing@0.1.0`：解析 → 拉取 → 校验（sha256/签名/exports/imports/api 范围）→ 落盘 `~/.cordis/plugins/...` → `cordis.lock` → 权限授权 `grants.json` → profile entry。
- 安装阶段不执行插件代码。
- 命令：`plugin add / remove / upgrade / list / enable / disable / doctor`。
- 升级版本并存目录，校验后切换；失败回滚；新增权限重新授权。
- `wkg get` 不等于安装插件；`cargo install` 不适用（`docs/plugin-distribution.md#plugin add`）。

## 未决

- 市场 ≠ 存储：Market 做发现/元数据/审查；Registry 存不可变 `.wasm`。
- Kill criteria：若市场 / 第三方分发不是实际需求 → 只保留本地文件安装，停止建设索引与治理层（`docs/roadmap.md#M5`；原「M4/M5 可裁剪」按 2026-12-23 的 D19 改准为 M5）。
