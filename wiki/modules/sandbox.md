# 模块页：沙箱接缝与平台后端（P1 · dsh-core）

> P1-07（issue #94）：本页是 `dsh-core` 的 **`sandbox` 模块**（**7 个文件**：`mod` / `values` / `provider` /
> `roots` / `diagnostics` / `escalation` / `bwrap`）与它的平台后端 **`sandbox_local`**（**2 个文件**：`mod` / `profiles`）。
> 接缝面是「模式 / runner 闭集 + `SandboxProvider` trait + roots 三个函数 + 三个诊断函数 + 升级词汇 → bwrap profile」；
> 平台后端是「按平台选 runner + 拼 argv + 方言 / 失败规则表」。fs 接缝与围栏见 [fs](fs.md)；
> 策略服务见 [sandbox-policy](sandbox-policy.md)。
> 行为项账本在 [docs/parity-p1.md](../../docs/parity-p1.md) 的 **P107 组 72 行**（B1–B72；本页覆盖 B34–B53），
> 差集门 `scripts/check-p1-parity-items.sh`（`EXPECTED_TOTAL=257`），逐条断言落在 `p107_sandbox`（B34–B44）
> 与 `p107_sandbox_local`（B45–B53）两个测试目标里。

## 改哪儿

| 要改的东西 | 落点 |
| --- | --- |
| 值层：`SandboxMode`（3 值）/ `ConfinedSandboxMode`（2 值）/ `SANDBOX_RUNNERS`（4 值闭集）/ `SandboxEnforcement` / `RunnerFailureRule` / `SandboxPolicy` / `SandboxExecutionPolicy` / `ConfinedArgv` / `SandboxFault` / 8 个 `SandboxErrorCode` / 四种错误类型（`SandboxUnavailableError` / `SandboxPreparationError` / `SandboxInvalidRootError` / `SandboxEscalationError`） | `crates/dsh-core/src/sandbox/values.rs#SandboxMode`（闭集 `crates/dsh-core/src/sandbox/values.rs#SANDBOX_RUNNERS`；策略 `crates/dsh-core/src/sandbox/values.rs#SandboxPolicy`；不可用错 `crates/dsh-core/src/sandbox/values.rs#SandboxUnavailableError`） |
| 接缝 trait `SandboxProvider`（`confine` / `describe`）+ 服务键 `SANDBOX`（`sandbox`） | `crates/dsh-core/src/sandbox/provider.rs#SandboxProvider`（键 `crates/dsh-core/src/sandbox/provider.rs#SANDBOX`） |
| 三类可写根：`canonical_path` / `workspace_writable_roots` / `writable_roots` | `crates/dsh-core/src/sandbox/roots.rs#canonical_path`（`crates/dsh-core/src/sandbox/roots.rs#workspace_writable_roots` / `crates/dsh-core/src/sandbox/roots.rs#writable_roots`） |
| 三个诊断函数：`classify_runner_failure` / `matches_signature` / `is_runner_spawn_failure` | `crates/dsh-core/src/sandbox/diagnostics.rs#classify_runner_failure`（`crates/dsh-core/src/sandbox/diagnostics.rs#matches_signature` / `crates/dsh-core/src/sandbox/diagnostics.rs#is_runner_spawn_failure`） |
| 升级词汇：`WIDER_MODES` / `ESCALATION_TARGETS` / `validate_escalation_args` / 三条模型可见文案 / `ESCALATION_SCHEMA_FIELDS` / 4 个升级码 | `crates/dsh-core/src/sandbox/escalation.rs#WIDER_MODES`（`crates/dsh-core/src/sandbox/escalation.rs#validate_escalation_args`；`crates/dsh-core/src/sandbox/escalation.rs#sandbox_denial_marker` / `crates/dsh-core/src/sandbox/escalation.rs#escalation_hint_marker` / `crates/dsh-core/src/sandbox/escalation.rs#sandbox_permissions_description`；`crates/dsh-core/src/sandbox/escalation.rs#ESCALATION_SCHEMA_FIELDS`） |
| bwrap profile 构造 | `crates/dsh-core/src/sandbox/bwrap.rs#bwrap_profile_args` |
| 平台后端 `LocalSandboxProvider`（`confine` / `describe` / 平台链 / 方言与失败规则表）+ 插件 `sandbox-local` | `crates/dsh-core/src/sandbox_local/mod.rs#LocalSandboxProvider`（平台链 `crates/dsh-core/src/sandbox_local/mod.rs#platform_chain`；配置 `crates/dsh-core/src/sandbox_local/mod.rs#LocalSandboxConfig`；插件 `crates/dsh-core/src/sandbox_local/mod.rs#SandboxLocalPlugin`） |
| Seatbelt profile 文本（`sandbox-exec -p "<SBPL>" --`） | `crates/dsh-core/src/sandbox_local/profiles.rs#seatbelt_profile_args` |
| 行为项账本与例外 | `docs/parity-p1.md#行为项`（§9.7 的 P107 组）、`docs/parity-p1.md#例外与差异`（E1–E26；本页相关 E5 / E6 / E7 / E18 / E21） |

## 平台判定：只认 `std::env::consts::OS` 的拼写（v1.6 §3）

平台判定 = `std::env::consts::OS` 的**拼写**（`linux` / `macos` / `windows` / 其它未知），**不做别名映射**，
**不建 `sandbox::platform` 模块**。`process.platform`（Node）与 `consts::OS`（Rust）是两套词表，同平台的链相同
（linux → `[bwrap]`、macos → `[seatbelt]`、windows → `[]`）；Rust 从不产出 `darwin` / `win32`，折别名 = 再造一份词表。
`darwin` / `win32` / `freebsd` 等一律落空链 ⇒ `confine` 报 `SANDBOX_UNAVAILABLE`（fail-closed，I7）。
平台注入是测试钩子（`LocalSandboxProvider::new_with_platform`，D-P1-07-21），不进公开语义。
**账本 P107-B45 的「可观察结果」按 v1.6 §4**（`linux` / `macos` / `windows` 三个平台；`windows` 的链为空（E6）；
未知拼写（含上游的 `darwin` / `win32`、以及 `freebsd`）同样是空链）。

## 口径要点

- **fail-closed**（I7）：`confine` 要么给 enforcing argv、要么 `Err(SANDBOX_UNAVAILABLE)`，**永不返回未约束的 argv**；
  平台无可用 runner（`windows` / 未知拼写）⇒ `describe` 回 `None`、`confine` 拒。`confine` 只拼 argv、**不 spawn**（spawn 与失败归类在 P1-08）。
- **`confine` / `describe` 不读 `cancel`**（E18）：`SandboxFault` 的 8 码是上游逐字闭集（I13），没有取消码；
  上游 `confine` 首行 `signal?.throwIfAborted()` 抛的是 harness 层的取消。取消的**生效点**在调用方（P1-08 在 `confine` 前与 spawn 前各查一次 `cancel.check()?`，第二次是硬门）。
- **单候选链不探针**：`linux` ⇒ `[bwrap]`（Landlock 不落，E5）、`macos` ⇒ `[seatbelt]`、其余 ⇒ 空链；选择结果**只缓存一次**（`unavailable` 也缓存）。
- **roots 的口径分两份**（§4.4 ⑤）：`workspace_writable_roots`（只 workspace + 追加根，bwrap / Landlock 用）与
  `writable_roots`（再含 `/tmp` 与平台临时目录，Seatbelt 与 fs 围栏用）；两者 `read-only` 时都返回空。
  坏追加根（不存在 / 非目录 / 符号链）⇒ `SANDBOX_INVALID_ROOT` + `Invalid additional writable directory "<as spelled>": <detail>`。
- **`bwrap` 基础段**：`--ro-bind / /` `--dev /dev` `--unshare-pid` `--proc /proc` `--die-with-parent`；
  `workspace-write` 追加 `--tmpfs /tmp` + 每个 root 的 `--bind <root> <root>`；`--` 分隔符后接调用方 argv。
  方言表 `["read-only file system"]`；失败规则 `[{ fatal_signatures: ["bwrap: "] }]`（无退出码门）。
- **Seatbelt**：`sandbox-exec -p "<SBPL>" --`；SBPL = `(version 1) (allow default) (deny file-write*) (allow file-write* (literal "/dev/null"))`
  + 有 roots 时 `(allow file-write* (subpath "<r>") …)`；方言 `["operation not permitted"]`；失败规则 `["sandbox-exec: "]`。
- **升级只落词汇**（E7）：梯子表（`WIDER_MODES` / `ESCALATION_TARGETS`）、`validate_escalation_args` 三条消息逐字、`sandbox_denial_marker` /
  `escalation_hint_marker` / `sandbox_permissions_description` 三条模型可见文案、`ESCALATION_SCHEMA_FIELDS` 三族、4 个升级码；
  **编排 `approveEscalation` 与三语文案归 P1-09**（它才有 `ctx.approval`）。文件系统家族的 `subject` 是 `operation`（不是 `file`）—— P1-13 必须用这一条。

## 别碰哪儿

- **`sandbox` 不 `use` 任何服务模块**（I2）；唯一例外是 `use crate::session::SessionId`（值类型，v1.3 §2）。
- **`sandbox_local` 不 `use std::process`**（P1 不 spawn，I8）、**不 `use std::fs`**、**不 `use` 任何 `fs*` 模块**（I4）；源码断言在 `crates/dsh-core/tests/p107_sandbox_local.rs#p107_b45_platform_chain`。
- **只认 OS 拼写**（v1.6 §3）：别加 `darwin` / `win32` 别名、别建 `sandbox::platform` 模块。
- **不落 Landlock（E5）与 Windows ACL（E6）**：`SANDBOX_RUNNERS` 闭集保留 4 个名字，但链只走 bwrap / seatbelt / 空。
- **`SandboxUnavailableError` 的构造口只吃 confined mode（2 值）**（v1.4 裁定）：`danger-full-access` 在类型上构造不出这条错误（那消息本来就在劝调用方改用 danger-full-access）。
- **追加根校验是四类坏根**（E21，v1.9 §1）：缺失 / 非目录 / 符号链 / **相对拼写一律拒**（`SandboxInvalidRootError`，`detail` 尾句 `relative grants are not accepted`，本仓新写、比上游严、fail-closed）；符号链那条的尾句仍是上游原文 `use the physical directory path "<…>"; symlinked grants are not supported`；别再把它「修」回上游的「相对拼写按 cwd 放行」。
- **8 码闭集**（I13）：沙箱侧不借码表达取消、不加码（要加码走 ADR）。

## 为什么

- **接缝是纯值 + trait + 纯函数**：`sandbox` 谁都能依赖，`fs_sandbox` 读它、`sandbox_local` 实现它而不引入服务依赖。
- **平台后端按「单候选 ⇒ 不探针」写**：P1 的 Linux 链只有 `bwrap` 一个候选（上游的 `landlock` 要 native launcher，E5），
  所以 `confine` 不需要 spawn 任何探针进程 —— `sandbox_local` 由此不碰 `std::process`（I8），
  `probeTimeoutMs` 保留但 P1 不跑探针（E16）。
- **fail-closed 而不是「尽力围」**：无链 ⇒ `SANDBOX_UNAVAILABLE`（`windows` / 未知拼写同），宁可拒也不返回未约束 argv（I7）；
  `SandboxUnavailableError` 的消息逐字（含「refusing to run the command unconfined」与平台提示），是给人与模型看的可用性提示。
- **升级词汇现在定死**：它是本单元拒绝消息与 P1-13 工具面共用的契约（模型可见文案逐字），编排要等 P1-09 的审批服务。
- **口径**：账本 `EXPECTED_TOTAL=257`（P101 29 + P102 22 + P103 39 + P104 29 + P105 33 + P106 33 + **P107 72**，零豁免）；
  §10 例外区 **87 行**（P1-07 的 E1–E26）；`dsh-core` 的测试目标 **105**（P1-07 新增 8 个）；`bash scripts/check-deps.sh` PASS 26。

## 例外（不在 §9 编号里）

P1-07 的二十六条（E1–E26）逐条记在 `docs/parity-p1.md#例外与差异`；本页相关的是：E5（Landlock 档不做）、
E6（Windows ACL 档不做）、E7（`approveEscalation` 编排 + 三语文案不做）、E10（`is_runner_spawn_failure` 判据按 `io::Error::kind`）、
E16（`probeTimeoutMs` 不探针；域是 `u64` 全域，v1.9 §6）、E18（`confine` / `describe` 不读 `cancel`）、E21（相对拼写一律拒、四类坏根）。**P1-07 的 E 编号是它自己那一块的编号**，
与 P1-04 / P1-05 / P1-06 的 E1–E11 / E1–E13 各自独立，引用时看单元。

## 相关

- [文件系统接缝 fs](fs.md)（`FileSystem` trait / 四条钩子链 / `fs_patch` / 本地后端与写围栏）
- [策略服务 sandbox-policy](sandbox-policy.md)（`ctx.sandboxPolicy` 的 `resolve` 产出 `SandboxExecutionPolicy`，喂给 `fs_sandbox` 的围栏）
- 技术方案：`cordis-rs-issue94-P1-07-fs与沙箱策略-技术方案-v1.0.md` + v1.1–v1.9 修订页（冲突以 v1.9 为准）
- 门禁命令：`bash scripts/check-p1-parity-items.sh`、`bash scripts/lint-wiki.sh`、`cargo test -p dsh-core --test p107_sandbox_local`
