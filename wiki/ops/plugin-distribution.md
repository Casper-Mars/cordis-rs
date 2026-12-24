# 运维页：插件构建 - 发布 - 安装

> 2026-12-24 状态同步（roadmap v0.14；**M5 已完成（2026-12-24）**）：已合入项目分支 `feature/cordis-rs-4` 的卡 = **T1–T10 十张卡全部**（T1 数据层 / T2 命令面与 `wkg` 适配器 / T3 宿主接线 / T4 本地生命周期 / T5 升级与回滚 / T6 `doctor` / T7 registry 来源 / T8 索引与检索 / T9 vendored（`vendor.lock` + `--vendor` / `--offline`）/ T10 发布侧 `pack` / `publish` + 真推 GHCR 并在干净 home 上装一遍）；末张 = T9（PR 76，merge `1e9e344`）—— 本页的 `--vendor` / `--offline` 与 `doctor` 都是**现行**能力。本页按**现行落地**写（命令面、包格式、发布侧）；模块细节见 `wiki/modules/plugin-store.md`，设计与验收口径以 `docs/plugin-distribution.md` 与 `docs/tech/m5-plugin-distribution-design-v1.2.md` 为准。
> 2026-12-24 状态同步（roadmap v0.13，**已被上一条 v0.14 取代**；当时记的是 M5 尚未收口：已合入 T1 / T2 / T3 / T4 / T5 / T7 / T8 / T10，T6 `doctor` 与 T9 vendored 当时还在路上、现均已在项目分支上，见上一条）。
> 2026-12-23 状态同步（D19）：插件分发与市场链路已升为里程碑 **M5**（此前为「可选 B / 后置」）；CLI 名 `rscordis` 由负责人 2026-12-23 定。

## 构建

- 契约：WIT（`cordis:plugin@0.1.0`，`crates/cordis-wasm/wit/cordis-plugin.wit`）；guest 用 `cordis-plugin-sdk`。
- `cargo build --release --target wasm32-wasip2` → 单个跨平台 `.wasm` component（`scripts/build-guest-fixtures.sh` 落成 19 份夹具）。
- `.cwasm` 只是 wasmtime 本机预编译缓存，不是发布产物（本期不做，U-M5-04）。
- 清单（`manifest.yaml`）：`manifest` / `name` / `version` / `runtime` / `api` / `entry` / `subscribe` / `emit` / `capabilities`，M5 补两个**可选**字段 `digest`（载荷摘要）与 `config_schema`（只解析与展示，不接装载期校验）。

## 发布（`pack` / `publish`；部署说明见 `docs/plugin-distribution.md#5.10 发布侧`）

```bash
rscordis --home <home> plugin pack <dir> -o <name>-<version>.wasm          # 嵌清单段 + 载荷摘要 + 静态校验
rscordis --home <home> plugin publish <dir|file> --ref ghcr.io/<owner>/<pkg>:<ver>   # wkg oci push + 打印索引条目
```

- `pack`：读 `<dir>/manifest.yaml` + `entry` 组件（与目录安装同一读取规则）→ 算**载荷摘要**（目录形态 = `sha256(组件)`）→ 清单缺 `digest` 就写进**包内**清单（源目录 `manifest.yaml` 不改；有但与载荷不符 → `plugin.digest_mismatch`，退出 4）→ `WasmResolver::load` 静态校验 → 用 `wasm-encoder` 在组件**末尾纯追加** `cordis.manifest` 段 → 写单个 `.wasm`。**两次 pack 逐字节一致**。
- `publish`：目录先 `pack` 到临时文件（单文件直接用）→ `wkg oci push <ref> <file>` → 打印 `ref` / **载荷摘要**（`payload_digest`）/ **工具报的 manifest digest**（`digest`，是 **artifact digest**，别和载荷摘要混了）/ 可直接贴进索引的 `index_entry`。
- **索引登记是发布者的事**：`publish` 只打印条目，不上传 / 不改写任何 `index.json`。
- **没有 `--sign`**（签名本期不做，U-M5-02 / U-M5-08）。
- 手工 `wkg oci push` 仍可用，但要自己先嵌清单段（`docs/plugin-distribution.md#wkg oci push`），否则安装时判 `plugin.package_invalid`。
- 其他渠道（npm / GitHub Packages、Releases + 自建索引）照旧可用；旧 Warg 已停，方向是 OCI + `wasm-pkg-tools`（`wkg`）。

### `wkg` 版本线

支持的线 = **0.16.x**（实测 `wkg 0.16.3`）：`SUPPORTED_VERSION_LINE = "0.16.x"`、判定看 `major = 0` 且 `minor = 16`。不在线上 → `plugin.tool_version`（退出 5，消息带实际版本 + 期望线）；工具缺失 → `plugin.tool_missing`（5）。`CORDIS_WKG` 可指定绝对路径，否则在 `PATH` 上找。M5 方案 §9.1 原文写「1.x 线」并允许实施时按实际版本对齐——这条对齐按那一句做，方案口径留 CTO 在下一版改。**本仓库不下载、不捆绑 `wkg`**（U-M5-07：使用者自装）。

### 凭据

`wkg` 自己读它的配置（`wkg config` / docker config）；`rscordis` **不读、不存、不打印**任何凭据。真实 GHCR 端到端 = `crates/rscordis/tests/e2e_ghcr.rs`（标了 ignore 属性，需 `CORDIS_E2E_GHCR=1`），验收 2 由它证。

## 安装（插件管理 CLI `rscordis`）

```bash
rscordis --home <home> plugin add <spec> [--source <ref|path>] [--registry <host>] [--vendor] [--yes] [--no-probe]
```

- `<spec>` 的解析顺序（§7.1 的 1–10 行）：本地路径 → `file:<path>` → `--vendor`（vendored 来源，T9，**已合入**：读 `<home>/vendor/` + `vendor.lock`，整文件摘要不符 → 退出 8）→ `--source <ref|path>` → OCI ref 形态 → `<name>@<ver>` + 索引命中 → `<name>@<ver>` + `--registry` / `host.yaml` 默认 registry → `<name>` + 索引取最新稳定 → 否则 `plugin.version_required` / `plugin.source_unresolved`（退出 2）。
- 十二步：解析来源 → 取 `<home>/.lock` 排他锁 + 暂存 → 取包（目录读两件 / 单文件抽 `cordis.manifest` 段 / registry 走 `wkg oci pull`）→ 摘要校验 → 尺寸与字段校验 → **静态校验**（`WasmResolver::load`：编译 + api / 接口 / 能力）→ 幂等 → **确认**（`--yes` 跳过；非 TTY 且没 `--yes` → 退出 2、不落盘）→ 提交（目录 rename + 写锁，**提交点 1**）→ **探针**（最小宿主）→ 成功写 `active` + entry 行（**提交点 2**）；失败退出 6、`last_failure` 入锁。
- 落盘：`<home>/plugins/<name>/<version>/` 两个文件（`manifest.yaml` + 组件）；`cordis.lock` 记 `installed[]`（含 `digest`（载荷摘要）/ `manifest_sha256` / `source`）/ `active` / `previous` / `last_failure`；`plugins.yaml` 一行 `{id, name, disabled}`。
- 命令（`COMMAND_TABLE` 15 行，§7.1）：`plugin add / remove / upgrade / list / enable / disable / doctor`（`doctor` = T6，已合入）、`search` / `info` / `index add|remove|list`（T8）、`pack` / `publish`（见上）+ 无子命令起宿主。
- **权限模型**：清单声明即授权——**没有 `grants.json`**（M5 方案 §5.5 改口径）；能力不在清单里 → `wasm.capability_denied`（退出 4）。
- **宿主接线**：`rscordis` 无子命令起宿主，读 `cordis.yaml`（用户树，CLI 只读）与 `plugins.yaml`（托管树）；`StoreResolver` 按名解析已装插件（先 store 后原生名再路径），解析失败只在该 entry 上留 `Failed`、不拖垮宿主；SIGINT / SIGTERM → 关停（`shutdown_timeout(5s)`）→ 退出 0。
- 生效时机：装 / 卸 / 启停都在**下一次宿主启动**生效；`remove` 不查也不杀正在跑的宿主进程。
- 升级版本并存目录，校验后切换 `active` / `previous`，探针失败退出 6 且旧版继续服务；`upgrade --rollback` 切回 `previous`。
- `wkg get` 不等于安装插件；`cargo install` 不适用（`docs/plugin-distribution.md#plugin add`）。

## 未决

- 市场 ≠ 存储：Market 做发现 / 元数据 / 审查；Registry 存不可变 `.wasm`。索引是**静态 JSON v1**，发布者自己托管，`rscordis` 只读（`index add` 登记源、`search` / `info` 检索）。
- Kill criteria：若市场 / 第三方分发不是实际需求 → 只保留本地文件安装，停止建设索引与治理层（`docs/roadmap.md#M5`；原「M4/M5 可裁剪」按 2026-12-23 的 D19 改准为 M5）。
- 未决面（有主有默认，见 `wiki/decisions.md` 的 U-M5 一条）：签名 / 验签何时补（U-M5-02 / U-M5-08）、`.cwasm`（U-M5-04）、`config_schema` 接不接装载期校验（U-M5-05）、默认 registry 命名空间（U-M5-06）、`wkg` 谁装（U-M5-07）。
