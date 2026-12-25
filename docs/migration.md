# 迁移说明（cordis-rs）

> 只记会让既有 Rust 使用方**改代码 / 改配置**的变更；每条写「今天 / 改后 / 使用方要做什么 / 依据」。
> 依据源：`docs/embedding-contract.md`（内核库 API 最小契约）与 `docs/parity.md`（行为基线）。没有变更的里程碑不在此登记。

## M5 · 服务名口径（2026-12-25）

口径落在契约 §1 第 7 条（`docs/embedding-contract.md`）与决策 D20（`wiki/decisions.md`）：**服务键按字面比较、不做归一、不保留兼容层**。上游 e018ed8 的三条本地修改（U5 / U6 / P19）在 Rust 侧的处置如下；内核没有对应面的写「不变」。

| 项 | 今天 | 改后 | 使用方要做什么 | 依据 |
| --- | --- | --- | --- | --- |
| U5（上游 #383：关联名分隔符由点号改冒号） | 服务名是整串字面量，没有「关联名」概念：内核不拆冒号、不拼 a:b，也不从 a 推导 a:b | 不变（内核没有对应面） | 若服务键沿用上游的关联名写法，改用冒号连接（remote.goals → remote:goals、connection.authentication → connection:authentication、uiSession.sessionStatus → uiSession:sessionStatus）；**提供方与依赖方两边一起改** | 契约 §1 第 7 条；`docs/parity.md` §5 的 U5 行 |
| P19（点号到冒号的归一垫片） | 没有归一：a.b 与 a:b 是两个不同的服务 | 仍然没有归一，且明确不保留兼容层：旧写法 a.b 不会解析到只提供 a:b 的提供方 | 把仍写在**服务键位置**的点号改成冒号（受影响面：`inject` / `Inject`、`ctx.get` / `ctx.service` / `ctx.provide`（含 `provide_named`）、`ctx.isolate` / `ctx.intercept`、Loader entry 的 `isolate` / `intercept` 键、Wasm 动态服务接口名）。**没有别名：两边名字必须逐字相等** | 契约 §1 第 7 条；`docs/parity.md` §5 的 P19 行；`docs/parity.md` §9 的 K2-B1 / L4-B1 |
| U6（`on` / `once` 去 boolean 简写） | Rust 的监听入口只收 `HookOptions`（`on` / `once` / `on_with`），没有 boolean 第三参 | 不变 | 无 | `docs/parity.md` §5 的 U6 行；`docs/test-baseline.md` §4.22（U6 不适用 + 既有用例 `prepend_puts_a_hook_in_front_of_its_event` / `s_evt_04_once_runs_exactly_once`） |

### 不用改的（别把这份说明读成「必须全改」）

- **与上游无关的点号名不用改**：自定义服务名（例如本仓库示例的 `hello.formatter` / `hello.greeter`）仍然合法、照旧能查 —— 服务名不校验字符（点号 / 冒号 / 连字符等任意 UTF-8 都合法），内核不改写它们。
- **没有别名**：不会因为「统一改成冒号」而让 a.b 解析到 a:b；提供方与消费方 / 依赖方的名字必须逐字相等。
- Rust 没有 `ctx.<parent>.<child>` 属性链：服务键就是字符串。
- 判断依据：只有上游同名的服务键位置（P19 的垫片覆盖的那几张表）才需要把点号改成冒号，与本仓库自定义的名字无关。

### 为什么

- 依据需求方 2026-12-24 答复：服务键按字面、不归一、不保留兼容层（`wiki/decisions.md` D20）。
- 这条口径由两条具名用例长期钉住：`k2_b1_service_names_are_compared_literally`（内核侧）与 `l4_b1_entry_scope_keys_are_compared_literally`（loader 侧），映射见 `docs/parity.md` §9「M5 · 服务名口径」与 `docs/test-baseline.md` §4.22。
