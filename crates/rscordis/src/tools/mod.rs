//! `wkg` 适配器（M5 方案 §7.4）：`Transport` 抽象、`ToolError` 与「工具 / M4 的结论 → CLI 码」的转译。
//!
//! - **工具查找**：[wkg::ToolLocator] —— `CORDIS_WKG`（绝对路径）否则 `PATH`；找不到 →
//!   `plugin.tool_missing`（退出 5）。本仓库**不下载、不捆绑**工具。
//! - **argv 形态**：只用参数数组、不经 shell（[wkg::WkgTransport] 里只有 `Command::new(program).args(..)`）。
//! - **超时**：默认 120 s（[wkg::DEFAULT_TIMEOUT_SECS]），可注入（测试用短值）。
//! - **归口**（§7.3 的转译表）：`oci pull` 非 0 / 超时 → `plugin.source_unreachable`（5）；`oci push`
//!   非 0 / 超时 → `plugin.tool_failed`（5）；`pull` 落成的 `.wasm` 不是恰好一个（0 或 ≥2）→
//!   `plugin.package_invalid`（4）；`wkg` 不在 → `plugin.tool_missing`（5）；版本不在线 →
//!   `plugin.tool_version`（5）。
//! - **凭证**：不读、不存、不打印 `wkg` 自己的配置（`wkg config` / docker config 归 `wkg`）。

pub mod wkg;

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::error::{self, CliError};
pub use wkg::{ToolLocator, WkgTransport, WkgVersion, SUPPORTED_VERSION_LINE, TOOL_NAME};

/// 工具失败的类别（§7.4 的 `ToolErrorKind`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolErrorKind {
    /// 工具不在（`CORDIS_WKG` 不合法 / `PATH` 上找不到 / spawn `NotFound`）。
    Missing,
    /// 版本不在支持的线（`wkg --version`）。
    VersionUnsupported,
    /// 工具退出码非 0（或 spawn 失败等非超时失败）。
    Failed,
    /// 超过超时上限后被终止。
    Timeout,
}

/// 工具调用失败（§7.4）：类别 + 退出码（超时 / spawn 失败为 `None`）+ stderr 全量。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolError {
    /// 失败类别。
    pub kind: ToolErrorKind,
    /// 进程退出码；超时、spawn 失败与版本不符没有（`None`）。
    pub exit: Option<i32>,
    /// stderr 全量（消息里只带前 3 行，`--verbose` 给全量）；`Missing` / `VersionUnsupported` 时是原因
    /// 或实际版本文本。
    pub stderr: String,
    /// 超时上限（只在 `Timeout` 时有值；进错误消息的「超时秒数」）。
    pub timeout: Option<Duration>,
}

impl ToolError {
    /// 工具找不到。
    pub fn missing(detail: impl Into<String>) -> Self {
        Self {
            kind: ToolErrorKind::Missing,
            exit: None,
            stderr: detail.into(),
            timeout: None,
        }
    }

    /// 工具非 0 退出（`exit` 是退出码；信号终止等为 `None`）。
    pub fn failed(exit: Option<i32>, stderr: impl Into<String>) -> Self {
        Self {
            kind: ToolErrorKind::Failed,
            exit,
            stderr: stderr.into(),
            timeout: None,
        }
    }

    /// 工具版本不在支持的线（`actual` 是实际版本或原始输出文本）。
    ///
    /// `exit` 是 `None`：`wkg --version` 自己是成功退出的，失败的是「版本不在线」这条判据，
    /// 不是一个进程退出码（与 [`ToolError`] 的字段文档一致）。
    pub fn version_unsupported(actual: impl Into<String>) -> Self {
        Self {
            kind: ToolErrorKind::VersionUnsupported,
            exit: None,
            stderr: actual.into(),
            timeout: None,
        }
    }

    /// 工具超时（已被终止）。
    pub fn timeout(timeout: Duration, stderr: impl Into<String>) -> Self {
        Self {
            kind: ToolErrorKind::Timeout,
            exit: None,
            stderr: stderr.into(),
            timeout: Some(timeout),
        }
    }
}

/// `push` 的结论：推上去的 ref 与工具报的 manifest digest（拿不到为 `None`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushedArtifact {
    /// 推的 ref。
    pub reference: String,
    /// 工具输出里的 `sha256:<64 hex>`（`publish` 的 `digest` 字段用）。
    pub digest: Option<String>,
}

/// `pull` 的失败：工具错误、落盘个数不对、列目录失败三类。
///
/// 落盘个数不对（0 或 ≥2 个 `.wasm`）不是 `ToolErrorKind` 的一种（§7.4 的四类里没有它），
/// 它归 `plugin.package_invalid`（退出 4）、工具错误归退出 5 —— 两个码不一样，所以分开一路。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullError {
    /// 工具调用本身失败（缺失 / 版本不符 / 非 0 / 超时）。
    Tool(ToolError),
    /// 拉完目录里的 `.wasm` 不是恰好一个（`found` 是 `.wasm` 文件名，`detail` 是目录清单）。
    Artifacts {
        /// 拉的那个 ref。
        reference: String,
        /// 落盘目录。
        dir: PathBuf,
        /// 目录里的 `.wasm` 文件名（升序）。
        found: Vec<String>,
        /// 目录清单（只在 `--verbose` 下打印）。
        detail: Option<String>,
    },
    /// 本地列目录失败（`plugin.internal`，退出 1）。
    Io {
        /// 出错的路径。
        path: PathBuf,
        /// 原因。
        message: String,
    },
}

/// 分发工具抽象（§7.4 的两条动作）：未来换工具 / 加签名只换实现，命令面与锁不变。
pub trait Transport {
    /// 拉一个组件到 `into` 目录：落成**恰好一个** `.wasm`，返回它的路径。
    fn pull(&self, reference: &str, into: &Path) -> Result<PathBuf, PullError>;
    /// 把一个组件推到 `reference`。
    fn push(&self, reference: &str, component: &Path) -> Result<PushedArtifact, ToolError>;
}

/// 工具动作（转译时判归口用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolOperation {
    /// `wkg oci pull <ref> -o <dir>/<name>.wasm`
    Pull,
    /// `wkg oci push <ref> <file.wasm>`
    Push,
    /// `wkg --version`
    VersionCheck,
}

impl ToolOperation {
    fn command_target(&self, reference: Option<&str>) -> String {
        match (self, reference) {
            (Self::Pull, Some(reference)) => format!("{TOOL_NAME} oci pull {reference}"),
            (Self::Push, Some(reference)) => format!("{TOOL_NAME} oci push {reference}"),
            (Self::VersionCheck, _) => format!("{TOOL_NAME} --version"),
            (Self::Pull, None) => format!("{TOOL_NAME} oci pull"),
            (Self::Push, None) => format!("{TOOL_NAME} oci push"),
        }
    }

    fn operation_word(&self) -> &'static str {
        match self {
            Self::Pull => "pull",
            Self::Push => "push",
            Self::VersionCheck => "--version",
        }
    }
}

/// 工具错误 → CLI 错误（§7.3 的转译表逐行落地）。
///
/// - `Missing` → `plugin.tool_missing`（5）：工具名 + 需要的版本线；
/// - `VersionUnsupported` → `plugin.tool_version`（5）：实际版本 + 期望线；
/// - `Timeout` → 退出 5：`pull` 归 `plugin.source_unreachable`、`push` / 版本检查归
///   `plugin.tool_failed`，消息写清超时秒数；
/// - `Failed` → `pull` 归 `plugin.source_unreachable`（ref + stderr 前 3 行 + 离线入口提示）、
///   `push` / 版本检查归 `plugin.tool_failed`（工具名 + 退出码 + stderr 前 3 行）。
pub fn translate_tool_error(
    operation: ToolOperation,
    reference: Option<&str>,
    error: &ToolError,
) -> CliError {
    match error.kind {
        ToolErrorKind::Missing => error::tool_missing(SUPPORTED_VERSION_LINE, &error.stderr),
        ToolErrorKind::VersionUnsupported => {
            error::tool_version(&error.stderr, SUPPORTED_VERSION_LINE)
        }
        ToolErrorKind::Timeout => {
            let timeout = error.timeout.unwrap_or_default();
            error::tool_timed_out(
                operation.operation_word(),
                reference,
                timeout,
                &error.stderr,
            )
        }
        ToolErrorKind::Failed => {
            let detail = if error.stderr.is_empty() {
                None
            } else {
                Some(error.stderr.clone())
            };
            match operation {
                ToolOperation::Pull => error::pull_failed(
                    reference.unwrap_or("(unknown ref)"),
                    error.exit,
                    &error.stderr,
                    detail,
                ),
                ToolOperation::Push | ToolOperation::VersionCheck => error::tool_failed(
                    &operation.command_target(reference),
                    error.exit,
                    &error.stderr,
                    detail,
                ),
            }
        }
    }
}

/// `pull` 的失败 → CLI 错误：工具错误按上表转译；落成个数不对 → `plugin.package_invalid`（4）。
pub fn translate_pull_error(reference: &str, error: &PullError) -> CliError {
    match error {
        PullError::Tool(tool) => translate_tool_error(ToolOperation::Pull, Some(reference), tool),
        PullError::Artifacts {
            reference,
            dir,
            found,
            detail,
        } => error::pull_artifact_count(reference, dir, found, detail.clone()),
        PullError::Io { path, message } => error::CliError::new(
            error::INTERNAL,
            format!("cannot list {}: {message}", path.display()),
        ),
    }
}

/// 从工具输出里抽 `sha256:<64 hex>`（`push` 的 manifest digest）。
pub fn extract_digest(text: &str) -> Option<String> {
    let marker = "sha256:";
    let mut rest = text;
    while let Some(index) = rest.find(marker) {
        let after = &rest[index + marker.len()..];
        let hex: String = after.chars().take(64).collect();
        if hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(format!("{marker}{hex}"));
        }
        rest = &rest[index + marker.len()..];
    }
    None
}
