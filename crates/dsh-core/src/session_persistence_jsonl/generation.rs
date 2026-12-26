//! 世代与版本的拒绝面（方案 §5.8 / §5.12 的第 1–4 步）：只看会话目录的目录项与文件名，不读内容。
//!
//! 拒绝顺序固定（§5.12）：
//! 1. 同一后缀有多个世代 → 取数值最高的一个；
//! 2. 最高世代 > 当前（4） → `session.format_unsupported`（方向：升级）；
//! 3. 目录里**两种后缀**都叫当前世代 → `session.format_unsupported`（点名两个文件）；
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
    pub compression: JsonlCompression,
}

/// 一个后缀下数值最高的世代（TS 的 `latestGeneration`）。
fn latest_for(entries: &[PathBuf], compression: JsonlCompression) -> Option<(u32, PathBuf)> {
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

/// `stat` / `list` 用的分类（§5.8 的第 1–4 步）。
///
/// `entries` 是会话目录的目录项；非规范世代文件名（临时文件 / 大写 / 前导零）一律忽略。
///
/// # Errors
///
/// `session.format_unsupported`：最高世代 > 当前（升级方向），或两种后缀都叫当前世代。
/// 没有任何可识别的世代文件名 → `Ok(None)`（调用方给 `session.persistence_not_found`）。
pub fn classify_generation(
    dir: &Path,
    entries: &[PathBuf],
) -> Result<Option<GenerationSelection>, DshError> {
    let plain = latest_for(entries, JsonlCompression::None);
    let zstd = latest_for(entries, JsonlCompression::Zstd);
    let (version, path, compression) = match (&plain, &zstd) {
        (Some((plain_version, plain_path)), Some((zstd_version, zstd_path))) => {
            if zstd_version > plain_version {
                (*zstd_version, zstd_path.clone(), JsonlCompression::Zstd)
            } else {
                (*plain_version, plain_path.clone(), JsonlCompression::None)
            }
        }
        (Some((version, path)), None) => (*version, path.clone(), JsonlCompression::None),
        (None, Some((version, path))) => (*version, path.clone(), JsonlCompression::Zstd),
        (None, None) => return Ok(None),
    };
    if version > SESSION_FORMAT_VERSION {
        return Err(errors::format_unsupported(
            &path,
            &format!("generation v{version} is newer than the current generation v{SESSION_FORMAT_VERSION}"),
            &format!("this build cannot read a newer generation (session directory {}); upgrade the harness", dir.display()),
        ));
    }
    if let (Some((plain_version, plain_path)), Some((zstd_version, zstd_path))) = (&plain, &zstd) {
        if *plain_version == SESSION_FORMAT_VERSION && *zstd_version == SESSION_FORMAT_VERSION {
            return Err(errors::format_unsupported(
                plain_path,
                &format!("both suffixes name the current generation v{SESSION_FORMAT_VERSION}: {} and {}", plain_path.display(), zstd_path.display()),
                "a session directory must hold at most one current-generation artifact (remove or move one of the two files)",
            ));
        }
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
) -> Result<GenerationSelection, DshError> {
    match classify_generation(dir, entries)? {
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
