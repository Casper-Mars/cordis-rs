//! `fs_sandbox`：文件系统的**写围栏装饰器**（P1-07 / T5；方案 v1.0 §4.1 / §4.4 ③④ / §6.5 / §7.4 /
//! §8 I5·I6·I8·I11·I16·I18 + v1.1 §7 / v1.3 §3；上游 `@deepseek-ai/dsh-fs-sandbox`）。
//!
//! | 文件 | 内容 |
//! |---|---|
//! | 本文件 | [`SandboxedFileSystem`]（**组合**一个 [`LocalFileSystem`]，E13）+ `impl FileSystem`（**21 个方法**：16 必须 + 5 默认；读面与纯查询直通，`watch` 走默认拒绝）+ 插件 [`FsSandboxPlugin`]（名 `fs-sandbox`，`inject = ["sandboxPolicy"]`） |
//! | [`containment`] | [`is_path_under`]：词法快路径 + `(dev, ino)` 身份回溯（B31） |
//!
//! 账本行（`docs/parity-p1.md` §9.7，**由 T7 落**）：`P107-B28`…`P107-B33`（6 条）+ `P107-B72`（1 条）；
//! 用例在 `crates/dsh-core/tests/p107_fs_sandbox.rs`（7 条具名用例逐字）。
//!
//! ## 围栏的口径（§6.5，逐条照）
//!
//! `SandboxedFileSystem::checked_target` 的顺序固定：
//!
//! 1. `policy` = 传入的 per-call 策略，或 `ctx.get(&SANDBOX_POLICY)` 的 `resolve()`（**无会话**：部署默认 +
//!    配置 root）；
//! 2. `danger-full-access` ⇒ 原样返回调用方的 target（**不重解析、不判包含**）；
//! 3. `read-only` ⇒ `FS_SANDBOX_DENIED` + `cannot write "<display>": file access denied under read-only mode`；
//! 4. `workspace-write` ⇒ `fresh = inner.resolve(target.display_path)`，对 `writable_roots(policy)` 逐个
//!    `is_path_under(fresh.target_key, root)`：命中就用 **fresh** 委托（§4.4 ④）；全不中 ⇒
//!    `FS_SANDBOX_DENIED` + `… under workspace-write mode`。
//!
//! **围栏覆盖面**（v1.1 §7 增量）：[`FileSystem::write_text`] / [`FileSystem::write_bytes`] /
//! [`FileSystem::edit_text`] / [`FileSystem::patch_text`] / [`FileSystem::delete_file`] 各判一次；
//! [`FileSystem::move_file`] 判**两次**（源与目标各一次）。任一次被拒 ⇒ `Err` 且**无任何副作用**
//! （目标未发布、源未删 —— 不变式 I18：两次判定都在委托之前做完）。
//!
//! **读在所有 mode 都放行**（不变式 I5）：`resolve` / `stat` / `lstat` / `read_text` / `stream_text` /
//! `read_bytes` / `read_byte_range` / `list_dir` / `read_regular` / `contains` / `process_path` /
//! `process_path_from_host_path` / `file_url` 全部直通，围栏只在变更入口上。
//!
//! **被拒不静默**（不变式 I6）：拒绝一律带码 `FS_SANDBOX_DENIED`，消息含 `file access denied under <mode> mode`，
//! 且是在**委托之前**返回的 `Err`（`fs_local` 一个字节都没动）。
//!
//! ## 依赖与边界（§4.2 / I2–I4 / I8）
//!
//! - 依赖方向（§4.2）：`fs_sandbox ──▶ fs, fs_local, sandbox, sandbox_policy`（还要 `fs_patch` 的
//!   `PatchHunk` 值类型，trait 签名强制）。
//! - **不 `use` 任何服务模块**：`tools` / `system_prompt` / `session*` / `agent*` / `llm*` 一字不落
//!   （`sandbox_policy` 不是「服务模块名单」里的那几项，且 §4.7 明写 `fs_sandbox` 认识 `sandbox_policy` ——
//!   要读默认模式与 root 策略，上游同）。
//! - **围栏不塞进 `fs_local`**（§4.4 ③）：`LocalFileSystem` 是裸后端，这里只做「判围栏 + 委托」。
//! - `std::fs` 只在 [`containment`] 里出现（`scripts/check-deps.sh` 第 6 条的白名单面：
//!   只放行 `std::fs`，进程与网络 API 仍禁）。
//! - **配置面 = `fs_local` 的两字段**（`cwd` / `diffBasisMaxBytes`，同一份 [`LocalFileSystemConfig`] 与
//!   逐字错误消息）；**部署默认模式**在构造时读一次并缓存（`sandbox_mode()` = 它）。
//! - **不做**：`watch`（E1：走 trait 默认拒绝 `FS_IO_ERROR`）、`execHostPolicy` / `workingDirectory` 分支
//!   （E14：`resolve()` 无会话调用只读部署默认与配置 root）、锁链（E13：单线程同步 IO）。

pub mod containment;

pub use containment::is_path_under;

use std::rc::Rc;

use cordis_core::{Context, CordisError, ErrorCode, Inject, LocalBoxFuture, Plugin};
use serde_json::Value as JsonValue;

use crate::cancel::CancelToken;
use crate::fs::{
    FileSystem, FsDeleteOutcome, FsDirEntry, FsEditOutcome, FsEditRequest, FsErrorCode, FsFault,
    FsInfo, FsMoveOutcome, FsPathInfo, FsTarget, FsVersion, FsWriteIntent, FsWriteOutcome,
    MoveOptions, FS,
};
use crate::fs_local::{LocalFileSystem, LocalFileSystemConfig};
use crate::fs_patch::PatchHunk;
use crate::sandbox::{
    writable_roots, SandboxExecutionPolicy, SandboxInvalidRootError, SandboxMode,
};
use crate::sandbox_policy::{SandboxPolicyRequest, SANDBOX_POLICY};

/// 插件名（§5.3 / §6.5）：`fs-sandbox`。
pub const PLUGIN_NAME: &str = "fs-sandbox";

/// 围栏装饰器（上游 `SandboxedFileSystem`）：`FileSystem` 的**带围栏**实现。
///
/// 用**组合**持有 [`LocalFileSystem`]（E13：上游是继承）：全部文本 / 元数据机制（解析 / stat / 读 / 流 /
/// 列表 / 原子写 / 读写改的临界区）都是本地后端那一份，本类型只加「每次变更前的 per-call 策略围栏」。
/// 读面与本机查询直通 —— **读在所有 mode 都放行**（I5）。
///
/// 装它而不是装 `fs-local` 就是整个换法（两个插件提供同一个服务键 [`FS`]，同时装第二个 `provide` 失败）。
#[derive(Debug)]
pub struct SandboxedFileSystem {
    /// 被装饰的本地后端（§4.4 ③：围栏不塞进 `fs_local`）。
    inner: Rc<LocalFileSystem>,
    /// 插件 fiber 的上下文：`checked_target` 在没给 per-call 策略时读 `ctx.sandboxPolicy`。
    ctx: Context,
    /// 部署默认模式（构造时读一次并缓存；`sandbox_mode()` 就是它，上游同）。
    default_mode: SandboxMode,
}

impl SandboxedFileSystem {
    /// 按配置建一份带围栏的后端（配置面 = `fs_local` 的两字段，同一份 [`LocalFileSystemConfig`]）。
    ///
    /// 构造时读一次 `ctx.sandboxPolicy.default_mode()` 并缓存（§6.5：`sandbox_mode()` = 部署默认模式）。
    ///
    /// # Errors
    ///
    /// [`CordisError`]（`plugin.invalid`）：配置非法（`diffBasisMaxBytes` 越界 —— 消息逐字同 `fs-local`），
    /// 或上下文里没有 `sandboxPolicy` 服务（插件声明了 `inject = ["sandboxPolicy"]`，正常装配到不了这里）。
    pub fn new(ctx: &Context, config: LocalFileSystemConfig) -> Result<Self, CordisError> {
        let inner = LocalFileSystem::new(config)?;
        let default_mode = ctx
            .get(&SANDBOX_POLICY)
            .ok_or_else(|| {
                CordisError::new(
                    ErrorCode::PluginInvalid,
                    "fs-sandbox: requires the \"sandboxPolicy\" service: load the sandbox-policy plugin before the fs-sandbox plugin",
                )
            })?
            .default_mode();
        Ok(SandboxedFileSystem {
            inner: Rc::new(inner),
            ctx: ctx.clone(),
            default_mode,
        })
    }

    /// 围栏判定（§6.5 / §7.4）：返回这次变更**真正该委托的那个 target**。
    ///
    /// 顺序见模块文档；一句话：`danger-full-access` 直通原 target、`read-only` 拒、`workspace-write`
    /// 用 **fresh** 重解析后的 target 判包含并**用 fresh 委托**。`resolve` 自己的失败（`FsFault`）原样
    /// 上抛；`resolve()` / `writable_roots()` 报 `SandboxInvalidRootError`（坏 root）⇒ 一次调用失败
    /// （`FS_IO_ERROR`，消息带坏 root 的拼写），都不静默。
    fn checked_target(
        &self,
        target: &FsTarget,
        sandbox_policy: Option<&SandboxExecutionPolicy>,
    ) -> Result<FsTarget, FsFault> {
        let resolved;
        let policy: &SandboxExecutionPolicy = match sandbox_policy {
            Some(policy) => policy,
            None => {
                resolved = self.resolve_policy(target)?;
                &resolved
            }
        };
        match policy.mode {
            // danger-full-access：原样返回调用方的 target（不重解析、不判包含）。
            SandboxMode::DangerFullAccess => Ok(target.clone()),
            // read-only：拒一切变更。
            SandboxMode::ReadOnly => Err(denied(target, SandboxMode::ReadOnly)),
            // workspace-write：对 **fresh** 解析后的身份判包含；命中就用 fresh 委托。
            SandboxMode::WorkspaceWrite => {
                let fresh = self.inner.resolve(&target.display_path, None, None)?;
                let roots = writable_roots(policy)
                    .map_err(|error| invalid_root_fault(&target.display_path, &error))?;
                let mut contained = false;
                for root in &roots {
                    if is_path_under(fresh.target_key.as_str(), root)? {
                        contained = true;
                        break;
                    }
                }
                if contained {
                    Ok(fresh)
                } else {
                    Err(denied(target, SandboxMode::WorkspaceWrite))
                }
            }
        }
    }

    /// 没有 per-call 策略时的部署回退：`ctx.sandboxPolicy.resolve()`（**无会话**：部署默认 + 配置 root）。
    fn resolve_policy(&self, target: &FsTarget) -> Result<SandboxExecutionPolicy, FsFault> {
        let service = self.ctx.get(&SANDBOX_POLICY).ok_or_else(|| {
            FsFault::new(
                FsErrorCode::FsIoError,
                format!(
                    "cannot write \"{}\": the \"sandboxPolicy\" service is not available",
                    target.display_path
                ),
            )
        })?;
        service
            .resolve(&SandboxPolicyRequest {
                session: None,
                mode: None,
                parent: None,
            })
            .map_err(|error| invalid_root_fault(&target.display_path, &error))
    }
}

/// 围栏拒绝（不变式 I6）：码恒 `FS_SANDBOX_DENIED`，消息含 `file access denied under <mode> mode`。
///
/// `mode` 收 [`SandboxMode`] 并由它出线上拼写（`as_str()`）—— 不写裸字面量：这条消息是模型可见
/// 契约（I6），拼错不会编译失败，交给 `SandboxMode` 的闭集兜住（消息逐字仍是 `read-only` /
/// `workspace-write`）。
fn denied(target: &FsTarget, mode: SandboxMode) -> FsFault {
    FsFault::new(
        FsErrorCode::FsSandboxDenied,
        format!(
            "cannot write \"{}\": file access denied under {} mode",
            target.display_path,
            mode.as_str()
        ),
    )
}

/// 坏 root（`SandboxInvalidRootError`）折成一次调用失败：`FsFault` 装不下沙箱侧的
/// `SANDBOX_INVALID_ROOT` 码（两套闭集，I13），所以落 `FS_IO_ERROR` 并把逐字消息接在
/// `cannot write "<display>": ` 后面（坏 root 的拼写因此可读）。
fn invalid_root_fault(display_path: &str, error: &SandboxInvalidRootError) -> FsFault {
    FsFault::new(
        FsErrorCode::FsIoError,
        format!("cannot write \"{display_path}\": {}", error.message()),
    )
}

impl FileSystem for SandboxedFileSystem {
    // —— 身份（直通） ——

    fn resolve(
        &self,
        path: &str,
        cwd: Option<&str>,
        cancel: Option<&CancelToken>,
    ) -> Result<FsTarget, FsFault> {
        self.inner.resolve(path, cwd, cancel)
    }

    fn process_path(&self, target: &FsTarget) -> String {
        self.inner.process_path(target)
    }

    fn process_path_from_host_path(&self, host_path: &str) -> Option<String> {
        self.inner.process_path_from_host_path(host_path)
    }

    fn file_url(&self, target: &FsTarget) -> String {
        self.inner.file_url(target)
    }

    fn contains(&self, parent: &FsTarget, child: &FsTarget) -> bool {
        self.inner.contains(parent, child)
    }

    // —— 读（直通：读在所有 mode 都放行，I5） ——

    fn stat(
        &self,
        target: &FsTarget,
        cancel: Option<&CancelToken>,
    ) -> Result<Option<FsInfo>, FsFault> {
        self.inner.stat(target, cancel)
    }

    fn lstat(
        &self,
        path: &str,
        cwd: Option<&str>,
        cancel: Option<&CancelToken>,
    ) -> Result<Option<FsPathInfo>, FsFault> {
        self.inner.lstat(path, cwd, cancel)
    }

    fn read_text(
        &self,
        target: &FsTarget,
        cancel: Option<&CancelToken>,
    ) -> Result<String, FsFault> {
        self.inner.read_text(target, cancel)
    }

    fn stream_text(
        &self,
        target: &FsTarget,
        cancel: Option<&CancelToken>,
    ) -> Result<Box<dyn Iterator<Item = Result<String, FsFault>> + '_>, FsFault> {
        self.inner.stream_text(target, cancel)
    }

    fn read_bytes(
        &self,
        target: &FsTarget,
        cancel: Option<&CancelToken>,
        max_bytes: u64,
    ) -> Result<Vec<u8>, FsFault> {
        self.inner.read_bytes(target, cancel, max_bytes)
    }

    fn read_byte_range(
        &self,
        target: &FsTarget,
        offset: u64,
        length: u64,
        cancel: Option<&CancelToken>,
    ) -> Result<Vec<u8>, FsFault> {
        self.inner.read_byte_range(target, offset, length, cancel)
    }

    fn list_dir(
        &self,
        target: &FsTarget,
        cancel: Option<&CancelToken>,
    ) -> Result<Vec<FsDirEntry>, FsFault> {
        self.inner.list_dir(target, cancel)
    }

    // —— 写 / 改（先围栏，再用判过的 target 委托） ——

    fn write_text(
        &self,
        target: &FsTarget,
        content: &str,
        expected: Option<&FsWriteIntent>,
        cancel: Option<&CancelToken>,
        sandbox_policy: Option<&SandboxExecutionPolicy>,
    ) -> Result<FsWriteOutcome, FsFault> {
        let checked = self.checked_target(target, sandbox_policy)?;
        self.inner
            .write_text(&checked, content, expected, cancel, None)
    }

    fn write_bytes(
        &self,
        target: &FsTarget,
        data: &[u8],
        expected: Option<&FsWriteIntent>,
        cancel: Option<&CancelToken>,
        sandbox_policy: Option<&SandboxExecutionPolicy>,
    ) -> Result<FsWriteOutcome, FsFault> {
        let checked = self.checked_target(target, sandbox_policy)?;
        self.inner
            .write_bytes(&checked, data, expected, cancel, None)
    }

    fn edit_text(
        &self,
        target: &FsTarget,
        edit: &FsEditRequest,
        expected_version: Option<&FsVersion>,
        cancel: Option<&CancelToken>,
        sandbox_policy: Option<&SandboxExecutionPolicy>,
    ) -> Result<FsEditOutcome, FsFault> {
        let checked = self.checked_target(target, sandbox_policy)?;
        self.inner
            .edit_text(&checked, edit, expected_version, cancel, None)
    }

    fn patch_text(
        &self,
        target: &FsTarget,
        hunks: &[PatchHunk],
        expected_version: Option<&FsVersion>,
        cancel: Option<&CancelToken>,
        sandbox_policy: Option<&SandboxExecutionPolicy>,
    ) -> Result<FsEditOutcome, FsFault> {
        let checked = self.checked_target(target, sandbox_policy)?;
        self.inner
            .patch_text(&checked, hunks, expected_version, cancel, None)
    }

    fn delete_file(
        &self,
        target: &FsTarget,
        expected_version: Option<&FsVersion>,
        cancel: Option<&CancelToken>,
        sandbox_policy: Option<&SandboxExecutionPolicy>,
    ) -> Result<FsDeleteOutcome, FsFault> {
        let checked = self.checked_target(target, sandbox_policy)?;
        self.inner
            .delete_file(&checked, expected_version, cancel, None)
    }

    fn move_file(
        &self,
        source: &FsTarget,
        destination: &FsTarget,
        options: &MoveOptions,
        cancel: Option<&CancelToken>,
        sandbox_policy: Option<&SandboxExecutionPolicy>,
    ) -> Result<FsMoveOutcome, FsFault> {
        // 源与目标**各判一次**；任一次被拒都在委托之前返回 ⇒ 目标未发布、源未删（I18）。
        let checked_source = self.checked_target(source, sandbox_policy)?;
        let checked_destination = self.checked_target(destination, sandbox_policy)?;
        self.inner
            .move_file(&checked_source, &checked_destination, options, cancel, None)
    }

    // —— 能力位与复合读 ——

    /// 能力位：部署默认模式（构造时读一次并缓存；上游同）。
    fn sandbox_mode(&self) -> Option<SandboxMode> {
        Some(self.default_mode)
    }

    // read_regular 走 trait 默认实现（它只组合 resolve / stat / read_text —— 三个都直通）；
    // watch 走 trait 默认拒绝（E1：FS_IO_ERROR + "Filesystem watching is not supported by this provider."）。
}

/// `fs-sandbox` 插件（§5.3 / §6.5）：按 [`LocalFileSystemConfig`] 提供带围栏的 [`FS`] 服务。
///
/// `inject = ["sandboxPolicy"]`（配置面里没有默认模式：模式由 `ctx.sandboxPolicy` 每次解析 —— 部署默认
/// 是它的兜底，per-call 策略来自工具层）。配置不合法 ⇒ 插件加载失败（`plugin.invalid`，消息逐字同
/// `fs-local`），服务不 provide。
#[derive(Debug, Clone, Copy, Default)]
pub struct FsSandboxPlugin;

impl Plugin for FsSandboxPlugin {
    type Config = JsonValue;

    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn inject(&self) -> Inject {
        Inject::of(&["sandboxPolicy"])
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        config: JsonValue,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let config = LocalFileSystemConfig::from_config(&config)?;
            let sandboxed = SandboxedFileSystem::new(&ctx, config)?;
            let service: Rc<dyn FileSystem> = Rc::new(sandboxed);
            ctx.provide(FS, Rc::new(service))?;
            Ok(())
        })
    }
}
