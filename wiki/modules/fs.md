# 模块页：文件系统接缝（P1 · dsh-core）

> P1-07（issue #94）：dsh 产品层 · 批次 1「单会话竖切」的第七个单元落成 **执行世界：文件系统与沙箱策略**
> —— 本页是 `dsh-core` 的 `fs` 模块（**5 个文件**：`mod` / `values` / `error` / `provider` / `hooks`）
> 与它的纯算法伴生模块 `fs_patch`（**4 个文件**：`mod` / `types` / `parse` / `apply`）。
> 本地后端（`fs_local`）与写围栏（`fs_sandbox`）见同页后文「本地后端」一节；沙箱接缝见 [sandbox](sandbox.md)；
> 策略服务见 [sandbox-policy](sandbox-policy.md)。
> 行为项账本在 [docs/parity-p1.md](../../docs/parity-p1.md) 的 **P107 组 72 行**（B1–B72；本页 fs 四模块覆盖 B1–B33、B63–B72；
> 其中 `fs` 接缝 + `fs_patch` 覆盖 B1–B6、B69–B71），差集门 `scripts/check-p1-parity-items.sh`（`EXPECTED_TOTAL=257`），
> 逐条断言在 `crates/dsh-core/tests/` 的八个新目标里（本页的行落在 `p107_fs_seam` / `p107_fs_local` / `p107_fs_patch`）。

## 改哪儿

| 要改的东西 | 落点 |
| --- | --- |
| 值层：`FsTarget` / `FsTargetKey` / `FsVersion` / `FsObservation` / `FsInfo` / `FsPathInfo` / `FsDirEntry` / `FsKind` / `FsPathKind` / `FsWriteIntent` / `FsEditRequest` / `FsWriteOutcome` / `FsEditOutcome` / `FsDeleteOutcome` / `FsMoveOutcome` / `FsMoveSourceFailure` / `MoveOptions` / `WriteOperation` / `FsRegularRead` | `crates/dsh-core/src/fs/values.rs` |
| 错误面：16 个 `FsErrorCode` + `FsFault` + errno 归类 `from_errno`（消息 `cannot <verb> "<display>": …`） | `crates/dsh-core/src/fs/error.rs` |
| 服务键 `FS`（`fs`）与 `FileSystem` trait（**21 个方法 = 16 必须实现 + 5 默认实现**：`process_path_from_host_path` / `write_bytes` 默认拒 / `sandbox_mode` 默认 `None` / `read_regular` 组合默认 / `watch` 默认拒） | `crates/dsh-core/src/fs/provider.rs#FileSystem`（服务键 `crates/dsh-core/src/fs/provider.rs#FS`） |
| 四条产品层钩子链：`FsHookChain` + 注册 / 查询 / 派发 + label | `crates/dsh-core/src/fs/hooks.rs#FsHookChain` |
| 补丁纯算法：`PatchHunk` / `PatchOperation` / `HunkApplyFailure` / `ApplyHunksResult` / `parse_patch` / `apply_hunks` | `crates/dsh-core/src/fs_patch/types.rs#PatchHunk`（`crates/dsh-core/src/fs_patch/parse.rs#parse_patch` / `crates/dsh-core/src/fs_patch/apply.rs#apply_hunks`） |
| 本地后端 `LocalFileSystem`（目标解析 / 读写改删移补 / 原子发布 / 版本令牌 / 行尾 / 取消 / 配置两字段）+ 插件 `fs-local`（值为 `fs-local`） | `crates/dsh-core/src/fs_local/mod.rs#LocalFileSystem`（配置 `crates/dsh-core/src/fs_local/mod.rs#LocalFileSystemConfig`；插件 `crates/dsh-core/src/fs_local/mod.rs#FsLocalPlugin`；目标解析 `crates/dsh-core/src/fs_local/target.rs#resolve_target`；发布与写失败归码 `crates/dsh-core/src/fs_local/publish.rs#write_failure`） |
| 行为项账本与例外 | `docs/parity-p1.md#行为项`（§9.7 的 P107 组 72 行）、`docs/parity-p1.md#例外与差异`（E1–E26） |

## fs 的 `use` 面：只有四处（v1.8 §1）

`fs` 的 `use` 面只有四处：`crate::cancel::CancelToken`、`crate::sandbox::{SandboxMode, SandboxExecutionPolicy}`、
`crate::fs_patch::PatchHunk`、`crate::error::DshError`（前三个是值类型，最后一个是错误面）。
`error` 与 `cancel` 都是原语模块，**不参与**「服务依赖」判定；`crate::sandbox_policy` 与任何服务模块仍然不许。

- `fs` 与 `sandbox` 的正文里不出现 `crate::sandbox_policy` / `crate::tools` / `crate::system_prompt` /
  `crate::session_projection` / `crate::session_store` / `crate::agent` / `crate::llm`（I2）；
  `crate::error` 允许出现，不算违反 I2（v1.8 §1）。
- `sandbox` 只许 `use crate::session::SessionId`（值类型，I2 的唯一精确例外，v1.3 §2）；`fs` 不享有这条例外。
- 源码断言在 `crates/dsh-core/tests/p107_fs_local.rs#p107_b26_fs_local_config`（I3 / I17）与
  `crates/dsh-core/tests/p107_fs_sandbox.rs#p107_b33_fence_capability`（I2 / I4 / I8）。

## 四条钩子链（§6.3，v1.8 §2.2 的最终表）

| 链 | 注册（`FsHookChain`） | 查询 / 派发 | 语义 |
| --- | --- | --- | --- |
| `fs/write-intent` | `register_write_intent(&self, ctx: &Context, listener: impl Fn(&FsTarget, Option<&Rc<dyn Any>>) -> Option<FsWriteIntent> + 'static) -> Result<Disposer, CordisError>` | `write_intent(&self, target, actor) -> Option<FsWriteIntent>` | **单槽**：按注册序问，**首个 `Some` 赢**，后面的不再问；都 `None` ⇒ `None`（= 无守卫写） |
| `fs/edit-intent` | `register_edit_intent(&self, ctx: &Context, listener: impl Fn(&FsTarget, Option<&Rc<dyn Any>>) -> Option<FsVersion> + 'static) -> Result<Disposer, CordisError>` | `edit_intent(&self, target, actor) -> Option<FsVersion>` | 同上（返回版本守卫） |
| `fs/delete-intent` | `register_delete_intent(&self, ctx: &Context, listener: impl Fn(&FsTarget, Option<&Rc<dyn Any>>) -> Option<FsVersion> + 'static) -> Result<Disposer, CordisError>` | `delete_intent(&self, target, actor) -> Option<FsVersion>` | 与 `fs/edit-intent` **同形** |
| `fs/observed` | `register_observed(&self, ctx: &Context, listener: impl Fn(&FsTarget, &FsObservation, Option<&Rc<dyn Any>>) -> Result<(), DshError> + 'static) -> Result<Disposer, CordisError>` | `emit_observed(&self, target, observation, actor) -> Result<(), DshError>` | **同步 emit**：按注册序跑，**首个 `Err` 立即返回**（后面不跑） |

三条写死的口径（v1.8 §2.2）：

1. **注册即 `ctx.effect`（挂在注册方 fiber 上）**：注册方 fiber 卸载 / HMR 重载 ⇒ 监听者自动摘除；返回的 `Disposer` 也能提前摘。
2. **注册门拒绝 ⇒ `Err(CordisError)`（`lifecycle.inactive_effect`）且不进表** —— 这就是返回 `Result` 的理由，别把它吞成 noop。
3. **label**：`fs.onWriteIntent()` / `fs.onEditIntent()` / `fs.onDeleteIntent()` / `fs.onObserved()`（同 `tools.onExecute()`）。

### `FsHookChain` 的实例归属：P1-13 定（v1.8 §2.3）

**P1-07 的两个后端（`fs_local` / `fs_sandbox`）都不查询也不发射这四条链**（上游同：钩子在消费方）。
`FsHookChain::new()` 是纯值（四条空 `Vec` + 计数器，**不持 `Context`**）—— **没有服务键、没有生产构造点**。
谁注册 / 谁查询 / 谁发射都是消费方（P1-13 及批次 2 的 `fs-observation-policy`）的事；链实例的归属在
**P1-13 的方案里定**，候选三个（A 随 `FS` 提供方持有 → 要给 trait 加方法；B 独立服务键 `FS_HOOKS`；
**C 进程共享实例（建议）** → `thread_local` 共享口、注册仍走 `ctx.effect`）。**不论选哪个，本页四条链的签名一个字都不改。**
本页**不**写成「谁提供了这条链」。

## 本地后端：`fs_local` 与 `fs_sandbox`

- `fs_local`（插件 `fs-local`）：目标解析（realpath 身份 + 缺失后缀 + `~` 展开）、读面、`stat` / `lstat` / `list_dir`、
  写 / 改 / 删 / 移动 / 补丁（守卫先于动作 + 同目录 staging + `rename` / `hard_link` 原子发布）、版本令牌
  `dev:ino:size:mtime_ns:ctime_ns`、行尾归一、diff basis、取消检查点、配置两字段（`cwd` / `diffBasisMaxBytes`，
  缺省 10485760）。`watch` 走 trait 默认拒绝（`FS_IO_ERROR` + 上游基类同一条消息，E1）。
- `fs_sandbox`（插件 `fs-sandbox`，`inject = sandboxPolicy`）：**围栏在装饰器**，`fs_local` 不认识沙箱。
  六个变更入口先 `checked_target`：`danger-full-access` 直通原 target / `read-only` 拒 /
  `workspace-write` 先 `resolve` 拿 fresh 再按 `writable_roots(policy)` 逐个 `is_path_under`，**命中就用 fresh 委托**。
  读面直通（I5）；拒绝一律 `FS_SANDBOX_DENIED` + `cannot write "<display>": file access denied under <mode> mode`（I6）；
  `move_file` 判**源与目标两次**、被拒无副作用（I18）；`sandbox_mode()` = 部署默认模式。
- 包含判定在 `crates/dsh-core/src/fs_sandbox/containment.rs#is_path_under`（词法快路径 + `(dev, ino)` 身份回溯）。

## 别碰哪儿

- **`fs` 与 `fs_patch` 不 `use` 任何服务模块**（I2 / I17）；`fs_local` 不 `use` `sandbox` / `sandbox_policy` / `fs_sandbox`（I3：隔离的裸后端）。
- **错误码不进 `error.rs` 的 37 码表**（E17）：`FsErrorCode` 16 个、`SandboxErrorCode` 8 个是模块自带的两套闭集（I13），`error.rs` 一行不改。
- **`watch` 只有默认拒绝**（E1）：本期没有实现者、没有调用者，别在后端里塞 watcher 或 `notify`（依赖门禁第 8 / 16 条也不放行）。
- **围栏不在 `fs_local` 里**：装 `fs-local` 还是 `fs-sandbox` 就是「要不要围栏」的开关；两个插件提供同一个服务键 `FS`，同时装第二个 `provide` 失败（`lifecycle.service_conflict`）。
- **版本令牌只有一份实现**（I12）；`stat` / `lstat` / 写后取版本共用。
- **`fs/observed` 的 `Err` 是短路语义**（不是 best-effort）：别把监听者失败吞掉。
- **`write_bytes` 在 trait 上有默认实现（`FS_IO_ERROR` 拒绝）**：只有 `fs_local` 覆写它；新后端不写它就有「不支持」的正确行为（D-P1-07-04）。
- **坏 root 的码映射与包装是契约**（E22，v1.9 §2）：`fs_sandbox` 把坏追加根 / 坏 workspace root 呈递成 `FS_IO_ERROR` + `cannot write "<display>": <Invalid … 原文>`（16 码闭集装不下 `SANDBOX_INVALID_ROOT`）；别「修」回 `SANDBOX_INVALID_ROOT`（会破 B30 与 I13）。
- **`write_bytes` 的 `before` / `after` 是「未报告」占位**（E23，v1.9 §4）：`before = None`、`after = ""`（与真空串不可区分）；P1-13 的消费方不得拿它做 diff（要 diff 先 `read_text`）。

## 为什么

- **接缝是纯值 + trait + 钩子链，不引服务**：谁都能依赖 `fs`（P1-13 的 `tool-fs`、P1-07 的后端），而它不会把
  `tools` / `system_prompt` / `session_projection` 带进来（I2 的「服务依赖」口径，v1.3 §1.5）。
- **`fs` 的四条内核事件落成四条产品层钩子链**（E12，载体的形态替换同 P1-05 的 E1）：上游的
  `controller.waterfall` / `emit` 在内核事件总线里做不到「按 ScopeKey 过滤 + 同步 waterfall」；`actor` 用
  `Option<&Rc<dyn Any>>` 表达上游的 `object | undefined`；不暴露 `next()` 闭包（等价「按序问、首个 `Some` 赢」）。
- **`fs_patch` 是纯算法**（T8 独立卡）：`parse_patch` / `apply_hunks` 不碰盘、不 `use` 服务，`fs_local` 与
  `fs_sandbox` 单向依赖它（I17）；P1-13 的 `apply_patch` 正需要它。
- **`fs_sandbox` 用组合而不是继承**（E13）：`SandboxedFileSystem` 持 `Rc<LocalFileSystem>`，读面直通，
  变更入口才判围栏 —— 与「装裸后端 = 无围栏」的分界同形。
- **口径**：账本 `EXPECTED_TOTAL=257`（P101 29 + P102 22 + P103 39 + P104 29 + P105 33 + P106 33 + **P107 72**，零豁免）；
  §10 例外区 **87 行**（P1-07 的 E1–E26）；`dsh-core` 的测试目标 **105**（P1-07 新增 8 个：`p107_fs_seam` /
  `p107_fs_local` / `p107_fs_sandbox` / `p107_sandbox` / `p107_sandbox_local` / `p107_sandbox_policy` /
  `p107_fs_patch` / `p1_07_ac`）；`bash scripts/check-deps.sh` PASS 26（依赖面没动）。

## 例外（不在 §9 编号里）

P1-07 的二十六条（E1–E26）逐条记在 `docs/parity-p1.md#例外与差异`：`watch` 不做 / 走默认拒绝（E1 / E2）、
`limits` 三件不做（E3）、`remoteSandboxPolicy` 不做（E4）、Landlock 档（E5）与 Windows ACL 档（E6）不做、
`approveEscalation` 编排 + 三语文案不做（E7）、`list_dir` 名序 UTF-8 字节序（E8）、`file_url` 保守百分号编码（E9）、
`is_runner_spawn_failure` 判据粗一档（E10）、Unix 版版本令牌 / 权限位（E11）、四条链形态替换（E12）、
无锁 + 同步 IO + 组合（E13）、会话目录走端口（E14）、CRLF 采样按 UTF-16 码元（E15）、`probeTimeoutMs` 不探针（E16）、
错误码不进 37 码表（E17）、`confine` / `describe` 不读 `cancel`（E18）、`register_writable_root` 的失败面（E19）、
会话级 grants 的键 = `SessionId`（E20）、相对拼写一律拒（E21）、坏 root 在 `FsFault` 面落 `FS_IO_ERROR` + 包装（E22）、`write_bytes` 的占位 `before` / `after`（E23）、双故障保留主错码（E24）、`sandbox:policy` 段 `resolve` 失败 fail-soft（E25）、配置拒绝未知键（E26）。**P1-07 的 E 编号是它自己那一块的编号**，与 P1-04 / P1-05 / P1-06 的
E1–E11 / E1–E13 各自独立，引用时看单元。

## 相关

- [决策 D21：dsh 产品层落入本仓库（批次 1 立项为 P1）](../decisions.md)
- [沙箱接缝 sandbox](sandbox.md)（`SandboxProvider` / roots / 诊断 / 升级词汇 / bwrap profile）
- [策略服务 sandbox-policy](sandbox-policy.md)（`ctx.sandboxPolicy` / 四级优先序 / 注册口 / 投影 / 上下文段）
- 技术方案：`cordis-rs-issue94-P1-07-fs与沙箱策略-技术方案-v1.0.md` + v1.1–v1.8 修订页（冲突以 v1.8 为准）
- 门禁命令：`bash scripts/check-p1-parity-items.sh`、`bash scripts/lint-wiki.sh`、`cargo test -p dsh-core --test p1_07_ac`
