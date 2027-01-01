//! 文件系统接缝的端口：`FileSystem` trait + 服务键 `FS`（方案 §6.1 + v1.1 §5 + v1.3 §3）。
//!
//! **21 个方法 = 16 个必须实现 + 5 个带默认实现**（v1.3 §3 的计数口径；`ALL` 式的逐项点名见下表）：
//!
//! | 必须实现（16） | 身份 / 读 / 写 |
//! |---|---|
//! | 身份 | `resolve` / `process_path` / `file_url` / `contains` |
//! | 读 | `stat` / `lstat` / `read_text` / `stream_text` / `read_bytes` / `read_byte_range` / `list_dir` |
//! | 写 / 改 | `write_text` / `edit_text` / `patch_text` / `delete_file` / `move_file` |
//! | 默认实现（5） | `process_path_from_host_path`（`None`）/ `write_bytes`（拒 `FS_IO_ERROR`）/ `sandbox_mode`（`None`）/ `read_regular`（组合默认实现，D-P1-07-03）/ `watch`（默认拒，v1.3 §3.3） |
//!
//! 服务键与 `SANDBOX` 同形（M1 已核）：`ServiceKey<Rc<dyn FileSystem>>`；提供方写
//! `ctx.provide(&FS, Rc::new(Rc::new(impl)))`，消费方经 `ctx.get(&FS)` 拿 `Rc<Rc<dyn FileSystem>>`
//! 再 auto-deref 调方法。
//!
//! **类型面依赖**（v1.3 §1.2）：只有三个值类型 —— [`crate::cancel::CancelToken`]、
//! `crate::sandbox::{SandboxMode, SandboxExecutionPolicy}`、[`crate::fs_patch::PatchHunk`]；
//! 不 `use` 任何服务模块、不 `use crate::sandbox_policy`（不变式 I2）。
//!
//! **默认实现都是「不支持」型**（D-P1-07-04）：后端不写就有正确行为 —— 读走组合、写字节拒、
//! 能力位 `None`、`watch` 拒、宿主路径映射 `None`。

use std::rc::Rc;

use cordis_core::ServiceKey;

use crate::cancel::CancelToken;
use crate::fs::error::{FsErrorCode, FsFault};
use crate::fs::values::{
    FsDeleteOutcome, FsDirEntry, FsEditOutcome, FsEditRequest, FsInfo, FsKind, FsMoveOutcome,
    FsPathInfo, FsRegularRead, FsTarget, FsVersion, FsWriteIntent, FsWriteOutcome, MoveOptions,
};
use crate::fs_patch::PatchHunk;
use crate::sandbox::{SandboxExecutionPolicy, SandboxMode};

/// 服务键：`fs`（方案 §6.1；`ServiceKey<Rc<dyn FileSystem>>`，与 `SANDBOX` 同形）。
pub const FS: ServiceKey<Rc<dyn FileSystem>> = ServiceKey::new("fs");

/// `watch` 的释放句柄（v1.3 §3.3 的占位签名）：调用它关掉一个已建立的观察。
///
/// P1 **没有实现者、没有调用者**：所有后端走 trait 的默认拒绝，这个别名只是把签名钉住 ——
/// 批次 2 做真实现时允许改签名（加性调整，改的人负责回写 §6.1 与账本行）。
pub type FsWatchDisposer = Rc<dyn Fn() -> Result<(), FsFault>>;

/// 一个执行世界的文件系统后端（上游 `FileSystem` 抽象类）：**21 个方法 = 16 必须 + 5 默认**。
///
/// 后端的义务（方案 §6.1）：目标必须跨别名保持同一身份；读只暴露普通 UTF-8 文本或带码的失败；
/// 列表稳定且不带内容；单文件发布是原子的；移动允许在发布目标后留下源。
/// 可选的守卫（[`FsWriteIntent`] / 版本令牌）只加 stale 保护，不改无守卫的行为契约。
pub trait FileSystem {
    // —— 身份 ——

    /// 把模型 / 插件给的路径解析成稳定的目标；相对路径按 `cwd` 解析（`None` = 后端自己的缺省）。
    ///
    /// # Errors
    ///
    /// `FS_NOT_FOUND`（空路径 / 父段不是目录 / 父段跨缺失目录）、`FS_ABORTED`（取消），
    /// 其它按 errno 归类。
    fn resolve(
        &self,
        path: &str,
        cwd: Option<&str>,
        cancel: Option<&CancelToken>,
    ) -> Result<FsTarget, FsFault>;

    /// 返回该文件系统执行世界里子进程能打开的绝对路径（与 `target_key` 刻意分开：消费方可以把
    /// 这个值交给别的 OS 能力，但继续把目标键当不透明串）。
    fn process_path(&self, target: &FsTarget) -> String;

    /// 把宿主文件系统里的绝对路径映射进本执行世界（两者指同一份文件时才映射）。
    ///
    /// 默认实现回 `None`（= 本执行世界读不到那份宿主文件；D-P1-07-04）。
    fn process_path_from_host_path(&self, _host_path: &str) -> Option<String> {
        None
    }

    /// 返回目标在本执行世界里的规范 `file:` URI（编码由后端负责，D-P1-07-09）。
    fn file_url(&self, target: &FsTarget) -> String;

    /// `child` 是否落在 `parent` 里面（含 `parent == child`）。
    fn contains(&self, parent: &FsTarget, child: &FsTarget) -> bool;

    // —— 读 ——

    /// 探目标元数据（**跟**符号链）：目标不在场回 `Ok(None)`。
    ///
    /// # Errors
    ///
    /// 按 errno 归类；取消 ⇒ `FS_ABORTED`。
    fn stat(
        &self,
        target: &FsTarget,
        cancel: Option<&CancelToken>,
    ) -> Result<Option<FsInfo>, FsFault>;

    /// 按路径探元数据，**不跟**末段符号链（所以能报 `Symlink`）：路径不在场回 `Ok(None)`。
    ///
    /// # Errors
    ///
    /// 同 [`FileSystem::stat`]。
    fn lstat(
        &self,
        path: &str,
        cwd: Option<&str>,
        cancel: Option<&CancelToken>,
    ) -> Result<Option<FsPathInfo>, FsFault>;

    /// 整读一份普通 UTF-8 文本（剥首个 BOM；前 8192 字节采样含 NUL ⇒ `FS_NOT_TEXT`）。
    ///
    /// # Errors
    ///
    /// `FS_NOT_REGULAR_FILE` / `FS_NOT_TEXT`（`binary file` / `invalid UTF-8 text`）/
    /// `FS_ABORTED` / errno 归类。
    fn read_text(&self, target: &FsTarget, cancel: Option<&CancelToken>)
        -> Result<String, FsFault>;

    /// 流式读文本：一次一块 `String`，块边界没有语义（末块给出最后一个字符）。
    ///
    /// 每块走与整读相同的 NUL 采样 / UTF-8 规则；不完整字符 ⇒ `FS_NOT_TEXT`。
    ///
    /// # Errors
    ///
    /// 同 [`FileSystem::read_text`]。
    fn stream_text(
        &self,
        target: &FsTarget,
        cancel: Option<&CancelToken>,
    ) -> Result<Box<dyn Iterator<Item = Result<String, FsFault>> + '_>, FsFault>;

    /// 读原始字节（**不解码**、不判二进制），`max_bytes` 是上界。
    ///
    /// # Errors
    ///
    /// `FS_TOO_LARGE`（消息带实际字节数与上限）/ `FS_NOT_REGULAR_FILE` / `FS_ABORTED` /
    /// errno 归类。
    fn read_bytes(
        &self,
        target: &FsTarget,
        cancel: Option<&CancelToken>,
        max_bytes: u64,
    ) -> Result<Vec<u8>, FsFault>;

    /// 从 `offset` 读至多 `length` 字节（窗口即上界，不整读文件；越尾 ⇒ 短读 / 空）。
    ///
    /// # Errors
    ///
    /// `FS_NOT_REGULAR_FILE` / `FS_ABORTED` / errno 归类。
    fn read_byte_range(
        &self,
        target: &FsTarget,
        offset: u64,
        length: u64,
        cancel: Option<&CancelToken>,
    ) -> Result<Vec<u8>, FsFault>;

    /// 列目录的直接子项（只带元数据与已解析目标，**不读内容**；名序 = UTF-8 字节序，D-P1-07-08）。
    ///
    /// # Errors
    ///
    /// `FS_NOT_FOUND`（缺失）/ `FS_NOT_DIRECTORY`（不是目录）/ `FS_ABORTED` / errno 归类。
    fn list_dir(
        &self,
        target: &FsTarget,
        cancel: Option<&CancelToken>,
    ) -> Result<Vec<FsDirEntry>, FsFault>;

    // —— 写 / 改 ——

    /// 整文件写文本：先守卫、再原子发布；`expected` 为 `None` 时是无守卫写。
    ///
    /// `sandbox_policy` 是上游的 per-call 策略：**裸后端忽略它**，围栏后端按它判（§6.5）。
    /// `before` / `after` 都 LF 归一。
    ///
    /// # Errors
    ///
    /// `FS_NOT_REGULAR_FILE` / `FS_STALE_VERSION` / `FS_NOT_OBSERVED` / `FS_SANDBOX_DENIED` /
    /// `FS_ABORTED` / errno 归类（`EACCES` / `EPERM` ⇒ `FS_PERMISSION_DENIED`）。
    fn write_text(
        &self,
        target: &FsTarget,
        content: &str,
        expected: Option<&FsWriteIntent>,
        cancel: Option<&CancelToken>,
        sandbox_policy: Option<&SandboxExecutionPolicy>,
    ) -> Result<FsWriteOutcome, FsFault>;

    /// 原样写字节（不解码、不归一、无 basis）：结果只报 operation 与 version。
    ///
    /// 默认实现**拒**（`FS_IO_ERROR` + `This filesystem provider cannot write bytes.`，上游基类
    /// 同一条消息；D-P1-07-04）。`sandbox_policy` 的口径同 [`FileSystem::write_text`]。
    ///
    /// # Errors
    ///
    /// 默认实现恒 `FS_IO_ERROR`；实现方按 [`FileSystem::write_text`] 的码表。
    fn write_bytes(
        &self,
        _target: &FsTarget,
        _data: &[u8],
        _expected: Option<&FsWriteIntent>,
        _cancel: Option<&CancelToken>,
        _sandbox_policy: Option<&SandboxExecutionPolicy>,
    ) -> Result<FsWriteOutcome, FsFault> {
        Err(FsFault {
            code: FsErrorCode::FsIoError,
            message: "This filesystem provider cannot write bytes.".to_string(),
        })
    }

    /// 字面量替换编辑：**守卫先于匹配**，LF 归一后匹配、写回保留原行尾风格。
    ///
    /// `expected_version` 是版本守卫（`None` = 无守卫）；`sandbox_policy` 口径同
    /// [`FileSystem::write_text`]。
    ///
    /// # Errors
    ///
    /// `FS_STALE_VERSION`（优先）/ `FS_NOT_REGULAR_FILE` / `FS_NOT_TEXT` / `FS_EDIT_NOT_FOUND` /
    /// `FS_AMBIGUOUS_EDIT` / `FS_SANDBOX_DENIED` / `FS_ABORTED` / errno 归类。
    fn edit_text(
        &self,
        target: &FsTarget,
        edit: &FsEditRequest,
        expected_version: Option<&FsVersion>,
        cancel: Option<&CancelToken>,
        sandbox_policy: Option<&SandboxExecutionPolicy>,
    ) -> Result<FsEditOutcome, FsFault>;

    /// 应用补丁块（`hunks` 由 `fs_patch` 的纯算法给出）：守卫先于匹配，失配 ⇒ `FS_PATCH_MISMATCH`。
    ///
    /// `expected_version` 与 `sandbox_policy` 的口径同 [`FileSystem::edit_text`]。
    ///
    /// # Errors
    ///
    /// `FS_STALE_VERSION` / `FS_PATCH_MISMATCH` / `FS_NOT_REGULAR_FILE` / `FS_NOT_TEXT` /
    /// `FS_SANDBOX_DENIED` / `FS_ABORTED` / errno 归类。
    fn patch_text(
        &self,
        target: &FsTarget,
        hunks: &[PatchHunk],
        expected_version: Option<&FsVersion>,
        cancel: Option<&CancelToken>,
        sandbox_policy: Option<&SandboxExecutionPolicy>,
    ) -> Result<FsEditOutcome, FsFault>;

    /// 守卫删除：守卫（先于任何删除动作）→ `before` basis → 取消检查点 → 删。
    ///
    /// # Errors
    ///
    /// `FS_STALE_VERSION` / `FS_NOT_REGULAR_FILE` / `FS_PERMISSION_DENIED`（`EACCES` / `EPERM`）/
    /// `FS_IO_ERROR` / `FS_SANDBOX_DENIED` / `FS_ABORTED`。
    fn delete_file(
        &self,
        target: &FsTarget,
        expected_version: Option<&FsVersion>,
        cancel: Option<&CancelToken>,
        sandbox_policy: Option<&SandboxExecutionPolicy>,
    ) -> Result<FsDeleteOutcome, FsFault>;

    /// 移动：同靶 ⇒ `FS_SAME_TARGET`；源守卫 → 目标守卫 →（有 `hunks` 就）读源 + 应用 → 发布目标
    /// → 删源。
    ///
    /// **删源失败不是错误**：结果回 `Ok`，`source_deleted: false` + `source_failure: Some(…)`
    /// （不变式 I16）。
    ///
    /// # Errors
    ///
    /// `FS_SAME_TARGET` / `FS_STALE_VERSION` / `FS_NOT_OBSERVED` / `FS_NOT_REGULAR_FILE` /
    /// `FS_PATCH_MISMATCH` / `FS_SANDBOX_DENIED` / `FS_ABORTED` / errno 归类。
    fn move_file(
        &self,
        source: &FsTarget,
        destination: &FsTarget,
        options: &MoveOptions,
        cancel: Option<&CancelToken>,
        sandbox_policy: Option<&SandboxExecutionPolicy>,
    ) -> Result<FsMoveOutcome, FsFault>;

    // —— 能力位与复合读 ——

    /// 本后端**默认**强制的沙箱模式；不围栏的后端回 `None`（默认实现，D-P1-07-04）。
    ///
    /// 工具层读这个能力位来决定是否如实暴露升级字段；会话级覆盖可以让实际模式更窄或更宽，所以
    /// 严格加宽判定按每次调用做，不由这个默认相对事实编码。
    fn sandbox_mode(&self) -> Option<SandboxMode> {
        None
    }

    /// 一次复合读：解析 + `stat` +（需要时）整读，四态见 [`FsRegularRead`]（D-P1-07-03）。
    ///
    /// 默认实现 = `resolve` → `stat` → 种类判 → 阈值判 → `read_text`：
    ///
    /// 1. `stat` 回 `None` ⇒ `Absent`；
    /// 2. 种类不是 `File` ⇒ `NotFile`（目录 / 特殊文件，不进读）；
    /// 3. `stream_min_size` 给了且 `size` 已知且 `size >= 阈值` ⇒ `Stream`（**不读内容**）；
    /// 4. 否则 `read_text` ⇒ `File`。
    ///
    /// `size` 未知（`None`）时不流式（退回整读）：阈值比较只在 `size` 已知时才成立。
    ///
    /// # Errors
    ///
    /// 透传 `resolve` / `stat` / `read_text` 的失败。
    fn read_regular(
        &self,
        path: &str,
        cwd: Option<&str>,
        cancel: Option<&CancelToken>,
        stream_min_size: Option<u64>,
    ) -> Result<FsRegularRead, FsFault> {
        let target = self.resolve(path, cwd, cancel)?;
        let Some(info) = self.stat(&target, cancel)? else {
            return Ok(FsRegularRead::Absent { target });
        };
        if info.kind != FsKind::File {
            return Ok(FsRegularRead::NotFile { target, info });
        }
        if let (Some(min), Some(size)) = (stream_min_size, info.size) {
            if size >= min {
                return Ok(FsRegularRead::Stream { target, info });
            }
        }
        let content = self.read_text(&target, cancel)?;
        Ok(FsRegularRead::File {
            target,
            info,
            content,
        })
    }

    /// 观察一个目标（**P1 无实现者、无调用者**：所有后端走默认拒绝，v1.3 §3.3 的占位签名）。
    ///
    /// 默认实现**拒**（`FS_IO_ERROR` + `Filesystem watching is not supported by this provider.`，
    /// 上游基类同一条消息；方案 E1：`watch` 的依赖面决策留给批次 2）。
    ///
    /// # Errors
    ///
    /// 默认实现恒 `FS_IO_ERROR`。
    fn watch(
        &self,
        _target: &FsTarget,
        _changed: &mut dyn FnMut(Option<&FsFault>),
        _cancel: Option<&CancelToken>,
    ) -> Result<FsWatchDisposer, FsFault> {
        Err(FsFault {
            code: FsErrorCode::FsIoError,
            message: "Filesystem watching is not supported by this provider.".to_string(),
        })
    }
}
