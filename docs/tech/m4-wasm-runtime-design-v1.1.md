# M4 技术方案：Wasm Component 动态插件运行时 v1.1

- 状态：待评审
- 作者：CTO
- 日期：2026-12-22
- 勘误（2026-12-23）：落地回填七处，见 §0（措辞 / 常数 / 口径；不改范围 / 8 条工作项 / 12 条 AC / 3 条退出条件 / 7 项指标 / `D-M4` 决定）
- 修订：**v1.1 按需求方 2026-12-22 评审反馈改一处方向**——U-M4-06 定为「**加动态桥**」（插件之间的服务接口不再要求宿主认识），其余 U-M4-01–05 / 07 按默认结案。随之改的四处：清单不再声明 `provides` / `requires`（从组件类型推导，§6.1 / §7.2）；动态服务接口走第二条绑定路径（§1.3.3 / §6.4 / §8.2）；内核多一个泛型加性入口 `Context::provide_named`（§1.3.1 / §4）；错误码 12 → 14（§7.5）。**范围、8 条工作项、12 条 AC、3 条退出条件、7 项指标一条未改。** v1.0（同日初版）保留作对照。
- 输入：issue #5（2026-12-17 正文，本次只读、未改 issue）· 需求文档 v0.4（2026-12-22 评审通过）· 需求决策简报 v0.4 · `docs/roadmap.md` §6（可选 A）· `docs/plugin-distribution.md` v0.1（后置设计，只借「格式与契约」的既定结论）· `docs/embedding-contract.md`（API-1–API-32）· `AGENTS.md` §2–§5
- 事实基线：`cordis-rs` `main` @ `081c756d56914e73cd604cd3323d43b85dacd8c`（2026-12-22，`git fetch --prune origin` 后复核，工作区干净）；本方案未改动仓库文档与 issue
- 覆盖范围：需求文档 8 条工作项、12 条 AC、3 条退出条件、7 项指标，原样保留（§2 / §3）
- 口径：`D-M4-xx` 是实现层决定，不另立 ADR；需要需求方或技术评审拍板的写在 §11.4（每条有默认、代价、谁定）；全文不写排期与人日，本单不建开发卡

## 0 勘误记录（2026-12-23 · 落地回填：实现不动，只把方案写准）

- **来源**：M4 收尾时（T1–T12 已合入 `feature/cordis-rs-2` @ `18577d5`）的回填清单（工单 `w_224f7562-e9e5-4bc1-a5f8-9fe0819bf65a`）。七条都是**措辞 / 常数 / 口径**，没有一条改范围、8 条工作项、12 条 AC、3 条退出条件、7 项指标或 `D-M4` 决定的方向。
- **处置：就地补正 v1.1，不升版本号**（与 M3 v1.0 的四处勘误同一做法）。判据（什么时候必须出新版本）：**勘误一旦落到范围 / AC / `D-M4` 决定上，它就不是勘误而是变更**——那时出新版本 + 走变更单给 pm。
- **验证**：七条都能在仓库里指到证据（下表「依据」列）；**实施侧无需改代码**。

| # | 位置 | 原文（改前） | 改后 | 依据（仓库证据） |
| --- | --- | --- | --- | --- |
| 1 | §9.1 的 `wasmtime` 行、§11.1 的 A-6 | pin 到次版本 `=53.x`；「在 wasmtime 53 上可用」 | 精确 pin `=52.0.0`；「在 wasmtime 52 上可用」（当时 registry 没有 53） | `crates/cordis-wasm/Cargo.toml` 的 `wasmtime = { version = "=52.0.0", … }` |
| 2 | §5.3 的「内存上限」行 | `table_elements` / `tables` / `memories` / `instances` **各 1** | `table_elements` 1024 / `tables` 4 / `memories` 2 / `instances` 8（各 1 装不下任何真组件：实测 hello 组件要 ≥ 14 个表元素、≥ 2 张表、≥ 2 个核心实例） | `crates/cordis-wasm/src/engine.rs` 的 `TABLE_ELEMENTS` / `TABLES` / `MEMORIES` / `INSTANCES` 与注释；`docs/test-baseline.md` §4.12 的口径变更记录 |
| 3 | §1.2 的「不做 WASI」、D-M4-11、§7.4 的示例注 | 「不做 WASI：不授予 `wasi:cli` / `wasi:fs` / `wasi:sockets`」 | **一个 wasi 能力都不授**；但 guest 按 `wasm32-wasip2` 编出来的 wasi import 仍会被绑成 **trap stub**（真调用即 `wasm.trap`）——**不拒装、不授予** | `crates/cordis-wasm/src/adapter.rs` 的 import 预检与 wasi stub（第 446–453、660–696 行附近） |
| 4 | §8.8 的「动态调用里提供方 trap」行 | 「provider 按 §8.5 转 `Failed`」 | 提供方**账本**当次落 `Failed`；fiber 的 `Failed` 走 §8.5 的 `restart` + `apply` 返回错、**在下一个可运行点落**（当次在别的 guest 调用栈上，落不了）；当次调用返回 `err` 不级联；期间 fiber 仍 `Active`、服务仍在、调用一律 `err` | `docs/test-baseline.md` §4.16.1 第 3 条与 §4.16 末尾；`crates/cordis-wasm/src/adapter.rs` 的 `schedule_restart` 延后队列 |
| 5 | §6.1 的约束句、§8.1 第 2 步 ② | 「`subscribe` / `emit` 的事件名都在宿主事件表里」（没给码） | 补码：**`wasm.interface_missing`**（事件名不在表里、绑错分支、用了不带载荷类型的写法，都归它） | `crates/cordis-wasm/src/validate.rs` 的校验表第 ② 行；`crates/cordis-wasm/src/event.rs` 的模块头 |
| 6 | §10.2 的「热换」日志行 | 触发范围写「§8.6 第 4 / 5 / 6 步」 | **§8.6 第 2–6 步**（解析期失败也打一条 warn；装回也失败只告警） | `crates/cordis-wasm/src/reload.rs` 的步骤表与第 6 步口径；`docs/embedding-contract.md` 的 API-50 |
| 7 | §9.5 的阈值建议表 | 第 9 项（动态桥延迟）没有独立行，借第 7 项的线 | 补一行：动态桥调用延迟 p99 **接受 ≤ 2 µs / 触发复核 > 10 µs**（实测 0.83–0.88 µs） | `docs/tech/m4-resource-measurement.md` §2 第 9 项（0.83–0.88 µs p99） |

**另记两条口径（不改条款，实施侧已写进 `docs/test-baseline.md`）**：① `Failed` 停而不转 `Disposed`（有意保留错误可见：清理照跑、`Store` 丢，账本相位不覆盖）；② 资源实测只在单个 arm64 Docker VM 里做、`cargo bloat` 用 `size` + `nm` 替代（`docs/tech/m4-resource-measurement.md` §6 的「未执行 / 替代」）。

## 1 结论

**M4 只做一件事：让宿主在运行期装一个 Wasm Component 插件，而且这个插件在内核里走与原生插件同一套语义。**

五句判断：

1. **动态插件就是一个原生插件适配器**。`cordis-wasm` 提供一个实现 `Plugin` 的 `WasmPlugin`，它的 `apply` 里实例化组件、按 guest 生命周期驱动、把 guest 的登记翻译成 `ctx.effect` / `ctx.provide_named` / `ctx.on`。内核不新增 `PluginLoader` trait，**语义代码不动**——`cordis-core` 只加两个加性面：14 个 `wasm.*` 错误码，和一个泛型的 `Context::provide_named(name: &str, value: Rc<dyn Any>)`（动态服务名在装载时才知道，而 `ServiceKey` 的名字是 `&'static str`，见 §1.3.3）。这一点直接兑现「内核零特化」（AC-09 / 退出条件 3）与「不为运行 Wasm 插件改造内核语义」（非目标 1）。
2. **契约分两半：宿主实现的接口编译期固化，插件之间的服务接口不固化**。日志 / 定时器 / 清理 / 事件 / 配置这些**由宿主实现**的接口在 `cordis:plugin@0.1.0` 里编进宿主（§7.1）；**插件互相提供的服务接口**由两个插件自己用同一份 WIT 包对齐，宿主只按接口名转发、不重编（动态桥，§1.3.3 / §8.2）。所以「装两个第三方插件让它们互相调服务」不需要宿主发版——这是 v1.0 做不到、v1.1 改掉的一条（U-M4-06 定案：加动态桥）。代价是动态接口只能传值：**resource 跨不了 Store**（§8.2 末段、账本 W-16）。
3. **guest 在宿主内核线程上同步执行**，不另开插件线程。服务调用是同步返回的（内核 `!Send` 单线程），另开线程就把「等别的线程」写进内核语义了。代价是死循环会占住内核线程——所以限额（fuel + epoch + 内存）不是可选项，是这套执行模型的前提（§5.3）。
4. **超限与崩溃转成 fiber 的 `Failed`**，用的是内核既有 API，不加内核面：适配器先置故障位，再 `Fiber::restart()`，`apply` 看到故障位直接返回真错误——内核自己把这条 fiber 落到 `Failed` 并把错误挂上去（§8.5）。这满足 issue 工作项 6 的「插件 panic/陷阱转 fiber 失败」与 PRD「转为失败状态」。
5. **热换复用 M3 的既有重载入口**（`reload_entry` / `reload_entry_with` / `current_factory`），不新造 swap 机制，所以「与既有插件重载的对外行为一致」是天然的。新版本的清单、接口、版本、编译与限额校验都发生在**卸旧实例之前**；激活失败用旧工厂装回（工厂里钉着旧字节，磁盘换了新文件也能装回）。

改动面：新增 `crates/cordis-wasm`（宿主侧）、`guest/` 独立 workspace 里的 `cordis-plugin-sdk` 与示例插件；`cordis-loader` 的 `FileStore` 加一个缺省方法（二进制读）；`cordis-runtime` 加一个 `wasm` feature 与一个示例宿主；`cordis-core` 加 14 个 `wasm.*` 错误码与一个泛型的 `Context::provide_named`（都是加性）。最需要盯的假设是 §11.1 的 A-1（契约能表达四类核心语义）与 A-2（同线程同步执行下限额可判）。

### 1.1 选项对照（必须给「不做」）

| 选项 | 做什么 | 代价 | 结论 |
| --- | --- | --- | --- |
| 维持现状 | 不做动态后端：宿主只能编译期链原生插件；issue #5 的 8 条工作项、3 条退出条件、PRD 的 12 条 AC 全部没有落点 | 与对照实现差一档（对照实现能在运行期加载 JS 插件）；路线图停在 M3 | 否 |
| 最小改动 | 只做「装进去 + 激活 + 写个 helloworld + 卸载」：不做清单授权、不做版本校验、不做限额、不做热换 | 省掉三分之二的接口面。但 AC-06（四类失败）、AC-08（热换与回滚）、三项退出条件里的「缺接口 / 版本 / 超限 / panic 拦截」全部无落点 | 否，留作回退档（§9.4） |
| 子进程 RPC | 插件跑在子进程里，服务调用与事件走进程间通道 | 对象能力过不了进程边界、每次调用要序列化、事件顺序要跨进程定序；与 issue 标题「Wasm Component」的形态不符；还要自己写守护与重启 | 否，作为 Kill criteria 的退路（§11.3） |
| 两阶段热换（新实例先激活、成功再切换） | 新版本实例先起、旧版本继续服务，成功后再切 | 同名服务不能并存（`lifecycle.service_conflict`，同 label 重复 provide 直接报错）；要并存就得给新实例打 `isolate` 标签并切消费者的解析标签——那是内核语义改动，撞非目标 1，也与需求方 2026-12-22 确认的「对外行为与既有插件重载一致」不符 | 否（§8.6 写了为什么这种方案做不成） |
| 宿主认识所有服务接口（v1.0 的默认） | 服务接口全部写进宿主那份 WIT，宿主生成代理；加一种服务接口要重编宿主 | 装插件不重编宿主，但**装两个互相调服务的第三方插件要宿主发版**：定义包 / 实现包 / 消费包三者都得由宿主认一遍，「能力分层」那套三角色在 Tier 2 上不成立（§1.3.3）。对照实现（JS）没有这条限制 | 否（v1.1 改掉，U-M4-06 定案） |
| **推荐（本方案）** | 适配器接入内核；契约分两半（宿主接口编译期固化、插件间服务接口走动态桥）；同线程同步执行 + fuel/epoch/内存限额；清单授权与版本校验在加载前；热换复用 M3 重载入口；guest SDK + 示例插件 + 集成测试 | 新增 1 个宿主 crate 与 1 个 guest workspace；宿主构建多一个 wasmtime 依赖（只在 `cordis-wasm`）；宿主实现的接口仍要宿主发版；动态服务接口只能传值、不能跨 Store 传 resource | 是 |

一句话说不做会怎样：不做，Rust 版插件永远只能编译进宿主，插件作者无法独立交付；而与对照实现的差距（运行期装插件）不会再有下一个里程碑来补。

### 1.2 边界：本里程碑不做的

需求文档 2.2 的七条非目标原样保留，逐条给挡法：

| 非目标 | 本方案怎么挡 |
| --- | --- |
| 不为运行 Wasm 插件改造内核语义，也不让内核依赖动态后端 | 内核零改动（只加错误码）；`WasmPlugin` 是 `cordis-core::Plugin` 的实现；`cordis-core` 的依赖树里不出现 wasmtime（§9.1 门禁） |
| 不把现有原生插件迁成 Wasm，也不要求原生插件按清单授权 | 五个 M3 插件包与 kernel 自带插件一行不改；清单授权只作用于 `cordis-wasm` 装进来的插件 |
| 本期动态插件形态只做 Wasm Component | 不加载 JS；不引入第二个后端（cdylib ABI 不做）；`cordis-wasm` 只有一个组件装载路径 |
| 不做插件分发与市场（issue #6） | 没有 registry、没有签名、没有 lockfile、没有安装器；插件就是宿主自己给的路径（`FileStore` 里读到的一个 `.wasm` + 一个 `manifest.yaml`） |
| 本期不做命令行或 Web 外壳 | 唯一可运行入口是 `cordis-runtime` 的 `example`（库内示例，与 `hello` 示例同形态），没有 `[[bin]]`、没有参数解析依赖 |
| 本期验收不含 iOS 与移动外壳 | 目标平台只有宿主桌面/服务端（Linux 优先，方案不承诺移动） |
| 不单出「第一个插件」入门教程 | 入门靠 `guest/hello` 示例 + SDK 的文档注释；AC-12 的步骤写在 §9.3，是验收底本，不是教程 |

本方案再明确不做六条（每条都在 PRD 没写但容易被顺手做掉）：

- **不做宿主能力的运行期发现**：日志 / 定时器 / 清理 / 事件 / 配置这些**宿主实现**的接口仍在契约里编译期固化（宿主必须知道拿什么类型接）；**插件之间的服务接口**不登记、不固化，走动态桥（§1.3.3）。两者别混：前者是「宿主给插件」，后者是「插件给插件」。
- **不做 WASI**：**一个 wasi 能力都不授**；但 guest 按 `wasm32-wasip2` 编出来的 wasi import 仍会被绑成 **trap stub**（真调用即 `wasm.trap`）——不拒装、也不授予；hello 的输出走宿主日志接口（§1.3 的 U-M4-05、§8.7、§0 勘误 3）。
- **不做运行期动态订阅事件**：订阅在清单里静态声明，激活时挂 hook；运行期新增订阅要重新激活（§8.3）。
- **不做 `.cwasm` 预编译缓存**：每次装载编译一次组件；编译开销进 §9.5 的实测表，是否加缓存由实测与负责人判定。
- **不做重复装载 / 重复卸载的额外语义**（PRD 4 章末明确不以此验收）：同名服务在同一个 label 下并存仍按内核口径报 `lifecycle.service_conflict`。
- **不改 `docs/` 与 issue**：本单只出方案；附录 A 的文档同步在方案通过后的实施段做。

### 1.3 三处 CTO 约定：接口、代价、退出条件

#### 1.3.1 动态插件是原生 `Plugin` 适配器，不新增 `PluginLoader`

- **接口**：`WasmPlugin`（实现 `cordis_core::Plugin`，`type Config = Value`；`name()` 取清单名，`inject()` 由**组件 import 的服务接口名**用 `Inject::of` 造——v1.1 起不从清单声明，见 §6.1）+ `WasmPluginFactory`（实现 `cordis_loader::resolve::PluginFactory`，`spawn(&ctx, config) -> Result<Fiber, CordisError>`）。两者都在 `cordis-wasm`，签名全文在 §7.3。
- **为什么不新增 `PluginLoader` trait**：内核需要插件表达的只有三件事——「依赖什么」「怎么激活」「怎么清理」，`Inject` / `apply` / `ctx.effect` 已经全覆盖。再加一个只有动态后端会用到的 trait，等于给内核开一个特化入口，正好撞非目标 1。M1 的 D-10 把「`PluginLoader` 在 M4 定」留成了待定项，本方案把它落成**不用**：动态插件在装载层是一个工厂、在内核里是一个 `Plugin`。
- **内核只多一个加性入口**：`Context::provide_named(name: &str, value: Rc<dyn Any>) -> Result<Disposer, CordisError>`。内部就是 `service::provide` 那条路（它本来吃 `ServiceName = Rc<str>`），只把名字从 `&'static str` 放宽到运行期 `&str`；`Context::service(name)` 早就是动态名字，所以查侧不用动。**为什么不做名字驻留**（`Box::leak` 换 `&'static str`）：按接口名各留一份永不释放的字符串，与 AC-05「卸载后不留资源」的字面冲突；加一个泛型入口是十几行，且里面没有一个字认 wasm。
- **代价**：内核里没有「这是动态插件」这个概念，观察要走 `cordis-wasm` 自己的注册表服务（§10.3）。与 `AGENTS.md` §4 第 4 条、`docs/technical-design.md` §5.2 第 6 条里「内核只依赖 `PluginLoader`」的字面表述冲突——附录 A 让文档改成「内核只依赖 `Plugin`；动态后端在 `cordis-wasm`」。**这是措辞收口，不是范围变更**：AC-09 的判据（移除后端，内核构建与既有测试仍通过）一条不变。
- **退出条件**：只有当内核自身需要「动态插件的一等身份」（例如 loader 要按来源区分原生/动态、或内核要按后端统计）时，才回到 traits 设计——那是新的内核面，另立需求。判据：出现「内核代码里判断插件形态」的分支。

#### 1.3.2 执行与重入：同线程同步执行，同实例重入排队

- **接口**：guest 在宿主内核线程上执行（wasmtime 同步 API，不开 `async_support`）；宿主→guest 与 guest→宿主 import 在同一调用栈里；**重入不嵌套**：在 guest 执行期间又要进 guest 的调用，进该实例的 FIFO 队列，在最外层桥接返回前统一 drain（`D-M4-04`，§8.8 的异常路径表）。**v1.1 补一条**：wasmtime 对组件实例有重入检查，**带返回值的同步回调链 A→B→A 队列接不住**，只能返回 `err("reentrant …")`——这是 wasmtime 的硬限制（§1.3.3 代价③、账本 W-17）。
- **为什么不另开线程**：内核状态是 `Rc`/`RefCell`（不变式 1），服务调用同步返回。把 guest 放到线程里，服务调用就变成「内核线程等别的线程」，这是给内核加一条它没有的语义。同线程同步反倒与原生插件一致：一个慢插件占住内核线程，原生也是这样——所以真正的护栏是限额，而不是线程。
- **代价**：①一个死循环插件在触发限额前会占住内核线程，所有插件都被拖住（原生插件同样如此）；②同实例重入的「谁先跑」与原生嵌套不同（宿主→guest A→事件→guest A 的第二个回调排在当前调用返回前，而不是立刻嵌套）——计入账本 W-08；③**跨实例的同步回调链也不成立**（A→B→A）：wasmtime 对组件实例有重入检查（上游 issue #9600），那种调用直接返回 `err("reentrant …")`，队列接不住——队列只接「不需要返回值」的重入（事件、定时器回调）；④动态服务调用跨 Store，两边各记一次预算（§8.2）。
- **退出条件**：若实测 epoch 中断不可用（目标平台不支持、或精度满足不了时间上限），退成「只有 fuel」：时间上限这一项就没有墙钟含义，得改口径（走变更单给 pm），不能假装还是「时间片」。

#### 1.3.3 契约分两半：宿主实现的接口编译期固化，插件之间的服务接口不固化（v1.1 改）

- **前提（参照实现怎么做的）**：dsh 的 Cordis 里**没有「服务接口」这个东西**——服务就是「名字 + 任意值」（`provide(name, value, check)`），类型只是 TypeScript 的声明合并，内核不做校验。所谓「一个包定义接口、另一个包实现」，是**两个包之间的编译期约定**（实现方继承定义方的抽象类），内核从头到尾只看见 provider 登记时那一行名字。这一点决定了我们该对齐什么：**名字与生命周期语义对齐，类型对齐放在插件各自的编译期**。
- **结论（v1.1）**：契约分两半。
  1. **宿主实现的接口**（日志 / 定时器 / 清理登记 / 事件 / 配置）写在 `cordis:plugin@0.1.0` 里，由宿主 `bindgen` 编进来——宿主得知道拿什么类型接，所以这一半仍是编译期固化（和 dsh 里 `ctx.logger` / `ctx.timer` 由宿主提供是一回事）。
  2. **插件之间互相提供的服务接口**不登记、不固化：两个插件各自用同一份 WIT 包编译，宿主只按**接口全名**（`cordis:plugin-services/…@0.1.0`）把消费方的 import 转发给提供方的 export。**加一种服务接口不需要宿主发版**，也不需要宿主认识它（宿主那两张表里没有它，就走动态桥：§6.4、§8.2）。
- **代价**：①动态接口只能传**值**——含 `resource` 的接口不能走动态路径（resource 句柄是 Store 作用域的，跨 Store 的编号没有意义），装载前就判掉并给可读错误（`wasm.interface_unsupported`，§7.5）；②类型错误从宿主编译期挪到**装载期**（宿主拿两边组件自带的类型做结构比对，§8.1 第 2 步），不再是编译期；③**同步回调链不成立**：wasmtime 的组件重入检查不允许 A→B→A（上游 issue #9600），动态路径那条调用返回 `err("reentrant …")`；回调要走事件 / 定时器（账本 W-17）；④provider 陷阱要变成 consumer 的一次 `err`，所以动态接口统一 `result<_, string>`（§8.2）；⑤多一条绑定路径，实现与用例都多一份（§8.2、W-M4-13）。
- **为什么不做「宿主不解析、纯透传句柄」**：那等于放弃类型化、把序列化/反射搬进契约，正是 Kill criteria 里警告的「退回序列化边界」；本方案的动态桥传的是 WIT 值（带类型），不是 JSON 字节。
- **退出条件**：若实测发现 `func_new` + `Val` 转发在跨 Store 调用上不可行（递归/重入被 wasmtime 拦住且排队之后仍会死锁），或动态路径的调用延迟把 §9.5 的线踩穿 → 退成 v1.0 的「宿主认识所有服务接口」（`WasmConfig.dynamic_services = false` 就是这个开关，§7.3）。此时 U-M4-06 重新打开，走变更单给 pm。判据：W-M4-13 红，且不是实现缺陷而是 wasmtime 限制。

### 1.4 实现层决定一览（`D-M4-xx`，不另立 ADR）

| 编号 | 决定 | 在哪 |
| --- | --- | --- |
| D-M4-01 | 动态插件做成原生 `Plugin` 适配器，不新增 `PluginLoader` trait，内核不改语义 | §1.3.1、§5.1 |
| D-M4-02 | 契约分两半：宿主实现的接口编译期固化；插件之间的服务接口走动态桥，宿主不参与（v1.1） | §1.3.3、§5.4 |
| D-M4-03 | guest 在内核线程上同步执行，不开 `async_support`、不另开插件线程 | §1.3.2、§5.3 |
| D-M4-04 | 重入不嵌套：进 FIFO 队列，最外层桥接返回前 drain；带返回值的 A→B→A 同步链接不住（wasmtime 重入检查，返回 `err`） | §1.3.2、§8.2、§8.8 |
| D-M4-05 | guest 的每条 `effect` 1:1 映射成一条内核 effect；另加 `wasm:stop`（注册最晚）与 `wasm:instance`（注册最早）两条端点 effect | §5.6、§8.4 |
| D-M4-06 | 超限 / 陷阱转 fiber `Failed` 走 `restart` + `apply` 返回错，不加内核 API | §8.5 |
| D-M4-07 | 热换复用 `reload_entry` / `reload_entry_with` / `current_factory`，不做两阶段 | §8.6 |
| D-M4-08 | 组件字节读走 `FileStore` 新增的缺省方法 `read_bytes`，不另起第二条文件接缝 | §4、§9.1 |
| D-M4-09 | guest 侧（SDK + 示例）放独立 cargo workspace，CI 单独构建；宿主测试用 `CORDIS_WASM_FIXTURE_DIR` 指产物 | §9.2 |
| D-M4-10 | 事件与服务走 WIT 类型；配置走 JSON 文本（与原生 `Config = Value` 同源） | §7.1 |
| D-M4-11 | 不授任何 WASI 能力（wasi import 绑 trap stub）；hello 的输出走宿主日志接口 | §1.2、§8.7、U-M4-05 |
| D-M4-12 | 服务接口两条绑定路径：宿主认识的走类型化代理（原生消费者可用），不认识的走动态桥；服务函数统一 `result<_, string>` | §6.4、§8.2 |
| D-M4-13 | 运行期取一个组件没 import 的服务一律拒绝（`wasm.service_denied`）；v1.1 起依赖面以组件 import 为准，不看清单 | §8.2 |
| D-M4-14 | 限额只从宿主来，清单不能改限额 | §6.3 |
| D-M4-15 | 观察面 = `wasm` 服务（注册表快照）+ 日志 + 错误码；不新增 `wasm/*` 事件、不记时间戳 | §10.2、§10.3 |
| D-M4-16 | 14 个 `wasm.*` 错误码加进 `cordis-core::ErrorCode`（加性，与 M3 的 `hmr.*` 同口径） | §7.5 |
| D-M4-17 | 版本判定：宿主只支持自己这个次版本；插件 `api` 用 semver 范围覆盖判定 | §6.5 |
| D-M4-18 | `wasmtime` pin 到次版本；升级是独立工单，验收 = W-M4 用例全绿 + 实测表重填 | §9.1 |
| D-M4-19 | `cordis-runtime` 的 `wasm` feature 默认关（宿主显式开）；`cordis-wasm` 不在默认依赖里 | §9.1、§9.3 |
| D-M4-20 | 服务消费在 `apply` 时解析一次；提供方退役触发内核收敛 → 本 fiber 重激活（重新实例化） | §8.2 |
| D-M4-21 | 未在宿主注册表登记的服务接口走**动态桥**：`LinkerInstance::func_new` 建宿主转发函数、`Func::call(&[Val])` 调 provider 的 export、按接口全名匹配（v1.1，U-M4-06 定案） | §1.3.3、§8.2 |
| D-M4-22 | 动态服务的内核登记名 = 组件 export 的**接口全名**；用新增的 `Context::provide_named` 登记（`ServiceKey` 装不下运行期名字） | §1.3.1、§7.3 |
| D-M4-23 | 清单不再声明 `provides` / `requires`：服务依赖与提供从组件类型（import / export）推导，单一事实源（v1.1） | §6.1、§7.2 |
| D-M4-24 | 动态接口在**装载期**做类型结构比对（consumer 的 import 类型 vs provider 的 export 类型），不匹配报 `wasm.interface_mismatch` | §8.1、§7.5 |
| D-M4-25 | 动态接口的类型里含 `resource` → 装载前拒绝（`wasm.interface_unsupported`）；resource 只走「宿主↔插件」这条路径 | §1.3.3、§7.5 |
| D-M4-26 | provider 在动态调用里 trap → consumer 这次调用得到 `err("<provider 名> + 原因")`（动态接口统一 `result<_, string>`，**不级联失败**），provider 自身按 §8.5 转 `Failed` | §8.2 |
| D-M4-27 | `WasmConfig.dynamic_services`（默认开）：关掉就退回 v1.0 的「宿主认识所有服务接口」；它是 U-M4-06 的回退开关 | §7.3、§9.4 |

## 2 目标与非目标

**目标**：把 issue #5 的 8 条工作项、PRD 的 12 条 AC 与 3 条退出条件，落到可施工的模块、数据、接口、流程、接线与观测；每条能指到本方案的章节与用例编号。

### 2.1 八条工作项对齐表（issue 工作项 → 承载 → 落点）

| # | 本期做什么（需求文档第 5 章 / issue 原文） | 承载 crate / 模块 | 落点 |
| --- | --- | --- | --- |
| 1 | 宿主与插件的契约：生命周期（初始化、配置、启动、停止）、服务提供与获取、事件订阅与派发、清理登记（effect / disposer）、日志、定时器、对象能力用 `resource` 表达 | `crates/cordis-wasm/wit/cordis-plugin.wit`、`cordis-wasm/src/contract/`（宿主接口绑定 + 可选的服务接口绑定）、`cordis-wasm/src/bridge/dynamic/`（动态服务桥，v1.1）、`guest/cordis-plugin-sdk/`（bindgen 封装） | §7.1、§6.4、§5.4、§5.6、§8.2 |
| 2 | 宿主侧：装载组件；同一插件的多个实例互为隔离、不串状态 | `cordis-wasm/src/host`（`Engine` / `Linker` / 每实例 `Store`）、`cordis-wasm/src/resolve`（`WasmResolver`） | §5.3、§8.1、§8.2 的最后一段 |
| 3 | 权限与限额：按清单授予宿主接口与系统能力；执行时间片与内存上限；清单缺接口在加载前拒绝 | `cordis-wasm/src/manifest`、`cordis-wasm/src/limits`、`cordis-wasm/src/contract`（import 过滤） | §5.3、§7.2、§7.5、§8.1、§11.4 的 U-M4-02 |
| 4 | 插件开发包：给插件作者用的封装与常用辅助（自动登记清理、解析配置） | `guest/cordis-plugin-sdk`（`Plugin` trait、`Ctx`、`effect` / `on` / `timer` / `config` 助手、`export_plugin!`） | §7.4、§8.7 |
| 5 | 事件与回调双向桥接：宿主事件到插件回调；插件事件到宿主总线 | `cordis-wasm/src/bridge/events`（按事件表挂 hook 与发点） | §8.3、§10.1 的 W-05–W-09 |
| 6 | 清理语义：插件登记的清理在卸载时按序执行一次；插件崩溃或超限被终止时转为该插件的失败状态，不波及其他插件 | `cordis-wasm/src/bridge/effects`、`cordis-wasm/src/fault` | §8.4、§8.5、§10.1 的 W-10–W-11 |
| 7 | 热换与回滚：新版本激活成功后再切换，失败保留旧版本 | 复用 `cordis_loader::tree::EntryTree::reload_entry` / `reload_entry_with` / `Entry::current_factory`；`cordis-wasm` 的工厂在解析期钉住旧字节 | §8.6、§9.3 第 8 步 |
| 8 | 版本校验：清单里的契约版本范围与宿主版本比对 | `cordis-wasm/src/manifest`（semver 范围）+ `cordis-wasm/src/contract`（宿主契约版本） | §8.1 第 1 步、§6.5 |

**交付物**（issue 原文）：`crates/cordis-wasm`（宿主侧）与 `cordis-plugin-sdk`（guest 侧）；示例插件 + 集成测试（加载 / 服务 / 事件 / effect / 卸载 / 热换）。落点见附录 B。

### 2.2 非目标

见 §1.2（需求文档七条 + 本方案明确不做六条）。任何一条被施工时「顺手做掉」，都是范围变更，走变更单给 pm。

## 3 AC 覆盖表（方案级）

| AC | 判定方式（方案侧落点） | 用例 ID | 章节 |
| --- | --- | --- | --- |
| 验收 1：四个生命周期阶段各有一次记录、进入激活态 | guest 在自己四个阶段各写一条可观察记录（宿主侧的 `wasm` 注册表 + guest 侧经日志外送）；断言 `InstanceSnapshot.phase` 最终为 `Active`、阶段性记录 init / configure / start 各 1 条、卸载后 stop 1 条 | W-M4-01 | §5.5、§8.1、§10.3 |
| 验收 2：一个插件提供服务、另一个插件或宿主侧消费者调用 | 两条路径各一条：①**登记接口**——宿主绑定表把「WIT export 接口 → 原生 trait 代理」接起来，宿主用 `ctx.get` 取到代理并调用；②**动态接口**——宿主不认识的接口，另一个 guest 用 import 调用，宿主按接口名转发 `Val`（W-M4-13）。两条都断言返回值与调用计数 | W-M4-02、W-M4-13 | §5.6、§7.1、§8.2 |
| 验收 3：宿主事件到插件、插件事件到宿主与其他监听者 | 宿主 `emit` 命中 guest 的 `on-event`；guest `emit` 命中宿主监听者与另一个 guest 监听者；断言两侧记录与顺序 | W-M4-03 | §8.3、§10.1 W-05–W-09 |
| 验收 4：卸载时清理按序各执行一次 | guest 登记三条清理（A / B / C）；卸载后断言三条各 1 次、无重复；顺序按 D-M4-05（与原生一致：逆注册序）——见 U-M4-01 | W-M4-04 | §8.4、§5.6 |
| 验收 5：卸载后宿主里该插件的服务注册、事件监听、定时器、清理登记均不在 | 卸载后断言内核侧的 service 实现数 / event hook 数 / timer pending 数 / fiber effects 数为 0；注册表里该实例状态 `Disposed` 且条目消失；`Weak` 探测：实例数据已被释放 | W-M4-05 | §8.4、§10.3 |
| 验收 6：缺接口、版本不兼容、超限、崩溃四类被拦截或终止并给出可读错误 | 四条负向用例逐条跑，断言错误码（`wasm.interface_missing` / `wasm.api_version` / `wasm.limit_memory` 或 `wasm.limit_time` / `wasm.trap`）与错误消息里出现插件名与原因 | W-M4-06a–d | §7.5、§8.1、§8.5 |
| 验收 7：四类失败后宿主仍能装载与卸载，健康插件的服务调用与事件照常 | 四类失败各跑一遍之后，断言健康插件的服务调用返回预期值、事件记录仍在；宿主再装一个插件、再卸一次都成功 | W-M4-07 | §8.5、§10.1 W-11 |
| 验收 8：热换成功 / 起不来的新版本 | 成功：`reload_entry` 后服务由新版本提供（版本号可查）、旧实例清理记录 1 条；失败：新版本激活 trap 时旧版本继续服务、错误在注册表与 reload 结果里可见 | W-M4-08a / W-M4-08b | §8.6、§9.3 第 8 步 |
| 验收 9：移除动态后端后内核构建与既有测试通过 | `cargo build -p cordis-core -p cordis-loader` + `cargo test -p cordis-core -p cordis-loader` + 全量 `cargo test --workspace`（不含 `cordis-wasm`）；并断言 `cargo tree -p cordis-core` 里没有 wasmtime | W-M4-09 | §9.1、§9.4 |
| 验收 10：只用 SDK 写示例并编译成组件 | `guest/hello` 的 `Cargo.toml` 只依赖 `cordis-plugin-sdk`；`cargo build --target wasm32-wasip2` 产出组件；用该组件跑验收 1–4 的四个用例 | W-M4-10 | §7.4、§9.2 |
| 验收 11：同一示例的原生形态与动态形态同组用例断言一致 | 一组共享行为用例（生命周期 / 服务 / 事件 / 清理，§10.1 的 W-01–W-14）各跑两遍（原生 fixture 与 guest 实现成对），逐条比对状态变化、事件顺序、清理顺序、错误语义 | W-M4-11 | §10.1、§7.2 |
| 验收 12：照第一个使用场景从零写 helloworld 插件，装进测试宿主并启动 | 按 §9.3 的步骤做一遍：guest 只依赖 SDK、构建成组件、宿主 `--features wasm --example wasm_host` 启动后终端出现 `helloworld`；宿主源码未改（`git status` 无宿主改动）、宿主二进制没重编（构建产物时间戳与 hash 不变） | W-M4-12 | §8.7、§9.3 |

**W-M4-13 是 v1.1 新增的 Wasm 专属用例**（宿主不认识的服务接口：A 定义 WIT、B 实现、C 消费，宿主编译期不认识它）——PRD §6 末段已授权「Wasm 专属机制按 issue 三条退出条件加新增用例」，它不是新 AC，挂在验收 2 下。

AC-01–AC-12 一条不改；本表只补「落在哪、谁判、判什么」。**12 条的来源全部是需求文档 v0.4 §6 原文，没有推断项、没有转述项**（PRD §6 的编号与文字逐条对上，见上表第一列）。任何一条要改（包括断言口径）→ 走变更单给 pm。

### 3.1 三条退出条件（判据落点）

| 退出条件（issue 原文） | 判据 | 判定命令 / 用例 |
| --- | --- | --- |
| 全流程且不泄漏资源 | AC-01–AC-05 全绿；卸载后内核侧四类登记为 0、注册表条目消失、实例数据（`Rc`）已被释放 | W-M4-01–05、W-M4-05 |
| 缺接口 / 版本不兼容 / 超限 / panic 均被明确拦截并给出可读错误 | AC-06 / AC-07 全绿；四条错误的 `code` 与 `message` 都能指到插件名与原因为止 | W-M4-06a–d、W-M4-07 |
| 内核零特化：移除动态后端时内核仍可编译运行 | `cordis-core` / `cordis-loader` 的构建与测试在没有任何 `cordis-wasm` 成员参与的图里通过；`cargo tree -p cordis-core` 无 wasmtime | W-M4-09 |

### 3.2 七项指标（PRD §7 原样）

| 指标 | 口径 | 基线 | 目标 | 判定 |
| --- | --- | --- | --- | --- |
| 全流程用例通过率 | 加载 → 激活 → 服务 → 事件 → 卸载 集成用例通过数 ÷ 总数 | 0%（今天没有动态装载路径） | 100% | W-M4-01–05 |
| 四类失败拦截 | 缺接口 / 版本 / 超限 / 崩溃 中被拦截并给出可读错误的类型数 | 0/4 | 4/4 | W-M4-06a–d |
| 卸载残留 | 卸载后宿主侧服务注册、事件监听、定时器、清理登记条目数 | 无从测 | 0 | W-M4-05 |
| 内核零特化 | 移除动态后端后内核构建与既有测试 | 通过 | 仍通过 | W-M4-09 |
| 热换与回滚 | 成功热换一次、失败热换保留旧版一次的符合预期次数 | 无从测 | 各 1 次 | W-M4-08a / b |
| 语义对齐 | 同一组生命周期 / 服务 / 事件 / 清理用例在原生与动态上的断言一致条数 ÷ 总数 | 今天没有动态插件 | 100% | W-M4-11 |
| 第一个使用场景走通 | 照 PRD §3 从零写输出 helloworld 的插件、装进宿主并启动，终端出现 helloworld，且未改宿主源码、未重编宿主 | 0（今天要写原生插件并编译进宿主） | 1 次 | W-M4-12 |

指标是本期验收判定，不承诺插件采用率、生态规模这类上线结果（PRD §7 末段原样）。

## 4 现状与改动点

**现状（`main` @ `081c756`，2026-12-22 复核）**：workspace 9 个成员（`cordis-core` / `cordis-core-macros` / `cordis-loader` / `cordis-runtime` + 5 个插件包）。已有：内核对象模型 + `schema` + 两段式 / volatile；loader 的 entry 树 / group / include / patch / YAML / 观察 / 自 dispose / `reload_entry`；执行器的 tokio current_thread + LocalSet 与 `StdFileStore`；M3 的 timer / logger-console / hmr / 组合导出。**没有**：`cordis-wasm`、WIT 契约、guest SDK、任何组件装载路径；`FileStore` 只有文本读（`read` / `write`），读不了 `.wasm`；`cordis-core` 里没有 `PluginLoader` 这个 trait（M1 的 D-10 把「`PluginLoader` 在 M4 定」留成了待定项，本方案落成不用，见 §1.3.1）。

**改动点（按 crate）**

| 位置 | 改什么 | 性质 |
| --- | --- | --- |
| `crates/cordis-wasm/`（新） | 宿主侧：宿主接口绑定、**动态服务桥**（v1.1：`func_new` 转发 + 类型比对）、清单解析与版本校验、`Engine`/`Linker`/`Store`、`WasmPlugin` / `WasmPluginFactory` / `WasmResolver`、桥接（events / effects / services / timers / logs）、限额与故障、`wasm` 注册表服务、README 与 WIT 包 | 新增 |
| `guest/cordis-plugin-sdk/`（新，独立 workspace） | guest 侧：WIT bindgen 封装、`Plugin` 四阶段 trait、`Ctx` 助手（`effect` / `on` / `emit` / `timer` / `log` / `config`）、`export_plugin!` | 新增 |
| `guest/hello/`（新，独立 workspace） | 第一个使用场景的示例插件：只依赖 `cordis-plugin-sdk`，激活时输出 `helloworld` | 新增 |
| `crates/cordis-core/src/error.rs` | 新增 14 个 `wasm.*` 错误码（§7.5） | 加性（`ErrorCode` 已 `#[non_exhaustive]`；与 M3 加 `hmr.*` 同口径） |
| `crates/cordis-core/src/context.rs` | 新增 `Context::provide_named(name: &str, value: Rc<dyn Any>)`（内部同 `service::provide`；名字取 `Rc<str>`，因为动态接口名在装载时才知道）；**语义代码一行不动** | 加性（不认 wasm、不改既有入口；`Context::service(name)` 早就是动态名字） |
| `crates/cordis-loader/src/fs.rs` | `FileStore` 加一个**带缺省实现**的方法 `read_bytes(&Path) -> Result<Vec<u8>, FileError>`（缺省 = `read` 的 UTF-8 字节）；`MemoryFileStore` 增二进制条目与对应的读写 | 加性（缺省方法，既有实现不改也能编） |
| `crates/cordis-runtime/` | 新增可选依赖 `cordis-wasm`（feature `wasm`，默认关）；`StdFileStore` 覆盖 `read_bytes`（`std::fs::read`，本仓库唯一碰 fs 的地方）；新增 `examples/wasm_host.rs`（`required-features = ["wasm"]`，库内示例，不是 CLI） | 加性 + 一处接线 |
| `crates/cordis-runtime/tests/` 与 `crates/cordis-wasm/tests/` | M4 用例（§10.1 / §3 的 W-M4 编号）与 fixtures | 新增 |
| `scripts/check-deps.sh` | 新增两条 tree 断言：wasmtime 只在 `cordis-wasm`（以及 `cordis-runtime` 的 `wasm` feature）的树里；`cordis-core` / `cordis-loader` 的树里没有 wasmtime / wasm 相关 crate | 门禁 |
| `Cargo.toml` | workspace 成员 +`cordis-wasm`；`guest/` 是独立 workspace（不并入宿主 workspace，理由见 §9.2） | 配置 |
| `docs/`、`wiki/` | 契约 API 面、rooftop §6 勾选、`AGENTS.md` §4 第 4 条的措辞、`docs/plugin-distribution.md` 的接口面（附录 A） | 文档同步（实施段做，本单不改仓库文档） |

**本次不改**：`cordis-core` 的语义代码（Context / Fiber / Effect / Event / Service 的既有函数一个不动，只加 `provide_named` 一个入口与错误码）；`cordis-loader` 的树、patch、include、compose、重载入口（`reload_entry` 原样用）；5 个 M3 插件包；`docs/plugin-distribution.md` 的发布链路（属可选 B）。

## 5 总体设计

### 5.1 组件与依赖

```text
  guest 侧（wasm32-wasip2）          宿主侧（本仓库）
  ┌──────────────────────┐          ┌──────────────────────────────────────────┐
  │ cordis-plugin-sdk    │  WIT     │ cordis-wasm                              │
  │  (bindgen + 四阶段)   │◀────────▶│  清单/版本校验 · 宿主接口表 · 限额/故障      │
  └──────────┬───────────┘  契约     │  WasmPlugin / Factory / Resolver         │
             │ 只依赖 SDK           │  bridge: events / effects / services     │
  ┌──────────▼───────────┐          │  注册表服务 wasm                          │
  │ hello.wasm           │  编译产物 │  └─── wasmtime: Engine / Store / Linker  │
  └──────────────────────┘          └───────────────┬──────────────────────────┘
                                                     │ 实现 cordis-core::Plugin
                            ┌────────────────────────▼───────────────────────────┐
                            │ cordis-core 内核（零改动）                            │
                            │ Context / Fiber / Effect / Event / Service / Plugin  │
                            └────────────────────────┬───────────────────────────┘
                                                     │ PluginResolver / PluginFactory
                            ┌────────────────────────▼───────────────────────────┐
                            │ cordis-loader（entry 树 / reload_entry / FileStore）  │
                            └─────────────────────────────────────────────────────┘
```

三个要点：

- **动态后端只在 `cordis-wasm` 里**。宿主不装这个 crate（或关掉 `cordis-runtime` 的 `wasm` feature）时，构建图里没有 wasmtime，内核与 9 个既有成员完全不受影响（AC-09）。
- **`cordis-wasm` 通过两条既有的注入口接进宿主**：`PluginResolver`（把 `name` 解析成工厂）与 `PluginFactory`（把工厂装成 fiber）。这两条是 M2 已交付的接缝，本期不新增接缝。
- **宿主能力不新增进内核**：日志用内核的 `Logger` 门面，定时器用一个注入端口（`TimerPort`，宿主用 M3 的 `TimerService` 实现），文件访问走 loader 的 `FileStore`。内核不认识时间、文件、wasm（不变式 6）。

### 5.2 crate 边界（每条都能检查）

| crate | 允许的正常依赖 | 明确不允许 | 检查方式 |
| --- | --- | --- | --- |
| `cordis-wasm` | `cordis-core` · `cordis-loader`（`FileStore` / `PluginFactory` / `PluginResolver` / `ScopeMarkers`）· `wasmtime`（开 `component-model` 与 `cranelift`，**不开** `async`）· `yaml-rust2`（清单解析，与 loader 同一份）· `semver`（版本范围）· `serde_json`（配置文本）· `sha2`（产物指纹，可选，见 §10.3） | tokio / 异步运行时 / HTTP / fs crate / `notify` / `std::fs` / `std::process` / `std::net` | 新 tree 断言（§9.1） |
| `cordis-core` | 现状不变 | wasmtime / 任何 wasm 相关 crate | 既有 tree 断言 + 新断言 |
| `cordis-loader` | 现状不变（`FileStore` 多一个缺省方法，不新增依赖） | 同上 | 既有 tree 断言 + 新断言 |
| `cordis-runtime` | 现状 + 可选 `cordis-wasm`（feature `wasm`） | 多线程运行时（`rt-multi-thread`） | 既有断言保留；`wasm` 关掉时树里不出现 wasmtime |
| `guest/*`（独立 workspace） | `cordis-plugin-sdk` 只依赖 `wit-bindgen`（再导出 `cordis:plugin@0.1.0` 绑定）；`hello` 只依赖 `cordis-plugin-sdk` | 任何宿主 crate（`cordis-*`） | guest 侧的 `cargo tree` 断言：`cordis-` 一个都不出现（AC-10 的「示例只依赖插件开发包」） |

**为什么 `cordis-wasm` 允许 `std::thread`**：epoch 中断要别处推进 epoch（`Engine::increment_epoch`），那是一个只碰 `Engine`（`Send`/`Sync`）、不碰内核状态的定时器线程。这是本 crate 唯一的跨线程动作，写在这里免得后面当成越界。自动推进默认关（`WasmConfig.auto_tick = None`），测试与需要确定性的宿主用 `WasmHost::advance_epoch()` 手动推进（§9.5 的 `epoch` 条目）。

### 5.3 执行模型与限额（最需要评审的一段）

**一句话**：一个宿主一份 `Engine`，一个插件实例一份 `Store`，guest 在宿主内核线程上同步跑，每次进 guest 之前重设 fuel 与 epoch 预算，内存用 `StoreLimits` 卡。

| 机制 | 落法 | 边界 |
| --- | --- | --- |
| `Engine` | 一个 `WasmHost` 一份，`Config` 显式设：`consume_fuel(true)`、`epoch_interruption(true)`、`max_wasm_stack(默认 512 KiB)`、**不开** `async_support`；组件模型按版本默认开，但方案**显式设**，不赌默认值 | `Engine` 共享，`Component` 可跨实例复用（`Component: Clone`） |
| `Store` | 每个插件实例一份：`Store<HostState>`，`HostState` 装「该实例的 `Context`、桥接器、注册表句柄、限额状态、契约」；实例数据是 `!Send`（`Rc`），所以 `Store` 也在内核线程上 | 一个实例一份，不共享内存；同组件多实例 = 多份 `Store`，互不可见 |
| 执行时间片（墙钟） | `store.set_epoch_deadline(ticks)`，`ticks = ceil(time_ms / tick_ms)`；`tick_ms` 宿主配（建议 5 ms，待实测）；每次进 guest 前重设 | 精度 = `tick_ms` 与 guest 内 epoch 检查的粒度之和；**预算按「一次调用」算**，不是按激活期总时长 |
| 执行预算（指令数兜底） | `store.set_fuel(fuel)`；每次进 guest 前重设；`Config::consume_fuel(true)` | fuel 与墙钟不线性对应（不同 CPU / 版本），所以它只是兜底，时间上限以 epoch 为准 |
| 内存上限 | `store.limiter(\|s\| &mut s.limits)`，`StoreLimitsBuilder::memory_size(bytes)` + `table_elements` / `tables` / `memories` / `instances` = 1024 / 4 / 2 / 8（各 1 装不下任何真组件，见 §0 勘误 2）；**limiter 拒绝时在 `HostState` 里置一个 `denied = Memory` 标记**，用于分类错误 | 只管 guest 线性内存与表；宿主侧的分配（组件编译、`Component` 缓存）不在这里，见 §9.5 |
| 句柄上限 | `store.set_max_component_handles(默认 1024)` | 防 resource 句柄泄漏把宿主拖垮 |
| 资源与栈 | `Config::max_wasm_stack`（防深递归打穿宿主栈）；宿主递归调用深度（桥接层）用 `depth` 计数卡住，超了报 `wasm.trap` | 宿主栈溢出是进程级故障，必须在限额里挡 |
| 超限分类 | 先看 `HostState.denied`（内存）→ `wasm.limit_memory`；否则看 `wasmtime::Trap::trap_code()`：`OutOfFuel` → `wasm.limit_fuel`，`Interrupt` → `wasm.limit_time`；其余 → `wasm.trap` | 分类要稳：错误消息里带 trap 原文，`code` 是稳定面 |
| 时间片归属 | 预算按**每次宿主→guest 调用**算：激活三阶段各一次、`on-event` / `run-effect` / 服务调用各一次；**不是**「插件总生命周期时长」 | 一个长驻插件只要每次调用不超时就不该被杀；一个循环触发事件把它自己耗死的插件，是被那一次调用杀掉的 |

**一个必须写明的后果**：guest 执行期间内核线程被占住。一次 200 ms 的服务调用意味着这 200 ms 里其他插件都不跑。这与新增一个耗时 200 ms 的原生插件一模一样——不是 Wasm 引入的新问题。它也是 PRD §8「插件执行占用宿主线程」那条风险的落点：本期用限额把它收敛到「有界」，不假装能并行。

### 5.4 契约的三层

| 层 | 是什么 | 谁写 | 什么时候定 | 变了要什么 |
| --- | --- | --- | --- | --- |
| ① WIT 包 `cordis:plugin@0.1.0`（§7.1） | **宿主实现的**跨边界类型：生命周期、日志、定时器（`resource`）、清理登记、事件（载荷变体）、配置 | CTO / 宿主维护者 | 宿主构建期（`bindgen!` 编进 `cordis-wasm`） | 加接口 = 升契约次版本 + 重编宿主；不兼容改 = 升主版本 |
| ①′ 服务接口的 WIT 包（**v1.1 新增，不编进宿主**） | 插件之间约定的服务接口：`interface … { … }`；由定义方发布，实现方 export、消费方 import | 插件作者（定义包作者） | 插件各自的构建期 | 两边的接口全名必须一致（含版本）；改了接口两边都要重编——宿主不受影响 |
| ② 插件清单 `manifest.yaml`（§7.2） | 一个插件的事实：名字、版本、契约版本范围、组件入口、订阅 / 发出的事件、用到的宿主能力（**v1.1 起不再声明 `provides` / `requires`**：服务依赖与提供从组件类型推导） | 插件作者 | 分发随插件走 | 字段加性扩展（未知字段拒收，见 §6.1） |
| ③ 宿主侧两张表（§6.4） | ①宿主接口表（事件名 ↔ `Event<T>` ↔ 内核载荷、能力表）；②**可选**的服务接口绑定表（宿主认识的接口 ↔ 原生 trait 代理）。表里没有的服务接口，走动态桥 | 宿主维护者（`cordis-wasm` 的宏与寄存器） | 宿主构建期 | 与 ① 同批；动态接口不需要这张表 |

**「谁说了算」**：**能力看①（组件实际 import 了什么）、授权看②（清单的 `capabilities`）、接线看③（宿主能不能接）**；服务接口不看表——**以组件类型为准**，宿主按接口全名转发，类型在装载期与提供方比对（§8.1 第 2 步）。前三者任何一处对不上，都是加载前拒绝，不进激活。

### 5.5 生命周期映射（AC-01 的落点）

| guest 阶段 | 宿主时机 | 宿主动作 | 失败后 |
| --- | --- | --- | --- |
| —（加载前） | `resolve`（进 fiber 之前） | 读清单 → 校验字段 → 读组件字节 → 编译 → 对版本 / 宿主接口 / 能力 / 事件表（服务接口在这一步只查「含不含 resource」；类型比对在激活时与提供方做） | `wasm.manifest` / `wasm.api_version` / `wasm.interface_missing` / `wasm.capability_denied`；**旧实例不动**（§8.6） |
| `init` | `apply` 开头，实例化之后 | 建 `Store`、绑 `Linker`、`instantiate`、调 `init` | `apply` 返回错 → fiber `Failed` |
| `configure` | `init` 之后 | 调 `configure(config_json)`；配置解析失败由 guest 报回 | 同上 |
| `start` | `configure` 之后 | 调 `start`；成功后把组件 export 的服务接口登记进内核（宿主认识的走类型化代理、不认识的走动态桥，§8.2）与 `subscribe` 的 hook，登记 `wasm:stop` / `wasm:instance` 两条宿主 effect（§8.4） | 同上（内核回滚已登记的 effect） |
| `stop` | 卸载时，由 `wasm:stop` effect 的 disposer 触发 | 调 `stop`；此后宿主→guest 入口一律拒绝（`wasm.stopped`） | 记错误、继续清理（不中断其他 disposer） |

**四个阶段各一次**的保证：`init` / `configure` / `start` 在 `apply` 里各调一次（失败即停，不再往下）；`stop` 由那条 effect 的 disposer 调一次（内核 effect 只清一次）。重复激活（`restart` / 配置变更 / 依赖收敛）会**重新实例化**，四个阶段会再走一遍——与原生插件「重新 apply 一次」同口径；这正是「生命周期语义一致」的含义，不是 bug（§10.1 W-01）。

### 5.6 服务、事件、清理、能力怎么映射

| 原生写法 | guest 怎么写 | 宿主怎么落 | 与原生是否同序 |
| --- | --- | --- | --- |
| `ctx.effect(label, init)` | `Ctx::effect("label", f)`（SDK 助手）→ `effects::register(label)` | 每个 guest effect 1:1 换成一条宿主 `ctx.effect(label, ...)`，disposer 里调 guest 的 `callbacks::run-effect(handle)` | 同序（内核 LIFO，见 U-M4-01） |
| `ctx.provide(key, value)` | 导出 `cordis:plugin-services/…` 接口 | 从组件 export 推导（不看清单）：①接口在宿主绑定表里 → 注册类型化代理（`Rc<Proxy>` 实现宿主 trait）；②不在 → `provide_named(接口全名, WasmService 句柄)`，另一个 guest 的 import 由动态桥转发 | 同名冲突同口径（`lifecycle.service_conflict`）；同名按接口全名算 |
| `ctx.get(key)`（`inject` 依赖） | import `cordis:plugin-services/…` 接口 | 组件 import 的服务接口名进 `Inject::of`；`apply` 时解析一次：登记接口拿到宿主代理、动态接口绑到提供方的 export | 同（依赖退役触发收敛 → 本 fiber 重激活） |
| `ctx.on(event, Hook::plain(..))` | 清单 `subscribe` + 导出 `on-events::on-event` | 激活成功后为每个订阅挂一条 `ctx.on(Event<T>, Hook::plain(..))`，钩子里把载荷转成 guest 类型并调 `on-event` | 同（同步派发，注册顺序即派发顺序） |
| `ctx.emit(event, payload, scope)` | import `events::emit(payload)` | 按事件表解码，`ctx.emit(&Event<T>, payload, EventScope::Unfiltered)` | 形态替换（原生可选择 `Filtered { ctx }`，guest 只有 `Unfiltered`；账本 W-07） |
| `timer.timeout_once(ms, ..)` | `timers::after(ms)`（返回 `scheduled` resource） | 注入的 `TimerPort`（宿主用 M3 的 `TimerService`）排一次；到点由适配器调 guest `callbacks::on-timer(handle)` | 同（都是挂在当前 `ctx` 上的 effect） |
| `ctx.logger("x").info(..)` | `logs::info(msg)` | `ctx.logger("wasm").info(msg)`，label 里带插件名 | 同（走同一套 exporter / 阈值） |
| `inject` 声明缺依赖 → `Pending` | 组件 import 的服务接口 | 由 `WasmPlugin::inject()` 返回 `Inject::of(组件 import 的服务接口名)`（v1.1：不再从清单取，与 dsh 的 `inject` 由插件自己声明同口径） | 同（内核依赖解析不感知插件形态） |

**「对象能力用 resource 表达」落在哪**：`timers` 的返回值就是一个 WIT `resource scheduled`（带 `cancel`），句柄由宿主持有，guest 只拿到不透明句柄；句柄的生命周期跟 `Store` 走，宿主在 `wasm:instance` 的 disposer 里统一回收。宿主实现的接口里**只有这一处**用 resource——因为它是唯一的「活对象」；服务本身不进 guest（guest 通过 import 接口直接调）。

**v1.1 的补充**：resource 只能在**同一个 `Store`** 里传（句柄是那张表的索引）。所以「插件 A 造的 resource 交给插件 B 用」做不到，含 resource 参数/返回值的**服务接口不能走动态路径**——装载前判掉（`wasm.interface_unsupported`，§7.5）。要传就得所有插件进同一个 Store，代价是丢每实例内存上限与独立回收，本期不做（账本 W-16）。

### 5.7 装载与装配（怎么接进 entry 树）

1. **解析**：`WasmResolver::resolve(scope, name)` —— 先问内层的 `StaticResolver`（原生插件名单），`ModuleNotFound` 且 `name` 是一个路径时，读 `<dir>/manifest.yaml` + 该清单的 `entry` 指向的组件字节（都走 `FileStore`），编译并做 §8.1 第 1 步的校验，返回 `Rc<dyn PluginFactory>`。解析期出的错是 `ResolveError::Other`（带 `wasm.*` 码），不是 `ModuleNotFound`——「文件在、但不合法」与「没有这个名字」要分得开。
2. **装载**：`Entry::init` 调 `factory.spawn(ctx, config)` → `ctx.plugin(WasmPlugin, config)` → fiber 进 `Pending`（缺依赖）或直接 `apply`。entry 的 `phase` / `error` / `source` 观察面原样可用（loader 不需要为 Wasm 加任何东西）。
3. **多实例隔离**：同一个组件文件装两次（两条 entry，或两条不同配置）→ 两次 `resolve` + 两次 `spawn` → 两份 `Store`。guest 的线性内存、全局、句柄表各是各的。宿主侧的隔离面只有共享的 `Engine`（只读代码缓存）与注册表（只读观察）。**同名服务在两个实例里都提供会撞 `lifecycle.service_conflict`**——要并存就用 entry 的 `isolate`（内核机制，M2 已有），本方案不新增隔离语义。
4. **热换**：走 §8.6，读的是 `reload_entry` 那一条路，`WasmResolver` 与 `WasmPluginFactory` 不用为热换加接口。

## 6 数据模型

本期**没有数据库、没有持久化**。这里的「数据模型」是四张内存 / 文件结构：插件清单、实例账本、限额、宿主两张表（+ 可选的服务接口绑定表）——它们就是联调面，所以要写死字段。

### 6.1 插件清单 `manifest.yaml`（v1）

用途：插件作者写、宿主在 `resolve` 时读、加载前校验。一个插件一份，随插件放。

| 字段 | 类型 | 可空 | 默认 | 说明 |
| --- | --- | --- | --- | --- |
| `manifest` | int | 否 | — | 清单格式版本，本期只能是 `1`；别的值报 `wasm.manifest` |
| `name` | string | 否 | — | 插件名：进 fiber 名、日志 label、注册表键；非空、≤ 64 字符、`[A-Za-z0-9._-]` |
| `version` | string | 否 | — | 插件自身版本（semver）；只用于观察与热换判定，不参与兼容性判断 |
| `runtime` | string | 否 | — | 本期只能是 `wasm-component`；别的值报 `wasm.manifest`（将来做第二个后端时才扩） |
| `api` | string | 否 | — | 契约版本范围（semver 语义，如 `>=0.1.0 <0.2.0`）；与宿主契约版本比对（§6.5） |
| `entry` | string | 否 | — | 组件文件名（相对清单所在目录，不能跳出该目录）；`.wasm` 结尾 |
| ~~`provides`~~ | — | — | — | **v1.1 删除**：提供的服务接口从组件 export 的类型推导（读 `component_type()`）；清单再写一遍就是第二份事实源，两边打架时以谁为准都说不清 |
| ~~`requires`~~ | — | — | — | **v1.1 删除**：依赖的服务接口从组件 import 的类型推导，直接进 `Inject`（与 dsh 的 `inject` 由插件自己声明同口径） |
| `subscribe` | string 数组 | 是 | `[]` | 订阅的事件名（必须在宿主事件表里；事件归宿主，所以这一项仍要声明） |
| `emit` | string 数组 | 是 | `[]` | 会发出的事件名（必须在宿主事件表里；组件确实 import 了 `events`） |
| `capabilities` | string 数组 | 是 | `[]` | 用到的宿主接口能力：`log` / `timer` / `effect` / `event` 四者之一或多个；缺了就拒绝加载（§8.1） |
| （未知字段） | — | — | — | **拒收**，报 `wasm.manifest` 并指出字段名（与 loader 的 entry 选项「未知字段保留」不同：清单是安全边界，宁可拒绝） |

约束与校验（都在 `resolve` 里、进激活之前）：字段类型与取值；`subscribe` / `emit` 的事件名在宿主事件表里（不在 → `wasm.interface_missing`，§0 勘误 5）；`capabilities` 覆盖组件的每个**宿主** import（日志 / 定时器 / 清理 / 事件）；组件 import 的服务接口含 `resource` 时拒绝（动态路径不支持）；服务提供方与消费方的类型比对在激活时做（§8.1 第 2 步）。**服务接口不在清单里，也不再要求宿主认识它（v1.1）。**

### 6.2 实例账本（`InstanceSnapshot`）与状态机

用途：`wasm` 注册表服务（§10.3）的元素；给验收断言与排障看；不落盘，进程内活。

| 字段 | 类型 | 可空 | 默认 | 说明 |
| --- | --- | --- | --- | --- |
| `id` | `InstanceId(u64)` | 否 | 自增 | 实例身份；同名插件重装是新 id（账本保留上一代，状态 `Disposed`） |
| `name` | string | 否 | — | 清单名 |
| `version` | string | 否 | — | 清单版本（热换后看它变没变） |
| `artifact` | string | 否 | — | 产物指纹（组件字节的 sha256 前 16 位；不引 `sha2` 时用字节长 + 首尾 8 字节，见 §7.3） |
| `phase` | enum | 否 | `Loading` | `Loading` / `Configuring` / `Starting` / `Active` / `Stopping` / `Stopped` / `Failed` / `Disposed`（§下表的转移） |
| `error` | `CordisError` | 是 | `None` | 失败原因（`code` + `message`）；成功激活后清空 |
| `limits` | `WasmLimits` | 否 | 宿主配置 | 生效的限额（§6.3），便于断言「按配置生效」 |
| `fuel_used` | u64 | 否 | 0 | 上一次调用的燃料消耗（诊断用；不承诺跨版本可比） |
| `memory_bytes` | u64 | 否 | 0 | 当前线性内存字节数 |
| `calls` / `traps` | u64 | 否 | 0 | 累计进出 guest 次数 / 陷阱次数 |
| `started_at` | — | — | — | **不记时间戳**：观察面不引入时间源（不变式 6 的 Clock 条款）；要时间的宿主自己加 exporter |

状态机（每次转移写一条日志，§10.2）：

| 从 | 到 | 触发 | 备注 |
| --- | --- | --- | --- |
| — | `Loading` | `spawn` | 之后按 `init` / `configure` / `start` 推进到 `Configuring` / `Starting` / `Active` |
| `Loading` / `Configuring` / `Starting` | `Failed` | 任意阶段出错（含实例化 trap） | fiber 同时 `Failed`；`error` 是那个错 |
| `Active` | `Stopping` → `Stopped` | 卸载（fiber 进入 Unloading） | 由 `wasm:stop` 的 disposer 驱动；`Stopped` 之后桥接入口一律 `wasm.stopped` |
| `Active` | `Failed` | 运行期 trap / 超限（§8.5） | fiber 转 `Failed`（走 `restart` + `apply` 返回错的路径） |
| 任意 | `Disposed` | `Store` 被丢弃 | 账本条目保留到宿主查询，便于验收「卸载后还在不在」 |

### 6.3 限额（`WasmLimits`，宿主配置给，清单不能改）

| 字段 | 类型 | 默认（**建议值，未实测**，见 §9.5 / §11.4 的 U-M4-02） | 说明 |
| --- | --- | --- | --- |
| `fuel` | u64 | 50_000_000 | 每次调用的燃料上限（兜底；触发 `wasm.limit_fuel`） |
| `time_ms` | u64 | 250 | 每次调用的墙钟上限（`0` = 不设，即只靠 fuel；触发 `wasm.limit_time`） |
| `tick_ms` | u64 | 5 | epoch 推进粒度；精度 = 它与 guest 内检查粒度的和 |
| `memory_bytes` | usize | 32 MiB | 单实例线性内存上限（触发 `wasm.limit_memory`） |
| `max_handles` | u32 | 1024 | 单实例 resource 句柄上限 |
| `max_stack_bytes` | usize | 512 KiB | wasm 栈上限（按 `Config::max_wasm_stack`） |
| `max_instances` | usize | 64 | 一个宿主同时活着的实例数上限（保护宿主，不是保护插件） |

**为什么清单不能设限额**：清单来自第三方，能把上限往高调就等于没有上限。限额只从宿主来（`WasmConfig`），按 entry 覆盖也要走宿主自己的配置。

### 6.4 宿主侧两张表 + 可选的服务接口绑定表（v1.1）

用途：把「组件里的接口」对到「宿主的类型」。**表是可选的**：服务接口不在表里照样能跑（走动态桥），在表里就能给原生消费者用。

| 表 | 键 | 值 | 谁提供 | 缺了会怎样 |
| --- | --- | --- | --- | --- |
| 宿主接口表（必有） | 事件名（如 `hello/ping`）/ 能力名（`log` / `timer` / `effect` / `event`） | 内核 `Event<T>` 描述符 + 载荷与 WIT 变体分支的双向转换；能力对应的宿主 import 实现（日志走 `Logger`、定时器走注入的 `TimerPort`、清理登记走 `ctx.effect`） | 宿主（`bind_event!` 宏 + `cordis-wasm` 内置能力） | 缺一项就报 `wasm.interface_missing`（这些是宿主实现的，必须有） |
| 服务接口绑定表（可选，v1.1） | 接口全名（如 `cordis:plugin-services/greeter@0.1.0`） | WIT 接口 id + 原生 trait / 代理构造函数（`fn(Rc<GuestCall>) -> Rc<dyn Any>`）+ 反向 downcast | 宿主（`bind_service!` 宏） | **不报错**：该接口走动态桥，只有 Wasm 插件的 import 能用它；原生消费者拿不到 |
| （动态桥不需要的东西） | — | 按接口全名在**装载期**从组件里读 import / export 类型，结构比对后转发 `Val` | `cordis-wasm` 内置 | 动态桥只对 `WasmConfig.dynamic_services = true`（默认）生效 |

两个宿主要给的注入物照旧：`TimerPort`（默认由宿主用 `cordis_plugin_timer::TimerService` 实现）与契约版本号（`cordis:plugin@0.1.0` 对应的常量，随契约一起升）。**动态服务接口的版本在接口全名里**（`…@0.1.0`），两边必须一字不差——不在宿主表里不代表不检版本，检的是接口全名。

### 6.5 契约版本的兼容、迁移与回滚

这一段是「数据迁移」在库形态里的对应物——没有表要迁，有的是版本要判。

| 项 | 规则 |
| --- | --- |
| 宿主支持的版本 | 一个常量：`CONTRACT_VERSION`（本期 `0.1.0`）。宿主**只支持自己这个次版本**（`0.1.x`） |
| 插件声明的范围 | 清单 `api` 是 semver 范围（如 `>=0.1.0 <0.2.0`）。判据：范围**覆盖**宿主版本才算兼容；不覆盖报 `wasm.api_version`，消息里给出「插件要求范围 + 宿主版本」 |
| 兼容窗口 | 次版本内加接口算兼容（旧插件照跑）；改签名 / 删接口 / 改语义 → 升次版本号且宿主报「不支持」，升主版本号是另一轮 |
| 迁移（宿主升级时） | 本期没有存量插件，无迁移。以后若宿主升到 `0.2.0`：宿主同时带 `0.1` 与 `0.2` 两份契约绑定，按清单范围分派；不做「插件自动改写」 |
| 回滚（宿主降级时） | 降回去之后，声明 `>=0.2` 的插件会以 `wasm.api_version` 被拒（**可读地拒**，不是崩溃）；这些插件的清单 / 组件文件都还在，降级不删任何东西 |
| 清单格式迁移 | `manifest: 1` 写死；`manifest: 2` 时宿主按自己支持的版本报 `wasm.manifest` 并说明支持到几 |

### 6.6 持久化

无。实例、账本、注册表都在内存里，随进程走；插件文件由宿主 / 分发链路（可选 B）管，本期不落任何状态文件、不写 lockfile。

## 7 接口契约

### 7.1 WIT 契约 `cordis:plugin@0.1.0`

契约的**边界**在方案里钉死：五个宿主给插件的接口（`logs` / `timers` / `effects` / `events-in` / 配置走 `configure` 的参数、不单独开接口）+ 三个插件给宿主的接口（`lifecycle` / `callbacks` / `on-events`）。**v1.1：服务接口不在这份包里**——它是插件之间约定的 WIT 包（下面 `greeter` 那一段只是示例，放在插件自己的包里，宿主不编它）。函数名与签名如下（WIT 的分组与 `use` 细节按施工时的 wasmtime / wit-bindgen 版本落，形状不变）：

```wit
package cordis:plugin@0.1.0;

// —— 宿主给插件（guest import） ——
interface logs {
  debug: func(message: string);
  info: func(message: string);
  warn: func(message: string);
  error: func(message: string);
}

interface timers {
  after: func(delay-ms: u64) -> scheduled;     // 一次
  every: func(period-ms: u64) -> scheduled;    // 周期
  cancel: func(job: borrow<scheduled>);        // 取消（幂等）
  resource scheduled {}                        // 对象能力：句柄生命周期跟实例走
}

interface effects {
  register: func(label: string) -> u32;        // 登记一条清理，返回句柄
  dispose: func(handle: u32);                  // 提前注销（幂等）
}

interface events-in {                          // 插件 → 宿主总线（emit）
  emit: func(payload: event-payload) -> result<_, string>;
}

// 服务接口**不属于** cordis:plugin 这份包：它由定义方发布，宿主不编（v1.1）
// 下面只是形状示例，实际接口在插件自己的 WIT 包里，两边靠接口全名对齐
interface greeter {                            // 例：cordis:plugin-services/greeter@0.1.0
  greet: func(name: string) -> result<string, string>;
}

// —— 插件给宿主（guest export） ——
interface lifecycle {
  init: func();
  configure: func(config-json: string) -> result<_, string>;
  start: func() -> result<_, string>;
  stop: func();
}

interface callbacks {                          // 宿主回调 guest（清理 / 定时器）
  run-effect: func(handle: u32);
  on-timer: func(handle: u32);
}

interface on-events {                          // 宿主事件 → guest
  on-event: func(payload: event-payload);
}

// 载荷变体按事件表生成（本期两个示例事件）
interface event-types {
  variant event-payload { hello-ping(tuple<u32>), hello-pong(tuple<string>) }
}
```

**world 谁来写**：插件作者不手写 world。`cordis-plugin-sdk` 的 `build.rs` 助手按清单 + 作者声明生成 world（`capabilities` 决定 import 哪些**宿主**接口、`subscribe` 加 `on-events`、`emit` 加 `events-in`、作者声明的服务依赖与服务提供一个不落地写进 world），写进 `OUT_DIR` 再喂给 `wit-bindgen`。**清单管「宿主能力与事件」，组件类型管「服务」**（§6.1）：两者对不上，加载前就报错（§8.1）。

**三条边界要写在契约里（也给评审看）**：

1. **事件的载荷是 WIT 类型，不是 JSON 文本**。`event-payload` 变体的每个分支对应一个宿主事件；新增事件 = 契约加一个分支 + 事件表加一行 + 重编宿主。理由：Kill criteria 里的「方案退回序列化边界」是警告信号，跨边界走类型而不是 JSON。
2. **配置是 JSON 文本**（`configure(config-json)`）。因为内核的配置本来就是 `Value`（原生插件的 `Config` 也是从 `Value` 反序列化），不是对象能力，不违反上一条。
3. **`timers` 是宿主接口里唯一的 `resource`**，因为它是唯一的「活对象」。服务对象不进 guest：消费方通过 import 的接口直接调（宿主转给提供方的 export），提供方通过 export 把接口暴露出去。**含 `resource` 的服务接口不走动态路径**（跨 Store 传不了），装载前判掉（v1.1，§7.5）。

### 7.2 清单 v1（示例）

~~~yaml
manifest: 1
name: hello
version: 0.1.0
runtime: wasm-component
api: ">=0.1.0 <0.2.0"
entry: hello.wasm
subscribe: []
emit: []
capabilities: [log]
# v1.1：provides / requires 不再写——从组件 import / export 的类型推导
~~~

字段语义与校验见 §6.1。清单的 `entry` 不能跳出清单所在目录（防一个清单指向宿主任意路径）；`manifest` / `runtime` 是闭集，写别的值就拒绝。**一个插件提供哪些服务、依赖哪些服务**看它组件上的 export / import，不看清单；一个插件要订阅哪些事件、发出哪些事件看清单（事件归宿主，宿主得知道挂不挂 hook）。

### 7.3 宿主 Rust API（`cordis-wasm`）

```rust
pub const CONTRACT_VERSION: &str = "0.1.0";   // 与 WIT 包版本同升

pub struct WasmHost { /* Engine + 注册表 + 配置 */ }
impl WasmHost {
    pub fn new(config: WasmConfig) -> Rc<WasmHost>;
    pub fn registry(&self) -> WasmRegistry;                       // 观察面（§10.3）
    pub fn advance_epoch(&self);                                  // 手动推进 epoch（测试 / 确定性宿主）
    pub fn resolver(self: &Rc<Self>, store: Rc<dyn FileStore>, contract: Rc<Contract>)
        -> Rc<WasmResolver>;                                      // 实现 PluginResolver
    pub fn factory(self: &Rc<Self>, manifest: Manifest, component: Component,
        contract: Rc<Contract>) -> Rc<dyn PluginFactory>;         // 实现 PluginFactory
    pub fn host_plugin(self: &Rc<Self>) -> WasmHostPlugin;        // 提供 `wasm` 服务
}

pub struct WasmConfig {
    pub limits: WasmLimits,
    pub auto_tick: Option<Duration>,
    pub label: String,
    pub dynamic_services: bool,   // v1.1 新增：默认 true；关掉 = v1.0 的「宿主认识所有服务接口」
}
pub struct WasmLimits { /* §6.3 */ }

/// 内核新增的加性入口（`cordis-core`，v1.1）：动态服务名在装载时才知道，ServiceKey 装不下
impl Context {
    pub fn provide_named(&self, name: &str, value: Rc<dyn Any>) -> Result<Disposer, CordisError>;
}

pub struct WasmResolver { /* 内层 StaticResolver + FileStore + 宿主接口表 + WasmHost */ }
impl PluginResolver for WasmResolver {
    fn scope_of(&self, base: &Path) -> ScopeKey;                  // 同 StaticResolver 口径
    fn resolve(&self, scope: &ScopeKey, name: &str)
        -> Result<Rc<dyn PluginFactory>, ResolveError>;           // 路径 → 读清单 / 组件 → 校验 → 编译
}

pub struct WasmRegistry { /* Rc 共享的账本 */ }
impl WasmRegistry {
    pub fn snapshot(&self) -> Vec<InstanceSnapshot>;              // §6.2
    pub fn find(&self, name: &str) -> Option<InstanceSnapshot>;
    pub fn count(&self) -> usize;
}

/// 宿主能力注入：定时器（宿主用 cordis-plugin-timer 的 TimerService 实现）
pub trait TimerPort {
    fn after(&self, ctx: &Context, delay_ms: u64, fire: Rc<dyn Fn()>) -> Result<u64, CordisError>;
    fn every(&self, ctx: &Context, period_ms: u64, fire: Rc<dyn Fn()>) -> Result<u64, CordisError>;
    fn cancel(&self, job: u64);
}
```

`WasmPlugin`（`impl Plugin`）与 `WasmPluginFactory`（`impl PluginFactory`）是适配器的两半：工厂负责「解析期就该知道的事」（清单、版本、接口、编译），适配器负责「纤维期内的事」（实例化、四阶段、桥接、故障）。两者的 `Config` 都是 `Value`：`Value` 的 `validate` 是恒等（`cordis-core` 既有实现），真正的配置校验在 guest 的 `configure` 里——这是本项目里「配置错误报在插件自己身上」的原生写法。

### 7.4 guest SDK（`cordis-plugin-sdk`）

```rust
pub trait Plugin {
    fn init(&mut self, ctx: &Ctx) {}
    fn configure(&mut self, ctx: &Ctx, config: Config) -> Result<(), String> { Ok(()) }
    fn start(&mut self, ctx: &Ctx) -> Result<(), String>;
    fn stop(&mut self, ctx: &Ctx) {}
}

pub struct Ctx { /* 桥接句柄 */ }
impl Ctx {
    pub fn log(&self, target: &str) -> Log;
    pub fn effect(&self, label: &str, cleanup: impl FnOnce() + 'static) -> EffectHandle;  // 自动登记，重复注销无副作用
    pub fn on<E: Event>(&self, handler: impl Fn(E) + 'static);   // 静态订阅：清单里声明过才生效
    pub fn emit<E: Event>(&self, event: E) -> Result<(), String>;
    pub fn timer(&self) -> Timer;                              // after / every / cancel
    pub fn service<S: HostService>(&self) -> S;                 // 只在组件 import 的服务接口里可用
}

pub struct Config;
impl Config { pub fn parse<T: serde::de::DeserializeOwned>(&self) -> Result<T, String>; }

#[macro_export] macro_rules! export_plugin { /* 生成 lifecycle + callbacks + 分派 */ }
```

**SDK 的三个必需助手**（对应 issue 工作项 4 的「常用辅助」）：

- **自动登记清理**：`Ctx::effect` 把闭包存进 guest 的表 + 向宿主登记一个句柄，闭包随 `Ctx` 生命周期结束自动注销（如果还在）；溢出/未实现时不静默丢弃。
- **配置解析**：`Config::parse::<T>()`（serde），错误原样由 `configure` 返回给宿主，成为可读错误的一部分。
- **world 生成**：`build.rs` 里一行 `cordis_plugin_sdk::build::generate_world(...)`，从清单生成 WIT world。

**示例插件**（AC-12 的底本）大概就是：`configure` 里解析空配置，`start` 里 `ctx.log("hello").info("helloworld")`。**输出走宿主日志接口**，不是 guest 直接写 stdout（本期不授 WASI 能力、wasi import 绑 trap stub，见 §0 勘误 3 与 U-M4-05）。

### 7.5 错误码（加进 `cordis-core::ErrorCode`，14 个）

| 码 | 触发条件 | 谁能修 | 消息里必须有什么 |
| --- | --- | --- | --- |
| `wasm.manifest` | 清单读不到 / 解析不了 / 字段非法 / 未知字段 / `entry` 越界 | 插件作者 | 清单路径、字段名、期望值 |
| `wasm.artifact` | 组件字节读不到 / 不是合法 component / 目标架构不支持 | 插件作者 / 宿主 | 路径、wasmtime 的解析错误摘要 |
| `wasm.api_version` | 清单 `api` 范围不覆盖 `CONTRACT_VERSION` | 插件作者 | 插件要求范围、宿主契约版本 |
| `wasm.interface_missing` | 组件 import 了一个宿主不认识的**宿主**接口；`subscribe` 说订阅但组件没 export `on-events`；`emit` 非空但组件没 import `events-in` | 插件作者 / 宿主 | 缺的是哪个接口 / 事件 |
| `wasm.interface_mismatch` | **v1.1**：动态服务接口在消费方的 import 类型与提供方的 export 类型结构不一致（或提供方根本没提供） | 插件作者 | 接口全名、两边类型摘要（函数名 + 参数/返回类型） |
| `wasm.interface_unsupported` | **v1.1**：动态服务接口的类型走不通动态路径——含 `resource`（跨 Store 传不了），或函数返回类型不是 `result<_, string>`（没有错误通道） | 插件作者 | 接口全名、哪个函数 / 参数触发的 |
| `wasm.capability_denied` | 组件 import 了某个宿主接口，但清单 `capabilities` 没声明 | 插件作者 | 哪个接口、要加哪一项 capability |
| `wasm.service_denied` | 运行期取一个组件**没有 import** 的服务（v1.1：依赖面以组件类型为准，不看清单） | 插件作者 | 服务名、组件实际 import 的服务集合 |
| `wasm.trap` | guest 陷阱：panic / unreachable / 越界 / 宿主栈 / 重入深度 / 句柄超限以外的运行期错 | 插件作者 | trap 原文、发生在哪个入口（`start` / `on-event` / 服务调用名） |
| `wasm.limit_time` | epoch 到期 | 宿主阈值 / 插件性能 | 上限（ms）、哪次调用 |
| `wasm.limit_memory` | limiter 拒绝（内存超限） | 宿主阈值 / 插件内存 | 上限（字节）、当前请求 |
| `wasm.limit_fuel` | 燃料耗尽 | 宿主阈值 / 插件性能 | 上限（fuel）、哪次调用 |
| `wasm.stopped` | 停用后（`Stopped` / `Disposed`）还有进入 guest 的调用 | 宿主 / 插件 | 插件名、调用入口 |
| `wasm.reload` | 热换时新版本激活失败 | 插件作者 | 根因码（`wasm.trap` 等）+ 旧版本是否装回成功 |

**错误分类的稳定面**：`code` 是机读面（验收断言它），`message` 里必须有插件名与原因（PRD 要求「错误可读」与「指出插件与原因」）。分类算法见 §5.3 的表。

### 7.6 幂等、并发与限流（库形态里的对应物）

| 项 | 这本方案怎么定 |
| --- | --- |
| 鉴权 | 没有网络面。「谁可以装插件」由宿主的解析器名单决定（`WasmResolver` 只认宿主给到的路径），不做权限校验 |
| 幂等 | ①`cancel` / `effects::dispose` 幂等（重复调用无副作用）；②内核 effect 只清一次（既有语义），所以 `stop` 与清理只会各执行一次；③`reload_entry` 是「一次调用一次重装」，重复调用 = 多次重装（每次都是一次完整生命周期），不是幂等操作，调用方要自己决定重试语义 |
| 并发 | 单线程，没有并发；同一实例的调用不可能并行。重入按 §1.3.2 排队 |
| 限流 | 没有 per-request 限流；有两条池级上限：单实例限额（§6.3）、宿主实例数上限 `max_instances`（超了装不上，按 `wasm.trap` + message 说明，见下） |

`max_instances` 超限时用什么码：它既不是插件的内存也不是时间，方案定为 `wasm.trap`（message 说明「宿主实例数上限」）——不新增第 13 个码，因为这种情况是宿主配置问题而不是插件问题；若要更细，评审时提，改码表是加性的。

## 8 关键流程

### 8.1 装载与激活（正常路径）

1. **解析**（`WasmResolver::resolve(name)`）：读 `<dir>/manifest.yaml` → 解析与字段校验（§6.1）→ 读 `entry` 指向的组件字节（`FileStore::read_bytes`）→ `Component::new(engine, bytes)` 编译 → 取 `component_type()`。
2. **加载前校验**（全部在这一步，进激活之前）：①`api` 范围覆盖 `CONTRACT_VERSION`；②`subscribe` / `emit` 的事件名都在宿主事件表里（不在 → `wasm.interface_missing`）；③组件 import 的每个**宿主**接口都认识（否则 `wasm.interface_missing`）；④组件的每个宿主 import 都被 `capabilities` 覆盖（否则 `wasm.capability_denied`）；⑤组件 import 的服务接口里若含 `resource` 或函数返回类型不是 `result<_, string>` → `wasm.interface_unsupported`（动态路径不支持，§8.2）；⑥`subscribe` 非空时组件确实导出了 `on-events`；⑦`emit` 非空时组件确实 import 了 `events-in`。**服务接口不查「在不在宿主表里」**——v1.1 起不分两档，宿主不认识就等激活时走动态桥。任一不过 → 解析失败，**旧实例不受影响**（§8.6）。
3. **返回工厂**：工厂里钉着这次 `resolve` 读到的清单、编译好的 `Component`、契约与限额（§8.6 的回滚要靠它）。
4. **spawn**：`factory.spawn(ctx, config)` → `ctx.plugin(WasmPlugin, config)`。`WasmPlugin::inject()` 返回 `Inject::of(组件 import 的服务接口全名)`（v1.1：从组件类型推导，清单不再声明）；依赖没齐 → fiber `Pending`（与原生一样，不进 `apply`）。
5. **apply**——建 `Store`（`HostState` 装 ctx / 桥接 / 注册表句柄 / 限额 / 故障位）→ 建 `Linker`（宿主 import 按能力表绑；**服务 import 按 §8.2 的两条路径绑**：宿主绑定表里有 → 绑类型化代理；没有 → 绑动态转发函数，此时顺便比对两边类型）→ 实例化 → 记 `Loading` → 调 `init` → 记 `Configuring` → 调 `configure(config_json)` → 记 `Starting` → 调 `start` → 把组件 export 的服务接口登记进内核（§8.2）与 §8.3 的事件 hook → 登记 `wasm:stop` 与 `wasm:instance` 两条 effect → 记 `Active`。
6. **失败**：任一阶段出错（含 trap、超限）→ `Store` 丢弃、已登记的 effect 由内核按 LIFO 回滚（`wasm:stop` 若尚未登记则不会有；`wasm:instance` 会跑，它只是丢 Store）→ `apply` 返回 `Err`（带 §7.5 的码）→ fiber `Failed`，`fiber.error()` 与注册表里都是这个错。

### 8.2 服务：两条绑定路径（v1.1）

**一句话**：提供的服务怎么登记、怎么被消费，看宿主认不认识这个接口。认识的走**类型化代理**（原生消费者也能用），不认识的走**动态桥**（只限 Wasm 插件之间）。**两条路径的内核语义完全一样**：内核里都是「接口全名 → 一个值」，provide 注册成 effect、同 label 冲突、`inject` 按名字等依赖、提供方退役触发依赖方收敛。

| 路径 | 什么时候用 | 宿主要不要认识接口 | 怎么绑 | 原生消费者能用吗 |
| --- | --- | --- | --- | --- |
| 类型化代理 | 接口在宿主绑定表（`bind_service!`）里 | 要（编译期） | bindgen 生成代理实现宿主 trait，`ctx.provide(ServiceKey, proxy)` | 能 |
| 动态桥 | 接口不在表里 | 不要 | `ctx.provide_named(接口全名, WasmService 句柄)`；消费方的每个 import 函数用 `LinkerInstance::func_new` 建成转发函数，`Func::call(&mut store, &[Val])` 转给提供方的 export | 不能（Rust 侧没有这个类型） |

**提供（`start` 成功后）**：

1. 读组件的 export 列表（`component_type()`），取出所有**服务接口**（按接口全名认，不看清单；命名空间 `cordis:plugin-services/…@<版本>`）。
2. **类型化**：接口在宿主绑定表里 → 构造代理（`Rc<Proxy>` 实现宿主 trait，方法里 `call_*` 到 guest export）→ `ctx.provide(key, proxy)`。
3. **动态**：接口不在表里 → `ctx.provide_named(接口全名, Rc::new(WasmService { … }))`。`WasmService` 是给桥接层用的句柄（提供方实例 + 接口的 export 索引），**不是给原生代码 downcast 的**——`ctx.service(name)` 查得到它，但只有桥接层认这个类型。
4. 每条服务就是一条内核 effect（`provide` 的语义），所以卸载时按 LIFO 自动下线、`lifecycle.service_conflict` 照样生效（同名按接口全名算）。

**消费（`apply` 时）**：

1. 对组件 import 的每个服务接口全名，`inject` 已经保证有提供方；`ctx.service(全名)` 取出值。
2. **类型化**：拿到 `Rc<dyn Trait>` 代理，绑进 `Linker`（export 名 = 接口全名）。
3. **动态**：拿到 `WasmService` 句柄 → **激活期类型比对**：consumer 的 import 类型 vs provider 的 export 类型（按函数名、参数类型、返回类型逐项比结构）→ 不一致就 `wasm.interface_mismatch`，`apply` 失败、fiber `Failed`（旧实例不受影响，§8.6）；一致 → 为 consumer 的每个 import 函数建一条 `func_new`，闭包里把 `Val` 转发给提供方的 `Func`。
4. 每次转发照 §6.3 **重设两边的每次调用限额**（consumer 这一次、provider 那一次各记一次预算）。跨 Store 的调用在同一个内核线程上同步完成，不额外起线程。

**错误语义（动态路径）**：

- **动态接口的函数返回类型必须是 `result<_, string>`**（加载前检查，§8.1 第 2 步）。这样宿主有地方报错：provider 陷阱、重入被拦、提供方没了——都变成这一次调用的 `err("<原因>")`（含 provider 名），**consumer 不跟着失败**（AC-07 的隔离在动态路径上照样成立）。provider 自己按 §8.5 转 `Failed`。
- **重入**：wasmtime 对组件实例有重入检查（上游 issue #9600 说得直白：组件调用重入不被允许），所以 **A→B→A 的同步回调链不成立**——那条调用返回 `err("reentrant …")`，不级联。回调类语义请走事件或定时器（经内核回到稍后一轮，天然不重入）。这是 dsh 与我们的差别（JS 里同步回调是允许的），记进账本 W-17。
- 提供方退役 → 内核收敛 → consumer 重激活（重新实例化、重新绑），与原生一致（W-05）。

**依赖与权限（v1.1 的清单变化）**：服务依赖与提供**从组件类型推导**，清单不再声明 `provides` / `requires`。组件 import 了哪个服务接口，就是 `inject` 依赖哪个——与 dsh 的 `inject` 由插件自己声明同口径（声明在插件的类型里，不在外部清单里）。运行期取一个组件没 import 的服务 → `wasm.service_denied`。

**原生消费者只能用类型化路径**：Rust 的消费者要按类型调方法，所以接口必须在宿主绑定表里（要重编宿主）。这条躲不开——它和「全原生时加一个服务接口要重编宿主」是同一个约束，不是 Wasm 多出来的（§1.3.3）。

### 8.3 事件：两个方向

**宿主 → 插件**：激活时对清单 `subscribe` 的每个事件，宿主从事件表取 `Event<T>` 与解码器，挂一条 `ctx.on(event, Hook::plain(..))`；hook 里把 `T` 编成 `event-payload` 的一个分支，调 guest 的 `on-events::on-event`。派发是**同步**的（内核 `emit` 的语义），所以「宿主 emit 返回时，guest 已经跑完」。

**插件 → 宿主**：guest 调 `events-in::emit(payload)` → 宿主按变体分支找到事件与 `T`，`ctx.emit(&event, t, EventScope::Unfiltered)` → 错误聚成字符串返回给 guest（`emit` 的 `result<_, string>`）。

**三条说明**：

- **订阅是静态的**（清单声明 + 激活时挂 hook）；运行期 `subscribe` 要重新激活才能加（SDK 的 `Ctx::on` 只在 `init` / `configure` / `start` 里生效，运行期调用返回「需重新激活」的错误）。PRD 的「订阅感兴趣的事件」主流程（第 3 步）就是激活期。
- **只支持 plain 监听**：guest 不参与 `waterfall` / `serial` / `bail` 的返回值协商（那是需要宿主把 `next` 交给 guest 的形态，跨边界要传函数，本期不做）；账本 W-07。
- **事件顺序**：同一次 emit 里，宿主监听者与 guest 监听者按**注册顺序**跑（内核口径）；guest 内部的异步工作（它自己起的定时器）不在这个顺序里，与原生一致。

### 8.4 清理与卸载（AC-04 / AC-05 的落点）

**登记**：guest 每次 `effects::register(label)` → 宿主 `ctx.effect(label, ...)`，disposer 里调 `callbacks::run-effect(handle)`。所以「guest 登记一条清理」= 「内核多一条 effect」，**顺序与原生一致**（内核 LIFO）。

**卸载时的顺序**（以注册序为 A→B→C 的 guest 清理为例）：

| 步 | 谁 | 做什么 |
| --- | --- | --- |
| 1 | 内核 | fiber 进 `Unloading`，关闭注册门（这之后 guest 再登记 effect 会被拒：`lifecycle.inactive_effect`，经桥接变成 guest 的错误返回） |
| 2 | `wasm:stop` 的 disposer（注册在最晚，LIFO 最先清） | 调 guest `stop`；把实例状态置 `Stopping`，之后所有进入 guest 的入口一律 `wasm.stopped` |
| 3 | 事件 hook（按注册逆序） | 内核摘 hook；guest 不再收到事件 |
| 4 | 服务登记（按注册逆序） | 内核摘服务实现（类型化代理与动态句柄一样是 provide 的 effect）；依赖方收敛 |
| 5 | guest 清理（按注册逆序：C → B → A） | 每条一条宿主 effect，disposer 各调一次 `run-effect` |
| 6 | `wasm:instance` 的 disposer（注册最早，LIFO 最后清） | 丢 `Store`（句柄表、内存、实例全没）、账本置 `Disposed` |

**顺序口径（与 PRD §4 第 5 步的关系）**：PRD 写「停止接收新调用，按登记顺序执行清理，服务下线，事件监听解除」。本方案按**内核语义**落：服务下线与事件解除的位置由它们的登记时机决定（与原生一致），清理之间是逆注册序。要点在 U-M4-01（默认跟原生，代价是 PRD 那句话的字面顺序不成立）。**AC-04 断言的是「清理各执行一次」与清理之间的顺序，AC-05 断言的是「都不在了」，两条都不依赖清理与下线谁先。**

**幂等**：内核 effect 只清一次，所以「卸载两次」第二次什么都不做；`WasmPlugin` 的 `apply` 被重跑时（重激活）是新的 `Store` 与新的一组 effect，不复用旧实例。

### 8.5 超限与崩溃 → fiber `Failed`（AC-06 / AC-07 的落点）

**判定**：分类算法见 §5.3（先看 limiter 标记，再看 trap code）。

**转 `Failed` 的做法**（不新增内核 API）：

1. 错误在适配器里产生（服务代理、事件 hook、`run-effect`、定时器回调的入口都可能触发）→ 适配器把「故障位 + 错误」记进共享状态，置实例 `Failed`。
2. 适配器**不自已继续跑**：它已经知道要死，于是把「还有没有下一次」交给内核——在下一个可运行点调用 `fiber.restart()` 并忽略它的返回值（错误会进 `fiber.error()`）。
3. `restart()` 会重跑 `apply`；适配器的 `apply` 一进来先看故障位，看到就**立即返回那条错误**（不实例化、不登记任何东西）。于是内核把这条 fiber 落到 `Failed`，`fiber.error()` 正是这条错。
4. 外壳（服务代理 / 事件 hook）已经在内核里被卸掉了吗？`restart()` 触发的 unloading 会按 LIFO 清掉这条 fiber 的 effect —— 包括 guest 清理与两条桥接 effect。所以**故障实例的资源同样按正常路径清干净**（这正是 AC-05 在故障路径上也成立的原因）。
5. 故障位**粘住**：直到这次插件被重新解析 / 重装（新的 `WasmPlugin` 对象、新的 `Store`）才会清。要让一个故障插件恢复，宿主走 `reload_entry`（新的工厂）或 `update`（配置变更触发重激活）——这与原生插件「`Failed` 之后要 `update` 才恢复」同口径（`restart()` 不清 error，见 `Fiber::restart` 的文档）。

**为什么不用 `fiber.dispose()`**：那会把状态落到 `Disposed`，与 issue 工作项 6 的「panic/陷阱转 fiber 失败」不符；`restart` + `apply` 返回错是内核自己的失败路径，`fiber.error()` 也是内核自己的错误面，不需要加 API。

**隔离**：故障实例的清理由内核按 effect 归属执行，`ctx.effect` / `ctx.on` / `ctx.provide` / `ctx.provide_named` 的归属都在该 fiber 上，**不会波及别的 fiber**（这是内核既有语义，不需要 Wasm 侧做什么）。AC-07 断言的就是这个。

**动态路径上的隔离**：provider 陷阱在 bridge 层被接住，转成 consumer 那次调用的 `err`（§8.2），所以坏的是 provider，consumer 只是这次调用失败；反向也一样。

### 8.6 热换与回滚（AC-08 的落点）

**做法**：不新造 swap；用 M3 的 `EntryTree::reload_entry(entry_id)`（重新解析 name → 新工厂 → 卸旧 → 装新）与 `reload_entry_with(entry_id, previous_factory)`（装回）。

**为什么不能「新实例先起来、成功再切」**（也是 §1.1 否掉两阶段选项的理由）：同名服务在同一个 label 上不能并存，内核 `provide` 直接报 `lifecycle.service_conflict`；要让新旧并存就得把新实例放进 `isolate` 标签、再改消费者的解析标签（`ScopeCell::replace_isolate` 那套 loader 机制）——那是内核语义改动，撞非目标 1，也与「对外行为与既有插件重载一致」冲突。所以**热换的顺序只能是「卸旧 → 装新；装不上就装回旧」**。

**「先装新版本」在这条路上落在哪**：落在 `resolve` 这一步——新清单、新版本范围、新接口、新 capability、新字节、编译，**全都在碰旧实例之前**做完（§8.1 第 1–3 步）。所以「新版本根本装不上」（缺接口、版本不兼容、字节坏了）这类失败**根本不会动旧实例**；只有「字节合法、接口对得上，但激活期崩了」才走装回。

**流程**：

1. 宿主把「版本」放到清单 `version` 里，把组件字节放进同一个路径（换文件）→ 触发重载（`reload_entry`，或 HMR 按 `ArtifactIndex` 发的重载）。
2. `reload_entry` 重新 `resolve`：旧实例此刻还在跑；解析失败 → 直接返回错，旧实例**一个字段没动**（这是「取产物失败不碰旧实例」那条既有路径）。
3. 解析成功 → `loader/partial-dispose` → 卸旧 fiber（§8.4 的顺序）→ 用新工厂装新实例（§8.1 第 4–6 步）。
4. 新实例 `Active` → 成功：`ReloadOutcome` 记新工厂；注册表里旧条目 `Disposed`、新条目 `Active`（`version` 变了）。
5. 新实例激活失败 → 用 `Entry::current_factory()`（重装前记下的旧工厂）`reload_entry_with` 装回；旧工厂里钉的是重载那次的旧字节与旧清单，**磁盘上已经是新文件也不影响**（这就是 §8.1 第 3 步「工厂钉住字节」的用处）。
6. 装回也失败 → 只告警（M3 既有行为），entry 停在装不上的错误态；注册表里两次失败都可见（错误带 `wasm.reload`，消息里带根因）。

**热换后的语义**：新实例的四个阶段重走一遍（§5.5），服务与事件按新清单重新登记；旧实例的清理按 §8.4 跑过。这与「原生插件重载」的可见行为一致——原生重载也是「卸旧一次、装新一次，失败装回」。

### 8.7 第一个使用场景端到端（AC-12 的底本）

1. 在 `guest/hello` 里写四阶段：`init` 空、`configure` 解析空配置、`start` 里 `log.info("helloworld")`、`stop` 空。
2. 写 `manifest.yaml`：`name: hello`、`capabilities: [log]`、`api: ">=0.1.0 <0.2.0"`、`entry: hello.wasm`，其余空。
3. `cargo build --target wasm32-wasip2 --release` → 产出 `hello.wasm`（只依赖 `cordis-plugin-sdk`）。
4. 宿主启动：`cargo run -p cordis-runtime --features wasm --example wasm_host -- guest/hello`（示例宿主：建 Runtime → 装 console 日志 sink → 建 `WasmHost` → 装 `wasm` 服务插件 → 建 `WasmResolver` → 用 entry 树装一条 `name: ./hello` 的配置 → 触发 → 等停机）。
5. 终端看到 `helloworld`；宿主源码没有改动（`git status` 干净），示例宿主二进制没有重编（构建产物 hash 不变）。

**「未重编宿主」怎么判**：`wasm_host` 这个 example 的产物 hash 在步骤 3 前后一致，且 `git diff` 在宿主 crate 下为空。插件是 `guest/` 这个独立 workspace 编出来的，宿主构建图里没有它——这是这条验收的结构性保证，不是靠人看。

### 8.8 异常路径表

| 情况 | 检测方式 | 处理 | 最终状态 / 用户看到什么 |
| --- | --- | --- | --- |
| 清单要的接口宿主没有 | `resolve` 第 2 步（§8.1） | 加载前拒绝，不实例化 | `wasm.interface_missing`，消息指出缺哪个接口、是哪个插件 |
| 契约版本不兼容 | `api` 范围与 `CONTRACT_VERSION` 比对 | 加载前拒绝 | `wasm.api_version`，消息给出插件要求范围与宿主版本 |
| 组件 import 了清单没授权的宿主接口 | import 集合与 `capabilities` 比对 | 加载前拒绝 | `wasm.capability_denied`，指出接口与要加的 capability |
| 没有声明某项能力却要用 | 同上（加载前）＋运行期取未声明服务 | 拒绝 | `wasm.capability_denied` / `wasm.service_denied` |
| 超出内存上限 | limiter 拒绝 → `HostState.denied` 标记 | 终止该实例，走 §8.5 的故障路径 | `wasm.limit_memory`，指出上限与插件名；宿主与其他插件继续 |
| 超出执行时间片 | epoch 到期（`Trap::Interrupt`） | 同上 | `wasm.limit_time`，指出上限（ms）与哪次调用 |
| 燃料耗尽 | `Trap::OutOfFuel` | 同上 | `wasm.limit_fuel` |
| 插件崩溃（panic / unreachable / 越界） | 其他 trap | 同上 | `wasm.trap`，带 trap 原文与入口 |
| 激活期（`init` / `configure` / `start`）出错 | `apply` 返回错 | 内核回滚已登记的 effect，`apply` 返回错 | fiber `Failed`，`fiber.error()` 与注册表同一个错 |
| 配置非法 | guest 的 `configure` 返回 `Err` | 同上一行 | `Failed`，消息是 guest 给的解析错误 |
| 运行期回调（事件 / 服务 / 定时器 / 清理）trap | trace 异常 | 故障路径（§8.5） | 实例 `Failed`、fiber `Failed`、其余插件照常 |
| 清理回调 trap | disposer 里捕获 | 记错并继续清理（不中断其余 disposer） | 其余清理照常执行，实例最终 `Disposed`；错误进日志与注册表 |
| 热换时新版本激活失败 | `reload_entry` 的结果 | 用 `current_factory()` 装回旧版 | 旧版继续服务，错误可见（`wasm.reload` + 根因）；装回也失败只告警（M3 既有行为） |
| 热换时新版本解析 / 编译 / 校验失败 | `resolve` 失败 | 不碰旧实例 | 旧实例原样在跑；错误在 `reload` 结果里 |
| 依赖的服务提供方退役 | 内核服务表 notify → 依赖方收敛 | 本 fiber 重激活、重新实例化 | 新实例接手（与原生依赖方收敛同口径，§8.2） |
| 同实例重入（宿主→guest A→事件→又调 guest A） | 桥接深度计数 | 不嵌套，进 FIFO 队列，最外层返回前 drain | 回调照样执行，顺序与原生嵌套不同（W-08） |
| 重复卸载 | fiber already disposed | 第二次什么都不做（内核 effect 只清一次） | 不报错、不重复清理 |
| 同名服务在两个实例里同时提供 | 内核 `provide` 的冲突判定 | 后一个拒绝 | `lifecycle.service_conflict`（内核既有码）；要并存就用 entry 的 `isolate` |
| 宿主实例数到上限（`max_instances`） | 建新 `Store` 前检查 | 拒绝装载 | `wasm.trap`，message 说明是宿主实例数上限（§7.6） |
| 组件字节读不到 / 不是 component | `resolve` 第 1 步 | 加载前拒绝 | `wasm.artifact` |
| **动态服务接口的消费方 import 类型与提供方 export 类型对不上**（v1.1） | 激活期比对（§8.2 第 3 步） | 激活失败，旧实例不动 | `wasm.interface_mismatch`，消息给出接口全名与两边类型摘要 |
| **动态服务接口含 resource，或函数返回不是 `result<_, string>`**（v1.1） | 加载前（§8.1 第 2 步） | 加载前拒绝 | `wasm.interface_unsupported` |
| **A→B→A 同步回调**（v1.1） | wasmtime 的组件重入检查 | 那次调用返回 `err("reentrant …")`，不级联 | consumer 拿到 `err`；provider 照常（W-17） |
| **动态调用里提供方 trap**（v1.1） | bridge 层接住 | 转成 consumer 那次调用的 `err`；提供方**账本**当次落 `Failed`，fiber 的 `Failed` 走 §8.5 的 `restart` + `apply` 返回错、**在下一个可运行点落**（当次在别的 guest 调用栈上，落不了；期间 fiber 仍 `Active`、调用一律 `err`） | 隔离成立（AC-07）；差异见 §0 勘误 4 |
| 停用后仍有进入 guest 的调用 | 实例状态门 | 拒绝 | `wasm.stopped` |

**重试**：本方案不做自动重试。重试只在宿主控制的两处发生——`reload_entry`（热换失败装回旧版）与宿主的重新装载；一个 trap 过的实例不会被自动拉起（故障位粘住，§8.5）。理由：自动拉起会掩盖插件里的确定性缺陷，与「失败要可观察」冲突。

**部分失败**：本方案没有「多步写」的事务需求；唯一的跨步一致性是「条目注册 = 内核 effect」，由内核的 LIFO 回滚保证（注册到一半失败，已登记的会被回滚）。

## 9 部署与接线（顺序、依赖、前置条件，不是排期）

这一段是「部署」在库形态里的对应物：没有服务要发、没有表要迁，有的是构建依赖、CI 步骤、宿主接线顺序与回退操作。

### 9.1 依赖边界与门禁

| 新增依赖 | 落在哪 | 版本策略 | 门禁 |
| --- | --- | --- | --- |
| `wasmtime`（feature：`component-model` + `cranelift`，**不开** `async`） | 只在 `cordis-wasm` | **精确 pin**（`=52.0.0`，随 Cargo.lock 锁死；当时 registry 没有 53）；升级是独立工单，验收 = 本文档的 W-M4 用例全绿 + §9.5 的实测表重填 | `cargo tree -p cordis-core` / `-p cordis-loader` / `-p cordis-plugin-*` 的树里不出现 wasmtime；`cargo tree -p cordis-runtime`（不带 `wasm` feature）里也不出现 |
| `semver`（版本范围解析） | 只在 `cordis-wasm` | 随 lock | 不设额外门禁 |
| `yaml-rust2` | 已在 workspace（loader 用），`cordis-wasm` 复用同一份 | 随 lock | 不新增 YAML 实现 |
| `serde_json` | 已在 workspace | 随 lock | — |
| `wit-bindgen` | 只在 `guest/cordis-plugin-sdk` | 随 guest workspace 的 lock | 宿主 workspace 的树里不出现 |

**关于 `cordis-core` 的两个加性面**（v1.1 的 14 个错误码 + `Context::provide_named`）：它们不新增依赖、不改语义，`cordis-core` 的 tree 断言照旧；「内核零特化」的判据仍是 AC-09（移掉 `cordis-wasm` 后内核与既有测试仍绿），不是「内核一行不改」。

**门禁脚本要加的两条**（`scripts/check-deps.sh`）：①`wasmtime` 的反向断言（与 M3 加 `notify` 那条同口径）：`cargo tree -i wasmtime -e normal` 只列出 `cordis-wasm`（以及开了 `wasm` feature 的 `cordis-runtime`）；②`cordis-core` / `cordis-loader` 的树里 grep 不到 `wasmtime`。**不加一条**：不禁止 `cordis-wasm` 用 `std::thread`（§5.2 已说明 epoch 线程的边界）。

### 9.2 构建与 CI

**`guest/` 是独立 workspace**（`guest/Cargo.toml` 的 members = `cordis-plugin-sdk`、`hello`），不进宿主 workspace。理由：它必须编到 `wasm32-wasip2`，而宿主 workspace 的 `cargo test --workspace` 会把它按宿主 target 编一遍——既跑不出有意义的结果，又让「装了 Rust 但没装 wasm target」的人被一个用不到的 crate 卡住。独立 workspace 让两条构建彻底分开，也让 AC-10 的「示例只依赖 SDK」有结构性保证。

CI（`.github/workflows/ci.yml`，与 `lint` / `test` 两个 job 并列）：

1. `test` job 保持原样（宿主 workspace，不装 wasm target 也能过；`cordis-wasm` 的集成测试在下面单独一步）。
2. 新步骤 `wasm`：`rustup target add wasm32-wasip2` → `cd guest && cargo build --release --target wasm32-wasip2 -p hello`（以及 `guest/` 自己的 `cargo test`，跑 SDK 的宿主侧单测）→ `CORDIS_WASM_FIXTURE_DIR=.../target/wasm32-wasip2/release cargo test -p cordis-wasm`。
3. 组件 fixture：**本地默认从仓库内 `crates/cordis-wasm/tests/fixtures/` 读**（放一个与 `guest/hello` 同源的最小 `hello.wasm`，由 `scripts/build-guest-fixtures.sh` 重生成）；**CI 用 `CORDIS_WASM_FIXTURE_DIR` 指到刚构建的产物**，不依赖提交的二进制是否与源码同步。
4. `lint` job 加 `check-deps.sh` 的新断言（§9.1）与 `guest/` 的 `cargo fmt --check`。

**开关（feature 与环境变量）**

| 开关 | 默认 | 作用 |
| --- | --- | --- |
| `cordis-runtime` 的 `wasm` feature | 关 | 把 `cordis-wasm` 接进执行器 crate（`examples/wasm_host` 需要它）；关掉时树里没有 wasmtime |
| `CORDIS_WASM_FIXTURE_DIR` | 未设（用仓库 `tests/fixtures/`） | 测试用的组件产物目录；只影响 `cargo test -p cordis-wasm` |
| `WasmConfig.auto_tick` | `None`（测试）/ `Some(5ms)`（example） | epoch 自动推进；`None` 时由宿主或测试调 `advance_epoch()` |

**前置条件**（做 M4 之前必须有的）：CI 镜像能 `rustup target add wasm32-wasip2`；`wasmtime` 在目标平台能编（Linux x86_64 与 aarch64 是首要平台；**本期不承诺移动**）。

### 9.3 宿主接线顺序（验收演示的底本，编号步骤）

照这九步写 `examples/wasm_host.rs`；W-M4 的集成测试建在同一个顺序上（测试不跑这个 example，但接线一致）：

1. 建 `Runtime`（`RuntimeConfig` 的 `log_level` 等），装 console 日志 sink（`LogWriter` 写 stdout；测试用内存 sink）。
2. 建 `WasmHost`：`WasmConfig { limits: 默认, auto_tick: Some(5ms)（测试里 None，手动 `advance_epoch`）, label }`。
3. 建宿主侧两张表：`bind_event!`（`hello/ping` 与 `hello/pong` 两个事件）+ 可选的服务接口绑定表 `bind_service!`（`hello.greeter` 走类型化路径；W-M4-13 的演示**不登记**它，走动态桥）+ `TimerPort`（宿主用 `cordis_plugin_timer::TimerService` 实现，测试用手控时钟）。
4. 装 `wasm` 服务插件（`wasm_host.host_plugin()`）——它提供 `wasm` 服务与注册表观察面。
5. 建 `WasmResolver`（内层 `StaticResolver` 装原生插件名单 + 外层 Wasm 路径解析），装 `LoaderPlugin`（`store` + `resolver` + `builtins`）。
6. 建 entry 树：一条 `name: ./hello`（指向插件目录）的配置行；`base_url` 用宿主给的项目根。
7. 等 entry 收敛（`await_ready` / `fiber.await_settled`），断言 entry `phase = Active`；此时终端应出现 `helloworld`（AC-12）。
8. 热换：把插件目录里的 `hello.wasm` 与清单 `version` 换成新版本 → `tree.reload_entry(id)`；成功则断言服务由新版本提供；再换一个「`start` 里 trap」的版本 → `reload_entry` → 断言旧版本仍在服务、错误可见（§8.6）。
9. 关停：按 loader 的停机顺序卸树 → 断言 `wasm` 注册表里没有 `Active` 实例、内核侧四类登记为 0（AC-05）。

**演示的判据**（不是口头）：第 7 步的终端输出与第 9 步的计数都在测试 / 脚本的输出里，`git status` 在宿主 crate 下为空。

### 9.4 回退与关闭动态后端

三层回退，从最小到最大：

| 层级 | 操作 | 影响 | 判据 |
| --- | --- | --- | --- |
| 单个插件 | 从配置里去掉那条 entry（或 `disabled`） | 只有这个插件下线；其他插件与宿主照常 | entry 消失、注册表条目 `Disposed` |
| 单个宿主 · 只关动态桥（v1.1） | `WasmConfig.dynamic_services = false` | 退回 v1.0 的行为：宿主不认识的服务接口一律拒装；已装的不动（下次重装起生效） | W-M4-13 的用例按预期红（这是开关的作用）；其余用例绿 |
| 单个宿主 | 关 `cordis-runtime` 的 `wasm` feature（或从依赖里去掉 `cordis-wasm`） | 动态插件装不上；内核与原生插件照常；**已装的第三方插件全部不可用**，要回退为原生插件（那是它们自己的事） | `cargo build --workspace` + `cargo test --workspace` 仍绿；`cargo tree` 无 wasmtime（AC-09） |
| 整个方向（Kill criteria 触发） | 停止 M4 的后续投入：只保留 `wasm` feature 关时的仓库状态；契约 WIT 与 `docs` 记录保留（供以后做子进程方案的评估） | 与「维持现状」一致：只有编译期插件 | 见 §11.3 的复核记录 |

**回退的代价要写明**：一旦有外部插件依赖动态后端，停用就是一次对外破坏（那些插件跑不起来）。所以「对外宣称支持动态插件」之前要按 §11.3 做一次 Kill criteria 复核——这与 PRD §8 最后一行风险的缓解是同一条。

### 9.5 资源开销的实测方法与阈值建议（交负责人拍板）

**本方案没有执行任何测量**：本单是只读调查，没有构建 wasmtime，也没有编过组件。下面给的是**要填的表、填法、与建议线**；数字由实施段（第一个垂直切片之后）填，负责人照这张表判「可接受 / 触发 Kill criteria」。**不许在评审时拿「合理」「还行」代替数字。**

**测量条件（每次都要记）**：机器规格（CPU 型号 / 核数 / 内存 / 磁盘）、OS 与内核、Rust 工具链（`rust-toolchain.toml` 的 channel）、`wasmtime` 版本、profile（release）、commit、日期。**同一张表里不许混两个环境**。

**要测的九项与测法**：

| # | 测什么 | 怎么测（命令 / 程序） | 记什么 |
| --- | --- | --- | --- |
| 1 | 宿主冷构建时间增量 | `cargo build --release -p cordis-wasm --timings`；对照组 = 同一 commit 不带 `cordis-wasm` 的 release 构建 | 两次 wall time、`--timings` 里 `wasmtime*` / `cranelift*` 的累计时间 |
| 2 | 依赖数增量 | `cargo tree -p cordis-wasm \| wc -l`；对照 `cargo tree -p cordis-runtime \| wc -l` | 两个数与差值（只记录，不设线） |
| 3 | 宿主 release 产物增量 | `cargo build --release -p cordis-runtime --features wasm --example wasm_host` 后看产物大小；对照 `--example hello`；`size` / `cargo bloat --release -n 20` | 两个字节数、差值、top 10 符号及占比 |
| 4 | 组件冷编译耗时 | 测试里对同一个 `hello.wasm` 连做 20 次 `Component::new`，`std::time::Instant` 记每次；取 p50 / p95 | p50 / p95（毫秒）、组件字节数 |
| 5 | 实例化 + 激活耗时 | 20 次 `instantiate` + `init` + `configure` + `start`，取 p50 / p95 | p50 / p95（毫秒） |
| 6 | 单实例常驻内存 | 空插件起 50 个实例（`max_instances` 调到 64），读 `/proc/self/status` 的 `VmRSS` 前后差 ÷ 50；同时记 `Component::resources_required()` 的静态估算 | 每实例均值（KiB）、静态估算、两者差值（差值说明共享基线占了多少） |
| 7 | 跨边界调用延迟 | 1000 次无操作服务调用，`Instant` 记每次；取 p50 / p99 | p50 / p99（微秒） |
| 8 | 空闲开销 | 两个模式各跑 10 秒：`auto_tick = None`（无 ticker）与 `Some(5ms)`；读 `/proc/self/status` 的 `Threads` 与 `/proc/self/stat` 的 utime+stime 增量 | 线程数、10 秒 CPU 时间（毫秒） |
| 9 | **动态服务调用延迟**（v1.1） | 两个插件（A 提供、B 消费），B 调 A 的 `noop` 接口 1000 次，`Instant` 记每次；与类型化路径的同一条 `noop` 对照 | 两条路径的 p50 / p99（微秒）与其比值 |

**功能面（不是性能，但不达标就不验收）**：三条限额各有一条用例能稳定触发（fuel / time / memory），错误码分别是 `wasm.limit_fuel` / `wasm.limit_time` / `wasm.limit_memory`；`epoch` 的精度按 `tick_ms` 实测（`time_ms=50, tick=5` 时实际触发时刻落在 45–60 ms 之间算合格）。

**阈值建议（**建议值，不是定论**；负责人签字后生效，改它就是改这张表，改表走变更单）**：

| 项 | 建议接受线 | 建议触发复核线（超过即按 §11.3 的 K-2 走） | 为什么是这两条线 |
| --- | --- | --- | --- |
| 宿主 release 产物增量 | ≤ 8 MiB | > 20 MiB | 8 MiB 对一个嵌入式宿主库是可接受的量级；20 MiB 是「宿主光为了动态插件就要多带一个运行时的量」 |
| 宿主冷构建时间增量 | ≤ 60 s | > 180 s | 60 s 是 CI 一次构建还能等的；180 s 说明每个开发都要为用不到的后端付三分钟 |
| 单实例常驻内存（扣除共享基线） | ≤ 2 MiB | > 8 MiB | 空插件 2 MiB 以内正常；8 MiB 是「装 8 个空插件就吃掉 64 MiB」的量 |
| 组件冷编译 | ≤ 150 ms | > 500 ms（先看缓存） | 150 ms 意味着装载可接受；超过 500 ms 应先做 `.cwasm` 缓存再谈其它 |
| 实例化 + 激活 | ≤ 5 ms | > 20 ms | 热换的失败窗口与重载体验由它决定 |
| 无操作调用延迟 p99 | ≤ 200 µs | > 1 ms | 比原生多 200 µs 可接受；1 ms 会让「服务调用密集」的插件明显变慢 |
| 动态桥调用延迟 p99（§9.5 第 9 项，§0 勘误 7） | ≤ 2 µs | > 10 µs | 一次动态调用是两次跨边界（消费方 → 提供方），实测 0.83–0.88 µs；不借第 7 项那条 200 µs 的线，免得松到判不出退化 |
| 空闲线程数 | 0（`auto_tick=None`）/ 1（开 ticker） | 不适用（超了就是 bug） | 库里不该藏线程 |
| 空闲 CPU（10 秒内） | ≤ 10 ms | > 50 ms | ticker 每 5 ms 推一次 epoch，不该把 CPU 吃掉 |

**这九项与七项指标的关系**：它们不进 PRD 的七项验收指标（那七项是机制验收），是 Kill criteria 里「资源开销不可接受」的**可判**依据。PRD §8 明写「资源阈值本期不设数字，由技术方案给出实测数据后交负责人判定」——这张表 + 建议线就是「交负责人」的那份材料。

## 10 可观测性

### 10.1 语义对拍账本（「同一套语义」怎么算数）

「语义对齐」这条指标要能判，就得把「对齐什么」写成行。下表是本期的对拍账本（与 M2 的 schema 账本同形态）；每条都要有一条具名用例，**缺项 0**。处置三态：**同**（可观察结果与原生一致）/ **形态替换**（表达方式不同、语义等价，差异写在行里）/ **不可表达**（触发 K-1）。

| 行 | 行为 | 原生基线 | Wasm 落法 | 处置 | 判定 |
| --- | --- | --- | --- | --- | --- |
| W-01 | 生命周期：激活四阶段、重复激活重走一遍 | `apply` 一次；重激活重跑 `apply` | `init` + `configure` + `start` 在 `apply` 里各一次；`stop` 由 effect 触发；重激活重新实例化 | 同 | W-M4-01、W-M4-11 |
| W-02 | 依赖就绪：缺依赖 `Pending`，就绪后自动激活 | `inject` 声明 | `inject()` 由组件 import 的服务接口生成（v1.1） | 同 | W-M4-11 |
| W-03 | 激活失败 → `Failed`，错误可读 | `apply` 返回 `Err` | `apply` 返回带 `wasm.*` 码的错 | 同 | W-M4-06、W-M4-11 |
| W-04 | 服务提供：注册成 effect；同 label 重复 provide 报错 | `ctx.provide` | 类型化代理走 `ctx.provide`、动态接口走 `ctx.provide_named`（内核里是同一条 effect） | 同 | W-M4-02、W-M4-11、W-M4-13 |
| W-05 | 服务消费：`get` 一次绑定；提供方退役触发依赖方收敛 | `ctx.get` + 收敛 | 类型化绑 `Rc<dyn Trait>`；动态绑转发函数；收敛触发重新激活 | 同 | W-M4-02、W-M4-07、W-M4-13 |
| W-06 | 宿主事件 → 插件：同步派发、按注册序 | `ctx.on(Hook::plain)` | 同一 `ctx.on`，载荷编成 WIT 变体 | 同 | W-M4-03 |
| W-07 | 插件事件 → 宿主：同步 emit | `emit` 五种派发、可选 `Filtered { ctx }` | `ctx.emit(..., Unfiltered)`；只支持 plain 监听，不参与 `serial` / `bail` / `waterfall` 的返回值协商 | 形态替换（差异：无协商、无过滤） | W-M4-03 |
| W-08 | 重入：同一个插件被自己触发回调 | 嵌套执行 | 同实例重入排队（FIFO），最外层桥接返回前 drain | 形态替换（差异：谁先跑，见 §1.3.2） | W-M4-11（共享集不含嵌套断言） |
| W-09 | 事件载荷类型 | Rust 类型 | WIT 变体（编译期事件表） | 形态替换（新增事件要重编宿主） | W-M4-03 |
| W-10 | 清理：登记即 effect、逆注册序、各一次 | `ctx.effect` + LIFO | 1:1 宿主 effect + `run-effect` | 同 | W-M4-04、W-M4-11 |
| W-11 | 失败隔离：一个插件失败不波及别的；失败实例的资源按归属清 | 内核 effect 归属 | 同（trap → fiber `Failed`，走 §8.5） | 同 | W-M4-06、W-M4-07 |
| W-12 | 宿主认识的服务接口才能给**原生**消费者用（原生侧要类型，加接口仍要重编宿主）；服务函数统一 `result<_, string>` | 任意 Rust trait 签名 | 宿主绑定表 + 类型化代理（类型化路径） | 形态替换（Tier 2 的固有差别，§1.3.3） | W-M4-02 |
| W-13 | 定时器：挂当前 `ctx` 的 effect；取消幂等 | `TimerService` | `TimerPort`（宿主用 `TimerService` 实现） | 同 | W-M4-05（残留 0） |
| W-14 | 日志：走同一个门面与阈值 | `Logger` | `ctx.logger("wasm")` | 同 | W-M4-12（终端输出） |

| W-15 | 服务接口由插件定义、宿主不参与（定义包 / 实现包 / 消费包拆开，v1.1） | dsh：TS 接口 + 抽象类，宿主不认识 | 动态桥：按接口全名匹配，激活期比类型 | 形态替换（免重编宿主；类型检查挪到激活期、只能传值） | W-M4-13 |
| W-16 | 跨插件的活对象（resource 句柄） | 传对象引用 | 不可：resource 是 Store 作用域的 | 不可表达（边界，装载前拒） | 无（`wasm.interface_unsupported`） |
| W-17 | 同步回调链 A→B→A（把回调传下去、对方立刻回调） | 允许（同步嵌套） | 不允许：wasmtime 组件重入检查；改建走事件 / 定时器 | 不可表达（边界，返回 `err`） | 无（账本登记） |

**共享用例集（AC-11 的那「同一组」）就是 W-01–W-14 的 14 条行为**，其中 W-01 / W-04 / W-05 / W-06 / W-10 / W-11 六条是「原生形态 + 动态形态」成对跑的。两条原生用例与两条 guest 用例的断言逐条比对，一致才算通过——这就是 PRD 指标里「断言一致条数 ÷ 用例总数」的分母与分子。**共享集是否包含同实例重入（W-08）的嵌套断言，是 U-M4-04（已按默认结案：不含，差异记账本）。W-15–W-17 是 v1.1 新增的 Wasm 专属行，不进「原生/动态成对跑」的共享集**——前两条是 dsh 与 Wasm 的固有差别，不是实现差异。

### 10.2 日志

| 日志 | label | 字段 | 什么时候打 |
| --- | --- | --- | --- |
| 装载成功 | `wasm` | `name`、`version`、`artifact`、`api`、`limits` | §8.1 第 6 步之后 |
| 装载 / 激活失败 | `wasm` | `name`、`phase`、`code`、`message` | 任何一步失败（与 `fiber.error()` 同一份） |
| 卸载 | `wasm` | `name`、`instance`、`effects`（清了几条） | §8.4 第 6 步 |
| 故障 | `wasm` | `name`、`instance`、`code`、`call`（哪个入口）、`message` | §8.5 第 1 步 |
| 热换 | `wasm` | `name`、`from`、`to`、`ok`、`restored` | §8.6 第 2–6 步（解析期失败也打一条 warn；§0 勘误 6） |
| 动态服务绑定 | `wasm` | `iface`（接口全名）、`provider`、`consumer`、`ok` | §8.2 第 3 步（激活期类型比对） |

日志走内核的 `Logger` 门面（宿主装 sink，测试用内存 sink，example 用 stdout），**不直接写 stdout**（与 M3 的 `LogWriter` 同口径）。示例：`{"name":"hello","version":"0.1.0","artifact":"sha256:...","api":">=0.1.0 <0.2.0"}`。

### 10.3 观察面（`wasm` 服务）

- 服务名 `wasm`，由 `WasmHostPlugin` 提供；`WasmRegistry` 的方法见 §7.3，条目字段见 §6.2。
- **没有 Prometheus 指标**（这是库，不是服务）；「指标」在这里是**可查询的快照** + 用例断言。宿主要把它们导成指标，自己写 exporter（本期不做）。
- **不记时间戳**：观察面不引入 Clock（不变式 6 / M3 的判据）。宿主要时间，自己加 exporter 时带上。
- 故障与热换的「错误可见」靠两处：`fiber.error()`（内核面）与 `InstanceSnapshot.error` + `wasm` 日志（后端面）。AC-06 / AC-08 断言这两处。

### 10.4 门禁与复核

- 机器门禁：§9.1 的 tree 断言；`cargo test -p cordis-wasm` 的 W-M4 用例；AC-09 的内核构建 / 测试（不带 `cordis-wasm`）。
- 人工复核（第一个垂直切片之后，方案评审时不要求）：§9.5 的实测表；§11.3 的 Kill criteria 判据表。
- **验收记录的形状**：每条 AC 记「用例名 + 命令 + 退出码 + 关键输出行」，不许写「已检查」（与 M2 / M3 同一口径）。
- **告警的对应物**：库没有告警通道。替代是两件——§9.1 的机器门禁（红了就拦）与 §9.5 的「触发复核线」（人工判，越线即按 K-2 复核）。宿主要监控，自己接 `wasm` 服务的快照。

## 11 假设、风险与未决

### 11.1 假设（不成立时的后果写在括号里）

- **A-1 契约能表达四类核心语义**（生命周期、服务、事件、清理）：`lifecycle` / 服务接口 / `events` 变体 / `effects` 四个接口能覆盖 W-01–W-15（v1.1 加了「宿主不认识的服务接口」这一行）。（不成立 → K-1，回退或评估子进程 RPC。）
- **A-2 同线程同步执行 + fuel / epoch / 内存限额能把「占住内核线程」收敛到有界**：三条限额在目标平台都能稳定触发且分类正确。（不成立 → 时间片口径要改，走变更单。）
- **A-3 内核既有语义够用**：`Plugin` / `Inject` / `ctx.effect` / `ctx.provide` / `ctx.on` / `Fiber::restart` 这六样能撑起适配器，不需要新的内核 API。（不成立 → 撞非目标 1，停下来评审，不在内核里加 wasm 分支。）
- **A-4 `FileStore` 加一个缺省方法不影响既有实现**：`MemoryFileStore` 与 `StdFileStore` 之外没有第三方实现。（不成立 → 改成 `cordis-wasm` 自带的 `BlobStore` 接缝，代价是多一条文件接缝。）
- **A-5 目标平台有 `wasm32-wasip2` 且 CI 能装**（宿主侧与 guest 侧同一次 CI 里都能跑）。（不成立 → AC-10 / AC-12 只能本地判，CI 里退成「跳过并记录」。）
- **A-6 动态桥在 wasmtime 52（`=52.0.0`）上可用**：`LinkerInstance::func_new` + `Component` 自带的类型（`component_type()`）能在装载期做结构比对、`Func::call(&[Val])` 能跨 Store 转发、跨 Store 调用不触发重入检查。（不成立 → 退成 v1.0 的「宿主认识所有服务接口」，`dynamic_services = false`；U-M4-06 重新打开。）

### 11.2 风险

| 风险 | 触发信号 | 影响 | 缓解 | 回滚 |
| --- | --- | --- | --- | --- |
| R-1 契约表达不了核心语义（W 行出现「不可表达」） | W 行标记或对拍用例红 | 语义对齐不成立，M4 目标落空 | 第一个垂直切片（P2）先只做 W-01 / W-04 / W-06 / W-10 四条最小语义，早发现 | 停 M4，保留方案与契约记录，评估子进程 RPC |
| R-2 资源开销超线 | §9.5 表的数字 | 宿主构建 / 体积 / 内存代价换不回收益 | 实测表早填；超线先关调试信息、加缓存、降默认实例上限 | 关 `wasm` feature，回到仅原生插件 |
| R-3 同实例重入的差异被当成 bug（或反过来被忽略） | 评审 / 验收对 W-08 有分歧 | 验收口径反复 | 账本已写差异；U-M4-04 让需求方定要不要含嵌套断言 | 按 U-M4-04 的结论改用例，不改内核 |
| R-4 wasmtime 依赖压垮构建 | §9.5 的 1 / 2 / 3 项 | 每个开发都为用不到的后端付代价 | feature 默认关；`cordis-wasm` 不在默认依赖；版本 pin 到次版本 | 同上 |
| R-5 热换的「先装新版本」被理解成零中断 | 评审 / 验收对 §8.6 有分歧 | 与 PRD §4 第 6 步字面冲突 | §8.6 写清「只能卸旧→装新，失败装回」；U-M4-03 让需求方确认 | 要零中断 → 需内核语义改动，另立需求 |
| R-6 限额用例需要真实时间（不稳） | 用例偶发红 | 验收不可复现 | 测试 `auto_tick = None` + `advance_epoch()` 手动推进；`Instant` 只用于性能表，不进功能断言 | 退回只判错误码、不判时刻 |
| R-7 guest 用 `std` 编出体积大的组件 | fixture 过大、加载慢 | 示例体验差 | 示例写法固定；组件字节数进 §9.5 第 4 项 | — |
| R-8 「加接口要重编宿主」被判为不满足「运行期装插件」 | U-M4-06 结论为否 | 契约模型不成立 | 已定：加动态桥（v1.1）；§1.3.3 写清边界与代价 | 动态桥做不到时退 `dynamic_services = false` |
| R-9 动态桥的实现与语义复杂度（跨 Store 转发、类型比对、重入、错误映射） | W-M4-13 反复红；评审反复问回调 | 工作量与风险都涨，可能拖到后面切片 | 只支持 `result<_, string>` 的接口（有错误通道）；装载期比类型；重入统一返回 `err`；先做最小垂直切片（P2 之后单独一片） | `dynamic_services = false` 退回 v1.0 的宿主登记模型 |
| R-10 `Context::provide_named` 打开内核公开面，被质疑「内核零特化」 | 评审对着 §4 的改动点问 | 需要解释成本 | 泛型、无 wasm 字样、与既有 `provide` 同一条路；AC-09 的判据（移除后端仍构建/测试）不变；要不加就退回「名字驻留」（一次性分配，但要对 AC-05 的口径作说明） | 去掉入口，退回驻留 |

### 11.3 Kill criteria 的可执行判定与回退路径

issue 的原话是「若 WIT 契约无法表达核心服务 / effect 语义，或资源开销不可接受 → 回退为仅原生插件，或评估子进程 RPC 并记录结论」。本方案把它落成三条**能判**的判据：

| 编号 | 判据（可观察） | 什么时候判 | 谁判 | 触发了做什么 |
| --- | --- | --- | --- | --- |
| K-1 契约表达力 | §10.1 的 W 表里，W-01 / W-04 / W-05 / W-06 / W-10 / **W-15**（v1.1 加的「宿主不认识的服务接口」）这六条**核心行**出现「不可表达」 | 第一个垂直切片（P2）验收时，之后每改契约一次 | CTO + 技术评审 | 停 M4 的后续切片；写一页结论（哪条表达不了、为什么、子进程 RPC 能不能解）；由负责人决定「回退仅原生」还是「立 ADR 做子进程方案」 |
| K-2 资源开销 | §9.5 的实测表里有任一项**越过「建议触发复核线」**，且负责人判「不可接受」 | 首轮实测后（P2 之后），以及每次 wasmtime 升级后 | 项目负责人（CTO 出表） | 先按 §9.5 的顺序收（关调试信息 → 加缓存 → 降默认实例上限）；仍不可接受 → 回退仅原生插件 |
| K-3 内核污染 | 为了让适配器跑起来，必须给 `cordis-core` 加**语义代码**（不是加性面；例如加 hook、加 pre-dispose、加插件形态判断）。加性错误码与泛型入口（`provide_named`）不算——它们不认 wasm、不改既有语义 | 任何一个切片评审时 | CTO | 停下来：这说明「内核零特化」不成立。要么改方案（用内核已有语义的组合重写需求），要么承认这是内核语义改动并走变更单 |

**回退路径与代价**：见 §9.4。回退是「关 feature / 去掉 crate」，**不是**「删代码」——保留 `cordis-wasm` 与契约记录，以便以后按 ADR 重新评估；内核与 9 个既有成员不受影响，这一点由 AC-09 的判据守住。

**复核时机（不是排期，是「什么时候要看这张表」）**：①第一个垂直切片验收（K-1 / K-2 首轮）；②方案评审时对 K-1 的五条核心行做一次纸面预判；③wasmtime 升级工单。

### 11.4 拍板点与结论（七条，2026-12-22 需求方评审答复）

| 编号 | 要定什么 | 本方案的默认 | 选另一个的代价 | 谁定 | 结论（2026-12-22） |
| --- | --- | --- | --- | --- | --- |
| U-M4-01 | 清理顺序口径：AC-04 写「按登记顺序」，内核与对照实现的清理是**逆注册序（LIFO）** | 跟原生一致（LIFO）；AC-04 的断言写「逆注册序」 | 按字面正序 = 与原生不一致，AC-11 的清理顺序断言会红；要么改 AC-11（走变更单），要么让 SDK 自己排序（与「同一套语义」冲突） | 需求方 | **按默认结案**：LIFO |
| U-M4-02 | 资源阈值与「不可接受」的判定线 | 按 §9.5 的建议线；实测后由负责人对「接受线 / 触发复核线」两列签字 | 更严 → 误杀正常插件、限额要常调；更松 → Kill criteria 判不了、宿主被拖垮 | 项目负责人 | **按默认结案**：先按建议线验收，首轮实测后签字 |
| U-M4-03 | 热换「先装新版本」的口径 | 复用既有 reload：先解析 + 校验 + 编译新版（不动旧实例）→ 卸旧 → 激活新；激活失败装回旧 | 要零中断 = 两阶段激活 → 撞 `lifecycle.service_conflict`，要改内核语义（`isolate` 切换），且与需求方确认的「与既有重载一致」冲突 | 需求方 | **按默认结案**：复用既有 reload |
| U-M4-04 | AC-11 的「同一组用例」是否包含**同实例重入的嵌套断言**（W-08） | 不含：共享集 = 成对跑的 6 条（W-01 / 04 / 05 / 06 / 10 / 11），其余只在动态形态上判；W-08 的差异记账本 | 要含 → 需要 wasmtime 允许同实例重入（先做 spike）+ 桥接改成不排队 | 需求方 + 技术评审 | **按默认结案**：不含，差异记账本 |
| U-M4-05 | hello 的输出方式：走宿主日志接口，还是授 WASI（`wasi:cli/stdout`） | 走宿主日志接口（不授 WASI）；示例用 `ctx.log("hello").info("helloworld")` | 授 WASI → 多一个 `wasmtime-wasi` 依赖 + 多一组系统权限面；换来的是 `println!` 可用 | 需求方 | **按默认结案**：走宿主日志 |
| U-M4-06 | 服务接口要不要宿主认识（「加一种服务接口要重编宿主」） | ~~接受（v1.0 的默认）~~ → **v1.1：改成加动态桥** | 加动态桥的代价见 §1.3.3（只能传值、类型检查挪到激活期、没有同步回调链、多一条绑定路径）；不加以外一条：两个第三方插件互相调服务仍要宿主发版 | 需求方 | **已定：加动态桥**（需求方 2026-12-22 评审反馈；方案据此出 v1.1） |
| U-M4-07 | `wasm.*` 错误码加进 `cordis-core::ErrorCode`（与 M3 加 `hmr.*` 同口径） | 加（v1.1 为 14 个码） | 不加 → 自定义错误映射成 `internal`，可读性与可判性掉一档，AC-06 的「可读错误」要另立判据 | 技术评审 | **按默认结案**：加（14 个，含 v1.1 新增的两个） |

**这七条都不改需求文档 v0.4 的范围、目标与 12 条 AC**：它们定的是「怎么判」与「怎么落」。U-M4-06 的结论只改「服务接口由谁认识」，不改验收 2 的字面——验收 2 的两条路径都满足它，另加一条 Wasm 专属用例 W-M4-13。任何一条要改到 AC 的字面 → 走变更单给 pm，不在本方案上就地改。

### 11.5 未决项

**无。** 七条拍板点已于 2026-12-22 结案（§11.4 最后一列），需要别人定的事项清零；CTO 自己能定的已落成 `D-M4` 决定（§5 / §7 各处）。若评审要求变更任何一条 AC 的字面，走变更单给 pm，并在本方案出 v1.2。

---

## 附录 A · 要同步的文档与改法（实施段做，本单不改仓库文档）

| 文档 | 改什么 | 改法（要点） |
| --- | --- | --- |
| `docs/embedding-contract.md` | 加 M4 面（API-33 起）：`Context::provide_named` / `WasmHost` / `WasmResolver` / `WasmPlugin` / `WasmRegistry` / `WasmLimits` / `TimerPort`；版本号顺延 | 「API-33 `Context::provide_named(name, value)`（按运行期名字提供服务，加性）」「API-34 `WasmHost::resolver/factory/host_plugin`…」「API-35 `WasmResolver`（`impl PluginResolver`）…」「API-36 `WasmRegistry`（快照面）…」「API-37 `WasmLimits` 与限额语义…」「API-38 `WasmConfig.dynamic_services` 与动态服务桥 …」；§6 变更记录加一行 |
| `docs/parity.md` | 加一节「Tier 2（Wasm）语义对拍」（§10.1 的 W 行） | 文字照 §10.1；不改任何既有「dsh 行为」原文 |
| `docs/roadmap.md` | §6 可选 A：8 条工作项打勾、退出条件标「判据见本文档 §3.1」；§9 映射表「Wasm Component 动态插件运行时」的归属改成「可选 A（已实现，feature 关）」；§11 记一行 | 只改状态，不改边界 |
| `docs/plugin-distribution.md` | 接口面与本文档对齐（契约版本、`manifest` 字段、权限面、无 WASI、服务接口由插件自带 WIT 包） | 标「与 M4 方案 v1.1 对齐」；发布链路仍属可选 B |
| `docs/technical-design.md` | §5.2 第 6 条「内核只依赖 `PluginLoader`」改成「内核只依赖 `Plugin`；动态后端在 `cordis-wasm`」（§1.3.1） | 措辞收口，不改不变式 |
| `AGENTS.md` | §2 目录结构加 `crates/cordis-wasm` 与 `guest/`；§3 命令加 `cargo test -p cordis-wasm` 与 guest 的两条；§4 第 4 条措辞同改 | 照抄 |
| `scripts/check-deps.sh` | 加 §9.1 的两条树断言 | 见 §9.1 |
| `.github/workflows/ci.yml` | 加 §9.2 的 `wasm` 步骤 | 见 §9.2 |
| `wiki/` | 新增 `wiki/modules/wasm.md`（改哪儿 / 别碰哪儿 / 为什么）并登记进 `wiki/index.md`；`wiki/decisions.md` 记 D-M4 的口径 | 新页必须双向登记（`make lint-wiki` 门） |

## 附录 B · 交付物清单与落点

| 交付物 | 落点 | 形态 |
| --- | --- | --- |
| 技术方案 v1.1 + 一页决策简报 | 本文件 + `cordis-rs-issue5-M4-Wasm-Component-动态插件运行时-技术方案-v1.1.brief.md`（v1.0 保留作对照）；评审通过后落 `docs/tech/m4-wasm-runtime-design-v1.1.md` | 文档 |
| 宿主侧动态插件运行时 | `crates/cordis-wasm/`（`Cargo.toml`、`wit/`、`src/`（含 v1.1 的 `bridge/dynamic/`）、`tests/`、`tests/fixtures/`） | 代码 |
| 插件开发包 | `guest/cordis-plugin-sdk/`（bindgen 封装、四阶段 trait、`Ctx` 助手、`build.rs` 的 world 生成） | 代码 |
| 示例插件 | `guest/hello/`（只依赖 SDK；AC-12 的底本） | 代码 |
| 示例宿主 | `crates/cordis-runtime/examples/wasm_host.rs`（`required-features = ["wasm"]`） | 代码 |
| 集成测试 | `crates/cordis-wasm/tests/`（W-M4-01–13）、`crates/cordis-runtime/tests/wasm_smoke.rs`（§9.3 的接线） | 代码 |
| 加性面 | `cordis-core` 的 14 个 `wasm.*` 码与 `Context::provide_named`（v1.1）；`cordis-loader` 的 `FileStore::read_bytes`；`cordis-runtime` 的 `wasm` feature 与 `StdFileStore::read_bytes` | 代码 |
| 门禁与 CI | `scripts/check-deps.sh` 两条、`scripts/build-guest-fixtures.sh`、CI `wasm` 步骤 | 工具链 |
| 文档同步 | 附录 A 的九处 | 文档 |

## 附录 C · 实施顺序与依赖建议（不拆任务、不排期）

**原则**：先能判（门禁与账本），再能装（最小语义），再补齐（事件 / 定时器 / 热换），最后端到端。每片的验收 = 它自己的用例 + 全量回归。

| 阶段 | 做什么 | 前置 | 为什么在这个位置 |
| --- | --- | --- | --- |
| P0 · 口径落地 | 把 §10.1 的 W 行与 §7.5 的码表写进仓库文档；加 §9.1 的门禁与 §9.2 的 CI 步骤 | 方案通过 | 门禁与账本先立，后面每片都对着它交 |
| P1 · 宿主骨架 + 契约 | `cordis-wasm` 的 `Engine`/`Store`/`Linker`、宿主接口表（`bind_event!`）与可选的服务接口绑定表（`bind_service!`）、清单解析与版本校验、限额与故障分类；WIT 包 v0.1 落库 | P0 | 契约与执行模型是地基；限额在骨架里就位，后面不会漏 |
| P2 · 最小语义垂直切片 | `WasmPlugin` / `WasmPluginFactory` / `WasmResolver` + 四阶段 + `log`；`guest/cordis-plugin-sdk` + `guest/hello`；跑通 W-01 / W-04 / W-06 / W-10 与 W-M4-01 / 04 / 12 | P1 | **K-1 / K-2 的首轮复核就在这片之后**（最早暴露「契约表达不了」） |
| P3 · 服务（类型化路径） | export 接口 → 代理、import 接口的绑定与收敛、`TimerPort` 与定时器；W-M4-02 | P2 | 服务的类型化边界是最容易被评审质疑的一段，单独交付便于看 |
| P3b · **动态服务桥（v1.1）** | `func_new` 转发函数、`Val` 双向搬运、接口全名匹配、激活期类型比对、`provide_named` 的接线、`result<_, string>` 的约定与 `err` 映射、重入返回 `err`；W-M4-13 | P3（服务登记先稳定） | 它踩的是 wasmtime 的动态 API（A-6），风险集中，单独一片；红了就是 `dynamic_services = false` 的退路 |
| P4 · 事件 | 两个方向的事件桥、事件表与 `event-payload` 变体、订阅静态化；W-M4-03 | P2 | 依赖 P1 的事件表；与 P3 / P3b 可并行 |
| P5 · 失败与限额 | 四类失败 + `restart` 转 `Failed` + 隔离断言；W-M4-06 / 07 | P2 | 故障路径要在热换之前稳定（热换的失败分支复用它的判据） |
| P6 · 热换与回滚 | 复用 `reload_entry` / `reload_entry_with`、工厂钉字节、`wasm.reload`；W-M4-08a / b | P3（服务先稳定）、P5（失败判据先存在） | 它把前面的件串起来；单独交付便于审「有没有碰 loader」 |
| P7 · 端到端与对拍 | §9.3 的接线、`wasm_smoke`、W-M4-11 的 14 条对拍、W-M4-13、W-M4-09 的零特化判据、W-M4-05 的泄漏判据 | P3–P6 | 它不引入新机制，只把判据补齐 |
| P8 · 实测与文档同步 | §9.5 的九项实测表（填数，交负责人；第 9 项是动态桥延迟）；附录 A 的文档同步与 wiki | 与各片同批；实测在 P2 之后即可做首轮 | 实测要早（K-2 要判）；文档随改动同批，不攒到最后 |

**给下一张拆解工单的建议（不写文件名与函数名）**：①每片可独立验收，判据 = 本片用例 + 全量回归绿；②P5 与 P6 都碰失败路径，别并成一片（验收界面会糊）；③P2 之前不要动热换与事件（最小切片先证明契约与执行模型）；④P3b（动态桥）单独一片，它碰的是 wasmtime 的动态 API，别和类型化服务混在一张卡里；④任何一片的验收里如果出现「要给内核加个东西」，按 K-3 停下，不在片内顺手改内核。

## 附录 D · 一页决策简报（v1.1）

正文随本方案单独交付（同目录 `*.brief.md`），四段：结论 / 关键取舍 / 需要拍板 / 最大风险与反转信号。拍板的七条以 §11.4 为准，本文不重复编号。

---

**本方案的可核查锚点（评审用）**

| 要查什么 | 去哪 |
| --- | --- |
| 8 条工作项有没有落点 | §2.1 一条一行 |
| 12 条 AC 与 3 条退出条件 | §3 的表 + §3.1 |
| 7 项指标 | §3.2 |
| 内核到底改没改 | §1.3.1、§4 的「本次不改」、§9.1 的门禁 |
| 语义对齐怎么算数 | §10.1 的 14 行 + AC-11 的共享集口径 |
| 热换为什么不能零中断 | §8.6 的第二段 |
| 资源开销怎么测、线在哪 | §9.5 的两张表 + U-M4-02 |
| Kill criteria 怎么判 | §11.3 的 K-1 / K-2 / K-3 + §9.4 的回退 |
| 还有谁要定什么 | §11.4 的七条（默认 / 代价 / 谁定 / 截止） |
