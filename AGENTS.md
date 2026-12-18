# AGENTS.md — cordis-rs

> 面向在本仓库工作的 AI 编码代理与开发者。**先读这一份**，再翻设计文档与 wiki。
> 事实源：内核语义以 `docs/` 为准，已落地的接口与行为以 `crates/cordis-core` 与
> `crates/cordis-runtime` 的代码 + 测试为准（M1 卡 1–4 已合入 `feature/cordis-rs-2`，卡 5 的 hello 示例在本卡 PR，见 §5）。

## 1. 这是什么

用 Rust 重写 **deepseek-harness 所用 Cordis V4**（`vendor/cordis` + `vendor/loader` + 自带插件 include / group / timer / hmr / logger-console）的全部核心能力。**不是重写 dsh**（D14）。

- 不是逐行翻译 JS Cordis，不兼容现有 JS 插件。
- 单线程逻辑内核（tokio current_thread + LocalSet）+ 两级插件模型（Tier 1 原生 Rust / Tier 2 可选 Wasm Component）。
- 交付形态是一个可嵌入的 Rust 内核库；**不含** dsh 产品层（agent / session / preset / Host Ports / 引擎协议 facade / 外壳）——那些不在本项目范围（见 `docs/roadmap.md` §8）。
- 动态插件运行时与插件分发是**可选扩展**，不是里程碑（见 `docs/roadmap.md` §6 / §7）。

## 2. 目录结构

| 路径 | 职责 |
|---|---|
| `docs/technical-design.md` | 技术方案（17 章） |
| `docs/plugin-distribution.md` | 插件构建-发布-安装（Wasm Component） |
| `docs/embedding-contract.md` | 内核库 API 最小契约（v1.1，只含 cordis-v4） |
| `docs/embedding-compatibility.md` | 后置背景：外壳-协议-内核 + Host Ports（不在目标） |
| `docs/roadmap.md` | 路线图 v0.3：M0–M3 + 可选扩展（目标 = cordis-v4） |
| `wiki/` | 知识层：改哪儿 / 别碰哪儿 / 为什么。入口 `wiki/index.md`；锚点 `路径#符号`，`make lint-wiki` 校验 |
| `scripts/lint-wiki.sh` | wiki 自检脚本 |
| `crates/cordis-core/` | 内核 crate（对象模型 + 服务表 + 事件总线）：`src/` 12 个模块 + `tests/` **13 个用例文件**（api_signatures / effect_lifecycle / events / failure_isolation / fiber_state / internal_events / liveness / ownership / plugin_events / reentrant / scope / services / waits）+ `tests/support/` 测试驱动（实现 `LocalSpawner`）：行为基线 T-LIFE-* / S-*、签名用例、句柄释放与驱动不变量（M1 第 1–3 张卡） |
| `crates/cordis-runtime/` | 执行器 crate（`src/` 3 个模块 + `lib.rs`）：`Runtime` / `RuntimeBuilder` / `RuntimeHandle`（API-9、API-10）、`RuntimeConfig`（API-11）、Logger 门面的 sink 接线与 `log_level` 阈值（本仓库唯一依赖 tokio 的地方）；`tests/` 4 个用例文件（api_signatures / exec / logging / hello）+ `tests/support/`（M1 第 4、5 张卡） |
| `crates/cordis-runtime/examples/hello.rs` | **hello plugin 示例**（AC9）：一份 hello plugin 定义（声明依赖 `hello.formatter` / 提供 `hello.greeter` 服务 / 监听 `hello/ping` 事件 / 卸载清理 effect）+ `run()` 走完「建 Runtime → 装载 → 补依赖 → 触发事件 → 卸载 → 关 Runtime」；`cargo run -p cordis-runtime --example hello` 打印观察面；`tests/hello.rs` 用 `#[path]` 收它进来做断言（卸载后监听 0 条、effect 清空、服务退出表、清理闭包写了日志） |
| `Makefile` / `rust-toolchain.toml` / `.github/workflows/ci.yml` | 人用的 make 入口、工具链 pin、CI（lint / test 两个 job） |
| `AGENTS.md` | 本文件：Agent/贡献者导航与规则 |

## 3. 常用命令

**agent 直接跑 cargo**（cargo 只在项目开发容器里，容器里没有 make，也不需要它）：

```bash
docker exec -e CARGO_TARGET_DIR=/target -w /work/<worktree 相对 repos 的路径> dsh-cordis-rs-dev bash -c '<cmd>'
```

```bash
cargo fmt --all -- --check                              # 风格门：rustfmt 默认风格（仓库不放 rustfmt.toml）
cargo clippy --workspace --all-targets -- -D warnings   # lint 门：warning 也当红
cargo doc --workspace --no-deps                         # 文档门：rustdoc 断链会红
cargo build --workspace                                 # 构建两个 crate 的 lib 单元（拒绝项：`missing_docs` / `missing_debug_implementations` / `forbid(unsafe_code)`，见本文件 §3 末尾）；示例与测试不在这条里编
cargo build --workspace --all-targets                   # 连示例与测试一起编译（hello 示例的编译面就是这条；`cargo test --workspace` 也会编它）
cargo test -p cordis-core                               # 行为基线（T-LIFE-* / S-*）、签名用例（API-*）、句柄释放（ownership）与驱动不变量（liveness）
cargo test -p cordis-runtime                            # 执行器（S-EXEC / S-FAIL-02）、签名用例与 hello plugin 示例测试
cargo test --workspace                                  # M1 全量回归：core + runtime 的用例与 doctest
cargo run -p cordis-runtime --example hello             # hello plugin 示例：装载 → 触发事件 → 卸载 → 打印清理观察面
cargo tree -p cordis-core -e normal                     # 依赖边界：只有 std + futures trait + serde_json，无 tokio / 异步运行时 / HTTP
make lint-wiki                                          # docs/wiki/*.md 与 wiki/index.md 锚点存活（agent 容器里直接跑，不需要 toolchain）
git log --oneline -10
```

工具链：`rust-toolchain.toml` 固定 channel 与 clippy / rustfmt 组件，MSRV 记在
`[workspace.package].rust-version`。CI 在 `.github/workflows/ci.yml`（`lint` job：rustfmt /
clippy / doc / `make lint-wiki`；`test` job：build / test），在 push 到 main 与 pull_request 上触发，
工具链由 `rust-toolchain.toml` 驱动（workflow 里不写版本号）。

**`Makefile` 是给人用的**（`make build` / `test` / `fmt` / `fmt-check` / `clippy` / `doc` /
`lint` / `ci` / `lint-wiki`；`lint` = wiki + fmt-check + clippy + doc，`ci` 再串 build + test），
需要一个有 cargo 的环境；agent 不用它。

工作区：仓库根 `Cargo.toml` 是 workspace，成员为 `crates/cordis-core` 与 `crates/cordis-runtime`
（依赖方向单向：runtime → core）。crate 根开
`#![deny(missing_docs)]`、`#![deny(missing_debug_implementations)]` 与 `#![forbid(unsafe_code)]`；
公开的错误类型（`ErrorCode` / `CordisError`）带 `#[non_exhaustive]`，外部按 `_` 分支匹配、
用 `CordisError::new` 构造。

执行器：`cordis-core` 只声明 `LocalSpawner` 这一个单方法 trait，不带执行器也不带驱动入口；
任务由注入的执行器驱动（`Context::root_with_spawner`）。测试侧的最小驱动在
`crates/cordis-core/tests/support`（实现 `LocalSpawner`），`cordis-runtime` 接 tokio current_thread + LocalSet。

## 4. 设计不变式（别碰）

1. **单线程逻辑运行时**：Context/Fiber/Registry 状态 `!Send`；并行靠多 Runtime，不改共享并发。
2. **Effect 归属**：按 generation 拥有；卸载先关闭注册门 → LIFO 清理 → 等异步清理；卸载期注册失败。
3. **配置两段式**：惰性求值（inject 就绪后）+ volatile 不 remount。
4. **动态后端隔离**：内核只依赖 `PluginLoader`；移除 Tier 2 仍可编译运行。
5. **不逐行翻译 JS**：不实现 Proxy/GC/`this`/模块缓存；不让 JSON/.so 做主干。
6. **内核不认宿主能力**：LLM / Storage / Workspace / ToolExecutor / ApprovalPolicy / Secrets / Telemetry / Clock 都不进内核（Host Ports 属 dsh 产品层，已后置）；内核与内核插件不得直接调 `std::fs` / `std::process` / HTTP。

## 5. 当前阶段与工作方式

- M0 已完成（2026-12-17）：产出 `docs/parity.md`、`docs/test-baseline.md`、`docs/embedding-contract.md`。
- M1 五张卡：卡 1–4 已合入 `feature/cordis-rs-2`（逐卡 PR），卡 5（hello 示例与全量回归）在本卡 PR `task/m1_dev_hello` —— 合并前 base 侧还没有 hello 示例：
  1. 对象模型（Context 树 / Fiber 六态 / Effect / inject / Plugin / Config / Logger / `LocalSpawner`）— `task/m1_dev_core`（PR #9）；
  2. 事件总线与 `internal/*` 事件契约 — `task/m1_dev_events`（PR #11）；
  3. 服务注册表与 DI 收敛（`provide` / `get` / `service` / `ServiceKey`）— `task/m1_dev_service`（PR #12）；
  4. 单线程执行器 `Runtime` / `RuntimeHandle` 与 Logger sink 接线 — `task/m1_dev_runtime`（PR #13）；
  5. hello plugin 示例（AC9）与 M1 全量回归 — `task/m1_dev_hello`（PR #14，**未合并**：合并前 base 侧还没有 hello 示例）。
- M1 的退出条件（roadmap §3）现在有判据：`cargo test --workspace` 全绿（T-LIFE-01–11、S-*、各卡签名用例）
  + `cargo run -p cordis-runtime --example hello` 能声明依赖、提供服务、监听事件、卸载清理。
- 2026-12-17 边界收口（D14）：目标收回到 cordis-v4，里程碑与 issue 已重审（`docs/roadmap.md` §12）。
- 未决问题见 `wiki/decisions.md`（Open 区）；未确认前不要按猜测写实现。
- 改设计/路线图/分发方案时：同步改 `docs/*.md`，再改 `wiki/` 对应页；新 wiki 页必须登记到 `wiki/index.md`。
- 决策确认后从 Open 移到 Decisions（写日期 + 出处）。
- 本仓库 wiki 规则参考 `echuan` 项目：`wiki/` 小写、`wiki/index.md` 双向索引、锚点用符号不用行号、`make lint-wiki` 门禁。

## 6. 提交

- Conventional Commits，正文中文：`docs: ...` / `feat: ...` / `fix: ...`
- 一个提交只做一件事；删除旧文档与新增替代文档可同一提交说明清楚。

## 7. 相关链接

- Feishu 技术方案：https://www.feishu.cn/docx/POsfdPTyno2ICtxrNMBcji8pn9g
- GitHub：https://github.com/Casper-Mars/cordis-rs （private）
