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

> D9–D13 已全部由人签认（2026-12-17）。其中 **D11 不是独立问题**——按 roadmap 的里程碑走（2026-12-22：动态插件运行时已升为里程碑 **M4**，见 D18；插件分发现为 `docs/roadmap.md` §7 的**可选 B**，不是里程碑）；**D12 由项目定位直接决定**（项目就是 Rust），不再当待决项讨论。

- **D9 配置表达式（已签认，2026-12-17）**：**不做配置表达式**。内核不实现 `!!js`，也不实现等价的受限表达式；不提供 `!!js` 转换器。环境相关的值改走 Host 服务 / Port（platform、cwd、home、env、Clock），服务相关的值走 `inject` 与 `intercept`，条件装载走 profile 组合（每形态一份 patch），用户开关用静态 `disabled`。**接受 profile 重写**，不兼容 dsh 现有配置。
  - 依据：shipped bundle 里 92 处 `!!js`——49 处在 `disabled` 上、65 处读环境、32 处读 `ctx.*`（其中 22 处是 `ctx.get('profileContext')`）；三类需求分别有替代机制，不需要一门配置语言；Tier 1 插件静态链接后「避免 import」这条理由也不成立。
  - 代价：同形态的配置行变多（base 拆成每形态 patch）；失去算式表达力；dsh profile 要重写。
  - 可逆度：中——若日后必须原样运行 dsh profile，需另立转换器或在工具链侧展开，内核仍不动。退出条件：出现「必须原样运行现有 dsh profile 且无法重写」的硬需求。
- **D10 preset 归属（已签认，2026-12-17；2026-12-17 随 D14 移出目标）**：preset 留在 **loader / profile 层**，内核不感知 agent / preset。项目边界划定后 preset / profile 不属本项目（dsh 产品层）。preset 就是 profile 里的一条普通 Loader 行 + 一棵内存 entry 树 + 会话侧记录；内核只提供 scope 这一层底座（`inject` / `intercept` / service 查询），不为 preset 增加语义。
  - 依据：dsh 现在的实现就是这个形状——`@deepseek-ai/dsh-agent-preset` 行声明（`config.plugins` 是子插件 entry 列表），`agentPresets` 服务把每份定义挂成内存 entry 树并按 revision 保留，会话头 `agentPreset` 与日志 `agent-preset/selected` 只是记录；内核（Context / Fiber / Effect / Event）没有 preset 概念。
  - 代价：preset 的「revision 绑定到会话、旧会话保留旧版本」依赖 session / agent 层的 scope；没有这一层就只能降级成一次性配置组合。
  - 可逆度：低——把 preset 提进内核会让 agent 概念污染内核的通用性。退出条件：出现「非 agent 场景也必须复用 preset 语义」的硬需求。
- **D11 Tier 2（不是独立问题，按 roadmap）**：保留动态插件这条路，官方格式 Wasm Component（同 D4）；执行与否按 roadmap 的里程碑走 —— 动态插件运行时 = `docs/roadmap.md#M4`，插件分发 = `docs/roadmap.md` §7 的**可选 B**（不是里程碑）。不另立决策。
  - **2026-12-22 变更（D18）**：上一条里的**动态插件运行时已升为里程碑 M4**（原触发条件「确认需要运行期装插件」视为满足，见 D18），不再是「待触发」的候选；**插件分发那个门槛（原编号 M5）已不在路线图**，现在就是 `docs/roadmap.md` §7 的**可选 B**，不是里程碑、触发条件仍未满足（未决 5）。
- **D12 宿主/插件格式（已定）**：Rust 内核 + wasmtime（同 D1 / D2 / D4，仓库名就是 cordis-rs）；Go 路线不在范围内。不是待决项。
- **D13 协议兼容（已签认，2026-12-17；随后不适用）**：暂时不做 dsh Web UI / dsh-go 的协议兼容层；预留可选 facade。退出条件：出现「必须复用现有 dsh Web UI 或 dsh-go 客户端」的硬需求时再评估。**随 D14 定案：本项目没有协议面，问题不成立。**

## D14 项目边界：目标是重写 dsh 的 Cordis V4，不是整个 dsh

- 2026-12-17 负责人指示，CTO 收录：
  - **在目标内**：dsh `vendor/` 七个包的 Rust 等价 —— `cordis`（Context / Service / Event / Fiber / Effect / Plugin）+ `loader` + `include` / `group` / `timer` / `hmr` / `logger-console`（roadmap M1–M3）。
  - **不在目标内**：agent loop / session / prompt / turn / approval / tool、preset / profile、Host Ports（LLM / Storage / Workspace / ToolExecutor / ApprovalPolicy / Secrets / Telemetry / Clock）、引擎协议 facade 与事件投影（PROTO / EVT）、CLI / Web / 桌面 / 移动外壳、dsh Web UI 兼容层、插件市场与分发治理。
  - **不是里程碑**：Wasm 动态插件运行时与插件分发链路降为「可选 A / B」（触发条件见 roadmap §6 / §7）；原 M6「dsh 集成 spike」关闭。
  - **2026-12-22 变更（D18）**：上一条里的 **Wasm 动态插件运行时升为里程碑 M4**（见 D18）；**插件分发链路（可选 B）仍不是里程碑**；上一条「不在目标内」的 dsh 产品层清单与上面的「在目标内 / 不在目标内」两条本身不变。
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

## 未决问题（Open）

> 2026-12-17 定案（D14）：宿主语言 / 表达式 / preset 归属 / 协议兼容均已结或移出目标；下面只留「现在真的没答案」的几条，每条写清缺什么、谁定、默认怎么走。

1. **上游基线跟不跟、多久跟一次**：parity 与行为基线锁在 dsh `d87fa15`；上游还在修 bug（rc.12 / rc.9 之后仍有改动）。缺：跟随策略（跟 / 不跟 / 多久跟一次、跟的时候是照抄行为还是按处置重新判）。默认：基线不动，升级时重跑差异。谁定：项目负责人。
2. **Schemastery / cosmokit 的 schema 语义没有对照**（parity §6 的 O5）：默认值、惰性、union、transform、volatile 的语义只有 P8 的摘要，没有逐符号账本。这是 M2 配置的地基。**2026-12-18：负责人定为「起头 + 边做边补」，账本已入库（`docs/parity-schema.md` v0.2：12 条已确认 + Rust 落法列；7 条待补里 S14 / S15 / S16 / S19 已定，S13 / S17 / S18 随实现同批补齐）。** 缺：剩余 7 条的实证（错误文案、内建类型取舍、元数据去留、开关交互矩阵等）。默认：M2 施工时就地补行。谁定：负责人。
3. **撤出项的去向**：Host Ports / 协议 facade / session / preset / dsh 集成现为「不在本项目目标」（D14），但将来接不接、在哪个仓库接，没有结论。默认：不进任何里程碑，另立项目时再谈。谁定：项目负责人。
4. **这个内核交付给谁、怎么跑**：M3 之后只有库；CLI 与外壳都按「dsh 产品层」删了，装配与热重读的验收只能靠库内测试。缺：要不要一个最小可执行入口（那不是 cordis-v4 的东西，算新需求）。默认：不做 CLI，M3 用库内 smoke 验收。谁定：项目负责人。
5. **可选 A / B 的触发**：**A 的触发已满足（2026-12-22，D18）—— 升为里程碑 M4**（`docs/roadmap.md#M4`）；**B（插件分发与市场链路）仍未触发**，保持不是本项目的里程碑（`docs/roadmap.md#7 可选 B · 插件分发与市场链路`）。缺：B 的触发（确认需要插件市场）、以及 M4 的触发场景（谁在什么场景下要运行期装第三方插件 —— 需求阶段去问）。默认：B 没有触发条件就不做。谁定：项目负责人。
6. **iOS Wasm 解释器选择**（Pulley vs wasmi）：**随 M4 技术方案定**（iOS 不能 JIT，只能解释执行）。缺：验收形态清单（iOS / 移动外壳是否在 M4 验收内）。谁定：需求侧；默认：进 M4 方案时在 Pulley / wasmi 之间选。
7. **dsh Web UI / dsh-go 兼容层**（原 D13 的问题）：随协议面移出，问题不成立；若将来做产品层另立项目。
8. **旧 JS 插件生态**：D1 已明确不兼容，当前倾向放弃；除非出现「必须复用 JS 插件」的硬需求。

