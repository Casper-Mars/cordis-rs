# 决策档案（ADR 摘要）

正文与讨论在 git log / 飞书；这里只留「决定了什么、能不能退」。

## D1 目标为 Rust 重写 Cordis V4 核心能力 + loader

- 2026-12-17 确认；不逐行翻译 JS，不兼容 JS 插件。
- 可逆度：目标层可调整，但文档/路线图按此推进。

## D2 单线程逻辑运行时

- tokio current_thread + LocalSet；状态 `!Send`；并发靠多 Runtime。
- 可逆度：低——内核语义/测试围绕它建立；改并发需重做 effect/lifecycle 模型（`docs/technical-design.md#单线程逻辑运行时`）。

## D3 两级插件模型

- Tier 1 原生 Rust；Tier 2 动态插件由 `PluginLoader` 抽象。
- 可逆度：中；Tier 2 可删除，Tier 1 保留。

## D4 动态插件候选主路径 Wasm Component

- WIT + wasmtime；CDYLIB 仅受信任可选；不用 JSON/.so 主干。
- 可逆度：中（M4 前未落地）；需 M4 spike 验证 WIT 表达能力。

## D5 分发走 OCI（wkg）/ npm；安装由宿主 CLI

- `plugin add`、lockfile、权限授权；标准只到分发层，安装语义自建。
- 可逆度：中；更换 registry 影响 CLI 适配层。
- **2026-12-17 后置**：属插件产品化，不是 cordis-v4 的重写内容（D14、roadmap 可选 B）。
  - **2026-12-23 时点注（D19）**：上一条是 2026-12-17 当时的口径；插件分发与市场链路已由 D19 升为里程碑 **M5**（`docs/roadmap.md` §7），CLI 归属按 D19 —— cordis 自己的插件管理 CLI（`rscordis`）落本仓库，dsh 的 CLI 归 dsh。

## D6 三级嵌入架构（外壳-协议-内核 + Host Ports）

- headless、三种契约、Host Ports 注入；事件是投影不是 UI 状态（`docs/embedding-compatibility.md#Host Ports`）。
- 可逆度：低——是产品兼容性边界。
- **2026-12-17 后置**：协议 facade、Host Ports 与事件投影属 dsh 产品层，不在本项目目标内（D14）。内核仍是可嵌入的 Rust 库；`docs/embedding-compatibility.md` 已标后置背景。

## D7 路线图 v0.2

- M4 拆分 Wasm 运行时与分发市场，M6 为 dsh 集成（`docs/roadmap.md#M4`）。
- 可逆度：高（流程文档）。

## D8 仓库定名 `cordis-rs`

- 旧 fork 删除；private 仓库；本地 `~/project/opc/cordis-rs`。

## D9–D13 M0 决策（2026-12-17）

> D9–D13 已全部由人签认（2026-12-17）。其中 **D11 不是独立问题**——按 roadmap 的里程碑走（2026-12-22：动态插件运行时已升为里程碑 **M4**，见 D18；2026-12-23：插件分发与市场链路已由 D19 升为里程碑 **M5**，见 D19）；**D12 由项目定位直接决定**（项目就是 Rust），不再当待决项讨论。

- **D9 配置表达式（已签认，2026-12-17）**：**不做配置表达式**。内核不实现 `!!js`，也不实现等价的受限表达式；不提供 `!!js` 转换器。环境相关的值改走 Host 服务 / Port（platform、cwd、home、env、Clock），服务相关的值走 `inject` 与 `intercept`，条件装载走 profile 组合（每形态一份 patch），用户开关用静态 `disabled`。**接受 profile 重写**，不兼容 dsh 现有配置。
  - 依据：shipped bundle 里 92 处 `!!js`——49 处在 `disabled` 上、65 处读环境、32 处读 `ctx.*`（其中 22 处是 `ctx.get('profileContext')`）；三类需求分别有替代机制，不需要一门配置语言；Tier 1 插件静态链接后「避免 import」这条理由也不成立。
  - 代价：同形态的配置行变多（base 拆成每形态 patch）；失去算式表达力；dsh profile 要重写。
  - 可逆度：中——若日后必须原样运行 dsh profile，需另立转换器或在工具链侧展开，内核仍不动。退出条件：出现「必须原样运行现有 dsh profile 且无法重写」的硬需求。
- **D10 preset 归属（已签认，2026-12-17；2026-12-17 随 D14 移出目标）**：preset 留在 **loader / profile 层**，内核不感知 agent / preset。项目边界划定后 preset / profile 不属本项目（dsh 产品层）。preset 就是 profile 里的一条普通 Loader 行 + 一棵内存 entry 树 + 会话侧记录；内核只提供 scope 这一层底座（`inject` / `intercept` / service 查询），不为 preset 增加语义。
  - 依据：dsh 现在的实现就是这个形状——`@deepseek-ai/dsh-agent-preset` 行声明（`config.plugins` 是子插件 entry 列表），`agentPresets` 服务把每份定义挂成内存 entry 树并按 revision 保留，会话头 `agentPreset` 与日志 `agent-preset/selected` 只是记录；内核（Context / Fiber / Effect / Event）没有 preset 概念。
  - 代价：preset 的「revision 绑定到会话、旧会话保留旧版本」依赖 session / agent 层的 scope；没有这一层就只能降级成一次性配置组合。
  - 可逆度：低——把 preset 提进内核会让 agent 概念污染内核的通用性。退出条件：出现「非 agent 场景也必须复用 preset 语义」的硬需求。
- **D11 Tier 2（不是独立问题，按 roadmap）**：保留动态插件这条路，官方格式 Wasm Component（同 D4）；执行与否按 roadmap 的里程碑走 —— 动态插件运行时 = `docs/roadmap.md#M4`，插件分发 = M5（2026-12-23 由 D19 升为目标；`docs/roadmap.md` §7）。不另立决策。
  - **2026-12-22 变更（D18）**：上一条里的**动态插件运行时已升为里程碑 M4**（原触发条件「确认需要运行期装插件」视为满足，见 D18），不再是「待触发」的候选；**插件分发那个门槛（原编号 M5）已不在路线图**，现在就是 `docs/roadmap.md` §7 的**可选 B**，不是里程碑、触发条件仍未满足（未决 5）。
  - **2026-12-23 变更（D19）**：上一条里「插件分发仍是可选 B、触发条件仍未满足」是 2026-12-22 当时的口径；**插件分发与市场链路已由 D19 升为里程碑 M5**（`docs/roadmap.md` §7），原文保留不改。
- **D12 宿主/插件格式（已定）**：Rust 内核 + wasmtime（同 D1 / D2 / D4，仓库名就是 cordis-rs）；Go 路线不在范围内。不是待决项。
- **D13 协议兼容（已签认，2026-12-17；随后不适用）**：暂时不做 dsh Web UI / dsh-go 的协议兼容层；预留可选 facade。退出条件：出现「必须复用现有 dsh Web UI 或 dsh-go 客户端」的硬需求时再评估。**随 D14 定案：本项目没有协议面，问题不成立。**

## D14 项目边界：目标是重写 dsh 的 Cordis V4，不是整个 dsh

- 2026-12-17 负责人指示，CTO 收录：
  - **在目标内**：dsh `vendor/` 七个包的 Rust 等价 —— `cordis`（Context / Service / Event / Fiber / Effect / Plugin）+ `loader` + `include` / `group` / `timer` / `hmr` / `logger-console`（roadmap M1–M3）。
  - **不在目标内**：agent loop / session / prompt / turn / approval / tool、preset / profile、Host Ports（LLM / Storage / Workspace / ToolExecutor / ApprovalPolicy / Secrets / Telemetry / Clock）、引擎协议 facade 与事件投影（PROTO / EVT）、CLI / Web / 桌面 / 移动外壳、dsh Web UI 兼容层、插件市场与分发治理。
  - **不是里程碑**：Wasm 动态插件运行时与插件分发链路降为「可选 A / B」（触发条件见 roadmap §6 / §7）；原 M6「dsh 集成 spike」关闭。
  - **2026-12-22 变更（D18）**：上一条里的 **Wasm 动态插件运行时升为里程碑 M4**（见 D18）；**插件分发链路（可选 B）仍不是里程碑**；上一条「不在目标内」的 dsh 产品层清单与上面的「在目标内 / 不在目标内」两条本身不变。
  - **2026-12-23 变更（D19）**：CLI / 外壳那一条按 D19 收窄 —— dsh 的 CLI 归 dsh 仓库；cordis 自己的插件管理 CLI（`rscordis`）归本仓库、属 M5；Web / 移动 / 桌面外壳不在范围。上一条「不在目标内」清单里的「插件市场与分发治理」一项按 D19 升为里程碑 M5；**dsh 产品层其余清单不变**；以上原文保留不改。
- 影响落点：roadmap v0.3（§0 / §8 / §12）；`docs/embedding-contract.md` v1.1（只留内核库 API）；`docs/embedding-compatibility.md` 标后置；`docs/technical-design.md` v0.2；M1 方案 v1.1；issue #2–#7 重审。
- 可逆度：中 —— 若日后要接 dsh 产品层，按 roadmap §8 另立项目，内核不动。

## D15 M1 内核落地（2026-12-18）

- M1 全部实现（对象模型 / 事件 / 服务表 / 执行器 / hello 示例与全量回归）；设计升到 v1.3（`docs/tech/m1-kernel-design-v1.1.md`），契约 v1.3。
- M1 的实现层选择共 50 条（D-M1-01–D-M1-50）直接记在设计 §7.4，不另立 ADR；改动只影响对应的实现层落点，可按需再议。
- 可逆度：高（实现层；语义边界仍由 D14 / roadmap §8 与 parity 条目约束）；涉及 crate 切分的两条（runtime 独立 crate、core 不依赖 tokio，D-M1-41）与 D2 单线程模型绑定，退路是设计 §9.4 的一档。

## D16 M2 的范围归属（2026-12-18，负责人拍板）

- **group / include 的载体在 M2**（`cordis:group` / `cordis:include`），M3 只做插件包形态；理由：M2 退出条件要装配 group / include，L10 的 `cordis:` 内置名也要求它们在 M2 存在。roadmap v0.5 §5 / §9 已改准。
- **L11 按 dsh 语义写全**：不只是「entry 查询面」，还包含 8 分支自 dispose 判定（把 `disabled` 写回）；两半都在 M2。
- **M1 行为改准一处**：`Fiber::update` 在未激活 fiber 上改为只落原始配置、不校验（K10 的惰性），失败推迟到激活时报；契约 API-7 / API-19 的表述随之改。
- 可逆度：高（归属与措辞；惰性解析改准属语义层，由 M1 用例的全量回归守）。

## D17 M2 落地（2026-12-19）

- M2 全部实现：配置系统（`Config` derive / schema / 两段式惰性解析 / volatile 提交）+ `cordis-loader`（entry 树 / group / include / patch / YAML 方言与源码位置 / 模块解析与 scope / commit 回写 / 热重读 / Loader 观察与 8 分支自 dispose）+ `cordis-runtime::StdFileStore`；两个退出条件各有可复现判据（示例装配 `crates/cordis-runtime/tests/e2e.rs`；volatile 与惰性解析用例组见 `docs/test-baseline.md#3.9 示例装配`）。
- 实现层选择共 28 条（D-M2-01–D-M2-28）直接记在设计 `docs/tech/m2-config-loader-design-v1.0.md` §7.4，不另立 ADR；文档同步（该设计附录 B 的 B1–B8 对账、`docs/test-baseline.md` 全表状态、契约 v1.4、`docs/roadmap.md` §10 风险两行）与实现同批落盘。
- 两处 CTO 约定按拍板单：`FileStore` 注入接口（读 / 写走宿主，`cordis-loader` 里不出现 `std::fs`，不变式 6 不开口子）与 `ScopeCell`（只挂 entry 节点、整表替换、父链与祖先覆盖链不可变）。
- 可逆度：高（实现层；语义边界仍由 D14 / `docs/roadmap.md` §8 与 parity 条目约束）。除 `FileStore` / `ScopeCell` 两条要按设计 §1.3 / §11.4 的退出条件走（`FileStore` 长出 fs 细节 → 改 loader 内 `std::fs` + feature 并在不变式 6 写例外与代价；`ScopeCell` 无痛加入失败 → 退到「isolate / intercept 变化一律重挂」并重开一次设计）。
- 编号说明：设计附录 B7 原本写的是「加 D16 M2 落地」，但 D16 已被 2026-12-18 的「M2 的范围归属」占用，故本条目记 D17（内容即附录 B7 要求的那条）。

## D18 可选扩展 A 升为目标：Wasm Component 动态插件运行时成为 M4（2026-12-22）

- **结论**：负责人 2026-12-22 指示（原话见 `docs/roadmap.md` §12 的 v0.7 补记）：可选扩展 A（issue #5）从可选扩展升为本项目目标，成为**里程碑 M4**，依赖 M3（M3 已于 2026-12-22 关闭）。原触发条件「确认需要『运行期装第三方插件』」由该指示视为满足。**不升可选 B**（issue #6，插件分发与市场链路）。
- **边界**：M4 只做 issue #5 列出的那一层 —— WIT 契约（宿主插件契约 / 生命周期 / service / event / effect / logger / timer）、wasmtime 宿主集成、按 manifest 的权限与限额（fuel / epoch、内存上限、缺失 import 在实例化前拒绝）、guest SDK、事件与 effect 的双向桥接、热换与回滚、API 版本校验、示例与集成测试（8 条工作项）。**不做**：可选 B（manifest 规范 / OCI 发布 / 安装侧 CLI / lockfile / 签名与权限 / 升级回滚 / 索引，仍是 `docs/roadmap.md` §7 的可选 B，不进 M4）；dsh 产品层（D14 / roadmap §8）；配置表达式（D9）；JS 插件兼容（D1）；**不改内核语义** —— 不变式 4 保留（内核只依赖 `PluginLoader`，移除动态后端仍要能编译运行）。M4 的目标面独立于 dsh `vendor/` 七个包（那七个包里没有 wasm 运行时），因此没有 dsh 基线、不挂 parity 条目。
- **代价**：wasmtime 的编译时间与二进制体积（只允许宿主侧 crate 引、内核不引，靠 `scripts/check-deps.sh` 扩断言守）；不变式 6 的落法（wasm 组件从哪读文件 —— 注入 `FileStore` 还是新注入面）与 D2 单线程下的长时执行（fuel / epoch 中断还是线程切分）要在 M4 方案里定；iOS 不能 JIT、只能解释执行，Pulley / wasmi 随 M4 方案定（未决 6）。
- **可逆度**：中（同 D3 / D4）。M4 全是新增（`cordis-wasm`、`cordis-plugin-sdk`），内核侧只有既有的 `PluginLoader` 抽象；退回去 = 停用 wasm 后端，内核照常编译运行（不变式 4）。回退窗口在对外宣称之前是开的；一旦有外部第三方插件依赖，回退成本显著上升。若 M4 被 kill，roadmap 回到「可选 A」状态；后续要做分发再单独立项（可选 B）。
- **退出条件**（issue #5 三条）：① 动态插件走完「加载 → 激活 → 提供/消费服务 → 事件 → 卸载清理」且不泄漏资源；② 缺接口 / 版本不兼容 / 超限 / panic 明确拦截并给可读错误；③ 内核零特化。**Kill criteria**：WIT 契约无法表达核心服务 / effect 语义，或资源开销不可接受 → 回退「仅原生插件」，或评估子进程 RPC 方案并记录结论（「不可接受」的资源阈值还没有数字）。
- 影响落点：`docs/roadmap.md` v0.7（§0 / §1 / §6 / §7 / §9 / §10 / §11 / §12）、`wiki/ops/roadmap.md`、`AGENTS.md` §1 / §2、`README.md`、`docs/embedding-contract.md` §5、`docs/plans/m1-tasks.md` §4。
- 来源：issue #5（https://github.com/Casper-Mars/cordis-rs/issues/5）与负责人 2026-12-22 指示（原话见 `docs/roadmap.md` §12 的 v0.7 补记）。
- **仍缺的（不属于本决策，留给 M4 需求 / 方案阶段）**：触发场景（谁在什么场景下要运行期装第三方插件）、资源预算阈值、验收形态（iOS / 移动外壳是否在 M4 验收内）、热换与回滚是否进验收、权限面承诺到哪一层。
- **2026-12-23 时点注（D19）**：本条里「**不升可选 B**（issue #6，插件分发与市场链路）」与「**不做**：可选 B（……仍是 `docs/roadmap.md` §7 的可选 B，不进 M4）」是 2026-12-22 当时的口径；2026-12-23 已由 D19 变更 —— issue #6 升为里程碑 **M5**（见 D19）。原文保留不改。

## D19 可选扩展 B 升为目标：插件分发与市场链路成为 M5（2026-12-23）

- **结论**：负责人 2026-12-23 指示（原话「现在这个是目标了，而且全量做」「dsh的cli是dsh的，cordis也可以有自己的cli啊，叫rscordis」「要真的推到GHCR验证」）—— 可选扩展 B（issue #6）从「可选 B · 非目标」升为本项目目标，成为**里程碑 M5**，依赖 M4（2026-12-23 已完成），**全量做**（issue #6 九条工作项 + 三条退出条件，不裁剪）；安装侧 CLI 落 cordis-rs 仓库、命令名 `rscordis`；验收走真实 GHCR 推送；GHCR 物料申请另开工单。
- **边界**：M5 只做 issue #6 列出的那一层 —— manifest 规范、OCI 发布、安装侧 CLI（`rscordis`）、本地 store + lockfile、校验链（sha256 + 签名 + 组件接口 + API 范围）、权限、升级回滚、索引、离线 / 内网。**不改**内核语义（内核零特化不变，分发面挂在内核之外）；dsh 产品层其余清单不变（D14，本次只把 CLI / 外壳行按 D19 收窄）；配置表达式（D9）、JS 插件兼容（D1）、单线程逻辑运行时（D2）不动。
- **代价**：① D14 的边界要动一条（CLI / 外壳行收窄，已记变更注）；② 真实 GHCR 推送是不可逆面（示例包用独立命名空间、写明示例）；③ 验收依赖外部凭据（出网、GHCR 写权限、签名身份 —— 另开工单）；④ 依赖面变重（OCI 客户端 / registry 交互 / sha256 / 签名验证进依赖）；⑤ 签名 / 索引 / 离线的治理层是长期负担（Kill criteria 第二档保留：市场 / 第三方分发不是实际需求时只保留本地文件安装）。
- **可逆度**：未对外宣称前 = 停用新面成本接近零（移除 CLI 与分发面，内核照常编译运行，内核零特化保证）；一旦 `rscordis` 对外发布，回退成本显著上升（用户脚本依赖命令面、GHCR 已发布包可能被引用）。
- **退出条件**（issue #6 三条）：① `plugin add <name>@<ver>` 一条命令完成拉取、校验、安装、启用；② 签名错误、digest 不符、接口不兼容、缺权限都清晰失败；③ `upgrade` 后可回滚、`remove` 清理干净。**Kill criteria**：市场 / 第三方分发不是实际需求 → 只保留本地文件安装，停止建设索引与治理层。
- 影响落点：`docs/roadmap.md` v0.12（§0 / §1 / §7 / §8 / §9 / §11 / §12）、`wiki/ops/roadmap.md`、`AGENTS.md` §1 / §2、`README.md`、`docs/plugin-distribution.md`、`docs/plugins/hello.md`、`docs/parity.md`、`docs/embedding-contract.md` §5、`docs/technical-design.md`、`wiki/ops/plugin-distribution.md`。
- 来源：issue #6（https://github.com/Casper-Mars/cordis-rs/issues/6）；决策记录 ADR v1.0（2026-12-23）。
- **仍缺的（留给 M5 需求 / 技术方案阶段）**：触发场景、`rscordis` 命令面与拼写、默认 registry / 命名空间、签名身份（keyless vs 密钥）、GHCR 物料申请单开工时点与承接、市场索引形态、离线 / 内网是否算本期验收、授权交互落点。

## D20 服务名口径：服务键按字面比较、不归一、不保留兼容层（2026-12-25）

- **结论**：依据需求方 2026-12-24 答复，M5 基线同步（issue #80）把服务名口径钉成一条不变式：**服务键按字面比较、不做归一、不保留兼容层**。`ServiceName`（`Rc<str>`）就是服务键的全部身份 —— 服务注册与查询、依赖解析、isolate / intercept 的表键、Loader entry 的 `isolate` / `intercept` 键、Wasm 动态服务接口名，一律逐字比较；内核不做任何字符改写（含上游 P19 的点号到冒号静默归一），a.b 与 a:b 是两个不同的服务，用 a.b 声明的依赖不会解析到只提供 a:b 的提供方；服务名不校验字符（任意 UTF-8 都合法）。上游 U5 的「关联名用冒号连接」只是命名约定，内核不拆分 / 不拼接 / 不继承关联名（U5 在内核侧不适用）。U6（`on` / `once` 去 boolean 简写）在 Rust 侧没有对应面：监听入口只收 `HookOptions`。
- **依据**：需求方 2026-12-24 答复（服务键按字面、不归一、不保留兼容层）；M5 技术方案 v1.0 §6.5 / §7 / §8.1；上游 e018ed8 的 `vendor/README.md` P19 / U5 / U6 三条本地修改。
- **边界**：**不改任何 API 签名、不新增错误码、不新增 API 编号、不改生产行为**；只落契约条款 + 迁移说明 + 两条具名用例（进编号门）+ 账本 §9 两行与计数。不写兼容层 / 名字归一 / 服务名入口字符校验；不重开已判「不要 / 不适用」的条目（账本 §5 的 U5 / U6 仍「不适用」，P19 仍「不要」）。
- **代价**：把仍写在服务键位置的点号改成冒号由使用方自己做（受影响面与写法见 `docs/migration.md` 的 M5 服务名一节）；没有别名可依赖 —— 提供方与依赖方两边名字必须逐字相等。与上游无关的点号名（如 `hello.formatter` / `hello.greeter`）不用改。
- **可逆度**：高。条款在 `docs/embedding-contract.md` §1 第 7 条，断言是两条用例（`k2_b1_service_names_are_compared_literally` / `l4_b1_entry_scope_keys_are_compared_literally`）；反悔要改条款 + 用例 + 迁移说明，没有数据迁移（revert 对应 PR 即可）。
- **验证方式**：`cargo test --workspace`（两条用例绿）、`cargo test --workspace -- --list | grep -E 'k2_b1_|l4_b1_'`（列得出两条）、`bash scripts/check-parity-items.sh`（42 条编号 / 40 条有具名用例 / 2 条豁免 / 缺项 0）。
- **影响落点**：`docs/embedding-contract.md`（§1 第 7 条 + API-2 一句 + 变更记录 v1.23）、`docs/migration.md`（新建）、`docs/parity.md` §9（标题与 M5 两行 + 计数）、`docs/test-baseline.md`（§4.22 + §4.10 计数）、`docs/roadmap.md`（两处计数）、`AGENTS.md`（编号门计数 + docs 表）、`crates/cordis-core/tests/service_names.rs`、`crates/cordis-loader/tests/scope_keys.rs`。
- **来源**：issue #80（M5 基线同步升级）；M5 技术方案 v1.0 §7.1 / §7.2 / §7.4；需求方 2026-12-24 答复。
## D21 dsh 产品层落入本仓库：批次 1「单会话竖切」立项为 P1（2026-12-25）

- **结论**：负责人 2026-12-25 拍板（原话「1、落在cordis-rs仓库，修改roadmap。2、接受拆法。3、单crate多模块」）—— ① dsh 产品层·批次 1（单会话竖切）**落 cordis-rs 仓库**，编号 **P1**（P 系列与 M 系列分开，避免与已关闭的 M6 撞号）；`docs/roadmap.md` 升 **v0.15**，新增 P1 里程碑并改写 §8 边界；② 接受需求文档 §5.4 的**验收拆法**：`sdk-minimal` 39 行本期覆盖 21 行 + framework 已有 `timer` 1 行 = 22 行最小 profile，其余 9 行属批次 2、8 行属批次 3（完整 39 行留批次 3 回归，AC-P1-08 skip 用例）；③ 产品层为**单 crate 多模块**，名 `dsh-core`（不按 T0 12 个包拆 crate，契约稳定后再评估）。
- **边界**：dsh 名词只允许出现在产品层 crate（`dsh-core` 起）；`cordis-core` / `cordis-loader` / `cordis-runtime` 既有 API 不得因产品层需求而改（不变式 4 / AC-P1-07）；D14 的「不是目标」收窄为「P1 之外的部分」；D1 / D2 / D9 / D19 不动。
- **粒度**：批次 1 切 14 个独立需求单元，**一单元一 issue**（#88–#101，总览 #86）；单元可单独结单，依赖是 DAG（无依赖层：P1-01 / P1-03 / P1-07；关键路径 P1-01→P1-05→P1-06→P1-14）。时间盒 2 周，Kill criteria 见需求文档 §10。
- **代价**：① 仓库范围从「只做 cordis-v4」扩到「cordis-v4 + 产品层第一批」，§8 边界表要维护两套归属；② 产品层与内核同仓，需靠门禁（AC-P1-07 / 零特化脚本）守住内核不被 dsh 名词污染；③ 新增对 dsh 行为（TS 源码 / session v4 样本）的依赖。
- **可逆度**：高 —— 产品层在独立 crate、不改内核；停做只删 `dsh-core` 与 P1 相关文档，M0–M5 不受影响。
- **影响落点**：`docs/roadmap.md` v0.15（§0 / §1 / §8 / §9 / §11 / §12 第 31–35 条）、`docs/tech/p1-single-session-requirements-v1.2.md` §11、`wiki/ops/roadmap.md`、`AGENTS.md` §1 / §2、`README.md`、issue #86 / #88–#101、PR #87。
- **来源**：issue #86（https://github.com/Casper-Mars/cordis-rs/issues/86）；需求文档 v1.2；《deepseek-harness 插件全景与 Rust 重写优先级》§14 批次 1。

## D22 P1-03 的传输层：端口在 `dsh-core`、ureq 实现在 `crates/dsh-transport-ureq`（2026-12-26，负责人拍板 B′）

- **结论**：负责人 2026-12-26 批准 **B′**（原话「按照你的建议来吧」）—— ① 传输的**端口** `llm::transport`（`Transport::post` / 请求 / 响应 / 错误种类 + 读循环）留在 `dsh-core`，**实现**（ureq 2.x + rustls）放独立 workspace 成员 `crates/dsh-transport-ureq`；② TLS 根只认 ureq 自带的 **bundled 根**（`webpki-roots`），不认系统根；③ workspace 成员 13 → 15（再加样例 `crates/dsh-provider-echo`），`check-deps.sh` 改 2 处（`check_ureq_reverse` 的允许名单 + 第 6 条 grep 放行 `crates/dsh-transport-ureq/tests/` 的 `std::net`）+ 新增第 19 条（样例 crate 依赖面）与第 20 条（传输 crate 依赖面）—— PASS 24 → 26；④ `dsh-core` 的依赖面一个都不加（第 16 / 18 条不动）。
- **边界**：`dsh-core` 不碰网络（`std::net` 只在 `crates/dsh-transport-ureq/tests/`）；不引异步运行时；`reqwest` / `hyper` 仍禁；内核四 crate 一行不改（AC-P1-07 / 不变式 6）。
- **代价**：多一个 workspace 成员与两个门禁条；`dsh-core` 保持策略层（端口）、实现倒置在外部 crate，装配点（P1-14 的 driver）要同时认识端口与实现；被放弃的请求可能长期占一条 I/O 线程 + 一个连接（`ureq` 公开 API 拿不到 socket 做 `shutdown`，见 ADR §6 ⑥）。
- **可逆度**：中 —— 换客户端是改一个 crate 的实现；换「放在哪一层」才是真决定（它定的是以后每批从哪里拿 HTTP）。
- **退出条件 / 复核触发**：重试循环上量后线程 / 连接数在涨（ADR §6 ⑥）⇒ 另开 ADR 增量（自己持 socket 才有 `shutdown`）；ADR §6 ① 的判据随 T3 的机制变更（socket 上不设读超时）关闭。
- **影响落点**：`crates/dsh-transport-ureq/`、`crates/dsh-provider-echo/`、`scripts/check-deps.sh`（第 19 / 20 条 + G1 / G2）、根 `Cargo.toml` 与 `AGENTS.md`（成员 15）、`docs/roadmap.md` §10（风险行）、技术方案 §4.1 / §4.4 / §4.6 / §6.7 / §10.2。
- **来源**：ADR v1.1（`cordis-rs-issue90-P1-03-传输与TLS选型-ADR-v1.1.md`）；issue #90。

## 未决问题（Open）

> 2026-12-17 定案（D14）：宿主语言 / 表达式 / preset 归属 / 协议兼容均已结或移出目标；下面只留「现在真的没答案」的几条，每条写清缺什么、谁定、默认怎么走。

1. **上游基线跟不跟、多久跟一次**：parity 与行为基线锁在 dsh `d87fa15`（**2026-12-25 已按 issue #80 对齐到 e018ed8；跟随节奏仍未定**）；上游还在修 bug（rc.12 / rc.9 之后仍有改动）。缺：跟随策略（跟 / 不跟 / 多久跟一次、跟的时候是照抄行为还是按处置重新判）。默认：基线不动，升级时重跑差异。谁定：项目负责人。
2. **Schemastery / cosmokit 的 schema 语义没有对照**（parity §6 的 O5）：默认值、惰性、union、transform、volatile 的语义只有 P8 的摘要，没有逐符号账本。这是 M2 配置的地基。**2026-12-18：负责人定为「起头 + 边做边补」，账本已入库（`docs/parity-schema.md` v0.2：12 条已确认 + Rust 落法列；7 条待补里 S14 / S15 / S16 / S19 已定，S13 / S17 / S18 随实现同批补齐）。** 缺：剩余 7 条的实证（错误文案、内建类型取舍、元数据去留、开关交互矩阵等）。默认：M2 施工时就地补行。谁定：负责人。
3. **撤出项的去向**：Host Ports / 协议 facade / session / preset / dsh 集成现为「不在本项目目标」（D14）；**2026-12-25（D21）：dsh 产品层第一批（批次 1 单会话竖切）已落本仓库为 P1**（`dsh-core`），其余（T3–T6、preset/profile、协议 facade）仍未定。谁定：项目负责人。
4. **这个内核交付给谁、怎么跑**：M3 之后只有库；CLI 与外壳都按「dsh 产品层」删了，装配与热重读的验收只能靠库内测试。缺：要不要一个最小可执行入口（那不是 cordis-v4 的东西，算新需求）。默认：不做 CLI，M3 用库内 smoke 验收。**2026-12-25（D21）：P1-14 会给一个最小 headless driver（产品层，`dsh-core` 侧）；内核本身仍不做 CLI。** 谁定：项目负责人。
5. **可选 A / B 的触发**（2026-12-23 已结）：**A 的触发已满足（2026-12-22，D18）→ 升为里程碑 M4**（已完成 2026-12-23）；**B 的触发已满足（2026-12-23，D19）→ 升为里程碑 M5**（**已完成 2026-12-24**：T1–T10 十张卡全部合入 `feature/cordis-rs-4`；`docs/roadmap.md` §7）。缺的只剩 M5 的需求 / 技术方案阶段问题（触发场景、命令面、registry、签名身份等，见 D19「仍缺的」）。谁定：项目负责人。
6. **iOS Wasm 解释器选择**（Pulley vs wasmi）：**随 M4 技术方案定**（iOS 不能 JIT，只能解释执行）。缺：验收形态清单（iOS / 移动外壳是否在 M4 验收内）。谁定：需求侧；默认：进 M4 方案时在 Pulley / wasmi 之间选。
7. **dsh Web UI / dsh-go 兼容层**（原 D13 的问题）：随协议面移出，问题不成立；若将来做产品层另立项目。
8. **旧 JS 插件生态**：D1 已明确不兼容，当前倾向放弃；除非出现「必须复用 JS 插件」的硬需求。
9. **M5 的 U-M5-01–08（有主有默认；正文在 `docs/tech/m5-plugin-distribution-design-v1.2.md` §11.4）**：每条「谁定 / 默认 / 换方案的代价」都写进了方案 §11.4，按默认走；判为换方案走变更单。要点：U-M5-01 包搬运工具 = `wkg`（已定）；U-M5-02 签名 / 验签后期补（本期不做，验收 5 挂起，补时按 U-M5-08 的清单、不改锁与包格式）；U-M5-03 本地来源的摘要由本仓库算（接受）；U-M5-04 `.cwasm` 预编译缓存不做；U-M5-05 `config_schema` 不接装载期校验（只解析与展示）；U-M5-06 默认 registry 命名空间 `ghcr.io/<org>`（`host.yaml` 可改；本期示例用 `ghcr.io/casper-mars`）；U-M5-07 `wkg` 使用者自装 + 错误里给安装提示（本仓库不下载、不捆绑）；U-M5-08 签名补回时的形态（清单加 `signature`、`trust.yaml`、`Signer` 适配器、安装侧 `cosign verify`、验收 5 复活）。**2026-12-24 注（T10）**：U-M5-01 / 03 / 04 / 05 / 06 / 07 已按默认落地；U-M5-02 / 08 仍是「后期」；`wkg` 的支持版本线按方案 §9.1 的对齐写成 0.16.x（实测 `wkg 0.16.3`，不是原文的 1.x）。

