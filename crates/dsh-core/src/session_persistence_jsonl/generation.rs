//! 世代与版本的拒绝面（方案 §5.8 / §5.12 的第 1–5 步）：只看会话目录的目录项与文件名，不读内容。
//!
//! 拒绝顺序固定（§5.12，与上游 `e018ed8` 的 `resolveGenerationInDirectory` / `latestGeneration` 同口径）：
//! 1. 目录里有**另一个物理编码**的**任一**规范世代文件 → `session.format_unsupported`（点名那个文件）；
//!    「两种后缀都叫当前世代」是这一步的特例，不再单列一条（R2 收紧）；
//! 2. 配置的编码里同一后缀有多个世代 → 取数值最高的一个；
//! 3. 最高世代 > 当前（4） → `session.format_unsupported`（方向：升级）；
//! 4. 最高世代 < 4 → `format_status = MigrationRequired`（迁移链另立卡；读 / 写打开都拒，
//!    消息点明「迁移待另立」）；
//! 5. 没有任何可识别的世代文件名 → `session.persistence_not_found`（打开路径）。
//!
//! 本卡不做迁移：遇到历史世代**照拒**，不假绿（AC7 归另立的迁移卡）。

use std::path::{Path, PathBuf};

use crate::error::DshError;
use crate::session::{SessionId, SESSION_FORMAT_VERSION};
use crate::session_persistence::errors;

use super::layout::{parse_generation_log_filename, JsonlCompression};

/// 一次读回 / `stat` 的格式分类（§6.2 `format_status`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatStatus {
    /// 当前世代（v4）可读。
    Current,
    /// 只有历史世代（v0–v3）：`stat` / `list` 报它，打开被拒（迁移待另立）。
    MigrationRequired,
}

/// 目录项选出来的那一个世代。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenerationSelection {
    /// 格式分类（`Current` / `MigrationRequired`）。
    pub format_status: FormatStatus,
    /// 世代号（0 = `session.jsonl`）。
    pub version: u32,
    /// 世代文件的路径。
    pub path: PathBuf,
    /// 该文件的物理编码（后缀）。
    ///
    /// 不变式：分类只在**配置的编码**里取最高（另一编码有任一规范世代就先拒），所以它恒等于后端配置的
    /// `compression`；`backend.rs` 按它落盘（写 / 追加选编码）与配置一致，不是另一份配置。
    pub compression: JsonlCompression,
}

/// 一个编码下数值最高的规范世代（TS 的 `latestGeneration`）。
///
/// 读面（[`classify_generation`]）与写物化（`write::reject_opposite_artifact`）共用它：
/// 「另一个编码有没有世代文件」与「配置的编码里最高是哪个」是同一个判定。
pub(crate) fn latest_generation(
    entries: &[PathBuf],
    compression: JsonlCompression,
) -> Option<(u32, PathBuf)> {
    let mut latest: Option<(u32, PathBuf)> = None;
    for entry in entries {
        let Some(name) = entry.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(version) = parse_generation_log_filename(name, compression) else {
            continue;
        };
        let replace = latest.as_ref().is_none_or(|(best, _)| version > *best);
        if replace {
            latest = Some((version, entry.clone()));
        }
    }
    latest
}

/// 「另一个物理编码里有规范世代文件」的那条拒绝（TS 的 `encodingMismatch`，§5.12 第 1 步）。
///
/// `path` 是**那个文件**的路径（消息点名它）；`version` 是那个文件的世代号；
/// `compression` 是后端**配置的**编码（不是那个文件的编码）。
pub(crate) fn opposite_encoding_refusal(
    path: &Path,
    version: u32,
    compression: JsonlCompression,
) -> DshError {
    errors::format_unsupported(
        path,
        &format!(
            "generation v{version} is stored in the other physical encoding ({}), but this backend is configured for {}",
            compression.other().log_suffix(),
            compression.log_suffix()
        ),
        "a session directory must hold only one physical encoding (remove or move the other file)",
    )
}

/// `stat` / `list` 与读打开用的分类（§5.8 的第 1–4 步；TS 的 `resolveGenerationInDirectory`）。
///
/// `entries` 是会话目录的目录项；非规范世代文件名（临时文件 / 大写 / 前导零）一律忽略。
/// `compression` 是后端**配置的**物理编码：先判**另一个编码**有没有**任一**规范世代文件（有就拒），
/// 再只在配置的编码里取最高世代。
///
/// # Errors
///
/// `session.format_unsupported`：目录里有另一个编码的任一规范世代（点名那个文件），或配置编码里的
/// 最高世代 > 当前（升级方向）。没有任何可识别的世代文件名 → `Ok(None)`（调用方给
/// `session.persistence_not_found`）。
pub fn classify_generation(
    dir: &Path,
    entries: &[PathBuf],
    compression: JsonlCompression,
) -> Result<Option<GenerationSelection>, DshError> {
    if let Some((version, path)) = latest_generation(entries, compression.other()) {
        return Err(opposite_encoding_refusal(&path, version, compression));
    }
    let Some((version, path)) = latest_generation(entries, compression) else {
        return Ok(None);
    };
    if version > SESSION_FORMAT_VERSION {
        return Err(errors::format_unsupported(
            &path,
            &format!("generation v{version} is newer than the current generation v{SESSION_FORMAT_VERSION}"),
            &format!("this build cannot read a newer generation (session directory {}); upgrade the harness", dir.display()),
        ));
    }
    let format_status = if version == SESSION_FORMAT_VERSION {
        FormatStatus::Current
    } else {
        FormatStatus::MigrationRequired
    };
    Ok(Some(GenerationSelection {
        format_status,
        version,
        path,
        compression,
    }))
}

/// 打开路径（读 / 写同一口径，§5.8 第 4 步 + §7.3）。
///
/// 当前世代 → 直接给选中的世代；历史世代 → `session.format_unsupported`（消息点明「迁移待另立」）；
/// 没有可识别的世代 → `session.persistence_not_found`。
///
/// # Errors
///
/// 同 [`classify_generation`] 的两支，加 `session.persistence_not_found` 与历史世代的
/// `session.format_unsupported`。
pub fn resolve_open_generation(
    dir: &Path,
    entries: &[PathBuf],
    id: &SessionId,
    root: &Path,
    compression: JsonlCompression,
) -> Result<GenerationSelection, DshError> {
    match classify_generation(dir, entries, compression)? {
        None => Err(errors::persistence_not_found(id, root)),
        Some(selection) if selection.format_status == FormatStatus::Current => Ok(selection),
        Some(selection) => Err(errors::format_unsupported(
            &selection.path,
            &format!(
                "session {id} in {} has only historical generation v{} (current is v{SESSION_FORMAT_VERSION})",
                dir.display(),
                selection.version
            ),
            "this build has no migration path for historical generations: 迁移待另立 (migration is deferred to a separate card)",
        )),
    }
}
