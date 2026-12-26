//! 会话面（方案 §5.1 / §5.8 / §6.2）：目录扫描、header 读回、`revision` / `formatStatus` / `sizeBytes` /
//! `location` 四字段。
//!
//! 基线 `session-persistence-jsonl/src/index.ts` 的 `findLog` / `listArtifacts` / `readGenerationHeader` /
//! `fileRevision` 与 `listProjectDirs` / `listSessionDirs`：
//!
//! - **只读 header 行**（不读全量事件、不跑关系账本）：`stat` / `list` 的 `formatStatus` 只由**文件名**
//!   与 **header 的 `version`** 判（§5.8 / D-P1-02-16）；所以一份**体**坏掉的日志照样 stat 得出来。
//! - `stat` / `list` 的 header 读回是**宽容**的：文件不在 / 空 / header 行没有换行 / 不是 JSON / 形状
//!   不合 → `Ok(None)`（「这不是一份可列的会话」），只有 `format_unsupported`、身份 / 路径不符与 IO 失败
//!   才是 `Err`（上游 `readGenerationHeader` 的同一套口径）。
//! - **历史世代**（`MigrationRequired`）：本卡不做迁移，也不做 v1–v3 的结构校验；header 只按快照需要的
//!   字段读（`read_historical_header`），`header.version` 保留**文件自己的世代号**。`open` 那条路
//!   照旧拒（`session.format_unsupported`，消息点明「迁移待另立」，T2 的 `resolve_open_generation`）。
//! - 身份核对（§5.1 / 上游 `assertStoredIdentity`）：`header.id` 必须等于要查的 id（给了才核）、且
//!   「由 header 的 id + cwd + 世代 + 后缀算出来的路径」必须就是这个产物路径 —— 会话目录被摆错项目目录
//!   （或大小写不敏感文件系统上的别名）时判 `session.log_corrupt`，不静默列错会话。
//!
//! 与 TS 的差异（逐条替代，§5.11）：`revision` 是 `dev:ino:size:mtime`（我们的 `FileIdentity` 只有这
//! 四个字段；上游多 ctimeNs / mtimeNs）—— 契约只承诺「同一服务实例内可比」，不缺这一层；历史世代的
//! `revision` 不带语料摘要（那份摘要为迁移的变化检测服务，迁移是另立的卡）。

use std::path::{Path, PathBuf};

use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::cancel::CancelToken;
use crate::error::{DshError, ErrorCode};
use crate::session::{SessionHeader, SessionId, SessionOrigin, UnixMillis, MAX_SAFE_INTEGER};
use crate::session_persistence::{
    FormatStatus, Revision, SessionLocation, SessionPersistenceSnapshot,
};

use super::generation::{classify_generation, resolve_open_generation, GenerationSelection};
use super::layout::{encode_segment, generation_log_path, JsonlCompression};
use super::row::decode_header_row;
use super::zstd::{
    assert_header_frame, decompress_frame, decompress_prefix, scan_zstd_frames, ZstdFrameDefect,
};
use super::FileIdentity;
use super::JsonlFileStore;

/// 一个会话 id 落在唯一一个会话目录里（§5.1 的「扫 `<root>/*/<encodeSegment(id)>`」）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocatedSession {
    /// 会话目录（`<root>/<projectKey>/<encodeSegment(id)>`）。
    pub dir: PathBuf,
    /// 会话目录的目录项（`open` 的当前世代判定要用，T2 的 `resolve_open_generation`）。
    pub entries: Vec<PathBuf>,
    /// 目录项选出来的世代（§5.8 第 1–4 步）。
    pub selection: GenerationSelection,
}

impl LocatedSession {
    /// 打开路径：必须是**当前世代**；历史世代 → `session.format_unsupported`（消息点明「迁移待另立」，
    /// 照旧用 T2 的那一条拒绝面，不在这里另拼一份文案）。`compression` 是后端配置的物理编码
    /// （与 `stat` / `list` 同一口径：另一编码有任一规范世代就拒）。
    ///
    /// # Errors
    ///
    /// 同 [`super::generation::resolve_open_generation`]：世代的拒绝面 + 历史世代的
    /// `session.format_unsupported`。
    pub fn require_current(
        &self,
        id: &SessionId,
        root: &Path,
        compression: JsonlCompression,
    ) -> Result<GenerationSelection, DshError> {
        resolve_open_generation(&self.dir, &self.entries, id, root, compression)
    }
}

/// header 行读回来的那一份（+ 文件名与 header 判出来的格式状态）。
#[derive(Debug, Clone, PartialEq)]
pub struct GenerationHeader {
    /// 已校验的会话头（历史世代是宽松读的那一份，`version` 保留文件自己的世代号）。
    pub header: SessionHeader,
    /// 格式状态（`Current` / `MigrationRequired`）。
    pub format_status: FormatStatus,
}

/// 一份**已经在盘上**的会话（`stat` / `list` 的一条；pending 那半边归后端）。
#[derive(Debug, Clone)]
pub struct StoredSession {
    /// 会话目录。
    pub dir: PathBuf,
    /// selected 的那个世代（`stat` / `list` 只报它）。
    pub selection: GenerationSelection,
    /// header 行读回来的会话头与格式状态。
    pub generation: GenerationHeader,
    /// `revision`（`dev:ino:size:mtime`）。
    pub revision: Revision,
    /// 产物字节数（`sizeBytes`）。
    pub size_bytes: u64,
}

impl StoredSession {
    /// 这一条对应的快照（`eventCount` 给 `None`：只读 header 拿不到便宜的事件数，§6.2）。
    pub fn snapshot(&self) -> SessionPersistenceSnapshot {
        SessionPersistenceSnapshot {
            header: self.generation.header.clone(),
            format_status: Some(self.generation.format_status),
            revision: self.revision.clone(),
            event_count: None,
            size_bytes: Some(self.size_bytes),
            location: Some(SessionLocation {
                kind: "jsonl".to_string(),
                path: self.selection.path.clone(),
            }),
        }
    }
}

/// 一次全量列举的结果（+ 认出来的删除残渣目录，由调用方删并上报失败）。
#[derive(Debug, Clone, Default)]
pub struct Enumerated {
    /// 盘上读得出的会话（按项目目录 → 会话目录的遍历顺序；调用方不得依赖顺序）。
    pub sessions: Vec<StoredSession>,
    /// 删除残渣目录（`<dir>~deleting-<token>`）：不进任何查找，调用方删。
    pub residues: Vec<PathBuf>,
}

/// `generation::FormatStatus`（T2 的目录面分类）→ 接缝的 `FormatStatus`（快照 / `stat` / `list` 报的那一个）。
///
/// 两个类型是同名的两份：T2 的那份只看目录项（不依赖 `session_persistence`），接缝那份进快照。
fn seam_format_status(status: super::generation::FormatStatus) -> FormatStatus {
    match status {
        super::generation::FormatStatus::Current => FormatStatus::Current,
        super::generation::FormatStatus::MigrationRequired => FormatStatus::MigrationRequired,
    }
}

fn log_corrupt(path: &Path, detail: impl AsRef<str>) -> DshError {
    DshError::new(
        ErrorCode::LogCorrupt,
        format!(
            r#"corrupt session log "{}": {}"#,
            path.display(),
            detail.as_ref()
        ),
    )
}

/// `store_duplicate_id`：同一个 id 出现在多个项目目录里（§5.1）。
fn duplicate_id(id: &SessionId, dirs: &[PathBuf]) -> DshError {
    let listed = dirs
        .iter()
        .map(|dir| format!("\"{}\"", dir.display()))
        .collect::<Vec<_>>()
        .join(", ");
    DshError::new(
        ErrorCode::StoreDuplicateId,
        format!(
            "session \"{id}\" appears under multiple project directories: {listed} (expected exactly one session directory per id)"
        ),
    )
}

/// 一份文件身份算出来的 `revision`（`dev:ino:size:mtime`；同一实例内可比）。
pub fn file_revision(identity: &FileIdentity) -> Revision {
    Revision::new(format!(
        "{}:{}:{}:{}",
        identity.dev,
        identity.ino,
        identity.size,
        identity.mtime.get()
    ))
}

/// 根下的项目目录（`<root>/*`；根不存在 → 空）。
///
/// 非目录（散落的文件）不算；隐藏名不筛（布局里没有隐藏项目目录，筛了会藏会话）。
pub fn project_dirs(store: &dyn JsonlFileStore, root: &Path) -> Result<Vec<PathBuf>, DshError> {
    let mut dirs = Vec::new();
    for entry in store.list_dir(root)? {
        // 只有目录才是项目目录：根下散落的文件（手放的杂物）跳过。
        if store.is_dir(&entry)? {
            dirs.push(entry);
        }
    }
    Ok(dirs)
}

/// 一个项目目录下的会话目录（跳过删除残渣，残渣单独交回去）。
pub fn session_dirs(
    store: &dyn JsonlFileStore,
    project: &Path,
) -> Result<(Vec<PathBuf>, Vec<PathBuf>), DshError> {
    let mut dirs = Vec::new();
    let mut residues = Vec::new();
    for entry in store.list_dir(project)? {
        if !store.is_dir(&entry)? {
            continue;
        }
        let Some(name) = entry.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if super::deletion::is_deletion_residue(name) {
            residues.push(entry);
        } else {
            dirs.push(entry);
        }
    }
    Ok((dirs, residues))
}

/// 按 id 找会话目录（§5.1）：0 个 → `Ok(None)`；恰好 1 个 → 它；≥2 个 → `session.store_duplicate_id`。
///
/// 会话目录存在但没有任何规范世代文件名 → `Ok(None)`（上游 `resolveGenerationInDirectory` 同口径）。
/// `compression` 是后端配置的物理编码（分类口径见 `classify_generation`）。
///
/// # Errors
///
/// `session.store_duplicate_id`（多个项目目录下同 id）、世代拒绝面（`classify_generation` 的两条）、
/// `session.persistence_io`。
pub fn locate_session(
    store: &dyn JsonlFileStore,
    root: &Path,
    id: &SessionId,
    compression: JsonlCompression,
) -> Result<Option<LocatedSession>, DshError> {
    let encoded = encode_segment(id);
    let mut matches: Vec<LocatedSession> = Vec::new();
    for project in project_dirs(store, root)? {
        let dir = project.join(&encoded);
        let entries = store.list_dir(&dir)?;
        if entries.is_empty() {
            continue;
        }
        let Some(selection) = classify_generation(&dir, &entries, compression)? else {
            continue;
        };
        matches.push(LocatedSession {
            dir,
            entries,
            selection,
        });
    }
    if matches.len() > 1 {
        let dirs: Vec<PathBuf> = matches.iter().map(|found| found.dir.clone()).collect();
        return Err(duplicate_id(id, &dirs));
    }
    Ok(matches.pop())
}

/// 全量列举：每个会话目录选一个世代 + 读它的 header（`list` 的盘上半边）。
///
/// 顺序固定（项目目录 → 会话目录的遍历顺序），但调用方不得依赖顺序。读不出 header 的日志（`Ok(None)`）
/// 直接跳过（上游 `readListedHeader` 同口径：不可读的日志不算一条会话）；同 id 落在多个项目目录里 →
/// `session.store_duplicate_id`。
///
/// `compression` 是后端配置的物理编码（分类口径见 `classify_generation`，与 `stat` 同一处）。
///
/// 取消（T4 转来的 minor）：`cancel` 一路传进来，**每个项目目录 / 会话目录边界各复查一次**
/// （只在一开始查一次的话，一个大会话根的 `list` 触发取消之后还会把剩下的目录全扫完）。
///
/// # Errors
///
/// `session.store_duplicate_id`、世代拒绝面、header 的身份 / 路径不符（`session.log_corrupt`）、
/// `session.persistence_io`、`session.cancelled`（令牌在某个目录边界上已触发）。
pub fn enumerate_sessions(
    store: &dyn JsonlFileStore,
    root: &Path,
    cancel: Option<&CancelToken>,
    compression: JsonlCompression,
) -> Result<Enumerated, DshError> {
    let mut enumerated = Enumerated::default();
    let mut seen: Vec<(SessionId, PathBuf)> = Vec::new();
    for project in project_dirs(store, root)? {
        check_list_cancel(cancel)?;
        let (dirs, residues) = session_dirs(store, &project)?;
        enumerated.residues.extend(residues);
        for dir in dirs {
            check_list_cancel(cancel)?;
            let entries = store.list_dir(&dir)?;
            let Some(selection) = classify_generation(&dir, &entries, compression)? else {
                continue;
            };
            let located = LocatedSession {
                dir: dir.clone(),
                entries,
                selection,
            };
            let Some(generation) = read_listed_header(store, root, &located)? else {
                continue;
            };
            let id = generation.header.id.clone();
            if let Some((_, first)) = seen.iter().find(|(other, _)| *other == id) {
                return Err(duplicate_id(&id, &[first.clone(), dir]));
            }
            seen.push((id, dir.clone()));
            let Some(identity) = store.identity(&located.selection.path)? else {
                // 读完 header 到 stat 之间被删了：这次列举里没有它（下一次列举自然也没有）。
                continue;
            };
            enumerated.sessions.push(StoredSession {
                dir,
                revision: file_revision(&identity),
                size_bytes: identity.size,
                selection: located.selection,
                generation,
            });
        }
    }
    Ok(enumerated)
}

/// `list` 没有会话 id：边界检查走 `CancelToken::check`（不编一个假 id 进消息）。
fn check_list_cancel(cancel: Option<&CancelToken>) -> Result<(), DshError> {
    match cancel {
        Some(token) => token.check(),
        None => Ok(()),
    }
}

/// 一个会话目录的 header 读回（只读 header 行；`stat` / `list` 用）。
///
/// `expected_id` 给了就核 `header.id`（`open` / `stat` 按 id 查时给，`list` 不给）。
///
/// `Ok(None)`：产物不在了 / 空 / header 行没有换行（撕裂 header 没有已提交记录）/ 不是 UTF-8 /
/// 不是 JSON / 形状不合 —— 「这不是一份可列的会话」（上游 `readGenerationHeader` 的 undefined）。
///
/// # Errors
///
/// `session.format_unsupported`（header 的 `version` ≠ 4 或 `isSeeded` 之类的 v4 规则里属「升级方向」
/// 的那一档）、`session.log_corrupt`（id 不符 / 路径与 header 对不上 / 历史世代的 header 缺必填字段）、
/// `session.persistence_io`。
pub fn read_generation_header(
    store: &dyn JsonlFileStore,
    root: &Path,
    located: &LocatedSession,
    expected_id: Option<&SessionId>,
) -> Result<Option<GenerationHeader>, DshError> {
    let selection = &located.selection;
    let path = &selection.path;
    let bytes = match store.size(path)? {
        Some(_) => store.read(path)?,
        None => return Ok(None),
    };
    if bytes.is_empty() {
        return Ok(None);
    }
    let Some(line) = header_line(&bytes, selection.compression, path)? else {
        return Ok(None);
    };
    let Ok(text) = std::str::from_utf8(&line) else {
        return Ok(None);
    };
    let Ok(value) = serde_json::from_str::<JsonValue>(text) else {
        return Ok(None);
    };
    let format_status = seam_format_status(selection.format_status);
    let header = match format_status {
        FormatStatus::Current => match decode_header_row(text, path) {
            Ok(header) => header,
            // 形状不合 = 不是一份可列的会话；版本 / 升级方向那一条照旧上抛。
            Err(error) if error.code() == ErrorCode::LogCorrupt => return Ok(None),
            Err(error) => return Err(error),
        },
        FormatStatus::MigrationRequired => {
            match read_historical_header(&value, selection.version, path) {
                Ok(header) => header,
                Err(error) if error.code() == ErrorCode::LogCorrupt => return Ok(None),
                Err(error) => return Err(error),
            }
        }
    };
    if let Some(expected) = expected_id {
        if header.id != *expected {
            return Err(log_corrupt(
                path,
                format!(
                    "requested id \"{expected}\" does not match header id \"{}\"",
                    header.id
                ),
            ));
        }
    }
    let expected_path = generation_log_path(
        root,
        header.cwd.as_deref(),
        &header.id,
        selection.version,
        selection.compression,
    )?;
    if expected_path != *path {
        return Err(log_corrupt(
            path,
            format!(
                "header id \"{}\" and cwd {:?} identify \"{}\"; the artifact is filed under another project directory",
                header.id,
                header.cwd,
                expected_path.display()
            ),
        ));
    }
    Ok(Some(GenerationHeader {
        header,
        format_status,
    }))
}

/// 列目录 / 删除要的那一档 header 读回（上游 `readListedHeader`）：`format_unsupported` 与
/// `log_corrupt` 一律 `Ok(None)` —— 「不可读的日志不算一条会话」（`list` 跳过它、`reserve_deletion`
/// 照样能删它 —— 删除是坏日志的修复路径）；其余失败（IO）照旧上抛。
///
/// # Errors
///
/// `session.persistence_io`（读 / stat 失败）。
pub fn read_listed_header(
    store: &dyn JsonlFileStore,
    root: &Path,
    located: &LocatedSession,
) -> Result<Option<GenerationHeader>, DshError> {
    match read_generation_header(store, root, located, None) {
        Ok(generation) => Ok(generation),
        Err(error)
            if matches!(
                error.code(),
                ErrorCode::FormatUnsupported | ErrorCode::LogCorrupt
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// header 行的明文（不含换行）。
///
/// 不压缩档：第一个 `\n` 之前的字节（没有换行 = 撕裂 header，没有已提交记录 → `None`）。
/// zstd 档：**只解第一帧**（TS 的 `readFirstZstdLine`）—— 第一帧必须正好是一行 header；帧结构缺陷时
/// 退回「缺陷之前的完整帧」的流式明文（header 仍然读得出来，体坏掉不影响 stat / list）。
fn header_line(
    bytes: &[u8],
    compression: JsonlCompression,
    path: &Path,
) -> Result<Option<Vec<u8>>, DshError> {
    match compression {
        JsonlCompression::None => Ok(bytes
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|end| bytes[..end].to_vec())),
        JsonlCompression::Zstd => {
            let scan = match scan_zstd_frames(bytes) {
                Ok(scan) => scan,
                Err(defect) => {
                    // 帧结构缺陷分两档（T4 转来的 minor，与 open 的 log_corrupt 口径对齐）：
                    // 缺陷之前的字节解得出 header 行（缺陷在首帧之后，header 帧是好的）→ 用前缀兜底
                    // （体坏掉不影响 stat / list）；连 header 行都解不出来（首帧侧）→ `log_corrupt`，
                    // 不能静默退成「这不是一份可列的会话」。
                    let prefix = decompress_prefix(&bytes[..defect_offset(defect)]);
                    return match first_line_of(&prefix) {
                        Some(line) => Ok(Some(line)),
                        None => Err(log_corrupt(path, defect.to_string())),
                    };
                }
            };
            let Some(first) = scan.frames.first() else {
                // 第一帧就撕裂：没有已提交的 header 记录。
                return Ok(None);
            };
            let plaintext = decompress_frame(&bytes[first.start..first.end], path)?;
            if plaintext.last() != Some(&b'\n') {
                // 第一帧的明文没有走完一行 header：没有已提交的 header 记录。
                return Ok(None);
            }
            // 第一帧必须正好是一行 header（与读回同一份正文：zstd::assert_header_frame）。
            assert_header_frame(&plaintext, path)?;
            Ok(first_line_of(&plaintext))
        }
    }
}

/// 明文里的第一行（不含换行；没有换行 → `None`）。
fn first_line_of(plaintext: &[u8]) -> Option<Vec<u8>> {
    plaintext
        .iter()
        .position(|byte| *byte == b'\n')
        .map(|end| plaintext[..end].to_vec())
}

/// 帧结构缺陷报的字节偏移（缺陷之前的字节是完整的帧前缀）。
fn defect_offset(defect: ZstdFrameDefect) -> usize {
    match defect {
        ZstdFrameDefect::InvalidMagic { offset }
        | ZstdFrameDefect::ReservedFrameHeaderBit { offset }
        | ZstdFrameDefect::ReservedBlockType { offset } => offset,
    }
}

/// 历史世代（v0–v3）header 的**宽松读**：只取快照用得上的字段，**不**做 v4 的结构校验、**不**做迁移。
///
/// 为什么宽松：v1–v3 的 header 带着 v4 已退休的字段（`sandboxMode` / `approvalPolicy` 等），也未必有
/// v4 才有的 `delegationDepth`、`isSeeded`；把它们按 v4 规则判会整份拒掉。迁移链（把历史世代真正
/// 变成 v4）是另立的卡；这一轮只承诺「`stat` / `list` 报得出 `formatStatus = migration-required`」。
///
/// 规则：`version` 必须是文件自己那个世代号（与文件名不符 → `log_corrupt`）；`id` / `createdAt`
/// 必填；其余字段有就按 v4 的形状读、缺省即缺省；认不得的键（含退休的策略基线字段）原样进
/// `header.extra`。`header.version` 保留**文件自己的世代号**（< 4），不假装成 4。
fn read_historical_header(
    value: &JsonValue,
    version: u32,
    path: &Path,
) -> Result<SessionHeader, DshError> {
    let Some(object) = value.as_object() else {
        return Err(log_corrupt(
            path,
            format!("historical header row must be a JSON object, got {value}"),
        ));
    };
    let stored = object.get("version").and_then(JsonValue::as_u64);
    if stored != Some(u64::from(version)) {
        return Err(log_corrupt(
            path,
            format!(
                "session generation filename identifies v{version}, but its header identifies {}",
                object
                    .get("version")
                    .map_or_else(|| "missing".to_string(), JsonValue::to_string)
            ),
        ));
    }
    if let Some(kind) = object.get("type") {
        if kind.as_str() != Some("session") {
            return Err(log_corrupt(
                path,
                format!("historical header row field type must be session, got {kind}"),
            ));
        }
    }
    let id = match object.get("id").and_then(JsonValue::as_str) {
        Some(raw) => SessionId::new(raw.to_string()).map_err(|_| {
            log_corrupt(
                path,
                "historical header row field id must be a non-empty string",
            )
        })?,
        None => {
            return Err(log_corrupt(
                path,
                "historical header row lacks the id field (expected a non-empty string)",
            ))
        }
    };
    let Some(created_at) = object
        .get("createdAt")
        .and_then(JsonValue::as_u64)
        .filter(|raw| *raw <= MAX_SAFE_INTEGER)
    else {
        return Err(log_corrupt(
            path,
            "historical header row lacks a non-negative safe integer createdAt",
        ));
    };
    let mut extra = JsonMap::new();
    let known = [
        "type",
        "version",
        "id",
        "createdAt",
        "cwd",
        "parentSession",
        "isSeeded",
        "origin",
        "delegationDepth",
        "agentPreset",
    ];
    for (key, item) in object {
        if !known.contains(&key.as_str()) {
            extra.insert(key.clone(), item.clone());
        }
    }
    let cwd = match object.get("cwd") {
        None => None,
        Some(JsonValue::String(raw)) if Path::new(raw).is_absolute() => Some(raw.clone()),
        Some(other) => {
            return Err(log_corrupt(
                path,
                format!("historical header row field cwd must be an absolute path, got {other}"),
            ))
        }
    };
    let parent_session = match object.get("parentSession") {
        None => None,
        Some(JsonValue::String(raw)) => Some(SessionId::new(raw.clone()).map_err(|_| {
            log_corrupt(
                path,
                "historical header row field parentSession must be a non-empty string",
            )
        })?),
        Some(other) => {
            return Err(log_corrupt(
                path,
                format!("historical header row field parentSession must be a string, got {other}"),
            ))
        }
    };
    let is_seeded = match object.get("isSeeded") {
        None => false,
        Some(JsonValue::Bool(raw)) => *raw,
        Some(other) => {
            return Err(log_corrupt(
                path,
                format!("historical header row field isSeeded must be a boolean, got {other}"),
            ))
        }
    };
    let origin = match object.get("origin") {
        None => None,
        Some(JsonValue::String(raw)) => Some(SessionOrigin::parse(raw).ok_or_else(|| {
            log_corrupt(
                path,
                format!("historical header row field origin must be subagent, side or rewind, got \"{raw}\""),
            )
        })?),
        Some(other) => {
            return Err(log_corrupt(
                path,
                format!("historical header row field origin must be a string, got {other}"),
            ))
        }
    };
    let delegation_depth = match object.get("delegationDepth") {
        None => None,
        Some(value) => Some(
            value
                .as_u64()
                .filter(|raw| *raw <= MAX_SAFE_INTEGER)
                .ok_or_else(|| {
                    log_corrupt(
                        path,
                        format!(
                            "historical header row field delegationDepth must be a non-negative safe integer, got {value}"
                        ),
                    )
                })?,
        ),
    };
    let agent_preset = match object.get("agentPreset") {
        None => None,
        Some(JsonValue::String(raw)) => Some(raw.clone()),
        Some(other) => {
            return Err(log_corrupt(
                path,
                format!("historical header row field agentPreset must be a string, got {other}"),
            ))
        }
    };
    Ok(SessionHeader {
        version,
        id,
        created_at: UnixMillis::new(created_at),
        cwd,
        parent_session,
        is_seeded,
        origin,
        delegation_depth,
        agent_preset,
        extra,
    })
}
