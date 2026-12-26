//! 写入面（方案 §7.2 / §5.7 / §5.1 / D-P1-02-05）：编码、首次物化（临时文件 + fsync + `hard_link` 发布）、
//! 追加一批（失败回滚到写入前的文件长度）。
//!
//! 两档的字节（§5.7）：不压缩档 = header 行 + 逐事件行（每行含换行）；zstd 档 = 帧串，**首帧放 header 行**、
//! 之后每批事件一个独立帧（`compress_frame`，每帧带内容校验和）。物化时 header 与首批事件分开成帧
//! （TS 的 `encodeMaterialization` 同形），不把两者压进同一帧。
//!
//! 物化的发布语义（D-P1-02-05，§3 F9）：先写同目录临时文件并 fsync → `hard_link` 到最终名（已存在即冲突，
//! 不静默覆盖）→ fsync 会话目录（新 link 的目录项在目录幂之前不算持久）→ 删临时文件。**不用 `rename`**。
//!
//! 追加的失败语义（§7.2 第 8 步，TS 的 `rollbackAppend`）：追加失败时把文件截回写入前的长度并 fsync，
//! 否则半批字节会和重试的批次拼出重复 `seq`。追加本身**不 fsync**（D-P1-02-12：逐事件 live 写；`flush`
//! 才 fsync）。

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::{DshError, ErrorCode};
use crate::session::{SessionEvent, SessionHeader, SESSION_FORMAT_VERSION};
use crate::session_persistence::errors;

use super::layout::{
    current_log_path, generation_log_path, project_dir, session_dir, JsonlCompression,
};
use super::row::{encode_event_row_line, encode_header_row_line};
use super::zstd::compress_frame;
use super::JsonlFileStore;

thread_local! {
    /// 临时文件名的序号（同一个进程里同一纳秒两次物化也不撞）。
    static TEMP_SEQ: Cell<u64> = const { Cell::new(1) };
}

/// 一批事件行的明文（每条一行、各含换行）。
fn encode_event_lines(events: &[SessionEvent]) -> String {
    let mut out = String::new();
    for event in events {
        out.push_str(&encode_event_row_line(event));
    }
    out
}

/// 物化的整份字节（§5.7）：header 行 / header 帧 + 首批事件（空批只有 header）。
///
/// # Errors
///
/// `session.header_invalid`（header 的 `extra` 非空 / 版本不是 v4）、zstd 编码失败（`session.persistence_io`）。
pub fn encode_materialization(
    header: &SessionHeader,
    events: &[SessionEvent],
    compression: JsonlCompression,
) -> Result<Vec<u8>, DshError> {
    let header_line = encode_header_row_line(header)?;
    match compression {
        JsonlCompression::None => {
            let mut bytes = header_line.into_bytes();
            if !events.is_empty() {
                bytes.extend_from_slice(encode_event_lines(events).as_bytes());
            }
            Ok(bytes)
        }
        JsonlCompression::Zstd => {
            let mut bytes = compress_frame(header_line.as_bytes())?;
            if !events.is_empty() {
                bytes.extend_from_slice(&compress_frame(encode_event_lines(events).as_bytes())?);
            }
            Ok(bytes)
        }
    }
}

/// 一次追加的整批字节（§5.7）：不压缩档 = 行字节；zstd 档 = 一个独立帧含本批行的明文。
///
/// # Errors
///
/// zstd 编码失败（`session.persistence_io`）。
pub fn encode_event_batch(
    events: &[SessionEvent],
    compression: JsonlCompression,
) -> Result<Vec<u8>, DshError> {
    let plaintext = encode_event_lines(events);
    match compression {
        JsonlCompression::None => Ok(plaintext.into_bytes()),
        JsonlCompression::Zstd => compress_frame(plaintext.as_bytes()),
    }
}

/// 「两种后缀都叫当前世代」的拒绝（§5.7 / §5.12 第 3 步，TS 的 `rejectOppositeArtifact`）。
fn reject_opposite_artifact(
    store: &dyn JsonlFileStore,
    root: &Path,
    header: &SessionHeader,
    compression: JsonlCompression,
    final_path: &Path,
) -> Result<(), DshError> {
    let opposite = generation_log_path(
        root,
        header.cwd.as_deref(),
        &header.id,
        SESSION_FORMAT_VERSION,
        compression.other(),
    )?;
    if store.size(&opposite)?.is_none() {
        return Ok(());
    }
    Err(errors::format_unsupported(
        &opposite,
        &format!(
            "both suffixes name the current generation v{SESSION_FORMAT_VERSION}: {} and {}",
            final_path.display(),
            opposite.display()
        ),
        "a session directory must hold at most one current-generation artifact (remove or move one of the two files)",
    ))
}

/// 盘上已经有同 id 的产物：拒绝物化（不覆盖；调用方应该去 open）。
fn duplicate_artifact(id: &crate::session::SessionId, path: &Path) -> DshError {
    DshError::new(
        ErrorCode::StoreDuplicateId,
        format!(
            "session \"{id}\": refusing to materialize \"{}\": a log already exists on disk (open it instead)",
            path.display()
        ),
    )
}

/// 同目录下的临时文件名（不是规范世代文件名：解析器会忽略它）。
fn temp_path(final_path: &Path) -> PathBuf {
    let seq = TEMP_SEQ.with(|next| {
        let seq = next.get();
        next.set(seq + 1);
        seq
    });
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let name = final_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("session");
    final_path.with_file_name(format!("{name}.{nanos:016x}{seq:04x}.tmp"))
}

/// 首次物化（§7.2 第 5 步）：逐级 mkdir + 每级 fsync 父目录 + 临时文件 + fsync + `hard_link` 发布。
///
/// 返回最终产物的路径。**会话目录的最后一次 fsync 由调用方（句柄）做**（重排后的第 6 步）：
/// 其失败属于「文件已经发布、只是目录项还没落成持久」（minor m6），句柄要把它记成待补
/// （`dir_sync_pending`）而不是当物化失败重来（重来会撞 `hard_link` 已存在）。
///
/// 各级目录的 fsync（D-P1-02-05「fsync 各级目录」/ §5.8 第 4 步；上游 `materializePosix` 的四连
/// `syncDirPosix`）：`root` 的父目录 → `root` → `project` → `session dir` 各在下一级建出来之后 sync 一次；
/// 掉电时缺任何一级的目录项，整份会话就等于「从未存在」。
///
/// # Errors
///
/// `session.format_unsupported`（同目录已有另一后缀的当前世代）、`session.store_duplicate_id`
/// （最终名已存在：另一个写方先物化了）、`session.header_invalid`、`session.persistence_io`（建目录 /
/// 写 / fsync / link 失败）。
pub fn materialize(
    store: &dyn JsonlFileStore,
    root: &Path,
    header: &SessionHeader,
    events: &[SessionEvent],
    compression: JsonlCompression,
) -> Result<PathBuf, DshError> {
    let project = project_dir(root, header.cwd.as_deref())?;
    let dir = session_dir(root, header.cwd.as_deref(), &header.id)?;
    let final_path = current_log_path(root, header.cwd.as_deref(), &header.id, compression)?;
    reject_opposite_artifact(store, root, header, compression, &final_path)?;
    let bytes = encode_materialization(header, events, compression)?;
    store.mkdir_all(root)?;
    if let Some(parent) = root.parent() {
        if !parent.as_os_str().is_empty() {
            store.sync(parent)?;
        }
    }
    store.mkdir_all(&project)?;
    store.sync(root)?;
    store.mkdir_all(&dir)?;
    store.sync(&project)?;
    let temp = temp_path(&final_path);
    store.write_all(&temp, &bytes)?;
    if let Err(error) = store.sync(&temp) {
        let _ = store.remove_file(&temp);
        return Err(error);
    }
    if let Err(error) = store.hard_link(&temp, &final_path) {
        let _ = store.remove_file(&temp);
        if error.code() == ErrorCode::MigrationConflict {
            return Err(duplicate_artifact(&header.id, &final_path));
        }
        return Err(error);
    }
    // 产物已发布：多余的临时硬链接删不掉不该让物化失败（最终名已经 link 上；目录 fsync 归调用方）。
    let _ = store.remove_file(&temp);
    Ok(final_path)
}

/// 追加一批事件（§7.2 第 7–8 步）：一次 append；失败回滚到写入前的文件长度。
///
/// # Errors
///
/// `session.persistence_io`：写失败（已回滚）；zstd 编码失败。
pub fn append_batch(
    store: &dyn JsonlFileStore,
    path: &Path,
    compression: JsonlCompression,
    events: &[SessionEvent],
) -> Result<(), DshError> {
    if events.is_empty() {
        return Ok(());
    }
    let bytes = encode_event_batch(events, compression)?;
    let before = store.size(path)?.unwrap_or(0);
    if let Err(error) = store.append(path, &bytes) {
        // 回滚（TS rollbackAppend）：半批字节会与重试的批次拼出重复 seq。
        let _ = store.truncate(path, before);
        let _ = store.sync(path);
        return Err(error);
    }
    Ok(())
}
