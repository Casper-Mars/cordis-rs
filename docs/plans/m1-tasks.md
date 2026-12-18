# M1 开发任务拆解计划（v2，经一次自审修订）

> 输入：技术方案 v1.3（`docs/tech/m1-kernel-design-v1.1.md`；设计已与 M1 卡 1–5 实现对齐）· roadmap v0.4 · issue #2（9 项）
> 状态：已实施并验收通过（M1 五张卡全部完成，2026-12-18）；本文件是拆解计划（人读版），实施与合并状态以 `docs/roadmap.md` §11 为准；平台侧以 breakdown 卡的 JSON 为准（本文件与 JSON 内容一致）。
> 口径：一个任务 = 一个可独立验收的交付结果；不写文件名、函数名、提交顺序；不写排期与人日。
> 修订（2026-12-18）：§2 第 8 条按 Leader 裁决改准（S-STATE-01–06 全归卡 1；卡 3 的 DI 收敛用例归 S-SVC 组）；§1 卡 3 行同步；其余不变。

## 1 任务表（5 个）

| seq | 任务 | 依赖 | 覆盖契约 | 覆盖 parity | 验收用例 |
| --- | --- | --- | --- | --- | --- |
| 1 | cordis-core 对象模型：Context 树、Fiber 六态、Effect 与 inject | — | API-1、API-3、API-4、API-6、API-7、API-8、API-17 | K1–K7、K12、K13（门面）、K16 | T-LIFE-01–06、10；S-STATE-01–06；S-SCOPE-01–05；S-REENTRANT-01–02；S-FAIL-01/04 |
| 2 | EventBus 与 internal 事件契约（含把内核发射点接上） | 1 | API-5 | K8、K9 | S-EVT-01–08；T-LIFE-07/08/09/11 |
| 3 | ServiceRegistry 与依赖收敛（DI 端到端） | 1、2 | API-2 | K2、K3 | S-SVC-01–06（DI 收敛用例归本组，不用 S-STATE-04/05） |
| 4 | 单线程执行器、RuntimeHandle 与日志 sink 接线 | 1、2 | API-9、API-10、API-11 | K4、K13 | S-EXEC-01–03；S-FAIL-02 |
| 5 | hello plugin 与 M1 端到端验收 | 1–4 | API-1–API-11、API-17 综合 | 全部 M1 条目 | 示例四件事 + 全量回归 |

依赖图：

```text
1 ──▶ 2 ──┬──▶ 3 ──┐
          └──▶ 4 ──┴──▶ 5（示例 + 全量回归）
```

- 3 与 4 在 2 之后可以并行（一个改服务面，一个改执行器与日志面，不争同一个接口）。
- 用例归属：T-LIFE 11 条全有主（1 拿 01–06、10；2 拿 07、08、09、11）；S-API-01 拆进每张卡各自的签名用例。

## 2 自审记录（2026-12-17，本版修了什么）

第一版（6 个任务）自审发现以下问题，本版已改：

1. **依赖错**：T-LIFE-09（teardown 通知失败被隔离）、T-LIFE-11（internal/plugin 期间父 dispose 等子 fiber）考的是 `internal/plugin` 派发，却被放进了没有事件总线的卡 2 → 该卡无法独立验收。改：两条搬到事件卡（现卡 2）。
2. **依赖错**：S-FAIL-02 要 logger + `internal/status`，原卡 5（执行器）的依赖里没有事件卡。改：执行器卡依赖加事件卡。
3. **发射点在谁身上没说清**：`internal/plugin` / `status` / `commit` 是 fiber 发的，原方案把它们默认算给 fiber 卡 → 又回到卡 2 需要事件。改：对象模型卡只断言 state / error；事件卡负责把发射点接上（含 `internal/update` 的 waterfall 与 veto、`internal/config` 接进配置解析）。
4. **按技术分层切了类型**：原卡 1 把 FiberState、ServiceKey、Inject、事件描述符都塞进「公共类型」。改：类型跟语义走——FiberState / Inject 归对象模型卡，事件描述符归事件卡，ServiceKey 归服务卡。
5. **Logger 放错卡**：fiber 失败要 `logger.error`，门面却在执行器卡。改：Logger 门面进对象模型卡；执行器卡只接 sink 与 `log_level`。
6. **漏项**：`getEffects()` 诊断树、fiber 的 name 推导、在已 dispose 的 fiber 上 plugin 报错、激活时 Config 校验（`config.invalid`）、「`ctx.get` 不走 `internal/get`（M2 loader 才接）」这条口径，上一版都没写。补进对应卡。
7. **Context 与 Fiber 合卡的理由**：context 节点持有 fiber、fiber 持有 effect 栈，拆开必须给对方留桩，属技术分层。按合并测试（能否一次验收）合并成一张「对象模型」卡。
8. **S-STATE 归属（已按 Leader 裁决改准）**：设计 §2.1 曾把 DI 的验证用例写成 S-STATE-04/05，而设计 §10.1 的 S-STATE 内容是六态矩阵 / 被取代的激活 / Failed 只能 update 恢复 / restart-dispose / 根 fiber 的 dispose==restart / await 重抛，没有 DI 收敛用例。**裁决**：S-STATE-01–06 全部归卡 1（内容按设计 §10.1 该组条目按序编号）；卡 3 的 DI 收敛用例归 S-SVC 组，不用 S-STATE-04/05。§1 卡 1 行保持 S-STATE-01–06，卡 3 行的用例归属同步改准；设计文档 §2.1 / §3 的 DI 验证列也不再引用 S-STATE-04/05。

## 3 集成点

- 每张卡带自己那张 API 的签名编译用例，合起来就是契约 v1.2 的 M1 面（API-1–API-11、API-17）；对象模型卡把 `missing_docs` 门禁立起来，后续卡必须合规。
- 测试驱动：卡 1–3 用实现 `LocalSpawner` 的最小驱动（`LocalPool`）跑，不依赖卡 4；卡 4 起才切到 tokio current_thread + LocalSet。
- 退出条件（roadmap §3）：T-LIFE-01–11 全绿；hello plugin 能声明依赖、提供服务、监听事件、卸载清理。

## 4 不在这 5 张卡里

- Host Ports（含 Storage/SQLite）、引擎协议 facade、session / turn / approval：已随 D14 从 M1 撤出。
- 配置两段式 / volatile / loader：M2；timer / logger-console / hmr：M3；wasm 后端：可选扩展。
- `spawn_blocking`：只在方案 §11.1 A-3 的假设被推翻时加（M3 首见）。
- `cordis-sdk` derive 宏：M1 不交付。
