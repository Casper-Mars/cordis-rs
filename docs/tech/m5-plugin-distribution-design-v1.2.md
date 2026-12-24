# M5 技术方案：插件分发与市场链路（rscordis 插件管理）v1.2

- 状态：已评审通过（v1.1，2026-12-24）；v1.2 为落地对齐的文本修订（不改范围 / 不改验收条目 / 不改 `D-M5` 决定）
- 作者：CTO · 日期：2026-12-23（v1.1）· 2026-12-24（v1.2 文本对齐）
- 输入：需求文档 v1.6（2026-12-23）· 决策记录 D19（ADR v1.0）· issue #6 · `docs/plugin-distribution.md` · `docs/roadmap.md` §7 · `AGENTS.md`
- 事实基线：`cordis-rs` `feature/cordis-rs-4` @ `131e29634a55a32f970de9b8e9ee6fc0409ccb12`（2026-12-24；T1–T4 已合入）
- 修订：**v1.2 按 T2 / T3 / T4 结构评审的结论对齐三处口径**——① 探针 entry 的 config：entry 有 `config` 就带上，没有就不写这个键（loader 缺省 = null；显式 `{}` 会让 `config.parse::<()>()` 的插件报 `config.invalid`，与宿主同口径）；② `--json` 的 `errors[]` 形状定为 `{code, message}`（`plugin` / `version` / `path` 等定位字段后续扩展，增字段不改 schema）；③ `list` 人读样例的 STATE 列改用 `enabled`（与 §8.5 / `--json` 的 `state` 枚举一致），SIGNATURE 列按本期恒 `unverified`。**范围、18 条验收（本期 17 条）、退出条件、指标与 `D-M5` 决定一条未改。** v1.1 按需求方 2026-12-23 两条指示改方向——① 签名 / 验签本期不做（后期再加）；② 包搬运改用 `wkg` CLI、包改成单个 wasm component（清单作为组件的 `cordis.manifest` 自定义段，摘要定在"载荷"上）。v1.0（同日）保留作对照；本次改到验收 / 范围口径的条目见 11.5 的变更单。
- 覆盖：需求第 5 章 12 条范围项、第 6 章 18 条验收（**本期 17 条，验收 5 按需求方 2026-12-23 的决定挂起**）、第 2 章 6 条目标；`D-M5-xx` 为实现层决定，不另立 ADR
- 口径：全文不写排期与人日；本页是落库的方案正文，不含任务拆解
- 一页决策简报随方案评审交付（**未入库**）：结论 / 关键取舍 / 需要拍板的 / 最大风险与反转信号

## 0 v1.2 落地对齐记录（2026-12-24 · 实现不动，只把方案写准）

- **来源**：T2 / T3 / T4 结构评审攒下三处方案文本口径与实现不一致（T4 评审实测确认；T1–T4 已合入 `feature/cordis-rs-4` @ `131e296`）。
- **处置**：三处都是**措辞 / 形状 / 样例**，没有一条改范围、18 条验收（本期 17 条）、退出条件、指标或 `D-M5` 决定的方向。
- **验证**：每一条都能在仓库里指到证据（下表「依据」列）。

| # | 位置 | 原文（改前） | 改后 | 依据（仓库证据） |
| --- | --- | --- | --- | --- |
| 1 | `5.6 第 ⑤ 步、`8.1 第 11 步 | `config: <entry 的 config 或 {}>`；「没有就 `{}`」 | entry 有 `config` 就带上；**没有就不写这个键**（loader 缺省 = null）。显式 `{}` 会让 `config.parse::<()>()` 的插件报 `config.invalid`，与宿主同口径 | `crates/rscordis/src/probe.rs` 的步骤注 ⑤ 与 `crate::lifecycle::probe_entry`；T4 评审实测 |
| 2 | 7.2 的 `--json` 外壳 | `errors` 是 `[{code, message, plugin, version, path}]` | `errors` 是 `[{code, message}]`；`plugin` / `version` / `path` 等定位字段后续扩展（增字段不改 schema），现在消息里已含插件名 / 版本 / 路径 | `crates/rscordis/src/output.rs` 的失败外壳 |
| 3 | `7.2 的 `list` 人读样例 | STATE 列写 `active`；SIGNATURE 列有 `verified` | STATE 列按 `8.5 的枚举（`enabled` / `disabled` / `inactive` / `broken`），`last_failure` 以括注显示；SIGNATURE 列本期恒 `unverified` | `crates/rscordis/src/lifecycle/list.rs` 的 `render_table` 与 `SIGNATURE_TEXT` |

## 1 结论

**一句话**：给宿主二进制 `rscordis` 加一层"插件库 + 锁文件 + 工具接线"——装进宿主自己 home 下的 `plugins/<name>/<version>/`，`cordis.lock` 记版本 / 来源 / 摘要 / api / 能力，entry 树里只写插件名，启停是 entry 的 `disabled`，升级靠切换 `active` 指针、切换前用"起一次最小宿主"的探针把关；拉包与推包交给 `wkg`，本仓库只做接线、组件里清单段的读写与失败转译。

**v1.1 的两处改向**（需求方 2026-12-23）：

- **签名与验签本期不做，后期再加。** 由此验收 5 挂起、退出条件 ② 由四类变三类——这是需求口径的变更，**已另开变更单给 PM**（11.5 记交接编号；本方案不自行改需求文档）。
- **包搬运用 `wkg` CLI、包改成单个 wasm component**：清单作为组件的自定义段 `cordis.manifest` 随组件走，摘要定义在"载荷"（去掉该段后其余字节）上，避开"组件包含自己的摘要"的自指。

五句判断（评审先看这五条）：

1. **`rscordis` 就是宿主二进制**（需求方 2026-12-23 定）：`crates/rscordis` 同时是宿主与命令面。不带子命令 = 起宿主（读 entry 树、跑插件）；`rscordis plugin <子命令>` = 管这个宿主自己的插件库。**内核 / loader / wasm 运行时一行语义不改**（D18 内核零特化）。
2. **装的是宿主不是仓库**：`$CORDIS_HOME`（缺省 `~/.cordis`）下是 `plugins/<name>/<version>/`、`cordis.lock`、CLI 独占写的 `plugins.yaml`；用户自己的 `cordis.yaml` 从不由 CLI 改写。多宿主 = 多个 home（验收 17）。
3. **按名引用靠一个解析器，不改 loader**：托管 entry 写 `name: <插件名>`，新加 `StoreResolver` 包在 M4 的 `WasmResolver` 外面；路径形态的 entry 照旧走 M4 路径（手工装法仍可用）。
4. **包是一个 wasm component，清单在组件的自定义段里**：推拉都交给 `wkg`（`wkg oci push` / `wkg oci pull`）；本仓库只读写 `cordis.manifest` 段、算摘要、把 M4 的 `wasm.*` 原码透出，再把工具失败转成 `plugin.*` 码。
5. **摘要仍是"清单 + 重算"**：清单 `digest` = 去掉 `cordis.manifest` 段后其余字节的 sha256；安装期比对、`doctor` 重算重验（PRD 交给本方案定的那一条），宿主启动不重算。

改动面：新增 `crates/rscordis`（二进制 + 库）与 `crates/cordis-plugin-store`（数据层）；清单加 `digest`（语义见上）与 `config_schema` 两个可选字段（格式版本仍是 `1`，`signature` 本期不加）；`scripts/check-deps.sh` 加边界断言。**不碰** `cordis-core` / `cordis-loader` / `cordis-wasm` / `cordis-runtime` 的语义与既有入口。
### 1.1 选项对照（必须给"不做"）

| 选项 | 做法 | 代价 | 结论 |
| --- | --- | --- | --- |
| 维持现状 | 不装：手工放目录 + entry 写路径 | 没有版本 / 来源 / 摘要的记录；升级靠手删；验收 1–18 全无落点 | 否 |
| 最小改动（只做本地安装） | 只留"把目录拷进 store + 写一条 entry"，不做索引 / 升级回滚 | 退出条件 ① 的"一条命令拉取"判不了；需求方要全量 | 否，留作 Kill criteria 第二档（11.3） |
| 包管理器托管（cargo / npm 管插件） | 把插件变成某个生态的包，用它的 lock 与安装器 | 要背一个生态的解析器与构建脚本语义（cargo 还会在安装期执行 `build.rs`）；插件是 wasm 组件，与语言生态正交 | 否（11.2 的 R-6） |
| v1.0 的 tar 包（清单 + 组件两件）+ `oras` | 一个 tar 装两件；签名用 cosign | 多一个外部工具；tar 不是 wasm 生态的原生形态 | 否（v1.1 换掉） |
| **推荐（v1.1）：单个 wasm component + `wkg` CLI** | 清单放进组件的 `cordis.manifest` 自定义段；摘要 = 载荷 sha256；推拉交给 wkg | wkg 不验签、不回显 digest（自己算）；清单段要自己读写（`wasmparser` / `wasm-encoder`）；任何重编码都会让载荷摘要失效 | 是 |
| 签名 / 验签本期做（v1.0 的形状） | 发布侧 `cosign sign`、安装侧 `cosign verify` + `trust.yaml` | 多一个外部工具与一套信任策略；需求方 2026-12-23 定"这个阶段不需要，后期再加" | 否（本期），后期按 U-M5-08 恢复 |

一句话说不做会怎样：跑宿主的人仍然只能"放目录 + 写一行路径"，装了哪个版本、从哪来、有没有被改过、出事怎么退——全部说不清。
### 1.2 边界：本期不做的

需求第 2 章 8 条非目标逐条给挡法：

| 非目标（需求原文口径） | 本方案怎么挡 |
| --- | --- |
| 不做 dsh 的 CLI、不动 dsh 产品层 | 只在 `cordis-rs` 仓库新增 crate；不碰 `dsh` 任何文件；rscordis 的契约面**不含** dsh 产品层（agent / session / preset / Host Ports / facade / 外壳），见 5.5 |
| 已装插件与 `cordis.lock` 落在宿主自己目录，不进仓库 | 所有可变状态只在 `$CORDIS_HOME`；仓库里没有"装插件"的构建步骤 |
| 不改内核与 Wasm 运行时语义 | `cordis-core` / `cordis-loader` / `cordis-wasm` / `cordis-runtime` 的公开入口与语义不动；CLI 只调用它们；门禁断言新 crate 不被反向依赖（9.2） |
| 不做拉包与验包（不实现 OCI 拉取、不实现签名算法、不定义身份体系） | 拉 / 推 = 外部进程 `wkg`；本仓库只构造参数数组、读退出码与输出、转成 `plugin.*` 码（7.4）。**签名与验签本期不做**（需求方 2026-12-23 定，后期加）；sha256 只算本地字节（1.3.2） |
| 不做能力授权与 `grants.json` | 没有授权记录文件；清单声明即授权、缺声明在装载前拒（M4 `wasm.capability_denied` 已有）；`cordis.lock` 只记"声明了哪些能力"，不记"谁批准了" |
| 不做 dsh 那样的 profile | 一个 home 就是一套配置 + 一个插件目录 + 一份 lockfile；没有 `--profile`；多宿主 = 多个 `--home` |
| 市场索引不做运营面 | 静态 JSON；只有 `search` / `info` 两条读入口与 `index add|remove|list` 三个源管理动作；没有评分 / 评论 / 推荐 / 计费 |
| 不另起插件格式或运行时契约 | 插件目录仍是 `manifest.yaml` + 组件；清单只加两个可选字段（6.3）；WIT 契约、四阶段、限额都不动 |

本方案再明确不做六条：

- **不做签名 / 验签 / 信任策略**：没有 `trust.yaml`、没有 `cosign` 依赖、清单里没有 `signature` 字段、验收 5 挂起；补回路径见 11.4 的 U-M5-08。
- **不做 `.cwasm` 预编译缓存**：PRD 明确它是可选项、不影响验收；留缝（`<home>/cache/` 已存在，本期不写），见 U-M5-04。
- **不做 Web / 服务端搜索**：检索只从命令面走（需求第 5 章"读取入口只能在命令面"）；索引是静态文件，不建服务。
- **不做插件依赖解析**：插件之间的依赖仍是 M4 的服务接口（动态桥 / 类型化绑定），不是包依赖；清单不新增 `dependencies`。
- **不做多用户 / 系统级安装**：没有 `/usr/local` 级 store，没有 `sudo` 路径；一个 home 属于一个使用者。
- **不做自动修复**：`doctor` 只报不改（PRD 异常表明确）；崩在提交中途留下的未登记目录也是"报出来"，不是"自动清掉"。
### 1.3 三处 CTO 约定：接口、代价、退出条件

#### 1.3.1 包格式与工具层：单个 wasm component + `wkg` CLI

- **接口**：`Transport`（`pull` / `push`）的实现 = 子进程调 `wkg`；`Package`（组件里 `cordis.manifest` 段的读写）用 `wasmparser` / `wasm-encoder`；`Digest` = 载荷 sha256（5.3）。上层（锁 / 探针 / 命令）只认这两层，不认工具名。
- **为什么是单组件**：`wkg oci push` 只接受一个 wasm component（源码里 `WasmConfig::from_component`），`wkg oci pull` 只把那一层的字节写出来、不返回 OCI 注解。所以清单不能作为第二件跟着走，只能**放进组件**：一个名为 `cordis.manifest` 的自定义段，内容是 `manifest.yaml` 的 UTF-8 字节。
- **自指怎么解**：清单里要写 `digest`，而清单本身在组件里。定成：**`digest` = 去掉 `cordis.manifest` 段后其余字节的 sha256（"载荷摘要"）**。发布时先算后嵌（段**追加在末尾**，纯追加不改前面的字节），安装 / `doctor` 时先剥再算，两边同一条规则（5.3）。另一条路是"把 digest 从清单里挪到索引 / ref / 锁"，更直白，但要改需求第 5 章范围项 1 的字段表与验收 4 / 14 的判定口径——**没有采用**。
- **为什么不用 `oras`**：v1.0 用 oras 是因为要装两件；改成单组件后 wkg 就够，而且它是 wasm 生态自己的工具（WASI 发布与 wasmCloud 都在用）。`oras` 与 `cosign` 一并退出本期依赖。
- **为什么不做签名**：需求方 2026-12-23 定"这个阶段不需要，后期再加"。代价要说清：**本期没有"谁发的"这一层**——摘要只证明"内容与清单一致"，不证明来源；任何能往这个仓库推的人都能换掉 tag 并让内容自洽。缓解与恢复路径见 11.2 / 11.4。
- **代价**：①`wkg` 的 `pull` 不回显 digest（`push` 会打 manifest digest），摘要要自己算；②`wkg` 不提供签名 / 验签，后期加签名要再加 `Signer` 适配器与 `trust.yaml`；③读写组件自定义段是新代码（百行量级 + 一个依赖）；④**任何重编码（`wasm-tools` 优化、去调试信息）都会改载荷字节、让摘要失效**——发布流程里 embed 是最后一步，之后不再动组件，不一致由 `doctor` 报出来。
- **退出条件**：若 `wkg` 将来支持任意 artifact 层（能带第二件），可以去掉自定义段、回到"清单是文件"；若 `wkg` 加了自己的 verify（wasm-pkg-tools issue #171 的方向），安装侧改用它的结论。两条都不改命令面与锁。
#### 1.3.2 摘要的边界：清单自带载荷摘要、本仓库重算；签名本期不做

- **接口**：安装期算 `sha256(载荷)`（剥掉 `cordis.manifest` 段）与清单 `digest` 比；`doctor` 对每个已装版本重算同一个值，外加 `manifest_sha256`。摘要由本仓库算，不向工具要。
- **为什么自己算**：`wkg oci pull` 不回显 digest；验收 4 / 14 都要求"内容与清单里摘要对不上要报期望值与实际值"；`doctor` 要能发现"装完之后目录里的组件被改过"。sha256 是内容寻址的约定，不是签名算法。
- **签名这一半本期不做**：没有 `cosign`、没有 `trust.yaml`、清单里没有 `signature` 字段；验收 5 挂起（变更单）。**这意味着本期不回答"是谁发的"**——摘要自洽的恶意包拦不住，这是需求方明确接受的本期取舍（11.2 的 R-2 记风险与恢复路径）。
- **口径对照（如实记）**：PRD 第 5 章说"摘要与签名用 `wkg / cosign` 给的结论"。本期只剩摘要这一半，而且**摘要由本仓库算**（工具不给）；签名那一半按需求方决定推迟。两条都进 11.4 与变更单。
- **退出条件**：后期加签名时，摘要含义不变（签名覆盖整份组件，包括清单段），现有锁不用迁移；新增 `signature` 字段、`trust.yaml`、`Signer` 适配器与验收 5。
#### 1.3.3 探针：启用之前起一次最小宿主

- **接口**：`probe(dir, config) -> Result<ProbeReport, CordisError>`（5.6）。在 CLI 进程里建一个临时 `Runtime` + `WasmHost` + `LoaderPlugin`，用与宿主**同一份接线**（同一份 `Contract`、同一份限额、同一个 `WasmResolver`）按**绝对路径**挂一条 entry，等 `EntryPhase::Active`（30 s），再关停并断言注册表清零。
- **为什么不用静态校验代替**：验收 9 要判"升级到一个**起不来**的 v2"——起不来有两种：编译 / 校验期（静态能判）与 `start` 里 trap（只有真跑才知道）。`rscordis` 本身就是宿主，起一次最小宿主是最贴近真实的一步；比起把 v2 交给用户、等他重启宿主才发现起不来，探针把失败关在 CLI 里。
- **代价**：①探针会真的执行插件 `start`（本期不授 WASI、不授网络，副作用只有宿主日志与计时器；即便如此，它确实跑了一次用户代码）；②探针失败时插件**已落盘**（状态是"已装未启用"，不是"装失败"）——这是有意为之：用配置不对的插件做升级时，用户要能看到失败原因并保留旧版本；③多一次编译（约数十毫秒量级，验收时记实测值）。
- **退出条件**：若"装进去但永不启动"的插件成为主流（例如只为提供静态资源），探针会误伤 → 加 `--no-probe`（本期已有这个开关，缺省仍跑）；判据是 `add` 的失败率里 `plugin.activation_failed` 占比异常。

### 1.4 实现层决定一览（`D-M5-xx`，不另立 ADR）

| 编号 | 决定 | 在哪 |
| --- | --- | --- |
| D-M5-01 | 新增 `crates/rscordis`（`rscordis` 二进制 + 库）与 `crates/cordis-plugin-store`（数据层）；依赖方向只向下 | 5.1、9.2 |
| D-M5-02 | 宿主 home = `--home` > `CORDIS_HOME` > `$HOME/.cordis`；可变状态只在 home 下 | 5.2 |
| D-M5-03 | 包 = 单个 wasm component；清单放 `cordis.manifest` 自定义段；摘要 = 去掉该段后其余字节的 sha256 | 5.3 |
| D-M5-04 | 包搬运 = `wkg` CLI（`wkg oci push/pull`），藏在 `Transport` 适配器后 | 7.4 |
| D-M5-05 | 托管 entry 写在 CLI 独占的 `plugins.yaml`；用户 `cordis.yaml` 不被改写；宿主挂两条 `cordis:include` 根 | 5.2、5.5、8.9 |
| D-M5-06 | 按名引用 = 新加 `StoreResolver` 包在 `WasmResolver` 外；插件名不得与内置名冲突 | 5.4 |
| D-M5-07 | 状态三段 `installed` / `active` / `enabled`；探针成功才切指针与启用 | 6.6、8.1 |
| D-M5-08 | 摘要：安装期比对 + `doctor` 重算重验；宿主启动不重算 | 6.1、8.6 |
| D-M5-09 | **签名 / 验签本期不做**（需求方 2026-12-23）；清单不加 `signature` 字段，`trust.yaml` 不做 | 1.3.1、11.4 |
| D-M5-10 | 工具层只有 `wkg`；`cosign` / `oras` 退出本期依赖 | 7.4、9.1 |
| D-M5-11 | 安装确认在"校验通过之后、落盘之前"；非交互无 `--yes` 直接拒 | 8.1、7.2 |
| D-M5-12 | 升级 = 装新版本 + 探针 + 切 `active`；`--rollback` 回上一版；版本并存直到 `remove <name>@<version>` | 6.6、8.2 |
| D-M5-13 | 锁的写是提交点；所有写 = 临时文件 + fsync + rename；崩溃残留交给 `doctor` 报，不自动修 | 7.6、8.6 |
| D-M5-14 | 互斥：写命令持 `<home>/.lock` 排他锁；读命令不持锁 | 7.6 |
| D-M5-15 | 索引 = 静态 JSON v1 + 索引源清单；抓取是普通 HTTPS GET（`ureq`），不是 OCI；索引字段不参与安全判定 | 5.7、6.4 |
| D-M5-16 | 离线三形态：本地单文件 / 目录、私有 registry（`--registry`）、vendored（`<home>/vendor` + `vendor.lock`） | 5.7、8.1 |
| D-M5-17 | 宿主契约面 = 四个能力接口 + 空事件表 + `dynamic_services = false`；不提供宿主自定义服务 / 事件 | 5.5 |
| D-M5-18 | 清单加 `config_schema` 与 `digest`（可选，格式版本仍 `1`）；`config_schema` 只解析与展示 | 6.3 |
| D-M5-19 | 分发用的清单必须带 `digest`（`pack` 自动写进包内清单，不改源文件）；目录安装可缺 | 6.3、8.8 |
| D-M5-20 | 错误码是 `plugin.*`（不进 `cordis-core::ErrorCode`）；M4 的 `wasm.*` 原码透出；退出码表固定 | 7.3 |
| D-M5-21 | 日志走 stderr，结果走 stdout，`--json` 给机器面 | 10.1、10.2 |
| D-M5-22 | 保留名：`group` / `include` / `timer` / `logger-console` / `hmr` 与 `cordis:` 前缀不得作为插件名 | 5.4、7.3 |
| D-M5-23 | 手工装法（目录 + 路径 entry）继续有效；`doctor` 列为 `entry.unmanaged` 信息项 | 5.4、8.6 |
| D-M5-24 | `.cwasm` 缓存本期不做；`grants.json` 不做；`--profile` 不做 | 1.2 |
## 2 目标与非目标

**目标**：把需求第 5 章的 12 条范围项、第 6 章 18 条验收落到可施工的模块、数据、接口、流程、接线与观测；每条能指到本方案的章节与用例编号（第 3 章、附录 D）。

### 2.1 范围对齐表（需求第 5 章 / issue 工作项 → 承载 → 落点）

| # | 本期做什么（需求第 5 章 / issue 工作项） | 承载 | 落点 |
| --- | --- | --- | --- |
| 1 | 清单规范补分发字段：name / version / runtime / api / entry / capabilities / config_schema / digest（**`signature` 本期不做**，见变更单） | `cordis-wasm` 的 `manifest.rs` 加 `digest` / `config_schema` 两个可选字段（格式版本仍 `1`）；`cordis-plugin-store` 的 `manifest_section`（读 / 写自定义段） | 6.3、5.3 |
| 2 | 发布侧：把组件推到 OCI registry（GHCR）的入口 | `crates/rscordis` 的 `plugin pack` / `plugin publish` + `Transport` 适配器（`wkg`） | 7.1、8.8 |
| 3 | 宿主二进制 `rscordis`：跑宿主 + 七条子命令（add / remove / upgrade / list / enable / disable / doctor） | `crates/rscordis`（`bin` + `lib`）；命令实现 `src/commands/*` | 7.1、8 |
| 4 | 装完按名挂进 entry 树，启停走 entry 的 `disabled` | `StoreResolver` + `plugins.yaml` 写回；`enable` / `disable` | 5.4、8.4 |
| 5 | 本地插件目录与 `cordis.lock`（版本 / 来源 / 摘要 / api / 能力）落在宿主自己那边 | `cordis-plugin-store`（布局 / 锁 / 读写） | 5.2、6.1 |
| 6 | 校验链接线：摘要用本仓库重算，组件接口与 api 兼容用 M4（**签名那一半本期不做**） | `Digest` + `WasmResolver::load` + 7.3 转译表 | 7.3、7.4、8.10 |
| 7 | 升级与回滚：版本并存、切换指针、失败回滚 | `upgrade` / `--rollback` + 探针 + `active` / `previous` | 6.6、8.2 |
| 8 | 市场索引最小实现：搜索、元数据、版本列表；静态 JSON，索引源由使用者添加 | `plugin search` / `info` / `index add|remove|list`；`cache/indexes` | 5.7、6.4、8.7 |
| 9 | 离线与内网：本地文件、私有 registry、vendored 包 | `--offline`；三种来源 kind | 5.7、8.1 |
| 交付物 | 子命令、改写的 `docs/plugin-distribution.md`、示例插件 + 安装 / 升级 / 回滚端到端测试 | 附录 B | 附录 B |
| 验收 | 真推到 GHCR 并在跑起来的宿主里装一遍 | 8.8 + 8.9 + 附录 D 的 `M5-AC02` | 8.8、附录 D |

需求第 5 章留给本方案定的两条：① `cordis.lock` 摘要的用法 → **`doctor` 重算重验**（D-M5-08）；② `.cwasm` 缓存做不做 → **本期不做**（D-M5-24，U-M5-04）。
### 2.2 非目标

见 1.2（需求 8 条 + 本方案明确不做 6 条）。任何一条被施工时"顺手做掉"，都是范围变更，走变更单给 PM。

## 3 AC 覆盖表（18 条 · 本期 17 条 + 1 条挂起）

**验收 5（签名）本期不做**（需求方 2026-12-23："这个阶段不需要签名和验签，可以省略，后期再加"）。与它一起变的还有退出条件 ② 的第四类、目标表与指标表里的"四类 → 三类"；这些**已开变更单给 PM**（11.5）。本方案不自行改需求文档。**其余 17 条逐条有落点**，下表第 5 行标"挂起"。

| 验收 | 判定方式（方案侧落点） | 用例 ID | 章节 |
| --- | --- | --- | --- |
| 验收 1：本地目录一条命令装完并启用 | `rscordis plugin add <目录>` → 退出码 0；`list` 出现 `helloworld 0.1.0`；`plugins.yaml` 多一行 `name: helloworld` 且未停用；再起宿主，日志出现 `helloworld` | M5-AC01 | 8.1、8.9 |
| 验收 2：同一份发到 GHCR 后，在干净机器上一条命令装完 | 先 `publish` 到 GHCR，再在空 home 上 `add <name>@<ver>` → 0；`list` / `plugins.yaml` / 宿主启动日志三处同上；lock 的 `source.kind = registry` | M5-AC02（`#[ignore]`，需 GHCR 凭据） | 8.8、8.1 |
| 验收 3：确认环节给出包来源与版本，确认前不落盘 | 确认框（stderr）打印 `name` / `version` / `source` / `digest` / `api` / `capabilities`；确认前对 `plugins` 与 `cordis.lock` 做前后快照比对（无差异）；拒绝确认 → 暂存区删除、退出码 1；非 TTY 且无 `--yes` → 退出码 2 | M5-AC03 | 8.1、7.2 |
| 验收 4：摘要与清单不符的包被拒 | 构造"载荷与清单 `digest` 不符"的组件（改载荷字节 / 改清单摘要）→ 退出码 4，消息含 `plugin.digest_mismatch`、期望值与实际值；`plugins/<name>/<ver>` 与 `cordis.lock` 都没有这个版本 | M5-AC04 | 7.3、8.1 |
| 验收 5：签名无效 / 没有签名被拒 | **本期挂起**（无落点）。后期按 U-M5-08 补：清单 `signature` 字段 + `trust.yaml` + `Signer` 适配器 + `cosign verify` | —（挂起） | 1.3.1、11.4 |
| 验收 6：要求宿主没有的接口被拒，宿主仍能启动 | 夹具组件 import `cordis:plugin-services/greeter@0.1.0`（宿主不提供、`dynamic_services = false`）→ 4，`wasm.interface_missing`，消息含接口全名；随后起宿主仍正常、其它 entry 照常 | M5-AC06 | 5.5、7.3 |
| 验收 7：api 范围与宿主不兼容被拒 | 夹具 `api: ">=0.9.0 <1.0.0"` → 4，`wasm.api_version`，消息含插件范围与宿主 `0.1.0` | M5-AC07 | 7.3、8.10 |
| 验收 8：组件用了清单没声明的能力 | 夹具组件 import `events-in` 而清单 `capabilities` 只写 `log` → 4，`wasm.capability_denied`，消息含 `event` | M5-AC08 | 7.3、8.10 |
| 验收 9：升级到起不来的 v2，v1 继续服务 | v1 `active` 且在跑；`upgrade helloworld@0.2.0`（`start` 里 trap 的夹具）→ 6，`plugin.activation_failed` + `cause = wasm.trap`；`cordis.lock` 的 `active` 仍 `0.1.0`、`last_failure` 记 `0.2.0`；`list` 的 active 仍是 v1、v2 的失败原因可见；运行中的宿主进程不受影响 | M5-AC09 | 8.2、6.1 |
| 验收 10：成功升级后能回到上一版 | 成功升级到 `0.2.0` 后 `upgrade helloworld --rollback` → `active` 回 `0.1.0`、`previous` 变 `0.2.0`；再起宿主加载 `0.1.0`（日志版本断言） | M5-AC10 | 8.2 |
| 验收 11：`remove` 三处清干净 | `remove helloworld` → `plugins/helloworld/` 删除、`cordis.lock` 无该条、`plugins.yaml` 无该行；宿主启动不再加载；三处残留项数 = 0 | M5-AC11 | 8.3 |
| 验收 12：停用一个插件后只加载另一个 | 装两个、`disable` 其一 → 起宿主只加载另一个；被停的包与 entry 都还在（`disabled: true`）；`list` 状态 `disabled`；`enable` 后恢复 | M5-AC12 | 8.4 |
| 验收 13：`doctor` 报出不一致且不改文件 | 手删一个版本目录 / 改 `cordis.lock` 的摘要 / 改组件载荷 → `doctor` 退出码 8，报 `plugin.store_missing` 或 `plugin.digest_mismatch`（含路径）；跑前后文件比对无变化 | M5-AC13 | 8.6、10.3 |
| 验收 14：断网机上本地文件安装与改摘要被拒 | `--offline` + 本地单文件（`.wasm`）或目录 → 0；把载荷字节改掉再装 → 4（摘要不符）；全程无网络 | M5-AC14 | 5.7、8.1 |
| 验收 15：内网私有 registry | `--registry <host>` 或 `--source <ref>` 装成功；lock 的 `source.ref` 指向私有 registry 的 ref | M5-AC15 | 5.7、6.1 |
| 验收 16：随宿主分发的 vendored 包 | `--vendor` 从 `<home>/vendor` 装；`--offline` 下成功；lock 的 `source.kind = vendor` | M5-AC16 | 5.7、8.1 |
| 验收 17：两份宿主互不影响 | 两个 `--home` 各装一遍：两处 `plugins` / `cordis.lock` / `plugins.yaml` 各自独立，`list` 各自正确 | M5-AC17 | 5.2 |
| 验收 18：示例插件登记进索引后可按名查到 | 索引 JSON 里加条目 → `search helloworld` / `info helloworld` 输出名字、版本列表、来源、兼容范围（人读表与 `--json` 各一遍） | M5-AC18 | 5.7、8.7 |

**退出条件对应的验收**：① → 验收 1、2；② → 验收 4、6、8（本期三类；原第四类"签名"挂起）；③ → 验收 9、10、11。其余各条与需求第 6 章原文逐条对上；本表只补"落在哪、谁判、判什么"。
### 3.1 目标表（需求第 2 章 6 条）与判定落点

| 目标 | 判定 | 用例 |
| --- | --- | --- |
| 一条命令装进宿主并启用 | 验收 1、2 | M5-AC01、M5-AC02 |
| 三类坏插件被拦下并说清原因（本期；原第四类"签名"挂起） | 验收 4、6、8 | M5-AC04、06、08 |
| 升级能退回、卸载不留东西 | 验收 9、10、11 | M5-AC09、10、11 |
| 插件发得出去、别人装得上 | 验收 2（干净 home） | M5-AC02 |
| 断网与内网也能装 | 验收 14、15、16 | M5-AC14、15、16 |
| 命令面齐、能自查 | 七条子命令各跑一次 + `doctor` 报一次人为不一致 | M5-U01、M5-AC13 |

### 3.2 指标（需求第 7 章原样）与数据来源

| 指标 | 口径 | 数据来源（本方案给什么） |
| --- | --- | --- |
| 两条安装链路 | 验收 1/2 各 1 次成功 | `add` 的退出码 + `list --json`（M5-AC01、M5-AC02） |
| 装完即挂进 entry 树 | 宿主配置里按名引用该插件的 entry 条数 | `plugins.yaml` 行数（1 条）+ `list --json` 的 `entry` |
| 退出条件 ② 的三类失败（本期） | 3/3（原四类里的"签名"挂起） | M5-AC04/06/08 的输出（`code` 字段） |
| 升级失败仍可运行 | 1 次 | M5-AC09 的 `list` + 运行中的宿主日志 |
| 卸载残留 | 0 | M5-AC11 的三处检查（脚本断言） |
| 离线三形态 | 3/3 | M5-AC14/15/16 |
| 真实 GHCR 端到端 | 1 次 | M5-AC02 的 GHCR 记录（ref + digest） |

**本期不承诺**插件采用率、市场包数量这类上线结果指标（需求第 7 章原话）。

## 4 现状与改动点

**现状（`main` @ `8649201`，2026-12-23 复核）**：workspace 10 个成员（`cordis-core` / `cordis-core-macros` / `cordis-loader` / `cordis-runtime` + 5 个原生插件包 + `cordis-wasm`）。已有：内核对象模型与 schema；loader 的 entry 树 / group / include / patch / YAML / `emit` / 观察面 / 自 dispose / `reload_entry`；执行器的 tokio current_thread + LocalSet、`StdFileStore`；M3 的 timer / logger-console / hmr；M4 的 `WasmResolver` / 清单 / 加载前校验（api / 事件表 / 接口 / 能力）/ `WasmHost` / `wasm` 服务 / 动态服务桥。**没有**：任何 `[[bin]]`、安装器、lockfile、插件目录、索引、外部工具调用、探针；清单里没有 `digest` / `config_schema`。

**改动点（按位置）**

| 位置 | 改什么 | 性质 |
| --- | --- | --- |
| `crates/rscordis/`（新） | `rscordis` 二进制 + 库：CLI（`clap`）、命令实现、`Transport` 适配器（`wkg`）、`StoreResolver`、宿主接线、探针、`--json` 输出、退出码 | 新增 |
| `crates/cordis-plugin-store/`（新） | 数据层：home 布局、`cordis.lock` 读写与校验、`plugins.yaml` 读写（复用 loader 的 YAML / emit）、`index` 解析、清单段读写（`wasmparser` / `wasm-encoder`）与载荷摘要、`vendor.lock` / `host.yaml` 的解析、结构性 doctor 检查 | 新增 |
| `crates/cordis-wasm/src/manifest.rs` | `KNOWN_FIELDS` 加两个、字段解析与校验（`digest` / `config_schema`）；`signature` 本期不加；格式版本仍 `1`；其它一行不改 | 加性（未知字段仍拒收） |
| `crates/cordis-wasm` 其它 | 无 | — |
| `crates/cordis-loader/`、`cordis-core/` | 无（`StoreResolver` 在新 crate 里实现 `PluginResolver`；不新增 loader 面） | — |
| `crates/cordis-runtime/` | 无（`StdFileStore` / `TokioTimerDriver` / `WasmHost` 已够用） | — |
| `scripts/check-deps.sh` | 新 crate 的边界断言（9.2） | 门禁 |
| `Cargo.toml` | workspace 成员 +2；新依赖仅出现在新 crate | 配置 |
| `.github/workflows/ci.yml` | `test` job 加 `cargo test -p cordis-plugin-store -p rscordis`；新增 `rscordis` 的 `--json` 烟雾用例 | 配置 |
| `docs/*.md`、`wiki/`、`AGENTS.md` | 附录 A 的同步清单（实施段做） | 文档 |

**本次不改**：`cordis-core` / `cordis-loader` / `cordis-runtime` / `cordis-wasm` 的语义与既有入口；5 个原生插件包；WIT 契约；限额；dsh 仓库；issue。

## 5 总体设计

### 5.1 组件与依赖

```text
                 ┌────────────────────────────┐
  rscordis (bin) │  commands: add/remove/... │
                 │  host boot / probe         │
                 └──────┬─────────────┬───────┘
                        │             │
        ┌───────────────▼──┐   ┌──────▼──────────────────┐
        │ cordis-plugin-   │   │ cordis-runtime          │
        │ store (data)     │   │ (wasm + std-fs)         │
        │ lock/entries/    │   │ -> cordis-wasm          │
        │ 清单段 / index   │   │ -> cordis-loader        │
        └────────┬─────────┘   └──────┬──────────────────┘
                 │                    │
                 └────────► cordis-loader (yaml/emit/value, resolver trait)
                              └────────► cordis-core
```

- 新 crate 只在**最上层**；下层四个 crate 不反向依赖它们（门禁断言见 9.2）。
- `cordis-plugin-store` 的依赖表：`cordis-loader`（YAML 解析 + `emit` + `resolve::PluginResolver` 的 trait，不用实现）、`serde_json`、`sha2`、`wasmparser`、`wasm-encoder`、`time`。**不含** tokio / wasmtime / HTTP 客户端 / 子进程。
- `rscordis` 的依赖表：上面两个 + `cordis-wasm` / `cordis-runtime`（feature `wasm` + `std-fs`）/ `cordis-plugin-timer` / `clap`（derive）/ `wasmparser` / `wasm-encoder`（`cordis-plugin-store` 已带）/ `ureq`（rustls，索引抓取）/ `serde_json` / `time` / `tokio`（`signal` 特性，只用于 Ctrl-C）。版本 pin 见 9.1。
- **`rscordis` 是 `[[bin]]`**，同时提供 `lib`（便于集成测试直接调命令处理函数，不必 fork 进程；工具边界用 PATH 上的假工具验）。

### 5.2 宿主 home 布局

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

不变量（施工与测试都按这四条断）：

1. **可变状态只在 home 下**；仓库里没有任何路径被 `rscordis` 写过。
2. **宿主 = 一个 home**：两个 `--home` 之间不共享任何文件（验收 17）。
3. **`cordis.yaml` 永不被 CLI 改写**（用户手写内容的排版、注释、`!!js` 表达式都保留）；CLI 只写 `plugins.yaml`。
4. `--home` 的解析顺序：命令行 `--home` > 环境变量 `CORDIS_HOME` > `$HOME/.cordis`（Windows `%USERPROFILE%\\.cordis`）。路径规范化为绝对路径后使用；写命令顺手建缺失的目录。

**为什么把托管 entry 单独放 `plugins.yaml`**：把 entry 写进用户 `cordis.yaml` 需要"读 YAML → 改一行 → 回写"，回写会重排用户文件的排版、丢注释、并且把 `!!js` 之类的写法交给一个本不该懂它的序列化器——用户手写文件与机器写文件互相踩。改成 CLI 独占一个文件，宿主启动时挂两条 `cordis:include` 根（`user` → `cordis.yaml`、`managed` → `plugins.yaml`），"entry 树里就有这一条"照样成立（5.5）。代价：一个插件的 entry 有两个地方能写（用户自己在 `cordis.yaml` 里写一条也行），`doctor` 会把用户手写的同插件 entry 报成信息项（8.6）。

### 5.3 插件包格式（单个 component + 清单段）

**格式**：一个 wasm component 文件（`.wasm`），外加一个**自定义段** `cordis.manifest`（内容 = `manifest.yaml` 的 UTF-8 字节，原样）。分发形态只有一件；安装到 store 之后仍是两件（`manifest.yaml` + 组件），M4 的目录形态不变。

```text
<component>                          <- 原来那份组件（前面的字节不变）
   sections ...
   custom section "cordis.manifest"    <- 只是追加在末尾
```

**装载规则（写与读同一条）**：

| 事 | 规则 |
| --- | --- |
| 写（`pack`） | 清单先算好 `digest`；用 `wasm-encoder` 在组件**末尾追加**一个 custom section（名字 `cordis.manifest`，payload = 清单字节）。**纯追加**，前面字节一个不动 |
| 读（`add` / `doctor`） | 用 `wasmparser` 遍历段，找名字等于 `cordis.manifest` 的 custom section；**恰好一个**（没有 → `plugin.package_invalid`；多个 → 拒）；把它抽出来当 `manifest.yaml` |
| 摘要 | `digest` = `sha256(去掉 `cordis.manifest` 段后其余字节)`。发布时先算后嵌、安装时先剥再算，两边同值。**目录形态**（没有段）等价于 `sha256(组件)` |
| 大小 | 组件 ≤ 128 MiB；清单 ≤ 64 KiB；超过 → `plugin.package_invalid` |
| 重编码 | 任何改动组件字节的工具（优化、去调试信息）都会让载荷摘要变 → 安装 / `doctor` 报 `plugin.digest_mismatch`。发布流程里 embed 是最后一步 |

**为什么摘要定在"载荷"上**：清单要写摘要、清单又在组件里，直接写"组件自己的摘要"是自指。定在"去掉清单段后的字节"上，既保留"清单自带摘要"（验收 4 / 14 的原文口径），又能让两边算出同一个值——因为写的时候是纯追加。代价是这条规则本身要讲清楚（写进 `docs/plugin-distribution.md`）。

**目录安装（本地开发形态）**：走 `add <目录>` 时读目录里的 `manifest.yaml` 与 `entry` 指的那个文件（与 `WasmResolver` 同口径），不要求组件带段；拷进 store 时只拷这两个文件（不整目录拷，避免把源码树搬进 store）。清单可缺 `digest`（缺则安装时算并记进锁，确认框标"清单未声明，按内容计算"）。

**收包校验（任一条不过即 `plugin.package_invalid`，退出码 4）**：

| 检查 | 规则 |
| --- | --- |
| 段 | `cordis.manifest` 恰好一个；只认组件顶层；名字按字节比较 |
| 清单 | 解析与字段校验走 `cordis_wasm::manifest`（M4 同一份）；`entry` 越界仍按 M4 的 `wasm.manifest` 拒 |
| 摘要 | `sha256(载荷)` 必须等于清单 `digest`；不等 → `plugin.digest_mismatch` |
### 5.4 解析器链与"按名引用"

M4 的解析顺序是：`cordis:` 内置名 → 宿主解析器的 `StaticResolver` → 路径形态走 `WasmResolver::load` → 其余 `ModuleNotFound`。本方案**不改** M4 的任何一步，只在最外层加一个 `StoreResolver`：

```text
loader 的 name
   │
   ├─ cordis:group / cordis:include            → loader 内置（不变）
   └─ 宿主解析器（rscordis 装的那一条链，自外向内）
        ├─ ① StoreResolver：裸名（无 / 与 \\、不以 cordis: 开头）且 lock 里有 → 查 active → <home>/plugins/<name>/<active>/ → WasmResolver::load
        ├─ ② StaticResolver：原生注册名（rscordis 只注册 timer）
        └─ ③ WasmResolver：路径形态（M4 行为，手工装法不变）
```

- `StoreResolver` 实现 `cordis_loader::resolve::PluginResolver`（`resolve` / `scope_of`，`scope_of` 委派给内层），**不新增 loader trait**。
- **顺序**：托管名优先于原生名。为避免"插件名遮住内置名"，安装时校验**保留名**（D-M5-22）：`group` / `include` / `timer` / `logger-console` / `hmr` 与任何 `cordis:` 前缀不得作为插件名（`plugin.name_reserved`，退出码 4）。清单 `name` 本身的字符集由 M4 定（`[A-Za-z0-9._-]`，≤64）。
- **解析失败的码**：裸名不在 lock → 原样 `ModuleNotFound`（M4 的"没有这个名字"口径）；在 lock 但版本目录缺 / 组件缺 → `ResolveError::Other("plugin.store_missing: …")`；lock 解析不了 → `ResolveError::Other("plugin.lock_broken: …")`。三种都由 loader 按 entry 报错（验收 13 / 异常表最后一行）。
- **入口与名字**：托管 entry 行是 `{ id: <name>, name: <name>, disabled: <bool> }`；`id` 用插件名（一行一插件）。同一插件只允许一行（`plugins.yaml` 里重复 `name` → `doctor` 报 `plugin.entries_broken`）。
- **手工装法继续有效**（D-M5-23）：`cordis.yaml` 里写 `name: ./some/dir` 的 entry 照旧按路径解析，M4 行为不变；`doctor` 把它标成 `entry.unmanaged`（信息项），迁移方式是 `plugin add <dir>` 后手工删旧行。

### 5.5 宿主接线（`rscordis` 不带子命令时）

**契约面（D-M5-17）**：`Contract::builder().timer(port).build()`——**空事件表**、**无服务绑定表**，`WasmConfig { dynamic_services: false, auto_tick: Some(5ms), limits: host.yaml 或默认, label: "wasm" }`。四个宿主接口（`log` / `timer` / `effect` / `event`）是 M4 编进宿主的常量，恒在。含义要写清：

- 插件声明 `subscribe` / `emit` 非空 → 宿主事件表里没有那个名字 → `wasm.interface_missing`（安装期就拒）。**本期 rscordis 不提供任何宿主事件**。
- 插件 import `cordis:plugin-services/*` 或别的服务接口 → `dynamic_services = false` → `wasm.interface_missing`，消息里有接口全名（验收 6 就是这个）。**本期 rscordis 不提供任何宿主自定义服务**（D14：Host Ports 属 dsh 产品层）。
- 插件只用四个能力（`log` / `timer` / `effect` / `event`）→ 正常装载（`event` 能力也要事件名在表里才用得上，所以实际上 helloworld 只用 `log` + `effect`）。

**启动十步（与 `docs/tech/m4-wasm-runtime-design-v1.1.md` 9.3 的九步同源，多一条"文件装配"）**：

| 步 | 做什么 | 落在哪 |
| --- | --- | --- |
| 1 | 解析 home，读 `host.yaml`（缺失用默认）、`cordis.lock`（解析失败 → 托管 entry 解析时逐条报 `plugin.lock_broken`，宿主不因此拒绝启动） | `rscordis::home` |
| 2 | 建 `Runtime` + 日志 sink（stderr；格式沿用 M4 的 `[level] name message`） | `Runtime::builder`、`install_log_sink` |
| 3 | 建 `WasmHost`（D-M5-17 的 `WasmConfig`） | `WasmHost::new` |
| 4 | 装 `wasm` 服务插件（注册表观察面）与 `timer` 原生插件（`TokioTimerDriver`） | `host.host_plugin()`、`TimerPlugin` |
| 5 | 建契约：`Contract::builder().timer(TimerServicePort)` | `cordis_wasm::TimerServicePort` |
| 6 | 建 `FileStore`（`StdFileStore`）与解析器链（`StoreResolver` → `StaticResolver` → `WasmResolver`） | 5.4 |
| 7 | 装 `LoaderPlugin`：`base_url = <home>/cordis.yaml` | `LoaderPlugin::new` |
| 8 | 挂两条 `cordis:include` 根：`id: user`（`cordis.yaml` 存在才挂）、`id: managed`（`plugins.yaml` 存在才挂） | `EntryTree::create` |
| 9 | `loader.await_ready()` → 打一行每个 entry 的 `id / phase`（失败带 `code` 与消息） | `Loader::entry` |
| 10 | 等信号：`SIGINT` / `SIGTERM` → `shutdown_timeout(5s)` → 退出 0；第二个信号立刻退出 1 | `RuntimeHandle` |

**为什么用两条 include 根**：见 5.2 的说明；两条根的 id 前缀在树里天然分开，不会与用户行 id 撞。用户 `cordis.yaml` 不存在时只挂 `managed`；两个都不存在 = 空宿主（打一行提示，不报错）。

### 5.6 探针（启用闸门）

**接口**：`probe(dir: &Path, config: Value) -> ProbeOutcome { phase, error }`，实现在 `rscordis::probe`。

**步骤**：① 建临时 `Runtime`（日志 sink 指向静默 sink 或 stderr 摘要）；② `WasmHost` + 契约与宿主**逐字段相同**（D-M5-17）；③ `timer` / `wasm` 服务插件；④ `LoaderPlugin`（`base_url` 指向一个不存在的临时文件名，只为提供基准目录）；⑤ 建一条 entry `{ id: "probe", name: <目录绝对路径> }`：entry 行有 `config` 就带上，**没有就不写这个键**（loader 缺省 = null；显式 `{}` 会让 `config.parse::<()>()` 的插件报 `config.invalid`，与宿主同口径）；⑥ `loader.await_ready()` + 轮询 `EntryPhase` 直到 `Active` / `Failed` / `Disabled`，超时 30 s（`plugin.probe_timeout`，退出码 6）；⑦ 读 `entry.error()`，`shutdown()`，断言 `wasm` 注册表 `Active` 实例 0、effects 0（防止"起得来但有残留"）。**返回**：`Ok` / `Failed{ code, message }` / `Timeout`。

**它在流程里的位置**：`add` / `upgrade` 的提交之后（D-M5-07）；`enable` 之前。**探针成功才切 `active` 与启用 entry**；失败时版本"已装未启用"，失败原因写 `cordis.lock` 的 `last_failure`（6.1）。`--no-probe` 只跳过探针（脚本与测试用），此时按静态校验通过即启用，并在输出里标 `probe: skipped`。

**边界**：探针只跑 `start` 这一个相位（不做定时器回调、不发事件——宿主事件表是空的）；不授 WASI、不授网络，因此**不会有外部副作用**；但这确实是一次真实执行（1.3.3 的代价①）。

### 5.7 索引与离线

**索引（静态 JSON v1）**：6.4 给 schema。三个性质：

- **索引是第三方内容**：只做格式校验（能解析、字段类型对、版本是 semver、来源是合法 ref / 路径），**任何字段都不参与安全判定**。`digest` 只做预检（与包内清单对不上 → 直接拒），`source` 只用于定位；权威是包内清单。
- **索引源由使用者添加**：`rscordis plugin index add <url> --name <id>` 写 `index-sources.yaml`；`index list` / `index remove` 管。支持 `https://`、`file://` 与本地路径；`http://` 默认拒绝（`--insecure-http` 才放行，内网用）。
- **没有 Web 外壳时的读取入口 = 命令面**：`plugin search <词>`（名字 / 描述子串 + 每条的版本列表）、`plugin info <name>`（版本、来源、api 范围、capabilities、是否已装）。两条都支持 `--json`（7.2）。

**离线三形态（验收 14 / 15 / 16）**：

| 形态 | 入口 | 走什么 | lock 里的 `source.kind` |
| --- | --- | --- | --- |
| 本地文件 | `plugin add <x.wasm>` 或 `plugin add <目录>` | 本仓库读文件 + 本地算载荷摘要；不出网 | `local`（`source.path` 记原路径） |
| 私有 registry | `plugin add <name>@<ver> --registry <host>` 或 `--source <ref>` | `wkg oci pull`；凭据来自 wkg 自己的配置（`wkg config` / docker config），本仓库不存 | `registry`（`source.ref` 记那个 registry 的 ref） |
| vendored | `plugin add <name>@<ver> --vendor`（读 `<home>/vendor/<name>-<ver>.wasm` + `vendor.lock`） | 本地读 + `vendor.lock` 的整文件 sha256 比对 + 清单的载荷摘要比对；不出网 | `vendor`（`source.vendor` 记文件名） |

`--offline`（全局开关）**禁止**一切网络动作：不调 `wkg` 拉、不抓索引（只能用 `cache/indexes`）。`--offline` 下碰来源需要网络时给 `plugin.source_unreachable` + "已开启 --offline" 的提示（需求异常表的"提示离线入口"）。
### 5.8 一张图（一次 registry 安装）

```text
rscordis plugin add helloworld@0.1.0
  resolve ── 索引命中 → source = ghcr.io/<org>/helloworld:0.1.0   （--source / --registry / 索引，见 8.1）
  fetch   ── wkg oci pull <ref> -o <home>/.tmp/<op>/helloworld.wasm （工具；失败 → plugin.source_unreachable / tool_failed）
  unpack  ── 读组件 → 找 cordis.manifest 段 → 抽出清单               （失败 → plugin.package_invalid）
  verify  ── sha256(剥掉该段后的字节) == manifest.digest             （本地；失败 → plugin.digest_mismatch）
  validate── WasmResolver::load(<暂存目录>)：编译 + api / 接口 / 能力 （失败 → wasm.*，退出 4）
  confirm ── 打印 name/version/source/digest/api/capabilities，等 y/N
  commit  ── 移入 <home>/plugins/helloworld/0.1.0/（manifest.yaml + 组件）→ 写 cordis.lock（提交点）
  probe   ── 起一次最小宿主，等 Active（失败 → 已装未启用，退出 6）
  activate── active = 0.1.0 + plugins.yaml 写一行 { id, name, disabled: false }
```
## 6 数据模型

### 6.1 `cordis.lock`（YAML，`lock_version: 1`）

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
          ref: ghcr.io/casper-mars/helloworld:0.1.0   # registry
          path: /abs/path/helloworld-0.1.0.wasm       # local（单文件或目录）
          vendor: helloworld-0.1.0.wasm               # vendor（相对 home 的路径）
        digest: sha256:<64 hex>          # 载荷摘要（5.3）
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

| 字段 | 类型 / 约束 | 语义 | 谁写 |
| --- | --- | --- | --- |
| `lock_version` | 整数，必须 `1`；别的值 → `plugin.lock_broken` | 格式版本 | rscordis |
| `plugins[].name` | 字符串，满足清单名规则，唯一 | 插件名 | rscordis |
| `active` | 必须是 `installed[].version` 之一；缺省 = 未激活 | 当前指针；解析器按它找目录 | rscordis |
| `previous` | 同上（可选） | 上一次 active；成功切换时写入 | rscordis |
| `installed[].version` | semver 字符串，唯一 | 已落盘的版本 | rscordis |
| `source.kind` | `registry` / `local` / `vendor` 闭集 | 来源类 | rscordis |
| `source.ref` / `path` / `vendor` | 按 kind 取一个 | 来源定位（验收 15 看 `ref`） | rscordis |
| `digest` | `sha256:` + 64 位小写 hex | **载荷**摘要（去掉 `cordis.manifest` 段后其余字节），与清单同口径 | rscordis |
| `manifest_sha256` | 同上 | 落盘清单的摘要（防"改了清单但摘要不变"） | rscordis |
| `api` / `capabilities` | 清单原值 | 记账 + `list` 展示 | rscordis |
| `installed_at` / `last_failure.at` | RFC 3339 UTC | 时间 | rscordis |
| `last_failure` | `{version, code, message, at}` | 最近一次探针失败（验收 9 的"原因可见"） | rscordis |

**摘要怎么用（PRD 第 5 章交给本方案定的那一条）**：**`doctor` 重算重验**（D-M5-08）。三条口径：

1. **安装时**：算一次 `sha256(载荷)`，与清单 `digest` 比对（不等 → 拒），并把两个摘要写进锁；
2. **`doctor`**：对每个已装版本重算 `sha256(载荷)` 与 `sha256(manifest.yaml)`，与锁里的两个值比；不等 → `plugin.digest_mismatch` / `plugin.manifest_mismatch`，带路径与期望值 / 实际值（验收 13）；
3. **宿主启动时不重算**：启动路径不加哈希开销，M4 的加载语义不变；内容被改的小概率代价由 `doctor` 兜。

**为什么不是"只记账"**：验收 13 要 `doctor` 发现"锁文件与插件目录对不上"；只记账时，目录里的组件被改过（同版本、同文件名）`doctor` 无从发现。重算成本是一次本地 sha256（helloworld 约 10 万字节，毫秒级以下）。

**为什么不是每次启动都验**：一个宿主可能装几十个插件，启动路径上多几十次读+哈希；而"装完之后被改"的检测是 `doctor` 的职责，不是热路径。

**写规则**：整文件重写（临时文件 + fsync + rename）；键序固定（按本节的顺序）；数组按 `name` / `version` 升序。空文件 / 缺文件 = 合法（等价于空表）；出现未知顶层键 → `plugin.lock_broken`（锁是机器文件，不向前兼容）。
### 6.2 `plugins.yaml`（托管 entry 树）

```yaml
# 由 rscordis 维护；注释与排版在每次写回时会被重写。config 字段可以手改，rscordis 会保留。
- id: helloworld
  name: helloworld
  disabled: false
```

- 顶层是 entry 数组，与 `cordis.yaml` 同格式（loader 直接能吃）；每行 `id` = 插件名、`name` = 插件名（裸名）。
- **改名 / 增行 / 删行** 只在命令行动作里发生：`add` 增行（`disabled: false` → 探针通过后；探针失败时写 `disabled: true` 或暂不写行，见 8.1）、`disable` / `enable` 改 `disabled`、`remove` 删行。
- **保留字段**：写回时该行除 `disabled` 外的键（`config` / `group` / `isolate` / `inject` / `intercept` / 未知键）原样保留；未知键按 loader 的 `entry_invalid` 本来就会被拒，`doctor` 会报。
- **写回失败**（解析不了、有 `!!js` 这类 loader 拒绝的值）→ `plugin.entries_broken`，**不改任何东西**；用户手工修文件后重试。
- 一行对应一个插件（同 `name` 出现两行 → `doctor` 报 `plugin.entries_broken`；执行期 loader 会把两行都挂上，本方案不去重——那是用户的文件，`doctor` 报出来）。

### 6.3 清单补字段（`crates/cordis-wasm/src/manifest.rs`）

格式版本**仍是 `1`**（需求第 5 章"只补分发需要的清单字段"，不另起格式）。两个字段可选，未知字段照旧拒收：

| 字段 | 类型 / 约束 | 谁用 | 语义 |
| --- | --- | --- | --- |
| `digest` | 字符串 `^sha256:[0-9a-f]{64}$` | rscordis（安装期比对 + `doctor` 重算） | **载荷**摘要（5.3）：去掉 `cordis.manifest` 段后其余字节的 sha256。发布 / 打包形态**必须**有（8.8 的 `pack` 自动写进包内清单，不改源文件）；目录安装可缺 |
| `config_schema` | 任意映射（原样保留） | `plugin info` / `list` 展示 | 配置的 schema 声明。本期**不接**装载期配置校验（那会改 M4 的加载语义），见 U-M5-05 |

**`signature` 本期不加**（需求方 2026-12-23 决定后期再做）。清单里出现 `signature` 会按未知字段被 `wasm.manifest` 拒收——这是预期的；后期加签名时再进 `KNOWN_FIELDS`（D-M5-09）。

**兼容性后果（要写进文档）**：带 `digest` / `config_schema` 的包在 M4 宿主（`8649201`）上会以 `wasm.manifest: unknown field` 被拒——这是预期的清晰失败（M4 的"未知字段拒收"本来就是为这个设计的）。反过来，M5 宿主读老清单（不带这两个字段）照常。

**M4 的加载前校验一字不改**：`validate()` 的 ①–⑦ 步、错误码、消息都不动；M5 只是在它之前多了"摘要"一步、之后多了"探针"一步。
### 6.4 索引（`index.json` v1）与索引源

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

- **必填**：`index_version`（`1`）、`plugins[].name`、`versions[].version`（semver，唯一）、`versions[].source`（OCI ref 或 `file:` 路径）。其余可选。
- **容错**：未知字段忽略（向前兼容，记 warning）；单条不合法 → 跳过该条并 warning，不整份失败；整份解析不了 / `index_version` 不支持 → `plugin.index_invalid`。
- **大小上限**：单份 8 MiB（防呆）；条目数上限 10 000。
- **`digest` 的含义**：与清单同口径，都是载荷摘要（5.3）；索引只做预检，权威是包内清单。
- **不参与安全判定**：`source` 只用来定位；`digest` 只做预检（预检不符 → 直接拒，码仍是 `plugin.digest_mismatch`，因为包内清单才是权威；两者不一致的合并消息里写明"索引声明 X，包内清单 Y"）。

**`index-sources.yaml`**：

```yaml
sources:
  - id: casper-mars
    url: https://example.com/cordis/index.json
    added_at: 2026-12-23T00:00:00Z
```

`id` 来自 `--name` 或 URL 派生（host + 路径 slug），必须在表内唯一；缓存路径 `cache/indexes/<id>.json`；抓取超时 10 s、重试 1 次；抓取失败时用缓存并标 `stale`（超过 7 天报 warning）。

### 6.5 `host.yaml` / `vendor.lock`（`trust.yaml` 后期）

**`host.yaml`（使用者可选）**：

```yaml
host_version: 1
registry:
  default: "ghcr.io/casper-mars"     # 缺省 registry（负责人定组织与命名空间，见 U-M5-06）
  ref_template: "{registry}/{name}:{version}"
wasm:
  limits: {}                          # 缺省用 WasmLimits::default()；字段与 M4 同
  auto_tick_ms: 5
```

**`vendor.lock`（分发者给，CLI 只读）**：

```yaml
vendor_version: 1
packages:
  - name: helloworld
    version: 0.1.0
    file: helloworld-0.1.0.wasm
    digest: sha256:<整个 .wasm 文件的摘要>
```

`doctor` 校验 `vendor.lock` 与 `vendor/` 目录一致（缺文件 / 摘要不符 → `plugin.vendor_mismatch` 警告）；`add --vendor` 装之前先按 `vendor.lock` 校验整文件摘要，再按包内清单校验载荷摘要。

**`trust.yaml` 本期不做**（没有签名就没有信任策略）。后期加签名时按 v1.0 6.5 的形态恢复：`match` 命中来源 → `identities`（keyless 的 issuer / subject）或 `keys` → 翻成 `cosign` 的参数；没有命中 → `plugin.trust_missing`（fail closed）。
### 6.6 状态模型

一个插件的三个状态与转移（都只动 lock 与 `plugins.yaml`，不动目录）：

| 状态 | 判据 | 进入条件 | 退出 |
| --- | --- | --- | --- |
| `installed` | `cordis.lock` 有 `installed[]` 条目 + 目录在 | `add` 提交 / `upgrade` 提交（静态校验通过） | `remove` |
| `active` | `cordis.lock` 的 `active = version` | 探针通过（`add` / `upgrade` / `--rollback` / `enable`） | `upgrade` 切走 / `remove` 清空 |
| `enabled` | `plugins.yaml` 有该行且 `disabled: false` | 探针通过（同上） | `disable` / `remove` |

- **`add` 提交后探针失败** → `installed` 有、`active` 无、没有行（或行写 `disabled: true`）→ 状态 `inactive`，`list` 显示"已装未启用"+ `last_failure`。
- **`upgrade` 探针失败** → 新版本 `installed`、`active` 仍是旧版、`last_failure` 记新版（验收 9）。
- **`remove <name>`** → 删整个 `plugins/<name>/`、删锁条目、删 entry 行（验收 11）。
- **`remove <name>@<version>`** 删单个非 active 版本；对 active 版本要 `--force`（同时把 `active` 退到 `previous` 或清空）。
- `active` 必须在 `installed` 内、`previous` 也必须在 `installed` 内——不满足时 `doctor` 报 `plugin.lock_broken`，宿主解析时该名字报错（不让它静默落到别的版本）。

## 7 接口契约

### 7.1 命令面

全局开关（写在 `plugin` 之前，或按 clap 的 global 参数写在任意位置）：`--home <dir>`、`--json`、`--offline`、`--verbose`、`--version`。

| 命令 | 归属 | 作用 | 落点 |
| --- | --- | --- | --- |
| `rscordis`（无子命令） | 宿主 | 启动宿主：读 entry 树、跑插件、等信号 | 5.5、8.9 |
| `rscordis plugin add <spec>` | 必需（七条） | 装 + 校验 + 落盘 + 探针 + 启用 | 8.1 |
| `rscordis plugin remove <name>[@<ver>]` | 必需 | 卸载（三处清干净） | 8.3 |
| `rscordis plugin upgrade <name>[@<ver>]` | 必需 | 升级 / 换版本 / `--rollback` | 8.2 |
| `rscordis plugin list` | 必需 | 列已装、当前版本、启停、失败原因 | 8.5 |
| `rscordis plugin enable <name>` | 必需 | 启用（探针后写 entry） | 8.4 |
| `rscordis plugin disable <name>` | 必需 | 停用（改 entry 的 `disabled`） | 8.4 |
| `rscordis plugin doctor [--fast]` | 必需 | 自查（只报不改）；`--fast` 跳 D6 的逐个编译 | 8.6 |
| `rscordis plugin search <query>` | 支撑（索引读取入口） | 索引检索 | 8.7 |
| `rscordis plugin info <name>[@<ver>]` | 支撑 | 元数据 / 版本列表 / 来源 / 兼容范围 | 8.7 |
| `rscordis plugin index add <url> [--name <id>]` / `remove <id>` / `list` | 支撑（索引源管理） | 加 / 删 / 列索引源 | 8.7 |
| `rscordis plugin pack <dir> -o <file>` | 支撑（发布侧） | 把清单嵌进组件，产出单个 `.wasm` | 8.8 |
| `rscordis plugin publish <dir|file> --ref <ref>` | 支撑（发布侧） | `wkg oci push` 推组件；打印索引条目 | 8.8 |

**七条必需子命令**（需求第 2 章目标与 issue 工作项 3）就是 `add / remove / upgrade / list / enable / disable / doctor`，名字与需求一致。`search` / `info` / `index` / `pack` / `publish` 是需求第 5 章范围项直接要求的支撑面（索引读取入口、索引源由使用者添加、发布侧入口），不是新范围。**不加** `rollback` 子命令（`upgrade --rollback` 够），**不加** `--profile`。

**`<spec>` 的形态与解析顺序（`add`）**：

| 顺序 | 形态 | 判据 | 来源 kind |
| --- | --- | --- | --- |
| 1 | 本地路径 | 按当前目录解析后存在（文件 = 单个 `.wasm` 组件，目录 = 插件目录） | `local` |
| 2 | `file:<path>` | 前缀 | `local` |
| 3 | `--vendor` | 开关 | `vendor`（`<home>/vendor/<name>-<ver>.wasm`） |
| 4 | `--source <ref|path>` | 开关 | 按 ref / path 判定 |
| 5 | OCI ref 形态 | 含 `/` 且含 `:` 或以 `@sha256:` 结尾 | `registry` |
| 6 | `<name>@<ver>` + 索引命中 | 在已配置索引源里找到该名字该版本 | `registry`（用条目的 `source`） |
| 7 | `<name>@<ver>` + `--registry` / `host.yaml` 的默认 registry | `ref_template` 拼 ref | `registry` |
| 8 | `<name>`（无版本）+ 索引 | 取最新稳定版本（无预发布） | `registry` |
| 9 | `<name>`（无版本）但没索引 | — | `plugin.version_required`（退出 2） |
| 10 | `<name>@<ver>` 但没索引也没 `--registry` / `--source` | — | `plugin.source_unresolved`（退出 2，提示三种来源入口） |

### 7.2 参数、确认与输出

**`add` / `upgrade` 的参数**：

| 参数 | 说明 |
| --- | --- |
| `--source <ref|path>` | 显式来源；与位置参数 ≥1 个 |
| `--registry <host>` | 缺省 registry（覆盖 `host.yaml`） |
| `--vendor` | 从 `<home>/vendor` 装 |
| `--yes` | 跳过确认（非 TTY 下的唯一合法方式） |
| `--no-probe` | 跳过探针（仍做静态校验），输出标 `probe: skipped` |

**确认环节**（验收 3）：在静态校验通过之后、落盘之前，向 **stderr** 打印下面这段，读一行 stdin：

```text
about to install:
  name:      helloworld
  version:   0.1.0
  source:    ghcr.io/casper-mars/helloworld:0.1.0 (registry)
  digest:    sha256:9f2c…（完整 64 位）
  api:       >=0.1.0 <0.2.0
  capabilities: log, effect
proceed? [y/N]
```

- 只接受 `y` / `yes`（大小写不敏感）；其余一律算拒绝 → 删 `.tmp/<op>`，退出码 1，打印 `cancelled`。
- 非 TTY 且没有 `--yes` → **不落盘**，退出码 2，提示"非交互环境请加 --yes"。
- **确认前不落盘**的判据：`<home>/plugins` 与 `<home>/cordis.lock` 的内容与确认前**逐字节相同**（`plugins.yaml` 也一样）；唯一被写的是 `<home>/.tmp/<op>/`，拒绝时整目录删除（验收 3 的"前后快照"就断言这两处）。

**`list` 输出（人读）**：

```text
NAME         ACTIVE  INSTALLED       ENTRY     SIGNATURE   STATE
helloworld   0.1.0   0.1.0, 0.2.0    enabled   unverified  enabled (v0.2.0 failed: wasm.trap)
other        0.3.0   0.3.0           enabled   unverified  enabled
paused       0.4.0   0.4.0           disabled  unverified  disabled
```

**`--json` 的输出外壳（schema 1，所有命令统一）**：

```json
{
  "schema": 1,
  "command": "list",
  "ok": true,
  "data": { },
  "findings": [],
  "errors": []
}
```

- `data` 按命令给（下表）；`findings` 只在 `doctor` 用；`errors` 是 `[{"code":"plugin.digest_mismatch","message":"…"}]`（**本期只有 `code` 与 `message`**；`plugin` / `version` / `path` 等定位字段后续扩展，增字段不改 schema；消息里已含插件名 / 版本 / 路径）。
- `ok` = 退出码为 0。**机器面只走 stdout**；日志与确认提示走 stderr。

| 命令 | `data` 的关键字段 |
| --- | --- |
| `add` / `upgrade` | `name` / `version` / `state`（`enabled` / `inactive`）/ `source{kind,ref,path,vendor}` / `digest` / `api` / `capabilities[]` / `entry{id,enabled}` / `probe`（`ok` / `skipped` / `failed`） |
| `remove` | `name` / `removed_versions[]` / `entry_removed`（bool） |
| `list` | `home` / `plugins[]`：`name`、`active`、`installed[]`、`entry{id,enabled}`、`source`、`signature`、`state`（`enabled` / `disabled` / `inactive` / `broken`）、`last_failure` |
| `enable` / `disable` | `name` / `enabled`（bool）/ `probe` |
| `doctor` | `home` / `findings[]`（`severity`、`code`、`plugin`、`version`、`path`、`message`）/ `tools{wkg}` / `lock_version` |
| `search` | `query` / `results[]`：`name`、`description`、`versions[]`（`version`、`source`、`digest`、`api`、`capabilities`、`published_at`、`index`） |
| `info` | `name` / `installed`（bool）/ `active` / `index_versions[]` / `source` / `api` / `capabilities` / `description` |
| `index add/remove/list` | `sources[]`：`id`、`url`、`added_at`、`cache{path,age_seconds,stale}` |
| `pack` | `path` / `size` / 载荷摘要 / `manifest{name,version,digest}` |
| `publish` | `ref` / `digest`（工具报的 manifest digest）/ 载荷摘要 / `index_entry`（可直接贴进索引的 JSON 对象） |

### 7.3 错误码、退出码与转译表

**退出码（固定，脚本可依赖）**：

| 码 | 含义 |
| --- | --- |
| 0 | 成功（含幂等：该版本已装） |
| 1 | 用户取消 / 内部错误 |
| 2 | 用法错（参数缺失、未知子命令、`version_required`、`source_unresolved`、非交互缺 `--yes`） |
| 3 | 未安装（`not_installed` / `version_not_installed`） |
| 4 | 校验不通过（摘要 / 包结构 / 保留名 / 清单 / api / 接口 / 能力） |
| 5 | 来源不可达或工具不可用（网络、registry、`wkg` 缺失、版本不符、非 0 退出） |
| 6 | 已落盘但启用失败（探针失败 / 超时） |
| 7 | 状态冲突（锁被占、`digest` 冲突、锁 / 条目文件解析不了） |
| 8 | `doctor` 发现不一致 |

**CLI 错误码（`plugin.*`，不进 `cordis-core::ErrorCode`，D-M5-20）**：

| 码 | 退出 | 触发 | 消息必须包含 |
| --- | --- | --- | --- |
| `plugin.usage` | 2 | 参数不合法 | 正确用法一行 |
| `plugin.version_required` | 2 | 没给版本又没索引 | 提示用 `name@version` 或 `--source` |
| `plugin.source_unresolved` | 2 | 有名字和版本但找不到来源（没索引、没 `--registry`、没 `--source`） | 三条来源入口各给一行 |
| `plugin.not_installed` | 3 | `remove` / `enable` / `disable` 对没装的插件 | 插件名 |
| `plugin.version_not_installed` | 3 | `remove <name>@<ver>` 版本不在 | 插件名 + 已装版本列表 |
| `plugin.digest_mismatch` | 4 | 载荷 sha256 ≠ 清单 `digest`（或索引预检不符） | 期望值 + 实际值 + 来源 |
| `plugin.manifest_mismatch` | 4 | 落盘清单的摘要 / name / version 与锁不一致 | 两个值 + 路径 |
| `plugin.package_invalid` | 4 | 组件里没有 / 有多个 `cordis.manifest` 段；清单不是合法 UTF-8；超大 | 文件 + 实际找到的段名 |
| `plugin.name_reserved` | 4 | 插件名撞保留名 | 名字 + 保留名表 |
| `plugin.source_unreachable` | 5 | `wkg oci pull` 失败（网络 / 认证 / 404） | ref + 工具 stderr 前 3 行 + 离线入口提示 |
| `plugin.index_unreachable` | 5 | 抓索引失败（且无缓存） | url + 原因 |
| `plugin.index_invalid` | 5 | 索引整份解析不了 / 版本不支持 | url + 原因 |
| `plugin.tool_missing` | 5 | `wkg` 不在 PATH | 工具名 + 需要的版本线 |
| `plugin.tool_version` | 5 | `wkg` 版本不在支持的线 | 实际版本 + 期望线 |
| `plugin.tool_failed` | 5 | 工具非 0 且不属于已知类别 | 工具名 + 退出码 + stderr 前 3 行 |
| `plugin.activation_failed` | 6 | 探针失败（附 `cause` = M4 的 `wasm.*` 码） | 版本 + 原因 + 旧版仍在服务（升级时） |
| `plugin.probe_timeout` | 6 | 探针 30 s 没收敛 | 版本 + 超时秒数 |
| `plugin.state_conflict` | 7 | 另一个 `rscordis` 持锁 / 同名 entry `id` 行冲突 | 谁占着 + 怎么办 |
| `plugin.digest_conflict` | 7 | 同 `name@version` 已装但内容不同 | 已装摘要 + 新摘要 |
| `plugin.lock_broken` | 7 | `cordis.lock` 解析不了 / 版本不支持 / 指针悬空 | 文件 + 行号或字段 |
| `plugin.entries_broken` | 7 | `plugins.yaml` 解析不了 / 有 loader 不接受的值 | 文件 + 位置 |
| `plugin.store_missing` | 8（`doctor`）/ 解析期失败 | 锁里有版本但目录 / 清单 / 组件缺 | 路径 |
| `plugin.store_orphan` | 8（`doctor`） | 目录里有版本但锁里没有 | 路径 |
| `plugin.entry_broken` | 8（`doctor`） | 托管 entry 引用未装插件 / 无 active | 行 id |
| `plugin.vendor_mismatch` | 8（`doctor`） | `vendor.lock` 与 `vendor/` 不一致 | 名字 + 两个摘要 |
| `plugin.internal` | 1 | 兜底 | 原因 |
| `wasm.*` | 4 | M4 的清单 / api / 接口 / 能力 / 组件校验失败（原码透出） | M4 原消息 + 一句"这一条来自 M4 的加载前校验" |

**转译表（工具 / M4 的结论 → 用户看到的）**：

| 来源 | 原始表现 | CLI 码 | 用户看到的关键信息 | 原始输出（仅 `--verbose` 可见） |
| --- | --- | --- | --- | --- |
| `wkg` 不在 PATH | spawn `NotFound` | `plugin.tool_missing` | "需要 `wkg` 1.x；装好后重试；离线可用 `--offline` + 本地文件" | 无 |
| `wkg oci pull` 退出非 0 | exit ≠ 0 | `plugin.source_unreachable` | ref + stderr 前 3 行 + "离线可用：本地单文件 / vendored" | 完整 stderr |
| `wkg oci pull` 没落成文件 / 落了多个 | 文件断言失败 | `plugin.package_invalid` | 期望"恰好一个 `.wasm`" | 目录清单 |
| 组件里没有 `cordis.manifest` 段 | `wasmparser` 遍历结果 | `plugin.package_invalid` | 文件 + "不是 cordis 插件包（缺清单段）" | 段名列表 |
| `wkg oci push` 退出非 0 | exit ≠ 0 | `plugin.tool_failed` | ref + stderr 前 3 行 | 完整 stderr |
| 载荷 sha256 与清单不符 | 本地计算 | `plugin.digest_mismatch` | 期望 `sha256:…`、实际 `sha256:…` | 无 |
| 清单字段非法 / 未知字段 | `wasm.manifest` | `wasm.manifest` | 原消息（含路径、字段、期望值） | 无 |
| api 范围不覆盖宿主 | `wasm.api_version` | `wasm.api_version` | 插件要求范围 + 宿主契约版本 `0.1.0` | 无 |
| 组件 import 宿主不认识 / 宿主不提供的接口 | `wasm.interface_missing` | `wasm.interface_missing` | 接口全名 + "rscordis 本期只提供 log / timer / effect / event 四个能力接口" | 无 |
| 清单没声明组件用到的能力 | `wasm.capability_denied` | `wasm.capability_denied` | 缺哪个能力词、在哪一步 | 无 |
| 服务接口签名约定不满足 | `wasm.interface_unsupported` | `wasm.interface_unsupported` | 原消息 | 无 |
| 组件字节不是合法 component | `wasm.artifact` | `wasm.artifact` | 原消息（wasmtime 摘要） | 无 |
| 探针 phase 落 `Failed` | 探针 | `plugin.activation_failed` + `cause` | 版本 + `cause` 码 + 原因 + "旧版仍是 active / entry 未启用" | 探针日志 |
### 7.4 分发工具接入（`wkg` 适配器）

```rust
// crates/rscordis/src/tools/mod.rs（签名示意；实现细节归实施）
pub trait Transport {
    fn pull(&self, reference: &str, into: &Path) -> Result<PathBuf, ToolError>;   // 落成恰好一个 .wasm，返回路径
    fn push(&self, reference: &str, component: &Path) -> Result<PushedArtifact, ToolError>;
}
pub struct ToolError { pub kind: ToolErrorKind, pub exit: Option<i32>, pub stderr: String }
pub enum ToolErrorKind { Missing, VersionUnsupported, Failed, Timeout }
```

**argv 形态（只用参数数组，不经 shell；超时 120 s；stdout / stderr 全量捕获、截断后进错误消息）**：

| 动作 | 命令 |
| --- | --- |
| 拉包 | `wkg oci pull <ref> -o <dir>/<name>.wasm`（拉完断言目录里**恰好一个** `.wasm`） |
| 推包 | `wkg oci push <ref> <file.wasm>`（可选 `--annotation key=value`，本期不用） |
| 版本检查 | `wkg --version`（启动时一次，结果进 `doctor` 与 `--verbose`） |

**工具查找**：`CORDIS_WKG` 环境变量指定绝对路径，否则在 `PATH` 上找。找不到 → `plugin.tool_missing`（退出 5）。**本仓库不下载、不捆绑工具**（谁装见 11.4 的 U-M5-07）。

**凭证**：`wkg` 自己读它的配置（`wkg config` / docker config）；本仓库不读、不存、不打印凭据。

**为什么只有 `wkg`（没有 `oras` / `cosign`）**：v1.1 改成单组件后，wkg 一个工具就能推拉；签名按需求方决定本期不做。适配器接口是给"以后换工具 / 加签名"留的：若 wkg 将来支持任意 artifact 层或自带 verify（wasm-pkg-tools issue #171 的方向），只换 `Transport` 实现；**命令面、包格式、锁、验收口径都不变**。

**`wkg` 的位置说明**：它不只是"插件安装器"，也是 guest 构建链的工具（`wkg wit build` / `wkg wit fetch`）。本方案只用它的 `oci` 子命令（不引 `wkg.toml` / `wkg.lock`，不走"包名 `namespace:package@version`"那套）。
### 7.5 宿主侧接口（解析器与探针）

```rust
// crates/rscordis/src/host/store_resolver.rs（签名示意）
pub struct StoreResolver { /* inner: Rc<dyn PluginResolver>, wasm: Rc<WasmResolver>, store: Rc<StoreContext> */ }
impl PluginResolver for StoreResolver {
    fn scope_of(&self, base: &Path) -> ScopeKey;              // 委派给 inner
    fn resolve(&self, scope: &ScopeKey, name: &str) -> Result<Rc<dyn PluginFactory>, ResolveError>;
}
// crates/rscordis/src/probe.rs
pub fn probe(dir: &Path, config: ConfigValue) -> Result<ProbeOutcome, CordisError>;
```

- `StoreResolver::resolve`：`name` 是裸名（无 `/`、无 `\\`、不以 `cordis:` 开头）且 `cordis.lock` 有该名的 `active` → 拼 `<home>/plugins/<name>/<active>/` → `wasm.load(dir)`（`WasmResolver::load` 是 `pub`，直接复用）；否则委派 `inner`（`StaticResolver` → 路径解析）。错误映射见 5.4。
- 解析器**每进程读一次锁**（启动时），**不在每次 resolve 时读盘**（同一次启动里锁不该变）。
- 探针复用 5.6 的 `probe`；**不动** `WasmResolver` / `WasmPluginFactory` 的任何代码。

### 7.6 原子性、幂等与并发

| 规则 | 内容 |
| --- | --- |
| 写文件 | 一律"同目录临时文件 → `fsync` → `rename`"；不就地改 |
| 提交顺序 | ① store 版本目录 rename 进去 → ② 写 `cordis.lock`（记 `installed`，**第一个提交点**）→ ③ 探针 → ④ 写 `cordis.lock`（记 `active` / `previous` / `last_failure`，**第二个提交点**）→ ⑤ 写 `plugins.yaml`（entry 行） |
| 崩溃后果 | 只会出现"锁里有、条目没有"（`doctor` 报"已装未启用"）或"目录里有、锁里没有"（`plugin.store_orphan`）；**不会**出现"条目指向锁里没有的版本"，除非人手工改过文件 |
| 不改写 | 不自动修任何文件（`doctor` 只报）；不自动清理 `store_orphan`；不自动回滚指针 |
| 幂等 | `add` 同 `name@version` 且摘要相同 → 退出 0、不写任何文件、输出 `already installed`；摘要不同 → `plugin.digest_conflict`（退出 7） |
| 并发 | 写命令取 `<home>/.lock` 的排他锁（`fs2`）；取不到 → `plugin.state_conflict`（退出 7，消息给持锁进程 pid）。读命令（`list` / `search` / `info` / `index list` / `doctor`）不持锁 |
| 幂等边界 | `remove` 对没装的插件 → `plugin.not_installed`（退出 3，不做任何改动）；`disable` 对已停用 → 退出 0；`enable` 对已启用 → 退出 0 + 探针 |

## 8 关键流程

### 8.1 `add`

| 步 | 做什么 | 失败 → 退出码 |
| --- | --- | --- |
| 1 | 解析 `<spec>`（7.1 的顺序）；校验保留名 | `plugin.usage` / `plugin.version_required` / `plugin.source_unresolved` / `plugin.name_reserved` |
| 2 | 取 `.lock` 排他锁，清掉自己的 `.tmp/<op>`，建新暂存目录 | `plugin.state_conflict` |
| 3 | 按来源取包：本地 → 读文件或目录；vendored → 按 `vendor.lock` 验整文件 sha256；registry → `wkg oci pull` 到暂存目录 → 断言恰好一个 `.wasm` | `plugin.source_unreachable` / `plugin.vendor_mismatch` / `plugin.package_invalid` / `plugin.tool_missing` |
| 4 | 读包：组件 → 找 `cordis.manifest` 段（单文件 / registry 来源必须有且只有一个）→ 抽出清单；目录来源直接读 `manifest.yaml` | `plugin.package_invalid` / `wasm.manifest` |
| 5 | **摘要**：剥掉 `cordis.manifest` 段后算 sha256，与清单 `digest` 比（目录安装可缺，缺则算并记） | `plugin.digest_mismatch` |
| 6 | 尺寸与清单字段校验（M4 的 manifest 解析；`entry` 越界） | `wasm.manifest` |
| 7 | **静态校验**：`WasmResolver::load(<暂存目录>)`（编译 + api / 事件表 / 接口 / 能力） | `wasm.*`（退出 4） |
| 8 | 幂等：同 `name@version` 已装且摘要相同 → 退出 0；摘要不同 → 冲突 | `plugin.digest_conflict` |
| 9 | **确认**：打印 name / version / source / digest / api / capabilities，读 `y/N` | 用户拒 → 删暂存、退出 1；非 TTY 无 `--yes` → 退出 2 |
| 10 | **提交**：暂存目录（`manifest.yaml` + 组件）rename 到 `plugins/<name>/<version>/`；写 `cordis.lock` 的 `installed`（提交点 1） | `plugin.lock_broken` / `plugin.state_conflict` |
| 11 | **探针**（5.6）：从 store 目录按路径加载 + 起一次；entry 有 `config` 就带上，没有就不写这个键（见 §5.6 第 ⑤ 步） | — |
| 12 | 成功 → 写 `cordis.lock` 的 `active` + 写 `plugins.yaml` 行（`disabled: false`）；失败 → `last_failure` 入锁、行写 `disabled: true`（或保持无行） | 探针失败 → **退出 6**，消息说明"已装未启用" |

要点：

- **1 → 9 之间没有任何 store / lock / entries 的写入**（验收 3 的快照断言）；唯一的写入是 `.tmp/<op>`，拒绝时整目录删除。
- **先锁后条目**：提交点 1 之后即使崩了，也只会看到"已装未启用"（7.6）。
- **探针用的是落盘后的目录**（不是暂存目录）：保证探针与将来宿主要读的是同一份字节。
- **store 里存的是原始组件**（保留 `cordis.manifest` 段），外加抽出来的 `manifest.yaml`——M4 的目录形态不变。
### 8.2 `upgrade` / `--rollback`

**`upgrade <name>[@<ver>]`**（不写版本 = 取索引最新稳定版；写版本 = 换到那个版本，允许降级）：

1. 按 8.1 的 1–10 步装目标版本（它是"另一个版本目录"，**旧版本目录一律不动**）；
2. 把 `active` 的旧值记成 `previous`；
3. 探针（新版本）；
4. 成功 → `active = 新版本`、`previous = 旧 active`、`last_failure` 清掉、entry 行保持启用；**退出 0**；
5. 失败 → `active` 不动、`previous` 不动、`last_failure = 新版本`、entry 行保持原状态；**退出 6**，消息含 `cause`（验收 9）。

**`upgrade <name> --rollback`**（验收 10）：

1. 读 `previous`；没有 → `plugin.state_conflict`（退出 7，"没有可回滚的版本"）；
2. 探针对 `previous` 的目录（防止"上一版本身也坏了"）；
3. 成功 → 交换 `active` 与 `previous`（`previous` 记回刚才那一版，这样还能再切回去）；entry 行保持启用；**退出 0**；
4. 失败 → 不动，退出 6。

**为什么 `--rollback` 不是新子命令**：七条必需子命令里已经有一条 `upgrade`，"换成上一版"是 `upgrade` 的一个目标版本选择；加子命令会把命令面从 7 条变成 8 条，与需求第 2 章"七条子命令"的数字不一致。

**版本并存的口径**：`plugins/<name>/` 下可以同时有多份版本目录；`active` 只有一个；`remove <name>` 才全清。**不做自动清理**（"上次装的版本"是回滚的凭据，自动删就等于断了回滚路）。

### 8.3 `remove`

`remove <name>`：① 读锁与 `plugins.yaml`；② 没有这个插件 → `plugin.not_installed`（退出 3，不改任何东西）；③ 删 `plugins/<name>/` 整目录；④ 删锁里的整个 `name` 条目；⑤ 删 `plugins.yaml` 里对应行；⑥ 输出"删了什么、还剩什么"（版本数、entry 行、锁条目三处 residue = 0）。**退出 0**。

`remove <name>@<version>`：只在版本不是 `active` 时允许；是 `active` 且没有 `--force` → `plugin.state_conflict`（退出 7）。带 `--force`：删目录 + 删锁条目 + 若 `active` 就是这个版本则退到 `previous`（或清空），entry 行不动（它按名引用，名字还在）。

**运行中的宿主**：`remove` 不检查也不终止正在跑的宿主进程（没有跨进程协议，不做 pid 文件）；被删的文件在运行中的进程里已加载，下一次启动才消失。**这一点要在 `list` 与文档里说清**（"改配置 / 装 / 卸都在下一次启动生效"）。

### 8.4 `enable` / `disable`

| 命令 | 前置 | 动作 | 备注 |
| --- | --- | --- | --- |
| `disable <name>` | 插件已装 | 把 `plugins.yaml` 该行 `disabled` 置 `true`（没有行则补一行 `disabled: true`） | 不改锁、不动 `active`；已停用 → 退出 0 |
| `enable <name>` | 插件已装；有 `active` 版本（没有则取 `installed` 里最新的） | 先探针；通过 → 写 `active`（如需要）与 `disabled: false`；失败 → 退出 6，行保持停用 | 不通过探针不让启用（D-M5-07） |

验收 12 的"被停的包还在、entry 还在（标停用）"= 目录与 `plugins.yaml` 行都在、`disabled: true`；`list` 的 `state` = `disabled`。

### 8.5 `list`

数据源：`cordis.lock` + `plugins.yaml` + `plugins/` 目录 + 索引缓存（`--all` 时显示未装的索引条目）。`state` 判定顺序：锁里有且 `active` 指向的目录缺 / 清单坏 → `broken`；有 entry 行且未停用 → `enabled`；有行且停用 → `disabled`；无行 → `inactive`。人读表按 `name` 升序；`--json` 见 7.2。`list` **不写任何文件**、不持锁、不出网（除非 `--all` 触发索引抓取，此时 `--offline` 用缓存）。

### 8.6 `doctor`（只报不改）

**判据清单（每条 = 一个 finding）**：

| # | 检查 | 码 | 级别 |
| --- | --- | --- | --- |
| D1 | `cordis.lock` 能解析、`lock_version` 支持、数组写法合法 | `plugin.lock_broken` | 错误 |
| D2 | 每个 `installed` 版本都有 `plugins/<name>/<version>/` 目录，且清单与 `entry` 组件都在 | `plugin.store_missing` | 错误 |
| D3 | `sha256(载荷) == lock.digest` | `plugin.digest_mismatch` | 错误 |
| D4 | `sha256(manifest.yaml) == lock.manifest_sha256` | `plugin.manifest_mismatch` | 错误 |
| D5 | 清单可解析，`name` / `version` 与锁一致，`api` / `capabilities` 与锁一致 | `plugin.manifest_mismatch` | 错误 |
| D6 | `WasmResolver::load(dir)` 通过（编译 + api + 接口 + 能力，按当前宿主） | `wasm.*` | 错误 |
| D7 | `active` / `previous` 指向 `installed` 内 | `plugin.lock_broken` | 错误 |
| D8 | `plugins.yaml` 能解析、每行 `name` 是已装插件、同名不重复、`id` 不冲突 | `plugin.entries_broken` / `plugin.entry_broken` | 错误 |
| D9 | 已装版本没有 entry 行（`inactive`） | — | 信息（提示 `enable`） |
| D10 | `plugins/` 下有锁里没有的版本目录 | `plugin.store_orphan` | 警告 |
| D11 | `cordis.yaml` 里指向路径 / 指向未装名的 entry（手工装法） | — | 信息（`entry.unmanaged`） |
| D12 | 索引缓存可解析；超过 7 天标 `stale` | — | 信息 / 警告 |
| D13 | `vendor.lock` 与 `vendor/` 一致 | `plugin.vendor_mismatch` | 警告 |
| D14 | `wkg` 存在性 + 版本线 | `plugin.tool_missing` / `plugin.tool_version` | 警告（本地形态不需要工具） |
| D15 | `.tmp/` 有残留 | — | 信息 |
| D16 | `host.yaml` 能解析 | `plugin.usage` | 错误 |

**输出**：每条 finding 一行（`severity code plugin version path message`），外加一段 `tools{wkg}` 与锁版本。`--json` 见 7.2。**退出码**：有"错误"级 finding → 8；只有警告 / 信息 → 0。**不改任何文件**（`doctor` 全程只读），这是验收 13 的判据。

### 8.7 `search` / `info` / `index`

- `search <query>`：拉取（或读缓存）所有索引源，按 `name` 与 `description` 做大小写不敏感子串匹配，输出结果与每条的版本列表；`--json` 给 7.2 的 `results[]`。**抓取失败**：有缓存用缓存（标 `stale`，程序仍成功，退出 0）；无缓存 → 退出 5（`plugin.index_unreachable`），并列出仍可用的源。
- `info <name>`：先看已装（锁 + store），再看索引；输出已装版本、`active`、entry 状态、索引里的版本列表 / 来源 / 兼容范围 / 能力 / 描述。**验收 18 的读取入口**。
- `index add <url> --name <id>`：写 `index-sources.yaml`（`id` 唯一）；顺手抓一次填缓存（失败只告警）；`index remove` 删条目与缓存；`index list` 列源与缓存年龄。`--offline` 下 `index add` 只登记不抓取。

### 8.8 `pack` / `publish`

**`pack <dir> -o <file>`**：① 读 `<dir>/manifest.yaml` + `entry` 组件（与目录安装同一读取规则）；② 算**载荷摘要**（目录形态没有清单段，等价于 `sha256(组件)`）；③ 清单缺 `digest` → 把算出来的值写进**包内**清单（源目录的 `manifest.yaml` 不改）；清单有但与载荷不符 → `plugin.digest_mismatch`；④ 用 `WasmResolver::load(dir)` 做一遍静态校验（打包前就拦住坏包）；⑤ 用 `wasm-encoder` 在组件**末尾追加** `cordis.manifest` 段（payload = 清单字节）；⑥ 写 `<name>-<version>.wasm`；⑦ 输出 `path` / `size` / 载荷摘要 / `manifest{name,version,digest}`。

**`publish <dir|file> --ref <ref>`**：① 目录 → 先 `pack` 到临时文件；② `wkg oci push <ref> <file.wasm>`；③ 输出 `ref`、载荷摘要、工具报的 manifest digest（`wkg oci push` 会打一行 `digest: sha256:…`，那是 artifact 的 digest，不是载荷摘要）、以及一段**可直接贴进索引的 JSON**（`index_entry`）；④ **索引登记是发布者的事**（写进他们自己的 `index.json` 并托管）；本命令不替他们上传索引。

**签名本期不做**：`publish` 没有 `--sign`。后期补的时候按 WASI 发布流程的做法——`wkg oci push` 之后 `cosign sign --yes <ref>@<digest>`（按 artifact digest 签），安装侧再加 `cosign verify`（U-M5-08）。

**为什么 embed 放在最后一步**：摘要定在载荷上，嵌入之前算、嵌入之后不再改字节；任何后续重编码都会让摘要对不上（5.3 的"重编码"行）。
### 8.9 宿主启动与加载

见 5.5 的十步。补充两条：

- **entry 的加载失败不拖垮宿主**：某条 entry 解析失败 / 激活失败，按 M4 的 entry 报错口径在该 entry 上留 `Failed`（消息里带 entry id 与 `plugin.*` / `wasm.*` 码），其余 entry 照常起（验收 6 的"宿主仍正常启动"）。**宿主进程本身**只在 `cordis.lock` 读不了、`cordis.yaml` / `plugins.yaml` 都读不了这类"启动前置"失败时退出非 0。
- **托管插件的日志**沿用 M4：`[info] wasm:helloworld name=helloworld instance=1 phase=Active` 之类；rscordis 只加一行启动清单（`entry` / `name` / `version` / `dir`）。

### 8.10 异常路径表（需求第 4 章 9 行 + 本方案补的）

| 情况 | 期望行为 | 用户看到 | 退出码 |
| --- | --- | --- | --- |
| 摘要与清单不符 | 拒绝安装，store 与锁不动 | 哪一步、哪个包哪个版本、期望值与实际值 | 4 |
| 组件接口不兼容 | 拒绝 | 缺哪个接口 | 4 |
| api 兼容范围不满足 | 拒绝 | 插件要求范围与宿主版本 | 4 |
| 缺能力（清单没声明 / 宿主没有） | 装载前拒绝，不启用 | 缺哪项能力、在哪一步被拦 | 4 |
| registry 不可达 / 超时 | 安装失败，不留半截状态（暂存目录删除） | 是网络还是地址问题 + 离线入口提示 | 5 |
| 空数据：一个插件都没装 | `list` 空列表 + 一句说明；`doctor` 报"无可检查项"（退出 0） | 空表 + 说明 | 0 |
| 同一版本再装一次 | 幂等：报告已装、不重复落盘、不改锁 | "已安装该版本" | 0 |
| 对没装的插件 `remove` | 报错、不改任何状态 | "未安装" | 3 |
| entry 与插件目录 / 锁对不上 | `doctor` 报出那一项，不自动改；启动时按 M4 的报错口径指出是哪个 entry | 对不上的条目与错误 | 8（doctor）/ 宿主按 entry 报 Failed |
| **探针失败（本方案补）** | 已装未启用；升级时旧版继续 active | 版本 + `cause` + "旧版仍在服务" | 6 |
| **依赖工具缺失 / 版本不符（本方案补）** | 不动任何状态 | 工具名 + 需要的版本线 | 5 |
| **并发写（本方案补）** | 后来者不动任何状态 | "另一个 rscordis 正在操作这个 home" + pid | 7 |
| **`--offline` 下需要网络（本方案补）** | 立即失败，不重试 | "已开启 --offline" + 离线入口 | 5 |

**签名（无效 / 缺失）那一行本期不做**：验收 5 挂起，见 11.5。

## 9 部署与接线（顺序、依赖、前置条件，不是排期）

### 9.1 依赖与 pin

| 依赖 | 用在哪 | pin 口径 |
| --- | --- | --- |
| `wkg`（外部二进制） | 拉 / 推组件 | 1.x 线；实施时把实际版本写进 `docs/plugin-distribution.md` 与 `doctor` 的输出；版本不符在验收前对齐 |
| `wasmparser` / `wasm-encoder` | 读 / 写 `cordis.manifest` 自定义段；算载荷摘要 | 0.x（与 wasmtime 同代）；pin 到次版本，升级走独立工单（验收 = 载荷摘要用例全绿） |
| `wasmtime`（既有） | 组件编译 | **不动**（`=52.0.0`，`cordis-wasm` 里；M5 不碰） |
| `clap` | 命令面 | 4.5.x（derive） |
| `serde` / `serde_json` | 索引 / `--json` / `host.yaml` | 与仓库现有版本同线 |
| `sha2` | 本地摘要 | 0.10.x |
| `time` | 时间戳（RFC 3339） | 0.3.x |
| `ureq`（rustls） | 索引抓取 | 2.x；只进 `rscordis` |
| `fs2` | `<home>/.lock` 排他锁 | 0.4.x |
| `tokio`（`signal`） | Ctrl-C | 与 `cordis-runtime` 的 tokio 同版本（不新增运行时） |
| 工具链 | — | 不动（`rust-toolchain.toml` 1.100.1）；MSRV 记录不变 |

**约束**：上面这批依赖**只出现在** `crates/rscordis` 与 `crates/cordis-plugin-store`；`cordis-core` / `cordis-loader` / `cordis-runtime` / `cordis-wasm` 的依赖树与锁文件条目不变（门禁断言见 9.2）。**本期没有 `cosign` / `oras` / `tar` 依赖**。
### 9.2 门禁更新（`scripts/check-deps.sh`）

新增断言（与既有 15 条并列；既有断言一条不放宽）：

1. `crates/cordis-core` / `cordis-loader` / `cordis-runtime` / `cordis-wasm` / 5 个插件包的依赖树里**没有** `cordis-plugin-store` 与 `rscordis`（只向下依赖）。
2. `std::fs` / `std::process` / `std::net` 的 grep 白名单加 `crates/cordis-plugin-store/`（只允许 `std::fs`）与 `crates/rscordis/`（三者都允许）；原来"只命中 `crates/cordis-runtime/`"的那一条改成三条断言（核心 / loader 仍不碰；新 crate 可以）。
3. `cordis-plugin-store` 的依赖树里**没有** tokio / wasmtime / `ureq` / `clap`（数据层不背运行时与网络）。
4. `rscordis` 是 `wasmtime` 与 `reqwest` / `ureq` 唯一的新入口；`cargo tree -p cordis-core` / `-p cordis-loader` 的 wasmtime 断言照旧（AC-09 的脚本 `check-ac09-kernel-zero-specialization.sh` 不用改：它只看 `cordis-core` / `cordis-loader`）。
5. `docs/parity.md` 第 11 章的 M5 行为项账本（若采用，见附录 A）：新增 `scripts/check-m5-items.sh`，口径与 M3 / M4 的差集门一致（编号 ↔ 具名用例）。

不改的门禁：`check-parity-items.sh`（M3）、`check-wasm-parity-items.sh`（M4）——M5 不删改它们的编号。

### 9.3 前置条件与顺序（不写时间）

| 序 | 前置 | 为什么在前面 | 缺了会怎样 |
| --- | --- | --- | --- |
| 1 | 需求文档 v1.5 已评审通过（已具备；本期两处口径变更见 11.5 的变更单） | 口径与 18 条验收是判据 | 无法定范围 |
| 2 | 本方案评审通过 | 之后才能拆实施卡 | 拆了要返工 |
| 3 | `wkg` 可在开发机与验收机安装 | 注册来源那条路要用 | 只能验本地形态（验收 2 / 15 判不了） |
| 4 | GHCR 物料与凭据（负责人另开工单，D19 第 9 章第 5 条） | 验收 2 与"真推 GHCR"要用 | 按 D19 第 6 章改本地 / 自建 registry，命令面不变，写清缺什么 |
| 5 | 验收 1 的 helloworld 插件目录（仓库已有 `guest/hello`） | 第一个使用场景的底本 | 用例没有夹具 |
| 6 | 一台能访问 GHCR 的机器 + 一个干净 home | 验收 2 判据 | 只能跑 `#[ignore]` 之外的用例 |

**实施顺序**（依赖关系，不是排期；顺序见附录 C）。
### 9.4 回退与退出

- **未对外发布前**：停用 = 删 `crates/rscordis` 与 `crates/cordis-plugin-store`、回退 `manifest.rs` 的三个字段、恢复 `check-deps.sh`。内核 / loader / wasm 一行未改，所以"停用分发面"零成本（D19 第 8 章）。
- **已装插件的退路**：`plugins/<name>/<version>/` 里仍是"清单 + 组件"的标准形态；去掉 CLI 后，宿主可以手工在 `cordis.yaml` 里写一条 `name: <绝对路径>` 的 entry 继续跑（M4 路径解析还在）。**这是"内核零特化"给的退路，也是本方案不改 M4 解析器的回报。**
- **已发布包**：在 `docs/plugin-distribution.md` 写明弃用，并保留 GHCR 上的包不删（删了也未必真消失，D19 第 5 章的代价 2）。
- **Kill criteria（issue 原文）**：若市场 / 第三方分发不是实际需求，只保留本地文件安装，停止建设索引与治理层。触发与否由负责人判；本方案的第二档形态 = 保留 `add/remove/list/enable/disable` 的本地与 vendored 路径，停 `search/info/index`、`publish` 与注册来源；命令面与锁格式不变（已装的东西照样能读）。

## 10 可观测性

### 10.1 日志（stderr）

- 一行一步，固定前缀与字段（脚本可切）：
  `[rscordis] step=<resolve|fetch|verify-digest|unpack|validate|confirm|commit|probe|activate|remove|doctor> plugin=<name> version=<v> result=ok|fail code=<code> ms=<n>`
- 只在 `--verbose` 里加工具原始输出（截断：每工具最多 20 行、每行 300 字符）与文件路径细节。
- **不记**：registry 凭据、`WKG_OCI_*` / docker config / OIDC 令牌环境变量（只记规则 id 与命中与否；本期无 `trust.yaml`）。
- 宿主进程的日志沿用 M4（`[info] wasm:<name> … phase=Active`）；rscordis 加两行：启动清单（`entry` / `name` / `version` / `dir`）与退出时的关停摘要（`active` 实例数 / 残留登记数）。
- 探针的日志默认只留摘要（避免把一次"试跑"的输出混进正式日志），`--verbose` 给全文。

### 10.2 机器面（stdout）

- `--json` 的外壳与字段见 7.2：`{"schema":1,"command":…,"ok":…,"data":…,"findings":[],"errors":[]}`；
- **schema 1 是本期的兼容承诺**：字段只增不删；增字段不改 `schema`；`code` 字符串是稳定标识（7.3 的表）。
- 退出码表是第二层机器面（7.3）。
- 失败时失败信息在 `errors[]` 里也有一份（人读走 stderr、机器读走 stdout），两者同一份数据。

### 10.3 `doctor` 是健康面

没有服务端可抓指标（单用户 CLI），所以"这个 home 现在健康吗"由 `doctor` 回答：8.6 的 D1–D16 是**稳定的检查号**，`doctor --json` 的 `findings[]` 是机器面，退出码 0 / 8 是判定。`doctor` 不写文件、不出网（除非 `--all` 触发索引抓取）。`--fast` 跳过 D6（逐个组件编译），只做结构、摘要与条目检查。

### 10.4 本期不做

- 不做 metrics / 埋点 / 遥测上报（没有服务端，不做漏斗）；
- 不做时间序列或使用统计（需求的指标都是验收当次可观察的量，3.2）；
- 不做日志轮转（CLI 一次性的日志，宿主日志由宿主的 sink 管，沿用 M4）。

## 11 假设、风险与未决

### 11.1 假设（每条带证伪方式）

| 编号 | 假设 | 证伪方式 |
| --- | --- | --- |
| A-1 | GHCR 能接收 `wkg oci push` 的组件（含我们追加的自定义段）并能按 tag / digest 拉回 | 验收 2 跑一遍；不成立按 D19 第 6 章换 registry，或去掉自定义段换方案 |
| A-2 | 目标机器能装 `wkg` 1.x | 干净机器上 `doctor` 的 D14；不成立 → U-M5-07 要定"谁带工具" |
| A-3 | `wkg` 的 `oci push/pull` 对带自定义段的组件不做破坏性处理（不重编码、不丢段） | 发布后立刻 pull 回来比对载荷摘要与段；不一致 → 改用"清单是文件"的方案（走变更单） |
| A-4 | 探针能反映真实宿主的启动失败（同二进制、同 Contract、同限额） | 验收 9 的 v2 trap 夹具；不一致 → 探针改成"起完宿主再判"或降为提示 |
| A-5 | 本期插件不依赖宿主自定义服务 / 事件（契约面为空） | 装一个带服务的插件被拒；若这是常态需求，另立需求（不是 bug） |
| A-6 | 包与清单的体量在 5.3 的上限内（组件 ≤128 MiB、清单 ≤64 KiB） | 实测 helloworld 组件约 10 万字节 |
| A-7 | 一个 home 只被本机的一个 `rscordis` 进程写（无跨机共享 home） | 并发锁只能防本机；出现共享 home → 需要分布式锁，另立需求 |
| A-8 | **本期不设"来源可信"**：使用者默认信任自己配置的 registry / 索引 | 这是需求方 2026-12-23 接受的本期取舍；后期签名补回 |
### 11.2 风险与缓解

| 风险 | 影响 | 缓解 |
| --- | --- | --- |
| **本期没有来源认证**（没有签名，谁都能往一个可写仓库推并让内容自洽） | 供应链信任只能靠"你信任哪个 registry" | 需求方已决定本期接受；写进文档；建议只从自控 registry / 受控索引装；后期按 U-M5-08 补签名（锁与摘要不用迁移） |
| `wkg` 对带自定义段的组件做了重编码 / 丢段 | 载荷摘要对不上、清单丢了 | A-3 的发布后自检；演示与验收都跑一遍 pull-verify；不成立就退回"清单是文件"的方案 |
| 重编码让摘要失效（我们自己或发布者跑了 `wasm-tools`） | 装不上 / `doctor` 报不一致 | embed 是发布流程最后一步；`doctor` 报期望值 / 实际值；文档写明 |
| `wkg` 版本漂移 | 拉取行为变化 | pin 次版本线 + `doctor` 报版本 + 适配器隔离 |
| 探针误伤"要配置才能起"的插件 | 装完没启用，用户以为失败 | 状态区分"已装未启用"+ 失败原因 + `--no-probe`；`enable` 后再探针 |
| 依赖面积（`wasmparser` / `ureq` + rustls / `clap`）使 `rscordis` 二进制变大 | 发布体积 | 只在 `rscordis`；门禁断言核心树不变；索引抓取器可退成 `curl` 适配器替代 `ureq` |
| `doctor` 的 D6 要逐个编译组件 | 插件多时慢 | `--fast` 跳过 D6；默认仍做 |
| 跨平台（Windows 路径 / 锁 / 权限） | 验收机可能是 Linux，Windows 出问题 | 本期验收只在 Linux；代码里不写死 `/` 分隔符；Windows 不承诺验收 |
| GHCR 凭据批不下来 | 验收 2 判不了 | 按 D19 第 6 章改本地 / 自建 registry 端到端，命令面与锁不变，报告写清缺什么 |
| `cordis.lock` / `plugins.yaml` 被人手工改坏 | 宿主起不来 | 锁坏 → 逐 entry 报 `plugin.lock_broken`（宿主仍起）；`doctor` 只报不改；不做自动修复 |
### 11.3 退出 / 反转信号

- **反转信号 1**：验收 4 / 13 的载荷摘要规则被证明不成立（`wkg` 会重编码，或团队不接受"摘要不含清单段"这条规则）→ 把 `digest` 从清单挪到索引 / ref / 锁，验收 4 / 14 的判定口径随之改（变更单）。
- **反转信号 2**：探针把多数正常插件误判成起不来 → 关探针闸门（降为提示），启用不再依赖探针；届时验收 9 改为"重启宿主后旧版仍在 + 错误可见"（要改验收口径 → 变更单给 pm）。
- **反转信号 3**：供应链要求"必须能拒一个签名无效的包"回来 → 按 U-M5-08 补签名（清单 `signature` 字段、`trust.yaml`、`Signer` 适配器、验收 5 复活）。
- **反转信号 4**：全量做完没人用 → 按 Kill criteria 第二档收窄（9.4），保留本地与 vendored，停索引与发布面。
### 11.4 未决与拍板点（每条有主、有默认）

| 编号 | 要定什么 | 谁定 | 默认（本方案） | 换方案的代价 |
| --- | --- | --- | --- | --- |
| U-M5-01 | 包搬运用 `wkg` CLI（已定） | 需求方 | 已定（2026-12-23） | — |
| U-M5-02 | **签名 / 验签后期何时补** | 负责人 | 本期不做；补时按 U-M5-08 的清单 | 补得晚 = 这段时间没有"谁发的"这层；补时不改锁、不改包格式 |
| U-M5-03 | 本地来源的摘要由本仓库算（1.3.2） | PM / 需求方 | 接受 | 若不接受：验收 4 / 14 判不了 |
| U-M5-04 | `.cwasm` 预编译缓存做不做 | 负责人 | 不做（PRD 明写可选） | 另立需求；不影响本期验收 |
| U-M5-05 | `config_schema` 是否接装载期配置校验 | PM / CTO | 不接（本期只解析与展示） | 接它要改 M4 的加载前校验，另立需求 |
| U-M5-06 | 默认 registry 的组织与命名空间 | 负责人 | `ghcr.io/<org>`，具体值在 GHCR 物料单里定；`host.yaml` 可改 | 不影响任何验收 |
| U-M5-07 | `wkg` 谁装（使用者自装 vs 宿主发行包带） | 负责人 | 使用者自装 + `doctor` 检查 + 错误里给安装提示 | 若要求宿主自带：发布包要带 wkg，体积与许可要处理 |
| U-M5-08 | **签名 / 验签补回时的形态** | 负责人 / PM | 清单加 `signature` 字段（闭集 `cosign-oci`）、`trust.yaml`（`match` + `identities` / `keys`）、`Signer` 适配器、安装侧 `cosign verify`、验收 5 复活、退出条件 ② 回四类 | 换 Notation 或其它工具只换适配器 |

**拍板方式**：默认值已经写进设计与验收口径；判为"按默认"时本方案不动；换方案走变更单给 PM，并同步改第 3 章的验收落点。

### 11.5 本次口径变更的交接

需求方 2026-12-23 的两条指示（签名 / 验签本期不做；包改成单组件 + `wkg`）会改到需求文档的验收与范围口径，本方案不自行改需求文档，**已开变更单给 PM**：`w_fa047075-dd0a-449b-94a7-4103480f9c2f`。要改的条目：

1. 第 6 章：**验收 5 删除或标注"后期"**；其余 17 条不动；退出条件 ② 由四类变三类（摘要 / 接口 / 能力）。
2. 第 2 章目标表：四类坏插件 `4/4` → 三类 `3/3`。
3. 第 7 章指标表：同上（"退出条件 ② 的四类失败" → 三类）。
4. 第 5 章范围项 1：九个清单字段 → 去 `signature`（后期）；`digest` 保留但语义改为"去掉 `cordis.manifest` 段后其余字节的 sha256"。
5. 第 5 章范围项 5：校验链去掉签名，只剩摘要 + 接口 / api + 能力。
6. 第 4 章主流程 2 与异常表：去掉"签名"两处（或标注后期）。
7. 第 8 章依赖与风险：签名身份、`cosign` 不再是本期前置；`wkg` 一个工具。
8. 第 5 章"不另起插件格式"那条：澄清"分发形态是单个 component、清单在自定义段里，落盘形态仍是 `manifest.yaml` + 组件"。
## 附录 A · 要同步的文档与改法（实施段做，本单不改仓库文档）

| 文档 | 改什么 |
| --- | --- |
| `docs/tech/m5-plugin-distribution-design-v1.1.md`（新增） | 本方案落库 |
| `docs/plugin-distribution.md` | 去掉"已后置 / 不在目标内"；改成 M5 现状口径：5.2 的宿主侧布局改成 5.2 的 home 布局、5.3 命令面改成 `rscordis plugin …`、5.5 权限模型改成"清单声明即授权，无 `grants.json`"；**包格式一节改成"单个 component + `cordis.manifest` 段 + 载荷摘要"**；发布侧改成 `pack` / `publish`（`wkg`）；签名一节标"后期" |
| `docs/plugins/hello.md` | 第 5 章「装」改成 `rscordis plugin add` 口径（保留"手工装法仍可用"）；第 7 章常见错误加 `plugin.*` 几条；第 10 章「不做什么」更新 |
| `docs/roadmap.md` | `7 / `8 / `11：M5 登记为目标；`8 的"CLI 归各外壳仓库"收窄成"dsh 的 CLI 归 dsh；`rscordis` 归本仓库"（D19 的 D3，附变更注） |
| `wiki/decisions.md` | D19 落档；D14 变更注；未决 5 结案；U-M5-01–08 进 Open（有主有默认） |
| `wiki/modules/plugin-store.md`（新增） | 模块页：home 布局、锁字段、解析器链、`cordis.manifest` 段与载荷摘要规则、doctor 检查表；登记到 `wiki/index.md` |
| `docs/embedding-contract.md` | 新增一节登记 `cordis-plugin-store` 与 `rscordis` 的公开面（`StoreResolver` / `Transport` / `Package` / 锁结构；API 编号顺延） |
| `docs/test-baseline.md` | M5 用例行（附录 D 的 ID 与文件） |
| `docs/parity.md`（建议） | 若沿用差集门：新增第 11 章 M5 行为项账本（17 条本期验收 + 支撑用例编号），配 `scripts/check-m5-items.sh` |
| `AGENTS.md` | 第 2 章目录结构加两个新 crate；第 3 章常用命令加 `cargo test -p cordis-plugin-store -p rscordis`；第 4 章第 4 条不变 |
| `README.md` | Quickstart 加一条 `rscordis` 的安装 + 跑宿主流程 |
| `.github/workflows/ci.yml` | `test` job 加两个 crate 的用例；`wasm` job 不变 |
## 附录 B · 交付物清单与落点

| 交付物 | 落点 |
| --- | --- |
| `rscordis` 二进制（宿主 + 七条子命令 + 支撑命令） | `crates/rscordis/`（`src/main.rs` 为 `[[bin]]`，`src/lib.rs` 给测试用） |
| 数据层（布局 / 锁 / 条目 / 清单段 / 索引 / 检查） | `crates/cordis-plugin-store/` |
| 清单两个可选字段 | `crates/cordis-wasm/src/manifest.rs` |
| `cordis.manifest` 段的读写与载荷摘要 | `crates/cordis-plugin-store/src/package.rs`（`wasmparser` / `wasm-encoder`） |
| 工具适配器（`wkg`） | `crates/rscordis/src/tools/` |
| 宿主接线与 `StoreResolver` | `crates/rscordis/src/host/` |
| 探针 | `crates/rscordis/src/probe.rs` |
| 端到端测试（安装 / 升级 / 回滚 / 离线 / 索引 / GHCR） | `crates/rscordis/tests/`（附录 D） |
| 示例插件的发布与 GHCR 端到端 | `guest/hello`（已有目录）+ 独立的 GHCR 物料工单 + `crates/rscordis/tests/e2e_ghcr.rs`（`#[ignore]`） |
| 门禁 | `scripts/check-deps.sh`（9.2）；可选 `scripts/check-m5-items.sh` |
| 变更单（验收 / 范围口径） | 给 PM 的工单（编号见 11.5） |
| 文档 | 附录 A |

**不在本单交付**：源码改动（本单只出方案）；GHCR 物料申请（负责人另开工单）；`docs/` 与 `wiki/` 的改动（实施段）；签名 / 验签（后期）。
## 附录 C · 实施顺序与依赖（不拆任务、不排期）

```text
1. cordis-plugin-store：home 布局 / 锁 / 条目 / 清单段 / 索引解析（无工具、无 wasmtime）
2. cordis-wasm 的 manifest 两字段（+ 用例）
3. rscordis：host boot + StoreResolver + list（只读路径先通）
4. add / remove / enable / disable（本地目录与本地单文件，无工具）
5. 探针 + upgrade / rollback + last_failure
6. 工具适配器（wkg）+ 注册来源路径 + 假工具用例
7. 索引：index add/list + search / info + 缓存 / --offline
8. pack / publish
9. doctor 全量检查 + --json 输出
10. 门禁 + CI + 文档（附录 A）
11. GHCR 端到端（验收 2；依赖 GHCR 物料）
```

依赖关系：1 → 3 → 4 → 5 → 6 → 7 → 8；2 与 1 可并行；9 依赖 4/5/6；10 依赖 1/3/4；11 依赖 6/8 与 GHCR 物料。

## 附录 D · 测试矩阵

**用例 ID → 文件**（`crates/rscordis/tests/` 与 `crates/cordis-plugin-store/tests/`）：

| ID | 覆盖 | 文件 |
| --- | --- | --- |
| M5-AC01 | 验收 1（本地目录一条命令） | `tests/local_install.rs` |
| M5-AC02 | 验收 2（GHCR，`#[ignore]`，需 `CORDIS_E2E_GHCR=1`） | `tests/e2e_ghcr.rs` |
| M5-AC03 | 验收 3（确认前不落盘；拒绝 / 非 TTY） | `tests/local_install.rs` |
| M5-AC04 | 验收 4（载荷摘要不符） | `tests/verify.rs` |
| —（挂起） | 验收 5（签名）**本期不做** | — |
| M5-AC06 | 验收 6（缺接口，宿主仍能起） | `tests/verify.rs`、`tests/host_boot.rs` |
| M5-AC07 | 验收 7（api 不兼容） | `tests/verify.rs` |
| M5-AC08 | 验收 8（缺能力） | `tests/verify.rs` |
| M5-AC09 | 验收 9（升级到起不来的 v2） | `tests/upgrade_rollback.rs` |
| M5-AC10 | 验收 10（回滚） | `tests/upgrade_rollback.rs` |
| M5-AC11 | 验收 11（`remove` 三处清干净） | `tests/local_install.rs` |
| M5-AC12 | 验收 12（`disable` / `enable`） | `tests/local_install.rs` |
| M5-AC13 | 验收 13（`doctor` 报不一致、不改文件） | `tests/doctor.rs` |
| M5-AC14 | 验收 14（离线本地文件；载荷摘要不符被拒） | `tests/offline.rs` |
| M5-AC15 | 验收 15（私有 registry 来源入锁） | `tests/offline.rs`（工具用假 `wkg`） |
| M5-AC16 | 验收 16（vendored） | `tests/offline.rs` |
| M5-AC17 | 验收 17（两份 home） | `tests/local_install.rs` |
| M5-AC18 | 验收 18（索引 + `search` / `info`） | `tests/index_search.rs` |
| M5-U01 | 七条子命令 smoke（`--json` / 退出码） | `tests/smoke.rs` |
| M5-U02 | 清单段往返：pack → 读回 → 载荷摘要一致；两次 pack 字节相同 | `cordis-plugin-store/tests/package.rs` |
| M5-U03 | 清单段异常：缺段 / 多段 / 超大 / 非 UTF-8 | `cordis-plugin-store/tests/package.rs` |
| M5-U04 | 保留名拒装 | `tests/verify.rs` |
| M5-U05 | 锁往返、版本校验、指针约束 | `cordis-plugin-store/tests/lock.rs` |
| M5-U06 | 条目文件保留 `config`、只改 `disabled` | `cordis-plugin-store/tests/entries.rs` |
| M5-U07 | 索引容错（跳过坏条目、未知字段、大小上限） | `cordis-plugin-store/tests/index.rs` |
| M5-U08 | 工具适配器：缺失 / 版本 / 非 0 / 超时的转译 | `tests/tools.rs`（假 `wkg` 脚本） |
| M5-U09 | 崩溃残留：未登记目录 / 无条目版本只报不修 | `tests/doctor.rs` |
| M5-U10 | 并发写：第二个进程拿不到锁 | `tests/local_install.rs` |
| M5-U11 | 幂等 `add`（同摘要 0、异摘要冲突） | `tests/local_install.rs` |
| M5-U12 | 坏 entry 不拖垮宿主（其余 entry 照常起） | `tests/host_boot.rs` |
| M5-U13 | `doctor` 只读（前后文件哈希一致） | `tests/doctor.rs` |
| M5-U14 | 索引缓存 / 陈旧 / `--offline` | `tests/index_search.rs` |
| M5-U15 | `vendor.lock` 校验（整文件摘要不符被拒） | `tests/offline.rs` |
| M5-U16 | 手工装法（路径 entry）仍可跑 + `doctor` 标未托管 | `tests/host_boot.rs` |

**夹具**：`crates/cordis-wasm/tests/fixtures/{hello,fail-guest,reload-trap,event-guest}`（已有）+ 本方案新增的三类坏包（改载荷摘要 / 缺接口 / api 不兼容）由测试用 `pack` 现场构造；假 `wkg` 放 `crates/rscordis/tests/support/bin/`（`PATH` 前置），只模拟退出码与输出文本——**工具本身的正确性由验收 2 的真实 `wkg` 跑**（不拿假工具当验收证据）。
## 附录 E · 一页决策简报

一页决策简报随方案评审交付（**未入库**）：结论 / 关键取舍 / 需要拍板的 / 最大风险与反转信号。