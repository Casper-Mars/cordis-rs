# 模块页：沙箱策略服务（P1 · dsh-core）

> P1-07（issue #94）：本页是 `dsh-core` 的 **`sandbox_policy` 模块**（**2 个文件**：`mod` / `session_mode`）——
> 策略服务 `SandboxPolicyService`（服务键 `sandboxPolicy`）：config 三字段、`resolve` 四级优先序、
> 会话目录来源（端口 → 头 `cwd` → 配置 root）、两个注册口（`register_writable_root` / `register_execution_mode`，
> **effect 挂调用方 `ctx`**）、`sandbox/mode` 写入面 + `sandboxMode` 投影（v1）+ `sandbox:policy` 运行上下文段。
> 沙箱接缝见 [sandbox](sandbox.md)；fs 接缝与围栏见 [fs](fs.md)。
> 行为项账本在 [docs/parity-p1.md](../../docs/parity-p1.md) 的 **P107 组 72 行**（B1–B72；本页覆盖 B54–B62），
> 差集门 `scripts/check-p1-parity-items.sh`（`EXPECTED_TOTAL=257`），逐条断言落在 `p107_sandbox_policy` 测试目标里。

## 改哪儿

| 要改的东西 | 落点 |
| --- | --- |
| 服务键 `SANDBOX_POLICY`（`sandboxPolicy`）与 `SandboxPolicyService`（`default_mode` / `workspace_root` / `additional_writable_roots` / `resolve` / 两个注册口 / `override_of`） | `crates/dsh-core/src/sandbox_policy/mod.rs#SandboxPolicyService`（服务键 `crates/dsh-core/src/sandbox_policy/mod.rs#SANDBOX_POLICY`） |
| `resolve` 的入参形状与两个注册口 | `crates/dsh-core/src/sandbox_policy/mod.rs#SandboxPolicyRequest` / `crates/dsh-core/src/sandbox_policy/mod.rs#register_writable_root` / `crates/dsh-core/src/sandbox_policy/mod.rs#register_execution_mode` |
| 两个 Rust 侧类型：`ExecutionModeToken`（自增，`ExecutionModeToken::next()`，与 tools 的 `ExecutionToken` 同形不同型）与 `RegisterWritableRootError` | `crates/dsh-core/src/sandbox_policy/mod.rs#ExecutionModeToken` / `crates/dsh-core/src/sandbox_policy/mod.rs#RegisterWritableRootError` |
| 会话目录端口 `WorkspaceDirectoryPort` + 端口键 `SANDBOX_WORKSPACE_ROOT`（`sandboxWorkspaceRoot`，P1-10 提供） | `crates/dsh-core/src/sandbox_policy/mod.rs#WorkspaceDirectoryPort`（键 `crates/dsh-core/src/sandbox_policy/mod.rs#SANDBOX_WORKSPACE_ROOT`） |
| 事件 `sandbox/mode` 写入面（恰一条、非表面、载荷 `{ "mode": … }`，委托变体带 `"source": "delegation"`）+ `set_sandbox_mode` / `set_delegated_sandbox_mode` + `override_of` 的读法 | `crates/dsh-core/src/sandbox_policy/session_mode.rs#set_sandbox_mode`（`crates/dsh-core/src/sandbox_policy/session_mode.rs#set_delegated_sandbox_mode`） |
| `sandboxMode` 投影定义（键 `sandboxMode` / `stateVersion 1` / init `None` = 上游的 `null` / 只认 `sandbox/mode`） | `crates/dsh-core/src/sandbox_policy/session_mode.rs#sandbox_mode_projection` |
| 插件 `sandbox-policy`（配置三字段 + 投影注册 + `ctx.inject(["systemPrompt"], …)` 注册 `sandbox:policy` 段） | `crates/dsh-core/src/sandbox_policy/mod.rs#SandboxPolicyPlugin` |
| 行为项账本与例外 | `docs/parity-p1.md#行为项`（§9.7 的 P107 组）、`docs/parity-p1.md#例外与差异`（本页相关 E14 / E19 / E20 / E25 / E26） |

## 两个注册口的签名（v1.7 §1 定稿）

```rust
impl SandboxPolicyService {
    pub fn default_mode(&self) -> SandboxMode;                       // 部署默认
    pub fn workspace_root(&self) -> &str;                            // 兜底 root（绝对）
    pub fn additional_writable_roots(&self) -> Option<&[String]>;     // 冻结、去重、空 ⇒ None（不含 grants）
    pub fn resolve(&self, request: &SandboxPolicyRequest) -> Result<SandboxExecutionPolicy, SandboxInvalidRootError>;
    // effect 挂在**调用方**的 ctx 上（上游「The calling context owns the effect」；本仓先例
    // `SessionProjectionRegistry::register(&ctx, def)`）：调用方 fiber 卸载 ⇒ grant / 覆盖自动回收。
    pub fn register_writable_root(&self, ctx: &Context, session: &Session, directory: &str)
        -> Result<Disposer, RegisterWritableRootError>;
    pub fn register_execution_mode(&self, ctx: &Context, token: ExecutionModeToken, mode: SandboxMode) -> Disposer;
    pub fn override_of(&self, session: &Session) -> Option<SandboxMode>;
}
pub struct SandboxPolicyRequest<'a> { pub session: Option<&'a Session>, pub mode: Option<SandboxMode>, pub parent: Option<ExecutionModeToken> }

// 两个 Rust 侧的类型（上游是 `Symbol` 与 plain Error）：
pub struct ExecutionModeToken(u64);            // 自增，`ExecutionModeToken::next()`
pub enum RegisterWritableRootError { InvalidRoot(SandboxInvalidRootError), Registration(CordisError) }
```

**`ctx` 是调用方的（不是本服务的）**（v1.7 §1 / §7.7）：effect 挂在调用方 fiber 上，**调用方 fiber 卸载 ⇒ grant / 覆盖自动回收**；
disposer 只删自己那条，会话的 grants 表空了连表一起删（上游同）。这是 Rust 侧对上游 cordis 服务代理的显式补位
（`ctx.sandboxPolicy.xxx()` 里的 `this.ctx` 就是调用方 ctx）—— **不是口径变更**（R3 级）。

## 口径要点

- **`resolve` 的优先序（逐级）**：`request.mode` → `request.parent` 的执行令牌覆盖 → 会话最后一条 `sandbox/mode`（`override_of`）→ `default_mode`。
  测试里可同时让四级在场，断言高者赢、逐级退下来（`p107_b55_resolve_precedence`）。
- **会话目录来源（优先序）**：端口 `SANDBOX_WORKSPACE_ROOT` → `session.header.cwd` → 配置 root；取到后必须绝对且无 NUL，
  否则 `SandboxInvalidRootError`（`subject = "sandbox workspace root"`，`detail = "the Session working directory must be an absolute execution-world path without NUL bytes"`，上游逐字）。
- **`additionalWritableRoots`**：配置 + 该会话已注册的 grant 合并去重后进结果（无则**不带**该字段）；`resolve` 结果在会话调用时带 `session_id`（无会话 ⇒ 不带）。
- **`register_writable_root` 的失败面**（E19）：非法拼写 ⇒ `RegisterWritableRootError::InvalidRoot(SandboxInvalidRootError)`
  （码 `SANDBOX_INVALID_ROOT`，消息 `Invalid additional writable directory "<dir>": the writable directory must be an absolute execution-world path without NUL bytes`，**本仓新写的 detail**）；
  注册门拒绝（调用方 ctx 已 dispose）⇒ `Registration(CordisError)`（`lifecycle.inactive_effect`）。config 路径仍走上游原文（§5.3）。
- **会话级 grants 的键 = `SessionId`**（E20）：上游是 `WeakMap<Session, Map<symbol, string>>`（按会话**对象身份**）。
  resume / fork 产出同 id 的新会话时，旧 disposer 未释放 ⇒ 新会话会**继承旧 grant**（方向是**多给**，不是 fail-closed）；
  P1 无调用方，调用方契约照上游：「resume / fork 之后必须重新登记」。
- **`sandbox/mode` 事件**：一次 `set_sandbox_mode` 恰写一条，`surface` 恒 `None`（I9），不产生任何表面节点；
  按 `EventPayload::Opaque` 落盘，读回时校验键集与取值（非法载荷读回 ⇒ `session.event_envelope`）。
- **`sandboxMode` 投影**：状态类型 = `Option<SandboxMode>`（`ProjectionDefinition<Option<SandboxMode>>`），
  `state_version: Some(1)`、`init` 回 `None`（上游的 `null`）；**没有 schema 槽位**（`wire` 只保形不消费，v1.2 §2）；
  同键二次注册 ⇒ `session.projection_duplicate`（I10）。
- **`sandbox:policy` 上下文段**：名 `sandbox:policy`、`order = PromptContextOrder::SandboxPolicy`（110）、
  `ContextText::Dynamic` —— `context.session()` 为 `None` ⇒ 空串，否则按 `resolve({session})` 的三段文案之一（逐字，模型可见契约）：
  - `read-only`：`Current DSH file policy: read-only. Any available operation enforced by the DSH file sandbox cannot modify files in the standing mode. Do not refuse a required modification from this policy alone: try an available tool normally and follow any denial and escalation guidance it returns.`
  - `workspace-write`：`Current DSH file policy: workspace-write. Any available operation enforced by the DSH file sandbox may modify files under the session workspace: "<workspaceRoot>".<附加根句> Some platform temporary areas may also be writable.`
    其中 `<附加根句>` = `""` 当无追加根；否则 ` Additional writable directories: ["<r1>", …]. On Windows, these additional grants apply to file tools only, not sandboxed processes.`
  - `danger-full-access`：`Current DSH file policy: danger-full-access. The DSH file sandbox does not restrict file modifications by available operations.`
- **策略不缓存**（§4.4 ⑦）：每次 `resolve` 现读（会话投影状态 + 两个覆盖表 + 目录端口）。

## 别碰哪儿

- **`sandbox_policy` 不 `use` 任何 `fs*` 模块**（I4）；它依赖 `sandbox` / `session_projection` / `system_prompt` / `session` / `cancel` 是设计内的（§4.2）。
- **会话目录只走端口**（E14）：别再去读 `ctx.get('workingDirectory')`（上游那套；Rust 侧由 P1-10 提供 `SANDBOX_WORKSPACE_ROOT`）。
- **两个注册口的 `ctx` 不许换成服务自己的 ctx**（v1.7 §1）：effect 归调用方是上游语义，换掉就会把「调用方 fiber 卸载 ⇒ 自动回收」变成「服务卸载才回收」。
- **`resolve` 不套部署默认到 `override_of`**：`override_of` 只看会话投影（`None` = 无覆盖），默认在 `resolve` 里兜。
- **日志只有 `sandbox_policy` 的三处 `warn`**（v1.9 §5 的 §4.4 ⑩ 新措辞）：本单元只在 `sandbox_policy` 的三处 `warn` 写日志（`override_of` 投影读失败 ⇒ 当无覆盖；`sandbox:policy` 段 `resolve` 失败 ⇒ 空串，E25；注入的上下文段注册失败 ⇒ 服务照给），其余模块**不写日志、不打 stdout**；诊断走 `Missing` 的返回值与错误消息。
- **配置拒绝未知键**（E26，v1.9 §5）：`unexpected config key "<key>" …`（点名三个允许的键）—— 上游 zod 非严格、未知键被忽略；本仓更严（fail-closed），别「修」回忽略。
- **段文案逐字**：三段文本与追加根句 / Windows 注记是模型可见契约（§6.7 / §4.4 ⑧），改文案就是改契约。
- **`probeTimeoutMs` / 探针与本模块无关**：本模块不 spawn 任何进程（也不 `use std::process`）。

## 为什么

- **四级优先序**让「显式请求 > 委托令牌 > 会话里最后一次切换 > 部署默认」各层可分别对话；`resolve` 现读不缓存 ⇒ 改动只影响后续解析（上游同）。
- **会话目录走端口**（E14）：本单元不依赖 P1-10 的 `working-directory` 单元；装了端口就优先，没装退回会话头再退回配置 root（不静默、不猜）。
- **两个注册口把 effect 挂到调用方 ctx**（v1.7）：Rust 没有 cordis 的服务代理，显式传 `ctx` 是唯一能保住「The calling context owns the effect」的写法；
  调用方 fiber 卸载 ⇒ grant / 覆盖自动回收（有用例钉住）。
- **`sandbox/mode` 走 `EventPayload::Opaque` + `surface: None`**：`sandbox/mode` 不是 66 词表里的表面类型，带 `surface` 会被 `EventInput::new` 拒成 `session.surface_metadata`（P1-01 既有语义）；
  读回校验拒绝的码沿用 `session.event_envelope`（与 P1-01 的载荷校验同口径）。
- **口径**：账本 `EXPECTED_TOTAL=257`（P101 29 + P102 22 + P103 39 + P104 29 + P105 33 + P106 33 + **P107 72**，零豁免）；
  §10 例外区 **87 行**（P1-07 的 E1–E26）；`dsh-core` 的测试目标 **105**（P1-07 新增 8 个）；`bash scripts/check-deps.sh` PASS 26。

## 例外（不在 §9 编号里）

P1-07 的二十六条（E1–E26）逐条记在 `docs/parity-p1.md#例外与差异`；本页相关的是：E14（会话目录走端口 `SANDBOX_WORKSPACE_ROOT`）、
E19（`register_writable_root` 的失败面与上游不同：`RegisterWritableRootError` + 新写的 detail）、E20（会话级 grants 的键 = `SessionId`；resume / fork 的继承后果）、E25（`sandbox:policy` 段 `resolve` 失败 fail-soft：warn + 空串）、E26（配置拒绝未知键）。
**P1-07 的 E 编号是它自己那一块的编号**，与 P1-04 / P1-05 / P1-06 的 E1–E11 / E1–E13 各自独立，引用时看单元。

## 相关

- [沙箱接缝 sandbox](sandbox.md)（`SandboxMode` 闭集、`SandboxExecutionPolicy` / `SandboxInvalidRootError` 来自那一侧）
- [文件系统接缝 fs](fs.md)（`fs_sandbox` 在无 per-call 策略时调 `ctx.sandboxPolicy.resolve()`；`sandbox_mode()` = 部署默认模式）
- 技术方案：`cordis-rs-issue94-P1-07-fs与沙箱策略-技术方案-v1.0.md` + v1.1–v1.9 修订页（`ctx` 签名与 B59 / B60 以 v1.7 为准；日志口径与 E21–E26 以 v1.9 为准）
- 门禁命令：`bash scripts/check-p1-parity-items.sh`、`bash scripts/lint-wiki.sh`、`cargo test -p dsh-core --test p107_sandbox_policy`
