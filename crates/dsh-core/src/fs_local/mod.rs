//! `fs_local`：本地文件系统后端（P1-07 / T2；方案 v1.0 §4.1 / §5.3 / §6.2 / §6.4 / §7.1–§7.3 / §7.6 /
//! §8 I3·I8·I11·I12·I16 + v1.1 §7 / v1.3 §1.7 / v1.7）。
//!
//! 对应上游 `@deepseek-ai/dsh-fs-local` + `@deepseek-ai/dsh-util-file-operations`（本地那一侧）；不落
//! `watch`（E1，只留接缝默认拒绝）、不落 win32 DACL 保留（E11）、不落 `limits`（E3）、不落 per-target
//! 锁链（E13：单线程同步 IO，两个变更本来就串行）。
//!
//! | 文件 | 内容 |
//! |---|---|
//! | 本文件 | [`LocalFileSystem`] + `impl FileSystem`（**21 个方法**：16 必须 + 5 默认；`watch` 走默认拒绝）、[`LocalFileSystemConfig`]（`cwd` / `diffBasisMaxBytes`）、插件 [`FsLocalPlugin`]（名 `fs-local`） |
//! | [`target`] | [`expand_home`]（`~` / `~/`）/ [`display_path`]（绝对化但保留物理 `..` 拼写）/ [`resolve_target`]（realpath 身份 + 缺失后缀） |
//! | [`read`] | `stat` / `lstat` / `list_dir` / `read_text` / `stream_text` / `read_bytes` / `read_byte_range` + 共用的文本规则（NUL 采样 / 严格 UTF-8 / 剥首个 BOM / 行尾风格） |
//! | [`publish`] | 原子发布（同目录 staging `0700` + 临时文件 `0600` `O_EXCL` + `sync_all` + `set_permissions(旧 mode & 0o777)` + `rename` / `hard_link`）、[`basis`]、[`version_of`]（**唯一一份**版本令牌，I12）、`write_failure`（写失败归码） |
//! | [`mutate`] | `write_text` / `write_bytes` / `edit_text` / `patch_text` / `delete_file` / `move_file`（守卫 → 守卫 → 发布 → 删源，删源失败不是错误） |
//!
//! 账本行（`docs/parity-p1.md` §9.7，**由 T7 落**）：`P107-B7`…`P107-B27`（21 条）+ `P107-B63`…`P107-B68`（6 条）；
//! 用例在 `crates/dsh-core/tests/p107_fs_local.rs`（27 条具名用例逐字）。
//!
//! ## 对外口径（§6.4）
//!
//! - **身份**：`target_key` = realpath 身份（缺失目标 = 最近存在祖先的 realpath + 缺失后缀）；`display_path` =
//!   绝对化后的原拼写（保留物理 `..`）。`process_path` = `target_key`；`process_path_from_host_path` =
//!   绝对宿主路径的词法归一键（否则 `None`）；`file_url` = `file://` + 百分号编码（D-P1-07-09：保留
//!   unreserved 与 `/`，其余 `%XX` 大写）；`contains` = `relative` 判父子（含自身）。
//! - **版本令牌**：`dev:ino:size:mtime_ns:ctime_ns`（Unix `MetadataExt`；`stat` / `lstat` / 写后取版本共用
//!   `publish::version_of` 一份，I12）。
//! - **写 / 改**：守卫 →（旧内容 / basis）→ 原子发布 → 写后取版本；`sandbox_policy` 参数**忽略**（裸后端
//!   不认识沙箱 —— 围栏是 `fs_sandbox` 的事，§4.4 ③）。
//! - **取消检查点**（§7.6 + v1.1 §7）：读方法入口 / 每 64 KiB 块后 / 返回前；`list_dir` 每子项后；
//!   变更方法入口（`<verb> aborted`）+ 发布路径三次（建 staging 前 / 建目录后 / `sync_all` 后**提交点**）；
//!   `delete_file` 移除前、`move_file` 发布前（提交点）、`patch_text` 发布前各一次。**提交后不再读令牌**
//!   （发布一旦提交、删除一旦发生，取消不回退）。
//! - **配置**（§5.3）：`cwd`（缺省 = 进程当前目录，无校验）、`diffBasisMaxBytes`（缺省 `10485760`，
//!   须 `1..=1024*1024*1024`；非法 ⇒ `plugin.invalid`，消息 `fs-local: diffBasisMaxBytes must be a positive
//!   safe integer no greater than 1073741824`）。
//!
//! ## 依赖与边界（I2 / I3 / I8）
//!
//! - **不 `use` 任何服务模块**（`tools` / `system_prompt` / `session*` / `agent*` / `llm*`）与
//!   `sandbox_policy` / `fs_sandbox`；**不认识围栏**：`write_text` / `write_bytes` / `edit_text` /
//!   `patch_text` / `delete_file` / `move_file` 都只做 §7 的本地动作，`sandbox_policy` 形参直接丢弃。
//! - **I3 的唯一例外（值类型，trait 签名强制）**：`FileSystem` 的六个变更方法签名带
//!   `Option<&SandboxExecutionPolicy>`（`crate::sandbox` 的值类型），所以本文件有一行
//!   `use crate::sandbox::SandboxExecutionPolicy;`。除此之外本模块不引用 `crate::sandbox` 的任何东西，
//!   也不引用 `sandbox_policy` / `fs_sandbox`（源码断言见 `tests/p107_fs_local.rs`）。
//! - **`std::fs` 是白名单面**（`scripts/check-deps.sh` 第 6 条放行 `crates/dsh-core/src/fs_local/` 的
//!   `std::fs`）：本模块**不碰进程 API、不碰网络 API**（两者仍禁）。
//! - **不做**：`watch`（E1，走 trait 默认拒绝）、win32 DACL 保留 / 替换（E11）、`limits`（E3）、
//!   per-target 锁链（E13）。
//!
//! ## 两处与上游的实现差异（已记在对应文件与回执）
//!
//! 1. staging 目录名的第三段：上游是 `process.pid`；本模块被白名单只放行 `std::fs`，拿不到 pid ⇒ 用
//!    进程内原子计数器（见 [`publish`] 的模块文档）。
//! 2. `write_bytes` 回 `FsWriteOutcome`（v1.3 §3 的签名固定回它）：`before` 恒 `None`、`after` 恒空串占位 ——
//!    有效信息只有 `operation` 与 `version`（上游的 `FsWriteBytesOutcome` 只有这两个字段）。
pub mod mutate;
pub mod publish;
pub mod read;
pub mod target;

pub use publish::{basis, version_of, write_failure, PublishContent, PublishOptions};
pub use target::{display_path, expand_home, home_dir, resolve_target};

use std::rc::Rc;

use cordis_core::{Context, CordisError, ErrorCode, LocalBoxFuture, Plugin};
use serde_json::Value as JsonValue;

use crate::cancel::CancelToken;
use crate::fs::{
    FileSystem, FsDeleteOutcome, FsDirEntry, FsEditOutcome, FsEditRequest, FsErrorCode, FsFault,
    FsInfo, FsMoveOutcome, FsPathInfo, FsTarget, FsVersion, FsWriteIntent, FsWriteOutcome,
    MoveOptions, FS,
};
use crate::fs_patch::PatchHunk;
use crate::sandbox::SandboxExecutionPolicy;

/// 插件名（§5.3 / §6.2）：`fs-local`。
pub const PLUGIN_NAME: &str = "fs-local";

/// 配置 `diffBasisMaxBytes` 的缺省（§5.3：`10485760` = 10 MiB）。
pub const DEFAULT_DIFF_BASIS_MAX_BYTES: u64 = 10 * 1024 * 1024;

/// 配置 `diffBasisMaxBytes` 的上限（§5.3：`min(usize::MAX, 1 << 30)` 在本仓取 `1 << 30` = `1073741824`）。
pub const MAX_DIFF_BASIS_BYTES: u64 = 1 << 30;

/// `diffBasisMaxBytes` 越界的加载失败消息（§5.3，逐字）。
pub const ERR_DIFF_BASIS_MAX_BYTES: &str =
    "fs-local: diffBasisMaxBytes must be a positive safe integer no greater than 1073741824";

/// 取消检查点（§7.6）：令牌已触发 ⇒ `FS_ABORTED` + `<verb> aborted`。
pub(crate) fn check_aborted(verb: &str, cancel: Option<&CancelToken>) -> Result<(), FsFault> {
    match cancel {
        Some(token) if token.is_cancelled() => Err(FsFault::new(
            FsErrorCode::FsAborted,
            format!("{verb} aborted"),
        )),
        _ => Ok(()),
    }
}

/// `checked` 包装（上游 `checked`）：入口与返回前各一次取消检查（`stat` / `lstat` / `resolve` 用）。
pub(crate) fn checked<T>(
    verb: &str,
    cancel: Option<&CancelToken>,
    op: impl FnOnce() -> Result<T, FsFault>,
) -> Result<T, FsFault> {
    check_aborted(verb, cancel)?;
    let value = op()?;
    check_aborted(verb, cancel)?;
    Ok(value)
}
/// `fs-local` 的配置（§5.3 / §6.2）：`cwd`（解析缺省，不是围栏）+ `diff_basis_max_bytes`（`before` 的独占上界）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalFileSystemConfig {
    /// 相对路径的解析缺省（缺省 = 进程当前目录；不校验绝对 —— 是解析缺省，不是围栏）。
    pub cwd: String,
    /// 每个 overwrite-diff 侧的独占 UTF-8 字节上界（缺省 `10485760`；须 `1..=MAX_DIFF_BASIS_BYTES`）。
    pub diff_basis_max_bytes: u64,
}

impl Default for LocalFileSystemConfig {
    fn default() -> Self {
        LocalFileSystemConfig {
            cwd: target::process_cwd(),
            diff_basis_max_bytes: DEFAULT_DIFF_BASIS_MAX_BYTES,
        }
    }
}

impl LocalFileSystemConfig {
    /// 校验 `diffBasisMaxBytes`（§5.3：`1..=1024*1024*1024` 的正整数）—— 非法配置在**加载期**失败（I15）。
    ///
    /// # Errors
    ///
    /// [`CordisError`]（`plugin.invalid`），消息是 [`ERR_DIFF_BASIS_MAX_BYTES`]（逐字）。
    pub fn validate(&self) -> Result<(), CordisError> {
        if self.diff_basis_max_bytes == 0 || self.diff_basis_max_bytes > MAX_DIFF_BASIS_BYTES {
            return Err(config_error(ERR_DIFF_BASIS_MAX_BYTES));
        }
        Ok(())
    }

    /// 从插件配置值解析（§5.3 / §6.2 的 `from_config`）：缺的键走缺省，`null` / `{}` = 全缺省。
    ///
    /// 未知键被忽略（与上游 `z.object` 的剥离语义同）。字段类型错 / 越界都点名配置键（`plugin.invalid`）。
    ///
    /// # Errors
    ///
    /// [`CordisError`]（`plugin.invalid`）：顶层不是对象、字段类型错（消息点名配置键）、或
    /// `diffBasisMaxBytes` 越界（[`ERR_DIFF_BASIS_MAX_BYTES`]）。
    pub fn from_config(config: &JsonValue) -> Result<Self, CordisError> {
        let mut resolved = Self::default();
        match config {
            JsonValue::Null => {}
            JsonValue::Object(object) => {
                if let Some(value) = object.get("cwd") {
                    match value {
                        JsonValue::String(cwd) => resolved.cwd = cwd.clone(),
                        _ => {
                            return Err(config_error(
                                "fs-local: config key \"cwd\" must be a string",
                            ))
                        }
                    }
                }
                if let Some(value) = object.get("diffBasisMaxBytes") {
                    match value {
                        JsonValue::Number(number) => match number.as_u64() {
                            Some(bytes) => resolved.diff_basis_max_bytes = bytes,
                            None => return Err(config_error(ERR_DIFF_BASIS_MAX_BYTES)),
                        },
                        _ => return Err(config_error(ERR_DIFF_BASIS_MAX_BYTES)),
                    }
                }
            }
            _ => {
                return Err(config_error(
                    "fs-local: config must be an object with optional \"cwd\" and \"diffBasisMaxBytes\"",
                ))
            }
        }
        resolved.validate()?;
        Ok(resolved)
    }
}

/// 配置错误（码恒 `plugin.invalid`）。
fn config_error(message: impl Into<String>) -> CordisError {
    CordisError::new(ErrorCode::PluginInvalid, message)
}
/// 本地文件系统后端（上游 `LocalFileSystem`）：`FileSystem` 的裸实现，**不认识沙箱**。
///
/// 建立一份后端：配置在构造期校验完（非法 ⇒ `plugin.invalid`）；之后所有方法只按配置的 `cwd` 与
/// `diff_basis_max_bytes` 行事，不读全局状态。
#[derive(Debug, Clone)]
pub struct LocalFileSystem {
    config: LocalFileSystemConfig,
}

impl LocalFileSystem {
    /// 按配置建一份本地后端（构造期校验，非法 ⇒ `plugin.invalid`）。
    ///
    /// # Errors
    ///
    /// [`CordisError`]（`plugin.invalid`）：`diffBasisMaxBytes` 越界。
    pub fn new(config: LocalFileSystemConfig) -> Result<Self, CordisError> {
        config.validate()?;
        Ok(LocalFileSystem { config })
    }

    /// 这份配置（构造期校验过的那一份）。
    pub fn config(&self) -> &LocalFileSystemConfig {
        &self.config
    }

    /// 本次调用的解析目录：显式 `cwd` 优先，缺省配置 `cwd`。
    fn cwd_of<'a>(&'a self, cwd: Option<&'a str>) -> &'a str {
        cwd.unwrap_or(self.config.cwd.as_str())
    }
}

/// 把路径百分号编码进 `file://` URL（D-P1-07-09）：保留 unreserved（`A-Za-z0-9-._~`）与 `/`，其余
/// 按 `%XX` 大写编码。
fn percent_encode_path(path: &str) -> String {
    let mut encoded = String::with_capacity(path.len());
    for byte in path.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                encoded.push(char::from(byte));
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

impl FileSystem for LocalFileSystem {
    fn resolve(
        &self,
        path: &str,
        cwd: Option<&str>,
        cancel: Option<&CancelToken>,
    ) -> Result<FsTarget, FsFault> {
        checked("resolve", cancel, || resolve_target(self.cwd_of(cwd), path))
    }

    fn process_path(&self, target: &FsTarget) -> String {
        target.target_key.as_str().to_string()
    }

    fn process_path_from_host_path(&self, host_path: &str) -> Option<String> {
        target::host_path_key(host_path)
    }

    fn file_url(&self, target: &FsTarget) -> String {
        format!("file://{}", percent_encode_path(&self.process_path(target)))
    }

    fn contains(&self, parent: &FsTarget, child: &FsTarget) -> bool {
        let relative = target::relative_path(&self.process_path(parent), &self.process_path(child));
        relative.is_empty()
            || (relative != ".." && !relative.starts_with("../") && !relative.starts_with('/'))
    }

    fn stat(
        &self,
        target: &FsTarget,
        cancel: Option<&CancelToken>,
    ) -> Result<Option<FsInfo>, FsFault> {
        read::stat(target, cancel)
    }

    fn lstat(
        &self,
        path: &str,
        cwd: Option<&str>,
        cancel: Option<&CancelToken>,
    ) -> Result<Option<FsPathInfo>, FsFault> {
        read::lstat(self.cwd_of(cwd), path, cancel)
    }

    fn read_text(
        &self,
        target: &FsTarget,
        cancel: Option<&CancelToken>,
    ) -> Result<String, FsFault> {
        read::read_text(target, cancel)
    }

    fn stream_text(
        &self,
        target: &FsTarget,
        cancel: Option<&CancelToken>,
    ) -> Result<Box<dyn Iterator<Item = Result<String, FsFault>> + '_>, FsFault> {
        read::stream_text(target, cancel)
    }

    fn read_bytes(
        &self,
        target: &FsTarget,
        cancel: Option<&CancelToken>,
        max_bytes: u64,
    ) -> Result<Vec<u8>, FsFault> {
        read::read_bytes(target, max_bytes, cancel)
    }

    fn read_byte_range(
        &self,
        target: &FsTarget,
        offset: u64,
        length: u64,
        cancel: Option<&CancelToken>,
    ) -> Result<Vec<u8>, FsFault> {
        read::read_byte_range(target, offset, length, cancel)
    }

    fn list_dir(
        &self,
        target: &FsTarget,
        cancel: Option<&CancelToken>,
    ) -> Result<Vec<FsDirEntry>, FsFault> {
        read::list_dir(target, cancel)
    }
    fn write_text(
        &self,
        target: &FsTarget,
        content: &str,
        expected: Option<&FsWriteIntent>,
        cancel: Option<&CancelToken>,
        _sandbox_policy: Option<&SandboxExecutionPolicy>,
    ) -> Result<FsWriteOutcome, FsFault> {
        mutate::write_text(
            target,
            content,
            expected,
            cancel,
            self.config.diff_basis_max_bytes,
        )
    }

    fn write_bytes(
        &self,
        target: &FsTarget,
        data: &[u8],
        expected: Option<&FsWriteIntent>,
        cancel: Option<&CancelToken>,
        _sandbox_policy: Option<&SandboxExecutionPolicy>,
    ) -> Result<FsWriteOutcome, FsFault> {
        mutate::write_bytes(target, data, expected, cancel)
    }

    fn edit_text(
        &self,
        target: &FsTarget,
        edit: &FsEditRequest,
        expected_version: Option<&FsVersion>,
        cancel: Option<&CancelToken>,
        _sandbox_policy: Option<&SandboxExecutionPolicy>,
    ) -> Result<FsEditOutcome, FsFault> {
        mutate::edit_text(target, edit, expected_version, cancel)
    }

    fn patch_text(
        &self,
        target: &FsTarget,
        hunks: &[PatchHunk],
        expected_version: Option<&FsVersion>,
        cancel: Option<&CancelToken>,
        _sandbox_policy: Option<&SandboxExecutionPolicy>,
    ) -> Result<FsEditOutcome, FsFault> {
        mutate::patch_text(target, hunks, expected_version, cancel)
    }

    fn delete_file(
        &self,
        target: &FsTarget,
        expected_version: Option<&FsVersion>,
        cancel: Option<&CancelToken>,
        _sandbox_policy: Option<&SandboxExecutionPolicy>,
    ) -> Result<FsDeleteOutcome, FsFault> {
        mutate::delete_file(
            target,
            expected_version,
            cancel,
            self.config.diff_basis_max_bytes,
        )
    }

    fn move_file(
        &self,
        source: &FsTarget,
        destination: &FsTarget,
        options: &MoveOptions,
        cancel: Option<&CancelToken>,
        _sandbox_policy: Option<&SandboxExecutionPolicy>,
    ) -> Result<FsMoveOutcome, FsFault> {
        mutate::move_file(
            source,
            destination,
            options,
            cancel,
            self.config.diff_basis_max_bytes,
        )
    }
}

/// `fs-local` 插件（§5.3 / §6.2）：按注入的 [`LocalFileSystemConfig`] 提供 [`FS`] 服务。
///
/// 配置不合法 ⇒ 插件加载失败（`plugin.invalid`，消息点名配置键）；服务不 provide。服务是插件 fiber 的
/// effect：卸载即退役。
#[derive(Debug, Clone, Copy, Default)]
pub struct FsLocalPlugin;

impl Plugin for FsLocalPlugin {
    type Config = JsonValue;

    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn apply(
        self: Rc<Self>,
        ctx: Context,
        config: JsonValue,
    ) -> LocalBoxFuture<'static, Result<(), CordisError>> {
        Box::pin(async move {
            let config = LocalFileSystemConfig::from_config(&config)?;
            let local = LocalFileSystem::new(config)?;
            let service: Rc<dyn FileSystem> = Rc::new(local);
            ctx.provide(FS, Rc::new(service))?;
            Ok(())
        })
    }
}
