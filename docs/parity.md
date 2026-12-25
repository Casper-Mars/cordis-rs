# Parity Ledger：dsh Cordis V4 → cordis-rs 能力账本

> 状态：v1.1（M5 · 基线对齐，2026-12-25；原 v1.0（M0 交付物）2026-12-17）
>
> 上游基线：deepseek-harness `e018ed8b99eca2bef24dcd5299146e4e9ab002c4`（dsh v0.4.0-alpha.1，2026-12-23），读的是 `vendor/` 下的 cordis / loader / include / group / timer / hmr / logger-console
>
> 基线口径：cordis 4.0.0-rc.12 / loader 1.0.0-rc.9（上游 pin 与 d87fa15 相比未变）；dsh fork 版本 4.2.2-alpha.3。逐包 pin 见 §1.4，d87fa15 → e018ed8 的增量对账见 §5.1。
>
> 关联：[roadmap.md](roadmap.md) §2 · [technical-design.md](technical-design.md) §3/§5 · [embedding-compatibility.md](embedding-compatibility.md) · [wiki/decisions.md](../wiki/decisions.md)
>
> 分工：本页登记「能力 → 行为 → 来源与测试 → 处置 → 里程碑」。用例级移植清单在 `docs/test-baseline.md`，内核库 API 最小契约在 `docs/embedding-contract.md`，四个关键决策的选项与代价在 `wiki/decisions.md` / `crs_m0_adr`。
> **范围（2026-12-17 定稿）**：本账本的取数范围 = dsh `vendor/` 的七个包（cordis / loader / include / group / timer / hmr / logger-console），即本项目的目标（roadmap v0.4 §0）。dsh 产品层（agent / session / preset / profile / Host Ports / 协议 facade）不登记，见 roadmap §8。2026-12-25 复核：d87fa15 → e018ed8 的增量仍只取七个包（14 个文件，§5.1）；七个包之外与产品层同样不进范围、不进账本。

## 0. 结论

- 能力条目 **41** 条：必须 21 · 可改形态 12 · 不适用 6 · 不要 2。没有第五类，也没有「待定」（定不了的进 §6）。
- 行为基线集合（带标记的条目）**25** 条：生命周期 16 · effect 13 · 配置热更新 11。清单见 §4。
- 上游本地修改日志共 **33** 条（B1–B8、U1–U6、P1–P19），逐条处置在 §5；d87fa15 的 30 条 → 33 条是新增 U5 / U6 / P19 三条（表下「三条新增的依据」）。issue #1 与仓库文档里写的「22 条本地补丁」对不上当前上游（既不是 33 也不是 19），差异也在 §5。
- vendored 七个包**不带测试**：`vendor/{cordis,loader,include,group,timer,hmr,logger-console}` 里没有任何 `*.spec.ts`（只有 `fetch-file` 与 `im/*` 有）。行为描述的第二来源是 dsh 仓库的 20 个框架 spec、126 个用例（§8）。
- **M5 基线对齐（2026-12-25）**：上游基线 e018ed8（dsh v0.4.0-alpha.1；七个包的 dsh fork 版本 4.2.2-alpha.3），版本口径 cordis 4.0.0-rc.12 / loader 1.0.0-rc.9；七个包 14 个改动文件逐条有归属（§5.1），逐包 pin 见 §1.4，受影响条目回填见 §3（K1 / K2 / K8 / K12 / K13 / K15 / L4）。
- 已知缺口 3 处：logger 服务、logger-console、entry 级 isolate/intercept 在 dsh 框架 spec 里没有直接用例（§7），这三处的基线要新写用例而不是移植。
- D9 已定（2026-12-17，人签认）：不做配置表达式。L9 从「可改形态」改成「不要」、基线标记去掉；L8 保留解析但拒绝求值；L13 的 dump 改为输出静态组合。

- 本页是对同路径旧版（提交 b1876dc，按 cordis 4.0.0-rc.7 / loader 1.0.0-rc.5 写成，来源只到文件路径、补丁按 1–22 编号）的重写：v1.0 按 rc.12 / rc.9（d87fa15）重出，v1.1 把基线跟到 e018ed8（v0.4.0-alpha.1，仍是 rc.12 / rc.9）；rc.7 / 1–22 是旧版的历史口径，不是现行基线。旧版内容仍在 git 历史里，不丢。

## 1. 口径

### 1.1 处置四类

| 处置 | 含义 | 判据 | 后果 |
| --- | --- | --- | --- |
| **必须** | Rust 必须给出等价语义 | dsh 行为是框架契约：去掉会破坏 profile 数据兼容、收敛顺序或确定性语义 | 落 M1–M3；带基线标记的进行为基线 |
| **可改形态** | 能力保留，实现形态不同 | JS / Node 的某种机制在 Rust 没有对应物，但能力本身有 | 条目里写明「形态怎么改」；行为基线照旧 |
| **不适用** | 该条是 JS / Node / 打包侧细节 | 落不成 Rust 语义，且去掉不影响能力 | 只记录、不实现、不进里程碑 |
| **不要** | 有意不复刻 | 会把 JS 实现细节带进内核，或与设计红线冲突 | 写进设计红线，防止后来者「补回来」 |

定不了的不写进这四类，进 §6 并写明缺什么信息、谁来决定。

### 1.2 来源与测试怎么写

- 来源：`vendor/<包>/src/<文件>.ts#<符号>`，符号是导出类 / 方法 / 函数名（不是行号）；本地补丁用 `vendor/README.md#P8` 这种编号。
- 测试：dsh 仓库的 spec 路径加 `it()` 标题原文。**vendored 包本身没有测试**，所以测试列指向 dsh 仓库，不指向 `vendor/`。

### 1.3 基线标记

三个标记，一条可多选，无标记写 “—”。语义如下：

- “生命周期”：fiber 状态转移、插件装载 / 卸载、entry 树增删移、自 dispose 判定、HMR 重载顺序。
- “effect”：effect / disposer 的归属、清理顺序、注册门、exporter 与 timer 这类「注册即副作用」的东西。
- “配置热更新”：候选解析、volatile 提交、entry 更新决策、patch / include 重读、配置回写。

筛选方式：§2 索引表的“基线”列是逐行事实源；§4 给出同一份数据生成的编号清单（两者由同一份数据生成，必须一致）。

### 1.4 逐包 pin（2026-12-25，基线 e018ed8）

| 包 | 上游版本 | 上游 commit | dsh fork 版本 | 本次（d87fa15 → e018ed8）源码改动 |
| --- | --- | --- | --- | --- |
| cordis | 4.0.0-rc.12 | `01b3962` | 4.2.2-alpha.3 | 6 个文件（P19 ×5 + U5 + U6：context / events / reflect / registry / service / utils） |
| loader | 1.0.0-rc.9 | `01b3962` | 1.2.2-alpha.3 | 1 个文件（config/isolate.ts，P19） |
| include | 1.2.0 | `01b3962` | 1.2.2-alpha.3 | 无（仅 package.json） |
| group | 1.0.0 | `01b3962` | 1.2.2-alpha.3 | 无（仅 package.json） |
| timer | 1.1.4 | `01b3962` | 1.3.2-alpha.3 | 无（仅 package.json） |
| hmr | 1.0.15 | `ed8a775` | 1.2.2-alpha.3 | 无（仅 package.json） |
| logger-console | 1.0.0 | `01b3962` | 1.2.2-alpha.3 | 无（仅 package.json） |
| http（七个包之外，P17） | 1.6.0 | `bc9fae7`（`v4.0.0-rc.13`） | 1.6.3-alpha.3 | 无（仅 package.json） |

表下注：上游 pin 与 d87fa15 相比**未变**（cordis / loader / include / group / timer / logger-console @ `01b3962`；`hmr` @ `ed8a775`，1.0.15；`http` @ `bc9fae7`，1.6.0 / rc.13，见 P17）——**hmr 与 http 的上游 commit 与 rc.12 那批不同，所以单列**；变的是 dsh fork 版本号（见上表「dsh fork 版本」列，7 个 package.json 各 1 行，§5.1）。schemastery（3.18.0 @ `cf0b7e5`）与 cosmokit（1.8.1 @ `02e691c`）不在七个包、上游 pin 也未变，不登记（逐符号对照在 [parity-schema.md](parity-schema.md)）。表里的 commit 是各包上游仓库的 pin，不是本页头部的 dsh 基线 pin（dsh 基线只在头部一处）。

## 2. 账本索引（可筛）

### A. 内核：Context / 服务 / DI / Fiber / Effect / 事件

| 编号 | 能力 | 处置 | 基线 | 里程碑 |
| --- | --- | --- | --- | --- |
| K1 | 根 Context 与子上下文 | 可改形态 | — | M1 |
| K2 | 服务注册与隔离作用域 | 必须 | 生命周期 / effect | M1 |
| K3 | 依赖注入与收敛 | 必须 | 生命周期 / effect | M1 |
| K4 | Fiber 状态机与生命周期转移 | 必须 | 生命周期 / effect | M1 |
| K5 | Effect 归属与 LIFO 清理 | 必须 | effect / 生命周期 | M1 |
| K6 | 卸载期拒绝注册与重入清理 | 必须 | effect / 生命周期 | M1 |
| K7 | 插件形态、运行时记录与失败隔离 | 必须 | 生命周期 | M1 |
| K8 | 五种事件派发、filter 与监听归属 | 必须 | 生命周期 / effect | M1 |
| K9 | 内置事件契约与移除语义 | 必须 | 生命周期 / 配置热更新 | M1 |
| K10 | 配置两段式与候选解析 | 可改形态 | 配置热更新 / 生命周期 | M2 |
| K11 | volatile 引用提交（跨包：cosmokit / schemastery / cordis / loader） | 必须 | 配置热更新 / effect | M2 |
| K12 | intercept 元数据合并 | 必须 | — | M1 |
| K13 | Logger 服务与 exporter | 可改形态 | effect | M3（已落） |
| K14 | 访问失败错误的堆栈裁剪（U3） | 不适用 | — | — |
| K15 | Traceable 代理与 this 绑定 | 不要 | — | — |
| K16 | 公开 API 文档与生成门禁（P3） | 可改形态 | — | M1 |

### B. Loader：entry 树 / group / include / patch / 解析

| 编号 | 能力 | 处置 | 基线 | 里程碑 |
| --- | --- | --- | --- | --- |
| L1 | entry 选项与选项校验 | 必须 | — | M2 |
| L2 | entry 树的 create / update / move / remove 与 store | 必须 | 生命周期 | M2 |
| L3 | Entry.update 的差异比较与重挂 / volatile 决策 | 必须 | 生命周期 / 配置热更新 | M2 |
| L4 | entry 级 isolate / intercept 装载 | 必须 | 配置热更新 / effect | M2 |
| L5 | group 嵌套与子树 | 必须 | 生命周期 / 配置热更新 | M2 |
| L6 | Include 文件挂载、写回、冲突与持久化 | 必须 | 生命周期 / 配置热更新 | M2 |
| L7 | patch 应用与「边插边索引」 | 必须 | 配置热更新 | M2 |
| L8 | YAML 方言与源码位置 | 可改形态 | — | M2 |
| L9 | 配置表达式求值与求值位置（!!js） | 不要 | — | — |
| L10 | 模块解析与项目 scope | 可改形态 | — | M2（静态）/ M4（动态，已落：`WasmResolver` + `WasmPluginFactory`） |
| L11 | Loader 事件与自 dispose 判定 | 必须 | 生命周期 / 配置热更新 | M2 |
| L12 | commit 回写与 schema simplify | 必须 | 配置热更新 | M2 |
| L13 | --dump-config 组合等价物 | 必须 | — | M3（已落） |

### C. 核心插件：timer / hmr / logger-console

| 编号 | 能力 | 处置 | 基线 | 里程碑 |
| --- | --- | --- | --- | --- |
| T1 | timer：timeout 与 interval | 可改形态 | effect | M3（已落） |
| T2 | timer：debounce / throttle 与释放后惰性 | 必须 | effect | M3（已落） |
| H1 | HMR：文件监听、debounce 与就绪语义 | 可改形态 | effect / 配置热更新 | M3（已落） |
| H2 | HMR：模块分类与受影响 entry 重载 | 可改形态 | 生命周期 | M3（已落） |
| H3 | HMR：失败回滚与构建错误展示 | 可改形态 | 生命周期 | M3（已落） |
| O1 | logger-console 的 ConsoleExporter | 可改形态 | effect | M3（已落） |

### D. 平台与打包（Node / npm / 构建）

| 编号 | 能力 | 处置 | 基线 | 里程碑 |
| --- | --- | --- | --- | --- |
| X1 | Node 模块缓存身份（P9） | 不适用 | — | — |
| X2 | Web 外壳的内建模块默认导入（P12） | 不适用 | — | — |
| X3 | 构建与发布形态（B1–B7） | 不适用 | — | — |
| X4 | 插件显示元数据（B8） | 可改形态 | — | M5（2026-12-23，D19） |
| X5 | HTTP / fetch-file 的本地补丁（P14–P18） | 不适用 | — | — |
| X6 | HMR 的 YAML locale 导入移除（P1） | 不适用 | — | — |

## 3. 条目详解

### A. 内核：Context / 服务 / DI / Fiber / Effect / 事件

#### K1 · 根 Context 与子上下文

- **dsh 行为**：根 Context 持有 isolate / intercept 两张符号表；ctx.extend(meta) 用原型继承造子上下文（不改父）；ctx[Context.root] 恒指根；Context.is() 靠全局 symbol 判型（跨 realm、跨多份 cordis）。
- **来源**：`vendor/cordis/src/context.ts#Context.extend`、`vendor/cordis/src/context.ts#Context.is`、`vendor/cordis/src/context.ts#Context.root`、`vendor/cordis/src/utils.ts#symbols`
- **测试**：scripts/cordis-core-rc12.spec.ts「exposes the root context through Context.root only」
- **处置**：可改形态——原型继承 → 显式父子链 + 共享 scope 表；对外只保留 extend / isolate / intercept / root 四个入口的等价语义。
- **边界**：extend() 的 own 属性覆盖继承属性；isolate()/intercept() 都建在 extend 上，父上下文永不被改写；**isolate / intercept 的名字按字面**（M5 回填，P19：内核不做字符归一，`a.b` 与 `a:b` 是两个名字）。
- **基线 / 里程碑**：— / M1

#### K2 · 服务注册与隔离作用域

- **dsh 行为**：ctx.provide(name, value, check) 建一个 effect 注册实现，实现按 isolate label 存在 ReflectService.store；ctx.get(name, strict) 不要求 inject，strict 时只返回提供方 fiber 为 ACTIVE 的实现；ctx.isolate(name, label) 换 label（同 label 合并作用域；新作用域无 provider 时读它直接抛错，不回退注入视图）；注册与退役经 notify() 唤醒同 scope 依赖方并 emit internal/service；退役等待 impl.dependents 清空。
- **来源**：`vendor/cordis/src/reflect.ts#ReflectService.provide`、`vendor/cordis/src/reflect.ts#ReflectService._getImpl`、`vendor/cordis/src/reflect.ts#ReflectService.notify`、`vendor/cordis/src/reflect.ts#Impl`、`vendor/cordis/src/context.ts#Context.isolate`、`vendor/cordis/src/utils.ts#normalizeServiceName`、`vendor/README.md#U5`、`vendor/README.md#P19`（M5 补：U5 的关联名分隔符、P19 的归一入口）
- **测试**：scripts/cordis-core-rc12.spec.ts「separates own isolated provisions from the committed injection」「does not inherit the injected view across an isolation boundary」「isolates a context pinned to its parent realm label from the injected view」
- **处置**：必须——服务表 + 作用域表是内核契约；Rust 用 ServiceKey 与字符串动态查询并存，作用域表用 Rc 共享。
- **边界**：同一 label 下重复注册抛错；提供方非 ACTIVE 时 strict 查询返回 undefined；provide 的 disposer 是 async，要等依赖方清理完才从 provisions 移除。**服务名是字面量**（M5 回填，U5 / P19）：`a.b` 与 `a:b` 是两个服务，不归一 / 不校验 / 不保留兼容层——上游 P19 的点号→冒号静默归一不移植，用 `a.b` 声明的依赖不会解析到只提供 `a:b` 的提供方（口径落 M5 契约 §1 第 7 条、反向断言落用例 K2-B1，均 T2 落）。
- **基线 / 里程碑**：生命周期 / effect / M1

#### K3 · 依赖注入与收敛

- **dsh 行为**：Inject.resolve() 把数组 / 对象 / 继承声明归一成 name→intercept-config；fiber 的 epoch 由 _revision 与每个依赖实现的 uid 拼成，任一缺失即 INACTIVE；_checkImpl 逐个校验 impl.check；_refresh → _setEpoch 决定 reload / unload；_reload 先把本轮依赖写进 fiber.committed 并登记 dependents，_unload 等依赖方卸载完再释放自己。
- **来源**：`vendor/cordis/src/registry.ts#Inject.resolve`、`vendor/cordis/src/registry.ts#Inject`、`vendor/cordis/src/fiber.ts#Fiber._refresh`、`vendor/cordis/src/fiber.ts#Fiber._checkImpl`、`vendor/cordis/src/fiber.ts#Fiber._reload`、`vendor/cordis/src/fiber.ts#Fiber._unload`
- **测试**：scripts/cordis-core-lifecycle.spec.ts「separates own isolated provisions from the committed injection」；scripts/cordis-core-rc12.spec.ts「settles pending and failed fibers to DISPOSED」
- **处置**：必须——依赖驱动收敛是 Cordis 的核心语义，收敛顺序就是行为基线的判定对象。
- **边界**：服务替换（uid 变化）会重挂整个 fiber；失败过的 fiber 只能靠 update() 恢复；依赖声明也能在 internal/plugin 通知里补（P2）。
- **基线 / 里程碑**：生命周期 / effect / M1

#### K4 · Fiber 状态机与生命周期转移

- **dsh 行为**：六态 FiberState（PENDING / LOADING / ACTIVE / FAILED / DISPOSED / UNLOADING）由 uid、_error、epoch 推导；_setEpoch 只在 epoch 变化时驱动 _reload / _unload，inertia 串行化转移；_updateState 发 internal/status，且只在 ACTIVE 与非 ACTIVE 之间变化时 notify 自己提供的服务；await() 等当前转移结束并重抛启动错误；根 fiber uid=0 且 dispose() 等于 restart()；子 fiber 的 disposer 由父 fiber 的 effect 拥有，internal/plugin 发布后才解析 inject（P2）。
- **来源**：`vendor/cordis/src/fiber.ts#FiberState`、`vendor/cordis/src/fiber.ts#Fiber._getState`、`vendor/cordis/src/fiber.ts#Fiber._updateState`、`vendor/cordis/src/fiber.ts#Fiber._setEpoch`、`vendor/cordis/src/fiber.ts#Fiber.await`、`vendor/cordis/src/fiber.ts#Fiber.dispose`
- **测试**：scripts/cordis-core-lifecycle.spec.ts「cleans up a superseded activation failure and accepts the latest update」「publishes successful retained-instance updates and ignores stale or rejected completions」；scripts/cordis-core-rc12.spec.ts「settles pending and failed fibers to DISPOSED」
- **处置**：必须——状态机是 M1 的验收主干，六态与转移条件都要等价。
- **边界**：激活失败只记 _error、不自动重试；被取代的 load 仍要清理但不能覆盖新目标（P2）；uid=null 的 fiber 不能再 restart。
- **基线 / 里程碑**：生命周期 / effect / M1

#### K5 · Effect 归属与 LIFO 清理

- **dsh 行为**：fiber.effect(execute, label) 立即执行，收集函数 / Promise<函数> / 同步或异步迭代器产出的 disposer；在「返回的 disposer 被调用」与「fiber 卸载」二者中先发生的那次，按注册逆序清理；多个 disposer 的异步清理是并发的（要串行必须在同一个 disposer 里 await）；_execute 支持 generator 与 async generator，每个迭代步先检查 epoch 是否失效；label 组成 EffectMeta 树供 getEffects() 诊断。
- **来源**：`vendor/cordis/src/fiber.ts#Fiber.effect`、`vendor/cordis/src/fiber.ts#Fiber._execute`、`vendor/cordis/src/fiber.ts#Fiber._unload`、`vendor/cordis/src/fiber.ts#Fiber.getEffects`、`vendor/cordis/src/fiber.ts#EffectMeta`、`vendor/cordis/src/fiber.ts#runDisposable`、`vendor/cordis/src/fiber.ts#effectInertia`
- **测试**：scripts/cordis-core-lifecycle.spec.ts 全 8 条；scripts/loader-volatile-update.spec.ts「keeps references on invalid updates and replaces them on mixed updates」
- **处置**：必须——generation 拥有 + LIFO + 异步等待是设计红线 2，M1 首日前提。
- **边界**：disposer 单次（epoch 闸门），第二次调用返回同一个 task；同步 setup 失败会回滚已收集清理（P2）；async effect 的 then 是「setup 完成后拿 disposer」。
- **基线 / 里程碑**：effect / 生命周期 / M1

#### K6 · 卸载期拒绝注册与重入清理

- **dsh 行为**：assertActive()（uid 已清 → CordisError INACTIVE_EFFECT）与 state===UNLOADING 两处关注册门；wrapper 先 _disposables.push 再跑 execute，让重入卸载能等 setup 与已收集清理；同步失败移除 wrapper 并回滚；_unload 先等 provisions.dependents 归零再清自己的 disposer（依赖方 teardown 期间仍能读服务）；runDisposable 通过 effectInertia 让外层 owner 能 join 已在跑的清理。
- **来源**：`vendor/cordis/src/fiber.ts#Fiber.effect`、`vendor/cordis/src/fiber.ts#Fiber.assertActive`、`vendor/cordis/src/fiber.ts#CordisError`、`vendor/cordis/src/fiber.ts#Fiber._unload`、`vendor/README.md#P2`
- **测试**：scripts/cordis-core-lifecycle.spec.ts「cleans up a superseded activation failure and accepts the latest update」；scripts/cordis-core-rc12.spec.ts「settles pending and failed fibers to DISPOSED」
- **处置**：必须——dsh 踩坑后的加固（P2），重写时必须从第一天就是设计前提。
- **边界**：PENDING / LOADING 期间注册合法，只有 UNLOADING 拒绝；disposer 内部再注册 effect 必然失败。
- **基线 / 里程碑**：effect / 生命周期 / M1

#### K7 · 插件形态、运行时记录与失败隔离

- **dsh 行为**：registry.resolve() 认函数 / 类 / {apply} 对象；同一 callback 共用一个 Plugin.Runtime（fibers 列表 + Config schema），ctx.plugin() 建 fiber 并返回 thenable；ctx.inject(deps, cb) 是 {inject, apply} 的简写；internal/plugin 发布失败会同步 dispose 子 fiber 再抛；emitPluginDisposed 对每个观察者单独 try/catch，一个监听抛错不阻断父的清理；registry.delete(plugin) 释放该插件全部 fiber。
- **来源**：`vendor/cordis/src/registry.ts#RegistryService.plugin`、`vendor/cordis/src/registry.ts#RegistryService.resolve`、`vendor/cordis/src/registry.ts#RegistryService.inject`、`vendor/cordis/src/registry.ts#RegistryService.delete`、`vendor/cordis/src/registry.ts#Plugin.Runtime`、`vendor/cordis/src/fiber.ts#emitPluginDisposed`
- **测试**：scripts/cordis-core-rc12.spec.ts；scripts/cordis-entry-commit.spec.ts「reports explicit Fiber saves and self-disposal but ignores child disposal」
- **处置**：必须——插件装载入口与失败隔离是「单插件失败不影响其他 fiber」的落点。
- **边界**：同一插件的多个 fiber 共用配置 schema 与显示名；子插件失败只记 logger；在已 disposed 的 fiber 上 ctx.plugin() 抛错。
- **基线 / 里程碑**：生命周期 / M1

#### K8 · 五种事件派发、filter 与监听归属

- **dsh 行为**：emit（同步跑完所有 listener；同步异常合成一个命名事件的 AggregateError；被拒 Promise 走那个 listener 的 logger）、parallel（并发 await，共享同一个 aggregate 报错器）、serial（顺序 await，首个 bail 值即停）、bail（serial 的同步版，判据 isBailed()：非 null/false/undefined）、waterfall（末参 next，不调用即否决，next 二次调用抛错）；_resolve() 处理可选 thisArg 与 Context.filter（global 监听绕过）；dispatch() 枚举绑定回调、已 unregister 的跳过（waterfall 调 next）（U4）；on/once 是 effect、返回 disposer。
- **来源**：`vendor/cordis/src/events.ts#EventsService.emit`、`vendor/cordis/src/events.ts#EventsService.parallel`、`vendor/cordis/src/events.ts#EventsService.serial`、`vendor/cordis/src/events.ts#EventsService.bail`、`vendor/cordis/src/events.ts#EventsService.waterfall`、`vendor/cordis/src/events.ts#EventsService.dispatch`、`vendor/cordis/src/events.ts#EventsService.on`、`vendor/cordis/src/events.ts#EventsService.once`、`vendor/cordis/src/events.ts#isBailed`、`vendor/cordis/src/events.ts#aggregate`、`vendor/cordis/src/events.ts#Hook`、`vendor/README.md#U6`（M5 补：on / once 的选项形状）
- **测试**：scripts/cordis-core-emit.spec.ts 4 条；scripts/cordis-core-events-removal.spec.ts 5 条
- **处置**：必须——派发语义与错误聚合顺序直接决定插件可观察行为，M1 验收项。
- **边界**：派发期间被移除的监听不再执行（U4）；internal/* 事件不触发 internal/dispatch 观察；ctx.once() 在并发 serial 派发里也只跑一次。**监听注册的选项形状**（M5 回填，U6）：Rust 的 `on` / `once` 不带选项、`on_with` 收 `HookOptions`（`prepend` / `global`），从来没有 boolean 第三参——上游 U6 之后与 Rust 现状同形，行为由既有用例 `prepend_puts_a_hook_in_front_of_its_event`、`s_evt_04_once_runs_exactly_once` 覆盖。
- **基线 / 里程碑**：生命周期 / effect / M1

#### K9 · 内置事件契约与移除语义

- **dsh 行为**：internal/plugin、internal/status、internal/service、internal/update（waterfall：跳过 next 表示保留实例）、internal/commit、internal/config（waterfall：解析并校验）、internal/get 与 internal/set（waterfall）、internal/listener（bail 否决注册）、internal/dispatch；内建监听把 fiber 级 _hooks[internal/update] 组织成链（prepend 在 rc.12 会抛，DisposableList 没有 unshift——U4 记录），已被移除的 listener 在链上以 next() 让过。
- **来源**：`vendor/cordis/src/events.ts#Events`、`vendor/cordis/src/events.ts#EventsService.constructor`、`vendor/cordis/src/fiber.ts#Fiber.update`、`vendor/cordis/src/fiber.ts#Fiber._hooks`
- **测试**：scripts/cordis-core-events-removal.spec.ts「internal/update continues past a removed fiber listener」；scripts/loader-volatile-update.spec.ts「bypasses custom update hooks for volatile changes and retains them for mixed changes」
- **处置**：必须——这些事件名是插件 ABI：loader / timer / hmr / logger 都挂在上面，改名等于改契约。
- **边界**：事件名与参数形状是外部契约；internal/update 的 next 调用与否决定是否重挂。
- **基线 / 里程碑**：生命周期 / 配置热更新 / M1

#### K10 · 配置两段式与候选解析

- **dsh 行为**：fiber.rawConfig 是原始输入（不求值不校验），fiber.effectiveConfig 是最近一次激活或保留实例的更新实际使用的对象；fiber.resolveConfig(candidate) 走 internal/config waterfall 并校验，是纯函数（不发布结果、不替换 raw、不提交 volatile 引用）；fiber.update(config, noSave) 先解析候选（已加载时），再 internal/commit 落原始值、写 fiber.config、走 internal/update waterfall（监听可 veto restart）；未激活的 fiber 推迟到激活时再解析（惰性，此刻 inject 已可用）；校验用 Standard Schema（~standard.validate），失败抛 ValidationError（路径格式化）。
- **来源**：`vendor/cordis/src/fiber.ts#Fiber.rawConfig`、`vendor/cordis/src/fiber.ts#Fiber.effectiveConfig`、`vendor/cordis/src/fiber.ts#Fiber.resolveConfig`、`vendor/cordis/src/fiber.ts#Fiber.update`、`vendor/cordis/src/fiber.ts#resolveConfig`、`vendor/cordis/src/fiber.ts#ValidationError`、`vendor/README.md#P7`
- **测试**：scripts/cordis-config-access.spec.ts 4 条
- **处置**：可改形态——Standard Schema → Rust Config derive / serde；要保留的是四条语义：原始值保留、候选解析纯、发布点唯一、惰性解析。
- **边界**：异步校验直接抛 TypeError（不支持）；候选解析失败不得污染 running 值；被取代的 update 不能覆盖缓存（P7）。
- **基线 / 里程碑**：配置热更新 / 生命周期 / M2

#### K11 · volatile 引用提交（跨包：cosmokit / schemastery / cordis / loader）

- **dsh 行为**：用 schema 元数据 equalExceptVolatile(prev, next, schema) 判断「只有 volatile 字段变了」；只有这种情形才进 Entry._commitVolatile()：用 fiber.resolveConfig(raw) 重新解析候选、比较普通有效值，两者相同才逐个 updateVolatile(ref, source) 提交引用，并对变化的 path 发一次性 loader/volatile-update（Context.filter 限定只投给所属 fiber）；值相同不通知；非法候选只 warn 并保留旧引用；普通字段变化退回普通重挂载；raw config 保留到下次激活。
- **来源**：`vendor/loader/src/config/diff.ts#equalExceptVolatile`、`vendor/loader/src/config/diff.ts#equal`、`vendor/loader/src/config/entry.ts#Entry._commitVolatile`、`vendor/loader/src/config/entry.ts#Entry.update`、`vendor/cordis/src/fiber.ts#Fiber.effectiveConfig`、`vendor/README.md#P8`
- **测试**：scripts/loader-volatile-update.spec.ts 23 条（如「commits all references before one local event without remounting」「keeps references on invalid updates and replaces them on mixed updates」）；scripts/loader-config-diff.spec.ts 11 条；scripts/volatile-config.spec.ts 10 条
- **处置**：必须——「配置改了不重挂载、只提交引用」是 dsh 的生产行为，跨四个包，必须合成一条登记。
- **边界**：只有「changes 恰好是 config 且 fiber ACTIVE 且 ctx 原型未变」才进 volatile-only 路径；所有引用先提交再发一次事件；resolveConfig 抛错按非法候选处理。
- **基线 / 里程碑**：配置热更新 / effect / M2

#### K12 · intercept 元数据合并

- **dsh 行为**：Service[symbols.resolveIntercept]() 先收集祖先 Context.intercept 表（离根近的在前），再把注入处元数据 unshift 到最前（优先级最低），用 Service[symbols.mergeIntercept] 合并（默认浅 assign，可覆盖）；ctx.intercept(name, cfg) 造子上下文加一层；inject 里声明的同名 config 也进入注入处元数据。
- **来源**：`vendor/cordis/src/service.ts#Service[symbols.resolveIntercept]`、`vendor/cordis/src/service.ts#Service[symbols.mergeIntercept]`、`vendor/cordis/src/context.ts#Context.intercept`、`vendor/cordis/src/registry.ts#Inject`
- **测试**：scripts/cordis-core-rc12.spec.ts「merges injected metadata under context intercepts」「merges through an overridden mergeIntercept in increasing precedence」
- **处置**：必须——intercept 层是「按服务的配置层」，与 isolate 一起构成作用域语义。
- **边界**：合并顺序即优先级，不是按名字覆盖；intercept 只影响其下插件，不改父上下文。**intercept 表键按字面**（M5 回填，P19）：服务名不做归一，intercept 表以原样字符串作键。
- **基线 / 里程碑**：— / M1

#### K13 · Logger 服务与 exporter

- **dsh 行为**：ctx.logger(name?) 是可调用服务：名字缺省取 intercept 的 name，再缺省 hyphenate(fiber.name)，meta.fiber 是 WeakRef；四级方法的 exporter 阈值优先级是 exporter.levels[name] 再 levels.default 再 logger.level 再 INFO（默认会吞 debug）；Logger.format() 处理 %s / %d / %i / %f / %o / %O / %c / %C、首参 Error 换成 stack、按行按 maxLength（默认 10240）截断；LoggerService.exporter(exporter) 是 effect、随 fiber 释放；构造函数自带 1000 条环形 buffer；单参 Error 沿 cause 递归、AggregateError 逐条打。
- **来源**：`vendor/cordis/src/logger.ts#LoggerService`、`vendor/cordis/src/logger.ts#LoggerService.exporter`、`vendor/cordis/src/logger.ts#Logger._method`、`vendor/cordis/src/logger.ts#Logger.format`、`vendor/cordis/src/logger.ts#LoggerLevel`、`vendor/cordis/src/logger.ts#Message`、`vendor/cordis/src/logger.ts#Exporter`
- **测试**：无直接 spec（缺口，见 §7）；间接：packages/boot/app-boot/tests/app-boot.spec.ts「stops collecting startup diagnostics after a successful boot」（断言释放后 exporters 数量减少）
- **处置**：可改形态——tracing + 结构化 exporter trait；保留消息字段（sn/ts/name/type/level）与阈值优先级。
- **边界**：exporter 注册即 effect；level 缺省 INFO；内置 buffer exporter 不进入 disposal 记录（只按 overflow 裁剪）。
- **回填（M5，AC-05）**：级别数值顺序 **error → warn → info → debug**；默认阈值 `info` 下 error / warn / info 可见、debug 被吞（阈值优先级与用例见 §9 K13-B3）。
- **基线 / 里程碑**：effect / M3（已落）

#### K14 · 访问失败错误的堆栈裁剪（U3）

- **dsh 行为**：context proxy 的 get/set trap 在结果未知前先建无栈占位 Error（createAccessError），只在失败时用 enhanceAccessError() 造原生 Error 并把栈裁到调用方；成功访问不捕获栈；internal/get、internal/set waterfall 与 accessor 钩子收到的都是这个占位符。
- **来源**：`vendor/cordis/src/reflect.ts#enhanceAccessError`、`vendor/cordis/src/reflect.ts#createAccessError`、`vendor/cordis/src/reflect.ts#ReflectService.handler`、`vendor/README.md#U3`
- **测试**：scripts/cordis-access-error.spec.ts 2 条
- **处置**：不适用——这是 V8 栈帧裁剪；Rust 侧用 #[track_caller] 或显式错误原因表达「错在调用点」，不复制机制。
- **边界**：占位符被多个钩子共享，不能当普通错误读 stack。
- **基线 / 里程碑**：— / —

#### K15 · Traceable 代理与 this 绑定

- **dsh 行为**：服务/方法被 getTraceable(ctx, value) 包成 Proxy，让方法调用看到调用方（use site）的 ctx，symbols.shadow 区分 def site 与 use site；createShadow / withProps 做只读覆盖；Service[symbols.filter] 决定某服务对某 ctx 是否可见（isolate label 相同）；createCallable() 造可调用服务（如 ctx.logger()）。
- **来源**：`vendor/cordis/src/utils.ts#getTraceable`、`vendor/cordis/src/utils.ts#createTraceable`、`vendor/cordis/src/utils.ts#withProps`、`vendor/cordis/src/utils.ts#createShadow`、`vendor/cordis/src/utils.ts#createCallable`、`vendor/cordis/src/service.ts#Service[symbols.filter]`
- **测试**：scripts/cordis-config-access.spec.ts「uses the canonical fiber through registry wrappers and retains raw input without updating」
- **处置**：不要——Proxy / this 绑定不复刻（design 红线 5）；Rust 用显式 ctx 参数 + ServiceKey 表达同一语义。
- **边界**：要保留的是「服务方法拿到哪个 ctx」，不是 Proxy 机制本身。**Rust 没有 associate 机制**（M5 回填，U5）：冒号只是命名约定、内核不拆分不拼接，服务名是整串（上游 U5 的关联名父子解析在 Rust 无对应面）。
- **基线 / 里程碑**：— / —

#### K16 · 公开 API 文档与生成门禁（P3）

- **dsh 行为**：公开插件作者面的成员都带 JSDoc（@param / @returns 加处置语义、waterfall 否决、bail 条件、错误用例），网站 API 参考由这些注释生成，缺注释直接报错；该补丁 comment-only，不改变行为。
- **来源**：`vendor/README.md#P3`、`scripts/cordis-core-api.spec.ts`
- **测试**：scripts/cordis-core-api.spec.ts 2 条（其中「rejects a public core class without source JSDoc」）
- **处置**：可改形态——换成 rustdoc + 文档门禁（missing_docs / 生成器检查），不复制 JSDoc 形态。
- **边界**：注释不承担行为契约；行为契约以行为基线的用例为准。
- **基线 / 里程碑**：— / M1

### B. Loader：entry 树 / group / include / patch / 解析

#### L1 · entry 选项与选项校验

- **dsh 行为**：EntryOptions = id / name / config / group / disabled / inject（isolate 与 intercept 由 isolate 模块扩展）；validateOptions(options, sep, deep) 校验：name 必填字符串、group 布尔、disabled 是布尔或 !!js 节点（isJsExpr）、group:true 时 config 必须是数组、inject 是数组或对象、isolate 值只能是 true 或字符串、intercept 必须是对象；deep 时递归校验组内子项；失败抛 EntryValidationError（formatIssues / formatLocation 带源码位置）；P11 放行含 : 的显式 id（上游会报 id must not contain）；ensureId() 补随机 id（无 id 的行等于每次重挂）；Entry.id 用 EntryTree.sep 拼父树路径，但 resolve() 仍按 : 切分，含 : 的 id 不能按嵌套路径寻址。
- **来源**：`vendor/loader/src/config/utils.ts#validateOptions`、`vendor/loader/src/config/utils.ts#EntryValidationError`、`vendor/loader/src/config/utils.ts#formatIssues`、`vendor/loader/src/config/utils.ts#isJsExpr`、`vendor/loader/src/config/tree.ts#EntryTree.ensureId`、`vendor/loader/src/config/tree.ts#EntryTree.sep`、`vendor/loader/src/config/entry.ts#Entry.id`、`vendor/loader/src/config/entry.ts#Entry.merge`、`vendor/README.md#P11`
- **测试**：scripts/cordis-loader-rc9.spec.ts「rejects invalid options before a tree changes」「accepts explicit ids containing the separator from a file」；scripts/cordis-entry-commit.spec.ts「mounts explicit ids containing the separator without nested-path resolution」
- **处置**：必须——profile 里已有的行（含带 : 的生成 id）必须能读进来；dsh 的 disabled: !!js 这种写法按 L8 报错（D9），其余校验规则与失败位置提示保持。
- **边界**：校验必须先于任何树变更（失败无副作用）；组创建失败会先 _reject() 已注册 entry 再抛。
- **基线 / 里程碑**：— / M2

#### L2 · entry 树的 create / update / move / remove 与 store

- **dsh 行为**：EntryTree.create() = resolveGroup 到 validateOptions(deep) 到 ensureId 到父组 data splice 到 commit({id, group, options}) 到 EntryGroup.create()；update(id, options, parent?, position?) 合并后校验，parent 变化即移动；跨树移动（U1）先 members(entry) 收集同组同树成员，再查目标 tree.store 是否已占这些 id（占用直接抛错、两棵树都不变），然后源树 unlink、目标树 splice、把成员的 store 注册与 subgroup.tree 一起转移；remove() 先 group.remove() 反注册再 commit（Loader 靠这个顺序区分「移除」与「自 dispose」）；变更报文 EntryChange 交给子类 commit()，根树（Loader）是空实现。
- **来源**：`vendor/loader/src/config/tree.ts#EntryTree.create`、`vendor/loader/src/config/tree.ts#EntryTree.update`、`vendor/loader/src/config/tree.ts#EntryTree.remove`、`vendor/loader/src/config/tree.ts#EntryTree.resolveGroup`、`vendor/loader/src/config/tree.ts#members`、`vendor/loader/src/config/tree.ts#EntryChange`、`vendor/loader/src/config/group.ts#EntryGroup.create`、`vendor/loader/src/config/group.ts#EntryGroup.remove`、`vendor/loader/src/config/group.ts#EntryGroup.unlink`、`vendor/README.md#U1`
- **测试**：scripts/cordis-entry-commit.spec.ts「reports assigned ids and applied options for create, update, move and remove」；scripts/cordis-include-journal.spec.ts「rejects a cross-tree move onto an id the destination already holds」「transfers the members of a group moved into the Include」
- **处置**：必须——entry 树是配置的骨架；跨树移动的「先检查、再动」与报告形状（U1）是数据正确性的前提。
- **边界**：跨树移动报两次（源树 remove 无 options、目标树 create 无 legacy，U1）；同树移动才带 from；文件驱动的协调不产报告。
- **基线 / 里程碑**：生命周期 / M2

#### L3 · Entry.update 的差异比较与重挂 / volatile 决策

- **dsh 行为**：合并选项后：disabled 则 dispose fiber 并返回；已运行 fiber 时算 changed keys（config 用带 loose 标记的 deepEqual）；只有 changed 恰好是 [config] 且 fiber ACTIVE 且 ctx 原型未变且 equalExceptVolatile() 成立，才走 volatile-only（fiber.rawConfig = config 加 _commitVolatile()），否则发 loader/partial-dispose 再 _patchContext(pending)；_patchContext 先 setPrototypeOf(ctx, parent.ctx)，在 config 变化或 group 时先 fiber._checkImpl(name) 刷依赖再 await fiber.update(config, true)（P10），外层是 loader/patch-context waterfall；options 在多 await 之前就赋值，让同步 commit() 看到新值；init() 用 _initTask 去重，refresh() 只在没有 fiber 时补建。
- **来源**：`vendor/loader/src/config/entry.ts#Entry.update`、`vendor/loader/src/config/entry.ts#Entry._patchContext`、`vendor/loader/src/config/entry.ts#Entry.init`、`vendor/loader/src/config/entry.ts#Entry.refresh`、`vendor/loader/src/config/entry.ts#Entry.disabled`、`vendor/loader/src/config/diff.ts#equalExceptVolatile`、`vendor/README.md#P10`
- **测试**：scripts/cordis-config-access.spec.ts；scripts/loader-volatile-update.spec.ts「bypasses custom update hooks for volatile changes and retains them for mixed changes」「reloads real YAML and persists plain values independently of custom update hooks」
- **处置**：必须——「什么时候不重挂」是 dsh 最重要的配置行为；判定顺序错了就会变成无谓重挂或该重挂不重挂。
- **边界**：force 为真时即使没有 pending 也会重跑 _patchContext；disabled 判断沿 entry 父链向上走，且 group 自身恒 enabled。
- **基线 / 里程碑**：生命周期 / 配置热更新 / M2

#### L4 · entry 级 isolate / intercept 装载

- **dsh 行为**：isolate 插件（loader 自带）监听 loader/entry-init，把 entry 的 isolate / intercept 表做成原型链；loader/patch-context 里生成新 isolate 表：options.isolate[name] === true 走 LocalRealm（suffix #id），字符串走 GlobalRealm（suffix @label，只在 create 时新建），再算 implementation diff（用 delimiter symbol 判断实现是否还在原作用域），swap() 写入 Context.isolate 与 Context.intercept（后者来自 options.intercept），await next() 之后才搬运 reflect.store 里的实现并 notify()，最后清掉不再需要的 delimiter；loader/partial-dispose 回收没有其他 entry 引用的 GlobalRealm。
- **来源**：`vendor/loader/src/config/isolate.ts#isolate`、`vendor/loader/src/config/isolate.ts#Realm.access`、`vendor/loader/src/config/isolate.ts#LocalRealm`、`vendor/loader/src/config/isolate.ts#GlobalRealm`、`vendor/loader/src/config/isolate.ts#swap`、`vendor/README.md#P7`、`vendor/loader/src/config/isolate.ts#normalizeRecord`（M5 补：P19 在 loader 的归一入口）
- **测试**：无直接 it（缺口）；间接：packages/boot/app-boot/tests/config-reload.spec.ts「lets a booted composition share one isolate realm across a group of rows」
- **处置**：必须——profile 用 isolate / intercept 做 provider 与消费者的作用域绑定，属 M2 配置语义。
- **边界**：找不到 provider 只 logger.warn(expected service ... to be implemented)；搬运实现要求 delimiter 一致，否则留在原位。**entry 的 isolate / intercept 表键是服务名原样字符串**（M5 回填，P19）：上游 `loader/src/config/isolate.ts` 的 `normalizeRecord` 把表键里的点号静默归一成冒号——本仓库不移植；`a.b` 的表项不影响 `a:b`（反向断言落用例 L4-B1，T2 落）。
- **基线 / 里程碑**：配置热更新 / effect / M2

#### L5 · group 嵌套与子树

- **dsh 行为**：Group extends EntryGroup（static [EntryGroup.key] = true、static initial = []）；构造绑定父树，[Service.init] 先 yield 一个 this.stop() 的 disposer 再 update(this.config)，并在 internal/update 上按新配置重排 children；EntryGroup.update(config) 用 Promise.all 对 id 做 create / update / remove（失败只 log，同级继续）；EntryTree 构造时把自身回填到 entry.subtree、EntryGroup 回填 entry.subgroup；entry.disabled 对 group 恒 false，但父链上任何 entry disabled 都让子项不启动；Loader 的 internal/config 对 fiber.runtime.callback[EntryGroup.key] 跳过 interpolate()，让子 entry 各自解析自己的表达式。
- **来源**：`vendor/loader/src/config/group.ts#Group`、`vendor/loader/src/config/group.ts#EntryGroup`、`vendor/loader/src/config/group.ts#EntryGroup.update`、`vendor/loader/src/config/group.ts#EntryGroup.stop`、`vendor/loader/src/config/group.ts#EntryGroup.create`、`vendor/loader/src/config/entry.ts#Entry.disabled`、`vendor/loader/src/index.ts#Loader`
- **测试**：scripts/loader-volatile-update.spec.ts「updates volatile children through Group and Include custom updates and saves ordinary config」；packages/boot/app-boot/tests/config-reload.spec.ts「lets a later patch configure or disable a row an earlier patch inserted」
- **处置**：必须——group 是 profile 组织插件行的基本手段，子树生命周期要保留；dsh 的「树载体保留子表达式、子项自己解析」不移植（D9 不做表达式）。
- **边界**：group 自身恒 enabled（disabled 语义与普通 entry 不同）；树载体（Group / Include）的子行配置归子 entry 所有，内核不做插值（D9）。
- **基线 / 里程碑**：生命周期 / 配置热更新 / M2

#### L6 · Include 文件挂载、写回、冲突与持久化

- **dsh 行为**：Include extends EntryTree（static inject = [loader]、static [EntryGroup.key] = true）；构造按 ctx.baseUrl 解析 config.path 成 filename（限 .json / .yaml / .yml，Windows 盘符用 pathToFileURL）并 ensureInsertIds()；commit(change) 发 loader/config-update 到 record(journal, change, parent) 到标 dirtyWrite 到 _drain()；flush() 重试未完成写入，journal 非空时抛 persistenceError 或 config file ... has N unsaved change(s)，成功后清错；stop() 置 disposed、再试一次、finally 停子树；refresh() 标 dirtyRead 并返回 flush()；_read() 把缓存与磁盘对账（reconcile），冲突项从 journal 删掉并记 config conflict ... file wins；_write() 发现内容已变会回退成 dirtyRead 重来；写失败 restore() 把批合并回 journal。
- **来源**：`vendor/include/src/index.ts#Include`、`vendor/include/src/index.ts#Include.commit`、`vendor/include/src/index.ts#Include.flush`、`vendor/include/src/index.ts#Include.stop`、`vendor/include/src/index.ts#Include.refresh`、`vendor/include/src/index.ts#Include._read`、`vendor/include/src/index.ts#Include._write`、`vendor/include/src/index.ts#Include._drain`、`vendor/include/src/journal.ts#record`、`vendor/include/src/journal.ts#reconcile`、`vendor/include/src/journal.ts#applyJournal`、`vendor/README.md#P6`
- **测试**：scripts/cordis-include-journal.spec.ts 10 条（如「lets the file win a conflicting config edit and reports the conflict」「retains unsaved edits across a missing or invalid file and clears failure after recovery」「persists a row moved into the Include from another tree as a complete creation」）
- **处置**：必须——include 是「配置文件即数据」的那一层，持久化拒绝语义与冲突策略（文件赢）都是可观察契约。
- **边界**：文件赢的策略不能反；只读或缺失文件只 warn，改动留内存；_scheduleApply() 只保留最新 pending tree；Include 不再注册 ctx.hmr.watch()（P6）。
- **基线 / 里程碑**：生命周期 / 配置热更新 / M2

#### L7 · patch 应用与「边插边索引」

- **dsh 行为**：applyPatches(data, patches, warn) 先 structuredClone(data) 并 mount(data, FILE) 记 owner；按顺序处理每个 patch：insert 时目标不存在 warn，非 group warn，插入项立即 clone 并 mount（type=embedded，带 index 与 key=insert），所以同一列表后续 patch 能寻址它；非 insert 时缺 id warn、目标缺失 warn、name 不匹配 warn 并跳过；替换 group 的 config 先 unmount() 旧子项；写回前 ensureIds() 把生成的 id 写进 patch 本身并 routeJournal。
- **来源**：`vendor/include/src/patch.ts#applyPatches`、`vendor/include/src/patch.ts#PatchIndex`、`vendor/include/src/patch.ts#ensureIds`、`vendor/include/src/patch.ts#ensureInsertIds`、`vendor/include/src/patch.ts#routeJournal`、`vendor/include/src/patch.ts#PatchResult`、`vendor/include/src/index.ts#applyEntryPatches`、`vendor/README.md#P5`
- **测试**：scripts/cordis-entry-commit.spec.ts「detaches file entries even with no patches」「clones inserted groups and lets later patches address their descendants」；packages/boot/app-boot/tests/config-reload.spec.ts「re-applies entry patches and inserted entries on every re-read (parity with initial load)」「lets a later patch configure or disable a row an earlier patch inserted」
- **处置**：必须——profile 分层全靠 patch 叠加；「insert 立刻可寻址」与「顺序覆盖」是可观察契约。
- **边界**：顺序敏感（同 id 后来覆盖先来）；被替换掉的 group 子项不再能被后续 patch 命中；patch 不跨 include 边界。
- **基线 / 里程碑**：配置热更新 / M2

#### L8 · YAML 方言与源码位置

- **dsh 行为**：JsExpr 是自定义 scalar tag（tag:yaml.org,2002:js，resolve 成 {__jsExpr: source}），yamlOptions = { schema: core, customTags: [JsExpr] }；parseEntryYaml() 抛第一个 error / warning / 未解析 alias（U2：unresolvedAliases() 报 Unresolved alias 或 Alias must follow its anchor 并定位行列），空文档返回 undefined；stringifyEntryYaml() 固定 singleQuote 加 aliasDuplicateObjects:false 加 lineWidth（默认 80），不支持输出 alias；entryYamlErrorPosition() 给一基行列；Include.dump() 写自己的文件时保留 alias 输出（与 stringify 不同）。
- **来源**：`vendor/include/src/index.ts#JsExpr`、`vendor/include/src/index.ts#yamlOptions`、`vendor/include/src/index.ts#parseEntryYaml`、`vendor/include/src/index.ts#stringifyEntryYaml`、`vendor/include/src/index.ts#entryYamlErrorPosition`、`vendor/include/src/index.ts#unresolvedAliases`、`vendor/include/src/index.ts#Include.dump`、`vendor/README.md#U2`
- **测试**：scripts/cordis-entry-yaml.spec.ts 6 条；scripts/cordis-loader-rc9.spec.ts「parses YAML 1.2 core scalars and locates syntax errors」「locates an unresolved alias as a parse error」
- **处置**：可改形态——换成 YAML 1.2 core 加等价的自定义标签；!!js 仍认这个 tag，但只用来报错（带文件与行列，让用户先改写配置），不求值（D9）。
- **边界**：未知 tag 在 parser 里只是 warning（这里当致命错误）；!!js 是认识的 tag 但拒绝求值（D9），两条都要带文件与行列；Include.dump() 与 stringifyEntryYaml() 的 alias 策略不同，两条回写路径要各自对齐。本仓库实现注记（YAML 解析器）：两条策略由同一个 serializer 骨架加一个 alias 开关给出（`crates/cordis-loader/src/emit.rs`）；写回字符串一律单引号（dsh 只在必要时加引号），写回字节不与 dsh 逐字节对齐、读回语义一致；位置口径对齐 dsh 的 `seek`（标量取自己的起点、非标量取「持有它的位置」；别名只在循环头解析——路径停在别名上取持有它的位置、穿过去才落到锚点定义，且是惰性改写不复制子树），规则正文只在设计 §8.7 的「位置口径」条、此处不重抄；键位与值位走同一份 tag 校验、键上的锚点登记的是 core 解出来的值；别名作键只支持显式键写法（隐式 `*a: v` 被 yaml-rust2 的 scanner 拦下，与上游有方言差异，用例钉在 `tests/yaml.rs`）。
- **基线 / 里程碑**：— / M2

#### L9 · 配置表达式求值与求值位置（!!js）

- **dsh 行为**：interpolate(ctx, value) 递归替换表达式节点（对象与数组都递归），evaluate(ctx, expr) 是 new Function(ctx, expr, with (ctx) { return eval(expr) })；求值发生在 internal/config waterfall 里、schema 校验之前（Loader 先 prepend 一个 traceValidation 监听，再注册插值监听）；允许写表达式的位置只有 entry 的 config 与 disabled（validateOptions 的 only disabled takes an expression），_resolveDisabled() 在每次 mount 决策上对 loader ctx 求值；Group / Include 这类树载体保留子表达式，交给子 entry 自己解析（注入之后）；依赖替换后 _patchContext 会重新 update，从而表达式重新求值。
- **来源**：`vendor/loader/src/config/utils.ts#interpolate`、`vendor/loader/src/config/utils.ts#evaluate`、`vendor/loader/src/config/utils.ts#isJsExpr`、`vendor/loader/src/config/entry.ts#Entry._resolveDisabled`、`vendor/loader/src/config/entry.ts#Entry.evaluate`、`vendor/loader/src/index.ts#Loader`
- **测试**：scripts/loader-volatile-update.spec.ts「remounts when changed expressions resolve to ordinary values different from the live config」「remounts when an ordinary parent expression removes a live reference path」；scripts/cordis-entry-yaml.spec.ts「reads and writes !!js scalars as expression nodes」（D9 之后这些用例不移植）
- **处置**：不要——不做（D9，2026-12-17 人签认）：内核不实现 !!js，也不实现受限表达式；不提供转换器，dsh profile 接受重写。环境值改走 Host 服务 / Port，服务值走 inject 与 intercept，条件装载走 profile 组合，用户开关用静态 disabled。
- **边界**：内核只在 load 侧拒绝 !!js 节点（见 L8），不求值；disabled 回归布尔；同一个 base 喂多形态改由每形态一份 patch 表达，代价是配置行变多（docs/roadmap.md 风险表）。
- **基线 / 里程碑**：— / —

#### L10 · 模块解析与项目 scope

- **dsh 行为**：createResolve(baseUrl) 先 resolveScope()（findScope() 向上找最近的 package.json，最终路径 path.resolve() 归一 —— P13）命中模块级 cache；_createResolve() 在解析锚点写 .cordis/resolve.mjs（export default (specifier) => import.meta.resolve(specifier)）与 .cordis/.gitignore，内容相同跳过、临时文件加 rename、对 EACCES / EPERM / EBUSY 重试 10 次，写失败返 undefined 并删缓存项以便重试；EntryTree.import(name) 优先级：cordis: 前缀到 loader.builtins[name.slice(7)]（内置 cordis:include / cordis:group）到 Windows 盘符到 loader.internal 到相对路径（new URL(name, ctx.baseUrl)）到解析器；只有 ERR_MODULE_NOT_FOUND 且 importer 匹配才包成 ModuleNotFoundError（带 name 位置）。
- **来源**：`vendor/loader/src/resolve.ts#createResolve`、`vendor/loader/src/resolve.ts#_createResolve`、`vendor/loader/src/resolve.ts#resolveScope`、`vendor/loader/src/resolve.ts#findScope`、`vendor/loader/src/config/tree.ts#EntryTree.import`、`vendor/loader/src/config/tree.ts#ModuleNotFoundError`、`vendor/loader/src/internal.ts#ModuleLoader.fromInternal`、`vendor/README.md#P13`
- **测试**：scripts/cordis-loader-resolve.spec.ts 5 条
- **处置**：可改形态——Node 解析器加生成 helper 文件换成 Rust 的 PluginResolver（静态注册加可选动态后端）；保留「按项目 scope 缓存解析、找不到报在 name 位置」。
- **边界**：cordis: 内置名是数据契约（profile 里就写 cordis:include）；loader.internal 依赖 --expose-internals，见 §7。**差异注记（2026-12-18）**：Rust 实现的 `Builtins` 键是完整 specifier（`cordis:group` / `cordis:include`），不是 `name[7..]` 的 suffix（以 `docs/embedding-contract.md` API-22 为准；理由：内置名是数据契约，profile 里就写完整名字）；相对路径只做词法归一，不钳制越出项目根的路径（包含性检查归宿主解析器）。
- **基线 / 里程碑**：— / M2（静态）/ M4（动态，已落：`WasmResolver` + `WasmPluginFactory`）

#### L11 · Loader 事件与自 dispose 判定

- **dsh 行为**：声明 6 个事件：exit、loader/config-update、loader/entry-init、loader/partial-dispose(entry, legacy, active)、loader/volatile-update(paths)（emit，只投给所属 fiber）、loader/patch-context(entry, next)（waterfall）；Loader 构造注册 5 组监听：internal/config 两段（traceValidation 前置加 interpolate）、internal/commit（回写 options.config 并 commit）、internal/update（只对 entry 根 fiber 打 reload 日志）、internal/plugin（设 fiber.entry、Inject.resolve 合并 entry 的 inject，再做 8 分支自 dispose 判定：只有「fiber 新建 / 不被 loader 跟踪 / 子插件 / 插件删除 / 树销毁 / 父正在 UNLOADING / 已被 remove 反注册 / entry 已 disabled」全不命中，才把 options.disabled 写回并 commit）；Loader[Service.check] 支持 inject: {loader: {await: true}} 让依赖方等所有 task；locate(fiber) 找所属 entry id；unwrapExports() 归一 ESM / CJS / default 导出。
- **来源**：`vendor/loader/src/index.ts#Loader`、`vendor/loader/src/index.ts#Loader[Service.check]`、`vendor/loader/src/index.ts#Loader.locate`、`vendor/loader/src/index.ts#Loader.unwrapExports`、`vendor/loader/src/index.ts#Loader.showLog`
- **测试**：scripts/cordis-entry-commit.spec.ts「reports explicit Fiber saves and self-disposal but ignores child disposal」「keeps adopted entries and does not report file-driven removal or owner teardown」
- **处置**：必须——8 分支判定决定「用户手动 dispose 一个插件」会不会被写成 disabled——是数据写入行为，不是内部细节。
- **边界**：判定顺序本身是可观察行为；Loader.commit() 是空实现（根树只在内存）。
- **基线 / 里程碑**：生命周期 / 配置热更新 / M2

#### L12 · commit 回写与 schema simplify

- **dsh 行为**：Loader 的 internal/commit 监听用 schema 的 simplify（unparse.call(schema, config)，P8 修了 this 绑定）把运行时 config 反序列化成可写文件的形状，写进 entry.options.config，再 entry.parent.tree.commit({id, group, options, legacy})；internal/update 只在 entry 根 fiber 上打 reload 日志（showLog）；entry.options 在 update 之前就赋值，保证同步 commit 看到新值。
- **来源**：`vendor/loader/src/index.ts#Loader`、`vendor/loader/src/index.ts#Loader.showLog`、`vendor/README.md#P8`
- **测试**：scripts/cordis-entry-commit.spec.ts「reports explicit Fiber saves and self-disposal but ignores child disposal」；scripts/loader-volatile-update.spec.ts「reloads real YAML and persists plain values independently of custom update hooks」
- **处置**：必须——回写路径决定「改配置后文件里留下什么」，也决定 volatile 引用的回写形状（P8 的 reference-aware simplification）。
- **边界**：回写值来自运行时 config 的反序列化，不是原始 inputs；volatile 引用要落成普通值。
- **基线 / 里程碑**：配置热更新 / M2

#### L13 · --dump-config 组合等价物

- **dsh 行为**：P5 把 include 的 applyPatches 以 applyEntryPatches（带 PatchResult）导出，dsh 的 --dump-config 用同一套算法组合 patch，与真正 mount 走同一条路径；dsh 的 dump 原样输出 !!js 节点并附 # == 来源注释（不承诺跨版本字节稳定）；Rust 侧不做表达式，dump 输出静态组合，遇到 !!js 节点按 L8 报错。
- **来源**：`vendor/include/src/index.ts#applyEntryPatches`、`vendor/include/src/index.ts#PatchResult`、`vendor/README.md#P5`、`packages/boot/app-boot/README.md`
- **测试**：scripts/cordis-entry-commit.spec.ts；scripts/cordis-entry-yaml.spec.ts；packages/boot/app-boot/tests/config-reload.spec.ts
- **处置**：必须——「不启动树就能看到生效配置」靠的是与 mount 共用同一套 patch 算法，两份实现必然漂移。
- **边界**：输出不承诺字节稳定，但必须与 mount 结果一致。
- **基线 / 里程碑**：— / M3（已落）

### C. 核心插件：timer / hmr / logger-console

#### T1 · timer：timeout 与 interval

- **dsh 行为**：TimerService 构造时 ctx.mixin(timer, [timeout, interval, throttle, debounce, setTimeout, setInterval])（方法挂 ctx，服务体是 ctx.timer）；timeout(cb, delay) 返回 disposer、timeout(delay) 返回 Promise（owner 释放时 reject Context has been disposed）；interval(cb, delay) 返回 disposer、interval(delay) 返回 AsyncIterableIterator：pending 读排队、每 tick 完成一个、没有等待者的 tick 丢弃，return() / throw() / owner 释放 settle 所有 pending 读；setTimeout / setInterval 是 @deprecated 别名。
- **来源**：`vendor/timer/src/index.ts#TimerService`、`vendor/timer/src/index.ts#TimerService.timeout`、`vendor/timer/src/index.ts#TimerService.interval`、`vendor/timer/src/index.ts#TimerService.setTimeout`
- **测试**：scripts/cordis-timer.spec.ts「completes concurrent interval reads in order, one per tick」「settles all pending interval reads on %s」（return / throw / dispose）
- **处置**：可改形态——tokio time 加 LocalSet；同步回调换成 Future / 取消句柄，但「释放即 settle、tick 不补发」要保留。
- **边界**：没有 pending 读的 tick 不补发；timer 都在 ctx.effect 里注册，owner 释放后计数归零。
- **基线 / 里程碑**：effect / M3（已落）

#### T2 · timer：debounce / throttle 与释放后惰性

- **dsh 行为**：_schedule(label, trigger) 维护 isDisposed 与 effect 清理，返回的 wrapper 开头检查 isDisposed 即返回（释放后调用静默 no-op，不抛错）；throttle(cb, delay, noTrailing?) 用 lastCall 算 remaining，noTrailing 丢弃延迟调用；debounce(cb, delay) 每次 clearTimeout 再重排；返回 Scheduled<F>（带 dispose()），不转发 callback 返回值。
- **来源**：`vendor/timer/src/index.ts#TimerService._schedule`、`vendor/timer/src/index.ts#TimerService.throttle`、`vendor/timer/src/index.ts#TimerService.debounce`、`vendor/timer/src/index.ts#Scheduled`
- **测试**：scripts/cordis-timer.spec.ts「stops throttle calls and trailing work after disposal (noTrailing=%s)」「cancels debounce work and makes both wrappers inert after owner disposal」
- **处置**：必须——「释放后静默」是契约（调用方无法靠异常得知失效），也是 effect 归属的直接体现。
- **边界**：isDisposed 独立于 clearTimeout；包装函数不转发返回值。
- **基线 / 里程碑**：effect / M3（已落）

#### H1 · HMR：文件监听、debounce 与就绪语义

- **dsh 行为**：Hmr extends Service，依赖 loader 与 timer，构造校验 ctx.loader.internal（缺失时提示 --expose-internals is required for HMR service）；[Service.init] 用 chokidar 的 watch(root, {cwd: realpath(base), ignored: picomatch, ignoreInitial: true})（P4：就绪前先挂监听），change 事件进 ctx.debounce(partialReload, debounce 默认 100)；ready 之前 error reject、之后只 warn；只有 partialReload 成功才清 stashed；服务释放先 watcher.close()；Hmr.Config 默认 root 为 [.], debounce 100，ignored 含 **/node_modules 等。
- **来源**：`vendor/hmr/src/index.ts#Hmr`、`vendor/hmr/src/index.ts#Hmr.Config`、`vendor/hmr/src/index.ts#Hmr.constructor`、`vendor/README.md#P4`
- **测试**：scripts/cordis-vendor-hmr-include.spec.ts「logs a rejected Include refresh instead of leaving it unhandled」；packages/boot/hmr/tests/watch-config.spec.ts「collapses filesystem aliases before registering an exact watch」
- **处置**：可改形态——notify / watcher crate；debounce 复用 timer 插件；ignoreInitial 等价语义要保留（启动读盘不得触发二次刷新）。
- **边界**：配置文件的精确监听在 dsh 侧（packages/boot/hmr/src/watch-config.ts）而不是 vendor hmr，见 §7。
- **基线 / 里程碑**：effect / 配置热更新 / M3（已落）

#### H2 · HMR：模块分类与受影响 entry 重载

- **dsh 行为**：analyzeChanges() 以 stashed 与 externals 为种子，沿 getLinked(url)（Node module job 的 linked 图）求闭包，得 accepted / declined，跳过 node: 与 /node_modules/；partialReload() 以 Loader entry 为原子重载单元：registry.delete(plugin) 到 registry.plugin(impl, rawConfig) 到回写 fiber.entry；命中 externals 时 loader.exit() 让宿主重启；收尾 ctx.emit(hmr/reload, reloads)，事件契约是 hmr/change(url) 与 hmr/reload(Map<Plugin, Reload>)。
- **来源**：`vendor/hmr/src/index.ts#Hmr`、`vendor/hmr/src/index.ts#Hmr.analyzeChanges`、`vendor/hmr/src/index.ts#Hmr.partialReload`、`vendor/hmr/src/index.ts#Hmr.getLinked`、`vendor/hmr/src/index.ts#Hmr._resolve`、`vendor/hmr/src/index.ts#Reload`
- **测试**：packages/boot/hmr/tests/modules.spec.ts（如「replaces a plugin when a linked dependency changes, excluding framework modules」「classifies dependency cycles and excludes builtins and unchanged leaf modules」）
- **处置**：可改形态——「模块缓存加 linked job 图」换成「plan diff 到受影响 fiber 重载」；Tier 1 原生插件不热更，M3 只做配置与动态产物。
- **边界**：框架模块不算变更；disposed 子实例交给替换它的父处理；不在 loader 下的插件不重载（dsh 判 unmanaged-plugin）。
- **基线 / 里程碑**：生命周期 / M3（已落）

#### H3 · HMR：失败回滚与构建错误展示

- **dsh 行为**：partialReload() 开头 rollback = this.evict(this.accepted) 备份并清 ESM loadCache / CJS require.cache；import 失败走 handleError() 加 rollback 返回；激活失败走 rollback、按 attempts 逐个 registry.delete 新 plugin 再装回旧 plugin 并重抛；handleError() 用 isBuildFailure()（esbuild BuildFailure：errors 每项有字符串 text）识别构建错误，有 location 时用 @babel/code-frame 打码框，否则只 warn。
- **来源**：`vendor/hmr/src/error.ts#handleError`、`vendor/hmr/src/error.ts#isBuildFailure`、`vendor/hmr/src/index.ts#Hmr.partialReload`、`packages/boot/hmr/src/index.ts#evict`
- **测试**：packages/boot/hmr/tests/modules.spec.ts「restores cached modules and keeps the old plugin when replacement import fails」「rejects failed replacement activation and restores the prior plugin」「reports the original replacement failure when restoring the old plugin also fails」
- **处置**：可改形态——回滚 = 保留旧 artifact 与旧 fiber；码框是可选的诊断渲染；esbuild 类型不再出现在 Rust 侧。
- **边界**：回滚里的二次失败只 warn、不覆盖原始错误；vendor 版只还原模块缓存，把旧插件装回去是 dsh 侧补的。
- **基线 / 里程碑**：生命周期 / M3（已落）

#### O1 · logger-console 的 ConsoleExporter

- **dsh 行为**：ConsoleExporter（schemastery Config：colors / maxLength / levels / showDiff / showTime / label{width,margin,align}）构造时 ctx.logger.exporter(this)；render() 拼 [I] 前缀、着色时间、Logger.code 与 Logger.color 的名字标签（label.align 为 right 走 padStart）、Logger.format() 结果与续行缩进，showDiff 追加与上一条的间隔；Node 入口把 formatters 的 o/O 换成 util.inspect，并用 supportsColor.stdout 定 colors；浏览器入口整体覆盖 export()，直接透传 args、不走 render()，所以那些配置项在浏览器下全部失效。
- **来源**：`vendor/logger-console/src/shared.ts#ConsoleExporter`、`vendor/logger-console/src/shared.ts#ConsoleExporter.render`、`vendor/logger-console/src/index.ts#ConsoleExporter`、`vendor/logger-console/src/browser.ts#ConsoleExporter`
- **测试**：无专门 spec（缺口，见 §7）
- **处置**：可改形态——一个 console exporter 加结构化字段；「浏览器降级」在 Rust 侧不是运行时分支，而是外壳的呈现选择（Host Ports）。
- **边界**：浏览器差异是构建期双入口（B4），代码里没有运行时探测；message.type 必须是四级之一（用 type[0] 当前缀）。
- **基线 / 里程碑**：effect / M3（已落）

### D. 平台与打包（Node / npm / 构建）

#### X1 · Node 模块缓存身份（P9）

- **dsh 行为**：Entry.moduleNamespace 保留 entry 的原始 import 结果（在导出归一之前），HMR 用它匹配 Node 缓存的模块命名空间并在成功重载后更新；EntryTree.import() 的参数与返回值不变。
- **来源**：`vendor/loader/src/config/entry.ts#Entry.moduleNamespace`、`vendor/loader/src/config/tree.ts#EntryTree.import`、`vendor/README.md#P9`
- **测试**：packages/boot/hmr/tests/modules.spec.ts「keeps a node_modules entry cached when it shares a runtime with a replaced source entry」
- **处置**：不适用——这是 Node 模块缓存的身份；Rust 侧动态产物用 artifact digest 表达，Tier 1 静态插件没有热替换。
- **边界**：—
- **基线 / 里程碑**：— / —

#### X2 · Web 外壳的内建模块默认导入（P12）

- **dsh 行为**：loader/src/resolve.ts 与 loader/src/config/tree.ts 对 Node 内建模块使用默认导入，便于 Web 外壳做浏览器外部化（外壳自带模块加载器）。
- **来源**：`vendor/loader/src/resolve.ts`、`vendor/loader/src/config/tree.ts#EntryTree.import`、`vendor/README.md#P12`
- **测试**：无（P12 未列覆盖用例）
- **处置**：不适用——构建形态问题；Rust 侧没有「浏览器打包外部化」这件事。
- **边界**：—
- **基线 / 里程碑**：— / —

#### X3 · 构建与发布形态（B1–B7）

- **dsh 行为**：包 manifest 重新生成（scoped 名、发布版本、exports / files、workspace 引用）、tsconfig 重生成、TS 相对 specifier 显式 .ts、tsdown 配置（双 ESM+CJS、node/browser 双入口、loader 单入口）、Node 原生 TS 兼容（擦除 import、conditional exports）、cordis 发布 src、@deepseek-ai rescope（pnpm run rescope-vendor --apply）；都是每次同步机械重放，DSH-owned。
- **来源**：`vendor/README.md#B1`、`vendor/README.md#B2`、`vendor/README.md#B3`、`vendor/README.md#B4`、`vendor/README.md#B5`、`vendor/README.md#B6`、`vendor/README.md#B7`
- **测试**：无
- **处置**：不适用——全是 npm / TS 打包与命名；Rust 侧 crate 命名与发布走 cargo，不复刻。
- **边界**：B7 的原则是「只改名字不改运行时标识」，Rust 侧没有对应物。
- **基线 / 里程碑**：— / —

#### X4 · 插件显示元数据（B8）

- **dsh 行为**：timer/locale/{en,zh}.json 提供插件在 Settings 插件清单里的中英标题与描述，timer/package.json 导出并发布这两个 locale 资源。
- **来源**：`vendor/timer/locale/en.json`、`vendor/timer/locale/zh.json`、`vendor/README.md#B8`
- **测试**：无
- **处置**：可改形态——做成插件 manifest 的 title / description（带 i18n 字段），随插件分发链路（M5，2026-12-23 升为目标，D19）的 manifest 规范一起定；内核不感知文案。
- **边界**：—
- **基线 / 里程碑**：— / M5（2026-12-23，D19）

#### X5 · HTTP / fetch-file 的本地补丁（P14–P18）

- **dsh 行为**：P14 multipart FormData 重建（undici 自己的类）；P15 用 AbortSignal.any 合并 caller signal；P16 WebSocket headers 传 entry 对象；P17 http 源码 pin 到 rc.13 并保留旧 README；P18 fetch-file 在 signal 上 abort fileTypeFromStream 嗅探。五条都属 http/ 与 fetch-file/，不在本次七个包范围内。
- **来源**：`vendor/README.md#P14`、`vendor/README.md#P15`、`vendor/README.md#P16`、`vendor/README.md#P17`、`vendor/README.md#P18`
- **测试**：scripts/vendor-http.spec.ts；vendor/fetch-file/tests/node.spec.ts
- **处置**：不适用——不在本次范围（七个包之外的 HTTP 与文件抓取插件），需要时另行登记；「multipart 类归属」「signal 合并」是 undici / Node 实现细节。
- **边界**：—
- **基线 / 里程碑**：— / —

#### X6 · HMR 的 YAML locale 导入移除（P1）

- **dsh 行为**：删掉 ./locales/en-US.yml 与 zh-CN.yml 导入、Config.i18n({...}) 与 src/locales/，因为不 vendor @cordisjs/unyaml；只影响配置描述文案。
- **来源**：`vendor/README.md#P1`、`vendor/hmr/src/index.ts#Hmr.Config`
- **测试**：无
- **处置**：不适用——「YAML 作为运行时模块加载钩子」这件事在 Rust 侧不存在；配置描述文案另由 X4 的 manifest 承载。
- **边界**：—
- **基线 / 里程碑**：— / —

## 4. 行为基线（可筛集合）

这三组就是 `docs/test-baseline.md` 的取数范围：

- **生命周期**（16 条）：K2、K3、K4、K5、K6、K7、K8、K9、K10、L2、L3、L5、L6、L11、H2、H3
- **effect**（13 条）：K2、K3、K4、K5、K6、K8、K11、K13、L4、T1、T2、H1、O1
- **配置热更新**（11 条）：K9、K10、K11、L3、L4、L5、L6、L7、L11、L12、H1

取数说明：
- 一条可以同时命中两组（如 K11 同时是 effect 与配置热更新），所以三组相加大于条目数。
- 基线用例的**移植**清单（逐条 it 到 Rust 测试）在 `docs/test-baseline.md`；本页不重复用例正文，只给集合与来源。
- 缺口（§7）里的三处没有可移植的 dsh 用例，要在基线测试里新写：Logger 服务（K13）、logger-console（O1）、entry 级 isolate / intercept（L4）。

## 5. 本地修改日志（33 条）逐条处置

口径说明（重要）：issue #1 正文、[roadmap.md](roadmap.md) §2、[README.md](../README.md) 规划表、[technical-design.md](technical-design.md) §1/§3/§4.2/§8 都写「22 条本地补丁」，但上游 `vendor/README.md` 的 Local modifications 当前是 **33** 条：构建 B1–B8（8 条）、上游合入 U1–U6（6 条）、本地补丁 P1–P19（19 条）。“22”既不是 33 也不是 19，对不上当前上游任何一组；本页以 33 条为准。其中与七个包有关的是 B1–B8、U1–U6、P1–P13、P19（**28** 条 = 8 + 6 + 13 + 1；P19 的改动落 cordis 五个源文件 + loader 的 `config/isolate.ts`，见 §5.1），P14–P18 共 5 条属 `http/` 与 `fetch-file/`（七个包之外，见 §5.1）。

「22 条」不是凭空来的：同路径上一版账本（提交 b1876dc）记的基线是 cordis 4.0.0-rc.7 @ 56b3d4f、loader 1.0.0-rc.5，那一代 README 按 1–22 编号列补丁，wiki 页里的 #6 / #15 / #22 就是这套老编号，按内容能对上现在的 P2 / P7 / P8（#8 include 持久化、#11 patch 索引、#18 disabled 表达式、#20 fiber 身份、#21 logger 释放同理）。当前上游改了编号体系，引用时以 B / U / P 编号为准。

| 条目 | 内容（上游 README 摘要） | 处置 | 落到能力条目 |
| --- | --- | --- | --- |
| B1 | 全部 package.json 重新生成（scoped 名、发布版本、exports / files、workspace 引用、精确 file 列表） | 不适用 | X3 |
| B2 | 全部 tsconfig.json 重新生成（继承根 tsconfig、emit 到 lib/types、项目引用） | 不适用 | X3 |
| B3 | TS 源内部 specifier 改成显式 .ts；type-only 用 import type | 不适用 | X3 |
| B4 | schemastery / logger-console / fetch-file / loader 的 tsdown 配置（双 ESM+CJS、node/browser 双入口、loader 单入口） | 不适用 | X3（浏览器双入口见 O1） |
| B5 | vendored TS 的 Node 原生兼容（擦除 import 显式标注、conditional exports） | 不适用 | X3 |
| B6 | cordis/package.json 增发 src（exports 里有 ./src/*） | 不适用 | X3 |
| B7 | @deepseek-ai rescope（manifest 名、内部依赖、模块 specifier；不动运行时标识） | 不适用 | X3 |
| B8 | timer/locale/{en,zh}.json 显示元数据加 package 导出 | 可改形态 | X4 |
| U1 | loader/src/config/tree.ts 跨树移动（cordiverse/cordis#271） | 必须 | L2 |
| U2 | include/src/index.ts 未解析 alias 报 BAD_ALIAS 并带位置（cordiverse/cordis#354） | 必须 | L8 |
| U3 | cordis/src/reflect.ts 延迟构造 access 错误堆栈（cordiverse/cordis#280） | 不适用 | K14 |
| U4 | cordis/src/events.ts 派发快照跳过已移除监听加 emit 聚合错误（cordiverse/cordis#242 / cordiverse/cordis#396） | 必须 | K8、K9 |
| U5 | cordis/src/utils.ts 的 createTraceable 把关联名组合键改成 associate 与属性名用冒号拼接再归一；Inject.resolve / ReflectService / Service / Context.isolate / intercept 按冒号解析关联名（cordiverse/cordis#383） | 不适用 | K2、K15 |
| U6 | cordis/src/events.ts 的 on / once 只收 EventOptions，去掉 boolean 简写（cordiverse/cordis#460） | 不适用 | K8、K9 |
| P1 | hmr 移除 locales YAML 导入与 Config.i18n（不 vendor unyaml） | 不适用 | X6 |
| P2 | cordis/src/fiber.ts 生命周期加固（effect owner 先注册、UNLOADING 拒注册、子 fiber 注册与失败隔离） | 必须 | K5、K6 |
| P3 | JSDoc enrichment（公开 API 注释 → 网站参考生成，缺注释 hard-fail） | 可改形态 | K16 |
| P4 | hmr watcher 就绪与 native 路径（realpath、先挂监听、ignoreInitial、双拼写比对、include 刷新拒绝记日志） | 可改形态 | H1、L6 |
| P5 | include 导出 applyEntryPatches / parseEntryYaml / stringifyEntryYaml / entryYamlErrorPosition | 必须 | L7、L8、L13 |
| P6 | include 持久化结果（flush / stop 拒绝语义、冲突文件赢、不再注册 ctx.hmr.watch） | 必须 | L6 |
| P7 | 配置访问跨 Core / Loader / Include / HMR（rawConfig、resolveConfig、effectiveConfig、internal/config、树载体不插值） | 必须 | K10、L3、L4 |
| P8 | volatile 跨 cosmokit / schemastery / cordis / loader（equalExceptVolatile、_commitVolatile、simplify 绑定） | 必须 | K11、L3、L12 |
| P9 | loader/src/config/entry.ts 模块身份 moduleNamespace（HMR 匹配 Node 缓存） | 不适用 | X1 |
| P10 | loader 生命周期适配（合并更新前先刷依赖、disabled 更新等 dispose、失败 fiber 需显式 update） | 必须 | L3、K3 |
| P11 | loader/src/config/utils.ts 允许含 : 的显式 id | 必须 | L1 |
| P12 | loader/src/resolve.ts 与 tree.ts 对 Node 内建用默认导入（Web 外壳外部化） | 不适用 | X2 |
| P13 | loader/src/resolve.ts 包作用域缓存键先 path.resolve 归一 | 可改形态 | L10 |
| P14 | http/src/index.ts multipart FormData 重建为 undici 类 | 不适用 | X5 |
| P15 | http 用 AbortSignal.any 合并 caller signal 与超时 signal | 不适用 | X5 |
| P16 | http ws() 传 headers entry 对象而非外部 Headers 实例 | 不适用 | X5 |
| P17 | http/ 源码 pin 到 rc.13 并保留旧 README | 不适用 | X5 |
| P18 | fetch-file 在 init.signal 上 abort fileTypeFromStream 嗅探 | 不适用 | X5 |
| P19 | cordis/src/utils.ts 新增 normalizeServiceName，Core 五处（registry / reflect / service / context / createTraceable）与 loader/src/config/isolate.ts 的 normalizeRecord 把服务名里的点号静默归一成冒号（不保留兼容层：本仓库不移植） | 不要 | K2、K1、K12、L4 |

按处置分布：必须 10 · 可改形态 4 · 不适用 18 · 不要 1（合计 33）。

**三条新增的依据（M5，2026-12-25；d87fa15 → e018ed8 只新增这三条，里程碑都是「—」——不适用 / 不要，不进里程碑）**：

- **U5「不适用」**：上游 cordiverse/cordis#383 把关联服务名的分隔符从 `.` 改成 `:`，但 Rust 没有 JS 的 `associate` / tracker 机制（「不要 Proxy / this」已在 K15 判），服务名是整串字符串、没有父子关联解析；冒号只作命名约定（M5 契约 §1 第 7 条，T2 落），内核不解析、不拼接、不继承关联名。落 K2、K15。
- **U6「不适用」（形态本来就不同）**：Rust 的监听入口只有 `on` / `once` / `on_with`（`HookOptions`：`prepend` / `global`），从来没有 boolean 第三参；上游 U6 之后与 Rust 现状同形，行为由既有用例 `prepend_puts_a_hook_in_front_of_its_event`、`s_evt_04_once_runs_exactly_once` 覆盖。落 K8、K9。
- **P19「不要」（有意不复刻）**：这是 JS 侧「点号 → 冒号」的静默归一兼容垫片；已定**不保留兼容层**——`a.b` 与 `a:b` 是两个服务，不归一、不校验、旧写法不会解析到只提供 `a:b` 的提供方（口径落 M5 契约 §1 第 7 条、反向断言落 K2-B1 / L4-B1、迁移落 M5 的迁移说明，均在 T2 落盘）。落 K2、K1、K12、L4。

三条都不是从既有条目里拆出来的：§2 仍 41 条（不新开、不重开）。

### 5.1 增量对账：d87fa15 → e018ed8，七个包 14 个文件（+82 / −50）

复跑：`git diff --stat d87fa15 e018ed8 -- vendor/cordis vendor/loader vendor/include vendor/group vendor/timer vendor/hmr vendor/logger-console`。

| 文件 | diff | 改了什么 | 归属 |
| --- | --- | --- | --- |
| `vendor/cordis/src/context.ts` | +3 / −1 | `Context.isolate` / `Context.intercept` 入口接 `normalizeServiceName` | P19 |
| `vendor/cordis/src/events.ts` | +8 / −12 | `on` / `once` 只收 `EventOptions`，去掉 boolean 简写；`on` 默认空选项 | U6 |
| `vendor/cordis/src/reflect.ts` | +20 / −12 | `ReflectService` 的 get / set / has / locate / `_getImpl` / provide / notify / accessor 入口归一服务名 | P19 |
| `vendor/cordis/src/registry.ts` | +4 / −4 | `Inject.resolve` 归一服务名 | P19 |
| `vendor/cordis/src/service.ts` | +2 / −1 | `Service` 构造归一服务名 | P19 |
| `vendor/cordis/src/utils.ts` | +21 / −6 | `createTraceable` 的组合键改成 associate 与属性名用冒号拼接再归一（U5 + P19）；新增 `normalizeServiceName` | U5 + P19 |
| `vendor/loader/src/config/isolate.ts` | +17 / −7 | 新增 `normalizeRecord`，entry 的 `isolate` / `intercept` 键归一（access / 表生成 / swap / partial-dispose 4 处，6 个调用点） | P19 |
| `vendor/cordis/package.json` | 1 行 | 4.2.1 → 4.2.2-alpha.3 | 版本号 |
| `vendor/loader/package.json` | 1 行 | 1.2.1 → 1.2.2-alpha.3 | 版本号 |
| `vendor/include/package.json` | 1 行 | 1.2.1 → 1.2.2-alpha.3 | 版本号 |
| `vendor/group/package.json` | 1 行 | 1.2.1 → 1.2.2-alpha.3 | 版本号 |
| `vendor/timer/package.json` | 1 行 | 1.3.1 → 1.3.2-alpha.3 | 版本号 |
| `vendor/hmr/package.json` | 1 行 | 1.2.1 → 1.2.2-alpha.3 | 版本号 |
| `vendor/logger-console/package.json` | 1 行 | 1.2.1 → 1.2.2-alpha.3 | 版本号 |

14 行 = 七个包的全部改动文件（6 个 cordis/src + 1 个 loader isolate + 7 个 package.json），逐条归属到 U5 / U6 / P19 / 版本号，**14 / 14**。

**范围外（不进账本）**：本次全量 diff 5088 个文件里，`vendor/` 下共 26 个——上表 14 个之外另 12 个是 `vendor/README.md`（上游补丁日志正文，U5 / U6 / P19 的出处）与 11 个**七个包之外**的 `package.json`（schemastery / cosmokit / element / fetch-file / http 各 1 份 + `im/` 的 6 份子包），只改 dsh fork 版本号；`vendor/` 以外还有 **5062** 个文件属 dsh 产品层——**产品层，不进范围**（[roadmap.md](roadmap.md) §8），不进账本，也不新开条目。

## 6. 开放问题（定不了的，写清缺什么）

| 编号 | 问题 | 影响条目 | 缺什么信息 | 谁定 |
| --- | --- | --- | --- | --- |
| O5 | Schemastery schema 语义（volatile 之外的默认值 / 惰性 / union / transform）没有对照 | K11、L3 | 本页只按 P8 的摘要登记了 volatile 相关语义；逐符号对照在 [parity-schema.md](parity-schema.md)（v0.2：12 条已确认 + Rust 落法列；7 条待补里 4 条已定、3 条随实现补齐） | 负责人 2026-12-18：起头 + M2 施工时边做边补 |

**O1 已决（2026-12-17，人签认）**：不做配置表达式——内核不实现 !!js 或受限 AST，也不提供转换器；dsh 现有 profile 接受重写（wiki/decisions.md D9）。受影响条目已收敛：L9 改「不要」，L8 / L13 / L5 / L1 措辞同步。

**O2 已决（2026-12-17，人签认）**：preset 留在 loader / profile 层，内核不感知 agent / preset（wiki/decisions.md D10）。它不在七个包的账本内（属 dsh 层，见 §7 第 7 条），落地在 M6。


**O3 / O4 不是 M0 的待决项**：动态插件（O3）已随 D18 升为里程碑 **M4**，**M4 已完成（2026-12-23）**：**K-2 首轮复核已签（2026-12-23）：可接受（未触发）**；实现与三条退出条件已具备（2026-12-23，T10 收尾；`crates/cordis-wasm`，判据见 `docs/roadmap.md` §6），T11 资源实测与 K-2 复核材料已交并已签（`docs/tech/m4-resource-measurement.md` §7，2026-12-23；T12 补齐 `max_instances` 上限判定与 `auto_tick` ticker 线程）**；插件市场（O4）已随 D19 升为里程碑 **M5**（2026-12-23；`docs/roadmap.md` §7；CLI = `rscordis`，落本仓库；验收含真实 GHCR 推送）。宿主语言 / 插件格式已定 Rust（D12，仓库名就是 cordis-rs）。本页只给事实与影响面，不给结论。
wiki/decisions.md 的 D9–D13 已全部由人签认（2026-12-17）：D9 不做配置表达式、D10 preset 留在 loader / profile 层、D11 按 roadmap 走（动态插件运行时 = M4，已升为里程碑；分发链路 = M5（2026-12-23，D19；原「可选 B，不是里程碑」为 2026-12-17 签认时口径）；不另立决策）、D12 宿主语言就是 Rust、D13 暂时不做 dsh Web UI 协议兼容层。本页已按它们收敛。

## 7. 缺口与未覆盖范围

1. **未通读的包**：cosmokit、schemastery、http、element、fetch-file、im（按 issue 范围只读七个包）。凡涉及它们的条目只引用 `vendor/README.md` 的摘要（P8 的 deepEqual / volatile、P14–P18），没有逐符号登记。
2. **测试缺口**：K13（Logger）、O1（logger-console）、L4（entry 级 isolate / intercept）在 dsh 的框架 spec 里没有直接用例；K13 与 O1 只有间接断言（exporter 数量）。这三处**已按 U1 口径判**：K13 / O1 的行为项与编号用例见 §9，L4 见 M2 的 entry 级 isolate / intercept 用例；本节只记「上游没有直接 spec」这一事实。T1 / T2（timer）有 `scripts/cordis-timer.spec.ts` 的 4 条直接用例（**按 `it` 块计**：interval 并发读按序 1 条、settle 的 `%s` 参数化 3 条（return / throw / dispose）、throttle 的 `noTrailing=%s` 参数化 2 条（true / false）、debounce 惰性 1 条 —— `it.each` 展开后是 **7 条执行用例**），Rust 侧按 U1 口径拆成行为项 + 编号用例，见 §9。
3. **HMR 的两层**：`vendor/hmr` 是通用监听与重载，配置文件的精确监听（watchConfig / findWatchRoot）在 `packages/boot/hmr/src/watch-config.ts`，不在七个包内；本页把 H1 记为「可改形态」，但精确监听那条链路（别名折叠、串行刷新、释放时等 running）没有逐条登记。
4. **`docs/test-baseline.md` 的产出不在本账本内**：本页只给集合（§4）。
5. **未执行任何 JS 测试**：本页是静态源码加文档分析；没有跑 dsh 的 vitest，也没有运行任何插件。
6. **表达式相关的基线用例作废（D9）**：`docs/test-baseline.md` 里 T-USERP-04..06、T-DIFF-03/08、T-LV-14..16、T-DUMP-01 都是 !!js 行为，不再移植；那份清单另行维护，本页不改它，只在这里记账。
7. **preset / profile 是 dsh 层，不在本账本范围**：它们在 dsh 仓库的 packages/preset 与 packages/bundle 下，不在这七个包里；D10 已定它们留在 loader / profile 层，落地在 M6（见 wiki/modules/agent-preset.md）。

## 8. 复现与证据

上游源码怎么拿：

```bash
git clone --depth 1 https://github.com/deepseek-ai/deepseek-harness /tmp/dsh   # HEAD = e018ed8（= 本页头部的基线 pin）
git -C /tmp/dsh rev-parse HEAD
```

读到的源码规模（`vendor/<包>/src/**/*.ts` 行数，e018ed8 快照实测；与 d87fa15 相比 cordis +22 / loader +10 行，改动见 §5.1）：

| 包 | 源码行数 | 说明 |
| --- | --- | --- |
| cordis | 2951 | context / events / fiber / logger / reflect / registry / service / utils |
| loader | 1574 | index / internal / resolve / config 下 entry、group、isolate、tree、utils、diff |
| include | 1199 | index / journal / patch |
| group | 3 | 只是 re-export loader 的 Group |
| timer | 153 | TimerService |
| hmr | 464 | index / error |
| logger-console | 145 | shared / index / browser |

本地修改日志计数（在 vendor/ 下按 B、U、P 三种条目前缀各数一次）：B 8、U 6、P 19，合计 33。

测试来源（dsh 仓库的框架 spec，共 20 个文件、126 个 it；M5 新增 2 个 spec / 8 条，见下表最后两行）：

| spec | 用例数 | 覆盖 |
| --- | --- | --- |
| `scripts/cordis-core-api.spec.ts` | 2 | 生成器与 JSDoc 门禁 |
| `scripts/cordis-core-lifecycle.spec.ts` | 8 | 过期激活清理、隔离投递、保留实例更新、config 身份、symbol 事件与 waterfall 重复委派 |
| `scripts/cordis-core-rc12.spec.ts` | 9 | root context、intercept 合并、隔离不回退、pending/failed 收敛、AggregateError 命名 |
| `scripts/cordis-config-access.spec.ts` | 4 | raw/effective 保持、候选解析纯、registry 包装下的 canonical fiber、pending 保留 |
| `scripts/cordis-core-emit.spec.ts` | 4 | emit 全跑并聚合、symbol 事件命名、listener 拒绝走 logger、dispatch 枚举 |
| `scripts/cordis-core-events-removal.spec.ts` | 5 | waterfall 跳过已移除、dispatch 跳过快照、internal/update 让过、once 在并发 serial 只跑一次 |
| `scripts/cordis-access-error.spec.ts` | 2 | U3 成功不取栈、失败栈起点在调用方 |
| `scripts/cordis-entry-commit.spec.ts` | 6 | create/update/move/remove 报告、自 dispose 报告、采纳与文件驱动移除、含 : 的 id |
| `scripts/cordis-entry-yaml.spec.ts` | 6 | !!js 标量读写、core schema、未知 tag、重复引用全写、折行、错误定位 |
| `scripts/cordis-include-journal.spec.ts` | 10 | 文件赢冲突、未保存修改跨坏文件保留、patch 归属、文件驱动移除与排空、匿名 id 保留、跨树移动 |
| `scripts/cordis-loader-rc9.spec.ts` | 7 | 选项校验先于改树、含 : 的 id、Include 位置报错、未知模块、YAML 1.2 core、非 mapping、未解析 alias |
| `scripts/cordis-loader-resolve.spec.ts` | 5 | 项目 scope 独立与并发共享、相对/URL/builtin 保真、helper 被拒后重试 |
| `scripts/cordis-timer.spec.ts` | 4（`it` 块；`it.each` 展开后 7 条执行用例） | interval 并发读按序、return/throw/dispose settle、throttle/debounce 释放后惰性 |
| `scripts/cordis-vendor-hmr-include.spec.ts` | 1 | include 刷新拒绝被记录而非 unhandled |
| `scripts/loader-config-diff.spec.ts` | 11 | volatile 字段跳过、对象默认值、父表达式、稀疏数组、递归 schema 保守比较 |
| `scripts/loader-volatile-update.spec.ts` | 23 | 引用整体提交、非法候选保留、混更重挂、YAML 实文件回写、Group/Include 子项、通知隔离 |
| `scripts/volatile-config.spec.ts` | 10 | volatile schema 解析、快照冻结、重复包装拒绝、比较语义、非法值报路径 |
| `scripts/cordis-config-files.spec.ts` | 1 | 找 Loader YAML 时不把翻译记录当配置 |
| `scripts/cordis-associate.spec.ts` | 6 | 冒号关联服务（get / set / 定义点）、mixin 目标、P19 点号静默归一的三个面（U5 / P19，M5 新增；Rust 侧按不适用 / 反向断言 K2-B1 / L4-B1 处置（用例 T2 落），见 §5） |
| `scripts/cordis-core-event-options.spec.ts` | 2 | prepend 只走 EventOptions、once 的 boolean 第三参（U6，M5 新增；Rust 侧不适用，行为由既有用例覆盖，见 K8 边界） |

配置表达式的规模（D9 的事实依据：按这一版口径要重写多少行配置）：

- yml 与 yaml 里 `!!js` 共 603 处，分布在 264 个文件（含回放快照与测试 fixture）；`packages/bundle` 内部 92 处。
- 单文件最多：`packages/bundle/web-app/cordis.patch.yml` 19 处、`packages/bundle/base/cordis.patch.yml` 15 处、`packages/computer-use/cua-mcp/cordis.patch.yml` 9 处。
- 实际用到的符号：process.platform、process.env.*、process.cwd()、process.getBuiltinModule(...)、dshHomePath(...)、baseUrl、ctx.get(profileContext | webStartup | headlessStartup)、Number(...)、数组与三元表达式。

本机 npm 安装的 dsh 不能当源码来源（复核结果）：`@deepseek-ai/dsh` 0.2.2-rc.5 下没有 `vendor/`；它带 @deepseek-ai/cordis 4.1.0、cordis-plugin-loader 1.1.0、cordis-plugin-include 1.1.0、cordis-plugin-group 1.1.0、cordis-plugin-timer 1.2.0，与 `vendor/README.md` 清单里的版本号（cordis 4.0.0-rc.12、loader 1.0.0-rc.9、include 1.2.0、group 1.0.0、timer 1.1.4）对不上，也没有 cordis-plugin-hmr 与 cordis-plugin-logger-console（hmr 在 npm 侧是 dsh 层的 dsh-hmr）。所以本账本以 monorepo 的 vendor/ 为准。

未执行：没有跑 vitest 或任何 dsh 测试；node_modules 里不找源码（已按上面的方式复核过一台机器）。

## 9. 行为项（编号用例）

> **状态（2026-12-21，T8 收尾；2026-12-25 M5 / T2 追加「M5 · 服务名口径」两行）**：M3 的 40 条与 M5 的 2 条（K2-B1 / L4-B1）行为项**已落**（本节各表即逐条落点；§2 索引表与 §3 的里程碑列已标 `M3（已落）`）。缺项判定由 `scripts/check-parity-items.sh` 做：从本节各组的 `<组>-B<n>` 行抽出全部编号，与 `crates/` 里的 `#[test]` 用例名做差集（映射「组小写 + `_b<n>_` 前缀」），差集非空即红；**豁免规则**：处置「不适用」且用例列为 `—` 的行（本节的 O1-B5 / O1-B6）没有用例，不算缺项。脚本已接进 CI 的 `lint` job；本期结果：42 条编号 / 40 条有具名用例 / 2 条豁免 / 缺项 0（M3 的 40 / 38 / 2 + M5 的 2 / 2 / 0）。库内 smoke（AC-01 / AC-14 / AC-15）在 `crates/cordis-runtime/tests/m3_smoke.rs`。
>
> 口径（方案 §1.3.1 的 U1 判法）：把账本条目的「dsh 行为」拆成**行为项**，每条一行、每行一个处置、至少一条具名用例；用例名带编号（`k13_b3_...`），编号对不上即判缺项。处置三类：**落地** = Rust 侧给出同语义的可观察结果；**形态替换** = 语义保留、机制不同（行里写清替换成什么）；**不适用** = JS / Node / 构建期细节（行里写清原因，不静默丢弃）。本节的各小节按条目组分开维护：K13 / O1 归 T1，T1 / T2 归 T2，L13 归 T3，H1–H3 归 T6，L5 / L6 归 T4。

### K13 · Logger 服务与 exporter（7 条）

| 编号 | 账本里的 dsh 行为 | 处置 | Rust 侧的可观察结果 | 用例 | 判法 |
| --- | --- | --- | --- | --- | --- |
| K13-B1 | `ctx.logger(name?)` 名字缺省取 intercept 的 name，再缺省 `hyphenate(fiber.name)` | 形态替换 | 名字由调用点给（`ctx.logger("x")`）；无参形态落成 `ctx.logger_auto()`，名字 = 该 fiber 的 name 经 hyphenate（小写 + 连字符，`MyWidget` → `my-widget`、`HTTPServer` → `http-server`）；intercept 的 name 不来（Rust 没有可调用服务的 intercept 元数据） | `k13_b1_logger_auto_uses_fiber_name` | 断言 `logger.name()` |
| K13-B2 | `meta.fiber` 是 WeakRef（记录持有归属但不成环） | 不适用 + 替换 | JS 弱引用机制不移植（WeakRef 无对应物）；替换成记录上的 `fiber_uid`（数字身份，`message.fiber_uid == fiber.uid()`）+ exporter 由 effect 持有（fiber 释放即摘，见 K13-B5） | `k13_b2_message_carries_fiber_uid` | 断言 `message.fiber_uid == fiber.uid()` |
| K13-B3 | 阈值优先级 `exporter.levels[name]` → `levels.default` → `logger.level` → `INFO`（默认吞 debug） | 落地 | 四级判（方案 §6.2）：出口按名 `exporter.levels.named[name]` → 出口默认 `exporter.levels.default` → 按名级别 `LoggerService::set_named_level(name, level)`（`logger.level` 的对位，D-M3-16）→ 全局阈值 `LoggerService::set_level`（缺省 INFO；由 `RuntimeConfig.log_level` 落下来，是扇出前的门，D-M3-04）。exporter 级只能更严或更宽地收它自己那一份，捞不回被全局门吞掉的记录 | `k13_b3_named_level_beats_exporter_default`、`runtime_config_log_level_reaches_the_exporter_and_history` | 四级各设一次（出口按名 / 出口默认 / 按名级别 / 全局），断言收到 / 吞掉的条数；另用 runtime 侧用例验 `RuntimeConfig.log_level` 真的落到全局门 |
| K13-B4 | `Logger.format()` 处理 `%s/%d/%i/%f/%o/%O/%c/%C`、首参 Error 换 stack、按行按 `maxLength`（默认 10240）截断 | 形态替换 | 占位符不移植（Rust 用 `format_args!`，没有 JS printf）；`%o/%O` 换成结构化 Debug 渲染；`%c/%C`（CSS）**不适用**（Rust 侧没有浏览器样式）；**保留**：按行 `max_length` 折断（缺省 10240，超长行的残留进续行）、首参错误经 `Logger::error_with` 结构化成 `LogBody::Error { message, causes }`（正文 = 顶层消息 + 每层 `  caused by: <cause>`） | `k13_b4_content_is_truncated_per_line`、`k13_b4_error_body_carries_causes` | 断言截断后的行长与续行、断言 `LogBody::Error` 的 causes 与正文 |
| K13-B5 | `LoggerService.exporter(exporter)` 是 effect、随 fiber 释放 | 落地 | `ctx.logger_service().exporter(&ctx, exporter)` 走调用方 fiber 的 `ctx.effect`（exporter 编号在注册门通过之后才分配）；卸载即摘表，`exporters_count()` 减一，此后这条出口一条也收不到；返回的 `Disposer` 也能手动摘；卸载期 / 已 dispose 的 fiber 上注册上抛 `lifecycle.inactive_effect` 且表不变 | `k13_b5_exporter_registration_is_an_effect`、`exporter_registration_is_rejected_after_dispose` | AC-05 的同一判定（计数 + 收到的条数）+ 失败路径（错误码与计数） |
| K13-B6 | 构造自带 1000 条环形 buffer（只按 overflow 裁剪、不进 disposal 记录） | 落地 | `LoggerService::history(limit)` 取最近 `limit` 条（按发生顺序），容量 `capacity() == 1000`（`HISTORY_CAPACITY`），只按 overflow 裁剪、最旧先丢；`Message.seq` 只给过了全局阈值门的记录分配（被门拦掉的不占号，历史里的 `seq` 因此连续） | `k13_b6_history_keeps_the_last_1000_messages` | 发 1005 条，断言拿回 1000 条且 `seq` 连续（最旧 5 条被丢） |
| K13-B7 | 单参 Error 沿 `cause` 递归、`AggregateError` 逐条打 | 形态替换 | `LogBody::Error { message, causes }`：`causes` 沿 `std::error::Error::source` 链逐层（由近到远）；`AggregateError` 无对应物，改为「多个 cause 平铺」 | `k13_b7_error_body_follows_the_source_chain` | 造两层 cause，断言 causes 长度与顺序 |

### O1 · logger-console 的 ConsoleExporter（6 条）

| 编号 | 账本里的 dsh 行为 | 处置 | Rust 侧的可观察结果 | 用例 | 判法 |
| --- | --- | --- | --- | --- | --- |
| O1-B1 | 构造时 `ctx.logger.exporter(this)` | 落地 | `ConsoleExporter` 两种用法：直接用 `LoggerService::exporter` 注册 / 装成插件（`ctx.plugin(ConsoleExporter::new(writer), config)`，`Plugin::apply` 里自己注册）；装成插件时注册随 entry 释放 | `o1_b1_console_exporter_registers_itself` | 断言 `exporters_count` 随 entry 装卸变化 |
| O1-B2 | `render()` 拼 `[I]` 前缀、着色时间、`Logger.code` / `Logger.color` 的名字标签（`label.align = right` 走 padStart）、`Logger.format()` 结果与**续行缩进** | 落地 | `ConsoleExporter::render(&Message) -> String` / `render_with_previous(&Message, Option<u64>) -> String`（都是纯函数：不读不写内部状态，同一条消息连调两次结果相同）：`[E|W|I|D]`（级别首字母大写）+ 时间 `HH:MM:SS`（`show_time`）+ 名字标签（`width` / `margin` / `align`）+ 正文；续行缩进到正文起始列（ANSI 不计宽）；`colors = true` 时前缀（按级别上色）与时间用 ANSI 包裹 | `o1_b2_render_pivots_prefix_time_and_label`、`o1_b2_continuation_lines_are_indented` | AC-07 的同一判定（断言渲染后的整段文本） |
| O1-B3 | `showDiff` 追加与上一条的间隔 | 落地 | 与上一条的时间差渲染（`+12ms`，取 `message.ts_millis` 与上一时间之差）：上一时间由 `render_with_previous` 显式传入（`render` 等价于没有上一条）；「上一条」的记账只在 `export` 里做（读 `last_ts` → 渲染 → 写回本条时间）；`show_diff = false` 不渲染；第一条没有上一条时不插 | `o1_b3_show_diff_renders_the_gap` | 两条消息间隔固定，断言文本（含 export 记账一路） |
| O1-B4 | Config：`colors` / `maxLength` / `levels` / `showDiff` / `showTime` / `label{width,margin,align}` | 落地 | `ConsoleConfig` 同名同义（默认值见方案 §9.3：`false / 10240 / 空 / false / true / {0,0,left}`）；`Config::validate` / `to_raw` 的原始配置键与之一一对应；`max_length` 只在 `Message.content`（内核已按 10240 折断）之上再折小（有效折宽 = `min(10240, max_length)`，更大的值不产生额外效果），两处共用 `cordis_core::break_lines` | `o1_b4_config_switches_each_asserted`（另并入 O1-B2 / B3 的三条用例） | 每个开关各断言一次 |
| O1-B5 | Node 入口把 o/O 换成 `util.inspect`、用 `supportsColor.stdout` 定 colors | 不适用 | JS 格式化器与终端探测是宿主环境的事（Rust 侧没有 `util.inspect`、不探测 tty）；颜色由宿主的 `ConsoleConfig.colors` 给 | — | 无（本行即原因） |
| O1-B6 | 浏览器入口整体覆盖 `export()`、透传 args、不走 `render()`（构建期双入口，无运行时探测） | 不适用 | Rust 没有运行时分支 / 双入口：渲染由调用点选的 `Exporter` 决定；「浏览器降级」是外壳的呈现选择（O1 的边界原文） | — | 无（本行即原因） |

### T1 · timer：timeout 与 interval（5 条）

| 编号 | 账本里的 dsh 行为 | 处置 | Rust 侧的可观察结果 | 用例 | 判法 |
| --- | --- | --- | --- | --- | --- |
| T1-B1 | `TimerService` 的方法面（timeout / interval / throttle / debounce + `setTimeout` / `setInterval` 别名） | 落地（别名**不适用**，见本表下一行，D-M3-11） | `TimerService` 的方法面 `timeout_once` / `timeout` / `interval` / `interval_callback` / `debounce` / `throttle` / `ledger`（服务名 `timer`，从 `ctx.get(TIMER_KEY)` 或 `ctx.service("timer")` 取）；mixin 到 ctx 的 JS 形态换成服务面，调度挂在调用方给的 `Context` 的 fiber 上（注册即 effect） | `t1_b1_service_surface_and_no_deprecated_aliases` | 六个方法各真调一次 + 账本计数 + 一次真实触发 |
| T1-B1（子项） | `setTimeout` / `setInterval` 是 @deprecated 别名 | 不适用 + 原因 | Rust 侧没有 JS profile 要兼容（D-M3-11），两个 deprecated 名字**不移植**：公开面（`crates/cordis-plugin-timer/src`）里不出现 `set_timeout` / `set_interval`，源码扫描即判 | `t1_b1_service_surface_and_no_deprecated_aliases` | 对 src 源文本的扫描断言（出现即红） |
| T1-B2 | `timeout(cb, delay)` 返回 disposer；`timeout(delay)` 返回 Promise，owner 释放时 reject `Context has been disposed` | 落地 | 两个名字：`timeout(ctx, cb, delay) -> Scheduled`（`dispose()` 取消）与 `timeout_once(ctx, delay) -> impl Future<Output = Result<(), CordisError>>`；owner 释放 → `Err` 的 **code = `ErrorCode::TimerDisposed`（`timer.disposed`，§6.5 的加性变体，落在 `cordis-core` 的 `error.rs`）**、message = `context has been disposed`（**AC-02 的判定就是这一条**；`DISPOSED_CODE` 常量与该码字符串相等，用例里有相等断言） | `t1_b2_timeout_once_rejects_on_owner_disposal`、`t1_b2_timeout_handle_cancels`（手控时钟的确定性判定）；另有**真时钟面**的用例 `t1_b2_tokio_driver_fires_timeouts_and_honours_cancellation`（注入 T7 的 `TokioTimerDriver`：到点 `Ok`、回调一次、dispose 后不再触发、interval 至少一次 tick；见 `docs/test-baseline.md` §4.9） | AC-02：释放后读以 timer.disposed 完成、message 含判定文本、账本 pending 归零；句柄 dispose 后到点不回调 |
| T1-B3 | `interval(cb, delay)` 返回 disposer | 落地 | `interval_callback(ctx, cb, delay) -> Scheduled`（同 B2 的句柄形态；JS 的两个 interval 是同一方法的两个重载，Rust 没有重载，回调形态与迭代形态 `interval` 各一个名字） | `t1_b3_interval_callback_stops_after_dispose` | tick 计数在 dispose 前后对比（2 → 2）、账本 pending 归零 |
| T1-B4 | `interval(delay)` 返回 AsyncIterableIterator：pending 读排队、每 tick 完成一个、没有等待者的 tick 丢弃 | 落地 | `Interval::next() -> impl Future<Output = Result<Option<()>, CordisError>>` 的等待队列（§6.3 的排队语义：FIFO，每 tick 弹队首） | `t1_b4_interval_completes_one_read_per_tick`（**AC-03**） | 两个并发读 + 三个 tick：两个读各完成一次，第三个 tick 不补发（新读不因被丢的 tick 立刻完成） |
| T1-B5 | `return()` / `throw()` / owner 释放 settle 所有 pending 读 | 落地 | `Interval::close()` 把挂着的读 settle 为 `Ok(None)`（迭代结束）、owner 释放 settle 为 `Err(timer.disposed)`（AC-02）；close 的 settle 不计入 `disposed_reads` | `t1_b5_close_settles_pending_reads`、`owner_release_settles_interval_reads_with_timer_disposed` | 三个读挂着，close 后全部完成；owner 释放后两个读各以 timer.disposed 完成且计 2 次 disposed_reads |

### T2 · timer：debounce / throttle 与释放后惰性（5 条）

| 编号 | 账本里的 dsh 行为 | 处置 | Rust 侧的可观察结果 | 用例 | 判法 |
| --- | --- | --- | --- | --- | --- |
| T2-B1 | `_schedule(label, trigger)` 维护 `isDisposed` 与 effect 清理 | 落地 | `Scheduled::is_disposed()` + 一条 `ctx.effect`（注册即 effect）；释放顺序固定为「**先置 disposed，再取消**」：取消那一刻句柄已经 disposed（§8.1 的释放路径） | `t2_b1_disposal_flag_is_set_before_cancel` | 探针驱动在 cancel 里读句柄的 `is_disposed()`，断言为真；释放后账本 pending 为 0 |
| T2-B2 | 释放后调用 wrapper 静默 no-op、不抛错 | 落地 | 包装入口（`Scheduled::trigger`）先看 `is_disposed`：为真静默返回，不抛错、不查驱动 | `t2_b2_wrappers_are_inert_after_owner_disposal`（**AC-04**） | 回调 0 次、无错误、释放后的 trigger 既不排期也不动账本 |
| T2-B3 | `throttle(cb, delay, noTrailing?)` 用 `lastCall` 算 remaining，`noTrailing` 丢弃延迟调用 | 落地 | `throttle(ctx, cb, delay, no_trailing) -> Scheduled`；remaining = `last_call + delay - now()`（§6.3）；`no_trailing` 为真丢尾调用，为假把尾调用排到 `last_call + delay` | `t2_b3_throttle_drops_the_trailing_call_when_asked` | 两次触发 + 尾调用断言（真 / 假两支各判一次，含排期时刻 `last_call + delay`） |
| T2-B4 | `debounce(cb, delay)` 每次 clearTimeout 再重排 | 落地 | `debounce(ctx, cb, delay) -> Scheduled`：每次触发先取消旧调度再排新的；注册时不排期（第一次触发才排） | `t2_b4_debounce_restarts_the_window` | 连续三次触发只回调一次（含「重排后旧到期时刻不再回调」） |
| T2-B5 | 返回 `Scheduled<F>`（带 `dispose()`）、不转发 callback 返回值 | 落地 | `Scheduled` 没有返回值通道：回调形态接受 `FnMut() -> R`，返回值在内部丢掉，`trigger()` 的返回类型是 `()`（类型层）；`dispose()` 幂等（第二次起不动表、不查驱动） | `t2_b5_scheduled_does_not_forward_callback_outputs` | 回调带返回值（7u32，无处可去）、`let out: () = handle.trigger()`；dispose 两次账本不变 |

### timer 的失败路径（方案 §8.1 的表，逐行有具名用例）

| 场景 | 期望 | 用例 |
| --- | --- | --- |
| `driver.schedule` 失败 | 错误原样上抛（code / message / details 不丢）、不建表项、不注册 effect；`timeout_once` 经 future 上报同一个错误 | `schedule_failure_is_returned_as_is_without_a_table_entry` |
| 驱动回调来的 `ScheduleId` 已被取消 / 不在表里 | 静默丢（幂等，取消与触发的竞争安全） | `callbacks_for_unknown_or_cancelled_ids_are_dropped_silently` |
| 回调 panic | `catch_unwind` 兜住 → 记一条 `timer` warn → interval 继续排下一 tick | `a_panicking_callback_is_contained_and_the_interval_keeps_ticking` |
| 卸载期再注册（`ctx.effect` 拒绝） | 原样上抛 `lifecycle.inactive_effect`，刚排的期回滚掉 | `registration_after_unload_raises_inactive_effect` |
| 到期时刻已过（时钟快进多格） | 只触发一次（不追补），`fired` 每条计 1 | `a_passed_deadline_fires_once_without_catch_up` |
| 回调里 dispose 自己 | 先摘表再执行 → 不重入双执行、不再排下一 tick | `a_callback_can_dispose_its_own_handle_without_double_firing` |
| 插件卸载（`timer.sink` 的 effect 清理） | 还挂着的调度按释放路径收干净、账本 pending 归零、服务关门口（后续注册以 `timer.disposed` 失败） | `unloading_the_timer_plugin_settles_everything_and_closes_the_service` |
| 驱动在 `schedule` 返回前就同步调 sink（违约，契约见 `TimerDriver::schedule`） | 那个 id 按「不在表里」丢弃；那一次 arming 被拒绝提交（不留孤儿）并把 id 在驱动那边取消；之后槽位照常可用 | `a_driver_that_fires_before_schedule_returns_loses_that_tick_without_leaving_an_orphan` |
| 真时钟（非手控）的等价面 | 只判结果不判时刻：`timeout_once` 到点完成、`interval.next()` 被下一个 tick 完成、close / 释放后该 settle 的都 settle | `realtime_driver_fires_timeout_and_interval_without_a_manual_clock`（`tests/realtime.rs`） |

**timer 组的用例文件**：`crates/cordis-plugin-timer/tests/timer.rs`（27 条：T1 / T2 十条编号 + AC + §8.1 失败路径 + 结构评审第 3 / 4 轮的 8 条回归用例）与 `crates/cordis-plugin-timer/tests/realtime.rs`（1 条真时钟等价用例）。

**结构评审（第 3 / 4 轮）补的回归用例**（都不改 T1 / T2 十条编号用例的判定）：

| 场景 | 期望 | 用例 |
| --- | --- | --- |
| 驱动在 cancel / schedule 里**同步回调进服务**（debounce / throttle 的 trigger 路径重入） | 不撞 `RefCell` 借用（"不持 state 借用跨用户代码"）、重入回调不进账本、窗口到点只回调一次 | `a_driver_that_reenters_the_service_during_cancel_and_schedule_does_not_panic` |
| 驱动在 cancel 里重入时走 dispose 路径 | 取消后迟到的回调静默丢、pending 归零 | `a_dispose_with_a_reentrant_driver_cancel_does_not_panic` |
| 一次性调度到点 | effect 节点与表项一起被摘（长命 fiber 上不累积 effect） | `a_fired_one_shot_releases_its_effect` |
| 丢掉未完成的 `next()` future | 死格被下一个 tick 跳过，不占 tick | `a_dropped_read_is_skipped_by_the_next_tick` |
| `delay = u64::MAX` | 饱和算术：debug 不 panic、release 不回绕，到期时刻停在 `u64::MAX` | `huge_delays_saturate_instead_of_overflowing` |
| 驱动违约在 `schedule` 返回前同步 fire 新 id（第 4 轮 N1） | 那 tick 丢；arming 被拒绝提交（不留孤儿）并把 id 在驱动那边取消；之后槽位照常可用 | `a_driver_that_fires_before_schedule_returns_loses_that_tick_without_leaving_an_orphan` |
| `disposed_reads` 的口径（第 4 轮 N2） | 只计还活着的读（调用方已丢掉的格子不计，与 `pop_live_waiter` 同口径） | `disposed_reads_counts_only_reads_that_were_still_awaited` |
| throttle 立即回调里重入 trigger 自己（第 4 轮 N4） | 重入那次拿不到回调 → 不记 fired（不出现「记了数却没调」） | `a_throttle_callback_that_retriggers_itself_does_not_count_a_fired_that_was_not_called` |


### H1 · HMR：文件监听、debounce 与就绪语义（5 条）

> 落点：`cordis-plugin-hmr`（API-29，M3 / T6），用例在 `crates/cordis-plugin-hmr/tests/h1.rs`。

| 编号 | 账本里的 dsh 行为 | 处置 | Rust 侧的可观察结果 | 用例 | 判法 |
| --- | --- | --- | --- | --- | --- |
| H1-B1 | 构造校验 `ctx.loader.internal`（缺失提示 `--expose-internals is required for HMR service`） | 形态替换 | 换成 `HmrPlugin::inject() = Inject::of(&["loader", "timer"])`：缺任一个 fiber 停 `Pending`，依赖就绪后按 M1 的注入语义自动激活（Rust 没有 Node internals 这回事）；`apply` 里取不到服务按 `internal` 上抛（inject 保证走不到） | `h1_b1_hmr_stays_pending_without_loader` | 缺 loader 与缺 timer 各判一次：entry 停在 `Pending`、没起监听；补上后自动激活（`Active`）并起监听 |
| H1-B2 | `watch(root, {cwd: realpath(base), ignored, ignoreInitial: true})`；`change` 进 `ctx.debounce(partialReload, 100)` | 落地 | `WatchDriver::watch(WatchRequest { roots, ignored, ignore_initial: true }, sink)` + `timer.debounce`（复用 timer 插件）；`root = ["."]` 相对 loader 的 `base_url` 解析（`resolve_relative`）；忽略规则由注入的驱动匹配（U-M3-02：hmr 只把列表原样传）；同一路径在窗口内的多次事件合并成一次、窗口结束只处理一次（`queue_path` 去重 + 批次串行） | `h1_b2_events_are_debounced_through_the_timer`（手控驱动的收敛判定）；另有**真驱动**的用例 `h1_b2_std_watch_driver_honours_roots_ignored_and_ignore_initial`（注入 T7 的 `StdWatchDriver`：roots / ignored / ignore_initial 三个参数在真监听上都成立；见 `docs/test-baseline.md` §4.9） | 断言请求三字段（`roots = ["/proj"]` / `ignored = ["**/node_modules", "**/.git"]` / `ignore_initial = true`）+ 默认 100ms 窗口（`scheduled_at`）；三次事件只产生 1 条 `hmr/change`、1 个批次、装载次数只 +1 |
| H1-B3 | `ready` 之前 error reject、之后只 warn | 落地 | `watch()` 返回 `Err(WatchError)` → `apply` 以 `hmr.watch` 上抛（message / details 带监听根与 cause，fiber `Failed`）；`watch()` 返回后的错误（事件处理路径上的失败：未归属 / 不可替换 / 配置刷新失败 / 批次起不来）只记 `hmr` 门面的 warn，hmr 自己保持 `Active`、批次照常收尾（`WatchDriver` 的失败面只有 `watch()` 的返回值，所以「返回后的错误」在 Rust 侧就是事件处理路径上的失败） | `h1_b3_errors_before_ready_fail_and_after_warn` | 就绪前：fiber `Failed` + code `hmr.watch` + details 含监听根、warn 0 条；就绪后：只 1 条 warn、0 条 error、hmr 仍 `Active`、批次照常发 `hmr/reload`（空载荷） |
| H1-B4 | 只有 `partialReload` 成功才清 `stashed` | 形态替换 | 没有模块缓存可 stash：对应物是「上一次成功应用的产物身份」（hmr 的进程内表 name → `ArtifactId`）；失败的替换不更新它，`ReloadRecord.artifact` 保持旧值；同一路径再变时身份仍对不上 ⇒ 仍按旧身份判定「产物换了」并重试；**没有更早的成功身份**（这个 name 从没成功应用过）时 `ReloadRecord.artifact` 记这次尝试的那一个（失败记录不是「成功身份」） | `h1_b4_failed_reload_keeps_the_last_artifact` | v1 成功 → 身份 v1；v2 激活失败（`RolledBack`）后 `record.artifact` 仍是 v1；同一路径再变仍重试（坏产物装载 2 次），身份没被污染 |
| H1-B5 | 服务释放先 `watcher.close()`；`Hmr.Config` 默认 `root = [.]` / `debounce = 100` / `ignored` 含 `**/node_modules` | 落地 | cleanup 第一件事是 `WatchHandle::close`：`hmr.watch` 这条 effect 注册在 timer 的 debounce 之后，fiber 按 LIFO 清理时排最前；默认值 `root = ["."]` / `debounce_ms = 100` / `ignored = ["**/node_modules", "**/.git"]`（`HmrConfig::default` / `Config::validate` / `to_raw`） | `h1_b5_release_closes_the_watcher_first`、`h1_b5_default_config_matches` | fiber 释放后 `closed()` 为真、debounce 调度清空、事件不再投递；`hmr.watch` 是 fiber effect 列表的最后一条；默认值与 `validate` / `to_raw` 断言 |

> **AC-11**：`ac11_initial_files_are_not_treated_as_changes`（`ignore_initial = true`：挂上监听前的既有文件不当作变更、启动期 0 次重载；`ManualWatchDriver` 在 `ignore_initial = false` 时补投 Added —— 让这个标志有可观察的差异）。

### H2 · HMR：模块分类与受影响 entry 重载（5 条）

> 落点：`cordis-plugin-hmr`（API-29，M3 / T6），用例在 `crates/cordis-plugin-hmr/tests/h2.rs`。

| 编号 | 账本里的 dsh 行为 | 处置 | Rust 侧的可观察结果 | 用例 | 判法 |
| --- | --- | --- | --- | --- | --- |
| H2-B1 | `analyzeChanges()` 以 `stashed` 与 `externals` 为种子沿 `getLinked(url)` 求闭包，得 accepted / declined，跳过 `node:` 与 `/node_modules/` | 形态替换 | 闭包由宿主的 `ArtifactIndex::owners(path)` 给（D-M3-08：Tier 1 没有模块图）；hmr 只做 name → entry id 的映射（`loader.snapshot()` 按 `name` 过滤）；忽略规则由注入的驱动按 `WatchRequest.ignored` 匹配（U-M3-02）；`node:` 概念不存在 | `h2_b1_artifacts_map_a_path_to_affected_names`（**AC-08**） | 三行装配投一次事件 → 只有受影响的那一行装载次数 +1、另两行不动；启动后不动文件时重载 0 次；`hmr/change`（`PathBuf`）先于 `hmr/reload`（1 条 `Applied` 记录）到达 |
| H2-B2 | `partialReload()` 以 Loader entry 为原子重载单元 | 落地 | `EntryTree::reload_entry(id)`（API-26）；一条 name 命中多条 entry 时按 `loader.snapshot()` 逐条重载（每条一条 `ReloadRecord`） | `h2_b2_reload_unit_is_the_entry` | 两条同 name 的 entry 各自重装一次（装载次数 2 → 4、两条记录、`entry_id` 为 `d1` / `d2`）、都 `Active` |
| H2-B3 | 命中 `externals` 时 `loader.exit()` 让宿主重启 | 形态替换 | 不自退进程（进程退出由宿主决定）：`replaceable = false` 的产物只记一条 `hmr` warn（提示 `host restart required`）、不重载、不产生 `ReloadRecord`（§8.4 的表 / D-M3-09） | `h2_b3_externals_ask_the_host_to_restart` | warn 文本含 `restart` 与插件名、装载次数不变、`hmr/reload` 载荷为空、hmr fiber 仍 `Active`（没自退） |
| H2-B4 | 收尾 `ctx.emit(hmr/reload, reloads)`；事件契约 `hmr/change(url)` 与 `hmr/reload(Map<Plugin, Reload>)` | 落地（载荷形状换） | `hmr/change` 载荷 `PathBuf`（收敛结束后、分类之前逐条发，同一路径在窗口内合并）；`hmr/reload` 载荷 `Vec<ReloadRecord>`（**一个批次只发一次**，批次结束时发；只有配置通道 / 未归属 / 不可替换的批次是空表）；监听者抛错只记一条 `hmr` warn | `h2_b4_batch_emits_one_reload_event` | 窗口内两条路径 → 2 条 `hmr/change` 先到、1 条 `hmr/reload` 后到、载荷 2 条记录；顺序表 `change:a → change:b → reload:2` |
| H2-B5 | 边界：框架模块不算变更；disposed 子实例交给替换它的父；不在 loader 下的插件不重载（`unmanaged-plugin`） | 落地 | 路径不在 `ArtifactIndex` 里 → warn「unowned change」忽略；`replaceable = false` → warn 不重载（D-M3-09）；命中 entry 的观察态是 `Disabled`（或 fiber `Disposed`）→ warn 跳过、重载 0 次；都不产生 `ReloadRecord` | `h2_b5_unmanaged_and_non_replaceable_changes_only_warn` | 三条路各一条 warn（`unowned` / `not replaceable` / `disabled`）、装载次数不变、三个批次载荷都空、共 0 条记录 |

> **配置通道（D-M3-10）**：`config_changes_refresh_the_include_and_produce_no_reload_record` —— 路径 = 根文件或任一 include 文件（`Include::filename()`）→ 调现成的 `Include::refresh()`（M2 的语义）、**不产生 `ReloadRecord`**；`hmr/change` 照发、`hmr/reload` 载荷为空、树按 M2 的重挂路径更新。找不到 include 实例的根文件变更只 warn（没有可刷新的载体）。

### H3 · HMR：失败回滚与构建错误展示（4 条）

> 落点：`cordis-plugin-hmr`（API-29，M3 / T6），用例在 `crates/cordis-plugin-hmr/tests/h3.rs`。

| 编号 | 账本里的 dsh 行为 | 处置 | Rust 侧的可观察结果 | 用例 | 判法 |
| --- | --- | --- | --- | --- | --- |
| H3-B1 | `partialReload()` 开头 `rollback = evict(accepted)` 备份并清 ESM / CJS 模块缓存 | 形态替换 | 没有模块缓存：对应物是「换产物前先取 `entry.current_factory()` 记下旧工厂」+ 取产物失败时不碰旧 fiber（§8.4 路径 A） | `h3_b1_artifact_failure_leaves_the_old_instance_alone` | **AC-09 的一半**：取产物失败 → 旧行装载次数不变、fiber 仍是同一份且 `Active`、观察态 `Active` |
| H3-B2 | `import` 失败走 `handleError()` 加 `rollback` 返回 | 落地（形态替换为路径 A） | `hmr.artifact` 错误（带 `entry_id` / `name` / `artifact` / `cause`）+ `Failed` 记账；旧实例不动、上一次成功应用的产物身份不更新 | `h3_b2_missing_artifact_reports_and_keeps_old` | v1 成功后再让 v2 缺产物：`outcome = Failed`、`error.code = hmr.artifact`、`record.artifact` 仍是 v1、装载次数不变、fiber 同一份 `Active` |
| H3-B3 | 激活失败走 `rollback`：按 attempts 逐个 `registry.delete` 新 plugin、再装回旧 plugin 并重抛 | 落地（路径 B） | 激活失败（`outcome.to = Failed`）→ `hmr.reload`（带 entry id 与 name；entry 有源位置时 `details` 带 `location=file:line:col`）→ 用**换产物前记下的旧工厂** `reload_entry_with(id, 旧工厂)` 装回（不重新解析名字，D-M3-17）→ 成功 `RolledBack`（error = 原始、warnings 空）/ 失败 `RestoreFailed`（error = 第一次、warnings 一条二次失败）；树里不留「无 fiber 且非 disabled」的半卸载状态 | `h3_b3_activation_failure_restores_the_prior_plugin`（**AC-09**）、`h3_b3_restore_failure_reports_the_original_error`（**AC-10**） | AC-09：装回后同名同配置（`options().config()` 与装回实例拿到的 config 都是同一份）的实例 `Active`、旧工厂装载次数 +1、`warnings` 空；AC-10：`error.code = hmr.reload` 且 `error` 只含第一次失败的原因、`warnings` 恰 1 条含二次失败原因、该 entry 停在 `Failed`（有 fiber 句柄） |
| H3-B4 | `handleError()` 用 `isBuildFailure()`（esbuild 的 `errors[].text`）识别构建错误，有 `location` 时用 `@babel/code-frame` 打码框，否则只 warn | 形态替换 | esbuild / 码框都不存在：错误有 location（`EntrySnapshot::source`，loader 的 `Locate` 接缝给 `file:line:col`）就写进 `CordisError.details` 的 `location=file:line:col`，没有就只记一条 `hmr` warn、`details` 不加 location | `h3_b4_location_is_reported_without_a_code_frame` | 有源位置的 entry：`details` 含 `/proj/cordis.yaml:7:3`；没有的：`details` 无 `location=` 且有一条 warn（`no source location`） |

> **失败路径（§8.4 的表）逐行落点**：产物没换（同一 name 的产物身份与上一次成功应用的一样）→ 不重装、不发记录；取产物失败 → `Failed` + `hmr.artifact`、旧实例 `Active`（`h3_b1_*` / `h3_b2_*`）；激活失败装回成功 → `RolledBack`（error = 原始、warnings 空，`h3_b3_activation_failure_restores_the_prior_plugin`）；装回也失败 → `RestoreFailed`（error = 第一次、warnings 一条，`h3_b3_restore_failure_reports_the_original_error`）；`replaceable = false` → 不产生记录只 warn（`h2_b3_*` / `h2_b5_*`）；树里不留半卸载状态（`h3_b1_*` / `h3_b3_*` 断言 `entry.fiber().is_some()` 与 `EntrySnapshot::phase()`）。

> **路径 A / B 的判定（M1 的修正）**：不看 `outcome.to`（loader 的 `ReloadOutcome` 在「重装前该 entry 已是 `Failed`」的行上分不出取产物失败与激活失败，两者都是 `to = Failed`）。先按 loader 的**同一个入口 + 同一棵树**（`EntryTree::import`，用在 `entry.tree()` 上 —— `reload_entry` → `Entry::resolve_factory` 用的就是这棵树；include 子树的行按自己的 base 解析相对 / 作用域敏感名字，根行等价于根树；N1）探「产物取不取得到」：取不到 → 路径 A（不调 `reload_entry`、entry 一个字段都不动、`Failed` + `hmr.artifact`）；取得到之后 `reload_entry` 还报错才是路径 B（`hmr.reload` + 装回）。回归用例：`h3_artifact_failure_on_a_failed_entry_reports_hmr_artifact`（① 首装就失败的行 ② `RestoreFailed` 之后，两条前置状态各判一次）。另一条回归：`include_subtree_entry_resolves_its_artifact_against_its_own_tree`（include 子树里用相对 name 的行：只登记子树 base 解析出的绝对名，拿根树探会误走路径 A —— 用例断言照常 `Applied`、0 条 `hmr` error）。

> **`reload_entry` 返回 `Err(TreeError)`**（entry 没了 / 树释放 / 非插件错误）：**透传 `TreeError::code()`** 记 `Failed`、不试装回（§8.4 的两路都不含这一类；契约 API-29 明写这一行）。

> **两处已知边界（N3 / N4 / N5）**：① 产物探测与 `reload_entry` 各解析一次名字（宿主自备的 `PluginResolver` 应缓存 `resolve` 成功结果，或接受每次变更被问两次 —— 缓存只是 `StaticResolver` 的性质，不是 `PluginResolver` 的契约）；② 批次 panic 被收下后那一批只有 `hmr/change`、没有 `hmr/reload`（按 §8.3 第 6 步等 `hmr/reload` 的宿主在这一批上等不到）；③ 没有执行器的裸 `Context::root()` 上 worker 停在 effect 节点、`Context` 强持 `FiberCell` 成环，fiber 句柄丢光也不释放（正常用法须注入执行器）。三条都写进契约 API-29 的已知边界。

> **批次 worker（m1 / m2 的修正）**：一条常驻的 `hmr.batch` effect（节点数恒为 1，不随批次数累积）串行消费收敛后的窗口；上一批没跑完时新窗口先排队。每一批经 `catch_unwind` 包住 —— 某一批 panic 只丢那一批并记一条 `hmr` error，worker 继续消费后面的窗口（不出现「表面 `Active` 却永久不重载」）。回归用例：`a_panicking_batch_is_contained_and_the_next_window_still_reloads`（`crates/cordis-plugin-hmr/tests/h2.rs`，同时断言批次数不增加 effect 节点）。

### L13 · --dump-config 组合等价物（3 条）

> 落点：`cordis_loader::compose`（API-27，M3 / T3），用例在 `crates/cordis-loader/tests/compose.rs`。命令行与 `--dump-config` 本身**不移植**（D14）；这一组的库级出口就是「不启动树输出生效配置」。

| 编号 | 账本里的 dsh 行为 | 处置 | Rust 侧的可观察结果 | 用例 | 判法 |
| --- | --- | --- | --- | --- | --- |
| L13-B1 | 组合算法唯一一份（P5 把 `applyPatches` 以 `applyEntryPatches` 导出，dump 与 mount 走同一条路径） | 落地 | `compose_entry` 直接调 M2 已交付的那一批函数：解析 / 形状走 `include::parse_entry_file`（与 Include 读链**同一份外壳**）、选项校验走 `validate_options`、patch 层叠走 `apply_patches`（L13 的 `apply_entry_patches` 是它的再导出）、id 分配走 `ensure_ids` / `ensure_insert_ids`、group 子项读 `group_children`、include 行的配置读 `IncludeConfig::validate`；本模块不写第二份 patch 层叠 | `l13_b1_compose_reuses_the_single_patch_algorithm` | 源码断言（compose 里没有 `fn apply_patches`、`patch.rs` 只有一处定义、`parse_entry_file` 只有一处定义且 Include 的 `parse_content` 委派给它）+ 行为断言（compose 的 `config` 与手工跑一遍同一套函数逐值相等） |
| L13-B2 | 「不启动树就能看到生效配置」；输出不承诺字节稳定，但必须与 mount 结果一致 | 落地 | `compose_entry(store, base, root) -> Result<Composition, ComposeError>`：不建 `Context`、不 spawn fiber、不 resolve 名字、只调 `FileStore::read`；`Composition { entries, root, files, warnings }` 的 `entries` 前序打平、`id` 用与挂载树 `EntryTree::SEP` 同一套拼接规则（只有跨 include 子树边界才加前缀）、`config` 是该 include 的 patch 层按序叠完的生效值、`disabled` 沿父链求或；与 `tree.create` → `tree.entries()` 的**对拍**就是判据（AC-12），fixture 全用显式 id | `l13_b2_composition_matches_the_mounted_tree`、`compose_only_reads_through_the_file_store_and_resolves_nothing`、`compose_is_idempotent_apart_from_anonymous_ids`、`compose_output_shape_matches_the_model`、`compose_rejects_a_row_whose_id_is_its_own_ancestor`、`compose_does_not_expand_a_disabled_include_row` | AC-12：按 id 建表比 `(id, name, config, disabled)` 四列逐项相等（patch 插入的行 / include 里的行 / group 子行都在表上）；另断言只读（写次数 0）、幂等、输出形状与 `origin` 三支 |
| L13-B3 | dsh 的 dump 原样输出 `!!js` 节点并附 `# == 来源注释` | 落地（D9） | 不做表达式：遇 `!!js` **返回 `Err`**（`ComposeError { code: config.expression_unsupported, path, location, issues }`，`location` 是 1 基行列），**不返回 `Composition`**；来源标注用 `ComposedEntry.origin`（`EntryOrigin::{File, Patch{index}, Embedded{index, key}}`），不进输出文本 | `l13_b3_expression_is_rejected_with_a_location` | AC-13：码 + `path` + `location` 行列 + 「没有产出结果」（走 `Result` 的 `Err` 支） |

> 已知边界（D-M3-13）：**匿名行的 id 由导出期分配**（`ensure_ids`），与挂载期的 `AnonymousIds` 复用表不保证相同 —— 这类行进 `Composition.warnings`（`assigned at export time`），AC-12 的 fixture 只用显式 id。递归只认 `cordis:include` 这一个名字（D-M3-12：导出不调 `PluginResolver`）；include 递归成环 → `loader.compose_cycle`（M3 的加性错误码）。树侧的「一行的局部 id 撞上自己的祖先 group 行」这条拒绝条件也复刻了（`is_own_ancestor` → 挂载报 `TreeError::AlreadyExists`、导出报 `loader.entry_invalid`）；`ComposeError` 不另开 `stage` 字段，机读的 `stage` 写在 `issues` 每条前面的 `stage=read:` / `stage=parse:` / `stage=validate:`。**生效 disabled 的 `cordis:include` 行不递归**（挂载侧那条 entry 的载体插件不被装配 —— `Entry::init` 先看 `disabled()` —— 所以它不读文件、不建子树）：导出照样不读、不展开，那一行自己仍在表里且 `disabled = true`，它文件里的行一行都不在 `entries` 里、那个文件也不进 `files`、它的 `patches` 不跑（没有未命中告警）；「沿父链 disabled」（include 行挂在一个被 disable 的 group 下面）同样算。对拍的 fixture 含这一条形状（`loader:offinc`）。

### M5 · 服务名口径（2 条）

> 落点与判据：契约 §1 第 7 条（服务键按字面比较、不做归一、不保留兼容层，`docs/embedding-contract.md`）与迁移说明 `docs/migration.md`；上游 U5 / P19 / U6 的处置见 §5，上游 2 个 spec / 8 条用例的逐条映射见 `docs/test-baseline.md` §4.22。两行**都是「落地」**，各有一条具名用例，不进豁免。

| 编号 | 账本里的 dsh 行为 | 处置 | Rust 侧的可观察结果 | 用例 | 判法 |
| --- | --- | --- | --- | --- | --- |
| K2-B1 | 服务名按字面比较、不归一：a.b 与 a:b 是两个服务，旧写法不解析到新名（P19 的反向） | 落地 | 注册 / 查询 / 依赖解析 / isolate / intercept 都用原样字符串作键；a.b 与 a:b 可并存；没有归一入口 | `k2_b1_service_names_are_compared_literally` | 断言并存互不解析、依赖按字面、作用域表按字面 |
| L4-B1 | entry 的 isolate / intercept 键按字面（上游 P19 在 loader isolate 里归一） | 落地 | entry 的 isolate / intercept 表键是服务名原样字符串，a.b 的表项不影响 a:b | `l4_b1_entry_scope_keys_are_compared_literally` | 两条 entry 各提供 a.b / a:b，只 scope 自己那一份 |

## 10. Tier 2（Wasm）语义对拍

> 来源：技术方案 v1.1 §10.1 的语义对拍账本（W-01–W-17 共 17 行；W-15 / W-16 / W-17 是 v1.1 新增行，两条「不可表达」的边界行照方案保留）。处置三态：**同**（可观察结果与原生一致）/ **形态替换**（表达方式不同、语义等价，差异写在行里）/ **不可表达**（边界，触发 K-1）。
>
> 本节 17 行按方案 v1.1 §10.1 **原文照录**（列名与单元格文字同方案）；行内出现的 §1.3.2 / §8.5 / §1.3.3 等都是**方案**的节号，不是本文档的节号（本节自身编号 §10 只是与方案 §10 同号，两套节号不要互指）。
>
> 「判定」列登记每条行为的具名用例编号（W-M4-xx）；W-16 / W-17 是「不可表达」的边界行，判定列按方案写「无」并标明落点。缺项由 `scripts/check-wasm-parity-items.sh` 判：本节的 17 行每行都要有具名 `#[test]` 用例（W-M4-xx → 以 `w_m4_xx_` 开头的用例名；判定列为「无」的 W-16 / W-17 按行号要求 `w_16_` / `w_17_` 前缀的边界用例），缺项 0 才算齐（方案 §10.1「每条都要有一条具名用例，缺项 0」）。

| 行 | 行为 | 原生基线 | Wasm 落法 | 处置 | 判定 |
| --- | --- | --- | --- | --- | --- |
| W-01 | 生命周期：激活四阶段、重复激活重走一遍 | `apply` 一次；重激活重跑 `apply` | `init` + `configure` + `start` 在 `apply` 里各一次；`stop` 由 effect 触发；重激活重新实例化 | 同 | W-M4-01、W-M4-11 |
| W-02 | 依赖就绪：缺依赖 `Pending`，就绪后自动激活 | `inject` 声明 | `inject()` 由组件 import 的服务接口生成（v1.1） | 同 | W-M4-11 |
| W-03 | 激活失败 → `Failed`，错误可读 | `apply` 返回 `Err` | `apply` 返回带 `wasm.*` 码的错 | 同 | W-M4-06、W-M4-11 |
| W-04 | 服务提供：注册成 effect；同 label 重复 provide 报错 | `ctx.provide` | 类型化代理走 `ctx.provide`、动态接口走 `ctx.provide_named`（内核里是同一条 effect） | 同 | W-M4-02、W-M4-11、W-M4-13 |
| W-05 | 服务消费：`get` 一次绑定；提供方退役触发依赖方收敛 | `ctx.get` + 收敛 | 类型化绑 `Rc<dyn Trait>`；动态绑转发函数；收敛触发重新激活 | 同 | W-M4-02、W-M4-07、W-M4-13 |
| W-06 | 宿主事件 → 插件：同步派发、按注册序 | `ctx.on(Hook::plain)` | 同一 `ctx.on`，载荷编成 WIT 变体 | 同 | W-M4-03（已落） |
| W-07 | 插件事件 → 宿主：同步 emit | `emit` 五种派发、可选 `Filtered { ctx }` | `ctx.emit(..., Unfiltered)`；只支持 plain 监听，不参与 `serial` / `bail` / `waterfall` 的返回值协商 | 形态替换（差异：无协商、无过滤） | W-M4-03（已落） |
| W-08 | 重入：同一个插件被自己触发回调 | 嵌套执行 | 同实例重入排队（FIFO），最外层桥接返回前 drain | 形态替换（差异：谁先跑，见 §1.3.2） | 行为已落（T7 的 w_m4_03_ 边界用例）；判定用例 W-M4-11（w_m4_11_）在 T10（共享集不含嵌套断言） |
| W-09 | 事件载荷类型 | Rust 类型 | WIT 变体（编译期事件表） | 形态替换（新增事件要重编宿主） | W-M4-03（已落） |
| W-10 | 清理：登记即 effect、逆注册序、各一次 | `ctx.effect` + LIFO | 1:1 宿主 effect + `run-effect` | 同 | W-M4-04、W-M4-11 |
| W-11 | 失败隔离：一个插件失败不波及别的；失败实例的资源按归属清 | 内核 effect 归属 | 同（trap → fiber `Failed`，走 §8.5） | 同 | W-M4-06、W-M4-07（已落） |
| W-12 | 宿主认识的服务接口才能给**原生**消费者用（原生侧要类型，加接口仍要重编宿主）；服务函数统一 `result<_, string>` | 任意 Rust trait 签名 | 宿主绑定表 + 类型化代理（类型化路径） | 形态替换（Tier 2 的固有差别，§1.3.3） | W-M4-02 |
| W-13 | 定时器：挂当前 `ctx` 的 effect；取消幂等 | `TimerService` | `TimerPort`（宿主用 `TimerService` 实现） | 同 | W-M4-05（残留 0） |
| W-14 | 日志：走同一个门面与阈值 | `Logger` | `ctx.logger("wasm")` | 同 | W-M4-12（终端输出） |
| W-15 | 服务接口由插件定义、宿主不参与（定义包 / 实现包 / 消费包拆开，v1.1） | dsh：TS 接口 + 抽象类，宿主不认识 | 动态桥：按接口全名匹配，激活期比类型 | 形态替换（免重编宿主；类型检查挪到激活期、只能传值） | W-M4-13（已落） |
| W-16 | 跨插件的活对象（resource 句柄） | 传对象引用 | 不可：resource 是 Store 作用域的 | 不可表达（边界，装载前拒） | 无（`wasm.interface_unsupported`）（已落） |
| W-17 | 同步回调链 A→B→A（把回调传下去、对方立刻回调） | 允许（同步嵌套） | 不允许：wasmtime 组件重入检查；改建走事件 / 定时器 | 不可表达（边界，返回 `err`） | 无（账本登记）（已落） |

**共享用例集（AC-11 的那「同一组」）就是 W-01–W-14 的 14 条行为**，其中 W-01 / W-04 / W-05 / W-06 / W-10 / W-11 六条是「原生形态 + 动态形态」成对跑的；两条原生用例与两条 guest 用例的断言逐条比对，一致才算通过。**共享集是否包含同实例重入（W-08）的嵌套断言由 U-M4-04 定（已按默认结案：不含，差异记账本）；W-15–W-17 是 v1.1 新增的 Wasm 专属行，不进「原生/动态成对跑」的共享集**——它们是 dsh 与 Wasm 的固有差别，不是实现差异。

**缺项门禁**：`bash scripts/check-wasm-parity-items.sh` 从本节抽 17 行的判定列编号（W-M4-xx），与 `crates/` 下的 `#[test]` 具名函数做差集；W-01–W-17 十七行**全部有具名用例（缺项 0）**，门禁已接进 CI 的 `lint` job 与 `make check-wasm-parity`（2026-12-23，T10 补齐 `w_m4_11_` 之后判绿）。W-M4-11 的 14 条原生 / 动态对拍用例在 `crates/cordis-wasm/tests/parity.rs`（W-01–W-14 各一条：W-01 / W-04 / W-05 / W-06 / W-10 / W-11 六条成对跑，W-07 / W-08 / W-09 / W-12 按账本登记断形态替换，W-02 / W-03 / W-13 / W-14 同为「同」行逐条比对）。
