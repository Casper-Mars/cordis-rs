# 模块页：插件分发数据层与 CLI（M5 / `cordis-plugin-store` + `rscordis`）

## 一句话

M5 的插件分发**只有两份实现**：数据层 `crates/cordis-plugin-store`（home 布局 / `cordis.lock` / `plugins.yaml` / `cordis.manifest` 段与载荷摘要 / 结构检查 / 索引数据面）与 CLI + 宿主 `crates/rscordis`（命令面、`wkg` 适配器、来源解析、生命周期、宿主接线、发布侧）。**状态：M5 已完成（2026-12-24）** —— **T1–T10 十张卡全部合入项目分支 `feature/cordis-rs-4`**（末张 = T9 vendored 来源，PR 76，merge `1e9e344`）。

## 改哪儿

| 要做的事 | 改哪儿 |
| --- | --- |
| home 路径与布局（`--home` > `CORDIS_HOME` > `$HOME/.cordis`） | `crates/cordis-plugin-store/src/home.rs`（`Home` / `version_dir` / `ensure_dirs`） |
| `cordis.lock` 读写与校验 | `crates/cordis-plugin-store/src/lock.rs`（`Lock` / `LockedPlugin` / `InstalledVersion` / `Source` / `SourceKind` / `LOCK_VERSION`） |
| 托管 entry 树 `plugins.yaml`（写回只改 `disabled`） | `crates/cordis-plugin-store/src/entries.rs`（`Entries` / `row_key` / `MANAGED_ENTRIES_FILE`） |
| 包格式：`cordis.manifest` 段的读 / 写、载荷摘要、尺寸上限 | `crates/cordis-plugin-store/src/package.rs`（`Package` / `embed_manifest` / `sha256_digest` / `SECTION_NAME`） |
| 结构检查（只报不改） | `crates/cordis-plugin-store/src/check.rs`（`check_structure` / `Finding` / `Severity`） |
| 索引数据面（`index.json` v1 容错解析、`index-sources.yaml`、缓存） | `crates/cordis-plugin-store/src/index.rs` |
| 原子写（临时文件 → `fsync` → `rename`） | `crates/cordis-plugin-store/src/storage.rs`（`write_atomic`）——**每一处落盘都走它**，不就地改 |
| 命令面（§7.1 的 15 行）与分发表 | `crates/rscordis/src/cli.rs`（参数表）、`crates/rscordis/src/commands.rs`（`COMMAND_TABLE` + `dispatch`，**只追加、不重排**） |
| 错误码与退出码（§7.3） | `crates/rscordis/src/error.rs`（`plugin.*` 不进 `cordis_core::ErrorCode`）；`--json` 外壳在 `crates/rscordis/src/output.rs` |
| `wkg` 适配器与转译表 | `crates/rscordis/src/tools/{mod.rs,wkg.rs}`（`Transport` / `WkgTransport` / `ToolLocator` / 版本线 `SUPPORTED_VERSION_LINE`） |
| `<spec>` 的来源解析顺序（§7.1 的 1–10 行）与 `host.yaml` | `crates/rscordis/src/resolve.rs`（`HostSettings` / `resolve_source`） |
| 生命周期命令（`add` / `remove` / `enable` / `disable` / `list` / `upgrade` / `--rollback`） | `crates/rscordis/src/lifecycle/`（`add.rs` 的十二步是正文） |
| 探针（启用闸门） | `crates/rscordis/src/probe.rs`（复用 `host::build_wasm_stack`，不另写一套宿主接线） |
| 宿主接线（无子命令起宿主）与按名解析 | `crates/rscordis/src/host/mod.rs`、`crates/rscordis/src/host/store_resolver.rs`（`StoreResolver`） |
| 索引与检索（`search` / `info` / `index add\|remove\|list`） | `crates/rscordis/src/index_cli.rs`、`index.rs`、`index_fetch.rs` |
| 发布侧（`pack` / `publish`） | `crates/rscordis/src/publish.rs`（`run_pack` / `run_publish` / `manifest_with_digest`） |
| 用例 | `crates/cordis-plugin-store/tests/`（home / lock / entries / package / check / index / vendor，7 个文件 68 条）；`crates/rscordis/tests/`（cli / error_codes / doctor / host\* / local_install / registry_install / verify / upgrade / resolve / tool\* / index_search / offline / pack_publish / e2e_ghcr，17 个文件）；计数与落点表见 `docs/test-baseline.md` §4.21 |
| 判据 / 门禁 | `scripts/check-deps.sh`（store 的依赖树不得出现 tokio / wasmtime / HTTP / 子进程）、`bash scripts/lint-wiki.sh`；真 GHCR 端到端 = `CORDIS_E2E_GHCR=1 cargo test -p rscordis --test e2e_ghcr -- --ignored` |

## home 布局（`docs/plugin-distribution.md#5.2 宿主 home 布局与 cordis.lock`）

| 路径 | 谁写 | 说明 |
| --- | --- | --- |
| `<home>/cordis.yaml` | 使用者 | 用户 entry 树；**CLI 只读**，`Home` 只给路径、不提供写入口 |
| `<home>/plugins.yaml` | `rscordis` | 托管 entry 树（一行一插件 `{id, name, disabled}`，`id` 用插件名） |
| `<home>/cordis.lock` | `rscordis` | 安装记录（`lock_version: 1`）；整文件原子重写、键序固定 |
| `<home>/plugins/<name>/<version>/` | `rscordis` | 安装目录：`manifest.yaml` + 清单 `entry:` 指的组件（**只两个文件**） |
| `<home>/vendor/` + `vendor.lock` | 分发者 | vendored 来源（T9，**已合入**）：`add --vendor` 从这里取包，锁里记 `source.kind=vendor` |
| `<home>/index-sources.yaml`、`cache/indexes/<id>.json` | `rscordis` | 索引源与索引缓存 |
| `<home>/host.yaml` | 使用者 | 宿主设置（`registry.default` / `ref_template` / `wasm` 限额），可选 |
| `<home>/.lock`、`<home>/.tmp/<op>/` | `rscordis` | 写命令的排他锁（拿不到 → `plugin.state_conflict`，退出 7）与暂存（退出即删） |

不变量：可变状态只在 home 下；宿主 = 一个 home（两个 `--home` 之间不共享任何文件）；`cordis.yaml` 永不被 CLI 改写；写命令顺手建缺失目录（`Home::ensure_dirs`）。

## 锁字段（`cordis.lock`，`lock_version: 1`）

```yaml
lock_version: 1
plugins:
  - name: helloworld
    active: 0.1.0            # 当前服务中的版本（可空）
    previous: 0.0.9          # 回滚目标（可空）
    installed:
      - version: 0.1.0
        source:
          kind: registry     # local / vendor / registry
          ref: ghcr.io/casper-mars/helloworld:0.1.0
        digest: sha256:<64 hex>            # 载荷摘要（不是 artifact digest）
        manifest_sha256: sha256:<64 hex>   # 落盘那份 manifest.yaml 的摘要
        api: ">=0.1.0 <0.2.0"              # 清单 api 原文
        capabilities: [log, effect]
        installed_at: 2026-12-24T10:00:00Z # RFC 3339 UTC
    last_failure:            # 探针失败或启用失败时才有
      version: 0.2.0
      code: wasm.trap
      at: 2026-12-24T10:00:00Z
```

- `active` / `previous` 必须指向 `installed` 内的版本（指针约束 = `plugin.lock_broken`，退出 7）；数组按 `name` / `version` 升序；
- 未知顶层键 / 版本不支持 / 指针悬空 → `plugin.lock_broken`（退出 7）；空文件 / 缺文件 = 空表；
- 同 `name@version` 已装且摘要不同 → `plugin.digest_conflict`（退出 7）；摘要相同 → 幂等（退出 0，不落盘）。

## 解析器链（方案 §5.4：`docs/tech/m5-plugin-distribution-design-v1.2.md#5.4 解析器链与`）

```text
loader 的 name
   ├─ cordis:group / cordis:include     → loader 内置（不变）
   └─ 宿主解析器（自外向内）
        ├─ ① StoreResolver：裸名 + lock 有 → active → <home>/plugins/<name>/<active>/ → WasmResolver::load
        ├─ ② StaticResolver：原生注册名（rscordis 只注册 timer）
        └─ ③ WasmResolver：路径形态（M4 行为，手工装法不变）
```

- `StoreResolver`（`crates/rscordis/src/host/store_resolver.rs`）实现 `cordis_loader::resolve::PluginResolver`，**不新增 loader trait**；托管名优先于原生名，所以安装时校验**保留名**（`group` / `include` / `timer` / `logger-console` / `hmr` 与任何 `cordis:` 前缀 → `plugin.name_reserved`，退出 4）；
- **解析器每进程读一次锁**（启动时），不在每次 resolve 时读盘；
- 裸名不在 lock → 原样 `ModuleNotFound`；在 lock 但目录 / 组件缺 → `plugin.store_missing`；锁解析不了 → `plugin.lock_broken`；三种都由 loader 按 entry 报（坏 entry 不拖垮宿主）。

## `cordis.manifest` 段与载荷摘要（`docs/plugin-distribution.md#5.6 包格式与载荷摘要`）

- **分布形态只有一件**：一个 wasm component + 一个自定义段 `cordis.manifest`（payload = `manifest.yaml` 的 UTF-8 字节，原样）；**落盘形态仍是两件**（`manifest.yaml` + 组件）。
- **写**（`embed_manifest`）：清单先算好 `digest`，再用 `wasm-encoder` 在组件**末尾纯追加**一个 custom section——前面字节一个不动（`pack` 靠这条保证「两次字节一致」）。
- **读**（`Package::read`）：`wasmparser` 遍历段，找名字按字节等于 `SECTION_NAME` 的 custom section，**恰好一个**（没有 / 多个 → `plugin.package_invalid`，退出 4）；只认组件顶层。
- **载荷摘要** = 去掉 `cordis.manifest` 段后其余字节的 sha256；目录形态（没有段）等价于整个组件的 sha256。发布时先算后嵌、安装时先剥再算，**两边同值**；任何重编码（优化 / 去调试信息）都会让摘要变 → 安装 / `doctor` 报 `plugin.digest_mismatch`。
- **上限**：组件 ≤ 128 MiB、清单 ≤ 64 KiB；清单不是合法 UTF-8 也拒（都归 `plugin.package_invalid`）。
- `pack` 的清单 `digest`：缺 → 写进**包内**清单（源目录 `manifest.yaml` 不改）；有但不等 → `plugin.digest_mismatch`（4）。`publish` 输出的 `digest` 是 **artifact digest**（`wkg oci push` 打的那行），与载荷摘要**不是一回事**（`payload_digest`）。

## doctor 检查表（`cordis-plugin-store` 的那半 + `doctor` 命令（T6，已合入））

数据层只做「文件与锁对不上」这一层（`check_structure`，只报不改、不改任何文件）：

| # | 检查 | 码 | 级别 |
| --- | --- | --- | --- |
| D1 / D7 | `cordis.lock` 能解析、版本支持、数组合法、`active` / `previous` 指向 `installed` 内 | `plugin.lock_broken` | 错误 |
| D2 | 每个 `installed` 版本都有目录，且 `manifest.yaml` 与 `entry` 组件都在 | `plugin.store_missing` | 错误 |
| D3 | `sha256(载荷) == lock.digest` | `plugin.digest_mismatch` | 错误 |
| D4 | `sha256(manifest.yaml) == lock.manifest_sha256` | `plugin.manifest_mismatch` | 错误 |
| D8 | `plugins.yaml` 能解析、同名不重复、`id` 不冲突；每行 `name` 是已装且有 active 的插件 | `plugin.entries_broken` / `plugin.entry_broken` | 错误 |
| D10 | `plugins/` 下有锁里没有的版本目录 | `plugin.store_orphan` | 警告 |

编译 / api / 接口 / 能力那半在 M4 的加载前校验（`wasm.*`）；`doctor` 的 D5 / D6 / D9 / D11 / D12 / D13 / D14 / D15 / D16（逐个编译、索引、vendor、工具、`host.yaml` 等）在 `crates/rscordis/src/doctor.rs`（T6，已合入；D13 的 vendor 规则与 `add --vendor` 共用同一份实现）。输出顺序约定写在 `check.rs` 模块头（`doctor` 按它走）。

## 别碰哪儿

1. **数据层只有一份实现**：home / 锁 / 条目 / 包段 / 摘要 / 结构检查 / 索引数据面都在 `cordis-plugin-store`；`rscordis` 只消费。要新增读写就回 store 加，不在 CLI 层另开一份。
2. **依赖方向只向下**：store 只到 `cordis-loader` 与摘要 / wasm 段读写库；**不得**出现 tokio / wasmtime / HTTP 客户端 / 子进程（`scripts/check-deps.sh` 断言）。文件系统只用 `std::fs`。
3. **`cordis-core` / `cordis-loader` / `cordis-runtime` / `cordis-wasm` / 五个插件包的语义不动**：M5 只消费它们的公开面，不给他们加接口。
4. **`COMMAND_TABLE` 只追加、不重排**（`crates/rscordis/src/commands.rs`）：用例按它逐条走一遍；改表要连同用例一起改。
5. **`--json` 外壳（schema 1）字段只增不删**：`schema` / `command` / `ok` / `data` / `findings` / `errors`；机器面只走 stdout，日志与确认提示走 stderr。
6. **落盘一律 `write_atomic`**：同目录临时文件 → `fsync` → `rename`，不就地改（`cordis.lock` / `plugins.yaml` / `index-sources.yaml` / `pack` 的产物都一样）。
7. **凭证不进仓库**：`wkg` 自己读它的配置（docker config / `wkg config`）；`rscordis` 不读、不存、不打印任何凭据，错误消息也不带。
8. **`wkg` 版本线是 `0.16.x`**（`SUPPORTED_VERSION_LINE`）：M5 方案 §9.1 写的「1.x」是原文，按那一条的「实施时写实际版本 + 验收前对齐」改到实测线 `wkg 0.16.3`；判定看 `major` 与 `minor`，不要改回只看 `major`（0.x 线的「线」在次版本上）。
9. **索引不参与安全判定**：索引条目的 `digest` 只做预检，权威是**包内清单**（`plugin.digest_mismatch` 的合并消息写明「索引声明 X，包内清单 Y」）。
10. **`publish` 不替发布者登记索引**：只打印 `index_entry`；没有 `--sign`（签名本期不做）。

## 为什么

- **为什么摘要定在「载荷」上**：清单要写摘要、清单又在组件里，直接写「组件自己的摘要」是自指。定在「去掉清单段后的字节」上，既保留「清单自带摘要」，又能让发布侧与安装侧算出同一个值——因为写的时候是**纯追加**。
- **为什么 `pack` 的 embed 是最后一步**：摘要定在载荷上，嵌入之前算、嵌入之后不再改字节；任何后续重编码都会让摘要对不上。
- **为什么 `publish` 要单独打印 `index_entry` 而不上传**：索引是**发布者自己的**静态 JSON（`index.json` v1），托管在发布者那边；`rscordis` 只负责「推组件 + 给出条目」，索引源由使用者 `index add`，谁也不替谁背书。
- **为什么宿主零改动就能按名装插件**：`StoreResolver` 是在最外层加的一段解析，M4 的 `WasmResolver` 与 `WasmPluginFactory` 一行没改；手工装法（`cordis.yaml` 里写路径 entry）照旧有效。
- **为什么探针要用落盘后的目录**：与宿主将来要读的是同一份字节；探针失败 → 版本已入锁但 `active` 不设、entry 不启用（退出 6），升级时旧版继续服务。
- **为什么 `--offline` 下 registry 来源立刻失败**：离线是使用者的明确意图，静默回退到网络比失败更糟；消息里给离线入口（本地单文件 / vendored）。
