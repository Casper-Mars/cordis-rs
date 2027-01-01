//! 变更路径（P1-07 / T2；方案 v1.0 §7.2 + v1.1 §7 + v1.7；账本 P107-B17 / B20…B23 / B63…B68）。
//!
//! | 函数 | 规则 |
//! |---|---|
//! | [`write_text`] | 守卫 →（旧文件可读时）bounded basis → 原子发布 → 写后取版本；`after` 是写入内容的 LF 归一 |
//! | [`write_bytes`] | 守卫 → 原样字节发布（不解码、不归一、无 basis）；结果只报 operation + version |
//! | [`edit_text`] | 守卫**先于**匹配 → 读全文（NUL / 非法 UTF-8 ⇒ `FS_NOT_TEXT`）→ LF 归一上逐字匹配 → 按原行尾风格写回 |
//! | [`patch_text`] | 版本守卫（load）→ 读 → `apply_hunks`（失配 `FS_PATCH_MISMATCH`，消息带 hunk 行号与 stage）→ 同版本守卫（store）→ 写回 |
//! | [`delete_file`] | 守卫 → bounded basis → 取消检查点（**移除前**）→ 删 → 归码（`cannot delete "<display>": …`） |
//! | [`move_file`] | 同靶 `FS_SAME_TARGET` → 源守卫 → 目标守卫 →（有 hunks）读源 + 应用 → 发布目标（权限位与行尾**取源**）→ 删源：**失败不是错误**（`Ok` + `source_deleted: false` + `source_failure`，I16） |
//!
//! 写回的行尾风格：`crlf_of` 采样**前 4096 个 UTF-16 码元**（D-P1-07-10 / E15）；`before` / `after` 恒 LF 归一。
//!
//! 取消检查点（§7.6 + v1.1 §7）：每个变更方法入口一次（`<verb> aborted`，谓词 `write` / `edit` / `patch` /
//! `delete` / `move`），发布路径里再三次（建 staging 前、建目录后、`sync_all` 后**提交点**）。
//! **提交点之后不再读令牌**（发布一旦提交、删除一旦发生，取消不回退）：`move_file` 的发布传
//! `cancellable: false`，删源与返回都不检查。
//!
//! ## 与上游的一处对账（取消消息的动词）
//!
//! 上游的取消检查点散在内部步骤里（删除先撞上 `basis` 的 `read aborted`、补丁 / 移动先撞上
//! `readForEdit` 的 `edit aborted`）；方案 §7.6 / v1.1 §7 的检查点表把「守卫前」记在方法入口、消息
//! 口径是 `<verb> aborted`（`write_text` / `write_bytes` / `edit_text` / `patch_text` / `delete_file` /
//! `move_file`）。本模块按**方案表**在入口用方法自己的动词检查（`delete aborted` / `patch aborted` /
//! `move aborted`），内部步骤的动词（`read` / `edit` / `write`）保持不变（单线程里入口已拦，内部只兜
//! 「守卫与提交之间被取消」）。码恒 `FS_ABORTED`。
//!
//! ## 边界
//!
//! 不 `use` 任何服务模块（I2 / I3）；`use` 面 = `crate::fs` / `crate::fs_patch` / `crate::cancel` +
//! `std::fs`（含 `std::os::unix::fs::MetadataExt` 取旧 mode）/ `std::path`。

use std::fs as stdfs;
use std::fs::Metadata;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use crate::cancel::CancelToken;
use crate::fs::{
    FsDeleteOutcome, FsEditOutcome, FsEditRequest, FsErrorCode, FsFault, FsMoveOutcome,
    FsMoveSourceFailure, FsTarget, FsVersion, FsWriteIntent, FsWriteOutcome, MoveOptions,
    WriteOperation,
};
use crate::fs_patch::{apply_hunks, ApplyHunksResult, PatchHunk};

use super::check_aborted;
use super::publish::{basis, publish, version_of, PublishContent, PublishOptions};
use super::read::{normalize_lf, read_for_edit, restore_line_endings};

/// `EACCES`（POSIX：读 / 写权限被拒）。
const EACCES: i32 = 13;
/// `EPERM`（POSIX：操作不被允许）。
const EPERM: i32 = 1;

/// 整文件写文本（§7.2 / B17 / B20）：先守卫、再原子发布；`expected` 为 `None` 时是无守卫写。
///
/// `before` 只在「旧文件在场且**新写内容**的字节长 < `basis_max_bytes`」时读（独占上界）；取不到 ⇒ `None`。
/// `after` 是写入内容去掉 `\r\n` 的 LF 归一结果（不是磁盘上的原样字节）。
///
/// # Errors
///
/// `FS_NOT_REGULAR_FILE` / `FS_STALE_VERSION` / `FS_NOT_OBSERVED` / `FS_ABORTED` / 写失败归码（`write_failure`）。
pub fn write_text(
    target: &FsTarget,
    content: &str,
    expected: Option<&FsWriteIntent>,
    cancel: Option<&CancelToken>,
    basis_max_bytes: u64,
) -> Result<FsWriteOutcome, FsFault> {
    check_aborted("write", cancel)?;
    let path = Path::new(target.target_key.as_str());
    let display = target.display_path.as_str();
    let existing = write_target(path, display, expected)?;
    let before = match &existing {
        Some(_) if (content.len() as u64) < basis_max_bytes => {
            basis(path, basis_max_bytes, cancel)?
        }
        _ => None,
    };
    publish(
        path,
        display,
        PublishContent::Text(content),
        existing.as_ref().map(file_mode),
        &PublishOptions {
            create_if_absent: matches!(expected, Some(FsWriteIntent::CreateIfAbsent)),
            cancellable: true,
        },
        cancel,
    )?;
    let version = version_after(path)?;
    let operation = operation_of(existing.is_some());
    Ok(FsWriteOutcome {
        operation,
        version,
        before,
        after: normalize_lf(content),
    })
}

/// 原样写字节（B21）：不解码、不归一、无 basis；结果只报 operation 与 version。
///
/// `FsWriteOutcome` 没有独立的字节结果类型（v1.3 §3 的 21 个方法签名固定回它）：`before` 恒 `None`、
/// `after` 恒空串占位 —— 有效信息是 `operation` 与 `version`（磁盘字节以盘上为准）。
///
/// # Errors
///
/// 同 [`write_text`]。
pub fn write_bytes(
    target: &FsTarget,
    data: &[u8],
    expected: Option<&FsWriteIntent>,
    cancel: Option<&CancelToken>,
) -> Result<FsWriteOutcome, FsFault> {
    check_aborted("write", cancel)?;
    let path = Path::new(target.target_key.as_str());
    let display = target.display_path.as_str();
    let existing = write_target(path, display, expected)?;
    publish(
        path,
        display,
        PublishContent::Bytes(data),
        existing.as_ref().map(file_mode),
        &PublishOptions {
            create_if_absent: matches!(expected, Some(FsWriteIntent::CreateIfAbsent)),
            cancellable: true,
        },
        cancel,
    )?;
    let version = version_after(path)?;
    Ok(FsWriteOutcome {
        operation: operation_of(existing.is_some()),
        version,
        before: None,
        after: String::new(),
    })
}

/// 字面量替换编辑（§7.2 / B22 / B23）：**守卫先于匹配**；LF 归一后匹配、按原行尾风格写回。
///
/// 空 `old_string` / 0 命中 ⇒ `FS_EDIT_NOT_FOUND`；多命中且 `!replace_all` ⇒ `FS_AMBIGUOUS_EDIT`。
///
/// # Errors
///
/// `FS_STALE_VERSION`（优先）/ `FS_NOT_REGULAR_FILE` / `FS_NOT_TEXT` / `FS_EDIT_NOT_FOUND` /
/// `FS_AMBIGUOUS_EDIT` / `FS_ABORTED` / 写失败归码。
pub fn edit_text(
    target: &FsTarget,
    edit: &FsEditRequest,
    expected_version: Option<&FsVersion>,
    cancel: Option<&CancelToken>,
) -> Result<FsEditOutcome, FsFault> {
    check_aborted("edit", cancel)?;
    let path = Path::new(target.target_key.as_str());
    let display = target.display_path.as_str();
    let existing = require_file(path, display, "edit", expected_version)?;
    let (before, crlf) = read_for_edit(path, display, cancel)?;
    let after = literal_edit(&before, edit, display)?;
    let stored = restore_line_endings(&after, crlf);
    publish(
        path,
        display,
        PublishContent::Text(&stored),
        Some(file_mode(&existing)),
        &PublishOptions {
            create_if_absent: false,
            cancellable: true,
        },
        cancel,
    )?;
    let version = version_after(path)?;
    Ok(FsEditOutcome {
        version,
        before,
        after,
    })
}

/// 应用补丁块（v1.1 §7 / B68）：守卫（load）→ 读 → `apply_hunks` → 同一版本守卫（store）→ 按原行尾写回。
///
/// 失配 ⇒ `FS_PATCH_MISMATCH`，消息 `cannot patch "<display>": hunk at patch line <hunkLineNumber> (<stage>) does not match`。
///
/// # Errors
///
/// `FS_STALE_VERSION` / `FS_PATCH_MISMATCH` / `FS_NOT_REGULAR_FILE` / `FS_NOT_TEXT` / `FS_ABORTED` /
/// 写失败归码。
pub fn patch_text(
    target: &FsTarget,
    hunks: &[PatchHunk],
    expected_version: Option<&FsVersion>,
    cancel: Option<&CancelToken>,
) -> Result<FsEditOutcome, FsFault> {
    check_aborted("patch", cancel)?;
    let path = Path::new(target.target_key.as_str());
    let display = target.display_path.as_str();
    // load：版本守卫（先于匹配）。
    let loaded = require_file(path, display, "patch", expected_version)?;
    let loaded_version = version_of(&loaded);
    let (before, crlf) = read_for_edit(path, display, cancel)?;
    let after = patched(display, &before, hunks)?;
    // store：同一版本守卫（读与写之间被改过 ⇒ FS_STALE_VERSION）。
    let existing = require_file(path, display, "patch", Some(&loaded_version))?;
    let stored = restore_line_endings(&after, crlf);
    publish(
        path,
        display,
        PublishContent::Text(&stored),
        Some(file_mode(&existing)),
        &PublishOptions {
            create_if_absent: false,
            cancellable: true,
        },
        cancel,
    )?;
    let version = version_after(path)?;
    Ok(FsEditOutcome {
        version,
        before,
        after,
    })
}

/// 守卫删除（v1.1 §7 / B63 / B64）：守卫 → bounded basis → 取消检查点（**移除前**）→ 删 → 归码。
///
/// # Errors
///
/// `FS_STALE_VERSION` / `FS_NOT_REGULAR_FILE` / `FS_PERMISSION_DENIED`（`EACCES` / `EPERM`）/
/// `FS_IO_ERROR` / `FS_ABORTED`。
pub fn delete_file(
    target: &FsTarget,
    expected_version: Option<&FsVersion>,
    cancel: Option<&CancelToken>,
    basis_max_bytes: u64,
) -> Result<FsDeleteOutcome, FsFault> {
    check_aborted("delete", cancel)?;
    let path = Path::new(target.target_key.as_str());
    let display = target.display_path.as_str();
    require_file(path, display, "delete", expected_version)?;
    let before = basis(path, basis_max_bytes, cancel)?;
    // 移除前（最后一个可取消点）。
    check_aborted("delete", cancel)?;
    remove_file(path, display)?;
    Ok(FsDeleteOutcome { before })
}

/// 移动（v1.1 §7 / B65 / B66 / B67）：同靶 `FS_SAME_TARGET` → 源守卫 → 目标守卫 →（有 hunks）读源 +
/// 应用 → 发布目标（**权限位与行尾取源**）→ 删源。
///
/// **删源失败不是错误**：结果 `Ok`、`source_deleted: false` + `source_failure: Some({code, message})`
/// （不变式 I16）。提交点（发布前）一次取消检查；提交之后（发布 + 删源 + 返回）不再读令牌。
///
/// # Errors
///
/// `FS_SAME_TARGET` / `FS_STALE_VERSION` / `FS_NOT_OBSERVED` / `FS_NOT_REGULAR_FILE` /
/// `FS_PATCH_MISMATCH` / `FS_ABORTED` / 写失败归码。
pub fn move_file(
    source: &FsTarget,
    destination: &FsTarget,
    options: &MoveOptions,
    cancel: Option<&CancelToken>,
    basis_max_bytes: u64,
) -> Result<FsMoveOutcome, FsFault> {
    check_aborted("move", cancel)?;
    if source.target_key == destination.target_key {
        return Err(FsFault::new(
            FsErrorCode::FsSameTarget,
            format!("cannot move \"{}\" to itself", source.display_path),
        ));
    }
    let source_path = Path::new(source.target_key.as_str());
    let source_display = source.display_path.as_str();
    let dest_path = Path::new(destination.target_key.as_str());
    let dest_display = destination.display_path.as_str();
    // load：源守卫 → 目标守卫 → 读源文本。
    let source_info = require_file(
        source_path,
        source_display,
        "move",
        options.expected_source.as_ref(),
    )?;
    write_target(
        dest_path,
        dest_display,
        options.expected_destination.as_ref(),
    )?;
    let (content, crlf) = read_for_edit(source_path, source_display, cancel)?;
    let loaded_version = version_of(&source_info);
    let after = match &options.hunks {
        Some(hunks) => patched(source_display, &content, hunks)?,
        None => content.clone(),
    };
    // move：同一版本再次守卫源，再守卫目标。
    let source_info = require_file(source_path, source_display, "move", Some(&loaded_version))?;
    let existing = write_target(
        dest_path,
        dest_display,
        options.expected_destination.as_ref(),
    )?;
    let stored = restore_line_endings(&after, crlf);
    let before = match &existing {
        Some(_) if (stored.len() as u64) < basis_max_bytes => {
            basis(dest_path, basis_max_bytes, cancel)?
        }
        _ => None,
    };
    // 提交点（发布前）：此后两个效应都算数，取消不回退。
    check_aborted("move", cancel)?;
    publish(
        dest_path,
        dest_display,
        PublishContent::Text(&stored),
        Some(file_mode(&source_info)),
        &PublishOptions {
            create_if_absent: matches!(
                options.expected_destination.as_ref(),
                Some(FsWriteIntent::CreateIfAbsent)
            ),
            // 发布 + 删源都不再读令牌（上游与 v1.1 §7 同）。
            cancellable: false,
        },
        cancel,
    )?;
    let version = version_after(dest_path)?;
    let source_failure =
        remove_file(source_path, source_display)
            .err()
            .map(|fault| FsMoveSourceFailure {
                code: fault.code,
                message: fault.message,
            });
    let source_before = if (content.len() as u64) < basis_max_bytes {
        Some(content)
    } else {
        None
    };
    Ok(FsMoveOutcome {
        source_before,
        destination: FsWriteOutcome {
            operation: operation_of(existing.is_some()),
            version,
            before,
            after,
        },
        source_deleted: source_failure.is_none(),
        source_failure,
    })
}

// ---- 内部：守卫、写前目标探针、删文件、字面量编辑、补丁应用 ----

/// 写目标的守卫（§7.2 第 1–2 步；上游 `writeTarget`）：非普通文件 ⇒ `FS_NOT_REGULAR_FILE`；
/// `ReplaceIfVersion` 缺失 ⇒ `FS_STALE_VERSION`（`file no longer exists`）、版本不符 ⇒
/// `FS_STALE_VERSION`（`file changed since it was read`）；`CreateIfAbsent` 已存在 ⇒ `FS_NOT_OBSERVED`。
fn write_target(
    path: &Path,
    display: &str,
    expected: Option<&FsWriteIntent>,
) -> Result<Option<Metadata>, FsFault> {
    let existing = super::read::probe(path, true)?;
    if let Some(meta) = &existing {
        if !meta.is_file() {
            return Err(FsFault::new(
                FsErrorCode::FsNotRegularFile,
                format!("cannot write \"{display}\": not a regular file"),
            ));
        }
    }
    if let Some(FsWriteIntent::ReplaceIfVersion { version }) = expected {
        let Some(meta) = &existing else {
            return Err(FsFault::new(
                FsErrorCode::FsStaleVersion,
                format!("cannot write \"{display}\": file no longer exists"),
            ));
        };
        if version_of(meta) != *version {
            return Err(stale("write", display));
        }
    } else if matches!(expected, Some(FsWriteIntent::CreateIfAbsent)) && existing.is_some() {
        return Err(FsFault::new(
            FsErrorCode::FsNotObserved,
            format!("cannot overwrite existing \"{display}\" without reading it first"),
        ));
    }
    Ok(existing)
}

/// 要求一个普通文件并校验版本（上游 `requireFile`）：缺失 / 版本不符 ⇒ `FS_STALE_VERSION`
/// （`cannot <verb> "<display>": file changed since it was read`）；非普通文件 ⇒ `FS_NOT_REGULAR_FILE`。
fn require_file(
    path: &Path,
    display: &str,
    verb: &str,
    expected: Option<&FsVersion>,
) -> Result<Metadata, FsFault> {
    let existing = super::read::probe(path, true)?;
    let Some(meta) = existing else {
        return Err(stale(verb, display));
    };
    if !meta.is_file() {
        return Err(FsFault::new(
            FsErrorCode::FsNotRegularFile,
            format!("cannot {verb} \"{display}\": not a regular file"),
        ));
    }
    if let Some(expected) = expected {
        if version_of(&meta) != *expected {
            return Err(stale(verb, display));
        }
    }
    Ok(meta)
}

/// 版本守卫失败（上游 `changed`）：`cannot <verb> "<display>": file changed since it was read`。
fn stale(verb: &str, display: &str) -> FsFault {
    FsFault::new(
        FsErrorCode::FsStaleVersion,
        format!("cannot {verb} \"{display}\": file changed since it was read"),
    )
}

/// 写后取版本（上游 `versionAfter`）：探不到（发布后被并发摘掉）⇒ `missing:<key>`。
fn version_after(path: &Path) -> Result<FsVersion, FsFault> {
    match super::read::probe(path, true)? {
        Some(meta) => Ok(version_of(&meta)),
        None => Ok(FsVersion::new(format!(
            "missing:{}",
            path.to_string_lossy()
        ))),
    }
}

/// 旧文件的权限位（`mode & 0o777`，D-P1-07-12）。
fn file_mode(meta: &Metadata) -> u32 {
    meta.mode() & 0o777
}

/// `operation`：旧目标在场 ⇒ `Update`，否则 `Create`。
fn operation_of(existed: bool) -> WriteOperation {
    if existed {
        WriteOperation::Update
    } else {
        WriteOperation::Create
    }
}

/// 删一个文件（上游 `remove`）：`EACCES` / `EPERM` ⇒ `FS_PERMISSION_DENIED`，其它 ⇒ `FS_IO_ERROR`；
/// 消息恒 `cannot delete "<display>": <原错>`。
fn remove_file(path: &Path, display: &str) -> Result<(), FsFault> {
    match stdfs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) => {
            let code = match error.raw_os_error() {
                Some(EACCES) | Some(EPERM) => FsErrorCode::FsPermissionDenied,
                _ => FsErrorCode::FsIoError,
            };
            Err(FsFault::new(
                code,
                format!("cannot delete \"{display}\": {error}"),
            ))
        }
    }
}

/// 字面量替换（上游 `literalEdit`）：在 LF 归一的文本上逐字匹配（不重叠、从左到右）。
fn literal_edit(content: &str, edit: &FsEditRequest, display: &str) -> Result<String, FsFault> {
    let old_string = normalize_lf(&edit.old_string);
    if old_string.is_empty() {
        return Err(FsFault::new(
            FsErrorCode::FsEditNotFound,
            "old_string must be a non-empty string",
        ));
    }
    let matches = content.match_indices(&old_string).count();
    if matches == 0 {
        return Err(FsFault::new(
            FsErrorCode::FsEditNotFound,
            format!("old_string was not found in \"{display}\""),
        ));
    }
    if !edit.replace_all && matches > 1 {
        return Err(FsFault::new(
            FsErrorCode::FsAmbiguousEdit,
            format!(
                "old_string matched {matches} times in \"{display}\"; provide a more specific old_string or set replace_all to true"
            ),
        ));
    }
    Ok(content.replace(&old_string, &normalize_lf(&edit.new_string)))
}

/// 应用补丁块（上游 `patched`）：失配 ⇒ `FS_PATCH_MISMATCH` + 消息带 hunk 行号与 stage。
fn patched(display: &str, content: &str, hunks: &[PatchHunk]) -> Result<String, FsFault> {
    match apply_hunks(content, hunks) {
        ApplyHunksResult::Ok { after } => Ok(after),
        ApplyHunksResult::Err(failure) => Err(FsFault::new(
            FsErrorCode::FsPatchMismatch,
            format!(
                "cannot patch \"{display}\": hunk at patch line {} ({}) does not match",
                failure.hunk_line_number, failure.stage
            ),
        )),
    }
}
