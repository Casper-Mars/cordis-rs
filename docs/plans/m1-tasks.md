# M1 开发任务拆解计划

> 输入：技术方案 v1.1（`docs/tech/m1-kernel-design-v1.1.md` @ `a72580f`）· roadmap v0.3 · issue #2（9 项）
> 状态：待实施；本文件是人读版，平台侧的任务以 breakdown 卡交付的计划 JSON 为准。
> 口径：一个任务 = 一个可独立验收的交付结果；验收用例编号取自方案 §10.1；不写文件名、函数名与提交顺序；不写排期与人日。

## 1 任务表

| seq | 任务 | 依赖 | 覆盖契约 | 覆盖 parity | 验收用例 |
| --- | --- | --- | --- | --- | --- |
| 1 | cordis-core 公共面与 Context 作用域（含 K16 文档门禁） | — | API-1、API-7、API-17 | K1、K2、K12、K16 | S-SCOPE-01–05 + 签名用例 |
| 2 | Fiber 六态与 Effect 语义 | 1 | API-3、API-4、API-6 | K3、K4、K5、K6、K7 | T-LIFE-01–06、09–11；S-STATE-01–06；S-REENTRANT-01–02；S-FAIL-01/04 |
| 3 | EventBus 与 internal 事件契约 | 2 | API-5 | K8、K9 | S-EVT-01–08；T-LIFE-07/08 |
| 4 | ServiceRegistry 与服务收敛 | 2、3 | API-2 | K2、K3 | S-SVC-01–06 |
| 5 | 单线程执行器、RuntimeHandle 与 Logger 门面 | 1、2 | API-8–API-11 | K4、K13 | S-EXEC-01–03；S-FAIL-02 |
| 6 | hello plugin 与 M1 端到端验收 | 1–5 | API-1–API-11、API-17 综合 | 全部 M1 条目 | 示例 + 全量回归（T-LIFE 11 条 + 各 S-*） |

用例归属：S-API-01 拆进每张卡（各自 API 的签名编译用例），合起来即契约面签名一致；T-LIFE 11 条全部有主：01–06、09–11 归卡 2，07、08 归卡 3。

## 2 依赖图

```text
1 ──▶ 2 ──▶ 3 ──▶ 4 ──┐
      │               ├──▶ 6（示例 + 全量回归）
      └──▶ 5 ─────────┘
```

- 卡 3 与卡 5 在卡 2 之后可以并行（一个改事件面、一个改执行器与运行时面，互不争接口）。
- 卡 4 等卡 3（服务通知要走 `internal/service`）。
- 卡 6 是 M1 的退出条件，依赖前面全部；它同时承担一次全量回归，作为验收步骤，不单独开卡。

## 3 集成点

- 每个任务都必须带上自己那张 API 的签名编译用例；到卡 6 时合起来就是 `docs/embedding-contract.md` v1.1 的 M1 面（API-1–API-11、API-17）。
- 测试驱动：卡 1–4 用实现 `LocalSpawner` 的最小驱动（`LocalPool`）跑，不依赖卡 5；卡 5 起才用 tokio current_thread + LocalSet。
- 退出条件（roadmap §3）：T-LIFE-01–11 全绿；hello plugin 能声明依赖、提供服务、监听事件、卸载清理。

## 4 不在这 6 张卡里

- Host Ports（含 Storage/SQLite）、引擎协议 facade、session / turn / approval：已随 D14 从 M1 撤出。
- 配置两段式 / volatile / loader：M2；timer / logger-console / hmr：M3；wasm 后端：可选扩展。
- `spawn_blocking`：只在方案 §11.1 A-3 的假设被推翻时加（M3 首见）。
- 不写 `cordis-sdk` derive 宏（M1 不交付）。
